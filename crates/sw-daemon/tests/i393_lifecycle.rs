//! issue 393 第二輪：O1、O3～O5；從裝置移除與公開改綁入口驗證，無原生序列埠。
#![cfg(feature = "test-fakes")]

mod support;
use support::*;
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;
use sw_core::human_console::hub::{HubCmd, HubHandle, StallGate};
use sw_pal::traits::DeviceInfo;
use sw_proto::pyjson::{PyDict, PyValue};

fn scan(name: &str, real: &str, aliases: &[&str]) -> (String, DeviceInfo) {
    (name.into(), DeviceInfo { by_id: name.into(), real_path: real.into(),
        aliases: aliases.iter().map(|s| (*s).into()).collect(), usb: None })
}
fn wait(what: &str, ready: impl FnMut() -> bool) {
    wait_until_within(what, Duration::from_secs(30), ready);
}
fn barrier(hub: &HubHandle) {
    let gate = Arc::new(StallGate::default());
    hub.cmd.send(HubCmd::TestStall(gate.clone())).unwrap();
    hub.waker.wake();
    wait("hub 已處理前輪", || gate.entered.load(Ordering::Acquire));
    *gate.released.lock().unwrap() = true;
    gate.cond.notify_all();
}
fn serial(row: &PyDict) -> &PyDict {
    match row.get("serial_console") {
        Some(PyValue::Dict(pair)) => pair,
        _ => panic!("O5：清單缺少 serial_console：{row:?}"),
    }
}
fn assert_pair(r: &ServiceRig, port: &str, peer: &str) {
    for row in [r.mgr.list_sessions().remove(0), r.call("session.console_list", r#"{"selector":"COM0"}"#)] {
        let pair = serial(&row);
        assert_eq!(pair.get("transport").and_then(PyValue::as_str), Some("com0com"));
        assert_eq!(pair.get("console_port").and_then(PyValue::as_str), Some(port));
        assert_eq!(pair.get("peer_port").and_then(PyValue::as_str), Some(peer));
        assert_eq!(pair.get("connected"), Some(&PyValue::Bool(true)));
    }
}

#[test]
fn o3_o4_removed_dut_cancels_retry_until_next_adopt_and_releases_handle() {
    let devices = vec![scan("COM20", REAL_A, &[])];
    let r = ServiceRig::with_i393_serial_devices("COM20", &[("COM20", "COM22", "COM23")], devices.clone(), true);
    let factory = r.console.as_ref().unwrap();
    let hub = r.mgr.console_hub_for_test("COM0").unwrap();
    wait("初次開埠失敗已發布", || hub.status.serial_console.lock().unwrap().as_ref()
        .is_some_and(|s| s.error.as_deref() == Some("[WinError 5] Access is denied.")));
    r.mgr.update_devices(&[]);
    wait("DUT 已移除", || r.session("COM0").is_some_and(|s| s.get("state").and_then(PyValue::as_str) == Some("DETACHED")));
    r.settle();
    r.clock.advance(Duration::from_secs(60));
    barrier(&hub);
    assert!(factory.fake.com0com_opened().is_empty(), "O3/O4：DUT 移除後不得到期重開 COM22");
    r.mgr.update_devices(&devices);
    wait("重新 adopt 後才開啟", || factory.fake.com0com_opened().len() == 1);
    let handle = factory.fake.com0com_opened()[0].1.clone();
    r.mgr.update_devices(&[]);
    wait("O4：DUT 移除釋放 console handle", || handle.closed());
    assert!(!r.stderr_lines.lock().unwrap().iter().any(|s| s.contains("serial console I/O 失敗")),
        "V053-abebd83-1：拔除板子不是 console 的 I/O 失敗");
    r.clock.advance(Duration::from_secs(60));
    barrier(&hub);
    assert_eq!(factory.fake.com0com_opened().len(), 1);
}

#[test]
fn o1_o5_bind_scanned_alias_reopens_same_pair_and_different_board_uses_own_pair() {
    for (configured, alias) in [("COM20", r"\\.\COM20"), (r"\\.\COM20", "COM20")] {
        let devices = vec![scan("COM20", REAL_A, &[r"\\.\COM20"])];
        let r = ServiceRig::with_i393_serial_devices(configured,
            &[(configured, "COM22", "COM23"), ("COM21", "COM24", "COM25")], devices, false);
        let factory = r.console.as_ref().unwrap();
        wait("初次 serial 開啟", || !factory.fake.com0com_opened().is_empty());
        let old = factory.fake.com0com_opened()[0].1.clone();
        let old_hub = r.mgr.console_hub_for_test("COM0").unwrap();
        let bind = sw_proto::pyjson::dumps_dict(&sw_proto::pydict! { "selector" => "COM0", "device_by_id" => alias }, &sw_proto::pyjson::RPC_WIRE);
        assert_eq!(r.call("session.bind", &bind).get("ok"), Some(&PyValue::Bool(true)));
        wait("同板改名已重新 attach", || r.session("COM0").is_some_and(|s| s.get("state").and_then(PyValue::as_str) == Some("ATTACHED")));
        let hub = r.mgr.console_hub_for_test("COM0").unwrap();
        assert!(!Arc::ptr_eq(&hub, &old_hub), "改綁必須換新 hub");
        barrier(&hub);
        assert!(old.closed(), "舊 hub handle 已釋放");
        assert_eq!(factory.opened_serial_consoles(), ["COM22", "COM22"], "O1：同板別名保留 pair");
        assert_pair(&r, "COM22", "COM23");
        let current = factory.fake.com0com_opened()[1].1.clone();
        assert_eq!(r.call("session.bind", r#"{"selector":"COM0","device_by_id":"COM21"}"#).get("ok"), Some(&PyValue::Bool(true)));
        r.mgr.update_devices(&[scan("COM21", REAL_B, &[])]);
        wait("異板 pair 已開啟", || factory.opened_serial_consoles().len() == 3);
        assert!(current.closed());
        assert_eq!(factory.opened_serial_consoles(), ["COM22", "COM22", "COM24"]);
        barrier(&r.mgr.console_hub_for_test("COM0").unwrap());
        assert_pair(&r, "COM24", "COM25");
        r.device(REAL_B).push_rx(b"only-new-board");
        wait("新板輸出到新 handle", || factory.fake.com0com_opened()[2].1.written().windows(14).any(|b| b == b"only-new-board"));
        assert!(!old.written().windows(14).any(|b| b == b"only-new-board"));
    }
}

/// O1/O5：名稱或同板 pair 不唯一時，不能猜測後開錯 console。
#[test]
fn o1_o5_ambiguous_scan_or_conflicting_pairs_do_not_open() {
    for conflicting in [false, true] {
        let devices = if conflicting {
            vec![scan("COM20", REAL_A, &[r"\\.\COM20"])]
        } else {
            vec![scan("COM20", REAL_A, &[r"\\.\COM20"]), scan("COM21", REAL_B, &["COM20"])]
        };
        let pairs = if conflicting {
            vec![("COM20", "COM22", "COM23"), (r"\\.\COM20", "COM24", "COM25")]
        } else { vec![("COM20", "COM22", "COM23")] };
        let r = ServiceRig::with_i393_serial_devices("COM20", &pairs, devices, false);
        r.settle();
        barrier(&r.mgr.console_hub_for_test("COM0").unwrap());
        assert!(r.console.as_ref().unwrap().fake.com0com_opened().is_empty(), "O1：不得採用有歧義的 pair");
        assert!(r.stderr_lines.lock().unwrap().iter().any(|s| s.contains("serial console") && s.contains("歧義")), "O5：拒絕須記原因");
    }
}
