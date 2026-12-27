//! J14～J16、J32：監看路徑相依的名稱；裝置目錄及不確定事件一律重掃。
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use crossbeam_channel::{bounded, Receiver};
use crate::console_mux::posix::WakeFd;
use crate::traits::{IoWaker, PalResult, posix_io_error};

#[cfg(all(test, feature = "test-fakes"))]
thread_local! { pub(super) static FAIL_INIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
#[cfg(all(test, feature = "test-fakes"))]
thread_local! { static BEFORE_ADD: std::cell::RefCell<Option<Box<dyn FnMut(&Path)>>> = std::cell::RefCell::new(None); }

pub(super) struct Watch {
    fd: Arc<OwnedFd>,
    dirs: Vec<PathBuf>,
    paths: Mutex<BTreeMap<i32, PathBuf>>,
    names: Arc<Mutex<BTreeMap<i32, Option<BTreeSet<Vec<u8>>>>>>,
    stop: Arc<WakeFd>,
    thread: Option<JoinHandle<()>>,
    pub events: Receiver<()>,
}
impl Watch {
    pub fn new(dirs: Vec<PathBuf>) -> PalResult<Self> {
        #[cfg(all(test, feature = "test-fakes"))]
        if FAIL_INIT.with(|flag| flag.replace(false)) { return Err(crate::traits::PalError::from_errno(24)); }
        // SAFETY：無指標參數；成功的 fd 立即交給 OwnedFd。
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 { return Err(posix_io_error(std::io::Error::last_os_error())); }
        let fd = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
        let stop = WakeFd::new()?;
        let (tx, events) = bounded(1);
        let mut watch = Self { fd, dirs, paths: Mutex::new(BTreeMap::new()), names: Arc::new(Mutex::new(BTreeMap::new())), stop, thread: None, events };
        // 初掃前先掛監看；掛載空窗由外層掃描後的集合收斂補齊。
        for _ in 0..5 { if !watch.refresh()? { break; } }
        let (fd, stop, names) = (watch.fd.clone(), watch.stop.clone(), watch.names.clone());
        watch.thread = Some(std::thread::Builder::new().name("device-inotify".into()).spawn(move || {
            let mut fds = [libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: stop.read_fd(), events: libc::POLLIN, revents: 0 }];
            let mut buf = [0u8; 65536];
            loop {
                // SAFETY：fds、buf 都由此 thread 獨占；事件解析使用有界的位元組切片。
                let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
                if rc < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted { continue; }
                    break;
                }
                if fds[1].revents != 0 { return; }
                let n = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
                if n < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock { continue; }
                    break;
                }
                if n > 0 && needs_rescan(&buf[..n as usize], &names.lock().unwrap_or_else(|e| e.into_inner())) {
                    let _ = tx.try_send(());
                }
            }
            // 通道斷線使外層明確退回每秒掃描。
        }).map_err(posix_io_error)?);
        Ok(watch)
    }

    pub fn refresh(&mut self) -> PalResult<bool> {
        let mut dirs = BTreeMap::new();
        for root in &self.dirs {
            collect_parents(root, &mut dirs, 0);
            if let Ok(dir) = std::fs::canonicalize(root) { if dir.is_dir() { dirs.insert(dir, None); } }
            for entry in std::fs::read_dir(root).ok().into_iter().flatten().filter_map(Result::ok) {
                collect_parents(&entry.path(), &mut dirs, 0);
            }
        }
        let mut paths = self.paths.lock().unwrap_or_else(|e| e.into_inner());
        // 掛載及名稱表替換共用鎖；讀到未知 wd 時保守重掃，不丟掛載空窗內的事件。
        let mut names = self.names.lock().unwrap_or_else(|e| e.into_inner());
        let mut next_names: BTreeMap<i32, Option<BTreeSet<Vec<u8>>>> = BTreeMap::new();
        let mut next = BTreeMap::new();
        for (path, wanted) in dirs {
            #[cfg(all(test, feature = "test-fakes"))]
            BEFORE_ADD.with(|hook| { if let Some(hook) = hook.borrow_mut().as_mut() { hook(&path); } });
            let name = CString::new(path.as_os_str().as_bytes()).unwrap();
            let mask = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO
                | libc::IN_ATTRIB | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_ONLYDIR;
            let wd = unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), name.as_ptr(), mask) };
            if wd < 0 {
                let error = std::io::Error::last_os_error();
                if matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) { continue; }
                return Err(posix_io_error(error));
            }
            match next_names.entry(wd) {
                std::collections::btree_map::Entry::Vacant(e) => { e.insert(wanted); }
                std::collections::btree_map::Entry::Occupied(mut e) => match (e.get_mut(), wanted) {
                    (Some(existing), Some(wanted)) => existing.extend(wanted),
                    (existing, _) => *existing = None,
                },
            }
            next.insert(wd, path);
        }
        let changed = *paths != next || *names != next_names;
        for wd in paths.keys().filter(|wd| !next.contains_key(wd)) {
            unsafe { libc::inotify_rm_watch(self.fd.as_raw_fd(), *wd); }
        }
        *paths = next;
        *names = next_names;
        Ok(changed)
    }
}

