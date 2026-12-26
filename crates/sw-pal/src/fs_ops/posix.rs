//! POSIX 檔案讀寫、連結與跨行程鎖。

use crate::fs_ops::{FileLockGuard, FsOps, LinkKind};
use crate::traits::{posix_io_error, FsRead, PalError, PalErrorKind, PalResult};
use std::ffi::{CStr, CString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{symlink, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, Default)]
pub struct NativeFsRead;

/// POSIX 寫入面與跨行程鎖。
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeFsOps;

/// 讀取目前測試行程的 primary 與 supplementary group；僅供 POSIX test-fakes fixture 使用。
#[cfg(feature = "test-fakes")]
#[allow(clippy::useless_conversion)] // 某些 POSIX 的 gid_t 可能寬於 u32；測試介面固定 u32 並在轉換失敗時停止。
pub fn test_process_groups() -> PalResult<(u32, Vec<u32>)> {
    // SAFETY: getegid 不接收指標；getgroups(0, null) 只查詢 supplementary group 數量。
    let primary = u32::try_from(unsafe { libc::getegid() }).map_err(|_| {
        PalError::plain(PalErrorKind::InvalidInput, "POSIX primary group 超出測試支援範圍")
    })?;
    let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
    if count < 0 {
        return Err(posix_io_error(io::Error::last_os_error()));
    }
    let mut groups = vec![0 as libc::gid_t; count as usize];
    if count > 0 {
        // SAFETY: groups 有 count 個可寫 gid_t；count 是 getgroups 回傳的容量。
        let written = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
        if written < 0 {
            return Err(posix_io_error(io::Error::last_os_error()));
        }
        groups.truncate(written as usize);
    }
    let groups = groups
        .into_iter()
        .map(|group| {
            u32::try_from(group).map_err(|_| {
                PalError::plain(PalErrorKind::InvalidInput, "POSIX supplementary group 超出測試支援範圍")
            })
        })
        .collect::<PalResult<Vec<_>>>()?;
    Ok((primary, groups))
}

/// 設定測試暫存檔案的 group；僅供 POSIX test-fakes fixture 使用。
#[cfg(feature = "test-fakes")]
pub fn test_set_path_group(path: &Path, group: u32) -> PalResult<()> {
    let metadata = fs::metadata(path).map_err(posix_io_error)?;
    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        PalError::plain(PalErrorKind::InvalidInput, "測試路徑包含 NUL")
    })?;
    // SAFETY: c_path 是 NUL 結尾路徑；保留目前 owner，只設定測試所需的 group。
    if unsafe { libc::chown(c_path.as_ptr(), metadata.uid(), group as libc::gid_t) } == -1 {
        return Err(posix_io_error(io::Error::last_os_error()));
    }
    Ok(())
}

