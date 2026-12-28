//! Windows RPC listener（P5-T17）：只綁 loopback TCP（對應 `sw_core/rpc_win.py::TcpRpcServer`）。
//!
//! AF_UNIX endpoint 一律回 `Unsupported`（Windows daemon RPC plane 只走 TCP loopback，#84 PORT-4）。
//! 0.5.3 S3（落地 `LOCAL-WINDOWS-TODO`）：accepted `TcpStream` 維持非阻塞並以 [`WinRpcServerStream`] 封裝，
//! 讀取與寫入皆透過 `WSAPoll` 短輪詢，完全不設定 Winsock `SO_SNDTIMEO`／`SO_RCVTIMEO`，既消除 F102 的
//! Winsock 逾時後 socket 狀態未定義風險，又讓 `framing::write_line_with` 每 100 ms 醒來檢查停止總期限，
//! 且無停止要求時慢讀大回應永不截斷（S4）。

use crate::traits::{
    EndpointSpec, ListenOptions, PalError, PalErrorKind, PalResult, RpcListener, RpcServerStream,
    windows_wsa_error,
};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::os::windows::io::AsRawSocket;
use std::time::{Duration, Instant};
use windows_sys::Win32::Networking::WinSock::{
    POLLERR, POLLHUP, POLLNVAL, POLLRDNORM, POLLWRNORM, SOCKET, SOCKET_ERROR, SOL_SOCKET, SO_ERROR,
    WSAEINTR, WSAGetLastError, WSAPOLLFD, WSAPoll, getsockopt,
};

use super::{NonBlockingWrite, check_loopback_host, timeout_ms, write_once_then_hand_back};

pub(super) fn bind(ep: &EndpointSpec, _opts: &ListenOptions) -> PalResult<Box<dyn RpcListener>> {
    let EndpointSpec::Tcp { host, port } = ep else {
        return Err(PalError::plain(
            PalErrorKind::Unsupported,
            "AF_UNIX is unavailable",
        ));
    };
    check_loopback_host(host)?;
    let addresses: Vec<_> = (host.as_str(), *port)
        .to_socket_addrs()
        .map_err(map_std_io_error)?
        .collect();
    if addresses.is_empty() {
        return Err(PalError::plain(
            PalErrorKind::NotFound,
            format!("no address for {host}"),
        ));
    }
    // asyncio `start_server` 對每個解析位址各綁一個 socket；Windows 不設 SO_REUSEADDR（與 asyncio 預設相同）。
    let mut listeners = Vec::with_capacity(addresses.len());
    for address in addresses {
        let listener = TcpListener::bind(address).map_err(map_std_io_error)?;
        listener.set_nonblocking(true).map_err(map_std_io_error)?;
        listeners.push(listener);
    }
    Ok(Box::new(WinTcpRpcListener { listeners }))
}

fn map_std_io_error(error: std::io::Error) -> PalError {
    error
        .raw_os_error()
        .map(windows_wsa_error)
        .unwrap_or_else(|| PalError::plain(PalErrorKind::Io, error.to_string()))
}

struct WinTcpRpcListener {
    listeners: Vec<TcpListener>,
}

fn poll_readable(sockets: &[SOCKET], timeout: Duration) -> PalResult<Option<usize>> {
    let deadline = Instant::now() + timeout;
    let mut fds: Vec<WSAPOLLFD> = sockets
        .iter()
        .map(|&fd| WSAPOLLFD {
            fd,
            events: POLLRDNORM,
            revents: 0,
        })
        .collect();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        for f in &mut fds {
            f.revents = 0;
        }
        // SAFETY: fds 為有效的 WSAPOLLFD 陣列，長度與傳入一致。
        let n = unsafe { WSAPoll(fds.as_mut_ptr(), fds.len() as u32, timeout_ms(remaining)) };
        if n == SOCKET_ERROR {
            // SAFETY: 讀取目前執行緒最近一次 Winsock 錯誤。
            let code = unsafe { WSAGetLastError() };
            if code == WSAEINTR {
                continue;
            }
            return Err(windows_wsa_error(code));
        }
        if n == 0 {
            return Ok(None);
        }
        return Ok(fds.iter().position(|f| f.revents != 0));
    }
}

