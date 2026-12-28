//! P8-T4 測試替身：`FakeShell` 實作 `TransferPort`，以虛擬檔案系統解譯 T3 樣板產生的命令。
//!
//! 只認 T3 樣板，其他命令輸出 `sh: <cmd>: not found`。每次送出先把命令文字當 echo 加到 RX，
//! 再依 `ShellCaps` 加入輸出與 prompt `# `。

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sw_core::file_transfer::templates as t;
use sw_core::file_transfer::{
    EchoPaced, LocalFiles, RejectReason, TransferAbort, TransferIds, TransferPort, TxRejection,
};
use sw_proto::pycompat::a2b_base64_lenient;
use sw_proto::pyre::PyRegex;

#[derive(Clone)]
pub struct ShellCaps {
    pub base64: bool,
    pub openssl: bool,
    pub md5sum: bool,
    pub supports_echo_paced: bool,
    /// 命令超過此字元數時截斷並不執行。
    pub line_limit: Option<usize>,
    pub echo_stall_after_chars: Option<usize>,
    pub corrupt_md5: bool,
    pub mv_fails: bool,
    /// cmd_id 以此結尾的命令停在執行中：只有回顯，沒有輸出（也就沒有結果標記）、沒有 prompt。
    pub stall_on: Option<&'static str>,
    pub inject_noise: Option<String>,
    /// 第 n 次（1 起算，含被拒的嘗試）送出回 `TxRejected`。
    pub reject_on_send_n: Option<(usize, TxRejection)>,
    pub probe_shell_error: bool,
    pub rx_max_chars: Option<usize>,
    /// 命令輸出（echo 之外）不立即進 RX，每次 `wait_for_regex_from` 釋出這麼多字元（模擬慢速 UART）。
    pub release_per_wait: Option<usize>,
    /// 只對 cmd_id 以此結尾的命令套用 `release_per_wait`。
    pub release_only_suffix: Option<&'static str>,
    /// 第 n 個（0 起算）chunk 命令的 decoder 失敗。
    pub decoder_fails_chunk: Option<usize>,
    pub drop_end_marker: bool,
    /// 取代 pull 輸出的 base64 本體。
    pub pull_payload: Option<String>,
    /// issue 441：以虛擬時間模擬固定速率的 UART（字元／秒）。命令輸出（echo 之外）不立即進 RX，每次
    /// `wait_for_regex_from` 依等待長度釋出 `timeout × 速率` 個字元；只對 `release_only_suffix` 符合的命令套用。
    pub chars_per_s: Option<u64>,
    /// issue 441：pull 只輸出 BEGIN 與前 n 行內容，之後不再輸出（沒有 END、沒有 prompt）。
    pub pull_stall_after_lines: Option<usize>,
    /// issue 441：pull 完全沒有輸出（沒有 BEGIN、沒有 prompt）。
    pub pull_silent: bool,
    /// issue 441：pull 輸出在 BEGIN 之前先印這段文字（例如像 base64 的其他程式輸出）。
    pub pull_preamble: Option<String>,
    /// issue 441：pull 內容每 n 行之後整行插入一行文字（內容行之間夾著 log）。
    pub pull_interleave: Option<(usize, String)>,
    /// issue 441：log 洪流 `(cmd_id 後綴, 文字)`：最近一筆命令的 cmd_id 以該後綴結尾、且待釋出的命令輸出已全部進 RX
    /// 之後，每次 `wait_for_regex_from` 都在 RX 追加這段文字。
    pub log_per_wait: Option<(&'static str, String)>,
    /// issue 441：`log_per_wait` 改為每 n 次洪流等待才追加一次（週期性出現的輸出）；`None` 為每次都追加。
    pub log_period_waits: Option<usize>,
    /// issue 441：第 n 次（1 起算）`wait_for_regex_from` 回 `TxRejected`（等待被取消）。
    pub reject_wait_on_n: Option<(usize, TxRejection)>,
    /// final-bugs F5：cmd_id 以該後綴結尾的命令不解譯，改依腳本分段進 RX（見 [`RxScript`]）。
    pub rx_script: Option<(&'static str, RxScript)>,
    /// final-bugs2 G1／G2：cmd_id 以該後綴結尾的命令照常執行，但 RX 依函式回傳的腳本抵達（見 [`RxTimeline`]）。
    pub rx_timeline: Option<(&'static str, RxTimeline)>,
}

/// final-bugs2 G1／G2：由 `(命令, 命令的輸出與 prompt)` 決定這筆命令的 RX（含回顯）如何抵達。
pub type RxTimeline = Arc<dyn Fn(&str, &str) -> RxScript + Send + Sync>;

/// final-bugs F5：一筆命令送出後的 RX（含回顯與 prompt）逐段抵達的情形。等待先看目前的 RX，沒命中才收下一段，
/// 所以停在回顯中途的那個時點看得到。
#[derive(Clone, Default)]
pub struct RxScript {
    /// `(距前一段的虛擬時間, 文字)`；第一段在送出時立即進 RX。
    pub segments: Vec<(Duration, String)>,
    /// 第一次命中的等待返回之後、引擎讀 RX 之前才抵達的文字。
    pub after_first_hit: Option<String>,
}

impl RxScript {
    /// 各段依序抵達，不計時間。
    pub fn of(segments: &[&str]) -> Self {
        RxScript {
            segments: segments.iter().map(|s| (Duration::ZERO, s.to_string())).collect(),
            after_first_hit: None,
        }
    }
}

impl ShellCaps {
    pub fn busybox_base64() -> Self {
        ShellCaps {
            base64: true,
            openssl: false,
            md5sum: true,
            supports_echo_paced: true,
            line_limit: None,
            echo_stall_after_chars: None,
            corrupt_md5: false,
            mv_fails: false,
            stall_on: None,
            inject_noise: None,
            reject_on_send_n: None,
            probe_shell_error: false,
            rx_max_chars: None,
            release_per_wait: None,
            release_only_suffix: None,
            decoder_fails_chunk: None,
            drop_end_marker: false,
            pull_payload: None,
            chars_per_s: None,
            pull_stall_after_lines: None,
            pull_silent: false,
            pull_preamble: None,
            pull_interleave: None,
            log_per_wait: None,
            log_period_waits: None,
            reject_wait_on_n: None,
            rx_script: None,
            rx_timeline: None,
        }
    }
    pub fn openssl_only() -> Self {
        ShellCaps {
            base64: false,
            openssl: true,
            ..Self::busybox_base64()
        }
    }
    pub fn no_tools() -> Self {
        ShellCaps {
            base64: false,
            openssl: false,
            ..Self::busybox_base64()
        }
    }
}

pub fn rej(reason: RejectReason, rejected_confirmed: usize) -> TxRejection {
    TxRejection {
        reason,
        rejected_confirmed,
        unknown: false,
    }
}

pub struct FakeShell {
    caps: ShellCaps,
    files: BTreeMap<String, Vec<u8>>,
    rx: String,
    trimmed: u64,
    pending: String,
    attempts: usize,
    commands: Vec<String>,
    cmd_ids: Vec<String>,
    paced_ids: Vec<String>,
    raw_tx: Vec<Vec<u8>>,
    chunk_seen: usize,
    pub wait_calls: usize,
    /// issue 441：虛擬單調時鐘（ns）。沒命中的等待推進整個 `timeout`；速率模式下命中的等待推進釋出所需的時間。
    pub now_ns: u64,
    /// issue 441：待釋出的命令輸出最後一次被清空（最後一個字元進 RX）時的虛擬時間。
    pub pending_drained_at_ns: Option<u64>,
    /// `log_per_wait` 洪流期間（待釋出的命令輸出已全部進 RX）經過的等待次數。
    flood_waits: usize,
    /// issue 441（P7）：預先產生的命令輸出 `(命令, cmd_id, 輸出)`；送出相同命令時以搬移取代重新產生與複製。
    prerendered: Option<(String, String, String)>,
    /// 目前這一行命令不回 prompt（`run` 內設定，`execute` 讀取後清除）。
    suppress_prompt: bool,
    /// final-bugs F5：尚未抵達的腳本 RX（[`ShellCaps::rx_script`]）。
    script: VecDeque<(Duration, String)>,
    script_after_hit: Option<String>,
}

impl FakeShell {
    pub fn new(caps: ShellCaps) -> Self {
        FakeShell {
            caps,
            files: BTreeMap::new(),
            rx: String::new(),
            trimmed: 0,
            pending: String::new(),
            attempts: 0,
            commands: vec![],
            cmd_ids: vec![],
            paced_ids: vec![],
            raw_tx: vec![],
            chunk_seen: 0,
            wait_calls: 0,
            now_ns: 0,
            pending_drained_at_ns: None,
            flood_waits: 0,
            prerendered: None,
            suppress_prompt: false,
            script: VecDeque::new(),
            script_after_hit: None,
        }
    }
    pub fn put_file(&mut self, path: &str, data: &[u8]) {
        self.files.insert(path.to_string(), data.to_vec());
    }
    pub fn file(&self, path: &str) -> Option<Vec<u8>> {
        self.files.get(path).cloned()
    }
    pub fn cmd_ids(&self) -> Vec<String> {
        self.cmd_ids.clone()
    }
    pub fn paced_cmd_ids(&self) -> Vec<String> {
        self.paced_ids.clone()
    }
    pub fn commands(&self) -> Vec<String> {
        self.commands.clone()
    }
    /// 含被拒絕的嘗試。
    pub fn send_attempts(&self) -> usize {
        self.attempts
    }
    pub fn raw_tx_count(&self, bytes: &[u8]) -> usize {
        self.raw_tx.iter().filter(|b| b.as_slice() == bytes).count()
    }

    /// issue 441（P7）：先產生 `cmd`（cmd_id 為 `cmd_id`）送出後的輸出（含 prompt），供配置量測把替身自己產生輸出的
    /// 配置移到量測區間之外；送出時整段搬進 RX 或待釋出緩衝，不再複製。
    pub fn prerender(&mut self, cmd: &str, cmd_id: &str) {
        let out = self.render(cmd, Some(cmd_id));
        self.prerendered = Some((cmd.to_string(), cmd_id.to_string(), out));
    }

    /// 腳本 RX 是否還有沒抵達的部分（引擎在命令做完之前就離開）。
    pub fn script_pending(&self) -> bool {
        !self.script.is_empty() || self.script_after_hit.is_some()
    }

    /// 預先產生的輸出是否仍未被送出的命令取用。
    pub fn prerendered_unused(&self) -> bool {
        self.prerendered.is_some()
    }

    fn append_rx(&mut self, s: &str) {
        self.rx.push_str(s);
        if let Some(max) = self.caps.rx_max_chars {
            let len = self.rx.chars().count();
            if len > max {
                let cut = len - max;
                let byte = self
                    .rx
                    .char_indices()
                    .nth(cut)
                    .map_or(self.rx.len(), |(i, _)| i);
                self.rx.drain(..byte);
                self.trimmed += cut as u64;
            }
        }
    }

    /// 釋出待送的命令輸出；回傳實際釋出的字元數。速率模式下依 `timeout` 決定本次可釋出的字元數。
    fn release(&mut self, timeout: Duration) -> usize {
        let n = match (self.caps.chars_per_s, self.caps.release_per_wait) {
            (Some(cps), _) => (u128::from(cps) * timeout.as_nanos() / 1_000_000_000) as usize,
            (None, Some(n)) => n,
            (None, None) => return 0,
        };
        if self.pending.is_empty() {
            return 0;
        }
        let byte = self
            .pending
            .char_indices()
            .nth(n)
            .map_or(self.pending.len(), |(i, _)| i);
        let part: String = self.pending.drain(..byte).collect();
        let take = part.chars().count();
        self.append_rx(&part);
        if self.pending.is_empty() {
            self.pending_drained_at_ns = Some(self.now_ns + self.release_ns(take));
        }
        take
    }

    /// 速率模式下釋出 `chars` 個字元所需的虛擬時間（ns）；非速率模式為 0。
    fn release_ns(&self, chars: usize) -> u64 {
        match self.caps.chars_per_s {
            Some(cps) if cps > 0 => (chars as u128 * 1_000_000_000 / u128::from(cps)) as u64,
            _ => 0,
        }
    }

    /// 腳本 RX 的等待：先比對再收下一段；時間推進到命中那一刻，或整個 `timeout`。
    fn wait_script(&mut self, re: &PyRegex, from_offset: u64, timeout: Duration) -> bool {
        let mut left = timeout;
        loop {
            if re.search(&self.rx_text_from(from_offset)).is_some() {
                if let Some(late) = self.script_after_hit.take() {
                    self.append_rx(&late);
                }
                return true;
            }
            match self.script.front_mut() {
                Some((delay, _)) if *delay <= left => {
                    let (delay, text) = self.script.pop_front().expect("剛看過第一段");
                    left -= delay;
                    self.now_ns += delay.as_nanos() as u64;
                    self.append_rx(&text);
                }
                front => {
                    if let Some((delay, _)) = front {
                        *delay -= left;
                    }
                    self.now_ns += left.as_nanos() as u64;
                    return false;
                }
            }
        }
    }

    fn check_reject(&mut self) -> Result<(), TransferAbort> {
        self.attempts += 1;
        if let Some((n, r)) = self.caps.reject_on_send_n {
            if n == self.attempts {
                return Err(TransferAbort::rejected(r));
            }
        }
        Ok(())
    }

    fn execute(&mut self, cmd: &str, cmd_id: Option<&str>) {
        self.commands.push(cmd.to_string());
        if let Some(id) = cmd_id {
            self.cmd_ids.push(id.to_string());
        }
        assert!(!self.script_pending(), "上一筆命令的 RX 還沒到齊就送出 {cmd_id:?}");
        let mut script = None;
        if let Some((suffix, fixed)) = &self.caps.rx_script {
            if cmd_id.is_some_and(|id| id.ends_with(suffix)) {
                script = Some(fixed.clone());
            }
        }
        if let Some((suffix, timeline)) = self.caps.rx_timeline.clone() {
            if cmd_id.is_some_and(|id| id.ends_with(suffix)) {
                let out = self.render(cmd, cmd_id);
                script = Some(timeline(cmd, &out));
            }
        }
        if let Some(script) = script {
            self.script = script.segments.into();
            self.script_after_hit = script.after_first_hit;
            if let Some((_, first)) = self.script.pop_front() {
                self.append_rx(&first);
            }
            return;
        }
        if let Some(limit) = self.caps.line_limit {
            if cmd.chars().count() > limit {
                let cut: String = cmd.chars().take(limit).collect();
                self.append_rx(&format!("{cut}\r\n# "));
                return;
            }
        }
        self.append_rx(&format!("{cmd}\r\n"));
        let out = match self.prerendered.take() {
            Some((c, id, out)) if c == cmd && cmd_id == Some(id.as_str()) => out,
            other => {
                self.prerendered = other;
                self.render(cmd, cmd_id)
            }
        };
        let slow = (self.caps.release_per_wait.is_some() || self.caps.chars_per_s.is_some())
            && match (self.caps.release_only_suffix, cmd_id) {
                (None, _) => true,
                (Some(suffix), Some(id)) => id.ends_with(suffix),
                (Some(_), None) => false,
            };
        if slow {
            if self.pending.is_empty() {
                self.pending = out;
            } else {
                self.pending.push_str(&out);
            }
        } else {
            self.append_rx(&out);
        }
    }

    /// 命令送出後的輸出（echo 之外）：雜訊、命令本身的輸出，以及 prompt（被抑制時不加）。
    fn render(&mut self, cmd: &str, cmd_id: Option<&str>) -> String {
        let mut out = String::new();
        if let Some(noise) = &self.caps.inject_noise {
            out.push_str(noise);
        }
        if self.caps.stall_on.is_some_and(|suffix| cmd_id.is_some_and(|id| id.ends_with(suffix))) {
            return out;
        }
        out.push_str(&self.run(cmd));
        if !std::mem::take(&mut self.suppress_prompt) {
            out.push_str("# ");
        }
        out
    }

    /// 命令的輸出。會印結束碼的命令（[`status_mark`]）不論成敗都印標記；命令本身有語法錯誤時整行都不執行，沒有標記。
    fn run(&mut self, cmd: &str) -> String {
        let mut out = self.run_body(cmd);
        if let Some(prefix) = status_mark(cmd) {
            if !out.contains("syntax error") && !out.ends_with("_42\n") {
                out.push_str(&format!("{prefix}43\n"));
            }
        }
        out
    }

    fn run_body(&mut self, cmd: &str) -> String {
        let is = |template: &str| cmd == template || cmd == t::with_status(template);
        if is(&t::decoder_probe_command()) {
            return self.probe(cmd, "SW_XFER_DECODER_B64_42", "SW_XFER_DECODER_OPENSSL_42");
        }
        if is(&t::encoder_probe_command()) {
            return self.probe(cmd, "SW_XFER_ENCODER_B64_42", "SW_XFER_ENCODER_OPENSSL_42");
        }
        if let Some(rest) = cmd.strip_prefix("printf '%s' ") {
            return self.run_chunk(rest);
        }
        if let Some((path, before, after)) = md5_target(cmd) {
            // 失敗時 md5sum 沒有輸出，結果標記緊接在 `before` 後面（由 `run` 補上）。
            if !self.caps.md5sum {
                return format!("sh: md5sum: not found\n{before}");
            }
            return match self.files.get(&path) {
                None => format!("md5sum: {path}: No such file or directory\n{before}"),
                Some(d) => {
                    let mut h = t::md5_hex(d);
                    if self.caps.corrupt_md5 {
                        let first = if h.starts_with('0') { "1" } else { "0" };
                        h.replace_range(..1, first);
                    }
                    let end = status_mark(cmd).map_or(t::MD5_SENTINEL.into(), |prefix| format!("{prefix}42"));
                    format!("{before}{h}{after}\n{end}\n")
                }
            };
        }
        if let Some(rest) = cmd.strip_prefix("mv ") {
            let (src, rest) = unquote_first(rest);
            let (dst, _) = unquote_first(rest.trim_start());
            if self.caps.mv_fails {
                return "mv: cannot move\n".into();
            }
            return match self.files.remove(&src) {
                Some(d) => {
                    self.files.insert(dst, d);
                    format!("{}\n", t::MV_SENTINEL)
                }
                None => format!("mv: cannot stat '{src}'\n"),
            };
        }
        if let Some(rest) = cmd.strip_prefix("rm -f ") {
            let (path, _) = unquote_first(rest);
            self.files.remove(&path);
            return format!("{}\n", t::CLEANUP_SENTINEL);
        }
        if cmd.starts_with("printf '%s\\n' '===SW_XFER_'BEGIN'===' && ") {
            return self.run_pull(cmd);
        }
        format!("sh: {cmd}: not found\n")
    }

    fn probe(&self, _cmd: &str, b64: &str, ossl: &str) -> String {
        if self.caps.probe_shell_error {
            "sh: 1: syntax error: unexpected \"then\"\n".into()
        } else if self.caps.base64 {
            format!("{b64}\n")
        } else if self.caps.openssl {
            format!("{ossl}\n")
        } else {
            String::new()
        }
    }

    fn run_chunk(&mut self, rest: &str) -> String {
        let (payload, rest) = unquote_first(rest);
        let Some(rest) = rest.trim_start().strip_prefix("| ") else {
            return "sh: syntax error\n".into();
        };
        let (tool, rest) = if let Some(r) = rest.strip_prefix("base64 -d ") {
            ("base64", r)
        } else if let Some(r) = rest.strip_prefix("openssl enc -base64 -d -A ") {
            ("openssl", r)
        } else {
            return "sh: syntax error\n".into();
        };
        let have = if tool == "base64" {
            self.caps.base64
        } else {
            self.caps.openssl
        };
        let (op, rest) = unquote_first(rest);
        let (path, _) = unquote_first(rest.trim_start());
        let idx = self.chunk_seen;
        self.chunk_seen += 1;
        if !have {
            return format!("sh: {tool}: not found\n");
        }
        if self.caps.decoder_fails_chunk == Some(idx) {
            return format!("{tool}: invalid input\n");
        }
        let Ok(data) = a2b_base64_lenient(payload.as_bytes()) else {
            return format!("{tool}: invalid input\n");
        };
        if op == ">" {
            self.files.insert(path, data);
        } else {
            self.files.entry(path).or_default().extend_from_slice(&data);
        }
        format!("{}\n", t::CHUNK_SENTINEL)
    }

    fn run_pull(&mut self, cmd: &str) -> String {
        let begin = format!("{}\n", t::SENTINEL_BEGIN);
        let fail = format!("{}\n", t::ENCODER_FAILURE_SENTINEL);
        let after = cmd.split_once(" && ").unwrap().1;
        let (tool, wrap, rest) = if let Some(r) = after.strip_prefix("base64 < ") {
            ("base64", 76usize, r)
        } else if let Some(r) = after.strip_prefix("openssl enc -base64 < ") {
            ("openssl", 64usize, r)
        } else {
            return format!("{begin}sh: syntax error\n{fail}");
        };
        let (path, _) = unquote_first(rest);
        let have = if tool == "base64" {
            self.caps.base64
        } else {
            self.caps.openssl
        };
        if !have {
            return format!("{begin}sh: {tool}: not found\n{fail}");
        }
        let Some(data) = self.files.get(&path) else {
            return format!("{begin}sh: can't open '{path}': No such file or directory\n{fail}");
        };
        if self.caps.pull_silent {
            self.suppress_prompt = true;
            return String::new();
        }
        let b64 = self
            .caps
            .pull_payload
            .clone()
            .unwrap_or_else(|| t::b64encode(data));
        let mut body = String::new();
        let chars: Vec<char> = b64.chars().collect();
        for (idx, line) in chars.chunks(wrap).enumerate() {
            if self.caps.pull_stall_after_lines == Some(idx) {
                break;
            }
            body.extend(line);
            body.push('\n');
            if let Some((every, log)) = &self.caps.pull_interleave {
                if (idx + 1) % every == 0 {
                    body.push_str(log);
                }
            }
        }
        let preamble = self.caps.pull_preamble.clone().unwrap_or_default();
        if self.caps.pull_stall_after_lines.is_some_and(|n| n * wrap < chars.len()) {
            self.suppress_prompt = true;
            return format!("{preamble}{begin}{body}");
        }
        if self.caps.drop_end_marker {
            return format!("{preamble}{begin}{body}");
        }
        format!("{preamble}{begin}{body}{}\n", t::SENTINEL_END)
    }
}

/// 讀 checksum 的命令 → `(檔案, digest 之前, digest 之後)`；其他命令為 `None`。
///
/// 兩種寫法：`md5sum <檔案>`（Python 的樣板），以及先印這次傳輸的標記、讓 `md5sum` 讀 stdin 的寫法。後者在真的 shell 上的
/// 輸出見 `v053_final_bugs2.rs` 的 `j5_checksum_does_not_depend_on_the_state_of_the_shell`。
fn md5_target(cmd: &str) -> Option<(String, String, String)> {
    if let Some(rest) = cmd.strip_prefix("md5sum ") {
        let (path, _) = unquote_first(rest);
        return Some((path.clone(), String::new(), format!("  {path}")));
    }
    let (id, rest) = cmd.split_once(" printf SW'_")?.1.split_once("=%s")?;
    let (path, _) = unquote_first(rest.split_once("$(md5sum < ")?.1);
    let [mark, _] = t::checksum_marks(id);
    Some((path, mark, "  -".to_string()))
}

/// 不論成敗都印標記的命令（[`t::with_status`]、[`t::checksum_command`]）所用的標記前綴；其他命令為 `None`。
pub fn status_mark(cmd: &str) -> Option<&str> {
    let (head, _) = cmd.rsplit_once("$((42+$?))")?;
    let mark = &head[head.rfind("SW_")?..];
    let len = mark.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(mark.len());
    Some(&mark[..len])
}

/// 解析一個 shell 詞（支援 `'…'`、`"…"`、裸字元拼接；遇到空白或 `;` 結束），回傳 (值, 剩餘)。
fn unquote_first(s: &str) -> (String, &str) {
    let mut out = String::new();
    let mut i = 0;
    while i < s.len() {
        let c = s[i..].chars().next().unwrap();
        match c {
            '\'' => {
                let j = s[i + 1..].find('\'').expect("未結束的單引號") + i + 1;
                out.push_str(&s[i + 1..j]);
                i = j + 1;
            }
            '"' => {
                let j = s[i + 1..].find('"').expect("未結束的雙引號") + i + 1;
                out.push_str(&s[i + 1..j]);
                i = j + 1;
            }
            ' ' | ';' => break,
            _ => {
                out.push(c);
                i += c.len_utf8();
            }
        }
    }
    (out, &s[i..])
}

impl TransferPort for FakeShell {
    fn send_command(
        &mut self,
        cmd: &str,
        _source: &str,
        cmd_id: Option<&str>,
    ) -> Result<(), TransferAbort> {
        self.check_reject()?;
        self.raw_tx.push(format!("{cmd}\n").into_bytes());
        self.execute(cmd, cmd_id);
        Ok(())
    }

    fn supports_echo_paced(&self) -> bool {
        self.caps.supports_echo_paced
    }

    fn send_command_echo_paced(
        &mut self,
        cmd: &str,
        _source: &str,
        cmd_id: Option<&str>,
        slice_size: usize,
        _echo_timeout: Duration,
    ) -> Result<EchoPaced, TransferAbort> {
        self.check_reject()?;
        if let Some(id) = cmd_id {
            self.paced_ids.push(id.to_string());
        }
        let slice = slice_size.max(1);
        let total = cmd.chars().count();
        if let Some(limit) = self.caps.echo_stall_after_chars {
            let (mut acked, mut sent) = (0usize, 0usize);
            while sent < total {
                let len = slice.min(total - sent);
                sent += len;
                if acked + len <= limit {
                    acked += len;
                } else {
                    let echoed: String = cmd.chars().take(acked).collect();
                    self.raw_tx
                        .push(cmd.chars().take(sent).collect::<String>().into_bytes());
                    self.append_rx(&echoed);
                    return Ok(EchoPaced {
                        ok: false,
                        acked_chars: acked,
                        sent_chars: sent,
                    });
                }
            }
        }
        self.raw_tx.push(format!("{cmd}\n").into_bytes());
        self.execute(cmd, cmd_id);
        Ok(EchoPaced {
            ok: true,
            acked_chars: total,
            sent_chars: total,
        })
    }

    fn cancel_input_line(&mut self, _source: &str) -> Result<(), TransferAbort> {
        self.check_reject()?;
        self.raw_tx.push(b"\x15\n".to_vec());
        self.append_rx("\r\n# ");
        Ok(())
    }

    fn mono_ns(&self) -> u64 {
        self.now_ns
    }

    fn rx_snapshot_len(&self) -> u64 {
        self.trimmed + self.rx.chars().count() as u64
    }

    fn rx_text_from(&self, from_offset: u64) -> String {
        if from_offset <= self.trimmed {
            return self.rx.clone();
        }
        let rel = (from_offset - self.trimmed) as usize;
        let byte = self
            .rx
            .char_indices()
            .nth(rel)
            .map_or(self.rx.len(), |(i, _)| i);
        self.rx[byte..].to_string()
    }

    fn wait_for_regex_from(
        &mut self,
        re: &PyRegex,
        from_offset: u64,
        timeout: Duration,
    ) -> Result<bool, TransferAbort> {
        self.wait_calls += 1;
        if let Some((n, r)) = self.caps.reject_wait_on_n {
            if n == self.wait_calls {
                return Err(TransferAbort::rejected(r));
            }
        }
        if timeout.is_zero() {
            return Ok(false);
        }
        if self.script_pending() {
            return Ok(self.wait_script(re, from_offset, timeout));
        }
        let released = self.release(timeout);
        if let Some((suffix, log)) = self.caps.log_per_wait.clone() {
            let flooding = self.cmd_ids.last().is_some_and(|id| id.ends_with(suffix));
            if flooding && self.pending.is_empty() {
                self.flood_waits += 1;
                if self.caps.log_period_waits.is_none_or(|k| self.flood_waits % k == 0) {
                    self.append_rx(&log);
                }
            }
        }
        let hit = re.search(&self.rx_text_from(from_offset)).is_some();
        self.now_ns += if hit {
            self.release_ns(released)
        } else {
            timeout.as_nanos().min(u128::from(u64::MAX)) as u64
        };
        Ok(hit)
    }
}

/// 記憶體虛擬本地檔案系統。
pub struct MemFiles {
    inner: Mutex<BTreeMap<String, Vec<u8>>>,
    fail_write: Mutex<Vec<String>>,
}

impl MemFiles {
    pub fn empty() -> Self {
        MemFiles {
            inner: Mutex::new(BTreeMap::new()),
            fail_write: Mutex::new(vec![]),
        }
    }
    pub fn with(path: &str, data: &[u8]) -> Self {
        let f = Self::empty();
        f.inner
            .lock()
            .unwrap()
            .insert(path.to_string(), data.to_vec());
        f
    }
    pub fn get(&self, path: &str) -> Option<Vec<u8>> {
        self.inner.lock().unwrap().get(path).cloned()
    }
    pub fn fail_write_on(&self, path: &str) {
        self.fail_write.lock().unwrap().push(path.to_string());
    }
}

impl LocalFiles for MemFiles {
    fn is_file(&self, path: &str) -> bool {
        self.inner.lock().unwrap().contains_key(path)
    }
    fn read_all(&self, path: &str) -> Result<Vec<u8>, String> {
        self.get(path)
            .ok_or_else(|| format!("[Errno 2] No such file or directory: '{path}'"))
    }
    fn write_truncate(&self, path: &str, data: &[u8]) -> Result<(), String> {
        if self.fail_write.lock().unwrap().iter().any(|p| p == path) {
            return Err(format!("[Errno 13] Permission denied: '{path}'"));
        }
        self.inner
            .lock()
            .unwrap()
            .insert(path.to_string(), data.to_vec());
        Ok(())
    }
}

pub struct FixedIds {
    queue: VecDeque<String>,
}

impl FixedIds {
    pub fn new(ids: &[&str]) -> Self {
        FixedIds {
            queue: ids.iter().map(|s| s.to_string()).collect(),
        }
    }
}

impl TransferIds for FixedIds {
    fn hex(&mut self, n: usize) -> String {
        let v = self.queue.pop_front().expect("FixedIds 用盡");
        assert_eq!(v.len(), n, "hex({n}) 取得長度不符的 id {v}");
        v
    }
}