/// 設定測試暫存路徑的 mode；僅供 POSIX test-fakes fixture 使用。
#[cfg(feature = "test-fakes")]
pub fn test_set_path_mode(path: &Path, mode: u32) -> PalResult<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o7777)).map_err(posix_io_error)
}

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

    fn atomic_write(&self, p: &Path, data: &[u8], mode: Option<u32>) -> PalResult<()> {
        let parent = parent_dir(p);
        let (mut file, temp_path) = create_temp_file(p)?;
        let mut cleanup = TempPath::new(temp_path.clone());
        let requested_mode = mode.unwrap_or(0o600);
        file.set_permissions(fs::Permissions::from_mode(requested_mode))
            .map_err(posix_io_error)?;
        file.write_all(data).map_err(posix_io_error)?;
        file.sync_all().map_err(posix_io_error)?;
        drop(file);
        fs::rename(&temp_path, p).map_err(posix_io_error)?;
        cleanup.disarm();
        self.sync_dir(parent)
    }

    fn atomic_replace_preserving_metadata(&self, p: &Path, data: &[u8]) -> PalResult<()> {
        let metadata = fs::symlink_metadata(p).map_err(posix_io_error)?;
        if !metadata.file_type().is_file() {
            return Err(PalError::plain(
                PalErrorKind::InvalidInput,
                "atomic_replace_preserving_metadata 目標不是一般檔案",
            ));
        }

        let parent = parent_dir(p);
        let (mut file, temp_path) = create_temp_file(p)?;
        let mut cleanup = TempPath::new(temp_path.clone());
        // 先 chown 再 chmod；chown 可能清除 setuid/setgid bit。
        // SAFETY: fd 由 `file` 持有；metadata 來自同一個既有 POSIX 檔案。
        if unsafe {
            libc::fchown(
                file.as_raw_fd(),
                metadata.uid() as libc::uid_t,
                metadata.gid() as libc::gid_t,
            )
        } != 0
        {
            return Err(posix_io_error(io::Error::last_os_error()));
        }
        file.set_permissions(fs::Permissions::from_mode(metadata.mode() & 0o7777))
            .map_err(posix_io_error)?;
        preserve_access_acl(p, file.as_raw_fd())?;
        file.write_all(data).map_err(posix_io_error)?;
        file.sync_all().map_err(posix_io_error)?;
        drop(file);
        fs::rename(&temp_path, p).map_err(posix_io_error)?;
        cleanup.disarm();
        self.sync_dir(parent)
    }

    fn write_file(&self, p: &Path, data: &[u8]) -> PalResult<()> {
        fs::write(p, data).map_err(posix_io_error)
    }

    fn mkdirs(&self, p: &Path) -> PalResult<()> {
        fs::create_dir_all(p).map_err(posix_io_error)
    }

    fn replace(&self, from: &Path, to: &Path) -> PalResult<()> {
        fs::rename(from, to).map_err(posix_io_error)
    }

    fn remove_file(&self, p: &Path) -> PalResult<()> {
        fs::remove_file(p).map_err(posix_io_error)
    }

    fn remove_dir(&self, p: &Path) -> PalResult<()> {
        fs::remove_dir(p).map_err(posix_io_error)
    }

    fn copy_preserving(&self, from: &Path, to: &Path) -> PalResult<()> {
        fs::copy(from, to).map_err(posix_io_error)?;
        copy_file_metadata(from, to)
    }

    fn copy_preserving_owner_group(&self, from: &Path, to: &Path) -> PalResult<()> {
        fs::copy(from, to).map_err(posix_io_error)?;
        copy_file_metadata_owner_group(from, to)
    }

    fn sync_file(&self, path: &Path) -> PalResult<()> {
        File::open(path)
            .and_then(|file| file.sync_all())
            .map_err(posix_io_error)
    }

    fn copy_tree(&self, from: &Path, to: &Path) -> PalResult<()> {
        copy_tree(from, to)
    }

    fn remove_tree(&self, p: &Path) -> PalResult<()> {
        remove_path(p)
    }

    fn read_link(&self, p: &Path) -> PalResult<Option<PathBuf>> {
        match fs::symlink_metadata(p) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                fs::read_link(p).map(Some).map_err(posix_io_error)
            }
            Ok(_) => Ok(None),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(posix_io_error(error)),
        }
    }

    fn set_mode(&self, p: &Path, mode: u32) -> PalResult<()> {
        fs::set_permissions(p, fs::Permissions::from_mode(mode)).map_err(posix_io_error)
    }

    fn sync_dir(&self, p: &Path) -> PalResult<()> {
        File::open(p)
            .and_then(|directory| directory.sync_all())
            .map_err(posix_io_error)
    }

    fn symlink_file(&self, link: &Path, target: &Path) -> PalResult<()> {
        remove_existing(link)?;
        symlink(target, link).map_err(posix_io_error)
    }

    fn symlink_or_copy_dir(&self, link: &Path, target: &Path) -> PalResult<LinkKind> {
        fs::create_dir_all(parent_dir(link)).map_err(posix_io_error)?;
        remove_existing(link)?;
        symlink(target, link)
            .map(|()| LinkKind::Symlink)
            .map_err(posix_io_error)
    }

    fn file_lock_exclusive(&self, p: &Path, blocking: bool) -> PalResult<FileLockGuard> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(p)
            .map_err(posix_io_error)?;
        let mut operation = libc::LOCK_EX;
        if !blocking {
            operation |= libc::LOCK_NB;
        }
        loop {
            // SAFETY: fd 由仍存活的 `file` 持有；flock 對此開啟檔案描述符設定獨占鎖。
            if unsafe { libc::flock(file.as_raw_fd(), operation) } == 0 {
                return Ok(FileLockGuard::from_file(file));
            }
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(posix_io_error(error));
        }
    }

    // ---- P7 Task 6：寫入側增補（counter／registry／agent log）----
    fn open_append(&self, p: &Path) -> PalResult<Box<dyn crate::fs_ops::AppendFile>> {
        let file = OpenOptions::new()
            .append(true)
            .create(true)
            .open(p)
            .map_err(|e| crate::fs_ops::with_filename(posix_io_error(e), p))?;
        Ok(Box::new(crate::fs_ops::StdAppendFile {
            file,
            map: posix_io_error,
        }))
    }

    fn open_append_private(
        &self,
        p: &Path,
        mode: u32,
    ) -> PalResult<(Box<dyn crate::fs_ops::AppendFile>, u64)> {
        open_append_private_with(p, mode, tighten_private_fd)
    }

    fn create_truncate(&self, p: &Path, bytes: &[u8]) -> PalResult<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(p)
            .map_err(|e| crate::fs_ops::with_filename(posix_io_error(e), p))?;
        file.write_all(bytes).map_err(posix_io_error)
    }

    fn file_size(&self, p: &Path) -> PalResult<Option<u64>> {
        match fs::metadata(p) {
            Ok(meta) => Ok(Some(meta.len())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(crate::fs_ops::with_filename(posix_io_error(e), p)),
        }
    }

    fn remove_file_if_exists(&self, p: &Path) -> PalResult<bool> {
        match fs::remove_file(p) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(crate::fs_ops::with_filename(posix_io_error(e), p)),
        }
    }
}

