//! background capture 與大量命令輸出的落地檔（0.5.3 D2，記憶體計畫 P5）。
//!
//! 修正前 capture 的每段 RX 與完成命令的 stdout 全放記憶體（每份 capture 上限 4 MiB 字元、最多 64 份；命令紀錄 512 筆）。
//! 本模組把內容寫到 daemon 自己的落地檔，記憶體只留索引（每段的位置、bytes 與字元數）、計數與尚未寫出的尾段。
//! 讀取端看到的內容與修正前逐位元組相同：上限、截斷、cursor、`dropped_chunks` 的計算完全不變，只換存放位置。
//!
//! - **位置**：state 目錄下的 `spool/`（[`SPOOL_DIR_NAME`]；目錄 0700、檔案 0600；不放 `/run`、`/tmp`，那裡可能是
//!   tmpfs）。平台檔案操作在 [`crate::spool_fs`]。
//! - **放在 sw-pal 的原因**：這裡只是「以檔案代替記憶體」的儲存機制，不含任何 session 語意（內容、遮蔽、上限與
//!   淘汰規則都由 sw-core 決定，sw-core 以 `sw_core::spool` 重新匯出）。寫入執行緒不是熱路徑，依本 crate 的
//!   release 最佳化等級（`opt-level = "z"`）編譯，daemon 體積增加較少。
//! - **鎖**：目錄內 `lock` 檔的非阻塞獨占鎖。拿不到鎖（另一個 daemon 共用同一個 state 目錄）就完全不碰這個目錄，
//!   本 daemon 的 capture 與輸出留在記憶體（同修正前）。
//! - **寫入**：只在一條寫入執行緒上做（建檔、寫入、刪檔都是），需要時才建立、閒置 [`WRITER_IDLE`] 後收回。
//!   RX reader 與 session actor 只把內容放進記憶體並排一個工作，不碰檔案；來不及寫的內容留在記憶體，仍受原本的
//!   上限約束（capture 的環形上限照常丟最舊的段，丟掉的段不再寫出）。
//! - **失敗**：寫不進磁碟時該份 capture 之後全留記憶體（上限相同），每份只記一次 WARNING；已寫出的部分仍從檔案讀。
//!   讀取失敗回明確錯誤，不回空內容。
//! - **刪除**：每個落地檔由 `Arc<SpoolFile>` 持有，最後一個參考消失時（capture 的段被環形上限丟掉、capture 被全域
//!   淘汰、session 結束、命令紀錄被 512 筆上限淘汰）排一個刪檔工作；daemon 停止時刪掉目錄內全部符合命名規則的檔案；
//!   啟動時（取得鎖之後）先清掉前一次沒清完的。只刪專用目錄內符合 [`is_spool_file_name`]、本人擁有的一般檔案。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use crate::spool_fs::{SpoolDir, SpoolFs, SpoolOpenError, SpoolWrite};
use crate::{PalError, PalErrorKind};

/// state 目錄下的落地檔子目錄名稱。
pub const SPOOL_DIR_NAME: &str = "spool";
/// capture 的落地檔每段約 1 MiB：整段的 chunk 都被丟掉後即刪除，長時間執行的 background 命令不會讓單一檔案無上限成長。
pub const SEGMENT_BYTES: u64 = 1 << 20;
/// 完成命令的 stdout 超過這個 bytes 數（UTF-8）才落地；等於或小於者照舊放記憶體（P6，數字依量測，見 changelog）。
pub const OUTPUT_SPOOL_MIN_BYTES: usize = 1024;
/// 寫入執行緒閒置多久後收回。
pub const WRITER_IDLE: Duration = Duration::from_secs(10);
/// daemon 停止時等寫入執行緒收工的上限；逾時照樣刪檔（不等卡住的磁碟）。
pub const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);
/// 一次讀檔的上限（同一檔案連續的段合併讀取，但不超過這個大小）。
const READ_COALESCE_MAX: u64 = 1 << 20;
/// 寫入執行緒處理一份 capture 的一個工作最多寫這麼多 bytes，還有剩就排回佇列尾端。
const FLUSH_BATCH_BYTES: u64 = 1 << 20;
/// 佇列清空時，若這段期間搬到檔案的內容至少這麼多，就把 malloc 留著的空頁還給系統
/// （[`crate::spool_fs::release_free_heap`]）。內容搬出後釋放的記憶體，glibc 通常留在 arena 內、匿名記憶體不降。
pub const HEAP_TRIM_AFTER_BYTES: u64 = 1 << 20;
/// 兩次整理 heap 至少間隔（全速 RX 時不會每清空一次佇列就整理）。
pub const HEAP_TRIM_MIN_INTERVAL: Duration = Duration::from_secs(1);

/// 佇列中等待寫出的命令輸出上限：sw-core 命令紀錄保留筆數（`CMD_HISTORY_MAX`＝512）的兩倍，超過時先清掉已被
/// 淘汰的紀錄（sw-core 以編譯期斷言核對兩者）。
pub const MAX_QUEUED_OUTPUTS: usize = 2 * 512;

const NAME_PREFIX: &str = "swsp-";
const NAME_SUFFIX: &str = ".spool";

/// WARNING 輸出。
pub type Warn = Arc<dyn Fn(String) + Send + Sync>;

/// 可調參數（測試用；產品一律用預設值）。
#[derive(Clone, Copy, Debug)]
pub struct SpoolOptions {
    pub segment_bytes: u64,
    pub output_min_bytes: usize,
    pub writer_idle: Duration,
}

impl Default for SpoolOptions {
    fn default() -> Self {
        SpoolOptions {
            segment_bytes: SEGMENT_BYTES,
            output_min_bytes: OUTPUT_SPOOL_MIN_BYTES,
            writer_idle: WRITER_IDLE,
        }
    }
}

