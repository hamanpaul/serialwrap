//! issue 361：登入流程等待的命中規則。
//!
//! - [`LoginMatchRule::Window`]：目前視窗，先比清理後文字、再比原文（BC-26，不變）。
//! - [`LoginMatchRule::Boundary`]：每次 RX 發布結束時的視窗狀態（R361-1，BC-31）。等待者醒來前若已有好幾筆發布，
//!   中間「prompt 剛好在尾端」的狀態在目前視窗已看不到，改由發布邊界補評估。
//! - [`LoginMatchRule::AfterNonce`]：只用於 READY 步與預設 ready probe。以恰好等於 `__READY__<nonce>` 的完整輸出行為錨，
//!   下一行的前綴符合 prompt 即成立，同一行後面可以接 log（R361-2，BC-32）。
//!
//! 新路徑共同遵守 R361-5：只看本步邊界之後的內容；本步 TX 的回顯行、bootloader prompt、human TX 那一行的剩餘文字
//! 都不得當成 prompt。所有 regex 都在 [`LoginWindow`] 的副本上執行，不持有 RX 視窗鎖。

use sw_proto::pycompat::{clean_text, clean_text_with_source_ranges};
use sw_proto::pyre::{PyMatch, PyRegex, SharedRegex};

use crate::template_patterns::uboot_fallback;
use crate::uart_bridge::{prompt_full_literal_matches, HumanTxState, RxShared};

/// 命中的規則。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoginMatchRule {
    /// 目前視窗（BC-26）。
    Window,
    /// RX 發布邊界的視窗狀態（R361-1）。
    Boundary,
    /// READY 的 nonce 輸出行之後的 prompt 前綴（R361-2）。
    AfterNonce,
}

impl LoginMatchRule {
    fn as_str(self) -> &'static str {
        match self {
            LoginMatchRule::Window => "window",
            LoginMatchRule::Boundary => "boundary",
            LoginMatchRule::AfterNonce => "after_nonce_prefix",
        }
    }
}

/// 一個登入等待的結果；`rule` 為 `None` 表示逾時。只有步驟與規則名稱，不含視窗內容。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoginMatch {
    pub step: &'static str,
    pub rule: Option<LoginMatchRule>,
    /// 本步有發布邊界因紀錄上限而未評估。
    pub publications_lost: bool,
}

impl LoginMatch {
    /// daemon debug log 的一行（OD-121 D7 b）。
    pub(crate) fn debug_line(&self, com: &str) -> String {
        format!(
            "DEBUG session {com} login_prompt_match step={} rule={} publications_lost={}",
            self.step,
            self.rule.map_or("none", LoginMatchRule::as_str),
            self.publications_lost
        )
    }
}

/// `SERIALWRAP_LOG_LEVEL` 為 `DEBUG`（不分大小寫）或 `10` 時才輸出登入命中來源；daemon 預設只輸出 WARNING 以上。
pub(crate) fn login_debug_enabled(log_level: Option<&str>) -> bool {
    log_level.is_some_and(|v| {
        let v = v.trim();
        v.eq_ignore_ascii_case("debug") || v == "10"
    })
}

/// 等待者醒來時取得的視窗副本。
pub(crate) struct LoginWindow {
    /// 等待起點之後的視窗文字。
    pub text: String,
    /// `text` 第一個字元的絕對偏移（視窗修剪過時大於等待起點）。
    pub base: u64,
    /// `text` 結尾的絕對偏移。
    pub end: u64,
    /// 期限已到，這是最後一次判定。
    pub expired: bool,
    /// 等待者尚未看過的 RX 發布結束偏移，由舊到新。
    pub publications: Vec<u64>,
    /// 有尚未看過的發布邊界已因紀錄上限被淘汰。
    pub publications_lost: bool,
    pub human: HumanTxState,
}

/// 本步邊界 `B_step`（R361-0）與判斷回顯、human 輸入所需的脈絡；在本步 TX 送出前取得。
#[derive(Clone, Copy)]
pub(crate) struct LoginStep<'a> {
    pub boundary: u64,
    human_generation: u64,
    /// 本步 TX 的內容，用來排除回顯行；空行為空字串，密碼步驟一律傳空字串。
    payload: &'a str,
}

impl<'a> LoginStep<'a> {
    pub(crate) fn begin(rx: &RxShared, payload: &'a str) -> LoginStep<'a> {
        // 先取 human 世代再取邊界：兩者之間若有 human TX，之後會看到世代改變，只會更保守。
        let human_generation = rx.human_tx_state().generation;
        LoginStep {
            boundary: rx.snapshot_len(),
            human_generation,
            payload: payload.trim(),
        }
    }

    /// 改用指定的邊界（密碼步驟：武裝回顯遮罩當下的位置）。
    pub(crate) fn at(self, boundary: u64) -> LoginStep<'a> {
        LoginStep { boundary, ..self }
    }

    fn human_tx_since_start(&self, w: &LoginWindow) -> bool {
        w.human.generation != self.human_generation
    }
}

/// 目前視窗的比對（BC-26）：先比清理後文字，再比原文。
pub(crate) fn window_matches(re: &PyRegex, text: &str) -> bool {
    re.search(&clean_text(text)).is_some() || re.search(text).is_some()
}

/// 一個狀態最多略過幾處被排除的命中；超過時視為不命中。
const EXCLUDED_MATCHES_MAX: usize = 32;

/// READY 的 prompt 步所需的脈絡。
#[derive(Clone, Copy)]
pub(crate) struct ReadyStep<'a> {
    pub nonce: &'a str,
    /// 使用預設 ready probe（`echo __READY__${nonce}`）；R361-2 只用於它。
    pub default_probe: bool,
}

/// 這個等待在等什麼。
#[derive(Clone, Copy)]
pub(crate) enum StepKind<'a> {
    /// prompt。
    Prompt,
    /// login 提示；命中後會送出帳號。
    Login,
    /// password 提示；命中後會送出密碼。
    Password,
    /// READY 的 prompt。
    Ready(ReadyStep<'a>),
}

/// 一個登入等待的判定。
pub(crate) struct PromptJudge<'a> {
    re: &'a PyRegex,
    step: LoginStep<'a>,
    bootloader: Vec<&'a PyRegex>,
    /// READY 步的 nonce：它出現之後的發布邊界才評估。
    nonce: Option<&'a str>,
    anchor: Option<ReadyAnchor<'a>>,
    /// login 步：已登入紀錄（`Last login: `）不是登入提示。
    skip_login_records: bool,
    /// login 與 password 步的 prompt_regex：提示之後已出現 shell prompt 就不採用，以免把帳密送進 shell。
    shell_prompt: Option<&'a PyRegex>,
}

