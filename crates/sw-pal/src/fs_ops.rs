//! `FsOps: FsRead`：寫入面、目錄連結與跨行程檔案鎖（arch §4.1）。
//! 平台實作放在 `posix`／`windows` 子模組，依目標平台擇一編譯。
//!
//! 原生寫入面由 P4-T5 的 POSIX 與 Windows 後端提供；測試替身可覆寫所需方法。

/// Python 文字模式寫檔的換行（`open(..., "w")` 的 `newline=None` → `os.linesep`）：Windows `\r\n`、其餘 `\n`
/// （state.json 尾端換行，審查 F55）。
#[cfg(windows)]
pub const TEXT_NEWLINE: &[u8] = b"\r\n";
#[cfg(not(windows))]
pub const TEXT_NEWLINE: &[u8] = b"\n";
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use crate::traits::{FsRead, PalError, PalErrorKind, PalResult};
#[cfg(windows)]
use windows_sys::Win32::Foundation::HANDLE;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::UnlockFileEx;
#[cfg(windows)]
use windows_sys::Win32::System::IO::OVERLAPPED;

#[cfg(unix)]
pub mod posix;
#[cfg(windows)]
pub mod windows;

/// 將本機檔案讀寫錯誤轉成 Python 相容的 PAL 錯誤。
///
/// Windows 檔案 API 回報的 Win32 錯誤需先轉成 CRT errno，才能對齊 Python `open` 的 `OSError`。
pub fn map_file_error(error: std::io::Error) -> PalError {
    #[cfg(unix)]
    {
        match error.raw_os_error() {
            Some(code) => crate::traits::posix_errno(code),
            None => PalError::plain(PalErrorKind::Io, error.to_string()),
        }
    }
    #[cfg(windows)]
    {
        windows::file_error(error)
    }
    #[cfg(not(any(unix, windows)))]
    {
        PalError::plain(PalErrorKind::Io, error.to_string())
    }
}

/// 回傳供復原交易核對的檔案 metadata 指紋；只含 POSIX owner、group、mode 與時間欄位。
/// 非 POSIX 平台回傳 `None`，平台細節留在 PAL 邊界內。
pub fn file_metadata_fingerprint(path: &Path, include_ctime: bool) -> PalResult<Option<String>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(path).map_err(map_file_error)?;
        let base = format!(
            "uid={};gid={};mode={:04o};mtime={}.{}",
            metadata.uid(),
            metadata.gid(),
            metadata.mode() & 0o7777,
            metadata.mtime(),
            metadata.mtime_nsec(),
        );
        let fingerprint = if include_ctime {
            format!("{base};ctime={}.{}", metadata.ctime(), metadata.ctime_nsec())
        } else {
            base
        };
        Ok(Some(fingerprint))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, include_ctime);
        Ok(None)
    }
}

/// 將建立目錄錯誤轉成 Python `os.makedirs` 相容的 PAL 錯誤。
///
/// Windows `os.makedirs` 保留 Win32 錯誤碼（例如 `[WinError 183]`），與 `open` 的 CRT errno 不同。
pub fn map_mkdir_error(error: std::io::Error) -> PalError {
    #[cfg(windows)]
    {
        windows::win32_error(error)
    }
    #[cfg(not(windows))]
    {
        map_file_error(error)
    }
}

/// `symlink_or_copy_dir` 的結果（DF-16）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    /// 建立了目錄 symlink。
    Symlink,
    /// 權限不足（Windows 非開發者模式）而改為遞迴複製。
    Copied,
}

/// 跨行程檔案鎖守衛。持有鎖檔的 handle；drop 時明確解鎖，再關閉 handle。
///
/// 只有 `FsOps::file_lock_exclusive` 的實作（P4-T5 原生、P4-T1 測試替身）可建立；`from_file` 為其共用入口。
#[derive(Debug)]
pub struct FileLockGuard {
    file: Option<std::fs::File>,
}

impl FileLockGuard {
    /// 以已取得鎖的檔案 handle 建立守衛。
    pub fn from_file(file: std::fs::File) -> Self {
        Self { file: Some(file) }
    }