/// 落地檔名：`swsp-<instance hex>-<c|o><序號 hex>.spool`（c＝capture 的段，o＝命令輸出）。只有完全符合的名稱會被清理。
pub fn is_spool_file_name(name: &str) -> bool {
    let Some(mid) = name
        .strip_prefix(NAME_PREFIX)
        .and_then(|rest| rest.strip_suffix(NAME_SUFFIX))
    else {
        return false;
    };
    let Some((instance, rest)) = mid.split_once('-') else {
        return false;
    };
    let hex = |s: &str| !s.is_empty() && s.len() <= 16 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    let mut chars = rest.chars();
    let kind = chars.next();
    hex(instance) && matches!(kind, Some('c' | 'o')) && hex(chars.as_str())
}

/// 讀取落地內容失敗（`command.result_tail`／`command.get` 回明確錯誤，不回空內容）。
#[derive(Clone, Debug, PartialEq)]
pub struct SpoolReadError {
    pub message: String,
}

impl SpoolReadError {
    fn from_pal(file: &str, e: &PalError) -> SpoolReadError {
        SpoolReadError {
            message: ["讀取落地檔 ", file, " 失敗：", &e.py_message].concat(),
        }
    }

    fn corrupt(file: &str) -> SpoolReadError {
        SpoolReadError {
            message: ["落地檔 ", file, " 的內容不是合法的 UTF-8（檔案已損毀）"].concat(),
        }
    }
}

impl std::fmt::Display for SpoolReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

// ---------------------------------------------------------------------------
// Spool：目錄、寫入執行緒與工作佇列
// ---------------------------------------------------------------------------

enum Job {
    Flush(Weak<CaptureInner>),
    Output(Weak<OutputBlob>),
    Delete(String),
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    /// 佇列中 `Output` 工作數（超過上限時先清掉已失效者，佇列不隨慢磁碟無上限成長）。
    outputs: usize,
    running: bool,
    busy: bool,
    /// 結案後才釋放的暫存頁；只喚醒既有 writer，不占資料工作佇列。
    heap_release_pending: bool,
    /// 刪檔失敗（例如 Windows 上被其他程式開著）者，閒置與停止時重試。
    retry_deletes: Vec<String>,
}

/// 一個 daemon 的落地檔目錄與寫入執行緒。
pub struct Spool {
    dir: Box<dyn SpoolDir>,
    instance: String,
    next_id: AtomicU64,
    q: Mutex<Queue>,
    cv: Condvar,
    /// 已停止（只在持有 `q` 時設定；寫入執行緒在持有 `q` 時檢查）。
    closed: AtomicBool,
    warn: Warn,
    opts: SpoolOptions,
    /// 命令輸出寫入失敗的 WARNING 只在連續失敗的第一筆記一次（成功一次後重新計）。
    output_warned: AtomicBool,
    /// 只供測試：下一次建立寫入執行緒失敗。
    #[cfg(feature = "test-fakes")]
    fail_next_spawn: AtomicBool,
    /// 只供測試：寫入執行緒建立次數與整理 heap 的次數。
    #[cfg(feature = "test-fakes")]
    spawned: AtomicU64,
    #[cfg(feature = "test-fakes")]
    heap_trims: AtomicU64,
    #[cfg(feature = "test-fakes")]
    trim_times: Mutex<Vec<Instant>>,
    #[cfg(feature = "test-fakes")]
    idle_trim_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl std::fmt::Debug for Spool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Spool").field("dir", &self.dir.path()).finish()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 寫入中的 capture 段的 handle（檔名, handle）；只在寫入執行緒使用，數量不超過同時有未寫內容的 capture 數。
type Handles = Vec<(String, Box<dyn SpoolWrite>)>;

/// 取出 `name` 的 handle（放掉即關閉）。
fn take_handle(handles: &mut Handles, name: &str) -> Option<(String, Box<dyn SpoolWrite>)> {
    let i = handles.iter().position(|(n, _)| n == name)?;
    Some(handles.swap_remove(i))
}

impl Spool {
    /// 開啟 `dir`（取得鎖、收緊權限、清掉前一次留下的落地檔）。失敗時記一次 WARNING 並回 `None`（全部留記憶體）。
    pub fn open(fs: &dyn SpoolFs, dir: &Path, warn: Warn) -> Option<Arc<Spool>> {
        Self::open_with(fs, dir, warn, SpoolOptions::default())
    }

    pub fn open_with(fs: &dyn SpoolFs, dir: &Path, warn: Warn, opts: SpoolOptions) -> Option<Arc<Spool>> {
        let dir_box = match fs.open_dir(dir) {
            Ok(d) => d,
            Err(SpoolOpenError::Locked) => {
                warn(
                    [
                        "serialwrapd: 落地檔目錄 ",
                        &dir.to_string_lossy(),
                        " 已由另一個 daemon 使用；本 daemon 的 background capture 與命令輸出留在記憶體",
                    ]
                    .concat(),
                );
                return None;
            }
            Err(e) => {
                warn(
                    [
                        "serialwrapd: 無法使用落地檔目錄 ",
                        &dir.to_string_lossy(),
                        "（",
                        &e.to_string(),
                        "）；background capture 與命令輸出留在記憶體",
                    ]
                    .concat(),
                );
                return None;
            }
        };
        let spool = Arc::new(Spool {
            dir: dir_box,
            instance: instance_tag(),
            next_id: AtomicU64::new(1),
            q: Mutex::new(Queue::default()),
            cv: Condvar::new(),
            closed: AtomicBool::new(false),
            warn,
            opts,
            output_warned: AtomicBool::new(false),
            #[cfg(feature = "test-fakes")]
            fail_next_spawn: AtomicBool::new(false),
            #[cfg(feature = "test-fakes")]
            spawned: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            heap_trims: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            trim_times: Mutex::new(Vec::new()),
            #[cfg(feature = "test-fakes")]
            idle_trim_hook: Mutex::new(None),
        });
        spool.sweep("啟動");
        Some(spool)
    }

