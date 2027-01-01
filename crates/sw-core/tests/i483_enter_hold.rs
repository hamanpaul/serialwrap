#![cfg(feature = "test-fakes")]
//! issue 483（BC-57）：UART 上最後一行還沒結束時，daemon 為確認 READY 送的 Enter 延後到最後一次送出後 60 秒。
//!
//! - 測試台為真 actor、真 TxWriter 與替身板子，並帶有 internal primary console（與正式 daemon 的組成相同）。
//! - 假時鐘只由測試推進；一次推進一秒，「第 61 秒」是 60 秒到期後的第一次檢查。
//! - 板子除非測試註明，一律不回應，所以送出的 Enter 只會來自 daemon 的確認探測。
mod support;

use std::time::Duration;

use support::{agent_submit, ActorRig};
use sw_core::human_console::ConsoleTransportKind;
use sw_core::mailbox::{ControlEvent, DataEvent};
use sw_core::session_core::SessionRequest;
use sw_pal::fakes::console::FakeConsoleRef;
use sw_pal::fakes::serial::FakeWriteStep;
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
const KERNEL: &[u8] = b"\r\nLinux version 5.15\r\n";
const BOOT_DONE: &[u8] = b"\r\nPlease press Enter to activate this console\r\n";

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

fn state(h: &ActorRig) -> String {
    h.get_state()["state"].as_str().unwrap_or_default().to_string()
}

fn has_lease(h: &ActorRig) -> bool {
    h.get_state()["interactive_session_id"].as_str().is_some()
}

/// 四種打字的人。`PtyNoLease`：失去 lease、但仍可直接輸入的 PTY。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Who {
    Pty,
    PtyNoLease,
    Com0com,
}

struct Typist {
    pty: Option<FakeConsoleRef>,
}

impl Typist {
    fn new(h: &ActorRig, who: Who) -> Typist {
        if who == Who::Com0com {
            connect(h, "t1");
            return Typist { pty: None };
        }
        let pty = h.attach_pty_console("t1");
        h.settle("console attach");
        if who == Who::PtyNoLease {
            // 命令執行中（lease 暫停）另一個 console 離線，t1 的 lease 隨之關閉，輸入權仍在。
            h.attach_pty_console("other");
            let id = start(h, "true", |_| {});
            detach(h, "other");
            h.inject_rx(b"true\r\n");
            h.inject_rx(PROMPT);
            h.wait_done(&id);
            h.advance(secs(1));
        }
        assert_eq!(has_lease(h), who == Who::Pty, "{who:?}");
        Typist { pty: Some(pty) }
    }

    fn key(&self, h: &ActorRig, bytes: &[u8]) {
        match &self.pty {
            Some(pty) => pty.push_input(bytes),
            None => stream_key(h, "t1", bytes),
        }
        h.settle("按鍵已處理");
    }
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
    h.settle("com0com 連入");
}

fn stream_key(h: &ActorRig, id: &str, bytes: &[u8]) {
    let input_epoch = h.fence.with(|f| f.input_epoch);
    let sent = h.data_sender().send(DataEvent::ConsoleInputBytes {
        client_id: id.into(),
        client_lifetime: 1,
        input_epoch,
        bytes: bytes.to_vec(),
    });
    assert!(sent.is_ok(), "data lane 應收下按鍵");
}

fn detach(h: &ActorRig, id: &str) {
    h.request(SessionRequest::ConsoleDetach { client_id: id.into() });
    h.settle("console detach");
}

/// 送出命令並等到它寫上 UART。
fn start(h: &ActorRig, command: &str, adjust: impl FnOnce(&mut sw_core::arbiter::SubmitReq)) -> String {
    let id = h.submit_with(command, |req| {
        req.timeout_s = 120.0;
        adjust(req);
    });
    let line = format!("{command}\n");
    h.wait_for("命令已寫出", |h| txs(h, 0).contains(&line));
    h.settle("命令等待結果");
    id
}

/// 板子重開並開機完成；之後 RX 靜默滿 3 秒就會確認 READY。
fn reboot(h: &ActorRig) {
    h.inject_rx(BANNER);
    h.advance(secs(1));
    h.inject_rx(BOOT_DONE);
}

