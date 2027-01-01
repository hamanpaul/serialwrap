//! Windows 檔案讀寫、連結與跨行程鎖。

use crate::fs_ops::{FileLockGuard, FsOps, LinkKind};
use crate::traits::{
    windows_crt_errno, windows_crt_error, windows_message, windows_win32_error, FsRead, PalError,
    PalErrorKind, PalResult,
};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::FileTypeExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_ALREADY_EXISTS, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, GetSecurityInfo, SetSecurityInfo, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    AddAccessAllowedAceEx, CreateWellKnownSid, EqualSid, GetLengthSid, GetTokenInformation,
    InitializeAcl, InitializeSecurityDescriptor, IsValidSid, SetSecurityDescriptorControl,
    SetSecurityDescriptorDacl, SetSecurityDescriptorOwner, TokenUser, ACCESS_ALLOWED_ACE, ACE_FLAGS, ACL,
    ACL_REVISION, CONTAINER_INHERIT_ACE, OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION,
    DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SECURITY_MAX_SID_SIZE, SE_DACL_PROTECTED,
    TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_USER, WELL_KNOWN_SID_TYPE, WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, CreateSymbolicLinkW, GetFileAttributesW, GetFileInformationByHandle, GetFileType, CREATE_NEW,
    FILE_GENERIC_WRITE,
    LockFileEx, MoveFileExW, SetFileAttributesW, BY_HANDLE_FILE_INFORMATION, FILE_ALL_ACCESS,
    FILE_APPEND_DATA, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_READONLY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK, INVALID_FILE_ATTRIBUTES,
    LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY, MOVEFILE_REPLACE_EXISTING, OPEN_EXISTING,
    MOVEFILE_WRITE_THROUGH, OPEN_ALWAYS, READ_CONTROL, SYMBOLIC_LINK_FLAG_ALLOW_UNPRIVILEGED_CREATE,
    SYMBOLIC_LINK_FLAG_DIRECTORY, SYNCHRONIZE, WRITE_DAC,
};
use windows_sys::Win32::System::IO::OVERLAPPED;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::UI::Shell::GetUserProfileDirectoryW;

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
            // 相對的目標是相對於連結所在的目錄，不是目前的工作目錄；絕對路徑 join 後不變。
            copy_tree(&parent_dir(link).join(target), link)?;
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
    fn modified_ns(&self, p: &Path) -> PalResult<i128> { crate::fs_ops::modified_ns(p) }
    fn digest_stamp(&self, path: &Path) -> Option<crate::traits::DigestStamp> {
        super::native_digest_stamp(path)
    }
    fn read_stamped(&self, path: &Path, stamp: &mut Option<crate::traits::DigestStamp>) -> PalResult<Vec<u8>> {
        NativeFsRead.read_stamped(path, stamp)
    }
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
    fn modified_ns(&self, p: &Path) -> PalResult<i128> { crate::fs_ops::modified_ns(p) }
    fn digest_stamp(&self, path: &Path) -> Option<crate::traits::DigestStamp> {
        super::native_digest_stamp(path)
    }
    fn read_stamped(&self, path: &Path, stamp: &mut Option<crate::traits::DigestStamp>) -> PalResult<Vec<u8>> {
        if path.is_dir() && !has_trailing_separator(path) { return Err(windows_crt_error(13)); }
        super::native_read_stamped(path, stamp).map_err(file_error)
    }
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
        Self::build_with(0)
    }

    /// `inherit` 為 ACE 繼承旗標；目錄要讓其中新建的檔案也只限同一批帳戶。
    fn build_with(inherit: ACE_FLAGS) -> PalResult<Self> {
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
                AddAccessAllowedAceEx(
                    acl_ptr,
                    ACL_REVISION,
                    inherit,
                    FILE_ALL_ACCESS,
                    sid.as_ptr() as PSID,
                )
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
    // SAFETY: GetCurrentProcess 回傳虛擬 handle，永遠有效。
    process_user_sid(unsafe { GetCurrentProcess() })
}

