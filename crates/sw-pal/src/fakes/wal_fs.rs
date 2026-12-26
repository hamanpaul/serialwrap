//! `WalFs` 記憶體替身（feature `test-fakes`）。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::traits::{
    FileIdentity, PalError, PalErrorKind, PalResult, WalFile, WalFs, WalOpened, WalReadFile,
    WalWriteError,
};

#[derive(Clone)]
enum WriteFailure {
    Full(PalError),
    Partial(usize, PalError),
}

#[derive(Clone)]
struct FileNode {
    identity: FileIdentity,
    bytes: Arc<Mutex<Vec<u8>>>,
    unlinked: Arc<AtomicBool>,
    delete_pending: Arc<AtomicBool>,
    external_readers: Arc<AtomicUsize>,
}

#[derive(Default)]
struct FsInner {
    // X2：size、路徑身分、目錄權限、handle 身分、unlink 查詢。
    c6_queries: [u64; 5],
    files: HashMap<PathBuf, FileNode>,
    next_inode: u128,
    write_failures: HashMap<PathBuf, VecDeque<WriteFailure>>,
    write_calls: HashMap<PathBuf, Vec<Vec<u8>>>,
    open_calls: HashMap<PathBuf, usize>,
    open_attempts: HashMap<PathBuf, usize>,
    sync_calls: HashMap<PathBuf, usize>,
    fail_opens: HashMap<PathBuf, VecDeque<PalError>>,
    /// 下 N 次 `open_append_private` 回報「收緊權限失敗」（仍回傳可寫 handle）。
    fail_tightens: VecDeque<PalError>,
    fail_renames: VecDeque<PalError>,
    fail_sync_dirs: VecDeque<PalError>,
    fail_handle_syncs: HashMap<PathBuf, VecDeque<PalError>>,
    fail_identity: HashMap<PathBuf, PalError>,
    force_identity: HashMap<PathBuf, Option<FileIdentity>>,
    dir_writable: HashMap<PathBuf, bool>,
    dirs: HashSet<PathBuf>,
    write_pauses: HashMap<PathBuf, VecDeque<Arc<WalWritePauseState>>>,
    /// 每個路徑的讀取統計（issue 272：證明查詢的讀取量有上限）。
    read_stats: HashMap<PathBuf, WalReadStats>,
    /// 下一次讀取（`read_all` 或帶位移讀取）前的暫停閘門。
    read_pauses: HashMap<PathBuf, VecDeque<Arc<WalWritePauseState>>>,
    /// 唯讀 handle 取得檔案長度之後的暫停閘門。
    len_pauses: HashMap<PathBuf, VecDeque<Arc<WalWritePauseState>>>,
    /// `read_at` 的故障注入佇列：`None` 放行一次，`Some(err)` 該次失敗並回傳 `err`。
    fail_read_ats: HashMap<PathBuf, VecDeque<Option<PalError>>>,
}

/// `FakeWalFs` 對單一路徑的讀取統計（issue 272）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WalReadStats {
    /// `read_all` 呼叫次數。
    pub read_all_calls: u64,
    /// 帶位移讀取的呼叫次數。
    pub read_at_calls: u64,
    /// 實際交給呼叫端的 bytes 總數（`read_all` 與帶位移讀取合計）。
    pub bytes: u64,
    /// 單次讀取要求的最大長度（`read_all` 以回傳長度計）。
    pub max_request: u64,
}

struct WalWritePauseState {
    paused: Mutex<bool>,
    paused_cond: Condvar,
    released: Mutex<bool>,
    released_cond: Condvar,
    /// 測試決定性（二）T3：放行旗標的無鎖副本，供靜止判定的 stall 停放述詞讀取（放行之後即算忙）。
    released_flag: Arc<AtomicBool>,
}

impl WalWritePauseState {
    fn new() -> Self {
        Self {
            paused: Mutex::new(false),
            paused_cond: Condvar::new(),
            released: Mutex::new(false),
            released_cond: Condvar::new(),
            released_flag: Arc::default(),
        }
    }

