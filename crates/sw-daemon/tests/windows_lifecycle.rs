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

// 私有 console host 與 sender 同時供正式入口及假 DUT 使用；正式 host 只安裝關窗確認 handler。
fn console_child() -> bool {
    let Ok(mode) = std::env::var("SW_269_MODE") else { return false; };
    if mode == "console-host" {
        // 私有 console 的 host 啟動正式 CLI 或回收 fake 子行程。
        let root = std::path::PathBuf::from(std::env::var_os("SW_269_ROOT").unwrap());
        let formal = std::env::var("SW_269_CHILD_MODE").as_deref() == Ok("formal");
        if formal {
            sw_pal::test_support::install_console_close_exit_handler().expect("安裝測試專用關窗確認");
            // 經正式 CLI 啟動 detached daemon；host 與 CLI 同屬本測試的私有 console。
            let mut cmd = std::process::Command::new(root.join("bin/serialwrap.exe"));
            cmd.args(["daemon", "start", "--force-spawn"]).stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::from(fs::File::create(root.join("starter.json")).unwrap()));
            let mut starter = ChildGuard(cmd.spawn().unwrap());
            let mut status = None;
            wait("正式 daemon start 完成", || { status = starter.0.try_wait().unwrap(); status.is_some() });
            assert!(status.unwrap().success(), "正式 CLI 啟動失敗");
            let result = pyjson::loads(&fs::read_to_string(root.join("starter.json")).unwrap()).unwrap();
            assert_eq!(result["ok"], true);
            let pid = u32::try_from(result["pid"].as_i64().unwrap()).unwrap();
            publish_console_pid(&root, pid);
            wait("父行程要求關閉啟動終端", || root.join("host-stop").exists());
            let closed = if std::env::var("SW_269_CLOSE_FAIL").as_deref() == Ok("1") {
                Err(std::io::Error::other("注入關窗 API 失敗"))
            } else { sw_pal::test_support::close_test_console() };
            closed.expect("關閉本測試的私有 console");
            // WM_CLOSE 非同步；只有收到 CTRL_CLOSE_EVENT 的專用 handler 可確認成功。
            wait("console 關閉應結束 host", || false);
            unreachable!();
        }
        let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", &std::env::var("SW_269_NODE").unwrap(), "--nocapture", "--test-threads=1"])
            .env("SW_269_MODE", std::env::var("SW_269_CHILD_MODE").unwrap());
        cmd.stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
        let mut daemon = ChildGuard(sw_pal::test_support::spawn_console_process_group(cmd).unwrap());
        publish_console_pid(&root, daemon.0.id());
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
    false
}

fn send_break(env: &Sandbox, node: &str, pid: u32) {
    let mut cmd = env.command(std::env::current_exe().unwrap());
    cmd.args(["--exact", node, "--nocapture", "--test-threads=1"])
        .env("SW_269_MODE", "sender").env("SW_269_PID", pid.to_string());
    let mut sender = Process::spawn(env, cmd, false);
    assert!(sender.exited().success(), "{}", sender.stderr());
}

// hosted runner 上 WM_CLOSE 送出成功，但 60 秒內收不到 CTRL_CLOSE_EVENT（PR 452）；需要真正的桌面視窗。
// 關窗失敗的判定仍由下一案在 hosted runner 驗證。
#[cfg(all(test, windows))]
#[ignore = "cap:interactive_desktop"]
#[test]
fn cap_interactive_desktop__formal_console_close_keeps_daemon() {
    if console_child() { return; }
    formal_console_case("cap_interactive_desktop__formal_console_close_keeps_daemon", false)
        .expect("host 必須收到關窗事件；panic／API 失敗不得當成成功");
}

#[cfg(all(test, windows))]
#[test]
fn formal_console_close_api_error_is_rejected() {
    if console_child() { return; }
    // 與正常案例走同一個父案例；只有注入不同。父案例漏傳關窗結果時，這裡會得到 Ok 而變紅。
    let error = formal_console_case("formal_console_close_api_error_is_rejected", true)
        .expect_err("關窗 API 失敗不得成為關窗成功");
    assert!(error.contains("注入關窗 API 失敗"), "{error}");
}

