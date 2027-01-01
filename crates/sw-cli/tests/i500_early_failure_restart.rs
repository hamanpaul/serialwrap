//! issue 500：`setup` 升級（或 `setup --rollback`）已經停掉原本的 daemon，卻在切換版本之前失敗，
//! 結束前必須把原本的 daemon 以原本的版本與監管方式啟動回來（紅燈測試）。
//!
//! 每個案例先斷言前提（故障確實發生、daemon 確實已被停止），再斷言結果；只等明確事件，不靠牆鐘等待。

mod support;

use std::sync::{Arc, Mutex};

use support::*;
use sw_pal::fakes::fs::FaultFs;
use sw_proto::pyjson::PyValue;

const OLD_VERSION: &str = "0.4.0";

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    SystemdUser,
    WindowsTask,
    OnDemand,
}

const MODES: [Mode; 3] = [Mode::SystemdUser, Mode::WindowsTask, Mode::OnDemand];

fn health(version: &str) -> String {
    format!(r#"{{"ok":true,"pid":5252,"version":"{version}","wal":{{"healthy":true}}}}"#)
}

/// 0.4.0 已安裝、daemon 執行中、要升級到目前版本的環境；重新拉起的 daemon 回報舊版。
fn upgrade_env(mode: Mode) -> TestEnv {
    let base = match mode {
        Mode::WindowsTask => TestEnv::windows()
            .with_install_root()
            .with_installed(OLD_VERSION)
            .with_current(OLD_VERSION, None)
            .with_bundle(CURRENT_VERSION)
            .with_supervisor_state("windows-task", true, true)
            .with_idle_daemon(TestEnv::win_endpoint(), 4242),
        Mode::SystemdUser => TestEnv::posix()
            .with_install_root()
            .with_installed(OLD_VERSION)
            .with_current(OLD_VERSION, None)
            .with_bundle(CURRENT_VERSION)
            .with_systemd(true)
            .with_var("USER", "alice")
            .with_supervisor_state("systemd-user", true, true)
            .with_idle_daemon_default(4242),
        Mode::OnDemand => TestEnv::posix()
            .with_install_root()
            .with_installed(OLD_VERSION)
            .with_current(OLD_VERSION, None)
            .with_bundle(CURRENT_VERSION)
            .with_supervisor_state("on-demand", true, true)
            .with_idle_daemon_default(4242),
    };
    base.with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch_seq("health.status", &[health(OLD_VERSION).as_str()])
}

/// 動作開始前 daemon 就沒有在執行。
fn idle_env(mode: Mode) -> TestEnv {
    match mode {
        Mode::WindowsTask => TestEnv::windows()
            .with_install_root()
            .with_installed(OLD_VERSION)
            .with_current(OLD_VERSION, None)
            .with_bundle(CURRENT_VERSION)
            .with_supervisor_state("windows-task", true, false),
        Mode::SystemdUser => TestEnv::posix()
            .with_install_root()
            .with_installed(OLD_VERSION)
            .with_current(OLD_VERSION, None)
            .with_bundle(CURRENT_VERSION)
            .with_systemd(true)
            .with_var("USER", "alice")
            .with_supervisor_state("systemd-user", true, false),
        Mode::OnDemand => TestEnv::posix()
            .with_install_root()
            .with_installed(OLD_VERSION)
            .with_current(OLD_VERSION, None)
            .with_bundle(CURRENT_VERSION)
            .with_supervisor_state("on-demand", true, false),
    }
    .with_new_daemon_reporting_version(CURRENT_VERSION)
    .with_rpc_after_relaunch_seq("health.status", &[health(OLD_VERSION).as_str()])
}

fn acts(t: &TestEnv) -> Vec<String> {
    t.service().actions().into_iter().map(|a| a.1).collect()
}

fn methods(t: &TestEnv) -> Vec<String> {
    t.rpc().requests().iter().map(|r| r.1.clone()).collect()
}

fn handoffs(t: &TestEnv) -> usize {
    methods(t).iter().filter(|m| *m == "daemon.handoff_stop").count()
}

/// 這次動作啟動 daemon 的次數（監管模式看 `start` 動作，on-demand 看行程啟動）。
fn starts(t: &TestEnv, mode: Mode) -> usize {
    match mode {
        Mode::OnDemand => t.process().spawn_count(),
        _ => acts(t).iter().filter(|a| *a == "start").count(),
    }
}

fn current_version(t: &TestEnv) -> String {
    sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version
}

fn run_json(t: &TestEnv, argv: &[&str]) -> (i32, PyValue, String) {
    let (rc, out, _) = t.run_from_bundle(argv);
    (rc, json(&out), out)
}

/// 前提：備份在切換之前失敗，且 daemon 已經被這次動作停止。
fn assert_backup_failed_after_stop(t: &TestEnv, j: &PyValue, out: &str) {
    assert_eq!(
        (s(j, "error_code"), s(j, "phase"), s(j, "reason"), s(j, "message")),
        ("INTERNAL_ERROR", "update_journal", "journal_write_failed", "fake replace fault"),
        "{out}"
    );
    assert_eq!(handoffs(t), 1, "前提：daemon 已被這次動作停止：{:?}", methods(t));
}

/// 結果：原本的 daemon 以原本的版本與監管方式回來、回應、標示已還原、journal 已清掉。
fn assert_daemon_is_back(t: &TestEnv, mode: Mode, j: &PyValue, out: &str) {
    assert_eq!(starts(t, mode), 1, "原本的 daemon 必須剛好啟動一次：{:?}", acts(t));
    let requests = methods(t);
    let last_handoff = requests.iter().rposition(|m| m == "daemon.handoff_stop").unwrap();
    assert!(
        requests[last_handoff + 1..].iter().any(|m| m == "health.ping"),
        "重新啟動後必須確認 daemon 回應：{requests:?}"
    );
    assert!(b(&dict(j, "update"), "reverted"), "{out}");
    assert_eq!(current_version(t), OLD_VERSION, "current 不得改變");
    assert!(t.journal_json().is_none(), "已還原後 journal 必須清掉：{out}");
    if mode != Mode::OnDemand {
        let releases = acts(t).iter().filter(|a| a.starts_with("release_autostart")).count();
        assert_eq!(releases, 1, "自動啟動的暫停只能撤銷一次：{:?}", acts(t));
        assert_eq!(t.service().hold_state_now(), sw_pal::service_ctl::HoldState::NotHeld);
    }
    assert!(!t.autostart_lock_held(), "自動啟動鎖必須釋放");
}

fn assert_nothing_started(t: &TestEnv, mode: Mode) {
    assert_eq!(starts(t, mode), 0, "不得啟動任何 daemon：{:?}", acts(t));
    assert_eq!(t.process().spawn_count(), 0, "不得啟動任何 daemon 行程");
}

/// 輸出說明 daemon 目前停著，並附上啟動方式。
fn assert_stopped_note(j: &PyValue, out: &str) {
    assert_eq!(j.get_key("daemon_stopped"), Some(&PyValue::Bool(true)), "{out}");
    assert!(s(j, "restart_hint").contains("serialwrap"), "{out}");
    assert!(!s(j, "message_detail").is_empty(), "{out}");
}

// ---- E01 ----------------------------------------------------------------------------------------

#[test]
fn i500_backup_failure_brings_the_daemon_back() {
    for mode in MODES {
        let t = upgrade_env(mode).with_fs_fault_replace_source_contains(".partial");
        let (rc, j, out) = run_json(&t, &["setup"]);
        assert_eq!(rc, 2, "{mode:?}: {out}");
        assert_backup_failed_after_stop(&t, &j, &out);
        assert_daemon_is_back(&t, mode, &j, &out);
    }
}

// ---- E02 ----------------------------------------------------------------------------------------

/// 停止之後的第一次 journal 寫入失敗（此後的 journal 寫入也會失敗；還原流程不寫 journal，命中次數必須剛好 1）。
fn journal_fault_after_stop(mode: Mode, also_unremovable: bool) -> (TestEnv, Arc<Mutex<Option<Arc<FaultFs>>>>) {
    let slot: Arc<Mutex<Option<Arc<FaultFs>>>> = Arc::new(Mutex::new(None));
    let wrap_slot = Arc::clone(&slot);
    let hook_slot = Arc::clone(&slot);
    let t = upgrade_env(mode)
        .with_fs_wrapper(move |fs| {
            let faulty = FaultFs::wrap(fs);
            *wrap_slot.lock().unwrap() = Some(Arc::clone(&faulty));
            faulty
        })
        .with_hook_at("stop_supervisor:after_effect", move || {
            let faulty = hook_slot.lock().unwrap().clone().unwrap();
            faulty.fail_writes_to_suffix("install-journal.json");
            if also_unremovable {
                faulty.fail_remove_when_path_ends_with("install-journal.json");
            }
        });
    (t, slot)
}

#[test]
fn i500_journal_failure_after_stop_brings_the_daemon_back() {
    for mode in MODES {
        let (t, slot) = journal_fault_after_stop(mode, false);
        let (rc, j, out) = run_json(&t, &["setup"]);
        assert_eq!(rc, 2, "{mode:?}: {out}");
        assert_eq!(
            (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
            ("INTERNAL_ERROR", "update_journal", "journal_write_failed"),
            "{out}"
        );
        let faulty = slot.lock().unwrap().clone().unwrap();
        assert_eq!(faulty.write_fault_hits(), 1, "前提：停止之後 journal 只寫失敗一次");
        assert_eq!(handoffs(&t), 1, "前提：daemon 已被這次動作停止：{:?}", methods(&t));
        assert_daemon_is_back(&t, mode, &j, &out);
    }
}

#[test]
fn i500_journal_failure_after_stop_with_uncleared_journal_is_explained() {
    let (t, _slot) = journal_fault_after_stop(Mode::OnDemand, true);
    let (rc, j, out) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2, "{out}");
    assert_eq!(s(&j, "reason"), "journal_write_failed", "{out}");
    assert_eq!(handoffs(&t), 1, "前提：daemon 已被這次動作停止");
    assert!(t.journal_bytes().is_some(), "前提：journal 無法清掉");
    assert_eq!(starts(&t, Mode::OnDemand), 1, "daemon 仍須啟動回來：{out}");
    assert_eq!(j.get_key("journal_kept"), Some(&PyValue::Bool(true)), "journal 清不掉時輸出必須說明：{out}");
    assert!(!s(&j, "message_detail").is_empty(), "{out}");
}

// ---- E03（守門）-----------------------------------------------------------------------------------

#[test]
fn i500_daemon_not_running_before_is_not_started() {
    for mode in MODES {
        let t = idle_env(mode).with_fs_fault_replace_source_contains(".partial");
        let (rc, j, out) = run_json(&t, &["setup"]);
        assert_eq!(rc, 2, "{mode:?}: {out}");
        assert_eq!(
            (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
            ("INTERNAL_ERROR", "update_journal", "journal_write_failed"),
            "{out}"
        );
        assert_eq!(handoffs(&t), 0, "前提：動作開始前 daemon 就沒有在執行");
        assert!(acts(&t).iter().any(|a| a == "hold_autostart") || mode == Mode::OnDemand, "前提：流程已走到停止監管：{:?}", acts(&t));
        assert_nothing_started(&t, mode);
        assert_eq!(current_version(&t), OLD_VERSION);
    }
}

// ---- E04（守門）-----------------------------------------------------------------------------------

#[test]
fn i500_held_uart_does_not_start_a_second_daemon() {
    let listing = r#"{"ok":true,"sessions":[{"com":"COM0","state":"READY","attached_real_path":"/isolated/test-tty","foreground_busy":false,"outstanding_commands":0,"interactive_session_id":null,"recovering":false}]}"#;
    let base = TestEnv::posix();
    let endpoint = base.default_socket();
    let t = base
        .with_install_root()
        .with_installed(OLD_VERSION)
        .with_current(OLD_VERSION, None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_ok(&endpoint, "session.list", listing)
        .with_rpc_after_relaunch("session.list", listing);
    t.procs().set_serialwrapd_tty_holders(&[4242]);
    let (rc, j, out) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2, "{out}");
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("DEVICE_STILL_HELD", "update_confirm_released"), "{out}");
    assert_eq!(handoffs(&t), 1, "前提：daemon 已被這次動作停止");
    assert_nothing_started(&t, Mode::SystemdUser);
    assert_stopped_note(&j, &out);
    assert_eq!(current_version(&t), OLD_VERSION);
}

// ---- E05 ----------------------------------------------------------------------------------------

#[test]
fn i500_restart_failure_is_reported() {
    let slot: Arc<Mutex<Option<Arc<FaultFs>>>> = Arc::new(Mutex::new(None));
    let wrap_slot = Arc::clone(&slot);
    let t = upgrade_env(Mode::OnDemand)
        .with_fs_wrapper(move |fs| {
            let faulty = FaultFs::wrap(fs);
            faulty.fail_replace_when_src_contains(".partial");
            *wrap_slot.lock().unwrap() = Some(Arc::clone(&faulty));
            faulty
        })
        .with_spawn_exits(1);
    let (rc, j, out) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2, "{out}");
    assert_backup_failed_after_stop(&t, &j, &out);
    assert_eq!(starts(&t, Mode::OnDemand), 1, "daemon 沒有回來：必須嘗試以原本的方式重新啟動（這次會失敗）");
    assert!(!b(&dict(&j, "update"), "reverted"), "重新啟動失敗不得標示已還原：{out}");
    assert_stopped_note(&j, &out);
    assert!(t.journal_json().is_some(), "重新啟動失敗時 journal 必須保留");
    assert_eq!(current_version(&t), OLD_VERSION);

    // 下一次 setup 照既有 recovery 還原：先排除備份故障，讓只剩 recovery 這件事。
    slot.lock().unwrap().as_ref().unwrap().fail_replace_when_src_contains("\u{1}never");
    let (_, j2, out2) = run_json(&t, &["setup"]);
    let recovered = dict(&j2, "recovered_journal");
    assert!(b(recovered, "ok"), "下一次 setup 的 recovery 必須成功：{out2}");
    assert_eq!(recovered["restored"]["started"], true, "{out2}");
    assert_eq!(current_version(&t), OLD_VERSION, "recovery 不得切換版本");
}