fn open_token(process: HANDLE) -> PalResult<OwnedHandle> {
    let mut raw_token: HANDLE = std::ptr::null_mut();
    // SAFETY: process 由呼叫端持有；OpenProcessToken 只取 TOKEN_QUERY。
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut raw_token) } == 0 {
        return Err(last_win32_error());
    }
    Ok(OwnedHandle(raw_token))
}

/// 行程主要權杖的一項資訊；`process` 須含 `PROCESS_QUERY_LIMITED_INFORMATION`。
/// 內容裡的指標指向這個緩衝本身，只在它存活期間有效。
pub(crate) fn process_token(process: HANDLE, class: TOKEN_INFORMATION_CLASS) -> PalResult<Vec<u64>> {
    let token = open_token(process)?;
    let mut needed = 0u32;
    // SAFETY: null buffer 只查詢所需大小。
    unsafe {
        GetTokenInformation(token.0, class, std::ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 {
        return Err(last_win32_error());
    }
    let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
    // SAFETY: buf 已依 needed 配置且 8-byte 對齊。
    if unsafe {
        GetTokenInformation(
            token.0,
            class,
            buf.as_mut_ptr().cast(),
            (buf.len() * 8) as u32,
            &mut needed,
        )
    } == 0
    {
        return Err(last_win32_error());
    }
    Ok(buf)
}

fn process_user_sid(process: HANDLE) -> PalResult<Vec<u64>> {
    let buf = process_token(process, TokenUser)?;
    // SAFETY: GetTokenInformation(TokenUser) 在緩衝起點填入 TOKEN_USER。
    let user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    let sid = user.User.Sid;
    // SAFETY: sid 來自有效的 TOKEN_USER。
    if sid.is_null() || unsafe { IsValidSid(sid) } == 0 {
        return Err(PalError::plain(PalErrorKind::Io, "使用者 SID 無效"));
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
    let (file, size) = open_private_file(p, tighten).map_err(|error| match error {
        PrivateOpenError::Os(code) => {
            crate::fs_ops::with_filename(windows_crt_error(windows_crt_errno(code)), p)
        }
        PrivateOpenError::Other(error) => error,
    })?;
    Ok((
        Box::new(crate::fs_ops::StdAppendFile {
            file,
            map: file_error,
        }),
        size,
    ))
}

/// [`open_private_file`] 的失敗：`Os` 為 `CreateFileW` 本身失敗的 Win32 錯誤碼（由呼叫端決定對映與是否降級），
/// `Other` 為開檔之後的拒絕（非一般檔案、收緊失敗等）。
pub(crate) enum PrivateOpenError {
    Os(u32),
    Other(PalError),
}

/// 私有附加開檔：log 檔（收緊失敗即拒絕）與 WAL／mirror（issue 444，收緊失敗由呼叫端決定如何處理）共用。
pub(crate) fn open_private_file<F>(p: &Path, tighten: F) -> Result<(File, u64), PrivateOpenError>
where
    F: FnOnce(HANDLE, &OwnerOnlyDacl, &Path) -> PalResult<()>,
{
    let dacl = OwnerOnlyDacl::build().map_err(PrivateOpenError::Other)?;
    let mut sd = dacl.make_protected_sd().map_err(PrivateOpenError::Other)?;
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
    // SAFETY: wide 為 NUL 結尾 UTF-16，sa／sd／dacl 在 CreateFileW 期間皆保持有效。
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_APPEND_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | WRITE_DAC | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &sa,
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(PrivateOpenError::Os(unsafe { GetLastError() }));
    }
    // SAFETY: handle 由 CreateFileW 剛配置，移交給 File 確保任意提早返回皆關閉。
    let file = unsafe { File::from_raw_handle(handle as _) };
    // SAFETY: handle 由仍存活的 file 持有。
    let ftype = unsafe { GetFileType(file.as_raw_handle() as HANDLE) };
    if ftype != FILE_TYPE_DISK {
        return Err(PrivateOpenError::Other(PalError::plain(
            PalErrorKind::InvalidInput,
            "不是一般檔案",
        )));
    }
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: handle 由 file 持有，info 為可寫的有效結構。
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) } == 0 {
        return Err(PrivateOpenError::Other(last_win32_error()));
    }
    if info.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        return Err(PrivateOpenError::Other(PalError::plain(
            PalErrorKind::InvalidInput,
            "不是一般檔案",
        )));
    }
    // 在同一個已開啟 handle 上強制收緊為受保護的擁有者限定 DACL（既有檔移除他人權限、新檔確保 SE_DACL_PROTECTED 落盤）；
    // 收緊失敗時 file 立即關閉、絕不回傳可寫 handle（FR-io-02）。
    tighten(file.as_raw_handle() as HANDLE, &dacl, p).map_err(PrivateOpenError::Other)?;
    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    Ok((file, size))
}

