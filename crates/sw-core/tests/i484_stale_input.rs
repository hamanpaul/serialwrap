//! issue 484：板子重開（reboot 命令、開機 banner）或命令逾時之後，主控台接著打的第一段字不得被丟掉，而且丟棄要留紀錄。
//!
//! 規則摘要：
//! - R1 輸入世代改變並發布之後，一律喚醒 console hub 一次，讓它重新取快照；世代改變之後才打的字照常送出或暫存。
//! - R4 世代改變之前打的字仍然丟棄，但在線 console 的每一筆丟棄都要寫 `console_input_rejected`：
//!   (a) `console_input` 因 `stale_epoch` 丟棄的每一段各一筆（`items=1`）；
//!   (b) 世代改變清掉的暫存與 lane 待送輸入，每個 client（同一 lifetime）合併為一筆，`reason` 為該次失效原因。
//! - R5 同一段輸入只有一個結果：送出一次，或丟棄並記錄一次；待移除的 console、孤兒輸入已有紀錄，不得重複記。
//!
//! 情況表（函式名稱固定）：
//!
//! | 情況 | 測試 |
//! |---|---|
//! | W01 reboot 命令板子無輸出，之後打字 | `i484_key_after_silent_reboot_command_is_sent` |
//! | W02 命令逾時板子無輸出，之後打字 | `i484_key_after_silent_command_timeout_is_sent` |
//! | W03 開機 banner 之後打字，重複 10 輪 | `i484_key_after_boot_banner_is_sent` |
//! | W04 第二個 console 整行送出 | `i484_second_console_key_is_sent` |
//! | W05 讀到字之後世代才改變（舊世代的字） | `i484_key_read_before_invalidation_is_recorded` |
//! | W06 recovery 清掉兩個 console 的暫存 | `i484_deferred_keys_dropped_by_recovery_are_recorded` |
//! | W07 banner 清掉兩個 console 的暫存 | `i484_deferred_keys_dropped_by_banner_are_recorded` |
//! | W08 在途一筆、排隊一筆時世代改變 | `i484_inflight_key_is_recorded_once_by_outcome` |
//! | W09 待移除的 console 與孤兒輸入不重複記（守門） | `i484_disconnecting_console_not_recorded_twice` |
//! | W10 沒有待送輸入時不寫 META（守門） | `i484_no_pending_input_no_record` |
//!
//! 一律使用 FakeClock，只由測試推進；只等明確事件，實時上限只當安全網。

#![cfg(feature = "test-fakes")]

mod support;

use std::time::Duration;

use support::*;
use sw_core::deferred::InvalidateReason;
use sw_core::human_console::ConsoleTransportKind;
use sw_core::mailbox::ControlEvent;
use sw_core::session_core::Effect;
use sw_core::tx_writer::FenceReject;
use sw_pal::traits::TxOutcome;
use sw_proto::pyjson::{PyDict, PyValue};

const PROMPT: &[u8] = b"root@prplOS:~# ";
const PRPL_PROMPT: &str = "(?m)^root@prplOS:.*# ";
const BANNER: &[u8] = b"\r\nU-Boot 2024.04 (Oct 01 2024)\r\n";
const REJECTED: &str = "console_input_rejected";

fn profile() -> String {
    format!("profiles:\n  r:\n    platform: prpl\n    prompt_regex: '{PRPL_PROMPT}'\n    login_regex: '(?mi)^\\S* login:\\s*$'\n    boot_done_regex: 'Please press Enter to activate this console'\n    timeout_s: 2.0\n    timeout_recovery_keys: [CTRL_C, CTRL_D]\ntargets:\n  - {{com: COM0, profile: r, act_no: 1, alias: r+1, device_by_id: /s/by-id/usb-A}}\n")
}

/// 這些測試要觀察「世代改變之後沒有任何喚醒」：同一個行程裡別的 hub 測試同時在跑會改變執行緒的排程，讓殘留的喚醒落在
/// 世代改變之後而遮住缺陷，所以用 ActorRig 的測試一次只跑一個。
static HUB_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    HUB_TESTS.lock().unwrap_or_else(|e| e.into_inner())
}

fn rig() -> ActorRig {
    rig_with(&profile())
}

fn rig_with(profile: &str) -> ActorRig {
    let h = ActorRig::new_with_hub_controlled_clock(profile).ready_with_prompt(PROMPT);
    // FakeClock 從 0 起算，而時刻 0 的 RX 視為「沒收過」；先離開 0。
    h.advance(Duration::from_secs(1));
    h
}

