//! 用既有 ManagerRig 的 PAL 替身驗證交接拒絕、關閉回條與晚到作業；不開啟主機裝置。
#[path = "../support/mod.rs"]
mod support;

use super::*;
use crate::custody::{CustodyOwner, CustodyPhase, CustodyTaker, TerminalHandle};
use crate::human_console::human_tx::HumanTxTag;
use crate::mailbox::CustodyClaimOutcome;
use support::{ManagerRig, SHELL_PROFILE};
use sw_pal::traits::HolderReport;

const BY: &str = "/s/by-id/usb-A";
const REAL: &str = "/fake/coverage-uart";
const WAIT: Duration = Duration::from_secs(30);

fn publish_device(m: &ManagerRig) {
    lock(&m.mgr.shared.inner).devices.insert(
        BY.into(),
        DeviceInfo {
            by_id: BY.into(),
            real_path: REAL.into(),
            aliases: vec![],
            usb: None,
        },
    );
}

fn register_open(m: &ManagerRig, ctx: &OpenCtx) -> u64 {
    lock(&m.mgr.shared.inner)
        .custody
        .register(
            BY,
            REAL,
            CustodyOwner::Session {
                actor: ctx.actor_id,
            },
            CustodyTaker::OpenJob {
                actor: ctx.actor_id,
            },
        )
        .unwrap()
}

fn serial_cfg() -> SerialConfig {
    SerialConfig::from_uart_profile(115200, 8, "N", 1, "none", false)
}

#[test]
fn fresh_open_denial_settles_no_handle_and_preserves_failure() {
    for cause in ["stopping", "unconfirmed", "holder", "open"] {
        let m = rig();
        let (ctx, mailbox) = context(&m);
        let token = register_open(&m, &ctx);
        match cause {
            "stopping" => lock(&ctx.shared.inner).stopping = true,
            "unconfirmed" => ctx.shared.unconfirmed_closes.insert(BY),
            "holder" => m.serial.set_probe_holders(
                REAL,
                HolderReport {
                    pids: vec![71],
                    holder_unknown: false,
                    status: sw_pal::HolderScanStatus::Ok,
                },
            ),
            "open" => m.serial.fail_next_open(
                REAL,
                OpenError::Other(PalError::plain(PalErrorKind::Io, "open refused")),
            ),
            _ => unreachable!(),
        }
        let result = ctx.open_bridge_with(
            DevicePath(REAL.into()),
            serial_cfg(),
            true,
            None,
            None,
            &mailbox.control_sender(),
            None,
            Some(token),
        );
        match (cause, result) {
            ("stopping", Err(OpenFailure::Other(e))) => assert_eq!(e.py_message, "daemon stopping"),
            ("unconfirmed", Err(OpenFailure::CloseBlocked)) => {}
            ("holder", Err(OpenFailure::Held(report))) => assert_eq!(report.pids, [71]),
            ("open", Err(OpenFailure::Other(e))) => assert_eq!(e.py_message, "open refused"),
            _ => panic!("拒絕原因必須保留"),
        }
        assert!(matches!(
            lock(&ctx.shared.inner).custody.terminals[&token].handle,
            TerminalHandle::NoHandle
        ));
        assert_eq!(m.serial.open_attempts(REAL), usize::from(cause == "open"));
        assert_eq!(m.device(REAL).close_count(), 0);
        assert!(m.device(REAL).take_tx().is_empty());
        lock(&ctx.shared.inner).stopping = false;
    }
}

#[test]
fn mismatched_preopened_close_failure_prevents_new_open() {
    let m = rig();
    let (ctx, mailbox) = context(&m);
    let p = pre(&m);
    m.device(REAL)
        .fail_close(PalError::plain(PalErrorKind::Io, "close refused"));
    let result = ctx.open_bridge_with(
        DevicePath("/fake/new-uart".into()),
        serial_cfg(),
        true,
        None,
        None,
        &mailbox.control_sender(),
        Some(p),
        None,
    );
    assert!(matches!(result, Err(OpenFailure::CloseUnconfirmed(ref e))
        if matches!(**e, OpenFailure::Other(ref error) if error.py_message == "預開 UART handle 未確認關閉")));
    assert_eq!(m.serial.open_attempts("/fake/new-uart"), 0);
    assert_eq!(m.device(REAL).close_count(), 1);
    assert!(ctx.shared.unconfirmed_closes.contains(BY));
    assert!(m.device(REAL).take_tx().is_empty());
}

#[test]
fn open_return_rechecks_stop_unconfirmed_and_cancelled_custody() {
    for cause in ["stopping", "unconfirmed", "cancel", "cancel-close-fails"] {
        let m = rig();
        let (ctx, mailbox) = context(&m);
        publish_device(&m);
        let token = cause.starts_with("cancel").then(|| register_open(&m, &ctx));
        m.serial.block_open(REAL);
        if cause.ends_with("fails") {
            m.device(REAL)
                .fail_close(PalError::plain(PalErrorKind::Io, "close refused"));
        }
        // 事件閘門把交錯固定在 open 進入之後、返回之前，不用 sleep。
        std::thread::scope(|scope| {
            struct ReleaseGate<'a>(&'a support::RigSerial);
            impl Drop for ReleaseGate<'_> {
                fn drop(&mut self) {
                    self.0.release_open(REAL);
                }
            }
            let sender = mailbox.control_sender();
            let ctx_ref = &ctx;
            let opened = scope.spawn(move || {
                ctx_ref.open_bridge_with(
                    DevicePath(REAL.into()),
                    serial_cfg(),
                    false,
                    None,
                    None,
                    &sender,
                    None,
                    token,
                )
            });
            let _release = ReleaseGate(&m.serial);
            m.serial.wait_open_attempts(REAL, 1, WAIT);
            match cause {
                "stopping" => lock(&ctx.shared.inner).stopping = true,
                "unconfirmed" => ctx.shared.unconfirmed_closes.insert(BY),
                _ => {
                    lock(&ctx.shared.inner)
                        .custody
                        .custody
                        .get_mut(BY)
                        .unwrap()
                        .cancel = Some(crate::custody::CustodyCancel::Release)
                }
            }
            m.serial.release_open(REAL);
            match (cause, opened.join().unwrap()) {
                ("stopping", Err(OpenFailure::Other(e))) => {
                    assert_eq!(e.py_message, "daemon stopping")
                }
                ("unconfirmed", Err(OpenFailure::CloseBlocked))
                | ("cancel", Err(OpenFailure::Cancelled)) => {}
                ("cancel-close-fails", Err(OpenFailure::CloseUnconfirmed(e))) => {
                    assert!(matches!(*e, OpenFailure::Cancelled))
                }
                _ => panic!("開埠期間取消必須收回 handle"),
            }
        });
        assert_eq!(m.device(REAL).close_count(), 1);
        assert!(m.device(REAL).take_tx().is_empty());
        if let Some(token) = token {
            let inner = lock(&ctx.shared.inner);
            assert!(matches!(
                inner.custody.terminals[&token].handle,
                TerminalHandle::Closed | TerminalHandle::Failed { .. }
            ));
        }
        lock(&ctx.shared.inner).stopping = false;
    }
}

#[test]
fn custody_taken_slot_rejects_changed_path_and_keeps_close_receipt() {
    for fails in [false, true] {
        let m = rig();
        let (ctx, mailbox) = context(&m);
        let p = pre(&m);
        let token = register_open(&m, &ctx);
        lock(&ctx.shared.inner)
            .custody
            .custody
            .get_mut(BY)
            .unwrap()
            .phase = CustodyPhase::Taken {
            taker: CustodyTaker::OpenJob {
                actor: ctx.actor_id,
            },
        };
        *lock(&ctx.io.preopened) = Some(Preopened::claimed(REAL.into(), p.parts, token));
        if fails {
            m.device(REAL)
                .fail_close(PalError::plain(PalErrorKind::Io, "close refused"));
        }
        let result = ctx.open_bridge_custody(
            token,
            DevicePath("/fake/new-uart".into()),
            serial_cfg(),
            None,
            None,
            &mailbox.control_sender(),
        );
        if fails {
            assert!(matches!(result, Err(OpenFailure::CloseUnconfirmed(_))));
        } else {
            assert!(matches!(result, Err(OpenFailure::Cancelled)));
        }
        assert!(lock(&ctx.io.preopened).is_none());
        assert_eq!(m.device(REAL).close_count(), 1);
        assert_eq!(m.serial.open_attempts("/fake/new-uart"), 0);
        assert!(m.device(REAL).take_tx().is_empty());
        assert_eq!(ctx.shared.unconfirmed_closes.contains(BY), fails);
    }
}

#[test]
fn executor_binding_reply_persistence_and_console_barrier_keep_their_payloads() {
    let m = rig();
    let (mut exec, mailbox) = executor(&m);
    let (tx, events) = crate::mailbox::control_channel(32);
    exec.execute(
        Effect::PublishBinding {
            by_id: "/fake/rebound".into(),
            bind_gen: 17,
        },
        &tx,
        &tx,
    );
    {
        let inner = lock(&exec.shared.inner);
        let e = &inner.sessions["t:COM0"];
        assert_eq!(e.binding_generation, 17);
        assert_eq!(e.profile.device_by_id, "/fake/rebound");
        assert_eq!(lock(&e.io.profile).device_by_id, "/fake/rebound");
    }
    let (reply, received) = crossbeam_channel::bounded(1);
    exec.execute(
        Effect::Reply(reply, Ok(pydict! { "ok" => false, "marker" => "原回應" })),
        &tx,
        &tx,
    );
    assert_eq!(
        received.recv_timeout(WAIT).unwrap().unwrap(),
        pydict! { "ok" => false, "marker" => "原回應" }
    );
    // 用斷線的本案例 queue 模擬拒收，避免依賴 OS thread 建立失敗。
    let (dead_tx, dead_rx) = crossbeam_channel::unbounded();
    drop(dead_rx);
    exec.persist_jobs.tx = Some(dead_tx);
    exec.execute(
        Effect::Persist {
            commit_id: 93,
            delta: StateDelta::Binding {
                sid: "t:COM0".into(),
                by_id: Some("/fake/rebound".into()),
            },
        },
        &tx,
        &tx,
    );
    let ControlEvent::StateCommitted { commit_id, result } = events.recv_timeout(WAIT).unwrap()
    else {
        panic!("提交回條")
    };
    assert_eq!(commit_id, 93);
    assert_eq!(result.unwrap_err().py_message, "持久化工作者無法受理");
    assert_eq!(
        exec.shared.model_snapshot().bindings["t:COM0"],
        "/fake/rebound"
    );
    exec.execute(Effect::ConsoleInputBarrier { token: 81 }, &tx, &tx);
    let data = mailbox.data_receiver_for_test().recv_timeout(WAIT).unwrap();
    assert!(
        matches!(data, DataEvent::ConsoleInputBarrier { token: 81, dropped } if dropped.is_empty())
    );
    exec.execute(Effect::Warn("可觀察警告".into()), &tx, &tx);
    assert!(m.warnings().iter().any(|line| line == "可觀察警告"));
}

/// G5：data lane 滿的當下也不得遺失屏障，否則 console 的輸入會一直被丟棄。
#[test]
fn input_barrier_without_hub_survives_a_full_data_lane() {
    let m = rig();
    let (mut exec, mailbox) = executor(&m);
    let (tx, _events) = crate::mailbox::control_channel(8);
    while exec.data.try_send(DataEvent::ConsoleInputBarrier { token: 0, dropped: Vec::new() }).is_ok() {}
    exec.execute(Effect::ConsoleInputBarrier { token: 81 }, &tx, &tx);
    let data = mailbox.data_receiver_for_test();
    while !matches!(
        data.recv_timeout(WAIT).expect("data lane 騰出空位後收到屏障"),
        DataEvent::ConsoleInputBarrier { token: 81, .. }
    ) {}
}

/// J6：data lane 滿、等空位的執行緒也建不起來時，屏障在騰出空位之後的下一筆事件送出，只送一次；只告警一次。期間若又要求
/// 新的屏障，只送新的。
#[test]
fn input_barrier_is_retried_when_the_waiting_thread_cannot_start() {
    for superseded in [false, true] {
        let m = rig();
        let (mut exec, mailbox) = executor(&m);
        let (tx, _events) = crate::mailbox::control_channel(8);
        exec.fail_barrier_thread = true;
        let filler = || DataEvent::ConsoleInputBarrier { token: 0, dropped: Vec::new() };
        while exec.data.try_send(filler()).is_ok() {}
        exec.execute(Effect::ConsoleInputBarrier { token: 81 }, &tx, &tx);
        if superseded {
            exec.execute(Effect::ConsoleInputBarrier { token: 82 }, &tx, &tx);
        }
        exec.finish_event();
        let data = mailbox.data_receiver_for_test();
        let warned = m.warnings().len();
        // actor 收下一筆事件、處理完。
        for _ in 0..2 {
            assert!(matches!(data.try_recv(), Ok(DataEvent::ConsoleInputBarrier { token: 0, .. })));
            exec.finish_event();
        }
        let sent: Vec<u64> = data
            .try_iter()
            .filter_map(|event| match event {
                DataEvent::ConsoleInputBarrier { token, .. } if token != 0 => Some(token),
                _ => None,
            })
            .collect();
        assert_eq!(sent, [if superseded { 82 } else { 81 }]);
        assert_eq!(m.warnings().len(), warned, "重試不再告警");
    }
}

#[test]
fn bind_validation_and_placeholder_return_before_side_effects() {
    let m = rig();
    let mut requested = None;
    assert_eq!(
        m.mgr.bind_with("COM0", "  ", &mut requested).unwrap(),
        pydict! { "ok" => false, "error_code" => "INVALID_ARGS" }
    );
    assert_eq!(
        m.mgr.bind_with("missing", BY, &mut requested).unwrap(),
        pydict! { "ok" => false, "error_code" => "SESSION_NOT_FOUND", "selector" => "missing" }
    );
    lock(&m.mgr.shared.inner)
        .sessions
        .get_mut("t:COM0")
        .unwrap()
        .released_placeholder = true;
    lock(&m.mgr.shared.inner).stopping = true;
    let before = m.load_state_now();
    let public = m.session("COM0");
    let result = m
        .mgr
        .bind_with("COM0", "/fake/other", &mut requested)
        .unwrap();
    assert_eq!(
        result,
        pydict! { "ok" => true, "released" => true,
        "recommended_action" => "device_attach", "session" => public }
    );
    assert!(requested.is_none());
    assert_eq!(m.load_state_now().bindings, before.bindings);
    assert_eq!(m.serial.open_attempts(REAL), 0);
    lock(&m.mgr.shared.inner).stopping = false;
}

#[test]
fn bind_cancels_parked_handle_before_changing_binding() {
    let m = rig();
    let shared = &m.mgr.shared;
    let op = AttachOp::new(BY, &shared.unconfirmed_closes, true, false, Some(pre(&m)));
    op.parked.store(true, Ordering::SeqCst);
    op.reattach_waiting.store(true, Ordering::SeqCst);
    lock(&shared.inner).inflight.insert(BY.into(), op.clone());
    let mut requested = None;
    let result = m
        .mgr
        .bind_with("COM0", " /fake/rebound ", &mut requested)
        .unwrap();
    assert!(is_ok(&result), "{result:?}");
    assert_eq!(requested, Some((BY.into(), true)));
    assert!(op.cancelled.load(Ordering::SeqCst));
    close_done(&m, 1);
    assert_eq!(
        lock(&shared.inner).sessions["t:COM0"].profile.device_by_id,
        "/fake/rebound"
    );
    assert_eq!(m.load_state_now().bindings["t:COM0"], "/fake/rebound");
}

#[test]
fn released_bootstrap_restores_sources_and_preserves_malformed_rows() {
    let mut loaded = LoadedState::default();
    for (sid, by) in [
        ("t:COM8", "pin-board"),
        ("t:COM9", "detected-board"),
        ("unknown:port", "unknown-board"),
        (
            "COM999999999999999999999999999999999999999999",
            "large-board",
        ),
        ("t:", "no-com"),
        ("t:COM7", ""),
    ] {
        loaded.released.insert(
            sid.into(),
            ReleasedRow {
                by_id: PyValue::from(by),
                released_by: PyValue::from("tester"),
                released_at: PyValue::Null,
                reason: PyValue::Null,
            },
        );
    }
    loaded.profile_pins.insert("pin-board".into(), "t".into());
    loaded
        .profile_detected
        .insert("detected-board".into(), "t".into());
    let m = ManagerRig::with(SHELL_PROFILE, loaded.clone(), None);
    let inner = lock(&m.mgr.shared.inner);
    assert_eq!(inner.sessions["t:COM8"].profile_source, "pin");
    assert_eq!(inner.sessions["t:COM9"].profile_source, "detected");
    assert!(inner.sessions["unknown:port"].released_placeholder);
    assert!(!inner.sessions.contains_key("t:"));
    assert!(!inner.sessions.contains_key("t:COM7"));
    assert!(inner.sessions.values().all(|entry| entry.sid == "t:COM0"
        || entry.released_placeholder
        || entry.profile_source != "yaml-target"));
    drop(inner);
    assert_eq!(m.state_of("COM8").as_deref(), Some("RELEASED"));
    assert_eq!(m.load_state_now().released, loaded.released);
    assert!(m.warnings().iter().any(|line| line.contains("缺少 COM")));
    assert!(m.warnings().iter().any(|line| line.contains("缺少 by_id")));
}

