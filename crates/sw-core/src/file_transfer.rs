//! Slice 2.4 檔案傳輸（P8）：T3 提供板端命令樣板與 RX 判定 helper，T4 提供 `push_file`／`pull_file` 引擎。
//!
//! 引擎只依賴 [`TransferPort`]（T5 的 [`OpTransferPort`] 實作它），不直接碰 `OpCtx`／`TxWriter`；
//! 也不自行判定 RPC 錯誤碼——只回傳 Python 相同鍵序的 `PyDict` 或 [`TransferAbort`]（OD-62）。

pub mod op_port;
pub mod request;
pub mod result_mark;
pub mod rx_match;
pub mod templates;

pub use op_port::OpTransferPort;
pub use request::{FileTransferKind, FileTransferRequest};

use std::time::Duration;

use result_mark::{Found, Mark, ResultMarks};
use rx_match as m;
use sw_proto::pycompat::{a2b_base64_lenient, PyOsError};
use sw_proto::pyjson::{PyDict, PyValue};
use sw_proto::pypath::{basename, PathFlavor};
use sw_proto::pyre::{PyRegex, SharedRegex};
use templates as t;

/// echo-ACK 節流結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EchoPaced {
    pub ok: bool,
    pub acked_chars: usize,
    pub sent_chars: usize,
}

/// 被拒那一筆 TX 的分類（OD-62）。`Other` 含 Flash／Wal／OwnerMismatch／部分寫入失敗／Unknown。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    Quiet,
    Cancelled,
    StaleGeneration,
    Draining,
    Other,
}

/// TX 被拒的證據：session 層（T6）依此映射 `AUTOBOOT_QUIET`／`COMMAND_ABORTED_IN_FLIGHT`／
/// `FLUSHED_BY_RECOVERY`／`TRANSFER_TIMEOUT`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TxRejection {
    pub reason: RejectReason,
    /// 被拒那一筆已確認寫出的 bytes（0 表示零寫出）。
    pub rejected_confirmed: usize,
    /// 結果不明（Unknown）。
    pub unknown: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferAbort {
    /// 傳輸中 TX 被拒。`TransferPort` 回傳時 `chunks`／`transfer_cmd_id` 留空，由引擎補齊：
    /// chunk 迴圈內 `chunks=Some((idx,total))`，其餘階段 `None`。
    TxRejected { rej: TxRejection, chunks: Option<(usize, usize)>, transfer_cmd_id: String },
    /// daemon 端本地檔讀寫失敗（訊息為 Python `str(OSError)` 格式）。
    LocalIo(String),
    /// profile `prompt_regex` 無法編譯。
    BadPromptRegex(String),
}

impl TransferAbort {
    /// `TransferPort` 實作用的建構式（`chunks`／`transfer_cmd_id` 由引擎補齊）。
    pub fn rejected(rej: TxRejection) -> Self {
        TransferAbort::TxRejected { rej, chunks: None, transfer_cmd_id: String::new() }
    }
}

/// 引擎看到的 UART 介面。所有方法回 `Err(TxRejected)` 時，引擎立即上拋且不再送任何命令（含 cleanup）。
pub trait TransferPort {
    fn send_command(&mut self, cmd: &str, source: &str, cmd_id: Option<&str>) -> Result<(), TransferAbort>;
    fn supports_echo_paced(&self) -> bool;
    fn send_command_echo_paced(
        &mut self,
        cmd: &str,
        source: &str,
        cmd_id: Option<&str>,
        slice_size: usize,
        echo_timeout: Duration,
    ) -> Result<EchoPaced, TransferAbort>;
    fn cancel_input_line(&mut self, source: &str) -> Result<(), TransferAbort>;
    /// 等待所用時鐘的單調時間（ns）；分段等待共用同一個期限時使用。
    fn mono_ns(&self) -> u64;
    /// RX 絕對偏移（字元計）。
    fn rx_snapshot_len(&self) -> u64;
    /// 自絕對偏移 `from_offset` 起的 RX 文字；偏移已被視窗修剪時回整個視窗。
    fn rx_text_from(&self, from_offset: u64) -> String;
    /// 自 `from_offset` 起等待 `re` 命中；`timeout` 為零時不做任何檢查直接回 `false`（EVT-D-F1）。
    fn wait_for_regex_from(&mut self, re: &PyRegex, from_offset: u64, timeout: Duration) -> Result<bool, TransferAbort>;
}

pub trait LocalFiles: Send + Sync {
    fn is_file(&self, path: &str) -> bool;
    /// `Err` 為 `str(OSError)`。
    fn read_all(&self, path: &str) -> Result<Vec<u8>, String>;
    /// `open(p,"wb").write(data)`：非原子、不建立目錄。
    fn write_truncate(&self, path: &str, data: &[u8]) -> Result<(), String>;
}

