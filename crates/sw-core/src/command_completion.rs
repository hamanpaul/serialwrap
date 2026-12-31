//! Rust agent line／background 命令的 echo 與 prompt 身分完成判定（i294）。
//!
//! producer completion、passthrough、human 命令與其他 op 保留既有路徑。此 evaluator 只把同一份 RX snapshot
//! 中的完整 command echo 與 epoch 內 prompt 字面證據作為完成邊界，並以同一邊界裁切無換行 stdout。

use std::borrow::Cow;
use std::collections::HashMap;
use std::ops::Range;

#[cfg(test)]
use sw_proto::pycompat::clean_text_with_source_ranges;
use sw_proto::pycompat::{char_index_to_byte, clean_text, clean_text_cow};
use sw_proto::pyre::{LineMatcher, PyRegex};

use crate::op_runner::{
    match_wrapped_echo_ending_at, WrapEvidence, WrappedEchoCandidate, WrappedEchoMatchMetrics,
    WRAP_MIN_SEGMENT,
};
use crate::uart_bridge::prompt_evidence_literal_is_identifiable;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Evaluation {
    Pending,
    Complete { stdout: String },
    Partial { stdout: String },
    Uncertain { stdout: String },
}

/// BC-22 h2（設計 §3.11）：`command_prompt_decision` WAL META 的判定方法列舉。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecisionMethod {
    ExactLiteral,
    MutualEcho,
    RegexTail,
}

impl DecisionMethod {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ExactLiteral => "exact_literal",
            Self::MutualEcho => "mutual_echo",
            Self::RegexTail => "regex_tail",
        }
    }
}

/// BC-22 h2（設計 §3.11）：`command_prompt_decision` WAL META 的受契約原因列舉。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecisionReason {
    RegexOnly,
    PromptChanged,
    SymbolSuffix,
    InlineMatch,
    TxBoundaryEchoAssumed,
    UnknownOrigin,
    RxTrimmed,
    QuietSettled,
    MiddlePrompt,
    PostPromptLines,
    QuietNotReached,
    /// BC-30：靜置一直被持續 log 重置，在第一個合格候選出現後滿飢餓上限 C 才採用。
    QuietStarved,
}

impl DecisionReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::RegexOnly => "regex_only",
            Self::PromptChanged => "prompt_changed",
            Self::SymbolSuffix => "symbol_suffix",
            Self::InlineMatch => "inline_match",
            Self::TxBoundaryEchoAssumed => "tx_boundary_echo_assumed",
            Self::UnknownOrigin => "unknown_origin",
            Self::RxTrimmed => "rx_trimmed",
            Self::QuietSettled => "quiet_settled",
            Self::MiddlePrompt => "middle_prompt",
            Self::PostPromptLines => "post_prompt_lines",
            Self::QuietNotReached => "quiet_not_reached",
            Self::QuietStarved => "quiet_starved",
        }
    }
}

/// 候選在完成 snapshot 中的位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CandidatePosition {
    Tail,
    Middle,
}

impl CandidatePosition {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Tail => "tail",
            Self::Middle => "middle",
        }
    }
}

/// 完成候選採用的結算點。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DecisionKind {
    Completed,
    Deadline,
}

impl DecisionKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Deadline => "deadline",
        }
    }
}

/// 單次完成判定的不可變結構化中繼資料（不含 prompt／stdout／命令／秘密原文）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CompletionDecision {
    pub(crate) method: DecisionMethod,
    pub(crate) heuristic: bool,
    pub(crate) boundary_proven: bool,
    pub(crate) reasons: Vec<DecisionReason>,
    /// `clean_text(&snapshot.text)` 座標系內的候選起點（Unicode char index）。
    pub(crate) candidate_start: usize,
    /// `clean_text(&snapshot.text)` 座標系內的候選終點（half-open Unicode char index）。
    pub(crate) candidate_end: usize,
    /// 裁切起點（保留尾行時為 `None`，否則等於 `Some(candidate_start)`）。
    pub(crate) cut_start: Option<usize>,
    pub(crate) partial: bool,
    pub(crate) candidate_position: CandidatePosition,
}

impl CompletionDecision {
    /// 靜置未滿、以飢餓上限採用（BC-30）：中間候選的 `quiet_settled` 改記 `quiet_starved`，尾端候選補記於最前。
    pub(crate) fn mark_quiet_starved(&mut self) {
        match self
            .reasons
            .iter_mut()
            .find(|reason| **reason == DecisionReason::QuietSettled)
        {
            Some(reason) => *reason = DecisionReason::QuietStarved,
            None => self.reasons.insert(0, DecisionReason::QuietStarved),
        }
    }

    /// 期限先到（C-1）：改記為「有合格候選但靜置未達」；中間候選的 `quiet_settled` 改記，其餘補記於最前。
    pub(crate) fn mark_quiet_not_reached(&mut self) {
        self.partial = true;
        if self.reasons.contains(&DecisionReason::QuietNotReached) {
            return;
        }
        match self
            .reasons
            .iter_mut()
            .find(|reason| **reason == DecisionReason::QuietSettled)
        {
            Some(reason) => *reason = DecisionReason::QuietNotReached,
            None => self.reasons.insert(0, DecisionReason::QuietNotReached),
        }
    }
}

/// 中間候選在清理後文字中的座標與實際裁切範圍。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct IntermediateCandidate {
    pub(crate) stdout: String,
    pub(crate) candidate: Range<usize>,
    pub(crate) cut: Option<Range<usize>>,
    pub(crate) exact_literal: bool,
    pub(crate) tx_boundary_echo_assumed: bool,
}

