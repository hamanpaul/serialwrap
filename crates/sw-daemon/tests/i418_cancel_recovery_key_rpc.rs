//! issue 418：取消執行中的命令後，逾時救援鍵照送——經真 `Service::rpc`（`command.submit`、`command.cancel`、
//! `command.get`、`session.get_state`）與真 `SessionManager` actor（裁決 v053「issue 418」表 A5、A6、A7、A9）。
//!
//! 每列以「取消／不取消」對照：UART 實際收到的位元組、session 狀態、佇列中下一筆的結果、之後新送命令的回應須與
//! 不取消時相同；被取消的命令紀錄維持 `canceled`。時鐘是只由測試推進的 FakeClock；10 秒實時上限只是安全網。
#![cfg(feature = "test-fakes")]
mod support;

use std::time::Duration;

use support::{wait_until, RigSpec, ServiceRig, BY_ID_A, REAL_A};
use sw_pal::fakes::serial::FakeDevice;
use sw_proto::pyjson::{dumps, PyDict, PyValue, RPC_WIRE};

const PROMPT_REPLY: &[u8] = b"^C\r\nroot@t:/# ";
const BANNER: &[u8] = b"U-Boot 2025.01\r\n";

fn yaml(keys: Option<&str>) -> String {
    let keys = keys
        .map(|k| format!("    timeout_recovery_keys: {k}\n"))
        .unwrap_or_default();
    format!(
        "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\n{keys}\
         targets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
    )
}

