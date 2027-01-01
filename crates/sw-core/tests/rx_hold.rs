//! 0.5.3 C9：低速接收的合併發布（情況表見 `docs/serialwrap-spec.md`「低速接收合併」）。
//!
//! 假裝置的短等待由測試決定何時到期（`expire_short_wait`），時鐘為 `FakeClock`；所有判準都是「已靜止時的狀態」或
//! 明確事件，不以實時逾時判定。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use support::*;
use sw_core::human_console::ConsoleTransportKind;
use sw_core::mailbox::{BarrierDrop, ControlEvent, DataEvent};
use sw_core::quiet_gate::{QuietState, QuietTransition};
use sw_core::rx_hold::{RX_HOLD_BYTES_MAX, RX_HOLD_CHUNK_MAX, RX_HOLD_WINDOW_NS};
use sw_core::session_core::SessionRequest;
use sw_core::uart_bridge::{spawn_reader_observed, ReaderCtx, ReaderExit, RxObserver, RxShared};
use sw_core::wal::{WalAppendReq, WalConfig, WalWriter};
use sw_pal::fakes::clock::FakeClock;
use sw_pal::fakes::serial::{FakeDevice, FakeSerialBackend};
use sw_pal::fakes::wal_fs::FakeWalFs;
use sw_pal::traits::{Clock, DevicePath, IoWaker, SerialBackend, SerialConfig};
use sw_proto::pycompat::a2b_base64_lenient;
use sw_proto::pyjson::{loads, PyDict, PyValue};

const MS: Duration = Duration::from_millis(1);
const WINDOW: Duration = Duration::from_nanos(RX_HOLD_WINDOW_NS);

fn payload(row: &PyDict) -> Vec<u8> {
    a2b_base64_lenient(row.get("payload_b64").and_then(|v| v.as_str()).unwrap().as_bytes()).unwrap()
}

fn dir(row: &PyDict) -> &str {
    row.get("dir").and_then(|v| v.as_str()).unwrap()
}

/// READY、沒有任何工作在等 RX、距上次 RX 已遠的 session。
fn ready_rig() -> ActorRig {
    let rig = ActorRig::new(SHELL_PROFILE);
    rig.dev.script_short_waits();
    let rig = rig.ready();
    rig.settle("READY 之後");
    rig.clock.advance_now(Duration::from_secs(1));
    rig
}

fn rx_rows(rig: &ActorRig) -> Vec<Vec<u8>> {
    rig.wal_rows().iter().filter(|r| dir(r) == "RX").map(payload).collect()
}

/// 第一段立即發布，之後的 `rest` 逐段相隔 `gap` 到達並保留。
fn hold(rig: &ActorRig, first: &[u8], rest: &[&[u8]], gap: Duration) {
    rig.inject_rx(first);
    assert_eq!(rig.rx.held_rx_len_for_test(), 0, "第一段應立即發布");
    for chunk in rest {
        rig.clock.advance_now(gap);
        rig.inject_rx(chunk);
    }
    assert_eq!(
        rig.rx.held_rx_len_for_test(),
        rest.iter().map(|c| c.len()).sum::<usize>(),
        "窗口內的小段應保留"
    );
}

fn screen(rig: &ActorRig) -> String {
    rig.rx.text_from(0)
}

// ---------------------------------------------------------------- 可合併的情況

#[test]
fn first_chunk_is_immediate_and_followers_share_one_row() {
    let rig = ready_rig();
    let before = rx_rows(&rig).len();
    rig.inject_rx(b"a1 ");
    assert_eq!(rx_rows(&rig)[before..], [b"a1 ".to_vec()]);
    assert_eq!(rig.dev.last_read_timeout(), None, "沒有保留時不設期限，閒置不多醒來");

    rig.clock.advance_now(4 * MS);
    rig.inject_rx(b"b2 ");
    assert_eq!(rig.rx.held_rx_len_for_test(), 3);
    assert_eq!(rx_rows(&rig).len(), before + 1, "窗口內不寫 WAL");
    assert_eq!(rig.dev.last_read_timeout(), Some(WINDOW - 4 * MS), "等待以上次發布起算的窗口為限");

    rig.clock.advance_now(4 * MS);
    rig.inject_rx(b"c3\r\n");
    assert_eq!(rig.dev.last_read_timeout(), Some(WINDOW - 8 * MS), "後到的小段不延長窗口");

    rig.dev.expire_short_wait();
    rig.settle("窗口到期");
    assert_eq!(rx_rows(&rig)[before + 1..], [b"b2 c3\r\n".to_vec()], "一筆 WAL、順序不變");
    assert!(screen(&rig).ends_with("a1 b2 c3\r\n"));
    assert_eq!(rig.dev.last_read_timeout(), None, "發布後回到無期限等待");
}

#[test]
fn chunk_after_the_window_ends_the_hold() {
    let rig = ready_rig();
    let before = rx_rows(&rig).len();
    hold(&rig, b"1", &[b"2"], 4 * MS);
    rig.clock.advance_now(WINDOW);
    rig.inject_rx(b"3");
    assert_eq!(rx_rows(&rig)[before..], [b"1".to_vec(), b"23".to_vec()]);
    assert_eq!(rig.rx.held_rx_len_for_test(), 0);
}

#[test]
fn window_is_within_the_documented_limit() {
    // `poll` 以毫秒進位，窗口本身要再留一點餘裕。
    assert!(WINDOW + MS <= 20 * MS);
}

// ---------------------------------------------------------------- 量大：不等待

#[test]
fn large_chunk_and_full_hold_publish_at_once() {
    let rig = ready_rig();
    let before = rx_rows(&rig).len();
    hold(&rig, b"1", &[b"2"], MS);
    let big = vec![b'x'; RX_HOLD_CHUNK_MAX + 1];
    rig.inject_rx(&big);
    assert_eq!(rx_rows(&rig)[before..], [b"1".to_vec(), b"2".to_vec(), big], "大段逐段發布，先到的在前");

    let mid = rx_rows(&rig).len();
    let piece = vec![b'y'; RX_HOLD_CHUNK_MAX];
    for _ in 0..RX_HOLD_BYTES_MAX / RX_HOLD_CHUNK_MAX {
        rig.inject_rx(&piece);
    }
    let rows = rx_rows(&rig);
    assert_eq!(rig.rx.held_rx_len_for_test(), 0, "累計達上限即發布，不等窗口");
    assert_eq!(rows[mid..].iter().map(Vec::len).sum::<usize>(), RX_HOLD_BYTES_MAX);
}

// ---------------------------------------------------------------- 非 RX 事件立即結束等待

#[test]
fn rpc_is_handled_after_rx_that_arrived_before_it() {
    let rig = ready_rig();
    let before = rx_rows(&rig).len();
    hold(&rig, b"log1 ", &[b"log2\r\n"], 4 * MS);
    let _ = rig.get_state();
    assert_eq!(rx_rows(&rig)[before..], [b"log1 ".to_vec(), b"log2\r\n".to_vec()]);
    assert!(screen(&rig).ends_with("log1 log2\r\n"));
}

#[test]
fn command_tx_is_recorded_after_earlier_rx_and_output_is_immediate() {
    let rig = ready_rig();
    rig.dev.on_tx_reply(b"uname\n", b"uname\r\nLinux\r\nroot@t:/# ");
    hold(&rig, b"noise1\r\n", &[b"noise2\r\n"], 4 * MS);
    let id = rig.submit_ok("uname");
    let done = rig.wait_done(&id);
    let stdout = done.get("stdout").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    assert!(stdout.contains("Linux") && !stdout.contains("noise"), "先到的 RX 不屬於命令輸出：{stdout:?}");
    let rows = rig.wal_rows();
    let noise = rows.iter().position(|r| dir(r) == "RX" && payload(r) == b"noise2\r\n");
    let tx = rows.iter().rposition(|r| dir(r) == "TX" && payload(r).starts_with(b"uname"));
    assert!(noise.is_some() && noise < tx, "WAL 維持實際先後：noise={noise:?} tx={tx:?}");
}

