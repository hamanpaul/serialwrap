//! P5-T13：boot quiet gate 與 Ready Reconfirm 期限（05 §7；對照 `session_manager.py` 的
//! `SessionRuntime.arm_boot_quiet`／`clear_boot_quiet`／`confirm_ready`／`expire_ready_reconfirm`
//! 與 `_update_boot_quiet_locked`）。
//!
//! 本模組為純狀態（sans-IO）；fence 的 `quiet_active`／`reconfirm_pending` 由 `SessionCore` 在同一次
//! `Fence::with` 內同步。`valid_completion_regex` 為 P3 已交付的 `sw_proto::pyre` 函式，此處只重新匯出。

use std::sync::LazyLock;

use sw_proto::config_types::SessionProfile;
use sw_proto::pycompat::{py_round, py_strip, shlex_split, shlex_split_punctuation, splitlines};
use sw_proto::pypath::{PathFlavor, basename};
use sw_proto::pyre::{PyFlags, PyRegex, SharedRegex, compile};

use sw_proto::pydict;
use sw_proto::pyjson::{PyDict, PyValue};

use crate::Mono;
use crate::template_patterns::TemplatePatterns;

pub use sw_proto::pyre::valid_completion_regex;

/// 開機 banner 特徵（05 §7，逐字）。
pub const BOOT_BANNER_PATTERNS: [&str; 3] =
    ["U-Boot", "Hit any key to stop autoboot", "CFE version "];

/// `BOOT_QUIET_WINDOW_S`（180 s）。
const BOOT_QUIET_WINDOW_NS: Mono = 180_000_000_000;
/// `READY_RECONFIRM_MAX_S`（＝quiet 180 s＋120 s）。
const READY_RECONFIRM_MAX_NS: Mono = 300_000_000_000;
/// `READY_RECONFIRM_MAX_ATTEMPTS`。
pub const READY_RECONFIRM_MAX_ATTEMPTS: u32 = 5;
/// `BOOT_EVIDENCE_GRACE_S`（60 s）換算 ns。
const BOOT_EVIDENCE_GRACE_NS: Mono = (sw_proto::constants::BOOT_EVIDENCE_GRACE_S * 1e9) as Mono;
/// `BOOT_BANNER_TAIL_CHARS`。
const BOOT_BANNER_TAIL_CHARS: usize = 256;
/// 最長 banner 字樣的長度減 1：尾段本身不含 banner，跨到新內容的字樣最多從這麼前面開始。
const BOOT_BANNER_OVERLAP: usize = {
    let (mut longest, mut i) = (0, 0);
    while i < BOOT_BANNER_PATTERNS.len() {
        if BOOT_BANNER_PATTERNS[i].len() > longest {
            longest = BOOT_BANNER_PATTERNS[i].len();
        }
        i += 1;
    }
    longest - 1
};

/// boot quiet 與 Ready Reconfirm 的狀態（05 §7）。`0` 表示未設定（Python 以 `0.0` 表示）。
#[derive(Default, Debug, Clone)]
pub struct QuietState {
    pub boot_quiet_until: Mono,
    pub boot_banner_tail: String,
    pub pending: bool,
    pub deadline: Mono,
    pub attempts: u32,
    pub failed: bool,
    /// 非同步 reboot 後確認 probe 等待 boot banner 的 transient deadline（`boot_evidence_wait_until`，
    /// `session_manager.py:591`）；不持久化、不進 `state.json`。
    pub boot_evidence_wait_until: Mono,
}

/// `on_rx_text` 的狀態轉移結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuietTransition {
    Armed,
    Cleared,
    None,
}

fn last_chars(text: &str, n: usize) -> &str {
    if text.len() <= n {
        return text;
    }
    if text.is_ascii() {
        return &text[text.len() - n..];
    }
    let count = text.chars().count();
    if count <= n {
        return text;
    }
    let skip = count - n;
    let index = text.char_indices().nth(skip).map_or(text.len(), |(i, _)| i);
    &text[index..]
}

impl QuietState {
    /// until = now+180 s；tail=""；未 pending → pending、deadline=now+300 s、attempts=0、failed=false。
    /// 重臂不延長 reconfirm 期限（#162）。
    pub fn arm(&mut self, now: Mono) {
        self.boot_quiet_until = now.saturating_add(BOOT_QUIET_WINDOW_NS);
        self.boot_banner_tail.clear();
        if !self.pending {
            self.pending = true;
            self.deadline = now.saturating_add(READY_RECONFIRM_MAX_NS);
            self.attempts = 0;
            self.failed = false;
        }
    }

