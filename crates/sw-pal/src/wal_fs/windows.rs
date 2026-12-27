//! Windows WAL share-delete handle、FileIdInfo 與 DeletePending 查詢。

use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS,
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FileIdInfo, FileStandardInfo, FlushFileBuffers, GetFileAttributesW,
    GetFileInformationByHandleEx, MoveFileExW, ReadFile, SetFilePointerEx, WriteFile,
    FILE_ADD_FILE, FILE_APPEND_DATA, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_BEGIN,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_INFO, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_STANDARD_INFO, OPEN_ALWAYS, OPEN_EXISTING,
};

use crate::traits::{
    windows_crt_errno, windows_crt_error, windows_win32_error, PalError, PalErrorKind, PalResult,
};
use crate::wal_fs::{FileIdentity, WalFile, WalFs, WalOpened, WalReadFile, WalWriteError};

/// Windows WAL 檔案系統。
pub struct WindowsWalFs;

struct WindowsWalFile {
    handle: Option<HANDLE>,
}

// 安全性：此 handle 由 WalFile 唯一持有；trait 只要求移轉執行緒，不允許並行存取。
unsafe impl Send for WindowsWalFile {}

impl WindowsWalFile {
    fn handle(&self) -> HANDLE {
        self.handle.expect("WAL handle 尚未關閉")
    }
}

impl WalFile for WindowsWalFile {
    fn write_all_flush(&mut self, bytes: &[u8]) -> Result<(), WalWriteError> {
        let handle = self.handle();
        let mut sent = 0;
        while sent < bytes.len() {
            let count = (bytes.len() - sent).min(u32::MAX as usize) as u32;
            let mut written = 0u32;
            // 安全性：handle 有效，切片涵蓋 count bytes，written 指向可寫入的 u32。
            let ok = unsafe {
                WriteFile(
                    handle,
                    bytes[sent..].as_ptr(),
                    count,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(WalWriteError {
                    sent,
                    error: last_write_error(),
                });
            }
            if written == 0 {
                return Err(WalWriteError {
                    sent,
                    error: windows_crt_error(5),
                });
            }
            sent += written as usize;
        }
        Ok(())
    }

    fn sync(&mut self) -> PalResult<()> {
        // 安全性：handle 由此 WalFile 持有，FlushFileBuffers 同步呼叫且不保留指標。
        if unsafe { FlushFileBuffers(self.handle()) } == 0 {
            Err(last_error())
        } else {
            Ok(())
        }
    }

    fn identity(&self) -> PalResult<FileIdentity> {
        file_identity(self.handle())
    }

    fn unlinked(&self) -> PalResult<bool> {
        Ok(standard_info(self.handle())?.DeletePending)
    }

    fn close(mut self: Box<Self>) -> PalResult<()> {
        let Some(handle) = self.handle.take() else {
            return Ok(());
        };
        // 安全性：take 後唯一所有權移交給 CloseHandle，Drop 不會再次關閉。
        if unsafe { CloseHandle(handle) } == 0 {
            Err(last_error())
        } else {
            Ok(())
        }
    }
}

impl Drop for WindowsWalFile {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            // 安全性：Drop 只關閉仍由此結構持有的 handle，且 take 保證只關閉一次。
            unsafe { CloseHandle(handle) };
        }
    }
}

/// 唯讀 handle（issue 272）。以 `std::fs::File::open` 開檔：`GENERIC_READ`、分享讀／寫／刪除（與 `read_all`
/// 使用的 `fs::read` 相同），常駐寫入 handle、輪替改名與外部刪檔都不受影響；讀取以 `ReadFile` 加 OVERLAPPED
/// 位移（`seek_read`），每次呼叫都帶明確位移，不依賴共用的檔案指標。
struct WindowsWalReadFile {
    file: fs::File,
}

impl WalReadFile for WindowsWalReadFile {
    fn identity(&self) -> PalResult<FileIdentity> {
        use std::os::windows::io::AsRawHandle;
        file_identity(self.file.as_raw_handle() as HANDLE)
    }

    fn len(&self) -> PalResult<u64> {
        Ok(self.file.metadata().map_err(file_error)?.len())
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> PalResult<usize> {
        use std::os::windows::fs::FileExt;
        loop {
            match self.file.seek_read(buf, offset) {
                Ok(count) => return Ok(count),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(file_error(error)),
            }
        }
    }
}

impl WalFs for WindowsWalFs {
    fn open_append(&self, path: &Path) -> PalResult<Box<dyn WalFile>> {
        Ok(self.open_append_private(path)?.file)
    }

