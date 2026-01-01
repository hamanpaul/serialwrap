#![cfg(feature = "test-fakes")]
//! issue 485（BC-58）：console 打的字在 daemon 暫存或排隊期間失去輸入權時，照它現在的身分處理：進行編輯器，按 Enter 就整行
//! 送出恰一次；daemon 不替它直接寫 UART，所以不會插進別人的命令或 lease。
//!
//! - 確認 READY 的探測在途時，console 輸入先暫存；`interactive_open` 在這段期間回 `SESSION_INTERACTIVE_BUSY`。
//! - 前一段還在寫入、後一段在排隊時失去輸入權，適用同一條規則。
//! - 離線的 console：沒有按 Enter 的部分丟棄並記錄（issue 493），已按 Enter 的整行照 BC-28 送出。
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
use sw_pal::traits::{Clock, TxOutcome};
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
    started_rig(ActorRig::new_with_hub_controlled_clock(PROFILE).with_internal_primary())
}

fn started_rig(h: ActorRig) -> ActorRig {
    let h = h.ready_with_prompt(PROMPT);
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

/// 板子逐筆回應 `from` 之後的 TX（回顯加提示符），直到沒有新的 TX。
fn serve(h: &ActorRig, from: usize) {
    let mut seen = from;
    while seen < tx_count(h) {
        for tx in txs(h, seen) {
            seen += 1;
            h.inject_rx(tx.trim_end().as_bytes());
            h.inject_rx(b"\r\n");
            h.inject_rx(PROMPT);
        }
        h.advance(secs(1));
    }
}

/// 每種打字的人各跑一次：確認途中打半行 → `op` → 應答 → 按 Enter。整行恰好送出一次，之後的輸入不帶出殘留。
/// `keeps`：`op` 不影響輸入權，確認一結束就直接送出。
fn each_typist_sent_once(what: &str, keeps: bool, op: impl Fn(&ActorRig)) {
    for who in ALL {
        let what = format!("{what}（{who:?}）");
        let h = rig();
        let typist = Typist::new(&h, who);
        probe_in_flight(&h);
        typist.key(&h, TYPED);
        let from = tx_count(&h);
        op(&h);
        h.settle("途中的操作已處理");
        let early = typed_txs(&h, from);
        assert!(!early.concat().contains(TYPED), "{what}：確認途中不得送出半行，{early:?}");
        answer(&h);
        let direct = typed_txs(&h, from).contains(&TYPED.to_string());
        assert!(direct || !keeps, "{what}：確認結束就送出，{:?}", typed_txs(&h, from));
        if !direct {
            // 別人持有 lease 時，行模式的整行會被拒（另有測試）；這裡先讓那個 lease 結束。
            detach(&h, "c9");
            if let Some(id) = lease_of(&h) {
                h.request(SessionRequest::InteractiveClose { interactive_id: id });
                h.settle("lease 已關閉");
            }
        }
        serve(&h, from);
        typist.key(&h, "\r");
        serve(&h, from);
        let sent = typed_txs(&h, from).concat();
        assert_eq!(sent.matches(TYPED).count(), 1, "{what}：恰好送出一次，{sent:?}");
        assert!([format!("{TYPED}\r"), format!("{TYPED}\n")].iter().any(|line| sent.contains(line)), "{what}：整行送出，{sent:?}");
        let from = tx_count(&h);
        typist.key(&h, "yz\r");
        serve(&h, from);
        assert!(!txs(&h, from).concat().contains(TYPED), "{what}：行編輯器不得有殘留，{:?}", txs(&h, from));
        assert!(rejected(&h).is_empty(), "{what}：{:?}", rejected(&h));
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
        each_typist_sent_once(what, true, |h| {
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
    each_typist_sent_once("新的 console attach", false, |h| {
        h.attach_pty_console("c9");
    });
}

#[test]
fn i485_typed_input_sent_once_after_attached_console_leaves() {
    each_typist_sent_once("attach 後又離開", false, |h| {
        h.attach_pty_console("c9");
        h.settle("c9 取得輸入權");
        detach(h, "c9");
    });
}

#[test]
fn i485_typed_input_sent_once_after_lease_closed() {
    each_typist_sent_once("interactive-close", false, |h| {
        if let Some(id) = lease_of(h) {
            h.request(SessionRequest::InteractiveClose { interactive_id: id });
        }
    });
}

/// 不改變輸入權的操作：行為不變（對照列）。
#[test]
fn i485_typed_input_sent_once_without_ownership_change() {
    each_typist_sent_once("沒有操作", true, |_| {});
    each_typist_sent_once("另一個 com0com 連入", true, |h| connect(h, "c9", ConsoleTransportKind::Com0com));
    each_typist_sent_once("self-test", true, |h| {
        h.request(SessionRequest::SelfTest { timeout_s: 2.0, strict_human_lock: false });
    });
    each_typist_sent_once("agent interactive 命令", true, |h| {
        let mut req = agent_submit("top");
        req.mode = "interactive".into();
        let reply = h.request(SessionRequest::Submit(req));
        assert_eq!(reply.get("ok"), Some(&PyValue::Bool(false)), "確認期間拒收 agent 命令：{reply:?}");
    });
    for (what, mode) in [("可信 human 命令", "line"), ("可信 human interactive 命令", "interactive")] {
        // 命令可能先起跑（打字的人沒有 lease）或換開 lease（interactive），暫存的字照當下的身分等候。
        each_typist_sent_once(what, false, |h| {
            let mut req = agent_submit("uptime");
            req.trusted_human = true;
            req.source = "human".into();
            req.mode = mode.into();
            let _reply = h.request_async(SessionRequest::Submit(req));
        });
    }
}

/// 失去輸入權之後、確認結束之前又打的字，和前一段合成一行，不拆成兩半；取回輸入權後繼續打也一樣。
#[test]
fn i485_typing_across_takeover_stays_in_one_piece() {
    for who in [Who::PtyNoLease, Who::Com0com] {
        for regains in [false, true] {
            // 取回輸入權靠 hub 定期掃描補授給 primary console，所以那一組讓 t1 當 primary。
            let h = if regains { started_rig(ActorRig::new_with_hub_controlled_clock(PROFILE)) } else { rig() };
            let typist = Typist::new(&h, who);
            probe_in_flight(&h);
            typist.key(&h, "rm");
            h.attach_pty_console("c9");
            h.settle("c9 取得輸入權");
            typist.key(&h, " x");
            let from = tx_count(&h);
            answer(&h);
            assert!(typed_txs(&h, from).is_empty(), "{who:?}：不替失去輸入權的人直接送出");
            detach(&h, "c9");
            if regains {
                h.send_control(ControlEvent::ConsoleScan {
                    scan: sw_core::human_console::ConsoleScanSnapshot { held: None, taken_at: h.clock.mono_ns() },
                    source: sw_core::human_console::ScanSource::Hub,
                });
                h.settle("掃描已處理");
            }
            typist.key(&h, "\r");
            let sent = typed_txs(&h, from).concat();
            let expected = if regains { format!("{TYPED}\r") } else { format!("{TYPED}\n") };
            assert_eq!(sent, expected, "{who:?}，取回輸入權＝{regains}");
        }
    }
}

/// 板子在命令執行中重開：按鍵先因命令暫存，途中換人接手（之後離開，或它的 lease 被關閉）又打字；命令中止後由確認
/// 探測收尾，仍照打字順序合成一行。
#[test]
fn i485_typing_during_an_aborted_command_keeps_order() {
    for (who, lease_closed) in ALL.into_iter().map(|who| (who, false)).chain(ALL.into_iter().map(|who| (who, true))) {
        let h = rig();
        let typist = Typist::new(&h, who);
        let id = h.submit_with("sleep 100", |req| req.timeout_s = 300.0);
        h.wait_for("命令已寫出", |h| txs(h, 0).contains(&"sleep 100\n".to_string()));
        h.inject_rx(BANNER);
        h.advance(secs(1));
        typist.key(&h, "rm");
        h.attach_pty_console("c9");
        h.settle("c9 連入");
        if lease_closed {
            if let Some(id) = lease_of(&h) {
                h.request(SessionRequest::InteractiveClose { interactive_id: id });
                h.settle("lease 已關閉");
            }
            typist.key(&h, " x");
        } else {
            typist.key(&h, " x");
            detach(&h, "c9");
        }
        h.inject_rx(BOOT_DONE);
        let from = tx_count(&h);
        let probing = (0..10).any(|_| {
            h.advance(secs(1));
            h.fence.with(|f| f.login_probe_guard.is_some())
        });
        assert!(probing, "{who:?}：命令中止後應確認 READY");
        assert_eq!(h.command_get(&id).get("error_code").and_then(PyValue::as_str), Some("COMMAND_ABORTED_IN_FLIGHT"), "{who:?}");
        assert!(typed_txs(&h, from).is_empty(), "{who:?}：確認結束前不送，{:?}", typed_txs(&h, from));
        answer(&h);
        serve(&h, from);
        typist.key(&h, "\r");
        serve(&h, from);
        assert_eq!(typed_txs(&h, from).concat().trim_end(), TYPED, "{who:?}");
        assert!(rejected(&h).is_empty(), "{who:?}：{:?}", rejected(&h));
    }
}

/// 確認途中打了整行，結束時接手的人仍持有 lease：照行模式既有規則被拒，不寫 UART，命令紀錄留下 `SESSION_INTERACTIVE_BUSY`。
#[test]
fn i485_whole_line_under_another_lease_leaves_a_record() {
    let h = rig();
    let typist = Typist::new(&h, Who::Com0com);
    probe_in_flight(&h);
    typist.key(&h, "rm x\r");
    h.attach_pty_console("c9");
    h.settle("c9 取得輸入權");
    let from = tx_count(&h);
    answer(&h);
    assert!(typed_txs(&h, from).is_empty(), "{:?}", typed_txs(&h, from));
    let rows: Vec<PyDict> = h
        .reg
        .records_for_test()
        .into_iter()
        .filter(|row| row.get("source").and_then(PyValue::as_str) == Some("human:t1"))
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].get("command"), Some(&PyValue::from("rm x")));
    assert_eq!(error_code(&rows[0]), Some("SESSION_INTERACTIVE_BUSY"));
}

/// 失去輸入權之後，可信 human 的命令在確認結束時起跑：打的字不插進執行中的命令。
#[test]
fn i485_input_is_not_written_into_a_running_command() {
    for half in [TYPED, "rm x\r"] {
        let h = rig();
        let typist = Typist::new(&h, Who::Com0com);
        probe_in_flight(&h);
        typist.key(&h, half);
        h.attach_pty_console("c9");
        detach(&h, "c9");
        let from = tx_count(&h);
        let id = h.submit_with("sleep 10", |req| {
            req.trusted_human = true;
            req.source = "human".into();
            req.timeout_s = 20.0;
            req.completion_regex = Some("DONE".into());
        });
        answer(&h);
        assert_eq!(typed_txs(&h, from), ["sleep 10\n"], "{half:?}：命令執行中只有它自己");
        h.inject_rx(b"DONE\r\n");
        h.inject_rx(PROMPT);
        h.wait_done(&id);
        h.advance(secs(1));
        typist.key(&h, if half == TYPED { "\r" } else { "" });
        h.advance(secs(1));
        assert_eq!(typed_txs(&h, from), ["sleep 10\n", "rm x\n"], "{half:?}：命令結束後送出一次");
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
            // issue 503：沒有 lease 的直接輸入者（PtyNoLease、com0com）被 agent lease 暫停後同樣在 lease 結束時還原、送出一次。
            let direct = true;
            let what = format!("{who:?}（到期={expires}）");
            assert_eq!(typed_txs(&h, from).concat(), if direct { TYPED } else { "" }, "{what}");
            let from = tx_count(&h);
            typist.key(&h, "\r");
            let expected = if direct { "\r".to_string() } else { format!("{TYPED}\n") };
            assert_eq!(txs(&h, from), [expected], "{what}：按 Enter");
        }
    }
}

/// 板子又重開清空暫存後，同一個 console 已失去輸入權：舊的半行不再出現，下一次確認期間打的整行以命令送出。
#[test]
fn i485_cleared_input_does_not_come_back() {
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

/// 同上，換成確認途中重新連線（recover 保留 console）。
#[test]
fn i485_input_cleared_by_reconnect_does_not_come_back() {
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

/// 打字的人離線：沒有按 Enter 的部分丟棄並記錄一筆，不補 Enter（issue 493）；已按 Enter 的整行送出一次。離線前有沒有失去輸入權
/// 都一樣。
#[test]
fn i485_typist_leaving_drops_half_line_with_record() {
    for who in ALL {
        for taken_over in [false, true] {
            for (typed, whole, fragment) in [(TYPED, "", 4), ("rm x\r", "rm x", 0), ("rm x\rls", "rm x", 2)] {
                let what = format!("{who:?}，被接手＝{taken_over}，{typed:?}");
                let h = rig();
                let typist = Typist::new(&h, who);
                probe_in_flight(&h);
                typist.key(&h, typed);
                if taken_over {
                    h.attach_pty_console("c9");
                    detach(&h, "c9");
                }
                let from = tx_count(&h);
                detach(&h, "t1");
                answer(&h);
                assert_eq!(typed_txs(&h, from).concat().trim_end(), whole, "{what}");
                let expected = if fragment > 0 { vec![("client_gone_fragment".to_string(), fragment)] } else { vec![] };
                assert_eq!(rejected(&h), expected, "{what}");
            }
        }
    }
}

/// 行模式的 console 在確認之前打了前半行、確認途中才按 Enter，然後離線：送出的是整行，不是後半段；沒有按 Enter 就整段丟棄。
#[test]
fn i493_line_console_leaving_sends_the_whole_line_or_nothing() {
    for (rest, sent, dropped) in [("x\r", "rm x\n", 0), ("x", "", 4)] {
        let h = rig();
        let _owner = Typist::new(&h, Who::Com0com);
        connect(&h, "t2", ConsoleTransportKind::Com0com);
        let key = |bytes: &str| {
            let sent = h.data_sender().send(DataEvent::ConsoleInputBytes {
                client_id: "t2".into(),
                client_lifetime: 1,
                input_epoch: h.fence.with(|f| f.input_epoch),
                bytes: bytes.as_bytes().to_vec(),
            });
            assert!(sent.is_ok());
            h.settle("按鍵已處理");
        };
        h.inject_rx(BANNER);
        h.advance(secs(1));
        h.inject_rx(BOOT_DONE);
        key("rm ");
        wait_probe(&h);
        key(rest);
        let from = tx_count(&h);
        detach(&h, "t2");
        answer(&h);
        assert_eq!(typed_txs(&h, from).concat(), sent, "{rest:?}");
        let expected = if dropped > 0 { vec![("client_gone_fragment".to_string(), dropped)] } else { vec![] };
        assert_eq!(rejected(&h), expected, "{rest:?}");
    }
}

/// 沒有確認在途時，行編輯器裡的半行隨 console 離線丟棄，同樣留下一筆紀錄。
#[test]
fn i493_half_line_in_the_line_editor_is_recorded_when_leaving() {
    let h = rig();
    let _owner = Typist::new(&h, Who::Com0com);
    let pty = h.attach_pty_console("c9");
    h.settle("c9 取得輸入權");
    let typist = Typist { pty: None };
    typist.key(&h, TYPED);
    let from = tx_count(&h);
    detach(&h, "t1");
    drop(pty);
    assert!(txs(&h, from).is_empty());
    assert_eq!(rejected(&h), [("client_gone_fragment".to_string(), 4)]);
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

/// 前一段卡在寫入、後一段在排隊時，新的 console 接手；接手後又打的字也接在後面。不直接寫 UART，按 Enter 整行送出一次。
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
    assert_eq!(txs(&h, from), ["rm"]);
    detach(&h, "c9");
    typist.key(&h, "\r");
    h.advance(secs(1));
    assert_eq!(txs(&h, from), ["rm", " xy\n"]);
}

/// 接手後有命令正在執行：排隊的整行等命令結束才送出，不插進命令的輸出與輸入之間。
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
        req.source = "human".into();
        req.timeout_s = 20.0;
    });
    h.wait_running(&id);
    h.dev.release_block();
    h.settle("卡住的寫入已送出");
    assert_eq!(txs(&h, from), ["rm", "uptime\n"], "命令執行中");
    h.inject_rx(b"uptime\r\n");
    h.inject_rx(PROMPT);
    h.wait_done(&id);
    h.advance(secs(1));
    assert_eq!(txs(&h, from), ["rm", "uptime\n", " x\n"]);
}

