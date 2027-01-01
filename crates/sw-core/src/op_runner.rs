//! P5-T14：前景 op 的執行（命令 line／background、逾時救援、reboot、self-test probe、lease TX）。
//!
//! 對照 `session_manager.py` 的 `_execute_command_inner`、`_recover_after_failure`、`_handle_reboot_command`、
//! `_self_test_impl`（probe 段）、`interactive_send`／`interactive_open`（TX 段）與 `_extract_command_stdout`。
//!
//! `OpRunner` 每個 bridge epoch 一條 thread（ForegroundSlot，pool size 1）；op 的狀態副作用（ATTACHED 轉移、
//! 佇列 flush、capture 終態、quiet 清除）一律由 actor 在 `OpFinished` 時依 `OpOutcome` 套用，本模組只做 I/O。
//! TX 一律經該 epoch 的 `TxWriterHandle`，permit 的 `op_id` 為授權 grant 的 `op_id`（帳本以 op 為單位，
//! 由 actor 在終態處理點 `SettleTx`）。

use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{bounded, Receiver, Sender};
use sw_pal::traits::{Clock, TxOutcome};
use sw_proto::config_types::{ProfileTemplate, SessionProfile};
use sw_proto::pycompat::{
    a2b_base64_lenient, clean_controls_with_marks, clean_text, py_strip, splitlines, PyErr,
};
use sw_proto::pydict;
use sw_proto::pyjson::{PyDict, PyInt, PyValue};
use sw_proto::pyre::{compile, PyFlags, PyRegex, SharedRegex};

use crate::arbiter::QueuedCommand;
use crate::command_completion::{
    CandidateScreen, CompletionDecision, CompletionEvaluator, CompletionHumanContext, DecisionKind, DecisionMethod,
    DecisionReason, Evaluation as CompletionEvaluation,
};
use crate::file_transfer::{
    pull_file, push_file, OpTransferPort, PullParams, PushParams, RejectReason, StdLocalFiles,
    TransferAbort, TransferIds, TxRejection,
};
use crate::login_fsm::LoginOutcome;
use crate::mailbox::ControlEvent;
use crate::quiet_gate::is_reboot_command;
use crate::session_core::OpGrant;
use crate::template_patterns::{never, regex_or_never, TemplatePatterns};
use crate::tx_writer::{FenceReject, OpId, TxClass, TxJob, TxPermit, TxReport, TxWriterHandle};
use crate::uart_bridge::{
    LineDecisionObservation, LineQuietWait, OpAuthority, RunCancel, RxShared, RxSnapshot, SnapshotWaitResult,
    WaitMatchOutcome,
    WaitOutcome,
};
use crate::tx_writer::SecretTx;
use crate::wal::{WalAppend, WalAppendReq, WalWriter};

/// 前景 op 的種類（`Effect::StartOp` 內容）。
pub enum OpSpec {
    Command(QueuedCommand),
    Recover {
        timeout_s: f64,
        force: bool,
    },
    SelfTestProbe {
        timeout_s: f64,
        probe: String,
        marker_nonce: String,
    },
    InteractiveOpenCmd {
        command: String,
        owner: String,
        human_tx: bool,
        secret_tx: Option<SecretTx>,
    },
    InteractiveSend {
        payload: Vec<u8>,
        owner: String,
    },
    RebootRecovery {
        hard_timeout_s: f64,
    },
    DetectTemplate {
        templates: Vec<ProfileTemplate>,
    },
    /// P8 Task 6：前景檔案傳輸（`file.push`／`file.pull`）；走前景 lane（不是 [`OpSpec::runs_beside_foreground`]）。
    FileTransfer(FileTransferPlan),
}

/// P8 Task 6：檔案傳輸 op 的參數。由 actor 依 RPC 請求與 session profile 組成（timeout 推導、`prompt_regex`、
/// `max_console_line_chars`、`path_flavor` 皆已代入），OpRunner 原樣交給 `push_file`／`pull_file`。
#[derive(Debug, Clone)]
pub enum FileTransferPlan {
    Push(PushParams),
    Pull(PullParams),
}

/// op 完成結果（`ControlEvent::OpFinished` 內容）。
pub enum OpOutcome {
    /// 命令最終結果字典（Python `execute_command` 的回傳值；含 ok:false 的送出失敗映射）。
    CommandResult(PyDict),
    SendFailed,
    /// 救援鍵（`CTRL_C`／`CTRL_D`）後 prompt 回來（`PROMPT_TIMEOUT_RECOVERED`）。
    Recovered {
        key: &'static str,
        stdout: String,
        last_rx_wal_seq: Option<u64>,
    },
    /// 未完成且救援未成功（或 passthrough 無完成條件）；`stdout` 為 `clean_text(pre_offset 起 RX)`。
    PromptTimeout {
        stdout: String,
        last_rx_wal_seq: Option<u64>,
    },
    /// 有完成候選但 echo／prompt 身分不足，或 human 路徑不允許相容完成；
    /// 保留輸出並回 PROMPT_TIMEOUT，不降級 session 或送救援鍵。
    CompletionUncertain {
        stdout: String,
        last_rx_wal_seq: Option<u64>,
    },
    /// issue 468（BC-55）：已證實板子重開，這筆命令的 shell 不在了；不送救援鍵，以 `COMMAND_ABORTED_IN_FLIGHT` 結束。
    AbortedByReboot {
        stdout: String,
        last_rx_wal_seq: Option<u64>,
    },
    ToAttached {
        reason: &'static str,
    },
    /// reboot 命令已送出、2 s 內 prompt 未回（`EXPECT_REBOOT`）。
    RebootExpected,
    RebootRecoveryDone(LoginOutcome),
    /// self-test nonce probe 結果：`{"probe_ok": bool, "rx_bytes_last_10s": int}`（actor 組完整回應）。
    SelfTest(PyDict),
    /// R5-F2：nonce probe 的 TxReport.reject == Some(Quiet)；不等 nonce，由 actor 組 AUTOBOOT_QUIET 回應。
    SelfTestRefused(FenceReject),
    Sent {
        bytes: usize,
    },
    Detected(Option<String>),
    /// lease TX 在提交點被 fence 拒絕（#36 映射由 actor 套用）。
    SendRefused(FenceReject),
    /// Python 例外穿出 manager（framing `EXCEPTION`）。
    Error(PyErr),
    /// issue 419：op 執行緒 panic（lane 的 unwind guard 攔下；`message` 為 panic 內容）。actor 釋放前景槽、命令以
    /// `error`／`EXCEPTION` 結束（回 RPC 的 op 回 framing 例外）、session 轉 `ATTACHED`。
    Panicked {
        message: String,
    },
    /// P8 Task 6：檔案傳輸結果。`Ok` 為引擎回應或已依 OD-62 映射的錯誤回應（`COMMAND_ABORTED_IN_FLIGHT`／
    /// `FLUSHED_BY_RECOVERY`／`TRANSFER_TIMEOUT`，META 已由 OpRunner 寫出）；`Err(TxRejected)` 只留給「quiet 且被拒
    /// 那筆零寫出」（`retry_after_s` 需 actor 的 quiet 狀態），`Err(LocalIo|BadPromptRegex)` 由 actor 轉 framing `EXCEPTION`。
    FileTransfer(Result<PyDict, TransferAbort>),
}

/// `OpRunner` 的依賴（Task 14 Produces）。
#[derive(Clone)]
pub struct OpCtx {
    pub com: String,
    pub sid: String,
    pub profile: SessionProfile,
    /// `profile.template` 已編譯的樣式（計畫 C2）；與 `profile` 同時取得，命令執行期間不再編譯 profile 樣式。
    pub patterns: Arc<TemplatePatterns>,
    pub rx: Arc<RxShared>,
    /// 可被 `OpCtx` clone 持有的 TX 入口（`TxWriterHandle` 的 Sender 不因此阻止 writer 停止，見 Task 9）。
    pub tx: TxWriterHandle,
    pub wal: Arc<WalWriter>,
    pub clock: Arc<dyn Clock>,
    pub control: crate::mailbox::ControlSender,
    pub rng: Arc<dyn Fn(&mut [u8]) + Send + Sync>,
    /// `command_aborted_in_flight` META 寫入權（與 drain 回條互斥；`CommandRegistry::claim_abort_meta`）。
    pub registry: Arc<crate::arbiter::CommandRegistry>,
}

/// 前景 op 執行器（thread pool size 1 per session，ForegroundSlot；Task 14 Produces）。
pub struct OpRunner {
    jobs: Sender<(OpGrant, OpSpec)>,
    /// 並行 lane（READY recover）。
    side: Sender<(OpGrant, OpSpec)>,
}

impl OpSpec {
    /// 不是 Python 前景 operation、須與前景命令並行的 op（審查 F25）：READY recover（`recover_session` →
    /// `_recover_after_failure`）照舊可與前景操作並行；self-test 由 actor 保留前景槽。
    pub fn runs_beside_foreground(&self) -> bool {
        matches!(self, OpSpec::Recover { .. })
    }
}

fn spawn_lane(ctx: OpCtx, lane: &str, line_quiet_ns: u64) -> Sender<(OpGrant, OpSpec)> {
    let (jobs, rx): (Sender<(OpGrant, OpSpec)>, Receiver<(OpGrant, OpSpec)>) =
        crossbeam_channel::unbounded();
    let name = format!("serialwrap-op{lane}-{}", ctx.com);
    // 測試決定性（二）：op lane 是靜止判定的單位；在交出端登記，執行緒啟動之前即算忙。工作送入 channel 後
    // 停放述詞（channel 非空）即成立，交接沒有空窗，不需另計項目。
    #[cfg(feature = "test-fakes")]
    let settle_unit = ctx
        .clock
        .settle_tracker()
        .map(|tracker| tracker.unit(format!("op{lane} {}", ctx.com)));
    std::thread::Builder::new()
        .name(name)
        .spawn(move || {
            #[cfg(feature = "test-fakes")]
            let _settle_bound = settle_unit.as_ref().map(sw_pal::fakes::settle::Unit::bind);
            loop {
                #[cfg(feature = "test-fakes")]
                sw_pal::fakes::settle::wait_ready_parked_blocking("op lane 等工作", &rx);
                let Ok((grant, spec)) = rx.recv() else {
                    break;
                };
                // issue 419：panic 不得讓 lane 執行緒結束而漏送 `OpFinished`（前景槽會永久占用）；攔下後以
                // `Panicked` 回報，lane 繼續處理之後的 op。涵蓋兩條 lane 的所有 `OpSpec`。
                let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let outcome = execute(&ctx, &grant, spec, line_quiet_ns);
                    #[cfg(feature = "test-fakes")]
                    ctx.rx.pause_before_op_finished_watermark_for_test();
                    outcome
                }));
                let outcome = run.unwrap_or_else(|payload| OpOutcome::Panicked {
                    message: panic_message(payload.as_ref()),
                });
                let (wm_epoch, wm_seq) = ctx.rx.watermark();
                let _ = ctx.control.send(ControlEvent::OpFinished {
                    op_id: grant.op_id,
                    epoch: grant.epoch,
                    outcome,
                    after_rx_seq: (wm_epoch == grant.epoch).then_some(wm_seq),
                });
            }
        })
        .expect("建立 OpRunner thread");
    jobs
}

/// panic 內容轉成訊息（`&str`／`String` 以外的型別只寫固定文字）。
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    let detail = payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "非字串 panic 內容".to_string());
    format!("op 執行緒 panic：{detail}")
}

impl OpRunner {
    /// 前景 lane（命令、interactive、self-test）與並行 lane（[`OpSpec::runs_beside_foreground`]）各一條 thread；
    /// 兩者的 TX 一律經同一 epoch 的 TxWriter（單一寫入者不變）。
    pub fn spawn(ctx: OpCtx) -> OpRunner {
        // 每次連線世代建立 runner 時取一次。0.5.2 起為公式值（BC-30，issue 363；0.5.1 為 0，不啟用靜置）。
        let line_quiet_ns = crate::line_quiet::product_quiet_ns_for_uart(&ctx.profile.template.uart);
        let side = spawn_lane(ctx.clone(), "-side", line_quiet_ns);
        let jobs = spawn_lane(ctx, "", line_quiet_ns);
        OpRunner { jobs, side }
    }

    /// 以授權 `grant` 執行 `spec`；結果以 `ControlEvent::OpFinished` 回報給 actor。
    pub fn run(&self, grant: OpGrant, spec: OpSpec) {
        let lane = if spec.runs_beside_foreground() {
            &self.side
        } else {
            &self.jobs
        };
        let _ = lane.send((grant, spec));
    }
}

/// 由 raw 輸出抽出命令 stdout（05 §5.2；`_extract_command_stdout`）。
pub fn extract_command_stdout(
    raw: &str,
    command: &str,
    prompt_regex: &PyRegex,
    completion: Option<&PyRegex>,
) -> String {
    let mut lines = prompt_cut_lines(raw, prompt_regex, completion);
    if !command.is_empty() {
        let stripped = py_strip(command);
        let mut removed = false;
        while lines
            .first()
            .is_some_and(|line| py_strip(line).ends_with(stripped))
        {
            lines.remove(0);
            removed = true;
        }
        if !removed {
            // Producer 路徑保留 9af187ca 的演算法與結果；i294 的局部來源判斷只屬 evaluator。
            let wraps = ProducerWrapEvidence {
                newline: raw.contains("\r\r\n"),
                space: raw.contains(" \r"),
            };
            if wraps.newline || wraps.space {
                if let Some(n) = strip_wrapped_command_echo_producer(&lines, stripped, wraps) {
                    lines.drain(..n);
                }
            }
        }
    }
    lines.join("\n").trim_matches('\n').to_string()
}

/// `clean_text` 後依最後一個 prompt（completion 模式下只裁完成標記之後的尾 prompt）截斷並切行。
fn prompt_cut_lines(
    raw: &str,
    prompt_regex: &PyRegex,
    completion: Option<&PyRegex>,
) -> Vec<String> {
    let cleaned = clean_text(raw);
    let prompt_start = last_match_start(prompt_regex, &cleaned);
    let completion_end = completion
        .and_then(|re| re.search(raw))
        .map(|m| clean_text(&char_prefix(raw, m.end)).chars().count());
    let mut text = cleaned.clone();
    if let Some(start) = prompt_start {
        let cut = match completion {
            None => true,
            Some(_) => completion_end.is_some_and(|end| start >= end),
        };
        if cut {
            text = char_prefix(&cleaned, start);
        }
    }
    splitlines(text.trim_start_matches('\n'))
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// 終端折行後每段回顯至少約 20 字元（80 欄扣掉 prompt；修正 PR `_WRAP_MIN_SEGMENT`），也以此保守估計回顯最多佔幾行。
pub(crate) const WRAP_MIN_SEGMENT: usize = 20;

/// 清理後字元索引對應的原始串流折行證據：換行來自 `\r\r\n`，或空白緊接 readline 折行用的 CR。
/// 只存有標記的位置（遞增），不為每個輸出字元配置索引；是哪一種由該位置的字元決定。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WrapEvidence {
    marks: Vec<usize>,
}

