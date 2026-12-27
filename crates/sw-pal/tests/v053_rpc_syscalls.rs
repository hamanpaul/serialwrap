//! D7／P2、P4：RPC 連線讀取與接受連線的系統呼叫次數。直接攔截本執行檔連到的 `poll` 與 `getsockopt` 計數，
//! 不靠產品回報；同步只用通道事件，30 秒僅為失敗保護。
#![cfg(all(target_os = "linux", feature = "test-fakes"))]
use std::cell::Cell;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use sw_pal::rpc_transport::{from_bound_tcp_for_test, NativeRpcListenerFactory, RpcWake};
use sw_pal::traits::{EndpointSpec, ListenOptions, RpcListener, RpcListenerFactory, RpcServerStream};

const GUARD: Duration = Duration::from_secs(30);

thread_local! {
    static POLLS: Cell<usize> = const { Cell::new(0) };
    static GETSOCKOPTS: Cell<usize> = const { Cell::new(0) };
}

/// 測試執行檔自己的 `poll`：標準函式庫與產品程式都會連到這裡，計數後原樣交給核心。
#[no_mangle]
extern "C" fn poll(fds: *mut libc::pollfd, count: libc::nfds_t, timeout: libc::c_int) -> libc::c_int {
    let _ = POLLS.try_with(|n| n.set(n.get() + 1));
    // SAFETY：引數原樣轉送，有效性由呼叫端保證；errno 由 syscall 包裝設定。
    unsafe { libc::syscall(libc::SYS_poll, fds, count, timeout) as libc::c_int }
}

/// 同上，計數 `getsockopt`。
#[no_mangle]
extern "C" fn getsockopt(
    fd: libc::c_int,
    level: libc::c_int,
    name: libc::c_int,
    value: *mut libc::c_void,
    len: *mut libc::socklen_t,
) -> libc::c_int {
    let _ = GETSOCKOPTS.try_with(|n| n.set(n.get() + 1));
    // SAFETY：引數原樣轉送，有效性由呼叫端保證；errno 由 syscall 包裝設定。
    unsafe { libc::syscall(libc::SYS_getsockopt, fd, level, name, value, len) as libc::c_int }
}

/// 本執行緒至今的 `(poll, getsockopt)` 次數。
fn calls() -> (usize, usize) {
    (POLLS.with(Cell::get), GETSOCKOPTS.with(Cell::get))
}

trait Peer: Read + Write + Send {}
impl<T: Read + Write + Send> Peer for T {}

#[derive(Clone, Copy, Debug)]
enum Kind { Unix, Tcp }
const KINDS: [Kind; 2] = [Kind::Unix, Kind::Tcp];

/// 正式的 listener 與一個已連上、尚未接受的客戶端。
fn listener_with_peer(kind: Kind) -> (Box<dyn RpcListener>, Box<dyn Peer>, Option<tempfile::TempDir>) {
    match kind {
        Kind::Unix => {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("rpc.sock");
            let options = ListenOptions { mode: 0o600, group: None, ensure_dir_mode: None };
            let listener = NativeRpcListenerFactory.bind(&EndpointSpec::Unix(path.clone().into_os_string()), &options).unwrap();
            let peer = UnixStream::connect(&path).unwrap();
            peer.set_read_timeout(Some(GUARD)).unwrap();
            (listener, Box::new(peer), Some(dir))
        }
        Kind::Tcp => {
            let bound = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let address = bound.local_addr().unwrap();
            let listener = from_bound_tcp_for_test(bound).unwrap();
            let peer = std::net::TcpStream::connect(address).unwrap();
            peer.set_read_timeout(Some(GUARD)).unwrap();
            (listener, Box::new(peer), None)
        }
    }
}

fn accepted(kind: Kind) -> (Box<dyn RpcServerStream>, Box<dyn Peer>) {
    let (mut listener, peer, _dir) = listener_with_peer(kind);
    let mut stream = listener.accept(GUARD).unwrap().expect("已有等待中的連線");
    // 與正式 acceptor 相同：讀取不設期限。
    stream.set_read_timeout(None).unwrap();
    listener.close();
    (stream, peer)
}

/// P2：每次讀取只等一次（`poll`），不再向核心查詢期限（`getsockopt`）；一次送達多筆時只讀一次。
/// 0.5.2 的連線兩者皆為 0 次，因為它阻塞在 `recv`；那在 Unix socket 上會多一次喚醒，見 `ServerStream` 的說明。
#[test]
fn p2_connection_waits_once_per_read_without_querying_the_timeout() {
    for kind in KINDS {
        let (mut stream, mut peer) = accepted(kind);
        let wake = RpcWake::new().unwrap();
        let (done, finished) = mpsc::channel();
        std::thread::spawn(move || {
            let before = calls();
            let mut buf = [0; 64];
            let mut reads = 0;
            loop {
                reads += 1;
                match stream.read_with_wake(&mut buf, &wake).unwrap() {
                    0 => break,
                    n => stream.write_all(&buf[..n]).unwrap(),
                }
            }
            let after = calls();
            done.send((reads, after.0 - before.0, after.1 - before.1)).unwrap();
        });
        for request in [&b"command.get\n"[..]; 8].into_iter().chain([&b"a\nb\nc\n"[..]]) {
            peer.write_all(request).unwrap();
            let mut reply = vec![0; request.len()];
            peer.read_exact(&mut reply).unwrap();
            assert_eq!(reply, request);
        }
        drop(peer);
        let counted = finished.recv_timeout(GUARD).expect("對端關閉後讀取必須回 EOF");
        // 8 次一問一答、1 次送達三筆、1 次 EOF。
        assert_eq!(counted, (10, 10, 0), "P2：{kind:?} 連線的 (讀取, poll, getsockopt) 次數");
    }
}

