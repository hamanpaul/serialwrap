//! background capture 與大量命令輸出的落地檔目錄（0.5.3 D2，計畫 P5）。
//!
//! daemon 在 state 目錄下的專用子目錄寫入自己的落地檔，記憶體只留索引與尾段（sw-core `spool`）。本模組只放平台相關的
//! 檔案操作；檔名規則、何時寫、何時刪由 sw-core 決定。
//!
//! 規則（D2 P1／P5）：
//! - 目錄權限 0700、檔案 0600（POSIX）。目錄已存在而權限不同時收緊為 0700；目錄是符號連結、不是目錄或擁有者不是本人
//!   時拒絕使用（呼叫端退回記憶體）。
//! - 目錄內的 `lock` 檔以非阻塞獨占鎖保護：只有取得鎖的 daemon 可以在這個目錄建立或刪除檔案。沒搶到鎖的一方不碰目錄
//!   內任何檔案。
//! - 建立檔案一律「必須不存在」且不跟隨符號連結；讀取與刪除同樣不跟隨符號連結，只處理本人擁有的一般檔案。
//! - POSIX 以開啟的目錄 fd 為基準（`openat`／`unlinkat`／`fstatat`），目錄開啟後即使路徑被換成符號連結也不受影響。
//! - Windows 沒有 POSIX 權限位元與擁有者檢查（目錄位於使用者自己的 `%LOCALAPPDATA%`），以「不是 reparse point 的
//!   一般檔案／目錄」代替符號連結檢查。刪除前一律先關掉寫入 handle（由 sw-core 的寫入執行緒保證），不依賴
//!   「檔案開著時刪除」；檔名不重複使用，所以刪除後名稱暫時保留（delete pending）也不影響之後建立新檔。

use std::path::{Path, PathBuf};

use crate::fs_ops::FileLockGuard;
use crate::traits::{PalError, PalErrorKind, PalResult};

#[cfg(feature = "test-fakes")]
pub mod fault;
#[cfg(unix)]
mod posix;
#[cfg(windows)]
mod windows;

/// 專用目錄內的鎖檔名（不符合 sw-core 落地檔的命名規則，清理時不會被刪）。
pub const LOCK_FILE_NAME: &str = "lock";

/// `SpoolFs::open_dir` 失敗的原因。
#[derive(Debug, Clone, PartialEq)]
pub enum SpoolOpenError {
    /// 另一個 daemon 持有這個目錄的鎖。
    Locked,
    /// 目錄不安全或不可用（符號連結、不是目錄、擁有者不是本人、鎖檔不是一般檔案）。
    Rejected(String),
    /// 其他 I/O 錯誤。
    Io(PalError),
}

impl std::fmt::Display for SpoolOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SpoolOpenError::Locked => f.write_str("另一個 daemon 正在使用這個目錄"),
            SpoolOpenError::Rejected(reason) => f.write_str(reason),
            SpoolOpenError::Io(e) => f.write_str(&e.py_message),
        }
    }
}

/// 落地檔目錄的工廠。
pub trait SpoolFs: Send + Sync {
    /// 開啟（必要時建立）專用目錄並取得它的獨占鎖；回傳的物件存活期間持有鎖。
    fn open_dir(&self, dir: &Path) -> Result<Box<dyn SpoolDir>, SpoolOpenError>;
}

/// 已取得鎖的落地檔目錄。所有檔名都是目錄內的單一名稱（不含分隔符）。
pub trait SpoolDir: Send + Sync {
    /// 目錄路徑（訊息用）。
    fn path(&self) -> &Path;
    /// 新建檔案：名稱必須不存在、不跟隨符號連結、權限 0600。
    fn create(&self, name: &str) -> PalResult<Box<dyn SpoolWrite>>;
    /// 讀取 `[offset, offset + len)`；檔案較短或不是本人的一般檔案時為錯誤。
    fn read_at(&self, name: &str, offset: u64, len: usize) -> PalResult<Vec<u8>>;
    /// 刪除本人擁有的一般檔案；不存在視為成功；其他型別（符號連結、目錄）或他人的檔案不刪並回錯誤。
    fn remove(&self, name: &str) -> PalResult<()>;
    /// 目錄內本人擁有的一般檔案名稱（不跟隨符號連結；不含鎖檔）。
    fn list_owned_files(&self) -> PalResult<Vec<String>>;
    /// 交出目錄鎖（daemon 停止、清完檔案之後）。之後 `create`／`remove`／`list_owned_files` 一律回錯誤：目錄可能已
    /// 屬於另一個 daemon。冪等。
    fn release(&self);
}

