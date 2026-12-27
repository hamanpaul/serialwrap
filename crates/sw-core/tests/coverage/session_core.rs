//! 以既有 sans-IO harness 驗證退休身分與晚到作業的回覆，不啟動裝置或計時執行緒。
#[path = "../support/mod.rs"]
mod support;

use super::*;
use crossbeam_channel::bounded;
use support::{CoreHarness, SHELL_PROFILE};

fn reply_result(effects: Vec<Effect>) -> Result<PyDict, PyErr> {
    let mut replies = effects.into_iter().filter_map(|effect| match effect {
        Effect::Reply(_, value) => Some(value),
        _ => None,
    });
    let result = replies.next().expect("必須回覆等待者");
    assert!(replies.next().is_none(), "每個等待者只能回覆一次");
    result
}

#[test]
fn retired_identity_rejects_requests_but_finishes_shutdown_and_recovery_waiters() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.retired = true;
    let (reply, _) = bounded(1);
    let result = reply_result(
        h.core
            .dispatch_event(
                MailboxItem::Control(ControlEvent::Request {
                    req: SessionRequest::GetState,
                    reply,
                }),
                10,
                false,
            )
            .0,
    )
    .unwrap();
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(
        result.get("error_code").and_then(PyValue::as_str),
        Some("SESSION_NOT_FOUND")
    );
    let (reply, _) = bounded(1);
    assert_eq!(
        reply_result(
            h.core
                .dispatch_event(
                    MailboxItem::Control(ControlEvent::Shutdown { reply }),
                    11,
                    false
                )
                .0
        )
        .unwrap(),
        pydict! { "ok" => true }
    );
    assert!(h.core.shutdown_complete);
    let (reply, _) = bounded(1);
    assert_eq!(
        reply_result(
            h.core
                .dispatch_event(
                    MailboxItem::Control(ControlEvent::ShutdownGate { reply }),
                    12,
                    false
                )
                .0
        )
        .unwrap(),
        pydict! { "ok" => true }
    );
    h.core.dispatch_event(
        MailboxItem::Control(ControlEvent::ShutdownFlushWaiters),
        13,
        false,
    );
    assert!(h.core.shutdown_requested);
    assert_eq!(h.core.now_cache, 13);
    let (reply, received) = bounded(1);
    h.core.dispatch_event(
        MailboxItem::Control(ControlEvent::RecoveryStart {
            op_id: OpId(7),
            epoch: 1,
            reply,
        }),
        14,
        false,
    );
    assert_eq!(received.try_recv().unwrap(), None);
    assert!(h.fake_device.take_tx().is_empty());
}

#[test]
fn login_completion_for_old_connection_answers_waiter_without_adopting_result() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (reply, _) = bounded(1);
    h.core.login_run = Some(LoginRun {
        epoch: 7,
        fsm_gen: 2,
        kind: LoginRunKind::Reprobe,
        waiters: vec![(reply, ReprobeWaiter::Attach)],
    });
    h.core.generations.conn_epoch = Some(8);
    let result =
        reply_result(
            h.core
                .login_finished(7, 2, crate::login_fsm::LoginOutcome::Ready, 10),
        )
        .unwrap();
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(
        result.get("error_code").and_then(PyValue::as_str),
        Some("SESSION_NOT_READY")
    );
    assert!(h.core.login_run.is_none());
    assert_eq!(h.core.state, SessionState::Detached);
    assert_eq!(h.core.generations.conn_epoch, Some(8));
    assert!(h.fake_device.take_tx().is_empty());
}

#[test]
fn attached_reprobe_preserves_exception_and_credentials_reason() {
    use crate::login_fsm::LoginOutcome;
    for outcome in [
        LoginOutcome::Raised {
            exc: "OSError".into(),
            message: "probe failed".into(),
        },
        LoginOutcome::CredentialsUnresolved {
            reason: "env_file_missing".into(),
            env_file: "missing.env".into(),
        },
        LoginOutcome::NotReady("LOGIN_REQUIRED".into()),
        LoginOutcome::Failed("LOGIN_PROMPT_TIMEOUT".into()),
    ] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.core.state = SessionState::Attached;
        let (reply, _) = bounded(1);
        h.core.login_run = Some(LoginRun {
            epoch: 7,
            fsm_gen: 2,
            kind: LoginRunKind::Reprobe,
            waiters: vec![(reply, ReprobeWaiter::Attach)],
        });
        h.core.generations.conn_epoch = Some(7);
        h.core.last_error = Some("原狀態".into());
        let expected_error = match &outcome {
            LoginOutcome::Raised { .. } => None,
            LoginOutcome::CredentialsUnresolved { .. } => Some("CREDENTIALS_UNRESOLVED"),
            LoginOutcome::NotReady(error) | LoginOutcome::Failed(error) => Some(error.as_str()),
            _ => unreachable!(),
        }
        .map(str::to_string);
        let effects = h.core.login_finished(7, 2, outcome, 10);
        let result = reply_result(effects);
        if let Some(error) = expected_error {
            assert_eq!(
                result.unwrap().get("last_error").and_then(PyValue::as_str),
                Some(error.as_str())
            );
            assert_eq!(h.core.last_error.as_deref(), Some(error.as_str()));
            assert_eq!(h.core.state, SessionState::Attached);
        } else {
            assert_eq!(result.unwrap_err().message, "probe failed");
            assert_eq!(h.core.last_error.as_deref(), Some("原狀態"));
            assert_eq!(h.core.state, SessionState::Attached);
        }
        assert!(h.core.login_run.is_none());
        assert!(!h.core.pending_auto_login);
    }
}

