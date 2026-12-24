//! daemon 控制平面記錄（issue 171；規則見 rulings v053「issue 171」表 L1～L9）。
//!
//! - 等級：全域原子值，預設 WARNING；[`enabled`] 只做一次原子讀取（L7）。
//! - 出口：stderr（新增記錄為 `<LEVEL> <id> k=v…`，既有訊息原樣）與檔案 sink（`<STATE_DIR>/serialwrapd.log`，
//!   0600、4 MiB 一代輪替）。檔案 sink 只由產品 `run()` 安裝；時間與檔案操作經 `Clock`／`FsOps`。
//! - 記錄規格：[`RECORDS`] 與 `contracts/daemon_logging.yaml` 的 `rust_records` 一一對應（L9）。
//! - 內容限制（L6）：記錄點只帶 COM、by-id、路徑、session id、method 與錯誤碼；字串值經 [`Q`]／[`Code`] 跳脫或過濾。

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use sw_pal::traits::{AppendFile, Clock, DeviceInfo, FsOps, PalError, PalErrorKind, PalResult};

/// 等級環境變數（L2）。
pub const LEVEL_ENV: &str = "SERIALWRAP_LOG_LEVEL";
/// 記錄檔名（L3；位於 state dir）。
pub const LOG_FILE_NAME: &str = "serialwrapd.log";
/// 輪替後保留的上一代檔名後綴（只留一代）。
pub const ROTATED_SUFFIX: &str = ".1";
/// 記錄檔大小上限（L3：4 MiB）。
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// 單筆記錄上限（超過截斷）。
pub const MAX_RECORD_BYTES: usize = 8 * 1024;
/// 記錄檔權限（L3：0600）。
pub const FILE_MODE: u32 = 0o600;
/// 寫入失敗後再嘗試開檔的間隔。
pub const RETRY_AFTER_NS: u64 = 5_000_000_000;

/// [`Q`] 顯示的字元上限。
const Q_MAX_CHARS: usize = 256;
/// [`Code`] 顯示的字元上限。
const CODE_MAX_CHARS: usize = 64;

/// 記錄等級（數值同 Python `logging`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Level {
    Debug = 10,
    Info = 20,
    Warning = 30,
    Error = 40,
}

impl Level {
    /// 等級名稱（記錄行使用）。
    pub const fn as_str(self) -> &'static str {
        match self {
            Level::Debug => "DEBUG",
            Level::Info => "INFO",
            Level::Warning => "WARNING",
            Level::Error => "ERROR",
        }
    }

    fn from_u8(v: u8) -> Level {
        match v {
            10 => Level::Debug,
            20 => Level::Info,
            40 => Level::Error,
            _ => Level::Warning,
        }
    }
}

/// `SERIALWRAP_LOG_LEVEL` 解析結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LevelSetting {
    /// 未設定、空字串或只有空白。
    Unset,
    Valid(Level),
    /// 非四個名稱之一（呼叫端退回 WARNING 並記一筆 WARNING，不轉述原值）。
    Invalid,
}

/// 解析等級（L2）：去頭尾空白、不分大小寫比對四個名稱。
pub fn parse_level(raw: Option<&str>) -> LevelSetting {
    let Some(raw) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return LevelSetting::Unset;
    };
    let level = [Level::Error, Level::Warning, Level::Info, Level::Debug]
        .into_iter()
        .find(|l| raw.eq_ignore_ascii_case(l.as_str()));
    level.map_or(LevelSetting::Invalid, LevelSetting::Valid)
}

static LEVEL: AtomicU8 = AtomicU8::new(Level::Warning as u8);
static FILE_SINK: RwLock<Option<Arc<FileSink>>> = RwLock::new(None);

/// 設定全域等級。
pub fn set_level(level: Level) {
    LEVEL.store(level as u8, Ordering::Relaxed);
}

/// 目前全域等級。
pub fn level() -> Level {
    Level::from_u8(LEVEL.load(Ordering::Relaxed))
}

