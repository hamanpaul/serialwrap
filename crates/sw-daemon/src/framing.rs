//! RPC 連線 framing 與 acceptor／連線 thread（arch §6.2，對應 Python `serve_connection`；P5-T17）。
//!
//! 行為逐項對齊 `sw_core/rpc_posix.py::serve_connection`：
//! - 逐行讀取（`asyncio.StreamReader.readline`，limit 65536）：`\n` 之前的內容超過 [`MAX_LINE_BYTES`] →
//!   不回應並關閉連線（含同連線後續請求）；EOF 前的殘行（無 `\n`）仍視為一行處理。
//! - `bytes.strip()` 後為空略過；`decode("utf-8", errors="replace")` → `json.loads`；
//!   `JSONDecodeError` → `RPC_EARLY` 格式的 `INVALID_JSON`；非 dict → `INVALID_REQUEST`；
//!   深度超限（Python `RecursionError`）→ 例外逸出、不回應並關閉。
//! - `method` 非 str → `INVALID_METHOD`；`params` 非 dict → `{}`；handler 例外／panic → `EXCEPTION`。
//! - 回應 `{"id": id}` 依序併入 result（`RPC_WIRE` 格式）；`daemon.stop` 先寫回應再 `request_stop()`
//!   （Python `_rpc_after_write` 位於 `finally`：寫失敗也會呼叫）。
//! - 同連線依序處理（允許 pipelining）。

use std::io::ErrorKind;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sw_core::daemon_log::{Code, Level};
use sw_core::dlog;
use sw_pal::traits::{PalResult, RpcListener, RpcServerStream};
use sw_pal::rpc_transport::RpcWake;
use sw_proto::pycompat::{decode_utf8_replace, PyErr};
use sw_proto::pyjson::{self, JsonError, PyDict, PyValue, RPC_EARLY, RPC_WIRE};

/// 分派介面（由 `service.rs` 的 `ServiceHandler` 實作）。
pub trait RpcHandler: Send + Sync {
    fn call(&self, method: &str, params: &PyDict) -> Result<PyDict, PyErr>;
    fn request_stop(&self);
    /// P8 Task 14：SC-11 交接停止（`daemon.handoff_stop` 與 `daemon.stop` 同層攔截）；預設與一般 method 相同分派。
    fn handoff_stop(&self, params: &PyDict) -> Result<PyDict, PyErr> {
        self.call("daemon.handoff_stop", params)
    }
    /// P8 Task 14：交接成立後於排空窗口結束時停止（預設立即停止）。
    fn request_stop_after(&self, _delay: Duration) {
        self.request_stop();
    }
    /// 大量讀回的背景擷取內容已寫出並釋放，可把配置器留著的空頁還給系統。預設不做事。
    fn read_back_released(&self) {}
}

/// P8 Task 14：`daemon.handoff_stop` 成功回覆後的有界排空窗口（Python `sw_core/daemon.py` `HANDOFF_DRAIN_GRACE_S`＝3.0）。
/// 窗口內監聽保留：有副作用的請求回 `FLUSHED_BY_SHUTDOWN`＋`reason:"handoff_frozen"`、`health.ping` 仍回應；窗口結束才
/// 進入與 `daemon.stop` 相同的停止序。須明顯小於 CLI `wait_handoff_gone` 的 10 秒等待上限。
pub const HANDOFF_DRAIN_GRACE: Duration = Duration::from_secs(3);

/// 請求行上限（內容不含 `\n`；超過斷線不回應，RPC-H-02；`contracts/golden/rpc/line_limit.json` 的 `max_ok_bytes`）。
pub const MAX_LINE_BYTES: usize = 65_536;

/// 連線數上限：達上限時 acceptor 暫停 accept（不拒絕、不斷線；NC-08，Python 無上限）。
pub const MAX_CONNECTIONS: usize = 128;

/// accept／建立通知失敗時的可中斷退避；不是正常閒置輪詢。
const ACCEPT_RETRY: Duration = Duration::from_millis(50);

/// stop 後「正在寫出的回應」的總期限（停止時刻起算；計畫 Task 17 Produces ③）。平時寫入不設期限
/// （Python `writer.drain()` 無逾時；審查 F06）。PAL 只設短輪詢的 send 逾時，讓寫迴圈能定期檢查停止旗標。
///
/// 期限語意（V053-04c1eff-1 裁決＋R1／R2 編排者裁決）：
/// - R1：每一筆已進入寫出的回應不論停止期限到了沒有，都至少嘗試送一次；`write_line_with` 迴圈開頭的
///   期限檢查只從第二次嘗試起適用，因此停止超過 2 s 後才完成的小回應（≤ [`WRITE_CHUNK_MAX`]）仍能一次送達。
/// - R2：期限已過時，一筆回應最多再用一次寫入嘗試（單次上限 [`WRITE_CHUNK_MAX`]＝64 KiB，緩衝已滿時
///   POSIX `SO_SNDTIMEO`＝100 ms、Windows 一次 `WSAPoll` 短輪詢＝100 ms），送不完即關線；多條連線各有獨立
///   thread 並行收尾，並受 `join_handlers(deadline)` 的外層期限約束，不隨連線數線性累積。
/// - 期限內已在寫出者，最壞於期限前一刻進入一次 100 ms 短輪詢，故最壞耗時約「停止時刻 + 2.1 s」（測試容差以此為準）。
pub const STOP_WRITE_BUDGET: Duration = Duration::from_secs(2);

/// 單次 `stream.write` 分塊上限（S1／S3）：避免單次送出數十 MiB 回應時，因對端持續慢讀使阻塞寫入
/// 跨過 [`STOP_WRITE_BUDGET`]；64 KiB 讓迴圈每寫出一小塊即重檢停止期限，同時平時大回應吞吐幾乎零損耗（S4）。
pub const WRITE_CHUNK_MAX: usize = 64 * 1024;

/// 連線停止旗標與「本連線是否正在 handler 內」（stop 時的分級關閉依據）。
pub struct ConnStop {
    wake: Arc<RpcWake>,
    stopping: AtomicBool,
    in_handler: AtomicBool,
    stopped_at: Mutex<Option<Instant>>,
    /// 目前 handler 處理中的 method（呼叫 handler 到回應寫出為止；`join_handlers` 逾時回報用，P8 Task 12）。
    method: Mutex<Option<String>>,
    /// issue 171（L5／L7）：建立時讀一次 DEBUG 是否啟用；同連線的每筆請求不再讀等級。
    log_debug: bool,
}

impl ConnStop {
    /// 建立停止旗標（測試與 `RpcServer` 共用同一個實例）。
    pub fn new() -> ConnStop {
        Self::try_new().expect("建立 RPC 連線停止通知")
    }

    fn try_new() -> PalResult<ConnStop> {
        Ok(ConnStop {
            wake: RpcWake::new()?,
            stopping: AtomicBool::new(false),
            in_handler: AtomicBool::new(false),
            stopped_at: Mutex::new(None),
            method: Mutex::new(None),
            log_debug: sw_core::daemon_log::enabled(Level::Debug),
        })
    }

    /// 要求本連線結束：閒置／半行時讀迴圈醒來即結束；handler 內的請求寫完回應後結束（寫出總期限
    /// [`STOP_WRITE_BUDGET`]，自第一次要求停止起算；期限已過時仍至少嘗試送一次，送不完即關線，見 R1／R2）。
    pub fn request(&self) {
        self.request_at(Instant::now());
    }