    fn notify_paused_and_wait_release(&self) {
        {
            let mut p = self.paused.lock().unwrap_or_else(|e| e.into_inner());
            *p = true;
            self.paused_cond.notify_all();
        }

        // T3：測試刻意停住寫入端（reader／writer），放行之前不計入靜止。
        let watched = Arc::clone(&self.released_flag);
        let _settle = crate::fakes::settle::park(
            crate::fakes::settle::ParkSpec::new("FakeWalFs 寫後暫停")
                .stall()
                .pending(move || watched.load(Ordering::SeqCst)),
        );
        let mut r = self.released.lock().unwrap_or_else(|e| e.into_inner());
        while !*r {
            r = self
                .released_cond
                .wait(r)
                .unwrap_or_else(|e| e.into_inner());
        }

        let mut p = self.paused.lock().unwrap_or_else(|e| e.into_inner());
        *p = false;
    }

    fn wait_paused(&self, timeout: Duration) -> bool {
        let start = std::time::Instant::now();
        let mut p = self.paused.lock().unwrap_or_else(|e| e.into_inner());
        while !*p {
            let elapsed = start.elapsed();
            if elapsed >= timeout {
                return false;
            }
            let (guard, res) = self
                .paused_cond
                .wait_timeout(p, timeout - elapsed)
                .unwrap_or_else(|e| e.into_inner());
            p = guard;
            if res.timed_out() && !*p {
                return false;
            }
        }
        true
    }

    fn release(&self) {
        let mut r = self.released.lock().unwrap_or_else(|e| e.into_inner());
        *r = true;
        self.released_flag.store(true, Ordering::SeqCst);
        self.released_cond.notify_all();
    }
}

/// `FakeWalFs` 的一次性寫後暫停閘門。
///
/// 寫入端在成功追加完整資料並釋放所有檔案系統與檔案資料鎖後進入暫停；
/// 呼叫端的 `wait_paused` 等待寫入端抵達該暫停點，`release` 放行寫入端。
/// 若 handle 在放行前被 drop（例如測試斷言失敗或 panic），`Drop` 實作會自動放行，避免背景執行緒永久卡死。
pub struct WalWritePause {
    state: Arc<WalWritePauseState>,
}

impl WalWritePause {
    /// 等待寫入端抵達暫停點。若在 `timeout` 內抵達回傳 `true`，逾時回傳 `false`。
    pub fn wait_paused(&self, timeout: Duration) -> bool {
        self.state.wait_paused(timeout)
    }

    /// 放行暫停的寫入端。
    pub fn release(&self) {
        self.state.release();
    }
}

impl Drop for WalWritePause {
    fn drop(&mut self) {
        self.release();
    }
}

/// `FakeWalFs` 的一次性讀取端暫停閘門（issue 272 W7）：讀取內容之前，或取得檔案長度之後。
///
/// 讀取端在未持有任何檔案系統鎖時進入暫停；`wait_paused` 等讀取端抵達，`release` 放行。handle 在放行前被 drop 時自動放行，避免背景執行緒永久卡住。
pub struct WalReadPause {
    state: Arc<WalWritePauseState>,
}

impl WalReadPause {
    /// 等待讀取端抵達暫停點；`timeout` 內抵達回傳 `true`。
    pub fn wait_paused(&self, timeout: Duration) -> bool {
        self.state.wait_paused(timeout)
    }

    /// 放行暫停的讀取端。
    pub fn release(&self) {
        self.state.release();
    }
}

impl Drop for WalReadPause {
    fn drop(&mut self) {
        self.release();
    }
}

/// 外部 reader 的 handle；Drop 時釋放 pending-delete（Windows 語意）。
pub struct ExternalHandle {
    node: FileNode,
    path: PathBuf,
    fs: Arc<Mutex<FsInner>>,
}

impl Drop for ExternalHandle {
    fn drop(&mut self) {
        let prev = self.node.external_readers.fetch_sub(1, Ordering::SeqCst);
        if prev == 1 && self.node.delete_pending.load(Ordering::SeqCst) {
            let mut inner = self.fs.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = inner.files.get(&self.path) {
                if entry.identity == self.node.identity {
                    inner.files.remove(&self.path);
                }
            }
        }
    }
}

pub struct FakeWalFs {
    inner: Arc<Mutex<FsInner>>,
}

impl FakeWalFs {
    pub fn new() -> Arc<FakeWalFs> {
        Arc::new(FakeWalFs {
            inner: Arc::new(Mutex::new(FsInner::default())),
        })
    }

