//! issue 322：U1～U6，以假登錄驗證 USB 排除、識別與快取，不開任何原生埠。
#![cfg(feature = "test-fakes")]
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use sw_pal::device_source::windows_model::{RegistryView, SERIALCOMM_KEY};
use sw_pal::device_source::windows_usb::{read_usb_identities, UsbExclusion};
use sw_pal::device_source::WindowsDeviceSource;
use sw_pal::fakes::clock::FakeClock;
use sw_pal::traits::{DeviceSource, PalError, PalErrorKind, PalResult};

const ENUM: &str = "HKLM\\SYSTEM\\CurrentControlSet\\Enum";
#[derive(Default)]
struct Data {
    ports: Vec<(String, String)>,
    keys: HashMap<String, Vec<String>>,
    values: HashMap<(String, String), String>,
    usb_reads: usize,
    pnp_denied: bool,
    usb_denied: bool,
    pnp_reads: usize,
    present: HashSet<String>,
}
#[derive(Clone, Default)]
struct Registry(Arc<Mutex<Data>>);
impl Registry {
    fn device(&self, bus: &str, id: &str, instance: &str, port: &str) {
        let mut d = self.0.lock().unwrap();
        let root = format!("{ENUM}\\{bus}");
        let children = d.keys.entry(root.clone()).or_default();
        if !children.contains(&id.to_string()) { children.push(id.into()); }
        let key = format!("{root}\\{id}");
        d.keys.entry(key.clone()).or_default().push(instance.into());
        let key = format!("{key}\\{instance}");
        d.present.insert(format!("{bus}\\{id}\\{instance}"));
        d.values.insert((format!("{key}\\Device Parameters"), "PortName".into()), port.into());
        d.values.insert((key, "LocationInformation".into()), "Port_#0002.Hub_#0001".into());
    }
    fn ports(&self, ports: &[&str]) {
        self.0.lock().unwrap().ports = ports.iter().map(|p| (format!("Device{p}"), p.to_string())).collect();
    }
}

/// U3／U4：冷啟動時的歷史 PortName 不能證明目前 COM 的 USB 身分。
#[test]
fn u3_u4_cold_start_ignores_offline_usb_with_reused_com() {
    let reg = Registry::default();
    reg.device("USB", "VID_10C4&PID_EA60", "OLD", "COM20");
    reg.0.lock().unwrap().present.clear();
    reg.ports(&["COM20"]); // 目前為非 USB 虛擬埠，沒有 USB instance。
    let rows = source(&reg, vec![rule(None, Some("OLD"), None)]).scan().unwrap();
    assert_eq!(rows.len(), 1, "U4 未知身分必須保留接管");
    assert!(rows[0].1.usb.is_none());
}

/// U3／U4：離線舊列也不能掩蓋目前應排除的 USB instance。
#[test]
fn u3_u4_present_instance_wins_over_historical_com_conflict() {
    let reg = Registry::default();
    reg.device("USB", "VID_10C4&PID_EA60", "OLD", "COM20");
    reg.0.lock().unwrap().present.clear();
    reg.device("USB", "VID_10C4&PID_EA60", "CURRENT", "COM20");
    reg.ports(&["COM20"]);
    assert!(source(&reg, vec![rule(None, Some("CURRENT"), None)]).scan().unwrap().is_empty());
}
impl RegistryView for Registry {
    fn present_instances(&self) -> PalResult<Vec<String>> {
        let mut d = self.0.lock().unwrap();
        d.pnp_reads += 1;
        if d.pnp_denied { return Err(PalError::plain(PalErrorKind::PermissionDenied, "PnP denied")); }
        Ok(d.present.iter().cloned().collect())
    }
    fn enum_values(&self, key: &str) -> PalResult<Vec<(String, String)>> {
        Ok(if key == SERIALCOMM_KEY { self.0.lock().unwrap().ports.clone() } else { vec![] })
    }
    fn enum_subkeys(&self, key: &str) -> PalResult<Vec<String>> {
        let mut d = self.0.lock().unwrap();
        if key == format!("{ENUM}\\USB") || key == format!("{ENUM}\\FTDIBUS") {
            d.usb_reads += 1;
            if d.usb_denied { return Err(PalError::plain(PalErrorKind::PermissionDenied, "denied")); }
        }
        Ok(d.keys.get(key).cloned().unwrap_or_default())
    }
    fn query_string(&self, key: &str, name: &str) -> PalResult<Option<String>> {
        Ok(self.0.lock().unwrap().values.get(&(key.into(), name.into())).cloned())
    }
}
fn rule(vid_pid: Option<&str>, serial: Option<&str>, location: Option<&str>) -> UsbExclusion {
    UsbExclusion { vid_pid: vid_pid.map(Into::into), serial: serial.map(Into::into), location: location.map(Into::into) }
}
fn source(reg: &Registry, rules: Vec<UsbExclusion>) -> WindowsDeviceSource {
    WindowsDeviceSource::new(Box::new(reg.clone()), FakeClock::new(), HashSet::new(), None)
        .with_usb_exclusions(rules)
}

