//! 0.5.3 覆蓋補測（sw-cli 一）：中斷後的 `recover_journal` 還原路徑與各失敗點。
//!
//! 先以中斷注入留下真實 journal，再製造單一失敗條件（備份被改、current 被改、config 被改、監管註冊失敗…），
//! 斷言復原報告的 `ok`／`reason`／`message`、journal 是否保留、current 指標與復原期間的新增服務動作。

mod support;

use support::*;
use sw_pal::service_ctl::ServiceResult;
use sw_proto::pyjson::{dumps_dict, PyDict, PyValue, DISK_STABLE};

fn health(version: &str) -> String {
    format!(r#"{{"ok":true,"pid":5252,"version":"{version}","wal":{{"healthy":true}}}}"#)
}

fn crashed_at(point: &str) -> TestEnv {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch_seq("health.status", &[health("0.4.0").as_str()])
        .with_crash_at(point);
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137, "中斷注入必須留下交易 journal");
    t
}

const POST_SWITCH: &str = "entries_switching:after_first_rename";
const PRE_SWITCH: &str = "stop_supervisor:before_effect";

fn acts(t: &TestEnv) -> Vec<String> {
    t.service().actions().into_iter().map(|a| a.1).collect()
}

fn current_version(t: &TestEnv) -> String {
    sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version
}

fn journal_step(t: &TestEnv) -> Option<String> {
    t.journal_json().map(|j| j["step"].as_str().unwrap().to_string())
}

fn edit_journal(t: &TestEnv, f: impl FnOnce(&mut PyDict)) {
    let path = t.install_root().join("install-journal.json");
    let PyValue::Dict(mut d) = sw_proto::pyjson::loads(&std::fs::read_to_string(&path).unwrap()).unwrap() else {
        panic!("journal 不是物件")
    };
    f(&mut d);
    std::fs::write(path, dumps_dict(&d, &DISK_STABLE)).unwrap();
}

#[test]
fn recover_post_switch_with_tampered_backup_refuses_and_keeps_everything() {
    let t = crashed_at(POST_SWITCH);
    let backup = t.backup_dir_of(&t.journal_json().unwrap());
    std::fs::write(backup.join("config.yaml"), b"tampered").unwrap();
    let before = acts(&t);
    let report = t.recover().unwrap();
    assert!(!report.ok);
    assert_eq!((report.error_code, report.reason.as_deref()), (Some("INTERNAL_ERROR"), Some("backup_incomplete")));
    assert!(report.message.unwrap().starts_with("備份檔案雜湊不符："));
    assert!(report.journal_kept);
    assert_eq!(journal_step(&t).as_deref(), Some("entries_switching"));
    assert_eq!(acts(&t), before, "備份不可信就不得動監管項");
    assert_eq!(current_version(&t), "0.4.0");
}

