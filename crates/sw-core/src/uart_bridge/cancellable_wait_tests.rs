//! 固定插入判定到停放之間的狀態變更；沒有通知時立即失敗，不靠時鐘推進或排程運氣。
use super::*;
use sw_proto::pyre::{compile, PyFlags};

#[derive(Default)]
struct ProbeClock(AtomicU64);

impl Clock for ProbeClock {
    fn mono_ns(&self) -> u64 {
        7_000_000_000
    }
    fn sleep(&self, _: Duration) {
        panic!("不應輪詢或睡眠");
    }
    fn wait_until_or_cancel(&self, _: u64, wake: &Receiver<()>) -> bool {
        self.0.fetch_add(1, Ordering::SeqCst);
        assert_eq!(wake.try_recv(), Ok(()), "睡前重驗後的變更必須保留喚醒");
        false
    }
    fn wall_unix_us(&self) -> i64 {
        0
    }
    fn local_utc_offset_s(&self) -> i32 {
        0
    }
    fn subscribe_changes(&self) -> sw_pal::clock::ClockChanges {
        sw_pal::clock::never_changes()
    }
}

#[derive(Clone, Copy, Debug)]
enum Waiter {
    Regex,
    Login,
    Shutdown,
    AfterEnd,
    FinalCheck,
    FinalAfterEnd,
}

const EVENTS: [CancellableWaitEvent; 4] = [
    CancellableWaitEvent::Snapshot,
    CancellableWaitEvent::Judged(false),
    CancellableWaitEvent::WakeDrained,
    CancellableWaitEvent::BeforeSleep,
];
const WAITERS: [Waiter; 6] = [
    Waiter::Regex,
    Waiter::Login,
    Waiter::Shutdown,
    Waiter::AfterEnd,
    Waiter::FinalCheck,
    Waiter::FinalAfterEnd,
];

fn wait(rx: &RxShared, kind: Waiter, clock: &ProbeClock, cancel: &RunCancel) -> WaitOutcome {
    let re = compile("(?m)^# $", PyFlags(0)).unwrap();
    let timeout = Duration::from_secs(2);
    let outcome = match kind {
        Waiter::Regex => return rx.wait_for_regex_cancellable(&re, None, timeout, clock, cancel),
        Waiter::Login => {
            return rx.wait_for_regex_cleaned_first_cancellable(&re, None, timeout, clock, cancel)
        }
        Waiter::Shutdown => rx.wait_for_regex_end_from_shutdown_cancellable(&re, 0, timeout, clock),
        Waiter::AfterEnd => {
            rx.wait_for_regex_end_after_from_shutdown_cancellable(&re, 0, 0, timeout, clock)
        }
        Waiter::FinalCheck => {
            rx.wait_for_regex_end_from_shutdown_cancellable_final_check(&re, 0, timeout, clock)
        }
        Waiter::FinalAfterEnd => rx.wait_for_regex_end_after_from_shutdown_cancellable_final_check(
            &re, 0, 0, timeout, clock,
        ),
    };
    match outcome {
        WaitMatchOutcome::Matched { .. } => WaitOutcome::Matched,
        WaitMatchOutcome::Cancelled => WaitOutcome::Cancelled,
        WaitMatchOutcome::TimedOut => WaitOutcome::TimedOut,
    }
}

#[test]
fn rx_publication_between_snapshot_and_clock_entry_is_not_lost() {
    for kind in WAITERS {
        for event in EVENTS {
            let rx = RxShared::new(1024, 0);
            let weak = Arc::downgrade(&rx);
            let fired = Arc::new(AtomicBool::new(false));
            let seen = fired.clone();
            rx.set_cancellable_wait_hook_for_test(Some(Arc::new(move |at| {
                if at == event && !seen.swap(true, Ordering::SeqCst) {
                    weak.upgrade()
                        .unwrap()
                        .append(b"\r\n# ", 7_000_000_000, 1, 2);
                }
            })));
            let clock = ProbeClock::default();
            let cancel = RunCancel::new(&rx);
            assert_eq!(
                wait(&rx, kind, &clock, &cancel),
                WaitOutcome::Matched,
                "{kind:?}／{event:?}"
            );
            assert!(fired.load(Ordering::SeqCst));
            assert_eq!(
                clock.0.load(Ordering::SeqCst),
                u64::from(event == CancellableWaitEvent::BeforeSleep)
            );
        }
    }
}

