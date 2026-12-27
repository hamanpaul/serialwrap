//! issue 280／SC-40：P4 session 生命週期持有原生 TCP listener。
#![cfg(feature = "test-fakes")]
mod support;
use support::*;
use std::io::Read;
use std::net::TcpStream;
use std::time::Duration;
use sw_proto::pyjson::PyValue;

fn endpoint(r: &ServiceRig) -> String {
    let response = r.call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    response.get("endpoint").and_then(PyValue::as_str).unwrap().into()
}
fn greeting(address: &str) -> TcpStream {
    let mut stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let mut bytes = [0; 12];
    stream.read_exact(&mut bytes).unwrap();
    assert_eq!(bytes[0], 255);
    stream
}
#[test]
fn p4_clear_retains_listener_and_new_connections() {
    let r = ServiceRig::with_native_tcp_console();
    let before = endpoint(&r);
    let _old = greeting(&before);
    let (entered, at_open) = crossbeam_channel::bounded(1);
    let (resume, resume_rx) = crossbeam_channel::bounded(1);
    r.mgr.set_open_bridge_post_take_hook_for_test(Box::new(move || {
        entered.send(()).unwrap();
        sw_pal::fakes::settle::stall_until_ready("P4 暫停重新開埠", &resume_rx);
        resume_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    }));
    let cleared = r.call("session.clear", r#"{"selector":"COM0"}"#);
    assert_eq!(cleared.get("ok"), Some(&PyValue::Bool(true)), "{cleared:?}");
    at_open.recv_timeout(Duration::from_secs(30)).expect("P4 進入重新開埠空窗");
    let _during = greeting(&before);
    assert!(sw_pal::console_tcp::bind_loopback_console_at(before.rsplit(':').next().unwrap().parse().unwrap()).is_err(),
        "P4 重新開埠空窗仍由原 listener 持有 port");
    resume.send(()).unwrap();
    wait_until_within("clear 後 bridge 已採用", Duration::from_secs(30), || {
        r.clock.advance(Duration::from_millis(250));
        r.session("COM0").is_some_and(|s| s.get("bridge_generation") == Some(&PyValue::from(2)) && s.get("console_endpoint").and_then(PyValue::as_str).is_some())
    });
    assert_eq!(endpoint(&r), before, "P4 clear 不得更換 session port");
    let _new = greeting(&before);
    r.settle();
    let consoles = r.call("session.console_list", r#"{"selector":"COM0"}"#);
    assert_eq!(consoles.get("consoles").and_then(PyValue::as_array).unwrap().len(), 3,
        "P4 clear 後舊連線與新連線仍屬於同一個 session listener");
}

#[test]
fn p3_fallback_is_visible_once_and_p4_keeps_fallback() {
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = occupied.local_addr().unwrap().port();
    let r = ServiceRig::with_console_ports(port);
    let before = endpoint(&r);
    assert_ne!(before, format!("127.0.0.1:{port}"));
    let rows = r.mgr.list_sessions();
    assert_eq!(rows[0].get("console_port_fallback"), Some(&PyValue::Bool(true)));
    assert!(!rows[0].get("console_port_error").and_then(PyValue::as_str).unwrap().is_empty());
    assert_eq!(r.stderr_lines.lock().unwrap().iter().filter(|s| s.contains("設定的 port 沒綁到")).count(), 1);
    drop(occupied);
    let cleared = r.call("session.clear", r#"{"selector":"COM0"}"#);
    assert_eq!(cleared.get("ok"), Some(&PyValue::Bool(true)));
    wait_until_within("clear 後 bridge 已採用", Duration::from_secs(30), || {
        r.clock.advance(Duration::from_millis(250));
        r.session("COM0").is_some_and(|s| s.get("bridge_generation") == Some(&PyValue::from(2)) && s.get("console_endpoint").and_then(PyValue::as_str).is_some())
    });
    assert_eq!(endpoint(&r), before, "P4 退回隨機的 port 也不能改變");
    assert_eq!(r.stderr_lines.lock().unwrap().iter().filter(|s| s.contains("設定的 port 沒綁到")).count(), 1);
}
#[test]
fn p2_configured_port_and_p6_shutdown_releases_it() {
    let reserved = sw_pal::console_tcp::bind_loopback_console_at(0).unwrap();
    let port = reserved.endpoint().rsplit(':').next().unwrap().parse::<u16>().unwrap();
    assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_err(),
        "J33：挑埠後持續保留所有權，競爭者不可搶到");
    let r = ServiceRig::with_reserved_console_port(reserved);
    let address = endpoint(&r);
    assert_eq!(address, format!("127.0.0.1:{port}"));
    let client = greeting(&address);
    assert!(r.mgr.shutdown(Duration::from_secs(30)).iter().all(|(_, ok)| *ok));
    let restarted = sw_pal::console_tcp::bind_loopback_console_at(port).unwrap();
    assert_eq!(restarted.endpoint(), address);
    drop(client);
}

#[test]
fn p6_released_session_shutdown_releases_listener() {
    let r = ServiceRig::with_native_tcp_console();
    let address = endpoint(&r);
    let port = address.rsplit(':').next().unwrap().parse().unwrap();
    let released = r.call("device.release", r#"{"selector":"COM0"}"#);
    assert_eq!(released.get("ok"), Some(&PyValue::Bool(true)));
    assert!(sw_pal::console_tcp::bind_loopback_console_at(port).is_err(), "P4 RELEASED 仍保留 listener");
    assert!(r.mgr.shutdown(Duration::from_secs(30)).iter().all(|(_, ok)| *ok));
    let restarted = sw_pal::console_tcp::bind_loopback_console_at(port).unwrap();
    assert_eq!(restarted.endpoint(), address);
}

#[test]
fn p6_removed_session_releases_listener() {
    let r = ServiceRig::with_native_tcp_console();
    let address = endpoint(&r);
    let session = r.session("COM0").unwrap();
    let sid = session.get("session_id").and_then(PyValue::as_str).unwrap();
    let hub = r.mgr.console_hub_for_test("COM0").unwrap();
    assert!(r.mgr.remove_session_for_test(sid));
    wait_until_within("P6 session hub 結束", Duration::from_secs(30), || hub.status.exited.load(std::sync::atomic::Ordering::Acquire));
    let restarted = sw_pal::console_tcp::bind_loopback_console_at(address.rsplit(':').next().unwrap().parse().unwrap()).unwrap();
    assert_eq!(restarted.endpoint(), address);
}

#[test]
#[ignore = "cap:windows_native"]
#[allow(non_snake_case)]
fn cap_windows_native__p2_p3_p4_p6_console_ports() {
    assert_eq!(sw_pal::native().caps.path_flavor, sw_pal::PalPathFlavor::Windows);
    p2_configured_port_and_p6_shutdown_releases_it();
    p3_fallback_is_visible_once_and_p4_keeps_fallback();
    p4_clear_retains_listener_and_new_connections();
    p6_released_session_shutdown_releases_listener();
    p6_removed_session_releases_listener();
    p4_template_change_and_device_reattach_keep_port();
}

// 以既有 catalog API 直接提供記憶體 profile，不讀取操作者的任何設定。
struct Templates(String);
impl sw_proto::config_types::ProfileFs for Templates {
    fn flavor(&self) -> sw_proto::pypath::PathFlavor { sw_proto::pypath::PathFlavor::Posix }
    fn is_dir(&self, _: &str) -> bool { true }
    fn list_dir(&self, _: &str) -> Result<Vec<String>, sw_proto::pycompat::PyOsError> { Ok(vec!["console.yaml".into()]) }
    fn read_bytes(&self, _: &str) -> Result<Vec<u8>, sw_proto::pycompat::PyOsError> { Ok(self.0.as_bytes().to_vec()) }
    fn expanduser(&self, path: &str) -> String { path.into() }
}
struct TemplateSource(std::sync::Mutex<String>);
impl sw_core::profile_catalog::ProfileSource for TemplateSource {
    fn read(&self) -> Result<sw_core::profile_catalog::ProfileCandidate, sw_core::profile_catalog::ReloadError> {
        Ok(sw_core::profile_catalog::ProfileCandidate {
            load: sw_proto::config_types::load_profiles("/profiles", &Templates(self.0.lock().unwrap().clone())).unwrap(),
            refs: vec![],
        })
    }
}
#[test]
fn p4_template_change_and_device_reattach_keep_port() {
    use sw_core::profile_catalog::ProfileSource;
    let r = ServiceRig::with_native_tcp_console();
    let address = endpoint(&r);
    let client = greeting(&address);
    r.settle();
    let original_ids = console_ids(&r);
    assert_eq!(original_ids.len(), 1);
    let yaml = |profile| format!("profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\n  changed:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 3.0\ntargets:\n  - {{com: COM0, profile: {profile}, device_by_id: {BY_ID_A}}}\n");
    let source = std::sync::Arc::new(TemplateSource(std::sync::Mutex::new(yaml("t"))));
    r.mgr.set_profile_source(source.clone(), source.read().unwrap());
    *source.0.lock().unwrap() = yaml("changed");
    let reloaded = r.call("daemon.reload", "{}");
    assert_eq!(reloaded.get("ok"), Some(&PyValue::Bool(true)), "{reloaded:?}");
    assert_eq!(r.call("session.clear", r#"{"selector":"COM0"}"#).get("ok"), Some(&PyValue::Bool(true)));
    wait_until_within("P4 換 template 已採用", Duration::from_secs(30), || {
        r.clock.advance(Duration::from_millis(250));
        r.session("COM0").is_some_and(|s| s.get("profile").and_then(PyValue::as_str) == Some("changed") && s.get("console_endpoint").and_then(PyValue::as_str) == Some(address.as_str()) && matches!(s.get("state").and_then(PyValue::as_str), Some("READY" | "ATTACHED")))
    });
    assert_eq!(endpoint(&r), address);
    r.settle();
    assert_eq!(console_ids(&r), original_ids, "P4 換 template 與 clear 保留原連線");
    assert_eq!(r.call("device.release", r#"{"selector":"COM0"}"#).get("ok"), Some(&PyValue::Bool(true)));
    let attached = r.call("device.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attached.get("ok"), Some(&PyValue::Bool(true)), "{attached:?}");
    wait_until_within("P4 device attach 已完成", Duration::from_secs(30), || {
        r.clock.advance(Duration::from_millis(250));
        r.session("COM0").is_some_and(|s| matches!(s.get("state").and_then(PyValue::as_str), Some("READY" | "ATTACHED")))
    });
    assert_eq!(endpoint(&r), address, "P4 device attach 沿用同一埠");
    let _new = greeting(&address);
    drop(client);
}


/// P1／P4：異板改綁不能把舊裝置的固定埠與 client 帶往新板。
#[test]
fn p1_p4_rebind_different_device_retires_old_console() {
    use std::io::Write;
    let a = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let b = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let pa = a.local_addr().unwrap().port();
    let pb = b.local_addr().unwrap().port();
    drop((a, b));
    let r = ServiceRig::with_console_port_map(&[(BY_ID_A, pa), (BY_ID_B, pb)], false);
    let before = endpoint(&r);
    let mut old = greeting(&before);
    let result = r.call("session.bind", &format!(r#"{{"selector":"COM0","device_by_id":"{BY_ID_B}"}}"#));
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(true)), "{result:?}");
    r.mgr.update_devices(&[(BY_ID_A.into(), sw_pal::traits::DeviceInfo { by_id: BY_ID_A.into(), real_path: REAL_A.into(), aliases: vec![], usb: None }), (BY_ID_B.into(), sw_pal::traits::DeviceInfo { by_id: BY_ID_B.into(), real_path: REAL_B.into(), aliases: vec![], usb: None })]);
    wait_until_within("P4 新板 bridge 已採用", Duration::from_secs(30), || {
        r.clock.advance(Duration::from_millis(250));
        r.session("COM0").is_some_and(|s| s.get("device_by_id").and_then(PyValue::as_str) == Some(BY_ID_B)
            && matches!(s.get("state").and_then(PyValue::as_str), Some("ATTACHED" | "READY")))
    });
    assert_eq!(endpoint(&r), format!("127.0.0.1:{pb}"), "P1 port 跟隨實體裝置");
    assert!(TcpStream::connect(&before).is_err(), "P4 舊埠不得繼續接受新板連線");
    let _ = old.write_all(b"must_not_reach_new_board\r\n");
    let result = old.read_to_end(&mut Vec::new());
    assert!(result.is_ok() || result.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionReset), "P4 舊 client 必須結束：{result:?}");
    let _new = greeting(&format!("127.0.0.1:{pb}"));
}

/// P3：RELEASED 仍持有 fallback listener，診斷端點不能消失。
#[test]
fn p3_release_preserves_diagnostic_endpoint() {
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let r = ServiceRig::with_console_ports(occupied.local_addr().unwrap().port());
    let address = endpoint(&r);
    assert_eq!(r.call("device.release", r#"{"selector":"COM0"}"#).get("ok"), Some(&PyValue::Bool(true)));
    let rows = r.mgr.list_sessions();
    assert_eq!(rows[0].get("console_endpoint"), Some(&PyValue::Null), "保留既有 RELEASED 語意");
    assert_eq!(rows[0].get("console_port_endpoint").and_then(PyValue::as_str), Some(address.as_str()));
    let _client = greeting(&address);
}

/// P3：兩次 bind 都失敗也必須留下診斷；重試成功才清除。
#[test]
fn p3_both_binds_fail_remains_visible_then_recovers() {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let r = ServiceRig::with_console_port_map(&[(BY_ID_A, port)], true);
    let row = &r.mgr.list_sessions()[0];
    assert_eq!(row.get("console_port_configured"), Some(&PyValue::from(i64::from(port))));
    assert_eq!(row.get("console_port_fallback"), Some(&PyValue::Bool(true)));
    assert_eq!(row.get("console_port_endpoint"), Some(&PyValue::Null));
    let reason = row.get("console_port_error").and_then(PyValue::as_str).unwrap();
    assert!(reason.contains("隨機") && reason.contains("socket 資源不足"), "{reason}");
    assert_eq!(r.call("session.clear", r#"{"selector":"COM0"}"#).get("ok"), Some(&PyValue::Bool(true)));
    wait_until_within("P3 bind 恢復並更新診斷", Duration::from_secs(30), || {
        r.clock.advance(Duration::from_millis(250));
        r.mgr.list_sessions()[0].get("console_port_endpoint").and_then(PyValue::as_str).is_some()
    });
    assert_eq!(r.mgr.list_sessions()[0].get("console_port_fallback"), Some(&PyValue::Bool(false)));
}

/// P3：第一個登記快照之後 SID 改名，該列仍需保留原 listener 的告警。
#[test]
fn p3_snapshot_keeps_diagnostics_across_sid_change() {
    let occupied = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let r = ServiceRig::with_console_ports(occupied.local_addr().unwrap().port());
    r.mgr.update_devices(&[]);
    r.wait_state("COM0", "DETACHED");
    let mgr = r.mgr.clone();
    r.mgr.set_list_snapshot_hook_for_test(Box::new(move || {
        let mut template = sw_proto::config_types::load_profiles("/profiles", &Templates("profiles:\n  t:\n    platform: shell\n    prompt_regex: root\n".into())).unwrap().templates[0].clone();
        template.profile_name = "renamed".into();
        assert!(mgr.rematerialize_for_test("COM0", &template).is_some());
    }));
    let rows = r.mgr.list_sessions();
    assert_eq!(rows[0].get("session_id").and_then(PyValue::as_str), Some("t:COM0"));
    assert_eq!(rows[0].get("console_port_fallback"), Some(&PyValue::Bool(true)));
    assert_eq!(r.mgr.resolve("COM0").as_deref(), Some("renamed:COM0"));
}

/// P4：凍結鎖指定的原 node ID 不能因本功能改名而消失。
#[test]
fn p4_frozen_listener_case_keeps_original_name() {
    assert!(include_str!("windows_console_native.rs").contains("fn telnet_listener_ephemeral_per_bridge()"));
}

fn console_ids(r: &ServiceRig) -> Vec<String> {
    let response = r.call("session.console_list", r#"{"selector":"COM0"}"#);
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    response.get("consoles").and_then(PyValue::as_array).unwrap().iter()
        .map(|row| row["client_id"].as_str().unwrap().to_string()).collect()
}
fn scan_device(name: &str, path: &str, aliases: &[&str]) -> (String, sw_pal::traits::DeviceInfo) {
    (name.into(), sw_pal::traits::DeviceInfo { by_id: name.into(), real_path: path.into(),
        aliases: aliases.iter().map(|s| (*s).into()).collect(), usb: None })
}
fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// P7：新板尚無連線時清單為空，舊 socket 結束、埠立即可重用。
#[test]
fn p7_rebind_clears_clients_primary_and_releases_port() {
    let pa = free_port();
    let pb = free_port();
    let r = ServiceRig::with_console_port_map(&[(BY_ID_A, pa), (BY_ID_B, pb)], false);
    let mut old = greeting(&endpoint(&r));
    r.settle();
    let ids = console_ids(&r);
    assert_eq!(ids.len(), 1);
    let bound = r.call("session.bind", &format!(r#"{{"selector":"COM0","device_by_id":"{BY_ID_B}"}}"#));
    assert_eq!(bound.get("ok"), Some(&PyValue::Bool(true)), "{bound:?}");
    r.mgr.update_devices(&[scan_device(BY_ID_B, REAL_B, &[])]);
    r.wait_state("COM0", "READY");
    assert!(console_ids(&r).is_empty(), "P7 不得留下 A 的 client 或 primary");
    let result = old.read_to_end(&mut Vec::new());
    assert!(result.is_ok() || result.is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionReset));
    let _reused = sw_pal::console_tcp::bind_loopback_console_at(pa).expect("P7 A port 立即釋放");
    let _new = greeting(&endpoint(&r));
    r.settle();
    let new_ids = console_ids(&r);
    assert_eq!(new_ids.len(), 1);
    assert!(!ids.contains(&new_ids[0]));
}

/// P8：COM 名與完整名稱雙向查設定；改名稱照 P7 重連，固定埠不變。
#[test]
fn p8_scanned_com_aliases_resolve_port_in_both_directions() {
    for (target, configured) in [("COM20", r"\\.\COM20"), (r"\\.\COM20", "COM20")] {
        let port = free_port();
        let r = ServiceRig::with_console_port_devices(&[(configured, port)], false, target,
            vec![scan_device("COM20", REAL_A, &[r"\\.\COM20"])]);
        assert_eq!(endpoint(&r), format!("127.0.0.1:{port}"), "P8 {target} 查 {configured}");
        let mut old = greeting(&endpoint(&r));
        r.settle();
        let old_ids = console_ids(&r);
        let params = sw_proto::pyjson::dumps(&PyValue::Dict(sw_proto::pydict! {
            "selector" => "COM0", "device_by_id" => configured
        }), &sw_proto::pyjson::RPC_WIRE);
        assert_eq!(r.call("session.bind", &params).get("ok"), Some(&PyValue::Bool(true)));
        r.wait_state("COM0", "READY");
        assert_eq!(endpoint(&r), format!("127.0.0.1:{port}"));
        assert!(console_ids(&r).is_empty());
        let ended = old.read_to_end(&mut Vec::new());
        assert!(ended.is_ok() || ended.is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionReset));
        let _new = greeting(&endpoint(&r));
        r.settle();
        assert!(console_ids(&r).iter().all(|id| !old_ids.contains(id)));
    }
}

/// P8：同名出現在不同板的掃描資料時，不採用設定並留下原因。
#[test]
fn p8_ambiguous_scanned_name_is_ignored_with_reason() {
    let port = free_port();
    let r = ServiceRig::with_console_port_devices(&[("shared", port)], false, BY_ID_A,
        vec![scan_device(BY_ID_A, REAL_A, &["shared"]), scan_device(BY_ID_B, REAL_B, &["shared"])]);
    assert_ne!(endpoint(&r), format!("127.0.0.1:{port}"));
    assert!(r.stderr_lines.lock().unwrap().iter().any(|line| line.contains("歧義") && line.contains("shared")), "P8 必須說明未採用原因");
}

/// P9：登記快照後改綁並連上 B，A 的列不得混入 B 的診斷。
#[test]
fn p9_list_snapshot_does_not_mix_device_diagnostics() {
    let pa = free_port();
    let pb = free_port();
    let r = ServiceRig::with_console_port_map(&[(BY_ID_A, pa), (BY_ID_B, pb)], false);
    let mgr = r.mgr.clone();
    let svc = r.svc.clone();
    r.mgr.set_list_snapshot_hook_for_test(Box::new(move || {
        let params = sw_proto::pydict! { "selector" => "COM0", "device_by_id" => BY_ID_B };
        assert_eq!(svc.rpc("session.bind", &params).unwrap().get("ok"), Some(&PyValue::Bool(true)));
        mgr.update_devices(&[scan_device(BY_ID_B, REAL_B, &[])]);
        wait_until_within("P9 B 已接上", Duration::from_secs(30), || {
            mgr.list_sessions().iter().any(|row| row.get("console_endpoint").and_then(PyValue::as_str) == Some(format!("127.0.0.1:{pb}").as_str()))
        });
    }));
    let rows = r.mgr.list_sessions();
    assert_eq!(rows[0].get("device_by_id").and_then(PyValue::as_str), Some(BY_ID_A));
    assert_ne!(rows[0].get("console_port_configured"), Some(&PyValue::from(i64::from(pb))));
    for key in ["console_endpoint", "console_port_endpoint"] {
        assert_ne!(rows[0].get(key).and_then(PyValue::as_str), Some(format!("127.0.0.1:{pb}").as_str()), "P9 {key}");
    }
}

struct PausedHub(std::sync::Arc<sw_core::human_console::hub::StallGate>);
impl Drop for PausedHub {
    fn drop(&mut self) {
        *self.0.released.lock().unwrap() = true;
        self.0.cond.notify_all();
    }
}
/// P9：hub 暫停、改綁在途時清單仍回覆所有列；不等 hub 放行。
#[test]
fn p9_list_does_not_wait_for_paused_hub_during_bind() {
    let r = ServiceRig::with_console_ports(free_port());
    r.mgr.update_devices(&[scan_device(BY_ID_A, REAL_A, &[]), scan_device(BY_ID_B, REAL_B, &[])]);
    r.wait_state("COM1", "READY");
    let hub = r.mgr.console_hub_for_test("COM0").unwrap();
    let gate = std::sync::Arc::new(sw_core::human_console::hub::StallGate::default());
    let paused = PausedHub(gate.clone());
    hub.cmd.send(sw_core::human_console::hub::HubCmd::TestStall(gate.clone())).unwrap();
    hub.waker.wake();
    wait_until_within("P9 hub 暫停", Duration::from_secs(30), || gate.entered.load(std::sync::atomic::Ordering::Acquire));
    let (started, at_bind) = crossbeam_channel::bounded(1);
    let sid = r.mgr.resolve("COM0").unwrap();
    r.mgr.set_executor_unwind_hook_for_test(&sid, Box::new(move || { started.send(()).unwrap(); }));
    let svc = r.svc.clone();
    let binding = std::thread::spawn(move || svc.rpc("session.bind", &sw_proto::pydict! { "selector" => "COM0", "device_by_id" => "offline" }));
    at_bind.recv_timeout(Duration::from_secs(30)).unwrap();
    r.settle();
    let clock = r.clock.clone();
    r.mgr.set_list_wait_for_test(Box::new(move |remaining| {
        clock.advance(remaining);
    }));
    // actor 已處理改綁的證據由 binding 世代／查詢等待交握提供。
    let mgr = r.mgr.clone();
    let (done, result) = crossbeam_channel::bounded(1);
    let query = std::thread::spawn(move || { done.send(mgr.list_sessions()).unwrap(); });
    let rows = result.recv_timeout(Duration::from_secs(3));
    drop(paused);
    binding.join().unwrap().expect("改綁 RPC 須成功");
    query.join().unwrap();
    let rows = rows.expect("P9 放行 hub 前清單必須在三秒內回覆");
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| row.get("com").and_then(PyValue::as_str) == Some("COM1")));
}

/// P11：舊 hub 已查 critical 後才改綁，B 開埠的首批 RX 不得送到 A socket。
#[test]
fn p11_new_reader_never_fans_out_to_old_hub() {
    let marker = b"BOARD_B_FIRST_RX_280\r\n";
    let (r, board_b) = ServiceRig::with_console_port_boot_rx(
        &[(BY_ID_A, free_port()), (BY_ID_B, free_port())], false, BY_ID_A,
        vec![scan_device(BY_ID_A, REAL_A, &[])], marker);
    let mut old = greeting(&endpoint(&r));
    r.settle();
    let hub = r.mgr.console_hub_for_test("COM0").unwrap();
    let gate = std::sync::Arc::new(sw_core::human_console::hub::StallGate::default());
    let paused = PausedHub(gate.clone());
    hub.cmd.send(sw_core::human_console::hub::HubCmd::TestBeforeRx(gate.clone())).unwrap();
    hub.waker.wake();
    wait_until_within("P11 critical 後暫停", Duration::from_secs(30),
        || gate.entered.load(std::sync::atomic::Ordering::Acquire));
    let bound = r.call("session.bind", &format!(r#"{{"selector":"COM0","device_by_id":"{BY_ID_B}"}}"#));
    assert_eq!(bound.get("ok"), Some(&PyValue::Bool(true)));
    r.mgr.update_devices(&[scan_device(BY_ID_B, REAL_B, &[])]);
    wait_until_within("P11 B 開埠即讀到首批 RX", Duration::from_secs(30),
        || board_b.rx_bytes_read() >= marker.len());
    r.settle(); // reader 已完成 fan-out 入列，不能只等 fake read 計數。
    drop(paused);
    r.wait_state("COM0", "READY");
    let mut bytes = Vec::new();
    let ended = old.read_to_end(&mut bytes);
    assert!(ended.is_ok() || ended.is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionReset));
    assert!(!bytes.windows(marker.len()).any(|v| v == marker), "P11 A 外流 B 資料：{bytes:?}");
    let current = r.mgr.console_hub_for_test("COM0").unwrap();
    assert!(!std::sync::Arc::ptr_eq(&hub, &current), "P11 必須換全新 hub");
    let mut new = greeting(&endpoint(&r));
    r.settle();
    // 新連線後再輸出同一字串，確認新 hub 的實際 RX 通道可達 B socket。
    board_b.push_rx(marker);
    let mut received = Vec::new();
    while !received.windows(marker.len()).any(|v| v == marker) {
        let mut buf = [0; 256];
        let n = new.read(&mut buf).unwrap();
        assert!(n > 0);
        received.extend_from_slice(&buf[..n]);
    }
}

/// P12：離線 B 無後續 attach，成功回覆本身就必須保證 A port 已釋放。
#[test]
fn p12_offline_bind_waits_until_old_listener_is_closed() {
    let port = free_port();
    let r = ServiceRig::with_console_ports(port);
    let _old = greeting(&endpoint(&r));
    r.settle();
    let hub = r.mgr.console_hub_for_test("COM0").unwrap();
    let gate = std::sync::Arc::new(sw_core::human_console::hub::StallGate::default());
    let paused = PausedHub(gate.clone());
    hub.cmd.send(sw_core::human_console::hub::HubCmd::TestStall(gate.clone())).unwrap();
    hub.waker.wake();
    wait_until_within("P12 hub 暫停", Duration::from_secs(30),
        || gate.entered.load(std::sync::atomic::Ordering::Acquire));
    let svc = r.svc.clone();
    let (done, result) = crossbeam_channel::bounded(1);
    let binding = std::thread::spawn(move || {
        done.send(svc.rpc("session.bind", &sw_proto::pydict! {
            "selector" => "COM0", "device_by_id" => BY_ID_B })).unwrap();
    });
    wait_until_within("P12 actor 已發布改綁", Duration::from_secs(30),
        || r.mgr.list_sessions()[0].get("device_by_id").and_then(PyValue::as_str) == Some(BY_ID_B));
    let replied_early = result.try_recv().ok();
    drop(paused);
    let response = replied_early.clone().unwrap_or_else(|| result.recv_timeout(Duration::from_secs(30)).unwrap()).unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)));
    binding.join().unwrap();
    let reused = sw_pal::console_tcp::bind_loopback_console_at(port);
    assert!(replied_early.is_none(), "P12 listener 尚未關閉就回覆");
    assert!(reused.is_ok(), "P12 成功回覆後立即綁 A port：{:?}", reused.err());
}

/// P12／P9：hub 超過兩秒未收尾，bind 警告一次並成功，清單仍即時回覆。
#[test]
fn p12_stalled_hub_times_out_without_blocking_list() {
    let r = ServiceRig::with_console_ports(free_port());
    let _old = greeting(&endpoint(&r));
    r.settle();
    let hub = r.mgr.console_hub_for_test("COM0").unwrap();
    let gate = std::sync::Arc::new(sw_core::human_console::hub::StallGate::default());
    let paused = PausedHub(gate.clone());
    hub.cmd.send(sw_core::human_console::hub::HubCmd::TestStall(gate.clone())).unwrap();
    hub.waker.wake();
    wait_until_within("P12 hub 暫停", Duration::from_secs(30),
        || gate.entered.load(std::sync::atomic::Ordering::Acquire));
    let svc = r.svc.clone();
    let start = std::time::Instant::now();
    let (done, result) = crossbeam_channel::bounded(1);
    let binding = std::thread::spawn(move || {
        done.send(svc.rpc("session.bind", &sw_proto::pydict! {
            "selector" => "COM0", "device_by_id" => BY_ID_B })).unwrap();
    });
    wait_until_within("P12 改綁等待中清單仍回應", Duration::from_secs(30),
        || r.mgr.list_sessions()[0].get("device_by_id").and_then(PyValue::as_str) == Some(BY_ID_B));
    let response = result.recv_timeout(Duration::from_secs(3)).expect("P12 不得無限等待 hub").unwrap();
    let elapsed = start.elapsed();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)));
    binding.join().unwrap();
    let warnings = r.stderr_lines.lock().unwrap().iter()
        .filter(|s| s.contains("console hub") && s.contains("2 秒")).count();
    drop(paused);
    assert_eq!(warnings, 1, "P12 逾時必須只記一次 WARNING");
    assert!(elapsed >= Duration::from_secs(2) && elapsed < Duration::from_secs(3), "{elapsed:?}");
    wait_until_within("P12 舊 hub 自行結束", Duration::from_secs(30),
        || hub.status.exited.load(std::sync::atomic::Ordering::Acquire));
}

/// P9／V053-86a1e6c-3：同板重試在登記快照後換版本，該列診斷留空。
#[test]
fn p9_retry_snapshot_does_not_mix_diagnostic_versions() {
    let port = free_port();
    let r = ServiceRig::with_console_port_map(&[(BY_ID_A, port)], true);
    let svc = r.svc.clone();
    let mgr = r.mgr.clone();
    r.mgr.set_list_snapshot_hook_for_test(Box::new(move || {
        assert_eq!(svc.rpc("session.clear", &sw_proto::pydict! { "selector" => "COM0" })
            .unwrap().get("ok"), Some(&PyValue::Bool(true)));
        wait_until_within("P9 同板 listener 重試完成", Duration::from_secs(30), || {
            mgr.list_sessions()[0].get("console_endpoint").and_then(PyValue::as_str)
                == Some(format!("127.0.0.1:{port}").as_str())
        });
    }));
    let rows = r.mgr.list_sessions();
    assert_eq!(rows[0].get("console_endpoint").and_then(PyValue::as_str), Some(format!("127.0.0.1:{port}").as_str()));
    for key in ["console_port_configured", "console_port_endpoint", "console_port_fallback", "console_port_error"] {
        assert!(rows[0].get(key).is_none_or(|v| *v == PyValue::Null), "P9 不同版診斷必須留空：{key}");
    }
}

fn pause_console_hub(r: &ServiceRig) -> (std::sync::Arc<sw_core::human_console::hub::HubHandle>, PausedHub) {
    let hub = r.mgr.console_hub_for_test("COM0").unwrap();
    let gate = std::sync::Arc::new(sw_core::human_console::hub::StallGate::default());
    hub.cmd.send(sw_core::human_console::hub::HubCmd::TestStall(gate.clone())).unwrap();
    hub.waker.wake();
    wait_until_within("舊 hub 已暫停", Duration::from_secs(30),
        || gate.entered.load(std::sync::atomic::Ordering::Acquire));
    (hub, PausedHub(gate))
}

/// V053-3ff146a-1：RPC 提早取樣 A，實際改綁 B→C 時必須等待 B。
#[test]
fn concurrent_bind_waits_for_actual_retired_hub() {
    let r = ServiceRig::with_console_port_map(&[(BY_ID_A, free_port()), (BY_ID_B, free_port())], false);
    let (entered, at_request) = crossbeam_channel::bounded(1);
    let (resume, resume_rx) = crossbeam_channel::bounded(1);
    r.mgr.set_bind_console_hooks_for_test(Some(Box::new(move || {
        entered.send(()).unwrap();
        sw_pal::fakes::settle::stall_until_ready("C 請求尚未送出", &resume_rx);
        resume_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    })), None);
    let svc = r.svc.clone();
    let (done, result) = crossbeam_channel::bounded(1);
    let first = std::thread::spawn(move || done.send(svc.rpc("session.bind", &sw_proto::pydict! {
        "selector" => "COM0", "device_by_id" => "offline-C" })).unwrap());
    at_request.recv_timeout(Duration::from_secs(30)).unwrap();
    assert_eq!(r.call("session.bind", &format!(r#"{{"selector":"COM0","device_by_id":"{BY_ID_B}"}}"#)).get("ok"), Some(&PyValue::Bool(true)));
    r.mgr.update_devices(&[scan_device(BY_ID_B, REAL_B, &[])]);
    r.wait_state("COM0", "READY");
    let address = endpoint(&r);
    let (hub, paused) = pause_console_hub(&r);
    let (waiting, at_wait) = crossbeam_channel::bounded(1);
    r.mgr.set_bind_console_hooks_for_test(None, Some(Box::new(move || waiting.send(()).unwrap())));
    resume.send(()).unwrap();
    at_wait.recv_timeout(Duration::from_secs(30)).unwrap();
    // 清單回來時，B 尚未關閉，C 的 bind 也必須仍在等待。
    assert_eq!(r.mgr.list_sessions()[0].get("device_by_id").and_then(PyValue::as_str), Some("offline-C"));
    assert!(!hub.status.exited.load(std::sync::atomic::Ordering::Acquire));
    let early = result.recv_timeout(Duration::from_millis(150)).ok();
    drop(paused);
    let response = early.clone().unwrap_or_else(|| result.recv_timeout(Duration::from_secs(30)).unwrap()).unwrap();
    first.join().unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)));
    assert!(early.is_none(), "不可用早已結束的 A 回條代替 B");
    let port = address.rsplit(':').next().unwrap().parse().unwrap();
    assert!(sw_pal::console_tcp::bind_loopback_console_at(port).is_ok());
}

/// V053-3ff146a-2：A→B→A 的新 listener 也要等最早的 A 釋放固定埠。
#[test]
fn concurrent_return_to_a_reuses_original_fixed_port() {
    let port = free_port();
    let r = ServiceRig::with_console_ports(port);
    let (_old, paused) = pause_console_hub(&r);
    let (entered, at_wait) = crossbeam_channel::bounded(1);
    let (resume, resume_rx) = crossbeam_channel::bounded(1);
    r.mgr.set_bind_console_hooks_for_test(None, Some(Box::new(move || {
        entered.send(()).unwrap();
        sw_pal::fakes::settle::stall_until_ready("A→B 等待舊 A", &resume_rx);
        resume_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    })));
    let svc = r.svc.clone();
    let first = std::thread::spawn(move || svc.rpc("session.bind", &sw_proto::pydict! {
        "selector" => "COM0", "device_by_id" => BY_ID_B }));
    at_wait.recv_timeout(Duration::from_secs(30)).unwrap();
    let response = r.call("session.bind", &format!(r#"{{"selector":"COM0","device_by_id":"{BY_ID_A}"}}"#));
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)));
    r.settle(); // 舊實作已完成隨機綁埠；修正後開埠工作停在舊 A 的關閉回條。
    drop(paused);
    resume.send(()).unwrap();
    assert_eq!(first.join().unwrap().unwrap().get("ok"), Some(&PyValue::Bool(true)));
    r.wait_state("COM0", "READY");
    assert_eq!(endpoint(&r), format!("127.0.0.1:{port}"), "舊 A 在原期限內釋放時必須保留固定埠");
}

/// V053-3ff146a-3：一次 mux 建立失敗不能永久失去 console 或殺掉 actor。
#[test]
fn replacement_hub_creation_failure_recovers_on_clear() {
    let port = free_port();
    let r = ServiceRig::with_console_port_map(&[(BY_ID_A, free_port()), (BY_ID_B, port)], false);
    r.console.as_ref().unwrap().fail_next_mux();
    assert_eq!(r.call("session.bind", &format!(r#"{{"selector":"COM0","device_by_id":"{BY_ID_B}"}}"#)).get("ok"), Some(&PyValue::Bool(true)));
    r.mgr.update_devices(&[scan_device(BY_ID_B, REAL_B, &[])]);
    r.wait_state("COM0", "READY");
    assert_eq!(r.call("session.clear", r#"{"selector":"COM0"}"#).get("ok"), Some(&PyValue::Bool(true)));
    r.wait_state("COM0", "READY");
    assert!(r.mgr.console_hub_for_test("COM0").is_some(), "資源恢復後 clear 必須重建缺少的 hub");
    assert_eq!(endpoint(&r), format!("127.0.0.1:{port}"));
    let _connected = greeting(&endpoint(&r));
}

/// V053-f9dad60-1：舊埠還沒釋放時，改由另一個 session 接手同一塊板，也要等到固定埠。
#[test]
fn another_session_taking_over_the_board_waits_for_its_fixed_port() {
    let port = free_port();
    let r = ServiceRig::with_console_ports(port);
    r.mgr.update_devices(&[scan_device(BY_ID_A, REAL_A, &[]), scan_device(BY_ID_B, REAL_B, &[])]);
    r.wait_state("COM1", "READY");
    let (_old, paused) = pause_console_hub(&r);
    let (entered, at_wait) = crossbeam_channel::bounded(1);
    let (resume, resume_rx) = crossbeam_channel::bounded(1);
    r.mgr.set_bind_console_hooks_for_test(None, Some(Box::new(move || {
        entered.send(()).unwrap();
        sw_pal::fakes::settle::stall_until_ready("COM0 等待舊 A", &resume_rx);
        resume_rx.recv_timeout(Duration::from_secs(30)).unwrap();
    })));
    let svc = r.svc.clone();
    let first = std::thread::spawn(move || svc.rpc("session.bind", &sw_proto::pydict! {
        "selector" => "COM0", "device_by_id" => "offline-C" }));
    at_wait.recv_timeout(Duration::from_secs(30)).unwrap();
    let svc = r.svc.clone();
    let second = std::thread::spawn(move || svc.rpc("session.bind", &sw_proto::pydict! {
        "selector" => "COM1", "device_by_id" => BY_ID_A }));
    wait_until_within("COM1 已接手 A", Duration::from_secs(30), || {
        r.session("COM1").is_some_and(|s| s.get("device_by_id").and_then(PyValue::as_str) == Some(BY_ID_A))
    });
    r.settle(); // 只看自己的回條時，此刻已退回隨機埠；修正後停在 COM0 舊 hub 的關閉回條。
    drop(paused);
    resume.send(()).unwrap();
    for thread in [first, second] {
        let response = thread.join().unwrap().unwrap();
        assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    }
    r.wait_state("COM1", "READY");
    assert_eq!(r.session("COM1").unwrap().get("console_endpoint").and_then(PyValue::as_str), Some(format!("127.0.0.1:{port}").as_str()));
    assert_eq!(r.stderr_lines.lock().unwrap().iter().filter(|s| s.contains("設定的 port 沒綁到")).count(), 0);
}

/// V053-f9dad60-2：缺少 hub 期間又改綁一次，恢復後的 hub 必須與 actor 同一世代，新連線才登記得上。
#[test]
fn rebinding_while_the_hub_is_missing_keeps_new_clients_registered() {
    let r = ServiceRig::with_console_port_map(&[(BY_ID_A, free_port()), (BY_ID_B, free_port())], false);
    r.console.as_ref().unwrap().fail_next_mux();
    assert_eq!(r.call("session.bind", r#"{"selector":"COM0","device_by_id":"offline-C"}"#).get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(r.call("session.bind", &format!(r#"{{"selector":"COM0","device_by_id":"{BY_ID_B}"}}"#)).get("ok"), Some(&PyValue::Bool(true)));
    r.mgr.update_devices(&[scan_device(BY_ID_B, REAL_B, &[])]);
    r.wait_state("COM0", "READY");
    let _client = greeting(&endpoint(&r));
    wait_until_within("新連線已登記", Duration::from_secs(30), || !console_ids(&r).is_empty());
}
