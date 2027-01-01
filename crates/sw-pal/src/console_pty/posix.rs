//! POSIX 哨兵 PTY 建立與 master 端 I/O。

use std::collections::HashSet;
use std::ffi::CStr;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use std::path::Path;

use crate::console_pty::{ConsoleIo, ConsoleWriteHalf, KeepAlive, PtyPair, PtySlaveRef, Readiness, TermSpeed};
use crate::traits::{IoWaker, PalError, PalResult, ReadOutcome};

/// 測試用：開一對帶 CLOEXEC 的 PTY fd（master, slave）。直接用 `openpty` 會讓平行測試啟動的子行程繼承到它。
#[cfg(all(any(test, feature = "test-fakes"), target_os = "linux"))]
pub(crate) fn open_pty_cloexec() -> (libc::c_int, libc::c_int) {
    // SAFETY: posix_openpt／grantpt／unlockpt／ptsname_r／open 皆以有效參數呼叫；名稱寫入本呼叫專屬緩衝區。
    unsafe {
        let master = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
        assert!(master >= 0, "posix_openpt 失敗: {}", std::io::Error::last_os_error());
        assert_eq!(libc::grantpt(master), 0, "grantpt 失敗: {}", std::io::Error::last_os_error());
        assert_eq!(libc::unlockpt(master), 0, "unlockpt 失敗: {}", std::io::Error::last_os_error());
        let mut name = vec![0 as libc::c_char; 4096];
        let rc = libc::ptsname_r(master, name.as_mut_ptr(), name.len());
        assert_eq!(rc, 0, "ptsname_r 失敗: {}", std::io::Error::from_raw_os_error(rc));
        let slave = libc::open(name.as_ptr(), libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
        assert!(slave >= 0, "開啟 PTY slave 失敗: {}", std::io::Error::last_os_error());
        (master, slave)
    }
}

/// 非 Linux 的 POSIX：`openpty` 後立即設 FD_CLOEXEC（無原子介面；本專案 POSIX 正式平台為 Linux／WSL）。
#[cfg(all(any(test, feature = "test-fakes"), not(target_os = "linux")))]
pub(crate) fn open_pty_cloexec() -> (libc::c_int, libc::c_int) {
    let mut master: libc::c_int = -1;
    let mut slave: libc::c_int = -1;
    // SAFETY: 兩個輸出指標皆指向有效的 c_int；其餘參數允許為 null。
    let rc = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    assert_eq!(rc, 0, "openpty 失敗: {}", std::io::Error::last_os_error());
    for fd in [master, slave] {
        // SAFETY: fd 為 openpty 回傳的有效 fd。
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    (master, slave)
}

struct OpenPtyGuard {
    master: Option<RawFd>,
    slave: Option<RawFd>,
}

impl Drop for OpenPtyGuard {
    fn drop(&mut self) {
        // SAFETY: 這兩個 fd 只在本 guard 持有時關閉。
        unsafe {
            if let Some(fd) = self.master.take() {
                libc::close(fd);
            }
            if let Some(fd) = self.slave.take() {
                libc::close(fd);
            }
        }
    }
}

struct PtyWake {
    read_fd: RawFd,
    write_fd: RawFd,
    eventfd: bool,
}

impl PtyWake {
    fn new() -> Result<Self, i32> {
        #[cfg(target_os = "linux")]
        {
            // SAFETY: eventfd 不接收指標，回傳 fd 由此結構持有。
            let fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
            if fd < 0 {
                return Err(errno());
            }
            return Ok(Self {
                read_fd: fd,
                write_fd: fd,
                eventfd: true,
            });
        }
        #[cfg(not(target_os = "linux"))]
        {
            let mut fds = [-1; 2];
            // SAFETY: fds 指向兩個有效整數欄位。
            if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                return Err(errno());
            }
            for fd in fds {
                if let Err(code) = set_fd_flags(fd) {
                    // SAFETY: pipe 回傳的兩個 fd 尚未移交且各關閉一次。
                    unsafe {
                        libc::close(fds[0]);
                        libc::close(fds[1]);
                    }
                    return Err(code);
                }
            }
            Ok(Self {
                read_fd: fds[0],
                write_fd: fds[1],
                eventfd: false,
            })
        }
    }
}

impl Drop for PtyWake {
    fn drop(&mut self) {
        // SAFETY: 此結構獨占持有 wake fd；eventfd 的讀寫 fd 是同一個。
        unsafe {
            libc::close(self.read_fd);
            if self.write_fd != self.read_fd {
                libc::close(self.write_fd);
            }
        }
    }
}

struct PtyWaker {
    write_fd: Mutex<RawFd>,
    eventfd: bool,
}

impl IoWaker for PtyWaker {
    fn wake(&self) {
        let write_fd = self
            .write_fd
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fd = *write_fd;
        if fd < 0 {
            return;
        }
        let event = 1u64;
        let byte = [1u8];
        let (ptr, len) = if self.eventfd {
            ((&event as *const u64).cast(), std::mem::size_of::<u64>())
        } else {
            (byte.as_ptr().cast(), byte.len())
        };
        loop {
            // SAFETY: ptr 指向 len 位元組的有效緩衝區，fd 是非阻塞 wake fd。
            let rc = unsafe { libc::write(fd, ptr, len) };
            if rc >= 0 {
                return;
            }
            let code = errno();
            if code == libc::EINTR {
                continue;
            }
            // EAGAIN 表示 wake fd 已可讀。
            return;
        }
    }
}

struct PtyMaster {
    fd: RawFd,
    wake: PtyWake,
    waker: Arc<PtyWaker>,
    slave_path: String,
}

impl Drop for PtyMaster {
    fn drop(&mut self) {
        *self
            .waker
            .write_fd
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = -1;
        // SAFETY: master fd 由本結構獨占持有。
        unsafe {
            libc::close(self.fd);
        }
    }
}

impl ConsoleIo for PtyMaster {
    fn read(&mut self, buf: &mut [u8], timeout: Option<Duration>) -> PalResult<ReadOutcome> {
        if buf.is_empty() {
            return Ok(ReadOutcome::Data(0));
        }
        let start = Instant::now();
        loop {
            let timeout_ms = remaining_timeout_ms(start, timeout);
            let mut fds = [
                libc::pollfd {
                    fd: self.fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.wake.read_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: fds 是有效的兩個 pollfd 結構。
            let rc = unsafe {
                libc::poll(
                    fds.as_mut_ptr(),
                    fds.len() as libc::nfds_t,
                    timeout_ms.unwrap_or(-1),
                )
            };
            if rc == 0 {
                return Ok(ReadOutcome::TimedOut);
            }
            if rc < 0 {
                let code = errno();
                if code == libc::EINTR {
                    continue;
                }
                return Err(PalError::from_errno(code));
            }
            if fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                drain_wake(self.wake.read_fd, self.wake.eventfd);
                return Ok(ReadOutcome::Woken);
            }
            if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                // SAFETY: buf 為有效輸出緩衝區，master fd 由本結構持有。
                let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
                if n > 0 {
                    return Ok(ReadOutcome::Data(n as usize));
                }
                if n == 0 {
                    return Ok(ReadOutcome::Eof);
                }
                let code = errno();
                if code == libc::EINTR || code == libc::EAGAIN || code == libc::EWOULDBLOCK {
                    continue;
                }
                if code == libc::EIO {
                    return Ok(ReadOutcome::Eof);
                }
                return Err(PalError::from_errno(code));
            }
            if fds[0].revents & libc::POLLNVAL != 0 {
                return Err(PalError::from_errno(libc::EBADF));
            }
        }
    }

    fn try_write(&mut self, data: &[u8]) -> PalResult<usize> {
        loop {
            // SAFETY: data 在同步 write 期間有效，master fd 由本結構持有。
            let n = unsafe { libc::write(self.fd, data.as_ptr().cast(), data.len()) };
            if n >= 0 {
                return Ok(n as usize);
            }
            let code = errno();
            if code == libc::EINTR {
                continue;
            }
            if code == libc::EAGAIN || code == libc::EWOULDBLOCK {
                return Ok(0);
            }
            return Err(PalError::from_errno(code));
        }
    }

    fn waker(&self) -> Arc<dyn IoWaker> {
        Arc::clone(&self.waker) as Arc<dyn IoWaker>
    }

    fn has_external_peer(&self, held: Option<&HashSet<String>>) -> bool {
        external_peer_from_held(held, &self.slave_path)
    }

    fn close(self: Box<Self>) {}

    fn mux_handle(&self) -> crate::console_mux::MuxHandle {
        crate::console_mux::MuxHandle(crate::console_mux::MuxHandleInner::Posix(self.fd))
    }
    fn clone_writer(&self) -> PalResult<Box<dyn ConsoleWriteHalf>> {
        // F_DUPFD_CLOEXEC：新 fd 與 master 共用 open file description（O_NONBLOCK 一併共用）。
        // SAFETY: self.fd 由本結構持有且仍開啟。
        let fd = unsafe { libc::fcntl(self.fd, libc::F_DUPFD_CLOEXEC, 0) };
        if fd < 0 {
            return Err(PalError::from_errno(errno()));
        }
        Ok(Box::new(PtyWriteHalf { fd }))
    }

    fn wait_readable(&mut self, timeout: Option<Duration>) -> PalResult<Readiness> {
        let start = Instant::now();
        loop {
            let timeout_ms = remaining_timeout_ms(start, timeout);
            let mut fds = [
                libc::pollfd {
                    fd: self.fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.wake.read_fd,
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: fds 是有效的兩個 pollfd 結構。
            let rc = unsafe {
                libc::poll(
                    fds.as_mut_ptr(),
                    fds.len() as libc::nfds_t,
                    timeout_ms.unwrap_or(-1),
                )
            };
            if rc == 0 {
                return Ok(Readiness::TimedOut);
            }
            if rc < 0 {
                let code = errno();
                if code == libc::EINTR {
                    continue;
                }
                return Err(PalError::from_errno(code));
            }
            if fds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                drain_wake(self.wake.read_fd, self.wake.eventfd);
                return Ok(Readiness::Woken);
            }
            if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                return Ok(Readiness::Ready);
            }
            if fds[0].revents & libc::POLLNVAL != 0 {
                return Err(PalError::from_errno(libc::EBADF));
            }
        }
    }
}

/// `dup(master)` 的寫入分身；EAGAIN → `Ok(0)`。
struct PtyWriteHalf {
    fd: RawFd,
}

impl Drop for PtyWriteHalf {
    fn drop(&mut self) {
        // SAFETY: dup 出來的 fd 由本結構獨占持有。
        unsafe {
            libc::close(self.fd);
        }
    }
}

impl ConsoleWriteHalf for PtyWriteHalf {
    fn try_write(&mut self, data: &[u8]) -> PalResult<usize> {
        loop {
            // SAFETY: data 在同步 write 期間有效，fd 由本結構持有。
            let n = unsafe { libc::write(self.fd, data.as_ptr().cast(), data.len()) };
            if n >= 0 {
                return Ok(n as usize);
            }
            let code = errno();
            if code == libc::EINTR {
                continue;
            }
            if code == libc::EAGAIN || code == libc::EWOULDBLOCK {
                return Ok(0);
            }
            return Err(PalError::from_errno(code));
        }
    }
}

fn io_err(e: std::io::Error) -> PalError {
    PalError::from_errno(e.raw_os_error().unwrap_or(libc::EIO))
}

/// 建立（或取代）端點 symlink：先建父目錄，再以「暫名 symlink + rename」原子取代；目標是目錄時失敗、不動它。
pub(crate) fn link(slave_path: &str, link: &Path) -> PalResult<()> {
    if let Some(parent) = link.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(io_err)?;
    }
    let mut tmp_name = link.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(format!(".tmp{}", std::process::id()));
    let tmp = link.with_file_name(tmp_name);
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(slave_path, &tmp).map_err(io_err)?;
    if let Err(e) = std::fs::rename(&tmp, link) {
        let _ = std::fs::remove_file(&tmp);
        return Err(io_err(e));
    }
    Ok(())
}

