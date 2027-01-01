//! J24：以真 actor 停放迴圈驗證 Tick 清冊；不投遞 Tick、不啟用保底。
#[path = "../support/mod.rs"]
mod support;

use super::*;
use crate::actor::{ActorHandle, EffectExecutor};
use crate::mailbox::{ControlSender, Mailbox};
use sw_pal::fakes::clock::FakeClock;
use sw_pal::traits::Clock;
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct RecordExec {
    clock: Arc<FakeClock>,
    records: Arc<Mutex<Vec<(Mono, &'static str)>>>,
}

impl EffectExecutor for RecordExec {
    fn execute(&mut self, effect: Effect, _tx: &ControlSender, _safety: &ControlSender) {
        match effect {
            Effect::Reply(tx, reply) => { tx.try_send(reply).unwrap(); }
            Effect::StartLogin { .. } => self.records.lock().unwrap().push((self.clock.mono_ns(), "login")),
            Effect::SessionEvent(name) => self.records.lock().unwrap().push((self.clock.mono_ns(), name)),
            _ => {}
        }
    }

    fn execute_with_feedback(&mut self, effect: Effect, tx: &ControlSender, safety: &ControlSender,
        feedback: &mut VecDeque<ControlEvent>) {
        if let Effect::BeginDrain { stop_id, epoch } = effect {
            feedback.push_back(ControlEvent::WorkerStopped(WorkerStoppedReceipt {
                epoch, stop_id, ledger: Default::default(), unrecorded: Vec::new(),
                wal_error: None, handle_closed: true, close_error: None,
            }));
        } else { self.execute(effect, tx, safety); }
    }
}

struct DeadlineRig {
    actor: ActorHandle,
    clock: Arc<FakeClock>,
    records: Arc<Mutex<Vec<(Mono, &'static str)>>>,
    gate: Arc<crate::admission::AdmissionGate>,
}

impl DeadlineRig {
    fn new(setup: impl FnOnce(&mut SessionCore, Mono)) -> Self {
        let mut h = support::CoreHarness::new(support::SHELL_PROFILE);
        h.clock.advance(Duration::from_nanos(123_456_789));
        let now = h.clock.mono_ns();
        // 僅設定 sans-IO 狀態；沒有 reader／實體序列埠，登入效果由記錄器扣住。
        h.core.state = SessionState::Attached;
        h.core.generations.conn_epoch = Some(1);
        h.core.device_present = true;
        h.core.known_real_path = Some(support::REAL_PATH.into());
        h.core.last_error = Some("PROMPT_UNAVAILABLE".into());
        setup(&mut h.core, now);
        let gate = h.core.deps.registry.admission_gate().clone();
        let clock = h.clock.clone();
        let records = Arc::new(Mutex::new(Vec::new()));
        let exec = RecordExec { clock: clock.clone(), records: records.clone() };
        let actor = crate::actor::try_spawn_actor(h.core, Mailbox::new(64, 64), Box::new(exec), clock.clone()).unwrap();
        clock.settle("J24 初始停放");
        Self { actor, clock, records, gate }
    }

    fn at(&self, at: Mono) {
        self.clock.settle("J24 推進前");
        self.clock.advance(Duration::from_nanos(at - self.clock.mono_ns()));
        self.clock.settle("J24 推進後");
    }

    fn names(&self) -> Vec<&'static str> {
        self.records.lock().unwrap().iter().map(|(_, name)| *name).collect()
    }

    fn boundary(&self, due: Mono, name: &'static str) {
        self.at(due - 1);
        assert!(!self.names().contains(&name), "期限前 1 ns 不得推進：{name}");
        let before = self.actor.probe.entries("Tick").len();
        self.at(due);
        assert!(self.actor.probe.entries("Tick").len() > before, "期限當下必須自行喚醒");
        assert!(self.records.lock().unwrap().contains(&(due, name)), "期限當下不得漏掉：{name}");
    }

    fn state(&self) -> PyDict {
        let reply = self.actor.request(SessionRequest::GetState, Duration::from_secs(2)).unwrap();
        match &reply["session"] { PyValue::Dict(d) => d.clone(), other => panic!("{other:?}") }
    }
}

impl Drop for DeadlineRig {
    fn drop(&mut self) {
        let stopped = support::teardown_actor(&self.actor);
        if !std::thread::panicking() { assert!(stopped, "J24 替身 actor 必須收尾"); }
    }
}

#[test]
fn j24_reprobe_backoff_before_one_ns_and_at_deadline() {
    let h = DeadlineRig::new(|c, now| c.reprobe.next_reprobe_at = Some(now + 7_123_456_789));
    h.boundary(h.clock.mono_ns() + 7_123_456_789, "login");
}

#[test]
fn j24_first_reprobe_has_one_deadline_and_rpc_does_not_postpone_it() {
    let h = DeadlineRig::new(|_, _| {});
    let due = h.clock.mono_ns() + 1_000_000_000;
    h.at(due - 1);
    let _ = h.state();
    assert!(!h.names().contains(&"login"));
    h.at(due);
    assert!(h.records.lock().unwrap().contains(&(due, "login")));
}

/// V053-b5f7831-1：登入在原 Tick 前 1 ms 才失敗，也必須趕上下一刻度。
#[test]
fn j24_first_reprobe_after_late_login_failure_keeps_actor_tick_origin() {
    let h = DeadlineRig::new(|c, _| {
        c.last_error = None;
        c.state = SessionState::Attaching;
        c.login_run = Some(LoginRun { epoch: 1, kind: LoginRunKind::Attach,
            fsm_gen: c.generations.fsm_gen, waiters: Vec::new() });
    });
    let start = h.clock.mono_ns();
    h.at(start + 999_000_000);
    h.actor.control.send(ControlEvent::LoginFinished { epoch: 1, fsm_gen: 0,
        result: crate::login_fsm::LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        after_rx_seq: None }).unwrap();
    h.clock.settle("原 Tick 前登入失敗");
    assert_eq!(h.state()["last_error"], PyValue::from("PROMPT_UNAVAILABLE"));
    h.boundary(start + 1_000_000_000, "login");
}

/// J29：999 ms 出列、1001 ms 分派，立即追上尚未處理的原 Tick。
#[test]
fn j29_login_dequeued_before_tick_and_dispatched_after_tick_reprobes_once() {
    let h = DeadlineRig::new(|c, _| {
        c.last_error = None;
        c.state = SessionState::Attaching;
        c.login_run = Some(LoginRun { epoch: 1, kind: LoginRunKind::Attach,
            fsm_gen: c.generations.fsm_gen, waiters: Vec::new() });
    });
    let start = h.clock.mono_ns();
    h.at(start + 999_000_000);
    let (paused, resume) = h.actor.probe.pause_before_next("LoginFinished");
    h.actor.control.send(ControlEvent::LoginFinished { epoch: 1, fsm_gen: 0,
        result: crate::login_fsm::LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        after_rx_seq: None }).unwrap();
    paused.recv_timeout(Duration::from_secs(30)).unwrap();
    assert!(!h.names().contains(&"login"), "出列時尚未到 Tick，不得提早重探");
    h.clock.advance(Duration::from_millis(2));
    resume.send(()).unwrap();
    h.clock.settle("跨過原 Tick 才放行登入結果");
    assert_eq!(h.records.lock().unwrap().iter().filter(|(_, name)| *name == "login")
        .copied().collect::<Vec<_>>(), vec![(start + 1_001_000_000, "login")],
        "分派回來已跨刻度，必須立即且僅重探一次");
    h.at(start + 2_000_000_000);
    assert_eq!(h.names().iter().filter(|name| **name == "login").count(), 1);
}

/// V053-b5f7831-2：隔離 hub，不以 RPC 觀察來意外喚醒解凍後的 actor。
#[test]
fn j24_thaw_rearms_passthrough_deadline_without_mailbox_traffic() {
    for thaw_after_due in [false, true] {
        let h = DeadlineRig::new(|c, now| {
            c.profile.template.platform = "passthrough".into();
            c.last_error = None;
            c.quiet_since = Some(now);
        });
        let due = h.clock.mono_ns() + 30_000_000_000;
        h.at(due - 2);
        let token = match h.gate.freeze_if_idle("J24") {
            crate::admission::FreezeOutcome::Frozen { token, created: true } => token,
            other => panic!("必須建立可撤銷的交接凍結：{other:?}"),
        };
        assert_eq!(h.state()["state"], PyValue::from("ATTACHED"));
        h.clock.settle("凍結中重算期限");
        if thaw_after_due { h.at(due); }
        assert!(h.gate.thaw(&token));
        h.clock.settle("解凍通知");
        if !thaw_after_due {
            h.at(due - 1);
            assert_eq!(h.actor.list_status.lock().unwrap().state, SessionState::Attached);
            h.at(due);
        }
        assert_eq!(h.actor.list_status.lock().unwrap().state, SessionState::Ready,
            "解凍後須在原期限或當下處理；不得靠 RPC、peer scan 或保底");
    }
}

#[test]
fn j24_rx_idle_before_one_ns_and_at_deadline() {
    let h = DeadlineRig::new(|c, now| c.last_rx_mono = now);
    h.boundary(h.clock.mono_ns() + 3_000_000_000, "login");
}

#[test]
fn j24_boot_quiet_and_evidence_before_one_ns_and_at_deadline() {
    for evidence in [false, true] {
        let h = DeadlineRig::new(|c, now| {
            let due = now + 7_123_456_789;
            if evidence { c.quiet.boot_evidence_wait_until = due; }
            else { c.quiet.boot_quiet_until = due; }
        });
        h.boundary(h.clock.mono_ns() + 7_123_456_789, "login");
    }
}

#[test]
fn j24_reconfirm_expiry_before_one_ns_and_at_deadline() {
    let h = DeadlineRig::new(|c, now| {
        c.state = SessionState::Ready;
        c.quiet.pending = true;
        c.quiet.deadline = now + 7_123_456_789;
        c.reprobe.next_reprobe_at = Some(now + 100_000_000_000);
    });
    let due = h.clock.mono_ns() + 7_123_456_789;
    h.at(due - 1);
    assert_eq!(h.state()["ready_reconfirm_pending"], PyValue::Bool(true));
    let before = h.actor.probe.entries("Tick").len();
    h.at(due);
    assert!(h.actor.probe.entries("Tick").len() > before);
    assert_eq!(h.state()["ready_reconfirm_failed"], PyValue::Bool(true));
}

#[test]
fn j24_reboot_retry_and_timeout_before_one_ns_and_at_deadline() {
    for timeout in [false, true] {
        let h = DeadlineRig::new(|c, now| {
            c.state = SessionState::Recovering;
            c.recovering = true;
            c.last_error = None;
            c.reboot_recovery = Some(RebootRecovery { deadline: now + if timeout { 7_123_456_789 } else { 90_000_000_000 },
                cap: now + 180_000_000_000, timeout_ns: 10_000_000_000,
                next_attempt: now + if timeout { 20_000_000_000 } else { 7_123_456_789 } });
        });
        let due = h.clock.mono_ns() + 7_123_456_789;
        if timeout {
            h.at(due - 1);
            assert_eq!(h.state()["state"], PyValue::from("RECOVERING"));
            let before = h.actor.probe.entries("Tick").len();
            h.at(due);
            assert!(h.actor.probe.entries("Tick").len() > before);
            assert_eq!(h.state()["last_error"], PyValue::from("RECOVERY_TIMEOUT"));
        } else { h.boundary(due, "login"); }
    }
}

#[test]
fn j24_background_capture_before_one_ns_and_at_deadline() {
    let index = Arc::new(Mutex::new(None));
    let h = DeadlineRig::new(|c, now| {
        c.last_error = None;
        c.create_background_capture("bg", now);
        let cap = c.background.get_mut("bg").unwrap();
        cap.quiet_window_s = 0.123456789;
        cap.mark_terminal(now, None, 0);
        *index.lock().unwrap() = Some(c.deps.bg_index.clone());
    });
    let index = index.lock().unwrap().clone().unwrap();
    let due = h.clock.mono_ns() + 123_456_789;
    h.at(due - 1);
    assert_eq!(index.active_for_test("bg"), Some(true));
    let before = h.actor.probe.entries("Tick").len();
    h.at(due);
    assert!(h.actor.probe.entries("Tick").len() > before);
    assert_eq!(index.active_for_test("bg"), Some(false));
}

/// V053-b5f7831-3：零秒一般收尾在下一個可表示時刻到期，同時刻 RX 仍受接收序號屏障保護。
#[test]
fn j24_zero_capture_stays_active_until_next_monotonic_instant() {
    let index = Arc::new(Mutex::new(None));
    let h = DeadlineRig::new(|c, now| {
        c.last_error = None;
        c.create_background_capture("zero", now);
        let cap = c.background.get_mut("zero").unwrap();
        cap.quiet_window_s = 0.0;
        cap.mark_terminal(now, None, 0);
        *index.lock().unwrap() = Some(c.deps.bg_index.clone());
    });
    let index = index.lock().unwrap().clone().unwrap();
    let due = h.clock.mono_ns() + 1;
    h.at(due - 1);
    assert_eq!(index.active_for_test("zero"), Some(true));
    let before = h.actor.probe.entries("Tick").len();
    h.at(due);
    assert!(h.actor.probe.entries("Tick").len() > before, "零秒窗口也要排入真正期限");
    assert_eq!(index.active_for_test("zero"), Some(false));
}

/// 同時存在其他到期 capture 時，也不能把剛標終態的零秒 capture 一起封口。
#[test]
fn j24_other_due_capture_does_not_close_zero_capture_at_same_instant() {
    let mut h = support::CoreHarness::new(support::SHELL_PROFILE);
    h.clock.advance(Duration::from_secs(1));
    let now = h.clock.mono_ns();
    for (id, terminal, quiet) in [("older", now - 1, 0.000000001), ("zero", now, 0.0)] {
        h.core.create_background_capture(id, terminal);
        let cap = h.core.background.get_mut(id).unwrap();
        cap.quiet_window_s = quiet;
        cap.mark_terminal(terminal, None, 0);
    }
    h.core.on_event(MailboxItem::Control(ControlEvent::AdmissionChanged), now);
    assert_ne!(h.core.background["older"].status, "active");
    assert_eq!(h.core.background["zero"].status, "active");
    assert!(!h.core.idle_work_overdue(now), "零秒窗口未到真正期限，不是保底漏接工作");
}

/// actor 的真正期限與零秒終態同時發生時，各 capture 仍須分別判定到期。
#[test]
fn j24_actor_deadline_does_not_close_zero_capture_at_same_instant() {
    let index = Arc::new(Mutex::new(None));
    let h = DeadlineRig::new(|c, now| {
        c.last_error = None;
        // 預置邊界狀態：older 在下一奈秒到期，zero 的最後活動恰為該時刻。
        for (id, terminal, quiet) in [("older", now, 0.000000001), ("zero", now + 1, 0.0)] {
            c.create_background_capture(id, terminal);
            let cap = c.background.get_mut(id).unwrap();
            cap.quiet_window_s = quiet;
            cap.mark_terminal(terminal, None, 0);
        }
        *index.lock().unwrap() = Some(c.deps.bg_index.clone());
    });
    let index = index.lock().unwrap().clone().unwrap();
    let at = h.clock.mono_ns() + 1;
    h.at(at);
    assert_eq!(index.active_for_test("older"), Some(false));
    assert_eq!(index.active_for_test("zero"), Some(true), "其他期限不得提早封口零秒窗口");
    h.at(at + 1);
    assert_eq!(index.active_for_test("zero"), Some(false));
}

#[test]
fn j24_pending_reader_finalize_keeps_same_time_zero_capture_active() {
    let mut h = support::CoreHarness::new(support::SHELL_PROFILE);
    h.clock.advance(Duration::from_secs(1));
    let now = h.clock.mono_ns();
    h.core.generations.conn_epoch = Some(1);
    for (id, terminal, quiet) in [("older", now - 1, 0.000000001), ("zero", now, 0.0)] {
        h.core.create_background_capture(id, terminal);
        let cap = h.core.background.get_mut(id).unwrap();
        cap.quiet_window_s = quiet;
        cap.mark_terminal(terminal, None, 1);
    }
    // 先前期限曾遇到在途 reader；這筆 RX 在終態序號快照內，不能視為終態後的新 RX。
    h.core.capture_finalize_pending = true;
    h.core.on_event(MailboxItem::Data(DataEvent::UartRxChunk {
        epoch: 1, rx_seq: 1, received_at: now, wal_seq: 1, bytes: Vec::new(),
    }), now);
    assert_ne!(h.core.background["older"].status, "active");
    assert_eq!(h.core.background["zero"].status, "active");
}

#[test]
fn j24_stall_delivery_retry_and_rearm_before_one_ns_and_at_deadline() {
    let h = DeadlineRig::new(|c, now| {
        c.last_error = None;
        c.pending_session_events.push_back("transport_stall");
        c.session_event_retry_at = Some(now + 1_000_000_000);
    });
    let due = h.clock.mono_ns() + 1_000_000_000;
    h.boundary(due, "transport_stall");
    h.actor.control.send(ControlEvent::SessionEventDelivered { name: "transport_stall", delivered: false }).unwrap();
    h.clock.settle("STALL 負面回條");
    h.at(due + 999_999_999);
    assert_eq!(h.names(), ["transport_stall"]);
    h.at(due + 1_000_000_000);
    assert_eq!(h.names(), ["transport_stall", "transport_stall"]);
    h.actor.control.send(ControlEvent::SessionEventDelivered { name: "transport_stall", delivered: true }).unwrap();
    h.clock.settle("STALL 成功回條");
    h.at(due + 3_000_000_000);
    assert_eq!(h.names(), ["transport_stall", "transport_stall"], "成功後不得持續重送");
    // RX 恢復的重新武裝另由 transport_stall_wiring_p7 驗證。
}

#[test]
fn j24_successful_receipt_delivers_next_notification_without_tick() {
    let h = DeadlineRig::new(|c, now| {
        c.last_error = None;
        c.pending_session_events.extend(["transport_stall", "transport_recovered"]);
        c.session_event_retry_at = Some(now + 1_000_000_000);
    });
    let due = h.clock.mono_ns() + 1_000_000_000;
    h.boundary(due, "transport_stall");
    h.actor.control.send(ControlEvent::SessionEventDelivered { name: "transport_stall", delivered: true }).unwrap();
    h.clock.settle("STALL 下一筆通知");
    assert!(h.records.lock().unwrap().contains(&(due, "transport_recovered")));
}

#[test]
#[should_panic(expected = "J25：保底不得補救遺漏的工作")]
fn j25_safety_rescue_is_a_test_failure() {
    let mut h = support::CoreHarness::new(support::SHELL_PROFILE);
    h.core.session_event_retry_at = Some(h.clock.mono_ns());
    crate::actor::check_idle_safety(&h.core, h.clock.mono_ns(), false);
}

#[test]
fn j25_safety_identifies_overdue_work_and_respects_gates() {
    let mut h = support::CoreHarness::new(support::SHELL_PROFILE);
    let now = h.clock.mono_ns();
    assert!(!h.core.idle_work_overdue(now));
    h.core.pending_session_events.push_back("transport_stall");
    h.core.session_event_retry_at = Some(now + 1);
    assert!(!h.core.idle_work_overdue(now));
    assert!(h.core.idle_work_overdue(now + 1));
    h.core.session_event_in_flight = true;
    assert!(!h.core.idle_work_overdue(now + 1));
    h.core.session_event_retry_at = None;
    h.core.state = SessionState::Attached;
    h.core.generations.conn_epoch = Some(1);
    h.core.device_present = true;
    h.core.last_error = Some("PROMPT_UNAVAILABLE".into());
    h.core.reprobe.next_reprobe_at = Some(now + 123);
    assert!(!h.core.idle_work_overdue(now + 122));
    assert!(h.core.idle_work_overdue(now + 123));
    h.core.reprobe.inflight = true;
    assert!(!h.core.idle_work_overdue(now + 123));
    // issue 468：已決定中止的前景命令還沒回報結束，再確認仍被它擋住，不是漏掉的工作。
    h.core.reprobe.inflight = false;
    let grant = h.core.new_grant(None);
    h.core.foreground = Some(grant.clone());
    assert!(h.core.idle_work_overdue(now + 123));
    h.core.reboot_aborted = Some(grant.op_id);
    assert!(!h.core.idle_work_overdue(now + 123));
}

/// 前景命令因重開而中止，正要回報結束；命令期間打的半行還在暫存中。回報事件的效果交給 `check`。
fn i468_finish_aborted_command(frozen: bool, check: impl FnOnce(&support::CoreHarness, &[Effect])) {
    let mut h = support::CoreHarness::new(support::SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    let command = h.start_foreground_command("tail -f x");
    h.rx(b"\r\nU-Boot 2024.04 (Oct 01 2024)\r\n");
    h.input("c1", b"rm x");
    // 推過開機靜默窗與 RX 靜默；不送 Tick，重探排程還沒動過。
    h.clock.advance(Duration::from_secs(200));
    assert!(h.core.reprobe_ready(h.clock.mono_ns()), "再確認只被前景命令擋住");
    h.core.reboot_aborted = Some(command.op_id);
    if frozen {
        h.core.deps.registry.admission_gate().freeze();
    }
    let epoch = h.epoch();
    let effects = h.feed(crate::mailbox::ControlEvent::OpFinished {
        op_id: command.op_id,
        epoch,
        outcome: OpOutcome::AbortedByReboot { stdout: String::new(), last_rx_wal_seq: None },
        after_rx_seq: None,
    });
    assert!(
        effects.iter().any(|fx| matches!(fx, Effect::SettleTx { op_id, .. } if *op_id == command.op_id)),
        "中止的命令照常結算"
    );
    check(&h, &effects);
}

fn i468_starts_probe(effects: &[Effect]) -> bool {
    effects.iter().any(|fx| matches!(fx, Effect::StartLogin { .. }))
}

/// issue 468（BC-55）：探測在命令結束的同一個事件起跑；暫存的按鍵留在原處，不先送去給 fence 退回。
#[test]
fn i468_aborted_command_starts_the_probe_and_keeps_typed_keys() {
    i468_finish_aborted_command(false, |h, effects| {
        assert!(i468_starts_probe(effects), "探測立刻起跑");
        assert!(!effects.iter().any(|fx| matches!(fx, Effect::HumanTx { .. })), "按鍵不得先送出");
        assert_eq!(h.core.human_console().deferred_len_for("c1"), 4, "按鍵仍在暫存中");
    });
}

/// 停機凍結期間和 `tick` 一樣不起跑探測。
#[test]
fn i468_aborted_command_does_not_probe_while_frozen() {
    i468_finish_aborted_command(true, |_, effects| {
        assert!(!i468_starts_probe(effects), "停機凍結後不得再送 Enter");
    });
}

#[test]
fn j24_busy_reprobe_before_one_ns_and_at_deadline() {
    let h = DeadlineRig::new(|c, now| {
        c.last_rx_mono = now;
        c.busy_reprobe.note_failure(now);
    });
    let start = h.clock.mono_ns();
    for n in 1..=14 {
        h.at(start + n * 2_000_000_000);
        h.actor.data.try_send(DataEvent::UartRxChunk { epoch: 1, rx_seq: n,
            received_at: h.clock.mono_ns(), wal_seq: n, bytes: b"log\r\n".to_vec() }).unwrap();
        h.clock.settle("J24 連續 RX");
    }
    h.boundary(start + 30_000_000_000, "login");
}

#[test]
fn j24_human_suppression_before_one_ns_and_at_deadline() {
    let h = DeadlineRig::new(|c, now| {
        c.console_connected("j24-human".into(), 1, "fake".into(), "/fake/pty".into(),
            crate::human_console::ConsoleTransportKind::Pty, 0, now);
        c.lease = Some(InteractiveLease::new("human".into(), "human:j24-human".into(),
            "fake".into(), 60.0, now, false));
        c.human.ownership.interactive_owner = Some("human:j24-human".into());
        c.human.ownership.last_human_input_at = Some(now);
    });
    // _human_active_locked 含 60 秒端點。
    h.boundary(h.clock.mono_ns() + 60_000_000_001, "login");
}


/// issue 483：未結束的行（沒有 lease）在最後一次送出＋60 秒（含端點）後 1 ns 由 actor 自己喚醒。
#[test]
fn j483_unfinished_line_before_one_ns_and_at_deadline() {
    let h = DeadlineRig::new(|c, now| {
        c.deps.rx.note_line_tx(1, b"rm x", 4, false, true, now);
    });
    h.boundary(h.clock.mono_ns() + 60_000_000_001, "login");
}

/// issue 483：RECOVERING 時同樣由 actor 自己喚醒；恢復期限（15 秒）隨延後順延，不得先判逾時。
#[test]
fn j483_recovering_unfinished_line_at_deadline() {
    let h = DeadlineRig::new(|c, now| {
        c.state = SessionState::Recovering;
        c.recovering = true;
        c.last_error = None;
        c.reboot_recovery = Some(RebootRecovery { deadline: now + 15_000_000_000, cap: now + 135_000_000_000, timeout_ns: 15_000_000_000, next_attempt: now });
        c.deps.rx.note_line_tx(1, b"rm x", 4, false, true, now);
    });
    h.boundary(h.clock.mono_ns() + 60_000_000_001, "login");
}

/// issue 483：RECOVERING 為未結束的行延後時，保底檢查不得當成漏掉的工作；期限到了還沒做才算。
#[test]
fn j483_recovering_hold_is_not_reported_as_overdue() {
    let mut h = support::CoreHarness::new(support::SHELL_PROFILE);
    let now = h.clock.mono_ns();
    h.core.generations.conn_epoch = Some(1);
    h.core.state = SessionState::Recovering;
    h.core.recovering = true;
    h.core.reboot_recovery = Some(RebootRecovery { deadline: now + 75_000_000_001, cap: now + 135_000_000_000, timeout_ns: 15_000_000_000, next_attempt: now });
    assert!(h.core.idle_work_overdue(now), "對照：沒有未結束的行");
    h.core.deps.rx.note_line_tx(1, b"rm x", 4, false, true, now);
    let due = now + 60_000_000_001;
    assert!(!h.core.idle_work_overdue(due - 1));
    assert!(h.core.idle_work_overdue(due));
}

/// issue 483：行在途中以 Ctrl-U 結束後，不再等 60 秒（期限回到一般重探）。
#[test]
fn j483_finished_line_is_not_held() {
    let h = DeadlineRig::new(|c, now| {
        c.deps.rx.note_line_tx(1, b"rm x", 4, false, true, now);
        c.deps.rx.note_line_tx(1, b"\x15", 1, false, true, now);
        assert_eq!(c.reprobe_hold_until(), None);
    });
    let now = h.clock.mono_ns();
    h.at(now + 5_000_000_000);
}

/// issue 483：UART 上有一行沒結束的 session，經過 `op` 之後不再帶著它。
fn j483_cleared_by(what: &str, mut h: support::CoreHarness, op: impl FnOnce(&mut support::CoreHarness)) {
    let (epoch, now) = (h.epoch(), h.clock.mono_ns());
    h.core.deps.rx.note_line_tx(epoch, b"rm x", 4, false, true, now);
    assert_eq!(h.core.deps.rx.unfinished_line_at(), Some(now), "{what}：對照");
    op(&mut h);
    assert_eq!(h.core.deps.rx.unfinished_line_at(), None, "{what}");
}

fn j483_request(h: &mut support::CoreHarness, req: SessionRequest) {
    let _pending = h.rpc_deferred(req);
}

/// issue 483：UART 換手、停止與確認成功都會歸零，不留給下一次確認。
#[test]
fn j483_unfinished_line_is_cleared_when_the_connection_ends() {
    use support::flash_core::kit;
    j483_cleared_by("session detach", kit::ready_shell(), |h| j483_request(h, SessionRequest::Clear));
    j483_cleared_by("release", kit::ready_shell(), |h| {
        j483_request(h, SessionRequest::Release { source: "human:cli".into(), reason: PyValue::Null });
    });
    j483_cleared_by("flash", kit::attached_passthrough(), |h| {
        kit::probe_start(h, 1).unwrap();
        kit::matched(h, 1).unwrap();
        assert_eq!(h.core.state(), SessionState::Flashing);
    });
    j483_cleared_by("停止", kit::ready_shell(), |h| { let _ = h.begin_stop(StopKind::Shutdown); });
    j483_cleared_by("裝置拔除", kit::ready_shell(), |h| { let _ = h.begin_stop(StopKind::Removed); });
    j483_cleared_by("READY 確認成功", kit::ready_shell(), |h| h.core.confirm_ready());
    j483_cleared_by("recover", kit::ready_shell(), |h| {
        j483_request(h, SessionRequest::Recover { force: false, timeout_s: 1.0 });
    });
}

/// issue 483：換連線時歸零；舊連線晚到的寫入回報不影響新連線，也不會結束新連線的行。
#[test]
fn j483_unfinished_line_belongs_to_one_connection() {
    let h = support::flash_core::kit::ready_shell();
    let (rx, old, now) = (h.core.deps.rx.clone(), h.epoch(), h.clock.mono_ns());
    rx.note_line_tx(old, b"rm x", 4, false, true, now);
    rx.activate_epoch(old + 1);
    assert_eq!(rx.unfinished_line_at(), None, "換連線");
    rx.note_line_tx(old, b"rm x", 4, false, true, now + 1);
    assert_eq!(rx.unfinished_line_at(), None, "舊連線的半行");
    rx.note_line_tx(old + 1, b"ls", 2, false, true, now + 2);
    rx.note_line_tx(old, b"\r", 1, false, true, now + 3);
    assert_eq!(rx.unfinished_line_at(), Some(now + 2), "舊連線的 Enter");
}

/// issue 483：只認實際寫出的位元組；寫出多少不明時當成未結束；daemon 自己的探測只會結束一行，不會開出一行。
#[test]
fn j483_unfinished_line_follows_what_was_written() {
    let h = support::flash_core::kit::ready_shell();
    let (rx, epoch) = (h.core.deps.rx.clone(), h.epoch());
    for (what, payload, confirmed, unknown, opens, expected) in [
        ("一個位元組都沒寫出", &b"rm x"[..], 0, false, true, None),
        ("換行沒寫出", b"rm x\r", 4, false, true, Some(7)),
        ("換行已寫出", b"rm x\r", 5, false, true, None),
        ("寫出多少不明", b"rm x\r", 0, true, true, Some(7)),
        ("換行之後還有字", b"ls\rrm", 5, false, true, Some(7)),
        ("daemon 的整行", b"echo x\n", 7, false, false, None),
        ("daemon 沒有換行的位元組", b"y", 1, false, false, None),
    ] {
        rx.note_line_tx(epoch, b"\x15", 1, false, true, 1);
        rx.note_line_tx(epoch, payload, confirmed, unknown, opens, 7);
        assert_eq!(rx.unfinished_line_at(), expected, "{what}");
    }
    rx.note_line_tx(epoch, b"rm", 2, false, true, 8);
    rx.note_line_tx(epoch, b"y", 1, false, false, 9);
    assert_eq!(rx.unfinished_line_at(), Some(8), "daemon 的位元組不改變計時");
    rx.note_line_tx(epoch, b"\n", 1, false, false, 10);
    assert_eq!(rx.unfinished_line_at(), None, "daemon 的 Enter 結束這一行");
}

#[test]
fn j27_state_query_does_not_wait_for_unrelated_tx_fence() {
    let mut fence = None;
    let h = DeadlineRig::new(|c, _| {
        c.state = SessionState::Ready;
        c.last_error = None;
        fence = Some(c.deps.fence.clone());
    });
    let fence = fence.unwrap();
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded(1);
    let writer = std::thread::spawn(move || fence.with(|_| {
        entered_tx.send(()).unwrap();
        release_rx.recv().unwrap();
    }));
    entered_rx.recv().unwrap();
    // 模擬 OS 提交持鎖；唯讀查詢沒有到期工作，不能順帶等待 TX fence。
    let result = h.actor.request(SessionRequest::GetState, Duration::from_millis(200));
    release_tx.send(()).unwrap();
    writer.join().unwrap();
    assert!(result.is_ok(), "閒置期限重評阻塞唯讀查詢：{result:?}");
}
