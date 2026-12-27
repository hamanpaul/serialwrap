//! 0.5.3：daemon 的 glibc arena 不隨常駐執行緒數量成長。
//! 每次在全新的子行程量配置器，避免其他測試已建立的 arena 干擾上限。

#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::process::Command;
use std::sync::{Arc, Barrier};

fn arena_count() -> usize {
    unsafe {
        let mut data = std::ptr::null_mut();
        let mut len = 0;
        let stream = libc::open_memstream(&mut data, &mut len);
        assert!(!stream.is_null(), "建立配置器統計 stream");
        let rc = libc::malloc_info(0, stream);
        assert_eq!(libc::fclose(stream), 0, "關閉配置器統計 stream");
        assert_eq!(rc, 0, "讀取 glibc arena 統計");
        let text = String::from_utf8_lossy(std::slice::from_raw_parts(data.cast::<u8>(), len));
        let count = text.matches("<heap nr=").count();
        libc::free(data.cast());
        count
    }
}

#[test]
fn daemon_parallel_allocations_keep_at_most_two_arenas() {
    const CHILD: &str = "SW_V053_ARENA_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "daemon_parallel_allocations_keep_at_most_two_arenas", "--nocapture"])
            .env(CHILD, "1")
            .env_remove("MALLOC_ARENA_MAX")
            .env_remove("MALLOC_ARENA_TEST")
            .env_remove("GLIBC_TUNABLES")
            .output()
            .unwrap();
        assert!(output.status.success(), "隔離 arena 測試失敗：\n{}\n{}",
            String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return;
    }

    // 只建立平台能力包，不啟動 daemon、不開啟任何序列埠或設定／狀態檔。
    let _platform = sw_pal::native_daemon();
    let gate = Arc::new(Barrier::new(17));
    let mut threads = Vec::new();
    for thread in 0..16 {
        let gate = gate.clone();
        threads.push(std::thread::spawn(move || {
            gate.wait();
            let mut blocks = Vec::new();
            for i in 0..1024 {
                blocks.push(vec![thread as u8; 1024 + i % 1024]);
            }
            gate.wait();
            gate.wait();
            // 所有配置在統計完成前仍存活，不能靠提前釋放或少做工作通過。
            for block in blocks {
                assert!(block.iter().all(|b| *b == thread as u8));
            }
        }));
    }
    gate.wait();
    gate.wait();
    let arenas = arena_count();
    gate.wait();
    for thread in threads { thread.join().unwrap(); }
    assert!((1..=2).contains(&arenas), "16 條 daemon 執行緒配置後有 {arenas} 個 arena，應不超過 2");
}

fn anonymous_kib() -> usize {
    use std::io::Read;
    // 以 stack buffer 讀取，避免統計自身的小配置卡住待測 arena 的頂端。
    let mut file = std::fs::File::open("/proc/self/smaps_rollup").unwrap();
    let mut buf = [0u8; 4096];
    let len = file.read(&mut buf).unwrap();
    assert!(len < buf.len(), "smaps_rollup 必須完整讀入");
    let text = std::str::from_utf8(&buf[..len]).unwrap();
    text.lines().find_map(|line| line.strip_prefix("Anonymous:"))
        .unwrap().split_whitespace().next().unwrap().parse().unwrap()
}

/// 由主執行緒 helper 量小配置，避免測試 harness 的 secondary arena 掩蓋主 heap 反覆伸縮。
#[cfg(feature = "test-fakes")]
#[test]
fn daemon_reuses_small_top_pages_between_bursts() {
    let output = Command::new(env!("CARGO_BIN_EXE_v053_allocator_harness"))
        .env_remove("MALLOC_TRIM_THRESHOLD_")
        .env_remove("MALLOC_TOP_PAD_")
        .env_remove("MALLOC_MMAP_THRESHOLD_")
        .env_remove("MALLOC_ARENA_MAX")
        .env_remove("GLIBC_TUNABLES")
        .output().unwrap();
    eprint!("{}", String::from_utf8_lossy(&output.stderr));
    assert!(output.status.success(), "隔離重用測試失敗：{}", String::from_utf8_lossy(&output.stdout));
}

