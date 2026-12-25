//! Windows 檔案讀寫、連結與跨行程鎖。

use crate::fs_ops::{FileLockGuard, FsOps, LinkKind};
use crate::traits::{
    windows_crt_errno, windows_crt_error, windows_message, windows_win32_error, FsRead, PalError,
    PalErrorKind, PalResult,
};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::FileTypeExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{SetSecurityInfo, SE_FILE_OBJECT};
use windows_sys::Win32::Security::{
    AddAccessAllowedAce, CreateWellKnownSid, EqualSid, GetLengthSid, GetTokenInformation,
    InitializeAcl, InitializeSecurityDescriptor, IsValidSid, SetSecurityDescriptorControl,
    SetSecurityDescriptorDacl, TokenUser, ACCESS_ALLOWED_ACE, ACL, ACL_REVISION,
    DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SECURITY_MAX_SID_SIZE, SE_DACL_PROTECTED,
    TOKEN_QUERY, TOKEN_USER, WELL_KNOWN_SID_TYPE, WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, CreateSymbolicLinkW, GetFileAttributesW, GetFileInformationByHandle, GetFileType,
    LockFileEx, MoveFileExW, SetFileAttributesW, BY_HANDLE_FILE_INFORMATION, FILE_ALL_ACCESS,
    FILE_APPEND_DATA, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK, INVALID_FILE_ATTRIBUTES,
    LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, MOVEFILE_REPLACE_EXISTING,
    MOVEFILE_WRITE_THROUGH, OPEN_ALWAYS, READ_CONTROL, SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE,
    SYMBOLIC_LINK_FLAG_DIRECTORY, SYNCHRONIZE, WRITE_DAC,
};
use windows_sys::Win32::System::IO::OVERLAPPED;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// `SECURITY_DESCRIPTOR_REVISION`（Win32 固定常數 1）。
const SECURITY_DESCRIPTOR_REVISION: u32 = 1;

/// `ERROR_PRIVILEGE_NOT_HELD`：未啟用開發者模式且非提權時建立 symlink 的錯誤碼。
const ERROR_PRIVILEGE_NOT_HELD: u32 = 1314;

/// 依建立 symlink 的結果決定連結或回退為遞迴複製（DF-16）；`create` 失敗時回傳 `GetLastError()`。
fn link_or_copy(
    link: &Path,
    target: &Path,
    create: impl FnOnce() -> Result<(), u32>,
) -> PalResult<LinkKind> {
    match create() {
        Ok(()) => Ok(LinkKind::Symlink),
        Err(ERROR_PRIVILEGE_NOT_HELD) => {
            copy_tree(target, link)?;
            Ok(LinkKind::Copied)
        }
        Err(code) => Err(windows_win32_error(code)),
    }
}

/// 測試用：以 `ERROR_PRIVILEGE_NOT_HELD` 取代實際建立 symlink，驗證回退複製路徑，不依賴主機是否啟用開發者模式。
#[cfg(feature = "test-fakes")]
#[doc(hidden)]
pub fn symlink_or_copy_dir_privilege_not_held(link: &Path, target: &Path) -> PalResult<LinkKind> {
    fs::create_dir_all(parent_dir(link)).map_err(file_error)?;
    remove_existing(link)?;
    link_or_copy(link, target, || Err(ERROR_PRIVILEGE_NOT_HELD))
}

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeFsRead;

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeFsOps;

impl FsRead for NativeFsOps {
    fn read(&self, path: &Path) -> PalResult<Vec<u8>> {
        NativeFsRead.read(path)
    }

    fn exists(&self, path: &Path) -> bool {
        NativeFsRead.exists(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        NativeFsRead.is_dir(path)
    }

    fn is_file(&self, path: &Path) -> bool {
        NativeFsRead.is_file(path)
    }

    fn list_dir(&self, path: &Path) -> PalResult<Vec<String>> {
        NativeFsRead.list_dir(path)
    }
}

impl FsOps for NativeFsOps {
    fn spools_to_disk(&self) -> bool {
        true
    }

    fn atomic_write(&self, path: &Path, data: &[u8], _mode: Option<u32>) -> PalResult<()> {
        let (mut file, temp_path) = create_temp_file(path)?;
        let mut cleanup = TempPath::new(temp_path.clone());
        file.write_all(data).map_err(file_error)?;
        file.sync_all().map_err(file_error)?;
        drop(file);

        replace_with_permission_retries(|| self.replace(&temp_path, path), std::thread::sleep)?;
        cleanup.disarm();
        Ok(())
    }

    fn write_file(&self, path: &Path, data: &[u8]) -> PalResult<()> {
        fs::write(path, data).map_err(file_error)
    }

    fn mkdirs(&self, path: &Path) -> PalResult<()> {
        fs::create_dir_all(path).map_err(file_error)
    }

    fn replace(&self, from: &Path, to: &Path) -> PalResult<()> {
        let from = wide_path(from);
        let to = wide_path(to);
        // SAFETY: 路徑均為 NUL 結尾 UTF-16；MoveFileExW 不保留指標。
        let moved = unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if moved == 0 {
            Err(last_win32_error())
        } else {
            Ok(())
        }
    }

    fn remove_file(&self, path: &Path) -> PalResult<()> {
        fs::remove_file(path).map_err(file_error)
    }

    fn remove_dir(&self, path: &Path) -> PalResult<()> {
        fs::remove_dir(path).map_err(file_error)
    }

    fn copy_preserving(&self, from: &Path, to: &Path) -> PalResult<()> {
        fs::copy(from, to).map_err(file_error)?;
        copy_file_metadata(from, to)
    }

    fn sync_file(&self, path: &Path) -> PalResult<()> {
        OpenOptions::new()
            .write(true)
            .open(path)
            .and_then(|file| file.sync_all())
            .map_err(file_error)
    }

    fn copy_tree(&self, from: &Path, to: &Path) -> PalResult<()> {
        copy_tree(from, to)
    }

    fn remove_tree(&self, path: &Path) -> PalResult<()> {
        remove_path(path)
    }

