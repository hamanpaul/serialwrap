//! issue 481：session 換成新連線（新 RxShared 接管同一個 gate）後，舊連線上的命令等待者
//! 必須停放到中止或期限，不得在「已被取代」的判定上空轉。
//!
//! 測試只等明確事件：停放事件由 `snapshot_wait_sleep_hook` 回報，並讓等待者停在 hook 內，
//! 由測試決定何時放行，所以「放行一次」恰好對應等待者迴圈的一輪。
use super::*;
use crate::command_completion::CandidateScreen;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use sw_pal::fakes::clock::FakeClock;
use sw_proto::pyre::{compile, PyFlags};

const SHELL_REGEX: &str = ".*[$#] $";
const PROMPT: &str = "root@t:/# ";
const MS: u64 = 1_000_000;
const DEADLINE: Mono = 2_000 * MS;
const GUARD: Duration = Duration::from_secs(10);
const OP: u64 = 481;

/// 一次停放：`parked` 收到事件時等待者停在 hook 內，對 `resume` 送訊號才放行。
struct Park {
    parked: crossbeam_channel::Receiver<()>,
    resume: crossbeam_channel::Sender<()>,
}

fn install_parker(rx: &RxShared) -> Park {
    let (parked_tx, parked) = crossbeam_channel::unbounded();
    let (resume, resume_rx) = crossbeam_channel::unbounded();
    *rx.snapshot_wait_sleep_hook.lock().unwrap() = Some(Arc::new(move |_, _| {
        let _ = parked_tx.send(());
        let _ = resume_rx.recv_timeout(GUARD);
    }));
    Park { parked, resume }
}

/// 一般停放（沒有被取代）會連續觀察兩次：先在判定分支、再在 `wait_rx_event` 進入 select 之前。
/// 兩次都到達後等待者停在 select 之前；喚醒會保留在通道裡，放行後必定重新判定一輪。
fn settle_normal_park(rx: &RxShared, first: &Park) -> (Park, bool) {
    let second = install_parker(rx);
    let _ = first.resume.send(());
    let reached = second.reached();
    (second, reached)
}

impl Park {
    fn reached(&self) -> bool {
        self.parked.recv_timeout(GUARD).is_ok()
    }
}

struct Rig {
    old: Arc<RxShared>,
    clock: Arc<FakeClock>,
    calls: Arc<AtomicUsize>,
    replaced: Arc<AtomicBool>,
    after_replaced: Arc<AtomicUsize>,
}

impl Rig {
    fn new(with_prompt: bool) -> Rig {
        let gate = ActorDispatchGate::new_for_session(SHELL_REGEX);
        let old = RxShared::new_with_actor_dispatch_gate(4096, 0, gate);
        let clock = FakeClock::new();
        old.activate_epoch(1);
        clock.advance(Duration::from_nanos(MS));
        let rig = Rig {
            old,
            clock,
            calls: Arc::new(AtomicUsize::new(0)),
            replaced: Arc::new(AtomicBool::new(false)),
            after_replaced: Arc::new(AtomicUsize::new(0)),
        };
        if with_prompt {
            rig.old.append(PROMPT.as_bytes(), rig.clock.mono_ns(), 1, 1);
        }
        rig
    }

    fn new_rx(&self) -> Arc<RxShared> {
        RxShared::new_with_actor_dispatch_gate(4096, self.clock.mono_ns(), self.old.actor_dispatch_gate())
    }

    /// 新連線接管：先記下「已被取代」，之後 `matches` 再被呼叫就會計入 `after_replaced`。
    fn replace(&self) -> Arc<RxShared> {
        let new = self.new_rx();
        self.replaced.store(true, Ordering::SeqCst);
        new.activate_epoch(2);
        new
    }

