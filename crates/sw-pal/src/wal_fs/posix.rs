//! POSIX WAL 常駐 handle 與不覆蓋歸檔操作。

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::IntoRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use crate::traits::{posix_io_error, PalError, PalResult};
use crate::wal_fs::{FileIdentity, WalFile, WalFs, WalOpened, WalReadFile, WalWriteError};

/// POSIX WAL 檔案系統。
pub struct PosixWalFs;

/// 每寫出這麼多 bytes 主動啟動一次非同步回寫（Linux `sync_file_range(SYNC_FILE_RANGE_WRITE)`）。
///
/// rulings/p5.md OD-61 WSL2 實測：rotate 的 close(sync) 須 fsync 整個檔案的髒頁，Rust append 遠快於 Python，
/// 預填後立即輪替時幾乎整個 64 MiB 檔都未回寫，四流同時 fsync 約 855 ms（Python 108～132 ms）。啟動回寫只提早把
/// 已寫入的資料送往磁碟、不等待完成，WAL 的持久性語意（rotate 前 fsync、append 不 fsync）與 Python 相同。
const WRITEBACK_CHUNK_BYTES: u64 = 1 << 20;

struct PosixWalFile {
    file: Option<File>,
    /// 上次啟動回寫後新寫入、尚未啟動回寫的 bytes。
    unhinted_bytes: u64,
    /// 已啟動非同步回寫的次數（單元測試觀測用）。
    #[cfg_attr(not(test), allow(dead_code))]
    writeback_hints: u64,
}

impl PosixWalFile {
    fn new(file: File) -> Self {
        Self {
            file: Some(file),
            unhinted_bytes: 0,
            writeback_hints: 0,
        }
    }

    fn file(&self) -> &File {
        self.file.as_ref().expect("WAL handle 尚未關閉")
    }

    /// 已寫出 `count` bytes：累計達 `WRITEBACK_CHUNK_BYTES` 即啟動非同步回寫。失敗不影響寫入結果（只是提示）。
    fn note_written(&mut self, count: usize) {
        self.unhinted_bytes += count as u64;
        if self.unhinted_bytes < WRITEBACK_CHUNK_BYTES {
            return;
        }
        self.unhinted_bytes %= WRITEBACK_CHUNK_BYTES;
        self.writeback_hints += 1;
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            // 安全性：fd 為本結構持有的有效描述符；offset 0／nbytes 0 表示整個檔案，只啟動回寫、不等待。
            let _ = unsafe {
                libc::sync_file_range(self.file().as_raw_fd(), 0, 0, libc::SYNC_FILE_RANGE_WRITE)
            };
        }
    }
}

impl WalFile for PosixWalFile {
    fn write_all_flush(&mut self, bytes: &[u8]) -> Result<(), WalWriteError> {
        let mut sent = 0;
        while sent < bytes.len() {
            match self.file().write(&bytes[sent..]) {
                Ok(0) => {
                    return Err(WalWriteError {
                        sent,
                        error: PalError::from_errno(libc::EIO),
                    });
                }
                Ok(count) => {
                    sent += count;
                    self.note_written(count);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => {
                    return Err(WalWriteError {
                        sent,
                        error: posix_io_error(error),
                    });
                }
            }
        }
        Ok(())
    }

    fn sync(&mut self) -> PalResult<()> {
        self.file().sync_all().map_err(posix_io_error)
    }

    fn identity(&self) -> PalResult<FileIdentity> {
        let metadata = self.file().metadata().map_err(posix_io_error)?;
        Ok(FileIdentity(metadata.dev() as u128, metadata.ino() as u128))
    }

    fn unlinked(&self) -> PalResult<bool> {
        let metadata = self.file().metadata().map_err(posix_io_error)?;
        Ok(metadata.nlink() == 0)
    }

    fn close(mut self: Box<Self>) -> PalResult<()> {
        let file = self.file.take().expect("WAL handle 尚未關閉");
        let fd = file.into_raw_fd();
        // 安全性：into_raw_fd 已移交唯一 fd 所有權；close 只呼叫一次，避免 EINTR 後重試誤關重用的 fd。
        if unsafe { libc::close(fd) } == 0 {
            Ok(())
        } else {
            Err(posix_io_error(io::Error::last_os_error()))
        }
    }
}

/// 唯讀 handle（issue 272）：`pread` 不移動共用位置，同一 handle 可安全地依位移分塊讀取。
struct PosixWalReadFile {
    file: File,
}

impl WalReadFile for PosixWalReadFile {
    fn identity(&self) -> PalResult<FileIdentity> {
        let metadata = self.file.metadata().map_err(posix_io_error)?;
        Ok(FileIdentity(metadata.dev() as u128, metadata.ino() as u128))
    }

