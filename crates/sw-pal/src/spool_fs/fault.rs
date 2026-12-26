//! 測試替身（test-fakes）：包住任一 `SpoolFs`，注入磁碟滿、目錄不可寫、寫到一半失敗、讀取失敗、刪除失敗、
//! 每次寫入延遲與寫入閘門；`windows_semantics` 模擬 Windows「寫入 handle 開著時刪除失敗（sharing violation）」。

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::{SpoolDir, SpoolFs, SpoolOpenError, SpoolWrite};
use crate::traits::{PalError, PalErrorKind, PalResult};

/// 注入計畫（各欄可在測試中途改動）。
#[derive(Default)]
pub struct FaultPlan {
    /// 每次 `create` 都以此錯誤失敗。
    pub create_error: Mutex<Option<PalError>>,
    /// 剩餘可寫 bytes：寫入超過時先寫進剩下的部分，再回 ENOSPC（寫到一半失敗）。
    pub append_budget: Mutex<Option<usize>>,
    /// 每次 `append` 前等待的時間（慢磁碟）。
    pub append_delay: Mutex<Duration>,
    /// 每次 `read_at` 都以此錯誤失敗。
    pub read_error: Mutex<Option<PalError>>,
    /// 接下來這麼多次 `remove` 以 sharing violation 失敗。
    pub remove_failures: AtomicUsize,
    /// 模擬 Windows：寫入 handle 開著時刪除失敗。
    pub windows_semantics: std::sync::atomic::AtomicBool,
    /// 寫入閘門：關閉時 `append` 等到開啟（測試以此卡住寫入執行緒）。
    gate_closed: Mutex<bool>,
    gate_cv: Condvar,
    /// 進入 `append`（含等待閘門中）的次數。
    pub appends_entered: AtomicUsize,
    pub creates: AtomicUsize,
    pub appends: AtomicUsize,
    pub reads: AtomicUsize,
    pub removes: AtomicUsize,
    /// 刪除時仍有寫入 handle 開著的次數（windows_semantics 下即失敗次數）。
    pub removes_while_open: AtomicUsize,
    open_writers: Mutex<HashMap<String, usize>>,
}

impl FaultPlan {
    pub fn new() -> Arc<FaultPlan> {
        Arc::new(FaultPlan::default())
    }

    /// `[Errno 28] No space left on device`。
    pub fn enospc() -> PalError {
        PalError::new(
            PalErrorKind::Io,
            Some(28),
            None,
            "No space left on device",
            "[Errno 28] No space left on device",
        )
    }

    /// `[Errno 13] Permission denied`。
    pub fn eacces() -> PalError {
        PalError::new(
            PalErrorKind::PermissionDenied,
            Some(13),
            None,
            "Permission denied",
            "[Errno 13] Permission denied",
        )
    }

    /// `[Errno 5] Input/output error`。
    pub fn eio() -> PalError {
        PalError::new(PalErrorKind::Io, Some(5), None, "Input/output error", "[Errno 5] Input/output error")
    }

    /// `[WinError 32]`：另一個程序正在使用檔案。
    pub fn sharing_violation() -> PalError {
        PalError::new(
            PalErrorKind::Busy,
            Some(13),
            Some(32),
            "The process cannot access the file because it is being used by another process.",
            "[WinError 32] The process cannot access the file because it is being used by another process",
        )
    }

    pub fn close_gate(&self) {
        *self.gate_closed.lock().unwrap() = true;
    }

    pub fn open_gate(&self) {
        *self.gate_closed.lock().unwrap() = false;
        self.gate_cv.notify_all();
    }

    fn enter_append(&self) {
        let mut closed = self.gate_closed.lock().unwrap();
        self.appends_entered.fetch_add(1, Ordering::SeqCst);
        self.gate_cv.notify_all();
        while *closed {
            closed = self.gate_cv.wait(closed).unwrap();
        }
    }

    /// 以 Condvar 等待 `appends_entered` 達到 `target`（不依賴固定 sleep 輪詢）。
    pub fn wait_appends_entered(&self, target: usize, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut guard = self.gate_closed.lock().unwrap();
        while self.appends_entered.load(Ordering::SeqCst) < target {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            guard = self.gate_cv.wait_timeout(guard, deadline - now).unwrap().0;
        }
        true
    }

