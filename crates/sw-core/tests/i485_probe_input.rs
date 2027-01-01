#![cfg(feature = "test-fakes")]
//! issue 485（BC-58）：可直接輸入的 console 打的字，在 daemon 暫存或排隊期間失去輸入權時，仍照原順序送出恰一次。
//!
//! - 確認 READY 的探測在途時，console 輸入先暫存；途中另一個操作改變 console 的輸入權，探測結束後這些字不得留在
//!   行編輯器裡沒人送出。`interactive_open` 在這段期間回 `SESSION_INTERACTIVE_BUSY`。
//! - 前一段還在寫入、後一段在排隊時失去輸入權，適用同一條規則。
//! - 測試台為真 actor 與替身板子，帶 internal primary console（與正式 daemon 的組成相同）；板子只在測試應答時回應。
mod support;

use std::time::Duration;

use support::{agent_submit, ActorRig, CoreHarness, SHELL_PROFILE};
use sw_core::drain::StopKind;
use sw_core::human_console::ConsoleTransportKind;
use sw_core::login_fsm::LoginOutcome;
use sw_core::mailbox::{ControlEvent, DataEvent};
use sw_core::session_core::{Effect, SessionRequest};
use sw_core::tx_writer::{FenceReject, TxClass};
use sw_pal::fakes::console::FakeConsoleRef;
use sw_pal::fakes::serial::FakeWriteStep;
use sw_pal::traits::TxOutcome;
use sw_proto::pyjson::{PyDict, PyValue};

const PROFILE: &str = r#"profiles:
  r:
    platform: prpl
    prompt_regex: '(?m)^root@prplOS:.*# '
    login_regex: '(?mi)^login:\s*$'
    boot_done_regex: 'Please press Enter to activate this console'
    timeout_s: 2.0
    timeout_recovery_keys: [CTRL_C]
targets:
  - {com: COM0, profile: r, act_no: 1, alias: r+1, device_by_id: /s/by-id/usb-A}
"#;
const PROMPT: &[u8] = b"root@prplOS:~# ";
const BANNER: &[u8] = b"\r\nU-Boot 2024.04 (Oct 01 2024)\r\n";
const BOOT_DONE: &[u8] = b"\r\nPlease press Enter to activate this console\r\n";
/// 確認途中打的半行。
const TYPED: &str = "rm x";

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