fn rig(keys: Option<&str>) -> ServiceRig {
    let r = ServiceRig::build(RigSpec {
        yaml: yaml(keys),
        devices: vec![(BY_ID_A.to_string(), REAL_A.to_string())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec!["COM0".to_string()],
    });
    r.settle();
    r
}

fn j(d: &PyDict) -> String {
    dumps(&PyValue::Dict(d.clone()), &RPC_WIRE)
}

fn text(d: &PyDict, k: &str) -> String {
    d.get(k).and_then(PyValue::as_str).unwrap_or("").to_string()
}

fn record(r: &ServiceRig, id: &str) -> PyDict {
    match r
        .call("command.get", &format!(r#"{{"cmd_id":"{id}"}}"#))
        .get("command")
    {
        Some(PyValue::Dict(d)) => d.clone(),
        other => panic!("command.get {id}：{other:?}"),
    }
}

fn done(r: &ServiceRig, id: &str) -> bool {
    !matches!(record(r, id).get("done_at"), None | Some(PyValue::Null))
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn submit(r: &ServiceRig, cmd: &str) -> PyDict {
    r.call(
        "command.submit",
        &format!(r#"{{"selector":"COM0","cmd":"{cmd}","timeout_s":1}}"#),
    )
}

fn submit_ok(r: &ServiceRig, cmd: &str) -> String {
    let resp = submit(r, cmd);
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&resp));
    text(&resp, "cmd_id")
}

fn cancel(r: &ServiceRig, id: &str) {
    let resp = r.call("command.cancel", &format!(r#"{{"cmd_id":"{id}"}}"#));
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&resp));
}

/// 小步推進 FakeClock（每步 100 ms），直到條件成立。
fn advance_until(r: &ServiceRig, what: &str, mut cond: impl FnMut() -> bool) {
    wait_until(what, || {
        // 測試決定性（二）T1／T5：檢查條件與推進之前先等到靜止，取代推進後固定 3 ms 讓出。
        r.settle();
        if cond() {
            return true;
        }
        r.clock.advance(Duration::from_millis(100));
        false
    });
}

fn keys_in(uart: &[u8]) -> Vec<u8> {
    uart.iter()
        .copied()
        .filter(|b| *b == 0x03 || *b == 0x04)
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Cut {
    Never,
    AfterTx,
    AfterFirstKey,
}

struct Run {
    /// 命令 TX 之後 UART 實際收到的位元組。
    uart: Vec<u8>,
    state: String,
    /// 佇列中下一筆的 (status, error_code)。
    next: (String, String),
    /// 被觀察命令的 status。
    rec_status: String,
    /// 收尾後新送命令的 (ok, error_code)。
    later: (bool, String),
}

/// `cat > /etc/x`（1 s 期限）已送上 UART、`echo NEXT` 排隊；依 `cut` 取消後讓期限到，等被觀察命令真正收尾
/// （`is_outstanding` 涵蓋已取消但 worker 尚在執行）與下一筆結束或已送出，再送一筆新命令。
fn run(keys: Option<&str>, cut: Cut, dut: impl FnOnce(&FakeDevice), before_deadline: impl FnOnce(&FakeDevice)) -> Run {
    let r = rig(keys);
    let dev = r.device(REAL_A).clone();
    dut(&dev);
    let mark = dev.tx_len();
    let id = submit_ok(&r, "cat > /etc/x");
    wait_until("命令送上 UART", || dev.tx_since(mark) == b"cat > /etc/x\n");
    let mark = dev.tx_len();
    let next = submit_ok(&r, "echo NEXT");
    before_deadline(&dev);
    match cut {
        Cut::Never => {}
        Cut::AfterTx => cancel(&r, &id),
        Cut::AfterFirstKey => {
            advance_until(&r, "第一個救援鍵送上 UART", || {
                !keys_in(&dev.tx_since(mark)).is_empty()
            });
            assert_eq!(keys_in(&dev.tx_since(mark)), vec![0x03], "取消前只能送出第一個救援鍵");
            cancel(&r, &id);
        }
    }
    advance_until(&r, "被觀察命令收尾", || !r.registry.is_outstanding(&id));
    advance_until(&r, "下一筆命令結束或已送出", || {
        done(&r, &next) || contains(&dev.tx_since(mark), b"echo NEXT")
    });
    let state = r
        .session("COM0")
        .map(|s| text(&s, "state"))
        .unwrap_or_default();
    let next_rec = record(&r, &next);
    let rec = record(&r, &id);
    let later = submit(&r, "echo LATER");
    let later_ok = later.get("ok") == Some(&PyValue::Bool(true));
    if later_ok {
        let later_id = text(&later, "cmd_id");
        advance_until(&r, "新命令結束或已送出", || {
            done(&r, &later_id) || contains(&dev.tx_since(mark), b"echo LATER")
        });
    } else {
        // 測試決定性（二）T5：以靜止判定取代固定 50 ms 的負向等待。
        r.settle();
    }
    let uart = dev.tx_since(mark);
    eprintln!(
        "[418 rpc cut={cut:?}] uart={:?} state={state} next={}/{} rec={} later={}",
        String::from_utf8_lossy(&uart),
        text(&next_rec, "status"),
        text(&next_rec, "error_code"),
        text(&rec, "status"),
        j(&later),
    );
    Run {
        uart,
        state,
        next: (text(&next_rec, "status"), text(&next_rec, "error_code")),
        rec_status: text(&rec, "status"),
        later: (later_ok, text(&later, "error_code")),
    }
}

fn assert_same_as_control(row: &str, cancel: &Run, control: &Run) {
    assert_eq!(
        keys_in(&cancel.uart),
        keys_in(&control.uart),
        "{row}：救援鍵須與不取消相同：取消 uart={:?}，不取消 uart={:?}",
        String::from_utf8_lossy(&cancel.uart),
        String::from_utf8_lossy(&control.uart)
    );
    assert_eq!(
        contains(&cancel.uart, b"echo NEXT"),
        contains(&control.uart, b"echo NEXT"),
        "{row}：下一筆是否送上 UART 須與不取消相同：{:?}",
        String::from_utf8_lossy(&cancel.uart)
    );
    assert_eq!(cancel.state, control.state, "{row}：session 狀態須與不取消相同");
    assert_eq!(cancel.next, control.next, "{row}：佇列中下一筆的結果須與不取消相同");
    assert_eq!(cancel.later, control.later, "{row}：之後新送命令的回應須與不取消相同");
    assert_eq!(cancel.rec_status, "canceled", "{row}：被取消的命令紀錄維持 canceled");
}

/// A5：救援鍵有效 → 送鍵、留 READY、沖刷佇列；之後的命令照常受理。
#[test]
fn i418_rpc_a5_cancel_running_recoverable_sends_key_and_flushes_queue() {
    let dut = |dev: &FakeDevice| dev.on_tx_reply(b"\x03", PROMPT_REPLY);
    let control = run(None, Cut::Never, dut, |_| {});
    let cancelled = run(None, Cut::AfterTx, dut, |_| {});
    assert!(control.uart.starts_with(b"\x03"), "A5 對照：{:?}", control.uart);
    assert!(!contains(&control.uart, b"echo NEXT"), "A5 對照：佇列已沖刷");
    assert_eq!(control.state, "READY");
    assert_eq!(control.next, ("error".into(), "FLUSHED_BY_RECOVERY".into()));
    assert!(control.later.0, "A5 對照：留 READY，新命令照常受理");
    assert!(
        cancelled.uart.starts_with(b"\x03") && !contains(&cancelled.uart, b"echo NEXT"),
        "A5：取消後仍須先送救援鍵，下一筆不得送進仍在執行的程式：{:?}",
        String::from_utf8_lossy(&cancelled.uart)
    );
    assert_same_as_control("A5", &cancelled, &control);
}

/// A6：救援鍵無效 → 送鍵、轉 ATTACHED；之後的命令回 `SESSION_NOT_READY` 且不送出。
#[test]
fn i418_rpc_a6_cancel_running_unrecoverable_sends_key_and_goes_attached() {
    let control = run(None, Cut::Never, |_| {}, |_| {});
    let cancelled = run(None, Cut::AfterTx, |_| {}, |_| {});
    assert!(control.uart.starts_with(b"\x03"), "A6 對照：{:?}", control.uart);
    assert_eq!(control.state, "ATTACHED");
    assert_eq!(control.next, ("error".into(), "FLUSHED_BY_RECOVERY".into()));
    assert_eq!(control.later, (false, "SESSION_NOT_READY".into()));
    assert!(
        cancelled.uart.starts_with(b"\x03"),
        "A6：取消後仍須送救援鍵：{:?}",
        String::from_utf8_lossy(&cancelled.uart)
    );
    assert!(!contains(&cancelled.uart, b"echo LATER"), "A6：SESSION_NOT_READY 的命令不得送出");
    assert_same_as_control("A6", &cancelled, &control);
}

/// A7：第一鍵之後、第二鍵之前取消 → 照送第二鍵（第二鍵救回 → 留 READY、沖刷佇列）。
#[test]
fn i418_rpc_a7_cancel_between_keys_still_sends_second_key() {
    let keys = Some("[CTRL_C, CTRL_D]");
    let dut = |dev: &FakeDevice| dev.on_tx_reply(b"\x04", PROMPT_REPLY);
    let control = run(keys, Cut::Never, dut, |_| {});
    let cancelled = run(keys, Cut::AfterFirstKey, dut, |_| {});
    assert!(control.uart.starts_with(b"\x03\x04"), "A7 對照：{:?}", control.uart);
    assert_eq!(control.state, "READY");
    assert!(
        cancelled.uart.starts_with(b"\x03\x04"),
        "A7：第一鍵後取消，第二鍵照送：{:?}",
        String::from_utf8_lossy(&cancelled.uart)
    );
    assert_same_as_control("A7", &cancelled, &control);
}

/// A9：開機靜默窗期間到期 → 不送鍵、轉 ATTACHED；之後的命令回 `SESSION_NOT_READY`。
#[test]
fn i418_rpc_a9_boot_quiet_at_deadline_goes_attached() {
    let banner = |dev: &FakeDevice| {
        // 測試決定性（二）T5：之後的 advance_until 在推進前等到靜止（reader 已讀完 banner 並交付），取代固定 30 ms。
        dev.push_rx(BANNER);
    };
    let control = run(None, Cut::Never, |_| {}, banner);
    let cancelled = run(None, Cut::AfterTx, |_| {}, banner);
    assert!(keys_in(&control.uart).is_empty(), "A9 對照：靜默窗內不送鍵");
    assert_eq!(control.state, "ATTACHED");
    assert_eq!(control.later, (false, "SESSION_NOT_READY".into()));
    assert_eq!(cancelled.state, "ATTACHED", "A9：取消後靜默窗內到期仍轉 ATTACHED");
    assert_same_as_control("A9", &cancelled, &control);
}