    /// 目前開著的寫入 handle 數。
    pub fn open_writer_count(&self) -> usize {
        self.open_writers.lock().unwrap().values().sum()
    }
}

/// 包住 `inner` 的 `SpoolFs`。
pub struct FaultSpoolFs {
    inner: Arc<dyn SpoolFs>,
    plan: Arc<FaultPlan>,
}

impl FaultSpoolFs {
    pub fn new(inner: Arc<dyn SpoolFs>, plan: Arc<FaultPlan>) -> Arc<FaultSpoolFs> {
        Arc::new(FaultSpoolFs { inner, plan })
    }
}

impl SpoolFs for FaultSpoolFs {
    fn open_dir(&self, dir: &Path) -> Result<Box<dyn SpoolDir>, SpoolOpenError> {
        let inner = self.inner.open_dir(dir)?;
        Ok(Box::new(FaultDir {
            inner,
            plan: self.plan.clone(),
        }))
    }
}

struct FaultDir {
    inner: Box<dyn SpoolDir>,
    plan: Arc<FaultPlan>,
}

struct FaultWrite {
    inner: Box<dyn SpoolWrite>,
    plan: Arc<FaultPlan>,
    name: String,
}

impl Drop for FaultWrite {
    fn drop(&mut self) {
        let mut open = self.plan.open_writers.lock().unwrap();
        if let Some(n) = open.get_mut(&self.name) {
            *n -= 1;
            if *n == 0 {
                open.remove(&self.name);
            }
        }
    }
}

impl SpoolWrite for FaultWrite {
    fn append(&mut self, data: &[u8]) -> PalResult<()> {
        self.plan.enter_append();
        let delay = *self.plan.append_delay.lock().unwrap();
        if !delay.is_zero() {
            std::thread::sleep(delay);
        }
        self.plan.appends.fetch_add(1, Ordering::SeqCst);
        let mut budget = self.plan.append_budget.lock().unwrap();
        if let Some(left) = budget.as_mut() {
            if data.len() > *left {
                let part = *left;
                *left = 0;
                drop(budget);
                if part > 0 {
                    self.inner.append(&data[..part])?;
                }
                return Err(FaultPlan::enospc());
            }
            *left -= data.len();
        }
        drop(budget);
        self.inner.append(data)
    }
}

impl SpoolDir for FaultDir {
    fn path(&self) -> &Path {
        self.inner.path()
    }

    fn create(&self, name: &str) -> PalResult<Box<dyn SpoolWrite>> {
        self.plan.creates.fetch_add(1, Ordering::SeqCst);
        if let Some(e) = self.plan.create_error.lock().unwrap().clone() {
            return Err(e);
        }
        let inner = self.inner.create(name)?;
        *self
            .plan
            .open_writers
            .lock()
            .unwrap()
            .entry(name.to_string())
            .or_default() += 1;
        Ok(Box::new(FaultWrite {
            inner,
            plan: self.plan.clone(),
            name: name.to_string(),
        }))
    }

    fn read_at(&self, name: &str, offset: u64, len: usize) -> PalResult<Vec<u8>> {
        self.plan.reads.fetch_add(1, Ordering::SeqCst);
        if let Some(e) = self.plan.read_error.lock().unwrap().clone() {
            return Err(e);
        }
        self.inner.read_at(name, offset, len)
    }

    fn remove(&self, name: &str) -> PalResult<()> {
        self.plan.removes.fetch_add(1, Ordering::SeqCst);
        if self.plan.open_writers.lock().unwrap().contains_key(name) {
            self.plan.removes_while_open.fetch_add(1, Ordering::SeqCst);
            if self.plan.windows_semantics.load(Ordering::SeqCst) {
                return Err(FaultPlan::sharing_violation());
            }
        }
        if self
            .plan
            .remove_failures
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(FaultPlan::sharing_violation());
        }
        self.inner.remove(name)
    }

    fn list_owned_files(&self) -> PalResult<Vec<String>> {
        self.inner.list_owned_files()
    }

    fn release(&self) {
        self.inner.release()
    }
}

/// 只供測試：路徑本身（不跟隨符號連結）的權限位元；非 POSIX 平台回 `None`。
pub fn mode_bits(path: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::symlink_metadata(path)
            .ok()
            .map(|m| m.permissions().mode() & 0o7777)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}