/// 建立只有擁有者可讀的新檔（落地檔用，issue 444 同一套受保護 DACL）：`CREATE_NEW`，名稱已存在（含 reparse point 與
/// delete pending）一律失敗。建檔當下即套用，不繼承父目錄的 ACL；共用旗標與 std 開檔預設相同（可在開著時刪除）。
pub(crate) fn create_new_private_file(p: &Path) -> PalResult<File> {
    let dacl = OwnerOnlyDacl::build()?;
    let mut sd = dacl.make_protected_sd()?;
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: (&mut sd as *mut SECURITY_DESCRIPTOR).cast(),
        bInheritHandle: 0,
    };
    let wide = wide_path(p);
    // SAFETY: wide 為 NUL 結尾 UTF-16，sa／sd／dacl 在 CreateFileW 期間皆保持有效。
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            &sa,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(file_error(io::Error::last_os_error()));
    }
    // SAFETY: handle 由 CreateFileW 剛配置，移交給 File 唯一持有。
    Ok(unsafe { File::from_raw_handle(handle as _) })
}

/// issue 414：供 `CreateNamedPipeW` 等 API 使用的擁有者限定安全屬性；借用期間須保持存活。
pub(crate) struct OwnerSecurity {
    dacl: OwnerOnlyDacl,
    owner: Vec<u64>,
    descriptor: SECURITY_DESCRIPTOR,
    attributes: SECURITY_ATTRIBUTES,
}

impl OwnerSecurity {
    pub(crate) fn new() -> PalResult<Self> {
        Self::with_inheritance(0)
    }

    fn with_inheritance(inherit: ACE_FLAGS) -> PalResult<Self> {
        Ok(Self {
            dacl: OwnerOnlyDacl::build_with(inherit)?,
            owner: query_current_user_sid()?,
            descriptor: SECURITY_DESCRIPTOR::default(),
            attributes: SECURITY_ATTRIBUTES::default(),
        })
    }

    /// 回傳的指標只在 `self` 未移動且存活時有效。
    pub(crate) fn attributes(&mut self) -> PalResult<*const SECURITY_ATTRIBUTES> {
        self.descriptor = self.dacl.make_protected_sd()?;
        let descriptor = (&mut self.descriptor as *mut SECURITY_DESCRIPTOR) as PSECURITY_DESCRIPTOR;
        // SAFETY: descriptor 已初始化；owner 為有效 SID，兩者都由 self 持有。
        if unsafe { SetSecurityDescriptorOwner(descriptor, self.owner.as_ptr() as PSID, 0) } == 0 {
            return Err(last_win32_error());
        }
        self.attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.cast(),
            bInheritHandle: 0,
        };
        Ok(&self.attributes)
    }
}

/// 目前使用者的設定檔目錄，由系統依帳戶查出；不看 `USERPROFILE` 這類可以逐個視窗改變的環境變數。
pub(crate) fn profile_dir() -> PalResult<PathBuf> {
    // SAFETY: GetCurrentProcess 回傳虛擬 handle，永遠有效。
    let token = open_token(unsafe { GetCurrentProcess() })?;
    let mut text = vec![0u16; 32_768];
    let mut len = text.len() as u32;
    // SAFETY: text 可寫入 len 個 u16；token 含 TOKEN_QUERY。
    if unsafe { GetUserProfileDirectoryW(token.0, text.as_mut_ptr(), &mut len) } == 0 {
        return Err(last_win32_error());
    }
    let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
    Ok(std::ffi::OsString::from_wide(&text[..end]).into())
}