/// 等級是否啟用（L7：只做一次原子讀取）。
#[inline]
pub fn enabled(level: Level) -> bool {
    #[cfg(feature = "test-fakes")]
    counters::LEVEL_READS.fetch_add(1, Ordering::Relaxed);
    level as u8 >= LEVEL.load(Ordering::Relaxed)
}

/// 一筆記錄的規格（L9：與 `contracts/daemon_logging.yaml` 的 `rust_records` 一一對應）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordSpec {
    pub id: &'static str,
    pub level: Level,
}

const fn spec(id: &'static str, level: Level) -> RecordSpec {
    RecordSpec { id, level }
}

/// 全部新增記錄（順序同契約）。
pub const RECORDS: &[RecordSpec] = &[
    spec("log_level_invalid", Level::Warning),
    spec("daemon_start", Level::Info),
    spec("daemon_lock", Level::Info),
    spec("daemon_listening", Level::Info),
    spec("daemon_stopping", Level::Info),
    spec("daemon_stop", Level::Info),
    spec("session_state", Level::Info),
    spec("session_gate", Level::Info),
    spec("device_added", Level::Info),
    spec("device_removed", Level::Info),
    spec("device_changed", Level::Info),
    spec("rpc", Level::Debug),
    spec("rpc_conn_open", Level::Debug),
    spec("rpc_conn_close", Level::Debug),
    spec("reprobe_scheduled", Level::Debug),
];

/// 寫出一筆新增記錄（由 `dlog` 巨集在等級啟用後呼叫；格式化只做一次，檔案與 stderr 共用）。
pub fn emit(level: Level, id: &str, args: fmt::Arguments<'_>) {
    let body = record(id, args);
    write_record(level, &body);
}

/// `<id>[ <args>]`，保證單行、不超過上限。
fn record(id: &str, args: fmt::Arguments<'_>) -> String {
    #[cfg(feature = "test-fakes")]
    counters::FORMATS.fetch_add(1, Ordering::Relaxed);
    let mut body = String::with_capacity(96);
    body.push_str(id);
    if args.as_str() != Some("") {
        body.push(' ');
        let _ = body.write_fmt(args);
    }
    if body.contains(['\n', '\r']) {
        body = body.replace('\n', "\\n").replace('\r', "\\r");
    }
    truncate_at_char(&mut body, MAX_RECORD_BYTES);
    body
}

/// 新增記錄：檔案 sink 先寫，再寫 stderr（`<LEVEL> <body>`）。
fn write_record(level: Level, body: &str) {
    if let Some(sink) = file_sink() {
        sink.write_record(level, body);
    }
    let mut line = String::with_capacity(body.len() + 9);
    line.push_str(level.as_str());
    line.push(' ');
    line.push_str(body);
    line.push('\n');
    write_stderr(line.as_bytes());
}

/// 既有的單行訊息：stderr 與改版前逐位元組相同（`msg` + 換行），另寫一份到記錄檔；不受等級過濾。
pub fn line(level: Level, msg: &str) {
    if let Some(sink) = file_sink() {
        sink.write_record(level, msg);
    }
    let mut out = String::with_capacity(msg.len() + 1);
    out.push_str(msg);
    out.push('\n');
    write_stderr(out.as_bytes());
}

/// 既有的單行訊息，但記錄檔只寫 `file_msg`（例如 panic：訊息本文可能轉述任意資料，記錄檔只留位置，L6）。
pub fn line_with_file_text(level: Level, msg: &str, file_msg: &str) {
    if let Some(sink) = file_sink() {
        sink.write_record(level, file_msg);
    }
    let mut out = String::with_capacity(msg.len() + 1);
    out.push_str(msg);
    out.push('\n');
    write_stderr(out.as_bytes());
}

/// 既有的多行 stderr 文字：stderr 原樣寫出，記錄檔逐行加前綴；不受等級過濾。
pub fn text(level: Level, s: &str) {
    if let Some(sink) = file_sink() {
        sink.write_record(level, s);
    }
    write_stderr(s.as_bytes());
}