fn rig() -> ActorRig {
    let h = ActorRig::new_with_hub_controlled_clock(PROFILE)
        .with_internal_primary()
        .ready_with_prompt(PROMPT);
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

const ALL: [Who; 4] = [Who::Pty, Who::PtyNoLease, Who::Com0com, Who::Tcp];

struct Typist {
    pty: Option<FakeConsoleRef>,
}

impl Typist {
    fn new(h: &ActorRig, who: Who) -> Typist {
        let kind = match who {
            Who::Com0com => ConsoleTransportKind::Com0com,
            Who::Tcp => ConsoleTransportKind::TcpTelnet,
            Who::Pty | Who::PtyNoLease => ConsoleTransportKind::Pty,
        };
        if kind != ConsoleTransportKind::Pty {
            connect(h, "t1", kind);
            return Typist { pty: None };
        }
        let pty = h.attach_pty_console("t1");
        h.settle("console attach");
        if who == Who::PtyNoLease {
            // 命令執行中（lease 暫停）另一個 console 離線，t1 的 lease 隨之關閉，輸入權仍在。
            h.attach_pty_console("other");
            let id = h.submit_with("true", |_| {});
            h.wait_for("命令已寫出", |h| txs(h, 0).iter().any(|tx| tx == "true\n"));
            detach(h, "other");
            h.inject_rx(b"true\r\n");
            h.inject_rx(PROMPT);
            h.wait_done(&id);
            h.advance(secs(1));
        }
        assert_eq!(lease_of(h).is_some(), who == Who::Pty, "{who:?}");
        Typist { pty: Some(pty) }
    }

    fn key(&self, h: &ActorRig, bytes: &str) {
        self.push(h, bytes);
        h.settle("按鍵已處理");
    }

    fn push(&self, h: &ActorRig, bytes: &str) {
        if let Some(pty) = &self.pty {
            pty.push_input(bytes.as_bytes());
            return;
        }
        let sent = h.data_sender().send(DataEvent::ConsoleInputBytes {
            client_id: "t1".into(),
            client_lifetime: 1,
            input_epoch: h.fence.with(|f| f.input_epoch),
            bytes: bytes.as_bytes().to_vec(),
        });
        assert!(sent.is_ok(), "data lane 應收下按鍵");
    }
}

fn connect(h: &ActorRig, id: &str, kind: ConsoleTransportKind) {
    h.send_control(ControlEvent::ConsoleConnected {
        client_id: id.into(),
        client_lifetime: 1,
        label: id.into(),
        vtty: id.into(),
        kind,
        close_gen: 0,
    });
    h.settle("串流 console 連入");
}

fn detach(h: &ActorRig, id: &str) {
    h.request(SessionRequest::ConsoleDetach { client_id: id.into() });
    h.settle("console detach");
}

fn txs(h: &ActorRig, from: usize) -> Vec<String> {
    h.wal_tx_payloads()
        .into_iter()
        .skip(from)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .collect()
}

fn tx_count(h: &ActorRig) -> usize {
    h.wal_tx_payloads().len()
}

/// 不含 READY 探測自己送的內容。
fn typed_txs(h: &ActorRig, from: usize) -> Vec<String> {
    txs(h, from).into_iter().filter(|tx| tx != "\n" && !tx.contains("__READY__")).collect()
}

fn lease_of(h: &ActorRig) -> Option<String> {
    h.get_state()["interactive_session_id"].as_str().map(str::to_string)
}

/// `console_input_rejected` 的 (reason, bytes)。
fn rejected(h: &ActorRig) -> Vec<(String, i64)> {
    h.wal_meta_events()
        .iter()
        .filter(|meta| meta.get("event").and_then(PyValue::as_str) == Some("console_input_rejected"))
        .map(|meta| {
            (
                meta.get("reason").and_then(PyValue::as_str).unwrap_or_default().to_string(),
                meta.get("bytes").and_then(PyValue::as_i64).unwrap_or(-1),
            )
        })
        .collect()
}

/// 板子重開並開機完成，推進到確認 READY 的探測已送出、尚未應答。
fn probe_in_flight(h: &ActorRig) {
    h.inject_rx(BANNER);
    h.advance(secs(1));
    h.inject_rx(BOOT_DONE);
    wait_probe(h);
}

fn wait_probe(h: &ActorRig) {
    let from = tx_count(h);
    h.advance(secs(3));
    assert!(txs(h, from).contains(&"\n".to_string()), "確認探測應在途");
    assert!(h.fence.with(|f| f.login_probe_guard.is_some()));
}

/// 板子應答，確認結束。
fn answer(h: &ActorRig) {
    h.inject_rx(b"\r\n");
    h.inject_rx(PROMPT);
    h.wait_for("確認已結束", |h| h.fence.with(|f| f.login_probe_guard.is_none()));
    h.settle("暫存的字已處理");
    h.advance(secs(3));
}

fn open_req(owner: &str, command: &str, allow_attached: bool, timeout_s: f64) -> SessionRequest {
    SessionRequest::InteractiveOpen {
        owner: owner.into(),
        timeout_s,
        command: command.into(),
        allow_attached,
    }
}

fn error_code(reply: &PyDict) -> Option<&str> {
    reply.get("error_code").and_then(PyValue::as_str)
}

/// 每種打字的人各跑一次：確認途中打半行 → `op` → 應答；半行恰好送出一次，之後的輸入不帶出殘留。
fn each_typist_sent_once(what: &str, op: impl Fn(&ActorRig)) {
    for who in ALL {
        let h = rig();
        let typist = Typist::new(&h, who);
        probe_in_flight(&h);
        typist.key(&h, TYPED);
        let from = tx_count(&h);
        op(&h);
        h.settle("途中的操作已處理");
        let early = typed_txs(&h, from);
        assert!(!early.concat().contains(TYPED), "{what}（{who:?}）：確認途中不得送出半行，{early:?}");
        answer(&h);
        let sent = typed_txs(&h, from);
        assert_eq!(
            sent.iter().filter(|tx| tx.contains(TYPED)).collect::<Vec<_>>(),
            [TYPED],
            "{what}（{who:?}）：半行恰好送出一次，全部送出={sent:?}"
        );
        let from = tx_count(&h);
        typist.key(&h, "yz\r");
        assert!(
            !txs(&h, from).iter().any(|tx| tx.contains(TYPED)),
            "{what}（{who:?}）：行編輯器不得有殘留，{:?}",
            txs(&h, from)
        );
        assert!(rejected(&h).is_empty(), "{what}（{who:?}）：{:?}", rejected(&h));
    }
}

// ---------------------------------------------------------------------------
// interactive_open：確認途中一律回忙碌
// ---------------------------------------------------------------------------

/// 不分 owner、有沒有命令、有沒有 `allow_attached`：忙碌、欄位與既有忙碌回應相同、不開 lease、不送任何字元。
#[test]
fn i485_interactive_open_is_busy_while_ready_is_being_confirmed() {
    for (what, owner, command, allow_attached) in [
        ("agent", "agent:a", "", false),
        ("agent 帶命令", "agent:a", "vi x", false),
        ("agent 帶 allow_attached", "agent:a", "", true),
        ("human", "human:bob", "", false),
    ] {
        each_typist_sent_once(what, |h| {
            let lease = lease_of(h);
            let from = tx_count(h);
            let reply = h.request(open_req(owner, command, allow_attached, 30.0));
            assert_eq!(error_code(&reply), Some("SESSION_INTERACTIVE_BUSY"), "{what}：{reply:?}");
            assert_eq!(reply.get("ok"), Some(&PyValue::Bool(false)));
            let holder = reply.get("interactive_session_id").expect("附目前的 lease id");
            assert_eq!(holder.as_str().map(str::to_string), lease, "{what}：{reply:?}");
            assert_eq!(lease_of(h), lease, "{what}：既有 lease 不變，也不開新的");
            assert_eq!(tx_count(h), from, "{what}：零 TX");
        });
    }
}

/// 確認結束後即可開啟。
#[test]
fn i485_interactive_open_works_after_confirmation() {
    let h = rig();
    probe_in_flight(&h);
    let reply = h.request(open_req("agent:a", "", false, 30.0));
    assert_eq!(error_code(&reply), Some("SESSION_INTERACTIVE_BUSY"));
    answer(&h);
    let reply = h.request(open_req("agent:a", "", false, 30.0));
    assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{reply:?}");
}

// ---------------------------------------------------------------------------
// 其他會改變輸入權的操作：照常執行，暫存的字送出一次
// ---------------------------------------------------------------------------

#[test]
fn i485_typed_input_sent_once_after_console_attach() {
    each_typist_sent_once("新的 console attach", |h| {
        h.attach_pty_console("c9");
    });
}

#[test]
fn i485_typed_input_sent_once_after_attached_console_leaves() {
    each_typist_sent_once("attach 後又離開", |h| {
        h.attach_pty_console("c9");
        h.settle("c9 取得輸入權");
        detach(h, "c9");
    });
}

#[test]
fn i485_typed_input_sent_once_after_lease_closed() {
    each_typist_sent_once("interactive-close", |h| {
        if let Some(id) = lease_of(h) {
            h.request(SessionRequest::InteractiveClose { interactive_id: id });
        }
    });
}

/// 不改變輸入權的操作：行為不變（對照列）。
#[test]
fn i485_typed_input_sent_once_without_ownership_change() {
    each_typist_sent_once("沒有操作", |_| {});
    each_typist_sent_once("另一個 com0com 連入", |h| connect(h, "c9", ConsoleTransportKind::Com0com));
    each_typist_sent_once("self-test", |h| {
        h.request(SessionRequest::SelfTest { timeout_s: 2.0, strict_human_lock: false });
    });
    each_typist_sent_once("agent interactive 命令", |h| {
        let mut req = agent_submit("top");
        req.mode = "interactive".into();
        let reply = h.request(SessionRequest::Submit(req));
        assert_eq!(reply.get("ok"), Some(&PyValue::Bool(false)), "確認期間拒收 agent 命令：{reply:?}");
    });
    for (what, mode) in [("可信 human 命令", "line"), ("可信 human interactive 命令", "interactive")] {
        each_typist_sent_once(what, |h| {
            let mut req = agent_submit("uptime");
            req.trusted_human = true;
            req.source = "human:cli".into();
            req.mode = mode.into();
            let _reply = h.request_async(SessionRequest::Submit(req));
        });
    }
}

/// 失去輸入權之後、確認結束之前又打的字，接在前一段後面一起直接送出，不拆成兩半。
#[test]
fn i485_typing_across_takeover_stays_in_one_piece() {
    for who in [Who::PtyNoLease, Who::Com0com] {
        let h = rig();
        let typist = Typist::new(&h, who);
        probe_in_flight(&h);
        typist.key(&h, "rm");
        h.attach_pty_console("c9");
        h.settle("c9 取得輸入權");
        typist.key(&h, " x");
        let from = tx_count(&h);
        answer(&h);
        assert_eq!(typed_txs(&h, from).concat(), TYPED, "{who:?}");
    }
}

/// 確認之前就開著的 agent lease 在途中到期，或確認後才關閉：可直接輸入者（lease 被暫停）送出一次；本來就走行編輯器的
/// console 照舊留在行編輯器，按 Enter 才以整行送出。
#[test]
fn i485_agent_lease_opened_before_confirmation() {
    for expires in [true, false] {
        for who in ALL {
            let h = rig();
            let typist = Typist::new(&h, who);
            h.inject_rx(BANNER);
            h.advance(secs(1));
            h.inject_rx(BOOT_DONE);
            let reply = h.request(open_req("agent:a", "", false, if expires { 4.0 } else { 60.0 }));
            assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{reply:?}");
            let agent = lease_of(&h).expect("agent lease");
            wait_probe(&h);
            typist.key(&h, TYPED);
            let from = tx_count(&h);
            if expires {
                h.advance(Duration::from_millis(1500));
                assert_ne!(lease_of(&h), Some(agent.clone()), "lease 已到期");
                assert!(h.fence.with(|f| f.login_probe_guard.is_some()), "確認仍在途");
            }
            answer(&h);
            if !expires {
                assert!(typed_txs(&h, from).is_empty(), "{who:?}：agent lease 期間不送");
                h.request(SessionRequest::InteractiveClose { interactive_id: agent });
                h.settle("agent lease 已關閉");
            }
            let direct = matches!(who, Who::Pty | Who::Tcp);
            let what = format!("{who:?}（到期={expires}）");
            assert_eq!(typed_txs(&h, from).concat(), if direct { TYPED } else { "" }, "{what}");
            let from = tx_count(&h);
            typist.key(&h, "\r");
            let expected = if direct { "\r".to_string() } else { format!("{TYPED}\n") };
            assert_eq!(txs(&h, from), [expected], "{what}：按 Enter");
        }
    }
}

/// 「可直接輸入」的標記隨暫存一起失效：板子又重開清空暫存後，同一個 console 已失去輸入權，下一次確認期間打的整行照常走
/// 行編輯器（以命令送出），不會因為上一次的標記而直接送出。
#[test]
fn i485_mark_does_not_survive_cleared_input() {
    let h = rig();
    let typist = Typist::new(&h, Who::Com0com);
    probe_in_flight(&h);
    typist.key(&h, TYPED);
    h.inject_rx(BANNER);
    h.attach_pty_console("c9");
    h.settle("c9 取得輸入權");
    detach(&h, "c9");
    let from = tx_count(&h);
    h.advance(secs(1));
    h.inject_rx(BOOT_DONE);
    wait_probe(&h);
    typist.key(&h, "uptime\r");
    answer(&h);
    assert_eq!(typed_txs(&h, from), ["uptime\n"], "舊的半行已清空，新的整行以命令送出");
}

/// 同上，換成確認途中重新連線（recover 保留 console）：舊的確認不會走到收尾，標記必須在清空暫存時失效；新的確認期間打的
/// 整行照常以命令送出。
#[test]
fn i485_mark_does_not_survive_reconnect() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.attach_device();
    h.bridge_ok();
    h.connect_stream_console("t1", ConsoleTransportKind::Com0com);
    assert!(human_txs(&h.input("t1", TYPED.as_bytes())).is_empty(), "確認途中先暫存");
    h.begin_stop(StopKind::Recover);
    let (epoch, stop_id) = h.pending_stop();
    h.receipt(epoch, stop_id).feed();
    h.bridge_ok();
    assert_eq!(h.core.human_console().ownership.interactive_owner, None, "重新連線後 t1 沒有輸入權");
    assert!(human_txs(&h.input("t1", b"uptime\r")).is_empty(), "確認途中先暫存");
    let (epoch, fsm_gen) = (h.epoch(), h.core.generations().fsm_gen);
    let done = h.feed(ControlEvent::LoginFinished { epoch, fsm_gen, result: LoginOutcome::Ready, after_rx_seq: None });
    assert!(human_txs(&done).is_empty(), "不得當成直接輸入送出");
    assert!(done.iter().any(|fx| matches!(fx, Effect::StartOp { .. })), "整行以命令送出");
}

