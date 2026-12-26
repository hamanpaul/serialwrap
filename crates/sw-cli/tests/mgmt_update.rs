//! P4-T12 `setup` 更新與 `setup --rollback`（SC-23）的失敗測試。
//!
//! 紅燈階段（TDD）：`run_update`、`run_rollback` 與 `recover_journal` 尚未實作完成，
//! 本檔案的案例應以 `not implemented: P4-T12` 或斷言不符失敗，不得因語法或編譯錯誤失敗。
//! 規格來源：`docs/rust-refactor/plans/05-stage1b-rust-cli-mgmt.md` Task 12；盤點 `inventory/07-platform-mgmt.md` §12.1。

mod support;

use support::*;

const IDLE_LIST: &str = "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"READY\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false}]}";
const BUSY_PUSH: &str = "{\"ok\":false,\"error_code\":\"SESSION_BUSY\",\"busy\":[{\"com\":\"COM0\",\"state\":\"READY\",\"foreground_busy\":true,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false,\"ops\":[\"file.push\"]}]}";
const BUSY_FLASH: &str = "{\"ok\":false,\"error_code\":\"FLASHING_BUSY\",\"busy\":[{\"com\":\"COM0\",\"state\":\"FLASHING\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false,\"ops\":[\"flash\"]}]}";

fn acts(t: &TestEnv) -> Vec<String> {
    t.service().actions().into_iter().map(|a| a.1).collect()
}

fn methods(t: &TestEnv) -> Vec<String> {
    t.rpc().requests().iter().map(|r| r.1.clone()).collect()
}

fn handoffs(t: &TestEnv) -> usize {
    methods(t).iter().filter(|m| *m == "daemon.handoff_stop").count()
}

fn sys_ep(t: &TestEnv) -> String {
    t.default_socket()
}

fn health_status(pid: u32, version: &str, wal_healthy: bool) -> String {
    format!(r#"{{"ok":true,"pid":{pid},"version":"{version}","wal":{{"healthy":{wal_healthy}}}}}"#)
}

fn parse_powershell_single_quoted_command(line: &str) -> (String, String) {
    let encoded = line
        .strip_prefix("& '")
        .expect("重試提示須以 PowerShell 單引號字面值開頭");
    let mut chars = encoded.chars().peekable();
    let mut value = String::new();
    let is_single_quote = |character| {
        sw_cli::user_path::POWERSHELL_SINGLE_QUOTE_CHARS.contains(&character)
    };
    loop {
        let character = chars.next().expect("PowerShell 路徑缺少結尾單引號");
        if is_single_quote(character) {
            if chars.peek() == Some(&character) {
                chars.next();
                value.push(character);
            } else {
                return (value, chars.collect());
            }
        } else {
            value.push(character);
        }
    }
}

fn assert_retry_command(output: &str, executable: &str, verb: &str) {
    let command_line = output
        .lines()
        .find(|line| line.starts_with("& '"))
        .unwrap_or_else(|| panic!("重試提示須提供 PowerShell 字面值命令：{output}"));
    let (parsed_executable, suffix) = parse_powershell_single_quoted_command(command_line);
    assert_eq!(
        parsed_executable, executable,
        "PowerShell 解析後路徑必須逐字相同：{output}"
    );
    assert_eq!(
        suffix,
        format!(" {verb}"),
        "重試命令應只接指定子命令：{output}"
    );
    assert!(
        output.lines().any(|line| line == executable),
        "重試提示須另起一行原樣列出完整路徑：{output}"
    );
    assert!(output.contains("PowerShell："), "重試提示須標明 PowerShell：{output}");
    assert!(
        !output.contains("cmd.exe"),
        "重試提示不得提供 cmd.exe 形式：{output}"
    );
}

fn assert_setup_retry_commands(output: &str, executable: &str) {
    assert_retry_command(output, executable, "setup");
}

#[test]
fn inst4_powershell_retry_command_preserves_shell_special_path() {
    let bin = std::env::temp_dir()
        .join("Alice $team $(1+1) `tick` \"double\" 'single' ‘smart’ ‚low‚ ‛top‛ ‘‚ %TEMP%")
        .join("bin");
    let executable_path = bin.join("serialwrap.exe");
    let executable = std::path::absolute(&executable_path)
        .unwrap()
        .display()
        .to_string();
    let root = sw_cli::install_layout::InstallRoot {
        root: bin.parent().unwrap().to_path_buf(),
        versions: bin.parent().unwrap().join("versions"),
        bin,
        backups: std::env::temp_dir().join("backups"),
        supervisor: std::env::temp_dir().join("supervisor"),
        current_file: std::env::temp_dir().join("current-release.json"),
        entry_style: sw_cli::install_layout::EntryStyle::Copy,
        entry_names: vec!["serialwrap.exe".into(), "serialwrapd.exe".into()],
    };
    let output = sw_cli::user_path::setup_retry_commands(&root);
    assert_setup_retry_commands(&output, &executable);
}

fn assert_back_to_original(t: &TestEnv, cfg0: &[u8], cur0: &[u8]) {
    assert_eq!(
        std::fs::read(t.root().current_file).unwrap(),
        cur0,
        "current-release.json 必須逐位元組回到原值"
    );
    assert_eq!(
        t.entry_bytes("serialwrap.exe"),
        t.version_bytes("0.4.0", "bin/serialwrap.exe")
    );
    assert_eq!(
        t.entry_bytes("serialwrapd.exe"),
        t.version_bytes("0.4.0", "bin/serialwrapd.exe")
    );
    assert_eq!(t.config_bytes(), cfg0, "config.yaml 必須回到原值");
    assert!(t.journal_json().is_none() && !t.root().root.join("install-journal.snapshot").exists());
}

fn assert_refused_untouched(
    t: &TestEnv,
    j: &serde_json::Value,
    key: &str,
    code: &str,
    cur_ver: &str,
) {
    assert_eq!(
        (s(j, "error_code"), s(j, "phase")),
        (code, "update_safety_check")
    );
    let steps = j[key]["steps"].as_array().unwrap();
    assert_eq!(
        steps.last().unwrap()["step"],
        "safety_check",
        "不得進入 stop_supervisor"
    );
    assert_eq!(steps.last().unwrap()["detail"]["force_ignored"], true);
    assert!(
        steps.last().unwrap()["detail"].get("skipped").is_none(),
        "busy 判定不得被略過"
    );
    assert!(t.service().actions().is_empty(), "不得 disable／stop／End 監管");
    assert!(
        t.rpc()
            .requests()
            .iter()
            .all(|r| r.1 != "daemon.stop" && r.1 != "daemon.handoff_stop"),
        "不得要求 daemon 停止或交接"
    );
    assert_eq!(
        sw_cli::install_layout::read_current(&t.root())
            .unwrap()
            .unwrap()
            .bundle_version,
        cur_ver
    );
    assert_eq!(
        t.entry_bytes("serialwrap.exe"),
        t.version_bytes(cur_ver, "bin/serialwrap.exe")
    );
}

fn assert_handoff_refused(
    t: &TestEnv,
    j: &serde_json::Value,
    key: &str,
    code: &str,
    cur_ver: &str,
) {
    assert_eq!(
        (s(j, "error_code"), s(j, "phase")),
        (code, "update_safety_check")
    );
    assert_eq!(s(j, "handoff"), "refused");
    let steps = j[key]["steps"].as_array().unwrap();
    assert_eq!(steps.last().unwrap()["step"], "stop_supervisor");
    let rpcs: Vec<String> = t.rpc().requests().iter().map(|r| r.1.clone()).collect();
    assert_eq!(
        rpcs.iter().filter(|m| *m == "daemon.handoff_stop").count(),
        1,
        "交接只問一次、不重試"
    );
    assert!(
        rpcs.iter().all(|m| m != "daemon.stop"),
        "不得改送一般 daemon.stop"
    );
    let o = t.event_order();
    assert!(
        o.index_of("service:hold_autostart")
            < o.index_of("rpc:daemon.handoff_stop")
    );
    assert!(
        o.index_of("rpc:daemon.handoff_stop")
            < o.index_of("service:release_autostart:true"),
        "拒絕後還原 enabled"
    );
    assert!(
        !t.calls()
            .iter()
            .any(|c| c.get(1).map(String::as_str) == Some("/End")),
        "不得硬停"
    );
    assert_eq!(
        sw_cli::install_layout::read_current(&t.root())
            .unwrap()
            .unwrap()
            .bundle_version,
        cur_ver
    );
    assert_eq!(
        t.entry_bytes("serialwrap.exe"),
        t.version_bytes(cur_ver, "bin/serialwrap.exe")
    );
    assert!(!t.root().root.join("install-journal.json").exists());
}

fn assert_revert_deferred_untouched(t: &TestEnv, j0: Option<&[u8]>, new_ver: &str) {
    assert!(
        methods(t).iter().all(|m| m != "daemon.stop"),
        "回退／復原不得送一般 daemon.stop"
    );
    assert!(
        !t.calls()
            .iter()
            .any(|c| c.get(1).map(String::as_str) == Some("/End")),
        "交接被拒或不明時不得硬停"
    );
    assert_eq!(
        sw_cli::install_layout::read_current(&t.root())
            .unwrap()
            .unwrap()
            .bundle_version,
        new_ver,
        "不得切換回 Previous"
    );
    for exe in ["serialwrap.exe", "serialwrapd.exe"] {
        assert_eq!(
            t.entry_bytes(exe),
            t.version_bytes(new_ver, &format!("bin/{exe}")),
            "{exe} 不得被還原"
        );
    }
    let st = t.service().query_now();
    assert_eq!(
        (st.enabled, st.running),
        (Some(true), true),
        "新版繼續服務其已受理的操作、監管 enabled 還原為交接前值"
    );
    assert!(
        t.journal_json().is_some() && t.root().root.join("install-journal.snapshot").exists(),
        "journal 與 snapshot_dir 必須保留"
    );
    if let Some(j0) = j0 {
        assert_eq!(t.journal_bytes().unwrap(), j0, "journal 必須逐位元組不變");
    }
}

#[test]
fn rollback_without_previous_is_unavailable() {
    let t = TestEnv::windows().with_install_root().with_current("0.4.0", None);
    let (rc, out, err) = t.run(&["setup", "--rollback"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase")),
        ("INVALID_ARGS", "rollback_verify")
    );
    assert_eq!(
        s(&j, "message"),
        "沒有可回滾的 Previous 版本（未記錄 previous）"
    );
    assert!(err.starts_with("serialwrap: setup failed: INVALID_ARGS: "));
}

#[test]
fn update_refuses_while_file_transfer_in_progress() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "session.list",
            "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"READY\",\"foreground_busy\":true,\"outstanding_commands\":1,\"interactive_session_id\":null,\"recovering\":false}]}",
        );
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&json(&out), "error_code"), s(&json(&out), "phase")),
        ("SESSION_BUSY", "update_safety_check")
    );
    assert!(t.service().actions().is_empty(), "不得停止監管");
}

#[test]
fn update_refusal_lists_all_busy_sessions_with_reasons_and_suggestions() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "session.list",
            r#"{"ok":true,"sessions":[{"com":"COM0","state":"READY","foreground_busy":false,"outstanding_commands":0,"interactive_session_id":"console-1","recovering":false},{"com":"COM1","state":"READY","foreground_busy":true,"outstanding_commands":1,"interactive_session_id":null,"recovering":false}]}"#,
        );
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase")),
        ("SESSION_BUSY", "update_safety_check"),
        "unexpected setup refusal: {out}"
    );
    let steps = j["update"]["steps"].as_array().expect("update steps");
    let detail = &steps.last().expect("safety_check step")["detail"];
    let busy = detail["busy"].as_array().expect("busy list");
    assert_eq!(busy.len(), 2, "必須列出每一個忙碌 session：{busy:?}");
    let console = busy
        .iter()
        .find(|session| session["com"] == "COM0")
        .expect("COM0 console session");
    assert_eq!(console["reasons"][0]["reason"], "interactive_console");
    assert!(console["reasons"][0]["suggestion"].as_str().is_some_and(|s| !s.is_empty()));
    let command = busy
        .iter()
        .find(|session| session["com"] == "COM1")
        .expect("COM1 command session");
    assert_eq!(command["reasons"][0]["reason"], "command_in_flight");
    assert!(command["reasons"][0]["suggestion"].as_str().is_some_and(|s| !s.is_empty()));
    assert!(t.service().actions().is_empty(), "拒絕時不得停止監管");
}

#[test]
fn update_allows_unlisted_bundle_pycache_and_reports_warning() {
    let endpoint = TestEnv::win_endpoint();
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_rpc_ok(endpoint, "health.ping", "{\"ok\":true}")
        .with_rpc_ok(endpoint, "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(
            endpoint,
            "session.list",
            r#"{"ok":true,"sessions":[{"com":"COM0","state":"READY","foreground_busy":true,"outstanding_commands":1,"interactive_session_id":null,"recovering":false}]}"#,
        );
    t.write_file(
        &t.bundle_dir()
            .join("py")
            .join("Lib")
            .join("site-packages")
            .join("yaml")
            .join("__pycache__")
            .join("__init__.cpython-312.pyc"),
        b"generated by doctor",
    );
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "更新應到達 safety_check，而非 checksum 失敗：{out}");
    let j = json(&out);
    assert_eq!(s(&j, "error_code"), "SESSION_BUSY");
    let steps = j["update"]["steps"].as_array().expect("update steps");
    let verify = steps
        .iter()
        .find(|step| step["step"] == "verify")
        .expect("verify step");
    let warnings = verify["detail"]["warnings"].as_array().expect("verify warnings");
    assert!(
        warnings.iter().any(|warning| warning.as_str().is_some_and(|text| text.contains("__pycache__"))),
        "verify step 必須列出被忽略的 bytecode：{warnings:?}"
    );
}

#[test]
fn update_safety_probe_timeout_refuses() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_recv_timeout(TestEnv::win_endpoint(), "session.list");
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "phase"), s(&j, "probe")),
        ("update_safety_check", "session.list")
    );
    assert!(t.service().actions().is_empty() && t.rpc().requests().iter().all(|r| r.1 != "daemon.stop"));
}

#[test]
fn update_force_does_not_override_flashing() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":true,\"ok\":true}")
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "session.list",
            "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"FLASHING\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false}]}",
        );
    let (rc, out, err) = t.run_from_bundle(&["setup", "--force"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        s(&j, "message"),
        "flash 進行中，拒絕更新／回滾（--force 不適用，請待 flash 完成後重試）"
    );
    assert!(err.starts_with("serialwrap: setup failed: FLASHING_BUSY: "), "out={out} err={err}");
    assert_refused_untouched(&t, &j, "update", "FLASHING_BUSY", "0.4.0");
}

#[test]
fn rollback_force_does_not_override_flashing() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some("0.4.0"))
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":true,\"ok\":true}")
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "session.list",
            "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"FLASHING\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false}]}",
        );
    let (rc, out, _) = t.run(&["setup", "--rollback", "--force"]);
    assert_eq!(rc, 2);
    assert_refused_untouched(
        &t,
        &json(&out),
        "rollback",
        "FLASHING_BUSY",
        CURRENT_VERSION,
    );
}

#[test]
fn update_force_does_not_override_file_transfer() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "session.list",
            "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"READY\",\"foreground_busy\":true,\"outstanding_commands\":1,\"interactive_session_id\":null,\"recovering\":false}]}",
        );
    let (rc, out, _) = t.run_from_bundle(&["setup", "--force"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_refused_untouched(&t, &j, "update", "SESSION_BUSY", "0.4.0");
    assert_eq!(j["busy"][0]["com"], "COM0");
}

#[test]
fn rollback_force_does_not_override_file_transfer() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some("0.4.0"))
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "session.list",
            "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"READY\",\"foreground_busy\":true,\"outstanding_commands\":1,\"interactive_session_id\":null,\"recovering\":false}]}",
        );
    let (rc, out, _) = t.run(&["setup", "--rollback", "--force"]);
    assert_eq!(rc, 2);
    assert_refused_untouched(&t, &json(&out), "rollback", "SESSION_BUSY", CURRENT_VERSION);
}

#[test]
fn update_file_push_after_last_probe() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", true, true)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "session.list", IDLE_LIST)
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "daemon.handoff_stop",
            "{\"ok\":false,\"error_code\":\"SESSION_BUSY\",\"busy\":[{\"com\":\"COM0\",\"state\":\"READY\",\"foreground_busy\":true,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false,\"ops\":[\"file.push\"]}]}",
        );
    let (rc, out, err) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert!(err.starts_with("serialwrap: setup failed: SESSION_BUSY: "));
    assert_handoff_refused(&t, &j, "update", "SESSION_BUSY", "0.4.0");
    assert_eq!(j["busy"][0]["ops"][0], "file.push");
    assert_eq!(rpc_params(&t, "daemon.handoff_stop")["reason"], "update");
}