    /// 守衛是否仍持有鎖檔 handle。
    pub fn is_held(&self) -> bool {
        self.file.is_some()
    }
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let Some(file) = self.file.as_ref() {
            let mut overlapped = OVERLAPPED::default();
            // SAFETY: 此 guard 持有取鎖時使用的 handle，鎖範圍固定為 offset 0 的 1 byte。
            unsafe {
                UnlockFileEx(file.as_raw_handle() as HANDLE, 0, 1, 0, &mut overlapped);
            }
        }
        // POSIX 的 flock 屬於「開啟檔案描述」：fork 到 exec 之間的子行程、dup 出來的複本都共用它，
        // 只 close 這個 fd 不會放鎖。關檔前先明確 LOCK_UN（比照 lock/posix.rs 的 InstanceLockGuard::release）；
        // 失敗只能忽略（與 Windows 分支一致），close 仍會盡力釋放。
        #[cfg(unix)]
        if let Some(file) = self.file.as_ref() {
            use std::os::fd::AsRawFd;
            // SAFETY: fd 由仍存活的 `file` 持有；LOCK_UN 僅解除此開啟檔案描述上的 flock。
            unsafe {
                libc::flock(file.as_raw_fd(), libc::LOCK_UN);
            }
        }
        drop(self.file.take());
    }
}

/// `FsOps::open_append` 的寫入端（P7 Task 0 凍結；Task 6 實作）。
pub trait AppendFile: Send {
    fn write_all_flush(&mut self, b: &[u8]) -> PalResult<()>;
    fn sync(&mut self) -> PalResult<()>;
}

/// 原生 `AppendFile`：`std::fs::File`＋平台錯誤映射（P7 Task 6）。
pub(crate) struct StdAppendFile {
    pub(crate) file: std::fs::File,
    pub(crate) map: fn(std::io::Error) -> crate::traits::PalError,
}

impl AppendFile for StdAppendFile {
    fn write_all_flush(&mut self, b: &[u8]) -> PalResult<()> {
        use std::io::Write;
        self.file.write_all(b).map_err(self.map)?;
        self.file.flush().map_err(self.map)
    }

    fn sync(&mut self) -> PalResult<()> {
        self.file.sync_all().map_err(self.map)
    }
}

