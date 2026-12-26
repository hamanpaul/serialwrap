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
    drop(client);
    let restarted = sw_pal::console_tcp::bind_loopback_console_at(port).unwrap();
    assert_eq!(restarted.endpoint(), address);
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
}