    /// 只供測試：目錄路徑。
    #[cfg(feature = "test-fakes")]
    pub fn dir_path(&self) -> &Path {
        self.dir.path()
    }

    /// 命令輸出落地的門檻（bytes）。
    pub fn output_min_bytes(&self) -> usize {
        self.opts.output_min_bytes
    }

    /// 記一行 WARNING（各段直接串接）。
    fn say(&self, parts: &[&str]) {
        (self.warn)(parts.concat());
    }

    /// 刪掉目錄內全部符合命名規則的檔案（啟動時與停止時；呼叫時已持有目錄鎖）。
    fn sweep(&self, when: &str) {
        let names = match self.dir.list_owned_files() {
            Ok(names) => names,
            Err(e) => {
                let dir = self.dir.path().to_string_lossy();
                self.say(&["serialwrapd: ", when, "時無法列出落地檔目錄 ", &dir, "：", &e.py_message]);
                return;
            }
        };
        let mut failed = 0usize;
        let mut first = String::new();
        for name in &names {
            if !is_spool_file_name(name) {
                continue;
            }
            if let Err(e) = self.dir.remove(name) {
                failed += 1;
                if first.is_empty() {
                    first = [name.as_str(), "：", &e.py_message].concat();
                }
            }
        }
        if failed > 0 {
            self.say(&["serialwrapd: ", when, "時有 ", &failed.to_string(), " 個落地檔刪不掉（", &first, "）；下次啟動再清"]);
        }
    }

