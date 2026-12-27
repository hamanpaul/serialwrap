//! D6／G3：讀回背景擷取內容之後的記憶體。大量內容的回應寫出並釋放之後才通知 handler 歸還空頁，而且組裝回應時
//! 不複製內容。以次數與配置大小判定，不依賴時間或常駐頁數。

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sw_daemon::framing::{serve_connection, ConnStop, RpcHandler};
use sw_pal::traits::{PalResult, RpcServerStream};
use sw_proto::pycompat::PyErr;
use sw_proto::pyjson::{self, PyDict, PyValue};

/// 每段內容的長度；其他配置不會剛好是這個大小。
const CHUNK: usize = 4093;

static CHUNK_ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static LIVE_CHUNKS: AtomicIsize = AtomicIsize::new(0);
/// 配置計數是整個行程共用的，兩個以上的測試不得同時進行。
static TURN: Mutex<()> = Mutex::new(());

struct CountChunks;
// SAFETY：只計數，配置與釋放均原樣委派 System。
unsafe impl GlobalAlloc for CountChunks {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() == CHUNK {
            CHUNK_ALLOCATIONS.fetch_add(1, Ordering::SeqCst);
            LIVE_CHUNKS.fetch_add(1, Ordering::SeqCst);
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if layout.size() == CHUNK { LIVE_CHUNKS.fetch_sub(1, Ordering::SeqCst); }
        unsafe { System.dealloc(ptr, layout) }
    }
}
#[global_allocator]
static ALLOCATOR: CountChunks = CountChunks;

/// 每次釋放通知當下：已寫出的回應行數、還活著的內容段數。
#[derive(Default)]
struct Observed {
    lines: AtomicUsize,
    releases: Mutex<Vec<(usize, isize)>>,
}

struct Pages(Arc<Observed>);
impl RpcHandler for Pages {
    /// `chunks` 段內容；`method` 不影響回應，判斷只看回應的形狀。
    fn call(&self, _method: &str, params: &PyDict) -> Result<PyDict, PyErr> {
        let count = params.get("chunks").and_then(PyValue::as_i64).unwrap_or(0);
        let mut out = PyDict::new();
        out.insert("ok", PyValue::Bool(true));
        out.insert("status", params.get("status").cloned().unwrap_or(PyValue::Null));
        out.insert("id", PyValue::from("覆寫"));
        out.insert("chunks", PyValue::List((0..count).map(|_| PyValue::Str("y".repeat(CHUNK))).collect()));
        Ok(out)
    }
    fn request_stop(&self) {}
    fn read_back_released(&self) {
        let lines = self.0.lines.load(Ordering::SeqCst);
        self.0.releases.lock().unwrap().push((lines, LIVE_CHUNKS.load(Ordering::SeqCst)));
    }
}

struct Script {
    input: std::io::Cursor<Vec<u8>>,
    observed: Arc<Observed>,
    output: Arc<Mutex<Vec<u8>>>,
}
impl Read for Script {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> { self.input.read(buf) }
}
impl Write for Script {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.observed.lines.fetch_add(buf.iter().filter(|b| **b == b'\n').count(), Ordering::SeqCst);
        self.output.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}
impl RpcServerStream for Script {
    fn shutdown_read(&mut self) -> PalResult<()> { Ok(()) }
    fn set_read_timeout(&mut self, _d: Option<Duration>) -> PalResult<()> { Ok(()) }
}

/// 在一條連線上依序送出（狀態、段數）的讀取；回傳釋放通知、回應內容與內容段的配置次數。
fn serve(reads: &[(&str, usize)]) -> (Vec<(usize, isize)>, Vec<PyValue>, usize) {
    let _turn = TURN.lock().unwrap_or_else(|e| e.into_inner());
    let observed = Arc::new(Observed::default());
    let output = Arc::new(Mutex::new(Vec::new()));
    let input: String = reads
        .iter()
        .map(|(status, chunks)| {
            format!("{{\"id\":1,\"method\":\"command.result_tail\",\"params\":{{\"status\":\"{status}\",\"chunks\":{chunks}}}}}\n")
        })
        .collect();
    let stream = Script {
        input: std::io::Cursor::new(input.into_bytes()),
        observed: observed.clone(),
        output: output.clone(),
    };
    let before = CHUNK_ALLOCATIONS.load(Ordering::SeqCst);
    serve_connection(Box::new(stream), &Pages(observed.clone()), &ConnStop::new());
    let allocations = CHUNK_ALLOCATIONS.load(Ordering::SeqCst) - before;
    let text = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    let responses = text.lines().map(|line| pyjson::loads(line).unwrap()).collect();
    let releases = observed.releases.lock().unwrap().clone();
    (releases, responses, allocations)
}

#[test]
fn finished_read_back_is_released_after_the_last_page_is_written() {
    // 兩頁內容加一頁空的（讀完）：只在讀完時通知一次，當時三行都已寫出、內容全部釋放。
    let (releases, responses, _) = serve(&[("done", 100), ("done", 20), ("done", 0), ("done", 0)]);
    assert_eq!(releases, vec![(3, 0)]);
    assert_eq!(responses.len(), 4);
}

#[test]
fn unfinished_read_back_is_released_when_the_connection_ends() {
    let (releases, ..) = serve(&[("done", 100)]);
    assert_eq!(releases, vec![(1, 0)], "只讀一頁就離開");
    let (releases, ..) = serve(&[("active", 100), ("active", 0), ("active", 0)]);
    assert_eq!(releases, vec![(3, 0)], "進行中的擷取沒有新內容不算讀完");
}

#[test]
fn small_read_back_never_triggers_a_release() {
    let (releases, ..) = serve(&[("done", 10), ("done", 0), ("done", 10), ("done", 0)]);
    assert_eq!(releases, vec![]);
}

#[test]
fn response_assembly_moves_the_content() {
    let (_, responses, allocations) = serve(&[("done", 100)]);
    assert_eq!(allocations, 100, "內容只由 handler 配置一次，組裝回應時不得複製");
    let PyValue::Dict(response) = &responses[0] else { panic!("回應不是物件") };
    let keys: Vec<&str> = response.0.keys().map(String::as_str).collect();
    assert_eq!(keys, ["id", "ok", "status", "chunks"], "鍵順序不變");
    assert_eq!(response.get("id"), Some(&PyValue::from("覆寫")), "handler 的同名鍵改值、位置不變");
}