/// 前一段卡在寫入滿 10 秒，agent 因此開得了 lease；打字的人沒有 lease 可以暫停。寫入恢復後，排隊的字不得寫進 agent 的操作。
#[test]
fn i485_queued_input_is_not_written_into_an_agent_lease() {
    let h = rig();
    let typist = Typist::new(&h, Who::PtyNoLease);
    let from = tx_count(&h);
    h.dev.script_write(vec![FakeWriteStep::BlockForever]);
    typist.push(&h, "rm");
    h.dev.wait_blocked();
    typist.key(&h, " x");
    for _ in 0..11 {
        h.advance(secs(1));
    }
    let reply = h.request(open_req("agent:a", "", false, 60.0));
    assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{reply:?}");
    let agent = lease_of(&h).expect("agent lease");
    h.dev.release_block();
    h.settle("卡住的寫入已送出");
    assert_eq!(txs(&h, from), ["rm"], "agent lease 期間不送");
    h.request(SessionRequest::InteractiveClose { interactive_id: agent });
    h.settle("agent lease 已關閉");
    typist.key(&h, "\r");
    h.advance(secs(1));
    assert_eq!(txs(&h, from).concat().trim_end(), "rm x");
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

/// 前一段已交給寫入端、還沒寫上 UART 就失去輸入權而被擋下：與後面排隊的字合成一行，按 Enter 才以命令送出。
#[test]
fn i485_rejected_in_flight_input_sent_once_after_takeover() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    h.connect_stream_console("t1", ConsoleTransportKind::Com0com);
    assert_eq!(human_txs(&h.input("t1", b"rm")), [(TxClass::HumanRaw, "rm".to_string())]);
    assert!(human_txs(&h.input("t1", b" x")).is_empty(), "同一時間只有一筆在途");
    h.attach_pty_console("c9", true);
    let after = h.complete_human_tx(TxOutcome::NotSubmitted, Some(FenceReject::OwnerMismatch));
    assert!(human_txs(&after).is_empty(), "不替失去輸入權的人直接送出");
    h.rpc(SessionRequest::ConsoleDetach { client_id: "c9".into() }).unwrap();
    let enter = h.input("t1", b"\r");
    assert_eq!((human_txs(&enter).len(), started(&enter)), (0, 1));
    let commands: Vec<PyValue> = h
        .reg
        .records_for_test()
        .into_iter()
        .filter(|record| record.get("source").and_then(PyValue::as_str) == Some("human:t1"))
        .filter_map(|record| record.get("command").cloned())
        .collect();
    assert_eq!(commands, [PyValue::from(TYPED)]);
}