/// `std::fs` 實作；相對路徑以 daemon cwd 為準。
pub struct StdLocalFiles;

fn os_error_text(error: sw_pal::traits::PalError, path: &str) -> String {
    let has_os_code = error.os_code.is_some() || error.winerror.is_some();
    PyOsError {
        errno: error.os_code.map(i64::from),
        winerror: error.winerror.map(i64::from),
        strerror: Some(error.strerror),
        filename: Some(path.to_string()),
        plain: (!has_os_code).then_some(error.py_message),
    }
    .to_string()
}

impl LocalFiles for StdLocalFiles {
    fn is_file(&self, path: &str) -> bool {
        std::path::Path::new(path).is_file()
    }
    fn read_all(&self, path: &str) -> Result<Vec<u8>, String> {
        std::fs::read(path).map_err(|e| os_error_text(sw_pal::fs_ops::map_file_error(e), path))
    }
    fn write_truncate(&self, path: &str, data: &[u8]) -> Result<(), String> {
        std::fs::write(path, data)
            .map_err(|e| os_error_text(sw_pal::fs_ops::map_file_error(e), path))
    }
}

/// `uuid4().hex[:n]`。
pub trait TransferIds {
    fn hex(&mut self, n: usize) -> String;
}

#[derive(Debug, Clone)]
pub struct PushParams {
    pub local_path: String,
    pub remote_path: String,
    pub chunk_size: i128,
    pub timeout: Duration,
    /// profile 的 prompt（計畫 C2：與 template 共用同一份編譯結果）。
    pub prompt_regex: SharedRegex,
    pub source: String,
    pub ack_mode: String,
    pub echo_slice_size: usize,
    pub echo_timeout: Duration,
    pub max_console_line_chars: Option<i128>,
}

#[derive(Debug, Clone)]
pub struct PullParams {
    pub remote_path: String,
    pub local_path: Option<String>,
    pub timeout: Duration,
    /// profile 的 prompt（計畫 C2：與 template 共用同一份編譯結果）。
    pub prompt_regex: SharedRegex,
    pub source: String,
    pub max_console_line_chars: Option<i128>,
    pub path_flavor: PathFlavor,
}

/// 分段 pull 單次輪詢的等待上限（OD-80）。引擎每次最多等這麼久就把已到達的 RX 搬進本地緩衝，
/// 因此單次 pull 的大小不受 RX 視窗（131072 字元）限制，只要輪詢速度快過視窗被填滿的速度。
pub const PULL_POLL_SLICE: Duration = Duration::from_millis(250);

/// 結果標記之後等 prompt 的上限；期滿照樣採用結果。
const PROMPT_WAIT: Duration = Duration::from_secs(1);

/// 無換行的超長片段超過此字元數時搬走（結尾留下 [`result_mark::PULL_MARK_MAX`]），避免行首永遠停在視窗前緣而被修剪。
const PULL_FORCE_DRAIN_CHARS: usize = 65_536;

/// issue 441（BC-46）：pull 接收階段總上限的下限＝daemon 端 file.* 的回覆上限（呼叫端此時已收到逾時回覆）。
/// 實際上限取 `max(timeout, 此值)`，不比修正前的總時限 `timeout` 早結束。
const PULL_RECEIVE_CAP_FLOOR: Duration =
    Duration::from_secs(sw_proto::constants::FILE_TRANSFER_REPLY_TIMEOUT_S);

type Res<T> = Result<T, TransferAbort>;

fn s(v: &str) -> PyValue {
    PyValue::Str(v.to_string())
}
fn n(v: i128) -> PyValue {
    PyValue::Int(sw_proto::pyjson::PyInt::Small(v))
}

fn err(code: &str) -> PyDict {
    let mut d = PyDict::new();
    d.insert("ok", PyValue::Bool(false));
    d.insert("error_code", s(code));
    d
}

fn err_progress(code: &str, idx: usize, total: usize) -> PyDict {
    let mut d = err(code);
    d.insert("chunks_sent", n(idx as i128));
    d.insert("chunks_total", n(total as i128));
    d
}

fn line_limit_error(budget: Option<i128>) -> PyDict {
    let mut d = err("CONSOLE_LINE_LIMIT_TOO_SMALL");
    d.insert("max_console_line_chars", budget.map(n).unwrap_or(PyValue::Null));
    d
}

