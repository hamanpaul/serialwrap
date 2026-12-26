//! 0.5.3 覆蓋補測（sw-cli 一）：0.3.x 舊 daemon 交接（OD-48）的辨識與停止前拒絕路徑。
//!
//! 以 `with_legacy_daemon` 替身驅動 `setup`：每個案例一個辨識／檢查失敗點，斷言結果碼、`reason`、
//! 是否送出任何停止、journal／擷取檔／hold 的殘留，而不是只看「有錯誤」。

mod support;

use support::*;
use sw_pal::proc_scan::{HolderScan, HolderScanOutcome, ProcDetails};
use sw_pal::service_ctl::ServiceResult;
use sw_proto::pyjson::PyValue;

fn acts(t: &TestEnv) -> Vec<String> {
    t.service().actions().into_iter().map(|a| a.1).collect()
}

fn methods(t: &TestEnv) -> Vec<String> {
    t.rpc().requests().iter().map(|r| r.1.clone()).collect()
}

fn legacy_on_demand_install() -> TestEnv {
    let base = TestEnv::posix().with_install_root().with_bundle("0.4.0").with_supervisor_state("on-demand", false, false);
    let ep = base.default_socket();
    base.with_legacy_daemon(&ep, 4242).with_new_daemon_after_legacy("0.4.0")
}

fn capture_path(t: &TestEnv) -> std::path::PathBuf {
    t.install_root().join("install-journal.legacy.json")
}

/// 辨識／停止前檢查失敗：舊 daemon 完全沒被動過。
fn assert_untouched(t: &TestEnv) {
    assert!(methods(t).iter().all(|m| m != "daemon.stop"), "不得送 daemon.stop：{:?}", methods(t));
    assert!(!acts(t).iter().any(|a| a == "stop" || a == "hard_stop"), "{:?}", acts(t));
    assert!(t.journal_json().is_none(), "journal 必須清除");
    assert!(!capture_path(t).exists(), "不得留下擷取檔");
    assert_eq!(t.process().spawn_count(), 0, "不得啟動任何 daemon");
    assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none(), "不得切換");
}

fn run(t: &TestEnv) -> (i32, PyValue) {
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    (rc, json(&out))
}

#[test]
fn legacy_daemon_whose_parent_is_an_external_supervisor_is_not_stopped() {
    // 父行程是 supervisord（以 exe 名稱或 argv 前兩項辨識）：外部監管者會重拉，必須先停用它。
    for (parent_exe, parent_argv) in [
        ("/usr/bin/supervisord", vec!["/usr/bin/supervisord".to_string()]),
        ("/usr/bin/python3", vec!["python3".to_string(), "/usr/bin/supervisord".to_string(), "-n".to_string()]),
    ] {
        let t = legacy_on_demand_install().with_legacy_details(|details| details.ppid = Some(7000));
        t.procs().set_details(ProcDetails {
            pid: 7000,
            ppid: Some(1),
            uid: Some(LEGACY_UID),
            exe: Some(parent_exe.to_string()),
            argv: parent_argv,
            start_ticks: Some(7000),
        });
        let (rc, j) = run(&t);
        assert_eq!(rc, 2, "{parent_exe}：{j:?}");
        assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("DEVICE_STILL_HELD", "external_supervisor"), "{j:?}");
        assert_eq!(j["parent_pid"], 7000);
        assert_eq!(j["parent_exe"], parent_exe);
        assert!(s(&j, "hint").contains("外部監管者"), "{j:?}");
        assert_untouched(&t);
    }
}

#[test]
fn legacy_daemon_with_an_ordinary_parent_is_still_stopped() {
    let t = legacy_on_demand_install().with_legacy_details(|details| details.ppid = Some(7001));
    t.procs().set_details(ProcDetails {
        pid: 7001,
        ppid: Some(1),
        uid: Some(LEGACY_UID),
        exe: Some("/usr/bin/bash".into()),
        argv: vec!["bash".into()],
        start_ticks: Some(7001),
    });
    let (rc, j) = run(&t);
    assert_eq!(rc, 0, "{j:?}");
    assert_eq!(methods(&t).iter().filter(|m| *m == "daemon.stop").count(), 1);
}

