//! issue 468（BC-55）：板子重開時還有前景命令在途，READY 再確認不必等命令逾時。
//!
//! 規則：
//! - R1 已證實重開：前景命令送出之後，同一條連線先看到開機 banner，之後看到 `login_regex` 或 `boot_done_regex`。
//! - R2 時機：READY 再確認原本就要送出探測（quiet 已結束、RX 靜默滿 3 s、沒有人在用 console……），只被這筆已證實重開的
//!   前景命令擋住時，中止該命令的等待。中止不送任何位元組，也不動重探排程；命令結束後立刻照原本的條件送探測。
//! - R3 結果：一般命令為 `COMMAND_ABORTED_IN_FLIGHT`（已收到的輸出照逾時的方式留在 capture）；明示 reboot 的命令為
//!   原本逾時的同一個結果（`EXPECT_REBOOT`，轉 RECOVERING）。
//!
//! 情況表：
//!
//! | 情況 | 期望 |
//! |---|---|
//! | C1 line 命令在途，banner → boot_done → RX 靜默 3 s | 命令中止，接著送探測並確認 READY；原期限過後沒有救援鍵 |
//! | C2 同 C1，`completion_regex` 命令 | 同 C1 |
//! | C3 同 C1，`background` 命令 | 同 C1，capture 帶錯誤碼結束 |
//! | C4 `expect_reboot` 的串接命令在途 | 立刻以 `EXPECT_REBOOT` 結束並恢復 READY |
//! | C5 banner 之後出現的是 `login:` | 同 C1 |
//! | C6 命令正常執行，沒有重開（只有關機類訊息、沒有 banner） | 不中止、不送任何位元組 |
//! | C7 命令輸出含 banner 字樣，之後長時間安靜再完成 | 不中止，照常完成 |
//! | C8 命令輸出是整份開機紀錄（banner 與 boot_done 都有），3 s 內回到 prompt | 不中止，照常完成 |
//! | C9 只看到 boot_done，沒有 banner | 不中止 |
//! | C10 C1 時佇列裡還有命令 | 排隊的命令得到 `AUTOBOOT_QUIET`，不送出 |
//! | C11 第二次 banner 之後還沒看到 boot_done | 不中止（要重新取得證據） |
//! | C12 boot_done 文字被切成兩塊 RX，後面還接著 log | 同 C1 |
//! | C13 命令在途時 console 有人打過字（實機量到延遲的情境） | 同 C1；那些按鍵不送出 |
//!
//! 不變（沒有新規則）：沒有 `login_regex`／`boot_done_regex` 命中的板子、interactive、檔案傳輸、self-test、recover、
//! passthrough。
//!
//! 一律使用 `ActorRig::new_with_controlled_clock`，FakeClock 只由測試推進；只等明確事件，實時上限只當安全網。

#![cfg(feature = "test-fakes")]

mod support;

use std::time::Duration;

use support::*;
use sw_core::session_core::SessionRequest;
use sw_proto::pyjson::{PyDict, PyValue};
use sw_proto::pyre::SharedRegex;

const PROFILE: &str = "profiles:\n  r:\n    platform: prpl\n    prompt_regex: '(?m)^root@prplOS:.*# '\n    login_regex: '(?mi)^\\S* login:\\s*$'\n    boot_done_regex: 'Please press Enter to activate this console'\n    timeout_s: 2.0\n    timeout_recovery_keys: [CTRL_C]\ntargets:\n  - {com: COM0, profile: r, act_no: 1, alias: r+1, device_by_id: /s/by-id/usb-A}\n";
const PROMPT: &[u8] = b"root@prplOS:~# ";
const BANNER: &[u8] = b"\r\nU-Boot 2024.04 (Oct 01 2024)\r\n";
const BOOT_DONE: &[u8] = b"\r\nPlease press Enter to activate this console\r\n";
/// 命令自己的期限；比 RX 靜默 3 s 長得多，才分得出是中止還是逾時。
const COMMAND_TIMEOUT_S: u64 = 120;