    /// `needs_prompt` 時文字含提示符才回 Some，否則永遠 None；每次呼叫都計數。
    fn matcher(&self, needs_prompt: bool) -> impl FnMut(&RxSnapshot) -> Option<()> + Send + 'static {
        let calls = Arc::clone(&self.calls);
        let replaced = Arc::clone(&self.replaced);
        let after = Arc::clone(&self.after_replaced);
        move |snapshot: &RxSnapshot| {
            calls.fetch_add(1, Ordering::SeqCst);
            if replaced.load(Ordering::SeqCst) {
                after.fetch_add(1, Ordering::SeqCst);
            }
            (needs_prompt && snapshot.text.contains("# ")).then_some(())
        }
    }

    fn spawn_plain(&self, needs_prompt: bool) -> Waiter {
        let rx = Arc::clone(&self.old);
        let clock = Arc::clone(&self.clock);
        let matches = self.matcher(needs_prompt);
        Waiter::spawn(move || {
            rx.wait_for_snapshot_until_from(0, DEADLINE, HumanTxState::default(), (0, 0), &*clock, matches)
        })
    }

    fn spawn_command(&self, needs_prompt: bool, quiet_ns: Option<u64>, abort: bool) -> Waiter {
        let rx = Arc::clone(&self.old);
        let clock = Arc::clone(&self.clock);
        let matches = self.matcher(needs_prompt);
        let tx_at = self.clock.mono_ns();
        let generation = self.old.line_activity_generation();
        Waiter::spawn(move || {
            let re = compile("(?m).*[$#] $", PyFlags(0)).unwrap();
            let quiet = quiet_ns.map(|q| {
                LineQuietWait::new(q, tx_at, generation, 0, CandidateScreen::new("echo hi", &re, None))
            });
            let watcher = Arc::clone(&rx);
            rx.wait_for_command_snapshot_until_from(
                0,
                DEADLINE,
                HumanTxState::default(),
                (0, 0),
                &*clock,
                quiet.as_ref(),
                matches,
                no_prompt_evidence,
                op_always_authorized,
                move || abort && watcher.command_wait_aborted(OP),
            )
        })
    }

    /// 失敗保護：把時鐘推到期限、喚醒、放行，讓等待者一定結束。
    fn finish(&self, waiter: Waiter, parks: &[&Park]) -> SnapshotWaitResult<()> {
        self.clock.advance(Duration::from_nanos(DEADLINE));
        self.old.wake_all();
        for park in parks {
            let _ = park.resume.send(());
        }
        waiter.join()
    }
}

struct Waiter {
    done: crossbeam_channel::Receiver<SnapshotWaitResult<()>>,
    handle: std::thread::JoinHandle<()>,
}

impl Waiter {
    fn spawn(run: impl FnOnce() -> SnapshotWaitResult<()> + Send + 'static) -> Waiter {
        let (tx, done) = crossbeam_channel::bounded(1);
        let handle = std::thread::spawn(move || {
            let _ = tx.send(run());
        });
        Waiter { done, handle }
    }

    fn join(self) -> SnapshotWaitResult<()> {
        let result = self.done.recv_timeout(GUARD);
        self.handle.join().unwrap();
        result.expect("等待者必須在期限後結束")
    }
}

fn last_text(result: &SnapshotWaitResult<()>) -> Option<String> {
    match result {
        SnapshotWaitResult::TimedOut { last_snapshot, .. } => last_snapshot.as_ref().map(|s| s.text.clone()),
        _ => None,
    }
}

/// 舊 RX 已有提示符；判定之後、採用之前新 RX 接手。
fn judged_then_replaced(rig: &Rig, quiet_ns: Option<u64>) -> (Park, Waiter, Arc<RxShared>) {
    let parked = install_parker(&rig.old);
    let keep: Arc<Mutex<Option<Arc<RxShared>>>> = Arc::new(Mutex::new(None));
    let hook_keep = Arc::clone(&keep);
    let replaced = Arc::clone(&rig.replaced);
    let next = rig.new_rx();
    let hook_next = Arc::clone(&next);
    rig.old.set_snapshot_wait_decision_hook_for_test(Some(Arc::new(move |decided, _| {
        if decided && !replaced.swap(true, Ordering::SeqCst) {
            hook_next.activate_epoch(2);
            *hook_keep.lock().unwrap() = Some(Arc::clone(&hook_next));
        }
    })));
    let waiter = match quiet_ns {
        None => rig.spawn_plain(true),
        Some(q) => rig.spawn_command(true, Some(q), false),
    };
    (parked, waiter, next)
}

