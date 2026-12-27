//! C5 RPC 專用通知：單一等待者，通知可在進入等待前送達；不以 timeout 代替事件。
#[cfg(unix)]
use crate::console_mux::posix::WakeFd;
#[cfg(windows)]
use crate::console_mux::windows::{poll_sockets, WinWakePair};
use crate::traits::{IoWaker, PalResult};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;
#[cfg(unix)]
type Socket = std::os::fd::RawFd;
#[cfg(windows)]
type Socket = windows_sys::Win32::Networking::WinSock::SOCKET;

/// 直接阻塞在 `recv` 的讀取。通知先到時只留下 `notified`；讀取已登記時另關閉該 fd 的讀取方向喚醒它。
#[cfg(unix)]
#[derive(Default)]
struct Reading {
    notified: bool,
    fd: Option<Socket>,
}

pub struct RpcWake {
    pending: Mutex<bool>,
    changed: Condvar,
    #[cfg(unix)]
    reading: Mutex<Reading>,
    #[cfg(unix)]
    inner: Arc<WakeFd>,
    #[cfg(windows)]
    inner: Arc<WinWakePair>,
}
impl std::fmt::Debug for RpcWake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RpcWake")
    }
}
impl RpcWake {
    pub fn new() -> PalResult<Arc<Self>> {
        #[cfg(feature = "test-fakes")]
        super::test_hooks::creating_wake()?;
        Ok(Arc::new(Self {
            pending: Mutex::new(false),
            changed: Condvar::new(),
            #[cfg(unix)]
            reading: Mutex::default(),
            #[cfg(unix)]
            inner: WakeFd::new()?,
            #[cfg(windows)]
            inner: WinWakePair::new()?,
        }))
    }
    pub fn notify(&self) {
        self.inner.wake();
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.changed.notify_one();
        #[cfg(unix)]
        {
            let mut reading = self.reading.lock().unwrap_or_else(|e| e.into_inner());
            reading.notified = true;
            if let Some(fd) = reading.fd {
                // SAFETY: 讀取端要先取得這把鎖撤下登記才會返回，持鎖期間 fd 不會被關閉或重用。
                unsafe { libc::shutdown(fd, libc::SHUT_RD) };
            }
        }
    }
    /// 在 `read` 阻塞期間登記 `fd`，讓通知能喚醒它；不必先查詢可讀狀態。通知在登記前、登記後或 `recv`
    /// 途中送達都回 `Interrupted`：關閉讀取方向造成的 0 不是對端 EOF，不得讓呼叫端當成 EOF 處理殘行。
    /// 沒有登記時（請求處理中）通知不動 socket，對端仍可寫入。
    #[cfg(unix)]
    pub(super) fn blocking_read(
        &self,
        fd: Socket,
        read: impl FnOnce() -> std::io::Result<usize>,
    ) -> std::io::Result<usize> {
        {
            let mut reading = self.reading.lock().unwrap_or_else(|e| e.into_inner());
            if std::mem::take(&mut reading.notified) {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            reading.fd = Some(fd);
        }
        let result = read();
        let mut reading = self.reading.lock().unwrap_or_else(|e| e.into_inner());
        reading.fd = None;
        if matches!(result, Ok(0)) && std::mem::take(&mut reading.notified) {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
        result
    }
    /// 僅等通知或期限；供連線滿額與錯誤退避使用。
    pub fn wait(&self, timeout: Option<Duration>) -> PalResult<()> {
        // 退避不依賴可能失敗的 poll：即使 OS 回 ENOMEM／EBADF，也不會變成忙迴圈。
        let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "test-fakes")]
        let timeout = super::test_hooks::wait_timeout(timeout);
        #[cfg(feature = "test-fakes")]
        super::test_hooks::waiting(timeout);
        let mut pending = match timeout {
            Some(d) => {
                self.changed
                    .wait_timeout_while(pending, d, |v| !*v)
                    .unwrap_or_else(|e| e.into_inner())
                    .0
            }
            None => self
                .changed
                .wait_while(pending, |v| !*v)
                .unwrap_or_else(|e| e.into_inner()),
        };
        *pending = false;
        Ok(())
    }
    #[cfg(unix)]
    pub(super) fn readable(
        &self,
        sockets: &[Socket],
        timeout: Option<Duration>,
    ) -> PalResult<Option<usize>> {
        self.readable_with(sockets, timeout, |fds, ms| {
            // SAFETY: fds 為本次呼叫獨占的有效 pollfd 陣列。
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
            if rc < 0 {
                Err(std::io::Error::last_os_error())
            } else {
                Ok(rc)
            }
        })
    }
    #[cfg(unix)]
    fn readable_with(
        &self,
        sockets: &[Socket],
        timeout: Option<Duration>,
        mut poll: impl FnMut(&mut [libc::pollfd], i32) -> std::io::Result<i32>,
    ) -> PalResult<Option<usize>> {
        let start = Instant::now();
        let mut fds: Vec<_> = sockets
            .iter()
            .copied()
            .chain([self.inner.read_fd()])
            .map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        loop {
            for fd in &mut fds {
                fd.revents = 0;
            }
            let ms = timeout.map_or(-1, |d| super::timeout_ms(d.saturating_sub(start.elapsed())));
            #[cfg(feature = "test-fakes")]
            super::test_hooks::polling(ms);
            let rc = match poll(&mut fds, ms) {
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(crate::traits::posix_io_error(e)),
                Ok(rc) => rc,
            };
            if rc == 0 {
                return Ok(None);
            }
            if fds.iter().any(|fd| fd.revents & libc::POLLNVAL != 0) {
                return Err(crate::traits::PalError::from_errno(libc::EBADF));
            }
            if fds[sockets.len()].revents != 0 {
                self.inner.drain();
                return Ok(None);
            }
            if let Some(i) = fds[..sockets.len()].iter().position(|fd| fd.revents != 0) {
                return Ok(Some(i));
            }
        }
    }
    #[cfg(windows)]
    pub(super) fn readable(
        &self,
        sockets: &[Socket],
        timeout: Option<Duration>,
    ) -> PalResult<Option<usize>> {
        use windows_sys::Win32::Networking::WinSock::{
            POLLNVAL, POLLRDNORM, WSAENOTSOCK, WSAPOLLFD,
        };
        let mut fds: Vec<_> = sockets
            .iter()
            .copied()
            .chain([self.inner.read_socket()])
            .map(|fd| WSAPOLLFD {
                fd,
                events: POLLRDNORM,
                revents: 0,
            })
            .collect();
        if !poll_sockets(&mut fds, timeout)? {
            return Ok(None);
        }
        if fds.iter().any(|fd| fd.revents & POLLNVAL != 0) {
            return Err(crate::traits::windows_wsa_error(WSAENOTSOCK));
        }
        if fds[sockets.len()].revents != 0 {
            self.inner.drain();
            return Ok(None);
        }
        Ok(fds[..sockets.len()].iter().position(|fd| fd.revents != 0))
    }
}
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    /// R5：注入 EINTR 後重新進入無期限等待；無效描述元回錯，不能誤報可讀而忙轉。
    #[test]
    fn r5_interrupted_wait_reenters_poll_and_invalid_fd_fails() {
        let wake = RpcWake::new().unwrap();
        let mut calls = 0;
        let got = wake.readable_with(&[7], None, |fds, ms| {
            assert_eq!(ms, -1);
            calls += 1;
            if calls == 1 {
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            fds[0].revents = libc::POLLNVAL;
            Ok(1)
        });
        assert!(got.is_err());
        assert_eq!(calls, 2);
    }
    /// R3／R5：EINTR 不重設原期限，且仍交回 OS 等待（不做使用者空迴圈）。
    #[test]
    fn r3_r5_interrupted_deadline_is_not_restarted() {
        let wake = RpcWake::new().unwrap();
        let mut calls = 0;
        wake.readable_with(&[], Some(Duration::ZERO), |_, ms| {
            assert_eq!(ms, 0);
            calls += 1;
            if calls == 1 {
                Err(std::io::ErrorKind::Interrupted.into())
            } else {
                Ok(0)
            }
        })
        .unwrap();
        assert_eq!(calls, 2);
    }
}