/// `_validate_line_budget`：`<=0` → LIMIT error。
fn validate_budget(budget: Option<i128>) -> Option<PyDict> {
    match budget {
        Some(b) if b <= 0 => Some(line_limit_error(budget)),
        _ => None,
    }
}

/// 把 `TransferPort` 回的 `TxRejected` 補上進度與傳輸 cmd_id 前綴。
struct Tag<'a> {
    prefix: &'a str,
}
impl Tag<'_> {
    fn with(&self, e: TransferAbort, chunks: Option<(usize, usize)>) -> TransferAbort {
        match e {
            TransferAbort::TxRejected { rej, .. } => {
                TransferAbort::TxRejected { rej, chunks, transfer_cmd_id: self.prefix.to_string() }
            }
            other => other,
        }
    }
}

/// 一次傳輸：逐筆送出命令，等它做完（[`Session::finish`]）再送下一筆。
struct Session<'a> {
    port: &'a mut dyn TransferPort,
    tag: Tag<'a>,
    source: &'a str,
    timeout: Duration,
    prompt_regex: &'a SharedRegex,
    /// 工具探測做完時看到的 prompt 那一行，去掉結尾空白。樣式可能在 prompt 走完之前就命中，所以可能只有前半段。
    prompt_line: Option<String>,
}

/// 一筆命令的結果：`found` 為 `None` 表示期限到了還沒看到它的結果標記。
struct Finished {
    /// 命令送出之後的 RX。
    text: String,
    found: Option<Found>,
}

impl Finished {
    fn ok(&self) -> bool {
        self.found.is_some_and(|found| found.ok)
    }
}