// ---------------------------------------------------------------------------
// 丟棄：照既有規則，不送出
// ---------------------------------------------------------------------------

/// 打字的人離線：半行丟棄並記錄一筆（BC-28）。
#[test]
fn i485_typist_leaving_drops_half_line_with_record() {
    for who in ALL {
        let h = rig();
        let typist = Typist::new(&h, who);
        probe_in_flight(&h);
        typist.key(&h, TYPED);
        let from = tx_count(&h);
        detach(&h, "t1");
        answer(&h);
        assert!(typed_txs(&h, from).is_empty(), "{who:?}");
        assert_eq!(rejected(&h), [("client_gone_fragment".to_string(), TYPED.len() as i64)], "{who:?}");
    }
}

/// recover、板子又重開、release 清空暫存：不送出，留下 WARNING。
#[test]
fn i485_cleared_input_is_not_sent() {
    type Op = fn(&ActorRig);
    let recover: Op = |h| {
        let _reply = h.request_async(SessionRequest::Recover { force: false, timeout_s: 2.0 });
    };
    let reboot: Op = |h| {
        h.inject_rx(BANNER);
        h.inject_rx(BOOT_DONE);
    };
    let release: Op = |h| {
        h.request(SessionRequest::Release { source: "human:cli".into(), reason: PyValue::from("test") });
    };
    for (what, op) in [("recover", recover), ("板子又重開", reboot), ("release", release)] {
        let h = rig();
        let typist = Typist::new(&h, Who::Com0com);
        probe_in_flight(&h);
        typist.key(&h, TYPED);
        let from = tx_count(&h);
        op(&h);
        h.settle("暫存已清空");
        h.inject_rx(PROMPT);
        h.advance(secs(3));
        assert!(typed_txs(&h, from).iter().all(|tx| !tx.contains("rm")), "{what}：{:?}", txs(&h, from));
        let warned = h.stderr_lines().iter().any(|line| line.contains("清空") && line.contains("dropped=4"));
        assert!(warned, "{what}：{:?}", h.stderr_lines());
    }
}