#[test]
fn daemon_releases_top_pages_after_temporary_allocations() {
    const CHILD: &str = "SW_V053_TRIM_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "daemon_releases_top_pages_after_temporary_allocations", "--nocapture"])
            .env(CHILD, "1")
            .env_remove("MALLOC_TRIM_THRESHOLD_")
            .env_remove("MALLOC_TOP_PAD_")
            .env_remove("MALLOC_MMAP_THRESHOLD_")
            .env_remove("MALLOC_ARENA_MAX")
            .env_remove("GLIBC_TUNABLES")
            .output().unwrap();
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success(), "隔離歸還測試失敗：\n{}\n{}",
            String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return;
    }
    let _platform = sw_pal::native_daemon();
    // 每份小於產品 mmap 分界；統計容器先配置，避免其成長釘住 heap 頂端。
    let mut blocks = Vec::with_capacity(128);
    for _ in 0..4 { std::hint::black_box(anonymous_kib()); }
    let before = anonymous_kib();
    let arena_before = unsafe { libc::mallinfo2() };
    for i in 0..128 { blocks.push(vec![i as u8; 8 * 1024]); }
    let arena_peak = unsafe { libc::mallinfo2() };
    for (i, block) in blocks.iter().enumerate() {
        assert!(block.iter().all(|byte| *byte == i as u8));
    }
    assert_eq!(arena_peak.hblks, arena_before.hblks, "頂端歸還測試不能靠 mmap 配置通過");
    assert_eq!(arena_peak.hblkhd, arena_before.hblkhd, "mmap 配置量必須維持不變");
    assert!(arena_peak.uordblks >= arena_before.uordblks + 1024 * 1024,
        "1 MiB 暫存必須確實來自 arena：{} -> {} bytes", arena_before.uordblks, arena_peak.uordblks);
    let peak = anonymous_kib();
    assert!(peak >= before + 960, "暫存配置必須實際觸及至少 960 KiB：{before} -> {peak}");
    while blocks.pop().is_some() {}
    let after = anonymous_kib();
    eprintln!("匿名頁 KiB：配置前 {before}，峰值 {peak}，釋放後 {after}");
    assert!(after <= before + 64, "釋放後仍留下超過 64 KiB 暫存頁：{before} -> {after}");
}

/// 中型配置須由正式組裝點設的 mmap 分界生效；與 arena 頂端歸還分開驗證。
#[test]
fn daemon_maps_medium_allocations_after_startup_holes_are_consumed() {
    const CHILD: &str = "SW_V053_MMAP_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "daemon_maps_medium_allocations_after_startup_holes_are_consumed", "--nocapture"])
            .env(CHILD, "1")
            .env_remove("MALLOC_TRIM_THRESHOLD_")
            .env_remove("MALLOC_TOP_PAD_")
            .env_remove("MALLOC_MMAP_THRESHOLD_")
            .env_remove("MALLOC_MMAP_MAX_")
            .env_remove("MALLOC_ARENA_MAX")
            .env_remove("GLIBC_TUNABLES")
            .output().unwrap();
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success(), "隔離 mmap 分界測試失敗：\n{}\n{}",
            String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return;
    }
    // 先給定較高分界，正式 native_daemon 必須覆寫；不能依賴主機的 glibc 預設值。
    assert_eq!(unsafe { libc::mallopt(libc::M_MMAP_THRESHOLD, 2 * 1024 * 1024) }, 1);
    let _platform = sw_pal::native_daemon();
    const BLOCK: usize = 32 * 1024;
    // 允許重用既有 arena 空洞；工作量超過全部既有空槽再加 64 份中型配置。
    let count = unsafe { libc::mallinfo2() }.fordblks / BLOCK + 64;
    let mut blocks = Vec::with_capacity(count);
    let before = unsafe { libc::mallinfo2() };
    for i in 0..count { blocks.push(vec![i as u8; BLOCK]); }
    let peak = unsafe { libc::mallinfo2() };
    for (i, block) in blocks.iter().enumerate() {
        assert!(block.iter().all(|byte| *byte == i as u8));
    }
    eprintln!("32 KiB 暫存 {count} 份，啟動空槽 {} bytes，mmap 筆數 {} -> {}，mmap bytes {} -> {}",
        before.fordblks, before.hblks, peak.hblks, before.hblkhd, peak.hblkhd);
    assert!(peak.hblks >= before.hblks + 32, "既有空洞用完後至少 32 份中型配置須走 mmap");
    assert!(peak.hblkhd >= before.hblkhd + 32 * BLOCK, "mmap bytes 必須涵蓋至少 1 MiB 中型暫存");
    while blocks.pop().is_some() {}
    let after = unsafe { libc::mallinfo2() };
    assert_eq!(after.hblks, before.hblks, "全部中型配置釋放後須解除 mmap");
    assert_eq!(after.hblkhd, before.hblkhd, "不得留下 mmap 暫存頁");
}