impl<'a> Session<'a> {
    fn re(&self) -> Res<&'a PyRegex> {
        match self.prompt_regex.compiled() {
            Ok(re) => Ok(re),
            Err(e) => Err(TransferAbort::BadPromptRegex(format!("{e:?}"))),
        }
    }

    fn send(&mut self, cmd: &str, cmd_id: &str, chunks: Option<(usize, usize)>) -> Res<()> {
        self.port.send_command(cmd, self.source, Some(cmd_id)).map_err(|e| self.tag.with(e, chunks))
    }

    fn wait_re(&mut self, re: &PyRegex, from: u64, timeout: Duration, chunks: Option<(usize, usize)>) -> Res<bool> {
        let r = self.port.wait_for_regex_from(re, from, timeout);
        r.map_err(|e| self.tag.with(e, chunks))
    }

    /// 等 `pre` 之後送出的命令做完：看到它自己印出的結果標記才算，prompt 與回顯不參與（見 [`result_mark`]）。每次醒來——
    /// 等待條件命中、任何新 RX、期限到——都先判定。
    fn finish(&mut self, pre: u64, marks: &ResultMarks, chunks: Option<(usize, usize)>) -> Res<Finished> {
        self.re()?;
        if self.timeout.is_zero() {
            // EVT-D-F1：不做任何檢查。
            return Ok(Finished { text: String::new(), found: None });
        }
        let deadline = self.port.mono_ns().saturating_add(self.timeout.as_nanos().min(u64::MAX as u128) as u64);
        let (mut re, mut from): (&PyRegex, u64) = (&result_mark::ANY_STATUS, pre);
        loop {
            let left = Duration::from_nanos(deadline.saturating_sub(self.port.mono_ns()));
            let woken = self.wait_re(re, from, left, chunks)?;
            // 先取長度再讀文字：之後抵達的 RX 一定在 `seen` 之後，喚醒不會遺失。
            let seen = self.port.rx_snapshot_len();
            let text = self.port.rx_text_from(pre);
            if let Some(found) = marks.find(&text) {
                let left = Duration::from_nanos(deadline.saturating_sub(self.port.mono_ns()));
                let text = self.await_prompt(pre, marks, (text, seen, found), left, chunks)?;
                return Ok(Finished { found: marks.find(&text).or(Some(found)), text });
            }
            if !woken {
                return Ok(Finished { text, found: None });
            }
            // 命中的不是這筆命令的結果：改等任何新 RX。
            (re, from) = (&op_port::ANY_RX, seen);
        }
    }

    /// 結果已經到了：等 shell 印出 prompt 再送下一筆，至多 [`PROMPT_WAIT`]，也不超過 `left`。期滿照樣採用結果，prompt
    /// 可能被 log 蓋住了。回 `pre` 之後的 RX。
    fn await_prompt(
        &mut self,
        pre: u64,
        marks: &ResultMarks,
        (mut text, mut seen, mut found): (String, u64, Found),
        left: Duration,
        chunks: Option<(usize, usize)>,
    ) -> Res<String> {
        let prompt = self.re()?;
        let until = self.port.mono_ns().saturating_add(left.min(PROMPT_WAIT).as_nanos() as u64);
        loop {
            if prompt.search(&text[found.end..]).is_some() {
                return Ok(text);
            }
            let left = Duration::from_nanos(until.saturating_sub(self.port.mono_ns()));
            if left.is_zero() {
                return Ok(text);
            }
            self.wait_re(&op_port::ANY_RX, seen, left, chunks)?;
            seen = self.port.rx_snapshot_len();
            let newer = self.port.rx_text_from(pre);
            // 標記被擠出 RX 視窗：後面的輸出已經很多，不必再等。
            let Some(again) = marks.find(&newer) else { return Ok(text) };
            (text, found) = (newer, again);
        }
    }

    /// 送出 `cmd`（以結果標記結尾的命令）並等它做完；`prefix` 是標記的前綴。
    fn run(
        &mut self,
        cmd: &str,
        cmd_id: &str,
        prefix: &'static str,
        chunks: Option<(usize, usize)>,
    ) -> Res<Finished> {
        let pre = self.port.rx_snapshot_len();
        self.send(cmd, cmd_id, chunks)?;
        self.finish(pre, &ResultMarks::new(cmd, &[Mark::Status(prefix)]), chunks)
    }

    /// `_cleanup_remote`：盡力清暫存檔，結果忽略；但被拒仍要上拋。
    fn cleanup(&mut self, path: &str, prefix: &str, chunks: Option<(usize, usize)>) -> Res<()> {
        let cmd = t::with_status(&t::cleanup_command(path));
        self.run(&cmd, &format!("{prefix}-cleanup"), "SW_XFER_CLEANUP_", chunks).map(|_| ())
    }

    /// `_remote_md5`。
    fn remote_md5(&mut self, path: &str, prefix: &str) -> Res<Option<String>> {
        let cmd = t::checksum_command(path, prefix);
        let pre = self.port.rx_snapshot_len();
        self.send(&cmd, &format!("{prefix}-md5"), None)?;
        let done = self.finish(pre, &ResultMarks::checksum(&cmd, prefix), None)?;
        Ok(if done.ok() { m::checksum_in(&done.text, prefix) } else { None })
    }

    /// `_probe_decoder`／`_probe_encoder`：回 `(工具, 錯誤碼)`。
    fn probe(&mut self, decoder: bool, prefix: &str) -> Res<Result<&'static str, &'static str>> {
        let (template, marks, missing) = if decoder {
            (
                t::decoder_probe_command(),
                [Mark::Status("SW_XFER_DECODER_B64_"), Mark::Status("SW_XFER_DECODER_OPENSSL_")],
                "TARGET_DECODER_MISSING",
            )
        } else {
            (
                t::encoder_probe_command(),
                [Mark::Status("SW_XFER_ENCODER_B64_"), Mark::Status("SW_XFER_ENCODER_OPENSSL_")],
                "TARGET_ENCODER_MISSING",
            )
        };
        let cmd = t::with_status(&template);
        let pre = self.port.rx_snapshot_len();
        self.send(&cmd, &format!("{prefix}-probe"), None)?;
        let done = self.finish(pre, &ResultMarks::new(&cmd, &marks), None)?;
        let Some(found) = done.found else {
            // 回顯之前的錯誤是前一筆命令的。
            let shell_error = m::probe_shell_error(m::own_output(&done.text, &cmd, self.re()?), &cmd);
            return Ok(Err(if shell_error { "TRANSFER_PROBE_FAILED" } else { "TRANSFER_TIMEOUT" }));
        };
        let line = result_mark::last_line(&done.text[found.end..]);
        let is_prompt = !line.trim().is_empty() && self.re()?.search(line).is_some();
        self.prompt_line = is_prompt.then(|| line.trim_end().to_string());
        Ok(if found.ok { Ok(["base64", "openssl"][found.mark]) } else { Err(missing) })
    }
}