impl<'a> PromptJudge<'a> {
    /// `re` 為 `pattern` 編譯的結果；`shell_prompt` 為 prompt_regex，只有 login 與 password 步會用。
    ///
    /// `bootloader_prompts` 為 template 已編好的 bootloader prompt（計畫 C2：這裡不再編譯）；空清單時改用 U-Boot 預設清單，
    /// 編譯失敗者略過（與逐一 `compile(..).ok()` 相同）。
    pub(crate) fn new(
        pattern: &'a SharedRegex,
        re: &'a PyRegex,
        step: LoginStep<'a>,
        bootloader_prompts: &'a [SharedRegex],
        kind: StepKind<'a>,
        shell_prompt: &'a PyRegex,
    ) -> PromptJudge<'a> {
        let ready = match kind {
            StepKind::Ready(ready) => Some(ready),
            _ => None,
        };
        let prompts = if bootloader_prompts.is_empty() {
            uboot_fallback()
        } else {
            bootloader_prompts
        };
        PromptJudge {
            re,
            step,
            bootloader: prompts.iter().filter_map(SharedRegex::regex).collect(),
            nonce: ready.map(|r| r.nonce),
            anchor: ready
                .filter(|r| r.default_probe)
                .map(|r| ReadyAnchor::new(pattern, re, step.boundary, r.nonce, prompts)),
            skip_login_records: matches!(kind, StepKind::Login),
            shell_prompt: matches!(kind, StepKind::Login | StepKind::Password).then_some(shell_prompt),
        }
    }

    /// 依序比目前視窗、發布邊界與 nonce 輸出行之後的前綴；回傳命中的規則。`cancelled` 成立時提早結束，回傳 `None`。
    pub(crate) fn judge(
        &mut self,
        w: &LoginWindow,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<LoginMatchRule> {
        if !w.expired {
            if window_matches(self.re, &w.text) {
                return Some(LoginMatchRule::Window);
            }
            if self.boundary_matches(w, cancelled) {
                return Some(LoginMatchRule::Boundary);
            }
        }
        if self.step.human_tx_since_start(w) {
            return None;
        }
        self.anchor
            .as_mut()
            .is_some_and(|anchor| anchor.feed(w, cancelled))
            .then_some(LoginMatchRule::AfterNonce)
    }

    /// R361-1：逐一評估尚未看過的發布邊界；每個邊界都要重看整段視窗，所以每評估一個就查一次取消。
    fn boundary_matches(&self, w: &LoginWindow, cancelled: &dyn Fn() -> bool) -> bool {
        let mut cursor = CharCursor::new(w);
        let step_start = cursor.byte_at(self.step.boundary);
        let Some(fresh) = self.fresh_start(w, &mut cursor) else {
            return false;
        };
        // READY 步：nonce 出現之前的狀態不評估。等待者那時還在等 nonce，看到的 prompt 早於 READY probe 的執行。
        let nonce_end = self.nonce.map(|nonce| {
            w.text[step_start..]
                .find(nonce)
                .map(|at| step_start + at + nonce.len())
        });
        let nonce_seen = |end: usize| match (self.nonce, nonce_end) {
            (Some(_), Some(Some(seen))) => end >= seen,
            // 原文找不到（中間夾了控制序列）：nonce 等待是以清理後的文字命中的，改逐一比清理後的文字。
            (Some(nonce), _) => clean_text(&w.text[step_start..end]).contains(nonce),
            (None, _) => true,
        };
        let mut shell_prompt_end = 0;
        for (index, end) in w.publications.iter().enumerate() {
            if cancelled() {
                return false;
            }
            let end = cursor.byte_at(*end);
            // 等於整個視窗的狀態就是目前視窗，已由 BC-26 的比對判過。
            if end <= fresh || end == w.text.len() || !nonce_seen(end) {
                continue;
            }
            let state = &w.text[..end];
            // 本步邊界之後的內容本身要命中；而且必須是「夠快的等待者」在原視窗就看得到的命中，避免邊界落在行中間時
            // 把後半行當成一整行。
            let Some(hint_end) = self.fresh_state_match(&state[fresh..]) else {
                continue;
            };
            if (fresh == 0 || window_matches(self.re, state))
                && !self.shell_prompt_after(
                    w,
                    fresh + hint_end,
                    &w.publications[index + 1..],
                    cursor.clone(),
                    &mut shell_prompt_end,
                    cancelled,
                )
            {
                return true;
            }
        }
        false
    }

    /// 提示之後已出現 shell prompt：提示所在行的行終止符（LF）之後，有某一行符合 prompt_regex，看目前視窗與之後任一發布
    /// 邊界的狀態。板子在 shell，這個 login／password 提示不算數。
    ///
    /// 提示所在行本身的延續一律不算，不論分幾批、含不含 `# `／`$ `，也包括只以 CR 重畫的內容：那是同一行的 log。
    /// `hint_end` 為提示文字的結尾；`found` 記下上次找到的位置，連續否決很多邊界時不必每次重找。
    fn shell_prompt_after(
        &self,
        w: &LoginWindow,
        hint_end: usize,
        later: &[u64],
        mut cursor: CharCursor<'_>,
        found: &mut usize,
        cancelled: &dyn Fn() -> bool,
    ) -> bool {
        let Some(prompt) = self.shell_prompt else {
            return false;
        };
        let Some(next_line) = w.text[hint_end..].find('\n').map(|n| hint_end + n + 1) else {
            return false;
        };
        let is_prompt = |line: &str| !self.excluded(line);
        let prompt_in = |state_end: usize| {
            state_end > next_line && {
                let text = &w.text[next_line..state_end];
                first_match(prompt, &clean_text(text), is_prompt).is_some()
                    || first_match(prompt, text, is_prompt).is_some()
            }
        };
        if prompt_in(*found) || prompt_in(w.text.len()) {
            return true;
        }
        for state_end in later {
            if cancelled() {
                // 寧可不採用；等待會回 `Cancelled`。
                return true;
            }
            let state_end = cursor.byte_at(*state_end);
            if prompt_in(state_end) {
                *found = state_end;
                return true;
            }
        }
        false
    }

    /// 可評估內容的起點（位元組）：本步邊界；本步期間有 human TX 時，再推到 human 那一行結束之後。
    fn fresh_start(&self, w: &LoginWindow, cursor: &mut CharCursor<'_>) -> Option<usize> {
        if !self.step.human_tx_since_start(w) {
            return Some(cursor.byte_at(self.step.boundary));
        }
        let from = cursor.byte_at(self.step.boundary.max(w.human.rx_offset));
        w.text[from..].find('\n').map(|n| from + n + 1)
    }

    /// `text`（一個狀態中本步邊界之後的內容）有命中，且命中的行不在排除清單；回傳命中文字結尾在 `text` 的位元組偏移。
    fn fresh_state_match(&self, text: &str) -> Option<usize> {
        let usable = |line: &str| {
            !self.excluded(line) && !(self.skip_login_records && is_login_record(&clean_text(line)))
        };
        if first_match(self.re, &clean_text(text), usable).is_some() {
            let (cleaned, sources) = clean_text_with_source_ranges(text);
            let end = first_match(self.re, &cleaned, usable)?;
            // 命中文字的最後一個字元在原文的位置。
            let last = cleaned[..end].chars().count().checked_sub(1);
            return Some(last.map_or(0, |last| sources[last].end));
        }
        first_match(self.re, text, usable)
    }

    /// R361-5 第 2 項：本步 TX 的回顯行與 bootloader prompt 都不是提示，也不是 shell prompt。
    fn excluded(&self, line: &str) -> bool {
        let line = clean_text(line);
        has_tx_echo(&line, self.step.payload)
            || self.bootloader.iter().any(|re| re.search(&line).is_some())
    }
}

