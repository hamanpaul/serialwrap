//! issue 280／SC-40 P1：逐筆拒絕格式、重複與 RPC 衝突，保留有效設定。
use sw_proto::config_types::RuntimeConfig;
#[test]
fn p1_validate_console_ports_without_coercion() {
    let cfg = RuntimeConfig::from_text(Some("windows:\n  console_ports:\n    COM20: 2020\n    COM21: 2020\n    COM22: 48700\n    COM23: 1023\n    COM24: 65536\n    COM25: '3030'\n    COM26: true\n    COM27: 4040\n    COM28: 4040.0\n    COM29: 65535\n    COM30: 1024\n")).unwrap();
    let parsed = cfg.windows_console_ports(Some(48700));
    assert_eq!(parsed.ports.len(), 3);
    assert_eq!(parsed.ports.get("COM27"), Some(&4040));
    assert_eq!(parsed.ports.get("COM29"), Some(&65535));
    assert_eq!(parsed.ports.get("COM30"), Some(&1024));
    assert_eq!(parsed.warnings.len(), 8, "P1 每筆錯誤都要診斷，包括重複的兩筆");
}
#[test]
fn p1_bad_mapping_and_absent() {
    for text in ["windows: {console_ports: [2020]}", "windows: {console_ports: {1: 2020}}"] {
        assert!(!RuntimeConfig::from_text(Some(text)).unwrap().windows_console_ports(None).warnings.is_empty());
    }
    assert!(RuntimeConfig::from_text(None).unwrap().windows_console_ports(None).warnings.is_empty());
}
#[test]
fn p1_invalid_device_keys_do_not_reserve_ports() {
    let cfg = RuntimeConfig::from_text(Some("windows: {console_ports: {1: 2020, '': 3030, COM20: 2020, COM21: 3030}}" )).unwrap();
    let parsed = cfg.windows_console_ports(None);
    assert_eq!(parsed.ports.get("COM20"), Some(&2020));
    assert_eq!(parsed.ports.get("COM21"), Some(&3030));
    assert_eq!(parsed.warnings.len(), 2, "P1 忽略格式錯誤的 key，不應阻擋其他有效筆目");
}
