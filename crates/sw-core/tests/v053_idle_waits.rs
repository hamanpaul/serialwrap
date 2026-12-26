//! C5 第一段 I2～I8：由實際等待點回報參數，再送事件；不以 sleep 猜測停放。
#![cfg(feature = "test-fakes")]
mod support;
mod common;
#[path = "common/matcher_ctx.rs"]
mod matcher_ctx;
#[path = "common/login_rig.rs"]
mod login_rig;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use crossbeam_channel::{bounded, unbounded, Receiver, Sender};
use sw_core::custody::{ActorId, ReaperCallback, ReaperCmd, ReaperThread};
use sw_core::drain::WorkerStoppedReceipt;
use sw_core::mailbox::{control_channel_unbounded, ControlEvent, ControlSender};
use sw_core::event_engine::matcher::MatcherWorker;
use sw_pal::traits::WatcherEvent;

const GUARD: Duration = Duration::from_secs(30);
const LATENCY: Duration = Duration::from_millis(50);

fn recv<T>(rx: &Receiver<T>) -> T { rx.recv_timeout(GUARD).expect("明確事件未到達") }

#[test]
fn i2_i4_manager_waits_without_periodic_timeout() {
    let rig = support::ManagerRig::templates_only();
    let waits = rig.clock.subscribe_idle_waits();
    assert_eq!(recv(&waits), ("session-manager", None));
}

#[test]
fn i5_manager_watcher_delta_wakes_within_50ms() {
    let rig = support::ManagerRig::templates_only();
    let waits = rig.clock.subscribe_idle_waits();
    recv(&waits);
    let (tx, ack) = bounded(1);
    let t = Instant::now();
    rig.mgr.watcher_sender().send(WatcherEvent::Delta {
        added: vec![], removed: vec![], snapshot: vec![], ack: Some(tx),
    }).unwrap();
    assert!(recv(&ack));
    assert!(t.elapsed() <= LATENCY);
}

struct ReaperEvents { waits: Sender<Option<Duration>>, commands: Sender<()> }
impl ReaperCallback for ReaperEvents {
    fn observe_idle_wait(&self, timeout: Option<Duration>) { self.waits.send(timeout).unwrap(); }
    fn handle_cmd(&self, _: ReaperCmd, _: &ControlSender) -> usize { self.commands.send(()).unwrap(); 0 }
    fn handle_worker_stopped(&self, _: WorkerStoppedReceipt) { self.commands.send(()).unwrap(); }
}

#[test]
fn i2_i4_i5_i6_reaper_wait_command_receipt_and_stop() {
    let (cmd, commands) = unbounded();
    let (events, event_rx) = control_channel_unbounded();
    let (wait_tx, waits) = unbounded();
    let (handled, done) = unbounded();
    let mut reaper = ReaperThread::start(commands, event_rx, events.clone(), Arc::new(ReaperEvents {
        waits: wait_tx, commands: handled,
    }));
    assert_eq!(recv(&waits), None, "I2／I4：回收者不得輪詢");
    let t = Instant::now();
    cmd.send(ReaperCmd::ActorExited { actor: ActorId::allocate() }).unwrap();
    recv(&done);
    assert!(t.elapsed() <= LATENCY, "I5：命令喚醒過慢");
    recv(&waits);
    let (reply, ack) = bounded(1);
    let expired = Arc::new(sw_core::mailbox::DrainExpiry::new());
    let t = Instant::now();
    events.send(ControlEvent::DrainDataBarrier { epoch: 1, rx_seq: 1, reply, expired: expired.clone() }).unwrap();
    assert_eq!(ack.recv_timeout(GUARD), Err(crossbeam_channel::RecvTimeoutError::Disconnected));
    assert!(expired.load(Ordering::Acquire));
    assert!(t.elapsed() <= LATENCY, "I5：收件喚醒過慢");
    recv(&waits);
    let t = Instant::now();
    events.send(ControlEvent::WorkerStopped(WorkerStoppedReceipt {
        epoch: 1, stop_id: sw_core::drain::StopId(0), ledger: Default::default(),
        unrecorded: vec![], wal_error: None, handle_closed: true, close_error: None,
    })).unwrap();
    recv(&done);
    assert!(t.elapsed() <= LATENCY, "I5：WorkerStopped 喚醒過慢");
    recv(&waits);
    let (stopped, stopped_rx) = bounded(1);
    let t = Instant::now();
    let worker = std::thread::spawn(move || { reaper.stop(); stopped.send(()).unwrap(); });
    recv(&stopped_rx);
    assert!(t.elapsed() <= LATENCY, "I6：停止不得等保底");
    worker.join().unwrap();
}

