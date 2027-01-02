//! 記憶體內唯讀檔案系統。

use crate::traits::{Clock, FsRead, PalError, PalErrorKind, PalResult};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Debug, Default)]
pub struct MemFs {
    pub files: Mutex<BTreeMap<PathBuf, Result<Vec<u8>, PalError>>>,
    pub dirs: Mutex<BTreeSet<PathBuf>>,
}

impl FsRead for MemFs {
    fn read(&self, path: &Path) -> PalResult<Vec<u8>> {
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(path)
            .cloned()
            .unwrap_or_else(|| {
                Err(PalError::plain(
                    PalErrorKind::NotFound,
                    "No such file or directory",
                ))
            })
    }

    fn exists(&self, path: &Path) -> bool {
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(path)
            || self
                .dirs
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(path)
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.dirs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(path)
    }

    fn is_file(&self, path: &Path) -> bool {
        matches!(
            self.files
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(path),
            Some(Ok(_))
        )
    }

    fn list_dir(&self, path: &Path) -> PalResult<Vec<String>> {
        let files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(Err(error)) = files.get(path) {
            return Err(error.clone());
        }
        let dirs = self.dirs.lock().unwrap_or_else(|e| e.into_inner());
        if !dirs.contains(path) {
            return Err(PalError::plain(
                PalErrorKind::NotFound,
                "No such file or directory",
            ));
        }
        let mut names = BTreeSet::new();
        for child in files.keys().chain(dirs.iter()) {
            if child.parent() == Some(path) {
                if let Some(name) = child.file_name() {
                    names.insert(name.to_string_lossy().into_owned());
                }
            }
        }
        Ok(names.into_iter().collect())
    }
}

fn norm_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn norm_pattern(pattern: &str) -> String {
    pattern.replace('\\', "/")
}

type AfterReadHook = (String, Box<dyn FnOnce() + Send>);

/// 故障注入的檔案系統包裝（P4-T1 替身）：可在 `replace`／`copy_tree`／寫入／刪除／讀取指定位置注入失敗或掛鉤，其餘委派給內層。
pub struct FaultFs {
    inner: std::sync::Arc<dyn crate::fs_ops::FsOps>,
    replace_fault_suffix: Mutex<Option<String>>,
    replace_fault_contains: Mutex<Option<String>>,
    write_target_fault: Mutex<Option<(String, usize)>>,
    write_target_fault_hits: Mutex<usize>,
    write_target_fault_partial: std::sync::atomic::AtomicBool,
    dir_links_are_copies: std::sync::atomic::AtomicBool,
    next_dir_link_fails: std::sync::atomic::AtomicBool,
    remove_fault_suffix: Mutex<Option<String>>,
    copy_tree_fault: Mutex<bool>,
    copy_tree_dest_fault: Mutex<Option<String>>,
    mkdirs_fault_suffix: Mutex<Option<String>>,
    lock_error_kind: Mutex<Option<PalErrorKind>>,
    after_read_hook: Mutex<Option<AfterReadHook>>,
    read_overrides: Mutex<BTreeMap<String, Vec<u8>>>,
    lock_block: Mutex<
        Option<(
            PathBuf,
            std::sync::Arc<super::clock::FakeClock>,
            Option<u64>,
            Option<(PathBuf, Vec<u8>)>,
            bool,
        )>,
    >,
}

impl std::fmt::Debug for FaultFs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FaultFs").finish_non_exhaustive()
    }
}

