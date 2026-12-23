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
use sw_proto::pyre::{compile, PyFlags, PyMatch, PyRegex};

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
/// R361-2：prompt 前綴最多試幾個字元。
const PROMPT_PREFIX_MAX: usize = 256;

/// 一個登入等待的判定。
pub(crate) struct PromptJudge<'a> {
    re: &'a PyRegex,
    step: LoginStep<'a>,
    bootloader: Vec<PyRegex>,
    /// READY 步且為預設 ready probe 時的 nonce（R361-2）。
    ready_nonce: Option<&'a str>,
}

impl<'a> PromptJudge<'a> {
    pub(crate) fn new(
        re: &'a PyRegex,
        step: LoginStep<'a>,
        bootloader_prompts: &[String],
    ) -> PromptJudge<'a> {
        let compiled = |p: &str| compile(p, PyFlags(0)).ok();
        let bootloader = if bootloader_prompts.is_empty() {
            UBOOT_FALLBACK_PROMPTS.iter().filter_map(|p| compiled(p)).collect()
        } else {
            bootloader_prompts.iter().filter_map(|p| compiled(p)).collect()
        };
        PromptJudge {
            re,
            step,
            bootloader,
            ready_nonce: None,
        }
    }

    pub(crate) fn with_ready_nonce(self, ready_nonce: Option<&'a str>) -> PromptJudge<'a> {
        PromptJudge { ready_nonce, ..self }
    }

    /// 依序比目前視窗、發布邊界與 nonce 輸出行之後的前綴；回傳命中的規則。
    pub(crate) fn judge(&self, w: &LoginWindow) -> Option<LoginMatchRule> {
        if window_matches(self.re, &w.text) {
            return Some(LoginMatchRule::Window);
        }
        if self.boundary_matches(w) {
            return Some(LoginMatchRule::Boundary);
        }
        if self.after_nonce_matches(w) {
            return Some(LoginMatchRule::AfterNonce);
        }
        None
    }

    /// R361-2：本步邊界之後有一個完整行恰好等於 `__READY__<nonce>`（命令真的執行過；回顯行前面一定帶 `echo `），
    /// 且緊接的下一行以 prompt 開頭。本步期間有 human TX 時不適用。
    fn after_nonce_matches(&self, w: &LoginWindow) -> bool {
        let Some(nonce) = self.ready_nonce else {
            return false;
        };
        if self.step.human_tx_since_start(w) {
            return false;
        }
        let mut text = &w.text[CharCursor::new(w).byte_at(self.step.boundary)..];
        if w.base > self.step.boundary {
            // 視窗已修剪到本步邊界之後：第一行不完整，可能是被切掉 `echo ` 的回顯行。
            text = text.split_once('\n').map_or("", |(_, rest)| rest);
        }
        let marker = format!("__READY__{nonce}\n");
        let cleaned = clean_text(text);
        let mut lines = cleaned.split_inclusive('\n').peekable();
        while let Some(line) = lines.next() {
            if line == marker
                && lines
                    .peek()
                    .is_some_and(|next| self.starts_with_prompt(next.trim_end_matches('\n'), nonce))
            {
                return true;
            }
        }
        false
    }

    /// 行首有一段前綴，單獨比對時從頭到尾都符合 prompt。任一前綴命中 bootloader prompt 就整行不採用：寬鬆的
    /// prompt_regex 也接受少了尾端空白的 `=>`，只看命中的那一段會漏掉 U-Boot 的 `=> `。
    fn starts_with_prompt(&self, line: &str, nonce: &str) -> bool {
        if line.contains(nonce) {
            return false;
        }
        let mut found = false;
        for (at, ch) in line.char_indices().take(PROMPT_PREFIX_MAX) {
            let prefix = &line[..at + ch.len_utf8()];
            if self.bootloader.iter().any(|re| re.search(prefix).is_some()) {
                return false;
            }
            found = found || prompt_full_literal_matches(prefix, self.re);
        }
        found
    }

    /// R361-1：逐一評估尚未看過的發布邊界。
    fn boundary_matches(&self, w: &LoginWindow) -> bool {
        let mut cursor = CharCursor::new(w);
        let Some(fresh) = self.fresh_start(w, &mut cursor) else {
            return false;
        };
        for end in &w.publications {
            let end = cursor.byte_at(*end);
            // 等於整個視窗的狀態就是目前視窗，已由 BC-26 的比對判過。
            if end <= fresh || end == w.text.len() {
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
        let re = compile(re, PyFlags(0)).unwrap();
        PromptJudge::new(&re, step, &[]).judge(w)
    }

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
            let re = compile(re, PyFlags(0)).unwrap();
            PromptJudge::new(&re, step(0, "sh"), &[]).boundary_matches(&window(text, ends))
        };
        assert!(!judge_only_boundary(&text, &[end]));
        let text = format!("{echo}\r\nroot@t:~# x");
        assert!(judge_only_boundary(&text, &[end, end + 12]));
    }

    #[test]
    fn i361_after_nonce_requires_complete_exact_line_from_step_start() {
        let re = compile(r"(?m)^root@t:~# $", PyFlags(0)).unwrap();
        let hit = |w: &LoginWindow, boundary: u64| {
            PromptJudge::new(&re, step(boundary, "echo __READY__ab12"), &[])
                .with_ready_nonce(Some("ab12"))
                .judge(w)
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
        assert!(!hit(&trimmed, 0));
        assert!(hit(&trimmed, 5));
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