impl IntermediateCandidate {
    /// 將中間候選保存為不含原文的判定資料；呼叫者仍須在線性化後寫入 WAL。
    pub(crate) fn decision(&self, quiet_settled: bool) -> CompletionDecision {
        let mut reasons = Vec::new();
        if !self.exact_literal {
            reasons.push(DecisionReason::RegexOnly);
        }
        if self.tx_boundary_echo_assumed {
            reasons.push(DecisionReason::TxBoundaryEchoAssumed);
        }
        reasons.push(if quiet_settled {
            DecisionReason::QuietSettled
        } else {
            DecisionReason::QuietNotReached
        });
        reasons.push(DecisionReason::MiddlePrompt);
        reasons.push(DecisionReason::PostPromptLines);
        CompletionDecision {
            method: if self.exact_literal { DecisionMethod::ExactLiteral } else { DecisionMethod::RegexTail },
            heuristic: true,
            boundary_proven: self.exact_literal && !self.tx_boundary_echo_assumed,
            reasons,
            candidate_start: self.candidate.start,
            candidate_end: self.candidate.end,
            cut_start: self.cut.as_ref().map(|range| range.start),
            partial: true,
            candidate_position: CandidatePosition::Middle,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct CompletionHumanContext {
    cross_tx_prefix_blocked: bool,
    prefix_evidence_blocked: bool,
}

impl CompletionHumanContext {
    pub(crate) fn new(
        tx_seen: bool,
        human_in_flight: usize,
        tx_submit_pending: bool,
    ) -> Self {
        Self {
            cross_tx_prefix_blocked: tx_seen
                || human_in_flight > 0
                || tx_submit_pending,
            prefix_evidence_blocked: human_in_flight > 0 || tx_submit_pending,
        }
    }

    pub(crate) fn with_pending_human(mut self, pending_human: bool) -> Self {
        self.prefix_evidence_blocked |= pending_human;
        self
    }

    pub(crate) fn permits_tx_boundary_echo_assumption(self) -> bool {
        !self.cross_tx_prefix_blocked && !self.prefix_evidence_blocked
    }
}

/// 以 snapshot 本身計算 echo、prompt 與 stdout 邊界，命中後不再讀取或搜尋較新的 RX。
pub(crate) struct CompletionEvaluator<'a> {
    command: &'a str,
    prompt: &'a PyRegex,
}

struct ClassifiedSnapshot {
    evaluation: Evaluation,
    learned_prompt: Option<String>,
    /// 完成或部分完成時的結構化判定中繼資料；Pending／Uncertain 一律為 None。
    decision: Option<CompletionDecision>,
    /// 分類路徑是否已依可證明行首剝除命令 echo；若為 true，外層不得再套用 TX 邊界假設二次剝除。
    echo_stripped: bool,
    /// stdout 開頭是否保留了未證明來源的命令樣式內容（無法分離 echo 與輸出）。
    retained_unproven_command_like_prefix: bool,
}

impl<'a> CompletionEvaluator<'a> {
    pub(crate) fn new(command: &'a str, prompt: &'a PyRegex) -> Self {
        Self { command, prompt }
    }

    pub(crate) fn prompt(&self) -> &'a PyRegex {
        self.prompt
    }

    #[cfg(test)]
    pub(crate) fn evaluate_snapshot(
        &self,
        raw: &str,
        human: CompletionHumanContext,
        raw_half_line: bool,
        prompt_evidence: Option<&str>,
        trimmed_before_from: bool,
        line_prefix_before_from: Option<&str>,
    ) -> (Evaluation, Option<String>) {
        self.evaluate_snapshot_with_tx_boundary_assumption(
            raw,
            human,
            raw_half_line,
            prompt_evidence,
            trimmed_before_from,
            line_prefix_before_from,
            false,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn evaluate_snapshot_with_tx_boundary_assumption(
        &self,
        raw: &str,
        human: CompletionHumanContext,
        raw_half_line: bool,
        prompt_evidence: Option<&str>,
        trimmed_before_from: bool,
        line_prefix_before_from: Option<&str>,
        line_prefix_fresh_for_evidence: bool,
        tx_boundary_echo_eligible: bool,
    ) -> (Evaluation, Option<String>) {
        let (evaluation, learned, _) = self.evaluate_snapshot_with_decision(
            raw,
            human,
            raw_half_line,
            prompt_evidence,
            trimmed_before_from,
            line_prefix_before_from,
            line_prefix_fresh_for_evidence,
            tx_boundary_echo_eligible,
        );
        (evaluation, learned)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn evaluate_snapshot_with_decision(
        &self,
        raw: &str,
        human: CompletionHumanContext,
        raw_half_line: bool,
        prompt_evidence: Option<&str>,
        trimmed_before_from: bool,
        line_prefix_before_from: Option<&str>,
        line_prefix_fresh_for_evidence: bool,
        tx_boundary_echo_eligible: bool,
    ) -> (Evaluation, Option<String>, Option<CompletionDecision>) {
        let classified = self.evaluate_snapshot_classified(
            raw,
            human,
            raw_half_line,
            prompt_evidence,
            trimmed_before_from,
            line_prefix_before_from,
            line_prefix_fresh_for_evidence,
        );
        let assume_echo = !classified.echo_stripped
            && tx_boundary_echo_eligible
            && raw_command_starts_complete_line(raw, self.command);
        let (evaluation, assumed_echo_stripped) =
            strip_assumed_tx_echo(classified.evaluation, self.command, assume_echo);
        let evaluation = if classified.retained_unproven_command_like_prefix && !assume_echo {
            match evaluation {
                Evaluation::Complete { stdout } => Evaluation::Partial { stdout },
                other => other,
            }
        } else {
            evaluation
        };
        let decision = match &evaluation {
            Evaluation::Complete { .. } | Evaluation::Partial { .. } => {
                let partial = matches!(evaluation, Evaluation::Partial { .. });
                classified.decision.map(|mut decision| {
                    if assumed_echo_stripped {
                        debug_assert_ne!(
                            decision.method,
                            DecisionMethod::MutualEcho,
                            "採用 TX 邊界 echo 假設時不得記成 mutual_echo"
                        );
                        decision
                            .reasons
                            .retain(|r| *r != DecisionReason::UnknownOrigin);
                        if !decision
                            .reasons
                            .contains(&DecisionReason::TxBoundaryEchoAssumed)
                        {
                            let insert_at = decision
                                .reasons
                                .iter()
                                .position(|r| *r == DecisionReason::RxTrimmed)
                                .unwrap_or(decision.reasons.len());
                            decision
                                .reasons
                                .insert(insert_at, DecisionReason::TxBoundaryEchoAssumed);
                        }
                        decision.heuristic = true;
                        decision.boundary_proven = false;
                    }
                    decision.partial = partial;
                    decision
                })
            }
            Evaluation::Pending | Evaluation::Uncertain { .. } => None,
        };
        (evaluation, classified.learned_prompt, decision)
    }

    /// 已結束的中間候選只適用一般 line，且不得跨越任何 human 訊號。
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn intermediate_stdout(
        &self,
        raw: &str,
        human: CompletionHumanContext,
        raw_half_line: bool,
        prompt_evidence: Option<&str>,
        line_prefix_before_from: Option<&str>,
        tx_boundary_echo_eligible: bool,
    ) -> Option<String> {
        self.intermediate_candidate(raw, human, raw_half_line, prompt_evidence,
            line_prefix_before_from, tx_boundary_echo_eligible).map(|candidate| candidate.stdout)
    }

    /// 保留選中候選的原始座標，供終態判定紀錄使用。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn intermediate_candidate(
        &self,
        raw: &str,
        human: CompletionHumanContext,
        raw_half_line: bool,
        prompt_evidence: Option<&str>,
        line_prefix_before_from: Option<&str>,
        tx_boundary_echo_eligible: bool,
    ) -> Option<IntermediateCandidate> {
        // 與分類器共用同一條 human 規則；先行判斷只為省去 echo 搜尋，不改變結果。
        if !middle_candidates_admissible(human, raw_half_line) {
            return None;
        }
        let (cleaned, wraps) = WrapEvidence::clean(raw);
        if !cleaned.ends_with('\n') {
            return None;
        }
        let output_start = self.proven_output_start(raw, &cleaned, &wraps, line_prefix_before_from);
        let classification = classify_prompt_candidates(&PromptClassifierInput {
            raw,
            prompt: self.prompt,
            prompt_evidence,
            observed_prompt: None,
            human,
            raw_half_line,
            from: output_start.unwrap_or(0),
            line_scan: PromptLineScan::Full,
        });
        let middle = classification.middle?;
        let (candidate, exact_literal) = (middle.range, middle.exact_literal);
        let (stdout, cut, assumed_echo) = self.stdout_without_range(
            raw, &cleaned, output_start, exact_literal.then(|| candidate.clone()), tx_boundary_echo_eligible,
        );
        Some(IntermediateCandidate {
            stdout,
            candidate,
            cut,
            exact_literal,
            tx_boundary_echo_assumed: assumed_echo,
        })
    }

    /// issue 474（BC-54）：`raw` 截到換行為止時，取 shell 收到本命令之後，最新一個「行首就是已學到的完整 prompt 字面」的
    /// 完整行；不看 regex。
    ///
    /// 「shell 收到本命令」＝同一行上先有這個 prompt、後面接著完整的命令回顯：送出時主控台就停在 prompt，或 shell 之後
    /// 重畫。在那之前的 prompt 可能是上一筆命令晚到的，不算。重畫的回顯後面還有別的字時，可能是另一筆開頭相同的命令，也不算。
    pub(crate) fn literal_line_candidate(
        &self,
        raw: &str,
        human: CompletionHumanContext,
        raw_half_line: bool,
        prompt_evidence: Option<&str>,
        line_prefix_before_from: Option<&str>,
        tx_boundary_echo_eligible: bool,
    ) -> Option<IntermediateCandidate> {
        let literal = prompt_evidence.filter(|literal| !literal.is_empty())?;
        if !middle_candidates_admissible(human, raw_half_line) {
            return None;
        }
        let (cleaned, wraps) = WrapEvidence::clean(raw);
        if !cleaned.ends_with('\n') {
            return None;
        }
        let mut received = line_prefix_before_from.is_some_and(|prefix| clean_text(prefix).ends_with(literal))
            && matches!(command_echo(self.command, &cleaned), CommandEcho::Complete(_));
        let (mut start, mut at) = (0, 0);
        let mut candidate = None;
        for line in cleaned.split_inclusive('\n') {
            if line.starts_with(literal) {
                match command_echo(self.command, &cleaned[at + literal.len()..]) {
                    CommandEcho::Complete(rest) => {
                        received |= rest.lines().next().is_none_or(|line| line.trim().is_empty());
                    }
                    CommandEcho::No if received => candidate = Some(start..start + literal.chars().count()),
                    CommandEcho::No | CommandEcho::Partial => {}
                }
            }
            start += line.chars().count();
            at += line.len();
        }
        let candidate = candidate?;
        let output_start = self.proven_output_start(raw, &cleaned, &wraps, line_prefix_before_from);
        let (stdout, cut, assumed_echo) = self.stdout_without_range(
            raw, &cleaned, output_start, Some(candidate.clone()), tx_boundary_echo_eligible,
        );
        Some(IntermediateCandidate {
            stdout,
            candidate,
            cut,
            exact_literal: true,
            tx_boundary_echo_assumed: assumed_echo,
        })
    }

    /// 可證明行首的命令 echo 之後第一個字元；echo 不存在或行首不可證明時為 `None`。
    fn proven_output_start(
        &self,
        raw: &str,
        cleaned: &str,
        wraps: &WrapEvidence,
        line_prefix_before_from: Option<&str>,
    ) -> Option<usize> {
        let echo = find_command_echo(cleaned, self.command, self.prompt, wraps,
            &mut EchoSearchMetrics::default())?;
        let proven = echo.line_start > 0
            || line_prefix_before_from.is_some_and(|prefix| {
                let (text, wraps) = WrapEvidence::clean(&[prefix, raw].concat());
                find_command_echo(&text, self.command, self.prompt, &wraps,
                    &mut EchoSearchMetrics::default()).is_some_and(|e| e.line_start == 0)
            });
        proven.then_some(echo.after_line)
    }

    /// 剝除命令 echo、移除 `cut` 之後的 stdout，其餘已到達內容全部保留；
    /// 另回傳實際移除的範圍與是否採用 TX 邊界 echo 假設。
    fn stdout_without_range(
        &self,
        raw: &str,
        cleaned: &str,
        output_start: Option<usize>,
        mut cut: Option<Range<usize>>,
        tx_boundary_echo_eligible: bool,
    ) -> (String, Option<Range<usize>>, bool) {
        let assumed_echo = output_start.is_none() && tx_boundary_echo_eligible
            && raw_command_starts_complete_line(raw, self.command)
            && strip_assumed_tx_echo_text(cleaned.to_string(), self.command, true).1;
        // 候選仍用來分類，但若字面落在可剝除的 echo 內，不可先裁壞該 echo。
        if assumed_echo && cut.as_ref().is_some_and(|range| {
            range.start < self.command.chars().count()
        }) {
            cut = None;
        }
        let from = output_start.unwrap_or(0);
        let body: String = cleaned.chars().enumerate().filter_map(|(i, ch)| {
            (i >= from && !cut.as_ref().is_some_and(|r| r.contains(&i))).then_some(ch)
        }).collect();
        let mut body = body.trim_matches('\n').to_string();
        if output_start.is_some() { body = strip_repeated_echo_compat(&body, self.command); }
        else if assumed_echo {
            body = strip_assumed_tx_echo_text(body, self.command, true).0;
        }
        (body, cut, assumed_echo)
    }

    /// C-1a：期限快照自己認不出候選時，確認先前判定的候選是否還在，並依其位置裁切 stdout（保留其後已到達的內容）。
    ///
    /// `raw_at_candidate` 是同一快照的前段文字，`decision` 是對它的判定。候選的字面在目前快照的同一位置仍然存在，
    /// 而且所在行不是命令 echo，才算還在；否則回 `None`（候選已被推翻）。
    pub(crate) fn stdout_with_surviving_candidate(
        &self,
        raw: &str,
        raw_at_candidate: &str,
        decision: &CompletionDecision,
        line_prefix_before_from: Option<&str>,
        tx_boundary_echo_eligible: bool,
    ) -> Option<String> {
        let (cleaned, wraps) = WrapEvidence::clean(raw);
        let candidate = decision.candidate_start..decision.candidate_end;
        if char_range(&cleaned, candidate.clone())
            != char_range(&clean_text_cow(raw_at_candidate), candidate.clone())
        {
            return None;
        }
        let output_start = self.proven_output_start(raw, &cleaned, &wraps, line_prefix_before_from);
        let echo_end = output_start.unwrap_or_else(|| {
            let assumed = tx_boundary_echo_eligible && raw_command_starts_complete_line(raw, self.command);
            if assumed { self.command.chars().count() } else { 0 }
        });
        if candidate.start < echo_end {
            return None;
        }
        let cut = decision.cut_start.map(|start| start..candidate.end);
        Some(self.stdout_without_range(raw, &cleaned, output_start, cut, tx_boundary_echo_eligible).0)
    }

    /// 已結束的文字箭頭雖符合 regex，仍不得完成；期限時須保留輸出並禁止救援。
    pub(crate) fn blocked_intermediate_arrow(&self, raw: &str) -> bool {
        let (cleaned, wraps) = WrapEvidence::clean(raw);
        if !cleaned.ends_with('\n') { return false; }
        let after_echo = find_command_echo(&cleaned, self.command, self.prompt, &wraps,
            &mut EchoSearchMetrics::default()).map_or(0, |echo| echo.after_line);
        // 箭頭否決與 human 脈絡無關；只掃描否決，不計算中間候選。
        classify_prompt_candidates(&PromptClassifierInput {
            raw,
            prompt: self.prompt,
            prompt_evidence: None,
            observed_prompt: None,
            human: CompletionHumanContext::new(false, 0, false),
            raw_half_line: false,
            from: after_echo,
            line_scan: PromptLineScan::ArrowVetoOnly,
        })
        .arrow_line_vetoed
    }

    /// 逾時快照因 epoch／profile 變更而過期無法提交時，依當下生效的 profile 判斷：
    /// 若仍有「已證明行首來源的完整命令 echo（不含 TX 邊界假設）」與其後的 prompt 候選，
    /// 回傳保留尾行的 Uncertain stdout 並抑制救援鍵；否則回傳 None，交由既有 recovery 處理。
    pub(crate) fn stale_timeout_proven_candidate_stdout(
        &self,
        raw: &str,
        human: CompletionHumanContext,
        raw_half_line: bool,
        prompt_evidence: Option<&str>,
        line_prefix_before_from: Option<&str>,
        line_prefix_fresh_for_evidence: bool,
    ) -> Option<String> {
        if raw_half_line {
            return None;
        }
        let (cleaned, wraps) = WrapEvidence::clean(raw);
        if starts_with_multiwrapped_command(&cleaned, self.command, &wraps) {
            return None;
        }
        let raw_echo = find_command_echo(
            &cleaned,
            self.command,
            self.prompt,
            &wraps,
            &mut EchoSearchMetrics::default(),
        );
        let mut echo = raw_echo;
        let mut echo_cleaned = cleaned;
        let mut echo_start_proven = false;
        let mut may_observe_prefix = false;
        if echo.as_ref().is_some_and(|echo| echo.line_start == 0) {
            if let Some(prefix) = line_prefix_before_from {
                let (combined_cleaned, combined_wraps) =
                    WrapEvidence::clean(&[prefix, raw].concat());
                let combined_echo = find_command_echo(
                    &combined_cleaned,
                    self.command,
                    self.prompt,
                    &combined_wraps,
                    &mut EchoSearchMetrics::default(),
                )
                .filter(|echo| echo.line_start == 0);
                if let Some(combined_echo) = combined_echo {
                    echo = Some(combined_echo);
                    echo_cleaned = combined_cleaned;
                    echo_start_proven = true;
                    may_observe_prefix = !human.cross_tx_prefix_blocked
                        && !human.prefix_evidence_blocked
                        && (line_prefix_fresh_for_evidence || prompt_evidence.is_some());
                }
            }
        }
        if let Some(echo) = echo.as_ref() {
            if echo.line_start > 0 {
                echo_start_proven = true;
                may_observe_prefix = !human.prefix_evidence_blocked;
            }
        }
        if !echo_start_proven {
            return None;
        }
        let echo = echo?;
        let observed_literal = if may_observe_prefix {
            echo.prompt_evidence
        } else {
            None
        };
        let observed_prompt = observed_literal
            .and_then(|literal| validate_echo_prompt_prefix(literal, self.prompt));
        let has_candidate = prompt_evidence_tail_range(&echo_cleaned, prompt_evidence)
            .is_some_and(|prompt| prompt.start >= echo.after_line)
            || prompt_evidence_line_start_tail_range(&echo_cleaned, observed_prompt.as_deref())
                .is_some_and(|prompt| prompt.start >= echo.after_line)
            || regex_tail_prompt_candidate_range(&echo_cleaned, self.prompt)
                .is_some_and(|prompt| prompt.line.start >= echo.after_line)
            || echo_tail_prompt_candidate_range(&echo_cleaned, self.prompt)
                .is_some_and(|prompt| prompt.start >= echo.after_line)
            || short_prompt_suffix_range(&echo_cleaned, self.prompt)
                .is_some_and(|prompt| prompt.start >= echo.after_line)
            || prompt_evidence_suffix_range(&echo_cleaned, observed_prompt.as_deref())
                .is_some_and(|prompt| prompt.start >= echo.after_line)
            || prompt_evidence_suffix_range(&echo_cleaned, prompt_evidence)
                .is_some_and(|prompt| prompt.start >= echo.after_line);
        has_candidate.then(|| {
            char_range(&echo_cleaned, echo.after_line..usize::MAX)
                .trim_matches('\n')
                .to_string()
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_snapshot_classified(
        &self,
        raw: &str,
        human: CompletionHumanContext,
        raw_half_line: bool,
        prompt_evidence: Option<&str>,
        trimmed_before_from: bool,
        line_prefix_before_from: Option<&str>,
        line_prefix_fresh_for_evidence: bool,
    ) -> ClassifiedSnapshot {
        let (cleaned, wraps) = WrapEvidence::clean(raw);
        let untrusted_multiwrapped_echo =
            starts_with_multiwrapped_command(&cleaned, self.command, &wraps);
        let raw_echo = (!untrusted_multiwrapped_echo)
            .then(|| {
                find_command_echo(
                    &cleaned,
                    self.command,
                    self.prompt,
                    &wraps,
                    &mut EchoSearchMetrics::default(),
                )
            })
            .flatten();
        let mut echo = raw_echo;
        // 併入邊界前同行前綴時為合併後原文的清理結果，否則直接沿用 `cleaned`；分類器共用同一份文字。
        let mut echo_cleaned = Cow::Borrowed(cleaned.as_str());
        let mut echo_start_proven = false;
        let mut may_observe_prefix = false;
        let mut allow_prefix_heuristic = false;
        if echo.as_ref().is_some_and(|echo| echo.line_start == 0) {
            if let Some(prefix) = line_prefix_before_from {
                let (combined_cleaned, combined_wraps) =
                    WrapEvidence::clean(&[prefix, raw].concat());
                let combined_echo = find_command_echo(
                    &combined_cleaned,
                    self.command,
                    self.prompt,
                    &combined_wraps,
                    &mut EchoSearchMetrics::default(),
                )
                .filter(|echo| echo.line_start == 0);
                if let Some(combined_echo) = combined_echo {
                    echo = Some(combined_echo);
                    echo_cleaned = Cow::Owned(combined_cleaned);
                    echo_start_proven = true;
                    may_observe_prefix = !human.cross_tx_prefix_blocked
                        && !human.prefix_evidence_blocked
                        && (line_prefix_fresh_for_evidence || prompt_evidence.is_some());
                    allow_prefix_heuristic =
                        !human.cross_tx_prefix_blocked && !human.prefix_evidence_blocked;
                }
            }
        }
        if let Some(echo) = echo.as_ref() {
            if echo.line_start > 0 {
                echo_start_proven = true;
                may_observe_prefix = !human.prefix_evidence_blocked;
                allow_prefix_heuristic = !human.prefix_evidence_blocked;
            } else if !echo_start_proven {
                // A command at snapshot offset zero may be cropped output. It can support a
                // completion heuristic, but cannot establish an echo boundary or evidence.
                allow_prefix_heuristic =
                    !human.cross_tx_prefix_blocked && !human.prefix_evidence_blocked;
            }
        }

        if !raw_half_line
            && (echo_start_proven
                || (!human.cross_tx_prefix_blocked && !human.prefix_evidence_blocked))
        {
            if let Some(echo) = echo {
                let observed_literal = if may_observe_prefix {
                    echo.prompt_evidence
                } else {
                    None
                };
                let observed_prompt =
                    observed_literal.and_then(|literal| validate_echo_prompt_prefix(literal, self.prompt));
                let TailPromptCandidates {
                    evidence: existing_range,
                    observed: observed_range,
                    symbol_only: short_line_prompt,
                    regex: tail_candidate,
                    regex_complete: tail_candidate_complete,
                    prompt_like: has_candidate,
                } = classify_tail_prompt(
                    &echo_cleaned, self.prompt, prompt_evidence, observed_prompt.as_deref(), echo.after_line,
                );
                let exact_boundary = if let Some(boundary) = existing_range.clone() {
                    Some((DecisionMethod::ExactLiteral, boundary))
                } else if let Some(boundary) = observed_range.clone() {
                    Some((DecisionMethod::MutualEcho, boundary))
                } else {
                    short_line_prompt.map(|boundary| (DecisionMethod::RegexTail, boundary))
                };
                let snapshot_cleaned_len = cleaned.chars().count();
                let echo_cleaned_len = echo_cleaned.chars().count();
                let echo_prefix_raw = if echo_start_proven
                    && !human.cross_tx_prefix_blocked
                    && !human.prefix_evidence_blocked
                {
                    let prefix = char_slice(&echo_cleaned, echo.line_start..echo._command.start);
                    (!prefix.is_empty()).then_some(prefix)
                } else {
                    None
                };
                let prior_prompt = prompt_evidence.or(echo_prefix_raw.as_deref());
                let output_start = if echo_start_proven {
                    echo.after_line
                } else {
                    0
                };
                let required_rx_was_trimmed = trimmed_before_from;

                if let Some((method, boundary)) = exact_boundary {
                    let body = char_range(&echo_cleaned, output_start..boundary.start);
                    let stdout = if echo_start_proven {
                        strip_repeated_echo_compat(body, self.command)
                    } else {
                        body.trim_matches('\n').to_string()
                    };
                    let learned_prompt = observed_range
                        .filter(|observed| observed.start == boundary.start)
                        .and_then(|_| {
                            observed_prompt
                                .filter(|literal| prompt_evidence != Some(literal.as_str()))
                        });
                    let evaluation = if required_rx_was_trimmed {
                        Evaluation::Partial { stdout }
                    } else {
                        Evaluation::Complete { stdout }
                    };
                    let primary_reason = if method == DecisionMethod::RegexTail {
                        let (tail_line_start, tail_line) = last_line(&echo_cleaned);
                        if boundary.start > tail_line_start {
                            Some(DecisionReason::SymbolSuffix)
                        } else {
                            if prior_prompt.is_some_and(|prev| prev != tail_line) {
                                Some(DecisionReason::PromptChanged)
                            } else {
                                Some(DecisionReason::RegexOnly)
                            }
                        }
                    } else {
                        None
                    };
                    let candidate = map_to_snapshot_cleaned_range(
                        boundary,
                        echo_cleaned_len,
                        snapshot_cleaned_len,
                    );
                    let decision = build_decision(
                        method,
                        primary_reason,
                        !echo_start_proven,
                        required_rx_was_trimmed,
                        candidate.clone(),
                        Some(candidate.start),
                        required_rx_was_trimmed,
                    );
                    return ClassifiedSnapshot {
                        evaluation,
                        learned_prompt,
                        decision: Some(decision),
                        echo_stripped: echo_start_proven,
                        retained_unproven_command_like_prefix: !echo_start_proven,
                    };
                }

                if let Some(candidate) = tail_candidate {
                    let body_start = output_start;
                    let body_end = echo_cleaned_len;
                    if !tail_candidate_complete {
                        return ClassifiedSnapshot {
                            evaluation: Evaluation::Uncertain {
                                stdout: char_range(&echo_cleaned, body_start..body_end)
                                    .trim_matches('\n')
                                    .to_string(),
                            },
                            learned_prompt: None,
                            decision: None,
                            echo_stripped: echo_start_proven,
                            retained_unproven_command_like_prefix: false,
                        };
                    }
                    if !allow_prefix_heuristic {
                        return ClassifiedSnapshot {
                            evaluation: Evaluation::Uncertain {
                                stdout: char_range(&echo_cleaned, body_start..body_end)
                                    .trim_matches('\n')
                                    .to_string(),
                            },
                            learned_prompt: None,
                            decision: None,
                            echo_stripped: echo_start_proven,
                            retained_unproven_command_like_prefix: false,
                        };
                    }

                    let match_starts_line = candidate.matched.start == candidate.line.start;
                    let stdout = if match_starts_line {
                        let body = char_range(&echo_cleaned, body_start..candidate.line.start);
                        if echo_start_proven {
                            strip_repeated_echo_compat(body, self.command)
                        } else {
                            body.trim_matches('\n').to_string()
                        }
                    } else {
                        let body = char_range(&echo_cleaned, body_start..body_end);
                        if echo_start_proven {
                            strip_repeated_echo_compat(body, self.command)
                        } else {
                            body.trim_matches('\n').to_string()
                        }
                    };
                    let partial = required_rx_was_trimmed || !match_starts_line;
                    let evaluation = if partial {
                        Evaluation::Partial { stdout }
                    } else {
                        Evaluation::Complete { stdout }
                    };
                    let primary_reason = if !match_starts_line {
                        let matched_text = char_range(&echo_cleaned, candidate.matched.clone());
                        if prompt_is_symbol_only(matched_text) {
                            DecisionReason::SymbolSuffix
                        } else {
                            DecisionReason::InlineMatch
                        }
                    } else {
                        let tail_line = char_range(&echo_cleaned, candidate.line.clone());
                        if prior_prompt.is_some_and(|prev| prev != tail_line) {
                            DecisionReason::PromptChanged
                        } else {
                            DecisionReason::RegexOnly
                        }
                    };
                    let mapped_candidate = map_to_snapshot_cleaned_range(
                        candidate.line,
                        echo_cleaned_len,
                        snapshot_cleaned_len,
                    );
                    let cut_start = match_starts_line.then_some(mapped_candidate.start);
                    let decision = build_decision(
                        DecisionMethod::RegexTail,
                        Some(primary_reason),
                        !echo_start_proven,
                        required_rx_was_trimmed,
                        mapped_candidate,
                        cut_start,
                        partial,
                    );
                    return ClassifiedSnapshot {
                        evaluation,
                        learned_prompt: None,
                        decision: Some(decision),
                        echo_stripped: echo_start_proven,
                        retained_unproven_command_like_prefix: !echo_start_proven,
                    };
                }

                if !has_candidate {
                    return ClassifiedSnapshot {
                        evaluation: Evaluation::Pending,
                        learned_prompt: None,
                        decision: None,
                        echo_stripped: false,
                        retained_unproven_command_like_prefix: false,
                    };
                }
                return ClassifiedSnapshot {
                    evaluation: Evaluation::Uncertain {
                        stdout: char_range(
                            &echo_cleaned,
                            output_start..echo_cleaned_len,
                        )
                        .trim_matches('\n')
                        .to_string(),
                    },
                    learned_prompt: None,
                    decision: None,
                    echo_stripped: echo_start_proven,
                    retained_unproven_command_like_prefix: false,
                };
            }
        }

        // 無可用 echo 邊界：候選以整份 snapshot 為範圍（無互證字面）。
        let TailPromptCandidates {
            evidence: evidence_tail,
            regex: regex_prompt,
            regex_complete,
            prompt_like,
            ..
        } = classify_tail_prompt(&cleaned, self.prompt, prompt_evidence, None, 0);

        if human.cross_tx_prefix_blocked || human.prefix_evidence_blocked || raw_half_line {
            // human 否決完成；已知字面仍可獨立界定 stdout。
            let stdout = evidence_tail
                .map(|prompt| char_range(&cleaned, 0..prompt.start).trim_matches('\n').to_string())
                .unwrap_or_else(|| cleaned.clone());
            return ClassifiedSnapshot {
                evaluation: Evaluation::Uncertain { stdout },
                learned_prompt: None,
                decision: None,
                echo_stripped: false,
                retained_unproven_command_like_prefix: false,
            };
        }

        let retained_unproven_command_like_prefix = untrusted_multiwrapped_echo
            || starts_with_interrupted_command_echo(&cleaned, self.command);

        if let Some(prompt) = evidence_tail {
            let stdout = char_range(&cleaned, 0..prompt.start)
                .trim_matches('\n')
                .to_string();
            let partial = trimmed_before_from || retained_unproven_command_like_prefix;
            let evaluation = if partial {
                Evaluation::Partial { stdout }
            } else {
                Evaluation::Complete { stdout }
            };
            let decision = build_decision(
                DecisionMethod::ExactLiteral,
                None,
                retained_unproven_command_like_prefix,
                trimmed_before_from,
                prompt.clone(),
                Some(prompt.start),
                partial,
            );
            return ClassifiedSnapshot {
                evaluation,
                learned_prompt: None,
                decision: Some(decision),
                echo_stripped: false,
                retained_unproven_command_like_prefix,
            };
        }

        let (evaluation, decision) = match regex_prompt {
            Some(_) if !regex_complete => (
                Evaluation::Uncertain {
                    stdout: cleaned.trim_matches('\n').to_string(),
                },
                None,
            ),
            Some(prompt) => {
                let match_starts_line = prompt.matched.start == prompt.line.start;
                let stdout = if match_starts_line {
                    char_range(&cleaned, 0..prompt.line.start)
                        .trim_matches('\n')
                        .to_string()
                } else {
                    cleaned.trim_matches('\n').to_string()
                };
                let partial = trimmed_before_from
                    || !match_starts_line
                    || retained_unproven_command_like_prefix;
                let evaluation = if partial {
                    Evaluation::Partial { stdout }
                } else {
                    Evaluation::Complete { stdout }
                };
                let primary_reason = if !match_starts_line {
                    let matched_text = char_range(&cleaned, prompt.matched.clone());
                    if prompt_is_symbol_only(matched_text) {
                        DecisionReason::SymbolSuffix
                    } else {
                        DecisionReason::InlineMatch
                    }
                } else {
                    let tail_line = char_range(&cleaned, prompt.line.clone());
                    if prompt_evidence.is_some_and(|ev| ev != tail_line) {
                        DecisionReason::PromptChanged
                    } else {
                        DecisionReason::RegexOnly
                    }
                };
                let cut_start = match_starts_line.then_some(prompt.line.start);
                let decision = build_decision(
                    DecisionMethod::RegexTail,
                    Some(primary_reason),
                    retained_unproven_command_like_prefix,
                    trimmed_before_from,
                    prompt.line,
                    cut_start,
                    partial,
                );
                (evaluation, Some(decision))
            }
            // 無互證字面且無 regex 尾行時，`prompt_like` 只剩符號 suffix 與 evidence suffix 兩項。
            None if prompt_like => {
                (
                    Evaluation::Uncertain {
                        stdout: cleaned.trim_matches('\n').to_string(),
                    },
                    None,
                )
            }
            None => (Evaluation::Pending, None),
        };
        ClassifiedSnapshot {
            evaluation,
            learned_prompt: None,
            decision,
            echo_stripped: false,
            retained_unproven_command_like_prefix,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn partial_stdout_with_tx_boundary_assumption(
        &self,
        raw: &str,
        human: CompletionHumanContext,
        raw_half_line: bool,
        prompt_evidence: Option<&str>,
        trimmed_before_from: bool,
        line_prefix_before_from: Option<&str>,
        line_prefix_fresh_for_evidence: bool,
        tx_boundary_echo_eligible: bool,
    ) -> String {
        let (evaluation, _) = self.evaluate_snapshot_with_tx_boundary_assumption(
            raw,
            human,
            raw_half_line,
            prompt_evidence,
            trimmed_before_from,
            line_prefix_before_from,
            line_prefix_fresh_for_evidence,
            tx_boundary_echo_eligible,
        );
        match evaluation {
            Evaluation::Complete { stdout }
            | Evaluation::Partial { stdout }
            | Evaluation::Uncertain { stdout } => stdout,
            Evaluation::Pending => {
                let stdout = clean_text(raw).trim_matches('\n').to_string();
                strip_assumed_tx_echo_text(
                    stdout,
                    self.command,
                    tx_boundary_echo_eligible
                        && raw_command_starts_complete_line(raw, self.command),
                )
                .0
            }
        }
    }

    #[cfg(test)]
    fn evaluate(&self, raw: &str, human_tx_seen: bool, raw_half_line: bool) -> Evaluation {
        let (cleaned, _) = clean_text_with_source_ranges(raw);
        let len = cleaned.chars().count();
        let line_start = cleaned
            .chars()
            .enumerate()
            .filter_map(|(index, ch)| (ch == '\n').then_some(index + 1))
            .last()
            .unwrap_or(0);
        let tail = char_slice(&cleaned, line_start..len);
        let evidence = self
            .prompt
            .search(&tail)
            .filter(|matched| matched.start == 0 && matched.end == tail.chars().count())
            .map(|_| tail);
        self.evaluate_snapshot(
            raw,
            CompletionHumanContext::new(human_tx_seen, 0, false),
            raw_half_line,
            evidence.as_deref(),
            false,
            Some(""),
        )
        .0
    }
}

/// 保留既有終端連續回顯相容性：只有完整第一行再次等於命令，且後面仍有輸出時才移除。
/// 不以命令後綴推測，也不會剝除唯一一行恰好等於命令的 stdout。
fn strip_repeated_echo_compat(body: &str, command: &str) -> String {
    let body = body.trim_matches('\n');
    let Some((first, rest)) = body.split_once('\n') else {
        return body.to_string();
    };
    if first == command && !rest.trim_matches('\n').is_empty() {
        rest.trim_matches('\n').to_string()
    } else {
        body.to_string()
    }
}

struct EchoRange {
    /// 清理後 command echo 所在行的真實行首（在 echo snapshot 座標系）。
    line_start: usize,
    /// command 字元範圍（不含 prompt 前綴）。
    _command: Range<usize>,
    /// command echo 結束換行後的第一個字元。
    after_line: usize,
    /// 已確認完整 echo 前方、完整匹配 profile regex 的 prompt 字面。
    prompt_evidence: Option<String>,
}

#[derive(Debug, Default)]
struct EchoSearchMetrics {
    candidate_checks: usize,
    prompt_prefix_checks: usize,
    prefix_scan_chars: usize,
    preprocess_steps: usize,
    lcp_index_slots: usize,
    matcher_steps: usize,
    wrap_range_queries: usize,
    ambiguous_wrap_windows: usize,
    max_wrap_marker_slots: usize,
    max_candidate_len: usize,
}

fn find_command_echo(
    cleaned: &str,
    command: &str,
    prompt: &PyRegex,
    wraps: &WrapEvidence,
    metrics: &mut EchoSearchMetrics,
) -> Option<EchoRange> {
    if command.is_empty() { return None; }
    // 多行命令，或有折行標記而第一行又不是完整回顯時，才需要逐字元索引。
    if command.contains('\n') {
        if !wraps.has_wraps() {
            metrics.preprocess_steps = metrics.preprocess_steps.saturating_add(cleaned.len());
            if !cleaned.contains(command) { return None; }
        }
    } else if !wraps.has_wraps() {
        return find_direct_command_echo(cleaned, command, prompt, metrics);
    } else if let Some(end) = cleaned.find('\n') {
        // 第一行沒有可用的 direct 回顯時，索引搜尋會從頭重做，這裡的工作量另外累計。
        if let Some(echo) = find_direct_command_echo(&cleaned[..=end], command, prompt, metrics) {
            return Some(echo);
        }
    }
    find_command_echo_indexed(cleaned, command, prompt, wraps, metrics)
}

/// 命令回顯前的同行內容是否為可接受的 prompt：regex 命中整段，或命中一端且整段以 prompt 符號結尾。
fn echo_prefix_is_prompt(prefix: &str, prefix_chars: usize, prompt: &PyRegex) -> bool {
    prompt.search(prefix).is_some_and(|matched| {
        (matched.start == 0
            && matched.end > matched.start
            && (matched.end == prefix_chars || has_prompt_ending(prefix)))
            || (matched.end == prefix_chars && has_prompt_ending(prefix))
    })
}

/// 沒有折行的單行命令：逐行檢查行尾是否為完整命令，除命中的 prompt 字面外不配置。
/// 結果與 [`find_command_echo_indexed`] 相同，座標同為字元索引。
fn find_direct_command_echo(
    cleaned: &str,
    command: &str,
    prompt: &PyRegex,
    metrics: &mut EchoSearchMetrics,
) -> Option<EchoRange> {
    metrics.preprocess_steps = metrics.preprocess_steps.saturating_add(cleaned.len());
    let mut offset = 0usize;
    while let Some(length) = cleaned[offset..].find('\n') {
        let line = &cleaned[offset..offset + length];
        metrics.candidate_checks = metrics.candidate_checks.saturating_add(1);
        metrics.matcher_steps = metrics.matcher_steps.saturating_add(1);
        if let Some(prefix) = line.strip_suffix(command) {
            let prefix_chars = prefix.chars().count();
            let valid = prefix.is_empty() || {
                metrics.prompt_prefix_checks = metrics.prompt_prefix_checks.saturating_add(1);
                metrics.prefix_scan_chars = metrics.prefix_scan_chars.saturating_add(prefix_chars);
                echo_prefix_is_prompt(prefix, prefix_chars, prompt)
            };
            if valid {
                let line_start = cleaned[..offset].chars().count();
                let command_start = line_start + prefix_chars;
                let command_end = command_start + command.chars().count();
                return Some(EchoRange {
                    line_start,
                    _command: command_start..command_end,
                    after_line: command_end + 1,
                    prompt_evidence: prompt_evidence_literal_is_identifiable(prefix)
                        .then(|| prefix.to_string()),
                });
            }
        }
        offset += length + 1;
    }
    None
}

#[inline(never)]
fn find_command_echo_indexed(
    cleaned: &str,
    command: &str,
    prompt: &PyRegex,
    wraps: &WrapEvidence,
    metrics: &mut EchoSearchMetrics,
) -> Option<EchoRange> {
    let command_chars: Vec<char> = char_vec(command);
    let chars: Vec<char> = char_vec(cleaned);
    if command_chars.is_empty() {
        return None;
    }
    let reversed_command: Vec<char> = command_chars.iter().rev().copied().collect();
    let reversed_chars: Vec<char> = chars.iter().rev().copied().collect();
    metrics.preprocess_steps = metrics
        .preprocess_steps
        .saturating_add(command_chars.len())
        .saturating_add(chars.len());
    let prefix_lcp = lcp_lengths(&command_chars, &chars, &mut metrics.preprocess_steps);
    let suffix_lcp = lcp_lengths(&reversed_command, &reversed_chars, &mut metrics.preprocess_steps);
    metrics.lcp_index_slots = prefix_lcp.len().saturating_add(suffix_lcp.len());
    let mut line_start_by_char = vec![0usize; chars.len() + 1];
    let mut current_line_start = 0usize;
    for (index, ch) in chars.iter().enumerate() {
        line_start_by_char[index] = current_line_start;
        if *ch == '\n' {
            current_line_start = index + 1;
        }
    }
    line_start_by_char[chars.len()] = current_line_start;
    let mut line_start = 0usize;

    while line_start < chars.len() {
        let line_end = (line_start..chars.len())
            .find(|index| chars[*index] == '\n')
            .unwrap_or(chars.len());
        if line_end < chars.len() {
            metrics.candidate_checks = metrics.candidate_checks.saturating_add(1);
            let mut valid_start =
                |command_start: usize, first_wrap_command_chars: Option<usize>| {
                    if command_start > line_end {
                        return false;
                    }
                    let command_line_start = line_start_by_char[command_start];
                    let prefix_chars = command_start.saturating_sub(command_line_start);
                    if first_wrap_command_chars.is_some_and(|wrapped_chars| {
                        prefix_chars.saturating_add(wrapped_chars) < WRAP_MIN_SEGMENT
                    }) {
                        return false;
                    }
                    if prefix_chars == 0 {
                        if command_start > 0 && wraps.is_wrap_at(command_start - 1, '\n') {
                            let previous_line_start = line_start_by_char[command_start - 1];
                            if previous_line_start == command_start - 1 {
                                return false;
                            }
                        }
                        return true;
                    }
                    metrics.prompt_prefix_checks = metrics.prompt_prefix_checks.saturating_add(1);
                    metrics.prefix_scan_chars =
                        metrics.prefix_scan_chars.saturating_add(prefix_chars);
                    let prefix: String = chars[command_line_start..command_start].iter().collect();
                    echo_prefix_is_prompt(&prefix, prefix_chars, prompt)
                };

            let direct_start = line_end.checked_sub(command_chars.len()).filter(|start| {
                metrics.matcher_steps = metrics.matcher_steps.saturating_add(1);
                prefix_lcp[*start] >= command_chars.len()
            });
            if let Some(command_start) = direct_start.filter(|start| valid_start(*start, None)) {
                return Some(EchoRange {
                    line_start: line_start_by_char[command_start],
                    _command: command_start..line_end,
                    after_line: line_end + 1,
                    prompt_evidence: echo_prompt_prefix(
                        &chars,
                        line_start_by_char[command_start],
                        command_start,
                    ),
                });
            }

            let candidate_len = command_chars.len().saturating_add(1);
            let wrap_start = line_end.saturating_sub(candidate_len);
            metrics.wrap_range_queries = metrics.wrap_range_queries.saturating_add(1);
            let wrap_count = wraps.wrap_count(wrap_start, line_end);
            if wrap_count > 1 {
                metrics.ambiguous_wrap_windows =
                    metrics.ambiguous_wrap_windows.saturating_add(1);
            } else if let Some(marker_position) = wraps.sole_wrap_in(wrap_start, line_end) {
                let mut matcher_metrics = WrappedEchoMatchMetrics::default();
                metrics.max_candidate_len = metrics.max_candidate_len.max(candidate_len);
                let candidate = match_wrapped_echo_ending_at(
                    WrappedEchoCandidate {
                        text: &chars,
                        end: line_end,
                        command: &command_chars,
                        marker_position,
                        prefix_lcp: &prefix_lcp,
                        suffix_lcp: &suffix_lcp,
                    },
                    &mut valid_start,
                    &mut matcher_metrics,
                );
                metrics.matcher_steps = metrics
                    .matcher_steps
                    .saturating_add(matcher_metrics.matcher_steps);
                metrics.max_wrap_marker_slots = metrics
                    .max_wrap_marker_slots
                    .max(matcher_metrics.max_marker_slots);
                if let Some(command_start) = candidate {
                    return Some(EchoRange {
                        line_start: line_start_by_char[command_start],
                        _command: command_start..line_end,
                        after_line: line_end + 1,
                        prompt_evidence: echo_prompt_prefix(
                            &chars,
                            line_start_by_char[command_start],
                            command_start,
                        ),
                    });
                }
            }
        }
        if line_end == chars.len() {
            break;
        }
        line_start = line_end + 1;
    }
    None
}

/// 對 pattern 與 text 的每個起點計算最長共同前綴，使用 Z 演算法確保整體 O(pattern + text)。
fn lcp_lengths(pattern: &[char], text: &[char], operations: &mut usize) -> Vec<usize> {
    let mut sequence = Vec::with_capacity(pattern.len() + 1 + text.len());
    sequence.extend(pattern.iter().copied().map(Some));
    sequence.push(None);
    sequence.extend(text.iter().copied().map(Some));
    *operations = (*operations).saturating_add(sequence.len());

    let mut z = vec![0usize; sequence.len()];
    let (mut left, mut right) = (0usize, 0usize);
    for index in 1..sequence.len() {
        *operations = (*operations).saturating_add(1);
        if index < right {
            z[index] = z[index - left].min(right - index);
        }
        while index + z[index] < sequence.len() {
            *operations = (*operations).saturating_add(1);
            if sequence[z[index]] != sequence[index + z[index]] {
                break;
            }
            z[index] += 1;
        }
        if index + z[index] > right {
            left = index;
            right = index + z[index];
        }
    }

    let text_start = pattern.len() + 1;
    *operations = (*operations).saturating_add(text.len());
    z[text_start..].to_vec()
}

fn echo_prompt_prefix(chars: &[char], line_start: usize, command_start: usize) -> Option<String> {
    let literal: String = chars
        .get(line_start..command_start)?
        .iter()
        .collect();
    prompt_evidence_literal_is_identifiable(&literal).then_some(literal)
}

fn starts_with_multiwrapped_command(cleaned: &str, command: &str, wraps: &WrapEvidence) -> bool {
    // 要跨過兩個以上的折行標記才成立；標記不足時不必比對。
    if command.is_empty() || wraps.len() < 2 {
        return false;
    }
    let mut input = cleaned.chars().enumerate().peekable();
    let mut wrap_count = 0usize;
    for expected in command.chars() {
        while let Some((index, ch)) = input.next_if(|(_, ch)| *ch != expected) {
            if !wraps.is_wrap_at(index, ch) {
                return false;
            }
            wrap_count = wrap_count.saturating_add(1);
        }
        if input.next().is_none() {
            return false;
        }
    }
    wrap_count > 1 && input.next().is_some_and(|(_, ch)| ch == '\n')
}

/// 首行是命令的真前綴且完整 echo 不成立（例如 echo 被非同步輸出打斷）；
/// 不得刪除插入內容重組 echo，保留全部內容並由外層標為 partial=true。
fn starts_with_interrupted_command_echo(cleaned: &str, command: &str) -> bool {
    let Some((first_line, _)) = cleaned.split_once('\n') else {
        return false;
    };
    !first_line.is_empty() && first_line.len() < command.len() && command.starts_with(first_line)
}

fn validate_echo_prompt_prefix(
    literal: String,
    prompt: &PyRegex,
) -> Option<String> {
    let matched = prompt.search(&literal);
    (prompt_evidence_literal_is_identifiable(&literal)
        && matched.is_some_and(|matched| {
            matched.start == 0 && matched.end == literal.chars().count()
        }))
    .then_some(literal)
}

fn prompt_evidence_tail_range(cleaned: &str, evidence: Option<&str>) -> Option<Range<usize>> {
    let (before, literal) = split_prompt_evidence_suffix(cleaned, evidence)?;
    if !ends_at_line_start(before) && !literal.chars().any(char::is_alphanumeric) {
        return None;
    }
    Some(suffix_char_range(before, literal))
}

fn prompt_evidence_line_start_tail_range(
    cleaned: &str,
    evidence: Option<&str>,
) -> Option<Range<usize>> {
    let (before, literal) = split_prompt_evidence_suffix(cleaned, evidence)?;
    ends_at_line_start(before).then(|| suffix_char_range(before, literal))
}

/// 文字尾端恰為 prompt evidence 時，切成（之前的內容、字面）。
fn split_prompt_evidence_suffix<'a>(cleaned: &'a str, evidence: Option<&str>) -> Option<(&'a str, &'a str)> {
    let evidence = evidence.filter(|evidence| !evidence.is_empty())?;
    let before = cleaned.strip_suffix(evidence)?;
    Some((before, &cleaned[before.len()..]))
}

fn prompt_evidence_suffix_range(cleaned: &str, evidence: Option<&str>) -> Option<Range<usize>> {
    split_prompt_evidence_suffix(cleaned, evidence).map(|(before, literal)| suffix_char_range(before, literal))
}

fn ends_at_line_start(before: &str) -> bool {
    before.is_empty() || before.ends_with('\n')
}

fn suffix_char_range(before: &str, suffix: &str) -> Range<usize> {
    let start = before.chars().count();
    start..start + suffix.chars().count()
}

fn raw_command_starts_complete_line(raw: &str, command: &str) -> bool {
    raw.strip_prefix(command).is_some_and(|suffix| {
        suffix.starts_with('\n') || suffix.starts_with("\r\n")
    })
}

fn strip_assumed_tx_echo(
    evaluation: Evaluation,
    command: &str,
    assume_echo: bool,
) -> (Evaluation, bool) {
    match evaluation {
        Evaluation::Complete { stdout } => {
            let (stdout, stripped) = strip_assumed_tx_echo_text(stdout, command, assume_echo);
            (Evaluation::Complete { stdout }, stripped)
        }
        Evaluation::Partial { stdout } => {
            let (stdout, stripped) = strip_assumed_tx_echo_text(stdout, command, assume_echo);
            (Evaluation::Partial { stdout }, stripped)
        }
        Evaluation::Uncertain { stdout } => {
            let (stdout, stripped) = strip_assumed_tx_echo_text(stdout, command, assume_echo);
            (Evaluation::Uncertain { stdout }, stripped)
        }
        Evaluation::Pending => (Evaluation::Pending, false),
    }
}

fn strip_assumed_tx_echo_text(stdout: String, command: &str, assume_echo: bool) -> (String, bool) {
    if !assume_echo || command.is_empty() {
        return (stdout, false);
    }
    let Some(suffix) = stdout.strip_prefix(command) else {
        return (stdout, false);
    };
    if let Some(suffix) = suffix.strip_prefix("\r\n") {
        (suffix.to_string(), true)
    } else if let Some(suffix) = suffix.strip_prefix('\n') {
        (suffix.to_string(), true)
    } else if suffix.is_empty() {
        (String::new(), true)
    } else {
        (stdout, false)
    }
}

/// heuristic 候選須以 prompt 符號結尾；純 U-Boot 箭頭須由完整 match 證明。
fn prefix_prompt_is_complete(cleaned: &str, prompt: &RegexTailPromptPrefix) -> bool {
    let line = char_range(cleaned, prompt.line.clone());
    if !has_prompt_ending(line) {
        return false;
    }

    let without_horizontal_space = line.trim_end_matches([' ', '\t']);
    if !without_horizontal_space.ends_with("=>") {
        return true;
    }

    without_horizontal_space == "=>"
        && prompt.matched.start == prompt.line.start
        && prompt.matched.end == prompt.line.end
}

fn has_prompt_ending(line: &str) -> bool {
    let without_horizontal_space = line.trim_end_matches([' ', '\t']);
    matches!(without_horizontal_space.chars().next_back(), Some('#' | '$' | '>' | '%'))
}

fn prompt_is_symbol_only(literal: &str) -> bool {
    !literal.is_empty()
        && !literal.contains(['\0', '\r', '\n'])
        && !literal.chars().any(char::is_alphanumeric)
        && literal.chars().any(|ch| !ch.is_whitespace())
}

fn short_prompt_suffix_range(cleaned: &str, prompt: &PyRegex) -> Option<Range<usize>> {
    let (line_start, tail) = last_line(cleaned);
    let suffix_min = tail
        .char_indices()
        .rfind(|(_, ch)| ch.is_alphanumeric())
        .map_or(0, |(at, ch)| at + ch.len_utf8());
    let (before, symbols) = tail.split_at(suffix_min);
    let first = line_start + before.chars().count();
    let len = first + symbols.chars().count();
    symbols.char_indices().enumerate().find_map(|(index, (at, _))| {
        let suffix = &symbols[at..];
        let whole = prompt_is_symbol_only(suffix)
            && prompt
                .search(suffix)
                .is_some_and(|matched| matched.start == 0 && matched.end == len - first - index);
        whole.then_some(first + index..len)
    })
}

/// 只觀測尚未換行的最後一行，保存整行範圍及 regex 的實際 match 範圍。
pub(crate) struct RegexTailPromptPrefix {
    line: Range<usize>,
    matched: Range<usize>,
}

fn regex_tail_prompt_candidate_range(
    cleaned: &str,
    prompt: &PyRegex,
) -> Option<RegexTailPromptPrefix> {
    let (line_start, tail) = last_line(cleaned);
    let matched = prompt.search(tail)?;
    (matched.end > matched.start).then(|| {
        RegexTailPromptPrefix {
            line: line_start..line_start + tail.chars().count(),
            matched: line_start + matched.start..line_start + matched.end,
        }
    })
}

/// 判斷 echo 後的 snapshot 是否含 prompt 樣式尾行或符號 suffix。
fn echo_tail_prompt_candidate_range(cleaned: &str, prompt: &PyRegex) -> Option<Range<usize>> {
    // helper 已接受所有非零長度 match；未命中或零長 match 的符號 suffix 必為空。
    regex_tail_prompt_candidate_range(cleaned, prompt).map(|candidate| candidate.line)
}

/// 僅當同行候選足以安全裁切時回傳完成邊界；含英數前綴的候選保留為不確定。
fn echo_tail_prompt_range(cleaned: &str, prompt: &PyRegex) -> Option<Range<usize>> {
    let (line_start, tail) = last_line(cleaned);
    let matched = prompt.search(tail)?;
    let len = tail.chars().count();
    if matched.end != len {
        return None;
    }
    let (prefix, suffix) = tail.split_at(char_index_to_byte(tail, matched.start));
    (prompt_is_symbol_only(suffix)
        && !prefix.chars().any(char::is_alphanumeric)
        && !prefix.trim_end().ends_with('='))
        .then_some(line_start + matched.start..line_start + len)
}

#[inline(never)]
pub(crate) fn char_vec(text: &str) -> Vec<char> {
    if text.is_ascii() {
        // 位元組迭代器長度精確，ASCII 不需逐字解碼或多次擴容。
        text.as_bytes().iter().map(|&byte| char::from(byte)).collect()
    } else {
        text.chars().collect()
    }
}

/// 依字元索引借用一段文字；超出範圍的索引截到文字結尾，語意同 Python 切片。
pub(crate) fn char_range(text: &str, range: Range<usize>) -> &str {
    let end = range.end.max(range.start);
    if text.is_ascii() {
        return &text[range.start.min(text.len())..end.min(text.len())];
    }
    let rest = &text[char_index_to_byte(text, range.start)..];
    &rest[..char_index_to_byte(rest, end - range.start)]
}

pub(crate) fn char_slice(text: &str, range: Range<usize>) -> String {
    char_range(text, range).to_owned()
}

/// 最後一行（尚未換行的內容）的起點字元索引與文字。
fn last_line(text: &str) -> (usize, &str) {
    let (before, tail) = text.split_at(text.rfind('\n').map_or(0, |at| at + 1));
    (before.chars().count(), tail)
}

/// 將 `echo_cleaned`（可能前置了 `line_prefix_before_from`）中的尾端候選座標換算回
/// `clean_text(&snapshot.text)` 座標系；命令 echo 後的換行之後兩者後綴逐字一致。
fn map_to_snapshot_cleaned_range(
    range: Range<usize>,
    echo_cleaned_len: usize,
    snapshot_cleaned_len: usize,
) -> Range<usize> {
    let start = snapshot_cleaned_len.saturating_sub(echo_cleaned_len.saturating_sub(range.start));
    let end = snapshot_cleaned_len.saturating_sub(echo_cleaned_len.saturating_sub(range.end));
    start..end.max(start)
}

fn build_decision(
    method: DecisionMethod,
    primary_reason: Option<DecisionReason>,
    unknown_origin: bool,
    rx_trimmed: bool,
    candidate: Range<usize>,
    cut_start: Option<usize>,
    partial: bool,
) -> CompletionDecision {
    let mut reasons = Vec::new();
    if let Some(reason) = primary_reason {
        reasons.push(reason);
    }
    if unknown_origin && !reasons.contains(&DecisionReason::UnknownOrigin) {
        reasons.push(DecisionReason::UnknownOrigin);
    }
    if rx_trimmed && !reasons.contains(&DecisionReason::RxTrimmed) {
        reasons.push(DecisionReason::RxTrimmed);
    }
    let heuristic = method == DecisionMethod::RegexTail;
    let boundary_proven = !heuristic && reasons.is_empty();
    CompletionDecision {
        method,
        heuristic,
        boundary_proven,
        reasons,
        candidate_start: candidate.start,
        candidate_end: candidate.end,
        cut_start,
        partial,
        candidate_position: CandidatePosition::Tail,
    }
}

/// prompt 候選分類器的輸出位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptCandidateSite {
    /// 候選位於 snapshot 尚未換行的尾行。
    Tail,
    /// 候選位於已換行的完整行（prompt 之後同一批又夾帶 log）。
    Middle,
    /// 沒有可用候選。
    None,
}

/// prompt 候選的種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptCandidateKind {
    /// 與已知 prompt evidence 字面（或 echo 前綴互證的字面）相同。
    Literal,
    /// 不含英數的純符號 prompt（例如 `~ # `）。
    SymbolOnly,
    /// 沒有字面佐證、只由寬鬆 regex 命中的 heuristic 候選。
    RegexHeuristic,
}

/// 完整行掃描範圍（中間候選與 `=>` 行否決只看已換行的完整行）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptLineScan {
    /// 只判斷完整行是否有以 `=>` 結尾（含後面黏 log）的 regex 命中。
    ArrowVetoOnly,
    /// 同時找出最新的中間候選與 `=>` 行否決。
    Full,
}

/// prompt 候選分類器輸入：全為呼叫端提供的資料，分類器不讀時鐘、不做 I/O、不碰 RX 視窗或 rig 狀態。
#[derive(Clone, Copy)]
pub(crate) struct PromptClassifierInput<'a> {
    /// 邊界之後的 RX 原文快照（呼叫端併入邊界前同行前綴時，傳入合併後的原文）。
    pub(crate) raw: &'a str,
    pub(crate) prompt: &'a PyRegex,
    /// 已知的 prompt evidence 字面。
    pub(crate) prompt_evidence: Option<&'a str>,
    /// 由命令 echo 前綴互證的 prompt 字面；有值時不採用純符號尾行候選。
    pub(crate) observed_prompt: Option<&'a str>,
    pub(crate) human: CompletionHumanContext,
    /// human raw 模式仍有未送出換行的半行。
    pub(crate) raw_half_line: bool,
    /// 候選必須落在清理後文字此字元位置（含）之後，通常是命令 echo 行之後的第一個字元。
    pub(crate) from: usize,
    pub(crate) line_scan: PromptLineScan,
}

/// 尾行候選（清理後文字座標）。
pub(crate) struct TailPromptCandidates {
    /// 尾端恰為 prompt evidence 字面（行首，或字面本身含英數）。
    pub(crate) evidence: Option<Range<usize>>,
    /// 尾端恰為行首的互證字面。
    pub(crate) observed: Option<Range<usize>>,
    /// 純符號 prompt 尾行（僅在沒有互證字面時判斷）。
    pub(crate) symbol_only: Option<Range<usize>>,
    /// 寬鬆 regex 命中的尾行。
    pub(crate) regex: Option<RegexTailPromptPrefix>,
    /// `regex` 尾行是否以 prompt 符號結尾且不是 `=>` 箭頭行（不成立時只能視為不確定）。
    pub(crate) regex_complete: bool,
    /// 尾行有 prompt 樣式（含無法安全界定的符號 suffix 與字面 suffix）。
    pub(crate) prompt_like: bool,
}

/// 已換行完整行上的最新候選。
pub(crate) struct MiddlePromptCandidate {
    pub(crate) range: Range<usize>,
    pub(crate) exact_literal: bool,
    pub(crate) kind: PromptCandidateKind,
}

/// prompt 候選分類結果。
pub(crate) struct PromptClassification {
    pub(crate) tail: TailPromptCandidates,
    /// 最新的中間候選；human 脈絡不允許、snapshot 未以換行結尾或未要求完整掃描時為 `None`。
    pub(crate) middle: Option<MiddlePromptCandidate>,
    /// 有完整行以 `=>` 結尾（含 `=>` 後面黏 log）且 regex 命中；這種行不得當成 prompt。
    pub(crate) arrow_line_vetoed: bool,
}

#[cfg_attr(not(test), allow(dead_code))] // 後續批次的 human 行結案判斷會使用摘要。
impl PromptClassification {
    /// 候選位置：尾行優先，其次中間候選。
    pub(crate) fn position(&self) -> PromptCandidateSite {
        if self.tail_kind().is_some() {
            PromptCandidateSite::Tail
        } else if self.middle.is_some() {
            PromptCandidateSite::Middle
        } else {
            PromptCandidateSite::None
        }
    }

    /// 選中候選的種類。
    pub(crate) fn kind(&self) -> Option<PromptCandidateKind> {
        self.tail_kind().or_else(|| self.middle.as_ref().map(|middle| middle.kind))
    }

    fn tail_kind(&self) -> Option<PromptCandidateKind> {
        let tail = &self.tail;
        if tail.evidence.is_some() || tail.observed.is_some() {
            Some(PromptCandidateKind::Literal)
        } else if tail.symbol_only.is_some() {
            Some(PromptCandidateKind::SymbolOnly)
        } else if tail.regex.is_some() && tail.regex_complete {
            Some(PromptCandidateKind::RegexHeuristic)
        } else {
            None
        }
    }
}

/// 中間候選不得跨越任何 human 訊號（含 raw 半行）。
fn middle_candidates_admissible(human: CompletionHumanContext, raw_half_line: bool) -> bool {
    !raw_half_line && human.permits_tx_boundary_echo_assumption()
}

/// 完整行內第一個「prompt 符號＋空白＋非空白」的切點（prompt 之後同一行黏著 log）。
fn prompt_symbol_split(line: &[char]) -> Option<usize> {
    for i in 0..line.len() {
        if matches!(line[i], '#' | '$' | '>' | '%')
            && i + 1 < line.len()
            && matches!(line[i + 1], ' ' | '\t')
        {
            let mut after = i + 1;
            while after < line.len() && matches!(line[after], ' ' | '\t') {
                after += 1;
            }
            if after < line.len() {
                return Some(after);
            }
        }
    }
    None
}

/// 只分類已清理文字的尾行；`from` 為候選起點的下限（字元索引）。
fn classify_tail_prompt(
    cleaned: &str,
    prompt: &PyRegex,
    prompt_evidence: Option<&str>,
    observed_prompt: Option<&str>,
    from: usize,
) -> TailPromptCandidates {
    let evidence =
        prompt_evidence_tail_range(cleaned, prompt_evidence).filter(|range| range.start >= from);
    let observed = prompt_evidence_line_start_tail_range(cleaned, observed_prompt)
        .filter(|range| range.start >= from);
    let symbol_only = observed_prompt
        .is_none()
        .then(|| echo_tail_prompt_range(cleaned, prompt))
        .flatten();
    let tail_regex = regex_tail_prompt_candidate_range(cleaned, prompt);
    let prompt_like = tail_regex.is_some()
        || short_prompt_suffix_range(cleaned, prompt).is_some()
        || prompt_evidence_suffix_range(cleaned, observed_prompt).is_some()
        || prompt_evidence_suffix_range(cleaned, prompt_evidence).is_some();
    let regex = tail_regex.filter(|candidate| candidate.line.start >= from);
    let regex_complete = regex
        .as_ref()
        .is_some_and(|candidate| prefix_prompt_is_complete(cleaned, candidate));
    TailPromptCandidates {
        evidence,
        observed,
        symbol_only,
        regex,
        regex_complete,
        prompt_like,
    }
}

/// prompt 候選分類器（純函式）：依邊界後 RX 原文、prompt regex、可選字面與 human 脈絡，
/// 找出尾端候選、中間候選（prompt 後同一批夾帶 log）、`=>` 行否決，以及純符號 prompt 與寬鬆 regex 候選。
pub(crate) fn classify_prompt_candidates(input: &PromptClassifierInput<'_>) -> PromptClassification {
    let cleaned = clean_text_cow(input.raw);
    let prompt = input.prompt;
    let from = input.from;

    let tail = classify_tail_prompt(&cleaned, prompt, input.prompt_evidence, input.observed_prompt, from);

    let mut middle: Option<(Range<usize>, bool)> = None;
    let mut arrow_line_vetoed = false;
    if cleaned.ends_with('\n') {
        let find_middle = input.line_scan == PromptLineScan::Full
            && middle_candidates_admissible(input.human, input.raw_half_line);
        let chars: Vec<char> = char_vec(&cleaned);
        let mut start = 0;
        for end in 0..chars.len() {
            if chars[end] != '\n' {
                continue;
            }
            if end < from {
                start = end + 1;
                continue;
            }
            let line_chars = &chars[start..end];
            let line: String = line_chars.iter().collect();
            if find_middle {
                if let Some(literal) = input.prompt_evidence.filter(|s| !s.is_empty()) {
                    for (byte, _) in line.match_indices(literal) {
                        let pos = start + line[..byte].chars().count();
                        if pos >= from {
                            let range = pos..pos + literal.chars().count();
                            if middle.as_ref().is_none_or(|(previous, _)| pos >= previous.start) {
                                middle = Some((range, true));
                            }
                        }
                    }
                }
            }
            let split = prompt_symbol_split(line_chars);
            // 先完整行、後切點；否決只看最後一段（有切點時為切點前，否則為完整行）。
            let mut segments = vec![line_chars.len()];
            segments.extend(split);
            let last = segments.len() - 1;
            for (index, segment_end) in segments.into_iter().enumerate() {
                let is_veto_segment = index == last;
                if !find_middle && !is_veto_segment {
                    continue;
                }
                let fragment: String = line_chars[..segment_end].iter().collect();
                let matched = prompt.search(&fragment);
                if is_veto_segment {
                    let text = fragment.trim_end_matches([' ', '\t']);
                    if text.ends_with("=>")
                        && text != "=>"
                        && matched.as_ref().is_some_and(|m| m.end > m.start)
                    {
                        arrow_line_vetoed = true;
                    }
                }
                if !find_middle {
                    continue;
                }
                if let Some(matched) = matched {
                    let candidate = RegexTailPromptPrefix {
                        line: start..start + segment_end,
                        matched: start + matched.start..start + matched.end,
                    };
                    let pos = candidate.line.start;
                    if matched.end > matched.start
                        && candidate.line.start >= from
                        && prefix_prompt_is_complete(&cleaned, &candidate)
                        && middle.as_ref().is_none_or(|(previous, _)| pos > previous.start)
                    {
                        middle = Some((candidate.line, false));
                    }
                }
            }
            start = end + 1;
        }
    }
    let middle = middle.map(|(range, exact_literal)| {
        let kind = if exact_literal {
            PromptCandidateKind::Literal
        } else if prompt_is_symbol_only(char_range(&cleaned, range.clone())) {
            PromptCandidateKind::SymbolOnly
        } else {
            PromptCandidateKind::RegexHeuristic
        };
        MiddlePromptCandidate {
            range,
            exact_literal,
            kind,
        }
    });
    PromptClassification {
        tail,
        middle,
        arrow_line_vetoed,
    }
}

/// `clean_text` 控制序列的解析進度；序列完成之前，已收到的部分仍是可見文字。
#[derive(Clone, Copy, PartialEq, Eq)]
enum EscapeProgress {
    None,
    /// 前一個字元是 ESC（在 `text` 中的起點）。
    Escape(usize),
    /// `ESC [` 之後的參數（序列在 `text` 中的起點）。
    Csi(usize),
}

/// 尚未以 BEL 結束的 OSC（`ESC ]`）。結束時（BEL 或 `ESC \`）自起點以後全部消失，期間被退格刪掉的
/// 起點之前的字元也要復原。
struct OpenOsc {
    start: usize,
    /// 起點之前被期間的退格刪掉的字元，由後往前。
    erased: Vec<char>,
}

/// 逐字元增量版的 [`clean_text`]：任何時刻的 `text` 都等於對目前為止全部原文做 `clean_text`。
struct IncrementalCleaner {
    text: String,
    escape: EscapeProgress,
    osc: Option<OpenOsc>,
}

impl IncrementalCleaner {
    fn new() -> Self {
        Self { text: String::new(), escape: EscapeProgress::None, osc: None }
    }

    /// 丟棄前 `cut` 個位元組；起點已被丟棄的控制序列不再追蹤。
    fn discard_front(&mut self, cut: usize) {
        self.text.drain(..cut);
        self.escape = match self.escape {
            EscapeProgress::Escape(start) if start >= cut => EscapeProgress::Escape(start - cut),
            EscapeProgress::Csi(start) if start >= cut => EscapeProgress::Csi(start - cut),
            _ => EscapeProgress::None,
        };
        self.osc = self.osc.take().filter(|osc| osc.start >= cut).map(|osc| OpenOsc {
            start: osc.start - cut,
            erased: osc.erased,
        });
    }

    /// 吃進一個字元；回傳文字最短曾縮到的長度（沒有刪除時為推入前的長度）。
    fn push(&mut self, ch: char) -> usize {
        // `clean_text` 先移除 CR 才解析控制序列。
        if ch == '\r' {
            return self.text.len();
        }
        let before = self.text.len();
        let escape = std::mem::replace(&mut self.escape, EscapeProgress::None);
        if let Some(osc) = self.osc.as_ref() {
            let terminated = ch == '\u{07}' || (ch == '\\' && matches!(escape, EscapeProgress::Escape(_)));
            if terminated {
                self.text.truncate(osc.start);
                let kept = self.text.len();
                // `ESC \` 可能不是最後一個，起點續留；BEL 則就此結束。
                let osc = self.osc.as_mut().expect("上面已確認");
                while let Some(erased) = osc.erased.pop() {
                    self.text.push(erased);
                }
                osc.start = self.text.len();
                if ch == '\u{07}' {
                    self.osc = None;
                }
                return kept;
            }
        }
        match (escape, ch) {
            (_, '\u{1b}') => {
                self.escape = EscapeProgress::Escape(before);
                self.text.push(ch);
            }
            (EscapeProgress::Escape(start), '[') => {
                self.escape = EscapeProgress::Csi(start);
                self.text.push(ch);
            }
            (EscapeProgress::Csi(start), '0'..='9' | ';' | '?') => {
                self.escape = EscapeProgress::Csi(start);
                self.text.push(ch);
            }
            (EscapeProgress::Csi(start), ch) if ch.is_ascii_alphabetic() => {
                self.text.truncate(start);
                return start;
            }
            (EscapeProgress::Escape(start), ']') => {
                if self.osc.is_none() {
                    self.osc = Some(OpenOsc { start, erased: Vec::new() });
                }
                self.text.push(ch);
            }
            (_, '\u{08}' | '\u{7f}') => {
                let popped = self.text.pop();
                if let (Some(osc), Some(popped)) = (self.osc.as_mut(), popped) {
                    if self.text.len() < osc.start {
                        osc.erased.push(popped);
                        osc.start = self.text.len();
                    }
                }
            }
            (_, '\u{07}') => {}
            (_, ch) => self.text.push(ch),
        }
        before.min(self.text.len())
    }
}

/// 逐批篩選「這一批發布後可能第一次出現合格候選」（BC-30 的 t_c）。
///
/// 對整個視窗做完成判定的成本與視窗大小成正比，不能每批都做。本篩選器依發布順序吃進每一批的原文，只回答
/// 必要條件：回 `false` 的批次一定不合格，回 `true` 者才需要對整個視窗判定（被否決時呼叫 [`deny`](Self::deny)）。
/// 必要條件與 [`classify_prompt_candidates`]、echo 互證逐項對應：
/// - 尾端候選只看清理後的最後一行，而且只有四種：以已知字面結尾；整行等於與命令 echo 互證的字面；整行沒有英數
///   字元（純符號 prompt）；以 `#`、`$`、`>`、`%` 加可選空白結尾且 regex 有比對。都不符合就不必碰整行。
/// - 中間候選只在清理後文字以換行結尾時成立，而且取決於各完整行自己的內容；整個視窗否決過的行之後不會再成立
///   （命令 echo 之後的起點只會往後移），除非退格或控制序列改動了較早的行。
///
/// 成本隨資料量線性成長：清理逐字元進行；每個完整行只檢查一次；尾行短時直接搜尋，長時以可延續的比對狀態
/// （[`LineMatcher`]）逐字元推進，不重跑整行。例外是含 lookaround、反向參照或 `\b` 的自訂 regex 遇上長尾行，
/// 只能每次重跑，由呼叫端以 [`work`](Self::work) 設上限。
pub(crate) struct CandidateScreen<'a> {
    command: &'a str,
    prompt: &'a PyRegex,
    cleaner: IncrementalCleaner,
    /// 尾行在清理後文字中的起點，與最後一個非空白字元之後的位置。
    tail_start: usize,
    ink_end: usize,
    /// 在此之前的完整行已確認不是中間候選、已看過是否為命令 echo。
    checked: usize,
    learned: usize,
    /// 在此之前的完整行已看過行首是否為已學到的 prompt 字面（issue 474）。
    literal_checked: usize,
    /// 逐行看來是候選、卻被整個視窗否決的最早一行（例如在命令 echo 之前）；echo 行若之後被退格改掉，要重新判定。
    denied: Option<usize>,
    /// 尾行最後一個英數字元之後的位置。
    alnum_end: usize,
    /// 出現過終端折行，命令 echo 可能被拆開。
    wrapped: bool,
    previous_raw: char,
    /// 可與命令 echo 互證的 prompt 字面，依位元組長度分組。
    literals: HashMap<usize, Vec<String>>,
    /// 第一行接在 TX 邊界前同一行的內容之後；第一個換行之前以合併後的文字找命令 echo。
    first_line: Option<IncrementalCleaner>,
    /// 退格或控制序列改動過較早的行，已學到的字面不再可靠。
    rewritten: bool,
    /// 長尾行的可延續比對：未建立、不支援，或可用。
    matcher: LongTailMatcher,
    /// 累計工作量：清理與檢查過的字元數，加上可延續比對拜訪過的狀態數。
    work: u64,
}

/// 接在 prompt 之後的內容與命令回顯的關係；略過折行多出的空白與換行，命令自己的空白必須出現。
#[derive(Debug, PartialEq, Eq)]
enum CommandEcho<'t> {
    /// 不是回顯；直接換行、或空白多到不可能是折行者也算。
    No,
    /// 內容比命令短，還看不出來。
    Partial,
    /// 以完整回顯開始；附上回顯之後的內容。
    Complete(&'t str),
}

fn command_echo<'t>(command: &str, text: &'t str) -> CommandEcho<'t> {
    if text.lines().next().is_none_or(|line| line.trim().is_empty()) {
        return CommandEcho::No;
    }
    // 命令本身加上折行處的空白與換行，不會超過這個長度；沒有上限時，之後的空白行會讓每一批都從這裡重看。
    let limit = 4 * command.len() + 64;
    let mut wanted = command.trim().chars().peekable();
    for (at, ch) in text.char_indices() {
        let Some(&next) = wanted.peek() else { return CommandEcho::Complete(&text[at..]) };
        if at > limit {
            return CommandEcho::No;
        }
        if ch == next || (ch.is_whitespace() && next.is_whitespace()) {
            wanted.next();
        } else if !ch.is_whitespace() {
            return CommandEcho::No;
        }
    }
    if wanted.peek().is_none() { CommandEcho::Complete("") } else { CommandEcho::Partial }
}