#[test]
fn cancellation_between_snapshot_and_clock_entry_is_not_lost() {
    for kind in WAITERS {
        for event in EVENTS {
            let rx = RxShared::new(1024, 0);
            let cancel = RunCancel::new(&rx);
            let trigger = cancel.clone();
            let weak = Arc::downgrade(&rx);
            let fired = Arc::new(AtomicBool::new(false));
            let seen = fired.clone();
            rx.set_cancellable_wait_hook_for_test(Some(Arc::new(move |at| {
                if at == event && !seen.swap(true, Ordering::SeqCst) {
                    match kind {
                        Waiter::Regex | Waiter::Login => trigger.trigger(),
                        _ => weak.upgrade().unwrap().cancel_shutdown_waits(),
                    }
                }
            })));
            let clock = ProbeClock::default();
            assert_eq!(
                wait(&rx, kind, &clock, &cancel),
                WaitOutcome::Cancelled,
                "{kind:?}／{event:?}"
            );
            assert!(fired.load(Ordering::SeqCst));
            assert_eq!(
                clock.0.load(Ordering::SeqCst),
                u64::from(event == CancellableWaitEvent::BeforeSleep)
            );
        }
    }
}

#[test]
fn login_rechecks_secret_revision_after_negative_judgement() {
    for event in EVENTS {
        let rx = RxShared::new(1024, 0);
        let secret_before = rx.secret_echo_revision.load(Ordering::Acquire);
        let weak = Arc::downgrade(&rx);
        let fired = Arc::new(AtomicBool::new(false));
        let seen = fired.clone();
        rx.set_cancellable_wait_hook_for_test(Some(Arc::new(move |at| {
            if at == event && !seen.swap(true, Ordering::SeqCst) {
                weak.upgrade().unwrap().disarm_secret_echo_for_login_end();
            }
        })));
        let clock = ProbeClock::default();
        let mut checks = 0;
        let outcome = rx.wait_login_window_cancellable(
            None,
            0,
            Duration::from_secs(2),
            &clock,
            &RunCancel::new(&rx),
            &mut |_| {
                checks += 1;
                checks > 1 && rx.secret_echo_revision.load(Ordering::Acquire) != secret_before
            },
        );
        assert_eq!(outcome, WaitOutcome::Matched, "{event:?}");
        assert_eq!(checks, 2);
        assert!(fired.load(Ordering::SeqCst));
        assert_eq!(
            clock.0.load(Ordering::SeqCst),
            u64::from(event == CancellableWaitEvent::BeforeSleep)
        );
    }
}

#[test]
fn login_rechecks_human_generation_after_snapshot() {
    for event in EVENTS {
        let rx = RxShared::new(1024, 0);
        let weak = Arc::downgrade(&rx);
        let fired = Arc::new(AtomicBool::new(false));
        let seen = fired.clone();
        rx.set_cancellable_wait_hook_for_test(Some(Arc::new(move |at| {
            if at == event && !seen.swap(true, Ordering::SeqCst) {
                weak.upgrade()
                    .unwrap()
                    .record_human_tx_for_test(b"x", &ProbeClock::default());
            }
        })));
        let clock = ProbeClock::default();
        let outcome = rx.wait_login_window_cancellable(
            None,
            0,
            Duration::from_secs(2),
            &clock,
            &RunCancel::new(&rx),
            &mut |window| window.human.generation > 0,
        );
        assert_eq!(outcome, WaitOutcome::Matched, "{event:?}");
        assert!(fired.load(Ordering::SeqCst));
        assert_eq!(
            clock.0.load(Ordering::SeqCst),
            u64::from(event == CancellableWaitEvent::BeforeSleep)
        );
    }
}