impl FaultFs {
    pub fn wrap(inner: std::sync::Arc<dyn crate::fs_ops::FsOps>) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            inner,
            replace_fault_suffix: Mutex::new(None),
            replace_fault_contains: Mutex::new(None),
            write_target_fault: Mutex::new(None),
            write_target_fault_hits: Mutex::new(0),
            write_target_fault_partial: std::sync::atomic::AtomicBool::new(false),
            dir_links_are_copies: std::sync::atomic::AtomicBool::new(false),
            next_dir_link_fails: std::sync::atomic::AtomicBool::new(false),
            remove_fault_suffix: Mutex::new(None),
            copy_tree_fault: Mutex::new(false),
            copy_tree_dest_fault: Mutex::new(None),
            mkdirs_fault_suffix: Mutex::new(None),
            lock_error_kind: Mutex::new(None),
            after_read_hook: Mutex::new(None),
            read_overrides: Mutex::new(BTreeMap::new()),
            lock_block: Mutex::new(None),
        })
    }

    /// `replace(from, to)` 的 `from` 以此後綴結尾時回 `Io` 錯誤（比對時統一分隔符為 `/`）。
    pub fn fail_replace_when_src_ends_with(&self, suffix: &str) {
        *self
            .replace_fault_suffix
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(norm_pattern(suffix));
    }

    /// `replace(from, to)` 的來源路徑含有此字串時回 `Io` 錯誤（比對時統一分隔符為 `/`）。
    pub fn fail_replace_when_src_contains(&self, part: &str) {
        *self
            .replace_fault_contains
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(norm_pattern(part));
    }

    /// 寫入目標以此後綴結尾時回 `Io` 錯誤：涵蓋 `atomic_write(p)`、`write_file(p)` 與 `replace(_, to)`
    /// （平台中立地模擬目標檔不可寫，取代以 `cfg(unix)` chmod 的作法；比對時統一分隔符為 `/`）。
    pub fn fail_writes_to_suffix(&self, suffix: &str) {
        self.fail_writes_to_suffix_after(suffix, 0);
    }

    /// 同 [`Self::fail_writes_to_suffix`]，先放行前 `skip` 次符合後綴的寫入，自第 `skip + 1` 次起回 `Io` 錯誤。
    pub fn fail_writes_to_suffix_after(&self, suffix: &str, skip: usize) {
        *self
            .write_target_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((norm_pattern(suffix), skip));
    }

    /// 下一次寫入以此後綴結尾的檔案時，`write_file` 寫入前半內容後回錯誤（磁碟一時寫滿）；之後恢復正常。
    pub fn fail_next_write_halfway(&self, suffix: &str) {
        self.fail_writes_to_suffix(suffix);
        self.write_target_fault_partial.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// `symlink_or_copy_dir` 一律改為複製（沒有建立 symlink 權限的 Windows）。
    pub fn copy_instead_of_dir_links(&self) {
        self.dir_links_are_copies.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// 下一次 `symlink_or_copy_dir` 回 `Io` 錯誤，之後恢復正常。
    pub fn fail_next_dir_link(&self) {
        self.next_dir_link_fails.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// 寫入故障實際觸發的次數。
    pub fn write_fault_hits(&self) -> usize {
        *self
            .write_target_fault_hits
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn write_target_faulted(&self, target: &Path) -> bool {
        let mut fault = self
            .write_target_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some((suffix, skip)) = fault.as_mut() else {
            return false;
        };
        if !norm_path(target).ends_with(suffix.as_str()) {
            return false;
        }
        if *skip > 0 {
            *skip -= 1;
            return false;
        }
        drop(fault);
        *self
            .write_target_fault_hits
            .lock()
            .unwrap_or_else(|e| e.into_inner()) += 1;
        true
    }

    /// `remove_file(p)` 的 `p` 以此後綴結尾時回 `Io` 錯誤（比對時統一分隔符為 `/`）。
    pub fn fail_remove_when_path_ends_with(&self, suffix: &str) {
        *self
            .remove_fault_suffix
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(norm_pattern(suffix));
    }

    /// 首次成功 `read(p)` 到以此後綴結尾的路徑後，立即執行一次確定性回呼（供測試兩次 FS 觀察間的事件）。
    pub fn on_after_read_suffix(&self, suffix: &str, hook: impl FnOnce() + Send + 'static) {
        *self
            .after_read_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((norm_pattern(suffix), Box::new(hook)));
    }

    /// 攔截指定路徑的 `read`／`exists`，回傳測試自有位元組而不碰主機檔案系統（例如 `/etc/wsl.conf`）。
    pub fn override_read(&self, path: &Path, data: &[u8]) {
        self.read_overrides
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(norm_path(path), data.to_vec());
    }

    /// `mkdirs(p)` 的 `p` 以此後綴結尾時回 `Io` 錯誤（比對時統一分隔符為 `/`）。
    pub fn fail_mkdirs_when_path_ends_with(&self, suffix: &str) {
        *self
            .mkdirs_fault_suffix
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(norm_pattern(suffix));
    }

    /// 之後的 `file_lock_exclusive` 一律以 `kind` 失敗（非 `WouldBlock` 的鎖錯誤）。
    pub fn fail_lock_with(&self, kind: PalErrorKind) {
        *self
            .lock_error_kind
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(kind);
    }

    /// 之後的 `copy_tree` 一律失敗。
    pub fn fail_copy_tree(&self) {
        *self
            .copy_tree_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = true;
    }

    /// `copy_tree(_, to)` 的目的地路徑含有此字串時回 `Io` 錯誤（比對時統一分隔符為 `/`）；其餘的 `copy_tree` 照常。
    pub fn fail_copy_tree_when_dest_contains(&self, part: &str) {
        *self
            .copy_tree_dest_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(norm_pattern(part));
    }

    /// 模擬另一個行程持有鎖，直到假時鐘到達指定時間；`None` 表示一直持有。
    pub fn block_lock_until(
        &self,
        path: &Path,
        clock: std::sync::Arc<super::clock::FakeClock>,
        release_at_ns: Option<u64>,
    ) {
        *self.lock_block.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((path.to_path_buf(), clock, release_at_ns, None, false));
    }

    /// 鎖於假時鐘到期釋放時，先建立指定檔案，供測試鎖內重查 journal 的競態。
    pub fn block_lock_until_and_create_file(
        &self,
        path: &Path,
        clock: std::sync::Arc<super::clock::FakeClock>,
        release_at_ns: u64,
        file: &Path,
        contents: &[u8],
    ) {
        *self.lock_block.lock().unwrap_or_else(|e| e.into_inner()) = Some((
            path.to_path_buf(),
            clock,
            Some(release_at_ns),
            Some((file.to_path_buf(), contents.to_vec())),
            false,
        ));
    }
}

impl FsRead for FaultFs {
    fn read(&self, p: &Path) -> PalResult<Vec<u8>> {
        let key = norm_path(p);
        if let Some(bytes) = self
            .read_overrides
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
        {
            return Ok(bytes);
        }
        let result = self.inner.read(p);
        if result.is_ok() {
            let hook = {
                let mut guard = self
                    .after_read_hook
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let matched = guard
                    .as_ref()
                    .is_some_and(|(suffix, _)| key.ends_with(suffix.as_str()));
                if matched {
                    guard.take().map(|(_, cb)| cb)
                } else {
                    None
                }
            };
            if let Some(cb) = hook {
                cb();
            }
        }
        result
    }
    fn exists(&self, p: &Path) -> bool {
        if self
            .read_overrides
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&norm_path(p))
        {
            return true;
        }
        self.inner.exists(p)
    }
    fn is_dir(&self, p: &Path) -> bool {
        self.inner.is_dir(p)
    }
    fn is_file(&self, p: &Path) -> bool {
        if self
            .read_overrides
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&norm_path(p))
        {
            return true;
        }
        self.inner.is_file(p)
    }
    fn list_dir(&self, p: &Path) -> PalResult<Vec<String>> {
        self.inner.list_dir(p)
    }
}

impl crate::fs_ops::FsOps for FaultFs {
    fn atomic_write(&self, p: &Path, data: &[u8], mode: Option<u32>) -> PalResult<()> {
        if self.write_target_faulted(p) {
            return Err(PalError::plain(PalErrorKind::Io, "fake write fault"));
        }
        self.inner.atomic_write(p, data, mode)
    }
    fn atomic_replace_preserving_metadata(&self, p: &Path, data: &[u8]) -> PalResult<()> {
        if self.write_target_faulted(p) {
            return Err(PalError::plain(PalErrorKind::Io, "fake write fault"));
        }
        self.inner.atomic_replace_preserving_metadata(p, data)
    }
    fn write_file(&self, p: &Path, data: &[u8]) -> PalResult<()> {
        if self.write_target_faulted(p) {
            if self.write_target_fault_partial.load(std::sync::atomic::Ordering::SeqCst) {
                *self.write_target_fault.lock().unwrap_or_else(|e| e.into_inner()) = None;
                self.inner.write_file(p, &data[..data.len() / 2])?;
            }
            return Err(PalError::plain(PalErrorKind::Io, "fake write fault"));
        }
        self.inner.write_file(p, data)
    }
    fn mkdirs(&self, p: &Path) -> PalResult<()> {
        let fault = self
            .mkdirs_fault_suffix
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if matches!(fault, Some(suffix) if norm_path(p).ends_with(&suffix)) {
            return Err(PalError::plain(PalErrorKind::Io, "fake mkdirs fault"));
        }
        self.inner.mkdirs(p)
    }
    fn replace(&self, from: &Path, to: &Path) -> PalResult<()> {
        let fault = self
            .replace_fault_suffix
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let contains = self
            .replace_fault_contains
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let from_text = norm_path(from);
        if matches!(fault, Some(suffix) if from_text.ends_with(&suffix))
            || matches!(contains, Some(part) if from_text.contains(&part))
        {
            return Err(PalError::plain(PalErrorKind::Io, "fake replace fault"));
        }
        if self.write_target_faulted(to) {
            return Err(PalError::plain(PalErrorKind::Io, "fake write fault"));
        }
        self.inner.replace(from, to)
    }
    fn remove_file(&self, p: &Path) -> PalResult<()> {
        let fault = self
            .remove_fault_suffix
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if matches!(fault, Some(suffix) if norm_path(p).ends_with(&suffix)) {
            return Err(PalError::plain(PalErrorKind::Io, "fake remove fault"));
        }
        self.inner.remove_file(p)
    }
    fn remove_dir(&self, p: &Path) -> PalResult<()> {
        self.inner.remove_dir(p)
    }
    fn copy_preserving(&self, from: &Path, to: &Path) -> PalResult<()> {
        self.inner.copy_preserving(from, to)
    }
    fn copy_preserving_owner_group(&self, from: &Path, to: &Path) -> PalResult<()> {
        self.inner.copy_preserving_owner_group(from, to)
    }
    fn sync_file(&self, p: &Path) -> PalResult<()> {
        self.inner.sync_file(p)
    }
    fn copy_tree(&self, from: &Path, to: &Path) -> PalResult<()> {
        if *self
            .copy_tree_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            return Err(PalError::plain(PalErrorKind::Io, "fake copy_tree fault"));
        }
        let dest_fault = self
            .copy_tree_dest_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if matches!(dest_fault, Some(part) if norm_path(to).contains(&part)) {
            return Err(PalError::plain(PalErrorKind::Io, "fake copy_tree fault"));
        }
        self.inner.copy_tree(from, to)
    }
    fn remove_tree(&self, p: &Path) -> PalResult<()> {
        self.inner.remove_tree(p)
    }
    fn read_link(&self, p: &Path) -> PalResult<Option<std::path::PathBuf>> {
        self.inner.read_link(p)
    }
    fn set_mode(&self, p: &Path, mode: u32) -> PalResult<()> {
        self.inner.set_mode(p, mode)
    }
    fn sync_dir(&self, p: &Path) -> PalResult<()> {
        self.inner.sync_dir(p)
    }
    fn symlink_file(&self, link: &Path, target: &Path) -> PalResult<()> {
        self.inner.symlink_file(link, target)
    }
    fn symlink_or_copy_dir(
        &self,
        link: &Path,
        target: &Path,
    ) -> PalResult<crate::fs_ops::LinkKind> {
        if self.next_dir_link_fails.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(PalError::plain(PalErrorKind::Io, "fake dir link fault"));
        }
        if self.dir_links_are_copies.load(std::sync::atomic::Ordering::SeqCst) {
            let base = link.parent().unwrap_or(link);
            self.inner.copy_tree(&base.join(target), link)?;
            return Ok(crate::fs_ops::LinkKind::Copied);
        }
        self.inner.symlink_or_copy_dir(link, target)
    }
    fn file_lock_exclusive(
        &self,
        p: &Path,
        blocking: bool,
    ) -> PalResult<crate::fs_ops::FileLockGuard> {
        if let Some(kind) = *self
            .lock_error_kind
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            return Err(PalError::plain(kind, "fake lock fault"));
        }
        let mut lock_block = self.lock_block.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((path, clock, release_at_ns, file, created)) = lock_block.as_mut() {
            if path == p && release_at_ns.is_none_or(|release| clock.mono_ns() < release) {
                return Err(PalError::plain(
                    PalErrorKind::WouldBlock,
                    "fake external lock holder",
                ));
            }
            if path == p && !*created {
                if let Some((target, contents)) = file {
                    self.inner.write_file(target, contents)?;
                }
                *created = true;
            }
        }
        drop(lock_block);
        self.inner.file_lock_exclusive(p, blocking)
    }
    fn open_append_private(
        &self,
        p: &Path,
        mode: u32,
    ) -> PalResult<(Box<dyn crate::fs_ops::AppendFile>, u64)> {
        if self.write_target_faulted(p) {
            return Err(PalError::plain(PalErrorKind::Io, "fake write fault"));
        }
        self.inner.open_append_private(p, mode)
    }
}