/// 逐秒推進，回傳 daemon 第一次送出 Enter 是第幾秒（呼叫當下為 0）。
fn enter_at(h: &ActorRig, limit: u64) -> Option<u64> {
    let from = tx_count(h);
    (1..=limit).find(|_| {
        h.advance(secs(1));
        txs(h, from).iter().any(|tx| tx == "\n")
    })
}

#[track_caller]
fn assert_held(h: &ActorRig, what: &str) {
    let at = enter_at(h, 75);
    assert_eq!(at, Some(61), "{what}：最後一鍵後 60 秒內不得送 Enter，到期才送");
}

#[track_caller]
fn assert_not_held(h: &ActorRig, what: &str) {
    let at = enter_at(h, 75);
    assert!(matches!(at, Some(1..=4)), "{what}：不應延後，實際 {at:?}");
}

fn lease_id(reply: &PyDict) -> String {
    reply
        .get("interactive_session_id")
        .or_else(|| reply.get("interactive_id"))
        .and_then(PyValue::as_str)
        .unwrap_or_else(|| panic!("應取得 lease：{reply:?}"))
        .to_string()
}

fn open_agent(h: &ActorRig, timeout_s: f64, allow_attached: bool) -> String {
    lease_id(&h.request(SessionRequest::InteractiveOpen {
        owner: "agent:a".into(),
        timeout_s,
        command: String::new(),
        allow_attached,
    }))
}

fn close(h: &ActorRig, id: &str) {
    h.request(SessionRequest::InteractiveClose { interactive_id: id.into() });
    h.settle("lease 已關閉");
}

fn send(h: &ActorRig, id: &str, data: &str) {
    let reply = h.request(SessionRequest::InteractiveSend {
        interactive_id: id.into(),
        data: data.into(),
        encoding: "plain".into(),
    });
    assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{reply:?}");
    h.settle("interactive-send 已送出");
}

