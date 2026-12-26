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
    let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let r = ServiceRig::with_console_ports(port);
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
    r.mgr.update_devices(&[(BY_ID_A.into(), sw_pal::traits::DeviceInfo { by_id: BY_ID_A.into(), real_path: REAL_A.into(), aliases: vec![] }), (BY_ID_B.into(), sw_pal::traits::DeviceInfo { by_id: BY_ID_B.into(), real_path: REAL_B.into(), aliases: vec![] })]);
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