/// W01：判定期間才被取代，這一輪不採用，下一輪停放且不再呼叫 matches。
#[test]
fn i481_replaced_during_judgement_parks() {
    let rig = Rig::new(true);
    let (parked, waiter, _next) = judged_then_replaced(&rig, None);
    let reached = parked.reached();
    let after = rig.after_replaced.load(Ordering::SeqCst);
    let result = rig.finish(waiter, &[&parked]);
    assert!(reached, "被取代後等待者必須停放");
    assert_eq!(after, 0, "被取代之後不得再呼叫 matches");
    assert!(matches!(result, SnapshotWaitResult::TimedOut { .. }), "到期限回 TimedOut");
}

/// W02：停放後才被取代，之後的各種喚醒都只重新停放，不呼叫 matches。
#[test]
fn i481_replaced_while_parked_ignores_events() {
    let rig = Rig::new(false);
    let first = install_parker(&rig.old);
    let waiter = rig.spawn_plain(false);
    let reached_first = first.reached();
    let (second, reached_second) = settle_normal_park(&rig.old, &first);
    let _new = rig.replace();
    let baseline = rig.calls.load(Ordering::SeqCst);
    let mut parks = vec![first, second];
    let mut all_reached = reached_first && reached_second;
    for step in 0..3 {
        match step {
            0 => rig.old.append(b"more", rig.clock.mono_ns(), 1, 2),
            1 => rig.old.actor_dispatch_gate().notify_changed(),
            _ => rig.clock.advance(Duration::from_nanos(MS)),
        }
        let next = install_parker(&rig.old);
        let _ = parks.last().unwrap().resume.send(());
        all_reached &= next.reached();
        parks.push(next);
    }
    let count = rig.calls.load(Ordering::SeqCst);
    let refs: Vec<&Park> = parks.iter().collect();
    let result = rig.finish(waiter, &refs);
    assert!(all_reached, "每次喚醒後等待者都必須重新停放");
    assert_eq!(count, baseline, "被取代後 matches 的呼叫次數不得增加");
    assert!(matches!(result, SnapshotWaitResult::TimedOut { .. }));
}

/// W03：被取代並停放後中止，立刻回 Aborted，時鐘不推進。
#[test]
fn i481_replaced_waiter_honours_abort() {
    let rig = Rig::new(false);
    let first = install_parker(&rig.old);
    let waiter = rig.spawn_command(false, None, true);
    let reached_first = first.reached();
    let (mid, reached_mid) = settle_normal_park(&rig.old, &first);
    let _new = rig.replace();
    // 新 RX 接手本身不會喚醒舊等待者；這裡補一次喚醒讓它立刻重判，不必等真實逾時。
    rig.old.wake_all();
    let second = install_parker(&rig.old);
    let _ = mid.resume.send(());
    let reached_replaced = second.reached();
    let reached_first = reached_first && reached_mid;
    let before = rig.clock.mono_ns();
    rig.old.abort_command_wait(OP);
    let _ = second.resume.send(());
    let outcome = waiter.done.recv_timeout(GUARD);
    let after = rig.clock.mono_ns();
    if outcome.is_err() {
        rig.clock.advance(Duration::from_nanos(DEADLINE));
        rig.old.wake_all();
    }
    waiter.handle.join().unwrap();
    assert!(reached_first && reached_replaced, "被取代後必須停放");
    assert!(matches!(outcome, Ok(SnapshotWaitResult::Aborted)), "必須立刻回 Aborted");
    assert_eq!(after, before, "中止不得推進時鐘");
}

/// W04：被取代後到期限，結果與以前相同：TimedOut，last_snapshot 為舊 RX 當時的內容。
#[test]
fn i481_replaced_waiter_times_out_like_before() {
    let rig = Rig::new(false);
    // 期限結算的快照取自事件紀錄，需先開始完成觀察。
    rig.old.begin_command_completion_observation(OP);
    rig.old.append(b"boot log\r\n", rig.clock.mono_ns(), 1, 2);
    let first = install_parker(&rig.old);
    let waiter = rig.spawn_plain(false);
    let reached_first = first.reached();
    let (mid, reached_mid) = settle_normal_park(&rig.old, &first);
    let _new = rig.replace();
    // 新 RX 接手本身不會喚醒舊等待者；這裡補一次喚醒讓它立刻重判，不必等真實逾時。
    rig.old.wake_all();
    let second = install_parker(&rig.old);
    let _ = mid.resume.send(());
    let reached_replaced = second.reached();
    let reached_first = reached_first && reached_mid;
    let result = rig.finish(waiter, &[&second]);
    assert!(reached_first && reached_replaced, "被取代後必須停放");
    assert_eq!(last_text(&result).as_deref(), Some("boot log\r\n"), "last_snapshot 為舊 RX 的內容");
}