#[test]
fn legacy_daemon_under_a_different_systemd_mode_than_configured_is_refused() {
    // MainPID 屬於 systemd-system 的 unit，但設定的監管模式是 systemd-user：拒絕，請使用者指定實際模式。
    let base = TestEnv::posix()
        .with_install_root()
        .with_bundle("0.4.0")
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true);
    let ep = base.default_socket();
    let t = base.with_legacy_daemon(&ep, 4242).with_new_daemon_after_legacy("0.4.0");
    t.service().set_main_pid(&"systemd-system".into_supervision_mode(), Ok(Some(4242)));
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    let j = json(&out);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("DEVICE_STILL_HELD", "supervisor_mode_mismatch"), "{j:?}");
    assert_eq!(j["unit_mode"], "systemd-system");
    assert_eq!(j["configured_mode"], "systemd-user");
    assert!(s(&j, "hint").contains("--user"), "{j:?}");
    assert!(!acts(&t).iter().any(|a| a == "stop"), "不得停止：{:?}", acts(&t));
    assert!(methods(&t).iter().all(|m| m != "daemon.stop"));
}

#[test]
fn legacy_systemctl_stop_failure_while_daemon_still_runs_refuses_and_releases_hold() {
    let base = TestEnv::posix()
        .with_install_root()
        .with_bundle("0.4.0")
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true);
    let ep = base.default_socket();
    let t = base.with_legacy_daemon(&ep, 4242).with_legacy_main_pid("systemd-user").with_new_daemon_after_legacy("0.4.0");
    // hold_autostart 成功，緊接著的 systemctl stop 失敗。
    t.service().respond(ServiceResult { ok: true, mode: "systemd-user".into(), action: "hold_autostart".into(), rc: Some(0), stdout: None, stderr: None, error_code: None, hint: None, phase: None });
    t.service().respond(ServiceResult { ok: false, mode: "systemd-user".into(), action: "stop".into(), rc: Some(5), stdout: None, stderr: None, error_code: Some("INTERNAL_ERROR"), hint: Some("unit not loaded".into()), phase: None });
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    let j = json(&out);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("INTERNAL_ERROR", "legacy_stop_failed"), "{j:?}");
    assert!(s(&j, "message").contains("unit not loaded"), "{j:?}");
    assert_eq!(j["legacy_daemon"]["version"], "0.3.2");
    assert!(acts(&t).iter().any(|a| a.starts_with("release_autostart")), "必須撤銷 hold：{:?}", acts(&t));
    assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none(), "不得切換");
}

#[test]
fn legacy_capture_write_failure_refuses_before_any_stop() {
    let t = legacy_on_demand_install().with_fs_fault_write_suffix("install-journal.legacy.json");
    let (rc, j) = run(&t);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("INTERNAL_ERROR", "journal_write_failed"), "{j:?}");
    assert!(s(&j, "message").starts_with("legacy 擷取檔或 journal 寫入失敗："), "{j:?}");
    assert_eq!(j["legacy_daemon_stopped"], false);
    assert!(methods(&t).iter().all(|m| m != "daemon.stop"), "擷取檔沒寫成就不得送 stop");
}

#[test]
fn legacy_stop_without_attached_uart_needs_no_holder_scan() {
    // 舊 daemon 的 session 沒有附掛序列埠：不需要 holder 掃描即可判定已停。
    let t = legacy_on_demand_install();
    let ep = t.default_socket();
    t.rpc().respond(
        &t.isolated_endpoint(&ep),
        "session.list",
        r#"{"ok":true,"sessions":[{"com":"COM0","state":"READY","foreground_busy":false,"outstanding_commands":0,"interactive_session_id":null,"recovering":false,"capture":null}],"version":"0.3.2"}"#,
    );
    let (rc, j) = run(&t);
    assert_eq!(rc, 0, "{j:?}");
    let stop = match &j["install"]["steps"] {
        PyValue::List(steps) => steps.iter().find(|st| s(*st, "step") == "stop_supervisor").cloned().expect("stop_supervisor 步驟"),
        other => panic!("{other:?}"),
    };
    assert!(stop["detail"]["legacy_stop"].get("holders_status").is_none(), "沒有 UART 就沒有 holder 狀態：{stop:?}");
}