impl WrapEvidence {
    /// 清理 `raw`（結果與 `clean_text` 相同）並找出其中的折行標記。
    pub(crate) fn clean(raw: &str) -> (String, Self) {
        let bytes = raw.as_bytes();
        let mut marks = Vec::new();
        let mut normalized = String::with_capacity(raw.len());
        let (mut start, mut chars) = (0usize, 0usize);
        while let Some(offset) = raw[start..].find('\r') {
            let cr = start + offset;
            let piece = &raw[start..cr];
            normalized.push_str(piece);
            chars += piece.chars().count();
            if piece.ends_with(' ') && bytes.get(cr..cr + 3) != Some(b"\r\r\n") {
                marks.push(chars - 1);
            }
            start = cr + 1;
            if bytes.get(start) == Some(&b'\n') {
                if cr > 0 && bytes[cr - 1] == b'\r' {
                    marks.push(chars);
                }
                normalized.push('\n');
                chars += 1;
                start += 1;
            }
        }
        normalized.push_str(&raw[start..]);
        if normalized.contains(['\u{1b}', '\u{07}', '\u{08}', '\u{7f}']) {
            normalized = clean_controls_with_marks(&normalized, &mut marks);
        }
        (normalized, Self { marks })
    }

    /// 依每個輸出字元的來源範圍逐一判斷；作為 [`WrapEvidence::clean`] 的對照。
    #[cfg(test)]
    pub(crate) fn from_raw(
        raw: &str,
        cleaned: &str,
        source_ranges: &[std::ops::Range<usize>],
    ) -> Self {
        let mut evidence = Self::default();
        let bytes = raw.as_bytes();
        debug_assert_eq!(cleaned.chars().count(), source_ranges.len());
        for (position, (ch, source)) in cleaned.chars().zip(source_ranges).enumerate() {
            if ch == '\n'
                && source.start > 0
                && bytes.get(source.start - 1..source.end) == Some(b"\r\r\n")
            {
                evidence.marks.push(position);
            }
            if ch == ' '
                && bytes.get(source.start..source.end.saturating_add(1)) == Some(b" \r")
                && bytes.get(source.end..source.end.saturating_add(3)) != Some(b"\r\r\n")
            {
                evidence.marks.push(position);
            }
        }
        evidence
    }

    /// 標記總數。
    pub(crate) fn len(&self) -> usize {
        self.marks.len()
    }

    pub(crate) fn has_wraps(&self) -> bool {
        !self.marks.is_empty()
    }

    /// `ch` 是清理後文字在 `position` 的字元。
    pub(crate) fn is_wrap_at(&self, position: usize, ch: char) -> bool {
        matches!(ch, '\n' | ' ') && self.marks.binary_search(&position).is_ok()
    }

    /// `position` 之前（不含）的標記數。
    fn before(&self, position: usize) -> usize {
        self.marks.partition_point(|at| *at < position)
    }

    /// 回傳半開區間內的局部折行標記數；標記依位置排序，二分查詢而不掃描命令長度。
    pub(crate) fn wrap_count(&self, start: usize, end: usize) -> usize {
        self.before(end).saturating_sub(self.before(start))
    }

    /// 半開區間恰有一個標記時，回傳該標記的位置。
    pub(crate) fn sole_wrap_in(&self, start: usize, end: usize) -> Option<usize> {
        if self.wrap_count(start, end) != 1 {
            return None;
        }
        self.marks.get(self.before(start)).copied()
    }

    #[cfg(test)]
    pub(crate) fn index_slots(&self) -> usize {
        self.marks.len()
    }
}

/// Producer 的基線折行證據（9af187ca）；不可與 evaluator 的來源位置證據共用。
#[derive(Clone, Copy)]
struct ProducerWrapEvidence {
    newline: bool,
    space: bool,
}

fn match_wrapped_echo_producer(
    text: &[char],
    start: usize,
    command: &[char],
    wraps: ProducerWrapEvidence,
) -> Option<usize> {
    let (mut i, mut j) = (start, 0usize);
    let mut last_wrap: Option<usize> = None;
    while j < command.len() {
        let ch = *text.get(i)?;
        if ch == command[j] {
            i += 1;
            j += 1;
            continue;
        }
        let allowed = (ch == '\n' && wraps.newline) || (ch == ' ' && wraps.space);
        if j == 0 || !allowed {
            return None;
        }
        let column = last_wrap.map_or(start + j, |w| j - w);
        if column < WRAP_MIN_SEGMENT {
            return None;
        }
        last_wrap = Some(j);
        i += 1;
    }
    Some(i)
}

fn strip_wrapped_command_echo_producer(
    lines: &[String],
    command: &str,
    wraps: ProducerWrapEvidence,
) -> Option<usize> {
    if command.is_empty() || lines.is_empty() {
        return None;
    }
    let cmd: Vec<char> = crate::command_completion::char_vec(command);
    let window = &lines[..lines.len().min(cmd.len() / WRAP_MIN_SEGMENT + 2)];
    let text: Vec<char> = crate::command_completion::char_vec(&window.join("\n"));
    for start in 0..lines[0].chars().count() {
        if let Some(end) = match_wrapped_echo_producer(&text, start, &cmd, wraps) {
            if end == text.len() || text[end] == '\n' {
                return Some(text[..end].iter().filter(|c| **c == '\n').count() + 1);
            }
        }
    }
    None
}

pub(crate) struct WrappedEchoCandidate<'a> {
    pub text: &'a [char],
    pub end: usize,
    pub command: &'a [char],
    pub marker_position: usize,
    pub prefix_lcp: &'a [usize],
    pub suffix_lcp: &'a [usize],
}

#[derive(Default)]
pub(crate) struct WrappedEchoMatchMetrics {
    pub matcher_steps: usize,
    pub max_marker_slots: usize,
}

/// 從 echo 行尾檢查一個可能的折行插入點。只接受一個局部來源標記；第二個標記即降階為無 echo。
/// 候選範圍長度固定為 command 長度加一，掃描與比對各線性一次，且不配置回溯狀態。
pub(crate) fn match_wrapped_echo_ending_at(
    candidate: WrappedEchoCandidate<'_>,
    mut valid_start: impl FnMut(usize, Option<usize>) -> bool,
    metrics: &mut WrappedEchoMatchMetrics,
) -> Option<usize> {
    if candidate.command.is_empty() || candidate.end > candidate.text.len() {
        return None;
    }
    let candidate_len = candidate.command.len().saturating_add(1);
    let start = candidate.end.checked_sub(candidate_len)?;
    if !(start..candidate.end).contains(&candidate.marker_position) {
        return None;
    }
    metrics.max_marker_slots = metrics.max_marker_slots.max(1);
    let split = candidate.marker_position - start;
    if split == 0 || split >= candidate.command.len() {
        return None;
    }
    let suffix_index = candidate.text.len().saturating_sub(candidate.end);
    metrics.matcher_steps = metrics.matcher_steps.saturating_add(2);
    if candidate.prefix_lcp.get(start).copied().unwrap_or(0) < split
        || candidate
            .suffix_lcp
            .get(suffix_index)
            .copied()
            .unwrap_or(0)
            < candidate.command.len() - split
    {
        return None;
    }
    valid_start(start, Some(split)).then_some(start)
}

/// Python `str.encode("ascii")` 的 `UnicodeEncodeError` 訊息：回報第一段連續非 ASCII 字元（以 code point 計位置），
/// 單一字元時附 repr 跳脫（`\xNN`／`\uNNNN`／`\UNNNNNNNN`，小寫 hex；審查 F38）。
fn ascii_encode_error_message(data: &str) -> String {
    let chars: Vec<char> = crate::command_completion::char_vec(data);
    let start = chars.iter().position(|c| !c.is_ascii()).unwrap_or(0);
    let end = chars[start..]
        .iter()
        .position(char::is_ascii)
        .map_or(chars.len(), |n| start + n);
    if end - start == 1 {
        let code = chars[start] as u32;
        let escaped = if code < 0x100 {
            format!("\\x{code:02x}")
        } else if code < 0x10000 {
            format!("\\u{code:04x}")
        } else {
            format!("\\U{code:08x}")
        };
        format!(
            "'ascii' codec can't encode character '{escaped}' in position {start}: ordinal not in range(128)"
        )
    } else {
        format!(
            "'ascii' codec can't encode characters in position {start}-{}: ordinal not in range(128)",
            end - 1
        )
    }
}

/// `interactive.send` 的 payload 編碼（Python `_encode_interactive_payload`；不合法 → `PyErr`）。
pub fn encode_interactive_payload(data: &str, encoding: &str) -> Result<Vec<u8>, PyErr> {
    match encoding {
        "plain" => return Ok(data.as_bytes().to_vec()),
        "base64" => {
            if !data.is_ascii() {
                return Err(PyErr::value_error(ascii_encode_error_message(data)));
            }
            return a2b_base64_lenient(data.as_bytes())
                .map_err(|error| PyErr::value_error(error.to_string()));
        }
        _ => {}
    }
    let key = py_strip(data).to_lowercase();
    let mapped: Option<&[u8]> = match key.as_str() {
        "enter" => Some(b"\n"),
        "tab" => Some(b"\t"),
        "escape" => Some(b"\x1b"),
        "ctrl-c" => Some(b"\x03"),
        "ctrl-d" => Some(b"\x04"),
        "up" => Some(b"\x1b[A"),
        "down" => Some(b"\x1b[B"),
        "right" => Some(b"\x1b[C"),
        "left" => Some(b"\x1b[D"),
        _ => None,
    };
    match mapped {
        Some(bytes) if encoding == "key" => Ok(bytes.to_vec()),
        _ => Err(PyErr::value_error("INVALID_INTERACTIVE_ENCODING")),
    }
}

/// fence 拒絕原因 → Python `TxIncompleteError` 的 reason 字串（uart_io `_tx_reject_reason`）。
pub fn reject_reason(reject: FenceReject) -> &'static str {
    match reject {
        FenceReject::Frozen => "draining",
        FenceReject::Flash => "flashing",
        FenceReject::StaleEpoch => "stale_generation",
        FenceReject::Cancelled => "cancelled",
        FenceReject::Quiet | FenceReject::ReconfirmPending => "quiet",
        FenceReject::OwnerMismatch => "lease",
        FenceReject::FsmMismatch => "stale_login_gen",
        FenceReject::WalUnhealthy => "wal_unhealthy",
        // 07 D-03：只對 HumanRaw／HumanReplay 產生，op TX 不會遇到；取 Python human_raw 拒絕字串。
        FenceReject::HumanAdmissionClosed
        | FenceReject::InputStale
        | FenceReject::ReplayRevoked
        | FenceReject::LoginProbeActive => "stale_owner_gen",
    }
}

/// Python `TxIncompleteError.__str__`：`tx incomplete: {outcome} {confirmed}/{requested} {error}`。
/// `outcome` 只有 Python `TxResult.outcome` 的三個字面值（`not_submitted`／`completed`／`unknown`）；部分寫出是
/// `completed` 加 `confirmed < requested`（審查 F16 順帶修正：舊版寫成 Python 不存在的 `partial`）。
pub fn tx_incomplete_message(report: &TxReport, requested: usize) -> String {
    let (outcome, confirmed) = match &report.result.outcome {
        TxOutcome::NotSubmitted => ("not_submitted", 0),
        TxOutcome::Completed(n) => ("completed", *n),
        TxOutcome::Unknown { confirmed } => ("unknown", *confirmed),
    };
    let error = match (report.reject, &report.result.error) {
        (Some(reject), _) => reject_reason(reject).to_string(),
        (None, Some(error)) => error.py_message.clone(),
        (None, None) => "None".to_string(),
    };
    format!("tx incomplete: {outcome} {confirmed}/{requested} {error}")
}

/// 送出結果是否完整提交。
fn fully_sent(report: &TxReport, requested: usize) -> bool {
    matches!(report.result.outcome, TxOutcome::Completed(n) if n >= requested)
}

fn confirmed_of(report: &TxReport) -> usize {
    match report.result.outcome {
        TxOutcome::NotSubmitted => 0,
        TxOutcome::Completed(n) => n,
        TxOutcome::Unknown { confirmed } => confirmed,
    }
}

fn execute(ctx: &OpCtx, grant: &OpGrant, spec: OpSpec, line_quiet_ns: u64) -> OpOutcome {
    match spec {
        OpSpec::Command(command) => run_command(ctx, grant, &command, line_quiet_ns),
        OpSpec::Recover { timeout_s, .. } => {
            let (pre_offset, capture_start_wal_seq) = ctx.rx.capture_cursor();
            recover_after_failure(
                ctx,
                grant,
                timeout_s,
                "",
                &ctx.patterns.prompt,
                pre_offset,
                capture_start_wal_seq,
                ctx.profile.template.platform == "passthrough",
                None,
                true,
                None,
            )
        }
        OpSpec::SelfTestProbe {
            timeout_s,
            probe,
            marker_nonce,
        } => run_self_test_probe(ctx, grant, timeout_s, &probe, &marker_nonce),
        OpSpec::InteractiveOpenCmd {
            command,
            owner,
            human_tx,
            secret_tx,
        } => {
            let payload = command_payload(&command);
            // `command.submit {mode:"interactive"}` 的命令：TX 帶原 cmd_id，未完整送出依命令帳結算（sol-backfill p5 #1）。
            let class = if human_tx {
                TxClass::HumanInteractiveOpen
            } else {
                TxClass::InteractiveOpenCmd
            };
            lease_send(
                ctx,
                grant,
                payload,
                class,
                &owner,
                grant.cmd_id.as_deref(),
                secret_tx,
            )
        }
        OpSpec::InteractiveSend { payload, owner } => {
            lease_send(
                ctx,
                grant,
                payload,
                TxClass::LeaseOwner,
                &owner,
                None,
                None,
            )
        }
        OpSpec::RebootRecovery { .. } => OpOutcome::Error(PyErr::value_error(
            "reboot recovery 由 session actor 以登入 run 驅動（OpRunner 不承接）",
        )),
        OpSpec::DetectTemplate { .. } => OpOutcome::Detected(None),
        OpSpec::FileTransfer(plan) => run_file_transfer(ctx, grant, plan),
    }
}

/// P8 Task 6：`TransferIds`（Python `uuid.uuid4().hex[:n]`）以 `OpCtx.rng` 產生。
struct RngIds<'a> {
    rng: &'a (dyn Fn(&mut [u8]) + Send + Sync),
}

