#![cfg(feature = "test-fakes")]
//! issue 503：沒有 human lease 的直接輸入者（Windows 的 com0com console，或 human lease 已結束但輸入權還在的 console）
//! 打到一半、前半行已在板子上時，agent 開 lease 不得直接取代他的輸入權。
//!
//! 規則（和 PTY、TCP 的 soft preempt 相同）：
//! - R1 agent 開 lease（READY、mode=interactive、開機週期的 boot_interrupt、ATTACHED 救援）時暫停他的輸入：期間打的字進暫存，
//!   不寫 UART、不成為 human 命令。
//! - R2 lease 結束（close、到期）而同一個 console（client_id 與 lifetime 都相同）還在線，輸入權還給他，暫存的字照原順序補送恰一次。
//! - R3 recover、開機 banner、release、裝置拔除、燒錄結束 lease：照 PTY soft preempt 在同一路徑的既有規則。
//! - R4 他在 lease 期間離線：暫存照孤兒輸入規則處理，輸入權不還給他；同名但 lifetime 不同的新連線不算同一人。
//! - R5 lease 期間有別的 console 連上：和 PTY soft preempt 相同。
//! - R7 字沒有送出而板子上還留著他自己先前直接送出的前半行時，對那個 console 顯示一行說明。
//!
//! 只等明確事件（RPC 回應、寫入結果、WAL），不以牆鐘 sleep 等待；時間一律由 FakeClock 推進。
mod support;

use std::time::Duration;

use support::{agent_submit, ActorRig, CoreHarness};
use sw_core::drain::StopKind;
use sw_core::human_console::ConsoleTransportKind;
use sw_core::mailbox::{ControlEvent, DataEvent};
use sw_core::op_runner::OpOutcome;
use sw_core::session_core::{Effect, SessionRequest, SessionState};
use sw_core::tx_writer::TxClass;
use sw_pal::traits::{Clock, TxOutcome};
use sw_proto::pydict;
use sw_proto::pyjson::PyValue;

const PROFILE: &str = r#"profiles:
  r:
    platform: prpl
    prompt_regex: '(?m)^root@prplOS:.*# '
    login_regex: '(?mi)^login:\s*$'
    password_regex: 'Password: ?$'
    boot_done_regex: 'Please press Enter to activate this console'
    bootloader_prompts: ['^=> $']
    timeout_s: 2.0
    timeout_recovery_keys: [CTRL_C]
targets:
  - {com: COM0, profile: r, act_no: 1, alias: r+1, device_by_id: /s/by-id/usb-A}
"#;
const PROMPT: &[u8] = b"root@prplOS:~# ";
const BANNER: &[u8] = b"\r\nU-Boot 2024.04 (Oct 01 2024)\r\n";
const UNSENT_NOTICE: &str = "剛才打的字沒有送出。板子上可能還留著前半行，按 Enter 前請先確認，或按 Ctrl-U 清除。";
/// 暫存上限（bytes）。
const DEFER_LIMIT: usize = 262_144;

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

// ---------------------------------------------------------------------------
// CoreHarness：逐步控制寫入結果
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Com0com,
    Pty,
}

fn core() -> CoreHarness {
    let mut h = CoreHarness::new(PROFILE);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    h
}

fn join(h: &mut CoreHarness, kind: Kind, id: &str) {
    match kind {
        Kind::Com0com => {
            h.connect_stream_console(id, ConsoleTransportKind::Com0com);
        }
        Kind::Pty => {
            h.attach_pty_console(id, true);
        }
    }
}

fn human_txs(effects: &[Effect]) -> Vec<(TxClass, String)> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::HumanTx { permit, payload, .. } => Some((permit.class, String::from_utf8_lossy(payload).into_owned())),
            _ => None,
        })
        .collect()
}

/// 讓在途與排隊的直接輸入逐筆寫完。
fn write_all(h: &mut CoreHarness) {
    while let Some(tag) = h.core.human_console().lane.in_flight().cloned() {
        let (_, _, payload) = h.human_tx().last().cloned().expect("在途那一筆");
        h.complete_human_tx(TxOutcome::Completed(payload.len()), None);
        assert_ne!(h.core.human_console().lane.in_flight().map(|next| next.seq), Some(tag.seq));
    }
}

/// 到目前為止寫到板子的 human 內容（依序、每筆一項）。
fn sent(h: &CoreHarness) -> Vec<String> {
    h.human_tx().into_iter().map(|(_, _, payload)| String::from_utf8_lossy(&payload).into_owned()).collect()
}

fn owner(h: &CoreHarness) -> Option<String> {
    h.core.human_console().ownership.interactive_owner.clone()
}

/// 該 console 以行模式整行送出的命令紀錄（原文）。
fn lines_of(h: &CoreHarness, id: &str) -> Vec<String> {
    h.reg
        .records_for_test()
        .into_iter()
        .filter(|r| r.get("source").and_then(PyValue::as_str) == Some(format!("human:{id}").as_str()))
        .filter_map(|r| r.get("command").and_then(PyValue::as_str).map(str::to_string))
        .collect()
}