/// 計算 `WSAPoll` 的毫秒逾時值：`None` 為 `-1`（無期限）；`Some(deadline)` 剩餘非零時向上取整至少 1 ms。
fn poll_remaining_ms(deadline: Option<Instant>, now: Instant) -> i32 {
    deadline.map_or(-1, |limit| {
        let remaining = limit.saturating_duration_since(now);
        if remaining.is_zero() {
            0
        } else {
            remaining
                .as_millis()
                .saturating_add(u128::from(remaining.subsec_nanos() % 1_000_000 != 0))
                .min(i32::MAX as u128) as i32
        }
    })
}

/// 以 `WSAPoll` 等待單一 socket 事件；回 `Ok(None)` 表示逾時、`Ok(Some(revents))` 表示就緒或異常。
fn poll_single_socket(socket: SOCKET, events: i16, deadline: Option<Instant>) -> io::Result<Option<i16>> {
    loop {
        let now = Instant::now();
        let wait_ms = poll_remaining_ms(deadline, now);
        let mut pfd = WSAPOLLFD {
            fd: socket,
            events,
            revents: 0,
        };
        // SAFETY: pfd 指向單一有效 WSAPOLLFD，socket 為本連線持有的 Winsock 控制代碼。
        let n = unsafe { WSAPoll(&mut pfd, 1, wait_ms) };
        if n > 0 {
            return Ok(Some(pfd.revents));
        }
        if n == 0 {
            if deadline.is_none_or(|limit| Instant::now() >= limit) {
                return Ok(None);
            }
            continue;
        }
        // SAFETY: 讀取目前執行緒最近一次 Winsock 錯誤。
        let code = unsafe { WSAGetLastError() };
        if code == WSAEINTR {
            continue;
        }
        return Err(io::Error::from_raw_os_error(code));
    }
}

fn socket_so_error(socket: SOCKET) -> Option<i32> {
    let mut error = 0i32;
    let mut length = std::mem::size_of::<i32>() as i32;
    // SAFETY: error 與 length 為可寫輸出欄位，socket 仍由本連線持有。
    let status = unsafe {
        getsockopt(
            socket,
            SOL_SOCKET,
            SO_ERROR,
            (&mut error as *mut i32).cast(),
            &mut length,
        )
    };
    if status != SOCKET_ERROR && error != 0 {
        Some(error)
    } else {
        None
    }
}

/// Windows 伺服端非阻塞 RPC TCP 連線：以 `WSAPoll` 實作可中斷的短輪詢讀寫，不設定 `SO_SNDTIMEO`。
struct WinRpcServerStream {
    stream: TcpStream,
    read_timeout: Option<Duration>,
    read_shutdown: bool,
}