#[test]
fn legacy_stop_reports_unsupported_holder_scan_and_still_requires_process_exit() {
    let t = legacy_on_demand_install();
    t.procs().uart_holder_scan_script(vec![HolderScan { holders: Vec::new(), outcome: HolderScanOutcome::Unsupported }]);
    let (rc, j) = run(&t);
    assert_eq!(rc, 0, "{j:?}");
    let stop = match &j["install"]["steps"] {
        PyValue::List(steps) => steps.iter().find(|st| s(*st, "step") == "stop_supervisor").cloned().expect("stop_supervisor 步驟"),
        other => panic!("{other:?}"),
    };
    assert_eq!(stop["detail"]["legacy_stop"]["holders_status"], "unsupported", "{stop:?}");
}

// ---- Windows 版的舊 daemon 辨識 -------------------------------------------------------------

const WIN_EP: &str = "tcp://127.0.0.1:48700";

fn windows_legacy(argv: Vec<String>, exe: &str) -> TestEnv {
    let base = TestEnv::windows()
        .with_install_root()
        .with_bundle("0.4.0")
        .with_supervisor_state("windows-task", false, false);
    let exe = exe.to_string();
    base.with_legacy_daemon(WIN_EP, 4242)
        .with_new_daemon_after_legacy("0.4.0")
        .with_legacy_details(move |details| {
            details.exe = Some(exe.clone());
            details.argv = argv.clone();
        })
}

fn run_windows(t: &TestEnv) -> (i32, PyValue) {
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    (rc, json(&out))
}

#[test]
fn windows_python_module_daemon_is_recognised_and_stopped_over_rpc() {
    let t = windows_legacy(
        vec!["C:\\Python312\\python.exe".into(), "-m".into(), "sw_core.daemon".into(), "--socket".into(), WIN_EP.into()],
        "C:\\Python312\\python.exe",
    );
    let (rc, j) = run_windows(&t);
    assert_eq!(rc, 0, "{j:?}");
    assert_eq!(methods(&t).iter().filter(|m| *m == "daemon.stop").count(), 1);
    let steps = match &j["install"]["steps"] {
        PyValue::List(steps) => steps.clone(),
        other => panic!("{other:?}"),
    };
    let stop = steps.iter().find(|st| s(*st, "step") == "stop_supervisor").expect("stop_supervisor");
    assert_eq!(stop["detail"]["legacy_stop"]["method"], "rpc_daemon_stop");
    assert_eq!(stop["detail"]["legacy_stop"]["from_version"], "0.3.2");
}

#[test]
fn windows_non_python_process_is_not_recognised_as_a_legacy_daemon() {
    let t = windows_legacy(vec!["C:\\Tools\\custom.exe".into(), "--socket".into(), WIN_EP.into()], "C:\\Tools\\custom.exe");
    let (rc, j) = run_windows(&t);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!(s(&j, "error_code"), "METHOD_NOT_FOUND", "無法正向辨識為 0.3.x 就維持 fail-closed：{j:?}");
    assert!(methods(&t).iter().all(|m| m != "daemon.stop"));
}

/// bootloader 父行程（serialwrapd.exe）與 Python 子行程組成的 0.3.x daemon：行程掃描回報兩個節點的樹。
fn windows_bootloader_legacy(child_ppid: Option<u32>, describe_child: bool) -> TestEnv {
    let launcher = "C:\\Users\\u\\.local\\bin\\serialwrapd.exe";
    let t = windows_legacy(vec![launcher.into(), "--socket".into(), WIN_EP.into()], launcher);
    let tree = vec![
        sw_pal::proc_scan::ProcIdentity { pid: 4242, start_ticks: Some(70_000 + 4242) },
        sw_pal::proc_scan::ProcIdentity { pid: 4243, start_ticks: Some(70_000 + 4243) },
    ];
    let daemon = sw_pal::proc_scan::DaemonProc { pid: 4242, socket: Some(WIN_EP.to_string()), tree };
    t.procs().script((0..8).map(|_| vec![daemon.clone()]).collect());
    if describe_child {
        t.procs().set_details(ProcDetails {
            pid: 4243,
            ppid: child_ppid,
            uid: Some(LEGACY_UID),
            exe: Some("C:\\Python312\\python.exe".into()),
            argv: vec!["C:\\Python312\\python.exe".into(), "-m".into(), "sw_core.daemon".into()],
            start_ticks: Some(70_000 + 4243),
        });
    }
    t
}

