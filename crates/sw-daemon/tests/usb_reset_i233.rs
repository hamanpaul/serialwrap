//! SC-43：T4～T8，完整 RPC 使用記憶體 UART 與 USB 替身；不開啟主機裝置或 sysfs。
#![cfg(feature = "test-fakes")]
mod support;
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
use support::ServiceRig;
use sw_pal::device_source::{UsbReset, UsbResetError};
use sw_pal::traits::UsbTopology;
use sw_proto::pyjson::PyValue;
struct Usb { enumerates: bool, writes: Arc<AtomicUsize>, denied: bool, present: bool, devices: Vec<sw_pal::fakes::serial::FakeDevice> }
struct Reset(Arc<AtomicUsize>, Vec<sw_pal::fakes::serial::FakeDevice>);
impl UsbReset for Reset {
    fn busid(&self) -> &str { "1-2" }
    fn reset(&mut self) -> Result<(), UsbResetError> { self.0.fetch_add(1, Ordering::SeqCst); for dev in &self.1 { dev.take_tx(); dev.push_rx(b"root@t:/# "); dev.on_tx_reply(b"\n", b"root@t:/# "); } Ok(()) }
}
impl UsbTopology for Usb {
    fn usb_identity(&self, _: &str) -> Option<String> { self.present.then(|| format!("1-2:{}", if self.enumerates { self.writes.load(Ordering::SeqCst) } else { 0 })) }
    fn usb_busid(&self, _: &str) -> Option<String> { self.present.then(|| "1-2".into()) }
    fn prepare_reset(&self, _: &str) -> Result<Box<dyn UsbReset>, UsbResetError> {
        if !self.present { return Err(UsbResetError::unavailable("非 USB 或 sysfs 無法讀取")); }
        if self.denied { return Err(UsbResetError { code: "USB_RESET_PERMISSION_DENIED", message: "sudo sh -c 'printf 0 > /fake/authorized && printf 1 > /fake/authorized'".into(), exit_code: 1 }); }
        Ok(Box::new(Reset(self.writes.clone(), self.devices.clone())))
    }
}
fn install(r: &ServiceRig, denied: bool, present: bool) -> Arc<AtomicUsize> {
    let writes = Arc::new(AtomicUsize::new(0));
    for selector in ["COM0", "COM1"] { r.mgr.set_usb_identity_for_test(selector, Some("1-2:0".into())); }
    assert!(r.svc.attach_usb_topology(Arc::new(Usb { enumerates: true, writes: writes.clone(), denied, present, devices: r.devices.values().cloned().collect() })));
    writes
}
#[test]
fn t4_t6_ready_requires_force_and_explicit_rpc_recovers() {
    let r = ServiceRig::ready_shell();
    let writes = install(&r, false, true);
    r.call("health.status", "{}");
    assert_eq!(writes.load(Ordering::SeqCst), 0, "健康查詢不能重置");
    let before = r.side_effect_fingerprint();
    let denied = r.call("device.usb_reset", r#"{"selector":"COM0"}"#);
    assert_eq!(denied.get("error_code"), Some(&PyValue::from("USB_RESET_BUSY")));
    assert_eq!(r.side_effect_fingerprint(), before);
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    let result = r.call("device.usb_reset", r#"{"selector":"COM0","force":true}"#);
    assert_eq!(writes.load(Ordering::SeqCst), 1, "一個 RPC 恰好重置一次");
    assert_eq!(result.get("recovered"), Some(&PyValue::Bool(true)), "{result:?}");
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(true)));
}
#[test]
fn t5_denied_rpc_does_not_release_or_write() {
    let r = ServiceRig::ready_shell();
    let writes = install(&r, true, true);
    let before = r.side_effect_fingerprint();
    let result = r.call("device.usb_reset", r#"{"selector":"COM0","force":true}"#);
    assert_eq!(result.get("error_code"), Some(&PyValue::from("USB_RESET_PERMISSION_DENIED")));
    assert_eq!(result.get("exit_code").and_then(PyValue::as_i64), Some(1));
    assert!(result.get("error").and_then(PyValue::as_str).unwrap().contains("sudo sh -c"));
    assert_eq!(r.side_effect_fingerprint(), before);
    assert_eq!(writes.load(Ordering::SeqCst), 0);
}
#[test]
fn t6_shared_usb_lists_all_sessions_without_force() {
    let r = ServiceRig::two_shells();
    let writes = install(&r, false, true);
    let result = r.call("device.usb_reset", r#"{"selector":"COM0"}"#);
    assert_eq!(result.get("error_code"), Some(&PyValue::from("USB_RESET_SHARED")));
    let affected = result.get("affected_sessions").and_then(PyValue::as_array).unwrap();
    assert_eq!(affected.len(), 2);
    assert!(affected.contains(&PyValue::from("COM0")));
    assert!(affected.contains(&PyValue::from("COM1")));
    assert_eq!(writes.load(Ordering::SeqCst), 0);
}
#[test]
fn t7_unavailable_usb_is_non_success_without_write() {
    let r = ServiceRig::ready_shell();
    let writes = install(&r, false, false);
    let result = r.call("device.usb_reset", r#"{"selector":"COM0","force":true}"#);
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(result.get("error_code"), Some(&PyValue::from("USB_RESET_UNAVAILABLE")));
    assert_eq!(writes.load(Ordering::SeqCst), 0);
}

/// T6：JSON 型別錯誤不可啟用 force；拒絕發生在任何 release 或寫入之前。
#[test]
fn t6_force_requires_json_boolean() {
    let r = ServiceRig::ready_shell();
    let writes = install(&r, false, true);
    let before = r.side_effect_fingerprint();
    for value in [r#""false""#, r#""true""#, "1", "null", "[]", "{}"] {
        let result = r.call("device.usb_reset", &format!(r#"{{"selector":"COM0","force":{value}}}"#));
        assert_eq!(result.get("error_code"), Some(&PyValue::from("INVALID_ARGS")), "{value}: {result:?}");
        assert_eq!(r.side_effect_fingerprint(), before);
        assert_eq!(writes.load(Ordering::SeqCst), 0);
    }
}
/// T6：共用裝置未授權 force 時，無權限也不能先給直接切換命令。
#[test]
fn t6_shared_denied_checks_force_before_permission() {
    let r = ServiceRig::two_shells();
    let writes = install(&r, true, true);
    let result = r.call("device.usb_reset", r#"{"selector":"COM0"}"#);
    assert_eq!(result.get("error_code"), Some(&PyValue::from("USB_RESET_SHARED")));
    assert!(!format!("{result:?}").contains("sudo"));
    assert_eq!(writes.load(Ordering::SeqCst), 0);
}

/// T4/T8：沒有 attach 世代證據時，單憑相同 tty 名稱不能授權寫入。
#[test]
fn t8_same_tty_without_attached_identity_must_not_reset() {
    let r = ServiceRig::ready_shell();
    let writes = install(&r, false, true);
    r.mgr.set_usb_identity_for_test("COM0", None);
    let result = r.call("device.usb_reset", r#"{"selector":"COM0","force":true}"#);
    assert_eq!(result.get("error_code"), Some(&PyValue::from("USB_RESET_UNAVAILABLE")));
    assert_eq!(writes.load(Ordering::SeqCst), 0);
}

/// T8：watcher 尚未更新、tty 已被另一塊板重用時，不得寫入新板。
#[test]
fn t8_reused_tty_generation_is_rejected_before_write() {
    let r = ServiceRig::ready_shell();
    let writes = install(&r, false, true);
    r.mgr.set_usb_identity_for_test("COM0", Some("1-2:previous-device".into()));
    let result = r.call("device.usb_reset", r#"{"selector":"COM0","force":true}"#);
    assert_eq!(result.get("error_code"), Some(&PyValue::from("USB_RESET_UNAVAILABLE")));
    assert_eq!(writes.load(Ordering::SeqCst), 0);
}
/// T4：切換成功與舊快照仍在都不能當作本次重新列舉成功。
#[test]
fn t4_old_enumeration_cannot_report_recovered() {
    let r = ServiceRig::ready_shell();
    let writes = Arc::new(AtomicUsize::new(0));
    r.mgr.set_usb_identity_for_test("COM0", Some("1-2:0".into()));
    assert!(r.svc.attach_usb_topology(Arc::new(Usb { enumerates: false, writes: writes.clone(), denied: false, present: true, devices: r.devices.values().cloned().collect() })));
    let result = r.call("device.usb_reset", r#"{"selector":"COM0","force":true}"#);
    assert_eq!(result.get("error_code"), Some(&PyValue::from("USB_RESET_NOT_RECOVERED")));
    assert_eq!(result.get("recovered"), Some(&PyValue::Bool(false)));
    assert_eq!(writes.load(Ordering::SeqCst), 1);
}