    /// issue 444（BC-49，只有兩級）：
    /// 1. 與 log 檔共用 `fs_ops::windows::open_private_file`——能收緊的權限開檔、建檔當下即帶受保護的擁有者限定 DACL、
    ///    不跟隨符號連結、既有檔於同一 handle 上就地收緊；收緊失敗不阻擋記錄，原因經 `tighten_error` 回報。
    /// 2. 開檔被拒絕（例如沒有 `WRITE_DAC`）時，改用 0.5.2 原本的開檔參數照常寫入，並把該拒絕記為收緊失敗。
    fn open_append_private(&self, path: &Path) -> PalResult<WalOpened> {
        open_append_private_with(path, crate::fs_ops::windows::apply_owner_dacl_to_handle)
    }

    fn path_identity(&self, path: &Path) -> PalResult<Option<FileIdentity>> {
        let path = wide_path(path)?;
        // 安全性：路徑 NUL 結尾且呼叫期間有效；查詢 handle 由本函式唯一關閉。
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            let code = unsafe { GetLastError() };
            return match code {
                ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(None),
                ERROR_ACCESS_DENIED => Ok(Some(FileIdentity(0, 0))),
                _ => Err(wal_win32_error(code)),
            };
        }
        let identity = file_identity(handle);
        // 安全性：此函式擁有成功開啟的查詢 handle。
        unsafe { CloseHandle(handle) };
        identity.map(Some)
    }

    fn size(&self, path: &Path) -> PalResult<Option<u64>> {
        match fs::metadata(path) {
            Ok(metadata) => Ok(Some(metadata.len())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(file_error(error)),
        }
    }

    fn tail_needs_termination(&self, path: &Path) -> PalResult<bool> {
        let path = wide_path(path)?;
        // 安全性：路徑 NUL 結尾且呼叫期間有效；唯讀 handle 允許其他 WAL handle 讀、寫與刪除。
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(last_error());
        }
        let result = (|| {
            let size = standard_info(handle)?.EndOfFile;
            if size == 0 {
                return Ok(false);
            }
            // 安全性：handle 有效；偏移量取自剛查得的非零 EOF。
            if unsafe { SetFilePointerEx(handle, size - 1, std::ptr::null_mut(), FILE_BEGIN) } == 0
            {
                return Err(last_error());
            }
            let mut byte = [0u8; 1];
            let mut read = 0u32;
            // 安全性：byte 與 read 均為有效輸出緩衝區，handle 保持開啟。
            if unsafe {
                ReadFile(
                    handle,
                    byte.as_mut_ptr(),
                    1,
                    &mut read,
                    std::ptr::null_mut(),
                )
            } == 0
            {
                return Err(last_error());
            }
            Ok(read == 0 || byte[0] != b'\n')
        })();
        // 安全性：此函式擁有成功開啟的唯讀 handle。
        unsafe { CloseHandle(handle) };
        result
    }

    fn read_all(&self, path: &Path) -> PalResult<Option<Vec<u8>>> {
        match fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(file_error(error)),
        }
    }

    fn open_read(&self, path: &Path) -> PalResult<Option<Box<dyn WalReadFile>>> {
        // 與 `read_all` 的 `fs::read` 同一種開檔方式與錯誤對映：不存在 → `None`；classic DeletePending、
        // 目錄等 → `ERROR_ACCESS_DENIED` 經 `file_error` 轉成 CRT errno。
        match fs::File::open(path) {
            Ok(file) => Ok(Some(Box::new(WindowsWalReadFile { file }))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(file_error(error)),
        }
    }

    fn rename_noreplace_or_suffix(&self, from: &Path, base_to: &Path) -> PalResult<PathBuf> {
        let from = wide_path(from)?;
        for suffix in 0..1000 {
            let to = wide_path(&suffixed_path(base_to, suffix))?;
            // 安全性：兩個路徑均為 NUL 結尾 UTF-16；flags=0 不允許取代目的檔。
            if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } != 0 {
                return Ok(suffixed_path(base_to, suffix));
            }
            let code = unsafe { GetLastError() };
            if code == ERROR_ALREADY_EXISTS || code == ERROR_FILE_EXISTS {
                continue;
            }
            return Err(wal_win32_error(code));
        }
        Err(windows_win32_error(ERROR_ALREADY_EXISTS))
    }

    fn sync_dir(&self, _dir: &Path) -> PalResult<()> {
        Ok(())
    }

    fn ensure_dir(&self, dir: &Path) -> PalResult<()> {
        fs::create_dir_all(dir).map_err(file_error)
    }

    fn dir_writable(&self, dir: &Path) -> bool {
        let Ok(path) = wide_path(dir) else {
            return false;
        };
        // 安全性：路徑 NUL 結尾且呼叫期間有效；GetFileAttributesW 不保留指標。
        let attributes = unsafe { GetFileAttributesW(path.as_ptr()) };
        if attributes == u32::MAX || attributes & FILE_ATTRIBUTE_DIRECTORY == 0 {
            return false;
        }
        // 目錄屬性看不出 ACL：以「可新增檔案」的權限開目錄，不建立任何檔案。只有明確拒絕才算不可寫，其他錯誤仍由實際寫入判定。
        // 沒有這一步，要等第一筆 WAL 寫入失敗才知道，登入探測可能已送出（issue 269 原生實測）。
        // 安全性：路徑 NUL 結尾且呼叫期間有效；取得的 handle 立即關閉。
        unsafe {
            let handle = CreateFileW(path.as_ptr(), FILE_ADD_FILE, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, std::ptr::null_mut());
            if handle == INVALID_HANDLE_VALUE {
                return GetLastError() != ERROR_ACCESS_DENIED;
            }
            CloseHandle(handle);
        }
        true
    }
}