#[test]
fn released_self_test_distinguishes_unknown_holder_from_safe_reclaim() {
    use sw_pal::traits::HolderReport;
    for (holder, safe, external) in [
        (None, true, PyValue::from("none")),
        (
            Some(HolderReport {
                pids: vec![],
                holder_unknown: true,
                status: sw_pal::HolderScanStatus::Ok,
            }),
            false,
            PyValue::from("none"),
        ),
        (
            Some(HolderReport {
                pids: vec![41],
                holder_unknown: false,
                status: sw_pal::HolderScanStatus::Ok,
            }),
            false,
            PyValue::List(vec![PyValue::from(41)]),
        ),
    ] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.core.state = SessionState::Released;
        let ctx = SelfTestCtx {
            device_present: true,
            holder,
            by_id_realpath: None,
            vtty_alive: None,
            bridge: None,
            strict_human_lock: false,
            now: 0,
        };
        let result = h
            .core
            .self_test_pre_probe(&ctx)
            .ok()
            .expect("RELEASED 不應送 probe");
        assert_eq!(
            result.get("classification").and_then(PyValue::as_str),
            Some("RELEASED")
        );
        assert_eq!(result.get("external_holder"), Some(&external));
        assert_eq!(result.get("reclaimable"), Some(&PyValue::Bool(safe)));
        assert_eq!(
            result.get("recommended_action").and_then(PyValue::as_str),
            Some(if safe {
                "device_attach"
            } else {
                "wait_external_flash"
            })
        );
        assert!(h.fake_device.take_tx().is_empty());
    }
}

#[test]
fn attached_self_test_preserves_bootloader_detail_without_current_prompt() {
    for detail in ["matched_prompt=CFE>", "", "載入器錯誤"] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.core.state = SessionState::Attached;
        h.core.generations.conn_epoch = Some(1);
        h.core.last_error = Some("BOOTLOADER_STUCK".into());
        h.core.last_error_detail = Some(detail.into());
        let ctx = SelfTestCtx {
            device_present: true,
            holder: None,
            by_id_realpath: None,
            vtty_alive: None,
            bridge: None,
            strict_human_lock: false,
            now: 0,
        };
        let result = h
            .core
            .self_test_pre_probe(&ctx)
            .ok()
            .expect("bootloader 分類不送 probe");
        assert_eq!(
            result.get("classification").and_then(PyValue::as_str),
            Some("BOOTLOADER")
        );
        assert_eq!(
            result.get("matched_prompt").and_then(PyValue::as_str),
            Some(match detail {
                "matched_prompt=CFE>" => "CFE>",
                "" => "BOOTLOADER_STUCK",
                other => other,
            })
        );
        assert_eq!(
            result.get("recommended_action").and_then(PyValue::as_str),
            Some("recover_interactive")
        );
        assert!(h.fake_device.take_tx().is_empty());
    }
}

#[test]
fn stale_recovery_keeps_original_result_or_error_without_promoting_session() {
    let cases = vec![
        (
            OpOutcome::Recovered {
                key: "CTRL_C",
                stdout: "部分輸出".into(),
                last_rx_wal_seq: Some(7),
            },
            Ok(
                pydict! { "ok" => true, "error_code" => "PROMPT_TIMEOUT_RECOVERED", "stdout" => "部分輸出", "partial" => true, "recovery_action" => "CTRL_C" },
            ),
        ),
        (
            OpOutcome::CommandResult(pydict! { "ok" => false, "marker" => "原回應" }),
            Ok(pydict! { "ok" => false, "marker" => "原回應" }),
        ),
        (
            OpOutcome::Error(PyErr::value_error("原錯誤")),
            Err("原錯誤"),
        ),
        (
            OpOutcome::Panicked {
                message: "執行緒錯誤".into(),
            },
            Err("執行緒錯誤"),
        ),
        (OpOutcome::SendFailed, Ok(prompt_timeout_none())),
    ];
    for (outcome, expected) in cases {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        let (reply, _) = bounded(1);
        let before = h.core.state;
        let result = reply_result(h.core.answer_stale_op(
            PendingOp::Recover { reply },
            outcome,
            99,
        ));
        match expected {
            Ok(value) => assert_eq!(result.unwrap(), value),
            Err(message) => assert_eq!(result.unwrap_err().message, message),
        }
        assert_eq!(h.core.state, before);
        assert!(h.core.foreground.is_none());
        assert!(h.fake_device.take_tx().is_empty());
    }
}

#[test]
fn interactive_send_maps_submission_rejections_and_preserves_failure_details() {
    let cases = vec![
        (
            OpOutcome::Sent { bytes: 7 },
            Ok(pydict! { "ok" => true, "interactive_id" => "lease-A", "bytes" => 7 }),
        ),
        (
            OpOutcome::SendRefused(FenceReject::OwnerMismatch),
            Ok(
                pydict! { "ok" => false, "error_code" => "INTERACTIVE_EXPIRED", "interactive_id" => "lease-A" },
            ),
        ),
        (
            OpOutcome::SendRefused(FenceReject::Quiet),
            Ok(
                pydict! { "ok" => false, "error_code" => "AUTOBOOT_QUIET", "interactive_id" => "lease-A" },
            ),
        ),
        (
            OpOutcome::SendRefused(FenceReject::Frozen),
            Ok(
                pydict! { "ok" => false, "error_code" => "SESSION_BUSY", "interactive_id" => "lease-A" },
            ),
        ),
        (
            OpOutcome::Error(PyErr::value_error("寫入錯誤")),
            Err("寫入錯誤".to_string()),
        ),
        (
            OpOutcome::Panicked {
                message: "寫入 panic".into(),
            },
            Err("寫入 panic".to_string()),
        ),
        (
            OpOutcome::SendFailed,
            Err("interactive send 未完成".to_string()),
        ),
        (
            OpOutcome::SendRefused(FenceReject::WalUnhealthy),
            Err(format!(
                "tx incomplete: not_submitted 0/0 {}",
                reject_reason(FenceReject::WalUnhealthy)
            )),
        ),
    ];
    for (outcome, expected) in cases {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        let (reply, _) = bounded(1);
        let effects = h.core.answer_op(
            PendingOp::InteractiveSend {
                reply,
                interactive_id: "lease-A".into(),
            },
            outcome,
            100,
            false,
        );
        match expected {
            Ok(value) => assert_eq!(reply_result(effects).unwrap(), value),
            Err(message) => assert_eq!(reply_result(effects).unwrap_err().message, message),
        }
        assert!(h.core.lease.is_none());
    }
}