/// 已寫到 UART 的位元組（依序串接）。
fn sent(h: &ActorRig) -> Vec<u8> {
    h.wal_tx_payloads().concat()
}

fn count_in(haystack: &[u8], needle: &[u8]) -> usize {
    haystack.windows(needle.len()).filter(|w| *w == needle).count()
}

fn rejected(h: &ActorRig) -> Vec<PyDict> {
    h.wal_meta_events()
        .into_iter()
        .filter(|meta| meta["event"].as_str() == Some(REJECTED))
        .collect()
}

fn rejected_of(h: &ActorRig, reason: &str) -> Vec<PyDict> {
    rejected(h).into_iter().filter(|m| m["reason"].as_str() == Some(reason)).collect()
}

fn stale_warnings(h: &ActorRig) -> usize {
    h.stderr_lines().iter().filter(|line| line.contains("reason=stale_epoch")).count()
}

fn meta_str<'a>(meta: &'a PyDict, key: &str) -> &'a str {
    meta[key].as_str().unwrap_or_default()
}

fn meta_int(meta: &PyDict, key: &str) -> i64 {
    meta[key].as_i64().unwrap_or(-1)
}

fn input_epoch(h: &ActorRig) -> u64 {
    h.fence.with(|f| f.input_epoch)
}

/// 送出命令並等到它已寫到 UART。
fn start(h: &ActorRig, command: &str, timeout_s: f64) -> String {
    let id = h.submit_with(command, |req| req.timeout_s = timeout_s);
    let mut line = command.as_bytes().to_vec();
    line.push(b'\n');
    h.wait_for("命令已寫出", |h| h.wal_tx_payloads().contains(&line));
    h.settle("命令等待結果");
    id
}

/// 確認 READY 的探測（`\n`）由板子以提示符應答；`on_tx_reply` 只觸發一次，要在探測之前登記。
fn board_answers_probe(h: &ActorRig) {
    h.dev.on_tx_reply(b"\n", PROMPT);
}

/// 板子恢復：每秒印出一次提示符（等同回應探測的 Enter），時間往前走，讓暫存的字與排隊的命令有機會送出。
fn recover_and_run(h: &ActorRig) {
    for _ in 0..70 {
        h.inject_rx(b"\r\n");
        h.inject_rx(PROMPT);
        h.advance(Duration::from_secs(1));
    }
}

// ---------------------------------------------------------------------------
// W01～W04：世代改變之後才打的字照常送出
// ---------------------------------------------------------------------------

#[test]
fn i484_key_after_silent_reboot_command_is_sent() {
    let _serial = serial();
    let h = rig();
    let console = h.attach_pty_console("i484");
    h.flush_hub_wakes();
    let epoch_before = input_epoch(&h);
    let _id = start(&h, "reboot", 120.0);
    // 板子沒有任何輸出，時鐘不推進：世代已因 reboot 命令與 quiet 重啟而改變（兩個失效點）。
    h.wait_for("世代已改變", |h| input_epoch(h) >= epoch_before + 2);
    h.settle("失效之後 hub 已停放");
    console.push_input(b"KEY1.");
    h.settle("按鍵已處理");
    recover_and_run(&h);
    let tx = sent(&h);
    assert_eq!(count_in(&tx, b"KEY1."), 1, "reboot 之後打的字恰好送出一次：{tx:?}");
    assert_eq!(stale_warnings(&h), 0, "世代改變之後打的字不得被當成舊輸入");
    assert!(rejected_of(&h, "stale_epoch").is_empty(), "不得有 stale_epoch 紀錄：{:?}", rejected(&h));
}