fn wide_path(path: &Path) -> PalResult<Vec<u16>> {
    let value: Vec<u16> = path.as_os_str().encode_wide().collect();
    if value.contains(&0) {
        return Err(PalError::invalid("path contains NUL"));
    }
    Ok(value.into_iter().chain(std::iter::once(0)).collect())
}

fn file_identity(handle: HANDLE) -> PalResult<FileIdentity> {
    let mut info = FILE_ID_INFO::default();
    // 安全性：輸出緩衝區大小符合 FILE_ID_INFO，handle 由呼叫端保持有效。
    if unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            (&mut info as *mut FILE_ID_INFO).cast(),
            std::mem::size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(last_error());
    }
    Ok(FileIdentity(
        info.VolumeSerialNumber as u128,
        u128::from_le_bytes(info.FileId.Identifier),
    ))
}

fn standard_info(handle: HANDLE) -> PalResult<FILE_STANDARD_INFO> {
    let mut info = FILE_STANDARD_INFO::default();
    // 安全性：輸出緩衝區大小符合 FILE_STANDARD_INFO，handle 由呼叫端保持有效。
    if unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileStandardInfo,
            (&mut info as *mut FILE_STANDARD_INFO).cast(),
            std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
        )
    } == 0
    {
        return Err(last_error());
    }
    Ok(info)
}

fn last_error() -> PalError {
    wal_win32_error(unsafe { GetLastError() })
}

fn last_write_error() -> PalError {
    write_error(unsafe { GetLastError() })
}

fn write_error(code: u32) -> PalError {
    windows_crt_error(windows_crt_errno(code))
}

#[cfg(test)]
impl WindowsWalFs {
    /// 測試用：以可注入的收緊動作執行 [`WalFs::open_append_private`] 的實作。
    pub(crate) fn open_append_private_with<F>(&self, path: &Path, tighten: F) -> PalResult<WalOpened>
    where
        F: FnOnce(HANDLE, &crate::fs_ops::windows::OwnerOnlyDacl, &Path) -> PalResult<()>,
    {
        open_append_private_with(path, tighten)
    }
}

/// [`WalFs::open_append_private`] 的實作；`tighten` 為實際收緊動作（測試可注入失敗）。
fn open_append_private_with<F>(path: &Path, tighten: F) -> PalResult<WalOpened>
where
    F: FnOnce(HANDLE, &crate::fs_ops::windows::OwnerOnlyDacl, &Path) -> PalResult<()>,
{
    use crate::fs_ops::windows::PrivateOpenError;
    use std::os::windows::io::IntoRawHandle;
    wide_path(path)?;
    let tighten_error = std::cell::Cell::new(None);
    let opened = crate::fs_ops::windows::open_private_file(path, |handle, dacl, p| {
        // 收緊失敗不得停止記錄：吞下錯誤、交由 `tighten_error` 回報。
        if let Err(error) = tighten(handle, dacl, p) {
            tighten_error.set(Some(error));
        }
        Ok(())
    });
    match opened {
        Ok((file, _size)) => Ok(WalOpened {
            file: Box::new(WindowsWalFile {
                handle: Some(file.into_raw_handle() as HANDLE),
            }),
            tighten_error: tighten_error.into_inner(),
        }),
        Err(PrivateOpenError::Os(code)) if code == ERROR_ACCESS_DENIED => {
            // 第二級：0.5.2 原本的開檔參數。
            let handle = open_append_legacy(path)?;
            Ok(WalOpened {
                file: Box::new(WindowsWalFile {
                    handle: Some(handle),
                }),
                tighten_error: Some(wal_win32_error(code)),
            })
        }
        Err(PrivateOpenError::Os(code)) => Err(wal_win32_error(code)),
        Err(PrivateOpenError::Other(error)) => Err(error),
    }
}

