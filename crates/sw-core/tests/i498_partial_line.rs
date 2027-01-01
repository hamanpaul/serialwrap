#![cfg(feature = "test-fakes")]
//! issue 498：主控台打的一行只剩一部分時，不得讓使用者按 Enter 就執行不完整的一行。
//!
//! - 行模式超過行長上限的一行，丟棄狀態屬於「那一行」：離線後的孤兒處理、取得直接輸入權後直送，都要把後面的字算在被丟棄的
//!   那一行裡，直到行終止符（直接送出時另含 Ctrl-C、Ctrl-U）。
//! - 直接輸入的前半行已送到板子、後半行在 agent lease 期間暫存，兩邊 lease 都過期而丟棄後半行時，只告訴打字的那個 console。
mod support;

use std::time::Duration;

use support::{CoreHarness, SHELL_PROFILE};
use sw_core::deferred::InvalidateReason;
use sw_core::human_console::out_ring::OutItem;
use sw_core::human_console::ConsoleTransportKind;
use sw_core::mailbox::ControlEvent;
use sw_core::op_runner::OpOutcome;
use sw_core::session_core::{Effect, SessionRequest};
use sw_core::tx_writer::OpId;
use sw_proto::pydict;
use sw_proto::pyjson::PyValue;

const OVERFLOW: usize = 16_400;
const NOTICE_TIMEOUT: &str = "等候期間打的字已逾時丟棄";
const NOTICE_CHECK: &str = "板子上可能還留著前半行，按 Enter 前請先確認，或按 Ctrl-U 清除";

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

fn core() -> CoreHarness {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h
}

fn stream(h: &mut CoreHarness, id: &str) {
    h.connect_stream_console(id, ConsoleTransportKind::Com0com);
}

fn probe(h: &CoreHarness, on: bool) {
    let guard = on.then(|| (h.epoch(), h.core.generations().fsm_gen));
    h.fence.with(|f| f.login_probe_guard = guard);
}

fn op_of(effects: &[Effect]) -> Option<OpId> {
    effects.iter().find_map(|effect| match effect {
        Effect::StartOp { grant, .. } => Some(grant.op_id),
        _ => None,
    })
}

fn finish(h: &mut CoreHarness, op_id: OpId) -> Vec<Effect> {
    let epoch = h.epoch();
    h.feed(ControlEvent::OpFinished {
        epoch,
        op_id,
        outcome: OpOutcome::CommandResult(pydict! { "ok" => true, "status" => "ok", "stdout" => "" }),
        after_rx_seq: None,
    })
}

/// 回放點（確認結束、前景命令結束）：把暫存的字放出來，回傳因此啟動的命令數。
fn replay_point(h: &mut CoreHarness) -> usize {
    let (adm, _) = h.fg_begin(false);
    let mut fx = h.fg_finish(adm);
    let mut started = 0;
    while let Some(op_id) = op_of(&fx) {
        started += 1;
        fx = finish(h, op_id);
    }
    started
}

/// 以行模式整行送出的命令。
fn lines_of(h: &CoreHarness, id: &str) -> Vec<String> {
    h.reg
        .records_for_test()
        .into_iter()
        .filter(|r| r.get("source").and_then(PyValue::as_str) == Some(format!("human:{id}").as_str()))
        .filter_map(|r| r.get("command").and_then(PyValue::as_str).map(str::to_string))
        .collect()
}

/// 被丟棄的輸入紀錄：（原因, bytes）。
fn rejected(h: &CoreHarness) -> Vec<(String, i64)> {
    h.wal_meta_events()
        .iter()
        .filter(|m| m.get("event").and_then(PyValue::as_str) == Some("console_input_rejected"))
        .map(|m| {
            (
                m.get("reason").and_then(PyValue::as_str).unwrap_or_default().to_string(),
                m.get("bytes").and_then(PyValue::as_i64).unwrap_or(-1),
            )
        })
        .collect()
}

fn reasons(h: &CoreHarness) -> Vec<String> {
    rejected(h).into_iter().map(|(reason, _)| reason).collect()
}

/// 板子收到的直接輸入（依序串起來）。
fn uart(h: &CoreHarness) -> String {
    assert!(h.human_tx().iter().all(|(_, _, payload)| !payload.is_empty()), "尾段濾掉之後不送空白寫入");
    h.human_tx().iter().map(|(_, _, payload)| String::from_utf8_lossy(payload).into_owned()).collect()
}

fn echoed(effects: &[Effect], id: &str) -> String {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::ConsoleOut { client_id, item: OutItem::Display { bytes, .. } } if client_id == id => {
                Some(String::from_utf8_lossy(bytes).into_owned())
            }
            _ => None,
        })
        .collect()
}

fn overflow_warns(h: &CoreHarness) -> usize {
    h.warns().iter().filter(|w| w.contains("超過 16385 bytes")).count()
}