/// P2：已知有等待中的連線時直接接受，不再查詢一次可讀狀態；沒有連線時立即返回而不等待。
#[test]
fn p2_ready_listener_accepts_without_a_second_poll() {
    for kind in KINDS {
        let (mut listener, _peer, _dir) = listener_with_peer(kind);
        let wake = RpcWake::new().unwrap();
        let start = calls().0;
        assert!(listener.wait_ready(&wake).unwrap());
        let ready = calls().0;
        assert!(listener.accept_ready(&wake).unwrap().is_some());
        assert!(listener.accept_ready(&wake).unwrap().is_none(), "沒有等待中的連線時不得阻塞");
        let taken = calls().0;
        listener.close();
        assert_eq!(ready - start, 1, "{kind:?} 等待連線");
        assert_eq!(taken - ready, 0, "P2：{kind:?} 接受已就緒的連線");
    }
}

/// P4：停止通知先到、之後才開始讀取，仍立即返回；通知只取消一次讀取，不關閉連線，對端之後送的資料照樣讀得到。
#[test]
fn p4_notification_before_the_read_is_kept_and_leaves_the_connection_open() {
    for kind in KINDS {
        let (mut stream, mut peer) = accepted(kind);
        let wake = RpcWake::new().unwrap();
        wake.notify();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut buf = [0; 8];
            for _ in 0..2 { let _ = tx.send(stream.read_with_wake(&mut buf, &wake).map_err(|e| e.kind())); }
        });
        let first = rx.recv_timeout(GUARD).expect("先到的通知不得遺失");
        assert_eq!(first, Err(io::ErrorKind::Interrupted), "{kind:?}");
        peer.write_all(b"x").unwrap();
        assert_eq!(rx.recv_timeout(GUARD).unwrap(), Ok(1), "{kind:?}");
    }
}

/// P4：設有讀取期限時仍依期限返回，且可以再讀到之後送達的資料。
#[test]
fn p4_read_timeout_still_expires_and_keeps_the_connection_usable() {
    for kind in KINDS {
        let (mut stream, mut peer) = accepted(kind);
        let wake = RpcWake::new().unwrap();
        stream.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        let started = Instant::now();
        let error = stream.read_with_wake(&mut [0; 8], &wake).unwrap_err().kind();
        assert!(matches!(error, io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut), "{error:?}");
        assert!(started.elapsed() >= Duration::from_millis(10), "P4：{kind:?} 不得提前返回");
        stream.set_read_timeout(Some(GUARD)).unwrap();
        peer.write_all(b"x").unwrap();
        let mut got = [0; 8];
        assert_eq!(stream.read_with_wake(&mut got, &wake).unwrap(), 1);
        assert_eq!(got[0], b'x');
    }
}

/// P4：呼叫端交來非阻塞的 socket 時照樣等可讀，不得忙轉；停止通知同樣能喚醒。
#[test]
fn p4_nonblocking_socket_waits_instead_of_spinning() {
    let (mut stream, mut peer) = UnixStream::pair().unwrap();
    stream.set_nonblocking(true).unwrap();
    let wake = RpcWake::new().unwrap();
    let stopper = wake.clone();
    let (tx, rx) = mpsc::channel();
    let (entered, waiting) = mpsc::channel();
    std::thread::spawn(move || {
        sw_pal::rpc_transport::test_hooks::observe_poll(Some(Box::new(move |ms| { let _ = entered.send(ms); })));
        for _ in 0..2 {
            let before = calls().0;
            let got = stream.read_with_wake(&mut [0; 8], &wake).map_err(|e| e.kind());
            let _ = tx.send((got, calls().0 - before));
        }
    });
    // 進入沒有期限的等待才送資料或通知。
    let wait = || assert_eq!(waiting.recv_timeout(GUARD).unwrap(), -1);
    wait();
    peer.write_all(b"x").unwrap();
    assert_eq!(rx.recv_timeout(GUARD).unwrap(), (Ok(1), 1));
    wait();
    stopper.notify();
    assert_eq!(rx.recv_timeout(GUARD).unwrap(), (Err(io::ErrorKind::Interrupted), 1));
}