impl TransferIds for RngIds<'_> {
    fn hex(&mut self, n: usize) -> String {
        let rng = self.rng;
        let mut fill = |bytes: &mut [u8]| rng(bytes);
        sw_proto::pycompat::uuid4_hex(&mut fill)
            .chars()
            .take(n)
            .collect()
    }
}

/// P8 Task 6：檔案傳輸執行體（`session_manager.py::file_push`／`file_pull` 的 I/O 段＋`_file_tx_rejected_result`）。
///
/// 引擎經 [`OpTransferPort`] 送出（同一 grant 的 TX operation、`TxClass::FileTransfer`）；等待監看 drain Phase 1 的
/// 傳輸取消世代（T5），release／recover／shutdown 時盡快返回、不自動重送。傳輸中被拒依 OD-62 映射：
/// - quiet 且被拒那筆零寫出 → 原樣交回 actor（`AUTOBOOT_QUIET` 的 `retry_after_s` 取 actor 的 quiet 狀態）；
/// - quiet／cancelled／stale_generation／draining：整段已確認寫出 ≥1 byte → 寫 `command_aborted_in_flight` META
///   （與 drain 回條以 `claim_abort_meta` 互斥）並回 `COMMAND_ABORTED_IN_FLIGHT`；否則 `FLUSHED_BY_RECOVERY`；
/// - 其餘（flashing、WAL、owner、結果不明等）→ 傳輸自身的 `TRANSFER_TIMEOUT`。
///
/// push 在 chunk 迴圈內被拒時附 `chunks_sent`／`chunks_total`。
fn run_file_transfer(ctx: &OpCtx, grant: &OpGrant, plan: FileTransferPlan) -> OpOutcome {
    let cancel = RunCancel::new(&ctx.rx);
    let mut port = OpTransferPort::new(ctx, grant, &cancel);
    let mut ids = RngIds { rng: &*ctx.rng };
    let result = match &plan {
        FileTransferPlan::Push(p) => push_file(&mut port, &StdLocalFiles, &mut ids, p),
        FileTransferPlan::Pull(p) => pull_file(&mut port, &StdLocalFiles, &mut ids, p),
    };
    let confirmed = port.confirmed_bytes();
    OpOutcome::FileTransfer(match result {
        Err(TransferAbort::TxRejected {
            rej,
            chunks,
            transfer_cmd_id,
        }) => {
            let cmd_id = if transfer_cmd_id.is_empty() {
                format!("file:{}", grant.op_id.0)
            } else {
                transfer_cmd_id
            };
            map_file_tx_rejected(ctx, rej, chunks, cmd_id, confirmed)
        }
        other => other,
    })
}

/// `_file_tx_rejected_result` 中不需 session 狀態的部分（見 [`run_file_transfer`]）。
fn map_file_tx_rejected(
    ctx: &OpCtx,
    rej: TxRejection,
    chunks: Option<(usize, usize)>,
    transfer_cmd_id: String,
    confirmed: usize,
) -> Result<PyDict, TransferAbort> {
    let code = match rej.reason {
        RejectReason::Quiet if rej.rejected_confirmed == 0 => {
            return Err(TransferAbort::TxRejected {
                rej,
                chunks,
                transfer_cmd_id,
            });
        }
        RejectReason::Quiet
        | RejectReason::Cancelled
        | RejectReason::StaleGeneration
        | RejectReason::Draining => {
            if confirmed > 0 {
                append_transfer_aborted_meta(ctx, &transfer_cmd_id, confirmed, rej.unknown);
                "COMMAND_ABORTED_IN_FLIGHT"
            } else {
                "FLUSHED_BY_RECOVERY"
            }
        }
        RejectReason::Other => "TRANSFER_TIMEOUT",
    };
    Ok(file_error_with_progress(code, chunks))
}

/// `{"ok": False, "error_code": code, **progress}`（push chunk 迴圈內被拒時附 `chunks_sent`／`chunks_total`）。
pub fn file_error_with_progress(code: &str, chunks: Option<(usize, usize)>) -> PyDict {
    let mut d = pydict! { "ok" => false, "error_code" => code };
    if let Some((sent, total)) = chunks {
        d.insert("chunks_sent", py_int(sent as i128));
        d.insert("chunks_total", py_int(total as i128));
    }
    d
}

/// Python `_append_aborted_in_flight_meta`（file.* 與一般命令共用欄位）：`cmd_id` 為傳輸前綴、`confirmed_tx_bytes`
/// 為整段累計；被拒那筆結果不明 → `unknown`，否則該筆必未完整提交 → `partial`。只在取得 META 寫入權時寫一次。
fn append_transfer_aborted_meta(ctx: &OpCtx, cmd_id: &str, confirmed: usize, unknown: bool) {
    if !ctx.registry.claim_abort_meta(cmd_id) {
        return;
    }
    let mut meta = PyDict::new();
    meta.insert("event", PyValue::from("command_aborted_in_flight"));
    meta.insert("confirmed_tx_bytes", py_int(confirmed as i128));
    meta.insert(
        "tx_outcome",
        PyValue::from(if unknown { "unknown" } else { "partial" }),
    );
    let _ = ctx.wal.append(WalAppendReq {
        com: &ctx.com,
        dir: "META",
        source: "system",
        payload: b"",
        cmd_id: Some(cmd_id),
        loss_flag: false,
        meta: Some(meta),
    });
}

fn command_payload(command: &str) -> Vec<u8> {
    let mut payload = command.as_bytes().to_vec();
    if !payload.ends_with(b"\n") {
        payload.push(b'\n');
    }
    payload
}

/// self-test 專用 shell 框架；printf 的格式字串與隨機 marker nonce 分開，TX 回顯不含完整預期標記。
pub(crate) fn self_test_probe_payload(probe: &str, marker_nonce: &str) -> Vec<u8> {
    command_payload(&format!(
        "( {probe} ) && printf '\\n__SW_ST_%s_OK__\\n' '{marker_nonce}'"
    ))
}

/// 經 TxWriter 送出一筆 TX 並等待 `TxReport`（writer 已停止時視為 `Frozen` 拒絕）。
struct SendMeta<'a> {
    class: TxClass,
    source: &'a str,
    cmd_id: Option<&'a str>,
    log: bool,
    secret_tx: Option<SecretTx>,
}

fn send(
    ctx: &OpCtx,
    grant: &OpGrant,
    payload: &[u8],
    class: TxClass,
    source: &str,
    cmd_id: Option<&str>,
    log: bool,
) -> TxReport {
    send_with_secret(ctx, grant, payload, class, source, cmd_id, log, None)
}

fn send_with_enqueue_hook(
    ctx: &OpCtx,
    grant: &OpGrant,
    payload: &[u8],
    meta: SendMeta<'_>,
    after_enqueue: impl FnOnce(),
) -> TxReport {
    let (reply, report) = crossbeam_channel::bounded(1);
    let permit = TxPermit {
        op_id: grant.op_id,
        epoch: grant.epoch,
        owner_gen: grant.owner_gen,
        fsm_gen: grant.fsm_gen,
        class: meta.class,
        source: meta.source.to_string(),
        cmd_id: meta.cmd_id.map(str::to_string),
        log: meta.log,
        secret_tx: meta.secret_tx,
        // 07 D-03：06 既有 permit 建構點一律 `None`。
        input_epoch: None,
        replay_hold: None,
        probe_id: None,
    };
    let frozen = TxReport {
        op_id: grant.op_id,
        epoch: grant.epoch,
        result: sw_pal::TxResult {
            outcome: TxOutcome::NotSubmitted,
            error: None,
        },
        wal: None,
        reject: Some(FenceReject::Frozen),
    };
    let job = TxJob {
        permit,
        payload: payload.to_vec(),
        reply,
        aggregate: None,
    };
    let mut human_submit_guard = matches!(
        meta.class,
        TxClass::HumanLine | TxClass::HumanInteractiveOpen
    )
    .then(|| ctx.rx.begin_human_submit());
    let queued = if let Some(guard) = human_submit_guard.as_mut() {
        ctx.rx.with_human_submit_gate(
            guard,
            job,
            |job| ctx.tx.try_enqueue_job(job),
            || ctx.tx.capacity_generation(),
            |generation| ctx.tx.wait_for_capacity(generation),
        )
    } else {
        ctx.tx.enqueue_job_blocking(job)
    };
    if queued.is_err() {
        drop(human_submit_guard);
        return frozen;
    }
    after_enqueue();
    let tx_report = ctx.tx.wait_report(&report).unwrap_or(frozen);
    drop(human_submit_guard);
    tx_report
}

fn send_with_secret(
    ctx: &OpCtx,
    grant: &OpGrant,
    payload: &[u8],
    class: TxClass,
    source: &str,
    cmd_id: Option<&str>,
    log: bool,
    secret_tx: Option<SecretTx>,
) -> TxReport {
    send_with_enqueue_hook(
        ctx,
        grant,
        payload,
        SendMeta {
            class,
            source,
            cmd_id,
            log,
            secret_tx,
        },
        || {},
    )
}

/// `test-fakes` 對 trusted-human `HumanLine` enqueue 的入口覆蓋；共用正式 `send` 的容量等待與 submit guard。
#[cfg(feature = "test-fakes")]
pub fn send_human_line_for_test(ctx: &OpCtx, grant: &OpGrant, payload: &[u8]) -> TxReport {
    send(ctx, grant, payload, TxClass::HumanLine, "human:i294-r15-test", None, true)
}

/// 動態樣式（每次 op 才產生，如 self-test marker）的編譯；不可編譯時退回 `(?!)`。profile 樣式改用 `ctx.patterns`。
fn compile_or_never(pattern: &str) -> PyRegex {
    compile(pattern, PyFlags(0))
        .or_else(|_| compile("(?!)", PyFlags(0)))
        .expect("(?!) 必可編譯")
}

fn secs(value: f64) -> Duration {
    Duration::try_from_secs_f64(value.max(0.0)).unwrap_or(Duration::MAX)
}

/// `wait_for_regex_from(pattern, offset, timeout)`（期限依注入 Clock）。
fn wait_regex_from(ctx: &OpCtx, re: &PyRegex, from: u64, timeout_s: f64) -> bool {
    ctx.rx
        .wait_for_regex_from(re, from, secs(timeout_s), &*ctx.clock)
        .is_some()
}

/// 命令已寫出位元組後中止的 META（每筆命令最多一次）；`reason` 只在 TX 之外的原因中止時帶。
fn append_abort_meta(
    ctx: &OpCtx,
    confirmed: usize,
    tx_outcome: &str,
    reason: Option<&str>,
    cmd_id: &str,
) {
    let mut meta = PyDict::new();
    meta.insert("event", PyValue::from("command_aborted_in_flight"));
    meta.insert("confirmed_tx_bytes", py_int(confirmed as i128));
    meta.insert("tx_outcome", PyValue::from(tx_outcome));
    if let Some(reason) = reason {
        meta.insert("reason", PyValue::from(reason));
    }
    if ctx.registry.claim_abort_meta(cmd_id) {
        let _ = ctx.wal.append(WalAppendReq {
            com: &ctx.com,
            dir: "META",
            source: "system",
            payload: b"",
            cmd_id: Some(cmd_id),
            loss_flag: false,
            meta: Some(meta),
        });
    }
}

/// issue 468（BC-55）：actor 已證實板子重開並中止等待。命令已是終態（取消）時不寫 META。
fn aborted_by_reboot(
    ctx: &OpCtx,
    cmd_id: &str,
    confirmed: usize,
    pre_offset: u64,
    capture_start_wal_seq: u64,
) -> OpOutcome {
    if !ctx.registry.is_terminal(cmd_id) {
        append_abort_meta(ctx, confirmed, "complete", Some("reboot"), cmd_id);
    }
    let (raw, last_rx_wal_seq) = ctx.rx.text_snapshot_from(pre_offset, capture_start_wal_seq);
    OpOutcome::AbortedByReboot {
        stdout: clean_text(&raw),
        last_rx_wal_seq,
    }
}

/// Python `_map_aborted_result`（非 drain 中止）：TX 未完整提交時的命令結果碼。
fn map_send_failure(ctx: &OpCtx, report: &TxReport, requested: usize, cmd_id: &str) -> PyDict {
    let confirmed = confirmed_of(report);
    let unknown = matches!(report.result.outcome, TxOutcome::Unknown { .. });
    if confirmed > 0 {
        let tx_outcome = if unknown {
            "unknown"
        } else if confirmed < requested {
            "partial"
        } else {
            "complete"
        };
        append_abort_meta(ctx, confirmed, tx_outcome, None, cmd_id);
        return pydict! { "ok" => false, "error_code" => "COMMAND_ABORTED_IN_FLIGHT" };
    }
    if unknown {
        return pydict! { "ok" => false, "error_code" => "SEND_FAILED" };
    }
    let code = match report.reject {
        Some(FenceReject::Quiet | FenceReject::ReconfirmPending) => "AUTOBOOT_QUIET",
        Some(FenceReject::Cancelled | FenceReject::StaleEpoch | FenceReject::Frozen) => {
            "FLUSHED_BY_RECOVERY"
        }
        _ => "SEND_FAILED",
    };
    pydict! { "ok" => false, "error_code" => code }
}

/// passthrough 完成條件（`_passthrough_completion_pattern`）：completion_regex → 可用 prompt → None。
fn passthrough_completion_pattern<'a>(
    prompt: &'a SharedRegex,
    completion: Option<&'a SharedRegex>,
) -> Option<&'a SharedRegex> {
    if let Some(pattern) = completion {
        return Some(pattern);
    }
    prompt.valid_completion().then_some(prompt)
}

/// 命令 TX 類別（Python `session_manager.py:6603-6607`、`:6414-6419` 的 `"human_line" if human else "agent"`）：
/// 只看 `SubmitReq::is_trusted_human()`（RPC 依原始 source 判定的 `trusted_human` OR `HumanConsole`），永不看 source 字首。
fn command_tx_class(q: &QueuedCommand) -> TxClass {
    if q.req.is_trusted_human() {
        TxClass::HumanLine
    } else {
        TxClass::Command
    }
}

struct CompletionObservationGuard {
    rx: Arc<RxShared>,
    op_id: u64,
}

impl Drop for CompletionObservationGuard {
    fn drop(&mut self) {
        self.rx
            .finish_command_completion_observation(self.op_id);
    }
}

/// 期限（或 silence cutoff）快照自己認不出候選、但先前的候選還在（規則 C-1a）。
struct SurvivingCandidate {
    stdout: String,
    /// 該候選的判定；座標以期限快照為準。
    decision: CompletionDecision,
}

