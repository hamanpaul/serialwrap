//! issue 171：CLI 端的記錄等級傳遞（L2）與連線失敗的 endpoint 顯示（L8）。
//!
//! 測試名稱以列號開頭；L8 的 errno 以真實執行檔連到不存在的 socket／關閉的 loopback 埠取得。
mod support;

use std::path::Path;
use std::process::Command;

use support::*;
use sw_cli::cli_trace::describe_connect_failure;

fn first_spawn_env(t: &TestEnv, key: &str) -> Option<Vec<u8>> {
    let spawns = t.process().spawns();
    let (_, env, _) = spawns.first()?;
    env.iter()
        .find(|(k, _)| k.as_encoded_bytes() == key.as_bytes())
        .map(|(_, v)| v.as_encoded_bytes().to_vec())
}

fn posix_start(extra: &[(&str, &str)], argv: &[&str]) -> TestEnv {
    let mut t0 = TestEnv::posix();
    for (k, v) in extra {
        t0 = t0.with_var(k, v);
    }
    let sock = t0.default_socket();
    let t = t0
        .with_manifest_launcher()
        .with_process()
        .with_rpc_after_spawn(&sock, &["health.ping", "health.status"]);
    let (rc, out, err) = t.run(argv);
    assert_eq!(rc, 0, "{out}\n{err}");
    t
}

// ---------------------------------------------------------------------------
// L2：`-v`／`-vv` 只影響 CLI；`daemon start` 時把等級傳給啟動的 daemon
// ---------------------------------------------------------------------------

#[test]
fn l2_v_daemon_start_passes_info_to_spawned_daemon() {
    let t = posix_start(&[], &["-v", "daemon", "start"]);
    assert_eq!(
        first_spawn_env(&t, "SERIALWRAP_LOG_LEVEL"),
        Some(b"info".to_vec())
    );
}

#[test]
fn l2_vv_daemon_start_passes_debug_and_overrides_env() {
    let t = posix_start(
        &[("SERIALWRAP_LOG_LEVEL", "error")],
        &["-vv", "daemon", "start"],
    );
    assert_eq!(
        first_spawn_env(&t, "SERIALWRAP_LOG_LEVEL"),
        Some(b"debug".to_vec())
    );
}

#[test]
fn l2_daemon_start_without_v_leaves_level_unset() {
    let t = posix_start(&[], &["daemon", "start"]);
    assert_eq!(first_spawn_env(&t, "SERIALWRAP_LOG_LEVEL"), None);
}

#[test]
fn l2_windows_v_daemon_start_passes_info() {
    let t = TestEnv::windows()
        .with_manifest_launcher()
        .with_process()
        .with_rpc_after_spawn(TestEnv::win_endpoint(), &["health.ping", "health.status"]);
    let (rc, out, err) = t.run(&["-v", "daemon", "start"]);
    assert_eq!(rc, 0, "{out}\n{err}");
    assert_eq!(
        first_spawn_env(&t, "SERIALWRAP_LOG_LEVEL"),
        Some(b"info".to_vec())
    );
}

/// L10：daemon 在就緒前結束（參數錯誤、allowlist 拒絕、狀態目錄建不出來）時記錄檔還沒安裝。`-v` 在錯誤行之後多印一行
/// 結束碼與查看原因的方法；stdout 不變，不帶 `-v` 時 stderr 也不變。
#[test]
fn l10_v_daemon_start_explains_exit_before_ready() {
    for argv in [&["-v", "daemon", "start"][..], &["-vv", "daemon", "start"][..]] {
        let t = TestEnv::posix().with_manifest_launcher().with_spawn_exits(2);
        let (rc, out, err) = t.run(argv);
        assert_eq!(rc, 2);
        assert!(out.starts_with("{\"error_code\":\"DAEMON_EXITED\",\"ok\":false,\"pid\":"), "{out}");
        assert!(out.ends_with(",\"returncode\":2}\n"), "stdout 不變：{out}");
        let lines: Vec<&str> = err.lines().collect();
        let at = lines
            .iter()
            .position(|l| *l == "serialwrap: daemon start failed: DAEMON_EXITED")
            .unwrap_or_else(|| panic!("缺錯誤行：{err}"));
        assert_eq!(
            lines[at + 1..],
            ["serialwrap: daemon 在就緒前結束 returncode=2；以相同參數執行 `serialwrap daemon start --foreground` 可在終端機看到原因"],
            "{argv:?}"
        );
    }
}

#[test]
fn l10_without_v_exit_before_ready_is_unchanged() {
    let t = TestEnv::posix().with_manifest_launcher().with_spawn_exits(2);
    let (rc, _, err) = t.run(&["daemon", "start"]);
    assert_eq!(rc, 2);
    assert_eq!(err, "serialwrap: daemon start failed: DAEMON_EXITED\n");
}