#[test]
fn work_that_waits_for_rx_or_owns_input_never_merges() {
    let open = |allow_attached| SessionRequest::InteractiveOpen {
        owner: "agent:a".into(),
        timeout_s: 60.0,
        command: String::new(),
        allow_attached,
    };
    let cases: Vec<(&str, Box<dyn Fn(&ActorRig)>)> = vec![
        ("前景命令", Box::new(|rig| {
            let id = rig.submit_ok("sleep-forever");
            rig.wait_running(&id);
        })),
        ("背景擷取", Box::new(|rig| {
            rig.dev.on_tx_reply(b"bg\n", b"bg\r\nroot@t:/# ");
            let id = rig.submit_with("bg", |req| req.mode = "background".into());
            rig.wait_done(&id);
        })),
        ("agent log", Box::new(|rig| {
            let resp = rig.request(SessionRequest::LogStart);
            assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
        })),
        ("agent lease", Box::new(move |rig| {
            let resp = rig.request(open(false));
            assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
        })),
        ("更新交接凍結", Box::new(|rig| {
            let _ = rig.reg.admission_gate().freeze_if_idle("update");
        })),
    ];
    for (what, enter) in cases {
        let rig = ready_rig();
        enter(&rig);
        rig.settle(what);
        rig.clock.advance_now(Duration::from_secs(1));
        let before = rx_rows(&rig).len();
        for chunk in [b"p1", b"p2", b"p3"] {
            rig.inject_rx(chunk);
            assert_eq!(rig.rx.held_rx_len_for_test(), 0, "{what}：不得保留");
        }
        assert_eq!(rx_rows(&rig).len(), before + 3, "{what}：逐段立即發布");
        assert!(!rig.rx.rx_hold_permitted_for_test(), "{what}：不得許可合併");
    }
}

#[test]
fn login_and_attached_states_never_merge() {
    // 板端不回應：登入等待中。
    let rig = ActorRig::new(SHELL_PROFILE);
    rig.dev.script_short_waits();
    let rig = rig.attach();
    rig.settle("登入進行中");
    let before = rx_rows(&rig).len();
    for chunk in [b"b1", b"b2", b"b3"] {
        rig.inject_rx(chunk);
    }
    assert_eq!(rx_rows(&rig).len(), before + 3, "登入進行中逐段立即發布");

    let rig = ActorRig::new(PASSTHROUGH_PROFILE);
    rig.dev.script_short_waits();
    let rig = rig.attach();
    rig.wait_state("ATTACHED");
    rig.settle("ATTACHED");
    let before = rx_rows(&rig).len();
    for chunk in [b"b1", b"b2", b"b3"] {
        rig.inject_rx(chunk);
    }
    assert_eq!(rx_rows(&rig).len(), before + 3, "ATTACHED 逐段立即發布");
}

#[test]
fn release_publishes_held_rx_before_stopping() {
    let rig = ready_rig();
    let before = rx_rows(&rig).len();
    hold(&rig, b"t1 ", &[b"t2"], 4 * MS);
    let resp = rig.request(SessionRequest::Release { source: "agent:a".into(), reason: PyValue::Null });
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    assert_eq!(rx_rows(&rig)[before..], [b"t1 ".to_vec(), b"t2".to_vec()]);
}

/// 合併發布過之後 release、重新 attach，板端沒有任何輸出時再次 release：不得等一筆永遠不會到的 RX。
#[test]
fn release_of_a_silent_reattached_board_does_not_wait_for_old_rx() {
    let rig = ready_rig();
    hold(&rig, b"a ", &[b"b"], 4 * MS);
    rig.dev.expire_short_wait();
    rig.settle("合併發布");
    let release = || SessionRequest::Release { source: "agent:a".into(), reason: PyValue::Null };
    let resp = rig.request(release());
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    rig.wait_state("RELEASED");
    let before = rx_rows(&rig).len();
    let resp = rig.request(SessionRequest::DeviceAttach { force: false });
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    rig.settle("重新 attach，板端沉默");
    assert_eq!(rx_rows(&rig).len(), before, "前置：新連線沒有任何 RX");
    let resp = rig.request(release());
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    rig.wait_state("RELEASED");
    let waited: Vec<_> = rig.stderr_lines().into_iter().filter(|l| l.contains("RX drain barrier")).collect();
    assert!(waited.is_empty(), "收尾不得等到期限：{waited:?}");
}

// ---------------------------------------------------------------- 判定以到達時間為準（K6）

/// 開機判定期間的 session：banner 已到、quiet 生效中。
fn quiet_rig() -> ActorRig {
    let rig = ready_rig();
    rig.inject_rx(b"U-Boot 2024.01\r\n");
    assert!(rig.fence.with(|f| f.quiet_active), "banner 應立即使 quiet 生效");
    rig.settle("quiet 生效");
    rig.clock.advance_now(Duration::from_secs(1));
    rig
}

#[test]
fn boot_evidence_ends_the_hold_even_when_split_across_chunks() {
    let rig = ready_rig();
    hold(&rig, b"x\r\n", &[b"U-Bo"], 4 * MS);
    rig.clock.advance_now(4 * MS);
    rig.inject_rx(b"ot 2024.01\r\n");
    assert_eq!(rig.rx.held_rx_len_for_test(), 0);
    assert!(rig.fence.with(|f| f.quiet_active), "banner 湊齊的那一刻 quiet 即生效");

    let rig = quiet_rig();
    hold(&rig, b"[ 1.0] init\r\n", &[b"[ 1.1] up\r\n", b"root@t"], 4 * MS);
    rig.inject_rx(b":/# ");
    assert_eq!(rig.rx.held_rx_len_for_test(), 0);
    assert!(!rig.fence.with(|f| f.quiet_active), "prompt 湊齊的那一刻 quiet 即解除");
}

/// 逐段清理文字：後一段開頭的退格沒有字元可刪，不得刪掉前一段已收到的字元。
#[test]
fn boot_judgement_keeps_the_boundary_of_every_read() {
    // 逐段清理得到 `U-B`＋`oot`：湊成 banner。
    let rig = ready_rig();
    hold(&rig, b"x\r\n", &[b"U-B"], 4 * MS);
    rig.inject_rx(b"\x08oot 2024.01\r\n");
    assert!(rig.fence.with(|f| f.quiet_active), "banner 湊齊的那一刻 quiet 即生效");
    assert_eq!(rig.rx.held_rx_len_for_test(), 0);

    // 逐段清理得到 `U-BX`＋`oot`：不是 banner。窗口到期與 RPC 取走兩條路都要相同。
    for by_rpc in [false, true] {
        let rig = ready_rig();
        hold(&rig, b"x\r\n", &[b"U-BX", b"\x08oot 2024.01\r\n"], 4 * MS);
        if by_rpc {
            let _ = rig.get_state();
        } else {
            rig.dev.expire_short_wait();
        }
        rig.settle("保留的內容已處理");
        assert_eq!(rig.rx.held_rx_len_for_test(), 0);
        assert!(!rig.fence.with(|f| f.quiet_active), "不得誤判開機（by_rpc={by_rpc}）");
    }
}

/// 同一組切段逐段發布與合併發布，每段之後的開機判定、RX 視窗文字與 WAL 位元組都相同。
#[test]
fn merged_and_immediate_rx_give_the_same_result_for_any_split() {
    let run = |short_waits: bool, in_quiet: bool, chunks: &[&[u8]]| {
        let rig = ActorRig::new(SHELL_PROFILE);
        if short_waits {
            rig.dev.script_short_waits();
        }
        let rig = rig.ready();
        rig.settle("READY 之後");
        if in_quiet {
            rig.inject_rx(b"U-Boot 2024.01\r\n");
        }
        rig.clock.advance_now(Duration::from_secs(1));
        let (rows, text) = (rx_rows(&rig).len(), rig.rx.snapshot_len());
        let quiet: Vec<bool> = chunks
            .iter()
            .map(|chunk| {
                rig.inject_rx(chunk);
                rig.clock.advance_now(MS);
                rig.fence.with(|f| f.quiet_active)
            })
            .collect();
        if short_waits {
            rig.dev.expire_short_wait();
            rig.settle("窗口到期");
        }
        let rows = rx_rows(&rig).split_off(rows);
        (quiet, rig.rx.text_from(text), rows.concat(), rows.len())
    };
    let cases: [(&str, bool, &[&[u8]]); 9] = [
        ("退格湊成 banner", false, &[b"x\r\n", b"U-B", b"\x08oot 1\r\n"]),
        ("退格刪不到前一段", false, &[b"x\r\n", b"U-BX", b"\x08", b"oot 1\r\n"]),
        ("切開的 ANSI", false, &[b"x\r\n", b"U-\x1b[", b"1mBoot 1\r\n"]),
        ("切開的 UTF-8", false, &[b"x\r\n", b"\xe4\xb8", b"\xad\xe6", b"\x96\x87\r\n"]),
        ("切開的 CRLF", false, &[b"x\r\n", b"a\r", b"\nb\r", b"\r\n"]),
        ("靜默中退格刪不到前一段", true, &[b"x\r\n", b"Z", b"\x08root@t:/# "]),
        ("靜默中切開的 ANSI", true, &[b"x\r\n", b"root@t\x1b[", b"0m:/# "]),
        ("靜默中湊成 prompt", true, &[b"x\r\n", b"root", b"@t:/", b"# "]),
        ("靜默中再次開機", true, &[b"x\r\n", b"U-B", b"\x08oot 2\r\n"]),
    ];
    for (what, in_quiet, chunks) in cases {
        let plain = run(false, in_quiet, chunks);
        let merged = run(true, in_quiet, chunks);
        assert_eq!(plain.3, chunks.len(), "{what}：對照組逐段發布");
        assert!(merged.3 < plain.3, "{what}：前置：確實合併過");
        assert_eq!((merged.0, merged.1, merged.2), (plain.0, plain.1, plain.2), "{what}");
    }
}