#[test]
fn i2_i4_i5_i6_i7_matcher_empty_rules_add_feed_and_stop() {
    let ctx = matcher_ctx::RecordingMatcherCtx::new();
    let waits = ctx.observe_waits();
    let worker = MatcherWorker::start(vec![], ctx.clone(), 8).unwrap();
    assert_eq!(recv(&waits), None, "I2／I4／I7：無規則時不可輪詢");
    worker.replace_rules(vec![matcher_ctx::rule_contains("x", &["ALL"])]).unwrap();
    recv(&waits); // 先收完規則更新的喚醒，下一筆等待回報才代表此行求值完成。
    let t = Instant::now();
    worker.feed_line("COM0", "x".into(), 1);
    recv(&waits); // 回到等待必定已完成此行的求值。
    assert_eq!(ctx.fires().len(), 1);
    assert!(t.elapsed() <= LATENCY, "I5：收行喚醒過慢");
    let (stopped, done) = bounded(1);
    let t = Instant::now();
    let thread = std::thread::spawn(move || { worker.stop(); stopped.send(()).unwrap(); });
    recv(&done);
    assert!(t.elapsed() <= LATENCY, "I6：停止不得等保底");
    thread.join().unwrap();
}

#[test]
fn i2_i4_i5_i6_endpoint_waits_for_io_or_shutdown() {
    let rig = Arc::new(support::flash_rig::FlashRig::posix_fake());
    assert_eq!(rig.next_endpoint_wait(), None, "I2／I4：端點不得輪詢");
    let t = Instant::now();
    rig.flasher_write(b"x");
    assert!(rig.next_endpoint_read().duration_since(t) <= LATENCY, "I5：flasher 寫入未喚醒端點");
    assert_eq!(rig.next_endpoint_wait(), None);
    let (stopped, done) = bounded(1);
    let owned = rig.clone();
    let t = Instant::now();
    let thread = std::thread::spawn(move || { stopped.send(owned.stop_endpoint()).unwrap(); });
    assert!(recv(&done).joined);
    assert!(t.elapsed() <= LATENCY, "I5／I6：端點停止不得等保底");
    thread.join().unwrap();
}

#[test]
fn i8_windows_endpoint_remains_absent() {
    let rig = support::flash_rig::FlashRig::windows_fake();
    assert!(!rig.endpoint_started());
    assert_eq!(rig.pty_creates(), 0);
}

#[test]
fn i1_wrapped_flash_clock_forwards_advance_notification() {
    let rig = support::flash_rig::FlashRig::posix_fake();
    let clock: Arc<dyn sw_pal::traits::Clock> = rig.clock.clone();
    let changed = clock.subscribe_changes();
    rig.clock.advance(Duration::from_secs(1));
    changed.recv_timeout(GUARD).expect("I1：包裝假時鐘必須轉送內層的前進通知");
}

#[test]
fn i1_script_clock_broadcasts_self_advance() {
    let rig = login_rig::LoginRig::new().build();
    let clock: Arc<dyn sw_pal::traits::Clock> = rig.clock.clone();
    let changed = clock.subscribe_changes();
    clock.sleep(Duration::from_millis(10));
    changed.recv_timeout(GUARD).expect("I1：腳本化時鐘自行前進後必須通知等待者");
}

