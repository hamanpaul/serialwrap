//! issue 468（BC-55）：板子重開時還有前景命令在途，READY 再確認不必等命令逾時。
//!
//! 誤中止會把 Enter 混進還活著的命令，漏中止只是回到原本的逾時，所以有疑問一律照舊。
//!
//! 規則：
//! - R1 適用範圍：agent 的 `line`／`background` 命令，以及明示或猜中的 reboot 命令。指定 `completion_regex` 的命令由
//!   呼叫端決定何時算完成，不適用。
//! - R2 已證實重開：banner 在這筆命令送出之後才收到，而且目前的 RX 視窗顯示板子開完機——停在還沒換行的登入提示，或
//!   由後往前先遇到 `boot_done` 那一行，而不是提示符或另一個 banner。要中止的當下才判，逐行判斷，不看 RX 怎麼切塊。
//! - R3 時機：READY 再確認原本就要送出探測（quiet 已結束、RX 靜默滿 3 s……），只被這筆命令擋住。
//! - R4 先後：中止與逾時救援都由 session actor 決定，先到先贏。已中止就不發救援鍵；救援已開始就不再中止。
//! - R5 結果：一般命令為 `COMMAND_ABORTED_IN_FLIGHT`，WAL META 帶 `reason: reboot`，capture 立即結束；reboot 命令為原本
//!   「沒等到 prompt」的結果（`EXPECT_REBOOT`）。已取消的命令維持 `canceled`，不寫 META。
//! - R6 之後：立刻送探測。命令執行期間人打的字原本就暫存著，等探測結束才送出；先送字的話，探測的 Enter 會執行打到一半的
//!   一行。命令回報結束前剛好又收到 RX 時，探測不會立刻送；暫存的字照常送出，並算作剛打過字，沿用既有的 60 s 規則。
//!
//! 情況表：
//!
//! | 情況 | 期望 |
//! |---|---|
//! | A1 line：banner → boot_done → RX 靜默 3 s | 中止並立刻確認 READY；原期限過後沒有救援鍵；META 恰一筆 |
//! | A2 停在登入提示 | 同 A1 |
//! | A3 background | 同 A1；capture 已結束，不含之後探測的輸出 |
//! | A4 expect_reboot 的串接命令 | 以 `EXPECT_REBOOT` 結束並恢復 READY |
//! | A5 佇列裡還有命令（agent、RPC 的真人命令、第二個 console 的互動命令） | 同命令逾時：`FLUSHED_BY_RECOVERY`，不送出 |
//! | A6 同一份輸出切成 1／7／64 bytes 或整塊收到 | 結果都同 A1 |
//! | A7 boot_done 之後又印了很多 log | 同 A1 |
//! | A8 banner 與 boot_done 之間超過 RX 視窗（banner 已被裁掉） | 同 A1 |
//! | A9 靜默滿 3 s 之前後沒有任何事件 | actor 由自己的期限喚醒，準時中止 |
//! | A10 排隊的命令先前因別人打字而等待過 | 沖刷時 META 記 `recovered`，同救援成功 |
//! | K1 沒有 banner（關機訊息，或只有 boot_done 文字） | 照舊 |
//! | K2 只有 banner | 照舊，之後照常完成 |
//! | K3 banner 之後是含 `login:` 的一般 log，且剛好切在 `login:` 之後 | 照舊 |
//! | K4 `login_regex: '$^'`（永不命中的寫法） | 照舊 |
//! | K5 整份開機紀錄印完，提示符已回來（前後可能黏著別的輸出） | 照舊 |
//! | K6 第二次 banner 之後還沒看到 boot_done | 照舊，看到之後才中止 |
//! | K7 指定 `completion_regex` | 照舊，之後照常完成 |
//! | K8 banner 與 boot_done 在命令送出前就收到，只是晚處理 | 照舊 |
//! | K9 印出開機紀錄後 3 s 內回到 prompt | 照常完成 |
//! | K10 可信 human 的命令 | 照舊 |
//! | O1 已中止，命令端才發現期限也到了（不論原本會走哪個逾時出口） | 結果是中止，不送救援鍵，capture 已結束 |
//! | O2 救援先開始，之後才滿足中止條件 | 照原本的救援流程，只結算一次 |
//! | O3 先 cancel，之後板子重開 | 維持 `canceled`，不寫 META，照常確認 READY |
//! | O4 已中止但命令端遲遲沒有回報 | 回報之前不送探測（J25 保底見 `deadlines/core.rs`） |
//! | H1 重開前打的字 | 丟棄；同 A1 |
//! | H2 boot_done 之後打了半行；期間有沒有別的 console 連上或離開；打字的 console 有沒有 human lease | 命令照常中止；先探測，確認 READY 之後才送出那半行，此後不再送 Enter |
//! | H3 命令送出前 1 s 才打過字；那個 console 有沒有 human lease | 同 A1：那是重開前的 shell |
//! | H4 停在登入提示時打了帳號 | 命令照常中止，探測結束後送出一次，之後不再送 Enter |
//! | H5 同 H2，但中止之後、命令回報結束之前又收到 RX | 半行先送出，60 s 內不送 Enter |
//! | H6 中止並確認 READY 之後，下一筆普通命令期間打了半行 | 照舊：那筆命令結束就送出 |
//!
//! 一律使用 FakeClock，只由測試推進；只等明確事件，實時上限只當安全網。

