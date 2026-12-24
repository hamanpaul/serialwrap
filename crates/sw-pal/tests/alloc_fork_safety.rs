//! H5：fork 之後、exec 之前的子行程不得配置記憶體（v053 裁決 M4）。
//!
//! `serialwrapd` 的配置器沒有 glibc malloc 的 fork 保護：別的執行緒持有 heap 鎖時 fork，子行程一配置就永遠卡住。
//! 整個測試行程改用同一個配置器，外面包一層計數：只要目前 pid 不是本行程，就把配置與釋放記到共享記憶體頁。
//! 8 條執行緒不停配置的同時，反覆走過產品的五種產生子行程路徑；計數必須是 0，而且沒有一輪卡住。
#![cfg(all(target_os = "linux", feature = "test-fakes"))]

use std::alloc::{GlobalAlloc, Layout};
use std::os::unix::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use sw_pal::heap::ProcessHeap;
use sw_pal::process::{HandlerAbort, HandlerOutcome, HandlerSpec};

const ROUNDS: usize = 150;

/// 父子行程共用的計數；null 表示尚未開始記錄。
static IN_CHILD: AtomicPtr<AtomicUsize> = AtomicPtr::new(std::ptr::null_mut());
static PARENT: AtomicI32 = AtomicI32::new(0);

struct Counting;

fn note() {
    let counter = IN_CHILD.load(Ordering::Acquire);
    // SAFETY: `getpid` 沒有前提；`counter` 非 null 時指向不會解除的共享映射。
    unsafe {
        if !counter.is_null() && libc::getpid() != PARENT.load(Ordering::Relaxed) {
            (*counter).fetch_add(1, Ordering::SeqCst);
        }
    }
}

// SAFETY: 記一筆後以相同引數轉給 `ProcessHeap`；`note` 不配置記憶體。
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note();
        // SAFETY: 由呼叫端保證。
        unsafe { ProcessHeap.alloc(layout) }
    }
    unsafe fn dealloc(&self, block: *mut u8, layout: Layout) {
        note();
        // SAFETY: 由呼叫端保證。
        unsafe { ProcessHeap.dealloc(block, layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note();
        // SAFETY: 由呼叫端保證。
        unsafe { ProcessHeap.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, block: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note();
        // SAFETY: 由呼叫端保證。
        unsafe { ProcessHeap.realloc(block, layout, new_size) }
    }
}

#[global_allocator]
static HEAP: Counting = Counting;

fn start_counting() -> &'static AtomicUsize {
    // SAFETY: 匿名共享映射，檢查過結果；內容為 0，是有效的 `AtomicUsize`，且不解除映射。
    let counter = unsafe {
        let page = libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        assert_ne!(page, libc::MAP_FAILED);
        page.cast::<AtomicUsize>()
    };
    // SAFETY: 同上。
    unsafe {
        PARENT.store(libc::getpid(), Ordering::Relaxed);
        IN_CHILD.store(counter, Ordering::Release);
        &*counter
    }
}

/// 測試不論成敗都收掉工作執行緒與子行程：卡在 heap 鎖的子行程不會自己結束，留著會變成孤兒。
struct Cleanup {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl Cleanup {
    fn kill_children() {
        for task in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
            let children = std::fs::read_to_string(task.path().join("children")).unwrap_or_default();
            for pid in children.split_whitespace() {
                // SAFETY: `kill` 沒有前提；對象是本行程尚未回收的子行程，pid 不會被別人重用。
                unsafe { libc::kill(pid.parse().unwrap(), libc::SIGKILL) };
            }
        }
    }
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        // 先停掉搶鎖的執行緒，之後 fork 的子行程就不會再卡住；已卡住的殺掉後，工作執行緒會自行往下走到結束。
        self.stop.store(true, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(30);
        while self.worker.as_ref().is_some_and(|worker| !worker.is_finished()) && Instant::now() < deadline {
            Self::kill_children();
            std::thread::sleep(Duration::from_millis(10));
        }
        Self::kill_children();
    }
}

// 只有一個測試：對照組必須在沒有其他執行緒配置記憶體時執行，否則它自己就可能卡住。
#[test]
fn children_do_not_touch_the_heap_before_exec() {
    let in_child = start_counting();

    // 對照組：故意在 `pre_exec` 配置，證明計數真的抓得到。
    let mut offender = Command::new("/bin/true");
    // SAFETY: 目前沒有其他執行緒在配置，子行程不會卡在 heap 鎖。
    unsafe {
        offender.pre_exec(|| {
            std::hint::black_box(vec![0u8; 64]);
            Ok(())
        });
    }
    assert!(offender.status().unwrap().success());
    assert!(in_child.swap(0, Ordering::SeqCst) >= 2, "計數抓不到子行程的配置與釋放");

    let stop = Arc::new(AtomicBool::new(false));
    let noise: Vec<_> = (0..8)
        .map(|seed| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut size = seed + 1;
                while !stop.load(Ordering::Relaxed) {
                    // 多數大於快取級距，讓 heap 鎖幾乎一直有人持有。
                    size = (size * 31 + 7) % 4096;
                    std::hint::black_box(vec![0u8; size + 1]);
                }
            })
        })
        .collect();

    let mut cleanup = Cleanup { stop: stop.clone(), worker: None };
    let (progress, rounds) = mpsc::channel();
    cleanup.worker = Some(std::thread::spawn(move || {
        let pal = sw_pal::native();
        let dir = tempfile::tempdir().unwrap();
        for round in 0..ROUNDS {
            let output = pal.env.run(&["/bin/true".into()], Some(Duration::from_secs(20))).unwrap();
            assert_eq!(output.rc, 0);
            let outcome = pal.handlers.run(
                &HandlerSpec {
                    argv: vec!["/bin/true".into()],
                    env: vec![("PATH".into(), "/usr/bin:/bin".into())],
                    stdin: Vec::new(),
                    timeout: Duration::from_secs(20),
                    tail_bytes: 16,
                },
                &HandlerAbort::new(),
            );
            assert!(matches!(outcome, HandlerOutcome::Completed { .. }), "{outcome:?}");
            // exec 失敗時由子行程回報 errno，同樣不得配置。
            assert!(pal.process.spawn_daemon(&["/nonexistent/serialwrapd".into()], &[], true).is_err());
            let child = pal.process.spawn_daemon(&["/bin/true".into()], &[], true).unwrap();
            while pal.process.poll(&child).is_none() {
                std::thread::sleep(Duration::from_millis(1));
            }
            pal.tunnel.spawn_detached(&["/bin/true".into()], &dir.path().join("log")).unwrap();
            if progress.send(round).is_err() {
                return;
            }
        }
    }));
    for round in 0..ROUNDS {
        let finished = rounds.recv_timeout(Duration::from_secs(60));
        assert_eq!(in_child.load(Ordering::SeqCst), 0, "有子行程在 exec 前配置或釋放記憶體（第 {round} 輪）");
        assert_eq!(finished, Ok(round), "第 {round} 輪卡住或失敗");
    }
    stop.store(true, Ordering::Relaxed);
    for thread in noise {
        thread.join().unwrap();
    }
    assert_eq!(in_child.load(Ordering::SeqCst), 0, "有子行程在 exec 前配置或釋放記憶體（收尾時）");
}