#[test]
fn i5_manager_note_wakes_without_synchronous_pump() {
    let rig = support::ManagerRig::templates_only();
    let waits = rig.clock.subscribe_idle_waits();
    recv(&waits);
    let t = Instant::now();
    rig.mgr.note_sender_for_test().send(sw_core::session_core::ManagerNote::InteractiveClosed {
        interactive_id: "idle-test".into(),
    }).unwrap();
    assert_eq!(recv(&waits), ("session-manager", None));
    assert!(t.elapsed() <= LATENCY);
}

#[test]
fn i5_i6_manager_drop_wakes_parked_thread() {
    let rig = support::ManagerRig::templates_only();
    let clock = rig.clock.clone();
    let waits = clock.subscribe_idle_waits();
    recv(&waits);
    let t = Instant::now();
    drop(rig);
    assert_eq!(recv(&waits), ("session-manager-stopped", None));
    assert!(t.elapsed() <= LATENCY);
}

/// I2／I6：指令來源消失時仍要收完回條，等待集合不能保留「永遠就緒」的斷線來源。
#[test]
fn i2_reaper_disconnected_command_source_waits_for_receipt() {
    struct Pending {
        accepted: Sender<()>,
        observed: Sender<bool>,
    }
    impl ReaperCallback for Pending {
        fn handle_cmd(&self, _: ReaperCmd, _: &ControlSender) -> usize {
            self.accepted.send(()).unwrap();
            1
        }
        fn handle_worker_stopped(&self, _: WorkerStoppedReceipt) {}
        fn observe_command_wait(&self, stopping: bool, commands: &Receiver<ReaperCmd>) {
            if stopping {
                // 此時唯一指令已處理、唯一 sender 已消失，不會消費產品工作。
                let disconnected = matches!(commands.try_recv(), Err(crossbeam_channel::TryRecvError::Disconnected));
                let _ = self.observed.send(disconnected);
            }
        }
    }
    let (command, commands) = unbounded();
    let (events, event_rx) = control_channel_unbounded();
    let (accepted, ack) = bounded(1);
    let (observed, waits) = unbounded();
    let mut reaper = ReaperThread::start(commands, event_rx, events.clone(), Arc::new(Pending {
        accepted, observed,
    }));
    command.send(ReaperCmd::ActorExited { actor: ActorId::allocate() }).unwrap();
    recv(&ack);
    let changed = Instant::now();
    drop(command);
    let disconnected_wait = recv(&waits);
    let latency = changed.elapsed();
    // 先完成回條並收尾，再斷言；即使紅燈也不會留下 Drop 等待不存在的回條。
    events.send(ControlEvent::WorkerStopped(WorkerStoppedReceipt {
        epoch: 1, stop_id: sw_core::drain::StopId(0), ledger: Default::default(),
        unrecorded: vec![], wal_error: None, handle_closed: true, close_error: None,
    })).unwrap();
    let (stopped, done) = bounded(1);
    let thread = std::thread::spawn(move || { reaper.stop(); stopped.send(()).unwrap(); });
    recv(&done);
    thread.join().unwrap();
    assert!(!disconnected_wait, "I2：已斷線的指令來源仍註冊到 select，等待回條時會空轉");
    assert!(latency <= LATENCY, "I5：指令來源關閉後喚醒過慢：{latency:?}");
}

#[test]
fn i5_matcher_rule_update_wakes_within_50ms() {
    let ctx = matcher_ctx::RecordingMatcherCtx::new();
    let waits = ctx.observe_waits();
    let worker = MatcherWorker::start(vec![], ctx, 8).unwrap();
    recv(&waits);
    let changed = Instant::now();
    worker.replace_rules(vec![matcher_ctx::rule_contains("x", &["ALL"])]).unwrap();
    let awakened = waits.recv_timeout(GUARD);
    let latency = changed.elapsed();
    worker.stop();
    assert!(awakened.is_ok(), "I5：規則新增後未重新觀察等待狀態");
    assert!(latency <= LATENCY, "I5：規則新增後喚醒過慢：{latency:?}");
}