    fn request_at(&self, when: Instant) {
        let mut at = self.stopped_at.lock().unwrap_or_else(|e| e.into_inner());
        if at.is_none() {
            *at = Some(when);
        }
        self.stopping.store(true, Ordering::SeqCst);
        self.wake.notify();
    }

    /// 停止後寫出回應的期限；未要求停止時為 `None`（不設期限）。
    fn write_deadline(&self) -> Option<Instant> {
        if !self.is_stopping() {
            return None;
        }
        self.stopped_at
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|at| at + STOP_WRITE_BUDGET)
    }

    /// 是否已要求停止。
    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }

    /// 本連線目前是否正在處理一筆請求（handler 呼叫到回應寫出為止）。
    pub fn in_handler(&self) -> bool {
        self.in_handler.load(Ordering::SeqCst)
    }

    /// 目前 handler 處理中的 method（無則 `None`）。
    pub fn current_method(&self) -> Option<String> {
        self.method.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 本連線是否寫 DEBUG 記錄（建立時決定）。
    pub fn log_debug(&self) -> bool {
        self.log_debug
    }

    fn set_method(&self, method: Option<&str>) {
        *self.method.lock().unwrap_or_else(|e| e.into_inner()) = method.map(str::to_string);
    }
}

impl Default for ConnStop {
    fn default() -> Self {
        ConnStop::new()
    }
}

/// 單行處理結果。
enum LineOutcome {
    /// 繼續讀下一行。
    Continue,
    /// 關閉連線（寫失敗或 Python 例外逸出）。
    Close,
}

/// Python `bytes.strip()`（`b" \t\n\r\x0b\x0c"`）。
fn trim_py_bytes(b: &[u8]) -> &[u8] {
    let is_ws = |c: &u8| matches!(*c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
    let start = b.iter().position(|c| !is_ws(c)).unwrap_or(b.len());
    let end = b.iter().rposition(|c| !is_ws(c)).map_or(start, |i| i + 1);
    &b[start..end]
}

fn early_error(code: &str) -> Vec<u8> {
    let mut d = PyDict::new();
    d.insert("ok", PyValue::Bool(false));
    d.insert("error_code", PyValue::from(code));
    let mut out = pyjson::dumps_dict(&d, &RPC_EARLY).into_bytes();
    out.push(b'\n');
    out
}

fn wire(d: &PyDict) -> Vec<u8> {
    let mut out = pyjson::dumps_dict(d, &RPC_WIRE).into_bytes();
    out.push(b'\n');
    out
}

/// 寫出一整行。PAL 的短輪詢 send 逾時（`WouldBlock`／可重試的 `TimedOut`）不是失敗：未要求停止時持續重試
/// （Python `drain()` 無逾時），要求停止後以「停止時刻 + 2 s」為總期限；每筆回應至少嘗試送一次（R1），
/// 期限已過時最多再用一次寫入嘗試（POSIX 100 ms／Windows 一次 100 ms 輪詢），送不完即放棄並關閉連線（R2）。
fn write_line(stream: &mut dyn RpcServerStream, bytes: &[u8], stop: &ConnStop) -> bool {
    write_line_with(stream, bytes, stop, sw_pal::rpc_transport::SEND_TIMEOUT_RETRYABLE)
}

/// `write_line` 本體；`timeout_retryable` 為 false 時 `TimedOut` 即放棄（Winsock 逾時後 socket 狀態未定義，審查 F102）。
///
/// S1～S4／R1～R3：每次送出不超過 [`WRITE_CHUNK_MAX`]；不論停止期限是否已到，每筆回應皆至少嘗試呼叫
/// 一次 `stream.write`（R1），自第二次寫入嘗試起於迴圈開頭檢查 `stop.write_deadline()`。一旦停止期限到達
/// 即回 `false` 由呼叫端關閉連線——不因對端持續少量讀取（每次 `write` 回 `Ok(n)`）而寫完整筆大回應，
/// 期限已過時亦最多再用一次寫入嘗試即關線（R2）。無停止要求時 `write_deadline()` 為 `None`，
/// 行為與平時吞吐不變（S4／R3）。
fn write_line_with(
    stream: &mut dyn RpcServerStream,
    bytes: &[u8],
    stop: &ConnStop,
    timeout_retryable: bool,
) -> bool {
    let mut off = 0;
    let mut attempted = false;
    while off < bytes.len() {
        if attempted && stop.write_deadline().is_some_and(|deadline| Instant::now() >= deadline) {
            return false;
        }
        attempted = true;
        let end = (off + WRITE_CHUNK_MAX).min(bytes.len());
        match stream.write(&bytes[off..end]) {
            Ok(0) => return false,
            Ok(n) => off += n,
            Err(e)
                if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock)
                    || (timeout_retryable && e.kind() == ErrorKind::TimedOut) => {}
            Err(_) => return false,
        }
    }
    stream.flush().is_ok()
}

/// panic payload → Python `str(exc)` 對應字串。
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "panic".to_string()
    }
}

fn exception_result(message: String) -> PyDict {
    let mut d = PyDict::new();
    d.insert("ok", PyValue::Bool(false));
    d.insert("error_code", PyValue::from("EXCEPTION"));
    d.insert("message", PyValue::Str(message));
    d
}

/// issue 171（L5）：一筆 RPC 的 DEBUG 記錄（只有 method、耗時、結果與 error_code；不含 params 與回應內容）。
fn log_rpc(started: Option<Instant>, method: &str, resp: &PyDict) {
    if started.is_none() {
        return;
    }
    let ok = resp.get("ok") == Some(&PyValue::Bool(true));
    let code = match resp.get("error_code") {
        Some(PyValue::Str(code)) if !ok => code.as_str(),
        _ => "",
    };
    log_rpc_code(started, method, ok, code);
}

/// 同 [`log_rpc`]，結果直接給定（早期錯誤沒有回應 dict）。
fn log_rpc_code(started: Option<Instant>, method: &str, ok: bool, code: &str) {
    let Some(started) = started else {
        return;
    };
    dlog!(
        Level::Debug,
        "rpc",
        "method={} elapsed_ms={} ok={ok} error_code={}",
        Code(method),
        started.elapsed().as_millis(),
        Code(code)
    );
}