#[test]
fn update_flash_races_prepare() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", true, true)
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some("0.4.0"))
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "session.list", IDLE_LIST)
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "daemon.handoff_stop",
            "{\"ok\":false,\"error_code\":\"FLASHING_BUSY\",\"busy\":[{\"com\":\"COM0\",\"state\":\"FLASHING\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false,\"ops\":[\"flash\"]}]}",
        );
    let (rc, out, _) = t.run(&["setup", "--rollback", "--force"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_handoff_refused(&t, &j, "rollback", "FLASHING_BUSY", CURRENT_VERSION);
    assert_eq!(rpc_params(&t, "daemon.handoff_stop")["reason"], "rollback");
}

#[test]
fn update_handoff_unsupported_daemon_refuses_without_stop() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", true, true)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "session.list", IDLE_LIST)
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "daemon.handoff_stop",
            "{\"ok\":false,\"error_code\":\"METHOD_NOT_FOUND\"}",
        );
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (
            s(&j, "error_code"),
            s(&j, "phase"),
            s(&j, "probe"),
            s(&j, "handoff_outcome")
        ),
        (
            "METHOD_NOT_FOUND",
            "update_safety_check",
            "daemon.handoff_stop",
            "refused"
        )
    );
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.stop"));
    assert!(!t.calls().iter().any(|c| c.get(1).map(String::as_str) == Some("/End")));
}

#[test]
fn pairing_failure_after_switch_reverts_to_complete_previous() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_new_daemon_reporting_version("0.4.0");
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_start_and_verify", "pairing_mismatch")
    );
    assert!(b(&dict(&j, "update"), "reverted"), "{out}");
    let cur = sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap();
    assert_eq!(cur.bundle_version, "0.4.0");
    assert_eq!(
        t.entry_bytes("serialwrap.exe"),
        t.version_bytes("0.4.0", "bin/serialwrap.exe")
    );
    assert!(t.backup_dir_of(&j).join("failure.json").exists());
    assert!(!t.root().root.join("install-journal.json").exists());
}

#[test]
fn revert_rehands_daemon_that_appears_after_registration_restore() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_restart_on_failure()
        .with_new_daemon_reporting_version("0.4.0")
        .with_instance_appears_at(
            "restore_supervisor_and_daemon:after_registration",
            6161,
            &[],
        );
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    assert!(b(&dict(&json(&out), "update"), "reverted"), "{out}");
    assert_eq!(handoffs(&t), 3, "恢復註冊後出現的 daemon 必須先重新交接");
    let events = t.event_order();
    assert!(
        events.index_of_nth("rpc:daemon.handoff_stop", 2)
            < events.index_of_nth("service:release_autostart:true", 1),
        "新 daemon 的交接必須先於解除 hold"
    );
    assert_eq!(
        sw_cli::install_layout::read_current(&t.root())
            .unwrap()
            .unwrap()
            .bundle_version,
        "0.4.0"
    );
    assert_eq!(t.service().hold_state_now(), HoldState::NotHeld);
}

#[test]
fn journal_persists_original_snapshot_before_disable() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_crash_at("stop_supervisor:before_effect");
    let cfg0 = t.config_bytes();
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    assert!(acts(&t).is_empty(), "crash 點之前不得有任何停用");
    let j = t.journal_json().expect("停用前 journal 必須已落盤");
    assert_eq!(j["step"], "stop_supervisor");
    let o = &j["original"];
    assert_eq!(o["current"]["bundle_version"], "0.4.0");
    assert_eq!(
        (
            &o["supervisor"]["mode"],
            &o["supervisor"]["enabled"],
            &o["supervisor"]["running"]
        ),
        (
            &serde_json::json!("windows-task"),
            &serde_json::json!(true),
            &serde_json::json!(true)
        )
    );
    assert_eq!(o["daemon"]["id"]["pid"], 4242);
    assert_eq!(o["daemon_start"], "supervised");
    assert_eq!(
        o["entries"][0]["sha256"],
        sha256_hex(&t.version_bytes("0.4.0", "bin/serialwrap.exe"))
    );
    assert_eq!(o["config_sha256"], sha256_hex(&cfg0));
    assert!(j["backup_dir"].is_null() && j["backup_manifest_sha256"].is_null());
    let sdir = std::path::PathBuf::from(j["snapshot_dir"].as_str().unwrap());
    assert!(
        sdir.join("registered.task.xml").exists()
            && sdir.join("config.yaml").exists()
            && sdir.join("entries.json").exists()
    );
}

#[test]
fn journal_recovery_rejects_missing_or_mismatched_snapshot_without_side_effects() {
    let mut damages = vec![
        ("missing", "snapshot_missing"),
        ("mismatch", "snapshot_mismatch"),
        ("config-content", "config_ownership_unknown"),
    ];
    if std::path::MAIN_SEPARATOR == '/' {
        damages.extend([
            ("config-ctime", "config_ownership_unknown"),
            ("config-rewrite", "config_ownership_unknown"),
        ]);
    }

    for (damage, expected_reason) in damages {
        let t = TestEnv::windows()
            .with_install_root()
            .with_installed("0.4.0")
            .with_current("0.4.0", None)
            .with_bundle(CURRENT_VERSION)
            .with_config("supervision_mode: windows-task\n")
            .with_supervisor_state("windows-task", true, true)
            .with_idle_daemon(TestEnv::win_endpoint(), 4242)
            .with_new_daemon_reporting_version("0.4.0")
            .with_crash_at("stop_supervisor:before_effect");
        assert_eq!(t.run_from_bundle(&["setup"]).0, 137, "{damage}");

        let journal_path = t.root().root.join("install-journal.json");
        let journal_before = std::fs::read(&journal_path).expect("journal must exist");
        let journal = serde_json::from_slice::<serde_json::Value>(&journal_before).unwrap();
        let snapshot_dir = std::path::PathBuf::from(journal["snapshot_dir"].as_str().unwrap());
        if damage == "missing" {
            std::fs::remove_dir_all(&snapshot_dir).expect("remove snapshot");
        } else if damage == "mismatch" {
            std::fs::write(snapshot_dir.join("config.yaml"), b"tampered: true\n")
                .expect("tamper snapshot");
        } else if damage == "config-content" {
            std::fs::write(t.config_path(), b"supervision_mode: externally-changed\n")
                .expect("tamper transaction config");
        } else if damage == "config-rewrite" {
            let config_path = t.config_path();
            let bytes_before = std::fs::read(&config_path).expect("read config before rewrite");
            let before = sw_pal::fs_ops::file_metadata_fingerprint(&config_path, true)
                .expect("stat config before rewrite")
                .expect("POSIX metadata fingerprint");
            std::thread::sleep(std::time::Duration::from_millis(10));
            std::fs::write(&config_path, &bytes_before).expect("rewrite unchanged config externally");

            let after = sw_pal::fs_ops::file_metadata_fingerprint(&config_path, true)
                .expect("stat config after rewrite")
                .expect("POSIX metadata fingerprint");
            assert_eq!(std::fs::read(&config_path).unwrap(), bytes_before, "外部同內容重寫不得改內容");
            for field in ["uid", "gid", "mode"] {
                assert_eq!(fingerprint_field(&after, field), fingerprint_field(&before, field), "外部同內容重寫不得改 {field}");
            }
            for field in ["mtime", "ctime"] {
                assert_ne!(fingerprint_field(&after, field), fingerprint_field(&before, field), "外部同內容重寫須改 {field}");
            }
        } else {
            let config_path = t.config_path();
            let bytes_before = std::fs::read(&config_path).expect("read config before metadata change");
            let before = sw_pal::fs_ops::file_metadata_fingerprint(&config_path, true)
                .expect("stat config before metadata change")
                .expect("POSIX metadata fingerprint");
            let mode = u32::from_str_radix(fingerprint_field(&before, "mode").unwrap(), 8).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
            for mode in [mode ^ 0o100, mode] {
                // 不得 fork 子行程（例如 Command::new("chmod")）：子行程在 exec 前持有本測試行程所有 fd 的複本，
                // 會讓並行測試剛 close 的 `.install.lock` flock 延後釋放，rollback_twice_rolls_forward 等測試在
                // FakeClock 下瞬間耗盡取鎖重試而回 install_lock TIMEOUT。改用同行程的 set_permissions（chmod(2)）。
                sw_pal::fakes::real_fs()
                    .set_mode(&config_path, mode)
                    .expect("set_permissions on isolated config fixture");
            }

            let after = sw_pal::fs_ops::file_metadata_fingerprint(&config_path, true)
                .expect("stat config after metadata change")
                .expect("POSIX metadata fingerprint");
            assert_eq!(std::fs::read(&config_path).unwrap(), bytes_before, "外部中繼資料變更不得改內容");
            for field in ["uid", "gid", "mode", "mtime"] {
                assert_eq!(fingerprint_field(&after, field), fingerprint_field(&before, field), "外部中繼資料變更不得改 {field}");
            }
            assert_ne!(fingerprint_field(&after, "ctime"), fingerprint_field(&before, "ctime"));
        }
        let requests_before_recovery = t.rpc().requests().len();
        let actions_before_recovery = acts(&t);

        let recovered = t.recover().expect("residual journal");
        if matches!(damage, "config-ctime" | "config-rewrite") {
            assert!(recovered.ok, "{damage}: 時間戳變更不屬於授權指紋：{recovered:?}");
            assert!(!recovered.journal_kept, "{damage}: 合法的同內容 config 寫回應完成復原");
            assert!(t.journal_json().is_none(), "{damage}: 完成復原後須清除 journal");
            continue;
        }
        assert!(!recovered.ok, "{damage}: {recovered:?}");
        assert!(recovered.journal_kept, "{damage}: journal must remain");
        assert_eq!(recovered.reason.as_deref(), Some(expected_reason));
        assert_eq!(std::fs::read(&journal_path).unwrap(), journal_before, "{damage}: journal bytes changed");
        assert_eq!(acts(&t), actions_before_recovery, "{damage}: recovery must not mutate supervisor state");
        assert_eq!(t.rpc().requests().len(), requests_before_recovery, "{damage}: recovery must not send RPCs");
    }
}

fn fingerprint_field<'a>(fingerprint: &'a str, name: &str) -> Option<&'a str> {
    fingerprint
        .split(';')
        .find_map(|field| field.strip_prefix(name)?.strip_prefix('='))
}

#[test]
fn journal_recovery_restarts_original_on_demand_daemon_after_stop() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_config("supervision_mode: on-demand\n")
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch("health.status", "{\"ok\":true,\"pid\":5252,\"version\":\"0.4.0\",\"wal\":{\"healthy\":true}}")
        .with_crash_at("confirm_released:after_effect");
    let (cfg0, cur0) = (t.config_bytes(), std::fs::read(t.root().current_file).unwrap());
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    assert!(t.rpc().requests().iter().any(|r| r.1 == "daemon.handoff_stop"));
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.stop"));
    let mut t = t;
    t.clear_crash();
    let t = t.with_new_daemon_reporting_version("0.4.0");
    let rec = t.recover().expect("殘留 journal");
    assert!(rec.ok, "{:?}", rec.reason);
    assert_eq!(
        (rec.from_step, rec.backup_used, rec.journal_kept),
        ("confirm_released", false, false)
    );
    let sp = t.process().spawns();
    assert_eq!(sp.len(), 1, "停止前 daemon 健康在跑 → 必須還原 running");
    assert!(!sp[0].1.is_empty(), "啟動舊 daemon 必須傳入載入後的完整環境");
    assert_eq!(
        std::path::Path::new(&sp[0].0[0]),
        t.root().bin.join("serialwrapd.exe"),
        "以舊穩定入口啟動"
    );
    assert_eq!(rec.restored["daemon_version"], "0.4.0");
    assert!(acts(&t).is_empty(), "on-demand 不得動監管");
    assert_back_to_original(&t, &cfg0, &cur0);
}

#[test]
fn journal_recovery_restores_original_enabled_and_running_windows_task() {
    for (enabled, running) in [(true, true), (true, false), (false, false)] {
        let mut t = TestEnv::windows()
            .with_install_root()
            .with_installed("0.4.0")
        .with_current("0.4.0", None)
            .with_bundle(CURRENT_VERSION)
            .with_supervisor_state("windows-task", enabled, running);
        if running {
            t = t.with_idle_daemon(TestEnv::win_endpoint(), 4242);
        }
        t = t.with_new_daemon_reporting_version("0.4.0");
        let mut t = t.with_crash_at("confirm_released:after_effect");
        assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
        let before = acts(&t).len();
        t.clear_crash();
        let rec = t.recover().unwrap();
        assert!(rec.ok, "enabled={enabled} running={running}: {:?}", rec.reason);
        let after: Vec<String> = acts(&t)[before..].to_vec();
        assert_eq!(
            after.iter().any(|a| a == "set_enabled:true"),
            enabled,
            "enabled 必須回到快照值（原為 disabled 者不得被啟用）"
        );
        assert_eq!(
            after.iter().filter(|a| a.as_str() == "start").count(),
            running as usize,
            "running 必須回到快照值"
        );
        if running {
            assert!(
                t.event_order().index_of("service:set_enabled:true")
                    < t.event_order().index_of("service:start")
            );
        }
        assert_eq!(
            (
                &rec.restored["supervisor"]["enabled"],
                &rec.restored["supervisor"]["running"]
            ),
            (&serde_json::json!(enabled), &serde_json::json!(running))
        );
        assert!(t.journal_json().is_none());
    }
}

#[test]
fn journal_recovery_backup_started_never_uses_partial_backup() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_crash_at("backup_started:after_config_copy");
    let (cfg0, cur0) = (t.config_bytes(), std::fs::read(t.root().current_file).unwrap());
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    let j = t.journal_json().unwrap();
    assert_eq!(j["step"], "backup_started");
    assert!(j["backup_manifest_sha256"].is_null());
    let bdir = std::path::PathBuf::from(j["backup_dir"].as_str().unwrap());
    assert!(!bdir.exists(), "未提交的備份只能在 *.partial");
    let mut t = t;
    t.clear_crash();
    let t = t.with_new_daemon_reporting_version("0.4.0");
    let rec = t.recover().unwrap();
    assert!(rec.ok);
    assert_eq!((rec.from_step, rec.backup_used), ("backup_started", false));
    let registration_calls = t.calls().into_iter().filter(|call| call.join(" ").contains("/Create /XML")).collect::<Vec<_>>();
    assert!(
        // 以路徑元件比對（Windows 原生為 `\\` 分隔）：/XML 參數必須是 journal snapshot 內的 held XML。
        registration_calls.iter().all(|call| call.iter().any(|arg| {
            std::path::Path::new(arg).ends_with("install-journal.snapshot/registered.task.held.xml")
        })),
        "只能使用完整 journal snapshot 還原註冊，不得引用未完成備份：{registration_calls:?}"
    );
    assert!(
        std::path::PathBuf::from(format!("{}.incomplete", bdir.display())).exists(),
        "partial 備份改名保留為證據"
    );
    assert!(!bdir.exists());
    assert!(acts(&t).iter().any(|a| a == "start"));
    assert_back_to_original(&t, &cfg0, &cur0);
}

#[test]
fn switch_never_starts_before_backup_committed() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_crash_at("entries_switching:before_effect");
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    let j = t.journal_json().unwrap();
    assert_eq!(j["step"], "entries_switching");
    let bdir = std::path::PathBuf::from(j["backup_dir"].as_str().unwrap());
    let m = std::fs::read(bdir.join("manifest.json")).expect("切換前備份必須已提交");
    assert_eq!(j["backup_manifest_sha256"], sha256_hex(&m));
    assert!(!std::path::PathBuf::from(format!("{}.partial", bdir.display())).exists());
    assert_eq!(
        t.entry_bytes("serialwrap.exe"),
        t.version_bytes("0.4.0", "bin/serialwrap.exe"),
        "entries_switching 前入口不得變動"
    );
}

#[test]
fn journal_recovery_with_unverifiable_backup_keeps_journal() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_crash_at("entries_switching:after_first_rename");
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    let bdir = std::path::PathBuf::from(
        t.journal_json().unwrap()["backup_dir"]
            .as_str()
            .unwrap()
            .to_owned(),
    );
    t.write_file(&bdir.join("config.yaml"), b"tampered\n");
    let (j0, before) = (t.journal_bytes().unwrap(), acts(&t).len());
    let mut t = t;
    t.clear_crash();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let o = json(&out);
    assert_eq!(
        (s(&o, "error_code"), s(&o, "phase"), s(&o, "reason")),
        ("INTERNAL_ERROR", "install_recover", "backup_incomplete")
    );
    assert_eq!(o["recovered_journal"]["journal_kept"], true);
    assert_eq!(
        t.journal_bytes().unwrap(),
        j0,
        "復原失敗時 journal 必須逐位元組保留"
    );
    assert_eq!(acts(&t).len(), before, "fail-closed：不得啟動任何版本");
    assert!(t.process().spawns().is_empty());
    assert!(
        t.calls().iter().all(|c| !c.join(" ").contains("/Create /XML")),
        "不得以未驗證備份還原"
    );
}