#[test]
fn i484_key_after_silent_command_timeout_is_sent() {
    let _serial = serial();
    // 不設救援鍵：失效之後 daemon 不再寫任何位元組（救援鍵的寫出與回報會另外喚醒 hub，遮住這個缺陷）。
    let h = rig_with(&profile().replace("    timeout_recovery_keys: [CTRL_C, CTRL_D]\n", ""));
    let console = h.attach_pty_console("i484");
    h.flush_hub_wakes();
    let epoch_before = input_epoch(&h);
    let _id = start(&h, "sleep 100", 2.0);
    // 命令逾時（板子全程沒有輸出）→ recovery 使世代改變；時鐘只推進到剛好逾時，之後不再推進。
    // 逐秒推進，逾時一出現就停：hub 每 3 s（`HUMAN_PEER_GRACE_S`）掃描一次，多推進會讓掃描期限喚醒 hub 而遮住缺陷。
    for _ in 0..2 {
        if input_epoch(&h) > epoch_before {
            break;
        }
        h.advance(Duration::from_secs(1));
    }
    h.wait_for("世代已改變", |h| input_epoch(h) > epoch_before);
    h.settle("失效之後 hub 已停放");
    console.push_input(b"KEY1.");
    h.settle("按鍵已處理");
    recover_and_run(&h);
    let tx = sent(&h);
    assert_eq!(count_in(&tx, b"KEY1."), 1, "逾時之後打的字恰好送出一次：{tx:?}");
    assert_eq!(stale_warnings(&h), 0, "世代改變之後打的字不得被當成舊輸入");
    assert!(rejected_of(&h, "stale_epoch").is_empty(), "不得有 stale_epoch 紀錄：{:?}", rejected(&h));
}

#[test]
fn i484_key_after_boot_banner_is_sent() {
    let _serial = serial();
    let h = rig();
    let console = h.attach_pty_console("i484");
    board_answers_probe(&h);
    for round in 0..10 {
        let key = format!("KEY{round}.");
        h.inject_rx(BANNER);
        h.settle("banner 已處理、世代已改變");
        console.push_input(key.as_bytes());
        h.settle("按鍵已處理");
        recover_and_run(&h);
        let tx = sent(&h);
        assert_eq!(count_in(&tx, key.as_bytes()), 1, "第 {round} 輪：banner 之後打的字恰好送出一次：{tx:?}");
    }
    assert_eq!(stale_warnings(&h), 0);
    assert!(rejected_of(&h, "stale_epoch").is_empty(), "不得有 stale_epoch 紀錄：{:?}", rejected(&h));
}

/// com0com console：取得 raw ownership 但沒有 human lease，之後掛上的 PTY console 走行編輯器，整行才會成為命令。
fn connect_com0com(h: &ActorRig) {
    h.send_control(ControlEvent::ConsoleConnected {
        client_id: "com0com".into(),
        client_lifetime: 1,
        label: "com0com".into(),
        vtty: "com0com".into(),
        kind: ConsoleTransportKind::Com0com,
        close_gen: 0,
    });
    h.settle("com0com 已連入");
}

#[test]
fn i484_second_console_key_is_sent() {
    let _serial = serial();
    let h = rig();
    connect_com0com(&h);
    let second = h.attach_pty_console("second");
    h.flush_hub_wakes();
    let epoch_before = input_epoch(&h);
    let _id = start(&h, "reboot", 120.0);
    h.wait_for("世代已改變", |h| input_epoch(h) >= epoch_before + 2);
    h.settle("失效之後 hub 已停放");
    second.push_input(b"KEY1.\r");
    h.settle("按鍵已處理");
    recover_and_run(&h);
    let tx = sent(&h);
    assert_eq!(count_in(&tx, b"KEY1."), 1, "第二個 console 的整行恰好送出一次：{}", String::from_utf8_lossy(&tx));
    assert_eq!(stale_warnings(&h), 0, "世代改變之後打的字不得被當成舊輸入");
    assert!(rejected_of(&h, "stale_epoch").is_empty(), "不得有 stale_epoch 紀錄：{:?}", rejected(&h));
}

// ---------------------------------------------------------------------------
// W05～W08：世代改變之前打的字仍然丟棄，但要留下紀錄
// ---------------------------------------------------------------------------

fn tcp_core(cids: &[&str]) -> CoreHarness {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    for cid in cids {
        h.connect_stream_console(cid, ConsoleTransportKind::TcpTelnet);
    }
    h
}

fn lifetime_of(h: &CoreHarness, cid: &str) -> u64 {
    h.core.human_console().consoles.get(cid).map(|c| c.client_lifetime).expect("console 在線")
}

fn metas_in(fx: &[Effect]) -> Vec<PyDict> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::WalMeta { meta, .. } if meta.get("event").and_then(PyValue::as_str) == Some(REJECTED) => Some(meta.clone()),
            _ => None,
        })
        .collect()
}

fn warns_in(fx: &[Effect], needle: &str) -> usize {
    fx.iter().filter(|e| matches!(e, Effect::Warn(m) if m.contains(needle))).count()
}