/// 開機判定只搜尋新內容與它前面的一小段：任何切點都要找得到 banner，尾段與逐字元取最後 256 字元相同。
#[test]
fn banner_is_found_at_every_split_after_any_tail() {
    let profile = profile_of(SHELL_PROFILE);
    for pattern in sw_core::quiet_gate::BOOT_BANNER_PATTERNS {
        for filler in ["", "x", &"log ".repeat(80), &"開機".repeat(140), &format!("{}中", "a".repeat(255))] {
            for split in 1..pattern.len() {
                let mut quiet = QuietState::default();
                let head = format!("{filler}{}", &pattern[..split]);
                assert_eq!(quiet.on_rx_text(&head, &profile, 1), QuietTransition::None);
                let skip = head.chars().count().saturating_sub(256);
                assert_eq!(quiet.boot_banner_tail, head.chars().skip(skip).collect::<String>());
                assert_eq!(quiet.on_rx_text(&pattern[split..], &profile, 2), QuietTransition::Armed, "{pattern:?} 切在 {split}");
            }
            // 一次一個字元。
            let mut quiet = QuietState::default();
            quiet.on_rx_text(filler, &profile, 1);
            let steps: Vec<_> = pattern.chars().map(|c| quiet.on_rx_text(&c.to_string(), &profile, 2)).collect();
            let armed = steps.iter().position(|step| *step == QuietTransition::Armed);
            assert_eq!(armed, Some(steps.len() - 1), "{pattern:?} 逐字元到達");
        }
    }
}

#[test]
fn boot_log_merges_during_quiet() {
    let rig = quiet_rig();
    let before = rx_rows(&rig).len();
    hold(&rig, b"[ 1.0] a\r\n", &[b"[ 1.1] b\r\n", b"[ 1.2] c\r\n"], 4 * MS);
    rig.dev.expire_short_wait();
    rig.settle("窗口到期");
    assert_eq!(rx_rows(&rig).len(), before + 2);
    assert!(rig.fence.with(|f| f.quiet_active));
}

#[test]
fn deadlines_count_from_the_arrival_of_held_rx() {
    // quiet（180 秒）結束後的自動重探另要求 RX 靜默滿 3 秒。第一段在 quiet 結束前 1 秒到達，所以期限由靜默決定；
    // 第二段在第一段之後 10 ms 到達並保留。
    let rig = quiet_rig();
    rig.clock.advance_now(Duration::from_secs(178));
    rig.inject_rx(b"tail1\r\n");
    let sent = rig.dev.tx_len();
    rig.clock.advance_now(10 * MS);
    rig.inject_rx(b"tail2\r\n");
    assert_eq!(rig.rx.held_rx_len_for_test(), 7);

    // 第一段起算已滿 3 秒、第二段起算還差 5 ms：期限到了先處理保留的 RX，不得提前重探。
    rig.clock.advance(Duration::from_secs(3) - 5 * MS);
    rig.settle("第一段起算的期限");
    assert_eq!(rig.rx.held_rx_len_for_test(), 0, "期限事件之前先處理保留的 RX");
    assert_eq!(rig.dev.tx_len(), sent, "靜默以最後一段的到達時間起算");

    // 以到達時間起算滿 3 秒即重探；若以處理時間起算，這裡還差將近 3 秒。
    rig.clock.advance(6 * MS);
    rig.settle("第二段起算的期限");
    assert!(rig.dev.tx_len() > sent, "處理得晚不得延後期限");
}

// ---------------------------------------------------------------- console

#[test]
fn attached_console_gets_every_chunk_at_once() {
    let rig = ActorRig::c6_counting_rig(None);
    rig.dev.script_short_waits();
    let rig = rig.ready();
    rig.c6_holders(false);
    // 第一段讓 hub 確認目前沒有人在看。
    rig.inject_rx(b"warmup");
    rig.clock.advance(Duration::from_secs(1));
    rig.settle("hub 已確認沒有人在看");
    hold(&rig, b"old1 ", &[b"old2 "], 4 * MS);

    let console = rig.attach_pty_console("viewer");
    rig.settle("console 已接上");
    let seen = console.written_len();
    for chunk in [b"n1", b"n2", b"n3"] {
        rig.inject_rx(chunk);
        assert_eq!(rig.rx.held_rx_len_for_test(), 0, "有 console 時不得保留");
    }
    let written = console.written();
    assert_eq!(&written[seen..], b"n1n2n3");
    assert!(!written.windows(4).any(|w| w == b"old2"), "接上之前到達的 RX 不屬於新 console");
}

#[test]
fn tcp_client_boundary_covers_held_rx() {
    let hub = hub::HubHarness::tcp("COM0");
    hub.hub.cmd.try_send(sw_core::human_console::hub::HubCmd::StartListener).unwrap();
    hub.settle();
    let port = ReaderRig::with(Some(hub.hub.tap()), Vec::new(), 16);
    port.push(b"seed");
    hub.settle();
    port.grant();
    port.clock.advance_now(4 * MS);
    port.push(b"before-accept");
    assert_eq!(port.rx.held_rx_len_for_test(), 13, "還沒有人連上時保留");

    // accept 由 hub 執行緒處理，不經 actor：取界線之前先發布保留的 RX。
    let client = hub.fake.connect();
    hub.settle();
    assert_eq!(port.rx.held_rx_len_for_test(), 0);
    // 即使 actor 又發了許可（它還沒處理到連線事件），hub 已知道有人在看就不保留。
    port.grant();
    port.push(b"after-accept");
    assert_eq!(port.rx.held_rx_len_for_test(), 0, "連上之後逐段立即發布");
    hub.settle();
    let written = client.written();
    assert!(written.ends_with(b"after-accept"));
    assert!(!written.windows(13).any(|w| w == b"before-accept"), "連上之前到達的 RX 不回放");
    port.stop();
}

// ---------------------------------------------------------------- reader 端（不經 actor）

/// 一份 WAL 與它的時鐘；多個 COM 可以共用，同正式的 daemon。
#[derive(Clone)]
struct Disk {
    clock: Arc<FakeClock>,
    fs: Arc<FakeWalFs>,
    wal: Arc<WalWriter>,
}

impl Disk {
    fn new() -> Disk {
        Self::rotating_at(1 << 26)
    }

    fn rotating_at(rotate_bytes: u64) -> Disk {
        let clock = FakeClock::at(1_000_000_000, 0);
        let fs = FakeWalFs::new();
        let config = WalConfig { dir: "/w".into(), rotate_bytes };
        let wal = Arc::new(WalWriter::open(config, fs.clone(), clock.clone()));
        Disk { clock, fs, wal }
    }

    fn append(&self, com: &str, dir: &str, payload: &[u8]) {
        let appended = self.wal.append(WalAppendReq {
            com,
            dir,
            source: "agent:a",
            payload,
            cmd_id: None,
            loss_flag: false,
            meta: None,
        });
        assert!(appended.ok);
    }

    /// 檔內每一列的 COM、方向與內容，依檔案順序；`seq` 一定遞增。
    fn rows_at(&self, path: &std::path::Path) -> Vec<(String, String, Vec<u8>)> {
        let text = String::from_utf8(self.fs.contents(path).unwrap_or_default()).unwrap();
        let mut last = i64::MIN;
        text.lines()
            .map(|line| {
                let PyValue::Dict(row) = loads(line).unwrap() else { panic!("{line}") };
                let seq = row.get("seq").and_then(|v| v.as_i64()).unwrap();
                assert!(seq > last, "seq 應遞增：{text}");
                last = seq;
                let com = row.get("com").and_then(|v| v.as_str()).unwrap_or_default().to_string();
                (com, dir(&row).to_string(), payload(&row))
            })
            .collect()
    }

