//! 背景命令 capture 與 agent log capture（Slice 2.1 Task 14；05 §1.1）。
//!
//! 對照 `session_manager.py` 的 `BackgroundCapture`（`add_chunk`／`maybe_finalize`）、
//! `get_background_result`（`itertools.islice` 語意）與 `SessionCapture`／`log_start`。

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use sw_pal::traits::Clock;
use sw_proto::pycompat::{PyErr, clean_text_cow, decode_utf8_replace_cow, strftime_local};
use sw_proto::pyjson::{PyDict, PyInt, PyValue};

use crate::Mono;
use crate::spool::{ChunkStore, Spool, SpoolReadError};

/// `BG_CAPTURE_MAX_BYTES`（4 MiB；Python 以字元數計）。
pub const BG_CAPTURE_MAX_BYTES: usize = 4 * 1024 * 1024;
/// `BG_CAPTURE_MAX_COUNT`。
pub const BG_CAPTURE_MAX_COUNT: usize = 64;

/// 遠端淘汰回呼：`(擁有者 session_id, cmd_id)`；由 manager 轉為對該 session 的 `ControlEvent::EvictCapture`。
pub type RemoteEvictor = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// 全 daemon 共用的 background capture 索引（Python `SessionManager._background` 為 manager 層全域 dict，
/// `_evict_background_locked` 依全域 `created_at` 淘汰；審查 F28）。capture 本體仍由各 session 持有，
/// 索引只記擁有者、`created_at`、插入序與是否 active（與 capture 的 `status` 同步）。
pub struct BackgroundIndex {
    inner: std::sync::Mutex<BackgroundIndexInner>,
    remote: std::sync::OnceLock<RemoteEvictor>,
    /// 0.5.3 D2：capture 內容的落地檔目錄（未設定＝全部留記憶體，同修正前）。
    spool: std::sync::OnceLock<Arc<Spool>>,
}

#[derive(Default)]
struct BackgroundIndexInner {
    next_seq: u64,
    /// cmd_id → (sid, created_at, seq, active)；插入序即 Python dict 序。
    entries: indexmap::IndexMap<String, (String, String, u64, bool)>,
}

impl BackgroundIndex {
    pub fn new() -> Arc<BackgroundIndex> {
        Arc::new(BackgroundIndex {
            inner: std::sync::Mutex::new(BackgroundIndexInner::default()),
            remote: std::sync::OnceLock::new(),
            spool: std::sync::OnceLock::new(),
        })
    }

    /// 0.5.3 D2：設定落地檔目錄（只生效一次；之後建立的 capture 才落地）。
    pub fn set_spool(&self, spool: Arc<Spool>) -> bool {
        self.spool.set(spool).is_ok()
    }

    /// 落地檔目錄（未設定為 `None`）。
    pub fn spool(&self) -> Option<Arc<Spool>> {
        self.spool.get().cloned()
    }