impl crate::fs_ops::FsOps for MemFs {
    fn sync_file(&self, _p: &Path) -> PalResult<()> {
        Ok(())
    }
}

/// 平台中立的虛擬檔案 symlink 包裝（僅 `test-fakes`）：以記憶體表模擬 `symlink_file`／`read_link`／
/// `replace`／`remove_file`，不依賴 OS symlink 權限（例如 Windows 非開發者模式帳號）。
pub struct VirtualSymlinkFs {
    inner: std::sync::Arc<dyn crate::fs_ops::FsOps>,
    links: Mutex<BTreeMap<String, PathBuf>>,
}

impl std::fmt::Debug for VirtualSymlinkFs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VirtualSymlinkFs").finish_non_exhaustive()
    }
}

impl VirtualSymlinkFs {
    pub fn wrap(inner: std::sync::Arc<dyn crate::fs_ops::FsOps>) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            inner,
            links: Mutex::new(BTreeMap::new()),
        })
    }

    /// 讀取已記錄的虛擬 symlink 目標；不存在時回 `None`。
    pub fn link_target(&self, p: &Path) -> Option<PathBuf> {
        self.links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&norm_path(p))
            .cloned()
    }

    fn resolve_target(&self, p: &Path) -> Option<PathBuf> {
        let links = self.links.lock().unwrap_or_else(|e| e.into_inner());
        let mut current = p.to_path_buf();
        let mut hops = 0usize;
        while let Some(target) = links.get(&norm_path(&current)) {
            hops += 1;
            if hops > 8 {
                return None;
            }
            current = if target.is_absolute() {
                target.clone()
            } else {
                current
                    .parent()
                    .map(|parent| parent.join(target))
                    .unwrap_or_else(|| target.clone())
            };
        }
        (hops > 0).then_some(current)
    }
}

