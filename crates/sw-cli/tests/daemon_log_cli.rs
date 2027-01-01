//! issue 171：CLI 端的記錄等級傳遞（L2）與連線失敗的 endpoint 顯示（L8）；issue 487：背景 daemon 的工作目錄（C）。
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
        .envs(support::coverage_env())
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

// ---------------------------------------------------------------------------
// F8（FR-io-08）：CLI 提示依最後一次嘗試的失敗階段決定
// ---------------------------------------------------------------------------

fn conn_reset_err() -> sw_pal::traits::PalError {
    sw_pal::traits::PalError::new(
        sw_pal::PalErrorKind::Io,
        Some(104),
        None,
        "Connection reset by peer",
        "[Errno 104] Connection reset by peer",
    )
}

fn broken_pipe_err() -> sw_pal::traits::PalError {
    sw_pal::traits::PalError::new(
        sw_pal::PalErrorKind::BrokenPipe,
        Some(32),
        None,
        "Broken pipe",
        "[Errno 32] Broken pipe",
    )
}

/// F8：connect 逾時（error_code=TIMEOUT，階段=Connect）必須印連線提示，不得印「請求可能已送達」。
#[test]
fn f8_connect_timeout_prints_connect_hint_not_maybe_sent() {
    let t = TestEnv::posix();
    let sock = t.default_socket();
    let t = t.with_rpc_refused_kind(&sock, sw_pal::PalErrorKind::TimedOut);
    let (rc, out, err) = t.run(&["-v", "session", "list"]);
    assert_eq!(rc, 2, "{out}\n{err}");
    assert!(out.contains("\"error_code\":\"TIMEOUT\""), "{out}");
    assert!(
        err.contains("serialwrap: 連線失敗 endpoint="),
        "connect 逾時須印連線提示：{err}"
    );
    assert!(
        !err.contains("請求可能已送達"),
        "connect 逾時尚未送出請求：{err}"
    );
}

/// F8：connect 拒絕與解析端點失敗（resolve_tcp）印連線提示，不印「請求可能已送達」。
#[test]
fn f8_connect_refused_and_resolve_failure_print_connect_hint() {
    // (1) connect 拒絕
    let t = TestEnv::posix();
    let sock = t.default_socket();
    let t = t.with_rpc_refused(&sock);
    let (rc, out, err) = t.run(&["-v", "session", "list"]);
    assert_eq!(rc, 2, "{out}\n{err}");
    assert!(err.contains("serialwrap: 連線失敗 endpoint="), "{err}");
    assert!(!err.contains("請求可能已送達"), "{err}");

    // (2) TCP 解析失敗
    let t2 = TestEnv::posix();
    t2.rpc().fail_resolve(
        "unresolvable.invalid",
        sw_pal::traits::PalError::new(
            sw_pal::PalErrorKind::Io,
            Some(-2),
            None,
            "Name or service not known",
            "[Errno -2] Name or service not known",
        ),
    );
    let (rc2, out2, err2) = t2.run(&[
        "-v",
        "--endpoint",
        "tcp://unresolvable.invalid:48700",
        "session",
        "list",
    ]);
    assert_eq!(rc2, 2, "{out2}\n{err2}");
    assert!(
        err2.contains("serialwrap: 連線失敗 endpoint="),
        "端點解析失敗須印連線提示：{err2}"
    );
    assert!(!err2.contains("請求可能已送達"), "{err2}");
}

/// F8：AF_UNIX 不可用（獨立的失敗階段，不併入 connect）同樣在送出前失敗，印連線提示、不印「請求可能已送達」。
#[test]
fn f8_no_af_unix_prints_connect_hint() {
    let t = TestEnv::windows();
    let (rc, out, err) = t.run(&[
        "-v",
        "--endpoint",
        "unix:///run/sw-f8/serialwrapd.sock",
        "session",
        "list",
    ]);
    assert_eq!(rc, 2, "{out}\n{err}");
    assert!(out.contains("\"error_code\":\"SOCKET_ERROR\""), "{out}");
    assert!(
        err.contains("serialwrap: 連線失敗 endpoint=") && err.contains("transport=unix"),
        "AF_UNIX 不可用須印連線提示：{err}"
    );
    assert!(!err.contains("請求可能已送達"), "{err}");
}