fn open_append_private_with<F>(
    p: &Path,
    mode: u32,
    tighten: F,
) -> PalResult<(Box<dyn crate::fs_ops::AppendFile>, u64)>
where
    F: FnOnce(&File, u32) -> PalResult<()>,
{
    let (file, size) = open_private_file(p, mode, tighten, |e, p| match e.raw_os_error() {
        Some(libc::ELOOP) | Some(libc::EISDIR) | Some(libc::ENXIO) => {
            PalError::plain(PalErrorKind::InvalidInput, "不是一般檔案")
        }
        _ => crate::fs_ops::with_filename(posix_io_error(e), p),
    })?;
    Ok((
        Box::new(crate::fs_ops::StdAppendFile {
            file,
            map: posix_io_error,
        }),
        size,
    ))
}

/// 私有附加開檔：log 檔（收緊失敗即拒絕）與 WAL／mirror（issue 444，收緊失敗由呼叫端決定如何處理）共用。
///
/// `map_open` 把所有開檔錯誤轉成 `PalError`：log 檔的型別拒絕（符號連結、目錄等）回不帶檔名的「不是一般檔案」，其他開檔
/// 錯誤附 Python 風格檔名；WAL 維持 0.5.2 既有的 `posix_io_error`（保留 errno，例如目錄為 21）。
pub(crate) fn open_private_file<F, M>(
    p: &Path,
    mode: u32,
    tighten: F,
    map_open: M,
) -> PalResult<(File, u64)>
where
    F: FnOnce(&File, u32) -> PalResult<()>,
    M: FnOnce(io::Error, &Path) -> PalError,
{
    let requested = mode & 0o7777;
    // 單一步驟 O_WRONLY | O_APPEND | O_CREAT | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK：
    // - 不存在時直接以 requested 建立，建檔與權限間無空檔；
    // - 存在時絕不取代也不截斷；
    // - O_NOFOLLOW 拒跟隨（含懸空）符號連結；O_NONBLOCK 避免 FIFO 無讀取端時阻塞。
    let file = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(requested)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(p)
        .map_err(|e| map_open(e, p))?;
    let meta = file.metadata().map_err(posix_io_error)?;
    if !meta.file_type().is_file() {
        return Err(PalError::plain(PalErrorKind::InvalidInput, "不是一般檔案"));
    }
    // 在同一個已開啟 fd 上收緊權限（零 TOCTOU；同時處理既有檔與繼承／延伸 POSIX ACL）；失敗即關檔拒絕寫入。
    tighten(&file, requested)?;
    // 確認為一般檔案後清除開檔防 FIFO 阻塞用的 O_NONBLOCK。
    // SAFETY: fd 由仍存活的 `file` 持有；F_GETFL／F_SETFL 只調整此開啟檔案描述的狀態旗標。
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    if flags >= 0 && (flags & libc::O_NONBLOCK) != 0 {
        // SAFETY: fd 仍由 `file` 持有，僅移除 O_NONBLOCK 位元。
        let _ = unsafe {
            libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK)
        };
    }
    Ok((file, meta.len()))
}

