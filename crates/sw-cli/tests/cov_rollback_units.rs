//! 0.5.3 覆蓋補測（sw-cli 一）：`rollback` 公開函式（`safety_check`、`backup_state`、`restore_backup`、
//! `stop_for_revert`、`run_install`／`run_update`／`run_rollback`）的直接測試。
//! 以 `TestEnv::with_cli_ctx` 取得與 CLI 相同的平台與環境，替身 RPC／服務／檔案系統照腳本回應。

mod support;

use std::path::{Path, PathBuf};

use support::*;
use sw_cli::rollback::{BackupSet, SupervisorSnapshot};
use sw_pal::PalErrorKind;
use sw_proto::pyjson::{PyDict, PyValue};

fn ping_then(t: TestEnv, method: &str, line: &str) -> TestEnv {
    t.with_rpc_ok(TestEnv::win_endpoint(), "health.ping", r#"{"ok":true}"#)
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", r#"{"ok":true,"flashing":false}"#)
        .with_rpc_ok(TestEnv::win_endpoint(), method, line)
}

fn check(t: &TestEnv) -> Result<Option<sw_cli::rollback::DaemonSnapshot>, (&'static str, PyDict)> {
    t.with_cli_ctx(|ctx| sw_cli::rollback::safety_check(ctx, TestEnv::win_endpoint()))
}

fn sessions(items: &str) -> String {
    format!(r#"{{"ok":true,"sessions":[{items}]}}"#)
}

const HUGE: &str = "99999999999999999999999999999999999999999";

fn win() -> TestEnv {
    TestEnv::windows().with_install_root().with_installed("0.4.0").with_current("0.4.0", None)
}

// ---- safety_check ---------------------------------------------------------------------

#[test]
fn safety_check_lists_flashing_session_with_its_reason() {
    // 狀態為 FLASHING、命令數是超出 64 位元的整數：仍以狀態判定忙碌，並給出等待燒錄完成的建議。
    let item = format!(
        r#"{{"com":"COM3","state":"FLASHING","foreground_busy":false,"outstanding_commands":{HUGE},"interactive_session_id":null,"recovering":false}}"#
    );
    let t = ping_then(win(), "session.list", &sessions(&item));
    let (code, detail) = check(&t).unwrap_err();
    assert_eq!(code, "SESSION_BUSY");
    let busy = detail.get("busy").and_then(|v| v.as_array().cloned()).unwrap();
    assert_eq!(busy.len(), 1);
    assert_eq!(busy[0]["com"], "COM3");
    let reasons = busy[0]["reasons"].as_array().unwrap();
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert_eq!(reasons[0]["reason"], "session_flashing");
    assert_eq!(reasons[0]["suggestion"], "等待韌體燒錄完成，再重新執行升級。");
}

#[test]
fn safety_check_marks_unreadable_sibling_of_a_busy_session_as_unknown() {
    // 已有明確忙碌的 session 時，格式壞掉的另一筆不丟錯，而是標成 session_state_unavailable 一併列出。
    let busy = r#"{"com":"COM0","state":"READY","foreground_busy":true,"outstanding_commands":1,"interactive_session_id":null,"recovering":false}"#;
    let t = ping_then(win(), "session.list", &sessions(&format!(r#"{busy},"not-an-object""#)));
    let (code, detail) = check(&t).unwrap_err();
    assert_eq!(code, "SESSION_BUSY");
    let list = detail.get("busy").and_then(|v| v.as_array().cloned()).unwrap();
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(list[0]["com"], "COM0");
    assert_eq!(list[0]["reasons"][0]["reason"], "command_in_flight");
    assert_eq!(list[1]["session"], "not-an-object");
    assert_eq!(list[1]["busy_state"], "unknown");
    assert_eq!(list[1]["reasons"][0]["reason"], "session_state_unavailable");
}

#[test]
fn safety_check_marks_session_with_unreadable_counters_as_unknown_next_to_a_busy_one() {
    let busy = r#"{"com":"COM0","state":"READY","foreground_busy":true,"outstanding_commands":1,"interactive_session_id":null,"recovering":false}"#;
    let odd = format!(
        r#"{{"com":"COM1","state":"READY","foreground_busy":false,"outstanding_commands":"3","interactive_session_id":null,"recovering":false}}"#
    );
    let t = ping_then(win(), "session.list", &sessions(&format!("{busy},{odd}")));
    let (code, detail) = check(&t).unwrap_err();
    assert_eq!(code, "SESSION_BUSY");
    let list = detail.get("busy").and_then(|v| v.as_array().cloned()).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[1]["com"], "COM1");
    assert_eq!(list[1]["busy_state"], "unknown", "字串型別的命令數不得被當成 0：{list:?}");
}

#[test]
fn safety_check_rejects_unreadable_counters_when_nothing_else_is_busy() {
    for counter in [format!("\"3\""), HUGE.to_string()] {
        let item = format!(
            r#"{{"com":"COM1","state":"READY","foreground_busy":false,"outstanding_commands":{counter},"interactive_session_id":null,"recovering":false}}"#
        );
        let t = ping_then(win(), "session.list", &sessions(&item));
        let (code, detail) = check(&t).unwrap_err();
        assert_eq!(code, "INVALID_RESPONSE", "{counter}");
        assert_eq!(detail.get("probe"), Some(&PyValue::Str("session.list".into())));
        assert_eq!(detail.get("reason"), Some(&PyValue::Str("malformed_response".into())));
    }
}

#[test]
fn safety_check_returns_snapshot_with_attached_paths_for_idle_daemon() {
    let item = r#"{"com":"COM0","state":"READY","attached_real_path":"COM20","foreground_busy":false,"outstanding_commands":0,"interactive_session_id":null,"recovering":false}"#;
    let t = ping_then(win().with_idle_daemon(TestEnv::win_endpoint(), 4242), "session.list", &sessions(item));
    let snapshot = check(&t).unwrap().expect("閒置 daemon 必須回傳快照");
    assert_eq!(snapshot.attached_paths, vec![PathBuf::from("COM20")]);
    assert_eq!(snapshot.sessions.len(), 1);
    assert_eq!(snapshot.id.pid, Some(4242));
}

#[test]
fn safety_check_connect_timeout_on_non_loopback_endpoint_refuses_as_unknown_health() {
    // unix socket 的連線逾時：無法以 singleton lock 探測，維持 fail-closed 並指明 probe 與 reason。
    let t = TestEnv::posix().with_install_root();
    let socket = t.default_socket();
    let t = t.with_rpc_refused_kind(&socket, PalErrorKind::TimedOut);
    let (code, detail) = t.with_cli_ctx(|ctx| sw_cli::rollback::safety_check(ctx, &socket)).unwrap_err();
    assert_eq!(code, "TIMEOUT");
    assert_eq!(detail.get("probe"), Some(&PyValue::Str("health.ping".into())));
    assert_eq!(detail.get("health"), Some(&PyValue::Str("unknown".into())));
    assert_eq!(detail.get("reason"), Some(&PyValue::Str("rpc_timeout".into())));
}

#[test]
fn safety_check_connect_timeout_with_undeterminable_singleton_lock_refuses() {
    // loopback TCP 逾時、沒有已知 daemon 行程，且 singleton lock 探測本身失敗：拒絕而不是當成沒有 daemon。
    let t = TestEnv::posix().with_install_root();
    let endpoint = "tcp://127.0.0.1:48700";
    let t = t.with_rpc_refused_kind(endpoint, PalErrorKind::TimedOut);
    let (code, detail) = t.with_cli_ctx(|ctx| sw_cli::rollback::safety_check(ctx, endpoint)).unwrap_err();
    assert_eq!(code, "TIMEOUT");
    assert_eq!(detail.get("reason"), Some(&PyValue::Str("rpc_timeout".into())));
}

// ---- backup_state / restore_backup ----------------------------------------------------

fn sup(mode: SupervisionMode, enabled: Option<bool>, running: bool, endpoint: &str) -> SupervisorSnapshot {
    SupervisorSnapshot { mode, endpoint: endpoint.to_string(), enabled, running, registration: None }
}

fn manifest_files(dir: &Path) -> Vec<(String, String)> {
    let text = std::fs::read_to_string(dir.join("manifest.json")).unwrap();
    let PyValue::Dict(manifest) = sw_proto::pyjson::loads(&text).unwrap() else { panic!("manifest 必須為物件") };
    let Some(PyValue::List(files)) = manifest.get("files") else { panic!("manifest 缺 files") };
    files
        .iter()
        .map(|f| (s(f, "relative").to_string(), s(f, "sha256").to_string()))
        .collect()
}

#[test]
fn backup_state_replaces_stale_partial_and_records_real_hashes() {
    let t = win().with_config("supervision_mode: on-demand\n");
    let root = t.root();
    let dir = root.backups.join("run-a");
    let partial = PathBuf::from(format!("{}.partial", dir.display()));
    std::fs::create_dir_all(&partial).unwrap();
    std::fs::write(partial.join("stale.txt"), b"leftover").unwrap();
    let set = t
        .with_cli_ctx(|ctx| {
            sw_cli::rollback::backup_state(ctx, &root, &dir, sup(SupervisionMode::OnDemand, None, false, "ep"))
        })
        .unwrap();
    assert_eq!(set.dir, dir);
    assert!(!partial.exists(), "完成後不得留下 .partial");
    assert!(!dir.join("stale.txt").exists(), "舊的半成品不得混進新備份");
    let files = manifest_files(&dir);
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    for expected in ["config.yaml", "entries.json", "registration.json"] {
        assert!(names.contains(&expected), "{expected} 必須入列：{names:?}");
    }
    assert!(!names.contains(&"registered.task.xml"), "on-demand 沒有工作註冊：{names:?}");
    for (relative, sha) in files {
        assert_eq!(sha, sha256_hex(std::fs::read(dir.join(&relative)).unwrap()), "{relative} 的雜湊必須是實際內容");
    }
}

#[test]
fn backup_state_skips_task_export_when_windows_task_is_neither_registered_nor_running() {
    let t = win();
    let root = t.root();
    let dir = root.backups.join("run-b");
    t.with_cli_ctx(|ctx| {
        sw_cli::rollback::backup_state(ctx, &root, &dir, sup(SupervisionMode::WindowsTask, None, false, "ep"))
    })
    .unwrap();
    let names: Vec<String> = manifest_files(&dir).into_iter().map(|(n, _)| n).collect();
    assert!(!names.iter().any(|n| n == "registered.task.xml"), "{names:?}");
    assert!(
        t.calls().iter().all(|c| c.get(1).map(String::as_str) != Some("/Query")),
        "沒有註冊也沒在跑就不得匯出 Task XML：{:?}",
        t.calls()
    );
}

#[test]
fn backup_state_systemd_registered_without_unit_file_fails_and_leaves_no_final_backup() {
    let t = TestEnv::posix().with_install_root().with_installed("0.4.0").with_current("0.4.0", None);
    let root = t.root();
    let dir = root.backups.join("run-c");
    let missing = t.home().join("no-such.service");
    let mut snapshot = sup(SupervisionMode::SystemdUser, Some(true), true, "ep");
    snapshot.registration = Some(missing.clone());
    let err = t
        .with_cli_ctx(|ctx| sw_cli::rollback::backup_state(ctx, &root, &dir, snapshot))
        .unwrap_err();
    let text = err.to_string();
    assert!(text.contains("監管狀態存在但找不到已註冊的 systemd unit"), "{text}");
    assert!(!dir.exists(), "失敗時不得產生看似完整的備份目錄");
}

#[test]
fn restore_backup_restores_config_profiles_and_optionally_state() {
    let t = TestEnv::posix().with_install_root().with_installed("0.4.0").with_current("0.4.0", None);
    let backup = t.install_root().join("backups").join("restore-src");
    std::fs::create_dir_all(backup.join("profiles")).unwrap();
    std::fs::write(backup.join("config.yaml"), "supervision_mode: on-demand\n").unwrap();
    std::fs::write(backup.join("profiles").join("p.yaml"), "from: backup\n").unwrap();
    std::fs::write(backup.join("state.json"), "{\"released\":{}}").unwrap();
    // 目前狀態與備份不同；profiles 目錄裡有備份沒有的檔案，還原後必須整個換成備份內容。
    let profiles = t.config_dir().join("profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(profiles.join("stale.yaml"), "stale: true\n").unwrap();
    std::fs::write(t.config_path(), "supervision_mode: systemd-user\n").unwrap();
    std::fs::write(t.state_dir().join("state.json"), "{\"released\":{\"COM9\":{}}}").unwrap();
    let set = BackupSet { dir: backup.clone(), supervisor: sup(SupervisionMode::OnDemand, None, false, "ep") };

    let restored = t.with_cli_ctx(|ctx| sw_cli::rollback::restore_backup(ctx, &set, false)).unwrap();
    assert_eq!(restored.len(), 2, "只還原 config 與 profiles：{restored:?}");
    assert_eq!(std::fs::read_to_string(t.config_path()).unwrap(), "supervision_mode: on-demand\n");
    assert_eq!(std::fs::read_to_string(profiles.join("p.yaml")).unwrap(), "from: backup\n");
    assert!(!profiles.join("stale.yaml").exists(), "profiles 必須整個換成備份內容");
    assert_eq!(
        std::fs::read_to_string(t.state_dir().join("state.json")).unwrap(),
        "{\"released\":{\"COM9\":{}}}",
        "不含 state 的還原不得覆蓋目前持久化狀態"
    );

    let restored = t.with_cli_ctx(|ctx| sw_cli::rollback::restore_backup(ctx, &set, true)).unwrap();
    assert_eq!(restored.len(), 3, "{restored:?}");
    assert_eq!(std::fs::read_to_string(t.state_dir().join("state.json")).unwrap(), "{\"released\":{}}");
}

// ---- run_update / run_rollback 的取鎖失敗 -------------------------------------------------

#[test]
fn run_update_and_run_rollback_report_install_lock_contention_as_failed_lock_step() {
    let t = win().with_install_lock_holder();
    let bundle = t.bundle_dir();
    for op in ["update", "rollback"] {
        let report = t.with_cli_ctx(|ctx| {
            if op == "update" {
                sw_cli::rollback::run_update(ctx, &bundle, &SupervisionMode::OnDemand, false, false)
            } else {
                sw_cli::rollback::run_rollback(ctx, false, false)
            }
        });
        assert!(!report.ok, "{op}");
        assert_eq!(report.op, op);
        assert_eq!(report.error_code, Some("TIMEOUT"), "{op}：{report:?}");
        assert!(report.message.as_deref().unwrap_or("").contains("正在進行"), "{op}：{report:?}");
        let step = report.steps.last().expect("必須記錄 lock 步驟");
        assert!(!step.ok, "{op}");
        assert_eq!(step.step.as_str(), "lock");
    }
    assert!(t.journal_json().is_none(), "沒拿到鎖就不得建立 journal");
}