/// `push_file`：host → target。
pub fn push_file(
    port: &mut dyn TransferPort,
    files: &dyn LocalFiles,
    ids: &mut dyn TransferIds,
    p: &PushParams,
) -> Res<PyDict> {
    if !t::ACK_MODES.contains(&p.ack_mode.as_str()) {
        let mut d = err("INVALID_ARGS");
        d.insert("ack_mode", s(&p.ack_mode));
        return Ok(d);
    }
    if let Some(e) = validate_budget(p.max_console_line_chars) {
        return Ok(e);
    }
    if p.chunk_size <= 0 {
        let mut d = err("INVALID_ARGS");
        d.insert("chunk_size", n(p.chunk_size));
        return Ok(d);
    }
    if !files.is_file(&p.local_path) {
        let mut d = err("LOCAL_FILE_NOT_FOUND");
        d.insert("local_path", s(&p.local_path));
        return Ok(d);
    }
    let supports = port.supports_echo_paced();
    let paced = match p.ack_mode.as_str() {
        "none" => false,
        "echo" if !supports => return Ok(err("ECHO_ACK_UNSUPPORTED")),
        _ => supports,
    };

    let data = files.read_all(&p.local_path).map_err(TransferAbort::LocalIo)?;
    let md5_expected = t::md5_hex(&data);
    let tmp = format!("/tmp/.sw_upload_{}", ids.hex(12));
    let prefix = format!("ft-{}", ids.hex(8));
    let budget = p.max_console_line_chars;

    let fixed = [
        t::checksum_command(&tmp, &prefix),
        t::with_status(&t::mv_command(&tmp, &p.remote_path)),
        t::with_status(&t::cleanup_command(&tmp)),
    ];
    if t::line_budget_exceeded(&fixed.iter().map(String::as_str).collect::<Vec<_>>(), budget) {
        return Ok(line_limit_error(budget));
    }
    if t::line_budget_exceeded(&[t::with_status(&t::decoder_probe_command()).as_str()], budget) {
        return Ok(line_limit_error(budget));
    }

    let raw_capacity: i128;
    if let Some(b) = budget {
        let empties: Vec<String> = t::DECODERS
            .iter()
            .flat_map(|d| [">", ">>"].into_iter().map(move |op| (*d, op)))
            .map(|(d, op)| t::with_status(&t::chunk_command("", d, op, &tmp).expect("固定 decoder")))
            .collect();
        let max_overhead = empties.iter().map(|c| c.len() as i128).max().unwrap_or(0);
        raw_capacity = ((b - max_overhead).div_euclid(4) * 3).max(0);
        // Python 的 `//` 為 floor division；`(b - overhead)` 為負時結果被 max(0) 吸收。
        if t::line_budget_exceeded(&empties.iter().map(String::as_str).collect::<Vec<_>>(), budget) {
            return Ok(line_limit_error(budget));
        }
        if !data.is_empty() && raw_capacity < 1 {
            return Ok(line_limit_error(budget));
        }
    } else {
        raw_capacity = p.chunk_size;
    }

    let mut sess = Session {
        port,
        tag: Tag { prefix: &prefix },
        source: &p.source,
        timeout: p.timeout,
        prompt_regex: &p.prompt_regex,
        prompt_line: None,
    };

    let decoder = match sess.probe(true, &prefix)? {
        Ok(d) => d,
        Err(code) => return Ok(err(code)),
    };

    let effective = p.chunk_size.min(raw_capacity);
    if !data.is_empty() && effective < 1 {
        return Ok(line_limit_error(budget));
    }
    if budget.is_some() {
        let probe_size = (effective.max(0) as usize).min(data.len());
        let probe_chunk = t::b64encode(&vec![0u8; probe_size]);
        let cmds: Vec<String> = [">", ">>"]
            .iter()
            .map(|op| t::with_status(&t::chunk_command(&probe_chunk, decoder, op, &tmp).expect("固定 decoder")))
            .collect();
        if t::line_budget_exceeded(&cmds.iter().map(String::as_str).collect::<Vec<_>>(), budget) {
            return Ok(line_limit_error(budget));
        }
    }

    let chunks = t::split_chunks(&data, effective.max(1) as usize);
    let total = chunks.len();

    for (idx, chunk) in chunks.iter().enumerate() {
        let prog = Some((idx, total));
        let op = if idx == 0 { ">" } else { ">>" };
        let cmd = t::with_status(&t::chunk_command(&t::b64encode(chunk), decoder, op, &tmp).expect("decoder 已探測"));
        if t::line_budget_exceeded(&[cmd.as_str()], budget) {
            sess.cleanup(&tmp, &prefix, None)?;
            return Ok(line_limit_error(budget));
        }
        let pre = sess.port.rx_snapshot_len();
        let cmd_id = format!("{prefix}-{idx}");
        if paced {
            let r = sess
                .port
                .send_command_echo_paced(&cmd, &p.source, Some(&cmd_id), p.echo_slice_size, p.echo_timeout)
                .map_err(|e| sess.tag.with(e, prog))?;
            if !r.ok {
                sess.port.cancel_input_line(&p.source).map_err(|e| sess.tag.with(e, prog))?;
                sess.cleanup(&tmp, &prefix, prog)?;
                let mut d = err_progress("TRANSFER_ECHO_STALL", idx, total);
                d.insert("acked_chars", n(r.acked_chars as i128));
                d.insert("sent_chars", n(r.sent_chars as i128));
                return Ok(d);
            }
        } else {
            sess.send(&cmd, &cmd_id, prog)?;
        }
        let done = sess.finish(pre, &ResultMarks::new(&cmd, &[Mark::Status("SW_XFER_CHUNK_")]), prog)?;
        if !done.ok() {
            // Python 這條 cleanup 拒絕路徑不在 chunk TX 的例外處理器內，不附 chunk 進度。
            sess.cleanup(&tmp, &prefix, None)?;
            let code = if done.found.is_some() { "TARGET_DECODER_FAILED" } else { "TRANSFER_TIMEOUT" };
            return Ok(err_progress(code, idx, total));
        }
    }

    match sess.remote_md5(&tmp, &prefix)? {
        None => {
            sess.cleanup(&tmp, &prefix, None)?;
            return Ok(err("CHECKSUM_VERIFY_FAILED"));
        }
        Some(actual) if actual != md5_expected => {
            sess.cleanup(&tmp, &prefix, None)?;
            let mut d = err("CHECKSUM_MISMATCH");
            d.insert("expected", s(&md5_expected));
            d.insert("actual", s(&actual));
            return Ok(d);
        }
        Some(_) => {}
    }

    let mv = t::with_status(&t::mv_command(&tmp, &p.remote_path));
    if t::line_budget_exceeded(&[mv.as_str()], budget) {
        sess.cleanup(&tmp, &prefix, None)?;
        return Ok(line_limit_error(budget));
    }
    let done = sess.run(&mv, &format!("{prefix}-mv"), "SW_XFER_MV_", None)?;
    if !done.ok() {
        return Ok(err(if done.found.is_some() { "MOVE_FAILED" } else { "MOVE_TIMEOUT" }));
    }

    let mut d = PyDict::new();
    d.insert("ok", PyValue::Bool(true));
    d.insert("bytes", n(data.len() as i128));
    d.insert("chunks", n(total as i128));
    d.insert("md5", s(&md5_expected));
    d.insert("remote_path", s(&p.remote_path));
    Ok(d)
}