/// 在同一個已開啟 fd 上收緊模式為 `requested`（0600），於 Linux 並移除繼承或既有的延伸 `system.posix_acl_access`。
pub(crate) fn tighten_private_fd(file: &File, requested: u32) -> PalResult<()> {
    file.set_permissions(fs::Permissions::from_mode(requested))
        .map_err(posix_io_error)?;
    #[cfg(target_os = "linux")]
    {
        let name = b"system.posix_acl_access\0";
        // SAFETY: fd 由仍存活的 `file` 持有，xattr 名稱為 NUL 結尾。
        if unsafe { libc::fremovexattr(file.as_raw_fd(), name.as_ptr().cast()) } != 0 {
            let err = io::Error::last_os_error();
            if !matches!(
                err.raw_os_error(),
                Some(libc::ENODATA) | Some(libc::EOPNOTSUPP) | Some(libc::ENOSYS)
            ) {
                return Err(posix_io_error(err));
            }
        }
    }
    Ok(())
}

fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

#[cfg(target_os = "linux")]
fn preserve_access_acl(source: &Path, destination_fd: std::os::fd::RawFd) -> PalResult<()> {
    let source = CString::new(source.as_os_str().as_bytes())
        .map_err(|_| PalError::plain(PalErrorKind::InvalidInput, "ACL 來源路徑含 NUL"))?;
    let name = b"system.posix_acl_access\0";
    // SAFETY: 來源路徑與 xattr 名稱皆為 NUL 結尾；null value 僅查詢 ACL 大小。
    let size = unsafe {
        libc::getxattr(
            source.as_ptr(),
            name.as_ptr().cast(),
            std::ptr::null_mut(),
            0,
        )
    };
    let acl = if size >= 0 {
        let mut bytes = vec![0u8; size as usize];
        // SAFETY: `bytes` 依前次 getxattr 回報的大小配置，來源路徑與名稱仍有效。
        let read = unsafe {
            libc::getxattr(
                source.as_ptr(),
                name.as_ptr().cast(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
            )
        };
        if read < 0 {
            return Err(posix_io_error(io::Error::last_os_error()));
        }
        if read != size {
            return Err(posix_io_error(io::Error::from_raw_os_error(libc::ERANGE)));
        }
        Some(bytes)
    } else {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENODATA) {
            None
        } else {
            // 不支援 xattr、權限不足或 ACL 無法讀取都拒絕替換，避免以未知 ACL 完成原子更新。
            return Err(posix_io_error(error));
        }
    };

    match acl {
        Some(bytes) => {
            // SAFETY: destination fd 由呼叫端持有；xattr 名稱與 bytes 在呼叫期間有效。
            if unsafe {
                libc::fsetxattr(
                    destination_fd,
                    name.as_ptr().cast(),
                    bytes.as_ptr().cast(),
                    bytes.len(),
                    0,
                )
            } != 0
            {
                return Err(posix_io_error(io::Error::last_os_error()));
            }
        }
        None => {
            // 新暫存檔可能繼承父目錄 default ACL；來源沒有 access ACL 時需移除，才能保留原讀取權限。
            // SAFETY: destination fd 由呼叫端持有，xattr 名稱為 NUL 結尾。
            if unsafe { libc::fremovexattr(destination_fd, name.as_ptr().cast()) } != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ENODATA) {
                    return Err(posix_io_error(error));
                }
            }
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn preserve_access_acl(_source: &Path, _destination_fd: std::os::fd::RawFd) -> PalResult<()> {
    Err(PalError::plain(
        PalErrorKind::Unsupported,
        "此 POSIX 平台無法確認並保留 system.posix_acl_access，拒絕原子替換",
    ))
}

fn create_temp_file(path: &Path) -> PalResult<(File, PathBuf)> {
    let parent = parent_dir(path);
    let file_name = path
        .file_name()
        .ok_or_else(|| PalError::plain(PalErrorKind::InvalidInput, "原子寫入路徑缺少檔名"))?;
    let mut leaf = file_name.as_bytes().to_vec();
    leaf.extend_from_slice(b".tmp.XXXXXX");
    let mut template = parent.as_os_str().as_bytes().to_vec();
    if !template.ends_with(b"/") {
        template.push(b'/');
    }
    template.extend_from_slice(&leaf);
    let mut template = CString::new(template)
        .map_err(|_| PalError::plain(PalErrorKind::InvalidInput, "原子寫入路徑含 NUL"))?
        .into_bytes_with_nul();
    // SAFETY: 建立函式會就地改寫可寫且 NUL 結尾的 template，並建立唯一新檔案。
    #[cfg(target_os = "linux")]
    let fd = unsafe { libc::mkostemp(template.as_mut_ptr().cast(), libc::O_CLOEXEC) };
    #[cfg(not(target_os = "linux"))]
    let fd = unsafe { libc::mkstemp(template.as_mut_ptr().cast()) };
    if fd < 0 {
        return Err(posix_io_error(io::Error::last_os_error()));
    }
    // SAFETY: mkstemp 成功後，此處接管唯一回傳的 fd。
    let file = unsafe { File::from_raw_fd(fd) };
    let temp_path = PathBuf::from(std::ffi::OsString::from_vec(
        CStr::from_bytes_with_nul(&template)
            .expect("mkstemp template 維持 NUL 結尾")
            .to_bytes()
            .to_vec(),
    ));
    #[cfg(not(target_os = "linux"))]
    if let Err(error) = set_cloexec(file.as_raw_fd()) {
        drop(file);
        let _ = fs::remove_file(&temp_path);
        return Err(posix_io_error(error));
    }
    Ok((file, temp_path))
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

fn remove_existing(path: &Path) -> PalResult<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            fs::remove_file(path).map_err(posix_io_error)
        }
        Ok(_) => remove_path(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(posix_io_error(error)),
    }
}