/// F8：send 失敗（SOCKET_ERROR 與 TIMEOUT）必須寫明「請求可能已送達」，不得顯示為連線失敗。
#[test]
fn f8_send_failure_prints_maybe_sent_not_connect_failed() {
    // (1) send BrokenPipe（error_code=SOCKET_ERROR）
    let t = TestEnv::posix();
    let sock = t.default_socket();
    t.rpc().send_error(&sock, "command.submit", broken_pipe_err());
    let (rc, out, err) = t.run(&["-v", "cmd", "submit", "--selector", "COM0", "--cmd", "echo f8"]);
    assert_eq!(rc, 2, "{out}\n{err}");
    assert!(out.contains("\"error_code\":\"SOCKET_ERROR\""), "{out}");
    assert!(
        err.contains("請求可能已送達"),
        "send 失敗須寫明請求可能已送達：{err}"
    );
    assert!(
        !err.contains("serialwrap: 連線失敗"),
        "send 失敗不得顯示為連線失敗：{err}"
    );

    // (2) send TimedOut（error_code=TIMEOUT）
    let t2 = TestEnv::posix();
    let sock2 = t2.default_socket();
    t2.rpc().send_error(
        &sock2,
        "command.submit",
        sw_pal::traits::PalError::plain(sw_pal::PalErrorKind::TimedOut, "timed out"),
    );
    let (rc2, out2, err2) = t2.run(&["-v", "cmd", "submit", "--selector", "COM0", "--cmd", "echo f8"]);
    assert_eq!(rc2, 2, "{out2}\n{err2}");
    assert!(out2.contains("\"error_code\":\"TIMEOUT\""), "{out2}");
    assert!(
        err2.contains("請求可能已送達"),
        "send 逾時須寫明請求可能已送達：{err2}"
    );
    assert!(
        !err2.contains("serialwrap: 連線失敗"),
        "send 逾時不得顯示為連線失敗：{err2}"
    );
}