/// c1、c2 都是 stream console；c2 是第二個，走行編輯器。c2 打了超長的一行，行編輯器進入丟棄狀態。
fn overflowed_line_mode() -> CoreHarness {
    let mut h = core();
    stream(&mut h, "c1");
    stream(&mut h, "c2");
    let fx = h.input("c2", &vec![b'x'; OVERFLOW]);
    assert!(uart(&h).is_empty(), "前提：行模式不直送");
    assert!(op_of(&fx).is_none(), "前提：超長行沒有成為命令");
    assert_eq!(overflow_warns(&h), 1, "前提：進入丟棄狀態，恰一筆 WARNING");
    assert_eq!(h.deferred_len("c2"), 0, "前提：沒有暫存");
    h
}

/// 丟棄狀態中，c1 離線、c2 取得直接輸入權。
fn takeover_while_discarding() -> CoreHarness {
    let mut h = overflowed_line_mode();
    h.disconnect("c1");
    h.scan(None);
    assert_eq!(
        h.core.human_console().ownership.interactive_owner.as_deref(),
        Some("human:c2"),
        "前提：c2 取得直接輸入權"
    );
    h
}

/// 進入確認後 c2 打 `typed` 再離線，確認結束、經過一個回放點。回傳啟動的命令數。
fn leave_during_confirmation(h: &mut CoreHarness, typed: &[&[u8]]) -> usize {
    probe(h, true);
    for part in typed {
        h.input("c2", part);
    }
    let total: usize = typed.iter().map(|part| part.len()).sum();
    assert_eq!(h.deferred_len("c2"), total, "前提：確認途中的字都暫存");
    assert!(uart(h).is_empty(), "前提：確認途中沒有寫 UART");
    h.disconnect("c2");
    probe(h, false);
    replay_point(h)
}

/// P01：超長行的尾段連同 Enter 暫存著就離線，尾段不成為命令，記一筆 `line_overflow`。
#[test]
fn i498_overflowed_tail_is_dropped_when_leaving() {
    let mut h = overflowed_line_mode();
    let started = leave_during_confirmation(&mut h, &[b"tail\r"]);
    assert_eq!(started, 0, "沒有命令啟動");
    assert!(lines_of(&h, "c2").is_empty(), "{:?}", lines_of(&h, "c2"));
    assert!(uart(&h).is_empty(), "板子沒有收到任何字：{:?}", uart(&h));
    assert_eq!(rejected(&h), [("line_overflow".to_string(), 5)]);
}

/// P02：尾段之後離線前又打了完整的一行，只有那一行執行一次。
#[test]
fn i498_next_line_after_overflow_is_kept() {
    let mut h = overflowed_line_mode();
    let started = leave_during_confirmation(&mut h, &[b"tail\r", b"uptime\r"]);
    assert_eq!(started, 1);
    assert_eq!(lines_of(&h, "c2"), ["uptime"]);
    assert!(uart(&h).is_empty(), "行模式的命令不經直接輸入：{:?}", uart(&h));
    assert_eq!(rejected(&h), [("line_overflow".to_string(), 5)]);
}

/// P03：尾段沒有 Enter 就離線，整段照殘片丟棄。
#[test]
fn i498_overflowed_tail_without_enter() {
    let mut h = overflowed_line_mode();
    let started = leave_during_confirmation(&mut h, &[b"tail"]);
    assert_eq!(started, 0);
    assert!(lines_of(&h, "c2").is_empty());
    assert!(uart(&h).is_empty());
    assert_eq!(rejected(&h), [("client_gone_fragment".to_string(), 4)]);
}

/// P04：丟棄狀態中取得直接輸入權，尾段分兩次打完也不送出；下一行照常送出。
#[test]
fn i498_overflowed_tail_is_dropped_after_takeover() {
    let mut h = takeover_while_discarding();
    h.input("c2", b"ta");
    assert!(uart(&h).is_empty(), "尾段不送出：{:?}", uart(&h));
    h.input("c2", b"il\r");
    assert!(uart(&h).is_empty(), "尾段不送出：{:?}", uart(&h));
    h.input("c2", b"ls\r");
    assert_eq!(uart(&h), "ls\r");
    assert_eq!(reasons(&h), ["line_overflow"]);
    assert!(rejected(&h)[0].1 > 0);
}

/// P10：取得直接輸入權之後，尾段在 agent lease 期間打、暫存著：補送時一樣丟棄，之後的行照常送出。
#[test]
fn i498_stored_tail_is_dropped_on_replay() {
    for parts in [&[&b"ta"[..], b"il\r", b"ls\r"][..], &[b"tail\rls\r"]] {
        let mut h = takeover_while_discarding();
        h.clock.advance(secs(65));
        let interactive_id = open_lease(&mut h);
        for part in parts {
            h.input("c2", part);
        }
        assert_eq!(h.deferred_len("c2"), 8, "前提：lease 期間的字暫存");
        h.rpc(SessionRequest::InteractiveClose { interactive_id }).unwrap();
        assert_eq!(uart(&h), "ls\r");
        assert_eq!(reasons(&h), ["line_overflow"]);
    }
}

