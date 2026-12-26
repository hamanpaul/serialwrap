//! issue 322 U9：原生只讀登錄案例不依賴 test-fakes；硬體能力與一般 Windows 能力分開。
use std::collections::HashMap;
#[cfg(windows)]
use sw_pal::device_source::windows_usb::read_usb_identities;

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
fn cap_windows_usb_adapter__u2_known_usb_adapter_identity() {
    let com = std::env::var("SW_TEST_USB_COM").expect("cap_missing:SW_TEST_USB_COM");
    let vp = std::env::var("SW_TEST_USB_VID_PID").expect("cap_missing:SW_TEST_USB_VID_PID");
    assert_usb_inventory(read_usb_identities(&sw_pal::device_source::windows_registry::WinRegistryView), Some((&com, &vp)));
}


#[cfg(windows)]
const USB_ADAPTER_TEST: &str = "cap_windows_usb_adapter__u2_known_usb_adapter_identity";

/// U9：在兩種 feature 組合下，點名硬體案例都必須恰好列出一項。
#[cfg(windows)]
#[test]
fn cap_windows_native__u9_exact_adapter_collection_has_one_item() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", USB_ADAPTER_TEST, "--list"])
        .output().expect("無法列舉原生測試");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    let names: Vec<_> = text.lines().filter_map(|line| line.strip_suffix(": test")).collect();
    assert_eq!(names, vec![USB_ADAPTER_TEST]);
}