/// 所有 human 命令紀錄裡是否出現 SESSION_INTERACTIVE_BUSY。
fn busy_records(h: &CoreHarness) -> usize {
    h.reg.records_for_test().iter().filter(|r| h.wire(r).contains("SESSION_INTERACTIVE_BUSY")).count()
}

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

fn open_req(owner: &str, timeout_s: f64, allow_attached: bool) -> SessionRequest {
    SessionRequest::InteractiveOpen { owner: owner.into(), timeout_s, command: String::new(), allow_attached }
}

fn close_req(interactive_id: &str) -> SessionRequest {
    SessionRequest::InteractiveClose { interactive_id: interactive_id.into() }
}

fn open_agent(h: &mut CoreHarness) -> (String, bool) {
    let opened = h.rpc(open_req("agent:a", 60.0, false)).expect("interactive_open");
    assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "{opened:?}");
    let soft = opened.get("soft_preempted") == Some(&PyValue::Bool(true));
    (opened.get("interactive_id").and_then(PyValue::as_str).expect("interactive_id").to_string(), soft)
}

/// 打字的人先直接打一段、寫到板子，之後經過 `idle_s` 秒才由 agent 開 lease。
fn typed_then_idle(h: &mut CoreHarness, kind: Kind, text: &str, idle_s: u64) {
    join(h, kind, "c1");
    assert_eq!(human_txs(&h.input("c1", text.as_bytes())), [(TxClass::HumanRaw, text.to_string())], "前提：直接寫到板子");
    write_all(h);
    assert_eq!(sent(h), [text]);
    h.advance(secs(idle_s));
}

// ---------------------------------------------------------------------------
// T01：打到一半的後半行等 agent lease 結束
// ---------------------------------------------------------------------------

/// 前半行已在板子上，11 秒後 agent 開 lease，繼續打 `a` 加 Enter：lease 期間零 human TX、沒有 BUSY 的命令紀錄；close 後不按任何鍵
/// 就補送 `a\r` 恰一次；再打 `b\r` 是獨立的一行。
#[test]
fn i503_rest_of_line_waits_for_the_agent_lease() {
    // CoreHarness
    let mut h = core();
    typed_then_idle(&mut h, Kind::Com0com, "rm -rf /tmp/", 11);
    assert_eq!(owner(&h).as_deref(), Some("human:c1"), "前提：沒有 lease 的直接輸入者");
    assert!(h.core.active_lease().is_none(), "前提：沒有 human lease");
    let (lease, soft) = open_agent(&mut h);
    assert!(soft, "R1：開 lease 時暫停直接輸入者，回應帶 soft_preempted");
    let during = h.input("c1", b"a\r");
    assert!(human_txs(&during).is_empty(), "lease 期間零 human TX");
    assert_eq!(sent(&h), ["rm -rf /tmp/"]);
    assert_eq!(busy_records(&h), 0, "後半行沒有被當成命令拒絕");
    assert!(lines_of(&h, "c1").is_empty());
    assert_eq!(h.deferred_len("c1"), 2, "字先暫存");
    let closed = h.rpc_full(close_req(&lease)).1;
    assert_eq!(human_txs(&closed), [(TxClass::HumanReplay, "a\r".to_string())], "不必等下一次按鍵就補送");
    write_all(&mut h);
    assert_eq!(owner(&h).as_deref(), Some("human:c1"), "R2：輸入權還給他");
    assert!(h.core.active_lease().is_none(), "仍然沒有 lease");
    assert_eq!(human_txs(&h.input("c1", b"b\r")), [(TxClass::HumanRaw, "b\r".to_string())], "再打的是獨立的一行");
    write_all(&mut h);
    assert_eq!(sent(&h), ["rm -rf /tmp/", "a\r", "b\r"], "每段恰一次、順序不變");
    assert_eq!((busy_records(&h), lines_of(&h, "c1")), (0, vec![]));
    assert_eq!(h.deferred_len("c1"), 0);

    // ActorRig：實際的寫入、WAL 與提示符
    let r = rig();
    let typist = Typist::new(&r, Who::Com0com);
    let from = tx_count(&r);
    typist.key(&r, "rm -rf /tmp/");
    r.wait_for("前半行寫出", |r| typed_txs(r, from) == ["rm -rf /tmp/"]);
    r.advance(secs(11));
    let opened = r.request(rig_open_req(60.0));
    assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "{opened:?}");
    let lease = opened.get("interactive_id").and_then(PyValue::as_str).expect("interactive_id").to_string();
    typist.key(&r, "a\r");
    r.advance(secs(1));
    assert_eq!(typed_txs(&r, from), ["rm -rf /tmp/"], "lease 期間零 human TX");
    assert_eq!(rig_busy_records(&r), 0);
    r.request(SessionRequest::InteractiveClose { interactive_id: lease });
    r.wait_for("補送", |r| typed_txs(r, from) == ["rm -rf /tmp/", "a\r"]);
    typist.key(&r, "b\r");
    r.wait_for("獨立的一行", |r| typed_txs(r, from) == ["rm -rf /tmp/", "a\r", "b\r"]);
    assert_eq!(rig_busy_records(&r), 0);
}

