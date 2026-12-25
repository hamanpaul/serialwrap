//! POSIX 落地檔目錄：以開啟的目錄 fd 為基準操作（`openat`／`unlinkat`／`fstatat`），不跟隨符號連結。

use std::ffi::{CStr, CString};
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, FileExt};
use std::path::{Path, PathBuf};

use super::{check_name, join, not_owned_regular, short_read, SpoolDir, SpoolFs, SpoolOpenError, SpoolWrite, LOCK_FILE_NAME};
use crate::fs_ops::{map_file_error, FileLockGuard};
use crate::traits::{PalError, PalErrorKind, PalResult};

pub(crate) struct PosixSpoolFs;

struct PosixSpoolDir {
    path: PathBuf,
    dir: OwnedFd,
    euid: libc::uid_t,
    _lock: FileLockGuard,
}

struct PosixSpoolWrite(File);

impl SpoolWrite for PosixSpoolWrite {
    fn append(&mut self, data: &[u8]) -> PalResult<()> {
        use std::io::Write;
        self.0.write_all(data).map_err(map_file_error)
    }
}

fn last_error() -> std::io::Error {
    std::io::Error::last_os_error()
}

fn cstr(name: &str) -> PalResult<CString> {
    CString::new(name).map_err(|_| PalError::plain(PalErrorKind::InvalidInput, "檔名含 NUL"))
}

fn fstat(fd: RawFd) -> std::io::Result<libc::stat> {
    // SAFETY: `st` 為 stat 結構的輸出緩衝；fd 由呼叫端持有。
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstat(fd, &mut st) != 0 {
            return Err(last_error());
        }
        Ok(st)
    }
}

fn fstatat_nofollow(dir: RawFd, name: &CStr) -> std::io::Result<libc::stat> {
    // SAFETY: 同上；AT_SYMLINK_NOFOLLOW 讓符號連結回報其本身。
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        if libc::fstatat(dir, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) != 0 {
            return Err(last_error());
        }
        Ok(st)
    }
}

fn is_regular(st: &libc::stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFREG
}

