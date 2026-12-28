//! 0.5.3：daemon 在建立執行緒之前就把核心的 fd 表撐大。
//!
//! 行程的 fd 表初始只有 64 格；多執行緒行程超過時，核心要等一段 RCU 寬限期才換表，期間要取得新 fd 的
//! 執行緒全部停住約 30 ms。8 個 session 開機時正好會撞上。這裡看核心回報的表大小，不量時間。

#![cfg(target_os = "linux")]

use std::process::Command;

fn fd_table_size() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    status.lines().find_map(|l| l.strip_prefix("FDSize:")).unwrap().trim().parse().unwrap()
}

fn open_fds() -> usize {
    std::fs::read_dir("/proc/self/fd").unwrap().count()
}

/// 表的大小屬於整個行程，所以在全新子行程內驗證；`limit` 為子行程的 fd 軟上限。
fn in_child(test: &str, limit: Option<libc::rlim_t>, check: impl Fn()) {
    const CHILD: &str = "SW_V053_FD_TABLE_CHILD";
    if std::env::var_os(CHILD).is_some() {
        if let Some(cur) = limit {
            let mut lim: libc::rlimit = unsafe { std::mem::zeroed() };
            assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) }, 0);
            lim.rlim_cur = cur;
            assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lim) }, 0);
        }
        return check();
    }
    let output = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}\n{}",
        String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
}

#[test]
fn daemon_platform_reserves_the_fd_table_and_leaves_no_fd_open() {
    in_child("daemon_platform_reserves_the_fd_table_and_leaves_no_fd_open", None, || {
        let before = open_fds();
        let _platform = sw_pal::native_daemon();
        assert!(fd_table_size() >= 256, "fd 表仍只有 {} 格", fd_table_size());
        assert_eq!(open_fds(), before, "預留表格不得留下開啟的 fd");
    });
}

#[test]
fn low_fd_limit_does_not_stop_the_daemon_platform() {
    in_child("low_fd_limit_does_not_stop_the_daemon_platform", Some(128), || {
        let before = open_fds();
        let _platform = sw_pal::native_daemon();
        assert_eq!(open_fds(), before);
    });
}
