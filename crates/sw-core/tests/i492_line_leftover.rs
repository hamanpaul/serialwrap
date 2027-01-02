#![cfg(feature = "test-fakes")]
//! issue 492（BC-61）：還沒有直接輸入權時打的半行留在行編輯器；取得直接輸入權之後，接在下一次輸入前面一起送出。
//!
//! - 板子收到的就是使用者打的整行，恰好一次；之後再走行編輯器時沒有殘留。
//! - 使用者沒有繼續打字之前不主動送出，也不插進執行中的命令；打完之後輸入作廢過（重開等）的半行丟棄並記錄。
mod support;

use std::time::Duration;

use support::{ActorRig, CoreHarness, SHELL_PROFILE};
use sw_core::human_console::ConsoleTransportKind::{self, Com0com, Pty, TcpTelnet};
use sw_core::mailbox::{ControlEvent, DataEvent};
use sw_core::session_core::{Effect, SessionRequest};
use sw_pal::fakes::console::FakeConsoleRef;
use sw_pal::fakes::serial::FakeWriteStep;
use sw_pal::traits::Clock;
use sw_proto::pyjson::PyValue;

const PROMPT: &[u8] = b"root@t:/# ";

fn secs(s: u64) -> Duration {
    Duration::from_secs(s)
}

/// POSIX 正式組成有 internal primary；Windows 沒有。
fn rig(kind: ConsoleTransportKind) -> ActorRig {
    rig_with(kind, SHELL_PROFILE)
}

fn rig_with(kind: ConsoleTransportKind, profile: &str) -> ActorRig {
    let h = ActorRig::new_with_hub_controlled_clock(profile);
    let h = if kind == Pty { h.with_internal_primary() } else { h };
    let h = h.ready_with_prompt(PROMPT);
    h.advance(secs(1));
    h
}

struct Typist {
    id: &'static str,
    pty: Option<FakeConsoleRef>,
}

impl Typist {
    fn attach(h: &ActorRig, id: &'static str, kind: ConsoleTransportKind) -> Typist {
        let pty = (kind == Pty).then(|| h.attach_pty_console(id));
        if pty.is_none() {
            h.send_control(ControlEvent::ConsoleConnected {
                client_id: id.into(),
                client_lifetime: 1,
                label: id.into(),
                vtty: id.into(),
                kind,
                close_gen: 0,
            });
        }
        h.settle("console 連入");
        Typist { id, pty }
    }

    fn key(&self, h: &ActorRig, bytes: &[u8]) {
        if let Some(pty) = &self.pty {
            pty.push_input(bytes);
        } else {
            let sent = h.data_sender().send(DataEvent::ConsoleInputBytes {
                client_id: self.id.into(),
                client_lifetime: 1,
                input_epoch: h.fence.with(|f| f.input_epoch),
                bytes: bytes.to_vec(),
            });
            assert!(sent.is_ok(), "data lane 應收下按鍵");
        }
        h.settle("按鍵已處理");
    }
}

fn txs(h: &ActorRig, from: usize) -> Vec<String> {
    h.wal_tx_payloads().into_iter().skip(from).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).collect()
}

fn tx_count(h: &ActorRig) -> usize {
    h.wal_tx_payloads().len()
}

fn start(h: &ActorRig, command: &str) -> String {
    let id = h.submit_with(command, |req| req.timeout_s = 20.0);
    h.wait_for("命令已寫出", |h| txs(h, 0).contains(&format!("{command}\n")));
    id
}

fn finish(h: &ActorRig, id: &str, command: &str) {
    h.inject_rx(format!("{command}\r\n").as_bytes());
    h.inject_rx(PROMPT);
    h.wait_done(id);
    h.advance(secs(1));
}

/// 命令執行中接上 console 並打 `half`；命令結束後 console 取得直接輸入權。
fn half_typed_during_command(kind: ConsoleTransportKind, half: &[u8]) -> (ActorRig, Typist) {
    let h = rig(kind);
    let id = start(&h, "sleep 5");
    let typist = Typist::attach(&h, "c1", kind);
    let from = tx_count(&h);
    typist.key(&h, half);
    assert!(txs(&h, from).is_empty(), "命令執行中不送出半行");
    finish(&h, &id, "sleep 5");
    assert!(txs(&h, from).is_empty(), "使用者沒有繼續打字，不主動送出半行");
    (h, typist)
}

