//! issue 485／492／493：主控台打的字可能停在四處（行編輯器半行、寫入中、暫存、寫入排隊），不論由什麼事件放出來，去向都看
//! 打字的人當下的身分；順序不變、恰好一次、密碼不外洩、離線時整行或都不送。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::Arc;
use std::time::Duration;

use support::{agent_submit, ActorRig, CoreHarness};
use sw_core::human_console::out_ring::OutItem;
use sw_core::human_console::{ConsoleScanSnapshot, ConsoleTransportKind, ScanSource};
use sw_core::mailbox::{ControlEvent, DataEvent};
use sw_core::op_runner::OpOutcome;
use sw_core::session_core::{Effect, SessionRequest};
use sw_core::tx_writer::{FenceReject, OpId, TxClass};
use sw_pal::traits::{Clock, TxOutcome};
use sw_proto::pydict;
use sw_proto::pyjson::PyValue;

const PROFILE: &str = r#"profiles:
  r:
    platform: shell
    prompt_regex: '(?m)^root@prplOS:.*# '
    login_regex: '(?mi)^login:\s*$'
    password_regex: 'Password: ?$'
    boot_done_regex: 'Please press Enter to activate this console'
    timeout_s: 2.0
    timeout_recovery_keys: [CTRL_C]
targets:
  - {com: COM0, profile: r, act_no: 1, alias: r+1, device_by_id: /s/by-id/usb-A}
"#;
const PROMPT: &[u8] = b"root@prplOS:~# ";
const BANNER: &[u8] = b"\r\nU-Boot 2024.04 (Oct 01 2024)\r\n";
const BOOT_DONE: &[u8] = b"\r\nPlease press Enter to activate this console\r\n";
const PROMPT_CLOSED: &[u8] = b"\r\nLogin timed out\r\nroot@prplOS:~# ";

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

// ---------------- CoreHarness：逐步控制寫入結果 ----------------

fn core() -> CoreHarness {
    let mut h = CoreHarness::new(PROFILE);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    h
}

fn stream(h: &mut CoreHarness, id: &str) {
    h.connect_stream_console(id, ConsoleTransportKind::Com0com);
}

fn human_txs(effects: &[Effect]) -> Vec<(TxClass, String)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::HumanTx { permit, payload, .. } => {
                Some((permit.class, String::from_utf8_lossy(payload).into_owned()))
            }
            _ => None,
        })
        .collect()
}

fn started(effects: &[Effect]) -> usize {
    effects.iter().filter(|fx| matches!(fx, Effect::StartOp { .. })).count()
}

fn op_of(effects: &[Effect]) -> Option<OpId> {
    effects.iter().find_map(|effect| match effect {
        Effect::StartOp { grant, .. } => Some(grant.op_id),
        _ => None,
    })
}

fn echoed(effects: &[Effect]) -> String {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::ConsoleOut { item: OutItem::Display { bytes, .. }, .. } => {
                Some(String::from_utf8_lossy(bytes).into_owned())
            }
            _ => None,
        })
        .collect()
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

fn core_rejected(h: &CoreHarness) -> Vec<(String, i64)> {
    rejections(h.wal_meta_events())
}