#[test]
fn u1_all_fields_and_case_insensitive_u2_usb_and_ftdi_instances() {
    let reg = Registry::default();
    reg.device("USB", "VID_10C4&PID_EA60", "AbC", "COM20");
    reg.device("USB", "VID_10C4&PID_EA60", "Other", "COM21");
    reg.device("USB", "VID_0403&PID_6001", "FT123", "");
    reg.device("FTDIBUS", "VID_0403+PID_6001+FT123A", "0000", "COM22");
    reg.device("USB", "VID_1A86&PID_7523", "5&123&0&2", "COM23");
    let ids = read_usb_identities(&reg);
    assert_eq!(ids["COM22"].serial.as_deref(), Some("FT123"));
    assert_eq!(ids["COM22"].vid_pid, "0403:6001");
    assert_eq!(ids["COM23"].serial, None, "CH340 的位置 instance 不是序號");
    assert!(rule(Some("10c4:ea60"), Some("abc"), Some("port_#0002.hub_#0001")).matches(&ids["COM20"]));
    assert!(!rule(Some("10c4:ea60"), Some("abc"), None).matches(&ids["COM21"]));
    assert!(!rule(None, None, None).matches(&ids["COM20"]));
}

#[test]
fn u2_scan_only_on_new_com_u3_replug_and_renumber_remain_excluded() {
    let reg = Registry::default();
    reg.device("USB", "VID_10C4&PID_EA60", "ABC", "COM20");
    reg.ports(&["COM20"]);
    let mut src = source(&reg, vec![rule(Some("10c4:ea60"), Some("abc"), None)]);
    assert!(src.scan().unwrap().is_empty());
    let reads = reg.0.lock().unwrap().usb_reads;
    assert!(src.scan().unwrap().is_empty());
    assert_eq!(reg.0.lock().unwrap().usb_reads, reads);
    reg.ports(&[]);
    assert!(src.scan().unwrap().is_empty());
    reg.device("USB", "VID_10C4&PID_EA60", "ABC", "COM21");
    reg.ports(&["COM21"]);
    assert!(src.scan().unwrap().is_empty());
    assert!(reg.0.lock().unwrap().usb_reads > reads);
}

#[test]
fn u4_unreadable_or_non_usb_is_kept_u5_identity_is_optional_u6_no_rules() {
    let reg = Registry::default();
    reg.device("USB", "VID_10C4&PID_EA60", "ABC", "COM20");
    reg.ports(&["COM20", "COM21"]);
    let mut src = source(&reg, vec![rule(None, Some("OTHER"), None)]);
    let rows = src.scan().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].1.usb.as_ref().unwrap().instance, "USB\\VID_10C4&PID_EA60\\ABC");
    assert!(rows[1].1.usb.is_none());
    reg.0.lock().unwrap().pnp_denied = true;
    let mut src = source(&reg, vec![rule(Some("10c4:ea60"), None, None)]);
    assert_eq!(src.scan().unwrap().len(), 2);
}

