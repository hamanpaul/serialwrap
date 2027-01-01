//! 0.5.3 覆蓋補測（sw-cli 一）：`setup` 更新／回滾流程各失敗點的結果碼、回報內容與磁碟殘留。
//!
//! 只用既有測試替身（假檔案系統故障注入、假服務控制、假 RPC、可腳本化的設定讀取），不改產品碼行為；
//! 每個案例一個失敗點，斷言看結束碼、回報的 `error_code`／`phase`／`reason`、`current-release.json`、
//! journal 與稽核用的服務動作，不只斷言「有回錯誤」。

mod support;

use support::*;
use sw_pal::service_ctl::ServiceResult;
use sw_proto::pyjson::PyValue;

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

/// 啟動新版成功、之後才失敗的案例用：`health.status` 照預設序列（先新版、回退後舊版）。
fn upd_full() -> TestEnv {
    upd_full_with(|t| t)
}

/// 同 `upd_full`，但在建立「新版 daemon 替身」之前先套用 `pre`（替身的腳本命令是先進先出，要覆蓋就得排在前面）。
fn upd_full_with(pre: impl FnOnce(TestEnv) -> TestEnv) -> TestEnv {
    let t = pre(TestEnv::windows().with_install_root());
    t.with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
}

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

// ---- 其他 update 失敗：監管查詢、釋放確認 --------------------------------------------

#[test]
fn update_supervisor_enabled_query_failure_refuses_before_any_effect() {
    let t = upd();
    t.service().set_enabled_query(Some(EnabledQuery::Failed("boom".into())));
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason"), s(&j, "message")),
        ("INTERNAL_ERROR", "update_safety_check", "supervisor_query_failed", "boom")
    );
    assert!(acts(&t).is_empty(), "查不到 enabled 就不得停止或 hold：{:?}", acts(&t));
    assert!(t.journal_json().is_none());
    assert_eq!(current_version(&t), "0.4.0");
}

#[test]
fn update_refuses_when_tty_holder_remains_even_if_holder_scan_is_unsupported() {
    // 有 session 持有 COM20 且 holder 掃描「不支援」但仍回報了持有者：不得當成已釋放。
    let t = upd().with_rpc_ok(
        TestEnv::win_endpoint(),
        "session.list",
        r#"{"ok":true,"sessions":[{"com":"COM0","state":"READY","attached_real_path":"COM20","foreground_busy":false,"outstanding_commands":0,"interactive_session_id":null,"recovering":false}]}"#,
    );
    t.procs().holders(vec![77], sw_pal::proc_scan::HolderScanStatus::Unsupported);
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "holders_status")),
        ("DEVICE_STILL_HELD", "update_confirm_released", "unsupported")
    );
    assert_eq!(j["pids"][0], 77);
    assert_eq!(j["holder_unknown"], false);
    assert_eq!(acts(&t), ["hold_autostart", "release_autostart:true"], "失敗後必須撤銷 hold");
    assert_eq!(t.journal_json().expect("確認釋放失敗須保留 journal")["step"], "confirm_released");
    assert_eq!(current_version(&t), "0.4.0");
}

// ---- rollback 驗證階段 ----------------------------------------------------------------

#[test]
fn rollback_with_unparsable_current_reports_verify_failure() {
    let t = rb();
    t.write_file(&t.root().current_file, b"{x");
    let (rc, j, _) = run_json(&t, &["setup", "--rollback"]);
    assert_eq!(rc, 2);
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("INVALID_ARGS", "rollback_verify"));
    assert_eq!(j["rollback"]["op"], "rollback");
    assert_eq!(j["rollback"]["steps"][0]["step"], "verify");
    assert_eq!(j["rollback"]["steps"][0]["ok"], false);
    assert!(acts(&t).is_empty());
    assert_eq!(std::fs::read(t.root().current_file).unwrap(), b"{x");
}

