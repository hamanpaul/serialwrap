//! issue 300：經真實 Service／SessionManager／actor，使用 FakeDevice 驗證 NotFound 後重試。
#![cfg(feature = "test-fakes")]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use support::*;
use sw_pal::fakes::serial::{FakeDevice, FakeSerialBackend};
use sw_pal::fakes::settle::{self, ParkSpec};
use sw_pal::traits::{DeviceInfo, DevicePath, OpenError, SerialBackend, SerialConfig, SerialHandle};
use sw_proto::pyjson::{PyDict, PyValue};

#[derive(Default)]
struct RetryOpenGate {
    state: Mutex<RetryOpenGateState>,
    changed: Condvar,
    /// 放行世代（供靜止判定辨識「已放行、等待者尚未接手」）。
    released: Arc<AtomicU64>,
}

#[derive(Default)]
struct RetryOpenGateState {
    blocked: BTreeSet<String>,
    attempts: BTreeMap<String, usize>,
}

impl RetryOpenGate {
    fn block(&self, path: &str) {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .blocked
            .insert(path.to_string());
    }

    fn release(&self, path: &str) {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .blocked
            .remove(path);
        self.released.fetch_add(1, Ordering::SeqCst);
        self.changed.notify_all();
    }

    fn attempts(&self, path: &str) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .attempts
            .get(path)
            .copied()
            .unwrap_or(0)
    }

    fn enter(&self, path: &str) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        *state.attempts.entry(path.to_string()).or_default() += 1;
        self.changed.notify_all();
        while state.blocked.contains(path) {
            // T3：測試刻意擋住開埠；`release` 推進世代之前不計入靜止。
            let seen = self.released.load(Ordering::SeqCst);
            let _park = settle::park(ParkSpec::new("RetryOpenGate").stall().gen(&self.released, seen));
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
    }
}

struct RetryGatedSerialBackend {
    inner: Arc<FakeSerialBackend>,
    gate: Arc<RetryOpenGate>,
}

impl SerialBackend for RetryGatedSerialBackend {
    fn open_exclusive(
        &self,
        dev: &DevicePath,
        cfg: &SerialConfig,
    ) -> Result<Box<dyn SerialHandle>, OpenError> {
        self.gate.enter(&dev.0);
        self.inner.open_exclusive(dev, cfg)
    }
}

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

fn rig_with_gated_serial() -> (
    ServiceRig,
    Arc<FakeSerialBackend>,
    Arc<RetryOpenGate>,
    FakeDevice,
) {
    let serial = FakeSerialBackend::new();
    let device = serial.add_device(REAL_A);
    install_shell_replies(&device);
    let gate = Arc::new(RetryOpenGate::default());
    let backend: Arc<dyn SerialBackend> = Arc::new(RetryGatedSerialBackend {
        inner: serial.clone(),
        gate: gate.clone(),
    });
    let spec = RigSpec {
        yaml: format!(
            "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        ),
        devices: vec![(BY_ID_A.to_string(), REAL_A.to_string())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec!["COM0".to_string()],
    };
    let rig = ServiceRig::build_with_serial_backend(spec, Some(backend));
    (rig, serial, gate, device)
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
        let before = device.open_attempts();
        if before >= desired_attempts {
            return;
        }
        rig.clock.advance(Duration::from_secs(1));
        rig.mgr.on_tick();
        // 本輪推進的完成事件是「這次重試的開埠已執行並已結算」：開埠次數增加、而且 session 已離開 ATTACHING。
        // 只看到 ATTACHING 不夠——進入 ATTACHING 後開埠工作者可能還沒跑到 open，下一輪推進就被白白用掉，
        // 最後在開埠尚未發生時斷言（issue 358）。
        wait_until("FakeClock tick 後本輪重試開埠已執行並離開 ATTACHING", || {
            device.open_attempts() > before
                && session_from_list(rig)
                    .get("state")
                    .and_then(PyValue::as_str)
                    != Some("ATTACHING")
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
        usb: None,
        by_id: BY_ID_A.to_string(),
        real_path: REAL_A.to_string(),
        aliases: Vec::new(),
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

#[test]
fn i300_rpc_device_attach_takes_over_retry_open_inflight() {
    let (rig, serial, gate, initial_device) = rig_with_gated_serial();
    wait_ready(&rig, &initial_device);
    let initial_attempts = gate.attempts(REAL_A);
    assert_eq!(initial_attempts, 1, "初始 READY 應只開埠一次");

    initial_device.remove();
    wait_not_found_detached(&rig);
    assert_eq!(gate.attempts(REAL_A), initial_attempts + 1);

    let device = serial.add_device(REAL_A);
    reset_shell_replies(&device);
    gate.block(REAL_A);
    for _ in 0..3 {
        if gate.attempts(REAL_A) >= initial_attempts + 2 {
            break;
        }
        rig.clock.advance(Duration::from_secs(1));
        rig.mgr.on_tick();
    }
    wait_until("自動重試已進入受控開埠閘門", || {
        gate.attempts(REAL_A) >= initial_attempts + 2
    });
    assert_eq!(session_from_list(&rig)["state"], PyValue::from("ATTACHING"));
    assert_eq!(session_from_list(&rig)["reprobe_attempts"], PyValue::from(1));

    let service = rig.svc.clone();
    let params = match sw_proto::pyjson::loads(r#"{"selector":"COM0"}"#)
        .expect("device.attach 參數 JSON")
    {
        PyValue::Dict(dict) => dict,
        other => panic!("device.attach 參數必須是 dict：{other:?}"),
    };
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    let rpc_thread = std::thread::spawn(move || {
        let _ = reply_tx.send(service.rpc("device.attach", &params));
    });

    let takeover_deadline = Instant::now() + Duration::from_secs(2);
    let mut takeover_observed = false;
    while Instant::now() < takeover_deadline {
        if session_from_list(&rig)["reprobe_attempts"] == 0 {
            takeover_observed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let attempts_while_blocked = gate.attempts(REAL_A);
    gate.release(REAL_A);
    wait_ready(&rig, &device);
    // FakeClock 下推進 actor 的 custody poll，補收開埠已完成後的帳本終態。
    rig.clock.advance(Duration::from_millis(500));
    rig.mgr.on_tick();
    // device.attach 的成功回覆會等 handle 完成 custody 移交給 bridge。
    let response = reply_rx.recv_timeout(Duration::from_secs(5));

    assert!(takeover_observed, "RPC device.attach 應在開埠仍受阻時接手重試");
    assert_eq!(attempts_while_blocked, initial_attempts + 2, "接手不得另開第二個 handle");
    let response = response.expect("device.attach 在開埠途中應回覆").expect("RPC 成功");
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    rpc_thread.join().expect("device.attach RPC 執行緒正常結束");

    wait_ready(&rig, &device);
    assert_eq!(gate.attempts(REAL_A), initial_attempts + 2);
    assert_eq!(session_from_list(&rig)["state"], PyValue::from("READY"));
}