    /// 只清 until／tail（不清 reconfirm pending，#162）。
    pub fn clear_quiet(&mut self) {
        self.boot_quiet_until = 0;
        self.boot_banner_tail.clear();
    }

    /// Ready 再確認成功：清除 pending、deadline、attempts、failed、quiet 與證據等待（`confirm_ready`）。
    pub fn confirm_ready(&mut self) {
        self.clear_quiet();
        self.boot_evidence_wait_until = 0;
        self.pending = false;
        self.deadline = 0;
        self.attempts = 0;
        self.failed = false;
    }

    /// 期限／次數檢查（`expire_ready_reconfirm`）；`force` 表示不依時間、直接判定耗盡。回傳本次是否翻轉。
    /// 只有真正翻入 failed 終態才清證據等待（`session_manager.py:759`）；未翻轉時不動。
    pub fn expire(&mut self, now: Mono, force: bool) -> bool {
        if !self.pending {
            return false;
        }
        if !force {
            let deadline_hit = self.deadline > 0 && now >= self.deadline;
            let attempts_hit = self.attempts >= READY_RECONFIRM_MAX_ATTEMPTS;
            if !deadline_hit && !attempts_hit {
                return false;
            }
        }
        self.pending = false;
        self.failed = true;
        self.boot_evidence_wait_until = 0;
        true
    }

    /// issue 325（BC-38 R7）：boot_interrupt lease 結束後重新起算 READY 再確認的期限。lease 期間呼叫端不做非強制的
    /// [`QuietState::expire`]（期限暫停）；結束時期限至少延到「quiet 結束（仍在 quiet 中時）或現在」之後 120 秒，即
    /// `READY_RECONFIRM_MAX_S` 扣掉 quiet 窗的部分，與 reboot 恢復在 lease 結束後以 hard timeout 重新起算一致。未 pending
    /// 時不動；不延長已在更晚的期限、不動 attempts。
    pub fn restart_reconfirm_deadline(&mut self, now: Mono) {
        if !self.pending {
            return;
        }
        let base = if self.quiet_active(now) {
            self.boot_quiet_until
        } else {
            now
        };
        let restarted = base.saturating_add(READY_RECONFIRM_MAX_NS - BOOT_QUIET_WINDOW_NS);
        self.deadline = self.deadline.max(restarted);
    }

    /// quiet 視窗仍有效（`now < boot_quiet_until`）。
    pub fn quiet_active(&self, now: Mono) -> bool {
        self.boot_quiet_until > 0 && now < self.boot_quiet_until
    }

    /// quiet 剩餘秒數（`py_round(…, 1)`）；未 armed 或已到期為 None。
    pub fn remaining_s(&self, now: Mono) -> Option<f64> {
        self.quiet_active(now).then(|| {
            py_round(
                (self.boot_quiet_until - now) as f64 / 1_000_000_000.0,
                1,
            )
        })
    }

    /// Ready Reconfirm 剩餘秒數（`py_round(max(…, 0), 1)`）；未 pending 為 None。
    pub fn reconfirm_remaining_s(&self, now: Mono) -> Option<f64> {
        if !self.pending || self.deadline == 0 {
            return None;
        }
        Some(py_round(
            self.deadline.saturating_sub(now) as f64 / 1_000_000_000.0,
            1,
        ))
    }

    /// 非同步 reboot 後暫緩 nonce 確認，直到 banner 或寬限到期（`begin_boot_evidence_wait`）。
    /// 只設等待欄位：不 arm quiet、不動 pending／deadline／attempts（寬限不延長 300 s 期限）。
    pub fn begin_boot_evidence_wait(&mut self, now: Mono) {
        self.boot_evidence_wait_until = now.saturating_add(BOOT_EVIDENCE_GRACE_NS);
    }

    /// RX 看見 boot banner，解除非同步 reboot 的證據等待（`note_boot_evidence`）。
    pub fn note_boot_evidence(&mut self) {
        self.boot_evidence_wait_until = 0;
    }

    /// 證據等待仍有效（`now < boot_evidence_wait_until`；0＝未設定）。
    pub fn boot_evidence_wait_active(&self, now: Mono) -> bool {
        self.boot_evidence_wait_until > 0 && now < self.boot_evidence_wait_until
    }