/// P12：同一個 console 又打了一條超長行：各自丟棄、各記一筆，中間打完的一行照常送出。
#[test]
fn i498_each_overlong_line_is_recorded() {
    let mut h = takeover_while_discarding();
    h.input("c2", b"one\r");
    h.input("c2", b"ls\r");
    stream(&mut h, "c3");
    let interactive_id = h.core.active_lease().expect("前提：c2 的 human lease").interactive_id.clone();
    h.rpc(SessionRequest::InteractiveClose { interactive_id }).unwrap();
    h.input("c2", &vec![b'y'; OVERFLOW]);
    assert_eq!(overflow_warns(&h), 2, "前提：第二條超長行");
    h.disconnect("c3");
    h.scan(None);
    h.input("c2", b"two!\r");
    assert_eq!(uart(&h), "ls\r");
    assert_eq!(rejected(&h), [("line_overflow".to_string(), 4), ("line_overflow".to_string(), 5)]);
}

/// P11：尾段只有一部分暫存著就隨輸入作廢清掉，丟棄狀態仍在：之後接著打的部分不執行。
#[test]
fn i498_discard_survives_a_dropped_tail() {
    let mut h = takeover_while_discarding();
    probe(&h, true);
    h.input("c2", b"ta");
    assert_eq!(h.deferred_len("c2"), 2, "前提：確認途中的字暫存");
    h.invalidate(InvalidateReason::BootBanner);
    probe(&h, false);
    h.input("c2", b"il\r");
    assert_eq!(uart(&h), "", "尾段不送出");
    h.input("c2", b"ls\r");
    assert_eq!(uart(&h), "ls\r");
}

/// P05：Ctrl-C、Ctrl-U 結束丟棄，這個按鍵本身照常送出，其後的字照常送出。
#[test]
fn i498_control_keys_end_the_discard() {
    for (key, name) in [(0x03u8, "Ctrl-C"), (0x15u8, "Ctrl-U")] {
        // 按鍵單獨一次輸入。
        let mut h = takeover_while_discarding();
        h.input("c2", b"ta");
        assert!(uart(&h).is_empty(), "{name}：尾段不送出");
        h.input("c2", &[key]);
        assert_eq!(uart(&h), String::from(key as char), "{name}：按鍵送到板子");
        h.input("c2", b"ls\r");
        assert_eq!(uart(&h), format!("{}ls\r", key as char), "{name}");
        assert_eq!(reasons(&h), ["line_overflow"], "{name}");
        // 尾段、按鍵與後面的字在同一次輸入。
        let mut h = takeover_while_discarding();
        h.input("c2", &[b't', b'a', key, b'l', b's', b'\r']);
        assert_eq!(uart(&h), format!("{}ls\r", key as char), "{name}：同一次輸入");
        assert_eq!(reasons(&h), ["line_overflow"], "{name}：同一次輸入");
    }
}

/// P06：丟棄狀態中輸入作廢（重開、recovery、燒錄都經同一個入口），之後取得直接輸入權：尾段仍不執行。
#[test]
fn i498_discard_survives_an_epoch_change() {
    let mut h = overflowed_line_mode();
    h.invalidate(InvalidateReason::Recovery);
    h.disconnect("c1");
    h.scan(None);
    assert_eq!(
        h.core.human_console().ownership.interactive_owner.as_deref(),
        Some("human:c2"),
        "前提：c2 取得直接輸入權"
    );
    h.input("c2", b"tail\r");
    assert!(uart(&h).is_empty(), "尾段不送出：{:?}", uart(&h));
    assert_eq!(reasons(&h), ["line_overflow"]);
    h.input("c2", b"ls\r");
    assert_eq!(uart(&h), "ls\r");
}

fn open_lease(h: &mut CoreHarness) -> String {
    let opened = h
        .rpc(SessionRequest::InteractiveOpen {
            owner: "agent:a".into(),
            timeout_s: 60.0,
            command: String::new(),
            allow_attached: false,
        })
        .unwrap();
    opened.get("interactive_id").and_then(PyValue::as_str).expect("interactive_id").to_string()
}