/// R361-2：本步邊界之後有一個完整行恰好等於 `__READY__<nonce>`（命令真的執行過；回顯行前面一定帶 `echo `），且緊接的
/// 下一行以 prompt 開頭。
///
/// 逐段讀入：每個字元只讀一次。緊接的那一行收到換行時評估一次；還沒收完時，長度比上次多八分之一才再評估，等待到期時
/// 再補一次。prompt 剛好停在發布結尾的情況由發布邊界即時命中，不靠這裡。成本不隨發布次數平方成長：
/// - prompt_regex 與 bootloader prompt 都能去掉結尾錨點時（出貨範本全部如此）走 [`OpenForms`]，每次評估只做固定次數的
///   regex；一行長到 n 個位元組，最多評估約 `8 + log(n)/log(9/8)` 次，累計評估長度與 n 成正比。
/// - 其餘（含環視等構造的自訂 regex）逐一試前綴，每個前綴在一行裡只試一次，且只看前 [`EACH_PREFIX_MAX`] 個字元。
struct ReadyAnchor<'a> {
    nonce: &'a str,
    marker: String,
    prompt: &'a PyRegex,
    bootloader: Vec<&'a PyRegex>,
    open: Option<OpenForms<'a>>,
    /// 已讀到的絕對偏移。
    consumed: u64,
    /// 目前這一行已讀到的原文。
    line: String,
    /// 這一行的開頭已被視窗修剪掉，不評估。
    truncated: bool,
    /// 上一行就是 nonce 輸出行。
    anchored: bool,
    /// 未收完的行要長到這個長度才再評估。
    next_len: usize,
    evaluated_len: usize,
    /// 逐一試前綴時，這一行已試過的部分與每行上限（[`EACH_PREFIX_MAX`]；測試會縮小）。
    tried: TriedPrefixes,
    each_prefix_max: usize,
    #[cfg(test)]
    evaluations: Vec<usize>,
}

/// 逐一試前綴時，每行最多看幾個字元。
const EACH_PREFIX_MAX: usize = 4096;

#[derive(Default)]
struct TriedPrefixes {
    text: String,
    chars: usize,
    /// 已有前綴從頭到尾符合 prompt。
    prompt: bool,
    /// 已有前綴命中 bootloader prompt，整行不採用。
    bootloader: bool,
}

/// prompt_regex 與 bootloader prompt 去掉結尾錨點的版本（見 `compile_open_ended`）；由 [`SharedRegex`] 編譯一次後共用。
struct OpenForms<'a> {
    prompt: &'a PyRegex,
    bootloader: Vec<&'a PyRegex>,
}

impl<'a> OpenForms<'a> {
    /// 任何一個不能證明等價就回 `None`；本身編譯失敗的 bootloader prompt 略過。
    fn new(
        pattern: &'a SharedRegex,
        bootloader_prompts: &'a [SharedRegex],
    ) -> Option<OpenForms<'a>> {
        Some(OpenForms {
            prompt: pattern.open_ended()?,
            bootloader: bootloader_prompts
                .iter()
                .filter(|p| p.regex().is_some())
                .map(SharedRegex::open_ended)
                .collect::<Option<_>>()?,
        })
    }

    fn line_starts_with_prompt(&self, line: &str, prompt: &PyRegex) -> bool {
        if self.bootloader.iter().any(|re| re.search(line).is_some()) {
            return false;
        }
        // 前面補一個換行再比一次：與 `prompt_full_literal_matches` 相同，regex 可能以換行開頭。
        let with_newline = format!("\n{line}");
        for (hay, lead) in [(line, 0), (with_newline.as_str(), 1)] {
            let Some(found) = self.prompt.search(hay) else {
                continue;
            };
            if found.start != 0 || found.end <= lead {
                continue;
            }
            let prefix: String = hay.chars().take(found.end).skip(lead).collect();
            if prompt_full_literal_matches(&prefix, prompt) {
                return true;
            }
        }
        false
    }
}

/// 測試用：這組範本的 READY 前綴判定走固定次數 regex 的路徑。
#[cfg(feature = "test-fakes")]
pub fn ready_prefix_is_linear_for_test(pattern: &str, bootloader_prompts: &[String]) -> bool {
    let pattern = SharedRegex::from(pattern);
    let prompts: Vec<SharedRegex> = bootloader_prompts.iter().map(SharedRegex::from).collect();
    OpenForms::new(&pattern, &prompts).is_some()
}