    fn len(&self) -> PalResult<u64> {
        Ok(self.file.metadata().map_err(posix_io_error)?.len())
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> PalResult<usize> {
        use std::os::unix::fs::FileExt;
        loop {
            match self.file.read_at(buf, offset) {
                Ok(count) => return Ok(count),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(posix_io_error(error)),
            }
        }
    }
}

impl WalFs for PosixWalFs {
    fn open_append(&self, path: &Path) -> PalResult<Box<dyn WalFile>> {
        Ok(self.open_append_private(path)?.file)
    }

    /// issue 444（BC-49）：新建檔以 `0600` 建立（`O_CREAT` 的 mode，建檔當下即私有，不受 umask 放寬）；既有檔於同一個
    /// fd 上就地收緊（內容與 inode 不變）；符號連結、FIFO、目錄等非一般檔案拒絕。與 log 檔共用 `fs_ops::posix`
    /// 的開檔。收緊失敗不阻擋記錄，原因經 `tighten_error` 交呼叫端告警。
    fn open_append_private(&self, path: &Path) -> PalResult<WalOpened> {
        open_append_private_with(path, crate::fs_ops::posix::tighten_private_fd)
    }

    fn path_identity(&self, path: &Path) -> PalResult<Option<FileIdentity>> {
        match fs::metadata(path) {
            Ok(metadata) => Ok(Some(FileIdentity(
                metadata.dev() as u128,
                metadata.ino() as u128,
            ))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(posix_io_error(error)),
        }
    }

    fn size(&self, path: &Path) -> PalResult<Option<u64>> {
        match fs::metadata(path) {
            Ok(metadata) => Ok(Some(metadata.len())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(posix_io_error(error)),
        }
    }

    fn tail_needs_termination(&self, path: &Path) -> PalResult<bool> {
        let mut file = File::open(path).map_err(posix_io_error)?;
        let size = file.metadata().map_err(posix_io_error)?.len();
        if size == 0 {
            return Ok(false);
        }
        file.seek(SeekFrom::End(-1)).map_err(posix_io_error)?;
        let mut byte = [0u8; 1];
        file.read_exact(&mut byte).map_err(posix_io_error)?;
        Ok(byte[0] != b'\n')
    }

    fn read_all(&self, path: &Path) -> PalResult<Option<Vec<u8>>> {
        match fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(posix_io_error(error)),
        }
    }

    fn open_read(&self, path: &Path) -> PalResult<Option<Box<dyn WalReadFile>>> {
        // 與 `fs::read` 相同的開檔方式（`O_RDONLY|O_CLOEXEC`），錯誤對映也與 `read_all` 一致。
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(posix_io_error(error)),
        };
        // `fs::read` 對目錄在 read 時回 EISDIR；此處在開檔時就回同一個錯誤，避免把目錄長度當成內容。
        if file.metadata().map_err(posix_io_error)?.is_dir() {
            return Err(posix_io_error(io::Error::from_raw_os_error(libc::EISDIR)));
        }
        Ok(Some(Box::new(PosixWalReadFile { file })))
    }

    fn rename_noreplace_or_suffix(&self, from: &Path, base_to: &Path) -> PalResult<PathBuf> {
        for suffix in 0..1000 {
            let to = suffixed_path(base_to, suffix);
            match rename_noreplace(from, &to) {
                Ok(()) => return Ok(to),
                Err(error) if error.raw_os_error() == Some(libc::EEXIST) => continue,
                Err(error) => return Err(posix_io_error(error)),
            }
        }
        Err(PalError::from_errno(libc::EEXIST))
    }

    fn sync_dir(&self, dir: &Path) -> PalResult<()> {
        OpenOptions::new()
            .read(true)
            .open(dir)
            .and_then(|file| file.sync_all())
            .map_err(posix_io_error)
    }

    fn ensure_dir(&self, dir: &Path) -> PalResult<()> {
        fs::create_dir_all(dir).map_err(posix_io_error)
    }