    /// 設定遠端淘汰回呼（只生效一次；未設定時跨 session 的淘汰只從索引移除）。
    pub fn set_remote_evictor(&self, f: RemoteEvictor) {
        let _ = self.remote.set(f);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BackgroundIndexInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 登錄新 capture（active）並依 `_evict_background_locked` 淘汰：總數超過 `BG_CAPTURE_MAX_COUNT` 時，
    /// 依 `created_at`（同值依插入序）移除最舊的已終結者，回傳被淘汰的 `(sid, cmd_id)`（呼叫端處理本 session 者，
    /// 其餘經遠端回呼）。active 者永不淘汰。
    pub fn register(&self, cmd_id: &str, sid: &str, created_at: &str) -> Vec<(String, String)> {
        let mut g = self.lock();
        let seq = g.next_seq;
        g.next_seq = g.next_seq.saturating_add(1);
        g.entries
            .insert(cmd_id.to_string(), (sid.to_string(), created_at.to_string(), seq, true));
        if g.entries.len() <= BG_CAPTURE_MAX_COUNT {
            return Vec::new();
        }
        let mut finalized: Vec<(String, u64, String, String)> = g
            .entries
            .iter()
            .filter(|(_, (_, _, _, active))| !*active)
            .map(|(id, (owner, at, seq, _))| (at.clone(), *seq, id.clone(), owner.clone()))
            .collect();
        sw_proto::sort::stable_sort(&mut finalized);
        let excess = g.entries.len() - BG_CAPTURE_MAX_COUNT;
        let victims: Vec<(String, String)> = finalized
            .into_iter()
            .take(excess)
            .map(|(_, _, id, owner)| (owner, id))
            .collect();
        for (_, id) in &victims {
            g.entries.shift_remove(id);
        }
        victims
    }

    /// 同步 capture 的 active 狀態（`status == "active"`）。
    pub fn set_active(&self, cmd_id: &str, active: bool) {
        if let Some(entry) = self.lock().entries.get_mut(cmd_id) {
            entry.3 = active;
        }
    }

    /// 自索引移除（capture 被擁有者丟棄時）。
    pub fn remove(&self, cmd_id: &str) {
        self.lock().entries.shift_remove(cmd_id);
    }

    /// 索引內 capture 數（測試與診斷用）。
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 只供測試（test-fakes）：讀取 capture 索引目前記錄的 active 狀態。
    #[cfg(feature = "test-fakes")]
    pub fn active_for_test(&self, cmd_id: &str) -> Option<bool> {
        self.lock().entries.get(cmd_id).map(|entry| entry.3)
    }

    /// 固定其他 session 持鎖的時段，驗證封口重試不會等待全域索引。
    #[cfg(feature = "test-fakes")]
    pub(crate) fn with_lock_for_test(&self, f: impl FnOnce()) {
        let _guard = self.lock();
        f();
    }

    /// 通知擁有者 session 丟棄被全域淘汰的 capture。
    pub fn evict_remote(&self, sid: &str, cmd_id: &str) {
        if let Some(f) = self.remote.get() {
            f(sid, cmd_id);
        }
    }
}

/// `background` 命令的輸出累積（`command.result_tail` 逐段讀取）。
///
/// 0.5.3 D2：`chunks` 有落地檔目錄時由寫入執行緒搬到檔案，記憶體只留索引與尚未寫出的段；上限、截斷與 cursor 的
/// 計算與修正前相同（`total_bytes`／`dropped_chunks` 照舊在這裡算）。
#[derive(Debug)]
pub struct BackgroundCapture {
    pub cmd_id: String,
    pub session_id: String,
    pub from_seq: u64,
    pub quiet_window_s: f64,
    pub created_at: String,
    pub chunks: ChunkStore,
    pub last_seq: u64,
    pub status: &'static str,
    pub error_code: Option<String>,
    /// command.submit 的 op 已進入終態；終態後仍保留 quiet window 接收尾端 RX。
    pub command_terminal: bool,
    pub last_activity: Mono,
    /// 終態處理時 reader 已發出的最後接收序號；較小或相等的 RX 必須先收入 capture。
    pub terminal_receive_seq: Option<u64>,
    /// chunks 在記憶體的累計大小（字元數；Python `len(str)`）。
    pub total_bytes: usize,
    /// 因環形上限丟棄的最舊 chunk 數（result cursor 對齊）。
    pub dropped_chunks: usize,
    /// 建立順序（淘汰時依 `created_at` 排序的 tie-break）。
    pub seq_no: u64,
    /// 終態已發布，索引整理留到 reader 閘門外且只做一次。
    compact_pending: bool,
}

impl BackgroundCapture {
    pub fn new(
        cmd_id: String,
        session_id: String,
        from_seq: u64,
        last_seq: u64,
        quiet_window_s: f64,
        created_at: String,
        now: Mono,
        seq_no: u64,
    ) -> BackgroundCapture {
        let chunks = ChunkStore::new(&cmd_id, None);
        BackgroundCapture {
            cmd_id,
            session_id,
            from_seq,
            quiet_window_s,
            created_at,
            chunks,
            last_seq,
            status: "active",
            error_code: None,
            command_terminal: false,
            last_activity: now,
            terminal_receive_seq: None,
            total_bytes: 0,
            dropped_chunks: 0,
            seq_no,
            compact_pending: false,
        }
    }