#[test]
fn rollback_without_recorded_previous_backup_is_unavailable() {
    let t = rb();
    let current = std::fs::read_to_string(&t.root().current_file).unwrap();
    let PyValue::Dict(mut d) = sw_proto::pyjson::loads(&current).unwrap() else { panic!() };
    d.0.shift_remove("backup_dir");
    t.write_file(&t.root().current_file, sw_proto::pyjson::dumps_dict(&d, &sw_proto::pyjson::DISK_STABLE).as_bytes());
    let (rc, j, _) = run_json(&t, &["setup", "--rollback"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason"), s(&j, "message")),
        ("INVALID_ARGS", "rollback_verify", "rollback_unavailable", "沒有可回滾的 Previous 版本（Current 未記錄 Previous 完整備份）")
    );
    assert_eq!(j["rollback"]["from_version"], CURRENT_VERSION);
    assert!(acts(&t).is_empty());
    assert_eq!(current_version(&t), CURRENT_VERSION);
}

#[test]
fn rollback_with_incomplete_previous_backup_reports_backup_incomplete() {
    let t = rb();
    let backup = sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().backup_dir.unwrap();
    std::fs::remove_file(std::path::Path::new(&backup).join("manifest.json")).unwrap();
    let (rc, j, _) = run_json(&t, &["setup", "--rollback"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("CHECKSUM_VERIFY_FAILED", "rollback_verify", "backup_incomplete")
    );
    assert_eq!(j["rollback"]["to_version"], "0.4.0");
    assert!(acts(&t).is_empty());
    assert_eq!(current_version(&t), CURRENT_VERSION);
    assert!(t.journal_json().is_none());
}

#[test]
fn rollback_with_tampered_previous_bundle_lists_checksum_diffs() {
    let t = rb();
    t.write_file(&t.root().versions.join("0.4.0").join("bin").join("serialwrap.exe"), b"tampered");
    let (rc, j, _) = run_json(&t, &["setup", "--rollback"]);
    assert_eq!(rc, 2);
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("CHECKSUM_VERIFY_FAILED", "rollback_verify"));
    let diffs = j["diffs"].as_array().expect("必須列出差異");
    assert!(diffs.iter().any(|d| s(d, "field") == "sha256:bin/serialwrap.exe"), "{diffs:?}");
    assert!(acts(&t).is_empty(), "驗證失敗前不得動監管項");
    assert_eq!(current_version(&t), CURRENT_VERSION);
}

#[test]
fn rollback_with_unparsable_previous_manifest_is_invalid() {
    let t = rb();
    t.write_file(&t.root().versions.join("0.4.0").join("release-manifest.json"), b"{bad");
    let (rc, j, _) = run_json(&t, &["setup", "--rollback"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INVALID_ARGS", "rollback_verify", "manifest_invalid")
    );
    assert!(s(&j, "message").starts_with("manifest JSON 無效"), "{j:?}");
    assert_eq!(j["rollback"]["from_version"], CURRENT_VERSION);
    assert_eq!(current_version(&t), CURRENT_VERSION);
}

#[test]
fn rollback_without_previous_manifest_is_refused_as_incompatible_schema() {
    // 缺 manifest 就沒有 state schema 可比對，一律視為不相容（fail closed）。
    let t = rb();
    std::fs::remove_dir_all(t.root().versions.join("0.4.0")).unwrap();
    let (rc, j, _) = run_json(&t, &["setup", "--rollback"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INVALID_ARGS", "rollback_verify", "state_schema_incompatible")
    );
    assert_eq!(j["target_state_schema"], PyValue::Null);
    assert_eq!(j["rollback"]["to_version"], "0.4.0");
    assert_eq!(current_version(&t), CURRENT_VERSION);
}

#[test]
fn rollback_config_turning_unreadable_after_entry_fails_in_verify_phase() {
    let t = rb().with_config_rewritten_on_nth_read(2, b"supervision_mode: [unclosed\n");
    let (rc, j, _) = run_json(&t, &["setup", "--rollback"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "rollback_verify", "config_read_failed")
    );
    assert_eq!(j["rollback"]["steps"][0]["step"], "verify");
    assert!(acts(&t).is_empty());
    assert_eq!(current_version(&t), CURRENT_VERSION);
}

#[test]
fn rollback_records_previous_dir_outside_versions_prefix_using_the_versions_directory() {
    // current 記錄的 previous.dir 不是 versions/ 開頭的相對路徑時，仍以 <root>/versions/<版本> 為準。
    let t = rb();
    let current = std::fs::read_to_string(&t.root().current_file).unwrap();
    let PyValue::Dict(mut d) = sw_proto::pyjson::loads(&current).unwrap() else { panic!() };
    if let Some(PyValue::Dict(previous)) = d.0.get_mut("previous") {
        previous.insert("dir", PyValue::Str("elsewhere/0.4.0".into()));
    }
    t.write_file(&t.root().current_file, sw_proto::pyjson::dumps_dict(&d, &sw_proto::pyjson::DISK_STABLE).as_bytes());
    let (rc, j, _) = run_json(&t, &["setup", "--rollback"]);
    assert_eq!(rc, 0, "{j:?}");
    assert_eq!(current_version(&t), "0.4.0");
    assert_eq!(
        j["rollback"]["steps"][1]["detail"]["version_dir"].as_str().map(|p| p.replace('\\', "/")),
        Some(format!("{}/0.4.0", t.root().versions.display().to_string().replace('\\', "/")))
    );
}

// ---- 啟動後驗證（start_and_verify）各失敗點 ---------------------------------------------------


/// 重新拉起後的 RPC 回應序列：第一輪給新版驗證用，第二輪給回退後的舊版驗證用。
fn relaunch(t: TestEnv, method: &str, new_version_line: &str, restored_line: &str) -> TestEnv {
    t.with_rpc_after_relaunch_seq(method, &[new_version_line, restored_line])
}

fn start_verify_failure(t: &TestEnv) -> (PyValue, String) {
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(s(&j, "phase"), "update_start_and_verify", "{j:?}");
    (j, out)
}

#[test]
fn update_reverts_when_new_daemon_health_status_has_no_version() {
    let t = upd().with_rpc_after_relaunch_seq(
        "health.status",
        &[r#"{"ok":true,"pid":5252,"wal":{"healthy":true}}"#, health("0.4.0").as_str()],
    );
    let (j, _) = start_verify_failure(&t);
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("INVALID_RESPONSE", "pairing_mismatch"));
    assert_eq!(s(&j, "message"), "新版 daemon health.status 缺少版本欄位");
    assert_reverted_to_old(&t, &j, "pairing_mismatch");
}

#[test]
fn update_reverts_when_new_daemon_reports_a_different_version() {
    let t = upd().with_rpc_after_relaunch_seq("health.status", &[health("0.9.9").as_str(), health("0.4.0").as_str()]);
    let (j, _) = start_verify_failure(&t);
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("INTERNAL_ERROR", "pairing_mismatch"));
    assert_eq!((s(&j, "expected_version"), s(&j, "actual_version")), (CURRENT_VERSION, "0.9.9"));
    assert_reverted_to_old(&t, &j, "pairing_mismatch");
}

#[test]
fn update_reverts_when_new_daemon_session_list_is_not_a_list() {
    let t = relaunch(upd_full(), "session.list", r#"{"ok":true}"#, r#"{"ok":true,"sessions":[]}"#);
    let (j, _) = start_verify_failure(&t);
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("INVALID_RESPONSE", "state_incompatible"));
    assert_reverted_to_old(&t, &j, "state_incompatible");
}

#[test]
fn update_reverts_when_new_daemon_lost_a_session_the_old_one_had() {
    let two = r#"{"ok":true,"sessions":[{"com":"COM0","state":"READY","foreground_busy":false,"outstanding_commands":0,"interactive_session_id":null,"recovering":false},{"com":"COM1","state":"READY","foreground_busy":false,"outstanding_commands":0,"interactive_session_id":null,"recovering":false}]}"#;
    let t = upd_full().with_rpc_ok(TestEnv::win_endpoint(), "session.list", two);
    let t = relaunch(
        t,
        "session.list",
        r#"{"ok":true,"sessions":[{"com":"COM0","state":"READY"}]}"#,
        two,
    );
    let (j, _) = start_verify_failure(&t);
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("INVALID_RESPONSE", "state_incompatible"));
    assert!(s(&j, "message").contains("COM1"), "訊息必須點名遺失的 session：{j:?}");
    assert_reverted_to_old(&t, &j, "state_incompatible");
}

#[test]
fn update_reverts_when_new_daemon_smoke_lists_are_malformed() {
    for method in ["alias.list", "device.list"] {
        let t = relaunch(upd_full(), method, r#"{"ok":true}"#, if method == "alias.list" { r#"{"ok":true,"aliases":[]}"# } else { r#"{"ok":true,"devices":[]}"# });
        let (j, _) = start_verify_failure(&t);
        assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("INVALID_RESPONSE", "smoke_failed"), "{method}");
        assert_reverted_to_old(&t, &j, "smoke_failed");
    }
}

#[test]
fn update_reverts_when_switched_cli_cannot_report_its_version() {
    let t = upd_full_with(|t| {
        let cli = t.root().versions.join(CURRENT_VERSION).join("bin").join("serialwrap.exe");
        t.with_command(&[&cli.to_string_lossy(), "--version"], 3, "partial output", "boom")
    });
    let (j, _) = start_verify_failure(&t);
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("INTERNAL_ERROR", "cli_version_failed"));
    assert_eq!(j["returncode"], 3);
    assert_eq!(s(&j, "stdout"), "partial output");
    assert_eq!(s(&j, "stderr"), "boom");
    assert_reverted_to_old(&t, &j, "cli_version_failed");
}

