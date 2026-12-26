//! issue 322：U3 在正式 source → manager 路徑驗證零開埠與零 session；U5 保留 USB 識別。
#![cfg(feature = "test-fakes")]
mod common;
mod support;
use std::collections::HashSet;
use support::*;
use sw_pal::device_source::windows_model::{RegistryView, SERIALCOMM_KEY};
use sw_pal::device_source::windows_usb::{UsbExclusion, UsbIdentity};
use sw_pal::device_source::WindowsDeviceSource;
use sw_pal::fakes::clock::FakeClock;
use sw_pal::traits::{DeviceSource, PalResult};
use sw_proto::pyjson::PyValue;

struct Registry;
impl RegistryView for Registry {
        fn present_instances(&self) -> PalResult<Vec<String>> { Ok(vec!["USB\\VID_10C4&PID_EA60\\ABC".into()]) }
    fn enum_values(&self, key: &str) -> PalResult<Vec<(String, String)>> {
        Ok(if key == SERIALCOMM_KEY { vec![("Device0".into(), "COM20".into())] } else { vec![] })
    }
    fn enum_subkeys(&self, key: &str) -> PalResult<Vec<String>> {
        Ok(if key.ends_with("Enum\\USB") { vec!["VID_10C4&PID_EA60".into()] }
        else if key.ends_with("USB\\VID_10C4&PID_EA60") { vec!["ABC".into()] }
        else { vec![] })
    }
    fn query_string(&self, key: &str, name: &str) -> PalResult<Option<String>> {
        Ok((key.ends_with("USB\\VID_10C4&PID_EA60\\ABC\\Device Parameters") && name == "PortName").then(|| "COM20".into()))
    }
}

#[test]
fn u3_excluded_usb_never_reaches_manager_or_serial_backend() {
    let m = ManagerRig::templates_only();
    m.add_device_at("COM20", r"\\.\COM20");
    let mut src = WindowsDeviceSource::new(Box::new(Registry), FakeClock::new(), HashSet::new(), None)
        .with_usb_exclusions(vec![UsbExclusion { vid_pid: Some("10c4:ea60".into()), serial: None, location: None }]);
    for _ in 0..2 {
        let snapshot = src.scan().unwrap();
        assert!(snapshot.is_empty());
        m.mgr.update_devices(&snapshot);
        m.mgr.bootstrap_attach();
        assert!(m.mgr.list_sessions().is_empty());
        assert_eq!(m.serial.open_attempts(r"\\.\COM20"), 0);
    }
}

#[test]
fn u5_session_list_exposes_usb_identity_and_posix_omits_it() {
    let yaml = manager_yaml(&["{com: COM0, profile: t, act_no: 1, device_by_id: /s/by-id/usb-A}"]);
    let m = ManagerRig::single_target(&yaml).ready();
    assert!(m.mgr.list_sessions()[0].0.get("usb").is_none());
    let mut snapshot = m.snapshot();
    snapshot[0].1.usb = Some(UsbIdentity {
        vid_pid: "10c4:ea60".into(), instance: "USB\\VID_10C4&PID_EA60\\ABC".into(),
        serial: Some("ABC".into()), location: None,
    });
    m.mgr.update_devices(&snapshot);
    let rows = m.mgr.list_sessions();
    let Some(PyValue::Dict(usb)) = rows[0].0.get("usb") else { panic!("U5 缺少 USB 識別：{rows:?}") };
    assert_eq!(usb.0.get("vid_pid"), Some(&PyValue::from("10c4:ea60")));
    assert_eq!(usb.0.get("instance"), Some(&PyValue::from("USB\\VID_10C4&PID_EA60\\ABC")));
}