/// 一次寫入 stderr（持鎖，與其他 Rust 寫入者不交錯）；寫失敗不影響呼叫端。
fn write_stderr(bytes: &[u8]) {
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(bytes);
    let _ = err.flush();
}

fn truncate_at_char(s: &mut String, max: usize) {
    if s.len() > max {
        let mut cut = max;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
    }
}

/// 記錄一筆新增記錄；等級未啟用時不格式化、不配置（L7）。
///
/// 第一個參數為 [`Level`]，第二個為 [`RECORDS`] 中的 id 字串常值，其後為欄位的格式字串與參數。
#[macro_export]
macro_rules! dlog {
    ($level:expr, $id:literal) => {
        if $crate::daemon_log::enabled($level) {
            $crate::daemon_log::emit($level, $id, ::core::format_args!(""));
        }
    };
    ($level:expr, $id:literal, $($arg:tt)+) => {
        if $crate::daemon_log::enabled($level) {
            $crate::daemon_log::emit($level, $id, ::core::format_args!($($arg)+));
        }
    };
}

/// 寫入失敗提示的出口（預設 stderr）。
pub type NoticeFn = Arc<dyn Fn(&str) + Send + Sync>;

/// [`FileSink`] 選項。
#[derive(Clone)]
pub struct SinkOptions {
    pub max_bytes: u64,
    pub retry_after_ns: u64,
    pub notice: Option<NoticeFn>,
}

impl Default for SinkOptions {
    fn default() -> Self {
        SinkOptions {
            max_bytes: MAX_FILE_BYTES,
            retry_after_ns: RETRY_AFTER_NS,
            notice: None,
        }
    }
}

/// 記錄檔 sink（L3）：第一次寫入時開檔；寫入、輪替皆在同一把鎖內完成，多執行緒不交錯。
///
/// 失敗（開檔、收緊權限、輪替、寫入）時放掉 handle，於 `retry_after_ns` 內不再嘗試（不拖慢呼叫端），
/// 並只提示一次；之後恢復寫入不另提示。
pub struct FileSink {
    path: PathBuf,
    rotated: PathBuf,
    fs: Arc<dyn FsOps>,
    clock: Arc<dyn Clock>,
    max_bytes: u64,
    retry_after_ns: u64,
    notice: Option<NoticeFn>,
    rotation_allowed: AtomicBool,
    noticed: AtomicBool,
    state: Mutex<SinkState>,
}

#[derive(Default)]
struct SinkState {
    handle: Option<Box<dyn AppendFile>>,
    size: u64,
    retry_at: Option<u64>,
}

impl FileSink {
    pub fn new(path: PathBuf, fs: Arc<dyn FsOps>, clock: Arc<dyn Clock>) -> FileSink {
        FileSink::with_options(path, fs, clock, SinkOptions::default())
    }