#[test]
fn update_reverts_when_the_stable_entry_no_longer_matches_the_release_manifest() {
    // 啟動驗證時發現穩定入口被換掉：CLI、daemon 與 release 不一致，回退並列出差異。
    let t = upd_full();
    let entry = t.root().bin.join("serialwrapd.exe");
    let t = t.with_hook_at("start_and_verify:daemon_ready", {
        let entry = entry.clone();
        move || std::fs::write(&entry, b"swapped-by-someone-else").unwrap()
    });
    let (j, _) = start_verify_failure(&t);
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("INTERNAL_ERROR", "pairing_mismatch"));
    let diffs = j["update"]["detail"]["pairing_diffs"].as_array().expect("必須列出差異");
    assert!(
        diffs.iter().any(|d| s(d, "field") == "stable_entry:serialwrapd"),
        "{diffs:?}"
    );
    assert_reverted_to_old(&t, &j, "pairing_mismatch");
}

#[test]
fn update_reverts_when_supervisor_refuses_to_start_the_new_version() {
    let t = upd_full();
    let ok = ServiceResult {
        ok: true, mode: "windows-task".into(), action: "x".into(), rc: Some(0), stdout: None, stderr: None, error_code: None, hint: None, phase: None,
    };
    t.service().respond(ok.clone());
    t.service().respond(ok);
    t.service().respond(ServiceResult {
        ok: false, mode: "windows-task".into(), action: "start".into(), rc: Some(1), stdout: None, stderr: None,
        error_code: Some("INTERNAL_ERROR"), hint: Some("task start refused".into()), phase: None,
    });
    let (j, _) = start_verify_failure(&t);
    assert_eq!((s(&j, "error_code"), s(&j, "message")), ("INTERNAL_ERROR", "task start refused"));
    assert_reverted_to_old(&t, &j, "supervisor_start_failed");
}

// ---- 安全檢查階段的 endpoint 與快照失敗 --------------------------------------------------------

fn win_idle_update() -> TestEnv {
    TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, false)
}

#[test]
fn windows_update_refuses_when_no_default_loopback_port_can_be_bound() {
    let t = win_idle_update().with_rpc_listen(std::sync::Arc::new(MockRpcListenerFactory::with_filter(|_| false)));
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INVALID_ARGS", "update_safety_check", "no_available_default_port")
    );
    assert!(s(&j, "message").starts_with("TCP 埠 48700–49151 都無法 bind"), "{j:?}");
    assert!(acts(&t).is_empty(), "拒絕前不得動監管項");
    assert!(t.journal_json().is_none(), "拒絕後 journal 必須清除");
    assert_eq!(current_version(&t), "0.4.0");
}

#[test]
fn update_refuses_non_loopback_endpoint_before_any_effect() {
    let t = win_idle_update();
    let (rc, j, _) = run_json(&t, &["--endpoint", "tcp://10.1.2.3:48700", "setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("REMOTE_NOT_SUPPORTED", "update_safety_check", "endpoint_not_local")
    );
    assert!(s(&j, "message").contains("tcp://10.1.2.3:48700"), "{j:?}");
    assert!(acts(&t).is_empty());
    assert!(t.journal_json().is_none());
    assert_eq!(current_version(&t), "0.4.0");
}

#[test]
fn update_snapshot_write_failure_is_reported_as_journal_failure_and_keeps_the_journal() {
    let t = win_idle_update().with_fs_fault_write_suffix("original.json");
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason"), s(&j, "journal_step")),
        ("INTERNAL_ERROR", "update_journal", "journal_write_failed", "snapshot_taken")
    );
    assert!(s(&j, "message").contains("original.json"), "{j:?}");
    assert!(acts(&t).is_empty());
    assert_eq!(current_version(&t), "0.4.0");
    assert!(t.journal_json().is_some(), "交易已開始：journal 留給下次 setup 復原");
}

#[test]
fn update_refuses_to_overwrite_a_corrupt_existing_version_directory() {
    let t = win_idle_update();
    let dir = t.root().versions.join(CURRENT_VERSION);
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::write(dir.join("bin/serialwrap.exe"), b"corrupt").unwrap();
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("CHECKSUM_VERIFY_FAILED", "update_verify"));
    assert_eq!(s(&j, "message"), "已存在的版本目錄驗證失敗，拒絕覆寫");
    assert_eq!(std::fs::read(dir.join("bin/serialwrap.exe")).unwrap(), b"corrupt", "既有目錄不得被覆寫");
    assert!(acts(&t).is_empty());
    assert_eq!(current_version(&t), "0.4.0");
}

// ---- 入口切換失敗與入口回復 ------------------------------------------------------------------