#[test]
fn journal_recovery_failure_keeps_journal_and_skips_op() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_config("supervision_mode: on-demand\n")
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_crash_at("confirm_released:after_effect");
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    let j0 = t.journal_bytes().unwrap();
    let mut t = t;
    t.clear_crash();
    let t = t.with_spawn_exits(1);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let o = json(&out);
    assert_eq!(
        (s(&o, "error_code"), s(&o, "phase")),
        ("DAEMON_EXITED", "install_recover")
    );
    assert_eq!(o["recovered_journal"]["ok"], false);
    assert_eq!(t.journal_bytes().unwrap(), j0);
    assert!(o.get("update").is_none(), "復原失敗不得繼續本次 update");
    assert_eq!(
        t.rpc()
            .requests()
            .iter()
            .filter(|r| r.1 == "daemon.handoff_stop")
            .count(),
        1,
        "不得再跑一次 update 的停止流程"
    );
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.stop"));
    assert_eq!(
        sw_cli::install_layout::read_current(&t.root())
            .unwrap()
            .unwrap()
            .bundle_version,
        "0.4.0"
    );
}

#[test]
fn revert_refuses_while_new_daemon_pushing() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version("0.4.0")
        .with_new_daemon_handoff_script(&[BUSY_PUSH]);
    let (cfg0, cur0) = (t.config_bytes(), std::fs::read(t.root().current_file).unwrap());
    let (rc, out, err) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    assert!(err.starts_with("serialwrap: setup failed: INTERNAL_ERROR: "));
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_start_and_verify", "pairing_mismatch")
    );
    let u = &j["update"];
    assert_eq!(
        (&u["reverted"], &u["revert_pending"]),
        (&serde_json::json!(false), &serde_json::json!(true))
    );
    let re = &u["revert_error"];
    assert_eq!(
        (
            re["error_code"].as_str(),
            re["phase"].as_str(),
            re["handoff"].as_str()
        ),
        (
            Some("SESSION_BUSY"),
            Some("update_revert"),
            Some("refused")
        )
    );
    assert_eq!(re["busy"][0]["ops"][0], "file.push");
    assert_eq!(
        handoffs(&t),
        2,
        "步驟 3 停舊版 1 次＋步驟 7 停新版 1 次，不重試"
    );
    assert_eq!(
        rpc_params_nth(&t, "daemon.handoff_stop", 1)["reason"],
        "revert"
    );
    let o = t.event_order();
    assert!(
        o.index_of("service:start")
            < o.index_of_nth("rpc:daemon.handoff_stop", 1),
        "交接對象是步驟 6 啟動的新版"
    );
    assert!(
        o.index_of_nth("rpc:daemon.handoff_stop", 1)
            < o.index_of_nth("service:release_autostart:true", 1),
        "拒絕後撤銷 autostart hold 並還原 enabled"
    );
    assert_revert_deferred_untouched(&t, None, CURRENT_VERSION);
    assert_eq!(
        t.journal_json().unwrap()["step"],
        "start_and_verify",
        "交接被拒前不得推進到 revert_to_previous"
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(t.backup_dir_of(&j).join("failure.json")).unwrap()
        )
        .unwrap()["revert_deferred"],
        true
    );
    let rec = t.recover().expect("殘留 journal");
    assert!(rec.ok, "{:?}", rec.reason);
    assert_eq!(
        (rec.from_step, rec.backup_used),
        ("start_and_verify", true)
    );
    assert_eq!(handoffs(&t), 3);
    assert_eq!(
        rpc_params_nth(&t, "daemon.handoff_stop", 2)["reason"],
        "revert"
    );
    assert!(methods(&t).iter().all(|m| m != "daemon.stop"));
    assert_back_to_original(&t, &cfg0, &cur0);
    assert_eq!(
        t.rpc_now(TestEnv::win_endpoint(), "health.status")["version"],
        "0.4.0"
    );
}

#[test]
fn journal_recovery_refuses_while_new_daemon_flashing() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_crash_at("start_and_verify:after_effect");
    let (cfg0, cur0) = (t.config_bytes(), std::fs::read(t.root().current_file).unwrap());
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    let mut t = t;
    t.clear_crash();
    let grant = format!(r#"{{"ok":true,"stopping":true,"handoff_token":"{}"}}"#, &sha256_hex("handoff-recovery-4242")[..32]);
    t.rpc().respond_seq(TestEnv::win_endpoint(), "daemon.handoff_stop", &[BUSY_FLASH, BUSY_FLASH, &grant]);
    let j0 = t.journal_bytes().unwrap();
    assert_eq!(t.journal_json().unwrap()["step"], "start_and_verify");
    let h0 = handoffs(&t);
    let rec = t.recover().unwrap();
    assert!(!rec.ok && rec.journal_kept, "{rec:?}");
    assert_eq!(
        (rec.from_step, rec.error_code),
        ("start_and_verify", Some("FLASHING_BUSY"))
    );
    assert_eq!(
        (
            &rec.detail["handoff"],
            &rec.detail["busy"][0]["ops"][0]
        ),
        (
            &serde_json::json!("refused"),
            &serde_json::json!("flash")
        )
    );
    assert_eq!(handoffs(&t), h0 + 1);
    assert_eq!(
        rpc_params_nth(&t, "daemon.handoff_stop", h0)["reason"],
        "revert"
    );
    assert_revert_deferred_untouched(&t, Some(&j0), CURRENT_VERSION);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let o = json(&out);
    assert_eq!(
        (s(&o, "error_code"), s(&o, "phase")),
        ("FLASHING_BUSY", "install_recover")
    );
    assert_eq!(
        (
            &o["recovered_journal"]["ok"],
            &o["recovered_journal"]["journal_kept"]
        ),
        (&serde_json::json!(false), &serde_json::json!(true))
    );
    assert_eq!(o["recovered_journal"]["detail"]["handoff"], "refused");
    assert!(o.get("update").is_none(), "復原未完成不得繼續本次 update");
    assert_revert_deferred_untouched(&t, Some(&j0), CURRENT_VERSION);
    let rec = t.recover().unwrap();
    assert!(rec.ok, "{:?}", rec.reason);
    assert!(methods(&t).iter().all(|m| m != "daemon.stop"));
    assert!(
        !t.calls()
            .iter()
            .any(|c| c.get(1).map(String::as_str) == Some("/End")),
        "閒置新版正常結束時不得硬停"
    );
    assert_back_to_original(&t, &cfg0, &cur0);
}

#[test]
fn update_interrupt_injection_every_point_recovers_to_previous() {
    for point in CRASH_POINTS {
        let t = TestEnv::windows()
            .with_install_root()
            .with_installed("0.4.0")
        .with_current("0.4.0", None)
            .with_bundle(CURRENT_VERSION)
            .with_supervisor_state("windows-task", true, true)
            .with_idle_daemon(TestEnv::win_endpoint(), 4242)
            .with_new_daemon_reporting_version(CURRENT_VERSION)
            .with_crash_at(point);
        let t = if point.starts_with("revert_to_previous:") {
            t.with_new_daemon_reporting_version("0.4.0")
        } else {
            t
        };
        let (cfg0, cur0) = (t.config_bytes(), std::fs::read(t.root().current_file).unwrap());
        assert_eq!(t.run_from_bundle(&["setup"]).0, 137, "{point}");
        let mut t = t;
        t.clear_crash();
        let t = t.with_new_daemon_reporting_version("0.4.0");
        let current_status = health_status(5252, CURRENT_VERSION, true);
        let t = if *point == "start_and_verify:after_effect" || *point == "start_and_verify:started" {
            t.with_rpc_after_relaunch_seq("health.status", &[
                current_status.as_str(),
                "{\"ok\":true,\"pid\":5252,\"version\":\"0.4.0\",\"wal\":{\"healthy\":true}}",
            ])
        } else {
            t
        };
        match t.recover() {
            None => assert!(
                point.starts_with("lock:")
                    || point.starts_with("verify:")
                    || point.starts_with("safety_check:")
                    || *point == "revert_to_previous:after_effect",
                "{point}: 未完成的復原必須留下 journal"
            ),
            Some(rec) => assert!(rec.ok, "{point}: {rec:?}"),
        }
        assert_back_to_original(&t, &cfg0, &cur0);
        let st = t.service().query_now();
        assert_eq!(
            (st.enabled, st.running),
            (Some(true), true),
            "{point}: 監管必須回到原始 enabled／running"
        );
        assert_eq!(
            t.rpc_now(TestEnv::win_endpoint(), "health.status")["version"],
            "0.4.0",
            "{point}"
        );
        assert!(
            t.rpc().requests().iter().all(|r| r.1 != "daemon.stop"),
            "{point}: update、步驟 7 回退與 journal 復原皆不得送一般 daemon.stop（R2-F6）"
        );
    }
}

#[test]
fn crash_points_cover_every_journal_step() {
    for step in [
        "lock",
        "verify",
        "safety_check",
        "snapshot_taken",
        "stop_supervisor",
        "confirm_released",
        "backup_started",
        "backup_complete",
        "entries_switching",
        "start_and_verify",
        "revert_to_previous",
    ] {
        for edge in ["before_effect", "after_effect"] {
            assert!(
                CRASH_POINTS.contains(&format!("{step}:{edge}").as_str()),
                "{step}:{edge}"
            );
        }
    }
    assert!(
        CRASH_POINTS.contains(&"backup_started:after_config_copy")
            && CRASH_POINTS.contains(&"entries_switching:after_first_rename")
    );
    assert!(
        CRASH_POINTS.contains(&"start_and_verify:started"),
        "R2-F6：新版已對外服務、驗收前的中斷點"
    );
}

#[test]
fn update_systemd_exit1_after_handoff_not_relaunched() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_restart_on_failure()
        .with_daemon_exit_code_after_handoff(1)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_gone_handoff_event();
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(json(&out)["update"]["to_version"], CURRENT_VERSION);
    let o = t.event_order();
    assert!(
        o.index_of("journal:stop_supervisor")
            < o.index_of("service:hold_autostart"),
        "hold 前 journal 已記 original.autostart"
    );
    assert!(
        o.index_of("service:hold_autostart")
            < o.index_of("rpc:daemon.handoff_stop"),
        "交接前必須先抑制拉起（§12.1 步驟 3）"
    );
    assert!(
        o.index_of("journal:entries_switching")
            < o.index_of("service:release_autostart:true"),
        "切換完成前 hold 不得撤銷"
    );
    assert!(
        o.index_of("service:release_autostart:true")
            < o.index_of("service:start"),
        "撤銷 hold 後才由 updater 自己啟動新版"
    );
    assert!(
        o.index_of("rpc:daemon.handoff_stop#gone") < o.index_of("service:start"),
        "正式 update 編排必須先確認舊 daemon 退出，才能啟動新版"
    );
    assert_eq!(
        o.count_prefix("service:relaunch:"),
        0,
        "exit 1 後不得被 Restart=on-failure 拉起"
    );
    assert!(t.service().relaunches().is_empty());
    assert!(acts(&t).iter().all(|a| a != "hard_stop"), "不得硬停");
    assert_eq!(
        acts(&t).iter().filter(|a| a.as_str() == "start").count(),
        1,
        "只有步驟 6 啟動新版一次"
    );
    assert_eq!(handoffs(&t), 1);
    assert!(methods(&t).iter().all(|m| m != "daemon.stop"));
    assert_eq!(
        t.service().hold_state_now(),
        HoldState::NotHeld,
        "完成後必須恢復原設定"
    );
    let st = t.service().query_now();
    assert_eq!((st.enabled, st.running), (Some(true), true));
    let steps = json(&out)["update"]["steps"].as_array().unwrap().clone();
    let ss = steps.iter().find(|x| x["step"] == "stop_supervisor").unwrap();
    assert_eq!(ss["detail"]["autostart_hold"]["kind"], "systemd_dropin");
    assert_eq!(ss["detail"]["autostart_hold"]["prior_restart"], "on-failure");
    assert_eq!(
        sw_cli::install_layout::read_current(&t.root())
            .unwrap()
            .unwrap()
            .bundle_version,
        CURRENT_VERSION
    );
}

#[test]
fn update_windows_task_exit1_after_handoff_not_relaunched() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_restart_on_failure()
        .with_daemon_exit_code_after_handoff(1)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0, "{out}");
    let o = t.event_order();
    assert_eq!(o.count_prefix("service:relaunch:"), 0);
    assert!(o.index_of("service:install") < o.index_of("service:release_autostart:true"));
    let xml = String::from_utf16(&utf16le_body(
        &std::fs::read(t.root().supervisor.join("serialwrap.task.xml")).unwrap(),
    ))
    .unwrap();
    assert!(
        xml.contains("<AllowStartOnDemand>true</AllowStartOnDemand>\r\n    <Enabled>false</Enabled>"),
        "hold 期間以停用狀態註冊"
    );
    assert!(acts(&t).iter().all(|a| a != "hard_stop"));
    assert_eq!(t.service().hold_state_now(), HoldState::NotHeld);
}

#[test]
fn update_relaunched_instance_during_backup_rehandoff_refuses_flash() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_config("supervision_mode: on-demand\n")
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_instance_appears_at("backup_started:after_config_copy", 5151, &["flash"]);
    let (cfg0, cur0) = (t.config_bytes(), std::fs::read(t.root().current_file).unwrap());
    let (rc, out, err) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    assert!(err.starts_with("serialwrap: setup failed: FLASHING_BUSY: "), "out={out} err={err}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "handoff")),
        ("FLASHING_BUSY", "update_confirm_released", "refused")
    );
    assert_eq!(
        (j["relaunched"]["pid"].as_i64(), j["busy"][0]["ops"][0].as_str()),
        (Some(5151), Some("flash"))
    );
    assert_eq!(handoffs(&t), 2, "舊實例 1 次＋新實例 1 次（新 token）");
    assert_eq!(
        (
            rpc_params_nth(&t, "daemon.handoff_stop", 0)["reason"].as_str(),
            rpc_params_nth(&t, "daemon.handoff_stop", 1)["reason"].as_str()
        ),
        (Some("update"), Some("update"))
    );
    assert!(methods(&t).iter().all(|m| m != "daemon.stop"));
    assert!(t.process().spawns().is_empty(), "不得啟動任何版本");
    assert_eq!(
        t.rpc_now(TestEnv::win_endpoint(), "health.status")["pid"],
        5151,
        "新實例繼續服務、flash 未被截斷"
    );
    let o = t.event_order();
    assert_eq!(o.count_prefix("journal:entries_switching"), 0, "切換從未開始");
    assert_eq!(o.count_prefix("service:"), 0, "on-demand 沒有 supervisor，不呼叫 service API");
    assert!(!t.autostart_lock_held(), "autostart.lock 已釋放");
    assert_back_to_original(&t, &cfg0, &cur0);
}

#[test]
fn journal_recovery_releases_persistent_systemd_hold() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_restart_on_failure()
        .with_crash_at("backup_complete:after_effect");
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    assert_eq!(
        t.service().hold_state_now(),
        HoldState::Held,
        "updater 被殺後 hold 仍有效"
    );
    assert_eq!(
        t.service()
            .action(&SupervisionMode::SystemdUser, ServiceAction::Start, false)
            .ok,
        false,
        "RefuseManualStart：外部 start 被拒"
    );
    assert!(t.service().relaunches().is_empty());
    let mut t = t;
    t.clear_crash();
    let t = t.with_new_daemon_reporting_version("0.4.0");
    let rec = t.recover().expect("殘留 journal");
    assert!(rec.ok, "{:?}", rec.reason);
    assert_eq!((rec.from_step, rec.backup_used), ("backup_complete", false));
    let o = t.event_order();
    assert!(
        o.index_of("service:release_autostart:true") < o.index_of_nth("service:start", 1),
        "先撤銷 hold 再還原 running"
    );
    assert_eq!(t.service().hold_state_now(), HoldState::NotHeld);
    assert_eq!(
        t.rpc_now(&sys_ep(&t), "health.status")["version"],
        "0.4.0"
    );
    assert!(t.journal_json().is_none());
}

#[test]
fn update_happy_path_steps_in_order() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    let step_names: Vec<&str> = j["update"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["step"].as_str().unwrap())
        .collect();
    assert_eq!(
        step_names,
        vec![
            "lock",
            "verify",
            "safety_check",
            "stop_supervisor",
            "confirm_released",
            "backup_and_switch",
            "start_and_verify"
        ]
    );
    assert_eq!(j["update"]["to_version"], CURRENT_VERSION);
    assert!(t.journal_json().is_none());
}

#[test]
fn update_lock_contention_no_side_effects() {
    let t = TestEnv::windows()
        .with_process()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_install_lock_holder();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("TIMEOUT", "install_lock"));
    assert!(t.rpc().requests().is_empty());
}

#[test]
fn update_lock_contention_does_not_recover_residual_journal() {
    let mut t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_crash_at("lock:after_effect");
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    let journal_before = t.journal_bytes().expect("中斷後應保留 journal");
    t.clear_crash();
    t.acquire_install_lock();

    let (rc, out, _) = t.run_from_bundle(&["setup"]);

    assert_eq!(rc, 2, "{out}");
    assert_eq!(s(&json(&out), "phase"), "install_lock");
    assert_eq!(t.journal_bytes().as_deref(), Some(journal_before.as_slice()));
}