impl SpoolFs for PosixSpoolFs {
    fn open_dir(&self, dir: &Path) -> Result<Box<dyn SpoolDir>, SpoolOpenError> {
        match std::fs::DirBuilder::new().mode(0o700).create(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(SpoolOpenError::Io(map_file_error(e))),
        }
        let c = CString::new(dir.as_os_str().as_bytes())
            .map_err(|_| SpoolOpenError::Rejected("目錄路徑含 NUL".into()))?;
        // SAFETY: 以 NUL 結尾的路徑開啟目錄；O_NOFOLLOW 使最後一段是符號連結時失敗（ELOOP）。
        let raw = unsafe {
            libc::open(
                c.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            let e = last_error();
            return Err(match e.raw_os_error() {
                Some(libc::ELOOP) | Some(libc::ENOTDIR) => SpoolOpenError::Rejected(format!(
                    "{} 是符號連結或不是目錄",
                    dir.display()
                )),
                _ => SpoolOpenError::Io(map_file_error(e)),
            });
        }
        // SAFETY: `raw` 是剛開啟、尚無其他擁有者的 fd。
        let dir_fd = unsafe { OwnedFd::from_raw_fd(raw) };
        let st = fstat(dir_fd.as_raw_fd()).map_err(|e| SpoolOpenError::Io(map_file_error(e)))?;
        // SAFETY: geteuid 沒有前置條件。
        let euid = unsafe { libc::geteuid() };
        if st.st_uid != euid {
            return Err(SpoolOpenError::Rejected(format!(
                "{} 的擁有者不是本人（uid {}）",
                dir.display(),
                st.st_uid
            )));
        }
        if st.st_mode & 0o7777 != 0o700 {
            // SAFETY: 對自己擁有的目錄 fd 設定權限。
            if unsafe { libc::fchmod(dir_fd.as_raw_fd(), 0o700) } != 0 {
                return Err(SpoolOpenError::Io(map_file_error(last_error())));
            }
        }
        let lock_name = cstr(LOCK_FILE_NAME).map_err(SpoolOpenError::Io)?;
        // SAFETY: 以目錄 fd 為基準開啟鎖檔；O_NOFOLLOW 拒絕符號連結。
        let lock_raw = unsafe {
            libc::openat(
                dir_fd.as_raw_fd(),
                lock_name.as_ptr(),
                libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if lock_raw < 0 {
            let e = last_error();
            return Err(match e.raw_os_error() {
                Some(libc::ELOOP) => SpoolOpenError::Rejected(format!(
                    "{} 是符號連結",
                    join(dir, LOCK_FILE_NAME).display()
                )),
                _ => SpoolOpenError::Io(map_file_error(e)),
            });
        }
        // SAFETY: 剛開啟的 fd 交給 File 擁有。
        let lock_file = unsafe { File::from_raw_fd(lock_raw) };
        let lst = fstat(lock_file.as_raw_fd()).map_err(|e| SpoolOpenError::Io(map_file_error(e)))?;
        if !is_regular(&lst) || lst.st_uid != euid {
            return Err(SpoolOpenError::Rejected(format!(
                "{} 不是本人擁有的一般檔案",
                join(dir, LOCK_FILE_NAME).display()
            )));
        }
        // SAFETY: fd 由 lock_file 持有。
        if unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let e = last_error();
            return Err(match e.raw_os_error() {
                Some(code) if code == libc::EWOULDBLOCK || code == libc::EAGAIN => SpoolOpenError::Locked,
                _ => SpoolOpenError::Io(map_file_error(e)),
            });
        }
        Ok(Box::new(PosixSpoolDir {
            path: dir.to_path_buf(),
            dir: dir_fd,
            euid,
            _lock: FileLockGuard::from_file(lock_file),
        }))
    }
}

impl PosixSpoolDir {
    fn open_existing(&self, name: &str) -> PalResult<File> {
        check_name(name)?;
        let c = cstr(name)?;
        // SAFETY: 以目錄 fd 為基準唯讀開啟；O_NOFOLLOW 拒絕符號連結。
        let raw = unsafe {
            libc::openat(
                self.dir.as_raw_fd(),
                c.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            return Err(map_file_error(last_error()));
        }
        // SAFETY: 剛開啟的 fd 交給 File 擁有。
        let file = unsafe { File::from_raw_fd(raw) };
        let st = fstat(file.as_raw_fd()).map_err(map_file_error)?;
        if !is_regular(&st) || st.st_uid != self.euid {
            return Err(not_owned_regular(&join(&self.path, name)));
        }
        Ok(file)
    }
}

impl SpoolDir for PosixSpoolDir {
    fn path(&self) -> &Path {
        &self.path
    }

    fn create(&self, name: &str) -> PalResult<Box<dyn SpoolWrite>> {
        check_name(name)?;
        let c = cstr(name)?;
        // SAFETY: O_CREAT|O_EXCL|O_NOFOLLOW：名稱已存在（含符號連結）一律失敗，不會寫到別處。
        let raw = unsafe {
            libc::openat(
                self.dir.as_raw_fd(),
                c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if raw < 0 {
            return Err(map_file_error(last_error()));
        }
        // SAFETY: 剛開啟的 fd 交給 File 擁有。
        let file = unsafe { File::from_raw_fd(raw) };
        // umask 只會讓權限更窄；明確設為 0600，使檔案權限不受 umask 影響。
        // SAFETY: fd 由 file 持有。
        if unsafe { libc::fchmod(file.as_raw_fd(), 0o600) } != 0 {
            let e = map_file_error(last_error());
            drop(file);
            let _ = self.remove(name);
            return Err(e);
        }
        Ok(Box::new(PosixSpoolWrite(file)))
    }

    fn read_at(&self, name: &str, offset: u64, len: usize) -> PalResult<Vec<u8>> {
        let file = self.open_existing(name)?;
        let mut buf = vec![0u8; len];
        let mut got = 0;
        while got < len {
            match file.read_at(&mut buf[got..], offset + got as u64) {
                Ok(0) => return Err(short_read(&join(&self.path, name), len, got)),
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => return Err(map_file_error(e)),
            }
        }
        Ok(buf)
    }

    fn remove(&self, name: &str) -> PalResult<()> {
        check_name(name)?;
        let c = cstr(name)?;
        let st = match fstatat_nofollow(self.dir.as_raw_fd(), &c) {
            Ok(st) => st,
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => return Ok(()),
            Err(e) => return Err(map_file_error(e)),
        };
        if !is_regular(&st) || st.st_uid != self.euid {
            return Err(not_owned_regular(&join(&self.path, name)));
        }
        // SAFETY: 以目錄 fd 為基準刪除單一名稱（flags 0：不刪目錄）。
        if unsafe { libc::unlinkat(self.dir.as_raw_fd(), c.as_ptr(), 0) } != 0 {
            let e = last_error();
            if e.raw_os_error() == Some(libc::ENOENT) {
                return Ok(());
            }
            return Err(map_file_error(e));
        }
        Ok(())
    }

    fn list_owned_files(&self) -> PalResult<Vec<String>> {
        // fdopendir 會接管 fd：先 dup，避免關掉目錄 fd；dup 共用讀取位置，故先 rewinddir。
        // SAFETY: dup 目錄 fd；失敗回錯誤。
        let dup = unsafe { libc::fcntl(self.dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if dup < 0 {
            return Err(map_file_error(last_error()));
        }
        // SAFETY: dup 出來的 fd 交給 fdopendir；失敗時自行關閉。
        let dirp = unsafe { libc::fdopendir(dup) };
        if dirp.is_null() {
            let e = last_error();
            // SAFETY: fdopendir 失敗時 fd 仍由呼叫端擁有。
            unsafe { libc::close(dup) };
            return Err(map_file_error(e));
        }
        let mut names = Vec::new();
        // SAFETY: dirp 為有效的目錄串流，直到 closedir。
        unsafe { libc::rewinddir(dirp) };
        let result = loop {
            // SAFETY: 同上；readdir 回 NULL 表示結束或錯誤（以 errno 區分）。
            unsafe { *libc::__errno_location() = 0 };
            let ent = unsafe { libc::readdir(dirp) };
            if ent.is_null() {
                let errno = unsafe { *libc::__errno_location() };
                break if errno == 0 {
                    Ok(())
                } else {
                    Err(map_file_error(std::io::Error::from_raw_os_error(errno)))
                };
            }
            // SAFETY: d_name 為 NUL 結尾字串，於下一次 readdir 前有效。
            let name = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
            let bytes = name.to_bytes();
            if bytes == b"." || bytes == b".." || bytes == LOCK_FILE_NAME.as_bytes() {
                continue;
            }
            let Ok(text) = std::str::from_utf8(bytes) else {
                continue;
            };
            match fstatat_nofollow(self.dir.as_raw_fd(), name) {
                Ok(st) if is_regular(&st) && st.st_uid == self.euid => names.push(text.to_string()),
                _ => {}
            }
        };
        // SAFETY: 關閉目錄串流（連同 dup 出來的 fd）。
        unsafe { libc::closedir(dirp) };
        result.map(|()| names)
    }
}