#![cfg(feature = "test-fakes")]

mod support;

use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::bounded;
use support::*;
use sw_core::human_console::ConsoleTransportKind;
use sw_core::mailbox::{ControlEvent, DataEvent};
use sw_core::quiet_gate::boot_finished;
use sw_core::session_core::SessionRequest;
use sw_core::template_patterns::TemplatePatterns;
use sw_proto::pyjson::{PyDict, PyValue};
use sw_proto::pyre::SharedRegex;

const PROMPT: &[u8] = b"root@prplOS:~# ";
const PRPL_PROMPT: &str = "(?m)^root@prplOS:.*# ";
const BANNER: &[u8] = b"\r\nU-Boot 2024.04 (Oct 01 2024)\r\n";
const BOOT_DONE: &[u8] = b"\r\nPlease press Enter to activate this console\r\n";
/// 命令自己的期限；比 RX 靜默 3 s 長得多，才分得出是中止還是逾時。
const COMMAND_TIMEOUT_S: u64 = 120;

fn profile(prompt_regex: &str, login_regex: &str) -> String {
    format!("profiles:\n  r:\n    platform: prpl\n    prompt_regex: '{prompt_regex}'\n    login_regex: '{login_regex}'\n    boot_done_regex: 'Please press Enter to activate this console'\n    timeout_s: 2.0\n    timeout_recovery_keys: [CTRL_C, CTRL_D]\ntargets:\n  - {{com: COM0, profile: r, act_no: 1, alias: r+1, device_by_id: /s/by-id/usb-A}}\n")
}

fn rig_with(prompt_regex: &str, login_regex: &str) -> ActorRig {
    let h = ActorRig::new_with_hub_controlled_clock(&profile(prompt_regex, login_regex))
        .ready_with_prompt(PROMPT);
    // FakeClock 從 0 起算，而時刻 0 的 RX 視為「沒收過」；先離開 0，RX 靜默才從注入的時刻起算。
    h.advance(Duration::from_secs(1));
    h
}

fn rig() -> ActorRig {
    rig_with(PRPL_PROMPT, r"(?mi)^\S* login:\s*$")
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

fn detach(h: &ActorRig, client_id: &str) {
    let _ = h.request(SessionRequest::ConsoleDetach { client_id: client_id.into() });
    h.settle("console 已離開");
}

fn tx_count(h: &ActorRig) -> usize {
    h.wal_tx_payloads().len()
}

fn tx_since(h: &ActorRig, count: usize) -> Vec<Vec<u8>> {
    h.wal_tx_payloads().into_iter().skip(count).collect()
}

fn abort_metas(h: &ActorRig) -> Vec<PyDict> {
    h.wal_meta_events()
        .into_iter()
        .filter(|meta| meta["event"].as_str() == Some("command_aborted_in_flight"))
        .collect()
}

/// 命令仍在執行，而且 daemon 沒有送出任何位元組。
fn assert_left_alone(h: &ActorRig, id: &str, tx_before: usize, why: &str) {
    let record = h.command_get(id);
    assert_eq!(record["status"], PyValue::from("running"), "{why}：{record:?}");
    let sent = tx_since(h, tx_before);
    assert!(sent.is_empty(), "{why}：命令執行中不得送任何位元組：{sent:?}");
}

fn assert_aborted(h: &ActorRig, id: &str) {
    let record = h.wait_done(id);
    assert_eq!(record["status"], PyValue::from("error"), "{record:?}");
    assert_eq!(
        record["error_code"],
        PyValue::from("COMMAND_ABORTED_IN_FLIGHT"),
        "{record:?}"
    );
    assert_eq!(record["partial"], PyValue::Bool(true), "{record:?}");
}

fn assert_ready_confirmed(h: &ActorRig) {
    h.wait_for("READY 已重新確認", |h| {
        let session = h.get_state();
        session["state"].as_str() == Some("READY")
            && session["ready_reconfirm_pending"] == PyValue::Bool(false)
    });
}

/// 中止後第一筆 TX 就是探測；推過命令原本的期限之後，救援鍵仍不得出現。
fn assert_probed_without_rescue(h: &ActorRig, tx_before: usize) {
    h.wait_for("中止後立刻送探測", |h| !tx_since(h, tx_before).is_empty());
    assert_eq!(tx_since(h, tx_before)[0], b"\n", "中止後第一筆是探測");
    assert_ready_confirmed(h);
    h.advance(Duration::from_secs(COMMAND_TIMEOUT_S + 10));
    let sent = tx_since(h, tx_before);
    assert!(
        !sent.iter().any(|tx| tx == b"\x03" || tx == b"\x04"),
        "不得送救援鍵：{sent:?}"
    );
}

/// 實際寫出的 META 只用契約 schema 有宣告的欄位（`additionalProperties: false`）。
fn assert_matches_schema(meta: &PyDict) {
    let schema = include_str!("../../../contracts/wal_meta_events.schema.json");
    let schema = sw_proto::pyjson::loads(schema).expect("schema 為合法 JSON");
    let PyValue::List(branches) = &schema["oneOf"] else {
        panic!("oneOf 應為陣列");
    };
    let branch = branches
        .iter()
        .find(|branch| branch["title"] == meta["event"])
        .expect("schema 有這個事件");
    let PyValue::Dict(declared) = &branch["properties"] else {
        panic!("properties 應為 object");
    };
    for key in meta.0.keys() {
        assert!(declared.get(key).is_some(), "schema 沒有宣告 `{key}`：{meta:?}");
    }
}

/// A1～A3 共用：重開證據齊全且 RX 靜默 3 s 後中止，立刻送探測並確認 READY。
fn reboot_ends_command(
    f: impl FnOnce(&mut sw_core::arbiter::SubmitReq),
    boot_end: &[u8],
) -> (ActorRig, String) {
    let h = rig();
    let id = start(&h, "tail -f /tmp/x", f);
    let tx_before = tx_count(&h);
    h.inject_rx(b"working\r\n");
    h.inject_rx(BANNER);
    h.advance(Duration::from_secs(5));
    assert_left_alone(&h, &id, tx_before, "只有 banner");
    h.inject_rx(boot_end);
    h.advance(Duration::from_secs(2));
    assert_left_alone(&h, &id, tx_before, "RX 未靜默滿 3 s");

    h.advance(Duration::from_secs(2));
    assert_aborted(&h, &id);
    assert_probed_without_rescue(&h, tx_before);
    let metas = abort_metas(&h);
    assert_eq!(metas.len(), 1, "{metas:?}");
    assert_eq!(metas[0]["reason"], PyValue::from("reboot"));
    assert_eq!(metas[0]["tx_outcome"], PyValue::from("complete"));
    assert_matches_schema(&metas[0]);
    (h, id)
}

/// 依序注入各塊 RX，靜默 4 s 後必須中止。
fn assert_aborts_after<'a>(chunks: impl IntoIterator<Item = &'a [u8]>, why: &str) {
    let h = rig();
    let id = start(&h, "tail -f /tmp/x", |_| {});
    for chunk in chunks {
        h.inject_rx(chunk);
    }
    h.advance(Duration::from_secs(4));
    let record = h.command_get(&id);
    assert_eq!(
        record["error_code"],
        PyValue::from("COMMAND_ABORTED_IN_FLIGHT"),
        "{why}：{record:?}"
    );
}