fn run_command(ctx: &OpCtx, grant: &OpGrant, q: &QueuedCommand, line_quiet_ns: u64) -> OpOutcome {
    let t = &ctx.profile.template;
    let mode = q.req.execution_mode().to_string();
    let command = q.req.command.as_str();
    let cmd_id = q.cmd_id.as_str();
    let timeout_s = q.req.timeout_s;
    let completion_regex = q.req.completion_regex.as_deref();
    // 與 RPC、admission 共用同一份編譯結果（計畫 C2）。
    let completion_shared = q.req.completion_regex.as_ref();
    let passthrough = t.platform == "passthrough";
    // G3（Python `session_manager.py:6840-6868`）：`expect_reboot` 不看命令文字、也不排除 passthrough，
    // 一律走 reboot 分支；命令文字猜法只對非 passthrough 生效。分流先於 completion pattern 與
    // `command_completion` META，故旗標優先於 `completion_regex`。
    let guessed_reboot = !passthrough && is_reboot_command(command);
    if q.req.expect_reboot {
        // Python `session_manager.py:6842-6851`：旗標 true 即於分流與命令 TX 之前寫稽核 META（不看是否猜中、
        // 不排除 passthrough）；契約 `contracts/wal_meta_events.schema.json` 的 `command_expect_reboot`。
        let mut meta = PyDict::new();
        meta.insert("event", PyValue::from("command_expect_reboot"));
        meta.insert("expect_reboot", PyValue::Bool(true));
        let _ = ctx.wal.append(WalAppendReq {
            com: &ctx.com,
            dir: "META",
            source: "system",
            payload: b"",
            cmd_id: Some(cmd_id),
            loss_flag: false,
            meta: Some(meta),
        });
    }
    if q.req.expect_reboot || guessed_reboot {
        // Python `session_manager.py:6860-6864`：旗標且非猜中（串接命令、passthrough）→ prompt 何時回來由
        // `--cmd-timeout`／`--expected-duration` 界定；猜中的單獨 reboot 傳 `None`，維持 `min(timeout, 2 s)`。
        // `max(timeout_s, expected_duration_s or 0.0)` 依 Python `max` 語意：後者嚴格較大才取後者（NaN 不勝出）。
        let prompt_wait_s = (q.req.expect_reboot && !guessed_reboot).then(|| {
            let expected = q.req.expected_duration_s.unwrap_or(0.0);
            if expected > timeout_s {
                expected
            } else {
                timeout_s
            }
        });
        return run_reboot(ctx, grant, q, &mode, prompt_wait_s);
    }
    let completion_pattern = if passthrough {
        passthrough_completion_pattern(&ctx.patterns.prompt, completion_shared)
    } else {
        Some(completion_shared.unwrap_or(&ctx.patterns.prompt))
    };
    let (pre_tx_offset, pre_tx_wal_seq) = ctx.rx.capture_cursor();
    let line_activity_before_send = ctx.rx.line_activity_generation();
    let human_tx_before_send = ctx.rx.human_tx_state();
    let human_submit_start_before_send = ctx.rx.human_submit_start_count();
    let echo_prompt_re = (!passthrough
        && completion_regex.is_none()
        && !q.req.is_trusted_human()
        && matches!(mode.as_str(), "line" | "background"))
    .then(|| regex_or_never(&ctx.patterns.prompt));
    let echo_evaluator =
        echo_prompt_re.map(|prompt_re| CompletionEvaluator::new(command, prompt_re));
    let _completion_observation = echo_evaluator.as_ref().map(|_| {
        ctx.rx.begin_command_completion_observation(grant.op_id.0);
        CompletionObservationGuard {
            rx: ctx.rx.clone(),
            op_id: grant.op_id.0,
        }
    });
    if let Some(pattern) = completion_regex {
        let mut meta = PyDict::new();
        meta.insert("event", PyValue::from("command_completion"));
        meta.insert("completion_regex", PyValue::from(pattern));
        let _ = ctx.wal.append(WalAppendReq {
            com: &ctx.com,
            dir: "META",
            source: "system",
            payload: b"",
            cmd_id: Some(cmd_id),
            loss_flag: false,
            meta: Some(meta),
        });
    }
    let payload = command_payload(command);
    let report = send_with_secret(
        ctx,
        grant,
        &payload,
        command_tx_class(q),
        &q.req.source,
        Some(cmd_id),
        true,
        q.req.secret_tx.clone(),
    );
    if !fully_sent(&report, payload.len()) {
        return OpOutcome::CommandResult(map_send_failure(ctx, &report, payload.len(), cmd_id));
    }
    let tx_settled_at = ctx.clock.mono_ns();
    let command_boundary = echo_evaluator
        .as_ref()
        .and_then(|_| ctx.rx.command_tx_boundary(grant.op_id.0));
    let pre_offset = command_boundary
        .as_ref()
        .map_or(pre_tx_offset, |boundary| boundary.rx_offset);
    let capture_start_wal_seq = command_boundary
        .as_ref()
        .map_or(pre_tx_wal_seq, |boundary| boundary.last_wal_seq);
    let human_tx_before = command_boundary
        .as_ref()
        .map_or(human_tx_before_send, |boundary| boundary.human_tx_state);
    let human_submit_start_before = command_boundary.as_ref().map_or(
        human_submit_start_before_send,
        |boundary| boundary.human_submit_start_count,
    );
    let human_signal_at_command_start = command_boundary.as_ref().is_some_and(|boundary| {
        boundary.human_tx_state.pending_human
            || boundary.human_tx_state.raw_line_open
            || boundary.human_in_flight > 0
            || boundary.tx_submit_pending
    });
    let watermark_before = command_boundary
        .as_ref()
        .map_or_else(|| ctx.rx.watermark(), |boundary| boundary.watermark);
    let completion_identity = command_boundary
        .as_ref()
        .map(|boundary| (boundary.watermark.0, boundary.prompt_revision));
    let pending_human_before = echo_evaluator
        .as_ref()
        .is_some_and(|_| human_tx_before.pending_human);

    let effective_timeout = match q.req.expected_duration_s {
        Some(expected) => timeout_s.max(expected),
        None => timeout_s,
    };
    let deadline = ctx
        .clock
        .mono_ns()
        .saturating_add((effective_timeout.max(0.0) * 1_000_000_000.0) as u64);
    if echo_evaluator.is_some() {
        ctx.rx
            .set_command_completion_deadline(grant.op_id.0, deadline);
    }
    let wait_re = completion_pattern.map_or_else(|| never(), |pattern| regex_or_never(pattern));
    let mut matched = false;
    let mut completion_stdout = None;
    let mut completion_partial = false;
    let mut completion_timeout_snapshot: Option<RxSnapshot> = None;
    let mut completion_timeout_observation: Option<LineDecisionObservation> = None;
    let mut completion_silence_expired = false;
    let mut completion_surviving_candidate: Option<SurvivingCandidate> = None;
    let mut timeout_rescue_guard = None;
    #[cfg(feature = "test-fakes")]
    let line_quiet_ns = ctx.rx.line_quiet_override_for_test().unwrap_or(line_quiet_ns);
    // t_c 屬於整筆命令，故等待條件建立在 silence chunk 迴圈之外。
    let line_quiet = echo_prompt_re
        .filter(|_| mode == "line" && line_quiet_ns != 0)
        .map(|prompt_re| {
            let line_prefix = command_boundary
                .as_ref()
                .and_then(|boundary| boundary.line_prefix_before_from.as_deref());
            LineQuietWait::new(
                line_quiet_ns,
                tx_settled_at,
                line_activity_before_send,
                pre_offset,
                CandidateScreen::new(command, prompt_re, line_prefix),
            )
        });
    if let Some(evaluator) = echo_evaluator.as_ref() {
        // 一般命令改用 snapshot evaluator 後，仍讓既有 prompt-wait 屏障看見等待起點。
        #[cfg(feature = "test-fakes")]
        ctx.rx.prompt_completion_wait_started_for_test();

        // 靜默 chunk 與絕對 operation deadline 使用相同的 human TX 救援分流。
        let silence_limit = timeout_s.min(30.0);
        'completion_wait: loop {
            let now = ctx.clock.mono_ns();
            let chunk_ns = secs(silence_limit)
                .as_nanos()
                .min(u64::MAX as u128) as u64;
            // 靜默 cutoff 不得在觀察期尚未結束時觸發救援；絕對期限仍優先。
            let chunk_ns = line_quiet
                .as_ref()
                .map_or(chunk_ns, |quiet| chunk_ns.max(quiet.quiet_ns().saturating_add(1)));
            let wait_deadline = deadline.min(now.saturating_add(chunk_ns));
            let pre_rx = ctx.rx.snapshot_len();
            let evaluate = |snapshot: &RxSnapshot| {
                    if completion_identity.is_some_and(|(epoch, prompt_revision)| {
                        snapshot.watermark.0 != epoch
                            || snapshot.prompt_revision != prompt_revision
                    }) {
                        return None;
                    }
                    let human_tx_state = snapshot.human_tx_state;
                    let human_tx_seen = human_signal_at_command_start
                        || pending_human_before
                        || snapshot.human_submit_start_count > human_submit_start_before
                        || human_tx_state.generation > human_tx_before.generation;
                    let human = CompletionHumanContext::new(
                        human_tx_seen,
                        snapshot.human_in_flight,
                        snapshot.tx_submit_pending,
                    )
                    .with_pending_human(pending_human_before || human_tx_state.pending_human);
                    let raw_half_line =
                        human_tx_before.raw_line_open || human_tx_state.raw_line_open;
                    let tx_boundary_echo_eligible = snapshot.base == pre_offset
                        && command_boundary.is_some()
                        && !snapshot.trimmed_before_from
                        && !human_signal_at_command_start
                        && !raw_half_line
                        && human.permits_tx_boundary_echo_assumption();
                    if snapshot.line_cut {
                        return evaluator
                            .literal_line_candidate(
                                &snapshot.text, human, raw_half_line,
                                snapshot.prompt_evidence.as_ref().map(|e| e.literal.as_str()),
                                snapshot.line_prefix_before_from.as_deref(),
                                tx_boundary_echo_eligible,
                            )
                            .map(|candidate| {
                                let decision = Some(candidate.decision(true));
                                (candidate.stdout, true, decision, None)
                            });
                    }
                    let (evaluation, observed_prompt, decision) = evaluator
                        .evaluate_snapshot_with_decision(
                            &snapshot.text,
                            human,
                            raw_half_line,
                            snapshot
                                .prompt_evidence
                                .as_ref()
                                .map(|evidence| evidence.literal.as_str()),
                            snapshot.trimmed_before_from,
                            snapshot.line_prefix_before_from.as_deref(),
                            snapshot.line_prefix_fresh_for_evidence,
                            tx_boundary_echo_eligible,
                        );
                    // 純分類：觀察到的 prompt 只作為提議，由等待器在採用重驗通過後才寫入 evidence。
                    match evaluation {
                        CompletionEvaluation::Complete { stdout } => {
                            Some((stdout, false, decision, observed_prompt))
                        }
                        CompletionEvaluation::Partial { stdout } => {
                            Some((stdout, true, decision, observed_prompt))
                        }
                        CompletionEvaluation::Pending | CompletionEvaluation::Uncertain { .. } => {
                            if mode == "line" {
                                evaluator.intermediate_candidate(
                                    &snapshot.text, human, raw_half_line,
                                    snapshot.prompt_evidence.as_ref().map(|e| e.literal.as_str()),
                                    snapshot.line_prefix_before_from.as_deref(),
                                    tx_boundary_echo_eligible,
                                ).map(|candidate| {
                                    let decision = line_quiet.as_ref().map(|_| candidate.decision(true));
                                    // 中間候選不學 evidence（設計 r2f2d6 不變式 15）。
                                    (candidate.stdout, true, decision, None)
                                })
                            } else { None }
                        }
                    }
                };
            // C-1a：t_c 仍有效時再判一次候選是否還在。先看截到最後一個完整行的內容（含中間候選），
            // 再看 t_c 那次的候選所在行是否仍以同一字面開頭；都不成立表示候選已被推翻，照舊走 recovery。
            let surviving_candidate = |snapshot: &RxSnapshot| {
                let seen = line_quiet.as_ref().and_then(LineQuietWait::candidate)?;
                let complete_lines = snapshot.text.rfind('\n').map(|end| RxSnapshot {
                    text: snapshot.text[..=end].to_string(),
                    ..snapshot.clone()
                });
                complete_lines
                    .into_iter()
                    .chain(std::iter::once_with(|| snapshot.as_published_at(&seen)))
                    .find_map(|earlier| {
                        let (_, _, decision, _) = evaluate(&earlier)?;
                        let decision = decision?;
                        let stdout = evaluator.stdout_with_surviving_candidate(
                            &snapshot.text,
                            &earlier.text,
                            &decision,
                            snapshot.line_prefix_before_from.as_deref(),
                            earlier.base == pre_offset
                                && command_boundary.is_some()
                                && !earlier.trimmed_before_from,
                        )?;
                        Some(SurvivingCandidate { stdout, decision })
                    })
            };
            let outcome = ctx.rx.wait_for_command_snapshot_until_from(
                pre_offset, wait_deadline, human_tx_before, watermark_before,
                &*ctx.clock, line_quiet.as_ref(), evaluate,
                |value: &(String, bool, Option<CompletionDecision>, Option<String>)| value.3.as_deref(),
                || command_op_authority(ctx, grant, cmd_id),
                || ctx.rx.command_wait_aborted(grant.op_id.0),
            );
            match outcome {
                SnapshotWaitResult::Aborted => {
                    let confirmed = confirmed_of(&report);
                    return aborted_by_reboot(ctx, cmd_id, confirmed, pre_offset, capture_start_wal_seq);
                }
                SnapshotWaitResult::Matched {
                    snapshot,
                    value: (stdout, partial, decision, _),
                    observation,
                    authorized,
                } => {
                    // 設計 §3.11：有效判定已線性化採用且離開 gate／RX 鎖，於發布結果前寫一次 META。
                    // 命令已中止（`authorized=false`，BC-22 h4c9）：判定已過期，不寫決策記號；結果照原時機返回。
                    if let Some(mut decision) = decision.filter(|_| authorized) {
                        // 採用時靜置未滿＝以飢餓上限採用（BC-30），另記 reason 供查證。
                        if observation.is_some_and(|observation| !observation.quiet_settled()) {
                            decision.mark_quiet_starved();
                        }
                        append_command_prompt_decision_meta(
                            ctx,
                            cmd_id,
                            capture_start_wal_seq,
                            &snapshot,
                            &decision,
                            CommandPromptDecisionCommit {
                                observation,
                                kind: DecisionKind::Completed,
                            },
                        );
                    }
                    completion_stdout = Some(stdout);
                    completion_partial = partial;
                    matched = true;
                    break;
                }
                SnapshotWaitResult::TimedOut {
                    last_snapshot,
                    observation,
                } => {
                    if ctx.clock.mono_ns() >= deadline {
                        completion_surviving_candidate =
                            last_snapshot.as_ref().and_then(surviving_candidate);
                        completion_timeout_snapshot = last_snapshot;
                        completion_timeout_observation = observation;
                        break;
                    }
                    let Some(snapshot) = last_snapshot else {
                        break;
                    };
                    if ctx.rx.snapshot_len() != pre_rx {
                        continue;
                    }
                    // C-1b：補檢查沒做完就不在靜默 cutoff 結案，續等並繼續檢查，最晚由絕對期限處理。
                    if line_quiet.as_ref().is_some_and(LineQuietWait::scan_unfinished) {
                        continue;
                    }

                    let (rescue_guard, submit_window_has_human_tx) = ctx.rx.begin_timeout_decision(
                        human_submit_start_before,
                        human_tx_before,
                        pending_human_before,
                        ctx.clock.mono_ns(),
                    );
                    let human_tx_seen = human_signal_at_command_start
                        || pending_human_before
                        || submit_window_has_human_tx;
                    let human_tx_state = snapshot.human_tx_state;
                    let human = CompletionHumanContext::new(
                        human_tx_seen,
                        snapshot.human_in_flight,
                        snapshot.tx_submit_pending,
                    )
                    .with_pending_human(pending_human_before || human_tx_state.pending_human);
                    let prompt_evidence = snapshot
                        .prompt_evidence
                        .as_ref()
                        .map(|evidence| evidence.literal.as_str());
                    let raw_half_line =
                        human_tx_before.raw_line_open || human_tx_state.raw_line_open;
                    let tx_boundary_echo_eligible = snapshot.base == pre_offset
                        && command_boundary.is_some()
                        && !snapshot.trimmed_before_from
                        && !human_signal_at_command_start
                        && !raw_half_line
                        && human.permits_tx_boundary_echo_assumption();
                    let (timeout_evaluation, _) = evaluator
                        .evaluate_snapshot_with_tx_boundary_assumption(
                            &snapshot.text,
                            human,
                            raw_half_line,
                            prompt_evidence,
                            snapshot.trimmed_before_from,
                            snapshot.line_prefix_before_from.as_deref(),
                            snapshot.line_prefix_fresh_for_evidence,
                            tx_boundary_echo_eligible,
                        );
                    let stale_identity = completion_identity.is_some_and(|(epoch, prompt_revision)| {
                        snapshot.active_epoch != epoch || snapshot.prompt_revision != prompt_revision
                    });
                    let stale_proven_candidate_stdout =
                        if !human_tx_seen
                            && !matches!(
                                timeout_evaluation,
                                CompletionEvaluation::Uncertain { .. }
                            )
                            && stale_identity
                        {
                            let active_prompt = snapshot
                                .active_prompt_regex
                                .0
                                .as_deref()
                                .unwrap_or(evaluator.prompt());
                            CompletionEvaluator::new(command, active_prompt)
                                .stale_timeout_proven_candidate_stdout(
                                    &snapshot.text,
                                    human,
                                    raw_half_line,
                                    prompt_evidence,
                                    snapshot.line_prefix_before_from.as_deref(),
                                    snapshot.line_prefix_fresh_for_evidence,
                                )
                        } else {
                            None
                        };
                    // C-1a：靜默 cutoff 與期限採同一分流；候選還在者不送救援鍵。
                    let surviving = matches!(timeout_evaluation, CompletionEvaluation::Pending)
                        .then(|| surviving_candidate(&snapshot))
                        .flatten()
                        .filter(|_| !human_tx_seen && !stale_identity);
                    // issue 458：靜默 cutoff 與期限採同一分流。
                    let background_prompt_seen = mode == "background" && !stale_identity && !human_tx_seen
                        && background_prompt_seen_in(
                            evaluator, &snapshot, human, raw_half_line, tx_boundary_echo_eligible,
                        );
                    if human_tx_seen
                        || matches!(
                            timeout_evaluation,
                            CompletionEvaluation::Uncertain { .. }
                        )
                        || stale_proven_candidate_stdout.is_some()
                        || surviving.is_some()
                        || background_prompt_seen
                    {
                        let stdout = stale_proven_candidate_stdout
                            .or(surviving.map(|surviving| surviving.stdout))
                            .unwrap_or_else(|| {
                            evaluator.partial_stdout_with_tx_boundary_assumption(
                                &snapshot.text,
                                human,
                                raw_half_line,
                                prompt_evidence,
                                snapshot.trimmed_before_from,
                                snapshot.line_prefix_before_from.as_deref(),
                                snapshot.line_prefix_fresh_for_evidence,
                                tx_boundary_echo_eligible,
                            )
                        });
                        let (_, last_rx_wal_seq) =
                            ctx.rx.text_snapshot_from(pre_offset, capture_start_wal_seq);
                        #[cfg(feature = "test-fakes")]
                        ctx.rx.human_timeout_decision_hook_for_test();
                        return OpOutcome::CompletionUncertain {
                            stdout,
                            last_rx_wal_seq,
                        };
                    }

                    // 無 human TX 時，靜默逾時沿用完整基線 recovery 結果。
                    #[cfg(feature = "test-fakes")]
                    ctx.rx.timeout_rescue_decision_hook_for_test();
                    timeout_rescue_guard = Some(rescue_guard);
                    completion_silence_expired = true;
                    break 'completion_wait;
                }
            }
        }
    } else {
        // completion_regex／producer 路徑保留原有靜默 chunk 與恢復時序。
        let silence_limit = timeout_s.min(30.0);
        loop {
            let now = ctx.clock.mono_ns();
            if now >= deadline {
                break;
            }
            let remaining = (deadline - now) as f64 / 1_000_000_000.0;
            let wait_chunk = silence_limit.min(remaining);
            let pre_rx = ctx.rx.snapshot_len();
            if wait_regex_from(ctx, &wait_re, pre_offset, wait_chunk) {
                matched = true;
                break;
            }
            if ctx.rx.snapshot_len() == pre_rx {
                break;
            }
        }
    }
    if !matched {
        if let Some(evaluator) = echo_evaluator.as_ref() {
            if completion_silence_expired {
                return recover_after_failure(
                    ctx,
                    grant,
                    timeout_s,
                    command,
                    &ctx.patterns.prompt,
                    pre_offset,
                    capture_start_wal_seq,
                    passthrough,
                    Some((cmd_id, confirmed_of(&report))),
                    false,
                    timeout_rescue_guard.take(),
                );
            }
            let snapshot = completion_timeout_snapshot
                .expect("absolute deadline wait returns its filtered timeout snapshot");
            let (rescue_guard, submit_window_has_human_tx) = ctx.rx.begin_timeout_decision(
                human_submit_start_before,
                human_tx_before,
                pending_human_before,
                ctx.clock.mono_ns(),
            );
            let human_tx_seen = human_signal_at_command_start
                || pending_human_before
                || submit_window_has_human_tx;
            let human_tx_state = snapshot.human_tx_state;
            let human = CompletionHumanContext::new(
                human_tx_seen,
                snapshot.human_in_flight,
                snapshot.tx_submit_pending,
            )
            .with_pending_human(pending_human_before || human_tx_state.pending_human);
            let prompt_evidence = snapshot
                .prompt_evidence
                .as_ref()
                .map(|evidence| evidence.literal.as_str());
            let raw_half_line =
                human_tx_before.raw_line_open || human_tx_state.raw_line_open;
            let tx_boundary_echo_eligible = snapshot.base == pre_offset
                && command_boundary.is_some()
                && !snapshot.trimmed_before_from
                && !human_signal_at_command_start
                && !raw_half_line
                && human.permits_tx_boundary_echo_assumption();
            let (timeout_evaluation, _, timeout_decision) = evaluator
                .evaluate_snapshot_with_decision(
                    &snapshot.text,
                    human,
                    raw_half_line,
                    prompt_evidence,
                    snapshot.trimmed_before_from,
                    snapshot.line_prefix_before_from.as_deref(),
                    snapshot.line_prefix_fresh_for_evidence,
                    tx_boundary_echo_eligible,
                );
            #[cfg(feature = "test-fakes")]
            if mode == "line" {
                let classified_at = completion_timeout_observation
                    .map(|observation| observation.decision_mono_ns)
                    .unwrap_or_else(|| ctx.clock.mono_ns());
                ctx.rx.emit_line_quiet_event_for_test(
                    crate::uart_bridge::LineQuietEvent::DeadlineClassified {
                        at_ns: classified_at,
                    },
                );
            }
            // 此呼叫只取 partial stdout；即使 snapshot 能匹配 echo/prompt，也不會改判為成功。
            let stdout = evaluator.partial_stdout_with_tx_boundary_assumption(
                &snapshot.text,
                human,
                raw_half_line,
                prompt_evidence,
                snapshot.trimmed_before_from,
                snapshot.line_prefix_before_from.as_deref(),
                snapshot.line_prefix_fresh_for_evidence,
                tx_boundary_echo_eligible,
            );
            let stale_identity = completion_identity.is_some_and(|(epoch, prompt_revision)| {
                snapshot.active_epoch != epoch || snapshot.prompt_revision != prompt_revision
            });
            let stale_proven_candidate_stdout =
                if !human_tx_seen
                    && !matches!(
                        timeout_evaluation,
                        CompletionEvaluation::Uncertain { .. }
                    )
                    && stale_identity
                {
                    let active_prompt = snapshot
                        .active_prompt_regex
                        .0
                        .as_deref()
                        .unwrap_or(evaluator.prompt());
                    CompletionEvaluator::new(command, active_prompt)
                        .stale_timeout_proven_candidate_stdout(
                            &snapshot.text,
                            human,
                            raw_half_line,
                            prompt_evidence,
                            snapshot.line_prefix_before_from.as_deref(),
                            snapshot.line_prefix_fresh_for_evidence,
                        )
                } else {
                    None
                };
            let intermediate_candidate = if mode == "line" && !stale_identity && !human_tx_seen
                && !matches!(timeout_evaluation, CompletionEvaluation::Uncertain { .. })
            {
                evaluator.intermediate_candidate(
                    &snapshot.text, human, raw_half_line, prompt_evidence,
                    snapshot.line_prefix_before_from.as_deref(), tx_boundary_echo_eligible,
                )
            } else {
                None
            };
            let intermediate_stdout = intermediate_candidate
                .as_ref()
                .map(|candidate| candidate.stdout.clone());
            let background_prompt_seen = mode == "background" && !stale_identity && !human_tx_seen
                && !matches!(timeout_evaluation, CompletionEvaluation::Uncertain { .. })
                && background_prompt_seen_in(
                    evaluator, &snapshot, human, raw_half_line, tx_boundary_echo_eligible,
                );
            // C-1a：期限快照自己認不出候選、但先前的候選還在時，在此結算而不送救援鍵。
            let surviving = completion_surviving_candidate.filter(|_| {
                !stale_identity
                    && !human_tx_seen
                    && matches!(timeout_evaluation, CompletionEvaluation::Pending)
                    && intermediate_candidate.is_none()
                    && !evaluator.blocked_intermediate_arrow(&snapshot.text)
            });
            // C-1b：補檢查沒做完，無法確定候選不存在；連線世代未變就以 U 結算，stdout 完整保留，不救援。
            // human 訊號與 `=>` 否決本來就以 U 結算。
            let scan_unfinished = !stale_identity
                && line_quiet.as_ref().is_some_and(LineQuietWait::scan_unfinished);
            if human_tx_seen
                || matches!(
                    timeout_evaluation,
                    CompletionEvaluation::Uncertain { .. }
                )
                || (mode == "line" && !stale_identity && (
                    (line_quiet.is_some() && matches!(timeout_evaluation,
                        CompletionEvaluation::Complete { .. } | CompletionEvaluation::Partial { .. }))
                    || evaluator.blocked_intermediate_arrow(&snapshot.text)
                    || intermediate_stdout.is_some()
                ))
                || stale_proven_candidate_stdout.is_some()
                || surviving.is_some()
                || background_prompt_seen
                || scan_unfinished
            {
                let has_stale_proven_candidate = stale_proven_candidate_stdout.is_some();
                let (surviving_stdout, surviving_decision) = surviving
                    .map(|surviving| (surviving.stdout, surviving.decision))
                    .unzip();
                let stdout = stale_proven_candidate_stdout
                    .or(intermediate_stdout)
                    .or(surviving_stdout)
                    .unwrap_or(stdout);
                if !stale_identity
                    && !human_tx_seen
                    && !has_stale_proven_candidate
                {
                    let mut decision = intermediate_candidate
                        .as_ref()
                        .map(|candidate| candidate.decision(false))
                        .or(timeout_decision)
                        .or(surviving_decision);
                    if let (Some(observation), Some(decision)) =
                        (completion_timeout_observation, decision.as_mut())
                    {
                        decision.mark_quiet_not_reached();
                        // 命令已中止（BC-22 h4c9）：期限判定同樣視為過期，不寫決策記號。此處已離開 RX／gate 鎖，
                        // 可阻塞等 fence 鎖；中止與寫入之間的交錯等同「判定已採用之後才中止」，照既有語意保留記號。
                        if !command_op_aborted(ctx, grant, cmd_id) {
                            append_command_prompt_decision_meta(
                                ctx,
                                cmd_id,
                                capture_start_wal_seq,
                                &snapshot,
                                decision,
                                CommandPromptDecisionCommit {
                                    observation: Some(observation),
                                    kind: DecisionKind::Deadline,
                                },
                            );
                        }
                    }
                }
                let (_, last_rx_wal_seq) =
                    ctx.rx.text_snapshot_from(pre_offset, capture_start_wal_seq);
                #[cfg(feature = "test-fakes")]
                ctx.rx.human_timeout_decision_hook_for_test();
                return OpOutcome::CompletionUncertain {
                    stdout,
                    last_rx_wal_seq,
                };
            }

            // 無 human TX 時直接採用基線 recovery 的完整結果與 stdout。
            #[cfg(feature = "test-fakes")]
            ctx.rx.timeout_rescue_decision_hook_for_test();
            return recover_after_failure(
                ctx,
                grant,
                timeout_s,
                command,
                &ctx.patterns.prompt,
                pre_offset,
                capture_start_wal_seq,
                passthrough,
                Some((cmd_id, confirmed_of(&report))),
                false,
                Some(rescue_guard),
            );
        }
        if q.req.is_trusted_human() {
            // `_recover_after_failure` human 分支（DF-02／OD-74，Python `session_manager.py:6988-7012`）：可信 human
            // ＝RPC 依原始 source 判定的 `trusted_human` OR line editor 的 `HumanConsole`（rulings s2 D5），永不看
            // source 字首；不送救援鍵（CTRL_C／CTRL_D），actor 依前景快照改開 human lease。明寫 `human:<x>` 的
            // RPC（`trusted_human=false`）照常進下方 agent 救援。
            let (raw, last_rx_wal_seq) =
                ctx.rx.text_snapshot_from(pre_offset, capture_start_wal_seq);
            return OpOutcome::PromptTimeout {
                stdout: clean_text(&raw),
                last_rx_wal_seq,
            };
        }
        return recover_after_failure(
            ctx,
            grant,
            timeout_s,
            command,
            &ctx.patterns.prompt,
            pre_offset,
            capture_start_wal_seq,
            passthrough,
            Some((cmd_id, confirmed_of(&report))),
            false,
            None,
        );
    }
    let stdout = if let Some(stdout) = completion_stdout {
        stdout
    } else {
        let raw = ctx.rx.text_from(pre_offset);
        let prompt_valid = ctx.patterns.prompt.valid_completion();
        match completion_shared {
            Some(pattern) if passthrough && !prompt_valid => {
                let end = pattern
                    .regex()
                    .and_then(|re| re.search(&raw))
                    .map(|m| m.end);
                match end {
                    Some(end) => clean_text(&char_prefix(&raw, end)),
                    None => clean_text(&raw),
                }
            }
            _ => {
                let prompt_re = regex_or_never(&ctx.patterns.prompt);
                let completion_re = completion_shared.map(regex_or_never);
                extract_command_stdout(&raw, command, prompt_re, completion_re)
            }
        }
    };
    let mut result = pydict! {
        "ok" => true,
        "execution_mode" => mode.clone(),
        "stdout" => stdout,
        "partial" => completion_partial,
    };
    if mode == "background" {
        result.insert("background_capture_id", PyValue::from(cmd_id));
    }
    OpOutcome::CommandResult(result)
}

