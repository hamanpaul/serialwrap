//! issue 418：取消執行中的命令後，逾時救援鍵照送（裁決 v053「issue 418」表 A1～A11）。
//!
//! 救援鍵使用自己的 op id，不受該命令的取消影響（恢復 Python 0.4.x 的語意）。每列以「取消／不取消」對照：
//! UART 實際收到的位元組、救援鍵序列、session 狀態、佇列中下一筆的結果須與不取消時相同；被取消的命令紀錄每列都
//! 維持 `canceled`。取消照 daemon `command.cancel` 的順序：先改登錄表紀錄，再通知 actor
//! （`SessionRequest::CancelQueued`，見 `sw-daemon/src/service.rs`）。

#![cfg(feature = "test-fakes")]

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use crossbeam_channel::bounded;
use support::*;
use sw_core::arbiter::CommandRegistry;
use sw_core::mailbox::ControlEvent;
use sw_core::session_core::SessionRequest;
use sw_pal::fakes::serial::FakeWriteStep;
use sw_pal::traits::Clock;
use sw_proto::pyjson::{PyDict, PyValue};

const PROMPT_REPLY: &[u8] = b"^C\r\nroot@t:/# ";
const BANNER: &[u8] = b"U-Boot 2025.01\r\n";

fn profile(keys: Option<&str>) -> String {
    let keys = keys
        .map(|k| format!("    timeout_recovery_keys: {k}\n"))
        .unwrap_or_default();
    format!(
        "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\n{keys}\
         targets:\n  - {{com: COM0, profile: t, act_no: 1, alias: t+1, device_by_id: /s/by-id/usb-A}}\n"
    )
}

fn text(d: &PyDict, k: &str) -> String {
    d.get(k).and_then(PyValue::as_str).unwrap_or("").to_string()
}