#[test]
fn retire_invalid_placeholder_returns_device_cause_and_closes_owned_handle() {
    let m = rig();
    let (mut exec, _mailbox) = executor(&m);
    let p = pre(&m);
    let token = {
        let mut inner = lock(&m.mgr.shared.inner);
        inner
            .sessions
            .get_mut("t:COM0")
            .unwrap()
            .released_placeholder = true;
        let token = inner
            .custody
            .register(
                BY,
                REAL,
                CustodyOwner::Session {
                    actor: exec.actor_id,
                },
                CustodyTaker::Worker("placeholder".into()),
            )
            .unwrap();
        inner.custody.custody.get_mut(BY).unwrap().phase = CustodyPhase::Held {
            parts: Some(p.parts),
        };
        token
    };
    let (tx, _events) = crate::mailbox::control_channel(32);
    let mut feedback = VecDeque::new();
    exec.retire_placeholder(
        token,
        crate::session_core::RetireKind::Opened,
        REAL,
        &tx,
        &mut feedback,
    );
    assert!(
        matches!(feedback.pop_front(), Some(ControlEvent::RetireResult { token: actual,
        outcome: crate::mailbox::RetireOutcome::Invalid { device: true, closing: true } }) if actual == token)
    );
    close_done(&m, 1);
    assert!(lock(&m.mgr.shared.inner).sessions.contains_key("t:COM0"));
    assert!(matches!(
        lock(&m.mgr.shared.inner).custody.terminals[&token].handle,
        TerminalHandle::Closed
    ));
}

fn pre(m: &ManagerRig) -> Preopened {
    let h = m
        .serial
        .open_exclusive(&DevicePath(REAL.into()), &serial_cfg())
        .unwrap();
    Preopened::new(REAL.into(), HandleParts::split(h))
}

fn rig() -> ManagerRig {
    let m = ManagerRig::with(SHELL_PROFILE, LoadedState::default(), None);
    m.add_device_at(BY, REAL);
    m
}

/// 同 `rig()`，另設定本裝置的 com0com console 對。
fn rig_with_serial_console(port: &str) -> ManagerRig {
    set_next_serial_console(port);
    rig()
}

/// 本執行緒下一個 rig 採用的 com0com console 對。
fn set_next_serial_console(port: &str) {
    let pair = sw_proto::config_types::SerialConsolePair { console_port: port.into(), peer_port: "/fake/peer".into() };
    support::NEXT_SERIAL_CONSOLE.with(|next| *next.borrow_mut() = Some(sw_proto::config_types::SerialConsoleMap([(BY.to_string(), pair)].into_iter().collect())));
}

fn context(m: &ManagerRig) -> (OpenCtx, Mailbox) {
    let inner = lock(&m.mgr.shared.inner);
    let e = inner.sessions.values().next().unwrap();
    let mailbox = Mailbox::new(64, 64);
    (
        OpenCtx {
            shared: m.mgr.shared.clone(),
            io: e.io.clone(),
            fence: e.fence.clone(),
            data: mailbox.data_sender(),
            com: e.profile.com.clone(),
            hub: None,
            hub_tap: None,
            actor_id: e.actor_id,
            profile_generation: m.mgr.shared.catalog().generation,
        },
        mailbox,
    )
}

fn close_done(m: &ManagerRig, count: usize) {
    let inner = lock(&m.mgr.shared.inner);
    let (_guard, elapsed) = m
        .mgr
        .shared
        .cv
        .wait_timeout_while(inner, WAIT, |_| m.device(REAL).close_count() < count)
        .unwrap_or_else(|e| e.into_inner());
    assert!(!elapsed.timed_out(), "等待替身 handle 關閉事件逾時");
    assert_eq!(m.device(REAL).close_count(), count);
    assert!(!m.device(REAL).is_open());
    assert!(m.device(REAL).take_tx().is_empty());
}

#[test]
fn open_rejects_stop_and_unconfirmed_before_using_preopened_handle() {
    for stopping in [true, false] {
        let m = rig();
        let (ctx, mailbox) = context(&m);
        let p = pre(&m);
        if stopping {
            lock(&ctx.shared.inner).stopping = true;
        } else {
            ctx.shared.unconfirmed_closes.insert(BY);
        }
        let result = ctx.open_bridge_with(
            DevicePath(REAL.into()),
            serial_cfg(),
            false,
            None,
            None,
            &mailbox.control_sender(),
            Some(p),
            None,
        );
        match result {
            Err(OpenFailure::Other(e)) if stopping => assert_eq!(e.py_message, "daemon stopping"),
            Err(OpenFailure::CloseBlocked) if !stopping => {}
            _ => panic!("應拒絕並關閉預開 handle"),
        }
        close_done(&m, 1);
        assert_eq!(m.serial.open_attempts(REAL), 1);
        lock(&ctx.shared.inner).stopping = false;
    }
}

#[test]
fn custody_changed_path_closes_once_and_reports_terminal() {
    let m = rig();
    let (ctx, mailbox) = context(&m);
    let p = pre(&m);
    let token = {
        let mut inner = lock(&ctx.shared.inner);
        let token = inner
            .custody
            .register(
                BY,
                REAL,
                CustodyOwner::Session {
                    actor: ctx.actor_id,
                },
                CustodyTaker::OpenJob {
                    actor: ctx.actor_id,
                },
            )
            .unwrap();
        inner.custody.custody.get_mut(BY).unwrap().phase = CustodyPhase::Held {
            parts: Some(p.parts),
        };
        token
    };
    let result = ctx.open_bridge_custody(
        token,
        DevicePath("/fake/changed".into()),
        serial_cfg(),
        None,
        None,
        &mailbox.control_sender(),
    );
    assert!(matches!(result, Err(OpenFailure::Cancelled)));
    close_done(&m, 1);
    assert!(matches!(
        lock(&ctx.shared.inner).custody.terminals[&token].handle,
        TerminalHandle::Closed
    ));
    assert!(matches!(
        ctx.open_bridge_custody(
            token,
            DevicePath(REAL.into()),
            serial_cfg(),
            None,
            None,
            &mailbox.control_sender()
        ),
        Err(OpenFailure::CloseBlocked)
    ));
}

#[test]
fn spawn_rejects_preopened_on_each_admission_gate_and_closes_it() {
    for gate in [
        "stop",
        "unconfirmed",
        "released",
        "placeholder",
        "inflight",
        "offline",
        "closing",
    ] {
        let m = rig();
        let shared = &m.mgr.shared;
        let p = pre(&m);
        {
            let mut inner = lock(&shared.inner);
            match gate {
                "stop" => inner.stopping = true,
                "unconfirmed" => shared.unconfirmed_closes.insert(BY),
                "released" => {
                    shared.model_apply(StateDelta::Released {
                        sid: "gone:COM9".into(),
                        row: ReleasedRow {
                            by_id: PyValue::from(BY),
                            released_by: PyValue::from("agent"),
                            released_at: PyValue::Null,
                            reason: PyValue::Null,
                        },
                    });
                }
                "placeholder" => {
                    inner
                        .sessions
                        .values_mut()
                        .next()
                        .unwrap()
                        .released_placeholder = true
                }
                "inflight" => {
                    inner.inflight.insert(
                        BY.into(),
                        AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None),
                    );
                }
                "offline" => {}
                "closing" => {
                    let token = inner
                        .custody
                        .register(
                            BY,
                            REAL,
                            CustodyOwner::Reaper,
                            CustodyTaker::Worker("close".into()),
                        )
                        .unwrap();
                    inner.custody.custody.get_mut(BY).unwrap().phase = CustodyPhase::Closing {
                        job: token.to_string(),
                    };
                }
                _ => unreachable!(),
            }
        }
        shared.spawn_attach_with(BY, false, false, Some(p));
        close_done(&m, 1);
        assert_eq!(m.serial.open_attempts(REAL), 1, "{gate} 不重開");
        assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"));
        let mut inner = lock(&shared.inner);
        inner.stopping = false;
        inner.inflight.clear();
        inner.custody.custody.clear();
    }
}

#[test]
fn parked_release_returns_handle_or_settles_explicit_empty_record() {
    for has_parts in [true, false] {
        let m = rig();
        let shared = &m.mgr.shared;
        let parts = has_parts.then(|| pre(&m).parts);
        let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
        op.parked.store(true, Ordering::SeqCst);
        let mut inner = lock(&shared.inner);
        inner
            .custody
            .register_with_token(
                BY,
                op.token,
                REAL,
                CustodyOwner::Parked,
                CustodyTaker::Worker("park".into()),
            )
            .unwrap();
        inner.custody.custody.get_mut(BY).unwrap().phase = CustodyPhase::Held { parts };
        inner.inflight.insert(BY.into(), op.clone());
        let deadline = Instant::now() + WAIT;
        let (claims, p) =
            Shared::claim_by_id_for_release_locked(&mut inner, "t:COM0", BY, deadline);
        assert!(!inner.inflight.contains_key(BY));
        assert!(!op.parked.load(Ordering::SeqCst));
        if has_parts {
            assert_eq!(claims.len(), 1);
            assert_eq!(claims[0].token, op.token);
            assert_eq!(claims[0].outcome, CustodyClaimOutcome::Closing);
            assert_eq!(claims[0].deadline, deadline);
            assert_eq!(inner.custody.custody[BY].watchers, ["t:COM0"]);
            drop(inner);
            assert!(p.unwrap().parts.close().closed);
            close_done(&m, 1);
        } else {
            assert!(claims.is_empty() && p.is_none());
            assert!(matches!(
                inner.custody.terminals[&op.token].handle,
                TerminalHandle::NoHandle
            ));
        }
    }
}

#[test]
fn failed_worker_release_reuses_first_deadline_with_or_without_record() {
    for with_record in [true, false] {
        let m = rig();
        let shared = &m.mgr.shared;
        let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
        op.close_failed.store(true, Ordering::SeqCst);
        let mut inner = lock(&shared.inner);
        let token = with_record.then(|| {
            inner
                .custody
                .register(
                    BY,
                    REAL,
                    CustodyOwner::Reaper,
                    CustodyTaker::Worker("failed".into()),
                )
                .unwrap()
        });
        inner.inflight.insert(BY.into(), op);
        let first = Instant::now() + WAIT;
        for candidate in [first, first + WAIT] {
            let (claims, p) =
                Shared::claim_by_id_for_release_locked(&mut inner, "t:COM0", BY, candidate);
            assert!(p.is_none());
            assert_eq!(claims.len(), 1);
            assert_eq!(claims[0].outcome, CustodyClaimOutcome::Failed);
            assert_eq!(claims[0].deadline, first);
            if let Some(token) = token {
                assert_eq!(claims[0].token, token);
            }
        }
        inner.inflight.clear();
        inner.custody.custody.clear();
    }
}

#[test]
fn worker_finish_publishes_failure_and_success_without_losing_replacement() {
    let m = rig();
    let shared = &m.mgr.shared;
    let failed = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
    lock(&shared.inner)
        .inflight
        .insert(BY.into(), failed.clone());
    assert!(!shared.finish_worker_op(
        BY,
        &failed,
        Some(CloseReceipt {
            closed: false,
            excl_cleared: false,
            error: Some(PalError::plain(PalErrorKind::Io, "close denied"))
        })
    ));
    assert!(shared.unconfirmed_closes.contains(BY));
    assert!(m.warnings().iter().any(|w| w.contains("close denied")));
    let replacement = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
    lock(&shared.inner)
        .inflight
        .insert(BY.into(), replacement.clone());
    let old = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
    assert!(!shared.finish_worker_op(BY, &old, None));
    assert_eq!(lock(&shared.inner).inflight[BY].token, replacement.token);
    assert!(!shared.finish_worker_op(BY, &replacement, None));
    assert!(!lock(&shared.inner).inflight.contains_key(BY));
}

#[test]
fn worker_custody_reuses_claimed_token_and_refuses_unknown_claim() {
    let m = rig();
    let shared = &m.mgr.shared;
    let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
    let p = pre(&m);
    let mut inner = lock(&shared.inner);
    let token = Shared::place_worker_custody_locked(&mut inner, BY, &op, p)
        .unwrap_or_else(|_| panic!("登記"));
    let rec = inner.custody.custody.get_mut(BY).unwrap();
    let CustodyPhase::Held { parts } = &mut rec.phase else {
        panic!("Held")
    };
    let p = Preopened::claimed(REAL.into(), parts.take().unwrap(), token);
    rec.cancel = Some(crate::custody::CustodyCancel::Release);
    assert_eq!(
        Shared::place_worker_custody_locked(&mut inner, BY, &op, p)
            .unwrap_or_else(|_| panic!("重用")),
        token
    );
    let rec = inner.custody.custody.get_mut(BY).unwrap();
    assert_eq!(
        rec.owner,
        CustodyOwner::Worker(format!("attach-{}", op.token))
    );
    assert!(rec.cancel.is_none());
    let CustodyPhase::Held { parts } = &mut rec.phase else {
        panic!("Held")
    };
    let p = Preopened::claimed(REAL.into(), parts.take().unwrap(), token + 999);
    let rejected = Shared::place_worker_custody_locked(&mut inner, BY, &op, p)
        .err()
        .expect("未知 token 拒絕");
    inner.custody.custody.clear();
    drop(inner);
    assert!(rejected.parts.close().closed);
    close_done(&m, 1);
}

