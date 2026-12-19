//! issue 364 人機仲裁閘門的 RPC 形狀（G29）：經真 `Service::rpc`（`session.console_attach`、`command.submit`、
//! `command.get`、`session.self_test`）與真 `SessionManager` actor，做出閘門到期的 SESSION_BUSY 命令與 human 行
//! 在途時的 self-test 忙碌回應，並以 `contracts/rpc_schema.json` 驗證 `command.get` 的命令紀錄（CommandRecord）。
//!
//! 時鐘是只由測試推進的 threaded FakeClock（起點 0）；同步只等明確事件（UART 實際收到的 bytes、命令紀錄、
//! RPC 回覆），10 秒實時上限只是安全網。
#![cfg(feature = "test-fakes")]
mod support;

use std::time::Duration;

use support::{wait_until, RigSpec, ServiceRig, BY_ID_A, REAL_A};
use sw_pal::Clock;
use sw_proto::pyjson::{dumps, PyDict, PyValue, RPC_WIRE};

/// R6：最後一次 human TX 起算的等待上限。
const W: Duration = Duration::from_secs(10);

fn yaml() -> String {
    format!(
        "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
    )
}

fn spec() -> RigSpec {
    RigSpec {
        yaml: yaml(),
        devices: vec![(BY_ID_A.to_string(), REAL_A.to_string())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec!["COM0".to_string()],
    }
}

/// `command.get` 的命令紀錄。
fn get(rig: &ServiceRig, cmd_id: &str) -> PyDict {
    let reply = rig.call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
    assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{reply:?}");
    match reply.get("command") {
        Some(PyValue::Dict(record)) => record.clone(),
        other => panic!("command.get 應回 command 字典：{other:?}"),
    }
}

fn reason_detail() -> PyValue {
    let mut detail = PyDict::new();
    detail.insert("reason", PyValue::from("human_line_in_flight"));
    PyValue::Dict(detail)
}

/// JSON Schema 驗證器使用的 Python 直譯器：`SW_TEST_PYTHON`（非空）優先，否則 `python3`（同 dispatch.rs）。
fn schema_python() -> String {
    std::env::var("SW_TEST_PYTHON")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "python3".to_string())
}