#[test]
fn interactive_open_never_returns_success_after_refused_or_incomplete_submission() {
    let accepted = pydict! { "ok" => true, "interactive_id" => "opened" };
    let cases = vec![
        (OpOutcome::Sent { bytes: 3 }, Ok(accepted.clone())),
        (
            OpOutcome::SendRefused(FenceReject::OwnerMismatch),
            Ok(pydict! { "ok" => false, "error_code" => "INTERACTIVE_EXPIRED" }),
        ),
        (
            OpOutcome::SendRefused(FenceReject::Frozen),
            Err(format!(
                "tx incomplete: not_submitted 0/0 {}",
                reject_reason(FenceReject::Frozen)
            )),
        ),
        (
            OpOutcome::Error(PyErr::value_error("開啟失敗")),
            Err("開啟失敗".into()),
        ),
        (
            OpOutcome::Panicked {
                message: "開啟 panic".into(),
            },
            Err("開啟 panic".into()),
        ),
        (
            OpOutcome::SendFailed,
            Err("interactive open 命令未完成".into()),
        ),
    ];
    for (outcome, expected) in cases {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        let (reply, _) = bounded(1);
        let effects = h.core.answer_op(
            PendingOp::InteractiveOpen {
                reply,
                result: accepted.clone(),
            },
            outcome,
            100,
            false,
        );
        match expected {
            Ok(value) => assert_eq!(reply_result(effects).unwrap(), value),
            Err(message) => assert_eq!(reply_result(effects).unwrap_err().message, message),
        }
        assert!(h.core.foreground.is_none());
    }
}

#[test]
fn late_op_reply_does_not_consume_current_foreground_or_change_state() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let epoch = h.core.generations.conn_epoch.unwrap_or(0);
    let (reply, _) = bounded(1);
    h.core.pending_ops.insert(
        OpId(701),
        PendingOp::InteractiveOpen {
            reply,
            result: pydict! { "ok" => true },
        },
    );
    let before = h.core.state;
    let result = reply_result(h.core.op_finished(
        OpId(701),
        epoch.wrapping_add(1),
        OpOutcome::SendRefused(FenceReject::OwnerMismatch),
        100,
    ));
    assert_eq!(
        result.unwrap(),
        pydict! { "ok" => false, "error_code" => "INTERACTIVE_EXPIRED" }
    );
    assert!(!h.core.pending_ops.contains_key(&OpId(701)));
    assert!(h.core.foreground.is_none());
    assert_eq!(h.core.state, before);
}

fn stopping(kind: StopKind, reply: Reply) -> StopOp {
    StopOp {
        id: StopId(91),
        kind,
        epoch: 7,
        waiters: vec![reply],
        started: 5,
        stalled: false,
        already_released: false,
        aborted_op: None,
        post_kind: None,
        from_open: false,
    }
}

fn stopped(closed: bool) -> WorkerStoppedReceipt {
    WorkerStoppedReceipt {
        epoch: 7,
        stop_id: StopId(91),
        ledger: Default::default(),
        unrecorded: vec![],
        wal_error: None,
        handle_closed: closed,
        close_error: (!closed)
            .then(|| sw_pal::PalError::plain(sw_pal::PalErrorKind::Io, "close refused")),
    }
}

#[test]
fn worker_receipt_resumes_pending_auto_login_without_reporting_detached_success() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.pending_auto_login = true;
    h.core.state = SessionState::Recovering;
    h.core.generations.conn_epoch = Some(7);
    h.core.last_error = Some("OLD_ERROR".into());
    let (reply, _) = bounded(1);
    h.core.stop = Some(stopping(StopKind::IoError, reply));
    let response = reply_result(h.core.worker_stopped(stopped(true), 20)).unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(
        response.get("error_code").and_then(PyValue::as_str),
        Some("SESSION_RECOVERING")
    );
    assert_eq!(h.core.state, SessionState::Recovering);
    assert!(h.core.recovering);
    assert!(h.core.last_error.is_none());
    assert!(h.core.stop.is_none());
    assert!(h.core.generations.conn_epoch.is_none());
}

#[test]
fn unsafe_current_bridge_receipt_waits_for_retired_release_deadline() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.generations.conn_epoch = Some(7);
    let (reply, received) = bounded(1);
    h.core.stop = Some(stopping(StopKind::Release, reply));
    h.core.retired_drains.push(RetiredDrain {
        epoch: 6,
        stop_id: StopId(90),
        by_id: "other".into(),
        receipt: RetiredReceipt::Pending,
        custody_token: None,
        release_deadline_rt: None,
        by_id_claim: false,
        safety_observed: false,
        purpose: CustodyWaitPurpose::Close,
    });
    let effects = h.core.worker_stopped(stopped(false), 20);
    assert!(!effects.iter().any(|e| matches!(e, Effect::Reply(_, _))));
    assert!(received.try_recv().is_err(), "未到期限不得提前回覆 release");
    assert!(!h.core.stop.as_ref().unwrap().stalled);
    assert!(!h.core.drain_stalled);
    assert_eq!(h.core.retired_drains.len(), 1);
    assert!(h
        .core
        .deps
        .unconfirmed_closes
        .contains(&h.core.profile.device_by_id));
    assert!(effects
        .iter()
        .any(|e| matches!(e, Effect::Warn(text) if text.contains("close refused"))));
}