/// 結案後才空出的 arena 中段頁也須歸還；保留交錯的小配置，不能只靠頂端 free。
#[cfg(feature = "test-fakes")]
#[test]
fn finalized_capture_releases_fragmented_temporary_pages_on_existing_writer() {
    const CHILD: &str = "SW_CAPTURE_FRAGMENT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "finalized_capture_releases_fragmented_temporary_pages_on_existing_writer", "--nocapture"])
            .env(CHILD, "1")
            .env_remove("GLIBC_TUNABLES")
            .output().unwrap();
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success(), "碎片頁回歸失敗：{}", String::from_utf8_lossy(&output.stdout));
        return;
    }
    // 僅對本測試行程的 glibc 設定與自己的 spool 目錄操作。
    let _platform = sw_pal::native_daemon();
    use std::time::{Duration, Instant};
    use sw_pal::spool::{ChunkStore, Spool};
    let root = tempfile::tempdir().unwrap();
    let spool = Spool::open(&*sw_pal::spool_fs::native(), &root.path().join("spool"), Arc::new(|_| {})).unwrap();
    let store = ChunkStore::new("bg-fragment", Some(spool.clone()));
    store.push("retained", 8);
    assert!(spool.wait_idle(Duration::from_secs(5)));
    let mut blocks = Vec::with_capacity(128);
    let mut pins = Vec::with_capacity(16);
    sw_pal::spool_fs::release_free_heap();
    let before = anonymous_kib();
    // 每份小於 16 KiB mmap 分界，保留中段釘住頁，仍須由既有 writer 歸還碎片。
    for i in 0..16 {
        for j in 0..8 { blocks.push(vec![(i * 8 + j) as u8; 8 * 1024]); }
        pins.push(vec![i as u8; 4096]);
    }
    let peak = anonymous_kib();
    assert!(peak >= before + 960, "測試必須實際觸及暫存頁：{before} -> {peak}");
    for (i, block) in blocks.iter().enumerate() { assert!(block.iter().all(|b| *b == i as u8)); }
    blocks.clear();
    let fragmented = anonymous_kib();
    assert!(fragmented >= before + 960, "中段空頁須仍留在 heap，不能靠 mmap 釋放通過：{before} -> {fragmented}");
    let trims = spool.heap_trims();
    assert!(spool.writer_running(), "沿用已有的落地檔執行緒");
    store.compact_index();
    let until = Instant::now() + Duration::from_secs(2);
    while spool.heap_trims() == trims && Instant::now() < until { std::thread::yield_now(); }
    let after = anonymous_kib();
    eprintln!("匿名頁 KiB：配置前 {before}，峰值 {peak}，中段釋放後 {fragmented}，結案後 {after}");
    assert!(after <= before + 256, "結案後仍留下超過 256 KiB 的釘住頁與碎片：{before} -> {after}");
    for (i, pin) in pins.iter().enumerate() { assert!(pin.iter().all(|b| *b == i as u8)); }
    assert_eq!(store.read(0, 1).unwrap(), vec!["retained"]);
    assert_eq!(spool.writer_spawn_count(), 1, "沿用原 writer");
    let trims = spool.heap_trims();
    let observed = Instant::now();
    let first = *spool.heap_trim_times_for_test().last().unwrap();
    // 觀測執行緒晚醒不得縮短 writer 的實際間隔。
    std::thread::sleep(Duration::from_millis(80));
    store.compact_index();
    store.compact_index();
    while spool.heap_trims() == trims && observed.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(spool.heap_trims(), trims + 1, "結案請求合併為一次整理");
    let second = *spool.heap_trim_times_for_test().last().unwrap();
    assert!(second.duration_since(first) >= sw_pal::spool::HEAP_TRIM_MIN_INTERVAL,
        "沿用原有整理間隔");
    spool.shutdown();
    store.compact_index();
    assert!(!spool.writer_running(), "停止後的請求不能另開 writer");
    assert_eq!(spool.writer_spawn_count(), 1);
    let cold = Spool::open(&*sw_pal::spool_fs::native(), &root.path().join("cold"), Arc::new(|_| {})).unwrap();
    ChunkStore::new("cold", Some(cold.clone())).compact_index();
    assert!(!cold.writer_running(), "沒有 writer 時不能只為整理空頁建立執行緒");
    assert_eq!(cold.writer_spawn_count(), 0);
    cold.shutdown();
}

/// N8：結案固定發生在最後一次整理完成與 writer 回鎖之間。
#[cfg(feature = "test-fakes")]
#[test]
fn idle_writer_consumes_close_request_before_exit() {
    use std::time::Duration;
    use sw_pal::spool::{ChunkStore, Spool, SpoolOptions};
    let root = tempfile::tempdir().unwrap();
    let spool = Spool::open_with(&*sw_pal::spool_fs::native(), &root.path().join("spool"),
        Arc::new(|_| {}), SpoolOptions { writer_idle: Duration::from_millis(50), ..SpoolOptions::default() }).unwrap();
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let (a, b) = (entered.clone(), release.clone());
    spool.set_idle_trim_hook_for_test(Arc::new(move || { a.wait(); b.wait(); }));
    let store = ChunkStore::new("idle-race", Some(spool.clone()));
    store.push("retained", 8);
    entered.wait();
    let first = *spool.heap_trim_times_for_test().last().unwrap();
    store.compact_index();
    release.wait();
    assert!(spool.wait_writer_stopped(Duration::from_secs(4)), "請求處理後 writer 必須退出");
    let times = spool.heap_trim_times_for_test();
    assert_eq!(times.len(), 2, "回鎖前的新請求須由原 writer 消費");
    assert!(times[1].duration_since(first) >= sw_pal::spool::HEAP_TRIM_MIN_INTERVAL);
    assert_eq!(spool.writer_spawn_count(), 1);
    assert_eq!(store.read(0, 1).unwrap(), vec!["retained"]);
    spool.shutdown();
}