#[test]
fn update_journal_persists_systemd_hold_plan_before_hold_side_effect() {
    let t = TestEnv::posix()
        .with_process()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_idle_daemon_default(4242)
        .with_supervisor_state("systemd-user", true, true)
        .with_command(
            &["systemctl", "--user", "show", "serialwrap", "-p", "Restart", "--value"],
            0,
            "on-failure\n",
            "",
        )
        .with_crash_at("stop_supervisor:after_hold");

    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);

    let journal = t.journal_json().expect("hold 中斷後 journal 必須存在");
    assert_eq!(s(&journal, "step"), "stop_supervisor");
    let original = dict(&journal, "original");
    let autostart = dict(original, "autostart");
    assert_eq!(s(autostart, "kind"), "systemd_dropin");
    assert!(s(autostart, "dropin_path").ends_with("serialwrap.service.d/90-serialwrap-update-hold.conf"));
    assert_eq!(s(autostart, "prior_restart"), "on-failure");
}

#[test]
fn update_verify_failed_no_side_effects() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION);
    t.write_file(&t.bundle_dir().join("bin").join("serialwrap"), b"tampered\n");
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase")),
        ("CHECKSUM_VERIFY_FAILED", "update_verify")
    );
    assert!(t.rpc().requests().is_empty());
    assert!(!t.root().versions.join(CURRENT_VERSION).exists());
}

#[test]
fn update_refuses_incompatible_state_schema() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION);
    let manifest_path = t.bundle_dir().join("release-manifest.json");
    let manifest = std::fs::read_to_string(&manifest_path)
        .unwrap()
        .replace("python-state-v0", "python-state-v1");
    t.write_file(&manifest_path, manifest.as_bytes());
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INVALID_ARGS", "update_verify", "state_schema_incompatible")
    );
    assert!(t.rpc().requests().is_empty());
}

#[test]
fn update_flashing_busy() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":true,\"ok\":true}")
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "session.list",
            "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"FLASHING\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false}]}",
        );
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase")),
        ("FLASHING_BUSY", "update_safety_check")
    );
    assert_eq!(
        s(&j, "message"),
        "flash 進行中，拒絕更新／回滾（--force 不適用，請待 flash 完成後重試）"
    );
}

#[test]
fn update_busy_background_command() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "session.list",
            "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"READY\",\"foreground_busy\":false,\"outstanding_commands\":2,\"interactive_session_id\":null,\"recovering\":false}]}",
        );
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&json(&out), "error_code"), s(&json(&out), "phase")),
        ("SESSION_BUSY", "update_safety_check")
    );
}

#[test]
fn update_busy_interactive_lease() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "session.list",
            "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"READY\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":\"L1\",\"recovering\":false}]}",
        );
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&json(&out), "error_code"), s(&json(&out), "phase")),
        ("SESSION_BUSY", "update_safety_check")
    );
}

#[test]
fn update_busy_recovering() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "session.list",
            "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"RECOVERING\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":true}]}",
        );
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    assert_eq!(
        (s(&json(&out), "error_code"), s(&json(&out), "phase")),
        ("SESSION_BUSY", "update_safety_check")
    );
}

#[test]
fn bc50_update_safety_stale_idle_session_refuses() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "session.list", r#"{"ok":true,"sessions":[{"com":"COM0","state":"READY","foreground_busy":false,"outstanding_commands":0,"interactive_session_id":null,"recovering":false,"stale":true,"stale_reason":"actor_unresponsive"}]}"#);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "probe")),
        ("INVALID_RESPONSE", "update_safety_check", "session.list"),
        "最後已知 READY 與閒置欄位不能成為更新許可"
    );
}

#[test]
fn update_safety_malformed_session_list_refuses() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "session.list", "{\"ok\":true}");
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "probe")),
        ("INVALID_RESPONSE", "update_safety_check", "session.list")
    );
}

#[test]
fn update_busy_appears_after_disable_aborts() {
    let t = TestEnv::windows()
        .with_config("supervision_mode: windows-task\n")
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "session.list", IDLE_LIST)
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "daemon.handoff_stop",
            "{\"ok\":false,\"error_code\":\"SESSION_BUSY\",\"busy\":[{\"com\":\"COM0\",\"state\":\"READY\",\"foreground_busy\":true,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false,\"ops\":[\"command.submit\"]}]}",
        );
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "handoff")),
        ("SESSION_BUSY", "update_safety_check", "refused")
    );
    assert!(t.event_order().index_of("service:release_autostart:true") > 0);
    assert_eq!(t.service().query_now().enabled, Some(true));
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.stop"));
    assert!(!t.calls().iter().any(|c| c.get(1).map(String::as_str) == Some("/End")));
    assert!(!t.root().root.join("install-journal.json").exists());
}

#[test]
fn update_handoff_recv_timeout_no_hard_stop() {
    let t = TestEnv::windows()
        .with_config("supervision_mode: windows-task\n")
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "session.list", IDLE_LIST)
        .with_rpc_recv_timeout(TestEnv::win_endpoint(), "daemon.handoff_stop");
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason"), s(&j, "handoff_outcome")),
        ("DEVICE_STILL_HELD", "update_safety_check", "daemon_presence_unknown", "unknown")
    );
    assert_eq!(j["pids"][0], 4242);
    assert!(j["hint"].as_str().unwrap().contains("serialwrap daemon status"));
    assert!(j["hint"].as_str().unwrap().contains("serialwrap daemon stop"));
    assert!(t.event_order().index_of("service:release_autostart:true") > 0);
    assert_eq!(t.service().query_now().enabled, Some(true));
    assert!(!t.calls().iter().any(|c| c.get(1).map(String::as_str) == Some("/End")));
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.stop"));
}

#[test]
fn update_handoff_malformed_grant_refuses() {
    let t = TestEnv::windows()
        .with_config("supervision_mode: windows-task\n")
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "session.list", IDLE_LIST)
        .with_rpc_ok(TestEnv::win_endpoint(), "daemon.handoff_stop", "{\"ok\":true,\"stopping\":true}");
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "probe")),
        ("INVALID_RESPONSE", "daemon.handoff_stop")
    );
    assert!(!t.calls().iter().any(|c| c.get(1).map(String::as_str) == Some("/End")));
}

#[test]
fn update_never_sends_plain_daemon_stop() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0, "{out}");
    assert!(methods(&t).iter().all(|m| m != "daemon.stop"));
    assert_eq!(handoffs(&t), 1);
    let j = json(&out);
    let ss = j["update"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["step"] == "stop_supervisor")
        .unwrap();
    assert!(ss["detail"].get("handoff_token").is_some());
}

#[test]
fn update_rpc_down_child_holds_com_blocks() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_rpc_refused(TestEnv::win_endpoint())
        .with_procs(vec![DaemonProc::win(4242, TestEnv::win_endpoint())]);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase")),
        ("DEVICE_STILL_HELD", "update_safety_check")
    );
    assert_eq!(j["pids"][0], 4242);
}

#[test]
fn update_identity_unknown_blocks() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"ok\":true,\"flashing\":false}")
        .with_rpc_ok(TestEnv::win_endpoint(), "session.list", IDLE_LIST);
    t.procs().fail();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase")),
        ("DEVICE_STILL_HELD", "update_safety_check")
    );
    assert_eq!(j["holder_unknown"], true);
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.stop"));
}

#[test]
fn update_force_does_not_override_interactive_or_recovering() {
    for (key, val) in [("interactive_session_id", "\"L1\""), ("state", "\"RECOVERING\"")] {
        let t = TestEnv::windows()
            .with_supervisor_state("windows-task", false, false)
            .with_install_root()
            .with_installed("0.4.0")
        .with_current("0.4.0", None)
            .with_bundle(CURRENT_VERSION)
            .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
            .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
            .with_rpc_ok(
                TestEnv::win_endpoint(),
                "session.list",
                &format!("{{\"ok\":true,\"sessions\":[{{\"com\":\"COM0\",\"{key}\":{val},\"foreground_busy\":false,\"outstanding_commands\":0,\"recovering\":false}}]}}"),
            );
        let (rc, out, _) = t.run_from_bundle(&["setup", "--force"]);
        assert_eq!(rc, 2);
        assert_eq!(
            (s(&json(&out), "error_code"), s(&json(&out), "phase")),
            ("SESSION_BUSY", "update_safety_check"),
            "{out}; requests={:?}",
            t.rpc().requests()
        );
        assert!(t.service().actions().is_empty());
        assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.stop"));
    }
}

#[test]
fn update_force_does_not_skip_identity_or_probe() {
    let t = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"ok\":true,\"flashing\":false}")
        .with_rpc_ok(TestEnv::win_endpoint(), "session.list", IDLE_LIST);
    t.procs().fail();
    let (rc, out, _) = t.run_from_bundle(&["setup", "--force"]);
    assert_eq!(rc, 2);
    assert_eq!(s(&json(&out), "error_code"), "DEVICE_STILL_HELD", "{out}");

    let t2 = TestEnv::windows()
        .with_supervisor_state("windows-task", false, false)
        .with_install_root()
        .with_installed("0.4.0")
        .with_bundle(CURRENT_VERSION)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"ok\":true,\"flashing\":false}")
        .with_rpc_recv_timeout(TestEnv::win_endpoint(), "session.list");
    let (rc2, out2, _) = t2.run_from_bundle(&["setup", "--force"]);
    assert_eq!(rc2, 2);
    assert_eq!(s(&json(&out2), "probe"), "session.list");
}

#[test]
fn update_force_recheck_after_disable_still_aborts() {
    let t = TestEnv::windows()
        .with_config("supervision_mode: windows-task\n")
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", "{\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "mcu.status", "{\"flashing\":false,\"ok\":true}")
        .with_rpc_ok(TestEnv::win_endpoint(), "session.list", IDLE_LIST)
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "daemon.handoff_stop",
            "{\"ok\":false,\"error_code\":\"SESSION_BUSY\",\"busy\":[{\"com\":\"COM0\",\"state\":\"READY\",\"foreground_busy\":true,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false,\"ops\":[\"command.submit\"]}]}",
        );
    let (rc, out, _) = t.run_from_bundle(&["setup", "--force"]);
    assert_eq!(rc, 2);
    assert_eq!(s(&json(&out), "error_code"), "SESSION_BUSY");
    assert!(acts(&t).iter().any(|a| a == "release_autostart:true"));
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.stop"));
    assert!(!t.calls().iter().any(|c| c.get(1).map(String::as_str) == Some("/End")));
}

#[test]
fn update_force_idle_same_result_as_without() {
    let t1 = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let (_, out1, _) = t1.run_from_bundle(&["setup"]);

    let t2 = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let (_, out2, _) = t2.run_from_bundle(&["setup", "--force"]);

    let j1 = json(&out1);
    let j2 = json(&out2);
    assert_eq!(j1["ok"], j2["ok"]);
    assert_eq!(
        j2["update"]["steps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["step"] == "safety_check")
            .unwrap()["detail"]["force_ignored"],
        true
    );
}

#[test]
fn update_windows_task_graceful_before_switch() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let (rc, _, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0);
    let o = t.event_order();
    assert!(o.index_of("service:hold_autostart") < o.index_of("rpc:daemon.handoff_stop"));
    assert!(methods(&t).iter().all(|m| m != "daemon.stop"));
    assert!(!t.calls().iter().any(|c| c.get(1).map(String::as_str) == Some("/End")));
}

#[test]
fn update_old_daemon_never_exits_aborts_without_switch() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_daemon_alive_forever(TestEnv::win_endpoint(), 4242);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase")),
        ("TIMEOUT", "update_confirm_released")
    );
    assert_eq!(t.service().hold_state_now(), HoldState::Held);
    assert_eq!(
        t.entry_bytes("serialwrap.exe"),
        t.version_bytes("0.4.0", "bin/serialwrap.exe")
    );
    let j_file = t.journal_json().unwrap();
    assert_eq!(j_file["step"], "confirm_released");
    assert!(!j_file["original"]["daemon"].is_null());
}

#[test]
fn update_tty_still_held_posix_aborts() {
    let base = TestEnv::posix();
    let endpoint = base.default_socket();
    let t = base
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_ok(&endpoint, "session.list", "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"READY\",\"attached_real_path\":\"/isolated/test-tty\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false}]}")
        .with_rpc_after_relaunch("session.list", "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"READY\",\"attached_real_path\":\"/isolated/test-tty\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false}]}");
    t.procs().set_serialwrapd_tty_holders(&[4242]);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase")),
        ("DEVICE_STILL_HELD", "update_confirm_released")
    );
    assert!(t.process().spawns().is_empty());
}

#[test]
fn s1mx6b2_real_systemd_update_hold_recovers_only_owned_dropin() {
    for with_xdg in [false, true] {
        let base = TestEnv::posix()
            .with_systemd(true)
            .with_real_service()
            .with_install_root()
            .with_installed("0.4.0")
            .with_current("0.4.0", None)
            .with_bundle(CURRENT_VERSION)
            .with_config("supervision_mode: systemd-user\n")
            .with_var("USER", "alice");
        let xdg = base.home().with_file_name("xdg-config");
        let base = if with_xdg {
            base.with_var("XDG_CONFIG_HOME", xdg.to_str().unwrap())
        } else {
            base
        };
        let mut t = base
            .with_command(
                &["systemctl", "--user", "is-active", "serialwrap"],
                3,
                "inactive\n",
                "",
            )
            .with_command(
                &["systemctl", "--user", "is-enabled", "serialwrap"],
                0,
                "enabled\n",
                "",
            )
            .with_command(
                &[
                    "systemctl",
                    "--user",
                    "show",
                    "serialwrap",
                    "-p",
                    "Restart",
                    "--value",
                ],
                0,
                "on-failure\n",
                "",
            )
            .with_command(
                &[
                    "systemctl",
                    "--user",
                    "show",
                    "serialwrap",
                    "-p",
                    "Restart",
                    "-p",
                    "RefuseManualStart",
                    "-p",
                    "UnitFileState",
                ],
                0,
                "Restart=no\nRefuseManualStart=yes\nUnitFileState=disabled\n",
                "",
            )
            .with_command(
                &[
                    "systemctl",
                    "--user",
                    "show",
                    "serialwrap",
                    "-p",
                    "Restart",
                    "-p",
                    "RefuseManualStart",
                ],
                0,
                "Restart=on-failure\nRefuseManualStart=no\n",
                "",
            )
            .with_crash_at("stop_supervisor:after_hold");
        let unit = t.home().join(".config/systemd/user/serialwrap.service");
        let expected = unit
            .parent()
            .unwrap()
            .join("serialwrap.service.d/90-serialwrap-update-hold.conf");
        let xdg_hold = xdg.join("systemd/user/serialwrap.service.d/90-serialwrap-update-hold.conf");
        let other = expected.with_file_name("10-owner.conf");
        let unit_bytes = b"[Service]\nRestart=on-failure\n";
        let sentinel = "# 擁有者的既有檔案，不屬於本次更新\n".as_bytes();
        t.write_file(&unit, unit_bytes);
        t.write_file(&other, sentinel);
        let (rc, out, _) = t.run_from_bundle(&["setup"]);
        assert_eq!(rc, 137, "{out}");
        let journal = t.journal_json().expect("中斷時 journal 必須已持久化");
        let planned = std::path::PathBuf::from(
            journal["original"]["autostart"]["dropin_path"]
                .as_str()
                .unwrap(),
        );
        assert_eq!(planned, expected);
        // 先從磁碟辨識真正寫入的檔案，恢復後檢查它，避免只檢查未曾存在的計畫路徑。
        let written = if expected.exists() {
            expected.clone()
        } else {
            xdg_hold.clone()
        };
        let dropin = std::fs::read_to_string(&written).expect("真實控制器須已寫入 drop-in");
        assert!(dropin.contains("Restart=no\n") && dropin.contains("RefuseManualStart=yes\n"));
        // 同名 XDG 檔在本次 hold 之後建立，用來驗證 recovery 不會刪除其他根目錄的檔案。
        if written != xdg_hold {
            t.write_file(&xdg_hold, sentinel);
        }
        t.clear_crash();
        let recovered = t.recover().expect("殘留 journal");
        assert!(recovered.ok, "{recovered:?}");
        assert!(
            !written.exists(),
            "恢復必須移除實際建立的 drop-in：{}",
            written.display()
        );
        assert_eq!(planned, written, "journal 計畫與實際 hold 必須一致");
        assert_eq!(std::fs::read(&xdg_hold).unwrap(), sentinel);
        assert_eq!(std::fs::read(&other).unwrap(), sentinel);
        assert_eq!(std::fs::read(&unit).unwrap(), unit_bytes);
        assert!(t.journal_json().is_none());
        assert!(t.calls().iter().any(|call| call
            == &vec![
                "systemctl",
                "--user",
                "show",
                "serialwrap",
                "-p",
                "Restart",
                "-p",
                "RefuseManualStart"
            ]));
    }
}