#[test]
fn windows_bootloader_child_that_is_not_a_child_of_the_daemon_fails_closed() {
    let t = windows_bootloader_legacy(Some(999), true);
    let (rc, j) = run_windows(&t);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!(s(&j, "error_code"), "METHOD_NOT_FOUND", "子行程的 ppid 不是父行程：不得當成同一個 daemon：{j:?}");
    assert!(methods(&t).iter().all(|m| m != "daemon.stop"));
}

#[test]
fn windows_bootloader_child_without_process_details_fails_closed() {
    let t = windows_bootloader_legacy(Some(4242), false);
    let (rc, j) = run_windows(&t);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!(s(&j, "error_code"), "METHOD_NOT_FOUND", "{j:?}");
    assert!(methods(&t).iter().all(|m| m != "daemon.stop"));
}

#[test]
fn windows_bootloader_with_python_child_is_recognised_and_both_processes_are_tracked() {
    let t = windows_bootloader_legacy(Some(4242), true);
    let (rc, j) = run_windows(&t);
    assert_eq!(rc, 0, "{j:?}");
    let steps = match &j["install"]["steps"] {
        PyValue::List(steps) => steps.clone(),
        other => panic!("{other:?}"),
    };
    let stop = steps.iter().find(|st| s(*st, "step") == "stop_supervisor").expect("stop_supervisor");
    let legacy = &stop["detail"]["legacy_stop"];
    assert_eq!(legacy["method"], "rpc_daemon_stop");
    let pids: Vec<i64> = match &legacy["stopped"] {
        PyValue::List(items) => items.iter().map(|item| item["pid"].as_i64().unwrap()).collect(),
        other => panic!("{other:?}"),
    };
    assert_eq!(pids, vec![4242, 4243], "父子兩個行程都必須列為已停止");
    assert_eq!(methods(&t).iter().filter(|m| *m == "daemon.stop").count(), 1);
}

// ---- 停止後被重新拉起的 daemon ----------------------------------------------------------------

fn relaunch_template(t: &TestEnv, method: &str, pids: &[u32], line: &str) {
    let ep = t.isolated_endpoint(&t.default_socket());
    t.rpc().respond_relaunch_template(&ep, method, pids, line);
}

#[test]
fn relaunched_daemon_that_supports_handoff_is_handed_off_instead_of_stopped_again() {
    // 重新出現的是新版（支援交接）daemon：以交接停止，不再送 daemon.stop。
    let t = legacy_on_demand_install().with_legacy_relaunches(&[5001]);
    relaunch_template(
        &t,
        "daemon.handoff_stop",
        &[5001],
        r#"{"ok":true,"stopping":true,"handoff_token":"0123456789abcdef0123456789abcdef"}"#,
    );
    // 交接成功後（第二次 daemon.handoff_stop 之後）重新出現的實例結束。
    let rpc = std::sync::Arc::clone(t.rpc());
    let ep = t.isolated_endpoint(&t.default_socket());
    t.procs().alive_while(5001, std::sync::Arc::new(move || rpc.request_count(&ep, "daemon.handoff_stop") < 2));
    let (rc, j) = run(&t);
    assert_eq!(rc, 0, "{j:?}");
    let stop = match &j["install"]["steps"] {
        PyValue::List(steps) => steps.iter().find(|st| s(*st, "step") == "stop_supervisor").cloned().expect("stop_supervisor"),
        other => panic!("{other:?}"),
    };
    assert_eq!(stop["detail"]["legacy_stop"]["relaunch_count"], 1);
    assert_eq!(methods(&t).iter().filter(|m| *m == "daemon.stop").count(), 1, "只有原本的舊 daemon 被 daemon.stop");
    assert!(methods(&t).iter().filter(|m| *m == "daemon.handoff_stop").count() >= 2, "重新出現者必須以交接停止：{:?}", methods(&t));
}

