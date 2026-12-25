//! daemon 控制平面記錄（issue 171；規則見 rulings v053「issue 171」表 L1～L9）。
//!
//! - 等級：全域原子值，預設 WARNING；[`enabled`] 只做一次原子讀取（L7）。
//! - 出口：stderr（新增記錄為 `<LEVEL> <id> k=v…`，既有訊息原樣）與檔案 sink（`<STATE_DIR>/serialwrapd.log`，
//!   0600、4 MiB 一代輪替）。檔案 sink 只由產品 `run()` 安裝；時間與檔案操作經 `Clock`／`FsOps`。
//!   檔案 I/O 全部在 sink 自己的執行緒：呼叫端（RPC、RX、actor）只格式化並放進有界佇列，不等磁碟（L3）。
//! - 記錄規格：[`RECORDS`] 與 `contracts/daemon_logging.yaml` 的 `rust_records` 一一對應（L9）。
//! - 內容限制（L6）：記錄點只帶 COM、by-id、路徑、session id、method 與錯誤碼；字串值經 [`Q`]／[`Code`] 跳脫或過濾。

use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};
use std::fmt::{self, Write as _};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, RwLock};
use std::time::{Duration, Instant};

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
/// 等待寫檔的佇列上限（位元組，每筆另計 [`RECORD_OVERHEAD`]）；磁碟停住時記憶體用量以此為界。
pub const MAX_QUEUE_BYTES: usize = 1024 * 1024;
/// INFO／DEBUG 可用的佇列額度；其餘留給 WARNING 以上，大量低等級記錄不會擠掉警告。
const LOW_LEVEL_QUEUE_BYTES: usize = MAX_QUEUE_BYTES / 4 * 3;
/// 等待寫出到 stderr 的佇列上限（位元組，每筆另計 [`RECORD_OVERHEAD`]）；stderr 管線塞滿時記憶體用量以此為界（FR-io-04）。
pub const STDERR_MAX_QUEUE_BYTES: usize = 256 * 1024;
/// 佇列中每筆記錄的固定開銷估計。
const RECORD_OVERHEAD: usize = 64;
/// 佇列清空後保留的容量上限（筆）；超過即釋放。
const IDLE_QUEUE_CAPACITY: usize = 64;
/// 啟動失敗訊息寫檔的等待上限（見 [`fatal`]）。
const FATAL_FLUSH: Duration = Duration::from_secs(1);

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
static STDERR_SINK: RwLock<Option<Arc<StderrSink>>> = RwLock::new(None);
static DEFAULT_STDERR: OnceLock<Arc<StderrSink>> = OnceLock::new();

thread_local! {
    /// 防止 `daemon-stderr` 寫入執行緒內發生 panic 觸發 hook 後再次遞迴入佇。
    static IN_STDERR_WRITER: Cell<bool> = const { Cell::new(false) };
}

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

/// 新增記錄：檔案 sink 與 stderr 寫入端各自以獨立有界佇列非同步處理，不阻塞呼叫端（FR-io-04）。
fn write_record(level: Level, body: &str) {
    if let Some(sink) = file_sink() {
        sink.write_record(level, body);
    }
    let mut line = String::with_capacity(body.len() + 9);
    line.push_str(level.as_str());
    line.push(' ');
    line.push_str(body);
    line.push('\n');
    stderr_sink().write_line(level, line);
}

/// 既有的單行訊息：stderr 與改版前逐位元組相同（`msg` + 換行），另寫一份到記錄檔；不受等級過濾。
pub fn line(level: Level, msg: &str) {
    if let Some(sink) = file_sink() {
        sink.write_record(level, msg);
    }
    let mut out = String::with_capacity(msg.len() + 1);
    out.push_str(msg);
    out.push('\n');
    stderr_sink().write_line(level, out);
}

/// 既有的單行訊息，但記錄檔只寫 `file_msg`（例如 panic：訊息本文可能轉述任意資料，記錄檔只留位置，L6）。
pub fn line_with_file_text(level: Level, msg: &str, file_msg: &str) {
    if let Some(sink) = file_sink() {
        sink.write_record(level, file_msg);
    }
    let mut out = String::with_capacity(msg.len() + 1);
    out.push_str(msg);
    out.push('\n');
    stderr_sink().write_line(level, out);
}

