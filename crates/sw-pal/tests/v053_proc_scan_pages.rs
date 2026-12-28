//! 0.5.3：`/proc` 持有者掃描不得每個行程目錄各映射、解除一次記憶體。
//!
//! daemon 把 glibc 的 mmap 分界設為 16 KiB，而 `opendir` 每次要一塊 32 KiB 緩衝。以 `opendir` 逐一列出
//! `/proc/<pid>/fd` 時，每個行程都是一次 mmap、缺頁與 munmap；多個 session 同時開埠掃描會互相等待行程的
//! 位址空間鎖，READY 因此變慢。這裡數缺頁次數而不量時間，結果不隨主機負載改變。

#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::path::Path;
use std::process::Command;

use sw_pal::proc_holders::posix::probe_holders_in;
use sw_pal::proc_scan::PosixProcScan;

const PIDS: usize = 256;

/// 目前執行緒至今的次要缺頁次數。
fn minor_faults() -> i64 {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut usage) }, 0);
    usage.ru_minflt
}

/// 假 `/proc`：每個行程一個 fd，都指向 `/dev/null`。
fn fake_proc(root: &Path) {
    for pid in 0..PIDS {
        let dir = root.join((900_000_000 + pid).to_string());
        std::fs::create_dir_all(dir.join("fd")).unwrap();
        std::fs::write(dir.join("stat"), format!("{pid} (fake) S 1 1 1 0")).unwrap();
        std::os::unix::fs::symlink("/dev/null", dir.join("fd/0")).unwrap();
    }
}

/// 在全新子行程、正式 daemon 的配置器設定下，回傳第二次掃描的缺頁次數（第一次先觸及會重用的頁）。
fn faults_of_second_scan(test: &str, scan: impl Fn(&Path)) {
    const CHILD: &str = "SW_V053_SCAN_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, "1")
            .env_remove("MALLOC_TRIM_THRESHOLD_")
            .env_remove("MALLOC_TOP_PAD_")
            .env_remove("MALLOC_MMAP_THRESHOLD_")
            .env_remove("MALLOC_ARENA_MAX")
            .env_remove("GLIBC_TUNABLES")
            .output()
            .unwrap();
        eprint!("{}", String::from_utf8_lossy(&output.stderr));
        assert!(output.status.success(), "隔離掃描測試失敗：\n{}", String::from_utf8_lossy(&output.stdout));
        return;
    }
    let _platform = sw_pal::native_daemon();
    let root = tempfile::tempdir().unwrap();
    fake_proc(root.path());
    // 先用完 arena 內既有的空洞：剛好有 32 KiB 空洞可重用時不會走 mmap，紅燈會看運氣。每份小於 mmap 分界，並保留到掃描後。
    const FILL: usize = 12 * 1024;
    let holes = unsafe { libc::mallinfo2() }.fordblks / FILL + 16;
    let fill: Vec<Vec<u8>> = (0..holes).map(|i| vec![i as u8; FILL]).collect();
    scan(root.path());
    let before = minor_faults();
    scan(root.path());
    let faults = minor_faults() - before;
    assert!(fill.iter().enumerate().all(|(i, block)| block[FILL - 1] == i as u8));
    eprintln!("{test}：{PIDS} 個行程目錄，第二次掃描缺頁 {faults} 次");
    assert!(faults < PIDS as i64 / 4, "{PIDS} 個行程目錄缺頁 {faults} 次：掃描仍逐一映射目錄緩衝");
}

/// 開埠前後的 UART 持有者掃描（每個 session 各做一次以上，可能同時進行）。
#[test]
fn uart_holder_scan_does_not_map_memory_per_process() {
    faults_of_second_scan("uart_holder_scan_does_not_map_memory_per_process", |root| {
        let report = probe_holders_in(root, "/dev/null");
        // 掃描確實走完全部行程，不能靠提早結束通過。
        assert_eq!(report.pids.len(), PIDS);
    });
}

/// console 持有者掃描（`session.list` 與 console 監看共用）。
#[test]
fn console_holder_scan_does_not_map_memory_per_process() {
    faults_of_second_scan("console_holder_scan_does_not_map_memory_per_process", |root| {
        let held = PosixProcScan::with_root(root).held_fd_targets().unwrap();
        assert!(held.contains("/dev/null"), "掃描須回報假行程持有的裝置：{held:?}");
    });
}