fn handle_line(
    raw: &[u8],
    stream: &mut dyn RpcServerStream,
    handler: &dyn RpcHandler,
    stop: &ConnStop,
    read_back: &mut usize,
) -> LineOutcome {
    let line = trim_py_bytes(raw);
    if line.is_empty() {
        return LineOutcome::Continue;
    }
    let started = stop.log_debug.then(Instant::now);
    let text = decode_utf8_replace(line);
    let obj = match pyjson::loads(&text) {
        Ok(v) => v,
        Err(JsonError::Decode(_)) => {
            log_rpc_code(started, "", false, "INVALID_JSON");
            return if write_line(stream, &early_error("INVALID_JSON"), stop) {
                LineOutcome::Continue
            } else {
                LineOutcome::Close
            };
        }
        // Python `RecursionError` 不是 `JSONDecodeError`：例外逸出 serve_connection → 不回應並關閉。
        Err(JsonError::Recursion) => return LineOutcome::Close,
    };
    let PyValue::Dict(obj) = obj else {
        log_rpc_code(started, "", false, "INVALID_REQUEST");
        return if write_line(stream, &early_error("INVALID_REQUEST"), stop) {
            LineOutcome::Continue
        } else {
            LineOutcome::Close
        };
    };
    let req_id = obj.get("id").cloned().unwrap_or(PyValue::Null);
    let mut resp = PyDict::new();
    resp.insert("id", req_id);
    let method = match obj.get("method") {
        Some(PyValue::Str(m)) => m.clone(),
        _ => {
            resp.insert("ok", PyValue::Bool(false));
            resp.insert("error_code", PyValue::from("INVALID_METHOD"));
            log_rpc(started, "", &resp);
            return if write_line(stream, &wire(&resp), stop) {
                LineOutcome::Continue
            } else {
                LineOutcome::Close
            };
        }
    };
    if method == "daemon.stop" {
        // Python：handler 回 `{"ok":True,"stopping":True,"_rpc_after_write":stop}`；寫回應後於 finally 呼叫 stop。
        resp.insert("ok", PyValue::Bool(true));
        resp.insert("stopping", PyValue::Bool(true));
        log_rpc(started, &method, &resp);
        let written = write_line(stream, &wire(&resp), stop);
        handler.request_stop();
        return if written {
            LineOutcome::Continue
        } else {
            LineOutcome::Close
        };
    }
    let params = match obj.get("params") {
        Some(PyValue::Dict(p)) => p.clone(),
        _ => PyDict::new(),
    };
    if method == "daemon.handoff_stop" {
        // P8 Task 14（arch §6.2 第 7 步）：與 daemon.stop 同層攔截。回應不經 Service::rpc 的 version 補欄；交接成立
        // （`ok:true`）時寫出回應後排程排空窗口結束的停止（Python `_rpc_after_write` 在 finally：寫失敗也排程）。
        stop.set_method(Some(&method));
        let result = match catch_unwind(AssertUnwindSafe(|| handler.handoff_stop(&params))) {
            Ok(Ok(d)) => d,
            Ok(Err(e)) => exception_result(e.message),
            Err(payload) => exception_result(panic_message(payload.as_ref())),
        };
        let granted = result.get("ok") == Some(&PyValue::Bool(true));
        resp.merge(result);
        log_rpc(started, &method, &resp);
        let written = write_line(stream, &wire(&resp), stop);
        stop.set_method(None);
        if granted {
            handler.request_stop_after(HANDOFF_DRAIN_GRACE);
        }
        return if written {
            LineOutcome::Continue
        } else {
            LineOutcome::Close
        };
    }
    stop.set_method(Some(&method));
    let result = match catch_unwind(AssertUnwindSafe(|| handler.call(&method, &params))) {
        Ok(Ok(d)) => d,
        Ok(Err(e)) => exception_result(e.message),
        Err(payload) => exception_result(panic_message(payload.as_ref())),
    };
    resp.merge(result);
    log_rpc(started, &method, &resp);
    let line = wire(&resp);
    let written = write_line(stream, &line, stop);
    stop.set_method(None);
    if let Some(PyValue::List(chunks)) = resp.get("chunks") {
        *read_back = read_back.saturating_add(line.len());
        let finished = chunks.is_empty() && resp.get("status").and_then(PyValue::as_str) != Some("active");
        // 先釋放回應本身，空頁才歸還得了。
        drop((resp, line));
        if finished { release_read_back(read_back, handler); }
    }
    if written {
        LineOutcome::Continue
    } else {
        LineOutcome::Close
    }
}

/// 一條連線讀回的背景擷取內容累積到這麼多，讀完或連線結束時才歸還空頁；較少時不值得整理一次 heap。
const READ_BACK_RELEASE_BYTES: usize = 256 * 1024;

fn release_read_back(read_back: &mut usize, handler: &dyn RpcHandler) {
    if *read_back >= READ_BACK_RELEASE_BYTES {
        *read_back = 0;
        handler.read_back_released();
    }
}

/// 處理單一連線：逐 byte 累積到 `\n`（arch §6.2 九步）。
pub fn serve_connection(stream: Box<dyn RpcServerStream>, handler: &dyn RpcHandler, stop: &ConnStop) {
    let mut read_back = 0;
    serve_lines(stream, handler, stop, &mut read_back);
    if !stop.is_stopping() { release_read_back(&mut read_back, handler); }
}

/// `read_back`：上次歸還空頁之後，本連線讀回的背景擷取回應 bytes。
fn serve_lines(
    mut stream: Box<dyn RpcServerStream>,
    handler: &dyn RpcHandler,
    stop: &ConnStop,
    read_back: &mut usize,
) {
    let mut pending: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        // 先處理緩衝區內已完整的行（pipelining）。
        while let Some(pos) = pending.iter().position(|&b| b == b'\n') {
            if pos > MAX_LINE_BYTES {
                return;
            }
            if stop.is_stopping() {
                return;
            }
            let line: Vec<u8> = pending.drain(..=pos).collect();
            stop.in_handler.store(true, Ordering::SeqCst);
            let outcome = handle_line(&line[..pos], stream.as_mut(), handler, stop, read_back);
            stop.in_handler.store(false, Ordering::SeqCst);
            if matches!(outcome, LineOutcome::Close) {
                return;
            }
        }
        // asyncio readuntil：尚無分隔符且緩衝超過 limit → LimitOverrunError → 關閉。
        if pending.len() > MAX_LINE_BYTES {
            return;
        }
        if stop.is_stopping() {
            return;
        }
        match stream.read_with_wake(&mut buf, &stop.wake) {
            Ok(0) => {
                // EOF：殘行（無 `\n`）仍處理一次（asyncio readline 於 EOF 回傳部分資料）。
                if !pending.is_empty() {
                    let line = std::mem::take(&mut pending);
                    stop.in_handler.store(true, Ordering::SeqCst);
                    let _ = handle_line(&line, stream.as_mut(), handler, stop, read_back);
                    stop.in_handler.store(false, Ordering::SeqCst);
                }
                return;
            }
            Ok(n) => pending.extend_from_slice(&buf[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::Interrupted | ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                continue;
            }
            Err(_) => return,
        }
    }
}

struct ConnEntry {
    handle: JoinHandle<()>,
    stop: Arc<ConnStop>,
    /// accept 順序（`join_handlers` 回報依此排序；`reap` 的 swap_remove 會打亂 Vec 順序）。
    seq: u64,
}

/// 可由 RPC handler 於停止回應寫出後立即關閉新連線入口的共享旗標。
#[derive(Clone, Debug)]
pub struct RpcStopAccept(Arc<AtomicBool>, Arc<RpcWake>);

impl RpcStopAccept {
    pub fn new() -> RpcStopAccept {
        Self::try_new().expect("建立 RPC accept 停止通知")
    }

    /// 正式啟動路徑傳回配置失敗，讓呼叫端沿既有啟動失敗流程收尾。
    pub fn try_new() -> PalResult<RpcStopAccept> {
        Ok(RpcStopAccept(Arc::new(AtomicBool::new(false)), RpcWake::new()?))
    }

    /// 停止 acceptor；實際 join 與既有連線收尾仍由 daemon main 的停止序負責。
    pub fn request(&self) {
        self.0.store(true, Ordering::SeqCst);
        self.1.notify();
    }
}

impl Default for RpcStopAccept {
    fn default() -> Self {
        Self::new()
    }
}

