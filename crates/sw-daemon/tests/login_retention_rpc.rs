//! BC-20：由 Service RPC 驗證明列／動態 session 的失敗保留與人工處理路徑。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::Arc;
use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::time::Duration;

use support::*;
use sw_pal::fakes::env::FakeEnv;
use sw_pal::fakes::serial::FakeSerialBackend;
use sw_pal::traits::SerialBackend;
use sw_proto::pyjson::PyValue;

const PROFILE: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    login_regex: 'login: ?$'\n    password_regex: 'Password: ?$'\n    user_env: SW_USER\n    pass_env: SW_PASS\n    ready_probe: 'echo __BC20_READY__${nonce}'\n    timeout_s: 0.15\n";
const RETENTION_TCP_PROFILE: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    ready_probe: 'echo __TCP_READY__${nonce}'\n    timeout_s: 0.15\n";
const PASSTHROUGH_PROFILE: &str = "profiles:\n  t:\n    platform: passthrough\n    prompt_regex: '(?m)^MCU> '\n    ready_probe: ''\n";
const TELNET_GREETING: &[u8] = &[0xff, 0xfb, 0x01, 0xff, 0xfb, 0x03, 0xff, 0xfd, 0x03, 0xff, 0xfb, 0x00];

fn rig(explicit: bool) -> ServiceRig {
    let yaml = if explicit {
        format!(
            "{PROFILE}targets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        )
    } else {
        PROFILE.to_string()
    };
    let env = Arc::new(FakeEnv::default());
    {
        let mut vars = env.vars.lock().unwrap_or_else(|e| e.into_inner());
        vars.insert("SW_USER".into(), "root".into());
        vars.insert("SW_PASS".into(), "pw-test".into());
    }
    ServiceRig::build_with_env_console_backend(
        RigSpec {
            yaml,
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: usize::from(explicit),
            allowlist: None,
            wait_ready: Vec::new(),
        },
        env,
        "pty",
    )
}

fn text(value: &PyValue) -> &str {
    value.as_str().expect("文字欄位")
}

fn verify_rpc_path(explicit: bool) {
    let rig = rig(explicit);
    rig.wait_state("COM0", "ATTACHED");
    let initial = rig.session("COM0").expect("COM0 session");
    let initial_error = text(&initial["last_error"]).to_string();
    let expected_error = if explicit {
        "READY_NONCE_TIMEOUT"
    } else {
        "LOGIN_PROMPT_TIMEOUT"
    };
    assert_eq!(
        initial_error,
        expected_error,
        "explicit={explicit}: preserve the precise initial login error"
    );
    assert_eq!(initial["bridge_generation"], PyValue::from(1));
    let dev = rig.device(REAL_A);
    assert_eq!(dev.open_count(), 1, "初次 readiness 失敗沿用已開 bridge");
    assert_eq!(dev.close_count(), 0, "核准 readiness 失敗不關閉原 bridge");

    let before_human = dev.tx_len();
    let attached = rig.call(
        "session.console_attach",
        r#"{"selector":"COM0","label":"manual recovery"}"#,
    );
    assert_eq!(attached["ok"], PyValue::Bool(true), "人工 console 應能接入：{attached:?}");
    assert_eq!(attached["interactive_owner"], PyValue::Bool(true));
    let client_id = text(&attached["client_id"]).to_string();
    let (_, console) = rig
        .console
        .as_ref()
        .expect("PTY 替身 factory")
        .created()
        .last()
        .cloned()
        .expect("已建立 human console PTY");

    dev.push_rx(b"manual RX after readiness failure\r\n");
    wait_until("保留 bridge 的 RX 傳到 human console", || {
        console
            .written()
            .windows(b"manual RX after readiness failure".len())
            .any(|w| w == b"manual RX after readiness failure")
    });

    console.push_input(b"manual-login\r\n");
    wait_until("human console bytes 經原 bridge 送出", || {
        dev.tx_since(before_human)
            .windows(b"manual-login\r\n".len())
            .any(|w| w == b"manual-login\r\n")
    });
    let before_rejected_agent = dev.tx_len();
    let rejected = rig.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"echo agent-must-wait","timeout_s":1}"#,
    );
    assert_eq!(rejected["error_code"], PyValue::from("SESSION_NOT_READY"));
    assert_eq!(dev.tx_len(), before_rejected_agent, "ATTACHED 的 agent RPC 必須零 TX");

    let detached = rig.call(
        "session.console_detach",
        &format!(r#"{{"selector":"COM0","client_id":"{client_id}"}}"#),
    );
    assert_eq!(detached["ok"], PyValue::Bool(true), "{detached:?}");

    // 初次自動 probe 未回應此專用 nonce；手動恢復後才由 DUT fixture 回應，READY 因此受 nonce 證據約束。
    dev.on_tx_match("^$", Box::new(|_| b"root@t:/# ".to_vec()));
    dev.on_tx_match(
        r"__BC20_READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            let nonce = text
                .split("__BC20_READY__")
                .nth(1)
                .unwrap_or("")
                .chars()
                .take_while(|c| c.is_ascii_hexdigit())
                .collect::<String>();
            format!("__BC20_READY__{nonce}\r\nroot@t:/# ").into_bytes()
        }),
    );
    let recovered = rig.call("session.recover", r#"{"selector":"COM0"}"#);
    assert_eq!(recovered["ok"], PyValue::Bool(true), "{recovered:?}");
    rig.wait_state("COM0", "READY");
    let ready = rig.session("COM0").expect("READY session");
    assert_eq!(ready["last_error"], PyValue::Null);
    assert_eq!(ready["bridge_generation"], initial["bridge_generation"]);
    assert_eq!(dev.open_count(), 1, "重新驗證仍使用原 bridge");
    assert_eq!(dev.close_count(), 0, "重新驗證期間沒有 drain/reopen");
    assert!(
        dev.tx_since(before_human)
            .windows(b"__BC20_READY__".len())
            .any(|w| w == b"__BC20_READY__"),
        "恢復期間送出 nonce probe"
    );
}

