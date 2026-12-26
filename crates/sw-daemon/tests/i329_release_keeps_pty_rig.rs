//! issue 329（BC-39）：經真實 RPC、actor effect 與 ConsoleHub（PTY 替身）驗 release／attach 保留人開著的 console。
//!
//! L1（保留判定以 release 前的持有者快照為準）、L2（console 塞住時 release 照樣在原期限內交出 UART）、
//! L4（attach 後 UART 輸出照常送到保留的 console）。替身的 `held_slave_paths` 代表外部程式開著哪些 slave。
#![cfg(feature = "test-fakes")]
mod support;

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use support::{RigPathStyle, RigSpec, ServiceRig, BY_ID_A, REAL_A};
use sw_core::human_console::hub::{HubCmd, StallGate};
use sw_pal::fakes::console::FakeConsoleRef;
use sw_pal::fakes::{FakeEnv, FakeSerialBackend};
use sw_pal::traits::SerialBackend;
use sw_proto::pyjson::{PyDict, PyValue};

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

fn settle_hub(rig: &Rig) {
    let gate = stall_hub(rig);
    release_hub(&gate);
}

/// 回 (client_id, slave 路徑, PTY 替身)。
fn attach_console(rig: &Rig) -> (String, String, FakeConsoleRef) {
    let factory = rig.service.console.as_ref().expect("fake PTY factory");
    let before = factory.created().len();
    let response = rig
        .service
        .call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    let s = |k: &str| response.get(k).and_then(PyValue::as_str).expect(k).to_string();
    support::wait_until("fake console 建立", || factory.created().len() > before);
    let io = factory.created()[before].1.clone();
    (s("client_id"), s("vtty"), io)
}

/// 外部程式開著的 slave 路徑（替身的 `/proc` 掃描結果）。
fn set_held(rig: &Rig, paths: &[&str]) {
    let held: HashSet<String> = paths.iter().map(|p| p.to_string()).collect();
    rig.service
        .console
        .as_ref()
        .expect("fake PTY factory")
        .fake
        .set_held(Some(held));
}

fn sentinel_io(rig: &Rig) -> FakeConsoleRef {
    rig.service.console.as_ref().expect("factory").created()[0].1.clone()
}

fn int(d: &PyDict, k: &str) -> Option<PyValue> {
    d.get(k).cloned()
}

fn vtty(rig: &Rig) -> PyValue {
    rig.service
        .session("COM0")
        .and_then(|s| s.get("vtty").cloned())
        .unwrap_or(PyValue::Null)
}

/// L2：hub 停住（console 讀寫塞住、critical 尚未處理）時 release 照樣在原期限內完成並交出 UART；保留的 console 不關閉。
#[test]
fn l2_release_completes_while_console_hub_stalled() {
    let rig = build_rig();
    let (_cid, slave, io) = attach_console(&rig);
    set_held(&rig, &[&slave]);
    settle_hub(&rig);
    assert!(rig.device.is_open());
    let gate = stall_hub(&rig);
    let started = Instant::now();
    let released = rig.service.call(
        "device.release",
        r#"{"selector":"COM0","source":"agent:i329","reason":"stalled console"}"#,
    );
    let elapsed = started.elapsed();
    assert_eq!(released.get("ok"), Some(&PyValue::Bool(true)), "{released:?}");
    assert!(
        elapsed < Duration::from_millis(sw_core::resources::DRAIN_TIMEOUT_MS),
        "release 不得等 console：{elapsed:?}"
    );
    assert!(!rig.device.is_open(), "回覆前 UART fd 已釋放（hub 仍停住）");
    assert_eq!(int(&released, "retained_consoles"), Some(PyValue::from(2)), "哨兵一起保留：{released:?}");
    assert_eq!(int(&released, "closed_consoles"), Some(PyValue::from(0)), "{released:?}");
    release_hub(&gate);
    settle_hub(&rig);
    assert!(!io.closed(), "有人開著的 console 保留");
    assert!(!sentinel_io(&rig).closed(), "有人開著任一個 console 時哨兵一起保留");
}

