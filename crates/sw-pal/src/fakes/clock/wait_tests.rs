//! 直接交握真正 threaded FakeClock 的 Select 路徑；不靠睡眠、重試或假時間前進。
use super::*;
use crossbeam_channel::{bounded, Receiver, TrySendError};
use std::sync::atomic::AtomicUsize;

fn run(clock: &Arc<FakeClock>, wake: Receiver<()>) {
    let (done_tx, done_rx) = bounded(1);
    let worker_clock = clock.clone();
    let worker = std::thread::spawn(move || {
        done_tx
            .send(worker_clock.wait_until_or_cancel(9_000_000_000, &wake))
            .unwrap();
    });
    let outcome = done_rx.recv_timeout(Duration::from_secs(10));
    if outcome.is_err() {
        // 只讓失敗的等待者退出，以便 join；不得把安全網清理當作成功路徑。
        clock.advance_now(Duration::from_secs(2));
    }
    worker.join().unwrap();
    assert_eq!(outcome, Ok(false), "喚醒必須在不推進時鐘下完成");
    assert_eq!(clock.mono_ns(), 7_000_000_000);
}

#[test]
fn queued_wake_survives_clock_subscription() {
    let clock = FakeClock::at(7_000_000_000, 0);
    let (tx, rx) = bounded(1);
    tx.send(()).unwrap();
    run(&clock, rx);
    assert_eq!(clock.sleeps.lock().unwrap().len(), 1);
}

#[test]
fn wake_before_select_is_not_lost() {
    let clock = FakeClock::at(7_000_000_000, 0);
    let (tx, rx) = bounded(1);
    clock.set_threaded_wait_hook_for_test(Some(Arc::new(move |at| {
        if at == ThreadedWaitEvent::BeforeSelect {
            tx.send(()).unwrap();
        }
    })));
    run(&clock, rx);
    assert_eq!(clock.sleeps.lock().unwrap().len(), 1);
}

#[test]
fn select_ready_does_not_consume_wake() {
    let clock = FakeClock::at(7_000_000_000, 0);
    let (tx, rx) = bounded(1);
    let watched = rx.clone();
    let selected = Arc::new(AtomicUsize::new(0));
    let consumed = Arc::new(AtomicUsize::new(0));
    let selected_hook = selected.clone();
    let consumed_hook = consumed.clone();
    clock.set_threaded_wait_hook_for_test(Some(Arc::new(move |at| match at {
        ThreadedWaitEvent::BeforeSelect => tx.send(()).unwrap(),
        ThreadedWaitEvent::SelectedWake => {
            selected_hook.fetch_add(1, Ordering::SeqCst);
            assert!(!watched.is_empty());
            assert_eq!(tx.try_send(()), Err(TrySendError::Full(())));
        }
        ThreadedWaitEvent::WakeConsumed => {
            consumed_hook.fetch_add(1, Ordering::SeqCst);
            assert!(watched.is_empty());
        }
        ThreadedWaitEvent::SelectedAdvance => panic!("沒有時鐘通知"),
    })));
    run(&clock, rx);
    assert_eq!(selected.load(Ordering::SeqCst), 1);
    assert_eq!(consumed.load(Ordering::SeqCst), 1);
}

#[test]
fn wake_after_advance_selection_survives_next_select() {
    let clock = FakeClock::at(7_000_000_000, 0);
    let weak = Arc::downgrade(&clock);
    let (tx, rx) = bounded(1);
    let before_select = Arc::new(AtomicUsize::new(0));
    let before_hook = before_select.clone();
    clock.set_threaded_wait_hook_for_test(Some(Arc::new(move |at| {
        match at {
            ThreadedWaitEvent::BeforeSelect if before_hook.fetch_add(1, Ordering::SeqCst) == 0 => {
                // 送出一筆真正的 clock 通知，但 mono 不動；Select 只能先選到它。
                weak.upgrade().unwrap().advance_now(Duration::ZERO);
            }
            ThreadedWaitEvent::SelectedAdvance => tx.send(()).unwrap(),
            _ => {}
        }
    })));
    run(&clock, rx);
    assert_eq!(before_select.load(Ordering::SeqCst), 2);
    assert_eq!(clock.sleeps.lock().unwrap().len(), 2);
}
