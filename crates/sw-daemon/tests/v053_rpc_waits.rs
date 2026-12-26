//! C5 第二段：R1～R5。同步只用通道事件；30 秒僅為失敗保護。
#![cfg(feature = "test-fakes")]
use std::io::{self, Read, Write};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use sw_daemon::framing::{ConnStop, RpcHandler, RpcServer, RpcStopAccept, serve_connection};
use sw_pal::fakes::mem_stream::MemStream;
use sw_pal::traits::{PalError, PalResult, RpcListener, RpcServerStream};
use sw_proto::pyjson::{PyDict, PyValue};
const GUARD: Duration = Duration::from_secs(30);
struct Echo;
impl RpcHandler for Echo {
    fn call(&self, _: &str, _: &PyDict) -> Result<PyDict, sw_proto::pycompat::PyErr> {
        let mut d = PyDict::new(); d.insert("ok", PyValue::Bool(true)); Ok(d)
    }
    fn request_stop(&self) {}
}
struct AuditStream { tx: mpsc::Sender<Option<Duration>> }
impl Read for AuditStream { fn read(&mut self, _: &mut [u8]) -> io::Result<usize> { Ok(0) } }
impl Write for AuditStream {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> { Ok(b.len()) }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}
impl RpcServerStream for AuditStream {
    fn shutdown_read(&mut self) -> PalResult<()> { Ok(()) }
    fn set_read_timeout(&mut self, d: Option<Duration>) -> PalResult<()> { self.tx.send(d).unwrap(); Ok(()) }
}
struct AuditListener { stream: Option<Box<dyn RpcServerStream>>, tx: mpsc::Sender<Duration>, release: mpsc::Receiver<()> }
impl RpcListener for AuditListener {
    fn accept(&mut self, d: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>> {
        if let Some(s) = self.stream.take() { return Ok(Some(s)); }
        self.tx.send(d).unwrap();
        self.release.recv_timeout(GUARD).unwrap();
        Ok(None)
    }
    fn close(self: Box<Self>) {}
}
/// R1／R4：共用 framing 不再要求定時 accept 或 100 ms 讀取喚醒。
#[test]
fn r1_r4_no_periodic_accept_or_read_timeout() {
    let (tx, rx) = mpsc::channel(); let (release, gate) = mpsc::channel();
    let (stx, srx) = mpsc::channel();
    let stop_accept = RpcStopAccept::new();
    let server = RpcServer::start_with_stop_accept(Box::new(AuditListener {
        stream: Some(Box::new(AuditStream { tx: stx })), tx, release: gate,
    }), Arc::new(Echo), stop_accept.clone());
    let read_timeout = srx.recv_timeout(GUARD).unwrap();
    let accept_timeout = rx.recv_timeout(GUARD).unwrap();
    // 先解鎖並停止，紅燈亦不留下測試 thread。
    stop_accept.request();
    let j = std::thread::spawn(move || server.stop(GUARD));
    release.send(()).unwrap(); assert!(j.join().unwrap());
    assert_eq!(read_timeout, None, "R1／R4：閒置連線不能靠 100 ms 讀逾時醒來");
    assert_eq!(accept_timeout, Duration::MAX, "R1／R4：accept 必須等事件");
}
struct BlockHandler { entered: mpsc::Sender<()>, release: std::sync::Mutex<mpsc::Receiver<()>> }
impl RpcHandler for BlockHandler {
    fn call(&self, _: &str, _: &PyDict) -> Result<PyDict, sw_proto::pycompat::PyErr> {
        self.entered.send(()).unwrap(); self.release.lock().unwrap().recv_timeout(GUARD).unwrap();
        Echo.call("", &PyDict::new())
    }
    fn request_stop(&self) {}
}
/// R2：停止時已在 handler 的請求仍寫回；下一筆 pipeline 不再分派。
#[test]
fn r2_stop_preserves_inflight_reply() {
    let (mut peer, stream) = MemStream::pair();
    let (tx, entered) = mpsc::channel(); let (release, rx) = mpsc::channel();
    let h = BlockHandler { entered: tx, release: std::sync::Mutex::new(rx) };
    let stop = Arc::new(ConnStop::new()); let s = stop.clone();
    let j = std::thread::spawn(move || serve_connection(Box::new(stream), &h, &s));
    peer.write_all(b"{\"id\":1,\"method\":\"a\"}\n{\"id\":2,\"method\":\"b\"}\n").unwrap();
    entered.recv_timeout(GUARD).unwrap(); stop.request(); release.send(()).unwrap();
    let mut out = [0; 128]; let n = peer.read(&mut out).unwrap();
    assert_eq!(&out[..n], b"{\"id\":1,\"ok\":true}\n"); j.join().unwrap();
}
/// R3：半行讀到 EOF 仍回覆；Interrupted 不丟掉已讀的內容；reset 只關線。
#[test]
fn r3_r5_partial_eof_interrupted_and_reset() {
    struct Script { calls: usize, reset: bool, out: mpsc::Sender<Vec<u8>> }
    impl Read for Script {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            self.calls += 1;
            match self.calls {
                1 => { let p = b"{\"id\":3,\"method\":\"a\"}"; b[..p.len()].copy_from_slice(p); Ok(p.len()) }
                2 => Err(io::ErrorKind::Interrupted.into()),
                _ if self.reset => Err(io::ErrorKind::ConnectionReset.into()),
                _ => Ok(0),
            }
        }
    }
    impl Write for Script {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> { self.out.send(b.to_vec()).unwrap(); Ok(b.len()) }
        fn flush(&mut self) -> io::Result<()> { Ok(()) }
    }
    impl RpcServerStream for Script {
        fn shutdown_read(&mut self) -> PalResult<()> { Ok(()) }
        fn set_read_timeout(&mut self, _: Option<Duration>) -> PalResult<()> { Ok(()) }
    }
    for reset in [false, true] {
        let (tx, rx) = mpsc::channel();
        serve_connection(Box::new(Script { calls: 0, reset, out: tx }), &Echo, &ConnStop::new());
        let got: Vec<_> = rx.try_iter().collect();
        assert_eq!(got, if reset { vec![] } else { vec![b"{\"id\":3,\"ok\":true}\n".to_vec()] });
    }
}
/// R5：注入描述元耗盡後重試必須有退避，不能在可讀 listener 上忙轉。
#[test]
fn r5_accept_resource_error_backs_off() {
    struct Fail { tx: mpsc::Sender<Instant>, release: mpsc::Receiver<()> }
    impl RpcListener for Fail {
        fn accept(&mut self, _: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>> {
            self.tx.send(Instant::now()).unwrap(); self.release.recv_timeout(GUARD).unwrap();
            Err(PalError::from_errno(24))
        }
        fn close(self: Box<Self>) {}
    }
    let (tx, rx) = mpsc::channel(); let (release, gate) = mpsc::channel();
    let stop_accept = RpcStopAccept::new();
    let server = RpcServer::start_with_stop_accept(Box::new(Fail { tx, release: gate }), Arc::new(Echo), stop_accept.clone());
    let a = rx.recv_timeout(GUARD).unwrap(); release.send(()).unwrap();
    let b = rx.recv_timeout(GUARD).unwrap();
    stop_accept.request();
    let j = std::thread::spawn(move || server.stop(GUARD)); release.send(()).unwrap();
    assert!(j.join().unwrap()); assert!(b.duration_since(a) >= Duration::from_millis(50));
}
