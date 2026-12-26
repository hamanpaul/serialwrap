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
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use support::*;
use sw_core::daemon_log::{self, counters, FileSink, Level, Q};
use sw_daemon::framing::{serve_connection, ConnStop, RpcHandler};
use sw_pal::fakes::mem_stream::MemStream;
use sw_pal::traits::{AppendFile, DeviceInfo, FsOps, FsRead, PalResult};
use sw_proto::pyjson::{PyDict, PyValue};

/// Windows 無 POSIX PTY（`bb_faketarget.py` 依賴 `pty.openpty()`），L1／L4／L6 改以自產子行程
/// 執行真實 `run_with_hooks`＋`FakeSerialBackend`（含登入與密碼流程）；POSIX 仍走原本 PTY 假 DUT。
const LOG_CHILD_ENV: &str = "S21_LOG_CHILD";
static INPROC_LOG_SEQ: AtomicU64 = AtomicU64::new(0);

fn use_inproc_log_daemon() -> bool {
    sw_pal::native().caps.native_backend != sw_pal::BackendKind::Posix
        || std::env::var_os("SW_TEST_FORCE_INPROC_LOG").is_some_and(|v| !v.is_empty())
}

fn process_vars() -> BTreeMap<String, String> {
    std::env::vars().collect()
}

fn in_process_log_child() {
    if std::env::var(LOG_CHILD_ENV).as_deref() != Ok("1") {
        return;
    }
    let vars = process_vars();
    let config_dir = PathBuf::from(
        vars.get("SERIALWRAP_CONFIG_DIR")
            .expect("vars 須含 SERIALWRAP_CONFIG_DIR"),
    );
    let profile_dir = config_dir.join("profiles");
    fs::create_dir_all(&profile_dir).expect("建立 profiles 目錄");
    let yaml = format!(
        r#"profiles:
  shell-test:
    platform: shell
    prompt_regex: "(?m)^root@fake:~# "
    login_regex: "(?mi)login:\\s*$"
    password_regex: "(?mi)password:\\s*$"
    user_env: "SW_TEST_USER"
    pass_env: "SW_TEST_PASS"
    ready_probe: "echo __READY__${{nonce}}"
    timeout_s: 15
targets:
  - com: COM0
    profile: shell-test
    device_by_id: "{TARGET_BY_ID}"
"#
    );
    fs::write(profile_dir.join("target.yaml"), yaml).expect("寫入 profiles/target.yaml");

    let password = vars
        .get("SW_TEST_PASS")
        .cloned()
        .unwrap_or_else(|| "pw".to_string());
    let real_path = "/fake/serialwrap-daemon-log";
    let serial = sw_pal::fakes::FakeSerialBackend::new();
    let dev = serial.add_device(real_path);
    let stage = Arc::new(AtomicU8::new(0));
    dev.on_tx_match(
        r".*",
        Box::new(move |line: &[u8]| {
            let trimmed = String::from_utf8_lossy(line)
                .trim_end_matches(['\r', '\n'])
                .to_string();
            match stage.load(Ordering::SeqCst) {
                0 => {
                    stage.store(1, Ordering::SeqCst);
                    b"\r\nfake-dut login: ".to_vec()
                }
                1 => {
                    if trimmed == "root" {
                        stage.store(2, Ordering::SeqCst);
                        b"root\r\nPassword: ".to_vec()
                    } else {
                        b"\r\nfake-dut login: ".to_vec()
                    }
                }
                2 => {
                    if trimmed == password {
                        stage.store(3, Ordering::SeqCst);
                        b"\r\nroot@fake:~# ".to_vec()
                    } else {
                        stage.store(1, Ordering::SeqCst);
                        b"\r\nLogin incorrect\r\nfake-dut login: ".to_vec()
                    }
                }
                _ => {
                    if let Some(rest) = trimmed.strip_prefix("echo ") {
                        format!("{trimmed}\r\n{rest}\r\nroot@fake:~# ").into_bytes()
                    } else {
                        format!("{trimmed}\r\nroot@fake:~# ").into_bytes()
                    }
                }
            }
        }),
    );

    let env = sw_pal::fakes::FakeEnv::default();
    *env.vars.lock().unwrap() = vars;
    let mut platform = sw_pal::native();
    platform.env = Arc::new(env);
    platform.serial = serial;
    platform.uart_excl = Arc::new(sw_pal::fakes::FakeUartExclusive {
        report: Default::default(),
    });
    let snapshot = vec![(
        TARGET_BY_ID.to_string(),
        DeviceInfo {
            usb: None,
            by_id: TARGET_BY_ID.to_string(),
            real_path: real_path.to_string(),
            aliases: Vec::new(),
        },
    )];
    platform.devices = Box::new(
        move |_sel: sw_pal::traits::DeviceSelection| -> Box<dyn sw_pal::traits::DeviceSource> {
            let (source, _handle) = sw_pal::fakes::FakeDeviceSource::new(snapshot.clone());
            Box::new(source)
        },
    );
    let code = sw_daemon::daemon_main::run(vec!["serialwrapd".to_string()], platform);
    std::process::exit(code);
}