fn result_tail(h: &ActorRig, id: &str) -> PyDict {
    h.request(SessionRequest::ResultTail {
        cmd_id: id.into(),
        from_chunk: 0,
        limit: 50,
    })
}

#[test]
fn a1_line_command_is_aborted_when_reboot_is_proven() {
    let (h, id) = reboot_ends_command(|_| {}, BOOT_DONE);
    let text = format!("{:?}", result_tail(&h, &id));
    assert!(text.contains("working"), "已收到的輸出可由 result_tail 讀取：{text}");
}

#[test]
fn a2_waiting_at_a_login_prompt_proves_reboot() {
    reboot_ends_command(|_| {}, b"\r\nprplOS login: ");
}

#[test]
fn a3_background_capture_ends_before_the_probe() {
    let (h, id) = reboot_ends_command(|req| req.mode = "background".into(), BOOT_DONE);
    let tail = result_tail(&h, &id);
    assert_eq!(
        tail["error_code"],
        PyValue::from("COMMAND_ABORTED_IN_FLIGHT"),
        "{tail:?}"
    );
    let text = format!("{tail:?}");
    assert!(text.contains("working"), "{text}");
    assert!(!text.contains("root@prplOS"), "不得混進之後探測的輸出：{text}");
}

#[test]
fn a4_expect_reboot_command_recovers_without_waiting_for_its_timeout() {
    let h = rig();
    let id = start(&h, "make_x && reboot", |req| req.expect_reboot = true);
    let tx_before = tx_count(&h);
    h.inject_rx(BANNER);
    h.advance(Duration::from_secs(5));
    assert_left_alone(&h, &id, tx_before, "只有 banner");
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(4));
    let record = h.wait_done(&id);
    assert_eq!(record["status"], PyValue::from("done"), "{record:?}");
    assert_eq!(record["recovery_action"], PyValue::from("EXPECT_REBOOT"), "{record:?}");
    assert_ready_confirmed(&h);
}

#[test]
fn a5_queued_commands_are_flushed_not_sent() {
    for (command, source) in [("echo agent", "agent"), ("echo human", "human:cli"), ("echo human", "cli")] {
        let h = rig();
        let id = start(&h, "tail -f /tmp/x", |_| {});
        let queued = h.submit_with(command, |req| {
            req.source = source.into();
            req.trusted_human = source != "agent";
        });
        assert_queued_line_is_flushed(&h, &id, command, source);
        let record = h.wait_done(&queued);
        assert_eq!(record["error_code"], PyValue::from("FLUSHED_BY_RECOVERY"), "{record:?}");
    }
    let h = rig();
    let _first = h.attach_pty_console("i468");
    let second = h.attach_pty_console("second");
    let id = start(&h, "tail -f /tmp/x", |_| {});
    second.push_input(b"vi /tmp/a\r");
    h.settle("第二個 console 的互動命令已排隊");
    assert_queued_line_is_flushed(&h, &id, "vi /tmp/a", "第二個 console");
}