    /// daemon 停止：不再寫入，等寫入執行緒收工（至多 [`SHUTDOWN_WAIT`]），刪掉目錄內全部落地檔，再交出目錄鎖
    /// （不等行程結束：接手的 daemon 可以立即使用這個目錄；交出後本實例不再建立或刪除任何檔案）。冪等。
    pub fn shutdown(&self) {
        {
            let mut q = lock(&self.q);
            if self.closed.swap(true, Ordering::SeqCst) {
                return;
            }
            q.jobs.clear();
            q.outputs = 0;
            self.cv.notify_all();
            let deadline = Instant::now() + SHUTDOWN_WAIT;
            while q.running {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                q = self
                    .cv
                    .wait_timeout(q, deadline - now)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            q.retry_deletes.clear();
        }
        self.sweep("停止");
        self.dir.release();
    }

    /// 已停止。
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn new_name(&self, kind: char) -> String {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        format!("{NAME_PREFIX}{}-{kind}{id:x}{NAME_SUFFIX}", self.instance)
    }

    /// 請既有 writer 在工作清空時整理空頁；沒有 writer 就不另外建立。回傳是否已交給 writer。
    fn request_heap_release(&self) -> bool {
        let mut q = lock(&self.q);
        let accepted = q.running && !self.is_closed();
        if accepted {
            q.heap_release_pending = true;
            self.cv.notify_all();
        }
        accepted
    }

    /// 大量讀回的內容釋放之後歸還空頁：writer 還在就交給它（沿用整理間隔），否則由呼叫端直接整理，不另建執行緒。
    pub fn release_heap(&self) {
        if !self.request_heap_release() && !self.is_closed() {
            self.trim_heap();
        }
    }

    fn trim_heap(&self) {
        crate::spool_fs::release_free_heap();
        #[cfg(feature = "test-fakes")]
        {
            lock(&self.trim_times).push(Instant::now());
            self.heap_trims.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// 排一個工作；需要時建立寫入執行緒。停止後不再接受（停止時會清掉整個目錄）。
    fn enqueue(self: &Arc<Self>, job: Job) {
        let mut q = lock(&self.q);
        if self.is_closed() {
            return;
        }
        if matches!(job, Job::Output(_)) {
            q.outputs += 1;
            if q.outputs > MAX_QUEUED_OUTPUTS {
                // 慢磁碟：已被淘汰的紀錄不必再寫；佇列中仍有效的 Output 不超過保留的紀錄數。
                q.jobs.retain(|j| !matches!(j, Job::Output(w) if w.strong_count() == 0));
                q.outputs = q.jobs.iter().filter(|j| matches!(j, Job::Output(_))).count();
            }
        }
        q.jobs.push_back(job);
        if q.running {
            self.cv.notify_all();
            return;
        }
        #[cfg(feature = "test-fakes")]
        if self.fail_next_spawn.swap(false, Ordering::SeqCst) {
            // 建立失敗：工作留在佇列，下一次排工作時再試；內容仍在記憶體。
            return;
        }
        q.running = true;
        drop(q);
        let me = self.clone();
        let spawned = std::thread::Builder::new()
            .name("serialwrap-spool".into())
            .spawn(move || me.writer_main());
        match spawned {
            Ok(_) => {
                #[cfg(feature = "test-fakes")]
                self.spawned.fetch_add(1, Ordering::SeqCst);
            }
            Err(e) => {
                lock(&self.q).running = false;
                self.say(&["serialwrapd: 無法建立落地檔寫入執行緒（", &e.to_string(), "）；內容暫留記憶體"]);
            }
        }
    }

    fn writer_main(self: Arc<Self>) {
        // 寫入中的 capture 段（只在本執行緒使用；刪檔前先關閉）。
        let mut handles = Handles::new();
        // 上次整理 heap 之後搬到檔案的 bytes 與上次整理的時間（只在本執行緒使用）。
        let mut moved = 0u64;
        let mut last_trim: Option<Instant> = None;
        loop {
            let job = {
                let mut q = lock(&self.q);
                loop {
                    if self.is_closed() {
                        q.running = false;
                        q.busy = false;
                        self.cv.notify_all();
                        return;
                    }
                    if let Some(job) = q.jobs.pop_front() {
                        if matches!(job, Job::Output(_)) {
                            q.outputs = q.outputs.saturating_sub(1);
                        }
                        q.busy = true;
                        break job;
                    }
                    if !q.retry_deletes.is_empty() {
                        // 重試期間也算忙碌，否則 `wait_idle` 會在警告寫出前就回報閒置。
                        q.busy = true;
                        let retry = std::mem::take(&mut q.retry_deletes);
                        drop(q);
                        for name in retry {
                            self.delete(&name, &mut handles, false);
                        }
                        q = lock(&self.q);
                        continue;
                    }
                    q.busy = false;
                    // 佇列清空：搬出的內容夠多或 capture 結案時，把 malloc 空頁還給系統，至多每 HEAP_TRIM_MIN_INTERVAL 一次；
                    // 還沒到間隔就等到間隔滿了再整理（之後沒有新工作時也會整理）。
                    let mut wait = self.opts.writer_idle;
                    if moved >= HEAP_TRIM_AFTER_BYTES || q.heap_release_pending {
                        match last_trim.map(|t| t.elapsed()) {
                            Some(since) if since < HEAP_TRIM_MIN_INTERVAL => wait = HEAP_TRIM_MIN_INTERVAL - since,
                            _ => {
                                // 解鎖前消費請求；整理期間的新請求仍留給下一輪。
                                q.heap_release_pending = false;
                                drop(q);
                                self.trim_heap();
                                last_trim = Some(Instant::now());
                                moved = 0;
                                q = lock(&self.q);
                                continue;
                            }
                        }
                    }
                    self.cv.notify_all();
                    let (guard, timeout) = self.cv.wait_timeout(q, wait).unwrap_or_else(|e| e.into_inner());
                    q = guard;
                    if timeout.timed_out() && q.jobs.is_empty() && !self.is_closed() && moved < HEAP_TRIM_AFTER_BYTES && !q.heap_release_pending {
                        // 閒置收工前：灌入結束後其他執行緒才釋放的暫存（RX 佇列等）也一併還給系統。整理期間若又有
                        // 新工作就繼續處理（`running` 仍為 true，新工作不會另建執行緒）。
                        if moved > 0 {
                            if last_trim.is_some_and(|t| t.elapsed() < HEAP_TRIM_MIN_INTERVAL) {
                                q.heap_release_pending = true;
                                continue;
                            }
                            drop(q);
                            self.trim_heap();
                            #[cfg(feature = "test-fakes")]
                            if let Some(hook) = lock(&self.idle_trim_hook).take() { hook(); }
                            last_trim = Some(Instant::now());
                            moved = 0;
                            q = lock(&self.q);
                            if !q.jobs.is_empty() || self.is_closed() || q.heap_release_pending {
                                continue;
                            }
                        }
                        q.running = false;
                        self.cv.notify_all();
                        return;
                    }
                }
            };
            match job {
                Job::Flush(w) => {
                    if let Some(cap) = w.upgrade() {
                        moved += self.flush_capture(&cap, &mut handles);
                    }
                }
                Job::Output(w) => {
                    if let Some(blob) = w.upgrade() {
                        moved += self.write_output(&blob);
                    }
                }
                Job::Delete(name) => self.delete(&name, &mut handles, true),
            }
        }
    }

    fn delete(&self, name: &str, handles: &mut Handles, retry: bool) {
        // Windows：開著的寫入 handle 先關，不依賴「開著時刪除」。
        drop(take_handle(handles, name));
        if let Err(e) = self.dir.remove(name) {
            if retry {
                lock(&self.q).retry_deletes.push(name.to_string());
            } else {
                self.say(&["serialwrapd: 落地檔 ", name, " 刪不掉（", &e.py_message, "）；daemon 停止或下次啟動時再清"]);
            }
        }
    }

    /// 把一份 capture 尚未寫出的段逐段寫到落地檔。鎖內只複製一段的參考、不做 I/O：寫入時被環形上限丟掉的段
    /// 不再被本執行緒留住，慢磁碟時記憶體仍受原上限約束（至多多一段正在寫的）。每個工作最多寫
    /// [`FLUSH_BATCH_BYTES`]，還有剩就排到佇列尾端，其他 capture 與命令輸出不被一份持續輸出的 capture 餓死。
    /// 回傳這次搬到檔案的 bytes。
    fn flush_capture(self: &Arc<Self>, cap: &Arc<CaptureInner>, handles: &mut Handles) -> u64 {
        let mut st = lock(&cap.st);
        if st.fallback {
            st.queued = false;
            return 0;
        }
        let mut seg = st.segment.take();
        let mut batch = 0u64;
        // 上一段寫出的結果，下一次取鎖時換進索引。
        let mut done: Option<(u64, Arc<str>, Slot)> = None;
        let e: PalError = loop {
            if let Some((abs, text, disk)) = done.take() {
                let at = abs.checked_sub(st.base).map(|i| i as usize);
                if let Some(slot) = at.and_then(|i| st.slots.get_mut(i)) {
                    // 只換掉仍是同一段內容者（段被丟掉後序號不會重用，這裡只是防呆）。
                    if matches!(slot, Slot::Mem { text: t, .. } if Arc::ptr_eq(t, &text)) {
                        *slot = disk;
                    }
                }
                st.written = st.written.max(abs + 1);
            }
            let abs = st.written.max(st.base);
            st.written = abs;
            let (text, chars) = match st.slots.get((abs - st.base) as usize) {
                Some(Slot::Mem { text, chars }) => (text.clone(), *chars),
                Some(Slot::Disk { .. }) => {
                    st.written = abs + 1;
                    continue;
                }
                None => {
                    // 全部寫完：在同一個鎖內清掉 queued，之後加入的段會重新排工作。
                    st.queued = false;
                    st.segment = seg;
                    return batch;
                }
            };
            if batch >= FLUSH_BATCH_BYTES || self.is_closed() {
                // 還有沒寫的：保留 queued，重新排工作（停止後 enqueue 不收，內容留記憶體）。
                st.segment = seg;
                drop(st);
                self.enqueue(Job::Flush(Arc::downgrade(cap)));
                return batch;
            }
            drop(st);
            match self.write_slot(&mut seg, &text, chars, handles) {
                Ok(disk) => {
                    batch += text.len() as u64;
                    done = Some((abs, text, disk));
                }
                Err(e) => break e,
            }
            st = lock(&cap.st);
        };
        // 寫入失敗：這份 capture 之後全留記憶體（已寫出的段照舊從檔案讀）。
        {
            let mut st = lock(&cap.st);
            st.fallback = true;
            st.queued = false;
        }
        drop(seg);
        if !cap.warned.swap(true, Ordering::SeqCst) {
            self.say(&[
                "serialwrapd: background capture ",
                &cap.cmd_id,
                " 寫不進落地檔（",
                &e.py_message,
                "）；之後的內容留在記憶體（上限不變）",
            ]);
        }
        batch
    }

    /// 把一段接到 `seg` 的檔案（段已滿或沒有 handle 時換新檔）；回傳換進索引的 [`Slot::Disk`]。寫入失敗時 handle
    /// 隨之關閉、這個檔不再續寫（可能寫了一半；已寫出的部分仍由先前的索引參考）。
    fn write_slot(
        self: &Arc<Self>,
        seg: &mut Option<SegCursor>,
        text: &str,
        chars: usize,
        handles: &mut Handles,
    ) -> Result<Slot, PalError> {
        let (Ok(len), Ok(chars)) = (u32::try_from(text.len()), u32::try_from(chars)) else {
            return Err(PalError::plain(PalErrorKind::InvalidInput, "單段超過 4 GiB"));
        };
        let reuse = match seg.as_ref() {
            Some(s) => take_handle(handles, &s.file.name).filter(|_| s.size < self.opts.segment_bytes),
            None => None,
        };
        let (name, mut w) = match reuse {
            Some(pair) => pair,
            None => {
                *seg = None;
                let name = self.new_name('c');
                let w = self.dir.create(&name)?;
                *seg = Some(SegCursor {
                    file: Arc::new(SpoolFile {
                        name: name.clone(),
                        spool: self.clone(),
                    }),
                    size: 0,
                });
                (name, w)
            }
        };
        w.append(text.as_bytes())?;
        let s = seg.as_mut().expect("已有寫入中的段");
        let disk = Slot::Disk {
            file: s.file.clone(),
            off: s.size,
            len,
            chars,
        };
        s.size += u64::from(len);
        handles.push((name, w));
        Ok(disk)
    }

    /// 回傳搬到檔案的 bytes（沒寫出為 0）。
    fn write_output(self: &Arc<Self>, blob: &Arc<OutputBlob>) -> u64 {
        let text = match &*lock(&blob.st) {
            BlobState::Mem(text) => text.clone(),
            BlobState::Disk { .. } => return 0,
        };
        if self.is_closed() {
            return 0;
        }
        let name = self.new_name('o');
        let result = self.dir.create(&name).and_then(|mut w| {
            let r = w.append(text.as_bytes());
            drop(w);
            r
        });
        match result {
            Ok(()) => {
                let file = Arc::new(SpoolFile {
                    name,
                    spool: self.clone(),
                });
                let mut st = lock(&blob.st);
                if matches!(&*st, BlobState::Mem(t) if Arc::ptr_eq(t, &text)) {
                    *st = BlobState::Disk { file };
                }
                self.output_warned.store(false, Ordering::SeqCst);
                text.len() as u64
            }
            Err(e) => {
                // 建了檔但沒寫完：本執行緒直接刪掉（還沒有任何索引參考它）。
                let _ = self.dir.remove(&name);
                if !self.output_warned.swap(true, Ordering::SeqCst) {
                    self.say(&["serialwrapd: 命令輸出寫不進落地檔（", &e.py_message, "）；留在記憶體（上限不變）"]);
                }
                0
            }
        }
    }

    fn read(&self, file: &str, offset: u64, len: usize) -> Result<Vec<u8>, SpoolReadError> {
        self.dir
            .read_at(file, offset, len)
            .map_err(|e| SpoolReadError::from_pal(file, &e))
    }

    // ---- 測試觀察（test-fakes）----

    /// 只供測試：等到佇列清空且寫入執行緒沒有在處理工作。
    #[cfg(feature = "test-fakes")]
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut q = lock(&self.q);
        loop {
            if q.jobs.is_empty() && !q.busy && q.retry_deletes.is_empty() {
                return true;
            }
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            q = self
                .cv
                .wait_timeout(q, (deadline - now).min(Duration::from_millis(20)))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// 只供測試：寫入執行緒是否存在。
    #[cfg(feature = "test-fakes")]
    pub fn writer_running(&self) -> bool {
        lock(&self.q).running
    }

    /// 只供測試：寫入執行緒建立過的次數。
    #[cfg(feature = "test-fakes")]
    pub fn writer_spawn_count(&self) -> u64 {
        self.spawned.load(Ordering::SeqCst)
    }

    /// 只供測試：下一次建立寫入執行緒時模擬失敗。
    #[cfg(feature = "test-fakes")]
    pub fn fail_next_spawn_for_test(&self) {
        self.fail_next_spawn.store(true, Ordering::SeqCst);
    }

    /// 只供測試：整理 heap 的次數。
    #[cfg(feature = "test-fakes")]
    pub fn heap_trims(&self) -> u64 {
        self.heap_trims.load(Ordering::SeqCst)
    }

    /// 只供測試：writer 自己記錄的整理完成時間。
    #[cfg(feature = "test-fakes")]
    pub fn heap_trim_times_for_test(&self) -> Vec<Instant> { lock(&self.trim_times).clone() }

    /// 只供測試：停在閒置整理完成與回鎖之間，僅執行一次。
    #[cfg(feature = "test-fakes")]
    pub fn set_idle_trim_hook_for_test(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *lock(&self.idle_trim_hook) = Some(hook);
    }

    /// 只供測試：目前佇列中的 `(總工作數, 仍存活的 Output 數, 已失效的 Output 數)`。
    #[cfg(feature = "test-fakes")]
    pub fn queue_output_counts(&self) -> (usize, usize, usize) {
        let q = lock(&self.q);
        let mut live = 0usize;
        let mut dead = 0usize;
        for job in &q.jobs {
            if let Job::Output(w) = job {
                if w.strong_count() > 0 {
                    live += 1;
                } else {
                    dead += 1;
                }
            }
        }
        (q.jobs.len(), live, dead)
    }

    /// 只供測試：以 Condvar 等待寫入執行緒收工（不依賴固定 sleep 輪詢）。
    #[cfg(feature = "test-fakes")]
    pub fn wait_writer_stopped(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut q = lock(&self.q);
        while q.running {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            q = self
                .cv
                .wait_timeout(q, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }
}

/// 每個 daemon 實例的檔名標記（同一目錄同一時間只有持鎖者寫入，標記只是避免與前一次的殘留同名）。
fn instance_tag() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mixed = nanos ^ (u64::from(std::process::id()) << 40) ^ (u64::from(std::process::id()) >> 3);
    format!("{mixed:x}")
}

/// 一個落地檔；最後一個參考消失時排刪檔工作（由寫入執行緒關掉 handle 後刪除）。
pub struct SpoolFile {
    name: String,
    spool: Arc<Spool>,
}

impl Drop for SpoolFile {
    fn drop(&mut self) {
        let name = std::mem::take(&mut self.name);
        self.spool.enqueue(Job::Delete(name));
    }
}

impl std::fmt::Debug for SpoolFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)
    }
}

struct SegCursor {
    file: Arc<SpoolFile>,
    size: u64,
}

// ---------------------------------------------------------------------------
// capture 的段（`BackgroundCapture.chunks`）
// ---------------------------------------------------------------------------

enum Slot {
    /// 尚未寫出（或沒有落地檔、寫入失敗）：內容在記憶體。
    Mem { text: Arc<str>, chars: usize },
    /// 已寫出：記憶體只留位置、bytes 與字元數。
    Disk {
        file: Arc<SpoolFile>,
        off: u64,
        len: u32,
        chars: u32,
    },
}

impl Slot {
    fn chars(&self) -> usize {
        match self {
            Slot::Mem { chars, .. } => *chars,
            Slot::Disk { chars, .. } => *chars as usize,
        }
    }
}

#[derive(Default)]
struct ChunkState {
    slots: VecDeque<Slot>,
    /// `slots[0]` 的絕對序號（＝已丟掉的段數）。
    base: u64,
    /// 絕對序號小於此值者已寫出或已丟掉。
    written: u64,
    /// 寫入失敗後全留記憶體。
    fallback: bool,
    /// 已排 Flush 工作（避免重複排）。
    queued: bool,
    segment: Option<SegCursor>,
}

struct CaptureInner {
    cmd_id: String,
    st: Mutex<ChunkState>,
    spool: Option<Arc<Spool>>,
    warned: AtomicBool,
    #[cfg(feature = "test-fakes")]
    compact_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

/// capture 的段：依序加入、從最舊丟掉、依序號區間讀取。有落地檔時由寫入執行緒把內容搬到檔案。
pub struct ChunkStore {
    inner: Arc<CaptureInner>,
}

impl std::fmt::Debug for ChunkStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let st = lock(&self.inner.st);
        f.debug_struct("ChunkStore")
            .field("len", &st.slots.len())
            .field("base", &st.base)
            .field("written", &st.written)
            .field("fallback", &st.fallback)
            .finish()
    }
}

impl ChunkStore {
    /// `spool` 為 `None` 時全部放記憶體（同修正前）。
    pub fn new(cmd_id: &str, spool: Option<Arc<Spool>>) -> ChunkStore {
        ChunkStore {
            inner: Arc::new(CaptureInner {
                cmd_id: cmd_id.to_string(),
                st: Mutex::new(ChunkState::default()),
                spool,
                warned: AtomicBool::new(false),
                #[cfg(feature = "test-fakes")]
                compact_hook: Mutex::new(None),
            }),
        }
    }