struct InProcLogDaemon {
    child: Child,
    stderr_path: PathBuf,
}

impl InProcLogDaemon {
    fn spawn_with(test_name: &str, env: &IsolatedEnv, vars: &BTreeMap<String, String>) -> Self {
        support::require_test_daemon_allowlist(sw_pal::native().caps, vars)
            .unwrap_or_else(|message| panic!("{message}"));
        let stderr_path = env.root.join(format!(
            "log-child-{}.stderr",
            INPROC_LOG_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let stderr_file = fs::File::create(&stderr_path).expect("建立子行程 stderr 檔");
        let child = Command::new(std::env::current_exe().expect("測試執行檔路徑"))
            .args(["--exact", test_name, "--nocapture", "--test-threads=1"])
            .envs(vars)
            .env(LOG_CHILD_ENV, "1")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr_file))
            .spawn()
            .expect("啟動 in-process daemon_log 子行程");
        Self { child, stderr_path }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    fn wait_exit(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().expect("查詢子行程狀態") {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "in-process daemon_log 子行程未在 {timeout:?} 內退出；stderr={:?}",
                self.stderr()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr_path).unwrap_or_default()
    }
}

impl Drop for InProcLogDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

enum SessionDaemon {
    Pty(DaemonProc),
    InProc(InProcLogDaemon),
}

impl SessionDaemon {
    fn start(
        test_name: &str,
        password: &str,
        extra_vars: impl FnOnce(&IsolatedEnv) -> BTreeMap<String, String>,
    ) -> (IsolatedEnv, Self) {
        if use_inproc_log_daemon() {
            let mut env = isolated_env();
            env.vars.insert("SW_TEST_USER".to_string(), "root".to_string());
            env.vars.insert("SW_TEST_PASS".to_string(), password.to_string());
            let vars = extra_vars(&env);
            let d = InProcLogDaemon::spawn_with(test_name, &env, &vars);
            (env, Self::InProc(d))
        } else {
            let env = isolated_env_with_pty_target_password(password);
            let vars = extra_vars(&env);
            let d = DaemonProc::spawn_with(&env, &vars, &[]);
            (env, Self::Pty(d))
        }
    }

    fn pid(&self) -> u32 {
        match self {
            Self::Pty(d) => d.pid(),
            Self::InProc(d) => d.pid(),
        }
    }

    fn stop_and_wait(&mut self, env: &IsolatedEnv) {
        rpc_once(&env.socket, STOP);
        match self {
            Self::Pty(d) => assert_eq!(d.wait(LONG).code(), Some(0), "{}", d.stderr()),
            Self::InProc(d) => assert_eq!(d.wait_exit(LONG).code(), Some(0), "{}", d.stderr()),
        }
    }

