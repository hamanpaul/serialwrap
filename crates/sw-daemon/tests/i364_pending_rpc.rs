//! issue 364 第二張 SESSION_PENDING 的 RPC 形狀（P13）：經真 `Service::rpc`（`session.console_attach`、`command.submit`、
//! `command.get`）與真 `SessionManager` actor，做出 human 行卡住時的 `pending_human` 命令，並以
//! `contracts/rpc_schema.json` 驗證 `command.submit` 的回應與 `command.get` 的命令紀錄（CommandRecord）。
//!
//! 測試台與 wall 時間算法沿用 `i364_gate_rpc.rs`（G34）：時鐘是只由測試推進的 threaded FakeClock，mono 與 wall
//! 一起推進；`done_at` 的期望值由 human TX 前讀到的 `rig.clock.wall_unix_us()` 加上提交時刻與該時刻的差計算，
//! 不寫死字串。同步只等明確事件（UART 實際收到的 bytes、命令紀錄、RPC 回覆），10 秒實時上限只是安全網。
#![cfg(feature = "test-fakes")]
mod support;

use std::time::Duration;

use support::{wait_until, RigSpec, ServiceRig, BY_ID_A, REAL_A};
use sw_pal::fakes::console::FakeConsoleRef;
use sw_pal::fakes::serial::FakeDevice;
use sw_pal::Clock;
use sw_proto::pycompat::iso_utc_now;
use sw_proto::pyjson::{dumps, PyDict, PyValue, RPC_WIRE};

/// S1：卡住的門檻（第一張 R6 的 W）。
const W: Duration = Duration::from_secs(10);
const MS: u64 = 1_000_000;
const ARBITRATION: &str = "command_human_arbitration";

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

/// 建立 READY 的 COM0，並以 `session.console_attach` 掛上 raw owner console；回傳（rig, console 替身, 裝置）。
fn gate_service_rig() -> (ServiceRig, FakeConsoleRef, FakeDevice) {
    let rig = ServiceRig::build_formula_line_quiet_with_pty_console(spec());
    let attach = rig.call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attach.get("ok"), Some(&PyValue::Bool(true)), "{attach:?}");
    assert_eq!(
        attach.get("interactive_owner"),
        Some(&PyValue::Bool(true)),
        "{attach:?}"
    );
    let (_, io) = rig.console.as_ref().expect("console 替身").created()[1].clone();
    let dev = rig.device(REAL_A).clone();
    let _ = dev.take_tx(); // 清掉 bootstrap 的 TX
    (rig, io, dev)
}

/// raw owner console 送出 human 按鍵，等 UART 實際收到這些 bytes（不推進時鐘）。
fn human_key(rig: &ServiceRig, io: &FakeConsoleRef, dev: &FakeDevice, bytes: &[u8]) {
    let at = rig.clock.mono_ns();
    io.push_input(bytes);
    let mut uart = Vec::new();
    wait_until("human 按鍵已送到 UART", || {
        uart.extend(dev.take_tx());
        uart == bytes
    });
    assert_eq!(rig.clock.mono_ns(), at, "human TX 前時鐘不得被推進");
}

/// 推進受控時鐘到絕對時刻 `at`（不得倒退）。
fn advance_to(rig: &ServiceRig, at: u64) {
    let now = rig.clock.mono_ns();
    assert!(at >= now, "時鐘不得倒退：now={now} at={at}");
    rig.clock.advance(Duration::from_nanos(at - now));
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

/// 此命令的 `command_human_arbitration` META。
fn arbitration_metas(rig: &ServiceRig, cmd_id: &str) -> Vec<PyDict> {
    rig.wal
        .tail_raw_with_meta(None, Some("COM0"), 10_000)
        .expect("讀 WAL")
        .0
        .into_iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("META"))
        .filter_map(|row| match row.get("meta") {
            Some(PyValue::Dict(meta))
                if meta.get("event").and_then(PyValue::as_str) == Some(ARBITRATION)
                    && meta.get("cmd_id").and_then(PyValue::as_str) == Some(cmd_id) =>
            {
                Some(meta.clone())
            }
            _ => None,
        })
        .collect()
}

/// S2 的 `detail`。
fn stuck_detail(idle_s: f64) -> PyValue {
    let mut detail = PyDict::new();
    detail.insert("reason", PyValue::from("human_line_stuck"));
    detail.insert("idle_s", PyValue::from(idle_s));
    detail.insert("recommended_action", PyValue::from("resolve_human_line"));
    PyValue::Dict(detail)
}

/// JSON Schema 驗證器使用的 Python 直譯器：`SW_TEST_PYTHON`（非空）優先，否則 `python3`（同 dispatch.rs）。
fn schema_python() -> String {
    std::env::var("SW_TEST_PYTHON")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "python3".to_string())
}