fn rig() -> ActorRig {
    let h = ActorRig::new_with_controlled_clock(PROFILE).ready_with_prompt(PROMPT);
    // FakeClock 從 0 起算，而時刻 0 的 RX 視為「沒收過」；先離開 0，RX 靜默才從注入的時刻起算。
    h.advance(Duration::from_secs(1));
    h
}

/// 送出命令並等到它已寫到 UART、正在等結果；之後 `\n` 由重開後的 shell 應答。
fn start(h: &ActorRig, command: &str, f: impl FnOnce(&mut sw_core::arbiter::SubmitReq)) -> String {
    let id = h.submit_with(command, |req| {
        req.timeout_s = COMMAND_TIMEOUT_S as f64;
        f(req);
    });
    let mut line = command.as_bytes().to_vec();
    line.push(b'\n');
    h.wait_for("命令已寫出", |h| h.wal_tx_payloads().contains(&line));
    h.settle("命令等待結果");
    let _ = h.dev.take_tx();
    h.dev.on_tx_reply(b"\n", PROMPT);
    id
}

fn status(h: &ActorRig, id: &str) -> PyValue {
    h.command_get(id)["status"].clone()
}

fn tx_since(h: &ActorRig, count: usize) -> Vec<Vec<u8>> {
    h.wal_tx_payloads().into_iter().skip(count).collect()
}

fn assert_aborted(h: &ActorRig, id: &str) -> PyDict {
    let record = h.wait_done(id);
    assert_eq!(record["status"], PyValue::from("error"), "{record:?}");
    assert_eq!(
        record["error_code"],
        PyValue::from("COMMAND_ABORTED_IN_FLIGHT"),
        "{record:?}"
    );
    assert_eq!(record["partial"], PyValue::Bool(true), "{record:?}");
    record
}

fn assert_ready_confirmed(h: &ActorRig) {
    h.wait_for("READY 已重新確認", |h| {
        let session = h.get_state();
        session["state"].as_str() == Some("READY")
            && session["ready_reconfirm_pending"] == PyValue::Bool(false)
    });
}

/// 推過命令原本的期限之後，救援鍵（Ctrl-C）仍不得出現。
fn assert_no_rescue_key_after_deadline(h: &ActorRig, tx_before: usize) {
    h.advance(Duration::from_secs(COMMAND_TIMEOUT_S + 10));
    let sent = tx_since(h, tx_before);
    assert!(!sent.iter().any(|tx| tx == b"\x03"), "不得送救援鍵：{sent:?}");
}

/// C1～C3、C5 共用：重開證據齊全且 RX 靜默 3 s 後，命令中止、立刻送探測並確認 READY。
fn reboot_ends_command(f: impl FnOnce(&mut sw_core::arbiter::SubmitReq), boot_end: &[u8]) -> (ActorRig, String) {
    let h = rig();
    let id = start(&h, "tail -f /tmp/x", f);
    let tx_before = h.wal_tx_payloads().len();
    h.inject_rx(b"working\r\n");
    h.inject_rx(BANNER);
    h.advance(Duration::from_secs(5));
    assert_eq!(status(&h, &id), PyValue::from("running"), "只有 banner 不中止");
    h.inject_rx(boot_end);
    h.advance(Duration::from_secs(2));
    assert_eq!(status(&h, &id), PyValue::from("running"), "RX 未靜默滿 3 s");
    assert!(tx_since(&h, tx_before).is_empty(), "中止之前不送任何位元組");

    h.advance(Duration::from_secs(2));
    assert_aborted(&h, &id);
    h.wait_for("中止後立刻送探測", |h| {
        tx_since(h, tx_before).first().is_some_and(|tx| tx == b"\n")
    });
    assert_ready_confirmed(&h);
    assert_no_rescue_key_after_deadline(&h, tx_before);
    (h, id)
}