/// J15：父目錄、別名及 `..` 交由核心解析；祖先也納入，才能察覺整層替換。
fn collect_parents(path: &Path, dirs: &mut BTreeMap<PathBuf, Option<BTreeSet<Vec<u8>>>>, depth: usize) {
    if depth >= 40 { return; }
    // 每一層都保留「父目錄 → 下一個名稱」，即使子目錄尚不存在也能在建立時醒來。
    // canonicalize 僅用於已存在的父目錄；不在詞法上消去 symlink 後的 `..`。
    for item in path.ancestors() {
        let Some(name) = item.file_name() else { continue; };
        let parent = item.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        if let Ok(parent) = std::fs::canonicalize(parent) {
            if parent.is_dir() {
                if let Some(names) = dirs.entry(parent.clone()).or_insert_with(|| Some(BTreeSet::new())) {
                    names.insert(name.as_bytes().to_vec());
                }
                if let Ok(link) = std::fs::read_link(parent.join(name)) {
                    collect_parents(&parent.join(link), dirs, depth + 1);
                }
            }
        }
    }
}
impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.wake();
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

#[cfg(all(test, feature = "test-fakes"))]
#[test]
fn j10_child_created_before_parent_watch_is_armed() {
    let dir = tempfile::tempdir().unwrap();
    let serial = dir.path().join("serial");
    let byid = serial.join("by-id");
    std::fs::create_dir(&serial).unwrap();
    let (parent, child) = (serial.clone(), byid.clone());
    BEFORE_ADD.with(|hook| *hook.borrow_mut() = Some(Box::new(move |path| {
        if path == parent && !child.exists() { std::fs::create_dir(&child).unwrap(); }
    })));
    let watch = Watch::new(vec![byid.clone()]).unwrap();
    BEFORE_ADD.with(|hook| *hook.borrow_mut() = None);
    assert!(watch.paths.lock().unwrap().values().any(|p| p == &byid),
        "J10：父目錄掛載前出現的子目錄必須已掛載，才可採用掃描結果");
    std::fs::write(byid.join("dut"), "A").unwrap();
    watch.events.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    std::fs::write(dir.path().join("next"), "B").unwrap();
    std::fs::rename(dir.path().join("next"), byid.join("dut")).unwrap();
    watch.events.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
}

/// J32 純函式：None 表示裝置目錄全收；其餘 wd 只理會指定名稱。
/// 無法完整解析的資料及核心生命週期事件一律重掃，避免以過濾掩蓋裝置變動。
fn needs_rescan(mut buf: &[u8], names: &BTreeMap<i32, Option<BTreeSet<Vec<u8>>>>) -> bool {
    while !buf.is_empty() {
        if buf.len() < 16 { return true; }
        let wd = i32::from_ne_bytes(buf[..4].try_into().unwrap());
        let mask = u32::from_ne_bytes(buf[4..8].try_into().unwrap());
        let len = u32::from_ne_bytes(buf[12..16].try_into().unwrap()) as usize;
        let Some(end) = 16usize.checked_add(len).filter(|end| *end <= buf.len()) else { return true; };
        if mask & (libc::IN_Q_OVERFLOW | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF
            | libc::IN_IGNORED | libc::IN_UNMOUNT) != 0 { return true; }
        let Some(Some(wanted)) = names.get(&wd) else { return true; };
        let bytes = &buf[16..end];
        let Some(nul) = bytes.iter().position(|b| *b == 0) else { return true; };
        if nul == 0 || wanted.contains(&bytes[..nul]) { return true; }
        buf = &buf[end..];
    }
    false
}

#[cfg(test)]
mod event_tests {
    use super::*;

    fn event(wd: i32, mask: u32, name: &[u8]) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend(wd.to_ne_bytes());
        bytes.extend(mask.to_ne_bytes());
        bytes.extend(0u32.to_ne_bytes());
        let len = if name.is_empty() { 0 } else { (name.len() + 4) & !3 };
        bytes.extend((len as u32).to_ne_bytes());
        bytes.extend(name);
        bytes.resize(16 + len, 0);
        bytes
    }

    #[test]
    fn j32_ancestor_names_device_directory_and_uncertain_events() {
        let names = BTreeMap::from([(1, Some(BTreeSet::from([b"serial".to_vec()]))), (2, None)]);
        for mask in [libc::IN_CREATE, libc::IN_DELETE, libc::IN_MOVED_FROM,
            libc::IN_MOVED_TO, libc::IN_ATTRIB] {
            assert!(!needs_rescan(&event(1, mask, b"unrelated"), &names), "上層無關名稱不重掃");
            assert!(needs_rescan(&event(1, mask, b"serial"), &names), "宣告路徑的建立、消失與換名不可漏");
            assert!(needs_rescan(&event(2, mask, b"any-device"), &names), "裝置目錄全收");
        }
        for mask in [libc::IN_Q_OVERFLOW, libc::IN_DELETE_SELF, libc::IN_MOVE_SELF,
            libc::IN_IGNORED, libc::IN_UNMOUNT] {
            assert!(needs_rescan(&event(1, mask, b"unrelated"), &names));
        }
        assert!(needs_rescan(&event(-1, libc::IN_Q_OVERFLOW, b""), &names));
        assert!(needs_rescan(&event(99, libc::IN_CREATE, b"unknown"), &names));
        assert!(needs_rescan(&event(1, libc::IN_ATTRIB, b""), &names));
        let ignored = event(1, libc::IN_CREATE, b"unrelated");
        for cut in 1..ignored.len() {
            assert!(needs_rescan(&ignored[..cut], &names), "截斷不可當作無關事件：{cut}");
        }
        let mut batch = ignored.clone();
        batch.extend(event(1, libc::IN_MOVED_TO, b"serial"));
        assert!(needs_rescan(&batch, &names), "不能只檢查第一個事件");
        assert!(!needs_rescan(&[ignored.clone(), ignored].concat(), &names));
        assert!(!needs_rescan(&[], &names));
    }
}