/// L1＋L4：hub 尚未收養（AdoptPty 仍在佇列）就 release：有人開著的照樣收養、不被 close 世代丟棄；attach 後
/// 它的路徑與 `session list` 的 vtty 都不變，UART 輸出送到同一個 console。
#[test]
fn l1_l4_release_before_adopt_keeps_held_pty_and_reclaims() {
    let rig = build_rig();
    let before_release = vtty(&rig);
    let gate = stall_hub(&rig);
    let (_cid, slave, io) = attach_console(&rig);
    set_held(&rig, &[&slave]);
    let released = rig.service.call(
        "device.release",
        r#"{"selector":"COM0","source":"agent:i329","reason":"before adopt"}"#,
    );
    assert_eq!(released.get("ok"), Some(&PyValue::Bool(true)), "{released:?}");
    release_hub(&gate);
    settle_hub(&rig);
    assert!(!io.closed(), "保留的 console 照樣收養");
    assert_eq!(vtty(&rig), before_release, "RELEASED 期間 vtty 不變");
    let attached = rig.service.call("device.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attached.get("ok"), Some(&PyValue::Bool(true)), "{attached:?}");
    rig.service.wait_state("COM0", "ATTACHED");
    assert!(!io.closed(), "收回不關閉保留的 console");
    let list = rig.service.call("session.console_list", r#"{"selector":"COM0"}"#);
    let Some(PyValue::List(rows)) = list.get("consoles") else {
        panic!("console_list 應含 consoles：{list:?}")
    };
    let path_of = |primary: bool| -> Vec<&PyValue> {
        rows.iter()
            .filter_map(|row| match row {
                PyValue::Dict(d) if (d.get("label") == Some(&PyValue::from("primary"))) == primary => d.get("vtty"),
                _ => None,
            })
            .collect()
    };
    assert_eq!(path_of(false), vec![&PyValue::from(slave)], "保留的 console 路徑不變：{list:?}");
    assert_eq!(path_of(true), vec![&before_release], "哨兵沿用：{list:?}");
    assert_eq!(vtty(&rig), before_release, "收回後 vtty 與 release 前相同");
    let written = io.written_len();
    rig.device.push_rx(b"after reclaim\r\n");
    support::wait_until("UART 輸出送到保留的 console", || {
        io.written()[written..].windows(13).any(|w| w == b"after reclaim")
    });
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// L3（經真實 hub）：RELEASED 期間打的字（含收回當下還在 PTY 內、hub 尚未讀的）在 attach 後不會出現在 UART；console 看到
/// 釋出與已收回兩行說明；收回後打的字照常送出。
#[test]
fn l3_input_typed_while_released_never_reaches_uart() {
    let rig = build_rig();
    let (_cid, slave, io) = attach_console(&rig);
    set_held(&rig, &[&slave]);
    settle_hub(&rig);
    let released = rig.service.call(
        "device.release",
        r#"{"selector":"COM0","source":"agent:i329","reason":"flash"}"#,
    );
    assert_eq!(released.get("ok"), Some(&PyValue::Bool(true)), "{released:?}");
    let tx_at_release = rig.device.tx_len();
    support::wait_until("釋出說明行", || contains(&io.written(), "已由 agent:i329 釋出".as_bytes()));
    io.push_input(b"secret-line\r");
    io.push_input(b"half");
    settle_hub(&rig);
    // 收回前一刻打的字還在 PTY 內（hub 停住、尚未讀取）。
    let gate = stall_hub(&rig);
    io.push_input(b"in-kernel");
    let attached = rig.service.call("device.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attached.get("ok"), Some(&PyValue::Bool(true)), "{attached:?}");
    release_hub(&gate);
    rig.service.wait_state("COM0", "ATTACHED");
    support::wait_until("已收回說明行", || contains(&io.written(), "已收回".as_bytes()));
    settle_hub(&rig);
    rig.service.settle();
    let tx = rig.device.tx_since(tx_at_release);
    for needle in [&b"secret-line"[..], b"half", b"in-kernel"] {
        assert!(!contains(&tx, needle), "RELEASED 期間的輸入送進 UART：{:?}", String::from_utf8_lossy(&tx));
    }
    io.push_input(b"after");
    support::wait_until("收回後的輸入照常送出", || contains(&rig.device.tx_since(tx_at_release), b"after"));
}

/// L8（經真實 RPC 與 hub）：`RELEASED` 期間 `session clear`（照今天只回 `released:true`）與拔插（照今天維持 RELEASED）
/// 不動保留的 console、不另建 hub；之後 `device attach` 沿用同一個 PTY，除了保留者與一起保留的哨兵以外的 console fd
/// （收回時預開的 PTY）全部關閉，不殘留 fd 或 hub thread。
#[test]
fn l8_clear_and_replug_while_released_no_fd_or_hub_leak() {
    use sw_pal::traits::DeviceInfo;
    let rig = build_rig();
    let (_cid, slave, io) = attach_console(&rig);
    set_held(&rig, &[&slave]);
    settle_hub(&rig);
    let hub = rig.service.mgr.console_hub_for_test("COM0").expect("COM0 ConsoleHub");
    let before_release = vtty(&rig);
    let released = rig.service.call(
        "device.release",
        r#"{"selector":"COM0","source":"agent:i329","reason":"l8"}"#,
    );
    assert_eq!(int(&released, "retained_consoles"), Some(PyValue::from(2)), "哨兵一起保留：{released:?}");

    let cleared = rig.service.call("session.clear", r#"{"selector":"COM0"}"#);
    assert_eq!(cleared.get("released"), Some(&PyValue::Bool(true)), "{cleared:?}");
    rig.service.mgr.update_devices(&[]);
    rig.service.settle();
    assert_eq!(rig.service.session("COM0").and_then(|s| s.get("state").cloned()), Some(PyValue::from("RELEASED")));
    rig.service.mgr.update_devices(&[(
        BY_ID_A.into(),
        DeviceInfo {
            usb: None,
            by_id: BY_ID_A.into(),
            real_path: REAL_A.into(),
            aliases: Vec::new(),
        },
    )]);
    rig.service.settle();
    settle_hub(&rig);
    assert_eq!(rig.service.session("COM0").and_then(|s| s.get("state").cloned()), Some(PyValue::from("RELEASED")));
    assert!(!io.closed(), "clear／拔插不關閉保留的 console");
    assert!(!rig.device.is_open(), "RELEASED 期間不重新開埠");

    let attached = rig.service.call("device.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attached.get("ok"), Some(&PyValue::Bool(true)), "{attached:?}");
    rig.service.wait_state("COM0", "ATTACHED");
    settle_hub(&rig);
    let after = rig.service.mgr.console_hub_for_test("COM0").expect("COM0 ConsoleHub");
    assert!(Arc::ptr_eq(&hub, &after), "同一個 hub，沒有另建 hub thread");
    assert!(!hub.status.exited.load(Ordering::Acquire));
    assert!(!io.closed());
    let created = rig.service.console.as_ref().expect("factory").created();
    let open: Vec<&String> = created
        .iter()
        .filter(|(path, c)| *path != slave && !c.closed())
        .map(|(path, _)| path)
        .collect();
    let list = rig.service.call("session.console_list", r#"{"selector":"COM0"}"#);
    let Some(PyValue::List(rows)) = list.get("consoles") else {
        panic!("console_list 應含 consoles：{list:?}")
    };
    let sentinels: Vec<String> = rows
        .iter()
        .filter_map(|row| match row {
            PyValue::Dict(d) if d.get("label") == Some(&PyValue::from("primary")) => {
                d.get("vtty").and_then(PyValue::as_str).map(str::to_string)
            }
            _ => None,
        })
        .collect();
    assert_eq!(sentinels.len(), 1, "只有原本的哨兵：{list:?}");
    assert_eq!(PyValue::from(sentinels[0].clone()), before_release);
    assert_eq!(vtty(&rig), before_release, "vtty 與 release 前相同");
    assert_eq!(open, vec![&sentinels[0]], "保留者與哨兵以外的 console fd（收回時預開的）都已關閉");
    assert!(!sentinel_io(&rig).closed());
}
