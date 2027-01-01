//! issue 462：同一個 COM 一直有輸出時，background 命令的擷取不會結束。
//!
//! 規則：
//! - R1 同一 session 的下一筆命令真正開始執行時，不論模式（line、background、interactive、reboot），立即結束先前
//!   所有擷取並同步索引。
//! - R2 狀態照舊：有 error_code 者為 `error`，其餘為 `done`。
//! - R3 新命令開始之前已收到的輸出留在舊擷取；開始之後的輸出（含回顯）不進舊擷取。
//! - R4 命令在開始之前被拒絕、取消或沖刷時，不結束先前的擷取。
//! - R5 沒有下一筆命令時行為不變：持續有輸出就保持 active，靜默滿 quiet_window_s 才結束，沒有總時限。
//! - R6 只影響同一 session。
//! - R7 64 份上限、4 MiB 環形上限、落地檔、quiet_window_s 的意義不變。
//!
//! 情況表：
//!
//! | 情況 | 期望 |
//! |---|---|
//! | B01 背景命令 A 終態後送背景命令 B | B 開始時 A 為 done、索引 inactive；A 含之前的 log，不含 B 的回顯與之後的輸出 |
//! | B02 持續印 log，連續 200 筆 background | 任何時刻 active 最多 1 份；索引不超過 64 |
//! | B03 最後一筆之後沒有新命令，印 log 60 秒 | 仍 active 且持續收錄；靜默 2 秒後 done |
//! | B04 A 逾時（帶 error_code），再送 B | A 為 error，error_code 不變 |
//! | B05 下一筆命令開始前被拒絕（AUTOBOOT_QUIET、interactive 遇既有 lease） | A 仍 active |
//! | B06 下一筆為 line 命令 | 同現況 |
//! | B07 兩個 session | 另一個 session 的擷取仍 active |
//!
//! 時鐘只由測試推進，只等明確事件。

#![cfg(feature = "test-fakes")]

mod support;

use std::sync::Arc;
use std::time::Duration;

use support::*;
use sw_core::capture::BackgroundIndex;
use sw_core::session_core::SessionRequest;
use sw_pal::fakes::serial::FakeWriteStep;
use sw_proto::pyjson::{PyDict, PyValue};

const PROMPT: &str = "root@t:/# ";

fn settle_capture_finalize(h: &ActorRig) {
    assert!(
        h.rx.wait_for_reader_finalize_for_test(RIG_WAIT),
        "reader 結束在途 read 後應喚醒 actor 收尾"
    );
    let _ = h.get_state();
}

fn rig_with_index(profile: &str) -> (ActorRig, Arc<BackgroundIndex>) {
    let index = BackgroundIndex::new();
    let h = ActorRig::new_with_bg_index(profile, |_| {}, index.clone()).ready();
    (h, index)
}

/// 命令送出後板子回顯、輸出並回到提示符。
fn reply_for(h: &ActorRig, command: &str) {
    h.dev.on_tx_reply(
        format!("{command}\n").as_bytes(),
        format!("{command}\r\nx\r\n{PROMPT}").as_bytes(),
    );
}

/// 送出 background 命令並等它進入終態；回傳 cmd_id。
fn bg_done(h: &ActorRig, command: &str) -> String {
    reply_for(h, command);
    let id = h.submit_with(command, |r| r.mode = "bg".into());
    h.wait_done(&id);
    id
}

fn tail(h: &ActorRig, id: &str) -> PyDict {
    h.request(SessionRequest::ResultTail {
        cmd_id: id.to_string(),
        from_chunk: 0,
        limit: 100_000,
    })
}

fn tail_text(tail: &PyDict) -> String {
    let PyValue::List(chunks) = &tail["chunks"] else {
        panic!("result-tail chunks 應為 list：{tail:?}");
    };
    chunks.iter().filter_map(PyValue::as_str).collect()
}

/// 板子印一行 log，之後推進 0.1 秒。
fn log_tick(h: &ActorRig, n: usize) {
    h.inject_rx(format!("log {n}\r\n").as_bytes());
    h.advance(Duration::from_millis(100));
}