fn open_agent_lease(h: &ActorRig) -> String {
    let reply = h.request(SessionRequest::InteractiveOpen {
        owner: "agent:a".into(),
        timeout_s: 60.0,
        command: String::new(),
        allow_attached: false,
    });
    reply.get("interactive_id").and_then(PyValue::as_str).unwrap_or_else(|| panic!("{reply:?}")).to_string()
}

fn close_lease(h: &ActorRig, interactive_id: String) {
    h.request(SessionRequest::InteractiveClose { interactive_id });
    h.settle("lease 已關閉");
}

/// 被丟棄的輸入紀錄：（原因, bytes）。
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

/// hub 定期掃描：補授輸入權。
fn scan(h: &ActorRig) {
    h.send_control(ControlEvent::ConsoleScan {
        scan: sw_core::human_console::ConsoleScanSnapshot { held: None, taken_at: h.clock.mono_ns() },
        source: sw_core::human_console::ScanSource::Hub,
    });
    h.settle("掃描已處理");
}

/// agent 命令執行中接上 console、打半行，命令結束後繼續打。
#[test]
fn i492_half_line_typed_during_command_is_sent_with_the_rest() {
    for kind in [Pty, TcpTelnet, Com0com] {
        let (h, typist) = half_typed_during_command(kind, b"rm x");
        let from = tx_count(&h);
        typist.key(&h, b"yz\r");
        typist.key(&h, b"ls\r");
        assert_eq!(txs(&h, from).concat(), "rm xyz\rls\r", "{kind:?}：整行恰好送出一次");
    }
}

/// agent 的 interactive lease 期間打半行，lease 關閉後繼續打；之後再失去輸入權，行編輯器沒有殘留。
#[test]
fn i492_half_line_typed_during_agent_lease_is_sent_with_the_rest() {
    let h = rig(Com0com);
    let typist = Typist::attach(&h, "c1", Com0com);
    let lease = open_agent_lease(&h);
    let from = tx_count(&h);
    typist.key(&h, b"rm x");
    close_lease(&h, lease);
    scan(&h);
    // issue 503：沒有 human lease 的直接輸入者，lease 期間的字先暫存，lease 結束即補送恰一次。
    assert_eq!(txs(&h, from).concat(), "rm x", "lease 結束時補送暫存的半行");
    typist.key(&h, b"yz\r");
    assert_eq!(txs(&h, from).concat(), "rm xyz\r");
    h.inject_rx(PROMPT);
    h.advance(secs(1));
    // issue 503：輸入權還給原輸入者但不建立 human lease，下一行照 raw 直送。
    let from = tx_count(&h);
    typist.key(&h, b"uptime\r");
    h.advance(secs(1));
    assert_eq!(txs(&h, from).concat(), "uptime\r", "行編輯器沒有殘留");
}

/// 第二個 console 打半行，第一個離線後由它接手；之後再失去輸入權，行編輯器沒有殘留。
#[test]
fn i492_half_line_of_promoted_console_is_sent_with_the_rest() {
    for kind in [TcpTelnet, Com0com] {
        let h = rig(kind);
        let _first = Typist::attach(&h, "c1", kind);
        let second = Typist::attach(&h, "c2", kind);
        let from = tx_count(&h);
        second.key(&h, b"rm x");
        let gone = h.data_sender().send(DataEvent::ConsoleDisconnected { client_id: "c1".into(), client_lifetime: 1 });
        assert!(gone.is_ok());
        h.settle("c1 離線");
        scan(&h);
        second.key(&h, b"yz\r");
        assert_eq!(txs(&h, from).concat(), "rm xyz\r", "{kind:?}");
        h.inject_rx(PROMPT);
        h.advance(secs(1));
        // 之後再失去輸入權：打的字回到行編輯器，裡面沒有殘留先前的半行。
        let human = h.get_state()["interactive_session_id"].as_str().expect("補授的 human lease").to_string();
        close_lease(&h, human);
        let from = tx_count(&h);
        second.key(&h, b"uptime\r");
        h.advance(secs(1));
        assert_eq!(txs(&h, from), ["uptime\n"], "{kind:?}：行編輯器沒有殘留");
    }
}

/// 接手後的第一個鍵是編輯鍵或只有 Enter：板子照使用者看到的整行處理。
#[test]
fn i492_first_key_after_takeover_applies_to_the_half_line() {
    for (half, rest) in [("rm x", "\r"), ("rm x", "\u{3}"), ("rm x", "\u{7f}\u{7f}ls\r"), ("echo 中", "文\r")] {
        let (h, typist) = half_typed_during_command(Pty, half.as_bytes());
        let from = tx_count(&h);
        typist.key(&h, rest.as_bytes());
        assert_eq!(txs(&h, from).concat(), format!("{half}{rest}"));
    }
}

