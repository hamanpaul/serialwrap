//! S2-GP-gpx 第 11 項：TCP/Telnet console 原生 socket 端到端與選配 com0com 串列 console。
#![cfg(feature = "test-fakes")]

mod support;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};

use support::*;
use sw_proto::pyjson::{dumps, PyDict, PyValue, RPC_WIRE};

const TELNET_GREETING: &[u8] = &[
    0xff, 0xfb, 0x01, 0xff, 0xfb, 0x03, 0xff, 0xfd, 0x03, 0xff, 0xfb, 0x00,
];

struct HubStallGuard(std::sync::Arc<sw_core::human_console::hub::StallGate>);

impl HubStallGuard {
    fn release(&self) {
        let mut released = self.0.released.lock().unwrap_or_else(|e| e.into_inner());
        *released = true;
        self.0.cond.notify_all();
    }
}

impl Drop for HubStallGuard {
    fn drop(&mut self) {
        self.release();
    }
}

fn j(value: &PyDict) -> String {
    dumps(&PyValue::Dict(value.clone()), &RPC_WIRE)
}

fn text(value: &PyDict, key: &str) -> String {
    value
        .get(key)
        .and_then(PyValue::as_str)
        .unwrap_or_default()
        .to_string()
}

fn attach(r: &ServiceRig) -> PyDict {
    r.call("session.console_attach", r#"{"selector":"COM0"}"#)
}

fn connect(address: &str) -> TcpStream {
    let (host, port) = address.rsplit_once(':').expect("host:port endpoint");
    assert_eq!(host, "127.0.0.1", "console listener 只能綁 loopback");
    TcpStream::connect((host, port.parse::<u16>().expect("TCP port")))
        .expect("連線到原生 TCP console")
}

fn greeting(stream: &mut TcpStream) {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut bytes = [0u8; 12];
    stream.read_exact(&mut bytes).expect("讀取 Telnet greeting");
    assert_eq!(&bytes, TELNET_GREETING);
}

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while !condition() {
        assert!(Instant::now() < deadline, "等待逾時：{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wal_has_human_tx(r: &ServiceRig, bytes_b64: &str) -> bool {
    r.wal
        .tail_raw_with_meta(None, Some("COM0"), 10_000)
        .expect("讀取測試 WAL")
        .0
        .iter()
        .any(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("TX")
                && row
                    .get("source")
                    .and_then(PyValue::as_str)
                    .is_some_and(|v| v.starts_with("human:"))
                && row.get("payload_b64").and_then(PyValue::as_str) == Some(bytes_b64)
        })
}

/// Service::rpc(session.console_attach) → ConsoleHub listener → native TCP socket → human TX pump → FakeSerial/WAL。
/// 同時核對 config 指定的 serial console 在 bridge 與 listener 建立後才交給同一個 hub。
#[test]
fn telnet_hub_end_to_end_with_fake_serial() {
    let r = ServiceRig::with_native_tcp_console_and_serial_console("COM22", "COM23", false);
    wait_for("COM22 serial console 交給 hub", || {
        r.console.as_ref().unwrap().opened_serial_consoles().len() == 1
    });
    assert_eq!(
        r.console.as_ref().unwrap().opened_serial_consoles(),
        ["COM22"]
    );

    let response = attach(&r);
    assert_eq!(
        response.get("ok"),
        Some(&PyValue::Bool(true)),
        "{}",
        j(&response)
    );
    assert_eq!(
        response.get("client_id"),
        Some(&PyValue::Null),
        "TCP attach 不建立 socket client"
    );
    assert_eq!(text(&response, "transport"), "tcp");
    assert_eq!(text(&response, "protocol"), "telnet");
    let endpoint = text(&response, "endpoint");
    assert!(
        endpoint.starts_with("127.0.0.1:"),
        "端點只綁 loopback：{}",
        j(&response)
    );
    let session = match response.get("session") {
        Some(PyValue::Dict(session)) => session,
        _ => panic!("session：{}", j(&response)),
    };
    let want = format!(
        r#"{{"ok":true,"client_id":null,"label":null,"vtty":"{endpoint}","endpoint":"{endpoint}","transport":"tcp","protocol":"telnet","session":{},"version":"{}"}}"#,
        j(session),
        r.version
    );
    assert_eq!(
        j(&response),
        want,
        "TCP attach 回應逐位元組對齊 Python 形狀"
    );
    assert_eq!(
        session.get("interactive_session_id"),
        Some(&PyValue::Null),
        "OD-85：TCP attach 不開 human lease"
    );
    let interactive = r.call(
        "session.interactive_open",
        r#"{"selector":"COM0","owner":"agent"}"#,
    );
    assert_eq!(
        interactive.get("ok"),
        Some(&PyValue::Bool(true)),
        "TCP attach 不得佔用 lease：{}",
        j(&interactive)
    );
    let interactive_id = text(&interactive, "interactive_id");
    let close = r.call(
        "session.interactive_close",
        &format!(r#"{{"interactive_id":"{interactive_id}"}}"#),
    );
    assert_eq!(close.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&close));

    let address = text(&response, "endpoint");
    assert_eq!(text(&response, "vtty"), address);
    let mut socket = connect(&address);
    greeting(&mut socket);
    wait_for("daemon 登記已 accept 的 socket", || {
        r.call("session.console_list", r#"{"selector":"COM0"}"#)
            .get("consoles")
            .and_then(PyValue::as_array)
            .is_some_and(|rows| {
                rows.iter().any(|row| match row {
                    PyValue::Dict(row) => {
                        row.get("vtty").and_then(PyValue::as_str) == Some(address.as_str())
                    }
                    _ => false,
                })
            })
    });
    let device = r.device(REAL_A);
    let _ = device.take_tx();
    socket.write_all(b"ab").expect("送出 Telnet client bytes");
    let mut uart_tx = Vec::new();
    wait_for("socket bytes 到 FakeSerial", || {
        uart_tx.extend(device.take_tx());
        uart_tx.windows(2).any(|window| window == b"ab")
    });
    // prompt-safe raw WAL 要等整行分類；UART bytes 仍即時送出，CR 後保留原始 `ab` WAL chunk。
    socket.write_all(b"\r").expect("結束 Telnet client 輸入行");
    wait_for("CR 送到 FakeSerial", || {
        uart_tx.extend(device.take_tx());
        uart_tx.windows(3).any(|window| window == b"ab\r")
    });
    wait_for("WAL 記錄 human TX", || wal_has_human_tx(&r, "YWI="));
    device.push_rx(b"uart-rx-from-fake-serial");
    let mut console_rx = Vec::new();
    wait_for("FakeSerial RX 經 native socket fan-out", || {
        let mut chunk = [0u8; 128];
        match socket.read(&mut chunk) {
            Ok(count) => console_rx.extend_from_slice(&chunk[..count]),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(error) => panic!("讀取 TCP console：{error}"),
        }
        console_rx
            .windows(24)
            .any(|window| window == b"uart-rx-from-fake-serial")
    });
    assert!(
        r.console.as_ref().unwrap().opened_serial_consoles().len() == 1,
        "單一 session 只開一次 serial console"
    );
}

/// S2-GP-gpx M1：release → attach → 新 bridge adoption，hub 已關閉的 serial console 須恰好重開一次。
#[test]
fn gpx_release_then_reattach_reopens_com0com_console_exactly_once() {
    let r = ServiceRig::with_fake_tcp_console_and_serial_console("COM22", "COM23");
    wait_for("初始 COM22 serial console 開啟命令", || {
        r.console.as_ref().unwrap().opened_serial_consoles().len() == 1
    });
    assert_eq!(
        r.console.as_ref().unwrap().opened_serial_consoles(),
        ["COM22"]
    );
    let initial_console = r.console.as_ref().unwrap().fake.com0com_opened()[0]
        .1
        .clone();
    r.wait_state("COM0", "ATTACHED");
    r.clock.advance(Duration::from_secs(31));
    r.wait_state("COM0", "READY");

    let released = r.call("device.release", r#"{"selector":"COM0"}"#);
    assert_eq!(
        released.get("ok"),
        Some(&PyValue::Bool(true)),
        "{}",
        j(&released)
    );
    assert_eq!(
        text(&r.session("COM0").expect("released session"), "state"),
        "RELEASED"
    );
    // `HubHandle::close_all` 只寫 critical 再喚醒 hub，不等它處理（07 D-17）：關閉由 hub 執行緒完成。
    wait_for("device.release 必須關閉既有 com0com console", || {
        initial_console.closed()
    });

    let attached = r.call("device.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(
        attached.get("ok"),
        Some(&PyValue::Bool(true)),
        "{}",
        j(&attached)
    );
    r.wait_state("COM0", "ATTACHED");
    wait_for(
        "reattach 後第二次 COM22 serial console 開啟命令",
        || r.console.as_ref().unwrap().opened_serial_consoles().len() == 2,
    );
    r.clock.advance(Duration::from_secs(31));
    r.wait_state("COM0", "READY");
    assert_eq!(
        r.console.as_ref().unwrap().opened_serial_consoles(),
        ["COM22", "COM22"],
        "每次 bridge 恢復只補一個已關閉的 serial console"
    );
    assert_eq!(
        r.console.as_ref().unwrap().fake.com0com_opened().len(),
        2,
        "重掛後恰好建立第二個成功的 fake com0com console"
    );
}

/// S2-GP-gpz M1：recover 排入的 COM22 開埠仍待 hub 處理時 release，舊命令不得在 RELEASED 後重開 console。
/// 接線：`Service::rpc(session.recover)` → actor `AdoptBridge` → `HubHandle::open_serial`；release 的 critical close-all
/// 必須先讓同 hub 的舊 generation 要求失效（Python `uart_io.py:1115-1122,1140-1159,1189-1190`）。
#[test]
fn recover_queued_com0com_open_is_discarded_after_release() {
    let r = std::sync::Arc::new(ServiceRig::with_fake_tcp_console_and_serial_console_shell(
        "COM22", "COM23",
    ));
    wait_for("初始 COM22 serial console 開啟", || {
        r.console.as_ref().unwrap().opened_serial_consoles().len() == 1
    });
    assert_eq!(
        r.console.as_ref().unwrap().opened_serial_consoles(),
        ["COM22"]
    );

    let hub = r.mgr.console_hub_for_test("COM0").expect("COM0 ConsoleHub");
    let gate = std::sync::Arc::new(sw_core::human_console::hub::StallGate::default());
    let stall_guard = HubStallGuard(std::sync::Arc::clone(&gate));
    assert!(hub
        .cmd
        .try_send(sw_core::human_console::hub::HubCmd::TestStall(
            std::sync::Arc::clone(&gate)
        ))
        .is_ok());
    hub.waker.wake();
    wait_for("ConsoleHub 進入停住點", || {
        gate.entered.load(std::sync::atomic::Ordering::Acquire)
    });

    let open_count_before = hub
        .status
        .open_com0com_enqueued
        .load(std::sync::atomic::Ordering::Acquire);
    r.mgr
        .force_session_state("COM0", sw_core::session_core::SessionState::Attached);
    r.wait_state("COM0", "ATTACHED");
    let clock_r = std::sync::Arc::clone(&r);
    let driving = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let driving_thread = std::sync::Arc::clone(&driving);
    let driver = std::thread::spawn(move || {
        while driving_thread.load(std::sync::atomic::Ordering::Acquire) {
            clock_r.clock.advance(Duration::from_millis(50));
            std::thread::sleep(Duration::from_millis(2));
        }
    });
    let recovered = r.call("session.recover", r#"{"selector":"COM0","force":true}"#);
    driving.store(false, std::sync::atomic::Ordering::Release);
    driver.join().expect("FakeClock driver");
    assert_eq!(
        recovered.get("ok"),
        Some(&PyValue::Bool(false)),
        "recover fixture must reach its explicit prompt timeout: {}",
        j(&recovered)
    );
    assert_eq!(
        text(&recovered, "error_code"),
        "FORCE_RECOVER_TIMEOUT",
        "{}",
        j(&recovered)
    );
    assert_eq!(
        text(&recovered, "action"),
        "FORCE_CLEAR_REATTACH",
        "{}",
        j(&recovered)
    );
    wait_for("recover 的 com0com 開啟要求留待 hub 處理", || {
        hub.status
            .open_com0com_enqueued
            .load(std::sync::atomic::Ordering::Acquire)
            > open_count_before
    });
    assert_eq!(
        r.console.as_ref().unwrap().opened_serial_consoles(),
        ["COM22"],
        "hub 停住期間不應開第二個 console"
    );
    let close_all_before = hub
        .critical
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .close_all_requests;

    let release_r = std::sync::Arc::clone(&r);
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = release_tx.send(release_r.call("device.release", r#"{"selector":"COM0"}"#));
    });
    let close_all_deadline = Instant::now() + Duration::from_secs(10);
    while hub
        .critical
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .close_all_requests
        <= close_all_before
        && Instant::now() < close_all_deadline
    {
        r.clock.advance(Duration::from_millis(50));
        std::thread::sleep(Duration::from_millis(5));
    }
    let close_all_queued = hub
        .critical
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .close_all_requests
        > close_all_before;
    stall_guard.release();
    assert!(
        close_all_queued,
        "release 的 critical close-all 必須先於 hub 繼續處理舊開埠命令"
    );
    let released = release_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("device.release RPC must finish after ConsoleHub resumes");
    assert_eq!(
        released.get("ok"),
        Some(&PyValue::Bool(true)),
        "{}",
        j(&released)
    );
    // 只看到要求被取走還不夠：hub 可能正要開埠。由同一條 hub 執行緒回條，才確定舊要求已處理完。
    let (handled_tx, handled_rx) = std::sync::mpsc::channel();
    assert!(hub
        .cmd
        .send(sw_core::human_console::hub::HubCmd::TestRun(Box::new(
            move || {
                let _ = handled_tx.send(());
            }
        )))
        .is_ok());
    hub.waker.wake();
    handled_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("release 後 hub 必須處理完舊的開啟要求");
    assert!(hub
        .critical
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .open_serial
        .is_none());
    assert_eq!(
        r.console.as_ref().unwrap().opened_serial_consoles(),
        ["COM22"],
        "過期的 recover 開埠不得在 release 後重開 COM22"
    );
    assert_eq!(
        text(&r.session("COM0").expect("released session"), "state"),
        "RELEASED"
    );
}

/// 第一個 TCP client 使用 raw ownership；第二個 client 走 line mode，CRLF 送出一筆 UART 命令。
#[test]
fn telnet_second_client_line_mode() {
    let r = ServiceRig::with_native_tcp_console();
    let response = attach(&r);
    let address = text(&response, "endpoint");
    let mut first = connect(&address);
    greeting(&mut first);
    let mut second = connect(&address);
    greeting(&mut second);
    wait_for("daemon 登記兩個 socket client", || {
        r.call("session.console_list", r#"{"selector":"COM0"}"#)
            .get("consoles")
            .and_then(PyValue::as_array)
            .is_some_and(|rows| rows.len() == 2)
    });
    let session = r.session("COM0").expect("COM0 session");
    let interactive_id = session
        .get("interactive_session_id")
        .and_then(PyValue::as_str)
        .expect("TCP mirror lease ID");
    let closed = r.call(
        "session.interactive_close",
        &format!(r#"{{"interactive_id":"{interactive_id}"}}"#),
    );
    assert_eq!(closed.get("ok"), Some(&PyValue::Bool(true)));
    let device = r.device(REAL_A);
    let _ = device.take_tx();
    second.write_all(b"ls\r\n").expect("送出 line-mode 輸入");
    let mut uart_tx = Vec::new();
    wait_for("第二 client 的行送到 FakeSerial", || {
        uart_tx.extend(device.take_tx());
        uart_tx.windows(3).any(|window| window == b"ls\n")
    });
    assert!(
        r.call("session.console_list", r#"{"selector":"COM0"}"#)
            .get("consoles")
            .and_then(PyValue::as_array)
            .is_some_and(|rows| rows.len() == 2),
        "兩個 socket client 都由 daemon 登記"
    );
}

/// SC-40 P4：保留凍結 node ID；clear 重建 bridge，原 listener 與舊 client 仍由同一 session hub 服務。
#[test]
fn telnet_listener_ephemeral_per_bridge() {
    let r = ServiceRig::with_native_tcp_console();
    let response = attach(&r);
    let first_endpoint = text(&response, "endpoint");
    let mut old = connect(&first_endpoint);
    old.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    let mut bytes = [0u8; 12];
    old.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, TELNET_GREETING);
    wait_until_within("舊 socket client 已登記", Duration::from_secs(30), || {
        r.call("session.console_list", r#"{"selector":"COM0"}"#)
            .get("consoles")
            .and_then(PyValue::as_array)
            .is_some_and(|rows| {
                rows.iter().any(|row| match row {
                    PyValue::Dict(row) => {
                        row.get("vtty").and_then(PyValue::as_str) == Some(first_endpoint.as_str())
                    }
                    _ => false,
                })
            })
    });

    let list = r.call("session.console_list", r#"{"selector":"COM0"}"#);
    let old_id = list.get("consoles").and_then(PyValue::as_array).unwrap()[0]
        .get("client_id").and_then(PyValue::as_str).unwrap().to_string();
    let cleared = r.call("session.clear", r#"{"selector":"COM0"}"#);
    assert_eq!(
        cleared.get("ok"),
        Some(&PyValue::Bool(true)),
        "{}",
        j(&cleared)
    );
    let mut next_endpoint = String::new();
    wait_until_within("clear 後同一個 session listener", Duration::from_secs(30), || {
        r.clock.advance(Duration::from_millis(250));
        next_endpoint = r
            .session("COM0")
            .and_then(|row| {
                row.get("console_endpoint")
                    .and_then(PyValue::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        next_endpoint == first_endpoint
            && r.session("COM0").is_some_and(|row| {
                row.get("state")
                    .and_then(PyValue::as_str)
                    .is_some_and(|state| state == "READY" || state == "ATTACHED")
            })
    });
    assert_eq!(first_endpoint, next_endpoint, "SC-40 P4：同 session 固定 listener");
    let mut new = connect(&next_endpoint);
    new.set_read_timeout(Some(Duration::from_secs(30))).unwrap();
    new.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, TELNET_GREETING);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let list = r.call("session.console_list", r#"{"selector":"COM0"}"#);
        let rows = list.get("consoles").and_then(PyValue::as_array).unwrap();
        if retained_clients(rows, &old_id, &next_endpoint) { break; }
        assert!(Instant::now() < deadline, "P4 兩個不同 ID 應同時存在，且包含 clear 前的舊 ID：{rows:?}");
        r.settle();
        std::thread::yield_now();
    }
}

/// 慢速 client 的出向 ring 維持 1 MiB 上限並記錄丟棄；大量 console RX 不阻塞 agent command。
#[test]
fn telnet_slow_client_bounded() {
    let r = ServiceRig::with_native_tcp_console();
    let response = attach(&r);
    let slow = connect(&text(&response, "endpoint"));
    wait_for("慢速 client 已被 hub accept", || {
        r.call("session.console_list", r#"{"selector":"COM0"}"#)
            .get("consoles")
            .and_then(PyValue::as_array)
            .is_some_and(|rows| !rows.is_empty())
    });
    let device = r.device(REAL_A);
    let chunk = vec![b'x'; 4096];
    let dropped = || {
        r.console_hub_diagnostics("COM0")
            .iter()
            .any(|(_, displayed, dropped)| *displayed <= 1024 * 1024 && *dropped > 0)
    };
    // 插樁後處理 4 MiB 要十幾分鐘：確認 ring 已滿並開始丟棄就停止餵入，要驗證的狀態相同。
    let instrumented = std::env::var("SW_COVERAGE_INSTRUMENTED").as_deref() == Ok("1");
    for round in 1..=1024 {
        device.push_rx(&chunk);
        std::thread::sleep(Duration::from_millis(1));
        if instrumented && round % 32 == 0 {
            wait_for("已餵入的資料讀完", || device.rx_bytes_pending() == 0);
            if dropped() { break; }
        }
    }
    wait_for("慢速 socket 出向 ring 超額後丟棄", dropped);

    device.on_tx_reply(b"echo OK\n", b"OK\r\nroot@t:/# ");
    let started = Instant::now();
    let submit = r.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"echo OK","timeout_s":5}"#,
    );
    assert_eq!(
        submit.get("ok"),
        Some(&PyValue::Bool(true)),
        "{}",
        j(&submit)
    );
    let command_id = text(&submit, "cmd_id");
    let mut command = PyDict::default();
    wait_for("RX 壓力期間 agent 命令完成", || {
        command = r
            .call("command.get", &format!(r#"{{"cmd_id":"{command_id}"}}"#))
            .get("command")
            .and_then(|value| match value {
                PyValue::Dict(command) => Some(command.clone()),
                _ => None,
            })
            .unwrap_or_default();
        command.get("status").and_then(PyValue::as_str) == Some("done")
    });
    assert!(
        started.elapsed() <= Duration::from_secs(5),
        "agent command 超過 5 秒"
    );
    let diagnostics = r.console_hub_diagnostics("COM0");
    assert!(diagnostics
        .iter()
        .any(|(_, displayed, dropped)| *displayed <= 1024 * 1024 && *dropped > 0));
    let _ = slow.shutdown(std::net::Shutdown::Both);
}

/// 唯一允許的原生 serial-console 能力列：daemon 開 COM22，外部 peer 僅開 COM23。
#[test]
#[ignore = "cap:windows_com"]
#[allow(non_snake_case)]
fn cap_windows_com__serial_console_end_to_end() {
    let pair = std::env::var("SW_TEST_CONSOLE_PAIR").expect("需由原生 runner 設定能力 pair");
    assert_eq!(pair, "COM22:COM23", "只允許本項核准的 Console-side pair");
    let r = ServiceRig::with_native_tcp_console_and_serial_console("COM22", "COM23", true);
    let response = attach(&r);
    assert_eq!(
        response.get("ok"),
        Some(&PyValue::Bool(true)),
        "{}",
        j(&response)
    );

    let mut peer = std::fs::OpenOptions::new()
        .write(true)
        .open(r"\\.\COM23")
        .expect("只開啟核准的 com0com peer COM23");
    peer.write_all(b"x").expect("從 COM23 寫入 console byte");
    let device = r.device(REAL_A);
    let mut uart_tx = Vec::new();
    wait_for("COM23 輸入經 daemon COM22 到 FakeSerial", || {
        uart_tx.extend(device.take_tx());
        uart_tx.contains(&b'x')
    });
    let devices = r.call("device.list", "{}");
    let listing = devices
        .get("devices")
        .map(|value| dumps(value, &RPC_WIRE))
        .unwrap_or_default();
    assert!(
        !listing.contains("COM22") && !listing.contains("COM23"),
        "console pair 不列為 DUT：{listing}"
    );

    // COM23 對端持續不讀。大量 DUT RX 讓 COM22 寫入進入 overlapped pending 後，
    // 同一 hub 仍須 accept TCP、收取 TCP 輸入、顯示 UART RX，並能處理 release 關閉。
    let endpoint = text(&response, "endpoint");
    let flood = vec![b'r'; 8192];
    for _ in 0..32 {
        device.push_rx(&flood);
    }
    let mut tcp = connect(&endpoint);
    tcp.set_read_timeout(Some(Duration::from_millis(750)))
        .unwrap();
    let mut greeting_bytes = [0u8; 12];
    tcp.read_exact(&mut greeting_bytes)
        .expect("COM22 寫入 pending 時同一 hub 仍須接受 TCP client");
    assert_eq!(&greeting_bytes, TELNET_GREETING);
    wait_for("TCP client 已由同一 console hub 登記", || {
        r.call("session.console_list", r#"{"selector":"COM0"}"#)
            .get("consoles")
            .and_then(PyValue::as_array)
            .is_some_and(|rows| {
                rows.iter().any(|row| match row {
                    PyValue::Dict(row) => {
                        row.get("vtty").and_then(PyValue::as_str) == Some(endpoint.as_str())
                    }
                    _ => false,
                })
            })
    });
    tcp.write_all(b"tcp-input-after-com0com-pressure\r\n")
        .expect("送出 TCP line-mode human input");
    let mut tcp_uart_tx = Vec::new();
    wait_for(
        "COM22 peer 不讀時 TCP 輸入仍送到 FakeSerial",
        || {
            tcp_uart_tx.extend(device.take_tx());
            tcp_uart_tx
                .windows(b"tcp-input-after-com0com-pressure".len())
                .any(|window| window == b"tcp-input-after-com0com-pressure")
        },
    );
    device.push_rx(b"tcp-display-after-com0com-pressure");
    let mut displayed = Vec::new();
    wait_for(
        "COM22 peer 不讀時 TCP client 仍收到 UART display",
        || {
            let mut chunk = [0u8; 4096];
            match tcp.read(&mut chunk) {
                Ok(count) => displayed.extend_from_slice(&chunk[..count]),
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(error) => panic!("讀取 TCP display：{error}"),
            }
            displayed
                .windows(b"tcp-display-after-com0com-pressure".len())
                .any(|window| window == b"tcp-display-after-com0com-pressure")
        },
    );
    let close_started = Instant::now();
    let released = r.call("device.release", r#"{"selector":"COM0"}"#);
    assert_eq!(
        released.get("ok"),
        Some(&PyValue::Bool(true)),
        "{}",
        j(&released)
    );
    assert!(
        close_started.elapsed() < Duration::from_secs(3),
        "release 關閉 console hub 不得等待 overlapped COM write"
    );
}


// P4：舊 ID 必須保留，另一個不同 ID 使用同一端點；僅一列不能同時滿足兩者。
fn retained_clients(rows: &[PyValue], old_id: &str, endpoint: &str) -> bool {
    fn id_at_endpoint<'a>(v: &'a PyValue, endpoint: &str) -> Option<&'a str> {
        if v.get("vtty").and_then(PyValue::as_str) == Some(endpoint) { v.get("client_id").and_then(PyValue::as_str) }
        else { None }
    }
    rows.iter().any(|v| id_at_endpoint(v, endpoint) == Some(old_id))
        && rows.iter().any(|v| id_at_endpoint(v, endpoint).is_some_and(|id| id != old_id))
}
#[test]
fn p4_single_replacement_client_cannot_prove_old_client_survives() {
    let rows = [PyValue::Dict(sw_proto::pydict! {"client_id" => "new", "vtty" => "127.0.0.1:5020"})];
    assert!(!retained_clients(&rows, "old", "127.0.0.1:5020"), "P4 單一新 client 不能證明舊 client 還活著");
}

/// issue 393，O5：設定的 serial console 在成功與失敗時都能由公開清單辨識。
#[test]
fn o5_com0com_listing_exposes_transport_peer_and_open_failure() {
    for native_tcp in [false, true] {
        let r = if native_tcp {
            ServiceRig::with_native_tcp_console_and_serial_console("COM22", "COM23", false)
        } else { ServiceRig::with_fake_tcp_console_and_serial_console("COM22", "COM23") };
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let listing = r.call("session.console_list", r#"{"selector":"COM0"}"#);
            if let Some(PyValue::Dict(serial)) = listing.get("serial_console") {
                assert_eq!(text(serial, "transport"), "com0com");
                assert_eq!(text(serial, "console_port"), "COM22");
                assert_eq!(text(serial, "peer_port"), "COM23");
                if native_tcp {
                    assert!(!text(serial, "error").is_empty(), "O5：開不起來須有原因");
                } else {
                    let rows = listing.get("consoles").and_then(PyValue::as_array).unwrap();
                    if !rows.iter().any(|row| matches!(row, PyValue::Dict(v) if text(v, "transport") == "com0com" && text(v, "peer_port") == "COM23")) {
                        assert!(Instant::now() < deadline, "O5：console 列未標示 com0com 與 peer");
                        std::thread::yield_now(); continue;
                    }
                }
                let sessions = r.call("session.list", "{}");
                let rows = sessions.get("sessions").and_then(PyValue::as_array).unwrap();
                assert!(rows.iter().any(|row| matches!(row, PyValue::Dict(v) if v.get("serial_console") == Some(&PyValue::Dict(serial.clone())))), "O5：session list 同步診斷");
                break;
            }
            assert!(Instant::now() < deadline, "O5：console-list 未提供 serial_console 診斷");
            std::thread::yield_now();
        }
    }
}