fn remove_path(path: &Path) -> PalResult<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(posix_io_error(error)),
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        fs::remove_file(path).map_err(posix_io_error)
    } else {
        for entry in fs::read_dir(path).map_err(posix_io_error)? {
            remove_path(&entry.map_err(posix_io_error)?.path())?;
        }
        fs::remove_dir(path).map_err(posix_io_error)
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
        Err(error) => return Err(posix_io_error(error)),
    }
    let metadata = fs::metadata(from).map_err(posix_io_error)?;
    if !metadata.is_dir() {
        return Err(PalError::plain(
            PalErrorKind::InvalidInput,
            "copy_tree 來源不是目錄",
        ));
    }
    fs::create_dir(to).map_err(posix_io_error)?;
    for entry in fs::read_dir(from).map_err(posix_io_error)? {
        let source = entry.map_err(posix_io_error)?.path();
        let destination = to.join(source.file_name().expect("目錄項目具有檔名"));
        if source.is_dir() {
            copy_tree(&source, &destination)?;
        } else {
            fs::copy(&source, &destination).map_err(posix_io_error)?;
            copy_file_metadata(&source, &destination)?;
        }
    }
    fs::set_permissions(to, metadata.permissions()).map_err(posix_io_error)
}

fn copy_file_metadata(from: &Path, to: &Path) -> PalResult<()> {
    let metadata = fs::metadata(from).map_err(posix_io_error)?;
    copy_file_timestamps_and_mode(&metadata, to)
}

fn copy_file_metadata_owner_group(from: &Path, to: &Path) -> PalResult<()> {
    let metadata = fs::metadata(from).map_err(posix_io_error)?;
    let destination = CString::new(to.as_os_str().as_bytes()).map_err(|_| {
        PalError::plain(PalErrorKind::InvalidInput, "copy_preserving 目標路徑包含 NUL")
    })?;
    // SAFETY: destination 是 NUL 結尾路徑；來源與目標都是 copy_preserving 建立的普通檔案。
    // chown 失敗時不能宣稱 metadata 已保留，直接回報讓呼叫端保留復原證據。
    if unsafe { libc::chown(destination.as_ptr(), metadata.uid(), metadata.gid()) } == -1 {
        return Err(posix_io_error(io::Error::last_os_error()));
    }
    copy_file_timestamps_and_mode(&metadata, to)
}

