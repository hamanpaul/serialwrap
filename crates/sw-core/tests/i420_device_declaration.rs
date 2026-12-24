//! BC-34：YAML target「真實裝置宣告」的判斷（rulings v053「issue 412、420」）。
//!
//! 真實裝置宣告＝位於 by-id／by-path 目錄之下、以 `/dev/` 開頭，或形如 `COM<數字>`；其他值是佔位值。

use sw_core::device_declaration::{is_real_device_declaration, DeviceDirs};
use sw_proto::runtime_paths::{resolve_daemon_dirs, EnvSnapshot};

fn dirs(by_id: &str, by_path: &str) -> DeviceDirs {
    DeviceDirs {
        by_id_dir: by_id.to_string(),
        by_path_dir: by_path.to_string(),
    }
}

#[test]
fn i420_declaration_by_id_and_by_path_are_real() {
    let d = DeviceDirs::default();
    assert!(is_real_device_declaration(
        "/dev/serial/by-id/usb-FTDI_A-if00-port0",
        &d
    ));
    assert!(is_real_device_declaration(
        "/dev/serial/by-path/pci-0000:00:14.0-usb-0:1.2:1.0",
        &d
    ));
}

#[test]
fn i420_declaration_dev_paths_are_real() {
    let d = DeviceDirs::default();
    assert!(is_real_device_declaration("/dev/ttyUSB0", &d));
    assert!(
        is_real_device_declaration("/dev/serial/by-id/placeholder", &d),
        "位於 by-id 目錄之下即為真實宣告"
    );
    assert!(!is_real_device_declaration("/dev/", &d), "只有 /dev/ 不算");
    assert!(!is_real_device_declaration("/devices/ttyUSB0", &d));
}

#[test]
fn i420_declaration_windows_com_names_are_real() {
    let d = DeviceDirs::default();
    for v in ["COM3", "COM10", "com7", "Com255"] {
        assert!(is_real_device_declaration(v, &d), "{v}");
    }
    for v in [
        "COM",
        "COMx",
        "COM3a",
        "COM-3",
        "xCOM3",
        r"\\.\COM3",
        "COM€",
    ] {
        assert!(!is_real_device_declaration(v, &d), "{v}");
    }
}

#[test]
fn i420_declaration_placeholder_and_empty_are_not_real() {
    let d = DeviceDirs::default();
    for v in [
        "",
        "placeholder",
        "usb-A",
        "by-id/usb-A",
        "TBD",
        "/s/by-id/usb-A",
    ] {
        assert!(!is_real_device_declaration(v, &d), "{v:?}");
    }
}

#[test]
fn i420_declaration_custom_dirs_compare_path_components() {
    let d = dirs("/tmp/sbx/by-id", "/tmp/sbx/by-path/");
    assert!(is_real_device_declaration("/tmp/sbx/by-id/usb-X", &d));
    assert!(
        is_real_device_declaration("/tmp/sbx/by-path/pci-0:1.2", &d),
        "目錄尾端斜線不影響"
    );
    assert!(
        !is_real_device_declaration("/tmp/sbx/by-id", &d),
        "目錄本身不算"
    );
    assert!(
        !is_real_device_declaration("/tmp/sbx/by-id/", &d),
        "目錄之後沒有名稱不算"
    );
    assert!(
        !is_real_device_declaration("/tmp/sbx/by-id-x/usb-X", &d),
        "前綴相同但不是同一個目錄"
    );
    assert!(!is_real_device_declaration("/tmp/sbx/usb-X", &d));
    assert!(
        !is_real_device_declaration("/x", &dirs("/", "")),
        "根目錄或空目錄不作為宣告目錄"
    );
}

#[test]
fn i420_declaration_windows_dir_accepts_both_separators() {
    let d = dirs(r"C:\sbx\by-id", r"C:\sbx\by-path");
    assert!(is_real_device_declaration(r"C:\sbx\by-id\usb-X", &d));
    assert!(is_real_device_declaration(r"C:\sbx\by-path/usb-Y", &d));
    assert!(!is_real_device_declaration(r"C:\sbx\by-idx\usb-X", &d));
}

#[test]
fn i420_declaration_dirs_follow_serialwrap_by_id_dir() {
    let env = EnvSnapshot::from_pairs(vec![
        (
            "SERIALWRAP_BY_ID_DIR".to_string(),
            "/tmp/sbx/by-id".to_string(),
        ),
        (
            "SERIALWRAP_BY_PATH_DIR".to_string(),
            "/tmp/sbx/by-path".to_string(),
        ),
    ]);
    let custom = DeviceDirs::from(&resolve_daemon_dirs(&env));
    assert_eq!(custom, dirs("/tmp/sbx/by-id", "/tmp/sbx/by-path"));
    assert!(is_real_device_declaration("/tmp/sbx/by-id/usb-X", &custom));
    assert!(!is_real_device_declaration(
        "/tmp/sbx/by-id/usb-X",
        &DeviceDirs::default()
    ));
}

#[test]
fn i420_declaration_default_dirs_match_daemon_defaults() {
    let defaults = resolve_daemon_dirs(&EnvSnapshot::from_pairs(Vec::<(String, String)>::new()));
    if std::path::MAIN_SEPARATOR == '/' {
        assert_eq!(DeviceDirs::from(&defaults), DeviceDirs::default());
    }
}