/// 接手後另一個命令正在執行時才繼續打：不插進命令，命令結束後整行送出一次。
#[test]
fn i492_half_line_waits_for_the_next_command() {
    let (h, typist) = half_typed_during_command(Pty, b"rm x");
    let id = start(&h, "uptime");
    let from = tx_count(&h);
    typist.key(&h, b"y");
    typist.key(&h, b"z\r");
    assert!(txs(&h, from).is_empty(), "命令執行中不送出");
    finish(&h, &id, "uptime");
    assert_eq!(txs(&h, from).concat(), "rm xyz\r");
}

/// 打完半行之後板子重開，再接手：半行與暫存輸入一樣作廢並留下一筆紀錄，不接到重開後打的字前面。重開後又接著打同一行
/// 者仍是有效的一行。
#[test]
fn i492_half_line_from_before_a_reboot_is_dropped_with_record() {
    for continued in [false, true] {
        let h = rig(Com0com);
        let _first = Typist::attach(&h, "c1", Com0com);
        let second = Typist::attach(&h, "c2", Com0com);
        second.key(&h, b"rm x");
        h.inject_rx(b"\r\nU-Boot 2024.04 (Oct 01 2024)\r\n");
        h.settle("開機 banner 已處理");
        h.advance(secs(5));
        h.inject_rx(PROMPT);
        h.advance(secs(5));
        if continued {
            second.key(&h, b"y");
        }
        let from = tx_count(&h);
        let gone = h.data_sender().send(DataEvent::ConsoleDisconnected { client_id: "c1".into(), client_lifetime: 1 });
        assert!(gone.is_ok());
        h.settle("c1 離線");
        scan(&h);
        second.key(&h, b"ls\r");
        second.key(&h, b"id\r");
        let sent: String = txs(&h, from).into_iter().filter(|tx| tx != "\n" && !tx.contains("__READY__")).collect();
        assert_eq!(sent, if continued { "rm xyls\rid\r" } else { "ls\rid\r" }, "重開後又接著打＝{continued}");
        assert_eq!(rejected(&h), if continued { vec![] } else { vec![("stale_epoch".to_string(), 4)] });
    }
}

/// 前一段卡在寫入，後面排隊的字跨越「失去、取回、又失去」輸入權：不直接寫 UART，合成一行，按 Enter 送出一次。
#[test]
fn i492_queued_input_keeps_order_across_repeated_takeovers() {
    let h = rig(Com0com);
    let typist = Typist::attach(&h, "c1", Com0com);
    let from = tx_count(&h);
    h.dev.script_write(vec![FakeWriteStep::BlockForever]);
    let sent = h.data_sender().send(DataEvent::ConsoleInputBytes {
        client_id: "c1".into(),
        client_lifetime: 1,
        input_epoch: h.fence.with(|f| f.input_epoch),
        bytes: b"a".to_vec(),
    });
    assert!(sent.is_ok());
    h.dev.wait_blocked();
    h.attach_pty_console("c8");
    h.settle("c8 接手");
    typist.key(&h, b"b");
    h.request(SessionRequest::ConsoleDetach { client_id: "c8".into() });
    h.settle("c8 離開");
    scan(&h);
    typist.key(&h, b"c");
    let human = h.get_state()["interactive_session_id"].as_str().expect("補授的 human lease").to_string();
    close_lease(&h, human);
    h.dev.release_block();
    h.settle("卡住的寫入已送出");
    assert_eq!(txs(&h, from), ["a"], "沒有輸入權，不直接送出");
    typist.key(&h, b"\r");
    h.advance(secs(1));
    assert_eq!(txs(&h, from), ["a", "bc\n"]);
    h.inject_rx(PROMPT);
    h.advance(secs(1));
    let from = tx_count(&h);
    typist.key(&h, b"ls\r");
    h.advance(secs(1));
    assert_eq!(txs(&h, from), ["ls\n"], "行編輯器沒有殘留");
}