#[test]
fn update_entry_switch_failure_is_reported_and_previous_entries_are_restored() {
    let t = upd().with_fs_fault_replace_source_contains("serialwrapd.exe.new");
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!((s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")), ("INTERNAL_ERROR", "update_start_and_verify", "install_io"));
    assert_eq!(s(&j, "message"), "fake replace fault");
    assert_reverted_to_old(&t, &j, "install_io");
    assert_eq!(
        t.entry_bytes("serialwrapd.exe"),
        t.version_bytes("0.4.0", "bin/serialwrapd.exe"),
        "第二個入口切換失敗，兩個入口都必須回到舊版"
    );
}

#[test]
fn update_reports_when_entry_switch_fails_and_the_entries_cannot_be_reverted_either() {
    let t = upd()
        .with_fs_fault_replace_source_contains("serialwrapd.exe.new")
        .with_fs_fault_replace_source_contains(".old.");
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!((s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")), ("INTERNAL_ERROR", "update_start_and_verify", "pairing_mismatch"));
    assert_eq!(s(&j, "message"), "安裝入口切換失敗且回復未完成");
    assert!(s(&j, "original").contains("fake replace fault"), "{j:?}");
    assert!(s(&j, "revert").contains("入口回復失敗"), "{j:?}");
    // 入口層的回復失敗不代表整個更新無法還原：交易層以快照／備份把入口、current 與設定都還原，journal 清除。
    assert_reverted_to_old(&t, &j, "pairing_mismatch");
    assert_eq!(t.entry_bytes("serialwrapd.exe"), t.version_bytes("0.4.0", "bin/serialwrapd.exe"));
}

// ---- 切換後寫入 config／current、釋放 hold、啟動前 config 檢查 ------------------------------------

#[test]
fn rollback_config_restore_write_failure_names_the_file_and_keeps_the_transaction() {
    let t = rb().with_fs_fault_write_suffix("config.yaml");
    let (rc, j, _) = run_json(&t, &["setup", "--rollback"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason"), s(&j, "message")),
        ("INTERNAL_ERROR", "update_start_and_verify", "install_io", "fake write fault")
    );
    assert!(s(&j, "path").ends_with("config.yaml"), "{j:?}");
    assert_eq!(j["rollback"]["op"], "rollback");
    assert_eq!(current_version(&t), CURRENT_VERSION, "rollback 沒完成就不得前進 current");
    assert!(t.journal_json().is_some(), "交易未完成：journal 保留");
}

#[test]
fn update_current_pointer_write_failure_keeps_journal_when_even_the_revert_cannot_write_it() {
    let t = upd_full().with_fs_fault_write_suffix("bin\\current-release.json");
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason"), s(&j, "message")),
        ("INTERNAL_ERROR", "update_start_and_verify", "install_io", "fake write fault")
    );
    assert!(s(&j, "path").ends_with("current-release.json"), "{j:?}");
    assert_eq!(j["update"]["reverted"], false);
    assert_eq!(j["update"]["revert_pending"], true, "還原同一個檔案也失敗：必須標為待處理");
    assert!(
        j["update"]["revert_error"]["message"].as_str().unwrap_or_default().contains("current-release.json"),
        "{j:?}"
    );
    assert_eq!(t.journal_json().expect("journal 必須保留")["step"], "revert_to_previous");
    assert_eq!(current_version(&t), "0.4.0", "current 檔從未被改寫");
}

#[test]
fn cross_mode_update_config_write_failure_reverts() {
    let t = upd().with_fs_fault_write_suffix("config.yaml");
    let (rc, j, _) = run_json(&t, &["setup", "--on-demand"]);
    assert_eq!(rc, 2);
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("INTERNAL_ERROR", "update_start_and_verify"));
    assert!(s(&j, "message").contains("fake write fault"), "{j:?}");
    assert_reverted_to_old(&t, &j, "config_update_failed");
    assert!(acts(&t).iter().any(|a| a == "uninstall"), "舊監管已移除，回退時必須重新註冊並啟動：{:?}", acts(&t));
}

#[test]
fn update_keeps_journal_when_the_autostart_hold_cannot_be_released_after_the_switch() {
    let t = upd_full();
    t.service().respond(ServiceResult { ok: true, mode: "windows-task".into(), action: "hold_autostart".into(), rc: Some(0), stdout: None, stderr: None, error_code: None, hint: None, phase: None });
    t.service().respond(ServiceResult { ok: false, mode: "windows-task".into(), action: "release_autostart".into(), rc: Some(1), stdout: None, stderr: None, error_code: Some("INTERNAL_ERROR"), hint: Some("cannot release".into()), phase: None });
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason"), s(&j, "hint")),
        ("INTERNAL_ERROR", "update_autostart_release", "autostart_release_failed", "cannot release")
    );
    assert_eq!(j["update"]["reverted"], false, "已切換、尚未啟動新版：不自動回退");
    assert!(!acts(&t).iter().any(|a| a == "start"), "hold 沒撤銷成功就不得啟動：{:?}", acts(&t));
    assert_eq!(t.journal_json().expect("journal 必須保留")["step"], "start_and_verify");
    assert_eq!(current_version(&t), CURRENT_VERSION);
}

#[test]
fn rollback_refuses_to_start_daemon_when_config_changed_after_restore() {
    // 還原完成、啟動舊 daemon 之前 config 被別人改了：不得啟動，journal 保留。
    let t = rb().with_config_changed_at("start_and_verify:before_effect", b"supervision_mode: on-demand\n# changed\n");
    let (rc, j, _) = run_json(&t, &["setup", "--rollback"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_start_and_verify", "config_ownership_unknown")
    );
    assert!(s(&j, "message").starts_with("啟動前 config 內容與 journal 不一致："), "{j:?}");
    assert!(t.process().spawns().is_empty(), "config 不一致時不得啟動 daemon");
    assert!(t.journal_json().is_some());
}

// ---- 首次安裝（install）切換後的設定讀取失敗 ------------------------------------------------------

fn fresh_windows() -> TestEnv {
    TestEnv::windows()
        .with_install_root()
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", false, false)
        .with_process()
        .with_new_daemon_reporting_version(CURRENT_VERSION)
}

#[test]
fn first_install_reverts_when_config_cannot_be_read_after_the_switch() {
    // 第 4 次讀取：首次安裝在切換後載入設定以決定 socket_path；讀不到就整個回退。
    let t = fresh_windows()
        .with_config("supervision_mode: windows-task\n")
        .with_config_rewritten_on_nth_read(4, b"supervision_mode: [bad\n");
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_start_and_verify", "config_update_failed")
    );
    assert!(s(&j, "message").contains("YamlError"), "{j:?}");
    assert_eq!(j["install"]["op"], "install");
    assert_eq!(j["install"]["reverted"], true, "{j:?}");
    assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none(), "首次安裝回退後不得留下 current");
    assert!(t.journal_json().is_none());
}

#[test]
fn first_install_reports_reconcile_config_failure_with_its_message() {
    // 第 7 次讀取：reconcile 讀設定失敗 → reason=reconcile_failed，訊息為 YAML 解析錯誤。
    let t = fresh_windows()
        .with_config("supervision_mode: windows-task\n")
        .with_config_rewritten_on_nth_read(7, b"supervision_mode: [bad\n");
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_start_and_verify", "reconcile_failed")
    );
    assert!(s(&j, "message").contains("YamlError"), "{j:?}");
    assert_eq!(j["install"]["op"], "install");
}

#[test]
fn first_install_to_systemd_system_records_the_fixed_system_socket() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("on-demand", false, false)
        .with_process()
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--system", "--with-sudo"]);
    assert_eq!(rc, 0, "{out}");
    let config = String::from_utf8(t.config_bytes()).unwrap();
    assert!(config.contains("supervision_mode: systemd-system"), "{config}");
    assert!(config.contains("/run/serialwrap/serialwrapd.sock"), "systemd-system 的 socket 固定為系統 socket：{config}");
    assert!(acts(&t).iter().any(|a| a == "install"), "{:?}", acts(&t));
}