/// 0.5.2 的 WAL 開檔參數（不帶安全描述元、不收緊）。
fn open_append_legacy(path: &Path) -> PalResult<HANDLE> {
    let path = wide_path(path)?;
    // 安全性：路徑 NUL 結尾且呼叫期間有效；handle 成功後交由 WindowsWalFile 唯一持有。
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            FILE_APPEND_DATA | windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(last_error());
    }
    Ok(handle)
}

fn wal_win32_error(code: u32) -> PalError {
    let mut error = windows_win32_error(code);
    if code == ERROR_ACCESS_DENIED {
        error.kind = PalErrorKind::AccessDenied;
    }
    error
}

fn file_error(error: io::Error) -> PalError {
    let code = error.raw_os_error().unwrap_or(5) as u32;
    windows_crt_error(windows_crt_errno(code))
}

fn suffixed_path(base: &Path, suffix: usize) -> PathBuf {
    if suffix == 0 {
        return base.to_path_buf();
    }
    let mut value = base.as_os_str().to_os_string();
    value.push(format!(".{suffix}"));
    PathBuf::from(value)
}

#[cfg(test)]
mod tests {
    use super::write_error;

    #[test]
    fn write_error_uses_python_crt_errno_format() {
        let error = write_error(112);

        assert_eq!(error.os_code, Some(28));
        assert_eq!(error.py_message, "[Errno 28] No space left on device");
    }
}

#[cfg(test)]
mod coverage_v053 {
    use super::*;

    #[test]
    fn append_read_identity_rotate_and_delete_in_own_directory() {
        let root = tempfile::tempdir().unwrap();
        let fs = WindowsWalFs;
        let dir = root.path().join("nested");
        fs.ensure_dir(&dir).unwrap();
        assert!(fs.dir_writable(&dir));
        let path = dir.join("wal");
        assert_eq!(fs.size(&path).unwrap(), None);
        assert_eq!(fs.read_all(&path).unwrap(), None);
        assert!(fs.open_read(&path).unwrap().is_none());
        assert_eq!(fs.path_identity(&path).unwrap(), None);
        assert!(!fs.dir_writable(&path));
        let mut writer = fs.open_append(&path).unwrap();
        assert!(!fs.tail_needs_termination(&path).unwrap());
        writer.write_all_flush(b"first").unwrap();
        assert!(fs.tail_needs_termination(&path).unwrap());
        writer.write_all_flush(b"\nsecond\n").unwrap();
        writer.sync().unwrap();
        assert!(!fs.tail_needs_termination(&path).unwrap());
        assert_eq!(fs.size(&path).unwrap(), Some(13));
        assert!(!writer.unlinked().unwrap());
        let identity = writer.identity().unwrap();
        assert_eq!(fs.path_identity(&path).unwrap().as_ref(), Some(&identity));
        let reader = fs.open_read(&path).unwrap().unwrap();
        assert_eq!(reader.identity().unwrap(), identity);
        assert_eq!(reader.len().unwrap(), 13);
        let mut buf = [0u8; 6];
        assert_eq!(reader.read_at(6, &mut buf).unwrap(), 6);
        assert_eq!(&buf, b"second");
        assert_eq!(reader.read_at(100, &mut buf).unwrap(), 0);
        assert_eq!(fs.read_all(&path).unwrap().unwrap(), b"first\nsecond\n");
        writer.close().unwrap();
        drop(reader);
        let base = dir.join("rotated");
        std::fs::write(&base, b"keep").unwrap();
        let rotated = fs.rename_noreplace_or_suffix(&path, &base).unwrap();
        assert_ne!(rotated, base);
        assert_eq!(std::fs::read(&base).unwrap(), b"keep");
        assert_eq!(std::fs::read(&rotated).unwrap(), b"first\nsecond\n");
        assert_eq!(
            fs.path_identity(&rotated).unwrap().as_ref(),
            Some(&identity)
        );
        assert_eq!(fs.path_identity(&path).unwrap(), None);
        let mut writer = fs.open_append(&path).unwrap();
        writer.write_all_flush(b"new\n").unwrap();
        assert_ne!(writer.identity().unwrap(), identity);
        std::fs::remove_file(&path).unwrap();
        assert!(writer.unlinked().unwrap());
        writer.close().unwrap();
        fs.sync_dir(&dir).unwrap();
        assert!(fs.tail_needs_termination(&path).is_err());
        assert!(fs.rename_noreplace_or_suffix(&path, &base).is_err());
        for invalid in ["nul\0path"] {
            let error = wide_path(Path::new(invalid)).unwrap_err();
            assert_eq!(error.kind, PalErrorKind::InvalidInput);
            assert_eq!(error.py_message, "path contains NUL");
            assert!(!fs.dir_writable(Path::new(invalid)));
        }
    }