/// 兩個 pty console：c1 取得直接輸入權並已寫出 `rm -rf /tmp/a`，c2 只是旁觀。agent 開 lease，c1 接著打 `during`，
/// 經過 25 小時後 lease 關閉。回傳關閉 lease 的效果。
fn expired_lease(during: &[u8]) -> (CoreHarness, Vec<Effect>, usize) {
    let mut h = core();
    h.attach_pty_console("c1", true);
    h.attach_pty_console("c2", true);
    assert_eq!(h.core.human_console().ownership.interactive_owner.as_deref(), Some("human:c1"), "前提：c1 可直接輸入");
    h.input("c1", b"rm -rf /tmp/a");
    assert_eq!(uart(&h), "rm -rf /tmp/a", "前提：前半行已送到板子");
    h.clock.advance(secs(65));
    let interactive_id = open_lease(&mut h);
    h.input("c1", during);
    assert_eq!(h.deferred_len("c1"), during.len(), "前提：lease 期間的字暫存");
    assert_eq!(uart(&h), "rm -rf /tmp/a", "前提：lease 期間沒有寫 UART");
    h.clock.advance(secs(25 * 3600));
    let writes = h.human_tx().len();
    let (closed, fx) = h.rpc_full(SessionRequest::InteractiveClose { interactive_id });
    closed.unwrap();
    (h, fx, writes)
}

/// P07：後半行逾時丟棄時，只告訴打字的 console；daemon 不寫 UART。
#[test]
fn i498_expired_lease_tells_the_typist() {
    let (h, fx, writes) = expired_lease(b"/cache");
    assert_eq!(rejected(&h), [("client_gone_fragment".to_string(), 6)]);
    let told = echoed(&fx, "c1");
    assert_eq!(told.matches(NOTICE_TIMEOUT).count(), 1, "{told:?}");
    assert!(told.contains(NOTICE_CHECK), "{told:?}");
    assert_eq!(echoed(&fx, "c2"), "", "其他 console 不收到說明");
    assert_eq!(h.human_tx().len(), writes, "沒有新的 UART 寫入");
    assert_eq!(uart(&h), "rm -rf /tmp/a");
    assert!(op_of(&fx).is_none());
}

/// P08（守門）：lease 期間沒有再打字，沒有東西被丟棄，不送說明。
#[test]
fn i498_no_notice_when_nothing_was_dropped() {
    let (h, fx, writes) = expired_lease(b"");
    assert!(rejected(&h).is_empty(), "{:?}", rejected(&h));
    assert!(!echoed(&fx, "c1").contains(NOTICE_TIMEOUT), "{:?}", echoed(&fx, "c1"));
    assert_eq!(echoed(&fx, "c2"), "");
    assert_eq!(h.human_tx().len(), writes);
}

/// P09（守門）：行模式下超長行之後照常打下一行，WARNING 次數、回顯與執行的命令不變。
#[test]
fn i498_line_mode_overflow_unchanged() {
    let mut h = core();
    stream(&mut h, "c1");
    stream(&mut h, "c2");
    let first = h.input("c2", &vec![b'x'; OVERFLOW]);
    assert_eq!(echoed(&first, "c2"), "x".repeat(16_385), "超過上限前照常回顯");
    assert_eq!(overflow_warns(&h), 1);
    let rest = h.input("c2", b"tail\r");
    assert_eq!(echoed(&rest, "c2"), "", "丟棄的行與它的 Enter 不回顯");
    assert!(op_of(&rest).is_none());
    let next = h.input("c2", b"uptime\r");
    assert_eq!(echoed(&next, "c2"), "uptime\r");
    assert!(op_of(&next).is_some(), "下一行照常成為命令");
    assert_eq!(lines_of(&h, "c2"), ["uptime"]);
    assert_eq!(overflow_warns(&h), 1, "WARNING 次數不變");
    assert!(uart(&h).is_empty());
    assert!(rejected(&h).is_empty(), "{:?}", rejected(&h));
}

/// 暫存超過上限整段清掉之後，同一行剩下的部分一起丟並記一筆，不會單獨執行；下一行照常送出。
#[test]
fn i498_rest_of_line_is_dropped_after_a_full_buffer() {
    for (last, kept) in [(&b"xx"[..], "uptime\r"), (b"x\r", "tail\ruptime\r")] {
        let mut h = core();
        h.attach_pty_console("c1", true);
        let interactive_id = open_lease(&mut h);
        h.input("c1", &vec![b'x'; 200_000]);
        h.input("c1", &[&vec![b'x'; 199_998][..], last].concat());
        assert_eq!(h.deferred_len("c1"), 0, "前提：暫存已清掉");
        h.input("c1", b"tail\r");
        h.input("c1", b"uptime\r");
        h.rpc(SessionRequest::InteractiveClose { interactive_id }).unwrap();
        assert_eq!(uart(&h), kept, "最後打的是 {:?}", String::from_utf8_lossy(last));
        let tail: &[(String, i64)] = &[("line_overflow".to_string(), 5)];
        assert_eq!(rejected(&h), if last.ends_with(b"\r") { &[] } else { tail });
    }
}