#[test]
fn stalled_reply_preserves_error_fields_for_missing_and_live_actor() {
    let m = rig();
    let missing = m.mgr.attach_op_stalled_reply("missing");
    assert_eq!(
        missing,
        pydict! { "ok" => false, "error_code" => "SESSION_NOT_FOUND", "selector" => "missing" }
    );
    let live = m.mgr.attach_op_stalled_reply("t:COM0");
    assert_eq!(live.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(
        live.get("error_code"),
        Some(&PyValue::from("SESSION_RECOVERING"))
    );
    assert_eq!(live.get("drain_stalled"), Some(&PyValue::Bool(true)));
    assert_eq!(live.get("drain_timeout_epoch"), Some(&PyValue::from(0)));
}

fn executor(m: &ManagerRig) -> (ManagerExec, Mailbox) {
    let (ctx, mailbox) = context(m);
    let rx = lock(&ctx.io.current_rx).clone();
    let exec = ManagerExec {
        shared: ctx.shared.clone(),
        io: ctx.io,
        rx,
        fence: ctx.fence,
        data: ctx.data,
        workers: Arc::new(Mutex::new(HashMap::new())),
        runners: HashMap::new(),
        hub: None,
        pumps: HashMap::new(),
        hub_input_epoch: Arc::new(AtomicU64::new(0)),
        hub_generation: 0,
        hub_waiting: None,
        unanswered_barrier: None,
        fail_barrier_thread: false,
        bind_console_watches: Vec::new(),
        open_jobs: JobQueue::new(
            "coverage-open",
            &ctx.shared.clock,
            ctx.shared.background_jobs.clone(),
        ),
        persist_jobs: JobQueue::new(
            "coverage-persist",
            &ctx.shared.clock,
            ctx.shared.background_jobs.clone(),
        ),
        opened_rx: Arc::new(Mutex::new(HashMap::new())),
        actor_id: ctx.actor_id,
        prepared_human_guards: VecDeque::new(),
    };
    (exec, mailbox)
}

#[test]
fn executor_updates_lease_index_and_reports_unsent_human_bytes() {
    use crate::human_console::human_tx::HumanTxTag;
    use crate::session_core::LeaseIndexOp;
    let m = rig();
    let (mut exec, _mailbox) = executor(&m);
    let (control, events) = crate::mailbox::control_channel(32);
    for op in [
        LeaseIndexOp::Insert {
            interactive_id: "a".into(),
        },
        LeaseIndexOp::InsertTcpMirror {
            interactive_id: "b".into(),
        },
    ] {
        exec.execute(Effect::LeaseIndex(op), &control, &control);
    }
    {
        let inner = lock(&exec.shared.inner);
        assert_eq!(
            inner.interactive.get("a").map(String::as_str),
            Some("t:COM0")
        );
        assert_eq!(
            inner.interactive.get("b").map(String::as_str),
            Some("t:COM0")
        );
        assert!(inner.tcp_mirror_leases.contains("b"));
    }
    exec.execute(
        Effect::LeaseIndex(LeaseIndexOp::Remove {
            interactive_id: "b".into(),
        }),
        &control,
        &control,
    );
    assert!(!lock(&exec.shared.inner).interactive.contains_key("b"));
    assert!(!lock(&exec.shared.inner).tcp_mirror_leases.contains("b"));
    let tag = HumanTxTag::new_for_test(1, "human", 1, 0, TxClass::HumanRaw, 3);
    let permit = TxPermit {
        op_id: OpId(555),
        epoch: 999,
        owner_gen: 0,
        fsm_gen: 0,
        class: TxClass::HumanRaw,
        source: "human".into(),
        cmd_id: None,
        log: true,
        secret_tx: None,
        input_epoch: None,
        replay_hold: None,
        probe_id: None,
    };
    exec.prepared_human_guards
        .push_back(exec.rx.begin_human_submit());
    exec.human_tx(tag.clone(), permit, b"key".to_vec(), &control);
    let event = events.recv_timeout(WAIT).unwrap();
    let ControlEvent::HumanTxCompleted {
        tag: actual,
        report,
    } = event
    else {
        panic!("完成回條")
    };
    assert_eq!(actual, tag);
    assert_eq!(report.epoch, 999);
    assert_eq!(report.op_id, OpId(555));
    assert_eq!(report.result.outcome, TxOutcome::NotSubmitted);
    assert!(report.wal.is_none() && report.reject.is_none());
    assert!(m.device(REAL).take_tx().is_empty());
}

#[test]
fn preopened_configure_failure_keeps_original_error_and_close_evidence() {
    for close_fails in [false, true] {
        let m = rig();
        let (ctx, mailbox) = context(&m);
        let p = pre(&m);
        m.device(REAL)
            .fail_configure(PalError::plain(PalErrorKind::Io, "configure refused"));
        if close_fails {
            m.device(REAL)
                .fail_close(PalError::plain(PalErrorKind::Io, "close refused"));
        }
        let result = ctx.open_bridge_with(
            DevicePath(REAL.into()),
            serial_cfg(),
            false,
            None,
            None,
            &mailbox.control_sender(),
            Some(p),
            None,
        );
        match result {
            Err(OpenFailure::Other(error)) if !close_fails => {
                assert_eq!(error.py_message, "configure refused")
            }
            Err(OpenFailure::CloseUnconfirmed(error)) if close_fails => {
                assert!(
                    matches!(*error, OpenFailure::Other(ref e) if e.py_message == "configure refused")
                );
                assert!(ctx.shared.unconfirmed_closes.contains(BY));
            }
            _ => panic!("設定失敗必須關閉並保留錯誤"),
        }
        assert_eq!(m.device(REAL).close_count(), 1);
        assert!(m.device(REAL).take_tx().is_empty());
        assert_eq!(m.serial.open_attempts(REAL), 1);
    }
}

/// 請求以 COM 解析出內部編號後、送達之前剛好改名：必須送到同一個 session，不得回 SESSION_NOT_FOUND。
#[test]
fn request_resolved_before_rename_still_reaches_the_same_session() {
    let m = rig();
    let shared = &m.mgr.shared;
    let template = |name: &str| {
        let mut tpl = lock(&shared.inner).sessions.values().next().unwrap().profile.template.clone();
        tpl.profile_name = name.into();
        tpl
    };
    let resolved = m.mgr.resolve("COM0").unwrap();
    assert_eq!(resolved, "t:COM0");
    for name in ["second", "third"] {
        let (tpl, current) = (template(name), m.mgr.resolve("COM0").unwrap());
        assert_eq!(shared.rematerialize(&current, &tpl, "pin", shared.catalog().generation, None), Some(format!("{name}:COM0")));
        // 一般請求與由 manager 自行處理的 clear 都以解析當時的編號送達。
        let state = m.mgr.route_with_selector(&resolved, SessionRequest::GetState, WAIT, "COM0").unwrap();
        assert!(is_ok(&state), "{state:?}");
        assert!(is_ok(&m.mgr.route_with_selector(&resolved, SessionRequest::Clear, WAIT, "COM0").unwrap()));
    }
    // 只補送達途中的改名；呼叫者自己給舊編號仍查無。
    assert_eq!(m.mgr.resolve(&resolved), None);
    // 舊編號再次成為現行編號時以現行為準；session 移除後不得指到別處。
    let tpl = template("t");
    assert_eq!(shared.rematerialize("third:COM0", &tpl, "pin", shared.catalog().generation, None), Some("t:COM0".into()));
    assert!(is_ok(&m.mgr.route_with_selector("second:COM0", SessionRequest::GetState, WAIT, "COM0").unwrap()));
    let entry = lock(&shared.inner).sessions.shift_remove("t:COM0").unwrap();
    let gone = m.mgr.route_with_selector("second:COM0", SessionRequest::GetState, WAIT, "COM0").unwrap();
    assert_eq!(str_of(&gone, "error_code").as_deref(), Some("SESSION_NOT_FOUND"));
    assert_eq!(str_of(&gone, "selector").as_deref(), Some("COM0"));
    lock(&shared.inner).sessions.insert("t:COM0".into(), entry);
}

#[test]
fn rematerialize_moves_custom_alias_and_binding_to_new_identity() {
    let m = rig();
    let shared = &m.mgr.shared;
    // YAML target 的 alias 優先；本案例模擬已偵測 session 的自訂 alias。
    let profile = lock(&shared.inner).sessions["t:COM0"].profile.clone();
    assert!(is_ok(
        &shared
            .request(
                "t:COM0",
                SessionRequest::SetProfile {
                    profile,
                    profile_source: "detected".into(),
                },
                WAIT
            )
            .unwrap()
    ));
    lock(&shared.inner)
        .sessions
        .get_mut("t:COM0")
        .unwrap()
        .profile_source = "detected".into();
    assert!(is_ok(&m.mgr.alias_set("t:COM0", "bench").unwrap()));
    shared.model_apply(StateDelta::Binding {
        sid: "t:COM0".into(),
        by_id: Some(BY.into()),
    });
    let mut tpl = lock(&shared.inner).sessions["t:COM0"]
        .profile
        .template
        .clone();
    tpl.profile_name = "replacement".into();
    assert_eq!(
        shared.rematerialize("t:COM0", &tpl, "pin", shared.catalog().generation, None),
        Some("replacement:COM0".into())
    );
    assert_eq!(m.mgr.resolve("bench"), Some("replacement:COM0".into()));
    let state = m.load_state_now();
    assert!(!state.bindings.contains_key("t:COM0"));
    assert_eq!(
        state.bindings.get("replacement:COM0").map(String::as_str),
        Some(BY)
    );
    assert_eq!(
        state.aliases["bench"].get("session_id"),
        Some(&PyValue::from("replacement:COM0"))
    );
    assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"));
    assert_eq!(shared.rematerialize("missing", &tpl, "pin", shared.catalog().generation, None), None);
}

#[test]
fn release_claim_handles_parked_without_ledger_and_foreign_closing() {
    let m = rig();
    let shared = &m.mgr.shared;
    let p = pre(&m);
    let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, Some(p));
    op.parked.store(true, Ordering::SeqCst);
    let mut inner = lock(&shared.inner);
    inner.inflight.insert(BY.into(), op);
    let (claims, p) =
        Shared::claim_by_id_for_release_locked(&mut inner, "t:COM0", BY, Instant::now() + WAIT);
    assert!(claims.is_empty());
    assert!(p.is_some());
    drop(inner);
    assert!(p.unwrap().parts.close().closed);
    close_done(&m, 1);
    let mut inner = lock(&shared.inner);
    assert!(
        Shared::claim_by_id_for_release_locked(&mut inner, "t:COM0", "", Instant::now())
            .0
            .is_empty()
    );
    let token = inner
        .custody
        .register(
            BY,
            REAL,
            CustodyOwner::Reaper,
            CustodyTaker::Worker("close".into()),
        )
        .unwrap();
    inner.custody.custody.get_mut(BY).unwrap().phase = CustodyPhase::Closing {
        job: "close".into(),
    };
    let deadline = Instant::now() + WAIT;
    for candidate in [deadline, deadline + WAIT] {
        let (claims, p) =
            Shared::claim_by_id_for_release_locked(&mut inner, "t:COM0", BY, candidate);
        assert!(p.is_none());
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].token, token);
        assert_eq!(claims[0].outcome, CustodyClaimOutcome::Closing);
        assert_eq!(claims[0].deadline, deadline);
        assert_eq!(inner.custody.custody[BY].watchers, ["t:COM0"]);
    }
    inner.custody.custody.clear();
}

#[test]
fn weak_reaper_without_manager_still_closes_owned_handle() {
    use crate::custody::{ActorExitedJob, ActorId, ReaperCallback, ReaperCmd};
    let m = rig();
    let mut p = pre(&m);
    struct CloseSignal(
        sw_pal::traits::CloseToken,
        crossbeam_channel::Sender<CloseReceipt>,
    );
    impl sw_pal::traits::CloseImpl for CloseSignal {
        fn is_alive(&self) -> bool {
            self.0.is_alive()
        }
        fn close(self: Box<Self>) -> CloseReceipt {
            let receipt = self
                .0
                .close(Box::new(support::NoopReader), Box::new(support::NoopWriter));
            self.1.send(receipt.clone()).unwrap();
            receipt
        }
    }
    let (closed, receipt) = crossbeam_channel::bounded(1);
    p.parts.close = sw_pal::traits::CloseToken::new(Box::new(CloseSignal(p.parts.close, closed)));
    let reaper = WeakSharedReaper(std::sync::Weak::new());
    let (tx, _rx) = crate::mailbox::control_channel(8);
    assert_eq!(
        reaper.handle_cmd(
            ReaperCmd::RunJob {
                job: Box::new(ActorExitedJob::CloseHeld {
                    token: 7,
                    by_id: BY.into(),
                    parts: Some(p.parts),
                })
            },
            &tx
        ),
        0
    );
    let receipt = receipt.recv_timeout(WAIT).unwrap();
    assert!(receipt.closed && receipt.excl_cleared);
    close_done(&m, 1);
    assert_eq!(
        reaper.handle_cmd(
            ReaperCmd::ActorExited {
                actor: ActorId::allocate()
            },
            &tx
        ),
        0
    );
}

#[test]
fn parked_and_worker_offers_deliver_the_existing_handle_without_reopening() {
    for parked in [true, false] {
        let m = ManagerRig::with(support::PASSTHROUGH_PROFILE, LoadedState::default(), None);
        m.add_device_at(BY, REAL);
        let shared = &m.mgr.shared;
        let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
        let p = pre(&m);
        {
            let mut inner = lock(&shared.inner);
            inner.devices.insert(
                BY.into(),
                DeviceInfo {
                    by_id: BY.into(),
                    real_path: REAL.into(),
                    aliases: vec![],
                    usb: None,
                },
            );
            inner
                .custody
                .register_with_token(
                    BY,
                    op.token,
                    REAL,
                    if parked {
                        CustodyOwner::Parked
                    } else {
                        CustodyOwner::Worker("coverage".into())
                    },
                    CustodyTaker::Worker("coverage".into()),
                )
                .unwrap();
            inner.custody.custody.get_mut(BY).unwrap().phase = CustodyPhase::Held {
                parts: Some(p.parts),
            };
            if parked {
                op.parked.store(true, Ordering::SeqCst);
                inner.inflight.insert(BY.into(), op.clone());
            }
        }
        if parked {
            shared.offer_parked_to_session("p:COM0", BY, op.token, REAL);
        } else {
            assert!(shared.offer_worker_custody("p:COM0", BY, op.token, REAL, &op));
        }
        m.wait_state("COM0", "ATTACHED");
        assert_eq!(m.serial.open_attempts(REAL), 1);
        assert!(m.device(REAL).take_tx().is_empty());
        assert!(!op.parked.load(Ordering::SeqCst));
        assert!(!lock(&shared.inner).inflight.contains_key(BY));
        assert!(
            !lock(&shared.inner).custody.custody.contains_key(BY),
            "正式 worker 接手後移除保管紀錄"
        );
        assert_eq!(m.device(REAL).close_count(), 0);
    }
}

#[test]
fn cancelled_worker_offer_closes_handle_and_settles_actor_waiter() {
    let m = ManagerRig::with(support::PASSTHROUGH_PROFILE, LoadedState::default(), None);
    m.add_device_at(BY, REAL);
    let shared = &m.mgr.shared;
    let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
    op.cancel();
    let p = pre(&m);
    {
        let mut inner = lock(&shared.inner);
        inner
            .custody
            .register_with_token(
                BY,
                op.token,
                REAL,
                CustodyOwner::Worker("cancelled".into()),
                CustodyTaker::Worker("cancelled".into()),
            )
            .unwrap();
        inner.custody.custody.get_mut(BY).unwrap().phase = CustodyPhase::Held {
            parts: Some(p.parts),
        };
    }
    assert!(shared.offer_worker_custody("p:COM0", BY, op.token, REAL, &op));
    close_done(&m, 1);
    let inner = lock(&shared.inner);
    let (inner, elapsed) = shared
        .cv
        .wait_timeout_while(inner, WAIT, |inner| {
            !inner.custody.terminals.contains_key(&op.token)
        })
        .unwrap_or_else(|e| e.into_inner());
    assert!(!elapsed.timed_out(), "取消的交接沒有安全終態");
    drop(inner);
    assert!(matches!(
        lock(&shared.inner).custody.terminals[&op.token].handle,
        TerminalHandle::Closed
    ));
    assert!(!shared.unconfirmed_closes.contains(BY));
    assert_eq!(m.serial.open_attempts(REAL), 1);
}

#[test]
fn parked_offer_respects_close_in_progress_and_failed_terminal() {
    for phase in ["closing", "failed", "empty", "missing"] {
        let m = rig();
        let shared = &m.mgr.shared;
        let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
        op.parked.store(true, Ordering::SeqCst);
        {
            let mut inner = lock(&shared.inner);
            if phase != "missing" {
                inner
                    .custody
                    .register_with_token(
                        BY,
                        op.token,
                        REAL,
                        CustodyOwner::Parked,
                        CustodyTaker::Worker("parked".into()),
                    )
                    .unwrap();
                inner.custody.custody.get_mut(BY).unwrap().phase = match phase {
                    "closing" => CustodyPhase::Closing {
                        job: "other".into(),
                    },
                    "failed" => CustodyPhase::CloseFailed {
                        error: "close refused".into(),
                    },
                    _ => CustodyPhase::Held { parts: None },
                };
            }
            inner.inflight.insert(BY.into(), op.clone());
        }
        shared.offer_parked_to_session("t:COM0", BY, op.token, REAL);
        if phase == "closing" {
            assert!(matches!(
                lock(&shared.inner).custody.custody[BY].phase,
                CustodyPhase::Closing { .. }
            ));
            shared.finish_custody_close(
                BY,
                op.token,
                CloseReceipt {
                    closed: true,
                    excl_cleared: true,
                    error: None,
                },
                None,
            );
        }
        let state = shared
            .request("t:COM0", SessionRequest::GetState, WAIT)
            .unwrap();
        assert!(is_ok(&state));
        assert_eq!(m.serial.open_attempts(REAL), 0, "{phase} 不可開埠");
        assert!(op.parked.load(Ordering::SeqCst));
        let mut inner = lock(&shared.inner);
        inner.inflight.clear();
        inner.custody.custody.clear();
    }
}

#[test]
fn alias_plan_preserves_by_id_priority_and_records_selector_conflict() {
    let yaml = format!("{SHELL_PROFILE}  - {{com: COM1, profile: t, act_no: 2, alias: other, device_by_id: /s/by-id/B}}\n");
    let m = ManagerRig::with(&yaml, LoadedState::default(), None);
    let inner = lock(&m.mgr.shared.inner);
    let profile = inner.sessions["t:COM0"].profile.clone();
    let now = "2026-01-01T00:00:00Z";
    let by_row = pydict! { "device_by_id" => BY, "assigned_at" => now };
    let registry = AliasRegistry::load([("bench".into(), by_row.clone())].into_iter().collect());
    let (active, changed) = alias_set_plan(
        &inner,
        registry,
        AliasSetInput {
            sid: "t:COM0",
            by_id: BY,
            source: "detected",
            profile: &profile,
            requested_alias: "bench",
            now_iso: now,
        },
    );
    assert_eq!(active, "bench");
    assert!(
        changed.is_empty(),
        "同板 by-id 指派不能降級為 session alias"
    );
    let registry = AliasRegistry::load(
        [("COM1".into(), alias_row("elsewhere:COM9", "COM1", now))]
            .into_iter()
            .collect(),
    );
    let (active, changed) = alias_set_plan(
        &inner,
        registry,
        AliasSetInput {
            sid: "t:COM0",
            by_id: BY,
            source: "detected",
            profile: &profile,
            requested_alias: "COM1",
            now_iso: now,
        },
    );
    assert_ne!(active, "COM1");
    let row = changed
        .iter()
        .find(|(name, _)| name == "COM1")
        .expect("衝突必須落盤");
    assert_eq!(
        row.1.get("conflicting_session_ids"),
        Some(&PyValue::List(vec![PyValue::from("t:COM0")]))
    );
    assert_eq!(
        row.1.get("session_id").and_then(PyValue::as_str),
        Some("elsewhere:COM9")
    );
}