#[test]
fn relaunched_daemon_that_is_not_a_legacy_daemon_aborts_without_restarting_anything() {
    // 重新出現的 daemon 回報 0.4.0 卻拒絕交接：無法辨識為 0.3.x，不得再停它，也不得啟動任何東西。
    let t = legacy_on_demand_install().with_legacy_relaunches(&[5001]);
    relaunch_template(
        &t,
        "daemon.handoff_stop",
        &[5001],
        r#"{"ok":false,"error_code":"METHOD_NOT_FOUND","version":"0.4.0"}"#,
    );
    relaunch_template(&t, "health.status", &[5001], r#"{"ok":true,"pid":5001,"version":"0.4.0","wal":{"healthy":true}}"#);
    let (rc, j) = run(&t);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("DEVICE_STILL_HELD", "relaunched_daemon_not_legacy"), "{j:?}");
    assert_eq!(j["legacy_check"], "version_not_legacy");
    assert_eq!(j["legacy_daemon_stopped"], true);
    assert_eq!(methods(&t).iter().filter(|m| *m == "daemon.stop").count(), 1, "不得停止無法辨識的實例");
    assert_eq!(t.process().spawn_count(), 0);
}

#[test]
fn relaunched_daemon_with_a_busy_session_is_refused_after_the_first_stop() {
    let t = legacy_on_demand_install().with_legacy_relaunches(&[5001]);
    relaunch_template(
        &t,
        "session.list",
        &[5001],
        r#"{"ok":true,"sessions":[{"com":"COM0","state":"READY","foreground_busy":true,"outstanding_commands":1,"interactive_session_id":null,"recovering":false,"attached_real_path":"/dev/ttyUSB0"}],"version":"0.3.2"}"#,
    );
    let (rc, j) = run(&t);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("SESSION_BUSY", "legacy_busy"), "{j:?}");
    assert_eq!(j["legacy_daemon_stopped"], true, "第一個舊 daemon 已停止");
    assert_eq!(methods(&t).iter().filter(|m| *m == "daemon.stop").count(), 1, "忙碌的重拉實例不得被停");
}

#[test]
fn legacy_systemctl_stop_failure_when_daemon_already_exited_reports_stopped() {
    // systemctl stop 回錯，但目標舊 daemon 實際已不在：回報 legacy_stop_failed 且標註 legacy_daemon_stopped=true，不重啟任何 daemon。
    let base = TestEnv::posix()
        .with_install_root()
        .with_bundle("0.4.0")
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true);
    let ep = base.default_socket();
    let t = base.with_legacy_daemon(&ep, 4242).with_legacy_main_pid("systemd-user").with_new_daemon_after_legacy("0.4.0");
    t.service().respond(ServiceResult { ok: true, mode: "systemd-user".into(), action: "hold_autostart".into(), rc: Some(0), stdout: None, stderr: None, error_code: None, hint: None, phase: None });
    t.service().respond(ServiceResult { ok: false, mode: "systemd-user".into(), action: "stop".into(), rc: Some(5), stdout: None, stderr: None, error_code: Some("INTERNAL_ERROR"), hint: Some("unit disappeared".into()), phase: None });
    // 送出 stop（service.action(Stop)）後舊行程即消失，alive 檢查為 false。
    let stopped = t.service().stop_signal();
    t.procs().alive_while(4242, std::sync::Arc::new(move || !stopped.load(std::sync::atomic::Ordering::SeqCst)));
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    let j = json(&out);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("INTERNAL_ERROR", "legacy_stop_failed"), "{j:?}");
    assert_eq!(j["legacy_daemon_stopped"], true, "行程已結束時必須標記 legacy_daemon_stopped=true：{j:?}");
    assert!(s(&j, "restart_hint").contains("systemctl --user start serialwrap"), "{j:?}");
    assert_eq!(t.process().spawn_count(), 0, "不得重啟任何 daemon");
}

