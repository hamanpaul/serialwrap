//! issue 182：L1～L9 的 catalog／RPC 回歸；僅使用記憶體 UART，事件等待的安全網為 30 秒。
#![cfg(feature = "test-fakes")]
mod support;
use std::sync::{Arc, Mutex};
use support::*;
use sw_core::profile_catalog::{ProfileCandidate, ProfileRef, ProfileSource, ReloadError};
use sw_proto::config_types::{load_profiles, ProfileFs};
use sw_proto::pycompat::PyOsError;
use sw_proto::pyjson::{PyDict, PyValue};
use sw_proto::pypath::PathFlavor;

struct TextFs(String);
impl ProfileFs for TextFs {
    fn flavor(&self) -> PathFlavor {
        PathFlavor::Posix
    }
    fn is_dir(&self, _: &str) -> bool {
        true
    }
    fn list_dir(&self, _: &str) -> Result<Vec<String>, PyOsError> {
        Ok(vec!["test.yaml".into()])
    }
    fn read_bytes(&self, _: &str) -> Result<Vec<u8>, PyOsError> {
        Ok(self.0.as_bytes().to_vec())
    }
    fn expanduser(&self, p: &str) -> String {
        p.into()
    }
}
struct Source(Mutex<String>);
impl ProfileSource for Source {
    fn read(&self) -> Result<ProfileCandidate, ReloadError> {
        let text = self.0.lock().unwrap().clone();
        let load = load_profiles("/profiles", &TextFs(text.clone()))
            .map_err(|e| ReloadError::invalid("/profiles/test.yaml", e.to_string()))?;
        Ok(ProfileCandidate {
            load,
            refs: vec![ProfileRef {
                path: "/profiles/test.yaml".into(),
                mtime_ns: 42,
                digest: sw_proto::digest::sha256_hex(text.as_bytes()),
            }],
        })
    }
}
fn target_line(com: &str, by_id: &str) -> String {
    format!("  - {{com: {com}, profile: t, device_by_id: {by_id}}}\n")
}
fn yaml(timeout: u32, extra: &str) -> String {
    format!("profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    ready_probe: 'echo __READY__${{nonce}}'\n    timeout_s: {timeout}\ntargets:\n{}{}{}", target_line("COM0", BY_ID_A), target_line("COM1", BY_ID_B), extra)
}
fn rig() -> (ServiceRig, Arc<Source>) {
    let rig = ServiceRig::two_shells();
    let source = Arc::new(Source(Mutex::new(yaml(10, ""))));
    rig.mgr
        .set_profile_source(source.clone(), source.read().unwrap());
    (rig, source)
}
fn reload(r: &ServiceRig) -> PyDict {
    r.call("daemon.reload", "{}")
}
fn generation(r: &ServiceRig) -> PyValue {
    r.call("health.status", "{}")
        .get("profile_generation")
        .expect("L7 世代必須可見")
        .clone()
}
fn assert_ok(r: &PyDict) {
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}");
}