#[test]
fn completed_reprobe_after_state_change_answers_current_state_without_applying_outcome() {
    for state in [
        SessionState::Ready,
        SessionState::Flashing,
        SessionState::Recovering,
    ] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.core.state = state;
        h.core.generations.conn_epoch = Some(7);
        h.core.last_error = Some("保留現況".into());
        let (reply, _) = bounded(1);
        h.core.login_run = Some(LoginRun {
            epoch: 7,
            fsm_gen: 2,
            kind: LoginRunKind::Reprobe,
            waiters: vec![(reply, ReprobeWaiter::Attach)],
        });
        let result = reply_result(h.core.login_finished(
            7,
            2,
            crate::login_fsm::LoginOutcome::Failed("LOGIN_PROMPT_TIMEOUT".into()),
            10,
        ))
        .unwrap();
        assert!(h.core.login_run.is_none());
        assert_eq!(h.core.state, state);
        assert_eq!(h.core.last_error.as_deref(), Some("保留現況"));
        let Some(PyValue::Dict(session)) = result.get("session") else {
            panic!("缺少現況 session")
        };
        assert_eq!(
            session.get("state").and_then(PyValue::as_str),
            Some(state.as_str())
        );
        assert_eq!(
            session.get("last_error").and_then(PyValue::as_str),
            Some("保留現況")
        );
        assert!(h.fake_device.take_tx().is_empty());
    }
}

#[test]
fn worker_bind_receipt_without_new_binding_detaches_and_answers_waiter() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.state = SessionState::Recovering;
    h.core.generations.conn_epoch = Some(7);
    h.core.attached_real_path = Some("/fake/old-uart".into());
    let (reply, _) = bounded(1);
    h.core.stop = Some(stopping(StopKind::Bind, reply));
    let result = reply_result(h.core.worker_stopped(stopped(true), 20)).unwrap();
    assert_eq!(h.core.state, SessionState::Detached);
    assert_eq!(h.core.last_error.as_deref(), Some("REBOUND"));
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(true)));
    assert!(h.core.stop.is_none() && h.core.attached_real_path.is_none());
    assert!(h.core.generations.conn_epoch.is_none());
    assert!(h.core.deps.fence.with(|f| f.frozen));
}

#[test]
fn no_worker_release_waits_for_failed_observed_custody_without_replying_success() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.custody_observation = Some(crate::custody::CustodyBarrier::Failed {
        token: Some(88),
        release_deadline: None,
    });
    let (reply, received) = bounded(1);
    let effects = h
        .core
        .finish_stop_without_worker(StopKind::Release, vec![reply], 10);
    assert!(!effects.iter().any(|e| matches!(e, Effect::Reply(_, _))));
    assert!(received.try_recv().is_err());
    assert_eq!(h.core.retired_drains.len(), 1);
    assert_eq!(h.core.retired_drains[0].custody_token, Some(88));
    assert_eq!(h.core.retired_drains[0].receipt, RetiredReceipt::Failed);
    assert_eq!(h.core.pending_open_stop.as_ref().unwrap().waiters.len(), 1);
    assert_ne!(h.core.state, SessionState::Released);
}

#[test]
fn matching_attach_completion_after_state_change_answers_waiters_without_adopting() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.state = SessionState::Recovering;
    h.core.generations.conn_epoch = Some(7);
    h.core.last_error = Some("保留恢復狀態".into());
    let (reply, _) = bounded(1);
    h.core.login_run = Some(LoginRun {
        epoch: 7,
        fsm_gen: 2,
        kind: LoginRunKind::Attach,
        waiters: vec![(reply, ReprobeWaiter::Attach)],
    });
    let result =
        reply_result(
            h.core
                .login_finished(7, 2, crate::login_fsm::LoginOutcome::Ready, 10),
        )
        .unwrap();
    assert!(h.core.login_run.is_none());
    assert_eq!(h.core.state, SessionState::Recovering);
    assert_eq!(h.core.last_error.as_deref(), Some("保留恢復狀態"));
    let Some(PyValue::Dict(session)) = result.get("session") else {
        panic!("等待者應取得現況")
    };
    assert_eq!(
        session.get("state").and_then(PyValue::as_str),
        Some("RECOVERING")
    );
    assert!(h.fake_device.take_tx().is_empty());
}

#[test]
fn foreground_completion_without_pending_entry_still_completes_registry() {
    for (outcome, code) in [
        (
            OpOutcome::CommandResult(pydict! { "ok" => true, "stdout" => "完整結果" }),
            None,
        ),
        (
            OpOutcome::SelfTest(pydict! { "ok" => false, "error_code" => "自測錯誤" }),
            Some("自測錯誤"),
        ),
        (OpOutcome::SendFailed, Some("SEND_FAILED")),
        (
            OpOutcome::Panicked {
                message: "工作者 panic".into(),
            },
            Some("EXCEPTION"),
        ),
        (
            OpOutcome::SendRefused(FenceReject::Frozen),
            Some("SEND_FAILED"),
        ),
    ] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let started = h.start_foreground_command("echo coverage");
        let epoch = h.core.generations.conn_epoch.unwrap();
        h.core.pending_ops.remove(&started.op_id).unwrap();
        h.core.op_finished(started.op_id, epoch, outcome, 10);
        let record = h.reg.get(&started.cmd_id).unwrap();
        assert!(h.reg.is_terminal(&started.cmd_id));
        if let Some(code) = code {
            assert_eq!(
                record.get("error_code").and_then(PyValue::as_str),
                Some(code)
            );
        } else {
            assert_eq!(
                record.get("stdout").and_then(PyValue::as_str),
                Some("完整結果")
            );
            assert_eq!(record.get("status").and_then(PyValue::as_str), Some("done"));
        }
        assert!(h.core.foreground.is_none());
        assert!(h.fake_device.take_tx().is_empty());
    }
}