    /// 0.5.3 D2：之後加入的段改放 `spool`（`None`＝留記憶體）。只在尚未加入任何段時呼叫。
    pub fn spooled(mut self, spool: Option<Arc<Spool>>) -> BackgroundCapture {
        if let Some(spool) = spool {
            self.chunks.set_spool(spool);
        }
        self
    }

    /// 新增一段 RX chunk；超過 `max_chars` 時丟最舊 chunk，至少保留一段（#81）。
    pub fn add_chunk(&mut self, chunk: &str, max_chars: usize) {
        if chunk.is_empty() {
            return;
        }
        let chars = chunk.chars().count();
        self.total_bytes = self.total_bytes.saturating_add(chars);
        self.chunks.push(chunk, chars);
        while self.total_bytes > max_chars && self.chunks.len() > 1 {
            if let Some(oldest_chars) = self.chunks.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(oldest_chars);
                self.dropped_chunks = self.dropped_chunks.saturating_add(1);
            }
        }
    }

    /// 命令首次進入終態後重新計算尾端 quiet window；重複標記不得覆寫時間或接收序號。
    pub fn mark_terminal(&mut self, now: Mono, error_code: Option<&str>, receive_seq: u64) {
        if self.status != "active" || self.command_terminal {
            return;
        }
        self.command_terminal = true;
        self.last_activity = now;
        self.terminal_receive_seq = Some(receive_seq);
        if let Some(error_code) = error_code {
            self.error_code = Some(error_code.to_string());
        }
    }

    /// 命令已終態且距最後活動 ≥ `quiet_window_s` 才完成 capture。
    pub fn maybe_finalize(&mut self, now: Mono) {
        self.finalize(now, false);
    }

    /// 命令已終態且單調時間已到 quiet window 截止點。
    pub fn is_due_at(&self, now: Mono) -> bool {
        self.status == "active" && self.command_terminal && self.quiet_elapsed(now)
    }

    /// 最小的可結算單調時刻；沿用 quiet_elapsed 的浮點比較，避免四捨五入導致提早或漏掉 1 ns。
    pub(crate) fn deadline(&self) -> Option<Mono> {
        if self.status != "active" || !self.command_terminal { return None; }
        let mut delta = (self.quiet_window_s * 1e9).ceil() as u64;
        while delta > 0 && (delta - 1) as f64 / 1e9 >= self.quiet_window_s { delta -= 1; }
        while (delta as f64 / 1e9) < self.quiet_window_s && delta < u64::MAX { delta += 1; }
        // 零秒一般收尾仍讓同時刻、終態快照之前的 RX 完成發布；新 RX 另由接收序號封口。
        Some(self.last_activity.saturating_add(delta.max(1)))
    }

    /// 處理 RX 前檢查期限；只有終態快照後才發出的 RX 能先封口已到期 capture。
    pub fn is_due_before_rx(&self, now: Mono, receive_seq: u64) -> bool {
        if self.status != "active" || !self.command_terminal {
            return false;
        }
        let Some(terminal_receive_seq) = self.terminal_receive_seq else {
            return false;
        };
        if receive_seq <= terminal_receive_seq {
            return false;
        }
        self.quiet_window_s == 0.0 || self.is_due_at(now)
    }

    /// 終態後 RX 在零秒窗口以接收序號直接封口；其他窗口仍以接收時間判斷期限。
    pub fn finalize_before_rx(&mut self, now: Mono, receive_seq: u64) {
        if !self.is_due_before_rx(now, receive_seq) {
            return;
        }
        if self.quiet_window_s == 0.0 {
            self.finalize(now, true);
        } else {
            self.maybe_finalize(now);
        }
    }

    /// session 結束或下一個非 background 命令開始時立即收尾。
    pub fn force_finalize(&mut self) {
        self.command_terminal = true;
        self.finalize(self.last_activity, true);
    }