    pub fn with_options(
        path: PathBuf,
        fs: Arc<dyn FsOps>,
        clock: Arc<dyn Clock>,
        opts: SinkOptions,
    ) -> FileSink {
        let mut rotated = path.clone().into_os_string();
        rotated.push(ROTATED_SUFFIX);
        FileSink {
            path,
            rotated: PathBuf::from(rotated),
            fs,
            clock,
            max_bytes: opts.max_bytes,
            retry_after_ns: opts.retry_after_ns,
            notice: opts.notice,
            rotation_allowed: AtomicBool::new(false),
            noticed: AtomicBool::new(false),
            state: Mutex::new(SinkState::default()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn rotated_path(&self) -> PathBuf {
        self.rotated.clone()
    }

    /// 取得實例鎖後才允許輪替（鎖前另一個 daemon 可能正在寫同一檔）。
    pub fn allow_rotation(&self) {
        self.rotation_allowed.store(true, Ordering::SeqCst);
    }

    /// 寫一筆（`body` 不含時間與等級；多行時逐行加前綴，結尾換行不另成一行）。
    pub fn write_record(&self, level: Level, body: &str) {
        let bytes = self.format_lines(level, body);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = st.retry_at {
            if self.clock.mono_ns() < at {
                return;
            }
            st.retry_at = None;
        }
        if let Err(e) = self.write_locked(&mut st, bytes.as_bytes()) {
            st.handle = None;
            st.retry_at = Some(self.clock.mono_ns().saturating_add(self.retry_after_ns));
            drop(st);
            self.notify(&e);
        }
    }

    /// 停止輪替（釋放實例鎖之前呼叫：之後另一個 daemon 可能寫同一檔）。
    pub fn forbid_rotation(&self) {
        self.rotation_allowed.store(false, Ordering::SeqCst);
    }

    /// 等目前已送出的記錄處理完（寫入或捨棄），最多等 `timeout`；回傳是否處理完。
    pub fn flush(&self, _timeout: Duration) -> bool {
        true
    }

    /// 已發出的寫入失敗提示數（0 或 1）。
    pub fn notices(&self) -> usize {
        usize::from(self.noticed.load(Ordering::SeqCst))
    }

    fn format_lines(&self, level: Level, body: &str) -> String {
        let ts = self.timestamp();
        let body = body.strip_suffix('\n').unwrap_or(body);
        let mut cut = body.len().min(MAX_RECORD_BYTES);
        while !body.is_char_boundary(cut) {
            cut -= 1;
        }
        let body = &body[..cut];
        let mut out = String::with_capacity(body.len() + 48);
        for line in body.split('\n') {
            out.push_str(&ts);
            out.push(' ');
            out.push_str(level.as_str());
            out.push(' ');
            out.push_str(line.strip_suffix('\r').unwrap_or(line));
            out.push('\n');
        }
        out
    }

    /// `YYYY-MM-DDTHH:MM:SS.mmm±HH:MM`（本地時間）。
    fn timestamp(&self) -> String {
        let us = self.clock.wall_unix_us();
        let off = self.clock.local_utc_offset_s();
        let base = sw_proto::pycompat::strftime_local(us, off, "%Y-%m-%dT%H:%M:%S");
        let ms = us.rem_euclid(1_000_000) / 1_000;
        let sign = if off < 0 { '-' } else { '+' };
        let a = off.unsigned_abs();
        format!("{base}.{ms:03}{sign}{:02}:{:02}", a / 3600, (a % 3600) / 60)
    }

    fn write_locked(&self, st: &mut SinkState, bytes: &[u8]) -> PalResult<()> {
        if st.handle.is_none() {
            self.open_locked(st)?;
        }
        let len = bytes.len() as u64;
        if self.rotation_allowed.load(Ordering::SeqCst)
            && st.size > 0
            && st.size.saturating_add(len) > self.max_bytes
        {
            // 先關閉本代 handle 再改名（Windows 不可改名開啟中的檔案）；`replace` 覆蓋舊的上一代。
            st.handle = None;
            self.fs.replace(&self.path, &self.rotated)?;
            self.open_locked(st)?;
        }
        let handle = st
            .handle
            .as_mut()
            .ok_or_else(|| PalError::plain(PalErrorKind::Io, "記錄檔未開啟"))?;
        handle.write_all_flush(bytes)?;
        st.size = st.size.saturating_add(len);
        Ok(())
    }

    /// 開檔：不存在時以 0600 建立；存在時須為一般檔案（目錄等拒絕，不改其權限），並收緊為 0600。
    fn open_locked(&self, st: &mut SinkState) -> PalResult<()> {
        if self.fs.exists(&self.path) || self.fs.is_dir(&self.path) {
            if !self.fs.is_file(&self.path) {
                return Err(PalError::plain(PalErrorKind::InvalidInput, "不是一般檔案"));
            }
            self.fs.set_mode(&self.path, FILE_MODE)?;
        } else {
            self.fs.atomic_write(&self.path, b"", Some(FILE_MODE))?;
        }
        let handle = self.fs.open_append(&self.path)?;
        st.size = self.fs.file_size(&self.path)?.unwrap_or(0);
        st.handle = Some(handle);
        Ok(())
    }

    fn notify(&self, e: &PalError) {
        if self.noticed.swap(true, Ordering::SeqCst) {
            return;
        }
        let msg = format!(
            "serialwrapd: 無法寫入記錄檔 {}：{}（記錄仍寫 stderr；本提示只出現一次）",
            self.path.display(),
            e.py_message
        );
        match &self.notice {
            Some(f) => f(&msg),
            None => {
                let mut line = msg;
                line.push('\n');
                write_stderr(line.as_bytes());
            }
        }
    }
}

/// state dir 下的記錄檔路徑。
pub fn log_path(state_dir: &Path) -> PathBuf {
    state_dir.join(LOG_FILE_NAME)
}

/// 安裝全域記錄檔 sink（只由產品 `run()` 呼叫）。
pub fn install_file_sink(sink: Arc<FileSink>) {
    *FILE_SINK.write().unwrap_or_else(|e| e.into_inner()) = Some(sink);
}

/// 移除全域記錄檔 sink。
pub fn clear_file_sink() -> Option<Arc<FileSink>> {
    FILE_SINK.write().unwrap_or_else(|e| e.into_inner()).take()
}

/// 目前的全域記錄檔 sink。
pub fn file_sink() -> Option<Arc<FileSink>> {
    FILE_SINK.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// 等全域記錄檔 sink 處理完已送出的記錄，最多等 `timeout`；未安裝時直接成立。
pub fn flush(timeout: Duration) -> bool {
    file_sink().is_none_or(|sink| sink.flush(timeout))
}

/// 加引號並跳脫控制字元的顯示（L6：只用於允許記錄的識別值，例如路徑與 by-id）。
pub struct Q<'a>(pub &'a str);

impl fmt::Display for Q<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_char('"')?;
        for (n, ch) in self.0.chars().enumerate() {
            if n >= Q_MAX_CHARS {
                f.write_char('…')?;
                break;
            }
            match ch {
                '"' => f.write_str("\\\"")?,
                '\\' => f.write_str("\\\\")?,
                '\n' => f.write_str("\\n")?,
                '\r' => f.write_str("\\r")?,
                '\t' => f.write_str("\\t")?,
                c if (c as u32) < 0x20 || c as u32 == 0x7f => write!(f, "\\x{:02x}", c as u32)?,
                c => f.write_char(c)?,
            }
        }
        f.write_char('"')
    }
}

/// 代碼顯示：只保留 `[A-Za-z0-9_.:/-]`（其他字元顯示為 `?`），空值為 `-`，上限 64 字元。
pub struct Code<'a>(pub &'a str);

