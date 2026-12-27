//! P6 Task 9：每 session 一條不阻塞的 ConsoleHub thread（07 D-05、D-12、D-17、D-18）。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use support::hub::*;
use sw_core::human_console::hub::*;
use sw_core::human_console::out_ring::OutItem;
use sw_core::human_console::{ConsoleTransportKind, ScanSource};
use sw_core::mailbox::{ControlEvent, DataEvent};
use sw_pal::fakes::console::FakeIo;
use sw_pal::{Clock, ConsoleKind};
use sw_proto::constants::{telnet::TELNET_GREETING, CONSOLE_HUB_RX_QUEUE, CONSOLE_OUT_RING_BYTES};

const IAC: u8 = 0xFF;
const WILL: u8 = 0xFB;
const DONT: u8 = 0xFE;
const NAWS: u8 = 31;

fn connected_cid(t: &HubHarness) -> String {
    t.control_events()
        .iter()
        .find_map(|e| match e {
            ControlEvent::ConsoleConnected { client_id, .. } => Some(client_id.clone()),
            _ => None,
        })
        .expect("ConsoleConnected")
}

fn input_events(t: &HubHarness) -> Vec<(String, Vec<u8>)> {
    t.data_events()
        .into_iter()
        .filter_map(|e| match e {
            DataEvent::ConsoleInputBytes {
                client_id, bytes, ..
            } => Some((client_id, bytes)),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------- 計畫內示例

#[test]
fn greeting_written_before_any_fanout_bytes() {
    let t = HubHarness::tcp("COM0");
    t.hub.cmd.try_send(HubCmd::StartListener).unwrap();
    t.settle();
    let client = t.fake.connect(); // fake accept
    t.settle(); // accept 前到達的 RX 不屬於此 client（不回放），先確定已 accept
    for _ in 0..50 {
        assert!(t.reader_push(b"RXDATA"));
    }
    t.settle();
    let got = client.written();
    assert_eq!(&got[..12], &TELNET_GREETING[..]);
    assert!(got[12..].starts_with(b"RXDATA"));
    assert!(matches!(
        &t.control_events()[..],
        [ControlEvent::ConsoleConnected {
            kind: ConsoleTransportKind::TcpTelnet,
            ..
        }]
    ));
}

#[test]
fn slow_console_does_not_block_reader_or_other_console() {
    let t = HubHarness::pty("COM0");
    let slow = t.adopt_pty_with(FakeIo::stalled()); // try_write 永遠 Ok(0)
    let fast = t.adopt_pty_with(FakeIo::unbounded());
    let start = Instant::now();
    for _ in 0..384 {
        t.reader_push(&[b'x'; 8192]); // 3 MiB；reader 側一律 try_send
    }
    assert!(
        start.elapsed() < Duration::from_millis(200),
        "reader 不得因 console 背壓阻塞"
    );
    // 200 ms 門檻只量 reader 的 try_send；其後 hub 逐塊 fanout（注入 hub 延遲下每塊慢 N ms，但每處理一塊都有進展）。
    // 先依實際遞送進展等 rx 佇列排空，再以 settle 收尾並核對原斷言。
    let started = Instant::now();
    let hard = started + sw_pal::fakes::settle::SETTLE_HARD_LIMIT;
    let mut stall_deadline = started + sw_pal::fakes::settle::SETTLE_LIMIT;
    let mut last_progress = (fast.written_len(), t.hub.rx.len(), t.loops());
    while !t.hub.rx.is_empty() {
        let now = Instant::now();
        let progress = (fast.written_len(), t.hub.rx.len(), t.loops());
        if progress != last_progress {
            last_progress = progress;
            stall_deadline = (now + sw_pal::fakes::settle::SETTLE_LIMIT).min(hard);
        }
        assert!(
            now < stall_deadline,
            "hub rx 佇列未排空（{:?} 內沒有進展）：rx_len={} fast_written={}",
            sw_pal::fakes::settle::SETTLE_LIMIT,
            t.hub.rx.len(),
            fast.written_len()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    t.settle();
    assert_eq!(
        fast.written_len(),
        384 * 8192 - t.status().rx_dropped_chunks.load(Ordering::Relaxed) as usize * 8192
    );
    assert!(t.ring_display_bytes(&slow.client_id()) <= CONSOLE_OUT_RING_BYTES);
}

#[test]
fn full_mailbox_pauses_reading_without_blocking_hub() {
    // D-17(1)：以 `fill_pending` 確認 pending 已真的填滿 64 筆並切入暫停讀取狀態，再開始量測 critical 關閉的 500 ms 門檻。
    let t = HubHarness::tcp("COM0");
    let c = fill_pending(&t);
    let start = Instant::now();
    t.hub.close_all(); // critical 旁路仍被處理
    t.settle();
    assert!(start.elapsed() < Duration::from_millis(500));
    assert!(c.closed());
    t.block_mailbox(false);
    t.settle();
    // pending 上限 64（CONSOLE_HUB_PENDING_EVENTS）；harness 的 data lane 為 rendezvous，block 期間一律 Full。
    assert!(
        t.data_events().len() <= 64,
        "pending 有界：{}",
        t.data_events().len()
    );
    assert!(t
        .warnings()
        .iter()
        .any(|w| w.contains("session mailbox 已滿")));
}

// ---------------------------------------------------------------- 表列

#[test]
fn telnet_reply_sent_even_in_flash() {
    let t = HubHarness::tcp("COM0");
    t.hub.cmd.try_send(HubCmd::StartListener).unwrap();
    t.settle();
    let c = t.fake.connect();
    t.settle();
    c.push_input(&[IAC, WILL, NAWS]);
    t.settle();
    assert!(c.written().ends_with(&[IAC, DONT, NAWS]));
    assert!(
        input_events(&t).is_empty(),
        "filter 後無資料 → 不送 ConsoleInputBytes"
    );
}

#[test]
fn telnet_input_filtered_before_lane() {
    let t = HubHarness::tcp("COM0");
    t.hub.cmd.try_send(HubCmd::StartListener).unwrap();
    t.settle();
    let c = t.fake.connect();
    t.settle();
    c.push_input(b"ls\r\n");
    t.settle();
    let cid = connected_cid(&t);
    assert_eq!(input_events(&t), vec![(cid, b"ls\r".to_vec())]);
}

#[test]
fn input_tagged_with_epoch_snapshot_before_wait() {
    let t = HubHarness::pty("COM0");
    let c = t.adopt_pty_with(FakeIo::unbounded());
    t.hub.input_epoch.store(7, Ordering::Release);
    t.settle();
    t.stall(); // hub 已取快照、停在本輪處理（尚未讀取）
    c.push_input(b"a");
    t.hub.input_epoch.store(8, Ordering::Release);
    t.unstall();
    t.settle();
    let epochs: Vec<u64> = t
        .data_events()
        .into_iter()
        .filter_map(|e| match e {
            DataEvent::ConsoleInputBytes { input_epoch, .. } => Some(input_epoch),
            _ => None,
        })
        .collect();
    assert_eq!(epochs, vec![7], "快照在 mux.wait 之前（D-17(5)）");
}

#[test]
fn display_escaped_for_telnet_only() {
    let t = HubHarness::tcp("COM0");
    t.hub.cmd.try_send(HubCmd::StartListener).unwrap();
    t.settle();
    let tcp = t.fake.connect();
    let pty = t.adopt_pty_with(FakeIo::unbounded());
    t.settle();
    t.reader_push(&[0xFF, 0x01]);
    t.settle();
    assert!(tcp.written().ends_with(&[0xFF, 0xFF, 0x01]));
    assert_eq!(pty.written(), vec![0xFF, 0x01]);
}

#[test]
fn echo_out_escaped_for_telnet() {
    let t = HubHarness::tcp("COM0");
    t.hub.cmd.try_send(HubCmd::StartListener).unwrap();
    t.settle();
    let c = t.fake.connect();
    t.settle();
    let cid = connected_cid(&t);
    t.hub
        .cmd
        .try_send(HubCmd::Out {
            client_id: cid,
            item: OutItem::Display {
                bytes: vec![0xFF],
                iac_escaped: false,
            },
        })
        .unwrap();
    t.settle();
    assert!(c.written().ends_with(&[0xFF, 0xFF]));
}

#[test]
fn tcp_eof_emits_disconnected_on_data_lane() {
    let t = HubHarness::tcp("COM0");
    t.hub.cmd.try_send(HubCmd::StartListener).unwrap();
    t.settle();
    let c = t.fake.connect();
    t.settle();
    c.push_input(b"ab\r");
    c.hangup();
    t.settle();
    let cid = connected_cid(&t);
    let evs = t.data_events();
    assert!(matches!(&evs[..], [
        DataEvent::ConsoleInputBytes { client_id: a, bytes, .. },
        DataEvent::ConsoleDisconnected { client_id: b, .. },
    ] if *a == cid && *b == cid && bytes == b"ab\r"));
}

#[test]
fn pty_io_error_emits_disconnected() {
    let t = HubHarness::pty("COM0");
    let c = t.adopt_pty_with(FakeIo::failing_read());
    t.settle();
    let cid = c.client_id();
    assert!(t.data_events().iter().any(
        |e| matches!(e, DataEvent::ConsoleDisconnected { client_id, .. } if *client_id == cid)
    ));
}

#[test]
fn peer_scan_every_3s() {
    let t = HubHarness::pty("COM0");
    let _console = t.adopt_pty_with(FakeIo::unbounded());
    t.settle();
    let mut times = Vec::new();
    for _ in 0..9 {
        t.advance(Duration::from_secs(1));
        t.settle();
    }
    for e in t.control_events() {
        if let ControlEvent::ConsoleScan {
            scan,
            source: ScanSource::Hub,
        } = e
        {
            times.push(scan.taken_at);
        }
    }
    let base = t.start_mono();
    let rel: Vec<u64> = times.iter().map(|t| (t - base) / 1_000_000_000).collect();
    assert_eq!(rel, vec![3, 6, 9]);
}

/// J31：空 hub 不排 peer scan；第一個 console 自加入時起算三秒。
#[test]
fn j31_empty_hub_has_no_scans_and_first_console_rearms_from_now() {
    let t = HubHarness::pty("COM0");
    t.settle();
    t.advance(Duration::from_secs(10));
    t.settle();
    assert!(!t.control_events().iter().any(|e| matches!(e, ControlEvent::ConsoleScan { .. })),
        "沒有 console 時不可送空掃描");
    let client = t.adopt_pty_with(FakeIo::unbounded());
    t.settle();
    t.advance(Duration::from_nanos(3_000_000_000 - 1));
    t.settle();
    assert!(!t.control_events().iter().any(|e| matches!(e, ControlEvent::ConsoleScan { .. })));
    t.advance(Duration::from_nanos(1));
    t.settle();
    let scans = t.control_events().iter().filter(|e| matches!(e, ControlEvent::ConsoleScan { .. })).count();
    assert_eq!(scans, 1, "有 console 後須在完整三秒當下恢復");
    t.hub.close(&client.client_id());
    t.settle();
    t.advance(Duration::from_secs(10));
    t.settle();
    assert_eq!(t.control_events().iter().filter(|e| matches!(e, ControlEvent::ConsoleScan { .. })).count(), scans,
        "最後一個 console 移除後停止掃描");
}

/// J31：新增第二個 console 與 release 保留 PTY 都不得重設已有的掃描刻度。
#[test]
fn j31_added_and_release_retained_consoles_keep_existing_scan_cadence() {
    let t = HubHarness::pty("COM0");
    let first = t.adopt_pty_with(FakeIo::unbounded());
    t.settle();
    t.advance(Duration::from_secs(2));
    t.settle();
    let _second = t.adopt_pty_with(FakeIo::unbounded());
    t.settle();
    t.hub.close_all_except(&[first.client_id()]);
    t.settle();
    t.advance(Duration::from_secs(1));
    t.settle();
    assert!(!first.closed(), "release 保留的 PTY 不可關閉");
    assert_eq!(t.control_events().iter().filter_map(|e| match e {
        ControlEvent::ConsoleScan { scan, .. } => Some(scan.taken_at), _ => None,
    }).collect::<Vec<_>>(), vec![t.start_mono() + 3_000_000_000]);
}

#[test]
fn listener_restarted_with_new_port_per_bridge() {
    let t = HubHarness::tcp("COM0");
    t.hub.cmd.try_send(HubCmd::StartListener).unwrap();
    t.settle();
    let first = t.status().endpoint.lock().unwrap().clone().unwrap();
    let c = t.fake.connect();
    t.settle();
    t.hub.cmd.try_send(HubCmd::StopListener).unwrap();
    t.settle();
    assert!(!t.status().listener_up.load(Ordering::Acquire));
    t.hub.cmd.try_send(HubCmd::StartListener).unwrap();
    t.settle();
    let second = t.status().endpoint.lock().unwrap().clone().unwrap();
    assert_ne!(first, second);
    assert!(!c.closed(), "既有 TCP client 保留");
    let vtty = t
        .control_events()
        .iter()
        .find_map(|e| match e {
            ControlEvent::ConsoleConnected { vtty, .. } => Some(vtty.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(vtty, first, "其 vtty 仍為舊 endpoint 字串（UIO-12.8-c）");
}

#[test]
fn consoles_survive_conn_epoch_change() {
    let t = HubHarness::pty("COM0");
    let c1 = t.adopt_pty_with(FakeIo::unbounded());
    t.settle();
    // 06 的 epoch 變更只換 reader（hub 不隨 IoWorker 重建）：舊 reader 的 tap 丟棄、新 reader 取新的 tap。
    t.reader_push(b"old");
    t.settle();
    let new_reader_tap = t.hub.tap();
    assert!(new_reader_tap.push(b"new", &|_line: &str| {}));
    t.settle();
    assert!(!c1.closed());
    assert_eq!(c1.written(), b"oldnew".to_vec());
    assert!(
        t.data_events()
            .iter()
            .all(|e| !matches!(e, DataEvent::ConsoleDisconnected { .. })),
        "epoch 變更不產生 console 斷線"
    );
    // 端到端（真 epoch／IoWorker 重建、slave_path 不變）見 sw-daemon rpc_console::consoles_survive_bridge_rebuild。
}

#[test]
fn close_all_on_release() {
    let t = HubHarness::pty("COM0");
    let a = t.adopt_pty_with(FakeIo::unbounded());
    let b = t.adopt_pty_with(FakeIo::unbounded());
    t.settle();
    t.hub.close_all();
    t.settle();
    assert!(a.closed() && b.closed());
}

#[test]
fn critical_close_when_cmd_queue_full() {
    let t = HubHarness::pty("COM0");
    let c1 = t.adopt_pty_with(FakeIo::unbounded());
    t.settle();
    let cid = c1.client_id();
    t.stall();
    let mut sent = 0;
    while t
        .hub
        .cmd
        .try_send(HubCmd::Out {
            client_id: cid.clone(),
            item: OutItem::Display {
                bytes: b"z".to_vec(),
                iac_escaped: false,
            },
        })
        .is_ok()
    {
        sent += 1;
    }
    assert!(sent >= 1);
    t.hub.close(&cid);
    t.unstall();
    t.settle();
    assert!(c1.closed(), "c1 仍被關閉");
}

#[test]
fn no_peer_pty_display_cleared_after_grace() {
    let t = HubHarness::pty("COM0");
    let c = t.adopt_pty_with(FakeIo::stalled());
    t.settle();
    t.fake.set_held(Some(Default::default())); // 無 holder
    t.reader_push(b"display");
    t.settle();
    assert!(t.ring_display_bytes(&c.client_id()) > 0);
    t.advance(Duration::from_millis(3000)); // peer scan（attach 後已過 2.0 s grace）
    t.settle();
    assert_eq!(
        t.ring_display_bytes(&c.client_id()),
        0,
        "D-05：Display 清空"
    );
}

#[test]
fn control_overflow_closes_console() {
    let t = HubHarness::tcp("COM0");
    t.hub.cmd.try_send(HubCmd::StartListener).unwrap();
    t.settle();
    let deaf = t.fake.connect_with(FakeIo::stalled());
    let other = t.fake.connect();
    t.settle();
    for _ in 0..30_000 {
        deaf.push_input(&[IAC, WILL, NAWS]);
    }
    t.settle();
    assert!(deaf.closed());
    assert!(t
        .data_events()
        .iter()
        .any(|e| matches!(e, DataEvent::ConsoleDisconnected { .. })));
    assert_eq!(
        t.warnings()
            .iter()
            .filter(|w| w.contains("協商回覆累積超過 65536 bytes"))
            .count(),
        1
    );
    assert!(!other.closed());
}

#[test]
fn telnet_accept_paused_at_32() {
    let t = HubHarness::tcp("COM0");
    t.hub.cmd.try_send(HubCmd::StartListener).unwrap();
    t.settle();
    let clients: Vec<_> = (0..33).map(|_| t.fake.connect()).collect();
    t.settle();
    for c in &clients[..32] {
        assert!(c.written().starts_with(&TELNET_GREETING));
    }
    assert!(clients[32].written().is_empty(), "第 33 個未被 accept");
    assert_eq!(
        t.warnings()
            .iter()
            .filter(|w| w.contains("console 數已達 32"))
            .count(),
        1
    );
    t.hub.close(&connected_cid(&t));
    t.settle();
    assert!(
        clients[32].written().starts_with(&TELNET_GREETING),
        "關閉一個後被 accept"
    );
}

#[test]
fn hub_rx_queue_full_drops_and_counts() {
    let t = HubHarness::pty("COM0");
    t.settle();
    t.stall();
    for _ in 0..300 {
        t.reader_push(b"x");
    }
    assert_eq!(
        t.status().rx_dropped_chunks.load(Ordering::Relaxed),
        (300 - CONSOLE_HUB_RX_QUEUE) as u64
    );
    assert_eq!(
        t.reader_warnings()
            .iter()
            .filter(|w| w.contains("fan-out 佇列已滿"))
            .count(),
        1
    );
    t.unstall();
    t.settle();
}

#[test]
fn loop_quota_bounds_drain() {
    let t = HubHarness::pty("COM0");
    let c = t.adopt_pty_with(FakeIo::unbounded());
    t.settle();
    t.stall();
    for _ in 0..CONSOLE_HUB_RX_QUEUE {
        t.reader_push(b"y");
    }
    t.hub.close_all();
    let loops0 = t.loops();
    t.unstall();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !c.closed() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        t.loops() - loops0 <= 2,
        "close_all 在 2 輪迴圈內生效（D-17(2)）"
    );
}

#[test]
fn com0com_open_failure_logs_and_continues() {
    let t = HubHarness::tcp("COM0");
    t.fake.fail_next_com0com();
    t.hub
        .cmd
        .try_send(HubCmd::OpenCom0com {
            port: "COM40".into(),
            serial_generation: t.hub.serial_generation(),
            close_generation: t.hub.close_generation(),
        })
        .unwrap();
    t.settle();
    assert!(t
        .warnings()
        .iter()
        .any(|w| w.contains("serial console 開啟失敗") && w.contains("port=COM40")));
    t.hub
        .cmd
        .try_send(HubCmd::OpenCom0com {
            port: "COM41".into(),
            serial_generation: t.hub.serial_generation(),
            close_generation: t.hub.close_generation(),
        })
        .unwrap();
    t.settle();
    assert_eq!(t.fake.com0com_opened().len(), 1, "hub 續行");
    assert!(t.control_events().iter().any(|e| matches!(e,
        ControlEvent::ConsoleConnected { kind: ConsoleTransportKind::Com0com, label, vtty, .. }
            if label == "serial:COM41" && vtty == "COM41")));
}

#[test]
fn vtty_alive_semantics() {
    let s = HubStatus::new();
    assert!(s.vtty_alive(Some("/dev/pts/1"), &|_| true, ConsoleKind::Pty));
    assert!(!s.vtty_alive(Some("/dev/pts/1"), &|_| false, ConsoleKind::Pty));
    assert!(!s.vtty_alive(None, &|_| true, ConsoleKind::Pty));
    s.listener_up.store(true, Ordering::Release);
    assert!(s.vtty_alive(None, &|_| false, ConsoleKind::TcpTelnet));
    s.listener_up.store(false, Ordering::Release);
    assert!(!s.vtty_alive(None, &|_| true, ConsoleKind::TcpTelnet));
}

#[test]
fn hub_mux_wait_error_backoff_20ms_then_rebuild() {
    // parity-amendments #37（`uart_io.py:1386-1390`）
    let t = HubHarness::pty("COM0");
    let c = t.adopt_pty_with(FakeIo::unbounded());
    t.settle();
    t.fake.fail_next_mux_waits(1);
    let start = Instant::now();
    t.reader_push(b"after");
    t.settle();
    assert!(start.elapsed() >= Duration::from_millis(20), "20 ms 退避");
    assert_eq!(c.written(), b"after".to_vec(), "不結束 hub、續行");
    t.hub.shutdown();
    t.join_within(Duration::from_secs(1));
}

#[test]
fn console_rx_handler_panic_isolated() {
    // parity-amendments #89：單一 console 處理 panic 寫 WARNING、其他 console 照常
    let t = HubHarness::tcp("COM0");
    t.hub.cmd.try_send(HubCmd::StartListener).unwrap();
    t.settle();
    let bad = t.fake.connect();
    let good = t.fake.connect();
    t.settle();
    t.panic_next_input_handler();
    bad.push_input(b"boom");
    t.settle();
    good.push_input(b"ok");
    t.settle();
    assert!(t
        .warnings()
        .iter()
        .any(|w| w.contains("console RX handler 例外")));
    assert!(input_events(&t).iter().any(|(_, b)| b == b"ok"));
}

// ---------------------------------------------------------------------------
// p6-cloud 審查回歸（1f1fa67..4f710c3）
// ---------------------------------------------------------------------------

fn fill_pending(t: &HubHarness) -> sw_pal::fakes::console::FakeConsoleRef {
    t.hub.cmd.try_send(HubCmd::StartListener).unwrap();
    t.settle();
    let c = t.fake.connect();
    t.settle();
    t.block_mailbox(true);
    // 每次只推一個位元組並等 pending 多一筆：hub 慢（含注入延遲）時，連續推入的位元組會被同一次讀取合併成一筆事件，
    // 固定間隔推 200 次湊不滿 64 筆。pending 滿了之後再多推的位元組留在 fd 裡（hub 暫停讀取，背壓留在 OS）。
    let cap = sw_proto::constants::CONSOLE_HUB_PENDING_EVENTS as u64;
    for want in 1..=cap {
        c.push_input(b"k");
        t.wait_pending_at_least(want);
    }
    for _ in 0..(200 - cap) {
        c.push_input(b"k");
    }
    c
}

/// R2-13（4f710c3）：pending 滿時暫停讀取不得讓 level-triggered poll 空轉（D-17(1)：10 ms 逾時重試）。
#[test]
fn full_pending_does_not_spin() {
    let t = HubHarness::tcp("COM0");
    let c = fill_pending(&t);
    c.push_input(b"more"); // fd 仍可讀
    let before = t.status().loops.load(Ordering::Acquire);
    std::thread::sleep(Duration::from_millis(300));
    let spins = t.status().loops.load(Ordering::Acquire) - before;
    assert!(
        spins <= 60,
        "300 ms 內 hub 迴圈 {spins} 輪（應以 ~10 ms 逾時重試，非空轉）"
    );
    t.block_mailbox(false);
}

/// R2-14（4f710c3）：mailbox 長時間塞住時，週期掃描不得讓 pending 超過 64（D-18）。
#[test]
fn scan_does_not_grow_pending_beyond_cap() {
    let t = HubHarness::tcp("COM0");
    let _c = fill_pending(&t);
    for _ in 0..10 {
        t.clock.advance(Duration::from_secs(3)); // 每次推進觸發一次 peer scan
        t.hub.waker.wake();
        // 測試決定性（二）T5：以靜止判定（hub 已做完這一輪 scan、回到等待點）取代固定 30 ms。
        t.clock.settle("console hub peer scan");
    }
    let pending = t.status().pending.load(Ordering::Acquire);
    assert!(
        pending <= sw_proto::constants::CONSOLE_HUB_PENDING_EVENTS as u64,
        "pending={pending}"
    );
    t.block_mailbox(false);
}

/// sol 補審 p6-20261028 High #2：`ConsoleConnected` 帶 hub 已處理的 close-all 世代（close_all 之後的 accept 為新世代）。
#[test]
fn console_connected_carries_processed_close_gen() {
    let t = HubHarness::tcp("COM0");
    t.hub.cmd.try_send(HubCmd::StartListener).unwrap();
    t.settle();
    let c1 = t.fake.connect();
    t.settle();
    t.hub.close_all();
    t.settle();
    assert!(c1.closed());
    let _c2 = t.fake.connect();
    t.settle();
    let gens: Vec<u64> = t
        .control_events()
        .iter()
        .filter_map(|e| match e {
            ControlEvent::ConsoleConnected { close_gen, .. } => Some(*close_gen),
            _ => None,
        })
        .collect();
    assert_eq!(gens, vec![0, 1]);
}

#[test]
fn c6_x11_no_holder_batches_and_holder_transition_preserves_order() {
    let t = HubHarness::pty("COM0");
    let c = t.adopt_pty_with(FakeIo::unbounded());
    t.fake.set_held(Some(Default::default()));
    t.settle();
    t.advance(Duration::from_secs(4)); // 超過既有 grace；Display 清空時點不改。
    t.settle();
    let before = t.status().c6_rx_wakes.load(Ordering::Relaxed);
    assert!(t.reader_push(b"first")); c6_wait(&t);
    assert_eq!(c.written(), b"first", "X14 取代 X11：前緣立即交付");
    assert!(t.reader_push(b"last"));
    assert_eq!(t.status().c6_rx_wakes.load(Ordering::Relaxed), before + 1, "X14：前緣喚醒一次，視窗內後續塊合併");
    // 不靠後續 RX：50 ms 的期限本身足以送出最後一段。
    t.clock.advance_now(Duration::from_millis(50));
    t.clock.settle_tracker().wait_settled(&|| t.clock.mono_ns(), Duration::from_secs(30)).unwrap();
    assert_eq!(c.written(), b"firstlast");
    assert!(t.reader_push(b"opening"));
    t.fake.set_held(Some(["/fake/pts/0".to_string()].into_iter().collect()));
    t.clock.advance_now(Duration::from_millis(50));
    t.clock.settle_tracker().wait_settled(&|| t.clock.mono_ns(), Duration::from_secs(30)).unwrap();
    assert_eq!(c.written(), b"firstlastopening", "X11：剛開啟的 holder 在期限內收到累積內容");
    // 掃描未知保守視為有人；下一個 50 ms 內切回逐塊。
    t.fake.set_held(None);
    t.clock.advance_now(Duration::from_millis(50));
    t.clock.settle_tracker().wait_settled(&|| t.clock.mono_ns(), Duration::from_secs(30)).unwrap();
    let before = t.status().c6_rx_wakes.load(Ordering::Relaxed);
    assert!(t.reader_push(b"open"));
    assert_eq!(t.status().c6_rx_wakes.load(Ordering::Relaxed), before + 1);
    t.settle(); assert_eq!(c.written(), b"firstlastopeningopen");
    t.fake.set_held(Some(["/fake/pts/0".to_string()].into_iter().collect()));
    t.clock.advance_now(Duration::from_millis(50));
    t.clock.settle_tracker().wait_settled(&|| t.clock.mono_ns(), Duration::from_secs(30)).unwrap();
    let before = t.status().c6_rx_wakes.load(Ordering::Relaxed);
    assert!(t.reader_push(b"held"));
    assert_eq!(t.status().c6_rx_wakes.load(Ordering::Relaxed), before + 1, "X11：已知 holder 逐塊喚醒");
    t.settle(); assert_eq!(c.written(), b"firstlastopeningopenheld");
}

#[test]
fn c6_x11_grace_control_and_close_keep_existing_rules() {
    let t = HubHarness::pty("COM0");
    t.fake.set_held(Some(Default::default()));
    let c = t.adopt_pty_with(FakeIo::unbounded()); t.settle();
    let before = t.status().c6_rx_wakes.load(Ordering::Relaxed);
    assert!(t.reader_push(b"grace"));
    assert_eq!(t.status().c6_rx_wakes.load(Ordering::Relaxed), before + 1, "X11：grace 內立即喚醒");
    t.settle(); t.advance(Duration::from_secs(4)); t.settle();
    assert!(t.reader_push(b"pending"));
    t.clock.settle_tracker().wait_settled(&|| t.clock.mono_ns(), Duration::from_secs(30)).unwrap();
    t.hub.out(c.client_id(), OutItem::Control(b"control".to_vec()));
    t.settle();
    assert_eq!(c.written(), b"gracependingcontrol", "X11：控制訊息前送完累積 RX");
    // 固定 close-all 先於下一輪消費 RX，避免排程較快時先交付 discard。
    t.stall();
    assert!(t.reader_push(b"discard")); t.hub.close_all(); t.unstall(); t.settle();
    assert_eq!(c.written(), b"gracependingcontrol", "X11：close-all 依既有規則丟棄");
}

#[test]
fn c6_x11_adopt_does_not_replay_accumulated_rx_to_new_client() {
    let t = HubHarness::pty("COM0");
    let old = t.adopt_pty_with(FakeIo::unbounded());
    t.fake.set_held(Some(Default::default())); t.settle();
    t.advance(Duration::from_secs(4)); t.settle();
    assert!(t.reader_push(b"before-adopt"));
    t.clock.settle_tracker().wait_settled(&|| t.clock.mono_ns(), Duration::from_secs(30)).unwrap();
    let new = t.adopt_pty_with(FakeIo::unbounded()); t.settle();
    assert_eq!(old.written(), b"before-adopt");
    assert!(new.written().is_empty(), "X11：新 client 不重複回放先前 RX");
}

#[test]
fn c6_x11_scan_deadline_flushes_writable_tail_and_discards_blocked_display() {
    let t = HubHarness::pty("COM0");
    let fast = t.adopt_pty_with(FakeIo::unbounded());
    let slow = t.adopt_pty_with(FakeIo::stalled());
    t.fake.set_held(Some(Default::default())); t.settle();
    t.advance(Duration::from_millis(5950)); t.settle();
    t.stall();
    assert!(t.reader_push(b"tail"));
    t.clock.advance_now(Duration::from_millis(50));
    t.unstall(); t.settle();
    assert_eq!(fast.written(), b"tail", "scan 不得清掉可寫 PTY 的最後一段");
    assert!(slow.written().is_empty());
    assert_eq!(t.ring_display_bytes(&slow.client_id()), 0, "寫不進的 Display 仍照既有規則清空");
}

#[test]
fn c6_x11_control_and_rx_keep_both_enqueue_orders() {
    for rx_first in [true, false] {
        let t = HubHarness::pty("COM0");
        let c = t.adopt_pty_with(FakeIo::unbounded());
        t.fake.set_held(Some(Default::default())); t.settle();
        t.advance(Duration::from_secs(4)); t.settle(); t.stall();
        if rx_first { assert!(t.reader_push(b"R")); }
        t.hub.out(c.client_id(), OutItem::Control(b"C".to_vec()));
        if !rx_first { assert!(t.reader_push(b"R")); }
        t.unstall(); t.settle();
        assert_eq!(c.written(), if rx_first { b"RC" } else { b"CR" }, "依成功入列順序交付");
    }
}

#[test]
fn c6_x11_adopt_then_rx_delivers_to_new_client() {
    let t = HubHarness::pty("COM0");
    let old = t.adopt_pty_with(FakeIo::unbounded());
    t.fake.set_held(Some(Default::default())); t.settle();
    t.advance(Duration::from_secs(4)); t.settle(); t.stall();
    let new = t.adopt_pty_with(FakeIo::unbounded());
    assert!(t.reader_push(b"after-adopt"));
    t.unstall(); t.settle();
    assert_eq!(old.written(), b"after-adopt");
    assert_eq!(new.written(), b"after-adopt", "Adopt 之後的 RX 屬於新 client");
}


// X14～X17：假時鐘只推進產品期限，靜止交握不替 hub 主動發 wake。
fn c6_wait(t: &HubHarness) {
    t.clock.settle_tracker().wait_settled(&|| t.clock.mono_ns(), Duration::from_secs(30)).unwrap();
}

#[test]
fn j23_hub_waits_until_peer_scan_without_idle_poll() {
    let t = HubHarness::pty("COM0");
    let _console = t.adopt_pty_with(FakeIo::unbounded());
    c6_wait(&t);
    t.status().c6_min_wait_ns.store(u64::MAX, Ordering::Release);
    t.settle();
    assert_eq!(t.status().c6_min_wait_ns.load(Ordering::Acquire), 3_000_000_000,
        "沒有 RX、命令或按鍵時，只等真正的 peer scan 期限");
}

#[test]
fn j24_peer_scan_before_one_ns_and_at_deadline() {
    let t = HubHarness::pty("COM0");
    let _client = t.adopt_pty_with(FakeIo::unbounded());
    c6_wait(&t);
    let before = t.fake.held_calls();
    t.clock.advance_now(Duration::from_nanos(2_999_999_999));
    c6_wait(&t);
    assert_eq!(t.fake.held_calls(), before, "peer scan 不得提早");
    t.clock.advance_now(Duration::from_nanos(1));
    c6_wait(&t);
    assert_eq!(t.fake.held_calls(), before + 1, "peer scan 不得等保底");
}

#[test]
fn c6_x14_idle_has_no_rx_deadline_or_holder_queries() {
    let t = HubHarness::pty("COM0");
    let _console = t.adopt_pty_with(FakeIo::unbounded());
    c6_wait(&t);
    let loops = t.loops();
    let scans = t.fake.held_calls();
    let started = Instant::now();
    for _ in 0..200 {
        t.clock.advance_now(Duration::from_millis(50));
        c6_wait(&t);
    }
    // 只有原有每 3 秒 peer scan；替身不以假時鐘推進既有 200 ms OS 等待。
    // 200 ms 的 OS 閒置等待走實時：主機忙碌使本迴圈拖長時，每 200 ms 實時容許多醒一次；50 ms 期限造成的則是 200 次。
    // 另加一次：計時開始前就已在等的那一輪。
    let real_idle_wakes = (started.elapsed().as_millis() / 200) as u64 + 1;
    assert!(t.loops() - loops <= 3 + real_idle_wakes, "X14：沒有 RX 仍因 50 ms 期限醒來：{}", t.loops() - loops);
    assert_eq!(t.fake.held_calls() - scans, 3, "X15：僅保留既有 peer scan");
}

#[test]
fn c6_x14_leading_edge_trailing_edge_and_close_enqueue_orders() {
    for enqueue_before_close in [true, false] {
        let t = HubHarness::pty("COM0");
        let c = t.adopt_pty_with(FakeIo::unbounded());
        t.fake.set_held(Some(Default::default()));
        t.settle(); t.advance(Duration::from_secs(4)); t.settle();
        let wakes = t.status().c6_rx_wakes.load(Ordering::Relaxed);
        assert!(t.reader_push(b"first")); c6_wait(&t);
        assert_eq!(c.written(), b"first", "X14：閒置後第一塊立即處理");
        assert_eq!(t.status().c6_rx_wakes.load(Ordering::Relaxed), wakes + 1);
        for _ in 0..49 {
            t.clock.advance_now(Duration::from_millis(1));
            assert!(t.reader_push(b"x")); c6_wait(&t);
        }
        assert_eq!(c.written(), b"first", "X14：視窗內不逐塊喚醒");
        assert_eq!(t.status().c6_rx_wakes.load(Ordering::Relaxed), wakes + 1);
        t.clock.advance_now(Duration::from_millis(1)); c6_wait(&t);
        let expected = [b"first".as_slice(), &[b'x'; 49]].concat();
        assert_eq!(c.written(), expected, "X14：最後一塊不靠後續 RX 也會交付");
        // 不經控制入口的交握固定 reader 先於 hub 關窗；靜默入列不得額外 wake。
        t.stall_before_rx_close();
        t.clock.advance_now(Duration::from_millis(50)); c6_wait(&t);
        t.assert_stalled();
        if enqueue_before_close {
            let wakes = t.status().c6_rx_wakes.load(Ordering::Relaxed);
            assert!(t.reader_push(b"tail"));
            assert_eq!(t.status().c6_rx_wakes.load(Ordering::Relaxed), wakes,
                "V053-8cb89bb-3：關窗前入列必須靜默，不能以額外 wake 掩蓋漏喚醒");
            t.status().c6_min_wait_ns.store(u64::MAX, Ordering::Release);
            t.unstall(); c6_wait(&t);
            assert_eq!(t.status().c6_min_wait_ns.load(Ordering::Acquire), 0,
                "V053-d22d3dc-2：視窗已到期且佇列非空時必須立即處理，不得排到下一個閒置等待");
        } else {
            // wait_settled 確認 hub 已判斷到期且佇列空，再讓 reader 入列。
            t.unstall(); c6_wait(&t);
            let wakes = t.status().c6_rx_wakes.load(Ordering::Relaxed);
            assert!(t.reader_push(b"tail")); c6_wait(&t);
            assert_eq!(t.status().c6_rx_wakes.load(Ordering::Relaxed), wakes + 1);
        }
        assert_eq!(c.written(), [expected.as_slice(), b"tail"].concat(), "X14：兩種關窗交錯都不漏尾段");
    }
}

#[test]
fn c6_x15_no_rx_does_not_query_and_open_holder_sees_tail_within_window() {
    let t = HubHarness::pty("COM0");
    let c = t.adopt_pty_with(FakeIo::unbounded());
    t.fake.set_held(Some(Default::default()));
    t.settle(); t.advance(Duration::from_secs(4)); t.settle();
    let scans = t.fake.held_calls();
    for _ in 0..19 {
        t.clock.advance_now(Duration::from_millis(50)); c6_wait(&t);
    }
    assert_eq!(t.fake.held_calls(), scans, "X15：沒有 RX 不做快速 holder 查詢");
    assert!(t.reader_push(b"lead")); c6_wait(&t);
    let scans = t.fake.held_calls();
    t.fake.set_held(Some(["/fake/pts/0".to_string()].into_iter().collect()));
    for _ in 0..49 {
        t.clock.advance_now(Duration::from_millis(1));
        assert!(t.reader_push(b"x")); c6_wait(&t);
    }
    assert_eq!(t.fake.held_calls(), scans, "X15：50 ms 內最多一次查詢");
    t.clock.advance_now(Duration::from_millis(1)); c6_wait(&t);
    assert_eq!(c.written(), [b"lead".as_slice(), &[b'x'; 49]].concat());
    let wakes = t.status().c6_rx_wakes.load(Ordering::Relaxed);
    assert!(t.reader_push(b"open")); c6_wait(&t);
    assert_eq!(t.status().c6_rx_wakes.load(Ordering::Relaxed), wakes + 1);
    assert!(c.written().ends_with(b"open"));
}

#[test]
fn c6_x17_telnet_129_iac_chunks_and_controls_share_quota_and_fifo() {
    let t = HubHarness::tcp("COM0");
    t.hub.cmd.try_send(HubCmd::StartListener).unwrap(); t.settle();
    let c = t.fake.connect(); t.settle();
    let cid = connected_cid(&t);
    let mut expected = TELNET_GREETING.to_vec();
    for round in 0..3u8 {
        let batches = t.status().c6_rx_batches.load(Ordering::Relaxed);
        t.stall();
        for _ in 0..129 {
            assert!(t.reader_push(&[0xff; 4096]));
            expected.extend_from_slice(&[0xff; 8192]);
        }
        for marker in [vec![b'A', round], vec![b'B', round]] {
            t.hub.out(cid.clone(), OutItem::Control(marker.clone()));
            expected.extend(marker);
        }
        // 控制之後也有 RX：前後共用 64 塊，而非各算一份 quota。
        assert!(t.reader_push(b"after")); expected.extend_from_slice(b"after");
        t.hub.out(cid.clone(), OutItem::Control(b"end".to_vec())); expected.extend_from_slice(b"end");
        t.unstall(); t.settle();
        assert_eq!(t.status().c6_rx_batches.load(Ordering::Relaxed) - batches, 3, "X17：130 塊共用每輪 64 塊配額");
        assert!(t.status().c6_max_rx_batch.load(Ordering::Relaxed) <= 64, "X17：任何單輪均不超過 64 塊");
        assert_eq!(c.written().len(), expected.len(), "X17：可寫 Telnet 不得因單輪溢位掉資料");
        assert_eq!(c.written(), expected, "X17：完整逸出位元組與控制輸出逐輪 FIFO");
        assert_eq!(t.status().ring_dropped.lock().unwrap().get(&cid).copied().unwrap_or(0), 0);
    }
}


#[test]
fn c6_x15_fallback_rx_does_not_add_proc_scans() {
    let t = HubHarness::pty("COM0");
    let clock = t.clock.clone();
    t.fake.enable_scan_gate(Box::new(move || clock.mono_ns()));
    let c = t.adopt_pty_with(FakeIo::unbounded());
    t.fake.set_held(Some(Default::default()));
    t.settle(); t.advance(Duration::from_secs(4)); t.settle();
    t.fake.fail_scan_gate_source();
    let scans = t.fake.held_calls();
    for _ in 0..200 {
        t.clock.advance_now(Duration::from_millis(10));
        assert!(t.reader_push(b"x")); c6_wait(&t);
    }
    assert!(t.fake.scan_gate_stats().unwrap().fallbacks > 0);
    assert!(t.fake.held_calls() - scans <= 1, "X15：fallback 只沿用每 3 秒掃描，實際新增 {}", t.fake.held_calls() - scans);
    assert_eq!(c.written(), vec![b'x'; 200]);
    let wakes = t.status().c6_rx_wakes.load(Ordering::Relaxed);
    assert!(t.reader_push(b"now")); c6_wait(&t);
    assert_eq!(t.status().c6_rx_wakes.load(Ordering::Relaxed), wakes + 1, "X15：fallback 立即逐塊喚醒");
    assert!(c.written().ends_with(b"now"));
}

#[test]
fn c6_batch_counts_rx_arriving_during_queue_processing() {
    let t = HubHarness::pty("COM0");
    c6_wait(&t);
    let batches = t.status().c6_rx_batches.load(Ordering::Relaxed);
    let tap = t.hub.tap();
    // 入場時 RX 仍為空；回呼在正式 process_queues 內才讓 reader 入列。
    t.hub.cmd.try_send(HubCmd::TestRun(Box::new(move || {
        assert!(tap.push(b"during", &|_| {}));
    }))).unwrap();
    t.hub.waker.wake(); c6_wait(&t);
    assert_eq!(t.status().c6_rx_batches.load(Ordering::Relaxed) - batches, 1,
        "V053-20db01f-3：依實際處理的 RX 計批數");
}

#[test]
fn c6_batch_does_not_count_rx_behind_full_control_quota() {
    let t = HubHarness::pty("COM0");
    t.settle(); t.stall();
    let batches = t.status().c6_rx_batches.load(Ordering::Relaxed);
    let cmd = t.hub.cmd.clone();
    t.hub.cmd.try_send(HubCmd::TestRun(Box::new(move || {
        // 第 65 筆控制在 RX 之後；前 64 筆的界線均為 0。
        cmd.try_send(HubCmd::TestRun(Box::new(|| {}))).unwrap();
    }))).unwrap();
    for _ in 1..64 { t.hub.cmd.try_send(HubCmd::TestRun(Box::new(|| {}))).unwrap(); }
    assert!(t.reader_push(b"after-controls"));
    t.unstall(); c6_wait(&t);
    assert_eq!(t.status().c6_rx_batches.load(Ordering::Relaxed) - batches, 1,
        "V053-20db01f-3：零 RX 的一輪不能多算一批");
}


#[test]
fn c6_x17_accept_boundary_excludes_rx_deferred_across_rounds() {
    let t = HubHarness::tcp("COM0");
    t.hub.cmd.try_send(HubCmd::StartListener).unwrap(); t.settle();
    let old = t.fake.connect(); t.settle();
    let cid = connected_cid(&t);
    t.stall();
    for _ in 0..65 { assert!(t.reader_push(b"R")); }
    t.hub.out(cid, OutItem::Control(b"C".to_vec()));
    let new = t.fake.connect();
    t.unstall(); t.settle();
    assert_eq!(old.written(), [TELNET_GREETING.as_slice(), &[b'R'; 65], b"C"].concat());
    assert_eq!(new.written(), TELNET_GREETING,
        "V053-8cb89bb-1：accept 前入列的第 65 塊也不得回放給新連線");
    assert!(t.reader_push(b"after")); t.settle();
    assert_eq!(new.written(), [TELNET_GREETING.as_slice(), b"after"].concat());
}

#[test]
fn c6_x17_scan_boundary_discards_deferred_display_but_keeps_control() {
    let t = HubHarness::pty("COM0");
    let fast = t.adopt_pty_with(FakeIo::unbounded());
    let slow = t.adopt_pty_with(FakeIo::stalled());
    t.fake.set_held(Some(Default::default())); t.settle();
    t.advance(Duration::from_millis(5950)); t.settle(); t.stall();
    for _ in 0..65 { assert!(t.reader_push(b"R")); }
    t.hub.out(slow.client_id(), OutItem::Control(b"C".to_vec()));
    t.clock.advance_now(Duration::from_millis(50));
    t.unstall(); t.settle();
    assert_eq!(fast.written(), vec![b'R'; 65], "掃描前後都保留可寫端的交付機會");
    assert_eq!(t.ring_display_bytes(&slow.client_id()), 0,
        "V053-8cb89bb-2：掃描清空涵蓋尚未 fan-out 的第 65 塊");
    assert!(slow.written().is_empty());
    slow.set_tx_capacity(1024); t.settle();
    assert_eq!(slow.written(), b"C", "只清 Display，保留跨輪控制");
    assert!(t.reader_push(b"after")); t.settle();
    assert_eq!(slow.written(), b"Cafter", "清空界線之後的新 RX 仍交付");
}