    /// 唯一的 active → done/error 狀態轉換點。
    fn finalize(&mut self, now: Mono, force: bool) {
        self.publish_final_status(now, force);
        self.compact_finalized_index();
    }

    /// 封口區只發布終態；不得在 reader 被擋住時搬移索引。
    pub(crate) fn publish_due_status(&mut self, now: Mono) {
        self.publish_final_status(now, false);
    }

    /// 只有成功發布的新終態需要同步全域索引及整理。
    pub(crate) fn compaction_pending(&self) -> bool { self.compact_pending }

    /// reader 閘門解除後才整理；結果讀取與 writer 更新仍共用 ChunkStore 的鎖。
    pub(crate) fn compact_finalized_index(&mut self) {
        if std::mem::take(&mut self.compact_pending) { self.chunks.compact_index(); }
    }

    fn publish_final_status(&mut self, now: Mono, force: bool) {
        if self.status == "active" && (force || (self.command_terminal && self.quiet_elapsed(now))) {
            self.status = if self.error_code.is_some() {
                "error"
            } else {
                "done"
            };
            self.compact_pending = true;
        }
    }

    /// 接收時間早於終態／最後活動時，不得以飽和減法把負差值當成零秒已到期。
    fn quiet_elapsed(&self, now: Mono) -> bool {
        now >= self.last_activity
            && (now - self.last_activity) as f64 / 1_000_000_000.0 >= self.quiet_window_s
    }

    /// `get_background_result`：`start = max(from_chunk - dropped_chunks, 0)`，`islice(start, start+limit)`。
    /// `start + limit < 0` 照 Python `islice` 拋 `ValueError`。
    /// Capture 狀態只由 actor Tick 推進，結果讀取保持純讀。落地內容讀不到時回 `ValueError`（訊息為讀取錯誤）；
    /// RPC 路徑改用 [`BackgroundCapture::result_checked`] 區分兩者。
    pub fn result(&self, from_chunk: i128, limit: i128) -> Result<PyDict, PyErr> {
        match self.result_checked(from_chunk, limit) {
            Ok(result) => result,
            Err(e) => Err(PyErr::value_error(e.message)),
        }
    }

    /// 同 [`BackgroundCapture::result`]；外層 `Err` 表示落地內容讀取失敗（0.5.3 D2 P3：回明確錯誤，不回空內容）。
    pub fn result_checked(
        &self,
        from_chunk: i128,
        limit: i128,
    ) -> Result<Result<PyDict, PyErr>, SpoolReadError> {
        let dropped = self.dropped_chunks as i128;
        let start = (from_chunk - dropped).max(0);
        let stop = start + limit;
        if stop < 0 {
            return Ok(Err(PyErr::value_error(
                "Stop argument for islice() must be None or an integer: 0 <= x <= sys.maxsize.",
            )));
        }
        let len = self.chunks.len() as i128;
        let begin = start.min(len);
        let end = stop.min(len).max(begin);
        let chunks: Vec<PyValue> = self
            .chunks
            .read(begin as usize, (end - begin) as usize)?
            .into_iter()
            .map(PyValue::from)
            .collect();
        let returned_from = dropped + start;
        let next_chunk = returned_from + chunks.len() as i128;
        let mut out = PyDict::new();
        out.insert("ok", PyValue::Bool(true));
        out.insert("cmd_id", PyValue::from(self.cmd_id.clone()));
        out.insert("status", PyValue::from(self.status));
        out.insert(
            "error_code",
            self.error_code
                .clone()
                .map(PyValue::from)
                .unwrap_or(PyValue::Null),
        );
        out.insert("from_seq", py_int(self.from_seq as i128));
        out.insert("last_seq", py_int(self.last_seq as i128));
        out.insert("from_chunk", py_int(from_chunk));
        out.insert("next_chunk", py_int(next_chunk));
        out.insert("dropped_chunks", py_int(dropped));
        out.insert("lost", PyValue::Bool(from_chunk < dropped));
        out.insert("chunks", PyValue::List(chunks));
        Ok(Ok(out))
    }
}