fn rejections(events: Vec<sw_proto::pyjson::PyDict>) -> Vec<(String, i64)> {
    events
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

/// 讓在途與排隊的直接輸入逐筆寫完，回傳寫出的內容。
fn write_all(h: &mut CoreHarness) -> String {
    let mut sent = String::new();
    while let Some(tag) = h.core.human_console().lane.in_flight().cloned() {
        let (_, _, payload) = h.human_tx().last().cloned().expect("在途那一筆");
        sent.push_str(&String::from_utf8_lossy(&payload));
        h.complete_human_tx(TxOutcome::Completed(payload.len()), None);
        assert_ne!(h.core.human_console().lane.in_flight().map(|next| next.seq), Some(tag.seq));
    }
    sent
}

fn reject(h: &mut CoreHarness, why: FenceReject) -> Vec<Effect> {
    h.complete_human_tx(TxOutcome::NotSubmitted, Some(why))
}

fn probe(h: &CoreHarness, on: bool) {
    let guard = on.then(|| (h.epoch(), h.core.generations().fsm_gen));
    h.fence.with(|f| f.login_probe_guard = guard);
}

fn open_agent(h: &mut CoreHarness) -> String {
    h.clock.advance(secs(65));
    let opened = h.rpc(open_req("agent:a", 60.0)).unwrap();
    opened.get("interactive_id").and_then(PyValue::as_str).expect("interactive_id").to_string()
}

fn open_req(owner: &str, timeout_s: f64) -> SessionRequest {
    SessionRequest::InteractiveOpen { owner: owner.into(), timeout_s, command: String::new(), allow_attached: false }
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

/// 擁有者 c1 在命令執行中打的兩段字（密碼提示前後，不合併），命令結束後成為同一 hold 的兩筆回放：第一筆在途、第二筆排隊。
fn two_replays(h: &mut CoreHarness, first: &[u8], second: &[u8]) {
    let (adm, _) = h.fg_begin(false);
    h.input("c1", first);
    h.rx.observe_password_prompt_bytes(b"Password: ");
    h.input("c1", second);
    h.rx.observe_password_prompt_bytes(PROMPT_CLOSED);
    let fx = h.fg_finish(adm);
    assert_eq!(human_txs(&fx), [(TxClass::HumanReplay, String::from_utf8_lossy(first).into_owned())]);
    assert_eq!(h.replay_hold().expect("hold").remaining, 2);
}

/// 第 1 列：確認途中，暫存不因 lease 關閉或可信命令結束而取出；確認結束後照當下身分處理。
#[test]
fn i485_nothing_leaves_the_queue_while_ready_is_being_confirmed() {
    let mut h = core();
    h.attach_pty_console("c1", true);
    h.attach_pty_console("c2", true);
    let lease = open_agent(&mut h);
    probe(&h, true);
    h.input("c1", b"ls");
    h.input("c2", b"rm x");
    let (_, closed) = h.rpc_full(SessionRequest::InteractiveClose { interactive_id: lease });
    let (adm, _) = h.fg_begin(false);
    let finished = h.fg_finish(adm);
    assert!(human_txs(&closed).is_empty() && human_txs(&finished).is_empty());
    assert_eq!((h.deferred_len("c1"), h.deferred_len("c2")), (2, 4));
    probe(&h, false);
    let (adm, _) = h.fg_begin(false);
    let after = h.fg_finish(adm);
    assert_eq!(human_txs(&after), [(TxClass::HumanReplay, "ls".into())], "c1 可直接輸入、c2 是行模式");
    assert_eq!(h.deferred_len("c2"), 0, "c2 的半行進行編輯器");
}

/// 第 4 列：回放授權撤銷期間換了人。前一個人的字進行編輯器，之後打字有回顯、按 Enter 整行送出；不會卡住，也不會在別人的命令結束時
/// 寫上 UART。
#[test]
fn i485_revoked_replay_after_takeover_goes_to_the_line_editor() {
    let mut h = core();
    stream(&mut h, "c1");
    let cmd = h.start_foreground_command("true");
    assert!(human_txs(&h.input("c1", b"rm x")).is_empty());
    assert_eq!(human_txs(&finish(&mut h, cmd.op_id)), [(TxClass::HumanReplay, "rm x".into())]);
    let (adm, _) = h.fg_begin(true);
    h.fg_finish(adm);
    h.attach_pty_console("c2", true);
    let after = reject(&mut h, FenceReject::ReplayRevoked);
    assert!(human_txs(&after).is_empty(), "{:?}", human_txs(&after));
    assert_eq!(echoed(&after), "rm x", "進行編輯器時回顯");
    h.rpc(SessionRequest::ConsoleDetach { client_id: "c2".into() }).unwrap();
    assert_eq!(echoed(&h.input("c1", b"y")), "y", "打字有回顯");
    let enter = h.input("c1", b"\r");
    assert_eq!((human_txs(&enter).len(), started(&enter)), (0, 1));
    assert_eq!(lines_of(&h, "c1"), ["rm xy"]);
}

/// 撤銷時沒有新的前景會再經過回放點（例如 agent 開了 lease 又關閉）：在途那一筆結算後就取出，不必等下一次按鍵。
#[test]
fn i485_revoked_replay_is_not_left_waiting_for_a_key() {
    let mut h = core();
    stream(&mut h, "c1");
    two_replays(&mut h, b"ls", b"\r");
    let (adm, _) = h.fg_begin(true);
    assert_eq!(h.deferred_len("c1"), 1, "排隊的回放已撤銷放回");
    let done = h.fg_finish(adm);
    assert!(human_txs(&done).is_empty(), "撤銷的那一筆還沒結算");
    let after = h.complete_human_tx(TxOutcome::Completed(2), None);
    assert_eq!(human_txs(&after), [(TxClass::HumanReplay, "\r".into())]);
}

/// 同上，但由 self-test 撤銷；沒有 human lease 的主控台（例如 com0com）結束時不會再經過回放點。
#[test]
fn i485_replay_revoked_by_self_test_is_resumed() {
    let mut h = core();
    stream(&mut h, "c1");
    two_replays(&mut h, b"ls", b"x");
    let (suspended, _) = h.human_suspend_begin();
    assert_eq!((suspended, h.deferred_len("c1")), (false, 1), "排隊的回放已撤銷放回，在途那一筆還沒結算");
    let after = h.complete_human_tx(TxOutcome::Completed(2), None);
    assert_eq!(human_txs(&after), [(TxClass::HumanReplay, "x".into())]);
}

/// 第 5 列：確認結束時授權仍在撤銷中，暫存的幾段保持打字順序。
#[test]
fn i485_segments_keep_order_across_a_revoked_replay() {
    let mut h = core();
    stream(&mut h, "c1");
    two_replays(&mut h, b"0", b"A");
    h.input("c1", b"B\r");
    probe(&h, true);
    let (adm, _) = h.fg_begin(true);
    assert!(h.replay_hold().expect("hold").revoked, "前提：授權已撤銷");
    h.fg_finish(adm);
    probe(&h, false);
    h.input("c1", b"C");
    assert_eq!(write_all(&mut h), "0AB\rC");
}

/// 第 6 列：回放撤銷放回暫存時，後面還有更晚的字在排隊。
#[test]
fn i485_restored_replay_stays_ahead_of_queued_input() {
    for why in [Some(FenceReject::ReplayRevoked), None] {
        let mut h = core();
        stream(&mut h, "c1");
        two_replays(&mut h, b"x", b"y");
        h.input("c1", b"z");
        h.input("c1", b"w");
        let (adm, _) = h.fg_begin(true);
        let settled = match why {
            Some(why) => reject(&mut h, why),
            None => h.complete_human_tx(TxOutcome::Completed(1), None),
        };
        assert!(human_txs(&settled).is_empty(), "命令執行中不送");
        h.fg_finish(adm);
        let want = if why.is_some() { "xyzw" } else { "yzw" };
        assert_eq!(write_all(&mut h), want, "{why:?}");
    }
}

/// 第 7 列：排隊的回放輪到時已換人。字進行編輯器，hold 照樣結算，等它的 agent 命令起跑。
#[test]
fn i485_queued_replay_of_a_replaced_owner_releases_the_hold() {
    let mut h = core();
    stream(&mut h, "c1");
    two_replays(&mut h, b"x", b"y");
    h.attach_pty_console("c2", true);
    h.clock.advance(secs(65));
    let (_, submitted) = h.rpc_full(SessionRequest::Submit(agent_submit("uptime")));
    assert_eq!(started(&submitted), 0, "回放還沒結算，命令先排隊");
    let after = h.complete_human_tx(TxOutcome::Completed(1), None);
    assert!(human_txs(&after).is_empty(), "不替失去輸入權的人送出：{:?}", human_txs(&after));
    assert!(h.replay_hold().is_none());
    assert_eq!(started(&after), 1, "排隊的命令起跑");
}

/// 第 8～10 列：前一段被寫入端擋下、後一段還在排隊時離線。前後合起來才是使用者打的字：有 Enter 就整行一次，沒有就整段丟棄，
/// 不得把前半當殘片丟掉而執行後半。
#[test]
fn i493_leaving_with_queued_input_sends_the_whole_line_or_nothing() {
    for takeover in [false, true] {
        for (head, tail) in [("# ", "rm x\r"), ("# ", "rm x"), ("echo a\r# ", "rm x\r")] {
            let what = format!("換人={takeover} {head:?}＋{tail:?}");
            let mut h = core();
            stream(&mut h, "c1");
            h.input("c1", head.as_bytes());
            h.input("c1", tail.as_bytes());
            h.disconnect("c1");
            if takeover {
                h.attach_pty_console("c2", true);
                h.rpc(SessionRequest::ConsoleDetach { client_id: "c2".into() }).unwrap();
            }
            assert!(core_rejected(&h).is_empty(), "{what}：還不能判定殘片");
            let mut after = reject(&mut h, FenceReject::OwnerMismatch);
            let typed = format!("{head}{tail}");
            let kept = typed.rfind('\r').map_or("", |at| &typed[..=at]);
            let fragment = (typed.len() - kept.len()) as i64;
            if takeover {
                while let Some(op_id) = op_of(&after) {
                    after = finish(&mut h, op_id);
                }
                let want: Vec<String> = kept.split_terminator('\r').map(str::to_string).collect();
                assert_eq!(lines_of(&h, "c1"), want, "{what}：行模式以命令送出");
            } else {
                assert_eq!(write_all(&mut h), kept, "{what}");
            }
            let want: Vec<(String, i64)> =
                (fragment > 0).then(|| ("client_gone_fragment".to_string(), fragment)).into_iter().collect();
            assert_eq!(core_rejected(&h), want, "{what}");
            assert!(!h.core.human_console().consoles.contains_key("c1"), "{what}：結算後移除");
        }
    }
}

/// 第 10 列：回放撤銷放回的一段、排隊的一段，加上確認之前留在行編輯器的半行。
#[test]
fn i493_leaving_with_restored_and_queued_input_is_cut_once() {
    let mut h = core();
    stream(&mut h, "c1");
    two_replays(&mut h, b"rm", b" -i");
    h.input("c1", b" x\r");
    let (adm, _) = h.fg_begin(true);
    h.disconnect("c1");
    reject(&mut h, FenceReject::ReplayRevoked);
    h.fg_finish(adm);
    assert_eq!(write_all(&mut h), "rm -i x\r");
    assert!(core_rejected(&h).is_empty(), "{:?}", core_rejected(&h));
}

/// 第 11 列：行編輯器的半行加上確認途中暫存的字，lease 在途中關閉後離線：合起來一筆殘片。
#[test]
fn i493_half_line_and_deferred_input_make_one_fragment() {
    let mut h = core();
    h.attach_pty_console("c1", true);
    h.attach_pty_console("c2", true);
    h.input("c2", b"rm x");
    let lease = open_agent(&mut h);
    probe(&h, true);
    h.input("c2", b"y");
    h.rpc(SessionRequest::InteractiveClose { interactive_id: lease }).unwrap();
    let left = h.disconnect("c2");
    assert!(human_txs(&left).is_empty());
    assert_eq!(core_rejected(&h), [("client_gone_fragment".to_string(), 5)]);
}

/// release 關閉的 console 也一樣：行編輯器裡的半行不會再送出，留下一筆紀錄。
#[test]
fn i493_half_line_is_recorded_when_released() {
    let mut h = core();
    stream(&mut h, "c1");
    stream(&mut h, "c2");
    h.input("c2", b"rm x");
    let _ = h.rpc_deferred(SessionRequest::Release { source: "cli".into(), reason: PyValue::Null });
    assert_eq!(core_rejected(&h), [("release".to_string(), 4)]);
}

// ---------------- ActorRig：實際的寫入、提示符與 WAL ----------------

fn rig() -> ActorRig {
    let h = ActorRig::new_with_hub_controlled_clock(PROFILE).ready_with_prompt(PROMPT);
    h.advance(secs(1));
    h
}

fn connect(h: &ActorRig, id: &str) {
    h.send_control(ControlEvent::ConsoleConnected {
        client_id: id.into(),
        client_lifetime: 1,
        label: id.into(),
        vtty: id.into(),
        kind: ConsoleTransportKind::Com0com,
        close_gen: 0,
    });
    h.settle("connect");
}

fn key(h: &ActorRig, id: &str, bytes: &[u8]) {
    let event = DataEvent::ConsoleInputBytes {
        client_id: id.into(),
        client_lifetime: 1,
        input_epoch: h.fence.with(|f| f.input_epoch),
        bytes: bytes.to_vec(),
    };
    assert!(h.data_sender().send(event).is_ok());
    h.settle("key");
}

fn leave(h: &ActorRig, id: &str) {
    let event = DataEvent::ConsoleDisconnected { client_id: id.into(), client_lifetime: 1 };
    assert!(h.data_sender().send(event).is_ok());
    h.settle("leave");
}

/// hub 定期掃描：補授輸入權。
fn scan(h: &ActorRig) {
    h.send_control(ControlEvent::ConsoleScan {
        scan: ConsoleScanSnapshot { held: None, taken_at: h.clock.mono_ns() },
        source: ScanSource::Hub,
    });
    h.settle("scan");
}

fn txs(h: &ActorRig, from: usize) -> Vec<String> {
    h.wal_tx_payloads().into_iter().skip(from).map(|b| String::from_utf8_lossy(&b).into_owned()).collect()
}

fn typed_txs(h: &ActorRig, from: usize) -> Vec<String> {
    txs(h, from).into_iter().filter(|tx| tx != "\n" && !tx.contains("__READY__")).collect()
}

/// 板子重開並開機完成，推進到確認 READY 的探測已送出、尚未應答。
fn probe_in_flight(h: &ActorRig) {
    h.inject_rx(BANNER);
    h.advance(secs(1));
    h.inject_rx(BOOT_DONE);
    h.advance(secs(3));
    assert!(h.fence.with(|f| f.login_probe_guard.is_some()), "確認探測應已在途");
}

fn answer(h: &ActorRig) {
    h.inject_rx(b"\r\n");
    h.inject_rx(PROMPT);
    h.wait_for("probe done", |h| h.fence.with(|f| f.login_probe_guard.is_none()));
    h.settle("answered");
}

/// 第 1 列：確認途中 lease 關閉或可信 human 送空命令，寫入執行緒也沒有拿到任何輸入；確認結束後行模式的半行不寫上 UART。
#[test]
fn i485_no_input_reaches_the_writer_during_confirmation() {
    for close_lease in [true, false] {
        let h = rig();
        let _c1 = h.attach_pty_console("c1");
        let c2 = h.attach_pty_console("c2");
        h.settle("attached");
        h.advance(secs(65));
        h.inject_rx(BANNER);
        h.advance(secs(1));
        h.inject_rx(BOOT_DONE);
        let lease = close_lease.then(|| {
            let opened = h.request(open_req("agent:a", 60.0));
            opened.get("interactive_id").and_then(PyValue::as_str).expect("interactive_id").to_string()
        });
        h.advance(secs(3));
        assert!(h.fence.with(|f| f.login_probe_guard.is_some()));
        let from = h.wal_tx_payloads().len();
        c2.push_input(b"rm x");
        h.settle("typed");
        let (taken_tx, taken) = crossbeam_channel::unbounded();
        h.rx.set_human_pump_after_take_hook_for_test(Some(Arc::new(move || {
            let _ = taken_tx.send(());
        })));
        match lease {
            Some(interactive_id) => h.request(SessionRequest::InteractiveClose { interactive_id }),
            None => {
                let mut req = agent_submit("");
                req.trusted_human = true;
                req.source = "human".into();
                req.mode = "interactive".into();
                h.request(SessionRequest::Submit(req))
            }
        };
        h.settle("released");
        answer(&h);
        h.advance(secs(1));
        assert!(taken.try_recv().is_err(), "close_lease={close_lease}：寫入端不得拿到 c2 的字");
        assert!(typed_txs(&h, from).is_empty(), "{:?}", typed_txs(&h, from));
    }
}

/// 第 3 列：命令因板子重開而中止的瞬間又有輸出、打字的人已被換掉：命令結束時不把他的字寫上 UART。
#[test]
fn i485_command_end_does_not_write_for_a_replaced_owner() {
    let h = ActorRig::new_with_hub_controlled_clock(PROFILE).with_internal_primary().ready_with_prompt(PROMPT);
    h.advance(secs(1));
    connect(&h, "c1");
    let id = h.submit_with("tail -f x", |req| req.timeout_s = 120.0);
    h.wait_for("written", |h| txs(h, 0).contains(&"tail -f x\n".to_string()));
    let (reached_tx, reached) = crossbeam_channel::bounded(1);
    let (resume, resume_rx) = crossbeam_channel::bounded::<()>(1);
    h.rx.set_before_op_finished_watermark_hook_for_test(Some(Arc::new(move |_| {
        let _ = reached_tx.send(());
        let _ = sw_pal::fakes::settle::stall_recv("pause op_finished", &resume_rx);
    })));
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.advance(secs(1));
    key(&h, "c1", b"rm x");
    let _c2 = h.attach_pty_console("c2");
    h.settle("attached");
    if let Some(interactive_id) = h.get_state()["interactive_session_id"].as_str().map(str::to_string) {
        h.request(SessionRequest::InteractiveClose { interactive_id });
    }
    let _c3 = h.attach_pty_console("c3");
    h.settle("taken over");
    h.advance(secs(2));
    h.recv_progress(&reached).expect("命令收尾");
    let from = h.wal_tx_payloads().len();
    h.inject_rx(b"[   12.345678] late driver message\r\n");
    resume.send(()).unwrap();
    h.wait_done(&id);
    h.settle("done");
    assert!(typed_txs(&h, from).is_empty(), "{:?}", typed_txs(&h, from));
}

/// 第 12 列：密碼提示期間開始打、提示關閉後才分幾次打完。不論直接送出、命令執行中暫存、行模式，還是打完就離線，WAL 都沒有明文。
#[test]
fn i485_password_typed_in_pieces_stays_masked() {
    for way in ["raw", "deferred", "line", "leave"] {
        let h = rig();
        if way == "line" {
            connect(&h, "owner");
        }
        connect(&h, "c1");
        let probing = way == "leave";
        if probing {
            // 確認失敗而停在 ATTACHED：之後的自動重試不清空暫存。
            probe_in_flight(&h);
            h.advance(secs(4));
            assert_eq!(h.get_state()["state"].as_str(), Some("ATTACHED"));
        }
        h.inject_rx_reader_processed(b"Password: ");
        let from_dev = h.dev.tx_since(0).len();
        if probing {
            assert!(
                (0..40).any(|_| {
                    h.advance(secs(1));
                    h.fence.with(|f| f.login_probe_guard.is_some())
                }),
                "自動重試應開始"
            );
        }
        // agent 持有 lease 時打的半段在行編輯器；直接送出的半行會讓 agent 命令先等這一行打完（issue 364）。
        let lease = (way == "deferred").then(|| {
            let opened = h.request(open_req("agent:a", 60.0));
            opened.get("interactive_id").and_then(PyValue::as_str).expect("interactive_id").to_string()
        });
        key(&h, "c1", b"s3cr");
        h.inject_rx_reader_processed(b"\r\nLogin timed out\r\n");
        if let Some(interactive_id) = lease {
            h.request(SessionRequest::InteractiveClose { interactive_id });
            h.settle("lease closed");
            scan(&h);
        }
        let cmd = (way == "deferred").then(|| {
            h.inject_rx_reader_processed(PROMPT);
            h.advance(secs(1));
            let id = h.submit_with("sleep 5", |req| req.timeout_s = 20.0);
            h.wait_for("written", |h| txs(h, 0).contains(&"sleep 5\n".to_string()));
            id
        });
        key(&h, "c1", b"3t");
        key(&h, "c1", b"PW\r");
        if probing {
            leave(&h, "c1");
            answer(&h);
        }
        if let Some(id) = cmd {
            h.inject_rx(b"sleep 5\r\n");
            h.inject_rx(PROMPT);
            h.wait_done(&id);
        }
        h.wait_for("sent", |h| {
            let sent = h.dev.tx_since(from_dev);
            sent.ends_with(b"3tPW\r") || sent.ends_with(b"3tPW\n") || (way != "line" && sent.ends_with(b"PW\r"))
        });
        h.wait_for("settled", |h| h.rx.human_in_flight_for_test() == 0);
        let wal = format!("{:?}{:?}", txs(&h, 0), h.wal_all_rows());
        for part in ["s3cr", "3t", "PW"] {
            assert!(!wal.contains(part), "{way}：{part} 出現在 WAL：{:?}", txs(&h, 0));
        }
    }
}

/// 第 12、13 列：行模式分幾次打的密碼不回顯；這一行結束、或退格刪光之後，下一行恢復回顯，也照常留紀錄。
#[test]
fn i485_line_mode_echo_follows_the_password_line() {
    for end in [b"PW\r".as_slice(), b"\x7f\x7f\x7f\x7f\x7f\x7f", b"\x15"] {
        let mut h = core();
        stream(&mut h, "owner");
        stream(&mut h, "c1");
        h.rx.observe_password_prompt_bytes(b"Password: ");
        assert_eq!(echoed(&h.input("c1", b"s3cr")), "");
        h.rx.observe_password_prompt_bytes(PROMPT_CLOSED);
        assert_eq!(echoed(&h.input("c1", b"3t")), "", "提示關閉後仍是同一行密碼");
        h.input("c1", end);
        assert_eq!(echoed(&h.input("c1", b"ls")), "ls", "{end:?}：下一行");
    }
}

/// 第 13 列：同一次輸入裡，密碼那一行之後的整行照常留紀錄。
#[test]
fn i485_line_after_the_password_is_not_masked() {
    let h = rig();
    connect(&h, "owner");
    connect(&h, "c1");
    h.inject_rx_reader_processed(b"Password: ");
    key(&h, "c1", b"s3cr");
    h.inject_rx_reader_processed(PROMPT_CLOSED);
    h.advance(secs(1));
    leave(&h, "owner");
    scan(&h);
    let from = h.wal_tx_payloads().len();
    key(&h, "c1", b"3t\ruptime\r");
    h.wait_for("sent", |h| h.rx.human_in_flight_for_test() == 0 && h.wal_tx_payloads().len() > from);
    let wal = txs(&h, from).concat();
    assert!(!wal.contains("s3cr") && !wal.contains("3t"), "{wal:?}");
    assert!(wal.contains("uptime"), "{wal:?}");
}

/// 第 14 列：已離線者按過 Enter 的直接輸入。確認途中可信命令可以起跑、agent 也可能早就開了 lease，確認結束時不得把它寫進去。
#[test]
fn i485_departed_input_is_not_written_into_a_command_or_lease() {
    for other_line in [false, true] {
        let h = rig();
        connect(&h, "c1");
        connect(&h, "c2");
        probe_in_flight(&h);
        let from = h.wal_tx_payloads().len();
        if other_line {
            key(&h, "c2", b"sleep 10\r");
        }
        key(&h, "c1", b"echo LATE\r");
        leave(&h, "c1");
        if !other_line {
            h.submit_with("sleep 10", |req| {
                req.trusted_human = true;
                req.source = "human".into();
                req.timeout_s = 20.0;
                req.completion_regex = Some("DONE".into());
            });
            h.wait_for("command written", |h| typed_txs(h, from) == ["sleep 10\n"]);
        }
        answer(&h);
        assert_eq!(typed_txs(&h, from), ["sleep 10\n"], "other_line={other_line}");
        h.inject_rx(b"sleep 10\r\nDONE\r\n");
        h.inject_rx(PROMPT);
        h.wait_for("sent after the command", |h| typed_txs(h, from).len() == 2);
        assert_eq!(typed_txs(&h, from), ["sleep 10\n", "echo LATE\r"], "命令結束後才送，恰好一次");
    }

    let h = rig();
    let c1 = h.attach_pty_console("c1");
    h.settle("attached");
    h.advance(secs(65));
    h.inject_rx(BANNER);
    h.advance(secs(1));
    h.inject_rx(BOOT_DONE);
    let opened = h.request(open_req("agent:a", 60.0));
    assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "{opened:?}");
    h.advance(secs(3));
    assert!(h.fence.with(|f| f.login_probe_guard.is_some()), "確認探測應已在途");
    let from = h.wal_tx_payloads().len();
    c1.push_input(b"echo LATE\r");
    h.settle("typed");
    h.request(SessionRequest::ConsoleDetach { client_id: "c1".into() });
    h.settle("detached");
    answer(&h);
    assert_ne!(h.get_state()["interactive_session_id"], PyValue::Null, "agent lease 仍在");
    assert!(typed_txs(&h, from).is_empty(), "agent lease 期間不寫：{:?}", typed_txs(&h, from));
}

/// 第 2 列：始終是行模式的 console，確認途中打的字只是晚一點進同一個行編輯器；重開前的半行、回顯過的字、丟棄中的超長行都照平常處理。
#[test]
fn i485_line_mode_is_unaffected_by_confirmation() {
    let long = [b'x'; 16_400];
    for (before, during, sent) in [
        (b"uptime".as_slice(), b"\r".as_slice(), vec!["uptime\n"]),
        (long.as_slice(), b"tail\r".as_slice(), vec![]),
    ] {
        let h = rig();
        connect(&h, "c1");
        connect(&h, "c2");
        key(&h, "c2", before);
        probe_in_flight(&h);
        let from = h.wal_tx_payloads().len();
        key(&h, "c2", during);
        answer(&h);
        assert_eq!(typed_txs(&h, from), sent);
    }

    let mut h = core();
    stream(&mut h, "c1");
    stream(&mut h, "c2");
    assert_eq!(echoed(&h.input("c2", b"rm x")), "rm x");
    probe(&h, true);
    h.input("c2", b"y");
    probe(&h, false);
    let (adm, _) = h.fg_begin(false);
    assert_eq!(echoed(&h.fg_finish(adm)), "y", "只補回顯還沒顯示的字");
}

/// 第 12、13 列：一次貼上多行時密碼判定只屬於第一行；中文等多位元組字元一次退格就算刪掉一個。
#[test]
fn i485_password_mark_covers_one_line_and_whole_characters() {
    for line_mode in [false, true] {
        let h = rig();
        if line_mode {
            connect(&h, "owner");
        }
        connect(&h, "c1");
        h.inject_rx_reader_processed(b"Password: ");
        let from = h.wal_tx_payloads().len();
        key(&h, "c1", b"s3cr3t\rupt");
        h.inject_rx_reader_processed(PROMPT_CLOSED);
        key(&h, "c1", b"ime\r");
        h.wait_for("settled", |h| h.rx.human_in_flight_for_test() == 0);
        h.advance(secs(1));
        let wal = txs(&h, from).concat();
        assert!(!wal.contains("s3cr3t") && wal.contains("ime"), "line_mode={line_mode}：{wal:?}");
    }

    let mut h = core();
    stream(&mut h, "owner");
    stream(&mut h, "c1");
    h.rx.observe_password_prompt_bytes(b"Password: ");
    h.input("c1", "中".as_bytes());
    h.rx.observe_password_prompt_bytes(PROMPT_CLOSED);
    h.input("c1", b"\x7f");
    assert_eq!(echoed(&h.input("c1", b"ls")), "ls");
}

/// 寫入中的字被擋下時打字的人已離線、後面也沒有排隊的字：按過 Enter 的照樣送一次，半行留一筆紀錄，不會無聲消失。
#[test]
fn i493_rejected_in_flight_input_of_a_departed_console_is_settled() {
    for (typed, sent, recorded) in [("ls\r", vec![(TxClass::HumanReplay, "ls\r".to_string())], vec![]),
        ("rm x", vec![], vec![("client_gone_fragment".to_string(), 4)])] {
        let mut h = core();
        stream(&mut h, "c1");
        h.input("c1", typed.as_bytes());
        h.disconnect("c1");
        let after = reject(&mut h, FenceReject::OwnerMismatch);
        assert_eq!((human_txs(&after), core_rejected(&h)), (sent, recorded), "{typed:?}");
    }
}

/// 離線後前面的字還沒寫完、輸入權又換過人：保留期限仍從離線當下起算，過了 30 秒就丟棄並留紀錄，不會突然執行。
#[test]
fn i493_expiry_counts_from_departure_while_settling() {
    let mut h = core();
    stream(&mut h, "c1");
    two_replays(&mut h, b"a", b"echo OLD\r");
    h.disconnect("c1");
    h.attach_pty_console("c2", true);
    h.rpc(SessionRequest::ConsoleDetach { client_id: "c2".into() }).unwrap();
    h.advance(secs(31));
    let after = h.complete_human_tx(TxOutcome::Completed(1), None);
    assert!(human_txs(&after).is_empty() && lines_of(&h, "c1").is_empty());
    assert_eq!(core_rejected(&h), [("client_gone_expired".to_string(), 9)]);
}

/// 同一批裡較早的一行是 reboot：後面已離線者的輸入隨之作廢，留一筆紀錄。
#[test]
fn i485_departed_input_after_a_reboot_line_is_recorded() {
    let h = rig();
    connect(&h, "c1");
    connect(&h, "c2");
    probe_in_flight(&h);
    let from = h.wal_tx_payloads().len();
    key(&h, "c2", b"reboot\r");
    key(&h, "c1", b"echo LATE\r");
    leave(&h, "c1");
    answer(&h);
    h.advance(secs(1));
    assert_eq!(typed_txs(&h, from), ["reboot\n"]);
    assert_eq!(rejections(h.wal_meta_events()), [("reboot_command".to_string(), 10)]);
}

/// SC-31(b)：agent 關閉 lease 時 human lease 已過期（24 小時），暫存的字照孤兒輸入處理。行編輯器裡還有同一行的前半段時合起來算，
/// 不得只執行後半段；lease 期間沒有再打字，前半段就留著。
#[test]
fn i493_expired_lease_does_not_run_only_the_second_half() {
    for during in [b" x\r".as_slice(), b""] {
        let mut h = core();
        h.attach_pty_console("c2", true);
        h.attach_pty_console("c1", true);
        assert!(human_txs(&h.input("c1", b"rm -i")).is_empty(), "前提：c1 是行模式");
        h.rpc(SessionRequest::ConsoleDetach { client_id: "c2".into() }).unwrap();
        h.scan(None);
        assert_eq!(h.core.human_console().ownership.interactive_owner.as_deref(), Some("human:c1"), "前提：c1 可直接輸入");
        let interactive_id = open_agent(&mut h);
        h.input("c1", during);
        h.clock.advance(secs(25 * 3600));
        h.rpc(SessionRequest::InteractiveClose { interactive_id }).unwrap();
        assert_eq!((write_all(&mut h).as_str(), core_rejected(&h)), (if during.is_empty() { "" } else { "rm -i x\r" }, vec![]));
    }
}