#[test]
fn legacy_journal_write_failure_at_stop_sent_and_stopped_stages_reports_journal_write_failed() {
    // 放行前 7 次 install-journal.json（Lock／Verify／SafetyCheck／SnapshotTaken／StopSupervisor／hold／captured），
    // 第 8 次（stop_sent）寫入失敗：pending=true、保留 journal、legacy_daemon_stopped=false。
    let t = legacy_on_demand_install().with_fs_fault_write_suffix_after("install-journal.json", 7);
    let (rc, j) = run(&t);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_confirm_released", "journal_write_failed"),
        "{j:?}"
    );
    assert_eq!(t.fs_write_fault_hits(), 1);
    assert_eq!(j["legacy_daemon_stopped"], false, "stop_sent 寫入失敗時尚無法確認已停：{j:?}");
    assert_eq!(j["journal_kept"], true, "pending=true 必須保留 journal：{j:?}");
    assert!(t.journal_json().is_some(), "磁碟 journal 必須保留");
    assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none(), "不得切換");

    // 放行前 8 次（含 stop_sent），第 9 次（stopped）寫入失敗：舊 daemon 已停止，回報 legacy_daemon_stopped=true 與 restart_hint。
    let t = legacy_on_demand_install().with_fs_fault_write_suffix_after("install-journal.json", 8);
    let (rc, j) = run(&t);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("INTERNAL_ERROR", "journal_write_failed"), "{j:?}");
    assert_eq!(t.fs_write_fault_hits(), 1);
    assert_eq!(j["legacy_daemon_stopped"], true, "stopped 階段失敗時舊 daemon 已停止：{j:?}");
    assert!(s(&j, "restart_hint").contains("serialwrapd"), "{j:?}");
    assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none(), "不得切換");
}

#[test]
fn legacy_install_reverts_when_unexpected_daemon_appears_before_starting_new_version() {
    // 舊 daemon 停止並完成切換後、啟動新版前，另一個 socket 上出現未預期的 serialwrapd：
    // ensure_released_or_rehandoff 只比對 target socket，最後閘門以 D3 基準差分攔截（relaunched_before_start）、回退且不啟動任何 daemon。
    let probe = legacy_on_demand_install();
    let procs = std::sync::Arc::clone(probe.procs());
    let other_socket = probe.run_dir().join("unexpected-other.sock").to_string_lossy().into_owned();
    let t = probe.with_hook_at("entries_switching:after_effect", move || {
        procs.add_instance(DaemonProc {
            pid: 9876,
            socket: Some(other_socket.clone()),
            tree: vec![ProcIdentity { pid: 9876, start_ticks: Some(9876) }],
        });
    });
    let (rc, j) = run(&t);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("DEVICE_STILL_HELD", "update_start_and_verify", "relaunched_before_start"),
        "{j:?}"
    );
    assert_eq!(j["pids"], PyValue::List(vec![PyValue::Int(sw_proto::pyjson::PyInt::Small(9876))]), "{j:?}");
    assert_eq!(j["legacy_daemon_stopped"], true, "{j:?}");
    assert_eq!(t.process().spawn_count(), 0, "最後閘門攔截後不得啟動新版 daemon");
    assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none(), "首次安裝失敗必須回退");
}

#[test]
fn relaunched_daemon_that_refuses_handoff_as_busy_aborts_as_relaunched_daemon_refused() {
    // 停止後重新出現的實例對 daemon.handoff_stop 回覆 SESSION_BUSY（非 METHOD_NOT_FOUND／SocketError）：
    // restop 必須以 relaunched_daemon_refused 中止、不再送 daemon.stop、不啟動新版。
    let t = legacy_on_demand_install().with_legacy_relaunches(&[5001]);
    relaunch_template(
        &t,
        "daemon.handoff_stop",
        &[5001],
        r#"{"ok":false,"error_code":"SESSION_BUSY","busy":[{"com":"COM0","ops":["command"]}]}"#,
    );
    let (rc, j) = run(&t);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!(
        (s(&j, "error_code"), s(&j, "reason")),
        ("DEVICE_STILL_HELD", "relaunched_daemon_refused"),
        "{j:?}"
    );
    assert!(s(&j, "handoff_error").contains("SESSION_BUSY"), "{j:?}");
    assert_eq!(j["legacy_daemon_stopped"], true);
    assert_eq!(methods(&t).iter().filter(|m| *m == "daemon.stop").count(), 1, "不得對拒絕交接的重拉實例送 daemon.stop");
    assert_eq!(t.process().spawn_count(), 0);
}