#[test]
fn retirement_persists_before_worker_start_and_preserves_failed_handoff_custody() {
    for mode in ["success", "park", "cancel", "waiter", "no-handle"] {
        let m = rig();
        publish_device(&m);
        let (mut exec, mailbox) = executor(&m);
        let shared = m.mgr.shared.clone();
        shared.commit_sync(|model| {
            for (sid, by) in [("t:COM0", BY), ("spare:COM9", "offline-spare")] {
                model.apply(StateDelta::Released {
                    sid: sid.into(),
                    row: ReleasedRow {
                        by_id: PyValue::from(by),
                        released_by: PyValue::from("agent"),
                        released_at: PyValue::Null,
                        reason: PyValue::Null,
                    },
                });
            }
        }).unwrap();
        let before = m.load_state_now().released;
        assert!(before.contains_key("t:COM0"));
        assert!(before.contains_key("spare:COM9"));
        let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, true, None);
        if mode == "waiter" {
            op.reattach_waiting.store(true, Ordering::SeqCst);
        }
        let (go, started) = crossbeam_channel::bounded(1);
        let opened = mode != "no-handle";
        let parts = opened.then(|| pre(&m).parts);
        {
            let mut inner = lock(&shared.inner);
            inner
                .sessions
                .get_mut("t:COM0")
                .unwrap()
                .released_placeholder = true;
            if let Some(parts) = parts {
                inner
                    .custody
                    .register_with_token(
                        BY,
                        op.token,
                        REAL,
                        CustodyOwner::Session {
                            actor: exec.actor_id,
                        },
                        CustodyTaker::OpenJob {
                            actor: exec.actor_id,
                        },
                    )
                    .unwrap();
                inner.custody.custody.get_mut(BY).unwrap().phase =
                    CustodyPhase::Held { parts: Some(parts) };
            }
            inner.prepared.insert(
                op.token,
                PreparedHandoff {
                    op: op.clone(),
                    worker: PreparedAttachWorker { go },
                    watch_path: Some(REAL.into()),
                    device_cancelled: false,
                },
            );
        }
        if mode == "success" {
            let started = started.clone();
            m.fs.before_next_atomic_write(Box::new(move || {
                assert!(matches!(started.try_recv(), Err(crossbeam_channel::TryRecvError::Empty)),
                    "落盤前不可放行 worker");
            }));
        }
        if mode != "success" {
            m.fs.fail_next_atomic_write(PalError::plain(PalErrorKind::Io, "退休落盤拒絕"));
        }
        if mode == "cancel" {
            let cancelled = op.cancelled.clone();
            m.fs.before_next_atomic_write(Box::new(move || {
                cancelled.store(true, Ordering::SeqCst);
            }));
        }
        let mut feedback = VecDeque::new();
        exec.retire_placeholder(
            op.token,
            if opened {
                crate::session_core::RetireKind::Opened
            } else {
                crate::session_core::RetireKind::OsError
            },
            REAL,
            &mailbox.control_sender(),
            &mut feedback,
        );
        let ControlEvent::RetireResult { token, outcome } = feedback.pop_front().unwrap() else {
            panic!("退休回條")
        };
        assert_eq!(token, op.token);
        match outcome {
            crate::mailbox::RetireOutcome::Retired if mode == "success" => {}
            crate::mailbox::RetireOutcome::PersistFailed(error) if mode != "success" => {
                assert_eq!(error.message, "退休落盤拒絕")
            }
            _ => panic!("退休結果與落盤結果不一致"),
        }
        assert!(feedback.is_empty());
        assert!(
            !lock(&shared.inner).sessions.contains_key("t:COM0"),
            "落盤失敗也不回滾退休"
        );
        assert_eq!(
            lock(&shared.inner).pending_com.get(BY).map(String::as_str),
            Some("COM0")
        );
        assert!(!shared.model_snapshot().released.contains_key("t:COM0"));
        let mut expected = before;
        if mode == "success" {
            expected.shift_remove("t:COM0");
        }
        assert_eq!(m.load_state_now().released, expected,
            "成功只刪退休列；失敗則磁碟維持原表");
        if matches!(mode, "success" | "waiter") {
            started
                .recv_timeout(WAIT)
                .expect("有等待者或落盤成功才放行 worker");
            let mut inner = lock(&shared.inner);
            assert!(inner.inflight.contains_key(BY));
            assert_eq!(
                inner.custody.custody[BY].owner,
                CustodyOwner::Worker(format!("placeholder-handoff:{}", op.token))
            );
            let CustodyPhase::Held { parts: Some(parts) } = std::mem::replace(
                &mut inner.custody.custody.get_mut(BY).unwrap().phase,
                CustodyPhase::Held { parts: None },
            ) else {
                panic!("交接前 handle 必須留在帳本")
            };
            drop(inner);
            assert!(parts.close().closed);
        } else {
            assert!(
                matches!(
                    started.recv_timeout(WAIT),
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected)
                ),
                "失敗且無等待者不可啟動 worker"
            );
            if mode == "park" {
                assert!(op.parked.load(Ordering::SeqCst));
                assert_eq!(op.custody_token(), Some(op.token));
                let mut inner = lock(&shared.inner);
                assert_eq!(inner.custody.custody[BY].owner, CustodyOwner::Parked);
                let CustodyPhase::Held { parts: Some(parts) } = std::mem::replace(
                    &mut inner.custody.custody.get_mut(BY).unwrap().phase,
                    CustodyPhase::Held { parts: None },
                ) else {
                    panic!("parked 必須保存 handle")
                };
                drop(inner);
                assert!(parts.close().closed);
            } else {
                assert!(!lock(&shared.inner).inflight.contains_key(BY));
                if opened {
                    close_done(&m, 1);
                }
            }
        }
        assert!(m.device(REAL).take_tx().is_empty());
        let mut inner = lock(&shared.inner);
        inner.inflight.clear();
        inner.custody.custody.clear();
    }
}

#[test]
fn closer_creation_failure_retains_handle_and_reports_unknown_terminal() {
    let m = rig();
    let shared = &m.mgr.shared;
    let (ctx, _) = context(&m);
    let token = register_open(&m, &ctx);
    let parts = pre(&m).parts;
    let (tx, events) = crate::mailbox::control_channel(4);
    shared.reject_custody_closer.store(true, Ordering::SeqCst);
    shared.spawn_custody_closer(BY.into(), token, parts, Some(tx));
    assert_eq!(m.device(REAL).close_count(), 0, "建立失敗不可假稱關閉");
    assert!(m.device(REAL).is_open());
    assert_eq!(
        lock(&shared.failed_closes).len(),
        1,
        "保留所有權以免 handle 掉落"
    );
    assert!(shared.unconfirmed_closes.contains(BY));
    let inner = lock(&shared.inner);
    let TerminalHandle::Failed { error } = &inner.custody.terminals[&token].handle else {
        panic!("未知終態必須阻擋")
    };
    assert!(error.contains("測試拒絕建立關閉工作者"));
    drop(inner);
    assert!(
        matches!(events.recv_timeout(WAIT).unwrap(), ControlEvent::CustodyTerminal { token: got, .. } if got == token)
    );
    assert_eq!(
        m.warnings()
            .iter()
            .filter(|w| w.contains("測試拒絕建立關閉工作者"))
            .count(),
        1
    );
    let parts = lock(&shared.failed_closes).pop().unwrap();
    assert!(parts.close().closed);
}

#[test]
fn custody_cancel_between_take_and_adopt_closes_without_starting_bridge() {
    for cause in ["cancel", "missing", "close-fails"] {
        let m = rig();
        publish_device(&m);
        let (ctx, mailbox) = context(&m);
        let token = register_open(&m, &ctx);
        if cause == "close-fails" {
            m.device(REAL)
                .fail_close(PalError::plain(PalErrorKind::Io, "提交取消關閉失敗"));
        }
        let weak = Arc::downgrade(&ctx.shared);
        *lock(&ctx.shared.open_before_commit) = Some(Box::new(move || {
            let shared = weak.upgrade().unwrap();
            let mut inner = lock(&shared.inner);
            assert!(matches!(
                inner.custody.custody[BY].phase,
                CustodyPhase::Taken { .. }
            ));
            if cause == "missing" {
                inner.custody.custody.remove(BY);
            } else {
                inner.custody.custody.get_mut(BY).unwrap().cancel =
                    Some(crate::custody::CustodyCancel::Release);
            }
        }));
        let result = ctx.open_bridge_with(
            DevicePath(REAL.into()),
            serial_cfg(),
            false,
            None,
            None,
            &mailbox.control_sender(),
            None,
            Some(token),
        );
        match result {
            Err(OpenFailure::Cancelled) if cause != "close-fails" => {}
            Err(OpenFailure::CloseUnconfirmed(error)) if cause == "close-fails" => {
                assert!(matches!(*error, OpenFailure::Cancelled))
            }
            _ => panic!("adopt 前取消必須關閉，不得啟動 bridge"),
        }
        assert_eq!(m.device(REAL).close_count(), 1);
        assert_eq!(m.serial.open_attempts(REAL), 1);
        assert!(m.device(REAL).take_tx().is_empty());
        assert_eq!(
            ctx.shared.unconfirmed_closes.contains(BY),
            cause == "close-fails"
        );
        assert!(matches!(
            lock(&ctx.shared.inner).custody.terminals[&token].handle,
            TerminalHandle::Closed | TerminalHandle::Failed { .. }
        ));
    }
}

#[test]
fn adopt_claims_real_worker_and_drain_returns_matching_receipt() {
    let m = rig_with_serial_console("/fake/console");
    let (mut exec, _) = executor(&m);
    let epoch = 83;
    let rx = RxShared::new(RX_WINDOW_MAX_CHARS, 0);
    lock(&exec.opened_rx).insert(epoch, rx.clone());
    let token = {
        let mut inner = lock(&exec.shared.inner);
        let token = inner
            .custody
            .register(
                BY,
                REAL,
                CustodyOwner::Session {
                    actor: exec.actor_id,
                },
                CustodyTaker::OpenJob {
                    actor: exec.actor_id,
                },
            )
            .unwrap();
        inner
            .custody
            .adopt_bridged(
                token,
                epoch,
                IoWorker::dummy(epoch, exec.shared.wal.clone(), exec.fence.clone()),
            )
            .unwrap();
        token
    };
    let (tx, events) = crate::mailbox::control_channel(8);
    exec.execute(
        Effect::AdoptBridge {
            epoch,
            real_path: REAL.into(),
            worker: IoWorker::dummy(epoch, exec.shared.wal.clone(), exec.fence.clone()),
        },
        &tx,
        &tx,
    );
    assert!(Arc::ptr_eq(&exec.rx, &rx));
    assert!(Arc::ptr_eq(&lock(&exec.io.current_rx), &rx));
    assert!(lock(&exec.workers).contains_key(&epoch));
    assert!(!lock(&exec.shared.inner).custody.custody.contains_key(BY));
    assert!(
        !lock(&exec.shared.inner)
            .custody
            .terminals
            .contains_key(&token),
        "接手不是關閉回條"
    );
    assert!(m
        .warnings()
        .iter()
        .any(|w| w.contains("沒有可用的 ConsoleHub") && w.contains("/fake/console")));
    exec.execute(
        Effect::BeginDrain {
            stop_id: crate::drain::StopId(17),
            epoch,
        },
        &tx,
        &tx,
    );
    assert!(!lock(&exec.workers).contains_key(&epoch));
    let ControlEvent::WorkerStopped(receipt) = events.recv_timeout(WAIT).unwrap() else {
        panic!("排空回條")
    };
    assert_eq!(receipt.epoch, epoch);
    assert_eq!(receipt.stop_id, crate::drain::StopId(17));
}

#[test]
fn finish_worker_settles_taken_close_and_abandoned_external_open() {
    for taken in [false, true] {
        let m = rig();
        let shared = &m.mgr.shared;
        let (ctx, _) = context(&m);
        let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
        {
            let mut inner = lock(&shared.inner);
            let token = inner
                .custody
                .register(
                    BY,
                    REAL,
                    CustodyOwner::Session {
                        actor: ctx.actor_id,
                    },
                    CustodyTaker::Worker("external".into()),
                )
                .unwrap();
            op.set_custody_token(token);
            if taken {
                inner.custody.custody.get_mut(BY).unwrap().phase = CustodyPhase::Taken {
                    taker: CustodyTaker::Worker("external".into()),
                };
                op.handle_closed.store(true, Ordering::SeqCst);
            }
            inner.inflight.insert(BY.into(), op.clone());
        }
        assert!(!shared.finish_worker_op(BY, &op, None));
        let inner = lock(&shared.inner);
        assert!(!inner.inflight.contains_key(BY));
        assert!(!inner.custody.custody.contains_key(BY));
        assert!(matches!(
            (
                &inner.custody.terminals[&op.custody_token().unwrap()].handle,
                taken
            ),
            (TerminalHandle::Closed, true) | (TerminalHandle::NoHandle, false)
        ));
        assert_eq!(m.serial.open_attempts(REAL), 0);
    }
}

#[test]
fn rematerialize_updates_secondary_indexes_and_keeps_committed_model_on_disk_failure() {
    for race in [
        "normal",
        "changed-device",
        "removed",
        "write-fails",
        "collision",
    ] {
        let yaml = format!("{SHELL_PROFILE}  - {{com: COM1, profile: t, act_no: 2, alias: replacement+1, device_by_id: other-board}}\n");
        let m = ManagerRig::with(&yaml, LoadedState::default(), None);
        let shared = &m.mgr.shared;
        let mut tpl = lock(&shared.inner).sessions["t:COM0"]
            .profile
            .template
            .clone();
        tpl.profile_name = "replacement".into();
        shared.model_apply(StateDelta::AliasSet {
            alias: "t+1".into(),
            row: Some(alias_row("t:COM0", "t+1", "now")),
        });
        {
            let mut inner = lock(&shared.inner);
            inner.probe_paths.insert("t:COM0".into(), REAL.into());
            inner.interactive.insert("lease-A".into(), "t:COM0".into());
            inner.interactive.insert("lease-B".into(), "t:COM1".into());
            if race == "collision" {
                let mut other = inner.sessions.shift_remove("t:COM1").unwrap();
                other.sid = "replacement:COM0".into();
                inner.sessions.insert(other.sid.clone(), other);
            }
        }
        if race == "write-fails" {
            m.fs.fail_next_atomic_write(PalError::plain(PalErrorKind::Io, "改名落盤拒絕"));
        }
        if matches!(race, "changed-device" | "removed") {
            let weak = Arc::downgrade(shared);
            *lock(&shared.rematerialize_after_set_profile_hook) = Some((
                "t:COM0".into(),
                Box::new(move || {
                    let shared = weak.upgrade().unwrap();
                    if race == "removed" {
                        let old = lock(&shared.inner).sessions.shift_remove("t:COM0");
                        drop(old);
                    } else {
                        lock(&shared.inner)
                            .sessions
                            .get_mut("t:COM0")
                            .unwrap()
                            .profile
                            .device_by_id = "raced-board".into();
                    }
                }),
            ));
        }
        let result = shared.rematerialize("t:COM0", &tpl, "pin", shared.catalog().generation, None);
        if race == "collision" {
            assert_eq!(result, None);
            assert!(lock(&shared.inner).sessions.contains_key("t:COM0"));
            assert_eq!(
                lock(&shared.inner)
                    .probe_paths
                    .get("t:COM0")
                    .map(String::as_str),
                Some(REAL)
            );
            continue;
        }
        assert_eq!(result.as_deref(), Some("replacement:COM0"));
        let inner = lock(&shared.inner);
        assert!(!inner.probe_paths.contains_key("t:COM0"));
        assert_eq!(
            inner
                .probe_paths
                .get("replacement:COM0")
                .map(String::as_str),
            Some(REAL)
        );
        assert_eq!(inner.interactive["lease-A"], "replacement:COM0");
        assert_eq!(inner.interactive["lease-B"], "t:COM1");
        if race != "removed" {
            let entry = &inner.sessions["replacement:COM0"];
            assert_ne!(
                entry.profile.alias, "replacement+1",
                "不得搶走其他 session 的 alias"
            );
            assert_eq!(entry.profile.device_by_id, BY);
            assert_eq!(*lock(&entry.io.sid), "replacement:COM0");
        }
        drop(inner);
        assert!(
            !shared.model_snapshot().aliases.contains_key("t+1"),
            "舊 automatic alias 必須移除"
        );
        if race == "write-fails" {
            assert!(m.warnings().iter().any(|w| w.contains("改名落盤拒絕")));
            assert!(
                m.load_state_now().aliases.contains_key("t+1"),
                "磁碟保留失敗前版本"
            );
        }
        if race == "removed" {
            assert!(m.warnings().iter().any(|w| w.contains("保管身分改名失敗")));
        }
    }
}

#[test]
fn alias_plan_falls_back_when_requested_alias_is_already_active_elsewhere() {
    let yaml = format!("{SHELL_PROFILE}  - {{com: COM1, profile: t, act_no: 2, alias: bench, device_by_id: other-board}}\n");
    let m = ManagerRig::with(&yaml, LoadedState::default(), None);
    let inner = lock(&m.mgr.shared.inner);
    let registry = AliasRegistry::load(
        [(
            "bench".into(),
            pydict! { "device_by_id" => BY, "assigned_at" => "now" },
        )]
        .into_iter()
        .collect(),
    );
    let (active, changes) = alias_set_plan(
        &inner,
        registry,
        AliasSetInput {
            sid: "t:COM0",
            by_id: BY,
            source: "detected",
            profile: &inner.sessions["t:COM0"].profile,
            requested_alias: "bench",
            now_iso: "later",
        },
    );
    assert_ne!(active, "bench");
    assert_eq!(active, "t+1");
    assert!(
        !changes.iter().any(|(name, _)| name == "bench"),
        "同板的 by-id 指派必須完整保留"
    );
    assert!(changes.iter().any(|(name, row)| name == &active
        && row.get("session_id").and_then(PyValue::as_str) == Some("t:COM0")));
}

#[test]
fn weak_reaper_without_manager_drains_real_workers_and_emits_receipts() {
    use crate::custody::{ActorExitedJob, ReaperCallback, ReaperCmd, ReclaimWorker};
    let m = rig();
    let callback = WeakSharedReaper(std::sync::Weak::new());
    let (ctx, _) = context(&m);
    let (tx, events) = crate::mailbox::control_channel(8);
    for direct in [false, true] {
        let epoch = if direct { 92 } else { 91 };
        let worker = IoWorker::dummy(epoch, ctx.shared.wal.clone(), ctx.fence.clone());
        let pending = callback.handle_cmd(
            if direct {
                ReaperCmd::Reclaim {
                    actor: ctx.actor_id,
                    token: epoch,
                    epoch,
                    worker: Box::new(ReclaimWorker::Real(worker)),
                }
            } else {
                ReaperCmd::RunJob {
                    job: Box::new(ActorExitedJob::DrainBridge {
                        token: epoch,
                        by_id: BY.into(),
                        epoch,
                        stop_id: crate::drain::StopId(19),
                        worker: Some(ReclaimWorker::Real(worker)),
                    }),
                }
            },
            &tx,
        );
        assert_eq!(pending, usize::from(direct));
        let ControlEvent::WorkerStopped(receipt) = events.recv_timeout(WAIT).unwrap() else {
            panic!("弱回收者必須完成排空")
        };
        assert_eq!(receipt.epoch, epoch);
        assert_eq!(
            receipt.stop_id,
            crate::drain::StopId(if direct { 0 } else { 19 })
        );
    }
    assert!(m.device(REAL).take_tx().is_empty());
}

