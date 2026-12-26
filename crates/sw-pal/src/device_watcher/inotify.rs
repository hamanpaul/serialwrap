//! J10：先掛監看再掃描；通知保留到 consumer 收取，不用輪詢 fd。
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CString, OsStr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use crossbeam_channel::{bounded, Receiver};
use crate::console_mux::posix::WakeFd;
use crate::traits::{IoWaker, PalResult, posix_io_error};

#[cfg(all(test, feature = "test-fakes"))]
thread_local! { pub(super) static FAIL_INIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }

#[cfg(all(test, feature = "test-fakes"))]
thread_local! { static BEFORE_ADD: std::cell::RefCell<Option<Box<dyn FnMut(&std::path::Path)>>> = std::cell::RefCell::new(None); }

pub(super) struct Watch {
    fd: Arc<OwnedFd>,
    dirs: Vec<PathBuf>,
    paths: Arc<Mutex<BTreeMap<i32, PathBuf>>>,
    targets: Arc<Mutex<Vec<PathBuf>>>,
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
        let mut watch = Self { fd, dirs: dirs.clone(), paths: Arc::new(Mutex::new(BTreeMap::new())), targets: Arc::new(Mutex::new(dirs.clone())), stop, thread: None, events };
        watch.refresh()?;
        let (fd, stop, paths, targets) = (watch.fd.clone(), watch.stop.clone(), watch.paths.clone(), watch.targets.clone());
        watch.thread = Some(std::thread::Builder::new().name("device-inotify".into()).spawn(move || {
            let mut fds = [libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: stop.read_fd(), events: libc::POLLIN, revents: 0 }];
            let mut buf = [0u8; 65536];
            loop {
                // SAFETY：fds、buf 都由此 thread 獨占。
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
                let paths = paths.lock().unwrap_or_else(|e| e.into_inner());
                let dirs = targets.lock().unwrap_or_else(|e| e.into_inner());
                let mut offset = 0;
                let mut relevant = false;
                while offset + std::mem::size_of::<libc::inotify_event>() <= n as usize {
                    // inotify 的記錄可能未對齊 Rust 結構，使用 read_unaligned。
                    let event = unsafe { (buf.as_ptr().add(offset) as *const libc::inotify_event).read_unaligned() };
                    let start = offset + std::mem::size_of::<libc::inotify_event>();
                    let end = start + event.len as usize;
                    if end > n as usize { break; }
                    let name = &buf[start..end];
                    let name = OsStr::from_bytes(name.split(|b| *b == 0).next().unwrap_or_default());
                    relevant |= event.mask & (libc::IN_Q_OVERFLOW | libc::IN_IGNORED | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0
                        || paths.get(&event.wd).is_some_and(|path| {
                            dirs.iter().any(|dir| path == dir || dir.strip_prefix(path).ok()
                                .and_then(|p| p.components().next()).is_some_and(|c| c.as_os_str() == name))
                        });
                    offset = end;
                }
                if relevant { let _ = tx.try_send(()); }
            }
            // 通道斷線使外層明確退回每秒掃描。
        }).map_err(posix_io_error)?);
        Ok(watch)
    }
    /// 所有存在的祖先也掛上監看（只接收通往指定目錄的名稱），涵蓋祖先被搬走再重建。
    pub fn refresh(&mut self) -> PalResult<bool> {
        let mut paths = self.paths.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = BTreeMap::new();
        let mut targets = self.dirs.clone();
        let mut seen = BTreeSet::new();
        let mut index = 0;
        let mut depths = BTreeMap::new();
        while index < targets.len() {
            let target = targets[index].clone();
            index += 1;
            if !seen.insert(target.clone()) { continue; }
            // J10：由已掛載的祖先往下查；不存在的下一層若剛好建立，父層事件仍會保留。
            for path in target.ancestors().collect::<Vec<_>>().into_iter().rev() {
                if !path.is_dir() { break; }
                #[cfg(all(test, feature = "test-fakes"))]
                BEFORE_ADD.with(|hook| { if let Some(hook) = hook.borrow_mut().as_mut() { hook(path); } });
                let name = CString::new(path.as_os_str().as_bytes()).unwrap();
                let mask = libc::IN_CREATE | libc::IN_DELETE | libc::IN_MOVED_FROM | libc::IN_MOVED_TO
                    | libc::IN_ATTRIB | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_ONLYDIR;
                let wd = unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), name.as_ptr(), mask) };
                if wd < 0 {
                    let error = std::io::Error::last_os_error();
                    // 查詢與掛載之間被移除：父目錄已監看，下一輪事件會重掛。
                    if matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) { break; }
                    return Err(posix_io_error(error));
                }
                next.insert(wd, path.to_path_buf());
            }
            // 掃描依賴連結本身與其目標；斷鏈也要監看最近存在的祖先。
            let entries: Vec<_> = if self.dirs.contains(&target) {
                std::fs::read_dir(&target).ok().into_iter().flatten().filter_map(Result::ok).map(|e| e.path()).collect()
            } else { vec![target.clone()] };
            for entry in entries {
                let mut resolved = PathBuf::new();
                for component in entry.components() {
                    resolved.push(component);
                    if let Ok(link) = std::fs::read_link(&resolved) {
                        let dest = if link.is_absolute() { link } else {
                            // 相對目標相對於實際父目錄；父目錄本身也可能是連結。
                            let parent = resolved.parent().unwrap();
                            std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf()).join(link)
                        };
                        let mut normalized = PathBuf::new();
                        for c in dest.components() {
                            match c { std::path::Component::ParentDir => { normalized.pop(); }, std::path::Component::CurDir => {}, c => normalized.push(c) }
                        }
                        // Linux 的連結解析上限 40；循環連結不可能成為掃描結果。
                        if !targets.contains(&normalized) && *depths.get(&target).unwrap_or(&0) < 40 {
                            depths.insert(normalized.clone(), depths.get(&target).copied().unwrap_or(0) + 1);
                            targets.push(normalized);
                        }
                    }
                }
            }
        }
        *self.targets.lock().unwrap_or_else(|e| e.into_inner()) = targets;
        let changed = *paths != next;
        for wd in paths.keys().filter(|wd| !next.contains_key(wd)) {
            unsafe { libc::inotify_rm_watch(self.fd.as_raw_fd(), *wd); }
        }
        *paths = next;
        Ok(changed)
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