/// 移除端點 symlink；不存在視為成功；目錄不動、回錯。
pub(crate) fn unlink(link: &Path) -> PalResult<()> {
    match std::fs::remove_file(link) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(e)),
    }
}

/// 開啟 slave（不設 TIOCEXCL、不取為控制終端）；呼叫者負責 close。
fn open_slave(slave: &PtySlaveRef) -> PalResult<RawFd> {
    let c = std::ffi::CString::new(slave.path.as_bytes())
        .map_err(|_| PalError::from_errno(libc::EINVAL))?;
    // SAFETY: c 為 NUL 結尾路徑。
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(PalError::from_errno(errno()));
    }
    Ok(fd)
}

/// CPython `tty.setraw`（when=TCSAFLUSH）等價。
pub(crate) fn tty_setraw(slave: &PtySlaveRef) -> PalResult<()> {
    let fd = open_slave(slave)?;
    let result = (|| {
        // SAFETY: attrs 是 tcgetattr 輸出位置，fd 開啟中。
        let mut t: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(fd, &mut t) } != 0 {
            return Err(errno());
        }
        t.c_iflag &= !(libc::BRKINT | libc::ICRNL | libc::INPCK | libc::ISTRIP | libc::IXON);
        t.c_oflag &= !libc::OPOST;
        t.c_cflag &= !(libc::CSIZE | libc::PARENB);
        t.c_cflag |= libc::CS8;
        t.c_lflag &= !(libc::ECHO | libc::ICANON | libc::IEXTEN | libc::ISIG);
        t.c_cc[libc::VMIN] = 1;
        t.c_cc[libc::VTIME] = 0;
        // SAFETY: fd 開啟中，t 為有效 termios。
        if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &t) } != 0 {
            return Err(errno());
        }
        Ok(())
    })();
    // SAFETY: fd 由本函式開啟且只關一次。
    unsafe { libc::close(fd) };
    result.map_err(PalError::from_errno)
}

