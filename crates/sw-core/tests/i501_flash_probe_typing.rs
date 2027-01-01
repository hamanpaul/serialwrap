//! issue 501：燒錄工具開啟 /dev/ttyMCU 時，daemon 會對 passthrough session 短暫探測以確認 MCU 接在哪條線。
//! 探測窗口內 console 打的字先暫存（不寫 UART、不丟棄）；探測結束而且不是這條線時照順序送出恰一次；
//! 確認是這條線（進入 FLASHING）時照既有規則作廢；FLASHING 期間打的字照舊丟棄。
#![cfg(feature = "test-fakes")]
mod support;

use support::flash_core::{bb, kit};
use support::{ActorRig, CoreHarness};
use sw_core::human_console::ConsoleTransportKind;
use sw_core::mailbox::ControlEvent;
use sw_core::session_core::{Effect, SessionRequest, SessionState};
use sw_core::tx_writer::FlashMode;
use sw_pal::traits::TxOutcome;
use sw_proto::pyjson::PyValue;

const PROBE: u64 = 1;

/// passthrough ATTACHED，c1 為第一個 attach 的 PTY console（raw 直接輸入）。
fn attached() -> CoreHarness {
    let mut h = kit::attached_passthrough();
    h.attach_pty_console("c1", true);
    h
}

/// 已經送到寫入端的 human 內容（依送出順序串起來）。
fn sent(h: &CoreHarness) -> String {
    h.human_tx().iter().map(|(_, _, payload)| String::from_utf8_lossy(payload).into_owned()).collect()
}

/// 授權探測並斷言前提：確實進入探測窗口。
fn start_probe(h: &mut CoreHarness, id: u64) {
    kit::probe_start(h, id).expect("前提：探測已授權");
    assert_eq!(kit::flash_mode(h), FlashMode::Probe(id), "前提：探測窗口已開");
    assert!(kit::ownership_flash_mode(h), "前提：human 輸入的 flash gate 已開");
}