/// 半行打完之後輸入作廢（重開、recovery、燒錄…都經同一個入口）：不論哪一種原因，接手後都不送出舊的半行，並留下紀錄。
#[test]
fn i492_half_line_is_dropped_after_any_invalidation() {
    use sw_core::deferred::InvalidateReason as Why;
    use sw_core::session_core::Effects;
    for why in [Why::BootBanner, Why::QuietRearm, Why::RebootCommand, Why::Recovery, Why::Flash] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        h.connect_stream_console("c1", Com0com);
        h.connect_stream_console("c2", Com0com);
        h.input("c2", b"rm x");
        h.core.invalidate_human_input(why, &mut Effects(Vec::new()));
        h.disconnect("c1");
        let scan = sw_core::human_console::ConsoleScanSnapshot { held: None, taken_at: h.clock.mono_ns() };
        h.feed(ControlEvent::ConsoleScan { scan, source: sw_core::human_console::ScanSource::Hub });
        let typed = h.input("c2", b"ls\r");
        let sent: Vec<String> = typed
            .iter()
            .filter_map(|effect| match effect {
                Effect::HumanTx { payload, .. } => Some(String::from_utf8_lossy(payload).into_owned()),
                _ => None,
            })
            .collect();
        assert_eq!(sent, ["ls\r"], "{why:?}");
        let recorded = |effect: &Effect| matches!(effect, Effect::Warn(text) if text.contains("client_id=c2") && text.contains("stale_epoch"));
        assert!(typed.iter().any(recorded), "{why:?}：應留下紀錄");
    }
}

/// 超過行長上限而被丟棄的行：接手後打的尾段到 Enter 為止仍屬於那一行（issue 498），之後的行照常送出，再回到行模式時也不吃掉下一行。
#[test]
fn i492_overflowed_line_does_not_swallow_the_next_line() {
    let h = rig(Com0com);
    let _first = Typist::attach(&h, "c1", Com0com);
    let second = Typist::attach(&h, "c2", Com0com);
    second.key(&h, &[b'x'; 16_400]);
    let gone = h.data_sender().send(DataEvent::ConsoleDisconnected { client_id: "c1".into(), client_lifetime: 1 });
    assert!(gone.is_ok());
    h.settle("c1 離線");
    scan(&h);
    let from = tx_count(&h);
    second.key(&h, b"tail\r");
    second.key(&h, b"ls\r");
    assert_eq!(txs(&h, from), ["ls\r"], "超長的行連同尾段丟棄，不接在前面");
    h.inject_rx(PROMPT);
    h.advance(secs(1));
    let human = h.get_state()["interactive_session_id"].as_str().expect("補授的 human lease").to_string();
    close_lease(&h, human);
    let from = tx_count(&h);
    second.key(&h, b"uptime\r");
    h.advance(secs(1));
    assert_eq!(txs(&h, from), ["uptime\n"]);
}

/// 沒有接手就按 Enter：照舊由行編輯器整行送出（對照列）。
#[test]
fn i492_line_mode_is_unchanged() {
    let h = rig(Com0com);
    let _first = Typist::attach(&h, "c1", Com0com);
    let second = Typist::attach(&h, "c2", Com0com);
    let from = tx_count(&h);
    second.key(&h, b"rm x");
    second.key(&h, b"yz\r");
    h.advance(secs(1));
    assert_eq!(txs(&h, from), ["rm xyz\n"]);
}

/// 密碼提示期間打的半段，接手後才打完或只按 Enter：板子收到完整密碼，WAL 不得出現明文。
#[test]
fn i492_half_typed_password_stays_masked() {
    let profile = SHELL_PROFILE.replace("    timeout_s: 2.0\n", "    password_regex: 'Password: ?$'\n    timeout_s: 2.0\n");
    for (half, rest) in [("s3cr", "3tPW\r"), ("s3cr3tPW", "\r")] {
        let h = rig_with(Com0com, &profile);
        let typist = Typist::attach(&h, "c1", Com0com);
        let lease = open_agent_lease(&h);
        h.inject_rx_reader_processed(b"Password: ");
        let from = h.dev.tx_since(0).len();
        typist.key(&h, half.as_bytes());
        close_lease(&h, lease);
        scan(&h);
        typist.key(&h, rest.as_bytes());
        h.wait_for("密碼已送出", |h| h.dev.tx_since(from).ends_with(b"\r"));
        assert_eq!(String::from_utf8_lossy(&h.dev.tx_since(from)), "s3cr3tPW\r", "{half:?}＋{rest:?}");
        assert_wal_has_none_of(&h, &[half, rest.trim_end()]);
    }
}