/// 啟動失敗、行程即將結束的 ERROR：`stderr_text` 原樣寫 stderr（含換行），`file_text` 寫記錄檔。
///
/// 先等記錄檔寫完並有界沖刷先前的 stderr 佇列（共用 [`FATAL_FLUSH`] 上限）再同步寫出 `stderr_text`：
/// 記錄檔無法寫入的提示與前置警告因此維持原順序排在失敗原因之前，stderr 最後一行仍是失敗原因（L1、FR-io-04）。
/// 只用在啟動主流程，不得由 RPC、RX、actor 呼叫。
pub fn fatal(stderr_text: &str, file_text: &str) {
    let deadline = Instant::now() + FATAL_FLUSH;
    if let Some(sink) = file_sink() {
        sink.write_record(Level::Error, file_text);
        let _ = sink.flush(deadline.saturating_duration_since(Instant::now()));
    }
    let err_sink = stderr_sink();
    let _ = err_sink.flush(deadline.saturating_duration_since(Instant::now()));
    err_sink.write_sync(stderr_text.as_bytes());
}

/// 直接同步寫入 OS stderr（持鎖，不交錯；寫失敗不影響呼叫端，也不會因 BrokenPipe 觸發 panic hook）。
fn write_os_stderr(bytes: &[u8]) {
    use std::io::Write as _;
    let mut err = std::io::stderr().lock();
    let _ = err.write_all(bytes);
    let _ = err.flush();
}

/// 預設 stderr 寫入端：測試建置改走 `eprint!`（libtest 只攔得到它，避免干擾測試輸出），產品建置走 OS stderr。
/// 產品 daemon 行程（`daemon_main::run`）一律安裝 [`StderrSink::new_os`]，直接走 OS stderr。
#[cfg(any(test, feature = "test-fakes"))]
fn write_default_stderr(bytes: &[u8]) {
    let text = String::from_utf8_lossy(bytes);
    let _ = std::panic::catch_unwind(|| eprint!("{text}"));
}

#[cfg(not(any(test, feature = "test-fakes")))]
fn write_default_stderr(bytes: &[u8]) {
    write_os_stderr(bytes);
}

/// 自訂 stderr 寫入回呼（供 [`StderrSink::with_writer`] 測試注入）。
pub type StderrWriteFn = Arc<dyn Fn(&[u8]) + Send + Sync>;

/// stderr 獨立有界非同步寫入端（FR-io-04）：與 [`FileSink`] 隔離，避免 stderr 管線塞滿反壓阻塞 RPC／actor／RX。
///
/// - 執行緒在第一筆寫出時才建立（預設等級無警告就不建執行緒），閒置停在條件變數、不輪詢。
/// - 佇列滿時直接捨棄並累計行數；寫入端恢復後自動補一行 `serialwrapd: stderr 寫入阻塞，已捨棄 <N> 行診斷記錄`。
///   提示行寫在第一筆被捨棄的行原本的位置：丟棄前已入佇的行先寫完，之後入佇的行排在提示之後；
///   `<N>` 為提示寫出前累計的捨棄行數。
/// - Drop 時通知寫入執行緒寫完佇列後結束，不永久殘留。
pub struct StderrSink {
    inner: Arc<StderrInner>,
}

struct StderrInner {
    write_fn: StderrWriteFn,
    max_bytes: usize,
    low_level_bytes: usize,
    queue: Mutex<StderrQueue>,
    work: Condvar,
    done: Condvar,
}

#[derive(Default)]
struct StderrQueue {
    items: VecDeque<String>,
    bytes: usize,
    submitted: u64,
    processed: u64,
    /// 已從佇列取出的行數（`submitted - popped` 即佇列中的行數）。
    popped: u64,
    dropped: u64,
    /// 第一筆尚未報告的捨棄發生時的 `submitted`：`popped` 到達此值才寫丟棄提示。
    drop_mark: u64,
    writing_drop_notice: bool,
    writer: Writer,
    closing: bool,
}

enum StderrItem {
    Line(String),
    Dropped(u64),
}

struct StderrWriterGone(Arc<StderrInner>);