/// 回傳關窗驗證的結果（失敗時附 host 的 stderr），由呼叫端判定；其餘斷言兩案相同。
fn formal_console_case(node: &str, close_failure: bool) -> Result<(), String> {
    // 模擬同機另一個合法測試 daemon；正式 CLI 仍須在自己的 endpoint 啟動。
    let mut neighbor = Sandbox::new();
    neighbor.vars.insert("SERIALWRAP_TEST_DEVICE_ALLOWLIST".into(), "issue269-no-device".into());
    let mut other = neighbor.daemon();
    // 以 PID 確認是自己啟動的那一個：選埠後到綁定前，埠可能被別的測試先占走。
    let other_pid = Some(i64::from(other.child.id()));
    wait("另一個隔離 daemon 已啟動", || {
        assert!(matches!(other.child.try_wait(), Ok(None)), "鄰居 daemon 提早退出：{}", other.stderr());
        neighbor.call("health.status", "{}")["pid"].as_i64() == other_pid
    });
    let mut env = Sandbox::new();
    if close_failure { env.vars.insert("SW_269_CLOSE_FAIL".into(), "1".into()); }
    // 正式執行檔用不匹配任何裝置的 allowlist 隔離；不使用 fixture 替代正式 main。
    env.vars.insert("SERIALWRAP_TEST_DEVICE_ALLOWLIST".into(), "issue269-no-device".into());
    fs::write(env.path("config/config.yaml"), format!("supervision_mode: on-demand\nsocket_path: {}\n", json(&env.endpoint))).unwrap();
    let daemon_bin = std::env::var_os("SW_TEST_SERIALWRAPD")
        .map(std::path::PathBuf::from).unwrap_or_else(|| env!("CARGO_BIN_EXE_serialwrapd").into());
    let cli_bin = std::env::var_os("SW_TEST_SERIALWRAP").map(std::path::PathBuf::from)
        .unwrap_or_else(|| daemon_bin.parent().unwrap().join("serialwrap.exe"));
    fs::create_dir_all(env.path("bin")).unwrap();
    fs::copy(&daemon_bin, env.path("bin/serialwrapd.exe")).unwrap();
    fs::copy(&cli_bin, env.path("bin/serialwrap.exe")).unwrap_or_else(|e|
        panic!("缺少同版的正式 CLI {}（{e}）：先 cargo build -p sw-cli -p sw-daemon，或以 SW_TEST_SERIALWRAP／SW_TEST_SERIALWRAPD 指定", cli_bin.display()));
    let mut running = InstalledSuccessor::new(env.endpoint.clone(), &env.path(""));
    let mut host = env.fixture(node, "formal", true);
    let pid = read_console_pid(&env.path("console-child-pid"));
    running.acquire(pid);
    env.wait_call("正式入口已啟動", "health.ping", "{}", |v| v["ok"] == true);
    assert_eq!(env.call("health.status", "{}")["pid"].as_i64(), Some(i64::from(pid)));
    fs::write(env.path("host-stop"), b"").unwrap();
    let closed = require_console_close_code(host.exited().code()).map_err(|e| format!("{e}\n{}", host.stderr()));
    assert_eq!(env.call("health.ping", "{}")["ok"], true, "啟動終端關閉後原 daemon 必須繼續服務");
    assert_eq!(env.call("health.status", "{}")["pid"].as_i64(), Some(i64::from(pid)), "不得由另一個 daemon 取代");
    running.stop();
    assert!(stream(&env.endpoint).is_err());
    let mut successor = env.daemon();
    env.wait_call("正式入口可重新取得鎖", "health.ping", "{}", |v| v["ok"] == true);
    assert_eq!(env.call("daemon.stop", "{}")["ok"], true);
    assert_eq!(successor.exited().code(), Some(0), "{}", successor.stderr());
    assert_eq!(neighbor.call("health.status", "{}")["pid"].as_i64(), other_pid, "另一個 daemon 不受影響");
    // 鄰居只用來製造共存條件：以自己持有的 handle 回收，不對 endpoint 送停止命令。
    other.kill();
    closed
}

#[cfg(all(test, windows))]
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