/// 以 `contracts/rpc_schema.json` 的 `$defs/CommandRecord` 驗證 `command.get` 的命令紀錄。
///
/// 直譯器無法匯入 jsonschema 時以「直譯器不可用」失敗；只有 `jsonschema.ValidationError` 才算不符合 schema。
fn validate_command_record(record: &PyDict) {
    const INVALID_EXIT: i32 = 3;
    const UNAVAILABLE_EXIT: i32 = 4;
    let python = schema_python();
    let schema_path = support::data_root().join("contracts/rpc_schema.json");
    let payload = dumps(&PyValue::Dict(record.clone()), &RPC_WIRE);
    let script = format!(
        r##"
import json, sys
try:
    import jsonschema
except Exception as error:
    sys.stderr.write(str(error))
    sys.exit({UNAVAILABLE_EXIT})
document = json.load(open(sys.argv[1], encoding="utf-8"))
schema = {{
    "$schema": document.get("$schema", "https://json-schema.org/draft/2020-12/schema"),
    "$defs": document.get("$defs", {{}}),
    "$ref": "#/$defs/CommandRecord",
}}
try:
    jsonschema.validate(instance=json.loads(sys.argv[2]), schema=schema)
except jsonschema.ValidationError as error:
    sys.stderr.write(str(error))
    sys.exit({INVALID_EXIT})
"##
    );
    let output = std::process::Command::new(&python)
        .arg("-c")
        .arg(script)
        .arg(schema_path)
        .arg(payload)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap_or_else(|error| panic!("JSON Schema 驗證器的直譯器不可用（{python}）：無法啟動（{error}）"));
    assert!(
        output.status.code() != Some(UNAVAILABLE_EXIT),
        "JSON Schema 驗證器的直譯器不可用（{python}）：{}；請以 SW_TEST_PYTHON 指定含 jsonschema 的 Python 3",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.code() != Some(INVALID_EXIT),
        "command.get 的命令紀錄不符合 rpc_schema.json CommandRecord：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "JSON Schema 驗證器執行錯誤（{python}，非 schema 不符）：status={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

/// G29：經 RPC 做出 G04 的 BUSY 命令與 G16 的 self-test 忙碌回應，形狀與契約一致。
#[test]
fn i364_rpc_shapes_match_schema() {
    let rig = ServiceRig::build_formula_line_quiet_with_pty_console(spec());
    let attach = rig.call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attach.get("ok"), Some(&PyValue::Bool(true)), "{attach:?}");
    assert_eq!(attach.get("interactive_owner"), Some(&PyValue::Bool(true)), "{attach:?}");
    let (_, io) = rig.console.as_ref().expect("console 替身").created()[1].clone();
    let dev = rig.device(REAL_A).clone();
    let _ = dev.take_tx(); // 清掉 bootstrap 的 TX

    // G04：human 送 `vi x\r`，th+1 ms 發布 `vi x\r\n`，agent 在 th+1 ms 提交，之後沒有任何 human TX 或 prompt。
    let th = rig.clock.mono_ns();
    io.push_input(b"vi x\r");
    let mut uart = Vec::new();
    wait_until("human 的 `vi x\\r` 已送到 UART", || {
        uart.extend(dev.take_tx());
        uart == b"vi x\r"
    });
    assert_eq!(rig.clock.mono_ns(), th, "human TX 前時鐘不得被推進");
    rig.clock.advance(Duration::from_millis(1));
    dev.push_rx(b"vi x\r\n");
    let submitted = rig.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"printf X","timeout_s":2.0}"#,
    );
    assert_eq!(submitted.get("ok"), Some(&PyValue::Bool(true)), "{submitted:?}");
    let cmd_id = submitted
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("command.submit 回 cmd_id")
        .to_string();

    let w = W.as_nanos() as u64;
    rig.clock.advance(Duration::from_nanos(th + w - 1 - rig.clock.mono_ns()));
    rig.settle();
    let waiting = get(&rig, &cmd_id);
    assert_eq!(waiting.get("status"), Some(&PyValue::from("accepted")), "th+W−1 ns：{waiting:?}");
    assert_eq!(waiting.get("started_at"), Some(&PyValue::Null), "{waiting:?}");
    validate_command_record(&waiting);

    rig.clock.advance(Duration::from_nanos(1));
    wait_until("閘門到期後命令結束", || {
        get(&rig, &cmd_id).get("status") == Some(&PyValue::from("error"))
    });
    let record = get(&rig, &cmd_id);
    assert_eq!(record.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{record:?}");
    assert_eq!(record.get("detail"), Some(&reason_detail()), "{record:?}");
    assert_eq!(record.get("started_at"), Some(&PyValue::Null), "{record:?}");
    assert!(
        record.get("done_at").is_some_and(|v| !matches!(v, PyValue::Null)),
        "{record:?}"
    );
    validate_command_record(&record);
    uart.extend(dev.take_tx());
    assert_eq!(uart, b"vi x\r", "BUSY 命令零 TX");

    // G16：human 行仍在途時 self-test 立即回 SESSION_BUSY（BC-13 被動忙碌形狀）、零 probe TX。
    let self_test = rig.call("session.self_test", r#"{"selector":"COM0"}"#);
    assert_eq!(self_test.get("ok"), Some(&PyValue::Bool(false)), "{self_test:?}");
    assert_eq!(self_test.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{self_test:?}");
    assert_eq!(self_test.get("recommended_action"), Some(&PyValue::from("wait")), "{self_test:?}");
    assert_eq!(self_test.get("detail"), Some(&reason_detail()), "{self_test:?}");
    rig.settle();
    uart.extend(dev.take_tx());
    assert_eq!(uart, b"vi x\r", "self-test 忙碌時零 probe TX");
}
