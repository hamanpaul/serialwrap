//! SC-40 P1／P3：doctor 顯示逐筆設定錯誤與實際綁定失敗原因，不查詢正式 daemon。
mod support;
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

#[test]
fn p1_p3_doctor_and_session_list_wire_diagnostics() {
    let endpoint = "tcp://127.0.0.1:48700";
    let response = r#"{"ok":true,"sessions":[{"com":"COM0","console_port_configured":3030,"console_port_fallback":true,"console_port_error":"Address in use (10048)","console_endpoint":"127.0.0.1:4040"}]}"#;
    let t = support::TestEnv::posix()
        .with_config("socket_path: tcp://127.0.0.1:48700\nwindows: {console_ports: {COM20: 48700, COM21: 3030}}\n")
        .with_rpc_ok(endpoint, "health.ping", r#"{"ok":true}"#)
        .with_rpc_ok(endpoint, "session.list", response);
    let (rc, output, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let PyValue::Dict(doc) = support::json(&output) else { panic!("doctor 須回 JSON 物件") };
    let checks = doc.get("checks").and_then(PyValue::as_array).unwrap();
    let check = checks.iter().find_map(|value| match value {
        PyValue::Dict(row) if row.get("check").and_then(PyValue::as_str) == Some("console_ports") => Some(row),
        _ => None,
    }).expect("P3 doctor 必須接上 console_ports 診斷");
    assert_eq!(check.get("ok"), Some(&PyValue::Bool(false)));
    let detail = check.get("detail").and_then(PyValue::as_str).unwrap();
    for expected in ["RPC", "設定的 port 沒綁到", "10048", "127.0.0.1:4040"] { assert!(detail.contains(expected), "{detail}"); }
    assert_eq!(t.rpc().request_count(endpoint, "session.list"), 1);
    let (rc, output, _) = t.run(&["session", "list"]);
    assert_eq!(rc, 0);
    assert_eq!(support::json(&output), support::json(response), "P3 CLI 原樣保留綁定診斷");
}


/// P1：合法的大寫 scheme 必須與 daemon 共用相同 RPC port 判定。
#[test]
fn p1_uppercase_rpc_scheme_reports_conflict() {
    let endpoint = "TCP://127.0.0.1:48700";
    let t = support::TestEnv::posix()
        .with_config("socket_path: TCP://127.0.0.1:48700\nwindows: {console_ports: {COM20: 48700}}\n")
        .with_rpc_ok(endpoint, "health.ping", r#"{"ok":true}"#)
        .with_rpc_ok(endpoint, "session.list", r#"{"ok":true,"sessions":[]}"#);
    let (_, output, _) = t.run(&["doctor"]);
    assert!(output.contains("RPC"), "P1 必須指出 RPC port 衝突：{output}");
}

/// P3：release 後 bridge 欄位為 null，doctor 應取 listener 的診斷端點。
#[test]
fn p3_doctor_released_listener_and_failed_listener() {
    let cfg = RuntimeConfig::from_text(Some("windows: {console_ports: {COM20: 3030}}")).unwrap();
    let rows = [PyValue::Dict(pydict! {"com" => "COM0", "console_port_fallback" => true,
        "console_port_error" => "Address in use", "console_endpoint" => PyValue::Null,
        "console_port_endpoint" => "127.0.0.1:4040"})];
    let check = console_ports_check(&cfg, None, Some(&rows)).unwrap();
    assert!(!check.ok);
    assert!(check.detail.contains("127.0.0.1:4040"), "{}", check.detail);
    let rows = [PyValue::Dict(pydict! {"com" => "COM0", "console_port_fallback" => true,
        "console_port_error" => "指定 port 失敗；隨機 port 失敗", "console_port_endpoint" => PyValue::Null})];
    let check = console_ports_check(&cfg, None, Some(&rows)).unwrap();
    assert!(!check.ok);
    assert!(check.detail.contains("尚無 listener"), "{}", check.detail);
}