/// issue 458：background 命令在期限或靜默 cutoff 時，停在完整行的快照內是否有命令之後的中間候選（prompt 後面黏著
/// log）。有就表示 shell 已空閒，不送救援鍵也不降級；執行期間不看，以免提早結束擷取。與 line 命令的完整行規則相同；
/// 停在半行（可能是等待輸入的詢問）一律不算。
fn background_prompt_seen_in(
    evaluator: &CompletionEvaluator<'_>,
    snapshot: &RxSnapshot,
    human: CompletionHumanContext,
    raw_half_line: bool,
    tx_boundary_echo_eligible: bool,
) -> bool {
    snapshot.text.ends_with('\n')
        && evaluator
            .intermediate_candidate(
                &snapshot.text,
                human,
                raw_half_line,
                snapshot.prompt_evidence.as_ref().map(|evidence| evidence.literal.as_str()),
                snapshot.line_prefix_before_from.as_deref(),
                tx_boundary_echo_eligible,
            )
            .is_some()
}

/// `_handle_reboot_command`（agent 分支）：送出後 quiet 由 actor 於 TX 結算時 arm（#55）；
/// prompt 等待期限內 prompt 回來 → ok／partial:false（actor 只清 TX 靜默維度，#162）；否則 `RebootExpected`。
/// 期限（Python `:6394`、`:6448`）：`prompt_wait_s` 為 `None`（猜中的單獨 reboot）時取 `min(timeout, 2 s)`，
/// 否則取呼叫端給的值（旗標且非猜中：`max(timeout_s, expected_duration_s or 0)`）。
fn run_reboot(
    ctx: &OpCtx,
    grant: &OpGrant,
    q: &QueuedCommand,
    mode: &str,
    prompt_wait_s: Option<f64>,
) -> OpOutcome {
    let t = &ctx.profile.template;
    let command = q.req.command.as_str();
    if t.console_unlock_env
        .as_deref()
        .is_some_and(|s| !s.is_empty())
    {
        // G10（Python `session_manager.py:6421-6423`）：已重開的舊 root prompt 不可在 recovery 中被當成解鎖證據。
        ctx.rx.clear();
    }
    let pre_offset = ctx.rx.snapshot_len();
    let payload = command_payload(command);
    let report = send_with_secret(
        ctx,
        grant,
        &payload,
        command_tx_class(q),
        &q.req.source,
        Some(&q.cmd_id),
        true,
        q.req.secret_tx.clone(),
    );
    if !fully_sent(&report, payload.len()) {
        return OpOutcome::CommandResult(map_send_failure(ctx, &report, payload.len(), &q.cmd_id));
    }
    let prompt_re = regex_or_never(&ctx.patterns.prompt);
    let prompt_wait = prompt_wait_s.unwrap_or(q.req.timeout_s.min(2.0));
    // Python `deadline = monotonic() + prompt_wait`（`uart_io.py:2635-2648`）不會溢位：超出 `Duration` 範圍的期限
    // （`expected_duration_s` 為 1e300／inf）飽和為無限等待，不得 panic；NaN／負值 → 0（Python 立即逾時）。
    let prompt_wait = Duration::try_from_secs_f64(prompt_wait.max(0.0)).unwrap_or(Duration::MAX);
    if ctx
        .rx
        // issue 468：已證實重開時不必等滿，照「prompt 沒有回來」處理。
        .wait_for_command_regex_from(prompt_re, pre_offset, prompt_wait, &*ctx.clock, grant.op_id.0)
        .is_some()
    {
        let raw = ctx.rx.text_from(pre_offset);
        let stdout = extract_command_stdout(&raw, command, &prompt_re, None);
        return OpOutcome::CommandResult(pydict! {
            "ok" => true,
            "execution_mode" => mode,
            "stdout" => stdout,
            "partial" => false,
        });
    }
    OpOutcome::RebootExpected
}