impl Read for WinRpcServerStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.read_shutdown {
            return Ok(0);
        }
        let deadline = self
            .read_timeout
            .and_then(|timeout| Instant::now().checked_add(timeout));
        let socket = self.stream.as_raw_socket() as SOCKET;
        loop {
            match self.stream.read(buf) {
                Ok(n) => return Ok(n),
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    if deadline.is_some_and(|limit| Instant::now() >= limit) {
                        return Err(io::Error::from(ErrorKind::TimedOut));
                    }
                    let Some(revents) = poll_single_socket(socket, POLLRDNORM, deadline)? else {
                        return Err(io::Error::from(ErrorKind::TimedOut));
                    };
                    if revents & POLLNVAL != 0 {
                        return Err(io::Error::from(ErrorKind::InvalidInput));
                    }
                    if revents & POLLERR != 0 && revents & (POLLRDNORM | POLLHUP) == 0 {
                        return Err(match socket_so_error(socket) {
                            Some(code) => io::Error::from_raw_os_error(code),
                            None => io::Error::from(ErrorKind::ConnectionReset),
                        });
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }
}

impl NonBlockingWrite for WinRpcServerStream {
    fn try_send(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.write(buf)
    }

    fn wait_writable(&mut self, timeout: Duration) -> io::Result<bool> {
        let socket = self.stream.as_raw_socket() as SOCKET;
        let deadline = Instant::now().checked_add(timeout);
        let Some(revents) = poll_single_socket(socket, POLLWRNORM, deadline)? else {
            return Ok(false);
        };
        if revents & POLLNVAL != 0 {
            return Err(io::Error::from(ErrorKind::InvalidInput));
        }
        if revents & (POLLERR | POLLHUP) != 0 {
            // 對端已斷或 socket 出錯：直接回報錯誤，避免 WouldBlock 與立即返回的 poll 形成忙迴圈。
            return Err(match socket_so_error(socket) {
                Some(code) => io::Error::from_raw_os_error(code),
                None => io::Error::from(ErrorKind::BrokenPipe),
            });
        }
        Ok(true)
    }
}

impl Write for WinRpcServerStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // 快路徑直接非阻塞寫入（緩衝有空位時零額外 WSAPoll，S4 吞吐不劣化）；緩衝已滿則短輪詢後
        // 一律以 WouldBlock 交回 framing 重查停止期限（流程與理由見 `write_once_then_hand_back`）。
        // 不設 SO_SNDTIMEO，socket 完好無損。
        write_once_then_hand_back(self, buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

impl RpcServerStream for WinRpcServerStream {
    fn read_with_wake(&mut self, buf: &mut [u8], wake: &super::RpcWake) -> io::Result<usize> {
        if self.read_shutdown || buf.is_empty() { return Ok(0); }
        let socket = self.stream.as_raw_socket() as SOCKET;
        if wake.readable(&[socket], self.read_timeout)
            .map_err(|e| io::Error::other(e.py_message))?.is_none() {
            return Err(ErrorKind::Interrupted.into());
        }
        // 不呼叫內含另一層等待的 Read::read；失去可讀性時交回 framing 重新等通知。
        self.stream.read(buf)
    }
    fn shutdown_read(&mut self) -> PalResult<()> {
        self.stream
            .shutdown(Shutdown::Read)
            .map_err(map_std_io_error)?;
        self.read_shutdown = true;
        Ok(())
    }

    fn set_read_timeout(&mut self, duration: Option<Duration>) -> PalResult<()> {
        if duration == Some(Duration::ZERO) {
            return Err(PalError::plain(
                PalErrorKind::InvalidInput,
                "cannot set a 0 duration timeout",
            ));
        }
        self.read_timeout = duration;
        Ok(())
    }
}

impl RpcListener for WinTcpRpcListener {
    fn bound_endpoint(&self) -> Option<EndpointSpec> {
        let addr = self.listeners.first()?.local_addr().ok()?;
        Some(EndpointSpec::Tcp { host: addr.ip().to_string(), port: addr.port() })
    }
    fn wait_ready(&mut self, wake: &super::RpcWake) -> PalResult<bool> {
        let sockets = self.listeners.iter().map(|l| l.as_raw_socket() as SOCKET).collect::<Vec<_>>();
        Ok(wake.readable(&sockets, None)?.is_some())
    }
    fn accept_ready(&mut self, _wake: &super::RpcWake) -> PalResult<Option<Box<dyn RpcServerStream>>> {
        self.accept(Duration::ZERO)
    }
    fn accept_with_wake(&mut self, wake: &super::RpcWake) -> PalResult<Option<Box<dyn RpcServerStream>>> {
        if !self.wait_ready(wake)? { return Ok(None); }
        self.accept_ready(wake)
    }
    fn accept(&mut self, timeout: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>> {
        let sockets: Vec<SOCKET> = self
            .listeners
            .iter()
            .map(|l| l.as_raw_socket() as SOCKET)
            .collect();
        let Some(index) = poll_readable(&sockets, timeout)? else {
            return Ok(None);
        };
        match self.listeners[index].accept() {
            Ok((stream, _)) => {
                // 明確維持非阻塞模式並以 WinRpcServerStream 的 WSAPoll 處理讀寫逾時，不設定 SO_SNDTIMEO。
                stream.set_nonblocking(true).map_err(map_std_io_error)?;
                Ok(Some(Box::new(WinRpcServerStream {
                    stream,
                    read_timeout: None,
                    read_shutdown: false,
                })))
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::Interrupted
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::ConnectionReset
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(map_std_io_error(error)),
        }
    }

    fn close(self: Box<Self>) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_rpc_server_stream_write_returns_would_block_after_short_poll_when_peer_stalls() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let _peer = TcpStream::connect(addr).expect("connect loopback");
        let (stream, _) = listener.accept().expect("accept");
        stream.set_nonblocking(true).expect("set_nonblocking");
        let mut server = WinRpcServerStream {
            stream,
            read_timeout: None,
            read_shutdown: false,
        };
        assert!(server.set_read_timeout(Some(Duration::ZERO)).is_err());

        // 灌滿核心緩衝直到非阻塞寫入進入 WSAPoll 短輪詢並回傳 WouldBlock（絕不回 TimedOut）。
        // 「一定是等滿 100 ms 才返回」由 sw-pal::rpc_transport 的替身測試（等待逾時案例）負責；
        // 這裡只在真 TCP 上確認緩衝滿時回 WouldBlock、且耗時有上界，不把任何 WouldBlock 當成等滿 50 ms。
        let chunk = vec![b'x'; 64 * 1024];
        let mut saw_would_block = false;
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            let t0 = Instant::now();
            match server.write(&chunk) {
                Ok(n) if n > 0 => continue,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    let took = t0.elapsed();
                    assert!(
                        took < Duration::from_secs(1),
                        "Windows 非阻塞短輪詢不得無界等待，實測 {took:?}"
                    );
                    saw_would_block = true;
                    break;
                }
                other => panic!("對端未讀時預期 WouldBlock，實際 {other:?}"),
            }
        }
        assert!(saw_would_block, "應在填滿緩衝後觀測到短輪詢 WouldBlock");
    }

    #[test]
    fn win_rpc_server_stream_write_hands_back_would_block_even_when_socket_becomes_writable() {
        // V053-04c1eff-1：等待可寫醒來後不得在 PAL 內再送一次，必須回 WouldBlock 讓 framing 重查停止期限。
        // 真 TCP 整合測試：「恰好只送一次、是因可寫而返回」由 `rpc_transport` 的替身測試精確證明
        // （V053-f6e4bdf-1）；這裡只保留真 socket 整合：對端排空使 socket 變可寫時，write 仍回 WouldBlock、不回 Ok。
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let mut peer = TcpStream::connect(addr).expect("connect loopback");
        let (stream, _) = listener.accept().expect("accept");
        stream.set_nonblocking(true).expect("set_nonblocking");
        let mut server = WinRpcServerStream {
            stream,
            read_timeout: None,
            read_shutdown: false,
        };
        let chunk = vec![b'x'; 64 * 1024];
        let started = Instant::now();
        loop {
            match server.stream.write(&chunk) {
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) => panic!("填滿緩衝時不應失敗：{error}"),
            }
            assert!(started.elapsed() < Duration::from_secs(10), "無法填滿核心傳送緩衝");
        }
        // 對端在 50 ms 後開始排空（晚於快路徑、早於 100 ms 輪詢到期），使輪詢期間 socket 變成可寫。
        let drainer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            let mut sink = vec![0u8; 256 * 1024];
            peer.set_read_timeout(Some(Duration::from_millis(300))).expect("peer timeout");
            while peer.read(&mut sink).is_ok_and(|n| n > 0) {}
        });
        let result = server.write(b"MARK");
        let kind = result.as_ref().err().map(io::Error::kind);
        drainer.join().expect("drainer");
        assert_eq!(
            kind,
            Some(ErrorKind::WouldBlock),
            "可寫後也必須回 WouldBlock、不得 Ok（實際 {result:?}）"
        );
    }

    #[test]
    fn win_rpc_server_stream_shutdown_read_returns_eof_immediately() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let _peer = TcpStream::connect(addr).expect("connect loopback");
        let (stream, _) = listener.accept().expect("accept");
        stream.set_nonblocking(true).expect("set_nonblocking");
        let mut server = WinRpcServerStream {
            stream,
            read_timeout: Some(Duration::from_secs(5)),
            read_shutdown: false,
        };
        server.shutdown_read().expect("shutdown_read");
        let mut buf = [0u8; 8];
        let t0 = Instant::now();
        assert_eq!(server.read(&mut buf).expect("EOF"), 0);
        assert!(t0.elapsed() < Duration::from_millis(200));

        // 核對 poll_remaining_ms 無期限與到期邊界。
        let now = Instant::now();
        assert_eq!(poll_remaining_ms(None, now), -1);
        assert_eq!(poll_remaining_ms(Some(now), now), 0);
        assert_eq!(poll_remaining_ms(Some(now + Duration::from_micros(1)), now), 1);
    }
}