/// 尾行超過這個長度才改用可延續比對；較短時直接搜尋的成本本來就有界。
const LONG_TAIL_BYTES: usize = if cfg!(test) { 32 } else { 256 };

enum LongTailMatcher {
    Unbuilt,
    Unsupported,
    Ready(Box<LineMatcher>),
}

/// 清理後文字至少保留的位元組數：一定涵蓋整個 RX 視窗（每字元最多 4 bytes）；累積到兩倍時丟棄較早的內容。
const SCREEN_KEEP_BYTES: usize = 4 * crate::resources::RX_WINDOW_MAX_CHARS;

impl<'a> CandidateScreen<'a> {
    /// 由命令 TX 邊界開始；`line_prefix_before_from` 為邊界前同一行已印出的內容。
    pub(crate) fn new(command: &'a str, prompt: &'a PyRegex, line_prefix_before_from: Option<&str>) -> Self {
        let mut screen = Self {
            command,
            prompt,
            cleaner: IncrementalCleaner::new(),
            tail_start: 0,
            ink_end: 0,
            checked: 0,
            learned: 0,
            literal_checked: 0,
            denied: None,
            alnum_end: 0,
            wrapped: false,
            previous_raw: '\n',
            literals: HashMap::new(),
            first_line: None,
            rewritten: false,
            matcher: LongTailMatcher::Unbuilt,
            work: 0,
        };
        if let Some(prefix) = line_prefix_before_from {
            let mut first_line = IncrementalCleaner::new();
            for ch in prefix.chars() {
                first_line.push(ch);
            }
            screen.first_line = Some(first_line);
        }
        screen
    }