#[cfg(all(test, windows))]
#[test]
fn acl_backup_failure_does_not_abort_cleanup() {
    if std::env::var("SW_269_MODE").as_deref() == Ok("acl-backup-failure") {
        let root = std::path::PathBuf::from(std::env::var_os("SW_269_ROOT").unwrap());
        // 不存在的目錄使 /save 失敗；舊版會在 unwind 中再次 panic，整個子行程 abort。
        let result = std::panic::catch_unwind(|| DenyWrite::new(&root.join("missing-directory")));
        assert!(result.is_err(), "ACL 備份失敗必須回報錯誤");
        fs::write(root.join("backup-failure-recovered"), b"recovered\n").unwrap();
        return;
    }
    let env = Sandbox::new();
    let mut child = env.fixture("acl_backup_failure_does_not_abort_cleanup", "acl-backup-failure", false);
    assert_eq!(child.exited().code(), Some(0), "{}", child.stderr());
    assert_eq!(fs::read(env.path("backup-failure-recovered")).unwrap(), b"recovered\n");
}

/// Windows 不掃 UART holders；權限不足不是此平台可到達的狀態（serial.rs WindowsUartExclusive）。
#[cfg(all(test, windows))]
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
    use support::{DaemonHooks, Fixture, TraceEvent, in_process_platform_with_handles, run_with_hooks};

    const RELEASE: &str = r#"{"selector":"COM0"}"#;
    const RECOVER: &str = r#"{"selector":"COM0","force":true}"#;

    /// 同一測試節點重入子行程；所有輸出交由 Process 的隔離檔收集。
    fn child() -> bool {
        if console_child() { return true; }
        let Ok(mode) = std::env::var("SW_269_MODE") else { return false; };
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
        let foreground_root = root.clone();
        dev.on_tx_match("^foreground-never-completes$", Box::new(move |_| {
            fs::write(foreground_root.join("foreground-started"), b"").unwrap();
            Vec::new()
        }));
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
                    let client = console_client.as_ref().unwrap();
                    let hub = manager.console_hub_for_test("COM0").expect("console hub 已建立");
                    client.push_input(b"echo HANDOFF_WINDOW_MARK\n");
                    wait("假 console 行已被 hub 消費", || client.input_pending() == 0);
                    // 下一輪的命令交握保證前輪 read 的 pending 已送往 actor；也涵蓋分類前即被丟棄的輸入。
                    let (sent, received) = crossbeam_channel::bounded(1);
                    hub.cmd.try_send(sw_core::human_console::hub::HubCmd::TestRun(Box::new(move || {
                        sent.send(()).unwrap();
                    }))).expect("排入測試專用 hub 交握");
                    received.recv_timeout(LIMIT).expect("hub 已結算輸入輪次");
                    wait("hub pending 已送出", || hub.status.pending.load(Ordering::Acquire) == 0);
                    eprintln!("交接背景同步：等待 actor effects");
                    assert!(manager.wait_data_lane_barrier_for_test("COM0", LIMIT), "console 輸入 effects 已處理");
                    eprintln!("交接背景同步：等待 human TX 結算");
                    assert!(manager.wait_human_tx_lane_quiescent_for_test("COM0", LIMIT), "human TX 已結算");
                    // console 在 active epoch 仍存在時先驗證；裝置移除後會走 no_active_epoch 丟棄輸入。
                    let source_guard = script.lock().unwrap();
                    let source = source_guard.as_ref().expect("裝置來源已建立");
                    source.set(Vec::new());
                    manager.update_devices(&[]);
                    let snapshot = vec![("COM250".into(), background_device.clone())];
                    source.set(snapshot.clone());
                    manager.update_devices(&snapshot);
                    wait("裝置背景作業已結算", || manager.background_idle_for_test());
                    fs::write(monitor_root.join("background-tx"), monitor_dev.tx_since(0)).unwrap();
                    fs::write(monitor_root.join("background-opens"), monitor_dev.open_count().to_string()).unwrap();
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
        let grant_root = root.clone();
        let grant_dev = dev.clone();
        let hooks = DaemonHooks {
            on_manager: Some(Box::new(move |m| *manager_hook.lock().unwrap() = Some(m))),
            after_handoff_grant: hooks_window.then(|| Box::new(move || {
                fs::write(grant_root.join("handoff-baseline-tx"), grant_dev.tx_since(0)).unwrap();
                fs::write(grant_root.join("handoff-baseline-opens"), grant_dev.open_count().to_string()).unwrap();
            }) as Box<dyn Fn() + Send + Sync>),
            // 計時執行緒在停止受理前等父行程驗證，避免三秒期限與背景刺激競速。
            before_handoff_stop_accept: hooks_window.then(|| Box::new(move || {
                fs::write(window_root.join("drain-expired"), b"").unwrap();
                wait("背景事件驗證完成才停止受理", || window_root.join("background-verified").exists());
                fs::write(window_root.join("window-verified"), b"").unwrap();
            }) as Box<dyn Fn() + Send + Sync>),
            before_state_commit: (mode == "before").then(|| commit_hook("before")),
            after_state_commit: (mode == "after").then(|| commit_hook("after")),
            trace: Some(Box::new(move |event| {
                if let TraceEvent::SessionsDrained { flushed, .. } = &event {
                    let records = PyValue::List(flushed.iter().map(|(id, code)|
                        PyValue::List(vec![PyValue::from(id.as_str()), PyValue::from(code.as_str())])).collect());
                    fs::write(trace_root.join("flushed"), pyjson::dumps(&records, &pyjson::RPC_WIRE)).unwrap();
                }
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

    #[cfg(all(test, windows))]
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

    #[cfg(all(test, windows))]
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
        // 啟動時就看出目錄不可寫，不必等第一筆記錄寫入失敗；因此登入探測一個位元組都不送。
        assert_eq!(health["wal"]["unhealthy_reason"], "dir_unwritable");
        assert_eq!(health["wal"]["wal_dir_writable"], false);
        assert!(snapshot(&env).is_empty());
        assert_eq!(env.call("command.submit", r#"{"selector":"COM0","cmd":"echo x"}"#)["error_code"], "SESSION_NOT_READY");
        assert!(snapshot(&env).is_empty());
        acl.restore();
        stop(&env, &mut d);
    }

    #[cfg(all(test, windows))]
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
        // probe 必須因 WAL 不健康在寫出前被拒；忙碌回覆不算，等到真正執行為止。
        env.wait_call("self-test 的 probe 因 WAL 不健康被拒", "session.self_test", RELEASE, |v| v["ok"] == false
            && v["message"].as_str().is_some_and(|m| m.starts_with("tx incomplete: not_submitted 0/") && m.ends_with("wal_unhealthy")));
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
        wait_text(&pause.join("arrived"), &format!("pid={}\n", d.child.id()));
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

    fn control_stop(node: &str, double: bool, console: bool) {
        let env = Sandbox::new();
        let mut d = env.fixture(node, if double { "double-control" } else { "plain" }, console);
        env.ready();
        // 一筆前景命令不回 prompt；明確等到 DUT 收到命令，再確認兩筆排隊命令仍 accepted。
        let endpoint = env.endpoint.clone();
        let foreground = std::thread::spawn(move || call(&endpoint, "command.submit",
            r#"{"selector":"COM0","cmd":"foreground-never-completes","timeout_s":120}"#));
        wait("前景命令已送到假 DUT", || env.path("foreground-started").exists());
        let queued: Vec<String> = (0..2).map(|i| {
            let r = env.call("command.submit", &format!("{{\"selector\":\"COM0\",\"cmd\":\"queued-{i}\"}}"));
            assert_eq!(r["ok"], true, "{r:?}");
            let id = r["cmd_id"].as_str().unwrap().to_string();
            assert_eq!(env.call("command.get", &format!("{{\"cmd_id\":{}}}", json(&id)))["command"]["status"], "accepted");
            id
        }).collect();
        if console {
            send_break(&env, node, read_console_pid(&env.path("console-child-pid")));
        } else { assert_eq!(env.call("daemon.stop", "{}")["ok"], true); }
        if double {
            wait("第一個控制事件已進停止序", || env.path("stopping").exists());
            send_break(&env, node, read_console_pid(&env.path("console-child-pid")));
            fs::write(env.path("go"), b"").unwrap();
        }
        assert_eq!(d.exited().code(), Some(0), "{}", d.stderr());
        let _ = foreground.join().unwrap();
        let flushed = pyjson::loads(&fs::read_to_string(env.path("flushed")).unwrap()).unwrap();
        let PyValue::List(records) = flushed else { panic!("flushed 必須為清單"); };
        for id in queued {
            assert!(records.contains(&PyValue::List(vec![PyValue::from(id), PyValue::from("FLUSHED_BY_SHUTDOWN")])));
        }
        assert!(!d.stderr().contains("shutdown incomplete"), "{}", d.stderr());
        assert!(env.path("wal-closed").exists());
        valid_wal(&env);
        assert!(stream(&env.endpoint).is_err());
        let mut successor = start(&env, node, "plain");
        stop(&env, &mut successor);
    }

    #[test]
    fn rpc_stop_flushes_nonempty_queue() {
        if child() { return; }
        control_stop("fake::rpc_stop_flushes_nonempty_queue", false, false);
    }

    #[cfg(all(test, windows))]
    #[test]
    fn console_control_orderly_stop_flushes_and_releases_lock() {
        if child() { return; }
        control_stop("fake::console_control_orderly_stop_flushes_and_releases_lock", false, true);
    }
    #[cfg(all(test, windows))]
    #[test]
    fn second_console_control_keeps_orderly_stop() {
        if child() { return; }
        control_stop("fake::second_console_control_keeps_orderly_stop", true, true);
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
        let stopped = std::time::Instant::now();
        let stopping = std::thread::spawn(move || call(&endpoint, "daemon.stop", "{}"));
        wait("第二連線停止已進入停止序", || env.path("stopping").exists());
        fs::write(env.path("recover-reply"), b"").unwrap();
        assert_eq!(stopping.join().unwrap()["ok"], true);
        assert_eq!(d.exited().code(), Some(0), "{}", d.stderr());
        assert!(stopped.elapsed() <= Duration::from_secs(25), "stop 到退出須在 25 秒內：{:?}", stopped.elapsed());
        assert!(!d.stderr().contains("shutdown incomplete"), "{}", d.stderr());
        assert!(stream(&env.endpoint).is_err());
        valid_wal(&env);
    }

    #[test]
    fn handoff_drain_background_device_and_console_zero_tx() {
        if child() { return; }
        handoff_window_case("fake::handoff_drain_background_device_and_console_zero_tx", false);
    }

    #[test]
    fn handoff_drain_background_sampling_survives_delayed_parent() {
        if child() { return; }
        handoff_window_case("fake::handoff_drain_background_sampling_survives_delayed_parent", true);
    }

    fn handoff_window_case(node: &str, wait_deadline: bool) {
        let env = Sandbox::new();
        let mut d = start(&env, node, "handoff-window");
        wait("TCP console 已登記", || matches!(&env.call("session.console_list", RELEASE)["consoles"], PyValue::List(v) if v.len() == 1));
        let granted = env.call("daemon.handoff_stop", r#"{"reason":"update"}"#);
        // 強制在處理回覆前讓 daemon 的期限先到，重現接收端曾被換出的順序。
        if wait_deadline { wait("處理回覆前計時執行緒已到期", || env.path("drain-expired").exists()); }
        assert_eq!(granted["ok"], true, "{granted:?}");
        assert_eq!(granted["stopping"], true);
        let before = fs::read(env.path("handoff-baseline-tx")).unwrap();
        assert_eq!(env.call("health.ping", "{}")["ok"], true, "刺激與取樣前仍須接受 RPC");
        fs::write(env.path("background-trigger"), b"").unwrap();
        wait("裝置移除、接回與 console 行均已觸發", || env.path("background-done").exists());
        assert_eq!(fs::read(env.path("background-tx")).unwrap(), before, "停止受理前背景刺激零 TX");
        assert_eq!(fs::read(env.path("background-opens")).unwrap(), fs::read(env.path("handoff-baseline-opens")).unwrap(), "停止受理前不重開裝置");
        fs::write(env.path("background-verified"), b"").unwrap();
        assert_eq!(d.exited().code(), Some(0), "{}", d.stderr());
        assert!(env.path("window-verified").exists(), "所有刺激與取樣必須完成於停止受理前");
        // 本案以同步點驗證 grant → 背景結算 → 停止受理；三秒期限由不掛此 hook 的
        // handoff_stop::handoff_ok_then_sc11_stop_order 驗證，避免接收端記時受排程延遲污染。
        assert_eq!(fs::read(env.path("final-tx")).unwrap(), before, "交接回覆後，背景重探與 console 行均零 TX");
        assert_eq!(fs::read(env.path("opens")).unwrap(), fs::read(env.path("handoff-baseline-opens")).unwrap(), "交接回覆邊界起不重開裝置");
        assert!(!d.stderr().contains("shutdown incomplete"), "{}", d.stderr());
        assert!(env.path("wal-closed").exists());
        assert!(stream(&env.endpoint).is_err());
        valid_wal(&env);
    }

}
