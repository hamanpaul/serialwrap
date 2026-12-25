//! issue 354：經真實 RPC 與 actor effect，PTY console 在 ConsoleHub 收養前被 detach／release，
//! hub 不得事後收養（console 已關閉、收到 0 bytes RX）。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use support::{RigPathStyle, RigSpec, ServiceRig, BY_ID_A, REAL_A};
use sw_core::human_console::hub::{HubCmd, StallGate};
use sw_pal::fakes::{FakeEnv, FakeSerialBackend};
use sw_pal::traits::SerialBackend;
use sw_proto::pyjson::PyValue;

struct Rig {
    service: ServiceRig,
    device: sw_pal::fakes::serial::FakeDevice,
    _log_dir: tempfile::TempDir,
}

fn build_rig() -> Rig {
    let log_dir = tempfile::tempdir().expect("log 目錄");
    let profile = format!(
        "profiles:\n  t:\n    platform: passthrough\n    prompt_regex: '(?m)^root@t:/# '\n    password_regex: 'Password:'\n    timeout_s: 2.0\ndefaults:\n  log_dir: '{}'\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n",
        log_dir.path().display()
    );
    let serial = FakeSerialBackend::new();
    let device = serial.add_device(REAL_A);
    let service = ServiceRig::build_with_env_serial_console_observers_and_paths(
        RigSpec {
            yaml: profile,
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: 1,
            allowlist: None,
            wait_ready: Vec::new(),
        },
        Arc::new(FakeEnv::default()),
        serial as Arc<dyn SerialBackend>,
        Vec::new(),
        RigPathStyle::Native,
    );
    service.wait_state("COM0", "ATTACHED");
    Rig {
        service,
        device,
        _log_dir: log_dir,
    }
}

/// 停住 hub；回傳 gate（放行用）。
fn stall_hub(rig: &Rig) -> Arc<StallGate> {
    let hub = rig.service.mgr.console_hub_for_test("COM0").expect("COM0 ConsoleHub");
    let gate = Arc::new(StallGate::default());
    assert!(hub.cmd.try_send(HubCmd::TestStall(Arc::clone(&gate))).is_ok());
    hub.waker.wake();
    support::wait_until("ConsoleHub 進入停住點", || gate.entered.load(Ordering::Acquire));
    gate
}

fn release_hub(gate: &StallGate) {
    *gate.released.lock().unwrap_or_else(|e| e.into_inner()) = true;
    gate.cond.notify_all();
}

/// 回 (client_id, PTY 替身)；hub 停住時 attach 的回覆不等 hub。
fn attach_console(rig: &Rig) -> (String, sw_pal::fakes::console::FakeConsoleRef) {
    let factory = rig.service.console.as_ref().expect("fake PTY factory");
    let before = factory.created().len();
    let response = rig
        .service
        .call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    let client_id = response
        .get("client_id")
        .and_then(PyValue::as_str)
        .expect("console client_id")
        .to_string();
    support::wait_until("fake console 建立", || factory.created().len() > before);
    let io = factory.created()[before].1.clone();
    (client_id, io)
}

/// 放行 hub 後等它處理完佇列：以一次新的 stall 往返確認（hub 先收養／丟棄，才會輪到後面的命令）。
fn settle_hub(rig: &Rig) {
    let gate = stall_hub(rig);
    release_hub(&gate);
}

#[test]
fn i354_rpc_detach_before_adopt_closes_pty() {
    let rig = build_rig();
    let hub = rig.service.mgr.console_hub_for_test("COM0").expect("hub");
    let gate = stall_hub(&rig);
    let (client_id, io) = attach_console(&rig);
    let detached = rig.service.call(
        "session.console_detach",
        &format!(r#"{{"selector":"COM0","client_id":"{client_id}"}}"#),
    );
    assert_eq!(detached.get("ok"), Some(&PyValue::Bool(true)), "{detached:?}");
    support::wait_until("detach 的 close 已送達 hub critical", || {
        hub.critical
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .close
            .contains(&client_id)
    });
    release_hub(&gate);
    support::wait_until_within("hub 丟棄未收養的 PTY", Duration::from_secs(5), || io.closed());
    settle_hub(&rig);
    rig.device.push_rx(b"boot log\r\n");
    settle_hub(&rig);
    assert!(io.closed());
    assert_eq!(io.written_len(), 0, "已關閉的 console 不得收到 RX");
}

#[test]
fn i354_rpc_release_before_adopt_closes_pty() {
    let rig = build_rig();
    let hub = rig.service.mgr.console_hub_for_test("COM0").expect("hub");
    let gate = stall_hub(&rig);
    let gen_before = hub.close_generation();
    let (_client_id, io) = attach_console(&rig);
    // issue 329（BC-39 L1）：release 只關閉外部沒人開著的 PTY console。本列驗「關閉早於收養」，先讓 console 過 attach
    // grace、持有者快照看不到它（有人開著而保留的情境見 i329_release_keeps_pty_rig.rs）。
    rig.service
        .console
        .as_ref()
        .expect("fake PTY factory")
        .fake
        .set_held(Some(Default::default()));
    rig.service.clock.advance(Duration::from_secs(3));
    let released = rig.service.call(
        "device.release",
        r#"{"selector":"COM0","source":"agent:i354","reason":"close before adopt"}"#,
    );
    assert_eq!(released.get("ok"), Some(&PyValue::Bool(true)), "{released:?}");
    support::wait_until("release 的 close-all 已送達 hub", || {
        hub.close_generation() > gen_before
    });
    release_hub(&gate);
    support::wait_until_within("hub 丟棄未收養的 PTY", Duration::from_secs(5), || io.closed());
    settle_hub(&rig);
    assert!(io.closed());
    assert_eq!(io.written_len(), 0);
}