impl<'a> ReadyAnchor<'a> {
    fn new(
        pattern: &'a SharedRegex,
        prompt: &'a PyRegex,
        boundary: u64,
        nonce: &'a str,
        bootloader_prompts: &'a [SharedRegex],
    ) -> ReadyAnchor<'a> {
        ReadyAnchor {
            nonce,
            marker: format!("__READY__{nonce}\n"),
            prompt,
            bootloader: bootloader_prompts
                .iter()
                .filter_map(SharedRegex::regex)
                .collect(),
            open: OpenForms::new(pattern, bootloader_prompts),
            consumed: boundary,
            line: String::new(),
            truncated: false,
            anchored: false,
            next_len: 0,
            evaluated_len: 0,
            tried: TriedPrefixes::default(),
            each_prefix_max: EACH_PREFIX_MAX,
            #[cfg(test)]
            evaluations: Vec::new(),
        }
    }

    /// 讀入上次之後的新內容；成立時回 `true`。
    fn feed(&mut self, w: &LoginWindow, cancelled: &dyn Fn() -> bool) -> bool {
        if w.base > self.consumed {
            // 有內容還沒讀到就被修剪：這一行不完整，可能是被切掉 `echo ` 的回顯行。
            self.start_line(false);
            self.truncated = true;
            self.consumed = w.base;
        }
        let unread = usize::try_from(w.end.saturating_sub(self.consumed)).unwrap_or(usize::MAX);
        let start = match unread.checked_sub(1) {
            Some(last) => w.text.char_indices().rev().nth(last).map_or(0, |(at, _)| at),
            None => w.text.len(),
        };
        self.consumed = self.consumed.max(w.end);
        for piece in w.text[start..].split_inclusive('\n') {
            self.line.push_str(piece);
            if piece.ends_with('\n') {
                if self.anchored && !self.truncated && self.line_starts_with_prompt(cancelled) {
                    return true;
                }
                let is_marker = !self.truncated && clean_text(&self.line) == self.marker;
                self.start_line(is_marker);
            }
        }
        if self.line.len() > w.text.len() {
            // 這一行的開頭已不在視窗內；同時讓暫存不超過視窗大小。
            self.line.clear();
            self.truncated = true;
        }
        let due = self.line.len() >= self.next_len
            || (w.expired && self.line.len() != self.evaluated_len);
        self.anchored
            && !self.truncated
            && !self.line.is_empty()
            && due
            && self.line_starts_with_prompt(cancelled)
    }

    fn start_line(&mut self, anchored: bool) {
        self.line.clear();
        self.truncated = false;
        self.anchored = anchored;
        self.next_len = 0;
        self.evaluated_len = 0;
        self.tried = TriedPrefixes::default();
    }

    /// 行首有一段前綴，單獨比對時從頭到尾都符合 prompt。
    ///
    /// 任一前綴命中 bootloader prompt 就整行不採用：寬鬆的 prompt_regex 也接受少了尾端空白的 `=>`，只看命中的那一段會
    /// 漏掉 U-Boot 的 `=> `。
    fn line_starts_with_prompt(&mut self, cancelled: &dyn Fn() -> bool) -> bool {
        self.evaluated_len = self.line.len();
        self.next_len = self.line.len() + self.line.len() / 8 + 1;
        #[cfg(test)]
        self.evaluations.push(self.line.len());
        let cleaned = clean_text(&self.line);
        let line = cleaned.trim_end_matches('\n');
        if line.contains(self.nonce) {
            return false;
        }
        match &self.open {
            Some(open) => open.line_starts_with_prompt(line, self.prompt),
            None => self.try_each_prefix(line, cancelled),
        }
    }

    /// 逐一試這一行還沒試過的前綴；每個前綴檢查一次取消。
    fn try_each_prefix(&mut self, line: &str, cancelled: &dyn Fn() -> bool) -> bool {
        if !line.starts_with(&self.tried.text) {
            // 新收到的倒退字元改掉了前面的內容。
            self.tried = TriedPrefixes::default();
        }
        let tried = &mut self.tried;
        for ch in line[tried.text.len()..]
            .chars()
            .take(self.each_prefix_max - tried.chars)
        {
            if tried.bootloader || cancelled() {
                return false;
            }
            tried.text.push(ch);
            tried.chars += 1;
            tried.bootloader = self
                .bootloader
                .iter()
                .any(|re| re.search(&tried.text).is_some());
            tried.prompt = tried.prompt || prompt_full_literal_matches(&tried.text, self.prompt);
        }
        tried.prompt && !tried.bootloader
    }
}

/// `re` 在 `text` 的第一個「觸及的行都合用」的命中；回傳命中文字（去掉尾端空白與換行）結尾的位元組偏移。
fn first_match(re: &PyRegex, text: &str, usable: impl Fn(&str) -> bool) -> Option<usize> {
    let mut pos = 0;
    for _ in 0..EXCLUDED_MATCHES_MAX {
        let (start, end) = touched_lines(text, re.search_from(text, pos)?);
        if text[start..end].split('\n').all(&usable) {
            return Some(start + text[start..end].trim_end().len());
        }
        if end == text.len() {
            return None;
        }
        pos = text[..=end].chars().count();
    }
    None
}

/// 絕對字元偏移換算成 `text` 的位元組偏移；偏移遞增時整段文字只走一次。
#[derive(Clone)]
struct CharCursor<'a> {
    text: &'a str,
    base: u64,
    at: u64,
    byte: usize,
}

impl<'a> CharCursor<'a> {
    fn new(w: &'a LoginWindow) -> CharCursor<'a> {
        CharCursor {
            text: &w.text,
            base: w.base,
            at: w.base,
            byte: 0,
        }
    }

    fn byte_at(&mut self, offset: u64) -> usize {
        if offset < self.at {
            self.at = self.base;
            self.byte = 0;
        }
        for ch in self.text[self.byte..].chars() {
            if self.at >= offset {
                break;
            }
            self.at += 1;
            self.byte += ch.len_utf8();
        }
        self.byte
    }
}

/// 命中範圍所觸及的整行（位元組範圍，不含最後一行的換行）。
fn touched_lines(text: &str, found: PyMatch) -> (usize, usize) {
    let byte = |chars: usize| {
        text.char_indices()
            .nth(chars)
            .map_or(text.len(), |(index, _)| index)
    };
    let (start, mut end) = (byte(found.start), byte(found.end));
    if end > start && text[..end].ends_with('\n') {
        end -= 1;
    }
    let line_start = text[..start].rfind('\n').map_or(0, |n| n + 1);
    let line_end = text[end..].find('\n').map_or(text.len(), |n| end + n);
    (line_start, line_end)
}

/// 已登入或登入失敗的紀錄，不是登入提示：同一行的 `login:` 之前有獨立單字 `last` 或 `failed`（不分大小寫），例如
/// `Last login:`、`Last failed login:`、`Last unsuccessful login:`。主機名稱可用的 `-`、`_`、`.` 算單字的一部分，
/// `last01 login:`、`last-node login:` 不受影響。
fn is_login_record(line: &str) -> bool {
    let lower = line.to_lowercase();
    let Some(at) = lower.rfind("login:") else {
        return false;
    };
    lower[..at]
        .split(|c: char| !(c.is_alphanumeric() || "-_.".contains(c)))
        .any(|word| word == "last" || word == "failed")
}

/// 預設 READY probe（`echo __READY__<nonce>`）的 nonce 在視窗內出現的方式（issue 467，BC-53）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ReadyNonceSeen {
    #[default]
    Absent,
    /// 只出現在命令回顯：tty 會回顯任何輸入，不能證明 shell 執行過。
    EchoOnly,
    /// 出現在回顯以外：shell 執行過 probe。
    Output,
}

/// 視窗內是否有 probe 的輸出；`from` 為 probe 送出前的位置。
pub(crate) fn ready_nonce_seen(w: &LoginWindow, from: u64, nonce: &str) -> ReadyNonceSeen {
    nonce_seen_in(&clean_text(&strip_osc(&w.text)), nonce, w.base > from)
}

/// 去掉 OSC 控制字串，每段到同一行最近的 BEL 或 `ESC \` 為止。還沒結束時，該行還沒換行就先不看後面的內容（可能還沒
/// 收完），已換行則只去掉開頭兩個字元。`clean_text` 則是刪到較後面的 BEL，會把中間的輸出一起刪掉。
fn strip_osc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("\x1b]") {
        out.push_str(&rest[..at]);
        rest = &rest[at + 2..];
        let newline = rest.find('\n');
        let line = &rest[..newline.unwrap_or(rest.len())];
        let end = [line.find('\x07').map(|at| at + 1), line.find("\x1b\\").map(|at| at + 2)];
        let unfinished = if newline.is_none() { rest.len() } else { 0 };
        rest = &rest[end.into_iter().flatten().min().unwrap_or(unfinished)..];
    }
    out + rest
}