/// 0.5.3 D2：actor 回覆 `BackgroundResult`／`ResultTail` 時，落地內容讀取失敗的標記回應。service 認得這個標記，
/// 改回 RPC 例外（framing 的 `EXCEPTION`），不得當成「此 session 查無」而繼續查別處或回 fallback 的空內容。
pub fn spool_read_failure_reply(e: &SpoolReadError) -> PyDict {
    let mut out = PyDict::new();
    out.insert("ok", PyValue::Bool(false));
    out.insert("error_code", PyValue::from("EXCEPTION"));
    out.insert("message", PyValue::from(e.message.as_str()));
    out.insert(SPOOL_READ_FAILURE_KEY, PyValue::Bool(true));
    out
}

/// 標記鍵（只在 daemon 內部；service 轉成例外前移除）。
pub const SPOOL_READ_FAILURE_KEY: &str = "__spool_read_failure__";

/// 回應是否為 [`spool_read_failure_reply`]；是則回其訊息。
pub fn spool_read_failure_message(reply: &PyDict) -> Option<String> {
    if reply.get(SPOOL_READ_FAILURE_KEY) != Some(&PyValue::Bool(true)) {
        return None;
    }
    Some(
        reply
            .get("message")
            .and_then(PyValue::as_str)
            .unwrap_or("落地檔讀取失敗")
            .to_string(),
    )
}

/// `session.log_start` 啟動的 agent log capture（寫入 `{log_dir}/{COM}_{YYMMDD}-{HHMMSS}.log`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentLogCapture {
    /// `uuid4` 含連字號。
    pub capture_id: String,
    pub log_path: String,
    pub started_at: String,
    pub line_count: u64,
    pub byte_count: u64,
    pub status: &'static str,
}

// ── P7 Task 0（08-slice23-login-events.md）凍結的新增公開項；本體由標示的 Task 實作 ──

/// agent log capture 的行數／位元組計數（reader 端 observer 更新）。
#[derive(Debug, Default)]
pub struct CaptureStats {
    pub line_count: AtomicU64,
    pub byte_count: AtomicU64,
}

impl CaptureStats {
    fn snapshot(&self) -> (u64, u64) {
        (
            self.line_count.load(Ordering::SeqCst),
            self.byte_count.load(Ordering::SeqCst),
        )
    }
}

/// 進行中的 agent log 檔。
struct ActiveFile {
    capture_id: String,
    file: Box<dyn LogFile>,
    stats: Arc<CaptureStats>,
}

/// reader 端 agent log 寫入者（DF-15、EVT-D-L1；不經 actor 佇列、無丟棄）。
///
/// Python `_on_bridge_rx` 在 reader 執行緒內 `fp.write(chunk); fp.flush()`：本型別掛在 session 的 `RxShared`
/// （`RxShared::set_capture`），於 reader 的 `rx.append` 內同步寫檔；`remove` 取同一把鎖，保證先前寫入完成。
pub struct CaptureObserver {
    active: Mutex<Option<ActiveFile>>,
    foreground_busy: AtomicBool,
    /// 測試替身：每次 `counts()` 取樣後（已放鎖）呼叫一次，用來在取樣之間注入 RX（審查 71fe017_27b5bf4
    /// P7-27b5bf4-1 的交錯）。
    #[cfg(feature = "test-fakes")]
    counts_hook: Mutex<Option<Box<dyn FnMut() + Send>>>,
}

impl CaptureObserver {
    pub fn new() -> Arc<Self> {
        Arc::new(CaptureObserver {
            active: Mutex::new(None),
            foreground_busy: AtomicBool::new(false),
            #[cfg(feature = "test-fakes")]
            counts_hook: Mutex::new(None),
        })
    }