/// 目錄鎖的持有狀態（POSIX 與 Windows 共用）：釋放後拒絕建立、刪除與列出。
/// 釋放當下仍在進行的那一次操作不在保證內（卡在慢磁碟上的建檔可能在釋放後才完成；留下的檔由下次啟動清掉）。
pub(crate) struct HeldLock(std::sync::Mutex<Option<FileLockGuard>>);

impl HeldLock {
    pub(crate) fn new(guard: FileLockGuard) -> HeldLock {
        HeldLock(std::sync::Mutex::new(Some(guard)))
    }

    /// 仍持有鎖時回 `Ok`。
    pub(crate) fn check(&self, dir: &Path) -> PalResult<()> {
        if self.0.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            return Ok(());
        }
        Err(PalError::plain(
            PalErrorKind::PermissionDenied,
            format!("已交出落地檔目錄的鎖：{}", dir.display()),
        ))
    }

    pub(crate) fn release(&self) {
        drop(self.0.lock().unwrap_or_else(|e| e.into_inner()).take());
    }
}

/// 落地檔的寫入端（append；不 fsync：daemon 啟動時會清掉前一次留下的檔案）。
pub trait SpoolWrite: Send {
    fn append(&mut self, data: &[u8]) -> PalResult<()>;
}

/// 本平台的實作。
pub fn native() -> std::sync::Arc<dyn SpoolFs> {
    #[cfg(unix)]
    {
        std::sync::Arc::new(posix::PosixSpoolFs)
    }
    #[cfg(windows)]
    {
        std::sync::Arc::new(windows::WindowsSpoolFs)
    }
    #[cfg(not(any(unix, windows)))]
    {
        std::sync::Arc::new(Unsupported)
    }
}

#[cfg(not(any(unix, windows)))]
struct Unsupported;

#[cfg(not(any(unix, windows)))]
impl SpoolFs for Unsupported {
    fn open_dir(&self, _dir: &Path) -> Result<Box<dyn SpoolDir>, SpoolOpenError> {
        Err(SpoolOpenError::Rejected("本平台不支援落地檔".into()))
    }
}

/// 把 malloc 已釋放、整頁空著的記憶體還給系統（glibc 的 `malloc_trim(0)`，涵蓋所有 arena；其他平台不做事）。
/// 落地檔寫入執行緒在佇列清空、且這段期間搬到檔案的內容夠多時呼叫：內容搬到檔案後釋放的記憶體，glibc 通常
/// 留在 arena 內，匿名記憶體不會下降。
pub fn release_free_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim 沒有前置條件；只把空著的頁還給系統，不影響仍在使用的配置。
    unsafe {
        libc::malloc_trim(0);
    }
}

/// 檔名只能是單一名稱：不得為空、`.`、`..`，不得含路徑分隔符或 NUL。
pub(crate) fn check_name(name: &str) -> PalResult<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains(['/', '\\', '\0', ':'])
    {
        return Err(PalError::plain(
            PalErrorKind::InvalidInput,
            format!("不合法的落地檔名：{name:?}"),
        ));
    }
    Ok(())
}

/// 讀到的長度不足（檔案被截短）。
pub(crate) fn short_read(path: &Path, want: usize) -> PalError {
    PalError::plain(
        PalErrorKind::Eof,
        format!("落地檔內容不足：{}（需要 {want} bytes）", path.display()),
    )
}

/// 不是本人擁有的一般檔案。
pub(crate) fn not_owned_regular(path: &Path) -> PalError {
    PalError::plain(
        PalErrorKind::PermissionDenied,
        format!("不是本人擁有的一般檔案：{}", path.display()),
    )
}

pub(crate) fn join(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}