    fn read_link(&self, path: &Path) -> PalResult<Option<PathBuf>> {
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                fs::read_link(path).map(Some).map_err(file_error)
            }
            Ok(_) => Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(file_error(error)),
        }
    }

    fn set_mode(&self, path: &Path, mode: u32) -> PalResult<()> {
        let mut permissions = fs::metadata(path).map_err(file_error)?.permissions();
        permissions.set_readonly(mode & 0o222 == 0);
        fs::set_permissions(path, permissions).map_err(file_error)
    }

    fn sync_dir(&self, _path: &Path) -> PalResult<()> {
        Ok(())
    }

    fn symlink_file(&self, _link: &Path, _target: &Path) -> PalResult<()> {
        Err(PalError::plain(
            PalErrorKind::Unsupported,
            "Windows 不支援 serialwrap 檔案 symlink",
        ))
    }

    fn symlink_or_copy_dir(&self, link: &Path, target: &Path) -> PalResult<LinkKind> {
        fs::create_dir_all(parent_dir(link)).map_err(file_error)?;
        remove_existing(link)?;
        let link_w = wide_path(link);
        let target_w = wide_path(target);
        link_or_copy(link, target, || {
            // SAFETY: 路徑均為 NUL 結尾 UTF-16；旗標啟用目錄 symlink 與免提權建立。
            let created = unsafe {
                CreateSymbolicLinkW(
                    link_w.as_ptr(),
                    target_w.as_ptr(),
                    SYMBOLIC_LINK_FLAG_DIRECTORY | SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE,
                )
            };
            if created {
                Ok(())
            } else {
                Err(unsafe { GetLastError() })
            }
        })
    }

    fn file_lock_exclusive(&self, path: &Path, blocking: bool) -> PalResult<FileLockGuard> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(file_error)?;
        let mut overlapped = OVERLAPPED::default();
        let flags = LOCKFILE_EXCLUSIVE_LOCK
            | if blocking {
                0
            } else {
                LOCKFILE_FAIL_IMMEDIATELY
            };
        // SAFETY: OVERLAPPED 與檔案 handle 在同步取得鎖期間有效；鎖定範圍為 offset 0 的 1 byte。
        let locked = unsafe {
            LockFileEx(
                file.as_raw_handle() as HANDLE,
                flags,
                0,
                1,
                0,
                &mut overlapped,
            )
        };
        if locked == 0 {
            let code = unsafe { GetLastError() };
            if code == 33 {
                return Err(PalError::new(
                    PalErrorKind::WouldBlock,
                    Some(11),
                    Some(code as i32),
                    windows_message(code),
                    "[Errno 11] Resource temporarily unavailable",
                ));
            }
            return Err(windows_win32_error(code));
        }
        Ok(FileLockGuard::from_file(file))
    }

    // ---- P7 Task 6：寫入側增補（counter／registry／agent log）----
    fn open_append(&self, p: &Path) -> PalResult<Box<dyn crate::fs_ops::AppendFile>> {
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .open(p)
            .map_err(|e| crate::fs_ops::with_filename(file_error(e), p))?;
        Ok(Box::new(crate::fs_ops::StdAppendFile {
            file,
            map: file_error,
        }))
    }

    fn open_append_private(
        &self,
        p: &Path,
        mode: u32,
    ) -> PalResult<(Box<dyn crate::fs_ops::AppendFile>, u64)> {
        open_append_private_with(p, mode, apply_owner_dacl_to_handle)
    }

    fn create_truncate(&self, p: &Path, bytes: &[u8]) -> PalResult<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(p)
            .map_err(|e| crate::fs_ops::with_filename(file_error(e), p))?;
        file.write_all(bytes).map_err(file_error)
    }

    fn file_size(&self, p: &Path) -> PalResult<Option<u64>> {
        match fs::metadata(p) {
            Ok(meta) => Ok(Some(meta.len())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(crate::fs_ops::with_filename(file_error(e), p)),
        }
    }

    fn remove_file_if_exists(&self, p: &Path) -> PalResult<bool> {
        match fs::remove_file(p) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(crate::fs_ops::with_filename(file_error(e), p)),
        }
    }
}

impl FsRead for NativeFsRead {
    fn read(&self, path: &Path) -> PalResult<Vec<u8>> {
        if path.is_dir() && !has_trailing_separator(path) {
            return Err(windows_crt_error(13));
        }
        let mut file = File::open(path).map_err(file_error)?;
        let mut data = Vec::new();
        file.read_to_end(&mut data).map_err(file_error)?;
        Ok(data)
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir()
    }

    fn is_file(&self, path: &Path) -> bool {
        fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_file())
    }

    fn list_dir(&self, path: &Path) -> PalResult<Vec<String>> {
        fs::read_dir(path)
            .map_err(win32_error)?
            .map(|entry| {
                entry
                    .map(|value| value.file_name().to_string_lossy().into_owned())
                    .map_err(win32_error)
            })
            .collect()
    }
}

/// 擁有者限定 DACL（FR-io-02）：只含目前使用者、SYSTEM、Administrators 三組 SID（去重後）的 `FILE_ALL_ACCESS`。
pub(crate) struct OwnerOnlyDacl {
    /// 8-byte 對齊的 Win32 `ACL` 緩衝區。
    acl_buf: Vec<u64>,
}

impl OwnerOnlyDacl {
    fn build() -> PalResult<Self> {
        let user_sid = query_current_user_sid()?;
        let system_sid = create_well_known_sid(WinLocalSystemSid)?;
        let admins_sid = create_well_known_sid(WinBuiltinAdministratorsSid)?;

        let mut sids: Vec<Vec<u64>> = vec![user_sid];
        for cand in [system_sid, admins_sid] {
            let dup = sids.iter().any(|existing| {
                // SAFETY: existing 與 cand 皆為通過驗證且 8-byte 對齊的有效 SID。
                unsafe { EqualSid(existing.as_ptr() as PSID, cand.as_ptr() as PSID) != 0 }
            });
            if !dup {
                sids.push(cand);
            }
        }

        let mut acl_len = std::mem::size_of::<ACL>();
        for sid in &sids {
            // SAFETY: sid 為有效 SID。
            let sid_len = unsafe { GetLengthSid(sid.as_ptr() as PSID) } as usize;
            acl_len = acl_len
                .checked_add(
                    std::mem::size_of::<ACCESS_ALLOWED_ACE>() - std::mem::size_of::<u32>()
                        + sid_len,
                )
                .ok_or_else(|| PalError::plain(PalErrorKind::Io, "DACL 大小溢位"))?;
        }
        acl_len = (acl_len + 3) & !3;
        let acl_len_u32 =
            u32::try_from(acl_len).map_err(|_| PalError::plain(PalErrorKind::Io, "DACL 過大"))?;
        let mut acl_buf = vec![0u64; acl_len.div_ceil(8)];
        let acl_ptr = acl_buf.as_mut_ptr().cast::<ACL>();
        // SAFETY: acl_buf 已配置至少 acl_len_u32 bytes 且對齊；ACL_REVISION 為標準版本 2。
        if unsafe { InitializeAcl(acl_ptr, acl_len_u32, ACL_REVISION) } == 0 {
            return Err(last_win32_error());
        }
        for sid in &sids {
            // SAFETY: acl_ptr 已初始化且容量足夠，sid 為有效 SID。
            if unsafe {
                AddAccessAllowedAce(acl_ptr, ACL_REVISION, FILE_ALL_ACCESS, sid.as_ptr() as PSID)
            } == 0
            {
                return Err(last_win32_error());
            }
        }
        Ok(Self { acl_buf })
    }

    fn as_ptr(&self) -> *const ACL {
        self.acl_buf.as_ptr().cast::<ACL>()
    }