// ---- journal 寫入中途失敗：把 journal 路徑換成目錄，讓後續的原子寫入失敗 ----------------------------

fn break_journal(t: &TestEnv) -> impl Fn() + Send + Sync + 'static {
    let journal = t.root().root.join("install-journal.json");
    move || {
        let _ = std::fs::remove_file(&journal);
        std::fs::create_dir_all(&journal).unwrap();
    }
}

#[test]
fn update_journal_write_failure_while_stopping_releases_the_hold_and_reports_journal_error() {
    let probe = upd();
    let hook = break_journal(&probe);
    let t = probe.with_hook_at("stop_supervisor:after_hold", hook);
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_journal", "journal_write_failed")
    );
    assert_eq!(acts(&t), ["hold_autostart", "release_autostart:true"], "拿到的 hold 必須撤銷，且沒有停止任何東西");
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.handoff_stop" && r.1 != "daemon.stop"), "journal 寫不進去就不得要求 daemon 停止");
    assert_eq!(current_version(&t), "0.4.0");
}

#[test]
fn update_failure_with_unwritable_journal_marks_the_revert_as_pending() {
    // 新版驗證失敗、回退時要記錄 revert_to_previous 卻寫不進 journal：不得宣稱已回退。
    let probe = upd_full();
    let hook = break_journal(&probe);
    let t = probe
        .with_rpc_after_relaunch_seq("health.status", &[health_unhealthy().as_str(), health("0.4.0").as_str()])
        .with_hook_at("start_and_verify:daemon_ready", hook);
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!((s(&j, "reason"), s(&j, "phase")), ("wal_unhealthy", "update_start_and_verify"));
    assert_eq!(j["update"]["reverted"], false, "{j:?}");
    assert_eq!(j["update"]["revert_pending"], true, "{j:?}");
    assert_eq!(current_version(&t), CURRENT_VERSION, "回退沒開始：current 仍是新版");
}

fn health_unhealthy() -> String {
    format!(r#"{{"ok":true,"pid":5252,"version":"{CURRENT_VERSION}","wal":{{"healthy":false}}}}"#)
}

#[test]
fn on_demand_update_times_out_when_autostart_lock_is_held_while_stopping() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("on-demand", true, true)
        .with_idle_daemon_default(4242)
        .with_autostart_lock_holder(None);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("TIMEOUT", "update_autostart_hold", "autostart_lock_timeout")
    );
    assert_eq!(s(&j, "message"), "無法取得 autostart.lock；請稍後重試");
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.handoff_stop" && r.1 != "daemon.stop"), "拿不到鎖就不得停 daemon");
    assert!(t.clock().elapsed() >= std::time::Duration::from_secs(15), "必須等滿鎖逾時");
    assert_eq!(current_version(&t), "0.4.0");
    assert!(t.journal_json().is_none());
}

// ---- 回滾所依據的 Previous 備份被改壞 --------------------------------------------------------------

fn previous_backup_dir(t: &TestEnv) -> std::path::PathBuf {
    std::path::PathBuf::from(sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().backup_dir.unwrap())
}

fn rewrite_json(path: &std::path::Path, edit: impl FnOnce(&mut sw_proto::pyjson::PyDict)) {
    let PyValue::Dict(mut d) = sw_proto::pyjson::loads(&std::fs::read_to_string(path).unwrap()).unwrap() else { panic!("不是物件") };
    edit(&mut d);
    std::fs::write(path, sw_proto::pyjson::dumps_dict(&d, &sw_proto::pyjson::DISK_STABLE)).unwrap();
}

/// 依備份目錄裡實際的檔案內容重寫 manifest 的雜湊（讓「只有目標欄位壞掉」的案例不先被雜湊檢查擋下）。
fn rehash_manifest(dir: &std::path::Path) {
    rewrite_json(&dir.join("manifest.json"), |d| {
        if let Some(PyValue::List(files)) = d.0.get_mut("files") {
            for item in files.iter_mut() {
                if let PyValue::Dict(entry) = item {
                    let relative = entry.get("relative").and_then(|v| v.as_str()).unwrap().to_string();
                    entry.insert("sha256", PyValue::Str(sha256_hex(std::fs::read(dir.join(&relative)).unwrap())));
                }
            }
        }
    });
}