    /// X2：依種類取出並歸零查詢計數。
    pub fn take_query_counts(&self) -> [u64; 5] {
        std::mem::take(&mut self.inner.lock().unwrap().c6_queries)
    }

    pub fn contents(&self, path: &Path) -> Option<Vec<u8>> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.files.get(path).map(|node| {
            node.bytes.lock().unwrap_or_else(|e| e.into_inner()).clone()
        })
    }

    /// API 補充：預置檔案內容（啟動掃描與既有歸檔測試用）。
    pub fn seed(&self, path: &Path, bytes: &[u8]) {
        self.external_replace(path, bytes);
    }

    pub fn tail_needs_termination(&self, path: &Path) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        match inner.files.get(path) {
            None => false,
            Some(node) => {
                let data = node.bytes.lock().unwrap_or_else(|e| e.into_inner());
                !data.is_empty() && !data.ends_with(b"\n")
            }
        }
    }

    /// 排序後回傳目錄下所有路徑。
    pub fn list_dir(&self, dir: &Path) -> Vec<PathBuf> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut entries = Vec::new();
        for p in inner.files.keys() {
            if let Some(parent) = p.parent() {
                if parent == dir {
                    entries.push(p.clone());
                }
            }
        }
        entries.sort();
        entries
    }

    /// POSIX 語意：路徑消失、既有 handle 存活、`unlinked()` 為 true。
    pub fn external_unlink(&self, path: &Path) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(node) = inner.files.get(path) {
            node.unlinked.store(true, Ordering::SeqCst);
            if node.external_readers.load(Ordering::SeqCst) > 0 {
                node.delete_pending.store(true, Ordering::SeqCst);
            } else {
                inner.files.remove(path);
            }
        }
    }

    /// 就地截短（identity 不變；外部截短現行檔，OD-19 #88 的「檔案已低於門檻」情境）。
    pub fn external_truncate(&self, path: &Path, len: usize) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(node) = inner.files.get(path) {
            node.bytes.lock().unwrap_or_else(|e| e.into_inner()).truncate(len);
        }
    }

    /// 外部行程對同一個檔案追加內容（identity 不變；issue 272 W5 的「索引與檔案不符」情境）。
    pub fn external_append(&self, path: &Path, bytes: &[u8]) {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(node) = inner.files.get(path) {
            node.bytes.lock().unwrap_or_else(|e| e.into_inner()).extend_from_slice(bytes);
        }
    }

    /// 回傳 `path` 的讀取統計（issue 272）。
    pub fn read_stats(&self, path: &Path) -> WalReadStats {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.read_stats.get(path).copied().unwrap_or_default()
    }

    /// 歸零所有路徑的讀取統計。
    pub fn reset_read_stats(&self) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.read_stats.clear();
    }

    /// API 補充：下一次對 `path` 的讀取（`read_all` 或帶位移讀取）在取得內容前暫停（issue 272 W7）。
    pub fn pause_next_read(&self, path: &Path) -> WalReadPause {
        let pause = Arc::new(WalWritePauseState::new());
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .read_pauses
            .entry(path.to_path_buf())
            .or_default()
            .push_back(Arc::clone(&pause));
        WalReadPause { state: pause }
    }

    /// API 補充：下一次由 `path` 的唯讀 handle 取得檔案長度之後暫停（issue 272 W7）：長度已經取得、還沒交給呼叫端，
    /// 暫停期間檔案再怎麼變動都不影響這次取得的值。
    pub fn pause_after_next_len(&self, path: &Path) -> WalReadPause {
        let pause = Arc::new(WalWritePauseState::new());
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .len_pauses
            .entry(path.to_path_buf())
            .or_default()
            .push_back(Arc::clone(&pause));
        WalReadPause { state: pause }
    }

    /// 新 identity 佔用路徑。
    pub fn external_replace(&self, path: &Path, bytes: &[u8]) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(old) = inner.files.get(path) {
            old.unlinked.store(true, Ordering::SeqCst);
        }
        inner.next_inode += 1;
        let node = FileNode {
            identity: FileIdentity(1, inner.next_inode),
            bytes: Arc::new(Mutex::new(bytes.to_vec())),
            unlinked: Arc::new(AtomicBool::new(false)),
            delete_pending: Arc::new(AtomicBool::new(false)),
            external_readers: Arc::new(AtomicUsize::new(0)),
        };
        inner.files.insert(path.to_path_buf(), node);
    }

    /// Windows pending-delete 語意：unlink 後路徑保留到 handle drop。
    pub fn hold_external_reader(&self, path: &Path) -> ExternalHandle {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let node = if let Some(existing) = inner.files.get(path) {
            existing.clone()
        } else {
            inner.next_inode += 1;
            let node = FileNode {
                identity: FileIdentity(1, inner.next_inode),
                bytes: Arc::new(Mutex::new(Vec::new())),
                unlinked: Arc::new(AtomicBool::new(false)),
                delete_pending: Arc::new(AtomicBool::new(false)),
                external_readers: Arc::new(AtomicUsize::new(0)),
            };
            inner.files.insert(path.to_path_buf(), node.clone());
            node
        };
        node.external_readers.fetch_add(1, Ordering::SeqCst);
        ExternalHandle {
            node,
            path: path.to_path_buf(),
            fs: Arc::clone(&self.inner),
        }
    }

    /// 接下來 `n` 次 `write_all_flush` 不寫任何 byte，回 `sent:0`。
    pub fn fail_next_writes(&self, path: &Path, n: usize, err: PalError) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let q = inner.write_failures.entry(path.to_path_buf()).or_default();
        for _ in 0..n {
            q.push_back(WriteFailure::Full(err.clone()));
        }
    }

    /// 下一次 `write_all_flush` 只附加前 `min(accept, len-1)` bytes，回 `sent` 為實際附加數。
    pub fn fail_next_write_partial(&self, path: &Path, accept: usize, err: PalError) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .write_failures
            .entry(path.to_path_buf())
            .or_default()
            .push_back(WriteFailure::Partial(accept, err));
    }

    /// 依序記錄每次 `write_all_flush` 收到的 bytes。
    pub fn write_calls(&self, path: &Path) -> Vec<Vec<u8>> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .write_calls
            .get(path)
            .cloned()
            .unwrap_or_default()
    }

    /// `open_append` 成功次數。
    pub fn open_calls(&self, path: &Path) -> usize {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.open_calls.get(path).copied().unwrap_or(0)
    }

    /// API 補充：`open_append` 嘗試次數（含失敗），供重試排程斷言。
    pub fn open_attempts(&self, path: &Path) -> usize {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.open_attempts.get(path).copied().unwrap_or(0)
    }

    pub fn fail_next_renames(&self, n: usize, err: PalError) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for _ in 0..n {
            inner.fail_renames.push_back(err.clone());
        }
    }

    /// 下 `n` 次 `sync_dir` 失敗（OD-19：輪替後的目錄同步錯誤亦計入 `rotate_retry`）。
    pub fn fail_next_sync_dirs(&self, n: usize, err: PalError) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for _ in 0..n {
            inner.fail_sync_dirs.push_back(err.clone());
        }
    }

    /// `path` 的 handle 下 `n` 次 `sync` 失敗（輪替前 close(sync=True) 的錯誤路徑）。
    pub fn fail_next_handle_syncs(&self, path: &Path, n: usize, err: PalError) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let queue = inner.fail_handle_syncs.entry(path.to_path_buf()).or_default();
        for _ in 0..n {
            queue.push_back(err.clone());
        }
    }

    /// 測試用：設定 `read_at` 失敗排程（覆蓋前次殘留）——先放行 `ok_calls` 次 `read_at`，下一次回傳 `err`。
    pub fn fail_read_at_after(&self, path: &Path, ok_calls: usize, err: PalError) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let q = inner.fail_read_ats.entry(path.to_path_buf()).or_default();
        q.clear();
        for _ in 0..ok_calls {
            q.push_back(None);
        }
        q.push_back(Some(err));
    }

    pub fn fail_next_opens(&self, path: &Path, n: usize, err: PalError) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let q = inner.fail_opens.entry(path.to_path_buf()).or_default();
        for _ in 0..n {
            q.push_back(err.clone());
        }
    }

    /// issue 444 V2：接下來 `n` 次 `open_append_private` 以 `err` 回報收緊權限失敗（handle 仍可寫入）。
    pub fn fail_next_tightens(&self, n: usize, err: PalError) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for _ in 0..n {
            inner.fail_tightens.push_back(err.clone());
        }
    }

    /// API 補充（持續性）：之後所有 `path_identity` 查詢回 `err`，直到替身重置。
    pub fn fail_identity_queries(&self, path: &Path, err: PalError) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.fail_identity.insert(path.to_path_buf(), err);
    }

    /// API 補充：強制 `path_identity` 回傳指定值（`None` 表示路徑不存在），用於 `(0,0)` sentinel 測試。
    pub fn force_path_identity(&self, path: &Path, id: Option<FileIdentity>) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.force_identity.insert(path.to_path_buf(), id);
    }

    pub fn sync_calls(&self, path: &Path) -> usize {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.sync_calls.get(path).copied().unwrap_or(0)
    }

    pub fn set_dir_writable(&self, dir: &Path, writable: bool) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.dir_writable.insert(dir.to_path_buf(), writable);
    }

    /// API 補充：在下一次對 `path` 的 `write_all_flush` 成功追加完整資料後暫停，供測試在執行器返回前做斷言或操作。
    pub fn pause_after_next_write(&self, path: &Path) -> WalWritePause {
        let pause = Arc::new(WalWritePauseState::new());
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .write_pauses
            .entry(path.to_path_buf())
            .or_default()
            .push_back(Arc::clone(&pause));
        WalWritePause { state: pause }
    }

    pub fn pause_after_write(&self, path: &Path) -> WalWritePause {
        self.pause_after_next_write(path)
    }
}

