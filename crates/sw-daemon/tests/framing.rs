//! P5-T17：RPC framing（`serve_connection`）與 `RpcServer` acceptor／停止流程（arch §6.2）。
//!
//! 位元組表逐字對照 Python `sw_core/rpc_posix.py::serve_connection`；真 socket 案例一律走 TCP loopback
//! （經 `sw_pal::native().rpc_listen`），使同一份測試在 POSIX 與 Windows 皆可執行（測試碼不得用平台 cfg）。
#![cfg(feature = "test-fakes")]

mod support;

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use support::serde_free;
use sw_daemon::framing::*;
use sw_pal::fakes::mem_stream::MemStream;
use sw_pal::traits::{EndpointSpec, ListenOptions, PalResult, RpcListener, RpcServerStream};
use sw_proto::pyjson::{PyDict, PyValue};

struct H(Mutex<Vec<String>>);
impl RpcHandler for H {
    fn call(&self, m: &str, p: &PyDict) -> Result<PyDict, sw_proto::pycompat::PyErr> {
        self.0.lock().unwrap().push(m.to_string());
        match m {
            "boom" => Err(sw_proto::pycompat::PyErr::value_error("kaboom")),
            "echo" => {
                let mut d = PyDict::new();
                d.insert("ok", PyValue::Bool(true));
                d.insert("params", PyValue::Dict(p.clone()));
                d.insert("id", PyValue::from("x"));
                Ok(d)
            }
            // 以下為 Task 17 表列案例所需的追加方法（不影響上方位元組表）。
            "slow" => {
                std::thread::sleep(Duration::from_millis(500));
                let mut d = PyDict::new();
                d.insert("ok", PyValue::Bool(true));
                Ok(d)
            }
            "block" => {
                std::thread::sleep(Duration::from_millis(200));
                self.0.lock().unwrap().push("block-done".into());
                let mut d = PyDict::new();
                d.insert("ok", PyValue::Bool(true));
                Ok(d)
            }
            "panic" => panic!("x"),
            "big" => {
                let mut d = PyDict::new();
                d.insert("ok", PyValue::Bool(true));
                d.insert("blob", PyValue::Str("y".repeat(256 * 1024)));
                Ok(d)
            }
            // 審查 F06：遠大於 loopback 收送緩衝的單筆回應（stop 總期限案例）。
            "huge" => {
                let mut d = PyDict::new();
                d.insert("ok", PyValue::Bool(true));
                d.insert("blob", PyValue::Str("z".repeat(48 * 1024 * 1024)));
                Ok(d)
            }
            _ => {
                let mut d = PyDict::new();
                d.insert("ok", PyValue::Bool(true));
                Ok(d)
            }
        }
    }
    fn request_stop(&self) {
        self.0.lock().unwrap().push("<stop>".into());
    }
}

fn new_h() -> Arc<H> {
    Arc::new(H(Mutex::new(vec![])))
}

fn run(input: &[u8]) -> (Vec<u8>, Vec<String>) {
    let (mut a, b) = MemStream::pair();
    let h = new_h();
    let h2 = h.clone();
    let j = std::thread::spawn(move || serve_connection(Box::new(b), &*h2, &ConnStop::new()));
    a.write_all(input).unwrap();
    a.close_write();
    let mut out = Vec::new();
    a.read_to_end(&mut out).unwrap();
    j.join().unwrap();
    let calls = h.0.lock().unwrap().clone();
    (out, calls)
}

/// 會編碼數十 MiB 回應、或在同一時間量停止耗時的測試輪流執行：覆蓋率插樁下每個位元組都更新共用計數器，數支同時編碼會互相拖慢到一分鐘以上，
/// 量到的就不是停止時限。中毒的鎖照用，前一支失敗不連累後面。
fn huge_turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}

#[test]
fn framing_byte_table() {
    let cases: &[(&[u8], &str)] = &[
        (b"not json\n", "{\"ok\": false, \"error_code\": \"INVALID_JSON\"}\n"),
        (b"[1,2]\n", "{\"ok\": false, \"error_code\": \"INVALID_REQUEST\"}\n"),
        (b"{\"id\":7}\n", "{\"id\":7,\"ok\":false,\"error_code\":\"INVALID_METHOD\"}\n"),
        (b"{\"id\":1,\"method\":\"boom\"}\n", "{\"id\":1,\"ok\":false,\"error_code\":\"EXCEPTION\",\"message\":\"kaboom\"}\n"),
        (b"{\"id\":2,\"method\":\"echo\",\"params\":[1]}\n", "{\"id\":\"x\",\"ok\":true,\"params\":{}}\n"),
        (b"{\"id\":3,\"method\":\"echo\",\"params\":{\"x\":NaN}}\n", "{\"id\":\"x\",\"ok\":true,\"params\":{\"x\":NaN}}\n"),
        (b"\n\r\n  \t\n", ""),
        (b"\xff\xfe{\"id\":1}\n", "{\"ok\": false, \"error_code\": \"INVALID_JSON\"}\n"),
        (b"{\"id\":4,\"method\":\"daemon.stop\"}\n", "{\"id\":4,\"ok\":true,\"stopping\":true}\n"),
        (b"{\"id\":5,\"method\":\"echo\",\"params\":{\"a\":1,\"a\":2}}\n", "{\"id\":\"x\",\"ok\":true,\"params\":{\"a\":2}}\n"),
    ];
    for (input, expect) in cases {
        assert_eq!(String::from_utf8(run(input).0).unwrap(), *expect, "input={:?}", String::from_utf8_lossy(input));
    }
}

#[test]
fn pipelined_requests_answer_in_order() {
    let (out, calls) = run(b"{\"id\":1,\"method\":\"a\"}\n{\"id\":2,\"method\":\"b\"}\n");
    assert_eq!(String::from_utf8(out).unwrap(), "{\"id\":1,\"ok\":true}\n{\"id\":2,\"ok\":true}\n");
    assert_eq!(calls, vec!["a", "b"]);
}

#[test]
fn over_limit_line_closes_without_reply() {
    let golden: serde_free::Golden = serde_free::load("contracts/golden/rpc/line_limit.json"); // {"max_ok_bytes":N,"first_close_bytes":N+1}
    let ok = format!("{{\"id\":1,\"method\":\"a\",\"params\":{{\"p\":\"{}\"}}}}", "x".repeat(golden.max_ok_bytes - 39));
    assert_eq!(ok.len(), golden.max_ok_bytes);
    assert!(!run(format!("{ok}\n").as_bytes()).0.is_empty());
    let bad = format!("{{\"id\":1,\"method\":\"a\",\"params\":{{\"p\":\"{}\"}}}}", "x".repeat(golden.first_close_bytes - 39));
    let (out, calls) = run(format!("{bad}\n{{\"id\":2,\"method\":\"a\"}}\n").as_bytes());
    assert!(out.is_empty() && calls.is_empty());
}

// ---------------------------------------------------------------------------
// 追加位元組斷言（Python 基線行為補強）
// ---------------------------------------------------------------------------

/// asyncio `readline` 於 EOF 回傳殘行：無 `\n` 的最後一行仍被處理。
#[test]
fn trailing_line_without_newline_at_eof_is_processed() {
    let (out, calls) = run(b"{\"id\":9,\"method\":\"a\"}");
    assert_eq!(String::from_utf8(out).unwrap(), "{\"id\":9,\"ok\":true}\n");
    assert_eq!(calls, vec!["a"]);
}