#[test]
fn rollback_refuses_each_kind_of_damaged_previous_backup_without_touching_anything() {
    type Damage = fn(&TestEnv, &std::path::Path);
    let cases: Vec<(&str, Damage, &str)> = vec![
        ("manifest 頂層不是物件", |_, dir| std::fs::write(dir.join("manifest.json"), "[1]").unwrap(), "備份 manifest 頂層必須為物件"),
        ("manifest 缺 files", |_, dir| rewrite_json(&dir.join("manifest.json"), |d| { d.0.shift_remove("files"); }), "備份 manifest 缺少 files 清單"),
        ("files 項目不是物件", |_, dir| rewrite_json(&dir.join("manifest.json"), |d| d.insert("files", PyValue::List(vec![PyValue::Str("x".into())]))), "備份 manifest files 項目必須為物件"),
        (
            "files 項目路徑越界",
            |_, dir| rewrite_json(&dir.join("manifest.json"), |d| {
                d.insert("files", PyValue::List(vec![PyValue::Dict(sw_proto::pyjson::PyDict::from_pairs(vec![
                    ("relative".into(), PyValue::Str("../escape".into())),
                    ("sha256".into(), PyValue::Str("0".repeat(64))),
                ]))]));
            }),
            "備份 manifest 含有越界檔案路徑",
        ),
        ("備份檔案被改", |_, dir| std::fs::write(dir.join("config.yaml"), b"tampered").unwrap(), "備份檔案雜湊不符："),
        (
            "registration.json 不是物件",
            |_, dir| {
                std::fs::write(dir.join("registration.json"), "[1]").unwrap();
                rehash_manifest(dir);
            },
            "registration.json 頂層必須為物件",
        ),
        (
            "registration.json 缺 mode",
            |_, dir| {
                rewrite_json(&dir.join("registration.json"), |d| { d.0.shift_remove("mode"); });
                rehash_manifest(dir);
            },
            "journal 欄位 mode 缺少或非字串",
        ),
        (
            "registration.json 的 running 不是布林",
            |_, dir| {
                rewrite_json(&dir.join("registration.json"), |d| d.insert("running", PyValue::Str("yes".into())));
                rehash_manifest(dir);
            },
            "journal 欄位 running 缺少或非布林",
        ),
        (
            "registration.json 的 enabled 型別錯",
            |_, dir| {
                rewrite_json(&dir.join("registration.json"), |d| d.insert("enabled", PyValue::Str("yes".into())));
                rehash_manifest(dir);
            },
            "journal 欄位 enabled 必須為布林或 null",
        ),
        ("備份目錄不在 backups 底下", |t, _| {
            let outside = t.home().join("elsewhere-backup");
            std::fs::create_dir_all(&outside).unwrap();
            let current = std::fs::read_to_string(&t.root().current_file).unwrap();
            let old = previous_backup_dir(t).to_string_lossy().replace('\\', "\\\\");
            let new = outside.to_string_lossy().replace('\\', "\\\\");
            t.write_file(&t.root().current_file, current.replace(&old, &new).as_bytes());
        }, "Previous 備份目錄不在 install root/backups 內"),
    ];
    for (name, damage, message) in cases {
        let t = rb();
        let dir = previous_backup_dir(&t);
        damage(&t, &dir);
        let current_before = std::fs::read(&t.root().current_file).unwrap();
        let (rc, j, _) = run_json(&t, &["setup", "--rollback"]);
        assert_eq!(rc, 2, "{name}：{j:?}");
        assert_eq!(
            (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
            ("CHECKSUM_VERIFY_FAILED", "rollback_verify", "backup_incomplete"),
            "{name}"
        );
        assert!(s(&j, "message").contains(message), "{name}：訊息應含「{message}」：{j:?}");
        assert!(acts(&t).is_empty(), "{name}：不得動監管項");
        assert_eq!(std::fs::read(&t.root().current_file).unwrap(), current_before, "{name}：current 不得被改");
        assert!(t.journal_json().is_none(), "{name}");
    }
}

// ---- 首次安裝在 WSL 沒有 systemd 時的指引；備份寫入失敗 -------------------------------------------

fn fresh_wsl_without_systemd() -> TestEnv {
    TestEnv::posix()
        .with_install_root()
        .with_bundle(CURRENT_VERSION)
        .with_var("USER", "alice")
        .with_supervisor_state("on-demand", false, false)
        .with_process()
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_wsl(true)
        .with_systemd(false)
        .with_fs_read_override("/etc/wsl.conf", b"[network]\ngenerateResolvConf=false\n")
}

#[test]
fn first_install_on_wsl_without_systemd_lists_the_wsl_conf_command_it_did_not_run() {
    let t = fresh_wsl_without_systemd();
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    let staged_path = t.home().join(".local/share/serialwrap/wsl.conf");
    let staged = staged_path.to_string_lossy().into_owned();
    assert_eq!(
        j["wsl_pending"],
        PyValue::List(vec![PyValue::List(
            ["sudo", "install", "-m", "0644", staged.as_str(), "/etc/wsl.conf"].iter().map(|p| PyValue::Str((*p).into())).collect()
        )]),
        "沒有 --with-sudo 時只列出待執行命令"
    );
    let merged = std::fs::read_to_string(&staged_path).unwrap();
    assert!(merged.contains("[network]") && merged.contains("generateResolvConf = false"), "既有區段必須保留：{merged}");
    assert!(merged.contains("[boot]") && merged.contains("systemd = true"), "必須補入 systemd = true：{merged}");
    assert_eq!((j["wsl_systemd_enabled"].clone(), j["needs_restart"].clone()), (PyValue::Bool(false), PyValue::Bool(false)));
    assert!(j.get_key("hint").is_none());
    assert!(!t.calls().iter().any(|c| c.get(1).map(String::as_str) == Some("install")), "不得自行執行 sudo：{:?}", t.calls());
}

#[test]
fn first_install_on_wsl_with_sudo_writes_wsl_conf_and_asks_for_a_restart() {
    let t = fresh_wsl_without_systemd();
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user", "--with-sudo"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    let staged_path = t.home().join(".local/share/serialwrap/wsl.conf");
    let merged = std::fs::read_to_string(&staged_path).unwrap();
    assert!(merged.contains("[network]") && merged.contains("generateResolvConf = false"), "既有區段必須保留：{merged}");
    assert!(merged.contains("[boot]") && merged.contains("systemd = true"), "必須補入 systemd = true：{merged}");
    assert_eq!((j["wsl_systemd_enabled"].clone(), j["needs_restart"].clone()), (PyValue::Bool(true), PyValue::Bool(true)));
    assert!(s(&j, "hint").contains("wsl --shutdown"), "{j:?}");
    assert!(j.get_key("wsl_pending").is_none());
    assert!(
        t.calls().iter().any(|c| c.first().map(String::as_str) == Some("sudo") && c.last().map(String::as_str) == Some("/etc/wsl.conf")),
        "{:?}",
        t.calls()
    );
}

#[test]
fn update_backup_write_failure_reports_the_journal_phase_and_releases_the_hold() {
    let t = upd().with_fs_fault_replace_source_contains(".partial");
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason"), s(&j, "message")),
        ("INTERNAL_ERROR", "update_journal", "journal_write_failed", "fake replace fault")
    );
    assert!(s(&j, "path").contains("backups"), "{j:?}");
    // issue 500：daemon 已被停止、還沒切換，撤銷 hold 之後還要把原本的 daemon 啟動回來（hold 只撤銷一次、只啟動一次）。
    assert_eq!(
        acts(&t),
        ["hold_autostart", "release_autostart:true", "set_enabled:true", "start"],
        "備份失敗：撤銷 hold，不得切換，並把原本的 daemon 啟動回來"
    );
    assert_eq!(current_version(&t), "0.4.0");
}

// ---- 回退時新版 daemon 停不下來 ------------------------------------------------------------------

