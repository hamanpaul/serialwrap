//! issue 171：daemon 控制平面記錄的行程層驗收（規則 rulings v053「issue 171」表 L1～L7）。
//!
//! 以真實 `serialwrapd` 子行程（隔離環境）驗證 stderr 與 `<STATE_DIR>/serialwrapd.log`；
//! 測試名稱以列號開頭（`l1_`、`l2_`…），紅燈逐格以名稱對應。
#![cfg(feature = "test-fakes")]

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use support::*;
use sw_core::daemon_log::counters;
use sw_daemon::framing::{serve_connection, ConnStop, RpcHandler};
use sw_pal::fakes::mem_stream::MemStream;
use sw_proto::pyjson::{PyDict, PyValue};

fn log_path(env: &IsolatedEnv) -> PathBuf {
    env.state_dir.join("serialwrapd.log")
}

fn log_text(env: &IsolatedEnv) -> String {
    fs::read_to_string(log_path(env)).unwrap_or_default()
}

/// 記錄檔每行去掉時間戳後的 `(level, body)`。
fn log_records(env: &IsolatedEnv) -> Vec<(String, String)> {
    log_text(env)
        .lines()
        .map(|l| {
            assert!(l.len() > 30, "記錄行過短：{l:?}");
            let rest = &l[30..];
            let (lvl, body) = rest.split_once(' ').unwrap_or((rest, ""));
            (lvl.to_string(), body.to_string())
        })
        .collect()
}

fn with_level(env: &IsolatedEnv, level: &str) -> BTreeMap<String, String> {
    let mut vars = env.vars.clone();
    vars.insert("SERIALWRAP_LOG_LEVEL".to_string(), level.to_string());
    vars
}