// ---------------------------------------------------------------------------
// ActorRig 測試台
// ---------------------------------------------------------------------------

fn rig() -> ActorRig {
    let h = ActorRig::new_with_hub_controlled_clock(PROFILE).with_internal_primary().ready_with_prompt(PROMPT);
    h.advance(secs(1));
    h
}

/// 打字的人。`PtyNoLease`：失去 lease、但仍可直接輸入的 PTY。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Who {
    Pty,
    PtyNoLease,
    Com0com,
    Tcp,
}

struct Typist {
    pty: Option<sw_pal::fakes::console::FakeConsoleRef>,
}

impl Typist {
    fn new(h: &ActorRig, who: Who) -> Typist {
        let kind = match who {
            Who::Com0com => ConsoleTransportKind::Com0com,
            Who::Tcp => ConsoleTransportKind::TcpTelnet,
            Who::Pty | Who::PtyNoLease => ConsoleTransportKind::Pty,
        };
        if kind != ConsoleTransportKind::Pty {
            h.send_control(ControlEvent::ConsoleConnected {
                client_id: "t1".into(),
                client_lifetime: 1,
                label: "t1".into(),
                vtty: "t1".into(),
                kind,
                close_gen: 0,
            });
            h.settle("串流 console 連入");
            return Typist { pty: None };
        }
        let pty = h.attach_pty_console("t1");
        h.settle("console attach");
        if who == Who::PtyNoLease {
            // 命令執行中（lease 暫停）另一個 console 離線，t1 的 lease 隨之關閉，輸入權仍在。
            h.attach_pty_console("other");
            let id = h.submit_with("true", |_| {});
            h.wait_for("命令已寫出", |h| txs(h, 0).iter().any(|tx| tx == "true\n"));
            h.request(SessionRequest::ConsoleDetach { client_id: "other".into() });
            h.settle("console detach");
            h.inject_rx(b"true\r\n");
            h.inject_rx(PROMPT);
            h.wait_done(&id);
            h.advance(secs(1));
        }
        let has_lease = h.get_state()["interactive_session_id"].as_str().is_some();
        assert_eq!(has_lease, who == Who::Pty, "前提：{who:?} 的 human lease");
        Typist { pty: Some(pty) }
    }

    fn key(&self, h: &ActorRig, bytes: &str) {
        if let Some(pty) = &self.pty {
            pty.push_input(bytes.as_bytes());
        } else {
            let sent = h.data_sender().send(DataEvent::ConsoleInputBytes {
                client_id: "t1".into(),
                client_lifetime: 1,
                input_epoch: h.fence.with(|f| f.input_epoch),
                bytes: bytes.as_bytes().to_vec(),
            });
            assert!(sent.is_ok(), "data lane 應收下按鍵");
        }
        h.settle("按鍵已處理");
    }
}

fn txs(h: &ActorRig, from: usize) -> Vec<String> {
    h.wal_tx_payloads().into_iter().skip(from).map(|b| String::from_utf8_lossy(&b).into_owned()).collect()
}

fn tx_count(h: &ActorRig) -> usize {
    h.wal_tx_payloads().len()
}

/// 不含 READY 探測自己送的內容。
fn typed_txs(h: &ActorRig, from: usize) -> Vec<String> {
    txs(h, from).into_iter().filter(|tx| tx != "\n" && !tx.contains("__READY__")).collect()
}

fn rig_open_req(timeout_s: f64) -> SessionRequest {
    open_req("agent:a", timeout_s, false)
}

fn rig_busy_records(h: &ActorRig) -> usize {
    h.reg.records_for_test().iter().filter(|r| format!("{r:?}").contains("SESSION_INTERACTIVE_BUSY")).count()
}

fn rig_lease(h: &ActorRig) -> Option<String> {
    h.get_state()["interactive_session_id"].as_str().map(str::to_string)
}

fn rig_rejected(h: &ActorRig) -> Vec<(String, i64)> {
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

// ---------------------------------------------------------------------------
// T02：每一種傳輸得到相同結果
// ---------------------------------------------------------------------------

/// 同一段操作（打前半行、閒置、agent 開 lease、打後半行、close、再打一行）在 PTY、TCP、com0com、human lease 已結束但仍是直接
/// 輸入者的 PTY，送到板子的內容都相同。
#[test]
fn i503_same_result_for_every_transport() {
    for who in [Who::Pty, Who::PtyNoLease, Who::Com0com, Who::Tcp] {
        let h = rig();
        let typist = Typist::new(&h, who);
        let from = tx_count(&h);
        typist.key(&h, "rm -rf /tmp/");
        h.wait_for("前半行寫出", |h| typed_txs(h, from) == ["rm -rf /tmp/"]);
        h.advance(secs(65));
        let opened = h.request(rig_open_req(60.0));
        assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "{who:?}：{opened:?}");
        assert_eq!(opened.get("soft_preempted"), Some(&PyValue::Bool(true)), "{who:?}");
        let lease = opened.get("interactive_id").and_then(PyValue::as_str).expect("interactive_id").to_string();
        typist.key(&h, "a\r");
        h.advance(secs(1));
        assert_eq!(typed_txs(&h, from), ["rm -rf /tmp/"], "{who:?}：lease 期間零 human TX");
        h.request(SessionRequest::InteractiveClose { interactive_id: lease });
        h.wait_for("補送", |h| typed_txs(h, from) == ["rm -rf /tmp/", "a\r"]);
        typist.key(&h, "b\r");
        h.wait_for("獨立的一行", |h| typed_txs(h, from) == ["rm -rf /tmp/", "a\r", "b\r"]);
        assert_eq!(rig_busy_records(&h), 0, "{who:?}");
        assert_eq!(rig_rejected(&h), [], "{who:?}");
    }
}

