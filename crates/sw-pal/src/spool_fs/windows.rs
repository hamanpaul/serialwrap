//! Windows 落地檔目錄：以「不是 reparse point 的一般檔案／目錄」代替符號連結檢查；鎖用 `LockFileEx`。
//!
//! Windows 沒有 POSIX 權限位元；目錄位於使用者自己的 `%LOCALAPPDATA%`，沿用其 ACL。刪除前由 sw-core 的寫入執行緒
//! 先關掉自己的寫入 handle；讀取端每次開檔讀完即關。std 開檔預設允許共用刪除，刪除時若仍有讀取 handle，名稱會保留到
//! handle 關閉（delete pending），sw-core 的檔名不重複使用，所以不影響之後建立新檔。

use std::fs::{File, OpenOptions};
use std::os::windows::fs::{FileExt, MetadataExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{GetLastError, HANDLE};
use windows_sys::Win32::Storage::FileSystem::{
    LockFileEx, FILE_ATTRIBUTE_REPARSE_POINT, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
};
use windows_sys::Win32::System::IO::OVERLAPPED;

use super::{check_name, join, not_owned_regular, short_read, HeldLock, SpoolDir, SpoolFs, SpoolOpenError, SpoolWrite, LOCK_FILE_NAME};
use crate::fs_ops::{map_file_error, FileLockGuard};
use crate::traits::{windows_win32_error, PalResult};

/// `ERROR_LOCK_VIOLATION`：另一個 handle 已持有鎖範圍。
const ERROR_LOCK_VIOLATION: u32 = 33;

pub(crate) struct WindowsSpoolFs;

struct WindowsSpoolDir {
    path: PathBuf,
    lock: HeldLock,
}

struct WindowsSpoolWrite(File);

impl SpoolWrite for WindowsSpoolWrite {
    fn append(&mut self, data: &[u8]) -> PalResult<()> {
        use std::io::Write;
        self.0.write_all(data).map_err(map_file_error)
    }
}

fn is_reparse(md: &std::fs::Metadata) -> bool {
    md.file_type().is_symlink() || md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// 本身是一般檔案（不跟隨 reparse point）。
fn plain_file(path: &Path) -> std::io::Result<bool> {
    let md = std::fs::symlink_metadata(path)?;
    Ok(md.is_file() && !is_reparse(&md))
}

impl SpoolFs for WindowsSpoolFs {
    fn open_dir(&self, dir: &Path) -> Result<Box<dyn SpoolDir>, SpoolOpenError> {
        match std::fs::create_dir(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(SpoolOpenError::Io(map_file_error(e))),
        }
        let md = std::fs::symlink_metadata(dir).map_err(|e| SpoolOpenError::Io(map_file_error(e)))?;
        if is_reparse(&md) || !md.is_dir() {
            return Err(SpoolOpenError::Rejected(format!(
                "{} 是 reparse point 或不是目錄",
                dir.display()
            )));
        }
        let lock_path = join(dir, LOCK_FILE_NAME);
        match plain_file(&lock_path) {
            Ok(true) => {}
            Ok(false) => {
                return Err(SpoolOpenError::Rejected(format!(
                    "{} 不是一般檔案",
                    lock_path.display()
                )))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(SpoolOpenError::Io(map_file_error(e))),
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| SpoolOpenError::Io(map_file_error(e)))?;
        let mut overlapped = OVERLAPPED::default();
        // SAFETY: OVERLAPPED 與 handle 在同步取鎖期間有效；鎖定 offset 0 的 1 byte。
        let locked = unsafe {
            LockFileEx(
                file.as_raw_handle() as HANDLE,
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut overlapped,
            )
        };
        if locked == 0 {
            // SAFETY: 緊接在失敗的 API 呼叫之後讀取。
            let code = unsafe { GetLastError() };
            return Err(if code == ERROR_LOCK_VIOLATION {
                SpoolOpenError::Locked
            } else {
                SpoolOpenError::Io(windows_win32_error(code))
            });
        }
        Ok(Box::new(WindowsSpoolDir {
            path: dir.to_path_buf(),
            lock: HeldLock::new(FileLockGuard::from_file(file)),
        }))
    }
}

impl SpoolDir for WindowsSpoolDir {
    fn path(&self) -> &Path {
        &self.path
    }

    fn release(&self) {
        self.lock.release();
    }

    fn create(&self, name: &str) -> PalResult<Box<dyn SpoolWrite>> {
        self.lock.check(&self.path)?;
        check_name(name)?;
        // CREATE_NEW：名稱已存在（含 reparse point 與 delete pending）一律失敗。
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(join(&self.path, name))
            .map_err(map_file_error)?;
        Ok(Box::new(WindowsSpoolWrite(file)))
    }

    fn read_at(&self, name: &str, offset: u64, len: usize) -> PalResult<Vec<u8>> {
        check_name(name)?;
        let path = join(&self.path, name);
        if !plain_file(&path).map_err(map_file_error)? {
            return Err(not_owned_regular(&path));
        }
        let file = File::open(&path).map_err(map_file_error)?;
        let mut buf = vec![0u8; len];
        let mut got = 0;
        while got < len {
            match file.seek_read(&mut buf[got..], offset + got as u64) {
                Ok(0) => return Err(short_read(&path, len)),
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(map_file_error(e)),
            }
        }
        Ok(buf)
    }

    fn remove(&self, name: &str) -> PalResult<()> {
        self.lock.check(&self.path)?;
        check_name(name)?;
        let path = join(&self.path, name);
        match plain_file(&path) {
            Ok(true) => {}
            Ok(false) => return Err(not_owned_regular(&path)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(map_file_error(e)),
        }
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(map_file_error(e)),
        }
    }

    fn list_owned_files(&self) -> PalResult<Vec<String>> {
        self.lock.check(&self.path)?;
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&self.path).map_err(map_file_error)? {
            let entry = entry.map_err(map_file_error)?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name == LOCK_FILE_NAME {
                continue;
            }
            // DirEntry::metadata 在 Windows 不跟隨 reparse point。
            match entry.metadata() {
                Ok(md) if md.is_file() && !is_reparse(&md) => names.push(name),
                _ => {}
            }
        }
        Ok(names)
    }
}