    /// public `boot_evidence_wait_remaining_s`：有效時 `round(until - now, 1)`，否則 None（`session_manager.py:898-902`）。
    pub fn boot_evidence_wait_remaining_s(&self, now: Mono) -> Option<f64> {
        self.boot_evidence_wait_active(now).then(|| {
            py_round(
                (self.boot_evidence_wait_until - now) as f64 / 1_000_000_000.0,
                1,
            )
        })
    }

    /// RX 文字（已 `clean_text`）進入 quiet 判定（05 §7 arm／clear 點；`_update_boot_quiet_locked`）。
    /// passthrough session 不得呼叫（SC-35），由呼叫端過濾。
    ///
    /// 樣式由 [`TemplatePatterns::for_template`] 查得；熱路徑（每塊 RX）改用 [`QuietState::on_rx_text_with`]，
    /// 傳入與 profile 一起保存的已編譯樣式（計畫 C2）。
    pub fn on_rx_text(
        &mut self,
        chunk: &str,
        profile: &SessionProfile,
        now: Mono,
    ) -> QuietTransition {
        let patterns = TemplatePatterns::for_template(&profile.template);
        self.on_rx_text_with(chunk, profile, &patterns, now)
    }

    /// 同 [`QuietState::on_rx_text`]，使用 `profile` 已編譯的樣式；每塊 RX 不重新編譯（裁決 v053 C2 第 2 點）。
    pub fn on_rx_text_with(
        &mut self,
        chunk: &str,
        profile: &SessionProfile,
        patterns: &TemplatePatterns,
        now: Mono,
    ) -> QuietTransition {
        // `_update_boot_quiet_locked`：passthrough 一律不 arm、不維護 tail（SC-35）。
        if profile.template.platform == "passthrough" {
            return QuietTransition::None;
        }
        let window = window_with(&self.boot_banner_tail, chunk);
        let transition = self.judge_window(&window, chunk.len(), patterns);
        match transition {
            QuietTransition::Armed => {
                // `_update_boot_quiet_locked`（`session_manager.py:4560-4564`）：banner 即開機證據，先解除
                // 非同步 reboot 的證據等待，再照舊重臂 quiet（`arm` 本身不清等待、不延長 reconfirm deadline）。
                self.note_boot_evidence();
                self.arm(now);
            }
            QuietTransition::Cleared => self.clear_quiet(),
            QuietTransition::None => {
                self.boot_banner_tail.clear();
                self.boot_banner_tail.push_str(last_chars(&window, BOOT_BANNER_TAIL_CHARS));
            }
        }
        transition
    }

    /// 只複製 [`QuietState::would_transition`] 與 [`QuietState::judgement_tail`] 用到的欄位，沿用既有緩衝。
    pub(crate) fn copy_judgement_from(&mut self, other: &QuietState) {
        self.boot_quiet_until = other.boot_quiet_until;
        self.boot_banner_tail.clone_from(&other.boot_banner_tail);
    }

    /// C9：預判的起點；之後每段以 [`QuietState::would_transition`] 往前推進。
    pub(crate) fn judgement_tail(&self) -> String {
        self.boot_banner_tail.clone()
    }

    /// 這塊 RX（已 `clean_text`）接在 `tail` 之後交給 [`QuietState::on_rx_text_with`] 是否會改變判定；不改狀態，不改變
    /// 判定時把 `tail` 推進到這塊之後（C9 合併發布前的內容檢查，每次讀取各呼叫一次）。
    pub(crate) fn would_transition(
        &self,
        tail: &mut String,
        chunk: &str,
        patterns: &TemplatePatterns,
    ) -> bool {
        // 與 actor 相同：清理後沒有內容的一塊不進入判定。
        if chunk.is_empty() {
            return false;
        }
        let window = window_with(tail, chunk);
        if self.judge_window(&window, chunk.len(), patterns) != QuietTransition::None {
            return true;
        }
        tail.clear();
        tail.push_str(last_chars(&window, BOOT_BANNER_TAIL_CHARS));
        false
    }