#[test]
fn i462_next_background_closes_previous() {
    let (h, index) = rig_with_index(SHELL_PROFILE);
    let a = bg_done(&h, "bgA");
    for n in 0..5 {
        log_tick(&h, n);
    }
    assert_eq!(tail(&h, &a)["status"], PyValue::from("active"), "B 開始前 A 仍在收錄");
    assert_eq!(index.active_for_test(&a), Some(true));

    let b = bg_done(&h, "bgB");
    let after = tail(&h, &a);
    assert_eq!(after["status"], PyValue::from("done"), "B 開始時 A 立刻結束：{after:?}");
    assert_eq!(after["error_code"], PyValue::Null);
    assert_eq!(index.active_for_test(&a), Some(false), "索引同步為非 active");
    let text_a = tail_text(&after);
    assert!(text_a.contains("log 4"), "B 開始前的 log 留在 A：{text_a:?}");
    assert!(!text_a.contains("bgB"), "B 的回顯不得進 A：{text_a:?}");

    // B 開始之後的輸出只進 B。
    log_tick(&h, 100);
    let text_a = tail_text(&tail(&h, &a));
    assert!(!text_a.contains("log 100"), "B 之後的輸出不得進 A：{text_a:?}");
    let tail_b = tail(&h, &b);
    assert_eq!(tail_b["status"], PyValue::from("active"));
    assert_eq!(index.active_for_test(&b), Some(true));
    let text_b = tail_text(&tail_b);
    assert!(text_b.contains("bgB") && text_b.contains("log 100"), "B 正常收錄：{text_b:?}");
}

#[test]
fn i462_many_background_stay_bounded() {
    let (h, index) = rig_with_index(SHELL_PROFILE);
    let mut ids: Vec<String> = Vec::new();
    for i in 0..200 {
        let id = bg_done(&h, &format!("bg{i}"));
        log_tick(&h, i);
        ids.push(id);
        let active = ids
            .iter()
            .filter(|id| index.active_for_test(id) == Some(true))
            .count();
        assert!(active <= 1, "第 {i} 筆之後 active 擷取 {active} 份（上限 1）");
        assert!(index.len() <= 64, "第 {i} 筆之後索引 {} 份（上限 64）", index.len());
    }
    // 被淘汰者照現況回應 CMD_NOT_FOUND；最新者仍在。
    let evicted = tail(&h, &ids[0]);
    assert_eq!(evicted["error_code"], PyValue::from("CMD_NOT_FOUND"), "{evicted:?}");
    assert_eq!(tail(&h, ids.last().unwrap())["status"], PyValue::from("active"));
}

#[test]
fn i462_last_background_keeps_collecting() {
    let (h, index) = rig_with_index(SHELL_PROFILE);
    let a = bg_done(&h, "bgLast");
    for n in 0..600 {
        log_tick(&h, n);
        if n % 100 == 99 {
            let t = tail(&h, &a);
            assert_eq!(t["status"], PyValue::from("active"), "n={n}：{t:?}");
            assert_eq!(index.active_for_test(&a), Some(true));
            assert!(tail_text(&t).contains(&format!("log {n}")), "持續收錄 n={n}");
        }
    }
    h.advance(Duration::from_secs(2));
    settle_capture_finalize(&h);
    let t = tail(&h, &a);
    assert_eq!(t["status"], PyValue::from("done"), "{t:?}");
    assert_eq!(t["error_code"], PyValue::Null);
    assert_eq!(index.active_for_test(&a), Some(false));
}

#[test]
fn i462_error_capture_keeps_error() {
    let (h, index) = rig_with_index(SHELL_PROFILE);
    h.dev.on_tx_reply(b"\x03", format!("^C\r\n{PROMPT}").as_bytes());
    let a = h.submit_with("hang", |r| {
        r.mode = "bg".into();
        r.timeout_s = 1.0;
    });
    let mut waited = 0;
    loop {
        if h.command_get(&a)
            .get("done_at")
            .is_some_and(|v| !matches!(v, PyValue::Null))
        {
            break;
        }
        assert!(waited < 30, "命令應逾時結束");
        h.advance(Duration::from_millis(500));
        waited += 1;
    }
    h.wait_state("READY");
    let before = tail(&h, &a);
    assert_eq!(before["status"], PyValue::from("active"), "{before:?}");
    let code = before["error_code"].clone();
    assert!(!matches!(code, PyValue::Null), "A 帶 error_code：{before:?}");

    let _b = bg_done(&h, "bgB");
    let after = tail(&h, &a);
    assert_eq!(after["status"], PyValue::from("error"), "{after:?}");
    assert_eq!(after["error_code"], code, "error_code 不變");
    assert_eq!(index.active_for_test(&a), Some(false));
}