/// `_recover_after_failure`（agent／system:recover 分支；人類來源不適用，DF-02）。
/// passthrough 不送救援鍵（SC-35）；quiet 由 fence 在每次寫入前重驗（`Quiet` 拒絕即停止）。
/// 救援鍵依 profile 的 `timeout_recovery_keys` 依序送出（Rust 0.5.1 預設 CTRL_C）；空清單＝不送，直接落到
/// `PromptTimeout` 收尾，與全部按鍵都救不回時相同（命令轉 ATTACHED；READY recover 接 auto-fallback Force）。
/// `aborted`：命令路徑的 `(cmd_id, 命令本身已確認的 TX bytes)`，救援鍵遇其他拒絕時依 Python `_map_aborted_result`
/// 結算（審查 F26）；READY recover 為 `None`（維持例外）。
#[allow(clippy::too_many_arguments)]
fn recover_after_failure(
    ctx: &OpCtx,
    grant: &OpGrant,
    timeout_s: f64,
    command: &str,
    prompt_regex: &SharedRegex,
    pre_offset: u64,
    capture_start_wal_seq: u64,
    passthrough: bool,
    aborted: Option<(&str, usize)>,
    shutdown_cancellable: bool,
    mut timeout_rescue_guard: Option<crate::uart_bridge::HumanSubmitRescueGuard>,
) -> OpOutcome {
    if passthrough {
        drop(timeout_rescue_guard.take());
        let (raw, last_rx_wal_seq) =
            ctx.rx.text_snapshot_from(pre_offset, capture_start_wal_seq);
        return OpOutcome::PromptTimeout {
            stdout: clean_text(&raw),
            last_rx_wal_seq,
        };
    }
    let Some(rescue_op) = begin_general_recovery(ctx, grant) else {
        drop(timeout_rescue_guard.take());
        // issue 468：命令端先發現逾時，但 actor 已經決定中止。
        if let Some((cmd_id, confirmed)) = aborted.filter(|_| ctx.rx.command_wait_aborted(grant.op_id.0)) {
            return aborted_by_reboot(ctx, cmd_id, confirmed, pre_offset, capture_start_wal_seq);
        }
        return OpOutcome::CommandResult(
            pydict! { "ok" => false, "error_code" => "FLUSHED_BY_RECOVERY" },
        );
    };
    // issue 418：救援鍵以 actor 配發的專用 op id 送出（Python 固定以 `system:recover` 送出，與命令的撤銷無關）。
    // `command.cancel` 只撤銷命令 op，救援鍵照送；epoch、凍結、交接、quiet、WAL 等查核仍由 fence 以同一世代套用。
    let rescue_grant = OpGrant {
        op_id: rescue_op,
        ..grant.clone()
    };
    let prompt_re = regex_or_never(prompt_regex);
    for (index, recovery_key) in ctx.profile.template.timeout_recovery_keys.iter().enumerate() {
        let name = recovery_key.name();
        let offset = ctx.rx.snapshot_len();
        let report = if index == 0 {
            send_with_enqueue_hook(
                ctx,
                &rescue_grant,
                recovery_key.payload(),
                SendMeta {
                    class: TxClass::SystemRecoverKey,
                    source: "system:recover",
                    cmd_id: None,
                    log: true,
                    secret_tx: None,
                },
                || drop(timeout_rescue_guard.take()),
            )
        } else {
            send(
                ctx,
                &rescue_grant,
                recovery_key.payload(),
                TxClass::SystemRecoverKey,
                "system:recover",
                None,
                true,
            )
        };
        if !fully_sent(&report, 1) {
            match report.reject {
                Some(FenceReject::Quiet | FenceReject::ReconfirmPending) => break,
                Some(FenceReject::Frozen | FenceReject::Cancelled | FenceReject::StaleEpoch) => {
                    drop(timeout_rescue_guard.take());
                    return OpOutcome::CommandResult(
                        pydict! { "ok" => false, "error_code" => "FLUSHED_BY_RECOVERY" },
                    );
                }
                _ => {
                    if let Some((cmd_id, confirmed)) = aborted.filter(|(_, n)| *n > 0) {
                        // Python：TxIncompleteError → `execute_command` → `_map_aborted_result(cmd_id, exc)`；
                        // `tx_account(cmd_id)` 含命令本身的 bytes，救援鍵結果非完整 → `partial`（Unknown → `unknown`）。
                        let tx_outcome =
                            if matches!(report.result.outcome, TxOutcome::Unknown { .. }) {
                                "unknown"
                            } else {
                                "partial"
                            };
                        let mut meta = PyDict::new();
                        meta.insert("event", PyValue::from("command_aborted_in_flight"));
                        meta.insert("confirmed_tx_bytes", py_int(confirmed as i128));
                        meta.insert("tx_outcome", PyValue::from(tx_outcome));
                        if ctx.registry.claim_abort_meta(cmd_id) {
                            let _ = ctx.wal.append(WalAppendReq {
                                com: &ctx.com,
                                dir: "META",
                                source: "system",
                                payload: b"",
                                cmd_id: Some(cmd_id),
                                loss_flag: false,
                                meta: Some(meta),
                            });
                        }
                        drop(timeout_rescue_guard.take());
                        return OpOutcome::CommandResult(
                            pydict! { "ok" => false, "error_code" => "COMMAND_ABORTED_IN_FLIGHT" },
                        );
                    }
                    drop(timeout_rescue_guard.take());
                    return OpOutcome::Error(PyErr::value_error(tx_incomplete_message(&report, 1)));
                }
            }
        }
        let matched = if shutdown_cancellable {
            match ctx.rx.wait_for_regex_from_shutdown_cancellable(
                &prompt_re,
                offset,
                secs(timeout_s.min(2.0)),
                &*ctx.clock,
            ) {
                WaitOutcome::Matched => true,
                WaitOutcome::TimedOut => false,
                WaitOutcome::Cancelled => {
                    drop(timeout_rescue_guard.take());
                    return OpOutcome::CommandResult(
                        pydict! { "ok" => false, "error_code" => "FLUSHED_BY_SHUTDOWN" },
                    );
                }
            }
        } else {
            wait_regex_from(ctx, &prompt_re, offset, timeout_s.min(2.0))
        };
        if matched {
            drop(timeout_rescue_guard.take());
            let (raw, last_rx_wal_seq) =
                ctx.rx.text_snapshot_from(pre_offset, capture_start_wal_seq);
            let stdout = extract_command_stdout(&raw, command, &prompt_re, None);
            return OpOutcome::Recovered {
                key: name,
                stdout,
                last_rx_wal_seq,
            };
        }
    }
    // 空鍵清單或第一鍵未能入列時也必須在收尾前解除 timeout rescue gate。
    drop(timeout_rescue_guard.take());
    let (raw, last_rx_wal_seq) =
        ctx.rx.text_snapshot_from(pre_offset, capture_start_wal_seq);
    OpOutcome::PromptTimeout {
        stdout: clean_text(&raw),
        last_rx_wal_seq,
    }
}

/// 讓 actor 先公布 recovery input epoch、清掉 deferred 與已排隊的舊 human input，並取得救援鍵專用的 op id。
///
/// actor 以 `op_id`／bridge epoch 驗證仍在途；drain、shutdown 或 actor 結束時不等待無限期 ACK。命令已被
/// `command.cancel` 撤銷不是放棄的理由（issue 418：救援鍵不受命令取消影響）。
fn begin_general_recovery(ctx: &OpCtx, grant: &OpGrant) -> Option<OpId> {
    let (reply, ack) = bounded(1);
    if ctx
        .control
        .send(ControlEvent::RecoveryStart {
            op_id: grant.op_id,
            epoch: grant.epoch,
            reply,
        })
        .is_err()
    {
        return None;
    }
    let permit = TxPermit {
        op_id: grant.op_id,
        epoch: grant.epoch,
        owner_gen: grant.owner_gen,
        fsm_gen: grant.fsm_gen,
        class: TxClass::SystemRecoverKey,
        source: "system:recover".to_string(),
        cmd_id: None,
        log: true,
        secret_tx: None,
        input_epoch: None,
        replay_hold: None,
        probe_id: None,
    };
    loop {
        // 測試決定性（二）：以停放狀態等 actor 的 ACK（同樣 20 ms 一片），就緒後回到忙才取出。
        #[cfg(feature = "test-fakes")]
        let poll = {
            let _ = sw_pal::fakes::settle::wait_ready_parked(
                "op 等 RecoveryStart 回覆",
                &ack,
                Duration::from_millis(20),
            );
            Duration::ZERO
        };
        #[cfg(not(feature = "test-fakes"))]
        let poll = Duration::from_millis(20);
        match ack.recv_timeout(poll) {
            Ok(rescue_op) => return rescue_op,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return None,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                // 命令 op 已撤銷（`Cancelled`）仍等 actor 的 ACK；只有凍結或連線世代失效才放棄。
                if matches!(
                    ctx.tx.fence_verdict(&permit),
                    Err(FenceReject::Frozen | FenceReject::StaleEpoch)
                ) {
                    return None;
                }
            }
        }
    }
}

