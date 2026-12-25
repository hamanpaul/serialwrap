//! 0.5.3 D2 P6：完成命令輸出落地門檻的量測依據（計數配置器，整個行程的存活 bytes）。
//!
//! 登錄表只保留最近 512 筆完成紀錄：先以空輸出的 600 筆把登錄表填到穩態，再以 512 筆指定大小的輸出把它們
//! 全部換掉，兩者存活配置的差除以 512 即每筆輸出額外留在記憶體的 bytes。對每個大小各量「全放記憶體」與
//! 「落地」，落地時等寫入執行緒收工後才量。
//! 落地紀錄的固定成本（索引、檔名、計數）與輸出大小無關；門檻取在固定成本之上、遠低於 4 KB 的 1024 bytes，
//! 使 1 KB 以下的小輸出不產生檔案與 I/O，4 KB 以上的輸出至少省一半。數字見執行時的 stderr 與 changelog。
#![cfg(feature = "test-fakes")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::Arc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Duration;

use sw_core::arbiter::{CmdOutcome, CommandRegistry, SubmitOrigin, SubmitReq};
use sw_core::spool::{OUTPUT_SPOOL_MIN_BYTES, Spool, spool_dir_for};
use sw_proto::pyjson::{PyDict, PyValue};

struct Counting;

static LIVE: AtomicIsize = AtomicIsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LIVE.fetch_add(new_size as isize - layout.size() as isize, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn live() -> isize {
    LIVE.load(Ordering::SeqCst)
}

fn req() -> SubmitReq {
    SubmitReq {
        session_id: "p:COM0".into(),
        command: "cat x".into(),
        source: "agent".into(),
        mode: "line".into(),
        timeout_s: 10.0,
        priority: 10,
        expected_duration_s: None,
        completion_regex: None,
        expect_reboot: false,
        trusted_human: false,
        secret_tx: None,
        origin: SubmitOrigin::Rpc,
    }
}

fn complete(r: &CommandRegistry, id: &str, stdout: &str) {
    r.admit(req(), true, id.into(), "2026-12-25T00:00:00+00:00").ok().expect("admit");
    r.mark_running(id, "2026-12-25T00:00:01+00:00");
    let mut d = PyDict::new();
    d.insert("ok", PyValue::from(true));
    d.insert("stdout", PyValue::from(stdout));
    r.complete(id, CmdOutcome::Result(d), "2026-12-25T00:00:02+00:00");
}

/// 512 筆、每筆 `size` bytes 的輸出：每筆紀錄比空輸出紀錄多留的存活配置（bytes）。
fn per_record(spool: Option<&Arc<Spool>>, size: usize) -> isize {
    let r = CommandRegistry::new();
    if let Some(s) = spool {
        assert!(r.set_spool(s.clone()));
    }
    // 暖機：以空輸出把登錄表填到 512 筆上限，佇列與登錄表的容量先長到穩態，再開始量。
    for i in 0..600 {
        complete(&r, &format!("w{i:04}"), "");
    }
    if let Some(s) = spool {
        assert!(s.wait_idle(Duration::from_secs(30)));
    }
    let before = live();
    for i in 0..512 {
        complete(&r, &format!("c{i:04}"), &"a".repeat(size));
    }
    if let Some(s) = spool {
        assert!(s.wait_idle(Duration::from_secs(30)));
    }
    let after = live();
    drop(r);
    if let Some(s) = spool {
        assert!(s.wait_idle(Duration::from_secs(30)));
    }
    (after - before) / 512
}

#[test]
fn p6_threshold_is_backed_by_per_record_retained_bytes() {
    let root = std::env::temp_dir().join(format!("sw-v053-d2m-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let spool = Spool::open(&*sw_pal::spool_fs::native(), &spool_dir_for(&root), Arc::new(|_m: String| {}))
        .expect("開啟落地檔目錄");
    let mut rows = Vec::new();
    for size in [1025usize, 2048, 4096, 16_384, 100_000] {
        let mem = per_record(None, size);
        let disk = per_record(Some(&spool), size);
        eprintln!("D2-P6 size={size} 記憶體={mem} 落地={disk}（bytes／筆）");
        rows.push((size, mem, disk));
    }
    for &(size, mem, disk) in &rows {
        assert!(disk < mem, "{size}：落地後每筆應較小（記憶體 {mem}、落地 {disk}）");
        // 落地紀錄的成本與輸出大小無關：不超過門檻本身。
        assert!(disk <= OUTPUT_SPOOL_MIN_BYTES as isize, "{size}：落地每筆 {disk} bytes");
    }
    let (_, mem4k, disk4k) = rows[2];
    assert!(disk4k * 2 <= mem4k, "4 KB 輸出至少省一半：記憶體 {mem4k}、落地 {disk4k}");
    spool.shutdown();
    let _ = std::fs::remove_dir_all(&root);
}