#[test]
fn interactive_command_completion_maps_panic_refusal_and_failed_send() {
    for (outcome, code) in [
        (
            OpOutcome::Panicked {
                message: "互動工作者 panic".into(),
            },
            "EXCEPTION",
        ),
        (
            OpOutcome::SendRefused(FenceReject::OwnerMismatch),
            "SEND_FAILED",
        ),
        (OpOutcome::SendFailed, "SEND_FAILED"),
    ] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let started = h.start_foreground_command("echo coverage");
        let epoch = h.core.generations.conn_epoch.unwrap();
        h.core.pending_ops.insert(
            started.op_id,
            PendingOp::InteractiveCmd {
                cmd_id: started.cmd_id.clone(),
                result: pydict! { "ok" => true },
                lease_id: "lease-A".into(),
            },
        );
        h.core.lease = Some(InteractiveLease::new(
            "lease-A".into(),
            "agent-A".into(),
            "now".into(),
            60.0,
            0,
            false,
        ));
        h.core.op_finished(started.op_id, epoch, outcome, 10);
        let record = h.reg.get(&started.cmd_id).unwrap();
        assert!(h.reg.is_terminal(&started.cmd_id));
        assert_eq!(
            record.get("error_code").and_then(PyValue::as_str),
            Some(code)
        );
        assert!(
            h.core.lease.is_none(),
            "未完整送出的命令必須關閉自己開的 lease"
        );
        assert!(h.core.foreground.is_none());
    }
}

#[test]
fn attached_self_test_reports_reboot_and_strict_human_lock_without_probe() {
    for human in [false, true] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.core.state = SessionState::Attached;
        h.core.generations.conn_epoch = Some(7);
        h.core.last_error = Some("REBOOTING".into());
        if human {
            h.core.lease = Some(InteractiveLease::new(
                "human-lease".into(),
                "human:client-A".into(),
                "now".into(),
                60.0,
                0,
                false,
            ));
        }
        let ctx = SelfTestCtx {
            device_present: true,
            holder: None,
            by_id_realpath: None,
            vtty_alive: None,
            bridge: None,
            strict_human_lock: human,
            now: 10,
        };
        let result = h
            .core
            .self_test_pre_probe(&ctx)
            .ok()
            .expect("分類無需 probe");
        assert_eq!(
            result.get("classification").and_then(PyValue::as_str),
            Some(if human {
                "HUMAN_INTERACTIVE_ACTIVE"
            } else {
                "REBOOTING"
            })
        );
        assert_eq!(
            result.get("recommended_action").and_then(PyValue::as_str),
            Some(if human {
                "wait_or_detach_console"
            } else {
                "wait_or_console_attach"
            })
        );
        if human {
            assert_eq!(
                result.get("interactive_id").and_then(PyValue::as_str),
                Some("human-lease")
            );
        }
        assert!(h.fake_device.take_tx().is_empty());
    }
}

#[test]
fn stop_without_worker_revokes_only_its_pending_self_test_probe() {
    for owns in [false, true] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        let grant = h.core.new_grant(None);
        let id = grant.op_id;
        let (reply, _) = bounded(1);
        h.core.pending_ops.insert(
            id,
            PendingOp::SelfTest {
                reply,
                probe_len: 4,
                base: SelfTestBase {
                    attached_real_path: None,
                    current_real_path: None,
                    bridge_generation: 0,
                    attached_vtty: None,
                },
                lease_ctx: vec![],
                suspended: None,
                epoch: 0,
                owner_gen: 0,
                fsm_gen: 0,
                evidence_gen: 0,
            },
        );
        h.core.foreground = Some(grant);
        let owner = if owns { id } else { OpId(id.0 + 1) };
        h.core
            .deps
            .fence
            .with(|f| f.self_test_probe_owner = Some(owner));
        let (waiter, _) = bounded(1);
        let result = reply_result(h.core.finish_stop_without_worker(
            StopKind::Clear,
            vec![waiter],
            10,
        ))
        .unwrap();
        assert_eq!(result.get("ok"), Some(&PyValue::Bool(true)));
        assert!(h.core.foreground.is_none());
        assert_eq!(
            h.core.deps.fence.with(|f| f.self_test_probe_owner),
            if owns { None } else { Some(owner) }
        );
        assert!(h.fake_device.take_tx().is_empty());
    }
}