#[test]
fn s1mx6_unit_snapshot_restore_ignores_xdg() {
    for with_xdg in [false, true] {
        let base = TestEnv::posix();
        let passwd_fixture = base.passwd_home_fixture();
        let passwd_home = passwd_fixture.path().join("passwd-home");
        let xdg = base.home().with_file_name("xdg-config");
        let base = base.with_passwd_home(&passwd_home);
        let base = if with_xdg {
            base.with_var("XDG_CONFIG_HOME", &xdg.to_string_lossy())
        } else {
            base
        };
        let t = base
            .with_install_root()
            .with_installed("0.4.0")
            .with_current("0.4.0", None)
            .with_bundle(CURRENT_VERSION)
            .with_systemd(true)
            .with_var("USER", "alice")
            .with_supervisor_state("systemd-user", true, true)
            .with_idle_daemon_default(4242)
            .with_new_daemon_reporting_version(CURRENT_VERSION)
            .with_rpc_after_relaunch("health.status", "{\"ok\":false}");
        let home_unit = t.home().join(".config/systemd/user/serialwrap.service");
        let xdg_unit = xdg.join("systemd/user/serialwrap.service");
        let passwd_unit = passwd_home.join(".config/systemd/user/serialwrap.service");
        let original = b"[Service]\nExecStart=/home-unit-before-update\n";
        let xdg_bytes = b"[Service]\nExecStart=/xdg-unit-must-not-change\n";
        let passwd_bytes = b"[Service]\nExecStart=/passwd-unit-must-not-change\n";
        t.write_file(&home_unit, original);
        t.write_file(&xdg_unit, xdg_bytes);
        t.write_file(&passwd_unit, passwd_bytes);

        let (rc, out, _) = t.run_from_bundle(&["setup"]);
        assert_eq!(rc, 2, "XDG 已設定={with_xdg}：{out}");
        let response = json(&out);
        assert_eq!(s(&response, "reason"), "health_failed", "{out}");
        assert!(b(&dict(&response, "update"), "reverted"), "{out}");
        let backup = t.backup_dir_of(&response);
        assert_eq!(
            std::fs::read(backup.join("registered.unit")).unwrap(),
            original,
            "快照必須取自 HOME unit，XDG 已設定={with_xdg}"
        );
        assert_eq!(
            std::fs::read(&home_unit).unwrap(),
            original,
            "失敗須還原 HOME unit"
        );
        assert_eq!(
            std::fs::read(&xdg_unit).unwrap(),
            xdg_bytes,
            "XDG 同名 unit 不得變更"
        );
        assert_eq!(
            std::fs::read(&passwd_unit).unwrap(),
            passwd_bytes,
            "passwd 同名 unit 不得變更"
        );
        assert_eq!(t.service().hold_state_now(), HoldState::NotHeld);
        assert!(!t.state_dir().join("autostart-hold.json").exists());
        assert!(!home_unit
            .parent()
            .unwrap()
            .join("serialwrap.service.d/90-serialwrap-update-hold.conf")
            .exists());
    }
}

#[test]
fn update_backup_contains_required_files() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    t.write_file(&t.state_dir().join("state.json"), b"{}\n");
    t.write_file(&t.state_dir().join("benches.state.json"), b"{}\n");
    t.write_file(&t.config_dir().join("profiles").join("default.yaml"), b"defaults: {}\n");
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0);
    let j = json(&out);
    let bdir = t.backup_dir_of(&j);
    for req in [
        "config.yaml",
        "state.json",
        "benches.state.json",
        "profiles/default.yaml",
        "supervisor/serialwrap.task.xml",
        "registration.json",
        "registered.task.xml",
        "entries.json",
        "manifest.json",
    ] {
        assert!(bdir.join(req).exists(), "備份缺少必要檔案：{req}");
    }
}

#[test]
fn update_version_ok_but_health_fails_reverts() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch("health.status", "{\"ok\":false}");
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "reason")),
        ("INTERNAL_ERROR", "health_failed")
    );
    assert!(b(&dict(&j, "update"), "reverted"));
}

#[test]
fn update_wal_unhealthy_reverts() {
    if std::path::MAIN_SEPARATOR == '/' {
        let raced = TestEnv::posix()
            .with_install_root()
            .with_installed("0.4.0")
            .with_current("0.4.0", None)
            .with_bundle(CURRENT_VERSION)
            .with_supervisor_state("on-demand", true, true)
            .with_idle_daemon_default(4242)
            .with_new_daemon_reporting_version(CURRENT_VERSION)
            .with_config_rewritten_at("start_and_verify:daemon_ready");
        let config_before = raced.config_bytes();
        let metadata_before = sw_pal::fs_ops::file_metadata_fingerprint(&raced.config_path(), true)
            .expect("取得競態前 config 指紋")
            .expect("POSIX config 指紋");

        let (rc, out, _) = raced.run_from_bundle(&["setup", "--on-demand"]);

        assert_eq!(rc, 0, "daemon 啟動後以相同內容重寫 config 不得阻止更新：{out}");
        assert_eq!(raced.config_bytes(), config_before, "daemon 重寫後 config 內容須保持不變");
        assert_eq!(raced.config_rewrite_target(), Some(raced.config_path()));
        assert!(raced.journal_json().is_none(), "health 與 endpoint 驗證完成後須清除 journal");
        let metadata_after = sw_pal::fs_ops::file_metadata_fingerprint(&raced.config_path(), true)
            .expect("取得競態後 config 指紋")
            .expect("POSIX config 指紋");
        for field in ["uid", "gid", "mode"] {
            assert_eq!(fingerprint_field(&metadata_after, field), fingerprint_field(&metadata_before, field));
        }
        assert_ne!(fingerprint_field(&metadata_after, "ctime"), fingerprint_field(&metadata_before, "ctime"));
    }

    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch(
            "health.status",
            &health_status(5252, CURRENT_VERSION, false),
        );
    let config_before = t.config_bytes();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(s(&j, "reason"), "wal_unhealthy");
    assert!(b(&dict(&j, "update"), "reverted"));
    assert_eq!(t.config_bytes(), config_before, "合法 WAL 驗證失敗回滾須保留 config");
    assert!(t.journal_json().is_none(), "合法 WAL 驗證失敗回滾須清除 journal");
    assert_eq!(
        sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version,
        "0.4.0"
    );

    let spawned = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("on-demand", true, true)
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch(
            "health.status",
            &health_status(5252, CURRENT_VERSION, false),
        )
        .with_daemon_config_rewritten_at("start_and_verify:daemon_ready");
    let config_before = spawned.config_bytes();
    let (rc, out, _) = spawned.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let response = json(&out);
    assert_eq!(s(&response, "reason"), "wal_unhealthy");
    assert!(b(&dict(&response, "update"), "reverted"), "{out}");
    assert_eq!(spawned.config_bytes(), config_before, "合法回滾須還原正式 config");
    assert!(spawned.journal_json().is_none(), "合法回滾完成後必須清除 journal");
    assert_eq!(spawned.config_rewrite_target(), Some(spawned.config_path()));
    let daemon_spawns = spawned.process().spawns();
    assert!(!daemon_spawns.is_empty(), "回滾流程必須啟動 daemon");
    assert!(daemon_spawns.iter().all(|(_, env, _)| {
        env.iter().all(|(key, value)| key != "SERIALWRAP_CONFIG"
            || !value.to_string_lossy().contains("install-journal.daemon-config.yaml"))
    }), "daemon 不得收到 inst4-f8 的隔離 config 路徑");
}

#[test]
fn inst4_f9_daemon_env_config_override_survives_upgrade_and_rollback() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_config("supervision_mode: on-demand\n")
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let daemon_config = t.home().join("daemon-config.yaml");
    let daemon_config_bytes = b"windows:\n  exclude_coms:\n    - COM7\n";
    t.write_file(&daemon_config, daemon_config_bytes);
    let env_file = t.home().join("OPI.env");
    t.write_file(
        &env_file,
        format!("export SERIALWRAP_CONFIG='{}'\n", daemon_config.display()).as_bytes(),
    );
    let env_path = env_file.display().to_string();
    let loaded_env = format!("SERIALWRAP_CONFIG={}\0", daemon_config.display());
    let t = t
        .with_var("SERIALWRAP_DAEMON_ENV_FILE", &env_path)
        .with_command_raw(
            &[
                "bash",
                "-lc",
                "set -a && source \"$1\" >/dev/null && env -0",
                "serialwrap",
                &env_path,
            ],
            0,
            loaded_env.as_bytes(),
            b"",
        );

    let (upgrade_rc, upgrade_out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(upgrade_rc, 0, "升級失敗：{upgrade_out}");
    assert_eq!(std::fs::read(&daemon_config).unwrap(), daemon_config_bytes);
    let upgrade_spawn = t.process().spawns().into_iter().next().expect("升級應啟動 daemon");
    let (_, upgrade_config) = upgrade_spawn
        .1
        .iter()
        .find(|(key, _)| key == "SERIALWRAP_CONFIG")
        .expect("升級 daemon 環境須保留 SERIALWRAP_CONFIG");
    assert_eq!(upgrade_config, &daemon_config.as_os_str(), "升級 daemon 須讀取 OPI.env 指定的 config");

    let (rollback_rc, rollback_out, _) = t.run_from_bundle(&["setup", "--rollback"]);
    assert_eq!(rollback_rc, 0, "回滾失敗：{rollback_out}");
    assert_eq!(std::fs::read(&daemon_config).unwrap(), daemon_config_bytes, "回滾須保留 COM7 排除設定");
    let daemon_configs = t
        .process()
        .spawns()
        .into_iter()
        .map(|(_, env, _)| {
            env.iter()
                .find(|(key, _)| key == "SERIALWRAP_CONFIG")
                .expect("每次 daemon 啟動都須帶 SERIALWRAP_CONFIG")
                .1
                .clone()
        })
        .collect::<Vec<_>>();
    assert!(daemon_configs.len() >= 2, "升級與回滾都須啟動 daemon：{daemon_configs:?}");
    assert!(daemon_configs.iter().all(|value| value == daemon_config.as_os_str()), "升級與回滾都須保留 daemon 環境檔的 config 來源：{daemon_configs:?}");
}

#[test]
fn inst4_f9_failed_update_restarts_daemon_when_original_config_was_absent() {
    let old_status = health_status(5252, "0.4.0", true);
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch_seq("health.status", &["{\"ok\":false}", &old_status]);
    assert!(!t.config_path().exists(), "測試前正式 config 必須不存在");

    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);

    assert_eq!(rc, 2, "目標 daemon health 失敗仍須回報更新失敗：{out}");
    let report = json(&out);
    assert!(b(&dict(&report, "update"), "reverted"), "原 daemon 復原應完成：{out}");
    assert!(!b(&dict(&report, "update"), "revert_pending"), "合法的 config 不存在狀態不得留下待復原：{out}");
    assert!(!t.config_path().exists(), "復原後 config 不存在須與原始狀態一致");
    assert!(t.journal_json().is_none(), "合法復原完成後必須清除 journal");
    assert_eq!(t.process().spawn_count(), 2, "需啟動新版後再重啟舊 daemon");
}

#[test]
fn inst4_f9_external_config_created_before_restore_start_is_rejected() {
    let old_status = health_status(5252, "0.4.0", true);
    let external_config = b"windows:\n  exclude_coms: [COM7]\n";
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch_seq("health.status", &["{\"ok\":false}", &old_status])
        .with_config_changed_at("restore_config:before_start", external_config);
    assert!(!t.config_path().exists(), "測試前正式 config 必須不存在");

    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);

    assert_eq!(t.config_rewrite_target(), Some(t.config_path()), "外部新建 config 的交錯必須在驗證前實際注入");
    eprintln!("已注入外部 config：{}", t.config_rewrite_target().unwrap().display());
    assert_eq!(rc, 2, "更新失敗須維持失敗狀態：{out}");
    let report = json(&out);
    assert!(!b(&dict(&report, "update"), "reverted"), "外部新建 config 不得被當成合法不存在狀態：{out}");
    assert!(b(&dict(&report, "update"), "revert_pending"), "外部新建 config 必須 fail closed 並保留 journal：{out}");
    assert_eq!(std::fs::read(t.config_path()).unwrap(), external_config, "外部 config 不得被覆寫");
    assert!(t.journal_json().is_some(), "驗證拒絕後必須保留 journal");
    assert_eq!(t.process().spawn_count(), 1, "拒絕外部 config 後不得啟動舊 daemon");
}

#[test]
fn inst4_f9_supervised_rollback_accepts_daemon_rewriting_restored_config() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some("0.4.0"))
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version("0.4.0")
        .with_daemon_config_rewritten_at("start_and_verify:daemon_ready");
    t.with_previous_backup_mode("systemd-user");
    let config_before = t.config_bytes();

    let (rc, out, _) = t.run_from_bundle(&["setup", "--rollback"]);

    assert_eq!(rc, 0, "監管模式回滾須容許舊 daemon 寫回已驗證的 config：{out}");
    assert_eq!(t.config_bytes(), config_before, "daemon 寫回相同 endpoint 不得改變 config 內容");
    assert_eq!(t.config_rewrite_target(), Some(t.config_path()), "測試須確認 daemon 寫回正式 config");
    assert!(t.journal_json().is_none(), "回滾完成後必須清除 journal");
    assert_eq!(
        sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version,
        "0.4.0"
    );
}

#[test]
fn update_revert_keeps_journal_when_previous_tty_holder_remains() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "session.list",
            "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"READY\",\"attached_real_path\":\"COM20\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false}]}",
        )
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch("health.status", "{\"ok\":false}");
    t.procs().holders_script(vec![
        (Vec::new(), sw_pal::proc_scan::HolderScanStatus::Ok),
        (vec![8888], sw_pal::proc_scan::HolderScanStatus::Ok),
    ]);

    let (rc, out, _) = t.run_from_bundle(&["setup"]);

    assert_eq!(rc, 2, "{out}");
    let response = json(&out);
    let update = dict(&response, "update");
    assert_eq!(b(update, "reverted"), false, "{out}");
    assert_eq!(b(update, "revert_pending"), true, "{out}");
    let revert_error = dict(update, "revert_error");
    assert_eq!(s(revert_error, "error_code"), "DEVICE_STILL_HELD", "{out}");
    assert_eq!(s(revert_error, "phase"), "update_confirm_released", "{out}");
    assert_eq!(revert_error["pids"], json("[8888]"));
    let current = std::fs::read_to_string(&t.root().current_file).expect("current-release.json 應保留");
    assert_eq!(s(&json(&current), "bundle_version"), CURRENT_VERSION);
    let journal = t.journal_json().expect("失敗回退需保留 journal");
    assert_eq!(s(&journal, "step"), "start_and_verify");
}

#[test]
fn bc50_update_new_daemon_stale_released_session_reverts() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_rpc_ok(TestEnv::win_endpoint(), "session.list", r#"{"ok":true,"sessions":[{"com":"COM1","state":"RELEASED","foreground_busy":false,"outstanding_commands":0,"interactive_session_id":null,"recovering":false}]}"#)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch("session.list", r#"{"ok":true,"sessions":[{"com":"COM1","state":"RELEASED","foreground_busy":false,"outstanding_commands":0,"interactive_session_id":null,"recovering":false,"stale":true,"stale_reason":"actor_unresponsive"}]}"#);
    t.write_file(&t.state_dir().join("state.json"), b"{\"released\":{\"COM1\":{\"released_by\":\"test\"}}}\n");
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "未回應的 RELEASED 列不能通過新版狀態驗證：{out}");
    let j = json(&out);
    assert_eq!(s(&j, "reason"), "state_incompatible");
    assert!(b(&dict(&j, "update"), "reverted"));
}

#[test]
fn update_released_session_auto_attached_reverts() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_rpc_ok(TestEnv::win_endpoint(), "session.list", "{\"ok\":true,\"sessions\":[{\"com\":\"COM1\",\"state\":\"RELEASED\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false}]}")
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch(
            "session.list",
            "{\"ok\":true,\"sessions\":[{\"com\":\"COM1\",\"state\":\"READY\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false}]}",
        );
    t.write_file(&t.state_dir().join("state.json"), b"{\"released\":{\"COM1\":{\"released_by\":\"test\"}}}\n");
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(s(&j, "reason"), "state_incompatible");
    assert!(b(&dict(&j, "update"), "reverted"));
}

#[test]
fn update_accepts_ready_and_released_sessions_together() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_rpc_ok(TestEnv::win_endpoint(), "session.list", "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"READY\",\"attached_real_path\":\"COM20\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false},{\"com\":\"COM1\",\"state\":\"RELEASED\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false}]}")
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch("session.list", "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"READY\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false},{\"com\":\"COM1\",\"state\":\"RELEASED\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false}]}");
    t.write_file(&t.state_dir().join("state.json"), b"{\"released\":{\"COM1\":{\"released_by\":\"test\"}}}\n");
    t.procs().holders(Vec::new(), sw_pal::proc_scan::HolderScanStatus::Unsupported);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0, "{out}");
    let called = methods(&t);
    assert!(!called.iter().any(|method| method == "wal.healthy"));
    assert!(called.iter().any(|method| method == "alias.list"));
    let confirm = json(&out)["update"]["steps"].as_array().unwrap().iter()
        .find(|step| step["step"] == "confirm_released").unwrap().clone();
    assert_eq!(confirm["detail"]["holders_status"], "unsupported");
}

