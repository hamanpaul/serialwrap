//! issue 171 L7：停用等級不格式化、不配置；預設等級下 RX 熱路徑不多讀等級。
//!
//! 以計數判定（配置次數、格式化次數、等級讀取次數），不以耗時判定。獨立測試執行檔：全域配置器只在本檔生效。

#![cfg(feature = "test-fakes")]

mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use support::{ManagerRig, SHELL_PROFILE};
use sw_core::daemon_log::{self, counters, set_level, Level, SessionLogView};
use sw_core::dlog;

/// 只計本執行緒的配置次數（其他執行緒的背景配置不干擾判定）。
struct Counting;

thread_local! {
    static ALLOCS: Cell<u64> = const { Cell::new(0) };
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let _ = ALLOCS.try_with(|c| c.set(c.get() + 1));
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn allocs() -> u64 {
    ALLOCS.with(|c| c.get())
}

static SERIAL: Mutex<()> = Mutex::new(());

/// 被格式化時計數的參數。
struct Probe<'a>(&'a AtomicUsize);

impl fmt::Display for Probe<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fetch_add(1, Ordering::SeqCst);
        f.write_str("probe")
    }
}

#[test]
fn l7_disabled_level_does_not_format_or_allocate() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    set_level(Level::Warning);
    let calls = AtomicUsize::new(0);
    let formats0 = counters::formats();
    let reads0 = counters::level_reads();
    let a0 = allocs();
    for i in 0..100u32 {
        dlog!(Level::Debug, "rpc", "method={} n={}", Probe(&calls), i);
        dlog!(Level::Info, "daemon_lock", "lock={}", Probe(&calls));
    }
    let a1 = allocs();
    assert_eq!(a1 - a0, 0, "停用等級不得配置");
    assert_eq!(calls.load(Ordering::SeqCst), 0, "停用等級不得格式化參數");
    assert_eq!(counters::formats() - formats0, 0, "停用等級不得格式化記錄");
    assert_eq!(
        counters::level_reads() - reads0,
        200,
        "每個記錄點只讀一次等級"
    );
}

#[test]
fn l7_enabled_level_formats_once_per_record() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    set_level(Level::Debug);
    let calls = AtomicUsize::new(0);
    let formats0 = counters::formats();
    dlog!(Level::Debug, "rpc", "method={}", Probe(&calls));
    set_level(Level::Warning);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "參數只格式化一次（file 與 stderr 共用）"
    );
    assert_eq!(counters::formats() - formats0, 1);
}

#[test]
fn l7_info_level_reprobe_change_does_not_format_or_allocate() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let before = SessionLogView {
        state: "ATTACHED",
        quiet: false,
        boot_evidence: false,
        reconfirm: false,
        bootloader: false,
        reprobe_at: None,
        reprobe_attempts: 0,
    };
    let after = SessionLogView {
        reprobe_at: Some(3_000_000_000),
        reprobe_attempts: 1,
        ..before
    };
    let log = |a: &SessionLogView, b: &SessionLogView| {
        daemon_log::log_session_changes("COM2", "p:COM2", a, b, "OpFinished", None, 0);
    };
    set_level(Level::Info);
    let formats0 = counters::formats();
    let a0 = allocs();
    log(&before, &after);
    let a1 = allocs();
    let formats1 = counters::formats();
    set_level(Level::Debug);
    log(&before, &after);
    let formats2 = counters::formats();
    set_level(Level::Warning);
    assert_eq!(formats1 - formats0, 0, "DEBUG 停用時不得格式化重探記錄");
    assert_eq!(a1 - a0, 0, "DEBUG 停用時不得為重探記錄配置記憶體");
    assert_eq!(formats2 - formats1, 1, "DEBUG 啟用時照常記錄");
}

#[test]
fn l7_rx_hot_path_reads_no_level_at_default() {
    let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    set_level(Level::Warning);
    let m = ManagerRig::single_target(SHELL_PROFILE).ready();
    // 等 READY 後的收尾事件消化完，再開始計數。
    std::thread::sleep(Duration::from_millis(200));
    let reads0 = counters::level_reads();
    for i in 0..300 {
        m.dev
            .push_rx(format!("rx-burst-line-{i:04}\r\n").as_bytes());
    }
    m.dev.push_rx(b"RX-COST-END-MARK\r\n");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let mirror =
            String::from_utf8_lossy(&m.wfs.contents(&m.wal.mirror_path()).unwrap_or_default())
                .into_owned();
        if mirror.contains("RX-COST-END-MARK") {
            break;
        }
        assert!(Instant::now() < deadline, "RX 未在期限內寫入 mirror");
        std::thread::sleep(Duration::from_millis(20));
    }
    let reads = counters::level_reads() - reads0;
    drop(m);
    assert_eq!(
        reads, 0,
        "預設等級下 RX 熱路徑不得讀等級（actor 啟動時已快取）"
    );
    let _ = daemon_log::level();
}