impl fmt::Display for Code<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return f.write_char('-');
        }
        for ch in self.0.chars().take(CODE_MAX_CHARS) {
            let keep = ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | ':' | '/' | '-');
            f.write_char(if keep { ch } else { '?' })?;
        }
        Ok(())
    }
}

/// 代碼的第一段（第一個 `:` 或空白之前）；用於 last_error 等可能帶細節的代碼，細節不轉述。
pub struct CodeHead<'a>(pub &'a str);

impl fmt::Display for CodeHead<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let head = self
            .0
            .split(|c: char| c == ':' || c.is_whitespace())
            .next()
            .unwrap_or("");
        Code(head).fmt(f)
    }
}

/// session 在記錄上可觀察的狀態（L4：狀態與閘門；L5：reprobe 排程）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SessionLogView {
    pub state: &'static str,
    pub quiet: bool,
    pub boot_evidence: bool,
    pub reconfirm: bool,
    pub bootloader: bool,
    pub reprobe_at: Option<u64>,
    pub reprobe_attempts: u32,
}

/// 前後差異轉成的記錄（純函式；`reason` 為 last_error 代碼，只取第一段）。
pub fn session_change_records(
    com: &str,
    sid: &str,
    before: &SessionLogView,
    after: &SessionLogView,
    event: &str,
    reason: Option<&str>,
    now: u64,
) -> Vec<(Level, String)> {
    let mut out = Vec::new();
    if before == after {
        return out;
    }
    if before.state != after.state {
        out.push((
            Level::Info,
            record(
                "session_state",
                format_args!(
                    "com={} sid={} from={} to={} event={} reason={}",
                    Code(com),
                    Code(sid),
                    Code(before.state),
                    Code(after.state),
                    Code(event),
                    CodeHead(reason.unwrap_or(""))
                ),
            ),
        ));
    }
    let gates = [
        ("quiet", before.quiet, after.quiet),
        ("boot_evidence", before.boot_evidence, after.boot_evidence),
        ("reconfirm", before.reconfirm, after.reconfirm),
        ("bootloader", before.bootloader, after.bootloader),
    ];
    for (gate, was, now_on) in gates {
        if was != now_on {
            out.push((
                Level::Info,
                record(
                    "session_gate",
                    format_args!(
                        "com={} gate={gate} action={} event={}",
                        Code(com),
                        if now_on { "enter" } else { "exit" },
                        Code(event)
                    ),
                ),
            ));
        }
    }
    if before.reprobe_at != after.reprobe_at {
        if let Some(at) = after.reprobe_at {
            out.push((
                Level::Debug,
                record(
                    "reprobe_scheduled",
                    format_args!(
                        "com={} attempt={} in_ms={}",
                        Code(com),
                        after.reprobe_attempts,
                        at.saturating_sub(now) / 1_000_000
                    ),
                ),
            ));
        }
    }
    out
}