fn assert_queued_line_is_flushed(h: &ActorRig, id: &str, command: &str, case: &str) {
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(4));
    assert_aborted(h, id);
    assert_ready_confirmed(h);
    h.advance(Duration::from_secs(10));
    let line = [command.as_bytes(), b"\n"].concat();
    let sent = h.wal_tx_payloads();
    assert!(!sent.contains(&line), "{case}：不得送到剛開機的主控台：{sent:?}");
}

#[test]
fn a6_result_does_not_depend_on_how_rx_is_split() {
    let after_banner = [BOOT_DONE, b"[   30.1] br-lan: port 1 entered forwarding state\r\n"].concat();
    for size in [1, 7, 64, after_banner.len()] {
        assert_aborts_after(
            BANNER.chunks(size).chain(after_banner.chunks(size)),
            &format!("每塊 {size} bytes"),
        );
    }
}

#[test]
fn a7_logs_after_boot_done_do_not_hide_it() {
    let log = b"[   31.000000] br-lan: port 1(eth0) entered forwarding state\r\n".repeat(40);
    assert_aborts_after([BANNER, BOOT_DONE, &log], "boot_done 之後 2.5 KB 的 log");
}

#[test]
fn a8_boot_log_longer_than_the_rx_window() {
    let log = b"[    1.000000] probing device and printing a fairly long line here\r\n".repeat(64);
    assert!(log.len() * 40 > sw_core::resources::RX_WINDOW_MAX_CHARS);
    let chunks = std::iter::once(BANNER)
        .chain(std::iter::repeat_n(&log[..], 40))
        .chain(std::iter::once(BOOT_DONE));
    assert_aborts_after(chunks, "banner 已被擠出 RX 視窗");
}

#[test]
fn a9_the_abort_has_its_own_deadline() {
    let h = rig();
    let id = start(&h, "tail -f /tmp/x", |_| {});
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    // 只推時鐘、不送 Tick；也沒有 console 會順便喚醒 actor。
    h.clock.advance(Duration::from_millis(2999));
    h.settle("期限之前");
    assert_eq!(h.command_get(&id)["status"].as_str(), Some("running"));
    h.clock.advance(Duration::from_millis(2));
    h.settle("中止期限");
    assert_aborted(&h, &id);
}

#[test]
fn a10_flushed_command_that_had_waited_is_recorded_as_recovered() {
    let h = rig();
    let console = h.attach_pty_console("i468");
    console.push_input(b"ls\r");
    h.settle("人的命令在途");
    let id = h.submit_ok("tail -f /tmp/x");
    let queued = h.submit_ok("echo queued");
    h.inject_rx(b"ls\r\nout\r\n");
    h.inject_rx(PROMPT);
    h.advance(Duration::from_secs(1));
    h.wait_for("命令已寫出", |h| h.wal_tx_payloads().contains(&b"tail -f /tmp/x\n".to_vec()));
    h.settle("命令等待結果");
    let _ = h.dev.take_tx();
    h.dev.on_tx_reply(b"\n", PROMPT);
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(4));
    assert_aborted(&h, &id);
    h.wait_done(&queued);
    let outcomes: Vec<_> = h
        .wal_meta_events()
        .into_iter()
        .filter(|meta| {
            meta["event"].as_str() == Some("command_human_arbitration")
                && meta["cmd_id"].as_str() == Some(&queued)
        })
        .map(|meta| meta["outcome"].clone())
        .collect();
    assert_eq!(outcomes, [PyValue::from("recovered")]);
}

#[test]
fn k1_without_a_banner_nothing_changes() {
    for (rx, why) in [
        (&b"The system is going down NOW!\r\nreboot: Restarting system\r\n"[..], "只有關機訊息"),
        (BOOT_DONE, "只有 boot_done 文字"),
    ] {
        let h = rig();
        let id = start(&h, "(sleep 90; reboot) & wait", |_| {});
        let tx_before = tx_count(&h);
        h.inject_rx(rx);
        h.advance(Duration::from_secs(20));
        assert_left_alone(&h, &id, tx_before, why);
    }
}

#[test]
fn k2_banner_text_alone_is_not_a_reboot() {
    let h = rig();
    let id = start(&h, "strings /dev/mtd0; sleep 20", |_| {});
    let tx_before = tx_count(&h);
    h.inject_rx(b"strings /dev/mtd0; sleep 20\r\nU-Boot 2024.04\r\n");
    h.advance(Duration::from_secs(20));
    assert_left_alone(&h, &id, tx_before, "只有 banner 字樣");
    h.inject_rx(PROMPT);
    h.advance(Duration::from_secs(1));
    let record = h.wait_done(&id);
    assert_eq!(record["status"], PyValue::from("done"), "{record:?}");
    assert_eq!(record["stdout"], PyValue::from("U-Boot 2024.04"), "{record:?}");
}