fn tcp_console_connect(endpoint: &str) -> TcpStream {
    let (host, port) = endpoint.rsplit_once(':').expect("TCP host:port");
    assert_eq!(host, "127.0.0.1", "console listener 只能綁 loopback");
    TcpStream::connect((host, port.parse::<u16>().expect("TCP port"))).expect("連接原生 TCP console")
}

fn tcp_console_greet(stream: &mut TcpStream) {
    stream.set_read_timeout(Some(Duration::from_secs(5))).expect("設定 TCP console read timeout");
    let mut greeting = [0u8; 12];
    stream.read_exact(&mut greeting).expect("讀取 Telnet greeting");
    assert_eq!(&greeting, TELNET_GREETING);
}

fn console_count_is(rig: &ServiceRig, expected: usize) -> bool {
    rig.call("session.console_list", r#"{"selector":"COM0"}"#)
        .get("consoles")
        .and_then(PyValue::as_array)
        .is_some_and(|rows| rows.len() == expected)
}

#[test]
fn bc20_rpc_tcp_accept_replacement_after_initial_failure() {
    let backend = FakeSerialBackend::new();
    let dev = backend.add_device(REAL_A);
    dev.on_tx_match("^$", Box::new(|_| b"root@t:/# ".to_vec()));
    let spec = RigSpec {
        yaml: format!(
            "{RETENTION_TCP_PROFILE}targets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        ),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: Vec::new(),
    };
    let env = Arc::new(FakeEnv::default());
    let serial_backend: Arc<dyn SerialBackend> = backend;
    let rig = ServiceRig::build_with_native_tcp_console_and_serial_backend(spec, env, serial_backend);
    rig.wait_state("COM0", "ATTACHED");
    let initial = rig.session("COM0").expect("初次 readiness 失敗後仍有 session");
    assert_eq!(text(&initial["last_error"]), "READY_NONCE_TIMEOUT");
    assert_eq!(initial["bridge_generation"], PyValue::from(1));
    assert_eq!(dev.open_count(), 1, "初次 readiness 失敗保留原 handle");
    assert_eq!(dev.close_count(), 0, "初次 readiness 失敗不排空 bridge");

    let attached = rig.call("session.console_attach", r#"{"selector":"COM0","label":"A"}"#);
    assert_eq!(attached.get("ok"), Some(&PyValue::Bool(true)), "{attached:?}");
    let endpoint = text(&attached["endpoint"]).to_string();
    let tx_before_a = dev.tx_len();
    let mut a = tcp_console_connect(&endpoint);
    tcp_console_greet(&mut a);
    wait_until("A 經實際 TCP accept 登記", || console_count_is(&rig, 1));
    a.write_all(b"A").expect("A 傳送 raw human byte");
    wait_until("A 的 TX 經 hub 到原 bridge", || dev.tx_since(tx_before_a).contains(&b'A'));

    a.shutdown(Shutdown::Both).expect("關閉 A socket");
    drop(a);
    wait_until("A EOF 後移除 console", || console_count_is(&rig, 0));

    let tx_before_b = dev.tx_len();
    let mut b = tcp_console_connect(&endpoint);
    tcp_console_greet(&mut b);
    wait_until("B 經 listener accept 並替換 A", || console_count_is(&rig, 1));
    b.write_all(b"B").expect("B 傳送 raw human byte");
    wait_until("B 的 TX 經 hub 到原 bridge", || dev.tx_since(tx_before_b).contains(&b'B'));
    assert_eq!(rig.session("COM0").unwrap()["state"], PyValue::from("ATTACHED"));
    b.shutdown(Shutdown::Both).expect("關閉 B socket");
    drop(b);
    wait_until("B EOF 後移除 console", || console_count_is(&rig, 0));

    let after_replacement = rig.session("COM0").expect("TCP 換人後仍有 session");
    assert_eq!(after_replacement["state"], PyValue::from("ATTACHED"));
    assert_eq!(after_replacement["bridge_generation"], initial["bridge_generation"]);
    assert_eq!(dev.open_count(), 1, "TCP 換人沿用原 handle");
    assert_eq!(dev.close_count(), 0, "TCP 換人期間沒有 drain");
    assert!(dev.tx_since(tx_before_b).contains(&b'B'), "B 的 lease bytes 到達原 UART bridge");
}

fn passthrough_spec() -> RigSpec {
    RigSpec {
        yaml: format!(
            "{PASSTHROUGH_PROFILE}targets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        ),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: Vec::new(),
    }
}

#[test]
fn bc20_rpc_open_and_read_failures_remain_detaching_controls() {
    let backend = FakeSerialBackend::new();
    let dev = backend.add_device(REAL_A);
    let serial_backend: Arc<dyn SerialBackend> = backend.clone();
    let rig = ServiceRig::build_with_serial_backend(passthrough_spec(), Some(serial_backend));
    rig.wait_state("COM0", "ATTACHED");
    assert_eq!(dev.tx_len(), 0, "passthrough control 初始 attach 零 TX");

    let released = rig.call(
        "device.release",
        r#"{"selector":"COM0","source":"agent:i227","reason":"open failure control"}"#,
    );
    assert_eq!(released.get("ok"), Some(&PyValue::Bool(true)), "{released:?}");
    rig.wait_state("COM0", "RELEASED");
    backend.deny_access(REAL_A);
    let tx_before_open_failure = dev.tx_len();
    let open_failed = rig.call("device.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(open_failed.get("ok"), Some(&PyValue::Bool(false)), "{open_failed:?}");
    assert_eq!(open_failed.get("error_code"), Some(&PyValue::from("DEVICE_STILL_HELD")));
    assert_eq!(rig.session("COM0").unwrap()["state"], PyValue::from("RELEASED"));
    assert_eq!(dev.open_attempts(), 2, "release 後的 RPC attach 實際嘗試開埠");
    assert_eq!(dev.open_count(), 1, "被拒絕的 open 不建立第二個 handle");
    assert_eq!(dev.tx_len(), tx_before_open_failure, "開埠失敗控制零 TX");

    let read_backend = FakeSerialBackend::new();
    let read_dev = read_backend.add_device(REAL_A);
    let read_serial: Arc<dyn SerialBackend> = read_backend;
    let read_rig = ServiceRig::build_with_serial_backend(passthrough_spec(), Some(read_serial));
    read_rig.wait_state("COM0", "ATTACHED");
    let tx_before_read_failure = read_dev.tx_len();
    read_dev.remove();
    wait_until("FakeSerial read failure 進入 detach", || {
        read_dev.read_errors() > 0
            && read_rig
                .session("COM0")
                .is_some_and(|session| session.get("state") == Some(&PyValue::from("DETACHED")))
    });
    assert_eq!(read_dev.open_count(), 1, "read failure 來自已開啟的原 bridge");
    assert_eq!(read_dev.close_count(), 1, "read failure 關閉故障 bridge");
    assert_eq!(read_dev.tx_len(), tx_before_read_failure, "read failure control 不新增 TX");
}

#[test]
fn bc20_explicit_login_timeout_console_rx_and_manual_recovery() {
    verify_rpc_path(true);
}

#[test]
fn bc20_dynamic_login_timeout_console_rx_and_manual_recovery() {
    verify_rpc_path(false);
}