/// 讀取 slave 的 ispeed／ospeed（原始 `speed_t` 代碼）。
pub(crate) fn tcgetattr_speed(slave: &PtySlaveRef) -> PalResult<TermSpeed> {
    let fd = open_slave(slave)?;
    // SAFETY: attrs 是 tcgetattr 輸出位置，fd 開啟中。
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::tcgetattr(fd, &mut t) };
    let code = errno();
    // SAFETY: fd 由本函式開啟且只關一次。
    unsafe { libc::close(fd) };
    if rc != 0 {
        return Err(PalError::from_errno(code));
    }
    // SAFETY: t 為 tcgetattr 填好的有效 termios。
    let (i, o) = unsafe { (libc::cfgetispeed(&t), libc::cfgetospeed(&t)) };
    Ok(TermSpeed {
        ispeed: i as u32,
        ospeed: o as u32,
    })
}

/// 建立 byte-transparent PTY；master 非阻塞，daemon 保留 slave fd 避免閒置 EOF。
pub(crate) fn create_pty() -> PalResult<PtyPair> {
    let mut master = -1;
    let mut slave = -1;
    // SAFETY: 輸出指標均有效，其餘 openpty 參數可為 null。
    if unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null(),
        )
    } != 0
    {
        return Err(PalError::from_errno(errno()));
    }
    let mut guard = OpenPtyGuard {
        master: Some(master),
        slave: Some(slave),
    };
    set_cloexec(master).map_err(PalError::from_errno)?;
    set_cloexec(slave).map_err(PalError::from_errno)?;
    set_nonblocking(master).map_err(PalError::from_errno)?;
    configure_slave(slave).map_err(PalError::from_errno)?;

    let mut name = vec![0 as libc::c_char; 4096];
    // SAFETY: name 是可寫緩衝區，長度已提供；slave 仍開啟。
    let rc = unsafe { libc::ttyname_r(slave, name.as_mut_ptr(), name.len()) };
    if rc != 0 {
        return Err(PalError::from_errno(rc));
    }
    // SAFETY: ttyname_r 成功時 name 含 NUL 結尾路徑。
    let slave_path = unsafe { CStr::from_ptr(name.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    let wake = PtyWake::new().map_err(PalError::from_errno)?;
    let waker = Arc::new(PtyWaker {
        write_fd: Mutex::new(wake.write_fd),
        eventfd: wake.eventfd,
    });

    let master = guard.master.take().expect("master fd");
    let slave = guard.slave.take().expect("slave fd");
    // SAFETY: 兩個 fd 均由 guard 唯一持有，現在移交給結果物件。
    let keepalive = unsafe { OwnedFd::from_raw_fd(slave) };
    Ok(PtyPair {
        master: Box::new(PtyMaster {
            fd: master,
            wake,
            waker,
            slave_path: slave_path.clone(),
        }),
        slave_keepalive: KeepAlive {
            _watch: None,
            _fd: Some(keepalive),
        },
        slave_ref: PtySlaveRef {
            path: slave_path.clone(),
        },
        slave_path,
    })
}

fn configure_slave(fd: RawFd) -> Result<(), i32> {
    // SAFETY: attrs 是 tcgetattr 輸出位置，fd 是 openpty 回傳的 slave。
    let mut attrs: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut attrs) } != 0 {
        return Err(errno());
    }
    // 保存 openpty 提供的 kernel default，覆寫 c_cflag 時一併維持原速率，避免變成 B0。
    let input_speed = unsafe { libc::cfgetispeed(&attrs) };
    let output_speed = unsafe { libc::cfgetospeed(&attrs) };
    attrs.c_iflag = 0;
    attrs.c_oflag = 0;
    attrs.c_lflag = 0;
    attrs.c_cflag = libc::CREAD | libc::CLOCAL | libc::CS8;
    attrs.c_cc[libc::VMIN] = 1;
    attrs.c_cc[libc::VTIME] = 0;
    // SAFETY: attrs 來自 tcgetattr，且速率值由同一 termios 讀取。
    if unsafe { libc::cfsetispeed(&mut attrs, input_speed) } != 0 {
        return Err(errno());
    }
    // SAFETY: attrs 來自 tcgetattr，且速率值由同一 termios 讀取。
    if unsafe { libc::cfsetospeed(&mut attrs, output_speed) } != 0 {
        return Err(errno());
    }
    // SAFETY: fd 尚開啟，attrs 為有效 termios 結構。
    if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &attrs) } != 0 {
        return Err(errno());
    }
    Ok(())
}