    fn dir_writable(&self, dir: &Path) -> bool {
        if !fs::metadata(dir).is_ok_and(|metadata| metadata.is_dir()) {
            return false;
        }
        let Ok(path) = path_cstring(dir) else {
            return false;
        };
        // 安全性：路徑 NUL 結尾且呼叫期間有效；access 不保留指標。
        unsafe { libc::access(path.as_ptr(), libc::W_OK | libc::X_OK) == 0 }
    }
}

/// [`WalFs::open_append_private`] 的實作；`base_tighten` 為實際收緊動作（測試可注入失敗）。
fn open_append_private_with<F>(path: &Path, base_tighten: F) -> PalResult<WalOpened>
where
    F: FnOnce(&File, u32) -> PalResult<()>,
{
    path_cstring(path)?;
    let tighten_error = std::cell::Cell::new(None);
    let (file, _size) = crate::fs_ops::posix::open_private_file(
        path,
        0o600,
        |file, requested| {
            // 收緊失敗不得停止記錄：吞下錯誤、交由 `tighten_error` 回報。
            if let Err(error) = base_tighten(file, requested) {
                tighten_error.set(Some(error));
            }
            Ok(())
        },
        |error, _| posix_io_error(error),
    )?;
    Ok(WalOpened {
        file: Box::new(PosixWalFile::new(file)),
        tighten_error: tighten_error.into_inner(),
    })
}

fn path_cstring(path: &Path) -> PalResult<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| PalError::invalid("path contains NUL"))
}

fn suffixed_path(base: &Path, suffix: usize) -> PathBuf {
    if suffix == 0 {
        return base.to_path_buf();
    }
    let mut value = base.as_os_str().to_os_string();
    value.push(format!(".{suffix}"));
    PathBuf::from(value)
}

fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    let from = CString::new(from.as_os_str().as_bytes())
        .map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    let to = CString::new(to.as_os_str().as_bytes())
        .map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
    rename_noreplace_with(&mut NativeRenameOps, &from, &to)
}

trait RenameOps {
    fn atomic_noreplace(&mut self, from: &std::ffi::CStr, to: &std::ffi::CStr) -> io::Result<()>;
    fn link(&mut self, from: &std::ffi::CStr, to: &std::ffi::CStr) -> io::Result<()>;
    fn unlink(&mut self, path: &std::ffi::CStr) -> io::Result<()>;
    fn destination_exists(&mut self, to: &std::ffi::CStr) -> bool;
    fn rename(&mut self, from: &std::ffi::CStr, to: &std::ffi::CStr) -> io::Result<()>;
    fn same_file(&mut self, from: &std::ffi::CStr, to: &std::ffi::CStr) -> bool;
}

struct NativeRenameOps;