#[test]
fn i6_matcher_stop_budget_includes_wait_registration_stall() {
    use sw_core::event_engine::matcher::{MatcherContext, MatcherFire};
    use sw_core::event_engine::counter::Counter;
    use sw_proto::pyjson::PyDict;

    struct StalledWait {
        entered: Sender<()>,
        release: Receiver<()>,
        once: AtomicBool,
        warnings: Sender<String>,
        exited: Sender<()>,
    }
    impl Drop for StalledWait {
        fn drop(&mut self) { let _ = self.exited.try_send(()); }
    }
    impl MatcherContext for StalledWait {
        fn active_cmd_id(&self, _: &str) -> Option<String> { None }
        fn com_profile(&self, _: &str) -> Option<String> { None }
        fn now_ms(&self) -> i64 { 0 }
        fn emit_fire(&self, _: MatcherFire) { unreachable!("空規則沒有 fire"); }
        fn emit_event(&self, _: PyDict) { unreachable!("空規則沒有事件"); }
        fn counter_for(&self, _: &str) -> Counter { unreachable!("空規則沒有 counter"); }
        fn warn(&self, msg: &str) { self.warnings.send(msg.to_string()).unwrap(); }
        fn observe_idle_wait(&self, _: Option<Duration>) {
            if !self.once.swap(true, Ordering::SeqCst) {
                self.entered.send(()).unwrap();
                self.release.recv().expect("測試放行停住的等待註冊");
            }
        }
    }
    let (entered, ready) = bounded(1);
    let (release, paused) = bounded(1);
    let (warnings, warning_rx) = unbounded();
    let (exited, exit_rx) = bounded(1);
    let worker = MatcherWorker::start(vec![], Arc::new(StalledWait {
        entered, release: paused, once: AtomicBool::new(false), warnings, exited,
    }), 8).unwrap();
    recv(&ready);
    let (stopped, done) = bounded(1);
    let begun = Instant::now();
    let stop = std::thread::spawn(move || { worker.stop(); stopped.send(()).unwrap(); });
    let first = done.recv_timeout(GUARD);
    let latency = begun.elapsed();
    // 先放行並確認整個 worker 的 context 已釋放，紅燈也不留下停住的執行緒。
    release.send(()).unwrap();
    if first.is_err() { recv(&done); }
    stop.join().unwrap();
    recv(&exit_rx);
    assert!(first.is_ok(), "I6：stop 在原有 join 預算之外等 queue 鎖");
    assert!(latency >= Duration::from_secs(2) && latency <= Duration::from_secs(3), "I6：停止預算改變：{latency:?}");
    assert!(warning_rx.try_recv().unwrap().contains("2s"), "I6：停住的 worker 仍須回報既有 WARNING");
}

/// I4／I5／I6：關機兩階段各自喚醒；第二階段不得掩蓋第一階段漏通知。
#[test]
fn i5_i6_reaper_request_stop_and_allow_exit_wake_independently() {
    struct Phases { parked: Sender<(bool, Instant)>, exited: Sender<Instant> }
    impl ReaperCallback for Phases {
        fn observe_command_wait(&self, stopping: bool, _: &Receiver<ReaperCmd>) {
            self.parked.send((stopping, Instant::now())).unwrap();
        }
        fn handle_cmd(&self, _: ReaperCmd, _: &ControlSender) -> usize { unreachable!("此測試不送指令"); }
        fn handle_worker_stopped(&self, _: WorkerStoppedReceipt) { unreachable!("此測試沒有回條"); }
    }
    impl Drop for Phases {
        fn drop(&mut self) { let _ = self.exited.send(Instant::now()); }
    }
    // sender 保持存活；不得用斷線事件代替 request_stop／allow_exit 的通知。
    let (command, commands) = unbounded();
    let (events, event_rx) = control_channel_unbounded();
    let (parked, waits) = unbounded();
    let (exited, exit) = bounded(1);
    let mut reaper = ReaperThread::start(commands, event_rx, events, Arc::new(Phases { parked, exited }));
    assert!(!recv(&waits).0, "停止之前應停放在正常模式");
    let requested = Instant::now();
    reaper.request_stop();
    let stopping = waits.recv_timeout(GUARD);
    std::thread::sleep(Duration::from_millis(80)); // J4：模擬觀測者延遲。
    let stop_latency = stopping.as_ref().map(|(_, at)| at.duration_since(requested));
    let still_running = !reaper.is_finished_for_test() && exit.try_recv().is_err();
    // 上一個 stopping 回報就在 select 註冊前；尚未開放退出，已再次停放。
    let allowed = Instant::now();
    reaper.allow_exit();
    let exited = exit.recv_timeout(GUARD);
    let exit_latency = exited.as_ref().map(|at| at.duration_since(allowed));
    // 紅燈先回收；只在觀測結束後呼叫 stop，不能靠 stop 的額外通知通過。
    drop(command); // J4：共用 wake 分支失效時，斷線也能喚醒並退出。
    assert!(reaper.stop_until(Instant::now() + GUARD), "J4：清理逾時");
    assert_eq!(stopping.expect("I5：request_stop 單獨發出後沒有喚醒").0, true);
    assert!(still_running, "I6：allow_exit 前不得退出");
    assert!(stop_latency.unwrap() <= LATENCY, "I5：request_stop 喚醒過慢：{stop_latency:?}");
    assert!(exited.is_ok(), "I5：allow_exit 單獨發出後沒有退出");
    assert!(exit_latency.unwrap() <= LATENCY, "I5／I6：allow_exit 喚醒過慢：{exit_latency:?}");
}

