//! issue 300：經真實 Service／SessionManager／actor，使用 FakeDevice 驗證 NotFound 後重試。
#![cfg(feature = "test-fakes")]

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use support::*;
use sw_pal::fakes::serial::{FakeDevice, FakeSerialBackend};
use sw_pal::traits::{DeviceInfo, SerialBackend};
use sw_proto::pyjson::{PyDict, PyValue};

fn rig_with_serial() -> (ServiceRig, Arc<FakeSerialBackend>, FakeDevice) {
    let serial = FakeSerialBackend::new();
    let device = serial.add_device(REAL_A);
    install_shell_replies(&device);
    let spec = RigSpec {
        yaml: format!(
            "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        ),
        devices: vec![(BY_ID_A.to_string(), REAL_A.to_string())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec!["COM0".to_string()],
    };
    let backend: Arc<dyn SerialBackend> = serial.clone();
    let rig = ServiceRig::build_with_serial_backend(spec, Some(backend));
    (rig, serial, device)
}

fn reset_shell_replies(device: &FakeDevice) {
    // FakeDevice 的 TX 與 reply cursor 是累積的；清除前一條 bridge 的記錄，
    // 讓新登入的換行與 nonce 各自觸發本次 DUT 回應。
    device.take_tx();
    device.clear_replies();
    install_shell_replies(device);
}

fn session_from_list(rig: &ServiceRig) -> PyDict {
    let response = rig.call("session.list", "{}");
    response["sessions"]
        .as_array()
        .expect("session.list 回傳 sessions")
        .iter()
        .find(|row| row.get("session_id").and_then(PyValue::as_str) == Some("t:COM0"))
        .and_then(|row| match row {
            PyValue::Dict(row) => Some(row.clone()),
            _ => None,
        })
        .expect("session.list 包含 t:COM0")
}

fn wait_not_found_detached(rig: &ServiceRig) -> PyDict {
    let mut snapshot = PyDict::default();
    wait_until("session.list 觀察到 ATTACH_FAILED:FileNotFoundError", || {
        snapshot = session_from_list(rig);
        snapshot.get("state").and_then(PyValue::as_str) == Some("DETACHED")
            && snapshot.get("last_error").and_then(PyValue::as_str)
                == Some("ATTACH_FAILED:FileNotFoundError")
    });
    snapshot
}

fn advance_until_open_attempts(
    rig: &ServiceRig,
    device: &FakeDevice,
    desired_attempts: usize,
    max_ticks: usize,
) {
    for _ in 0..max_ticks {
        if device.open_attempts() >= desired_attempts {
            return;
        }
        rig.clock.advance(Duration::from_secs(1));
        rig.mgr.on_tick();
        wait_until("FakeClock tick 後 session 或 FakeDevice 前進", || {
            device.open_attempts() >= desired_attempts
                || session_from_list(rig)
                    .get("state")
                    .and_then(PyValue::as_str)
                    == Some("ATTACHING")
        });
    }
    assert!(
        device.open_attempts() >= desired_attempts,
        "預期 open_attempts >= {desired_attempts}，實際 {}",
        device.open_attempts()
    );
}

fn wait_ready(rig: &ServiceRig, device: &FakeDevice) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let snapshot = session_from_list(rig);
        if snapshot.get("state").and_then(PyValue::as_str) == Some("READY") {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "等候 READY 逾時；session={snapshot:?}; tx={:?}",
            String::from_utf8_lossy(&device.take_tx())
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn i300_rpc_same_snapshot_not_found_recovers_to_ready() {
    let (rig, serial, device) = rig_with_serial();
    assert_eq!(session_from_list(&rig)["state"], PyValue::from("READY"));
    let initial_attempts = device.open_attempts();

    device.remove();
    wait_not_found_detached(&rig);
    assert_eq!(device.open_attempts(), initial_attempts + 1);

    // FakeSerialBackend 復原同一路徑；測試不呼叫 update_devices，manager 裝置快照保持不變。
    serial.add_device(REAL_A);
    reset_shell_replies(&device);
    advance_until_open_attempts(&rig, &device, initial_attempts + 2, 3);
    wait_ready(&rig, &device);
    let recovered = session_from_list(&rig);
    assert_eq!(recovered["state"], PyValue::from("READY"));
    assert_eq!(recovered["reprobe_attempts"], PyValue::from(0));

    device.on_tx_reply(b"echo i300-rpc\n", b"i300-rpc\r\nroot@t:/# ");
    let submitted = rig.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"echo i300-rpc","timeout_s":5}"#,
    );
    assert_eq!(submitted.get("ok"), Some(&PyValue::Bool(true)), "{submitted:?}");
    let cmd_id = submitted["cmd_id"].as_str().expect("submit 回傳 cmd_id").to_string();
    let mut command = PyDict::default();
    wait_until("恢復後 command.submit 完成", || {
        let response = rig.call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
        command = match response.get("command") {
            Some(PyValue::Dict(row)) => row.clone(),
            _ => PyDict::default(),
        };
        command.get("done_at").is_some_and(|value| !value.is_null())
    });
    assert_eq!(command.get("status"), Some(&PyValue::from("done")));
}

#[test]
fn i300_rpc_returned_device_not_found_then_recovers() {
    let (rig, serial, device) = rig_with_serial();
    let initial_attempts = device.open_attempts();
    device.remove();
    wait_not_found_detached(&rig);

    // 模擬 watcher 確實看到移除與回插；回插時路徑仍 NotFound，之後不再送任何裝置 delta。
    rig.mgr.update_devices(&[]);
    let returned = [(BY_ID_A.to_string(), DeviceInfo {
        by_id: BY_ID_A.to_string(),
        real_path: REAL_A.to_string(),
    })];
    rig.mgr.update_devices(&returned);
    wait_until("回插事件後第二次開埠仍回 NotFound", || {
        device.open_attempts() >= initial_attempts + 2
            && session_from_list(&rig).get("last_error").and_then(PyValue::as_str)
                == Some("ATTACH_FAILED:FileNotFoundError")
    });
    assert_eq!(session_from_list(&rig)["state"], PyValue::from("DETACHED"));

    serial.add_device(REAL_A);
    reset_shell_replies(&device);
    advance_until_open_attempts(&rig, &device, initial_attempts + 3, 3);
    wait_ready(&rig, &device);
    assert_eq!(session_from_list(&rig)["state"], PyValue::from("READY"));
}

#[test]
fn i300_rpc_device_attach_takes_over_without_duplicate_open() {
    let (rig, serial, device) = rig_with_serial();
    let initial_attempts = device.open_attempts();
    device.remove();
    wait_not_found_detached(&rig);
    assert_eq!(device.open_attempts(), initial_attempts + 1);

    // 先讓自動重試失敗並進入 2 秒退避，再由有效的人工 device.attach 接手。
    advance_until_open_attempts(&rig, &device, initial_attempts + 2, 3);
    wait_until("自動重試 NotFound 後回到 DETACHED", || {
        session_from_list(&rig).get("state").and_then(PyValue::as_str) == Some("DETACHED")
    });
    assert_eq!(session_from_list(&rig)["state"], PyValue::from("DETACHED"));
    serial.add_device(REAL_A);
    reset_shell_replies(&device);
    let attached = rig.call("device.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attached.get("ok"), Some(&PyValue::Bool(true)), "{attached:?}");
    wait_ready(&rig, &device);
    assert_eq!(device.open_attempts(), initial_attempts + 3);

    for _ in 0..10 {
        rig.clock.advance(Duration::from_secs(1));
        rig.mgr.on_tick();
    }
    rig.settle();
    assert_eq!(device.open_attempts(), initial_attempts + 3, "有效人工 attach 後不得再重複開埠");
    let recovered = session_from_list(&rig);
    assert_eq!(recovered["state"], PyValue::from("READY"));
    assert_eq!(recovered["reprobe_attempts"], PyValue::from(0));
}