#[test]
fn executor_console_effects_deliver_payloads_and_report_disconnected_hub() {
    use crate::human_console::hub::{HubCmd, HubCritical, HubHandle, HubStatus, SerialOpen};
    use crate::human_console::out_ring::OutItem;
    use sw_pal::console_pty::ConsoleTransportFactory;
    for disconnected in [false, true] {
        let m = rig_with_serial_console("/fake/console");
        let (mut exec, _) = executor(&m);
        let factory = sw_pal::fakes::console::FakeConsoleFactory::new(sw_pal::ConsoleKind::Pty);
        let mux = factory.new_mux().unwrap();
        let (rx, _rx_receiver) = crossbeam_channel::bounded(8);
        let status = Arc::new(HubStatus::new());
        let (cmd, received) = crate::human_console::hub::HubCmdSender::observed(8, status.clone());
        let critical = Arc::new(Mutex::new(HubCritical::default()));
        // hub 執行緒結束時卸除送端；`disconnected` 模擬 hub 已結束。
        let (closed_tx, closed) = crossbeam_channel::bounded(0);
        let _closed_tx = (!disconnected).then_some(closed_tx);
        exec.hub = Some(Arc::new(HubHandle {
            cmd,
            rx,
            critical: critical.clone(),
            waker: mux.waker(),
            status: status.clone(),
            input_epoch: Arc::new(AtomicU64::new(0)),
            join: Mutex::new(None),
            closed,
        }));
        let (tx, events) = crate::mailbox::control_channel(8);
        let received = if disconnected {
            drop(received);
            None
        } else {
            Some(received)
        };
        for token in [91, 17] {
            exec.execute(Effect::ConsoleInputBarrier { token }, &tx, &tx);
        }
        assert_eq!(lock(&critical).input_barrier, Some(91));
        exec.execute(
            Effect::AdoptBridge {
                epoch: 5,
                real_path: REAL.into(),
                worker: IoWorker::dummy(5, exec.shared.wal.clone(), exec.fence.clone()),
            },
            &tx,
            &tx,
        );
        if let Some(received) = &received {
            assert!(
                matches!(lock(&critical).open_serial.take(), Some(SerialOpen { port, close_generation: 0, serial_generation: 0, .. }) if port == "/fake/console")
            );
            assert!(received.try_recv().is_err(), "開啟要求不得占用控制佇列");
            assert_eq!(status.open_com0com_enqueued.load(Ordering::Acquire), 1);
            exec.execute(
                Effect::ConsoleOut {
                    client_id: "client-A".into(),
                    item: OutItem::Control(b"reply".to_vec()),
                },
                &tx,
                &tx,
            );
            assert!(
                matches!(received.recv_timeout(WAIT).unwrap(), HubCmd::Out { client_id, item: OutItem::Control(bytes) } if client_id == "client-A" && bytes == b"reply")
            );
        }
        exec.execute(
            Effect::ConsoleClose {
                client_id: "client-A".into(),
            },
            &tx,
            &tx,
        );
        assert!(lock(&critical).close.contains(&"client-A".to_string()));
        exec.execute(
            Effect::ConsoleCloseAllExcept {
                keep: vec!["client-B".into()],
            },
            &tx,
            &tx,
        );
        assert_eq!(
            lock(&critical).close_all_keep,
            Some(vec!["client-B".into()])
        );
        exec.execute(Effect::ConsoleCloseAll, &tx, &tx);
        assert!(lock(&critical).close_all);
        assert!(lock(&critical).close_all_keep.is_none());
        exec.execute(
            Effect::BeginDrain {
                stop_id: crate::drain::StopId(20),
                epoch: 5,
            },
            &tx,
            &tx,
        );
        if let Some(received) = &received {
            assert!(received.try_recv().is_err(), "listener 跟著 session 保留，bridge 排空不得送出停止命令");
        } else {
            assert_eq!(status.open_com0com_enqueued.load(Ordering::Acquire), 0);
            assert!(lock(&critical).open_serial.is_none());
            assert!(m
                .warnings()
                .iter()
                .any(|w| w.contains("serial console 開啟命令送不進 hub")));
        }
        assert!(
            matches!(events.recv_timeout(WAIT).unwrap(), ControlEvent::WorkerStopped(receipt) if receipt.stop_id == crate::drain::StopId(20) && receipt.epoch == 5)
        );
    }
}

#[test]
fn human_pump_capacity_refusal_is_reported_without_losing_first_submission() {
    let m = rig();
    let (mut exec, _) = executor(&m);
    let (entered, arrival) = crossbeam_channel::bounded(1);
    let (resume, released) = crossbeam_channel::bounded(1);
    struct Resume(crossbeam_channel::Sender<()>);
    impl Drop for Resume {
        fn drop(&mut self) {
            let _ = self.0.try_send(());
        }
    }
    exec.rx
        .set_human_pump_before_take_hook_for_test(Some(Arc::new(move || {
            entered.send(()).unwrap();
            released.recv_timeout(WAIT).expect("等待 pump 放行逾時");
        })));
    let _resume = Resume(resume.clone());
    let (tx, events) = crate::mailbox::control_channel(8);
    lock(&exec.workers).insert(
        7,
        IoWorker::dummy(7, exec.shared.wal.clone(), exec.fence.clone()),
    );
    let make_permit = |id| TxPermit {
        op_id: OpId(id),
        epoch: 7,
        owner_gen: 0,
        fsm_gen: 0,
        class: TxClass::HumanRaw,
        source: "human".into(),
        cmd_id: None,
        log: true,
        secret_tx: None,
        input_epoch: None,
        replay_hold: None,
        probe_id: None,
    };
    let first = HumanTxTag::new_for_test(1, "human", 1, 0, TxClass::HumanRaw, 1);
    let second = HumanTxTag::new_for_test(2, "human", 1, 0, TxClass::HumanRaw, 1);
    exec.prepared_human_guards
        .push_back(exec.rx.begin_human_submit());
    exec.human_tx(first.clone(), make_permit(101), b"a".to_vec(), &tx);
    arrival.recv_timeout(WAIT).expect("pump 尚未到達取件閘門");
    exec.prepared_human_guards
        .push_back(exec.rx.begin_human_submit());
    exec.human_tx(second.clone(), make_permit(102), b"b".to_vec(), &tx);
    let ControlEvent::HumanTxCompleted { tag, report } = events.recv_timeout(WAIT).unwrap() else {
        panic!("滿載拒收回條")
    };
    assert_eq!(tag, second);
    assert_eq!(report.op_id, OpId(102));
    assert_eq!(report.result.outcome, TxOutcome::NotSubmitted);
    assert!(report.wal.is_none());
    assert!(m
        .warnings()
        .iter()
        .any(|w| w.contains("human TX pump 已滿")));
    resume.send(()).unwrap();
    let ControlEvent::HumanTxCompleted { tag, report } = events.recv_timeout(WAIT).unwrap() else {
        panic!("第一筆工作仍須結算")
    };
    assert_eq!(tag, first);
    assert_eq!(report.op_id, OpId(101));
    assert_eq!(report.epoch, 7);
    assert!(m.device(REAL).take_tx().is_empty());
    exec.pumps.remove(&7).unwrap().stop();
    let worker = lock(&exec.workers).remove(&7).unwrap();
    worker.finish_async(crate::drain::StopId(21), tx);
    assert!(
        matches!(events.recv_timeout(WAIT).unwrap(), ControlEvent::WorkerStopped(receipt) if receipt.stop_id == crate::drain::StopId(21))
    );
}

#[test]
fn release_pending_worker_claim_keeps_token_deadline_and_cancellation() {
    for ledger in [false, true] {
        let m = rig();
        let shared = &m.mgr.shared;
        let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
        let mut inner = lock(&shared.inner);
        let token = ledger.then(|| {
            let actor = inner.actor_id("t:COM0").unwrap();
            inner
                .custody
                .register(
                    BY,
                    REAL,
                    CustodyOwner::Session { actor },
                    CustodyTaker::Worker("pending".into()),
                )
                .unwrap()
        });
        if let Some(token) = token {
            op.set_custody_token(token);
        }
        inner.inflight.insert(BY.into(), op.clone());
        let first = Instant::now() + WAIT;
        let mut claimed = None;
        for candidate in [first, first + WAIT] {
            let (claims, parts) =
                Shared::claim_by_id_for_release_locked(&mut inner, "t:COM0", BY, candidate);
            assert!(parts.is_none());
            assert_eq!(claims.len(), 1);
            assert_eq!(claims[0].outcome, CustodyClaimOutcome::Cancelled);
            assert_eq!(claims[0].deadline, first);
            assert_eq!(*claimed.get_or_insert(claims[0].token), claims[0].token);
            assert!(op.cancelled.load(Ordering::SeqCst));
            assert_eq!(lock(&op.release_watch).as_ref().unwrap().sids, ["t:COM0"]);
            if ledger {
                let record = &inner.custody.custody[BY];
                assert_eq!(record.cancel, Some(crate::custody::CustodyCancel::Release));
                assert_eq!(record.release_deadline, Some(first));
            }
        }
        inner.inflight.clear();
        inner.custody.custody.clear();
        assert_eq!(m.serial.open_attempts(REAL), 0);
    }
}

#[test]
fn release_owned_custody_tracks_opening_and_failed_close_without_reopening() {
    for failed in [false, true] {
        let m = rig();
        let mut inner = lock(&m.mgr.shared.inner);
        let actor = inner.actor_id("t:COM0").unwrap();
        let token = inner
            .custody
            .register(
                BY,
                REAL,
                CustodyOwner::Session { actor },
                CustodyTaker::OpenJob { actor },
            )
            .unwrap();
        if failed {
            inner.custody.custody.get_mut(BY).unwrap().phase = CustodyPhase::CloseFailed {
                error: "關閉未確認".into(),
            };
        }
        let first = Instant::now() + WAIT;
        for candidate in [first, first + WAIT] {
            let (claims, parts) =
                Shared::claim_by_id_for_release_locked(&mut inner, "t:COM0", BY, candidate);
            assert!(parts.is_none());
            assert_eq!(claims.len(), 1);
            assert_eq!(claims[0].token, token);
            assert_eq!(claims[0].deadline, first);
            assert_eq!(
                claims[0].outcome,
                if failed {
                    CustodyClaimOutcome::Failed
                } else {
                    CustodyClaimOutcome::Cancelled
                }
            );
            if !failed {
                assert_eq!(
                    inner.custody.custody[BY].cancel,
                    Some(crate::custody::CustodyCancel::Release)
                );
            }
        }
        inner.custody.custody.clear();
        assert_eq!(m.serial.open_attempts(REAL), 0);
    }
}

#[test]
fn reattach_preconditions_preserve_binding_and_never_probe() {
    for gate in [
        "cancelled",
        "placeholder",
        "missing",
        "released",
        "detected",
        "pin",
        "pin-change",
    ] {
        let yaml = SHELL_PROFILE.replace(
            "targets:",
            "  replacement:\n    platform: passthrough\ntargets:",
        );
        let m = ManagerRig::with(&yaml, LoadedState::default(), None);
        m.add_device_at(BY, REAL);
        let shared = &m.mgr.shared;
        let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
        let mut sid = "t:COM0";
        match gate {
            "cancelled" => op.cancel(),
            "placeholder" => {
                lock(&shared.inner)
                    .sessions
                    .get_mut(sid)
                    .unwrap()
                    .released_placeholder = true
            }
            "missing" => sid = "missing",
            "released" => shared.model_apply(StateDelta::Released {
                sid: sid.into(),
                row: ReleasedRow {
                    by_id: BY.into(),
                    released_by: "測試".into(),
                    released_at: PyValue::Null,
                    reason: PyValue::Null,
                },
            }),
            "pin" | "pin-change" => {
                lock(&shared.inner)
                    .sessions
                    .get_mut(sid)
                    .unwrap()
                    .profile_source = "fallback".into();
                let name = if gate == "pin-change" {
                    "replacement"
                } else {
                    "t"
                };
                shared.model_apply(StateDelta::Pin {
                    device_key: BY.into(),
                    profile: Some(name.into()),
                });
            }
            "detected" => {
                lock(&shared.inner)
                    .sessions
                    .get_mut(sid)
                    .unwrap()
                    .profile_source = "detected".into()
            }
            _ => unreachable!(),
        }
        shared.reattach_existing(sid, BY, &op);
        assert_eq!(m.serial.open_attempts(REAL), 0, "{gate} 不可另開 PROBE");
        assert!(m.device(REAL).take_tx().is_empty());
        let inner = lock(&shared.inner);
        assert!(inner.custody.custody.is_empty());
        if gate == "pin-change" {
            assert!(inner.sessions.contains_key("replacement:COM0"));
            assert!(!inner.sessions.contains_key("t:COM0"));
        } else {
            assert_eq!(inner.sessions["t:COM0"].profile.device_by_id, BY);
        }
    }
}

#[test]
fn bootstrap_restores_automatic_suffix_and_avoids_live_alias_collision() {
    for collision in [false, true] {
        let mut loaded = LoadedState::default();
        loaded.released.insert(
            "t:COM8".into(),
            ReleasedRow {
                by_id: "released-board".into(),
                released_by: "測試".into(),
                released_at: PyValue::Null,
                reason: PyValue::Null,
            },
        );
        loaded
            .aliases
            .insert("t+12".into(), alias_row("t:COM8", "t+12", "now"));
        let yaml = if collision {
            format!("{SHELL_PROFILE}  - {{com: COM1, profile: t, act_no: 2, alias: t+12, device_by_id: other-board}}\n")
        } else {
            SHELL_PROFILE.into()
        };
        let m = ManagerRig::with(&yaml, loaded, None);
        let inner = lock(&m.mgr.shared.inner);
        let profile = &inner.sessions["t:COM8"].profile;
        assert_eq!(pyint_i128(&profile.act_no), if collision { 9 } else { 12 });
        assert_eq!(profile.alias, if collision { "t+9" } else { "t+12" });
        assert_eq!(profile.device_by_id, "released-board");
        drop(inner);
        assert_eq!(m.state_of("COM8").as_deref(), Some("RELEASED"));
        let saved = m.load_state_now();
        assert!(saved.released.contains_key("t:COM8"));
        if collision {
            assert_eq!(
                saved.aliases["t+12"].get("session_id"),
                Some(&PyValue::from("t:COM1"))
            );
        }
    }
}

#[test]
fn bind_rejects_direct_and_scanned_alias_conflicts_without_persisting() {
    let yaml = format!("{SHELL_PROFILE}  - {{com: COM1, profile: t, act_no: 2, alias: t+2, device_by_id: other-board}}\n");
    let m = ManagerRig::with(&yaml, LoadedState::default(), None);
    lock(&m.mgr.shared.inner).devices.insert(
        "other-board".into(),
        DeviceInfo {
            by_id: "other-board".into(),
            real_path: "/fake/other".into(),
            aliases: vec!["other-alias".into()],
            usb: None,
        },
    );
    let before = m.load_state_now();
    for requested in ["other-board", "other-alias"] {
        let result = m.mgr.bind_with("COM0", requested, &mut None).unwrap();
        assert_eq!(
            result,
            pydict! { "ok" => false, "error_code" => "DEVICE_ALREADY_BOUND", "device_by_id" => requested, "session_id" => "t:COM1" }
        );
        assert_eq!(m.load_state_now(), before);
        assert_eq!(
            lock(&m.mgr.shared.inner).sessions["t:COM0"]
                .profile
                .device_by_id,
            BY
        );
    }
}

#[test]
fn fallback_reattach_cancelled_before_registration_never_opens_or_probes() {
    let m = rig();
    publish_device(&m);
    let shared = &m.mgr.shared;
    lock(&shared.inner)
        .sessions
        .get_mut("t:COM0")
        .unwrap()
        .profile_source = "fallback".into();
    let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
    let cancel = op.clone();
    m.mgr
        .set_external_attach_pre_register_hook_for_test(BY, Box::new(move || cancel.cancel()));
    shared.reattach_existing("t:COM0", BY, &op);
    assert!(op.cancelled.load(Ordering::SeqCst));
    assert_eq!(op.custody_token(), None);
    assert_eq!(m.serial.open_attempts(REAL), 0);
    assert!(m.device(REAL).take_tx().is_empty());
    assert!(lock(&shared.inner).custody.custody.is_empty());
    let state = shared.session_public("t:COM0").unwrap();
    assert_eq!(str_of(&state, "state").as_deref(), Some("DETACHED"));
}

#[test]
fn fallback_reattach_cancelled_during_open_closes_without_probe_or_reopen() {
    let m = rig();
    publish_device(&m);
    let shared = &m.mgr.shared;
    lock(&shared.inner)
        .sessions
        .get_mut("t:COM0")
        .unwrap()
        .profile_source = "fallback".into();
    let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
    m.serial.block_open(REAL);
    std::thread::scope(|scope| {
        struct Release<'a>(&'a support::RigSerial);
        impl Drop for Release<'_> {
            fn drop(&mut self) {
                self.0.release_open(REAL);
            }
        }
        let _release = Release(&m.serial);
        let worker_op = op.clone();
        let worker = scope.spawn(move || shared.reattach_existing("t:COM0", BY, &worker_op));
        m.serial.wait_open_attempts(REAL, 1, WAIT);
        op.cancel();
        m.serial.release_open(REAL);
        worker.join().unwrap();
    });
    let token = op.custody_token().expect("開埠前已登記保管 token");
    assert!(matches!(
        lock(&shared.inner).custody.terminals[&token].handle,
        TerminalHandle::Closed
    ));
    assert_eq!(m.serial.open_attempts(REAL), 1);
    assert_eq!(m.device(REAL).close_count(), 1);
    assert!(!m.device(REAL).is_open());
    assert!(m.device(REAL).take_tx().is_empty());
    assert!(!shared.unconfirmed_closes.contains(BY));
}

