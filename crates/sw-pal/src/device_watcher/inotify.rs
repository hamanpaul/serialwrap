//! J14～J16：只求監看目錄；所有事件都通知外層合併重掃。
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
        let mut watch = Self { fd, dirs, paths: Mutex::new(BTreeMap::new()), stop, thread: None, events };
        // 初掃前先掛監看；掛載空窗由外層掃描後的集合收斂補齊。
        for _ in 0..5 { if !watch.refresh()? { break; } }
        let (fd, stop) = (watch.fd.clone(), watch.stop.clone());
        watch.thread = Some(std::thread::Builder::new().name("device-inotify".into()).spawn(move || {
            let mut fds = [libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: stop.read_fd(), events: libc::POLLIN, revents: 0 }];
            let mut buf = [0u8; 65536];
            loop {
                // SAFETY：fds、buf 都由此 thread 獨占；事件不依名稱或 descriptor 過濾。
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
                if n > 0 { let _ = tx.try_send(()); }
            }
            // 通道斷線使外層明確退回每秒掃描。
        }).map_err(posix_io_error)?);
        Ok(watch)
    }

    pub fn refresh(&mut self) -> PalResult<bool> {
        let mut dirs = BTreeSet::new();
        for root in &self.dirs {
            collect_parents(root, &mut dirs);
            if let Ok(dir) = std::fs::canonicalize(root) { if dir.is_dir() { dirs.insert(dir); } }
            for entry in std::fs::read_dir(root).ok().into_iter().flatten().filter_map(Result::ok) {
                collect_parents(&entry.path(), &mut dirs);
            }
        }
        let mut paths = self.paths.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = BTreeMap::new();
        for path in dirs {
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
            next.insert(wd, path);
        }
        let changed = *paths != next;
        for wd in paths.keys().filter(|wd| !next.contains_key(wd)) {
            unsafe { libc::inotify_rm_watch(self.fd.as_raw_fd(), *wd); }
        }
        *paths = next;
        Ok(changed)
    }
}

/// J15：父目錄、別名及 `..` 交由核心解析；父目錄缺少時只退到最近存在的上層。
fn collect_parents(path: &Path, dirs: &mut BTreeSet<PathBuf>) {
    let mut item = path.to_path_buf();
    for _ in 0..40 {
        let parent = item.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let resolved = parent.ancestors().find_map(|p| std::fs::canonicalize(
            if p.as_os_str().is_empty() { Path::new(".") } else { p }
        ).ok().filter(|p| p.is_dir()));
        if let Some(dir) = resolved { dirs.insert(dir); }
        let Ok(parent) = std::fs::canonicalize(parent) else { break; };
        let Some(name) = item.file_name() else { break; };
        let Ok(link) = std::fs::read_link(parent.join(name)) else { break; };
        item = parent.join(link);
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