    /// 前面的批次已被 RX 視窗裁掉、接不上：重新開始；已學到的字面保留。
    pub(crate) fn restart(&mut self) {
        self.cleaner = IncrementalCleaner::new();
        (self.tail_start, self.ink_end, self.checked, self.learned) = (0, 0, 0, 0);
        self.literal_checked = 0;
        self.alnum_end = 0;
        self.denied = None;
        self.first_line = None;
        self.rewritten = true;
        self.restart_matcher();
        self.previous_raw = '\n';
    }

    /// 到目前為止的累計工作量。
    pub(crate) fn work(&self) -> u64 {
        self.work
    }

    /// human 或 profile 狀態改變：先前被否決的完整行可能不再受否決，下次停在完整行時重新判定。
    pub(crate) fn recheck_denied(&mut self) {
        if let Some(denied) = self.denied.take() {
            self.checked = self.checked.min(denied);
        }
    }

    /// 尚未看過的完整行中，是否有行首就是已學到的 prompt 字面、後面又不是命令回顯者（issue 474）。
    /// 看過的行不再重看；還看不出是不是回顯的那一行留到下次。
    pub(crate) fn literal_line_completed(&mut self, evidence: Option<&str>) -> bool {
        let Some(literal) = evidence.filter(|literal| !literal.is_empty()) else { return false };
        let text = &self.cleaner.text[..self.tail_start];
        let mut at = self.literal_checked.min(self.tail_start);
        self.work += (self.tail_start - at) as u64;
        let mut found = false;
        for line in text[at..].split_inclusive('\n') {
            if line.starts_with(literal) {
                match command_echo(self.command, &text[at + literal.len()..]) {
                    CommandEcho::No => found = true,
                    CommandEcho::Complete(_) => {}
                    CommandEcho::Partial => break,
                }
            }
            at += line.len();
        }
        self.literal_checked = at;
        found
    }

    /// 靜置過或 human 狀態改變：視窗內的字面行下次重新看過。
    pub(crate) fn recheck_literal_lines(&mut self) {
        self.literal_checked = 0;
    }

    fn restart_matcher(&mut self) {
        if let LongTailMatcher::Ready(matcher) = &mut self.matcher {
            matcher.reset();
        }
    }

    /// 整個視窗的判定否決了目前這一批。停在完整行時，到此為止的完整行都不是候選；停在半行時中間候選
    /// 根本沒有被判定，較早的完整行要留到下次停在完整行時再看。
    pub(crate) fn deny(&mut self) {
        if self.cleaner.text.len() == self.tail_start && self.checked < self.tail_start {
            self.denied = Some(self.denied.map_or(self.checked, |denied| denied.min(self.checked)));
            self.checked = self.tail_start;
        }
    }

    /// 只吃進一批原文，不判斷（t_c 已有時）。
    pub(crate) fn absorb(&mut self, text: &str) {
        self.discard_old_lines();
        for ch in text.chars() {
            self.work += 1;
            self.wrapped |= ch == '\r' && matches!(self.previous_raw, '\r' | ' ');
            self.previous_raw = ch;
            if let Some(first_line) = self.first_line.as_mut() {
                first_line.push(ch);
                if ch == '\n' {
                    let line = self.first_line.take().map(|cleaner| cleaner.text).unwrap_or_default();
                    let line = line.trim_end_matches('\n');
                    self.learn_echo_line(line.rsplit('\n').next().unwrap_or(line).to_string());
                } else if first_line.text.len() > SCREEN_KEEP_BYTES {
                    self.first_line = None;
                }
            }
            let shortest = self.cleaner.push(ch);
            self.follow_text(shortest);
        }
    }

    /// 吃進一批原文，回傳這批之後是否可能有合格候選。
    pub(crate) fn push(&mut self, text: &str, evidence: Option<&str>) -> bool {
        self.absorb(text);
        if self.cleaner.text.len() == self.tail_start {
            return self.complete_line_may_be_candidate(evidence);
        }
        if self.ink_end <= self.tail_start {
            return false;
        }
        self.learn_echo_lines();
        self.tail_may_complete(evidence)
    }

    /// 清理後文字改變後更新各個位置；`shortest` 為期間最短的長度。
    fn follow_text(&mut self, shortest: usize) {
        let text = &self.cleaner.text;
        let crossed = shortest < self.tail_start;
        if crossed {
            // 控制序列或退格刪過行首：較早的行重新成為尾行，其內容可能不同，須重新檢查。
            self.tail_start = text.rfind('\n').map_or(0, |at| at + 1);
            let intact = text[..shortest].rfind('\n').map_or(0, |at| at + 1);
            self.checked = self.checked.min(intact).min(self.denied.take().unwrap_or(usize::MAX));
            self.learned = self.learned.min(intact);
            self.literal_checked = self.literal_checked.min(intact);
            self.rewritten = true;
        }
        if shortest < self.ink_end {
            self.ink_end = text[..shortest].trim_end_matches([' ', '\t']).len();
        }
        if shortest < self.alnum_end {
            self.alnum_end = alphanumeric_end(&text[..shortest]);
        }
        let grown = &text[shortest..];
        let ink = grown.trim_end_matches([' ', '\t']).len();
        if ink > 0 {
            self.ink_end = shortest + ink;
        }
        let alnum = alphanumeric_end(grown);
        if alnum > 0 {
            self.alnum_end = shortest + alnum;
        }
        let new_line = text.len() > shortest && text.ends_with('\n');
        if new_line {
            self.tail_start = text.len();
        }
        let rewound = match &self.matcher {
            LongTailMatcher::Ready(matcher) => shortest < self.tail_start + matcher.position(),
            _ => false,
        };
        if crossed || new_line || rewound {
            self.restart_matcher();
        }
    }

    /// 丟棄 RX 視窗早已裁掉的較早內容，避免長時間輸出時無限累積。
    fn discard_old_lines(&mut self) {
        let text = &self.cleaner.text;
        if text.len() <= 2 * SCREEN_KEEP_BYTES {
            return;
        }
        let mut limit = text.len() - SCREEN_KEEP_BYTES;
        while !text.is_char_boundary(limit) {
            limit -= 1;
        }
        let cut = text[..limit].rfind('\n').map_or(limit, |at| at + 1);
        self.cleaner.discard_front(cut);
        if cut > self.tail_start {
            self.restart_matcher();
        }
        for position in
            [&mut self.tail_start, &mut self.ink_end, &mut self.alnum_end, &mut self.checked, &mut self.learned,
                &mut self.literal_checked]
        {
            *position = position.saturating_sub(cut);
        }
        self.denied = self.denied.filter(|denied| *denied >= cut).map(|denied| denied - cut);
    }

    /// 尚未檢查的完整行中是否有中間候選；已確認不是的行不再重看。
    fn complete_line_may_be_candidate(&mut self, evidence: Option<&str>) -> bool {
        while self.checked < self.tail_start {
            let rest = &self.cleaner.text[self.checked..self.tail_start];
            let line = rest.split('\n').next().unwrap_or(rest);
            self.work += line.len() as u64;
            if line_has_middle_candidate(line, self.prompt, evidence) {
                return true;
            }
            self.checked += line.len() + 1;
        }
        false
    }

    fn learn_echo_lines(&mut self) {
        while self.learned < self.tail_start {
            let rest = &self.cleaner.text[self.learned..self.tail_start];
            let line = rest.split('\n').next().unwrap_or(rest).to_string();
            self.learned += line.len() + 1;
            self.learn_echo_line(line);
        }
    }