/// pull 本體的下場。
enum Pulled {
    /// 看到結束標記；內容為命令送出之後的 RX。
    Received(String),
    EncoderFailed,
    /// 收到一半時 shell 回到 prompt（例如 `session.recover` 送了 Ctrl-C），不會再有結果。
    Interrupted,
    TimedOut,
}

/// 分段收集 pull 的輸出（OD-80）：不依賴 RX 視窗，逐輪把已到達的完整行搬進本地緩衝。做完與否與其他命令用同一個判定
/// （[`ResultMarks`]），每次醒來都先判定再搬移，標記不會因為搬移的位置而漏看。
///
/// 回 [`Pulled::TimedOut`] 表示距上次有效進展已滿 `timeout` 仍沒看到結果（issue 441，BC-46：時限是「多久沒有進展」，
/// 不是總時間；有效進展見 [`PullProgress`]），或自送出起累計已滿總上限 `max(timeout, 600 s)`
/// （[`PULL_RECEIVE_CAP_FLOOR`]）。總上限讓不會結束的來源、停住後週期性出現形如 base64 的行也一定結束，本地緩衝
/// 至多收到「總上限 × 鮑率」；取 max 使任何設定下都不比修正前的總時限早結束。`timeout` 為 0 時不做任何檢查
/// （EVT-D-F1）。
///
/// 等待以 prompt 命中喚醒（結束標記之後就是 prompt），沒命中則每個片段（[`PULL_POLL_SLICE`]）醒來一次。計時以輪詢的
/// 等待片段累計：沒命中 prompt 的等待一律等滿整個片段才返回（`TransferPort::wait_for_regex_from` 只在命中或到期時返回），
/// 所以累計值不會比實際經過的時間長。進展在片段結束時才看到，閒置時間的誤差至多一個片段；最後一個片段截短到剩餘的總上限，
/// 總上限沒有誤差。命中之後還沒做完時改等新的 RX，那段等待以時鐘計時。
/// 取捨：若引擎輪詢慢於視窗被填滿的速度，被修剪的資料會漏掉；這會讓後續 md5 比對失敗
/// （`CHECKSUM_MISMATCH`），不會靜默成功。
fn collect_pull(sess: &mut Session<'_>, pre: u64, marks: &ResultMarks) -> Res<Pulled> {
    let re = sess.re()?;
    let mut acc = String::new();
    let mut offset = pre;
    let mut idle_left = sess.timeout;
    let mut total_left = sess.timeout.max(PULL_RECEIVE_CAP_FLOOR);
    let mut progress = PullProgress::default();
    // 上一輪命中但還沒做完：下一輪改等這個偏移之後的新 RX，不重複命中同一段文字。
    let mut wait_new: Option<u64> = None;
    while !idle_left.is_zero() && !total_left.is_zero() {
        let slice = idle_left.min(total_left).min(PULL_POLL_SLICE);
        let started = sess.port.mono_ns();
        let (hit, by_clock) = match wait_new.take() {
            Some(seen) => {
                sess.wait_re(&op_port::ANY_RX, seen, slice, None)?;
                (false, true)
            }
            None => {
                let hit = sess.wait_re(re, offset, slice, None)?;
                (hit, hit)
            }
        };
        let elapsed = Duration::from_nanos(sess.port.mono_ns().saturating_sub(started));
        let waited = if by_clock { elapsed } else { slice };
        let seen = sess.port.rx_snapshot_len();
        let text = sess.port.rx_text_from(offset);
        if let Some(found) = marks.find(&text) {
            let left = idle_left.min(total_left).saturating_sub(waited);
            acc.push_str(&sess.await_prompt(offset, marks, (text, seen, found), left, None)?);
            return Ok(if found.ok { Pulled::Received(acc) } else { Pulled::EncoderFailed });
        }
        // 開始標記之後命令已在執行，之前遲到的 prompt 不會再出現；還沒走完的最後一行就是這個 shell 的 prompt 時，命令已經
        // 結束。只命中 prompt 樣式不算：log 收到一半（例如 `<6>`）也可能命中。
        let line = result_mark::last_line(&text);
        let at_prompt = sess.prompt_line.as_deref().is_some_and(|known| line.starts_with(known));
        if at_prompt && (progress.begun || text.contains(t::SENTINEL_BEGIN)) && re.search(line).is_some() {
            return Ok(Pulled::Interrupted);
        }
        wait_new = hit.then_some(seen);
        // 只搬到最後一個換行：未完成的行與可能被切開的標記留在視窗內，下一輪重讀。
        let keep = match text.rfind('\n') {
            Some(i) => i + 1,
            None if text.chars().count() > PULL_FORCE_DRAIN_CHARS => {
                let tail = text.char_indices().rev().nth(result_mark::PULL_MARK_MAX - 1);
                tail.map_or(0, |(at, _)| at)
            }
            None => 0,
        };
        let moved = &text[..keep];
        if progress.feed(moved) {
            idle_left = sess.timeout;
        } else {
            idle_left = idle_left.saturating_sub(waited);
        }
        total_left = total_left.saturating_sub(waited);
        acc.push_str(moved);
        offset += moved.chars().count() as u64;
    }
    Ok(Pulled::TimedOut)
}

