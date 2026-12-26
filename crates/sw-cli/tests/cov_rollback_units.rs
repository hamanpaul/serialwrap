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

// ---- restore_backup 的監管註冊還原 ----------------------------------------------------------

use sw_pal::service_ctl::TaskQuery;

fn restore(t: &TestEnv, backup: &Path, snapshot: SupervisorSnapshot) -> Result<Vec<PathBuf>, sw_cli::install_layout::LayoutError> {
    let set = BackupSet { dir: backup.to_path_buf(), supervisor: snapshot };
    t.with_cli_ctx(|ctx| sw_cli::rollback::restore_backup(ctx, &set, false))
}

fn backup_dir(t: &TestEnv, name: &str) -> PathBuf {
    let dir = t.install_root().join("backups").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn utf16_bom(text: &str) -> Vec<u8> {
    let mut bytes = vec![0xFF, 0xFE];
    for unit in text.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    bytes
}

const TASK_XML: &str = "<Task><Settings><Enabled>true</Enabled></Settings></Task>";

fn io_message(error: sw_cli::install_layout::LayoutError) -> String {
    match error {
        sw_cli::install_layout::LayoutError::Io { message, .. } => message,
        other => panic!("應為 Io：{other:?}"),
    }
}

#[test]
fn restore_task_without_backed_up_registration_removes_only_a_task_that_exists() {
    let snapshot = || sup(SupervisionMode::WindowsTask, Some(true), true, "ep");
    // 目前沒有任何註冊：什麼都不用做。
    let t = win().with_supervisor_state("windows-task", true, true);
    t.service().query_script(vec![TaskQuery::NotFound]);
    let dir = backup_dir(&t, "no-xml-a");
    restore(&t, &dir, snapshot()).unwrap();
    assert!(!t.service().actions().iter().any(|a| a.1 == "uninstall"), "{:?}", t.service().actions());

    // 目前有註冊但備份裡沒有：必須移除，避免留下備份時不存在的工作。
    for state in [TaskQuery::Running, TaskQuery::NotRunning("Ready".into())] {
        let t = win().with_supervisor_state("windows-task", true, true);
        t.service().query_script(vec![state]);
        let dir = backup_dir(&t, "no-xml-b");
        restore(&t, &dir, snapshot()).unwrap();
        assert_eq!(t.service().actions().iter().filter(|a| a.1 == "uninstall").count(), 1);
    }

    // 移除失敗要回報，不得假裝還原成功。
    let t = win().with_supervisor_state("windows-task", true, true);
    t.service().query_script(vec![TaskQuery::Running]);
    t.service().fail_records("uninstall", 1);
    let dir = backup_dir(&t, "no-xml-c");
    let message = io_message(restore(&t, &dir, snapshot()).unwrap_err());
    assert_eq!(message, "移除沒有備份的 Windows 工作註冊失敗");

    // 查不到目前註冊狀態：不得動它。
    let t = win().with_supervisor_state("windows-task", true, true);
    t.service().query_script(vec![TaskQuery::QueryFailed("access denied".into())]);
    let dir = backup_dir(&t, "no-xml-d");
    let message = io_message(restore(&t, &dir, snapshot()).unwrap_err());
    assert_eq!(message, "無法確認目前 Windows 工作註冊：access denied");
    assert!(!t.service().actions().iter().any(|a| a.1 == "uninstall"));
}

#[test]
fn restore_task_registration_reports_schtasks_failure_and_malformed_backup_xml() {
    let t = win().with_supervisor_state("windows-task", true, true);
    let dir = backup_dir(&t, "xml-a");
    std::fs::write(dir.join("registered.task.xml"), utf16_bom(TASK_XML)).unwrap();
    let held = dir.join("registered.task.held.xml");
    let t = t.with_command(
        &["schtasks", "/Create", "/XML", &held.to_string_lossy(), "/TN", "serialwrap", "/F"],
        2,
        "",
        "access denied\n",
    );
    let message = io_message(restore(&t, &dir, sup(SupervisionMode::WindowsTask, Some(true), true, "ep")).unwrap_err());
    assert_eq!(message, "還原 Windows 工作註冊失敗（rc=2）：access denied");
    // 以 held 版本註冊：Enabled 必須被改成 false。
    let held_xml = std::fs::read(&held).unwrap();
    assert_eq!(&held_xml[..2], &[0xFF, 0xFE]);
    let text: String = String::from_utf16(&held_xml[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()).unwrap();
    assert!(text.contains("<Enabled>false</Enabled>") && !text.contains("<Enabled>true</Enabled>"), "{text}");

    // 備份的 XML 有兩個 Enabled：無法決定改哪一個，拒絕。
    let t = win().with_supervisor_state("windows-task", true, true);
    let dir = backup_dir(&t, "xml-b");
    std::fs::write(
        dir.join("registered.task.xml"),
        utf16_bom("<Task><Settings><Enabled>true</Enabled><Enabled>false</Enabled></Settings></Task>"),
    )
    .unwrap();
    let message = io_message(restore(&t, &dir, sup(SupervisionMode::WindowsTask, Some(true), true, "ep")).unwrap_err());
    assert_eq!(message, "匯出的 Task XML 缺少唯一的 Settings/Enabled 欄位");
}

#[test]
fn restore_windows_service_reports_failed_reregistration() {
    let t = win().with_supervisor_state("windows-service", true, true);
    t.service().fail_records("install", 3);
    let dir = backup_dir(&t, "svc-a");
    let message = io_message(restore(&t, &dir, sup(SupervisionMode::WindowsService, Some(true), true, "ep")).unwrap_err());
    assert_eq!(message, "重新註冊監管定義失敗");
    assert!(t.service().actions().iter().any(|a| a.1 == "install"));

    let t = win().with_supervisor_state("windows-service", true, true);
    let dir = backup_dir(&t, "svc-b");
    restore(&t, &dir, sup(SupervisionMode::WindowsService, Some(true), true, "ep")).unwrap();
    assert_eq!(t.service().actions().iter().filter(|a| a.1 == "install").count(), 1);
}

fn posix_unit_env() -> TestEnv {
    TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_supervisor_state("systemd-user", true, true)
}

#[test]
fn restore_systemd_user_unit_copies_saved_unit_or_removes_unit_that_was_not_there() {
    let unit_path = |t: &TestEnv| t.home().join(".config/systemd/user/serialwrap.service");
    let snapshot = || sup(SupervisionMode::SystemdUser, Some(true), true, "ep");
    let reload = ["systemctl", "--user", "daemon-reload"];

    // 備份有 unit：還原並 daemon-reload。
    let t = posix_unit_env();
    let dir = backup_dir(&t, "u-a");
    std::fs::write(dir.join("registered.unit"), "[Service]\nExecStart=/old\n").unwrap();
    restore(&t, &dir, snapshot()).unwrap();
    assert_eq!(std::fs::read_to_string(unit_path(&t)).unwrap(), "[Service]\nExecStart=/old\n");
    assert!(t.calls().iter().any(|c| c == &reload), "{:?}", t.calls());

    // daemon-reload 失敗：回報。
    let t = posix_unit_env().with_command(&reload, 1, "", "no bus");
    let dir = backup_dir(&t, "u-b");
    std::fs::write(dir.join("registered.unit"), "[Service]\n").unwrap();
    let message = io_message(restore(&t, &dir, snapshot()).unwrap_err());
    assert_eq!(message, "systemd daemon-reload 失敗");

    // 備份沒有 unit、目前有：移除並 reload。
    let t = posix_unit_env();
    std::fs::create_dir_all(unit_path(&t).parent().unwrap()).unwrap();
    std::fs::write(unit_path(&t), "[Service]\nExecStart=/new\n").unwrap();
    let dir = backup_dir(&t, "u-c");
    restore(&t, &dir, snapshot()).unwrap();
    assert!(!unit_path(&t).exists(), "備份時不存在的 unit 必須移除");
    assert!(t.calls().iter().any(|c| c == &reload));

    // 同上但 reload 失敗。
    let t = posix_unit_env().with_command(&reload, 1, "", "no bus");
    std::fs::create_dir_all(unit_path(&t).parent().unwrap()).unwrap();
    std::fs::write(unit_path(&t), "[Service]\n").unwrap();
    let dir = backup_dir(&t, "u-d");
    let message = io_message(restore(&t, &dir, snapshot()).unwrap_err());
    assert_eq!(message, "systemd daemon-reload 失敗");
    assert!(!unit_path(&t).exists(), "unit 已移除，失敗的只是 reload");
}

#[test]
fn restore_systemd_system_unit_goes_through_sudo_and_reports_each_failing_step() {
    let snapshot = || sup(SupervisionMode::SystemdSystem, Some(true), true, "ep");
    let target = "/etc/systemd/system/serialwrap.service";
    let sudo_reload = ["sudo", "systemctl", "daemon-reload"];
    let env = || {
        TestEnv::posix()
            .with_install_root()
            .with_installed("0.4.0")
            .with_current("0.4.0", None)
            .with_supervisor_state("systemd-system", true, true)
    };

    // 備份有 unit：sudo install → daemon-reload。
    let t = env();
    let dir = backup_dir(&t, "s-a");
    std::fs::write(dir.join("registered.unit"), "[Service]\n").unwrap();
    restore(&t, &dir, snapshot()).unwrap();
    let calls = t.calls();
    let install = calls
        .iter()
        .position(|c| c.first().map(String::as_str) == Some("sudo") && c.get(1).map(String::as_str) == Some("install"))
        .expect("必須以 sudo install 還原 unit");
    assert_eq!(calls[install].last().map(String::as_str), Some(target));
    assert_eq!(calls[install + 1], sudo_reload, "{calls:?}");

    // sudo install 失敗。
    let t = env();
    let dir = backup_dir(&t, "s-b");
    let saved = dir.join("registered.unit");
    std::fs::write(&saved, "[Service]\n").unwrap();
    let argv = ["sudo", "install", "-m", "0644", &saved.to_string_lossy(), target];
    let t = t.with_command(&argv, 1, "", "denied");
    let message = io_message(restore(&t, &dir, snapshot()).unwrap_err());
    assert_eq!(message, "systemd-system unit 還原失敗");

    // 備份沒有 unit：sudo rm -f；失敗要回報。
    let t = env().with_command(&["sudo", "rm", "-f", target], 1, "", "denied");
    let dir = backup_dir(&t, "s-c");
    let message = io_message(restore(&t, &dir, snapshot()).unwrap_err());
    assert_eq!(message, "移除沒有備份的 systemd-system unit 失敗");

    // daemon-reload 失敗。
    let t = env().with_command(&sudo_reload, 1, "", "denied");
    let dir = backup_dir(&t, "s-d");
    let message = io_message(restore(&t, &dir, snapshot()).unwrap_err());
    assert_eq!(message, "systemd-system daemon-reload 失敗");
}

// ---- stop_for_revert -------------------------------------------------------------------------

use sw_cli::graceful_stop::StopFailure;
use sw_cli::rollback::RevertStop;

fn revert_stop(t: &TestEnv, mode: SupervisionMode, endpoint: &str) -> Result<RevertStop, StopFailure> {
    t.with_cli_ctx(|ctx| sw_cli::rollback::stop_for_revert(ctx, &mode, endpoint, false, "update_revert"))
}

#[test]
fn stop_for_revert_on_demand_fails_when_autostart_lock_is_held_by_someone_else() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_supervisor_state("on-demand", false, false)
        .with_autostart_lock_holder(None);
    let socket = t.default_socket();
    let err = revert_stop(&t, SupervisionMode::OnDemand, &socket).expect_err("拿不到 autostart.lock 不得回退");
    match err {
        StopFailure::Hold(result) => {
            assert_eq!(result.error_code, Some("TIMEOUT"));
            assert_eq!(result.action, "hold_autostart");
            assert_eq!(result.hint.as_deref(), Some("無法取得 autostart.lock；請稍後重試"));
        }
        other => panic!("{other:?}"),
    }
    assert!(t.clock().elapsed() >= std::time::Duration::from_secs(15), "必須等滿鎖逾時");
}

#[test]
fn stop_for_revert_with_unknown_daemon_presence_releases_the_hold_and_refuses() {
    let t = TestEnv::posix().with_install_root().with_supervisor_state("systemd-user", true, true);
    let socket = t.default_socket();
    let t = t.with_rpc_refused(&socket);
    t.procs().fail();
    let err = revert_stop(&t, SupervisionMode::SystemdUser, &socket).expect_err("狀態不明不得當成已釋放");
    match err {
        StopFailure::Handoff(sw_cli::graceful_stop::HandoffError::Unconfirmed { code, probe, outcome, pids }) => {
            assert_eq!((code.as_str(), probe, outcome), ("DEVICE_STILL_HELD", "proc_scan", "unknown"));
            assert!(pids.is_empty());
        }
        other => panic!("{other:?}"),
    }
    let actions: Vec<String> = t.service().actions().into_iter().map(|a| a.1).collect();
    assert_eq!(actions, ["hold_autostart", "release_autostart:true"], "取得的 hold 必須在拒絕前撤銷");
}

#[test]
fn stop_for_revert_reports_hold_release_failure_instead_of_the_unknown_presence() {
    let t = TestEnv::posix().with_install_root().with_supervisor_state("systemd-user", true, true);
    let socket = t.default_socket();
    let t = t.with_rpc_refused(&socket);
    t.procs().fail();
    t.service().respond(ServiceResult { ok: true, mode: "systemd-user".into(), action: "hold_autostart".into(), rc: Some(0), stdout: None, stderr: None, error_code: None, hint: None, phase: None });
    t.service().respond(ServiceResult { ok: false, mode: "systemd-user".into(), action: "release_autostart".into(), rc: Some(1), stdout: None, stderr: None, error_code: Some("INTERNAL_ERROR"), hint: Some("cannot release".into()), phase: None });
    let err = revert_stop(&t, SupervisionMode::SystemdUser, &socket).expect_err("撤銷 hold 失敗必須回報");
    match err {
        StopFailure::Hold(result) => assert_eq!(result.hint.as_deref(), Some("cannot release")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn stop_for_revert_with_no_daemon_returns_the_hold_for_the_caller_to_release() {
    let t = TestEnv::posix().with_install_root().with_supervisor_state("systemd-user", true, true);
    let socket = t.default_socket();
    let t = t.with_rpc_refused(&socket);
    match revert_stop(&t, SupervisionMode::SystemdUser, &socket).unwrap() {
        RevertStop::Absent { hold: Some(hold) } => assert_eq!(hold.mode, SupervisionMode::SystemdUser),
        other => panic!("{other:?}"),
    }
    let actions: Vec<String> = t.service().actions().into_iter().map(|a| a.1).collect();
    assert_eq!(actions, ["hold_autostart"], "沒有 daemon 時 hold 仍由呼叫端負責撤銷");
}

// ---- run_update／run_rollback 的直接成功路徑 -----------------------------------------------------

fn current_version_of(t: &TestEnv) -> String {
    sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version
}

#[test]
fn run_update_completes_directly_and_reports_each_step_with_a_complete_backup() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let bundle = t.bundle_dir();
    let report = t.with_cli_ctx(|ctx| sw_cli::rollback::run_update(ctx, &bundle, &SupervisionMode::WindowsTask, false, false));
    assert!(report.ok, "{report:?}");
    assert_eq!((report.op, report.from_version.as_deref(), report.to_version.as_str()), ("update", Some("0.4.0"), CURRENT_VERSION));
    let steps: Vec<&str> = report.steps.iter().map(|st| st.step.as_str()).collect();
    assert_eq!(
        steps,
        ["lock", "verify", "safety_check", "stop_supervisor", "confirm_released", "backup_and_switch", "start_and_verify"]
    );
    assert!(report.steps.iter().all(|st| st.ok));
    assert_eq!(current_version_of(&t), CURRENT_VERSION);
    assert!(report.backup_dir.as_ref().is_some_and(|dir| dir.join("manifest.json").exists()), "備份必須完整寫入");
}

#[test]
fn run_rollback_without_a_previous_version_reports_unavailable_through_the_locked_wrapper() {
    let t = TestEnv::windows().with_install_root().with_current("0.4.0", None);
    let report = t.with_cli_ctx(|ctx| sw_cli::rollback::run_rollback(ctx, false, false));
    assert!(!report.ok);
    assert_eq!(report.op, "rollback");
    assert_eq!(report.error_code, Some("INVALID_ARGS"));
    assert_eq!(report.reason.as_deref(), Some("rollback_unavailable"));
    assert_eq!(report.message.as_deref(), Some("沒有可回滾的 Previous 版本（未記錄 previous）"));
    assert_eq!(current_version_of(&t), "0.4.0");
}

#[test]
fn run_install_reports_install_lock_contention_as_failed_lock_step() {
    let t = TestEnv::windows().with_install_root().with_bundle(CURRENT_VERSION).with_install_lock_holder();
    let bundle = t.bundle_dir();
    let ns = sw_cli::argparse::Namespace::default();
    let report = t.with_cli_ctx(|ctx| sw_cli::rollback::run_install(ctx, &bundle, &ns));
    assert!(!report.ok);
    assert_eq!(report.op, "install");
    assert_eq!(report.error_code, Some("TIMEOUT"), "{report:?}");
    assert!(report.message.as_deref().unwrap_or("").contains("正在進行"), "{report:?}");
    let step = report.steps.last().expect("必須記錄 lock 步驟");
    assert_eq!((step.step.as_str(), step.ok), ("lock", false));
    assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none(), "沒拿到鎖就不得安裝");
}

#[test]
fn safety_check_busy_session_with_text_counter_lists_only_the_interactive_reason() {
    // 互動 console 使 session 忙碌；字串型的命令數不得被當成「有在途命令」而多列一個原因。
    let item = r#"{"com":"COM2","state":"READY","foreground_busy":false,"outstanding_commands":"3","interactive_session_id":"console-1","recovering":false}"#;
    let t = ping_then(win(), "session.list", &sessions(item));
    let (code, detail) = check(&t).unwrap_err();
    assert_eq!(code, "SESSION_BUSY");
    let busy = detail.get("busy").and_then(|v| v.as_array().cloned()).unwrap();
    assert_eq!(busy.len(), 1);
    let reasons = busy[0]["reasons"].as_array().unwrap();
    assert_eq!(reasons.len(), 1, "{reasons:?}");
    assert_eq!(reasons[0]["reason"], "interactive_console");
}

// ---- run_update／run_install 的跨操作轉送與驗證失敗 ------------------------------------------------

fn win_update_env() -> TestEnv {
    TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
}

#[test]
fn run_update_without_a_current_release_is_carried_out_as_an_install() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", false, false)
        .with_process()
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let bundle = t.bundle_dir();
    let report = t.with_cli_ctx(|ctx| sw_cli::rollback::run_update(ctx, &bundle, &SupervisionMode::WindowsTask, false, false));
    assert_eq!(report.op, "install", "沒有 current 的 update 必須改走首次安裝：{report:?}");
    assert!(report.ok, "{report:?}");
    assert_eq!(current_version_of(&t), CURRENT_VERSION);
    assert_eq!(report.from_version, None);
}

#[test]
fn run_install_with_an_existing_current_release_is_carried_out_as_an_update() {
    let t = win_update_env();
    let bundle = t.bundle_dir();
    let ns = sw_cli::argparse::Namespace::default();
    let report = t.with_cli_ctx(|ctx| sw_cli::rollback::run_install(ctx, &bundle, &ns));
    assert_eq!(report.op, "update", "已有 current 的 install 必須改走更新：{report:?}");
    assert!(report.ok, "{report:?}");
    assert_eq!(report.from_version.as_deref(), Some("0.4.0"));
    assert_eq!(current_version_of(&t), CURRENT_VERSION);
}

#[test]
fn run_update_reports_unreadable_current_and_missing_bundle_manifest_as_verify_failures() {
    let t = win_update_env();
    t.write_file(&t.root().current_file, b"{x");
    let bundle = t.bundle_dir();
    let report = t.with_cli_ctx(|ctx| sw_cli::rollback::run_update(ctx, &bundle, &SupervisionMode::WindowsTask, false, false));
    assert!(!report.ok);
    assert_eq!((report.error_code, report.phase), (Some("INVALID_ARGS"), Some("update_verify")));
    assert_eq!(report.steps.last().map(|st| st.step.as_str()), Some("verify"));
    assert_eq!(std::fs::read(t.root().current_file).unwrap(), b"{x");

    let t = win_update_env();
    let bundle = t.bundle_dir();
    std::fs::remove_file(bundle.join("release-manifest.json")).unwrap();
    let report = t.with_cli_ctx(|ctx| sw_cli::rollback::run_update(ctx, &bundle, &SupervisionMode::WindowsTask, false, false));
    assert!(!report.ok);
    assert_eq!((report.error_code, report.phase, report.reason.as_deref()), (Some("INVALID_ARGS"), Some("update_verify"), Some("manifest_invalid")));
    assert!(report.message.as_deref().unwrap_or("").starts_with("bundle 缺少 release-manifest.json"), "{report:?}");
    assert_eq!(current_version_of(&t), "0.4.0");
    assert!(t.service().actions().is_empty(), "manifest 驗證失敗前不得動監管項");
}

#[test]
fn safety_check_treats_a_dropped_probe_connection_as_an_empty_response_and_refuses() {
    let t = win()
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", r#"{"ok":true}"#)
        .with_rpc_fail_after_send(TestEnv::win_endpoint(), "mcu.status");
    let (code, detail) = check(&t).unwrap_err();
    assert_eq!(code, "EMPTY_RESPONSE");
    assert_eq!(detail.get("probe"), Some(&PyValue::Str("mcu.status".into())));
    assert_eq!(detail.get("health"), Some(&PyValue::Str("unknown".into())));
    assert_eq!(detail.get("reason"), Some(&PyValue::Str("malformed_response".into())), "{detail:?}");
}

#[test]
fn backup_state_copies_nested_profile_directories_and_hashes_every_file() {
    let t = win();
    let profiles = t.config_dir().join("profiles");
    std::fs::create_dir_all(profiles.join("sub")).unwrap();
    std::fs::write(profiles.join("top.yaml"), "a: 1\n").unwrap();
    std::fs::write(profiles.join("sub/nested.yaml"), "b: 2\n").unwrap();
    let root = t.root();
    let dir = root.backups.join("run-nested");
    t.with_cli_ctx(|ctx| sw_cli::rollback::backup_state(ctx, &root, &dir, sup(SupervisionMode::OnDemand, None, false, "ep"))).unwrap();
    let files = manifest_files(&dir);
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    for expected in ["profiles/top.yaml", "profiles/sub/nested.yaml"] {
        assert!(names.contains(&expected), "{expected} 必須入列：{names:?}");
    }
    assert_eq!(std::fs::read_to_string(dir.join("profiles/sub/nested.yaml")).unwrap(), "b: 2\n");
    for (relative, sha) in files {
        assert_eq!(sha, sha256_hex(std::fs::read(dir.join(&relative)).unwrap()), "{relative}");
    }
}

#[test]
fn safety_check_reports_client_error_when_tcp_host_contains_non_utf8_escape() {
    // TCP endpoint 主機名含 argv 非 UTF-8 跳脫標記：client 在連線前即回 EncodeError，ping_health 回 client_error。
    let mut host = String::from("bad");
    sw_proto::pyfmt::escape_surrogate(0xDC80, &mut host);
    let endpoint = format!("tcp://{host}:48700");
    let t = win();
    let (code, detail) = t
        .with_cli_ctx(|ctx| sw_cli::rollback::safety_check(ctx, &endpoint))
        .unwrap_err();
    assert_eq!(code, "INTERNAL_ERROR");
    assert_eq!(detail.get("probe"), Some(&PyValue::Str("health.ping".into())));
    assert_eq!(detail.get("health"), Some(&PyValue::Str("unknown".into())));
    assert_eq!(detail.get("reason"), Some(&PyValue::Str("client_error".into())));
    assert!(t.rpc().requests().is_empty(), "編碼錯誤不得發出任何 RPC 連線");
}

#[test]
fn safety_check_reports_client_error_when_probe_returns_empty_object_without_ok_or_error_code() {
    // health.ping 成功、mcu.status 回空物件 `{}`（既缺 ok 也缺 error_code）：checked_rpc 以 INTERNAL_ERROR 拒絕，
    // detail 不含 ok，safety_rpc 應歸類為 client_error 且不繼續呼叫 session.list。
    let t = win()
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", r#"{"ok":true}"#)
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", r#"{}"#);
    let (code, detail) = check(&t).unwrap_err();
    assert_eq!(code, "INTERNAL_ERROR");
    assert_eq!(detail.get("probe"), Some(&PyValue::Str("mcu.status".into())));
    assert_eq!(detail.get("health"), Some(&PyValue::Str("unknown".into())));
    assert_eq!(detail.get("reason"), Some(&PyValue::Str("client_error".into())));
    assert!(detail.get("ok").is_none(), "空物件回應不得憑空補出 ok：{detail:?}");
    assert!(
        t.rpc().requests().iter().all(|r| r.1 != "session.list"),
        "mcu.status 探測失敗就不得繼續查 session.list"
    );
}