fn human_sends(h: &CoreHarness) -> Vec<Vec<u8>> {
    h.human_tx().into_iter().map(|(_, _, payload)| payload).collect()
}

#[test]
fn i484_key_read_before_invalidation_is_recorded() {
    let mut h = tcp_core(&["c1"]);
    let lifetime = lifetime_of(&h, "c1");
    let old = h.core.generations().input_epoch;
    h.invalidate(InvalidateReason::BootBanner);
    assert_ne!(old, h.core.generations().input_epoch);
    let first = h.input_with("c1", lifetime, old, b"abc");
    let second = h.input_with("c1", lifetime, old, b"de");
    assert!(human_sends(&h).is_empty(), "舊世代的字不得送出：{:?}", human_sends(&h));
    assert_eq!(warns_in(&first, "reason=stale_epoch"), 1, "第一段有 WARNING");
    assert_eq!(warns_in(&second, "reason=stale_epoch"), 0, "同一世代的 WARNING 限速為一筆");
    let mut metas = metas_in(&first);
    metas.extend(metas_in(&second));
    assert_eq!(metas.len(), 2, "每段各一筆 META：{metas:?}");
    for (meta, bytes) in metas.iter().zip([3, 2]) {
        assert_eq!(meta_str(meta, "reason"), "stale_epoch");
        assert_eq!(meta_str(meta, "client_id"), "c1");
        assert_eq!(meta_int(meta, "bytes"), bytes);
        assert_eq!(meta_int(meta, "items"), 1);
        assert_eq!(meta_int(meta, "input_epoch"), old as i64);
    }
}

/// 命令執行中 console 打的字進暫存，再由 `trigger` 使世代改變：每個有暫存的 client 各一筆，被丟棄的字不得送出。
///
/// 真實 daemon 流程（ActorRig）只有 raw owner 的字會進暫存：第二個 console 走行編輯器，整行成為排隊的命令
/// （逾時時由佇列沖刷處理，不算輸入），沒按 Enter 的半行不算待送輸入（issue 492）。兩個 client 都有暫存的情況由同一個失效
/// 原因在 SessionCore 直接驗證。
fn deferred_keys_dropped(reason: &str, invalidate: InvalidateReason, trigger: impl FnOnce(&ActorRig)) {
    {
        let _serial = serial();
        let h = rig();
        let first = h.attach_pty_console("first");
        let second = h.attach_pty_console("second");
        board_answers_probe(&h);
        let _id = start(&h, "sleep 100", 2.0);
        let tx_before = sent(&h).len();
        first.push_input(b"AAA");
        second.push_input(b"BBB");
        h.settle("按鍵已進暫存");
        trigger(&h);
        h.advance(Duration::from_secs(70));
        let got: Vec<(String, i64, i64)> = rejected_of(&h, reason)
            .iter()
            .map(|m| (meta_str(m, "client_id").to_string(), meta_int(m, "bytes"), meta_int(m, "items")))
            .collect();
        assert_eq!(got, vec![("first".to_string(), 3, 1)], "暫存的字每個 client 一筆，reason={reason}：{:?}", rejected(&h));
        let tx = sent(&h)[tx_before..].to_vec();
        assert_eq!(count_in(&tx, b"AAA"), 0, "被丟棄的字不得送出：{tx:?}");
    }

    let mut h = tcp_core(&["c1", "c2"]);
    h.seed_deferred("c1", b"AAA");
    h.seed_deferred("c2", b"BBB\r");
    let metas = metas_in(&h.invalidate(invalidate));
    let mut got: Vec<(String, i64, i64)> =
        metas.iter().map(|m| (meta_str(m, "client_id").to_string(), meta_int(m, "bytes"), meta_int(m, "items"))).collect();
    got.sort();
    assert_eq!(got, vec![("c1".to_string(), 3, 1), ("c2".to_string(), 4, 1)], "每個 client 各一筆：{metas:?}");
    assert!(metas.iter().all(|m| meta_str(m, "reason") == reason), "reason={reason}：{metas:?}");
    assert!(human_sends(&h).is_empty(), "被丟棄的字不得送出：{:?}", human_sends(&h));
}

#[test]
fn i484_deferred_keys_dropped_by_recovery_are_recorded() {
    deferred_keys_dropped("recovery", InvalidateReason::Recovery, |h| h.advance(Duration::from_secs(3)));
}