/// golden `crlf_max_ok_bytes`：`\r` 計入 `\n` 前的內容長度。
#[test]
fn crlf_line_limit_counts_carriage_return() {
    let golden = serde_free::load("contracts/golden/rpc/line_limit.json");
    let body = |n: usize| format!("{{\"id\":1,\"method\":\"a\",\"params\":{{\"p\":\"{}\"}}}}", "x".repeat(n - 39));
    // 內容 max_ok_bytes-1 + "\r" = max_ok_bytes → 仍回應。
    let ok = body(golden.max_ok_bytes - 1);
    assert!(!run(format!("{ok}\r\n").as_bytes()).0.is_empty());
    // 內容 max_ok_bytes + "\r" → 超限關閉。
    let bad = body(golden.max_ok_bytes);
    assert!(run(format!("{bad}\r\n").as_bytes()).0.is_empty());
}

/// 無 `\n` 的累積緩衝超過上限即關閉（asyncio `LimitOverrunError`），即使之後補上 `\n` 也不處理。
#[test]
fn over_limit_partial_line_closes_before_newline() {
    let (mut a, b) = MemStream::pair();
    let h = new_h();
    let h2 = h.clone();
    let j = std::thread::spawn(move || serve_connection(Box::new(b), &*h2, &ConnStop::new()));
    a.write_all(&vec![b'x'; MAX_LINE_BYTES + 1]).unwrap();
    // 連線應在收到 `\n` 前即結束。
    let deadline = Instant::now() + Duration::from_secs(5);
    while !j.is_finished() {
        assert!(Instant::now() < deadline, "超限殘行未關閉連線");
        std::thread::sleep(Duration::from_millis(5));
    }
    j.join().unwrap();
    assert!(h.0.lock().unwrap().is_empty());
}

// ---------------------------------------------------------------------------
// 計畫 Task 17 表列案例
// ---------------------------------------------------------------------------

#[test]
fn daemon_stop_calls_request_stop_and_continues_reading() {
    let (out, calls) = run(b"{\"id\":1,\"method\":\"daemon.stop\"}\n{\"id\":2,\"method\":\"a\"}\n");
    assert_eq!(String::from_utf8(out).unwrap(), "{\"id\":1,\"ok\":true,\"stopping\":true}\n{\"id\":2,\"ok\":true}\n");
    assert_eq!(calls, vec!["<stop>", "a"]);
    assert_eq!(calls.iter().filter(|c| *c == "<stop>").count(), 1);
}

#[test]
fn client_disconnect_does_not_cancel_handler() {
    let (mut a, b) = MemStream::pair();
    let h = new_h();
    let h2 = h.clone();
    let j = std::thread::spawn(move || serve_connection(Box::new(b), &*h2, &ConnStop::new()));
    a.write_all(b"{\"id\":1,\"method\":\"block\"}\n").unwrap();
    std::thread::sleep(Duration::from_millis(50));
    drop(a); // handler 阻塞期間 client 關閉
    j.join().expect("寫回失敗不得 panic");
    let calls = h.0.lock().unwrap().clone();
    assert_eq!(calls, vec!["block", "block-done"]);
}

/// 記錄已寫出位元組的 stream 包裝（供判定 `request_stop` 呼叫時回應是否已寫出）。
struct RecStream {
    inner: MemStream,
    written: Arc<Mutex<Vec<u8>>>,
}
impl Read for RecStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}
impl Write for RecStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written.lock().unwrap().extend_from_slice(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}
impl RpcServerStream for RecStream {
    fn shutdown_read(&mut self) -> PalResult<()> {
        self.inner.shutdown_read()
    }
    fn set_read_timeout(&mut self, d: Option<Duration>) -> PalResult<()> {
        self.inner.set_read_timeout(d)
    }
}

struct StopSnapshot {
    written: Arc<Mutex<Vec<u8>>>,
    at_stop: Mutex<Vec<Vec<u8>>>,
    calls: Mutex<Vec<String>>,
}
impl RpcHandler for StopSnapshot {
    fn call(&self, m: &str, _p: &PyDict) -> Result<PyDict, sw_proto::pycompat::PyErr> {
        self.calls.lock().unwrap().push(m.to_string());
        if m == "slow" {
            std::thread::sleep(Duration::from_millis(500));
        }
        let mut d = PyDict::new();
        d.insert("ok", PyValue::Bool(true));
        Ok(d)
    }
    fn request_stop(&self) {
        self.calls.lock().unwrap().push("<stop>".into());
        self.at_stop.lock().unwrap().push(self.written.lock().unwrap().clone());
    }
}

#[test]
fn pipelined_stop_after_long_call() {
    let (mut a, b) = MemStream::pair();
    let written = Arc::new(Mutex::new(Vec::new()));
    let h = Arc::new(StopSnapshot { written: written.clone(), at_stop: Mutex::new(vec![]), calls: Mutex::new(vec![]) });
    let h2 = h.clone();
    let stream = RecStream { inner: b, written };
    let j = std::thread::spawn(move || serve_connection(Box::new(stream), &*h2, &ConnStop::new()));
    a.write_all(b"{\"id\":1,\"method\":\"slow\"}\n{\"id\":2,\"method\":\"daemon.stop\"}\n").unwrap();
    a.close_write();
    let mut out = Vec::new();
    a.read_to_end(&mut out).unwrap();
    j.join().unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), "{\"id\":1,\"ok\":true}\n{\"id\":2,\"ok\":true,\"stopping\":true}\n");
    assert_eq!(*h.calls.lock().unwrap(), vec!["slow", "<stop>"]);
    let at_stop = h.at_stop.lock().unwrap();
    assert_eq!(at_stop.len(), 1);
    // request_stop 呼叫時，slow 與 stop 兩筆回應皆已寫出（stop 回應先寫、後呼叫 request_stop）。
    assert_eq!(
        String::from_utf8(at_stop[0].clone()).unwrap(),
        "{\"id\":1,\"ok\":true}\n{\"id\":2,\"ok\":true,\"stopping\":true}\n"
    );
}

#[test]
fn handler_panic_is_exception() {
    let (out, calls) = run(b"{\"id\":1,\"method\":\"panic\"}\n{\"id\":2,\"method\":\"a\"}\n");
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "{\"id\":1,\"ok\":false,\"error_code\":\"EXCEPTION\",\"message\":\"x\"}\n{\"id\":2,\"ok\":true}\n"
    );
    assert_eq!(calls, vec!["panic", "a"]);
}

#[test]
fn deep_json_closes_connection() {
    let depth = sw_proto::pyjson::JSON_MAX_DEPTH + 10;
    let deep = format!("{{\"id\":1,\"method\":\"a\",\"params\":{{\"p\":{}{}}}}}", "[".repeat(depth), "]".repeat(depth));
    let (out, calls) = run(format!("{deep}\n{{\"id\":2,\"method\":\"a\"}}\n").as_bytes());
    assert!(out.is_empty(), "深度超限不得回應");
    assert!(calls.is_empty(), "同連線後續請求不得處理");
}

// ---------------------------------------------------------------------------
// RpcServer（真 socket：TCP loopback）
// ---------------------------------------------------------------------------

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn tcp_server(handler: Arc<dyn RpcHandler>) -> (RpcServer, u16) {
    let port = free_port();
    let ep = EndpointSpec::Tcp { host: "127.0.0.1".into(), port };
    let opts = ListenOptions { mode: 0o660, group: None, ensure_dir_mode: None };
    let listener = sw_pal::native().rpc_listen.bind(&ep, &opts).expect("bind tcp loopback");
    (RpcServer::start(listener, handler), port)
}