#[cfg(feature = "test-fakes")]
pub(super) fn from_bound_tcp(listener: TcpListener) -> PalResult<Box<dyn RpcListener>> {
    listener.set_nonblocking(true).map_err(map_std_io_error)?;
    Ok(Box::new(WinTcpRpcListener { listeners: vec![listener] }))
}

#[cfg(test)]
mod coverage_v053 {
    use super::*;

    fn pair() -> (WinRpcServerStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let peer =
            TcpStream::connect_timeout(&listener.local_addr().unwrap(), Duration::from_secs(120))
                .unwrap();
        let (stream, _) = listener.accept().unwrap();
        stream.set_nonblocking(true).unwrap();
        (
            WinRpcServerStream {
                stream,
                read_timeout: Some(Duration::ZERO),
                read_shutdown: false,
            },
            peer,
        )
    }

    #[test]
    fn idle_poll_timeout_socket_errors_and_plain_errors_keep_their_results() {
        let (server, _peer) = pair();
        let socket = server.stream.as_raw_socket() as SOCKET;
        assert_eq!(socket_so_error(socket), None);
        assert_eq!(
            socket_so_error(windows_sys::Win32::Networking::WinSock::INVALID_SOCKET),
            None
        );
        assert_eq!(
            poll_single_socket(socket, POLLRDNORM, Some(Instant::now())).unwrap(),
            None
        );
        assert_eq!(poll_readable(&[socket], Duration::ZERO).unwrap(), None);
        let error = map_std_io_error(io::Error::from_raw_os_error(10061));
        assert_eq!(error.winerror, Some(10061));
        assert_eq!(error.os_code, Some(10061));
        assert!(!error.strerror.is_empty());
        let error = map_std_io_error(io::Error::other("本測試的自訂錯誤"));
        assert_eq!(error.kind, PalErrorKind::Io);
        assert_eq!(error.winerror, None);
        assert_eq!(error.py_message, "本測試的自訂錯誤");
        let opts = ListenOptions {
            mode: 0o600,
            group: None,
            ensure_dir_mode: None,
        };
        let error = bind(&EndpointSpec::Unix("unused.sock".into()), &opts)
            .err()
            .unwrap();
        assert_eq!(error.kind, PalErrorKind::Unsupported);
        assert_eq!(error.py_message, "AF_UNIX is unavailable");
    }

    #[test]
    fn nonblocking_read_deadline_data_and_eof_are_distinct() {
        let (mut server, mut peer) = pair();
        let mut buffer = [0; 8];
        assert_eq!(server.read(&mut []).unwrap(), 0);
        assert_eq!(
            server.read(&mut buffer).unwrap_err().kind(),
            ErrorKind::TimedOut
        );
        server
            .set_read_timeout(Some(Duration::from_secs(120)))
            .unwrap();
        peer.write_all(b"data").unwrap();
        server.read_exact(&mut buffer[..4]).unwrap();
        assert_eq!(&buffer[..4], b"data");
        assert!(server.wait_writable(Duration::from_secs(120)).unwrap());
        server.write_all(b"reply").unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(120)))
            .unwrap();
        peer.read_exact(&mut buffer[..5]).unwrap();
        assert_eq!(&buffer[..5], b"reply");
        peer.shutdown(Shutdown::Write).unwrap();
        assert_eq!(server.read(&mut buffer).unwrap(), 0);
        server.shutdown_read().unwrap();
        assert_eq!(server.read(&mut buffer).unwrap(), 0);
    }
}