fn wait_until(what: &str, timeout: Duration, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !cond() {
        if Instant::now() >= deadline {
            panic!("{what} 未在 {timeout:?} 內成立");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 送出命令並等到 done（回 cmd_id）。
fn submit_done(env: &IsolatedEnv, params: &str) -> String {
    let r = rpc_value(&env.socket, "command.submit", params);
    let id = r["cmd_id"].as_str().unwrap_or_default().to_string();
    assert!(!id.is_empty(), "submit 未取得 cmd_id：{r:?}");
    wait_until("command done", LONG, || {
        command_get(&env.socket, &id)["status"] == "done"
    });
    id
}

fn stop_and_wait(env: &IsolatedEnv, d: &mut DaemonProc) {
    rpc_once(&env.socket, STOP);
    assert_eq!(d.wait(LONG).code(), Some(0), "{}", d.stderr());
}

// ---------------------------------------------------------------------------
// L1：預設等級下 stderr 逐位元組不變
// ---------------------------------------------------------------------------

/// 起點 6a730498 實測：PTY 假 DUT 登入 → ping／session.list／submit → daemon.stop 的 stderr 全文。
///
/// 唯一可能出現的一行是 BC-04 的 holder 警告：`/proc/<pid>/fd` 不可讀（其他使用者的行程）時才出現，
/// 與執行環境有關，因此兩種全文都逐位元組比對。
fn baseline_session_stderr(env: &IsolatedEnv) -> [String; 2] {
    [
        String::new(),
        format!(
            "serialwrap: 無法確認 {} 的外部 holder（status=permission），BC-04 僅保證 serialwrap 實例互斥\n",
            env.pty_slave.display()
        ),
    ]
}

#[test]
fn l1_default_level_stderr_byte_identical_over_session_lifecycle() {
    let env = isolated_env_with_pty_target();
    let mut d = DaemonProc::spawn(&env, &[]);
    wait_socket(&env.socket, SHORT);
    wait_ready(&env, "COM0");
    assert!(rpc_value(&env.socket, "health.ping", "{}")["ok"] == true);
    assert!(session_list(&env.socket)
        .as_array()
        .is_some_and(|l| !l.is_empty()));
    submit_done(&env, r#"{"selector":"COM0","cmd":"echo l1-lifecycle"}"#);
    stop_and_wait(&env, &mut d);
    let stderr = d.stderr();
    assert!(
        baseline_session_stderr(&env).contains(&stderr),
        "預設等級 stderr 須與起點逐位元組相同：{stderr:?}"
    );
    // 預設等級：記錄檔只可能有 WARNING 以上。
    for (lvl, body) in log_records(&env) {
        assert!(
            matches!(lvl.as_str(), "WARNING" | "ERROR"),
            "預設等級不得寫 {lvl}：{body}"
        );
    }
}

#[test]
fn l1_no_profiles_stderr_unchanged_and_same_warning_in_file() {
    let env = isolated_env();
    let mut d = DaemonProc::spawn(&env, &[]);
    wait_socket(&env.socket, SHORT);
    assert!(rpc_value(&env.socket, "health.ping", "{}")["ok"] == true);
    stop_and_wait(&env, &mut d);
    assert_eq!(d.stderr(), "serialwrapd: no profiles loaded\n");
    assert_eq!(
        log_records(&env),
        [(
            "WARNING".to_string(),
            "serialwrapd: no profiles loaded".to_string()
        )],
        "stderr 的 WARNING 須同時寫入記錄檔（on-demand 下 stderr 為 null，L3）"
    );
}

#[test]
fn l1_second_daemon_failure_stderr_unchanged_and_logged() {
    let env = isolated_env();
    let mut a = DaemonProc::spawn(&env, &[]);
    wait_socket(&env.socket, SHORT);
    let out = run_to_exit(&env, &env.vars, &[]);
    assert_eq!(out.code, Some(2));
    assert_eq!(
        out.stderr,
        "serialwrapd: no profiles loaded\nserialwrapd: DAEMON_ALREADY_RUNNING\n"
    );
    stop_and_wait(&env, &mut a);
    let recs = log_records(&env);
    assert!(
        recs.contains(&(
            "ERROR".to_string(),
            "serialwrapd: DAEMON_ALREADY_RUNNING".to_string()
        )),
        "{recs:?}"
    );
    assert!(
        !env.state_dir.join("serialwrapd.log.1").exists(),
        "未取得實例鎖的行程不得輪替記錄檔"
    );
}

// ---------------------------------------------------------------------------
// L2：等級環境變數
// ---------------------------------------------------------------------------

#[test]
fn l2_lowercase_info_enables_info_records() {
    let env = isolated_env();
    let mut d = DaemonProc::spawn_with(&env, &with_level(&env, "info"), &[]);
    wait_socket(&env.socket, SHORT);
    stop_and_wait(&env, &mut d);
    let stderr = d.stderr();
    assert!(
        stderr.lines().any(|l| l.starts_with("INFO daemon_start ")),
        "{stderr}"
    );
    assert!(!stderr.lines().any(|l| l.starts_with("DEBUG ")), "{stderr}");
    assert!(
        log_records(&env)
            .iter()
            .any(|(l, b)| l == "INFO" && b.starts_with("daemon_start ")),
        "{}",
        log_text(&env)
    );
}

#[test]
fn l2_mixed_case_debug_enables_debug_records() {
    let env = isolated_env();
    let mut d = DaemonProc::spawn_with(&env, &with_level(&env, "Debug"), &[]);
    wait_socket(&env.socket, SHORT);
    stop_and_wait(&env, &mut d);
    assert!(
        log_records(&env)
            .iter()
            .any(|(l, b)| l == "DEBUG" && b.starts_with("rpc method=health.ping ")),
        "{}",
        log_text(&env)
    );
}

#[test]
fn l2_invalid_level_warns_once_without_value_and_falls_back() {
    let env = isolated_env();
    let mut d = DaemonProc::spawn_with(&env, &with_level(&env, "verbose-SecretLvl9"), &[]);
    wait_socket(&env.socket, SHORT);
    stop_and_wait(&env, &mut d);
    let stderr = d.stderr();
    assert_eq!(
        stderr,
        "WARNING log_level_invalid env=SERIALWRAP_LOG_LEVEL fallback=WARNING\nserialwrapd: no profiles loaded\n",
        "無效值退回 WARNING、只記一筆且不轉述原值"
    );
    assert!(!log_text(&env).contains("SecretLvl9"));
}

#[test]
fn l2_blank_level_is_default_without_warning() {
    let env = isolated_env();
    let mut d = DaemonProc::spawn_with(&env, &with_level(&env, "   "), &[]);
    wait_socket(&env.socket, SHORT);
    stop_and_wait(&env, &mut d);
    assert_eq!(d.stderr(), "serialwrapd: no profiles loaded\n");
}

// ---------------------------------------------------------------------------
// L3：記錄檔（權限、寫入失敗不影響服務）
// ---------------------------------------------------------------------------

#[cfg(all(test, unix))]
#[test]
fn l3_log_file_created_with_mode_0600() {
    let env = isolated_env();
    let mut d = DaemonProc::spawn(&env, &[]);
    wait_socket(&env.socket, SHORT);
    stop_and_wait(&env, &mut d);
    let out = std::process::Command::new("stat")
        .arg("-c")
        .arg("%a")
        .arg(log_path(&env))
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "600");
}

#[test]
fn l3_log_path_unwritable_service_unaffected_notice_once() {
    let env = isolated_env();
    fs::create_dir(log_path(&env)).unwrap();
    let mut d = DaemonProc::spawn_with(&env, &with_level(&env, "DEBUG"), &[]);
    wait_socket(&env.socket, SHORT);
    for _ in 0..5 {
        assert!(rpc_value(&env.socket, "health.ping", "{}")["ok"] == true);
    }
    stop_and_wait(&env, &mut d);
    let stderr = d.stderr();
    let notices: Vec<&str> = stderr
        .lines()
        .filter(|l| l.contains("無法寫入記錄檔"))
        .collect();
    assert_eq!(notices.len(), 1, "寫檔失敗只在 stderr 提示一次：{stderr}");
    assert!(notices[0].starts_with("serialwrapd: "), "{stderr}");
    assert!(
        stderr.contains("serialwrapd: no profiles loaded\n"),
        "{stderr}"
    );
    assert!(
        stderr
            .lines()
            .any(|l| l.starts_with("DEBUG rpc method=health.ping ")),
        "記錄仍寫 stderr：{stderr}"
    );
    assert!(log_path(&env).is_dir());
}

#[cfg(all(test, unix))]
#[test]
fn l3_unwritable_state_dir_notice_precedes_traceback() {
    assert!(
        !is_root(),
        "證據不足：root 下 chmod 無效，唯讀目錄路徑須以非 root 執行"
    );
    let env = isolated_env_with_pty_target();
    chmod(&env.state_dir, "555");
    let out = run_to_exit(&env, &env.vars, &[]);
    chmod(&env.state_dir, "755");
    assert_eq!(out.code, Some(1), "{}", out.stderr);
    assert_eq!(
        out.stderr
            .lines()
            .filter(|l| l.contains("無法寫入記錄檔"))
            .count(),
        1,
        "{}",
        out.stderr
    );
    let last = out.stderr.lines().last().unwrap_or_default();
    assert!(
        last.starts_with("PermissionError: [Errno 13] Permission denied"),
        "{}",
        out.stderr
    );
    assert_eq!(fs::read_dir(&env.state_dir).unwrap().count(), 0);
}

// ---------------------------------------------------------------------------
// L4：INFO 記錄
// ---------------------------------------------------------------------------

#[test]
fn l4_info_records_lifecycle_endpoint_lock_session_and_device() {
    let env = isolated_env_with_pty_target();
    let mut d = DaemonProc::spawn_with(&env, &with_level(&env, "INFO"), &[]);
    wait_socket(&env.socket, SHORT);
    wait_ready(&env, "COM0");
    let pid = d.pid();
    stop_and_wait(&env, &mut d);
    let recs = log_records(&env);
    let has =
        |lvl: &str, pred: &dyn Fn(&str) -> bool| recs.iter().any(|(l, b)| l == lvl && pred(b));
    let text = log_text(&env);
    assert!(
        has("INFO", &|b| b
            .starts_with(&format!("daemon_start pid={pid} version="))
            && b.contains(" supervision=on-demand")),
        "{text}"
    );
    assert!(
        has("INFO", &|b| b
            == format!("daemon_lock lock=\"{}\"", env.lock.display())),
        "{text}"
    );
    assert!(
        has("INFO", &|b| b
            == format!("daemon_listening endpoint=\"{}\"", env.endpoint)),
        "{text}"
    );
    assert!(
        has("INFO", &|b| b.starts_with("device_added by_id=")
            && b.contains(TARGET_BY_ID)),
        "{text}"
    );
    assert!(
        has("INFO", &|b| b.starts_with("session_state com=COM0 ")
            && b.contains(" to=READY ")),
        "{text}"
    );
    assert!(has("INFO", &|b| b == "daemon_stopping"), "{text}");
    assert!(
        has("INFO", &|b| b.starts_with("daemon_stop rc=0")),
        "{text}"
    );
    assert!(
        !recs.iter().any(|(l, _)| l == "DEBUG"),
        "INFO 等級不得寫 DEBUG：{text}"
    );
}

// ---------------------------------------------------------------------------
// L5：DEBUG 記錄
// ---------------------------------------------------------------------------

#[test]
fn l5_debug_records_rpc_method_elapsed_result_and_connections() {
    let env = isolated_env();
    let mut d = DaemonProc::spawn_with(&env, &with_level(&env, "DEBUG"), &[]);
    wait_socket(&env.socket, SHORT);
    assert!(rpc_value(&env.socket, "no.such_method", "{}")["ok"] == false);
    stop_and_wait(&env, &mut d);
    let recs = log_records(&env);
    let text = log_text(&env);
    let rpc: Vec<&String> = recs
        .iter()
        .filter(|(l, b)| l == "DEBUG" && b.starts_with("rpc "))
        .map(|(_, b)| b)
        .collect();
    assert!(
        rpc.iter()
            .any(|b| b.starts_with("rpc method=health.ping elapsed_ms=")
                && b.ends_with(" ok=true error_code=-")),
        "{text}"
    );
    assert!(
        rpc.iter()
            .any(|b| b.starts_with("rpc method=no.such_method elapsed_ms=")
                && b.ends_with(" ok=false error_code=METHOD_NOT_FOUND")),
        "{text}"
    );
    assert!(
        rpc.iter().any(|b| b.starts_with("rpc method=daemon.stop ")),
        "{text}"
    );
    let opens = recs
        .iter()
        .filter(|(l, b)| l == "DEBUG" && b.starts_with("rpc_conn_open conn="))
        .count();
    let closes = recs
        .iter()
        .filter(|(l, b)| l == "DEBUG" && b.starts_with("rpc_conn_close conn="))
        .count();
    assert!(opens >= 2 && closes >= 1, "{text}");
}

// ---------------------------------------------------------------------------
// L6：不得記錄帳密、命令內容、UART 資料、環境變數值
// ---------------------------------------------------------------------------

#[test]
fn l6_debug_logs_carry_no_credentials_commands_uart_or_env_values() {
    let password = "PwMark-7c41e";
    let env = isolated_env_with_pty_target_password(password);
    let mut vars = with_level(&env, "DEBUG");
    vars.insert("SW_TEST_ENV_MARK".to_string(), "EnvMark-3391".to_string());
    let mut d = DaemonProc::spawn_with(&env, &vars, &[]);
    wait_socket(&env.socket, SHORT);
    wait_ready(&env, "COM0");
    submit_done(
        &env,
        r#"{"selector":"COM0","cmd":"echo CmdMark-5521","completion_regex":"RxDoneMark-88[0-9]2|root@fake"}"#,
    );
    submit_done(&env, r#"{"selector":"COM0","cmd":"echo CmdMark-second"}"#);
    stop_and_wait(&env, &mut d);
    let all = format!("{}\n{}", d.stderr(), log_text(&env));
    assert!(
        log_text(&env).contains("rpc method=command.submit "),
        "DEBUG 須生效：{all}"
    );
    for marker in [
        password,
        "CmdMark",
        "RxDoneMark",
        "EnvMark",
        "root@fake",
        "__READY__",
    ] {
        assert!(!all.contains(marker), "記錄含 {marker:?}：{all}");
    }
}

// ---------------------------------------------------------------------------
// L7：RPC 熱路徑每連線只讀一次等級
// ---------------------------------------------------------------------------

struct OkHandler;

impl RpcHandler for OkHandler {
    fn call(&self, _m: &str, _p: &PyDict) -> Result<PyDict, sw_proto::pycompat::PyErr> {
        let mut d = PyDict::new();
        d.insert("ok", PyValue::Bool(true));
        Ok(d)
    }
    fn request_stop(&self) {}
}

#[test]
fn l7_rpc_connection_reads_level_once_and_formats_nothing_by_default() {
    let reads0 = counters::level_reads();
    let formats0 = counters::formats();
    let (mut a, b) = MemStream::pair();
    let stop = Arc::new(ConnStop::new());
    let s2 = stop.clone();
    let j = std::thread::spawn(move || serve_connection(Box::new(b), &OkHandler, &s2));
    let mut req = Vec::new();
    for i in 0..50 {
        req.extend_from_slice(format!("{{\"id\":{i},\"method\":\"health.ping\"}}\n").as_bytes());
    }
    a.write_all(&req).unwrap();
    a.close_write();
    let mut out = Vec::new();
    a.read_to_end(&mut out).unwrap();
    j.join().unwrap();
    assert_eq!(String::from_utf8_lossy(&out).lines().count(), 50);
    assert_eq!(counters::level_reads() - reads0, 1, "每條連線只讀一次等級");
    assert_eq!(
        counters::formats() - formats0,
        0,
        "預設等級不得格式化 RPC 記錄"
    );
}