#[test]
fn update_smoke_failure_reverts() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch("device.list", "{\"ok\":false}");
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(s(&j, "reason"), "smoke_failed");
    assert!(b(&dict(&j, "update"), "reverted"));
}

#[test]
fn update_materializes_assets_preserving_profiles() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let user_profile = b"custom: profile\n";
    t.write_file(&t.config_dir().join("profiles").join("default.yaml"), user_profile);
    let skill = t.home().join(".local/share/serialwrap/skill/SKILL.md");
    let wrapper = t.home().join(".local/bin/serialwrap-minicom");
    t.write_file(&skill, b"stale skill\n");
    t.write_file(&wrapper, b"stale wrapper\n");
    let config_before = t.config_bytes();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0);
    assert_eq!(json(&out)["update"]["to_version"], CURRENT_VERSION);
    assert_eq!(
        std::fs::read(t.config_dir().join("profiles").join("default.yaml")).unwrap(),
        user_profile,
        "既有 profile 必須被保留"
    );
    assert_eq!(
        std::fs::read(&skill).unwrap(),
        sw_cli::assets::SKILL_ASSETS.iter().find(|asset| asset.rel == "skill/SKILL.md").unwrap().bytes,
        "更新需重寫 tampered SKILL.md"
    );
    assert_eq!(
        std::fs::read(&wrapper).unwrap(),
        sw_cli::assets::TOOL_ASSETS.iter().find(|asset| asset.rel == "tools/minicom_router.sh").unwrap().bytes,
        "更新需重寫 tampered wrapper"
    );
    assert_eq!(t.config_bytes(), config_before, "更新不得重寫既有模式設定");
}

#[test]
fn journal_recovery_after_crash_mid_switch() {
    let current_status = health_status(5252, CURRENT_VERSION, true);
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch_seq("health.status", &[
            "{\"ok\":true,\"pid\":5252,\"version\":\"0.4.0\",\"wal\":{\"healthy\":true}}",
            current_status.as_str(),
            current_status.as_str(),
        ])
        .with_crash_at("entries_switching:after_first_rename");
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    let mut t = t;
    t.clear_crash();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    assert_eq!(j["recovered_journal"]["ok"], true);
    assert_eq!(j["recovered_journal"]["from_step"], "entries_switching");
    assert_eq!(j["recovered_journal"]["backup_used"], true);
    assert!(t.journal_json().is_none());
}

#[test]
fn journal_recovery_keeps_journal_when_tty_holder_remains() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_rpc_ok(TestEnv::win_endpoint(), "session.list", "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"READY\",\"attached_real_path\":\"COM20\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false}]}")
        .with_new_daemon_reporting_version("0.4.0")
        .with_rpc_after_relaunch("session.list", "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"READY\",\"attached_real_path\":\"COM20\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false}]}")
        .with_crash_at("entries_switching:after_first_rename");
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    let journal_before = t.journal_bytes().expect("切換中斷後需保留 journal");
    t.procs().holders(vec![8888], sw_pal::proc_scan::HolderScanStatus::Ok);
    let mut t = t;
    t.clear_crash();

    let (rc, out, _) = t.run_from_bundle(&["setup"]);

    assert_eq!(rc, 2, "{out}");
    let response = json(&out);
    assert_eq!(response["recovered_journal"]["ok"], false, "{out}");
    assert_eq!(response["recovered_journal"]["reason"], "tty_holder_remains", "{out}");
    assert_eq!(t.journal_bytes().as_deref(), Some(journal_before.as_slice()));
}

#[test]
fn journal_write_failure_aborts_before_effect() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_fs_fault_replace_suffix("install-journal.json");
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_journal", "journal_write_failed")
    );
    assert!(acts(&t).is_empty());
    assert!(t.rpc().requests().is_empty());
}

#[test]
fn rollback_keeps_current_state_same_schema() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some("0.4.0"))
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version("0.4.0");
    t.with_previous_backup_mode("windows-task");
    let state_bytes = b"{\"sessions\":{\"COM0\":{\"active\":true}}}\n";
    t.write_file(&t.state_dir().join("state.json"), state_bytes);
    let config_before = t.config_bytes();
    let (rc, out, _) = t.run(&["setup", "--rollback"]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(json(&out)["rollback"]["to_version"], "0.4.0");
    assert_eq!(
        std::fs::read(t.state_dir().join("state.json")).unwrap(),
        state_bytes
    );
    assert_eq!(t.config_bytes(), config_before, "rollback 不得重寫同模式 config");
}

#[test]
fn p290_rollback_preserves_migrated_prpl_profile() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some("0.4.0"))
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version("0.4.0");
    t.with_previous_backup_mode("windows-task");
    let env_snap = sw_proto::runtime_paths::EnvSnapshot::from_pairs(vec![]);
    let dirs = sw_cli::setup_cmd::user_dirs(&env_snap, &t.home());
    std::fs::create_dir_all(&dirs.config.join("profiles")).unwrap();
    let profile = dirs.config.join("profiles/default.yaml");
    std::fs::write(
        &profile,
        b"profiles:\n  renamed-prpl:\n    platform: prpl\n    prompt_regex: x\n",
    )
    .unwrap();
    t.with_cli_ctx(|ctx| {
        sw_cli::setup_cmd::materialize_assets(ctx, &dirs, false).unwrap();
    });
    let migrated = std::fs::read(&profile).unwrap();
    assert!(migrated
        .windows(b"timeout_recovery_keys: [CTRL_C]".len())
        .any(|bytes| bytes == b"timeout_recovery_keys: [CTRL_C]"));

    let (rc, out, _) = t.run(&["setup", "--rollback"]);
    assert_eq!(rc, 0, "rollback 失敗：{out}");
    assert_eq!(json(&out)["rollback"]["to_version"], "0.4.0");
    assert_eq!(
        std::fs::read(profile).unwrap(),
        migrated,
        "降級必須保留已遷移欄位與其餘 profile bytes"
    );
}

#[test]
fn update_release_then_rollback_keeps_released() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_config("supervision_mode: windows-task\nwal_dir: ../audit/wal\n")
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let original_path = t.bundle_dir().parent().unwrap().join("legacy-bin");
    t.write_file(&original_path.join("serialwrap.exe"), b"legacy executable");
    let original_user_path = format!(
        "%USERPROFILE%\\bin;{};C:\\Windows\\System32",
        original_path.display()
    );
    t.registry().seed_user_path(Some(
        sw_pal::device_source::windows_model::UserPathValue {
            value: original_user_path.clone(),
            expandable: true,
        },
    ));
    let released_state = b"{\"released\":{\"COM1\":{\"released_by\":\"test\"}}}\n";
    t.write_file(&t.state_dir().join("state.json"), released_state);
    let (update_rc, update_out, update_err) = t.run_from_bundle(&["setup"]);
    assert_eq!(update_rc, 0, "{update_out}");
    assert_eq!(json(&update_out)["update"]["to_version"], CURRENT_VERSION);
    assert!(
        t.config_bytes().windows(b"wal_dir: ../audit/wal".len()).any(
            |window| window == b"wal_dir: ../audit/wal"
        ),
        "update 不得改掉 wal_dir"
    );
    assert_eq!(std::fs::read(t.state_dir().join("state.json")).unwrap(), released_state);
    let path_after_update = t.registry().current_user_path().expect("PATH after update");
    let bundle_position = path_after_update
        .value
        .find(&t.root().bin.to_string_lossy().to_string())
        .expect("PATH contains current bundle bin");
    let old_install_position = path_after_update
        .value
        .find(&original_path.display().to_string())
        .expect("PATH contains legacy install directory");
    assert!(
        bundle_position < old_install_position,
        "目前 bundle bin 必須排在舊安裝之前：PATH={:?} stderr={:?}",
        path_after_update.value,
        update_err
    );
    assert!(path_after_update.value.contains(&original_path.display().to_string()));
    assert!(path_after_update.expandable, "保留 REG_EXPAND_SZ 型別");
    assert!(update_err.contains("請關閉並重新開啟終端"), "stderr 必須提醒重開終端：{update_err}");
    assert!(
        update_err.contains(&original_path.display().to_string()),
        "stderr 必須列出排到後面的舊安裝路徑：{update_err}"
    );
    assert_eq!(t.registry().environment_broadcast_count(), 1);
    let path_backup = t.root().root.join("user-path-original.json");
    let path_backup_before_rollback = std::fs::read(&path_backup).expect("首次 PATH 紀錄");
    assert!(update_err.contains("user-path-original.json"));
    assert_eq!(
        sw_cli::user_path::restore_path_backup(
            std::str::from_utf8(&path_backup_before_rollback).unwrap()
        )
        .unwrap(),
        Some(sw_pal::device_source::windows_model::UserPathValue {
            value: original_user_path.clone(),
            expandable: true,
        }),
        "PATH 紀錄須保留原字串與 REG_EXPAND_SZ 型別"
    );
    let path_before_rollback = path_after_update.clone();
    let (rollback_rc, rollback_out, _) = t.run(&["setup", "--rollback"]);
    assert_eq!(rollback_rc, 0, "{rollback_out}");
    assert_eq!(json(&rollback_out)["rollback"]["to_version"], "0.4.0");
    assert_eq!(sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version, "0.4.0");
    assert_eq!(std::fs::read(t.state_dir().join("state.json")).unwrap(), released_state);
    assert!(
        t.config_bytes().windows(b"wal_dir: ../audit/wal".len()).any(
            |window| window == b"wal_dir: ../audit/wal"
        ),
        "rollback 不得改掉 wal_dir"
    );
    assert_eq!(
        t.registry().current_user_path(),
        Some(path_before_rollback),
        "rollback 前後 User PATH 與登錄型別必須完全不變"
    );
    assert_eq!(t.registry().environment_broadcast_count(), 1);
    assert_eq!(std::fs::read(&path_backup).unwrap(), path_backup_before_rollback);
}

#[test]
fn inst4_rollback_preserves_user_path_edits_made_after_update() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle("0.4.1")
        .with_supervisor_state("on-demand", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version("0.4.1");
    let old_bin = t.bundle_dir().parent().unwrap().join("legacy-bin");
    t.write_file(&old_bin.join("serialwrap.exe"), b"legacy executable");
    let original = format!("%USERPROFILE%\\bin;{};C:\\Windows", old_bin.display());
    t.registry().seed_user_path(Some(
        sw_pal::device_source::windows_model::UserPathValue {
            value: original.clone(),
            expandable: true,
        },
    ));

    let (update_rc, update_out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(update_rc, 0, "{update_out}");
    let updated = t.registry().current_user_path().expect("更新後 PATH");
    let user_edit = format!("{};C:\\Tools", updated.value);
    let shared_root = t.root();
    let shared_install_root = t.install_root();
    let backup_path = shared_root.root.join("user-path-original.json");
    let original_backup = std::fs::read(&backup_path).expect("首次調整前的 PATH 紀錄");

    t.registry().seed_user_path(Some(
        sw_pal::device_source::windows_model::UserPathValue {
            value: user_edit.clone(),
            expandable: true,
        },
    ));
    let shared_install_root_text = shared_install_root.to_string_lossy().into_owned();
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.1")
        .with_current("0.4.1", Some("0.4.0"))
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("on-demand", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4243)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_var("SERIALWRAP_INSTALL_ROOT", &shared_install_root_text);
    t.registry().seed_user_path(Some(
        sw_pal::device_source::windows_model::UserPathValue {
            value: user_edit.clone(),
            expandable: true,
        },
    ));

    let (second_update_rc, second_update_out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(second_update_rc, 0, "{second_update_out}");
    assert_eq!(json(&second_update_out)["update"]["to_version"], CURRENT_VERSION);
    let after_second_update = t.registry().current_user_path().expect("第二次更新後 PATH");
    assert_eq!(after_second_update.value, user_edit);
    assert!(
        after_second_update
            .value
            .starts_with(&shared_root.bin.to_string_lossy().to_string()),
        "受管 bin 必須排第一：{}",
        after_second_update.value
    );
    assert!(after_second_update.value.contains("C:\\Tools"));
    assert_eq!(
        after_second_update
            .value
            .split(';')
            .filter(|entry| entry.eq_ignore_ascii_case(&shared_root.bin.to_string_lossy()))
            .count(),
        1,
        "連續更新後受管 bin 只能出現一次"
    );
    assert_eq!(std::fs::read(&backup_path).unwrap(), original_backup);

    let path_before_rollback = t.registry().current_user_path().expect("rollback 前 PATH");
    let writes_before_rollback = t.registry().user_path_writes();
    let broadcasts_before_rollback = t.registry().environment_broadcast_count();
    let (rollback_rc, rollback_out, _) = t.run(&["setup", "--rollback"]);
    assert_eq!(rollback_rc, 0, "使用者編輯 PATH 後 rollback 應成功：{rollback_out}");
    assert_eq!(json(&rollback_out)["rollback"]["to_version"], "0.4.1");
    assert_eq!(
        t.registry().current_user_path(),
        Some(path_before_rollback),
        "rollback 前後 User PATH 與登錄型別必須完全不變"
    );
    assert_eq!(t.registry().user_path_writes(), writes_before_rollback);
    assert_eq!(t.registry().environment_broadcast_count(), broadcasts_before_rollback);
}

#[test]
fn inst4_path_write_stays_under_install_lock() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_install_lock_probe_on_path_write();
    let old_bin = t.bundle_dir().parent().unwrap().join("legacy-bin");
    t.write_file(&old_bin.join("serialwrap.exe"), b"legacy executable");
    t.registry().seed_user_path(Some(
        sw_pal::device_source::windows_model::UserPathValue {
            value: old_bin.display().to_string(),
            expandable: false,
        },
    ));

    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0, "{out}");
    let (rollback_rc, rollback_out, _) = t.run(&["setup", "--rollback"]);
    assert_eq!(rollback_rc, 0, "{rollback_out}");
    assert!(
        t.path_lock_probe_results() == [false],
        "只有 setup 更新會寫入 PATH，且寫入期間另一個行程不得取得安裝鎖：{:?}",
        t.path_lock_probe_results()
    );
}

#[test]
fn inst4_same_setup_retries_failed_path_broadcast() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let old_bin = t.bundle_dir().parent().unwrap().join("legacy-bin");
    t.write_file(&old_bin.join("serialwrap.exe"), b"legacy executable");
    t.registry().seed_user_path(Some(
        sw_pal::device_source::windows_model::UserPathValue {
            value: old_bin.display().to_string(),
            expandable: false,
        },
    ));
    t.registry().fail_next_environment_broadcast();

    let (first_rc, first_out, first_err) = t.run_from_bundle(&["setup"]);
    assert_eq!(first_rc, 2, "首次廣播故障應回報失敗：{first_out}");
    assert_eq!(json(&first_out)["update"]["reason"], "user_path_update_failed");
    assert!(first_err.contains("請重新執行 serialwrap setup"), "{first_err}");
    let installed_executable = t.root().bin.join("serialwrap.exe").display().to_string();
    assert_setup_retry_commands(&first_err, &installed_executable);
    assert_eq!(t.registry().environment_broadcast_count(), 0);
    let updated_path = t.registry().current_user_path().expect("寫入成功後 PATH 已更新");
    let edited_path = format!("{};C:\\Tools", updated_path.value);
    t.registry().seed_user_path(Some(
        sw_pal::device_source::windows_model::UserPathValue {
            value: edited_path.clone(),
            expandable: true,
        },
    ));
    let t = t.with_installed_entry_exe();
    let (retry_rc, retry_out, retry_err) = t.run(&["setup"]);
    assert_eq!(retry_rc, 0, "重試應完成廣播：{retry_out}");
    assert!(retry_err.contains("請關閉並重新開啟終端"), "重試成功須提醒重新開啟終端：{retry_err}");
    assert!(
        retry_err.contains(&old_bin.display().to_string()),
        "重試成功須列出排到後面的舊安裝路徑：{retry_err}"
    );
    assert!(
        retry_err.contains("user-path-original.json"),
        "重試成功須列出原始 PATH 記錄檔位置：{retry_err}"
    );
    assert_eq!(t.registry().current_user_path().unwrap().value, edited_path);
    assert_eq!(
        t.registry().environment_broadcast_count(),
        1,
        "重試須重新廣播，且保留廣播失敗後的使用者編輯"
    );
}