fn copy_file_timestamps_and_mode(metadata: &fs::Metadata, to: &Path) -> PalResult<()> {
    let mut times = fs::FileTimes::new();
    if let Ok(accessed) = metadata.accessed() {
        times = times.set_accessed(accessed);
    }
    if let Ok(modified) = metadata.modified() {
        times = times.set_modified(modified);
    }
    OpenOptions::new()
        .read(true)
        .open(to)
        .and_then(|file| file.set_times(times))
        .map_err(posix_io_error)?;
    fs::set_permissions(to, metadata.permissions()).map_err(posix_io_error)
}

#[cfg(not(target_os = "linux"))]
fn set_cloexec(fd: std::os::fd::RawFd) -> io::Result<()> {
    // SAFETY: fd 由目前 File 持有；F_GETFD 與 F_SETFD 僅修改此 fd 的描述符旗標。
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd 仍由 File 持有，僅加上 FD_CLOEXEC。
    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

impl FsRead for NativeFsRead {
    fn modified_ns(&self, p: &Path) -> PalResult<i128> { crate::fs_ops::modified_ns(p) }
    fn digest_stamp(&self, path: &Path) -> Option<crate::traits::DigestStamp> {
        super::native_digest_stamp(path)
    }
    fn read_stamped(&self, path: &Path, stamp: &mut Option<crate::traits::DigestStamp>) -> PalResult<Vec<u8>> {
        super::native_read_stamped(path, stamp).map_err(posix_io_error)
    }
    fn read(&self, path: &Path) -> PalResult<Vec<u8>> {
        fs::read(path).map_err(posix_io_error)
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
            .map_err(posix_io_error)?
            .map(|entry| {
                entry
                    .map(|value| value.file_name().to_string_lossy().into_owned())
                    .map_err(posix_io_error)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{create_temp_file, open_append_private_with, NativeFsOps};
    use crate::fs_ops::FsOps;
    use crate::traits::{PalError, PalErrorKind};
    use std::ffi::CString;
    use std::fs;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn atomic_write_temp_file_is_close_on_exec() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("state.json");
        let (file, temp_path) = create_temp_file(&target).unwrap();
        // SAFETY: fd 由仍存活的 File 持有；F_GETFD 僅查詢描述符旗標。
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFD) };
        assert_ne!(flags & libc::FD_CLOEXEC, 0, "tmp fd 必須設為 close-on-exec");
        drop(file);
        std::fs::remove_file(temp_path).unwrap();
    }

    /// Linux POSIX ACL xattr（version 2）：授予擁有者 rwx、群組與具名群組 gid 0 讀取（r-x）、mask r-x、其餘 ---。
    #[cfg(target_os = "linux")]
    fn group_read_acl_xattr() -> [u8; 44] {
        let mut out = [0u8; 44];
        out[0..4].copy_from_slice(&2u32.to_le_bytes()); // POSIX_ACL_XATTR_VERSION = 2
        let entries: [(u16, u16, u32); 5] = [
            (0x01, 7, u32::MAX), // ACL_USER_OBJ: rwx
            (0x04, 5, u32::MAX), // ACL_GROUP_OBJ: r-x
            (0x08, 5, 0),        // ACL_GROUP(gid=0): r-x
            (0x10, 5, u32::MAX), // ACL_MASK: r-x
            (0x20, 0, u32::MAX), // ACL_OTHER: ---
        ];
        for (idx, (tag, perm, id)) in entries.into_iter().enumerate() {
            let off = 4 + idx * 8;
            out[off..off + 2].copy_from_slice(&tag.to_le_bytes());
            out[off + 2..off + 4].copy_from_slice(&perm.to_le_bytes());
            out[off + 4..off + 8].copy_from_slice(&id.to_le_bytes());
        }
        out
    }

    #[cfg(target_os = "linux")]
    fn set_posix_acl(path: &std::path::Path, xattr_name: &[u8], acl: &[u8]) -> bool {
        let c_path = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: c_path 與 xattr_name 為 NUL 結尾，acl 指標在呼叫期間有效。
        let rc = unsafe {
            libc::setxattr(
                c_path.as_ptr(),
                xattr_name.as_ptr().cast(),
                acl.as_ptr().cast(),
                acl.len(),
                0,
            )
        };
        if rc == 0 {
            return true;
        }
        let err = std::io::Error::last_os_error();
        if matches!(err.raw_os_error(), Some(libc::EOPNOTSUPP) | Some(libc::ENOSYS)) {
            return false;
        }
        panic!("設定 POSIX ACL 失敗：{err}");
    }

    #[cfg(target_os = "linux")]
    fn has_access_acl(path: &std::path::Path) -> bool {
        let c_path = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: c_path 與名稱為 NUL 結尾，null buffer 僅查詢長度。
        let rc = unsafe {
            libc::getxattr(
                c_path.as_ptr(),
                b"system.posix_acl_access\0".as_ptr().cast(),
                std::ptr::null_mut(),
                0,
            )
        };
        rc >= 0
    }

    /// F2(a) POSIX：目錄授予群組讀取權（0750 與具名群組 default ACL）時，新建 log 檔仍為 0600 且不殘留延伸讀取 ACL。
    #[test]
    fn f2_posix_new_file_blocks_group_read_and_default_acl() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("group-readable");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o750)).unwrap();

        #[cfg(target_os = "linux")]
        let acl_set = set_posix_acl(&dir, b"system.posix_acl_default\0", &group_read_acl_xattr());

        let log = dir.join("serialwrapd.log");
        let (mut handle, size) = NativeFsOps.open_append_private(&log, 0o600).unwrap();
        assert_eq!(size, 0);
        handle.write_all_flush(b"first\n").unwrap();
        drop(handle);

        let mode = fs::metadata(&log).unwrap().mode() & 0o7777;
        assert_eq!(mode, 0o600, "新建 log 檔權限須為 0600，實際為 {mode:o}");
        #[cfg(target_os = "linux")]
        if acl_set {
            assert!(
                !has_access_acl(&log),
                "新建 log 檔不得殘留繼承自目錄 default ACL 的 system.posix_acl_access"
            );
        }
    }

    /// F2(b) POSIX：既有檔已授權他人讀取（0644 與延伸 ACL）時，開檔收緊為 0600、清除延伸 ACL 並保留既有內容。
    #[test]
    fn f2_posix_existing_file_with_other_read_is_tightened_and_preserved() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("serialwrapd.log");
        fs::write(&log, b"preexisting\n").unwrap();
        fs::set_permissions(&log, fs::Permissions::from_mode(0o644)).unwrap();

        #[cfg(target_os = "linux")]
        let acl_set = set_posix_acl(&log, b"system.posix_acl_access\0", &group_read_acl_xattr());

        let (mut handle, size) = NativeFsOps.open_append_private(&log, 0o600).unwrap();
        assert_eq!(size, b"preexisting\n".len() as u64);
        handle.write_all_flush(b"appended\n").unwrap();
        drop(handle);

        assert_eq!(fs::read_to_string(&log).unwrap(), "preexisting\nappended\n");
        let mode = fs::metadata(&log).unwrap().mode() & 0o7777;
        assert_eq!(mode, 0o600, "既有 log 檔須收緊為 0600，實際為 {mode:o}");
        #[cfg(target_os = "linux")]
        if acl_set {
            assert!(
                !has_access_acl(&log),
                "既有 log 檔的延伸讀取 ACL 必須清除"
            );
        }
    }

    /// F2(c) POSIX：收緊權限失敗時，不得回傳可寫 handle，既有檔內容不動。
    #[test]
    fn f2_posix_tighten_failure_refuses_open_without_writing() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("serialwrapd.log");
        fs::write(&log, b"untouched-posix\n").unwrap();
        let res = open_append_private_with(&log, 0o600, |_file, _mode| {
            Err(PalError::plain(
                PalErrorKind::PermissionDenied,
                "injected fchmod failure",
            ))
        });
        let err = match res {
            Ok(_) => panic!("收緊權限失敗時 open_append_private 必須回 Err"),
            Err(err) => err,
        };
        assert_eq!(err.kind, PalErrorKind::PermissionDenied);
        assert_eq!(fs::read_to_string(&log).unwrap(), "untouched-posix\n");
    }

    #[test]
    fn native_fs_ops_covers_is_file_metadata_copy_tree_remove_and_errors() {
        use super::{copy_file_metadata_owner_group, remove_existing, NativeFsRead};
        use crate::traits::FsRead;
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
        use std::path::Path;

        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("src.txt");
        let dir = tmp.path().join("sub");
        let link = tmp.path().join("link.txt");
        fs::write(&file, b"hello").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        fs::create_dir(&dir).unwrap();
        symlink(&file, &link).unwrap();

        // is_file（NativeFsOps 與 NativeFsRead）：一般檔 true，符號連結／目錄／不存在 false。
        assert!(NativeFsOps.is_file(&file));
        assert!(!NativeFsOps.is_file(&link));
        assert!(!NativeFsOps.is_file(&dir));
        assert!(!NativeFsOps.is_file(&tmp.path().join("missing")));
        assert!(NativeFsRead.is_file(&file));
        assert!(!NativeFsRead.is_file(&link));

        // read_link：一般檔與不存在回 Ok(None)，符號連結回目標。
        assert_eq!(NativeFsOps.read_link(&file).unwrap(), None);
        assert_eq!(NativeFsOps.read_link(&tmp.path().join("missing")).unwrap(), None);
        assert_eq!(NativeFsOps.read_link(&link).unwrap(), Some(file.clone()));

        // copy_preserving_owner_group 與 NUL 目標錯誤。
        let dst = tmp.path().join("copied.txt");
        NativeFsOps.copy_preserving_owner_group(&file, &dst).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"hello");
        assert_eq!(fs::metadata(&dst).unwrap().mode() & 0o7777, 0o640);
        let nul_dst = Path::new(OsStr::from_bytes(b"/tmp/bad\0dst"));
        assert_eq!(
            copy_file_metadata_owner_group(&file, nul_dst).unwrap_err().kind,
            PalErrorKind::InvalidInput
        );

        // atomic_replace_preserving_metadata：非一般檔（目錄／符號連結）拒絕；一般檔（含 ACL 若支援）保留權限。
        assert_eq!(
            NativeFsOps.atomic_replace_preserving_metadata(&dir, b"x").unwrap_err().kind,
            PalErrorKind::InvalidInput
        );
        assert_eq!(
            NativeFsOps.atomic_replace_preserving_metadata(&link, b"x").unwrap_err().kind,
            PalErrorKind::InvalidInput
        );
        #[cfg(target_os = "linux")]
        let acl_set = set_posix_acl(&dst, b"system.posix_acl_access\0", &group_read_acl_xattr());
        let expected_mode = fs::metadata(&dst).unwrap().mode() & 0o7777;
        NativeFsOps.atomic_replace_preserving_metadata(&dst, b"updated").unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"updated");
        assert_eq!(fs::metadata(&dst).unwrap().mode() & 0o7777, expected_mode);
        #[cfg(target_os = "linux")]
        if acl_set {
            assert!(has_access_acl(&dst), "原子取代應保留既有 access ACL");
        }

        // copy_tree：目的已存在、來源非目錄、以及巢狀目錄正常複製。
        assert_eq!(
            NativeFsOps.copy_tree(&dir, &file).unwrap_err().kind,
            PalErrorKind::InvalidInput
        );
        assert_eq!(
            NativeFsOps.copy_tree(&file, &tmp.path().join("dest-from-file")).unwrap_err().kind,
            PalErrorKind::InvalidInput
        );
        fs::create_dir_all(dir.join("nested")).unwrap();
        fs::write(dir.join("nested/a.txt"), b"nested").unwrap();
        let tree_dst = tmp.path().join("tree-copy");
        NativeFsOps.copy_tree(&dir, &tree_dst).unwrap();
        assert_eq!(fs::read(tree_dst.join("nested/a.txt")).unwrap(), b"nested");

        // remove_dir（非空失敗、空目錄成功）與 remove_tree／remove_existing（不存在、符號連結、目錄）。
        assert!(NativeFsOps.remove_dir(&tree_dst).is_err());
        let empty = tmp.path().join("empty-dir");
        fs::create_dir(&empty).unwrap();
        NativeFsOps.remove_dir(&empty).unwrap();
        assert!(!empty.exists());
        NativeFsOps.remove_tree(&tmp.path().join("never-existed")).unwrap();
        NativeFsOps.remove_tree(&link).unwrap();
        assert!(!link.exists() && file.exists(), "刪除符號連結不得刪到目標檔");
        remove_existing(&tree_dst).unwrap();
        assert!(!tree_dst.exists());

        // file_size（ENOTDIR）與 remove_file_if_exists（目錄回 EISDIR）。
        assert!(NativeFsOps.file_size(&file.join("child")).is_err());
        assert!(NativeFsOps.remove_file_if_exists(&dir).is_err());
    }
}