#[test]
fn drain_data_barrier_acknowledges_after_detaching_capture() {
    use crate::capture::{LogFile, LogFs, StdLogFs};

    struct ObservedFile {
        file: Box<dyn LogFile>,
        reply: crossbeam_channel::Receiver<()>,
        dropped: Arc<std::sync::Mutex<Vec<bool>>>,
    }
    impl LogFile for ObservedFile {
        fn append_flush(&mut self, data: &[u8]) -> std::io::Result<()> {
            self.file.append_flush(data)
        }
    }
    impl Drop for ObservedFile {
        fn drop(&mut self) {
            self.dropped.lock().unwrap().push(self.reply.is_empty());
        }
    }
    struct ObservedFs {
        reply: crossbeam_channel::Receiver<()>,
        dropped: Arc<std::sync::Mutex<Vec<bool>>>,
    }
    impl LogFs for ObservedFs {
        fn makedirs(&self, dir: &str) -> std::io::Result<()> {
            StdLogFs.makedirs(dir)
        }
        fn open_append(&self, path: &str) -> std::io::Result<Box<dyn LogFile>> {
            Ok(Box::new(ObservedFile {
                file: StdLogFs.open_append(path)?,
                reply: self.reply.clone(),
                dropped: self.dropped.clone(),
            }))
        }
    }

    let mut h = CoreHarness::new(SHELL_PROFILE);
    let tmp = tempfile::tempdir().unwrap();
    let (reply, received) = bounded(1);
    let dropped = Arc::new(std::sync::Mutex::new(Vec::new()));
    h.core.set_capture_env(crate::capture::CaptureEnv {
        fs: Arc::new(ObservedFs {
            reply: received.clone(),
            dropped: dropped.clone(),
        }),
        default_log_dir: Some(tmp.path().to_string_lossy().into_owned()),
        clock: Some(h.clock.clone()),
    });
    h.to_ready();
    let start = h.core.log_start(0).unwrap();
    assert_eq!(start["ok"], PyValue::Bool(true));
    let path = h.core.log_capture.as_ref().unwrap().log_path.clone();
    h.rx(b"before\n");
    // RX reader 的 capture 寫入與 data lane 分離，使用同一 observer 驗證停止邊界。
    h.core.capture_observer.write_rx(b"before\n");
    assert_eq!(std::fs::read(&path).unwrap(), b"before\n");
    assert!(dropped.lock().unwrap().is_empty());
    h.core.dispatch_event(
        MailboxItem::Control(ControlEvent::DrainDataBarrier {
            reply,
            epoch: 7,
            rx_seq: 0,
            expired: Arc::new(crate::mailbox::DrainExpiry::new()),
        }),
        10,
        false,
    );
    // 在解除當下觀察通道，不依賴 dispatch 返回後的執行緒排程。
    assert_eq!(*dropped.lock().unwrap(), vec![true]);
    assert_eq!(received.try_recv(), Ok(()));
    assert!(received.is_empty());
    assert_eq!(h.core.now_cache, 10);
    assert!(h.core.log_capture.is_none());
    h.rx(b"after\n");
    h.core.capture_observer.write_rx(b"after\n");
    assert_eq!(std::fs::read(&path).unwrap(), b"before\n");
    assert!(h.fake_device.take_tx().is_empty());
}

#[test]
fn locked_reprobe_keeps_bootloader_lock_after_credentials_failure() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.state = SessionState::Attached;
    h.core.generations.conn_epoch = Some(7);
    h.core.last_error = Some("BOOTLOADER_STUCK".into());
    h.core.bootloader_lock = Some(BootloaderLock {
        epoch: 7,
        scan_from: 0,
        detail: Some("matched_prompt=loader>".into()),
    });
    let (reply, _) = bounded(1);
    h.core.login_run = Some(LoginRun {
        epoch: 7,
        fsm_gen: 2,
        kind: LoginRunKind::Reprobe,
        waiters: vec![(reply, ReprobeWaiter::Attach)],
    });
    let response = reply_result(h.core.login_finished(
        7,
        2,
        crate::login_fsm::LoginOutcome::CredentialsUnresolved {
            reason: "env_file_missing".into(),
            env_file: "missing.env".into(),
        },
        10,
    ))
    .unwrap();
    assert_eq!(
        response.get("last_error").and_then(PyValue::as_str),
        Some("BOOTLOADER_STUCK")
    );
    assert!(h.core.bootloader_locked());
    assert_eq!(
        h.core.last_error_detail.as_deref(),
        Some("matched_prompt=loader>")
    );
    assert!(h.core.login_run.is_none());
    assert!(h.fake_device.take_tx().is_empty());
}

#[test]
fn stalled_attached_transport_respects_quiet_and_busy_classification_priority() {
    let now = 70_000_000_000;
    for (mode, expected) in [
        ("idle", "TRANSPORT_STALL"),
        ("quiet", "AUTOBOOT_QUIET"),
        ("foreground", "SESSION_BUSY"),
        ("lease", "SESSION_INTERACTIVE_BUSY"),
    ] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.core.state = SessionState::Attached;
        h.core.generations.conn_epoch = Some(7);
        let rx = &h.core.deps.rx;
        rx.start_transport_monitoring(7);
        rx.observe_passive_rx(1, 7);
        let started = rx.begin_passive_tx(7).unwrap();
        rx.finish_passive_tx(started, 1, false, false, 2);
        match mode {
            "quiet" => h.core.quiet.boot_quiet_until = now + 1,
            "foreground" => h.core.foreground = Some(h.core.new_grant(None)),
            "lease" => {
                h.core.lease = Some(InteractiveLease::new(
                    "agent-lease".into(),
                    "agent:A".into(),
                    "now".into(),
                    600.0,
                    now,
                    false,
                ))
            }
            _ => {}
        }
        let ctx = SelfTestCtx {
            device_present: true,
            holder: None,
            by_id_realpath: None,
            vtty_alive: None,
            bridge: None,
            strict_human_lock: false,
            now,
        };
        let result = h
            .core
            .self_test_pre_probe(&ctx)
            .ok()
            .expect("被動分類不送 probe");
        assert_eq!(
            result.get("classification").and_then(PyValue::as_str),
            Some(expected),
            "{mode}"
        );
        assert_eq!(
            result.get("recommended_action").and_then(PyValue::as_str),
            Some(if mode == "idle" {
                "check_host_transport"
            } else {
                "wait"
            })
        );
        if mode == "idle" {
            assert!(
                matches!(result.get("transport_health"), Some(PyValue::Dict(health)) if health.get("status").and_then(PyValue::as_str) == Some("stall_suspected"))
            );
        }
        assert!(h.fake_device.take_tx().is_empty());
    }
}

