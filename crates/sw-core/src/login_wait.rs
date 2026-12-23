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

use sw_proto::pycompat::clean_text;
use sw_proto::pyre::{compile, compile_open_ended, PyFlags, PyMatch, PyRegex};

use crate::reprobe::UBOOT_FALLBACK_PROMPTS;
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

/// 一個登入等待的判定。
pub(crate) struct PromptJudge<'a> {
    re: &'a PyRegex,
    step: LoginStep<'a>,
    bootloader: Vec<PyRegex>,
    /// READY 步的 nonce：它出現之後的發布邊界才評估。
    nonce: Option<&'a str>,
    anchor: Option<ReadyAnchor<'a>>,
}

impl<'a> PromptJudge<'a> {
    /// `re` 為 `pattern` 編譯的結果。
    pub(crate) fn new(
        pattern: &str,
        re: &'a PyRegex,
        step: LoginStep<'a>,
        bootloader_prompts: &[String],
        ready: Option<ReadyStep<'a>>,
    ) -> PromptJudge<'a> {
        let prompts: Vec<&str> = if bootloader_prompts.is_empty() {
            UBOOT_FALLBACK_PROMPTS.to_vec()
        } else {
            bootloader_prompts.iter().map(String::as_str).collect()
        };
        PromptJudge {
            re,
            step,
            bootloader: prompts
                .iter()
                .filter_map(|p| compile(p, PyFlags(0)).ok())
                .collect(),
            nonce: ready.map(|r| r.nonce),
            anchor: ready
                .filter(|r| r.default_probe)
                .and_then(|r| ReadyAnchor::new(pattern, re, step.boundary, r.nonce, &prompts)),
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
            .is_some_and(|anchor| anchor.feed(w))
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
        for end in &w.publications {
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
            if self.fresh_state_matches(&state[fresh..])
                && (fresh == 0 || window_matches(self.re, state))
            {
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

    fn fresh_state_matches(&self, text: &str) -> bool {
        self.accepts(&clean_text(text)) || self.accepts(text)
    }

    /// `text` 有命中，且命中的行不在排除清單（R361-5 第 2 項）。
    fn accepts(&self, text: &str) -> bool {
        let mut pos = 0;
        for _ in 0..EXCLUDED_MATCHES_MAX {
            let Some(found) = self.re.search_from(text, pos) else {
                return false;
            };
            let (start, end) = touched_lines(text, found);
            if !text[start..end].split('\n').any(|line| self.excluded(line)) {
                return true;
            }
            if end == text.len() {
                return false;
            }
            pos = text[..=end].chars().count();
        }
        false
    }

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
/// 再補一次。一行長到 n 個位元組，最多評估約 `8 + log(n)/log(9/8)` 次，總長度與 n 成正比，不隨發布次數平方成長。prompt
/// 剛好停在發布結尾的情況由發布邊界即時命中，不靠這裡。
struct ReadyAnchor<'a> {
    nonce: &'a str,
    marker: String,
    prompt: &'a PyRegex,
    /// `prompt` 去掉行尾錨點的版本：在整行裡找出候選前綴的結尾，再以 `prompt` 單獨驗證。
    prompt_open: PyRegex,
    bootloader_open: Vec<PyRegex>,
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
    #[cfg(test)]
    evaluations: Vec<usize>,
}

impl<'a> ReadyAnchor<'a> {
    fn new(
        pattern: &str,
        prompt: &'a PyRegex,
        boundary: u64,
        nonce: &'a str,
        bootloader_prompts: &[&str],
    ) -> Option<ReadyAnchor<'a>> {
        Some(ReadyAnchor {
            nonce,
            marker: format!("__READY__{nonce}\n"),
            prompt,
            prompt_open: compile_open_ended(pattern, PyFlags(0)).ok()?,
            bootloader_open: bootloader_prompts
                .iter()
                .filter_map(|p| compile_open_ended(p, PyFlags(0)).ok())
                .collect(),
            consumed: boundary,
            line: String::new(),
            truncated: false,
            anchored: false,
            next_len: 0,
            evaluated_len: 0,
            #[cfg(test)]
            evaluations: Vec::new(),
        })
    }

    /// 讀入上次之後的新內容；成立時回 `true`。
    fn feed(&mut self, w: &LoginWindow) -> bool {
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
                if self.anchored && !self.truncated && self.line_starts_with_prompt() {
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
            && self.line_starts_with_prompt()
    }

    fn start_line(&mut self, anchored: bool) {
        self.line.clear();
        self.truncated = false;
        self.anchored = anchored;
        self.next_len = 0;
        self.evaluated_len = 0;
    }

    /// 行首有一段前綴，單獨比對時從頭到尾都符合 prompt。整行只做固定次數的 regex 比對。
    ///
    /// 任一前綴命中 bootloader prompt 就整行不採用：寬鬆的 prompt_regex 也接受少了尾端空白的 `=>`，只看命中的那一段會
    /// 漏掉 U-Boot 的 `=> `。
    fn line_starts_with_prompt(&mut self) -> bool {
        self.evaluated_len = self.line.len();
        self.next_len = self.line.len() + self.line.len() / 8 + 1;
        #[cfg(test)]
        self.evaluations.push(self.line.len());
        // 前面補一個換行再比一次：與 `prompt_full_literal_matches` 相同，regex 可能以換行開頭。
        let with_newline = format!("\n{}", clean_text(&self.line).trim_end_matches('\n'));
        let line = &with_newline[1..];
        if line.contains(self.nonce)
            || self.bootloader_open.iter().any(|re| re.search(line).is_some())
        {
            return false;
        }
        for (hay, lead) in [(line, 0), (with_newline.as_str(), 1)] {
            let Some(found) = self.prompt_open.search(hay) else {
                continue;
            };
            if found.start != 0 || found.end <= lead {
                continue;
            }
            let prefix: String = hay.chars().take(found.end).skip(lead).collect();
            if prompt_full_literal_matches(&prefix, self.prompt) {
                return true;
            }
        }
        false
    }
}

/// 絕對字元偏移換算成 `text` 的位元組偏移；偏移遞增時整段文字只走一次。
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

    fn step(boundary: u64, payload: &str) -> LoginStep<'_> {
        LoginStep {
            boundary,
            human_generation: 0,
            payload,
        }
    }

    fn judge(re: &str, step: LoginStep<'_>, w: &LoginWindow) -> Option<LoginMatchRule> {
        let compiled = compile(re, PyFlags(0)).unwrap();
        PromptJudge::new(re, &compiled, step, &[], None).judge(w, &|| false)
    }

    const NONCE: ReadyStep<'static> = ReadyStep {
        nonce: "ab12",
        default_probe: true,
    };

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
            PromptJudge::new(re, &compiled, step(0, "sh"), &[], None)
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
            PromptJudge::new(pattern, &re, step, &[], Some(NONCE)).judge(w, &|| false)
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
        let mut anchor = ReadyAnchor::new(pattern, &re, 0, "ab12", &UBOOT_FALLBACK_PROMPTS).unwrap();
        let mut w = window("__READY__ab12\r\n", &[]);
        assert!(!anchor.feed(&w));
        for piece in line.as_bytes().chunks(chunk) {
            w.text.push_str(std::str::from_utf8(piece).unwrap());
            w.end += piece.len() as u64;
            if anchor.feed(&w) {
                return (anchor.evaluations, true);
            }
        }
        w.expired = true;
        let hit = anchor.feed(&w);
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
            let mut anchor = ReadyAnchor::new(pattern, &re, 0, "ab12", &prompts).unwrap();
            for line in &lines {
                let prefixes: Vec<&str> = (1..=line.len()).map(|n| &line[..n]).collect();
                let want = !prefixes
                    .iter()
                    .any(|p| boot.iter().any(|b| b.search(p).is_some()))
                    && prefixes.iter().any(|p| prompt_full_literal_matches(p, &re));
                anchor.line.clone_from(line);
                assert_eq!(anchor.line_starts_with_prompt(), want, "{pattern} {line:?}");
                hits += usize::from(want);
            }
        }
        assert!(hits > 500, "樣本要有足夠的命中：{hits}");
    }

    #[test]
    fn i361_after_nonce_skips_line_whose_start_left_the_window() {
        // 行首已被視窗修剪掉：不評估，暫存也不超過視窗。下一個 nonce 輸出行之後照常。
        let pattern = r".*[$#] $";
        let re = compile(pattern, PyFlags(0)).unwrap();
        let mut anchor = ReadyAnchor::new(pattern, &re, 0, "ab12", &[]).unwrap();
        assert!(!anchor.feed(&window("__READY__ab12\r\nroot@opi", &[])));
        let mut w = window("i:~", &[]);
        w.base = 23;
        w.end = 26;
        assert!(!anchor.feed(&w));
        assert!(anchor.line.is_empty() && anchor.truncated);
        w.text.push_str("# LOG\r\n");
        w.end += 7;
        assert!(!anchor.feed(&w));
        w.text.push_str("__READY__ab12\r\nroot@opi:~# LOG");
        w.end += 30;
        assert!(anchor.feed(&w));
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
            PromptJudge::new(pattern, &re, step(0, "echo OK_ab12"), &[], Some(ready))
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
        let mut judge = PromptJudge::new(pattern, &re, step(0, ""), &[], None);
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
