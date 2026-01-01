//! issue 354：PTY console 在 hub 收養前就被 close／close-all，hub 必須丟棄而非事後收養。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::atomic::Ordering;

use support::hub::*;
use sw_pal::fakes::console::FakeIo;
use sw_proto::constants::CONSOLE_HUB_CTRL_QUEUE;

const RX: &[u8] = b"boot log\r\n";

/// 第 1 列：close 早於收養 → 不收養、PTY 替身已關閉、0 bytes。
#[test]
fn i354_close_before_adopt_drops_pty() {
    let h = HubHarness::pty("COM0");
    h.stall();
    let c = h.adopt_pty_with(FakeIo::unbounded());
    h.hub.close(&c.client_id());
    h.unstall();
    h.settle();
    assert!(h.reader_push(RX));
    h.settle();
    assert!(c.closed(), "未收養的 PTY 必須已釋放");
    assert_eq!(c.written_len(), 0);
    assert_eq!(h.status().closed_markers.load(Ordering::Acquire), 0, "命中即移除");
}

/// 第 2 列：close_all 早於收養 → 同第 1 列。
#[test]
fn i354_close_all_before_adopt_drops_pty() {
    let h = HubHarness::pty("COM0");
    h.stall();
    let c = h.adopt_pty_with(FakeIo::unbounded());
    h.hub.close_all();
    h.unstall();
    h.settle();
    assert!(h.reader_push(RX));
    h.settle();
    assert!(c.closed(), "未收養的 PTY 必須已釋放");
    assert_eq!(c.written_len(), 0);
}

/// 第 3 列（對照）：已收養後才 close → 已關閉、0 bytes。
#[test]
fn i354_close_after_adopt_unchanged() {
    let h = HubHarness::pty("COM0");
    let c = h.adopt_pty_with(FakeIo::unbounded());
    h.settle();
    assert!(!c.closed());
    h.hub.close(&c.client_id());
    h.settle();
    assert!(h.reader_push(RX));
    h.settle();
    assert!(c.closed());
    assert_eq!(c.written_len(), 0);
}

/// 第 4 列：先前被關閉的 client 不影響之後以新 client id 收養的 console。
#[test]
fn i354_new_client_after_early_close_receives_rx() {
    let h = HubHarness::pty("COM0");
    h.stall();
    let early = h.adopt_pty_with(FakeIo::unbounded());
    h.hub.close(&early.client_id());
    let later = h.adopt_pty_with(FakeIo::unbounded());
    h.unstall();
    h.settle();
    assert!(h.reader_push(RX));
    h.settle();
    assert!(early.closed());
    assert_eq!(early.written_len(), 0);
    assert!(!later.closed());
    assert!(later.written_len() > 0, "新 client 必須收到 RX");
}

/// 第 5 列：標記有固定上限，之後的正常收養仍收到 RX。
#[test]
fn i354_close_markers_bounded() {
    let h = HubHarness::pty("COM0");
    for i in 0..(CONSOLE_HUB_CTRL_QUEUE + 20) {
        h.hub.close(&format!("ghost{i}"));
        if i % 8 == 0 {
            h.settle();
        }
    }
    h.settle();
    let n = h.status().closed_markers.load(Ordering::Acquire);
    assert!(n <= CONSOLE_HUB_CTRL_QUEUE, "標記數 {n} 超過上限");
    assert_eq!(n, CONSOLE_HUB_CTRL_QUEUE, "已滿時淘汰最舊、維持上限");
    let c = h.adopt_pty_with(FakeIo::unbounded());
    h.settle();
    assert!(h.reader_push(RX));
    h.settle();
    assert!(!c.closed());
    assert!(c.written_len() > 0);
}