#[cfg(all(test, unix))]
mod event_tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;
    const GUARD: Duration = Duration::from_secs(30);
    /// R1／R2：可讀、EOF 與停止通知都在 50 ms 內喚醒；注入進入 poll 的同步點覆蓋通知空窗。
    #[test]
    fn r1_r2_read_close_and_notify_wake_within_50ms() {
        for source in 0..3 {
            let wake = RpcWake::new().unwrap();
            let waiting = wake.clone();
            let (reader, mut peer) = UnixStream::pair().unwrap();
            let (tx, rx) = mpsc::channel();
            let (done, finished) = mpsc::channel();
            let j = std::thread::spawn(move || {
                let mut entered = Some(tx);
                let result = waiting.readable_with(&[reader.as_raw_fd()], None, |fds, ms| {
                    assert_eq!(ms, -1, "R1：沒有期限時必須無限等待");
                    if let Some(tx) = entered.take() {
                        tx.send(()).unwrap();
                    }
                    // SAFETY: 此閉包只轉送本次等待擁有的有效 pollfd 陣列。
                    let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, ms) };
                    if rc < 0 {
                        Err(std::io::Error::last_os_error())
                    } else {
                        Ok(rc)
                    }
                });
                done.send(result).unwrap();
            });
            rx.recv_timeout(GUARD).unwrap();
            let at = Instant::now();
            match source {
                0 => peer.write_all(b"x").unwrap(),
                1 => drop(peer),
                _ => wake.notify(),
            }
            let result = finished.recv_timeout(GUARD).unwrap().unwrap();
            assert!(
                at.elapsed() < Duration::from_millis(50),
                "事件 {source} 喚醒超時：{:?}",
                at.elapsed()
            );
            assert_eq!(result, if source == 2 { None } else { Some(0) });
            j.join().unwrap();
        }
    }
    /// D7／P4：登記之後、進入 `recv` 之前送達的通知不遺失，也不冒充對端 EOF；讀取返回後 fd 已撤下，
    /// 之後的通知不得再關閉它。
    #[test]
    fn p4_notification_between_registration_and_recv_interrupts_the_read() {
        let recv = |fd: Socket, buf: &mut [u8]| {
            // SAFETY: fd 由測試持有的 socket 提供，buf 在呼叫期間獨占且有效。
            let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), 0) };
            if n < 0 { Err(std::io::Error::last_os_error()) } else { Ok(n as usize) }
        };
        let wake = RpcWake::new().unwrap();
        let (reader, _peer) = UnixStream::pair().unwrap();
        let fd = reader.as_raw_fd();
        let got = wake.blocking_read(fd, || {
            wake.notify();
            recv(fd, &mut [0; 8])
        });
        assert_eq!(got.unwrap_err().kind(), std::io::ErrorKind::Interrupted);

        let wake = RpcWake::new().unwrap();
        let (reader, mut peer) = UnixStream::pair().unwrap();
        let fd = reader.as_raw_fd();
        peer.write_all(b"a").unwrap();
        assert_eq!(wake.blocking_read(fd, || recv(fd, &mut [0; 8])).unwrap(), 1);
        wake.notify();
        peer.write_all(b"b").unwrap();
        assert_eq!(recv(fd, &mut [0; 8]).unwrap(), 1);
    }
    /// R2：在登記 OS 等待之前已到達的停止通知不可遺失；容量／退避亦維持通知黏著性。
    #[test]
    fn r2_notification_before_registration_is_retained() {
        let wake = RpcWake::new().unwrap();
        wake.notify();
        let start = Instant::now();
        assert_eq!(wake.readable(&[], None).unwrap(), None);
        wake.wait(None).unwrap();
        assert!(start.elapsed() < Duration::from_millis(50));
    }
}
