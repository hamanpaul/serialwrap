//! issue 329（BC-39 L1、L2）：ConsoleHub 的「關閉保留以外的全部 console」（`HubHandle::close_all_except`）。
//!
//! 保留的 console fd 不關、收發不中斷；其餘照 close-all 關閉；close 世代照常遞增；呼叫端永不阻塞。
#![cfg(feature = "test-fakes")]
mod support;

use std::time::{Duration, Instant};

use support::hub::*;
use sw_pal::fakes::console::FakeIo;

const RX: &[u8] = b"boot log\r\n";

/// 已收養的兩個 console：保留其一，另一個關閉；保留者之後照常收到 RX、輸入照常送進 data lane；close 世代 +1。
#[test]
fn l1_close_all_except_keeps_listed_console() {
    let h = HubHarness::pty("COM0");
    let kept = h.adopt_pty_with(FakeIo::unbounded());
    let closed = h.adopt_pty_with(FakeIo::unbounded());
    h.settle();
    let gen = h.hub.close_generation();
    h.hub.close_all_except(&[kept.client_id()]);
    assert_eq!(h.hub.close_generation(), gen + 1);
    h.settle();
    assert!(!kept.closed(), "保留的 console fd 不關");
    assert!(closed.closed(), "保留以外的照舊關閉");
    assert!(h.reader_push(RX));
    h.settle();
    assert_eq!(kept.written(), RX.to_vec(), "保留者照常收到 UART 輸出");
    assert_eq!(closed.written_len(), 0);
    kept.push_input(b"k");
    h.settle();
    assert!(
        h.data_events().iter().any(|e| matches!(
            e,
            sw_core::mailbox::DataEvent::ConsoleInputBytes { client_id, bytes, .. }
                if *client_id == kept.client_id() && bytes == b"k"
        )),
        "保留者的輸入照常送進 data lane（是否送出由 core 決定）"
    );
}

/// 保留的 console 收養仍在控制佇列（close-all 早於 AdoptPty 處理）：照樣收養，不被世代核對丟棄；未保留者照 issue 354 丟棄。
#[test]
fn l1_kept_console_adopted_after_close_all_except() {
    let h = HubHarness::pty("COM0");
    h.stall();
    let kept = h.adopt_pty_with(FakeIo::unbounded());
    let dropped = h.adopt_pty_with(FakeIo::unbounded());
    h.hub.close_all_except(&[kept.client_id()]);
    h.unstall();
    h.settle();
    assert!(h.reader_push(RX));
    h.settle();
    assert!(!kept.closed());
    assert_eq!(kept.written(), RX.to_vec());
    assert!(dropped.closed(), "未保留的在途收養照 issue 354 丟棄");
    assert_eq!(dropped.written_len(), 0);
}

/// 保留的 close-all 之後、hub 處理前又來一次不保留的 close-all：全部關閉（保留只在世代沒變時有效）。
#[test]
fn l1_plain_close_all_after_except_closes_everything() {
    let h = HubHarness::pty("COM0");
    let a = h.adopt_pty_with(FakeIo::unbounded());
    h.settle();
    h.stall();
    let b = h.adopt_pty_with(FakeIo::unbounded());
    h.hub.close_all_except(&[a.client_id(), b.client_id()]);
    h.hub.close_all();
    h.unstall();
    h.settle();
    assert!(a.closed());
    assert!(b.closed(), "之後的 close-all 不保留任何 console，在途收養也丟棄");
}

/// 兩次保留請求在 hub 處理前合併：取交集。
#[test]
fn l1_two_except_requests_intersect() {
    let h = HubHarness::pty("COM0");
    let a = h.adopt_pty_with(FakeIo::unbounded());
    let b = h.adopt_pty_with(FakeIo::unbounded());
    h.settle();
    h.stall();
    h.hub.close_all_except(&[a.client_id(), b.client_id()]);
    h.hub.close_all_except(&[a.client_id()]);
    h.unstall();
    h.settle();
    assert!(!a.closed());
    assert!(b.closed());
}