fn is_done(h: &ActorRig, id: &str) -> bool {
    !matches!(h.command_get(id).get("done_at"), None | Some(PyValue::Null))
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn wal_tx_has(h: &ActorRig, payload: &[u8]) -> bool {
    h.wal_tx_payloads().iter().any(|p| p.as_slice() == payload)
}

/// 救援鍵在 WAL TX 的出現順序（只取 `\x03`／`\x04` 單 byte 列）。
fn recovery_keys_sent(h: &ActorRig) -> Vec<u8> {
    h.wal_tx_payloads()
        .into_iter()
        .filter(|p| p.as_slice() == b"\x03" || p.as_slice() == b"\x04")
        .map(|p| p[0])
        .collect()
}

fn state_of(h: &ActorRig) -> String {
    text(&h.get_state(), "state")
}

/// 小步推進 FakeClock（每步 100 ms），直到條件成立。
fn advance_until(h: &ActorRig, what: &str, mut cond: impl FnMut(&ActorRig) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !cond(h) {
        assert!(Instant::now() < deadline, "等待逾時：{what}");
        h.advance(Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// daemon `command.cancel` 的順序：先改登錄表紀錄（`canceled`），再通知 actor 移出佇列／撤銷前景 op。
fn cancel(h: &ActorRig, reg: &CommandRegistry, id: &str) {
    let rec = reg.cancel(id, "wall-rig");
    assert_eq!(rec.get("ok"), Some(&PyValue::Bool(true)), "{rec:?}");
    let resp = h.request(SessionRequest::CancelQueued {
        cmd_id: id.to_string(),
    });
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
}

/// 推進到第一個救援鍵送出即停（最多多推 100 ms；第二鍵還要再等 1 s）。
fn step_until_first_key(h: &ActorRig) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while recovery_keys_sent(h).is_empty() {
        assert!(Instant::now() < deadline, "等待逾時：第一個救援鍵 TX");
        h.advance(Duration::from_millis(100));
        let settle = Instant::now() + Duration::from_millis(200);
        while recovery_keys_sent(h).is_empty() && Instant::now() < settle {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    assert_eq!(recovery_keys_sent(h), vec![0x03], "取消前只能送出第一個救援鍵");
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Cut {
    /// 不取消（對照組）。
    Never,
    /// 命令送完之後、期限之前取消。
    AfterTx,
    /// 第一個救援鍵之後、第二個之前取消。
    AfterFirstKey,
}

struct Run {
    h: ActorRig,
    /// 命令 TX 之後 UART 實際收到的位元組。
    uart: Vec<u8>,
    keys: Vec<u8>,
    state: String,
    /// 佇列中下一筆的 (status, error_code)。
    next: (String, String),
    /// 被觀察命令的 (status, error_code)。
    rec: (String, String),
}

impl Run {
    fn next_text_sent(&self) -> bool {
        contains(&self.uart, b"echo NEXT")
    }
}

/// `cat`（1 s 期限）已送出、`echo NEXT` 排隊；依 `cut` 取消後讓期限到，等被觀察命令的 op 真正收尾
/// （`is_outstanding` 涵蓋「已取消但 worker 尚在執行」）與下一筆結束或已送出。`dut` 在送出命令前安裝板端回應；
/// `after_cut` 在取消點之後（不取消時在同一時點）、期限之前執行。
fn run(
    profile: &str,
    cut: Cut,
    dut: impl FnOnce(&ActorRig),
    after_cut: impl FnOnce(&ActorRig),
) -> Run {
    let h = ActorRig::new(profile).ready();
    let reg: Arc<CommandRegistry> = h.op_ctx_for_test().registry.clone();
    dut(&h);
    let id = h.submit_with("cat", |r| r.timeout_s = 1.0);
    h.wait_for("命令 TX 寫出", |h| wal_tx_has(h, b"cat\n"));
    let mark = h.dev.tx_len();
    let next = h.submit_with("echo NEXT", |r| r.timeout_s = 1.0);
    match cut {
        Cut::Never => {}
        Cut::AfterTx => cancel(&h, &reg, &id),
        Cut::AfterFirstKey => {
            step_until_first_key(&h);
            cancel(&h, &reg, &id);
        }
    }
    after_cut(&h);
    advance_until(&h, "被觀察命令的前景 op 收尾", |_| !reg.is_outstanding(&id));
    advance_until(&h, "下一筆命令結束或已送出", |h| {
        is_done(h, &next) || contains(&h.dev.tx_since(mark), b"echo NEXT")
    });
    let uart = h.dev.tx_since(mark);
    let keys = recovery_keys_sent(&h);
    let state = state_of(&h);
    let next_rec = h.command_get(&next);
    let rec = h.command_get(&id);
    eprintln!(
        "[418 cut={cut:?}] uart={:?} keys={keys:?} state={state} next={}/{} rec={}/{}",
        String::from_utf8_lossy(&uart),
        text(&next_rec, "status"),
        text(&next_rec, "error_code"),
        text(&rec, "status"),
        text(&rec, "error_code"),
    );
    Run {
        uart,
        keys,
        state,
        next: (text(&next_rec, "status"), text(&next_rec, "error_code")),
        rec: (text(&rec, "status"), text(&rec, "error_code")),
        h,
    }
}

/// 取消與不取消的可觀察結果相同（UART 是否送出下一筆、救援鍵、狀態、佇列下一筆）；取消者紀錄為 `canceled`。
fn assert_same_as_control(row: &str, cancel: &Run, control: &Run) {
    assert_eq!(cancel.keys, control.keys, "{row}：救援鍵序列須與不取消相同");
    assert_eq!(
        cancel.next_text_sent(),
        control.next_text_sent(),
        "{row}：下一筆是否送上 UART 須與不取消相同：取消 uart={:?}，不取消 uart={:?}",
        String::from_utf8_lossy(&cancel.uart),
        String::from_utf8_lossy(&control.uart)
    );
    assert_eq!(cancel.state, control.state, "{row}：session 狀態須與不取消相同");
    assert_eq!(cancel.next, control.next, "{row}：佇列中下一筆的結果須與不取消相同");
    assert_eq!(cancel.rec.0, "canceled", "{row}：被取消的命令紀錄維持 canceled");
}

/// 救援鍵的 op 隨命令 op 一併結算：收尾後 TX 帳本沒有殘留的 op。
fn assert_ledger_settled(row: &str, run: &Run) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while run.h.tx_ledger_gauge().live_ops != 0 {
        assert!(
            Instant::now() < deadline,
            "{row}：TX 帳本未收斂（救援鍵的 op 未結算）：{:?}",
            run.h.tx_ledger_gauge()
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(run.h.tx_ledger_gauge().settle_dropped, 0, "{row}：settle 不得遺失");
}

/// 轉 ATTACHED 之後新送的命令回 `SESSION_NOT_READY` 且零 TX。
fn assert_later_submit_not_ready(row: &str, h: &ActorRig) {
    let before = h.dev.tx_len();
    let resp = h.request(SessionRequest::Submit(agent_submit("echo LATER")));
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(false)), "{row}：{resp:?}");
    assert_eq!(text(&resp, "error_code"), "SESSION_NOT_READY", "{row}：{resp:?}");
    std::thread::sleep(Duration::from_millis(50));
    assert!(
        !contains(&h.dev.tx_since(before), b"echo LATER"),
        "{row}：SESSION_NOT_READY 的命令不得送上 UART"
    );
}

// ───────────────────────────── A1～A4（不變） ─────────────────────────────

/// A1：還在佇列時取消 → 零 TX，紀錄 `canceled`；前一筆正常收尾後佇列照常運作。
#[test]
fn i418_a1_cancel_queued_zero_tx() {
    let h = ActorRig::new(&profile(None)).ready();
    let reg = h.op_ctx_for_test().registry.clone();
    let first = h.submit_with("cat", |r| r.timeout_s = 5.0);
    h.wait_for("第一筆 TX 寫出", |h| wal_tx_has(h, b"cat\n"));
    let mark = h.dev.tx_len();
    let queued = h.submit_with("echo QUEUED", |r| r.timeout_s = 1.0);
    cancel(&h, &reg, &queued);
    h.inject_rx(b"\r\nroot@t:/# ");
    h.wait_for("第一筆正常收尾", |_| !reg.is_outstanding(&first));
    h.dev.on_tx_reply(b"echo AFTER\n", b"AFTER\r\nroot@t:/# ");
    let after = h.submit_with("echo AFTER", |r| r.timeout_s = 1.0);
    h.wait_for("後續命令完成", |h| is_done(h, &after));

    let uart = h.dev.tx_since(mark);
    assert!(!contains(&uart, b"echo QUEUED"), "A1：佇列中取消的命令零 TX：{uart:?}");
    assert_eq!(uart, b"echo AFTER\n".to_vec(), "A1：UART 只收到後續命令");
    assert_eq!(text(&h.command_get(&queued), "status"), "canceled");
    assert_eq!(text(&h.command_get(&first), "status"), "done");
    assert_eq!(text(&h.command_get(&after), "status"), "done");
    assert!(recovery_keys_sent(&h).is_empty(), "A1：不送救援鍵");
    assert_eq!(state_of(&h), "READY");
}

/// A2：已出列、尚未交 OS 時取消 → 零 TX；佇列中的下一筆照常送出。
#[test]
fn i418_a2_cancel_dequeued_before_os_zero_tx() {
    let h = ActorRig::new(&profile(None)).ready();
    let reg = h.op_ctx_for_test().registry.clone();
    let mark = h.dev.tx_len();
    h.dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let id = h.submit_with("echo A2", |r| r.timeout_s = 1.0);
    assert!(h.dev.wait_paused(Duration::from_secs(5)), "命令 TX 應停在交 OS 前");
    h.dev.on_tx_reply(b"echo NEXT\n", b"NEXT\r\nroot@t:/# ");
    let next = h.submit_with("echo NEXT", |r| r.timeout_s = 1.0);
    cancel(&h, &reg, &id);
    h.dev.release_pause();
    h.wait_for("取消的命令收尾", |_| !reg.is_outstanding(&id));
    h.wait_for("下一筆完成", |h| is_done(h, &next));

    let uart = h.dev.tx_since(mark);
    assert_eq!(uart, b"echo NEXT\n".to_vec(), "A2：取消的命令零 TX，只送下一筆：{uart:?}");
    assert_eq!(text(&h.command_get(&id), "status"), "canceled");
    assert_eq!(text(&h.command_get(&next), "status"), "done");
    assert!(recovery_keys_sent(&h).is_empty(), "A2：不送救援鍵");
    assert_eq!(state_of(&h), "READY");
}

/// A3：命令送到一半時取消 → 尾段不送、寫 `command_aborted_in_flight`（`COMMAND_ABORTED_IN_FLIGHT`）；不送救援鍵。
#[test]
fn i418_a3_cancel_mid_send_drops_tail() {
    let h = ActorRig::new(&profile(None)).ready();
    let reg = h.op_ctx_for_test().registry.clone();
    let mark = h.dev.tx_len();
    let submits = h.dev.os_submits();
    h.dev.script_write(vec![FakeWriteStep::AcceptThenWouldBlock(3)]);
    let id = h.submit_with("echo hello", |r| r.timeout_s = 1.0);
    assert!(h.dev.wait_paused(Duration::from_secs(5)), "命令 TX 未進入 gate 外等待");
    cancel(&h, &reg, &id);
    h.dev.release_pause();
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.dev.os_submits() == submits {
        assert!(Instant::now() < deadline, "首段未提交");
        std::thread::sleep(Duration::from_millis(5));
    }
    h.wait_for("取消的命令收尾", |_| !reg.is_outstanding(&id));
    h.wait_for("中止 META 寫出", |h| {
        h.wal_meta_events()
            .iter()
            .any(|m| text(m, "event") == "command_aborted_in_flight")
    });

    assert_eq!(h.dev.tx_since(mark), b"ech".to_vec(), "A3：撤銷後尾段不得再交 OS");
    let meta = h
        .wal_meta_events()
        .into_iter()
        .find(|m| text(m, "event") == "command_aborted_in_flight")
        .expect("command_aborted_in_flight META");
    assert_eq!(text(&meta, "tx_outcome"), "partial", "{meta:?}");
    assert_eq!(text(&h.command_get(&id), "status"), "canceled");
    assert!(recovery_keys_sent(&h).is_empty(), "A3：不送救援鍵");
    assert_eq!(state_of(&h), "READY");
}

/// A4：已送完，期限前自己回到 prompt → 正常釋放（下一筆照常送出），與不取消相同。
#[test]
fn i418_a4_cancel_then_prompt_before_deadline_releases_normally() {
    let dut = |h: &ActorRig| h.dev.on_tx_reply(b"echo NEXT\n", b"NEXT\r\nroot@t:/# ");
    let back_to_prompt = |h: &ActorRig| h.inject_rx(b"\r\nroot@t:/# ");
    let control = run(&profile(None), Cut::Never, dut, back_to_prompt);
    let cancelled = run(&profile(None), Cut::AfterTx, dut, back_to_prompt);
    for (row, r) in [("A4 不取消", &control), ("A4 取消", &cancelled)] {
        assert!(r.keys.is_empty(), "{row}：不送救援鍵");
        assert!(r.uart.starts_with(b"echo NEXT\n"), "{row}：下一筆照常送出：{:?}", r.uart);
        assert_eq!(r.state, "READY", "{row}");
    }
    assert_eq!(control.rec.0, "done");
    assert_same_as_control("A4", &cancelled, &control);
}

/// 只推進受控時鐘到 `at` 並送一次 Tick。
fn advance_to(h: &ActorRig, at: u64) {
    let now = h.clock.mono_ns();
    assert!(at >= now, "時鐘不得倒退：now={now}、at={at}");
    h.clock.advance(Duration::from_nanos(at - now));
    h.send_control(ControlEvent::Tick);
}

/// 產品 Q（115200 約 55.6 ms）、時鐘只由測試推進：命令送完後於期限前 10 ms 回到 prompt，
/// 推進到期限 D 當下候選仍未滿 Q（期限優先）。`cut` 為 `AfterTx` 時於回到 prompt 之前取消。
fn run_candidate_under_q_at_deadline(cut: Cut) -> Run {
    const MS: u64 = 1_000_000;
    let h = ActorRig::product_line_quiet_controlled(&profile(None)).ready_with_prompt(b"root@t:/# ");
    assert_eq!(h.rx.line_quiet_override_for_test(), None, "本列使用產品 Q");
    let reg: Arc<CommandRegistry> = h.op_ctx_for_test().registry.clone();
    let (entered_tx, entered) = bounded(1);
    h.rx.set_snapshot_wait_enter_hook_for_test(Some(Arc::new(move || {
        let _ = entered_tx.send(());
    })));
    let id = h.submit_with("printf X", |r| r.timeout_s = 1.0);
    entered.recv_timeout(Duration::from_secs(10)).expect("命令已送出、完成等待已開始");
    h.rx.set_snapshot_wait_enter_hook_for_test(None);
    // 時鐘不會自行前進：期限 D＝完成等待開始的時刻＋1 s。
    let t0 = h.clock.mono_ns();
    let deadline = t0 + 1_000 * MS;
    let mark = h.dev.tx_len();
    let next = h.submit_with("echo NEXT", |r| r.timeout_s = 1.0);
    if cut == Cut::AfterTx {
        cancel(&h, &reg, &id);
    }
    advance_to(&h, deadline - 10 * MS);
    // RX 時間戳取注入當下的受控時鐘（D−10 ms）；再送一次 Tick 讓等待者在未滿 Q 時評估過。
    h.inject_rx_reader_processed(b"printf X\r\nX\r\nroot@t:/# ");
    h.send_control(ControlEvent::Tick);
    std::thread::sleep(Duration::from_millis(50));
    assert!(reg.is_outstanding(&id), "未滿 Q 前命令不得結束：{:?}", h.command_get(&id));
    advance_to(&h, deadline);
    advance_until(&h, "被觀察命令的前景 op 收尾", |_| !reg.is_outstanding(&id));
    advance_until(&h, "下一筆命令結束或已送出", |h| {
        is_done(h, &next) || contains(&h.dev.tx_since(mark), b"echo NEXT")
    });
    let uart = h.dev.tx_since(mark);
    let keys = recovery_keys_sent(&h);
    let state = state_of(&h);
    let next_rec = h.command_get(&next);
    let rec = h.command_get(&id);
    eprintln!(
        "[418 under-Q cut={cut:?}] uart={:?} keys={keys:?} state={state} next={}/{} rec={}/{}/{}",
        String::from_utf8_lossy(&uart),
        text(&next_rec, "status"),
        text(&next_rec, "error_code"),
        text(&rec, "status"),
        text(&rec, "error_code"),
        text(&rec, "recovery_action"),
    );
    Run {
        uart,
        keys,
        state,
        next: (text(&next_rec, "status"), text(&next_rec, "error_code")),
        rec: (text(&rec, "status"), text(&rec, "error_code")),
        h,
    }
}

/// A4 邊界：已送完、期限前回到 prompt，但期限到時候選仍未滿 Q。不取消時以期限結算
/// （`PROMPT_TIMEOUT`、`recovery_action=NONE`、不送救援鍵、留 READY、佇列不沖刷）；
/// 取消只影響決策記號，結果須與不取消相同，不得因救援鍵改用新 op 而改走救援路徑。
#[test]
fn i418_a4_candidate_under_q_at_deadline_same_as_uncancelled() {
    let control = run_candidate_under_q_at_deadline(Cut::Never);
    let cancelled = run_candidate_under_q_at_deadline(Cut::AfterTx);
    assert_eq!(control.rec, ("error".into(), "PROMPT_TIMEOUT".into()), "A4 邊界對照");
    assert!(control.keys.is_empty(), "A4 邊界對照：期限優先，不送救援鍵");
    assert_eq!(control.state, "READY", "A4 邊界對照：留 READY");
    assert!(control.next_text_sent(), "A4 邊界對照：佇列不沖刷，下一筆照常送出");
    assert!(cancelled.keys.is_empty(), "A4 邊界：取消後仍不送救援鍵");
    assert_same_as_control("A4 邊界", &cancelled, &control);
    // 下一筆仍在執行（它的 op 尚未結算）；讓它完成後再查帳本沒有殘留。
    let h = &cancelled.h;
    let next = h
        .op_ctx_for_test()
        .registry
        .records_for_test()
        .into_iter()
        .find(|r| text(r, "command") == "echo NEXT")
        .map(|r| text(&r, "cmd_id"))
        .expect("下一筆的命令紀錄");
    h.inject_rx_reader_processed(b"echo NEXT\r\nNEXT\r\nroot@t:/# ");
    advance_until(h, "下一筆完成", |h| is_done(h, &next));
    assert_eq!(text(&h.command_get(&next), "status"), "done", "{:?}", h.command_get(&next));
    assert_ledger_settled("A4 邊界", &cancelled);
}

// ───────────────────────────── A5～A7 ─────────────────────────────

/// A5：已送完，期限到仍在跑，救援鍵有效 → 送鍵、留 READY、沖刷佇列。
#[test]
fn i418_a5_cancel_running_recoverable_sends_key_and_flushes_queue() {
    let dut = |h: &ActorRig| h.dev.on_tx_reply(b"\x03", PROMPT_REPLY);
    let control = run(&profile(None), Cut::Never, dut, |_| {});
    let cancelled = run(&profile(None), Cut::AfterTx, dut, |_| {});
    assert_eq!(control.uart, b"\x03".to_vec(), "A5 對照：只送救援鍵");
    assert_eq!(control.state, "READY");
    assert_eq!(control.next, ("error".into(), "FLUSHED_BY_RECOVERY".into()));
    assert_eq!(
        cancelled.uart,
        b"\x03".to_vec(),
        "A5：取消後仍須送救援鍵，下一筆不得送進仍在執行的程式"
    );
    assert_same_as_control("A5", &cancelled, &control);
    assert_ledger_settled("A5", &cancelled);
}

/// A6：已送完，期限到仍在跑，救援鍵無效 → 送鍵、轉 ATTACHED；之後的命令回 `SESSION_NOT_READY`。
#[test]
fn i418_a6_cancel_running_unrecoverable_sends_key_and_goes_attached() {
    let control = run(&profile(None), Cut::Never, |_| {}, |_| {});
    let cancelled = run(&profile(None), Cut::AfterTx, |_| {}, |_| {});
    assert!(control.uart.starts_with(b"\x03"), "A6 對照：先送救援鍵：{:?}", control.uart);
    assert_eq!(control.state, "ATTACHED");
    assert_eq!(control.next, ("error".into(), "FLUSHED_BY_RECOVERY".into()));
    assert!(
        cancelled.uart.starts_with(b"\x03") && !cancelled.next_text_sent(),
        "A6：取消後仍須送救援鍵，下一筆不得送出：{:?}",
        String::from_utf8_lossy(&cancelled.uart)
    );
    assert_same_as_control("A6", &cancelled, &control);
    assert_later_submit_not_ready("A6 不取消", &control.h);
    assert_later_submit_not_ready("A6 取消", &cancelled.h);
}

/// A7：第一鍵之後、第二鍵之前取消 → 照送第二鍵（第二鍵救回 → 留 READY、沖刷佇列）。
#[test]
fn i418_a7_cancel_between_keys_still_sends_second_key() {
    let keys = profile(Some("[CTRL_C, CTRL_D]"));
    let dut = |h: &ActorRig| h.dev.on_tx_reply(b"\x04", PROMPT_REPLY);
    let control = run(&keys, Cut::Never, dut, |_| {});
    let cancelled = run(&keys, Cut::AfterFirstKey, dut, |_| {});
    assert_eq!(control.uart, b"\x03\x04".to_vec(), "A7 對照");
    assert_eq!(control.state, "READY");
    assert_eq!(
        cancelled.keys,
        vec![0x03, 0x04],
        "A7：第一鍵後取消，第二鍵照送"
    );
    assert_eq!(cancelled.uart, b"\x03\x04".to_vec());
    assert_same_as_control("A7", &cancelled, &control);
    assert_ledger_settled("A7", &cancelled);
}

// ───────────────────────────── A8～A11 ─────────────────────────────

/// A8：`timeout_recovery_keys: []` → 不送鍵、轉 ATTACHED（不變）。
#[test]
fn i418_a8_empty_keys_sends_nothing_and_goes_attached() {
    let keys = profile(Some("[]"));
    let control = run(&keys, Cut::Never, |_| {}, |_| {});
    let cancelled = run(&keys, Cut::AfterTx, |_| {}, |_| {});
    assert!(control.keys.is_empty());
    assert_eq!(control.state, "ATTACHED");
    assert_same_as_control("A8", &cancelled, &control);
    assert_later_submit_not_ready("A8 取消", &cancelled.h);
}

/// A9：開機靜默窗期間到期 → 不送鍵、轉 ATTACHED（取消前後相同；靜默查核照舊套用在救援鍵上）。
#[test]
fn i418_a9_boot_quiet_at_deadline_sends_nothing_and_goes_attached() {
    let banner = |h: &ActorRig| h.inject_rx(BANNER);
    let control = run(&profile(None), Cut::Never, |_| {}, banner);
    let cancelled = run(&profile(None), Cut::AfterTx, |_| {}, banner);
    assert!(control.keys.is_empty(), "A9 對照：靜默窗內不送鍵");
    assert_eq!(control.state, "ATTACHED");
    assert!(cancelled.keys.is_empty(), "A9：靜默窗內不送鍵");
    assert_eq!(cancelled.state, "ATTACHED", "A9：取消後靜默窗內到期仍轉 ATTACHED");
    assert_same_as_control("A9", &cancelled, &control);
    assert_later_submit_not_ready("A9 取消", &cancelled.h);
}

/// A7＋A9：第一鍵之後取消，第一鍵引出 boot banner → 第二鍵被靜默擋下、轉 ATTACHED（靜默查核在取消後照舊）。
#[test]
fn i418_a9_quiet_after_first_key_blocks_second_key_even_when_cancelled() {
    let keys = profile(Some("[CTRL_C, CTRL_D]"));
    let dut = |h: &ActorRig| h.dev.on_tx_reply(b"\x03", BANNER);
    let control = run(&keys, Cut::Never, dut, |_| {});
    let cancelled = run(&keys, Cut::AfterFirstKey, dut, |_| {});
    assert_eq!(control.keys, vec![0x03]);
    assert_eq!(control.state, "ATTACHED");
    assert_eq!(cancelled.state, "ATTACHED", "A9：靜默擋下第二鍵後轉 ATTACHED");
    assert_same_as_control("A9（第一鍵後）", &cancelled, &control);
}

/// A10：期限前 detach／release／shutdown → 中止，不送救援鍵（不變）。
#[test]
fn i418_a10_stop_before_deadline_aborts_without_keys() {
    type Trigger = fn(&ActorRig);
    let triggers: [(&str, Trigger); 3] = [
        ("detach", |h| {
            let resp = h.request(SessionRequest::Clear);
            assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
        }),
        ("release", |h| {
            let rx = h.request_async(SessionRequest::Release {
                source: "agent".into(),
                reason: PyValue::Null,
            });
            let resp = rx
                .recv_timeout(Duration::from_secs(5))
                .expect("release 應回覆")
                .expect("release 應回字典");
            assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
        }),
        ("shutdown", |h| {
            let (reply, done) = bounded(1);
            h.send_control(ControlEvent::Shutdown { reply });
            let _ = done.recv_timeout(Duration::from_secs(5)).expect("shutdown 應回覆");
        }),
    ];
    for (name, trigger) in triggers {
        for cut in [Cut::Never, Cut::AfterTx] {
            let h = ActorRig::new(&profile(None)).ready();
            let reg = h.op_ctx_for_test().registry.clone();
            let id = h.submit_with("cat", |r| r.timeout_s = 1.0);
            h.wait_for("命令 TX 寫出", |h| wal_tx_has(h, b"cat\n"));
            let mark = h.dev.tx_len();
            if cut == Cut::AfterTx {
                cancel(&h, &reg, &id);
            }
            trigger(&h);
            // 越過原期限（1 s）與救援鍵的 prompt 等待；停止後 actor 可能已結束，只推時鐘不做同步 RPC。
            for _ in 0..30 {
                h.clock.advance(Duration::from_millis(100));
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(150));
            let uart = h.dev.tx_since(mark);
            assert!(
                !uart.contains(&0x03) && !uart.contains(&0x04),
                "A10 {name} cut={cut:?}：期限前停止不得送救援鍵：{uart:?}"
            );
            if cut == Cut::AfterTx {
                assert_eq!(text(&h.command_get(&id), "status"), "canceled", "A10 {name}");
            }
        }
    }
}

/// 第一鍵之後 detach（clear 後自動 reattach）：取消與不取消相同（第二鍵不送、佇列結果相同）；
/// 重新 READY 之後 TX 帳本沒有殘留 op（救援 op 沒有卡在舊世代）。
fn run_detach_after_first_key(cut: Cut) -> Run {
    let h = ActorRig::new(&profile(Some("[CTRL_C, CTRL_D]"))).ready();
    let reg: Arc<CommandRegistry> = h.op_ctx_for_test().registry.clone();
    let id = h.submit_with("cat", |r| r.timeout_s = 1.0);
    h.wait_for("命令 TX 寫出", |h| wal_tx_has(h, b"cat\n"));
    let mark = h.dev.tx_len();
    let next = h.submit_with("echo NEXT", |r| r.timeout_s = 1.0);
    step_until_first_key(&h);
    if cut == Cut::AfterFirstKey {
        cancel(&h, &reg, &id);
    }
    // reattach 的登入探測 `\n` 接在第一鍵之後成為同一行，以累積 TX 觸發 prompt 回應。
    h.dev.on_tx_reply(b"\x03\n", b"root@t:/# ");
    let resp = h.request(SessionRequest::Clear);
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    // 先取消再 clear 時，登錄表的在途指標不會清除（既有行為：clear 的中止收尾遇到已 canceled 的紀錄即返回；
    // 期限前取消再 clear、不經救援鍵時亦同），故這裡不等 `is_outstanding`，改等下一筆結束與 reattach 回到 READY。
    advance_until(&h, "下一筆命令結束", |h| is_done(h, &next));
    advance_until(&h, "clear 後重新 READY", |h| state_of(h) == "READY");
    // 越過第二鍵原本的送出時點（第一鍵之後 1 s）。
    for _ in 0..20 {
        h.advance(Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(2));
    }
    let keys = recovery_keys_sent(&h);
    let uart = h.dev.tx_since(mark);
    let state = state_of(&h);
    let next_rec = h.command_get(&next);
    let rec = h.command_get(&id);
    eprintln!(
        "[418 detach cut={cut:?}] uart={:?} keys={keys:?} state={state} next={}/{} rec={}/{}",
        String::from_utf8_lossy(&uart),
        text(&next_rec, "status"),
        text(&next_rec, "error_code"),
        text(&rec, "status"),
        text(&rec, "error_code"),
    );
    Run {
        uart,
        keys,
        state,
        next: (text(&next_rec, "status"), text(&next_rec, "error_code")),
        rec: (text(&rec, "status"), text(&rec, "error_code")),
        h,
    }
}

/// A7＋A10：第一鍵之後取消、再 detach → 與不取消相同（clear 中止救援，第二鍵不送）；reattach 回到 READY
/// 後 TX 帳本沒有殘留 op、沒有遺失 settle。
#[test]
fn i418_a10_cancel_after_first_key_then_detach_leaves_no_rescue_op() {
    let control = run_detach_after_first_key(Cut::Never);
    let cancelled = run_detach_after_first_key(Cut::AfterFirstKey);
    assert_eq!(control.keys, vec![0x03], "對照：clear 中止救援，第二鍵不送");
    assert_eq!(control.state, "READY", "對照：clear 後 reattach 回到 READY");
    assert!(!control.next_text_sent(), "對照：clear 沖刷佇列");
    assert_same_as_control("A7＋A10 detach", &cancelled, &control);
    for (row, run) in [("對照", &control), ("取消", &cancelled)] {
        assert_ledger_settled(row, run);
        assert!(!run.h.tx_ledger_gauge().saturated, "{row}：TX 帳本不得飽和");
    }
}

/// A11：passthrough → 不送鍵（不變）。
#[test]
fn i418_a11_passthrough_sends_no_keys() {
    for cut in [Cut::Never, Cut::AfterTx] {
        let h = ActorRig::new(PASSTHROUGH_PROFILE).attach();
        h.wait_state("ATTACHED");
        h.advance(Duration::from_secs(31));
        h.wait_state("READY");
        let reg = h.op_ctx_for_test().registry.clone();
        let id = h.submit_with("cat", |r| r.timeout_s = 1.0);
        h.wait_for("命令 TX 寫出", |h| wal_tx_has(h, b"cat\n"));
        let mark = h.dev.tx_len();
        if cut == Cut::AfterTx {
            cancel(&h, &reg, &id);
        }
        advance_until(&h, "命令收尾", |_| !reg.is_outstanding(&id));
        let uart = h.dev.tx_since(mark);
        assert!(
            !uart.contains(&0x03) && !uart.contains(&0x04),
            "A11 cut={cut:?}：passthrough 不送救援鍵：{uart:?}"
        );
        assert!(recovery_keys_sent(&h).is_empty());
        if cut == Cut::AfterTx {
            assert_eq!(text(&h.command_get(&id), "status"), "canceled");
        }
    }
}

// ───────────────────────────── 取消與救援開始屏障的競態 ─────────────────────────────

/// 先取消、再讓 actor 慢於 OpRunner 的 20 ms 輪詢才處理 `RecoveryStart`：救援開始屏障不得因命令 op 已撤銷而放棄。
fn cancel_racing_recovery_start(profile: &str, dut: impl FnOnce(&ActorRig)) -> Run {
    let h = ActorRig::new(profile).ready();
    let reg = h.op_ctx_for_test().registry.clone();
    dut(&h);
    let id = h.submit_with("cat", |r| r.timeout_s = 1.0);
    h.wait_for("命令 TX 寫出", |h| wal_tx_has(h, b"cat\n"));
    let mark = h.dev.tx_len();
    let next = h.submit_with("echo NEXT", |r| r.timeout_s = 1.0);
    cancel(&h, &reg, &id);
    let pause = h.pause_before_event("RecoveryStart");
    // 屏障 entered 之前只推 FakeClock 並投遞 Tick，不做同步 RPC（見 timeout_recovery_keys.rs 的說明）。
    for _ in 0..2 {
        h.clock.advance(Duration::from_secs(1));
        h.send_control(ControlEvent::Tick);
    }
    pause
        .entered
        .recv_timeout(Duration::from_secs(5))
        .expect("RecoveryStart 應進入 actor 屏障");
    // 讓 OpRunner 的 20 ms 輪詢跑過數輪。
    std::thread::sleep(Duration::from_millis(120));
    pause.resume.send(()).unwrap();
    advance_until(&h, "被觀察命令的前景 op 收尾", |_| !reg.is_outstanding(&id));
    advance_until(&h, "下一筆命令結束或已送出", |h| {
        is_done(h, &next) || contains(&h.dev.tx_since(mark), b"echo NEXT")
    });
    let uart = h.dev.tx_since(mark);
    let keys = recovery_keys_sent(&h);
    let state = state_of(&h);
    let next_rec = h.command_get(&next);
    let rec = h.command_get(&id);
    eprintln!(
        "[418 race] uart={:?} keys={keys:?} state={state} next={}/{}",
        String::from_utf8_lossy(&uart),
        text(&next_rec, "status"),
        text(&next_rec, "error_code"),
    );
    Run {
        uart,
        keys,
        state,
        next: (text(&next_rec, "status"), text(&next_rec, "error_code")),
        rec: (text(&rec, "status"), text(&rec, "error_code")),
        h,
    }
}

/// A5（競態）：取消先於救援開始屏障的 ACK → 仍送鍵、留 READY、沖刷佇列。
#[test]
fn i418_a5_cancel_racing_recovery_start_still_sends_key() {
    let r = cancel_racing_recovery_start(&profile(None), |h| {
        h.dev.on_tx_reply(b"\x03", PROMPT_REPLY)
    });
    assert_eq!(r.uart, b"\x03".to_vec(), "A5（競態）：仍須送救援鍵");
    assert_eq!(r.state, "READY");
    assert_eq!(r.next, ("error".into(), "FLUSHED_BY_RECOVERY".into()));
    assert_eq!(r.rec.0, "canceled");
    assert_ledger_settled("A5（競態）", &r);
}

/// A8（競態）：`[]` 時取消先於救援開始屏障的 ACK → 仍轉 ATTACHED、沖刷佇列（0.5.2 會留在 READY 送下一筆）。
#[test]
fn i418_a8_cancel_racing_recovery_start_still_goes_attached() {
    let r = cancel_racing_recovery_start(&profile(Some("[]")), |_| {});
    assert!(r.keys.is_empty(), "A8（競態）：不送鍵");
    assert!(!r.next_text_sent(), "A8（競態）：下一筆不得送出：{:?}", r.uart);
    assert_eq!(r.state, "ATTACHED");
    assert_eq!(r.next, ("error".into(), "FLUSHED_BY_RECOVERY".into()));
    assert_eq!(r.rec.0, "canceled");
}
