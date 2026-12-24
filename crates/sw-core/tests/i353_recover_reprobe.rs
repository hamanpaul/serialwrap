//! issue 353 第 1 項：READY recover 進行中，自動重探不得起跑（裁決 v053「測試的決定性」第 5 點）。
//!
//! 情境：READY 收到 recover，救援鍵 Ctrl-C 引出開機 banner（U-Boot quiet armed），之後 `boot_done_regex` 解除 quiet、
//! READY 再確認待辦；Ctrl-C 的 prompt 等待逾時後送 Ctrl-D，recover 在等 Ctrl-D 的 prompt。此時 RX 已靜默滿 3 s，
//! 依重探規則本來可以起跑。規則：recover 在途期間多次 tick 都不送自動重探的換行、不清空 RX 視窗、不動重探進度；
//! recover 結束後照原本的條件重新評估（同一個 READY 再確認待辦，RX 靜默滿 3 s 後的 tick 照常起跑重探）。
//!
//! 一律使用 `ActorRig::new_with_controlled_clock`，FakeClock 只由測試推進；只等明確事件（WAL TX、RX 視窗、
//! regex 等待計數、RPC 回覆），實時上限只當安全網。

#![cfg(feature = "test-fakes")]

mod support;

use std::time::Duration;

use support::*;
use sw_core::mailbox::ControlEvent;
use sw_core::session_core::SessionRequest;
use sw_proto::pyjson::{PyDict, PyValue};

const PROFILE: &str = "profiles:\n  r:\n    platform: prpl\n    prompt_regex: '(?m)^root@prplOS:.*# '\n    boot_done_regex: 'Please press Enter to activate this console'\n    timeout_s: 2.0\n    timeout_recovery_keys: [CTRL_C, CTRL_D]\ntargets:\n  - {com: COM0, profile: r, act_no: 1, alias: r+1, device_by_id: /s/by-id/usb-A}\n";
const PROMPT: &[u8] = b"root@prplOS:~# ";
const BANNER: &[u8] = b"\r\nU-Boot 2024.04 (Oct 01 2024)\r\n";
const BOOT_DONE: &[u8] = b"\r\nPlease press Enter to activate this console\r\n";

fn tx_since(h: &ActorRig, count: usize) -> Vec<Vec<u8>> {
    h.wal_tx_payloads().into_iter().skip(count).collect()
}

/// 推進 FakeClock 並送一次 Tick；以 GetState 往返確認 actor 已處理該 Tick。
fn tick(h: &ActorRig, d: Duration) -> PyDict {
    h.clock.advance(d);
    h.send_control(ControlEvent::Tick);
    h.get_state()
}

fn window(h: &ActorRig) -> String {
    h.rx.snapshot_from(0).text
}

#[test]
fn i353_ready_recover_in_flight_suppresses_auto_reprobe_then_resumes() {
    let h = ActorRig::new_with_controlled_clock(PROFILE).ready_with_prompt(PROMPT);
    h.dev.on_tx_reply(b"\x03", BANNER);

    let checks_before_recover = h.rx.regex_wait_checks_for_test();
    let recover = h.request_async(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    h.wait_for("Recover 送出 Ctrl-C 且 U-Boot quiet 已 armed", |h| {
        h.wal_tx_payloads().iter().any(|p| p == b"\x03")
            && h.get_state()
                .get("boot_quiet_remaining_s")
                .is_some_and(|remaining| !remaining.is_null())
    });
    h.inject_rx_reader_processed(BOOT_DONE);
    h.wait_for("boot_done 解除 quiet、READY 再確認待辦", |h| {
        let session = h.get_state();
        session.get("boot_quiet_remaining_s") == Some(&PyValue::Null)
            && session.get("ready_reconfirm_pending") == Some(&PyValue::Bool(true))
    });
    h.wait_for("Ctrl-C 的 prompt 等待已起算期限", |h| {
        h.rx.regex_wait_checks_for_test() > checks_before_recover
    });

    // Ctrl-C 的 prompt 等待（2 s）到期 → 送 Ctrl-D、開始等 Ctrl-D 的 prompt。
    let checks_before_ctrl_d = h.rx.regex_wait_checks_for_test();
    tick(&h, Duration::from_secs(2));
    h.wait_for("Recover 送出 Ctrl-D", |h| {
        h.wal_tx_payloads().iter().any(|p| p == b"\x04")
    });
    h.wait_for("Ctrl-D 的 prompt 等待已起算期限", |h| {
        h.rx.regex_wait_checks_for_test() > checks_before_ctrl_d
    });
    assert!(
        recover.try_recv().is_err(),
        "前置：recover 仍在等 Ctrl-D 的 prompt"
    );

    // recover 在途：RX 已靜默滿 3 s（boot_done 之後沒有 RX）、READY 再確認待辦，連續多次 tick。
    let tx_before = h.wal_tx_payloads().len();
    let dev_tx_before = h.dev.tx_len();
    let window_before = window(&h);
    let attempts_before = h.get_state()["reprobe_attempts"].clone();
    for step in 0..3 {
        let session = tick(&h, Duration::from_millis(500));
        assert_eq!(
            session.get("ready_reconfirm_pending"),
            Some(&PyValue::Bool(true)),
            "第 {step} 次 tick：READY 再確認仍待辦"
        );
        assert_eq!(
            session.get("next_reprobe_at"),
            Some(&PyValue::Null),
            "第 {step} 次 tick：recover 在途不得排入自動重探：{session:?}"
        );
        assert_eq!(
            session["reprobe_attempts"], attempts_before,
            "第 {step} 次 tick：不動重探進度"
        );
    }
    assert!(
        tx_since(&h, tx_before).is_empty(),
        "recover 在途不得送自動重探的換行：{:?}",
        tx_since(&h, tx_before)
    );
    assert_eq!(h.dev.tx_len(), dev_tx_before, "UART 沒有新 TX");
    assert_eq!(window(&h), window_before, "recover 在途不得清空 RX 視窗");
    assert!(
        recover.try_recv().is_err(),
        "前置：tick 期間 recover 仍在等 Ctrl-D 的 prompt"
    );

    // Ctrl-D 的 prompt 在期限前到達：recover 以 CTRL_D 救回。
    h.inject_rx_reader_processed(b"\r\nroot@prplOS:~# ");
    let recovered = recover
        .recv_timeout(Duration::from_secs(10))
        .expect("Recover 回覆")
        .expect("Recover ok");
    assert_eq!(
        recovered["error_code"],
        PyValue::from("PROMPT_TIMEOUT_RECOVERED"),
        "{recovered:?}"
    );
    assert_eq!(recovered["recovery_action"], PyValue::from("CTRL_D"));

    // recover 結束後照原本的條件重新評估：RX 靜默滿 3 s 後的 tick 起跑 READY 再確認的重探。
    let after_recover = h.wal_tx_payloads().len();
    let session = tick(&h, Duration::from_secs(1));
    assert_eq!(
        session.get("next_reprobe_at"),
        Some(&PyValue::Null),
        "RX 未靜默滿 3 s 前照舊不重探"
    );
    let session = tick(&h, Duration::from_millis(2500));
    assert!(
        session
            .get("next_reprobe_at")
            .is_some_and(|next| !next.is_null()),
        "recover 結束後重探照常評估並起跑：{session:?}"
    );
    h.wait_for("自動重探送出換行", |h| {
        tx_since(h, after_recover).iter().any(|p| p == b"\n")
    });
}