/// 以 `contracts/rpc_schema.json` 驗證 `instance`：`target` 為 Python 運算式，取得 `document` 中要驗證的 schema
/// 物件（與 `$defs` 合併後驗證）。直譯器無法匯入 jsonschema 時以「直譯器不可用」失敗；只有
/// `jsonschema.ValidationError` 才算不符合 schema。
fn validate_against(what: &str, target: &str, instance: &PyDict) {
    const INVALID_EXIT: i32 = 3;
    const UNAVAILABLE_EXIT: i32 = 4;
    let python = schema_python();
    let schema_path = support::data_root().join("contracts/rpc_schema.json");
    let payload = dumps(&PyValue::Dict(instance.clone()), &RPC_WIRE);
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
    **({target}),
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
        .unwrap_or_else(|error| {
            panic!("JSON Schema 驗證器的直譯器不可用（{python}）：無法啟動（{error}）")
        });
    assert!(
        output.status.code() != Some(UNAVAILABLE_EXIT),
        "JSON Schema 驗證器的直譯器不可用（{python}）：{}；請以 SW_TEST_PYTHON 指定含 jsonschema 的 Python 3",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.code() != Some(INVALID_EXIT),
        "{what} 不符合 rpc_schema.json：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success(),
        "JSON Schema 驗證器執行錯誤（{python}，非 schema 不符）：status={} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
}

/// 以 `$defs/CommandRecord` 驗證 `command.get` 的命令紀錄。
fn validate_command_record(record: &PyDict) {
    validate_against(
        "command.get 的命令紀錄（CommandRecord）",
        r##"{"$ref": "#/$defs/CommandRecord"}"##,
        record,
    );
}

/// 以 `x-methods["command.submit"].result` 驗證 `command.submit` 的回應。
fn validate_submit_result(response: &PyDict) {
    validate_against(
        "command.submit 的回應",
        r#"document["x-methods"]["command.submit"]["result"]"#,
        response,
    );
}

/// P13：經 RPC 做出 P01 的 PENDING（human 送 `vi x\r` 後離開超過 W，th+W+500 ms 提交 `printf X`），回應與命令
/// 紀錄的形狀與契約一致；done_at 精確等於提交時刻對應的 wall 時間。
#[test]
fn i364p_rpc_shapes_match_schema() {
    let (rig, io, dev) = gate_service_rig();
    let t0 = rig.clock.mono_ns();
    let wall_t0 = rig.clock.wall_unix_us();
    human_key(&rig, &io, &dev, b"vi x\r");
    advance_to(&rig, t0 + MS);
    dev.push_rx(b"vi x\r\n");
    let w = W.as_nanos() as u64;
    advance_to(&rig, t0 + w + 500 * MS);
    let submit_mono = rig.clock.mono_ns();
    let submitted = rig.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"printf X","timeout_s":2.0}"#,
    );
    assert_eq!(
        submitted.get("ok"),
        Some(&PyValue::Bool(true)),
        "{submitted:?}"
    );
    assert_eq!(
        submitted.get("status"),
        Some(&PyValue::from("pending_human")),
        "{submitted:?}"
    );
    assert_eq!(
        submitted.get("detail"),
        Some(&stuck_detail(10.5)),
        "{submitted:?}"
    );
    validate_submit_result(&submitted);
    let cmd_id = submitted
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("command.submit 回 cmd_id")
        .to_string();

    let record = get(&rig, &cmd_id);
    assert_eq!(
        record.get("status"),
        Some(&PyValue::from("pending_human")),
        "{record:?}"
    );
    assert_eq!(record.get("started_at"), Some(&PyValue::Null), "{record:?}");
    assert_eq!(record.get("error_code"), Some(&PyValue::Null), "{record:?}");
    assert_eq!(
        record.get("detail"),
        Some(&stuck_detail(10.5)),
        "{record:?}"
    );
    // done_at 精確等於提交當下的 wall 時間（期望值與 G34 同一個來源：human TX 前的 wall 加上 mono 差）。
    let expected_done_at = iso_utc_now(wall_t0 + ((submit_mono - t0) / 1_000) as i64);
    assert_eq!(
        record.get("done_at"),
        Some(&PyValue::from(expected_done_at.as_str())),
        "done_at 須精確等於提交時刻：{record:?}"
    );
    validate_command_record(&record);

    wait_until("pending META 寫出", || {
        !arbitration_metas(&rig, &cmd_id).is_empty()
    });
    let metas = arbitration_metas(&rig, &cmd_id);
    assert_eq!(metas.len(), 1, "恰一筆 arbitration META：{metas:?}");
    assert_eq!(
        metas[0].get("outcome"),
        Some(&PyValue::from("pending")),
        "{metas:?}"
    );
    assert!(dev.take_tx().is_empty(), "PENDING 命令零 TX");
}