#[test]
fn k3_log_line_cut_after_login_is_not_a_login_prompt() {
    // 出貨 op3、brcm、prpl template 的 login_regex；RX 剛好切在 `login:` 之後。
    for (login_regex, first, rest) in [
        (r"(?mi)^.*login:\s*$", &b"Jan 01 armbian login[612]: pam_unix(login:"[..], &b"session): session opened\r\n"[..]),
        (r"(?mi)login:\s*$", b"Last login: ", b"Fri Jan  1 10:00:00 2027\r\n"),
        (r"(?mi)^login:\s*$", b"login: ", b"root on ttyS0 authenticated\r\n"),
    ] {
        let h = rig_with(PRPL_PROMPT, login_regex);
        let id = start(&h, "dmesg; sleep 90", |_| {});
        let tx_before = tx_count(&h);
        h.inject_rx(b"dmesg; sleep 90\r\n[    0.000000] U-Boot 2024.04\r\n");
        h.inject_rx(first);
        h.inject_rx(rest);
        h.advance(Duration::from_secs(20));
        assert_left_alone(&h, &id, tx_before, login_regex);
    }
    // 視窗尾段剛好從行中的 `login:` 開始，也不得被當成行首。
    let h = rig_with(PRPL_PROMPT, r"(?mi)^login:\s*$");
    let id = start(&h, "dmesg; sleep 90", |_| {});
    let tx_before = tx_count(&h);
    h.inject_rx(b"dmesg; sleep 90\r\n[    0.000000] U-Boot 2024.04\r\n");
    h.inject_rx(&[&b"prefix_auth_login:\r\n"[..], &[b'x'; 249]].concat());
    h.inject_rx(b"\r\nnormal status line\r\n");
    h.advance(Duration::from_secs(20));
    assert_left_alone(&h, &id, tx_before, "行中的 login:");
}

#[test]
fn k4_never_matching_login_regex_stays_never_matching() {
    let h = rig_with(PRPL_PROMPT, "$^");
    let id = start(&h, "strings /dev/mtd0; sleep 90", |_| {});
    let tx_before = tx_count(&h);
    h.inject_rx(b"strings /dev/mtd0; sleep 90\r\nU-Boot 2024.04");
    h.inject_rx(b"\r\n");
    h.advance(Duration::from_secs(20));
    assert_left_alone(&h, &id, tx_before, "`$^`");
}

#[test]
fn k5_a_prompt_after_the_boot_log_means_the_shell_is_alive() {
    // `op3-template` 的 prompt_regex 有行尾錨點，提示符後面黏著 log 時不命中。
    for (prompt_regex, last_line) in [
        (PRPL_PROMPT, "root@prplOS:~# [   31.0] br-lan: up"),
        (PRPL_PROMPT, "doneroot@prplOS:~# [   31.0] br-lan: up"),
        (r".*[$#] $", "root@prplOS:~# [   31.0] br-lan: up"),
        (PRPL_PROMPT, "Please press Enter to activate this console. root@prplOS:~# [   31.0] br-lan: up"),
    ] {
        let h = rig_with(prompt_regex, r"(?mi)^\S* login:\s*$");
        let id = start(&h, "cat boot.log", |req| req.mode = "background".into());
        let tx_before = tx_count(&h);
        h.inject_rx(b"cat boot.log\r\nU-Boot 2024.04\r\n");
        h.inject_rx(b"Please press Enter to activate this console\r\n");
        h.inject_rx(format!("{last_line}\r\n").as_bytes());
        h.advance(Duration::from_secs(20));
        assert!(abort_metas(&h).is_empty(), "提示符已回來，不得當成重開：{last_line}");
        let sent = tx_since(&h, tx_before);
        let record = h.command_get(&id);
        assert!(
            record["status"].as_str() != Some("running") || sent.is_empty(),
            "命令執行中不得送任何位元組：{record:?} {sent:?}"
        );
    }
}

#[test]
fn k6_a_new_banner_needs_new_boot_done() {
    let h = rig();
    let id = start(&h, "tail -f /tmp/x", |_| {});
    let tx_before = tx_count(&h);
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.inject_rx(BANNER);
    h.advance(Duration::from_secs(20));
    assert_left_alone(&h, &id, tx_before, "又重開一次，還沒開完");
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(4));
    assert_aborted(&h, &id);
}

#[test]
fn k7_completion_regex_command_waits_for_its_own_condition() {
    let h = rig();
    let id = start(&h, "upgrade_fw", |req| {
        req.completion_regex = Some(SharedRegex::from("(?m)^ALL-DONE"));
    });
    let tx_before = tx_count(&h);
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(20));
    assert_left_alone(&h, &id, tx_before, "呼叫端指定了完成條件");
    h.inject_rx(b"ALL-DONE\r\n");
    h.advance(Duration::from_secs(1));
    let record = h.wait_done(&id);
    assert_eq!(record["status"], PyValue::from("done"), "{record:?}");

    // 條件一直沒有出現：照原本的逾時結束，不是中止。
    let h = rig();
    let id = start(&h, "upgrade_fw", |req| {
        req.completion_regex = Some(SharedRegex::from("(?m)^ALL-DONE"));
    });
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(COMMAND_TIMEOUT_S));
    let record = h.wait_done(&id);
    assert_ne!(record["error_code"].as_str(), Some("COMMAND_ABORTED_IN_FLIGHT"), "{record:?}");
    assert!(abort_metas(&h).is_empty());
}