#[test]
fn side_completion_answers_open_and_removes_empty_side_slot_without_touching_foreground() {
    for pending in [true, false] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let foreground = h.start_foreground_command("echo retained");
        let grant = h.core.new_grant(None);
        let id = grant.op_id;
        let epoch = grant.epoch;
        h.core.side_ops.insert(id, grant);
        let (reply, _) = bounded(1);
        let expected = pydict! { "ok" => true, "interactive_id" => "side-open" };
        if pending {
            h.core.pending_ops.insert(
                id,
                PendingOp::InteractiveOpen {
                    reply,
                    result: expected.clone(),
                },
            );
        }
        let effects = h
            .core
            .op_finished(id, epoch, OpOutcome::Sent { bytes: 3 }, 10);
        if pending {
            assert_eq!(reply_result(effects).unwrap(), expected);
        } else {
            assert!(!effects.iter().any(|fx| matches!(fx, Effect::Reply(_, _))));
        }
        assert!(!h.core.side_ops.contains_key(&id));
        assert!(!h.core.pending_ops.contains_key(&id));
        assert_eq!(h.core.foreground.as_ref().unwrap().op_id, foreground.op_id);
        assert!(!h.reg.is_terminal(&foreground.cmd_id));
    }
}

#[test]
fn foreground_recover_completion_returns_result_and_releases_slot() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let grant = h.core.new_grant(None);
    let id = grant.op_id;
    let epoch = grant.epoch;
    let (reply, _) = bounded(1);
    h.core.pending_ops.insert(id, PendingOp::Recover { reply });
    h.core.foreground = Some(grant);
    let expected = pydict! { "ok" => true, "stdout" => "recovered" };
    let effects = h
        .core
        .op_finished(id, epoch, OpOutcome::CommandResult(expected.clone()), 10);
    assert_eq!(reply_result(effects).unwrap(), expected);
    assert!(h.core.foreground.is_none());
    assert!(!h.core.pending_ops.contains_key(&id));
    assert_eq!(h.core.state, SessionState::Ready);
    assert!(h.fake_device.take_tx().is_empty());
}

#[test]
fn reprobe_exception_restarts_second_waiter_and_replaced_run_is_untouched() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.state = SessionState::Attached;
    h.core.generations.conn_epoch = Some(7);
    h.core.last_error = Some("preserved".into());
    let (a, a_received) = bounded(1);
    let (b, b_received) = bounded(1);
    h.core.login_run = Some(LoginRun {
        epoch: 7,
        fsm_gen: 3,
        kind: LoginRunKind::Reprobe,
        waiters: vec![(a, ReprobeWaiter::Attach), (b, ReprobeWaiter::Attach)],
    });
    let stale = h
        .core
        .login_finished(7, 2, crate::login_fsm::LoginOutcome::Ready, 10);
    assert!(stale.is_empty());
    assert_eq!(h.core.login_run.as_ref().unwrap().waiters.len(), 2);
    let effects = h.core.login_finished(
        7,
        3,
        crate::login_fsm::LoginOutcome::Raised {
            exc: "OSError".into(),
            message: "probe refused".into(),
        },
        10,
    );
    let mut starts = Vec::new();
    for effect in effects {
        match effect {
            Effect::Reply(reply, result) => reply.try_send(result).unwrap(),
            Effect::StartLogin { epoch, fsm_gen, .. } => starts.push((epoch, fsm_gen)),
            _ => {}
        }
    }
    assert_eq!(
        a_received.try_recv().unwrap().unwrap_err().message,
        "probe refused"
    );
    assert!(b_received.is_empty(), "第二位等待者必須等新一輪探測");
    assert_eq!(starts.len(), 1, "必須恰好派送一筆新的登入工作");
    let (epoch, generation) = starts[0];
    assert_ne!((epoch, generation), (7, 3));
    let run = h.core.login_run.as_ref().expect("其餘等待者重新探測");
    assert_eq!(run.waiters.len(), 1);
    assert_eq!((epoch, generation), (run.epoch, run.fsm_gen));
    assert_eq!(h.core.state, SessionState::Attached);
    assert_eq!(h.core.last_error.as_deref(), Some("preserved"));
    let completed = h.core.login_finished(
        epoch,
        generation,
        crate::login_fsm::LoginOutcome::Ready,
        11,
    );
    for effect in completed {
        if let Effect::Reply(reply, result) = effect {
            reply.try_send(result).unwrap();
        }
    }
    let result = b_received.try_recv().unwrap().unwrap();
    assert_eq!(result["ok"], PyValue::Bool(true));
    assert!(a_received.is_empty(), "第一位等待者不可再收到成功");
    assert!(b_received.is_empty(), "第二位等待者只能收到一次成功");
    assert!(h.core.login_run.is_none());
    assert_eq!(h.core.state, SessionState::Ready);
    assert!(h.fake_device.take_tx().is_empty());
}

#[test]
fn dispatched_worker_timeout_answers_release_once_and_keeps_stop_until_receipt() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.state = SessionState::Recovering;
    h.core.generations.conn_epoch = Some(7);
    let (reply, _) = bounded(1);
    h.core.stop = Some(stopping(StopKind::Release, reply));
    let event = || {
        MailboxItem::Control(ControlEvent::WorkerDrainTimeout {
            epoch: 7,
            stop_id: StopId(91),
        })
    };
    let result = reply_result(h.core.dispatch_event(event(), 20, false).0).unwrap();
    assert_eq!(result["ok"], PyValue::Bool(false));
    assert_eq!(result["error_code"].as_str(), Some("DRAIN_STALLED"));
    assert!(h.core.stop.as_ref().unwrap().stalled);
    assert!(h.core.stop.as_ref().unwrap().waiters.is_empty());
    assert!(h.core.drain_stalled);
    assert_eq!(h.core.state, SessionState::Recovering);
    let repeated = h.core.dispatch_event(event(), 21, false).0;
    assert!(!repeated.iter().any(|fx| matches!(fx, Effect::Reply(_, _))));
    assert!(h.core.stop.is_some());
    assert!(h.fake_device.take_tx().is_empty());
}