/// Python `str(OSError)` 帶檔名的形式：`<訊息>: <repr(path)>`（P7 Task 6；`repr(str)` 規則同 `rpc_transport`）。
pub(crate) fn with_filename(
    mut error: crate::traits::PalError,
    p: &Path,
) -> crate::traits::PalError {
    let s = p.to_string_lossy();
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut repr = String::with_capacity(s.len() + 2);
    repr.push(quote);
    for ch in s.chars() {
        match ch {
            '\\' => repr.push_str("\\\\"),
            '\n' => repr.push_str("\\n"),
            '\r' => repr.push_str("\\r"),
            '\t' => repr.push_str("\\t"),
            c if c == quote => {
                repr.push('\\');
                repr.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                repr.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => repr.push(c),
        }
    }
    repr.push(quote);
    error.py_message = format!("{}: {repr}", error.py_message);
    error
}

/// Python 文字模式寫入的換行（`os.linesep`）的字串形：POSIX `\n`、Windows `\r\n`（審查 76de0cf_96b28dd c58e8d4-2）。
/// 與 P5 的位元組形 [`TEXT_NEWLINE`] 同值（merge P5 47c7b25 時兩邊各自新增，P5 名稱保留給位元組形）。
#[cfg(windows)]
pub const TEXT_NEWLINE_STR: &str = "\r\n";
/// Python 文字模式寫入的換行（`os.linesep`）的字串形：POSIX `\n`、Windows `\r\n`（審查 76de0cf_96b28dd c58e8d4-2）。
#[cfg(not(windows))]
pub const TEXT_NEWLINE_STR: &str = "\n";

/// 文字模式寫入的位元組：每個 `\n` 換成 [`TEXT_NEWLINE_STR`]（UTF-8 編碼）。
pub fn text_mode_bytes(text: &str) -> Vec<u8> {
    if TEXT_NEWLINE_STR == "\n" {
        text.as_bytes().to_vec()
    } else {
        text.replace('\n', TEXT_NEWLINE_STR).into_bytes()
    }
}

/// 寫入面（P4-T1 補齊簽章；P3 呼叫端僅使用 `FsRead` 方法，`FsOps: FsRead` 為 supertrait）。
#[allow(unused_variables)]
pub trait FsOps: FsRead {
    /// 原子寫入（tmp＋rename；Windows 以 `MoveFileExW` 取代）。`mode` 只對 POSIX 生效。
    fn atomic_write(&self, p: &Path, data: &[u8], mode: Option<u32>) -> PalResult<()> {
        unimplemented!("P4-T5")
    }
    /// 原子取代既有一般檔案，POSIX 實作保留擁有者、群組、權限模式與 access ACL；無法確認 ACL 時拒絕替換。
    /// 僅供必須修改 managed config 內容、但不可改變其讀取權限的遷移使用。
    fn atomic_replace_preserving_metadata(&self, p: &Path, data: &[u8]) -> PalResult<()> {
        self.atomic_write(p, data, None)
    }
    /// 直接寫入（不經 tmp）。
    fn write_file(&self, p: &Path, data: &[u8]) -> PalResult<()> {
        unimplemented!("P4-T5")
    }
    /// 遞迴建立目錄（`mkdir -p` 語意）。
    fn mkdirs(&self, p: &Path) -> PalResult<()> {
        unimplemented!("P4-T5")
    }
    /// 原子取代（`os.replace` 語意；Windows 為 `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`）。
    fn replace(&self, from: &Path, to: &Path) -> PalResult<()> {
        unimplemented!("P4-T5")
    }
    /// 刪除單一檔案（不存在由呼叫端判斷）。
    fn remove_file(&self, p: &Path) -> PalResult<()> {
        unimplemented!("P4-T5")
    }
    /// 刪除空目錄（`rmdir` 語意；目錄非空或不存在回錯誤，由呼叫端決定是否忽略）。
    /// 預設回 `Unsupported`（而非 panic），讓 best-effort 呼叫端可在未實作的替身上安全略過。
    fn remove_dir(&self, p: &Path) -> PalResult<()> {
        Err(PalError::plain(PalErrorKind::Unsupported, "remove_dir 未實作"))
    }
    /// 複製單一檔案並保留一般平台支援的 metadata（POSIX mode 與時間）。
    fn copy_preserving(&self, from: &Path, to: &Path) -> PalResult<()> {
        unimplemented!("P4-T5")
    }
    /// 複製單一檔案並保留 owner、group、mode 與時間；平台不支援 owner/group 時退回一般複製。
    fn copy_preserving_owner_group(&self, from: &Path, to: &Path) -> PalResult<()> {
        self.copy_preserving(from, to)
    }
    /// 將已寫入的檔案內容與中繼資料同步至穩定儲存。
    fn sync_file(&self, p: &Path) -> PalResult<()> {
        unimplemented!("P4-T5")
    }
    /// 遞迴複製（保留相對結構與 mode）；來源 symlink 依目標內容複製，dangling symlink 會失敗；`to` 已存在時回 `InvalidInput`。
    fn copy_tree(&self, from: &Path, to: &Path) -> PalResult<()> {
        unimplemented!("P4-T5")
    }
    /// 遞迴刪除；不跟隨 symlink（symlink 本身 unlink）。Windows 對唯讀屬性先清除再刪。
    fn remove_tree(&self, p: &Path) -> PalResult<()> {
        unimplemented!("P4-T5")
    }
    /// `readlink`；非 symlink 回 `None`。
    fn read_link(&self, p: &Path) -> PalResult<Option<PathBuf>> {
        unimplemented!("P4-T5")
    }
    /// `chmod`（Windows 為 no-op 語意由實作決定）。
    fn set_mode(&self, p: &Path, mode: u32) -> PalResult<()> {
        unimplemented!("P4-T5")
    }
    /// fsync 目錄。
    fn sync_dir(&self, p: &Path) -> PalResult<()> {
        unimplemented!("P4-T5")
    }
    /// 建立檔案 symlink（先移除既有 `link`）。
    fn symlink_file(&self, link: &Path, target: &Path) -> PalResult<()> {
        unimplemented!("P4-T5")
    }
    /// 建立 `link` 父目錄，先移除既有 `link`，再建立目錄 symlink；失敗（Windows `ERROR_PRIVILEGE_NOT_HELD`）時改為遞迴複製（DF-16）。
    fn symlink_or_copy_dir(&self, link: &Path, target: &Path) -> PalResult<LinkKind> {
        unimplemented!("P4-T5")
    }
    /// 取得跨行程獨占鎖：POSIX `flock`，Windows `LockFileEx`；非阻塞取不到回 `WouldBlock`。
    fn file_lock_exclusive(&self, p: &Path, blocking: bool) -> PalResult<FileLockGuard> {
        unimplemented!("P4-T5")
    }

    // ---- P7 Task 6（08 Task 0 凍結）：寫入側增補；原生實作由 Task 6 交付 ----
    /// `open(p, "ab")`：append 模式開啟（不存在則建立）；錯誤 `py_message` 照 `str(OSError)`（含 `: '<path>'`）。
    fn open_append(&self, p: &Path) -> PalResult<Box<dyn AppendFile>> {
        todo!("P7 Task 6")
    }
    /// 以單一步驟開啟僅限擁有者存取的 append 記錄檔：不存在時以限制權限建立，存在時不取代、不截斷並收緊權限；
    /// 拒絕符號連結與非一般檔案（目錄、FIFO、裝置等）。回傳 `(handle, 目前檔案大小)`。
    fn open_append_private(
        &self,
        p: &Path,
        mode: u32,
    ) -> PalResult<(Box<dyn AppendFile>, u64)> {
        unimplemented!("open_append_private")
    }
    /// `open(p, "w")` 截斷後寫入並 close（counter／registry 的 `<path>.tmp`：殘留 tmp 必須被覆寫，不得續寫）。
    fn create_truncate(&self, p: &Path, bytes: &[u8]) -> PalResult<()> {
        todo!("P7 Task 6")
    }
    /// `open(p, "w", encoding="utf-8")` 文字模式寫入：`\n` 依平台換行（Windows `\r\n`，`newline=None`）後截斷寫入。
    fn create_truncate_text(&self, p: &Path, text: &str) -> PalResult<()> {
        self.create_truncate(p, &text_mode_bytes(text))
    }
    // `os.path.isfile` 沿用既有 `FsRead::is_file`（P3），不在 FsOps 重複定義（08 Task 0 核對註記）。
    /// 檔案大小；`None`＝不存在。
    fn file_size(&self, p: &Path) -> PalResult<Option<u64>> {
        todo!("P7 Task 6")
    }
    /// 刪除單一檔案；`false`＝不存在（P4 `remove_file` 簽章不變）。
    fn remove_file_if_exists(&self, p: &Path) -> PalResult<bool> {
        todo!("P7 Task 6")
    }
    /// 0.5.3 D2：是否把 background capture 與大量命令輸出放到落地檔（daemon 此時以 [`crate::spool_fs::native`]
    /// 開啟目錄）；`false`＝不落地（全部留在記憶體，同修正前），測試替身預設如此。只回能力而不回後端物件：
    /// 後端若經 vtable 回傳，用到 `FsOps` 的每個執行檔（含 CLI）都會連進整套落地檔程式。
    fn spools_to_disk(&self) -> bool {
        false
    }
}

#[cfg(all(test, unix))]
mod lock_guard_tests {
    use std::os::fd::AsRawFd;

    /// 鎖屬於「開啟檔案描述」而非單一 fd：fork 到 exec 之間的子行程、或任何 dup 出來的複本，
    /// 都會讓只做 close 的 drop 無法釋放鎖。drop 必須先明確 `flock(LOCK_UN)`，複本存在時鎖也要放開。
    #[test]
    fn drop_unlocks_even_when_fd_duplicate_remains_open() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("dup.lock");
        let fsops = crate::native().fs;
        let guard = fsops
            .file_lock_exclusive(&path, false)
            .expect("第一次非阻塞取鎖應成功");
        // 模擬 fork 後尚未 exec 的子行程持有的 fd 複本：與 guard 共用同一個開啟檔案描述。
        let duplicate = guard
            .file
            .as_ref()
            .expect("guard 應持有鎖檔")
            .try_clone()
            .expect("dup 鎖檔 fd 失敗");
        drop(guard);

        let probe = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .expect("重新開啟鎖檔失敗");
        // SAFETY: fd 由仍存活的 `probe` 持有；flock 僅對此開啟檔案描述設定非阻塞獨占鎖。
        let rc = unsafe { libc::flock(probe.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        let error = std::io::Error::last_os_error();
        assert_eq!(
            rc, 0,
            "guard drop 後即使 fd 複本仍開著也必須已解鎖，實際取鎖失敗：{error}"
        );
        drop(duplicate);
    }
}

#[cfg(test)]
mod unit_tests {
    use super::{
        file_metadata_fingerprint, map_file_error, with_filename, FileLockGuard, FsOps,
    };
    use crate::traits::{FsRead, PalError, PalErrorKind, PalResult};
    use std::path::Path;
    use std::sync::Mutex;

    #[test]
    fn with_filename_escapes_quotes_and_control_chars_like_python_repr() {
        let base = || PalError::plain(PalErrorKind::Io, "boom");
        assert_eq!(
            with_filename(base(), Path::new("plain/path")).py_message,
            "boom: 'plain/path'"
        );
        assert_eq!(
            with_filename(base(), Path::new("it's/file")).py_message,
            "boom: \"it's/file\""
        );
        assert_eq!(
            with_filename(base(), Path::new("a'b\"c\\d\n\r\t\x01\x7f")).py_message,
            "boom: 'a\\'b\"c\\\\d\\n\\r\\t\\x01\\x7f'"
        );
        let non_os = map_file_error(std::io::Error::other("synthetic"));
        // Windows 沿用 Python 的對應：沒有系統錯誤碼的檔案錯誤一律回 EACCES。
        let expected = if cfg!(windows) {
            (PalErrorKind::PermissionDenied, Some(13))
        } else {
            (PalErrorKind::Io, None)
        };
        assert_eq!((non_os.kind, non_os.os_code), expected);
    }

    #[test]
    fn file_metadata_fingerprint_and_lock_guard_and_trait_defaults_work() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("fp.txt");
        std::fs::write(&path, b"hi").unwrap();
        let fp_no_ctime = file_metadata_fingerprint(&path, false).unwrap();
        let fp_with_ctime = file_metadata_fingerprint(&path, true).unwrap();
        #[cfg(unix)]
        {
            let base = fp_no_ctime.expect("POSIX 應回傳 metadata 指紋");
            let full = fp_with_ctime.expect("POSIX 應回傳含 ctime 指紋");
            assert!(base.contains("uid=") && base.contains(";mode=") && !base.contains(";ctime="));
            assert!(full.starts_with(&base) && full.contains(";ctime="));
        }
        #[cfg(not(unix))]
        {
            assert!(fp_no_ctime.is_none());
            assert!(fp_with_ctime.is_none());
        }

        let f = std::fs::File::open(&path).unwrap();
        let guard = FileLockGuard::from_file(f);
        assert!(guard.is_held());
        drop(guard);

        struct MinimalFs {
            calls: Mutex<Vec<String>>,
        }
        impl FsRead for MinimalFs {
            fn read(&self, _: &Path) -> PalResult<Vec<u8>> { Ok(Vec::new()) }
            fn exists(&self, _: &Path) -> bool { false }
            fn is_dir(&self, _: &Path) -> bool { false }
            fn is_file(&self, _: &Path) -> bool { false }
            fn list_dir(&self, _: &Path) -> PalResult<Vec<String>> { Ok(Vec::new()) }
        }
        impl FsOps for MinimalFs {
            fn atomic_write(&self, p: &Path, _: &[u8], m: Option<u32>) -> PalResult<()> {
                self.calls.lock().unwrap().push(format!("atomic:{}:{m:?}", p.display()));
                Ok(())
            }
            fn copy_preserving(&self, a: &Path, b: &Path) -> PalResult<()> {
                self.calls.lock().unwrap().push(format!("copy:{}->{}", a.display(), b.display()));
                Ok(())
            }
        }

        let mfs = MinimalFs { calls: Mutex::new(Vec::new()) };
        assert!(!mfs.spools_to_disk());
        mfs.atomic_replace_preserving_metadata(Path::new("/a"), b"x").unwrap();
        mfs.copy_preserving_owner_group(Path::new("/a"), Path::new("/b")).unwrap();
        assert_eq!(
            mfs.remove_dir(Path::new("/d")).unwrap_err().kind,
            PalErrorKind::Unsupported
        );
        assert_eq!(
            mfs.calls.lock().unwrap().as_slice(),
            ["atomic:/a:None", "copy:/a->/b"]
        );
    }
}

/// 跨平台的 profile mtime；無平台特有欄位流入 core。
pub fn modified_ns(path: &Path) -> PalResult<i128> {
    let time = std::fs::metadata(path).and_then(|m| m.modified()).map_err(map_file_error)?;
    Ok(match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_nanos() as i128,
        Err(e) => -(e.duration().as_nanos() as i128),
    })
}