fn result_tail(h: &ActorRig, id: &str) -> PyDict {
    h.request(SessionRequest::ResultTail {
        cmd_id: id.into(),
        from_chunk: 0,
        limit: 50,
    })
}

#[test]
fn c1_line_command_is_aborted_when_reboot_is_proven() {
    let (h, id) = reboot_ends_command(|_| {}, BOOT_DONE);
    let tail = result_tail(&h, &id);
    let text = format!("{tail:?}");
    assert!(text.contains("working"), "已收到的輸出可由 result_tail 讀取：{text}");
}

#[test]
fn c2_completion_regex_command_is_aborted_when_reboot_is_proven() {
    reboot_ends_command(
        |req| req.completion_regex = Some(SharedRegex::from("ALL-DONE")),
        BOOT_DONE,
    );
}

#[test]
fn c3_background_command_is_aborted_when_reboot_is_proven() {
    let (h, id) = reboot_ends_command(|req| req.mode = "background".into(), BOOT_DONE);
    let tail = result_tail(&h, &id);
    assert_eq!(
        tail["error_code"],
        PyValue::from("COMMAND_ABORTED_IN_FLIGHT"),
        "{tail:?}"
    );
}

#[test]
fn c4_expect_reboot_command_recovers_without_waiting_for_its_timeout() {
    let h = rig();
    let id = start(&h, "make_x && reboot", |req| req.expect_reboot = true);
    let tx_before = h.wal_tx_payloads().len();
    h.inject_rx(BANNER);
    h.advance(Duration::from_secs(5));
    assert_eq!(status(&h, &id), PyValue::from("running"));
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(4));
    let record = h.wait_done(&id);
    assert_eq!(record["status"], PyValue::from("done"), "{record:?}");
    assert_eq!(record["recovery_action"], PyValue::from("EXPECT_REBOOT"), "{record:?}");
    assert_ready_confirmed(&h);
    assert_no_rescue_key_after_deadline(&h, tx_before);
}

#[test]
fn c5_login_prompt_after_banner_proves_reboot() {
    let h = rig();
    let id = start(&h, "tail -f /tmp/x", |_| {});
    let tx_before = h.wal_tx_payloads().len();
    h.inject_rx(BANNER);
    h.inject_rx(b"\r\nprplOS login: ");
    h.advance(Duration::from_secs(4));
    assert_aborted(&h, &id);
    h.wait_for("中止後立刻送探測", |h| {
        tx_since(h, tx_before).first().is_some_and(|tx| tx == b"\n")
    });
}

#[test]
fn c6_running_command_without_banner_is_left_alone() {
    let h = rig();
    let id = start(&h, "(sleep 90; reboot) & wait", |_| {});
    let tx_before = h.wal_tx_payloads().len();
    h.inject_rx(b"The system is going down NOW!\r\nreboot: Restarting system\r\n");
    h.advance(Duration::from_secs(20));
    assert_eq!(status(&h, &id), PyValue::from("running"));
    assert!(tx_since(&h, tx_before).is_empty(), "命令執行中不得送任何位元組");
}

#[test]
fn c7_command_output_with_banner_text_still_completes() {
    let h = rig();
    let id = start(&h, "strings /dev/mtd0; sleep 20", |_| {});
    let tx_before = h.wal_tx_payloads().len();
    h.inject_rx(b"strings /dev/mtd0; sleep 20\r\nU-Boot 2024.04\r\n");
    h.advance(Duration::from_secs(20));
    assert_eq!(status(&h, &id), PyValue::from("running"), "只有 banner 字樣不中止");
    assert!(tx_since(&h, tx_before).is_empty(), "命令執行中不得送任何位元組");
    h.inject_rx(PROMPT);
    h.advance(Duration::from_secs(1));
    let record = h.wait_done(&id);
    assert_eq!(record["status"], PyValue::from("done"), "{record:?}");
    assert_eq!(record["stdout"], PyValue::from("U-Boot 2024.04"), "{record:?}");
}