/// 逐一看 `__READY__<nonce>` 出現的位置，排除看得出是回顯的：
///
/// 1. 往前略過空白與換行（終端會在任一處折行）是 `echo`，或同一行的前面只有一個空白、或以 `o ` 結尾
///    （回顯被核心訊息從 `echo` 中間切開）。
/// 2. 回顯還沒出現過，而且前面有等著接上 `__READY__` 的 `echo`，或位於被修剪過的第一行（看不到前面是什麼）。
///
/// 其餘都是輸出。主控台沒有回顯時，輸出可能接在同一行的 prompt 或訊息後面，所以不要求在行首。
fn nonce_seen_in(text: &str, nonce: &str, trimmed: bool) -> ReadyNonceSeen {
    let compact = |text: &str| -> String { text.chars().filter(|ch| !ch.is_whitespace()).collect() };
    for (at, _) in text.match_indices(&format!("__READY__{nonce}")) {
        let line_start = text[..at].rfind('\n').map(|n| n + 1);
        let line = &text[line_start.unwrap_or(0)..at];
        let before = compact(&text[..at]);
        if before.ends_with("echo") || line == " " || line.ends_with("o ") {
            continue;
        }
        let echo_pending = before
            .rfind("echo")
            .is_some_and(|echo| !before[echo..].starts_with("echo__READY__"));
        if before.contains(nonce) || !(echo_pending || (trimmed && line_start.is_none())) {
            return ReadyNonceSeen::Output;
        }
    }
    if text.contains(nonce) || compact(text).contains("echo__READY__") {
        ReadyNonceSeen::EchoOnly
    } else {
        ReadyNonceSeen::Absent
    }
}