    /// 兩個 COM 的前置 `seed` 之後的內容。
    fn rows(&self) -> Vec<(String, String, Vec<u8>)> {
        self.rows_at(&self.wal.wal_path()).into_iter().filter(|row| row.2 != b"seed").collect()
    }
}

fn row(com: &str, dir: &str, payload: &[u8]) -> (String, String, Vec<u8>) {
    (com.to_string(), dir.to_string(), payload.to_vec())
}

struct ReaderRig {
    epoch: u64,
    dev: FakeDevice,
    waker: Arc<dyn IoWaker>,
    clock: Arc<FakeClock>,
    wal: Arc<WalWriter>,
    fs: Arc<FakeWalFs>,
    rx: Arc<RxShared>,
    data: sw_core::mailbox::DataReceiver,
    data_tx: sw_core::mailbox::DataSender,
    control: sw_core::mailbox::ControlReceiver,
    stop: Arc<AtomicBool>,
    worker: std::thread::JoinHandle<ReaderExit>,
    _keep: (Arc<FakeSerialBackend>, sw_pal::traits::CloseToken),
}

const EPOCH: u64 = 7;

impl ReaderRig {
    fn new() -> ReaderRig {
        Self::with(None, Vec::new(), 16)
    }

    fn with(
        hub: Option<sw_core::human_console::hub::HubTap>,
        observers: Vec<Arc<dyn RxObserver>>,
        lane: usize,
    ) -> ReaderRig {
        Self::open(hub, observers, lane, true)
    }

    fn open(
        hub: Option<sw_core::human_console::hub::HubTap>,
        observers: Vec<Arc<dyn RxObserver>>,
        lane: usize,
        short_waits: bool,
    ) -> ReaderRig {
        Self::connect(hub, observers, lane, short_waits, RxShared::new(4096, 0), EPOCH, "COM0", Disk::new())
    }

    /// 共用同一份 WAL 的另一個 COM；已許可合併。
    fn on_disk(disk: &Disk, com: &str) -> ReaderRig {
        Self::connect(None, Vec::new(), 16, true, RxShared::new(4096, 0), EPOCH, com, disk.clone()).primed()
    }

    /// 同一個 session 的下一次連線：沿用 RX 視窗，換新的裝置 handle、reader 與 epoch。
    fn reconnect(self) -> (ReaderExit, ReaderRig) {
        let (rx, epoch) = (self.rx.clone(), self.epoch + 1);
        (self.stop(), Self::connect(None, Vec::new(), 16, true, rx, epoch, "COM0", Disk::new()))
    }

    #[allow(clippy::too_many_arguments)]
    fn connect(
        hub: Option<sw_core::human_console::hub::HubTap>,
        observers: Vec<Arc<dyn RxObserver>>,
        lane: usize,
        short_waits: bool,
        rx: Arc<RxShared>,
        epoch: u64,
        com: &str,
        Disk { clock, fs, wal }: Disk,
    ) -> ReaderRig {
        let backend = FakeSerialBackend::new();
        let dev = backend.add_device("/dev/f");
        if short_waits {
            dev.script_short_waits();
        }
        let handle = backend
            .open_exclusive(
                &DevicePath("/dev/f".into()),
                &SerialConfig::from_uart_profile(115200, 8, "N", 1, "none", false),
            )
            .unwrap();
        let (reader, _writer, waker, close) = handle.split();
        let (data_tx, data) = sw_core::mailbox::data_channel(lane);
        let (control_tx, control) = sw_core::mailbox::control_channel(16);
        rx.install_reader_drain_for_test(epoch, waker.clone());
        let stop = Arc::new(AtomicBool::new(false));
        let worker = spawn_reader_observed(
            reader,
            ReaderCtx {
                com: com.into(),
                epoch,
                wal: wal.clone(),
                rx: rx.clone(),
                sentinel: None,
                data: data_tx.clone(),
                control: control_tx,
                clock: clock.clone(),
                hub,
            },
            stop.clone(),
            observers,
        );
        ReaderRig { epoch, dev, waker, clock, wal, fs, rx, data, data_tx, control, stop, worker, _keep: (backend, close) }
    }

    fn settle(&self) {
        self.clock.settle("reader 靜止");
    }

    fn push(&self, bytes: &[u8]) {
        self.settle();
        self.dev.push_rx(bytes);
        self.settle();
    }

    /// 許可合併，視同 actor 已處理到目前為止的 RX。
    fn grant(&self) {
        let template = profile_of(SHELL_PROFILE).template;
        self.rx.permit_rx_hold_for_test(self.rx.watermark(), &QuietState::default(), &template);
    }

    /// 送出一段讓「最近發布過」成立，取走事件並許可合併。
    fn primed(self) -> ReaderRig {
        self.push(b"seed");
        assert!(self.data.try_recv().is_ok());
        self.grant();
        self.clock.advance_now(4 * MS);
        self
    }