fn assert_wal_has_none_of(h: &ActorRig, parts: &[&str]) {
    h.wait_for("human TX 回報完成", |h| h.rx.human_in_flight_for_test() == 0);
    let wal = format!("{:?}{:?}{:?}", h.wal_all_rows(), txs(h, 0), h.reg.records_for_test());
    for part in parts.iter().filter(|part| !part.is_empty()) {
        assert!(!wal.contains(part), "WAL 或命令紀錄出現明文 {part:?}");
    }
}

/// 密碼提示期間打了半段，提示結束（板子逾時換行）之後才打完：整行仍照密碼處理。不論是接手後直送、沒有接手而以行模式送出，
/// 還是打完就離線。
#[test]
fn i492_half_typed_password_stays_masked_after_the_prompt_closes() {
    let profile = SHELL_PROFILE.replace("    timeout_s: 2.0\n", "    password_regex: 'Password: ?$'\n    timeout_s: 2.0\n");
    for takes_over in [true, false] {
        let h = rig_with(Com0com, &profile);
        let typist = Typist::attach(&h, "c1", Com0com);
        let lease = open_agent_lease(&h);
        h.inject_rx_reader_processed(b"Password: ");
        let from = h.dev.tx_since(0).len();
        typist.key(&h, b"s3cr");
        h.inject_rx_reader_processed(b"\r\nLogin timed out\r\nroot@t:/# ");
        h.advance(secs(1));
        close_lease(&h, lease);
        if takes_over {
            scan(&h);
        }
        typist.key(&h, b"3tPW\r");
        h.advance(secs(1));
        // issue 503：輸入權在 lease 結束時還給原輸入者，兩種情況都直送。
        let expected = "s3cr3tPW\r";
        assert_eq!(String::from_utf8_lossy(&h.dev.tx_since(from)), expected);
        assert_wal_has_none_of(&h, &["s3cr", "3tPW"]);
        // 下一行不再沿用密碼判定。
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        h.advance(secs(1));
        let from = tx_count(&h);
        typist.key(&h, b"uptime\r");
        h.advance(secs(1));
        assert!(txs(&h, from).concat().contains("uptime"), "下一行照常記錄：{:?}", txs(&h, from));
    }
}

/// 確認 READY 的探測在途時接手並繼續打：探測結束後依打字順序整行送出一次。
#[test]
fn i492_takeover_during_ready_confirmation_keeps_order() {
    let profile = SHELL_PROFILE.replace("    timeout_s: 2.0\n", "    boot_done_regex: 'Please press Enter to activate this console'\n    timeout_s: 2.0\n");
    for (before_takeover, leaves) in [(false, false), (true, false), (false, true), (true, true)] {
        let h = rig_with(Com0com, &profile);
        let _first = Typist::attach(&h, "c1", Com0com);
        let second = Typist::attach(&h, "c2", Com0com);
        h.inject_rx(b"\r\nU-Boot 2024.04 (Oct 01 2024)\r\n");
        h.advance(secs(1));
        h.inject_rx(b"\r\nPlease press Enter to activate this console\r\n");
        second.key(&h, b"rm ");
        let from = tx_count(&h);
        h.advance(secs(3));
        assert!(h.fence.with(|f| f.login_probe_guard.is_some()), "確認探測應在途");
        if before_takeover {
            second.key(&h, b"x");
        }
        let gone = h.data_sender().send(DataEvent::ConsoleDisconnected { client_id: "c1".into(), client_lifetime: 1 });
        assert!(gone.is_ok());
        h.settle("c1 離線");
        scan(&h);
        second.key(&h, b"yz\r");
        let typed = |h: &ActorRig| txs(h, from).into_iter().filter(|tx| tx != "\n" && !tx.contains("__READY__")).collect::<String>();
        assert_eq!(typed(&h), "", "確認途中不送出");
        if leaves {
            let gone = h.data_sender().send(DataEvent::ConsoleDisconnected { client_id: "c2".into(), client_lifetime: 1 });
            assert!(gone.is_ok());
            h.settle("c2 打完整行後離線");
        }
        h.inject_rx(b"\r\n");
        h.inject_rx(PROMPT);
        h.wait_for("確認已結束", |h| h.fence.with(|f| f.login_probe_guard.is_none()));
        h.settle("暫存的字已處理");
        assert_eq!(typed(&h), if before_takeover { "rm xyz\r" } else { "rm yz\r" }, "接手前在確認途中先打 x＝{before_takeover}，打完離線＝{leaves}");
    }
}