/// J1：使用真正的義務與閘門；等待回報來自被測執行緒，清理也有期限。
struct DeliveryRig {
    delivery: std::sync::Mutex<sw_core::custody::Deliverer>,
    tx: ControlSender,
    waits: Sender<(Option<Instant>, Instant, usize)>,
    pause: std::sync::Mutex<Option<Receiver<()>>>,
}
impl sw_core::custody::DelivererCallback for DeliveryRig {
    fn subscribe_changes(&self) -> Receiver<()> { self.delivery.lock().unwrap().subscribe_changes() }
    fn step_delivery(&self) -> Option<Instant> {
        let mut d = self.delivery.lock().unwrap();
        let now = Instant::now();
        d.step_delivery("COM0", ActorId::for_test(1), &self.tx, now);
        if d.gate.handoff_freeze_state() != sw_core::admission::HandoffFreezeState::Open { return None; }
        d.obligations.values().map(|o| o.next_at).min()
    }
    fn observe_delivery_wait(&self, wait: Option<Instant>) {
        let attempts = self.delivery.lock().unwrap().attempts("COM0");
        self.waits.send((wait, Instant::now(), attempts)).unwrap();
        if let Some(resume) = self.pause.lock().unwrap().take() { let _ = resume.recv_timeout(GUARD); }
    }
}
fn delivery_rig() -> (Arc<DeliveryRig>, Receiver<(Option<Instant>, Instant, usize)>, sw_core::mailbox::ControlReceiver) {
    let (tx, rx) = sw_core::mailbox::control_channel(1);
    let (waits, observed) = unbounded();
    (Arc::new(DeliveryRig { delivery: std::sync::Mutex::new(sw_core::custody::Deliverer::default()),
        tx, waits, pause: std::sync::Mutex::new(None) }), observed, rx)
}
fn add_delivery(rig: &DeliveryRig, gen: u64) {
    rig.delivery.lock().unwrap().add_obligation("COM0", "fake-id", "fake-port", gen, ActorId::for_test(1));
}
fn stop_delivery(worker: &mut sw_core::custody::DelivererThread) {
    assert!(worker.stop_until(Instant::now() + GUARD), "J1／I6：停止逾時");
}
#[test]
fn j1_no_obligation_does_not_step_again_and_stop_wakes() {
    let (rig, waits, _rx) = delivery_rig();
    let mut worker = sw_core::custody::DelivererThread::start(rig);
    assert_eq!(recv(&waits).0, None);
    let extra = waits.recv_timeout(Duration::from_millis(100));
    stop_delivery(&mut worker);
    assert!(extra.is_err(), "J1：沒有義務仍定期 step");
}
#[test]
fn j1_new_obligation_between_state_read_and_sleep_wakes() {
    let (rig, waits, rx) = delivery_rig();
    let (resume, paused) = bounded(1);
    *rig.pause.lock().unwrap() = Some(paused);
    let mut worker = sw_core::custody::DelivererThread::start(rig.clone());
    recv(&waits);
    let t = Instant::now();
    add_delivery(&rig, 1);
    resume.send(()).unwrap();
    let delivered = rx.recv_timeout(GUARD);
    let observed = waits.recv_timeout(GUARD);
    stop_delivery(&mut worker);
    assert!(delivered.is_ok(), "J1：新義務漏喚醒");
    assert!(observed.unwrap().1.duration_since(t) <= LATENCY);
}
#[test]
fn j1_pending_settlement_all_paths_wake() {
    use sw_core::admission::FreezeOutcome;
    for path in ["thaw", "commit", "freeze", "freeze_if_idle"] {
        let (rig, waits, rx) = delivery_rig();
        let gate = rig.delivery.lock().unwrap().gate.clone();
        let token = match gate.freeze_if_idle("J1") { FreezeOutcome::Frozen { token, .. } => token, _ => panic!() };
        add_delivery(&rig, 1);
        let mut worker = sw_core::custody::DelivererThread::start(rig.clone());
        assert_eq!(recv(&waits).0, None);
        let t = Instant::now();
        match path {
            "thaw" => { assert!(gate.thaw(&token)); }
            "commit" => { assert!(gate.commit_handoff(&token)); }
            "freeze" => gate.freeze(),
            _ => { gate.freeze_if_idle("接手"); }
        }
        let observed = waits.recv_timeout(GUARD);
        stop_delivery(&mut worker);
        let (_, at, _) = observed.expect("J1：凍結結案沒有喚醒");
        assert!(at.duration_since(t) <= LATENCY, "J1：{path} 喚醒過慢");
        assert_eq!(rig.delivery.lock().unwrap().obligation_count(), 0);
        assert_eq!(rx.try_recv().is_ok(), path == "thaw");
    }
}
#[test]
fn j1_replace_cancel_and_due_retry_preserve_backoff() {
    let (rig, waits, rx) = delivery_rig();
    rig.tx.send(ControlEvent::DeviceAttached { by_id: "佔滿".into(), real_path: "佔滿".into() }).unwrap();
    add_delivery(&rig, 1);
    let mut worker = sw_core::custody::DelivererThread::start(rig.clone());
    let first = recv(&waits);
    assert_eq!(first.2, 1);
    let next = recv(&waits);
    assert!(next.1.duration_since(first.1) >= Duration::from_millis(8), "J1：不得提早重試");
    assert_eq!(next.2, 2);
    add_delivery(&rig, 2);
    // 取代後新義務重新開始 attempts，必須由事件立即叫醒。
    let replaced = recv(&waits);
    let count = rig.delivery.lock().unwrap().obligations["COM0"].bind_gen;
    rig.delivery.lock().unwrap().cancel_obligation("COM0", Some(2));
    let cancelled = waits.recv_timeout(GUARD);
    rx.try_recv().unwrap();
    stop_delivery(&mut worker);
    assert_eq!(count, 2);
    assert_eq!(replaced.2, 1);
    assert_eq!(cancelled.unwrap().0, None);
}
#[test]
fn j1_stop_interrupts_long_retry_deadline() {
    struct LongRetry { parked: Sender<()>, exited: Sender<Instant> }
    impl sw_core::custody::DelivererCallback for LongRetry {
        fn step_delivery(&self) -> Option<Instant> { Some(Instant::now() + Duration::from_secs(300)) }
        fn observe_delivery_wait(&self, _: Option<Instant>) { let _ = self.parked.try_send(()); }
    }
    impl Drop for LongRetry {
        fn drop(&mut self) { let _ = self.exited.send(Instant::now()); }
    }
    let (parked, wait) = bounded(1);
    let (exited, exit) = bounded(1);
    let mut worker = sw_core::custody::DelivererThread::start(Arc::new(LongRetry { parked, exited }));
    recv(&wait);
    let t = Instant::now();
    stop_delivery(&mut worker);
    assert!(recv(&exit).duration_since(t) <= LATENCY, "J1／I6：停止必須打斷長退避");
}