    /// 命令 echo 行：命令之前的內容若是完整符合 regex 的 prompt，之後重現同一字面即可互證。
    /// 命令折行或本身跨行時，起點所在行只含命令的前半，逐一試所有可能的切法。
    fn learn_echo_line(&mut self, line: String) {
        self.work += line.len() as u64;
        let command = self.command;
        let first = command.split('\n').next().unwrap_or(command);
        let mut prefixes: Vec<&str> = Vec::new();
        for echoed in [command, first] {
            prefixes.extend(line.strip_suffix(echoed));
            if self.wrapped {
                let cuts = echoed.char_indices().map(|(at, _)| at).chain([echoed.len()]).filter(|at| *at > 0);
                for at in cuts {
                    let (head, tail) = echoed.split_at(at);
                    prefixes.extend(line.strip_suffix(head));
                    prefixes.extend(
                        line.strip_suffix(tail)
                            .and_then(|rest| rest.strip_suffix(' '))
                            .and_then(|rest| rest.strip_suffix(head)),
                    );
                }
            }
        }
        for literal in prefixes {
            let known = self.literals.entry(literal.len()).or_default();
            if known.iter().all(|known| known != literal)
                && validate_echo_prompt_prefix(literal.to_string(), self.prompt).is_some()
            {
                known.push(literal.to_string());
            }
        }
    }

    /// 尾行可能構成尾端候選。
    fn tail_may_complete(&mut self, evidence: Option<&str>) -> bool {
        let tail = &self.cleaner.text[self.tail_start..];
        if evidence.is_some_and(|literal| !literal.is_empty() && tail.ends_with(literal))
            || self.literals.get(&tail.len()).is_some_and(|known| known.iter().any(|literal| literal == tail))
        {
            return true;
        }
        let ink = &self.cleaner.text[self.tail_start..self.ink_end];
        let symbols_only = self.alnum_end <= self.tail_start;
        // `=>` 結尾只有整行恰為 `=>` 時才算（見 `prefix_prompt_is_complete`）。
        let prompt_ending = ink.ends_with(['#', '$', '>', '%']) && (ink == "=>" || !ink.ends_with("=>"));
        if !symbols_only && !prompt_ending && !self.rewritten {
            return false;
        }
        if tail.len() > LONG_TAIL_BYTES {
            if matches!(self.matcher, LongTailMatcher::Unbuilt) {
                self.matcher = self
                    .prompt
                    .line_matcher()
                    .map_or(LongTailMatcher::Unsupported, |matcher| LongTailMatcher::Ready(Box::new(matcher)));
            }
            if let LongTailMatcher::Ready(matcher) = &mut self.matcher {
                let before = matcher.work();
                let found = matcher.extend(tail);
                self.work += matcher.work() - before;
                if !(prompt_ending && found.any || found.at_end) {
                    return false;
                }
            }
        }
        self.work += tail.len() as u64;
        let Some(matched) = self.prompt.search(tail) else {
            return false;
        };
        let ends_here = matched.end == tail.chars().count();
        (prompt_ending && matched.end > matched.start)
            || (symbols_only && ends_here)
            || (self.rewritten && matched.start == 0 && ends_here)
    }
}

/// 最後一個英數字元之後的位置；沒有時為 0。
fn alphanumeric_end(text: &str) -> usize {
    text.char_indices()
        .rev()
        .find(|(_, ch)| ch.is_alphanumeric())
        .map_or(0, |(at, ch)| at + ch.len_utf8())
}

/// 單一完整行（清理後、不含換行）是否為中間候選；與 [`classify_prompt_candidates`] 的逐行判斷相同。
fn line_has_middle_candidate(line: &str, prompt: &PyRegex, evidence: Option<&str>) -> bool {
    if evidence.is_some_and(|literal| !literal.is_empty() && line.contains(literal)) {
        return true;
    }
    let chars: Vec<char> = char_vec(line);
    let split = prompt_symbol_split(&chars);
    std::iter::once(chars.len()).chain(split).any(|end| {
        let fragment: String = chars[..end].iter().collect();
        prompt.search(&fragment).is_some_and(|matched| {
            matched.end > matched.start
                && prefix_prompt_is_complete(
                    &fragment,
                    &RegexTailPromptPrefix { line: 0..end, matched: matched.start..matched.end },
                )
        })
    })
}

/// issue 364（BC-27）／G-11：以批 0 prompt 候選分類器判斷單一 RX 片段是否為 prompt 候選。
///
/// `raw_line` 以換行結尾時視為完整行，只採中間候選（prompt 後同一行黏著 log，或整行即 prompt）；
/// 否則視為目前的尾行，只採尾端候選。human 行結案與 BC-22 pending_human 結清共用此判斷，
/// 分類器不讀時鐘、不做 I/O，同一片段永遠得到同一結果。
pub(crate) fn human_line_prompt_candidate(raw_line: &str, prompt: &PyRegex) -> bool {
    let classification = classify_prompt_candidates(&PromptClassifierInput {
        raw: raw_line,
        prompt,
        prompt_evidence: None,
        observed_prompt: None,
        human: CompletionHumanContext::new(false, 0, false),
        raw_half_line: false,
        from: 0,
        line_scan: PromptLineScan::Full,
    });
    if raw_line.ends_with('\n') {
        classification.middle.is_some()
    } else {
        classification.tail_kind().is_some()
    }
}

/// B1：未完成尾行含有可獨立成立的 prompt 前綴，但後續文字使尾端候選不足。
/// 只供 human 在途的掃描記帳；不授予完成候選資格、不改批 0 的完成判定。
pub(crate) fn human_line_reclassified_candidate(raw_line: &str, prompt: &PyRegex) -> bool {
    line_has_middle_candidate(&clean_text(raw_line), prompt, None)
}

/// issue 364 R2：RX 片段清理後是否以完整行結尾（批 0 分類器找中間候選的前提：prompt 後只有完整行）。
///
/// 與 [`classify_prompt_candidates`] 用同一個 `clean_text` 判定，故尾端只有 ANSI 序列或孤立 CR 時與分類器一致。
pub(crate) fn human_line_rx_complete(raw_suffix: &str) -> bool {
    clean_text(raw_suffix).ends_with('\n')
}

/// 只供測試：累計目前執行緒在一段程式內配置的 bytes 與最大一筆（由下方測試配置器回報）。
#[cfg(test)]
pub(crate) mod allocation_bytes {
    thread_local! {
        static TOTAL: std::cell::Cell<Option<(usize, usize)>> = const { std::cell::Cell::new(None) };
    }

    pub(super) fn note(size: usize) {
        TOTAL.with(|probe| {
            if let Some((total, largest)) = probe.get() {
                probe.set(Some((total + size, largest.max(size))));
            }
        });
    }