// ---------------------------------------------------------------------------
// T03：lease 到期
// ---------------------------------------------------------------------------

/// lease 到期（不是 close）也把輸入權還給打字的人，暫存的字補送恰一次。
#[test]
fn i503_lease_expiry_restores_the_typist() {
    for who in [Who::Com0com, Who::PtyNoLease, Who::Pty] {
        let h = rig();
        let typist = Typist::new(&h, who);
        let from = tx_count(&h);
        typist.key(&h, "rm -rf /tmp/");
        h.wait_for("前半行寫出", |h| typed_txs(h, from) == ["rm -rf /tmp/"]);
        h.advance(secs(65));
        let opened = h.request(rig_open_req(5.0));
        assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "{who:?}：{opened:?}");
        typist.key(&h, "a\r");
        for _ in 0..8 {
            h.advance(secs(1));
        }
        h.wait_for("到期補送", |h| typed_txs(h, from) == ["rm -rf /tmp/", "a\r"]);
        assert_eq!(rig_lease(&h).filter(|_| who != Who::Pty), None, "{who:?}：agent lease 已到期");
        typist.key(&h, "b\r");
        h.wait_for("獨立的一行", |h| typed_txs(h, from) == ["rm -rf /tmp/", "a\r", "b\r"]);
        assert_eq!(rig_busy_records(&h), 0, "{who:?}");
        assert_eq!(rig_rejected(&h), [], "{who:?}");
    }
}

// ---------------------------------------------------------------------------
// T04：打字的人在 lease 期間離線
// ---------------------------------------------------------------------------

/// lease 期間打了一整行加半行後斷線：lease 結束後整行送出恰一次、半行丟棄並留 client_gone_fragment；同名重連的新連線不會拿到舊的字，
/// 也不會拿回輸入權。
#[test]
fn i503_typist_leaves_during_the_lease() {
    for reconnect in [false, true] {
        let mut h = core();
        typed_then_idle(&mut h, Kind::Com0com, "rm x", 65);
        let (lease, _) = open_agent(&mut h);
        h.input("c1", b"ls\rpar");
        assert_eq!(h.deferred_len("c1"), 6, "前提：整行加半行都暫存");
        h.disconnect("c1");
        assert_eq!(rejected(&h), [("client_gone_fragment".to_string(), 3)], "半行丟棄並留紀錄");
        if reconnect {
            h.connect_stream_console("c1", ConsoleTransportKind::Com0com);
            assert_eq!(h.deferred_len("c1"), 0, "新連線沒有舊的字");
        }
        assert_eq!(sent(&h), ["rm x"], "lease 期間零 human TX");
        h.rpc(close_req(&lease)).unwrap();
        write_all(&mut h);
        assert_eq!(sent(&h), ["rm x", "ls\r"], "reconnect={reconnect}：整行恰一次");
        assert_ne!(owner(&h).as_deref(), Some("human:c1"), "reconnect={reconnect}：輸入權不還給他");
        assert_eq!(h.deferred_len("c1"), 0);
        assert_eq!(rejected(&h), [("client_gone_fragment".to_string(), 3)], "半行沒有再被送出或重複記錄");
        h.advance(secs(1));
        assert_eq!(sent(&h), ["rm x", "ls\r"], "之後不會再送出舊的字");
    }
}

// ---------------------------------------------------------------------------
// T05：lease 期間有別的 console 連上
// ---------------------------------------------------------------------------

/// 第二個 console 在 lease 期間連上並打字：com0com 的結果和 PTY soft preempt 逐項相同。
#[test]
fn i503_another_console_during_the_lease() {
    let run = |kind: Kind| {
        let mut h = core();
        typed_then_idle(&mut h, kind, "rm x", 65);
        let (lease, _) = open_agent(&mut h);
        join(&mut h, Kind::Com0com, "c2");
        let c2_typed = human_txs(&h.input("c2", b"echo 2\r"));
        let c1_typed = human_txs(&h.input("c1", b"ls\r"));
        let during = (c2_typed, c1_typed, owner(&h), h.deferred_len("c1"), h.deferred_len("c2"));
        write_all(&mut h);
        h.rpc(close_req(&lease)).unwrap();
        write_all(&mut h);
        h.advance(secs(1));
        write_all(&mut h);
        let after = (owner(&h), h.deferred_len("c1"), h.deferred_len("c2"), lines_of(&h, "c2"), busy_records(&h));
        (during, sent(&h), after, rejected(&h))
    };
    let pty = run(Kind::Pty);
    let com0com = run(Kind::Com0com);
    assert_eq!(com0com, pty, "com0com 與 PTY soft preempt 逐項相同");
    assert_eq!(com0com.1, ["rm x", "ls\r"], "暫存的字恰一次");
}