    fn rows(&self) -> Vec<Vec<u8>> {
        String::from_utf8(self.fs.contents(&self.wal.wal_path()).unwrap_or_default())
            .unwrap()
            .lines()
            .map(|line| match loads(line).unwrap() {
                PyValue::Dict(row) => payload(&row),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    fn events(&self) -> Vec<Vec<u8>> {
        std::iter::from_fn(|| self.data.try_recv().ok()).map(|e| event_bytes(&e)).collect()
    }

    fn stop(self) -> ReaderExit {
        self.stop.store(true, Ordering::Release);
        self.waker.wake();
        self.worker.join().unwrap()
    }
}

fn event_bytes(event: &DataEvent) -> Vec<u8> {
    match event {
        DataEvent::UartRxChunk { bytes, .. } | DataEvent::UartRxMerged { bytes, .. } => bytes.clone(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn both_orders_of_hold_and_revoke_leave_nothing_behind() {
    // 先收回許可、後到資料：立即發布。
    let port = ReaderRig::new().primed();
    assert!(port.rx.settle_held_rx_for_test().is_none());
    port.push(b"late");
    assert_eq!(port.rx.held_rx_len_for_test(), 0);
    assert_eq!(port.events(), [b"late".to_vec()]);
    port.stop();

    // 先保留、後收回許可：由收回的一方取得，WAL 與視窗在返回前已寫入，不需要 reader 醒來。
    let port = ReaderRig::new().primed();
    port.push(b"early");
    assert_eq!(port.rx.held_rx_len_for_test(), 5);
    port.dev.hold_rx_reads();
    let event = port.rx.settle_held_rx_for_test().expect("保留的 RX 交給收回許可的一方");
    assert_eq!(event_bytes(&event), b"early");
    assert_eq!(port.rows().last().unwrap(), b"early");
    assert!(port.rx.text_from(0).ends_with("early"));
    assert!(port.events().is_empty(), "不得重複送進 data lane");
    port.dev.release_rx_reads();
    port.stop();
}

#[test]
fn nothing_is_held_until_the_actor_has_caught_up() {
    let port = ReaderRig::new();
    port.push(b"one");
    let behind = (EPOCH, port.rx.watermark().1 - 1);
    let template = profile_of(SHELL_PROFILE).template;
    port.rx.permit_rx_hold_for_test(behind, &QuietState::default(), &template);
    port.push(b"two");
    assert_eq!(port.rx.held_rx_len_for_test(), 0, "actor 的開機判定狀態還不含前一段");
    // 其他連線的許可也不算。
    port.rx.permit_rx_hold_for_test((EPOCH - 1, u64::MAX), &QuietState::default(), &template);
    port.push(b"three");
    assert_eq!(port.rx.held_rx_len_for_test(), 0);
    port.stop();
}

#[test]
fn a_renewed_permit_does_not_forget_what_is_already_held() {
    // actor 空手醒來時會在不收回許可的情況下再發一次；開機判定仍要含已保留的內容。
    let port = ReaderRig::new().primed();
    port.push(b"U-Bo");
    port.grant();
    port.push(b"ot 2024.01\r\n");
    assert_eq!(port.rx.held_rx_len_for_test(), 0, "湊成 banner 的那一段立即發布");
    port.stop();
}

#[test]
fn reader_without_short_wait_support_never_merges() {
    let port = ReaderRig::open(None, Vec::new(), 16, false).primed();
    port.push(b"w1");
    port.push(b"w2");
    assert_eq!(port.rows(), [b"seed".to_vec(), b"w1".to_vec(), b"w2".to_vec()], "Windows 維持逐段處理");
    port.stop();
}

#[test]
fn a_new_connection_starts_without_the_previous_ones_progress() {
    let port = ReaderRig::new().primed();
    port.push(b"merged");
    port.dev.expire_short_wait();
    port.settle();
    assert_eq!(port.events(), [b"merged".to_vec()], "前一次連線確實合併發布過");
    let (exit, port) = port.reconnect();
    assert!(exit.rx_seq > 0);
    port.settle();
    assert_eq!(port.rx.rx_hold_progress_for_test(), (0, 0), "新連線還沒有任何合併發布");

    // 板端沒有任何輸出：結束時不得帶著前一次連線的序號，否則收尾會等一筆永遠不會到的 RX。
    let (silent, port) = port.reconnect();
    assert_eq!(silent.rx_seq, 0);
    // 之後的連線照常合併。
    let port = port.primed();
    port.push(b"again");
    assert_eq!(port.rx.held_rx_len_for_test(), 5);
    port.dev.expire_short_wait();
    port.settle();
    assert_eq!(port.events(), [b"again".to_vec()]);
    port.stop();
}

#[test]
fn open_password_window_never_merges() {
    // 密碼回顯窗口開啟：沒有被遮罩的換行也要立即送到，console 是否還在都一樣。
    let port = ReaderRig::new().primed();
    port.rx.open_human_secret_window_for_test(EPOCH);
    port.push(b"\r\n");
    assert_eq!(port.rx.held_rx_len_for_test(), 0);
    assert_eq!(port.rows().last().unwrap(), b"\r\n");
    port.stop();

    // 板端正在等密碼。
    let port = ReaderRig::new().primed();
    let regex = sw_proto::pyre::compile("Password: $", Default::default()).unwrap();
    port.rx.set_password_prompt_matcher(Some(Arc::new(regex)), None);
    port.push(b"Password: ");
    assert_eq!(port.rx.held_rx_len_for_test(), 0, "密碼提示立即送到");
    assert_eq!(port.rows().last().unwrap(), b"Password: ");
    let _ = port.events();
    port.grant();
    port.push(b"\r\nwelcome\r\n");
    assert!(port.rx.held_rx_len_for_test() > 0, "提示結束後恢復合併");
    port.stop();
}

#[test]
fn stop_eof_and_read_error_publish_held_rx_first() {
    let port = ReaderRig::new().primed();
    port.push(b"at-stop");
    let (rows, wal) = (port.fs.clone(), port.wal.clone());
    let exit = port.stop();
    assert!(String::from_utf8(rows.contents(&wal.wal_path()).unwrap()).unwrap().lines().count() == 2);
    assert!(exit.unrecorded.is_empty());

    let order = Arc::new(ErrorOrder::default());
    let port = ReaderRig::with(None, vec![order.clone()], 16).primed();
    *order.control.lock().unwrap() = Some(port.control.clone());
    port.push(b"at-error");
    port.dev.remove();
    port.settle();
    assert_eq!(port.rows().last().unwrap(), b"at-error");
    assert!(matches!(port.control.try_recv(), Ok(ControlEvent::UartIoError { .. })));
    assert_eq!(port.events(), [b"at-error".to_vec()]);
    assert_eq!(*order.reported_first.lock().unwrap(), [false], "發布保留的 RX 時還沒有回報錯誤");
    port.stop();
}

/// 記下每次發布保留的 RX 時，reader 是否已先回報了錯誤。
#[derive(Default)]
struct ErrorOrder {
    control: Mutex<Option<sw_core::mailbox::ControlReceiver>>,
    reported_first: Mutex<Vec<bool>>,
}

impl RxObserver for ErrorOrder {
    fn on_rx(&self, _com: &str, _data: &[u8], _wal_seq: u64) {}
    fn needs_immediate_rx(&self, _com: &str) -> bool {
        false
    }
    fn on_held_rx(&self, _com: &str, _data: &[u8], _wal_seq: u64) {
        let reported = self.control.lock().unwrap().as_ref().is_some_and(|control| !control.is_empty());
        self.reported_first.lock().unwrap().push(reported);
    }
}

#[test]
fn full_data_lane_hands_the_event_back_to_the_reader_in_order() {
    let port = ReaderRig::with(None, Vec::new(), 1).primed();
    port.push(b"held");
    // data lane 在保留期間被其他事件占滿。
    let (reply, _barrier) = crossbeam_channel::bounded(1);
    port.data_tx.try_send(DataEvent::TestBarrier { reply }).unwrap();
    port.rx.flush_held_rx_for_test();
    assert_eq!(port.rows().last().unwrap(), b"held", "WAL 不受 data lane 影響");
    assert!(matches!(port.data.try_recv(), Ok(DataEvent::TestBarrier { .. })));
    port.settle();
    assert_eq!(port.events(), [b"held".to_vec()], "騰出空位後由 reader 交付，不必等下一段 RX");
    port.push(b"next");
    assert_eq!(port.events(), [b"next".to_vec()]);
    port.stop();
}

#[test]
fn wal_failure_of_held_rx_is_reported_as_a_gap() {
    let port = ReaderRig::new().primed();
    port.push(b"lost");
    port.fs.fail_next_writes(
        &port.wal.wal_path(),
        2,
        sw_pal::PalError::plain(sw_pal::PalErrorKind::Io, "注入 WAL 寫入失敗"),
    );
    port.dev.expire_short_wait();
    port.settle();
    let exit = port.stop();
    assert!(exit.unrecorded.iter().any(|gap| gap.dir == "RX" && gap.len == 4), "{:?}", exit.unrecorded);
}

// ---------------------------------------------------------------- 共用 WAL 的先後（K4）

#[test]
fn another_writer_never_gets_ahead_of_rx_that_arrived_first() {
    let disk = Disk::new();
    let [a, b] = ["COM0", "COM1"].map(|com| ReaderRig::on_disk(&disk, com));
    // 另一個 COM 的 TX、不屬於任何 session 的 META、另一個 COM 逐段發布的 RX。
    a.push(b"A1");
    disk.append("COM1", "TX", b"tx");
    a.push(b"A2");
    disk.append("", "META", b"");
    a.push(b"A3");
    let large = vec![b'x'; RX_HOLD_CHUNK_MAX + 1];
    b.push(&large);
    assert_eq!(a.rx.held_rx_len_for_test(), 6, "寫入 WAL 不必提早喚醒 actor");
    let expected = [
        row("COM0", "RX", b"A1"),
        row("COM1", "TX", b"tx"),
        row("COM0", "RX", b"A2"),
        row("", "META", b""),
        row("COM0", "RX", b"A3"),
        row("COM1", "RX", &large),
    ];
    assert_eq!(disk.rows(), expected);

    a.dev.expire_short_wait();
    a.settle();
    assert_eq!(disk.rows(), expected, "窗口到期不重複寫入");
    assert_eq!(a.events(), [b"A1A2A3".to_vec()], "actor 仍只處理一次、內容完整");
    a.stop();
    b.stop();
}

#[test]
fn rx_of_two_coms_keeps_the_arrival_order() {
    let disk = Disk::new();
    let [a, b] = ["COM0", "COM1"].map(|com| ReaderRig::on_disk(&disk, com));
    a.push(b"A1");
    b.push(b"B1");
    disk.clock.advance_now(MS);
    a.push(b"A2");
    a.push(b"A3");
    b.push(b"B2");
    // 後到的先到期。
    b.dev.expire_short_wait();
    b.settle();
    a.dev.expire_short_wait();
    a.settle();
    assert_eq!(
        disk.rows(),
        [
            row("COM0", "RX", b"A1"),
            row("COM1", "RX", b"B1"),
            row("COM0", "RX", b"A2A3"),
            row("COM1", "RX", b"B2"),
        ]
    );
    let Ok(DataEvent::UartRxMerged { segments, bytes, .. }) = a.data.try_recv() else { panic!("應為合併事件") };
    assert_eq!(bytes, b"A1A2A3");
    // 兩個 seed 為 1、2；每一段對應到它實際寫入的那一列。
    let rows: Vec<_> = segments.iter().map(|segment| (segment.end, segment.wal_seq)).collect();
    assert_eq!(rows, [(2, 3), (4, 5), (6, 5)]);
    let first = segments[0].received_at;
    let later: Vec<_> = segments.iter().map(|segment| segment.received_at - first).collect();
    assert_eq!(later, [0, 1_000_000, 1_000_000], "各段保留自己的到達時間");
    assert_eq!(b.events(), [b"B1B2".to_vec()]);
    a.stop();
    b.stop();
}

#[test]
fn reset_and_shutdown_keep_rx_that_arrived_before_them() {
    let disk = Disk::new();
    let a = ReaderRig::on_disk(&disk, "COM0");
    a.push(b"old");
    let reset = disk.wal.reset().unwrap();
    let mut archive = disk.wal.wal_path().into_os_string();
    archive.push(format!(".{}", reset.rotated_suffix));
    let archived = disk.rows_at(std::path::Path::new(&archive));
    assert_eq!(archived.last(), Some(&row("COM0", "RX", b"old")), "先到的 RX 進歸檔檔");
    assert_eq!(reset.previous_seq, archived.len() as u64);
    a.push(b"new");
    assert_eq!(a.rx.held_rx_len_for_test(), 6);
    disk.wal.shutdown().unwrap();
    assert_eq!(disk.rows(), [row("COM0", "RX", b"new")], "關閉前寫入");
    let exit = a.stop();
    assert!(exit.unrecorded.is_empty(), "{:?}", exit.unrecorded);
}

#[test]
fn delayed_rotation_does_not_write_its_mark_before_earlier_rx() {
    // 輪替遇暫時性失敗而延後；RX 保留期間由 `tick` 補做。門檻大於一列、小於兩列。
    let disk = Disk::rotating_at(300);
    let a = ReaderRig::on_disk(&disk, "COM0");
    let busy = sw_pal::PalError::io(13, "[Errno 13] Permission denied");
    disk.append("COM0", "META", b"");
    disk.fs.fail_next_renames(1, busy);
    disk.append("COM0", "META", b"");
    assert!(disk.wal.has_maintenance(), "前置：輪替已延後");
    a.push(b"early");
    assert_eq!(a.rx.held_rx_len_for_test(), 5);
    disk.clock.advance_now(11 * MS);
    assert!(!disk.wal.tick());
    assert!(!disk.wal.has_maintenance(), "輪替已完成");
    assert_eq!(disk.rows(), [row("COM0", "RX", b"early")]);
    a.stop();
    assert_eq!(disk.rows(), [row("COM0", "RX", b"early")], "不重複寫入");
}

#[test]
fn loss_written_by_another_com_is_reported_by_the_owner_once() {
    let disk = Disk::new();
    let [a, b] = ["COM0", "COM1"].map(|com| ReaderRig::on_disk(&disk, com));
    a.push(b"lost");
    let error = sw_pal::PalError::plain(sw_pal::PalErrorKind::Io, "注入 WAL 寫入失敗");
    disk.fs.fail_next_writes(&disk.wal.wal_path(), 2, error);
    disk.append("COM1", "TX", b"tx");
    a.push(b"kept");
    let lost = |exit: ReaderExit| exit.unrecorded.iter().map(|gap| (gap.dir, gap.len)).collect::<Vec<_>>();
    assert_eq!(lost(a.stop()), [("RX", 4)]);
    assert_eq!(lost(b.stop()), []);
    assert_eq!(disk.rows(), [row("COM1", "TX", b"tx"), row("COM0", "RX", b"kept")]);
}

// ---------------------------------------------------------------- 事件規則

#[derive(Default)]
struct Switch {
    immediate: AtomicBool,
    live: Mutex<Vec<Vec<u8>>>,
    held: Mutex<Vec<Vec<u8>>>,
}

impl RxObserver for Switch {
    fn on_rx(&self, _com: &str, data: &[u8], _wal_seq: u64) {
        self.live.lock().unwrap().push(data.to_vec());
    }
    fn needs_immediate_rx(&self, _com: &str) -> bool {
        self.immediate.load(Ordering::SeqCst)
    }
    fn on_held_rx(&self, _com: &str, data: &[u8], _wal_seq: u64) {
        self.held.lock().unwrap().push(data.to_vec());
    }
}

#[test]
fn enabling_a_rule_mid_hold_applies_only_to_later_rx() {
    let rule = Arc::new(Switch::default());
    let port = ReaderRig::with(None, vec![rule.clone()], 16).primed();
    port.push(b"old\n");
    assert_eq!(port.rx.held_rx_len_for_test(), 4);
    rule.immediate.store(true, Ordering::SeqCst);
    port.push(b"new\n");
    assert_eq!(*rule.held.lock().unwrap(), [b"old\n".to_vec()], "啟用之前到達的不比對");
    assert_eq!(rule.live.lock().unwrap().last().unwrap(), b"new\n");
    assert_eq!(port.rows().last().unwrap(), b"new\n", "啟用之後逐段立即發布");
    port.stop();
}

// ---------------------------------------------------------------- data lane 的先後（final-bugs3 P1）
//
// console 的輸入、斷線、輸入屏障與 RX 走同一條 data lane。actor 處理別的事件之前要先處理已合併發布的 RX，這時：
//
// | actor 取出的事件 | data lane 內其後 | 保留中（尚未進 lane）的 RX | 處理順序 |
// |---|---|---|---|
// | RX | 任意 | — | 立即處理 |
// | console 事件 A | B、合併 RX | — | A、B、合併 RX：與 lane 相同 |
// | console 事件 A | — | 有 | 保留的 RX、A（RX 沒有進過 lane） |
// | 控制事件（RPC、timer、停止） | A、B、合併 RX | — | A、B、合併 RX、控制事件 |
// | console 連上 | 任意、合併 RX | — | 連上、lane 內容：與沒有合併 RX 時相同，control lane 先於 data lane |
// | console 連上 | — | 有 | 保留的 RX、連上 |

/// data lane 上的一筆 console 事件。
#[derive(Clone, Copy, Debug)]
enum Ev {
    /// 沒有登記的 client 送來的輸入：actor 記一行警告，警告的先後就是處理的先後。
    In(&'static str),
    /// 輸入屏障帶回的丟棄紀錄，同樣記一行警告。
    Barrier(&'static str),
    Gone(&'static str),
}

fn input(rig: &ActorRig, client_id: &str, bytes: &[u8]) -> DataEvent {
    DataEvent::ConsoleInputBytes {
        client_id: client_id.into(),
        client_lifetime: 1,
        input_epoch: rig.fence.with(|f| f.input_epoch),
        bytes: bytes.to_vec(),
    }
}

fn gone(client_id: &str) -> DataEvent {
    DataEvent::ConsoleDisconnected { client_id: client_id.into(), client_lifetime: 1 }
}

fn connected(client_id: &str) -> ControlEvent {
    ControlEvent::ConsoleConnected {
        client_id: client_id.into(),
        client_lifetime: 1,
        label: "127.0.0.1:50000".into(),
        vtty: "127.0.0.1:50000".into(),
        kind: ConsoleTransportKind::TcpTelnet,
        close_gen: 0,
    }
}

impl Ev {
    fn build(self, rig: &ActorRig) -> DataEvent {
        match self {
            Ev::In(id) => input(rig, id, b"k"),
            Ev::Gone(id) => gone(id),
            Ev::Barrier(id) => DataEvent::ConsoleInputBarrier {
                token: u64::MAX,
                dropped: vec![BarrierDrop {
                    client_id: id.into(),
                    client_lifetime: 1,
                    input_epoch: rig.fence.with(|f| f.input_epoch),
                    bytes: 1,
                }],
            },
        }
    }
}

/// `trigger` 讓保留的 RX 發布；發布已開始、還沒送進 data lane 時執行 `during`，合併 RX 因此一定排在 `during` 送出的事件
/// 之後。此時 actor 可能已取出第一筆而停在收回許可，也可能還沒取：兩種交錯的處理順序必須相同。
fn while_publishing(rig: &ActorRig, trigger: impl FnOnce(), during: impl FnOnce()) {
    let pause = rig.pause_next_wal_write_for_test();
    trigger();
    assert!(pause.wait_paused(Duration::from_secs(10)), "保留的 RX 應開始發布");
    during();
    pause.release();
    rig.settle("合併 RX 與排在它前面的事件都已處理");
}

/// 直接許可合併：ActorRig 沒有「沒人開著的 primary PTY」（產品中唯一允許合併的 console），以一般 console 代替。
fn grant(rig: &ActorRig) {
    let template = profile_of(SHELL_PROFILE).template;
    rig.rx.permit_rx_hold_for_test(rig.rx.watermark(), &QuietState::default(), &template);
}

/// 依處理先後列出被丟棄的 console 輸入：`client_id:reason`。
fn dropped_inputs(rig: &ActorRig) -> Vec<String> {
    let field = |line: &str, key: &str| {
        line.split_whitespace().find_map(|word| word.strip_prefix(key)).unwrap_or_default().to_string()
    };
    rig.stderr_lines()
        .iter()
        .filter(|line| line.contains("console 輸入因上下文失效丟棄"))
        .map(|line| format!("{}:{}", field(line, "client_id="), field(line, "reason=")))
        .collect()
}

/// RX 是湊成開機 banner 的最後一段：它處理完之後，先前世代的輸入會改以 `stale_epoch` 丟棄，因此也看得出 RX 的位置。
#[test]
fn console_events_ahead_of_merged_rx_keep_their_lane_order() {
    use Ev::*;
    let cases: [(&[Ev], &[&str]); 5] = [
        (&[In("a"), In("b")], &["a:unknown_client", "b:unknown_client"]),
        (&[In("a"), Barrier("b"), In("c")], &["a:unknown_client", "b:release", "c:unknown_client"]),
        (&[Barrier("a"), In("b"), In("c")], &["a:release", "b:unknown_client", "c:unknown_client"]),
        (&[In("a"), Gone("x"), In("b")], &["a:unknown_client", "b:unknown_client"]),
        (&[Gone("x"), In("a"), In("b")], &["a:unknown_client", "b:unknown_client"]),
    ];
    for (events, expected) in cases {
        for with_rpc in [false, true] {
            let rig = ready_rig();
            hold(&rig, b"x\r\n", &[b"U-Bo"], 4 * MS);
            let mut reply = None;
            while_publishing(&rig, || rig.dev.push_rx(b"ot 2024.01\r\n"), || {
                for event in events {
                    rig.data_sender().send(event.build(&rig)).unwrap();
                }
                if with_rpc {
                    reply = Some(rig.request_async(SessionRequest::GetState));
                }
            });
            assert_eq!(dropped_inputs(&rig), expected, "{events:?}，with_rpc={with_rpc}");
            assert!(rig.fence.with(|f| f.quiet_active), "{events:?}：banner 已處理");
            if let Some(reply) = reply {
                assert!(quiet_remaining(&reply).is_some(), "{events:?}：查詢看得到先發布的 banner");
            }
        }
    }
}

/// `session.get_state` 回覆中的 `boot_quiet_remaining_s`；沒有開機靜默時為 `None`。
fn quiet_remaining(reply: &crossbeam_channel::Receiver<Result<PyDict, sw_proto::pycompat::PyErr>>) -> Option<PyValue> {
    let reply = reply.recv_timeout(Duration::from_secs(10)).expect("get_state 應回覆").expect("get_state");
    let Some(PyValue::Dict(session)) = reply.get("session") else { panic!("{reply:?}") };
    session.get("boot_quiet_remaining_s").filter(|v| **v != PyValue::Null).cloned()
}

/// 同一個 console 連續打的字，送到板子的順序不變。
#[test]
fn typed_keys_reach_the_board_in_order_while_rx_is_merged() {
    let rig = ready_rig();
    rig.send_control(connected("c1"));
    rig.settle("console 已登記");
    rig.clock.advance_now(Duration::from_secs(1));
    rig.inject_rx(b"1");
    grant(&rig);
    rig.clock.advance_now(4 * MS);
    rig.inject_rx(b"2");
    assert_eq!(rig.rx.held_rx_len_for_test(), 1);
    let sent = rig.dev.tx_len();
    while_publishing(&rig, || rig.dev.expire_short_wait(), || {
        for key in [b"a", b"b", b"c"] {
            rig.data_sender().send(input(&rig, "c1", key)).unwrap();
        }
    });
    assert_eq!(rig.dev.tx_since(sent), b"abc");
}

/// console 斷線排在它自己的輸入之後：不得先處理而讓輸入變成不明 client；斷線之後的輸入則不得再送到板子。
///
/// 分兩輪：斷線之後沒有輸入時，不得有 `unknown_client`（斷線沒有越過前面那筆）；有輸入時，它必須以 `unknown_client` 丟棄（斷線確實
/// 處理了）。寫出是非同步的，前面那筆不一定趕得上斷線：寫到板子，或留下一筆 `client_gone_fragment`，不得無聲消失（BC-28）。
#[test]
fn disconnect_does_not_overtake_the_input_before_it() {
    for after in [None, Some(b"zz")] {
        let rig = ready_rig();
        rig.send_control(connected("c1"));
        rig.settle("console 已登記");
        rig.clock.advance_now(Duration::from_secs(1));
        rig.inject_rx(b"1");
        grant(&rig);
        rig.clock.advance_now(4 * MS);
        rig.inject_rx(b"2");
        let sent = rig.dev.tx_len();
        while_publishing(&rig, || rig.dev.expire_short_wait(), || {
            rig.data_sender().send(input(&rig, "c1", b"a")).unwrap();
            rig.data_sender().send(gone("c1")).unwrap();
            if let Some(keys) = after {
                rig.data_sender().send(input(&rig, "c1", keys)).unwrap();
            }
        });
        let dropped = dropped_inputs(&rig);
        if after.is_some() {
            assert!(dropped.contains(&"c1:unknown_client".to_string()), "斷線之後的輸入：{dropped:?}");
        } else {
            let written = rig.dev.tx_since(sent).contains(&b'a');
            let expected: &[&str] = if written { &[] } else { &["c1:client_gone_fragment"] };
            assert_eq!(dropped, expected, "written={written}");
        }
        assert!(!rig.dev.tx_since(sent).contains(&b'z'), "斷線之後的輸入不得送到板子");
    }
}

/// console 連上走 control lane；為了合併 RX 而先處理 data lane 時，不得把它的輸入排到連上之前。
#[test]
fn input_of_a_new_console_is_not_handled_before_it_is_registered() {
    let rig = ready_rig();
    hold(&rig, b"1", &[b"2"], 4 * MS);
    let sent = rig.dev.tx_len();
    while_publishing(&rig, || rig.dev.expire_short_wait(), || {
        rig.send_control(connected("c1"));
        for key in [b"a", b"b"] {
            rig.data_sender().send(input(&rig, "c1", key)).unwrap();
        }
    });
    assert_eq!(dropped_inputs(&rig), Vec::<String>::new());
    assert_eq!(rig.dev.tx_since(sent), b"ab");
}

/// 接連連上的 console：每一個都要先登記，才處理 lane 裡的輸入；第一個連上的仍是 raw owner。
///
/// 期望值取自沒有合併 RX 的情況（control lane 先於 data lane）；有合併 RX 時必須相同。raw owner 還在時，別的 console 打的
/// 整行不會送到板子，所以那幾列只看有沒有被丟棄。
#[test]
fn consoles_connecting_together_are_all_registered_before_their_input() {
    use Step::*;
    let cases: [(&[Step], &[&str], &str); 6] = [
        (&[On("c1"), On("c2"), Type("c2")], &["c1:owner", "c2"], ""),
        (&[On("c1"), On("c2"), Type("c1"), Type("c2")], &["c1:owner", "c2"], "k\r"),
        (&[On("c1"), Type("c1"), On("c2"), Type("c2")], &["c1:owner", "c2"], "k\r"),
        (&[On("c1"), On("c2"), On("c3"), Type("c3"), Type("c2")], &["c1:owner", "c2", "c3"], ""),
        // 同一瞬間連上又斷線：c2 在 c1 斷線之前登記，不接手 raw owner，整行送出。
        (&[On("c1"), Off("c1"), On("c2"), Type("c2")], &["c2"], "k\n"),
        (&[On("c1"), Off("c1"), On("c2"), Off("c2")], &[], ""),
    ];
    for (steps, consoles, typed) in cases {
        for merged in [false, true] {
            let rig = ready_rig();
            let send = || steps.iter().for_each(|step| step.send(&rig));
            let sent;
            if merged {
                hold(&rig, b"1", &[b"2"], 4 * MS);
                sent = rig.dev.tx_len();
                while_publishing(&rig, || rig.dev.expire_short_wait(), send);
            } else {
                sent = rig.dev.tx_len();
                let pause = rig.pause_before_event("Request");
                let query = rig.request_async(SessionRequest::GetState);
                pause.entered.recv_timeout(Duration::from_secs(10)).expect("actor 停在查詢");
                send();
                rig.inject_rx(b"2");
                pause.resume.send(()).unwrap();
                query.recv_timeout(Duration::from_secs(10)).expect("get_state 應回覆").expect("get_state");
                rig.settle("全部處理完");
            }
            rig.advance(Duration::from_secs(3)); // 整行送出前要等板子安靜
            let case = format!("{steps:?}，merged={merged}");
            assert_eq!(dropped_inputs(&rig), Vec::<String>::new(), "{case}");
            assert_eq!(console_owners(&rig), consoles, "{case}");
            assert_eq!(String::from_utf8_lossy(&rig.dev.tx_since(sent)), typed, "{case}");
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Step {
    On(&'static str),
    /// 帶行尾：不是 raw owner 的 console 要湊成一行才送到板子。
    Type(&'static str),
    Off(&'static str),
}

impl Step {
    fn send(self, rig: &ActorRig) {
        match self {
            Step::On(id) => rig.send_control(connected(id)),
            Step::Type(id) => rig.data_sender().send(input(rig, id, b"k\r")).unwrap(),
            Step::Off(id) => rig.data_sender().send(gone(id)).unwrap(),
        }
    }
}

/// 依連上的先後列出 console；raw owner 標上 `:owner`。
fn console_owners(rig: &ActorRig) -> Vec<String> {
    let list = rig.request(SessionRequest::ConsoleList);
    let Some(PyValue::List(rows)) = list.get("consoles") else { panic!("{list:?}") };
    rows.iter()
        .map(|row| {
            let PyValue::Dict(row) = row else { panic!("{row:?}") };
            let id = row.get("client_id").and_then(|v| v.as_str()).expect("client_id");
            let owner = row.get("interactive_owner") == Some(&PyValue::Bool(true));
            if owner { format!("{id}:owner") } else { id.to_string() }
        })
        .collect()
}

/// 對照：保留中的 RX 還沒有進 data lane，照舊先於之後的 console 事件處理。
#[test]
fn held_rx_is_still_handled_before_a_later_console_event() {
    let rig = ready_rig();
    hold(&rig, b"x\r\n", &[b"U-Bo"], 4 * MS);
    let before = rx_rows(&rig).len();
    rig.data_sender().send(Ev::In("a").build(&rig)).unwrap();
    rig.data_sender().send(Ev::In("b").build(&rig)).unwrap();
    rig.settle("兩筆輸入");
    assert_eq!(rx_rows(&rig)[before..], [b"U-Bo".to_vec()], "處理輸入之前已發布保留的 RX");
    assert_eq!(dropped_inputs(&rig), ["a:unknown_client", "b:unknown_client"]);
}

/// 對照：console 連上也一樣，保留中的 RX 先處理。
#[test]
fn held_rx_is_handled_before_a_console_is_registered() {
    let rig = ready_rig();
    hold(&rig, b"x\r\n", &[b"abc"], 4 * MS);
    let before = rx_rows(&rig).len();
    rig.send_control(connected("c1"));
    rig.settle("console 已登記");
    assert_eq!(rx_rows(&rig)[before..], [b"abc".to_vec()], "登記之前已發布保留的 RX");
    assert_eq!(console_owners(&rig), ["c1:owner"]);
}

// ---------------------------------------------------------------- data lane 已滿（final-bugs3 P2）
//
// | 等待入列的合併 RX | 期間發生 | 預期 |
// |---|---|---|
// | 有 | actor 處理控制事件 | actor 先接手並處理這筆 RX；reader 不再重送 |
// | 有 | 騰出空位 | reader 送進 lane，並讓 actor 看得到已送到哪裡 |
// | 有 | 後面又來了 RX | 維持先後，不越過等待中的這筆 |
// | 有 | reader 停止、仍沒有空位 | 記一筆 RX 缺口，長度正確；不卡住 |
// | 有 | actor 已結束 | 同上 |

/// data lane 只有一格且已被占滿；`held` 已發布（寫入 WAL），正等待入列。
fn lane_full_with_waiting_rx() -> ReaderRig {
    let port = ReaderRig::with(None, Vec::new(), 1).primed();
    port.push(b"held");
    let (reply, _barrier) = crossbeam_channel::bounded(1);
    port.data_tx.try_send(DataEvent::TestBarrier { reply }).unwrap();
    port.rx.flush_held_rx_for_test();
    assert_eq!(port.rows().last().unwrap(), b"held");
    port.settle();
    port
}

#[test]
fn state_query_sees_the_banner_that_waits_for_a_full_lane() {
    let rig = ready_rig();
    rig.inject_rx(b"x\r\n");
    // 停住 actor，讓 data lane 填滿；許可照「剛停下來等事件」的狀態補上。
    let pause = rig.pause_before_event("Request");
    let first = rig.request_async(SessionRequest::GetState);
    pause.entered.recv_timeout(Duration::from_secs(10)).expect("actor 停在第一次查詢");
    grant(&rig);
    rig.clock.advance_now(4 * MS);
    rig.inject_rx(b"U-Bo");
    assert_eq!(rig.rx.held_rx_len_for_test(), 4);
    while rig.data_sender().try_send(Ev::In("a").build(&rig)).is_ok() {}
    rig.inject_rx(b"ot 2024.01\r\n");
    assert_eq!(rig.rx.held_rx_len_for_test(), 0, "banner 已發布，等待入列");
    let second = rig.request_async(SessionRequest::GetState);
    pause.resume.send(()).unwrap();
    assert!(quiet_remaining(&first).is_none(), "前置：第一次查詢早於 banner");
    assert!(quiet_remaining(&second).is_some(), "第二次查詢晚於已發布的 banner");
    rig.settle("data lane 排空");
    assert_eq!(screen(&rig).matches("U-Boot").count(), 1);
}

#[test]
fn rx_waiting_for_a_full_lane_is_handed_to_the_actor_once() {
    let port = lane_full_with_waiting_rx();
    let taken = port.rx.settle_held_rx_for_test().expect("等待入列的 RX 對 actor 可見");
    assert_eq!(event_bytes(&taken), b"held");
    assert!(matches!(port.data.try_recv(), Ok(DataEvent::TestBarrier { .. })));
    port.settle();
    assert_eq!(port.events(), Vec::<Vec<u8>>::new(), "actor 已接手，reader 不得重送");
    port.push(b"next");
    assert_eq!(port.events(), [b"next".to_vec()]);
    assert!(port.stop().unrecorded.is_empty());
}

#[test]
fn rx_sent_after_waiting_is_counted_as_queued() {
    let port = lane_full_with_waiting_rx();
    assert!(matches!(port.data.try_recv(), Ok(DataEvent::TestBarrier { .. })));
    port.settle();
    let (published, queued) = port.rx.rx_hold_progress_for_test();
    assert_eq!(queued, published, "actor 據此先處理 lane 內的 RX 再處理控制事件");
    port.push(b"next");
    // 只取一筆：lane 一空出來，等待中的下一筆隨時會補進來。
    let first = port.data.try_recv().expect("lane 內的 RX");
    assert_eq!(event_bytes(&first), b"held", "只有一格：後到的 RX 排在後面");
    port.settle();
    assert_eq!(port.events(), [b"next".to_vec()]);
    port.stop();
}

#[test]
fn stop_or_closed_actor_while_waiting_records_the_gap() {
    let gaps = |exit: &ReaderExit| exit.unrecorded.iter().map(|gap| (gap.dir, gap.len)).collect::<Vec<_>>();
    let port = lane_full_with_waiting_rx();
    assert_eq!(gaps(&port.stop()), [("RX", 4)], "停止時仍沒有空位");

    let port = lane_full_with_waiting_rx();
    let ReaderRig { data, worker, _keep, .. } = port;
    drop(data);
    assert_eq!(gaps(&worker.join().unwrap()), [("RX", 4)], "actor 已結束");
}

// ---------------------------------------------------------------- 最後收訊時間（final-bugs3 P3）

/// `last_rx_at` 與 `last_rx_age_s` 指同一個時刻：最後一段實際到達的時間，不是合併之後處理的時間。
#[test]
fn last_rx_at_is_the_arrival_of_the_last_merged_segment() {
    let m = ManagerRig::single_target(&manager_yaml(&[
        "{com: COM0, profile: t, act_no: 1, alias: lab, device_by_id: /s/by-id/usb-A}",
    ]));
    install_shell_replies(&m.dev);
    m.dev.script_short_waits();
    let m = m.ready();
    let sid = m.mgr.resolve("COM0").expect("COM0");
    m.advance(Duration::from_secs(1));
    let push = |bytes: &[u8]| {
        m.dev.push_rx(bytes);
        m.settle("RX");
    };
    push(b"1");
    for chunk in [b"2", b"3"] {
        m.clock.advance_now(2 * MS);
        push(chunk);
    }
    let arrived = m.clock.wall_unix_us();
    // `last_rx_age_s` 只有一位小數；窗口由測試控制，不會自己到期。
    m.clock.advance_now(300 * MS);
    let reply = m.mgr.route(&sid, SessionRequest::GetState, Duration::from_secs(10)).expect("get_state");
    let Some(PyValue::Dict(session)) = reply.get("session") else { panic!("{reply:?}") };
    assert_eq!(session.get("last_rx_age_s"), Some(&PyValue::Float(0.3)), "{session:?}");
    let expected = sw_proto::pycompat::iso_utc_now(arrived);
    assert_eq!(session.get("last_rx_at").and_then(|v| v.as_str()), Some(expected.as_str()));
}