// ---------------------------------------------------------------------------
// 不在確認流程：前一段還在寫入，後一段在排隊時失去輸入權
// ---------------------------------------------------------------------------

/// 前一段卡在寫入、後一段在排隊時，新的 console 接手；接手後又打的字也接在後面。全部照原順序直接送出。
#[test]
fn i485_queued_input_sent_once_after_takeover() {
    let h = rig();
    let typist = Typist::new(&h, Who::Com0com);
    let from = tx_count(&h);
    h.dev.script_write(vec![FakeWriteStep::BlockForever]);
    typist.push(&h, "rm");
    h.dev.wait_blocked();
    typist.key(&h, " x");
    h.attach_pty_console("c9");
    typist.key(&h, "y");
    h.dev.release_block();
    h.settle("卡住的寫入已送出");
    assert_eq!(txs(&h, from), ["rm", " x", "y"]);
    let from = tx_count(&h);
    detach(&h, "c9");
    typist.key(&h, "\r");
    assert!(!txs(&h, from).concat().contains('x'), "行編輯器不得有殘留：{:?}", txs(&h, from));
}

/// 接手後有命令正在執行：排隊的字等命令結束才送出，不插進命令的輸出與輸入之間。
#[test]
fn i485_queued_input_waits_for_running_command() {
    let h = rig();
    let typist = Typist::new(&h, Who::Com0com);
    let from = tx_count(&h);
    h.dev.script_write(vec![FakeWriteStep::BlockForever]);
    typist.push(&h, "rm");
    h.dev.wait_blocked();
    typist.key(&h, " x\r");
    // c9 接手後又離開：沒有人持有 lease，可信 human 的命令可以執行，t1 也沒有輸入權。
    h.attach_pty_console("c9");
    detach(&h, "c9");
    let id = h.submit_with("uptime", |req| {
        req.trusted_human = true;
        req.source = "human:cli".into();
        req.timeout_s = 20.0;
    });
    h.wait_running(&id);
    h.dev.release_block();
    h.settle("卡住的寫入已送出");
    assert_eq!(txs(&h, from), ["rm", "uptime\n"], "命令執行中");
    h.inject_rx(b"uptime\r\n");
    h.inject_rx(PROMPT);
    h.wait_done(&id);
    h.settle("命令結束後補送");
    assert_eq!(txs(&h, from), ["rm", "uptime\n", " x\r"]);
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

/// 前一段已交給寫入端、還沒寫上 UART 就失去輸入權而被擋下：同樣補送一次，後面排隊的接在它之後。
#[test]
fn i485_rejected_in_flight_input_sent_once_after_takeover() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    h.connect_stream_console("t1", ConsoleTransportKind::Com0com);
    assert_eq!(human_txs(&h.input("t1", b"rm")), [(TxClass::HumanRaw, "rm".to_string())]);
    assert!(human_txs(&h.input("t1", b" x")).is_empty(), "同一時間只有一筆在途");
    h.attach_pty_console("c9", true);
    let resent = h.complete_human_tx(TxOutcome::NotSubmitted, Some(FenceReject::OwnerMismatch));
    assert_eq!(human_txs(&resent), [(TxClass::HumanReplay, "rm".to_string())]);
    let next = h.complete_human_tx(TxOutcome::Completed(2), None);
    assert_eq!(human_txs(&next), [(TxClass::HumanReplay, " x".to_string())]);
    assert!(human_txs(&h.complete_human_tx(TxOutcome::Completed(2), None)).is_empty());
}