/// 取出一個讀前暫停閘門並記錄一次讀取要求；呼叫端在放開鎖之後才等待（issue 272）。
fn begin_read(fs: &Mutex<FsInner>, path: &Path, read_all: bool) -> Option<Arc<WalWritePauseState>> {
    let mut inner = fs.lock().unwrap_or_else(|e| e.into_inner());
    let stats = inner.read_stats.entry(path.to_path_buf()).or_default();
    if read_all {
        stats.read_all_calls += 1;
    } else {
        stats.read_at_calls += 1;
    }
    inner.read_pauses.get_mut(path).and_then(VecDeque::pop_front)
}

/// 記錄一次讀取實際交出的 bytes 與要求長度。
fn finish_read(fs: &Mutex<FsInner>, path: &Path, delivered: usize, requested: usize) {
    let mut inner = fs.lock().unwrap_or_else(|e| e.into_inner());
    let stats = inner.read_stats.entry(path.to_path_buf()).or_default();
    stats.bytes += delivered as u64;
    stats.max_request = stats.max_request.max(requested as u64);
}

/// 唯讀 handle 取得長度之後呼叫：取出一個暫停閘門並等待放行（不持鎖）。
fn pause_after_len(fs: &Mutex<FsInner>, path: &Path) {
    let pause = {
        let mut inner = fs.lock().unwrap_or_else(|e| e.into_inner());
        inner.len_pauses.get_mut(path).and_then(VecDeque::pop_front)
    };
    if let Some(pause) = pause {
        pause.notify_paused_and_wait_release();
    }
}