#[test]
fn release_empty_held_and_already_claimed_parked_ops_settle_only_owned_tokens() {
    for mode in [
        "owned-empty",
        "parked-empty",
        "parked-closing",
        "parked-missing",
    ] {
        let m = rig();
        let shared = &m.mgr.shared;
        let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
        let mut inner = lock(&shared.inner);
        let actor = inner.actor_id("t:COM0").unwrap();
        if mode != "parked-missing" {
            inner
                .custody
                .register_with_token(
                    BY,
                    op.token,
                    REAL,
                    CustodyOwner::Session { actor },
                    CustodyTaker::OpenJob { actor },
                )
                .unwrap();
            inner.custody.custody.get_mut(BY).unwrap().phase = if mode == "parked-closing" {
                CustodyPhase::Closing {
                    job: "already-closing".into(),
                }
            } else {
                CustodyPhase::Held { parts: None }
            };
        }
        if mode.starts_with("parked-") {
            op.parked.store(true, Ordering::SeqCst);
            inner.inflight.insert(BY.into(), op.clone());
        }
        let deadline = Instant::now() + WAIT;
        let (claims, parts) =
            Shared::claim_by_id_for_release_locked(&mut inner, "t:COM0", BY, deadline);
        assert!(parts.is_none());
        if mode == "parked-closing" {
            assert_eq!(claims.len(), 1);
            assert_eq!(claims[0].token, op.token);
            assert_eq!(claims[0].deadline, deadline);
            assert_eq!(claims[0].outcome, CustodyClaimOutcome::Closing);
            assert!(!inner.custody.terminals.contains_key(&op.token));
        } else {
            assert!(claims.is_empty(), "{mode}");
            if mode.ends_with("empty") {
                assert!(matches!(
                    inner.custody.terminals[&op.token].handle,
                    TerminalHandle::NoHandle
                ));
                assert!(!inner.custody.custody.contains_key(BY));
            }
        }
        assert!(!inner.inflight.contains_key(BY));
        inner.custody.custody.clear();
        assert_eq!(m.serial.open_attempts(REAL), 0);
    }
}

#[test]
fn bootstrap_skips_empty_binding_and_rejects_surrogate_before_writing() {
    let yaml = SHELL_PROFILE.replace("device_by_id: /s/by-id/usb-A", "device_by_id: ''");
    let empty = ManagerRig::with(&yaml, LoadedState::default(), None);
    assert!(lock(&empty.mgr.shared.inner).sessions.is_empty());
    assert!(empty.mgr.startup_error().is_none());
    assert!(empty.load_state_now().bindings.is_empty());
    let mut loaded = LoadedState {
        lone_surrogates: true,
        ..LoadedState::default()
    };
    loaded
        .aliases
        .insert("\u{10f800}".into(), pydict! { "session_id" => "old:COM9" });
    let invalid = ManagerRig::with(SHELL_PROFILE, loaded, None);
    let error = invalid
        .mgr
        .startup_error()
        .expect("孤立 surrogate 不可落盤");
    assert!(error.contains("UnicodeEncodeError"), "{error}");
    assert_eq!(invalid.state_writes(), 0);
    assert!(invalid.fs.bytes(&invalid.state_path).is_none());
    assert_eq!(invalid.serial.open_attempts(REAL), 0);
}

#[test]
fn executor_discards_only_selected_console_and_drains_unadopted_listener() {
    use sw_pal::console_pty::ConsoleTransportFactory;
    let m = rig();
    let (mut exec, _) = executor(&m);
    let factory = sw_pal::fakes::console::FakeConsoleFactory::new(sw_pal::ConsoleKind::Pty);
    let pending = Arc::new(PendingPty::new(factory.create_pty().unwrap()));
    let spare = Arc::new(PendingPty::new(factory.create_pty().unwrap()));
    lock(&exec.io.pending_pty).insert(71, pending.clone());
    lock(&exec.io.pending_pty).insert(72, spare.clone());
    let (tx, _) = crate::mailbox::control_channel(8);
    exec.execute(Effect::ConsoleDiscard { token: 71 }, &tx, &tx);
    assert!(matches!(
        lock(&pending.state).outcome,
        PendingPtyOutcome::Cancelled
    ));
    assert!(lock(&pending.state).pair.is_none());
    assert_eq!(
        lock(&exec.io.pending_pty)
            .keys()
            .copied()
            .collect::<Vec<_>>(),
        vec![72]
    );
    assert!(matches!(
        lock(&spare.state).outcome,
        PendingPtyOutcome::Pending
    ));
    assert!(lock(&spare.state).pair.is_some());
    exec.execute(
        Effect::BeginDrain {
            stop_id: crate::drain::StopId(71),
            epoch: 31,
        },
        &tx,
        &tx,
    );
    assert!(lock(&exec.workers).is_empty());
    assert_eq!(m.serial.open_attempts(REAL), 0);
}

#[test]
fn executor_rejected_persistence_keeps_model_delta_and_returns_exact_failure() {
    let m = rig();
    let before = m.state_text();
    let (mut exec, _) = executor(&m);
    let (disconnected, gone) = crossbeam_channel::bounded(1);
    drop(gone);
    exec.persist_jobs.tx = Some(disconnected);
    let (tx, events) = crate::mailbox::control_channel(8);
    let row = pydict! { "session_id" => "t:COM0", "marker" => "未寫入" };
    exec.execute(
        Effect::Persist {
            commit_id: 919,
            delta: StateDelta::AliasSet {
                alias: "pending".into(),
                row: Some(row.clone()),
            },
        },
        &tx,
        &tx,
    );
    let ControlEvent::StateCommitted { commit_id, result } = events.recv_timeout(WAIT).unwrap()
    else {
        panic!("必須回覆持久化結果");
    };
    assert_eq!(commit_id, 919);
    let error = result.unwrap_err();
    assert_eq!(error.kind, PalErrorKind::Io);
    assert_eq!(error.py_message, "持久化工作者無法受理");
    assert_eq!(m.mgr.shared.model_snapshot().aliases["pending"], row);
    assert_eq!(m.state_text(), before);
    assert_eq!(exec.persist_jobs.pending.load(Ordering::SeqCst), 0);
}

#[test]
fn worker_offer_waits_for_existing_closer_but_missing_record_releases_actor() {
    for closing in [false, true] {
        let m = rig();
        let shared = &m.mgr.shared;
        let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
        op.cancel();
        if closing {
            let mut inner = lock(&shared.inner);
            inner
                .custody
                .register_with_token(
                    BY,
                    op.token,
                    REAL,
                    CustodyOwner::Worker("既有關閉者".into()),
                    CustodyTaker::Worker("既有關閉者".into()),
                )
                .unwrap();
            inner.custody.custody.get_mut(BY).unwrap().phase = CustodyPhase::Closing {
                job: "original".into(),
            };
        }
        assert!(shared.offer_worker_custody("t:COM0", BY, op.token, REAL, &op));
        let next = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
        assert_eq!(
            shared.begin_external_attach("t:COM0", BY, next.token, REAL),
            !closing,
            "紀錄消失應解除外部 attach；既有關閉者尚未回報時繼續等待"
        );
        shared.notify_external_terminal(
            "t:COM0",
            if closing { op.token } else { next.token },
            true,
            None,
        );
        assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"));
        let mut inner = lock(&shared.inner);
        assert!(!inner.custody.terminals.contains_key(&op.token));
        if closing {
            assert!(
                matches!(&inner.custody.custody[BY].phase, CustodyPhase::Closing { job } if job == "original")
            );
        } else {
            assert!(!inner.custody.custody.contains_key(BY));
        }
        assert_eq!(m.serial.open_attempts(REAL), 0);
        inner.custody.custody.clear();
    }
}

#[test]
fn retirement_without_held_handle_preserves_custody_without_inventing_close_receipt() {
    let m = rig();
    publish_device(&m);
    let (mut exec, _) = executor(&m);
    let token = {
        let mut inner = lock(&m.mgr.shared.inner);
        inner
            .sessions
            .get_mut("t:COM0")
            .unwrap()
            .released_placeholder = true;
        let token = inner
            .custody
            .register(
                BY,
                REAL,
                CustodyOwner::Session {
                    actor: exec.actor_id,
                },
                CustodyTaker::Worker("empty".into()),
            )
            .unwrap();
        inner.custody.custody.get_mut(BY).unwrap().phase = CustodyPhase::Held { parts: None };
        token
    };
    let before = m.state_text();
    let (tx, _) = crate::mailbox::control_channel(8);
    let mut feedback = VecDeque::new();
    exec.retire_placeholder(
        token,
        crate::session_core::RetireKind::Opened,
        REAL,
        &tx,
        &mut feedback,
    );
    assert!(
        matches!(feedback.pop_front(), Some(ControlEvent::RetireResult {
        token: actual, outcome: crate::mailbox::RetireOutcome::Invalid { device: false, closing: true }
    }) if actual == token)
    );
    assert!(feedback.is_empty());
    let inner = lock(&m.mgr.shared.inner);
    assert!(inner.sessions["t:COM0"].released_placeholder);
    assert!(matches!(
        inner.custody.custody[BY].phase,
        CustodyPhase::Held { parts: None }
    ));
    assert!(!inner.custody.terminals.contains_key(&token));
    assert_eq!(m.state_text(), before);
    assert_eq!(m.serial.open_attempts(REAL), 0);
}

#[test]
fn bind_during_manager_stop_preserves_disk_binding_and_never_opens() {
    let m = rig();
    let before = m.state_text();
    lock(&m.mgr.shared.inner).stopping = true;
    let mut requested = None;
    let error = m
        .mgr
        .bind_with("COM0", "new-board", &mut requested)
        .unwrap_err();
    assert_eq!(error.message, "daemon stopping");
    assert!(requested.is_none());
    assert_eq!(m.state_text(), before);
    assert_eq!(
        lock(&m.mgr.shared.inner).sessions["t:COM0"]
            .profile
            .device_by_id,
        BY
    );
    assert_eq!(m.serial.open_attempts(REAL), 0);
    lock(&m.mgr.shared.inner).stopping = false;
}
struct RestoreActor {
    shared: Arc<Shared>,
    actor: Option<Arc<ActorHandle>>,
}
impl Drop for RestoreActor {
    fn drop(&mut self) {
        if let Some(actor) = self.actor.take() {
            if let Some(entry) = lock(&self.shared.inner).sessions.get_mut("t:COM0") {
                entry.actor = actor;
            }
        }
    }
}
fn disconnect_actor_control(shared: &Arc<Shared>) -> RestoreActor {
    let mut inner = lock(&shared.inner);
    let entry = inner.sessions.get_mut("t:COM0").unwrap();
    let old = entry.actor.clone();
    let (control, receiver) = crate::mailbox::control_channel(8);
    drop(receiver);
    entry.actor = Arc::new(ActorHandle {
        control,
        safety: old.safety.clone(),
        data: old.data.clone(),
        join: std::thread::spawn(|| {}),
        probe: old.probe.clone(),
        data_observer: old.data_observer.clone(),
        safety_observer: old.safety_observer.clone(),
        list_status: old.list_status.clone(),
    });
    RestoreActor {
        shared: shared.clone(),
        actor: Some(old),
    }
}

#[test]
fn bind_persist_spawn_refusal_keeps_model_delta_and_reports_exact_error() {
    let m = rig();
    let (mut exec, _) = executor(&m);
    let before = m.load_state_now();
    let (tx, events) = crate::mailbox::control_channel(8);
    m.mgr
        .shared
        .reject_bind_persist_spawn
        .store(true, Ordering::SeqCst);
    exec.execute(
        Effect::Persist {
            commit_id: 720,
            delta: StateDelta::Bind {
                sid: "t:COM0".into(),
                by_id: "new-board".into(),
            },
        },
        &tx,
        &tx,
    );
    let ControlEvent::StateCommitted { commit_id, result } = events.recv_timeout(WAIT).unwrap()
    else {
        panic!("必須回覆持久化失敗")
    };
    assert_eq!(commit_id, 720);
    let error = result.unwrap_err();
    assert_eq!(error.kind, PalErrorKind::Io);
    assert_eq!(error.py_message, "bind 持久化工作者無法啟動");
    assert_eq!(
        m.mgr.shared.model_snapshot().bindings.get("t:COM0"),
        Some(&"new-board".into())
    );
    assert_eq!(m.load_state_now(), before);
    assert!(!m
        .mgr
        .shared
        .reject_bind_persist_spawn
        .load(Ordering::SeqCst));
    assert_eq!(m.serial.open_attempts(REAL), 0);
}

#[test]
fn bootstrap_preserves_foreign_alias_claim_and_records_released_session_conflict() {
    let mut loaded = LoadedState::default();
    let row = ReleasedRow {
        by_id: "released-board".into(),
        released_by: "測試".into(),
        released_at: PyValue::Null,
        reason: PyValue::Null,
    };
    loaded.released.insert("t:COM8".into(), row.clone());
    let foreign = alias_row("t:COM99", "t+9", "before");
    loaded.aliases.insert("t+9".into(), foreign.clone());
    let m = ManagerRig::with(SHELL_PROFILE, loaded, None);
    let inner = lock(&m.mgr.shared.inner);
    let p = &inner.sessions["t:COM8"].profile;
    assert_eq!(p.alias, "t+10");
    assert_eq!(pyint_i128(&p.act_no), 9);
    assert_eq!(p.device_by_id, "released-board");
    drop(inner);
    assert_eq!(m.state_of("COM8").as_deref(), Some("RELEASED"));
    let saved = m.load_state_now();
    let mut expected_foreign = foreign;
    expected_foreign.insert(
        "conflicting_session_ids",
        PyValue::List(vec![PyValue::from("t:COM8")]),
    );
    assert_eq!(saved.aliases["t+9"], expected_foreign);
    assert_eq!(
        saved.aliases["t+10"].get("session_id"),
        Some(&PyValue::from("t:COM8"))
    );
    assert_eq!(saved.released.get("t:COM8"), Some(&row));
    assert_eq!(saved.aliases.len(), 3);
}

#[test]
fn reattach_device_path_change_after_acceptance_settles_without_opening() {
    let m = rig();
    publish_device(&m);
    let shared = &m.mgr.shared;
    lock(&shared.inner)
        .sessions
        .get_mut("t:COM0")
        .unwrap()
        .profile_source = "fallback".into();
    let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
    let before = m.load_state_now();
    let weak = Arc::downgrade(shared);
    m.mgr.set_external_attach_pre_register_hook_for_test(
        BY,
        Box::new(move || {
            lock(&weak.upgrade().unwrap().inner)
                .devices
                .get_mut(BY)
                .unwrap()
                .real_path = "/fake/replaced".into();
        }),
    );
    shared.reattach_existing("t:COM0", BY, &op);
    let token = op.custody_token().expect("受理後已登記保管 token");
    let inner = lock(&shared.inner);
    assert!(!inner.custody.custody.contains_key(BY));
    assert!(matches!(
        inner.custody.terminals[&token].handle,
        TerminalHandle::NoHandle
    ));
    drop(inner);
    assert_eq!(m.load_state_now(), before);
    assert_eq!(m.serial.open_attempts(REAL), 0);
    assert!(m.device(REAL).take_tx().is_empty());
    assert_eq!(
        str_of(&shared.session_public("t:COM0").unwrap(), "state").as_deref(),
        Some("DETACHED")
    );
}

#[test]
fn reattach_offer_closes_once_when_custody_phase_changes_or_actor_disconnects() {
    for disconnected in [false, true] {
        let m = rig();
        publish_device(&m);
        let shared = &m.mgr.shared;
        lock(&shared.inner)
            .sessions
            .get_mut("t:COM0")
            .unwrap()
            .profile_source = "fallback".into();
        let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
        let before = m.load_state_now();
        let restore = Arc::new(Mutex::new(None));
        let restore_hook = restore.clone();
        let weak = Arc::downgrade(shared);
        *lock(&shared.reattach_pre_offer_hook) = Some(Box::new(move || {
            let shared = weak.upgrade().unwrap();
            if disconnected {
                *lock(&restore_hook) = Some(disconnect_actor_control(&shared));
            } else {
                lock(&shared.inner)
                    .custody
                    .custody
                    .get_mut(BY)
                    .unwrap()
                    .phase = CustodyPhase::Taken {
                    taker: CustodyTaker::Worker("另一個認領者".into()),
                };
            }
        }));
        shared.reattach_existing("t:COM0", BY, &op);
        let token = op.custody_token().unwrap();
        let inner = lock(&shared.inner);
        let (inner, elapsed) = shared
            .cv
            .wait_timeout_while(inner, WAIT, |inner| {
                !inner.custody.terminals.contains_key(&token)
            })
            .unwrap_or_else(|e| e.into_inner());
        assert!(!elapsed.timed_out(), "等待未交付 handle 的關閉回條逾時");
        drop(inner);
        drop(lock(&restore).take());
        shared.notify_external_terminal("t:COM0", token, true, None);
        let inner = lock(&shared.inner);
        assert!(!inner.custody.custody.contains_key(BY));
        assert!(matches!(
            inner.custody.terminals[&token].handle,
            TerminalHandle::Closed
        ));
        drop(inner);
        assert_eq!(m.serial.open_attempts(REAL), 1);
        assert_eq!(m.device(REAL).close_count(), 1);
        assert!(!m.device(REAL).is_open());
        assert_eq!(m.device(REAL).take_tx(), b"\n");
        assert!(!shared.unconfirmed_closes.contains(BY));
        assert_eq!(m.load_state_now(), before);
        assert_eq!(
            str_of(&shared.session_public("t:COM0").unwrap(), "state").as_deref(),
            Some("DETACHED")
        );
    }
}