#[test]
fn l1_invalid_yaml_preserves_catalog_and_names_file() {
    let (r, s) = rig();
    let before = generation(&r);
    *s.0.lock().unwrap() = "profiles: [".into();
    let reply = reload(&r);
    assert_eq!(reply.get("ok"), Some(&PyValue::Bool(false)));
    assert!(format!("{reply:?}").contains("/profiles/test.yaml"));
    assert_eq!(generation(&r), before);
}
#[test]
fn l2_reload_preserves_two_ready_generations_and_uart_bytes() {
    let (r, s) = rig();
    let before = r.call("session.list", "{}");
    let tx: Vec<_> = r.devices.values().map(|d| d.tx_since(0)).collect();
    *s.0.lock().unwrap() = yaml(19, "");
    assert_ok(&reload(&r));
    assert_eq!(r.call("session.list", "{}"), before);
    assert_eq!(
        r.devices
            .values()
            .map(|d| d.tx_since(0))
            .collect::<Vec<_>>(),
        tx
    );
}
#[test]
fn l3_catalog_snapshot_remains_immutable_across_reload() {
    let (r, s) = rig();
    let old = r.mgr.profile_catalog();
    *s.0.lock().unwrap() = yaml(19, "");
    assert_ok(&reload(&r));
    assert_eq!(old.load.templates[0].timeout_s, 10.0);
    assert_eq!(r.mgr.profile_catalog().load.templates[0].timeout_s, 19.0);
    assert!(old.generation < r.mgr.profile_catalog().generation);
}
#[test]
fn l4_yaml_target_updates_only_after_clear() {
    let (r, s) = rig();
    let before = r.mgr.profile_for_test("t:COM0").unwrap();
    let other = r.mgr.profile_for_test("t:COM1").unwrap();
    *s.0.lock().unwrap() = yaml(19, "");
    assert_ok(&reload(&r));
    assert_eq!(r.mgr.profile_for_test("t:COM0").unwrap(), before);
    assert_ok(&r.call("session.clear", r#"{"selector":"COM0"}"#));
    assert!(r
        .mgr
        .wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    assert_eq!(
        r.mgr.profile_for_test("t:COM0").unwrap().template.timeout_s,
        19.0
    );
    assert_eq!(r.mgr.profile_for_test("t:COM1").unwrap(), other);
}
#[test]
fn l5_new_target_is_detached_without_open() {
    let (r, s) = rig();
    *s.0.lock().unwrap() = yaml(10, &target_line("COM2", BY_ID_C));
    assert_ok(&reload(&r));
    let row = r
        .mgr
        .list_sessions()
        .into_iter()
        .find(|s| s.get("com").and_then(PyValue::as_str) == Some("COM2"))
        .unwrap();
    assert_eq!(row.get("state").and_then(PyValue::as_str), Some("DETACHED"));
    assert!(r.mgr.profile_for_test("t:COM2").is_some());
}
#[test]
fn l6_changed_deleted_duplicate_and_claimed_owners_rollback() {
    let (r, s) = rig();
    let before = generation(&r);
    for bad in [
        yaml(10, "").replace(BY_ID_A, BY_ID_C),
        yaml(10, "").replace(&target_line("COM0", BY_ID_A), ""),
        yaml(10, &target_line("COM2", BY_ID_A)),
        yaml(10, &target_line("COM0", BY_ID_C)),
    ] {
        *s.0.lock().unwrap() = bad;
        let reply = reload(&r);
        assert_eq!(
            reply.get("error_code").and_then(PyValue::as_str),
            Some("PROFILE_RELOAD_CONFLICT"),
            "{reply:?}"
        );
        assert_eq!(generation(&r), before);
    }
}
#[test]
fn l7_initial_status_has_source_mtime_and_digest() {
    let (r, _) = rig();
    let reply = r.call("health.status", "{}");
    assert!(reply.get("profile_generation").is_some());
    assert!(reply.get("profile_loaded_at").is_some());
    let refs = format!("{:?}", reply.get("profile_refs"));
    assert!(refs.contains("test.yaml") && refs.contains("mtime_ns") && refs.contains("digest"));
}
#[test]
fn l8_concurrent_reload_never_regresses_generation() {
    let (r, _) = rig();
    let mgr = r.mgr.clone();
    let other = std::thread::spawn(move || mgr.reload_profiles());
    assert_ok(&reload(&r));
    assert_ok(&other.join().unwrap());
    assert_eq!(r.mgr.profile_catalog().generation, 3);
}
#[test]
fn l9_reload_uses_profile_source_only() {
    let (r, s) = rig();
    *s.0.lock().unwrap() = yaml(23, "");
    assert_ok(&reload(&r));
    assert_eq!(r.mgr.profile_catalog().load.templates[0].timeout_s, 23.0);
}

#[test]
fn l3_reload_during_plain_open_discards_uncommitted_handle_and_retries() {
    let (r, s) = rig();
    let (entered, at_open) = crossbeam_channel::bounded(1);
    let (resume, resume_rx) = crossbeam_channel::bounded(1);
    r.mgr
        .set_open_bridge_post_take_hook_for_test(Box::new(move || {
            entered.send(()).unwrap();
            sw_pal::fakes::settle::stall_until_ready("L3 暫停開埠", &resume_rx);
            resume_rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("釋放開埠");
        }));
    assert_ok(&r.call("session.clear", r#"{"selector":"COM0"}"#));
    at_open
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("開埠已開始");
    *s.0.lock().unwrap() = yaml(29, "");
    assert_ok(&reload(&r));
    resume.send(()).unwrap();
    r.settle();
    assert!(r
        .mgr
        .wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    assert_eq!(
        r.mgr.profile_for_test("t:COM0").unwrap().template.timeout_s,
        29.0
    );
    assert_eq!(
        r.mgr.profile_for_test("t:COM1").unwrap().template.timeout_s,
        2.0
    );
}

/// L1：來源在讀取過程中消失或被改寫，不得以第一份讀到的資料交換。
#[test]
fn l1_disappearing_and_rewritten_file_rejects_entire_snapshot() {
    use std::cell::Cell;
    struct Changing {
        reads: Cell<usize>,
        disappear: bool,
    }
    impl ProfileFs for Changing {
        fn flavor(&self) -> PathFlavor {
            PathFlavor::Posix
        }
        fn is_dir(&self, _: &str) -> bool {
            true
        }
        fn list_dir(&self, _: &str) -> Result<Vec<String>, PyOsError> {
            Ok(vec!["test.yaml".into()])
        }
        fn expanduser(&self, p: &str) -> String {
            p.into()
        }
        fn read_bytes(&self, p: &str) -> Result<Vec<u8>, PyOsError> {
            let n = self.reads.get();
            self.reads.set(n + 1);
            if n > 0 && self.disappear {
                return Err(PyOsError {
                    errno: Some(2),
                    winerror: None,
                    strerror: Some("檔案已消失".into()),
                    filename: Some(p.into()),
                    plain: None,
                });
            }
            Ok(yaml(if n == 0 { 10 } else { 20 }, "").into_bytes())
        }
    }
    for disappear in [true, false] {
        let fs = Changing {
            reads: Cell::new(0),
            disappear,
        };
        let result = sw_core::profile_catalog::read_candidate("/profiles", &fs, &|_| Ok(42));
        let error = result.err().expect("不能接受不一致 snapshot");
        assert_eq!(error.file, "/profiles/test.yaml");
    }
}

#[test]
fn l5_session_limit_rejects_additions_atomically() {
    let (r, s) = rig();
    let before = generation(&r);
    *s.0.lock().unwrap() = format!(
        "defaults:\n  max_sessions: 2\n{}",
        yaml(10, &target_line("COM2", BY_ID_C))
    );
    let response = reload(&r);
    assert_eq!(
        response.get("error_code").and_then(PyValue::as_str),
        Some("PROFILE_RELOAD_CONFLICT")
    );
    assert_eq!(generation(&r), before);
    assert!(r.mgr.profile_for_test("t:COM2").is_none());
}

/// 保持完整 session 斷言：只在 reload 取樣窗口固定時間，避免 idle_for_ms 自行增加。
struct FreezeClock {
    native: Arc<dyn sw_pal::traits::Clock>,
    fixed: Mutex<Option<(u64, i64)>>,
}
impl sw_pal::traits::Clock for FreezeClock {
    fn mono_ns(&self) -> u64 {
        self.fixed
            .lock()
            .unwrap()
            .map(|t| t.0)
            .unwrap_or_else(|| self.native.mono_ns())
    }
    fn wall_unix_us(&self) -> i64 {
        self.fixed
            .lock()
            .unwrap()
            .map(|t| t.1)
            .unwrap_or_else(|| self.native.wall_unix_us())
    }
    fn local_utc_offset_s(&self) -> i32 {
        self.native.local_utc_offset_s()
    }
    fn sleep(&self, d: std::time::Duration) {
        self.native.sleep(d);
    }
}
/// L1／L2／L4／L7：真 daemon 組裝、原生 RPC、兩個記憶體 DUT、開著的 human console 與 capture。
#[test]
fn l2_daemon_reload_preserves_console_lease_capture_then_only_clear_applies() {
    // daemon 與 PAL 替身放在隔離子行程；父測試前景等待，原有 RPC／世代／lease／capture 斷言全部保留。
    if std::env::var("SW_PROFILE_RELOAD_CHILD").as_deref() != Ok("1") {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "l2_daemon_reload_preserves_console_lease_capture_then_only_clear_applies",
                "--nocapture",
            ])
            .env("SW_PROFILE_RELOAD_CHILD", "1")
            .status()
            .expect("啟動隔離 daemon 測試子行程");
        assert!(status.success(), "daemon 測試子行程失敗：{status:?}");
        return;
    }

    use std::time::Duration;
    use sw_pal::traits::DeviceInfo;
    let env = isolated_env();
    let devices = [(BY_ID_A, REAL_A), (BY_ID_B, REAL_B)]
        .into_iter()
        .map(|(id, path)| {
            (
                id.into(),
                DeviceInfo {
                    by_id: id.into(),
                    real_path: path.into(),
                    aliases: Vec::new(),
                },
            )
        })
        .collect();
    let (mut platform, handles) =
        in_process_platform_with_handles(&env.vars, devices, Fixture::ReadyShell);
    let console = Arc::new(sw_pal::fakes::console::FakeConsoleFactory::with_flash(
        sw_pal::ConsoleKind::Pty,
        false,
    ));
    // 共用夾具的換行回覆只觸發一次；本案需在 clear 後繼續扮演可回應的 shell。
    for device in &handles.devices {
        device.on_tx_match(".*", Box::new(|_| b"root@t:/# ".to_vec()));
    }
    platform.console = console.clone();
    platform.caps.flash_endpoint = false;
    let clock = Arc::new(FreezeClock {
        native: platform.clock.clone(),
        fixed: Mutex::new(None),
    });
    platform.clock = clock.clone();
    let file = env.profile_dir.join("inproc.yaml");
    let initial = std::fs::read_to_string(&file).unwrap()
        + &target_line("COM1", BY_ID_B)
        + &format!("defaults:\n  log_dir: '{}'\n", env.log_dir.display());
    std::fs::write(&file, &initial).unwrap();
    let (manager_tx, manager_rx) = crossbeam_channel::bounded(1);
    let (bound_tx, bound_rx) = crossbeam_channel::bounded(1);
    let hooks = DaemonHooks {
        on_manager: Some(Box::new(move |m| {
            let rx = m.ready_notifications_for_test();
            manager_tx.send((m, rx)).unwrap();
        })),
        trace: Some(Box::new(move |e| {
            if e == TraceEvent::EndpointWritten {
                bound_tx.send(()).unwrap();
            }
        })),
        ..Default::default()
    };
    let endpoint = env.socket.clone();
    let client = spawn_stop_guarded_client(endpoint.clone(), move || {
        let (manager, ready) = manager_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        bound_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let mut ready_sids = [
            ready.recv_timeout(Duration::from_secs(30)).unwrap(),
            ready.recv_timeout(Duration::from_secs(30)).unwrap(),
        ];
        ready_sids.sort();
        assert_eq!(ready_sids, ["t:COM0", "t:COM1"]);
        let attached = rpc_value(
            &endpoint,
            "session.console_attach",
            r#"{"selector":"COM1"}"#,
        );
        assert_eq!(attached["ok"], true, "{attached:?}");
        if let Some(vtty) = attached["vtty"].as_str() {
            console.set_held(Some([vtty.into()].into_iter().collect()));
        }
        let log = rpc_value(&endpoint, "session.log_start", r#"{"selector":"COM1"}"#);
        assert_eq!(log["ok"], true, "{log:?}");
        *clock.fixed.lock().unwrap() = Some((clock.native.mono_ns(), clock.native.wall_unix_us()));
        let before = rpc_value(&endpoint, "session.list", "{}")["sessions"].clone();
        let before_console = rpc_value(&endpoint, "session.console_list", r#"{"selector":"COM1"}"#)
            ["consoles"]
            .clone();
        let before_capture = rpc_value(&endpoint, "session.log_status", r#"{"selector":"COM1"}"#);
        let tx: Vec<_> = handles.devices.iter().map(|d| d.tx_since(0)).collect();
        std::fs::write(&file, initial.replace("timeout_s: 2.0", "timeout_s: 17.0")).unwrap();
        let result = rpc_value(&endpoint, "daemon.reload", "{}");
        assert_eq!(result["ok"], true, "{result:?}");
        assert_eq!(
            rpc_value(&endpoint, "session.list", "{}")["sessions"],
            before
        );
        assert_eq!(
            rpc_value(&endpoint, "session.console_list", r#"{"selector":"COM1"}"#)["consoles"],
            before_console
        );
        assert_eq!(
            rpc_value(&endpoint, "session.log_status", r#"{"selector":"COM1"}"#),
            before_capture
        );
        assert_eq!(
            handles
                .devices
                .iter()
                .map(|d| d.tx_since(0))
                .collect::<Vec<_>>(),
            tx
        );
        assert_eq!(
            manager
                .profile_for_test("t:COM0")
                .unwrap()
                .template
                .timeout_s,
            2.0
        );
        *clock.fixed.lock().unwrap() = None;
        let clear = rpc_value(&endpoint, "session.clear", r#"{"selector":"COM0"}"#);
        assert_eq!(clear["ok"], true);
        assert_eq!(
            ready
                .recv_timeout(Duration::from_secs(30))
                .unwrap_or_else(|e| panic!(
                    "clear 後未 READY：{e:?} {:?} profile={:?}",
                    manager.list_sessions(),
                    manager.profile_for_test("t:COM0")
                )),
            "t:COM0"
        );
        assert_eq!(
            manager
                .profile_for_test("t:COM0")
                .unwrap()
                .template
                .timeout_s,
            17.0
        );
        assert_eq!(
            manager
                .profile_for_test("t:COM1")
                .unwrap()
                .template
                .timeout_s,
            2.0
        );
        std::fs::write(&file, "profiles: [").unwrap();
        assert_eq!(rpc_value(&endpoint, "daemon.reload", "{}")["ok"], false);
        assert_eq!(manager.profile_catalog().generation, 2);
        rpc_once(&endpoint, STOP);
    });
    let code = run_with_hooks(vec!["serialwrapd".into()], platform, hooks);
    client.join().expect("reload daemon client");
    assert_eq!(code, 0);
}

#[test]
fn l4_same_name_pin_updates_revision_without_probe() {
    let r = ServiceRig::templates_only(&[(BY_ID_A, REAL_A)]);
    let dynamic = |timeout| {
        yaml(timeout, "")
            .split("targets:")
            .next()
            .unwrap()
            .replace("root@fake:~# ", "(?m)^root@t:.*# ")
            .replace("echo {nonce}", "echo __READY__${nonce}")
    };
    let s = Arc::new(Source(Mutex::new(dynamic(2))));
    r.mgr.set_profile_source(s.clone(), s.read().unwrap());
    assert_ok(&r.call("session.pin", r#"{"selector":"COM0","profile":"t"}"#));
    let before = r.mgr.profile_for_test("t:COM0").unwrap();
    *s.0.lock().unwrap() = dynamic(31);
    assert_ok(&reload(&r));
    assert_eq!(r.mgr.profile_for_test("t:COM0").unwrap(), before);
    assert_ok(&r.call("session.clear", r#"{"selector":"COM0"}"#));
    r.settle();
    assert_eq!(
        r.mgr.profile_for_test("t:COM0").unwrap().template.timeout_s,
        31.0
    );
    assert_eq!(
        r.session("COM0")
            .unwrap()
            .get("profile_source")
            .and_then(PyValue::as_str),
        Some("pin")
    );
    let before = generation(&r);
    *s.0.lock().unwrap() = "profiles:\n  other:\n    platform: passthrough\n".into();
    assert_eq!(
        reload(&r).get("error_code").and_then(PyValue::as_str),
        Some("PROFILE_RELOAD_CONFLICT")
    );
    assert_eq!(generation(&r), before);
}

#[test]
fn l4_yaml_target_alias_revision_is_deferred_until_clear() {
    let (r, s) = rig();
    let before = r.mgr.profile_for_test("t:COM0").unwrap();
    *s.0.lock().unwrap() = yaml(19, "").replace(
        &format!("device_by_id: {BY_ID_A}}}"),
        &format!("device_by_id: {BY_ID_A}, alias: reload-target}}"),
    );
    assert_ok(&reload(&r));
    assert_eq!(r.mgr.profile_for_test("t:COM0").unwrap(), before);
    assert_ok(&r.call("session.clear", r#"{"selector":"COM0"}"#));
    r.settle();
    assert_eq!(
        r.mgr.profile_for_test("t:COM0").unwrap().alias,
        "reload-target"
    );
}

#[test]
fn l3_reload_during_manual_device_attach_replies_after_retry() {
    let (r, s) = rig();
    assert_ok(&r.call("device.release", r#"{"selector":"COM0"}"#));
    let released = r.session("COM0").unwrap();
    assert_ok(&reload(&r));
    assert_eq!(r.session("COM0").unwrap(), released);
    let (entered, at_open) = crossbeam_channel::bounded(1);
    let (resume, resume_rx) = crossbeam_channel::bounded(1);
    r.mgr
        .set_open_bridge_post_take_hook_for_test(Box::new(move || {
            entered.send(()).unwrap();
            sw_pal::fakes::settle::stall_until_ready("L3 暫停手動 attach", &resume_rx);
            resume_rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .unwrap();
        }));
    let svc = r.svc.clone();
    let (done, result) = crossbeam_channel::bounded(1);
    let worker = std::thread::spawn(move || {
        done.send(svc.rpc("device.attach", &sw_proto::pydict! { "selector" => "COM0" }))
            .unwrap();
    });
    at_open
        .recv_timeout(std::time::Duration::from_secs(30))
        .unwrap();
    *s.0.lock().unwrap() = yaml(29, "");
    assert_ok(&reload(&r));
    resume.send(()).unwrap();
    r.settle();
    let reply = result
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("重試仍須回覆原本 attach 呼叫")
        .unwrap();
    worker.join().unwrap();
    assert_ok(&reply);
    assert_eq!(
        r.mgr.profile_for_test("t:COM0").unwrap().template.timeout_s,
        29.0
    );
}

#[test]
fn l6_two_new_targets_cannot_declare_aliases_of_the_same_unowned_device() {
    let serial = sw_pal::fakes::serial::FakeSerialBackend::new();
    let device = serial.add_device(REAL_A);
    let r = ServiceRig::build_with_env_serial_console_observers(
        RigSpec {
            yaml: "profiles: {}\n".into(),
            devices: Vec::new(),
            explicit_target_count: 0,
            allowlist: None,
            wait_ready: Vec::new(),
        },
        Arc::new(sw_pal::fakes::env::FakeEnv::default()),
        serial,
        Vec::new(),
    );
    let source = Arc::new(Source(Mutex::new("profiles: {}\n".into())));
    // 模擬啟動時尚無 profile 檔；裝置名稱可先由 watcher 得知，但不能開埠。
    let mut initial = source.read().unwrap();
    initial.load.templates.clear();
    initial.refs.clear();
    r.mgr.set_profile_source(source.clone(), initial);
    let alias = "/s/by-path/port-A";
    r.mgr.update_devices(&[(
        BY_ID_A.into(),
        sw_pal::traits::DeviceInfo {
            by_id: BY_ID_A.into(),
            real_path: REAL_A.into(),
            aliases: vec![alias.into()],
        },
    )]);
    r.settle();
    assert!(r.mgr.list_sessions().is_empty());
    let before = generation(&r);
    *source.0.lock().unwrap() = format!(
        "{}targets:\n{}{}",
        yaml(10, "").split("targets:").next().unwrap(),
        target_line("COM0", BY_ID_A),
        target_line("COM1", alias)
    );
    let response = reload(&r);
    assert_eq!(
        response.get("error_code").and_then(PyValue::as_str),
        Some("PROFILE_RELOAD_CONFLICT"),
        "{response:?}"
    );
    assert_eq!(generation(&r), before);
    assert!(r.mgr.list_sessions().is_empty());
    assert_eq!(device.open_count(), 0);
}