    /// `window` 為先前尾段加上新內容（後 `added` bytes）；只判定、不改狀態。
    ///
    /// 尾段一定不含 banner：只有判定為 [`QuietTransition::None`] 的視窗會留下尾段，arm 與 clear 都會清空。因此只要搜尋
    /// 新內容與它前面的 [`BOOT_BANNER_OVERLAP`] bytes，結果與搜尋整個視窗相同。
    fn judge_window(&self, window: &str, added: usize, patterns: &TemplatePatterns) -> QuietTransition {
        let mut from = (window.len() - added).saturating_sub(BOOT_BANNER_OVERLAP);
        while !window.is_char_boundary(from) {
            from -= 1;
        }
        if detect_boot_banner(&window[from..]) {
            return QuietTransition::Armed;
        }
        if self.boot_quiet_until == 0 {
            return QuietTransition::None;
        }
        let tail = last_chars(window, BOOT_BANNER_TAIL_CHARS);
        if matches_any_bootloader_regex(tail, &patterns.bootloader).is_some() {
            return QuietTransition::None;
        }
        // #234 `boot_done_regex`：profile 宣告的開機完成訊號（如 askconsole「Please press Enter to activate this
        // console」）與 login／prompt 同列判定；無效 regex 照 Python `except re.error: continue` 略過。只清 quiet，
        // `pending`（ready_reconfirm）仍由 nonce probe 確認點清除。
        for pattern in [&patterns.login, &patterns.prompt, &patterns.boot_done] {
            if pattern.pattern().is_empty() {
                continue;
            }
            if pattern.search_ok(tail) == Some(true) {
                return QuietTransition::Cleared;
            }
        }
        QuietTransition::None
    }
}

/// issue 468（BC-55）：目前這筆前景命令送出之後，板子重開並開機完成的證據。
///
/// 先看到開機 banner，之後看到 `login_regex` 或 `boot_done_regex`，兩者都有才算。只有 banner 不算：命令自己的輸出
/// （`strings`、`fw_printenv`）也可能含 `U-Boot`。符合 `prompt_regex` 也不算：那由命令自己的完成判定處理。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RebootEvidence {
    /// banner 之後的文字尾段；`None`＝還沒看到 banner。
    after_banner: Option<String>,
    booted: bool,
}

impl RebootEvidence {
    /// 前景命令開始，或證據已經用掉。
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn booted(&self) -> bool {
        self.booted
    }

    /// 每塊 RX（已 `clean_text`）呼叫一次；`transition` 為同一塊 RX 的 [`QuietState::on_rx_text_with`] 結果。再次看到
    /// banner 即重新取得證據。
    pub fn on_rx(&mut self, chunk: &str, transition: &QuietTransition, patterns: &TemplatePatterns) {
        if *transition == QuietTransition::Armed {
            self.after_banner = Some(String::new());
            self.booted = false;
            return;
        }
        let Some(tail) = self.after_banner.as_mut().filter(|_| !self.booted) else {
            return;
        };
        let window = window_with(tail, chunk);
        self.booted = [&patterns.login, &patterns.boot_done]
            .into_iter()
            .any(|pattern| !pattern.pattern().is_empty() && pattern.search_ok(&window) == Some(true));
        tail.clear();
        tail.push_str(last_chars(&window, BOOT_BANNER_TAIL_CHARS));
    }
}

/// 先前的尾段加上新內容。
fn window_with(tail: &str, chunk: &str) -> String {
    let tail = last_chars(tail, BOOT_BANNER_TAIL_CHARS);
    let mut window = String::with_capacity(tail.len() + chunk.len());
    window.push_str(tail);
    window.push_str(chunk);
    window
}

/// `rx_tail` 最後一個非空白行是否命中任一 bootloader regex（`_matches_any_bootloader_prompt`）。
/// 回傳第一個命中的 pattern；不合法的 regex 照 Python 靜默略過（#93）。
///
/// 每次呼叫都會編譯 `patterns`；session 的樣式改用 [`matches_any_bootloader_regex`] 傳入已編譯的版本。
pub fn matches_any_bootloader_prompt(rx_tail: &str, patterns: &[String]) -> Option<String> {
    let compiled: Vec<SharedRegex> = patterns.iter().map(SharedRegex::from).collect();
    matches_any_bootloader_regex(rx_tail, &compiled)
}

/// 同 [`matches_any_bootloader_prompt`]，`patterns` 為已編譯的樣式（計畫 C2）。
pub fn matches_any_bootloader_regex(rx_tail: &str, patterns: &[SharedRegex]) -> Option<String> {
    if rx_tail.is_empty() || patterns.is_empty() {
        return None;
    }
    let last_line = splitlines(rx_tail)
        .into_iter()
        .rev()
        .find(|line| !py_strip(line).is_empty())?;
    patterns
        .iter()
        .find(|pattern| pattern.search_ok(last_line) == Some(true))
        .map(|pattern| pattern.pattern().to_string())
}