#[test]
fn k8_rx_received_before_the_command_is_not_its_evidence() {
    let h = rig();
    // RX 已收進 data lane，但 actor 先處理 control lane：命令送出後停在下一筆 control 事件，寫出之後才輪到這些 RX。
    let request = h.pause_before_event("Request");
    let blocked = h.request_async(SessionRequest::GetState);
    request.entered.recv_timeout(Duration::from_secs(5)).expect("actor 已停住");
    h.dev.push_rx(BANNER);
    h.dev.push_rx(BOOT_DONE);
    let limit = std::time::Instant::now() + Duration::from_secs(20);
    while h.data_backlog() == 0 || !h.rx.text_from(0).contains("activate this console") {
        assert!(std::time::Instant::now() < limit, "等待逾時：RX 已收進 data lane");
        std::thread::sleep(Duration::from_millis(1));
    }
    let submitted = h.request_async(SessionRequest::Submit({
        let mut req = agent_submit("sleep 90");
        req.timeout_s = COMMAND_TIMEOUT_S as f64;
        req
    }));
    let before_rx = h.pause_before_event("CancelQueued");
    let _unrelated = h.request_async(SessionRequest::CancelQueued { cmd_id: "none".into() });
    request.resume.send(()).unwrap();
    blocked.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    let reply = submitted.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    let id = reply["cmd_id"].as_str().expect("已接受").to_string();
    while !h.wal_tx_payloads().contains(&b"sleep 90\n".to_vec()) {
        assert!(std::time::Instant::now() < limit, "等待逾時：命令已寫出");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(h.data_backlog() > 0, "命令寫出時 RX 還沒處理");
    before_rx.resume.send(()).unwrap();
    let tx_before = tx_count(&h);
    h.advance(Duration::from_secs(20));
    assert_left_alone(&h, &id, tx_before, "命令送出前就收到的開機輸出");
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(20));
    assert_left_alone(&h, &id, tx_before, "banner 是命令送出前的");
}

#[test]
fn k9_printing_a_boot_log_still_completes() {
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
fn k10_trusted_human_command_is_left_to_the_human() {
    let h = rig();
    let id = start(&h, "tail -f /tmp/x", |req| {
        req.trusted_human = true;
        req.source = "human:i468".into();
    });
    let tx_before = tx_count(&h);
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(20));
    assert_left_alone(&h, &id, tx_before, "可信 human 的命令");
}

#[test]
fn o1_abort_wins_over_a_deadline_noticed_later() {
    for human_typed_before in [false, true] {
        let h = rig();
        if human_typed_before {
            // 打了又清掉的半行：期限到時原本不救援，以「無法確定是否完成」結束。
            let console = h.attach_pty_console("i468");
            console.push_input(b"abc\x15");
            h.settle("按鍵已送出");
            h.advance(Duration::from_secs(65));
        }
        let id = start(&h, "tail -f /tmp/x", |req| {
            req.timeout_s = 10.0;
            req.mode = "background".into();
        });
        let tx_before = tx_count(&h);
        h.inject_rx(BANNER);
        // 命令端停在看到 boot_done 的那次評估；這段期間 actor 先中止，期限也過了。
        let (evaluated, resume) =
            pause_on_snapshot_evaluated(&h.rx, |s| s.text.contains("Please press Enter"));
        h.dev.push_rx(BOOT_DONE);
        evaluated.recv_timeout(Duration::from_secs(5)).expect("命令端已停住");
        h.wait_for("actor 已處理 boot_done", |h| h.data_backlog() == 0);
        h.clock.advance(Duration::from_secs(11));
        let _ = h.get_state();
        resume.send(()).unwrap();
        assert_aborted(&h, &id);
        assert_eq!(abort_metas(&h).len(), 1);
        assert_probed_without_rescue(&h, tx_before);
        let tail = format!("{:?}", result_tail(&h, &id));
        assert!(!tail.contains("__READY__"), "不得混進之後探測的輸出：{tail}");
    }
}

#[test]
fn o2_rescue_already_started_runs_its_course() {
    let h = rig();
    let id = start(&h, "tail -f /tmp/x", |req| req.timeout_s = 10.0);
    let tx_before = tx_count(&h);
    h.inject_rx(BANNER);
    h.advance(Duration::from_secs(8));
    h.inject_rx(BOOT_DONE);
    // 期限在 boot_done 之後 2 s；救援等待期間 RX 才靜默滿 3 s。
    h.advance(Duration::from_secs(10));
    let record = h.wait_done(&id);
    assert!(
        record["error_code"].as_str().is_some_and(|code| code.starts_with("PROMPT_TIMEOUT")),
        "{record:?}"
    );
    assert_eq!(tx_since(&h, tx_before)[0], b"\x03", "救援照原本的順序");
    assert!(abort_metas(&h).is_empty(), "只結算一次");
}

#[test]
fn o3_canceled_command_stays_canceled() {
    let h = rig();
    let id = start(&h, "tail -f /tmp/x", |_| {});
    let tx_before = tx_count(&h);
    h.registry_for_test().cancel(&id, "2027-01-01T00:00:00");
    let _ = h.request(SessionRequest::CancelQueued { cmd_id: id.clone() });
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(4));
    assert_probed_without_rescue(&h, tx_before);
    assert_eq!(h.command_get(&id)["status"], PyValue::from("canceled"));
    assert!(abort_metas(&h).is_empty(), "已取消的命令不寫中止 META");
}

