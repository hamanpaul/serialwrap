//! issue 414 W2：啟動參數在任何掃描與開埠之前建立限制。
use sw_daemon::daemon_main::parse_args;
use sw_proto::runtime_paths::{EnvSnapshot, NativeTraits, RuntimePaths};

use sw_proto::pypath::{HomeLookup, PathFlavor};

struct Home;
impl HomeLookup for Home {
    fn current_user_home(&self) -> Option<String> { Some("/isolated".into()) }
    fn user_home(&self, _: &str) -> Option<String> { None }
}
fn parse(extra: &[&str]) -> bool {
    let paths = RuntimePaths::resolve(&EnvSnapshot::from_pairs(Vec::<(String, String)>::new()),
        NativeTraits { default_endpoint_is_tcp: false, path_flavor: PathFlavor::Posix }, &Home).unwrap();
    let argv = std::iter::once("serialwrapd").chain(extra.iter().copied()).map(str::to_string).collect::<Vec<_>>();
    parse_args(&argv, &paths).is_ok()
}
#[test]
fn pick_com_cancel_opens_nothing() {
    for args in [vec!["--share-device"], vec!["--share-device", ""], vec!["--share-device", "COM0"],
        vec!["--share-device", "COM5/../COM6"], vec!["--share-device", "\\\\.\\COM5"]] {
        assert!(!parse(&args), "缺值或非法 COM 必須拒絕：{args:?}");
    }
}
#[test]
fn all_open_attempts_stay_on_physical_com5_startup_accepts_restriction() {
    assert!(parse(&["--share-device", "COM5"]), "合法不可變 COM 限制必須可解析");
}
#[test]
fn no_share_argument_preserves_existing_startup() {
    assert!(parse(&[]));
    assert!(parse(&["--socket", "tcp://127.0.0.1:48799"]));
}

#[cfg(feature = "test-fakes")]
mod isolated {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::path::Path;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use sw_daemon::daemon_main::{run_with_hooks, DaemonHooks, TraceEvent};
    use sw_pal::fakes::*;
    use sw_pal::traits::*;
    use sw_proto::pyjson::{self, PyValue};

