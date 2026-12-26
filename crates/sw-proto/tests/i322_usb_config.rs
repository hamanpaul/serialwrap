//! issue 322：U1、U6 的設定讀取；錯誤項不得變成全裝置匹配。
use sw_proto::config_types::RuntimeConfig;

#[test]
fn u1_invalid_rows_are_warned_and_dropped_individually() {
    let cfg = RuntimeConfig::from_text(Some("windows:\n  exclude_usb:\n    - {vid_pid: '10c4:ea60', serial: AbC}\n    - {}\n    - {vid_pid: '10c4:xyz0'}\n    - {serial: 123}\n    - {location: 'Port_#0002.Hub_#0001'}\n    - {serail: typo}\n")).unwrap();
    let (rules, warnings) = cfg.windows_exclude_usb();
    assert_eq!(rules.len(), 2);
    assert_eq!(warnings.len(), 4);
    assert_eq!(rules[0].vid_pid.as_deref(), Some("10c4:ea60"));
    assert_eq!(rules[0].serial.as_deref(), Some("AbC"));
    assert!(warnings.iter().all(|w| w.contains("windows.exclude_usb")));
}

#[test]
fn u1_wrong_container_is_reported_and_u6_absence_is_empty() {
    let cfg = RuntimeConfig::from_text(Some("windows: {exclude_usb: anything}\n")).unwrap();
    let (rules, warnings) = cfg.windows_exclude_usb();
    assert!(rules.is_empty());
    assert_eq!(warnings.len(), 1);
    let cfg = RuntimeConfig::from_text(None).unwrap();
    let (rules, warnings) = cfg.windows_exclude_usb();
    assert!(rules.is_empty());
    assert!(warnings.is_empty());
}