fn external_peer_from_held(held: Option<&HashSet<String>>, slave_path: &str) -> bool {
    held.map_or(true, |paths| paths.contains(slave_path))
}

fn set_nonblocking(fd: RawFd) -> Result<(), i32> {
    // SAFETY: fcntl 不保留指標，fd 由 openpty guard 持有。
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(errno());
    }
    Ok(())
}

fn set_cloexec(fd: RawFd) -> Result<(), i32> {
    // SAFETY: fcntl 不保留指標，fd 由 openpty guard 持有。
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return Err(errno());
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
fn set_fd_flags(fd: RawFd) -> Result<(), i32> {
    set_nonblocking(fd)?;
    set_cloexec(fd)
}

fn drain_wake(fd: RawFd, eventfd: bool) {
    let mut buf = [0u8; 128];
    loop {
        let len = if eventfd {
            std::mem::size_of::<u64>()
        } else {
            buf.len()
        };
        // SAFETY: buf 至少有 len 位元組，fd 是非阻塞 wake fd。
        let rc = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), len) };
        if rc > 0 {
            continue;
        }
        if rc < 0 && errno() == libc::EINTR {
            continue;
        }
        return;
    }
}

fn remaining_timeout_ms(start: Instant, timeout: Option<Duration>) -> Option<i32> {
    let timeout = timeout?;
    let elapsed = start.elapsed();
    if elapsed >= timeout {
        return Some(0);
    }
    let remaining = timeout - elapsed;
    let millis = remaining.as_millis();
    let rounded = millis
        + if remaining.subsec_nanos() % 1_000_000 != 0 {
            1
        } else {
            0
        };
    Some(rounded.clamp(1, i32::MAX as u128) as i32)
}