/// F8：recv 失敗（connection reset、逾時、EOF 空回應）必須寫明「請求可能已送達」，不得顯示為連線失敗。
#[test]
fn f8_recv_failure_prints_maybe_sent_not_connect_failed() {
    // (1) recv ConnectionReset（error_code=SOCKET_ERROR，正是 FR-io-08 報告情境）
    let t = TestEnv::posix();
    let sock = t.default_socket();
    t.rpc().recv_error(&sock, "command.submit", conn_reset_err());
    let (rc, out, err) = t.run(&["-v", "cmd", "submit", "--selector", "COM0", "--cmd", "echo f8"]);
    assert_eq!(rc, 2, "{out}\n{err}");
    assert!(out.contains("\"error_code\":\"SOCKET_ERROR\""), "{out}");
    assert!(
        err.contains("請求可能已送達"),
        "recv reset 須寫明請求可能已送達：{err}"
    );
    assert!(
        !err.contains("serialwrap: 連線失敗"),
        "recv reset 不得顯示為連線失敗：{err}"
    );

    // (2) recv TimedOut（error_code=TIMEOUT）
    let t2 = TestEnv::posix();
    let sock2 = t2.default_socket();
    let t2 = t2
        .with_rpc_ok(&sock2, "command.submit", r#"{"ok":true}"#)
        .with_rpc_recv_timeout(&sock2, "command.submit");
    let (rc2, out2, err2) = t2.run(&["-v", "cmd", "submit", "--selector", "COM0", "--cmd", "echo f8"]);
    assert_eq!(rc2, 2, "{out2}\n{err2}");
    assert!(out2.contains("\"error_code\":\"TIMEOUT\""), "{out2}");
    assert!(
        err2.contains("請求可能已送達"),
        "recv 逾時須寫明請求可能已送達：{err2}"
    );
    assert!(
        !err2.contains("serialwrap: 連線失敗"),
        "recv 逾時不得顯示為連線失敗：{err2}"
    );

    // (3) send 成功後連線關閉（EMPTY_RESPONSE）
    let t3 = TestEnv::posix();
    let sock3 = t3.default_socket();
    let t3 = t3
        .with_rpc_ok(&sock3, "command.submit", r#"{"ok":true}"#)
        .with_rpc_fail_after_send(&sock3, "command.submit");
    let (rc3, out3, err3) = t3.run(&["-v", "cmd", "submit", "--selector", "COM0", "--cmd", "echo f8"]);
    assert_eq!(rc3, 2, "{out3}\n{err3}");
    assert!(out3.contains("\"error_code\":\"EMPTY_RESPONSE\""), "{out3}");
    assert!(
        err3.contains("請求可能已送達"),
        "送出後收到空回應須寫明請求可能已送達：{err3}"
    );
    assert!(!err3.contains("serialwrap: 連線失敗"), "{err3}");
}

/// F8：event RPC 同樣依最後一次失敗階段決定提示（connect 逾時→連線提示；recv／send 失敗→請求可能已送達）。
#[test]
fn f8_event_rpc_uses_last_fail_phase_for_hint() {
    // (1) event list connect timeout
    let t1 = TestEnv::posix();
    let sock1 = t1.default_socket();
    let t1 = t1.with_rpc_refused_kind(&sock1, sw_pal::PalErrorKind::TimedOut);
    let (rc1, out1, err1) = t1.run(&["-v", "event", "list"]);
    assert_eq!(rc1, 2, "{out1}\n{err1}");
    assert!(
        err1.contains("serialwrap: 連線失敗 endpoint="),
        "event connect 逾時須印連線提示：{err1}"
    );
    assert!(!err1.contains("請求可能已送達"), "{err1}");

    // (2) event list recv reset
    let t2 = TestEnv::posix();
    let sock2 = t2.default_socket();
    t2.rpc().recv_error(&sock2, "event.rule_list", conn_reset_err());
    let (rc2, out2, err2) = t2.run(&["-v", "event", "list"]);
    assert_eq!(rc2, 2, "{out2}\n{err2}");
    assert!(
        err2.contains("請求可能已送達"),
        "event recv 失敗須寫明請求可能已送達：{err2}"
    );
    assert!(
        !err2.contains("serialwrap: 連線失敗"),
        "event recv 失敗不得印成連線失敗：{err2}"
    );
}

/// F8：自動啟動後的重試以「最後一次嘗試」的失敗階段為準，不得沿用首次嘗試的 Connect 失敗。
#[test]
fn f8_autostart_retry_uses_last_attempt_phase() {
    let ep = TestEnv::win_endpoint();

    // (1) 一般 RPC：首次 Connect refused 觸發自動啟動，重試時在 recv reset 失敗 → 須印「請求可能已送達」，不得印「連線失敗」。
    let t1 = TestEnv::windows()
        .with_manifest_launcher()
        .with_process()
        .with_rpc_after_spawn(ep, &["health.ping", "health.status"]);
    t1.rpc().recv_error(ep, "command.submit", conn_reset_err());
    let (rc1, out1, err1) = t1.run(&[
        "-v",
        "cmd",
        "submit",
        "--selector",
        "COM0",
        "--cmd",
        "echo f8-retry",
    ]);
    assert_eq!(rc1, 2, "{out1}\n{err1}");
    assert!(err1.contains("已自動啟動"), "須經過自動啟動：{err1}");
    assert!(
        err1.contains("請求可能已送達"),
        "自動啟動後重試 recv 失敗須寫明請求可能已送達：{err1}"
    );
    assert!(
        !err1.contains("serialwrap: 連線失敗"),
        "自動啟動後重試 recv 失敗不得沿用首次連線失敗：{err1}"
    );

    // (2) event RPC：首次 Connect refused 觸發自動啟動，重試時在 recv reset 失敗 → 須印「請求可能已送達」。
    let t2 = TestEnv::windows()
        .with_manifest_launcher()
        .with_process()
        .with_rpc_after_spawn(ep, &["health.ping", "health.status"]);
    t2.rpc().recv_error(ep, "event.rule_list", conn_reset_err());
    let (rc2, out2, err2) = t2.run(&["-v", "event", "list"]);
    assert_eq!(rc2, 2, "{out2}\n{err2}");
    assert!(err2.contains("已自動啟動"), "須經過自動啟動：{err2}");
    assert!(
        err2.contains("請求可能已送達"),
        "event 自動啟動後重試 recv 失敗須寫明請求可能已送達：{err2}"
    );
    assert!(!err2.contains("serialwrap: 連線失敗"), "{err2}");

    // (3) 自動啟動後重試遭遇 connect 逾時 → 最後一次嘗試是 Connect 逾時，須印連線提示。
    let t3 = TestEnv::windows()
        .with_manifest_launcher()
        .with_process()
        .with_rpc_after_spawn(ep, &["health.ping", "health.status"]);
    // connect 1: session.list (refused -> autostart); 2: pre-spawn ping (refused); 3: health.ping (ok); 4: health.status (ok); 5: retry session.list -> TimedOut
    t3.rpc()
        .refuse_from_connect_with(ep, 5, sw_pal::PalErrorKind::TimedOut);
    let (rc3, out3, err3) = t3.run(&["-v", "session", "list"]);
    assert_eq!(rc3, 2, "{out3}\n{err3}");
    assert!(err3.contains("已自動啟動"), "須經過自動啟動：{err3}");
    assert!(out3.contains("\"error_code\":\"TIMEOUT\""), "{out3}");
    assert!(
        err3.contains("serialwrap: 連線失敗 endpoint="),
        "自動啟動後重試 connect 逾時須印連線提示：{err3}"
    );
    assert!(!err3.contains("請求可能已送達"), "{err3}");

    // (4) 自動啟動後重試收到業務錯誤（無傳輸失敗）→ 不得印任何傳輸提示。
    let t4 = TestEnv::windows()
        .with_manifest_launcher()
        .with_process()
        .with_rpc_after_spawn(ep, &["health.ping", "health.status"]);
    t4.rpc()
        .respond(ep, "session.list", r#"{"ok":false,"error_code":"SESSION_NOT_FOUND"}"#);
    let (rc4, out4, err4) = t4.run(&["-v", "session", "list"]);
    assert_eq!(rc4, 2, "{out4}\n{err4}");
    assert!(err4.contains("已自動啟動"), "須經過自動啟動：{err4}");
    assert!(!err4.contains("serialwrap: 連線失敗"), "{err4}");
    assert!(!err4.contains("請求可能已送達"), "{err4}");
}

// ---------------------------------------------------------------------------
// issue 487：背景 daemon 的工作目錄固定在家目錄，不占住呼叫端的目錄
// ---------------------------------------------------------------------------

#[test]
fn c1_background_daemon_runs_in_home_directory() {
    let t = posix_start(&[], &["daemon", "start"]);
    assert_eq!(t.process().spawn_cwds(), [Some(t.home())]);
}

#[test]
fn c2_relative_paths_keep_the_callers_directory() {
    for (vars, argv) in [
        (vec![], vec!["daemon", "start", "--profile-dir", "profiles"]),
        (vec![], vec!["daemon", "start", "--profile-dir", "~profiles"]),
        (vec![], vec!["daemon", "start", "--lock", "run/serialwrapd.lock"]),
        (vec![("SERIALWRAP_WAL_DIR", "wal")], vec!["daemon", "start"]),
        // 不去頭尾空白：daemon 也照原字串使用，這是相對路徑。
        (vec![("SERIALWRAP_WAL_DIR", " /tmp/wal")], vec!["daemon", "start"]),
        // 不是每個設定都會展開 `~`，一律當成可能的相對路徑。
        (vec![("SERIALWRAP_LOG_DIR", "~/logs")], vec!["daemon", "start"]),
        (vec![("SERIALWRAP_CONFIG", "my-config.yaml")], vec!["daemon", "start"]),
        (vec![("SERIALWRAP_INSTALL_ROOT", "install")], vec!["daemon", "start"]),
        // 沒列為一般設定的新變數，預設當成可能是路徑。
        (vec![("SERIALWRAP_SOMETHING_NEW", "value")], vec!["daemon", "start"]),
        (vec![("XDG_STATE_HOME", "state")], vec!["daemon", "start"]),
    ] {
        let t = posix_start(&vars, &argv);
        assert_eq!(t.process().spawn_cwds(), [None], "{vars:?} {argv:?}");
    }
}

#[test]
fn c3_settings_that_are_not_paths_do_not_keep_the_callers_directory() {
    let t = posix_start(
        &[
            ("SERIALWRAP_LOG_DIR", ""),
            ("SERIALWRAP_LOG_LEVEL", "debug"),
            ("SERIALWRAP_SERIAL_BACKEND", "posix"),
            ("SERIALWRAP_AUTO_START_DAEMON", "1"),
            ("XDG_SESSION_TYPE", "wayland"),
            ("XDG_CURRENT_DESKTOP", "ubuntu:GNOME"),
        ],
        &["daemon", "start"],
    );
    assert_eq!(t.process().spawn_cwds(), [Some(t.home())]);
}

#[test]
fn c4_missing_home_keeps_the_callers_directory() {
    let missing = "/nonexistent-serialwrap-home";
    let t = posix_start(&[("HOME", missing)], &["daemon", "start"]);
    assert_eq!(t.process().spawn_cwds(), [None]);
}