#[test]
fn bind_closes_parked_handle_and_preserves_respawn_request() {
    let m = rig();
    let shared = &m.mgr.shared;
    let op = AttachOp::new(BY, &shared.unconfirmed_closes, true, false, None);
    op.parked.store(true, Ordering::SeqCst);
    op.respawn.store(true, Ordering::SeqCst);
    let opened = pre(&m);
    {
        let mut inner = lock(&shared.inner);
        inner
            .custody
            .register_with_token(
                BY,
                op.token,
                REAL,
                CustodyOwner::Parked,
                CustodyTaker::Worker("暫存作業".into()),
            )
            .unwrap();
        inner.custody.custody.get_mut(BY).unwrap().phase = CustodyPhase::Held {
            parts: Some(opened.parts),
        };
        inner.inflight.insert(BY.into(), op.clone());
    }
    let mut requested = None;
    let result = m
        .mgr
        .bind_with("COM0", "offline-new-board", &mut requested)
        .unwrap();
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(
        result
            .get("session")
            .and_then(|v| match v {
                PyValue::Dict(d) => Some(d),
                _ => None,
            })
            .and_then(|s| s.get("device_by_id")),
        Some(&PyValue::from("offline-new-board"))
    );
    assert_eq!(requested, Some((BY.into(), true)));
    assert!(op.cancelled.load(Ordering::SeqCst));
    assert!(!op.parked.load(Ordering::SeqCst));
    assert!(!lock(&shared.inner).inflight.contains_key(BY));
    assert!(matches!(
        lock(&shared.inner).custody.terminals[&op.token].handle,
        TerminalHandle::Closed
    ));
    assert_eq!(
        m.load_state_now().bindings.get("t:COM0"),
        Some(&"offline-new-board".into())
    );
    assert_eq!(m.serial.open_attempts(REAL), 1);
    assert_eq!(m.device(REAL).close_count(), 1);
    assert!(!m.device(REAL).is_open());
    assert!(m.device(REAL).take_tx().is_empty());
}

#[test]
fn bind_delivery_failure_registers_current_obligation_and_success_cancels_it() {
    for disconnected in [false, true] {
        let m = rig();
        // 此例驗 RPC 登記／撤銷義務；先停止消費者，避免義務被背景送達流程取走。
        let mut deliverer = lock(&m.mgr.deliverer).take().unwrap();
        assert!(deliverer.stop_until(Instant::now() + WAIT));
        let shared = &m.mgr.shared;
        let new_by = "online-new-board";
        let new_real = "/fake/online-new";
        let dev = m.serial.add_device(new_real);
        lock(&shared.inner).devices.insert(
            new_by.into(),
            DeviceInfo {
                by_id: new_by.into(),
                real_path: new_real.into(),
                aliases: vec![],
                usb: None,
            },
        );
        let restore = Arc::new(Mutex::new(None));
        let restore_hook = restore.clone();
        let weak = Arc::downgrade(shared);
        m.mgr
            .set_bind_pre_device_online_hook_for_test(Box::new(move || {
                let shared = weak.upgrade().unwrap();
                if disconnected {
                    *lock(&restore_hook) = Some(disconnect_actor_control(&shared));
                } else {
                    let mut inner = lock(&shared.inner);
                    let entry = &inner.sessions["t:COM0"];
                    let (generation, actor) = (entry.binding_generation, entry.actor_id);
                    inner
                        .deliverer
                        .add_obligation("t:COM0", new_by, new_real, generation, actor);
                }
            }));
        let result = m.mgr.bind_with("COM0", new_by, &mut None).unwrap();
        drop(lock(&restore).take());
        assert_eq!(result.get("ok"), Some(&PyValue::Bool(true)));
        assert_eq!(
            m.load_state_now().bindings.get("t:COM0"),
            Some(&new_by.into())
        );
        let inner = lock(&shared.inner);
        let entry = &inner.sessions["t:COM0"];
        assert_eq!(entry.profile.device_by_id, new_by);
        if disconnected {
            let obligation = &inner.deliverer.obligations["t:COM0"];
            assert_eq!(obligation.event.by_id, new_by);
            assert_eq!(obligation.event.real_path, new_real);
            assert_eq!(obligation.bind_gen, entry.binding_generation);
            assert_eq!(obligation.actor, entry.actor_id);
            assert_eq!(obligation.attempts, 0);
            assert_eq!(m.serial.open_attempts(new_real), 0);
            assert!(dev.take_tx().is_empty());
        } else {
            assert!(!inner.deliverer.obligations.contains_key("t:COM0"));
            let Some(PyValue::Dict(response)) = result.get("session") else {
                panic!("成功改綁必須回覆 session")
            };
            assert_eq!(
                response.get("alias"),
                Some(&PyValue::from(entry.profile.alias.clone()))
            );
            assert_eq!(response.get("device_by_id"), Some(&PyValue::from(new_by)));
        }
    }
}

// 通知失敗也要先解除等待，再由呼叫端回報；錯誤不得使假時鐘永久停住。
fn settle_bind_wait_notification(
    shared: &Shared,
    elapsed: &AtomicU64,
    notified: Result<(), crossbeam_channel::RecvTimeoutError>,
    notify_all: impl Fn(),
) -> Result<(), crossbeam_channel::RecvTimeoutError> {
    if notified.is_err() {
        let _inner = lock(&shared.inner);
        elapsed.store(ATTACH_OP_WAIT.as_nanos() as u64 + 1, Ordering::SeqCst);
        notify_all();
    }
    notified
}

#[test]
fn bind_wait_notification_failure_advances_clock_and_wakes_before_returning_error() {
    use crossbeam_channel::RecvTimeoutError::{Disconnected, Timeout};
    for failure in [Timeout, Disconnected] {
        let m = rig();
        let shared = &m.mgr.shared;
        let elapsed = AtomicU64::new(0);
        let (waiting, entered) = crossbeam_channel::bounded(1);
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| {
                let inner = lock(&shared.inner);
                waiting.send(()).unwrap();
                let (_inner, timed) = shared
                    .cv
                    .wait_timeout_while(inner, WAIT, |_| elapsed.load(Ordering::SeqCst) == 0)
                    .unwrap();
                !timed.timed_out()
            });
            let entered = entered.recv_timeout(WAIT);
            // 即使測試自己的同步失敗，仍先收尾，最後才斷言。
            // 記下通知當下的時鐘：等候端睡滿保護時間後重查條件也會成立，只看它是否醒來抓不到漏掉通知。
            let notified_at = Mutex::new(Vec::new());
            let result = settle_bind_wait_notification(shared, &elapsed, Err(failure), || {
                lock(&notified_at).push(elapsed.load(Ordering::SeqCst));
                shared.cv.notify_all();
            });
            let advanced = elapsed.load(Ordering::SeqCst);
            let woke = waiter.join().unwrap();
            assert_eq!(entered, Ok(()));
            assert_eq!(result, Err(failure));
            assert!(advanced > ATTACH_OP_WAIT.as_nanos() as u64);
            assert_eq!(*lock(&notified_at), vec![advanced], "先越過期限，再恰好通知一次");
            assert!(woke, "錯誤回報前必須通知等候端退出");
        });
    }
}

#[test]
fn bind_wait_uses_controlled_completion_or_deadline_and_preserves_cancelled_operation() {
    // 最後一例：通知失敗的收尾早於 bind 第一次讀時鐘。
    for (timeout, notification_failed, settled_first) in
        [(false, false, false), (true, false, false), (false, true, false), (false, true, true)]
    {
        let m = rig();
        let shared = &m.mgr.shared;
        let base = Instant::now();
        let elapsed = Arc::new(AtomicU64::new(0));
        let clock = elapsed.clone();
        let started = AtomicBool::new(false);
        // 第一次讀取用來起算期限，固定回 base：收尾若已先把時鐘推過期限，期限不得跟著往後移。
        *lock(&shared.bind_wait_clock) = Some(Arc::new(move || {
            if started.swap(true, Ordering::SeqCst) {
                base + Duration::from_nanos(clock.load(Ordering::SeqCst))
            } else {
                base
            }
        }));
        let op = AttachOp::new(BY, &shared.unconfirmed_closes, false, false, None);
        lock(&shared.inner).inflight.insert(BY.into(), op.clone());
        let before = m.load_state_now();
        let (waiting, entered) = crossbeam_channel::bounded(1);
        let hook_elapsed = elapsed.clone();
        *lock(&shared.bind_pre_wait_hook) = Some(Box::new(move || {
            if timeout {
                hook_elapsed.store(ATTACH_OP_WAIT.as_nanos() as u64 + 1, Ordering::SeqCst);
            } else {
                waiting.send(()).unwrap();
            }
        }));
        let result = std::thread::scope(|scope| {
            let finisher = (!timeout).then(|| {
                scope.spawn(|| {
                    let notified = if settled_first { Ok(()) } else { entered.recv_timeout(WAIT) };
                    // 已抵達等待點後注入通知失敗，驗證真正的 bind 與 finisher 都可退出。
                    let notified = if notification_failed {
                        notified.and(Err(crossbeam_channel::RecvTimeoutError::Timeout))
                    } else {
                        notified
                    };
                    settle_bind_wait_notification(shared, &elapsed, notified, || shared.cv.notify_all())?;
                    let mut inner = lock(&shared.inner);
                    let done = inner.inflight.remove(BY).expect("保留至等待開始才收尾");
                    assert!(done.cancelled.load(Ordering::SeqCst));
                    drop(inner);
                    shared.cv.notify_all();
                    Ok::<(), crossbeam_channel::RecvTimeoutError>(())
                })
            });
            if settled_first {
                while elapsed.load(Ordering::SeqCst) == 0 { std::thread::yield_now(); }
            }
            let result = m
                .mgr
                .bind_with("COM0", "offline-after-wait", &mut None)
                .unwrap();
            if let Some(finisher) = finisher {
                let finished = finisher.join().unwrap();
                if notification_failed {
                    assert_eq!(finished, Err(crossbeam_channel::RecvTimeoutError::Timeout));
                } else {
                    finished.expect("等待 bind 取消通知失敗（已解除等待）");
                }
            }
            result
        });
        assert!(op.cancelled.load(Ordering::SeqCst));
        let Some(PyValue::Dict(session)) = result.get("session") else {
            panic!("等待結果必須帶 session")
        };
        if timeout || notification_failed {
            assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)));
            assert_eq!(
                result.get("error_code"),
                Some(&PyValue::from("SESSION_RECOVERING"))
            );
            assert_eq!(session.get("state"), Some(&PyValue::from("RECOVERING")));
            assert_eq!(session.get("drain_stalled"), Some(&PyValue::Bool(true)));
            let public = shared.session_public("t:COM0").unwrap();
            assert_eq!(public.get("state"), session.get("state"));
            assert_eq!(public.get("drain_stalled"), session.get("drain_stalled"));
            assert_eq!(m.load_state_now(), before);
            assert!(lock(&shared.inner).inflight.remove(BY).is_some());
        } else {
            assert_eq!(result.get("ok"), Some(&PyValue::Bool(true)));
            assert_eq!(
                session.get("device_by_id"),
                Some(&PyValue::from("offline-after-wait"))
            );
            assert_eq!(
                m.load_state_now().bindings.get("t:COM0"),
                Some(&"offline-after-wait".into())
            );
            assert!(!lock(&shared.inner).inflight.contains_key(BY));
        }
        assert_eq!(m.serial.open_attempts(REAL), 0);
        assert!(m.device(REAL).take_tx().is_empty());
    }
}

// ---- hub 控制佇列滿時，com0com 開啟與 PTY 收養不得遺失 ----

/// 真的 hub 執行緒，停在迴圈頂端：測試決定佇列內容與各效果的先後，再放行。
struct StalledHub {
    hub: Arc<crate::human_console::hub::HubHandle>,
    factory: sw_pal::fakes::console::FakeConsoleFactory,
    gate: Arc<crate::human_console::hub::StallGate>,
    tx: ControlSender,
    _events: crate::mailbox::ControlReceiver,
    _data: Mailbox,
}

impl StalledHub {
    fn install(exec: &mut ManagerExec, kind: sw_pal::ConsoleKind) -> StalledHub {
        let factory = sw_pal::fakes::console::FakeConsoleFactory::new(kind);
        let (tx, events) = crate::mailbox::control_channel(256);
        let data = Mailbox::new(64, 64);
        let hub = Arc::new(
            crate::human_console::hub::spawn_hub_with(
                "COM0".into(), Arc::new(factory.clone()), tx.clone(), data.data_sender(),
                exec.shared.clock.clone(), Arc::new(AtomicU64::new(0)),
            )
            .unwrap(),
        );
        exec.hub = Some(hub.clone());
        let gate = Self::stall(&hub);
        StalledHub { hub, factory, gate, tx, _events: events, _data: data }
    }

    /// 等 hub 做完目前這一輪並停在下一輪頂端。
    fn stall(hub: &crate::human_console::hub::HubHandle) -> Arc<crate::human_console::hub::StallGate> {
        let gate = Arc::new(crate::human_console::hub::StallGate::default());
        hub.cmd.send(crate::human_console::hub::HubCmd::TestStall(gate.clone())).ok().unwrap();
        hub.waker.wake();
        hub_wait("hub 停在迴圈頂端", || gate.entered.load(Ordering::Acquire));
        gate
    }

    fn open_gate(gate: &crate::human_console::hub::StallGate) {
        *lock(&gate.released) = true;
        gate.cond.notify_all();
    }

    /// 以對象不存在的顯示資料填滿控制佇列，直到真的回 `Full`。
    fn fill(&self) {
        let mut sent = 0;
        loop {
            let filler = crate::human_console::hub::HubCmd::Out {
                client_id: "nobody".into(),
                item: crate::human_console::out_ring::OutItem::Control(b"x".to_vec()),
            };
            match self.hub.cmd.try_send(filler) {
                Ok(()) => sent += 1,
                Err(crossbeam_channel::TrySendError::Full(_)) => break,
                Err(crossbeam_channel::TrySendError::Disconnected(_)) => panic!("hub 不應結束"),
            }
        }
        assert!(sent > 0);
    }

    fn adopt_bridge(&self, exec: &mut ManagerExec, epoch: u64) {
        let worker = IoWorker::dummy(epoch, exec.shared.wal.clone(), exec.fence.clone());
        exec.execute(Effect::AdoptBridge { epoch, real_path: REAL.into(), worker }, &self.tx, &self.tx);
    }

    /// 放行，等 hub 跑完兩整輪（已送出的要求都處理過）後再停住。
    fn release_and_drain(&mut self) {
        for _ in 0..2 {
            Self::open_gate(&self.gate);
            self.gate = Self::stall(&self.hub);
        }
    }

    fn opened(&self) -> Vec<String> {
        self.factory.com0com_opened().into_iter().map(|(port, _)| port).collect()
    }

    fn rx(&self, bytes: &[u8]) {
        assert!(self.hub.tap().push(bytes, &|_| {}));
    }
}

impl Drop for StalledHub {
    fn drop(&mut self) {
        Self::open_gate(&self.gate);
    }
}

