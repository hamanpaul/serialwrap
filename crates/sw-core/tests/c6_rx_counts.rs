//! C6：可重複的同步 RX 熱段計數。只量 WAL、視窗與 hub 入列，不宣稱為整個 daemon 的 syscall trace。
#![cfg(feature = "test-fakes")]
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::Path;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use sw_core::human_console::hub::{HubStatus, HubTap};
use sw_core::{
    uart_bridge::RxShared,
    wal::{WalAppendReq, WalConfig, WalWriter},
};
use sw_pal::console_pty::ConsoleIo;
use sw_pal::fakes::{clock::FakeClock, console::FakeIo, wal_fs::FakeWalFs};
use sw_pal::wal_fs::{NativeWalFs, WalFs};
use sw_pal::{FileIdentity, IoWaker};
thread_local! { static COST: Cell<Option<(u64, u64)>> = const { Cell::new(None) }; }
struct Meter;
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        COST.with(|c| {
            if let Some((n, b)) = c.get() {
                c.set(Some((n + 1, b + l.size() as u64)))
            }
        });
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        COST.with(|c| {
            if let Some((a, b)) = c.get() {
                c.set(Some((a + 1, b + n as u64)))
            }
        });
        unsafe { System.realloc(p, l, n) }
    }
}
#[global_allocator]
static ALLOC: Meter = Meter;
struct Waker(AtomicU64);
impl IoWaker for Waker {
    fn wake(&self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}
fn ticks() -> Option<u64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let words: Vec<_> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    Some(words.get(11)?.parse::<u64>().ok()? + words.get(12)?.parse::<u64>().ok()?)
}
#[test]
fn c6_rx_operation_counts() {
    // 原生模式只在呼叫者指定的隔離目錄建立 WAL，不接觸裝置或 daemon。
    let native_dir = std::env::var_os("C6_NATIVE_DIR").map(std::path::PathBuf::from);
    for full in [false, true] {
        for opened in [false, true] {
            let fs = FakeWalFs::new();
            fs.force_path_identity(Path::new("/c6"), Some(FileIdentity(1, 1)));
            let dir = native_dir.as_ref().map_or_else(
                || "/c6".into(),
                |root| root.join(format!("{full}-{opened}")),
            );
            let wal_fs: Arc<dyn WalFs> = if native_dir.is_some() {
                Arc::new(NativeWalFs)
            } else {
                fs.clone()
            };
            let clock = FakeClock::at(1, 0);
            let wal = WalWriter::open(
                WalConfig {
                    dir,
                    rotate_bytes: u64::MAX,
                },
                wal_fs,
                clock.clone(),
            );
            let rx = RxShared::new(131072, 0);
            let (tx, hub_rx) = crossbeam_channel::bounded(1);
            let waker = Arc::new(Waker(AtomicU64::new(0)));
            let tap = HubTap {
                rx: tx,
                waker: waker.clone(),
                status: Arc::new(HubStatus::new()),
            };
            let mut console = FakeIo::unbounded();
            let bytes = vec![b'x'; 4096];
            // 先暖身開 handle、配置初始容量，再歸零計數。
            assert!(
                wal.append(WalAppendReq {
                    com: "COM0",
                    dir: "RX",
                    source: "device",
                    payload: b"x",
                    cmd_id: None,
                    loss_flag: false,
                    meta: None
                })
                .ok
            );
            fs.take_query_counts();
            let count = if full { 256 } else { 1024 };
            let mut total = 0;
            let cpu_before = ticks();
            let start = Instant::now();
            // syscall 追蹤器以標記排除建構、暖身及列印；標記本身不計入。
            eprintln!("C6_TRACE_BEGIN");
            COST.with(|c| c.set(Some((0, 0))));
            for i in 0..count {
                let n = if full { 4096 } else { 11 + i % 50 };
                let data = &bytes[..n];
                total += n;
                let at = if full {
                    i as u64 + 1
                } else {
                    total as u64 * 1_000_000_000 / 11520
                };
                assert!(
                    wal.append(WalAppendReq {
                        com: "COM0",
                        dir: "RX",
                        source: "device",
                        payload: data,
                        cmd_id: None,
                        loss_flag: false,
                        meta: None
                    })
                    .ok
                );
                rx.append(data, at, 1, i as u64 + 1);
                assert!(tap.push(data, &|_| panic!("hub 不應丟資料")));
                let item = hub_rx.try_recv().unwrap();
                if opened {
                    assert_eq!(console.try_write(&item).unwrap(), n);
                }
                clock.advance_now(Duration::from_nanos(if full {
                    1
                } else {
                    n as u64 * 1_000_000_000 / 11520
                }));
            }
            let allocations = COST.with(|c| c.replace(None).unwrap());
            eprintln!("C6_TRACE_END");
            let elapsed = start.elapsed();
            let cpu = ticks()
                .zip(cpu_before)
                .map(|(after, before)| after - before);
            let query = fs.take_query_counts();
            let (scanned, notifies) = rx.c6_cost_counts();
            eprintln!("C6 native={} full={full} console={opened} chunks={count} bytes={total} queries={query:?} allocations={allocations:?} hub_wakes={} condvar_notifies={notifies} trim_scanned={scanned} cpu_ticks={cpu:?} wall_us={}",native_dir.is_some(),waker.0.load(Ordering::Relaxed),elapsed.as_micros());
            assert_eq!(
                waker.0.load(Ordering::Relaxed),
                count as u64,
                "X5：hub 保留相同行為"
            );
            assert_eq!(wal.current_seq(), count as u64 + 1, "X6：未延後 WAL");
        }
    }
}
