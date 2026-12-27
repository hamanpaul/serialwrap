//! C5 第二段：R1～R5。同步只用通道事件；30 秒僅為失敗保護。
#![cfg(feature = "test-fakes")]
use std::io::{self, Read, Write};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use sw_daemon::framing::{serve_connection, ConnStop, RpcHandler, RpcServer, RpcStopAccept};
use sw_pal::fakes::mem_stream::MemStream;
use sw_pal::traits::{PalError, PalResult, RpcListener, RpcServerStream};
use sw_proto::pyjson::{PyDict, PyValue};
const GUARD: Duration = Duration::from_secs(30);
struct Echo;
impl RpcHandler for Echo {
    fn call(&self, _: &str, _: &PyDict) -> Result<PyDict, sw_proto::pycompat::PyErr> {
        let mut d = PyDict::new();
        d.insert("ok", PyValue::Bool(true));
        Ok(d)
    }
    fn request_stop(&self) {}
}
struct AuditStream {
    tx: mpsc::Sender<Option<Duration>>,
}
impl Read for AuditStream {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Ok(0)
    }
}
impl Write for AuditStream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl RpcServerStream for AuditStream {
    fn shutdown_read(&mut self) -> PalResult<()> {
        Ok(())
    }
    fn set_read_timeout(&mut self, d: Option<Duration>) -> PalResult<()> {
        self.tx.send(d).unwrap();
        Ok(())
    }
}
struct AuditListener {
    stream: Option<Box<dyn RpcServerStream>>,
    tx: mpsc::Sender<Duration>,
    release: mpsc::Receiver<()>,
}
impl RpcListener for AuditListener {
    fn accept_with_wake(
        &mut self,
        _: &sw_pal::rpc_transport::RpcWake,
    ) -> PalResult<Option<Box<dyn RpcServerStream>>> {
        self.accept(Duration::MAX)
    }
    fn accept(&mut self, d: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>> {
        if let Some(s) = self.stream.take() {
            return Ok(Some(s));
        }
        self.tx.send(d).unwrap();
        self.release.recv_timeout(GUARD).unwrap();
        Ok(None)
    }
    fn close(self: Box<Self>) {}
}
/// R1／R4：共用 framing 不再要求定時 accept 或 100 ms 讀取喚醒。
#[test]
fn r1_r4_no_periodic_accept_or_read_timeout() {
    let (tx, rx) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let (stx, srx) = mpsc::channel();
    let stop_accept = RpcStopAccept::new();
    let server = RpcServer::start_with_stop_accept(
        Box::new(AuditListener {
            stream: Some(Box::new(AuditStream { tx: stx })),
            tx,
            release: gate,
        }),
        Arc::new(Echo),
        stop_accept.clone(),
    );
    let read_timeout = srx.recv_timeout(GUARD).unwrap();
    let accept_timeout = rx.recv_timeout(GUARD).unwrap();
    // 先解鎖並停止，紅燈亦不留下測試 thread。
    stop_accept.request();
    let j = std::thread::spawn(move || server.stop(GUARD));
    release.send(()).unwrap();
    assert!(j.join().unwrap());
    assert_eq!(
        read_timeout, None,
        "R1／R4：閒置連線不能靠 100 ms 讀逾時醒來"
    );
    assert_eq!(accept_timeout, Duration::MAX, "R1／R4：accept 必須等事件");
}
struct BlockHandler {
    entered: mpsc::Sender<()>,
    release: std::sync::Mutex<mpsc::Receiver<()>>,
}
impl RpcHandler for BlockHandler {
    fn call(&self, _: &str, _: &PyDict) -> Result<PyDict, sw_proto::pycompat::PyErr> {
        self.entered.send(()).unwrap();
        self.release.lock().unwrap().recv_timeout(GUARD).unwrap();
        Echo.call("", &PyDict::new())
    }
    fn request_stop(&self) {}
}
/// R2：停止時已在 handler 的請求仍寫回；下一筆 pipeline 不再分派。
#[test]
fn r2_stop_preserves_inflight_reply() {
    let (mut peer, stream) = MemStream::pair();
    let (tx, entered) = mpsc::channel();
    let (release, rx) = mpsc::channel();
    let h = BlockHandler {
        entered: tx,
        release: std::sync::Mutex::new(rx),
    };
    let stop = Arc::new(ConnStop::new());
    let s = stop.clone();
    let j = std::thread::spawn(move || serve_connection(Box::new(stream), &h, &s));
    peer.write_all(b"{\"id\":1,\"method\":\"a\"}\n{\"id\":2,\"method\":\"b\"}\n")
        .unwrap();
    entered.recv_timeout(GUARD).unwrap();
    stop.request();
    release.send(()).unwrap();
    let mut out = [0; 128];
    let n = peer.read(&mut out).unwrap();
    assert_eq!(&out[..n], b"{\"id\":1,\"ok\":true}\n");
    j.join().unwrap();
}
/// R3：半行讀到 EOF 仍回覆；Interrupted 不丟掉已讀的內容；reset 只關線。
#[test]
fn r3_r5_partial_eof_interrupted_and_reset() {
    struct Script {
        calls: usize,
        reset: bool,
        out: mpsc::Sender<Vec<u8>>,
    }
    impl Read for Script {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            match self.calls {
                1 => {
                    let p = b"{\"id\":3,\"method\":\"a\"}";
                    b[..p.len()].copy_from_slice(p);
                    Ok(p.len())
                }
                2 => Err(io::ErrorKind::Interrupted.into()),
                _ if self.reset => Err(io::ErrorKind::ConnectionReset.into()),
                _ => Ok(0),
            }
        }
    }
    impl Write for Script {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.out.send(b.to_vec()).unwrap();
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    impl RpcServerStream for Script {
        fn shutdown_read(&mut self) -> PalResult<()> {
            Ok(())
        }
        fn set_read_timeout(&mut self, _: Option<Duration>) -> PalResult<()> {
            Ok(())
        }
    }
    for reset in [false, true] {
        let (tx, rx) = mpsc::channel();
        serve_connection(
            Box::new(Script {
                calls: 0,
                reset,
                out: tx,
            }),
            &Echo,
            &ConnStop::new(),
        );
        let got: Vec<_> = rx.try_iter().collect();
        assert_eq!(
            got,
            if reset {
                vec![]
            } else {
                vec![b"{\"id\":3,\"ok\":true}\n".to_vec()]
            }
        );
    }
}
/// R5：注入描述元耗盡後重試必須有退避，不能在可讀 listener 上忙轉。
#[test]
fn r5_accept_resource_error_backs_off() {
    struct Fail {
        tx: mpsc::Sender<Instant>,
        stop: RpcStopAccept,
        calls: usize,
    }
    impl RpcListener for Fail {
        fn accept(&mut self, _: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>> {
            self.calls += 1;
            self.tx.send(Instant::now()).unwrap();
            if self.calls == 2 {
                self.stop.request();
            }
            // 不等觀測者放行，排除觀測者延遲混入退避時長的假綠。
            Err(PalError::from_errno(24))
        }
        fn close(self: Box<Self>) {}
    }
    let (tx, rx) = mpsc::channel();
    let stop_accept = RpcStopAccept::new();
    let server = RpcServer::start_with_stop_accept(
        Box::new(Fail { tx, stop: stop_accept.clone(), calls: 0 }),
        Arc::new(Echo),
        stop_accept,
    );
    let a = rx.recv_timeout(GUARD).unwrap();
    let b = rx.recv_timeout(GUARD).unwrap();
    assert!(server.stop(GUARD));
    assert!(b.duration_since(a) >= Duration::from_millis(50));
}

// 真 TCP 後端的觀測包裝：通知「準備進入 OS 等待」，不以 sleep 猜測 thread 進度。
struct NativeListener {
    inner: Box<dyn RpcListener>,
    entered: mpsc::Sender<()>,
}
struct NativeStream {
    inner: Box<dyn RpcServerStream>,
    entered: mpsc::Sender<()>,
}
impl Read for NativeStream {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        self.inner.read(b)
    }
}
impl Write for NativeStream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.inner.write(b)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
impl RpcServerStream for NativeStream {
    fn read_with_wake(
        &mut self,
        b: &mut [u8],
        wake: &sw_pal::rpc_transport::RpcWake,
    ) -> io::Result<usize> {
        self.entered.send(()).unwrap();
        self.inner.read_with_wake(b, wake)
    }
    fn shutdown_read(&mut self) -> PalResult<()> {
        self.inner.shutdown_read()
    }
    fn set_read_timeout(&mut self, d: Option<Duration>) -> PalResult<()> {
        self.inner.set_read_timeout(d)
    }
}
impl RpcListener for NativeListener {
    fn accept(&mut self, d: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>> {
        self.inner.accept(d)
    }
    fn accept_with_wake(
        &mut self,
        wake: &sw_pal::rpc_transport::RpcWake,
    ) -> PalResult<Option<Box<dyn RpcServerStream>>> {
        self.entered.send(()).unwrap();
        Ok(self.inner.accept_with_wake(wake)?.map(|inner| {
            Box::new(NativeStream {
                inner,
                entered: self.entered.clone(),
            }) as Box<dyn RpcServerStream>
        }))
    }
    fn close(self: Box<Self>) {
        self.inner.close();
    }
}
fn native_server() -> (RpcServer, u16, mpsc::Receiver<()>) {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    let listener = sw_pal::rpc_transport::from_bound_tcp_for_test(probe).unwrap();
    let (tx, rx) = mpsc::channel();
    let server = RpcServer::start(
        Box::new(NativeListener {
            inner: listener,
            entered: tx,
        }),
        Arc::new(Echo),
    );
    (server, port, rx)
}
/// R1／R2／R4：accept、保持連線、半行讀取都由停止事件喚醒，通知先於 poll 也不遺失。
#[test]
fn r1_r2_r4_native_stop_wakes_accept_and_four_connections_within_50ms() {
    for partial in [false, true] {
        let (server, port, entered) = native_server();
        entered.recv_timeout(GUARD).unwrap();
        let mut peers = Vec::new();
        for _ in 0..4 {
            let mut peer = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            peer.set_read_timeout(Some(GUARD)).unwrap();
            peer.write_all(b"{\"id\":1,\"method\":\"a\"}\n").unwrap();
            let mut out = [0; 19];
            peer.read_exact(&mut out).unwrap();
            assert_eq!(&out, b"{\"id\":1,\"ok\":true}\n");
            if partial {
                peer.write_all(b"{\"method\":").unwrap();
            }
            peers.push(peer);
        }
        let started = Instant::now();
        assert!(server.stop(GUARD));
        assert!(
            started.elapsed() < Duration::from_millis(50),
            "停止應在 50 ms 內喚醒：{:?}",
            started.elapsed()
        );
        for mut peer in peers {
            let mut out = Vec::new();
            peer.read_to_end(&mut out).unwrap();
            assert!(out.is_empty());
        }
    }
}
/// R2：沒有任何連線時仍須立即取消無限期 accept。
#[test]
fn r2_native_empty_accept_stop_within_50ms() {
    let (server, _, entered) = native_server();
    entered.recv_timeout(GUARD).unwrap();
    let started = Instant::now();
    assert!(server.stop(GUARD));
    assert!(started.elapsed() < Duration::from_millis(50));
}
/// R5：描述元錯誤的退避收到停止通知即結束，不必等滿 50 ms。
#[test]
fn r5_stop_interrupts_resource_error_backoff() {
    struct Fail(mpsc::Sender<()>);
    impl RpcListener for Fail {
        fn accept(&mut self, _: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>> {
            sw_pal::rpc_transport::test_hooks::freeze_wait_deadlines();
            let tx = self.0.clone();
            sw_pal::rpc_transport::test_hooks::observe_wait(Some(Box::new(move |timeout| {
                assert!(timeout.is_some_and(|d| d > GUARD), "R5：必須保留有限時分支，OS 期限須超過 guard");
                tx.send(()).unwrap();
            })));
            Err(PalError::from_errno(24))
        }
        fn close(self: Box<Self>) {}
    }
    let (tx, rx) = mpsc::channel();
    let server = RpcServer::start(Box::new(Fail(tx)), Arc::new(Echo));
    // pending 鎖內的事件證明退避已登記；stop 通知不能從檢查與等待間漏掉。
    rx.recv_timeout(GUARD).unwrap();
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        let started = Instant::now();
        let stopped = server.stop(GUARD);
        let _ = done.send((stopped, started.elapsed()));
    });
    let (stopped, elapsed) = finished.recv_timeout(GUARD).expect("R5：停止通知沒有解除凍結的退避");
    assert!(stopped);
    assert!(elapsed < Duration::from_millis(50));
}

/// R2／R5（V053-43a1987-1）：accept 成功後通知配置耗盡，已收請求仍須回覆。
#[test]
fn r2_r5_wake_exhaustion_does_not_discard_accepted_request() {
    struct LastSlot(Option<Box<dyn RpcServerStream>>);
    impl RpcListener for LastSlot {
        fn accept(&mut self, _: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>> {
            unreachable!("本替身必須使用通知等待")
        }
        fn accept_with_wake(&mut self, wake: &sw_pal::rpc_transport::RpcWake) -> PalResult<Option<Box<dyn RpcServerStream>>> {
            if let Some(stream) = self.0.take() {
                // 精確注入 accept 用掉最後描述元後的 eventfd EMFILE。
                sw_pal::rpc_transport::test_hooks::fail_next_wake();
                Ok(Some(stream))
            } else {
                wake.wait(None)?;
                Ok(None)
            }
        }
        fn close(self: Box<Self>) {}
    }
    let (mut peer, stream) = MemStream::pair();
    peer.write_all(b"{\"id\":1,\"method\":\"health.ping\"}\n").unwrap();
    peer.set_read_timeout(Some(GUARD)).unwrap();
    let server = RpcServer::start(Box::new(LastSlot(Some(Box::new(stream)))), Arc::new(Echo));
    let mut reply = [0; 19];
    let got = peer.read_exact(&mut reply);
    assert!(server.stop(GUARD));
    got.expect("R2：不能因 accept 後的通知配置失敗而丟棄請求");
    assert_eq!(&reply, b"{\"id\":1,\"ok\":true}\n");
}
/// R2／R4（V053-43a1987-3）：裸 Windows stream 必須使用有界讀取相容路徑。
/// 本輪禁止 Windows 程式；原始碼守衛另由 Windows 原生雙讀者案例承接。
#[test]
fn r2_r4_raw_windows_stream_keeps_bounded_compatibility_read() {
    let source = include_str!("../../sw-pal/src/rpc_transport/windows.rs");
    let implementation = source.split("impl RpcServerStream for std::net::TcpStream {").nth(1).unwrap()
        .split("fn shutdown_read").next().unwrap();
    assert!(!implementation.contains("fn read_with_wake"),
        "裸阻塞 TcpStream 不可在 WSAPoll 後進入無期限 read；須繼承 100 ms 相容路徑");
}

#[cfg(all(test, unix))]
mod posix_j7 {
use super::*;
/// J7：限制只套在隔離子程序；空 backlog 不得占掉最後的 WAL 讀取描述元。
#[test]
fn j7_idle_accept_preserves_last_fd_for_existing_wal_reader() {
    const CHILD: &str = "SW_J7_FD_CHILD";
    if std::env::var_os(CHILD).is_none() {
        for spare in ["1", "0"] {
            // 收下輸出：子程序的「test result」混進主輸出會讓 CI 的執行核對當成重複執行。
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "posix_j7::j7_idle_accept_preserves_last_fd_for_existing_wal_reader", "--nocapture"])
                .env(CHILD, spare).output().unwrap();
            assert!(output.status.success(), "J7：受限描述元子程序失敗，剩餘空位 {spare}\n{}\n{}",
                String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        }
        return;
    }
    use sw_pal::test_support::idle::UnixStream;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let spare = std::env::var(CHILD).unwrap() == "1";
    struct WalReader(std::path::PathBuf);
    impl RpcHandler for WalReader {
        fn call(&self, method: &str, _: &PyDict) -> Result<PyDict, sw_proto::pycompat::PyErr> {
            if method != "log.tail_raw" { return Echo.call("", &PyDict::new()); }
            let data = std::fs::read_to_string(&self.0).map_err(|e| sw_proto::pycompat::PyErr::value_error(e.to_string()))?;
            assert_eq!(data, "WAL 可讀");
            Echo.call("", &PyDict::new())
        }
        fn request_stop(&self) {}
    }
    struct Listener {
        stream: Option<Box<dyn RpcServerStream>>,
        gate: mpsc::Receiver<()>,
        waiting: mpsc::Sender<()>,
        attempts: Arc<AtomicUsize>,
    }
    impl RpcListener for Listener {
        fn wait_ready(&mut self, wake: &sw_pal::rpc_transport::RpcWake) -> PalResult<bool> {
            if self.stream.is_some() { return Ok(true); }
            self.waiting.send(()).unwrap();
            wake.wait(None)?;
            Ok(false)
        }
        fn accept_with_wake(&mut self, wake: &sw_pal::rpc_transport::RpcWake) -> PalResult<Option<Box<dyn RpcServerStream>>> {
            if let Some(stream) = self.stream.take() {
                let attempts = self.attempts.clone();
                sw_pal::rpc_transport::test_hooks::observe_creating_wake(Some(Box::new(move || { attempts.fetch_add(1, Ordering::SeqCst); })));
                self.waiting.send(()).unwrap();
                self.gate.recv_timeout(GUARD).unwrap();
                return Ok(Some(stream));
            }
            self.waiting.send(()).unwrap();
            wake.wait(None)?;
            Ok(None)
        }
        fn accept(&mut self, _: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>> { unreachable!() }
        fn close(self: Box<Self>) {}
    }
    let dir = tempfile::tempdir().unwrap();
    let wal = dir.path().join("raw.wal.ndjson");
    std::fs::write(&wal, "WAL 可讀").unwrap();
    let (mut peer, stream) = UnixStream::pair().unwrap();
    peer.set_read_timeout(Some(GUARD)).unwrap();
    let (tx, rx) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let attempts = Arc::new(AtomicUsize::new(0));
    let server = RpcServer::start(Box::new(Listener { attempts: attempts.clone(), stream: Some(Box::new(stream)), gate, waiting: tx }), Arc::new(WalReader(wal)));
    rx.recv_timeout(GUARD).unwrap();
    let held = sw_pal::test_support::idle::exhaust_descriptor_slots(spare);
    release.send(()).unwrap();
    let parked = rx.recv_timeout(GUARD);
    let request = if spare { b"{\"id\":1,\"method\":\"log.tail_raw\"}\n".as_slice() } else { b"{\"id\":1,\"method\":\"echo\"}\n".as_slice() };
    peer.write_all(request).unwrap();
    let mut reply = [0; 19];
    let got = peer.read_exact(&mut reply);
    // 先還原資源再收尾，紅燈亦可停止。
    drop(held);
    assert!(server.stop(GUARD));
    parked.unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 0, "空 backlog 不得配置或重試通知描述元");
    got.unwrap();
    assert_eq!(&reply, b"{\"id\":1,\"ok\":true}\n");
}

}

/// D7／P4：正式 listener 接受的連線在停止、處理中與半關閉時的行為；Unix socket 與 TCP 各跑一次。
#[cfg(all(test, unix))]
mod posix_d7 {
use super::*;
use std::net::{Shutdown, TcpStream};
use sw_pal::test_support::idle::UnixStream;
use sw_pal::traits::{EndpointSpec, ListenOptions, RpcListenerFactory};

trait Peer: Read + Write {
    fn close_write(&self);
}
impl Peer for UnixStream {
    fn close_write(&self) { self.shutdown(Shutdown::Write).unwrap(); }
}
impl Peer for TcpStream {
    fn close_write(&self) { self.shutdown(Shutdown::Write).unwrap(); }
}

/// 正式 listener 接受的連線（讀取不設期限，與 acceptor 相同）與對端。
fn connect(tcp: bool) -> (Box<dyn RpcServerStream>, Box<dyn Peer>) {
    let (mut listener, peer, _dir): (Box<dyn RpcListener>, Box<dyn Peer>, _) = if tcp {
        let bound = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let peer = TcpStream::connect(bound.local_addr().unwrap()).unwrap();
        peer.set_read_timeout(Some(GUARD)).unwrap();
        (sw_pal::rpc_transport::from_bound_tcp_for_test(bound).unwrap(), Box::new(peer), None)
    } else {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rpc.sock");
        let options = ListenOptions { mode: 0o600, group: None, ensure_dir_mode: None };
        let listener = sw_pal::rpc_transport::NativeRpcListenerFactory
            .bind(&EndpointSpec::Unix(path.clone().into_os_string()), &options).unwrap();
        let peer = UnixStream::connect(&path).unwrap();
        peer.set_read_timeout(Some(GUARD)).unwrap();
        (listener, Box::new(peer), Some(dir))
    };
    let mut stream = listener.accept(GUARD).unwrap().expect("已有等待中的連線");
    stream.set_read_timeout(None).unwrap();
    listener.close();
    (stream, peer)
}

struct Served {
    stop: Arc<ConnStop>,
    reading: mpsc::Receiver<()>,
    /// 連線執行緒自己記下的結束時刻，不混入觀測者的排程延遲。
    finished: mpsc::Receiver<Instant>,
}
fn serve(inner: Box<dyn RpcServerStream>, handler: Arc<dyn RpcHandler>) -> Served {
    let (entered, reading) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let stop = Arc::new(ConnStop::new());
    let conn_stop = Arc::clone(&stop);
    // NativeStream 每次讀取前送一個事件；接收端活到連線結束，送出不會失敗。
    std::thread::spawn(move || {
        serve_connection(Box::new(NativeStream { inner, entered }), &*handler, &conn_stop);
        let _ = done.send(Instant::now());
    });
    Served { stop, reading, finished }
}

const REPLY: &[u8] = b"{\"id\":1,\"ok\":true}\n";
fn expect_reply(peer: &mut dyn Peer, context: &str) {
    let mut reply = [0; REPLY.len()];
    peer.read_exact(&mut reply).unwrap_or_else(|e| panic!("{context}：{e}"));
    assert_eq!(reply, REPLY, "{context}");
}

/// 閒置或只收到半行時，停止通知立即結束連線；半行不得當成 EOF 殘行分派，對端收到正常的 EOF。
#[test]
fn p4_stop_wakes_a_blocked_read_without_dispatching_a_partial_line() {
    for tcp in [false, true] {
        for partial in [false, true] {
            let (stream, mut peer) = connect(tcp);
            let served = serve(stream, Arc::new(Echo));
            served.reading.recv_timeout(GUARD).unwrap();
            if partial {
                // 內容本身是完整的 JSON，只缺換行：誤當成殘行就會多出一筆回覆。
                peer.write_all(b"{\"id\":1,\"method\":\"a\"}").unwrap();
                served.reading.recv_timeout(GUARD).expect("收下半行後必須回到等待");
            }
            let started = Instant::now();
            served.stop.request();
            let ended = served.finished.recv_timeout(GUARD).expect("停止通知必須喚醒讀取");
            let elapsed = ended.duration_since(started);
            let mut rest = Vec::new();
            peer.read_to_end(&mut rest).unwrap();
            assert!(rest.is_empty(), "tcp={tcp} partial={partial} 停止時不得分派半行：{rest:?}");
            assert!(elapsed < Duration::from_millis(50), "tcp={tcp} partial={partial} 停止延遲 {elapsed:?}");
        }
    }
}

/// 請求處理中收到停止通知，不得動到連線的讀寫方向：對端仍可寫入，處理中的請求照常寫回，下一筆不再分派。
#[test]
fn p4_stop_during_a_handler_leaves_the_peer_writable_and_replies() {
    for tcp in [false, true] {
        let (stream, mut peer) = connect(tcp);
        let (tx, entered) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let served = serve(stream, Arc::new(BlockHandler { entered: tx, release: std::sync::Mutex::new(gate) }));
        peer.write_all(b"{\"id\":1,\"method\":\"a\"}\n").unwrap();
        entered.recv_timeout(GUARD).unwrap();
        served.stop.request();
        let written = peer.write_all(b"{\"id\":2,\"method\":\"b\"}\n");
        release.send(()).unwrap();
        expect_reply(peer.as_mut(), "處理中的請求");
        served.finished.recv_timeout(GUARD).unwrap();
        written.unwrap_or_else(|e| panic!("tcp={tcp} 處理期間對端寫入失敗：{e}"));
        assert!(entered.try_recv().is_err(), "tcp={tcp} 停止後不得再分派下一筆");
    }
}

/// 對端只關閉寫入方向時，最後一筆沒有換行的請求照樣處理並寫回，然後結束連線。
#[test]
fn p4_half_closed_peer_still_gets_the_last_reply() {
    for tcp in [false, true] {
        let (stream, mut peer) = connect(tcp);
        let served = serve(stream, Arc::new(Echo));
        peer.write_all(b"{\"id\":1,\"method\":\"a\"}").unwrap();
        peer.close_write();
        expect_reply(peer.as_mut(), "半關閉後的殘行");
        served.finished.recv_timeout(GUARD).unwrap();
    }
}
}