/// issue 326（BC-37）：「bootloader 尾行」的唯一判斷，登入狀態機各步、動態偵測、自動重探、READY 再確認、recover
/// 與 self-test 的分類共用。`rx_tail` 為原始 RX 尾段（本函式先 `clean_text`）；`patterns` 為 profile 的
/// `bootloader_prompts`，未設定時為 `UBOOT_FALLBACK_PROMPTS`（呼叫端以 `TemplatePatterns::bootloader_or_fallback` 取得）。
///
/// 目前視窗最後一個非空行命中任一樣式即回傳該樣式。視窗以還沒換行的半行結尾、且該行沒有結尾空白時（例如 `=>` 已到、
/// 尾端空白還沒到），另以補上一個空白的行比對：寬鬆的 prompt_regex 也接受 `=>`，不補這一格時半行會被當成 shell prompt。
/// 沒有 bootloader 輸出的視窗只多一次 `clean_text` 與逐一比對，結果不變。
pub fn bootloader_tail(rx_tail: &str, patterns: &[SharedRegex]) -> Option<String> {
    if rx_tail.is_empty() || patterns.is_empty() {
        return None;
    }
    let tail = sw_proto::pycompat::clean_text(rx_tail);
    if let Some(matched) = matches_any_bootloader_regex(&tail, patterns) {
        return Some(matched);
    }
    let last = *splitlines(&tail).last()?;
    let half_line = !py_strip(last).is_empty()
        && tail.ends_with(last)
        && !last.ends_with(|c: char| c.is_whitespace());
    if !half_line {
        return None;
    }
    matches_any_bootloader_regex(&format!("{last} "), patterns)
}

/// bootloader 命令回顯判斷只看行首的這麼多字元（出貨與常見的 bootloader prompt 都在 16 個字元內）。
const BOOTLOADER_PROMPT_PREFIX_MAX: usize = 64;

/// issue 326（BC-37 U7 改版 L3「不算證據」、L5）：`line` 以 bootloader prompt 開頭、之後接著命令回顯或打到一半的輸入
/// （`=> nand erase`、`=> echo root@x #`）——行首到某個空白（含）為止的前綴命中 bootloader 樣式。只用於解除證據與手動
/// 確認的「像 prompt」，不改變「bootloader 尾行」的定義（prompt 之後接 log 的尾行照舊不是 bootloader 尾行）。
fn bootloader_command_echo(line: &str, patterns: &[SharedRegex]) -> bool {
    line.char_indices()
        .take(BOOTLOADER_PROMPT_PREFIX_MAX)
        .filter(|(_, c)| c.is_whitespace())
        .any(|(index, c)| {
            let prefix = &line[..index + c.len_utf8()];
            patterns
                .iter()
                .any(|pattern| pattern.search_ok(prefix) == Some(true))
        })
}

/// issue 326（BC-37 U7 改版 L3）：鎖定期間「已離開 bootloader」的正面證據種類。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootloaderExit {
    /// (a) 行首（可先有 kernel 時間戳）的 `Starting kernel`、`Linux version` 接數字、`Booting Linux on`，或整行以 kernel
    /// 時間戳 `[ 秒.六位小數]` 開頭。
    KernelMessage,
    /// (b) 尾行符合 `login_regex`。
    LoginPrompt,
    /// (b) 尾行符合 `boot_done` 樣式。
    BootDone,
    /// (c) 尾行符合 `prompt_regex` 且含 `名稱@名稱`。
    UserAtHostPrompt,
}

impl BootloaderExit {
    pub fn as_str(self) -> &'static str {
        match self {
            BootloaderExit::KernelMessage => "kernel_message",
            BootloaderExit::LoginPrompt => "login_prompt",
            BootloaderExit::BootDone => "boot_done",
            BootloaderExit::UserAtHostPrompt => "user_at_host_prompt",
        }
    }
}

/// L3 (a) 的 kernel 開機訊息（行首；`(?m)` 讓多行文字逐行比對，行程內編譯一次）。
static KERNEL_MESSAGE: LazyLock<Option<PyRegex>> = LazyLock::new(|| {
    compile(
        r"(?m)^(?:\[\s*\d+\.\d{6}\]|(?:\[\s*\d+\.\d{6}\]\s*)?(?:Starting kernel|Linux version \d|Booting Linux on))",
        PyFlags(0),
    )
    .ok()
});