    /// 改放 `spool`（只在尚未加入任何段、也還沒有分享出去時生效；回傳是否生效）。
    pub fn set_spool(&mut self, spool: Arc<Spool>) -> bool {
        let Some(inner) = Arc::get_mut(&mut self.inner) else {
            return false;
        };
        if !inner.st.get_mut().is_ok_and(|st| st.slots.is_empty()) {
            return false;
        }
        inner.spool = Some(spool);
        true
    }

    /// 目前保留的段數。
    pub fn len(&self) -> usize {
        lock(&self.inner.st).slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 只供測試：索引保留的實體槽數，不是 capture 的邏輯容量。
    #[cfg(feature = "test-fakes")]
    pub fn index_capacity_for_test(&self) -> usize {
        lock(&self.inner.st).slots.capacity()
    }

    /// capture 結案後歸還索引空槽；不改動保留的段或序號，寫入執行緒仍以相同鎖更新槽位。
    #[cfg(feature = "test-fakes")]
    pub fn shared_for_test(&self) -> Self { Self { inner: self.inner.clone() } }

    #[cfg(feature = "test-fakes")]
    pub fn set_compact_hook_for_test(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *lock(&self.inner.compact_hook) = Some(hook);
    }

    pub fn compact_index(&self) {
        #[cfg(feature = "test-fakes")]
        if let Some(hook) = lock(&self.inner.compact_hook).take() { hook(); }
        {
            let mut st = lock(&self.inner.st);
            compact_slots(&mut st.slots, |slots, len| slots.try_reserve_exact(len));
        }
        // 先解除索引鎖，再取得工作佇列鎖；沿用原有整理間隔及 writer。
        if let Some(spool) = &self.inner.spool {
            spool.request_heap_release();
        }
    }

    /// 加入一段（`chars`＝字元數）。有落地檔時排寫入工作，本執行緒不碰檔案。
    pub fn push(&self, text: &str, chars: usize) {
        let schedule = {
            let mut st = lock(&self.inner.st);
            st.slots.push_back(Slot::Mem {
                text: Arc::from(text),
                chars,
            });
            match &self.inner.spool {
                Some(_) if !st.fallback && !st.queued => {
                    st.queued = true;
                    true
                }
                _ => false,
            }
        };
        if schedule {
            if let Some(spool) = &self.inner.spool {
                spool.enqueue(Job::Flush(Arc::downgrade(&self.inner)));
            }
        }
    }

    /// 丟掉最舊一段，回傳其字元數。
    pub fn pop_front(&self) -> Option<usize> {
        let slot = {
            let mut st = lock(&self.inner.st);
            let slot = st.slots.pop_front()?;
            st.base += 1;
            st.written = st.written.max(st.base);
            slot
        };
        // 落地檔的參考在鎖外放掉（可能排刪檔工作）。
        Some(slot.chars())
    }

    /// 依序取出 `[begin, begin + count)`（相對於目前保留的第一段）。不內嵌到呼叫端（呼叫端在較高最佳化等級的
    /// crate，內嵌後體積變大；讀取不是熱路徑）。
    #[inline(never)]
    pub fn read(&self, begin: usize, count: usize) -> Result<Vec<String>, SpoolReadError> {
        enum Piece {
            Mem(Arc<str>),
            Disk(Arc<SpoolFile>, u64, u32),
        }
        let pieces: Vec<Piece> = {
            let st = lock(&self.inner.st);
            st.slots
                .iter()
                .skip(begin)
                .take(count)
                .map(|slot| match slot {
                    Slot::Mem { text, .. } => Piece::Mem(text.clone()),
                    Slot::Disk { file, off, len, .. } => Piece::Disk(file.clone(), *off, *len),
                })
                .collect()
        };
        let mut out = Vec::with_capacity(pieces.len());
        let mut i = 0;
        while i < pieces.len() {
            match &pieces[i] {
                Piece::Mem(text) => {
                    out.push(text.to_string());
                    i += 1;
                }
                Piece::Disk(file, off, len) => {
                    // 同一檔案、位置連續的段合併成一次讀取（不超過 READ_COALESCE_MAX）。
                    let mut lens = vec![*len];
                    let mut end = off + u64::from(*len);
                    let mut j = i + 1;
                    while let Some(Piece::Disk(f2, o2, l2)) = pieces.get(j) {
                        if !Arc::ptr_eq(f2, file) || *o2 != end || end - off + u64::from(*l2) > READ_COALESCE_MAX {
                            break;
                        }
                        lens.push(*l2);
                        end += u64::from(*l2);
                        j += 1;
                    }
                    let bytes = file.spool.read(&file.name, *off, (end - off) as usize)?;
                    let mut at = 0usize;
                    for len in lens {
                        let piece = &bytes[at..at + len as usize];
                        at += len as usize;
                        match std::str::from_utf8(piece) {
                            Ok(text) => out.push(text.to_string()),
                            Err(_) => return Err(SpoolReadError::corrupt(&file.name)),
                        }
                    }
                    i = j;
                }
            }
        }
        Ok(out)
    }

    /// 只供測試：已寫出到檔案的段數、仍在記憶體的段數、是否已退回記憶體、記憶體內容的 bytes。
    #[cfg(feature = "test-fakes")]
    pub fn residency(&self) -> ChunkResidency {
        let st = lock(&self.inner.st);
        let mut r = ChunkResidency {
            fallback: st.fallback,
            ..ChunkResidency::default()
        };
        for slot in &st.slots {
            match slot {
                Slot::Mem { text, .. } => {
                    r.mem += 1;
                    r.mem_bytes += text.len();
                }
                Slot::Disk { file, .. } => {
                    r.disk += 1;
                    if !r.files.iter().any(|f| f == &file.name) {
                        r.files.push(file.name.clone());
                    }
                }
            }
        }
        r
    }
}

// 先以可失敗的預留取得全部空間，再搬移 Slot；記憶體吃緊時保留原索引與所有內容。
fn compact_slots(
    slots: &mut VecDeque<Slot>,
    reserve: impl FnOnce(&mut VecDeque<Slot>, usize) -> Result<(), std::collections::TryReserveError>,
) {
    let spare = slots.capacity() - slots.len();
    if spare.saturating_mul(4) < slots.capacity() || spare * std::mem::size_of::<Slot>() < 64 * 1024 { return; }
    let mut compacted = VecDeque::new();
    if reserve(&mut compacted, slots.len()).is_err() { return; }
    while let Some(slot) = slots.pop_front() { compacted.push_back(slot); }
    *slots = compacted;
}

#[cfg(test)]
mod compact_index_tests {
    use super::*;