// ---------------------------------------------------------------------------
// T06：recover、開機 banner、release、裝置拔除、燒錄結束 lease
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum Ends {
    Recover,
    Banner,
    Release,
    Removed,
    Shutdown,
    Flash,
}

/// lease 期間發生 `end`：回傳可比對的觀察值。
fn lease_ended_by(kind: Kind, end: Ends) -> (Vec<String>, Vec<(String, i64)>, (bool, u32), Vec<String>, usize) {
    let mut h = if matches!(end, Ends::Flash) {
        let mut h = support::flash_core::kit::ready_passthrough();
        h.set_auto_complete_human_tx(false);
        h
    } else {
        core()
    };
    typed_then_idle(&mut h, kind, "rm x", 65);
    let (_lease, _) = open_agent(&mut h);
    h.input("c1", b"ls\r");
    assert_eq!(h.deferred_len("c1"), 3, "{kind:?} {end:?} 前提：lease 期間的字暫存");
    match end {
        Ends::Recover => {
            // 救援跑到結束：這次沒有送救援鍵，暫存的字在救援結束時補送，不必等下一次按鍵。
            let (_rx, fx) = h.rpc_deferred(SessionRequest::Recover { timeout_s: 2.0, force: true });
            let op_id = fx
                .iter()
                .find_map(|effect| match effect {
                    Effect::StartOp { grant, .. } => Some(grant.op_id),
                    _ => None,
                })
                .expect("前提：救援起跑");
            assert_eq!(h.deferred_len("c1"), 3, "{kind:?}：救援結束之前不補送");
            let epoch = h.epoch();
            let outcome = OpOutcome::CommandResult(pydict! { "ok" => true, "status" => "ok", "stdout" => "" });
            h.feed(ControlEvent::OpFinished { op_id, epoch, outcome, after_rx_seq: None });
            write_all(&mut h);
            assert_eq!(sent(&h).last().map(String::as_str), Some("ls\r"), "{kind:?}：救援結束時補送恰一次");
        }
        Ends::Banner => {
            h.rx.append(BANNER, h.clock.mono_ns(), h.epoch(), 0);
            h.rx(BANNER);
        }
        Ends::Release => {
            let _ = h.rpc_deferred(SessionRequest::Release { source: "cli".into(), reason: PyValue::Null });
        }
        Ends::Removed => {
            h.begin_stop(StopKind::Removed);
        }
        Ends::Shutdown => {
            h.begin_stop(StopKind::Shutdown);
        }
        Ends::Flash => {
            let id = 7;
            support::flash_core::kit::probe_start(&mut h, id).expect("probe 授權");
            support::flash_core::kit::matched(&mut h, id).expect("進入 FLASHING");
            h.input("c1", b"flash-typing");
            support::flash_core::kit::holder_gone(&mut h, id);
            // 燒錄不結束 agent lease；lease 到期才結束，之後的結果照 PTY soft preempt。
            h.advance(secs(61));
        }
    }
    write_all(&mut h);
    h.advance(secs(3));
    write_all(&mut h);
    let ownership = h.core.human_console().ownership.clone();
    assert!(!ownership.agent_active && ownership.suspend_depth == 0, "{kind:?} {end:?}：不會一直停在暫存狀態：{ownership:?}");
    let state_ok = !matches!(h.core.state(), SessionState::Flashing);
    assert!(state_ok);
    // 之後打的字：仍接受輸入的結束方式（recover、banner、燒錄）照一般規則送出；release、裝置拔除、daemon 關閉後 session 不再收輸入，
    // 只檢查沒有字一直留在暫存。
    let live = matches!(end, Ends::Recover | Ends::Banner | Ends::Flash);
    let before = sent(&h);
    if live {
        h.input("c1", b"echo z\r");
        write_all(&mut h);
        h.advance(secs(1));
        write_all(&mut h);
        let later = sent(&h).split_off(before.len());
        assert_eq!(later, ["echo z\r"], "{kind:?} {end:?}：之後打的字照一般規則送出，順序不變、恰一次");
        assert!(h.core.human_console().lane.in_flight().is_none());
    }
    assert_eq!(h.deferred_len("c1"), 0, "{kind:?} {end:?}：沒有字一直留在暫存");
    (sent(&h), rejected(&h), (ownership.agent_active, ownership.suspend_depth), lines_of(&h, "c1"), h.deferred_len("c1"))
}