/// W05：靜置等待版本的 W01。
#[test]
fn i481_line_quiet_waiter_parks() {
    let rig = Rig::new(false);
    let q = 40 * MS;
    rig.old.set_line_quiet_override_for_test(Some(q));
    rig.old.append(PROMPT.as_bytes(), rig.clock.mono_ns(), 1, 1);
    let (parked, waiter, _next) = judged_then_replaced(&rig, Some(q));
    let quiet_park = parked.reached();
    // 靜置等待先停放；推進時鐘滿 Q 後才會進入判定，之後新 RX 接手。
    let (select_park, reached_select) = settle_normal_park(&rig.old, &parked);
    let next_park = install_parker(&rig.old);
    rig.clock.advance(Duration::from_nanos(q + MS));
    let _ = select_park.resume.send(());
    let reached = next_park.reached();
    let quiet_park = quiet_park && reached_select;
    let after = rig.after_replaced.load(Ordering::SeqCst);
    let took_over = rig.replaced.load(Ordering::SeqCst);
    let result = rig.finish(waiter, &[&parked, &select_park, &next_park]);
    assert!(quiet_park, "靜置未滿時先停放");
    assert!(took_over, "判定後新 RX 必須已接手");
    assert!(reached, "被取代後等待者必須停放");
    assert_eq!(after, 0, "被取代之後不得再呼叫 matches");
    assert!(matches!(result, SnapshotWaitResult::TimedOut { .. }));
}

/// W06（守門）：同一個 RxShared 以新 epoch 重新接手，之後的提示符照常完成。
#[test]
fn i481_same_rx_new_epoch_still_completes() {
    let rig = Rig::new(false);
    let first = install_parker(&rig.old);
    let waiter = rig.spawn_plain(true);
    let reached = first.reached();
    // 第一次觀察時等待者仍持有視窗鎖；等兩次觀察都到、停在 select 之前才動舊 RX。
    let (mid, reached_mid) = settle_normal_park(&rig.old, &first);
    let reached = reached && reached_mid;
    rig.old.activate_epoch(2);
    rig.old.append(PROMPT.as_bytes(), rig.clock.mono_ns(), 2, 1);
    let _ = mid.resume.send(());
    let result = waiter.done.recv_timeout(GUARD);
    if result.is_err() {
        rig.clock.advance(Duration::from_nanos(DEADLINE));
        rig.old.wake_all();
    }
    waiter.handle.join().unwrap();
    assert!(reached);
    assert!(matches!(result, Ok(SnapshotWaitResult::Matched { .. })), "新 epoch 的提示符照常完成");
}

/// W07（守門）：新 RX 接手後被 drop，active_rx 失效；舊 RX 之後的新內容照現況判定並完成。
#[test]
fn i481_dropped_replacement_keeps_old_rule() {
    let rig = Rig::new(false);
    let first = install_parker(&rig.old);
    let waiter = rig.spawn_plain(true);
    let reached = first.reached();
    let (mid, reached_mid) = settle_normal_park(&rig.old, &first);
    let reached = reached && reached_mid;
    drop(rig.replace());
    rig.old.append(PROMPT.as_bytes(), rig.clock.mono_ns(), 1, 2);
    let _ = mid.resume.send(());
    let result = waiter.done.recv_timeout(GUARD);
    if result.is_err() {
        rig.clock.advance(Duration::from_nanos(DEADLINE));
        rig.old.wake_all();
    }
    waiter.handle.join().unwrap();
    assert!(reached);
    assert!(matches!(result, Ok(SnapshotWaitResult::Matched { .. })), "active_rx 失效時沿用舊規則");
}
