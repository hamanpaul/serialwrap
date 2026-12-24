//! BC-44（Rust 0.5.0 起；擁有者 2026-12-22 裁決「被拒命令附帶 session 保留並登記」）：`command.submit` 在入列前
//! 由命令登錄表拒絕時，Rust 回應另附 `session`；Python 0.4.x（`sw_core/arbiter.py` 的 `CommandArbiter.submit`）
//! 不附。其餘欄位（`error_code`、提示等）與 Python 相同。停機凍結的拒絕與 RPC 層的輸入驗證拒絕兩側都不附。
//! 本檔經正式 `command.submit` RPC 驗證（daemon 會事後移除凍結拒絕的 `session`，core 層測不到）。
#![cfg(feature = "test-fakes")]
mod support;

use support::{RigSpec, ServiceRig, BY_ID_A, REAL_A, RIG_VERSION};
use sw_proto::constants::CMD_PENDING_MAX;
use sw_proto::pyjson::{dumps, PyDict, PyValue, RPC_WIRE};

const HINT_TOO_LONG: &str =
    "Command exceeds 16 KB hard limit. Use file-based injection or split into smaller commands.";
const HINT_LINE_LIMIT: &str = "Command exceeds this console's line limit (profile max_console_line_chars) and would be truncated by the target. Shorten it, or push a script with file push and run that instead.";
const HINT_NEWLINE: &str = "Command must not contain embedded newline characters. Split into multiple independent submissions.";
const HINT_QUEUE_FULL: &str = "Per-session pending command queue is full (backpressure). Wait for in-flight commands to drain before submitting more.";

const LIMITED_YAML: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\n    max_console_line_chars: 20\ntargets:\n  - {com: COM0, profile: t, device_by_id: /s/by-id/usb-A}\n";

fn j(response: &PyDict) -> String {
    dumps(&PyValue::Dict(response.clone()), &RPC_WIRE)
}

fn submit(r: &ServiceRig, cmd: &str) -> PyDict {
    let params = format!(
        r#"{{"selector":"COM0","cmd":{}}}"#,
        support::json_string(cmd)
    );
    r.call("command.submit", &params)
}

/// 回應另附目前 session 快照；拿掉 `session` 後與 Python 回應逐位元組相同（`version` 由分派器補上）。
fn assert_rejected_with_session(response: PyDict, python_shape: PyDict) {
    let mut response = response;
    let Some(PyValue::Dict(session)) = response.0.shift_remove("session") else {
        panic!("入列前拒絕應附 session：{}", j(&response));
    };
    assert_eq!(session["session_id"], PyValue::from("t:COM0"));
    assert_eq!(session["state"], PyValue::from("READY"));
    let mut expected = python_shape;
    expected.insert("version", PyValue::from(RIG_VERSION));
    assert_eq!(j(&response), j(&expected));
}

/// RPC 層拒絕：兩側都不附 `session`。
fn assert_rejected_without_session(response: PyDict, python_shape: PyDict) {
    let mut expected = python_shape;
    expected.insert("version", PyValue::from(RIG_VERSION));
    assert_eq!(j(&response), j(&expected));
}

// ---------------------------------------------------------------------------
// Rust 多附 session（BC-44 的範圍）
// ---------------------------------------------------------------------------

#[test]
fn over_16kb_rejection_adds_session() {
    let r = ServiceRig::ready_shell();
    let cmd = "A".repeat(16_385);
    assert_rejected_with_session(
        submit(&r, &cmd),
        sw_proto::pydict! {
            "ok" => false,
            "error_code" => "CMD_TOO_LONG",
            "cmd_length" => PyValue::from(16_385i64),
            "limit" => PyValue::from(16_384i64),
            "hint" => HINT_TOO_LONG,
        },
    );
}

/// `max_console_line_chars` 本身是 Rust-only（BC-10），Python 不會拒絕這個命令。
#[test]
fn console_line_limit_rejection_adds_session() {
    let r = ServiceRig::build(RigSpec {
        yaml: LIMITED_YAML.into(),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec!["COM0".into()],
    });
    assert_rejected_with_session(
        submit(&r, &"A".repeat(21)),
        sw_proto::pydict! {
            "ok" => false,
            "error_code" => "CMD_TOO_LONG",
            "cmd_length" => PyValue::from(21i64),
            "limit" => PyValue::from(20i64),
            "hint" => HINT_LINE_LIMIT,
        },
    );
}

#[test]
fn newline_rejection_adds_session() {
    let r = ServiceRig::ready_shell();
    assert_rejected_with_session(
        submit(&r, "ls\npwd"),
        sw_proto::pydict! {
            "ok" => false,
            "error_code" => "CMD_CONTAINS_NEWLINE",
            "hint" => HINT_NEWLINE,
        },
    );
}