/// issue 441（BC-46 P2）：pull 接收階段的「有效進展」判定，只看每輪新搬進本地緩衝的文字，不另外配置記憶體。
///
/// 有效進展＝含開始或結束標記的行，或位於兩標記之間、形如 base64 內容的行。其他輸出（kernel log、prompt 重畫、
/// 別的程式輸出）不算：開始標記之前與結束標記之後的任何行，以及本體中含 base64 字母表以外字元的行。命令回顯以
/// 引號拆開標記（`'===SW_XFER_'BEGIN'==='`），不含完整標記，不會被當成開始。
///
/// 本體中剛好形如 base64 的 log 行會被當成進展而延長等待，至多到接收階段的總上限；它同時會混進內容，之後的
/// 解碼或 md5 比對失敗，不會靜默成功。本判定只決定「何時放棄等待」，成功與否仍由標記之間的完整內容與 md5 決定（P3）。
#[derive(Default)]
struct PullProgress {
    /// 已看到開始標記、尚未看到結束標記。
    in_body: bool,
    /// 看過開始標記：命令已在執行。
    begun: bool,
}

impl PullProgress {
    /// `moved` 由完整行組成；最後一段沒有換行時是強制搬走的超長片段。回傳其中是否有有效進展。
    fn feed(&mut self, moved: &str) -> bool {
        let mut progressed = false;
        for piece in moved.split_inclusive('\n') {
            let begin = piece.rfind(t::SENTINEL_BEGIN);
            let end = piece.rfind(t::SENTINEL_END);
            if begin.is_some() || end.is_some() {
                self.begun |= begin.is_some();
                // 同一行兩者都有時以較後出現者為準（與 `extract_between_sentinels` 取最後一組標記一致）。
                self.in_body = match (begin, end) {
                    (Some(b), Some(e)) => b > e,
                    (Some(_), None) => true,
                    _ => false,
                };
                progressed = true;
            } else if self.in_body && looks_like_base64(piece) {
                progressed = true;
            }
        }
        progressed
    }
}