    #[test]
    fn small_savings_skip_allocation_but_large_savings_preserve_order() {
        for (capacity, len, should_move) in [(4096, 4095, false), (1024, 512, false), (8192, 6145, false), (8192, 4096, true)] {
            let mut slots = VecDeque::with_capacity(capacity);
            for chars in 0..len { slots.push_back(Slot::Mem { text: Arc::from("中"), chars }); }
            let mut moved = false;
            compact_slots(&mut slots, |dst, n| { moved = true; dst.try_reserve_exact(n) });
            assert_eq!(moved, should_move);
            assert_eq!(slots.iter().map(Slot::chars).collect::<Vec<_>>(), (0..len).collect::<Vec<_>>());
            assert_eq!(slots.capacity(), if should_move { len } else { capacity });
        }
    }

    /// N7：10 MB 的擷取結案時約保留 1,050 段、索引容量 2,048 格。空槽雖近一半，但只有約 30 KiB、不足 64 KiB，
    /// 不得持鎖配置或搬移。（函式名沿用第 1 輪，供以舊名定向重跑；斷言是恢復下限之後的「留在原處」。）
    #[test]
    fn finished_ten_megabyte_capture_returns_its_unused_index() {
        let mut slots = VecDeque::with_capacity(2048);
        for chars in 0..1074 { slots.push_back(Slot::Mem { text: Arc::from("中"), chars }); }
        let before = slots.as_slices().0.as_ptr();
        let mut reserved = false;
        compact_slots(&mut slots, |dst, n| { reserved = true; dst.try_reserve_exact(n) });
        assert!(!reserved, "不足 64 KiB 不得配置第二份索引");
        assert_eq!(slots.capacity(), 2048);
        assert_eq!(slots.as_slices().0.as_ptr(), before, "槽位留在原處");
        assert_eq!(slots.iter().map(Slot::chars).collect::<Vec<_>>(), (0..1074).collect::<Vec<_>>());
    }