/// C8 Y2：只在完整取得檔案身分與變更時間時允許快取；失敗不影響原讀取錯誤。
pub fn native_digest_stamp(path: &Path) -> Option<crate::traits::DigestStamp> {
    // POSIX 只查 metadata、不開檔：路徑若剛被換成沒有寫方的 FIFO，開檔會無限等待。
    #[cfg(unix)]
    { std::fs::metadata(path).ok().map(|m| unix_digest_stamp(&m)) }
    #[cfg(not(unix))]
    { digest_handle_stamp(&std::fs::File::open(path).ok()?) }
}

#[cfg(unix)]
fn unix_digest_stamp(m: &std::fs::Metadata) -> crate::traits::DigestStamp {
    use std::os::unix::fs::MetadataExt;
    crate::traits::DigestStamp { device: m.dev(), inode: m.ino(), size: m.len(),
        mtime_ns: i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec()),
        ctime_ns: i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec()) }
}

fn digest_handle_stamp(file: &std::fs::File) -> Option<crate::traits::DigestStamp> {
    #[cfg(unix)]
    { file.metadata().ok().map(|m| unix_digest_stamp(&m)) }
    #[cfg(windows)]
    {
        use crate::traits::DigestStamp;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle,
            GetFileInformationByHandleEx, FileBasicInfo, BY_HANDLE_FILE_INFORMATION, FILE_BASIC_INFO};
        let mut identity: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        let mut basic: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: handle 由 file 持有；兩個結構與緩衝大小皆符合 Windows API。
        if unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut identity) } == 0
            || unsafe { GetFileInformationByHandleEx(file.as_raw_handle() as HANDLE, FileBasicInfo,
                &mut basic as *mut _ as *mut _, std::mem::size_of::<FILE_BASIC_INFO>() as u32) } == 0 { return None; }
        Some(DigestStamp { device: u64::from(identity.dwVolumeSerialNumber),
            inode: (u64::from(identity.nFileIndexHigh) << 32) | u64::from(identity.nFileIndexLow),
            size: (u64::from(identity.nFileSizeHigh) << 32) | u64::from(identity.nFileSizeLow),
            mtime_ns: i128::from(basic.LastWriteTime) * 100,
            ctime_ns: i128::from(basic.ChangeTime) * 100 })
    }
    #[cfg(not(any(unix, windows)))]
    { let _ = file; None }
}