#[test]
fn queue_full_rejection_adds_session() {
    let r = ServiceRig::ready_shell();
    // 假 DUT 不回 `cat`：第一筆停在執行中、其餘排隊，全部計入 pending。
    let params = r#"{"selector":"COM0","cmd":"cat","timeout_s":1000000}"#;
    for index in 0..CMD_PENDING_MAX {
        let accepted = r.call("command.submit", params);
        assert_eq!(
            accepted.get("ok"),
            Some(&PyValue::Bool(true)),
            "{index}：{}",
            j(&accepted)
        );
    }
    assert_rejected_with_session(
        r.call("command.submit", params),
        sw_proto::pydict! {
            "ok" => false,
            "error_code" => "SESSION_QUEUE_FULL",
            "session_id" => "t:COM0",
            "pending" => PyValue::from(CMD_PENDING_MAX as i64),
            "limit" => PyValue::from(CMD_PENDING_MAX as i64),
            "hint" => HINT_QUEUE_FULL,
        },
    );
}

// ---------------------------------------------------------------------------
// 兩側都不附 session
// ---------------------------------------------------------------------------

#[test]
fn handoff_frozen_rejection_has_no_session() {
    let r = ServiceRig::ready_shell();
    let granted = r
        .svc
        .handoff_stop(&sw_proto::pydict! { "reason" => "update" });
    assert_eq!(
        granted.get("ok"),
        Some(&PyValue::Bool(true)),
        "{}",
        j(&granted)
    );
    assert_rejected_without_session(
        submit(&r, "ls"),
        sw_proto::pydict! {
            "ok" => false,
            "error_code" => "FLUSHED_BY_SHUTDOWN",
            "reason" => "handoff_frozen",
        },
    );
}

#[test]
fn invalid_completion_regex_rejection_has_no_session() {
    let r = ServiceRig::ready_shell();
    assert_rejected_without_session(
        r.call(
            "command.submit",
            r#"{"selector":"COM0","cmd":"ls","completion_regex":"("}"#,
        ),
        sw_proto::pydict! { "ok" => false, "error_code" => "INVALID_COMPLETION_REGEX" },
    );
}

#[test]
fn invalid_expect_reboot_rejection_has_no_session() {
    let r = ServiceRig::ready_shell();
    assert_rejected_without_session(
        r.call(
            "command.submit",
            r#"{"selector":"COM0","cmd":"ls","expect_reboot":"yes"}"#,
        ),
        sw_proto::pydict! { "ok" => false, "error_code" => "INVALID_EXPECT_REBOOT" },
    );
}

#[test]
fn expect_reboot_interactive_rejection_has_no_session() {
    let r = ServiceRig::ready_shell();
    assert_rejected_without_session(
        r.call(
            "command.submit",
            r#"{"selector":"COM0","cmd":"ls","mode":"interactive","expect_reboot":true}"#,
        ),
        sw_proto::pydict! {
            "ok" => false,
            "error_code" => "EXPECT_REBOOT_MODE_UNSUPPORTED",
            "hint" => "--expect-reboot 只適用 line／background 模式；interactive 是 lease 按鍵通道，不走 reboot 路徑。",
        },
    );
}

#[test]
fn reserved_source_rejection_has_no_session() {
    let r = ServiceRig::ready_shell();
    let response = r.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"ls","source":"system:x"}"#,
    );
    assert_eq!(
        response.get("ok"),
        Some(&PyValue::Bool(false)),
        "{}",
        j(&response)
    );
    assert_eq!(
        response["error_code"],
        PyValue::from("SOURCE_RESERVED"),
        "{}",
        j(&response)
    );
    assert!(response.get("session").is_none(), "{}", j(&response));
}

#[test]
fn missing_selector_rejection_has_no_session() {
    let r = ServiceRig::ready_shell();
    assert_rejected_without_session(
        r.call("command.submit", r#"{"cmd":"ls"}"#),
        sw_proto::pydict! { "ok" => false, "error_code" => "INVALID_ARGS" },
    );
}

#[test]
fn unknown_selector_rejection_has_no_session() {
    let r = ServiceRig::ready_shell();
    let response = r.call("command.submit", r#"{"selector":"COM9","cmd":"ls"}"#);
    assert_eq!(
        response["error_code"],
        PyValue::from("SESSION_NOT_FOUND"),
        "{}",
        j(&response)
    );
    assert!(response.get("session").is_none(), "{}", j(&response));
}
