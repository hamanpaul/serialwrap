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
use sw_pal::fakes::console::FakeConsoleRef;
use sw_pal::fakes::serial::FakeDevice;
use sw_pal::Clock;
use sw_proto::pycompat::iso_utc_now;
use sw_proto::pyjson::{dumps, PyDict, PyValue, RPC_WIRE};

/// R6：最後一次 human TX 起算的等待上限。
const W: Duration = Duration::from_secs(10);
const MS: u64 = 1_000_000;
const SEC: u64 = 1_000_000_000;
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
    // done_at 精確等於到期時刻（R6）：時鐘恰停在 th+W，期望值取同一個受控時鐘此刻的 wall 時間。
    assert_eq!(rig.clock.mono_ns(), th + w, "到期判定後時鐘不得再被推進");
    let expected_done_at = iso_utc_now(rig.clock.wall_unix_us());
    assert_eq!(
        record.get("done_at"),
        Some(&PyValue::from(expected_done_at.as_str())),
        "done_at 須精確等於到期時刻：{record:?}"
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

/// 建立 READY 的 COM0，並以 `session.console_attach` 掛上 raw owner console；回傳（rig, console 替身, 裝置）。
fn gate_service_rig() -> (ServiceRig, FakeConsoleRef, FakeDevice) {
    let rig = ServiceRig::build_formula_line_quiet_with_pty_console(spec());
    let attach = rig.call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attach.get("ok"), Some(&PyValue::Bool(true)), "{attach:?}");
    assert_eq!(attach.get("interactive_owner"), Some(&PyValue::Bool(true)), "{attach:?}");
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

fn submit_printf(rig: &ServiceRig) -> String {
    let submitted = rig.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"printf X","timeout_s":2.0}"#,
    );
    assert_eq!(submitted.get("ok"), Some(&PyValue::Bool(true)), "{submitted:?}");
    submitted
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("command.submit 回 cmd_id")
        .to_string()
}

/// 推進受控時鐘到絕對時刻 `at`（不得倒退）。
fn advance_to(rig: &ServiceRig, at: u64) {
    let now = rig.clock.mono_ns();
    assert!(at >= now, "時鐘不得倒退：now={now} at={at}");
    rig.clock.advance(Duration::from_nanos(at - now));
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

/// 等閘門到期結束，斷言 BUSY 形狀、done_at 精確等於 `deadline_wall_us` 對應的 wall 時間，並核對 expired META 的
/// 等待區間（開始＝第一次受阻、結束＝到期時刻）。
fn assert_expired_at(
    rig: &ServiceRig,
    cmd_id: &str,
    what: &str,
    blocked_mono: u64,
    deadline_mono: u64,
    deadline_wall_us: i64,
) {
    wait_until("閘門到期後命令結束", || {
        get(rig, cmd_id).get("status") == Some(&PyValue::from("error"))
    });
    let record = get(rig, cmd_id);
    assert_eq!(record.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{what}：{record:?}");
    assert_eq!(record.get("detail"), Some(&reason_detail()), "{what}：{record:?}");
    assert_eq!(record.get("started_at"), Some(&PyValue::Null), "{what}：{record:?}");
    let expected_done_at = iso_utc_now(deadline_wall_us);
    assert_eq!(
        record.get("done_at"),
        Some(&PyValue::from(expected_done_at.as_str())),
        "{what}：done_at 須精確等於到期時刻（不是延後處理的當下）：{record:?}"
    );
    validate_command_record(&record);
    let metas = arbitration_metas(rig, cmd_id);
    assert_eq!(metas.len(), 1, "{what}：恰一筆 arbitration META：{metas:?}");
    let meta = &metas[0];
    assert_eq!(meta.get("outcome"), Some(&PyValue::from("expired")), "{what}：{meta:?}");
    assert_eq!(
        meta.get("wait_started_mono_ns").and_then(PyValue::as_i64),
        Some(blocked_mono as i64),
        "{what}：等待開始＝第一次受阻：{meta:?}"
    );
    assert_eq!(
        meta.get("wait_ended_mono_ns").and_then(PyValue::as_i64),
        Some(deadline_mono as i64),
        "{what}：等待結束＝到期時刻：{meta:?}"
    );
}

/// G34（F04）：到期的處理延後時，done_at 仍精確等於 R6 的到期時刻 `min(最後一次 human TX＋W, 第一次受阻＋Cmax)`。
///
/// 測試台選擇：sw-core 的 `ActorRig` 注入的 `wall_iso` 是固定字串 `wall-rig`，不隨 FakeClock 推進，命令紀錄的 wall
/// 時間在那裡無法觀察；本檔的 `ServiceRig` 走真 `SessionManager` 組裝，命令紀錄的 wall 時間取自 daemon 的受控時鐘
/// （`FakeClock::at(0, 0)`，threaded；mono 與 wall 皆只由測試推進，本列每次推進都是整數微秒）。期望值一律由 human TX
/// 當下讀到的 `rig.clock.wall_unix_us()` 加上到期時刻與該時刻的差計算，不寫死字串。
#[test]
fn i364_expiry_done_at_is_deadline() {
    // W：human TX 在 t0，命令在 t0+1 ms 受阻；時鐘直接推到 t0+11.001 s（actor 的到期計時器在推進後才被處理）。
    {
        let (rig, io, dev) = gate_service_rig();
        let t0 = rig.clock.mono_ns();
        let wall_t0 = rig.clock.wall_unix_us();
        human_key(&rig, &io, &dev, b"vi x\r");
        advance_to(&rig, t0 + MS);
        let cmd_id = submit_printf(&rig);
        let waiting = get(&rig, &cmd_id);
        assert_eq!(waiting.get("status"), Some(&PyValue::from("accepted")), "{waiting:?}");
        advance_to(&rig, t0 + 11 * SEC + MS);
        let w = W.as_nanos() as u64;
        assert_expired_at(&rig, &cmd_id, "W", t0 + MS, t0 + w, wall_t0 + (w / 1_000) as i64);
        assert!(dev.take_tx().is_empty(), "BUSY 命令零 TX");
    }
    // Cmax：human 每 9 s 送一個單鍵直到 t0+63 s；命令在第一次受阻（t0+1 ms）後 60 s 到期，時鐘自 t0+54 s 直接推到
    // t0+63 s，到期在推進後才被處理。
    {
        let (rig, io, dev) = gate_service_rig();
        let t0 = rig.clock.mono_ns();
        let wall_t0 = rig.clock.wall_unix_us();
        human_key(&rig, &io, &dev, b"vi x\r");
        advance_to(&rig, t0 + MS);
        let cmd_id = submit_printf(&rig);
        for k in 1..=6u64 {
            advance_to(&rig, t0 + 9 * k * SEC);
            human_key(&rig, &io, &dev, b"j");
        }
        let waiting = get(&rig, &cmd_id);
        assert_eq!(waiting.get("status"), Some(&PyValue::from("accepted")), "t0+54 s：{waiting:?}");
        advance_to(&rig, t0 + 63 * SEC);
        human_key(&rig, &io, &dev, b"j");
        let cap = 60 * SEC;
        assert_expired_at(
            &rig,
            &cmd_id,
            "Cmax",
            t0 + MS,
            t0 + MS + cap,
            wall_t0 + ((MS + cap) / 1_000) as i64,
        );
        assert!(dev.take_tx().is_empty(), "BUSY 命令零 TX");
    }
}