// ---- E06（守門）-----------------------------------------------------------------------------------

#[test]
fn i500_legacy_daemon_is_not_restarted() {
    let base = TestEnv::posix().with_install_root().with_bundle(OLD_VERSION).with_supervisor_state("on-demand", false, false);
    let endpoint = base.default_socket();
    let t = base
        .with_legacy_daemon(&endpoint, 4242)
        .with_new_daemon_after_legacy(OLD_VERSION)
        .with_fs_fault_replace_source_contains(".partial");
    let (rc, j, out) = run_json(&t, &["setup", "--on-demand"]);
    assert_eq!(rc, 2, "{out}");
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("INTERNAL_ERROR", "journal_write_failed"), "{out}");
    assert_eq!(j.get_key("legacy_daemon_stopped"), Some(&PyValue::Bool(true)), "前提：legacy daemon 已被停止：{out}");
    assert_nothing_started(&t, Mode::OnDemand);
    assert!(!s(&j, "restart_hint").is_empty(), "輸出照舊附上啟動方式：{out}");
}

// ---- E07 ----------------------------------------------------------------------------------------

#[test]
fn i500_rollback_backup_failure_brings_the_daemon_back() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed(OLD_VERSION)
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some(OLD_VERSION))
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(OLD_VERSION)
        .with_rpc_after_relaunch_seq("health.status", &[health(CURRENT_VERSION).as_str()])
        .with_fs_fault_replace_source_contains(".partial");
    t.with_previous_backup_mode("windows-task");
    let (rc, out, _) = t.run(&["setup", "--rollback"]);
    let j = json(&out);
    assert_eq!(rc, 2, "{out}");
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_journal", "journal_write_failed"),
        "{out}"
    );
    assert_eq!(handoffs(&t), 1, "前提：daemon 已被這次動作停止");
    assert_eq!(starts(&t, Mode::WindowsTask), 1, "原本的 daemon 必須剛好啟動一次：{:?}", acts(&t));
    let update = dict(&j, "rollback");
    assert!(b(update, "reverted"), "{out}");
    assert_eq!(current_version(&t), CURRENT_VERSION, "current 不得改變");
    assert!(t.journal_json().is_none(), "已還原後 journal 必須清掉：{out}");
    let releases = acts(&t).iter().filter(|a| a.starts_with("release_autostart")).count();
    assert_eq!(releases, 1, "自動啟動的暫停只能撤銷一次：{:?}", acts(&t));
}

