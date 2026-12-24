//! issue 364 第二張（OD-122 第 3 點，S7）：`cmd submit` 遇 `pending_human` 的結束碼情況表（做法照 `recover_exit.rs`）。

mod support;

use support::TestEnv;

const SUBMIT: [&str; 6] = ["cmd", "submit", "--selector", "COM0", "--cmd", "printf X"];

fn submit(resp: &str) -> (i32, String, String) {
    let t = TestEnv::posix();
    let sock = t.default_socket();
    t.rpc()
        .respond(&t.isolated_endpoint(&sock), "command.submit", resp);
    t.run(&SUBMIT)
}

/// P14：`ok:true`＋`status:"pending_human"` → 結束碼 2、stdout 為原 JSON、stderr 空；`status:"accepted"` → 0；
/// `ok:false` → 2。
#[test]
fn cmd_submit_pending_human_exits_2() {
    let pending = r#"{"ok":true,"cmd_id":"0123456789abcdef0123456789abcdef","status":"pending_human","session_id":"t:COM0","detail":{"reason":"human_line_stuck","idle_s":10.5,"recommended_action":"resolve_human_line"},"source_class":"agent"}"#;
    let (code, out, err) = submit(pending);
    assert_eq!(code, 2, "pending_human 應回 2：stdout={out} stderr={err}");
    assert_eq!(
        out,
        "{\"cmd_id\":\"0123456789abcdef0123456789abcdef\",\"detail\":{\"idle_s\":10.5,\"reason\":\"human_line_stuck\",\"recommended_action\":\"resolve_human_line\"},\"ok\":true,\"session_id\":\"t:COM0\",\"source_class\":\"agent\",\"status\":\"pending_human\"}\n",
        "stdout 為原 JSON（緊湊、sort_keys）"
    );
    assert_eq!(err, "", "pending_human 不輸出 stderr");

    let accepted = r#"{"ok":true,"cmd_id":"0123456789abcdef0123456789abcdef","status":"accepted","session_id":"t:COM0","source_class":"agent"}"#;
    let (code, out, err) = submit(accepted);
    assert_eq!(code, 0, "accepted 應回 0：stdout={out} stderr={err}");
    assert_eq!(err, "");

    let failed = r#"{"ok":false,"error_code":"SESSION_NOT_READY"}"#;
    let (code, _, _) = submit(failed);
    assert_eq!(code, 2, "ok:false 照舊回 2");
}

/// BC-44：Rust daemon 的入列前拒絕多附 `session`；`cmd submit` 的結束碼與 stderr 提示不受影響
/// （與沒附 `session` 的 Python 回應相同），stdout 照印整份回應 JSON。
#[test]
fn cmd_submit_rejection_with_session_keeps_exit_code_and_hint() {
    let python_shape = r#"{"ok":false,"error_code":"CMD_CONTAINS_NEWLINE","hint":"Command must not contain embedded newline characters. Split into multiple independent submissions."}"#;
    let rust_shape = r#"{"ok":false,"error_code":"CMD_CONTAINS_NEWLINE","hint":"Command must not contain embedded newline characters. Split into multiple independent submissions.","session":{"com":"COM0","state":"READY"}}"#;
    let (python_code, _, python_err) = submit(python_shape);
    let (rust_code, rust_out, rust_err) = submit(rust_shape);
    assert_eq!(python_code, 2);
    assert_eq!(rust_code, python_code);
    assert_eq!(rust_err, python_err);
    assert!(
        rust_err.contains("failed: CMD_CONTAINS_NEWLINE") && rust_err.contains("（hint: "),
        "{rust_err}"
    );
    assert!(
        rust_out.contains("\"session\":{\"com\":\"COM0\",\"state\":\"READY\"}"),
        "{rust_out}"
    );
}