/// `_self_test_impl` 的 execution-marker probe 段（pre-check 與 reservation 由 actor 完成）。
fn run_self_test_probe(
    ctx: &OpCtx,
    grant: &OpGrant,
    timeout_s: f64,
    probe: &str,
    marker_nonce: &str,
) -> OpOutcome {
    let offset = ctx.rx.snapshot_len();
    let payload = self_test_probe_payload(probe, marker_nonce);
    let expected_marker = format!("__SW_ST_{marker_nonce}_OK__");
    if String::from_utf8_lossy(&payload).contains(&expected_marker) {
        return OpOutcome::SelfTest(self_test_evidence_outcome(false, false, false, false, 0));
    }
    let marker_re = compile_or_never(&format!(r"(?m)^__SW_ST_{marker_nonce}_OK__\r?\n"));
    let report = send(
        ctx,
        grant,
        &payload,
        TxClass::SelfTestProbe,
        "system:self_test",
        None,
        true,
    );
    let tx_complete = fully_sent(&report, payload.len());
    if !tx_complete {
        match report.reject {
            // RPC-H-07 KEEP：flash 拒絕照等 probe 證據（沒有本次 TX 不可能確認成功）。
            Some(FenceReject::Flash) => {}
            Some(reject) => return OpOutcome::SelfTestRefused(reject),
            None => {
                return OpOutcome::Error(PyErr::value_error(tx_incomplete_message(
                    &report,
                    payload.len(),
                )));
            }
        }
    }
    let (execution_marker, probe_rc_zero, prompt_after_marker) =
        match ctx.rx.wait_for_regex_end_from_shutdown_cancellable_final_check(
            &marker_re,
            offset,
            secs(timeout_s),
            &*ctx.clock,
        ) {
            WaitMatchOutcome::Matched { end } => {
                let prompt_re = regex_or_never(&ctx.patterns.prompt);
                // marker regex 已消耗結尾 LF；回退到該行終止符起點，保留自訂 prompt regex 所需的 CRLF／LF 行界。
                // prompt match 必須延伸到 marker 結尾之後，避免只匹配 marker 的行終止符就算確認成功。
                let marker_tail = ctx.rx.text_from(end.saturating_sub(2));
                let prompt_from = if marker_tail.starts_with("\r\n") {
                    end.saturating_sub(2)
                } else {
                    end.saturating_sub(1)
                };
                let prompt = match ctx
                    .rx
                    .wait_for_regex_end_after_from_shutdown_cancellable_final_check(
                        &prompt_re,
                        prompt_from,
                        end,
                        secs(timeout_s),
                        &*ctx.clock,
                    ) {
                    WaitMatchOutcome::Matched { end: prompt_end } => prompt_end > end,
                    WaitMatchOutcome::TimedOut => false,
                    WaitMatchOutcome::Cancelled => {
                        return OpOutcome::SelfTestRefused(FenceReject::Cancelled);
                    }
                };
                (true, true, prompt)
            }
            WaitMatchOutcome::TimedOut => (false, false, false),
            WaitMatchOutcome::Cancelled => {
                return OpOutcome::SelfTestRefused(FenceReject::Cancelled);
            }
        };
    OpOutcome::SelfTest(self_test_evidence_outcome(
        tx_complete,
        execution_marker,
        probe_rc_zero,
        prompt_after_marker,
        ctx.rx.rx_stats(ctx.clock.mono_ns()).0,
    ))
}

fn self_test_evidence_outcome(
    tx_complete: bool,
    execution_marker: bool,
    probe_rc_zero: bool,
    prompt_after_marker: bool,
    rx_bytes_last_10s: u64,
) -> PyDict {
    let probe_ok = tx_complete && execution_marker && probe_rc_zero && prompt_after_marker;
    let mut result = pydict! {
        "probe_ok" => probe_ok,
        "probe_evidence" => pydict! {
            "tx_complete" => tx_complete,
            "execution_marker" => execution_marker,
            "probe_rc_zero" => probe_rc_zero,
            "prompt_after_marker" => prompt_after_marker,
        },
    };
    result.insert("rx_bytes_last_10s", py_int(rx_bytes_last_10s as i128));
    result
}

/// lease 擁有者 TX（`interactive_send`／`interactive_open` 的 command）。
///
/// `cmd_id` 為 `Some` 時（interactive 模式命令）：TX WAL 帶該 cmd_id；已確認 bytes >0 或結果 Unknown 時以
/// [`map_send_failure`] 結算（Python `_map_aborted_result`：`COMMAND_ABORTED_IN_FLIGHT`＋META）。
fn lease_send(
    ctx: &OpCtx,
    grant: &OpGrant,
    payload: Vec<u8>,
    class: TxClass,
    owner: &str,
    cmd_id: Option<&str>,
    secret_tx: Option<SecretTx>,
) -> OpOutcome {
    let report = send_with_secret(ctx, grant, &payload, class, owner, cmd_id, true, secret_tx);
    if fully_sent(&report, payload.len()) {
        return OpOutcome::Sent {
            bytes: payload.len(),
        };
    }
    if let Some(cmd_id) = cmd_id {
        let unknown = matches!(report.result.outcome, TxOutcome::Unknown { .. });
        if confirmed_of(&report) > 0 || unknown || report.reject.is_none() {
            return OpOutcome::CommandResult(map_send_failure(ctx, &report, payload.len(), cmd_id));
        }
    }
    match report.reject {
        Some(reject) => OpOutcome::SendRefused(reject),
        None => OpOutcome::Error(PyErr::value_error(tx_incomplete_message(
            &report,
            payload.len(),
        ))),
    }
}

fn last_match_start(re: &PyRegex, text: &str) -> Option<usize> {
    let total = text.chars().count();
    let mut pos = 0usize;
    let mut last = None;
    while pos <= total {
        let Some(m) = re.search_from(text, pos) else {
            break;
        };
        last = Some(m.start);
        pos = if m.end > m.start { m.end } else { m.end + 1 };
    }
    last
}

fn char_prefix(text: &str, chars: usize) -> String {
    crate::command_completion::char_slice(text, 0..chars)
}

/// 寫出前檢查 `CompletionDecision` 與快照座標之跨欄位與規則不變式（V051-5e51be4-4）。
fn validate_command_prompt_decision_invariants(
    rx_from: u64,
    rx_through: u64,
    wal_after_seq: u64,
    wal_through_seq: u64,
    decision: &CompletionDecision,
    observation: Option<LineDecisionObservation>,
    decision_kind: DecisionKind,
) -> Result<(), String> {
    if rx_from > rx_through {
        return Err(format!(
            "command_prompt_decision 跨欄位不變式違規：rx_from ({rx_from}) > rx_through ({rx_through})"
        ));
    }
    if wal_after_seq > wal_through_seq {
        return Err(format!(
            "command_prompt_decision 跨欄位不變式違規：wal_after_seq ({wal_after_seq}) > wal_through_seq ({wal_through_seq})"
        ));
    }
    if decision.candidate_start > decision.candidate_end {
        return Err(format!(
            "command_prompt_decision 跨欄位不變式違規：candidate_start ({}) > candidate_end ({})",
            decision.candidate_start, decision.candidate_end
        ));
    }
    if let Some(cut) = decision.cut_start {
        if cut != decision.candidate_start {
            return Err(format!(
                "command_prompt_decision 跨欄位不變式違規：cut_start ({cut}) != candidate_start ({})",
                decision.candidate_start
            ));
        }
    }
    let has_tx_assumed = decision
        .reasons
        .contains(&DecisionReason::TxBoundaryEchoAssumed);
    let has_unknown_origin = decision.reasons.contains(&DecisionReason::UnknownOrigin);
    if has_tx_assumed {
        if decision.method == DecisionMethod::MutualEcho {
            return Err(
                "command_prompt_decision 規則違規：tx_boundary_echo_assumed 不得與 mutual_echo 並存"
                    .to_string(),
            );
        }
        if has_unknown_origin {
            return Err(
                "command_prompt_decision 規則違規：tx_boundary_echo_assumed 不得與 unknown_origin 並存"
                    .to_string(),
            );
        }
        if !decision.heuristic || decision.boundary_proven {
            return Err(
                "command_prompt_decision 規則違規：tx_boundary_echo_assumed 必須搭配 heuristic=true 且 boundary_proven=false"
                    .to_string(),
            );
        }
    }
    if decision.method == DecisionMethod::RegexTail
        && (!decision.heuristic || decision.boundary_proven || decision.reasons.is_empty())
    {
        return Err(
            "command_prompt_decision 規則違規：regex_tail 必須 heuristic=true、boundary_proven=false 且 reasons 非空"
                .to_string(),
        );
    }
    if decision.method == DecisionMethod::MutualEcho && decision.heuristic {
        return Err(
            "command_prompt_decision 規則違規：mutual_echo 的 heuristic 必須為 false".to_string(),
        );
    }
    let has_middle_prompt = decision
        .reasons
        .contains(&DecisionReason::MiddlePrompt);
    if decision.method == DecisionMethod::ExactLiteral
        && !has_tx_assumed
        && !has_middle_prompt
        && decision.heuristic
    {
        return Err(
            "command_prompt_decision 規則違規：未含 tx_boundary_echo_assumed 之 exact_literal 的 heuristic 必須為 false"
                .to_string(),
        );
    }
    let has_boundary_uncertainty = decision.reasons.iter().any(|reason| !matches!(
        reason,
        DecisionReason::QuietSettled
            | DecisionReason::MiddlePrompt
            | DecisionReason::PostPromptLines
            | DecisionReason::QuietNotReached
            | DecisionReason::QuietStarved
    ));
    if decision.boundary_proven
        && ((!has_middle_prompt && decision.heuristic) || has_boundary_uncertainty)
    {
        return Err(
            "command_prompt_decision 規則違規：boundary_proven=true 只允許靜置原因，且僅 middle 候選可為 heuristic"
                .to_string(),
        );
    }
    if !decision.boundary_proven && decision.reasons.is_empty() {
        return Err(
            "command_prompt_decision 規則違規：boundary_proven=false 時 reasons 不得為空"
                .to_string(),
        );
    }
    let has_post_prompt_lines = decision
        .reasons
        .contains(&DecisionReason::PostPromptLines);
    let has_quiet_settled = decision.reasons.contains(&DecisionReason::QuietSettled);
    let has_quiet_not_reached = decision
        .reasons
        .contains(&DecisionReason::QuietNotReached);
    let has_quiet_starved = decision.reasons.contains(&DecisionReason::QuietStarved);
    if has_middle_prompt != has_post_prompt_lines {
        return Err(
            "command_prompt_decision 規則違規：middle_prompt 與 post_prompt_lines 必須同時出現"
                .to_string(),
        );
    }
    if (decision.candidate_position
        == crate::command_completion::CandidatePosition::Middle)
        != has_middle_prompt
    {
        return Err(
            "command_prompt_decision 規則違規：candidate_position 與 middle_prompt 不一致"
                .to_string(),
        );
    }
    if has_middle_prompt && !decision.heuristic {
        return Err(
            "command_prompt_decision 規則違規：middle_prompt 必須為 heuristic=true".to_string(),
        );
    }
    if has_quiet_settled && has_quiet_not_reached {
        return Err(
            "command_prompt_decision 規則違規：quiet_settled 與 quiet_not_reached 不得並存"
                .to_string(),
        );
    }
    if has_quiet_starved && (has_quiet_settled || has_quiet_not_reached) {
        return Err(
            "command_prompt_decision 規則違規：quiet_starved 不得與 quiet_settled／quiet_not_reached 並存"
                .to_string(),
        );
    }
    if let Some(observation) = observation {
        if decision_kind == DecisionKind::Completed
            && !has_quiet_starved
            && !observation.quiet_settled()
        {
            return Err(
                "command_prompt_decision 跨欄位不變式違規：completed 不得早於靜置期限".to_string(),
            );
        }
        if has_quiet_starved
            && (decision_kind != DecisionKind::Completed || observation.quiet_settled())
        {
            return Err(
                "command_prompt_decision 跨欄位不變式違規：quiet_starved 只用於 completed 且早於靜置期限"
                    .to_string(),
            );
        }
        if decision_kind == DecisionKind::Deadline && !has_quiet_not_reached {
            return Err(
                "command_prompt_decision 規則違規：deadline 必須含 quiet_not_reached".to_string(),
            );
        }
        if decision_kind == DecisionKind::Completed && has_quiet_not_reached {
            return Err(
                "command_prompt_decision 規則違規：completed 不得含 quiet_not_reached".to_string(),
            );
        }
        if has_middle_prompt
            && ((decision_kind == DecisionKind::Completed && !has_quiet_settled && !has_quiet_starved)
                || (decision_kind == DecisionKind::Deadline && !has_quiet_not_reached))
        {
            return Err(
                "command_prompt_decision 規則違規：middle 候選必須符合結算點的靜置原因"
                    .to_string(),
            );
        }
    } else if decision_kind == DecisionKind::Deadline
        || has_middle_prompt
        || has_post_prompt_lines
        || has_quiet_settled
        || has_quiet_not_reached
        || has_quiet_starved
    {
        return Err(
            "command_prompt_decision 規則違規：靜置觀測欄位缺少 line 決策觀測".to_string(),
        );
    }
    Ok(())
}

/// BC-22 h4c9：命令（op）是否已中止——撤銷（`command.cancel`）、連線世代失效（detach／release／stop 的排空、重連），
/// 或命令紀錄已被終結（`command.cancel` 先改紀錄、fence 稍後才撤銷的 RPC 內部窗口）。
/// 沿用 TX fence 的授權失效訊號（`Fence::op_revoked`，與 `Fence::admit` 的 epoch／cancelled 同源）。
/// 單純的停機凍結（`frozen`，停止序 `begin_shutdown`）不算中止：前景命令仍可正常收尾，排空時才由 epoch 失效。
/// 可能等待 fence 鎖，只能在未持有 RX／gate 鎖時呼叫。
fn command_op_aborted(ctx: &OpCtx, grant: &OpGrant, cmd_id: &str) -> bool {
    ctx.tx.op_revoked(grant.op_id, grant.epoch) || ctx.registry.is_terminal(cmd_id)
}

/// 同 [`command_op_aborted`] 的非阻塞版，作為採用前重驗的第八欄（在 RX 採用臨界區內呼叫）：
/// fence 鎖被 TX 提交持有時回 [`OpAuthority::Unknown`]，由等待者放鎖稍候重試（鎖序 fence→gate→RX）。
fn command_op_authority(ctx: &OpCtx, grant: &OpGrant, cmd_id: &str) -> OpAuthority {
    match ctx.tx.try_op_revoked(grant.op_id, grant.epoch) {
        None => OpAuthority::Unknown,
        Some(true) => OpAuthority::Revoked,
        Some(false) if ctx.registry.is_terminal(cmd_id) => OpAuthority::Revoked,
        Some(false) => OpAuthority::Valid,
    }
}

#[derive(Clone, Copy)]
struct CommandPromptDecisionCommit {
    observation: Option<LineDecisionObservation>,
    kind: DecisionKind,
}