/// RPC acceptor（連線上限 128；每連線 thread 與停止旗標）。
pub struct RpcServer {
    stopping: Arc<AtomicBool>,
    wake: Arc<RpcWake>,
    acceptor: Mutex<Option<JoinHandle<()>>>,
    conns: Arc<Mutex<Vec<ConnEntry>>>,
}

fn reap(conns: &Mutex<Vec<ConnEntry>>) {
    let mut list = conns.lock().unwrap_or_else(|e| e.into_inner());
    let mut i = 0;
    while i < list.len() {
        if list[i].handle.is_finished() {
            let entry = list.swap_remove(i);
            let _ = entry.handle.join();
        } else {
            i += 1;
        }
    }
}

/// 資源不足與永久性 accept 錯誤必須真的退避；連線結束通知不重設期限，停止則立即返回。
fn accept_retry(wake: &RpcWake, stopping: &AtomicBool) {
    accept_retry_with(stopping, Instant::now, |left| wake.wait(Some(left)));
}

// 與正式入口共用的時鐘／等待接點，測試只推進假時鐘，不靠觀測者排程湊出退避。
fn accept_retry_with(
    stopping: &AtomicBool,
    mut now: impl FnMut() -> Instant,
    mut wait: impl FnMut(Duration) -> PalResult<()>,
) {
    let deadline = now() + ACCEPT_RETRY;
    while !stopping.load(Ordering::SeqCst) {
        let left = deadline.saturating_duration_since(now());
        if left.is_zero() { break; }
        if wait(left).is_err() { break; }
    }
}

impl RpcServer {
    pub fn start(listener: Box<dyn RpcListener>, handler: Arc<dyn RpcHandler>) -> RpcServer {
        Self::start_with_stop_accept(listener, handler, RpcStopAccept::new())
    }

    pub fn start_with_stop_accept(
        listener: Box<dyn RpcListener>,
        handler: Arc<dyn RpcHandler>,
        stop_accept: RpcStopAccept,
    ) -> RpcServer {
        let stopping = Arc::clone(&stop_accept.0);
        let wake = Arc::clone(&stop_accept.1);
        let conns: Arc<Mutex<Vec<ConnEntry>>> = Arc::new(Mutex::new(Vec::new()));
        let active = Arc::new(AtomicUsize::new(0));
        let acceptor = {
            let stopping = Arc::clone(&stopping);
            let wake = Arc::clone(&wake);
            let conns = Arc::clone(&conns);
            std::thread::Builder::new()
                .name("rpc-acceptor".into())
                .spawn(move || {
                    let mut listener = listener;
                    let mut seq: u64 = 0;
                    while !stopping.load(Ordering::SeqCst) {
                        reap(&conns);
                        if active.load(Ordering::SeqCst) >= MAX_CONNECTIONS {
                            // NC-08：達上限暫停 accept（不拒絕、不斷線），任一連線結束後恢復。
                            let _ = wake.wait(None);
                            continue;
                        }
                        // J7：閒置時只等 listener；確有 backlog 才配置連線通知。
                        match listener.wait_ready(&wake) {
                            Ok(true) => {},
                            Ok(false) => continue,
                            Err(_) => { accept_retry(&wake, &stopping); continue; }
                        }
                        if stopping.load(Ordering::SeqCst) { break; }
                        // EMFILE 時不取走 backlog，保留對端與已送出的請求。
                        let stop = match ConnStop::try_new() {
                            Ok(stop) => Arc::new(stop),
                            Err(_) => {
                                accept_retry(&wake, &stopping);
                                continue;
                            }
                        };
                        let mut stream = match listener.accept_ready(&wake) {
                            Ok(Some(s)) => s,
                            Ok(None) => continue,
                            Err(_) => {
                                accept_retry(&wake, &stopping);
                                continue;
                            }
                        };
                        // stop 回應寫出後 handler 會先 set 共享旗標；若 accept 已與停止並行，也不再建立新連線 handler。
                        if stopping.load(Ordering::SeqCst) {
                            drop(stream);
                            break;
                        }
                        // 原生後端直接等 socket 與停止通知，不改寫回期限。
                        if stream.set_read_timeout(None).is_err() { continue; }
                        let handler = Arc::clone(&handler);
                        let thread_stop = Arc::clone(&stop);
                        let thread_active = Arc::clone(&active);
                        let thread_wake = Arc::clone(&wake);
                        let conn_id = seq + 1;
                        active.fetch_add(1, Ordering::SeqCst);
                        let spawned = std::thread::Builder::new()
                            .name("rpc-conn".into())
                            .spawn(move || {
                                struct Release(Arc<AtomicUsize>, Arc<RpcWake>);
                                impl Drop for Release {
                                    fn drop(&mut self) {
                                        self.0.fetch_sub(1, Ordering::SeqCst);
                                        self.1.notify();
                                    }
                                }
                                let _release = Release(thread_active, thread_wake);
                                if thread_stop.log_debug() {
                                    dlog!(Level::Debug, "rpc_conn_open", "conn={conn_id}");
                                }
                                serve_connection(stream, &*handler, &thread_stop);
                                if thread_stop.log_debug() {
                                    dlog!(Level::Debug, "rpc_conn_close", "conn={conn_id}");
                                }
                            });
                        seq += 1;
                        match spawned {
                            Ok(handle) => conns
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .push(ConnEntry { handle, stop, seq }),
                            Err(_) => {
                                active.fetch_sub(1, Ordering::SeqCst);
                            }
                        }
                    }
                    // ① 停 accept 並 close listener。
                    listener.close();
                })
                .expect("spawn rpc acceptor thread")
        };
        RpcServer {
            stopping,
            wake,
            acceptor: Mutex::new(Some(acceptor)),
            conns,
        }
    }

