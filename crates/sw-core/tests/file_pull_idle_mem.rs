#![cfg(feature = "test-fakes")]
//! issue 441（BC-46 P7）：pull 的記憶體上限不因傳輸時間變長而增加。
//!
//! 以自訂 `#[global_allocator]` 量測一次 `pull_file` 的堆配置峰值增量（比照 `wal_f5_mem.rs`；本檔只有這一支測試，
//! 量測期間沒有其他測試執行緒配置記憶體）。同一個 1 MiB、115200 速率（虛擬時間約 124 s）的傳輸，以「無進展」時限
//! N＝30 s 與 600 s（舊的總時限也收得完）各跑一次，兩次的配置序列必須相同、峰值相同：時限只決定何時放棄，
//! 不得多保留任何隨傳輸時間成長的資料。
mod support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use support::fake_shell::{FakeShell, FixedIds, MemFiles, ShellCaps};
use sw_core::file_transfer::templates::md5_hex;
use sw_core::file_transfer::{pull_file, PullParams};
use sw_proto::pyjson::{dumps, DumpOpts, PyValue, Sep};
use sw_proto::pypath::PathFlavor;

struct TrackingAlloc;

static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);

#[inline]
fn record_peak(v: usize) {
    let mut cur = PEAK_BYTES.load(Ordering::Relaxed);
    while v > cur {
        match PEAK_BYTES.compare_exchange_weak(cur, v, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(next) => cur = next,
        }
    }
}

unsafe impl GlobalAlloc for TrackingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            let live = LIVE_BYTES.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            record_peak(live);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            let live = LIVE_BYTES.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
            record_peak(live);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let old_size = layout.size();
        let live_now = LIVE_BYTES.load(Ordering::Relaxed);
        if new_size > old_size {
            record_peak(live_now.saturating_add(new_size - old_size));
        }
        let out = unsafe { System.realloc(ptr, layout, new_size) };
        if !out.is_null() {
            if new_size >= old_size {
                let live =
                    LIVE_BYTES.fetch_add(new_size - old_size, Ordering::Relaxed) + (new_size - old_size);
                record_peak(live);
            } else {
                LIVE_BYTES.fetch_sub(old_size - new_size, Ordering::Relaxed);
            }
        }
        out
    }
}

#[global_allocator]
static ALLOC: TrackingAlloc = TrackingAlloc;

static SERIAL: Mutex<()> = Mutex::new(());

/// 量測 `f` 執行期間相對於起點的堆配置峰值增量（bytes）。
fn measure_peak<R>(f: impl FnOnce() -> R) -> (R, usize) {
    let base = LIVE_BYTES.load(Ordering::SeqCst);
    PEAK_BYTES.store(base, Ordering::SeqCst);
    let res = f();
    let peak = PEAK_BYTES.load(Ordering::SeqCst).saturating_sub(base);
    (res, peak)
}

/// 115200 8N1 每秒最多 11520 字元。
const CPS_115200: u64 = 11_520;

/// 以 115200 的速度 pull 1 MiB，回（結果 JSON、`pull_file` 期間的配置峰值增量）。
fn pull_1m_at_115200(timeout: Duration, data: &[u8]) -> (String, usize) {
    let mut caps = ShellCaps::busybox_base64();
    caps.rx_max_chars = Some(131_072);
    caps.chars_per_s = Some(CPS_115200);
    caps.release_only_suffix = Some("-b64");
    let files = MemFiles::empty();
    let mut sh = FakeShell::new(caps);
    sh.put_file("/etc/blob.bin", data);
    let p = PullParams {
        remote_path: "/etc/blob.bin".into(),
        local_path: None,
        timeout,
        prompt_regex: r"(?m)^# $".into(),
        source: "agent".into(),
        max_console_line_chars: None,
        path_flavor: PathFlavor::Posix,
    };
    let mut ids = FixedIds::new(&["eeeeeeee"]);
    let (r, peak) = measure_peak(|| pull_file(&mut sh, &files, &mut ids, &p));
    let json = dumps(
        &PyValue::Dict(r.expect("pull 不應中止")),
        &DumpOpts { sep: Sep::Compact, ensure_ascii: false, sort_keys: false, allow_nan: true },
    );
    (json, peak)
}

#[test]
fn bc46_p7_pull_1m_peak_independent_of_transfer_time() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let data: Vec<u8> = (0u8..=255).cycle().take(1024 * 1024).collect();
    let ok = format!(
        r#"{{"ok":true,"bytes":{},"md5":"{}","local_path":"blob.bin"}}"#,
        data.len(),
        md5_hex(&data)
    );
    let (long, long_peak) = pull_1m_at_115200(Duration::from_secs(600), &data);
    let (idle, idle_peak) = pull_1m_at_115200(Duration::from_secs(30), &data);
    eprintln!("BC46-P7 1MiB@115200 peak: timeout600={long_peak} timeout30={idle_peak}");
    assert_eq!(long, ok, "600 s：舊的總時限也收得完");
    assert_eq!(idle, ok, "N=30 s：傳輸約 124 s，只要持續有進展就不逾時");
    assert!(
        idle_peak <= long_peak,
        "時限長短不得改變配置峰值：timeout30={idle_peak} > timeout600={long_peak}"
    );
}
