//! 0.5.3：daemon 在建立執行緒之前就把核心的 fd 表撐大。
//!
//! 64 位元 Linux 的行程 fd 表初始為 64 格；多執行緒行程要更多格時，核心須等一段 RCU 寬限期才換表，這段期間
//! 需要新格的執行緒都得等。實測 8 個 session 開機時會撞上，約 30 ms。這裡看核心回報的表大小，不量時間。

#![cfg(target_os = "linux")]

use std::os::unix::process::CommandExt;
use std::process::Command;

fn fd_table_size() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    status.lines().find_map(|l| l.strip_prefix("FDSize:")).unwrap().trim().parse().unwrap()
}

fn open_fds() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}

/// 表的大小屬於整個行程，所以在全新子行程內驗證。
///
/// fork 會照父行程開著的最高 fd 決定子行程的表大小，之後關閉 fd 也不會縮小。CI 執行環境可能留著高位 fd，
/// 所以分兩層：第一層 exec 時丟掉繼承的 fd，再由它起第二層做檢查，第二層的表就只有初始大小。
fn in_child(test: &str, check: impl Fn()) {
    const CHILD: &str = "SW_V053_FD_TABLE_CHILD";
    let mark = |layer: u8| format!("{layer}:{test}");
    let current = std::env::var(CHILD).unwrap_or_default();
    if current == mark(2) {
        return check();
    }
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", test, "--nocapture"]).env(CHILD, mark(if current == mark(1) { 2 } else { 1 }));
    // SAFETY：fork 之後只呼叫 fcntl（async-signal-safe）；不存在的 fd 回 EBADF，不影響結果。
    unsafe {
        child.pre_exec(|| {
            for fd in 3..65_536 {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
    let output = child.output().unwrap();
    // 逐行加前綴：子行程的 `test result:` 不得被 CI 的結果核對當成本執行檔的結果。
    let text = [output.stdout, output.stderr].concat();
    let text: String = String::from_utf8_lossy(&text).lines().map(|l| format!("| {l}\n")).collect();
    assert!(output.status.success(), "子行程失敗：\n{text}");
}

/// 把 fd 軟上限設為 `want`，但不超過硬上限；回傳實際值。
fn set_soft_limit(want: libc::rlim_t) -> libc::rlim_t {
    let mut lim: libc::rlimit = unsafe { std::mem::zeroed() };
    assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) }, 0);
    lim.rlim_cur = want.min(lim.rlim_max);
    assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lim) }, 0);
    lim.rlim_cur
}

#[test]
fn daemon_platform_reserves_the_fd_table_and_leaves_no_fd_open() {
    in_child("daemon_platform_reserves_the_fd_table_and_leaves_no_fd_open", || {
        assert!(set_soft_limit(1024) >= 256, "環境的 fd 硬上限不足 256，無法驗證預留");
        assert!(fd_table_size() < 256, "起始的 fd 表已有 {} 格，分辨不出預留有沒有生效", fd_table_size());
        let before = open_fds();
        let _platform = sw_pal::native_daemon();
        assert!(fd_table_size() >= 256, "fd 表仍只有 {} 格", fd_table_size());
        assert_eq!(open_fds(), before, "預留表格不得留下開啟的 fd");
    });
}

#[test]
fn low_fd_limit_does_not_stop_the_daemon_platform() {
    in_child("low_fd_limit_does_not_stop_the_daemon_platform", || {
        set_soft_limit(128);
        let before = open_fds();
        let _platform = sw_pal::native_daemon();
        assert_eq!(open_fds(), before);
    });
}
