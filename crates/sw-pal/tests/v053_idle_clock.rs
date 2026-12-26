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

/// I1／I5／I6：直接覆蓋 trait 的預設等待，固定舊時間讀取與 select 之間的空窗。
#[test]
fn i1_i5_i6_default_wait_retains_advance_after_old_time_read() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use crossbeam_channel::{bounded, Receiver, Sender};

    struct PausedRead {
        inner: Arc<FakeClock>,
        first: AtomicBool,
        read: Sender<()>,
        resume: Receiver<()>,
    }
    impl Clock for PausedRead {
        fn subscribe_changes(&self) -> sw_pal::clock::ClockChanges { self.inner.subscribe_changes() }
        fn mono_ns(&self) -> u64 {
            let old = self.inner.mono_ns();
            if self.first.swap(false, Ordering::SeqCst) {
                self.read.send(()).unwrap();
                self.resume.recv_timeout(GUARD).expect("放行第一次舊時間讀取");
            }
            old
        }
        fn sleep(&self, _: Duration) { unreachable!("預設等待不得依賴 sleep"); }
        fn wall_unix_us(&self) -> i64 { self.inner.wall_unix_us() }
        fn local_utc_offset_s(&self) -> i32 { self.inner.local_utc_offset_s() }
        // 刻意不覆寫 wait_until_or_cancel，必須測到本輪新增的 recv(changed)。
    }
    let fake = FakeClock::at(0, 0);
    let (read, old_read) = bounded(1);
    let (resume, paused) = bounded(1);
    let clock = PausedRead { inner: fake.clone(), first: AtomicBool::new(true), read, resume: paused };
    let (cancel, cancelled) = bounded(1);
    let (finished, done) = bounded(1);
    // 300 秒牆鐘期限大於失敗保護；通過只能來自假時鐘通知。
    let deadline = Duration::from_secs(300);
    let worker = std::thread::spawn(move || {
        let reached = clock.wait_until_or_cancel(deadline.as_nanos() as u64, &cancelled);
        finished.send((reached, Instant::now())).unwrap();
    });
    old_read.recv_timeout(GUARD).unwrap();
    let advanced = Instant::now();
    fake.advance(deadline);
    std::thread::sleep(Duration::from_millis(80)); // J4：放行前的觀測者延遲不得計入。
    resume.send(()).unwrap();
    let observed = done.recv_timeout(GUARD);
    // 即使通知被移除，仍先取消並 join，再斷言，避免紅燈遺留 300 秒等待者。
    if observed.is_err() { cancel.send(()).unwrap(); }
    worker.join().unwrap();
    let (reached, at) = observed.expect("I1：預設等待漏掉空窗內的時鐘通知");
    assert!(reached, "I6：假時鐘已到期限應回 true");
    assert!(at.duration_since(advanced) <= Duration::from_millis(50), "I5：期限喚醒過慢");
    assert_eq!(fake.mono_ns(), deadline.as_nanos() as u64, "I6：不得額外推進時間");
}