/// 目前使用者 SID 的文字形式（`S-1-…`），用於每位使用者各自的目錄名稱。
pub(crate) fn current_user_sid_text() -> PalResult<String> {
    // SAFETY: GetCurrentProcess 回傳虛擬 handle，永遠有效。
    user_sid_text(unsafe { GetCurrentProcess() })
}

/// 行程使用者 SID 的文字形式；`process` 的要求同 [`process_token`]。
pub(crate) fn user_sid_text(process: HANDLE) -> PalResult<String> {
    let sid = process_user_sid(process)?;
    let mut text = std::ptr::null_mut();
    // SAFETY: sid 有效；text 成功時由 LocalFree 釋放。
    if unsafe { ConvertSidToStringSidW(sid.as_ptr() as PSID, &mut text) } == 0 {
        return Err(last_win32_error());
    }
    // SAFETY: 成功時 text 為 NUL 結尾 UTF-16。
    unsafe {
        let len = (0..).take_while(|i| *text.add(*i) != 0).count();
        let value = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Ok(value)
    }
}

/// issue 414：建立只限目前使用者的目錄（內容繼承同一 DACL）。已存在時必須是目前使用者擁有的真實目錄，
/// 其他帳戶預先建立的同名目錄或 reparse point 一律拒絕；驗證與收緊使用同一個 handle。
pub(crate) fn owner_dir(path: &Path) -> PalResult<()> {
    let inherit = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;
    let mut security = OwnerSecurity::with_inheritance(inherit)?;
    let attributes = security.attributes()?;
    let wide = wide_path(path);
    // SAFETY: wide 以 NUL 結尾；attributes 由 security 持有。
    if unsafe { CreateDirectoryW(wide.as_ptr(), attributes) } == 0 {
        // SAFETY: 緊接在失敗的 Win32 呼叫之後讀取。
        let code = unsafe { GetLastError() };
        if code != ERROR_ALREADY_EXISTS {
            return Err(windows_win32_error(code));
        }
    }
    // SAFETY: wide 以 NUL 結尾；以 backup semantics 開目錄本身且不跟隨連結。
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            READ_CONTROL | WRITE_DAC | FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(last_win32_error());
    }
    let handle = OwnedHandle(handle);
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: handle 有效，info 可寫。
    if unsafe { GetFileInformationByHandle(handle.0, &mut info) } == 0 {
        return Err(last_win32_error());
    }
    if info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
        || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
    {
        return Err(PalError::plain(PalErrorKind::InvalidInput, "分享工作目錄必須是真實目錄"));
    }
    let (mut owner, mut descriptor): (PSID, PSECURITY_DESCRIPTOR) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: 只查詢 owner；descriptor 於下方釋放。
    let status = unsafe {
        GetSecurityInfo(
            handle.0,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(windows_win32_error(status));
    }
    // SAFETY: owner 指向 descriptor 內的有效 SID，比較後才釋放 descriptor。
    let mine = unsafe {
        let equal = !owner.is_null() && EqualSid(owner, security.owner.as_ptr() as PSID) != 0;
        LocalFree(descriptor);
        equal
    };
    if !mine {
        return Err(PalError::plain(PalErrorKind::PermissionDenied, "分享工作目錄不屬於目前使用者"));
    }
    apply_owner_dacl_to_handle(handle.0, &security.dacl, path)
}