#[test]
fn i462_rejected_command_keeps_capture() {
    let (h, index) = rig_with_index(SHELL_PROFILE);
    let a = bg_done(&h, "bgA");
    log_tick(&h, 0);

    // (1) interactive 遇既有 lease 被拒：命令已出列但開始前即被拒。
    let open = h.request(SessionRequest::InteractiveOpen {
        owner: "other".into(),
        timeout_s: 60.0,
        command: String::new(),
        allow_attached: false,
    });
    assert_eq!(open["ok"], PyValue::Bool(true), "{open:?}");
    let refused = h.submit_with("iact", |r| r.mode = "interactive".into());
    let rec = h.wait_done(&refused);
    assert_eq!(rec["error_code"], PyValue::from("SESSION_INTERACTIVE_BUSY"), "{rec:?}");
    assert_eq!(tail(&h, &a)["status"], PyValue::from("active"), "被拒的 interactive 不得結束 A");
    assert_eq!(index.active_for_test(&a), Some(true));
    let interactive_id = open["interactive_id"].as_str().expect("interactive_id").to_string();
    let _ = h.request(SessionRequest::InteractiveClose { interactive_id });

    // (3) 佇列中取消：前景被 interactive 命令的 TX 占住，排隊的命令取消後，A 仍 active。
    h.dev.script_write(vec![FakeWriteStep::AcceptThenWouldBlock(3)]);
    let open = h.request_async(SessionRequest::InteractiveOpen {
        owner: "other".into(),
        timeout_s: 60.0,
        command: "sleep 1".into(),
        allow_attached: false,
    });
    assert!(h.dev.wait_paused(RIG_WAIT), "interactive 命令的 TX 應停在 gate 外");
    let queued = h.submit_with("queued", |_| {});
    let rep = h.request(SessionRequest::CancelQueued { cmd_id: queued.clone() });
    assert_eq!(rep["ok"], PyValue::Bool(true), "{rep:?}");
    let q = h.command_get(&queued);
    assert_eq!(q["status"], PyValue::from("accepted"), "取消時仍在佇列中：{q:?}");
    h.dev.release_pause();
    let open = open.recv_timeout(RIG_WAIT).expect("interactive open 回覆").expect("interactive open");
    assert_eq!(open["ok"], PyValue::Bool(true), "{open:?}");
    h.settle("interactive 命令的 TX 放行之後");
    assert!(
        !h.wal_tx_payloads().contains(&b"queued\n".to_vec()),
        "取消的命令不得送出"
    );
    assert_eq!(tail(&h, &a)["status"], PyValue::from("active"), "佇列中取消不得結束 A");
    assert_eq!(index.active_for_test(&a), Some(true));

    // (2) AUTOBOOT_QUIET：提交即被拒。
    h.inject_rx(b"\r\nU-Boot 2024.04 (Oct 01 2024)\r\n");
    let resp = h.request(SessionRequest::Submit(agent_submit("nope")));
    assert_eq!(resp["error_code"], PyValue::from("AUTOBOOT_QUIET"), "{resp:?}");
    assert_eq!(tail(&h, &a)["status"], PyValue::from("active"), "被拒的命令不得結束 A");
    assert_eq!(index.active_for_test(&a), Some(true));
}

#[test]
fn i462_line_command_rule_unchanged() {
    let (h, index) = rig_with_index(SHELL_PROFILE);
    let a = bg_done(&h, "bgA");
    log_tick(&h, 0);
    assert_eq!(tail(&h, &a)["status"], PyValue::from("active"));
    h.dev
        .on_tx_reply(b"echo fg\n", format!("echo fg\r\nfg\r\n{PROMPT}").as_bytes());
    let fg = h.submit_ok("echo fg");
    h.wait_done(&fg);
    let after = tail(&h, &a);
    assert_eq!(after["status"], PyValue::from("done"), "{after:?}");
    assert_eq!(index.active_for_test(&a), Some(false));
    let text = tail_text(&after);
    assert!(text.contains("log 0"), "{text:?}");
    assert!(!text.contains("fg"), "已終結的 capture 不得被後續命令汙染：{text:?}");
}

#[test]
fn i462_other_session_unaffected() {
    let index = BackgroundIndex::new();
    let com1_profile = SHELL_PROFILE.replace("COM0", "COM1");
    let h0 = ActorRig::new_with_bg_index(SHELL_PROFILE, |_| {}, index.clone()).ready();
    let h1 = ActorRig::new_with_bg_index(&com1_profile, |_| {}, index.clone()).ready();
    // 各 rig 的 cmd_id 序列相同；COM1 先跑一筆 line 命令錯開編號，避免共用索引的鍵相撞。
    h1.dev
        .on_tx_reply(b"pre\n", format!("pre\r\nx\r\n{PROMPT}").as_bytes());
    let pre = h1.submit_ok("pre");
    h1.wait_done(&pre);
    let a0 = bg_done(&h0, "bg0");
    log_tick(&h0, 0);
    let a1 = bg_done(&h1, "bg1");
    assert_eq!(tail(&h1, &a1)["status"], PyValue::from("active"));
    // COM1 送出 background 命令；COM0 的擷取不受影響。
    let b1 = bg_done(&h1, "bg1b");
    assert_eq!(tail(&h1, &b1)["status"], PyValue::from("active"));
    assert_eq!(tail(&h0, &a0)["status"], PyValue::from("active"), "另一個 session 不受影響");
    assert_eq!(index.active_for_test(&a0), Some(true));
    assert_eq!(index.active_for_test(&b1), Some(true));
}