/// 直接輸入因探測剛好起跑而被擋下，探測期間又打了字：探測結束後照打字順序送出一次。
#[test]
fn i485_rejected_input_stays_ahead_of_later_typing() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    h.connect_stream_console("t1", ConsoleTransportKind::Com0com);
    assert_eq!(human_txs(&h.input("t1", b"rm")), [(TxClass::HumanRaw, "rm".to_string())]);
    let epoch = h.epoch();
    h.fence.with(|f| f.login_probe_guard = Some((epoch, 1)));
    assert!(human_txs(&h.input("t1", b" x")).is_empty(), "確認途中先暫存");
    let after = h.complete_human_tx(TxOutcome::NotSubmitted, Some(FenceReject::LoginProbeActive));
    assert!(human_txs(&after).is_empty(), "確認途中不送出：{:?}", human_txs(&after));
    h.fence.with(|f| f.login_probe_guard = None);
    // 確認結束後再打一個字：暫存的字先送，順序不變。
    let sent = human_txs(&h.input("t1", b"y"));
    assert_eq!(sent, [(TxClass::HumanReplay, format!("{TYPED}y"))], "照打字順序");
}

/// 排隊期間 agent 暫時接手（human lease 閒置而被搶占）：排隊的字不插進 agent 的操作；agent 關閉後按 Enter 整行送出。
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
    assert!(human_txs(&closed).is_empty(), "t1 沒有輸入權：{:?}", human_txs(&closed));
    h.rpc(SessionRequest::ConsoleDetach { client_id: "c9".into() }).unwrap();
    assert_eq!(started(&h.input("t1", b"\r")), 1, "按 Enter 整行送出");
}