/// 測試用：DACL 只含目前使用者、SYSTEM 與 Administrators 的允許項目。
#[cfg(test)]
pub(crate) fn only_owner_entries(path: &Path) -> PalResult<bool> {
    use windows_sys::Win32::Security::{Authorization::GetNamedSecurityInfoW, GetAce};
    let allowed = [
        query_current_user_sid()?,
        create_well_known_sid(WinLocalSystemSid)?,
        create_well_known_sid(WinBuiltinAdministratorsSid)?,
    ];
    let wide = wide_path(path);
    let (mut dacl, mut descriptor): (*mut ACL, PSECURITY_DESCRIPTOR) = (std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: 只查詢 DACL；descriptor 於下方釋放。
    let status = unsafe {
        GetNamedSecurityInfoW(
            wide.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(windows_win32_error(status));
    }
    // SAFETY: dacl 在 descriptor 釋放前有效；每個 ACE 的 SID 緊接在 SidStart。
    unsafe {
        let mut only = !dacl.is_null() && (*dacl).AceCount > 0;
        for index in 0..if dacl.is_null() { 0 } else { (*dacl).AceCount } {
            let mut entry = std::ptr::null_mut();
            only &= GetAce(dacl, u32::from(index), &mut entry) != 0;
            if !only {
                break;
            }
            let sid = std::ptr::addr_of!((*entry.cast::<ACCESS_ALLOWED_ACE>()).SidStart) as PSID;
            only &= allowed.iter().any(|a| EqualSid(sid, a.as_ptr() as PSID) != 0);
        }
        LocalFree(descriptor);
        Ok(only)
    }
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
        apply_owner_dacl_to_handle, open_append_private_with, replace_with_permission_retries,
        wide_path, NativeFsOps, OwnerOnlyDacl,
    };
    use std::io::Read as _;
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
use windows_sys::Win32::UI::Shell::GetUserProfileDirectoryW;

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
        assert_eq!(err, 0, "設定測試用寬鬆 DACL 失敗：{err}");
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

    /// issue 444 V1（Windows 原生）：目錄具可繼承的群組讀取權時，新建的 WAL／mirror 與輪替後的新檔，於建立當下
    /// 就是受保護的擁有者限定 DACL。
    #[test]
    fn v1_windows_wal_new_and_rotated_files_are_owner_only() {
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
        assert_owner_only_dacl(&wal, "V1 新建 WAL");
        assert_owner_only_dacl(&mirror, "V1 新建 mirror");
        a.close().unwrap();
        let archived = WindowsWalFs
            .rename_noreplace_or_suffix(&wal, &dir.join("raw.wal.ndjson.20261015-030617"))
            .unwrap();
        let mut again = WindowsWalFs.open_append(&wal).unwrap();
        again.write_all_flush(b"y\n").unwrap();
        assert_owner_only_dacl(&wal, "V1 輪替後的新 WAL");
        assert_owner_only_dacl(&archived, "V1 歸檔 WAL");
    }

    /// issue 444 V1（Windows 原生）：新建檔在收緊動作執行之前就已是受保護的擁有者限定 DACL，且收緊被注入為失敗時
    /// 仍是（證明建檔當下就對，不是先寬後緊）。
    /// 落地檔（D2）：父目錄給 Users、Everyone 讀取權時，新檔仍只有擁有者可讀；名稱已存在時失敗、不取代；檔案可寫、可讀回、
    /// 開著時可刪除。
    #[test]
    fn windows_spool_files_are_owner_only_under_permissive_parent() {
        let root = tempfile::tempdir().unwrap();
        set_permissive_dacl(
            root.path(),
            true,
            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
        );
        let dir = root.path().join("spool");
        let spool = match crate::spool_fs::native().open_dir(&dir) {
            Ok(spool) => spool,
            Err(error) => panic!("open_dir 失敗：{error:?}"),
        };
        let mut file = spool.create("swsp-1-c1.spool").expect("建立落地檔");
        file.append(b"secret").unwrap();
        let path = dir.join("swsp-1-c1.spool");
        assert_owner_only_dacl(&path, "落地檔不得繼承父目錄的讀取權");
        assert!(spool.create("swsp-1-c1.spool").is_err(), "名稱已存在不得取代");
        assert_eq!(spool.read_at("swsp-1-c1.spool", 0, 6).unwrap(), b"secret");
        fs::remove_file(&path).expect("寫入 handle 仍開著時可刪除");
        drop(file);
    }

    #[test]
    fn v1_windows_new_file_is_owner_only_before_tighten_runs() {
        use crate::wal_fs::WindowsWalFs;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("inherit-dir");
        fs::create_dir(&dir).unwrap();
        set_permissive_dacl(&dir, true, OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE);
        let wal = dir.join("raw.wal.ndjson");
        let opened = WindowsWalFs
            .open_append_private_with(&wal, |_handle, _dacl, p| {
                assert_owner_only_dacl(p, "V1 收緊前（建檔當下）");
                Err(windows_win32_error(ERROR_ACCESS_DENIED))
            })
            .unwrap();
        assert!(opened.tighten_error.is_some(), "注入的收緊失敗必須回報");
        drop(opened);
        assert_owner_only_dacl(&wal, "V1 收緊失敗後");
    }

    /// issue 444 V2（Windows 原生）：既有檔授權 Users／Everyone 讀取時，WAL 開檔就地收緊，內容不變且可繼續附加。
    #[test]
    fn v2_windows_wal_existing_file_is_tightened_in_place() {
        use crate::wal_fs::{WalFs, WindowsWalFs};
        let tmp = tempfile::tempdir().unwrap();
        let wal = tmp.path().join("raw.wal.ndjson");
        fs::write(&wal, b"old\n").unwrap();
        set_permissive_dacl(&wal, false, 0);
        let mut f = WindowsWalFs.open_append(&wal).unwrap();
        f.write_all_flush(b"new\n").unwrap();
        drop(f);
        assert_eq!(fs::read(&wal).unwrap(), b"old\nnew\n");
        assert_owner_only_dacl(&wal, "V2 既有 WAL 收緊後");
    }

    /// issue 444 V2（Windows 原生）：既有檔收緊失敗時照常寫入，內容不動。
    #[test]
    fn v2_windows_wal_tighten_failure_keeps_handle_writable() {
        use crate::wal_fs::WindowsWalFs;
        let tmp = tempfile::tempdir().unwrap();
        let wal = tmp.path().join("raw.wal.ndjson");
        fs::write(&wal, b"old\n").unwrap();
        let opened = WindowsWalFs
            .open_append_private_with(&wal, |_h, _dacl, _p| Err(windows_win32_error(ERROR_ACCESS_DENIED)))
            .unwrap();
        assert!(opened.tighten_error.is_some(), "應回報收緊失敗");
        let mut file = opened.file;
        file.write_all_flush(b"new\n").unwrap();
        file.close().unwrap();
        assert_eq!(fs::read(&wal).unwrap(), b"old\nnew\n");
    }

    /// issue 444 V4（Windows 原生）：能收緊的開檔被拒絕（有效權限不含 `WRITE_DAC`／`READ_CONTROL`）時，改用 0.5.2 原本的
    /// 開檔參數照常寫入，並把該拒絕記為收緊失敗（只有兩級）。
    #[test]
    fn v4_windows_wal_denied_open_falls_back_to_legacy_open() {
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
        // 前置：能收緊的開檔確實被拒。
        let wide = wide_path(&wal);
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                FILE_APPEND_DATA | FILE_READ_ATTRIBUTES | READ_CONTROL | WRITE_DAC | SYNCHRONIZE,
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
            "測試前置不成立：能收緊的開檔應被拒（錯誤碼={code}）"
        );
        let opened = WindowsWalFs.open_append_private(&wal).expect("退到 0.5.2 的開檔參數後應能開檔");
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

    /// issue 444 V4（Windows 原生）：目錄不降級、直接失敗（既有的開檔失敗處理）。
    #[test]
    fn v4_windows_wal_directory_is_rejected() {
        use crate::wal_fs::{WalFs, WindowsWalFs};
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("raw.wal.ndjson");
        fs::create_dir(&sub).unwrap();
        assert!(WindowsWalFs.open_append(&sub).is_err());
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

#[cfg(test)]
mod coverage_v053 {
    use super::*;

    #[test]
    fn native_metadata_read_stamps_and_directory_removal_preserve_bytes() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("data");
        fs::write(&path, b"contents").unwrap();
        let native = NativeFsOps;
        assert!(native.is_file(&path));
        assert!(NativeFsRead.is_file(&path));
        assert!(!native.is_file(root.path()));
        assert!(!native.is_file(&root.path().join("absent")));
        let expected = native.digest_stamp(&path).expect("Windows 檔案身分");
        let mut stamp = None;
        assert_eq!(native.read_stamped(&path, &mut stamp).unwrap(), b"contents");
        assert_eq!(stamp, Some(expected));
        assert!(NativeFsRead.modified_ns(&path).unwrap() > 0);
        assert_eq!(native.read_link(&path).unwrap(), None);
        assert_eq!(native.read_link(&root.path().join("absent")).unwrap(), None);
        let dir = root.path().join("empty");
        fs::create_dir(&dir).unwrap();
        native.remove_dir(&dir).unwrap();
        assert!(!dir.exists());
        assert_eq!(
            native.remove_dir(&dir).unwrap_err().kind,
            PalErrorKind::NotFound
        );
        assert_eq!(native.file_size(&root.path().join("absent")).unwrap(), None);
        assert!(!native
            .remove_file_if_exists(&root.path().join("absent"))
            .unwrap());
    }

    #[test]
    fn tree_copy_rejects_existing_destination_and_file_source_without_overwrite() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let destination = root.path().join("destination");
        fs::create_dir_all(source.join("nested")).unwrap();
        fs::write(source.join("nested/data"), b"payload").unwrap();
        copy_tree(&source, &destination).unwrap();
        assert_eq!(
            fs::read(destination.join("nested/data")).unwrap(),
            b"payload"
        );
        let error = copy_tree(&source, &destination).unwrap_err();
        assert_eq!(error.kind, PalErrorKind::InvalidInput);
        assert_eq!(error.py_message, "copy_tree 目的路徑已存在");
        let rejected = root.path().join("rejected");
        let error = copy_tree(&source.join("nested/data"), &rejected).unwrap_err();
        assert_eq!(error.kind, PalErrorKind::InvalidInput);
        assert_eq!(error.py_message, "copy_tree 來源不是目錄");
        assert!(!rejected.exists());
        assert_eq!(
            fs::read(destination.join("nested/data")).unwrap(),
            b"payload"
        );
        let error = link_or_copy(&rejected, &source, || Err(5)).unwrap_err();
        assert_eq!(error.kind, PalErrorKind::PermissionDenied);
        assert_eq!(error.winerror, Some(5));
        assert!(!rejected.exists());
    }

    #[test]
    fn readonly_attributes_are_cleared_and_temporary_paths_are_cleaned() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("readonly");
        fs::write(&path, b"preserved").unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        assert!(fs::metadata(&path).unwrap().permissions().readonly());
        clear_readonly(&path).unwrap();
        assert!(!fs::metadata(&path).unwrap().permissions().readonly());
        assert_eq!(fs::read(&path).unwrap(), b"preserved");
        clear_readonly(&path).unwrap();
        assert_eq!(
            clear_readonly(&root.path().join("absent"))
                .unwrap_err()
                .winerror,
            Some(2)
        );
        let (mut file, temporary) = create_temp_file(&path).unwrap();
        file.write_all(b"temporary").unwrap();
        drop(file);
        {
            let _cleanup = TempPath::new(temporary.clone());
        }
        assert!(!temporary.exists());
        assert_eq!(fs::read(&path).unwrap(), b"preserved");
        let missing_parent = root.path().join("missing/file");
        assert!(
            matches!(create_temp_file(&missing_parent), Err(error) if error.kind == PalErrorKind::NotFound)
        );
        remove_path(&path).unwrap();
        assert!(!path.exists());
        remove_path(&path).unwrap();
    }
}