    fn stderr(&self) -> String {
        match self {
            Self::Pty(d) => d.stderr(),
            Self::InProc(d) => d.stderr(),
        }
    }
}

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
    in_process_log_child();
    let (env, mut d) = SessionDaemon::start(
        "l1_default_level_stderr_byte_identical_over_session_lifecycle",
        "pw",
        |env| env.vars.clone(),
    );
    wait_socket(&env.socket, SHORT);
    wait_ready(&env, "COM0");
    assert!(rpc_value(&env.socket, "health.ping", "{}")["ok"] == true);
    assert!(session_list(&env.socket)
        .as_array()
        .is_some_and(|l| !l.is_empty()));
    submit_done(&env, r#"{"selector":"COM0","cmd":"echo l1-lifecycle"}"#);
    d.stop_and_wait(&env);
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

/// 指定非原生後端時的名稱（POSIX 原生為 termios，Windows 原生為 pyserial）。
fn non_native_serial_backend() -> &'static str {
    match sw_pal::native().caps.native_backend {
        sw_pal::BackendKind::Posix => "pyserial",
        sw_pal::BackendKind::Win => "posix",
    }
}

#[test]
fn l3_warning_before_sink_installed_is_kept_in_file() {
    let env = isolated_env();
    let raw = non_native_serial_backend();
    let mut vars = env.vars.clone();
    vars.insert("SERIALWRAP_SERIAL_BACKEND".to_string(), raw.to_string());
    let mut d = DaemonProc::spawn_with(&env, &vars, &[]);
    wait_socket(&env.socket, SHORT);
    stop_and_wait(&env, &mut d);
    // L1：stderr 的內容與順序不變。
    assert_eq!(
        d.stderr(),
        format!(
            "serialwrapd: SERIALWRAP_SERIAL_BACKEND={raw} 在 Rust build 無對應後端，改用原生後端\nserialwrapd: no profiles loaded\n"
        )
    );
    // on-demand 的 stderr 為 null：記錄檔安裝前的警告須補寫，且不帶環境變數值（L6）。
    assert_eq!(
        log_records(&env),
        [
            (
                "WARNING".to_string(),
                "serialwrapd: SERIALWRAP_SERIAL_BACKEND 指定的後端在 Rust build 無對應後端，改用原生後端".to_string()
            ),
            (
                "WARNING".to_string(),
                "serialwrapd: no profiles loaded".to_string()
            ),
        ]
    );
}

#[test]
fn l3_runtime_dir_failure_is_kept_in_file_without_env_value() {
    let env = isolated_env();
    // WAL 目錄的上層是一般檔案：`ensure_runtime_dirs` 於 STATE_DIR 之後失敗。
    let blocker = env.root.join("DirMark-6604");
    fs::write(&blocker, b"x").unwrap();
    let mut vars = env.vars.clone();
    vars.insert(
        "SERIALWRAP_WAL_DIR".to_string(),
        blocker.join("wal").display().to_string(),
    );
    let out = run_to_exit(&env, &vars, &[]);
    assert_eq!(out.code, Some(1), "{}", out.stderr);
    assert_eq!(out.stderr.lines().count(), 1, "{}", out.stderr);
    let recs = log_records(&env);
    assert_eq!(recs.len(), 1, "{recs:?}");
    assert_eq!(recs[0].0, "ERROR");
    assert!(
        recs[0]
            .1
            .starts_with("serialwrapd: 執行期目錄建立失敗（WAL_DIR）："),
        "{recs:?}"
    );
    assert!(recs[0].1.ends_with(out.stderr.trim_end()), "{recs:?}");
    assert!(!log_text(&env).contains("DirMark"), "{recs:?}");
}

/// SC-19：allowlist 判定被拒須零副作用；即使預設 STATE_DIR 已存在，也不得在其中留下記錄檔。
#[test]
fn l3_allowlist_rejection_leaves_existing_state_dir_untouched() {
    let env = isolated_env();
    let default_state = PathBuf::from(&env.vars["XDG_STATE_HOME"]).join("serialwrap");
    fs::create_dir_all(&default_state).unwrap();
    let mut vars = env.vars.clone();
    vars.insert("SERIALWRAP_STATE_DIR".to_string(), String::new());
    vars.insert(
        "SERIALWRAP_TEST_DEVICE_ALLOWLIST".to_string(),
        "/x/by-id/a".to_string(),
    );
    let out = run_to_exit(&env, &vars, &[]);
    assert_eq!(out.code, Some(2), "{}", out.stderr);
    assert!(
        out.stderr.contains("TEST_DEVICE_ALLOWLIST_REJECTED"),
        "{}",
        out.stderr
    );
    assert!(!default_state.join("serialwrapd.log").exists());
}

// ---------------------------------------------------------------------------
// L4：INFO 記錄
// ---------------------------------------------------------------------------

#[test]
fn l4_info_records_lifecycle_endpoint_lock_session_and_device() {
    in_process_log_child();
    let (env, mut d) = SessionDaemon::start(
        "l4_info_records_lifecycle_endpoint_lock_session_and_device",
        "pw",
        |env| with_level(env, "INFO"),
    );
    wait_socket(&env.socket, SHORT);
    wait_ready(&env, "COM0");
    let pid = d.pid();
    d.stop_and_wait(&env);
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
    let expected_lock = format!("daemon_lock lock={}", Q(&env.lock.to_string_lossy()));
    assert!(has("INFO", &|b| b == expected_lock), "{text}");
    let expected_ep = format!("daemon_listening endpoint={}", Q(&env.endpoint));
    assert!(has("INFO", &|b| b == expected_ep), "{text}");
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
    in_process_log_child();
    let password = "PwMark-7c41e";
    let (env, mut d) = SessionDaemon::start(
        "l6_debug_logs_carry_no_credentials_commands_uart_or_env_values",
        password,
        |env| {
            let mut vars = with_level(env, "DEBUG");
            vars.insert("SW_TEST_ENV_MARK".to_string(), "EnvMark-3391".to_string());
            vars
        },
    );
    wait_socket(&env.socket, SHORT);
    wait_ready(&env, "COM0");
    submit_done(
        &env,
        r#"{"selector":"COM0","cmd":"echo CmdMark-5521","completion_regex":"RxDoneMark-88[0-9]2|root@fake"}"#,
    );
    submit_done(&env, r#"{"selector":"COM0","cmd":"echo CmdMark-second"}"#);
    d.stop_and_wait(&env);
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

/// 啟動失敗的一格：stderr 照舊含原值（L1），記錄檔以 `file_line` 記錄且不含 `marker`。
fn assert_startup_error_redacted(
    vars: &[(&str, &str)],
    args: &[&str],
    stderr_line: &str,
    file_line: &str,
    marker: &str,
) {
    let env = isolated_env();
    let mut all = env.vars.clone();
    for (k, v) in vars {
        all.insert(k.to_string(), v.to_string());
    }
    let out = run_to_exit(&env, &all, args);
    assert_eq!(out.code, Some(1), "{}", out.stderr);
    assert_eq!(
        out.stderr,
        format!("serialwrapd: no profiles loaded\n{stderr_line}\n"),
        "stderr 須與改版前逐位元組相同"
    );
    let text = log_text(&env);
    assert_eq!(
        log_records(&env).last(),
        Some(&("ERROR".to_string(), file_line.to_string())),
        "{text}"
    );
    assert!(!text.contains(marker), "記錄檔含環境變數值：{text}");
}

#[test]
fn l6_unsupported_backend_error_keeps_env_value_out_of_file() {
    for name in [
        "SERIALWRAP_DEVICE_BACKEND",
        "SERIALWRAP_LOCK_BACKEND",
        "SERIALWRAP_RPC_BACKEND",
    ] {
        assert_startup_error_redacted(
            &[(name, "env-value-marker-171")],
            &[],
            "serialwrapd: unsupported backend: 'env-value-marker-171'",
            &format!("serialwrapd: unsupported backend（{name}）"),
            "env-value-marker-171",
        );
    }
}

#[test]
fn l6_unavailable_backend_error_keeps_env_value_out_of_file() {
    // 大小寫混用的名稱會原樣轉述到 stderr，可辨識為環境變數原值。
    let raw = match sw_pal::native().caps.native_backend {
        sw_pal::BackendKind::Posix => "WiN32",
        sw_pal::BackendKind::Win => "TeRmIoS",
    };
    for name in [
        "SERIALWRAP_DEVICE_BACKEND",
        "SERIALWRAP_LOCK_BACKEND",
        "SERIALWRAP_RPC_BACKEND",
    ] {
        assert_startup_error_redacted(
            &[(name, raw)],
            &[],
            &format!("serialwrapd: backend '{raw}' is not available in this build"),
            &format!("serialwrapd: backend not available in this build（{name}）"),
            raw,
        );
    }
}

#[test]
fn l6_invalid_endpoint_error_keeps_value_out_of_file() {
    assert_startup_error_redacted(
        &[],
        &["--socket", "tcp://user:EpMark-4410@h"],
        "serialwrapd: invalid tcp endpoint: 'tcp://user:EpMark-4410@h'",
        "serialwrapd: invalid RPC endpoint（--socket 或 SERIALWRAP_ENDPOINT）",
        "EpMark",
    );
}

#[test]
fn l6_profile_yaml_error_keeps_file_content_out_of_file() {
    let env = isolated_env();
    let profile_dir = env.root.join("bad-profiles");
    fs::create_dir_all(&profile_dir).unwrap();
    // YAML 錯誤訊息會轉述出錯的內容（此處為標籤）；記錄檔只留類別與位置。
    fs::write(
        profile_dir.join("a.yaml"),
        "profiles:\n  p:\n    post_login_cmd: !YamlMark-7731 x\n",
    )
    .unwrap();
    let dir = profile_dir.display().to_string();
    let out = run_to_exit(&env, &env.vars, &["--profile-dir", &dir]);
    assert_eq!(out.code, Some(1), "{}", out.stderr);
    assert!(out.stderr.contains("YamlMark-7731"), "{}", out.stderr);
    let recs = log_records(&env);
    let last = recs.last().expect("記錄檔須有失敗原因");
    assert_eq!(last.0, "ERROR");
    assert!(
        last.1
            .starts_with("serialwrapd: profile 載入失敗：YamlError（line 3, column "),
        "{recs:?}"
    );
    assert!(!log_text(&env).contains("YamlMark"), "{recs:?}");
}

#[test]
fn l6_config_yaml_error_keeps_file_content_out_of_file() {
    let env = isolated_env();
    fs::write(
        env.config_dir.join("config.yaml"),
        "socket_path: !ConfMark-5512 x\n",
    )
    .unwrap();
    // 隔離實例遇到無法解析的 config.yaml 時，須由環境變數明示允許清單才會啟動。
    let mut vars = env.vars.clone();
    vars.insert(
        "SERIALWRAP_TEST_DEVICE_ALLOWLIST".to_string(),
        "/x/by-id/a".to_string(),
    );
    let mut d = DaemonProc::spawn_with(&env, &vars, &[]);
    wait_socket(&env.socket, SHORT);
    stop_and_wait(&env, &mut d);
    let stderr = d.stderr();
    assert!(stderr.contains("ConfMark-5512"), "{stderr}");
    let recs = log_records(&env);
    assert!(
        recs.iter().any(|(l, b)| l == "WARNING"
            && b.starts_with(
                "serialwrapd: 寫入 config.yaml endpoint 失敗（非致命）: YamlError（line 1, column "
            )),
        "{recs:?}"
    );
    assert!(!log_text(&env).contains("ConfMark"), "{recs:?}");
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

/// 改動或計數全域記錄器的 in-process 測試共用（等級、sink 與計數器為行程全域）。
static GLOBAL_LOG: Mutex<()> = Mutex::new(());

#[test]
fn l7_rpc_connection_reads_level_once_and_formats_nothing_by_default() {
    let _g = GLOBAL_LOG.lock().unwrap_or_else(|e| e.into_inner());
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

// ---------------------------------------------------------------------------
// L3：記錄檔寫入停住時 RPC 仍照常回覆
// ---------------------------------------------------------------------------

/// 寫入在 `release` 之前停住；安全上限到期即自行放行並記為 `expired`。
#[derive(Default)]
struct HeldWrites {
    released: Mutex<bool>,
    cv: Condvar,
    entered: AtomicBool,
    expired: AtomicBool,
}

impl HeldWrites {
    fn pass(&self) {
        self.entered.store(true, Ordering::SeqCst);
        let released = self.released.lock().unwrap();
        let (mut released, timeout) = self
            .cv
            .wait_timeout_while(released, Duration::from_secs(20), |r| !*r)
            .unwrap();
        if timeout.timed_out() {
            *released = true;
            self.expired.store(true, Ordering::SeqCst);
        }
    }
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.cv.notify_all();
    }
}

struct HeldFs {
    inner: Arc<dyn FsOps>,
    held: Arc<HeldWrites>,
}

struct HeldAppend {
    inner: Box<dyn AppendFile>,
    held: Arc<HeldWrites>,
}

impl AppendFile for HeldAppend {
    fn write_all_flush(&mut self, b: &[u8]) -> PalResult<()> {
        self.held.pass();
        self.inner.write_all_flush(b)
    }
    fn sync(&mut self) -> PalResult<()> {
        self.inner.sync()
    }
}

impl FsRead for HeldFs {
    fn read(&self, p: &std::path::Path) -> PalResult<Vec<u8>> {
        self.inner.read(p)
    }
    fn exists(&self, p: &std::path::Path) -> bool {
        self.inner.exists(p)
    }
    fn is_dir(&self, p: &std::path::Path) -> bool {
        self.inner.is_dir(p)
    }
    fn is_file(&self, p: &std::path::Path) -> bool {
        self.inner.is_file(p)
    }
    fn list_dir(&self, p: &std::path::Path) -> PalResult<Vec<String>> {
        self.inner.list_dir(p)
    }
}

impl FsOps for HeldFs {
    fn atomic_write(&self, p: &std::path::Path, data: &[u8], mode: Option<u32>) -> PalResult<()> {
        self.inner.atomic_write(p, data, mode)
    }
    fn set_mode(&self, p: &std::path::Path, mode: u32) -> PalResult<()> {
        self.inner.set_mode(p, mode)
    }
    fn open_append(&self, p: &std::path::Path) -> PalResult<Box<dyn AppendFile>> {
        Ok(Box::new(HeldAppend {
            inner: self.inner.open_append(p)?,
            held: self.held.clone(),
        }))
    }
    fn open_append_private(
        &self,
        p: &std::path::Path,
        mode: u32,
    ) -> PalResult<(Box<dyn AppendFile>, u64)> {
        let (inner, size) = self.inner.open_append_private(p, mode)?;
        Ok((
            Box::new(HeldAppend {
                inner,
                held: self.held.clone(),
            }),
            size,
        ))
    }
    fn file_size(&self, p: &std::path::Path) -> PalResult<Option<u64>> {
        self.inner.file_size(p)
    }
}

/// 還原全域記錄器並放行寫入（含 panic 路徑）。
struct RestoreLog(Arc<HeldWrites>);

impl Drop for RestoreLog {
    fn drop(&mut self) {
        self.0.release();
        daemon_log::set_level(Level::Warning);
        daemon_log::clear_file_sink();
    }
}

#[test]
fn l3_rpc_replies_while_log_write_is_held() {
    let _g = GLOBAL_LOG.lock().unwrap_or_else(|e| e.into_inner());
    let env = isolated_env();
    let held = Arc::new(HeldWrites::default());
    let _restore = RestoreLog(held.clone());
    daemon_log::install_file_sink(Arc::new(FileSink::new(
        log_path(&env),
        Arc::new(HeldFs {
            inner: sw_pal::native().fs,
            held: held.clone(),
        }),
        sw_pal::native().clock,
    )));
    daemon_log::set_level(Level::Debug);
    let (mut a, b) = MemStream::pair();
    let stop = Arc::new(ConnStop::new());
    let s2 = stop.clone();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    let j = std::thread::spawn(move || {
        serve_connection(Box::new(b), &OkHandler, &s2);
        let _ = done_tx.send(());
    });
    for i in 0..3 {
        a.write_all(format!("{{\"id\":{i},\"method\":\"health.ping\"}}\n").as_bytes())
            .unwrap();
    }
    a.close_write();
    let served = done_rx.recv_timeout(Duration::from_secs(10)).is_ok();
    let expired = held.expired.load(Ordering::SeqCst);
    held.release();
    j.join().unwrap();
    assert!(
        served && !expired,
        "DEBUG 記錄寫檔停住時 RPC 仍須立即回覆"
    );
    let mut out = Vec::new();
    a.read_to_end(&mut out).unwrap();
    assert_eq!(String::from_utf8_lossy(&out).lines().count(), 3);
    assert!(daemon_log::flush(Duration::from_secs(30)));
    assert!(held.entered.load(Ordering::SeqCst), "寫檔須經過停住點");
    assert_eq!(
        log_records(&env)
            .iter()
            .filter(|(l, b)| l == "DEBUG" && b.starts_with("rpc method=health.ping "))
            .count(),
        3,
        "放行後記錄仍須完整"
    );
}

// ---------------------------------------------------------------------------
// F4（FR-io-04）：stderr 獨立有界非同步寫入、管線塞滿不擋 RPC／stop、恢復後補丟棄計數
// ---------------------------------------------------------------------------

/// 帶 piped stderr 的受管子行程；Drop 時必殺並回收，避免紅燈失敗留下殘留行程。
struct PipedDaemon {
    child: std::process::Child,
    stderr: Option<std::process::ChildStderr>,
}

impl PipedDaemon {
    fn spawn(vars: &BTreeMap<String, String>) -> Self {
        let mut child = std::process::Command::new(daemon_binary())
            .envs(vars)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("啟動 piped stderr serialwrapd 失敗");
        let stderr = child.stderr.take();
        Self { child, stderr }
    }

    fn wait_exit(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(st) = self.child.try_wait().expect("try_wait") {
                return st;
            }
            if Instant::now() >= deadline {
                // 只讀本測試子行程的執行緒，讓 F4 重現時可辨識停止卡點。
                let pid = self.child.id();
                if let Ok(tasks) = fs::read_dir(format!("/proc/{pid}/task")) {
                    for task in tasks.flatten() {
                        let status = fs::read_to_string(task.path().join("status")).unwrap_or_default();
                        let state: Vec<_> = status.lines()
                            .filter(|line| line.starts_with("Name:") || line.starts_with("State:"))
                            .collect();
                        let wchan = fs::read_to_string(task.path().join("wchan")).unwrap_or_default();
                        eprintln!("F4 停止逾時 pid={pid} tid={:?} {state:?} wchan={wchan}", task.file_name());
                    }
                }
                panic!("piped stderr serialwrapd 未在 {timeout:?} 內結束");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for PipedDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// 單筆有界逾時的 RPC 呼叫（逾時回 `Err`，避免被塞滿的 daemon 永久卡住）。
fn rpc_value_bounded(
    socket: &std::path::Path,
    method: &str,
    params: &str,
    timeout: Duration,
) -> Result<sw_proto::pyjson::PyValue, String> {
    let platform = sw_pal::native();
    let endpoint = endpoint_spec(socket);
    let mut stream = platform
        .rpc
        .connect(&endpoint, sw_pal::traits::SockTimeout::Blocking(timeout))
        .map_err(|e| format!("connect 失敗：{e:?}"))?;
    let req = format!("{{\"id\":1,\"method\":\"{method}\",\"params\":{params}}}\n");
    stream
        .send_all(req.as_bytes())
        .map_err(|e| format!("send 失敗：{e:?}"))?;
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    let deadline = Instant::now() + timeout;
    while !out.contains(&b'\n') {
        if Instant::now() >= deadline {
            return Err(format!("{method} 回應逾時（{timeout:?}）"));
        }
        match stream.recv(&mut buf) {
            Ok(0) => return Err(format!("{method} 收到 EOF")),
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e) => return Err(format!("{method} recv 失敗：{e:?}")),
        }
    }
    let line = String::from_utf8_lossy(&out)
        .lines()
        .next()
        .unwrap_or("")
        .to_string();
    sw_proto::pyjson::loads(&line).map_err(|e| format!("JSON 解析失敗：{e:?} ({line:?})"))
}

/// 同連線連續送出 `count` 筆 `health.ping` 直到塞滿 OS stderr 管線（與目標佇列）；回傳成功筆數或首筆失敗原因。
fn flood_pings(
    socket: &std::path::Path,
    count: usize,
    io_timeout: Duration,
) -> Result<usize, String> {
    let platform = sw_pal::native();
    let endpoint = endpoint_spec(socket);
    let mut stream = platform
        .rpc
        .connect(&endpoint, sw_pal::traits::SockTimeout::Blocking(io_timeout))
        .map_err(|e| format!("connect 失敗：{e:?}"))?;
    let mut buf = [0u8; 4096];
    let mut pending = Vec::new();
    for i in 0..count {
        let req = format!("{{\"id\":{i},\"method\":\"health.ping\",\"params\":{{}}}}\n");
        stream
            .send_all(req.as_bytes())
            .map_err(|e| format!("第 {i} 筆 send 失敗：{e:?}"))?;
        let deadline = Instant::now() + io_timeout;
        loop {
            if let Some(pos) = pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = pending.drain(..=pos).collect();
                let parsed = sw_proto::pyjson::loads(&String::from_utf8_lossy(&line))
                    .map_err(|e| format!("第 {i} 筆回應解析失敗：{e:?}"))?;
                if parsed["ok"] != true {
                    return Err(format!("第 {i} 筆回應非 ok：{parsed:?}"));
                }
                break;
            }
            if Instant::now() >= deadline {
                return Err(format!("第 {i}/{count} 筆 ping 逾時（stderr 管線反壓阻塞 RPC）"));
            }
            match stream.recv(&mut buf) {
                Ok(0) => return Err(format!("第 {i}/{count} 筆收到 EOF")),
                Ok(n) => pending.extend_from_slice(&buf[..n]),
                Err(e) => return Err(format!("第 {i}/{count} 筆 recv 失敗：{e:?}")),
            }
        }
    }
    Ok(count)
}

/// F4(a)＋F4(b)：stderr 管線塞滿（無人消費）時，`command.submit` 仍在期限內回覆且完成，`daemon.stop` 仍回覆且行程結束。
#[test]
fn f4_full_stderr_pipe_command_submit_replies_and_daemon_stop_completes() {
    if !require_posix_pty("f4_full_stderr_pipe_command_submit_replies_and_daemon_stop_completes") { return; }
    let env = isolated_env_with_pty_target();
    let vars = with_level(&env, "DEBUG");
    let mut d = PipedDaemon::spawn(&vars);
    wait_socket(&env.socket, SHORT);
    wait_ready(&env, "COM0");

    // 2500 筆 DEBUG rpc 行約 155 KiB，遠超過 Linux 預設 64 KiB 管線緩衝；保持 stderr 讀取端不消費。
    let done_pings = flood_pings(&env.socket, 2500, Duration::from_secs(3))
        .unwrap_or_else(|e| panic!("F4(a) 塞滿 stderr 管線期間 RPC 被擋住：{e}"));
    assert_eq!(done_pings, 2500);

    // F4(a)：管線仍塞滿時送出 command.submit，必須在期限內回覆並執行完成。
    let submit = rpc_value_bounded(
        &env.socket,
        "command.submit",
        r#"{"selector":"COM0","cmd":"echo f4-pipe-full"}"#,
        Duration::from_secs(5),
    )
    .unwrap_or_else(|e| panic!("F4(a) stderr 管線塞滿時 command.submit 未回覆：{e}"));
    assert_eq!(submit["ok"], true, "{submit:?}");
    let cmd_id = submit["cmd_id"].as_str().unwrap_or_default().to_string();
    assert!(!cmd_id.is_empty(), "{submit:?}");
    wait_until("F4(a) command done", Duration::from_secs(10), || {
        rpc_value_bounded(
            &env.socket,
            "command.get",
            &format!(r#"{{"cmd_id":"{cmd_id}"}}"#),
            Duration::from_secs(3),
        )
        .is_ok_and(|r| r["command"]["status"] == "done")
    });

    // F4(b)：仍不消費 stderr 管線，直接 daemon.stop——RPC 須回覆且 daemon 行程須在期限內正常結束。
    let stop_resp = rpc_value_bounded(&env.socket, "daemon.stop", "{}", Duration::from_secs(5))
        .unwrap_or_else(|e| panic!("F4(b) stderr 管線塞滿時 daemon.stop 未回覆：{e}"));
    assert_eq!(stop_resp["ok"], true, "{stop_resp:?}");
    assert_eq!(stop_resp["stopping"], true, "{stop_resp:?}");
    // 僅調整隔離子行程測試的保護時間；RPC 期限與產品停止預算不變。
    let status = d.wait_exit(Duration::from_secs(30));
    assert_eq!(status.code(), Some(0), "daemon.stop 後行程須正常結束：{status:?}");
}

/// F4(d)：stderr 管線塞滿並超過有界佇列後會捨棄並計數，待消費端恢復讀取後須補出一行丟棄計數且後續記錄照常輸出。
#[test]
fn f4_full_stderr_pipe_recovery_reports_dropped_count() {
    let env = isolated_env();
    let vars = with_level(&env, "DEBUG");
    let mut d = PipedDaemon::spawn(&vars);
    wait_socket(&env.socket, SHORT);

    // 10000 筆 DEBUG rpc 行約 630 KiB，遠超過 64 KiB OS 管線＋256 KiB stderr 佇列，必觸發丟棄並計數。
    let done_pings = flood_pings(&env.socket, 10_000, Duration::from_secs(5))
        .unwrap_or_else(|e| panic!("F4(d) stderr 管線與佇列塞滿時 RPC 被擋住：{e}"));
    assert_eq!(done_pings, 10_000);

    // 恢復消費 stderr 管線。
    let mut stderr_pipe = d.stderr.take().expect("stderr pipe");
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    });

    // 恢復後再做一筆 RPC 與 daemon.stop，確認寫入端恢復運作且關機時沖刷。
    let ping = rpc_value_bounded(&env.socket, "health.ping", "{}", Duration::from_secs(5))
        .unwrap_or_else(|e| panic!("F4(d) 恢復後 health.ping 失敗：{e}"));
    assert_eq!(ping["ok"], true, "{ping:?}");
    let stop_resp = rpc_value_bounded(&env.socket, "daemon.stop", "{}", Duration::from_secs(5))
        .unwrap_or_else(|e| panic!("F4(d) daemon.stop 失敗：{e}"));
    assert_eq!(stop_resp["ok"], true, "{stop_resp:?}");
    let status = d.wait_exit(Duration::from_secs(10));
    assert_eq!(status.code(), Some(0), "{status:?}");

    let captured = reader.join().expect("stderr reader join");
    let drop_lines: Vec<&str> = captured
        .lines()
        .filter(|l| l.contains("已捨棄") && l.contains("行"))
        .collect();
    assert!(
        !drop_lines.is_empty(),
        "F4(d) 恢復後 stderr 必須補一行丟棄計數（總行數={}）",
        captured.lines().count()
    );
    let total_dropped: u64 = drop_lines
        .iter()
        .filter_map(|l| {
            let after = l.split("已捨棄").nth(1)?.trim_start();
            after
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
        .sum();
    assert!(
        total_dropped > 0,
        "F4(d) 丟棄計數須大於 0：{drop_lines:?}"
    );
    assert!(
        captured.lines().any(|l| l == "INFO daemon_stop rc=0"),
        "F4(d) 恢復後直到關機的記錄須完整沖刷到 stderr"
    );
    // 磁碟檔案 sink 與 stderr 隔離：記錄檔同樣健康收尾。
    assert!(
        log_records(&env)
            .iter()
            .any(|(l, b)| l == "INFO" && b == "daemon_stop rc=0"),
        "F4(d) 記錄檔 sink 不受 stderr 阻塞影響"
    );
}

/// F4(c)：啟動失敗的致命訊息維持同步輸出與原順序（前置警告／記錄檔失敗提示在前，致命原因在最後一行）。
#[test]
fn f4_startup_failure_messages_remain_complete_and_ordered() {
    // (1) INFO 等級下啟動第二個 daemon：daemon_start → no profiles loaded → 最後一行 DAEMON_ALREADY_RUNNING。
    let env = isolated_env();
    let mut primary = DaemonProc::spawn(&env, &[]);
    wait_socket(&env.socket, SHORT);
    let out = run_to_exit(&env, &with_level(&env, "INFO"), &[]);
    stop_and_wait(&env, &mut primary);
    assert_eq!(out.code, Some(2), "{}", out.stderr);
    let lines: Vec<&str> = out.stderr.lines().collect();
    assert!(
        lines.iter().any(|l| l.starts_with("INFO daemon_start ")),
        "啟動期 INFO 記錄須在致命訊息前沖刷完整：{}",
        out.stderr
    );
    let idx_no_prof = lines
        .iter()
        .position(|l| *l == "serialwrapd: no profiles loaded")
        .unwrap_or_else(|| panic!("缺 no profiles loaded：{}", out.stderr));
    let idx_fatal = lines
        .iter()
        .position(|l| *l == "serialwrapd: DAEMON_ALREADY_RUNNING")
        .unwrap_or_else(|| panic!("缺 DAEMON_ALREADY_RUNNING：{}", out.stderr));
    assert!(
        idx_no_prof < idx_fatal && idx_fatal + 1 == lines.len(),
        "致命訊息須排在最後且前置警告不亂序：{}",
        out.stderr
    );

    // (2) 無效後端環境變數：no profiles loaded 在前，unsupported backend 在後。
    let env2 = isolated_env();
    let mut vars2 = env2.vars.clone();
    vars2.insert(
        "SERIALWRAP_DEVICE_BACKEND".to_string(),
        "bogus-f4-backend".to_string(),
    );
    let out2 = run_to_exit(&env2, &vars2, &[]);
    assert_eq!(out2.code, Some(1), "{}", out2.stderr);
    assert_eq!(
        out2.stderr,
        "serialwrapd: no profiles loaded\nserialwrapd: unsupported backend: 'bogus-f4-backend'\n"
    );

    // (3) 狀態目錄唯讀：無法寫入記錄檔提示排在 traceback 之前，最後一行維持 PermissionError。
    #[cfg(all(test, unix))]
    {
        assert!(!is_root(), "證據不足：root 下 chmod 無效");
        let env3 = isolated_env_with_pty_target();
        chmod(&env3.state_dir, "555");
        let out3 = run_to_exit(&env3, &env3.vars, &[]);
        chmod(&env3.state_dir, "755");
        assert_eq!(out3.code, Some(1), "{}", out3.stderr);
        let lines3: Vec<&str> = out3.stderr.lines().collect();
        let idx_notice = lines3
            .iter()
            .position(|l| l.contains("無法寫入記錄檔"))
            .unwrap_or_else(|| panic!("缺記錄檔失敗提示：{}", out3.stderr));
        let idx_tb = lines3
            .iter()
            .position(|l| l.starts_with("Traceback (most recent call last):"))
            .unwrap_or_else(|| panic!("缺 traceback：{}", out3.stderr));
        assert!(idx_notice < idx_tb, "提示須在 traceback 之前：{}", out3.stderr);
        assert!(
            lines3
                .last()
                .is_some_and(|l| l.starts_with("PermissionError: [Errno 13] Permission denied")),
            "最後一行須維持 PermissionError：{}",
            out3.stderr
        );
    }
}