#[test]
fn inst4_path_write_failure_retries_without_transaction_snapshot() {
    let t = TestEnv::windows()
        .with_install_root_component("Alice-'‘-’‚‛-‘‚")
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4343)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let failed_write_bin = t.bundle_dir().parent().unwrap().join("legacy-bin");
    t.write_file(&failed_write_bin.join("serialwrap.exe"), b"legacy executable");
    let initial_path = failed_write_bin.display().to_string();
    t.registry().seed_user_path(Some(
        sw_pal::device_source::windows_model::UserPathValue {
            value: initial_path.clone(),
            expandable: false,
        },
    ));
    t.registry().fail_next_user_path_write();
    let (write_rc, write_out, write_err) = t.run_from_bundle(&["setup"]);
    assert_eq!(write_rc, 2, "PATH 寫入故障應回報可重試失敗：{write_out}");
    assert_eq!(json(&write_out)["update"]["reason"], "user_path_update_failed");
    assert!(write_err.contains("請重新執行 serialwrap setup"), "{write_err}");
    let installed_executable = t.root().bin.join("serialwrap.exe").display().to_string();
    assert_setup_retry_commands(&write_err, &installed_executable);
    assert!(
        !t.root().root.join("install-journal.json").exists(),
        "PATH 寫入失敗後安裝已完成，不得留下待復原 journal"
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(t.root().root.join("user-path-original.json")).unwrap(),
        )
        .unwrap()["value"]
            .as_str(),
        Some(initial_path.as_str()),
        "PATH 備份 JSON 的 value 欄位須完整等於原始路徑"
    );
    assert_eq!(
        sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version,
        CURRENT_VERSION,
        "PATH 寫入失敗不應回退已安裝的 bundle"
    );
    let edited_after_write_failure = format!("{initial_path};C:\\Tools");
    t.registry().seed_user_path(Some(
        sw_pal::device_source::windows_model::UserPathValue {
            value: edited_after_write_failure.clone(),
            expandable: false,
        },
    ));
    let t = t.with_installed_entry_exe();
    let (write_retry_rc, write_retry_out, write_retry_err) = t.run(&["setup"]);
    assert_eq!(write_retry_rc, 0, "重跑 setup 應能完成 PATH 調整：{write_retry_out}");
    let final_path = t.registry().current_user_path().expect("重跑後 PATH");
    assert!(final_path.value.starts_with(&t.root().bin.to_string_lossy().to_string()));
    assert!(
        final_path.value.contains(&initial_path),
        "重試須保留舊安裝路徑：{}",
        final_path.value
    );
    assert!(final_path.value.contains("C:\\Tools"));
    let old_position = final_path.value.find(&initial_path).expect("舊安裝路徑保留");
    let user_item_position = final_path.value.find("C:\\Tools").expect("使用者新增項目保留");
    assert!(
        old_position < user_item_position,
        "重試不得改變舊路徑與使用者項目的相對順序：{}",
        final_path.value
    );
    assert!(!final_path.expandable, "重跑須保留 REG_SZ 型別");
    assert!(write_retry_err.contains("user-path-original.json"));
    let backup_path = t.root().root.join("user-path-original.json");
    let backup_bytes = std::fs::read(&backup_path).unwrap();
    assert_eq!(
        sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version,
        CURRENT_VERSION,
        "重跑只完成 PATH 調整，不切換已安裝版本"
    );

    let path_before_rollback = t.registry().current_user_path().unwrap();
    let writes_before_rollback = t.registry().user_path_writes();
    let broadcasts_before_rollback = t.registry().environment_broadcast_count();
    t.registry().fail_next_user_path_write();
    t.registry().fail_next_environment_broadcast();
    let (rollback_rc, rollback_out, _) = t.run(&["setup", "--rollback"]);
    assert_eq!(rollback_rc, 0, "rollback 不應依賴 PATH 的寫入或廣播：{rollback_out}");
    assert_eq!(t.registry().current_user_path(), Some(path_before_rollback));
    assert_eq!(t.registry().user_path_writes(), writes_before_rollback);
    assert_eq!(t.registry().environment_broadcast_count(), broadcasts_before_rollback);
    assert_eq!(std::fs::read(&backup_path).unwrap(), backup_bytes);
}

#[test]
fn inst4_setup_path_failure_has_literal_retry_command() {
    let t = TestEnv::windows()
        .with_install_root_component("Alice-'‘-’‚‛-‘‚")
        .with_install_root()
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, None)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4344)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_installed_entry_exe();
    let old_bin = t.bundle_dir().parent().unwrap().join("legacy-bin");
    t.write_file(&old_bin.join("serialwrap.exe"), b"legacy executable");
    t.registry().seed_user_path(Some(
        sw_pal::device_source::windows_model::UserPathValue {
            value: old_bin.display().to_string(),
            expandable: false,
        },
    ));
    t.registry().fail_next_user_path_write();

    let (rc, out, err) = t.run(&["setup"]);
    assert_eq!(rc, 2, "安裝版 setup 的 PATH 寫入故障應回報可重試失敗：{out}");
    assert_eq!(json(&out)["reason"], "user_path_update_failed");
    let executable = t.root().bin.join("serialwrap.exe").display().to_string();
    assert_setup_retry_commands(&err, &executable);
}

#[test]
fn inst4_user_path_adds_bundle_without_legacy_path() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4345)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let user_path = "C:\\Windows\\System32;C:\\Tools";
    t.registry().seed_user_path(Some(
        sw_pal::device_source::windows_model::UserPathValue {
            value: user_path.into(),
            expandable: false,
        },
    ));

    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0, "沒有舊版 PATH 項目時更新仍須成功：{out}");
    let path = t.registry().current_user_path().expect("更新後 PATH");
    assert_eq!(
        path.value,
        format!("{};{user_path}", t.root().bin.display()),
        "沒有舊版時受管目錄排第一，並保留使用者原有項目"
    );
    assert!(!path.expandable, "須保留 REG_SZ 型別");
}

#[test]
fn inst4_user_path_environment_alias_is_not_added_twice() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let original = r"%SERIALWRAP_INSTALL_ROOT%\bin;C:\Tools";
    t.registry().seed_user_path(Some(
        sw_pal::device_source::windows_model::UserPathValue {
            value: original.into(),
            expandable: true,
        },
    ));

    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(
        t.registry().current_user_path().unwrap().value,
        original,
        "展開後與 bundle bin 等價的 PATH 項目應保留原字串，不得重複新增"
    );
    assert!(t.registry().user_path_writes().is_empty());
}

#[test]
fn rollback_refuses_incompatible_state_schema() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some("0.4.0"));
    let prev_path = t.root().versions.join("0.4.0").join("release-manifest.json");
    let prev_manifest = std::fs::read_to_string(&prev_path)
        .unwrap()
        .replace("python-state-v0", "old-v0");
    t.write_file(&prev_path, prev_manifest.as_bytes());
    let (rc, out, _) = t.run(&["setup", "--rollback"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INVALID_ARGS", "rollback_verify", "state_schema_incompatible")
    );
}

#[test]
fn rollback_reregisters_previous_task() {
    let query = [
        "powershell.exe",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "try { (Get-ScheduledTask -TaskName 'serialwrap' -ErrorAction Stop).State.ToString() } catch { if ($_.CategoryInfo.Category -eq 'ObjectNotFound') { 'NotFound' } else { exit 3 } }",
    ];
    let t = TestEnv::windows()
        .with_config("supervision_mode: windows-task\n")
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some("0.4.0"))
        .with_real_service()
        .with_command_seq(&query, &[(0, "Running\n", ""), (0, "Disabled\n", "")])
        .with_command_raw(
            &["schtasks", "/Query", "/TN", "serialwrap", "/XML"],
            0,
            b"<Task><Settings><Enabled>true</Enabled></Settings></Task>",
            b"",
        )
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version("0.4.0");
    t.with_previous_backup_mode("windows-task");
    let (rc, out, err) = t.run(&["setup", "--rollback"]);
    assert_eq!(rc, 0, "out={out} err={err}");
    let calls = t.calls();
    let create = calls
        .iter()
        .position(|call| call.get(1).is_some_and(|arg| arg == "/Create") && call.get(2).is_some_and(|arg| arg == "/XML"))
        .expect("Previous Task 必須以 XML 重註冊");
    let enable = calls
        .iter()
        .position(|call| call.get(1).is_some_and(|arg| arg == "/Change") && call.last().is_some_and(|arg| arg == "/ENABLE"))
        .expect("還原 Previous Task 的 enabled 狀態");
    let start = calls
        .iter()
        .position(|call| call.get(1).is_some_and(|arg| arg == "/Run"))
        .expect("啟動 Previous Task");
    assert!(create < enable && enable < start, "重註冊、解除 hold、啟動順序錯誤：{calls:?}");
    let xml_path = &calls[create][3];
    let xml_bytes = std::fs::read(xml_path).unwrap();
    let xml_units = xml_bytes[2..]
        .chunks_exact(2)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]))
        .collect::<Vec<_>>();
    let xml = String::from_utf16(&xml_units).unwrap();
    assert!(xml.contains("<Enabled>false</Enabled>"), "重註冊時 Task 必須維持 disabled：{xml}");
}

#[test]
fn rollback_cross_mode_windows_task_to_on_demand() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some("0.4.0"))
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version("0.4.0");
    t.with_previous_backup_mode("on-demand");
    let config_before = t.config_bytes();
    let (rc, out, _) = t.run(&["setup", "--rollback"]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(json(&out)["rollback"]["to_version"], "0.4.0");
    assert_eq!(sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version, "0.4.0");
    assert!(t.config_bytes().windows(b"supervision_mode: on-demand".len()).any(|window| window == b"supervision_mode: on-demand"));
    assert_ne!(t.config_bytes(), config_before, "跨模式 rollback 必須更新 config mode");
    assert!(acts(&t).iter().any(|action| action == "uninstall"));
    assert!(!acts(&t).iter().any(|action| action == "start"), "on-demand 不得啟動監管項");
    assert_eq!(t.process().spawn_count(), 1, "on-demand rollback 應直接啟動舊 daemon");
}

#[test]
fn rollback_cross_mode_failure_recovers_current() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some("0.4.0"))
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version("0.4.0")
        .with_rpc_after_relaunch("health.status", &health_status(5252, CURRENT_VERSION, true))
        .with_spawn_exits(1);
    t.with_previous_backup_mode("on-demand");
    let config_before = t.config_bytes();
    let (rc, out, _) = t.run(&["setup", "--rollback"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(j["rollback"]["reverted"], true, "{out}");
    assert_eq!(j["rollback"]["revert_pending"], false, "{out}");
    assert_eq!(
        sw_cli::install_layout::read_current(&t.root())
            .unwrap()
            .unwrap()
            .bundle_version,
        CURRENT_VERSION
    );
    assert_eq!(t.config_bytes(), config_before, "跨模式 rollback 失敗後須還原目前 mode 設定");
    assert_eq!(t.service().query_now().enabled, Some(true));
    assert!(acts(&t).iter().any(|action| action == "uninstall"));
    assert!(acts(&t).iter().any(|action| action == "start"));
    assert_eq!(t.process().spawn_count(), 1, "只嘗試啟動 Previous 的 on-demand daemon 一次");
}

#[test]
fn systemd_rollback_daemon_reload_after_unit_restore() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some("0.4.0"))
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version("0.4.0");
    t.with_previous_backup_mode("systemd-user");
    let (rc, _, _) = t.run(&["setup", "--rollback"]);
    assert_eq!(rc, 0);
    let o = t.event_order();
    assert!(o.index_of("run:systemctl --user daemon-reload") < o.index_of("service:start"));
}

#[test]
fn rollback_twice_rolls_forward() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some("0.4.0"))
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version("0.4.0");
    let (rc1, out1, _) = t.run(&["setup", "--rollback"]);
    assert_eq!(rc1, 0, "{out1}");
    let cur1 = sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap();
    assert_eq!(cur1.bundle_version, "0.4.0");

    t.rpc().respond_after_relaunch(
        TestEnv::win_endpoint(),
        "health.status",
        &health_status(5353, CURRENT_VERSION, true),
    );
    let (rc2, out2, _) = t.run(&["setup", "--rollback"]);
    assert_eq!(rc2, 0, "{out2}");
    let cur2 = sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap();
    assert_eq!(cur2.bundle_version, CURRENT_VERSION);
}

#[test]
fn rollback_not_cli_only() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some("0.4.0"))
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version("0.4.0");
    let (rc, _, _) = t.run(&["setup", "--rollback"]);
    assert_eq!(rc, 0);
    assert_eq!(
        t.entry_bytes("serialwrap.exe"),
        t.version_bytes("0.4.0", "bin/serialwrap.exe")
    );
    assert_eq!(
        t.entry_bytes("serialwrapd.exe"),
        t.version_bytes("0.4.0", "bin/serialwrapd.exe")
    );
}

#[test]
fn update_start_failure_writes_failure_json() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_config("supervision_mode: on-demand\n")
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_spawn_exits(1);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    let failure_path = t.backup_dir_of(&j).join("failure.json");
    assert!(failure_path.exists());
    let failure = json(&std::fs::read_to_string(failure_path).unwrap());
    assert_eq!(failure["error_code"], j["error_code"]);
    assert_eq!(failure["phase"], "update_start_and_verify");
    assert_eq!(failure["failed_step"], "start_and_verify");
    assert_eq!(failure["returncode"], 1);
    let steps = failure["steps"].as_array().unwrap();
    assert_eq!(steps.last().unwrap()["step"], "start_and_verify");
    assert_eq!(steps.last().unwrap()["ok"], false);
    assert_eq!(steps.last().unwrap()["detail"]["returncode"], 1);
}

#[test]
fn update_on_demand_not_running_skips_daemon_start() {
    let t = TestEnv::windows()
        .with_supervisor_state("on-demand", false, false)
        .with_process()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_config("supervision_mode: on-demand\n")
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let (rc, _, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 0);
    assert!(t.process().spawns().is_empty());
}

#[test]
fn fresh_install_materializes_profiles_and_sets_windows_task() {
    let t = TestEnv::windows()
        .with_process()
        .with_install_root()
        .with_real_service()
        .with_bundle(CURRENT_VERSION)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    assert_eq!(j["install"]["to_version"], CURRENT_VERSION);
    assert!(matches!(j["setup"], sw_proto::pyjson::PyValue::Dict(_)), "首次安裝需回報 reconcile 結果：{out}");
    assert!(j["legacy"].is_null(), "未發現 legacy 安裝時需明確回報 null：{out}");
    assert!(j["doctor_hint"].as_str().is_some(), "首次安裝需提供 doctor_hint：{out}");
    assert!(j["console_hint"].as_str().is_some(), "首次安裝需提供 console_hint：{out}");
    assert!(t.config_dir().join("profiles").join("default.yaml").exists());
    assert!(t.calls().iter().any(|c| c.join(" ").contains("/Create /XML")));
    let cur = sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap();
    assert!(cur.previous.is_none());
}

#[test]
fn revert_handoff_unsupported_new_daemon_keeps_journal() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version("0.4.0")
        .with_new_daemon_handoff_script(&["{\"ok\":false,\"error_code\":\"METHOD_NOT_FOUND\"}"]);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(j["update"]["reverted"], false);
    assert_eq!(j["update"]["revert_pending"], true);
    assert_eq!(j["update"]["revert_error"]["error_code"], "METHOD_NOT_FOUND");
    assert_eq!(j["update"]["revert_error"]["phase"], "update_revert");
    assert_eq!(j["update"]["revert_error"]["probe"], "daemon.handoff_stop");
    assert_eq!(j["update"]["revert_error"]["handoff_outcome"], "refused");
    let hint = j["update"]["revert_error"]["hint"].as_str().unwrap();
    assert!(hint.contains("serialwrap daemon status") && hint.contains("serialwrap daemon stop"));
    assert_eq!(
        sw_cli::install_layout::read_current(&t.root())
            .unwrap()
            .unwrap()
            .bundle_version,
        CURRENT_VERSION
    );
    assert!(t.rpc().requests().iter().all(|request| request.1 != "daemon.stop"));
    assert!(!t.calls().iter().any(|call| call.get(1).map(String::as_str) == Some("/End")));
    assert!(t.journal_json().is_some());
}

#[test]
fn revert_handoff_recv_timeout_no_hard_stop() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version("0.4.0")
        .with_rpc_recv_timeout(TestEnv::win_endpoint(), "alias.list")
        .with_new_daemon_handoff_script(&["<recv_timeout>"]);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(j["error_code"], "INTERNAL_ERROR");
    assert_eq!(j["update"]["revert_pending"], true);
    assert_eq!(j["update"]["revert_error"]["error_code"], "DEVICE_STILL_HELD");
    assert_eq!(j["update"]["revert_error"]["probe"], "daemon.handoff_stop");
    assert_eq!(j["update"]["revert_error"]["handoff_outcome"], "unknown");
    assert!(!j["update"]["revert_error"]["pids"].as_array().unwrap().is_empty());
    assert!(j["update"]["revert_error"]["hint"].as_str().unwrap().contains("serialwrap daemon status"));
    assert!(!t.calls().iter().any(|c| c.get(1).map(String::as_str) == Some("/End")));
    assert!(t.rpc().requests().iter().all(|request| request.1 != "daemon.stop"));
    assert!(t.journal_json().is_some());
}

#[test]
fn revert_new_daemon_rpc_down_process_alive_defers() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_rpc_down();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(j["update"]["revert_pending"], true, "{out}");
    assert_eq!(j["update"]["revert_error"]["error_code"], "DEVICE_STILL_HELD", "{out}");
    assert_eq!(j["update"]["revert_error"]["probe"], "daemon.handoff_stop", "{out}");
    assert_eq!(j["update"]["revert_error"]["handoff_outcome"], "refused", "{out}");
    assert!(!j["update"]["revert_error"]["pids"].as_array().unwrap().is_empty(), "{out}");
    assert!(t.journal_json().is_some());
}