impl FsRead for VirtualSymlinkFs {
    fn read(&self, p: &Path) -> PalResult<Vec<u8>> {
        if let Some(target) = self.resolve_target(p) {
            return self.inner.read(&target);
        }
        self.inner.read(p)
    }

    fn exists(&self, p: &Path) -> bool {
        if let Some(target) = self.resolve_target(p) {
            return self.inner.exists(&target);
        }
        if self
            .links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&norm_path(p))
        {
            return false;
        }
        self.inner.exists(p)
    }

    fn is_dir(&self, p: &Path) -> bool {
        if self
            .links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&norm_path(p))
        {
            return false;
        }
        self.inner.is_dir(p)
    }

    fn is_file(&self, p: &Path) -> bool {
        // 對齊 PAL `symlink_metadata().is_file()`：symlink 本身不視為一般檔案。
        if self
            .links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(&norm_path(p))
        {
            return false;
        }
        self.inner.is_file(p)
    }

    fn list_dir(&self, p: &Path) -> PalResult<Vec<String>> {
        let mut names: BTreeSet<String> = self.inner.list_dir(p)?.into_iter().collect();
        let dir_key = norm_path(p).trim_end_matches('/').to_string();
        let links = self.links.lock().unwrap_or_else(|e| e.into_inner());
        for key in links.keys() {
            let Some(rest) = key.strip_prefix(&dir_key).and_then(|s| s.strip_prefix('/')) else {
                continue;
            };
            if !rest.is_empty() && !rest.contains('/') {
                names.insert(rest.to_string());
            }
        }
        Ok(names.into_iter().collect())
    }
}