#[test]
fn recover_pre_switch_with_changed_current_and_no_backup_refuses() {
    let t = crashed_at(PRE_SWITCH);
    t.write_file(&t.root().current_file, br#"{"bundle_version":"9.9.9","dir":"versions/9.9.9"}"#);
    let before = acts(&t);
    let report = t.recover().unwrap();
    assert!(!report.ok);
    assert_eq!(report.reason.as_deref(), Some("backup_incomplete"));
    assert_eq!(
        report.message.as_deref(),
        Some("尚未切換的 journal 卻發現安裝入口、current 或 config 已變更；沒有完整備份可供還原")
    );
    assert_eq!(report.from_step, "stop_supervisor");
    assert_eq!(acts(&t), before);
    assert_eq!(journal_step(&t).as_deref(), Some("stop_supervisor"));
    assert_eq!(current_version(&t), "9.9.9", "不明來源的 current 不得被改寫");
}

#[test]
fn recover_refuses_when_daemon_presence_cannot_be_determined() {
    let t = crashed_at(PRE_SWITCH);
    t.procs().fail();
    t.rpc().refuse_with(TestEnv::win_endpoint(), sw_pal::PalErrorKind::ConnectionRefused);
    let before = acts(&t);
    let report = t.recover().unwrap();
    assert!(!report.ok);
    assert_eq!((report.error_code, report.reason.as_deref()), (Some("DEVICE_STILL_HELD"), Some("daemon_presence_unknown")));
    assert!(report.message.unwrap().contains("無法確認 daemon 行程是否存在"));
    assert_eq!(acts(&t), before, "狀態未知時不得切換或啟動任何版本");
    assert_eq!(journal_step(&t).as_deref(), Some("stop_supervisor"));
}

#[test]
fn recover_pre_switch_releases_hold_restores_supervisor_and_clears_journal() {
    let t = crashed_at(PRE_SWITCH);
    let before = acts(&t);
    let report = t.recover().unwrap();
    assert!(report.ok, "{report:?}");
    assert_eq!(report.from_step, "stop_supervisor");
    assert!(!report.backup_used, "尚未切換不需要備份");
    assert!(!report.journal_kept);
    assert_eq!(report.restored["supervisor"]["mode"], "windows-task");
    assert_eq!(report.restored["daemon_version"], "0.4.0");
    assert_eq!(acts(&t)[before.len()..], ["release_autostart:true"]);
    assert!(t.journal_json().is_none());
    assert!(!t.install_root().join("install-journal.snapshot").exists(), "快照必須一併清除");
    assert_eq!(current_version(&t), "0.4.0");
}

#[test]
fn recover_refuses_when_config_snapshot_permissions_disagree_with_journal() {
    let t = crashed_at(PRE_SWITCH);
    let snap_config = t.install_root().join("install-journal.snapshot").join("config.yaml");
    let mismatched = match sw_pal::fs_ops::file_metadata_fingerprint(&snap_config, false).unwrap() {
        Some(actual) => {
            let new_mode = if actual.contains("mode=0600;") { "0644" } else { "0600" };
            let field = |name: &str| {
                actual
                    .split(';')
                    .find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
                    .expect("POSIX snapshot metadata 應含 uid/gid/mtime")
            };
            format!("uid={};gid={};mode={new_mode};mtime={}", field("uid"), field("gid"), field("mtime"))
        }
        None => "uid=0;gid=0;mode=0600;mtime=1".to_string(),
    };
    edit_journal(&t, |d| {
        if let Some(PyValue::Dict(o)) = d.0.get_mut("original") {
            o.insert("config_original_metadata", PyValue::Str(mismatched));
        }
    });
    let before = acts(&t);
    let report = t.recover().unwrap();
    assert!(!report.ok);
    assert_eq!(report.reason.as_deref(), Some("snapshot_mismatch"));
    assert_eq!(report.message.as_deref(), Some("原始 config snapshot owner/group/mode 與 journal 不一致"));
    assert_eq!(acts(&t), before);
    assert_eq!(journal_step(&t).as_deref(), Some("stop_supervisor"));
}

#[test]
fn recover_reports_restore_failed_when_a_file_cannot_be_replaced() {
    let t = crashed_at(POST_SWITCH).with_fs_fault_replace_suffix(".restore.tmp");
    let report = t.recover().unwrap();
    assert!(!report.ok);
    assert_eq!(report.reason.as_deref(), Some("restore_failed"));
    assert!(report.message.unwrap().contains("fake replace fault"));
    assert!(report.journal_kept);
    assert_eq!(journal_step(&t).as_deref(), Some("entries_switching"), "還原失敗必須保留 journal 供重試");
}

#[test]
fn recover_reports_failed_task_reregistration_and_keeps_journal() {
    let t = crashed_at(POST_SWITCH);
    let backup = t.backup_dir_of(&t.journal_json().unwrap());
    let held = backup.join("registered.task.held.xml");
    let t = t.with_command(
        &["schtasks", "/Create", "/XML", &held.to_string_lossy(), "/TN", "serialwrap", "/F"],
        1,
        "",
        "denied",
    );
    let report = t.recover().unwrap();
    assert!(!report.ok);
    assert_eq!(report.reason.as_deref(), Some("restore_verify_failed"));
    assert!(report.message.unwrap().contains("還原 Windows 工作註冊失敗（rc=1）：denied"));
    assert!(report.journal_kept);
    assert_eq!(journal_step(&t).as_deref(), Some("entries_switching"));
}

#[test]
fn recover_post_switch_fails_when_config_is_unreadable_during_recovery() {
    let t = crashed_at(POST_SWITCH).with_config_rewritten_on_nth_read(3, b"supervision_mode: [unclosed\n");
    let before = acts(&t);
    let report = t.recover().unwrap();
    assert!(!report.ok);
    assert_eq!(report.reason.as_deref(), Some("config_read_failed"));
    assert!(report.message.unwrap().contains("YamlError"));
    assert_eq!(acts(&t), before);
    assert_eq!(journal_step(&t).as_deref(), Some("entries_switching"));
}

#[test]
fn recover_refuses_to_start_daemon_when_config_changed_right_before_start() {
    // 還原完成、即將啟動舊 daemon 的前一刻 config 被別人改了：不得啟動，journal 保留。
    let mut t = crashed_at(POST_SWITCH).with_config_changed_at("restore_config:before_start", b"supervision_mode: on-demand\n# changed\n");
    t.clear_crash();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    let j = json(&out);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!(j["recovered_journal"]["ok"], false);
    assert_eq!(j["recovered_journal"]["reason"], "restore_verify_failed");
    assert!(
        s(dict(&j, "recovered_journal"), "message").starts_with("啟動前 config 內容與 journal 不一致："),
        "{j:?}"
    );
    assert!(t.process().spawns().is_empty(), "config 不一致時不得啟動 daemon");
    assert_eq!(journal_step(&t).as_deref(), Some("entries_switching"));
}

#[test]
fn recover_restores_install_where_config_never_existed() {
    // 原始安裝沒有 config.yaml：復原後仍不得出現 config，journal 清除。
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch_seq("health.status", &[health("0.4.0").as_str()])
        .with_crash_at(PRE_SWITCH);
    let _ = std::fs::remove_file(t.config_path());
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    let journal = t.journal_json().expect("必須有 journal");
    assert_eq!(journal["original"]["config_existed"], false);
    let report = t.recover().unwrap();
    assert!(report.ok, "{report:?}");
    assert!(!t.config_path().exists(), "原本沒有的 config 不得被建出來");
    assert!(t.journal_json().is_none());
}

// ---- 復原時舊實例仍在：停止失敗的各種回報 ---------------------------------------------------------

/// 切換後中斷、而 endpoint 上又出現一個永遠不結束的實例（pid 7000）。
fn crashed_with_stubborn_instance() -> TestEnv {
    let t = crashed_at(POST_SWITCH);
    let ep = TestEnv::win_endpoint();
    t.rpc().revive_endpoint(ep);
    t.rpc().respond(ep, "health.ping", r#"{"ok":true,"pid":7000,"version":"0.4.0"}"#);
    t.rpc().respond(ep, "health.status", r#"{"ok":true,"pid":7000,"version":"0.4.0","wal":{"healthy":true}}"#);
    t.rpc().respond(ep, "daemon.handoff_stop", r#"{"ok":true,"stopping":true,"handoff_token":"0123456789abcdef0123456789abcdef"}"#);
    t.procs().add_instance(sw_pal::proc_scan::DaemonProc {
        pid: 7000,
        socket: Some(ep.to_string()),
        tree: vec![sw_pal::proc_scan::ProcIdentity { pid: 7000, start_ticks: Some(7000) }],
    });
    t.procs().alive_while(7000, std::sync::Arc::new(|| true));
    t
}

#[test]
fn recover_reports_handoff_timeout_when_instance_never_exits() {
    let t = crashed_with_stubborn_instance();
    let report = t.recover().unwrap();
    assert!(!report.ok, "{report:?}");
    assert_eq!(
        (report.error_code, report.reason.as_deref(), report.message.as_deref()),
        (Some("TIMEOUT"), Some("handoff_timeout"), Some("daemon 交接逾時；保留 journal 待確認"))
    );
    assert!(report.journal_kept);
    assert_eq!(journal_step(&t).as_deref(), Some("entries_switching"));
    assert_eq!(current_version(&t), "0.4.0", "停不下來就不得繼續還原");
}

#[test]
fn recover_reports_failed_hard_stop_as_unverified_hold() {
    let t = crashed_with_stubborn_instance();
    // 復原重用中斷前的 hold，所以第一個需要服務回應的動作就是 hard_stop。
    t.service().respond(ServiceResult { ok: false, mode: "windows-task".into(), action: "hard_stop".into(), rc: Some(1), stdout: None, stderr: None, error_code: Some("INTERNAL_ERROR"), hint: Some("cannot end task".into()), phase: None });
    let report = t.recover().unwrap();
    assert!(!report.ok, "{report:?}");
    assert_eq!((report.error_code, report.reason.as_deref()), (Some("INTERNAL_ERROR"), Some("autostart_hold_unverified")));
    assert_eq!(report.message.as_deref(), Some("cannot end task"));
    assert!(acts(&t).iter().any(|a| a == "hard_stop"), "必須真的嘗試過 hard_stop：{:?}", acts(&t));
    assert!(report.journal_kept);
    assert_eq!(journal_step(&t).as_deref(), Some("entries_switching"));
}

// ---- 尚未切換的復原：撤銷 hold／驗證還原結果失敗 --------------------------------------------------

#[test]
fn recover_pre_switch_keeps_journal_when_the_autostart_hold_cannot_be_released() {
    let t = crashed_at(PRE_SWITCH);
    t.service().respond(ServiceResult {
        ok: false, mode: "windows-task".into(), action: "release_autostart".into(), rc: Some(1), stdout: None, stderr: None,
        error_code: Some("INTERNAL_ERROR"), hint: Some("cannot release".into()), phase: None,
    });
    let before = acts(&t);
    let report = t.recover().unwrap();
    assert!(!report.ok);
    assert_eq!((report.error_code, report.reason.as_deref()), (Some("INTERNAL_ERROR"), Some("autostart_release_failed")));
    assert_eq!(report.message.as_deref(), Some("cannot release"));
    assert_eq!(acts(&t)[before.len()..], ["release_autostart:true"]);
    assert!(report.journal_kept);
    assert_eq!(journal_step(&t).as_deref(), Some("stop_supervisor"));
}

#[test]
fn recover_pre_switch_reports_verification_failure_when_the_original_daemon_is_unhealthy() {
    let t = crashed_at(PRE_SWITCH);
    t.rpc().respond(TestEnv::win_endpoint(), "health.status", r#"{"ok":false,"error_code":"INTERNAL_ERROR"}"#);
    let report = t.recover().unwrap();
    assert!(!report.ok, "{report:?}");
    assert_eq!((report.error_code, report.reason.as_deref()), (Some("INTERNAL_ERROR"), Some("restore_verify_failed")));
    assert!(report.journal_kept);
    assert_eq!(journal_step(&t).as_deref(), Some("stop_supervisor"));
}

#[test]
fn recover_refuses_when_the_transaction_config_cannot_be_read() {
    let t = crashed_at(PRE_SWITCH).with_fs_fault_read_suffix("config.yaml");
    let before = acts(&t);
    let report = t.recover().unwrap();
    assert!(!report.ok);
    assert_eq!(report.reason.as_deref(), Some("config_ownership_unknown"));
    assert!(report.message.as_deref().unwrap_or("").starts_with("無法確認交易 config："), "{report:?}");
    assert_eq!(acts(&t), before, "讀不到 config 就不得動任何東西");
    assert_eq!(journal_step(&t).as_deref(), Some("stop_supervisor"));
}

#[test]
fn recover_reports_config_that_changed_after_the_registration_was_restored() {
    // 還原監管註冊之後、驗證之前 config 被改：還原結果與原始 SHA-256 不一致。
    let mut t = crashed_at(POST_SWITCH).with_config_changed_at(
        "restore_supervisor_and_daemon:after_registration",
        b"supervision_mode: on-demand\n# changed during restore\n",
    );
    t.clear_crash();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    let j = json(&out);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!(j["recovered_journal"]["ok"], false);
    assert_eq!(j["recovered_journal"]["reason"], "restore_verify_failed");
    assert_eq!(s(dict(&j, "recovered_journal"), "message"), "還原後的 config.yaml 與原始 SHA-256 不一致");
    assert_eq!(journal_step(&t).as_deref(), Some("entries_switching"), "必須保留 journal");
}

#[test]
fn recover_reports_config_that_disappeared_after_the_registration_was_restored() {
    let probe = crashed_at(POST_SWITCH);
    let config = probe.config_path();
    let mut t = probe.with_hook_at("restore_supervisor_and_daemon:after_registration", move || {
        let _ = std::fs::remove_file(&config);
    });
    t.clear_crash();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    let j = json(&out);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!(j["recovered_journal"]["reason"], "restore_verify_failed");
    assert_eq!(s(dict(&j, "recovered_journal"), "message"), "原始安裝的 config.yaml 在回復後遺失");
    assert_eq!(journal_step(&t).as_deref(), Some("entries_switching"));
}

#[test]
fn recover_reports_config_that_appeared_although_the_original_install_had_none() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch_seq("health.status", &[health("0.4.0").as_str()])
        .with_crash_at(POST_SWITCH);
    let _ = std::fs::remove_file(t.config_path());
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    let config = t.config_path();
    let mut t = t.with_hook_at("restore_supervisor_and_daemon:after_registration", move || {
        std::fs::write(&config, b"supervision_mode: on-demand\n").unwrap();
    });
    t.clear_crash();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    let j = json(&out);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!(j["recovered_journal"]["reason"], "restore_verify_failed");
    assert_eq!(s(dict(&j, "recovered_journal"), "message"), "原始安裝沒有 config.yaml，但回復後檔案仍存在");
    assert_eq!(journal_step(&t).as_deref(), Some("entries_switching"));
}

// ---- 舊格式 journal 與帶 previous 的 current -------------------------------------------------------

fn crashed_without_config_at(point: &str) -> TestEnv {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch_seq("health.status", &[health("0.4.0").as_str()])
        .with_crash_at(point);
    let _ = std::fs::remove_file(t.config_path());
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    t
}

#[test]
fn legacy_journal_of_an_install_without_config_recovers_without_creating_one() {
    // 舊格式沒有 config_written_existed：原始沒有 config 且沒有寫入後的雜湊／權限，視為「寫入後仍不存在」。
    let t = crashed_without_config_at(PRE_SWITCH);
    edit_journal(&t, |d| {
        if let Some(PyValue::Dict(original)) = d.0.get_mut("original") {
            original.0.shift_remove("config_written_existed");
        }
    });
    let report = t.recover().unwrap();
    assert!(report.ok, "{report:?}");
    assert!(!t.config_path().exists(), "原本沒有的 config 不得被建出來");
    assert!(t.journal_json().is_none());
}

#[test]
fn legacy_journal_with_an_unrecorded_written_config_state_is_refused() {
    // 有原始 config 卻沒有「寫入後」的任何紀錄：無法確認 config 的擁有者，保留 journal。
    let t = crashed_at(PRE_SWITCH);
    edit_journal(&t, |d| {
        if let Some(PyValue::Dict(original)) = d.0.get_mut("original") {
            original.0.shift_remove("config_written_existed");
            original.0.shift_remove("config_written_sha256");
            original.0.shift_remove("config_written_metadata");
        }
    });
    let before = acts(&t);
    let report = t.recover().unwrap();
    assert!(!report.ok);
    assert_eq!(report.reason.as_deref(), Some("config_ownership_unknown"));
    assert!(report.message.as_deref().unwrap_or("").contains("journal 未記錄"), "{report:?}");
    assert_eq!(acts(&t), before);
    assert_eq!(journal_step(&t).as_deref(), Some("stop_supervisor"));
}

#[test]
fn recovery_keeps_the_previous_release_pointer_of_the_original_install() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.3.0")
        .with_installed("0.4.0")
        .with_current("0.4.0", Some("0.3.0"))
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch_seq("health.status", &[health("0.4.0").as_str()])
        .with_crash_at(POST_SWITCH);
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    let original = std::fs::read(t.root().current_file).unwrap();
    let journal = t.journal_json().unwrap();
    assert_eq!(journal["original"]["current"]["previous"]["bundle_version"], "0.3.0", "journal 必須記下原本的 previous");
    let report = t.recover().unwrap();
    assert!(report.ok, "{report:?}");
    assert_eq!(std::fs::read(t.root().current_file).unwrap(), original, "current-release.json（含 previous）必須逐位元組回到原值");
}

#[test]
fn recover_pre_switch_reports_unreadable_install_state_as_incomplete_snapshot() {
    let t = crashed_at(PRE_SWITCH);
    t.write_file(&t.root().current_file, b"{x");
    let before = acts(&t);
    let report = t.recover().unwrap();
    assert!(!report.ok);
    assert_eq!(report.reason.as_deref(), Some("snapshot_incomplete"));
    assert!(report.message.as_deref().unwrap_or("").contains("current-release.json"), "{report:?}");
    assert_eq!(acts(&t), before);
    assert_eq!(journal_step(&t).as_deref(), Some("stop_supervisor"));
}

#[test]
fn recover_post_switch_fails_when_config_becomes_unreadable_right_after_the_ownership_check() {
    let t = crashed_at(POST_SWITCH).with_config_rewritten_on_nth_read(2, b"supervision_mode: [unclosed\n");
    let before = acts(&t);
    let report = t.recover().unwrap();
    assert!(!report.ok);
    assert_eq!(report.reason.as_deref(), Some("config_read_failed"));
    assert!(report.message.as_deref().unwrap_or("").contains("YamlError"), "{report:?}");
    assert_eq!(acts(&t), before);
}

#[test]
fn recover_reports_journal_cleanup_failure_after_a_successful_restore() {
    // 還原本身成功，但最後移除 journal 失敗：必須回報，不得宣稱已清乾淨。
    let probe = crashed_at(POST_SWITCH);
    let journal = probe.install_root().join("install-journal.json");
    let mut t = probe.with_hook_at("restore_supervisor_and_daemon:after_registration", move || {
        let _ = std::fs::remove_file(&journal);
        std::fs::create_dir_all(journal.join("keep")).unwrap();
    });
    t.clear_crash();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    let j = json(&out);
    assert_eq!(rc, 2, "{j:?}");
    assert_eq!(j["recovered_journal"]["reason"], "journal_cleanup_failed");
    assert_eq!(j["recovered_journal"]["ok"], false);
    assert_eq!(current_version(&t), "0.4.0", "還原已完成");
}

#[test]
fn recover_restores_symlink_entries_of_a_posix_install() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch_seq("health.status", &[health("0.4.0").as_str()])
        .with_virtual_symlinks()
        .with_crash_at(POST_SWITCH);
    let root = t.root();
    // 穩定入口改成指向 0.4.0 版本檔的虛擬 symlink（跨平台驗 POSIX 佈局回復，不依賴 Windows symlink 權限）。
    for name in &root.entry_names {
        let entry = root.bin.join(name);
        let _ = std::fs::remove_file(&entry);
        t.fs_symlink_file(&entry, &root.versions.join("0.4.0").join("bin").join(name));
    }
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    // 中斷時入口已有一個被切到新版：確認真的被動過，才有「還原」可言。
    let moved = root.entry_names.iter().any(|name| {
        t.fs_read_link(&root.bin.join(name))
            .map(|target| target != root.versions.join("0.4.0").join("bin").join(name))
            .unwrap_or(true)
    });
    assert!(moved, "中斷注入點應發生在入口切換之後");
    let report = t.recover().unwrap();
    assert!(report.ok, "{report:?}");
    for name in &root.entry_names {
        assert_eq!(
            t.fs_read_link(&root.bin.join(name)).unwrap(),
            root.versions.join("0.4.0").join("bin").join(name),
            "{name} 必須還原成指向 0.4.0 的 symlink"
        );
        assert!(t.fs_read_link(&root.bin.join(format!("{name}.restore.tmp"))).is_none(), "不得殘留暫存連結");
    }
}

#[test]
fn recover_pre_switch_refuses_when_original_config_existed_but_transaction_removed_it() {
    // pre-switch journal 保留原 config 雜湊與快照，但記錄交易寫入後不存在且磁碟 config 已被刪除：
    // verify_transaction_config 通過（written 狀態相符），original_install_state_matches 比對 original 狀態走 `_ => Ok(false)`，
    // 因為沒有備份而回報 backup_incomplete 並保留 journal。
    let t = crashed_at(PRE_SWITCH);
    std::fs::remove_file(t.config_path()).unwrap();
    edit_journal(&t, |d| {
        if let Some(PyValue::Dict(original)) = d.0.get_mut("original") {
            original.insert("config_written_existed", PyValue::Bool(false));
            original.0.shift_remove("config_written_sha256");
            original.0.shift_remove("config_written_metadata");
        }
    });
    let before = acts(&t);
    let report = t.recover().unwrap();
    assert!(!report.ok, "{report:?}");
    assert_eq!((report.error_code, report.reason.as_deref()), (Some("INTERNAL_ERROR"), Some("backup_incomplete")));
    assert_eq!(
        report.message.as_deref(),
        Some("尚未切換的 journal 卻發現安裝入口、current 或 config 已變更；沒有完整備份可供還原")
    );
    assert!(report.journal_kept);
    assert!(!t.config_path().exists(), "沒有備份時不得自行寫出 config");
    assert_eq!(acts(&t), before, "不得動監管項");
    assert_eq!(journal_step(&t).as_deref(), Some("stop_supervisor"));
}