/// 寫出 session 差異記錄（呼叫端已確認 INFO 啟用）。DEBUG 未啟用時先去掉重探欄位的差異，
/// 只有重探變化的事件因此不格式化、不配置（L7）。
pub fn log_session_changes(
    com: &str,
    sid: &str,
    before: &SessionLogView,
    after: &SessionLogView,
    event: &str,
    reason: Option<&str>,
    now: u64,
) {
    if before == after {
        return;
    }
    let mut after = *after;
    if !enabled(Level::Debug) {
        after.reprobe_at = before.reprobe_at;
        after.reprobe_attempts = before.reprobe_attempts;
    }
    for (level, body) in session_change_records(com, sid, before, &after, event, reason, now) {
        write_record(level, &body);
    }
}

/// 裝置出現／消失／改指（純函式；by-id 與裝置路徑允許記錄）。
pub fn device_change_records(
    prev: &BTreeMap<String, DeviceInfo>,
    new: &BTreeMap<String, DeviceInfo>,
) -> Vec<(Level, String)> {
    let mut out = Vec::new();
    for (by_id, old) in prev {
        match new.get(by_id) {
            None => out.push((
                Level::Info,
                record("device_removed", format_args!("by_id={}", Q(by_id))),
            )),
            Some(cur) if cur.real_path != old.real_path => out.push((
                Level::Info,
                record(
                    "device_changed",
                    format_args!("by_id={} path={}", Q(by_id), Q(&cur.real_path)),
                ),
            )),
            Some(_) => {}
        }
    }
    for (by_id, cur) in new {
        if !prev.contains_key(by_id) {
            out.push((
                Level::Info,
                record(
                    "device_added",
                    format_args!("by_id={} path={}", Q(by_id), Q(&cur.real_path)),
                ),
            ));
        }
    }
    out
}

/// 寫出裝置差異記錄（呼叫端已確認 INFO 啟用）。
pub fn log_device_changes(prev: &BTreeMap<String, DeviceInfo>, new: &BTreeMap<String, DeviceInfo>) {
    for (level, body) in device_change_records(prev, new) {
        write_record(level, &body);
    }
}

/// 測試計數（只在 test-fakes 建置存在；L7 以計數判定）。
#[cfg(feature = "test-fakes")]
pub mod counters {
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(super) static LEVEL_READS: AtomicU64 = AtomicU64::new(0);
    pub(super) static FORMATS: AtomicU64 = AtomicU64::new(0);

    /// `enabled()` 的呼叫次數。
    pub fn level_reads() -> u64 {
        LEVEL_READS.load(Ordering::SeqCst)
    }

    /// 記錄格式化次數。
    pub fn formats() -> u64 {
        FORMATS.load(Ordering::SeqCst)
    }
}