impl crate::fs_ops::FsOps for VirtualSymlinkFs {
    fn atomic_write(&self, p: &Path, data: &[u8], mode: Option<u32>) -> PalResult<()> {
        self.links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&norm_path(p));
        self.inner.atomic_write(p, data, mode)
    }

    fn atomic_replace_preserving_metadata(&self, p: &Path, data: &[u8]) -> PalResult<()> {
        self.links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&norm_path(p));
        self.inner.atomic_replace_preserving_metadata(p, data)
    }

    fn write_file(&self, p: &Path, data: &[u8]) -> PalResult<()> {
        self.links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&norm_path(p));
        self.inner.write_file(p, data)
    }

    fn mkdirs(&self, p: &Path) -> PalResult<()> {
        self.inner.mkdirs(p)
    }

    fn replace(&self, from: &Path, to: &Path) -> PalResult<()> {
        let from_key = norm_path(from);
        let to_key = norm_path(to);
        let moved = self
            .links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&from_key);
        if let Some(target) = moved {
            let _ = self.inner.remove_file(to);
            self.links
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(to_key, target);
            return Ok(());
        }
        self.links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&to_key);
        self.inner.replace(from, to)
    }

    fn remove_file(&self, p: &Path) -> PalResult<()> {
        if self
            .links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&norm_path(p))
            .is_some()
        {
            return Ok(());
        }
        self.inner.remove_file(p)
    }

    fn remove_dir(&self, p: &Path) -> PalResult<()> {
        self.inner.remove_dir(p)
    }

    fn copy_preserving(&self, from: &Path, to: &Path) -> PalResult<()> {
        self.links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&norm_path(to));
        self.inner.copy_preserving(from, to)
    }

    fn copy_preserving_owner_group(&self, from: &Path, to: &Path) -> PalResult<()> {
        self.links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&norm_path(to));
        self.inner.copy_preserving_owner_group(from, to)
    }

    fn sync_file(&self, p: &Path) -> PalResult<()> {
        self.inner.sync_file(p)
    }

    fn copy_tree(&self, from: &Path, to: &Path) -> PalResult<()> {
        self.inner.copy_tree(from, to)
    }

    fn remove_tree(&self, p: &Path) -> PalResult<()> {
        let prefix = format!("{}/", norm_path(p).trim_end_matches('/'));
        let exact = norm_path(p);
        self.links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|key, _| key != &exact && !key.starts_with(&prefix));
        self.inner.remove_tree(p)
    }

    fn read_link(&self, p: &Path) -> PalResult<Option<PathBuf>> {
        if let Some(target) = self
            .links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&norm_path(p))
            .cloned()
        {
            return Ok(Some(target));
        }
        self.inner.read_link(p)
    }

    fn set_mode(&self, p: &Path, mode: u32) -> PalResult<()> {
        self.inner.set_mode(p, mode)
    }

    fn sync_dir(&self, p: &Path) -> PalResult<()> {
        self.inner.sync_dir(p)
    }

    fn symlink_file(&self, link: &Path, target: &Path) -> PalResult<()> {
        let _ = self.inner.remove_file(link);
        self.links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(norm_path(link), target.to_path_buf());
        Ok(())
    }

    fn symlink_or_copy_dir(
        &self,
        link: &Path,
        target: &Path,
    ) -> PalResult<crate::fs_ops::LinkKind> {
        self.inner.symlink_or_copy_dir(link, target)
    }

    fn file_lock_exclusive(
        &self,
        p: &Path,
        blocking: bool,
    ) -> PalResult<crate::fs_ops::FileLockGuard> {
        self.inner.file_lock_exclusive(p, blocking)
    }

    fn open_append_private(
        &self,
        p: &Path,
        mode: u32,
    ) -> PalResult<(Box<dyn crate::fs_ops::AppendFile>, u64)> {
        self.inner.open_append_private(p, mode)
    }
}