#[test]
fn u3_different_device_reusing_com_is_not_excluded_and_bluetooth_stays_filtered() {
    let reg = Registry::default();
    reg.device("USB", "VID_10C4&PID_EA60", "ABC", "COM20");
    reg.ports(&["COM20"]);
    let mut src = source(&reg, vec![rule(None, Some("ABC"), None)]);
    assert!(src.scan().unwrap().is_empty());
    reg.ports(&[]);
    src.scan().unwrap();
    reg.0.lock().unwrap().values.clear();
    reg.device("USB", "VID_1A86&PID_7523", "5&123&0&2", "COM20");
    reg.ports(&["COM20"]);
    reg.0.lock().unwrap().ports.push(("\\Device\\BthModem0".into(), "COM21".into()));
    let rows = src.scan().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "COM20");
    assert_eq!(rows[0].1.usb.as_ref().unwrap().vid_pid, "1a86:7523");
}

#[test]
fn u4_ambiguous_com_and_ftdi_without_usb_parent_do_not_guess_serial() {
    let reg = Registry::default();
    reg.device("USB", "VID_10C4&PID_EA60", "ABC", "COM20");
    reg.device("USB", "VID_1A86&PID_7523", "5&123&0&2", "COM20");
    reg.device("FTDIBUS", "VID_0403+PID_6001+FT123A", "0000", "COM21");
    let ids = read_usb_identities(&reg);
    assert!(!ids.contains_key("COM20"), "歷史登錄衝突時不得猜測目前身分");
    assert_eq!(ids["COM21"].serial, None);
    assert!(!rule(None, Some("FT123"), None).matches(&ids["COM21"]));
}

#[cfg(windows)]
#[test]
fn cap_windows_native__u2_usb_registry_lookup_does_not_open_ports() {
    use sw_pal::device_source::windows_registry::WinRegistryView;
    // 只讀登錄，不開啟 COM；實體 USB 的拔插與 usbipd 交接仍為 BLOCKED-OWNER。
    assert_usb_inventory(read_usb_identities(&WinRegistryView), None);
}

fn assert_usb_inventory(ids: HashMap<String, sw_pal::device_source::windows_usb::UsbIdentity>, expected: Option<(&str, &str)>) {
    if let Some((com, vp)) = expected {
        let id = ids.get(&com.to_ascii_uppercase()).expect("缺少指定 adapter，不能以空列舉結果當作 PASS");
        assert!(id.vid_pid.eq_ignore_ascii_case(vp), "指定 adapter 的 VID:PID 不符：{id:?}");
    }
    for (com, id) in ids {
        assert!(com.starts_with("COM"), "回傳的 PortName 應為 COM：{com}");
        assert_eq!(id.vid_pid.len(), 9);
        assert_eq!(id.vid_pid.as_bytes()[4], b':');
        assert!(id.instance.starts_with("USB\\") || id.instance.starts_with("FTDIBUS\\"));
    }
}

#[test]
#[should_panic(expected = "缺少指定 adapter")]
fn u2_native_oracle_rejects_empty_lookup_for_known_adapter() {
    assert_usb_inventory(HashMap::new(), Some(("COM20", "10c4:ea60")));
}

#[cfg(windows)]
#[test]
#[ignore = "BLOCKED-OWNER：須提供已知 USB adapter 的 COM 與 VID:PID，只讀、不開埠"]
fn cap_windows_native__u2_known_usb_adapter_identity() {
    let com = std::env::var("SW_TEST_USB_COM").expect("cap_missing:SW_TEST_USB_COM");
    let vp = std::env::var("SW_TEST_USB_VID_PID").expect("cap_missing:SW_TEST_USB_VID_PID");
    assert_usb_inventory(read_usb_identities(&sw_pal::device_source::windows_registry::WinRegistryView), Some((&com, &vp)));
}

#[test]
fn u2_usb_lookup_only_returns_com_port_names() {
    let reg = Registry::default();
    for (instance, port) in [("printer", "USB001"), ("parallel", "LPT1"), ("bad", "COMport"), ("valid", "com20")] {
        reg.device("USB", "VID_10C4&PID_EA60", instance, port);
    }
    let ids = read_usb_identities(&reg);
    assert_eq!(ids.len(), 1, "U2 只反查 COM，不混入其他 USB 裝置的 PortName");
    assert_eq!(ids["COM20"].serial.as_deref(), Some("valid"));
}


/// U8：COM 號從未消失，A 與 B 的在場 instance 才是快取失效依據。
#[test]
fn u8_same_com_excluded_to_allowed() {
    assert_same_com_replacement("A");
}