fn errno() -> i32 {
    std::io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    #[test]
    #[ignore = "cap:posix_pty"]
    #[allow(non_snake_case)]
    fn cap_posix_pty__zero_timeout_reads_ready_data_and_wake() {
        let mut pair = create_pty().expect("create PTY");
        let mut slave = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(&pair.slave_path)
            .expect("open PTY slave");
        slave.write_all(b"x").expect("write PTY slave");

        let mut buf = [0; 8];
        assert!(matches!(
            pair.master.read(&mut buf, Some(Duration::ZERO)),
            Ok(ReadOutcome::Data(1))
        ));
        assert_eq!(buf[0], b'x');
        pair.master.waker().wake();
        assert!(matches!(
            pair.master.read(&mut buf, Some(Duration::ZERO)),
            Ok(ReadOutcome::Woken)
        ));
    }

    #[test]
    fn external_peer_held_paths_fail_closed_when_unknown() {
        let held = HashSet::from(["/dev/pts/4".to_string()]);
        assert!(external_peer_from_held(None, "/dev/pts/4"));
        assert!(external_peer_from_held(Some(&held), "/dev/pts/4"));
        assert!(!external_peer_from_held(Some(&held), "/dev/pts/5"));
    }

    #[test]
    #[ignore = "cap:posix_pty"]
    #[allow(non_snake_case)]
    fn cap_posix_pty__new_slave_speed_not_b0() {
        let (master, slave) = crate::console_pty::posix::open_pty_cloexec();
        let _guard = OpenPtyGuard {
            master: Some(master),
            slave: Some(slave),
        };
        let mut before: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: slave 仍由 guard 持有。
        assert_eq!(unsafe { libc::tcgetattr(slave, &mut before) }, 0);
        let input_speed = unsafe { libc::cfgetispeed(&before) };
        let output_speed = unsafe { libc::cfgetospeed(&before) };
        assert_ne!(input_speed, libc::B0, "PTY kernel default input speed");
        assert_ne!(output_speed, libc::B0, "PTY kernel default output speed");

        configure_slave(slave).expect("設定哨兵 slave");
        let mut after: libc::termios = unsafe { std::mem::zeroed() };
        // SAFETY: slave 仍由 guard 持有。
        assert_eq!(unsafe { libc::tcgetattr(slave, &mut after) }, 0);
        assert_eq!(unsafe { libc::cfgetispeed(&after) }, input_speed);
        assert_eq!(unsafe { libc::cfgetospeed(&after) }, output_speed);
    }

    #[test]
    fn pty_master_read_write_wait_link_and_error_paths() {
        use std::os::fd::AsRawFd;

        // 1) PtyMaster::read、wait_readable、try_write、clone_writer、waker。
        let mut pair = create_pty().expect("建立自用 PTY");
        let waker = pair.master.waker();
        let mut writer = pair.master.clone_writer().expect("clone_writer");

        let mut empty = [];
        assert_eq!(pair.master.read(&mut empty, Some(Duration::ZERO)).unwrap(), ReadOutcome::Data(0));
        let mut buf = [0u8; 32];
        assert_eq!(pair.master.read(&mut buf, Some(Duration::ZERO)).unwrap(), ReadOutcome::TimedOut);
        assert_eq!(pair.master.wait_readable(Some(Duration::ZERO)).unwrap(), Readiness::TimedOut);

        waker.wake();
        assert_eq!(pair.master.wait_readable(Some(Duration::from_secs(30))).unwrap(), Readiness::Woken);
        waker.wake();
        assert_eq!(pair.master.read(&mut buf, Some(Duration::from_secs(30))).unwrap(), ReadOutcome::Woken);

        // slave 寫入 → master wait_readable(Ready) → master read(Data)。
        let mut slave = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
            .open(&pair.slave_path)
            .expect("open slave");
        slave.write_all(b"hey").unwrap();
        assert_eq!(pair.master.wait_readable(Some(Duration::from_secs(30))).unwrap(), Readiness::Ready);
        assert_eq!(pair.master.read(&mut buf, Some(Duration::from_secs(30))).unwrap(), ReadOutcome::Data(3));
        assert_eq!(&buf[..3], b"hey");

        // master 與 clone_writer 寫入直到核心緩衝區滿回 Ok(0)（EAGAIN），不阻塞。
        assert!(pair.master.try_write(b"a").unwrap() > 0);
        assert!(writer.try_write(b"b").unwrap() > 0);
        let fill = [b'z'; 4096];
        let mut hit_zero = false;
        for _ in 0..256 {
            if pair.master.try_write(&fill).unwrap() == 0 {
                hit_zero = true;
                break;
            }
        }
        assert!(hit_zero, "寫滿 PTY 緩衝區應回 Ok(0)");
        // Linux PTY 的 flush_to_ldisc 工作佇列可能在兩次寫入間清出部分 flip buffer，
        // 迴圈寫入至 clone_writer 同樣觸及 EAGAIN（Ok(0)）以保持決定性。
        let mut writer_hit_zero = false;
        for _ in 0..256 {
            if writer.try_write(&fill).unwrap() == 0 {
                writer_hit_zero = true;
                break;
            }
        }
        assert!(writer_hit_zero, "clone_writer 寫滿 PTY 緩衝區應回 Ok(0)");

        // 關閉所有 slave fd → master read 收到 EIO 轉為 Eof。
        drop(slave);
        drop(pair.slave_keepalive);
        assert_eq!(pair.master.read(&mut buf, Some(Duration::from_secs(30))).unwrap(), ReadOutcome::Eof);

        // master 關閉後 waker.wake() 為安全 no-op（write_fd == -1）。
        drop(writer);
        pair.master.close();
        waker.wake();

        // 2) drain_wake（非 eventfd pipe 模式）、remaining_timeout_ms 到期回 Some(0)。
        let mut pfd = [-1; 2];
        assert_eq!(unsafe { libc::pipe(pfd.as_mut_ptr()) }, 0);
        set_nonblocking(pfd[0]).unwrap();
        set_cloexec(pfd[0]).unwrap();
        assert_eq!(unsafe { libc::write(pfd[1], b"1".as_ptr().cast(), 1) }, 1);
        let mut pre = libc::pollfd {
            fd: pfd[0],
            events: libc::POLLIN,
            revents: 0,
        };
        assert_eq!(unsafe { libc::poll(&mut pre, 1, 0) }, 1);
        assert_ne!(pre.revents & libc::POLLIN, 0);
        drain_wake(pfd[0], false);
        let mut check = [0u8; 1];
        assert_eq!(unsafe { libc::read(pfd[0], check.as_mut_ptr().cast(), 1) }, -1);
        assert_eq!(errno(), libc::EAGAIN, "drain_wake 應讀乾管線所有喚醒位元組");
        unsafe {
            libc::close(pfd[0]);
            libc::close(pfd[1]);
        }
        assert_eq!(
            remaining_timeout_ms(
                Instant::now() - Duration::from_secs(1),
                Some(Duration::from_millis(1))
            ),
            Some(0)
        );

        // 3) link／unlink 對目錄失敗、unlink 不存在成功、open_slave／tty_setraw／tcgetattr_speed／configure_slave／set_* 錯誤。
        let tmp = tempfile::tempdir().unwrap();
        let existing_dir = tmp.path().join("cannot-replace-dir");
        std::fs::create_dir(&existing_dir).unwrap();
        assert!(link("/dev/null", &existing_dir).is_err());
        assert!(unlink(&existing_dir).is_err());
        unlink(&tmp.path().join("absent-link")).unwrap();

        let bad_nul = PtySlaveRef { path: "/dev/bad\0pty".into() };
        assert_eq!(open_slave(&bad_nul).unwrap_err().os_code, Some(libc::EINVAL));
        let missing = PtySlaveRef { path: tmp.path().join("no-such-pty").to_string_lossy().into_owned() };
        assert_eq!(open_slave(&missing).unwrap_err().os_code, Some(libc::ENOENT));

        let reg = tmp.path().join("regular.txt");
        std::fs::write(&reg, b"not a tty").unwrap();
        let reg_ref = PtySlaveRef { path: reg.to_string_lossy().into_owned() };
        assert_eq!(tty_setraw(&reg_ref).unwrap_err().os_code, Some(libc::ENOTTY));
        assert_eq!(tcgetattr_speed(&reg_ref).unwrap_err().os_code, Some(libc::ENOTTY));
        let f = std::fs::File::open(&reg).unwrap();
        assert_eq!(configure_slave(f.as_raw_fd()), Err(libc::ENOTTY));
        assert_eq!(set_nonblocking(-1), Err(libc::EBADF));
        assert_eq!(set_cloexec(-1), Err(libc::EBADF));
    }
}
