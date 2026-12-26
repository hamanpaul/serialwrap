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
    let mut old = greeting(&before);
    let cleared = r.call("session.clear", r#"{"selector":"COM0"}"#);
    assert_eq!(cleared.get("ok"), Some(&PyValue::Bool(true)), "{cleared:?}");
    wait_until_within("clear 後 bridge 已採用", Duration::from_secs(30), || {
        r.clock.advance(Duration::from_millis(250));
        r.session("COM0").is_some_and(|s| s.get("bridge_generation") == Some(&PyValue::from(2)) && s.get("console_endpoint").and_then(PyValue::as_str).is_some())
    });
    assert_eq!(endpoint(&r), before, "P4 clear 不得更換 session port");
    let _new = greeting(&before);
    let mut byte = [0];
    loop {
        match old.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => continue,
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => break,
            Err(e) => panic!("舊連線必須結束：{e}"),
        }
    }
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