#[test]
fn u8_same_com_allowed_to_excluded() {
    assert_same_com_replacement("B");
}

fn assert_same_com_replacement(excluded: &str) {
    {
        let reg = Registry::default();
        reg.device("USB", "VID_10C4&PID_EA60", "A", "COM20");
        reg.ports(&["COM20"]);
        let mut src = source(&reg, vec![rule(None, Some(excluded), None)]);
        let first = src.scan().unwrap();
        assert_eq!(first.is_empty(), excluded == "A");
        reg.0.lock().unwrap().present.clear();
        reg.device("USB", "VID_10C4&PID_EA60", "B", "COM20");
        let next = src.scan().unwrap();
        assert_eq!(next.is_empty(), excluded == "B", "同號換板必須套用 B 的規則");
        if excluded == "A" {
            assert_eq!(next[0].1.usb.as_ref().unwrap().serial.as_deref(), Some("B"));
        }
        assert_eq!(reg.0.lock().unwrap().pnp_reads, 2, "每輪恰好一次 PnP 清單");
    }
}

#[test]
fn u8_same_presence_reuses_tree_but_queries_pnp_once_per_scan() {
    let reg = Registry::default();
    reg.device("USB", "VID_10C4&PID_EA60", "A", "COM20");
    reg.ports(&["COM20", "COM21"]); // 未知身分也應快取。
    let mut src = source(&reg, vec![rule(None, Some("A"), None)]);
    assert_eq!(src.scan().unwrap()[0].0, "COM21");
    let reads = reg.0.lock().unwrap().usb_reads;
    assert!(reads > 0);
    for _ in 0..3 {
        assert_eq!(src.scan().unwrap()[0].0, "COM21");
    }
    let d = reg.0.lock().unwrap();
    assert_eq!(d.pnp_reads, 4);
    assert_eq!(d.usb_reads, reads, "清單相同不可重新掃 USB 樹");
}

#[test]
fn u6_u8_no_rules_performs_zero_usb_or_pnp_queries() {
    let reg = Registry::default();
    reg.device("USB", "VID_10C4&PID_EA60", "A", "COM20");
    reg.ports(&["COM20"]);
    let mut src = source(&reg, vec![]);
    for _ in 0..2 {
        let rows = src.scan().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].1.usb.is_none());
    }
    let d = reg.0.lock().unwrap();
    assert_eq!(d.pnp_reads, 0);
    assert_eq!(d.usb_reads, 0);
}

/// U4：兩種錯誤分開驗證，USB 拒讀案例必須確實走過 USB 樹。
#[test]
fn u4_pnp_failure_and_usb_tree_denial_keep_unknown_com() {
    for pnp_denied in [true, false] {
        let reg = Registry::default();
        reg.device("USB", "VID_10C4&PID_EA60", "A", "COM20");
        reg.ports(&["COM20"]);
        {
            let mut d = reg.0.lock().unwrap();
            d.pnp_denied = pnp_denied;
            d.usb_denied = !pnp_denied;
        }
        let rows = source(&reg, vec![rule(None, Some("A"), None)]).scan().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "COM20");
        assert!(rows[0].1.usb.is_none());
        let d = reg.0.lock().unwrap();
        assert_eq!(d.pnp_reads, 1);
        assert_eq!(d.usb_reads > 0, !pnp_denied);
    }
}

#[test]
fn u4_u8_failed_presence_discards_warm_identity_and_recovers() {
    let reg = Registry::default();
    reg.device("USB", "VID_10C4&PID_EA60", "A", "COM20");
    reg.ports(&["COM20"]);
    let mut src = source(&reg, vec![rule(None, Some("A"), None)]);
    assert!(src.scan().unwrap().is_empty());
    reg.0.lock().unwrap().pnp_denied = true;
    let rows = src.scan().unwrap();
    assert_eq!(rows.len(), 1, "PnP 失敗不可沿用舊板身分誤排");
    assert!(rows[0].1.usb.is_none());
    reg.0.lock().unwrap().pnp_denied = false;
    assert!(src.scan().unwrap().is_empty());
    assert_eq!(reg.0.lock().unwrap().pnp_reads, 3);
}