    struct Stop;
    impl SignalWait for Stop {
        fn install(&self) -> PalResult<()> { Ok(()) }
        fn wait_stop(&self, extra: crossbeam_channel::Receiver<()>) { let _ = extra.recv(); }
    }
    fn args(root: &Path, pipe: u64) -> Vec<String> {
        vec!["serialwrapd".into(), "--share-device".into(), "COM5".into(), "--share-root".into(),
            root.to_string_lossy().into_owned(), "--share-report-pipe".into(), pipe.to_string(),
            "--share-generation".into(), "0123456789abcdef0123456789abcdef".into()]
    }
    fn base(root: &Path) -> sw_pal::Platform {
        let native = sw_pal::native();
        let mut caps = native.caps;
        caps.native_device = sw_pal::DeviceBackendKind::Win;
        platform().caps(caps).fs(real_fs()).clock(native.clock)
            .env(FakeSysEnv::builder().home(root)
                .var("SERIALWRAP_CONFIG", "/一般設定不得讀取")
                .var("SERIALWRAP_TCP_PORT", "非法的繼承值")
                .var("SERIALWRAP_ENDPOINT", "tcp://127.0.0.1:48700").build())
            .registry(FakeRegistry::new(vec![("usb", "COM5")], &[]))
            .instance_lock(native.instance_lock).rpc_listen(native.rpc_listen)
            .console(Arc::new(FakeConsoleFactory::new(caps.console_kind)))
            .signals(Arc::new(Stop)).handlers(Arc::new(FakeHandlerSpawner::default()))
            .procs(Arc::new(FakeProcScan::default())).build()
    }
    /// 固定的假 PnP 快照；變更 instance 可模擬同號換板或查詢恢復。
    struct KnownRegistry(Mutex<Option<String>>);
    impl KnownRegistry { fn new() -> Arc<Self> { Arc::new(Self(Mutex::new(Some("BOARD_A".into())))) } }
    impl RegistryView for KnownRegistry {
        fn enum_values(&self, key: &str) -> PalResult<Vec<(String, String)>> {
            Ok(if key == SERIALCOMM_KEY { vec![("usb".into(), "COM5".into())] } else { vec![] })
        }
        fn enum_subkeys(&self, key: &str) -> PalResult<Vec<String>> {
            Ok(if key.ends_with("\\Enum\\USB") { vec!["VID_10C4&PID_EA60".into()] }
                else if key.ends_with("\\USB\\VID_10C4&PID_EA60") { self.0.lock().unwrap().iter().cloned().collect() }
                else { vec![] })
        }
        fn query_string(&self, key: &str, name: &str) -> PalResult<Option<String>> {
            Ok((key.contains("VID_10C4&PID_EA60") && key.ends_with("\\Device Parameters") && name == "PortName").then(|| "COM5".into()))
        }
        fn present_instances(&self) -> PalResult<Vec<String>> {
            Ok(self.0.lock().unwrap().iter().map(|id| format!("USB\\VID_10C4&PID_EA60\\{id}")).collect())
        }
    }
    #[test]
    fn excluded_target_fails_before_open_and_initial_scan() {
        for cfg in [
            "windows:\n  exclude_coms: [COM5]\n",
            "windows:\n  exclude_coms: COM5\n",
            "windows:\n  exclude_coms: [5]\n",
            "windows:\n  exclude_coms: [null]\n",
            "windows: []\n",
            "windows:\n  serial_console:\n    DUT:\n      console_port: '\\\\.\\COM5'\n      peer_port: COM6\n",
            "windows:\n  serial_console:\n    DUT:\n      console_port: COM5\n      peer_port: COM6\n",
            "windows:\n  exclude_usb: [{vid_pid: '格式錯誤'}]\n",
        ] {
            let root = tempfile::tempdir().unwrap();
            std::fs::create_dir(root.path().join("config")).unwrap();
            std::fs::write(root.path().join("config/config.yaml"), cfg).unwrap();
            let p = base(root.path());
            let stages = Arc::new(Mutex::new(Vec::new()));
            let trace = stages.clone();
            let (mut read, pipe) = sw_pal::share_pipe::test_pipe().unwrap();
            let code = run_with_hooks(args(root.path(), pipe), p, DaemonHooks {
                trace: Some(Box::new(move |s| trace.lock().unwrap().push(s))), ..Default::default()
            });
            assert_eq!(code, 2);
            assert!(!stages.lock().unwrap().contains(&TraceEvent::InitialScan));
            assert!(!root.path().join("state").exists());
            let mut report = String::new();
            read.read_to_string(&mut report).unwrap();
            assert!(report.is_empty());
        }
    }
    /// 只由下方測試以子程序執行，扮演被拒絕啟動的隔離 daemon；直接跑整套時立即返回。
    #[test]
    fn refused_daemon_process() {
        let Some(root) = std::env::var_os("SW_TEST_SHARE_REFUSED") else { return };
        let root = Path::new(&root);
        let mut p = base(root);
        match std::fs::read_to_string(root.join("registry")).unwrap_or_default().as_str() {
            "unreadable" => { let reg = FakeRegistry::new(vec![("usb", "COM5")], &[]); reg.fail(); p.registry = reg; }
            "bluetooth" => p.registry = FakeRegistry::new(vec![("usb", "COM5")], &["COM5"]),
            _ => {}
        }
        let (_read, pipe) = sw_pal::share_pipe::test_pipe().unwrap();
        std::process::exit(run_with_hooks(args(root, pipe), p, DaemonHooks::default()));
    }
    /// 啟動被拒時，stderr 恰有一行「錯誤碼: 分類」供 supervisor 說明原因；分類是固定的字，不含私有路徑。
    #[test]
    fn a_refused_start_reports_one_fixed_reason_without_private_paths() {
        const TARGET: &str = "profiles:\n  p:\n    platform: passthrough\ntargets:\n  - {com: COM5, profile: p, device_by_id: COM5}\n";
        let second = format!("{TARGET}  - {{com: COM6, profile: p, device_by_id: COM6}}\n");
        let outside = TARGET.replace("passthrough\n", "passthrough\n    log_dir: /elsewhere/someone\n");
        for (reason, files) in [
            ("rule", vec![("config/config.yaml", "windows:\n  exclude_coms: [COM5]\n")]),
            ("identity", vec![("config/config.yaml", "windows:\n  exclude_usb: [{vid_pid: '10c4:ea60'}]\n")]),
            ("settings", vec![("config/config.yaml", "windows:\n  exclude_coms: COM5\n")]),
            ("registry", vec![("registry", "unreadable")]),
            ("bluetooth", vec![("registry", "bluetooth")]),
            ("changed", vec![("chosen-device", r"USB\VID_10C4&PID_EA60\BOARD-A17")]),
            ("profile", vec![("profiles/target.yaml", second.as_str())]),
            ("profile", vec![("profiles/target.yaml", outside.as_str())]),
        ] {
            let root = tempfile::tempdir().unwrap();
            for dir in ["config", "profiles"] { std::fs::create_dir(root.path().join(dir)).unwrap(); }
            std::fs::write(root.path().join("profiles/target.yaml"), TARGET).unwrap();
            for (name, text) in files { std::fs::write(root.path().join(name), text).unwrap(); }
            let done = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "isolated::refused_daemon_process", "--nocapture"])
                .env("SW_TEST_SHARE_REFUSED", root.path()).output().unwrap();
            let said = String::from_utf8_lossy(&done.stderr);
            assert_eq!(done.status.code(), Some(2), "{reason}：{said}");
            assert_eq!(said.lines().collect::<Vec<_>>(), [format!("serialwrapd: SHARE_DEVICE_EXCLUDED: {reason}")], "{reason}");
        }
    }
    fn com5_fixture(root: &Path) -> (sw_pal::Platform, Arc<RecordingSerial>) {
        std::fs::create_dir(root.join("profiles")).unwrap();
        std::fs::write(root.join("profiles/target.yaml"), "profiles:\n  p:\n    platform: passthrough\ntargets:\n  - {com: COM5, profile: p, device_by_id: COM5}\n").unwrap();
        let mut p = base(root);
        let raw = FakeSerialBackend::new();
        raw.add_device("COM5");
        let recording = Arc::new(RecordingSerial { raw, attempts: Mutex::new(Vec::new()) });
        p.serial = recording.clone();
        p.devices = Box::new(|_| Box::new(FakeDeviceSource::new(vec![("COM5".into(), DeviceInfo::new("COM5", "COM5"))]).0));
        (p, recording)
    }
    #[test]
    fn pick_com_cancel_opens_nothing_when_report_pipe_is_read_end() {
        // 先以同一 fixture 的合法寫端證明可到初掃，避免缺 target 造成假綠。
        let valid = tempfile::tempdir().unwrap();
        let (p, _) = com5_fixture(valid.path());
        let stages = Arc::new(Mutex::new(Vec::new()));
        let trace = stages.clone();
        let (mut read, pipe) = sw_pal::share_pipe::test_pipe().unwrap();
        let argv = args(valid.path(), pipe);
        let daemon = std::thread::spawn(move || run_with_hooks(argv, p, DaemonHooks {
            trace: Some(Box::new(move |s| trace.lock().unwrap().push(s))), ..Default::default()
        }));
        let mut report = String::new();
        read.read_to_string(&mut report).unwrap();
        let value = pyjson::loads(&report).unwrap();
        let endpoint = value["endpoint"].as_str().unwrap();
        let _ = call(endpoint, "daemon.stop", "{}");
        assert_eq!(daemon.join().unwrap(), 0);
        assert!(stages.lock().unwrap().contains(&TraceEvent::InitialScan));
        assert!(valid.path().join("state").exists());

        let root = tempfile::tempdir().unwrap();
        let (p, recording) = com5_fixture(root.path());
        let stages = Arc::new(Mutex::new(Vec::new()));
        let trace = stages.clone();
        let (read, writer) = sw_pal::share_pipe::test_pipe().unwrap();
        let raw = sw_pal::share_pipe::test_pipe_read_handle(&read);
        let code = run_with_hooks(args(root.path(), raw), p, DaemonHooks {
            trace: Some(Box::new(move |s| trace.lock().unwrap().push(s))), ..Default::default()
        });
        let scanned = stages.lock().unwrap().contains(&TraceEvent::InitialScan);
        // 錯誤實作接管讀端後可能已關閉它；避免測試重複關閉。
        if scanned || root.path().join("state").exists() { std::mem::forget(read); }
        drop(sw_pal::share_pipe::SharePipe::inherited(writer).unwrap());
        assert_eq!(code, 2);
        assert!(!scanned, "回報讀端必須在初掃前拒絕");
        assert!(!root.path().join("state").exists(), "讀端須在建立 state 前拒絕");
        assert!(recording.attempts.lock().unwrap().is_empty(), "無論指定或其他 COM 都不得嘗試開埠");
    }
    fn call(endpoint: &str, method: &str, params: &str) -> PyValue {
        let mut conn = std::net::TcpStream::connect(endpoint.strip_prefix("tcp://").unwrap()).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        writeln!(conn, "{{\"id\":1,\"method\":\"{method}\",\"params\":{params}}}").unwrap();
        let mut line = String::new();
        BufReader::new(conn).read_line(&mut line).unwrap();
        pyjson::loads(&line).unwrap()
    }
    struct HeldSerial { attempts: std::sync::atomic::AtomicUsize, held: std::sync::mpsc::Sender<()>, thread: Mutex<Option<std::thread::ThreadId>> }
    impl SerialBackend for HeldSerial {
        fn open_exclusive(&self, _: &DevicePath, _: &SerialConfig) -> Result<Box<dyn SerialHandle>, OpenError> {
            *self.thread.lock().unwrap() = Some(std::thread::current().id());
            self.attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.held.send(()).unwrap();
            Err(OpenError::Held(HolderReport { pids: vec![], holder_unknown: true, status: HolderScanStatus::Unsupported }))
        }
    }
    #[test]
    fn busy_then_free_release_cancels_without_another_open() {
        use std::sync::atomic::Ordering;
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("profiles")).unwrap();
        std::fs::write(root.path().join("profiles/target.yaml"), "profiles:\n  p:\n    platform: passthrough\ntargets:\n  - {com: COM5, profile: p, device_by_id: COM5}\n").unwrap();
        let mut p = base(root.path());
        p.registry = KnownRegistry::new();
        let clock = FakeClock::at(0, 0);
        p.clock = clock.clone();
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let held = Arc::new(HeldSerial { attempts: std::sync::atomic::AtomicUsize::new(0), held: held_tx, thread: Mutex::new(None) });
        let (backoff_tx, backoff_rx) = std::sync::mpsc::sync_channel(1);
        let retry = held.clone();
        clock.set_threaded_wait_hook_for_test(Some(Arc::new(move |event| {
            if event == sw_pal::fakes::clock::ThreadedWaitEvent::BeforeSelect
                && *retry.thread.lock().unwrap() == Some(std::thread::current().id()) {
                let _ = backoff_tx.try_send(());
            }
        })));
        p.serial = held.clone();
        p.devices = Box::new(|_| Box::new(FakeDeviceSource::new(vec![("COM5".into(), DeviceInfo::new("COM5", "COM5"))]).0));
        let (mut read, pipe) = sw_pal::share_pipe::test_pipe().unwrap();
        let argv = args(root.path(), pipe);
        let (manager_tx, manager_rx) = std::sync::mpsc::channel();
        let daemon = std::thread::spawn(move || run_with_hooks(argv, p, DaemonHooks {
            on_manager: Some(Box::new(move |manager| {
                manager_tx.send(manager).unwrap();
            })), ..Default::default()
        }));
        let mut report = String::new(); read.read_to_string(&mut report).unwrap();
        let value = pyjson::loads(&report).unwrap();
        let endpoint = value["endpoint"].as_str().unwrap();
        let checked = std::panic::catch_unwind(|| {
            held_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            backoff_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            assert_eq!(held.attempts.load(Ordering::SeqCst), 1, "時鐘未推進，固定第一次 Held");
            let endpoint = endpoint.to_string();
            let release = std::thread::spawn(move || call(&endpoint, "device.release", r#"{"selector":"COM5"}"#));
            // 固定假時鐘，直接核對帳本的取消登記；確認後才跨過首輪退避期限。
            let manager = manager_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            loop {
                if manager.custody_for_test("COM5").is_some_and(|rec| rec.cancel == Some(sw_core::custody::CustodyCancel::Release)) { break; }
                assert!(std::time::Instant::now() < deadline, "release 必須先在帳本登記取消");
                std::thread::yield_now();
            }
            clock.advance(Duration::from_millis(100));
            let response = release.join().unwrap();
            assert_eq!(response["ok"], true, "release 必須結束已取消的開埠：{response:?}");
            assert_eq!(held.attempts.load(Ordering::SeqCst), 1, "取消後不可再嘗試底層 open");
        });
        let _ = call(endpoint, "daemon.stop", "{}");
        assert_eq!(daemon.join().unwrap(), 0);
        if let Err(panic) = checked { std::panic::resume_unwind(panic); }
    }
    struct RecordingSerial { raw: Arc<FakeSerialBackend>, attempts: Mutex<Vec<String>> }
    impl SerialBackend for RecordingSerial {
        fn open_exclusive(&self, dev: &DevicePath, cfg: &SerialConfig) -> Result<Box<dyn SerialHandle>, OpenError> {
            self.attempts.lock().unwrap().push(dev.0.clone());
            self.raw.open_exclusive(dev, cfg)
        }
    }
    #[test]
    fn all_open_attempts_stay_on_physical_com5_rpc_and_private_endpoint() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("profiles")).unwrap();
        std::fs::write(root.path().join("profiles/target.yaml"), "profiles:\n  p:\n    platform: passthrough\ntargets:\n  - {com: COM5, profile: p, device_by_id: COM5}\n").unwrap();
        let mut p = base(root.path());
        let raw = FakeSerialBackend::new();
        let five = raw.add_device(r"\\.\COM5");
        let six = raw.add_device(r"\\.\COM6");
        let seven = raw.add_device(r"\\.\COM7");
        let recording = Arc::new(RecordingSerial { raw, attempts: Mutex::new(Vec::new()) });
        p.serial = recording.clone();
        p.devices = Box::new(|_| {
            let devices = ["COM5", "COM6", "COM7"].map(|n| (n.to_string(), DeviceInfo::new(n, format!(r"\\.\{n}")))).to_vec();
            Box::new(FakeDeviceSource::new(devices).0)
        });
        let (mut read, pipe) = sw_pal::share_pipe::test_pipe().unwrap();
        let argv = args(root.path(), pipe);
        let (manager_tx, manager_rx) = std::sync::mpsc::channel();
        let daemon = std::thread::spawn(move || run_with_hooks(argv, p, DaemonHooks {
            on_manager: Some(Box::new(move |manager| { manager_tx.send(manager).unwrap(); })), ..Default::default()
        }));
        let mut report = String::new();
        read.read_to_string(&mut report).unwrap();
        let value = pyjson::loads(&report).unwrap();
        assert_eq!(value["generation"], "0123456789abcdef0123456789abcdef");
        let endpoint = value["endpoint"].as_str().unwrap().to_string();
        let manager = manager_rx.recv().unwrap();
        // 模擬掃描表殘留或後續 RPC 路徑帶入外埠：此處故意繞過 ShareSource，獨立驗真正的 open 守衛。
        let snapshot = ["COM5", "COM8"].map(|n| (n.to_string(), DeviceInfo::new(n, format!(r"\\.\{n}"))));
        let checked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            assert!(endpoint.starts_with("tcp://127.0.0.1:"));
            assert!(!endpoint.ends_with(":0"));
            assert!(std::net::TcpListener::bind(endpoint.strip_prefix("tcp://").unwrap()).is_err());
            assert_eq!(call(&endpoint, "health.ping", "{}")["ok"], true);
            // 端點先於開機接板就緒；接板還在途時改綁會回 SESSION_RECOVERING。
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                let state = call(&endpoint, "session.get_state", r#"{"selector":"COM5"}"#);
                if state["session"]["state"] == "ATTACHED" { break; }
                assert!(std::time::Instant::now() < deadline, "開機接板未完成：{state:?}");
                std::thread::sleep(Duration::from_millis(1));
            }
            let bound = call(&endpoint, "session.bind", r#"{"selector":"COM5","device_by_id":"COM8"}"#);
            assert_eq!(bound["ok"], true, "改綁確實進入手動開埠路徑：{bound:?}");
            for method in ["session.attach", "session.recover"] {
                manager.update_devices(&snapshot);
                let response = call(&endpoint, method, r#"{"selector":"COM5","force":true}"#);
                assert_eq!(response["ok"], true, "既有非同步 attach／recover 回覆：{method} {response:?}");
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                loop {
                    let state = call(&endpoint, "session.get_state", r#"{"selector":"COM5"}"#);
                    if state["session"]["state"] == "DETACHED" {
                        assert_eq!(state["session"]["last_error"], "ATTACH_FAILED:OSError", "已抵達開埠，不能只回 DEVICE_NOT_FOUND：{state:?}");
                        break;
                    }
                    assert!(std::time::Instant::now() < deadline, "等待拒絕：{state:?}");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            let released = call(&endpoint, "device.release", r#"{"selector":"COM5"}"#);
            assert_eq!(released["ok"], true, "{released:?}");
            manager.update_devices(&snapshot);
            let response = call(&endpoint, "device.attach", r#"{"selector":"COM5","force":true}"#);
            assert_eq!(response["ok"], true, "既有非同步 device.attach 回覆：{response:?}");
            assert_eq!(response["session"]["last_error"], "ATTACH_FAILED:OSError", "{response:?}");
            assert!(recording.attempts.lock().unwrap().iter().all(|p| sw_pal::share_device::ShareDevice::new(
                "COM5", FakeRegistry::new(vec![("usb", "COM5")], &[]), vec![], vec![]).unwrap().matches(p)));
            assert!(five.open_attempts() > 0, "合法目標確實到達底層 backend");
            assert_eq!(six.open_attempts(), 0);
            assert_eq!(seven.open_attempts(), 0);
            assert!(!root.path().join("config/config.yaml").exists(), "分享端點不能寫回一般 config");
        }));
        let _ = call(&endpoint, "daemon.stop", "{}");
        assert_eq!(daemon.join().unwrap(), 0);
        if let Err(panic) = checked { std::panic::resume_unwind(panic); }
    }
}

#[test]
fn no_share_argument_help_after_terminator_preserves_stdout() {
    let root = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| std::process::Command::new(env!("CARGO_BIN_EXE_serialwrapd"))
        .env_clear().env("HOME", root.path()).env("USERPROFILE", root.path())
        .args(args).output().unwrap();
    let baseline = run(&["--help"]);
    assert!(baseline.status.success());
    assert!(!baseline.stdout.is_empty());
    for args in [vec!["--help", "--", "--share-device"], vec!["--help", "--share-device", "COM5"]] {
        let got = run(&args);
        assert_eq!(got.status.code(), baseline.status.code());
        assert_eq!(got.stdout, baseline.stdout);
        assert_eq!(got.stderr, baseline.stderr);
    }
}

#[test]
fn pick_com_cancel_opens_nothing_help_before_share_preserves_invalid_environment() {
    let root = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| std::process::Command::new(env!("CARGO_BIN_EXE_serialwrapd"))
        .env_clear().env("HOME", root.path()).env("USERPROFILE", root.path())
        .env("SERIALWRAP_TCP_PORT", "bad").args(args).output().unwrap();
    let baseline = run(&["--help"]);
    assert_eq!(baseline.status.code(), Some(1));
    assert!(baseline.stdout.is_empty());
    assert!(!baseline.stderr.is_empty());
    for args in [vec!["--help", "--share-device", "COM5"], vec!["-h", "--share-device=COM5"],
        vec!["--he", "--share-device", "COM5"], vec!["--help", "--", "--share-device"]] {
        let got = run(&args);
        assert_eq!(got.status.code(), baseline.status.code(), "argv={args:?}");
        assert_eq!(got.stdout, baseline.stdout, "argv={args:?}");
        assert_eq!(got.stderr, baseline.stderr, "argv={args:?}");
    }
}