/// 排隊期間沒有人持有 lease、self-test 已起跑：self-test 結束時沒有回放點，排隊的字仍照原順序送出，不留著。
#[test]
fn i485_queued_input_is_not_left_behind_by_self_test() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    h.connect_stream_console("t1", ConsoleTransportKind::Com0com);
    h.input("t1", b"rm");
    h.input("t1", b" x");
    h.attach_pty_console("c9", true);
    h.rpc(SessionRequest::ConsoleDetach { client_id: "c9".into() }).unwrap();
    let (reply, _) = h.rpc_deferred(SessionRequest::SelfTest { timeout_s: 1.0, strict_human_lock: false });
    assert!(reply.try_recv().is_err(), "對照：self-test 執行中");
    let next = h.complete_human_tx(TxOutcome::Completed(2), None);
    assert_eq!(human_txs(&next), [(TxClass::HumanReplay, " x".to_string())]);
}

/// 別的 console 的字還在寫入時，已取得輸入權的 console 打的字同樣要排隊；輪到它之前換人，照樣直接送出。
#[test]
fn i485_input_queued_behind_another_console_sent_once() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    h.attach_pty_console("c0", true);
    assert_eq!(human_txs(&h.input("c0", b"aa")), [(TxClass::HumanRaw, "aa".to_string())]);
    let id = h.core.active_lease().expect("c0 的 lease").interactive_id.clone();
    h.rpc(SessionRequest::InteractiveClose { interactive_id: id }).unwrap();
    h.connect_stream_console("t1", ConsoleTransportKind::Com0com);
    assert!(human_txs(&h.input("t1", b"rm x")).is_empty(), "排在 c0 後面");
    h.attach_pty_console("c9", true);
    let next = h.complete_human_tx(TxOutcome::Completed(2), None);
    assert_eq!(human_txs(&next), [(TxClass::HumanReplay, "rm x".to_string())]);
}

/// 排隊期間 agent 暫時接手（human lease 閒置而被搶占）：排隊的字不插進 agent 的操作，agent 關閉後才照原順序送出一次。
#[test]
fn i485_queued_input_waits_for_agent_lease() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    h.connect_stream_console("t1", ConsoleTransportKind::Com0com);
    h.input("t1", b"rm");
    h.input("t1", b" x");
    h.attach_pty_console("c9", true);
    h.clock.advance(secs(61));
    let opened = h.rpc(open_req("agent:a", "", false, 60.0)).unwrap();
    assert_eq!(opened.get("soft_preempted"), Some(&PyValue::Bool(true)), "{opened:?}");
    let id = opened.get("interactive_id").and_then(PyValue::as_str).expect("interactive_id").to_string();
    let next = h.complete_human_tx(TxOutcome::Completed(2), None);
    assert!(human_txs(&next).is_empty(), "agent lease 期間不送：{:?}", human_txs(&next));
    let (_, closed) = h.rpc_full(SessionRequest::InteractiveClose { interactive_id: id });
    assert_eq!(human_txs(&closed), [(TxClass::HumanReplay, " x".to_string())]);
    assert!(human_txs(&h.complete_human_tx(TxOutcome::Completed(2), None)).is_empty());
}