impl Drop for StderrWriterGone {
    fn drop(&mut self) {
        let mut q = self.0.queue();
        q.writer = Writer::Gone;
        q.items = VecDeque::new();
        q.bytes = 0;
        q.processed = q.submitted;
        q.popped = q.submitted;
        q.dropped = 0;
        q.writing_drop_notice = false;
        drop(q);
        self.0.done.notify_all();
    }
}

struct InStderrWriterGuard;

impl Drop for InStderrWriterGuard {
    fn drop(&mut self) {
        IN_STDERR_WRITER.with(|c| c.set(false));
    }
}

impl StderrSink {
    /// 直接寫入 OS stderr（產品 `serialwrapd` 使用：BrokenPipe 不會觸發 panic hook）。
    pub fn new_os() -> Self {
        Self::with_writer(Arc::new(write_os_stderr), STDERR_MAX_QUEUE_BYTES)
    }

    /// 預設寫入端（測試建置走 `eprint!`，產品建置走 OS stderr）。
    pub fn new_default() -> Self {
        Self::with_writer(Arc::new(write_default_stderr), STDERR_MAX_QUEUE_BYTES)
    }

    /// 指定寫入回呼與佇列上限（位元組；至少保留單筆開銷）。
    pub fn with_writer(write_fn: StderrWriteFn, max_bytes: usize) -> Self {
        let low_level_bytes = (max_bytes / 4 * 3).max(1);
        StderrSink {
            inner: Arc::new(StderrInner {
                write_fn,
                max_bytes: max_bytes.max(1),
                low_level_bytes,
                queue: Mutex::new(StderrQueue::default()),
                work: Condvar::new(),
                done: Condvar::new(),
            }),
        }
    }

    /// 非阻塞入佇一行；佇列滿時直接丟棄並計數，不等待 stderr。
    pub fn write_line(&self, level: Level, line: String) {
        if IN_STDERR_WRITER.with(Cell::get) {
            return;
        }
        let cost = line.len().saturating_add(RECORD_OVERHEAD);
        let limit = if level >= Level::Warning {
            self.inner.max_bytes
        } else {
            self.inner.low_level_bytes
        };
        let mut q = self.inner.queue();
        if q.closing {
            return;
        }
        if q.writer == Writer::NotStarted {
            q.writer = self.inner.clone().spawn_writer();
        }
        if q.writer == Writer::Gone || q.bytes.saturating_add(cost) > limit {
            if q.dropped == 0 {
                q.drop_mark = q.submitted;
            }
            q.dropped = q.dropped.saturating_add(1);
            return;
        }
        q.items.push_back(line);
        q.bytes = q.bytes.saturating_add(cost);
        q.submitted += 1;
        drop(q);
        self.inner.work.notify_one();
    }