#[test]
fn rollback_revert_refuses_while_previous_daemon_pushing() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, Some("0.4.0"))
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_new_daemon_handoff_script(&[BUSY_PUSH]);
    let (rc, out, _) = t.run(&["setup", "--rollback"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(j["rollback"]["reverted"], false);
    assert_eq!(j["rollback"]["revert_pending"], true);
    assert_eq!(j["rollback"]["revert_error"]["error_code"], "SESSION_BUSY", "{out}");
    assert_eq!(j["rollback"]["revert_error"]["phase"], "update_revert", "{out}");
    assert_eq!(j["rollback"]["revert_error"]["handoff"], "refused", "{out}");
    assert_eq!(j["rollback"]["revert_error"]["busy"][0]["ops"][0], "file.push", "{out}");
    assert_eq!(sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version, "0.4.0", "Previous 已切換，但 busy handoff 阻止回復 Current；journal 應保留供重試");
    assert_eq!(t.rpc().requests().iter().filter(|request| request.1 == "daemon.handoff_stop").count(), 2);
    assert!(t.rpc().requests().iter().all(|request| request.1 != "daemon.stop"));
    assert!(!t.calls().iter().any(|call| call.get(1).map(String::as_str) == Some("/End")));
    assert!(t.journal_json().is_some());
}

#[test]
fn update_systemd_system_hold_needs_sudo() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("systemd-system", true, true)
        .with_idle_daemon_default(4242);
    t.service().respond(sw_pal::service_ctl::ServiceResult {
        ok: false,
        mode: "systemd-system".into(),
        action: "hold_autostart".into(),
        rc: Some(1),
        stdout: None,
        stderr: None,
        error_code: Some("NEEDS_SUDO".into()),
        hint: Some("需要 sudo".into()),
        phase: Some("autostart_hold".into()),
    });
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase")),
        ("NEEDS_SUDO", "update_autostart_hold")
    );
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.handoff_stop" && r.1 != "daemon.stop"));
}

#[test]
fn update_hold_failure_sends_no_stop_rpc() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    t.service().respond(sw_pal::service_ctl::ServiceResult {
        ok: false,
        mode: "systemd-user".into(),
        action: "hold_autostart".into(),
        rc: Some(1),
        stdout: None,
        stderr: None,
        error_code: Some("INTERNAL_ERROR".into()),
        hint: None,
        phase: Some("autostart_hold".into()),
    });
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 2);
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "update_autostart_hold", "autostart_hold_unverified")
    );
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.handoff_stop" && r.1 != "daemon.stop"));
}

#[test]
fn update_no_daemon_still_holds_until_switch() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("systemd-user", true, false)
        .with_rpc_refused_default()
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let (rc, _, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 0);
    let o = t.event_order();
    assert!(o.index_of("journal:stop_supervisor") < o.index_of("service:hold_autostart"));
    assert!(o.index_of("journal:entries_switching") < o.index_of("service:release_autostart:true"));
    assert!(methods(&t).iter().all(|m| m != "daemon.handoff_stop" && m != "daemon.stop"));
}

#[test]
fn update_on_demand_holds_autostart_lock_until_new_daemon_started() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_config("supervision_mode: on-demand\n")
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    t.process().observe_lock_at_spawn(t.run_dir().join("autostart.lock"));
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(t.process().spawn_count(), 1);
    assert_eq!(t.process().spawn_lock_held(), vec![true], "spawn 時仍須持有 autostart.lock");
    assert!(!t.autostart_lock_held(), "驗收完成後必須釋放 autostart.lock");
    let start_step = json(&out)["update"]["steps"].as_array().unwrap().iter()
        .find(|step| step["step"] == "start_and_verify").unwrap().clone();
    assert_eq!(start_step["detail"]["daemon_version"], CURRENT_VERSION);
}

#[test]
fn update_busy_handoff_releases_hold() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_rpc_ok_default(
            "daemon.handoff_stop",
            "{\"ok\":false,\"error_code\":\"SESSION_BUSY\",\"busy\":[{\"com\":\"COM0\",\"state\":\"READY\",\"foreground_busy\":true,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false,\"ops\":[\"file.push\"]}]}",
        );
    let (rc, _, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2);
    let o = t.event_order();
    assert!(o.index_of("rpc:daemon.handoff_stop") < o.index_of("service:release_autostart:true"));
    assert_eq!(t.service().hold_state_now(), HoldState::NotHeld);
}

#[test]
fn update_relaunched_instance_rehandoff_ok_continues() {
    let current_status = health_status(5252, CURRENT_VERSION, true);
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_supervisor_ignores_hold()
        .with_restart_on_failure()
        .with_daemon_exit_code_after_handoff(1)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch_seq("health.status", &[
            "{\"ok\":true,\"pid\":5252,\"version\":\"0.4.0\",\"wal\":{\"healthy\":true}}",
            current_status.as_str(),
        ]);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0, "{out}");
    let response = json(&out);
    assert_eq!(response["ok"], true);
    let start_step = response["update"]["steps"].as_array().unwrap().iter()
        .find(|step| step["step"] == "start_and_verify").unwrap();
    assert_eq!(start_step["detail"]["daemon_version"], CURRENT_VERSION);
    let stop_step = response["update"]["steps"].as_array().unwrap().iter()
        .find(|step| step["step"] == "stop_supervisor").unwrap();
    let chain = stop_step["detail"]["handoff_chain"].as_array().unwrap();
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[0]["pid"], 4242);
    assert_eq!(chain[1]["pid"], 9000);
    assert_eq!(chain[1]["relaunched"], true);
    assert_ne!(chain[0]["token"], chain[1]["token"]);
    assert_eq!(handoffs(&t), 2);
    assert!(acts(&t).iter().all(|action| action != "hard_stop"));
    assert_eq!(
        sw_cli::install_layout::read_current(&t.root())
            .unwrap()
            .unwrap()
            .bundle_version,
        CURRENT_VERSION
    );
}

#[test]
fn update_hard_stop_never_targets_relaunched_identity() {
    let t = TestEnv::windows()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_supervisor_ignores_hold()
        .with_restart_on_failure()
        .with_daemon_exit_code_after_handoff(1)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch("health.status", r#"{"ok":true,"pid":9000,"version":"0.4.0"}"#)
        .with_new_daemon_handoff_script(&[BUSY_PUSH]);
    let config_before = t.config_bytes();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let response = json(&out);
    assert_eq!(response["error_code"], "SESSION_BUSY", "{out}");
    assert_eq!(response["relaunched"]["pid"], 9000);
    assert_eq!(response["busy"][0]["com"], "COM0");
    assert_eq!(handoffs(&t), 2);
    assert!(acts(&t).iter().all(|a| a != "hard_stop"));
    assert_eq!(config_before, t.config_bytes());
    assert_eq!(sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version, "0.4.0");
    assert_eq!(t.service().hold_state_now(), HoldState::NotHeld);
}

#[test]
fn update_relaunch_loop_aborts_without_switch() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_supervisor_ignores_hold()
        .with_restart_on_failure()
        .with_daemon_exit_code_after_handoff(1)
        .with_new_daemon_handoff_pids(&[9000, 9001, 9002]);
    let config_before = t.config_bytes();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("DEVICE_STILL_HELD", "update_confirm_released", "relaunch_loop"), "{out}");
    assert_eq!(j["pids"].as_array().unwrap().len(), 3);
    assert_eq!(handoffs(&t), 3);
    assert_eq!(t.event_order().count_prefix("journal:entries_switching"), 0);
    assert!(acts(&t).iter().all(|action| action != "hard_stop"));
    assert_eq!(config_before, t.config_bytes());
    assert_eq!(sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version, "0.4.0");
    assert_eq!(t.service().hold_state_now(), HoldState::NotHeld);
}

#[test]
fn update_instance_before_start_rehandoff() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_instance_appears_at("entries_switching:after_effect", 5252, &[])
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(json(&out)["ok"], true);
    assert_eq!(handoffs(&t), 2, "切換後出現的 5252 必須先重新交接");
    assert!(acts(&t).iter().all(|action| action != "hard_stop"));
    let order = t.event_order();
    assert!(order.index_of_nth("rpc:daemon.handoff_stop", 1) < order.index_of("service:release_autostart:true"));
    assert!(order.index_of("service:release_autostart:true") < order.index_of("service:start"));
    assert_eq!(
        sw_cli::install_layout::read_current(&t.root())
            .unwrap()
            .unwrap()
            .bundle_version,
        CURRENT_VERSION
    );
}

#[test]
fn revert_rehold_before_new_daemon_handoff() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_restart_on_failure()
        .with_new_daemon_reporting_version("0.4.0");
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(j["update"]["reverted"], true, "{out}");
    assert_eq!(j["update"]["revert_pending"], false, "{out}");
    assert_eq!(j["update"]["revert_error"], serde_json::Value::Null);
    assert_eq!(handoffs(&t), 2, "原 daemon 與新版 daemon 都必須各自交接");
    let order = t.event_order();
    assert!(order.index_of_nth("service:hold_autostart", 1) < order.index_of_nth("rpc:daemon.handoff_stop", 1));
    assert_eq!(t.service().hold_state_now(), HoldState::NotHeld);
    assert!(!t.autostart_lock_held(), "on-demand rollback 完成後必須釋放 autostart.lock");
    assert!(acts(&t).iter().all(|action| action != "hard_stop"));
    assert_eq!(sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version, "0.4.0");
    assert!(t.journal_json().is_none());
}

#[test]
fn revert_deferred_releases_hold() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version("0.4.0")
        .with_new_daemon_handoff_script(&[BUSY_PUSH]);
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(j["error_code"], "INTERNAL_ERROR");
    assert_eq!(j["phase"], "update_start_and_verify");
    assert_eq!(j["update"]["revert_pending"], true);
    assert_eq!(j["update"]["reverted"], false);
    assert_eq!(j["update"]["revert_error"]["error_code"], "SESSION_BUSY");
    assert_eq!(j["update"]["revert_error"]["phase"], "update_revert");
    assert_eq!(j["update"]["revert_error"]["handoff"], "refused");
    assert_eq!(j["update"]["revert_error"]["busy"][0]["ops"][0], "file.push");
    let journal_path = t.root().root.join("install-journal.json");
    let journal_before = std::fs::read(&journal_path).unwrap();
    let journal_json = serde_json::from_slice::<serde_json::Value>(&journal_before).unwrap();
    assert_eq!(journal_json["step"], "start_and_verify");
    let endpoint = t.isolated_endpoint(&t.default_socket());
    t.rpc().respond(&endpoint, "daemon.handoff_stop", "{\"ok\":true,\"stopping\":true,\"handoff_token\":\"0123456789abcdef0123456789abcdef\"}");
    let recovered = t.recover().expect("deferred revert must remain recoverable");
    assert!(recovered.ok, "{:?}", recovered.reason);
    assert_eq!(recovered.restored["daemon_version"], "0.4.0");
    assert_eq!(sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version, "0.4.0");
    assert!(!journal_path.exists());
    assert_eq!(t.service().hold_state_now(), HoldState::NotHeld);
}

#[test]
fn revert_deferred_on_demand_recovery_waits_for_new_daemon_ordered_shutdown() {
    // S1 出口 A/B B 輪（2026-10-30）黑箱 test_revert_new_daemon_push_not_aborted_l15 的確定性對應：on-demand 更新驗證失敗，
    // 回退因 file.push 延後（revert_pending）；push 完成後 recover_journal 對目前版本 daemon 交接成功，daemon 於 3 s 排空窗口後
    // 關閉監聽，SC-11 有序關機使行程於 grant 後 12 s 才結束。舊實作 grant 起 10 s 即回 TIMEOUT／handoff_timeout 並保留 journal。
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("on-demand", true, true)
        .with_config("supervision_mode: on-demand\n")
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version("0.4.0")
        .with_new_daemon_handoff_script(&[BUSY_PUSH]);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(j["update"]["revert_pending"], true, "{out}");
    assert_eq!(j["update"]["revert_error"]["error_code"], "SESSION_BUSY", "{out}");
    let journal_path = t.root().root.join("install-journal.json");
    assert!(journal_path.exists());
    let endpoint = t.isolated_endpoint(&t.default_socket());
    let new_pid = 5252;
    t.rpc().respond(&endpoint, "daemon.handoff_stop", "{\"ok\":true,\"stopping\":true,\"handoff_token\":\"0123456789abcdef0123456789abcdef\"}");
    t.rpc().clear_stop_after_send(&endpoint, "daemon.handoff_stop");
    let rpc = std::sync::Arc::clone(t.rpc());
    let clock = std::sync::Arc::clone(t.clock());
    let gate_endpoint = endpoint.clone();
    let handoffs_before = t.rpc().request_count(&endpoint, "daemon.handoff_stop");
    let granted_at = std::sync::Mutex::new(None);
    let listener_closed = std::sync::atomic::AtomicBool::new(false);
    t.procs().alive_while(new_pid, std::sync::Arc::new(move || {
        if rpc.request_count(&gate_endpoint, "daemon.handoff_stop") == handoffs_before {
            return !rpc.is_stopped(&gate_endpoint);
        }
        let now = clock.elapsed();
        let at = *granted_at.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(now);
        if now < at + std::time::Duration::from_secs(3) {
            return true;
        }
        if !listener_closed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            rpc.stop_endpoint(&gate_endpoint);
        }
        // 12 s 前為有序關機中的舊行程；之後只剩復原後重新拉起的實例（endpoint 復活）才算存活。
        now < at + std::time::Duration::from_secs(12) || !rpc.is_stopped(&gate_endpoint)
    }));
    let recovered = t.recover().expect("deferred revert must remain recoverable");
    assert!(recovered.ok, "{:?} {:?} {:?}", recovered.error_code, recovered.reason, recovered.message);
    assert_eq!(recovered.restored["daemon_version"], "0.4.0");
    assert_eq!(sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version, "0.4.0");
    assert!(!journal_path.exists());
}

#[test]
fn journal_recovery_release_failure_keeps_journal() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("systemd-user", true, true)
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version("0.4.0")
        .with_crash_at("backup_complete:after_effect");
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    let journal_path = t.root().root.join("install-journal.json");
    let journal_before = std::fs::read(&journal_path).unwrap();
    t.service().respond(sw_pal::service_ctl::ServiceResult {
        ok: false,
        mode: "systemd-user".into(),
        action: "release_autostart:true".into(),
        rc: Some(1),
        stdout: None,
        stderr: None,
        error_code: Some("INTERNAL_ERROR".into()),
        hint: None,
        phase: Some("autostart_release".into()),
    });
    let rec = t.recover().unwrap();
    assert_eq!(rec.ok, false);
    assert_eq!(rec.journal_kept, true);
    assert_eq!(rec.error_code, Some("INTERNAL_ERROR"));
    assert_eq!(rec.reason.as_deref(), Some("autostart_release_failed"));
    assert_eq!(std::fs::read(&journal_path).unwrap(), journal_before, "釋放失敗時 journal 必須逐位元組保留");
    t.service().respond(sw_pal::service_ctl::ServiceResult {
        ok: true,
        mode: "systemd-user".into(),
        action: "release_autostart:true".into(),
        rc: Some(0),
        stdout: None,
        stderr: None,
        error_code: None,
        hint: None,
        phase: Some("autostart_release".into()),
    });
    let recovered = t.recover().expect("release failure must be retryable");
    assert!(recovered.ok, "{:?}", recovered.reason);
    assert!(!journal_path.exists());
    assert_eq!(recovered.from_step, "backup_complete");
}

#[test]
fn update_interrupt_injection_every_point_releases_hold() {
    for point in CRASH_POINTS {
        let t = TestEnv::posix()
            .with_install_root()
            .with_installed("0.4.0")
        .with_current("0.4.0", None)
            .with_bundle(CURRENT_VERSION)
            .with_supervisor_state("systemd-user", true, true)
            .with_idle_daemon_default(4242)
            .with_new_daemon_reporting_version(CURRENT_VERSION)
            .with_restart_on_failure()
            .with_crash_at(point);
        let t = if point.starts_with("revert_to_previous:") {
            t.with_new_daemon_reporting_version("0.4.0")
        } else {
            t
        };
        let t = if *point == "start_and_verify:after_effect" || *point == "start_and_verify:started" || point.starts_with("revert_to_previous:") {
            t
        } else {
            t.with_rpc_after_relaunch("health.status", "{\"ok\":true,\"pid\":5252,\"version\":\"0.4.0\",\"wal\":{\"healthy\":true}}")
        };
        assert_eq!(t.run_from_bundle(&["setup"]).0, 137, "{point}");
        assert!(t.service().relaunches().is_empty(), "{point}: 中斷前不得 relaunch");
        let mut t = t;
        t.clear_crash();
        let t = t.with_new_daemon_reporting_version("0.4.0");
        let _ = t.recover();
        assert_eq!(t.service().hold_state_now(), HoldState::NotHeld, "{point}: 復原後 hold 必須撤銷");
    }
}