/// 包住真實 accepted stream：第一次 `write` 遇到背壓（`WouldBlock`／`TimedOut`）時送出一個事件，
/// 讓測試能「確認送端確實被擋住」後才發停止或開始讀取（V053-04c1eff-2），而不是靠固定睡眠猜測。
struct BackpressureStream {
    inner: Box<dyn RpcServerStream>,
    event: crossbeam_channel::Sender<()>,
    signalled: bool,
}
impl Read for BackpressureStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}
impl Write for BackpressureStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let result = self.inner.write(buf);
        if let Err(error) = &result {
            if !self.signalled
                && matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                )
            {
                self.signalled = true;
                let _ = self.event.send(());
            }
        }
        result
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}
impl RpcServerStream for BackpressureStream {
    fn shutdown_read(&mut self) -> PalResult<()> {
        self.inner.shutdown_read()
    }
    fn set_read_timeout(&mut self, d: Option<Duration>) -> PalResult<()> {
        self.inner.set_read_timeout(d)
    }
}

struct BackpressureListener {
    inner: Box<dyn RpcListener>,
    event: crossbeam_channel::Sender<()>,
}
impl RpcListener for BackpressureListener {
    fn accept(&mut self, timeout: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>> {
        Ok(self.inner.accept(timeout)?.map(|inner| {
            Box::new(BackpressureStream {
                inner,
                event: self.event.clone(),
                signalled: false,
            }) as Box<dyn RpcServerStream>
        }))
    }
    fn close(self: Box<Self>) {
        self.inner.close();
    }
}

/// 同 [`tcp_server`]，另回傳「第一次寫入遇到背壓」事件通道。
fn tcp_server_with_backpressure_events(
    handler: Arc<dyn RpcHandler>,
) -> (RpcServer, u16, crossbeam_channel::Receiver<()>) {
    let port = free_port();
    let ep = EndpointSpec::Tcp { host: "127.0.0.1".into(), port };
    let opts = ListenOptions { mode: 0o660, group: None, ensure_dir_mode: None };
    let listener = sw_pal::native().rpc_listen.bind(&ep, &opts).expect("bind tcp loopback");
    let (tx, rx) = crossbeam_channel::unbounded();
    let listener = Box::new(BackpressureListener { inner: listener, event: tx });
    (RpcServer::start(listener, handler), port, rx)
}

fn connect(port: u16) -> TcpStream {
    let s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s
}

fn read_line(s: &mut TcpStream) -> std::io::Result<String> {
    let mut out = Vec::new();
    let mut b = [0u8; 1];
    loop {
        let n = s.read(&mut b)?;
        if n == 0 {
            break;
        }
        out.push(b[0]);
        if b[0] == b'\n' {
            break;
        }
    }
    Ok(String::from_utf8(out).unwrap())
}

#[test]
fn idle_connection_does_not_block_stop() {
    let h = new_h();
    let (server, port) = tcp_server(h.clone());
    let _idle = connect(port);
    let mut half = connect(port);
    half.write_all(b"{\"id\":1,\"method\":\"a\"").unwrap();
    // 確認連線已被 accept（以第三條連線往返一行作屏障）。
    let mut probe = connect(port);
    probe.write_all(b"{\"id\":0,\"method\":\"ping\"}\n").unwrap();
    assert_eq!(read_line(&mut probe).unwrap(), "{\"id\":0,\"ok\":true}\n");
    std::thread::sleep(Duration::from_millis(100));
    let t0 = Instant::now();
    assert!(server.stop(Duration::from_secs(5)));
    assert!(t0.elapsed() < Duration::from_millis(500), "stop 耗時 {:?}", t0.elapsed());
    assert_eq!(*h.0.lock().unwrap(), vec!["ping"], "半行不得被處理");
}

#[test]
fn half_line_and_unread_response_do_not_block_stop() {
    let _turn = huge_turn();
    let h = new_h();
    let (server, port) = tcp_server(h.clone());
    let mut c = connect(port);
    let mut reqs = Vec::new();
    for i in 0..100 {
        reqs.extend_from_slice(format!("{{\"id\":{i},\"method\":\"big\"}}\n").as_bytes());
    }
    c.write_all(&reqs).unwrap();
    c.write_all(b"{\"id\":999,\"method\":\"a\"").unwrap(); // 半行
    // 等到至少一筆 handler 完成且回應寫入塞滿 socket buffer。
    let deadline = Instant::now() + Duration::from_secs(15);
    while h.0.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "handler 未被呼叫");
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(200));
    let t0 = Instant::now();
    let _converged = server.stop(Duration::from_secs(5));
    assert!(t0.elapsed() < Duration::from_secs(3), "stop 耗時 {:?}", t0.elapsed());
    let calls = h.0.lock().unwrap().clone();
    assert!(!calls.is_empty() && calls.iter().all(|c| c == "big"), "handler 已完成的呼叫不被取消：{calls:?}");
    assert!(calls.len() < 100, "client 未讀回應時不應處理完全部請求");
    drop(c);
}

/// 模擬核心 send 緩衝：client 未讀時，寫入在短輪詢（≈ PAL 的 100 ms `SO_SNDTIMEO`）後回 `WouldBlock`；
/// `drain_after` 之後 client 開始讀，寫入即可前進（審查 F06）。
struct SlowReaderStream {
    input: std::io::Cursor<Vec<u8>>,
    out: Arc<Mutex<Vec<u8>>>,
    t0: Instant,
    drain_after: Duration,
}

impl Read for SlowReaderStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.input.read(buf)?;
        if n == 0 {
            // EOF 前保持連線：讓 serve_connection 停在讀迴圈（讀逾時語意）。
            std::thread::sleep(Duration::from_millis(20));
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        Ok(n)
    }
}

impl Write for SlowReaderStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.t0.elapsed() < self.drain_after {
            std::thread::sleep(Duration::from_millis(100));
            return Err(std::io::ErrorKind::WouldBlock.into());
        }
        let n = buf.len().min(4096);
        self.out.lock().unwrap().extend_from_slice(&buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl RpcServerStream for SlowReaderStream {
    fn shutdown_read(&mut self) -> PalResult<()> {
        Ok(())
    }
    fn set_read_timeout(&mut self, _d: Option<Duration>) -> PalResult<()> {
        Ok(())
    }
}

#[test]
fn slow_reader_large_response_is_not_truncated() {
    let _turn = huge_turn();
    // 審查 F06（2fcdbbf）：Python `writer.drain()` 無逾時——client 超過 2 s 不讀，回應仍完整寫出，同連線後續
    // 請求照常處理。舊實作每次 send 套 2 s 寫逾時、`write_all` 遇逾時即關閉 → 截斷並斷線。
    let out = Arc::new(Mutex::new(Vec::new()));
    let stream = SlowReaderStream {
        input: std::io::Cursor::new(b"{\"id\":1,\"method\":\"big\"}\n{\"id\":2,\"method\":\"a\"}\n".to_vec()),
        out: out.clone(),
        t0: Instant::now(),
        drain_after: Duration::from_millis(2600),
    };
    let stop = Arc::new(ConnStop::new());
    let h = new_h();
    let j = {
        let stop = stop.clone();
        std::thread::spawn(move || serve_connection(Box::new(stream), &*h, &stop))
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if out.lock().unwrap().iter().filter(|&&b| b == b'\n').count() >= 2 {
            break;
        }
        assert!(Instant::now() < deadline, "回應未完整寫出（已寫 {} bytes）", out.lock().unwrap().len());
        std::thread::sleep(Duration::from_millis(20));
    }
    stop.request();
    j.join().unwrap();
    let text = String::from_utf8(out.lock().unwrap().clone()).unwrap();
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].starts_with("{\"id\":1,\"ok\":true,\"blob\":\"") && lines[0].ends_with("\"}\n"));
    assert_eq!(lines[0].len(), 256 * 1024 + "{\"id\":1,\"ok\":true,\"blob\":\"\"}\n".len());
    assert_eq!(lines[1], "{\"id\":2,\"ok\":true}\n");
}

