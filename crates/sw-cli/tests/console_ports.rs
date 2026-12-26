//! SC-40 P1／P3：doctor 顯示逐筆設定錯誤與實際綁定失敗原因，不查詢正式 daemon。
use sw_cli::doctor_cmd::console_ports_check;
use sw_proto::{config_types::RuntimeConfig, pydict, pyjson::PyValue};
#[test]
fn p1_doctor_rejects_invalid_port() {
    let cfg = RuntimeConfig::from_text(Some("windows: {console_ports: {COM20: 48700}}")).unwrap();
    let check = console_ports_check(&cfg, Some(48700), Some(&[])).unwrap();
    assert!(!check.ok);
    assert!(check.detail.contains("RPC"));
}
#[test]
fn p3_doctor_exposes_reason_and_actual_endpoint() {
    let cfg = RuntimeConfig::from_text(Some("windows: {console_ports: {COM20: 3030}}")).unwrap();
    let rows = [PyValue::Dict(pydict! {"com" => "COM0", "console_port_fallback" => true,
        "console_port_error" => "Address in use (10048)", "console_endpoint" => "127.0.0.1:4040"})];
    let check = console_ports_check(&cfg, Some(48700), Some(&rows)).unwrap();
    assert!(!check.ok);
    assert!(check.detail.contains("設定的 port 沒綁到"));
    assert!(check.detail.contains("10048"));
    assert!(check.detail.contains("127.0.0.1:4040"));
    assert!(!console_ports_check(&cfg, None, None).unwrap().ok, "daemon 不可達不能宣稱綁定成功");
}
