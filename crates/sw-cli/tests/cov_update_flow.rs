//! 0.5.3 覆蓋補測（sw-cli 一）：`setup` 更新／回滾流程各失敗點的結果碼、回報內容與磁碟殘留。
//!
//! 只用既有測試替身（假檔案系統故障注入、假服務控制、假 RPC、可腳本化的設定讀取），不改產品碼行為；
//! 每個案例一個失敗點，斷言看結束碼、回報的 `error_code`／`phase`／`reason`、`current-release.json`、
//! journal 與稽核用的服務動作，不只斷言「有回錯誤」。

mod support;

use support::*;

fn health(version: &str) -> String {
    format!(r#"{{"ok":true,"pid":5252,"version":"{version}","wal":{{"healthy":true}}}}"#)
}

/// 0.4.0 → 目前版本的 windows-task 更新；失敗在「啟動新版之前」的案例，還原時 daemon 應回報舊版，
/// 因此把重新拉起後的 `health.status` 改成只回舊版（避免替身先吐出新版的序列順序造成假失敗）。
fn upd() -> TestEnv {
    TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch_seq("health.status", &[health("0.4.0").as_str()])
}

#[allow(dead_code)]
fn rb() -> TestEnv {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some("0.4.0"))
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version("0.4.0");
    t.with_previous_backup_mode("windows-task");
    t
}

fn current_version(t: &TestEnv) -> String {
    sw_cli::install_layout::read_current(&t.root())
        .unwrap()
        .unwrap()
        .bundle_version
}

fn acts(t: &TestEnv) -> Vec<String> {
    t.service().actions().into_iter().map(|a| a.1).collect()
}

fn run_json(t: &TestEnv, argv: &[&str]) -> (i32, sw_proto::pyjson::PyValue, String) {
    let (rc, out, err) = t.run_from_bundle(argv);
    (rc, json(&out), err)
}

// ---- 驗證階段：current／設定／stage -------------------------------------------------

#[test]
fn update_with_unparsable_current_reports_verify_failure_and_touches_nothing() {
    let t = upd();
    let current = t.root().current_file;
    t.write_file(&current, b"{not json");
    let (rc, j, err) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INVALID_ARGS", "update_verify", "current_read_failed")
    );
    assert!(s(&j, "message").contains("current-release.json"), "{j:?}");
    assert!(err.starts_with("serialwrap: setup failed: INVALID_ARGS: "), "{err}");
    assert!(j.get_key("update").is_none(), "尚未建立 update 報告：{j:?}");
    assert_eq!(std::fs::read(&current).unwrap(), b"{not json", "壞檔不得被改寫");
    assert!(acts(&t).is_empty(), "不得動監管項：{:?}", acts(&t));
    assert!(t.journal_json().is_none(), "尚未開始交易就不得留 journal");
}

#[test]
fn update_config_turning_unreadable_after_first_read_fails_in_verify_phase() {
    // 第 1 次讀取（setup 入口）通過，第 2 次（execute_change）讀到壞 YAML。
    let t = upd().with_config_rewritten_on_nth_read(2, b"supervision_mode: [unclosed\n");
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_verify", "config_read_failed")
    );
    assert!(s(&j, "message").contains("YamlError"), "{j:?}");
    assert_eq!(j["update"]["from_version"], "0.4.0");
    assert_eq!(j["update"]["steps"].as_array().unwrap().last().unwrap()["step"], "verify");
    assert!(acts(&t).is_empty());
    assert_eq!(current_version(&t), "0.4.0");
    assert!(t.journal_json().is_none());
}

#[test]
fn update_config_turning_unreadable_before_endpoint_resolution_refuses_in_safety_phase() {
    // 第 3 次讀取發生在 instance endpoint 解析：讀不到設定就不能判定 endpoint 是否為本機。
    let t = upd().with_config_rewritten_on_nth_read(3, b"supervision_mode: [unclosed\n");
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_safety_check", "endpoint_not_local")
    );
    assert!(s(&j, "message").starts_with("config.yaml 讀取失敗"), "{j:?}");
    assert!(acts(&t).is_empty(), "拒絕前不得停止監管：{:?}", acts(&t));
    assert!(t.journal_json().is_none(), "拒絕後 journal 必須清除");
    assert_eq!(current_version(&t), "0.4.0");
}

#[test]
fn update_stage_version_copy_failure_keeps_verify_journal_and_current() {
    let t = upd().with_fs_fault_copy_tree();
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_verify", "install_io")
    );
    assert_eq!(s(&j, "message"), "fake copy_tree fault");
    assert!(acts(&t).is_empty());
    assert_eq!(current_version(&t), "0.4.0", "current 指標不得前進");
    let journal = t.journal_json().expect("verify 階段失敗須保留 journal 供下次復原");
    assert_eq!(journal["step"], "verify");
    assert!(!t.root().versions.join(CURRENT_VERSION).exists(), "半成品版本目錄不得留下");
}