/// 行內是否有本步 TX 的回顯。payload 前後都要是詞的邊界：帳號 `root` 不得排除 `root@host:~# `，`sh` 不得排除
/// `sh-5.1# `；回顯之後緊接的 log（`sh[ 5.0] …`）仍算回顯行。
fn has_tx_echo(line: &str, payload: &str) -> bool {
    if payload.is_empty() {
        return false;
    }
    let edge = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || "_-.@/:~".contains(c)));
    line.match_indices(payload).any(|(at, _)| {
        edge(line[..at].chars().next_back()) && edge(line[at + payload.len()..].chars().next())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reprobe::UBOOT_FALLBACK_PROMPTS;
    use sw_proto::pyre::{compile, PyFlags};

    fn window(text: &str, publications: &[u64]) -> LoginWindow {
        LoginWindow {
            text: text.into(),
            base: 0,
            end: text.chars().count() as u64,
            expired: false,
            publications: publications.to_vec(),
            publications_lost: false,
            human: HumanTxState::default(),
        }
    }

    /// issue 467：視窗開頭（probe 送出處）被修剪掉時，第一行看不到前面是什麼，不能當成沒有回顯的輸出。
    #[test]
    fn i467_trimmed_window_first_line_is_not_output() {
        let probe = "echo __READY__deadbeef";
        for cut in 1..=5 {
            let mut w = window(&format!("{}\r\n[ 9.0] log\r\n", &probe[cut..]), &[]);
            w.base = 100 + cut as u64;
            assert_eq!(ready_nonce_seen(&w, 100, "deadbeef"), ReadyNonceSeen::EchoOnly, "修剪 {cut}");
            w.text.push_str("__READY__deadbeef\r\n");
            assert_eq!(ready_nonce_seen(&w, 100, "deadbeef"), ReadyNonceSeen::Output, "修剪 {cut}");
        }
        let mut late = window("[ 9.0] log\r\n__READY__deadbeef\r\n", &[]);
        late.base = 200;
        assert_eq!(ready_nonce_seen(&late, 100, "deadbeef"), ReadyNonceSeen::Output, "回顯已被修剪");
    }

    /// issue 467：OSC 控制字串還沒收完時，裡面的 nonce 不是輸出；那一行結束仍沒有結尾，就不是控制字串。
    #[test]
    fn i467_nonce_inside_unfinished_osc_is_not_output() {
        let echo = "echo __READY__deadbeef\r\n";
        for (tail, expected) in [
            ("\x1b]0;__READY__deadbeef", ReadyNonceSeen::EchoOnly),
            ("\x1b]0;__READY__deadbeef\x1b", ReadyNonceSeen::EchoOnly),
            ("\x1b]0;__READY__deadbeef\x07", ReadyNonceSeen::EchoOnly),
            ("\x1b]0;__READY__deadbeef\x07__READY__deadbeef", ReadyNonceSeen::Output),
            ("\x1b]noise__READY__deadbeef\r\n", ReadyNonceSeen::Output),
        ] {
            let w = window(&format!("{echo}{tail}"), &[]);
            assert_eq!(ready_nonce_seen(&w, 0, "deadbeef"), expected, "{tail:?}");
        }
    }

    fn step(boundary: u64, payload: &str) -> LoginStep<'_> {
        LoginStep {
            boundary,
            human_generation: 0,
            payload,
        }
    }

    fn judge(re: &str, step: LoginStep<'_>, w: &LoginWindow) -> Option<LoginMatchRule> {
        let compiled = compile(re, PyFlags(0)).unwrap();
        PromptJudge::new(
            &SharedRegex::from(re),
            &compiled,
            step,
            &[],
            StepKind::Prompt,
            &compiled,
        )
        .judge(w, &|| false)
    }

    const READY: StepKind<'static> = StepKind::Ready(ReadyStep {
        nonce: "ab12",
        default_probe: true,
    });

    #[test]
    fn i361_boundary_in_middle_of_line_is_not_line_start() {
        // 本步邊界落在 `foo` 之後：從邊界看是完整的 prompt 行，但視窗上的整行是 `fooroot@t:~# `，不得命中。
        let re = r"(?m)^root@t:~# $";
        let w = window("fooroot@t:~# LOG\r\n", &[3, 13, 18]);
        assert_eq!(judge(re, step(3, ""), &w), None);
        let w = window("foo\r\nroot@t:~# LOG\r\n", &[3, 15, 20]);
        assert_eq!(judge(re, step(3, ""), &w), Some(LoginMatchRule::Boundary));
    }

    #[test]
    fn i361_boundary_offsets_are_characters_and_window_may_be_trimmed() {
        // 偏移以字元計；視窗已修剪到絕對偏移 100，早於它的邊界不再評估。
        let mut w = window("溫度 °C\r\nroot@t:~# LOG\r\n", &[90, 117, 122]);
        w.base = 100;
        w.end = 122;
        let re = r"(?m)^root@t:~# $";
        assert_eq!(judge(re, step(95, ""), &w), Some(LoginMatchRule::Boundary));
        assert_eq!(judge(re, step(117, ""), &w), None, "邊界之前的狀態不評估");
    }

    #[test]
    fn i361_echo_line_requires_word_edges() {
        for (line, payload, want) in [
            ("sh", "sh", true),
            ("CM> sh", "sh", true),
            ("CM>sh[    5.0] log", "sh", true),
            ("root@t:~# echo __READY__deadbeef", "echo __READY__deadbeef", true),
            ("sh-5.1# ", "sh", false),
            ("root@host:~# ", "root", false),
            ("login: root", "root", true),
            ("root@t:~# ", "", false),
        ] {
            assert_eq!(has_tx_echo(line, payload), want, "{line:?} {payload:?}");
        }
    }

    #[test]
    fn i361_boundary_skips_echo_line_for_unanchored_prompt() {
        // 沒有行尾錨點的 prompt：回顯行不得成為發布邊界的命中來源，之後的新 prompt 照常。
        let re = r"(?m)^root@t:.*# ";
        let echo = "root@t:~# sh";
        let text = format!("{echo}\r\nx");
        let end = echo.chars().count() as u64;
        let judge_only_boundary = |text: &str, ends: &[u64]| {
            let compiled = compile(re, PyFlags(0)).unwrap();
            let shared = SharedRegex::from(re);
            PromptJudge::new(&shared, &compiled, step(0, "sh"), &[], StepKind::Prompt, &compiled)
                .boundary_matches(&window(text, ends), &|| false)
        };
        assert!(!judge_only_boundary(&text, &[end]));
        let text = format!("{echo}\r\nroot@t:~# x");
        assert!(judge_only_boundary(&text, &[end, end + 12]));
    }

    #[test]
    fn i361_after_nonce_requires_complete_exact_line_from_step_start() {
        let pattern = r"(?m)^root@t:~# $";
        let re = compile(pattern, PyFlags(0)).unwrap();
        let hit = |w: &LoginWindow, boundary: u64| {
            let step = step(boundary, "echo __READY__ab12");
            PromptJudge::new(&SharedRegex::from(pattern), &re, step, &[], READY, &re)
                .judge(w, &|| false)
                == Some(LoginMatchRule::AfterNonce)
        };
        let ok = "__READY__ab12\r\nroot@t:~# LOG\r\n";
        assert!(hit(&window(ok, &[]), 0));
        // 輸出行前後有其他文字、下一行不是緊接、下一行帶 nonce、還沒有下一行：都不成立。
        for text in [
            "echo __READY__ab12\r\nroot@t:~# LOG\r\n",
            "__READY__ab12 x\r\nroot@t:~# LOG\r\n",
            "__READY__ab12\r\nLOG\r\nroot@t:~# LOG\r\n",
            "__READY__ab12\r\nroot@t:~# ab12\r\n",
            "__READY__ab12\r\n",
            "__READY__ab12",
        ] {
            assert!(!hit(&window(text, &[]), 0), "{text:?}");
        }
        // 輸出行在本步邊界之前：不看。
        assert!(!hit(&window(ok, &[]), 15));
        // 視窗修剪到本步邊界之後，開頭的不完整行不可信。
        let mut trimmed = window(ok, &[]);
        trimmed.base = 5;
        trimmed.end += 5;
        assert!(!hit(&trimmed, 0));
        assert!(hit(&trimmed, 5));
    }

    /// 緊接 nonce 輸出行的一行，每次發布 `chunk` 個位元組；回傳每次評估時的行長與是否命中。
    fn feed_line(pattern: &str, line: &str, chunk: usize) -> (Vec<usize>, bool) {
        let re = compile(pattern, PyFlags(0)).unwrap();
        let shared = SharedRegex::from(pattern);
        let mut anchor = ReadyAnchor::new(&shared, &re, 0, "ab12", uboot_fallback());
        let mut w = window("__READY__ab12\r\n", &[]);
        assert!(!anchor.feed(&w, &|| false));
        for piece in line.as_bytes().chunks(chunk) {
            w.text.push_str(std::str::from_utf8(piece).unwrap());
            w.end += piece.len() as u64;
            if anchor.feed(&w, &|| false) {
                return (anchor.evaluations, true);
            }
        }
        w.expired = true;
        let hit = anchor.feed(&w, &|| false);
        (anchor.evaluations, hit)
    }

    #[test]
    fn i361_after_nonce_cost_is_linear_for_64k_line_in_one_byte_publications() {
        // 64 KiB 單行、每批 1 byte：評估次數與累計評估長度都有上限，不隨發布次數平方成長。
        const N: usize = 64 * 1024;
        let line = "x".repeat(N);
        for pattern in [
            r".*[$#] $",
            r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
            r"(?m)^root@t:~# $",
        ] {
            let (evaluations, hit) = feed_line(pattern, &line, 1);
            assert!(!hit, "{pattern}");
            assert!(evaluations.len() <= 90, "{pattern}：{} 次", evaluations.len());
            let total: usize = evaluations.iter().sum();
            assert!(total <= 11 * N, "{pattern}：累計 {total} 位元組");
        }
    }

    #[test]
    fn i361_after_nonce_finds_long_prompt_in_any_split() {
        let pattern = r".*[$#] $";
        let prompt = format!("root@opi:/{}# ", "a".repeat(5000));
        for chunk in [1, 7, 4096, usize::MAX] {
            let line = format!("{prompt}LOG without newline");
            assert!(feed_line(pattern, &line, chunk).1, "每批 {chunk} bytes");
            let line = format!("{}LOG\r\n", &prompt[..prompt.len() - 2]);
            assert!(!feed_line(pattern, &line, chunk).1, "結尾不是 prompt，每批 {chunk} bytes");
        }
    }

    #[test]
    fn i361_after_nonce_agrees_with_trying_every_prefix() {
        // 固定次數的比對要與「逐一試每個前綴」的定義一致：出貨範本與自訂 prompt × 以線性同餘產生的固定樣本。
        const PIECES: [&str; 16] = [
            "root@t:~# ", "root@prplOS:/# ", "root@opi:~$ ", "CM> ", "# ", "#", "> ", ">", "=> ", "=>",
            "U-Boot> ", "a->b", " ", "\t", "x", "[ 5.0]",
        ];
        let prompts = UBOOT_FALLBACK_PROMPTS;
        let mut seed = 1u64;
        let mut lines = Vec::new();
        for _ in 0..500 {
            let mut line = String::new();
            for _ in 0..4 {
                seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                line.push_str(PIECES[(seed >> 33) as usize % PIECES.len()]);
            }
            lines.push(line);
        }
        let mut hits = 0;
        for pattern in [
            r".*[$#] $",
            r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
            r"(?m)^root@prplOS:.*# ",
            r"(?m)^root@t:~# $",
            r"(?m)^root@[^\r\n#]*#[ \t]*",
            r"\nroot@t:~# $",
            r"^(?:CM> |root@\w+:~[$#] )$",
        ] {
            let re = compile(pattern, PyFlags(0)).unwrap();
            let boot: Vec<PyRegex> = prompts
                .iter()
                .map(|p| compile(p, PyFlags(0)).unwrap())
                .collect();
            let shared = SharedRegex::from(pattern);
            let mut anchor = ReadyAnchor::new(&shared, &re, 0, "ab12", uboot_fallback());
            for line in &lines {
                let prefixes: Vec<&str> = (1..=line.len()).map(|n| &line[..n]).collect();
                let want = !prefixes
                    .iter()
                    .any(|p| boot.iter().any(|b| b.search(p).is_some()))
                    && prefixes.iter().any(|p| prompt_full_literal_matches(p, &re));
                anchor.line.clone_from(line);
                assert_eq!(anchor.line_starts_with_prompt(&|| false), want, "{pattern} {line:?}");
                hits += usize::from(want);
            }
        }
        assert!(hits > 500, "樣本要有足夠的命中：{hits}");
    }

    const LOOKAROUND: &str = r"(?m)^root@t:~# (?!.)$";

    #[test]
    fn i361_after_nonce_lookaround_prompt_tries_each_prefix_once() {
        // 不能去掉結尾錨點的自訂 regex：逐一試前綴，切法不影響結果。
        let re = compile(LOOKAROUND, PyFlags(0)).unwrap();
        let lookaround = SharedRegex::from(LOOKAROUND);
        assert!(ReadyAnchor::new(&lookaround, &re, 0, "ab12", &[]).open.is_none());
        for chunk in [1, 3, usize::MAX] {
            assert!(feed_line(LOOKAROUND, "root@t:~# LOG\r\n", chunk).1, "每批 {chunk} bytes");
            assert!(!feed_line(LOOKAROUND, "=> root@t:~# LOG\r\n", chunk).1);
            assert!(!feed_line(LOOKAROUND, "root@t:~$ LOG\r\n", chunk).1);
        }
        // bootloader prompt 不能去掉結尾錨點時，整行也走逐一試前綴，排除仍有效。
        let pattern = r".*[>#] $";
        let re = compile(pattern, PyFlags(0)).unwrap();
        let shared = SharedRegex::from(pattern);
        let boot = [SharedRegex::from(r"^=> (?!.)$")];
        for (line, want) in [("=> LOG\r\n", false), ("=> \r\n", false), ("root# LOG\r\n", true)] {
            let mut anchor = ReadyAnchor::new(&shared, &re, 0, "ab12", &boot);
            assert!(anchor.open.is_none());
            let text = format!("__READY__ab12\r\n{line}");
            assert_eq!(anchor.feed(&window(&text, &[]), &|| false), want, "{line:?}");
        }
    }

    #[test]
    fn i361_after_nonce_each_prefix_cost_is_bounded_and_cancellable() {
        // 64 KiB 單行、每批 1 byte：每個前綴只試一次，且只試到上限；次數與發布次數無關。測試把上限縮成 200。
        const MAX: usize = 200;
        let re = compile(LOOKAROUND, PyFlags(0)).unwrap();
        let lookaround = SharedRegex::from(LOOKAROUND);
        assert_eq!(
            ReadyAnchor::new(&lookaround, &re, 0, "ab12", &[]).each_prefix_max,
            4096
        );
        let line = "x".repeat(64 * 1024);
        let run = |chunk: usize, cancel_at: usize| {
            let asked = std::cell::Cell::new(0);
            let cancelled = || {
                asked.set(asked.get() + 1);
                asked.get() >= cancel_at
            };
            let mut anchor = ReadyAnchor::new(&lookaround, &re, 0, "ab12", &[]);
            anchor.each_prefix_max = MAX;
            let mut w = window("__READY__ab12\r\n", &[]);
            assert!(!anchor.feed(&w, &cancelled));
            for piece in line.as_bytes().chunks(chunk) {
                w.text.push_str(std::str::from_utf8(piece).unwrap());
                w.end += piece.len() as u64;
                assert!(!anchor.feed(&w, &cancelled));
                if asked.get() >= cancel_at {
                    break;
                }
            }
            (asked.get(), anchor.tried.chars)
        };
        assert_eq!(run(1, usize::MAX), (MAX, MAX));
        assert_eq!(run(usize::MAX, usize::MAX), (MAX, MAX));
        assert_eq!(run(usize::MAX, 10), (10, 9), "取消後不再試下一個前綴");

        // 上限之內的 prompt 找得到，超過就不看。
        let pattern = r"(?m)^x*# (?!.)$";
        let re = compile(pattern, PyFlags(0)).unwrap();
        let shared = SharedRegex::from(pattern);
        for (len, want) in [(MAX, true), (MAX + 1, false)] {
            let mut anchor = ReadyAnchor::new(&shared, &re, 0, "ab12", &[]);
            anchor.each_prefix_max = MAX;
            let text = format!("__READY__ab12\r\n{}# LOG\r\n", "x".repeat(len - 2));
            assert_eq!(anchor.feed(&window(&text, &[]), &|| false), want, "prompt 長 {len}");
        }
    }

    #[test]
    fn i361_login_record_needs_standalone_word_before_login() {
        for (line, want) in [
            ("Last login: ", true),
            ("LAST LOGIN: ", true),
            ("Last failed login: ", true),
            ("Last unsuccessful login: ", true),
            ("[ 5.0] 3 failed login: ", true),
            ("(none) login: ", false),
            ("opi login: ", false),
            ("last01 login: ", false),
            ("last-node login: ", false),
            ("failed_over login: ", false),
            ("login: last", false),
            ("Password: ", false),
        ] {
            assert_eq!(is_login_record(line), want, "{line:?}");
        }
    }

    #[test]
    fn i361_shell_prompt_is_searched_only_after_hint_line_end() {
        // 行終止符從提示文字本身往後找：可能就在提示那一次發布裡，中間也可能夾控制序列。
        let login = compile(r"login: ?$", PyFlags(0)).unwrap();
        let prompt = compile(r".*[#>] $", PyFlags(0)).unwrap();
        let judge = |pieces: &[&str]| {
            let ends: Vec<u64> = (1..=pieces.len())
                .map(|n| pieces[..n].concat().chars().count() as u64)
                .collect();
            PromptJudge::new(&SharedRegex::from(""), &login, step(0, ""), &[], StepKind::Login, &prompt)
                .judge(&window(&pieces.concat(), &ends), &|| false)
        };
        let adopted = Some(LoginMatchRule::Boundary);
        let hint = "\r\nopi \x1b[1mlogin: \x1b[0m";
        let hint_line = format!("{hint}\r\n");
        assert_eq!(judge(&[&hint_line, "root@t:~# ", "LOG"]), None);
        assert_eq!(judge(&[hint, "\r\nroot@t:~# ", "LOG"]), None);
        assert_eq!(judge(&[hint, "[ 6.0] port # ", "3"]), adopted, "同一行的延續");
        assert_eq!(judge(&[hint, "\r\x1b[K[ 6.0] port # ", "3"]), adopted, "CR 重畫仍是同一行");
        assert_eq!(judge(&[&hint_line, "=> ", "LOG"]), adopted, "bootloader prompt 不是 shell prompt");
    }

    #[test]
    fn i361_shell_prompt_after_boundary_is_found_without_rescanning() {
        // 很多 login 樣式的邊界都在同一個 shell prompt 之前：全部否決，且比對次數與邊界數成正比。
        let login = compile(r"(?m)login: $", PyFlags(0)).unwrap();
        let prompt = compile(r"(?m)^root@t:~# $", PyFlags(0)).unwrap();
        let mut text = String::new();
        let mut ends = Vec::new();
        for _ in 0..300 {
            text.push_str("\r\nx login: ");
            ends.push(text.len() as u64);
            text.push('y');
            ends.push(text.len() as u64);
        }
        text.push_str("\r\nroot@t:~# ");
        let at_prompt = text.len() as u64;
        text.push_str("LOG\r\n");
        let asked = std::cell::Cell::new(0);
        let run = |text: &str, ends: &[u64]| {
            asked.set(0);
            PromptJudge::new(&SharedRegex::from(""), &login, step(0, ""), &[], StepKind::Login, &prompt)
                .judge(&window(text, ends), &|| {
                    asked.set(asked.get() + 1);
                    false
                })
        };
        ends.extend([at_prompt, text.len() as u64]);
        assert_eq!(run(&text, &ends), None);
        assert!(asked.get() <= 3 * ends.len(), "查了 {} 次", asked.get());
        // 之後又回到 login 提示：最後那個邊界照常採用。
        text.push_str("logout\r\nx login: ");
        ends.push(text.len() as u64);
        text.push_str("LOG\r\n");
        ends.push(text.len() as u64);
        assert_eq!(run(&text, &ends), Some(LoginMatchRule::Boundary));
    }

    #[test]
    fn i361_after_nonce_skips_line_whose_start_left_the_window() {
        // 行首已被視窗修剪掉：不評估，暫存也不超過視窗。下一個 nonce 輸出行之後照常。
        let pattern = r".*[$#] $";
        let re = compile(pattern, PyFlags(0)).unwrap();
        let shared = SharedRegex::from(pattern);
        let mut anchor = ReadyAnchor::new(&shared, &re, 0, "ab12", &[]);
        assert!(!anchor.feed(&window("__READY__ab12\r\nroot@opi", &[]), &|| false));
        let mut w = window("i:~", &[]);
        w.base = 23;
        w.end = 26;
        assert!(!anchor.feed(&w, &|| false));
        assert!(anchor.line.is_empty() && anchor.truncated);
        w.text.push_str("# LOG\r\n");
        w.end += 7;
        assert!(!anchor.feed(&w, &|| false));
        w.text.push_str("__READY__ab12\r\nroot@opi:~# LOG");
        w.end += 30;
        assert!(anchor.feed(&w, &|| false));
    }

    #[test]
    fn i361_ready_boundary_needs_nonce_even_with_control_bytes_inside() {
        let pattern = r"(?m)^root@t:~# $";
        let re = compile(pattern, PyFlags(0)).unwrap();
        let judge = |text: &str, ends: &[u64]| {
            let ready = ReadyStep {
                nonce: "ab12",
                default_probe: false,
            };
            let kind = StepKind::Ready(ready);
            PromptJudge::new(&SharedRegex::from(pattern), &re, step(0, "echo OK_ab12"), &[], kind, &re)
                .judge(&window(text, ends), &|| false)
        };
        let prompt = "\r\nroot@t:~# ";
        let end = |s: &str| s.chars().count() as u64;
        // prompt 早於 nonce：不採用；晚於 nonce：採用，nonce 中間夾控制序列也認得。
        let early = format!("{prompt}echo OK_ab12\r\n");
        assert_eq!(judge(&early, &[end(prompt), end(&early)]), None);
        for nonce in ["ab12", "ab\x1b[0m12"] {
            let at_prompt = format!("OK_{nonce}{prompt}");
            let text = format!("{at_prompt}LOG\r\n");
            assert_eq!(
                judge(&text, &[end(&at_prompt), end(&text)]),
                Some(LoginMatchRule::Boundary),
                "{nonce:?}"
            );
        }
    }

    #[test]
    fn i361_boundary_catch_up_checks_cancel_for_every_state() {
        // 一次補評估很多邊界時，每評估一個就查一次取消；取消後不再評估，等待回 Cancelled 而不是逾時。
        let pattern = r"(?m)^root@t:~# $";
        let re = compile(pattern, PyFlags(0)).unwrap();
        let text = format!("{}\r\nroot@t:~# LOG\r\n", "x".repeat(1000));
        let mut ends: Vec<u64> = (1..=1000).collect();
        ends.extend([1012, 1017]);
        let asked = std::cell::Cell::new(0);
        let shared = SharedRegex::from(pattern);
        let mut judge = PromptJudge::new(&shared, &re, step(0, ""), &[], StepKind::Prompt, &re);
        let cancel_at = |n: usize| {
            asked.set(asked.get() + 1);
            asked.get() >= n
        };
        assert_eq!(judge.judge(&window(&text, &ends), &|| cancel_at(3)), None);
        assert_eq!(asked.get(), 3);
        asked.set(0);
        assert_eq!(
            judge.judge(&window(&text, &ends), &|| cancel_at(usize::MAX)),
            Some(LoginMatchRule::Boundary)
        );
        assert_eq!(asked.get(), 1001);
    }

    #[test]
    fn i361_wait_cancelled_during_judgement_is_not_timeout() {
        use crate::uart_bridge::{RunCancel, WaitOutcome};
        let clock = sw_pal::fakes::FakeClock::new();
        let rx = RxShared::new(1024, 0);
        let cancel = RunCancel::new(&rx);
        let outcome = rx.wait_login_window_cancellable(
            None,
            0,
            std::time::Duration::ZERO,
            &*clock,
            &cancel,
            &mut |_| {
                cancel.trigger();
                false
            },
        );
        assert_eq!(outcome, WaitOutcome::Cancelled);
    }

    #[test]
    fn i361_debug_line_has_no_window_content() {
        let line = LoginMatch {
            step: "ready_prompt",
            rule: Some(LoginMatchRule::AfterNonce),
            publications_lost: false,
        }
        .debug_line("COM0");
        assert_eq!(
            line,
            "DEBUG session COM0 login_prompt_match step=ready_prompt rule=after_nonce_prefix publications_lost=false"
        );
        for (level, want) in [
            (None, false),
            (Some("WARNING"), false),
            (Some("INFO"), false),
            (Some("debug"), true),
            (Some(" DEBUG "), true),
            (Some("10"), true),
        ] {
            assert_eq!(login_debug_enabled(level), want, "{level:?}");
        }
    }
}