    #[test]
    fn reservation_failure_preserves_wrapped_slots_and_capacity() {
        let mut slots = VecDeque::with_capacity(4096);
        for chars in 0..6143 {
            if slots.len() == 2048 { slots.pop_front(); }
            slots.push_back(Slot::Mem { text: Arc::from("中文"), chars });
        }
        assert!(!slots.as_slices().1.is_empty(), "必須覆蓋跨過環形尾端的索引");
        let capacity = slots.capacity();
        let before: Vec<_> = slots.iter().map(Slot::chars).collect();
        compact_slots(&mut slots, |_, _| {
            // 容量溢位和分配失敗走同一個 Err 分支；不耗盡主機記憶體。
            Err(Vec::<u8>::new().try_reserve(usize::MAX).unwrap_err())
        });
        assert_eq!(slots.capacity(), capacity);
        assert_eq!(slots.iter().map(Slot::chars).collect::<Vec<_>>(), before);
        assert!(slots.iter().all(|slot| matches!(slot, Slot::Mem { text, .. } if &**text == "中文")));
    }
}

/// [`ChunkStore::residency`] 的結果（只供測試）。
#[cfg(feature = "test-fakes")]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChunkResidency {
    pub mem: usize,
    pub disk: usize,
    pub mem_bytes: usize,
    pub fallback: bool,
    pub files: Vec<String>,
}

// ---------------------------------------------------------------------------
// 命令輸出（`CommandRegistry` 的 stdout）
// ---------------------------------------------------------------------------

enum BlobState {
    Mem(Arc<str>),
    Disk { file: Arc<SpoolFile> },
}

/// 一筆完成命令的 stdout（超過門檻者）；寫出前內容在記憶體。
pub struct OutputBlob {
    st: Mutex<BlobState>,
    len: usize,
    spool: Arc<Spool>,
}

impl std::fmt::Debug for OutputBlob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let on_disk = matches!(&*lock(&self.st), BlobState::Disk { .. });
        f.debug_struct("OutputBlob")
            .field("len", &self.len)
            .field("on_disk", &on_disk)
            .finish()
    }
}