/// 提供原生唯讀檔案系統，供沒有 CLI 上下文的配對驗證共用摘要快取。
pub fn native_reader() -> &'static dyn FsRead {
    #[cfg(unix)]
    { &posix::NativeFsRead }
    #[cfg(windows)]
    { &windows::NativeFsRead }
}

/// 同一 handle 取身分並讀內容；路徑切換或讀取中改寫都不回傳可快取身分。
pub fn native_read_stamped(path: &Path, stamp: &mut Option<crate::traits::DigestStamp>) -> std::io::Result<Vec<u8>> {
    *stamp = None;
    read_stamped_handle(path, std::fs::File::open(path)?, stamp)
}

fn read_stamped_handle(path: &Path, mut file: std::fs::File, stamp: &mut Option<crate::traits::DigestStamp>) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let before = digest_handle_stamp(&file);
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    *stamp = before.filter(|stamp| digest_handle_stamp(&file).as_ref() == Some(stamp)
        && native_digest_stamp(path).as_ref() == Some(stamp));
    Ok(bytes)
}

#[cfg(test)]
mod digest_handle_tests {
    use super::*;

    #[test]
    fn y2_handle_for_b_cannot_be_cached_under_path_a() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        std::fs::write(&a, b"AAAA").unwrap();
        std::fs::write(&b, b"BBBB").unwrap();
        // 路徑在開啟時指向 B、驗證時已切回 A；不用依賴作業系統的排程交錯。
        let mut stamp = None;
        let bytes = read_stamped_handle(&a, std::fs::File::open(&b).unwrap(), &mut stamp).unwrap();
        assert_eq!(bytes, b"BBBB");
        assert!(stamp.is_none(), "Y2/Y5：handle 身分與目前路徑不同時不得快取");
        let bytes = native_read_stamped(&a, &mut stamp).unwrap();
        assert_eq!(bytes, b"AAAA");
        assert_eq!(stamp, native_digest_stamp(&a));
        assert!(stamp.is_some());
    }

    /// 讀完之後路徑被換成沒有寫方的 FIFO：複查身分不得開檔等待，只是不快取。
    #[cfg(unix)]
    #[test]
    fn y2_path_swapped_to_fifo_never_blocks_recheck() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = tempfile::tempdir().unwrap();
        let (file, fifo) = (tmp.path().join("f"), tmp.path().join("fifo"));
        std::fs::write(&file, b"DATA").unwrap();
        let name = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: name 是有效的 NUL 結尾路徑，指向本測試的暫存目錄。
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut stamp = None;
            let bytes = read_stamped_handle(&fifo, std::fs::File::open(&file).unwrap(), &mut stamp).unwrap();
            let _ = tx.send((bytes, stamp.is_none()));
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(30)).expect("複查身分不得等待 FIFO 寫方");
        assert_eq!(got, (b"DATA".to_vec(), true));
    }
}