#[test]
fn c8_printing_a_boot_log_still_completes() {
    let h = rig();
    let id = start(&h, "cat boot.log", |_| {});
    h.inject_rx(b"cat boot.log\r\nU-Boot 2024.04\r\n");
    h.inject_rx(b"Please press Enter to activate this console\r\n");
    h.advance(Duration::from_secs(2));
    h.inject_rx(b"end of log\r\n");
    h.inject_rx(PROMPT);
    h.advance(Duration::from_secs(1));
    let record = h.wait_done(&id);
    assert_eq!(record["status"], PyValue::from("done"), "{record:?}");
    assert_eq!(
        record["stdout"],
        PyValue::from("U-Boot 2024.04\nPlease press Enter to activate this console\nend of log"),
        "{record:?}"
    );
}

#[test]
fn c9_boot_done_text_without_banner_is_not_evidence() {
    let h = rig();
    let id = start(&h, "grep Please /etc/inittab; sleep 90", |_| {});
    let tx_before = h.wal_tx_payloads().len();
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(20));
    assert_eq!(status(&h, &id), PyValue::from("running"));
    assert!(tx_since(&h, tx_before).is_empty(), "命令執行中不得送任何位元組");
}

#[test]
fn c10_queued_command_is_refused_not_sent() {
    let h = rig();
    let id = start(&h, "tail -f /tmp/x", |_| {});
    let queued = h.submit_ok("echo queued");
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(4));
    assert_aborted(&h, &id);
    let record = h.wait_done(&queued);
    assert_eq!(record["error_code"], PyValue::from("AUTOBOOT_QUIET"), "{record:?}");
    assert!(
        !h.wal_tx_payloads().iter().any(|tx| tx == b"echo queued\n"),
        "排隊的命令不得送到剛開機的主控台"
    );
    assert_ready_confirmed(&h);
}

#[test]
fn c11_a_new_banner_needs_new_boot_done() {
    let h = rig();
    let id = start(&h, "tail -f /tmp/x", |_| {});
    let tx_before = h.wal_tx_payloads().len();
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.inject_rx(BANNER);
    h.advance(Duration::from_secs(20));
    assert_eq!(status(&h, &id), PyValue::from("running"), "又重開一次，還沒開完");
    assert!(tx_since(&h, tx_before).is_empty());
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(4));
    assert_aborted(&h, &id);
}

#[test]
fn c12_boot_done_split_across_reads_is_recognized() {
    let h = rig();
    let id = start(&h, "tail -f /tmp/x", |_| {});
    h.inject_rx(BANNER);
    h.inject_rx(b"\r\nPlease press En");
    h.inject_rx(b"ter to activate this console\r\n[   30.1] br-lan: port 1 entered forwarding state\r\n");
    h.advance(Duration::from_secs(4));
    assert_aborted(&h, &id);
    assert_ready_confirmed(&h);
}

#[test]
fn c13_keys_typed_during_the_command_are_dropped_and_recovery_is_immediate() {
    let h = ActorRig::new_with_hub_controlled_clock(PROFILE).ready_with_prompt(PROMPT);
    h.advance(Duration::from_secs(1));
    let console = h.attach_pty_console("i468");
    let id = start(&h, "tail -f /tmp/x", |_| {});
    let tx_before = h.wal_tx_payloads().len();
    console.push_input(b"echo STALE\r");
    h.settle("按鍵已進暫存");
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(4));
    assert_aborted(&h, &id);
    assert_ready_confirmed(&h);
    assert_no_rescue_key_after_deadline(&h, tx_before);
    let sent = tx_since(&h, tx_before);
    assert_eq!(sent.first().map(Vec::as_slice), Some(&b"\n"[..]), "中止後第一筆是探測：{sent:?}");
    assert!(
        !sent.iter().any(|tx| tx.windows(5).any(|w| w == b"STALE")),
        "重開前的按鍵不得送到新的 shell：{sent:?}"
    );
}
