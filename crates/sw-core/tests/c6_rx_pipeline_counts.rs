//! C6 X1～X7：正式 reader／actor／hub 的固定成本；UART 與 console 為記憶體替身。
#![cfg(feature = "test-fakes")]
mod support;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use sw_pal::Clock;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static ALLOCS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
thread_local! { static DRIVER: Cell<bool> = const { Cell::new(false) }; }
struct Meter;
fn record(bytes: usize) {
    if ACTIVE.load(Ordering::Relaxed) && !DRIVER.try_with(Cell::get).unwrap_or(true) {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(bytes as u64, Ordering::Relaxed);
    }
}
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 { record(l.size()); unsafe { System.alloc(l) } }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 { record(l.size()); unsafe { System.alloc_zeroed(l) } }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 { record(n); unsafe { System.realloc(p, l, n) } }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) { unsafe { System.dealloc(p, l) } }
}
#[global_allocator]
static ALLOCATOR: Meter = Meter;

fn ticks() -> u64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    let cols: Vec<_> = stat.rsplit_once(')').unwrap().1.split_whitespace().collect();
    cols[11].parse::<u64>().unwrap() + cols[12].parse::<u64>().unwrap()
}

#[test]
fn c6_full_rx_pipeline_counts() {
    DRIVER.with(|c| c.set(true));
    let native = std::env::var_os("C6_NATIVE_DIR").map(std::path::PathBuf::from);
    for full in [false, true] {
        for opened in [false, true] {
            let dir = native.as_ref().map(|p| p.join(format!("{full}-{opened}")));
            let rig = support::ActorRig::c6_counting_rig(dir).ready();
            let console = opened.then(|| rig.attach_pty_console("c6"));
            rig.inject_rx(b"warmup");
            let settle = || rig.clock.settle_tracker().wait_settled(
                &|| rig.clock.mono_ns(), Duration::from_secs(30)).expect("X6/X7：正式路徑未完成");
            settle();
            if std::env::var_os("C6_INJECT_WAL_FAILURE").is_some() {
                rig.c6_fail_wal_write();
            }
            let (_, seq_before, wakes_before) = rig.c6_counts();
            let (scan_before, notify_before) = rig.rx.c6_cost_counts();
            let written_before = console.as_ref().map_or(0, |c| c.written_len());
            let received_before = rig.rx.total_bytes();
            let chunks = if full { 256 } else { 1024 };
            let payload = vec![b'x'; 4096];
            let mut total = 0usize;
            let cpu_before = ticks();
            let start = Instant::now();
            // 協調執行緒的配置不算；其餘全部執行緒的配置都計入。
            ALLOCS.store(0, Ordering::Relaxed); BYTES.store(0, Ordering::Relaxed);
            eprintln!("C6_TRACE_BEGIN");
            ACTIVE.store(true, Ordering::SeqCst);
            for i in 0..chunks {
                let n = if full { 4096 } else { 11 + i % 50 };
                rig.dev.push_rx(&payload[..n]);
                settle();
                total += n;
                assert_eq!(rig.rx.total_bytes(), received_before + total as u64, "X6：每塊已發布");
                if let Some(c) = &console {
                    assert_eq!(c.written_len(), written_before + total, "X7：hub 已處理每塊");
                }
                rig.clock.advance_now(Duration::from_nanos(if full { 1 } else { n as u64 * 1_000_000_000 / 11520 }));
            }
            settle();
            ACTIVE.store(false, Ordering::SeqCst);
            eprintln!("C6_TRACE_END");
            let allocations = (ALLOCS.load(Ordering::Relaxed), BYTES.load(Ordering::Relaxed));
            let (queries, seq, wakes) = rig.c6_counts();
            let (scan, notify) = rig.rx.c6_cost_counts();
            assert_eq!(seq - seq_before, chunks as u64, "X1/X6：每塊一筆 WAL");
            if opened {
                assert_eq!(wakes - wakes_before, chunks as u64, "X11：有人時逐塊立即喚醒");
            } else {
                assert!((wakes - wakes_before) as f64 / chunks as f64 <= 0.15, "X11：無人時合併喚醒");
            }
            if let Some(c) = &console {
                assert!(c.written()[written_before..].iter().all(|b| *b == b'x'), "X7：console 位元組一致");
            }
            eprintln!("C6_PIPELINE full={full} console={opened} chunks={chunks} bytes={total} allocations={allocations:?} queries={queries:?} hub_wakes={} condvar_notifies={} trim_scanned={} cpu_ticks={} wall_us={}", wakes-wakes_before, notify-notify_before, scan-scan_before, ticks()-cpu_before, start.elapsed().as_micros());
        }
    }
}


#[test]
fn c6_rejects_wal_failure_after_warmup() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "c6_full_rx_pipeline_counts", "--nocapture"])
        .env("C6_INJECT_WAL_FAILURE", "1").env_remove("C6_NATIVE_DIR")
        .output().unwrap();
    assert!(!output.status.success(), "暖身後 WAL 失敗必須讓計數驗收失敗");
    assert!(String::from_utf8_lossy(&output.stdout).contains("WAL 寫入失敗"), "失敗必須來自 WAL 驗證：{output:?}");
}