#[test]
fn failed_update_marks_revert_pending_when_the_new_daemon_cannot_be_stopped() {
    // 新版驗證失敗；回退時新版 daemon 收下交接卻不結束，且 hard stop 也失敗：不得宣稱已回退。
    let probe = upd_full();
    let rpc = std::sync::Arc::clone(probe.rpc());
    let endpoint = probe.isolated_endpoint(TestEnv::win_endpoint());
    let ok = |action: &str| ServiceResult {
        ok: true, mode: "windows-task".into(), action: action.into(), rc: Some(0), stdout: None, stderr: None, error_code: None, hint: None, phase: None,
    };
    // 依序消耗：hold、釋放 hold、start（更新流程）；回退再 hold，最後 hard_stop 失敗。
    for action in ["hold_autostart", "release_autostart", "start", "hold_autostart"] {
        probe.service().respond(ok(action));
    }
    probe.service().respond(ServiceResult {
        ok: false, mode: "windows-task".into(), action: "hard_stop".into(), rc: Some(1), stdout: None, stderr: None,
        error_code: Some("INTERNAL_ERROR"), hint: Some("cannot end task".into()), phase: None,
    });
    let t = probe
        .with_rpc_after_relaunch_seq("health.status", &[health_unhealthy().as_str(), health("0.4.0").as_str()])
        .with_hook_at("start_and_verify:daemon_ready", move || rpc.clear_stop_after_send(&endpoint, "daemon.handoff_stop"));
    let (rc, j, _) = run_json(&t, &["setup"]);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!(s(&j, "reason"), "wal_unhealthy");
    assert_eq!(j["update"]["reverted"], false, "{j:?}");
    assert_eq!(j["update"]["revert_pending"], true, "{j:?}");
    let revert = &j["update"]["revert_error"];
    assert_eq!(s(revert, "message"), "cannot end task", "{j:?}");
    assert!(acts(&t).iter().any(|a| a == "hard_stop"), "{:?}", acts(&t));
    assert_eq!(current_version(&t), CURRENT_VERSION, "新版停不下來：current 不得回退");
    assert!(t.journal_json().is_some(), "必須保留 journal");
}

// ---- 跨模式更新：設定在不同階段變成讀不到 -----------------------------------------------------------