    /// 測試替身：設定 `counts()` 取樣後的回呼（`None` 清除）。
    #[cfg(feature = "test-fakes")]
    pub fn set_counts_hook(&self, hook: Option<Box<dyn FnMut() + Send>>) {
        *self.counts_hook.lock().unwrap_or_else(|e| e.into_inner()) = hook;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<ActiveFile>> {
        self.active.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// actor 在前景開始／結束時發布（EVT-D-L1；Python `session.foreground_busy` 只計命令，審查 F27）。
    pub fn set_foreground_busy(&self, busy: bool) {
        self.foreground_busy.store(busy, Ordering::SeqCst);
    }

    /// 開始寫入 `file`（取代既有者）；回傳該 capture 的計數。
    pub fn install(&self, capture_id: String, file: Box<dyn LogFile>) -> Arc<CaptureStats> {
        let stats = Arc::new(CaptureStats::default());
        *self.lock() = Some(ActiveFile {
            capture_id,
            file,
            stats: stats.clone(),
        });
        stats
    }

    /// 停止並關閉 `capture_id` 的檔案；取鎖保證先前寫入完成；回 `(line_count, byte_count)`。
    pub fn remove(&self, capture_id: &str) -> Option<(u64, u64)> {
        let mut active = self.lock();
        if active.as_ref().is_some_and(|a| a.capture_id == capture_id) {
            return active.take().map(|a| a.stats.snapshot());
        }
        None
    }

    /// 目前計數（`log_status`）。
    pub fn counts(&self, capture_id: &str) -> Option<(u64, u64)> {
        let counts = self
            .lock()
            .as_ref()
            .filter(|a| a.capture_id == capture_id)
            .map(|a| a.stats.snapshot());
        #[cfg(feature = "test-fakes")]
        {
            let hook = self.counts_hook.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(mut hook) = hook {
                hook();
                *self.counts_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
            }
        }
        counts
    }

    /// 一個 RX chunk：`clean_text(data.decode("utf-8", errors="replace"))` 非空且非前景時寫入（文字模式換行）；
    /// 寫入失敗吞掉、不計數（Python `except Exception: pass`）。
    pub fn write_rx(&self, data: &[u8]) {
        if self.foreground_busy.load(Ordering::SeqCst) {
            return;
        }
        let decoded = decode_utf8_replace_cow(data);
        let chunk = clean_text_cow(&decoded);
        if chunk.is_empty() {
            return;
        }
        let mut active = self.lock();
        let Some(a) = active.as_mut() else {
            return;
        };
        if a.file
            .append_flush(&sw_pal::fs_ops::text_mode_bytes(&chunk))
            .is_ok()
        {
            a.stats
                .byte_count
                .fetch_add(chunk.len() as u64, Ordering::SeqCst);
            a.stats
                .line_count
                .fetch_add(chunk.matches('\n').count() as u64, Ordering::SeqCst);
        }
    }
}

impl crate::uart_bridge::RxObserver for CaptureObserver {
    fn on_rx(&self, _com: &str, data: &[u8], _wal_seq: u64) {
        self.write_rx(data);
    }
    fn needs_immediate_rx(&self, _com: &str) -> bool {
        self.lock().is_some()
    }
}

/// `"{log_dir}/{com}_{%y%m%d-%H%M%S}.log"`（本地時間；`os.path.join`）。
pub fn log_path_for(log_dir: &str, com: &str, unix_s: i64, offset_s: i32) -> String {
    let ts = strftime_local(unix_s.saturating_mul(1_000_000), offset_s, "%y%m%d-%H%M%S");
    std::path::Path::new(log_dir)
        .join(format!("{com}_{ts}.log"))
        .to_string_lossy()
        .into_owned()
}

/// `log_start` 成功（或 `already_active`）回應。
pub fn log_start_reply(cap: &AgentLogCapture, already_active: bool, session: PyDict) -> PyDict {
    let mut out = PyDict::new();
    out.insert("ok", PyValue::Bool(true));
    if already_active {
        out.insert("already_active", PyValue::Bool(true));
    }
    out.insert("capture_id", PyValue::from(cap.capture_id.as_str()));
    out.insert("log_path", PyValue::from(cap.log_path.as_str()));
    out.insert("session", PyValue::Dict(session));
    out
}

/// `{"ok":false,"error_code":"LOG_OPEN_FAILED","detail":<str(OSError)>}`。
pub fn log_open_failed_reply(detail: &str) -> PyDict {
    let mut out = PyDict::new();
    out.insert("ok", PyValue::Bool(false));
    out.insert("error_code", PyValue::from("LOG_OPEN_FAILED"));
    out.insert("detail", PyValue::from(detail));
    out
}

/// 無 session。
pub fn log_stop_reply(cap: &AgentLogCapture, line_count: u64, byte_count: u64) -> PyDict {
    let mut out = PyDict::new();
    out.insert("ok", PyValue::Bool(true));
    out.insert("capture_id", PyValue::from(cap.capture_id.as_str()));
    out.insert("log_path", PyValue::from(cap.log_path.as_str()));
    out.insert("line_count", py_int(line_count as i128));
    out.insert("byte_count", py_int(byte_count as i128));
    out.insert("started_at", PyValue::from(cap.started_at.as_str()));
    out
}

pub fn no_active_capture_reply(session: PyDict) -> PyDict {
    let mut out = PyDict::new();
    out.insert("ok", PyValue::Bool(false));
    out.insert("error_code", PyValue::from("NO_ACTIVE_CAPTURE"));
    out.insert("session", PyValue::Dict(session));
    out
}

pub fn log_status_reply(cap: Option<(&AgentLogCapture, u64, u64)>, session: PyDict) -> PyDict {
    let mut out = PyDict::new();
    out.insert("ok", PyValue::Bool(true));
    match cap {
        None => {
            out.insert("active", PyValue::Bool(false));
        }
        Some((cap, line_count, byte_count)) => {
            out.insert("active", PyValue::Bool(cap.status == "active"));
            out.insert("capture_id", PyValue::from(cap.capture_id.as_str()));
            out.insert("log_path", PyValue::from(cap.log_path.as_str()));
            out.insert("line_count", py_int(line_count as i128));
            out.insert("byte_count", py_int(byte_count as i128));
            out.insert("started_at", PyValue::from(cap.started_at.as_str()));
        }
    }
    out.insert("session", PyValue::Dict(session));
    out
}

/// agent log 檔案的 append 寫入端（每 chunk flush）。
pub trait LogFile: Send {
    fn append_flush(&mut self, data: &[u8]) -> std::io::Result<()>;
}

/// agent log 的檔案系統操作（`os.makedirs(exist_ok=True)`＋`open(path, "a")`）。
pub trait LogFs: Send + Sync {
    fn makedirs(&self, dir: &str) -> std::io::Result<()>;
    fn open_append(&self, path: &str) -> std::io::Result<Box<dyn LogFile>>;
}

/// 標準函式庫實作（跨平台；不含 platform cfg）。
pub struct StdLogFs;

struct StdLogFile(std::fs::File);

impl LogFile for StdLogFile {
    fn append_flush(&mut self, data: &[u8]) -> std::io::Result<()> {
        self.0.write_all(data)?;
        self.0.flush()
    }
}

impl LogFs for StdLogFs {
    fn makedirs(&self, dir: &str) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)
    }

    fn open_append(&self, path: &str) -> std::io::Result<Box<dyn LogFile>> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        Ok(Box::new(StdLogFile(file)))
    }
}

/// agent log capture 的注入依賴（`SessionCore::set_capture_env`）。
#[derive(Clone)]
pub struct CaptureEnv {
    pub fs: Arc<dyn LogFs>,
    /// 檔名時間戳（`time.strftime("%y%m%d-%H%M%S")` 本地時間）。產品路徑由 manager 注入平台 Clock；
    /// `None` 只見於未經 manager 組裝的獨立 core（以 UTC 系統時間代替）。
    pub clock: Option<Arc<dyn Clock>>,
    /// `LOG_DIR`（`SERIALWRAP_LOG_DIR` 或 `~/b-log`）；`None` 時由 env 推導。
    pub default_log_dir: Option<String>,
}

impl Default for CaptureEnv {
    fn default() -> Self {
        CaptureEnv {
            fs: Arc::new(StdLogFs),
            clock: None,
            default_log_dir: None,
        }
    }
}

fn py_int(value: i128) -> PyValue {
    PyValue::Int(PyInt::Small(value))
}