impl RenameOps for NativeRenameOps {
    fn atomic_noreplace(&mut self, from: &std::ffi::CStr, to: &std::ffi::CStr) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            // 安全性：兩個 NUL 結尾路徑在 syscall 期間有效；AT_FDCWD 使用呼叫端目前目錄。
            if unsafe {
                libc::renameat2(
                    libc::AT_FDCWD,
                    from.as_ptr(),
                    libc::AT_FDCWD,
                    to.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            } == 0
            {
                return Ok(());
            }
            return Err(io::Error::last_os_error());
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (from, to);
            Err(io::Error::from_raw_os_error(libc::ENOSYS))
        }
    }

    fn link(&mut self, from: &std::ffi::CStr, to: &std::ffi::CStr) -> io::Result<()> {
        // 安全性：兩個 NUL 結尾路徑在呼叫期間有效；link 不會取代既有目的名稱。
        if unsafe { libc::link(from.as_ptr(), to.as_ptr()) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn unlink(&mut self, path: &std::ffi::CStr) -> io::Result<()> {
        // 安全性：路徑在 syscall 期間保持有效。
        if unsafe { libc::unlink(path.as_ptr()) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn destination_exists(&mut self, to: &std::ffi::CStr) -> bool {
        let path = Path::new(std::ffi::OsStr::from_bytes(to.to_bytes()));
        fs::symlink_metadata(path).is_ok()
    }

    fn rename(&mut self, from: &std::ffi::CStr, to: &std::ffi::CStr) -> io::Result<()> {
        // 安全性：路徑在 syscall 期間保持有效；此相容降級與 Python 基線一致。
        if unsafe { libc::rename(from.as_ptr(), to.as_ptr()) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn same_file(&mut self, from: &std::ffi::CStr, to: &std::ffi::CStr) -> bool {
        let source = fs::metadata(std::ffi::OsStr::from_bytes(from.to_bytes()));
        let destination = fs::metadata(std::ffi::OsStr::from_bytes(to.to_bytes()));
        match (source, destination) {
            (Ok(source), Ok(destination)) => {
                source.dev() == destination.dev() && source.ino() == destination.ino()
            }
            _ => false,
        }
    }
}

fn rename_noreplace_with(
    ops: &mut impl RenameOps,
    from: &std::ffi::CStr,
    to: &std::ffi::CStr,
) -> io::Result<()> {
    match ops.atomic_noreplace(from, to) {
        Ok(()) => return Ok(()),
        Err(error)
            if [
                Some(libc::EINVAL),
                Some(libc::ENOSYS),
                Some(libc::EOPNOTSUPP),
                Some(libc::ENOTSUP),
            ]
            .contains(&error.raw_os_error()) => {}
        Err(error) => return Err(error),
    }

    if let Err(error) = ops.link(from, to) {
        if error.raw_os_error() == Some(libc::EEXIST) {
            return Err(error);
        }
        if ops.destination_exists(to) {
            return Err(io::Error::from_raw_os_error(libc::EEXIST));
        }
        return ops.rename(from, to);
    }
    if let Err(error) = ops.unlink(from) {
        if ops.same_file(from, to) {
            // 安全性：只有目的名稱仍指向此操作建立的 inode 才回滾硬連結。
            let _ = ops.unlink(to);
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::{CStr, CString};
    use std::io;

    /// rulings/p5.md OD-61 WSL2 實測（rotate 停頓約 855 ms）：根因為 rotate 時 close(sync) 的 fsync 須寫出整個
    /// 檔案仍在 page cache 的髒頁（預填 60 MiB 後立即量測，Python 因 append 慢 47 倍而早已由背景回寫）。
    /// 寫入路徑須每 `WRITEBACK_CHUNK_BYTES` 主動啟動非同步回寫（不等待完成、不改持久性語意），使 rotate 的 fsync
    /// 只需寫出最後一段。以回寫啟動次數斷言（不依賴計時）。
    #[cfg(target_os = "linux")]
    #[test]
    fn writes_initiate_async_writeback_every_chunk() {
        use crate::wal_fs::WalFile;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("raw.wal.ndjson");
        let raw = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .open(&path)
            .unwrap();
        let mut file = super::PosixWalFile::new(raw);
        let chunk = vec![b'x'; 64 * 1024];
        let total = 3 * super::WRITEBACK_CHUNK_BYTES as usize + 1;
        let mut written = 0;
        while written < total {
            let n = chunk.len().min(total - written);
            file.write_all_flush(&chunk[..n]).unwrap();
            written += n;
        }
        assert_eq!(
            file.writeback_hints,
            3,
            "每寫滿 {} bytes 應啟動一次非同步回寫",
            super::WRITEBACK_CHUNK_BYTES
        );
        assert!(file.unhinted_bytes < super::WRITEBACK_CHUNK_BYTES);
        file.sync().unwrap();
    }

    use super::{rename_noreplace_with, RenameOps};

    struct FakeRenameOps {
        atomic: Result<(), i32>,
        link: Result<(), i32>,
        source_unlink: Result<(), i32>,
        destination_exists: bool,
        same_file: bool,
        calls: Vec<String>,
    }

    impl RenameOps for FakeRenameOps {
        fn atomic_noreplace(&mut self, _from: &CStr, _to: &CStr) -> io::Result<()> {
            self.calls.push("atomic".to_string());
            self.atomic.map_err(io::Error::from_raw_os_error)
        }

        fn link(&mut self, _from: &CStr, _to: &CStr) -> io::Result<()> {
            self.calls.push("link".to_string());
            self.link.map_err(io::Error::from_raw_os_error)
        }

        fn unlink(&mut self, _path: &CStr) -> io::Result<()> {
            if !self.calls.iter().any(|call| call == "unlink-source") {
                self.calls.push("unlink-source".to_string());
                self.source_unlink.map_err(io::Error::from_raw_os_error)
            } else {
                self.calls.push("rollback-destination".to_string());
                Ok(())
            }
        }

        fn destination_exists(&mut self, _to: &CStr) -> bool {
            self.calls.push("destination-exists".to_string());
            self.destination_exists
        }

        fn rename(&mut self, _from: &CStr, _to: &CStr) -> io::Result<()> {
            self.calls.push("rename".to_string());
            Ok(())
        }

        fn same_file(&mut self, _from: &CStr, _to: &CStr) -> bool {
            self.calls.push("same-file".to_string());
            self.same_file
        }
    }

    fn paths() -> (CString, CString) {
        (CString::new("from").unwrap(), CString::new("to").unwrap())
    }

    fn fallback_ops(link: Result<(), i32>) -> FakeRenameOps {
        FakeRenameOps {
            atomic: Err(libc::EINVAL),
            link,
            source_unlink: Ok(()),
            destination_exists: false,
            same_file: false,
            calls: Vec::new(),
        }
    }

    #[test]
    fn atomic_einval_falls_back_to_hard_link_then_unlink() {
        let (from, to) = paths();
        let mut ops = fallback_ops(Ok(()));

        rename_noreplace_with(&mut ops, &from, &to).unwrap();

        assert_eq!(ops.calls, ["atomic", "link", "unlink-source"]);
    }

    #[test]
    fn link_eperm_with_absent_destination_falls_back_to_rename() {
        let (from, to) = paths();
        let mut ops = fallback_ops(Err(libc::EPERM));

        rename_noreplace_with(&mut ops, &from, &to).unwrap();

        assert_eq!(
            ops.calls,
            ["atomic", "link", "destination-exists", "rename"]
        );
    }

    #[test]
    fn link_eperm_with_existing_destination_returns_exists_for_suffix() {
        let (from, to) = paths();
        let mut ops = fallback_ops(Err(libc::EPERM));
        ops.destination_exists = true;

        let error = rename_noreplace_with(&mut ops, &from, &to).unwrap_err();

        assert_eq!(error.raw_os_error(), Some(libc::EEXIST));
        assert_eq!(ops.calls, ["atomic", "link", "destination-exists"]);
    }

    #[test]
    fn source_unlink_failure_rolls_back_the_created_destination_link() {
        let (from, to) = paths();
        let mut ops = fallback_ops(Ok(()));
        ops.source_unlink = Err(libc::EACCES);
        ops.same_file = true;

        let error = rename_noreplace_with(&mut ops, &from, &to).unwrap_err();

        assert_eq!(error.raw_os_error(), Some(libc::EACCES));
        assert_eq!(
            ops.calls,
            [
                "atomic",
                "link",
                "unlink-source",
                "same-file",
                "rollback-destination"
            ]
        );
    }

    /// 切換 umask 的測試互斥（umask 為行程全域狀態）。
    static UMASK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn injected_failure() -> impl FnOnce(&std::fs::File, u32) -> Result<(), crate::traits::PalError> {
        |_, _| {
            Err(crate::traits::PalError::plain(
                crate::traits::PalErrorKind::PermissionDenied,
                "injected tighten failure",
            ))
        }
    }

    /// issue 444 V1：umask 000 且收緊步驟被注入為失敗時，新檔仍是 0600（證明「建檔當下」就是私有，不是先寬後緊）。
    #[test]
    fn v1_new_file_is_0600_at_creation_even_if_tighten_fails_under_umask_000() {
        use std::os::unix::fs::MetadataExt;
        let _guard = UMASK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("raw.wal.ndjson");
        // 安全性：umask 只影響本行程後續建檔；持有互斥並於呼叫後立即還原。
        let old = unsafe { libc::umask(0) };
        let opened = super::open_append_private_with(&path, injected_failure());
        unsafe { libc::umask(old) };
        let opened = opened.unwrap();
        assert!(opened.tighten_error.is_some(), "注入的收緊失敗必須回報");
        drop(opened);
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o7777, 0o600);
    }

    /// issue 444 V2：既有 0644 檔收緊失敗時照常寫入（內容不動、可附加），原因經 `tighten_error` 回報。
    #[test]
    fn v2_tighten_failure_on_existing_file_keeps_handle_writable() {
        use crate::wal_fs::WalFile;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("raw.wal.ndjson");
        std::fs::write(&path, b"old\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let opened = super::open_append_private_with(&path, injected_failure()).unwrap();
        let reason = opened.tighten_error.as_ref().expect("應回報收緊失敗");
        assert_eq!(reason.py_message, "injected tighten failure");
        let mut file = opened.file;
        file.write_all_flush(b"new\n").unwrap();
        file.close().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"old\nnew\n");
    }

    #[test]
    fn native_rename_ops_and_wal_fs_error_paths_work() {
        use super::{rename_noreplace_with, NativeRenameOps, PosixWalFs, RenameOps};
        use crate::traits::PalErrorKind;
        use crate::wal_fs::{WalFile, WalFs};
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        use std::path::Path;

        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.wal");
        let dst = dir.path().join("dst.wal");
        let other = dir.path().join("other.wal");
        std::fs::write(&src, b"payload").unwrap();
        std::fs::write(&other, b"other").unwrap();

        let c_src = CString::new(src.as_os_str().as_bytes()).unwrap();
        let c_dst = CString::new(dst.as_os_str().as_bytes()).unwrap();
        let c_other = CString::new(other.as_os_str().as_bytes()).unwrap();
        let c_missing = CString::new(dir.path().join("missing").as_os_str().as_bytes()).unwrap();

        // NativeRenameOps：link、same_file、destination_exists、unlink、rename 的成功與失敗。
        let mut ops = NativeRenameOps;
        assert!(!ops.destination_exists(&c_dst));
        assert!(!ops.same_file(&c_src, &c_other));
        assert!(!ops.same_file(&c_src, &c_missing));
        ops.link(&c_src, &c_dst).unwrap();
        assert!(ops.destination_exists(&c_dst));
        assert!(ops.same_file(&c_src, &c_dst));
        assert!(ops.link(&c_src, &c_dst).is_err());
        ops.unlink(&c_src).unwrap();
        assert!(ops.unlink(&c_src).is_err());
        ops.rename(&c_dst, &c_src).unwrap();
        assert!(ops.rename(&c_missing, &c_dst).is_err());

        // rename_noreplace_with：atomic_noreplace 回非降級錯誤（ENOENT）時直接傳回。
        struct EnoentOps;
        impl RenameOps for EnoentOps {
            fn atomic_noreplace(&mut self, _: &CStr, _: &CStr) -> io::Result<()> {
                Err(io::Error::from_raw_os_error(libc::ENOENT))
            }
            fn link(&mut self, _: &CStr, _: &CStr) -> io::Result<()> { unreachable!() }
            fn unlink(&mut self, _: &CStr) -> io::Result<()> { unreachable!() }
            fn destination_exists(&mut self, _: &CStr) -> bool { unreachable!() }
            fn rename(&mut self, _: &CStr, _: &CStr) -> io::Result<()> { unreachable!() }
            fn same_file(&mut self, _: &CStr, _: &CStr) -> bool { unreachable!() }
        }
        let err = rename_noreplace_with(&mut EnoentOps, &c_src, &c_dst).unwrap_err();
        assert_eq!(err.raw_os_error(), Some(libc::ENOENT));

        // PosixWalFs 錯誤分支：rename_noreplace_or_suffix 來源不存在、path_identity／size ENOTDIR、dir_writable 非目錄與 NUL。
        let wfs = PosixWalFs;
        assert_eq!(
            wfs.rename_noreplace_or_suffix(&dir.path().join("nope"), &dst)
                .unwrap_err()
                .kind,
            PalErrorKind::NotFound
        );
        assert!(wfs.path_identity(&src.join("child")).is_err());
        assert!(wfs.size(&src.join("child")).is_err());
        assert!(!wfs.dir_writable(&src));
        assert!(!wfs.dir_writable(Path::new(OsStr::from_bytes(b"/tmp/bad\0dir"))));

        // PosixWalFile::write_all_flush 寫入只讀 fd 失敗回 WalWriteError(sent=0, EBADF)。
        let ro = std::fs::File::open(&src).unwrap();
        let mut wf = Box::new(super::PosixWalFile::new(ro));
        let werr = wf.write_all_flush(b"fail").unwrap_err();
        assert_eq!(werr.sent, 0);
        assert_eq!(werr.error.os_code, Some(libc::EBADF));
        wf.close().unwrap();

        // PosixWalReadFile::read_at 對無效負位移回 EINVAL。
        let reader = wfs.open_read(&src).unwrap().unwrap();
        let mut buf = [0u8; 4];
        assert!(reader.read_at(u64::MAX, &mut buf).is_err());
    }
}