#[test]
fn stop_bounds_total_write_time_with_trickle_reader() {
    let _turn = huge_turn();
    // 審查 F06（High）：stop 後對「正在寫的回應」套用總期限 2 s（停止時刻起算），不因 client 持續少量讀取
    // 而一再重設。舊實作每次部分寫出重新計時 → stop 用完 5 s budget 仍未收斂。
    let h = new_h();
    let (server, port) = tcp_server(h.clone());
    let mut c = connect(port);
    c.write_all(b"{\"id\":1,\"method\":\"huge\"}\n").unwrap();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (first_tx, first_rx) = crossbeam_channel::bounded::<()>(1);
    let reader = {
        let done = done.clone();
        let mut c2 = c.try_clone().unwrap();
        c2.set_read_timeout(Some(Duration::from_secs(60))).unwrap();  // 覆蓋率插樁下，第一個位元組可能要等數秒的編碼
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 16 * 1024];
            while !done.load(Ordering::SeqCst) {
                match c2.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let _ = first_tx.try_send(());
                        std::thread::sleep(Duration::from_millis(200));
                    }
                }
            }
        })
    };
    // 等到回應真的開始傳送才停止：覆蓋率插樁下編碼這筆大回應就要數秒，那段時間不屬於「正在寫」。
    first_rx.recv_timeout(Duration::from_secs(60)).expect("讀取端應開始收到 huge 回應");
    let t0 = Instant::now();
    let converged = server.stop(Duration::from_secs(5));
    let took = t0.elapsed();
    done.store(true, Ordering::SeqCst);
    drop(c);
    let _ = reader.join();
    assert!(converged, "stop 未收斂（{took:?}）");
    assert!(took < Duration::from_millis(3500), "stop 耗時 {took:?}（總期限應為停止時刻 + 2 s）");
}

#[test]
fn stop_waits_for_in_handler_connection() {
    let h = new_h();
    let (server, port) = tcp_server(h.clone());
    let mut c = connect(port);
    c.write_all(b"{\"id\":1,\"method\":\"slow\"}\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.0.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "handler 未被呼叫");
        std::thread::sleep(Duration::from_millis(5));
    }
    let t0 = Instant::now();
    assert!(server.stop(Duration::from_secs(5)));
    assert!(t0.elapsed() >= Duration::from_millis(300), "stop 未等待 handler：{:?}", t0.elapsed());
    assert_eq!(read_line(&mut c).unwrap(), "{\"id\":1,\"ok\":true}\n");
}

