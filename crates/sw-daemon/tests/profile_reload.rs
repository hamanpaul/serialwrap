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
                targets: Vec::new(),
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
/// 多個 profile 檔時，衝突只列出有關的檔（PR 449 審查）；看得出要改哪一個。
#[test]
fn l6_conflict_lists_only_the_files_that_declare_the_target() {
    struct Dir(Mutex<Vec<(&'static str, String)>>);
    impl ProfileFs for Dir {
        fn flavor(&self) -> PathFlavor { PathFlavor::Posix }
        fn is_dir(&self, _: &str) -> bool { true }
        fn list_dir(&self, _: &str) -> Result<Vec<String>, PyOsError> {
            Ok(self.0.lock().unwrap().iter().map(|(n, _)| n.to_string()).collect())
        }
        fn read_bytes(&self, p: &str) -> Result<Vec<u8>, PyOsError> {
            let files = self.0.lock().unwrap();
            let (_, text) = files.iter().find(|(n, _)| p == format!("/profiles/{n}")).expect("只讀列出的檔");
            Ok(text.clone().into_bytes())
        }
        fn expanduser(&self, p: &str) -> String { p.into() }
    }
    struct DirSource(Arc<Dir>);
    impl ProfileSource for DirSource {
        fn read(&self) -> Result<ProfileCandidate, ReloadError> {
            sw_core::profile_catalog::read_candidate("/profiles", &*self.0, &|_| Ok(42))
        }
    }
    let own = |com: &str, by_id: &str| yaml(10, "").split("targets:").next().unwrap().to_string() + "targets:\n" + &target_line(com, by_id);
    let base = || vec![("a.yaml", own("COM0", BY_ID_A)), ("b.yaml", own("COM1", BY_ID_B)), ("c.yaml", "targets: []\n".to_string())];
    let r = ServiceRig::two_shells();
    let dir = Arc::new(Dir(Mutex::new(base())));
    let initial = sw_core::profile_catalog::read_initial_candidate("/profiles", &*dir, &|_| Ok(42)).unwrap();
    r.mgr.set_profile_source(Arc::new(DirSource(dir.clone())), initial);
    let files_for = |files: Vec<(&'static str, String)>| {
        *dir.0.lock().unwrap() = files;
        let reply = reload(&r);
        assert_eq!(reply.get("error_code").and_then(PyValue::as_str), Some("PROFILE_RELOAD_CONFLICT"), "{reply:?}");
        let Some(PyValue::List(conflicts)) = reply.get("conflicts") else { panic!("{reply:?}") };
        let PyValue::Dict(first) = &conflicts[0] else { panic!("{reply:?}") };
        let Some(PyValue::List(files)) = first.get("files") else { panic!("{reply:?}") };
        files.iter().map(|f| f.as_str().unwrap().to_string()).collect::<Vec<_>>()
    };
    // c.yaml 重複宣告 COM1：列 b 與 c，不列無關的 a。
    let mut dup = base();
    dup[2].1 = own("COM1", BY_ID_C);
    assert_eq!(files_for(dup), ["/profiles/b.yaml", "/profiles/c.yaml"]);
    // b.yaml 不再宣告 COM1：列出原本宣告它的 b。
    let mut removed = base();
    removed[1].1 = "targets: []\n".to_string();
    assert_eq!(files_for(removed), ["/profiles/b.yaml"]);
    *dir.0.lock().unwrap() = base();
    assert_ok(&reload(&r));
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
    fn subscribe_changes(&self) -> sw_pal::clock::ClockChanges {
        self.native.subscribe_changes()
    }
}
/// L1／L2／L4／L7：真 daemon 組裝、原生 RPC、兩個記憶體 DUT、開著的 human console 與 capture。
#[test]
fn l2_daemon_reload_preserves_console_lease_capture_then_only_clear_applies() {
    // daemon 與 PAL 替身放在隔離子行程；父測試前景等待，原有 RPC／世代／lease／capture 斷言全部保留。
    if std::env::var("SW_PROFILE_RELOAD_CHILD").as_deref() != Ok("1") {
        // 子行程也是測試執行檔：輸出要收下來，否則它的「test result」會混進主輸出，CI 的執行核對會當成重複執行。
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "l2_daemon_reload_preserves_console_lease_capture_then_only_clear_applies",
                "--nocapture",
            ])
            .env("SW_PROFILE_RELOAD_CHILD", "1")
            .output()
            .expect("啟動隔離 daemon 測試子行程");
        assert!(output.status.success(), "daemon 測試子行程失敗：{:?}\n{}\n{}", output.status,
            String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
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
                    usb: None,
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
            usb: None,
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


/// V053-4b3c7eb-1，L3／L4：先 reload 再收回 RELEASED，不能先嘗試後端已拒絕的舊 UART。
#[test]
fn l4_manual_attach_uses_new_uart_before_first_open() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use sw_pal::traits::*;
    struct RejectOld {
        serial: Arc<sw_pal::fakes::serial::FakeSerialBackend>,
        reject: AtomicBool,
        attempts: Mutex<Vec<u32>>,
    }
    impl SerialBackend for RejectOld {
        fn open_exclusive(&self, dev: &DevicePath, cfg: &SerialConfig) -> Result<Box<dyn SerialHandle>, OpenError> {
            self.attempts.lock().unwrap().push(cfg.baud);
            if self.reject.load(Ordering::SeqCst) && cfg.baud != 57600 {
                return Err(OpenError::Other(PalError::plain(PalErrorKind::Io, "舊 UART 已不適用")));
            }
            self.serial.open_exclusive(dev, cfg)
        }
    }
    let serial = sw_pal::fakes::serial::FakeSerialBackend::new();
    let dev = serial.add_device(REAL_A);
    install_shell_replies(&dev);
    let backend = Arc::new(RejectOld { serial, reject: AtomicBool::new(false), attempts: Mutex::new(Vec::new()) });
    let initial = yaml(10, "").replace(&target_line("COM1", BY_ID_B), "");
    let r = ServiceRig::build_with_serial_backend(RigSpec {
        yaml: initial.clone(), devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1, allowlist: None, wait_ready: vec!["COM0".into()],
    }, Some(backend.clone()));
    let source = Arc::new(Source(Mutex::new(initial)));
    r.mgr.set_profile_source(source.clone(), source.read().unwrap());
    assert_ok(&r.call("device.release", r#"{"selector":"COM0"}"#));
    let released = r.session("COM0").unwrap();

    *source.0.lock().unwrap() = yaml(25, "").replace(&target_line("COM1", BY_ID_B), "")
        .replace("    timeout_s: 25", "    timeout_s: 25\n    uart: {baud: 57600}");
    backend.reject.store(true, Ordering::SeqCst);
    backend.attempts.lock().unwrap().clear();
    assert_ok(&reload(&r));
    assert_eq!(r.session("COM0").unwrap(), released);
    assert!(backend.attempts.lock().unwrap().is_empty());
    assert_ok(&r.call("device.attach", r#"{"selector":"COM0"}"#));
    r.settle();
    assert_eq!(*backend.attempts.lock().unwrap(), vec![57600]);
    assert_eq!(r.mgr.profile_for_test("t:COM0").unwrap().template.timeout_s, 25.0);
}

fn empty_rig() -> (ServiceRig, Arc<Source>) {
    let r = ServiceRig::build(RigSpec {
        yaml: "profiles: {}\n".into(), devices: Vec::new(), explicit_target_count: 0,
        allowlist: None, wait_ready: Vec::new(),
    });
    let source = Arc::new(Source(Mutex::new("profiles: {}\n".into())));
    let mut initial = source.read().unwrap();
    initial.load.templates.clear();
    r.mgr.set_profile_source(source.clone(), initial);
    (r, source)
}

/// V053-4b3c7eb-2，L6：預配與 reload 都在 ownership 鎖判定，預配保留到裝置繼續偵測。
#[test]
fn l6_reload_cannot_take_pending_dynamic_com() {
    let serial = sw_pal::fakes::serial::FakeSerialBackend::new();
    let dev = serial.add_device(REAL_A);
    install_shell_replies(&dev);
    let initial = yaml(10, "").split("targets:").next().unwrap().to_string();
    let r = ServiceRig::build_with_serial_backend(RigSpec {
        yaml: initial.clone(), devices: Vec::new(), explicit_target_count: 0,
        allowlist: None, wait_ready: Vec::new(),
    }, Some(serial));
    let source = Arc::new(Source(Mutex::new(initial)));
    let snapshot = vec![(BY_ID_A.into(), sw_pal::traits::DeviceInfo {
        usb: None,
        by_id: BY_ID_A.into(), real_path: REAL_A.into(), aliases: Vec::new(),
    })];
    *source.0.lock().unwrap() = yaml(10, "").split("targets:").next().unwrap().into();
    r.mgr.set_profile_source(source.clone(), source.read().unwrap());
    r.mgr.prepare_dynamic_rank_devices(&snapshot);
    assert_eq!(r.mgr.com_for_by_id(BY_ID_A).as_deref(), Some("COM0"));
    let before = generation(&r);
    *source.0.lock().unwrap() = yaml(10, "").replace(BY_ID_A, BY_ID_C);
    let reply = reload(&r);
    assert_eq!(reply.get("error_code").and_then(PyValue::as_str), Some("PROFILE_RELOAD_CONFLICT"), "{reply:?}");
    assert_eq!(generation(&r), before);
    assert!(r.mgr.list_sessions().is_empty());
    assert_eq!(r.mgr.com_for_by_id(BY_ID_A).as_deref(), Some("COM0"));
    r.mgr.update_devices(&snapshot);
    assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    r.settle();
    let rows = r.mgr.list_sessions();
    assert_eq!(rows.iter().filter(|s| s.get("com").and_then(PyValue::as_str) == Some("COM0")).count(), 1);
}

/// V053-4b3c7eb-3，L1：同一份具名序列設定走正式啟動快照與 reload 讀取器。
#[test]
fn l1_named_profile_sequence_roundtrips_startup_and_reload() {
    let text = "profiles: [{name: t, platform: passthrough}]\ntargets: [{com: COM0, profile: t, device_by_id: /fake/A}]\n";
    let fs = TextFs(text.into());
    let initial = sw_core::profile_catalog::read_initial_candidate("/profiles", &fs, &|_| Ok(42)).unwrap();
    let candidate = sw_core::profile_catalog::read_candidate("/profiles", &fs, &|_| Ok(42)).unwrap();
    assert_eq!(candidate.load.templates, initial.load.templates);
    assert_eq!(candidate.load.profiles, initial.load.profiles);
    assert_eq!(candidate.refs, initial.refs);
}

/// M1 取代 L5 在線新增：裝置已掃到時整批拒絕，不建立 presence 或開埠。
#[test]
fn l5_new_online_target_is_rejected_without_open() {
    let serial = sw_pal::fakes::serial::FakeSerialBackend::new();
    let dev = serial.add_device(REAL_A);
    install_shell_replies(&dev);
    let r = ServiceRig::build_with_serial_backend(RigSpec {
        yaml: "profiles: {}\n".into(), devices: Vec::new(), explicit_target_count: 0,
        allowlist: None, wait_ready: Vec::new(),
    }, Some(serial));
    let source = Arc::new(Source(Mutex::new("profiles: {}\n".into())));
    let mut initial = source.read().unwrap();
    initial.load.templates.clear();
    r.mgr.set_profile_source(source.clone(), initial);
    r.mgr.update_devices(&[(BY_ID_A.into(), sw_pal::traits::DeviceInfo {
        usb: None,
        by_id: BY_ID_A.into(), real_path: REAL_A.into(), aliases: Vec::new(),
    })]);
    r.settle();
    assert!(r.mgr.list_sessions().is_empty());
    *source.0.lock().unwrap() = yaml(10, "").replace(&target_line("COM1", BY_ID_B), "");
    let reply = reload(&r);
    assert_eq!(reply.get("error_code").and_then(PyValue::as_str), Some("PROFILE_RELOAD_CONFLICT"), "{reply:?}");
    r.settle();
    assert_eq!(dev.open_attempts(), 0);
    assert!(r.mgr.list_sessions().is_empty());
}

/// V053-4b3c7eb-5，L5／L6：首次 attach 前，session.list 與 alias.list 必須同時可見 YAML alias。
#[test]
fn l5_new_target_alias_is_registered_atomically() {
    let (r, source) = rig();
    let aliases_before = r.call("alias.list", "{}");
    *source.0.lock().unwrap() = yaml(10, &target_line("COM0", BY_ID_C).replace("}", ", alias: scope-c}"));
    assert_eq!(reload(&r).get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(r.call("alias.list", "{}"), aliases_before);
    *source.0.lock().unwrap() = yaml(10, &target_line("COM2", BY_ID_C).replace("}", ", alias: scope-c}"));
    assert_ok(&reload(&r));
    let rows = r.mgr.list_sessions();
    assert!(rows.iter().any(|s| s.get("alias").and_then(PyValue::as_str) == Some("scope-c")));
    let aliases = r.call("alias.list", "{}");
    let found = aliases.get("aliases").and_then(PyValue::as_array).unwrap().iter()
        .any(|v| matches!(v, PyValue::Dict(d) if d.get("alias").and_then(PyValue::as_str) == Some("scope-c")
            && d.get("effective") == Some(&PyValue::Bool(true))));
    assert!(found, "{aliases:?}");
}

/// V053-4b3c7eb-6，L7：告警仍只計 explicit target，但必須來自回應使用的目前 catalog。
#[test]
fn l7_status_warning_tracks_current_catalog_targets() {
    let (r, source) = empty_rig();
    assert!(format!("{:?}", r.call("health.status", "{}")).contains("no_profiles_loaded"));
    *source.0.lock().unwrap() = yaml(10, "").split("targets:").next().unwrap().into();
    assert_ok(&reload(&r));
    assert!(format!("{:?}", r.call("health.status", "{}")).contains("no_profiles_loaded"));
    *source.0.lock().unwrap() = yaml(10, "");
    assert_ok(&reload(&r));
    let status = r.call("health.status", "{}");
    assert!(!format!("{status:?}").contains("no_profiles_loaded"), "{status:?}");
    assert_eq!(status.get("profile_generation"), Some(&PyValue::from(3i64)));
}

/// V053-4b3c7eb-7，L4：clear 後仍為 fallback；延後 RX 的 self-test 建議使用新 catalog。
#[test]
fn l4_fallback_self_test_uses_new_templates_after_clear() {
    let serial = sw_pal::fakes::serial::FakeSerialBackend::new();
    let dev = serial.add_device(REAL_A);
    let initial = "profiles:\n  fallback:\n    platform: passthrough\n    prompt_regex: '$^'\n    login_regex: '$^'\n    password_regex: '$^'\n    ready_probe: ''\n";
    let clock = sw_pal::fakes::clock::FakeClock::new();
    let r = ServiceRig::build_with_env_serial_console_observers_and_clock(RigSpec {
        yaml: initial.into(), devices: Vec::new(),
        explicit_target_count: 0, allowlist: None, wait_ready: Vec::new(),
    }, Arc::new(sw_pal::fakes::env::FakeEnv::default()), serial, Vec::new(), clock.clone());
    r.mgr.update_devices(&[(BY_ID_A.into(), sw_pal::traits::DeviceInfo {
        usb: None,
        by_id: BY_ID_A.into(), real_path: REAL_A.into(), aliases: Vec::new(),
    })]);
    assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    r.settle();
    let source = Arc::new(Source(Mutex::new(initial.into())));
    r.mgr.set_profile_source(source.clone(), source.read().unwrap());
    *source.0.lock().unwrap() = format!("{initial}  board-v2:\n    platform: shell\n    prompt_regex: 'board-v2>'\n");
    assert_ok(&reload(&r));
    assert_ok(&r.call("session.clear", r#"{"selector":"COM0"}"#));
    assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    r.settle();
    assert_eq!(r.session("COM0").unwrap().get("state").and_then(PyValue::as_str), Some("ATTACHED"));
    assert_eq!(r.session("COM0").unwrap().get("profile_source").and_then(PyValue::as_str), Some("fallback"));
    dev.push_rx(b"\r\nboard-v2>");
    r.settle();
    let result = r.call("session.self_test", r#"{"selector":"COM0"}"#);
    assert_eq!(result.get("suggested_profile").and_then(PyValue::as_str), Some("board-v2"), "{result:?}");
}

/// V053-4b3c7eb-8，L8：第一個 reader 停在舊內容；第二個請求必須依序讀到新內容。
#[test]
fn l8_concurrent_reload_preserves_second_contents_and_digest() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    struct OrderedSource {
        reads: AtomicUsize,
        entered: crossbeam_channel::Sender<usize>,
        resume: crossbeam_channel::Receiver<()>,
    }
    impl ProfileSource for OrderedSource {
        fn read(&self) -> Result<ProfileCandidate, ReloadError> {
            let n = self.reads.fetch_add(1, Ordering::SeqCst);
            self.entered.send(n).unwrap();
            if n == 0 {
                self.resume.recv_timeout(Duration::from_secs(30)).unwrap();
            }
            Source(Mutex::new(yaml(if n == 0 { 21 } else { 37 }, ""))).read()
        }
    }
    let (r, original) = rig();
    let (entered, at_read) = crossbeam_channel::unbounded();
    let (resume, resume_rx) = crossbeam_channel::bounded(1);
    let source = Arc::new(OrderedSource { reads: AtomicUsize::new(0), entered, resume: resume_rx });
    r.mgr.set_profile_source(source, original.read().unwrap());
    let mgr = r.mgr.clone();
    let first = std::thread::spawn(move || mgr.reload_profiles());
    assert_eq!(at_read.recv_timeout(Duration::from_secs(30)).unwrap(), 0);
    let mgr = r.mgr.clone();
    let (started, requested) = crossbeam_channel::bounded(1);
    let second = std::thread::spawn(move || {
        started.send(()).unwrap();
        mgr.reload_profiles()
    });
    requested.recv_timeout(Duration::from_secs(30)).unwrap();
    // 等到第二個執行緒停在 queue 或 source；逾時只作失敗安全網。
    r.mgr.wait_reload_requests_for_test(2);
    let overtook = at_read.try_recv().ok();
    resume.send(()).unwrap();
    assert_ok(&first.join().unwrap());
    let second_read = overtook.unwrap_or_else(|| at_read.recv_timeout(Duration::from_secs(30)).unwrap());
    assert_ok(&second.join().unwrap());
    assert!(overtook.is_none(), "第二個 reader 不得越過第一個請求");
    assert_eq!(second_read, 1);
    let final_catalog = r.mgr.profile_catalog();
    assert_eq!(final_catalog.generation, 3);
    assert_eq!(final_catalog.load.templates[0].timeout_s, 37.0);
    assert_eq!(final_catalog.refs[0].digest, sw_proto::digest::sha256_hex(yaml(37, "").as_bytes()));
}

/// B-1／M2：世代重試保留手動 holder 預查，force=false 不進後端。
#[test]
fn m2_generation_retry_preserves_holder_precheck_and_force() {
    let (r, s) = rig();
    assert_ok(&r.call("device.release", r#"{"selector":"COM0"}"#));
    *s.0.lock().unwrap() = yaml(27, "");
    assert_ok(&reload(&r));
    r.excl.hold(REAL_A, vec![999]);
    let dev = &r.devices[REAL_A];
    let before = dev.open_attempts();
    let blocked = r.call("device.attach", r#"{"selector":"COM0","force":false}"#);
    assert_eq!(blocked.get("ok"), Some(&PyValue::Bool(false)), "{blocked:?}");
    assert_eq!(dev.open_attempts(), before, "已知 holder 時不得進入後端");
    assert_ok(&r.call("device.attach", r#"{"selector":"COM0","force":true}"#));
    r.settle();
    assert_eq!(dev.open_attempts(), before + 1);
}

fn assert_online_conflict(r: &ServiceRig, source: &Source, device: &str) {
    let before = generation(r);
    let sessions = r.call("session.list", "{}");
    *source.0.lock().unwrap() = yaml(19, "").replace(&target_line("COM1", BY_ID_B), "")
        .replace(BY_ID_A, device);
    let reply = reload(r);
    assert_eq!(reply.get("error_code").and_then(PyValue::as_str), Some("PROFILE_RELOAD_CONFLICT"), "{reply:?}");
    let reasons = format!("{:?}", reply.get("conflicts"));
    for hint in ["在線", "session pin", "session clear", "重啟"] {
        assert!(reasons.contains(hint), "缺少原因或做法 {hint}: {reply:?}");
    }
    assert_eq!(generation(r), before);
    assert_eq!(r.call("session.list", "{}"), sessions);
}

/// B-2／M1：A 已在線，依正式啟動的 rank → update → bootstrap 順序建立無 template 起點。
#[test]
fn m1_initial_online_device_rejects_new_target_with_guidance() {
    let (r, s) = empty_rig();
    let snapshot = vec![(BY_ID_A.into(), sw_pal::traits::DeviceInfo {
        usb: None,
        by_id: BY_ID_A.into(), real_path: REAL_A.into(), aliases: Vec::new(),
    })];
    r.mgr.prepare_dynamic_rank_devices(&snapshot);
    r.mgr.update_devices(&snapshot);
    r.mgr.bootstrap_attach();
    assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    r.settle();
    assert!(r.mgr.list_sessions().is_empty());
    assert_online_conflict(&r, &s, BY_ID_A);
}

/// B-3／M1：別名與實體路徑均代表在線裝置，不接受新 target。
#[test]
fn m1_online_alias_and_real_path_reject_new_target() {
    let (r, s) = empty_rig();
    let alias = "/s/by-path/board-a";
    r.mgr.update_devices(&[(BY_ID_A.into(), sw_pal::traits::DeviceInfo {
        usb: None,
        by_id: BY_ID_A.into(), real_path: REAL_A.into(), aliases: vec![alias.into()],
    })]);
    assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    r.settle();
    for name in [alias, REAL_A] {
        assert_online_conflict(&r, &s, name);
    }
}

/// B-5／M1：離線持久化 alias 也有 owner，失敗不得覆寫指派或半套用 template。
#[test]
fn m1_offline_alias_assignment_rejects_entire_reload() {
    let (r, s) = rig();
    assert_ok(&r.call("alias.assign", r#"{"by_id":"/offline/A","alias":"scope"}"#));
    let aliases = r.call("alias.list", "{}");
    let sessions = r.call("session.list", "{}");
    let before = generation(&r);
    *s.0.lock().unwrap() = yaml(29, &target_line("COM2", BY_ID_C).replace("}", ", alias: scope}"));
    let reply = reload(&r);
    assert_eq!(reply.get("error_code").and_then(PyValue::as_str), Some("PROFILE_RELOAD_CONFLICT"), "{reply:?}");
    assert!(format!("{reply:?}").contains("alias"));
    assert_eq!(r.call("alias.list", "{}"), aliases);
    assert_eq!(r.call("session.list", "{}"), sessions);
    assert_eq!(generation(&r), before);
    assert_eq!(r.mgr.profile_catalog().load.templates[0].timeout_s, 10.0);
}

/// B-6／M3：fallback 同名命中新世代 shell 時必須重物化，不能只推進世代。
#[test]
fn m3_same_name_fallback_hit_rematerializes_source_and_contents() {
    let serial = sw_pal::fakes::serial::FakeSerialBackend::new();
    let dev = serial.add_device(REAL_A);
    let initial = "profiles:\n  board:\n    platform: passthrough\n    prompt_regex: '$^'\n    login_regex: '$^'\n    password_regex: '$^'\n    ready_probe: ''\n";
    let r = ServiceRig::build_with_serial_backend(RigSpec {
        yaml: initial.into(), devices: Vec::new(), explicit_target_count: 0,
        allowlist: None, wait_ready: Vec::new(),
    }, Some(serial));
    r.mgr.update_devices(&[(BY_ID_A.into(), sw_pal::traits::DeviceInfo {
        usb: None,
        by_id: BY_ID_A.into(), real_path: REAL_A.into(), aliases: Vec::new(),
    })]);
    assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    r.settle();
    assert_eq!(r.session("COM0").unwrap().get("profile_source").and_then(PyValue::as_str), Some("fallback"));
    let source = Arc::new(Source(Mutex::new(initial.into())));
    r.mgr.set_profile_source(source.clone(), source.read().unwrap());
    *source.0.lock().unwrap() = "profiles:\n  board:\n    platform: shell\n    prompt_regex: 'root@t:.*# '\n    ready_probe: 'echo __READY__${nonce}'\n    timeout_s: 31\n".into();
    assert_ok(&reload(&r));
    // 初次偵測的換行不可提前消耗下一次偵測的一次性回覆。
    dev.take_tx();
    install_shell_replies(&dev);
    // 偵測與後續登入各自會送換行，DUT 都須回 prompt。
    dev.on_tx_match(r"^$", Box::new(|_| b"root@t:/# ".to_vec()));
    assert_ok(&r.call("session.clear", r#"{"selector":"COM0"}"#));
    assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    r.settle();
    let row = r.session("COM0").unwrap();
    assert_eq!(row.get("profile_source").and_then(PyValue::as_str), Some("detected"), "{row:?}");
    r.wait_state("COM0", "READY");
    assert_eq!(r.session("COM0").unwrap().get("state").and_then(PyValue::as_str), Some("READY"), "shell 必須執行登入與 ready probe");
    let profile = r.mgr.profile_for_test("board:COM0").unwrap();
    assert_eq!(profile.template.platform, "shell");
    assert_eq!(profile.template.timeout_s, 31.0);
}

/// M1：接受離線 target 後仍由既有熱插路徑接回，不需要 reload 傳 presence。
#[test]
fn m1_offline_target_attaches_only_on_later_hotplug() {
    let serial = sw_pal::fakes::serial::FakeSerialBackend::new();
    let dev = serial.add_device(REAL_A);
    install_shell_replies(&dev);
    let r = ServiceRig::build_with_serial_backend(RigSpec {
        yaml: "profiles: {}\n".into(), devices: Vec::new(), explicit_target_count: 0,
        allowlist: None, wait_ready: Vec::new(),
    }, Some(serial));
    let source = Arc::new(Source(Mutex::new("profiles: {}\n".into())));
    r.mgr.set_profile_source(source.clone(), source.read().unwrap());
    *source.0.lock().unwrap() = yaml(23, "").replace(&target_line("COM1", BY_ID_B), "");
    assert_ok(&reload(&r));
    r.settle();
    assert_eq!(r.session("COM0").unwrap().get("state").and_then(PyValue::as_str), Some("DETACHED"));
    assert_eq!(dev.open_attempts(), 0);
    assert!(dev.tx_since(0).is_empty());
    r.mgr.update_devices(&[(BY_ID_A.into(), sw_pal::traits::DeviceInfo {
        usb: None,
        by_id: BY_ID_A.into(), real_path: REAL_A.into(), aliases: Vec::new(),
    })]);
    assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    r.settle();
    assert_eq!(r.session("COM0").unwrap().get("state").and_then(PyValue::as_str), Some("READY"));
    assert_eq!(dev.open_count(), 1);
    assert_eq!(r.mgr.profile_for_test("t:COM0").unwrap().template.timeout_s, 23.0);
}

/// V053-c053581-1：assign 的舊快照不得在 reload 交換後覆寫 YAML owner；兩種順序都保留 owner。
#[test]
fn m1_concurrent_alias_assignment_and_reload_preserve_owner() {
    use std::time::Duration;
    let (r, source) = rig();
    *source.0.lock().unwrap() = yaml(10, &target_line("COM2", BY_ID_C).replace("}", ", alias: scope}"));
    let (paused_tx, paused_rx) = crossbeam_channel::bounded(1);
    let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
    r.mgr.set_alias_pre_commit_hook_for_test(Box::new(move || {
        paused_tx.send(()).unwrap();
        resume_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    }));
    let mgr = r.mgr.clone();
    let assign = std::thread::spawn(move || mgr.alias_assign("/offline/A", "scope", None).unwrap());
    paused_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    r.mgr.set_reload_alias_blocked_hook_for_test(Box::new(move || { entered_tx.send(()).unwrap(); }));
    let (done_tx, done_rx) = crossbeam_channel::bounded(1);
    let mgr = r.mgr.clone();
    let reload_worker = std::thread::spawn(move || { done_tx.send(mgr.reload_profiles()).unwrap(); });
    crossbeam_channel::select! {
        recv(entered_rx) -> event => event.expect("reload 實際取鎖得到 WouldBlock"),
        recv(done_rx) -> result => panic!("reload 未等待 assign：{result:?}"),
        default(Duration::from_secs(30)) => panic!("未收到取鎖阻擋事件"),
    }
    resume_tx.send(()).unwrap();
    assert_ok(&assign.join().unwrap());
    let result = done_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    reload_worker.join().unwrap();
    assert_eq!(result.get("error_code").and_then(PyValue::as_str), Some("PROFILE_RELOAD_CONFLICT"), "{result:?}");
    assert!(r.session("COM2").is_none());
    let aliases = r.call("alias.list", "{}");
    assert_eq!(alias_entry(&aliases, "scope").get("device_by_id").and_then(PyValue::as_str), Some("/offline/A"));

    // 相反順序：先建立 YAML target，assign 應保留 YAML 列並記錄衝突，不可改寫 owner。
    let (r, source) = rig();
    *source.0.lock().unwrap() = yaml(10, &target_line("COM2", BY_ID_C).replace("}", ", alias: scope}"));
    assert_ok(&reload(&r));
    assert_ok(&r.call("alias.assign", r#"{"by_id":"/offline/A","alias":"scope"}"#));
    let aliases = r.call("alias.list", "{}");
    let row = alias_entry(&aliases, "scope");
    assert_eq!(row.get("session_id").and_then(PyValue::as_str), Some("t:COM2"));
    assert_eq!(row.get("conflict"), Some(&PyValue::Bool(true)));
    assert!(format!("{:?}", persisted_alias(&r, "scope")).contains("/offline/A"));
    assert_eq!(r.mgr.profile_for_test("t:COM2").unwrap().alias, "scope");
}

fn alias_entry(reply: &PyDict, alias: &str) -> PyDict {
    reply.get("aliases").and_then(PyValue::as_array).unwrap().iter().find_map(|v| match v {
        PyValue::Dict(row) if row.get("alias").and_then(PyValue::as_str) == Some(alias) => Some(row.clone()),
        _ => None,
    }).unwrap_or_else(|| panic!("找不到 alias {alias}：{reply:?}"))
}

fn persisted_alias(r: &ServiceRig, alias: &str) -> PyValue {
    r.settle();
    let bytes = r.fs.bytes(STATE_PATH);
    sw_proto::pyjson::loads(std::str::from_utf8(&bytes).unwrap()).unwrap()["aliases"][alias].clone()
}

fn fallback_board() -> (ServiceRig, Arc<Source>, sw_pal::fakes::serial::FakeDevice) {
    let serial = sw_pal::fakes::serial::FakeSerialBackend::new();
    let dev = serial.add_device(REAL_A);
    let initial = "profiles:\n  board:\n    platform: passthrough\n    prompt_regex: '$^'\n    login_regex: '$^'\n    password_regex: '$^'\n    ready_probe: ''\n";
    let r = ServiceRig::build_with_serial_backend(RigSpec {
        yaml: initial.into(), devices: Vec::new(), explicit_target_count: 0,
        allowlist: None, wait_ready: Vec::new(),
    }, Some(serial));
    let source = Arc::new(Source(Mutex::new(initial.into())));
    r.mgr.set_profile_source(source.clone(), source.read().unwrap());
    (r, source, dev)
}

fn attach_fallback(r: &ServiceRig) {
    r.mgr.update_devices(&[(BY_ID_A.into(), sw_pal::traits::DeviceInfo {
        usb: None,
        by_id: BY_ID_A.into(), real_path: REAL_A.into(), aliases: Vec::new(),
    })]);
    assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    r.settle();
    assert_eq!(r.session("COM0").unwrap().get("profile_source").and_then(PyValue::as_str), Some("fallback"));
}

fn detected_board_yaml(baud: u32) -> String {
    format!("profiles:\n  board:\n    platform: shell\n    prompt_regex: 'root@t:.*# '\n    ready_probe: 'echo __READY__${{nonce}}'\n    timeout_s: 31\n    uart: {{baud: {baud}}}\n")
}

/// V053-c053581-2：同名命中不可奪走離線裝置的 alias，也不可重算仍有效的自動名稱。
#[test]
fn m3_same_name_hit_preserves_offline_owner_and_automatic_alias() {
    let (r, source, dev) = fallback_board();
    assert_ok(&r.call("alias.assign", r#"{"by_id":"/offline/B","alias":"board+1"}"#));
    attach_fallback(&r);
    assert_eq!(r.mgr.profile_for_test("board:COM0").unwrap().alias, "board+2");
    // 初次建立 session 已留下避讓診斷；以完成初次配置後的完整列為重物化基準。
    // 用另一筆獨立指派走同步落盤，讓初配的診斷列也成為 state.json 基準。
    assert_ok(&r.call("alias.assign", r#"{"by_id":"/offline/C","alias":"setup-c"}"#));
    let before = alias_entry(&r.call("alias.list", "{}"), "board+1");
    let persisted_before = persisted_alias(&r, "board+1");
    *source.0.lock().unwrap() = detected_board_yaml(57600);
    assert_ok(&reload(&r));
    dev.take_tx();
    install_shell_replies(&dev);
    dev.on_tx_match(r"^$", Box::new(|_| b"root@t:/# ".to_vec()));
    assert_ok(&r.call("session.clear", r#"{"selector":"COM0"}"#));
    assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    r.wait_state("COM0", "READY");
    assert_eq!(alias_entry(&r.call("alias.list", "{}"), "board+1"), before);
    assert_eq!(persisted_alias(&r, "board+1"), persisted_before);
    assert_eq!(r.mgr.profile_for_test("board:COM0").unwrap().alias, "board+2");
}

/// M9／L3：manager 尚未重物化時世代改變，須以新設定重試；命中與未命中皆無暫定狀態。
#[test]
fn m9_reload_before_rematerialize_retries_fallback_with_latest_uart() {
    for hit in [true, false] {
        let (r, source, dev) = fallback_board();
        attach_fallback(&r);
        *source.0.lock().unwrap() = detected_board_yaml(57600);
        assert_ok(&reload(&r));
        let mgr = r.mgr.clone();
        let hook = Box::new(move || {
            *source.0.lock().unwrap() = if hit { detected_board_yaml(38400) } else {
                detected_board_yaml(38400).replace("root@t:.*# ", "$^")
            };
            assert_ok(&mgr.reload_profiles());
        });
        r.mgr.set_rematerialize_after_set_profile_hook_for_test("board:COM0", hook);
        dev.take_tx();
        install_shell_replies(&dev);
        dev.on_tx_match(r"^$", Box::new(|_| b"root@t:/# ".to_vec()));
        assert_ok(&r.call("session.clear", r#"{"selector":"COM0"}"#));
        assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
        if hit { r.wait_state("COM0", "READY"); } else { r.settle(); }
        let profile = r.mgr.profile_for_test("board:COM0").unwrap();
        let expected_baud = if hit { 38400 } else { 115200 };
        assert_eq!(profile.template.uart.baud, sw_proto::pyjson::PyInt::Small(expected_baud));
        assert_eq!(dev.configs().last().unwrap().baud, expected_baud as u32);
        assert_eq!(r.session("COM0").unwrap().get("profile_source").and_then(PyValue::as_str), Some(if hit { "detected" } else { "fallback" }));
        if !hit { assert_eq!(profile.template.platform, "passthrough"); }
    }
}

/// M8：以既有 post_take 事件停在重物化後、bridge 提交前；所有測試都先驗證拒絕。
fn provisional_detection() -> (ServiceRig, Arc<Source>, sw_pal::fakes::serial::FakeDevice, crossbeam_channel::Sender<()>) {
    use std::time::Duration;
    let (r, source, dev) = fallback_board();
    attach_fallback(&r);
    *source.0.lock().unwrap() = detected_board_yaml(57600);
    assert_ok(&reload(&r));
    install_shell_replies(&dev);
    dev.on_tx_match(r"^$", Box::new(|_| b"root@t:/# ".to_vec()));
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
    r.mgr.set_open_bridge_post_take_hook_for_test(Box::new(move || {
        entered_tx.send(()).unwrap();
        sw_pal::fakes::settle::stall_until_ready("M8 暫定偵測窗口", &resume_rx);
        resume_rx.recv_timeout(Duration::from_secs(30)).expect("放行暫定偵測");
    }));
    assert_ok(&r.call("session.clear", r#"{"selector":"COM0"}"#));
    entered_rx.recv_timeout(Duration::from_secs(30)).expect("進入暫定偵測窗口");
    (r, source, dev, resume_tx)
}

fn assert_provisional_reload_conflict(r: &ServiceRig, source: &Source) {
    let before = r.mgr.profile_catalog();
    *source.0.lock().unwrap() = detected_board_yaml(38400);
    let reply = reload(r);
    assert_eq!(reply.get("error_code").and_then(PyValue::as_str), Some("PROFILE_RELOAD_CONFLICT"), "{reply:?}");
    let conflicts = reply.get("conflicts").and_then(PyValue::as_array).unwrap();
    assert!(conflicts.iter().any(|value| match value {
        PyValue::Dict(row) => row.get("session").and_then(PyValue::as_str) == Some("COM0")
            && row.get("reason").and_then(PyValue::as_str) == Some("正在重新偵測 profile，完成後再重讀"),
        _ => false,
    }), "{reply:?}");
    assert!(Arc::ptr_eq(&before, &r.mgr.profile_catalog()), "拒絕不得交換設定或世代");
}

#[test]
fn m8_provisional_detection_rejects_reload_until_bridge_commit() {
    let (r, source, dev, resume) = provisional_detection();
    assert_provisional_reload_conflict(&r, &source);
    // 同名 pin 可以寫入，但窗口內不能讓第二份設定進入 catalog。
    assert_ok(&r.call("session.pin", r#"{"selector":"COM0","profile":"board"}"#));
    resume.send(()).unwrap();
    assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    r.wait_state("COM0", "READY");
    assert_eq!(r.mgr.profile_for_test("board:COM0").unwrap().template.uart.baud, sw_proto::pyjson::PyInt::Small(57600));
    assert_eq!(dev.configs().last().unwrap().baud, 57600);
    assert_ok(&reload(&r));
    assert_eq!(r.mgr.profile_catalog().generation, 3);
    assert_eq!(r.mgr.profile_catalog().load.templates[0].uart.baud, sw_proto::pyjson::PyInt::Small(38400));
    assert_eq!(dev.configs().last().unwrap().baud, 57600, "重讀不改既有 bridge");
}

#[test]
fn m8_provisional_detection_failure_closes_window() {
    let (r, source, dev, resume) = provisional_detection();
    assert_provisional_reload_conflict(&r, &source);
    dev.fail_configure(sw_pal::traits::PalError::plain(sw_pal::traits::PalErrorKind::Io, "M8 設定失敗"));
    resume.send(()).unwrap();
    assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    r.settle();
    let row = r.session("COM0").unwrap();
    assert_eq!(row.get("state").and_then(PyValue::as_str), Some("DETACHED"), "{row:?}");
    assert!(format!("{row:?}").contains("ATTACH_FAILED"), "{row:?}");
    assert_ok(&reload(&r));
}

#[test]
fn m8_provisional_detection_cancellation_closes_window() {
    let (r, source, _, resume) = provisional_detection();
    assert_provisional_reload_conflict(&r, &source);
    r.mgr.update_devices(&[]);
    resume.send(()).unwrap();
    assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    r.settle();
    assert_eq!(r.session("COM0").unwrap().get("state").and_then(PyValue::as_str), Some("DETACHED"));
    assert_ok(&reload(&r));
}

#[test]
fn m8_provisional_detection_session_removal_closes_window() {
    let (r, source, _, resume) = provisional_detection();
    assert_provisional_reload_conflict(&r, &source);
    assert!(r.mgr.remove_session_for_test("board:COM0"));
    assert!(r.session("COM0").is_none());
    assert_ok(&reload(&r));
    resume.send(()).unwrap();
    assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    r.settle();
    assert_ok(&reload(&r));
}
