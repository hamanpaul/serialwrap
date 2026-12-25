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
    for _ in 0..64 {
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
