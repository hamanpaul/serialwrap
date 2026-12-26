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

// ---- 中斷後 autostart-hold.json 的復原判讀 ----------------------------------------------------

fn hold_env() -> TestEnv {
    TestEnv::posix()
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_config("supervision_mode: on-demand\n")
        .with_supervisor_state("on-demand", false, false)
}

fn write_hold(t: &TestEnv, body: &str) -> std::path::PathBuf {
    let path = hold_file(t);
    t.write_file(&path, body.as_bytes());
    path
}

fn run_setup(t: &TestEnv) -> (i32, PyValue) {
    let (rc, out, _) = t.run(&["setup", "--on-demand"]);
    (rc, json(&out))
}

use sw_proto::pyjson::PyValue;

#[test]
fn hold_record_that_is_not_an_object_or_lacks_required_fields_is_refused_and_kept() {
    for (body, reason, message_part) in [
        ("[1,2]\n", "autostart_hold_corrupt", "頂層必須為物件"),
        ("{not json\n", "autostart_hold_corrupt", ""),
        (
            r#"{"schema_version":2,"op":"supervision_set","old_mode":"windows-task","target_mode":"on-demand"}"#,
            "autostart_hold_ambiguous",
            "欄位不足或版本不支援",
        ),
        (
            r#"{"schema_version":1,"op":"other_op","old_mode":"windows-task","target_mode":"on-demand"}"#,
            "autostart_hold_ambiguous",
            "欄位不足或版本不支援",
        ),
        (r#"{"schema_version":1,"op":"supervision_set","target_mode":"on-demand"}"#, "autostart_hold_ambiguous", "欄位不足或版本不支援"),
    ] {
        let t = hold_env();
        let path = write_hold(&t, body);
        let (rc, j) = run_setup(&t);
        assert_eq!(rc, 2, "{body}：{j:?}");
        assert_eq!(
            (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
            ("INTERNAL_ERROR", "supervision_set_recover", reason),
            "{body}"
        );
        assert!(s(&j, "message").contains(message_part), "{body}：{j:?}");
        assert_eq!(std::fs::read(&path).unwrap(), body.as_bytes(), "無法判讀的 hold 紀錄必須原樣保留");
        assert!(t.service().actions().is_empty(), "{body}：不得動監管項");
    }
}

#[test]
fn hold_record_for_unfinished_switch_with_running_target_is_ambiguous() {
    // 設定仍指向舊模式（on-demand），但目標監管項已在執行：不能判定該不該撤銷，保留 hold。
    let t = hold_env();
    t.service().query_script(vec![sw_pal::service_ctl::TaskQuery::Running]);
    let body = r#"{"schema_version":1,"op":"supervision_set","old_mode":"on-demand","target_mode":"systemd-user","kind":"no_supervisor"}"#;
    let path = write_hold(&t, body);
    let (rc, j) = run_setup(&t);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!((s(&j, "reason"), s(&j, "message")), ("autostart_hold_ambiguous", "設定仍指向舊模式，但目標監管項已在執行或狀態不明"));
    assert_eq!(j["autostart_hold"]["target_mode"], "systemd-user", "回報要附上原紀錄供人判讀");
    assert!(path.exists());
}

#[test]
fn hold_record_release_failure_keeps_the_record() {
    let t = hold_env();
    t.service().respond(refusal("on-demand", "release_autostart", false));
    let body = r#"{"schema_version":1,"op":"supervision_set","old_mode":"windows-task","target_mode":"on-demand","kind":"task_disabled","prior_enabled":true}"#;
    let path = write_hold(&t, body);
    let (rc, j) = run_setup(&t);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!(
        (s(&j, "reason"), s(&j, "message")),
        ("autostart_release_failed", "service refused")
    );
    assert!(path.exists(), "撤銷失敗必須保留 hold 紀錄");
}

#[test]
fn hold_record_kinds_are_rebuilt_and_non_boolean_prior_enabled_means_unknown() {
    // (kind, prior_enabled)：未知的 kind 依舊模式推導；prior_enabled 不是布林就不還原啟用狀態（keep）。
    for (kind, prior, expected_release) in [
        ("service_disabled", r#""prior_enabled":true"#, "release_autostart:true"),
        ("no_supervisor", r#""prior_enabled":"maybe""#, "release_autostart:keep"),
        ("totally_unknown", r#""prior_enabled":null"#, "release_autostart:keep"),
    ] {
        let t = hold_env();
        let body = format!(
            r#"{{"schema_version":1,"op":"supervision_set","old_mode":"on-demand","target_mode":"on-demand",{prior},"kind":"{kind}"}}"#
        );
        // 設定在舊模式與目標模式之間任一個都算「可判讀」；這裡舊＝目標＝on-demand，目標視為已停止。
        let path = write_hold(&t, &body);
        let (rc, j) = run_setup(&t);
        assert_eq!(rc, 0, "{kind}：{j:?}");
        assert_eq!(j["recovered_autostart_hold"]["action"], "restored", "{kind}");
        assert!(!path.exists(), "{kind}：復原成功後 hold 紀錄必須移除");
        assert!(acts(&t).iter().any(|a| a == expected_release), "{kind}：應執行 {expected_release}：{:?}", acts(&t));
    }
}

#[test]
fn switch_refuses_when_the_restart_policy_of_the_unit_cannot_be_read() {
    let base = TestEnv::posix().with_systemd(true).with_var("USER", "alice").with_supervisor_state("systemd-user", true, true);
    let ep = base.default_socket();
    let t = base.with_idle_daemon(&ep, 4242).with_command(
        &["systemctl", "--user", "show", "serialwrap", "-p", "Restart", "--value"],
        1,
        "",
        "Unit serialwrap.service could not be found.\n",
    );
    let (rc, out, _) = t.run(&["supervision-mode", "set", "on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason"), s(&j, "previous_mode")),
        ("INTERNAL_ERROR", "supervision_set_safety_check", "autostart_hold_plan_failed", "systemd-user")
    );
    assert_eq!(s(&j, "message"), "讀取監管 Restart 設定失敗（exit 1）：Unit serialwrap.service could not be found.");
    assert!(!hold_file(&t).exists());
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.handoff_stop"), "計畫寫不出來就不得要求交接");
    assert!(acts(&t).is_empty(), "不得動監管項");
}

#[test]
fn switch_reports_config_that_becomes_unreadable_while_resolving_endpoints_or_reconciling() {
    // 第 4 次讀取：解析目標模式 endpoint → 在安全檢查階段拒絕，附 previous_mode。
    let t = wintask_env()
        .with_idle_daemon(EP, 4242)
        .with_config("supervision_mode: windows-task\n")
        .with_config_rewritten_on_nth_read(4, b"supervision_mode: [bad\n");
    let (rc, out, _) = t.run(&["supervision-mode", "set", "on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase"), s(&j, "previous_mode")), ("INTERNAL_ERROR", "supervision_set_safety_check", "windows-task"));
    assert!(s(&j, "message").starts_with("config.yaml 讀取失敗："), "{j:?}");
    assert!(acts(&t).is_empty(), "拒絕前不得動監管項");
    assert!(!hold_file(&t).exists());

    // 第 5 次讀取：reconcile 階段 → phase=supervision_set_reconcile，並說明 YAML 解析錯誤。
    let t = wintask_env()
        .with_idle_daemon(EP, 4242)
        .with_config("supervision_mode: windows-task\n")
        .with_config_rewritten_on_nth_read(5, b"supervision_mode: [bad\n");
    let (rc, out, _) = t.run(&["supervision-mode", "set", "on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase"), s(&j, "previous_mode")), ("INTERNAL_ERROR", "supervision_set_reconcile", "windows-task"));
    assert!(s(&j, "message").contains("YamlError"), "{j:?}");
}

#[test]
fn switch_reports_failed_hard_stop_after_a_handoff_the_daemon_never_honours() {
    let base = TestEnv::posix()
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true);
    let ep = base.default_socket();
    let t = base.with_daemon_alive_forever(&ep, 4242);
    t.rpc().respond(
        &t.isolated_endpoint(&ep),
        "daemon.handoff_stop",
        r#"{"ok":true,"stopping":true,"handoff_token":"0123456789abcdef0123456789abcdef"}"#,
    );
    t.service().respond(refusal("systemd-user", "hold_autostart", true));
    t.service().respond(refusal("systemd-user", "hard_stop", false));
    let (rc, out, _) = t.run(&["supervision-mode", "set", "on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "reason"), s(&j, "message"), s(&j, "phase"), s(&j, "previous_mode")),
        ("INTERNAL_ERROR", "autostart_hold_unverified", "service refused", "supervision_set_safety_check", "systemd-user")
    );
    assert!(acts(&t).iter().any(|a| a == "hard_stop"), "必須真的嘗試過 hard stop：{:?}", acts(&t));
    assert!(acts(&t).iter().any(|a| a.starts_with("release_autostart")), "失敗後必須撤銷 hold：{:?}", acts(&t));
    assert!(!hold_file(&t).exists(), "撤銷成功後 hold 紀錄必須清掉");
}

#[test]
fn switch_releases_hold_when_writing_persisted_hold_record_fails() {
    // 第 1 次寫入 autostart-hold.json（placeholder）成功，取得 hold 後第 2 次寫入（persisted）失敗：
    // 必須撤銷 hold、移除 hold 紀錄並回報 autostart_hold_record。
    let t = wintask_env()
        .with_idle_daemon(EP, 4242)
        .with_fs_fault_write_suffix_after("autostart-hold.json", 1);
    let (rc, out, _) = t.run(&["supervision-mode", "set", "on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "supervision_set_safety_check", "autostart_hold_record")
    );
    assert!(s(&j, "message").contains("fake write fault"), "{j:?}");
    assert_eq!(t.fs_write_fault_hits(), 1);
    assert_eq!(acts(&t), ["hold_autostart", "release_autostart:true"], "寫入失敗必須撤銷剛取得的 hold");
    assert!(!hold_file(&t).exists(), "撤銷後必須移除 placeholder hold 紀錄");
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.handoff_stop"), "不得繼續送交接");
}

#[test]
fn switch_finishes_hold_when_updating_hold_record_after_handoff_fails() {
    // 交接成功後第 3 次寫入 autostart-hold.json 失敗：必須附 previous_mode、撤銷 hold 並清掉 hold 紀錄。
    let t = wintask_env()
        .with_idle_daemon(EP, 4242)
        .with_fs_fault_write_suffix_after("autostart-hold.json", 2);
    let (rc, out, _) = t.run(&["supervision-mode", "set", "on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason"), s(&j, "previous_mode")),
        ("INTERNAL_ERROR", "supervision_set_safety_check", "autostart_hold_record", "windows-task")
    );
    assert!(s(&j, "message").contains("fake write fault"), "{j:?}");
    assert_eq!(t.fs_write_fault_hits(), 1);
    assert!(acts(&t).iter().any(|a| a.starts_with("release_autostart")), "必須撤銷 hold：{:?}", acts(&t));
    assert!(!hold_file(&t).exists(), "撤銷成功後必須清掉 hold 紀錄");
}

#[test]
fn switch_without_initial_daemon_reports_relaunched_instance_appearing_before_reconcile() {
    // safety_check 時沒有 daemon（snapshot=None），進入 ensure_released_or_rehandoff 時行程掃描出現新實例
    // 且交接連線被拒：必須回報失敗並附 relaunched.pid，同時撤銷 hold。
    let appeared = DaemonProc::win(8181, EP);
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", true, true)
        .with_config("supervision_mode: windows-task\n")
        .with_rpc_refused(EP);
    t.procs().script(vec![vec![], vec![appeared.clone()], vec![appeared]]);
    let (rc, out, _) = t.run(&["supervision-mode", "set", "on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "phase"), s(&j, "previous_mode")), ("supervision_set_safety_check", "windows-task"));
    assert_eq!(j["relaunched"]["pid"], 8181, "必須附帶新出現實例的 pid：{j:?}");
    assert!(acts(&t).iter().any(|a| a.starts_with("release_autostart")), "失敗後必須撤銷 hold：{:?}", acts(&t));
    assert!(!hold_file(&t).exists());
}

#[test]
fn switch_reports_hold_release_failure_after_reconcile_and_notes_force_ignored() {
    let t = wintask_env().with_idle_daemon(EP, 4242);
    t.service().respond(refusal("windows-task", "hold_autostart", true));
    t.service().respond(refusal("windows-task", "release_autostart", false));
    let (rc, out, _) = t.run(&["supervision-mode", "set", "on-demand", "--force"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "previous_mode"), s(&j, "reason")),
        ("INTERNAL_ERROR", "supervision_set_release", "windows-task", "autostart_release_failed")
    );
    assert_eq!(j["force_ignored"], true, "--force 不適用時必須標記 force_ignored：{j:?}");
    assert_eq!(j["autostart_release_error"]["release"]["hint"], "service refused");
    assert_eq!(j["autostart_release_error"]["release"]["rc"], 1);
    assert!(hold_file(&t).exists(), "撤銷失敗時必須保留 autostart-hold.json 供下次復原");
}

#[test]
fn switch_reports_hold_file_removal_failure_after_releasing_hold() {
    let t = wintask_env()
        .with_idle_daemon(EP, 4242)
        .with_fs_fault_remove_suffix("autostart-hold.json");
    let (rc, out, _) = t.run(&["supervision-mode", "set", "on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "supervision_set_release", "autostart_release_failed")
    );
    assert!(s(&j, "autostart_release_error").contains("fake remove fault"), "{j:?}");
    assert!(acts(&t).iter().any(|a| a.starts_with("release_autostart")), "必須已完成監管 hold 撤銷：{:?}", acts(&t));
    assert!(hold_file(&t).exists(), "刪除失敗時檔案仍在磁碟上");
}