    /// 建立具 `SE_DACL_PROTECTED` 的 `SECURITY_DESCRIPTOR`（生命期借用 `self.acl_buf`）。
    fn make_protected_sd(&self) -> PalResult<SECURITY_DESCRIPTOR> {
        let mut sd = SECURITY_DESCRIPTOR::default();
        let sd_ptr = (&mut sd as *mut SECURITY_DESCRIPTOR) as PSECURITY_DESCRIPTOR;
        // SAFETY: sd 為可寫的有效結構，版本為 1。
        if unsafe { InitializeSecurityDescriptor(sd_ptr, SECURITY_DESCRIPTOR_REVISION) } == 0 {
            return Err(last_win32_error());
        }
        // SAFETY: sd 已初始化，self.acl_buf 在 sd 使用期間保持存活；bDaclPresent=1, bDaclDefaulted=0。
        if unsafe { SetSecurityDescriptorDacl(sd_ptr, 1, self.as_ptr(), 0) } == 0 {
            return Err(last_win32_error());
        }
        // 標記受保護 DACL，建檔時即阻斷父目錄群組讀取 ACE 繼承（FR-io-02，建檔與權限之間無空檔）。
        // SAFETY: sd 已初始化。
        if unsafe {
            SetSecurityDescriptorControl(sd_ptr, SE_DACL_PROTECTED, SE_DACL_PROTECTED)
        } == 0
        {
            return Err(last_win32_error());
        }
        Ok(sd)
    }
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: OwnedHandle 獨占此 Win32 HANDLE。
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

fn query_current_user_sid() -> PalResult<Vec<u64>> {
    let mut raw_token: HANDLE = std::ptr::null_mut();
    // SAFETY: GetCurrentProcess 回傳虛擬 handle；OpenProcessToken 只取 TOKEN_QUERY。
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut raw_token) } == 0 {
        return Err(last_win32_error());
    }
    let token = OwnedHandle(raw_token);
    let mut needed = 0u32;
    // SAFETY: null buffer 只查詢所需大小。
    unsafe {
        GetTokenInformation(token.0, TokenUser, std::ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 {
        return Err(last_win32_error());
    }
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    // SAFETY: buf 已依 needed 配置且 8-byte 對齊。
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            buf.as_mut_ptr().cast(),
            (buf.len() * 8) as u32,
            &mut needed,
        )
    } == 0
    {
        return Err(last_win32_error());
    }
    // SAFETY: GetTokenInformation(TokenUser) 在緩衝起點填入 TOKEN_USER。
    let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    let sid = user.User.Sid;
    // SAFETY: sid 來自有效的 TOKEN_USER。
    if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
        return Err(PalError::plain(PalErrorKind::Io, "目前使用者 SID 無效"));
    }
    // SAFETY: sid 已通過 IsValidSid。
    let len = unsafe { GetLengthSid(sid) } as usize;
    let mut out = vec![0u64; len.div_ceil(8)];
    // SAFETY: out 配置至少 len bytes 且與 sid 不重疊。
    unsafe {
        std::ptr::copy_nonoverlapping(sid.cast::<u8>(), out.as_mut_ptr().cast::<u8>(), len);
    }
    Ok(out)
}