/// 記憶體 listener：accept 從佇列取 server 端 MemStream，記錄已 accept 數。
struct MemListener {
    queue: Arc<Mutex<VecDeque<MemStream>>>,
    accepted: Arc<AtomicUsize>,
}
impl RpcListener for MemListener {
    fn accept(&mut self, timeout: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(s) = self.queue.lock().unwrap().pop_front() {
                self.accepted.fetch_add(1, Ordering::SeqCst);
                return Ok(Some(Box::new(s)));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn close(self: Box<Self>) {}
}

#[test]
fn connection_cap_128_pauses_accept() {
    let queue = Arc::new(Mutex::new(VecDeque::new()));
    let accepted = Arc::new(AtomicUsize::new(0));
    let mut clients = Vec::new();
    for _ in 0..129 {
        let (a, b) = MemStream::pair();
        queue.lock().unwrap().push_back(b);
        clients.push(a);
    }
    let listener = MemListener { queue: queue.clone(), accepted: accepted.clone() };
    let server = RpcServer::start(Box::new(listener), new_h());
    let deadline = Instant::now() + Duration::from_secs(5);
    while accepted.load(Ordering::SeqCst) < 128 {
        assert!(Instant::now() < deadline, "前 128 條未被 accept");
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(accepted.load(Ordering::SeqCst), 128, "第 129 條不得在前 128 條關閉前被 accept");
    assert_eq!(queue.lock().unwrap().len(), 1);
    drop(clients.remove(0)); // 關一條
    let deadline = Instant::now() + Duration::from_secs(5);
    while accepted.load(Ordering::SeqCst) < 129 {
        assert!(Instant::now() < deadline, "關一條後第 129 條未被接受");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(server.stop(Duration::from_secs(5)));
}

/// parity #73（B:A-103；RECORD spec-reconciliation §7 NC-08，Python 無上限）：真 socket 上第 129 條連線
/// 暫停 accept——不拒絕、不斷線；任一連線關閉後恢復並得到回應。
#[test]
fn rpc_accept_paused_at_128_connections() {
    let h = new_h();
    let (server, port) = tcp_server(h.clone());
    let mut conns = Vec::new();
    for i in 0..128 {
        let mut c = connect(port);
        c.write_all(format!("{{\"id\":{i},\"method\":\"ping\"}}\n").as_bytes()).unwrap();
        assert_eq!(read_line(&mut c).unwrap(), format!("{{\"id\":{i},\"ok\":true}}\n"));
        conns.push(c);
    }
    let mut extra = TcpStream::connect(("127.0.0.1", port)).expect("第 129 條 connect 不得被拒絕");
    extra.write_all(b"{\"id\":129,\"method\":\"ping\"}\n").unwrap();
    extra.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
    let mut b = [0u8; 1];
    match extra.read(&mut b) {
        Ok(0) => panic!("第 129 條不得被斷線"),
        Ok(_) => panic!("第 129 條不得在上限內被服務"),
        Err(e) => assert!(
            matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut),
            "預期讀逾時，得到 {e:?}"
        ),
    }
    drop(conns.remove(0));
    extra.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    assert_eq!(read_line(&mut extra).unwrap(), "{\"id\":129,\"ok\":true}\n");
    drop(conns);
    drop(extra);
    assert!(server.stop(Duration::from_secs(5)));
}

// ---------------------------------------------------------------------------
// P8 Task 12：`RpcServer::stop` 拆為 `stop_accept`（停止 accept、不等 handler）與 `join_handlers`（有界 join）
// ---------------------------------------------------------------------------

/// `file.push` 卡住直到 `release()`（上限 10 s，避免測試失敗時外洩 thread）；其餘方法立即回 ok。
struct Stall {
    entered: AtomicUsize,
    released: std::sync::atomic::AtomicBool,
}
impl Stall {
    fn new() -> Arc<Stall> {
        Arc::new(Stall { entered: AtomicUsize::new(0), released: std::sync::atomic::AtomicBool::new(false) })
    }
    fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
    }
    fn wait_entered(&self, n: usize) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.entered.load(Ordering::SeqCst) < n {
            assert!(Instant::now() < deadline, "handler 未被呼叫");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}
impl RpcHandler for Stall {
    fn call(&self, m: &str, _p: &PyDict) -> Result<PyDict, sw_proto::pycompat::PyErr> {
        if m == "file.push" {
            self.entered.fetch_add(1, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(10);
            while !self.released.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let mut d = PyDict::new();
        d.insert("ok", PyValue::Bool(true));
        Ok(d)
    }
    fn request_stop(&self) {}
}

#[test]
fn stop_accept_does_not_wait_for_handlers() {
    let _turn = huge_turn();
    let h = Stall::new();
    let (server, port) = tcp_server(h.clone());
    let mut c = connect(port);
    c.write_all(b"{\"id\":1,\"method\":\"file.push\"}\n").unwrap();
    h.wait_entered(1);
    let t0 = Instant::now();
    server.stop_accept();
    assert!(t0.elapsed() < Duration::from_millis(500), "stop_accept 不得等待進行中的 handler：{:?}", t0.elapsed());
    // listener 已關閉：新連線被拒。
    let deadline = Instant::now() + Duration::from_secs(2);
    while TcpStream::connect(("127.0.0.1", port)).is_ok() {
        assert!(Instant::now() < deadline, "stop_accept 後仍接受新連線");
        std::thread::sleep(Duration::from_millis(10));
    }
    // handler 收斂後 join 回空清單，且該筆回應照常寫出。
    h.release();
    assert_eq!(server.join_handlers(Instant::now() + Duration::from_secs(5)), Vec::<String>::new());
    assert_eq!(read_line(&mut c).unwrap(), "{\"id\":1,\"ok\":true}\n");
}

#[test]
fn join_handlers_returns_running_methods_at_deadline() {
    let h = Stall::new();
    let (server, port) = tcp_server(h.clone());
    let mut busy = connect(port);
    busy.write_all(b"{\"id\":1,\"method\":\"file.push\"}\n").unwrap();
    let mut idle = connect(port);
    idle.write_all(b"{\"id\":2,\"method\":\"ping\"}\n").unwrap();
    assert_eq!(read_line(&mut idle).unwrap(), "{\"id\":2,\"ok\":true}\n");
    h.wait_entered(1);
    server.stop_accept();
    let t0 = Instant::now();
    let pending = server.join_handlers(t0 + Duration::from_millis(300));
    let took = t0.elapsed();
    h.release();
    assert_eq!(pending, vec!["file.push".to_string()], "逾時回仍在執行的 method 清單（閒置連線不列入）");
    assert!(took >= Duration::from_millis(300), "不得提前放棄：{took:?}");
    assert!(took < Duration::from_millis(1500), "不得無界等待：{took:?}");
}

// ---------------------------------------------------------------------------
// 0.5.3 S1～S4：停止寫入總期限、分塊上限與無停止吞吐回歸
// ---------------------------------------------------------------------------

/// S1（情況 1）：讀取端每 50 ms 收 512 KiB（比 POSIX 100 ms / Windows 2 s send 逾時更快，
/// 每次 write 皆回 Ok(n)）；停止要求發出後仍須在停止時刻 + 2 s 內中止寫入並關閉連線。
#[test]
fn s1_stop_bounds_write_when_reader_drains_512kib_every_50ms() {
    let _turn = huge_turn();
    let h = new_h();
    let (server, port) = tcp_server(h.clone());
    let mut c = connect(port);
    c.write_all(b"{\"id\":1,\"method\":\"huge\"}\n").unwrap();
    let (first_tx, first_rx) = crossbeam_channel::bounded::<()>(1);
    let reader = {
        let mut c2 = c.try_clone().unwrap();
        c2.set_read_timeout(Some(Duration::from_secs(60))).unwrap();  // 覆蓋率插樁下，第一個位元組可能要等數秒的編碼
        std::thread::spawn(move || -> usize {
            let mut total = 0usize;
            let mut buf = vec![0u8; 64 * 1024];
            let mut signalled = false;
            loop {
                let mut batch = 0usize;
                while batch < 512 * 1024 {
                    match c2.read(&mut buf) {
                        Ok(0) => return total,
                        Ok(n) => {
                            total += n;
                            batch += n;
                            if !signalled {
                                signalled = true;
                                let _ = first_tx.send(());
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => return total,
                    }
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })
    };
    first_rx
        .recv_timeout(Duration::from_secs(60))
        .expect("讀取端應開始收到 huge 回應");
    let t0 = Instant::now();
    let converged = server.stop(Duration::from_secs(5));
    let took = t0.elapsed();
    let received = reader.join().expect("reader thread");
    drop(c);
    assert!(converged, "S1：50 ms / 512 KiB 慢讀下 stop 須收斂（耗時 {took:?}，已收 {received} bytes）");
    assert!(
        took < Duration::from_millis(3200),
        "S1：stop 耗時 {took:?} 超出停止時刻 + 2 s 期限（已收 {received} bytes）"
    );
    assert!(
        received > 0 && received < 48 * 1024 * 1024,
        "S1：期限到應關閉連線而非寫完整筆 48 MiB（實收 {received} bytes）"
    );
}

/// S1（情況 2）：讀取端完全不收，停止要求發出後在停止時刻 + 2 s 內收斂並關閉連線。
/// 先等到伺服器端實際遇到寫入背壓才發停止（V053-04c1eff-2），確保期限是對「已被擋住的寫入」生效。
#[test]
fn s1_stop_bounds_write_when_reader_never_reads() {
    let _turn = huge_turn();
    let h = new_h();
    let (server, port, backpressure) = tcp_server_with_backpressure_events(h.clone());
    let mut c = connect(port);
    c.write_all(b"{\"id\":1,\"method\":\"huge\"}\n").unwrap();
    backpressure
        .recv_timeout(Duration::from_secs(60))
        .expect("S1：48 MiB 回應在讀取端不收時，伺服器端必須遇到寫入背壓");
    let t0 = Instant::now();
    let converged = server.stop(Duration::from_secs(5));
    let took = t0.elapsed();
    assert!(converged, "S1：讀取端完全不收時 stop 須收斂（{took:?}）");
    assert!(
        took < Duration::from_millis(3200),
        "S1：讀取端完全不收時 stop 耗時 {took:?} 超出停止時刻 + 2 s"
    );
    // 伺服器端已關閉連線：把核心緩衝讀完必須以 EOF（或連線重設）結束，不得是讀取逾時；總量遠小於 48 MiB。
    c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut drained = 0usize;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match c.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => drained += n,
            Err(e) if matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
            ) => break,
            Err(e) => panic!("S1：伺服器應關閉連線（EOF／重設），實際 {e:?}（已收 {drained} bytes）"),
        }
    }
    assert!(
        drained < 48 * 1024 * 1024,
        "S1：完全不收時伺服器應中止寫入並關線（實收 {drained} bytes）"
    );
}

/// S1（情況 3）：讀取端正常全速讀取時，停止要求發出後進行中的回應完整送達後才關閉連線。
#[test]
fn s1_stop_allows_normal_reader_to_receive_complete_response() {
    let _turn = huge_turn();
    let h = new_h();
    let (server, port) = tcp_server(h.clone());
    let mut c = connect(port);
    c.write_all(b"{\"id\":1,\"method\":\"big\"}\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.0.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "handler 未被呼叫");
        std::thread::sleep(Duration::from_millis(5));
    }
    let reader = {
        let mut c2 = c.try_clone().unwrap();
        c2.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        std::thread::spawn(move || -> String { read_line(&mut c2).expect("讀取完整回應") })
    };
    assert!(server.stop(Duration::from_secs(5)), "正常讀取端下 stop 應收斂");
    let line = reader.join().expect("reader thread");
    drop(c);
    assert!(line.starts_with("{\"id\":1,\"ok\":true,\"blob\":\"") && line.ends_with("\"}\n"));
    assert_eq!(line.len(), 256 * 1024 + "{\"id\":1,\"ok\":true,\"blob\":\"\"}\n".len());
}

/// 寫出第一批位元組時立即觸發 `ConnStop::request()`，且每次最多寫 4 bytes（迫使回應跨多次 write），
/// 驗證 S2：停止要求發出當下正在寫出的 `daemon.stop` 回應仍在 +2 s 期限內完整送達。
struct StopOnFirstWriteStream {
    inner: MemStream,
    stop: Arc<ConnStop>,
    triggered: bool,
}
impl Read for StopOnFirstWriteStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}
impl Write for StopOnFirstWriteStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let chunk = &buf[..buf.len().min(4)];
        let n = self.inner.write(chunk)?;
        if !self.triggered && n > 0 {
            self.triggered = true;
            self.stop.request();
        }
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}
impl RpcServerStream for StopOnFirstWriteStream {
    fn shutdown_read(&mut self) -> PalResult<()> {
        self.inner.shutdown_read()
    }
    fn set_read_timeout(&mut self, d: Option<Duration>) -> PalResult<()> {
        self.inner.set_read_timeout(d)
    }
}

/// S2：停止要求發出當下正在回 `daemon.stop`（以及同時進行中的一般回應），期限內寫得完者須完整送達。
#[test]
fn s2_in_flight_daemon_stop_reply_delivered_completely_within_budget() {
    let _turn = huge_turn();
    // 1. 確定性驗證：寫出 daemon.stop 回應中途（寫完前 4 bytes）即觸發 ConnStop::request()，整筆回應仍完整送達。
    let (mut client, server_end) = MemStream::pair();
    let stop = Arc::new(ConnStop::new());
    let h = new_h();
    let h2 = h.clone();
    let stop2 = stop.clone();
    let stream = StopOnFirstWriteStream {
        inner: server_end,
        stop: stop.clone(),
        triggered: false,
    };
    let j = std::thread::spawn(move || serve_connection(Box::new(stream), &*h2, &stop2));
    client
        .write_all(b"{\"id\":42,\"method\":\"daemon.stop\"}\n")
        .unwrap();
    client.close_write();
    let mut out = Vec::new();
    client.read_to_end(&mut out).unwrap();
    j.join().unwrap();
    assert!(stop.is_stopping(), "前提：寫出中途已觸發停止旗標");
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "{\"id\":42,\"ok\":true,\"stopping\":true}\n",
        "S2：停止當下正在回 daemon.stop 仍須完整送達"
    );
    assert_eq!(*h.0.lock().unwrap(), vec!["<stop>"]);

    // 2. 真 TCP loopback：進行中 slow handler 與另一條 daemon.stop 並發，兩筆回應都完整送達。
    let h_tcp = new_h();
    let (server, port) = tcp_server(h_tcp.clone());
    let mut c_slow = connect(port);
    let mut c_stop = connect(port);
    c_slow.write_all(b"{\"id\":1,\"method\":\"slow\"}\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while h_tcp.0.lock().unwrap().is_empty() {
        assert!(Instant::now() < deadline, "slow handler 未被呼叫");
        std::thread::sleep(Duration::from_millis(5));
    }
    c_stop
        .write_all(b"{\"id\":2,\"method\":\"daemon.stop\"}\n")
        .unwrap();
    assert_eq!(
        read_line(&mut c_stop).unwrap(),
        "{\"id\":2,\"ok\":true,\"stopping\":true}\n",
        "S2：daemon.stop 回應須完整送達"
    );
    assert!(server.stop(Duration::from_secs(5)), "S2：stop 須等進行中回應寫完並收斂");
    assert_eq!(
        read_line(&mut c_slow).unwrap(),
        "{\"id\":1,\"ok\":true}\n",
        "S2：進行中回應在期限內寫得完須完整送達"
    );
}

/// S4：沒有停止要求時，慢速客戶端（延遲 > 2 s 才開始讀）不截斷、同連線續用，且 48 MiB 大回應完整送達、吞吐不劣化。
#[test]
fn s4_unstopped_slow_reader_and_large_response_keep_behavior_and_throughput() {
    let _turn = huge_turn();
    let h = new_h();
    let (server, port, backpressure) = tcp_server_with_backpressure_events(h.clone());

    // 1. 無停止要求下的慢速客戶端：48 MiB 回應遠大於 loopback 收送緩衝，伺服器端必然遇到寫入背壓；
    //    確認背壓事件後讓客戶端再停讀 2.4 s（大於舊 Windows SO_SNDTIMEO = 2 s），之後必須完整收到回應，
    //    且同連線後續 ping 照常回應（V053-04c1eff-2：以事件而非固定睡眠建立「送端確實被擋住」的前提）。
    let mut slow_c = connect(port);
    slow_c.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    slow_c
        .write_all(b"{\"id\":1,\"method\":\"huge\"}\n{\"id\":2,\"method\":\"ping\"}\n")
        .unwrap();
    backpressure
        .recv_timeout(Duration::from_secs(60))
        .expect("S4：慢讀客戶端下伺服器端必須先遇到寫入背壓");
    std::thread::sleep(Duration::from_millis(2400));
    // 48 MiB 單行不能逐位元組讀：改用大緩衝 BufRead。
    let mut slow_reader = std::io::BufReader::with_capacity(256 * 1024, slow_c);
    let mut l1 = String::new();
    std::io::BufRead::read_line(&mut slow_reader, &mut l1)
        .expect("S4：無停止要求下超過 2 s 慢讀不得截斷");
    let mut l2 = String::new();
    std::io::BufRead::read_line(&mut slow_reader, &mut l2)
        .expect("S4：慢讀後同連線後續請求照常回應");
    assert!(l1.starts_with("{\"id\":1,\"ok\":true,\"blob\":\"") && l1.ends_with("\"}\n"));
    assert_eq!(l1.len(), 48 * 1024 * 1024 + "{\"id\":1,\"ok\":true,\"blob\":\"\"}\n".len());
    assert_eq!(l2, "{\"id\":2,\"ok\":true}\n");
    drop(slow_reader);

    // 2. 無停止要求下的 48 MiB 大回應完整送達與耗時觀測。
    let mut fast_c = connect(port);
    fast_c.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let t0 = Instant::now();
    fast_c.write_all(b"{\"id\":3,\"method\":\"huge\"}\n").unwrap();
    let mut received = Vec::with_capacity(48 * 1024 * 1024 + 64);
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = fast_c.read(&mut buf).expect("讀取 48 MiB 回應");
        assert!(n > 0, "48 MiB 回應不應提早 EOF（已收 {} bytes）", received.len());
        received.extend_from_slice(&buf[..n]);
        if received.ends_with(b"\n") {
            break;
        }
    }
    let elapsed = t0.elapsed();
    let expected_len = 48 * 1024 * 1024 + "{\"id\":3,\"ok\":true,\"blob\":\"\"}\n".len();
    assert_eq!(received.len(), expected_len, "S4：48 MiB 回應位元組數須完全吻合");
    assert!(received.starts_with(b"{\"id\":3,\"ok\":true,\"blob\":\""));
    assert!(received.ends_with(b"\"}\n"));
    eprintln!("[S4 huge 48 MiB loopback elapsed={elapsed:?}]");
    drop(fast_c);
    assert!(server.stop(Duration::from_secs(5)));
}

// ---------------------------------------------------------------------------
// 0.5.3 R1～R3：停止超過 2 秒後才完成的回應（至少嘗試送一次；送不完一次即關線）
// ---------------------------------------------------------------------------

/// 單一連線的伺服端寫入次數、已寫位元組與首次寫入時刻統計（供真 TCP 案例精確核對 R1／R2）。
struct ConnWriteAudit {
    write_calls: AtomicUsize,
    bytes_written: AtomicUsize,
    first_write_at: Mutex<Option<Instant>>,
}

/// 首次寫入閘門：每條連線在第一次 `write` 前先登記「已進入寫入」並等待放行，
/// 讓測試能要求「全部連線同時卡在首次寫入」才放行，藉此區分並行與（共用鎖）串行的寫入實作。
struct WriteGate {
    arrived: AtomicUsize,
    open: std::sync::atomic::AtomicBool,
}
impl WriteGate {
    fn new() -> Arc<WriteGate> {
        Arc::new(WriteGate {
            arrived: AtomicUsize::new(0),
            open: std::sync::atomic::AtomicBool::new(false),
        })
    }
    fn open(&self) {
        self.open.store(true, Ordering::SeqCst);
    }
    /// 有界等待至少 `n` 條連線進入首次寫入；回傳是否達成（不達成時由呼叫端在斷言前先放行清理）。
    fn wait_arrived(&self, n: usize, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while self.arrived.load(Ordering::SeqCst) < n {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }
    /// 進入首次寫入：登記後只等測試端開閘，不自行逾時通行（測試端的等待有界，離開時由 [`GateOpenOnDrop`] 一律開閘）。
    fn enter_and_wait(&self) {
        self.arrived.fetch_add(1, Ordering::SeqCst);
        while !self.open.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}
/// 離開測試（含 panic）時一律放行閘門，確保伺服端執行緒不被卡住。
struct GateOpenOnDrop(Arc<WriteGate>);
impl Drop for GateOpenOnDrop {
    fn drop(&mut self) {
        self.0.open();
    }
}

struct WriteAuditStream {
    inner: Box<dyn RpcServerStream>,
    audit: Arc<ConnWriteAudit>,
    gate: Option<Arc<WriteGate>>,
}
impl Read for WriteAuditStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}
impl Write for WriteAuditStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.audit.write_calls.fetch_add(1, Ordering::SeqCst) == 0 {
            if let Some(gate) = &self.gate {
                gate.enter_and_wait();
            }
            *self.audit.first_write_at.lock().unwrap() = Some(Instant::now());
        }
        let result = self.inner.write(buf);
        if let Ok(n) = result {
            self.audit.bytes_written.fetch_add(n, Ordering::SeqCst);
        }
        result
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}
impl RpcServerStream for WriteAuditStream {
    fn shutdown_read(&mut self) -> PalResult<()> {
        self.inner.shutdown_read()
    }
    fn set_read_timeout(&mut self, d: Option<Duration>) -> PalResult<()> {
        self.inner.set_read_timeout(d)
    }
}

struct WriteAuditListener {
    inner: Box<dyn RpcListener>,
    audits: Arc<Mutex<Vec<Arc<ConnWriteAudit>>>>,
    gate: Option<Arc<WriteGate>>,
}
impl RpcListener for WriteAuditListener {
    fn accept(&mut self, timeout: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>> {
        Ok(self.inner.accept(timeout)?.map(|inner| {
            let audit = Arc::new(ConnWriteAudit {
                write_calls: AtomicUsize::new(0),
                bytes_written: AtomicUsize::new(0),
                first_write_at: Mutex::new(None),
            });
            self.audits.lock().unwrap().push(Arc::clone(&audit));
            Box::new(WriteAuditStream { inner, audit, gate: self.gate.clone() }) as Box<dyn RpcServerStream>
        }))
    }
    fn close(self: Box<Self>) {
        self.inner.close();
    }
}

fn tcp_server_with_write_audits(
    handler: Arc<dyn RpcHandler>,
) -> (RpcServer, u16, Arc<Mutex<Vec<Arc<ConnWriteAudit>>>>) {
    tcp_server_with_gated_write_audits(handler, None)
}

fn tcp_server_with_gated_write_audits(
    handler: Arc<dyn RpcHandler>,
    gate: Option<Arc<WriteGate>>,
) -> (RpcServer, u16, Arc<Mutex<Vec<Arc<ConnWriteAudit>>>>) {
    let port = free_port();
    let ep = EndpointSpec::Tcp { host: "127.0.0.1".into(), port };
    let opts = ListenOptions { mode: 0o660, group: None, ensure_dir_mode: None };
    let listener = sw_pal::native().rpc_listen.bind(&ep, &opts).expect("bind tcp loopback");
    let audits = Arc::new(Mutex::new(Vec::new()));
    let listener = Box::new(WriteAuditListener {
        inner: listener,
        audits: Arc::clone(&audits),
        gate,
    });
    (RpcServer::start(listener, handler), port, audits)
}

/// 可控放行的 handler：紀錄所有被呼叫的 method，並依方法回傳小回應或指定大小的大回應。
struct DelayedReplyHandler {
    entered: AtomicUsize,
    released: std::sync::atomic::AtomicBool,
    calls: Mutex<Vec<String>>,
    blob_len: usize,
}
impl DelayedReplyHandler {
    fn new(blob_len: usize) -> Arc<DelayedReplyHandler> {
        Arc::new(DelayedReplyHandler {
            entered: AtomicUsize::new(0),
            released: std::sync::atomic::AtomicBool::new(false),
            calls: Mutex::new(Vec::new()),
            blob_len,
        })
    }
    fn wait_entered(&self, n: usize) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while self.entered.load(Ordering::SeqCst) < n {
            assert!(Instant::now() < deadline, "handler 未全部進入（預期 {n}）");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn release(&self) {
        self.released.store(true, Ordering::SeqCst);
    }
}
impl RpcHandler for DelayedReplyHandler {
    fn call(&self, m: &str, _p: &PyDict) -> Result<PyDict, sw_proto::pycompat::PyErr> {
        self.calls.lock().unwrap().push(m.to_string());
        if m == "stall" {
            self.entered.fetch_add(1, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(15);
            while !self.released.load(Ordering::SeqCst) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let mut d = PyDict::new();
        d.insert("ok", PyValue::Bool(true));
        if m == "stall" && self.blob_len > 0 {
            d.insert("blob", PyValue::Str("z".repeat(self.blob_len)));
        }
        Ok(d)
    }
    fn request_stop(&self) {}
}

/// 讀取對端直到連線關閉（EOF 或重設），確認不是讀取逾時，並回傳已收總位元組數。
fn drain_until_closed(c: &mut TcpStream) -> usize {
    c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut drained = 0usize;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match c.read(&mut buf) {
            Ok(0) => return drained,
            Ok(n) => drained += n,
            Err(e) if matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
            ) => return drained,
            Err(e) => panic!("預期伺服器關閉連線（EOF／重設），實際 {e:?}（已收 {drained} bytes）"),
        }
    }
}

/// R1＋R3：handler 在停止後 2.5 秒才完成（已超過 STOP_WRITE_BUDGET = 2 s），小回應仍完整送達；
/// 同一連線排在後面的第二筆請求不得再被處理。
#[test]
fn r1_small_response_delivered_when_handler_finishes_past_stop_deadline() {
    let _turn = huge_turn();
    let h = DelayedReplyHandler::new(0);
    let (server, port) = tcp_server(h.clone());
    let mut c = connect(port);
    // 預先管線送入兩筆：第一筆停在 handler，第二筆不得在停止後被處理（R3）。
    c.write_all(b"{\"id\":1,\"method\":\"stall\"}\n{\"id\":2,\"method\":\"ping\"}\n")
        .unwrap();
    h.wait_entered(1);
    server.stop_accept();
    // 故意等待超過停止期限（2.5 s > 2 s）。
    std::thread::sleep(Duration::from_millis(2500));
    h.release();
    assert_eq!(
        server.join_handlers(Instant::now() + Duration::from_secs(5)),
        Vec::<String>::new(),
        "R1：小回應寫出後連線須正常收斂"
    );
    let mut out = Vec::new();
    c.read_to_end(&mut out).expect("讀取完整回應與 EOF");
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "{\"id\":1,\"ok\":true}\n",
        "R1：停止後 2.5 秒才完成的小回應必須完整送達，且不得夾帶第二筆回應"
    );
    assert_eq!(
        *h.calls.lock().unwrap(),
        vec!["stall".to_string()],
        "R3：同一連線在停止後不得再處理下一個要求"
    );
}

/// R2：讀取端完全不收、handler 在停止後 2.5 秒才完成 4 MiB 大回應（64× WRITE_CHUNK_MAX）：
/// 仍嘗試送出一次（≤ WRITE_CHUNK_MAX），送不完立即關線，不得續寫整筆回應或無界等待。
#[test]
fn r2_large_response_past_stop_deadline_closes_after_single_write_when_peer_never_reads() {
    let _turn = huge_turn();
    let blob_len = 4 * 1024 * 1024;
    let h = DelayedReplyHandler::new(blob_len);
    let (server, port, audits) = tcp_server_with_write_audits(h.clone());
    let mut c = connect(port);
    c.write_all(b"{\"id\":1,\"method\":\"stall\"}\n").unwrap();
    h.wait_entered(1);
    server.stop_accept();
    std::thread::sleep(Duration::from_millis(2500));
    let t_release = Instant::now();
    h.release();
    let pending = server.join_handlers(t_release + Duration::from_secs(5));
    let joined_at = Instant::now();
    assert!(pending.is_empty(), "R2：大回應一次嘗試後須立即關線收斂：{pending:?}");
    let audit = {
        let guard = audits.lock().unwrap();
        assert_eq!(guard.len(), 1);
        Arc::clone(&guard[0])
    };
    assert_eq!(
        audit.write_calls.load(Ordering::SeqCst),
        1,
        "R2：期限已過時必須恰好嘗試 1 次寫入即關線"
    );
    let first_write = audit
        .first_write_at
        .lock()
        .unwrap()
        .expect("應已記錄首次寫入時刻");
    let write_to_close = joined_at.saturating_duration_since(first_write);
    assert!(
        write_to_close < Duration::from_secs(1),
        "R2：期限已過時一筆大回應最多再用一次寫入（≤ 100 ms），實測首次寫入至關線耗時 {write_to_close:?}"
    );
    let written = audit.bytes_written.load(Ordering::SeqCst);
    assert!(
        written > 0 && written <= WRITE_CHUNK_MAX,
        "R2：單次寫入不得超過 WRITE_CHUNK_MAX（{WRITE_CHUNK_MAX}），實寫 {written} bytes"
    );
    let drained = drain_until_closed(&mut c);
    assert!(
        drained <= WRITE_CHUNK_MAX && drained < blob_len,
        "R2：客戶端收到不超過一塊即見連線關閉（實收 {drained} bytes）"
    );
}

/// R2（多連線）：多條連線同時在停止後 2.5 秒完成大回應（各 256 KiB＝4× WRITE_CHUNK_MAX）且對端皆不收，
/// 各連線並行只嘗試一次即關線，停止總耗時維持有界、不隨連線數線性累積。
#[test]
fn r2_multiple_connections_large_responses_past_stop_deadline_remain_bounded() {
    let _turn = huge_turn();
    const CONNS: usize = 8;
    let blob_len = 256 * 1024;
    let h = DelayedReplyHandler::new(blob_len);
    let (server, port, audits) = tcp_server_with_write_audits(h.clone());
    let mut clients = Vec::with_capacity(CONNS);
    for i in 0..CONNS {
        let mut c = connect(port);
        c.write_all(format!("{{\"id\":{i},\"method\":\"stall\"}}\n").as_bytes())
            .unwrap();
        clients.push(c);
    }
    h.wait_entered(CONNS);
    server.stop_accept();
    std::thread::sleep(Duration::from_millis(2500));
    let t_release = Instant::now();
    h.release();
    let pending = server.join_handlers(t_release + Duration::from_secs(5));
    let joined_at = Instant::now();
    assert!(pending.is_empty(), "R2（多連線）：所有連線須在單次嘗試後收斂：{pending:?}");
    let list: Vec<Arc<ConnWriteAudit>> = audits.lock().unwrap().clone();
    assert_eq!(list.len(), CONNS);
    let mut earliest_write: Option<Instant> = None;
    for (i, audit) in list.iter().enumerate() {
        assert_eq!(
            audit.write_calls.load(Ordering::SeqCst),
            1,
            "R2（多連線）：第 {i} 條連線必須恰好嘗試 1 次寫入"
        );
        let first = audit
            .first_write_at
            .lock()
            .unwrap()
            .expect("每條連線皆應記錄首次寫入時刻");
        earliest_write = Some(match earliest_write {
            Some(prev) => prev.min(first),
            None => first,
        });
        let written = audit.bytes_written.load(Ordering::SeqCst);
        assert!(
            written > 0 && written <= WRITE_CHUNK_MAX,
            "R2（多連線）：第 {i} 條連線單次寫出須在 1..={WRITE_CHUNK_MAX}，實寫 {written} bytes"
        );
    }
    let write_to_close = joined_at.saturating_duration_since(earliest_write.unwrap());
    assert!(
        write_to_close < Duration::from_secs(1),
        "R2（多連線）：{CONNS} 條大回應連線須並行於單次寫入後收斂，實測首寫至全數收斂耗時 {write_to_close:?}"
    );
    for (i, c) in clients.iter_mut().enumerate() {
        let drained = drain_until_closed(c);
        assert!(
            drained <= WRITE_CHUNK_MAX && drained < blob_len,
            "R2（多連線）：第 {i} 條連線收量須 ≤ {WRITE_CHUNK_MAX} 並見關線（實收 {drained} bytes）"
        );
    }
}

/// R2（多連線並行）：各連線的寫入互不等待。以首次寫入閘門要求「還沒放行任何一條時，全部連線都已進入首次寫入」，
/// 區分並行與以共用鎖串行的實作；整段收尾的耗時由上一支不經閘門的案例核對。
#[test]
fn r2_multiple_connections_enter_first_write_in_parallel() {
    let _turn = huge_turn();
    const CONNS: usize = 8;
    let h = DelayedReplyHandler::new(256 * 1024);
    let gate = WriteGate::new();
    let _open_on_exit = GateOpenOnDrop(Arc::clone(&gate));
    let (server, port, audits) = tcp_server_with_gated_write_audits(h.clone(), Some(Arc::clone(&gate)));
    let mut clients = Vec::with_capacity(CONNS);
    for i in 0..CONNS {
        let mut c = connect(port);
        c.write_all(format!("{{\"id\":{i},\"method\":\"stall\"}}\n").as_bytes())
            .unwrap();
        clients.push(c);
    }
    h.wait_entered(CONNS);
    server.stop_accept();
    std::thread::sleep(Duration::from_millis(2500));
    h.release();
    // 閘門只由這裡（或離開測試時的守衛）打開，worker 不會自行通行，所以抵達數就是同時停在首次寫入的連線數。
    let all_arrived = gate.wait_arrived(CONNS, Duration::from_secs(5));
    let arrived = gate.arrived.load(Ordering::SeqCst);
    gate.open();
    assert!(all_arrived, "{CONNS} 條連線須同時進入首次寫入，實際僅 {arrived} 條（疑似寫入被串行化）");
    let pending = server.join_handlers(Instant::now() + Duration::from_secs(5));
    assert!(pending.is_empty(), "放行後所有連線須收斂：{pending:?}");
    for (i, audit) in audits.lock().unwrap().iter().enumerate() {
        assert_eq!(audit.write_calls.load(Ordering::SeqCst), 1, "第 {i} 條連線必須恰好嘗試 1 次寫入");
    }
}
