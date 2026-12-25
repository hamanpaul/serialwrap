//! 0.5.3 覆蓋補測（sw-cli 一）：`supervision-mode set` 在安全檢查、持有 hold 與交接各階段的失敗回報。
//! 每個案例一個失敗點，斷言結束碼、`error_code`／`phase`／`reason`、autostart-hold.json 是否殘留與服務動作。

mod support;

use support::*;
use sw_pal::service_ctl::ServiceResult;

const EP: &str = "tcp://127.0.0.1:48700";

fn wintask_env() -> TestEnv {
    TestEnv::windows()
        .with_supervisor_state("windows-task", true, true)
        .with_procs(vec![DaemonProc::win(4242, EP)])
}

fn refusal(mode: &str, action: &str, ok: bool) -> ServiceResult {
    ServiceResult {
        ok,
        mode: mode.into(),
        action: action.into(),
        rc: Some(if ok { 0 } else { 1 }),
        stdout: None,
        stderr: None,
        error_code: (!ok).then_some("INTERNAL_ERROR"),
        hint: (!ok).then(|| "service refused".to_string()),
        phase: None,
    }
}

fn hold_file(t: &TestEnv) -> std::path::PathBuf {
    t.state_dir().join("autostart-hold.json")
}

fn acts(t: &TestEnv) -> Vec<String> {
    t.service().actions().into_iter().map(|a| a.1).collect()
}

fn loop_env() -> TestEnv {
    TestEnv::posix()
        .with_supervisor_state("systemd-user", true, true)
        .with_supervisor_ignores_hold()
        .with_restart_on_failure()
        .with_daemon_exit_code_after_handoff(1)
        .with_idle_daemon_default(4242)
        .with_new_daemon_handoff_pids(&[9000, 9001, 9002])
        .with_systemd(true)
        .with_var("USER", "alice")
}

#[test]
fn switch_refuses_when_the_supervisor_cannot_hold_autostart_and_leaves_no_hold_record() {
    let t = wintask_env().with_idle_daemon(EP, 4242);
    t.service().respond(refusal("windows-task", "hold_autostart", false));
    let (rc, out, _) = t.run(&["supervision-mode", "set", "on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason"), s(&j, "message")),
        ("INTERNAL_ERROR", "supervision_set_safety_check", "autostart_hold_unverified", "service refused")
    );
    assert!(!hold_file(&t).exists(), "hold 沒取得就不得留下 autostart-hold.json");
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.handoff_stop" && r.1 != "daemon.stop"));
}

#[test]
fn switch_from_on_demand_times_out_when_autostart_lock_is_held_elsewhere() {
    let t = TestEnv::posix()
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("on-demand", false, false)
        .with_idle_daemon_default(4242)
        .with_autostart_lock_holder(None);
    let (rc, out, _) = t.run(&["supervision-mode", "set", "systemd-user"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason"), s(&j, "message")),
        ("TIMEOUT", "supervision_set_safety_check", "autostart_lock_timeout", "無法取得 autostart.lock；請稍後重試")
    );
    assert!(!hold_file(&t).exists(), "取不到鎖就不得留下 hold 紀錄");
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.handoff_stop"), "沒拿到鎖就不得要求交接");
    assert!(t.clock().elapsed() >= std::time::Duration::from_secs(15), "必須等滿鎖逾時");
}

#[test]
fn switch_reports_unreadable_config_in_two_places_with_different_shapes() {
    // 第 1、2 次讀取：recover_autostart_hold 之後立刻讀舊模式 → reason=config_read_failed。
    let t = wintask_env()
        .with_idle_daemon(EP, 4242)
        .with_config("supervision_mode: windows-task\n")
        .with_config_rewritten_on_nth_read(2, b"supervision_mode: [bad\n");
    let (rc, out, _) = t.run(&["supervision-mode", "set", "on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "supervision_set_safety_check", "config_read_failed")
    );
    assert!(s(&j, "message").contains("YamlError"), "{j:?}");
    assert!(j.get_key("previous_mode").is_none(), "還不知道舊模式時不得填 previous_mode");
    assert!(acts(&t).is_empty());

    // 第 3 次讀取：解析舊模式的 instance endpoint → 拒絕並附 previous_mode。
    let t = wintask_env()
        .with_idle_daemon(EP, 4242)
        .with_config("supervision_mode: windows-task\n")
        .with_config_rewritten_on_nth_read(3, b"supervision_mode: [bad\n");
    let (rc, out, _) = t.run(&["supervision-mode", "set", "on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("INTERNAL_ERROR", "supervision_set_safety_check"));
    assert!(s(&j, "message").starts_with("config.yaml 讀取失敗："), "{j:?}");
    assert_eq!(s(&j, "previous_mode"), "windows-task");
    assert!(acts(&t).is_empty());
    assert!(!hold_file(&t).exists());
}

#[test]
fn switch_reports_relaunch_loop_with_the_pids_and_releases_the_hold() {
    let t = loop_env();
    let (rc, out, _) = t.run(&["supervision-mode", "set", "on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "reason"), s(&j, "phase"), s(&j, "previous_mode")),
        ("DEVICE_STILL_HELD", "relaunch_loop", "supervision_set_safety_check", "systemd-user")
    );
    let pids: Vec<i64> = j["pids"].as_array().unwrap().iter().map(|p| p.as_i64().unwrap()).collect();
    assert_eq!(pids, vec![9000, 9001, 9002]);
    assert!(acts(&t).iter().any(|a| a.starts_with("release_autostart")), "必須撤銷 hold：{:?}", acts(&t));
    assert!(!hold_file(&t).exists(), "撤銷成功後 hold 紀錄必須清掉");
    assert!(j.get_key("autostart_release_error").is_none());
}

#[test]
fn switch_reports_failed_hold_release_next_to_the_original_failure() {
    let t = loop_env();
    t.service().respond(refusal("systemd-user", "hold_autostart", true));
    t.service().respond(refusal("systemd-user", "release_autostart", false));
    let (rc, out, _) = t.run(&["supervision-mode", "set", "on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(s(&j, "reason"), "relaunch_loop", "原始失敗不得被撤銷失敗蓋掉：{j:?}");
    let release = &j["autostart_release_error"]["release"];
    assert_eq!(release["hint"], "service refused");
    assert_eq!(release["rc"], 1);
    assert_eq!(release["error_code"], "INTERNAL_ERROR");
    assert!(hold_file(&t).exists(), "撤銷失敗時 hold 紀錄必須保留，供下次 setup 復原");
}