#[test]
fn j1_gate_subscription_retains_and_coalesces_changes() {
    let gate = sw_core::admission::AdmissionGate::new();
    let a = gate.subscribe_changes();
    let b = gate.subscribe_changes();
    assert_eq!(gate.handoff_freeze_state(), sw_core::admission::HandoffFreezeState::Open);
    // J1：狀態讀取後才發生凍結，開始等待前仍保留一個通知；另一訂閱不被消費。
    let token = match gate.freeze_if_idle("J1") {
        sw_core::admission::FreezeOutcome::Frozen { token, .. } => token, _ => panic!(),
    };
    assert!(gate.thaw(&token));
    assert_eq!(a.len(), 1);
    assert_eq!(b.len(), 1);
    recv(&a);
    recv(&b);
    assert!(a.try_recv().is_err());
    drop(a);
    gate.freeze();
    recv(&b);
}

/// V053-bab90d6-6：沒有 WorkerStopped 或 Tick 代喚醒，也要取出到期的屏障。
#[test]
fn j9_expired_drain_barrier_wakes_parked_mailbox_before_worker_stopped() {
    use sw_core::mailbox::{Mailbox, MailboxItem};
    let clock = sw_pal::fakes::clock::FakeClock::at(0, 0);
    let waits = clock.subscribe_idle_waits();
    let mut mailbox = Mailbox::new(4, 4);
    let safety = mailbox.safety_sender();
    let (done, finished) = bounded(1);
    let c = clock.clone();
    let actor = std::thread::spawn(move || {
        let item = mailbox.recv_next((1, 0), Some(1), None, &*c);
        done.send(matches!(item, Some(MailboxItem::Control(ControlEvent::DrainDataBarrier { .. })))).unwrap();
    });
    recv(&waits);
    assert!(sw_core::uart_bridge::wait_for_rx_dispatch_with_timeout_for_test(&safety, 1, 1, Duration::from_millis(100)).is_err());
    let result = finished.recv_timeout(Duration::from_millis(200));
    // 清理舊版的無限等待，不把清理喚醒算成成功。
    let _ = safety.send(ControlEvent::Tick);
    actor.join().unwrap();
    assert_eq!(result.ok(), Some(true), "到期旗標必須直接喚醒信箱");
}