    /// P8 Task 12 停止序步驟 1（arch §6.2 停止流程 ①②）：停 accept 並 close listener、對全部連線設停止旗標；
    /// **不等**進行中的 handler（閒置／半行的讀迴圈由通知立即醒來結束；handler 內的連線寫完該筆回應後結束）。冪等。
    pub fn stop_accept(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.wake.notify();
        let acceptor = self.acceptor.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(acceptor) = acceptor {
            let _ = acceptor.join();
        }
        // acceptor 已結束：之後不會再有新連線加入清單。
        for entry in self.conns.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            entry.stop.request();
        }
    }

    /// P8 Task 12 停止序步驟 4（arch §6.2 停止流程 ③④）：以 `deadline` 為上限 join 全部連線 thread（隱含
    /// `stop_accept`）。全部結束回空清單；逾時仍未結束者不再等待（detach），依 accept 順序回傳其 method（不在 handler
    /// 內者記 `<connection>`）。handler 內的回應寫出期限為停止時刻 + [`STOP_WRITE_BUDGET`]（期限已過時每筆回應仍至多嘗試寫入一次，見 R1／R2）。
    pub fn join_handlers(self, deadline: Instant) -> Vec<String> {
        self.stop_accept();
        let mut remaining: Vec<ConnEntry> = std::mem::take(&mut *self.conns.lock().unwrap_or_else(|e| e.into_inner()));
        loop {
            let mut still = Vec::new();
            for entry in remaining {
                if entry.handle.is_finished() {
                    let _ = entry.handle.join();
                } else {
                    still.push(entry);
                }
            }
            remaining = still;
            if remaining.is_empty() {
                return Vec::new();
            }
            if Instant::now() >= deadline {
                sw_proto::sort::stable_sort_by_key(&mut remaining, |e| e.seq);
                return remaining
                    .iter()
                    .map(|e| e.stop.current_method().unwrap_or_else(|| "<connection>".to_string()))
                    .collect();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// `stop_accept` 後在 `budget` 內 `join_handlers`；回傳 handler 是否全部收斂（P5 介面，供不需區分步驟的呼叫端）。
    pub fn stop(self, budget: Duration) -> bool {
        let deadline = Instant::now() + budget;
        self.stop_accept();
        self.join_handlers(deadline).is_empty()
    }
}

impl Drop for RpcServer {
    fn drop(&mut self) {
        // 未 join 就被 drop：至少停掉 acceptor 並關閉 listener，避免 thread 外洩持有 socket。
        self.stop_accept();
    }
}

#[cfg(test)]
mod tests {
    use super::{trim_py_bytes, write_line_with, ConnStop, STOP_WRITE_BUDGET, WRITE_CHUNK_MAX};
    use std::io::{ErrorKind, Read, Write};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use sw_pal::traits::{PalResult, RpcServerStream};

    #[test]
    fn trim_matches_python_strip() {
        assert_eq!(trim_py_bytes(b" \t\x0b\x0cab c\r\n"), b"ab c");
        assert_eq!(trim_py_bytes(b"\r\n \t"), b"");
        assert_eq!(trim_py_bytes(b""), b"");
    }

    /// 第一次 write 回 `TimedOut`，之後全收。
    struct TimeoutOnce {
        calls: usize,
        out: Vec<u8>,
    }
    impl Read for TimeoutOnce {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Ok(0)
        }
    }
    impl Write for TimeoutOnce {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.calls += 1;
            if self.calls == 1 {
                return Err(ErrorKind::TimedOut.into());
            }
            self.out.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl RpcServerStream for TimeoutOnce {
        fn shutdown_read(&mut self) -> PalResult<()> {
            Ok(())
        }
        fn set_read_timeout(&mut self, _d: Option<Duration>) -> PalResult<()> {
            Ok(())
        }
    }

    #[test]
    fn send_timeout_retry_follows_pal_retryability() {
        // 審查 F102（Medium，c43bb3e）：POSIX `SO_SNDTIMEO` 逾時（EAGAIN）不改 socket 狀態，可重試；Winsock send
        // 逾時後 socket 狀態未定義（不得再用），PAL 宣告不可重試時 framing 不得從原 offset 重送（避免重複／毀損行）。
        let stop = ConnStop::new();
        let mut retry = TimeoutOnce { calls: 0, out: Vec::new() };
        assert!(write_line_with(&mut retry, b"{\"ok\":true}\n", &stop, true));
        assert_eq!(retry.out, b"{\"ok\":true}\n");
        let mut no_retry = TimeoutOnce { calls: 0, out: Vec::new() };
        assert!(!write_line_with(&mut no_retry, b"{\"ok\":true}\n", &stop, false));
        assert_eq!(no_retry.calls, 1, "不可重試時逾時即放棄、不再寫");
        assert!(no_retry.out.is_empty());
    }

    /// 每次 `write` 都成功回 `Ok(buf.len())`，記錄每次分塊大小與 flush 次數，並可在第 1 次寫入後觸發回呼。
    struct ChunkAuditStream {
        chunk_lens: Vec<usize>,
        out: Vec<u8>,
        flushed: usize,
        on_first_write: Option<Box<dyn FnOnce() + Send>>,
    }
    impl Read for ChunkAuditStream {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Ok(0)
        }
    }
    impl Write for ChunkAuditStream {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.chunk_lens.push(buf.len());
            self.out.extend_from_slice(buf);
            if let Some(cb) = self.on_first_write.take() {
                cb();
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.flushed += 1;
            Ok(())
        }
    }
    impl RpcServerStream for ChunkAuditStream {
        fn shutdown_read(&mut self) -> PalResult<()> {
            Ok(())
        }
        fn set_read_timeout(&mut self, _d: Option<Duration>) -> PalResult<()> {
            Ok(())
        }
    }

    /// 第一次 `write` 內觸發「停止期限已過」並回 `WouldBlock`（模擬 Windows 短輪詢等待可寫跨過期限）；
    /// 之後若再被呼叫就會成功，用來證明 framing 不會在期限後再發起一次傳送。
    struct WouldBlockPastDeadline {
        calls: usize,
        out: Vec<u8>,
        stop: Arc<ConnStop>,
    }
    impl Read for WouldBlockPastDeadline {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Ok(0)
        }
    }
    impl Write for WouldBlockPastDeadline {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.calls += 1;
            if self.calls == 1 {
                self.stop
                    .request_at(Instant::now() - STOP_WRITE_BUDGET - Duration::from_millis(1));
                return Err(ErrorKind::WouldBlock.into());
            }
            self.out.extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl RpcServerStream for WouldBlockPastDeadline {
        fn shutdown_read(&mut self) -> PalResult<()> {
            Ok(())
        }
        fn set_read_timeout(&mut self, _d: Option<Duration>) -> PalResult<()> {
            Ok(())
        }
    }

    #[test]
    fn write_line_does_not_resend_after_deadline_passed_during_would_block() {
        // V053-04c1eff-1：等待可寫期間越過停止期限後，PAL 以 WouldBlock 交回控制權；framing 必須重查期限並放棄，
        // 不得再發起第二次 write（即使對端此時已可寫）。
        let stop = Arc::new(ConnStop::new());
        let mut stream = WouldBlockPastDeadline {
            calls: 0,
            out: Vec::new(),
            stop: Arc::clone(&stop),
        };
        assert!(!write_line_with(&mut stream, b"{\"ok\":true}\n", &stop, true));
        assert_eq!(stream.calls, 1, "期限後不得再發起第二次 write");
        assert!(stream.out.is_empty());
    }

    /// 每次 `write` 依序回傳預設結果並計次，用來驗證 R1／R2 在期限已過時最多嘗試一次寫入。
    struct ScriptedStream {
        outcomes: std::collections::VecDeque<std::io::Result<usize>>,
        calls: usize,
        out: Vec<u8>,
        flushed: usize,
    }
    impl Read for ScriptedStream {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Ok(0)
        }
    }
    impl Write for ScriptedStream {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.calls += 1;
            match self.outcomes.pop_front().unwrap_or(Ok(buf.len())) {
                Ok(n) => {
                    let n = n.min(buf.len());
                    self.out.extend_from_slice(&buf[..n]);
                    Ok(n)
                }
                Err(e) => Err(e),
            }
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.flushed += 1;
            Ok(())
        }
    }
    impl RpcServerStream for ScriptedStream {
        fn shutdown_read(&mut self) -> PalResult<()> {
            Ok(())
        }
        fn set_read_timeout(&mut self, _d: Option<Duration>) -> PalResult<()> {
            Ok(())
        }
    }

    #[test]
    fn write_line_pre_expired_tries_once_then_stops_on_would_block_timeout_or_partial() {
        // R1／R2：停止期限已過時，仍至少嘗試寫入一次；若這一次無法送完（WouldBlock、可重試的 TimedOut
        // 或只寫出部分位元組），第二輪迴圈頭即檢查停止期限並關線，不得發起第二次 write。
        let stop = ConnStop::new();
        stop.request_at(Instant::now() - STOP_WRITE_BUDGET - Duration::from_millis(500));
        let line = b"{\"id\":1,\"ok\":true}\n";

        // 1. Windows 一次短輪詢回 WouldBlock（第二次本來會成功）：只嘗試 1 次即關線。
        let mut s_wb = ScriptedStream {
            outcomes: std::collections::VecDeque::from([Err(ErrorKind::WouldBlock.into()), Ok(line.len())]),
            calls: 0,
            out: Vec::new(),
            flushed: 0,
        };
        assert!(!write_line_with(&mut s_wb, line, &stop, false));
        assert_eq!(s_wb.calls, 1, "R2：期限已過遇 WouldBlock 最多嘗試 1 次");
        assert!(s_wb.out.is_empty());
        assert_eq!(s_wb.flushed, 0);

        // 2. POSIX 一次 SO_SNDTIMEO 回 TimedOut（timeout_retryable=true，第二次本來會成功）：只嘗試 1 次即關線。
        let mut s_to = ScriptedStream {
            outcomes: std::collections::VecDeque::from([Err(ErrorKind::TimedOut.into()), Ok(line.len())]),
            calls: 0,
            out: Vec::new(),
            flushed: 0,
        };
        assert!(!write_line_with(&mut s_to, line, &stop, true));
        assert_eq!(s_to.calls, 1, "R2：期限已過遇可重試 TimedOut 最多嘗試 1 次");
        assert!(s_to.out.is_empty());
        assert_eq!(s_to.flushed, 0);

        // 3. 第一次只寫出部分位元組：期限已過時不發起第二次 write、不 flush。
        let mut s_partial = ScriptedStream {
            outcomes: std::collections::VecDeque::from([Ok(5), Ok(line.len() - 5)]),
            calls: 0,
            out: Vec::new(),
            flushed: 0,
        };
        assert!(!write_line_with(&mut s_partial, line, &stop, true));
        assert_eq!(s_partial.calls, 1, "R2：期限已過部分寫出後不得再發起第二次 write");
        assert_eq!(s_partial.out, &line[..5]);
        assert_eq!(s_partial.flushed, 0);
    }

    #[test]
    fn write_line_enforces_chunk_cap_and_deadline_on_ok_writes() {
        let payload = vec![b'a'; WRITE_CHUNK_MAX * 4 + 17];

        // 1. S3／S4：無停止要求時完整寫出，且每次 write 分塊皆不超過 WRITE_CHUNK_MAX。
        let stop_none = ConnStop::new();
        let mut s_ok = ChunkAuditStream {
            chunk_lens: Vec::new(),
            out: Vec::new(),
            flushed: 0,
            on_first_write: None,
        };
        assert!(write_line_with(&mut s_ok, &payload, &stop_none, false));
        assert_eq!(s_ok.out, payload);
        assert_eq!(s_ok.flushed, 1);
        assert!(
            s_ok.chunk_lens.len() >= 5 && s_ok.chunk_lens.iter().all(|&n| n <= WRITE_CHUNK_MAX),
            "每次 write 分塊須不超過 WRITE_CHUNK_MAX（{WRITE_CHUNK_MAX}）：{:?}",
            s_ok.chunk_lens
        );

        // 2a-1. R1：進入寫入前停止期限已過期，小回應（≤ WRITE_CHUNK_MAX）仍須至少嘗試送一次並完整送達。
        let stop_pre_expired = ConnStop::new();
        stop_pre_expired.request_at(Instant::now() - STOP_WRITE_BUDGET - Duration::from_millis(500));
        let small = b"{\"id\":1,\"ok\":true}\n";
        let mut s_small = ChunkAuditStream {
            chunk_lens: Vec::new(),
            out: Vec::new(),
            flushed: 0,
            on_first_write: None,
        };
        assert!(
            write_line_with(&mut s_small, small, &stop_pre_expired, false),
            "R1：期限已過時小回應仍須嘗試送出並完整送達"
        );
        assert_eq!(s_small.chunk_lens, vec![small.len()], "R1：小回應應一次寫完");
        assert_eq!(s_small.out, small);
        assert_eq!(s_small.flushed, 1);

        // 2a-2. R2：進入寫入前停止期限已過期，大回應（> WRITE_CHUNK_MAX）最多嘗試送一塊即關線，不寫完整筆。
        let mut s_pre = ChunkAuditStream {
            chunk_lens: Vec::new(),
            out: Vec::new(),
            flushed: 0,
            on_first_write: None,
        };
        assert!(
            !write_line_with(&mut s_pre, &payload, &stop_pre_expired, false),
            "R2：期限已過時大回應一次送不完須回 false 關線"
        );
        assert_eq!(s_pre.chunk_lens, vec![WRITE_CHUNK_MAX], "R2：期限已過最多只發起一次寫入嘗試");
        assert_eq!(s_pre.flushed, 0);

        // 2b. S1（部分寫出後）：即使每次 write 都回 Ok(n)，只要寫完第一塊時停止期限已到，立即中止並回 false（不寫完整筆）。
        let stop_expired = Arc::new(ConnStop::new());
        let stop_cb = Arc::clone(&stop_expired);
        let mut s_cut = ChunkAuditStream {
            chunk_lens: Vec::new(),
            out: Vec::new(),
            flushed: 0,
            on_first_write: Some(Box::new(move || {
                // 以已過期的停止時刻模擬寫入期間越過停止時刻 + 2 s 總期限。
                stop_cb.request_at(Instant::now() - STOP_WRITE_BUDGET - Duration::from_millis(1));
            })),
        };
        assert!(
            !write_line_with(&mut s_cut, &payload, &stop_expired, false),
            "S1：期限到達時即使每次 write 皆 Ok(n) 也須中止並關閉連線"
        );
        assert_eq!(s_cut.chunk_lens, vec![WRITE_CHUNK_MAX], "到期後不得再發起下一次 write");
        assert_eq!(s_cut.flushed, 0, "中止寫入不應 flush");

        // 3. S2：停止要求已發出但仍在 2 s 期限內，回應須完整送達。
        let stop_within = ConnStop::new();
        stop_within.request();
        let mut s_in_budget = ChunkAuditStream {
            chunk_lens: Vec::new(),
            out: Vec::new(),
            flushed: 0,
            on_first_write: None,
        };
        assert!(
            write_line_with(&mut s_in_budget, &payload, &stop_within, false),
            "S2：期限內寫得完的回應須完整送達"
        );
        assert_eq!(s_in_budget.out, payload);
        assert_eq!(s_in_budget.flushed, 1);
    }
}

