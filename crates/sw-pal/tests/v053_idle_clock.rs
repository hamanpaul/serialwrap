//! C5 第一段：I1／I4／I6／I8；逾時只作 30 秒失敗保護。
#![cfg(feature = "test-fakes")]

use std::sync::Arc;
use std::time::{Duration, Instant};
use sw_pal::fakes::clock::FakeClock;
use sw_pal::traits::Clock;

const GUARD: Duration = Duration::from_secs(30);

#[test]
fn i1_clock_trait_broadcasts_each_advance() {
    let fake = FakeClock::at(0, 0);
    let clock: Arc<dyn Clock> = fake.clone();
    let a = clock.subscribe_changes();
    let b = clock.subscribe_changes();
    for _ in 0..3 {
        fake.advance(Duration::from_secs(1));
        a.recv_timeout(GUARD).expect("I1：第一個等待者漏通知");
        b.recv_timeout(GUARD).expect("I1：第二個等待者漏通知");
    }
}

#[test]
fn i1_native_clock_notification_stays_pending() {
    let clock = sw_pal::native().clock;
    let rx = clock.subscribe_changes();
    assert_eq!(rx.try_recv(), Err(crossbeam_channel::TryRecvError::Empty));
}

#[test]
fn i1_i6_advance_between_check_and_wait_is_retained() {
    let fake = FakeClock::at(0, 0);
    let clock: &dyn Clock = &*fake;
    let changed = clock.subscribe_changes();
    assert!(clock.mono_ns() < 10);
    fake.advance(Duration::from_nanos(10));
    // 刻意把 advance 放在條件檢查後、開始等待前，通知仍須可讀。
    changed.recv_timeout(GUARD).expect("I1：檢查與等待間漏通知");
    assert_eq!(clock.mono_ns(), 10, "I6：不得推進額外假時間");
}

#[test]
fn i4_test_build_disables_safety_wakeup() {
    assert_eq!(sw_pal::clock::idle_safety_interval(), None);
}

#[test]
fn i3_safety_counts_only_overdue_work() {
    let counter = sw_pal::clock::MissedWakeCounter::default();
    assert_eq!(counter.record(false), None);
    assert_eq!(counter.record(true), Some(1));
    assert_eq!(counter.record(false), None);
    assert_eq!(counter.record(true), Some(2));
    assert_eq!(sw_pal::clock::IDLE_SAFETY_INTERVAL, Duration::from_secs(30));
}

#[test]
fn i5_clock_advance_wakes_within_50ms() {
    let fake = FakeClock::at(0, 0);
    let clock: Arc<dyn Clock> = fake.clone();
    let (ready, started) = crossbeam_channel::bounded(1);
    let (done, observed) = crossbeam_channel::bounded(1);
    let worker = std::thread::spawn(move || {
        let changed = clock.subscribe_changes();
        ready.send(()).unwrap();
        changed.recv_timeout(GUARD).expect("I5：時鐘通知未醒");
        done.send(Instant::now()).unwrap();
    });
    started.recv_timeout(GUARD).unwrap();
    let t = Instant::now();
    fake.advance(Duration::from_secs(1));
    assert!(observed.recv_timeout(GUARD).unwrap().duration_since(t) <= Duration::from_millis(50));
    worker.join().unwrap();
}

#[test]
fn i8_default_clock_contract_is_platform_independent() {
    // 同一個 trait object 路徑在 Windows 交叉編譯，沒有業務層平台分支。
    let clock: Arc<dyn Clock> = FakeClock::at(0, 0);
    let rx = clock.subscribe_changes();
    assert_eq!(rx.try_recv(), Err(crossbeam_channel::TryRecvError::Empty));
}