/// 一段輸出是否形如 encoder 的 base64 內容：去掉前後空白後非空，只含 base64 字母表，`=` 只在結尾且至多 2 個。
/// 完整的行（`base64`／`openssl enc -base64` 逐行輸出完整的 4 字元組）另須長度為 4 的倍數；強制搬走的無換行片段
/// 可能在任意位置切開，不檢查長度。
fn looks_like_base64(piece: &str) -> bool {
    let complete = piece.ends_with('\n');
    let body = piece.trim_matches(sw_proto::pycompat::py_is_space);
    let data = body.trim_end_matches('=');
    let pad = body.len() - data.len();
    !body.is_empty()
        && pad <= 2
        && data
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
        && (!complete || body.len() % 4 == 0)
}

/// `pull_file`：target → host。
pub fn pull_file(
    port: &mut dyn TransferPort,
    files: &dyn LocalFiles,
    ids: &mut dyn TransferIds,
    p: &PullParams,
) -> Res<PyDict> {
    let local_path = match &p.local_path {
        Some(l) => l.clone(),
        None => basename(p.path_flavor, &p.remote_path),
    };
    if let Some(e) = validate_budget(p.max_console_line_chars) {
        return Ok(e);
    }
    let prefix = format!("ft-{}", ids.hex(8));
    let budget = p.max_console_line_chars;

    let md5_cmd = t::checksum_command(&p.remote_path, &prefix);
    let probe_cmd = t::with_status(&t::encoder_probe_command());
    if t::line_budget_exceeded(&[probe_cmd.as_str(), md5_cmd.as_str()], budget) {
        return Ok(line_limit_error(budget));
    }
    let candidates: Vec<String> = t::ENCODERS
        .iter()
        .map(|e| t::pull_command(&p.remote_path, e).expect("固定 encoder"))
        .collect();
    if t::line_budget_exceeded(&candidates.iter().map(String::as_str).collect::<Vec<_>>(), budget) {
        return Ok(line_limit_error(budget));
    }

    let mut sess = Session {
        port,
        tag: Tag { prefix: &prefix },
        source: &p.source,
        timeout: p.timeout,
        prompt_regex: &p.prompt_regex,
        prompt_line: None,
    };

    let encoder = match sess.probe(false, &prefix)? {
        Ok(e) => e,
        Err(code) => return Ok(err(code)),
    };

    let cmd = t::pull_command(&p.remote_path, encoder).expect("encoder 已探測");
    if t::line_budget_exceeded(&[cmd.as_str()], budget) {
        return Ok(line_limit_error(budget));
    }
    let pre = sess.port.rx_snapshot_len();
    sess.send(&cmd, &format!("{prefix}-b64"), None)?;
    let raw = match collect_pull(&mut sess, pre, &ResultMarks::new(&cmd, &result_mark::PULL_MARKS))? {
        Pulled::Received(raw) => raw,
        Pulled::EncoderFailed => return Ok(err("TARGET_ENCODER_FAILED")),
        Pulled::Interrupted => return Ok(err("PULL_PARSE_FAILED")),
        Pulled::TimedOut => return Ok(err("TRANSFER_TIMEOUT")),
    };

    let Some(b64) = m::extract_between_sentinels(&raw, Some(&cmd)) else {
        return Ok(err("PULL_PARSE_FAILED"));
    };

    // `base64.b64decode(str)`：含非 ASCII → ValueError；其餘非字母表字元丟棄，padding 錯誤 → binascii.Error。
    if !b64.is_ascii() {
        return Ok(err("BASE64_DECODE_FAILED"));
    }
    let Ok(data) = a2b_base64_lenient(b64.as_bytes()) else {
        return Ok(err("BASE64_DECODE_FAILED"));
    };

    let md5_local = t::md5_hex(&data);
    let Some(md5_remote) = sess.remote_md5(&p.remote_path, &prefix)? else {
        return Ok(err("CHECKSUM_VERIFY_FAILED"));
    };
    if md5_remote != md5_local {
        let mut d = err("CHECKSUM_MISMATCH");
        d.insert("expected", s(&md5_remote));
        d.insert("actual", s(&md5_local));
        return Ok(d);
    }

    files.write_truncate(&local_path, &data).map_err(TransferAbort::LocalIo)?;

    let mut d = PyDict::new();
    d.insert("ok", PyValue::Bool(true));
    d.insert("bytes", n(data.len() as i128));
    d.insert("md5", s(&md5_local));
    d.insert("local_path", s(&local_path));
    Ok(d)
}