/// lease 期間分別發生 recover、開機 banner、release、裝置拔除、daemon 關閉、燒錄：com0com 的結果和 PTY soft preempt 逐項相同，
/// 之後打的字都照一般規則送出，不會一直暫存。
#[test]
fn i503_recover_banner_release_flash_end_the_lease() {
    for end in [Ends::Recover, Ends::Banner, Ends::Release, Ends::Removed, Ends::Shutdown, Ends::Flash] {
        let pty = lease_ended_by(Kind::Pty, end);
        let com0com = lease_ended_by(Kind::Com0com, end);
        assert_eq!(com0com, pty, "{end:?}：com0com 與 PTY soft preempt 逐項相同");
    }
}

// ---------------------------------------------------------------------------
// T07：ATTACHED 救援與開機週期的 boot_interrupt
// ---------------------------------------------------------------------------

fn feed_rx(h: &mut CoreHarness, bytes: &[u8]) {
    let (epoch, now) = (h.epoch(), h.clock.mono_ns());
    h.rx.append(bytes, now, epoch, 0);
    h.rx(bytes);
}

fn attached_bootloader() -> CoreHarness {
    let mut h = core();
    h.force_state(SessionState::Attached);
    h.set_bridge_health(true, true, true);
    feed_rx(&mut h, b"\r\n=> ");
    h
}

/// 開機週期：READY 下送出 `reboot`、prompt 立刻回來（非同步 reboot），再確認待決。
fn async_rebooted() -> CoreHarness {
    let mut h = core();
    let (response, fx) = h.rpc_full(SessionRequest::Submit(agent_submit("reboot")));
    response.expect("reboot 受理");
    let op_id = fx
        .iter()
        .find_map(|e| match e {
            Effect::StartOp { grant, .. } => Some(grant.op_id),
            _ => None,
        })
        .expect("reboot 起跑");
    let epoch = h.epoch();
    h.feed(ControlEvent::UartTxCompleted { epoch, op_id, confirmed_bytes: 7, unknown: false });
    h.feed(ControlEvent::OpFinished {
        op_id,
        epoch,
        outcome: OpOutcome::CommandResult(pydict! { "ok" => true, "execution_mode" => "line", "stdout" => "", "partial" => false }),
        after_rx_seq: None,
    });
    assert_eq!(h.core.state(), SessionState::Ready);
    assert_eq!(h.public()["ready_reconfirm_pending"], PyValue::Bool(true), "前提：開機週期");
    h
}

/// ATTACHED 救援與開機週期 boot_interrupt 的 T01：前半行在板子上，lease 期間打的後半行等到 lease 結束才補送，輸入權還給他。
#[test]
fn i503_rescue_and_boot_interrupt_leases() {
    for case in ["rescue", "boot_interrupt"] {
        let mut h = if case == "rescue" { attached_bootloader() } else { async_rebooted() };
        join(&mut h, Kind::Com0com, "c1");
        assert_eq!(human_txs(&h.input("c1", b"rm x")), [(TxClass::HumanRaw, "rm x".to_string())], "{case}：前提");
        write_all(&mut h);
        h.advance(secs(11));
        let opened = h.rpc(open_req("agent:a", 60.0, true)).expect("interactive_open");
        assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "{case}：{opened:?}");
        assert_eq!(opened.get("recovery_mode"), Some(&PyValue::Bool(true)), "{case}：救援 lease");
        if case == "boot_interrupt" {
            assert_eq!(opened.get("boot_interrupt"), Some(&PyValue::Bool(true)), "{case}");
            assert_eq!(opened.get("soft_preempted"), Some(&PyValue::Bool(true)), "{case}：R1 回應帶 soft_preempted");
        }
        let lease = opened.get("interactive_id").and_then(PyValue::as_str).expect("interactive_id").to_string();
        let during = h.input("c1", b"a\r");
        assert!(human_txs(&during).is_empty(), "{case}：lease 期間零 human TX");
        assert_eq!((busy_records(&h), lines_of(&h, "c1")), (0, vec![]), "{case}：後半行沒有被拒");
        assert_eq!(sent(&h), ["rm x"], "{case}");
        h.rpc(close_req(&lease)).unwrap();
        write_all(&mut h);
        assert_eq!(sent(&h), ["rm x", "a\r"], "{case}：不按任何鍵就補送恰一次");
        assert_eq!(owner(&h).as_deref(), Some("human:c1"), "{case}：輸入權還給他");
        assert_eq!(human_txs(&h.input("c1", b"b\r")), [(TxClass::HumanRaw, "b\r".to_string())], "{case}：再打的是獨立的一行");
    }
}

// ---------------------------------------------------------------------------
// T08：mode=interactive 命令的 lease
// ---------------------------------------------------------------------------