impl OutputBlob {
    /// 建立並排寫入工作（呼叫端不碰檔案）。
    pub fn new(spool: &Arc<Spool>, text: &str) -> Arc<OutputBlob> {
        let blob = Arc::new(OutputBlob {
            st: Mutex::new(BlobState::Mem(Arc::from(text))),
            len: text.len(),
            spool: spool.clone(),
        });
        spool.enqueue(Job::Output(Arc::downgrade(&blob)));
        blob
    }

    /// 內容（落地者讀檔；鎖外 I/O）。
    pub fn read(&self) -> Result<String, SpoolReadError> {
        let file = match &*lock(&self.st) {
            BlobState::Mem(text) => return Ok(text.to_string()),
            BlobState::Disk { file } => file.clone(),
        };
        let bytes = self.spool.read(&file.name, 0, self.len)?;
        String::from_utf8(bytes).map_err(|_| SpoolReadError::corrupt(&file.name))
    }

    /// UTF-8 bytes 數。
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// 只供測試：落地檔名（尚未寫出為 `None`）。
    #[cfg(feature = "test-fakes")]
    pub fn file_name(&self) -> Option<String> {
        match &*lock(&self.st) {
            BlobState::Mem(_) => None,
            BlobState::Disk { file } => Some(file.name.clone()),
        }
    }
}

/// `<state_dir>/spool`。
pub fn spool_dir_for(state_dir: &Path) -> PathBuf {
    state_dir.join(SPOOL_DIR_NAME)
}
