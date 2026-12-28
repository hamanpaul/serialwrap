//! 測試用 POSIX 實作；正式分享端不在此平台提供。
use super::{Ending, Interest, PortHolder, ProcessMark};
use crate::console_mux::posix::{timeout_ms, WakeFd};
use crate::share_client::{LocalListener, LocalStream};
use std::{
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    ptr,
    sync::Arc,
    time::{Duration, Instant},
};

pub type Stream = LocalStream;

pub fn base_dir() -> io::Result<PathBuf> {
    Err(io::ErrorKind::Unsupported.into())
}
pub fn old_base_dir() -> io::Result<PathBuf> {
    Err(io::ErrorKind::Unsupported.into())
}
pub fn owner_dir(path: &Path) -> io::Result<()> {
    crate::share_client::private_dir(path)
}
pub fn identity(path: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).map(|m| (m.dev(), m.ino()))
}
/// Linux 以 [`isolate`] 的 parent-death signal 取代 Job Object，這裡不需要動作。
pub fn bind_lifetime() -> io::Result<()> {
    Ok(())
}
pub fn isolate(command: &mut Command) {
    command.process_group(0);
    #[cfg(target_os = "linux")]
    // SAFETY: fork 之後只呼叫 async-signal-safe 的 prctl。
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}
/// 建立時間（開機後的 tick）與執行檔路徑；行程已是 zombie 或屬於別的使用者時沒有映像路徑。
fn look(pid: u32) -> Option<(u64, Option<String>)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // 行程名稱可含空白與括號，從最後一個右括號之後才開始數；建立時間是整列第 22 欄。
    let created = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?.parse().ok()?;
    let image = std::fs::read_link(format!("/proc/{pid}/exe")).ok();
    Some((created, image.map(|p| p.to_string_lossy().into_owned())))
}
pub fn mark(child: &std::process::Child) -> io::Result<ProcessMark> {
    let Some((created, Some(image))) = look(child.id()) else { return Err(io::ErrorKind::NotFound.into()) };
    Ok(ProcessMark { pid: child.id(), created, image })
}
#[cfg(target_os = "linux")]
pub fn end(mark: &ProcessMark, limit: Duration) -> Ending {
    // SAFETY: 只取得指定 pid 的 pidfd；失敗時回負值。
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, mark.pid as libc::pid_t, 0) } as i32;
    if fd < 0 {
        return if io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) { Ending::Gone } else { Ending::Unproven };
    }
    // SAFETY: fd 剛建立，由 File 唯一持有並關閉。
    let held = unsafe { File::from_raw_fd(fd) };
    let ended = |limit: Duration| {
        let mut poll = libc::pollfd { fd: held.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: poll 為單一有效欄位；行程結束時 pidfd 變為可讀。
        unsafe { libc::poll(&mut poll, 1, limit.as_millis().min(60_000) as i32) == 1 }
    };
    if ended(Duration::ZERO) {
        return Ending::Gone;
    }
    match look(mark.pid) {
        Some((created, _)) if created != mark.created => return Ending::Gone,
        Some((_, Some(image))) if image == mark.image => {}
        _ => return if ended(Duration::ZERO) { Ending::Gone } else { Ending::Unproven },
    }
    // SAFETY: pidfd 固定指向上面核對過的行程，pid 之後被重用也不會送錯對象。
    unsafe { libc::syscall(libc::SYS_pidfd_send_signal, held.as_raw_fd(), libc::SIGKILL, ptr::null::<libc::siginfo_t>(), 0) };
    if ended(limit) { Ending::Ended } else { Ending::Unproven }
}
#[cfg(not(target_os = "linux"))]
pub fn end(_mark: &ProcessMark, _limit: Duration) -> Ending {
    Ending::Unproven
}
/// 分享端只在 Windows 找占用者；這裡一律無法證明。
pub fn port_holders(_com: &str, _ours: &[u32]) -> io::Result<Vec<PortHolder>> {
    Err(io::ErrorKind::Unsupported.into())
}
pub fn report_pipe() -> io::Result<(File, File)> {
    let mut fds = [-1; 2];
    // SAFETY: fds 有兩個可寫入的欄位。
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 兩個 fd 剛建立，各由一個 File 唯一持有。
    let (reader, writer) = unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) };
    // SAFETY: 只設定本行程讀端的 close-on-exec，寫端刻意保持可繼承。
    if unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((reader, writer))
}
pub fn raw(file: &File) -> u64 {
    file.as_raw_fd() as u64
}
pub fn open_pinned(path: &Path) -> io::Result<File> {
    File::open(path)
}
pub type Wake = WakeFd;
pub fn wake() -> io::Result<Arc<Wake>> {
    WakeFd::new().map_err(|e| io::Error::other(e.py_message))
}
pub fn wait<'a>(wake: &Wake, sockets: impl Iterator<Item = &'a Interest<'a>>, limit: Option<Duration>) -> io::Result<bool> {
    let begun = Instant::now();
    let mut fds = vec![libc::pollfd { fd: wake.read_fd(), events: libc::POLLIN, revents: 0 }];
    fds.extend(sockets.map(|s| {
        let events = if s.read { libc::POLLIN } else { 0 } | if s.write { libc::POLLOUT } else { 0 };
        libc::pollfd { fd: s.socket.as_raw_fd(), events, revents: 0 }
    }));
    // SAFETY: fds 為有效陣列，各 fd 在呼叫期間由呼叫端持有。
    while unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms(begun, limit)) } < 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
    if fds[0].revents != 0 {
        wake.drain();
    }
    Ok(fds[1..].iter().any(|fd| fd.revents != 0))
}
fn socket(dir: &Path) -> PathBuf {
    dir.join("control.sock")
}
/// socket 位於本次分享目錄內，隨該目錄一起移除。
pub struct Listener(LocalListener);
impl Listener {
    pub fn bind(dir: &Path, _generation: &str) -> io::Result<Self> {
        LocalListener::bind(&socket(dir)).map(Self)
    }
    pub fn accept(&mut self) -> io::Result<Stream> {
        loop {
            match self.0.accept() {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(20)),
                result => return result,
            }
        }
    }
}
pub fn connect(dir: &Path, _generation: &str, limit: Duration) -> io::Result<Stream> {
    let deadline = Instant::now() + limit;
    loop {
        match LocalStream::connect(&socket(dir)) {
            Ok(stream) => {
                stream.timeout(limit)?;
                return Ok(stream);
            }
            Err(e) if Instant::now() >= deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}
pub fn flush(stream: &mut Stream) -> io::Result<()> {
    use std::io::Write;
    stream.flush()
}