/// BC-22 h2（設計 §3.11）：在有效完成快照線性化採用後、釋放 gate／RX 鎖且結果發布前寫一次
/// `command_prompt_decision` WAL META；寫出前先檢查跨欄位不變式，違規時拒絕寫入並透過既有
/// WAL 健康／loss 機制回報，絕不存 prompt 原文、stdout、命令原文或秘密。
fn append_command_prompt_decision_meta(
    ctx: &OpCtx,
    cmd_id: &str,
    capture_start_wal_seq: u64,
    snapshot: &RxSnapshot,
    decision: &CompletionDecision,
    commit: CommandPromptDecisionCommit,
) -> WalAppend {
    append_command_prompt_decision_meta_to_wal(
        &ctx.wal,
        &ctx.com,
        cmd_id,
        capture_start_wal_seq,
        snapshot,
        decision,
        commit,
    )
}

fn append_command_prompt_decision_meta_to_wal(
    wal: &WalWriter,
    com: &str,
    cmd_id: &str,
    capture_start_wal_seq: u64,
    snapshot: &RxSnapshot,
    decision: &CompletionDecision,
    commit: CommandPromptDecisionCommit,
) -> WalAppend {
    let rx_from = snapshot.base;
    let rx_through = rx_from.saturating_add(snapshot.text.chars().count() as u64);
    let wal_after_seq = capture_start_wal_seq;
    let wal_through_seq = snapshot.last_wal_seq.max(wal_after_seq);
    if let Err(reason) = validate_command_prompt_decision_invariants(
        rx_from,
        rx_through,
        wal_after_seq,
        wal_through_seq,
        decision,
        commit.observation,
        commit.kind,
    ) {
        return wal.record_validation_failure(&reason);
    }
    let reasons = decision
        .reasons
        .iter()
        .map(|reason| PyValue::from(reason.as_str()))
        .collect();
    let mut meta = PyDict::new();
    meta.insert("event", PyValue::from("command_prompt_decision"));
    meta.insert("version", py_int(1));
    meta.insert("method", PyValue::from(decision.method.as_str()));
    meta.insert("heuristic", PyValue::Bool(decision.heuristic));
    meta.insert("boundary_proven", PyValue::Bool(decision.boundary_proven));
    meta.insert("reasons", PyValue::List(reasons));
    meta.insert("epoch", py_int(i128::from(snapshot.watermark.0)));
    meta.insert("prompt_revision", py_int(i128::from(snapshot.prompt_revision)));
    meta.insert("snapshot_revision", py_int(i128::from(snapshot.revision)));
    meta.insert("rx_from", py_int(i128::from(rx_from)));
    meta.insert("rx_through", py_int(i128::from(rx_through)));
    meta.insert("wal_after_seq", py_int(i128::from(wal_after_seq)));
    meta.insert("wal_through_seq", py_int(i128::from(wal_through_seq)));
    meta.insert("candidate_start", py_int(decision.candidate_start as i128));
    meta.insert("candidate_end", py_int(decision.candidate_end as i128));
    meta.insert(
        "cut_start",
        decision
            .cut_start
            .map(|start| py_int(start as i128))
            .unwrap_or(PyValue::Null),
    );
    meta.insert("partial", PyValue::Bool(decision.partial));
    if let Some(observation) = commit.observation {
        meta.insert("observation_mode", PyValue::from("line_quiet"));
        meta.insert(
            "quiet_required_ns",
            py_int(i128::from(observation.quiet_required_ns)),
        );
        meta.insert(
            "quiet_anchor_mono_ns",
            py_int(i128::from(observation.quiet_anchor_mono_ns)),
        );
        meta.insert(
            "decision_mono_ns",
            py_int(i128::from(observation.decision_mono_ns)),
        );
        meta.insert(
            "rx_activity_generation",
            py_int(i128::from(observation.rx_activity_generation)),
        );
        meta.insert(
            "candidate_position",
            PyValue::from(decision.candidate_position.as_str()),
        );
        meta.insert(
            "decision_kind",
            PyValue::from(commit.kind.as_str()),
        );
    }
    wal.append(WalAppendReq {
        com,
        dir: "META",
        source: "system",
        payload: b"",
        cmd_id: Some(cmd_id),
        loss_flag: false,
        meta: Some(meta),
    })
}

fn py_int(value: i128) -> PyValue {
    PyValue::Int(PyInt::Small(value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wal::WalConfig;
    use std::path::PathBuf;
    use sw_pal::fakes::{FakeClock, FakeWalFs};
    use sw_pal::WalFs;

    /// 無效的完成判定必須指出實際違反的規則，不能寫成可信的 WAL 記錄。
    #[test]
    fn decision_invariants_report_specific_invalid_fields() {
        use crate::command_completion::CandidatePosition;
        let valid = CompletionDecision {
            method: DecisionMethod::ExactLiteral,
            heuristic: false,
            boundary_proven: true,
            reasons: vec![],
            candidate_start: 3,
            candidate_end: 8,
            cut_start: Some(3),
            partial: false,
            candidate_position: CandidatePosition::Tail,
        };
        let check = |d: &CompletionDecision| {
            validate_command_prompt_decision_invariants(0, 10, 1, 2, d, None, DecisionKind::Completed)
        };
        assert_eq!(check(&valid), Ok(()));
        let cases: Vec<(CompletionDecision, &str)> = vec![
            (CompletionDecision { candidate_start: 9, cut_start: None, ..valid.clone() }, "candidate_start (9) > candidate_end (8)"),
            (CompletionDecision { cut_start: Some(4), ..valid.clone() }, "cut_start"),
            (CompletionDecision { method: DecisionMethod::MutualEcho, heuristic: true, ..valid.clone() }, "mutual_echo"),
            (CompletionDecision { method: DecisionMethod::RegexTail, ..valid.clone() }, "regex_tail"),
            (CompletionDecision { heuristic: true, ..valid.clone() }, "exact_literal"),
            (CompletionDecision { boundary_proven: false, ..valid.clone() }, "reasons 不得為空"),
            (CompletionDecision { reasons: vec![DecisionReason::MiddlePrompt], ..valid.clone() }, "必須同時出現"),
            (CompletionDecision { candidate_position: CandidatePosition::Middle, ..valid.clone() }, "candidate_position"),
            (CompletionDecision { reasons: vec![DecisionReason::QuietSettled], ..valid.clone() }, "缺少 line 決策觀測"),
            (CompletionDecision { reasons: vec![DecisionReason::TxBoundaryEchoAssumed], ..valid.clone() }, "tx_boundary_echo_assumed"),
        ];
        // 每個反例只改變合法輸入的一項條件，避免其他條件掩蓋缺陷。
        let regex_valid = CompletionDecision {
            method: DecisionMethod::RegexTail,
            heuristic: true,
            boundary_proven: false,
            reasons: vec![DecisionReason::PromptChanged],
            ..valid.clone()
        };
        let tx_valid = CompletionDecision {
            method: DecisionMethod::ExactLiteral,
            heuristic: true,
            boundary_proven: false,
            reasons: vec![DecisionReason::TxBoundaryEchoAssumed],
            ..valid.clone()
        };
        assert_eq!(check(&regex_valid), Ok(()));
        assert_eq!(check(&tx_valid), Ok(()));
        let independent_cases = [
            (CompletionDecision { heuristic: false, ..regex_valid.clone() }, "regex_tail 必須 heuristic=true、boundary_proven=false 且 reasons 非空"),
            (CompletionDecision { boundary_proven: true, ..regex_valid.clone() }, "regex_tail 必須 heuristic=true、boundary_proven=false 且 reasons 非空"),
            (CompletionDecision { reasons: vec![], ..regex_valid.clone() }, "regex_tail 必須 heuristic=true、boundary_proven=false 且 reasons 非空"),
            (CompletionDecision { heuristic: false, ..tx_valid.clone() }, "tx_boundary_echo_assumed 必須搭配 heuristic=true 且 boundary_proven=false"),
            (CompletionDecision { boundary_proven: true, ..tx_valid }, "tx_boundary_echo_assumed 必須搭配 heuristic=true 且 boundary_proven=false"),
        ];
        for (decision, expected) in independent_cases {
            let err = check(&decision).expect_err("無效判定應拒絕");
            assert!(err.ends_with(expected), "預期 {expected}，實際 {err}");
        }
        for (decision, expected) in cases {
            let err = check(&decision).expect_err("無效判定應拒絕");
            assert!(err.contains(expected), "預期 {expected}，實際 {err}");
        }
        let err = validate_command_prompt_decision_invariants(11, 10, 1, 2, &valid, None, DecisionKind::Completed).unwrap_err();
        assert!(err.contains("rx_from"), "{err}");
        let err = validate_command_prompt_decision_invariants(0, 10, 3, 2, &valid, None, DecisionKind::Completed).unwrap_err();
        assert!(err.contains("wal_after_seq"), "{err}");
    }

    /// V051-5e51be4-4：產品寫出 `command_prompt_decision` META 前須檢查跨欄位關係；
    /// 違反（如 candidate_start=30, candidate_end=50, cut_start=31）時不得寫出錯誤記號，
    /// 並沿既有 WAL 健康與 loss 機制回報。
    #[test]
    fn bc22_decision_meta_rejects_mismatched_cut_start_and_surfaces_health() {
        let fs = FakeWalFs::new();
        let clock: Arc<dyn Clock> = FakeClock::new();
        let wal = WalWriter::open(
            WalConfig {
                dir: PathBuf::from("/wal"),
                rotate_bytes: 1 << 20,
            },
            fs.clone(),
            clock,
        );
        let rx_ok = wal.append(WalAppendReq {
            com: "COM0",
            dir: "RX",
            source: "device",
            payload: b"cd /new\r\nroot@t:/new# ",
            cmd_id: None,
            loss_flag: false,
            meta: None,
        });
        assert!(rx_ok.ok);
        let seq_before = wal.current_seq();

        let rx = RxShared::new(4096, 0);
        let snapshot = rx.snapshot_from(0);
        let bad_decision = CompletionDecision {
            method: DecisionMethod::RegexTail,
            heuristic: true,
            boundary_proven: false,
            reasons: vec![DecisionReason::PromptChanged],
            candidate_start: 30,
            candidate_end: 50,
            cut_start: Some(31),
            partial: false,
            candidate_position: crate::command_completion::CandidatePosition::Tail,
        };
        let rejected = append_command_prompt_decision_meta_to_wal(
            &wal,
            "COM0",
            "cmd-bad-cut",
            0,
            &snapshot,
            &bad_decision,
            CommandPromptDecisionCommit {
                observation: None,
                kind: DecisionKind::Completed,
            },
        );
        assert!(!rejected.ok && rejected.loss_flag, "{rejected:?}");
        assert_eq!(wal.current_seq(), seq_before, "違規 META 不得推進 seq");
        let wal_text = String::from_utf8(
            fs.read_all(std::path::Path::new("/wal/raw.wal.ndjson"))
                .expect("read wal")
                .expect("wal exists"),
        )
        .expect("utf8");
        assert!(
            !wal_text.contains("command_prompt_decision"),
            "違規 META 不得落盤：{wal_text}"
        );
        let health = wal.health();
        assert!(!health.healthy);
        assert_eq!(health.unhealthy_reason, Some("write_failed"));
        assert_eq!(health.write_failures, 1);
        assert!(
            health
                .last_write_error
                .as_deref()
                .unwrap_or("")
                .contains("cut_start"),
            "{:?}",
            health.last_write_error
        );

        // 正例：cut_start == Some(candidate_start) 與 cut_start == None 皆正常寫入
        let good_decision = CompletionDecision {
            cut_start: Some(30),
            ..bad_decision
        };
        let written = append_command_prompt_decision_meta_to_wal(
            &wal,
            "COM0",
            "cmd-good-cut",
            0,
            &snapshot,
            &good_decision,
            CommandPromptDecisionCommit {
                observation: None,
                kind: DecisionKind::Completed,
            },
        );
        assert!(written.ok && !written.loss_flag, "{written:?}");
        assert_eq!(wal.current_seq(), seq_before + 1);
    }

    /// BC-30：`quiet_starved` 只用於靜置未滿的 `completed`，且不與另兩個靜置原因並存；
    /// 沒有 `quiet_starved` 的 `completed` 仍不得早於靜置期限。
    #[test]
    fn i363_quiet_starved_decision_invariants() {
        use crate::command_completion::CandidatePosition;
        let decision = |position: CandidatePosition, reasons: &[DecisionReason]| CompletionDecision {
            method: DecisionMethod::ExactLiteral,
            heuristic: position == CandidatePosition::Middle,
            boundary_proven: true,
            reasons: reasons.to_vec(),
            candidate_start: 3,
            candidate_end: 13,
            cut_start: Some(3),
            partial: position == CandidatePosition::Middle,
            candidate_position: position,
        };
        let check = |decision: &CompletionDecision, decided_at: u64, kind: DecisionKind| {
            validate_command_prompt_decision_invariants(
                0, 20, 1, 2, decision,
                Some(LineDecisionObservation {
                    quiet_required_ns: 55,
                    quiet_anchor_mono_ns: 100,
                    decision_mono_ns: decided_at,
                    rx_activity_generation: 7,
                }),
                kind,
            )
        };
        let mut middle = decision(CandidatePosition::Middle, &[
            DecisionReason::QuietSettled, DecisionReason::MiddlePrompt, DecisionReason::PostPromptLines,
        ]);
        assert!(check(&middle, 155, DecisionKind::Completed).is_ok(), "滿 Q 採用");
        assert!(check(&middle, 154, DecisionKind::Completed).is_err(), "未滿 Q 而沒有 quiet_starved");
        middle.mark_quiet_starved();
        assert_eq!(middle.reasons, [
            DecisionReason::QuietStarved, DecisionReason::MiddlePrompt, DecisionReason::PostPromptLines,
        ]);
        assert!(check(&middle, 154, DecisionKind::Completed).is_ok(), "中間候選以上限採用");
        assert!(check(&middle, 155, DecisionKind::Completed).is_err(), "已滿 Q 不得記 quiet_starved");
        assert!(check(&middle, 154, DecisionKind::Deadline).is_err(), "期限結算不得記 quiet_starved");

        let mut tail = decision(CandidatePosition::Tail, &[]);
        assert!(check(&tail, 154, DecisionKind::Completed).is_err(), "尾端候選未滿 Q 而沒有 quiet_starved");
        tail.mark_quiet_starved();
        assert_eq!(tail.reasons, [DecisionReason::QuietStarved]);
        assert!(check(&tail, 154, DecisionKind::Completed).is_ok(), "尾端候選以上限採用");
        for other in [DecisionReason::QuietSettled, DecisionReason::QuietNotReached] {
            let both = decision(CandidatePosition::Tail, &[DecisionReason::QuietStarved, other]);
            assert!(check(&both, 154, DecisionKind::Completed).is_err(), "不得與 {other:?} 並存");
        }
    }
}