/// 已收養的保留者在之後的 close-all 照常關閉（保留不留下永久豁免）。
#[test]
fn l1_kept_console_closed_by_later_close_all() {
    let h = HubHarness::pty("COM0");
    h.stall();
    let a = h.adopt_pty_with(FakeIo::unbounded());
    h.hub.close_all_except(&[a.client_id()]);
    h.unstall();
    h.settle();
    assert!(!a.closed());
    h.hub.close_all();
    h.settle();
    assert!(a.closed());
}

/// L2：hub 停住（console 讀寫塞住、critical 尚未處理）時 `close_all_except` 立即返回，不等 hub。
#[test]
fn l2_close_all_except_never_blocks_on_stalled_hub() {
    let h = HubHarness::pty("COM0");
    let stuck = h.adopt_pty_with(FakeIo::stalled());
    h.settle();
    // 讓 console 有塞住的待寫輸出。筆數不多：hub 每處理一筆 RX 都會被 `SERIALWRAP_TEST_SETTLE_DELAY_MS=hub=…`
    // 拖慢，筆數多時 hub 走不到 `stall()` 的 2 s 上限之內。
    for _ in 0..8 {
        assert!(h.reader_push(&[b'x'; 4096]));
    }
    h.stall();
    let started = Instant::now();
    h.hub.close_all_except(&[stuck.client_id()]);
    assert!(
        started.elapsed() < Duration::from_millis(100),
        "close_all_except 不得等 hub：{:?}",
        started.elapsed()
    );
    h.unstall();
    h.settle();
    assert!(!stuck.closed());
}

fn barriers(h: &HubHarness) -> Vec<(u64, Vec<sw_core::mailbox::BarrierDrop>)> {
    h.data_events()
        .into_iter()
        .filter_map(|e| match e {
            sw_core::mailbox::DataEvent::ConsoleInputBarrier { token, dropped } => Some((token, dropped)),
            _ => None,
        })
        .collect()
}

fn input_bytes(h: &HubHarness, cid: &str) -> Vec<u8> {
    h.data_events()
        .into_iter()
        .filter_map(|e| match e {
            sw_core::mailbox::DataEvent::ConsoleInputBytes { client_id, bytes, .. } if client_id == cid => Some(bytes),
            _ => None,
        })
        .flatten()
        .collect()
}

/// L3：屏障前還在 PTY 內（hub 尚未讀）的輸入由 hub 讀掉、只回報 bytes 數，不會以 `ConsoleInputBytes` 送出；屏障排在
/// 此前已送出的輸入之後。
#[test]
fn l3_input_barrier_drains_unread_pty_input() {
    let h = HubHarness::pty("COM0");
    let c = h.adopt_pty_with(FakeIo::unbounded());
    h.settle();
    c.push_input(b"early");
    h.settle();
    h.stall();
    c.push_input(b"typed-while-released");
    assert!(h.hub.input_barrier(1));
    h.unstall();
    h.settle();
    assert_eq!(input_bytes(&h, &c.client_id()), b"early".to_vec(), "屏障前讀到的字不得以輸入送出");
    let got = barriers(&h);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, 1);
    assert_eq!(got[0].1.len(), 1);
    assert_eq!(got[0].1[0].client_id, c.client_id());
    assert_eq!(got[0].1[0].bytes, b"typed-while-released".len());
    let events = h.data_events();
    let barrier_at = events
        .iter()
        .position(|e| matches!(e, sw_core::mailbox::DataEvent::ConsoleInputBarrier { .. }))
        .expect("barrier");
    let early_at = events
        .iter()
        .position(|e| matches!(e, sw_core::mailbox::DataEvent::ConsoleInputBytes { .. }))
        .expect("early");
    assert!(early_at < barrier_at, "屏障排在此前的輸入之後");
    // 屏障之後打的字照常送出。
    c.push_input(b"after");
    h.settle();
    assert_eq!(input_bytes(&h, &c.client_id()), b"earlyafter".to_vec());
    assert!(!c.closed());
}

/// L3：沒有任何 console 時屏障照樣送回（core 不會一直等）；多次請求只送最新者。
#[test]
fn l3_input_barrier_without_consoles_and_coalesced() {
    let h = HubHarness::pty("COM0");
    h.stall();
    assert!(h.hub.input_barrier(3));
    assert!(h.hub.input_barrier(4));
    h.unstall();
    h.settle();
    let got = barriers(&h);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, 4);
    assert!(got[0].1.is_empty());
}