#[test]
fn o4_slow_report_after_abort_is_not_overdue_work() {
    let h = rig();
    let id = start(&h, "tail -f /tmp/x", |_| {});
    let tx_before = tx_count(&h);
    let (entered_tx, entered) = bounded(1);
    let (resume, resume_rx) = bounded::<()>(1);
    h.rx.set_before_op_finished_watermark_hook_for_test(Some(Arc::new(move |_| {
        let _ = entered_tx.send(());
        let _ = sw_pal::fakes::settle::stall_recv("i468 停住命令回報", &resume_rx);
    })));
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(4));
    entered.recv_timeout(Duration::from_secs(5)).expect("命令已中止，停在回報之前");
    // 超過 30 s 保底：這段期間再確認仍被命令擋住，不是漏掉的工作（J25 會 panic）。
    h.advance(Duration::from_secs(65));
    assert!(tx_since(&h, tx_before).is_empty(), "命令回報之前不送探測");
    resume.send(()).unwrap();
    assert_aborted(&h, &id);
    assert_probed_without_rescue(&h, tx_before);
}

#[test]
fn h1_keys_typed_before_the_reboot_are_dropped() {
    let h = rig();
    let console = h.attach_pty_console("i468");
    let id = start(&h, "tail -f /tmp/x", |_| {});
    let tx_before = tx_count(&h);
    console.push_input(b"echo STALE\r");
    h.settle("按鍵已進暫存");
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(4));
    assert_aborted(&h, &id);
    assert_probed_without_rescue(&h, tx_before);
    let sent = tx_since(&h, tx_before);
    assert!(
        !sent.iter().any(|tx| tx.windows(5).any(|w| w == b"STALE")),
        "重開前的按鍵不得送到新的 shell：{sent:?}"
    );
}

/// com0com console：不會取得 human lease。
struct Com0com;

impl Com0com {
    fn connect(h: &ActorRig) -> Self {
        h.send_control(ControlEvent::ConsoleConnected {
            client_id: "com0com".into(),
            client_lifetime: 1,
            label: "com0com".into(),
            vtty: "com0com".into(),
            kind: ConsoleTransportKind::Com0com,
            close_gen: 0,
        });
        h.settle("com0com 已連入");
        Com0com
    }

    fn push_input(&self, h: &ActorRig, bytes: &[u8]) {
        let input = DataEvent::ConsoleInputBytes {
            client_id: "com0com".into(),
            client_lifetime: 1,
            input_epoch: h.fence.with(|f| f.input_epoch),
            bytes: bytes.to_vec(),
        };
        assert!(h.data_sender().send(input).is_ok());
        h.settle("com0com 的按鍵已處理");
    }
}

#[test]
fn h2_a_half_typed_line_is_sent_after_the_probe() {
    for case in ["一個 console", "別的 console 連上", "別的 console 離開", "沒有 lease"] {
        let h = rig();
        let com0com = (case == "沒有 lease").then(|| Com0com::connect(&h));
        let console = com0com.is_none().then(|| h.attach_pty_console("i468"));
        if case == "別的 console 離開" {
            let _ = h.attach_pty_console("other");
        }
        let id = start(&h, "tail -f /tmp/x", |_| {});
        let tx_before = tx_count(&h);
        h.inject_rx(BANNER);
        match case {
            "別的 console 連上" => drop(h.attach_pty_console("other")),
            "別的 console 離開" => detach(&h, "other"),
            _ => {}
        }
        h.inject_rx(BOOT_DONE);
        h.advance(Duration::from_secs(1));
        match (&com0com, &console) {
            (Some(com0com), _) => com0com.push_input(&h, b"rm x"),
            (_, Some(console)) => console.push_input(b"rm x"),
            _ => unreachable!(),
        }
        h.settle("半行已進暫存");
        h.advance(Duration::from_secs(3));
        assert_aborted(&h, &id);
        assert_ready_confirmed(&h);
        h.advance(Duration::from_secs(300));
        let sent = tx_since(&h, tx_before);
        assert_eq!(sent[0], b"\n", "{case}：先送探測：{sent:?}");
        assert_eq!(sent.last().unwrap(), b"rm x", "{case}：半行之後不得再送任何東西：{sent:?}");
    }
}

#[test]
fn h3_typing_just_before_the_command_changes_nothing() {
    for case in ["有 lease", "lease 因別的 console 離開而關閉", "com0com"] {
        let h = rig();
        if case == "com0com" {
            Com0com::connect(&h).push_input(&h, b"\r");
        } else {
            let console = h.attach_pty_console("i468");
            if case != "有 lease" {
                let _ = h.attach_pty_console("other");
                let first = h.submit_with("true", |_| {});
                h.wait_for("命令已寫出", |h| h.wal_tx_payloads().contains(&b"true\n".to_vec()));
                detach(&h, "other");
                h.inject_rx(b"true\r\n");
                h.inject_rx(PROMPT);
                h.wait_done(&first);
                h.advance(Duration::from_secs(1));
            }
            console.push_input(b"\r");
        }
        h.settle("按鍵已送出");
        assert_eq!(h.wal_tx_payloads().last().unwrap(), b"\r", "{case}");
        h.inject_rx(b"\r\n");
        h.inject_rx(PROMPT);
        h.advance(Duration::from_secs(1));
        let id = start(&h, "tail -f /tmp/x", |_| {});
        let tx_before = tx_count(&h);
        h.inject_rx(BANNER);
        h.inject_rx(BOOT_DONE);
        h.advance(Duration::from_secs(4));
        assert_aborted(&h, &id);
        assert_probed_without_rescue(&h, tx_before);
    }
}