fn create_well_known_sid(kind: WELL_KNOWN_SID_TYPE) -> PalResult<Vec<u64>> {
    let mut size = SECURITY_MAX_SID_SIZE;
    let mut buf = vec![0u64; (size as usize).div_ceil(8)];
    // SAFETY: buf 容量為 SECURITY_MAX_SID_SIZE（68 bytes，8-byte 對齊）。
    if unsafe {
        CreateWellKnownSid(
            kind,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    } == 0
    {
        return Err(last_win32_error());
    }
    Ok(buf)
}

/// 在同一個已開啟檔案 handle 上套用受保護的擁有者限定 DACL（阻斷繼承並移除其他帳戶讀取權，零 TOCTOU）。
pub(crate) fn apply_owner_dacl_to_handle(handle: HANDLE, dacl: &OwnerOnlyDacl, p: &Path) -> PalResult<()> {
    // SAFETY: handle 為有效檔案 handle，dacl.as_ptr() 為有效 ACL。
    let err = unsafe {
        SetSecurityInfo(
            handle,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            dacl.as_ptr(),
            std::ptr::null(),
        )
    };
    if err != 0 {
        return Err(crate::fs_ops::with_filename(windows_win32_error(err), p));
    }
    Ok(())
}

fn open_append_private_with<F>(
    p: &Path,
    _mode: u32,
    tighten: F,
) -> PalResult<(Box<dyn crate::fs_ops::AppendFile>, u64)>
where
    F: FnOnce(HANDLE, &OwnerOnlyDacl, &Path) -> PalResult<()>,
{
    let opened = open_private_file(
        p,
        tighten,
        true,
        |code| {
            crate::fs_ops::with_filename(windows_crt_error(windows_crt_errno(code)), p)
        },
    )?;
    Ok((
        Box::new(crate::fs_ops::StdAppendFile {
            file: opened.file,
            map: file_error,
        }),
        opened.size,
    ))
}

/// [`open_private_file`] 的結果。
pub(crate) struct PrivateOpen {
    pub(crate) file: File,
    /// 開檔當下的檔案長度。
    pub(crate) size: u64,
    /// 收緊 DACL 失敗的原因（僅 `fail_closed == false` 時可能為 `Some`）。
    pub(crate) tighten_error: Option<PalError>,
}

fn not_regular_file_error(p: &Path, why: &str) -> PalError {
    PalError::plain(
        PalErrorKind::InvalidInput,
        format!("不是一般檔案（{why}）：{}", p.display()),
    )
}

/// 以私有 DACL 附加開檔的共用實作（log 檔與 WAL／mirror 共用同一套開檔、型別檢查與收緊）。
///
/// `fail_closed == true`（log 檔）：收緊失敗即關檔並回傳錯誤；`false`（WAL／mirror）：收緊失敗（含因無 `WRITE_DAC`
/// 權限而無法以收緊所需的存取權開檔）不阻擋記錄，以 `tighten_error` 回報，handle 照常可寫。
/// `map_open` 把 `CreateFileW` 的 Win32 錯誤碼轉成 `PalError`，由呼叫端決定錯誤形式。
pub(crate) fn open_private_file<F, M>(
    p: &Path,
    tighten: F,
    fail_closed: bool,
    map_open: M,
) -> PalResult<PrivateOpen>
where
    F: FnOnce(HANDLE, &OwnerOnlyDacl, &Path) -> PalResult<()>,
    M: Fn(u32) -> PalError,
{
    let dacl = OwnerOnlyDacl::build()?;
    let mut sd = dacl.make_protected_sd()?;
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
        bInheritHandle: 0,
    };
    let wide = wide_path(p);
    // 單一步驟 OPEN_ALWAYS + FILE_FLAG_OPEN_REPARSE_POINT + 受保護 DACL 的 SECURITY_ATTRIBUTES：
    // - 不存在時建檔當下即套用擁有者限定 DACL（建檔與權限之間無空檔，不繼承父目錄群組讀取權）；
    // - 存在時不截斷也不取代，隨即以同一 handle 驗證一般磁碟檔並以 WRITE_DAC 收緊 DACL；
    // - `SetSecurityInfo` 會先讀取物件既有的安全描述元，handle 須同時具 READ_CONTROL 與 WRITE_DAC
    //   （Windows CI 原生實跑：缺 READ_CONTROL 時新建與既有檔都回 ERROR_ACCESS_DENIED，sink 完全不寫檔）；
    // - 不跟隨符號連結或 junction。
    let open = |access: u32| -> HANDLE {
        // SAFETY: wide 為 NUL 結尾 UTF-16，sa／sd／dacl 在 CreateFileW 期間皆保持有效。
        unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &sa,
                OPEN_ALWAYS,
                FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
                std::ptr::null_mut(),
            )
        }
    };
    let mut tighten_error = None;
    let mut can_tighten = true;
    let mut minimal_access = false;
    let mut handle =
        open(FILE_APPEND_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | WRITE_DAC | SYNCHRONIZE);
    if handle == INVALID_HANDLE_VALUE {
        let code = unsafe { GetLastError() };
        // 目錄在沒有 FILE_FLAG_BACKUP_SEMANTICS 時以 ERROR_ACCESS_DENIED 失敗；改回明確的「目錄」原因。
        // SAFETY: wide 為 NUL 結尾 UTF-16。
        let attributes = unsafe { GetFileAttributesW(wide.as_ptr()) };
        if attributes != INVALID_FILE_ATTRIBUTES && attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
            return Err(not_regular_file_error(p, "目錄"));
        }
        if fail_closed || code != ERROR_ACCESS_DENIED {
            return Err(map_open(code));
        }
        // 非 fail-closed：可能是沒有 WRITE_DAC／READ_CONTROL（別人擁有的檔案）。不收緊、仍以寫入所需的存取權開檔，
        // 讓記錄不中斷；真的是沒有寫入權限時此次開檔同樣失敗並回傳該錯誤。
        // 退階階梯：先要求「追加＋讀屬性」（可由 handle 做型別檢查）；仍被拒（有效權限不含讀屬性）時退到與 0.5.2
        // 相同的最低追加權限 `FILE_APPEND_DATA | SYNCHRONIZE`，型別檢查改由路徑查詢（此時本來就不收緊，TOCTOU 影響
        // 僅止於記錄寫入位置，且仍不跟隨連結）。
        handle = open(FILE_APPEND_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE);
        if handle == INVALID_HANDLE_VALUE {
            let second = unsafe { GetLastError() };
            if second != ERROR_ACCESS_DENIED {
                return Err(map_open(second));
            }
            handle = open(FILE_APPEND_DATA | SYNCHRONIZE);
            if handle == INVALID_HANDLE_VALUE {
                return Err(map_open(unsafe { GetLastError() }));
            }
            minimal_access = true;
        }
        can_tighten = false;
        tighten_error = Some(map_open(code));
    }
    // SAFETY: handle 由 CreateFileW 剛配置，移交給 File 確保任意提早返回皆關閉。
    let file = unsafe { File::from_raw_handle(handle as _) };
    // SAFETY: handle 由仍存活的 file 持有。
    let ftype = unsafe { GetFileType(file.as_raw_handle() as HANDLE) };
    if ftype != FILE_TYPE_DISK {
        return Err(not_regular_file_error(p, "管線、裝置或其他非磁碟檔案"));
    }
    let (attributes, size) = if minimal_access {
        // 沒有讀屬性權限，無法由 handle 查詢；改用路徑查詢（`GetFileAttributesW` 不跟隨連結的屬性即連結本身）。
        // SAFETY: wide 為 NUL 結尾 UTF-16。
        let attributes = unsafe { GetFileAttributesW(wide.as_ptr()) };
        // 連屬性都查不到時不阻擋記錄（W3：此時本來就是降級路徑，handle 已確認為磁碟檔且以不跟隨連結的方式開啟）。
        let attributes = if attributes == INVALID_FILE_ATTRIBUTES { 0 } else { attributes };
        let size = fs::metadata(p).map(|meta| meta.len()).unwrap_or(0);
        (attributes, size)
    } else {
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: handle 由 file 持有，info 為可寫的有效結構。
        if unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) } == 0 {
            return Err(last_win32_error());
        }
        (
            info.dwFileAttributes,
            (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow),
        )
    };
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(not_regular_file_error(p, "符號連結或 junction"));
    }
    if attributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        return Err(not_regular_file_error(p, "目錄"));
    }
    // 在同一個已開啟 handle 上強制收緊為受保護的擁有者限定 DACL（既有檔移除他人權限、新檔確保 SE_DACL_PROTECTED 落盤）；
    // fail-closed 時收緊失敗 file 立即關閉、絕不回傳可寫 handle（FR-io-02）。
    if can_tighten {
        if let Err(error) = tighten(file.as_raw_handle() as HANDLE, &dacl, p) {
            if fail_closed {
                return Err(error);
            }
            tighten_error = Some(error);
        }
    }
    Ok(PrivateOpen {
        file,
        size,
        tighten_error,
    })
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn create_temp_file(path: &Path) -> PalResult<(File, PathBuf)> {
    let parent = parent_dir(path);
    let name = path
        .file_name()
        .ok_or_else(|| PalError::plain(PalErrorKind::InvalidInput, "原子寫入路徑缺少檔名"))?;
    for _ in 0..128 {
        let mut temp_name = name.to_os_string();
        temp_name.push(format!(
            ".tmp.{}.{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let temp_path = parent.join(temp_name);
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
        {
            Ok(file) => return Ok((file, temp_path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(file_error(error)),
        }
    }
    Err(PalError::plain(
        PalErrorKind::Io,
        "無法配置唯一的原子寫入暫存檔",
    ))
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

struct TempPath {
    path: PathBuf,
    armed: bool,
}

impl TempPath {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn copy_tree(from: &Path, to: &Path) -> PalResult<()> {
    match fs::symlink_metadata(to) {
        Ok(_) => {
            return Err(PalError::plain(
                PalErrorKind::InvalidInput,
                "copy_tree 目的路徑已存在",
            ));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(file_error(error)),
    }
    let metadata = fs::metadata(from).map_err(file_error)?;
    if !metadata.is_dir() {
        return Err(PalError::plain(
            PalErrorKind::InvalidInput,
            "copy_tree 來源不是目錄",
        ));
    }
    fs::create_dir(to).map_err(file_error)?;
    for entry in fs::read_dir(from).map_err(win32_error)? {
        let source = entry.map_err(win32_error)?.path();
        let destination = to.join(source.file_name().expect("目錄項目具有檔名"));
        if source.is_dir() {
            copy_tree(&source, &destination)?;
        } else {
            fs::copy(&source, &destination).map_err(file_error)?;
            copy_file_metadata(&source, &destination)?;
        }
    }
    copy_directory_metadata(from, to)
}

fn replace_with_permission_retries(
    mut replace: impl FnMut() -> PalResult<()>,
    mut sleep: impl FnMut(Duration),
) -> PalResult<()> {
    let mut delay = Duration::from_millis(10);
    for attempt in 0..6 {
        match replace() {
            Ok(()) => return Ok(()),
            Err(error) if error.os_code == Some(13) && attempt < 5 => {
                sleep(delay);
                delay *= 2;
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("六次 replace 嘗試必須回傳成功或最後一個錯誤")
}

fn copy_file_metadata(from: &Path, to: &Path) -> PalResult<()> {
    let metadata = fs::metadata(from).map_err(file_error)?;
    clear_readonly(to)?;
    let mut times = fs::FileTimes::new();
    if let Ok(accessed) = metadata.accessed() {
        times = times.set_accessed(accessed);
    }
    if let Ok(modified) = metadata.modified() {
        times = times.set_modified(modified);
    }
    OpenOptions::new()
        .write(true)
        .open(to)
        .and_then(|file| file.set_times(times))
        .map_err(file_error)?;
    fs::set_permissions(to, metadata.permissions()).map_err(file_error)
}

fn copy_directory_metadata(from: &Path, to: &Path) -> PalResult<()> {
    let metadata = fs::metadata(from).map_err(file_error)?;
    let mut permissions = fs::metadata(to).map_err(file_error)?.permissions();
    permissions.set_readonly(metadata.permissions().readonly());
    fs::set_permissions(to, permissions).map_err(file_error)
}

fn remove_existing(path: &Path) -> PalResult<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => remove_path(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(file_error(error)),
    }
}

fn remove_path(path: &Path) -> PalResult<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(file_error(error)),
    };
    let file_type = metadata.file_type();
    if file_type.is_symlink_dir() {
        fs::remove_dir(path).map_err(file_error)
    } else if file_type.is_symlink() || !metadata.is_dir() {
        clear_readonly(path)?;
        fs::remove_file(path).map_err(file_error)
    } else {
        for entry in fs::read_dir(path).map_err(win32_error)? {
            remove_path(&entry.map_err(win32_error)?.path())?;
        }
        clear_readonly(path)?;
        fs::remove_dir(path).map_err(file_error)
    }
}

fn clear_readonly(path: &Path) -> PalResult<()> {
    let wide = wide_path(path);
    // SAFETY: 路徑為 NUL 結尾 UTF-16。
    let attributes = unsafe { GetFileAttributesW(wide.as_ptr()) };
    if attributes == INVALID_FILE_ATTRIBUTES {
        return Err(last_win32_error());
    }
    if attributes & FILE_ATTRIBUTE_READONLY != 0 {
        // SAFETY: 只清除唯讀位元，保留檔案的其他屬性旗標。
        let changed =
            unsafe { SetFileAttributesW(wide.as_ptr(), attributes & !FILE_ATTRIBUTE_READONLY) };
        if changed == 0 {
            return Err(last_win32_error());
        }
    }
    Ok(())
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub(super) fn file_error(error: io::Error) -> PalError {
    let code = error.raw_os_error().unwrap_or(5) as u32;
    windows_crt_error(windows_crt_errno(code))
}

pub(super) fn win32_error(error: io::Error) -> PalError {
    windows_win32_error(error.raw_os_error().unwrap_or(5) as u32)
}

fn last_win32_error() -> PalError {
    windows_win32_error(unsafe { GetLastError() })
}

fn has_trailing_separator(path: &Path) -> bool {
    path.as_os_str()
        .encode_wide()
        .last()
        .is_some_and(|unit| unit == b'\\' as u16 || unit == b'/' as u16)
}

#[cfg(test)]
mod tests {
    use super::{
        apply_owner_dacl_to_handle, open_append_private_with, open_private_file,
        replace_with_permission_retries, wide_path, NativeFsOps, OwnerOnlyDacl,
    };
    use std::io::{self, Read as _, Write as _};
    use crate::fs_ops::FsOps;
    use crate::traits::{windows_win32_error, PalError, PalErrorKind};
    use std::fs::{self, File};
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::path::Path;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{SetSecurityInfo, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        AclSizeInformation, AddAccessAllowedAceEx, CreateWellKnownSid, EqualSid, GetAce,
        GetAclInformation, GetKernelObjectSecurity, GetLengthSid, GetSecurityDescriptorControl,
        GetSecurityDescriptorDacl, GetTokenInformation, InitializeAcl, IsValidSid,
        TokenUser, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, ACL_REVISION, ACL_SIZE_INFORMATION,
        CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, OBJECT_INHERIT_ACE,
        PROTECTED_DACL_SECURITY_INFORMATION, PSID, SECURITY_MAX_SID_SIZE, SE_DACL_PROTECTED,
        TOKEN_QUERY, TOKEN_USER, WELL_KNOWN_SID_TYPE, WinBuiltinAdministratorsSid,
        WinBuiltinUsersSid, WinCreatorOwnerRightsSid, WinLocalSystemSid, WinWorldSid,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ALL_ACCESS, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_GENERIC_READ, FILE_READ_ATTRIBUTES, FILE_READ_DATA,
        FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL, SYNCHRONIZE, WRITE_DAC,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;

    fn aligned_sid_copy(sid: PSID) -> Vec<u64> {
        assert_ne!(unsafe { IsValidSid(sid) }, 0, "無效 SID");
        let len = unsafe { GetLengthSid(sid) } as usize;
        let mut buf = vec![0u64; len.div_ceil(8)];
        unsafe { std::ptr::copy_nonoverlapping(sid.cast::<u8>(), buf.as_mut_ptr().cast::<u8>(), len) };
        buf
    }

    fn current_user_sid() -> Vec<u64> {
        let mut token: HANDLE = std::ptr::null_mut();
        assert_ne!(
            unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) },
            0,
            "OpenProcessToken 失敗：{}",
            unsafe { GetLastError() }
        );
        let mut needed = 0u32;
        unsafe { GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed) };
        let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                &mut needed,
            )
        };
        let err = unsafe { GetLastError() };
        unsafe { CloseHandle(token) };
        assert_ne!(ok, 0, "GetTokenInformation 失敗：{err}");
        let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
        aligned_sid_copy(user.User.Sid)
    }

    fn well_known_sid(kind: WELL_KNOWN_SID_TYPE) -> Vec<u64> {
        let mut size = SECURITY_MAX_SID_SIZE;
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        assert_ne!(
            unsafe { CreateWellKnownSid(kind, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut size) },
            0,
            "CreateWellKnownSid({kind}) 失敗：{}",
            unsafe { GetLastError() }
        );
        buf
    }

    fn open_for_dacl(path: &Path, access: u32, is_dir: bool) -> File {
        let wide = wide_path(path);
        let flags = if is_dir {
            FILE_FLAG_BACKUP_SEMANTICS
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                flags,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(
            handle,
            INVALID_HANDLE_VALUE,
            "開啟 {} 查詢/設定 DACL 失敗：{}",
            path.display(),
            unsafe { GetLastError() }
        );
        unsafe { File::from_raw_handle(handle as _) }
    }

    /// 幫測試目錄／檔案設定包含 Users 與 Everyone 讀取權的 DACL（可選繼承旗標）。
    fn set_permissive_dacl(path: &Path, is_dir: bool, ace_flags: u32) {
        let user = current_user_sid();
        let system = well_known_sid(WinLocalSystemSid);
        let admins = well_known_sid(WinBuiltinAdministratorsSid);
        let users = well_known_sid(WinBuiltinUsersSid);
        let world = well_known_sid(WinWorldSid);
        let entries: [(&[u64], u32); 5] = [
            (&user, FILE_ALL_ACCESS),
            (&system, FILE_ALL_ACCESS),
            (&admins, FILE_ALL_ACCESS),
            (&users, FILE_GENERIC_READ),
            (&world, FILE_GENERIC_READ),
        ];
        set_dacl_entries(path, is_dir, ace_flags, &entries);
    }

    /// 以指定的（SID、存取遮罩）清單設定受保護的 DACL。
    fn set_dacl_entries(path: &Path, is_dir: bool, ace_flags: u32, entries: &[(&[u64], u32)]) {
        let mut acl_len = std::mem::size_of::<ACL>();
        for (sid, _) in entries {
            let slen = unsafe { GetLengthSid(sid.as_ptr() as PSID) } as usize;
            acl_len += std::mem::size_of::<ACCESS_ALLOWED_ACE>() - std::mem::size_of::<u32>() + slen;
        }
        acl_len = (acl_len + 3) & !3;
        let mut acl_buf = vec![0u64; acl_len.div_ceil(8)];
        let acl_ptr = acl_buf.as_mut_ptr().cast::<ACL>();
        assert_ne!(unsafe { InitializeAcl(acl_ptr, acl_len as u32, ACL_REVISION) }, 0);
        for (sid, mask) in entries {
            assert_ne!(
                unsafe {
                    AddAccessAllowedAceEx(
                        acl_ptr,
                        ACL_REVISION,
                        ace_flags,
                        *mask,
                        sid.as_ptr() as PSID,
                    )
                },
                0,
                "AddAccessAllowedAceEx 失敗：{}",
                unsafe { GetLastError() }
            );
        }
        let file = open_for_dacl(path, WRITE_DAC | READ_CONTROL, is_dir);
        let err = unsafe {
            SetSecurityInfo(
                file.as_raw_handle() as HANDLE,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                acl_ptr,
                std::ptr::null(),
            )
        };
        assert_eq!(err, 0, "設定測試用 DACL 失敗：{err}");
    }

    struct DaclSummary {
        protected: bool,
        has_user: bool,
        has_system: bool,
        has_admins: bool,
        has_users_group: bool,
        has_everyone: bool,
        other_sids: usize,
        unexpected_ace_types: usize,
    }

    fn inspect_file_dacl(path: &Path) -> DaclSummary {
        let user = current_user_sid();
        let system = well_known_sid(WinLocalSystemSid);
        let admins = well_known_sid(WinBuiltinAdministratorsSid);
        let users_grp = well_known_sid(WinBuiltinUsersSid);
        let world = well_known_sid(WinWorldSid);

        let file = open_for_dacl(path, READ_CONTROL, false);
        let mut needed = 0u32;
        unsafe {
            GetKernelObjectSecurity(
                file.as_raw_handle() as HANDLE,
                DACL_SECURITY_INFORMATION,
                std::ptr::null_mut(),
                0,
                &mut needed,
            );
        }
        assert!(needed > 0, "GetKernelObjectSecurity 查詢大小失敗");
        let mut sd_buf = vec![0u64; (needed as usize).div_ceil(8)];
        let sd_ptr = sd_buf.as_mut_ptr().cast();
        assert_ne!(
            unsafe {
                GetKernelObjectSecurity(
                    file.as_raw_handle() as HANDLE,
                    DACL_SECURITY_INFORMATION,
                    sd_ptr,
                    (sd_buf.len() * 8) as u32,
                    &mut needed,
                )
            },
            0,
            "GetKernelObjectSecurity 失敗：{}",
            unsafe { GetLastError() }
        );
        let mut control = 0u16;
        let mut rev = 0u32;
        assert_ne!(unsafe { GetSecurityDescriptorControl(sd_ptr, &mut control, &mut rev) }, 0);
        let mut present = 0;
        let mut defaulted = 0;
        let mut dacl: *mut ACL = std::ptr::null_mut();
        assert_ne!(
            unsafe { GetSecurityDescriptorDacl(sd_ptr, &mut present, &mut dacl, &mut defaulted) },
            0
        );
        assert!(present != 0 && !dacl.is_null(), "檔案缺少明確 DACL");

        let mut info = ACL_SIZE_INFORMATION::default();
        assert_ne!(
            unsafe {
                GetAclInformation(
                    dacl,
                    (&mut info as *mut ACL_SIZE_INFORMATION).cast(),
                    std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                    AclSizeInformation,
                )
            },
            0
        );
        let mut out = DaclSummary {
            protected: (control & SE_DACL_PROTECTED) != 0,
            has_user: false,
            has_system: false,
            has_admins: false,
            has_users_group: false,
            has_everyone: false,
            other_sids: 0,
            unexpected_ace_types: 0,
        };
        for i in 0..info.AceCount {
            let mut ace_ptr = std::ptr::null_mut();
            assert_ne!(unsafe { GetAce(dacl, i, &mut ace_ptr) }, 0);
            let hdr = unsafe { &*(ace_ptr as *const ACE_HEADER) };
            if hdr.AceType != ACCESS_ALLOWED_ACE_TYPE {
                out.unexpected_ace_types += 1;
                continue;
            }
            let ace = unsafe { &*(ace_ptr as *const ACCESS_ALLOWED_ACE) };
            let sid = (&ace.SidStart as *const u32) as PSID;
            let mut matched = false;
            if unsafe { EqualSid(sid, user.as_ptr() as PSID) } != 0 {
                out.has_user = true;
                matched = true;
            }
            if unsafe { EqualSid(sid, system.as_ptr() as PSID) } != 0 {
                out.has_system = true;
                matched = true;
            }
            if unsafe { EqualSid(sid, admins.as_ptr() as PSID) } != 0 {
                out.has_admins = true;
                matched = true;
            }
            if unsafe { EqualSid(sid, users_grp.as_ptr() as PSID) } != 0 {
                out.has_users_group = true;
                matched = true;
            }
            if unsafe { EqualSid(sid, world.as_ptr() as PSID) } != 0 {
                out.has_everyone = true;
                matched = true;
            }
            if !matched {
                out.other_sids += 1;
            }
        }
        out
    }

    fn assert_owner_only_dacl(path: &Path, context: &str) {
        let s = inspect_file_dacl(path);
        assert!(s.protected, "{context}：DACL 必須設定 SE_DACL_PROTECTED（阻斷繼承）");
        assert!(s.has_user, "{context}：DACL 必須包含目前使用者");
        assert!(s.has_system, "{context}：DACL 必須包含 SYSTEM");
        assert!(s.has_admins, "{context}：DACL 必須包含 Administrators");
        assert!(!s.has_users_group, "{context}：DACL 不得包含 BUILTIN\\Users");
        assert!(!s.has_everyone, "{context}：DACL 不得包含 Everyone");
        assert_eq!(s.other_sids, 0, "{context}：DACL 不得包含其他帳戶 SID");
        assert_eq!(s.unexpected_ace_types, 0, "{context}：DACL 不得含非預期 ACE 類別");
    }

    /// F2(a) Windows 原生：目錄具可繼承群組讀取權（Users／Everyone）時，新建 log 檔於建立當下即為受保護的擁有者限定 DACL。
    #[test]
    fn f2_windows_new_file_blocks_inherited_group_read_dacl() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("inherit-dir");
        fs::create_dir(&dir).unwrap();
        set_permissive_dacl(&dir, true, OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE);

        // 先以一般檔案確認目錄確實會繼承 Users／Everyone 讀取權。
        let probe = dir.join("plain-probe.txt");
        fs::write(&probe, b"probe").unwrap();
        let probe_dacl = inspect_file_dacl(&probe);
        assert!(
            probe_dacl.has_users_group || probe_dacl.has_everyone,
            "測試前置不成立：目錄未繼承 Users／Everyone 讀取權"
        );

        let log = dir.join("serialwrapd.log");
        let (mut handle, size) = NativeFsOps.open_append_private(&log, 0o600).unwrap();
        assert_eq!(size, 0);
        handle.write_all_flush(b"first-win-log\n").unwrap();
        drop(handle);

        assert_owner_only_dacl(&log, "F2(a) 新建 Windows log 檔");
    }

    /// F2(b) Windows 原生：既有檔已授權 Users／Everyone 讀取時，開檔收緊為受保護的擁有者限定 DACL 並保留既有內容。
    #[test]
    fn f2_windows_existing_file_with_other_read_is_tightened_and_preserved() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("serialwrapd.log");
        fs::write(&log, b"preexisting-win\n").unwrap();
        set_permissive_dacl(&log, false, 0);

        let before = inspect_file_dacl(&log);
        assert!(
            before.has_users_group && before.has_everyone,
            "測試前置不成立：既有檔未授權 Users／Everyone"
        );

        let (mut handle, size) = NativeFsOps.open_append_private(&log, 0o600).unwrap();
        assert_eq!(size, b"preexisting-win\n".len() as u64);
        handle.write_all_flush(b"appended-win\n").unwrap();
        drop(handle);

        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            "preexisting-win\nappended-win\n"
        );
        assert_owner_only_dacl(&log, "F2(b) 既有 Windows log 檔收緊後");
    }

    /// F2(c) Windows 原生：無 WRITE_DAC 權限的真實 handle 上 `SetSecurityInfo` 收緊必回 `ERROR_ACCESS_DENIED`，
    /// 且收緊失敗時 `open_append_private` 立即關閉 handle、不寫入任何位元組。
    #[test]
    fn f2_windows_tighten_failure_refuses_open_without_writing() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("serialwrapd.log");
        fs::write(&log, b"untouched-win\n").unwrap();

        // (1) 真實 Win32 handle 缺少 WRITE_DAC 時，apply_owner_dacl_to_handle 的 SetSecurityInfo 原生回 ERROR_ACCESS_DENIED。
        let dacl = OwnerOnlyDacl::build().expect("建立擁有者限定 DACL");
        let no_write_dac = open_for_dacl(&log, FILE_APPEND_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE, false);
        let err = apply_owner_dacl_to_handle(no_write_dac.as_raw_handle() as HANDLE, &dacl, &log)
            .expect_err("無 WRITE_DAC 的真實 handle 呼叫 SetSecurityInfo 必須失敗");
        assert_eq!(err.winerror, Some(ERROR_ACCESS_DENIED as i32), "{err:?}");
        drop(no_write_dac);

        // (2) 收緊失敗時 open_append_private_with 拒絕回傳可寫 handle、檔案內容保持不動。
        let res = open_append_private_with(&log, 0o600, |_h, _dacl, _p| {
            Err(windows_win32_error(ERROR_ACCESS_DENIED))
        });
        let err2 = match res {
            Ok(_) => panic!("收緊失敗時不得回傳可寫 handle"),
            Err(e) => e,
        };
        assert_eq!(err2.kind, PalErrorKind::PermissionDenied, "{err2:?}");
        assert_eq!(fs::read_to_string(&log).unwrap(), "untouched-win\n");
    }

    /// issue 444 W1（Windows 原生）：WAL 檔與 log 檔共用同一套開檔——目錄具可繼承的群組讀取權時，新建的 WAL／mirror
    /// 與輪替後的新檔於建立當下就是受保護的擁有者限定 DACL。
    #[test]
    fn w1_windows_wal_new_and_rotated_files_are_owner_only() {
        use crate::wal_fs::{WalFs, WindowsWalFs};
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("inherit-dir");
        fs::create_dir(&dir).unwrap();
        set_permissive_dacl(&dir, true, OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE);
        let wal = dir.join("raw.wal.ndjson");
        let mirror = dir.join("raw.mirror.log");
        let mut a = WindowsWalFs.open_append(&wal).unwrap();
        let mut b = WindowsWalFs.open_append(&mirror).unwrap();
        a.write_all_flush(b"x\n").unwrap();
        b.write_all_flush(b"x").unwrap();
        assert_owner_only_dacl(&wal, "W1 新建 WAL");
        assert_owner_only_dacl(&mirror, "W1 新建 mirror");
        a.close().unwrap();
        let archived = WindowsWalFs
            .rename_noreplace_or_suffix(&wal, &dir.join("raw.wal.ndjson.20261015-030617"))
            .unwrap();
        let mut again = WindowsWalFs.open_append(&wal).unwrap();
        again.write_all_flush(b"y\n").unwrap();
        assert_owner_only_dacl(&wal, "W1 輪替後的新 WAL");
        assert_owner_only_dacl(&archived, "W1 歸檔 WAL");
    }

    /// issue 444 W2（Windows 原生）：既有檔授權 Users／Everyone 讀取時，WAL 開檔就地收緊，內容不變且可繼續附加。
    #[test]
    fn w2_windows_wal_existing_file_is_tightened_in_place() {
        use crate::wal_fs::{WalFs, WindowsWalFs};
        let tmp = tempfile::tempdir().unwrap();
        let wal = tmp.path().join("raw.wal.ndjson");
        fs::write(&wal, b"old\n").unwrap();
        set_permissive_dacl(&wal, false, 0);
        let mut f = WindowsWalFs.open_append(&wal).unwrap();
        f.write_all_flush(b"new\n").unwrap();
        drop(f);
        assert_eq!(fs::read(&wal).unwrap(), b"old\nnew\n");
        assert_owner_only_dacl(&wal, "W2 既有 WAL 收緊後");
    }

    /// issue 444 W3（Windows 原生）：收緊失敗（含沒有 WRITE_DAC）時，WAL 路徑照常回傳可寫 handle 並回報原因。
    #[test]
    fn w3_windows_wal_tighten_failure_keeps_handle_writable() {
        let tmp = tempfile::tempdir().unwrap();
        let wal = tmp.path().join("raw.wal.ndjson");
        fs::write(&wal, b"old\n").unwrap();
        let opened = open_private_file(
            &wal,
            |_h, _dacl, _p| Err(windows_win32_error(ERROR_ACCESS_DENIED)),
            false,
            |code| windows_win32_error(code),
        )
        .unwrap();
        assert!(opened.tighten_error.is_some(), "應回報收緊失敗");
        let mut file = opened.file;
        file.write_all(b"new\n").unwrap();
        drop(file);
        assert_eq!(fs::read(&wal).unwrap(), b"old\nnew\n");
        // log 檔路徑（fail-closed）同一個失敗則拒絕。
        let closed = open_private_file(
            &wal,
            |_h, _dacl, _p| Err(windows_win32_error(ERROR_ACCESS_DENIED)),
            true,
            |code| windows_win32_error(code),
        );
        assert!(closed.is_err());
    }

    /// 必要能力缺少時預設讓測試失敗（避免情境沒執行卻顯示 PASS）；明知環境不支援才以 `SW_TEST_ALLOW_MISSING_CAPS=1`
    /// 略過，並輸出機器可辨的 `INSUFFICIENT-EVIDENCE` 標記。
    fn missing_capability(what: &str, error: &io::Error) {
        if std::env::var("SW_TEST_ALLOW_MISSING_CAPS").as_deref() == Ok("1") {
            eprintln!("INSUFFICIENT-EVIDENCE: 缺少測試必要能力，情境未執行：{what}：{error}");
            return;
        }
        panic!("缺少測試必要能力（情境無法執行，不得視為通過）：{what}：{error}");
    }

    /// issue 444 W4（Windows 原生）：目錄被拒絕，錯誤寫明路徑與原因。
    #[test]
    fn w4_windows_wal_directory_is_rejected() {
        use crate::wal_fs::{WalFs, WindowsWalFs};
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("raw.wal.ndjson");
        fs::create_dir(&sub).unwrap();
        let err = match WindowsWalFs.open_append(&sub) {
            Ok(_) => panic!("目錄必須拒絕"),
            Err(e) => e,
        };
        assert!(err.py_message.contains("目錄") && err.py_message.contains("raw.wal.ndjson"), "{err:?}");
        // 讀取端（啟動掃描／wal export）：同樣寫明路徑與原因。
        let err = match WindowsWalFs.open_read(&sub) {
            Ok(_) => panic!("目錄必須拒絕"),
            Err(e) => e,
        };
        assert!(err.py_message.contains("Is a directory"), "{err:?}");
        assert!(err.py_message.contains("raw.wal.ndjson"), "{err:?}");
    }

    /// issue 444 W4（Windows 原生）：符號連結（需權限建立）拒絕且不動目標；讀取端同樣拒絕，不採用連結指向的檔案。
    #[test]
    fn w4_windows_wal_symlink_is_rejected_for_append_and_read() {
        use crate::wal_fs::{WalFs, WindowsWalFs};
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("target.txt");
        fs::write(&target, b"keep").unwrap();
        let link = tmp.path().join("link.wal");
        if let Err(error) = std::os::windows::fs::symlink_file(&target, &link) {
            missing_capability("建立符號連結（需開發者模式或提權）", &error);
            return;
        }
        let err = match WindowsWalFs.open_append(&link) {
            Ok(_) => panic!("符號連結必須拒絕"),
            Err(e) => e,
        };
        assert!(err.py_message.contains("符號連結"), "{err:?}");
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        let err = match WindowsWalFs.open_read(&link) {
            Ok(_) => panic!("讀取端符號連結必須拒絕"),
            Err(e) => e,
        };
        assert!(err.py_message.contains("符號連結"), "{err:?}");
    }

    /// issue 444 W1（Windows 原生）：新建檔在收緊動作執行之前就已是受保護的擁有者限定 DACL（建檔當下即私有）。
    /// 收緊回呼是第一個能觀察該檔案的地方；若建檔時不帶安全描述元、只靠事後的 `SetSecurityInfo`，此處會轉紅。
    #[test]
    fn w1_windows_new_file_is_owner_only_before_tighten_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("inherit-dir");
        fs::create_dir(&dir).unwrap();
        set_permissive_dacl(&dir, true, OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE);
        let wal = dir.join("raw.wal.ndjson");
        let opened = open_private_file(
            &wal,
            |handle, dacl, p| {
                assert_owner_only_dacl(p, "W1 收緊前（建檔當下）");
                apply_owner_dacl_to_handle(handle, dacl, p)
            },
            false,
            |code| windows_win32_error(code),
        )
        .unwrap();
        assert!(opened.tighten_error.is_none(), "{:?}", opened.tighten_error);
        drop(opened);
        assert_owner_only_dacl(&wal, "W1 收緊後");
    }

    /// issue 444 W3（Windows 原生）：既有檔的有效權限只允許追加（不含 `WRITE_DAC`、`READ_CONTROL`、`FILE_READ_ATTRIBUTES`）時，
    /// 第一次與第二次開檔都被拒，仍須退到與 0.5.2 相同的最低追加權限照常記錄，並回報「無法收緊」。
    #[test]
    fn w3_windows_wal_falls_back_to_minimum_append_access() {
        use crate::wal_fs::{WalFs, WindowsWalFs};
        let tmp = tempfile::tempdir().unwrap();
        let wal = tmp.path().join("raw.wal.ndjson");
        fs::write(&wal, b"old\n").unwrap();
        let user = current_user_sid();
        let owner_rights = well_known_sid(WinCreatorOwnerRightsSid);
        // OWNER RIGHTS 只給 SYNCHRONIZE：抑制擁有者的隱含 READ_CONTROL／WRITE_DAC。
        set_dacl_entries(
            &wal,
            false,
            0,
            &[
                (&owner_rights, SYNCHRONIZE),
                (&user, FILE_APPEND_DATA | FILE_READ_DATA | SYNCHRONIZE),
            ],
        );
        // 前置：第一階（含 WRITE_DAC）與第二階（含 FILE_READ_ATTRIBUTES）確實都會被拒。
        for (label, access) in [
            ("第一階", FILE_APPEND_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | WRITE_DAC | SYNCHRONIZE),
            ("第二階", FILE_APPEND_DATA | FILE_READ_ATTRIBUTES | SYNCHRONIZE),
        ] {
            let wide = wide_path(&wal);
            let handle = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    access,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    std::ptr::null_mut(),
                )
            };
            let code = unsafe { GetLastError() };
            if handle != INVALID_HANDLE_VALUE {
                unsafe { CloseHandle(handle) };
            }
            assert!(
                handle == INVALID_HANDLE_VALUE && code == ERROR_ACCESS_DENIED,
                "測試前置不成立：{label}的開檔應被拒（handle 有效={}、錯誤碼={code}）",
                handle != INVALID_HANDLE_VALUE
            );
        }
        let opened = WindowsWalFs.open_append_private(&wal).expect("退到最低追加權限後應能開檔");
        assert!(opened.tighten_error.is_some(), "無法收緊必須回報原因");
        let mut file = opened.file;
        file.write_all_flush(b"new\n").unwrap();
        file.close().unwrap();
        let mut content = Vec::new();
        open_for_dacl(&wal, FILE_READ_DATA | SYNCHRONIZE, false)
            .read_to_end(&mut content)
            .unwrap();
        assert_eq!(content, b"old\nnew\n", "內容不缺、不重複");
    }

    #[test]
    fn atomic_replace_retries_all_permission_error_win32_codes() {
        let mut attempts = 0;
        let mut delays = Vec::new();
        replace_with_permission_retries(
            || {
                attempts += 1;
                if attempts < 3 {
                    let winerror = if attempts == 1 { 5 } else { 32 };
                    Err(PalError::new(
                        PalErrorKind::PermissionDenied,
                        Some(13),
                        Some(winerror),
                        "busy",
                        "busy",
                    ))
                } else {
                    Ok(())
                }
            },
            |delay| delays.push(delay),
        )
        .unwrap();
        assert_eq!(attempts, 3);
        assert_eq!(
            delays,
            [Duration::from_millis(10), Duration::from_millis(20)]
        );
    }

    #[test]
    fn atomic_replace_stops_after_six_attempts() {
        let mut attempts = 0;
        let mut delays = Vec::new();
        let result = replace_with_permission_retries(
            || {
                attempts += 1;
                Err(PalError::new(
                    PalErrorKind::PermissionDenied,
                    Some(13),
                    Some(32),
                    "busy",
                    "busy",
                ))
            },
            |delay| delays.push(delay),
        );
        assert!(result.is_err());
        assert_eq!(attempts, 6);
        assert_eq!(delays.len(), 5);
        assert_eq!(delays[0], Duration::from_millis(10));
        assert_eq!(delays[4], Duration::from_millis(160));
    }
}