#[cfg(test)]
mod cov_tests {
    use super::{
        panic_message, serve_connection, write_line_with, ConnStop, RpcHandler,
        RpcServer, RpcStopAccept, HANDOFF_DRAIN_GRACE, MAX_LINE_BYTES,
    };
    use std::collections::VecDeque;
    use std::io::{ErrorKind, Read, Write};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use sw_pal::traits::{PalError, PalErrorKind, PalResult, RpcListener, RpcServerStream};
    use sw_proto::pycompat::PyErr;
    use sw_proto::pydict;
    use sw_proto::pyjson::{self, PyDict, PyValue};

    /// 寫入回 `Ok(0)` 的串流：驗證 write_line_with 立即回 false 不重試。
    struct ZeroWriteStream {
        writes: usize,
    }

    impl Read for ZeroWriteStream {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Ok(0)
        }
    }

    impl Write for ZeroWriteStream {
        fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
            self.writes += 1;
            Ok(0)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl RpcServerStream for ZeroWriteStream {
        fn shutdown_read(&mut self) -> PalResult<()> {
            Ok(())
        }
        fn set_read_timeout(&mut self, _d: Option<Duration>) -> PalResult<()> {
            Ok(())
        }
    }

    /// 可控制讀取區塊、讀錯與寫錯的記憶體串流。
    struct ScriptedStream {
        reads: VecDeque<std::io::Result<Vec<u8>>>,
        fail_write: bool,
        written: Arc<Mutex<Vec<u8>>>,
    }

    impl ScriptedStream {
        fn from_input(input: &[u8], fail_write: bool) -> (Box<Self>, Arc<Mutex<Vec<u8>>>) {
            let written = Arc::new(Mutex::new(Vec::new()));
            let mut reads = VecDeque::new();
            if !input.is_empty() {
                reads.push_back(Ok(input.to_vec()));
            }
            (
                Box::new(Self {
                    reads,
                    fail_write,
                    written: Arc::clone(&written),
                }),
                written,
            )
        }
    }

    impl Read for ScriptedStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let Some(next) = self.reads.pop_front() else {
                return Ok(0);
            };
            let data = next?;
            let n = data.len().min(buf.len());
            buf[..n].copy_from_slice(&data[..n]);
            if n < data.len() {
                self.reads.push_front(Ok(data[n..].to_vec()));
            }
            Ok(n)
        }
    }

    impl Write for ScriptedStream {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.fail_write {
                return Err(ErrorKind::BrokenPipe.into());
            }
            self.written.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl RpcServerStream for ScriptedStream {
        fn shutdown_read(&mut self) -> PalResult<()> {
            Ok(())
        }
        fn set_read_timeout(&mut self, _d: Option<Duration>) -> PalResult<()> {
            Ok(())
        }
    }

    struct DefaultTraitHandler {
        calls: Mutex<Vec<String>>,
        stops: AtomicUsize,
    }

    impl RpcHandler for DefaultTraitHandler {
        fn call(&self, method: &str, _params: &PyDict) -> Result<PyDict, PyErr> {
            self.calls.lock().unwrap().push(method.to_string());
            Ok(pydict! { "ok" => true, "seen" => method })
        }
        fn request_stop(&self) {
            self.stops.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct HandoffBehaviorHandler {
        mode: &'static str,
        calls: AtomicUsize,
        stops: AtomicUsize,
        stop_after: Mutex<Vec<Duration>>,
    }

    impl RpcHandler for HandoffBehaviorHandler {
        fn call(&self, _method: &str, _params: &PyDict) -> Result<PyDict, PyErr> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(pydict! { "ok" => true })
        }
        fn request_stop(&self) {
            self.stops.fetch_add(1, Ordering::SeqCst);
        }
        fn handoff_stop(&self, _params: &PyDict) -> Result<PyDict, PyErr> {
            match self.mode {
                "err" => Err(PyErr::value_error("handoff boom")),
                "panic_string" => panic!("{}", String::from("owned handoff panic")),
                "panic_any" => std::panic::panic_any(42u32),
                _ => Ok(pydict! { "ok" => true, "stopping" => true }),
            }
        }
        fn request_stop_after(&self, delay: Duration) {
            self.stop_after.lock().unwrap().push(delay);
        }
    }

    #[test]
    fn rpc_handler_defaults_and_conn_stop_defaults_work() {
        let handler = DefaultTraitHandler {
            calls: Mutex::new(Vec::new()),
            stops: AtomicUsize::new(0),
        };
        let resp = handler.handoff_stop(&PyDict::new()).unwrap();
        assert_eq!(resp.get("seen"), Some(&PyValue::from("daemon.handoff_stop")));
        assert_eq!(handler.calls.lock().unwrap().as_slice(), ["daemon.handoff_stop"]);
        handler.request_stop_after(Duration::from_secs(3));
        assert_eq!(handler.stops.load(Ordering::SeqCst), 1);

        let stop = ConnStop::default();
        assert!(!stop.is_stopping());
        assert!(!stop.in_handler());
        assert!(stop.current_method().is_none());

        let stop_accept = RpcStopAccept::default();
        assert!(!stop_accept.0.load(Ordering::SeqCst));
        stop_accept.request();
        assert!(stop_accept.0.load(Ordering::SeqCst));

        let mut zero = ZeroWriteStream { writes: 0 };
        assert!(!write_line_with(&mut zero, b"x\n", &stop, true));
        assert_eq!(zero.writes, 1);

        let owned: Box<dyn std::any::Any + Send> = Box::new(String::from("owned-msg"));
        assert_eq!(panic_message(owned.as_ref()), "owned-msg");
        let non_str: Box<dyn std::any::Any + Send> = Box::new(99u32);
        assert_eq!(panic_message(non_str.as_ref()), "panic");
    }

    #[test]
    fn serve_connection_tracks_in_handler_and_handles_write_failures_and_handoff_errors() {
        // 驗證 in_handler 期間為 true、結束後回 false。
        let stop = Arc::new(ConnStop::new());
        let seen_in_handler = Arc::new(AtomicBool::new(false));
        struct ObserveInHandler {
            stop: Arc<ConnStop>,
            seen: Arc<AtomicBool>,
        }
        impl RpcHandler for ObserveInHandler {
            fn call(&self, _method: &str, _params: &PyDict) -> Result<PyDict, PyErr> {
                self.seen.store(self.stop.in_handler(), Ordering::SeqCst);
                Ok(pydict! { "ok" => true })
            }
            fn request_stop(&self) {}
        }
        let (stream, out) = ScriptedStream::from_input(b"{\"id\":1,\"method\":\"health.ping\"}\n", false);
        serve_connection(
            stream,
            &ObserveInHandler {
                stop: Arc::clone(&stop),
                seen: Arc::clone(&seen_in_handler),
            },
            &stop,
        );
        assert!(seen_in_handler.load(Ordering::SeqCst));
        assert!(!stop.in_handler());
        assert!(String::from_utf8_lossy(&out.lock().unwrap()).contains("\"ok\":true"));

        // 早期錯誤與 INVALID_METHOD 寫出失敗即關閉，不續讀後續管線請求。
        for bad in [
            b"{bad\n{\"id\":2,\"method\":\"x\"}\n".as_slice(),
            b"[1,2]\n{\"id\":2,\"method\":\"x\"}\n".as_slice(),
            b"{\"id\":1,\"method\":123}\n{\"id\":2,\"method\":\"x\"}\n".as_slice(),
        ] {
            let h = HandoffBehaviorHandler {
                mode: "ok",
                calls: AtomicUsize::new(0),
                stops: AtomicUsize::new(0),
                stop_after: Mutex::new(Vec::new()),
            };
            let (stream, _) = ScriptedStream::from_input(bad, true);
            serve_connection(stream, &h, &ConnStop::new());
            assert_eq!(h.calls.load(Ordering::SeqCst), 0, "寫出失敗後不得續讀下一筆");
        }

        // daemon.stop 寫出失敗仍須呼叫 request_stop，且不續讀下一筆。
        let h = HandoffBehaviorHandler {
            mode: "ok",
            calls: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
            stop_after: Mutex::new(Vec::new()),
        };
        let (stream, _) = ScriptedStream::from_input(
            b"{\"id\":1,\"method\":\"daemon.stop\"}\n{\"id\":2,\"method\":\"x\"}\n",
            true,
        );
        serve_connection(stream, &h, &ConnStop::new());
        assert_eq!(h.stops.load(Ordering::SeqCst), 1);
        assert_eq!(h.calls.load(Ordering::SeqCst), 0);

        // daemon.handoff_stop 寫出失敗仍須排程 HANDOFF_DRAIN_GRACE 停止，且不續讀下一筆。
        let h = HandoffBehaviorHandler {
            mode: "ok",
            calls: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
            stop_after: Mutex::new(Vec::new()),
        };
        let (stream, _) = ScriptedStream::from_input(
            b"{\"id\":1,\"method\":\"daemon.handoff_stop\"}\n{\"id\":2,\"method\":\"x\"}\n",
            true,
        );
        serve_connection(stream, &h, &ConnStop::new());
        assert_eq!(h.stop_after.lock().unwrap().as_slice(), [HANDOFF_DRAIN_GRACE]);
        assert_eq!(h.calls.load(Ordering::SeqCst), 0);

        // daemon.handoff_stop 的 Err 與 panic 皆回 EXCEPTION，不排程停止。
        for (mode, expected_msg) in [
            ("err", "handoff boom"),
            ("panic_string", "owned handoff panic"),
            ("panic_any", "panic"),
        ] {
            let h = HandoffBehaviorHandler {
                mode,
                calls: AtomicUsize::new(0),
                stops: AtomicUsize::new(0),
                stop_after: Mutex::new(Vec::new()),
            };
            let (stream, out) =
                ScriptedStream::from_input(b"{\"id\":7,\"method\":\"daemon.handoff_stop\"}\n", false);
            serve_connection(stream, &h, &ConnStop::new());
            let parsed = pyjson::loads(std::str::from_utf8(&out.lock().unwrap()).unwrap().trim()).unwrap();
            let PyValue::Dict(dict) = parsed else {
                panic!("預期 JSON 物件：{parsed:?}");
            };
            assert_eq!(dict.get("ok"), Some(&PyValue::Bool(false)));
            assert_eq!(dict.get("error_code"), Some(&PyValue::from("EXCEPTION")));
            assert_eq!(dict.get("message"), Some(&PyValue::from(expected_msg)));
            assert!(h.stop_after.lock().unwrap().is_empty());
        }

        // 單次讀取即超過 MAX_LINE_BYTES 且含換行（serve_connection 內層 pos > MAX_LINE_BYTES）：直接斷線。
        let mut huge = vec![b'a'; MAX_LINE_BYTES + 1];
        huge.push(b'\n');
        let mut reads = VecDeque::new();
        reads.push_back(Ok(huge[..40_000].to_vec()));
        reads.push_back(Ok(huge[40_000..].to_vec()));
        let written = Arc::new(Mutex::new(Vec::new()));
        let stream = Box::new(ScriptedStream {
            reads,
            fail_write: false,
            written: Arc::clone(&written),
        });
        let h = HandoffBehaviorHandler {
            mode: "ok",
            calls: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
            stop_after: Mutex::new(Vec::new()),
        };
        serve_connection(stream, &h, &ConnStop::new());
        assert_eq!(h.calls.load(Ordering::SeqCst), 0);
        assert!(written.lock().unwrap().is_empty());

        // 不可重試讀取錯誤直接結束連線。
        let mut reads = VecDeque::new();
        reads.push_back(Err(ErrorKind::ConnectionReset.into()));
        let written = Arc::new(Mutex::new(Vec::new()));
        let stream = Box::new(ScriptedStream {
            reads,
            fail_write: false,
            written: Arc::clone(&written),
        });
        serve_connection(stream, &h, &ConnStop::new());
        assert!(written.lock().unwrap().is_empty());
    }

    #[test]
    fn rpc_server_recovers_after_transient_accept_error() {
        struct FlakyListener {
            step: AtomicUsize,
            served: Arc<Mutex<Vec<u8>>>,
            done_tx: crossbeam_channel::Sender<()>,
            closed: Arc<AtomicBool>,
        }
        impl RpcListener for FlakyListener {
            fn accept(&mut self, _timeout: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>> {
                match self.step.fetch_add(1, Ordering::SeqCst) {
                    0 => Err(PalError::plain(PalErrorKind::Io, "transient accept error")),
                    1 => {
                        let mut reads = VecDeque::new();
                        reads.push_back(Ok(b"{\"id\":9,\"method\":\"health.ping\"}\n".to_vec()));
                        Ok(Some(Box::new(ScriptedStream {
                            reads,
                            fail_write: false,
                            written: Arc::clone(&self.served),
                        })))
                    }
                    _ => {
                        // 等連線執行緒真的寫出回覆才放行停止；只等「接受過下一條」時，停止可能早於它讀到請求。
                        if !self.served.lock().unwrap().is_empty() {
                            let _ = self.done_tx.try_send(());
                        }
                        Ok(None)
                    }
                }
            }
            fn close(self: Box<Self>) {
                self.closed.store(true, Ordering::SeqCst);
            }
        }

        let served = Arc::new(Mutex::new(Vec::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = crossbeam_channel::bounded(1);
        let listener = Box::new(FlakyListener {
            step: AtomicUsize::new(0),
            served: Arc::clone(&served),
            done_tx,
            closed: Arc::clone(&closed),
        });
        let handler: Arc<dyn RpcHandler> = Arc::new(DefaultTraitHandler {
            calls: Mutex::new(Vec::new()),
            stops: AtomicUsize::new(0),
        });
        let server = RpcServer::start(listener, handler);
        done_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("acceptor 應於錯誤後恢復並服務下一連線");
        assert!(server.stop(Duration::from_secs(30)));
        assert!(closed.load(Ordering::SeqCst));
        let line = String::from_utf8(served.lock().unwrap().clone()).unwrap();
        assert!(line.contains("\"seen\":\"health.ping\""));
    }
}

#[cfg(test)]
mod retry_clock_tests {
    use super::*;
    use std::cell::Cell;
    /// R5（V053-43a1987-5）：通知只能重查，不能提早重試或延長固定的 50 ms 期限。
    #[test]
    fn r5_retry_uses_exact_deadline_despite_early_notifications() {
        let stopping = AtomicBool::new(false);
        let base = Instant::now();
        let elapsed = Cell::new(Duration::ZERO);
        let mut waits = Vec::new();
        accept_retry_with(&stopping, || base + elapsed.get(), |left| {
            waits.push(left);
            elapsed.set(elapsed.get() + left.min(Duration::from_millis(20)));
            Ok(())
        });
        assert_eq!(waits, [50, 30, 10].map(Duration::from_millis));
        assert_eq!(elapsed.get(), Duration::from_millis(50));
    }
    /// R2／R5：已登記等待後收到停止，假時鐘還在期限之前就必須返回。
    #[test]
    fn r2_r5_retry_stop_does_not_wait_for_deadline() {
        let stopping = AtomicBool::new(false);
        let now = Instant::now();
        let mut calls = 0;
        accept_retry_with(&stopping, || now, |left| {
            assert_eq!(left, Duration::from_millis(50));
            calls += 1;
            stopping.store(true, Ordering::SeqCst);
            Ok(())
        });
        assert_eq!(calls, 1);
    }
}