/// agent 以 mode=interactive 送命令：命令開出來的 lease 也暫停直接輸入者，lease 結束後補送後半行。
#[test]
fn i503_interactive_command_lease() {
    let mut h = core();
    typed_then_idle(&mut h, Kind::Com0com, "rm -rf /tmp/", 11);
    let mut req = agent_submit("top");
    req.mode = "interactive".into();
    let (response, fx) = h.rpc_full(SessionRequest::Submit(req));
    assert_eq!(response.expect("受理").get("ok"), Some(&PyValue::Bool(true)));
    let op = fx
        .iter()
        .find_map(|e| match e {
            Effect::StartOp { grant, .. } => Some(grant.op_id),
            _ => None,
        })
        .expect("interactive 命令起跑");
    assert!(h.core.active_lease().is_some(), "前提：interactive 命令開了 agent lease");
    assert_ne!(owner(&h).as_deref(), Some("human:c1"), "前提：輸入權在 agent");
    let during = h.input("c1", b"a\r");
    assert!(human_txs(&during).is_empty(), "lease 期間零 human TX");
    assert_eq!((busy_records(&h), lines_of(&h, "c1")), (0, vec![]), "後半行沒有被拒");
    let epoch = h.epoch();
    h.feed(ControlEvent::OpFinished {
        epoch,
        op_id: op,
        outcome: OpOutcome::CommandResult(pydict! { "ok" => true, "status" => "ok", "stdout" => "" }),
        after_rx_seq: None,
    });
    assert!(h.core.active_lease().is_none(), "interactive 命令結束時 lease 一併結束");
    write_all(&mut h);
    assert_eq!(sent(&h), ["rm -rf /tmp/", "a\r"], "lease 結束後補送恰一次");
    assert_eq!(owner(&h).as_deref(), Some("human:c1"));
    assert_eq!(human_txs(&h.input("c1", b"b\r")), [(TxClass::HumanRaw, "b\r".to_string())]);
}

// ---------------------------------------------------------------------------
// T09：沒有直接輸入者時行為不變（守門）
// ---------------------------------------------------------------------------

/// 沒有任何直接輸入者：開 lease 的回應沒有 soft_preempted，close 後輸入權照舊（沒有人）。
#[test]
fn i503_no_typist_is_unchanged() {
    let mut h = core();
    let opened = h.rpc(open_req("agent:a", 60.0, false)).unwrap();
    assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)));
    assert!(opened.get("soft_preempted").is_none(), "{opened:?}");
    let lease = opened.get("interactive_id").and_then(PyValue::as_str).unwrap().to_string();
    assert_eq!(owner(&h).as_deref(), Some("agent:a"));
    h.rpc(close_req(&lease)).unwrap();
    assert_eq!(owner(&h), None, "close 後輸入權照舊");
    assert_eq!(h.core.human_console().ownership.suspend_depth, 0);
    assert!(!h.core.human_console().ownership.agent_active);
}

// ---------------------------------------------------------------------------
// T10：lease 期間打的密碼
// ---------------------------------------------------------------------------

/// 密碼提示期間打的字在 lease 結束後補送，WAL 與命令紀錄仍遮蔽。
#[test]
fn i503_password_typed_during_the_lease_stays_masked() {
    let h = rig();
    let typist = Typist::new(&h, Who::Com0com);
    h.inject_rx_reader_processed(b"Password: ");
    let from_dev = h.dev.tx_since(0).len();
    h.advance(secs(65));
    let opened = h.request(rig_open_req(60.0));
    assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "{opened:?}");
    let lease = opened.get("interactive_id").and_then(PyValue::as_str).expect("interactive_id").to_string();
    typist.key(&h, "Zq7");
    typist.key(&h, "Kp2\r");
    assert_eq!(h.dev.tx_since(from_dev), Vec::<u8>::new(), "lease 期間不寫 UART");
    h.request(SessionRequest::InteractiveClose { interactive_id: lease });
    h.wait_for("補送", |h| h.dev.tx_since(from_dev).ends_with(b"Zq7Kp2\r"));
    h.wait_for("settled", |h| h.rx.human_in_flight_for_test() == 0);
    assert_eq!(h.dev.tx_since(from_dev), b"Zq7Kp2\r".to_vec(), "恰一次");
    let wal = format!("{:?}{:?}", txs(&h, 0), h.wal_all_rows());
    let records = format!("{:?}", h.reg.records_for_test());
    for part in ["Zq7", "Kp2"] {
        assert!(!wal.contains(part), "{part} 出現在 WAL：{:?}", txs(&h, 0));
        assert!(!records.contains(part), "{part} 出現在命令紀錄");
    }
}

// ---------------------------------------------------------------------------
// T11：暫存超過上限整段清掉時的說明
// ---------------------------------------------------------------------------

fn notices(h: &ActorRig, cid: &str) -> usize {
    h.console_display().iter().filter(|(client, text)| client == cid && text.contains(UNSENT_NOTICE)).count()
}