fn cross_mode_update() -> TestEnv {
    TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_config("supervision_mode: on-demand\n")
        .with_supervisor_state("on-demand", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch_seq("health.status", &[health("0.4.0").as_str()])
}

#[test]
fn cross_mode_update_refuses_when_the_target_instance_endpoint_cannot_be_resolved() {
    // 第 4 次讀取：解析目標模式（windows-task）的 instance endpoint 時設定壞掉。
    let t = cross_mode_update().with_config_rewritten_on_nth_read(4, b"supervision_mode: [bad\n");
    let (rc, j, _) = run_json(&t, &["setup", "--windows-task"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_safety_check", "target_endpoint_not_local")
    );
    assert!(s(&j, "message").starts_with("config.yaml 讀取失敗："), "{j:?}");
    assert!(acts(&t).is_empty(), "拒絕前不得動監管項");
    assert!(t.journal_json().is_none());
    assert_eq!(current_version(&t), "0.4.0");
}

#[test]
fn cross_mode_update_reverts_when_the_config_cannot_be_loaded_to_record_the_new_mode() {
    // 第 5 次讀取：切換完成後載入設定以寫入新模式失敗 → 回退，config 內容不變。
    let t = cross_mode_update().with_config_rewritten_on_nth_read(5, b"supervision_mode: [bad\n");
    let (rc, j, _) = run_json(&t, &["setup", "--windows-task"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_start_and_verify", "config_update_failed")
    );
    assert!(s(&j, "message").contains("YamlError"), "{j:?}");
    assert_reverted_to_old(&t, &j, "config_update_failed");
}

// ---- 快照階段：沒有註冊的監管項、找不到 systemd unit -------------------------------------------------

#[test]
fn update_snapshot_skips_task_export_when_no_task_is_registered() {
    let t = win_idle_update().with_crash_at("snapshot_taken:after_effect");
    t.service().query_script(vec![sw_pal::service_ctl::TaskQuery::NotFound]);
    let (rc, _, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 137, "必須停在 snapshot_taken 完成後的中斷點以驗證快照內容");
    let journal = t.journal_json().expect("必須已寫入 snapshot_taken journal");
    assert_eq!(journal["step"], "snapshot_taken", "{journal:?}");
    let snapshot_dir = t.install_root().join("install-journal.snapshot");
    let original_path = snapshot_dir.join("original.json");
    assert!(original_path.exists(), "快照必須寫出 original.json");
    let original = json(&std::fs::read_to_string(&original_path).unwrap());
    assert_eq!(original["supervisor"]["mode"], "windows-task");
    assert_eq!(original["supervisor"]["enabled"], PyValue::Null);
    assert_eq!(original["supervisor"]["running"], false);
    assert!(
        !t.calls().iter().any(|c| c.first().map(String::as_str) == Some("schtasks") && c.get(1).map(String::as_str) == Some("/Query")),
        "沒有註冊也沒在跑：不得匯出 Task XML：{:?}",
        t.calls()
    );
    assert!(
        !snapshot_dir.join("registered.task.xml").exists(),
        "快照裡不得有 Task XML"
    );
}

#[test]
fn update_refuses_snapshot_when_the_systemd_unit_that_should_exist_is_missing() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242);
    let unit = t.home().join(".config/systemd/user/serialwrap.service");
    let _ = std::fs::remove_file(&unit);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")), ("INTERNAL_ERROR", "update_journal", "journal_write_failed"));
    assert!(s(&j, "message").contains("監管狀態存在但找不到已註冊的 systemd unit"), "{j:?}");
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.handoff_stop" && r.1 != "daemon.stop"), "快照失敗就不得停 daemon");
    assert_eq!(current_version(&t), "0.4.0");
}

#[test]
fn update_snapshot_fails_when_the_registered_task_cannot_be_exported_or_is_malformed() {
    let query = ["schtasks", "/Query", "/TN", "serialwrap", "/XML"];
    let cases: Vec<(i32, &str, &str, &str)> = vec![
        (1, "", "ERROR: denied\n", "無法匯出已註冊的 Windows Task XML（rc=1）：ERROR: denied"),
        (0, "<Task><Settings></Settings></Task>", "", "匯出的 Windows Task XML 缺少唯一的 Settings/Enabled 欄位"),
        (0, "plain text, not xml", "", "無法匯出已註冊的 Windows Task XML（rc=0）："),
    ];
    for (rc_value, stdout, stderr, message) in cases {
        let t = win_idle_update().with_command(&query, rc_value, stdout, stderr);
        let (rc, j, _) = run_json(&t, &["setup"]);
        assert_eq!(rc, 2, "{message}");
        assert_eq!(
            (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
            ("INTERNAL_ERROR", "update_journal", "journal_write_failed"),
            "{message}"
        );
        assert!(s(&j, "message").contains(message), "訊息應含「{message}」：{j:?}");
        assert!(acts(&t).is_empty(), "{message}：快照沒做成就不得動監管項");
        assert_eq!(current_version(&t), "0.4.0");
    }
}

// ---- 首次安裝換埠後的狀態相容驗證：停止前沒有 daemon，改依 state.json 的 RELEASED 紀錄 -----------------

fn fresh_install_on_selected_port(sessions_after_start: &str) -> TestEnv {
    let endpoint = "tcp://127.0.0.1:48716";
    let mock_listen = std::sync::Arc::new(MockRpcListenerFactory::with_filter(|port| port >= 48716));
    let t = TestEnv::windows()
        .with_config("supervision_mode: on-demand\n")
        .with_bundle(CURRENT_VERSION)
        .with_process()
        .with_rpc_listen(mock_listen);
    t.write_file(
        &t.state_dir().join("state.json"),
        br#"{"released":{"COM3":{"reason":"flash"}}}"#,
    );
    let counter = t.process().spawn_counter();
    t.service().set_start_spawn_counter(std::sync::Arc::clone(&counter));
    t.rpc().gate_on_spawn(endpoint, std::sync::Arc::clone(&counter));
    t.rpc().respond(endpoint, "health.ping", &format!(r#"{{"ok":true,"pid":1234,"version":"{CURRENT_VERSION}"}}"#));
    t.rpc().respond(endpoint, "health.status", &format!(r#"{{"ok":true,"pid":1234,"version":"{CURRENT_VERSION}","wal":{{"healthy":true}}}}"#));
    t.rpc().respond(endpoint, "session.list", sessions_after_start);
    t.rpc().respond(endpoint, "alias.list", r#"{"ok":true,"aliases":[]}"#);
    t.rpc().respond(endpoint, "device.list", r#"{"ok":true,"devices":[]}"#);
    t.rpc().revive_after_spawn(endpoint, counter, 1234);
    // 回退時新啟動的 daemon 接受交接並結束。
    t.rpc().respond(endpoint, "daemon.handoff_stop", r#"{"ok":true,"stopping":true,"handoff_token":"0123456789abcdef0123456789abcdef"}"#);
    t.rpc().stop_after_send(endpoint, "daemon.handoff_stop");
    t
}

#[test]
fn first_install_on_a_selected_port_accepts_released_sessions_recorded_in_state_json() {
    let t = fresh_install_on_selected_port(r#"{"ok":true,"sessions":[{"com":"COM3","state":"RELEASED"}]}"#);
    let (rc, out, err) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 0, "stdout={out} stderr={err}");
    assert!(err.contains("selected port 48716"), "必須告知改用的埠：{err}");
    let config = String::from_utf8(t.config_bytes()).unwrap();
    assert!(config.contains("48716"), "自動選用的埠必須寫入 socket_path：{config}");
}

#[test]
fn first_install_on_a_selected_port_reverts_when_a_released_session_is_not_listed_by_the_new_daemon() {
    let t = fresh_install_on_selected_port(r#"{"ok":true,"sessions":[]}"#);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INVALID_RESPONSE", "update_start_and_verify", "state_incompatible")
    );
    assert!(s(&j, "message").contains("COM3"), "訊息必須點名遺失的 session：{j:?}");
    assert_eq!(j["install"]["reverted"], true, "{j:?}");
    assert_eq!(j["install"]["revert_pending"], false, "{j:?}");
    assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none(), "首次安裝驗證失敗必須回退");
}

#[test]
fn rollback_refuses_when_previous_version_directory_disappears_after_manifest_read() {
    // Previous 與 Current 的 manifest 皆可讀且 schema 相容，但在讀完 Previous manifest 後版本目錄被移走：
    // 後續 `is_dir(&target_dir)` 必須攔截並回報 Previous 版本目錄不存在，不得啟動交易或改動 current。
    let probe = rb();
    let prev_dir = probe.root().versions.join("0.4.0");
    let t = probe.with_fs_after_read_suffix("versions/0.4.0/release-manifest.json", move || {
        std::fs::remove_dir_all(&prev_dir).expect("移除 Previous 版本目錄失敗");
    });
    let current_before = std::fs::read(&t.root().current_file).unwrap();
    let (rc, j, _) = run_json(&t, &["setup", "--rollback"]);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INVALID_ARGS", "rollback_verify", "rollback_unavailable")
    );
    assert_eq!(s(&j, "message"), "沒有可回滾的 Previous 版本（Previous 版本目錄不存在）");
    assert!(acts(&t).is_empty(), "不得動監管項");
    assert_eq!(std::fs::read(&t.root().current_file).unwrap(), current_before, "current 不得被改");
    assert!(t.journal_json().is_none(), "驗證階段拒絕不得留下 journal");
}

#[test]
fn windows_install_refuses_non_loopback_unix_socket_and_unavailable_explicit_port() {
    // 沒有執行中的 daemon、目標模式為 WindowsTask 但 target_endpoint 為 Unix socket：
    // safety_check 以 AF_UNIX 確認無 daemon 後，Windows 埠選用邏輯必須以 invalid_loopback_endpoint 拒絕。
    let t = TestEnv::posix()
        .with_install_root()
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("on-demand", false, false)
        .with_process();
    let bundle = t.bundle_dir();
    let report = t.with_cli_ctx(|ctx| {
        sw_cli::rollback::run_update(ctx, &bundle, &sw_pal::traits::SupervisionMode::WindowsTask, false, false)
    });
    assert!(!report.ok, "{report:?}");
    assert_eq!(
        (report.error_code, report.phase, report.reason.as_deref(), report.message.as_deref()),
        (
            Some("INVALID_ARGS"),
            Some("update_safety_check"),
            Some("invalid_loopback_endpoint"),
            Some("Windows setup 需要本機 loopback TCP socket_path"),
        )
    );
    assert!(t.journal_json().is_none(), "拒絕後 journal 必須清除");
    assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none());

    // 明確指定 TCP 埠但該埠無法 bind：須以 explicit_port_unavailable 拒絕，不得自動換埠。
    let mock_listen = std::sync::Arc::new(MockRpcListenerFactory::with_filter(|port| port != 48799));
    let t = TestEnv::windows()
        .with_install_root()
        .with_bundle(CURRENT_VERSION)
        .with_config("supervision_mode: on-demand\nsocket_path: tcp://127.0.0.1:48799\n")
        .with_supervisor_state("on-demand", false, false)
        .with_process()
        .with_rpc_listen(mock_listen);
    let (rc, j, _) = run_json(&t, &["setup", "--on-demand"]);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INVALID_ARGS", "update_safety_check", "explicit_port_unavailable")
    );
    assert!(s(&j, "message").contains("netsh int ipv4"), "{j:?}");
    assert!(t.journal_json().is_none(), "拒絕後 journal 必須清除");
    assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none());
}