#[test]
fn h4_an_account_typed_at_the_login_prompt_is_not_lost() {
    let h = rig();
    let console = h.attach_pty_console("i468");
    let id = start(&h, "tail -f /tmp/x", |_| {});
    h.dev.clear_replies();
    h.dev.on_tx_match("^$", Box::new(|_: &[u8]| b"\r\nprplOS login: ".to_vec()));
    let tx_before = tx_count(&h);
    h.inject_rx(BANNER);
    h.inject_rx(b"\r\nprplOS login: ");
    h.advance(Duration::from_secs(1));
    console.push_input(b"admin\r");
    h.settle("帳號已進暫存");
    h.advance(Duration::from_secs(3));
    assert_aborted(&h, &id);
    h.advance(Duration::from_secs(120));
    assert_eq!(h.get_state()["last_error"], PyValue::from("LOGIN_REQUIRED"));
    assert_eq!(tx_since(&h, tx_before), [b"\n".to_vec(), b"admin\r".to_vec()]);
}

#[test]
fn h5_late_output_does_not_let_the_probe_execute_a_half_typed_line() {
    let h = rig();
    let console = h.attach_pty_console("i468");
    let id = start(&h, "tail -f /tmp/x", |_| {});
    let tx_before = tx_count(&h);
    let (entered_tx, entered) = bounded(1);
    let (resume, resume_rx) = bounded::<()>(1);
    h.rx.set_before_op_finished_watermark_hook_for_test(Some(Arc::new(move |_| {
        let _ = entered_tx.send(());
        let _ = sw_pal::fakes::settle::stall_recv("i468 停住命令回報", &resume_rx);
    })));
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(1));
    console.push_input(b"rm x");
    h.settle("半行已進暫存");
    h.advance(Duration::from_secs(3));
    entered.recv_timeout(Duration::from_secs(5)).expect("命令已中止，停在回報之前");
    h.inject_rx(b"[   12.345678] late driver message\r\n");
    resume.send(()).unwrap();
    assert_aborted(&h, &id);
    h.advance(Duration::from_secs(55));
    let sent = tx_since(&h, tx_before);
    assert_eq!(sent, [b"rm x".to_vec()], "60 s 內不得送 Enter：{sent:?}");
    h.advance(Duration::from_secs(10));
    assert_ready_confirmed(&h);
}

#[test]
fn h6_keys_typed_during_the_next_command_are_sent_when_it_ends() {
    let h = rig();
    let console = h.attach_pty_console("i468");
    let id = start(&h, "tail -f /tmp/x", |_| {});
    h.inject_rx(BANNER);
    h.inject_rx(BOOT_DONE);
    h.advance(Duration::from_secs(4));
    assert_aborted(&h, &id);
    assert_ready_confirmed(&h);

    let next = start(&h, "sleep 5", |_| {});
    let tx_before = tx_count(&h);
    console.push_input(b"rm x");
    h.settle("半行已進暫存");
    assert_left_alone(&h, &next, tx_before, "命令執行中");
    h.inject_rx(b"\r\n");
    h.inject_rx(PROMPT);
    h.wait_done(&next);
    h.wait_for("暫存的半行已送出", |h| tx_since(h, tx_before) == [b"rm x".to_vec()]);
}

/// R2 的判斷本身：逐行、由後往前。
#[test]
fn r2_evidence_is_read_line_by_line_from_the_end() {
    let patterns = TemplatePatterns {
        prompt: SharedRegex::from(PRPL_PROMPT),
        login: SharedRegex::from(r"(?mi)login:\s*$"),
        password: SharedRegex::from("$^"),
        boot_done: SharedRegex::from("Please press Enter"),
        bootloader: Vec::new(),
    };
    let learned = Some("root@prplOS:~# ");
    for (expected, text) in [
        (true, "x\nPlease press Enter\n"),
        (true, "x\nPlease press Enter\n[   30.1] log\n\n"),
        (false, "x\nPlease press En"),
        (true, "x\nprplOS login: "),
        (false, "x\nprplOS login: \n"),
        (false, "x\nprplOS login: \n[   30.1] log\n"),
        (false, "Please press Enter\n"),
        (false, "x\nPlease press Enter\nU-Boot 2024.04\n[    0.1] log\n"),
        (false, "x\nPlease press Enter\nroot@prplOS:/tmp# \n"),
        (false, "x\nPlease press Enter\nlog root@prplOS:~# log\n"),
        (false, "x\nroot@prplOS:~# echo login: "),
        (false, "x\n\n"),
        (false, ""),
    ] {
        assert_eq!(boot_finished(text, &patterns, learned), expected, "{text:?}");
    }
}
