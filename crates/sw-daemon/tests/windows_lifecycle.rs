//! issue 269：Windows 原生 ACL、控制事件、持久化與停止；不使用真實 UART。
#[path = "support/windows_native.rs"]
mod win;
#[cfg(feature = "test-fakes")]
mod support;
use std::fs;
use std::io::Write;
use std::time::Duration;
use sw_proto::pyjson::{self, PyValue};
use win::*;

#[cfg(windows)]
#[test]
fn endpoint_acl_write_failure_is_nonfatal() {
    if std::env::var("SW_269_MODE").as_deref() == Ok("endpoint") {
        let mut p = sw_pal::native();
        // 兩種 daemon feature 設定都只用空的記憶體裝置來源；原生 ACL、RPC 與 endpoint 寫入保持不變。
        p.devices = Box::new(|_| Box::new(sw_pal::fakes::FakeDeviceSource::new(Vec::new()).0));
        p.serial = sw_pal::fakes::FakeSerialBackend::new();
        p.signals.install().unwrap();
        std::process::exit(sw_daemon::daemon_main::run(vec!["serialwrapd".into()], p));
    }
    let mut env = Sandbox::new();
    env.vars.insert("SERIALWRAP_TEST_DEVICE_ALLOWLIST".into(), "issue269-no-device".into());
    let mut acl = DenyWrite::new(&env.path("config"));
    let mut d = env.fixture("endpoint_acl_write_failure_is_nonfatal", "endpoint", false);
    wait("endpoint 寫入失敗診斷", || d.stderr().contains("寫入 config.yaml endpoint 失敗（非致命）"));
    assert_eq!(env.call("health.ping", "{}")["ok"], true);
    assert!(!env.path("config/config.yaml").exists());
    assert_eq!(env.call("daemon.stop", "{}")["ok"], true);
    assert_eq!(d.exited().code(), Some(0), "{}", d.stderr());
    acl.restore();
}

/// Windows 不掃 UART holders；權限不足不是此平台可到達的狀態（serial.rs WindowsUartExclusive）。
#[cfg(windows)]
#[test]
fn native_holder_scan_is_explicitly_unsupported() {
    use sw_pal::traits::HolderScanStatus;
    let p = sw_pal::native();
    let report = p.uart_excl.probe_holders("issue269-not-a-device");
    assert_eq!(report.status, HolderScanStatus::Unsupported);
    assert!(report.holder_unknown);
    assert!(report.pids.is_empty());
    let (pids, status) = p.procs.serialwrapd_tty_holders(&[]);
    assert_eq!(status, sw_pal::proc_scan::HolderScanStatus::Unsupported);
    assert!(pids.is_empty());
}

#[cfg(feature = "test-fakes")]
mod fake {
    use super::*;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    use support::{DaemonHooks, Fixture, in_process_platform_with_handles, run_with_hooks};

    const RELEASE: &str = r#"{"selector":"COM0"}"#;
    const RECOVER: &str = r#"{"selector":"COM0","force":true}"#;

