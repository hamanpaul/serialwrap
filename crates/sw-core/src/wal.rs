//! Rust WAL 寫入器（BC-01、DF-03、DF-17）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock, Weak};

use sw_pal::{
    Clock, FileIdentity, PalError, PalErrorKind, PalResult, WalFile, WalFs, WalWriteError,
};
use sw_proto::pycompat::{
    a2b_base64_lenient, b2a_base64, iso_utc_now, splitlines, strftime_utc, to_printable_cow as to_printable,
};
use sw_proto::pyjson::{PyDict, PyInt, PyValue};
use sw_proto::wal_types::{crc32_hex, wal_recreated_meta, WalRecord};

const IDENTITY_CHECK_INTERVAL_NS: u64 = 50_000_000;
const RECREATE_BACKOFF_NS: [u64; 3] = [10_000_000, 50_000_000, 200_000_000];
/// `wal.py` `_is_transient_rotate_error`：共用違規或存取拒絕（POSIX EACCES／EBUSY、Windows winerror 5／32）。
fn is_transient_rotate_error(error: &PalError) -> bool {
    matches!(error.os_code, Some(13) | Some(16)) || matches!(error.winerror, Some(5) | Some(32))
}

const RECREATE_RETRY_INTERVALS_NS: [u64; 3] = [1_000_000_000, 2_000_000_000, 5_000_000_000];

/// OD-19：輪替遇暫時性干擾的立即退避（`wal.py` `WAL_ROTATE_RETRY_BACKOFF_S = (0.01, 0.05, 0.2)`）；
/// 超過即轉入延遲佇列，以 [`WAL_DEFERRED_DELETE_INTERVAL_NS`] 非阻塞重試。寫入路徑從不睡眠。
const WAL_ROTATE_RETRY_BACKOFF_NS: [u64; 3] = [10_000_000, 50_000_000, 200_000_000];
/// `wal.py` `WAL_DEFERRED_DELETE_INTERVAL_S = 1.0`。
const WAL_DEFERRED_DELETE_INTERVAL_NS: u64 = 1_000_000_000;
/// `wal.py` `WAL_DEFERRED_WARNING_INTERVAL_S = 60.0`：延遲中每分鐘最多一筆告警。
const WAL_DEFERRED_WARNING_INTERVAL_NS: u64 = 60_000_000_000;

/// 某個 WAL 檔（現行檔或 mirror）因干擾尚未完成的輪替（`wal.py` `_RotatePending`）。
#[derive(Clone, Copy, Debug, Default)]
struct RotatePending {
    failures: usize,
    next_at_ns: u64,
    deferred: bool,
    last_warning_at_ns: Option<u64>,
}

pub struct WalConfig {
    pub dir: PathBuf,
    pub rotate_bytes: u64,
}

/// 讀取塊大小（issue 272 W1／W2／W4）：每次帶位移讀取最多這麼多 bytes。
const READ_BLOCK_BYTES: usize = 64 * 1024;
/// 稀疏索引的初始間距（bytes）。
const INDEX_INITIAL_STRIDE: u64 = 4096;
/// 稀疏索引筆數上限：每筆 16 bytes（位移與 seq 各 8 bytes），合計 64 KiB；滿了就隔筆丟棄、間距加倍。
const INDEX_MAX_ENTRIES: usize = 4096;

/// 讀取參數（issue 272）。
#[derive(Clone, Copy, Debug)]
struct ReadParams {
    block: usize,
    index_stride: u64,
    index_max_entries: usize,
}

const PRODUCTION_READ: ReadParams = ReadParams {
    block: READ_BLOCK_BYTES,
    index_stride: INDEX_INITIAL_STRIDE,
    index_max_entries: INDEX_MAX_ENTRIES,
};

/// 測試用的讀取參數（issue 272）：讀取塊大小、稀疏索引的初始間距與筆數上限。產品一律用預設值；
/// 測試把塊設得很小，讓列與塊的邊界一定被踩到。
#[cfg(test)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct WalReadTuning {
    pub block: usize,
    pub index_stride: u64,
    pub index_max_entries: usize,
}

/// 範圍查詢的結果（issue 272 W6）：列、是否截斷，以及同一份檔案快照算出的 `available_from_seq`。
pub struct WalTailReport {
    pub rows: Vec<PyDict>,
    pub truncated: bool,
    pub available_from_seq: Option<i128>,
}

/// 全域 WAL 健康狀態的接收端。
pub trait WalHealthSink: Send + Sync {
    fn set_wal_unhealthy(&self, unhealthy: bool);
}

#[derive(Default)]
struct FanoutState {
    unhealthy: bool,
    sinks: Vec<Weak<dyn WalHealthSink>>,
}

/// 全域唯一 sink；晚註冊的 session 會立即繼承目前狀態。
pub struct WalHealthFanout {
    inner: Mutex<FanoutState>,
    /// 串行化註冊初始化與狀態通知，避免較舊快照覆蓋新狀態。
    dispatch: Mutex<()>,
}

impl WalHealthFanout {
    pub fn new() -> Arc<WalHealthFanout> {
        Arc::new(WalHealthFanout {
            inner: Mutex::new(FanoutState::default()),
            dispatch: Mutex::new(()),
        })
    }

    pub fn register(&self, sink: Arc<dyn WalHealthSink>) {
        let _dispatch = self.dispatch.lock().unwrap_or_else(|e| e.into_inner());
        let unhealthy = {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            state.sinks.retain(|entry| entry.strong_count() > 0);
            state.sinks.push(Arc::downgrade(&sink));
            state.unhealthy
        };
        sink.set_wal_unhealthy(unhealthy);
    }

    /// 回傳目前是否不健康。
    pub fn current(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .unhealthy
    }
}

impl WalHealthSink for WalHealthFanout {
    fn set_wal_unhealthy(&self, unhealthy: bool) {
        let _dispatch = self.dispatch.lock().unwrap_or_else(|e| e.into_inner());
        let sinks = {
            let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if state.unhealthy == unhealthy {
                return;
            }
            state.unhealthy = unhealthy;
            let sinks = state
                .sinks
                .iter()
                .filter_map(Weak::upgrade)
                .collect::<Vec<_>>();
            state.sinks.retain(|entry| entry.strong_count() > 0);
            sinks
        };
        for sink in sinks {
            sink.set_wal_unhealthy(unhealthy);
        }
    }
}

pub struct WalAppendReq<'a> {
    pub com: &'a str,
    pub dir: &'a str,
    pub source: &'a str,
    pub payload: &'a [u8],
    pub cmd_id: Option<&'a str>,
    pub loss_flag: bool,
    pub meta: Option<PyDict>,
}

impl<'a> WalAppendReq<'a> {
    /// 板端送來的 RX。
    pub(crate) fn device_rx(com: &'a str, payload: &'a [u8]) -> WalAppendReq<'a> {
        WalAppendReq { com, dir: "RX", source: "device", payload, cmd_id: None, loss_flag: false, meta: None }
    }
}

/// payload 的三種編碼；一般寫入在取得主鎖之前先算好。
struct EncodedPayload<'a> {
    b64: String,
    crc: String,
    printable: std::borrow::Cow<'a, str>,
}

