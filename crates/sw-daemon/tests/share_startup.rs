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
    fn call(endpoint: &str, method: &str, params: &str) -> PyValue {
        let mut conn = std::net::TcpStream::connect(endpoint.strip_prefix("tcp://").unwrap()).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        writeln!(conn, "{{\"id\":1,\"method\":\"{method}\",\"params\":{params}}}").unwrap();
        let mut line = String::new();
        BufReader::new(conn).read_line(&mut line).unwrap();
        pyjson::loads(&line).unwrap()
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
        p.serial = raw;
        p.devices = Box::new(|_| {
            let devices = ["COM5", "COM6", "COM7"].map(|n| (n.to_string(), DeviceInfo::new(n, format!(r"\\.\{n}")))).to_vec();
            Box::new(FakeDeviceSource::new(devices).0)
        });
        let (mut read, pipe) = sw_pal::share_pipe::test_pipe().unwrap();
        let argv = args(root.path(), pipe);
        let daemon = std::thread::spawn(move || run_with_hooks(argv, p, DaemonHooks::default()));
        let mut report = String::new();
        read.read_to_string(&mut report).unwrap();
        let value = pyjson::loads(&report).unwrap();
        assert_eq!(value["generation"], "0123456789abcdef0123456789abcdef");
        let endpoint = value["endpoint"].as_str().unwrap().to_string();
        let checked = std::panic::catch_unwind(|| {
            assert!(endpoint.starts_with("tcp://127.0.0.1:"));
            assert!(!endpoint.ends_with(":0"));
            assert!(std::net::TcpListener::bind(endpoint.strip_prefix("tcp://").unwrap()).is_err());
            assert_eq!(call(&endpoint, "health.ping", "{}")["ok"], true);
            for method in ["session.bind", "session.attach", "device.attach", "session.recover"] {
                let _ = call(&endpoint, method, r#"{"selector":"COM5","device_by_id":"COM6","force":true}"#);
            }
            assert!(five.open_attempts() > 0, "合法目標確實到達底層 backend");
            assert_eq!(six.open_attempts(), 0);
            assert_eq!(seven.open_attempts(), 0);
            assert!(!root.path().join("config/config.yaml").exists(), "分享端點不能寫回一般 config");
        });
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