    /// 等目前已入佇的行與待報的丟棄計數寫完，最多等 `timeout`；從未寫出時不建執行緒並直接回 `true`。
    pub fn flush(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut q = self.inner.queue();
        if q.writer == Writer::NotStarted {
            return true;
        }
        let target = q.submitted;
        while q.processed < target || q.dropped > 0 || q.writing_drop_notice {
            if q.writer == Writer::Gone {
                return false;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            q = self
                .inner
                .done
                .wait_timeout(q, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }

    /// 同步寫出（僅供 [`fatal`] 啟動致命錯誤使用）。
    pub fn write_sync(&self, bytes: &[u8]) {
        let _ = catch_unwind(AssertUnwindSafe(|| (self.inner.write_fn)(bytes)));
    }
}

impl Drop for StderrSink {
    /// 通知寫入執行緒寫完佇列後結束；不等待。
    fn drop(&mut self) {
        self.inner.queue().closing = true;
        self.inner.work.notify_one();
    }
}

impl StderrInner {
    fn queue(&self) -> MutexGuard<'_, StderrQueue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn spawn_writer(self: Arc<Self>) -> Writer {
        let spawned = std::thread::Builder::new()
            .name("daemon-stderr".to_string())
            .spawn(move || self.run_writer());
        match spawned {
            Ok(_) => Writer::Running,
            Err(_) => Writer::Gone,
        }
    }

    fn run_writer(self: Arc<Self>) {
        let _gone = StderrWriterGone(self.clone());
        IN_STDERR_WRITER.with(|c| c.set(true));
        let _in_writer = InStderrWriterGuard;
        while let Some(item) = self.next_item() {
            match item {
                StderrItem::Dropped(count) => {
                    let notice = format!("serialwrapd: stderr 寫入阻塞，已捨棄 {count} 行診斷記錄\n");
                    let _ = catch_unwind(AssertUnwindSafe(|| (self.write_fn)(notice.as_bytes())));
                    self.queue().writing_drop_notice = false;
                    self.done.notify_all();
                }
                StderrItem::Line(line) => {
                    let _ = catch_unwind(AssertUnwindSafe(|| (self.write_fn)(line.as_bytes())));
                    self.queue().processed += 1;
                    self.done.notify_all();
                }
            }
        }
    }

    fn next_item(&self) -> Option<StderrItem> {
        let mut q = self.queue();
        loop {
            // 丟棄前已入佇的行（`popped` 未達 `drop_mark`）先寫，提示行排在它們之後。
            if q.dropped > 0 && (q.popped >= q.drop_mark || q.items.is_empty()) {
                let count = q.dropped;
                q.dropped = 0;
                q.writing_drop_notice = true;
                return Some(StderrItem::Dropped(count));
            }
            if let Some(line) = q.items.pop_front() {
                q.popped += 1;
                q.bytes = q
                    .bytes
                    .saturating_sub(line.len().saturating_add(RECORD_OVERHEAD));
                if q.items.is_empty() && q.items.capacity() > IDLE_QUEUE_CAPACITY {
                    q.items = VecDeque::new();
                }
                return Some(StderrItem::Line(line));
            }
            if q.closing {
                return None;
            }
            q = self.work.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }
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

/// 記錄檔 sink（L3）：呼叫端只格式化並放進有界佇列；開檔、輪替、寫入都在 sink 自己的執行緒依序完成，
/// 因此磁碟停住時呼叫端不等待，多執行緒的記錄也不交錯。
///
/// 執行緒在第一筆記錄時才建立（預設等級下沒有警告就沒有這條執行緒），閒置時停在條件變數、不輪詢。
/// 失敗（開檔、收緊權限、輪替、寫入）時放掉 handle，於 `retry_after_ns` 內不再嘗試；佇列滿時捨棄新記錄。
/// 兩者合計只提示一次；之後恢復寫入不另提示。
pub struct FileSink {
    inner: Arc<SinkInner>,
}

/// 呼叫端與寫檔執行緒共用的部分（執行緒只持有這一份，`FileSink` 因此能在 drop 時通知結束）。
struct SinkInner {
    path: PathBuf,
    rotated: PathBuf,
    fs: Arc<dyn FsOps>,
    clock: Arc<dyn Clock>,
    max_bytes: u64,
    retry_after_ns: u64,
    notice: Option<NoticeFn>,
    rotation_allowed: AtomicBool,
    noticed: AtomicBool,
    queue: Mutex<Queue>,
    /// 有新記錄或要求結束。
    work: Condvar,
    /// 又處理完一筆（[`FileSink::flush`] 等待用）。
    done: Condvar,
}

#[derive(Default)]
struct Queue {
    items: VecDeque<String>,
    bytes: usize,
    /// 已放進佇列／已處理完（寫入或捨棄）的筆數。
    submitted: u64,
    processed: u64,
    writer: Writer,
    closing: bool,
}

/// 寫檔執行緒的狀態。
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Writer {
    #[default]
    NotStarted,
    Running,
    /// 無法建立或已結束：之後的記錄直接捨棄。
    Gone,
}

/// 寫檔執行緒專用的檔案狀態。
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
            inner: Arc::new(SinkInner {
                path,
                rotated: PathBuf::from(rotated),
                fs,
                clock,
                max_bytes: opts.max_bytes,
                retry_after_ns: opts.retry_after_ns,
                notice: opts.notice,
                rotation_allowed: AtomicBool::new(false),
                noticed: AtomicBool::new(false),
                queue: Mutex::new(Queue::default()),
                work: Condvar::new(),
                done: Condvar::new(),
            }),
        }
    }

    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    pub fn rotated_path(&self) -> PathBuf {
        self.inner.rotated.clone()
    }

    /// 取得實例鎖後才允許輪替（鎖前另一個 daemon 可能正在寫同一檔）。
    pub fn allow_rotation(&self) {
        self.inner.rotation_allowed.store(true, Ordering::SeqCst);
    }

    /// 停止輪替（釋放實例鎖之前呼叫：之後另一個 daemon 可能寫同一檔）。
    pub fn forbid_rotation(&self) {
        self.inner.rotation_allowed.store(false, Ordering::SeqCst);
    }

    /// 送出一筆（`body` 不含時間與等級；多行時逐行加前綴，結尾換行不另成一行）。不等磁碟；佇列滿時捨棄並提示一次。
    pub fn write_record(&self, level: Level, body: &str) {
        let line = self.inner.format_lines(level, body);
        let cost = line.len() + RECORD_OVERHEAD;
        let limit = if level >= Level::Warning {
            MAX_QUEUE_BYTES
        } else {
            LOW_LEVEL_QUEUE_BYTES
        };
        let mut q = self.inner.queue();
        if q.writer == Writer::NotStarted {
            q.writer = self.inner.clone().spawn_writer();
            if q.writer == Writer::Gone {
                drop(q);
                self.inner.notify("無法建立寫檔執行緒");
                return;
            }
        }
        if q.writer == Writer::Gone {
            return;
        }
        if q.bytes + cost > limit {
            drop(q);
            self.inner.notify("寫檔跟不上，佇列已滿，部分記錄未寫入");
            return;
        }
        q.items.push_back(line);
        q.bytes += cost;
        q.submitted += 1;
        drop(q);
        self.inner.work.notify_one();
    }

    /// 等目前已送出的記錄處理完（寫入或捨棄），最多等 `timeout`；回傳是否處理完。
    pub fn flush(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut q = self.inner.queue();
        let target = q.submitted;
        while q.processed < target {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            q = self
                .inner
                .done
                .wait_timeout(q, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }

    /// 已發出的寫入失敗提示數（0 或 1）。
    pub fn notices(&self) -> usize {
        usize::from(self.inner.noticed.load(Ordering::SeqCst))
    }
}

impl Drop for FileSink {
    /// 通知寫檔執行緒寫完佇列後結束；不等待。
    fn drop(&mut self) {
        self.inner.queue().closing = true;
        self.inner.work.notify_one();
    }
}

/// 寫檔執行緒結束（含 panic）時標記，讓之後的送出與等待立即返回。
struct WriterGone(Arc<SinkInner>);

impl Drop for WriterGone {
    fn drop(&mut self) {
        let mut q = self.0.queue();
        q.writer = Writer::Gone;
        q.items = VecDeque::new();
        q.bytes = 0;
        q.processed = q.submitted;
        drop(q);
        self.0.done.notify_all();
    }
}

impl SinkInner {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn spawn_writer(self: Arc<Self>) -> Writer {
        let spawned = std::thread::Builder::new()
            .name("daemon-log".to_string())
            .spawn(move || self.run_writer());
        match spawned {
            Ok(_) => Writer::Running,
            Err(_) => Writer::Gone,
        }
    }

    fn run_writer(self: Arc<Self>) {
        let _gone = WriterGone(self.clone());
        let mut st = SinkState::default();
        while let Some(line) = self.next_line() {
            // 檔案 I/O 期間不持佇列鎖。單筆 panic 視同寫入失敗，執行緒繼續。
            let wrote = catch_unwind(AssertUnwindSafe(|| self.write_line(&mut st, &line)));
            if wrote.is_err() {
                self.fail(&mut st, "寫入時發生內部錯誤");
            }
            self.queue().processed += 1;
            self.done.notify_all();
        }
    }

    /// 取下一筆；佇列空時停住等待，要求結束且已寫完時回 `None`。
    fn next_line(&self) -> Option<String> {
        let mut q = self.queue();
        loop {
            if let Some(line) = q.items.pop_front() {
                q.bytes -= line.len() + RECORD_OVERHEAD;
                if q.items.is_empty() && q.items.capacity() > IDLE_QUEUE_CAPACITY {
                    q.items = VecDeque::new();
                }
                return Some(line);
            }
            if q.closing {
                return None;
            }
            q = self.work.wait(q).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn write_line(&self, st: &mut SinkState, line: &str) {
        if let Some(at) = st.retry_at {
            if self.clock.mono_ns() < at {
                return;
            }
            st.retry_at = None;
        }
        if let Err(e) = self.append(st, line.as_bytes()) {
            self.fail(st, &e.py_message);
        }
    }

    /// 放掉 handle、排定下次嘗試，並提示一次。
    fn fail(&self, st: &mut SinkState, reason: &str) {
        st.handle = None;
        st.retry_at = Some(self.clock.mono_ns().saturating_add(self.retry_after_ns));
        self.notify(reason);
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

    fn append(&self, st: &mut SinkState, bytes: &[u8]) -> PalResult<()> {
        if st.handle.is_none() {
            self.open(st)?;
        }
        let len = bytes.len() as u64;
        if self.rotation_allowed.load(Ordering::SeqCst)
            && st.size > 0
            && st.size.saturating_add(len) > self.max_bytes
        {
            // 先關閉本代 handle 再改名（Windows 不可改名開啟中的檔案）；`replace` 覆蓋舊的上一代。
            st.handle = None;
            self.fs.replace(&self.path, &self.rotated)?;
            self.open(st)?;
        }
        let handle = st
            .handle
            .as_mut()
            .ok_or_else(|| PalError::plain(PalErrorKind::Io, "記錄檔未開啟"))?;
        handle.write_all_flush(bytes)?;
        st.size = st.size.saturating_add(len);
        Ok(())
    }

    /// 單一步驟開檔：不存在時以 0600 建立，存在時不取代、不截斷並收緊權限；拒絕符號連結與非一般檔案。
    fn open(&self, st: &mut SinkState) -> PalResult<()> {
        let (handle, size) = self.fs.open_append_private(&self.path, FILE_MODE)?;
        st.size = size;
        st.handle = Some(handle);
        Ok(())
    }

    fn notify(&self, reason: &str) {
        if self.noticed.swap(true, Ordering::SeqCst) {
            return;
        }
        let msg = format!(
            "serialwrapd: 無法寫入記錄檔 {}：{reason}（記錄仍寫 stderr；本提示只出現一次）",
            self.path.display(),
        );
        match &self.notice {
            Some(f) => f(&msg),
            None => {
                let mut line = msg;
                line.push('\n');
                // FR-io-04：滿載／失敗提示交給獨立有界 stderr 寫入端，不可在 RPC 執行緒同步寫回已塞滿的 stderr。
                stderr_sink().write_line(Level::Warning, line);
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

/// 安裝全域 stderr 寫入端（產品 `daemon_main::run` 與測試使用）。
pub fn install_stderr_sink(sink: Arc<StderrSink>) {
    *STDERR_SINK.write().unwrap_or_else(|e| e.into_inner()) = Some(sink);
}

/// 移除全域自訂 stderr 寫入端（退回預設）。
pub fn clear_stderr_sink() -> Option<Arc<StderrSink>> {
    STDERR_SINK.write().unwrap_or_else(|e| e.into_inner()).take()
}

fn active_stderr_sink_if_init() -> Option<Arc<StderrSink>> {
    if let Some(sink) = STDERR_SINK.read().unwrap_or_else(|e| e.into_inner()).clone() {
        return Some(sink);
    }
    DEFAULT_STDERR.get().cloned()
}

fn stderr_sink() -> Arc<StderrSink> {
    if let Some(sink) = STDERR_SINK.read().unwrap_or_else(|e| e.into_inner()).clone() {
        return sink;
    }
    DEFAULT_STDERR
        .get_or_init(|| Arc::new(StderrSink::new_default()))
        .clone()
}

/// 等全域記錄檔 sink 與 stderr 寫入端處理完已送出的記錄，合計最多等 `timeout`；先沖刷記錄檔以涵蓋失敗提示。
pub fn flush(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let file_ok = file_sink()
        .is_none_or(|sink| sink.flush(deadline.saturating_duration_since(Instant::now())));
    let stderr_ok = active_stderr_sink_if_init()
        .is_none_or(|sink| sink.flush(deadline.saturating_duration_since(Instant::now())));
    file_ok && stderr_ok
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