// ---- --with-sudo 的傳遞 ---------------------------------------------------------------------------

/// 測試台無法建立 systemd-system 的 `/etc/systemd/system/serialwrap.service`（固定的真實路徑，snapshot 階段即失敗），
/// 因此以 systemd-user 搭配 `--with-sudo` 驗證：撤銷 hold、set_enabled、Start 都必須帶 sudo 旗標（fake 記錄每次呼叫的 with_sudo）。
#[test]
fn i500_with_sudo_restart_carries_sudo() {
    let t = upgrade_env(Mode::SystemdUser).with_fs_fault_replace_source_contains(".partial");
    let (rc, j, out) = run_json(&t, &["setup", "--with-sudo"]);
    assert_eq!(rc, 2, "{out}");
    assert_backup_failed_after_stop(&t, &j, &out);
    let actions = t.service().actions();
    let starts: Vec<_> = actions.iter().filter(|a| a.1 == "start").collect();
    assert_eq!(starts.len(), 1, "原本的 daemon 必須剛好啟動一次：{actions:?}");
    assert!(starts[0].2, "啟動必須帶 sudo：{actions:?}");
    let releases: Vec<_> = actions.iter().filter(|a| a.1.starts_with("release_autostart")).collect();
    assert_eq!(releases.len(), 1, "自動啟動的暫停只能撤銷一次：{actions:?}");
    assert!(releases[0].2, "撤銷 hold 必須帶 sudo：{actions:?}");
    for a in actions.iter().filter(|a| a.1.starts_with("set_enabled")) {
        assert!(a.2, "set_enabled 必須帶 sudo：{actions:?}");
    }
    assert!(b(&dict(&j, "update"), "reverted"), "{out}");
    assert!(t.journal_json().is_none(), "{out}");
}