/// 板子上留著前半行，暫存的字超過上限被整段清掉：PTY 與 com0com 的打字者都收到一行說明恰一次；板子上沒有前半行時不說明。
///
/// 板子上有前半行時 agent 命令回 `pending_human`（human_line_stuck）不會起跑，所以「有前半行」這一格以 agent lease 暫存；
/// 「沒有前半行」另外再走命令執行期間暫存的路徑。
#[test]
fn i503_overflow_tells_the_typist() {
    for who in [Who::Pty, Who::Com0com] {
        for (half_line, via_command) in [(true, false), (false, false), (false, true)] {
            let h = rig();
            let typist = Typist::new(&h, who);
            let cid = "t1";
            let from = tx_count(&h);
            typist.key(&h, if half_line { "rm -rf /tmp/" } else { "ls\r" });
            h.wait_for("直接送出", |h| !typed_txs(h, from).is_empty());
            if !half_line {
                // 整行已結束：板子回應並回到提示符。
                h.inject_rx(b"ls\r\n");
                h.inject_rx(PROMPT);
                h.settle("板子回應");
            }
            h.advance(secs(65));
            let label = format!("{who:?} half_line={half_line} via_command={via_command}");
            let (lease, command) = if via_command {
                let id = h.submit_with("sleep 5", |req| req.timeout_s = 60.0);
                h.wait_for("命令寫出", |h| txs(h, from).iter().any(|tx| tx == "sleep 5\n"));
                (None, Some(id))
            } else {
                let opened = h.request(rig_open_req(600.0));
                assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "{label}：{opened:?}");
                (opened.get("interactive_id").and_then(PyValue::as_str).map(str::to_string), None)
            };
            let before = h.console_display().len();
            typist.key(&h, &"x".repeat(DEFER_LIMIT + 1));
            let overflowed = |h: &ActorRig| h.stderr_lines().iter().filter(|line| line.contains("deferred input 超過 262144 bytes")).count();
            h.wait_for("整段清掉", |h| overflowed(h) >= 1);
            assert_eq!(overflowed(&h), 1, "{label}：整段清掉恰一次");
            let told = notices(&h, cid);
            assert_eq!(told, usize::from(half_line), "{label}：有前半行才說明、恰一次");
            assert!(
                h.console_display()[before..].iter().all(|(_, text)| !text.contains("rm -rf /tmp/") && !text.contains("xxxx")),
                "{label}：說明不帶出輸入內容"
            );
            if let Some(id) = command {
                h.inject_rx(b"sleep 5\r\n");
                h.inject_rx(PROMPT);
                h.wait_done(&id);
            }
            if let Some(interactive_id) = lease {
                h.request(SessionRequest::InteractiveClose { interactive_id });
            }
            h.settle("done");
            h.advance(secs(2));
            assert_eq!(notices(&h, cid), told, "{label}：同一次清空只說明一次");
        }
    }
}

// ---------------------------------------------------------------------------
// T12：整行以 SESSION_INTERACTIVE_BUSY 結束時的說明
// ---------------------------------------------------------------------------

/// 板子上留著他的前半行而整行以 SESSION_INTERACTIVE_BUSY 結束時有說明；agent 在 lease 期間已送過 Enter 或 Ctrl-U 時不說明。
///
/// 走法：com0com 的 t1 直接打了前半行，另一個 PTY console 接走輸入權（t1 之後只能行模式），agent 開 lease（soft preempt 那個 PTY），
/// t1 打的整行就以 SESSION_INTERACTIVE_BUSY 結束，而板子上還留著 t1 的前半行。
#[test]
fn i503_refused_line_tells_the_typist() {
    for agent_ends_line in [None, Some("\r"), Some("\x15")] {
        let h = rig();
        let typist = Typist::new(&h, Who::Com0com);
        let from = tx_count(&h);
        typist.key(&h, "rm x");
        h.wait_for("前半行寫出", |h| typed_txs(h, from) == ["rm x"]);
        let _c9 = h.attach_pty_console("c9");
        h.settle("c9 取得輸入權");
        h.advance(secs(65));
        let opened = h.request(rig_open_req(600.0));
        assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "{opened:?}");
        let lease = opened.get("interactive_id").and_then(PyValue::as_str).expect("interactive_id").to_string();
        if let Some(data) = agent_ends_line {
            let sent = h.request(SessionRequest::InteractiveSend {
                interactive_id: lease.clone(),
                data: data.into(),
                encoding: "plain".into(),
            });
            assert_eq!(sent.get("ok"), Some(&PyValue::Bool(true)), "{sent:?}");
            h.settle("agent 結束了那一行");
        }
        typist.key(&h, "y\r");
        h.wait_for("整行被拒", |h| rig_busy_records(h) == 1);
        h.settle("settled");
        let told = notices(&h, "t1");
        assert_eq!(told, usize::from(agent_ends_line.is_none()), "agent_ends_line={agent_ends_line:?}");
        assert!(
            h.console_display().iter().all(|(_, text)| !text.contains("rm x") || text.contains("rm x\x00")),
            "說明不帶出前半行內容"
        );
        assert_eq!(notices(&h, "c9"), 0, "只告訴打字的那個 console");
        h.request(SessionRequest::InteractiveClose { interactive_id: lease });
        h.settle("closed");
        assert_eq!(notices(&h, "t1"), told, "同一行只通知一次");
    }
}