impl<'a> EncodedPayload<'a> {
    fn new(payload: &'a [u8]) -> EncodedPayload<'a> {
        EncodedPayload { b64: b2a_base64(payload), crc: crc32_hex(payload), printable: to_printable(payload) }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WalAppend {
    pub seq: u64,
    pub ok: bool,
    pub loss_flag: bool,
}

#[derive(Clone)]
pub struct WalHealth {
    pub wal_dir: String,
    pub wal_path: String,
    pub wal_dir_exists: bool,
    pub wal_file_exists: bool,
    pub wal_dir_writable: bool,
    pub current_seq: u64,
    pub write_failures: u64,
    pub last_write_error: Option<String>,
    pub recreated_count: u64,
    /// OD-19：暫時性輪替失敗（EACCES／EBUSY、Windows winerror 5／32）累計次數（`wal.py` `_rotate_retry_count`）。
    pub rotate_retry: u64,
    /// OD-19：轉入延遲佇列的次數（Rust 尚無延遲佇列，恆 0；parity-amendments-2026-10-26 #61 只承接鍵集合）。
    pub rotate_deferred: u64,
    /// OD-19：延遲佇列中待輪替的檔案數（同上，恆 0）。
    pub deferred_delete_pending: u64,
    pub healthy: bool,
    /// `"recreate_failed"`、`"write_failed"`、`"dir_unwritable"` 或 `None`。
    pub unhealthy_reason: Option<&'static str>,
}

impl WalHealth {
    /// 依 Python 基線的欄位順序建立字典。
    pub fn to_pydict(&self) -> PyDict {
        let mut dict = PyDict::new();
        dict.insert("wal_dir", PyValue::Str(self.wal_dir.clone()));
        dict.insert("wal_path", PyValue::Str(self.wal_path.clone()));
        dict.insert("wal_dir_exists", PyValue::Bool(self.wal_dir_exists));
        dict.insert("wal_file_exists", PyValue::Bool(self.wal_file_exists));
        dict.insert("wal_dir_writable", PyValue::Bool(self.wal_dir_writable));
        dict.insert(
            "current_seq",
            PyValue::Int(PyInt::Small(i128::from(self.current_seq))),
        );
        dict.insert(
            "write_failures",
            PyValue::Int(PyInt::Small(i128::from(self.write_failures))),
        );
        dict.insert(
            "last_write_error",
            self.last_write_error
                .clone()
                .map_or(PyValue::Null, PyValue::Str),
        );
        dict.insert(
            "recreated_count",
            PyValue::Int(PyInt::Small(i128::from(self.recreated_count))),
        );
        // wal.py:861-914 的 OD-19 三鍵，位於 recreated_count 之後（parity-amendments-2026-10-26 #61）。
        for (key, value) in [
            ("rotate_retry", self.rotate_retry),
            ("rotate_deferred", self.rotate_deferred),
            ("deferred_delete_pending", self.deferred_delete_pending),
        ] {
            dict.insert(key, PyValue::Int(PyInt::Small(i128::from(value))));
        }
        dict.insert("healthy", PyValue::Bool(self.healthy));
        dict.insert(
            "unhealthy_reason",
            self.unhealthy_reason
                .map_or(PyValue::Null, |reason| PyValue::Str(reason.to_string())),
        );
        dict
    }
}

pub struct WalReset {
    pub previous_seq: u64,
    /// WAL 實際使用的歸檔後綴；碰撞時包含 `.N`。
    pub rotated_suffix: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
    Wal,
    Mirror,
}

impl Target {
    /// `WalInner::rotate_pending` 的索引。
    fn index(self) -> usize {
        match self {
            Target::Wal => 0,
            Target::Mirror => 1,
        }
    }
}

struct PendingRecreate {
    reason: &'static str,
    previous_identity: Option<String>,
    file_first_seq: Option<u64>,
    warning_cause: Option<String>,
    recreated_counted: bool,
}

struct WalInner {
    seq: u64,
    startup_read_failed: bool,
    wal_file: Option<Box<dyn WalFile>>,
    mirror_file: Option<Box<dyn WalFile>>,
    wal_size: Option<u64>,
    mirror_size: Option<u64>,
    wal_path_expected: bool,
    file_first_seq: Option<u64>,
    file_first_seq_pending: bool,
    wal_identity: Option<FileIdentity>,
    last_identity_check_ns: Option<u64>,
    last_full_check_ns: Option<u64>,
    dirty_wal_tail: bool,
    dirty_mirror_tail: bool,
    pending_recreate: Option<PendingRecreate>,
    recreate_failures: usize,
    next_recreate_at_ns: Option<u64>,
    write_failures: u64,
    last_write_error: Option<String>,
    recreated_count: u64,
    rotate_retry: u64,
    /// OD-19：轉入延遲佇列的累計次數（`wal.py` `_rotate_deferred_count`）。
    rotate_deferred: u64,
    /// OD-19：`[現行檔, mirror]` 的待完成輪替（`wal.py` `_rotate_pending`，以路徑種類為鍵）。
    rotate_pending: [Option<RotatePending>; 2],
    unhealthy_reason: Option<&'static str>,
    dir_exists: bool,
    closed: bool,
    /// C9：低速接收合併中尚未寫出的 RX 列。
    staged: staged::StagedRx,
}

impl WalInner {
    fn file(&self, target: Target) -> &Option<Box<dyn WalFile>> {
        match target {
            Target::Wal => &self.wal_file,
            Target::Mirror => &self.mirror_file,
        }
    }

    fn file_mut(&mut self, target: Target) -> &mut Option<Box<dyn WalFile>> {
        match target {
            Target::Wal => &mut self.wal_file,
            Target::Mirror => &mut self.mirror_file,
        }
    }

    fn size(&self, target: Target) -> Option<u64> {
        match target {
            Target::Wal => self.wal_size,
            Target::Mirror => self.mirror_size,
        }
    }

    fn set_size(&mut self, target: Target, size: Option<u64>) {
        match target {
            Target::Wal => self.wal_size = size,
            Target::Mirror => self.mirror_size = size,
        }
    }

    fn dirty_tail(&self, target: Target) -> bool {
        match target {
            Target::Wal => self.dirty_wal_tail,
            Target::Mirror => self.dirty_mirror_tail,
        }
    }

    fn set_dirty_tail(&mut self, target: Target, dirty: bool) {
        match target {
            Target::Wal => self.dirty_wal_tail = dirty,
            Target::Mirror => self.dirty_mirror_tail = dirty,
        }
    }
}

struct SizeSnapshot {
    wal: Option<u64>,
    mirror: Option<u64>,
    wal_error: bool,
    mirror_error: bool,
}

impl SizeSnapshot {
    fn get(&self, target: Target) -> Option<u64> {
        match target {
            Target::Wal => self.wal,
            Target::Mirror => self.mirror,
        }
    }

    fn errored(&self, target: Target) -> bool {
        match target {
            Target::Wal => self.wal_error,
            Target::Mirror => self.mirror_error,
        }
    }
}

/// 以常駐檔案 handle 寫入權威 WAL 與 best-effort mirror。
pub struct WalWriter {
    #[cfg(feature = "test-fakes")]
    c6_health_updates: AtomicU64,
    dir: PathBuf,
    dir_identity_known: AtomicBool,
    /// issue 444：收緊 WAL／mirror 權限失敗的 WARNING 在整個 writer（daemon）生命週期只記一次。
    tighten_warned: AtomicBool,
    wal_path: PathBuf,
    mirror_path: PathBuf,
    rotate_bytes: u64,
    fs: Arc<dyn WalFs>,
    clock: Arc<dyn Clock>,
    inner: Mutex<WalInner>,
    seq: AtomicU64,
    health_snapshot: RwLock<WalHealth>,
    health_sink: OnceLock<Arc<WalHealthFanout>>,
    maintenance: Mutex<(bool, Vec<crossbeam_channel::Sender<()>>)>,
    warn_sink: RwLock<Arc<dyn Fn(&str) + Send + Sync>>,
    /// 帶位移讀取的塊大小（issue 272）。
    read_block: usize,
    /// 現行檔的稀疏位移索引（issue 272 W2／W3）。鎖序：`inner` → `index`；查詢端只取 `index`，且檔案 I/O 期間不持有。
    index: Mutex<read::WalIndex>,
}

impl WalWriter {
    /// 建立目錄並載入現行檔序號；檔案 handle 延至首次寫入才開啟。
    pub fn open(cfg: WalConfig, fs: Arc<dyn WalFs>, clock: Arc<dyn Clock>) -> WalWriter {
        WalWriter::open_with(cfg, fs, clock, PRODUCTION_READ)
    }

    fn open_with(
        cfg: WalConfig,
        fs: Arc<dyn WalFs>,
        clock: Arc<dyn Clock>,
        params: ReadParams,
    ) -> WalWriter {
        let dir_result = fs.ensure_dir(&cfg.dir);
        let dir_writable = fs.dir_writable(&cfg.dir);
        let wal_path = cfg.dir.join("raw.wal.ndjson");
        let mirror_path = cfg.dir.join("raw.mirror.log");
        // W4：固定大小緩衝串流掃描，同時建立稀疏索引。
        let mut index = read::WalIndex::new(params.index_stride, params.index_max_entries);
        let initial_wal_result = read::startup_scan(&*fs, &wal_path, params.block, &mut index);
        let startup_read_error = initial_wal_result.as_ref().err().cloned();
        let initial_wal = initial_wal_result.ok().flatten();
        let dir_identity_known = fs.path_identity(&cfg.dir).ok().flatten().is_some();
        let (seq, file_first_seq, first_nonempty_seen, sequence_overflow) = initial_wal
            .as_ref()
            .map(|scan| (scan.max_seq, scan.first_seq, scan.first_nonempty_seen, scan.overflow))
            .unwrap_or((0, None, false, false));
        let wal_size = fs.size(&wal_path).ok().flatten();
        let mirror_size = fs.size(&mirror_path).ok().flatten();
        let wal_identity = fs.path_identity(&wal_path).ok().flatten();
        let wal_file_exists = initial_wal.is_some()
            || (startup_read_error.is_some() && (wal_size.is_some() || wal_identity.is_some()));
        let dir_exists = dir_result.is_ok() || dir_writable || wal_file_exists;
        let unhealthy_reason = if !dir_writable {
            Some("dir_unwritable")
        } else if startup_read_error.is_some() || sequence_overflow {
            Some("write_failed")
        } else {
            None
        };
        let last_write_error = startup_read_error
            .as_ref()
            .map(write_error_text)
            .or_else(|| {
                sequence_overflow.then(|| "OverflowError: WAL sequence exceeds u64".into())
            });

        let writer = WalWriter {
            maintenance: Mutex::new((false, Vec::new())),
            #[cfg(feature = "test-fakes")]
            c6_health_updates: AtomicU64::new(0),
            dir: cfg.dir.clone(),
            dir_identity_known: AtomicBool::new(dir_identity_known),
            tighten_warned: AtomicBool::new(false),
            wal_path: wal_path.clone(),
            mirror_path,
            rotate_bytes: cfg.rotate_bytes,
            fs,
            clock,
            inner: Mutex::new(WalInner {
                seq,
                startup_read_failed: startup_read_error.is_some(),
                wal_file: None,
                mirror_file: None,
                wal_size,
                mirror_size,
                wal_path_expected: wal_file_exists,
                file_first_seq,
                file_first_seq_pending: !first_nonempty_seen,
                wal_identity,
                last_identity_check_ns: None,
                last_full_check_ns: None,
                dirty_wal_tail: initial_wal.as_ref().is_some_and(|scan| scan.dirty_tail),
                dirty_mirror_tail: false,
                pending_recreate: None,
                recreate_failures: 0,
                next_recreate_at_ns: None,
                write_failures: 0,
                last_write_error: last_write_error.clone(),
                recreated_count: 0,
                rotate_retry: 0,
                rotate_deferred: 0,
                rotate_pending: [None, None],
                unhealthy_reason,
                dir_exists,
                closed: false,
                staged: staged::StagedRx::default(),
            }),
            seq: AtomicU64::new(seq),
            health_snapshot: RwLock::new(WalHealth {
                wal_dir: cfg.dir.to_string_lossy().into_owned(),
                wal_path: wal_path.to_string_lossy().into_owned(),
                wal_dir_exists: dir_exists,
                wal_file_exists,
                wal_dir_writable: dir_writable,
                current_seq: seq,
                write_failures: 0,
                last_write_error,
                recreated_count: 0,
                rotate_retry: 0,
                rotate_deferred: 0,
                deferred_delete_pending: 0,
                healthy: dir_exists && dir_writable && unhealthy_reason.is_none(),
                unhealthy_reason,
            }),
            health_sink: OnceLock::new(),
            warn_sink: RwLock::new(Arc::new(|message| {
                crate::daemon_log::line(crate::daemon_log::Level::Warning, &message)
            })),
            read_block: params.block,
            index: Mutex::new(index),
        };
        {
            let inner = writer.inner.lock().unwrap_or_else(|e| e.into_inner());
            writer.refresh_health_locked(&inner);
        }
        if let Some(error) = startup_read_error {
            writer.warn(&format!(
                "WAL append 寫入失敗（best-effort 略過）：{}",
                error.py_message
            ));
        } else if sequence_overflow {
            writer.warn("WAL append 寫入失敗（best-effort 略過）：WAL sequence exceeds u64");
        }
        writer
    }

    /// 以測試指定的讀取參數開啟（issue 272 等價測試）。
    #[cfg(test)]
    pub(crate) fn open_tuned(
        cfg: WalConfig,
        fs: Arc<dyn WalFs>,
        clock: Arc<dyn Clock>,
        tuning: WalReadTuning,
    ) -> WalWriter {
        WalWriter::open_with(
            cfg,
            fs,
            clock,
            ReadParams {
                block: tuning.block,
                index_stride: tuning.index_stride,
                index_max_entries: tuning.index_max_entries,
            },
        )
    }

    fn index_lock(&self) -> MutexGuard<'_, read::WalIndex> {
        self.index.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 測試用：目前索引的筆數與 Vec 容量（驗證 64 KiB 上限）。
    #[cfg(test)]
    pub(crate) fn index_stats(&self) -> (usize, usize) {
        let index = self.index_lock();
        (index.entry_count(), index.entry_capacity())
    }

    /// 測試用：目前索引項的列首位移（issue 272 W9：構造改到索引項的外部改寫；索引放棄後為空）。
    #[cfg(test)]
    pub(crate) fn index_entry_offsets(&self) -> Vec<u64> {
        self.index_lock().entry_offsets()
    }

    /// 測試用：索引記錄的檔案長度（索引失效時為 `None`）。
    #[cfg(test)]
    pub(crate) fn index_end(&self) -> Option<u64> {
        self.index_lock().tracked_end()
    }

    /// 設定唯一的 session health fanout。
    pub fn set_health_sink(&self, sink: Arc<WalHealthFanout>) {
        if self.health_sink.set(sink).is_err() {
            return;
        }
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.refresh_health_locked(&inner);
        let unhealthy = !self.health_snapshot.read().unwrap_or_else(|e| e.into_inner()).healthy;
        self.notify_health(unhealthy);
    }

    /// 設定 WAL WARNING 輸出端；預設寫至 stderr。
    pub fn set_warn_sink(&self, sink: Arc<dyn Fn(&str) + Send + Sync>) {
        *self.warn_sink.write().unwrap_or_else(|e| e.into_inner()) = sink;
    }

    /// 追加一筆 WAL；失敗時仍消耗序號，但不保留待寫資料。
    pub fn append(&self, req: WalAppendReq<'_>) -> WalAppend {
        let encoded = EncodedPayload::new(req.payload);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // C9：先寫出更早到達、仍保留中的 RX。
        self.write_staged_locked(&mut inner);
        self.append_locked(&mut inner, req, encoded)
    }

    fn append_locked(
        &self,
        inner: &mut WalInner,
        req: WalAppendReq<'_>,
        encoded: EncodedPayload<'_>,
    ) -> WalAppend {
        let EncodedPayload { b64: payload_b64, crc, printable } = encoded;

        if inner.closed {
            let seq = self.next_seq_locked(inner);
            inner.write_failures += 1;
            inner.last_write_error = Some("WalClosed: writer closed".to_string());
            self.refresh_health_locked(inner);
            return WalAppend {
                seq,
                ok: false,
                loss_flag: true,
            };
        }

        if req.dir == "META" {
            if let Some(meta) = req.meta.as_ref() {
                if meta.get("event").and_then(PyValue::as_str) == Some("command_prompt_decision") {
                    if let Err(reason) = validate_command_prompt_decision_meta_dict(meta) {
                        return self.record_validation_failure_locked(inner, &reason);
                    }
                }
            }
        }

        if inner.startup_read_failed {
            if let Err(error) = self.reload_startup_state_locked(inner) {
                inner.write_failures += 1;
                inner.last_write_error = Some(write_error_text(&error));
                inner.unhealthy_reason = Some("write_failed");
                self.warn(&format!(
                    "WAL append 寫入失敗（best-effort 略過）：{}",
                    error.py_message
                ));
                self.refresh_health_locked(inner);
                return WalAppend {
                    seq: inner.seq,
                    ok: false,
                    loss_flag: true,
                };
            }
        }

        if inner.seq == u64::MAX {
            inner.write_failures += 1;
            inner.last_write_error = Some("OverflowError: WAL sequence exceeds u64".into());
            inner.unhealthy_reason = Some("write_failed");
            self.warn("WAL append 寫入失敗（best-effort 略過）：WAL sequence exceeds u64");
            self.refresh_health_locked(inner);
            return WalAppend {
                seq: inner.seq,
                ok: false,
                loss_flag: true,
            };
        }

        let now = self.clock.mono_ns();
        // X8/X9：只有健康的板端 RX 可走兩條路徑快查；其他 append 保留原檢查時點。
        let rx = req.dir == "RX" && req.source == "device";
        let mut full_check = !rx || inner.pending_recreate.is_some()
            || inner.last_full_check_ns.is_none_or(|last| now.saturating_sub(last) >= IDENTITY_CHECK_INTERVAL_NS)
            // 非 RX 的完整健康檢查未必執行身分比對，不能延後真正的身分期限。
            || inner.last_identity_check_ns.is_none_or(|last| now.saturating_sub(last) >= IDENTITY_CHECK_INTERVAL_NS)
            || !self.health_snapshot.read().unwrap_or_else(|e| e.into_inner()).healthy;
        let mut rotation_failed = false;
        if inner.pending_recreate.is_none() {
            let sizes = self.observe_sizes();
            if !sizes.wal_error {
                // W5：寫入前觀察到的長度與索引不符（外部截斷、追加或替換）→ 放棄索引。
                self.index_lock().check_observed_size(sizes.wal);
            }
            let rotation_due = [Target::Wal, Target::Mirror]
                .into_iter()
                .filter_map(|target| sizes.get(target))
                .any(|size| size >= self.rotate_bytes);
            full_check |= sizes.wal.is_none() || sizes.mirror.is_none()
                || sizes.wal_error || sizes.mirror_error || rotation_due;
            let (recreate_reason, rotation_skip) = if full_check {
                self.check_identity_locked(inner, &sizes, now, rotation_due || rx)
            } else {
                (None, HashSet::new())
            };
            if let Some(reason) = recreate_reason {
                self.begin_recreate_locked(inner, reason);
            }
            rotation_failed = self.rotate_if_needed_locked(inner, &sizes, &rotation_skip);
            if inner.pending_recreate.is_some() {
                self.attempt_recreate_locked(inner, now);
            }
        } else {
            self.attempt_recreate_locked(inner, now);
        }

        if inner.pending_recreate.is_some() {
            let seq = self.next_seq_locked(inner);
            inner.write_failures += 1;
            if inner.last_write_error.is_none() {
                inner.last_write_error = Some("WAL recreation is pending".to_string());
            }
            inner.unhealthy_reason = Some("recreate_failed");
            self.refresh_health_locked(inner);
            return WalAppend {
                seq,
                ok: false,
                loss_flag: true,
            };
        }

        let seq = self.next_seq_locked(inner);
        let record = WalRecord {
            seq,
            mono_ts_ns: now,
            wall_ts: iso_utc_now(self.clock.wall_unix_us()),
            com: Some(req.com.to_string()),
            dir: req.dir.to_string(),
            source: req.source.to_string(),
            cmd_id: req.cmd_id.map(str::to_string),
            len: req.payload.len() as u64,
            crc32_hex: crc,
            payload_b64,
            loss_flag: req.loss_flag,
            meta: req.meta.unwrap_or_default(),
            rotation_failed: rotation_failed.then_some(true),
        };

        let mut line = record.to_line().into_bytes();
        line.push(b'\n');
        let wal_result = self.write_target_locked(inner, Target::Wal, &line);
        let wal_ok = wal_result.is_ok();
        self.note_wal_row(seq, &line, wal_ok);
        if wal_ok && inner.file_first_seq_pending {
            inner.file_first_seq_pending = false;
            inner.file_first_seq = Some(seq);
        }
        if !wal_ok {
            inner.write_failures += 1;
            let error = wal_result.expect_err("WAL 寫入失敗時必須帶有錯誤");
            inner.last_write_error = Some(write_error_text(&error));
            inner.unhealthy_reason = Some("write_failed");
            self.warn(&format!(
                "WAL append 寫入失敗（best-effort 略過）：{}",
                error.py_message
            ));
        }

        let mirror_result = if req.payload.is_empty() {
            let _ = self.open_handle_locked(inner, Target::Mirror);
            Ok(())
        } else {
            self.write_target_locked(inner, Target::Mirror, printable.as_bytes())
        };
        let mirror_ok = mirror_result.is_ok();
        if !mirror_ok {
            inner.write_failures += 1;
            let error = mirror_result.expect_err("mirror 寫入失敗時必須帶有錯誤");
            inner.last_write_error = Some(write_error_text(&error));
            self.warn(&format!(
                "WAL append 寫入失敗（best-effort 略過）：{}",
                error.py_message
            ));
        }

        if wal_ok {
            inner.unhealthy_reason = None;
        }
        if full_check || !wal_ok || !mirror_ok {
            inner.last_full_check_ns = Some(now);
            self.refresh_health_locked(inner);
        }
        // 寫入錯誤不會改變已序列化在 WAL 行內的 loss_flag。
        WalAppend {
            seq,
            ok: wal_ok && mirror_ok,
            loss_flag: req.loss_flag || !wal_ok,
        }
    }

    /// 受 WAL 健康狀態保護的 TX 必須同步觀察現況；不沿用 RX 延後通知的快照。
    /// 呼叫者不得持有 fence 鎖（WAL 通知依既有鎖序取得 fence）。
    pub(crate) fn refresh_tx_health(&self) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.refresh_health_locked(&inner);
    }

    pub fn current_seq(&self) -> u64 {
        self.seq.load(Ordering::Acquire)
    }

    /// 過去的單調時刻 `mono` 對應的 wall 時間（與 `wall_ts` 同格式），以本 writer 的時鐘換算：目前 wall 時間減去
    /// 目前單調時刻與 `mono` 的差；`mono` 晚於現在時取現在。供事後處理的事件記錄其實際發生時刻
    /// （issue 364 R6：閘門等待到期的 `done_at` 為到期時刻，不是計時器實際被處理的當下）。
    pub fn wall_iso_at_mono(&self, mono: u64) -> String {
        let elapsed_us = self.clock.mono_ns().saturating_sub(mono) / 1_000;
        let elapsed_us = i64::try_from(elapsed_us).unwrap_or(i64::MAX);
        iso_utc_now(self.clock.wall_unix_us().saturating_sub(elapsed_us))
    }

    /// 不持有 WAL 主鎖，依快照與檔案系統現況回傳健康狀態。
    pub fn health(&self) -> WalHealth {
        let mut health = self
            .health_snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        health.wal_dir_exists = self.current_dir_exists(health.wal_dir_exists);
        health.wal_dir_writable = self.fs.dir_writable(&self.dir);
        let file_exists = self.fs.size(&self.wal_path).ok().flatten().is_some()
            || self
                .fs
                .path_identity(&self.wal_path)
                .ok()
                .flatten()
                .is_some();
        health.wal_file_exists = file_exists;
        health.current_seq = self.current_seq();
        health.healthy = health.wal_dir_exists
            && health.wal_dir_writable
            && !(health.current_seq > 0 && !health.wal_file_exists)
            && health.unhealthy_reason.is_none();
        health
    }

    /// 先同步並關閉兩個 handle，再以 no-replace 語意歸檔現行檔。
    pub fn reset(&self) -> Result<WalReset, PalError> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.closed {
            return Err(PalError::plain(
                PalErrorKind::Io,
                "WalClosed: writer closed",
            ));
        }
        // C9：重設之前到達的 RX 屬於歸檔檔。
        self.write_staged_locked(&mut inner);
        let previous_seq = inner.seq;
        let timestamp = strftime_utc(self.clock.wall_unix_us(), "%Y%m%d-%H%M%S");

        for target in [Target::Wal, Target::Mirror] {
            if inner.file(target).is_some() {
                if let Some(error) = self.close_handle_locked(&mut inner, target, true) {
                    for reopen in [Target::Wal, Target::Mirror] {
                        let _ = self.open_handle_locked(&mut inner, reopen);
                    }
                    return Err(error);
                }
            }
        }

        let mut wal_suffix = timestamp.clone();
        let mut renamed = false;
        for target in [Target::Wal, Target::Mirror] {
            let path = self.path_for(target);
            let size = match self.fs.size(path) {
                Ok(size) => size.unwrap_or(0),
                Err(error) => {
                    for reopen in [Target::Wal, Target::Mirror] {
                        let _ = self.open_handle_locked(&mut inner, reopen);
                    }
                    return Err(error);
                }
            };
            if size == 0 {
                continue;
            }
            let base = archive_path(path, &timestamp);
            match self.fs.rename_noreplace_or_suffix(path, &base) {
                Ok(archived) => {
                    renamed = true;
                    if target == Target::Wal {
                        self.index_lock().detach();
                        wal_suffix = archive_suffix(path, &archived, &timestamp);
                        inner.wal_path_expected = false;
                        inner.wal_identity = None;
                        inner.file_first_seq = None;
                        inner.file_first_seq_pending = true;
                    }
                    inner.set_size(target, None);
                    inner.set_dirty_tail(target, false);
                }
                Err(error) => {
                    for reopen in [Target::Wal, Target::Mirror] {
                        let _ = self.open_handle_locked(&mut inner, reopen);
                    }
                    return Err(error);
                }
            }
        }
        // Python reset 即使沒有可歸檔檔案，也會同步目錄。
        if let Err(error) = self.fs.sync_dir(&self.dir) {
            return Err(error);
        }

        inner.seq = 0;
        self.seq.store(0, Ordering::Release);
        inner.file_first_seq = None;
        inner.file_first_seq_pending = true;
        inner.wal_path_expected = false;
        inner.wal_identity = None;
        inner.last_identity_check_ns = None;
        inner.wal_size = if renamed {
            None
        } else {
            self.fs.size(&self.wal_path).ok().flatten()
        };
        inner.mirror_size = if renamed {
            None
        } else {
            self.fs.size(&self.mirror_path).ok().flatten()
        };
        self.refresh_health_locked(&inner);
        Ok(WalReset {
            previous_seq,
            rotated_suffix: wal_suffix,
        })
    }

    /// `from_seq` 為 `None` → 最新 `limit` 筆（W1，由檔尾往前讀）；否則為 `seq > from_seq` 的前 `limit` 筆
    /// （W2，由稀疏索引定位）。結果與 0.5.2 的整檔讀法相同；只讀到查詢開始時的檔案長度，檔案 I/O 期間不持任何鎖（W7）。
    pub fn tail_raw_with_meta(
        &self,
        from_seq: Option<i128>,
        com: Option<&str>,
        limit: i128,
    ) -> PalResult<(Vec<PyDict>, bool)> {
        let limit = usize::try_from(limit.max(0)).unwrap_or(usize::MAX);
        let Some(from) = from_seq else {
            let Some(file) = self.fs.open_read(&self.wal_path)? else {
                return Ok((Vec::new(), false));
            };
            let len = file.len()?;
            return read::tail_latest(&*file, len, com, limit, self.read_block);
        };
        self.range_snapshot(from, com, limit, false)
            .map(|report| (report.rows, report.truncated))
    }

    /// 範圍查詢加上同一份檔案快照的 `available_from_seq`（`wal.range` 與 `log.tail_*` 範圍模式，issue 272 W6）。
    pub fn tail_range_report(
        &self,
        from_seq: i128,
        com: Option<&str>,
        limit: i128,
    ) -> PalResult<WalTailReport> {
        let limit = usize::try_from(limit.max(0)).unwrap_or(usize::MAX);
        self.range_snapshot(from_seq, com, limit, true)
    }

    fn range_snapshot(
        &self,
        from: i128,
        com: Option<&str>,
        limit: usize,
        with_available: bool,
    ) -> PalResult<WalTailReport> {
        // 索引快照先於開檔與取得長度：之後的 append 只會讓檔案變長，快照仍可用；輪替或替換由檔案身分排除。
        // 長度只取這一次，索引定位與退回整檔掃描都以它為界（W7）。
        let hint = self.index_lock().hint(from);
        let Some(file) = self.fs.open_read(&self.wal_path)? else {
            return Ok(WalTailReport {
                rows: Vec::new(),
                truncated: false,
                available_from_seq: None,
            });
        };
        let len = file.len()?;
        let mut indexed = None;
        if let Some(hint) = &hint {
            if file.identity().is_ok_and(|identity| identity == hint.identity) {
                indexed =
                    read::tail_indexed(&*file, len, hint, from, com, limit, self.read_block)?;
                if indexed.is_none() {
                    // W8、W9：同一檔案與索引不符是外部改動，之後的查詢與寫入都不得再採用這份索引。
                    self.index_lock().abandon(&hint.identity);
                }
            }
        }
        #[cfg(test)]
        read::count_range_path(match (&indexed, &hint) {
            (Some(_), _) => 0,
            (None, Some(_)) => 1,
            (None, None) => 2,
        });
        // 採用索引時第一列剛驗證過，直接用記住的 seq；由檔頭掃描時順便記下第一個可見 seq，
        // 避免重複讀檔且確保任何讀取錯誤直接以 Err 傳回 RPC（FR-io-07）。
        let (rows, truncated, scanned_first) = match indexed {
            Some((rows, truncated)) => (rows, truncated, hint.as_ref().map(|h| h.first.seq)),
            None => read::tail_range_with_first(
                &*file,
                len,
                0,
                from,
                com,
                limit,
                self.read_block,
                with_available,
            )?,
        };
        let available_from_seq = if with_available { scanned_first } else { None };
        Ok(WalTailReport {
            rows,
            truncated,
            available_from_seq,
        })
    }

    /// 現行檔第一個會被讀取 API 走訪的列的 seq（W3）。寫入端記住第一列的 seq、長度與內容雜湊；查詢時只讀第一列
    /// 比對，不符或未記錄時由檔頭掃描。路徑不存在或讀取錯誤回 `None`。
    pub fn available_from_seq(&self) -> Option<i128> {
        let first = self.index_lock().first_anchor();
        let file = self.fs.open_read(&self.wal_path).ok().flatten()?;
        let len = file.len().ok()?;
        read::available_with(&*file, len, first, self.read_block)
            .ok()
            .flatten()
    }

    pub fn wal_path(&self) -> PathBuf {
        self.wal_path.clone()
    }

    pub fn mirror_path(&self) -> PathBuf {
        self.mirror_path.clone()
    }

    /// 同步並各自關閉常駐 handle；呼叫後不再接受寫入。
    pub fn shutdown(&self) -> PalResult<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.closed {
            self.write_staged_locked(&mut inner);
        }
        inner.closed = true;
        let mut first_error = None;
        for target in [Target::Wal, Target::Mirror] {
            if let Some(error) = self.close_handle_locked(&mut inner, target, true) {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        if let Some(error) = first_error {
            inner.last_write_error = Some(write_error_text(&error));
            self.refresh_health_locked(&inner);
            Err(error)
        } else {
            self.refresh_health_locked(&inner);
            Ok(())
        }
    }

    fn reload_startup_state_locked(&self, inner: &mut WalInner) -> PalResult<()> {
        // 掃描期間不持索引鎖：建好再整個換上（查詢端只會短暫取索引鎖）。
        let mut index = self.index_lock().empty_like();
        let scanned = read::startup_scan(&*self.fs, &self.wal_path, self.read_block, &mut index);
        *self.index_lock() = index;
        let bytes = scanned?;
        let (seq, file_first_seq, first_nonempty_seen, sequence_overflow) = bytes
            .as_ref()
            .map(|scan| (scan.max_seq, scan.first_seq, scan.first_nonempty_seen, scan.overflow))
            .unwrap_or((0, None, false, false));
        inner.seq = seq;
        self.seq.store(seq, Ordering::Release);
        inner.file_first_seq = file_first_seq;
        inner.file_first_seq_pending = !first_nonempty_seen;
        inner.wal_size = self.fs.size(&self.wal_path).ok().flatten();
        inner.wal_path_expected = bytes.is_some();
        inner.wal_identity = self.fs.path_identity(&self.wal_path).ok().flatten();
        inner.dirty_wal_tail = bytes.as_ref().is_some_and(|scan| scan.dirty_tail);
        inner.dir_exists = self.current_dir_exists(inner.dir_exists);
        inner.startup_read_failed = false;
        if sequence_overflow {
            inner.unhealthy_reason = Some("write_failed");
            inner.last_write_error = Some("OverflowError: WAL sequence exceeds u64".into());
        } else {
            if inner.unhealthy_reason == Some("write_failed") {
                inner.unhealthy_reason = None;
            }
            inner.last_write_error = None;
        }
        self.refresh_health_locked(inner);
        if sequence_overflow {
            return Err(PalError::plain(
                PalErrorKind::Io,
                "WAL sequence exceeds u64",
            ));
        }
        Ok(())
    }

    fn warn(&self, message: &str) {
        let sink = self
            .warn_sink
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        sink(message);
    }

    fn warn_dir_recreated(&self, cause: &str) {
        self.warn(&format!(
            "WAL 目錄 {} 消失，已重建並續寫（原因：{}）；消失期間的紀錄無法復原",
            self.dir.display(),
            cause
        ));
    }

    fn next_seq_locked(&self, inner: &mut WalInner) -> u64 {
        inner.seq = inner.seq.saturating_add(1);
        self.seq.store(inner.seq, Ordering::Release);
        inner.seq
    }

    fn path_for(&self, target: Target) -> &Path {
        match target {
            Target::Wal => &self.wal_path,
            Target::Mirror => &self.mirror_path,
        }
    }

    fn observe_sizes(&self) -> SizeSnapshot {
        let (wal, wal_error) = match self.fs.size(&self.wal_path) {
            Ok(size) => (size, false),
            Err(_) => (None, true),
        };
        let (mirror, mirror_error) = match self.fs.size(&self.mirror_path) {
            Ok(size) => (size, false),
            Err(_) => (None, true),
        };
        SizeSnapshot {
            wal,
            mirror,
            wal_error,
            mirror_error,
        }
    }

    fn check_identity_locked(
        &self,
        inner: &mut WalInner,
        sizes: &SizeSnapshot,
        now_ns: u64,
        force: bool,
    ) -> (Option<&'static str>, HashSet<TargetKey>) {
        let mut skip = HashSet::new();
        if sizes.wal_error {
            skip.insert(TargetKey::Wal);
        }
        if sizes.mirror_error {
            skip.insert(TargetKey::Mirror);
        }

        let wal_expected = inner.wal_path_expected || inner.wal_file.is_some();
        let wal_history_exists = wal_expected || inner.mirror_file.is_some() || inner.seq > 0;
        let dir_exists = self.current_dir_exists(inner.dir_exists);
        inner.dir_exists = dir_exists;
        let directory_missing = wal_history_exists && !dir_exists;
        let mut wal_reason = if directory_missing && wal_expected {
            Some("dir_missing")
        } else {
            None
        };
        if wal_reason.is_none()
            && wal_expected
            && sizes.wal.is_none()
            && !sizes.wal_error
            && !directory_missing
        {
            wal_reason = Some("external_unlink");
        }

        for target in [Target::Wal, Target::Mirror] {
            if inner.file(target).is_none() || sizes.errored(target) {
                continue;
            }
            if directory_missing || sizes.get(target).is_none() {
                if target == Target::Wal {
                    wal_reason = Some(if directory_missing {
                        "dir_missing"
                    } else {
                        "external_unlink"
                    });
                } else {
                    let _ = self.close_handle_locked(inner, target, false);
                    inner.set_dirty_tail(target, false);
                }
            }
        }

        let due = force
            || inner
                .last_identity_check_ns
                .is_none_or(|last| now_ns.saturating_sub(last) >= IDENTITY_CHECK_INTERVAL_NS);
        if !due {
            return (wal_reason, skip);
        }
        inner.last_identity_check_ns = Some(now_ns);

        for target in [Target::Wal, Target::Mirror] {
            if inner.file(target).is_none() || skip.contains(&TargetKey::from(target)) {
                continue;
            }
            if target == Target::Wal && wal_reason.is_some() {
                continue;
            }
            if sizes.get(target).is_none() {
                if target == Target::Wal {
                    wal_reason = Some("external_unlink");
                } else {
                    let _ = self.close_handle_locked(inner, target, false);
                    inner.set_dirty_tail(target, false);
                }
                continue;
            }
            let path_identity = match self.fs.path_identity(self.path_for(target)) {
                Ok(identity) => identity,
                Err(_) => {
                    skip.insert(TargetKey::from(target));
                    continue;
                }
            };
            let Some(path_identity) = path_identity else {
                if target == Target::Wal {
                    wal_reason = Some("external_unlink");
                } else {
                    let _ = self.close_handle_locked(inner, target, false);
                    inner.set_dirty_tail(target, false);
                }
                continue;
            };
            if path_identity == FileIdentity(0, 0) {
                if target == Target::Wal {
                    wal_reason = Some("external_unlink");
                } else {
                    let _ = self.close_handle_locked(inner, target, false);
                    inner.set_dirty_tail(target, false);
                }
                continue;
            }
            let handle_identity = match inner.file(target).as_ref().unwrap().identity() {
                Ok(identity) => identity,
                Err(_) => {
                    skip.insert(TargetKey::from(target));
                    continue;
                }
            };
            if target == Target::Wal {
                inner.wal_identity = Some(handle_identity.clone());
            }
            let reason = if path_identity != handle_identity {
                Some("replaced")
            } else {
                match inner.file(target).as_ref().unwrap().unlinked() {
                    Ok(true) => Some("external_unlink"),
                    Ok(false) => None,
                    Err(_) => {
                        skip.insert(TargetKey::from(target));
                        None
                    }
                }
            };
            if let Some(reason) = reason {
                if target == Target::Wal {
                    wal_reason = Some(reason);
                } else {
                    let _ = self.close_handle_locked(inner, target, false);
                    inner.set_dirty_tail(target, false);
                    inner.mirror_size = sizes.mirror;
                }
            }
        }
        (wal_reason, skip)
    }

    fn begin_recreate_locked(&self, inner: &mut WalInner, reason: &'static str) {
        if inner.pending_recreate.is_some() {
            return;
        }
        let previous_identity = inner
            .wal_file
            .as_ref()
            .and_then(|file| file.identity().ok())
            .or_else(|| inner.wal_identity.clone())
            .map(identity_text);
        let file_first_seq = inner.file_first_seq;
        let _ = self.close_handle_locked(inner, Target::Wal, false);
        // 路徑已不指向索引描述的檔案；重建開檔時再依新檔同步。
        self.index_lock().detach();
        inner.dirty_wal_tail = false;
        inner.pending_recreate = Some(PendingRecreate {
            reason,
            previous_identity,
            file_first_seq,
            warning_cause: Some(format!(
                "[Errno 2] WAL 檔案路徑消失: '{}'",
                self.dir.display()
            )),
            recreated_counted: false,
        });
        inner.wal_size = None;
    }

    fn attempt_recreate_locked(&self, inner: &mut WalInner, now_ns: u64) -> bool {
        let Some(pending) = inner.pending_recreate.as_ref() else {
            return true;
        };
        if inner
            .next_recreate_at_ns
            .is_some_and(|deadline| now_ns < deadline)
        {
            return false;
        }
        let reason = pending.reason;
        let previous_identity = pending.previous_identity.clone();
        let file_first_seq = pending.file_first_seq;
        let warning_cause = pending.warning_cause.clone();
        let recreated_counted = pending.recreated_counted;

        match self
            .fs
            .ensure_dir(&self.dir)
            .and_then(|()| self.open_handle_locked(inner, Target::Wal))
        {
            Ok(()) => {}
            Err(error) => {
                self.schedule_recreate_failure(inner, &error, now_ns);
                return false;
            }
        }
        let size = self.fs.size(&self.wal_path).ok().flatten().unwrap_or(0);
        let identity = inner
            .wal_file
            .as_ref()
            .and_then(|handle| handle.identity().ok());
        inner.wal_size = Some(size);
        inner.wal_path_expected = true;
        inner.wal_identity = identity;
        inner.last_identity_check_ns = Some(now_ns);

        let needs_termination = match self.fs.tail_needs_termination(&self.wal_path) {
            Ok(needs) => needs,
            Err(error) => {
                let _ = self.close_handle_locked(inner, Target::Wal, false);
                self.schedule_recreate_failure(inner, &error, now_ns);
                return false;
            }
        };
        if needs_termination {
            if let Err(error) = self.write_attempt_locked(inner, Target::Wal, b"\n") {
                let _ = self.close_handle_locked(inner, Target::Wal, false);
                self.schedule_recreate_failure(inner, &error.error, now_ns);
                return false;
            }
            inner.dirty_wal_tail = false;
        }

        let last_seq = inner.seq;
        let range = file_first_seq
            .filter(|first| *first >= 1 && last_seq >= *first)
            .map(|first| (first, last_seq));
        let meta = wal_recreated_meta(reason, previous_identity.as_deref(), range);
        let record = self.new_meta_record_locked(inner, now_ns, meta);
        let mut line = record.to_line().into_bytes();
        line.push(b'\n');
        let written = self.write_target_locked(inner, Target::Wal, &line);
        self.note_wal_row(record.seq, &line, written.is_ok());
        if let Err(error) = written {
            let _ = self.close_handle_locked(inner, Target::Wal, false);
            self.schedule_recreate_failure(inner, &error, now_ns);
            return false;
        }

        let _ = self.open_handle_locked(inner, Target::Mirror);
        inner.file_first_seq = Some(record.seq);
        inner.file_first_seq_pending = false;
        if !recreated_counted {
            inner.recreated_count += 1;
        }
        if !recreated_counted {
            self.warn_dir_recreated(warning_cause.as_deref().unwrap_or(reason));
        }
        inner.pending_recreate = None;
        inner.recreate_failures = 0;
        inner.next_recreate_at_ns = None;
        inner.unhealthy_reason = None;
        self.refresh_health_locked(inner);
        true
    }

    fn schedule_recreate_failure(&self, inner: &mut WalInner, error: &PalError, now_ns: u64) {
        inner.recreate_failures += 1;
        let delay = if inner.recreate_failures <= RECREATE_BACKOFF_NS.len() {
            RECREATE_BACKOFF_NS[inner.recreate_failures - 1]
        } else {
            let index = (inner.recreate_failures - RECREATE_BACKOFF_NS.len() - 1)
                .min(RECREATE_RETRY_INTERVALS_NS.len() - 1);
            RECREATE_RETRY_INTERVALS_NS[index]
        };
        inner.next_recreate_at_ns = Some(now_ns.saturating_add(delay));
        inner.unhealthy_reason = Some("recreate_failed");
        inner.last_write_error = Some(write_error_text(error));
        self.warn(&format!(
            "WAL 重建失敗（best-effort 延後重試）：{}",
            error.py_message
        ));
        self.refresh_health_locked(inner);
    }

    fn new_meta_record_locked(
        &self,
        inner: &mut WalInner,
        mono_ns: u64,
        meta: PyDict,
    ) -> WalRecord {
        let seq = self.next_seq_locked(inner);
        WalRecord {
            seq,
            mono_ts_ns: mono_ns,
            wall_ts: iso_utc_now(self.clock.wall_unix_us()),
            com: Some("WAL".to_string()),
            dir: "META".to_string(),
            source: "system".to_string(),
            cmd_id: None,
            len: 0,
            crc32_hex: "00000000".to_string(),
            payload_b64: String::new(),
            loss_flag: true,
            meta,
            rotation_failed: None,
        }
    }

    /// 檔案超過上限時輪替；回傳本次呼叫是否有輪替嘗試失敗（best-effort，續用既有檔）。
    ///
    /// OD-19（`wal.py` `_rotate_if_needed`）：close(sync)／rename／sync_dir 的暫時性錯誤走
    /// [`Self::schedule_rotate_retry_locked`] 有界退避；未到 `next_at` 者不嘗試、不計數；檔案已不存在或
    /// 已低於門檻 → 先前排程的輪替不再需要（#88）；非暫時性錯誤移除排程並告警。
    fn rotate_if_needed_locked(
        &self,
        inner: &mut WalInner,
        sizes: &SizeSnapshot,
        skip: &HashSet<TargetKey>,
    ) -> bool {
        let mut failed = false;
        let timestamp = strftime_utc(self.clock.wall_unix_us(), "%Y%m%d-%H%M%S");
        for target in [Target::Wal, Target::Mirror] {
            if skip.contains(&TargetKey::from(target)) || sizes.errored(target) {
                continue;
            }
            let Some(size) = sizes.get(target) else {
                inner.rotate_pending[target.index()] = None;
                continue;
            };
            if size < self.rotate_bytes {
                inner.rotate_pending[target.index()] = None;
                inner.set_size(target, Some(size));
                continue;
            }
            if inner.rotate_pending[target.index()]
                .is_some_and(|pending| self.clock.mono_ns() < pending.next_at_ns)
            {
                continue;
            }
            let path = self.path_for(target);
            if inner.file(target).is_none() {
                if let Err(error) = self.open_handle_locked(inner, target) {
                    self.rotate_failed_locked(inner, target, &error);
                    failed = true;
                    continue;
                }
            }
            if let Some(error) = self.close_handle_locked(inner, target, true) {
                self.rotate_failed_locked(inner, target, &error);
                failed = true;
                let _ = self.open_handle_locked(inner, target);
                continue;
            }
            let base = archive_path(path, &timestamp);
            match self.fs.rename_noreplace_or_suffix(path, &base) {
                Ok(_) => {
                    inner.rotate_pending[target.index()] = None;
                    inner.set_size(target, None);
                    inner.set_dirty_tail(target, false);
                    if target == Target::Wal {
                        self.index_lock().detach();
                        inner.wal_path_expected = false;
                        inner.wal_identity = None;
                        inner.file_first_seq = Some(inner.seq.saturating_add(1));
                        inner.file_first_seq_pending = false;
                    }
                    // Python：sync_dir 與 rename 同在 try 區塊內，其暫時性錯誤同樣排程重試（即使 rename 已完成）。
                    if let Err(error) = self.fs.sync_dir(&self.dir) {
                        self.rotate_failed_locked(inner, target, &error);
                        failed = true;
                    }
                }
                Err(error) => {
                    self.rotate_failed_locked(inner, target, &error);
                    failed = true;
                    let _ = self.open_handle_locked(inner, target);
                }
            }
        }
        failed
    }

    /// 輪替失敗的計數、排程與告警節流（`wal.py` `_rotate_if_needed` 的 `except OSError` 分支）。
    fn rotate_failed_locked(&self, inner: &mut WalInner, target: Target, error: &PalError) {
        let warn_now = if is_transient_rotate_error(error) {
            let newly_deferred = self.schedule_rotate_retry_locked(inner, target);
            let now = self.clock.mono_ns();
            let pending = inner.rotate_pending[target.index()]
                .as_mut()
                .expect("schedule_rotate_retry_locked 已建立 pending");
            // 首次失敗與轉入延遲時告警；持續延遲則每分鐘最多一筆。
            let warn_now = newly_deferred
                || pending.failures == 1
                || (pending.deferred
                    && pending.last_warning_at_ns.is_some_and(|at| {
                        now.saturating_sub(at) >= WAL_DEFERRED_WARNING_INTERVAL_NS
                    }));
            if warn_now {
                pending.last_warning_at_ns = Some(now);
            }
            warn_now
        } else {
            inner.rotate_pending[target.index()] = None;
            true
        };
        if warn_now {
            self.warn_rotate_failed(self.path_for(target), error);
        }
    }

    /// 記錄一次暫時性輪替失敗並排程下一次嘗試；回傳是否剛轉入延遲佇列（`_schedule_rotate_retry_locked`）。
    fn schedule_rotate_retry_locked(&self, inner: &mut WalInner, target: Target) -> bool {
        inner.rotate_retry += 1;
        let now = self.clock.mono_ns();
        let pending = inner.rotate_pending[target.index()].get_or_insert_with(RotatePending::default);
        pending.failures += 1;
        if pending.failures <= WAL_ROTATE_RETRY_BACKOFF_NS.len() {
            pending.deferred = false;
            pending.next_at_ns = now.saturating_add(WAL_ROTATE_RETRY_BACKOFF_NS[pending.failures - 1]);
            return false;
        }
        let newly_deferred = !pending.deferred;
        pending.deferred = true;
        pending.next_at_ns = now.saturating_add(WAL_DEFERRED_DELETE_INTERVAL_NS);
        if newly_deferred {
            inner.rotate_deferred += 1;
        }
        newly_deferred
    }

    /// 非阻塞服務到期的延後輪替（`wal.py` `WalWriter.tick`）：主鎖被佔用時立即返回 `false`、不等待；
    /// 無待完成輪替時不動作。現行檔的延後輪替在本次 tick 完成時，於新現行檔寫
    /// `WAL_ROTATED_AFTER_DEFERRAL` 連續性 META。回傳本次是否有輪替嘗試失敗。
    pub fn tick(&self) -> bool {
        let Ok(mut guard) = self.inner.try_lock() else {
            return false;
        };
        let inner = &mut *guard;
        if inner.closed || inner.rotate_pending.iter().all(Option::is_none) {
            return false;
        }
        // C9：較早到達的 RX 排在連續性 META 之前；這次寫入可能順帶完成輪替，與一般寫入相同。
        self.write_staged_locked(inner);
        let wal_expected_before = inner.wal_path_expected;
        let sizes = self.observe_sizes();
        let failed = self.rotate_if_needed_locked(inner, &sizes, &HashSet::new());
        if wal_expected_before && !inner.wal_path_expected {
            self.write_rotation_continuity_meta_locked(inner);
        }
        self.refresh_health_locked(inner);
        failed
    }

    /// tick 驅動的現行檔輪替完成後寫 `WAL_ROTATED_AFTER_DEFERRAL` META（`_write_rotation_continuity_meta_locked`）。
    fn write_rotation_continuity_meta_locked(&self, inner: &mut WalInner) {
        match self.fs.size(&self.wal_path) {
            Ok(None) => {}
            Ok(Some(_)) | Err(_) => return,
        }
        let archived_through = inner.seq;
        let mut meta = PyDict::new();
        meta.insert("event", PyValue::from("WAL_ROTATED_AFTER_DEFERRAL"));
        meta.insert(
            "archived_through_seq",
            PyValue::Int(PyInt::Small(i128::from(archived_through))),
        );
        let record = self.new_meta_record_locked(inner, self.clock.mono_ns(), meta);
        let mut line = record.to_line().into_bytes();
        line.push(b'\n');
        let written = self.write_target_locked(inner, Target::Wal, &line);
        self.note_wal_row(record.seq, &line, written.is_ok());
        if let Err(error) = written {
            inner.write_failures += 1;
            inner.last_write_error = Some(write_error_text(&error));
            inner.unhealthy_reason = Some("write_failed");
            return;
        }
        let _ = self.open_handle_locked(inner, Target::Mirror);
        inner.file_first_seq = Some(record.seq);
        inner.file_first_seq_pending = false;
        inner.wal_path_expected = true;
        inner.unhealthy_reason = None;
    }

    fn warn_rotate_failed(&self, path: &Path, error: &PalError) {
        self.warn(&format!(
            "WAL 輪替失敗（best-effort 續用既有檔案，不殺 reader）：{}：{}",
            path.display(),
            error.py_message
        ));
    }

    fn open_handle_locked(&self, inner: &mut WalInner, target: Target) -> PalResult<()> {
        if inner.file(target).is_some() {
            return Ok(());
        }
        let opened = self.fs.open_append_private(self.path_for(target))?;
        let handle = opened.file;
        // 收緊權限失敗不阻擋記錄，handle 照常使用；整個生命週期只告警一次。
        if let Some(error) = opened.tighten_error {
            if !self.tighten_warned.swap(true, Ordering::Relaxed) {
                self.warn(&format!(
                    "WAL／mirror 檔無法收緊為只有擁有者可讀（照常寫入，整個生命週期只告警一次）：{}：{}",
                    self.path_for(target).display(),
                    error.py_message
                ));
            }
        }
        let observed_size = self.fs.size(self.path_for(target)).ok().flatten();
        let size = observed_size.unwrap_or(0);
        let identity = handle.identity().ok();
        *inner.file_mut(target) = Some(handle);
        inner.set_size(target, Some(size));
        if target == Target::Wal {
            self.index_lock().sync_open(identity.as_ref(), observed_size);
            inner.wal_path_expected = true;
            inner.wal_identity = identity;
            inner.last_identity_check_ns = Some(self.clock.mono_ns());
        }
        Ok(())
    }

    fn close_handle_locked(
        &self,
        inner: &mut WalInner,
        target: Target,
        sync: bool,
    ) -> Option<PalError> {
        let Some(mut handle) = inner.file_mut(target).take() else {
            return None;
        };
        let mut first_error = if sync { handle.sync().err() } else { None };
        if let Err(error) = handle.close() {
            if first_error.is_none() {
                first_error = Some(error);
            }
        }
        first_error
    }

    fn write_attempt_locked(
        &self,
        inner: &mut WalInner,
        target: Target,
        bytes: &[u8],
    ) -> Result<(), WalWriteError> {
        if let Err(error) = self.open_handle_locked(inner, target) {
            return Err(WalWriteError { sent: 0, error });
        }
        let result = inner
            .file_mut(target)
            .as_mut()
            .expect("open_handle_locked 已建立 handle")
            .write_all_flush(bytes);
        match result {
            Ok(()) => {
                self.add_size(inner, target, bytes.len());
                if target == Target::Wal {
                    self.index_lock().add_written(bytes);
                }
                Ok(())
            }
            Err(error) => {
                let sent = error.sent.min(bytes.len());
                self.add_size(inner, target, sent);
                if target == Target::Wal {
                    self.index_lock().add_written(&bytes[..sent]);
                }
                Err(error)
            }
        }
    }

    fn add_size(&self, inner: &mut WalInner, target: Target, count: usize) {
        let size = inner.size(target).unwrap_or(0).saturating_add(count as u64);
        inner.set_size(target, Some(size));
    }

    /// 一列 WAL 寫入完成後更新索引：完整寫出 → 記錄列首位移；失敗（可能留下半列）→ 保守處理（issue 272）。
    fn note_wal_row(&self, seq: u64, line: &[u8], written: bool) {
        let mut index = self.index_lock();
        if written {
            index.note_written_row(seq, line);
        } else {
            index.note_failed_row(seq);
        }
    }

    fn write_target_locked(
        &self,
        inner: &mut WalInner,
        target: Target,
        data: &[u8],
    ) -> Result<(), PalError> {
        let mut buffer = Vec::new();
        let term = usize::from(inner.dirty_tail(target));
        if term != 0 {
            buffer.push(b'\n');
        }
        buffer.extend_from_slice(data);

        match self.write_attempt_locked(inner, target, &buffer) {
            Ok(()) => {
                inner.set_dirty_tail(target, false);
                return Ok(());
            }
            Err(first) => {
                let sent = first.sent.min(buffer.len());
                if sent >= buffer.len() {
                    inner.set_dirty_tail(target, false);
                    inner.last_write_error = Some(write_error_text(&first.error));
                    return Ok(());
                }
                if sent > 0 {
                    return match self.write_attempt_locked(inner, target, &buffer[sent..]) {
                        Ok(()) => {
                            inner.set_dirty_tail(target, false);
                            inner.last_write_error = Some(write_error_text(&first.error));
                            Ok(())
                        }
                        Err(retry) => {
                            let confirmed =
                                sent.saturating_add(retry.sent.min(buffer.len() - sent));
                            inner.set_dirty_tail(
                                target,
                                dirty_tail_after(term, confirmed, buffer.len()),
                            );
                            Err(retry.error)
                        }
                    };
                }

                let directory_missing = first.error.kind == PalErrorKind::NotFound;
                let previous_identity = inner
                    .wal_identity
                    .clone()
                    .map(|identity| identity_text(identity));
                let file_first_seq = inner.file_first_seq;
                if let Some(error) = self.close_handle_locked(inner, target, false) {
                    inner.set_dirty_tail(target, term > 0);
                    return Err(error);
                }
                if let Err(error) = self.fs.ensure_dir(&self.dir) {
                    inner.set_dirty_tail(target, term > 0);
                    return Err(error);
                }
                match self.write_attempt_locked(inner, target, &buffer) {
                    Ok(()) => {
                        inner.set_dirty_tail(target, false);
                        inner.last_write_error = Some(write_error_text(&first.error));
                        if directory_missing {
                            inner.recreated_count += 1;
                            if target == Target::Wal {
                                inner.pending_recreate = Some(PendingRecreate {
                                    reason: "dir_missing",
                                    previous_identity,
                                    file_first_seq,
                                    warning_cause: Some(first.error.py_message.clone()),
                                    recreated_counted: true,
                                });
                            }
                            self.warn_dir_recreated(&first.error.py_message);
                        }
                        Ok(())
                    }
                    Err(retry) => {
                        let confirmed = retry.sent.min(buffer.len());
                        inner.set_dirty_tail(
                            target,
                            dirty_tail_after(term, confirmed, buffer.len()),
                        );
                        Err(retry.error)
                    }
                }
            }
        }
    }

    /// 拒絕寫入違反契約跨欄位不變式的紀錄，不推進序號，沿既有 WAL 健康與 loss 機制回報。
    pub(crate) fn record_validation_failure(&self, reason: &str) -> WalAppend {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.record_validation_failure_locked(&mut inner, reason)
    }

    fn record_validation_failure_locked(&self, inner: &mut WalInner, reason: &str) -> WalAppend {
        inner.write_failures += 1;
        inner.last_write_error = Some(format!("ValueError: {reason}"));
        inner.unhealthy_reason = Some("write_failed");
        self.warn(&format!("WAL append 契約驗證失敗（略過不寫）：{reason}"));
        self.refresh_health_locked(inner);
        WalAppend {
            seq: inner.seq,
            ok: false,
            loss_flag: true,
        }
    }

    /// J11：待輪替工作新增／清空時叫醒裝置監看的期限計算，不需要常態 Tick。
    pub fn subscribe_maintenance(&self) -> crossbeam_channel::Receiver<()> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.maintenance.lock().unwrap_or_else(|e| e.into_inner()).1.push(tx);
        rx
    }
    pub fn has_maintenance(&self) -> bool {
        self.maintenance.lock().unwrap_or_else(|e| e.into_inner()).0
    }
    fn refresh_health_locked(&self, inner: &WalInner) {
        {
            let mut state = self.maintenance.lock().unwrap_or_else(|e| e.into_inner());
            let pending = !inner.closed && inner.rotate_pending.iter().any(Option::is_some);
            if pending != state.0 {
                state.0 = pending;
                state.1.retain(|tx| !matches!(tx.try_send(()), Err(crossbeam_channel::TrySendError::Disconnected(_))));
            }
        }
        let dir_writable = self.fs.dir_writable(&self.dir);
        let wal_file_exists = self.fs.size(&self.wal_path).ok().flatten().is_some()
            || self
                .fs
                .path_identity(&self.wal_path)
                .ok()
                .flatten()
                .is_some();
        let wal_dir_exists = self.current_dir_exists(inner.dir_exists) || wal_file_exists;
        let healthy = wal_dir_exists
            && dir_writable
            && !(inner.seq > 0 && !wal_file_exists)
            && inner.unhealthy_reason.is_none();
        let deferred_delete_pending = inner.rotate_pending.iter().flatten().filter(|p| p.deferred).count() as u64;
        {
            let snapshot = self.health_snapshot.read().unwrap_or_else(|e| e.into_inner());
            // X3：序號由 current_seq 原子值提供，健康內容相同時不配置路徑、不寫快照。
            if snapshot.wal_dir_exists == wal_dir_exists && snapshot.wal_file_exists == wal_file_exists
                && snapshot.wal_dir_writable == dir_writable && snapshot.write_failures == inner.write_failures
                && snapshot.last_write_error == inner.last_write_error && snapshot.recreated_count == inner.recreated_count
                && snapshot.rotate_retry == inner.rotate_retry && snapshot.rotate_deferred == inner.rotate_deferred
                && snapshot.deferred_delete_pending == deferred_delete_pending && snapshot.healthy == healthy
                && snapshot.unhealthy_reason == inner.unhealthy_reason
            {
                return;
            }
        }
        #[cfg(feature = "test-fakes")]
        self.c6_health_updates.fetch_add(1, Ordering::Relaxed);
        let snapshot = WalHealth {
            wal_dir: self.dir.to_string_lossy().into_owned(),
            wal_path: self.wal_path.to_string_lossy().into_owned(),
            wal_dir_exists,
            wal_file_exists,
            wal_dir_writable: dir_writable,
            current_seq: inner.seq,
            write_failures: inner.write_failures,
            last_write_error: inner.last_write_error.clone(),
            recreated_count: inner.recreated_count,
            rotate_retry: inner.rotate_retry,
            rotate_deferred: inner.rotate_deferred,
            deferred_delete_pending: inner
                .rotate_pending
                .iter()
                .flatten()
                .filter(|pending| pending.deferred)
                .count() as u64,
            healthy,
            unhealthy_reason: inner.unhealthy_reason,
        };
        *self
            .health_snapshot
            .write()
            .unwrap_or_else(|e| e.into_inner()) = snapshot;
        self.notify_health(!healthy);
    }

    fn notify_health(&self, unhealthy: bool) {
        if let Some(sink) = self.health_sink.get() {
            sink.set_wal_unhealthy(unhealthy);
        }
    }

    fn current_dir_exists(&self, fallback: bool) -> bool {
        match self.fs.path_identity(&self.dir) {
            Ok(Some(_)) => {
                self.dir_identity_known.store(true, Ordering::Relaxed);
                true
            }
            Ok(None) if self.dir_identity_known.load(Ordering::Relaxed) => false,
            Ok(None) | Err(_) => self.fs.dir_writable(&self.dir) || fallback,
        }
    }
}

#[derive(Hash, PartialEq, Eq)]
enum TargetKey {
    Wal,
    Mirror,
}

impl From<Target> for TargetKey {
    fn from(target: Target) -> Self {
        match target {
            Target::Wal => TargetKey::Wal,
            Target::Mirror => TargetKey::Mirror,
        }
    }
}

fn identity_text(identity: FileIdentity) -> String {
    format!("{}:{}", identity.0, identity.1)
}

fn write_error_text(error: &PalError) -> String {
    format!("{}: {}", error.py_exc_name(), error.py_message)
}

fn dirty_tail_after(term: usize, confirmed: usize, buffer_len: usize) -> bool {
    if term < confirmed && confirmed < buffer_len {
        true
    } else if confirmed <= term {
        confirmed < term
    } else {
        false
    }
}

fn archive_path(path: &Path, timestamp: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{timestamp}"));
    PathBuf::from(name)
}

fn archive_suffix(path: &Path, archived: &Path, timestamp: &str) -> String {
    let base = path.file_name().unwrap_or_default().to_string_lossy();
    let archived_name = archived.file_name().unwrap_or_default().to_string_lossy();
    archived_name
        .strip_prefix(&format!("{base}."))
        .unwrap_or(timestamp)
        .to_string()
}

/// 把 WAL 列解碼成 mirror 文字行，保留 Python 的 partial 尾段切片行為。
pub fn rows_to_text_lines(rows: &[PyDict]) -> Vec<String> {
    let mut text = String::new();
    for row in rows {
        let encoded = row
            .get("payload_b64")
            .and_then(PyValue::as_str)
            .unwrap_or("");
        if let Ok(decoded) = a2b_base64_lenient(encoded.as_bytes()) {
            text.push_str(&to_printable(&decoded));
        }
    }
    let mut lines = splitlines(&text)
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    if text.ends_with('\n') {
        return lines;
    }
    let consumed = lines.iter().map(|line| line.chars().count()).sum::<usize>()
        + lines.len().saturating_sub(1);
    let text_len = text.chars().count();
    if consumed < text_len {
        lines.push(text.chars().skip(consumed).collect());
    }
    lines
}

fn meta_nonneg_u64(meta: &PyDict, key: &str) -> Result<u64, String> {
    match meta.get(key) {
        Some(PyValue::Int(PyInt::Small(n))) if *n >= 0 => {
            u64::try_from(*n).map_err(|_| format!("command_prompt_decision {key} 超出 u64 範圍"))
        }
        other => Err(format!(
            "command_prompt_decision {key} 須為非負整數，實際 {other:?}"
        )),
    }
}

/// 寫出前檢查 `command_prompt_decision` META 之跨欄位與規則不變式（V051-5e51be4-4）。
fn validate_command_prompt_decision_meta_dict(meta: &PyDict) -> Result<(), String> {
    let observation_keys = [
        "observation_mode",
        "quiet_required_ns",
        "quiet_anchor_mono_ns",
        "decision_mono_ns",
        "rx_activity_generation",
        "candidate_position",
        "decision_kind",
    ];
    let observation_fields = observation_keys
        .iter()
        .filter(|key| meta.get(key).is_some())
        .count();
    if !matches!(observation_fields, 0 | 7) {
        return Err(format!(
            "command_prompt_decision 靜置觀測欄位必須全缺或成套出現，實際 {observation_fields}/7"
        ));
    }
    let expected_fields = if observation_fields == 0 { 17 } else { 24 };
    if meta.0.len() != expected_fields {
        return Err(format!(
            "command_prompt_decision 欄位數必須為 {expected_fields}，實際 {}",
            meta.0.len()
        ));
    }
    if meta.get("version") != Some(&PyValue::Int(PyInt::Small(1))) {
        return Err(format!(
            "command_prompt_decision version 必須為 1，實際 {:?}",
            meta.get("version")
        ));
    }
    let method = meta
        .get("method")
        .and_then(PyValue::as_str)
        .ok_or_else(|| "command_prompt_decision 缺有效 method 字串".to_string())?;
    if !matches!(method, "exact_literal" | "mutual_echo" | "regex_tail") {
        return Err(format!("command_prompt_decision 非法 method={method:?}"));
    }
    let heuristic = match meta.get("heuristic") {
        Some(PyValue::Bool(v)) => *v,
        other => {
            return Err(format!(
                "command_prompt_decision heuristic 須為布林，實際 {other:?}"
            ))
        }
    };
    let boundary_proven = match meta.get("boundary_proven") {
        Some(PyValue::Bool(v)) => *v,
        other => {
            return Err(format!(
                "command_prompt_decision boundary_proven 須為布林，實際 {other:?}"
            ))
        }
    };
    let _partial = match meta.get("partial") {
        Some(PyValue::Bool(v)) => *v,
        other => {
            return Err(format!(
                "command_prompt_decision partial 須為布林，實際 {other:?}"
            ))
        }
    };
    let reasons_list = meta
        .get("reasons")
        .and_then(PyValue::as_array)
        .ok_or_else(|| "command_prompt_decision reasons 須為陣列".to_string())?;
    let mut seen_reasons = HashSet::with_capacity(reasons_list.len());
    let mut has_tx_assumed = false;
    let mut has_unknown_origin = false;
    let mut has_quiet_settled = false;
    let mut has_middle_prompt = false;
    let mut has_post_prompt_lines = false;
    let mut has_quiet_not_reached = false;
    let mut has_quiet_starved = false;
    for item in reasons_list {
        let reason = item
            .as_str()
            .ok_or_else(|| format!("command_prompt_decision reason 須為字串：{item:?}"))?;
        if !matches!(
            reason,
            "regex_only"
                | "prompt_changed"
                | "symbol_suffix"
                | "inline_match"
                | "tx_boundary_echo_assumed"
                | "unknown_origin"
                | "rx_trimmed"
                | "quiet_settled"
                | "middle_prompt"
                | "post_prompt_lines"
                | "quiet_not_reached"
                | "quiet_starved"
        ) {
            return Err(format!("command_prompt_decision 非法 reason={reason:?}"));
        }
        if !seen_reasons.insert(reason) {
            return Err(format!("command_prompt_decision 重複 reason={reason:?}"));
        }
        if reason == "tx_boundary_echo_assumed" {
            has_tx_assumed = true;
        }
        if reason == "unknown_origin" {
            has_unknown_origin = true;
        }
        has_quiet_settled |= reason == "quiet_settled";
        has_middle_prompt |= reason == "middle_prompt";
        has_post_prompt_lines |= reason == "post_prompt_lines";
        has_quiet_not_reached |= reason == "quiet_not_reached";
        has_quiet_starved |= reason == "quiet_starved";
    }

    let _epoch = meta_nonneg_u64(meta, "epoch")?;
    let _prompt_revision = meta_nonneg_u64(meta, "prompt_revision")?;
    let _snapshot_revision = meta_nonneg_u64(meta, "snapshot_revision")?;
    let rx_from = meta_nonneg_u64(meta, "rx_from")?;
    let rx_through = meta_nonneg_u64(meta, "rx_through")?;
    let wal_after_seq = meta_nonneg_u64(meta, "wal_after_seq")?;
    let wal_through_seq = meta_nonneg_u64(meta, "wal_through_seq")?;
    let candidate_start = meta_nonneg_u64(meta, "candidate_start")?;
    let candidate_end = meta_nonneg_u64(meta, "candidate_end")?;
    let cut_start = match meta.get("cut_start") {
        Some(PyValue::Null) => None,
        Some(PyValue::Int(PyInt::Small(n))) if *n >= 0 => {
            Some(u64::try_from(*n).map_err(|_| "command_prompt_decision cut_start 超出 u64 範圍")?)
        }
        other => {
            return Err(format!(
                "command_prompt_decision cut_start 須為非負整數或 null，實際 {other:?}"
            ))
        }
    };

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
    if candidate_start > candidate_end {
        return Err(format!(
            "command_prompt_decision 跨欄位不變式違規：candidate_start ({candidate_start}) > candidate_end ({candidate_end})"
        ));
    }
    if let Some(cut) = cut_start {
        if cut != candidate_start {
            return Err(format!(
                "command_prompt_decision 跨欄位不變式違規：cut_start ({cut}) != candidate_start ({candidate_start})"
            ));
        }
    }

    if has_tx_assumed {
        if method == "mutual_echo" {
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
        if !heuristic || boundary_proven {
            return Err(
                "command_prompt_decision 規則違規：tx_boundary_echo_assumed 必須搭配 heuristic=true 且 boundary_proven=false"
                    .to_string(),
            );
        }
    }
    if method == "regex_tail" && (!heuristic || boundary_proven || reasons_list.is_empty()) {
        return Err(
            "command_prompt_decision 規則違規：regex_tail 必須 heuristic=true、boundary_proven=false 且 reasons 非空"
                .to_string(),
        );
    }
    if method == "mutual_echo" && heuristic {
        return Err(
            "command_prompt_decision 規則違規：mutual_echo 的 heuristic 必須為 false".to_string(),
        );
    }
    if method == "exact_literal" && !has_tx_assumed && !has_middle_prompt && heuristic {
        return Err(
            "command_prompt_decision 規則違規：未含 tx_boundary_echo_assumed 之 exact_literal 的 heuristic 必須為 false"
                .to_string(),
        );
    }
    let has_boundary_uncertainty = reasons_list.iter().any(|item| {
        item.as_str().is_some_and(|reason| !matches!(
            reason,
            "quiet_settled" | "middle_prompt" | "post_prompt_lines" | "quiet_not_reached"
                | "quiet_starved"
        ))
    });
    if boundary_proven
        && ((!has_middle_prompt && heuristic) || has_boundary_uncertainty)
    {
        return Err(
            "command_prompt_decision 規則違規：boundary_proven=true 只允許靜置原因，且僅 middle 候選可為 heuristic"
                .to_string(),
        );
    }
    if !boundary_proven && reasons_list.is_empty() {
        return Err(
            "command_prompt_decision 規則違規：boundary_proven=false 時 reasons 不得為空"
                .to_string(),
        );
    }
    if has_middle_prompt != has_post_prompt_lines {
        return Err(
            "command_prompt_decision 規則違規：middle_prompt 與 post_prompt_lines 必須同時出現"
                .to_string(),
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
    let has_observation_reason = has_quiet_settled
        || has_middle_prompt
        || has_post_prompt_lines
        || has_quiet_not_reached
        || has_quiet_starved;
    if observation_fields == 0 {
        if has_observation_reason {
            return Err(
                "command_prompt_decision 規則違規：靜置／中間候選原因缺少 line 決策觀測"
                    .to_string(),
            );
        }
        return Ok(());
    }

    if meta.get("observation_mode").and_then(PyValue::as_str) != Some("line_quiet") {
        return Err("command_prompt_decision observation_mode 必須為 line_quiet".to_string());
    }
    let quiet_required_ns = meta_nonneg_u64(meta, "quiet_required_ns")?;
    let quiet_anchor_mono_ns = meta_nonneg_u64(meta, "quiet_anchor_mono_ns")?;
    let decision_mono_ns = meta_nonneg_u64(meta, "decision_mono_ns")?;
    let _rx_activity_generation = meta_nonneg_u64(meta, "rx_activity_generation")?;
    let candidate_position = meta
        .get("candidate_position")
        .and_then(PyValue::as_str)
        .ok_or_else(|| "command_prompt_decision candidate_position 須為字串".to_string())?;
    if !matches!(candidate_position, "tail" | "middle") {
        return Err(format!(
                "command_prompt_decision 非法 candidate_position={candidate_position:?}"
        ));
    }
    let decision_kind = meta
        .get("decision_kind")
        .and_then(PyValue::as_str)
        .ok_or_else(|| "command_prompt_decision decision_kind 須為字串".to_string())?;
    if !matches!(decision_kind, "completed" | "deadline") {
        return Err(format!(
                "command_prompt_decision 非法 decision_kind={decision_kind:?}"
        ));
    }
    if (candidate_position == "middle") != has_middle_prompt {
        return Err(
                "command_prompt_decision 規則違規：candidate_position=middle 必須與 middle_prompt 一致"
                    .to_string(),
        );
    }
    if has_middle_prompt && !heuristic {
        return Err(
                "command_prompt_decision 規則違規：middle_prompt 必須為 heuristic=true".to_string(),
        );
    }
    if decision_kind == "deadline" && !has_quiet_not_reached {
        return Err(
            "command_prompt_decision 規則違規：deadline 必須含 quiet_not_reached".to_string(),
        );
    }
    if decision_kind == "completed" && has_quiet_not_reached {
        return Err(
            "command_prompt_decision 規則違規：completed 不得含 quiet_not_reached".to_string(),
        );
    }
    if candidate_position == "middle"
        && ((decision_kind == "completed" && !has_quiet_settled && !has_quiet_starved)
                || (decision_kind == "deadline" && !has_quiet_not_reached))
    {
        return Err(
            "command_prompt_decision 規則違規：middle 候選必須符合結算點的靜置原因".to_string(),
        );
    }
    let quiet_settled = decision_mono_ns >= quiet_anchor_mono_ns.saturating_add(quiet_required_ns);
    if has_quiet_starved && (decision_kind != "completed" || quiet_settled) {
        return Err(
            "command_prompt_decision 跨欄位不變式違規：quiet_starved 只用於 completed 且早於靜置期限"
                .to_string(),
        );
    }
    if decision_kind == "completed" && !has_quiet_starved && !quiet_settled {
        return Err(
            "command_prompt_decision 跨欄位不變式違規：completed 不得早於靜置期限".to_string(),
        );
    }
    Ok(())
}

mod read;
mod staged;

#[cfg(test)]
mod reference;

#[cfg(test)]
mod bounded_tests;

#[cfg(all(test, feature = "test-fakes"))]
mod c6_health_cost {
    use super::*;
    use sw_pal::fakes::{clock::FakeClock, wal_fs::FakeWalFs};
    fn append(w: &WalWriter) {
        assert!(w.append(WalAppendReq { com: "COM0", dir: "RX", source: "device",
            payload: b"hello", cmd_id: None, loss_flag: false, meta: None }).ok);
    }
    #[test]
    fn x3_health_snapshot_changes_only_on_transition() {
        let fs = FakeWalFs::new();
        let w = WalWriter::open(WalConfig { dir: "/c6".into(), rotate_bytes: u64::MAX }, fs.clone(), FakeClock::new());
        append(&w);
        let before = w.c6_health_updates.load(Ordering::Relaxed);
        append(&w);
        assert_eq!(w.health().current_seq, 2);
        assert_eq!(w.c6_health_updates.load(Ordering::Relaxed), before, "X3：健康狀態未變");
    }
    #[test]
    fn x3_permissions_and_late_sink_keep_current_values() {
        let fs = FakeWalFs::new();
        let w = WalWriter::open(WalConfig { dir: "/c6".into(), rotate_bytes: u64::MAX }, fs.clone(), FakeClock::new());
        append(&w); fs.set_dir_writable(Path::new("/c6"), false);
        assert!(!w.health().wal_dir_writable, "X3：查詢仍即時查看權限");
        assert!(w.append(WalAppendReq { com: "COM0", dir: "TX", source: "agent",
            payload: b"hello", cmd_id: None, loss_flag: false, meta: None }).ok);
        let sink = WalHealthFanout::new(); w.set_health_sink(sink.clone());
        assert!(sink.current(), "X3：晚註冊者繼承目前不健康狀態");
        fs.set_dir_writable(Path::new("/c6"), true); append(&w);
        assert!(!sink.current()); assert!(w.health().healthy);
    }
    /// X8：正常 RX 只查兩條路徑；到期、缺檔當筆恢復完整檢查。
    #[test]
    fn x2_append_file_status_query_budget() {
        let fs = FakeWalFs::new();
        let clock = FakeClock::new();
        let w = WalWriter::open(WalConfig { dir: "/c6".into(), rotate_bytes: u64::MAX }, fs.clone(), clock.clone());
        append(&w); fs.take_query_counts(); append(&w);
        let queries = fs.take_query_counts();
        assert_eq!(queries, [2, 0, 0, 0, 0], "X8：正常 RX 只查兩個路徑");
        clock.advance_now(std::time::Duration::from_millis(50)); append(&w);
        let queries = fs.take_query_counts();
        assert!(queries.iter().sum::<u64>() > 2, "X8：50 ms 到期當筆完整檢查 {queries:?}");
        fs.external_unlink(Path::new("/c6/raw.wal.ndjson")); append(&w);
        let queries = fs.take_query_counts();
        assert!(queries.iter().sum::<u64>() > 2, "X8：缺檔當筆完整檢查");
        let bytes = fs.contents(Path::new("/c6/raw.wal.ndjson")).unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("WAL_RECREATED_AFTER_EXTERNAL_UNLINK"));
    }
    #[test]
    fn c6_mixed_tx_does_not_postpone_rx_identity_check() {
        let fs = FakeWalFs::new(); let clock = FakeClock::new();
        let w = WalWriter::open(WalConfig { dir: "/c6".into(), rotate_bytes: u64::MAX }, fs.clone(), clock.clone());
        append(&w);
        clock.advance_now(std::time::Duration::from_millis(49));
        assert!(w.append(WalAppendReq { com: "COM0", dir: "TX", source: "agent",
            payload: b"tx", cmd_id: None, loss_flag: false, meta: None }).ok);
        fs.external_replace(Path::new("/c6/raw.wal.ndjson"), b"");
        clock.advance_now(std::time::Duration::from_millis(1));
        append(&w);
        let bytes = fs.contents(Path::new("/c6/raw.wal.ndjson")).unwrap();
        let rows: Vec<PyValue> = String::from_utf8(bytes).unwrap().lines()
            .map(|line| sw_proto::pyjson::loads(line).unwrap()).collect();
        assert_eq!(rows.len(), 2, "到期 RX 必須落在新 inode，且先寫重建 META");
        assert_eq!(rows[0].get("dir").and_then(PyValue::as_str), Some("META"));
        assert_eq!(rows[0].get("meta").and_then(|m| m.get("event")).and_then(PyValue::as_str), Some("WAL_RECREATED_AFTER_EXTERNAL_UNLINK"));
        assert_eq!(rows[1].get("dir").and_then(PyValue::as_str), Some("RX"));
        assert_eq!(rows[1].get("payload_b64").and_then(PyValue::as_str), Some("aGVsbG8="));
    }
    #[test]
    fn x9_non_rx_and_health_remain_immediate() {
        let fs = FakeWalFs::new();
        let w = WalWriter::open(WalConfig { dir: "/c6".into(), rotate_bytes: u64::MAX }, fs.clone(), FakeClock::new());
        append(&w);
        let sink = WalHealthFanout::new(); w.set_health_sink(sink.clone());
        for dir in ["TX", "META"] {
            fs.set_dir_writable(Path::new("/c6"), false); fs.take_query_counts();
            assert!(w.append(WalAppendReq { com: "COM0", dir, source: "agent", payload: b"x",
                cmd_id: None, loss_flag: false, meta: None }).ok);
            assert!(fs.take_query_counts().iter().sum::<u64>() > 2, "X9：非 RX 每筆完整檢查");
            assert!(sink.current(), "X9：TX/META 健康狀態即時");
            fs.set_dir_writable(Path::new("/c6"), true); append(&w);
            assert!(!sink.current(), "X8：不健康時即使 RX 也完整檢查");
        }
    }
    #[test]
    fn x10_rx_permission_notification_within_50ms() {
        let fs = FakeWalFs::new(); let clock = FakeClock::new();
        let w = WalWriter::open(WalConfig { dir: "/c6".into(), rotate_bytes: u64::MAX }, fs.clone(), clock.clone());
        append(&w); let sink = WalHealthFanout::new(); w.set_health_sink(sink.clone());
        fs.set_dir_writable(Path::new("/c6"), false);
        append(&w);
        assert!(!sink.current(), "X10：RX 完整檢查尚未到期");
        assert!(!w.health().healthy, "X9：health 查詢仍即時");
        clock.advance_now(std::time::Duration::from_millis(50)); append(&w);
        assert!(sink.current(), "X10：最晚 50 ms 的 RX 當筆通知");
    }
    #[test]
    fn x2_next_append_recreates_unlink_and_measures_queries() {
        let fs = FakeWalFs::new();
        let w = WalWriter::open(WalConfig { dir: "/c6".into(), rotate_bytes: u64::MAX }, fs.clone(), FakeClock::new());
        append(&w); fs.take_query_counts(); append(&w);
        eprintln!("C6 X2 normal queries={:?}", fs.take_query_counts());
        fs.external_unlink(Path::new("/c6/raw.wal.ndjson")); append(&w);
        let bytes = fs.contents(Path::new("/c6/raw.wal.ndjson")).unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains("WAL_RECREATED_AFTER_EXTERNAL_UNLINK"));
        assert_eq!(w.health().recreated_count, 1);
    }
}