struct FakeWalFile {
    path: PathBuf,
    node: FileNode,
    fs: Arc<Mutex<FsInner>>,
}

impl WalFile for FakeWalFile {
    fn write_all_flush(&mut self, bytes: &[u8]) -> Result<(), WalWriteError> {
        let mut inner = self.fs.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .write_calls
            .entry(self.path.clone())
            .or_default()
            .push(bytes.to_vec());
        let failure = inner
            .write_failures
            .get_mut(&self.path)
            .and_then(|q| q.pop_front());
        drop(inner);

        match failure {
            Some(WriteFailure::Full(err)) => Err(WalWriteError {
                sent: 0,
                error: err,
            }),
            Some(WriteFailure::Partial(accept, err)) => {
                let sent = accept.min(bytes.len().saturating_sub(1));
                let mut data = self.node.bytes.lock().unwrap_or_else(|e| e.into_inner());
                data.extend_from_slice(&bytes[..sent]);
                Err(WalWriteError { sent, error: err })
            }
            None => {
                let mut data = self.node.bytes.lock().unwrap_or_else(|e| e.into_inner());
                data.extend_from_slice(bytes);
                drop(data);

                let pause = {
                    let mut inner = self.fs.lock().unwrap_or_else(|e| e.into_inner());
                    inner
                        .write_pauses
                        .get_mut(&self.path)
                        .and_then(|q| q.pop_front())
                };
                if let Some(pause) = pause {
                    pause.notify_paused_and_wait_release();
                }

                Ok(())
            }
        }
    }