/// 關掉自動完成後，把在途與排隊的直接輸入逐筆寫完，回傳這段期間寫出的內容。
fn write_all(h: &mut CoreHarness) -> String {
    let mut out = String::new();
    while h.core.human_console().lane.in_flight().is_some() {
        let (_, _, payload) = h.human_tx().last().cloned().expect("在途那一筆");
        out.push_str(&String::from_utf8_lossy(&payload));
        h.complete_human_tx(TxOutcome::Completed(payload.len()), None);
    }
    out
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

fn open_agent(h: &mut CoreHarness) -> String {
    let opened = h
        .rpc(SessionRequest::InteractiveOpen {
            owner: "agent:a".into(),
            timeout_s: 60.0,
            command: String::new(),
            allow_attached: false,
        })
        .expect("前提：agent lease 開得起來");
    opened.get("interactive_id").and_then(PyValue::as_str).unwrap_or_else(|| panic!("{opened:?}")).to_string()
}

fn has_human_tx(fx: &[Effect]) -> bool {
    fx.iter().any(|e| matches!(e, Effect::HumanTx { .. }))
}

/// F01：探測期間打整行，released 之後不按任何鍵就送出恰一次。
#[test]
fn i501_line_typed_during_probe_is_sent_after_it() {
    let mut h = attached();
    start_probe(&mut h, PROBE);
    let fx = h.input("c1", b"ls\r");
    assert!(!has_human_tx(&fx), "前提：探測期間不寫 UART");
    assert_eq!(sent(&h), "");
    let fx = kit::released(&mut h, PROBE);
    assert!(has_human_tx(&fx), "released 就是回放點，不必等下一次按鍵");
    assert_eq!(sent(&h), "ls\r", "恰送出一次");
    h.scan(Some(&[]));
    assert_eq!(sent(&h), "ls\r", "之後不再重送");
}

/// F02：前半段已寫到板子，後半段在探測期間打，released 後送出後半段，再按 Enter 板子收到完整的一行。
#[test]
fn i501_second_half_typed_during_probe_is_kept() {
    let mut h = attached();
    h.input("c1", b"echo ");
    assert_eq!(sent(&h), "echo ", "前提：前半段已寫到板子");
    start_probe(&mut h, PROBE);
    let fx = h.input("c1", b"hi");
    assert!(!has_human_tx(&fx), "前提：後半段在探測窗口內送到，不寫 UART");
    assert_eq!(sent(&h), "echo ");
    kit::released(&mut h, PROBE);
    assert_eq!(sent(&h), "echo hi");
    h.input("c1", b"\r");
    assert_eq!(sent(&h), "echo hi\r", "板子收到的是完整的一行");
}

/// F03：前一段寫入中、後一段在 TX 佇列時探測開始，released 之後兩段照順序各送出一次。
#[test]
fn i501_queued_half_is_kept_when_probe_starts() {
    let mut h = attached();
    h.set_auto_complete_human_tx(false);
    let fx = h.input("c1", b"x");
    assert!(has_human_tx(&fx), "前提：前一段寫入中");
    let fx = h.input("c1", b"yz");
    assert!(!has_human_tx(&fx), "前提：後一段在 TX 佇列");
    start_probe(&mut h, PROBE);
    let before = h.human_tx().len();
    let fx = h.complete_human_tx(TxOutcome::Completed(1), None);
    assert!(!has_human_tx(&fx), "探測期間佇列裡的字不寫 UART");
    assert_eq!(h.human_tx().len(), before);
    let fx = kit::released(&mut h, PROBE);
    assert!(has_human_tx(&fx), "released 後送出佇列裡的那段");
    let rest = write_all(&mut h);
    assert_eq!(rest, "yz", "後一段恰送出一次");
    assert_eq!(sent(&h), "xyz", "兩段照順序各一次");
}

/// F04：探測開始時還沒送出的整行（agent lease 期間暫存），released 後自動送出。
#[test]
fn i501_line_kept_by_probe_start_is_sent_when_it_ends() {
    // 直接輸入（raw）。
    let mut h = kit::ready_passthrough();
    h.attach_pty_console("c1", true);
    let lease = open_agent(&mut h);
    h.input("c1", b"ls\r");
    assert_eq!(h.deferred_len("c1"), 3, "前提：整行在探測開始時還沒送出");
    start_probe(&mut h, PROBE);
    h.rpc(SessionRequest::InteractiveClose { interactive_id: lease }).expect("lease 關閉");
    assert_eq!(sent(&h), "", "前提：探測期間不寫 UART");
    let fx = kit::released(&mut h, PROBE);
    assert!(has_human_tx(&fx));
    assert_eq!(sent(&h), "ls\r");
    assert_eq!(h.deferred_len("c1"), 0);

    // 行模式：第二個 console 不是直接輸入的擁有者，探測期間打的整行同樣先暫存，released 後取出、不遺失。
    let mut h = kit::ready_passthrough();
    h.attach_pty_console("c1", true);
    h.attach_pty_console("c2", true);
    start_probe(&mut h, PROBE);
    h.input("c2", b"echo hi\r");
    assert_eq!(h.deferred_len("c2"), 8, "前提：行模式的整行在探測窗口內暫存");
    kit::released(&mut h, PROBE);
    assert_eq!(h.deferred_len("c2"), 0, "released 後自動取出");
    assert!(rejected(&h).is_empty(), "沒有遺失或作廢：{:?}", rejected(&h));
    assert_eq!(sent(&h), "", "行模式不直接寫 UART");
}

/// F05（守門）：探測期間打的字在 FlashSyncMatched 後作廢並留下 reason=flash 的紀錄，FLASHING 期間與 FlashHolderGone 之後都不送出。
#[test]
fn i501_matched_probe_drops_stored_input() {
    let mut h = kit::ready_passthrough();
    h.attach_pty_console("c1", true);
    start_probe(&mut h, PROBE);
    h.input("c1", b"abc");
    assert_eq!(sent(&h), "", "前提：探測窗口內的字沒有寫 UART");
    kit::matched(&mut h, PROBE).expect("matched");
    assert_eq!(kit::state(&h), SessionState::Flashing);
    assert!(kit::has_warn(&h, "reason=flash"), "留下 reason=flash 的紀錄：{:?}", h.warns());
    assert_eq!(h.deferred_len("c1"), 0);
    h.input("c1", b"def");
    assert_eq!(sent(&h), "", "FLASHING 期間不送出");
    kit::holder_gone(&mut h, PROBE);
    assert_eq!(sent(&h), "", "FlashHolderGone 之後也不送出");
    h.scan(Some(&[]));
    assert_eq!(sent(&h), "");
    h.input("c1", b"k");
    assert_eq!(sent(&h), "k", "之後新打的字照一般規則送出");
}

/// F06（守門）：FLASHING 期間打的字照舊丟棄，結束後不補送。
#[test]
fn i501_typing_while_flashing_is_dropped() {
    let mut h = kit::ready_passthrough();
    h.attach_pty_console("c1", true);
    start_probe(&mut h, PROBE);
    kit::matched(&mut h, PROBE).expect("matched");
    assert_eq!(kit::flash_mode(&h), FlashMode::Flashing, "前提：FLASHING");
    let fx = h.input("c1", b"sbl-poison");
    assert!(!has_human_tx(&fx));
    assert!(kit::has_warn(&h, "reason=flash"), "{:?}", h.warns());
    assert_eq!(h.deferred_len("c1"), 0, "不暫存");
    kit::holder_gone(&mut h, PROBE);
    h.scan(Some(&[]));
    assert_eq!(sent(&h), "", "結束後不補送");
    h.input("c1", b"k");
    assert_eq!(sent(&h), "k");
}

/// F07：連續兩次探測（probe_id 不同）之間與期間都有人打字，全部結束後照打字順序送出。
#[test]
fn i501_back_to_back_probes_keep_the_order() {
    let mut h = attached();
    start_probe(&mut h, 1);
    h.input("c1", b"A1");
    h.input("c1", b"A2");
    assert_eq!(sent(&h), "", "前提：第一次探測期間不寫 UART");
    kit::released(&mut h, 1);
    assert_eq!(sent(&h), "A1A2", "第一次探測結束後照順序送出");
    h.input("c1", b"B");
    assert_eq!(sent(&h), "A1A2B", "兩次探測之間打的字照一般規則送出");
    start_probe(&mut h, 2);
    h.input("c1", b"C1");
    h.input("c1", b"C2");
    assert_eq!(sent(&h), "A1A2B", "前提：第二次探測期間不寫 UART");
    kit::released(&mut h, 2);
    assert_eq!(sent(&h), "A1A2BC1C2", "照打字順序，各一次");
}

/// F08：探測期間打了一行加半行後斷線，released 後整行送出恰一次、半行丟棄並留 client_gone_fragment 紀錄。
#[test]
fn i501_typist_leaving_during_probe() {
    let mut h = kit::attached_passthrough();
    h.connect_stream_console("c1", ConsoleTransportKind::Com0com);
    start_probe(&mut h, PROBE);
    let fx = h.input("c1", b"ls\rcat");
    assert!(!has_human_tx(&fx), "前提：探測期間不寫 UART");
    let fx = h.disconnect("c1");
    assert!(!has_human_tx(&fx), "前提：斷線也不在探測期間寫 UART");
    assert_eq!(sent(&h), "");
    kit::released(&mut h, PROBE);
    h.scan(Some(&[]));
    assert_eq!(write_all(&mut h), "", "自動完成時已全部寫出");
    assert_eq!(sent(&h), "ls\r", "整行恰送出一次");
    assert_eq!(rejected(&h), [("client_gone_fragment".to_string(), 3)], "半行丟棄並留紀錄");
}

/// F09（守門）：探測中發生 I/O 錯誤，恢復之後打的字照一般規則送出，不再暫存。
#[test]
fn i501_probe_ended_by_io_error_does_not_keep_deferring() {
    let rig: ActorRig = bb::attached(true);
    let c1 = rig.attach_pty_console("c1");
    bb::settle(&rig);
    let grant = bb::probe_start(&rig, 3).expect("前提：探測已授權");
    assert_eq!(bb::flash_mode(&rig), FlashMode::Probe(3));
    c1.push_input(b"during");
    bb::settle(&rig);
    rig.send_control(ControlEvent::UartIoError { epoch: grant.epoch, reason: "SERIAL_READ".into() });
    rig.wait_for("I/O error 後重新 ATTACHED", |r| {
        r.get_state().get("state").and_then(PyValue::as_str) == Some("ATTACHED")
            && r.fence.with(|f| f.active_epoch.is_some_and(|e| e != grant.epoch))
    });
    assert_eq!(bb::flash_mode(&rig), FlashMode::Off);
    let tx0 = rig.dev.tx_len();
    let warns0 = rig.stderr_lines().len();
    bb::type_until_dut_receives(&rig, &c1, tx0, b"r");
    assert!(
        !rig.stderr_lines()[warns0..].iter().any(|l| l.contains("reason=flash")),
        "恢復後不再當成燒錄中：{:?}",
        &rig.stderr_lines()[warns0..]
    );
}

/// F10：TCP console 的 F01。
#[test]
fn i501_tcp_console_typing_during_probe() {
    let mut h = kit::attached_passthrough();
    h.connect_stream_console("c1", ConsoleTransportKind::TcpTelnet);
    start_probe(&mut h, PROBE);
    let fx = h.input("c1", b"ls\r");
    assert!(!has_human_tx(&fx), "前提：探測期間不寫 UART");
    assert_eq!(sent(&h), "");
    kit::released(&mut h, PROBE);
    assert_eq!(sent(&h), "ls\r", "不按任何鍵就送出恰一次");
    h.scan(Some(&[]));
    assert_eq!(sent(&h), "ls\r");
}