// ---- 切換後的失敗：回退並還原 ------------------------------------------------------

fn assert_reverted_to_old(t: &TestEnv, j: &sw_proto::pyjson::PyValue, reason: &str) {
    assert_eq!(s(j, "reason"), reason, "{j:?}");
    assert_eq!(j["update"]["reverted"], true, "{j:?}");
    assert_eq!(j["update"]["revert_pending"], false, "{j:?}");
    assert_eq!(current_version(t), "0.4.0", "current 指標必須回到舊版");
    assert_eq!(
        t.entry_bytes("serialwrap.exe"),
        t.version_bytes("0.4.0", "bin/serialwrap.exe"),
        "穩定入口必須回到舊版"
    );
    assert!(t.journal_json().is_none(), "回退完成後 journal 必須清除");
    let failure = t.backup_dir_of(&j);
    assert!(failure.join("failure.json").exists(), "必須留下失敗紀錄");
}

#[test]
fn update_supervisor_definition_install_failure_reverts_and_names_the_cause() {
    let t = upd();
    t.service().fail_records("install", 7);
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "message")),
        ("INTERNAL_ERROR", "update_start_and_verify", "監管定義安裝失敗")
    );
    assert_reverted_to_old(&t, &j, "supervisor_install_failed");
    assert_eq!(
        acts(&t),
        ["hold_autostart", "install", "release_autostart:true", "set_enabled:true", "start"],
        "install 失敗後只做還原：撤 hold、還原啟用狀態、啟動舊版"
    );
}

#[test]
fn update_old_supervisor_removal_failure_reverts_with_ran_commands() {
    let t = upd();
    t.service().fail_records("uninstall", 5);
    let (rc, j, _) = run_json(&t, &["setup", "--on-demand"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "message")),
        ("INTERNAL_ERROR", "update_start_and_verify", "無法移除舊監管模式（exit 5）")
    );
    assert_reverted_to_old(&t, &j, "supervisor_remove_failed");
    let failure = std::fs::read_to_string(
        t.backup_dir_of(&j).join("failure.json"),
    )
    .unwrap();
    let failure = json(&failure);
    assert_eq!(failure["detail"]["ran"][0][1], "uninstall", "失敗紀錄須列出實際跑過的命令：{failure:?}");
}

#[test]
fn update_enabling_target_supervisor_failure_keeps_journal_for_setup_recovery() {
    // on-demand → windows-task：啟用目標監管項失敗時已切換，不自動回退，journal 留給下一次 setup 復原。
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("on-demand", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    t.service().fail_records("set_enabled:true", 1);
    let (rc, j, _) = run_json(&t, &["setup", "--windows-task"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_autostart_release", "autostart_release_failed")
    );
    assert_eq!(s(&j, "message"), "目標監管模式無法啟用，journal 保留供 setup 復原");
    assert_eq!(j["update"]["reverted"], false);
    assert!(!acts(&t).iter().any(|a| a == "start"), "未啟用就不得啟動");
    assert_eq!(t.journal_json().expect("journal 必須保留")["step"], "start_and_verify");
    assert_eq!(current_version(&t), CURRENT_VERSION, "已切換的 current 不回退");
}

#[test]
fn update_instance_busy_before_start_defers_revert_and_keeps_journal() {
    // 切換後、啟動前，監管項重新拉起一個正在燒錄的實例：交接被拒，須回退而非啟動新版。
    let t = upd().with_instance_appears_at("entries_switching:after_effect", 5252, &["flash"]);
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "handoff")),
        ("FLASHING_BUSY", "update_start_and_verify", "refused")
    );
    assert_eq!(j["busy"][0]["ops"][0], "flash");
    // 正在燒錄的實例不得被回退中斷：回退延後，journal 留給下一次 setup。
    assert_eq!(j["update"]["reverted"], false, "{j:?}");
    assert_eq!(j["update"]["revert_pending"], true, "{j:?}");
    assert_eq!(j["update"]["revert_error"]["error_code"], "FLASHING_BUSY");
    assert_eq!(j["update"]["revert_error"]["phase"], "update_revert");
    assert!(t.process().spawns().is_empty(), "不得啟動任何版本");
    assert!(!acts(&t).iter().any(|a| a == "start"));
    assert_eq!(t.journal_json().expect("回退延後須保留 journal")["step"], "start_and_verify");
}