    fn sync(&mut self) -> PalResult<()> {
        let mut inner = self.fs.lock().unwrap_or_else(|e| e.into_inner());
        *inner.sync_calls.entry(self.path.clone()).or_default() += 1;
        if let Some(err) = inner
            .fail_handle_syncs
            .get_mut(&self.path)
            .and_then(VecDeque::pop_front)
        {
            return Err(err);
        }
        Ok(())
    }

    fn identity(&self) -> PalResult<FileIdentity> {
        self.fs.lock().unwrap().c6_queries[3] += 1;
        Ok(self.node.identity.clone())
    }

    fn unlinked(&self) -> PalResult<bool> {
        self.fs.lock().unwrap().c6_queries[4] += 1;
        Ok(self.node.unlinked.load(Ordering::SeqCst))
    }

    fn close(self: Box<Self>) -> PalResult<()> {
        Ok(())
    }
}

/// 唯讀 handle 替身（issue 272）：綁定開檔當下的檔案節點，外部替換或改名後仍讀原檔。
struct FakeWalReadFile {
    path: PathBuf,
    node: FileNode,
    fs: Arc<Mutex<FsInner>>,
}

impl WalReadFile for FakeWalReadFile {
    fn identity(&self) -> PalResult<FileIdentity> {
        Ok(self.node.identity.clone())
    }

    fn len(&self) -> PalResult<u64> {
        let len = self.node.bytes.lock().unwrap_or_else(|e| e.into_inner()).len() as u64;
        pause_after_len(&self.fs, &self.path);
        Ok(len)
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> PalResult<usize> {
        if let Some(pause) = begin_read(&self.fs, &self.path, false) {
            pause.notify_paused_and_wait_release();
        }
        if let Some(Some(err)) = {
            let mut inner = self.fs.lock().unwrap_or_else(|e| e.into_inner());
            inner
                .fail_read_ats
                .get_mut(&self.path)
                .and_then(VecDeque::pop_front)
        } {
            return Err(err);
        }
        let delivered = {
            let data = self.node.bytes.lock().unwrap_or_else(|e| e.into_inner());
            let start = usize::try_from(offset).unwrap_or(usize::MAX).min(data.len());
            let count = buf.len().min(data.len() - start);
            buf[..count].copy_from_slice(&data[start..start + count]);
            count
        };
        finish_read(&self.fs, &self.path, delivered, buf.len());
        Ok(delivered)
    }
}

impl WalFs for FakeWalFs {
    fn open_read(&self, path: &Path) -> PalResult<Option<Box<dyn WalReadFile>>> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Ok(inner.files.get(path).map(|node| {
            Box::new(FakeWalReadFile {
                path: path.to_path_buf(),
                node: node.clone(),
                fs: Arc::clone(&self.inner),
            }) as Box<dyn WalReadFile>
        }))
    }

    fn read_all(&self, path: &Path) -> PalResult<Option<Vec<u8>>> {
        if let Some(pause) = begin_read(&self.inner, path, true) {
            pause.notify_paused_and_wait_release();
        }
        let contents = self.contents(path);
        let len = contents.as_ref().map_or(0, Vec::len);
        finish_read(&self.inner, path, len, len);
        Ok(contents)
    }

