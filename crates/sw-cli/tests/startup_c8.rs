//! C8 的 Y1～Y6：只使用隔離檔案與 PAL 替身，不接觸正式 daemon。
mod support;
use support::*;
use std::time::Duration;

#[test]
fn y1_spawn_immediately_checks_and_uses_exponential_polling() {
    let t = TestEnv::posix().with_manifest_launcher().with_process();
    let endpoint = t.default_socket();
    t.rpc().observe_clock(t.clock().clone());
    let (rc, out, _) = t.run(&["daemon", "start"]);
    assert_eq!(rc, 2, "{out}");
    let sleeps = t.clock().sleeps_s();
    let mut times = vec![0_u64];
    for seconds in &sleeps { times.push(times.last().unwrap() + (seconds * 1000.0).round() as u64); }
    eprintln!("Y1 輪詢計數：{}，等待時刻（ms）：{times:?}", times.len());
    let mut expected_sleeps = vec![0.005, 0.01, 0.02, 0.04];
    expected_sleeps.extend(std::iter::repeat_n(0.05, 58));
    expected_sleeps.push(0.025);
    assert_eq!(sleeps, expected_sleeps, "Y1：逐次驗證完整輪詢序列");
    assert_eq!(*times.last().unwrap(), 3000, "Y1：POSIX 總期限維持 3 秒");
    let asks: Vec<_> = t.rpc().connect_times_ns(&endpoint).into_iter().map(|n| n / 1_000_000).collect();
    // 送出前的既有探測仍保留；送出後的詢問必須立即開始。
    eprintln!("Y1 實際詢問時刻（ms）：{asks:?}");
    assert_eq!(&asks[asks.len() - times.len()..], times.as_slice());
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
    let started = std::time::Instant::now();
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    eprintln!("參考：隔離替身 setup {:?}", started.elapsed());
    assert_eq!(rc, 0, "{out}");
    for location in [t.bundle_dir(), t.root().versions.join(format!("{CURRENT_VERSION}.staging")), t.root().versions.join(CURRENT_VERSION)] {
        for name in ["serialwrap", "serialwrapd"] {
            let path = location.join("bin").join(name);
            eprintln!("Y2 計數 {}：{:?}（次、位元組）", path.display(), t.event_order().read_stats(&path));
        }
    }
    let mutations = t.fs_mutations();
    eprintln!("Y4 首次同步計數：file={} dir={}", mutations.iter().filter(|s| s.starts_with("sync_file:")).count(), mutations.iter().filter(|s| s.starts_with("sync_dir:")).count());
    let source = t.bundle_dir();
    let before = t.event_order();
    let started = std::time::Instant::now();
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    eprintln!("參考：隔離替身 setup 重跑 {:?}", started.elapsed());
    assert_eq!(rc, 0, "{out}");
    let after = t.event_order();
    let rerun_mutations = t.fs_mutations();
    let rerun_mutations = &rerun_mutations[mutations.len()..];
    eprintln!("Y4 重跑同步計數：file={} dir={}", rerun_mutations.iter().filter(|s| s.starts_with("sync_file:")).count(), rerun_mutations.iter().filter(|s| s.starts_with("sync_dir:")).count());
    for name in ["serialwrap", "serialwrapd"] {
        let path = source.join("bin").join(name);
        let first = before.read_stats(&path);
        let total = after.read_stats(&path);
        let bytes = std::fs::metadata(&path).unwrap().len();
        eprintln!("Y2 重跑 {name}：{:?}（次、位元組）", (total.0 - first.0, total.1 - first.1));
        assert_eq!(first, (1, bytes), "Y2：來源 {name} 的雜湊讀取不得重複");
        assert_eq!((total.0 - first.0, total.1 - first.1), (1, bytes), "Y2：下一次命令重新驗證來源 {name}");
        let installed = t.root().versions.join(format!("{CURRENT_VERSION}.staging")).join("bin").join(name);
        assert_eq!(before.read_stats(&installed), (1, bytes), "Y2：安裝位置仍必須重新讀取 {name}");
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
    let order = t.event_order();
    assert!(order.index_of("journal:entries_switching")
        < order.last_index_of(&format!("fs:sync_dir:{}", t.root().root.display())),
        "Y4：entries_switching journal 寫入後、crash point 前必須同步安裝目錄");
    t.clear_crash();
    let recovery = t.recover().expect("Y6：必須實際執行 journal 復原");
    assert!(recovery.ok, "Y6：復原必須成功：{recovery:?}");
    assert!(!recovery.journal_kept, "Y6：成功復原不得保留 journal");
    // 直接看檔案在不在：留下空檔或壞檔也算沒清除。
    let journal = std::fs::symlink_metadata(t.install_root().join("install-journal.json"));
    assert_eq!(journal.err().map(|e| e.kind()), Some(std::io::ErrorKind::NotFound), "Y6：journal 必須清除");
    assert_eq!(t.config_bytes(), config, "Y6：復原保留原設定");
    assert!(t.lifecycle_locks_available());
}

#[test]
fn y5_windows_uses_same_backoff_and_ten_second_deadline() {
    let t = TestEnv::windows().with_manifest_launcher().with_process();
    let (rc, out, _) = t.run(&["daemon", "start"]);
    assert_eq!(rc, 2, "{out}");
    let sleeps = t.clock().sleeps_s();
    let mut expected_sleeps = vec![0.005, 0.01, 0.02, 0.04];
    expected_sleeps.extend(std::iter::repeat_n(0.05, 198));
    expected_sleeps.push(0.025);
    assert_eq!(sleeps, expected_sleeps);
    assert!((sleeps.iter().sum::<f64>() - Duration::from_secs(10).as_secs_f64()).abs() < 1e-8);
}

#[test]
fn y1_ready_at_twenty_ms_is_observed_at_thirty_five_ms() {
    let t = TestEnv::posix().with_manifest_launcher().with_process();
    let endpoint = t.default_socket();
    t.rpc().observe_clock(t.clock().clone());
    t.rpc().respond_at(&endpoint, "health.ping", t.clock().clone(), Duration::from_millis(20), r#"{"ok":true,"pong":true}"#);
    let (rc, out, _) = t.run(&["daemon", "start"]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(t.clock().elapsed(), Duration::from_millis(35));
    assert_eq!(t.clock().sleeps_s(), vec![0.005, 0.01, 0.02]);
    let times = t.rpc().connect_times_ns(&endpoint);
    assert_eq!(times, vec![0, 0, 5_000_000, 15_000_000, 35_000_000, 35_000_000]);
}

#[test]
fn y2_y5_windows_setup_verifies_source_and_copied_binaries_once() {
    let t = TestEnv::windows().with_bundle(CURRENT_VERSION).with_process();
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 0, "{out}");
    for name in ["serialwrap.exe", "serialwrapd.exe"] {
        let source = t.bundle_dir().join("bin").join(name);
        let installed = t.root().versions.join(format!("{CURRENT_VERSION}.staging")).join("bin").join(name);
        let bytes = std::fs::metadata(&source).unwrap().len();
        assert_eq!(t.event_order().read_stats(&source), (1, bytes), "Y2/Y5：Windows 來源只讀一次");
        assert_eq!(t.event_order().read_stats(&installed), (1, bytes), "Y2/Y5：Windows 複製後仍重新讀取");
    }
}

#[test]
fn y2_y6_recovery_hashes_unchanged_config_snapshot_once() {
    let mut t = TestEnv::posix().with_bundle(CURRENT_VERSION).with_installed("0.4.0")
        .with_current("0.4.0", None).with_process()
        .with_config("supervision_mode: on-demand\n")
        .with_crash_at("entries_switching:before_effect");
    assert_eq!(t.run_from_bundle(&["setup", "--on-demand"]).0, 137);
    let journal = t.journal_json().unwrap();
    let snapshot = std::path::PathBuf::from(s(&journal, "snapshot_dir")).join("config.yaml");
    let before = t.event_order().read_stats(&snapshot);
    let bytes = std::fs::metadata(&snapshot).unwrap().len();
    t.clear_crash();
    // 從既有安裝入口執行，只復原及 reconcile，避免另起安裝交易重建同名快照。
    let entry = t.root().versions.join("0.4.0/bin/serialwrap");
    let t = t.with_current_exe_path(&entry);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 0, "{out}");
    let after = t.event_order().read_stats(&snapshot);
    assert_eq!((after.0 - before.0, after.1 - before.1), (1, bytes),
        "Y2/Y6：同一復原命令的未變更設定快照只雜湊一次，還原驗證仍保留");
}

#[test]
fn y1_child_exiting_during_health_is_never_ready() {
    for windows in [false, true] {
        let t = if windows { TestEnv::windows() } else { TestEnv::posix() };
        let endpoint = if windows { TestEnv::win_endpoint().to_string() } else { t.default_socket() };
        let t = t.with_manifest_launcher().with_process()
            .with_rpc_after_spawn(&endpoint, &["health.ping", "health.status"]);
        // 第一次 poll 存活，健康查詢期間因 singleton lock 衝突退出。
        t.process().poll_script(vec![None, Some(7)]);
        let (rc, out, err) = t.run(&["daemon", "start"]);
        assert_eq!(rc, 2, "Y1/Y5：不可回報已退出的 PID：{out}");
        let j = json(&out);
        assert_eq!(s(&j, "error_code"), "DAEMON_EXITED");
        assert_eq!(j["returncode"], 7);
        assert_eq!(err, if windows { "serialwrap: daemon start failed: DAEMON_EXITED\r\n" } else { "serialwrap: daemon start failed: DAEMON_EXITED\n" });
        assert!(t.clock().sleeps_s().is_empty());
    }
}

#[test]
fn y1_update_child_exiting_during_health_rolls_back() {
    for windows in [false, true] {
        let t = if windows { TestEnv::windows() } else { TestEnv::posix() };
        let endpoint = if windows { TestEnv::win_endpoint().to_string() } else { t.default_socket() };
        let t = t.with_install_root().with_installed("0.4.0")
            .with_current("0.4.0", None).with_bundle(CURRENT_VERSION)
            .with_config("supervision_mode: on-demand\n")
            .with_idle_daemon(&endpoint, 4242).with_new_daemon_reporting_version(CURRENT_VERSION);
        t.process().poll_script(vec![None, Some(7)]);
        let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
        assert_eq!(rc, 2, "Y1/Y6：新版子行程退出須失敗並復原：{out}");
        let j = json(&out);
        let failure = json(&std::fs::read_to_string(t.backup_dir_of(&j).join("failure.json")).unwrap());
        assert_eq!(failure["error_code"], "DAEMON_EXITED");
        assert_eq!(failure["returncode"], 7);
        assert_eq!(t.entry_bytes(if windows { "serialwrap.exe" } else { "serialwrap" }),
            t.version_bytes("0.4.0", if windows { "bin/serialwrap.exe" } else { "bin/serialwrap" }));
    }
}

#[test]
fn y1_frozen_start_nodes_remain_collectable() {
    let source = include_str!("mgmt_daemon.rs");
    for name in ["start_not_ready_posix_15_attempts", "start_not_ready_windows_50_attempts"] {
        assert!(source.contains(&format!("fn {name}()")), "Y1：凍結必跑節點須保留：{name}");
    }
}