/// 整理被固定屏障擋住時，reader 閘門必須已解除；既有 cursor 仍可讀。
#[test]
fn capture_compaction_releases_reader_gate_before_moving_slots() {
    use std::sync::{Arc, Barrier};
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.create_background_capture("compact-gate", 0);
    h.core.background_cmd_ids.push("compact-gate".into());
    h.core.capture_rx("active-marker", 17, 0);
    assert_eq!(h.core.background["compact-gate"].last_seq, 17);
    assert!(format!("{:?}", h.core.background["compact-gate"].result_checked(0, 1).unwrap()).contains("active-marker"));
    let cap = h.core.background.get_mut("compact-gate").unwrap();
    for _ in 0..8193 { cap.add_chunk("中", 8192); }
    cap.mark_terminal(0, None, 0);
    let before = cap.result_checked(7, 3).unwrap();
    let shared = cap.chunks.shared_for_test();
    let cursor_before = shared.read(7, 3).unwrap();
    let counts = (cap.total_bytes, cap.dropped_chunks, cap.last_seq);
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let (a, b) = (entered.clone(), release.clone());
    cap.chunks.set_compact_hook_for_test(Arc::new(move || { a.wait(); b.wait(); }));
    let rx = h.core.deps.rx.clone();
    let worker = std::thread::spawn(move || {
        h.core.finalize_due_background_captures(3_000_000_000, false);
        h
    });
    entered.wait();
    // 與 reader 共用同一個 finalizing 閘門，成功取得後發布下一筆 RX。
    let published = rx.reader_gate_open_for_test()
        && rx.with_reader_quiescent_for_test(std::time::Duration::from_secs(30), |_| {
            rx.append(b"late", 3_000_000_001, 0, 1);
        }).is_some();
    let cursor_during = shared.read(7, 3).unwrap();
    release.wait();
    let mut h = worker.join().unwrap();
    assert!(published, "索引整理不可封住下一筆 RX");
    assert_eq!(cursor_during, cursor_before, "整理屏障中既有 cursor 仍可讀");
    h.core.capture_rx("late", 1, 3_000_000_001);
    let cap = h.core.background.get("compact-gate").unwrap();
    assert_eq!(cap.status, "done");
    assert_eq!(cap.result_checked(7, 3).unwrap(), before.map(|mut d| {
        d.insert("status".into(), PyValue::from("done")); d
    }));
    assert_eq!((cap.total_bytes, cap.dropped_chunks, cap.last_seq), counts, "終態後 RX 不得再改內容或淘汰數");
}

/// 第二份搬移停住時，其他 session 必須已能依建立順序淘汰第一份終態。
#[test]
fn batch_capture_status_is_global_before_second_index_moves() {
    use std::sync::{Arc, Barrier};
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let index = h.core.deps.bg_index.clone();
    for id in ["old-a", "moving-b"] {
        h.core.create_background_capture(id, 0);
        let cap = h.core.background.get_mut(id).unwrap();
        cap.created_at = format!("00-{id}");
        for _ in 0..8193 { cap.add_chunk("中", 8192); }
        cap.mark_terminal(0, None, 0);
    }
    index.register("done-c", "COM-other", "zz-c");
    index.set_active("done-c", false);
    for n in 3..crate::capture::BG_CAPTURE_MAX_COUNT {
        index.register(&format!("active-{n}"), "COM-other", "zz");
    }
    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let (a, b) = (entered.clone(), release.clone());
    h.core.background.get_mut("moving-b").unwrap().chunks
        .set_compact_hook_for_test(Arc::new(move || { a.wait(); b.wait(); }));
    let worker = std::thread::spawn(move || {
        h.core.finalize_due_background_captures(3_000_000_000, false);
    });
    entered.wait();
    let victims = index.register("new-65", "COM-other", "zzz");
    release.wait();
    worker.join().unwrap();
    assert_eq!(victims, vec![("COM0".to_string(), "old-a".to_string())]);
    assert_eq!(index.active_for_test("done-c"), Some(false));
}

/// 水位尚未派送完時只能標記 pending，不得掃表或等待其他 session 的全域鎖。
#[test]
fn pending_capture_finalize_does_not_wait_for_global_index() {
    use std::time::Duration;
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.create_background_capture("pending", 0);
    h.core.background.get_mut("pending").unwrap().mark_terminal(0, None, 0);
    h.core.deps.rx.append(b"in-flight", 1, 0, 1);
    let index = h.core.deps.bg_index.clone();
    let (entered, locked) = bounded(1);
    let (release, released) = bounded(1);
    let holder = std::thread::spawn(move || index.with_lock_for_test(|| {
        entered.send(()).unwrap(); released.recv().unwrap();
    }));
    locked.recv().unwrap();
    let (finished, done) = bounded(1);
    let worker = std::thread::spawn(move || {
        h.core.finalize_due_background_captures(3_000_000_000, false);
        finished.send(h.core.capture_finalize_pending).unwrap();
    });
    let result = done.recv_timeout(Duration::from_secs(2));
    release.send(()).unwrap();
    holder.join().unwrap(); worker.join().unwrap();
    assert_eq!(result, Ok(true), "封口重試不可碰全域索引鎖");
}