    fn open_append(&self, path: &Path) -> PalResult<Box<dyn WalFile>> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        *inner.open_attempts.entry(path.to_path_buf()).or_default() += 1;
        if let Some(err) = inner
            .fail_opens
            .get_mut(path)
            .and_then(|q| q.pop_front())
        {
            return Err(err);
        }
        if let Some(parent) = path.parent() {
            if inner.dir_writable.get(parent) == Some(&false) && !inner.files.contains_key(path) {
                return Err(PalError::io(13, "[Errno 13] Permission denied"));
            }
        }
        if let Some(existing) = inner.files.get(path) {
            if existing.delete_pending.load(Ordering::SeqCst) {
                return Err(PalError::new(
                    PalErrorKind::AccessDenied,
                    Some(13),
                    Some(5),
                    "Access is denied",
                    "[WinError 5] Access is denied",
                ));
            }
            let node = existing.clone();
            *inner.open_calls.entry(path.to_path_buf()).or_default() += 1;
            return Ok(Box::new(FakeWalFile {
                path: path.to_path_buf(),
                node,
                fs: Arc::clone(&self.inner),
            }));
        }
        inner.next_inode += 1;
        let node = FileNode {
            identity: FileIdentity(1, inner.next_inode),
            bytes: Arc::new(Mutex::new(Vec::new())),
            unlinked: Arc::new(AtomicBool::new(false)),
            delete_pending: Arc::new(AtomicBool::new(false)),
            external_readers: Arc::new(AtomicUsize::new(0)),
        };
        inner.files.insert(path.to_path_buf(), node.clone());
        *inner.open_calls.entry(path.to_path_buf()).or_default() += 1;
        Ok(Box::new(FakeWalFile {
            path: path.to_path_buf(),
            node,
            fs: Arc::clone(&self.inner),
        }))
    }

    fn open_append_private(&self, path: &Path) -> PalResult<WalOpened> {
        let file = self.open_append(path)?;
        let tighten_error = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fail_tightens
            .pop_front();
        Ok(WalOpened {
            file,
            tighten_error,
        })
    }

    fn path_identity(&self, path: &Path) -> PalResult<Option<FileIdentity>> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.c6_queries[1] += 1;
        if let Some(err) = inner.fail_identity.get(path) {
            return Err(err.clone());
        }
        if let Some(forced) = inner.force_identity.get(path) {
            return Ok(forced.clone());
        }
        match inner.files.get(path) {
            Some(node) => Ok(Some(node.identity.clone())),
            None => Ok(None),
        }
    }

    fn size(&self, path: &Path) -> PalResult<Option<u64>> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.c6_queries[0] += 1;
        Ok(inner.files.get(path).map(|node| {
            let data = node.bytes.lock().unwrap_or_else(|e| e.into_inner());
            data.len() as u64
        }))
    }

    fn tail_needs_termination(&self, path: &Path) -> PalResult<bool> {
        Ok(FakeWalFs::tail_needs_termination(self, path))
    }

    fn rename_noreplace_or_suffix(&self, from: &Path, base_to: &Path) -> PalResult<PathBuf> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(err) = inner.fail_renames.pop_front() {
            return Err(err);
        }
        if let Some(parent) = from.parent() {
            if inner.dir_writable.get(parent) == Some(&false) {
                return Err(PalError::io(13, "[Errno 13] Permission denied"));
            }
        }
        if let Some(parent) = base_to.parent() {
            if inner.dir_writable.get(parent) == Some(&false) {
                return Err(PalError::io(13, "[Errno 13] Permission denied"));
            }
        }
        let node = inner.files.remove(from).ok_or_else(|| {
            PalError::not_found("[Errno 2] No such file or directory")
        })?;

        let dest = if !inner.files.contains_key(base_to) {
            base_to.to_path_buf()
        } else {
            let base_str = base_to.to_string_lossy();
            let mut idx = 1;
            loop {
                let candidate = PathBuf::from(format!("{base_str}.{idx}"));
                if !inner.files.contains_key(&candidate) {
                    break candidate;
                }
                idx += 1;
            }
        };

        inner.files.insert(dest.clone(), node);
        Ok(dest)
    }

    fn sync_dir(&self, dir: &Path) -> PalResult<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        *inner.sync_calls.entry(dir.to_path_buf()).or_default() += 1;
        if let Some(err) = inner.fail_sync_dirs.pop_front() {
            return Err(err);
        }
        Ok(())
    }

    fn ensure_dir(&self, dir: &Path) -> PalResult<()> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.dirs.insert(dir.to_path_buf());
        Ok(())
    }

    fn dir_writable(&self, dir: &Path) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.c6_queries[2] += 1;
        if inner.files.contains_key(dir) {
            return false;
        }
        inner
            .dir_writable
            .get(dir)
            .copied()
            .unwrap_or_else(|| inner.dirs.contains(dir))
    }
}
