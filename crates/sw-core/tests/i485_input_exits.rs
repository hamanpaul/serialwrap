//! issue 485／492／493：主控台打的字可能停在四處（行編輯器半行、寫入中、暫存、寫入排隊），不論由什麼事件放出來，去向都看
//! 打字的人當下的身分；順序不變、恰好一次、密碼不外洩、離線時整行或都不送。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::Arc;
use std::time::Duration;

use support::{agent_submit, ActorRig, CoreHarness};
use sw_core::human_console::out_ring::OutItem;
use sw_core::human_console::ownership::InputRoute;
use sw_core::human_console::{ConsoleScanSnapshot, ConsoleTransportKind, ScanSource};
use sw_core::mailbox::{ControlEvent, DataEvent};
use sw_core::op_runner::OpOutcome;
use sw_core::deferred::InvalidateReason;
use sw_core::session_core::{Effect, SessionRequest, SessionState};
use sw_core::tx_writer::{FenceReject, FlashMode, OpId, TxClass};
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

/// 這一步的效果裡的丟棄紀錄。
fn rejected_in(fx: &[Effect]) -> Vec<(String, i64)> {
    rejections(fx.iter().filter_map(|e| match e { Effect::WalMeta { meta, .. } => Some(meta.clone()), _ => None }).collect())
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
        // issue 503：沒有 lease 的直接輸入者被 agent lease 暫停後會在結束時還原成直接輸入；要走行編輯器的 "deferred" 也讓另一個
        // console 先拿輸入權。
        if way == "line" || way == "deferred" {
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

// ---------------- v5：回放點、暫時擋下、放不回去、作廢 ----------------

/// 回放途中下一個命令起跑：輸入閘門維持關閉，之後連上的人打的字不會進到那個命令。
#[test]
fn i485_gate_stays_closed_when_a_replay_starts_the_next_command() {
    let mut h = core();
    stream(&mut h, "c1");
    assert_eq!(human_txs(&h.input("c1", b"ls\r")).len(), 1, "前提：在途");
    h.input("c1", b"pwd\r");
    h.attach_pty_console("c2", true);
    h.clock.advance(secs(65));
    let (_, fx) = h.rpc_full(SessionRequest::Submit(agent_submit("uptime")));
    let first = op_of(&fx).expect("前提：agent 命令起跑");
    let (_, fx) = h.rpc_full(SessionRequest::Submit(agent_submit("sleep 9")));
    assert!(op_of(&fx).is_none(), "前提：第二個 agent 命令排隊");
    h.disconnect("c1");
    while h.core.human_console().lane.in_flight().is_some() {
        reject(&mut h, FenceReject::OwnerMismatch);
    }
    let mut running = started(&finish(&mut h, first));
    write_all(&mut h);
    running += usize::from(h.core.foreground_busy());
    assert!(running > 0, "前提：下一個命令執行中");
    assert!(h.fence.with(|f| f.human_admission_blocked), "命令執行中，輸入閘門要關著");
    h.rpc(SessionRequest::ConsoleDetach { client_id: "c2".into() }).unwrap();
    stream(&mut h, "c3");
    assert_eq!(human_txs(&h.input("c3", b"y")), [], "不得寫進執行中的命令");
}

/// 已離線者的整行被寫入端暫時擋下（升級交接凍結、燒錄探測）：留在暫存等下一個回放點，沒有其他事件時不重送；到期留紀錄。
#[test]
fn i485_departed_replay_waits_while_the_writer_is_blocked() {
    for why in [FenceReject::Frozen, FenceReject::Flash] {
        for ends_with_replay_point in [true, false] {
            let mut h = core();
            stream(&mut h, "c1");
            let (adm, _) = h.fg_begin(true);
            h.input("c1", b"ls\r");
            h.disconnect("c1");
            assert_eq!(human_txs(&h.fg_finish(adm)).len(), 1, "前提：整行在途");
            assert_eq!(human_txs(&reject(&mut h, why)), [], "{why:?}：沒有其他事件就不重送");
            if ends_with_replay_point {
                let (adm, _) = h.fg_begin(false);
                h.fg_finish(adm);
                assert_eq!(write_all(&mut h), "ls\r", "{why:?}：下一個回放點送出一次");
                assert_eq!(core_rejected(&h), []);
            } else {
                h.advance(secs(31));
                assert_eq!(core_rejected(&h), [("client_gone_expired".to_string(), 3)], "{why:?}");
            }
        }
    }
}

/// 直送的字在途時離線又被擋下：改以回放再試一次，仍被擋就停下來等。
#[test]
fn i485_departed_raw_input_is_retried_once() {
    let mut h = core();
    stream(&mut h, "c1");
    assert_eq!(human_txs(&h.input("c1", b"ls\r")).len(), 1);
    h.disconnect("c1");
    assert_eq!(human_txs(&reject(&mut h, FenceReject::OwnerMismatch)), [(TxClass::HumanReplay, "ls\r".to_string())]);
    assert_eq!(human_txs(&reject(&mut h, FenceReject::Frozen)), []);
}

/// agent lease 在燒錄探測期間關閉：先前暫存的字留著，燒錄結束後照順序送出。
#[test]
fn i485_stored_input_survives_a_flash_probe() {
    let mut h = core();
    h.attach_pty_console("c1", true);
    let interactive_id = open_agent(&mut h);
    h.input("c1", b"ls\r");
    let flash = |h: &mut CoreHarness, on: bool| {
        let mode = if on { FlashMode::Probe(1) } else { FlashMode::Off };
        h.fence.with(|f| f.flash_mode = mode);
        h.core.human_console_mut().ownership.flash_mode = on;
    };
    flash(&mut h, true);
    h.rpc(SessionRequest::InteractiveClose { interactive_id }).unwrap();
    assert_eq!(h.deferred_len("c1"), 3);
    flash(&mut h, false);
    h.input("c1", b"x");
    assert_eq!(write_all(&mut h), "ls\rx");
    assert!(h.warns().is_empty(), "{:?}", h.warns());
}

/// 同上，還連著的人較早的一行已轉為孤兒輸入：燒錄中取不出去，放回之後仍排在他後打的一行前面。
#[test]
fn i485_stored_lines_keep_order_across_a_flash() {
    let mut h = core();
    h.attach_pty_console("c1", true);
    let interactive_id = open_agent(&mut h);
    h.input("c1", b"date\r");
    h.scan(Some(&[]));
    probe(&h, true);
    h.rpc(SessionRequest::InteractiveClose { interactive_id }).unwrap();
    h.input("c1", b"uptime\r");
    assert_eq!(h.deferred_len("c1"), 7, "前提：後一行暫存");
    let opened = h.rpc(open_req("agent:a", 60.0)).unwrap();
    let interactive_id = opened.get("interactive_id").and_then(PyValue::as_str).expect("interactive_id").to_string();
    assert_eq!(core_rejected(&h), [], "前提：較早的一行還留著");
    h.core.human_console_mut().ownership.flash_mode = true;
    probe(&h, false);
    assert_eq!(human_txs(&h.login_probe_ended()), [], "前提：燒錄中取不出去");
    h.core.human_console_mut().ownership.flash_mode = false;
    h.rpc(SessionRequest::InteractiveClose { interactive_id }).unwrap();
    assert_eq!(lines_of(&h, "c1"), [] as [&str; 0], "較早的一行還沒寫完");
    assert_eq!(write_all(&mut h), "date\r");
    assert_eq!(lines_of(&h, "c1"), ["uptime"]);
}

/// 離線時半行接回快滿的暫存而超過上限：整批丟棄，恰好留一筆紀錄。
#[test]
fn i493_half_line_that_overflows_is_recorded() {
    let mut h = core();
    stream(&mut h, "c1");
    stream(&mut h, "c2");
    h.input("c2", b"0123456789");
    probe(&h, true);
    let mut rest = vec![b'a'; 262_140];
    *rest.last_mut().unwrap() = b'\r';
    h.input("c2", &rest);
    h.disconnect("c2");
    assert_eq!(core_rejected(&h), [("deferred_overflow".to_string(), 262_150)]);
    probe(&h, false);
    let (adm, _) = h.fg_begin(false);
    h.fg_finish(adm);
    assert!(lines_of(&h, "c2").is_empty());
}

/// 密碼提示期間逐鍵打的半行留在行編輯器，接手後在命令執行中打完就離線：送出時整行遮蔽。
#[test]
fn i485_password_half_line_stays_masked_when_leaving() {
    let h = rig();
    connect(&h, "owner");
    connect(&h, "c1");
    h.inject_rx_reader_processed(b"Password: ");
    for typed in [b"s", b"3", b"c", b"r", b"Q", b"W"] {
        key(&h, "c1", typed);
    }
    h.inject_rx_reader_processed(PROMPT_CLOSED);
    h.advance(secs(1));
    leave(&h, "owner");
    scan(&h);
    let id = h.submit_with("sleep 5", |req| req.timeout_s = 20.0);
    h.wait_for("written", |h| txs(h, 0).contains(&"sleep 5\n".to_string()));
    let (from, on_board) = (h.wal_tx_payloads().len(), h.dev.tx_since(0).len());
    key(&h, "c1", b"E");
    key(&h, "c1", b"\r");
    leave(&h, "c1");
    h.inject_rx(b"sleep 5\r\n");
    h.inject_rx(PROMPT);
    h.wait_done(&id);
    h.wait_for("sent", |h| h.dev.tx_since(on_board).ends_with(b"\r"));
    h.wait_for("settled", |h| h.rx.human_in_flight_for_test() == 0);
    h.advance(secs(1));
    assert_eq!(h.dev.tx_since(on_board), b"s3crQWE\r");
    assert_eq!(txs(&h, from), ["\r"], "WAL 只留行終止符");
}

/// 一行的前半段在行編輯器、後半段在暫存或寫入排隊，這時輸入作廢（板子重開、recovery…）：前半段一起作廢並留紀錄，之後按 Enter 不會
/// 執行缺了後半的一行。作廢時整行都還在行編輯器的不受影響（見 `i492_line_leftover.rs`）。
#[test]
fn i485_invalidation_drops_both_parts_of_a_line() {
    for queued in [false, true] {
        let mut h = core();
        stream(&mut h, "c1");
        stream(&mut h, "c2");
        let owner = |h: &mut CoreHarness, id: &str| h.core.human_console_mut().ownership.interactive_owner = Some(format!("human:{id}"));
        if queued {
            owner(&mut h, "c2");
            assert_eq!(human_txs(&h.input("c2", b"ls\r")).len(), 1, "前提：在途");
            owner(&mut h, "c1");
            h.input("c2", b"rm /tmp/a");
            h.input("c1", b"y");
            h.input("c2", b"/b");
            let fx = h.complete_human_tx(TxOutcome::Completed(3), None);
            assert_eq!(human_txs(&fx), [(TxClass::HumanRaw, "y".to_string())], "前提：/b 還排在 y 後面");
        } else {
            h.input("c2", b"rm /tmp/a");
            probe(&h, true);
            h.input("c2", b"/b");
        }
        let metas = h.invalidate(InvalidateReason::BootBanner).into_iter().filter_map(|effect| match effect {
            Effect::WalMeta { meta, .. } => Some(meta),
            _ => None,
        });
        // issue 484：在線 console 的後半段（`/b`，2 bytes）隨作廢被清掉時由本次失效記一筆，前半段（9 bytes）由
        // `drop_torn_lines` 記一筆；兩段是不同的字，各記一筆。
        assert_eq!(
            rejections(metas.collect()),
            [("boot_banner".to_string(), 2), ("boot_banner".to_string(), 9)],
            "queued={queued}"
        );
        probe(&h, false);
        if queued {
            reject(&mut h, FenceReject::InputStale);
        }
        h.input("c2", b"\r");
        assert!(lines_of(&h, "c2").iter().all(String::is_empty), "queued={queued}：{:?}", lines_of(&h, "c2"));
    }
}

/// 板子停在 bootloader 時開的救援 lease，期間有一行暫存：補送兩行到一半時被它撤銷。回傳 interactive_id。
fn rescue_lease_with_a_stored_line() -> (CoreHarness, String) {
    let bootloader = PROFILE.replace("    timeout_s: 2.0", "    bootloader_prompts: ['^=> $']\n    timeout_s: 2.0");
    let mut h = CoreHarness::new(&bootloader);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    stream(&mut h, "c1");
    two_replays(&mut h, b"a\r", b"b\r");
    h.force_state(SessionState::Attached);
    h.set_bridge_health(true, true, true);
    let (epoch, now) = (h.epoch(), h.clock.mono_ns());
    h.rx.append(b"\r\n=> ", now, epoch, 0);
    h.rx(b"\r\n=> ");
    let SessionRequest::InteractiveOpen { owner, timeout_s, command, .. } = open_req("agent:a", 60.0) else { unreachable!() };
    let rescue = SessionRequest::InteractiveOpen { owner, timeout_s, command, allow_attached: true };
    let opened = h.rpc(rescue).unwrap();
    let interactive_id = opened.get("interactive_id").and_then(PyValue::as_str).expect("救援 lease").to_string();
    h.complete_human_tx(TxOutcome::Completed(2), None);
    assert_eq!(h.deferred_len("c1"), 2, "前提：第二行被撤銷、放回暫存");
    (h, interactive_id)
}

/// agent lease 關閉一定是回放點：開啟時沒有人可暫停（救援 lease）、或那個人期間已 detach，都不必等下一次按鍵或 30 秒。
#[test]
fn i485_closing_any_agent_lease_releases_stored_input() {
    let (mut h, interactive_id) = rescue_lease_with_a_stored_line();
    h.rpc(SessionRequest::InteractiveClose { interactive_id }).unwrap();
    assert_eq!(h.deferred_len("c1"), 0);

    let mut h = core();
    h.attach_pty_console("c1", true);
    let interactive_id = open_agent(&mut h);
    h.input("c1", b"ls\r");
    h.rpc(SessionRequest::ConsoleDetach { client_id: "c1".into() }).unwrap();
    assert_eq!(h.core.human_console().lane.in_flight(), None, "lease 期間不寫入");
    h.rpc(SessionRequest::InteractiveClose { interactive_id }).unwrap();
    assert_eq!(write_all(&mut h), "ls\r");
    h.advance(secs(31));
    assert_eq!(core_rejected(&h), []);
}

/// lease 失效時還連著的人：先前按過 Enter 的字已轉為孤兒輸入、還沒送出，他又打一行才離線。兩行照順序各送一次。
#[test]
fn i485_second_batch_after_an_expired_lease_follows_the_first() {
    for (expired, other) in [(true, false), (false, false), (true, true)] {
        let what = format!("expired={expired} other={other}");
        let mut h = core();
        h.attach_pty_console("c1", true);
        if other {
            h.attach_pty_console("c2", true);
        }
        let interactive_id = open_agent(&mut h);
        h.input("c1", b"echo a\r");
        if expired {
            h.clock.advance(secs(25 * 3600));
        } else {
            h.scan(Some(&[]));
        }
        probe(&h, true);
        h.rpc(SessionRequest::InteractiveClose { interactive_id }).unwrap();
        assert!(h.core.human_console().consoles.contains_key("c1"), "{what} 前提：還連著");
        h.input("c1", b"echo b\r");
        assert_eq!(h.deferred_len("c1"), 7, "{what} 前提：第二行暫存");
        if other {
            h.input("c2", b"x");
        }
        h.disconnect("c1");
        probe(&h, false);
        let (adm, _) = h.fg_begin(false);
        h.fg_finish(adm);
        let mut sent = write_all(&mut h);
        sent.extend(lines_of(&h, "c1").iter().map(|line| format!("{line}\r")));
        assert_eq!(sent.replace('x', ""), "echo a\recho b\r", "{what}");
        assert_eq!(core_rejected(&h), [], "{what}");
    }
}

/// 確認期間兩個行模式 console 各打一行，先取出的那一行重開板子：後面的一行作廢並留紀錄，不在重開後的板子上執行。
#[test]
fn i485_line_after_a_reboot_in_the_same_batch_is_dropped() {
    let mut h = core();
    for id in ["c1", "c2", "c3"] {
        stream(&mut h, id);
    }
    probe(&h, true);
    h.input("c2", b"reboot\r");
    h.input("c3", b"ls\r");
    probe(&h, false);
    let metas = h.login_probe_ended().into_iter().filter_map(|effect| match effect {
        Effect::WalMeta { meta, .. } => Some(meta),
        _ => None,
    });
    assert_eq!(rejections(metas.collect()), [("stale_epoch".to_string(), 3)]);
    assert_eq!(lines_of(&h, "c2"), ["reboot"]);
    assert_eq!(lines_of(&h, "c3"), Vec::<String>::new());
}

/// 同一次連線的第二批孤兒輸入與第一批合計超過暫存上限：第一批照樣送出，第二批丟棄並恰好留一筆紀錄。
#[test]
fn i485_second_batch_over_the_limit_is_recorded() {
    let mut h = core();
    h.attach_pty_console("c1", true);
    let interactive_id = open_agent(&mut h);
    let line = |fill: u8| {
        let mut line = vec![fill; 150_000];
        *line.last_mut().unwrap() = b'\r';
        line
    };
    h.input("c1", &line(b'a'));
    h.clock.advance(secs(25 * 3600));
    probe(&h, true);
    h.rpc(SessionRequest::InteractiveClose { interactive_id }).unwrap();
    h.input("c1", &line(b'b'));
    assert_eq!(h.deferred_len("c1"), 150_000, "前提：第二行暫存");
    h.disconnect("c1");
    assert_eq!(core_rejected(&h), [("deferred_overflow".to_string(), 150_000)]);
}

/// 探測期間 c1 打 `reboot`、c2 打一行的後半段；確認結束時 `reboot` 先起跑。c2 的前半段還在行編輯器裡：兩段一起作廢，不執行
/// 缺了後半的一行，也不黏到下一行前面。
#[test]
fn i485_reboot_in_the_same_batch_drops_both_halves() {
    for next in ["", "uptime"] {
        let mut h = core();
        for id in ["owner", "c1", "c2"] {
            stream(&mut h, id);
        }
        h.input("c2", b"rm -rf /tmp/a");
        probe(&h, true);
        h.input("c1", b"reboot\r");
        h.input("c2", b"/cache\r");
        assert_eq!((h.deferred_len("c1"), h.deferred_len("c2")), (7, 7), "前提：都在暫存");
        probe(&h, false);
        let fx = h.login_probe_ended();
        let op = op_of(&fx).expect("前提：reboot 起跑");
        assert_eq!(rejected_in(&fx), [("stale_epoch".to_string(), 13), ("stale_epoch".to_string(), 7)]);
        finish(&mut h, op);
        h.input("c2", format!("{next}\r").as_bytes());
        assert_eq!(lines_of(&h, "c2"), [next]);
    }
}

/// 一次貼上 `reboot` 與下一行的前半段，後半段在下一包；排隊時失去輸入權，輪到它們時 `reboot` 起跑、後半段隨之清掉：前半段也丟。
/// 同一包裡完整的行不受影響，和分開打一樣照順序執行。
#[test]
fn i485_line_split_by_a_reboot_in_the_same_paste_is_dropped() {
    let mut h = core();
    h.attach_pty_console("c1", true);
    assert_eq!(human_txs(&h.input("c1", b"ls\r")).len(), 1, "前提：直送");
    h.input("c1", b"reboot\rdate\rrm -rf /tmp/a");
    h.input("c1", b"/cache\r");
    let interactive_id = h.core.active_lease().expect("前提：human lease").interactive_id.clone();
    h.rpc(SessionRequest::InteractiveClose { interactive_id }).unwrap();
    assert_ne!(owner(&h).as_deref(), Some("human:c1"), "前提：c1 失去輸入權");
    let fx = h.complete_human_tx(TxOutcome::Completed(3), None);
    let op = op_of(&fx).expect("前提：reboot 起跑");
    // 後半段還在排隊，隨這次作廢記錄（issue 484）；前半段在行編輯器裡，輪到它時才丟。
    assert_eq!(rejected_in(&fx), [("reboot_command".to_string(), 7), ("stale_epoch".to_string(), 13)]);
    finish(&mut h, op);
    h.input("c1", b"\r");
    assert_eq!(lines_of(&h, "c1"), ["reboot", "date", ""]);
}

/// 離線者的 `reboot` 與輸入權擁有者的一行在同一批取出：`reboot` 起跑後，擁有者那一行隨之作廢並留下紀錄。
#[test]
fn i485_owner_line_after_a_departed_reboot_is_recorded() {
    let mut h = core();
    stream(&mut h, "c1");
    stream(&mut h, "c2");
    probe(&h, true);
    h.input("c2", b"reboot\r");
    h.disconnect("c2");
    h.input("c1", b"cat /proc/mtd\r");
    probe(&h, false);
    let fx = h.login_probe_ended();
    op_of(&fx).expect("前提：reboot 起跑");
    assert_eq!(rejected_in(&fx), [("stale_epoch".to_string(), 14)]);
    assert_eq!(h.deferred_len("c1"), 0);
}

/// 後半段在送到 session 時就被丟掉（作廢前讀到的舊輸入、連線中斷、暫存超過上限）：行編輯器裡的前半段一起丟。
#[test]
fn i485_dropping_the_second_half_drops_the_first() {
    for why in ["stale_epoch", "no_active_epoch", "deferred_overflow"] {
        let mut h = core();
        stream(&mut h, "owner");
        stream(&mut h, "c1");
        h.input("c1", b"rm -rf /tmp/a");
        let before = h.core.generations().input_epoch;
        let fx = match why {
            "stale_epoch" => {
                h.invalidate(InvalidateReason::BootBanner);
                let client_lifetime = h.core.human_console().consoles["c1"].client_lifetime;
                h.data(DataEvent::ConsoleInputBytes {
                    client_id: "c1".into(),
                    client_lifetime,
                    input_epoch: before,
                    bytes: b"/cache\r".to_vec(),
                })
            }
            "no_active_epoch" => {
                let epoch = h.fence.with(|f| f.active_epoch.take());
                let fx = h.input("c1", b"/cache\r");
                h.fence.with(|f| f.active_epoch = epoch);
                fx
            }
            _ => {
                probe(&h, true);
                let fx = h.input("c1", &vec![b'x'; 262_145]);
                probe(&h, false);
                fx
            }
        };
        // 輸入世代已變的每一段都留紀錄（issue 484）；另外兩種照舊只有警告。
        let mut expected = vec![(why.to_string(), 13)];
        if why == "stale_epoch" {
            expected.push((why.to_string(), 7));
        }
        assert_eq!(rejected_in(&fx), expected, "{why}");
        h.input("c1", b"\r");
        // 暫存超過上限時後半段還沒打完（issue 498）：這個 Enter 結束的是被丟掉的那一行。
        let lines: &[&str] = if why == "deferred_overflow" { &[] } else { &[""] };
        assert_eq!(lines_of(&h, "c1"), lines, "{why}");
    }
}

/// 同名 console 重新連上之後，舊連線遲到的輸入被丟掉：不影響新連線正在打的一行。
#[test]
fn i485_late_input_of_an_old_connection_keeps_the_new_line() {
    let mut h = core();
    stream(&mut h, "owner");
    stream(&mut h, "c1");
    let old = h.core.human_console().consoles["c1"].client_lifetime;
    h.disconnect("c1");
    h.invalidate(InvalidateReason::BootBanner);
    stream(&mut h, "c1");
    h.input("c1", b"upt");
    let now = h.core.generations().input_epoch;
    for input_epoch in [now, now - 1] {
        let bytes = b"zz\r".to_vec();
        h.data(DataEvent::ConsoleInputBytes { client_id: "c1".into(), client_lifetime: old, input_epoch, bytes });
    }
    h.input("c1", b"ime\r");
    assert_eq!(lines_of(&h, "c1"), ["uptime"]);
}

/// 一次貼上 `reboot` 與下一行的前半段，後半段還沒打：前半段留著，接著打完就是完整的一行。
#[test]
fn i485_half_line_pasted_after_a_reboot_can_be_finished() {
    let mut h = core();
    stream(&mut h, "owner");
    stream(&mut h, "c1");
    let op = op_of(&h.input("c1", b"reboot\rda")).expect("前提：reboot 起跑");
    finish(&mut h, op);
    h.input("c1", b"te\r");
    assert_eq!(lines_of(&h, "c1"), ["reboot", "date"]);
    assert_eq!(core_rejected(&h), []);
}

/// agent 的 interactive-send 還在途時 lease 就關閉：期間按過 Enter 的字在送完之後補送，打字者已離線也一樣。
#[test]
fn i485_lease_closed_during_a_send_releases_stored_input() {
    for gone in [false, true] {
        let mut h = core();
        h.attach_pty_console("c1", true);
        let interactive_id = open_agent(&mut h);
        h.input("c1", b"ls\r");
        let send = SessionRequest::InteractiveSend { interactive_id: interactive_id.clone(), data: "q".into(), encoding: "plain".into() };
        let (_rx, fx) = h.rpc_deferred(send);
        let op_id = op_of(&fx).expect("前提：send 在途");
        if gone {
            h.rpc(SessionRequest::ConsoleDetach { client_id: "c1".into() }).unwrap();
        }
        h.rpc(SessionRequest::InteractiveClose { interactive_id }).unwrap();
        sent(&mut h, op_id);
        assert_eq!(write_all(&mut h), "ls\r", "gone={gone}");
        h.advance(secs(31));
        assert_eq!(core_rejected(&h), [], "gone={gone}");
    }
}

/// 同上，但在線的人那一行是開 lease 之前就在途、lease 關閉後才被擋下：send 一送完就補送，不必等下一次按鍵。
#[test]
fn i485_rejected_write_is_resent_when_the_send_ends() {
    let mut h = core();
    h.attach_pty_console("c1", true);
    h.input("c1", b"ls\r");
    let interactive_id = open_agent(&mut h);
    let send = SessionRequest::InteractiveSend { interactive_id: interactive_id.clone(), data: "q".into(), encoding: "plain".into() };
    let (_rx, fx) = h.rpc_deferred(send);
    let op_id = op_of(&fx).expect("前提：send 在途");
    h.rpc(SessionRequest::InteractiveClose { interactive_id }).unwrap();
    reject(&mut h, FenceReject::OwnerMismatch);
    assert_eq!(h.deferred_len("c1"), 3, "前提：send 還在途，被擋下的字先暫存");
    sent(&mut h, op_id);
    assert_eq!(write_all(&mut h), "ls\r");
}

/// lease 過期時還連著的人：期間暫存的字補送到一半被擋下，後來打的字還有兩段在寫入排隊。全部照打字順序送出。
#[test]
fn i485_later_typing_waits_for_own_interrupted_replay() {
    let mut h = core();
    h.attach_pty_console("c1", true);
    open_agent(&mut h);
    h.input("c1", b"\r");
    h.input("c1", b"date\r");
    h.clock.advance(secs(25 * 3600));
    let fx = h.advance(secs(1));
    assert_eq!(human_txs(&fx).len(), 1, "前提：lease 過期，補送第一段在途：{:?}", human_txs(&fx));
    h.scan(None);
    assert!(matches!(h.core.human_console().ownership.peek_route("c1"), InputRoute::Raw { .. }), "前提：掃描給回輸入權");
    h.input("c1", b"uptime\r");
    h.input("c1", b"ls\r");
    let (suspended, _) = h.human_suspend_begin();
    h.human_suspend_end(suspended);
    reject(&mut h, FenceReject::ReplayRevoked);
    assert_eq!(write_all(&mut h), "\rdate\ruptime\rls\r");
}

/// 同上，但人已回到行模式：後來打的整行等補送的那一段確定寫出去才成為命令。補送連續兩次被擋下，也不會先執行後打的。
#[test]
fn i485_line_typed_during_own_replay_runs_after_it() {
    let mut h = core();
    h.attach_pty_console("c1", true);
    open_agent(&mut h);
    h.input("c1", b"date\r");
    h.clock.advance(secs(25 * 3600));
    assert_eq!(human_txs(&h.advance(secs(1))).len(), 1, "前提：lease 過期，補送在途");
    assert!(matches!(h.core.human_console().ownership.peek_route("c1"), InputRoute::Line), "前提：回到行模式");
    h.input("c1", b"uptime\r");
    let fx = reject(&mut h, FenceReject::Frozen);
    assert_eq!((human_txs(&fx).len(), started(&fx)), (1, 0), "後打的一行接在後面，補送重來一次");
    let fx = reject(&mut h, FenceReject::Frozen);
    assert_eq!((human_txs(&fx).len(), started(&fx)), (0, 0), "又被擋下就一起等，不先執行後打的，也不空轉重送");
    h.input("c1", b"ls\r");
    let fx = h.complete_human_tx(TxOutcome::Completed(5), None);
    let op = op_of(&fx).expect("補送寫完才執行");
    finish(&mut h, op);
    assert_eq!(lines_of(&h, "c1"), ["uptime", "ls"]);
}

/// 同上，打完那一行就離線：整行仍等他自己的補送寫完才執行；補送被擋下時兩段一起放回，順序不變。
#[test]
fn i485_line_of_a_departed_typist_runs_after_own_replay() {
    for blocked in [false, true] {
        let mut h = core();
        h.attach_pty_console("c1", true);
        open_agent(&mut h);
        h.input("c1", b"date\r");
        h.clock.advance(secs(25 * 3600));
        h.advance(secs(1));
        h.input("c1", b"uptime\r");
        let fx = reject(&mut h, FenceReject::Frozen);
        assert_eq!((human_txs(&fx).len(), h.deferred_len("c1")), (1, 7), "前提：補送在途，後一行暫存");
        h.disconnect("c1");
        assert_eq!(lines_of(&h, "c1"), [] as [&str; 0], "blocked={blocked}：補送寫完之前不提交");
        if blocked {
            reject(&mut h, FenceReject::Frozen);
            assert_eq!(lines_of(&h, "c1"), [] as [&str; 0], "被擋下就一起等");
            let (adm, _) = h.fg_begin(false);
            h.fg_finish(adm);
            assert_eq!(write_all(&mut h), "date\ruptime\r", "同一次連線的兩段合成一批補送");
        } else {
            assert_eq!(started(&h.complete_human_tx(TxOutcome::Completed(5), None)), 1);
            assert_eq!(lines_of(&h, "c1"), ["uptime"]);
        }
        assert_eq!(core_rejected(&h), [], "blocked={blocked}");
    }
}

/// `session recover` 受理時關閉 agent lease：期間暫存的字不搶在救援鍵之前寫到板子，救援開始時照舊作廢；之後打的字照常送出。
#[test]
fn i485_recover_does_not_write_stored_input_before_the_rescue_keys() {
    for gone in [false, true] {
        let mut h = core();
        h.attach_pty_console("c1", true);
        open_agent(&mut h);
        h.input("c1", b"ls\r");
        if gone {
            h.rpc(SessionRequest::ConsoleDetach { client_id: "c1".into() }).unwrap();
        }
        let (_rx, fx) = h.rpc_deferred(SessionRequest::Recover { force: false, timeout_s: 5.0 });
        let op_id = op_of(&fx).expect("前提：救援起跑");
        assert!(h.core.active_lease().is_none_or(|lease| lease.is_human()), "前提：agent lease 已關閉");
        assert_eq!(h.core.human_console().lane.in_flight(), None, "gone={gone}：救援鍵之前不寫入");
        let (reply, _ack) = crossbeam_channel::bounded(1);
        let epoch = h.epoch();
        h.feed(ControlEvent::RecoveryStart { op_id, epoch, reply });
        assert_eq!(h.core.human_console().lane.in_flight(), None, "gone={gone}");
        assert!(h.warns().iter().any(|w| w.contains("recovery")), "gone={gone}：{:?}", h.warns());
        finish(&mut h, op_id);
        if !gone {
            assert_eq!(human_txs(&h.input("c1", b"uptime\r")), [(TxClass::HumanRaw, "uptime\r".to_string())]);
        }
    }
}

/// 同上，但 session 還沒 READY：recover 走重探。暫存的字等重探結束才送出，不插進探測裡，也不遺失。
#[test]
fn i485_recover_by_reprobe_sends_stored_input_after_the_probe() {
    let (mut h, _) = rescue_lease_with_a_stored_line();
    let (_rx, fx) = h.rpc_deferred(SessionRequest::Recover { force: false, timeout_s: 5.0 });
    assert!(h.core.active_lease().is_none(), "前提：agent lease 已關閉");
    assert_eq!(human_txs(&fx), [], "重探之前不寫入");
    assert_eq!(h.deferred_len("c1"), 2);
    assert!(h.fence.with(|f| f.login_probe_guard.is_some()), "前提：重探在途");
    h.scan(None);
    assert!(matches!(h.core.human_console().ownership.peek_route("c1"), InputRoute::Raw { .. }), "前提：掃描給回輸入權");
    assert_eq!(h.deferred_len("c1"), 2, "重探還沒結束");
    probe(&h, false);
    assert_eq!(human_txs(&h.login_probe_ended()), [(TxClass::HumanReplay, "b\r".to_string())]);
}

/// 行模式的一行已完整寫出之後才被 release 中止：中止紀錄的 `tx_outcome` 是 `complete`，命令紀錄遮蔽的密碼行也一樣。
#[test]
fn i497_abort_record_counts_the_real_password_line() {
    for secret in [false, true] {
        let mut h = core();
        stream(&mut h, "owner");
        stream(&mut h, "c1");
        if secret {
            h.rx.observe_password_prompt_bytes(b"Password: ");
        }
        let op = op_of(&h.input("c1", b"s3cr3tPW\r")).expect("前提：起跑");
        let _rx = h.rpc_deferred(SessionRequest::Release { source: "cli".into(), reason: PyValue::Null });
        let (epoch, stop) = h.pending_stop();
        h.receipt(epoch, stop).confirmed(op, 9).feed();
        let outcome = h.wal_meta_events().into_iter().find_map(|meta| {
            (meta.get("event").and_then(PyValue::as_str) == Some("command_aborted_in_flight"))
                .then(|| meta.get("tx_outcome").and_then(PyValue::as_str).unwrap_or_default().to_string())
        });
        assert_eq!(outcome.as_deref(), Some("complete"), "secret={secret}");
    }
}

/// issue 497：密碼提示期間以行模式打的一行，命令紀錄不留原文；板子照樣收到，下一行照常記錄。
#[test]
fn i497_password_line_is_redacted_in_the_command_record() {
    let mut h = core();
    stream(&mut h, "owner");
    stream(&mut h, "c1");
    h.rx.observe_password_prompt_bytes(b"Password: ");
    h.input("c1", b"s3cr3tPW\r");
    let record = h.last_human_command().expect("前提：成為命令");
    assert_eq!(record.get("command").and_then(PyValue::as_str), Some("<redacted>"));
    assert!(!format!("{record:?}").contains("s3cr3tPW"), "{record:?}");

    let h = rig();
    connect(&h, "owner");
    connect(&h, "c1");
    h.inject_rx_reader_processed(b"Password: ");
    let from = h.dev.tx_since(0).len();
    key(&h, "c1", b"s3cr3tPW\r");
    h.wait_for("sent", |h| h.dev.tx_since(from).ends_with(b"\n"));
    assert_eq!(h.dev.tx_since(from), b"s3cr3tPW\n", "板子收到原本的內容");

    let mut h = core();
    stream(&mut h, "owner");
    stream(&mut h, "c1");
    h.input("c1", b"uptime\r");
    assert_eq!(lines_of(&h, "c1"), ["uptime"], "一般命令的紀錄不變");
}

// ---------------- issue 499：先打的整行還在排隊，後打的字不得先到板子 ----------------

/// agent 有兩筆命令（一筆在跑、一筆排隊）時接上 c1，再打 `lines`；回傳在跑的那一筆。
fn lines_behind_two_commands(h: &mut CoreHarness, kind: ConsoleTransportKind, lines: &[u8]) -> OpId {
    let (_, fx) = h.rpc_full(SessionRequest::Submit(agent_submit("sleep 1")));
    let running = op_of(&fx).expect("第一筆起跑");
    let (reply, _) = h.rpc_full(SessionRequest::Submit(agent_submit("sleep 2")));
    assert_eq!(reply.unwrap().get("ok").and_then(PyValue::as_bool), Some(true), "第二筆排隊");
    if kind == ConsoleTransportKind::Pty {
        h.attach_pty_console("c1", true);
    } else {
        h.connect_stream_console("c1", kind);
    }
    h.input("c1", lines);
    running
}

/// c1 打的整行，依開始執行的順序。
fn started_lines(h: &CoreHarness) -> Vec<String> {
    h.reg
        .records_for_test()
        .into_iter()
        .filter(|r| r.get("source").and_then(PyValue::as_str) == Some("human:c1") && r.get("started_at").and_then(PyValue::as_str).is_some())
        .filter_map(|r| r.get("command").and_then(PyValue::as_str).map(str::to_string))
        .collect()
}

fn owner(h: &CoreHarness) -> Option<String> {
    h.core.human_console().ownership.interactive_owner.clone()
}

/// 兩行都跑完才取得直接輸入權；等候期間打的半行接在取得之後的下一次輸入前面，一個字都不先送。
#[test]
fn i499_typing_waits_for_queued_lines() {
    for kind in [ConsoleTransportKind::Pty, ConsoleTransportKind::Com0com, ConsoleTransportKind::TcpTelnet] {
        let mut h = core();
        let mut op = lines_behind_two_commands(&mut h, kind, b"uptime\rdate\r");
        h.input("c1", b"ec");
        for expected in [vec![], vec!["uptime"], vec!["uptime", "date"]] {
            let fx = finish(&mut h, op);
            assert_eq!(human_txs(&fx), [], "{kind:?}：還有整行在排隊");
            op = op_of(&fx).unwrap_or_else(|| panic!("{kind:?} {expected:?}：下一筆沒有起跑；lease={:?} 輸入權={:?} 紀錄={:?}", h.core.active_lease().map(|l| l.owner.clone()), owner(&h), h.reg.records_for_test()));
            assert_eq!(started_lines(&h), expected, "{kind:?}");
            assert_eq!(owner(&h), None, "{kind:?}");
        }
        let fx = finish(&mut h, op);
        assert_eq!((human_txs(&fx), op_of(&fx)), (vec![], None), "{kind:?}");
        assert_eq!(owner(&h).as_deref(), Some("human:c1"), "{kind:?}：排隊的都跑完就取得");
        h.input("c1", b"ho\r");
        assert_eq!(write_all(&mut h), "echo\r", "{kind:?}");
    }
}

/// 等候期間接上的另一個 console 不會搶走輸入權。
#[test]
fn i499_later_console_does_not_take_the_turn() {
    let mut h = core();
    let op = lines_behind_two_commands(&mut h, ConsoleTransportKind::Com0com, b"date\r");
    let op = op_of(&finish(&mut h, op)).expect("第二筆起跑");
    stream(&mut h, "c2");
    let op = op_of(&finish(&mut h, op)).expect("date 起跑");
    finish(&mut h, op);
    assert_eq!(owner(&h).as_deref(), Some("human:c1"));
}

/// 排隊的整行被取消：目前命令結束時就取得，不再等它。
#[test]
fn i499_cancelled_line_does_not_strand_the_console() {
    let mut h = core();
    let first = lines_behind_two_commands(&mut h, ConsoleTransportKind::Com0com, b"date\r");
    let second = op_of(&finish(&mut h, first)).expect("第二筆起跑");
    let record = h.reg.records_for_test().into_iter().find(|r| r.get("source").and_then(PyValue::as_str) == Some("human:c1")).expect("date 的紀錄");
    h.reg.cancel(record.get("cmd_id").and_then(PyValue::as_str).unwrap(), "t");
    finish(&mut h, second);
    assert_eq!(owner(&h).as_deref(), Some("human:c1"));
}

/// 命令逾時，恢復時清掉排隊的整行：板子恢復後，定期掃描就取得輸入權，打的字直接送出。
#[test]
fn i499_line_flushed_by_recovery_does_not_strand_the_console() {
    let h = rig();
    let hung = h.submit_with("sleep 99", |req| req.timeout_s = 2.0);
    h.wait_for("已寫出", |h| txs(h, 0).contains(&"sleep 99\n".to_string()));
    connect(&h, "c1");
    key(&h, "c1", b"date\r");
    h.advance(secs(3));
    for _ in 0..20 {
        h.inject_rx(b"\r\n");
        h.inject_rx(PROMPT);
        h.advance(secs(1));
    }
    h.wait_done(&hung);
    h.wait_for("READY", |h| h.get_state().get("state").and_then(PyValue::as_str) == Some("READY"));
    scan(&h);
    let from = h.wal_tx_payloads().len();
    assert!(!txs(&h, 0).iter().any(|tx| tx.contains("date")), "前提：排隊的整行已清掉 {:?}", txs(&h, 0));
    key(&h, "c1", b"x");
    h.wait_for("直接送出", |h| typed_txs(h, from) == ["x"]);
}

/// 互動命令的那一行已送出。
fn sent(h: &mut CoreHarness, op_id: OpId) {
    let epoch = h.epoch();
    h.feed(ControlEvent::OpFinished { op_id, epoch, outcome: OpOutcome::Sent { bytes: 1 }, after_rx_seq: None });
}

/// 整行打開互動程式，或逾時升格：排在後面的整行不送進那支程式，輸入權立刻給。
#[test]
fn i499_running_program_gets_the_keys_at_once() {
    for (kind, line, timed_out) in [
        (ConsoleTransportKind::Pty, "vi x", false),
        (ConsoleTransportKind::Com0com, "vi x", false),
        (ConsoleTransportKind::Pty, "sleep 99", true),
        (ConsoleTransportKind::Com0com, "sleep 99", true),
    ] {
        let mut h = core();
        let op = lines_behind_two_commands(&mut h, kind, format!("{line}\rdate\r").as_bytes());
        let op = op_of(&finish(&mut h, op)).expect("第二筆起跑");
        let op = op_of(&finish(&mut h, op)).expect("第一行起跑");
        if timed_out {
            let epoch = h.epoch();
            h.feed(ControlEvent::OpFinished {
                op_id: op,
                epoch,
                outcome: OpOutcome::PromptTimeout { stdout: String::new(), last_rx_wal_seq: None },
                after_rx_seq: None,
            });
        } else {
            sent(&mut h, op);
        }
        let what = format!("{kind:?} {line:?}");
        assert_eq!(started_lines(&h), [line, "date"], "{what}：date 出列");
        let date = h.reg.records_for_test().into_iter().find(|r| r.get("command").and_then(PyValue::as_str) == Some("date")).unwrap();
        assert_eq!(date.get("error_code").and_then(PyValue::as_str), Some("SESSION_INTERACTIVE_BUSY"), "{what}");
        assert_eq!(owner(&h).as_deref(), Some("human:c1"), "{what}");
        h.input("c1", b"q");
        assert_eq!(write_all(&mut h), "q", "{what}");
    }
}

/// 只有主控台打的整行算數：RPC 命令把來源寫成這個 console，不會讓它等。
#[test]
fn i499_commands_claiming_the_console_do_not_hold_it_back() {
    let mut h = core();
    let (_, fx) = h.rpc_full(SessionRequest::Submit(agent_submit("sleep 1")));
    let op = op_of(&fx).expect("第一筆起跑");
    let mut claimed = agent_submit("date");
    claimed.source = "human:c1".into();
    h.rpc(SessionRequest::Submit(claimed)).unwrap();
    stream(&mut h, "c1");
    op_of(&finish(&mut h, op)).expect("第二筆起跑");
    assert_eq!(owner(&h).as_deref(), Some("human:c1"));
}

/// 命令執行中、agent lease 期間、確認探測途中的定期掃描，都不提早放行還在等的 console。
#[test]
fn i499_scan_does_not_open_the_gate_early() {
    for kind in [ConsoleTransportKind::Pty, ConsoleTransportKind::Com0com] {
        let mut h = core();
        let op = lines_behind_two_commands(&mut h, kind, b"date\r");
        let quiet = |h: &mut CoreHarness, what: &str| {
            let fx = h.scan(None);
            assert_eq!(human_txs(&fx), [], "{kind:?} {what}");
            assert_ne!(owner(h).as_deref(), Some("human:c1"), "{kind:?} {what}");
        };
        quiet(&mut h, "agent 第一筆執行中");
        assert!(h.fence.with(|f| f.human_admission_blocked), "{kind:?}");
        h.input("c1", b"x");
        let op = op_of(&finish(&mut h, op)).expect("第二筆起跑");
        quiet(&mut h, "agent 第二筆執行中");
        assert!(h.fence.with(|f| f.human_admission_blocked), "{kind:?}");
        let op = op_of(&finish(&mut h, op)).expect("date 起跑");
        quiet(&mut h, "自己的整行執行中");
        assert!(h.fence.with(|f| f.human_admission_blocked), "{kind:?}");
        finish(&mut h, op);
        assert_eq!(owner(&h).as_deref(), Some("human:c1"), "{kind:?}");
    }
    // agent 的互動命令排在整行前面：整行照既有規則被拒，lease 關閉後由掃描給回輸入權。
    let mut h = core();
    let (_, fx) = h.rpc_full(SessionRequest::Submit(agent_submit("sleep 1")));
    let op = op_of(&fx).expect("第一筆起跑");
    let mut top = agent_submit("top");
    top.mode = "interactive".into();
    h.rpc(SessionRequest::Submit(top)).unwrap();
    stream(&mut h, "c1");
    h.input("c1", b"date\r");
    let op = op_of(&finish(&mut h, op)).expect("top 起跑");
    sent(&mut h, op);
    assert_eq!(owner(&h).as_deref(), Some("agent"));
    assert_eq!(human_txs(&h.scan(None)), []);
    assert_eq!(owner(&h).as_deref(), Some("agent"), "agent lease 期間不變");
    let lease = h.core.active_lease().expect("agent lease").interactive_id.clone();
    h.rpc(SessionRequest::InteractiveClose { interactive_id: lease }).unwrap();
    h.scan(None);
    assert_eq!(owner(&h).as_deref(), Some("human:c1"));
}

/// 排隊的整行在沒有命令執行時離開佇列（離線者的回放送出期間被取消）：之後沒有命令會再結束，由定期掃描補授。
#[test]
fn i499_scan_grants_when_no_command_will_finish() {
    let mut h = core();
    stream(&mut h, "c0");
    let (_, fx) = h.rpc_full(SessionRequest::Submit(agent_submit("sleep 1")));
    let op = op_of(&fx).expect("第一筆起跑");
    h.input("c0", b"ls\r");
    h.disconnect("c0");
    stream(&mut h, "c1");
    h.input("c1", b"date\r");
    let fx = finish(&mut h, op);
    assert_eq!((human_txs(&fx).len(), op_of(&fx)), (1, None), "前提：離線者的回放在途，整行還在排隊");
    let record = h.reg.records_for_test().into_iter().find(|r| r.get("source").and_then(PyValue::as_str) == Some("human:c1")).expect("date 的紀錄");
    let cmd_id = record.get("cmd_id").and_then(PyValue::as_str).unwrap().to_string();
    h.reg.cancel(&cmd_id, "t");
    h.rpc(SessionRequest::CancelQueued { cmd_id }).unwrap();
    assert_eq!(write_all(&mut h), "ls\r");
    assert_eq!(owner(&h), None, "前提：沒有命令會再結束");
    h.scan(None);
    assert_eq!(owner(&h).as_deref(), Some("human:c1"));
}

/// 命令執行中又接上 console 時，不搶在等候者前面成為 resume 後的主人。
#[test]
fn i499_console_joining_while_suspended_does_not_take_the_turn() {
    let mut h = core();
    let op = lines_behind_two_commands(&mut h, ConsoleTransportKind::Com0com, b"date\r");
    let (adm, _) = h.fg_begin(true);
    stream(&mut h, "c2");
    h.fg_finish(adm);
    let op = op_of(&finish(&mut h, op)).expect("第二筆起跑");
    let op = op_of(&finish(&mut h, op)).expect("date 起跑");
    finish(&mut h, op);
    assert_eq!(owner(&h).as_deref(), Some("human:c1"));
}

/// issue 499 的原始步驟：整行是 `reboot`。後打的 `ec` 不先送；板子重開後照既有規則作廢並留下一筆紀錄。
#[test]
fn i499_text_typed_after_a_queued_reboot_is_dropped_with_a_record() {
    for kind in [ConsoleTransportKind::Pty, ConsoleTransportKind::Com0com] {
        let mut h = core();
        let mut op = lines_behind_two_commands(&mut h, kind, b"reboot\r");
        for running in ["第一筆", "第二筆", "reboot"] {
            h.input("c1", if running == "第二筆" { b"ec" } else { b"" });
            let fx = finish(&mut h, op);
            assert_eq!(human_txs(&fx), [], "{kind:?} {running}");
            if running != "reboot" {
                op = op_of(&fx).expect("下一筆起跑");
            }
        }
        assert_eq!(started_lines(&h), ["reboot"], "{kind:?}");
        h.input("c1", b"x");
        assert_eq!(write_all(&mut h), "x", "{kind:?}");
        assert_eq!(core_rejected(&h), [("stale_epoch".to_string(), 2)], "{kind:?}");
    }
}

/// 行模式的 console 有整行在排隊、輸入權剛好空著（離線者的回放在途）：定期掃描等那一行跑完才把輸入權給它。
#[test]
fn i499_self_heal_waits_for_queued_lines() {
    let mut h = core();
    stream(&mut h, "c0");
    stream(&mut h, "c1");
    let (_, fx) = h.rpc_full(SessionRequest::Submit(agent_submit("sleep 1")));
    let op = op_of(&fx).expect("第一筆起跑");
    h.input("c0", b"ls\r");
    h.input("c1", b"date\r");
    h.disconnect("c0");
    assert_eq!(human_txs(&finish(&mut h, op)).len(), 1, "前提：離線者的回放在途");
    h.scan(None);
    assert_eq!(owner(&h), None, "date 還在排隊");
    let (_, _, payload) = h.human_tx().last().cloned().unwrap();
    let date = op_of(&h.complete_human_tx(TxOutcome::Completed(payload.len()), None)).expect("date 起跑");
    finish(&mut h, date);
    h.scan(None);
    assert_eq!(owner(&h).as_deref(), Some("human:c1"));
}

/// 整行還在排隊時做一次 self-test（暫停又恢復主控台）：恢復時不提早給輸入權。
#[test]
fn i499_resuming_after_a_self_test_keeps_waiting() {
    let mut h = core();
    stream(&mut h, "c0");
    let (_, fx) = h.rpc_full(SessionRequest::Submit(agent_submit("sleep 1")));
    let op = op_of(&fx).expect("第一筆起跑");
    h.input("c0", b"ls\r");
    h.disconnect("c0");
    h.attach_pty_console("c1", true);
    h.input("c1", b"date\r");
    assert_eq!(human_txs(&finish(&mut h, op)).len(), 1, "前提：離線者的回放在途");
    assert!(h.human_suspend_begin().0, "前提：暫停了 c1 的 lease");
    h.human_suspend_end(true);
    assert_eq!(owner(&h), None, "date 還在排隊");
}

/// c1 打的整行與結果：有錯誤碼就是錯誤碼，否則是狀態。
fn line_results(h: &CoreHarness) -> Vec<(String, String)> {
    let text = |r: &sw_proto::pyjson::PyDict, key: &str| r.get(key).and_then(PyValue::as_str).unwrap_or_default().to_string();
    h.reg
        .records_for_test()
        .iter()
        .filter(|r| text(r, "source") == "human:c1")
        .map(|r| (text(r, "command"), if text(r, "error_code").is_empty() { text(r, "status") } else { text(r, "error_code") }))
        .collect()
}

/// 互動程式已經取得輸入權，同一個人又開了下一支：後面的整行不能送進執行中的程式。前一行逾時升格時也一樣。
#[test]
fn i499_line_after_two_programs_is_refused() {
    for (kind, first) in [
        (ConsoleTransportKind::Pty, "vi a"),
        (ConsoleTransportKind::Com0com, "vi a"),
        (ConsoleTransportKind::TcpTelnet, "vi a"),
        (ConsoleTransportKind::Com0com, "sleep 99"),
    ] {
        let what = format!("{kind:?} {first}");
        let mut h = core();
        let op = lines_behind_two_commands(&mut h, kind, format!("{first}\rvi b\rdate\r").as_bytes());
        let op = op_of(&finish(&mut h, op)).expect("第二筆起跑");
        let mut fx = finish(&mut h, op);
        for expected in [first, "vi b"] {
            assert_eq!(started_lines(&h).last().map(String::as_str), Some(expected), "前提 {what}");
            let (op_id, epoch) = (op_of(&fx).expect("前提：起跑"), h.epoch());
            let outcome = if expected == "sleep 99" {
                OpOutcome::PromptTimeout { stdout: String::new(), last_rx_wal_seq: None }
            } else {
                OpOutcome::Sent { bytes: 1 }
            };
            fx = h.feed(ControlEvent::OpFinished { op_id, epoch, outcome, after_rx_seq: None });
        }
        assert_eq!(owner(&h).as_deref(), Some("human:c1"), "前提 {what}：直接操作 vi");
        assert_eq!(op_of(&fx), None, "{what}：date 會送進執行中的 vi");
        assert_eq!(line_results(&h).last().unwrap(), &("date".to_string(), "SESSION_INTERACTIVE_BUSY".to_string()), "{what}");
    }
}

/// 離線者先打的字還在寫入、被擋下放回時，他後打的整行要排在後面，不能趁定期掃描先執行。
#[test]
fn i493_departed_line_waits_for_own_earlier_input() {
    let mut h = core();
    h.attach_pty_console("c1", true);
    // c1 的 human lease 過期；agent 的互動命令還在寫入時 lease 就被關閉，c1 先打的字成為孤兒輸入。
    h.clock.advance(secs(25 * 3600));
    let mut top = agent_submit("top");
    top.mode = "interactive".into();
    let (_, fx) = h.rpc_full(SessionRequest::Submit(top));
    let (top, epoch) = (op_of(&fx).expect("前提：top 起跑"), h.epoch());
    h.input("c1", b"date\r");
    let interactive_id = h.core.active_lease().filter(|l| !l.is_human()).expect("前提：agent lease").interactive_id.clone();
    h.rpc(SessionRequest::InteractiveClose { interactive_id }).unwrap();
    stream(&mut h, "c2");
    h.input("c2", b"ls\r");
    h.input("c1", b"uptime\r");
    let fx = h.feed(ControlEvent::OpFinished { op_id: top, epoch, outcome: OpOutcome::Sent { bytes: 1 }, after_rx_seq: None });
    assert_eq!(human_txs(&fx), [(TxClass::HumanReplay, "date\r".to_string())], "前提：先打的字在途");
    assert_eq!(h.deferred_len("c1"), 7, "前提：後打的整行在暫存");
    h.disconnect("c1");
    assert!(h.core.human_console().lane.is_busy_for("c1"), "前提：離線時還在寫入");
    h.scan(None);
    assert_eq!(started_lines(&h), [] as [&str; 0]);
    assert_eq!(lines_of(&h, "c1"), [] as [&str; 0], "先打的字還沒寫完，後打的整行就交給了命令佇列");
    reject(&mut h, FenceReject::Frozen);
    let (adm, _) = h.fg_begin(false);
    h.fg_finish(adm);
    assert_eq!(h.human_tx().last().map(|tx| tx.2.clone()), Some(b"date\r".to_vec()), "先打的字先送");
    assert_eq!(core_rejected(&h), []);
}

/// recover 受理後沒有送救援鍵就結束（沒有必要或失敗）：暫存的整行這就送出，不必等使用者再按一次鍵。
#[test]
fn i485_recover_that_never_starts_sends_stored_input() {
    for failed in [false, true] {
        let mut h = core();
        h.attach_pty_console("c1", true);
        open_agent(&mut h);
        h.input("c1", b"ls\r");
        let (_rx, fx) = h.rpc_deferred(SessionRequest::Recover { force: false, timeout_s: 5.0 });
        let (op_id, epoch) = (op_of(&fx).expect("前提：救援起跑"), h.epoch());
        assert_eq!((write_all(&mut h), h.deferred_len("c1")), (String::new(), 3), "前提：救援結束之前不寫入");
        if failed {
            let outcome = OpOutcome::Error(sw_proto::pycompat::PyErr::value_error("recover failed"));
            h.feed(ControlEvent::OpFinished { op_id, epoch, outcome, after_rx_seq: None });
        } else {
            finish(&mut h, op_id);
        }
        assert_eq!(write_all(&mut h), "ls\r", "failed={failed}");
    }
}

/// 補送被擋下，放回暫存時才超過上限：同一行之後打的部分一起丟；最後一行已經按過 Enter 時，下一行不受影響。
#[test]
fn i498_full_buffer_on_the_way_back_drops_the_rest_of_the_line() {
    for (last, kept) in [(b'x', "uptime\r"), (b'\r', "tail\ruptime\r")] {
        let mut h = core();
        let (_, fx) = h.rpc_full(SessionRequest::Submit(agent_submit("sleep 1")));
        let op = op_of(&fx).expect("前提");
        stream(&mut h, "c1");
        h.input("c1", &[b'y'; 1000]);
        finish(&mut h, op);
        let (_, fx) = h.rpc_full(SessionRequest::Submit(agent_submit("sleep 2")));
        let op = op_of(&fx).expect("前提");
        let mut typed = vec![b'x'; sw_proto::constants::DEFERRED_INPUT_MAX_BYTES - 10];
        *typed.last_mut().unwrap() = last;
        h.input("c1", &typed);
        let sent = human_txs(&finish(&mut h, op));
        assert_eq!(sent.first().map(|tx| tx.1.len()), Some(typed.len() + 1000), "前提：合成一行補送");
        reject(&mut h, FenceReject::Frozen);
        assert_eq!(h.deferred_len("c1"), 0, "前提：放回時超過上限而清掉");
        h.input("c1", b"tail\r");
        h.input("c1", b"uptime\r");
        assert_eq!(write_all(&mut h), kept, "最後打的是 {last:?}");
    }
}

/// 前半段已經丟棄的一行，後面又超過上限而清掉，清掉的內容以 Enter 結尾：那一行到此結束，下一行照常送出。
#[test]
fn i498_second_overflow_that_ends_the_line_keeps_the_next_line() {
    const FULL: usize = sw_proto::constants::DEFERRED_INPUT_MAX_BYTES;
    for overlong in [false, true] {
        let mut h = core();
        if overlong {
            // 行模式的超長行還在丟棄，之後才取得輸入權。
            let (_, fx) = h.rpc_full(SessionRequest::Submit(agent_submit("sleep 1")));
            let op = op_of(&fx).expect("前提");
            stream(&mut h, "c1");
            h.input("c1", &vec![b'y'; 17_000]);
            finish(&mut h, op);
        } else {
            stream(&mut h, "c1");
        }
        let (_, fx) = h.rpc_full(SessionRequest::Submit(agent_submit("sleep 2")));
        let op = op_of(&fx).expect("前提");
        if !overlong {
            h.input("c1", &vec![b'x'; FULL]);
            h.input("c1", b"x");
            assert_eq!(h.deferred_len("c1"), 0, "前提：第一次超過上限，那一行還沒打完");
        }
        h.input("c1", &vec![b'x'; FULL]);
        assert_eq!(h.deferred_len("c1"), FULL, "前提");
        h.input("c1", b"x\r");
        assert_eq!(h.deferred_len("c1"), 0, "前提：超過上限，清掉的內容以 Enter 結尾");
        finish(&mut h, op);
        h.input("c1", b"uptime\r");
        assert_eq!(write_all(&mut h), "uptime\r", "超長行={overlong}");
    }
}

/// 在途的字被擋下放回暫存，接著輪到排隊中的字時超過上限：同一行還在排隊的後半段也一起丟，下一行不受影響。
#[test]
fn i498_full_buffer_also_drops_the_queued_rest_of_the_line() {
    let mut h = core();
    stream(&mut h, "c1");
    for typed in [&vec![b'x'; 200_000][..], &vec![b'x'; 100_000], b"tail\r", b"uptime\r"] {
        h.input("c1", typed);
    }
    assert_eq!(h.deferred_len("c1"), 0, "前提：第一段在途，其餘在排隊");
    probe(&h, true);
    reject(&mut h, FenceReject::OwnerMismatch);
    assert_eq!(h.deferred_len("c1"), 12, "前提：超過上限的部分已清掉，只剩最後兩段");
    probe(&h, false);
    h.login_probe_ended();
    assert_eq!(write_all(&mut h), "uptime\r");
}