#[test]
fn l2_v_on_other_command_autostart_does_not_pass_level() {
    // 其他命令的 -v 只影響 CLI：`-v session list` 觸發 on-demand 自動啟動時，啟動的 daemon 不帶等級。
    const SESSION_LIST_OK: &str = r#"{"ok":true,"sessions":[]}"#;
    let t = TestEnv::windows()
        .with_rpc_refused_then_ok(TestEnv::win_endpoint(), "session.list", SESSION_LIST_OK)
        .with_manifest_launcher()
        .with_process()
        .with_rpc_after_spawn(TestEnv::win_endpoint(), &["health.ping", "health.status"]);
    let (rc, out, err) = t.run(&["-v", "session", "list"]);
    assert_eq!(rc, 0, "{out}\n{err}");
    assert!(err.contains("已自動啟動"), "須經 on-demand 自動啟動：{err}");
    assert_eq!(t.process().spawn_count(), 1);
    assert_eq!(first_spawn_env(&t, "SERIALWRAP_LOG_LEVEL"), None);
}

// ---------------------------------------------------------------------------
// L8：連線失敗時顯示 endpoint、來源與 errno
// ---------------------------------------------------------------------------

#[test]
fn l8_unix_home_prefix_shown_as_tilde() {
    assert_eq!(
        describe_connect_failure("/var/hu/run/x.sock", "--socket", Some("/var/hu"), Some(2), Some("ENOENT")),
        "serialwrap: 連線失敗 endpoint=\"~/run/x.sock\" transport=unix source=\"--socket\" errno=2 errno_name=ENOENT"
    );
    assert_eq!(
        describe_connect_failure("unix:///var/hu/x.sock", "config.yaml -> canonical fallback", Some("/var/hu/"), Some(111), Some("ECONNREFUSED")),
        "serialwrap: 連線失敗 endpoint=\"~/x.sock\" transport=unix source=\"config.yaml -> canonical fallback\" errno=111 errno_name=ECONNREFUSED"
    );
}

#[test]
fn l8_unix_outside_home_and_sibling_prefix_kept_verbatim() {
    assert_eq!(
        describe_connect_failure("/var/hu2/x.sock", "default", Some("/var/hu"), None, None),
        "serialwrap: 連線失敗 endpoint=\"/var/hu2/x.sock\" transport=unix source=\"default\" errno=- errno_name=-"
    );
    assert_eq!(
        describe_connect_failure("/run/x\n.sock", "default", None, None, None),
        "serialwrap: 連線失敗 endpoint=\"/run/x\\n.sock\" transport=unix source=\"default\" errno=- errno_name=-"
    );
}

#[test]
fn l8_tcp_shows_host_port_including_ipv6_brackets() {
    assert_eq!(
        describe_connect_failure("tcp://127.0.0.1:48700", "--endpoint", Some("/var/hu"), Some(10061), Some("WSAECONNREFUSED")),
        "serialwrap: 連線失敗 endpoint=\"127.0.0.1:48700\" transport=tcp source=\"--endpoint\" errno=10061 errno_name=WSAECONNREFUSED"
    );
    assert_eq!(
        describe_connect_failure("tcp://[::1]:5", "--endpoint", None, None, None),
        "serialwrap: 連線失敗 endpoint=\"[::1]:5\" transport=tcp source=\"--endpoint\" errno=- errno_name=-"
    );
}

fn real_cli(home: &Path, args: &[&str]) -> (i32, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_serialwrap"))
        .args(args)
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("執行 serialwrap");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[cfg(all(test, unix))]
#[test]
fn l8_real_cli_unix_enoent_line_after_error_line() {
    let home = tempfile::tempdir().unwrap();
    let sock = home.path().join("nope.sock");
    let sock_s = sock.display().to_string();
    let (rc, _out, err) = real_cli(home.path(), &["-v", "--socket", &sock_s, "session", "list"]);
    assert_eq!(rc, 2, "{err}");
    let lines: Vec<&str> = err.lines().collect();
    assert_eq!(lines.len(), 3, "trace 行、錯誤行、連線失敗行：{err}");
    assert!(
        lines[0].starts_with("{\"endpoint_transport\":\"unix\""),
        "{err}"
    );
    assert_eq!(
        lines[2],
        "serialwrap: 連線失敗 endpoint=\"~/nope.sock\" transport=unix source=\"--socket\" errno=2 errno_name=ENOENT"
    );
}

#[cfg(all(test, unix))]
#[test]
fn l8_real_cli_tcp_refused_shows_host_port() {
    let home = tempfile::tempdir().unwrap();
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let ep = format!("tcp://127.0.0.1:{port}");
    let (rc, _out, err) = real_cli(home.path(), &["-v", "--socket", &ep, "session", "list"]);
    assert_eq!(rc, 2, "{err}");
    let last = err.lines().last().unwrap_or_default();
    assert_eq!(
        last,
        format!("serialwrap: 連線失敗 endpoint=\"127.0.0.1:{port}\" transport=tcp source=\"--socket\" errno=111 errno_name=ECONNREFUSED")
    );
}

#[cfg(all(test, unix))]
#[test]
fn l8_without_v_stderr_has_no_extra_line() {
    let home = tempfile::tempdir().unwrap();
    let sock = home.path().join("nope.sock").display().to_string();
    let (rc, _out, err) = real_cli(home.path(), &["--socket", &sock, "session", "list"]);
    assert_eq!(rc, 2, "{err}");
    assert_eq!(err.lines().count(), 1, "未加 -v 時 stderr 不變：{err}");
    assert!(!err.contains("連線失敗 endpoint="), "{err}");
}