#[test]
fn i484_deferred_keys_dropped_by_banner_are_recorded() {
    deferred_keys_dropped("boot_banner", InvalidateReason::BootBanner, |h| {
        h.inject_rx(BANNER);
        h.settle("banner 已處理");
    });
}

#[test]
fn i484_inflight_key_is_recorded_once_by_outcome() {
    // 回報已送出：在途那筆不記拒絕；排隊那筆恰好一筆。
    let mut done = tcp_core(&["c1"]);
    done.input("c1", b"first");
    done.input("c1", b"status\r");
    let mut metas = metas_in(&done.invalidate(InvalidateReason::Recovery));
    metas.extend(metas_in(&done.complete_human_tx(TxOutcome::Completed(5), None)));
    assert_eq!(metas.len(), 1, "已送出的在途輸入不得記拒絕，排隊那筆一筆：{metas:?}");
    assert_eq!(meta_str(&metas[0], "reason"), "recovery");
    assert_eq!(meta_int(&metas[0], "bytes"), 7);
    assert_eq!(meta_int(&metas[0], "items"), 1);
    assert_eq!(human_sends(&done), vec![b"first".to_vec()], "排隊那筆不得送出");

    // 回報沒有送出：在途與排隊各恰好一筆。
    let mut lost = tcp_core(&["c1"]);
    lost.input("c1", b"first");
    lost.input("c1", b"status\r");
    let mut metas = metas_in(&lost.invalidate(InvalidateReason::Recovery));
    metas.extend(metas_in(&lost.complete_human_tx(TxOutcome::NotSubmitted, Some(FenceReject::HumanAdmissionClosed))));
    let mut got: Vec<(i64, i64)> = metas.iter().map(|m| (meta_int(m, "bytes"), meta_int(m, "items"))).collect();
    got.sort();
    assert_eq!(got, vec![(5, 1), (7, 1)], "在途與排隊各一筆：{metas:?}");
    assert!(metas.iter().all(|m| meta_str(m, "reason") == "recovery"));
    assert_eq!(human_sends(&lost), vec![b"first".to_vec()], "沒有送出的不得重送，排隊那筆不得送出");
}

// ---------------------------------------------------------------------------
// W09、W10：守門
// ---------------------------------------------------------------------------

#[test]
fn i484_disconnecting_console_not_recorded_twice() {
    // 待移除的 console：lane 還有已受理輸入時斷線，失效只記一筆。
    let mut pending = tcp_core(&["c1"]);
    pending.input("c1", b"first");
    pending.input("c1", b"status\r");
    pending.disconnect("c1");
    let metas = metas_in(&pending.invalidate(InvalidateReason::Recovery));
    assert_eq!(metas.len(), 1, "待移除的 console 只記一筆：{metas:?}");
    assert_eq!(meta_int(&metas[0], "bytes"), 7);
    assert_eq!(meta_int(&metas[0], "items"), 1);
    assert_eq!(meta_str(&metas[0], "reason"), "recovery");

    // 孤兒輸入：命令執行中打完整行後斷線，失效只記一筆（孤兒路徑）。
    let mut orphan = tcp_core(&["c1"]);
    let (_adm, _) = orphan.fg_begin(true);
    orphan.seed_deferred("c1", b"echo A\r");
    orphan.disconnect("c1");
    let metas = metas_in(&orphan.invalidate(InvalidateReason::Recovery));
    assert_eq!(metas.len(), 1, "孤兒輸入只記一筆：{metas:?}");
    assert_eq!(meta_int(&metas[0], "bytes"), 7);
    assert_eq!(meta_str(&metas[0], "reason"), "recovery");
    assert!(human_sends(&orphan).is_empty());
}

#[test]
fn i484_no_pending_input_no_record() {
    let mut h = tcp_core(&["c1", "c2"]);
    for reason in [InvalidateReason::Recovery, InvalidateReason::BootBanner, InvalidateReason::RebootCommand] {
        let metas = metas_in(&h.invalidate(reason));
        assert!(metas.is_empty(), "沒有待送輸入不得寫 META：{metas:?}");
    }
    // 已送完的輸入也不算待送。
    h.input("c1", b"x");
    h.complete_human_tx(TxOutcome::Completed(1), None);
    let metas = metas_in(&h.invalidate(InvalidateReason::Recovery));
    assert!(metas.is_empty(), "已送出的輸入不得寫 META：{metas:?}");
}