/// 屏障已停放後才設旗標，排除剛好在停放前到期而假綠。
#[test]
fn j9_drain_expiry_flag_after_parking_wakes_without_tick() {
    use sw_core::mailbox::{DrainExpiry, Mailbox, MailboxItem};
    let clock = sw_pal::fakes::clock::FakeClock::at(0, 0);
    let waits = clock.subscribe_idle_waits();
    let mut mailbox = Mailbox::new(4, 4);
    let safety = mailbox.safety_sender();
    let expired = Arc::new(DrainExpiry::new());
    let (reply, _ack) = bounded(1);
    safety.send(ControlEvent::DrainDataBarrier { epoch: 1, rx_seq: 1, reply, expired: expired.clone() }).unwrap();
    let (done, finished) = bounded(1);
    let c = clock.clone();
    let actor = std::thread::spawn(move || {
        let item = mailbox.recv_next((1, 0), Some(1), None, &*c);
        done.send(matches!(item, Some(MailboxItem::Control(ControlEvent::DrainDataBarrier { .. })))).unwrap();
    });
    // 第一次等待尚未把 safety lane 的屏障移入待排空佇列；第二次才已檢查過未到期旗標。
    for _ in 0..2 {
        let (name, timeout) = recv(&waits);
        assert_eq!(name, "actor-mailbox");
        assert_eq!(timeout, None);
    }
    expired.store(true, Ordering::Release);
    let result = finished.recv_timeout(Duration::from_secs(1));
    let _ = safety.send(ControlEvent::Tick);
    actor.join().unwrap();
    assert_eq!(result.ok(), Some(true), "已停放的屏障到期必須直接喚醒");
}