    #[test]
    fn legacy_append_close_and_readonly_handle_write_error() {
        use std::os::windows::io::IntoRawHandle;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("legacy");
        let handle = open_append_legacy(&path).unwrap();
        let mut writer = Box::new(WindowsWalFile {
            handle: Some(handle),
        });
        writer.write_all_flush(b"legacy").unwrap();
        writer.sync().unwrap();
        writer.close().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"legacy");
        let handle = std::fs::File::open(&path).unwrap().into_raw_handle() as HANDLE;
        let mut readonly = Box::new(WindowsWalFile {
            handle: Some(handle),
        });
        let error = readonly.write_all_flush(b"forbidden").unwrap_err();
        assert_eq!(error.sent, 0);
        assert_eq!(error.error.os_code, Some(13));
        assert_eq!(error.error.py_message, "[Errno 13] Permission denied");
        readonly.close().unwrap();
        Box::new(WindowsWalFile { handle: None }).close().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"legacy");
        assert!(WindowsWalFs.read_all(root.path()).is_err());
        assert!(WindowsWalFs.open_read(root.path()).is_err());
        assert_eq!(wal_win32_error(5).kind, PalErrorKind::AccessDenied);
        assert_eq!(wal_win32_error(2).kind, PalErrorKind::NotFound);
    }

    #[test]
    fn rotation_exhaustion_preserves_source_and_every_destination() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source.wal");
        let base = root.path().join("archive.wal");
        std::fs::write(&source, b"source bytes").unwrap();
        // 檔名由測試自己列出（本名、.1～.999），不借用產品的組名函式。
        let archives: Vec<_> = std::iter::once(base.clone())
            .chain((1..1000).map(|n| root.path().join(format!("archive.wal.{n}"))))
            .collect();
        for (n, path) in archives.iter().enumerate() {
            std::fs::write(path, n.to_string()).unwrap();
        }
        let error = WindowsWalFs.rename_noreplace_or_suffix(&source, &base).unwrap_err();
        assert_eq!(error.winerror, Some(ERROR_ALREADY_EXISTS as i32));
        assert_eq!(std::fs::read(&source).unwrap(), b"source bytes");
        for (n, path) in archives.iter().enumerate() {
            assert_eq!(std::fs::read_to_string(path).unwrap(), n.to_string());
        }
        assert!(!root.path().join("archive.wal.1000").exists());
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1001);
    }

    #[test]
    fn invalid_paths_and_handles_keep_error_provenance() {
        let bad = Path::new("invalid\0path");
        for error in [
            WindowsWalFs.path_identity(bad).unwrap_err(),
            WindowsWalFs.tail_needs_termination(bad).unwrap_err(),
            WindowsWalFs.rename_noreplace_or_suffix(bad, Path::new("unused")).unwrap_err(),
        ] {
            assert_eq!(error.kind, PalErrorKind::InvalidInput);
            assert_eq!(error.py_message, "path contains NUL");
        }
        let error = file_identity(std::ptr::null_mut()).unwrap_err();
        assert_eq!(error.winerror, Some(6));
        let error = standard_info(std::ptr::null_mut()).err().unwrap();
        assert_eq!(error.winerror, Some(6));
        let fallback = file_error(io::Error::other("no OS code"));
        assert_eq!(fallback.os_code, Some(13));
        assert_eq!(fallback.py_message, "[Errno 13] Permission denied");
    }
}