fn hub_wait(what: &str, mut ready: impl FnMut() -> bool) {
    let limit = Instant::now() + WAIT;
    while !ready() {
        assert!(Instant::now() < limit, "等待逾時：{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// 佇列滿時觸發 AdoptBridge：放行後 console 必須開起來，且只開一次。
#[test]
fn com0com_open_survives_full_hub_queue() {
    let m = rig_with_serial_console("COM22");
    let (mut exec, _mailbox) = executor(&m);
    let mut h = StalledHub::install(&mut exec, sw_pal::ConsoleKind::TcpTelnet);
    h.fill();
    h.adopt_bridge(&mut exec, 5);
    assert!(h.opened().is_empty(), "hub 停住期間不應開埠");
    h.release_and_drain();
    assert_eq!(h.opened(), ["COM22"]);
    let status = lock(&h.hub.status.serial_console).clone().expect("serial console 狀態");
    assert!(status.connected, "{status:?}");
    // 同一世代重複要求：已開著，不重開。
    h.fill();
    h.adopt_bridge(&mut exec, 6);
    h.release_and_drain();
    assert_eq!(h.opened(), ["COM22"]);
}

/// 開啟要求送出後才發生的關閉、撤銷或退役，一律使它失效；之後新的要求照常開一次。佇列滿與不滿兩種情形相同。
#[test]
fn com0com_open_requested_before_close_never_takes_effect() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Stop { DeviceRemoved, CloseAll, CloseAllExceptKept, Shutdown, Rebound }
    for full in [false, true] {
        for renew_before_release in [false, true] {
            for stop in [Stop::DeviceRemoved, Stop::CloseAll, Stop::CloseAllExceptKept, Stop::Shutdown, Stop::Rebound] {
                let case = format!("{stop:?} full={full} renew_before_release={renew_before_release}");
                let rebound = sw_pal::fakes::console::FakeConsoleFactory::new(sw_pal::ConsoleKind::TcpTelnet);
                set_next_serial_console("COM22");
                let m = ManagerRig::with_console(SHELL_PROFILE, LoadedState::default(), None, Arc::new(rebound.clone()));
                m.add_device_at(BY, REAL);
                let (mut exec, _mailbox) = executor(&m);
                let mut h = StalledHub::install(&mut exec, sw_pal::ConsoleKind::TcpTelnet);
                if full { h.fill(); }
                h.adopt_bridge(&mut exec, 5);
                let effect = match stop {
                    Stop::DeviceRemoved => Some(Effect::ConsoleStopSerial),
                    Stop::CloseAll => Some(Effect::ConsoleCloseAll),
                    Stop::CloseAllExceptKept => Some(Effect::ConsoleCloseAllExcept { keep: vec!["kept".into()] }),
                    Stop::Shutdown => { h.hub.shutdown(); None }
                    Stop::Rebound => Some(Effect::PublishBinding { by_id: "/s/by-id/usb-B".into(), bind_gen: 2 }),
                };
                if let Some(effect) = effect { exec.execute(effect, &h.tx.clone(), &h.tx.clone()); }
                if matches!(stop, Stop::Shutdown | Stop::Rebound) {
                    StalledHub::open_gate(&h.gate);
                    h.hub.closed.recv_timeout(WAIT).unwrap_err();
                    assert!(h.hub.status.exited.load(Ordering::Acquire), "{case}：舊 hub 未結束");
                    assert!(h.opened().is_empty(), "{case}：退役的 hub 不得開埠");
                    if stop == Stop::Rebound {
                        // 換成沒有設定 com0com 的板子：新 hub 不得承接舊板的要求。
                        let new = exec.hub.clone().expect("新 hub");
                        assert!(!Arc::ptr_eq(&new, &h.hub));
                        h.adopt_bridge(&mut exec, 6);
                        StalledHub::open_gate(&StalledHub::stall(&new));
                        assert!(lock(&new.status.serial_console).is_none(), "{case}：新 hub 不得開舊板的埠");
                        assert!(rebound.com0com_opened().is_empty(), "{case}");
                    }
                    continue;
                }
                if renew_before_release {
                    // hub 還沒處理關閉，新的要求就到了：只有新的生效。
                    h.adopt_bridge(&mut exec, 6);
                } else {
                    h.release_and_drain();
                    assert!(h.opened().is_empty(), "{case}：舊要求不得生效");
                    h.adopt_bridge(&mut exec, 6);
                }
                h.release_and_drain();
                assert_eq!(h.opened(), ["COM22"], "{case}：新要求必須恰好開一次");
                assert!(!h.factory.com0com_opened()[0].1.closed(), "{case}：新要求開的埠不得被舊的關閉帶走");
            }
        }
    }
}

/// 要求送出前的 RX 不顯示、送出後的都顯示；佇列滿時、以及 hub 正要處理 RX 時才到的要求也一樣。
#[test]
fn com0com_console_shows_exactly_the_rx_after_the_request() {
    for (full, before_rx) in [(false, false), (true, false), (false, true)] {
        let case = format!("full={full} before_rx={before_rx}");
        let m = rig_with_serial_console("COM22");
        let (mut exec, _mailbox) = executor(&m);
        let mut h = StalledHub::install(&mut exec, sw_pal::ConsoleKind::TcpTelnet);
        if before_rx {
            let gate = Arc::new(crate::human_console::hub::StallGate::default());
            h.hub.cmd.try_send(crate::human_console::hub::HubCmd::TestBeforeRx(gate.clone())).ok().unwrap();
            StalledHub::open_gate(&h.gate);
            h.gate = gate.clone();
            hub_wait("hub 停在取 RX 之前", || gate.entered.load(Ordering::Acquire));
        }
        h.rx(b"old;");
        if full { h.fill(); }
        h.adopt_bridge(&mut exec, 5);
        h.rx(b"new-1;");
        h.rx(b"new-2;");
        if before_rx {
            // 先讓 hub 在同一輪把 RX 取完，再送下一筆命令：命令一到，hub 就會中斷取 RX。
            StalledHub::open_gate(&h.gate);
            hub_wait("RX 已取完", || h.hub.rx.is_empty());
        }
        h.release_and_drain();
        let opened = h.factory.com0com_opened();
        assert_eq!(opened.len(), 1, "{case}");
        assert_eq!(String::from_utf8(opened[0].1.written()).unwrap(), "new-1;new-2;", "{case}");
    }
}

/// 第一筆開啟要求還沒被 hub 取走，同埠、同世代又要求一次：只開一次，兩筆之間的 RX 照常顯示。
/// 中間隔著關閉或換埠時，後一筆是新的要求，只顯示它之後的 RX。
#[test]
fn com0com_repeated_request_keeps_the_rx_between_requests() {
    for full in [false, true] {
        for (between, shown) in [("nothing", "A;B;"), ("stop_serial", "B;"), ("close_all", "B;"), ("other_port", "B;")] {
            let case = format!("full={full} between={between}");
            let m = rig_with_serial_console("COM22");
            let (mut exec, _mailbox) = executor(&m);
            let mut h = StalledHub::install(&mut exec, sw_pal::ConsoleKind::TcpTelnet);
            if full { h.fill(); }
            h.rx(b"old;");
            h.adopt_bridge(&mut exec, 5);
            h.rx(b"A;");
            match between {
                "stop_serial" => exec.execute(Effect::ConsoleStopSerial, &h.tx.clone(), &h.tx.clone()),
                "close_all" => exec.execute(Effect::ConsoleCloseAll, &h.tx.clone(), &h.tx.clone()),
                "other_port" => assert!(h.hub.open_serial("COM23")),
                _ => {}
            }
            h.adopt_bridge(&mut exec, 6);
            h.rx(b"B;");
            h.release_and_drain();
            assert_eq!(h.opened(), ["COM22"], "{case}");
            assert_eq!(String::from_utf8(h.factory.com0com_opened()[0].1.written()).unwrap(), shown, "{case}");
        }
    }
}

/// `mux.wait` 出錯的那一輪不處理交付，已提出的開啟要求仍在下一輪處理。
#[test]
fn com0com_open_survives_a_failed_mux_wait() {
    let m = rig_with_serial_console("COM22");
    let (mut exec, _mailbox) = executor(&m);
    let h = StalledHub::install(&mut exec, sw_pal::ConsoleKind::TcpTelnet);
    h.adopt_bridge(&mut exec, 5);
    h.factory.fail_next_mux_waits(1);
    StalledHub::open_gate(&h.gate);
    hub_wait("mux 出錯後仍開啟 com0com", || h.opened() == ["COM22"]);
}

/// 沒有設定 com0com 的 session：AdoptBridge 不送命令、不寫 critical、不喚醒 hub。
#[test]
fn bridge_adoption_without_com0com_never_touches_the_hub() {
    use crate::human_console::hub::{HubCmdSender, HubCritical, HubHandle, HubStatus};
    struct CountingWaker(AtomicU64);
    impl sw_pal::traits::IoWaker for CountingWaker {
        fn wake(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let m = rig();
    let (mut exec, _mailbox) = executor(&m);
    let status = Arc::new(HubStatus::new());
    let (cmd, received) = HubCmdSender::observed(8, status.clone());
    let waker = Arc::new(CountingWaker(AtomicU64::new(0)));
    let critical = Arc::new(Mutex::new(HubCritical::default()));
    let (rx, _rx_receiver) = crossbeam_channel::bounded(8);
    exec.hub = Some(Arc::new(HubHandle {
        cmd,
        rx,
        critical: critical.clone(),
        waker: waker.clone(),
        status: status.clone(),
        input_epoch: Arc::new(AtomicU64::new(0)),
        join: Mutex::new(None),
        closed: crossbeam_channel::never(),
    }));
    let (tx, _events) = crate::mailbox::control_channel(8);
    let worker = IoWorker::dummy(5, exec.shared.wal.clone(), exec.fence.clone());
    exec.execute(Effect::AdoptBridge { epoch: 5, real_path: REAL.into(), worker }, &tx, &tx);
    assert!(received.try_recv().is_err());
    assert!(lock(&critical).open_serial.is_none());
    assert_eq!(waker.0.load(Ordering::SeqCst), 0);
    assert_eq!(status.open_com0com_enqueued.load(Ordering::Acquire), 0);
}

fn adopt_pty_effect(exec: &mut ManagerExec, h: &StalledHub, token: u64, response: Option<PyDict>) -> (sw_pal::fakes::console::FakeConsoleRef, VecDeque<ControlEvent>) {
    let io = sw_pal::fakes::console::FakeIo::unbounded();
    let console = io.reference();
    let pending = Arc::new(PendingPty::new(h.factory.pty_pair_from(io)));
    lock(&exec.io.pending_pty).insert(token, pending.clone());
    let mut feedback = VecDeque::new();
    exec.execute_with_feedback(
        Effect::ConsoleAdopt {
            token,
            client_id: format!("pty-{token}"),
            client_lifetime: token,
            label: format!("pty-{token}"),
            response,
        },
        &h.tx,
        &h.tx,
        &mut feedback,
    );
    (console, feedback)
}

/// 佇列滿時收養的 PTY（哨兵 primary 與使用者 attach 皆然）仍掛上 hub：不回報失敗、不移除登記，之後的 RX 照常顯示。
#[test]
fn pty_adoption_survives_full_hub_queue() {
    for full in [false, true] {
        for response in [None, Some(pydict! { "ok" => true })] {
            let case = format!("full={full} sentinel={}", response.is_none());
            let m = rig();
            let (mut exec, _mailbox) = executor(&m);
            let mut h = StalledHub::install(&mut exec, sw_pal::ConsoleKind::Pty);
            h.rx(b"old;");
            if full { h.fill(); }
            let (console, feedback) = adopt_pty_effect(&mut exec, &h, 7, response);
            assert!(feedback.is_empty(), "{case}：收養成功不得 detach");
            h.rx(b"new;");
            h.release_and_drain();
            assert!(!console.closed(), "{case}");
            assert_eq!(String::from_utf8(console.written()).unwrap(), "new;", "{case}");
        }
    }
}

/// 佇列滿時收養、hub 尚未處理就被關閉的 PTY 一律丟棄；只有保留清單內的留下。
#[test]
fn pty_adoption_requested_before_close_is_dropped_unless_kept() {
    for full in [false, true] {
        for (stop, survives) in [("close", false), ("close_all", false), ("except_other", false), ("except_self", true)] {
            let case = format!("full={full} {stop}");
            let m = rig();
            let (mut exec, _mailbox) = executor(&m);
            let mut h = StalledHub::install(&mut exec, sw_pal::ConsoleKind::Pty);
            if full { h.fill(); }
            let (console, _) = adopt_pty_effect(&mut exec, &h, 7, None);
            let effect = match stop {
                "close" => Effect::ConsoleClose { client_id: "pty-7".into() },
                "close_all" => Effect::ConsoleCloseAll,
                "except_other" => Effect::ConsoleCloseAllExcept { keep: vec!["pty-8".into()] },
                _ => Effect::ConsoleCloseAllExcept { keep: vec!["pty-7".into()] },
            };
            exec.execute(effect, &h.tx.clone(), &h.tx.clone());
            h.release_and_drain();
            h.rx(b"later;");
            h.release_and_drain();
            assert_eq!(console.closed(), !survives, "{case}");
            assert_eq!(console.written(), if survives { b"later;".to_vec() } else { Vec::new() }, "{case}");
            assert_eq!(h.hub.status.closed_markers.load(Ordering::Acquire), 0, "{case}：不得留下標記");
        }
    }
}

/// F3：hub 重建時，bridge 沒有重開的 reader 仍拿著舊入口。同一塊板的 RX 由重建的 hub 接手；換綁到另一塊板之後，舊板的 RX
/// 不得送進新板的 hub（P11）。
#[test]
fn rebuilt_hub_takes_over_the_old_tap_only_for_the_same_board() {
    use crate::human_console::hub::HubStatus;
    for start in ["建立失敗", "已結束", "已結束後又建立失敗"] {
        for rebound in [false, true] {
            let case = format!("{start} rebound={rebound}");
            let console = sw_pal::fakes::console::FakeConsoleFactory::new(sw_pal::ConsoleKind::Pty);
            let m = ManagerRig::with_console(SHELL_PROFILE, LoadedState::default(), None, Arc::new(console));
            m.add_device_at(BY, REAL);
            let (mut exec, _mailbox) = executor(&m);
            let (tx, _events) = crate::mailbox::control_channel(32);
            if start == "建立失敗" {
                exec.hub_waiting = Some(Arc::new(HubStatus::new()));
            } else {
                exec.ensure_console_hub(&tx);
                let hub = exec.hub.clone().expect("前置：建立 hub");
                hub.shutdown();
                assert!(hub.closed.recv_timeout(WAIT).is_err_and(|e| e.is_disconnected()), "{case}：前置：hub 結束");
            }
            let old_board = exec.reader_tap().expect("前置：有入口");
            assert!(!old_board.push(b"no-hub", &|_| {}), "{case}：前置：沒有 hub 可收");
            if start == "已結束後又建立失敗" {
                exec.hub_waiting = exec.hub.take().map(|ended| ended.status.clone());
            }

            if rebound {
                exec.execute(Effect::PublishBinding { by_id: "/s/by-id/usb-B".into(), bind_gen: 2 }, &tx, &tx);
            } else {
                exec.ensure_console_hub(&tx);
            }

            let hub = exec.hub.clone().expect("重建");
            assert!(!hub.has_ended(), "{case}");
            assert!(exec.hub_waiting.is_none(), "{case}");
            assert_eq!(old_board.push(b"old-reader", &|_| {}), !rebound, "{case}");
            assert!(hub.tap().push(b"new-reader", &|_| {}), "{case}：新 bridge 的入口");
            hub.shutdown();
        }
    }
}

/// F3：actor 每次關閉全部 console 都前進一代，不論當時有沒有 hub；重建的 hub 必須從同一代起算，否則它登記的 console 會被
/// 當成關閉之前的連線而拒收。
#[test]
fn rebuilt_hub_continues_the_console_close_generation() {
    for (start, ended) in [("沒有 hub", false), ("已結束的 hub", true)] {
        for keep in [None, Some(vec!["kept".to_string()])] {
            let case = format!("{start} keep={keep:?}");
            let console = sw_pal::fakes::console::FakeConsoleFactory::new(sw_pal::ConsoleKind::Pty);
            let m = ManagerRig::with_console(SHELL_PROFILE, LoadedState::default(), None, Arc::new(console));
            m.add_device_at(BY, REAL);
            let (mut exec, _mailbox) = executor(&m);
            let (tx, _events) = crate::mailbox::control_channel(32);
            if ended {
                exec.ensure_console_hub(&tx);
                let hub = exec.hub.clone().expect("前置：建立 hub");
                hub.shutdown();
                assert!(hub.closed.recv_timeout(WAIT).is_err_and(|e| e.is_disconnected()), "{case}：前置：hub 結束");
            }
            let close = keep.map_or(Effect::ConsoleCloseAll, |keep| Effect::ConsoleCloseAllExcept { keep });
            exec.execute(close, &tx, &tx);

            exec.ensure_console_hub(&tx);

            let hub = exec.hub.clone().expect("重建");
            assert_eq!(hub.close_generation(), 1, "{case}");
            hub.shutdown();
        }
    }
}

/// F3：hub 因 panic 結束、斷線通知還卡在滿載的 data lane 時就已經可以重建；這段期間的 RX 也要送到新的 hub，不得送進沒有人
/// 讀的舊佇列。通知在 data lane 有空位後照樣送達。
#[test]
fn panicked_hub_hands_over_rx_before_its_disconnects_are_delivered() {
    use crate::human_console::hub::HubCmd;
    let console = sw_pal::fakes::console::FakeConsoleFactory::new(sw_pal::ConsoleKind::Pty);
    let m = ManagerRig::with_console(SHELL_PROFILE, LoadedState::default(), None, Arc::new(console.clone()));
    m.add_device_at(BY, REAL);
    let (mut exec, mailbox) = executor(&m);
    let (tx, _events) = crate::mailbox::control_channel(32);
    let adopt = |hub: &crate::human_console::hub::HubHandle, lifetime: u64| {
        let io = sw_pal::fakes::console::FakeIo::unbounded();
        let user = io.reference();
        assert!(hub.adopt_pty(format!("pty-{lifetime}"), lifetime, String::new(), console.pty_pair_from(io)));
        user
    };
    exec.ensure_console_hub(&tx);
    let old = exec.hub.clone().expect("前置：建立 hub");
    let old_tap = old.tap();
    let old_user = adopt(&old, 1);
    while exec.data.try_send(DataEvent::ConsoleInputBarrier { token: 0, dropped: Vec::new() }).is_ok() {}
    assert!(old.cmd.try_send(HubCmd::TestRun(Box::new(|| panic!("測試注入：ConsoleHub 未攔截的 panic")))).is_ok());
    old.waker.wake();
    hub_wait("hub 標記結束", || old.has_ended());
    assert_eq!(old.closed.try_recv(), Err(crossbeam_channel::TryRecvError::Empty), "前置：斷線通知還沒送出");
    assert!(old_user.closed(), "舊 PTY 已關閉");
    // 正式路徑重建時就放掉舊 hub 的最後一個 handle，通知不得因此遺失。
    let old_closed = old.closed.clone();
    drop(old);

    exec.ensure_console_hub(&tx);
    let new = exec.hub.clone().expect("重建");
    let new_user = adopt(&new, 2);
    assert!(old_tap.push(b"after-panic", &|_| {}));
    hub_wait("RX 送到重建的 hub", || new_user.written() == b"after-panic");

    let data = mailbox.data_receiver_for_test();
    hub_wait("舊 console 的斷線通知", || {
        data.try_iter().any(|event| matches!(event, DataEvent::ConsoleDisconnected { client_lifetime: 1, .. }))
    });
    assert!(old_closed.recv_timeout(WAIT).is_err_and(|e| e.is_disconnected()));
    new.shutdown();
}