/// 最後一個非空行（`clean_text` 之後）。
fn last_nonempty_line(cleaned: &str) -> Option<&str> {
    splitlines(cleaned)
        .into_iter()
        .rev()
        .find(|line| !py_strip(line).is_empty())
}

/// `名稱@名稱`：`@` 兩側各至少一個英數字、`_`、`-` 或 `.`。
fn has_user_at_host(line: &str) -> bool {
    let name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
    line.match_indices('@').any(|(index, _)| {
        line[..index].chars().next_back().is_some_and(name)
            && line[index + 1..].chars().next().is_some_and(name)
    })
}

fn tail_matches(pattern: &SharedRegex, line: &str) -> bool {
    !pattern.pattern().is_empty() && pattern.search_ok(line) == Some(true)
}

/// issue 326（BC-37 U7 改版 L3）：鎖定期間的解除判斷（純函式，只在鎖定期間計算）。
///
/// `text` 為鎖定之後尚未判定過的 RX 文字：自上一塊 RX 結束時最後一行（可能是還沒換行的半行）的起點到視窗結尾，因此
/// 被切成多塊 RX 的一行在後一塊到達時以完整的一行判斷；鎖定之前的歷史行不在其中。`patterns` 為 profile 的樣式，
/// bootloader 樣式缺配置時呼叫端以 `bootloader_or_fallback` 補上。
///
/// - (a) 任一行行首的 kernel 開機訊息；
/// - (b) 尾行符合 `login_regex` 或 `boot_done`；
/// - (c) 尾行符合 `prompt_regex` 且含 `名稱@名稱`。
///
/// 三者都先要求尾行不是 bootloader 尾行（[`bootloader_tail`]），也不是 bootloader prompt 之後的命令回顯：尾行如此表示
/// 板子此刻仍在 bootloader，同一段文字裡較早的 kernel 訊息（U-Boot 的 `echo` 印出的、開到一半又重開機的）不採用——
/// 等同 (a) 解除之後 L4 在同一塊 RX 內立即再鎖定，但 `last_error` 不在兩個值之間來回（L2）。命令回顯也排除，是因為
/// 負載高時 human 的第一個按鍵可能已在視窗內（尾行 `=> n`），L4 的「bootloader 尾行」接不住。banner、autoboot 倒數、
/// prompt 重畫、命令回顯／輸出／進度，以及只以 `#`、`$`、`>` 結尾而沒有 `名稱@名稱` 的尾行都不是證據。
pub fn bootloader_exit_evidence(
    text: &str,
    patterns: &TemplatePatterns,
    bootloader: &[SharedRegex],
) -> Option<BootloaderExit> {
    if py_strip(text).is_empty() {
        return None;
    }
    let cleaned = sw_proto::pycompat::clean_text(text);
    let last = last_nonempty_line(&cleaned)?;
    if bootloader_tail(text, bootloader).is_some() || bootloader_command_echo(last, bootloader) {
        return None;
    }
    if KERNEL_MESSAGE
        .as_ref()
        .is_some_and(|re| re.search(&cleaned).is_some())
    {
        return Some(BootloaderExit::KernelMessage);
    }
    if tail_matches(&patterns.login, last) {
        return Some(BootloaderExit::LoginPrompt);
    }
    if tail_matches(&patterns.boot_done, last) {
        return Some(BootloaderExit::BootDone);
    }
    if tail_matches(&patterns.prompt, last) && has_user_at_host(last) {
        return Some(BootloaderExit::UserAtHostPrompt);
    }
    None
}

/// issue 326（BC-37 U7 改版 L5）：鎖定中的手動確認（`session recover` 不帶 `--force`、`session attach`）只在尾行像
/// prompt 時送出：最後一個非空行符合 `prompt_regex`、`login_regex` 或 `boot_done`，且不是 bootloader 尾行、也不是
/// bootloader prompt 之後的命令回顯（寬鬆的 prompt_regex 會接受 `=> echo x #` 這種打到一半的命令）。
pub fn prompt_like_tail(
    rx_tail: &str,
    patterns: &TemplatePatterns,
    bootloader: &[SharedRegex],
) -> bool {
    if bootloader_tail(rx_tail, bootloader).is_some() {
        return false;
    }
    let cleaned = sw_proto::pycompat::clean_text(rx_tail);
    let Some(last) = last_nonempty_line(&cleaned) else {
        return false;
    };
    if bootloader_command_echo(last, bootloader) {
        return false;
    }
    [&patterns.prompt, &patterns.login, &patterns.boot_done]
        .into_iter()
        .any(|pattern| tail_matches(pattern, last))
}