/// 人機仲裁閘門此刻是否認為 human 行還在途（以 self-test 的回覆觀察）。
fn gate_sees_human_line(h: &ActorRig) -> bool {
    let reply = h.request(SessionRequest::SelfTest { timeout_s: 1.0, strict_human_lock: false });
    match reply.get("detail") {
        Some(PyValue::Dict(detail)) => detail.get("reason").and_then(PyValue::as_str) == Some("human_line_in_flight"),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// 來源：誰送出的都算
// ---------------------------------------------------------------------------

/// 對照列：有 human lease 的 console，修正前後都等 60 秒。
#[test]
fn i483_leased_pty_half_line_is_held() {
    let h = rig();
    let typist = Typist::new(&h, Who::Pty);
    reboot(&h);
    typist.key(&h, b"rm x");
    assert_held(&h, "有 lease 的 PTY");
}

#[test]
fn i483_com0com_half_line_is_held() {
    let h = rig();
    let typist = Typist::new(&h, Who::Com0com);
    reboot(&h);
    typist.key(&h, b"rm x");
    assert_held(&h, "com0com");
}

#[test]
fn i483_pty_without_lease_half_line_is_held() {
    let h = rig();
    let typist = Typist::new(&h, Who::PtyNoLease);
    reboot(&h);
    typist.key(&h, b"rm x");
    assert_held(&h, "失去 lease 的 PTY");
}

/// 打完半行後，另一個 console 取得 lease；它留著或離開都一樣。
#[test]
fn i483_half_line_is_held_after_another_console_takes_over() {
    for leaves in [false, true] {
        let h = rig();
        let typist = Typist::new(&h, Who::PtyNoLease);
        reboot(&h);
        typist.key(&h, b"rm x");
        h.attach_pty_console("c2");
        h.settle("c2 取得 lease");
        assert!(has_lease(&h));
        if leaves {
            detach(&h, "c2");
        }
        assert_held(&h, &format!("c2 接手（離開={leaves}）"));
    }
}

/// 打完半行就離線：字還在板子的輸入列上。
#[test]
fn i483_half_line_is_held_after_typist_leaves() {
    let h = rig();
    let typist = Typist::new(&h, Who::Pty);
    reboot(&h);
    typist.key(&h, b"rm x");
    detach(&h, "t1");
    assert_held(&h, "打字者離線");
}

#[test]
fn i483_interactive_send_with_human_lease_is_held() {
    let h = rig();
    let _typist = Typist::new(&h, Who::Pty);
    reboot(&h);
    let id = lease_id(&h.get_state());
    send(&h, &id, "rm x");
    assert_held(&h, "interactive-send（human lease）");
}

#[test]
fn i483_interactive_send_with_agent_lease_is_held() {
    for closed in [false, true] {
        let h = rig();
        h.inject_rx(BANNER);
        h.advance(secs(1));
        let id = open_agent(&h, 300.0, false);
        h.inject_rx(BOOT_DONE);
        send(&h, &id, "rm x");
        if closed {
            close(&h, &id);
        }
        assert_held(&h, &format!("interactive-send（agent lease，關閉={closed}）"));
    }
}

/// 寫入卡住 70 秒才送上 UART：從實際送出起算，不是從按鍵起算。
#[test]
fn i483_hold_counts_from_actual_write() {
    let h = rig();
    let typist = Typist::new(&h, Who::Pty);
    reboot(&h);
    h.dev.script_write(vec![FakeWriteStep::BlockForever]);
    typist.pty.as_ref().unwrap().push_input(b"rm x");
    h.dev.wait_blocked();
    h.advance(secs(70));
    h.dev.release_block();
    h.settle("卡住的寫入已送出");
    assert_held(&h, "寫入延後送出");
}

/// 行編輯器送的是完整一行命令：沒有 prompt 回來，命令 30 秒逾時後才輪到探測，不再另加 60 秒。
#[test]
fn i483_line_editor_full_line_is_not_held() {
    let h = rig();
    connect(&h, "t1");
    connect(&h, "t2");
    reboot(&h);
    stream_key(&h, "t2", b"uptime\r");
    h.settle("整行已送出");
    let at = enter_at(&h, 75);
    assert!(matches!(at, Some(30..=35)), "行編輯器整行：{at:?}");
}

// ---------------------------------------------------------------------------
// 一行是否結束（com0com 沒有 lease，只看這一條規則）
// ---------------------------------------------------------------------------

fn com0com_after(keys: &[&[u8]]) -> ActorRig {
    let h = rig();
    let typist = Typist::new(&h, Who::Com0com);
    reboot(&h);
    for key in keys {
        typist.key(&h, key);
    }
    h
}

/// CR、LF、Ctrl-U、Ctrl-C 結束一行：不延後。
#[test]
fn i483_line_end_bytes_release_the_hold() {
    for (what, keys) in [
        ("CR", &[&b"ls\r"[..]][..]),
        ("LF", &[&b"ls\n"[..]][..]),
        ("Ctrl-U", &[&b"rm x"[..], b"\x15"][..]),
        ("Ctrl-C", &[&b"rm x"[..], b"\x03"][..]),
    ] {
        assert_not_held(&com0com_after(keys), what);
    }
}

/// 其他位元組都不算結束；換行後面又有字也算未結束。
#[test]
fn i483_other_bytes_keep_the_line_open() {
    for (what, keys) in [
        ("Ctrl-D", &[&b"rm x"[..], b"\x04"][..]),
        ("Tab", &[&b"rm x"[..], b"\t"][..]),
        ("上方向鍵", &[&b"\x1b[A"[..]][..]),
        ("倒退鍵刪光", &[&b"rm"[..], b"\x7f\x7f"][..]),
        ("換行後又打字", &[&b"ls\rrm x"[..]][..]),
    ] {
        assert_held(&com0com_after(keys), what);
    }
}

/// 預打的字遇到 prompt 重畫、畫面卻沒有帶出它時，人機仲裁閘門會提早當成已結束（self-test 立刻可跑）；
/// 字仍在板子的輸入緩衝，Enter 照樣延後。
#[test]
fn i483_hold_does_not_follow_the_arbitration_gate() {
    let typed_ahead = || {
        let h = com0com_after(&[b"ls\r"]);
        h.inject_rx(b"ls\r\n");
        stream_key(&h, "t1", b"rm x");
        h.settle("預打半行已送出");
        h
    };
    let gate = typed_ahead();
    assert!(gate_sees_human_line(&gate), "對照：prompt 重畫之前閘門仍擋著");
    gate.inject_rx(PROMPT);
    gate.advance(secs(1));
    assert!(!gate_sees_human_line(&gate), "prompt 重畫後閘門已放行");

    let h = typed_ahead();
    h.inject_rx(PROMPT);
    assert_held(&h, "閘門已放行的預打半行");
}

/// 到期送出的 Enter 會把那一行送出去，之後的重試照原本的間隔，不再各等 60 秒。
#[test]
fn i483_own_enter_ends_the_line() {
    let h = com0com_after(&[b"rm x"]);
    assert_held(&h, "第一次");
    let again = enter_at(&h, 75);
    assert!(matches!(again, Some(1..=10)), "第二次 Enter：{again:?}");
}

// ---------------------------------------------------------------------------
// 有 human lease 且已按 Enter：現行規則保留
// ---------------------------------------------------------------------------

#[test]
fn i483_leased_console_is_held_even_after_enter() {
    let h = rig();
    let typist = Typist::new(&h, Who::Pty);
    reboot(&h);
    typist.key(&h, b"ls\r");
    assert_held(&h, "有 lease 且已按 Enter");
}

// ---------------------------------------------------------------------------
// 歸零與不適用的路徑
// ---------------------------------------------------------------------------

/// 板子又重開：舊的半行已不存在。
#[test]
fn i483_board_reboot_clears_the_half_line() {
    let h = com0com_after(&[b"rm x"]);
    h.advance(secs(1));
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    assert_not_held(&h, "板子又重開");
}

/// 手動 recover 是明確要求，立即送出救援鍵。
#[test]
fn i483_manual_recover_is_not_held() {
    let h = com0com_after(&[b"rm x"]);
    h.advance(secs(1));
    let from = tx_count(&h);
    let _reply = h.request_async(SessionRequest::Recover { force: false, timeout_s: 2.0 });
    h.settle("recover 起跑");
    assert_eq!(txs(&h, from).first().map(String::as_str), Some("\x03"));
}

/// 人機仲裁閘門的語意不變：`interactive-send` 留下的半行不擋 self-test 與 agent 命令。
#[test]
fn i483_arbitration_gate_still_ignores_interactive_send() {
    let h = rig();
    let id = open_agent(&h, 300.0, false);
    send(&h, &id, "rm x");
    close(&h, &id);
    assert!(!gate_sees_human_line(&h));
    let from = tx_count(&h);
    h.request(SessionRequest::Submit(agent_submit("echo hi")));
    h.settle("命令已送出");
    assert_eq!(txs(&h, from), ["echo hi\n"]);
}

// ---------------------------------------------------------------------------
// 各條會送 Enter 的確認路徑
// ---------------------------------------------------------------------------

/// 同步 reboot 後的自動恢復；回傳時 session 在 RECOVERING，開機尚未完成。
fn recovering(who: Who) -> (ActorRig, Typist) {
    let h = rig();
    let typist = Typist::new(&h, who);
    start(&h, "reboot", |req| req.expect_reboot = true);
    h.inject_rx(BANNER);
    h.advance(secs(1));
    h.inject_rx(KERNEL);
    h.advance(secs(1));
    assert_eq!(state(&h), "RECOVERING");
    (h, typist)
}

/// 延後後仍有一次完整的恢復機會：板子應答就回到 READY。
#[test]
fn i483_reboot_recovery_half_line_is_held_then_recovers() {
    for who in [Who::Pty, Who::Com0com] {
        let (h, typist) = recovering(who);
        typist.key(&h, b"rm x");
        h.inject_rx(BOOT_DONE);
        assert_held(&h, &format!("reboot 恢復（{who:?}）"));
        h.inject_rx(b"\r\n");
        h.inject_rx(PROMPT);
        h.wait_state("READY");
    }
}

/// 恢復路徑只看未結束的行；已按 Enter 者照舊不延後，有沒有 lease 都一樣。
#[test]
fn i483_reboot_recovery_finished_line_is_not_held() {
    for who in [Who::Pty, Who::Com0com] {
        let (h, typist) = recovering(who);
        typist.key(&h, b"ls\r");
        h.inject_rx(BOOT_DONE);
        assert_not_held(&h, &format!("reboot 恢復、已按 Enter（{who:?}）"));
    }
}

/// 一直打字、從不按 Enter：恢復的總時限前仍會送出 Enter，留一次完整的確認機會。
#[test]
fn i483_reboot_recovery_hold_is_capped() {
    let (h, typist) = recovering(Who::Com0com);
    typist.key(&h, b"a");
    h.inject_rx(BOOT_DONE);
    let from = tx_count(&h);
    let first = (1..=230u64).find(|second| {
        if second % 20 == 0 {
            typist.key(&h, b"a");
        }
        h.advance(secs(1));
        txs(&h, from).iter().any(|tx| tx == "\n")
    });
    assert!(matches!(first, Some(170..=185)), "總時限前送出：{first:?}");
    h.inject_rx(b"\r\n");
    h.inject_rx(PROMPT);
    h.wait_state("READY");
}

/// 重開恢復時，human 輸入還在寫入或排隊就不起跑探測：排隊的字先送完，Enter 才依未結束的行延後或直接送出。
#[test]
fn i483_reboot_recovery_waits_for_queued_typing() {
    for (queued, held) in [("s\r", false), ("s x", true)] {
        let (h, _typist) = recovering(Who::Com0com);
        let from = tx_count(&h);
        h.dev.script_write(vec![FakeWriteStep::BlockForever]);
        stream_key(&h, "t1", b"l");
        h.dev.wait_blocked();
        stream_key(&h, "t1", queued.as_bytes());
        h.settle("第二段已排隊");
        h.inject_rx(BOOT_DONE);
        for _ in 0..10 {
            h.advance(secs(1));
        }
        assert!(h.fence.with(|f| f.login_probe_guard.is_none()), "{queued:?}：輸入還沒結算，不起跑探測");
        h.dev.release_block();
        h.settle("卡住的寫入已送出");
        assert_eq!(txs(&h, from)[..2], ["l".to_string(), queued.to_string()], "照打字順序，中間沒有 Enter");
        if held {
            assert_held(&h, "排隊的半行送出後");
        } else {
            h.advance(secs(2));
            assert_eq!(txs(&h, from).get(2).map(String::as_str), Some("\n"), "整行送完就確認");
        }
    }
}

/// human 輸入一直寫不出去：恢復仍在總時限結束，不會永遠等。
#[test]
fn i483_reboot_recovery_deadline_applies_while_typing_is_stuck() {
    let (h, _typist) = recovering(Who::Com0com);
    h.dev.script_write(vec![FakeWriteStep::BlockForever]);
    stream_key(&h, "t1", b"l");
    h.dev.wait_blocked();
    h.inject_rx(BOOT_DONE);
    let left = (1..=400u64).find(|_| {
        h.advance(secs(1));
        state(&h) != "RECOVERING"
    });
    assert!(left.is_some(), "應在總時限離開 RECOVERING");
    h.dev.release_block();
}

/// BC-55：命令因板子重開中止，但有晚到的輸出而沒能立即探測，命令期間打的半行先送出；之後的探測等 60 秒。
#[test]
fn i483_half_line_flushed_after_aborted_command_is_held() {
    for who in [Who::Pty, Who::Com0com] {
        let h = rig();
        let typist = Typist::new(&h, who);
        let id = start(&h, "tail -f x", |_| {});
        let (reached_tx, reached) = crossbeam_channel::bounded(1);
        let (resume, resume_rx) = crossbeam_channel::bounded::<()>(1);
        h.rx.set_before_op_finished_watermark_hook_for_test(Some(std::sync::Arc::new(move |_| {
            let _ = reached_tx.send(());
            let _ = sw_pal::fakes::settle::stall_recv("停住命令回報", &resume_rx);
        })));
        h.inject_rx(BANNER);
        h.inject_rx(BOOT_DONE);
        h.advance(secs(1));
        typist.key(&h, b"rm x");
        h.advance(secs(2));
        h.recv_progress(&reached).expect("命令中止的回報已停住");
        let from = tx_count(&h);
        h.inject_rx(b"[   12.345678] late driver message\r\n");
        resume.send(()).unwrap();
        h.wait_done(&id);
        h.wait_for("半行已送出", |h| txs(h, from).iter().any(|tx| tx == "rm x"));
        assert_held(&h, &format!("中止後先送出的半行（{who:?}）"));
    }
}

/// BC-55：中止後能立即探測時，命令期間打的字還在暫存，探測不延後；字在 READY 之後送出一次。
#[test]
fn i483_immediate_probe_after_aborted_command_is_not_held() {
    let h = rig();
    let typist = Typist::new(&h, Who::Com0com);
    let id = start(&h, "tail -f x", |_| {});
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.advance(secs(1));
    typist.key(&h, b"rm x");
    let from = tx_count(&h);
    h.advance(secs(3));
    h.wait_done(&id);
    assert_eq!(txs(&h, from), ["\n"], "立即探測");
    h.inject_rx(b"\r\n");
    h.inject_rx(PROMPT);
    h.wait_for("READY 後補送", |h| txs(h, from).last().map(String::as_str) == Some("rm x"));
}

/// 確認失敗落到 ATTACHED 之後才打的半行：下一次重探也等 60 秒。
#[test]
fn i483_attached_reprobe_half_line_is_held() {
    let h = com0com_after(&[]);
    assert!(enter_at(&h, 10).is_some(), "第一次確認");
    h.advance(secs(3));
    assert_eq!(state(&h), "ATTACHED");
    stream_key(&h, "t1", b"rm x");
    h.settle("半行已送出");
    assert_held(&h, "ATTACHED 重探");
}

/// 每 20 秒打一段、從不按 Enter：不送 Enter，READY 再確認的 300 秒期限照舊，有沒有 lease 結果相同。
#[test]
fn i483_continuous_typing_does_not_extend_reconfirm_deadline() {
    for who in [Who::Pty, Who::Com0com] {
        let h = rig();
        let typist = Typist::new(&h, who);
        reboot(&h);
        let from = tx_count(&h);
        let failed = (0..320u64).find(|second| {
            if second % 20 == 0 {
                typist.key(&h, b"a");
            }
            h.advance(secs(1));
            h.get_state()["ready_reconfirm_failed"].as_bool() == Some(true)
        });
        assert!(matches!(failed, Some(295..=300)), "{who:?} 再確認失敗：{failed:?}");
        assert!(!txs(&h, from).iter().any(|tx| tx == "\n"), "{who:?} 打字期間不得送 Enter");
    }
}

/// boot_interrupt lease 送了按鍵卻沒攔到 autoboot：按鍵也是未結束的行，確認等到按鍵後 60 秒；
/// 關閉 lease 前補一個 Ctrl-U 就不必等。
#[test]
fn i483_boot_interrupt_key_holds_until_ctrl_u() {
    for (keys, expected) in [(&[" "][..], 52..=56), (&[" ", "\x15"][..], 1..=4)] {
        let h = rig();
        h.inject_rx(BANNER);
        let id = open_agent(&h, 120.0, true);
        for key in keys {
            send(&h, &id, key);
        }
        h.advance(secs(1));
        close(&h, &id);
        h.advance(secs(1));
        h.inject_rx(b"\r\n[    0.000000] Linux version 5.15\r\n");
        h.advance(secs(5));
        h.inject_rx(BOOT_DONE);
        let at = enter_at(&h, 75);
        assert!(at.is_some_and(|at| expected.contains(&at)), "按鍵 {keys:?}：{at:?}");
    }
}