    /// 執行 `run`，回傳其結果、配置總 bytes 與最大一筆。
    pub(crate) fn measure<T>(run: impl FnOnce() -> T) -> (T, usize, usize) {
        TOTAL.with(|probe| probe.set(Some((0, 0))));
        let value = run();
        let (total, largest) = TOTAL.with(|probe| probe.replace(None)).expect("量測期間不得巢狀使用");
        (value, total, largest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uart_bridge::{RxShared, SnapshotWaitResult};
    use sw_pal::traits::Clock;
    use sw_proto::pyre::{compile, PyFlags};
    use std::time::Duration;

    struct ClassifierAllocationProbe;
    thread_local! {
        // 只記錄本執行緒與原文同長的配置；其他測試執行緒不會影響結果。
        static RAW_COPY_PROBE: std::cell::Cell<Option<(usize, usize)>> = const { std::cell::Cell::new(None) };
        static SLICE_ALLOCATIONS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
    }
    // SAFETY：記錄大小後，所有配置與釋放均原樣委派 System。
    unsafe impl std::alloc::GlobalAlloc for ClassifierAllocationProbe {
        unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
            allocation_bytes::note(layout.size());
            SLICE_ALLOCATIONS.with(|probe| {
                if let Some(count) = probe.get() { probe.set(Some(count + 1)); }
            });
            RAW_COPY_PROBE.with(|probe| {
                if let Some((size, count)) = probe.get() {
                    probe.set(Some((size, count + usize::from(layout.size() == size))));
                }
            });
            unsafe { std::alloc::GlobalAlloc::alloc(&std::alloc::System, layout) }
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
            unsafe { std::alloc::GlobalAlloc::dealloc(&std::alloc::System, ptr, layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, size: usize) -> *mut u8 {
            allocation_bytes::note(size);
            SLICE_ALLOCATIONS.with(|probe| {
                if let Some(count) = probe.get() { probe.set(Some(count + 1)); }
            });
            RAW_COPY_PROBE.with(|probe| {
                if let Some((wanted, count)) = probe.get() {
                    probe.set(Some((wanted, count + usize::from(size == wanted))));
                }
            });
            unsafe { std::alloc::GlobalAlloc::realloc(&std::alloc::System, ptr, layout, size) }
        }
    }
    #[global_allocator]
    static CLASSIFIER_ALLOCATOR: ClassifierAllocationProbe = ClassifierAllocationProbe;

    /// D6／G2：命令完成判定的暫存只能是輸入的小倍數。逐字元位置表、折行表與回顯比對表會放大數十倍，
    /// 而且每張都超過配置器的 mmap 分界，每個命令都要重新映射與缺頁。
    #[test]
    fn prompt_prefixed_echo_evaluation_allocates_a_small_multiple_of_the_output() {
        const PROMPT: &str = "root@prplOS:/# ";
        for (name, row, controls) in [
            ("ASCII", "[12345.678901] wlan0: STA associated (aid 1)\r\n", ""),
            ("行尾空白", "PID USER   COMMAND   \r\n", ""),
            ("多位元組", "訊號強度 🙂 正常\r\n", ""),
            ("控制序列", "[12345.678901] wlan0: STA associated (aid 1)\r\n", "\x1b[0m"),
        ] {
            let evaluator = evaluator("cat 16000", r"(?m)^root@prplOS:.*# ");
            let evaluate = |raw: &str| {
                evaluator.evaluate_snapshot_with_decision(
                    raw, CompletionHumanContext::new(false, 0, false), false, Some(PROMPT), false,
                    Some(PROMPT), true, true,
                )
            };
            // regex 的搜尋快取在第一次使用時建立，先暖機。
            assert!(matches!(evaluate(&format!("cat 16000\r\nx\r\n{controls}{PROMPT}")).0, Evaluation::Complete { .. }));
            let body = row.repeat(16000 / row.len());
            let raw = format!("cat 16000\r\n{body}{controls}{PROMPT}");
            let ((evaluation, _, decision), total, largest) = allocation_bytes::measure(|| evaluate(&raw));
            let expected = body.replace("\r\n", "\n").trim_matches('\n').to_string();
            assert_eq!(evaluation, Evaluation::Complete { stdout: expected }, "{name}");
            assert_eq!(decision.expect("判定").method, DecisionMethod::ExactLiteral, "{name}");
            assert!(largest <= 2 * raw.len(), "{name}：單筆配置 {largest} bytes，輸入 {} bytes", raw.len());
            assert!(total <= 8 * raw.len(), "{name}：判定共配置 {total} bytes，輸入 {} bytes", raw.len());
        }
    }

    /// 改為借用與逐行掃描之前的實作，原樣保留作為對照。
    mod by_char_index {
        use super::super::{char_vec, prompt_is_symbol_only, RegexTailPromptPrefix, WrapEvidence};
        use std::ops::Range;
        use sw_proto::pyre::PyRegex;

        pub(super) fn starts_with_multiwrapped_command(cleaned: &str, command: &str, wraps: &WrapEvidence) -> bool {
            let input: Vec<char> = char_vec(cleaned);
            let command: Vec<char> = char_vec(command);
            if command.is_empty() {
                return false;
            }
            let (mut input_index, mut command_index, mut wrap_count) = (0usize, 0usize, 0usize);
            while command_index < command.len() && input_index < input.len() {
                if input[input_index] == command[command_index] {
                    input_index = input_index.saturating_add(1);
                    command_index = command_index.saturating_add(1);
                } else if wraps.is_wrap_at(input_index, input[input_index]) {
                    input_index = input_index.saturating_add(1);
                    wrap_count = wrap_count.saturating_add(1);
                } else {
                    return false;
                }
            }
            command_index == command.len()
                && wrap_count > 1
                && input.get(input_index) == Some(&'\n')
        }

        pub(super) fn prompt_evidence_suffix_range(cleaned: &str, evidence: Option<&str>) -> Option<Range<usize>> {
            let evidence_chars = char_vec(evidence?);
            if evidence_chars.is_empty() {
                return None;
            }
            let chars = char_vec(cleaned);
            let start = chars.len().checked_sub(evidence_chars.len())?;
            if chars.get(start..)? != evidence_chars {
                return None;
            }
            Some(start..chars.len())
        }

        pub(super) fn prompt_evidence_tail_range(cleaned: &str, evidence: Option<&str>) -> Option<Range<usize>> {
            let range = prompt_evidence_suffix_range(cleaned, evidence)?;
            let chars = char_vec(cleaned);
            let line_start = chars[..range.start]
                .iter()
                .rposition(|ch| *ch == '\n')
                .map_or(0, |index| index + 1);
            if range.start != line_start
                && !chars[range.clone()]
                    .iter()
                    .any(|ch| ch.is_alphanumeric())
            {
                return None;
            }
            Some(range)
        }

        pub(super) fn prompt_evidence_line_start_tail_range(
            cleaned: &str,
            evidence: Option<&str>,
        ) -> Option<Range<usize>> {
            let range = prompt_evidence_suffix_range(cleaned, evidence)?;
            let chars = char_vec(cleaned);
            let line_start = chars[..range.start]
                .iter()
                .rposition(|ch| *ch == '\n')
                .map_or(0, |index| index + 1);
            (range.start == line_start).then_some(range)
        }

        pub(super) fn short_prompt_suffix_range(cleaned: &str, prompt: &PyRegex) -> Option<Range<usize>> {
            let chars = char_vec(cleaned);
            let line_start = chars
                .iter()
                .rposition(|ch| *ch == '\n')
                .map_or(0, |index| index + 1);
            let suffix_start_min = chars[line_start..]
                .iter()
                .rposition(|ch| ch.is_alphanumeric())
                .map_or(line_start, |index| line_start.saturating_add(index + 1));
            for suffix_start in suffix_start_min..chars.len() {
                let suffix: String = chars[suffix_start..].iter().collect();
                if !prompt_is_symbol_only(&suffix) {
                    continue;
                }
                let Some(matched) = prompt.search(&suffix) else {
                    continue;
                };
                if matched.start == 0 && matched.end == suffix.chars().count() {
                    return Some(suffix_start..chars.len());
                }
            }
            None
        }

        pub(super) fn regex_tail_prompt_candidate_range(
            cleaned: &str,
            prompt: &PyRegex,
        ) -> Option<RegexTailPromptPrefix> {
            let len = cleaned.chars().count();
            let line_start = cleaned
                .chars()
                .enumerate()
                .filter_map(|(index, ch)| (ch == '\n').then_some(index + 1))
                .last()
                .unwrap_or(0);
            let tail = char_slice(cleaned, line_start..len);
            let matched = prompt.search(&tail)?;
            (matched.end > matched.start).then_some(
                RegexTailPromptPrefix {
                    line: line_start..len,
                    matched: line_start + matched.start..line_start + matched.end,
                },
            )
        }

        pub(super) fn echo_tail_prompt_range(cleaned: &str, prompt: &PyRegex) -> Option<Range<usize>> {
            let line_start = cleaned
                .chars()
                .enumerate()
                .filter_map(|(index, ch)| (ch == '\n').then_some(index + 1))
                .last()
                .unwrap_or(0);
            let tail = char_slice(cleaned, line_start..cleaned.chars().count());
            let matched = prompt.search(&tail)?;
            if matched.end != tail.chars().count() {
                return None;
            }
            let suffix = char_slice(&tail, matched.start..matched.end);
            let prefix = char_slice(&tail, 0..matched.start);
            (prompt_is_symbol_only(&suffix)
                && !prefix.chars().any(char::is_alphanumeric)
                && !prefix.trim_end().ends_with('='))
                .then_some(line_start + matched.start..cleaned.chars().count())
        }

        pub(super) fn char_slice(text: &str, range: Range<usize>) -> String {
            if text.is_ascii() {
                let start = range.start.min(text.len());
                let end = range.end.max(range.start).min(text.len());
                return text[start..end].to_owned();
            }
            text.chars()
                .skip(range.start)
                .take(range.end.saturating_sub(range.start))
                .collect()
        }
    }

    /// 由片段組成的輸入：涵蓋多位元組、終端控制序列、退格、各種換行與折行標記。
    fn composed_inputs(atoms: &[&str], length: usize) -> Vec<String> {
        let mut inputs = vec![String::new()];
        let mut previous = inputs.clone();
        for _ in 0..length {
            previous = previous
                .iter()
                .flat_map(|head| atoms.iter().map(move |atom| format!("{head}{atom}")))
                .collect();
            inputs.extend(previous.iter().cloned());
        }
        inputs
    }

    #[test]
    fn sparse_wrap_evidence_matches_per_character_sources() {
        let atoms = [
            "a", " ", "中", "\r", "\n", "\r\n", "\r\r\n", "\x08", "\x7f", "\x07", "\x1b[0m", "\x1b[", "\x1b]0;t\x07",
        ];
        let mut wrapped = 0usize;
        for raw in composed_inputs(&atoms, 4) {
            let (cleaned, sources) = clean_text_with_source_ranges(&raw);
            let expected = WrapEvidence::from_raw(&raw, &cleaned, &sources);
            let (text, wraps) = WrapEvidence::clean(&raw);
            assert_eq!(text, cleaned, "{raw:?}");
            assert_eq!(text, clean_text(&raw), "{raw:?}");
            assert_eq!(wraps, expected, "{raw:?}");
            wrapped += usize::from(wraps.has_wraps());
        }
        assert!(wrapped > 1000, "樣本要涵蓋折行：{wrapped}");
    }

    #[test]
    fn borrowed_searches_match_character_index_searches() {
        let atoms = ["ls", "\n", "\r\r\n", " \r", "root@t:/# ", "中🙂# ", "> ", "x"];
        let patterns = [r"(?m)^root@t:.*# ", r"[#>] ?$", r"(?m)^", r"x*", "中🙂# $"];
        let evidences = [None, Some(""), Some("root@t:/# "), Some("> "), Some("中🙂# "), Some("\n> ")];
        let commands = ["ls", "lsls", "中🙂# ls", "x\nls", "ls ls"];
        let prompts = patterns.map(|pattern| compile(pattern, PyFlags(0)).expect("prompt regex"));
        let echo_fields = |echo: Option<EchoRange>| {
            echo.map(|echo| (echo.line_start, echo._command, echo.after_line, echo.prompt_evidence))
        };
        let regex_fields = |tail: Option<RegexTailPromptPrefix>| tail.map(|tail| (tail.line, tail.matched));
        let (mut echoes, mut prefixed) = (0usize, 0usize);
        for raw in composed_inputs(&atoms, 4) {
            let (cleaned, wraps) = WrapEvidence::clean(&raw);
            for evidence in evidences {
                assert_eq!(prompt_evidence_suffix_range(&cleaned, evidence), by_char_index::prompt_evidence_suffix_range(&cleaned, evidence), "{cleaned:?} {evidence:?}");
                assert_eq!(prompt_evidence_tail_range(&cleaned, evidence), by_char_index::prompt_evidence_tail_range(&cleaned, evidence), "{cleaned:?} {evidence:?}");
                assert_eq!(prompt_evidence_line_start_tail_range(&cleaned, evidence), by_char_index::prompt_evidence_line_start_tail_range(&cleaned, evidence), "{cleaned:?} {evidence:?}");
            }
            for command in commands {
                assert_eq!(starts_with_multiwrapped_command(&cleaned, command, &wraps), by_char_index::starts_with_multiwrapped_command(&cleaned, command, &wraps), "{raw:?} {command:?}");
            }
            for prompt in &prompts {
                assert_eq!(short_prompt_suffix_range(&cleaned, prompt), by_char_index::short_prompt_suffix_range(&cleaned, prompt), "{cleaned:?}");
                assert_eq!(echo_tail_prompt_range(&cleaned, prompt), by_char_index::echo_tail_prompt_range(&cleaned, prompt), "{cleaned:?}");
                assert_eq!(regex_fields(regex_tail_prompt_candidate_range(&cleaned, prompt)), regex_fields(by_char_index::regex_tail_prompt_candidate_range(&cleaned, prompt)), "{cleaned:?}");
                for command in commands {
                    let mut metrics = EchoSearchMetrics::default();
                    let actual = echo_fields(find_command_echo(&cleaned, command, prompt, &wraps, &mut metrics));
                    let expected = echo_fields(find_command_echo_indexed(&cleaned, command, prompt, &wraps, &mut EchoSearchMetrics::default()));
                    assert_eq!(actual, expected, "{raw:?} {command:?}");
                    echoes += usize::from(actual.is_some());
                    prefixed += usize::from(actual.is_some_and(|echo| echo.1.start > echo.0) && metrics.lcp_index_slots == 0);
                }
            }
        }
        assert!(echoes > 1000 && prefixed > 100, "樣本要涵蓋回顯：{echoes}／{prefixed}");
    }

    /// D6／G2：含折行的長輸出只要第一行就是完整回顯，不得為其餘輸出建立逐字元索引。
    #[test]
    fn prompt_prefixed_echo_skips_the_output_index_even_with_wraps() {
        let evaluator = evaluator("ps", r"(?m)^root@t:.*# ");
        for row in ["PID USER\r\n", "PID USER   \r\n", "中🙂 \rPID\r\r\n"] {
            let raw = format!("root@t:/# ps\r\n{}root@t:/# ", row.repeat(64));
            let (cleaned, wraps) = WrapEvidence::clean(&raw);
            let mut metrics = EchoSearchMetrics::default();
            let echo = find_command_echo(&cleaned, "ps", evaluator.prompt, &wraps, &mut metrics).expect("回顯");
            assert_eq!((echo._command, echo.after_line), (10..12, 13));
            assert_eq!(echo.prompt_evidence.as_deref(), Some("root@t:/# "));
            assert_eq!(metrics.lcp_index_slots, 0, "{row:?}");
        }
    }

    #[test]
    fn direct_first_line_echo_matches_existing_indexed_search() {
        let fields = |echo: Option<EchoRange>| echo.map(|echo| {
            (echo.line_start, echo._command, echo.after_line, echo.prompt_evidence)
        });
        for command in ["echo x", "中🙂", "", "a\nb"] {
            let evaluator = evaluator(command, r"(?m)^root@t:.*# ");
            for first in [command.to_string(), format!("root@t:/# {command}"), format!("{command}x"), "other".into()] {
                for tail in ["", "data\nroot@t:/# ", "中🙂\n", "\x1b[31mdata\x1b[0m"] {
                    let raw = format!("{first}\r\n{tail}");
                    let (cleaned, ranges) = clean_text_with_source_ranges(&raw);
                    let wraps = WrapEvidence::from_raw(&raw, &cleaned, &ranges);
                    assert_eq!(
                        fields(find_command_echo(&cleaned, command, evaluator.prompt, &wraps, &mut EchoSearchMetrics::default())),
                        fields(find_command_echo_indexed(&cleaned, command, evaluator.prompt, &wraps, &mut EchoSearchMetrics::default())),
                        "命令 {command:?}、輸入 {raw:?}",
                    );
                }
            }
        }
    }

    #[test]
    fn wrapped_echo_without_contiguous_command_keeps_indexed_search() {
        let command = format!("{}{}", "a".repeat(80), "b".repeat(40));
        let raw = format!("{}\r\r\n{}\r\nroot@t:/# ", "a".repeat(80), "b".repeat(40));
        let (cleaned, ranges) = clean_text_with_source_ranges(&raw);
        let wraps = WrapEvidence::from_raw(&raw, &cleaned, &ranges);
        let evaluator = evaluator(&command, r"(?m)^root@t:.*# ");
        assert!(!cleaned.contains(&command));
        assert!(wraps.has_wraps());
        let echo = find_command_echo(&cleaned, &command, evaluator.prompt, &wraps, &mut EchoSearchMetrics::default()).unwrap();
        let indexed = find_command_echo_indexed(&cleaned, &command, evaluator.prompt, &wraps, &mut EchoSearchMetrics::default()).unwrap();
        assert_eq!(echo._command, indexed._command);
        assert_eq!(echo.after_line, indexed.after_line);
        assert_eq!(echo.prompt_evidence, indexed.prompt_evidence);
    }

    #[test]
    fn absent_echo_without_wraps_needs_no_output_index_or_allocation() {
        let raw = format!("{}\nroot@t:/# ", "x".repeat(131072));
        let (cleaned, ranges) = clean_text_with_source_ranges(&raw);
        let wraps = WrapEvidence::from_raw(&raw, &cleaned, &ranges);
        let evaluator = evaluator("cat 131072", r"(?m)^root@t:.*# ");
        let mut metrics = EchoSearchMetrics::default();
        SLICE_ALLOCATIONS.with(|probe| probe.set(Some(0)));
        let echo = find_command_echo(&cleaned, "cat 131072", evaluator.prompt, &wraps, &mut metrics);
        let allocations = SLICE_ALLOCATIONS.with(|probe| probe.replace(None).unwrap());
        assert!(echo.is_none());
        assert_eq!(metrics.lcp_index_slots, 0, "無折行且命令不存在，不需建立索引");
        assert_eq!(allocations, 0, "排除不存在的回顯不需配置");
    }

    #[test]
    fn complete_first_line_echo_needs_no_output_index_or_allocation() {
        let command = "cat 16000";
        let raw = format!("{command}\n{}\nroot@t:/# ", "x".repeat(131072));
        let (cleaned, ranges) = clean_text_with_source_ranges(&raw);
        let wraps = WrapEvidence::from_raw(&raw, &cleaned, &ranges);
        let evaluator = evaluator(command, r"(?m)^root@t:.*# ");
        let mut metrics = EchoSearchMetrics::default();
        SLICE_ALLOCATIONS.with(|probe| probe.set(Some(0)));
        let echo = find_command_echo(&cleaned, command, evaluator.prompt, &wraps, &mut metrics).unwrap();
        let allocations = SLICE_ALLOCATIONS.with(|probe| probe.replace(None).unwrap());
        assert_eq!(echo.line_start, 0);
        assert_eq!(echo._command, 0..command.len());
        assert_eq!(echo.after_line, command.len() + 1);
        assert!(echo.prompt_evidence.is_none());
        assert_eq!(metrics.lcp_index_slots, 0, "完整首行不需索引後續 stdout");
        assert_eq!(allocations, 0, "完整首行不需依 stdout 長度配置");
    }

    #[test]
    fn ascii_character_vector_uses_one_allocation() {
        let input = "x".repeat(131072);
        SLICE_ALLOCATIONS.with(|probe| probe.set(Some(0)));
        let output = char_vec(&input);
        let allocations = SLICE_ALLOCATIONS.with(|probe| probe.replace(None).unwrap());
        assert_eq!(output.len(), input.len());
        assert!(output.iter().all(|&ch| ch == 'x'));
        assert_eq!(allocations, 1, "ASCII 字元陣列應一次配置");
    }

    #[test]
    fn character_vector_matches_unicode_iteration() {
        let ascii: String = (0..=127).map(char::from).collect();
        for text in ["", ascii.as_str(), "中🙂a界", "a\u{301}🙂b"] {
            assert_eq!(char_vec(text), text.chars().collect::<Vec<_>>());
        }
    }

    #[test]
    fn ascii_character_slice_uses_one_allocation() {
        let input = "x".repeat(131072);
        SLICE_ALLOCATIONS.with(|probe| probe.set(Some(0)));
        let output = char_slice(&input, 0..131072);
        let allocations = SLICE_ALLOCATIONS.with(|probe| probe.replace(None).unwrap());
        assert_eq!(output, input);
        assert_eq!(allocations, 1, "ASCII 字元切片應一次配置並複製");
    }

    #[test]
    fn character_slice_matches_codepoint_ranges() {
        for text in ["", "ASCII\0\t\n\u{7f}", "中🙂a界", "a\u{301}🙂b"] {
            for start in [0, 1, 2, 4, 32, usize::MAX] {
                for end in [0, 1, 3, 6, 33, usize::MAX] {
                    let expected: String = text.chars().skip(start).take(end.saturating_sub(start)).collect();
                    assert_eq!(char_slice(text, start..end), expected, "{text:?} {start}..{end}");
                }
            }
        }
    }

    #[test]
    fn c3_t2_classifier_does_not_copy_clean_plain_input() {
        let prompt = compile(r"(?m)^root@t:.*# ", PyFlags(0)).expect("prompt regex");
        // LF 已是乾淨文字；末尾空行避免尾行抽取本身需要一份等長字串。
        for raw in ["plain\n".repeat(257), "純文字🙂\tline\n".repeat(8191)] {
            struct Reset;
            impl Drop for Reset {
                fn drop(&mut self) { RAW_COPY_PROBE.with(|probe| probe.set(None)); }
            }
            let _reset = Reset;
            RAW_COPY_PROBE.with(|probe| probe.set(Some((raw.len(), 0))));
            let result = classify_prompt_candidates(&PromptClassifierInput {
                raw: &raw,
                prompt: &prompt,
                prompt_evidence: None,
                observed_prompt: None,
                human: CompletionHumanContext::new(false, 0, false),
                raw_half_line: false,
                from: 0,
                line_scan: PromptLineScan::Full,
            });
            let copies = RAW_COPY_PROBE.with(|probe| probe.replace(None).unwrap().1);
            assert!(!result.tail.prompt_like);
            assert!(result.middle.is_none());
            assert!(!result.arrow_line_vetoed);
            assert_eq!(copies, 0, "T2 分類器不得配置並複製無須清理的整段原文");
        }
    }

    fn evaluator<'a>(command: &'a str, prompt: &'static str) -> CompletionEvaluator<'a> {
        let prompt_pattern = prompt;
        let prompt = Box::leak(Box::new(
            compile(prompt_pattern, PyFlags(0)).expect("prompt regex"),
        ));
        CompletionEvaluator::new(command, prompt)
    }

    #[test]
    fn bc22_daily_empty_regex_match_is_pending_not_a_candidate() {
        let prompt_pattern = r"(?m)^";
        let prompt = compile(prompt_pattern, PyFlags(0)).expect("empty-match prompt regex");
        assert!(
            regex_tail_prompt_candidate_range("", &prompt).is_none(),
            "空字串的 zero-width match 不得成為尾端 prompt 候選"
        );

        let evaluator = CompletionEvaluator::new("printf X", &prompt);
        let (evaluation, learned) = evaluator.evaluate_snapshot(
            "printf X\r\nOUT\r\n",
            CompletionHumanContext::new(false, 0, false),
            false,
            None,
            false,
            None,
        );
        assert_eq!(evaluation, Evaluation::Pending);
        assert_eq!(learned, None);
    }

    #[test]
    fn bc22_daily_decision_coordinates_use_snapshot_cleaned_frame() {
        // 1. 帶 line_prefix_before_from 與 ANSI：candidate 座標必須落在 clean_text(raw) 座標系
        let ev_cd = evaluator("cd /new", r"(?m)^root@t:.*# ");
        let raw_cd = "cd /new\r\n\x1b[32mOK\x1b[0m\r\nroot@t:/new# ";
        let cleaned_cd = clean_text(raw_cd);
        let (eval, _, dec) = ev_cd.evaluate_snapshot_with_decision(
            raw_cd,
            CompletionHumanContext::new(false, 0, false),
            false,
            Some("root@t:/# "),
            false,
            Some("root@t:/# "),
            true,
            true,
        );
        assert_eq!(eval, Evaluation::Complete { stdout: "OK".into() });
        let dec = dec.expect("應回傳 CompletionDecision");
        assert_eq!(dec.method, DecisionMethod::RegexTail);
        assert!(dec.heuristic);
        assert!(!dec.boundary_proven);
        assert_eq!(dec.reasons, vec![DecisionReason::PromptChanged]);
        assert_eq!(dec.cut_start, Some(dec.candidate_start));
        assert!(!dec.partial);
        assert_eq!(
            char_slice(&cleaned_cd, dec.candidate_start..dec.candidate_end),
            "root@t:/new# "
        );

        // 2. 符號 suffix 保留尾行：cut_start 必為 None，candidate 涵蓋整個尾行
        let ev_rt = evaluator("echo hi", r"(?m)[>#]\s*$");
        let raw_rt = "echo hi\r\nhi\r\nroot@t:/# ";
        let cleaned_rt = clean_text(raw_rt);
        let (eval, _, dec) = ev_rt.evaluate_snapshot_with_decision(
            raw_rt,
            CompletionHumanContext::new(false, 0, false),
            false,
            None,
            false,
            Some("root@t:/# "),
            false,
            true,
        );
        assert_eq!(
            eval,
            Evaluation::Partial {
                stdout: "hi\nroot@t:/# ".into()
            }
        );
        let dec = dec.expect("應回傳 CompletionDecision");
        assert_eq!(dec.method, DecisionMethod::RegexTail);
        assert_eq!(dec.reasons, vec![DecisionReason::SymbolSuffix]);
        assert_eq!(dec.cut_start, None);
        assert!(dec.partial);
        assert_eq!(
            char_slice(&cleaned_rt, dec.candidate_start..dec.candidate_end),
            "root@t:/# "
        );

        // 3. mutual_echo 與 exact_literal：boundary_proven=true, reasons=[]
        let ev_mut = evaluator("pwd", r"(?m)^root@t:.*# ");
        let raw_mut = "pwd\r\n/new\r\nroot@t:/new# ";
        let cleaned_mut = clean_text(raw_mut);
        let (eval, learned, dec) = ev_mut.evaluate_snapshot_with_decision(
            raw_mut,
            CompletionHumanContext::new(false, 0, false),
            false,
            Some("root@t:/# "),
            false,
            Some("root@t:/new# "),
            true,
            true,
        );
        assert_eq!(eval, Evaluation::Complete { stdout: "/new".into() });
        assert_eq!(learned.as_deref(), Some("root@t:/new# "));
        let dec = dec.expect("應回傳 CompletionDecision");
        assert_eq!(dec.method, DecisionMethod::MutualEcho);
        assert!(!dec.heuristic);
        assert!(dec.boundary_proven);
        assert!(dec.reasons.is_empty());
        assert_eq!(dec.cut_start, Some(dec.candidate_start));
        assert_eq!(
            char_slice(&cleaned_mut, dec.candidate_start..dec.candidate_end),
            "root@t:/new# "
        );
    }

    #[test]
    fn i294_r8_snapshot_evaluator_that_finishes_after_deadline_is_timed_out() {
        let clock = sw_pal::fakes::clock::FakeClock::new();
        let rx = RxShared::new(4096, clock.mono_ns());
        let raw = "echo DEADLINE\r\nDEADLINE\r\nroot@t:/# ";
        rx.append(raw.as_bytes(), clock.mono_ns(), 1, 1);
        let evaluator = evaluator("echo DEADLINE", r"(?m)^root@t:/# ");
        let deadline = clock.mono_ns().saturating_add(10);
        let before_human = rx.human_tx_state();
        let before_watermark = rx.watermark();

        let result = rx.wait_for_snapshot_until_from(
            0,
            deadline,
            before_human,
            before_watermark,
            &*clock,
            |snapshot| match evaluator.evaluate(&snapshot.text, false, false) {
                Evaluation::Complete { stdout } | Evaluation::Partial { stdout } => {
                    clock.advance(Duration::from_nanos(10));
                    Some(stdout)
                }
                Evaluation::Pending | Evaluation::Uncertain { .. } => None,
            },
        );

        assert!(
            matches!(result, SnapshotWaitResult::TimedOut { .. }),
            "完整證據雖在 deadline snapshot 內，但 evaluator 跨過截止點才返回，必須 timeout"
        );
    }

    #[test]
    fn complete_echo_and_prefix_prompt_share_snapshot() {
        for (raw, marker) in [
            ("noiseX\x08\x1b[31m\r\r\n", "\r\r\n"),
            ("noiseX\x08\x1b[32m \r", " \r"),
        ] {
            let (cleaned, sources) = clean_text_with_source_ranges(raw);
            assert_eq!(cleaned, clean_text(raw));
            let position = cleaned.chars().count() - 1;
            let source = &sources[position];
            let marker_range = if marker == "\r\r\n" {
                source.start - 1..source.end
            } else {
                source.start..source.end + 1
            };
            assert_eq!(&raw[marker_range], marker);
        }

        let prpl = evaluator("echo x", r"(?m)^root@prplOS:.*# ");
        assert_eq!(
            prpl.evaluate("old human\nroot@prplOS:~# echo x\r\nx\r\nroot@prplOS:~# ", false, false),
            Evaluation::Complete { stdout: "x".into() }
        );

        let speedport = evaluator(
            "echo x",
            r"(?m)^root@Speedport Smart 4 Typ [AB]:[^\r\n#]*#[ \t]*",
        );
        assert_eq!(
            speedport.evaluate(
                "stale human\nroot@Speedport Smart 4 Typ A:~# echo x\r\nx\r\nroot@Speedport Smart 4 Typ A:~# ",
                false,
                false,
            ),
            Evaluation::Complete { stdout: "x".into() }
        );

        let prpl = evaluator("echo x", r"(?m)^root@prplOS:.*# ");
        assert_eq!(
            prpl.evaluate("echo x\r\nfirst\r\nroot@prplOS:~# \r\nmore", false, false),
            Evaluation::Pending,
            "已換行 prompt 後續還有資料時不得完成"
        );
        assert_eq!(
            prpl.intermediate_stdout(
                "echo x\r\nfirst\r\nroot@prplOS:~# \r\nmore\r\n",
                CompletionHumanContext::new(false, 0, false), false, None, Some(""), true,
            ),
            Some("first\nroot@prplOS:~# \nmore".into()),
            "後續資料成為完整行時，line 靜置後可保留中間候選及續印"
        );
        // issue 458 的真實記錄：認不出 echo、沒有已學字面，prompt 與下一行 log 黏在同一行。
        for evidence in [None, Some("root@prplOS:/# ")] {
            assert!(
                evaluator("echo BG", r"(?m)^root@prplOS:.*# ").intermediate_candidate(
                    "EXEC:echo BG\r\nRESULT:echo BG:OK\r\nroot@prplOS:/# KDBG:tick:814\r\nKDBG:tick:815\r\n",
                    CompletionHumanContext::new(false, 0, false), false, evidence, Some(""), true,
                ).is_some_and(|found| found.exact_literal == evidence.is_some()),
                "evidence={evidence:?}"
            );
        }
        let raw = "echo x\r\nfirst\r\nroot@prplOS:~# \r\nmore\r\n";
        let human = CompletionHumanContext::new(false, 0, false);
        let exact = prpl.intermediate_candidate(
            raw, human, false, Some("root@prplOS:~# "), Some(""), true,
        ).expect("完整字面為中間候選");
        assert_eq!(exact.stdout, "first\n\nmore");
        assert_eq!(exact.candidate, 13..28);
        assert_eq!(exact.cut, Some(13..28));
        assert!(exact.exact_literal);
        let regex = prpl.intermediate_candidate(raw, human, false, None, Some(""), true)
            .expect("regex 為中間候選");
        assert_eq!(regex.stdout, "first\nroot@prplOS:~# \nmore");
        assert_eq!(regex.candidate, 13..28);
        assert_eq!(regex.cut, None);
        assert!(!regex.exact_literal);
        assert_eq!(exact.decision(true), CompletionDecision {
            method: DecisionMethod::ExactLiteral, heuristic: true, boundary_proven: true,
            reasons: vec![DecisionReason::QuietSettled, DecisionReason::MiddlePrompt, DecisionReason::PostPromptLines],
            candidate_start: 13, candidate_end: 28, cut_start: Some(13), partial: true,
            candidate_position: CandidatePosition::Middle,
        });
        assert_eq!(regex.decision(false), CompletionDecision {
            method: DecisionMethod::RegexTail, heuristic: true, boundary_proven: false,
            reasons: vec![DecisionReason::RegexOnly, DecisionReason::QuietNotReached,
                DecisionReason::MiddlePrompt, DecisionReason::PostPromptLines],
            candidate_start: 13, candidate_end: 28, cut_start: None, partial: true,
            candidate_position: CandidatePosition::Middle,
        });
        let exact_assumed = prpl.intermediate_candidate(
            raw, human, false, Some("root@prplOS:~# "), None, true,
        ).expect("未證行首的完整字面為 assumed-echo 中間候選");
        assert!(exact_assumed.tx_boundary_echo_assumed);
        assert_eq!(exact_assumed.decision(true), CompletionDecision {
            method: DecisionMethod::ExactLiteral, heuristic: true, boundary_proven: false,
            reasons: vec![DecisionReason::TxBoundaryEchoAssumed, DecisionReason::QuietSettled,
                DecisionReason::MiddlePrompt, DecisionReason::PostPromptLines],
            candidate_start: 13, candidate_end: 28, cut_start: Some(13), partial: true,
            candidate_position: CandidatePosition::Middle,
        });
        let regex_assumed = prpl.intermediate_candidate(
            raw, human, false, None, None, true,
        ).expect("未證行首的 regex 為 assumed-echo 中間候選");
        assert!(regex_assumed.tx_boundary_echo_assumed);
        assert_eq!(regex_assumed.decision(false), CompletionDecision {
            method: DecisionMethod::RegexTail, heuristic: true, boundary_proven: false,
            reasons: vec![DecisionReason::RegexOnly, DecisionReason::TxBoundaryEchoAssumed,
                DecisionReason::QuietNotReached, DecisionReason::MiddlePrompt,
                DecisionReason::PostPromptLines],
            candidate_start: 13, candidate_end: 28, cut_start: None, partial: true,
            candidate_position: CandidatePosition::Middle,
        });
        assert_eq!(
            prpl.evaluate("echo x\r\nfirst\r\nroot@prplOS:~# extra", false, false),
            Evaluation::Uncertain {
                stdout: "first\nroot@prplOS:~# extra".into()
            },
            "缺少固定尾端特徵的行首候選必須保留整行並維持不確定"
        );

        let unanchored = evaluator("echo x", r"root@t:.*# ");
        assert_eq!(
            unanchored.evaluate("echo x\r\nfirst root@t:/# ", false, false),
            Evaluation::Partial {
                stdout: "first root@t:/# ".into()
            },
            "非零 match 完成時須保留整個尾行"
        );
    }

    #[test]
    fn echo_boundary_preserves_command_like_output_lines() {
        let exact = evaluator("cat /tmp/job", r"(?m)^root@t:.*# ");
        assert_eq!(
            exact.evaluate(
                "cat /tmp/job\r\ncat /tmp/job\r\nroot@t:/# ",
                false,
                false,
            ),
            Evaluation::Complete {
                stdout: "cat /tmp/job".into()
            }
        );

        let suffix = evaluator("cat /tmp/job", r"(?m)^root@t:.*# ");
        assert_eq!(
            suffix.evaluate(
                "cat /tmp/job\r\ndiagnostic: cat /tmp/job\r\nnext\r\nroot@t:/# ",
                false,
                false,
            ),
            Evaluation::Complete {
                stdout: "diagnostic: cat /tmp/job\nnext".into()
            }
        );

        let repeated = evaluator("ls", r"(?m)^root@t:.*# ");
        assert_eq!(
            repeated.evaluate("ls\r\nls\r\na b\r\nroot@t:/# ", false, false),
            Evaluation::Complete { stdout: "a b".into() }
        );

        // i1-R2-01 編排者裁決：這是保留的窄範圍相容行為，即使第一行也可能是合法 stdout。
        let documented_compatibility = evaluator("cat /tmp/job", r"(?m)^root@t:.*# ");
        assert_eq!(
            documented_compatibility.evaluate(
                "cat /tmp/job\r\ncat /tmp/job\r\nnext\r\nroot@t:/# ",
                false,
                false,
            ),
            Evaluation::Complete { stdout: "next".into() }
        );

        let arrow = evaluator(
            "cat /tmp/job",
            r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
        );
        let (evaluation, learned) = arrow.evaluate_snapshot(
            "Path => cat /tmp/job\r\nB => ",
            CompletionHumanContext::new(false, 0, false),
            false,
            None,
            false,
            Some(""),
        );
        assert_eq!(learned, None, "=> 輸出不能成為 prompt evidence");
        assert_eq!(
            evaluation,
            Evaluation::Uncertain {
                stdout: "B => ".into()
            }
        );
    }

    #[test]
    fn i294_unanchored_same_line_prompt_suffix_completes_after_echo() {
        let evaluator = evaluator("uname -a", r"(?m)[>#]\s*$");
        let raw = "stale / # \r\nuname -a\r\nRESULT:kernel\r\n/ # ";
        let evaluation = evaluator.evaluate(raw, false, false);
        let Evaluation::Complete { stdout } = evaluation else {
            panic!("完整 echo 後的未錨定同行 prompt suffix 應完成：{evaluation:?}");
        };
        assert!(
            stdout.lines().any(|line| line == "RESULT:kernel"),
            "完成時必須保留命令輸出：{stdout:?}"
        );
        assert!(
            !stdout.contains("stale / #"),
            "完整 echo 前的同型字面不得成為 stdout 或 prompt 候選：{stdout:?}"
        );

        assert_eq!(
            evaluator.evaluate("stale / # ", false, false),
            Evaluation::Partial {
                stdout: "stale / # ".into()
            },
            "無 echo 的符號 suffix 依同一尾行規則完成並保留"
        );
        assert!(
            matches!(evaluator.evaluate(raw, true, true), Evaluation::Uncertain { .. }),
            "human pending 半行不得因同行 prompt suffix 完成"
        );
        assert_eq!(
            evaluator.evaluate("uname -a\r\nRESULT:kernel\r\nPath => ", false, false),
            Evaluation::Uncertain {
                stdout: "RESULT:kernel\nPath => ".into()
            },
            "文字箭頭尾行須保留為不確定輸出"
        );
    }

    #[test]
    fn i294_unanchored_text_suffix_remains_output_after_echo() {
        let evaluator = evaluator("uname -a", r"(?m)[>#]\s*$");
        assert_eq!(
            evaluator.evaluate("uname -a\r\nRESULT:kernel\r\nabc# ", false, false),
            Evaluation::Partial {
                stdout: "RESULT:kernel\nabc# ".into()
            },
            "非零 match 可完成，但須保留完整同行輸出"
        );
    }

    #[test]
    fn wrapped_echo_matching_handles_whitespace_ambiguities() {
        let prompt = r"(?m)^root@t:.*# ";
        let check = |command: &str, echo: &str, expected: Evaluation| {
            let evaluator = evaluator(command, prompt);
            let raw = format!("{echo}\r\nOUT\r\nroot@t:/# ");
            assert_eq!(evaluator.evaluate(&raw, true, false), expected, "{raw:?}");
        };
        let complete = Evaluation::Complete {
            stdout: "OUT".into(),
        };
        let uncertain = |stdout: String| Evaluation::Uncertain { stdout };

        // 命令原有空白正好位於 BusyBox 折行前；原始 ` \r\r\n` 同時符合空白與換行標記。
        let command = format!("echo {} {}", "x".repeat(40), "y".repeat(40));
        let cut = 5 + 40 + 1;
        let echo = format!("{}\r\r\n{}", &command[..cut], &command[cut..]);
        check(&command, &echo, complete.clone());

        // readline 插入空白分別位於命令空白之前、之後。
        let command = format!("echo {} {}", "x".repeat(74), "y".repeat(20));
        let before = 5 + 74;
        for cut in [before, before + 1] {
            let echo = format!("{} \r{}", &command[..cut], &command[cut..]);
            check(&command, &echo, complete.clone());
        }

        // 連續兩個命令空白之間有 readline 插入空白。
        let command = format!("echo {}  {}", "x".repeat(40), "y".repeat(40));
        let cut = 5 + 40 + 1;
        let echo = format!("{} \r{}", &command[..cut], &command[cut..]);
        check(&command, &echo, complete.clone());

        // 預先裁決 1：多次或混用折行無法可靠定位 echo，套用無 echo／human TX 規則。
        let command = format!("echo {} {} {}", "a".repeat(30), "b".repeat(35), "c".repeat(40));
        let echo = format!(
            "{}\r\r\n{} \r{}",
            &command[..25],
            &command[25..60],
            &command[60..]
        );
        let multi_wrap = evaluator(&command, prompt);
        let result = multi_wrap.evaluate(&format!("{echo}\r\nOUT\r\nroot@t:/# "), true, false);
        let Evaluation::Uncertain { stdout } = result else {
            panic!("多次／混用折行必須套用無 echo 降階：{result:?}");
        };
        assert!(stdout.ends_with("OUT"), "無 echo 降階須保留可用輸出：{stdout:?}");

        // 命令第一個字元之前的 readline 標記不是 echo 內折行；最後字元之後的插入空白也不能完成 echo。
        let command = format!("echo {}", "z".repeat(40));
        let leading = format!(" \r{command}");
        check(&command, &leading, uncertain(format!(" {command}\nOUT")));
        let leading_busybox = format!("\r\r\n{command}");
        check(&command, &leading_busybox, uncertain(format!("{command}\nOUT")));
        let trailing_readline = format!("{command} \r");
        check(
            &command,
            &trailing_readline,
            uncertain(format!("{command} \nOUT")),
        );

        // BusyBox 換行在命令最後一個字元之後是完整 echo 的行界線。
        let trailing_busybox = format!("{command}\r\r\n");
        check(&command, &trailing_busybox, complete);
    }

    #[test]
    fn wrap_evidence_uses_the_surviving_source_after_backspace() {
        let raw = "A \r \x08";
        let (cleaned, sources) = clean_text_with_source_ranges(raw);
        assert_eq!(cleaned, "A ");
        assert_eq!(sources, vec![0..1, 1..2]);
        let evidence = WrapEvidence::from_raw(raw, &cleaned, &sources);
        assert!(evidence.is_wrap_at(1, ' '));

        let raw = "A \r\x08 ";
        let (cleaned, sources) = clean_text_with_source_ranges(raw);
        assert_eq!(cleaned, "A ");
        assert_eq!(sources, vec![0..1, 4..5]);
        let evidence = WrapEvidence::from_raw(raw, &cleaned, &sources);
        assert!(!evidence.is_wrap_at(1, ' '));
    }

    #[test]
    fn no_echo_human_tx_is_uncertain_but_clean_no_echo_tail_prompt_completes() {
        let evaluator = evaluator("printf x", r"(?m)^root@prplOS:.*# ");
        assert_eq!(
            evaluator.evaluate("x\nroot@prplOS:~# ", true, false),
            Evaluation::Uncertain { stdout: "x".into() }
        );
        assert_eq!(
            evaluator.evaluate("x\nroot@prplOS:~# ", false, false),
            Evaluation::Complete { stdout: "x".into() }
        );
    }

    #[test]
    fn i294_r2_line_start_prefix_prompt_is_candidate_only_on_open_tail() {
        let prefix_evaluator = evaluator("printf P7_COM_OK", "root@prplOS");
        let open_tail = "\r\nP7_COM_OK\r\nroot@prplOS:/# ";
        assert_eq!(
            prefix_evaluator.evaluate(open_tail, false, false),
            Evaluation::Complete {
                stdout: "P7_COM_OK".into()
            },
            "最後一行從行首匹配 prompt regex 前綴時應完成並保留前段 stdout"
        );

        assert_eq!(
            prefix_evaluator.evaluate("\r\nP7_COM_OK\r\nroot@prplOS:/# \r\n", false, false),
            Evaluation::Pending,
            "已換行結束的 prompt 字面不得成為最後一行候選"
        );
        assert_eq!(
            prefix_evaluator.intermediate_stdout(
                "\r\nP7_COM_OK\r\nroot@prplOS:/# \r\n",
                CompletionHumanContext::new(false, 0, false), false, None, Some(""), false,
            ),
            Some("P7_COM_OK\nroot@prplOS:/# ".into()),
            "一般 line 靜置後保留已換行的 regex-only 中間候選"
        );
        assert_eq!(
            prefix_evaluator.evaluate("\r\nP7_COM_OK\r\noutput root@prplOS:/# ", false, false),
            Evaluation::Partial {
                stdout: "P7_COM_OK\noutput root@prplOS:/# ".into()
            },
            "非行首 prefix 完成時須保留整個尾行"
        );
        assert_eq!(
            prefix_evaluator.evaluate(
                "root@prplOS:/#\r\nprintf P7_COM_OK\r\nP7_COM_OK\r\n",
                false,
                false,
            ),
            Evaluation::Pending,
            "完整命令 echo 前的舊 prompt 字面不得完成命令"
        );

        let human_pending = prefix_evaluator.evaluate_snapshot(
            open_tail,
            CompletionHumanContext::new(true, 0, false),
            true,
            None,
            false,
            Some(""),
        );
        assert!(
            matches!(human_pending.0, Evaluation::Uncertain { .. }),
            "human pending 半行必須保留不確定結果：{human_pending:?}"
        );

        let same_line = evaluator("printf P7_COM_OK", r"[>#]\s*$");
        assert_eq!(
            same_line.evaluate(
                "printf P7_COM_OK\r\nP7_COM_OK\r\n/ # ",
                false,
                false,
            ),
            Evaluation::Complete {
                stdout: "P7_COM_OK\n/ ".into()
            },
            "非行首命中仍交給第 1 項既有同行尾端候選規則"
        );

        let echo_prefix = evaluator("printf P7_COM_OK", "root@prplOS");
        assert_eq!(
            echo_prefix.evaluate(
                "printf P7_COM_OK\r\nP7_COM_OK\r\nroot@prplOS:/# extra",
                false,
                false,
            ),
            Evaluation::Uncertain {
                stdout: "P7_COM_OK\nroot@prplOS:/# extra".into()
            },
            "缺少固定尾端特徵的已知 echo prefix 候選不得完成或裁切"
        );
        assert_eq!(
            echo_prefix.evaluate_snapshot_with_tx_boundary_assumption(
                "printf P7_COM_OK\r\nP7_COM_OK\r\nroot@prplOS",
                CompletionHumanContext::new(false, 0, false),
                false,
                None,
                false,
                None,
                false,
                true,
            ),
            (Evaluation::Uncertain {
                stdout: "P7_COM_OK\nroot@prplOS".into()
            }, None),
            "TX 邊界 echo 假設只剝 stdout，不得建立行首證據或改變分類"
        );
        assert_eq!(
            echo_prefix.evaluate_snapshot(
                "P7_COM_OK\r\nroot@prplOS",
                CompletionHumanContext::new(false, 0, false),
                false,
                None,
                false,
                None,
            ),
            (Evaluation::Uncertain {
                stdout: "P7_COM_OK\nroot@prplOS".into()
            }, None),
            "無 echo 的完整片段匹配仍須套用尾端條件"
        );
    }

    #[test]
    fn raw_half_line_is_not_accepted_as_clean_echo() {
        let evaluator = evaluator("echo x", r"(?m)^root@t:.*# ");
        assert_eq!(
            evaluator.evaluate("root@t:/# echo x\r\nx\r\nroot@t:/# ", true, true),
            Evaluation::Uncertain { stdout: "root@t:/# echo x\nx".into() }
        );
    }

    #[test]
    fn i294_long_rx_echo_search_is_bounded() {
        let started = std::time::Instant::now();
        i294_long_rx_echo_search_deterministic_cases();
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "長 RX 完成判定超過寬鬆上限：{:?}",
            started.elapsed()
        );
    }

    fn i294_long_rx_echo_search_deterministic_cases() {
        let evaluator = evaluator("echo x", r"(?m)^root@t:.*# ");
        let long_line = format!("{}\nroot@t:/# ", "e".repeat(100_000));
        let (cleaned, source_ranges) = clean_text_with_source_ranges(&long_line);
        let wraps = WrapEvidence::from_raw(&long_line, &cleaned, &source_ranges);
        let input_chars = cleaned.chars().count();
        let line_count = cleaned.chars().filter(|ch| *ch == '\n').count() + 1;
        let mut metrics = EchoSearchMetrics::default();
        let _ = find_command_echo(
            &cleaned,
            "echo x",
            evaluator.prompt,
            &wraps,
            &mut metrics,
        );
        assert!(
            metrics.candidate_checks <= line_count * 2,
            "每行至多檢查行首與 prompt 後起點：{metrics:?}"
        );
        assert!(
            metrics.prompt_prefix_checks <= line_count,
            "prompt 前綴每行只檢查一次：{metrics:?}"
        );
        assert!(
            metrics.prefix_scan_chars <= input_chars,
            "prompt 前綴總掃描字元數不得超過 RX 輸入長度：{metrics:?}"
        );
        assert!(
            metrics.matcher_steps <= metrics.candidate_checks * "echo x".chars().count(),
            "無折行時 matcher 工作量須受候選數 × 命令長度限制：{metrics:?}"
        );

        assert_eq!(
            evaluator.evaluate(&long_line, false, false),
            Evaluation::Complete {
                stdout: "e".repeat(100_000)
            }
        );

        let short_lines = (0..2_000)
            .map(|index| format!("e{index}\n"))
            .collect::<String>()
            + "root@t:/# ";
        assert_eq!(
            evaluator.evaluate(&short_lines, false, false),
            Evaluation::Complete {
                stdout: short_lines.trim_end_matches("root@t:/# ").trim_end_matches('\n').to_string()
            }
        );
        let candidates_then_echo = format!(
            "{}root@t:/# echo x\r\nx\r\nroot@t:/# ",
            "e\n".repeat(2_000)
        );
        let (cleaned, source_ranges) = clean_text_with_source_ranges(&candidates_then_echo);
        let wraps = WrapEvidence::from_raw(&candidates_then_echo, &cleaned, &source_ranges);
        let mut late_echo_metrics = EchoSearchMetrics::default();
        let line_count = cleaned.chars().filter(|ch| *ch == '\n').count() + 1;
        let echo = find_command_echo(
            &cleaned,
            "echo x",
            evaluator.prompt,
            &wraps,
            &mut late_echo_metrics,
        );
        assert!(echo.is_some(), "大量前置候選後仍須找到行尾直接 echo");
        assert!(
            late_echo_metrics.candidate_checks <= line_count,
            "每個行尾至多檢查一次：{late_echo_metrics:?}"
        );
        assert!(
            late_echo_metrics.prompt_prefix_checks <= line_count,
            "每個候選起點的 prompt 前綴只掃描一次：{late_echo_metrics:?}"
        );
        assert_eq!(
            evaluator.evaluate(&candidates_then_echo, false, false),
            Evaluation::Complete { stdout: "x".into() }
        );
        assert_eq!(
            evaluator.evaluate("human residue\nroot@t:/# ", true, false),
            Evaluation::Uncertain {
                stdout: "human residue".into()
            }
        );
    }

    #[test]
    fn i294_r8_ambiguous_fold_search_has_linear_work_bound() {
        let prompt = r"(?m)^root@t:/# ";
        for command_len in [40usize, 100, 200, 400] {
            let command = format!("X{}", " ".repeat(command_len - 1));
            let hostile_line = " \r".repeat(command_len * 2);
            let raw = format!("{hostile_line}\r\nOUT\r\nroot@t:/# ");
            let evaluator = evaluator(&command, prompt);
            let (cleaned, source_ranges) = clean_text_with_source_ranges(&raw);
            let wraps = WrapEvidence::from_raw(&raw, &cleaned, &source_ranges);
            let mut metrics = EchoSearchMetrics::default();
            let _ = find_command_echo(
                &cleaned,
                &command,
                evaluator.prompt,
                &wraps,
                &mut metrics,
            );
            let input_chars = cleaned.chars().count();
            let linear_budget = 16 * (input_chars + command.chars().count());
            let counted_operations = metrics
                .candidate_checks
                .saturating_add(metrics.prefix_scan_chars)
                .saturating_add(metrics.preprocess_steps)
                .saturating_add(metrics.matcher_steps)
                .saturating_add(metrics.wrap_range_queries);
            assert!(
                counted_operations <= linear_budget,
                "行掃描、prompt 前綴、matcher 與折行索引查詢須受輸入與命令長度線性限制：len={command_len}, budget={linear_budget}, operations={counted_operations}, {metrics:?}"
            );
            assert!(
                wraps.index_slots() <= 3 * (input_chars + 1),
                "折行索引配置須為輸入長度線性上界：len={command_len}, input={input_chars}, slots={}, {metrics:?}",
                wraps.index_slots()
            );
            assert!(
                metrics.lcp_index_slots <= 2 * input_chars,
                "LCP 索引空間須為輸入長度線性上界：input={input_chars}, slots={}, {metrics:?}",
                metrics.lcp_index_slots
            );
            assert!(
                metrics.max_wrap_marker_slots <= 1,
                "折行 matcher 只保留一個候選插入點：{metrics:?}"
            );
            assert!(
                metrics.max_candidate_len <= command_len + 1,
                "matcher 暫存候選不得超過命令長度加一：{metrics:?}"
            );
            assert!(
                metrics.ambiguous_wrap_windows > 0,
                "800 個重複 readline 標記中，含多個標記的候選必須降階：{metrics:?}"
            );
            assert!(
                matches!(evaluator.evaluate(&raw, true, false), Evaluation::Uncertain { .. }),
                "大量有局部標記的候選不得被誤認為 echo：len={command_len}"
            );
        }

        let command = format!("X{}", " ".repeat(399));
        let many_short_lines = format!("{}root@t:/# ", "x\n".repeat(2_000));
        let evaluator = evaluator(&command, r"(?m)^root@t:/# ");
        let (cleaned, source_ranges) = clean_text_with_source_ranges(&many_short_lines);
        let wraps = WrapEvidence::from_raw(&many_short_lines, &cleaned, &source_ranges);
        let mut metrics = EchoSearchMetrics::default();
        let _ = find_command_echo(
            &cleaned,
            &command,
            evaluator.prompt,
            &wraps,
            &mut metrics,
        );
        let input_chars = cleaned.chars().count();
        let counted_operations = metrics
            .candidate_checks
            .saturating_add(metrics.prefix_scan_chars)
            .saturating_add(metrics.preprocess_steps)
            .saturating_add(metrics.matcher_steps)
            .saturating_add(metrics.wrap_range_queries);
        assert!(
            counted_operations <= 16 * (input_chars + command.chars().count()),
            "無折行的短行集合仍須線性：operations={counted_operations}, input={input_chars}, {metrics:?}"
        );
        assert!(
            wraps.index_slots() <= 3 * (input_chars + 1),
            "大量短行的索引記憶體須為輸入長度線性：input={input_chars}, slots={}",
            wraps.index_slots()
        );
        assert!(metrics.lcp_index_slots <= 2 * input_chars);
    }

    #[test]
    fn i294_r9_direct_echo_search_has_linear_work_bound() {
        let prompt = r"(?m)^root@t:/# ";
        for command_len in [40usize, 100, 200, 400, 800, 1_600] {
            let command = "a".repeat(command_len);
            let raw = format!("{}b{}", "a".repeat(command_len - 1), "\n".repeat(command_len));
            let evaluator = evaluator(&command, prompt);
            let (cleaned, source_ranges) = clean_text_with_source_ranges(&raw);
            let wraps = WrapEvidence::from_raw(&raw, &cleaned, &source_ranges);
            let mut metrics = EchoSearchMetrics::default();
            let echo = find_command_echo(
                &cleaned,
                &command,
                evaluator.prompt,
                &wraps,
                &mut metrics,
            );
            assert!(echo.is_none(), "不一致的直接比對輸入不得找到 echo：len={command_len}");

            let input_chars = cleaned.chars().count();
            let operation_count = metrics
                .candidate_checks
                .saturating_add(metrics.prompt_prefix_checks)
                .saturating_add(metrics.prefix_scan_chars)
                .saturating_add(metrics.preprocess_steps)
                .saturating_add(metrics.matcher_steps)
                .saturating_add(metrics.wrap_range_queries);
            let linear_budget = 16 * (input_chars + command_len);
            assert!(
                operation_count <= linear_budget,
                "直接 echo 候選比對須有線性操作上界：command_len={command_len}, input={input_chars}, budget={linear_budget}, operations={operation_count}, {metrics:?}"
            );
            assert!(
                metrics.lcp_index_slots <= 2 * input_chars,
                "直接比對索引空間須為輸入長度線性：command_len={command_len}, input={input_chars}, slots={}, {metrics:?}",
                metrics.lcp_index_slots
            );
            assert!(
                wraps.index_slots() <= 3 * (input_chars + 1),
                "來源索引空間須為輸入長度線性：command_len={command_len}, input={input_chars}, slots={}, {metrics:?}",
                wraps.index_slots()
            );
        }
    }

    #[test]
    fn i294_end_anchored_prompt_prefix_keeps_echo_stdout_boundary() {
        let evaluator = evaluator("echo x", r"(?m)^root@t:/# $");
        assert_eq!(
            evaluator.evaluate("root@t:/# echo x\r\nx\r\nroot@t:/# ", false, false),
            Evaluation::Complete { stdout: "x".into() }
        );
    }

    #[test]
    fn bc22_daily_row_057_long_rx_echo_search_work_bounds() {
        i294_long_rx_echo_search_deterministic_cases();
        i294_r8_ambiguous_fold_search_has_linear_work_bound();
        i294_r9_direct_echo_search_has_linear_work_bound();
    }

    /// V051-5e51be4-1：實際採用 TX 邊界 echo 假設剝除首行時，META 原因必須是
    /// `tx_boundary_echo_assumed`、`heuristic=true`、`boundary_proven=false`，且不得為
    /// `unknown_origin` 或 `mutual_echo`；未剝除時則維持 `unknown_origin` 與既有 heuristic 語意。
    #[test]
    fn bc22_daily_tx_boundary_echo_assumed_sets_reason_and_heuristic() {
        let prompt_re = compile(r"(?m)^root@t:.*# ", PyFlags(0)).expect("prompt regex");
        let eval = CompletionEvaluator::new("printf X", &prompt_re);
        let raw = "printf X\r\nX\r\nroot@t:/# ";
        let human = CompletionHumanContext::new(false, 0, false);

        // (1) regex_tail + 採用 TX 邊界 echo 假設
        let (res, learned, decision) = eval.evaluate_snapshot_with_decision(
            raw, human, false, None, false, None, false, true,
        );
        assert_eq!(res, Evaluation::Complete { stdout: "X".into() });
        assert_eq!(learned, None);
        let d = decision.expect("應產出 decision");
        assert_eq!(d.method, DecisionMethod::RegexTail);
        assert!(d.heuristic);
        assert!(!d.boundary_proven);
        assert_eq!(
            d.reasons,
            vec![
                DecisionReason::RegexOnly,
                DecisionReason::TxBoundaryEchoAssumed
            ]
        );
        assert!(!d.reasons.contains(&DecisionReason::UnknownOrigin));
        assert_eq!(d.cut_start, Some(d.candidate_start));
        assert!(!d.partial);

        // (2) exact_literal + 採用 TX 邊界 echo 假設（有 E=P 但無行首前綴）
        let (res, learned, decision) = eval.evaluate_snapshot_with_decision(
            raw,
            human,
            false,
            Some("root@t:/# "),
            false,
            None,
            false,
            true,
        );
        assert_eq!(res, Evaluation::Complete { stdout: "X".into() });
        assert_eq!(learned, None);
        let d = decision.expect("應產出 decision");
        assert_eq!(d.method, DecisionMethod::ExactLiteral);
        assert!(
            d.heuristic,
            "exact_literal 採用 TX 邊界 echo 假設剝除首行時 heuristic 必須為 true"
        );
        assert!(!d.boundary_proven);
        assert_eq!(d.reasons, vec![DecisionReason::TxBoundaryEchoAssumed]);
        assert!(!d.reasons.contains(&DecisionReason::UnknownOrigin));
        assert_eq!(d.cut_start, Some(d.candidate_start));
        assert!(!d.partial);

        // (3) 反例：tx_boundary_echo_eligible=false 未剝除首行 → 保留 unknown_origin 與 partial=true
        let (res, _, decision) = eval.evaluate_snapshot_with_decision(
            raw,
            human,
            false,
            Some("root@t:/# "),
            false,
            None,
            false,
            false,
        );
        assert_eq!(
            res,
            Evaluation::Partial {
                stdout: "printf X\nX".into()
            }
        );
        let d = decision.expect("應產出 decision");
        assert_eq!(d.method, DecisionMethod::ExactLiteral);
        assert!(!d.heuristic);
        assert!(!d.boundary_proven);
        assert_eq!(d.reasons, vec![DecisionReason::UnknownOrigin]);
        assert!(!d.reasons.contains(&DecisionReason::TxBoundaryEchoAssumed));
        assert!(d.partial);
    }


    fn classify(
        raw: &str,
        prompt: &str,
        prompt_evidence: Option<&str>,
        from: usize,
        raw_half_line: bool,
    ) -> PromptClassification {
        let prompt = compile(prompt, PyFlags(0)).expect("prompt regex");
        classify_prompt_candidates(&PromptClassifierInput {
            raw,
            prompt: &prompt,
            prompt_evidence,
            observed_prompt: None,
            human: CompletionHumanContext::new(false, 0, false),
            raw_half_line,
            from,
            line_scan: PromptLineScan::Full,
        })
    }

    #[test]
    fn classifier_tail_literal_candidate() {
        // `printf X\n` 共 9 字元，echo 之後才算候選。
        let c = classify("printf X\r\nX\r\nroot@t:/# ", r"(?m)^root@t:.*# ", Some("root@t:/# "), 9, false);
        assert_eq!(c.position(), PromptCandidateSite::Tail);
        assert_eq!(c.kind(), Some(PromptCandidateKind::Literal));
        assert_eq!(c.tail.evidence, Some(11..21));
        assert!(c.middle.is_none());
        assert!(!c.arrow_line_vetoed);
    }

    #[test]
    fn classifier_middle_candidate_followed_by_log() {
        let raw = "printf X\r\nX\r\nroot@t:/# KDBG:tick:0\r\nKDBG:tick:1\r\n";
        let c = classify(raw, r"(?m)^root@t:.*# ", Some("root@t:/# "), 9, false);
        assert_eq!(c.position(), PromptCandidateSite::Middle);
        assert_eq!(c.kind(), Some(PromptCandidateKind::Literal));
        let middle = c.middle.as_ref().expect("中間候選");
        assert_eq!(middle.range, 11..21);
        assert!(middle.exact_literal);
        assert!(!c.arrow_line_vetoed);

        // 沒有字面時，prompt 符號後的切點仍可由寬鬆 regex 認出中間候選。
        let c = classify(raw, r"(?m)^root@t:.*# ", None, 9, false);
        assert_eq!(c.position(), PromptCandidateSite::Middle);
        assert_eq!(c.kind(), Some(PromptCandidateKind::RegexHeuristic));
        assert_eq!(c.middle.as_ref().map(|m| m.range.clone()), Some(11..21));

        // 中間候選不得跨越 human 訊號（raw 半行）。
        let c = classify(raw, r"(?m)^root@t:.*# ", Some("root@t:/# "), 9, true);
        assert_eq!(c.position(), PromptCandidateSite::None);
        assert!(c.middle.is_none());
    }

    #[test]
    fn classifier_arrow_line_is_vetoed() {
        let c = classify("get X\r\nX.Timeout => \r\n", r"(?m)[>#]\s*$", None, 6, false);
        assert!(c.arrow_line_vetoed, "以 `=>` 結尾的完整行不得當成 prompt");
        assert!(c.middle.is_none());
        assert_eq!(c.position(), PromptCandidateSite::None);
        assert_eq!(c.kind(), None);

        // 尚未換行的 `=>` 尾行：regex 命中但不完整，不構成尾端候選。
        let c = classify("get X\r\nX.Timeout => ", r"(?m)[>#]\s*$", None, 6, false);
        assert!(c.tail.regex.is_some());
        assert!(!c.tail.regex_complete);
        assert_eq!(c.position(), PromptCandidateSite::None);
    }

    #[test]
    fn classifier_arrow_with_glued_log_is_still_vetoed() {
        let c = classify(
            "get X\r\nX.Timeout => 0\r\nX.DNSServer => KDBG:tick:0\r\n",
            r"(?m)[>#]\s*$",
            None,
            6,
            false,
        );
        assert!(c.arrow_line_vetoed, "`=>` 後面黏 log 的行仍不得當成 prompt");
        assert!(c.middle.is_none());
        assert_eq!(c.position(), PromptCandidateSite::None);

        // 只掃描否決時結果相同，且不計算中間候選。
        let prompt = compile(r"(?m)[>#]\s*$", PyFlags(0)).expect("prompt regex");
        let veto_only = classify_prompt_candidates(&PromptClassifierInput {
            raw: "get X\r\nX.DNSServer => KDBG:tick:0\r\n",
            prompt: &prompt,
            prompt_evidence: None,
            observed_prompt: None,
            human: CompletionHumanContext::new(false, 0, false),
            raw_half_line: false,
            from: 6,
            line_scan: PromptLineScan::ArrowVetoOnly,
        });
        assert!(veto_only.arrow_line_vetoed);
        assert!(veto_only.middle.is_none());
    }

    #[test]
    fn classifier_symbol_only_prompt() {
        let c = classify("ls\r\nout\r\n~ # ", r"(?m)[>#]\s*$", None, 3, false);
        assert_eq!(c.position(), PromptCandidateSite::Tail);
        assert_eq!(c.kind(), Some(PromptCandidateKind::SymbolOnly));
        assert_eq!(c.tail.symbol_only, Some(9..11));
        assert!(c.tail.evidence.is_none());
    }

    #[test]
    fn classifier_loose_regex_without_literal() {
        let c = classify("ls\r\nout\r\nuser@host:~$ ", r".*[$#] $", None, 3, false);
        assert_eq!(c.position(), PromptCandidateSite::Tail);
        assert_eq!(c.kind(), Some(PromptCandidateKind::RegexHeuristic));
        assert!(c.tail.evidence.is_none());
        assert!(c.tail.symbol_only.is_none());
        let regex = c.tail.regex.as_ref().expect("寬鬆 regex 尾行");
        assert_eq!(regex.line, 7..20);
        assert!(c.tail.regex_complete);
    }

    #[test]
    fn classifier_no_candidate() {
        let c = classify(
            "printf X\r\nX\r\nKDBG:tick:0\r\n",
            r"(?m)^root@t:.*# ",
            Some("root@t:/# "),
            9,
            false,
        );
        assert_eq!(c.position(), PromptCandidateSite::None);
        assert_eq!(c.kind(), None);
        assert!(c.middle.is_none());
        assert!(!c.arrow_line_vetoed);
        assert!(!c.tail.prompt_like);
    }

    /// 固定種子的 xorshift，讓隨機列可重現。
    struct Dice(u64);

    impl Dice {
        fn next(&mut self, bound: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % bound as u64) as usize
        }
    }

    /// 與 `run_command` 的完成判定相同：先尾端、再中間候選。
    fn eligible(
        evaluator: &CompletionEvaluator<'_>,
        raw: &str,
        human: CompletionHumanContext,
        evidence: Option<&str>,
        prefix: Option<&str>,
        tx_boundary_echo_eligible: bool,
    ) -> bool {
        let (evaluation, _) = evaluator.evaluate_snapshot_with_tx_boundary_assumption(
            raw, human, false, evidence, false, prefix, true, tx_boundary_echo_eligible,
        );
        matches!(evaluation, Evaluation::Complete { .. } | Evaluation::Partial { .. })
            || evaluator
                .intermediate_candidate(raw, human, false, evidence, prefix, tx_boundary_echo_eligible)
                .is_some()
    }

    /// BC-30：逐批篩選不得漏掉任何合格批次。以隨機切割的輸出（prompt、命令 echo 與折行、控制序列、退格、OSC、
    /// CRLF 拆批、`=>`、多種 regex 與字面來源）逐批對照「每批都對整個視窗判定」的結果；中途也模擬 t_c 作廢後重新起算。
    fn screen_matches_full_evaluation(seed: u64, cases: usize) -> (usize, usize) {
        const COMMAND: &str = "xmldump 2>/dev/null";
        const TOKENS: &[&str] = &[
            "root@t:/# ", "root@t:/tmp# ", "root@prplOS:/# ", "root@prplOS", "login", "~ # ", "=> ", "> ", "CMD>",
            "xmldump 2>/dev/null", "xmldump 2>", "/dev/null", "xmldump \r2>/dev/null", "xmldump 2>/de\r\r\nv/null",
            "\r\n", "\r\n", "\r\n", "\n", "\r", " ", "\t", "#", "$", "%", ">", "=", "x", "7", "é", "KDBG:tick:1",
            "Path => 0", "<a>", "# note", "\u{08}", "\u{7f}", "\u{07}", "\u{1b}[0m", "\u{1b}[", "31", "m", "\u{1b}",
            "\u{1b}]0;title\u{07}", "\u{1b}]0;t\u{1b}\\", "\u{1b}]", "\u{1b}\\",
        ];
        // 不換行的長尾：各種結尾字元、不換行重畫的進度列、長空白。
        let long_tails: Vec<String> = [
            ".", "#", ">", "-", " ", "a#", "# ", "x > ", "\r 10%", "KDBG:tick:1 ", "root@prplOS ", "é#", "=> ",
        ]
        .iter()
        .map(|unit| unit.chars().cycle().take(120).collect())
        .collect();
        let regexes: Vec<PyRegex> = [
            r"(?m)^root@t:.*# ", r".*[$#] $", r"(?m)[>#]\s*$", r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$", r"(?m)^~ # ",
            r"root@prplOS", r"(?mi)^(=>|cmd>) $", r"(?m)^login$",
        ]
        .iter()
        .map(|pattern| compile(pattern, PyFlags(0)).expect("測試 regex"))
        .collect();
        let mut dice = Dice(seed);
        let (mut found, mut skipped) = (0, 0);
        for case in 0..cases {
            let regex = &regexes[dice.next(regexes.len())];
            let command = if dice.next(8) == 0 { "x" } else { COMMAND };
            let evidence = [None, Some("root@t:/# "), Some("root@prplOS"), Some("~ # ")][dice.next(4)];
            let prefix = [None, Some("root@t:/# "), Some("root@prplOS"), Some("login"), Some("\u{1b}[1m=> ")][dice.next(5)];
            let human = [
                CompletionHumanContext::new(false, 0, false),
                CompletionHumanContext::new(false, 0, false),
                CompletionHumanContext::new(true, 0, false),
            ][dice.next(3)];
            let assumed = dice.next(2) == 0;
            let mut raw = String::new();
            for _ in 0..=dice.next(16) {
                raw.push_str(TOKENS[dice.next(TOKENS.len())]);
                if dice.next(150) == 0 {
                    raw.push_str(&long_tails[dice.next(long_tails.len())]);
                }
            }
            let chars: Vec<char> = raw.chars().collect();
            let evaluator = CompletionEvaluator::new(command, regex);
            let mut screen = CandidateScreen::new(command, regex, prefix);
            let (mut seen, mut end) = (String::new(), 0);
            let mut candidate = false;
            while end < chars.len() {
                let longest = [2, 12][dice.next(2)];
                let size = 1 + dice.next(longest);
                let batch: String = chars[end..chars.len().min(end + size)].iter().collect();
                // t_c 已存在、靜置滿過且停在沒有候選的完整行：作廢後重新起算（C-2a）。
                if candidate
                    && dice.next(3) == 0
                    && clean_text(&seen).ends_with('\n')
                    && !eligible(&evaluator, &seen, human, evidence, prefix, assumed)
                {
                    candidate = false;
                    screen.deny();
                }
                end += batch.chars().count();
                seen.push_str(&batch);
                let possible = screen.push(&batch, evidence);
                if candidate {
                    continue;
                }
                if eligible(&evaluator, &seen, human, evidence, prefix, assumed) {
                    assert!(
                        possible,
                        "第 {case} 例漏掉合格批次：command={command:?} evidence={evidence:?} prefix={prefix:?} \
                         batch={batch:?} seen={seen:?}"
                    );
                    candidate = true;
                    found += 1;
                } else if possible {
                    screen.deny();
                } else {
                    skipped += 1;
                }
            }
        }
        (found, skipped)
    }

    /// 增量清理在每個字元之後都與整段 `clean_text` 相同。
    #[test]
    fn i363_incremental_cleaner_equals_clean_text() {
        const TOKENS: &[&str] = &[
            "a", "7", ";", "?", " ", "é", "\n", "\r", "\r\n", "\u{08}", "\u{08}\u{08}\u{08}", "\u{7f}", "\u{07}", "\u{1b}",
            "[", "]", "\\", "m", "\u{1b}[31m", "\u{1b}[", "\u{1b}]", "\u{1b}]0;t\u{07}", "\u{1b}]0;t\u{1b}\\", "\u{1b}\\",
        ];
        let mut dice = Dice(0x1234_5678_9abc_def1);
        for case in 0..40_000 {
            let mut cleaner = IncrementalCleaner::new();
            let mut raw = String::new();
            for _ in 0..=dice.next(14) {
                for ch in TOKENS[dice.next(TOKENS.len())].chars() {
                    raw.push(ch);
                    let before = cleaner.text.clone();
                    let shortest = cleaner.push(ch);
                    assert_eq!(cleaner.text, clean_text(&raw), "第 {case} 例：{raw:?}");
                    assert!(
                        shortest <= before.len() && cleaner.text[..shortest] == before[..shortest],
                        "回報的長度之前必須沒有改變：{raw:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn i363_candidate_screen_never_misses_an_eligible_batch() {
        let (found, skipped) = screen_matches_full_evaluation(0x9e37_79b9_7f4a_7c15, 8_000);
        assert!(found > 1_000, "隨機列必須涵蓋足夠多的合格批次：{found}");
        assert!(skipped > 5_000, "篩選必須真的省下整個視窗的判定：{skipped}");
    }

    /// 半行批次被否決，不得連帶把前面還沒判定過的完整行當成已否決。
    #[test]
    fn i363_candidate_screen_midline_denial_keeps_earlier_lines() {
        let regex = compile(r"(?m)[>#]\s*$", PyFlags(0)).expect("測試 regex");
        let mut screen = CandidateScreen::new("cat log", &regex, None);
        // prompt 行與下一行的前半同一批到達：這一批停在半行，尾行又像 prompt。
        assert!(screen.push("root@t:/# KDBG\r\n=> x >", None));
        screen.deny();
        assert!(screen.push("y\r\n", None), "補完整行後，前一行的 prompt 仍是候選");
    }

    /// 被否決的完整行，在 human 或 profile 狀態改變後要重新判定；沒有改變時不再重看。
    #[test]
    fn i363_candidate_screen_rechecks_denied_lines_after_gate_change() {
        let regex = compile(r"(?m)^root@t:.*# ", PyFlags(0)).expect("測試 regex");
        let mut screen = CandidateScreen::new("cat log", &regex, None);
        assert!(screen.push("root@t:/# KDBG:1\r\n", None));
        screen.deny();
        assert!(!screen.push("KDBG:2\r\n", None));
        assert!(!screen.push("KDBG:", None));
        screen.recheck_denied();
        assert!(!screen.push("3", None), "停在半行時不判定中間候選");
        assert!(screen.push("\r\n", None));
    }

    /// 長時間輸出時保留的文字有上限，而且丟棄之後仍認得新的候選。
    #[test]
    fn i363_candidate_screen_memory_is_bounded() {
        let regex = compile(r"(?m)^root@t:.*# ", PyFlags(0)).expect("測試 regex");
        let mut screen = CandidateScreen::new("cat log", &regex, None);
        let chunk = "KDBG:0123456789 abcdefghijklmnopqrstuvwxyz\r\n".repeat(1_000);
        for _ in 0..80 {
            assert!(!screen.push(&chunk, None));
            assert!(screen.cleaner.text.len() <= 2 * SCREEN_KEEP_BYTES + chunk.len());
        }
        assert!(screen.push("root@t:/# ", None));
    }

    /// 每批 1 個字元餵完 `output`；回傳（判為可能合格的批數, 篩選工作量）。每次可能合格都當成被否決。
    fn screen_single_characters(pattern: &str, prefix: &str, output: &str) -> (usize, u64) {
        const LITERAL: &str = "root@t:/# ";
        let regex = compile(pattern, PyFlags(0)).expect("測試 regex");
        let mut screen = CandidateScreen::new("cat log", &regex, Some(LITERAL));
        let mut possible = 0;
        if !prefix.is_empty() && screen.push(prefix, Some(LITERAL)) {
            possible += 1;
            screen.deny();
        }
        let mut buffer = [0_u8; 4];
        for ch in output.chars() {
            if screen.push(ch.encode_utf8(&mut buffer), Some(LITERAL)) {
                possible += 1;
                screen.deny();
            }
        }
        (possible, screen.work())
    }

    /// 篩選成本隨資料量線性成長：四倍的輸出最多約四倍的工作量，與有沒有換行無關。
    /// 每批 1 個字元；只數工作量，不看牆鐘。
    #[test]
    fn i363_candidate_screen_work_is_linear() {
        const RI: &str = r"(?m)^root@t:.*# ";
        const OP3: &str = r".*[$#] $";
        const BRCM: &str = r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$";
        // (說明, regex, 先到的內容, 重複的輸出, 每字元工作量上限)
        let rows = [
            ("一般 log", OP3, "", "[  123.456789] wlan0: rx=1234, tx=5678 (rssi -40) <ok> 50%\r\n", 8),
            ("已命中 prompt 前綴的不換行長尾", RI, "root@t:", ".", 2),
            ("整行都是 prompt 符號", RI, "", "#", 40),
            ("整行都是 prompt 符號", OP3, "", "#", 40),
            ("整行都是 prompt 符號", BRCM, "x", "#", 60),
            ("不換行重畫的進度列", RI, "", "\r 10% [####      ]", 40),
            ("長空白", OP3, "", " ", 2),
        ];
        for (what, pattern, prefix, unit, per_char) in rows {
            let mut previous = None;
            for size in [16 * 1024_usize, 64 * 1024] {
                let output: String = unit.chars().cycle().take(size).collect();
                let (_, work) = screen_single_characters(pattern, prefix, &output);
                assert!(work <= (size * per_char) as u64, "{what}（{pattern}）：{size} 字元用了 {work}");
                if let Some(previous) = previous.replace(work) {
                    assert!(work <= previous * 5, "{what}（{pattern}）：四倍輸出，工作量 {previous} → {work}");
                }
            }
        }
    }

    /// prompt 後面只有命令的前幾個字、之後都是空白行：不會每一批都從那一行重看（issue 474）。
    #[test]
    fn i474_literal_line_work_is_linear_when_the_echo_stays_partial() {
        let regex = compile(r"(?m)^root@t:.*# ", PyFlags(0)).expect("測試 regex");
        for size in [4 * 1024_u64, 16 * 1024] {
            let mut screen = CandidateScreen::new("cat log", &regex, None);
            screen.absorb("root@t:/# ca\r\n");
            let mut work = 0;
            for _ in 0..size {
                screen.absorb("\r\n");
                let before = screen.work();
                screen.literal_line_completed(Some("root@t:/# "));
                work += screen.work() - before;
            }
            assert!(work <= size * 4, "{size} 行空白用了 {work}");
        }
    }

    /// 命令回顯的三種結果：折行多出的空白不影響比對，命令自己的空白一定要有；空白多到不可能是折行就不是回顯。
    #[test]
    fn i474_command_echo_rows() {
        for (command, text, expected) in [
            ("cat log", "cat log\n", CommandEcho::Complete("\n")),
            ("cat log", "ca\nt \nlog", CommandEcho::Complete("")),
            ("cat log", "cat log2\n", CommandEcho::Complete("2\n")),
            ("cat log", "cat\n", CommandEcho::Partial),
            ("cat log", "\ncat log\n", CommandEcho::No),
            ("cat log", "cat KDBG\n", CommandEcho::No),
            // 只差空白的另一筆命令。
            ("cat log", "catlog\n", CommandEcho::No),
            ("printf X", "printfX", CommandEcho::No),
            // 終端可能把 tab 展開成空白；命令頭尾的空白不列入比對，換行留在回顯之後。
            ("cat\tlog", "cat     log\n", CommandEcho::Complete("\n")),
            (" cat log ", "cat log\nX", CommandEcho::Complete("\nX")),
        ] {
            assert_eq!(command_echo(command, text), expected, "{command:?} {text:?}");
        }
        assert_eq!(command_echo("cat log", &format!("cat{}log\n", "\n".repeat(200))), CommandEcho::No);
    }

    /// 守門：短行、已知字面、互證字面（含英數或冒號結尾的自訂 prompt）、長尾上的真 prompt 都認得。
    #[test]
    fn i363_candidate_screen_recognizes_short_lines_and_custom_literals() {
        let dots = ".".repeat(4_000);
        for (pattern, evidence, prefix, output, expected) in [
            (r"(?m)^root@t:.*# ", None, None, "root@t:/# ".to_string(), true),
            (r"(?m)^root@t:.*# ", None, None, "root@t:/etc".to_string(), false),
            (r"(?mi)^(=>|cmd>) $", None, None, "=> ".to_string(), true),
            (r"(?m)^~ # ", None, None, "~ # ".to_string(), true),
            // 結尾不是 prompt 符號的自訂字面：已知字面，或與命令 echo 互證。
            (r"(?m)^\[board\]:", Some("[board]:"), None, "X\r\n[board]:".to_string(), true),
            (r"(?m)^\[board\]:", None, Some("[board]:"), "cat log\r\nX\r\n[board]:".to_string(), true),
            (r"(?m)^\[board\]:", None, None, "\r\n[board]:cat log\r\nX\r\n[board]:".to_string(), true),
            (r"(?m)^\[board\]:", None, None, "X\r\n[board]:".to_string(), false),
            (r"(?m)^login$", None, None, "login".to_string(), false),
            (r"(?m)^login$", None, Some("login"), "cat log\r\nlogin".to_string(), true),
            // 第一行 echo 換行後又被退格改寫成完整命令：互證字面在邊界前的同一行內容裡。
            (r"(?m)^login$", None, Some("login"), "cat lox\n\u{08}\u{08}g\nX\nlogin".to_string(), true),
            // 純符號 prompt 不必以 `#`、`$`、`>`、`%` 結尾。
            (r"(?m)^~: ", None, None, "cat log\r\nX\r\n~: ".to_string(), true),
            (r"(?m)^~: ", None, None, "cat log\r\nX\r\n~- ".to_string(), false),
            // 不換行的長尾之後才出現 prompt。
            (r".*[$#] $", None, None, format!("{dots}# "), true),
            (r"(?m)^root@t:.*# ", None, None, format!("root@t:{dots}# "), true),
            (r"(?m)^root@t:.*# ", None, None, format!("{dots}root@t:/# "), false),
            (r"(?m)^root@t:.*# ", Some("root@t:/# "), None, format!("{dots}root@t:/# "), true),
        ] {
            let regex = compile(pattern, PyFlags(0)).expect("測試 regex");
            let mut screen = CandidateScreen::new("cat log", &regex, prefix);
            let (mut buffer, mut last) = ([0_u8; 4], false);
            for ch in output.chars() {
                last = screen.push(ch.encode_utf8(&mut buffer), evidence);
            }
            let human = CompletionHumanContext::new(false, 0, false);
            let evaluator = CompletionEvaluator::new("cat log", &regex);
            let full = eligible(&evaluator, &output, human, evidence, prefix, true);
            let ending: String = output.chars().skip(output.chars().count().saturating_sub(24)).collect();
            assert_eq!(
                (full, last), (expected, expected),
                "（整個視窗判定, 篩選）：{pattern} evidence={evidence:?} prefix={prefix:?} 結尾={ending:?}"
            );
        }
    }
}

#[cfg(test)]
mod coverage_prompt_ranges {
    use super::*;
    use sw_proto::pyre::{compile, PyFlags};

    #[test]
    fn coverage_echo_tail_zero_width_and_absent_prompts_are_rejected() {
        for (text, pattern) in [
            ("", "^"),
            ("輸出\n尾行", "^"),
            ("輸出\n尾行", "$"),
            ("尾行", "NO_MATCH"),
        ] {
            let prompt = compile(pattern, PyFlags(0)).unwrap();
            assert_eq!(
                echo_tail_prompt_candidate_range(text, &prompt),
                None,
                "零長或未命中不可誤當 prompt：{pattern}"
            );
        }
        let prompt = compile("# $", PyFlags(0)).unwrap();
        assert_eq!(
            echo_tail_prompt_candidate_range("輸出\n主機# ", &prompt),
            Some(3..7)
        );
    }
}