/// 文字是否含開機 banner（大小寫敏感 substring；跨 chunk 以呼叫端的 tail 組合後判定）。
pub fn detect_boot_banner(text: &str) -> bool {
    !text.is_empty() && BOOT_BANNER_PATTERNS.iter().any(|p| text.contains(p))
}

/// `_is_reboot_command` 的 sysrq 規則（固定樣式，行程內編譯一次；計畫 C2）。
static SYSRQ: LazyLock<Option<PyRegex>> = LazyLock::new(|| {
    compile(
        r#"\A(?:\s*echo\s+(?:b|'b'|"b")\s*>\s*/proc/sysrq-trigger\s*)\Z"#,
        PyFlags(0),
    )
    .ok()
});

/// 05 §5.2 step 2：命令是否為重開機類（`_is_reboot_command` 逐規則）。
pub fn is_reboot_command(cmd: &str) -> bool {
    if SYSRQ.as_ref().is_some_and(|re| re.search(cmd).is_some()) {
        return true;
    }
    let Ok(tokens) = shlex_split(cmd) else {
        return false;
    };
    let Some(first) = tokens.first() else {
        return false;
    };
    let base = basename(PathFlavor::Posix, first);
    if base == "reboot" {
        return true;
    }
    if base == "systemctl" && tokens.get(1).is_some_and(|t| t == "reboot") {
        return true;
    }
    if base != "shutdown" {
        return false;
    }
    tokens[1..]
        .iter()
        .any(|t| t == "-r" || t == "--reboot" || t.starts_with("-r"))
}

/// 找出未帶旗標的串接命令中第一個 reboot 區段，僅用於非致命 RPC 提示。
pub fn find_chained_reboot_segment(command: &str) -> Option<String> {
    if is_reboot_command(command) {
        return None;
    }
    let tokens = shlex_split_punctuation(command).ok()?;
    let mut segments: Vec<Vec<String>> = vec![Vec::new()];
    for token in tokens {
        if matches!(token.as_str(), "&&" | "||" | ";" | "&") {
            segments.push(Vec::new());
        } else if let Some(segment) = segments.last_mut() {
            segment.push(token);
        }
    }
    segments.into_iter().skip(1).find_map(|segment| {
        if segment.is_empty() {
            return None;
        }
        let text = segment.join(" ");
        is_reboot_command(&text).then_some(text)
    })
}

// ── P7 Task 0（08-slice23-login-events.md）凍結的新增公開項；本體由標示的 Task 實作 ──

/// `quiet_active && console_unlock_env.is_none()`（`session_manager.py:1193`）；passthrough 恆 false（SC-35）。
pub fn boot_quiet_blocks_probe(q: &QuietState, sp: &SessionProfile, now: Mono) -> bool {
    let t = &sp.template;
    t.platform != "passthrough"
        && q.quiet_active(now)
        && !t
            .console_unlock_env
            .as_deref()
            .is_some_and(|v| !v.is_empty())
}

/// `_probe_existing_bridge` 的單點 gate（`session_manager.py:4746`）：
/// `_boot_quiet_blocks_probe(current) or current.boot_evidence_wait_active()`。
///
/// 非 passthrough 時採「證據等待有效 OR 原 quiet 條件」；`console_unlock_env` 只豁免原 quiet，不豁免等待；
/// passthrough 恆 false（SC-35，不送 probe 也不另設 gate）。`boot_quiet_blocks_probe` 維持 Python
/// `_boot_quiet_blocks_probe`（`:1888-1890`）的只看 quiet 語意：其餘呼叫點（reprobe 的 `ready_reconfirm`、
/// fence 豁免旗標、attach plan、reboot recovery）在 Python 都不看等待，不得改用本函式。
pub fn existing_bridge_probe_blocked(q: &QuietState, sp: &SessionProfile, now: Mono) -> bool {
    sp.template.platform != "passthrough"
        && (q.boot_evidence_wait_active(now) || boot_quiet_blocks_probe(q, sp, now))
}