    /// 同一測試節點重入子行程；所有輸出交由 Process 的隔離檔收集。
    fn child() -> bool {
        let Ok(mode) = std::env::var("SW_269_MODE") else { return false; };
        if mode == "console-host" {
            // 私有 console 的 host 只回收子行程；真正的 daemon 另以 NEW_PROCESS_GROUP 建立。
            let root = std::path::PathBuf::from(std::env::var_os("SW_269_ROOT").unwrap());
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            cmd.args(["--exact", &std::env::var("SW_269_NODE").unwrap(), "--nocapture", "--test-threads=1"])
                .env("SW_269_MODE", std::env::var("SW_269_CHILD_MODE").unwrap())
                .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
            let mut daemon = ChildGuard(sw_pal::test_support::spawn_console_process_group(cmd).unwrap());
            fs::write(root.join("console-child-pid"), daemon.0.id().to_string()).unwrap();
            let end = std::time::Instant::now() + Duration::from_secs(180);
            let code = loop {
                if let Some(status) = daemon.0.try_wait().unwrap() { break status.code().unwrap_or(1); }
                if root.join("host-stop").exists() || std::time::Instant::now() >= end {
                    daemon.0.kill().unwrap();
                    daemon.0.wait().unwrap();
                    break 1;
                }
                std::thread::sleep(Duration::from_millis(20));
            };
            drop(daemon);
            std::process::exit(code);
        }
        if mode == "sender" {
            let pid = std::env::var("SW_269_PID").unwrap().parse().unwrap();
            sw_pal::test_support::attach_test_console(pid).expect("sender 附加測試 console");
            sw_pal::test_support::send_console_control_event(pid, sw_pal::test_support::ConsoleControlEvent::CtrlBreak).expect("定向 CTRL_BREAK");
            return true;
        }
        let vars: BTreeMap<String, String> = std::env::vars().collect();
        let root = PathBuf::from(std::env::var_os("SW_269_ROOT").unwrap());
        let fake_path = root.join("memory-uart").to_string_lossy().into_owned();
        let device = sw_pal::traits::DeviceInfo::new("COM250", &fake_path);
        let background_device = device.clone();
        let (mut p, handles) = in_process_platform_with_handles(&vars, vec![("COM250".into(), device)], Fixture::ReadyShell);
        if mode == "nonisolated" {
            let mut alternate = vars.clone();
            alternate.insert("SERIALWRAP_STATE_DIR".into(), String::new());
            alternate.insert("SERIALWRAP_TEST_DEVICE_ALLOWLIST".into(), String::new());
            let env = sw_pal::fakes::FakeEnv::default();
            *env.vars.lock().unwrap() = alternate;
            p.env = Arc::new(env);
        }
        let manager_slot: Arc<std::sync::Mutex<Option<Arc<sw_core::session_manager::SessionManager>>>> = Arc::new(std::sync::Mutex::new(None));
        let manager_hook = manager_slot.clone();
        let console = Arc::new(sw_pal::fakes::FakeConsoleFactory::new(sw_pal::ConsoleKind::TcpTelnet));
        let console_client = if mode == "handoff-window" {
            p.console = console.clone();
            p.caps.console_kind = sw_pal::ConsoleKind::TcpTelnet;
            p.caps.flash_endpoint = false;
            Some(console.connect())
        } else { None };
        p.signals.install().expect("先安裝控制事件 handler");
        let dev = handles.devices[0].clone();
        dev.on_tx_match("^echo issue269", Box::new(|_| b"root@t:/# ".to_vec()));
        // 明確的快照請求／完成事件，供父行程核對零 TX；不以 sleep 推論 worker 已收斂。
        let stop = Arc::new(AtomicBool::new(false));
        let monitor_stop = stop.clone();
        let monitor_root = root.clone();
        let monitor_dev = dev.clone();
        let script = handles.script.clone();
        let monitor = std::thread::spawn(move || {
            let mut previous = String::new();
            let mut recovered = false;
            let mut background_done = false;
            while !monitor_stop.load(Ordering::SeqCst) {
                if !background_done && monitor_root.join("background-trigger").exists() {
                    let manager = manager_slot.lock().unwrap().clone().expect("manager 已建立");
                    fs::write(monitor_root.join("background-opens"), monitor_dev.open_count().to_string()).unwrap();
                    let source_guard = script.lock().unwrap();
                    let source = source_guard.as_ref().expect("裝置來源已建立");
                    source.set(Vec::new());
                    manager.update_devices(&[]);
                    let snapshot = vec![("COM250".into(), background_device.clone())];
                    source.set(snapshot.clone());
                    manager.update_devices(&snapshot);
                    let client = console_client.as_ref().unwrap();
                    client.push_input(b"echo HANDOFF_WINDOW_MARK\n");
                    wait("假 console 行已被 hub 消費", || client.input_pending() == 0);
                    fs::write(monitor_root.join("background-done"), b"").unwrap();
                    background_done = true;
                }
                if !recovered && monitor_dev.tx_since(0).contains(&3) {
                    fs::write(monitor_root.join("recovering"), "已收到 Ctrl-C").unwrap();
                    if monitor_root.join("recover-reply").exists() {
                        monitor_dev.push_rx_now(b"root@t:/# ");
                        recovered = true;
                    }
                }
                if let Ok(token) = fs::read_to_string(monitor_root.join("snapshot")) {
                    if token != previous {
                        fs::write(monitor_root.join(format!("tx-{token}")), monitor_dev.tx_since(0)).unwrap();
                        fs::write(monitor_root.join(format!("ack-{token}")), "完成").unwrap();
                        previous = token;
                    }
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let commit_hook = |name: &'static str| {
            let root = root.clone();
            Box::new(move || {
                fs::write(root.join(name), "到達 release commit 邊界").unwrap();
                wait("父行程放行 commit", || root.join("go").exists());
            }) as Box<dyn Fn() + Send + Sync>
        };
        let trace_root = root.clone();
        let double = mode == "double-control";
        let window_root = root.clone();
        let hooks_window = mode == "handoff-window";
        let hooks = DaemonHooks {
            on_manager: Some(Box::new(move |m| *manager_hook.lock().unwrap() = Some(m))),
            // 延伸的是測試中的凍結窗口，停止序尚未開始；避免用 3 秒猜測背景事件已被消費。
            before_server_stop_accept: hooks_window.then(|| Box::new(move || {
                wait("背景事件驗證完成才開始停止序", || window_root.join("background-done").exists());
            }) as Box<dyn Fn() + Send + Sync>),
            before_state_commit: (mode == "before").then(|| commit_hook("before")),
            after_state_commit: (mode == "after").then(|| commit_hook("after")),
            trace: Some(Box::new(move |event| {
                if event.shutdown_step() == Some("server.stop_accept") {
                    fs::write(trace_root.join("stopping"), "第一個停止事件已收到").unwrap();
                    if double { wait("第二個控制事件送達後放行", || trace_root.join("go").exists()); }
                }
                if event.shutdown_step() == Some("wal.sync_close") {
                    fs::write(trace_root.join("wal-closed"), "完成").unwrap();
                }
            })),
            ..DaemonHooks::default()
        };
        let code = run_with_hooks(vec!["serialwrapd".into()], p, hooks);
        stop.store(true, Ordering::SeqCst);
        monitor.join().unwrap();
        fs::write(root.join("final-tx"), dev.tx_since(0)).unwrap();
        fs::write(root.join("opens"), dev.open_count().to_string()).unwrap();
        assert!(!dev.is_open(), "退出前假 UART handle 必須釋放");
        std::process::exit(code);
    }

    fn snapshot(env: &Sandbox) -> Vec<u8> {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let token = N.fetch_add(1, Ordering::SeqCst).to_string();
        fs::write(env.path("snapshot"), &token).unwrap();
        wait("TX 快照完成", || env.path(&format!("ack-{token}")).exists());
        fs::read(env.path(&format!("tx-{token}"))).unwrap()
    }

    fn start(env: &Sandbox, node: &str, mode: &str) -> Process {
        let d = env.fixture(node, mode, false);
        env.ready();
        d
    }

    fn stop(env: &Sandbox, d: &mut Process) {
        assert_eq!(env.call("daemon.stop", "{}")["ok"], true);
        assert_eq!(d.exited().code(), Some(0), "{}", d.stderr());
        assert!(!d.stderr().contains("shutdown incomplete"), "{}", d.stderr());
        assert!(stream(&env.endpoint).is_err(), "退出後 listener 已關閉");
    }

    fn valid_wal(env: &Sandbox) {
        let wal = fs::read_to_string(env.path("wal/raw.wal.ndjson")).unwrap();
        assert!(!wal.is_empty(), "需有真實假裝置流量，避免空 WAL 的空泛成功");
        assert!(wal.ends_with('\n'));
        for line in wal.lines() { assert!(pyjson::loads(line).is_ok(), "不完整 WAL：{line}"); }
    }

    #[cfg(windows)]
    #[test]
    fn state_acl_failure_exits_before_open() {
        if child() { return; }
        let env = Sandbox::new();
        let mut acl = DenyWrite::new(&env.path("state"));
        let mut d = env.fixture("fake::state_acl_failure_exits_before_open", "plain", false);
        assert_eq!(d.exited().code(), Some(1), "{}", d.stderr());
        assert!(d.stderr().contains("PermissionError:"), "{}", d.stderr());
        assert_eq!(fs::read(env.path("final-tx")).unwrap(), b"");
        assert_eq!(fs::read_to_string(env.path("opens")).unwrap(), "0");
        assert_eq!(fs::read_dir(env.path("state")).unwrap().count(), 0);
        acl.restore();
    }

    #[cfg(windows)]
    #[test]
    fn wal_acl_failure_blocks_login_probe() {
        if child() { return; }
        let env = Sandbox::new();
        let mut acl = DenyWrite::new(&env.path("wal"));
        let mut d = env.fixture("fake::wal_acl_failure_blocks_login_probe", "plain", false);
        wait("登入因 WAL 失敗而 DETACHED", || {
            let s = env.call("session.get_state", RELEASE)["session"].clone();
            s["state"] == "DETACHED" && s["last_error"] == "ATTACH_FAILED:WalUnavailableError"
        });
        let health = env.call("health.status", "{}");
        assert_eq!(health["wal"]["healthy"], false);
        assert_eq!(health["wal"]["unhealthy_reason"], "write_failed");
        assert!(snapshot(&env).is_empty());
        assert_eq!(env.call("command.submit", r#"{"selector":"COM0","cmd":"echo x"}"#)["error_code"], "SESSION_NOT_READY");
        assert!(snapshot(&env).is_empty());
        acl.restore();
        stop(&env, &mut d);
    }

    #[cfg(windows)]
    #[test]
    fn wal_fault_splits_agent_and_auto_tx() {
        if child() { return; }
        let env = Sandbox::new();
        let mut d = start(&env, "fake::wal_fault_splits_agent_and_auto_tx", "plain");
        fs::remove_file(env.path("wal/raw.wal.ndjson")).unwrap();
        let mut acl = DenyWrite::new(&env.path("wal"));
        wait("WAL unhealthy", || env.call("health.status", "{}")["wal"]["healthy"] == false);
        let r = env.call("command.submit", r#"{"selector":"COM0","cmd":"echo issue269","completion_regex":"root@t:"}"#);
        assert_eq!(r["ok"], true, "{r:?}");
        let id = r["cmd_id"].as_str().expect("命令 ID");
        wait("agent 命令完成", || env.call("command.get", &format!("{{\"cmd_id\":{}}}", json(id)))["command"]["status"] == "done");
        let before = snapshot(&env);
        assert!(before.windows(b"echo issue269\n".len()).any(|w| w == b"echo issue269\n"));
        env.wait_call("self-test 已完成失敗的 probe，而非忙碌回覆", "session.self_test", RELEASE,
            |v| v["ok"] == true && v["probe_ok"] == false);
        assert_eq!(snapshot(&env), before, "WAL fault 時自動 probe 零 TX");
        acl.restore();
        stop(&env, &mut d);
    }

    fn release_async(env: &Sandbox) -> std::thread::JoinHandle<PyValue> {
        let endpoint = env.endpoint.clone();
        std::thread::spawn(move || call(&endpoint, "device.release", RELEASE))
    }

    fn crash_boundary(node: &str, mode: &str) {
        let env = Sandbox::new();
        let mut d = start(&env, node, mode);
        let before = fs::read(env.path("state/state.json")).unwrap();
        let release = release_async(&env);
        wait("release commit 邊界", || env.path(mode).exists());
        assert!(!release.is_finished(), "尚未放行就不可回覆");
        let committed = fs::read(env.path("state/state.json")).unwrap();
        if mode == "before" { assert_eq!(committed, before); }
        else { assert_ne!(committed, before); }
        d.kill();
        assert_eq!(release.join().unwrap(), PyValue::Null, "強制終止前未回覆");
        let mut successor = env.fixture(node, "plain", false);
        wait("繼任 daemon endpoint", || env.call("health.ping", "{}")["ok"] == true);
        let state = env.call("session.get_state", RELEASE)["session"]["state"].clone();
        if mode == "after" {
            assert_eq!(state, "RELEASED");
            stop(&env, &mut successor);
            assert_eq!(fs::read_to_string(env.path("opens")).unwrap(), "0", "RELEASED 不重開裝置");
        } else {
            env.ready();
            assert_ne!(state, "RELEASED");
            stop(&env, &mut successor);
            assert_ne!(fs::read_to_string(env.path("opens")).unwrap(), "0");
        }
    }

    #[test]
    fn kill_before_commit_restores_previous_state() {
        if child() { return; }
        crash_boundary("fake::kill_before_commit_restores_previous_state", "before");
    }
    #[test]
    fn kill_after_commit_keeps_released_after_restart() {
        if child() { return; }
        crash_boundary("fake::kill_after_commit_keeps_released_after_restart", "after");
    }

    #[test]
    fn release_env_hooks_are_isolation_guarded() {
        if child() { return; }
        let node = "fake::release_env_hooks_are_isolation_guarded";
        let mut env = Sandbox::new();
        env.vars.insert("SERIALWRAP_TEST_KILL_AFTER_SAVE".into(), "1".into());
        let mut d = start(&env, node, "plain");
        assert_eq!(env.call("device.release", RELEASE), PyValue::Null);
        assert_eq!(d.exited().code(), Some(137), "{}", d.stderr());
        assert!(d.stderr().contains("state 已落盤"));
        env.vars.remove("SERIALWRAP_TEST_KILL_AFTER_SAVE");
        let mut successor = env.fixture(node, "plain", false);
        wait("重啟後 RELEASED", || env.call("session.get_state", RELEASE)["session"]["state"] == "RELEASED");
        stop(&env, &mut successor);
        assert_eq!(fs::read_to_string(env.path("opens")).unwrap(), "0");

        let mut env = Sandbox::new();
        let pause = env.path("pause");
        env.vars.insert("SERIALWRAP_TEST_PAUSE_BEFORE_RELEASE_SAVE".into(), pause.to_string_lossy().into_owned());
        let mut d = start(&env, node, "plain");
        let before = fs::read(env.path("state/state.json")).unwrap();
        let release = release_async(&env);
        wait("env 暫停點", || pause.join("arrived").exists());
        assert_eq!(fs::read_to_string(pause.join("arrived")).unwrap(), format!("pid={}\n", d.child.id()));
        assert_eq!(fs::read(env.path("state/state.json")).unwrap(), before);
        assert!(!release.is_finished());
        fs::write(pause.join("go"), b"").unwrap();
        assert_eq!(release.join().unwrap()["ok"], true);
        assert_eq!(env.call("session.get_state", RELEASE)["session"]["state"], "RELEASED");
        stop(&env, &mut d);

        let mut env = Sandbox::new();
        env.vars.insert("SERIALWRAP_TEST_KILL_AFTER_SAVE".into(), "1".into());
        env.vars.insert("SERIALWRAP_TEST_PAUSE_BEFORE_RELEASE_SAVE".into(), env.path("pause").to_string_lossy().into_owned());
        let mut d = start(&env, node, "nonisolated");
        assert_eq!(env.call("device.release", RELEASE)["ok"], true);
        assert!(!env.path("pause/arrived").exists());
        assert!(d.stderr().contains("非隔離實例不得終止行程"), "{}", d.stderr());
        assert!(d.stderr().contains("非隔離實例不得暫停"), "{}", d.stderr());
        stop(&env, &mut d);
    }

    fn send_break(env: &Sandbox, node: &str, pid: u32) {
        let mut cmd = env.command(std::env::current_exe().unwrap());
        cmd.args(["--exact", node, "--nocapture", "--test-threads=1"])
            .env("SW_269_MODE", "sender").env("SW_269_PID", pid.to_string());
        let mut sender = Process::spawn(env, cmd, false);
        assert!(sender.exited().success(), "{}", sender.stderr());
    }

    fn control_stop(node: &str, double: bool) {
        let env = Sandbox::new();
        let mut d = env.fixture(node, if double { "double-control" } else { "plain" }, true);
        env.ready();
        send_break(&env, node, fs::read_to_string(env.path("console-child-pid")).unwrap().parse().unwrap());
        if double {
            wait("第一個控制事件已進停止序", || env.path("stopping").exists());
            send_break(&env, node, fs::read_to_string(env.path("console-child-pid")).unwrap().parse().unwrap());
            fs::write(env.path("go"), b"").unwrap();
        }
        assert_eq!(d.exited().code(), Some(0), "{}", d.stderr());
        assert!(!d.stderr().contains("shutdown incomplete"), "{}", d.stderr());
        assert!(env.path("wal-closed").exists());
        valid_wal(&env);
        assert!(stream(&env.endpoint).is_err());
        let mut successor = start(&env, node, "plain");
        stop(&env, &mut successor);
    }

    #[cfg(windows)]
    #[test]
    fn console_control_orderly_stop_flushes_and_releases_lock() {
        if child() { return; }
        control_stop("fake::console_control_orderly_stop_flushes_and_releases_lock", false);
    }
    #[cfg(windows)]
    #[test]
    fn second_console_control_keeps_orderly_stop() {
        if child() { return; }
        control_stop("fake::second_console_control_keeps_orderly_stop", true);
    }

    #[test]
    fn client_gone_recover_does_not_process_pipelined_stop() {
        if child() { return; }
        let env = Sandbox::new();
        let mut d = start(&env, "fake::client_gone_recover_does_not_process_pipelined_stop", "plain");
        let mut s = stream(&env.endpoint).unwrap();
        // FIN 保留讀端並不等於 client gone；用原生 abortive close 產生 RST，確保第一次回應失敗。
        s.write_all(format!("{{\"id\":3,\"method\":\"session.recover\",\"params\":{RECOVER}}}\n{{\"id\":4,\"method\":\"daemon.stop\"}}\n").as_bytes()).unwrap();
        wait("假 DUT 收到 recover Ctrl-C，尚未回覆", || env.path("recovering").exists());
        sw_pal::test_support::reset_tcp_stream(s).expect("用 RST 關閉測試連線");
        fs::write(env.path("recover-reply"), b"").unwrap();
        // READY recover 不改 state；self-test 的 busy gate 會等 side op 結算，不能用原有 READY 當完成事件。
        env.wait_call("recover side op 已結算且 probe 成功", "session.self_test", RELEASE, |v| v["ok"] == true && v["probe_ok"] == true);
        let barrier = env.call("command.submit", r#"{"selector":"COM0","cmd":"echo issue269-barrier","completion_regex":"root@t:"}"#);
        assert_eq!(barrier["ok"], true, "{barrier:?}");
        let id = barrier["cmd_id"].as_str().unwrap();
        env.wait_call("recover 後 command barrier", "command.get", &format!("{{\"cmd_id\":{}}}", json(id)), |v| v["command"]["status"] == "done");
        assert!(snapshot(&env).windows(b"echo issue269-barrier\n".len()).any(|w| w == b"echo issue269-barrier\n"));
        assert_eq!(env.call("health.status", "{}")["ok"], true);
        let wal = fs::read_to_string(env.path("wal/raw.wal.ndjson")).unwrap();
        let recover: Vec<_> = wal.lines().filter_map(|l| pyjson::loads(l).ok()).filter(|r| r["dir"] == "TX" && r["source"].as_str().is_some_and(|s| s.contains("recover"))).collect();
        assert_eq!(recover.len(), 1, "{recover:?}");
        assert_eq!(recover[0]["payload_b64"], "Aw==");
        stop(&env, &mut d);
        valid_wal(&env);
    }
    #[test]
    fn stop_from_second_connection_during_force_recover() {
        if child() { return; }
        let env = Sandbox::new();
        let mut d = start(&env, "fake::stop_from_second_connection_during_force_recover", "plain");
        let mut recovering = stream(&env.endpoint).unwrap();
        recovering.write_all(format!("{{\"id\":3,\"method\":\"session.recover\",\"params\":{RECOVER}}}\n").as_bytes()).unwrap();
        wait("recover 已送 Ctrl-C，回應尚未放行", || env.path("recovering").exists());
        sw_pal::test_support::reset_tcp_stream(recovering).expect("原 recover client 斷線");
        let endpoint = env.endpoint.clone();
        let stopping = std::thread::spawn(move || call(&endpoint, "daemon.stop", "{}"));
        wait("第二連線停止已進入停止序", || env.path("stopping").exists());
        fs::write(env.path("recover-reply"), b"").unwrap();
        assert_eq!(stopping.join().unwrap()["ok"], true);
        assert_eq!(d.exited().code(), Some(0), "{}", d.stderr());
        assert!(!d.stderr().contains("shutdown incomplete"), "{}", d.stderr());
        assert!(stream(&env.endpoint).is_err());
        valid_wal(&env);
    }

    #[test]
    fn handoff_drain_background_device_and_console_zero_tx() {
        if child() { return; }
        let env = Sandbox::new();
        let mut d = start(&env, "fake::handoff_drain_background_device_and_console_zero_tx", "handoff-window");
        wait("TCP console 已登記", || matches!(&env.call("session.console_list", RELEASE)["consoles"], PyValue::List(v) if v.len() == 1));
        let granted = env.call("daemon.handoff_stop", r#"{"reason":"update"}"#);
        let replied = std::time::Instant::now();
        assert_eq!(granted["ok"], true, "{granted:?}");
        assert_eq!(granted["stopping"], true);
        let before = snapshot(&env);
        assert_eq!(env.call("health.ping", "{}")["ok"], true, "排空窗口仍接受唯讀 RPC");
        fs::write(env.path("background-trigger"), b"").unwrap();
        wait("裝置移除、接回與 console 行均已觸發", || env.path("background-done").exists());
        assert_eq!(d.exited().code(), Some(0), "{}", d.stderr());
        // 對照 Python 的 3 秒排空窗口；只量測事件間隔，不靠固定 sleep 猜測背景作業完成。
        assert!(replied.elapsed() + Duration::from_millis(500) >= Duration::from_secs(3), "窗口結束前不得退出");
        assert_eq!(fs::read(env.path("final-tx")).unwrap(), before, "交接回覆後，背景重探與 console 行均零 TX");
        assert_eq!(fs::read(env.path("opens")).unwrap(), fs::read(env.path("background-opens")).unwrap(), "凍結後不重開裝置");
        assert!(!d.stderr().contains("shutdown incomplete"), "{}", d.stderr());
        assert!(env.path("wal-closed").exists());
        assert!(stream(&env.endpoint).is_err());
        valid_wal(&env);
    }

}
