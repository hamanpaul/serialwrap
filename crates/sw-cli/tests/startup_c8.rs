//! C8 的 Y1～Y6：只使用隔離檔案與 PAL 替身，不接觸正式 daemon。
mod support;
use support::*;
use std::time::Duration;

#[test]
fn y1_spawn_immediately_checks_and_uses_exponential_polling() {
    let t = TestEnv::posix().with_manifest_launcher().with_process();
    let (rc, out, _) = t.run(&["daemon", "start"]);
    assert_eq!(rc, 2, "{out}");
    let sleeps = t.clock().sleeps_s();
    let mut times = vec![0_u64];
    for seconds in &sleeps { times.push(times.last().unwrap() + (seconds * 1000.0).round() as u64); }
    assert_eq!(&times[..7], &[0, 5, 15, 35, 75, 125, 175]);
    assert_eq!(*times.last().unwrap(), 3000, "Y1：POSIX 總期限維持 3 秒");
}

#[test]
fn y1_exited_child_wins_over_successful_health() {
    let t = TestEnv::posix().with_manifest_launcher().with_spawn_exits(7)
        .with_rpc_after_spawn("/tmp/c8.sock", &["health.ping", "health.status"]);
    let (rc, out, _) = t.run(&["--socket", "/tmp/c8.sock", "daemon", "start"]);
    assert_eq!(rc, 2, "{out}");
    assert_eq!(s(&json(&out), "error_code"), "DAEMON_EXITED");
    assert!(t.clock().sleeps_s().is_empty(), "Y1：提早結束不可先睡");
}

#[test]
fn y2_setup_reads_each_unchanged_binary_once_at_each_location() {
    let t = TestEnv::posix().with_bundle(CURRENT_VERSION).with_process();
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 0, "{out}");
    for name in ["serialwrap", "serialwrapd"] {
        let path = t.bundle_dir().join("bin").join(name);
        let n = t.event_order().count_prefix(&format!("fs:read:{}:", path.display()));
        assert_eq!(n, 1, "Y2：來源 {name} 的雜湊讀取不得重複");
        let path = t.root().versions.join(CURRENT_VERSION).join("bin").join(name);
        assert_eq!(t.event_order().count_prefix(&format!("fs:read:{}:", path.display())), 1,
            "Y2：安裝位置仍必須重新讀取 {name}");
    }
}

#[test]
fn y3_doctor_health_uses_two_seconds_without_starting_daemon() {
    let t = TestEnv::posix().with_process();
    let _ = t.run(&["doctor"]);
    let timeouts = t.rpc().timeouts_s();
    assert!(timeouts.contains(&2.0), "Y3：health.status 逾時應為 2 秒，實際 {timeouts:?}");
    assert_eq!(t.process().spawn_count(), 0);
}

#[test]
fn y4_y6_setup_keeps_durable_journal_and_crash_recovery() {
    let mut t = TestEnv::posix().with_bundle(CURRENT_VERSION).with_installed("0.4.0")
        .with_current("0.4.0", None).with_process().with_crash_at("entries_switching:before_effect");
    let config = t.config_bytes();
    assert_eq!(t.run_from_bundle(&["setup", "--on-demand"]).0, 137);
    assert!(t.journal_json().is_some(), "Y4：中斷前 journal 已持久化");
    t.clear_crash();
    let _ = t.recover();
    assert_eq!(t.config_bytes(), config, "Y6：復原保留原設定");
    assert!(t.lifecycle_locks_available());
}

#[test]
fn y5_windows_uses_same_backoff_and_ten_second_deadline() {
    let t = TestEnv::windows().with_manifest_launcher().with_process();
    let (rc, out, _) = t.run(&["daemon", "start"]);
    assert_eq!(rc, 2, "{out}");
    let sleeps = t.clock().sleeps_s();
    assert_eq!(&sleeps[..4], &[0.005, 0.01, 0.02, 0.04]);
    assert!((sleeps.iter().sum::<f64>() - Duration::from_secs(10).as_secs_f64()).abs() < 1e-8);
}