impl QuietState {
    /// 先 `expire(now, false)`，再 `quiet_active || pending`（`SessionRuntime.agent_gate_active`；passthrough 由呼叫端排除）。
    pub fn agent_gate_active(&mut self, now: Mono) -> bool {
        self.expire(now, false);
        self.quiet_active(now) || self.pending
    }
}

/// `READY_RECONFIRM_RETRY_S`：pending-only 時的 `retry_after_s`。
const READY_RECONFIRM_RETRY_S: f64 = 5.0;
const QUIET_ACTIVE_HINT: &str =
    "boot quiet window 進行中（疑似板卡自發重開機）；等 session 重新確認 READY 後重送";
const PENDING_ONLY_HINT: &str =
    "boot quiet window 已結束但 READY 尚未重新確認；等 daemon 重新確認 READY 後重送";

/// `session.get(k)` 的 Python truthiness（缺鍵為 None）。
fn truthy(v: Option<&PyValue>) -> bool {
    v.is_some_and(sw_proto::pycompat::py_truthy)
}

/// `service._resolve_session_id` 的 gate 段（只對非 trusted human 的呼叫端；RPC 的 `human:` source 一律視同 agent，DF-02）。
/// 鍵序依 Python dict 字面量；`session` 為傳入的 public session 原樣。
pub fn submit_gate_reject(public_session: &PyDict, _source: &str) -> Option<PyDict> {
    if public_session.get("platform").and_then(PyValue::as_str) == Some("passthrough") {
        return None;
    }
    let session = PyValue::Dict(public_session.clone());
    if truthy(public_session.get("ready_reconfirm_failed")) {
        return Some(pydict! {
            "ok" => false,
            "error_code" => "READY_UNCONFIRMED",
            "hint" => READY_UNCONFIRMED_HINT,
            "recommended_action" => "self_test",
            "session" => session
        });
    }
    match public_session.get("boot_quiet_remaining_s") {
        Some(PyValue::Null) | None => {}
        Some(remaining) => {
            return Some(pydict! {
                "ok" => false,
                "error_code" => "AUTOBOOT_QUIET",
                "retry_after_s" => remaining.clone(),
                "hint" => QUIET_ACTIVE_HINT,
                "session" => session
            });
        }
    }
    if truthy(public_session.get("ready_reconfirm_pending")) {
        return Some(pydict! {
            "ok" => false,
            "error_code" => "AUTOBOOT_QUIET",
            "retry_after_s" => READY_RECONFIRM_RETRY_S,
            "hint" => PENDING_ONLY_HINT,
            "session" => session
        });
    }
    None
}

/// `_agent_gate_reject_locked`＋SC-03（execute 層；passthrough 由呼叫端排除）：先落有界化終態，再判 gate。
pub fn execute_gate_reject(q: &mut QuietState, com: &str, now: Mono) -> Option<PyDict> {
    q.expire(now, false);
    execute_gate_reject_without_expiry(q, com, now)
}

/// 同 [`execute_gate_reject`]，但不先落 READY 再確認的有界化終態（不呼叫 [`QuietState::expire`]）。issue 325（BC-38
/// R7）：boot_interrupt lease 期間 READY 再確認的期限暫停，execute 層的 gate 只依目前狀態判定。
pub fn execute_gate_reject_without_expiry(q: &QuietState, com: &str, now: Mono) -> Option<PyDict> {
    if q.failed {
        return Some(pydict! {
            "ok" => false,
            "error_code" => "READY_UNCONFIRMED",
            "selector" => com,
            "hint" => READY_UNCONFIRMED_HINT,
            "recommended_action" => "self_test"
        });
    }
    if q.quiet_active(now) || q.pending {
        let retry_after_s = if q.quiet_active(now) {
            py_round(
                q.boot_quiet_until.saturating_sub(now) as f64 / 1_000_000_000.0,
                1,
            )
        } else {
            READY_RECONFIRM_RETRY_S
        };
        return Some(pydict! {
            "ok" => false,
            "error_code" => "AUTOBOOT_QUIET",
            "selector" => com,
            "retry_after_s" => retry_after_s
        });
    }
    None
}

/// READY 確認逾 300 s／5 次的提示文字（字面量；測試另以常數值核對 300／5）。
pub const READY_UNCONFIRMED_HINT: &str = concat!(
    "READY 已逾 300s／5 次未能經 nonce probe 再確認（可能卡在 bootloader）；",
    "請 session self-test 取分類後 interactive-open 處理"
);
