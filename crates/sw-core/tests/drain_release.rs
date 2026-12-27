#![cfg(feature = "test-fakes")]

mod support;

use std::time::Duration;

use crossbeam_channel::bounded;
use support::*;
use sw_core::drain::{StopId, WorkerStoppedReceipt};
use sw_core::login_fsm::{LoginOutcome, LoginPlan};
use sw_core::mailbox::{ControlEvent, DetachReason, MailboxItem, OpenFailure, TimerEvent};
use sw_core::op_runner::{OpOutcome, OpSpec};
use sw_core::session_core::{Effect, SessionRequest, SessionState};
use sw_core::tx_writer::{EvidenceGap, OpId, TxLedger, TxOpLedger};
use sw_pal::traits::{Clock, HolderReport, HolderScanStatus, PalError};
use sw_proto::pyjson::{dumps, PyDict, PyValue, RPC_WIRE};

fn release() -> SessionRequest {
    SessionRequest::Release {
        source: "cli".into(),
        reason: PyValue::Null,
    }
}

const SELF_TEST_PROFILE: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    ready_probe: 'echo __READY__${nonce}'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: t, act_no: 1, alias: t+1, device_by_id: /s/by-id/usb-A}\n";

fn wp510r_i24_barrier(phase: sw_core::custody::CustodyPhaseSnapshot) -> sw_core::custody::CustodyBarrier {
    sw_core::custody::CustodyBarrier::Pending(sw_core::custody::CustodySnapshot {
        token: 424,
        real_path: REAL_PATH.into(),
        owner: sw_core::custody::CustodyOwner::Session { actor: sw_core::custody::ActorId::for_test(24) },
        phase,
        cancel: None,
        release_deadline: None,
        watchers: Vec::new(),
    })
}

fn wp510r_i24_closing() -> sw_core::custody::CustodyBarrier {
    wp510r_i24_barrier(sw_core::custody::CustodyPhaseSnapshot::Closing { job: "watcher".into() })
}

fn wp510r_i24_terminal(h: &mut CoreHarness) {
    h.custody_observation = None;
    h.feed(ControlEvent::CustodyTerminal { token: 424, closed: true, error: None });
}

/// 安全網不得因帳本 owner 相同、尚無本地 waits、或 phase 不是 Closing 而放行成功。
#[test]
fn wp510r_i24_safety_release_all_nonterminal_phases() {
    use sw_core::custody::{ActorId, CustodyPhaseSnapshot as Phase, CustodyTaker};
    let phases = vec![
        Phase::Opening { taker: CustodyTaker::OpenJob { actor: ActorId::for_test(24) } },
        Phase::Held,
        Phase::Taken { taker: CustodyTaker::OpenJob { actor: ActorId::for_test(24) } },
        Phase::Bridged { epoch: 77, worker_in_ledger: true },
        Phase::Bridged { epoch: 77, worker_in_ledger: false },
        Phase::BridgeDraining { epoch: 77, stop_id: StopId(9) },
        Phase::Closing { job: "watcher".into() },
    ];
    for released in [false, true] {
        for phase in &phases {
            let mut h = CoreHarness::new(SHELL_PROFILE);
            if released { h.core.init_released(Some("cli".into()), Some("old".into()), PyValue::Null); }
            h.custody_observation = Some(wp510r_i24_barrier(phase.clone()));
            let (rx, _) = h.rpc_deferred(release());
            assert!(rx.try_recv().is_err(), "尚未終態不得成功：released={released}, phase={phase:?}");
            assert!(h.state_store.last_released().is_empty(), "未關閉前不落盤");
            let poll = h.advance(Duration::from_millis(600));
            assert!(poll.iter().any(|e| matches!(e, Effect::PollCustody { tokens } if tokens == &[424])), "補收必須查同一 token");
            // 假的成功提示不能越過仍未終態的帳本。
            h.feed(ControlEvent::CustodyTerminal { token: 424, closed: true, error: None });
            assert!(rx.try_recv().is_err(), "通知不是關閉證據：{phase:?}");
            wp510r_i24_terminal(&mut h);
            assert_eq!(rx.try_recv().unwrap().unwrap().get("ok"), Some(&PyValue::Bool(true)));
        }
    }
}

#[test]
fn wp510r_i24_safety_release_own_bridge_receipt_is_not_ledger_terminal() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.custody_observation = Some(wp510r_i24_closing());
    h.receipt(epoch, stop).handle_closed(true).feed();
    assert!(rx.try_recv().is_err(), "自身 bridge 回條不能代替帳本回條");
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    assert!(h.state_store.last_released().is_empty());
    wp510r_i24_terminal(&mut h);
    assert_eq!(rx.try_recv().unwrap().unwrap().get("ok"), Some(&PyValue::Bool(true)));
}

#[test]
fn wp510r_i24_safety_release_final_persist_reply_rechecks_ledger() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.defer_state_commits();
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).handle_closed(true).feed();
    h.custody_observation = Some(wp510r_i24_closing());
    let commit = h.pending_state_commit_ids()[0];
    h.complete_state_commit(commit);
    assert!(rx.try_recv().is_err(), "持久化成功也要重新檢查帳本");
    wp510r_i24_terminal(&mut h);
    for commit in h.pending_state_commit_ids() { h.complete_state_commit(commit); }
    let result = rx.try_recv().unwrap().unwrap();
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(true)));
    assert!(result.get("already_released").is_none(), "保留原本第一次 release 的回覆形狀");
}

#[test]
fn wp510r_i24_safety_attach_open_failure_waits_ledger_terminal() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.init_released(Some("cli".into()), Some("old".into()), PyValue::Null);
    h.attach_device();
    let (rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    h.custody_observation = Some(wp510r_i24_closing());
    h.feed(ControlEvent::BridgeOpened { epoch_hint: 0, result: Err(OpenFailure::NotFound) });
    assert!(rx.try_recv().is_err(), "開埠失敗不能推定其他關閉已完成");
    wp510r_i24_terminal(&mut h);
    session_error(&rx.try_recv().unwrap().unwrap(), "DEVICE_NOT_PRESENT");
}

#[test]
fn wp510r_i24_safety_attach_already_attached_success_waits_ledger_terminal() {
    for bridged in [false, true] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        h.custody_observation = Some(if bridged {
            wp510r_i24_barrier(sw_core::custody::CustodyPhaseSnapshot::Bridged { epoch: h.epoch(), worker_in_ledger: true })
        } else { wp510r_i24_closing() });
        let (rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
        assert!(rx.try_recv().is_err(), "現有 bridge／相同 epoch 不表示已確認接手或已關閉");
        wp510r_i24_terminal(&mut h);
        assert_eq!(rx.try_recv().unwrap().unwrap().get("ok"), Some(&PyValue::Bool(true)));
    }
}

#[test]
fn wp510r_i24_safety_unknown_terminal_never_releases_success() {
    for token in [Some(424), None] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.core.init_released(Some("cli".into()), Some("old".into()), PyValue::Null);
        h.custody_observation = Some(sw_core::custody::CustodyBarrier::Failed { token, release_deadline: None });
        let (rx, _) = h.rpc_deferred(release());
        assert!(rx.try_recv().is_err(), "T-1 仍等首次期限");
        h.advance(Duration::from_secs(4));
        session_error(&rx.try_recv().unwrap().unwrap(), "DRAIN_STALLED");
        let (again, _) = h.rpc_deferred(release());
        session_error(&again.try_recv().unwrap().unwrap(), "DRAIN_STALLED");
        assert!(h.state_store.last_released().is_empty());
    }
}

#[test]
fn wp510r_i24_safety_failed_terminal_rejects_deferred_attach_success() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.custody_observation = Some(wp510r_i24_closing());
    let (rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    assert!(rx.try_recv().is_err());
    h.custody_observation = Some(sw_core::custody::CustodyBarrier::Failed { token: Some(424), release_deadline: None });
    h.feed(ControlEvent::CustodyTerminal { token: 424, closed: false, error: Some("unknown close".into()) });
    session_error(&rx.try_recv().unwrap().unwrap(), "SESSION_RECOVERING");
    assert!(h.unconfirmed.contains(DEVICE_BY_ID), "失敗終態永久保留");
}

#[test]
fn wp510r_i24_safety_attach_commit_release_transfers_to_own_stop_receipt() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.init_released(Some("cli".into()), Some("old".into()), PyValue::Null);
    h.attach_device();
    h.defer_state_commits();
    let (attached, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    h.bridge_ok();
    let commit = h.pending_state_commit_ids()[0];
    // bridge_ok 已配置 epoch，但 commit 完成前尚未 AdoptBridge。
    let epoch = h.epochs.next() - 1;
    h.custody_observation = Some(wp510r_i24_barrier(sw_core::custody::CustodyPhaseSnapshot::Bridged { epoch, worker_in_ledger: true }));
    let (released, _) = h.rpc_deferred(release());
    h.complete_state_commit(commit);
    let (drain_epoch, stop) = h.pending_stop();
    assert_eq!(drain_epoch, epoch);
    assert!(h.fence.with(|f| f.retired_drains_pending), "RELEASED 上的自身 StopOp 也必須讓 manager shutdown 等待");
    assert!(released.try_recv().is_err(), "commit 並非關閉回條");
    // executor 已配對接手；真正的關閉義務現在屬於自身 StopOp。
    h.custody_observation = None;
    h.receipt(epoch, stop).handle_closed(true).feed();
    for commit in h.pending_state_commit_ids() { h.complete_state_commit(commit); }
    assert_eq!(released.try_recv().expect("配對自身回條即完成，不等 token 的假關閉").unwrap().get("ok"), Some(&PyValue::Bool(true)));
    session_error(&attached.try_recv().unwrap().unwrap(), "SESSION_RECOVERING");
    assert!(!h.fence.with(|f| f.retired_drains_pending), "配對回條收斂後才解除 shutdown 屏障");
}

/// P8-5f67955-1：純觀察不能變成取消；開埠中各階段的重複 attach 都保留正常接手。
#[test]
fn wp510r_i24_observer_attach_preserves_open_across_nonterminal_phases() {
    use sw_core::custody::{ActorId, CustodyPhaseSnapshot as Phase, CustodyTaker};
    for phase in [
        Phase::Opening { taker: CustodyTaker::OpenJob { actor: ActorId::for_test(24) } },
        Phase::Taken { taker: CustodyTaker::OpenJob { actor: ActorId::for_test(24) } },
        Phase::Bridged { epoch: 1, worker_in_ledger: true },
    ] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.attach_device();
        h.custody_observation = Some(wp510r_i24_barrier(phase));
        let (reply, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
        assert!(reply.try_recv().is_err(), "尚未確認接手時仍須等待");
        let poll = h.advance(Duration::from_millis(600));
        assert!(poll.iter().any(|e| matches!(e, Effect::PollCustody { tokens } if tokens == &[424])));
        h.custody_observation = None;
        h.feed(ControlEvent::Tick);
        assert!(reply.try_recv().is_err(), "未查帳本的事件不能解除觀察等待");
        h.custody_observation = Some(wp510r_i24_barrier(Phase::Bridged { epoch: 1, worker_in_ledger: true }));
        let effects = h.bridge_ok();
        assert!(!effects.iter().any(|e| matches!(e, Effect::BeginDrain { .. })), "純等待不得排空有效 bridge");
        assert_eq!(h.core.generations().conn_epoch, Some(1), "正常接手原 bridge");
        assert!(reply.try_recv().is_err(), "效果尚未確認接手時不回覆");
        wp510r_i24_terminal(&mut h);
        assert_eq!(reply.try_recv().expect("接手確認後解除觀察等待").unwrap().get("ok"), Some(&PyValue::Bool(true)));
        assert!(!h.fence.with(|f| f.retired_drains_pending), "純觀察不留下關閉義務");
    }
}

fn session_error(response: &PyDict, code: &str) {
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(response.get("error_code"), Some(&PyValue::from(code)));
}

fn nested_session_state(response: &PyDict) -> PyValue {
    match response.get("session") {
        Some(PyValue::Dict(session)) => session["state"].clone(),
        other => panic!("回應缺少 session dict：{other:?}"),
    }
}

fn holder(pids: Vec<u32>, holder_unknown: bool) -> HolderReport {
    HolderReport {
        pids,
        holder_unknown,
        status: HolderScanStatus::Ok,
    }
}

#[test]
fn release_waits_for_receipt_then_persists_and_maps_bc03() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let cmd = h.start_foreground_command("sleep 20");
    let (rx, _) = h.rpc_deferred(release());
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    assert!(
        h.fence
            .with(|state| state.frozen && state.active_epoch.is_none())
    );
    assert!(rx.try_recv().is_err(), "收到關閉回條前不得回覆");
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop)
        .confirmed(cmd.op_id, 4)
        .handle_closed(true)
        .feed();
    let response = rx.try_recv().unwrap().unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(response.get("aborted_cmd"), Some(&PyValue::Bool(true)));
    let record = h.reg.get(&cmd.cmd_id).unwrap();
    assert_eq!(record.get("status"), Some(&PyValue::from("error")));
    assert_eq!(
        record.get("error_code"),
        Some(&PyValue::from("COMMAND_ABORTED_IN_FLIGHT"))
    );
    let meta = h
        .wal_meta_events()
        .into_iter()
        .find(|row| row.get("event") == Some(&PyValue::from("command_aborted_in_flight")))
        .unwrap();
    assert_eq!(meta.get("confirmed_tx_bytes"), Some(&PyValue::from(4)));
    assert_eq!(meta.get("tx_outcome"), Some(&PyValue::from("partial")));
    assert!(h.state_store.last_released().contains_key("t:COM0"));
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
}

#[test]
fn drain_timeout_marks_stalled_and_late_receipt_completes() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.advance(Duration::from_millis(3001));
    let response = rx.try_recv().unwrap().unwrap();
    assert_eq!(
        response.0.keys().map(String::as_str).collect::<Vec<_>>(),
        vec![
            "ok",
            "error_code",
            "drain_stalled",
            "drain_timeout_epoch",
            "session"
        ]
    );
    session_error(&response, "DRAIN_STALLED");
    assert_eq!(response.get("drain_stalled"), Some(&PyValue::Bool(true)));
    assert_eq!(response.get("drain_timeout_epoch"), Some(&PyValue::from(1)));
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    let again = h.rpc(release()).unwrap();
    session_error(&again, "DRAIN_STALLED");
    let attach = h
        .rpc(SessionRequest::DeviceAttach { force: false })
        .unwrap();
    session_error(&attach, "SESSION_RECOVERING");
    h.receipt(epoch, stop).handle_closed(true).feed();
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(false));
    assert_eq!(h.public()["drain_timeout_epoch"], PyValue::from(1));
    assert_eq!(
        h.rpc(release()).unwrap()["already_released"],
        PyValue::Bool(true)
    );
}

#[test]
fn release_success_response_shape() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.feed(ControlEvent::ConsoleCountChanged { count: 1 });
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let response = rx.try_recv().unwrap().unwrap();
    assert_eq!(
        response.0.keys().map(String::as_str).collect::<Vec<_>>(),
        vec!["ok", "session", "closed_consoles", "aborted_cmd"]
    );
    assert_eq!(response["closed_consoles"], PyValue::from(1));
    assert_eq!(response["aborted_cmd"], PyValue::Bool(false));
    assert_eq!(nested_session_state(&response), PyValue::from("RELEASED"));
}

#[test]
fn release_flushes_accepted_with_flushed_by_recovery() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let running = h.start_foreground_command("sleep 20");
    let mut queued = Vec::new();
    for index in 0..3 {
        let response = h
            .rpc(SessionRequest::Submit(agent_submit(&format!(
                "echo {index}"
            ))))
            .unwrap();
        queued.push(response["cmd_id"].as_str().unwrap().to_string());
    }
    let (_rx, _) = h.rpc_deferred(release());
    for cmd_id in queued {
        let row = h.reg.get(&cmd_id).unwrap();
        assert_eq!(row["status"], PyValue::from("error"));
        assert_eq!(row["error_code"], PyValue::from("FLUSHED_BY_RECOVERY"));
    }
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).confirmed(running.op_id, 0).feed();
}

fn recover_grant(effects: &[Effect]) -> sw_core::session_core::OpGrant {
    effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartOp {
                grant,
                spec: OpSpec::Recover { .. },
            } => Some(grant.clone()),
            _ => None,
        })
        .expect("READY recover 應產生獨立 Recover op")
}

fn command_grants(effects: &[Effect]) -> Vec<sw_core::session_core::OpGrant> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::StartOp {
                grant,
                spec: OpSpec::Command(_),
            } => Some(grant.clone()),
            _ => None,
        })
        .collect()
}

fn queued_recovery_commands(h: &mut CoreHarness) -> Vec<String> {
    let mut ids = Vec::new();
    for index in 0..5 {
        let (response, effects) = h.rpc_full(SessionRequest::Submit(agent_submit(&format!(
            "echo q{index}"
        ))));
        let response = response.expect("佇列命令應受理");
        assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)));
        let cmd_id = response["cmd_id"].as_str().unwrap().to_string();
        assert!(command_grants(&effects).is_empty(), "前景忙碌時不可出列");
        assert_eq!(
            h.reg.get(&cmd_id).unwrap()["status"],
            PyValue::from("accepted"),
            "{cmd_id} 應保持 accepted"
        );
        ids.push(cmd_id);
    }
    ids
}

fn assert_recovery_flushed(h: &CoreHarness, ids: &[String]) {
    for id in ids {
        let row = h.reg.get(id).unwrap();
        assert_eq!(row["status"], PyValue::from("error"), "{id}: {row:?}");
        assert_eq!(
            row["error_code"],
            PyValue::from("FLUSHED_BY_RECOVERY"),
            "{id}: {row:?}"
        );
    }
}

fn assert_recovery_commands_not_transmitted(h: &CoreHarness) {
    let tx = h.tx_order();
    for index in 0..5 {
        let expected = format!("echo q{index}\n").into_bytes();
        assert!(
            !tx.iter().any(|(class, payload)| {
                class == &sw_core::tx_writer::TxClass::Command && payload == &expected
            }),
            "q{index} 不得有 TX effect"
        );
    }
}

#[test]
fn ready_recover_flushes_queue_before_foreground_finished_dispatches() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let foreground = h.start_foreground_command("sleep 30");
    let queued = queued_recovery_commands(&mut h);
    let (recover_reply, effects) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 60.0,
        force: false,
    });
    let recover = recover_grant(&effects);

    // 先讓前景 OpFinished 到達；Recover 尚在途時，任何 queued 命令都不能產生 StartOp。
    let effects = h.feed(ControlEvent::OpFinished {
        op_id: foreground.op_id,
        epoch: h.epoch(),
        outcome: OpOutcome::CommandResult(sw_proto::pydict! { "ok" => true, "stdout" => "" }),
        after_rx_seq: None,
    });
    assert!(
        command_grants(&effects).is_empty(),
        "Recover 在途時前景結束不得取出 q0"
    );
    assert_eq!(
        h.reg.get(&queued[0]).unwrap()["status"],
        PyValue::from("accepted"),
        "q0 必須仍保持 accepted"
    );

    let effects = h.feed(ControlEvent::OpFinished {
        op_id: recover.op_id,
        epoch: recover.epoch,
        outcome: OpOutcome::Recovered {
            key: "CTRL_C",
            stdout: String::new(),
            last_rx_wal_seq: None,
        },
        after_rx_seq: None,
    });
    assert!(command_grants(&effects).is_empty(), "Recovered 先 flush 再派送");
    assert_recovery_flushed(&h, &queued);
    assert_recovery_commands_not_transmitted(&h);
    let reply = recover_reply.try_recv().unwrap().unwrap();
    assert_eq!(
        reply.get("error_code"),
        Some(&PyValue::from("PROMPT_TIMEOUT_RECOVERED"))
    );

    let (echo_reply, effects) = h.rpc_full(SessionRequest::Submit(agent_submit("echo ok")));
    let echo_id = echo_reply.unwrap()["cmd_id"].as_str().unwrap().to_string();
    assert_eq!(
        command_grants(&effects)
            .iter()
            .map(|grant| grant.cmd_id.as_deref().unwrap())
            .collect::<Vec<_>>(),
        vec![echo_id.as_str()],
        "recover 完成後新命令仍應派送"
    );
}

#[test]
fn ready_recover_flushes_queue_when_recover_finishes_before_foreground() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let foreground = h.start_foreground_command("sleep 30");
    let queued = queued_recovery_commands(&mut h);
    let (recover_reply, effects) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 60.0,
        force: false,
    });
    let recover = recover_grant(&effects);

    let effects = h.feed(ControlEvent::OpFinished {
        op_id: recover.op_id,
        epoch: recover.epoch,
        outcome: OpOutcome::Recovered {
            key: "CTRL_C",
            stdout: String::new(),
            last_rx_wal_seq: None,
        },
        after_rx_seq: None,
    });
    assert!(command_grants(&effects).is_empty(), "前景槽仍忙碌");
    assert_recovery_flushed(&h, &queued);
    assert_recovery_commands_not_transmitted(&h);
    assert_eq!(
        recover_reply.try_recv().unwrap().unwrap()["error_code"],
        PyValue::from("PROMPT_TIMEOUT_RECOVERED")
    );

    let effects = h.feed(ControlEvent::OpFinished {
        op_id: foreground.op_id,
        epoch: h.epoch(),
        outcome: OpOutcome::CommandResult(sw_proto::pydict! { "ok" => true, "stdout" => "" }),
        after_rx_seq: None,
    });
    assert!(command_grants(&effects).is_empty());
    assert_recovery_flushed(&h, &queued);
}

#[test]
fn ready_recover_error_releases_queue_and_dispatches_each_command_once() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let foreground = h.start_foreground_command("sleep 30");
    let queued = queued_recovery_commands(&mut h);
    let (recover_reply, effects) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 60.0,
        force: false,
    });
    let recover = recover_grant(&effects);

    let effects = h.feed(ControlEvent::OpFinished {
        op_id: foreground.op_id,
        epoch: h.epoch(),
        outcome: OpOutcome::CommandResult(sw_proto::pydict! { "ok" => true, "stdout" => "" }),
        after_rx_seq: None,
    });
    assert!(command_grants(&effects).is_empty(), "有效 Recover 期間不可出列");
    let effects = h.feed(ControlEvent::OpFinished {
        op_id: recover.op_id,
        epoch: recover.epoch,
        outcome: OpOutcome::Error(sw_proto::pycompat::PyErr::value_error("recover failed")),
        after_rx_seq: None,
    });
    assert!(recover_reply.try_recv().unwrap().is_err());

    let mut current = command_grants(&effects)
        .into_iter()
        .next()
        .expect("Recover 失敗後應恢復派送 q0");
    let mut started_ids = Vec::new();
    for expected in &queued {
        let cmd_id = current.cmd_id.clone().expect("queued command grant 含 cmd_id");
        assert_eq!(&cmd_id, expected, "佇列應維持 FIFO");
        started_ids.push(cmd_id);
        let effects = h.feed(ControlEvent::OpFinished {
            op_id: current.op_id,
            epoch: current.epoch,
            outcome: OpOutcome::CommandResult(sw_proto::pydict! { "ok" => true }),
            after_rx_seq: None,
        });
        let next = command_grants(&effects);
        if started_ids.len() < queued.len() {
            current = next.into_iter().next().expect("下一筆 queued command 應派送");
        } else {
            assert!(next.is_empty(), "佇列清空後不得重複派送");
        }
    }
    assert_eq!(started_ids, queued, "每筆佇列命令恰派送一次");
}

#[test]
fn ready_recover_flushes_queue_before_file_transfer_rejection() {
    use sw_core::file_transfer::{FileTransferKind, FileTransferRequest};

    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let foreground = h.start_foreground_command("sleep 30");
    let mut queued = queued_recovery_commands(&mut h);
    let (recover_reply, effects) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 60.0,
        force: false,
    });
    let recover = recover_grant(&effects);

    let effects = h.feed(ControlEvent::OpFinished {
        op_id: foreground.op_id,
        epoch: h.epoch(),
        outcome: OpOutcome::CommandResult(sw_proto::pydict! { "ok" => true, "stdout" => "" }),
        after_rx_seq: None,
    });
    assert!(command_grants(&effects).is_empty(), "Recover 在途時不得派送佇列");

    let req = FileTransferRequest {
        kind: FileTransferKind::Push,
        selector: "COM0".into(),
        source: "agent:t".into(),
        local_path: Some("/l".into()),
        remote_path: "/r".into(),
        chunk_size: 512,
        chunk_timeout_s: None,
        ack_mode: "auto".into(),
    };
    let (transfer_reply, effects) = h.rpc_deferred(SessionRequest::FileTransfer(req));
    let transfer = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartOp {
                grant,
                spec: OpSpec::FileTransfer(_),
            } => Some(grant.clone()),
            _ => None,
        })
        .expect("Recover 在途但前景槽空出時 file.push 可取得前景槽");

    let (reply, effects) = h.rpc_full(SessionRequest::Submit(agent_submit("echo q5")));
    let q5 = reply.unwrap()["cmd_id"].as_str().unwrap().to_string();
    queued.push(q5.clone());
    assert!(command_grants(&effects).is_empty(), "Recover 在途時不得派送新佇列命令");
    assert_eq!(
        h.reg.get(&queued[0]).unwrap()["status"],
        PyValue::from("accepted"),
        "Recover 成功前，file.push 不得先將 q0 結算為 SESSION_BUSY"
    );

    let effects = h.feed(ControlEvent::OpFinished {
        op_id: recover.op_id,
        epoch: recover.epoch,
        outcome: OpOutcome::Recovered {
            key: "CTRL_C",
            stdout: String::new(),
            last_rx_wal_seq: None,
        },
        after_rx_seq: None,
    });
    assert!(effects.iter().all(|effect| !matches!(effect, Effect::StartOp { .. })));
    assert_recovery_flushed(&h, &queued);
    assert_recovery_commands_not_transmitted(&h);
    assert!(
        !h.tx_order().iter().any(|(_, payload)| payload == b"echo q5\n"),
        "q5 不得有 TX effect"
    );
    assert_eq!(
        recover_reply.try_recv().unwrap().unwrap()["error_code"],
        PyValue::from("PROMPT_TIMEOUT_RECOVERED")
    );

    h.feed(ControlEvent::OpFinished {
        op_id: transfer.op_id,
        epoch: transfer.epoch,
        outcome: OpOutcome::FileTransfer(Ok(sw_proto::pydict! { "ok" => true })),
        after_rx_seq: None,
    });
    assert_eq!(
        transfer_reply.try_recv().unwrap().unwrap()["ok"],
        PyValue::Bool(true)
    );
}

#[test]
fn ready_recover_error_after_file_transfer_finishes_rejects_only_commands_queued_during_transfer() {
    use sw_core::file_transfer::{FileTransferKind, FileTransferRequest};

    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let foreground = h.start_foreground_command("sleep 30");
    let (recover_reply, effects) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 60.0,
        force: false,
    });
    let recover = recover_grant(&effects);

    // Recover 在途時前景槽空出，file.push 可取得前景槽；其間 q5 應依原有規則拒絕。
    let effects = h.feed(ControlEvent::OpFinished {
        op_id: foreground.op_id,
        epoch: h.epoch(),
        outcome: OpOutcome::CommandResult(sw_proto::pydict! { "ok" => true, "stdout" => "" }),
        after_rx_seq: None,
    });
    assert!(command_grants(&effects).is_empty(), "Recover 在途時不得派送佇列");

    let req = FileTransferRequest {
        kind: FileTransferKind::Push,
        selector: "COM0".into(),
        source: "agent:t".into(),
        local_path: Some("/l".into()),
        remote_path: "/r".into(),
        chunk_size: 512,
        chunk_timeout_s: None,
        ack_mode: "auto".into(),
    };
    let (transfer_reply, effects) = h.rpc_deferred(SessionRequest::FileTransfer(req));
    let transfer = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartOp {
                grant,
                spec: OpSpec::FileTransfer(_),
            } => Some(grant.clone()),
            _ => None,
        })
        .expect("Recover 在途但前景槽空出時 file.push 可取得前景槽");

    let (reply, effects) = h.rpc_full(SessionRequest::Submit(agent_submit("echo q5")));
    let q5 = reply.unwrap()["cmd_id"].as_str().unwrap().to_string();
    assert!(command_grants(&effects).is_empty(), "Recover 在途時不得派送佇列命令");

    // file.push 先完成；Recover 屏障仍應暫停派送，但須保留 q5 的 SESSION_BUSY 結算條件。
    let effects = h.feed(ControlEvent::OpFinished {
        op_id: transfer.op_id,
        epoch: transfer.epoch,
        outcome: OpOutcome::FileTransfer(Ok(sw_proto::pydict! { "ok" => true })),
        after_rx_seq: None,
    });
    assert!(command_grants(&effects).is_empty(), "Recover 在途時不得派送 q5");
    assert_eq!(
        h.reg.get(&q5).unwrap()["status"],
        PyValue::from("accepted"),
        "Recover 尚未結算前 q5 保持 accepted"
    );
    assert_eq!(
        transfer_reply.try_recv().unwrap().unwrap()["ok"],
        PyValue::Bool(true)
    );

    // 傳輸結束後的新命令不符合 file-transfer 期間的拒絕條件，Recover 失敗後仍須派送。
    let (reply, effects) = h.rpc_full(SessionRequest::Submit(agent_submit("echo q6")));
    let q6 = reply.unwrap()["cmd_id"].as_str().unwrap().to_string();
    assert!(command_grants(&effects).is_empty(), "Recover 在途時不得派送 q6");

    let effects = h.feed(ControlEvent::OpFinished {
        op_id: recover.op_id,
        epoch: recover.epoch,
        outcome: OpOutcome::Error(sw_proto::pycompat::PyErr::value_error("recover failed")),
        after_rx_seq: None,
    });
    assert!(recover_reply.try_recv().unwrap().is_err());
    assert_eq!(
        h.reg.get(&q5).unwrap()["status"],
        PyValue::from("error"),
        "file.push 結束前已排隊的 q5 必須拒絕，不得延後派送"
    );
    assert_eq!(
        h.reg.get(&q5).unwrap()["error_code"],
        PyValue::from("SESSION_BUSY"),
        "q5 應保留 file-transfer 的 SESSION_BUSY 結算"
    );
    let grants = command_grants(&effects);
    assert_eq!(grants.len(), 1, "Recover 失敗後只派送傳輸結束後的新 q6");
    assert_eq!(grants[0].cmd_id.as_deref(), Some(q6.as_str()));
    assert!(
        !h.tx_order().iter().any(|(_, payload)| payload == b"echo q5\n"),
        "q5 必須零 TX"
    );

    h.feed(ControlEvent::OpFinished {
        op_id: grants[0].op_id,
        epoch: grants[0].epoch,
        outcome: OpOutcome::CommandResult(sw_proto::pydict! { "ok" => true }),
        after_rx_seq: None,
    });
}

#[test]
fn ready_recover_error_keeps_file_transfer_queue_rejection_semantics() {
    use sw_core::file_transfer::{FileTransferKind, FileTransferRequest};

    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let foreground = h.start_foreground_command("sleep 30");
    let mut queued = queued_recovery_commands(&mut h);
    let (recover_reply, effects) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 60.0,
        force: false,
    });
    let recover = recover_grant(&effects);

    let effects = h.feed(ControlEvent::OpFinished {
        op_id: foreground.op_id,
        epoch: h.epoch(),
        outcome: OpOutcome::CommandResult(sw_proto::pydict! { "ok" => true, "stdout" => "" }),
        after_rx_seq: None,
    });
    assert!(command_grants(&effects).is_empty(), "Recover 在途時不得派送佇列");

    let req = FileTransferRequest {
        kind: FileTransferKind::Push,
        selector: "COM0".into(),
        source: "agent:t".into(),
        local_path: Some("/l".into()),
        remote_path: "/r".into(),
        chunk_size: 512,
        chunk_timeout_s: None,
        ack_mode: "auto".into(),
    };
    let (transfer_reply, effects) = h.rpc_deferred(SessionRequest::FileTransfer(req));
    let transfer = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartOp {
                grant,
                spec: OpSpec::FileTransfer(_),
            } => Some(grant.clone()),
            _ => None,
        })
        .expect("Recover 在途但前景槽空出時 file.push 可取得前景槽");

    let (reply, effects) = h.rpc_full(SessionRequest::Submit(agent_submit("echo q5")));
    let q5 = reply.unwrap()["cmd_id"].as_str().unwrap().to_string();
    queued.push(q5);
    assert!(command_grants(&effects).is_empty(), "Recover 在途時不得派送新佇列命令");
    assert_eq!(
        h.reg.get(&queued[0]).unwrap()["status"],
        PyValue::from("accepted"),
        "Recover 結算前不應由 file.push 提早拒絕佇列"
    );

    let effects = h.feed(ControlEvent::OpFinished {
        op_id: recover.op_id,
        epoch: recover.epoch,
        outcome: OpOutcome::Error(sw_proto::pycompat::PyErr::value_error("recover failed")),
        after_rx_seq: None,
    });
    assert!(recover_reply.try_recv().unwrap().is_err());
    assert!(effects.iter().all(|effect| !matches!(effect, Effect::StartOp { .. })));
    for id in &queued {
        let row = h.reg.get(id).unwrap();
        assert_eq!(row["status"], PyValue::from("error"), "{id}: {row:?}");
        assert_eq!(
            row["error_code"],
            PyValue::from("SESSION_BUSY"),
            "{id}: {row:?}"
        );
    }
    assert_recovery_commands_not_transmitted(&h);
    assert!(
        !h.tx_order().iter().any(|(_, payload)| payload == b"echo q5\n"),
        "q5 不得有 TX effect"
    );

    h.feed(ControlEvent::OpFinished {
        op_id: transfer.op_id,
        epoch: transfer.epoch,
        outcome: OpOutcome::FileTransfer(Ok(sw_proto::pydict! { "ok" => true })),
        after_rx_seq: None,
    });
    assert_eq!(
        transfer_reply.try_recv().unwrap().unwrap()["ok"],
        PyValue::Bool(true)
    );
}

#[test]
fn stale_ready_recover_does_not_block_queue_after_bridge_restarts() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (recover_reply, effects) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 60.0,
        force: false,
    });
    let recover = recover_grant(&effects);

    let (clear_reply, _) = h.rpc_deferred(SessionRequest::Clear);
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert_eq!(clear_reply.try_recv().unwrap().unwrap()["ok"], PyValue::Bool(true));
    h.to_ready();

    let foreground = h.start_foreground_command("sleep 30");
    let queued = queued_recovery_commands(&mut h);
    let effects = h.feed(ControlEvent::OpFinished {
        op_id: foreground.op_id,
        epoch: h.epoch(),
        outcome: OpOutcome::CommandResult(sw_proto::pydict! { "ok" => true, "stdout" => "" }),
        after_rx_seq: None,
    });
    let mut current = command_grants(&effects)
        .into_iter()
        .next()
        .expect("舊 epoch 的 Recover 不得阻塞新 epoch 命令");

    let stale = h.feed(ControlEvent::OpFinished {
        op_id: recover.op_id,
        epoch: recover.epoch,
        outcome: OpOutcome::Error(sw_proto::pycompat::PyErr::value_error("stale recover")),
        after_rx_seq: None,
    });
    assert!(stale.iter().all(|effect| !matches!(effect, Effect::StartOp { .. })));
    assert!(recover_reply.try_recv().unwrap().is_err());

    let mut started_ids = Vec::new();
    for expected in &queued {
        let cmd_id = current.cmd_id.clone().expect("queued command grant 含 cmd_id");
        assert_eq!(&cmd_id, expected, "新 epoch 佇列應維持 FIFO");
        started_ids.push(cmd_id);
        let effects = h.feed(ControlEvent::OpFinished {
            op_id: current.op_id,
            epoch: current.epoch,
            outcome: OpOutcome::CommandResult(sw_proto::pydict! { "ok" => true }),
            after_rx_seq: None,
        });
        let next = command_grants(&effects);
        if started_ids.len() < queued.len() {
            current = next.into_iter().next().expect("下一筆 queued command 應派送");
        } else {
            assert!(next.is_empty(), "佇列清空後不得重複派送");
        }
    }
    assert_eq!(started_ids, queued);
}

#[test]
fn shutdown_during_ready_recover_flushes_queue_and_stops_actor() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let foreground = h.start_foreground_command("sleep 30");
    let queued = queued_recovery_commands(&mut h);
    let (recover_reply, effects) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 60.0,
        force: false,
    });
    let recover = recover_grant(&effects);

    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    let recover_result = recover_reply.try_recv().unwrap().unwrap();
    assert_eq!(
        recover_result.get("error_code"),
        Some(&PyValue::from("FLUSHED_BY_SHUTDOWN"))
    );
    for id in &queued {
        assert_eq!(
            h.reg.get(id).unwrap()["error_code"],
            PyValue::from("FLUSHED_BY_SHUTDOWN"),
            "{id}"
        );
    }

    // Shutdown 已撤銷前景與 Recover；晚到結果不得讓 actor 卡在停止中或重複回覆。
    h.feed(ControlEvent::OpFinished {
        op_id: foreground.op_id,
        epoch: h.epoch(),
        outcome: OpOutcome::SendFailed,
        after_rx_seq: None,
    });
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert!(shutdown_rx.try_recv().unwrap().unwrap()["ok"].as_bool().unwrap());
    assert!(h.core.shutdown_complete(), "WorkerStopped 後 actor 應完成停止");
    assert!(h.feed(ControlEvent::OpFinished {
        op_id: recover.op_id,
        epoch: recover.epoch,
        outcome: OpOutcome::Recovered {
            key: "CTRL_C",
            stdout: String::new(),
            last_rx_wal_seq: None,
        },
        after_rx_seq: None,
    }).is_empty(), "晚到 recover 不得再改停機狀態");
    assert!(recover_reply.try_recv().is_err(), "recover 只能由 Shutdown 回覆一次");
}

#[test]
fn in_flight_zero_bytes_is_flushed_by_recovery() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let cmd = h.start_foreground_command("printf x");
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).confirmed(cmd.op_id, 0).feed();
    let row = h.reg.get(&cmd.cmd_id).unwrap();
    assert_eq!(row["error_code"], PyValue::from("FLUSHED_BY_RECOVERY"));
    assert!(
        !h.wal_meta_events()
            .iter()
            .any(|m| { m.get("event") == Some(&PyValue::from("command_aborted_in_flight")) })
    );
}

#[test]
fn in_flight_unknown_is_send_failed() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let cmd = h.start_foreground_command("printf x");
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).unknown(cmd.op_id).feed();
    assert_eq!(
        h.reg.get(&cmd.cmd_id).unwrap()["error_code"],
        PyValue::from("SEND_FAILED")
    );
}

#[test]
fn full_write_aborted_meta_complete() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let command = "printf done";
    let cmd = h.start_foreground_command(command);
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop)
        .confirmed(cmd.op_id, command.len() + 1)
        .feed();
    assert_eq!(
        h.reg.get(&cmd.cmd_id).unwrap()["error_code"],
        PyValue::from("COMMAND_ABORTED_IN_FLIGHT")
    );
    assert_eq!(
        h.wal_meta_events()[0]["tx_outcome"],
        PyValue::from("complete")
    );
}

#[test]
fn abort_mapping_independent_of_opfinished_order() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let cmd = h.start_foreground_command("echo x");
    let (_rx, _) = h.rpc_deferred(release());
    let effects = h.feed(ControlEvent::OpFinished {
        op_id: cmd.op_id,
        epoch: h.epoch(),
        outcome: OpOutcome::SendFailed,
        after_rx_seq: None,
    });
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::SettleTx { .. }))
    );
    assert_eq!(
        h.reg.get(&cmd.cmd_id).unwrap()["status"],
        PyValue::from("running")
    );
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).confirmed(cmd.op_id, 2).feed();
    assert_eq!(
        h.reg.get(&cmd.cmd_id).unwrap()["error_code"],
        PyValue::from("COMMAND_ABORTED_IN_FLIGHT")
    );
}

#[test]
fn duplicate_release_joins_same_stop_op() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (first, effects) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    let (second, second_effects) = h.rpc_deferred(release());
    assert!(
        !second_effects
            .iter()
            .any(|effect| matches!(effect, Effect::BeginDrain { .. }))
    );
    assert_eq!(h.pending_stop(), (epoch, stop));
    assert!(first.try_recv().is_err() && second.try_recv().is_err());
    assert_eq!(
        effects
            .iter()
            .filter(|e| matches!(e, Effect::BeginDrain { .. }))
            .count(),
        1
    );
    h.receipt(epoch, stop).feed();
    assert!(first.try_recv().unwrap().unwrap()["ok"].as_bool().unwrap());
    assert!(second.try_recv().unwrap().unwrap()["ok"].as_bool().unwrap());
}

#[test]
fn cross_kind_request_during_drain_is_session_recovering() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_release_rx, _) = h.rpc_deferred(release());
    for request in [
        SessionRequest::Clear,
        SessionRequest::Bind {
            by_id: "/s/by-id/other".into(),
        },
        SessionRequest::Recover {
            timeout_s: 1.0,
            force: false,
        },
        SessionRequest::DeviceAttach { force: false },
    ] {
        let response = h.rpc(request).unwrap();
        session_error(&response, "SESSION_RECOVERING");
        assert!(response.0.contains_key("drain_stalled"));
        assert!(response.0.contains_key("drain_timeout_epoch"));
    }
}

#[test]
fn internal_events_during_drain_recorded_as_post_kind() {
    let mut release_h = CoreHarness::new(SHELL_PROFILE);
    release_h.to_ready();
    let (release_rx, _) = release_h.rpc_deferred(release());
    let (epoch, stop) = release_h.pending_stop();
    release_h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: DetachReason::Removed,
    });
    release_h.receipt(epoch, stop).feed();
    assert_eq!(
        release_rx.try_recv().unwrap().unwrap()["session"]["state"],
        PyValue::from("RELEASED")
    );

    let mut recover_h = CoreHarness::new(SHELL_PROFILE);
    recover_h.to_ready();
    recover_h.feed(ControlEvent::UartIoError {
        epoch: recover_h.epoch(),
        reason: "SERIAL_READ:5".into(),
    });
    let (recover_epoch, recover_stop) = recover_h.pending_stop();
    recover_h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: DetachReason::Removed,
    });
    recover_h.receipt(recover_epoch, recover_stop).feed();
    assert_eq!(recover_h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(
        recover_h.public()["last_error"],
        PyValue::from("DEVICE_REMOVED")
    );
}

#[test]
fn stale_receipt_after_reattach_keeps_evidence_only() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let cmd = h.start_foreground_command("echo old");
    let (_rx, _) = h.rpc_deferred(release());
    let (old_epoch, old_stop) = h.pending_stop();
    h.receipt(old_epoch, old_stop)
        .confirmed(cmd.op_id, 2)
        .feed();
    let attach_rx = h
        .rpc_deferred(SessionRequest::DeviceAttach { force: false })
        .0;
    h.bridge_ok();
    let _ = attach_rx.try_recv().unwrap().unwrap();
    let new_epoch = h.core.generations().conn_epoch.unwrap();
    let old = WorkerStoppedReceipt {
        epoch: old_epoch,
        stop_id: old_stop,
        ledger: TxLedger {
            epoch: old_epoch,
            ops: [(
                cmd.op_id,
                TxOpLedger {
                    confirmed_bytes: 7,
                    ..TxOpLedger::default()
                },
            )]
            .into_iter()
            .collect(),
            ..TxLedger::default()
        },
        unrecorded: Vec::new(),
        wal_error: None,
        handle_closed: true,
        close_error: None,
    };
    h.feed(ControlEvent::WorkerStopped(old));
    assert_eq!(h.core.generations().conn_epoch, Some(new_epoch));
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    assert_eq!(
        h.reg.get(&cmd.cmd_id).unwrap()["error_code"],
        PyValue::from("COMMAND_ABORTED_IN_FLIGHT")
    );
}

#[test]
fn settle_emitted_once_at_terminal_point() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let cmd = h.start_foreground_command("echo done");
    let effects = h.feed(ControlEvent::OpFinished {
        op_id: cmd.op_id,
        epoch: h.epoch(),
        outcome: OpOutcome::CommandResult(sw_proto::pydict! { "ok" => true, "stdout" => "done" }),
        after_rx_seq: None,
    });
    assert_eq!(
        h.reg.get(&cmd.cmd_id).unwrap()["status"],
        PyValue::from("done")
    );
    assert_eq!(
        effects
            .iter()
            .filter(
                |effect| matches!(effect, Effect::SettleTx { op_id, .. } if *op_id == cmd.op_id)
            )
            .count(),
        1
    );
    let duplicate = h.feed(ControlEvent::OpFinished {
        op_id: cmd.op_id,
        epoch: h.epoch(),
        outcome: OpOutcome::SendFailed,
        after_rx_seq: None,
    });
    assert!(
        !duplicate
            .iter()
            .any(|effect| matches!(effect, Effect::SettleTx { .. }))
    );
}

#[test]
fn aborted_op_is_never_settled_during_drain() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let cmd = h.start_foreground_command("echo pending");
    let (_rx, _) = h.rpc_deferred(release());
    let effects = h.feed(ControlEvent::OpFinished {
        op_id: cmd.op_id,
        epoch: h.epoch(),
        outcome: OpOutcome::CommandResult(sw_proto::pydict! { "ok" => true }),
        after_rx_seq: None,
    });
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::SettleTx { .. }))
    );
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).confirmed(cmd.op_id, 3).feed();
    assert!(
        h.wal_meta_events()
            .iter()
            .any(|meta| meta["event"] == PyValue::from("command_aborted_in_flight"))
    );
}

#[test]
fn missing_ledger_entry_maps_to_flushed() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let cmd = h.start_foreground_command("echo unsent");
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert_eq!(
        h.reg.get(&cmd.cmd_id).unwrap()["error_code"],
        PyValue::from("FLUSHED_BY_RECOVERY")
    );
}

#[test]
fn tx_ledger_saturated_drains_as_io_error() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let effects = h.feed(ControlEvent::UartIoError {
        epoch: h.epoch(),
        reason: "TX_LEDGER_SATURATED".into(),
    });
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    assert!(effects.iter().any(|effect| matches!(effect, Effect::Warn(message) if message.contains("TX_LEDGER_SATURATED") || message.contains("上限"))));
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
}

#[test]
fn wal_gap_lists_unrecorded_and_still_completes() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).gap(None, "RX", 9).feed();
    assert!(rx.try_recv().unwrap().unwrap()["ok"].as_bool().unwrap());
    assert!(h.public()["state"] == PyValue::from("RELEASED"));
}

#[test]
fn close_failure_keeps_recovering_and_no_success() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).handle_closed(false).feed();
    session_error(&rx.try_recv().unwrap().unwrap(), "DRAIN_STALLED");
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(true));
    assert!(
        h.rpc(SessionRequest::DeviceAttach { force: false })
            .unwrap()["error_code"]
            == PyValue::from("SESSION_RECOVERING")
    );
    h.receipt(epoch, stop).handle_closed(true).feed();
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
}

#[test]
fn release_commit_failure_is_exception_but_memory_released() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.state_store
        .fail_next_commit(PalError::io(5, "state write failed"));
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert!(rx.try_recv().unwrap().is_err());
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    assert!(h.core.release_persist_pending_for_test());
    assert!(
        h.feed(ControlEvent::DeviceAttached {
            by_id: DEVICE_BY_ID.into(),
            real_path: REAL_PATH.into()
        })
        .is_empty()
    );
    let response = h.rpc(release()).unwrap();
    assert_eq!(response["already_released"], PyValue::Bool(true));
    assert!(!h.core.release_persist_pending_for_test());
    assert!(h.state_store.last_released().contains_key("t:COM0"));
}

#[test]
fn attach_precheck_holder_still_held() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (rx, effects) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let commits = h.state_store.commits();
    let (attach_rx, open_effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    assert!(open_effects.iter().any(|effect| matches!(
        effect,
        Effect::OpenBridge {
            precheck_holders: true,
            ..
        }
    )));
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Held(holder(vec![4242], false))),
    });
    let response = attach_rx.try_recv().unwrap().unwrap();
    session_error(&response, "DEVICE_STILL_HELD");
    assert_eq!(response["pids"], PyValue::List(vec![PyValue::from(4242)]));
    assert_eq!(response["holder_unknown"], PyValue::Bool(false));
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    assert_eq!(h.state_store.commits(), commits);
    assert!(rx.try_recv().unwrap().unwrap()["ok"].as_bool().unwrap());
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::BeginDrain { .. }))
    );
}

#[test]
fn attach_open_held_reports_holder_unknown() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Held(holder(vec![], true))),
    });
    let response = attach_rx.try_recv().unwrap().unwrap();
    session_error(&response, "DEVICE_STILL_HELD");
    assert_eq!(response["holder_unknown"], PyValue::Bool(true));
    assert_eq!(response["pids"], PyValue::List(vec![]));
}

#[test]
fn attach_access_denied_reports_holder_unknown() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::AccessDenied(holder(vec![], true))),
    });
    let response = attach_rx.try_recv().unwrap().unwrap();
    session_error(&response, "DEVICE_STILL_HELD");
    assert_eq!(response["holder_unknown"], PyValue::Bool(true));
}

#[test]
fn attach_not_found_device_not_present() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::NotFound),
    });
    let response = attach_rx.try_recv().unwrap().unwrap();
    session_error(&response, "DEVICE_NOT_PRESENT");
    assert_eq!(response["selector"], PyValue::from("COM0"));
    assert_eq!(response["device_by_id"], PyValue::from(DEVICE_BY_ID));
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
}

#[test]
fn attach_other_open_error_detached_attach_failed() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Other(PalError::io(5, "open failed"))),
    });
    let response = attach_rx.try_recv().unwrap().unwrap();
    assert_eq!(response["ok"], PyValue::Bool(true));
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(
        h.public()["last_error"],
        PyValue::from("ATTACH_FAILED:OSError")
    );
    assert!(!h.state_store.last_released().contains_key("t:COM0"));
}

#[test]
fn hotplug_held_is_detached_attach_failed() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Held(holder(vec![4242], false))),
    });
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(
        h.public()["last_error"],
        PyValue::from("ATTACH_FAILED:DeviceHeldError")
    );
}

#[test]
fn attach_success_commits_then_attaching() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_release_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let (attach_rx, open_effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    assert!(
        open_effects
            .iter()
            .any(|effect| matches!(effect, Effect::OpenBridge { .. }))
    );
    let effects = h.bridge_ok();
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::StartLogin { .. }))
    );
    assert_eq!(
        attach_rx.try_recv().unwrap().unwrap()["session"]["state"],
        PyValue::from("ATTACHING")
    );
    assert!(!h.state_store.last_released().contains_key("t:COM0"));
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
}

#[test]
fn attach_during_drain_is_session_recovering() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_release_rx, _) = h.rpc_deferred(release());
    let response = h
        .rpc(SessionRequest::DeviceAttach { force: false })
        .unwrap();
    session_error(&response, "SESSION_RECOVERING");
    assert!(h.core.drain_in_progress());
}

#[test]
fn gpc_held_open_failure_matches_python_wire() {
    let cases = [
        (
            OpenFailure::Held(holder(vec![4242], false)),
            false,
            r#"{"ok":false,"error_code":"DEVICE_STILL_HELD","pids":[4242],"holder_unknown":false,"selector":"COM0"}"#,
            "已識別 holder",
        ),
        (
            OpenFailure::Held(holder(vec![], true)),
            false,
            r#"{"ok":false,"error_code":"DEVICE_STILL_HELD","pids":[],"holder_unknown":true,"selector":"COM0"}"#,
            "未知 holder",
        ),
        (
            OpenFailure::AccessDenied(holder(vec![], true)),
            false,
            r#"{"ok":false,"error_code":"DEVICE_STILL_HELD","pids":[],"holder_unknown":true,"selector":"COM0"}"#,
            "AccessDenied",
        ),
        (
            OpenFailure::Held(holder(vec![4242], false)),
            true,
            r#"{"ok":false,"error_code":"DEVICE_STILL_HELD","pids":[4242],"holder_unknown":false,"selector":"COM0"}"#,
            "force 不繞過已識別 holder",
        ),
    ];

    for (failure, force, expected, label) in cases {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let (_release_rx, _) = h.rpc_deferred(release());
        let (epoch, stop) = h.pending_stop();
        h.receipt(epoch, stop).feed();
        let commits = h.state_store.commits();
        let tx_before = h.fake_device.tx_len();
        let (attach_rx, open_effects) =
            h.rpc_deferred(SessionRequest::DeviceAttach { force });
        assert!(
            open_effects.iter().any(|effect| match effect {
                Effect::OpenBridge { precheck_holders, .. } => *precheck_holders != force,
                _ => false,
            }),
            "{label}: force={force}"
        );

        let failure_effects = h.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(failure),
        });
        let response = attach_rx.try_recv().unwrap().unwrap();
        assert_eq!(
            dumps(&PyValue::Dict(response), &RPC_WIRE),
            expected,
            "{label}"
        );
        assert_eq!(h.public()["state"], PyValue::from("RELEASED"), "{label}");
        assert_eq!(h.state_store.commits(), commits, "{label}: 不提交 Unreleased");
        assert_eq!(h.fake_device.tx_len(), tx_before, "{label}: 不新增 UART TX");
        assert!(!failure_effects.iter().any(|effect| matches!(
            effect,
            Effect::StartLogin { .. } | Effect::StartOp { .. } | Effect::Persist { .. }
        )), "{label}: 開埠失敗不開始登入或持久化");
    }
}

/// gpc ITEM 2：一般 RELEASED session 的實際開埠回 NotFound 時，RPC payload 依 Python `attach_device`
///（`origin/main:sw_core/session_manager.py:3520-3527`）精確省略 `session`；force 不改變結果。
#[test]
fn gpc_not_found_open_failure_matches_python_wire() {
    for force in [false, true] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let (_release_rx, _) = h.rpc_deferred(release());
        let (epoch, stop) = h.pending_stop();
        h.receipt(epoch, stop).feed();

        let released = h.public();
        let released_by = released["released_by"].clone();
        let released_at = released["released_at"].clone();
        let released_reason = released["released_reason"].clone();
        let persisted = h.state_store.last_released();
        let commits = h.state_store.commits();
        let tx_before = h.fake_device.tx_len();

        let (attach_rx, open_effects) =
            h.rpc_deferred(SessionRequest::DeviceAttach { force });
        assert!(
            open_effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
            "force={force} 必須經實際開埠分支"
        );
        let failure_effects = h.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(OpenFailure::NotFound),
        });
        let response = attach_rx.try_recv().expect("NotFound 後應回覆").expect("RPC 字典");
        let expected = format!(
            r#"{{"ok":false,"error_code":"DEVICE_NOT_PRESENT","selector":"COM0","device_by_id":"{DEVICE_BY_ID}"}}"#
        );
        assert_eq!(dumps(&PyValue::Dict(response), &RPC_WIRE), expected, "force={force}");
        assert_eq!(h.public()["state"], PyValue::from("RELEASED"), "force={force}");
        assert_eq!(h.public()["released_by"], released_by, "force={force}");
        assert_eq!(h.public()["released_at"], released_at, "force={force}");
        assert_eq!(h.public()["released_reason"], released_reason, "force={force}");
        assert_eq!(h.state_store.last_released(), persisted, "force={force}: 持久化內容不變");
        assert_eq!(h.state_store.commits(), commits, "force={force}: 不新增提交");
        assert_eq!(h.fake_device.tx_len(), tx_before, "force={force}: 不新增 UART TX");
        assert!(
            !failure_effects.iter().any(|effect| matches!(
                effect,
                Effect::StartLogin { .. } | Effect::StartOp { .. } | Effect::Persist { .. }
            )),
            "force={force}: NotFound 不登入、不送命令、不落盤"
        );
    }
}

#[test]
fn attach_force_does_not_bypass_identified_external_holder() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let commits = h.state_store.commits();
    let (attach_rx, effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::OpenBridge {
            precheck_holders: false,
            ..
        }
    )));
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Held(holder(vec![4242], false))),
    });
    let response = attach_rx.try_recv().unwrap().unwrap();
    assert_eq!(
        response.0.keys().map(String::as_str).collect::<Vec<_>>(),
        vec![
            "ok",
            "error_code",
            "pids",
            "holder_unknown",
            "selector"
        ]
    );
    assert_eq!(response["ok"], PyValue::Bool(false));
    assert_eq!(response["error_code"], PyValue::from("DEVICE_STILL_HELD"));
    assert_eq!(response["pids"], PyValue::List(vec![PyValue::from(4242)]));
    assert_eq!(response["holder_unknown"], PyValue::Bool(false));
    assert_eq!(response["selector"], PyValue::from("COM0"));
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    assert_eq!(h.state_store.commits(), commits);
    assert!(!effects.iter().any(|effect| matches!(
        effect,
        Effect::StartLogin { .. } | Effect::StartOp { .. } | Effect::Persist { .. }
    )));
}

#[test]
fn auto_attach_plain_external_holder_no_io() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Held(holder(vec![4242], false))),
    });
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(
        h.public()["last_error"],
        PyValue::from("ATTACH_FAILED:DeviceHeldError")
    );
    assert_eq!(h.core.generations().conn_epoch, None);
}

#[test]
fn already_attached() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let response = h
        .rpc(SessionRequest::DeviceAttach { force: false })
        .unwrap();
    assert_eq!(response["already_attached"], PyValue::Bool(true));
}

#[test]
fn missing_device_tick_keeps_released() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: DetachReason::Removed,
    });
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
}

#[test]
fn io_error_drain_then_reattach_when_present() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.feed(ControlEvent::UartIoError {
        epoch: h.epoch(),
        reason: "SERIAL_READ:5".into(),
    });
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    assert!(h.core.generations().conn_epoch.is_none());
}

#[test]
fn rebound_receipt_sets_device_rebound_required_then_reopens() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: DetachReason::Rebound,
    });
    let (epoch, stop) = h.pending_stop();
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: "/fake/tty-B".into(),
    });
    let effects = h.receipt(epoch, stop).feed();
    assert_eq!(
        h.public()["last_error"],
        PyValue::from("DEVICE_REBOUND_REQUIRED")
    );
    assert!(
        effects.iter().any(
            |effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == "/fake/tty-B")
        )
    );
}

#[test]
fn login_failure_detaches_after_receipt() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    h.bridge_ok();
    let epoch = h.epoch();
    let fsm_gen = h.core.generations().fsm_gen;
    let effects = h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Failed("LOGIN_PROMPT_TIMEOUT".into()),
        after_rx_seq: None,
    });
    assert_eq!(h.core.state(), SessionState::Attached);
    assert_eq!(h.epoch(), epoch, "BC-20：保留原 bridge epoch");
    assert_eq!(h.core.generations().bridge_generation, 1);
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(0));
    assert_eq!(h.public()["next_reprobe_at"], PyValue::Null);
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::BeginDrain { .. } | Effect::OpenBridge { .. })),
        "核准 readiness 失敗不得排空或重開 bridge"
    );
    assert_eq!(
        h.public()["last_error"],
        PyValue::from("LOGIN_PROMPT_TIMEOUT")
    );
    assert_eq!(h.public()["bridge_generation"], PyValue::from(1));

    let tx_before_agent = h.tx_order();
    let (reply, effects) = h.rpc_full(SessionRequest::Submit(agent_submit("echo must-wait")));
    assert_eq!(reply.expect("submit 回覆")["error_code"], PyValue::from("SESSION_NOT_READY"));
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::StartOp { .. } | Effect::HumanTx { .. })),
        "ATTACHED 的 agent 命令不得出列或轉送"
    );
    assert_eq!(h.tx_order(), tx_before_agent, "拒絕 agent 命令必須零 TX");
}

#[test]
fn shutdown_flushes_with_flushed_by_shutdown() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let running = h.start_foreground_command("sleep 20");
    let queued = h
        .rpc(SessionRequest::Submit(agent_submit("echo queued")))
        .unwrap()["cmd_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (reply, rx) = crossbeam_channel::bounded(1);
    h.feed(ControlEvent::Shutdown { reply });
    assert_eq!(
        h.reg.get(&queued).unwrap()["error_code"],
        PyValue::from("FLUSHED_BY_SHUTDOWN")
    );
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).confirmed(running.op_id, 0).feed();
    assert!(rx.try_recv().unwrap().unwrap()["ok"].as_bool().unwrap());
    assert!(h.core.shutdown_complete());
}

/// i297：SelfTest waiter 在 WorkerStopped 前先由 Shutdown Phase 1 沖刷；actor 仍須等待原 drain 回條。
#[test]
fn shutdown_self_test_reply_precedes_worker_receipt() {
    let mut h = CoreHarness::new(SELF_TEST_PROFILE);
    h.to_ready();
    let (self_test, effects) = h.rpc_deferred(SessionRequest::SelfTest {
        timeout_s: 60.0,
        strict_human_lock: false,
    });
    let grant = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartOp { grant, .. } => Some(grant.clone()),
            _ => None,
        })
        .expect("self-test 應產生 StartOp");

    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    assert!(
        h.fence.with(|fence| fence.frozen),
        "回覆前 Fence 必須已凍結"
    );
    assert!(
        shutdown_rx.try_recv().is_err(),
        "Shutdown waiter 仍須等 WorkerStopped 回條"
    );
    assert!(
        !h.core.shutdown_complete(),
        "WorkerStopped 前 actor 不得結束"
    );

    let result = self_test
        .try_recv()
        .expect("Phase 1 必須在 WorkerStopped 前回覆 self-test")
        .expect("self-test 應收到 RPC dict，而不是 framing EXCEPTION");
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(
        result.get("error_code"),
        Some(&PyValue::from("FLUSHED_BY_SHUTDOWN"))
    );
    assert!(
        result.get("reason").is_none(),
        "一般 Shutdown 不得偽稱 handoff_frozen"
    );

    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert!(shutdown_rx.try_recv().unwrap().unwrap()["ok"]
        .as_bool()
        .unwrap());
    assert!(h.core.shutdown_complete(), "回覆送出後 actor 可於回條收斂");
    let _ = grant;
}

#[test]
fn shutdown_ready_recover_reply_precedes_worker_receipt() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (recover, effects) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 60.0,
        force: false,
    });
    let grant = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartOp {
                grant,
                spec: sw_core::op_runner::OpSpec::Recover { .. },
            } => Some(grant.clone()),
            _ => None,
        })
        .expect("READY recover 應產生獨立 Recover op");

    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    assert!(
        h.fence.with(|fence| fence.frozen),
        "Shutdown Phase 1 必須先凍結 Fence"
    );
    assert!(
        !h.core.shutdown_complete(),
        "WorkerStopped 前 actor 尚未結束"
    );
    let result = recover
        .try_recv()
        .expect("Phase 1 必須在 WorkerStopped 前回覆 READY recover")
        .expect("recover 應收到 RPC dict，而不是 framing EXCEPTION");
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(
        result.get("error_code"),
        Some(&PyValue::from("FLUSHED_BY_SHUTDOWN"))
    );

    // safety lane 的 WorkerStopped 先於 control lane 的 OpFinished；recover RPC 已由 Phase 1 結清。
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert!(shutdown_rx.try_recv().unwrap().unwrap()["ok"]
        .as_bool()
        .unwrap());
    assert!(h.core.shutdown_complete());
    let late = h.feed(ControlEvent::OpFinished {
        op_id: grant.op_id,
        epoch: grant.epoch,
        outcome: OpOutcome::PromptTimeout {
            stdout: String::new(),
            last_rx_wal_seq: None,
        },
        after_rx_seq: None,
    });
    assert!(late.is_empty(), "晚到 recover 結果不得再 clear 或回覆");
    assert!(recover.try_recv().is_err(), "recover 只能回覆一次");
}

#[test]
fn shutdown_interactive_open_reply_precedes_worker_receipt() {
    use sw_core::op_runner::OpSpec;

    let mut h = CoreHarness::new(SELF_TEST_PROFILE);
    h.to_ready();
    let (interactive, effects) = h.rpc_deferred(SessionRequest::InteractiveOpen {
        owner: "agent:i297-open".into(),
        timeout_s: 60.0,
        command: "echo __I297_OPEN__".into(),
        allow_attached: false,
    });
    let grant = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartOp {
                grant,
                spec: OpSpec::InteractiveOpenCmd { .. },
            } => Some(grant.clone()),
            _ => None,
        })
        .expect("interactive open 的非空 command 應建立 pending op");
    assert!(interactive.try_recv().is_err(), "open 要等 TX 結果");
    assert!(h.core.active_lease().is_some(), "pending open 已先建立 lease");
    let tx_before_shutdown = h.tx_effect_count();

    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    assert!(h.fence.with(|fence| fence.frozen), "Phase 1 必須先凍結 Fence");
    assert_eq!(h.tx_effect_count(), tx_before_shutdown, "Fence 凍結後不可新增 TX");
    assert!(!h.core.shutdown_complete(), "WorkerStopped 前 actor 不得結束");
    assert!(shutdown_rx.try_recv().is_err(), "Shutdown waiter 仍須等待 worker 回條");
    let result = interactive
        .try_recv()
        .expect("Phase 1 必須在 WorkerStopped 前回覆 interactive open")
        .expect("open 應收到 RPC dict，而不是 framing EXCEPTION");
    assert_eq!(
        h.wire(&result),
        r#"{"ok":false,"error_code":"FLUSHED_BY_SHUTDOWN"}"#
    );
    assert!(!h.core.shutdown_complete(), "回覆送出後仍須等 worker 回條");
    assert!(h.core.active_lease().is_none(), "Phase 1 清除 open 建立的 lease");

    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert!(shutdown_rx.try_recv().unwrap().unwrap()["ok"]
        .as_bool()
        .unwrap());
    assert!(h.core.shutdown_complete(), "回條後 actor 可結束");

    let late = h.feed(ControlEvent::OpFinished {
        op_id: grant.op_id,
        epoch: grant.epoch,
        outcome: OpOutcome::Sent { bytes: 18 },
        after_rx_seq: None,
    });
    assert!(late.is_empty(), "晚到 open 成功不得再回覆或重建 lease");
    assert!(interactive.try_recv().is_err(), "open 只能回覆一次");
    assert!(h.core.active_lease().is_none(), "晚到 open 不得重建 lease");
}

#[test]
fn shutdown_interactive_send_reply_precedes_worker_receipt() {
    use sw_core::op_runner::OpSpec;

    let mut h = CoreHarness::new(SELF_TEST_PROFILE);
    h.to_ready();
    let opened = h
        .rpc(SessionRequest::InteractiveOpen {
            owner: "agent:i297-send".into(),
            timeout_s: 60.0,
            command: String::new(),
            allow_attached: false,
        })
        .expect("interactive open 應同步建立有效 lease");
    assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)));
    let interactive_id = h
        .core
        .active_lease()
        .expect("send 前應有有效 lease")
        .interactive_id
        .clone();
    let (interactive, effects) = h.rpc_deferred(SessionRequest::InteractiveSend {
        interactive_id,
        data: "payload".into(),
        encoding: "plain".into(),
    });
    let grant = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartOp {
                grant,
                spec: OpSpec::InteractiveSend { .. },
            } => Some(grant.clone()),
            _ => None,
        })
        .expect("send 應建立 pending op");
    assert!(interactive.try_recv().is_err(), "send 要等 TX 結果");
    let tx_before_shutdown = h.tx_effect_count();

    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    assert!(h.fence.with(|fence| fence.frozen), "Phase 1 必須先凍結 Fence");
    assert_eq!(h.tx_effect_count(), tx_before_shutdown, "Fence 凍結後不可新增 TX");
    assert!(!h.core.shutdown_complete(), "WorkerStopped 前 actor 不得結束");
    assert!(shutdown_rx.try_recv().is_err(), "Shutdown waiter 仍須等待 worker 回條");
    let result = interactive
        .try_recv()
        .expect("Phase 1 必須在 WorkerStopped 前回覆 interactive send")
        .expect("send 應收到 RPC dict，而不是 framing EXCEPTION");
    assert_eq!(
        h.wire(&result),
        r#"{"ok":false,"error_code":"FLUSHED_BY_SHUTDOWN"}"#
    );
    assert!(!h.core.shutdown_complete(), "回覆送出後仍須等 worker 回條");
    assert!(h.core.active_lease().is_none(), "Phase 1 清除 send 使用的 lease");

    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert!(shutdown_rx.try_recv().unwrap().unwrap()["ok"]
        .as_bool()
        .unwrap());
    assert!(h.core.shutdown_complete(), "回條後 actor 可結束");

    let late = h.feed(ControlEvent::OpFinished {
        op_id: grant.op_id,
        epoch: grant.epoch,
        outcome: OpOutcome::Sent { bytes: 7 },
        after_rx_seq: None,
    });
    assert!(late.is_empty(), "晚到 send 成功不得再回覆或 touch lease");
    assert!(interactive.try_recv().is_err(), "send 只能回覆一次");
    assert!(h.core.active_lease().is_none(), "晚到 send 不得重建 lease");
}

#[test]
fn shutdown_interactive_late_completion_does_not_restore_lease() {
    use sw_core::op_runner::OpSpec;

    let mut h = CoreHarness::new(SELF_TEST_PROFILE);
    h.to_ready();
    h.rpc(SessionRequest::InteractiveOpen {
        owner: "agent:i297-late".into(),
        timeout_s: 60.0,
        command: String::new(),
        allow_attached: false,
    })
    .expect("interactive open 應同步建立有效 lease");
    let lease = h.core.active_lease().expect("send 前應有有效 lease");
    let interactive_id = lease.interactive_id.clone();
    let activity_before_send = lease.last_activity;
    let (interactive, effects) = h.rpc_deferred(SessionRequest::InteractiveSend {
        interactive_id,
        data: "late".into(),
        encoding: "plain".into(),
    });
    let grant = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartOp {
                grant,
                spec: OpSpec::InteractiveSend { .. },
            } => Some(grant.clone()),
            _ => None,
        })
        .expect("send 應建立 pending op");
    assert!(interactive.try_recv().is_err());
    let tx_before_shutdown = h.tx_effect_count();

    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    assert!(h.fence.with(|fence| fence.frozen), "Phase 1 必須先凍結 Fence");
    assert_eq!(h.tx_effect_count(), tx_before_shutdown, "Fence 凍結後不可新增 TX");
    let result = interactive
        .try_recv()
        .expect("Phase 1 必須在回條前沖刷 send")
        .expect("send 應收到 RPC dict");
    assert_eq!(
        h.wire(&result),
        r#"{"ok":false,"error_code":"FLUSHED_BY_SHUTDOWN"}"#
    );
    assert!(h.core.active_lease().is_none(), "Phase 1 既有清理已移除 lease");
    assert_eq!(activity_before_send, h.clock.mono_ns());

    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert!(shutdown_rx.try_recv().unwrap().unwrap()["ok"]
        .as_bool()
        .unwrap());
    h.clock.advance(Duration::from_secs(5));
    let lease_ops_before_late = h.lease_index_ops();
    let late = h.feed(ControlEvent::OpFinished {
        op_id: grant.op_id,
        epoch: grant.epoch,
        outcome: OpOutcome::Sent { bytes: 4 },
        after_rx_seq: None,
    });
    assert!(late.is_empty(), "晚到成功只可忽略，不得再產生副作用");
    assert!(interactive.try_recv().is_err(), "Phase 1 已唯一回覆 send");
    assert!(h.core.active_lease().is_none(), "晚到成功不得重建或 touch lease");
    assert_eq!(h.lease_index_ops(), lease_ops_before_late, "晚到成功不得重插 lease 索引");
    assert!(h.core.shutdown_complete());
}

#[test]
fn shutdown_force_recover_waiter_is_flushed() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("READY_NONCE_TIMEOUT"));
    let (recover, effects) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 60.0,
        force: true,
    });
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::BeginDrain { .. })),
        "ATTACHED force recover 應先 clear drain"
    );
    let (clear_epoch, clear_stop) = h.pending_stop();
    h.receipt(clear_epoch, clear_stop).feed();
    assert!(recover.try_recv().is_err(), "force recover 等待 READY 輪詢");

    // 先讓第一個 ForceRecoverPoll 發生並排下一個 timer，再於輪詢等待中停機。
    let first_poll = h.advance(Duration::from_secs(1));
    assert!(
        first_poll.iter().all(|effect| !matches!(
            effect,
            Effect::BeginDrain { .. } | Effect::StartLogin { .. } | Effect::OpenBridge { .. }
        )),
        "force timer 輪詢不得重開或重新 clear"
    );
    assert!(
        recover.try_recv().is_err(),
        "force timer 未達上限前仍在等待"
    );

    let (shutdown_tx, _shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    let result = recover
        .try_recv()
        .expect("Shutdown Phase 1 必須取走 force_recover waiter")
        .expect("force recover 應收到 RPC dict");
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(
        result.get("error_code"),
        Some(&PyValue::from("FLUSHED_BY_SHUTDOWN"))
    );

    let late_poll = h.advance(Duration::from_secs(1));
    assert!(
        late_poll.iter().all(|effect| !matches!(
            effect,
            Effect::BeginDrain { .. } | Effect::StartLogin { .. } | Effect::OpenBridge { .. }
        )),
        "被沖刷的 force timer 不得重新 clear／attach"
    );
    assert!(recover.try_recv().is_err(), "晚到 force timer 不得重複回覆");
}

#[test]
fn shutdown_reprobe_recover_waiter_is_flushed() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("READY_NONCE_TIMEOUT"));
    let (attach, attach_effects) = h.rpc_deferred(SessionRequest::SessionAttach);
    let (login_epoch, login_fsm_gen) = attach_effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
            _ => None,
        })
        .expect("attach 應啟動 reprobe login run");
    let (recover, recover_effects) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 60.0,
        force: false,
    });
    assert!(
        recover_effects.is_empty(),
        "recover 應加入現有 reprobe waiter"
    );

    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    let recover_result = recover
        .try_recv()
        .expect("Shutdown Phase 1 必須取走 ReprobeWaiter::Recover")
        .expect("recover 應收到 RPC dict");
    assert_eq!(recover_result.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(
        recover_result.get("error_code"),
        Some(&PyValue::from("FLUSHED_BY_SHUTDOWN"))
    );
    let attach_result = attach
        .try_recv()
        .expect("Attach waiter 應保留既有 drain 回覆")
        .expect("attach 應收到 RPC dict");
    assert_eq!(
        attach_result.get("error_code"),
        Some(&PyValue::from("SESSION_RECOVERING"))
    );
    assert!(
        !h.core.shutdown_complete(),
        "WorkerStopped 前 actor 尚未結束"
    );

    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert!(shutdown_rx.try_recv().unwrap().unwrap()["ok"]
        .as_bool()
        .unwrap());
    let late = h.feed(ControlEvent::LoginFinished {
        epoch: login_epoch,
        fsm_gen: login_fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert!(late.is_empty(), "晚到 reprobe 不得重新 attach");
    assert_ne!(h.core.state(), SessionState::Ready);
    assert!(recover.try_recv().is_err(), "reprobe recover 只能回覆一次");
}

#[test]
fn shutdown_self_test_late_op_finished_is_ignored() {
    use sw_proto::pydict;

    let mut h = CoreHarness::new(SELF_TEST_PROFILE);
    h.to_ready();
    let (self_test, effects) = h.rpc_deferred(SessionRequest::SelfTest {
        timeout_s: 60.0,
        strict_human_lock: false,
    });
    let grant = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartOp { grant, .. } => Some(grant.clone()),
            _ => None,
        })
        .expect("self-test 應產生 StartOp");

    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    let late_effects = h.feed(ControlEvent::OpFinished {
        op_id: grant.op_id,
        epoch: grant.epoch,
        outcome: OpOutcome::SelfTest(pydict! {
            "probe_ok" => true,
            "rx_bytes_last_10s" => 0,
        }),
        after_rx_seq: None,
    });
    assert!(late_effects.is_empty(), "晚到成功結果不得套用 op 副作用");
    assert_ne!(h.core.state(), SessionState::Ready);
    let result = self_test
        .try_recv()
        .expect("Phase 1 必須在 WorkerStopped 前送出 RPC 回覆")
        .expect("回覆為 dict");
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(
        result.get("error_code"),
        Some(&PyValue::from("FLUSHED_BY_SHUTDOWN"))
    );

    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert!(self_test.try_recv().is_err(), "晚到結果不得再次回覆 RPC");
    assert!(shutdown_rx.try_recv().unwrap().unwrap()["ok"]
        .as_bool()
        .unwrap());
    assert_ne!(h.core.state(), SessionState::Ready);
    assert!(h.core.shutdown_complete());
}

#[test]
fn shutdown_after_completed_release_drain_flushes_self_test() {
    use sw_proto::pydict;

    let mut h = CoreHarness::new(SELF_TEST_PROFILE);
    h.to_ready();
    let (self_test, effects) = h.rpc_deferred(SessionRequest::SelfTest {
        timeout_s: 60.0,
        strict_human_lock: false,
    });
    let grant = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartOp { grant, .. } => Some(grant.clone()),
            _ => None,
        })
        .expect("self-test 應產生 StartOp");

    let release = h.rpc_deferred(release()).0;
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert!(release.try_recv().unwrap().unwrap()["ok"]
        .as_bool()
        .unwrap());
    assert_eq!(h.core.state(), SessionState::Released);
    assert!(self_test.try_recv().is_err(), "Release 不應改變 self-test 行為");

    let (shutdown_tx, shutdown_rx) = bounded(1);
    let effects = h.core.on_event(
        MailboxItem::Control(ControlEvent::Shutdown { reply: shutdown_tx }),
        h.clock.mono_ns(),
    );
    assert!(h.fence.with(|fence| fence.frozen), "Shutdown 回覆前 Fence 必須凍結");
    let mut replies = effects.0.into_iter().filter_map(|effect| match effect {
        Effect::Reply(reply, result) => Some((reply, result)),
        _ => None,
    });
    let (reply, result) = replies.next().expect("Phase 1 先產生 self-test 回覆");
    let _ = reply.try_send(result);
    let result = self_test
        .try_recv()
        .expect("既有 Release drain 完成後，Shutdown 仍須回覆 self-test")
        .expect("self-test 應收到 RPC dict");
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(
        result.get("error_code"),
        Some(&PyValue::from("FLUSHED_BY_SHUTDOWN"))
    );
    assert!(shutdown_rx.try_recv().is_err(), "Shutdown waiter 須排在 self-test 回覆之後");
    let (reply, result) = replies.next().expect("無 worker Shutdown 接著回覆 waiter");
    let _ = reply.try_send(result);
    assert!(shutdown_rx.try_recv().unwrap().unwrap()["ok"]
        .as_bool()
        .unwrap());
    assert!(replies.next().is_none(), "不應產生多餘回覆");
    assert!(h.core.shutdown_complete(), "無 worker 的 Shutdown 應可立即完成");

    let late_effects = h.feed(ControlEvent::OpFinished {
        op_id: grant.op_id,
        epoch: grant.epoch,
        outcome: OpOutcome::SelfTest(pydict! {
            "probe_ok" => true,
            "rx_bytes_last_10s" => 0,
        }),
        after_rx_seq: None,
    });
    assert!(late_effects.is_empty(), "晚到成功結果不得產生副作用");
    assert_ne!(h.core.state(), SessionState::Ready);
    assert!(self_test.try_recv().is_err(), "self-test 只可回覆一次");
}

/// Release drain 尚未收到 WorkerStopped 時，Shutdown 仍須先沖刷在途 self-test；晚到 OpFinished 不得再回覆或改狀態。
#[test]
fn shutdown_arriving_before_release_receipt_flushes_self_test() {
    use sw_proto::pydict;

    let mut h = CoreHarness::new(SELF_TEST_PROFILE);
    h.to_ready();
    let (self_test, effects) = h.rpc_deferred(SessionRequest::SelfTest {
        timeout_s: 60.0,
        strict_human_lock: false,
    });
    let grant = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartOp { grant, .. } => Some(grant.clone()),
            _ => None,
        })
        .expect("self-test 應產生 StartOp");

    let (release, _) = h.rpc_deferred(release());
    assert!(h.core.drain_in_progress(), "Release drain 應仍在途");
    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });

    let result = self_test
        .try_recv()
        .expect("WorkerStopped 前應收到 self-test 回覆")
        .expect("self-test 應收到 RPC dict");
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(
        result.get("error_code"),
        Some(&PyValue::from("FLUSHED_BY_SHUTDOWN"))
    );
    assert!(release.try_recv().is_err(), "Release waiter 仍須等 WorkerStopped");
    assert!(shutdown_rx.try_recv().is_err(), "Shutdown waiter 仍須等 WorkerStopped");
    assert!(!h.core.shutdown_complete(), "WorkerStopped 前 actor 不得結束");

    let late = h.feed(ControlEvent::OpFinished {
        op_id: grant.op_id,
        epoch: grant.epoch,
        outcome: OpOutcome::SelfTest(pydict! {
            "probe_ok" => true,
            "rx_bytes_last_10s" => 0,
        }),
        after_rx_seq: None,
    });
    assert!(late.is_empty(), "晚到 self-test 不得產生副作用");
    assert!(self_test.try_recv().is_err(), "self-test 只能回覆一次");
    assert_ne!(h.core.state(), SessionState::Ready);
}

/// force recover 的 Clear drain 尚未收到 WorkerStopped 時，Shutdown 須沖刷 Recover waiter 並忽略晚到輪詢。
#[test]
fn shutdown_arriving_before_clear_receipt_flushes_force_recover() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("READY_NONCE_TIMEOUT"));
    let (recover, effects) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 60.0,
        force: true,
    });
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::BeginDrain { .. })),
        "force recover 應發起 Clear drain"
    );
    assert!(h.core.drain_in_progress(), "Clear drain 應仍在途");

    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    let result = recover
        .try_recv()
        .expect("WorkerStopped 前應收到 force recover 回覆")
        .expect("force recover 應收到 RPC dict");
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(
        result.get("error_code"),
        Some(&PyValue::from("FLUSHED_BY_SHUTDOWN"))
    );
    assert!(shutdown_rx.try_recv().is_err(), "Shutdown waiter 仍須等 WorkerStopped");
    assert!(!h.core.shutdown_complete(), "WorkerStopped 前 actor 不得結束");

    let late = h.feed(ControlEvent::Timer(TimerEvent::ForceRecoverPoll { id: 1, n: 1 }));
    assert!(late.is_empty(), "已沖刷的 force-recover 輪詢不得產生副作用");
    assert!(recover.try_recv().is_err(), "force recover 只能回覆一次");
}

/// CI 293（`shutdown_order::long_file_push_does_not_block_stop` 偶發 `EXCEPTION: session actor stopped`）的交錯：
/// 停機時 drain 收尾執行緒的 `WorkerStopped`（safety lane）先於傳輸 op 的 `OpFinished`（control lane）被 actor 處理。
/// 回條只結算 worker，傳輸的回覆仍掛在 `pending_ops`；此時 actor 若結束，回覆通道隨 core 丟棄，RPC 端只拿到
/// 通用錯誤。OD-62：停機中止的傳輸必須以 OpRunner 映射的 COMMAND_ABORTED_IN_FLIGHT／FLUSHED_BY_RECOVERY 回覆。
#[test]
fn shutdown_receipt_before_transfer_op_finished_keeps_actor_until_reply() {
    use sw_core::file_transfer::{FileTransferKind, FileTransferRequest};
    use sw_proto::pydict;
    use sw_proto::pyjson::PyInt;

    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let req = FileTransferRequest {
        kind: FileTransferKind::Push,
        selector: "COM0".into(),
        source: "agent:t".into(),
        local_path: Some("/l".into()),
        remote_path: "/r".into(),
        chunk_size: 512,
        chunk_timeout_s: None,
        ack_mode: "auto".into(),
    };
    let (transfer, effects) = h.rpc_deferred(SessionRequest::FileTransfer(req));
    let grant = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartOp { grant, .. } => Some(grant.clone()),
            _ => None,
        })
        .expect("file.push 應取得前景槽並產生 StartOp");
    let (reply, shutdown) = crossbeam_channel::bounded(1);
    h.feed(ControlEvent::Shutdown { reply });
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert!(
        shutdown.try_recv().unwrap().unwrap()["ok"].as_bool().unwrap(),
        "Shutdown 的等待者照常於回條時回覆"
    );
    assert!(transfer.try_recv().is_err(), "傳輸的 OpFinished 未到前不得回覆");
    assert!(
        !h.core.shutdown_complete(),
        "傳輸回覆仍待 OpFinished 時 actor 不得結束（結束會丟棄回覆通道）"
    );

    let aborted = pydict! {
        "ok" => false,
        "error_code" => "COMMAND_ABORTED_IN_FLIGHT",
        "chunks_sent" => PyValue::Int(PyInt::Small(1)),
        "chunks_total" => PyValue::Int(PyInt::Small(3)),
    };
    h.feed(ControlEvent::OpFinished {
        op_id: grant.op_id,
        epoch: grant.epoch,
        outcome: OpOutcome::FileTransfer(Ok(aborted.clone())),
        after_rx_seq: None,
    });
    assert_eq!(transfer.try_recv().unwrap().unwrap(), aborted, "OpRunner 的 OD-62 映射原樣回給 RPC");
    assert!(h.core.shutdown_complete(), "傳輸回覆送出後 shutdown 收斂");
}

#[test]
fn stale_reply_context_rejected_after_release() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let cmd = h.start_foreground_command("echo x");
    let grant = h.fence.with(|state| (state.owner_gen, state.fsm_gen));
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).confirmed(cmd.op_id, 1).feed();
    assert_eq!(h.fence.with(|state| state.active_epoch), None);
    let permit = sw_core::tx_writer::TxPermit {
        op_id: cmd.op_id,
        epoch,
        owner_gen: grant.0,
        fsm_gen: grant.1,
        class: sw_core::tx_writer::TxClass::Command,
        source: "agent".into(),
        cmd_id: Some(cmd.cmd_id),
        log: true,
        secret_tx: None,
        input_epoch: None,
        replay_hold: None,
        probe_id: None,
    };
    assert_eq!(
        h.fence
            .with(|state| sw_core::tx_writer::Fence::admit(state, &permit)),
        Err(sw_core::tx_writer::FenceReject::Frozen)
    );
    let response = h
        .rpc(SessionRequest::InteractiveClose {
            interactive_id: "old-lease".into(),
        })
        .unwrap();
    assert_eq!(
        response["error_code"],
        PyValue::from("INTERACTIVE_NOT_FOUND")
    );
}

#[test]
fn release_during_pending_open_bridge_closes_late_handle() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    let (rx, effects) = h.rpc_deferred(release());
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::OpenBridge { .. }))
    );
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    let (_, expected_stop_id) = h.pending_stop();
    assert!(h.core.drain_in_progress());
    let opened = h.opened_bridge(REAL_PATH);
    let late_epoch = opened.epoch;
    let drain = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    assert!(drain.iter().any(|effect| matches!(effect, Effect::BeginDrain { stop_id, epoch } if *stop_id == expected_stop_id && *epoch == late_epoch)));
    h.receipt(late_epoch, expected_stop_id).feed();
    assert!(rx.try_recv().unwrap().unwrap()["ok"].as_bool().unwrap());
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
}

#[test]
fn release_during_pending_open_drain_stalled() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    let (rx, _) = h.rpc_deferred(release());
    h.advance(Duration::from_millis(3001));
    let response = rx.try_recv().unwrap().unwrap();
    session_error(&response, "DRAIN_STALLED");
    assert_eq!(response["drain_stalled"], PyValue::Bool(true));
    assert_eq!(response["drain_timeout_epoch"], PyValue::from(0));
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
}

#[test]
fn release_retry_persists_after_commit_failure() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.state_store
        .fail_next_commit(PalError::io(5, "first commit fails"));
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert!(rx.try_recv().unwrap().is_err());
    let response = h.rpc(release()).unwrap();
    assert_eq!(response["already_released"], PyValue::Bool(true));
    assert!(h.state_store.last_released().contains_key("t:COM0"));
}

#[test]
fn late_receipt_persist_failure_sets_pending_and_retries() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.advance(Duration::from_millis(3001));
    let timeout = rx.try_recv().unwrap().unwrap();
    session_error(&timeout, "DRAIN_STALLED");

    h.state_store
        .fail_next_commit(PalError::io(5, "late receipt commit fails"));
    h.receipt(epoch, stop).feed();
    assert!(rx.try_recv().is_err(), "逾時後的 waiter 不應重複收到回覆");
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    assert!(h.core.release_persist_pending_for_test());
    assert!(h.state_store.last_released().is_empty());

    let retry = h.rpc(release()).unwrap();
    assert_eq!(retry["already_released"], PyValue::Bool(true));
    assert!(!h.core.release_persist_pending_for_test());
    assert!(h.state_store.last_released().contains_key("t:COM0"));
    assert_eq!(h.state_store.commits(), 1);
}

#[test]
fn single_release_persister_waiters_take_over() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.state_store
        .fail_next_commit(PalError::io(5, "first commit fails"));
    h.defer_state_commits();

    let (owner_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let first_commit = h.pending_state_commit_ids();
    assert_eq!(first_commit.len(), 1);

    let (waiter_rx, _) = h.rpc_deferred(release());
    assert!(owner_rx.try_recv().is_err());
    assert!(waiter_rx.try_recv().is_err());
    h.complete_state_commit(first_commit[0]);
    assert!(owner_rx.try_recv().unwrap().is_err());
    assert!(
        waiter_rx.try_recv().is_err(),
        "等待者應接手重試而非一併收到錯誤"
    );

    let retry_commit = h.pending_state_commit_ids();
    assert_eq!(retry_commit.len(), 1, "失敗後應為 waiter 發出第二次 Persist");
    h.complete_state_commit(retry_commit[0]);
    let response = waiter_rx.try_recv().unwrap().unwrap();
    assert_eq!(response["ok"], PyValue::Bool(true));
    assert_eq!(response["already_released"], PyValue::Bool(true));
    assert!(h.state_store.last_released().contains_key("t:COM0"));
}

#[test]
fn device_attach_dedup_same_by_id_inflight() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let (_first, first_effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    let opens = h.fake_device.open_count();
    let second = h
        .rpc(SessionRequest::DeviceAttach { force: false })
        .unwrap();
    session_error(&second, "SESSION_RECOVERING");
    assert!(
        first_effects
            .iter()
            .any(|effect| matches!(effect, Effect::OpenBridge { .. }))
    );
    assert_eq!(h.fake_device.open_count(), opens);
}

// ---- WP5-8 第 2 項（G13，S1X-a-3）：`device.attach` 遇一般 attach 在途回 ok＋session ----
//
// Python 基線（`origin/main:sw_core/session_manager.py`）：
// - `:3384-3398` `_attach_inflight_draining_locked`：在途表命中時，只有 pending drain、by_id 正在 drain、在途 op
//   帶 release 請求或已取消、或 session 已 RELEASED 才算 drain／release 進行中。
// - `:3428-3443`、`:3457-3467`：其餘（probe／login 進行中的一般 attach）回 `{"ok":true,"session"}`；drain／release
//   進行中仍回 `SESSION_RECOVERING`＋`drain_stalled`＋`drain_timeout_epoch`＋`session`（SC-04）。
// - 一般 attach 的 probe／login 期間 `session.bridge` 仍為 None（bridge 只在 `_attach_bridges`／`attach_bridge`，
//   `:4996-5000`），所以不走 `:3421` 的 `already_attached` 分支。
// 對應 Python 測試 `tests/test_s1x_a3_attach_inflight.py:52-144`；回應形狀 `contracts/rpc_schema.json` device.attach。

fn g13_wire(response: &PyDict) -> String {
    sw_proto::pyjson::dumps_dict(response, &sw_proto::pyjson::RPC_WIRE)
}

/// Python `{"ok": True, "session": session.to_public_dict()}`（`session_manager.py:3437`）。
fn g13_ok_session(h: &CoreHarness) -> String {
    let mut expected = PyDict::new();
    expected.insert("ok", PyValue::Bool(true));
    expected.insert("session", PyValue::Dict(h.public()));
    g13_wire(&expected)
}

/// Python drain／release 在途回應（`session_manager.py:3438-3444`），鍵序 ok／error_code／drain_stalled／
/// drain_timeout_epoch／session。
fn g13_recovering(h: &CoreHarness) -> String {
    let public = h.public();
    let mut expected = PyDict::new();
    expected.insert("ok", PyValue::Bool(false));
    expected.insert("error_code", PyValue::from("SESSION_RECOVERING"));
    expected.insert("drain_stalled", public["drain_stalled"].clone());
    expected.insert("drain_timeout_epoch", public["drain_timeout_epoch"].clone());
    expected.insert("session", PyValue::Dict(public));
    g13_wire(&expected)
}

/// 第二次 attach 不得再開埠、再登入、再落盤或再交 manager 解析。
fn g13_attach_side_effects(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|effect| {
            matches!(
                effect,
                Effect::OpenBridge { .. }
                    | Effect::StartLogin { .. }
                    | Effect::Persist { .. }
                    | Effect::Reattach { .. }
            )
        })
        .count()
}

/// 對應 Python `_detached` fixture：DETACHED、裝置在場、沒有 bridge（自動開埠失敗後停 DETACHED）。
fn g13_detached_with_device() -> CoreHarness {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.attach_device();
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Other(PalError::io(5, "open failed"))),
    });
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(h.core.generations().conn_epoch, None);
    h
}

/// 停在一般 attach 的登入途中（bridge 已開、`StartLogin` 已發、`LoginFinished` 未到）。
fn g13_login_in_progress() -> CoreHarness {
    let mut h = g13_detached_with_device();
    let (first_rx, first_effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    assert!(first_effects
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    let effects = h.bridge_ok();
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::StartLogin { .. })),
        "第一次 attach 應進入登入"
    );
    let first = first_rx
        .try_recv()
        .expect("bridge 開啟且 unreleased 落盤後回覆第一次 attach")
        .unwrap();
    assert_eq!(first.get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(nested_session_state(&first), PyValue::from("ATTACHING"));
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    assert!(h.core.generations().conn_epoch.is_some());
    h
}

#[test]
fn wp58_g13_second_attach_during_login_returns_ok_session() {
    // Python `test_second_attach_during_login_returns_ok_session`：第一次 attach 回 ATTACHING 後、probe／login
    // 進行中再呼叫一次 → ok＋session（state=ATTACHING），非 SESSION_RECOVERING，也沒有 `already_attached`。
    let mut h = g13_login_in_progress();
    let opens = h.fake_device.open_count();
    let epoch = h.core.generations().conn_epoch;

    let (second, effects) = h.rpc_full(SessionRequest::DeviceAttach { force: false });
    let second = second.unwrap();
    assert_eq!(second.get("error_code"), None, "{}", g13_wire(&second));
    assert_eq!(second.get("already_attached"), None, "{}", g13_wire(&second));
    assert_eq!(g13_wire(&second), g13_ok_session(&h));
    match second.get("session") {
        Some(PyValue::Dict(session)) => {
            assert_eq!(session.get("state"), Some(&PyValue::from("ATTACHING")));
            assert_eq!(session.get("com"), Some(&PyValue::from("COM0")));
        }
        other => panic!("回應缺少 session dict：{other:?}"),
    }
    assert_eq!(g13_attach_side_effects(&effects), 0);
    assert_eq!(h.fake_device.open_count(), opens);
    assert_eq!(h.core.generations().conn_epoch, epoch);

    // 第一次 attach 的登入照常完成。
    let (epoch, fsm_gen) = (h.epoch(), h.core.generations().fsm_gen);
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(h.public()["state"], PyValue::from("READY"));
}

/// Python `test_inflight_attach_tables_without_drain_return_ok` 的四表參數化，對應 Rust 的五個在途階段。
mod wp58_g13_plain_attach_inflight_returns_ok {
    use super::*;

    /// 對 `force` 兩值各呼叫一次（Python 在途判斷位於 holder 檢查之前，`force` 不影響）：回應逐位元組等於
    /// `{"ok":true,"session"}`，且不新增 `OpenBridge`／`StartLogin`／`Persist`／`Reattach`、不改 state 與 epoch。
    fn assert_plain_inflight_ok(h: &mut CoreHarness, phase: &str) {
        for force in [false, true] {
            let opens = h.fake_device.open_count();
            let epoch = h.core.generations().conn_epoch;
            let state = h.public()["state"].clone();
            let (response, effects) = h.rpc_full(SessionRequest::DeviceAttach { force });
            let response = response.unwrap();
            assert_eq!(
                g13_wire(&response),
                g13_ok_session(h),
                "{phase}（force={force}）應回 ok＋session"
            );
            assert_eq!(
                g13_attach_side_effects(&effects),
                0,
                "{phase}（force={force}）不得重複開埠或登入"
            );
            assert_eq!(h.fake_device.open_count(), opens, "{phase}（force={force}）");
            assert_eq!(h.core.generations().conn_epoch, epoch, "{phase}（force={force}）");
            assert_eq!(h.public()["state"], state, "{phase}（force={force}）");
        }
    }

    #[test]
    fn reattach_pending() {
        // 待開埠：clear 收尾後交 manager 再解析（`Effect::Reattach`），ATTACHING、尚未送 `OpenBridge`。
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let (_clear_rx, _) = h.rpc_deferred(SessionRequest::Clear);
        let (epoch, stop) = h.pending_stop();
        let effects = h.receipt(epoch, stop).feed();
        assert!(effects
            .iter()
            .any(|effect| matches!(effect, Effect::Reattach { .. })));
        assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
        assert_eq!(h.core.generations().conn_epoch, None);
        assert_plain_inflight_ok(&mut h, "待開埠");

        // 原流程照常：manager 再解析後只開一次埠。
        let effects = h.feed(ControlEvent::DeviceAttached {
            by_id: DEVICE_BY_ID.into(),
            real_path: REAL_PATH.into(),
        });
        let opens = effects
            .iter()
            .filter(|effect| matches!(effect, Effect::OpenBridge { .. }))
            .count();
        assert_eq!(opens, 1);
    }

    #[test]
    fn hotplug_opening() {
        // 開埠中（自動 attach）：`DeviceAttached` 已送 `OpenBridge`、`BridgeOpened` 未到。
        let mut h = CoreHarness::new(SHELL_PROFILE);
        let effects = h.feed(ControlEvent::DeviceAttached {
            by_id: DEVICE_BY_ID.into(),
            real_path: REAL_PATH.into(),
        });
        assert!(effects
            .iter()
            .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
        assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
        assert_plain_inflight_ok(&mut h, "自動 attach 開埠中");

        let effects = h.bridge_ok();
        assert!(effects
            .iter()
            .any(|effect| matches!(effect, Effect::StartLogin { .. })));
    }

    #[test]
    fn manual_opening() {
        // 開埠中（`device.attach` 發起）：對應 Python `_attach_ops`；Python 此時 state 仍為 DETACHED
        // （`:3599` 開埠成功後才設 ATTACHING），Rust 同樣維持原 state。
        let mut h = g13_detached_with_device();
        let (first_rx, first_effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
        assert!(first_effects
            .iter()
            .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
        assert!(first_rx.try_recv().is_err(), "開埠完成前不回覆第一次 attach");
        assert_plain_inflight_ok(&mut h, "device.attach 開埠中");

        h.bridge_ok();
        let first = first_rx.try_recv().unwrap().unwrap();
        assert_eq!(first.get("ok"), Some(&PyValue::Bool(true)));
        assert_eq!(nested_session_state(&first), PyValue::from("ATTACHING"));
    }

    #[test]
    fn opened_commit_pending() {
        // 已開埠、等 unreleased 落盤：對應 Python `_preopened_ports`（開埠成功後、`_save_state` 與 attach thread 接手前）。
        let mut h = g13_detached_with_device();
        h.defer_state_commits();
        let (first_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
        h.bridge_ok();
        let commits = h.pending_state_commit_ids();
        assert_eq!(commits.len(), 1, "開埠後應先落盤 unreleased");
        assert!(first_rx.try_recv().is_err());
        assert_plain_inflight_ok(&mut h, "已開埠等落盤");
        assert_eq!(h.pending_state_commit_ids(), commits, "第二次 attach 不得再落盤");

        let effects = h.complete_state_commit(commits[0]);
        assert!(effects
            .iter()
            .any(|effect| matches!(effect, Effect::StartLogin { .. })));
        let first = first_rx.try_recv().unwrap().unwrap();
        assert_eq!(first.get("ok"), Some(&PyValue::Bool(true)));
    }

    #[test]
    fn login_in_progress() {
        // bridge 已開但登入未完成：對應 Python `_attach_bridges`（`session.bridge` 仍為 None）。
        let mut h = g13_login_in_progress();
        assert_plain_inflight_ok(&mut h, "登入中");

        let (epoch, fsm_gen) = (h.epoch(), h.core.generations().fsm_gen);
        h.feed(ControlEvent::LoginFinished {
            epoch,
            fsm_gen,
            result: LoginOutcome::Ready,
            after_rx_seq: None,
        });
        assert_eq!(h.public()["state"], PyValue::from("READY"));
    }
}

/// Python `test_inflight_attach_with_release_request_keeps_recovering`：release 進行中（或 session 仍 RELEASED）時，
/// attach 在途仍回 SESSION_RECOVERING（SC-04）。
mod wp58_g13_release_inflight_keeps_recovering {
    use super::*;

    fn assert_recovering(h: &mut CoreHarness, phase: &str) {
        let opens = h.fake_device.open_count();
        let (response, effects) = h.rpc_full(SessionRequest::DeviceAttach { force: false });
        let response = response.unwrap();
        assert_eq!(g13_wire(&response), g13_recovering(h), "{phase}");
        assert_eq!(g13_attach_side_effects(&effects), 0, "{phase}");
        assert_eq!(h.fake_device.open_count(), opens, "{phase}");
    }

    #[test]
    fn release_during_manual_open() {
        // 對應 Python 在途 op 帶 `release_request`：device.attach 開埠途中收到 release。
        let mut h = g13_detached_with_device();
        let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
        let (_release_rx, _) = h.rpc_deferred(release());
        session_error(&attach_rx.try_recv().unwrap().unwrap(), "SESSION_RECOVERING");
        assert!(h.core.drain_in_progress());
        assert_recovering(&mut h, "device.attach 開埠途中 release");
    }

    #[test]
    fn release_during_login() {
        let mut h = g13_login_in_progress();
        let (_release_rx, _) = h.rpc_deferred(release());
        assert!(h.core.drain_in_progress());
        assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
        assert_recovering(&mut h, "登入途中 release");
    }

    #[test]
    fn released_attach_opening() {
        // 對應 Python `session.state == "RELEASED"`：自 RELEASED 發起的 attach 仍在開埠。
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let (_rx, _) = h.rpc_deferred(release());
        let (epoch, stop) = h.pending_stop();
        h.receipt(epoch, stop).feed();
        let (_first, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
        assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
        assert_recovering(&mut h, "RELEASED 開埠中");
    }

    #[test]
    fn released_attach_commit_pending() {
        // 自 RELEASED 開埠成功、unreleased 尚未落盤：Rust state 仍為 RELEASED（落盤失敗會退回 RELEASED），
        // 依 Python `_attach_inflight_draining_locked` 的 RELEASED 判斷仍屬 release 進行中。
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let (_rx, _) = h.rpc_deferred(release());
        let (epoch, stop) = h.pending_stop();
        h.receipt(epoch, stop).feed();
        h.defer_state_commits();
        let (_first, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
        h.bridge_ok();
        assert_eq!(h.pending_state_commit_ids().len(), 1);
        assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
        assert_recovering(&mut h, "RELEASED 開埠後等落盤");
    }
}

/// Python `test_inflight_attach_while_draining_keeps_recovering`：by_id 正在 drain 時仍回 SESSION_RECOVERING，
/// 並完整帶出 `drain_stalled`、`drain_timeout_epoch`、`session`。
mod wp58_g13_inflight_attach_while_draining_keeps_recovering {
    use super::*;

    #[test]
    fn clear_drain_during_open() {
        // 開埠途中 clear：pending open stop（drain 在途、bridge 尚未接上）。
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.attach_device();
        let (_clear_rx, _) = h.rpc_deferred(SessionRequest::Clear);
        assert!(h.core.drain_in_progress());
        let opens = h.fake_device.open_count();
        let (response, effects) = h.rpc_full(SessionRequest::DeviceAttach { force: false });
        let response = response.unwrap();
        assert_eq!(g13_wire(&response), g13_recovering(&h));
        assert_eq!(response.get("drain_stalled"), Some(&PyValue::Bool(false)));
        assert_eq!(g13_attach_side_effects(&effects), 0);
        assert_eq!(h.fake_device.open_count(), opens);
    }

    #[test]
    fn stalled_clear_drain_during_login() {
        // 登入途中 clear 且 drain 逾時：`drain_stalled=true`、`drain_timeout_epoch` 前進，兩欄與 session 原樣帶出。
        let mut h = g13_login_in_progress();
        let (_clear_rx, _) = h.rpc_deferred(SessionRequest::Clear);
        assert!(h.core.drain_in_progress());
        h.advance(Duration::from_millis(3001));
        assert_eq!(h.public()["drain_stalled"], PyValue::Bool(true));
        assert_ne!(h.public()["drain_timeout_epoch"], PyValue::Null);
        let opens = h.fake_device.open_count();
        let (response, effects) = h.rpc_full(SessionRequest::DeviceAttach { force: false });
        let response = response.unwrap();
        assert_eq!(g13_wire(&response), g13_recovering(&h));
        assert_eq!(response.get("drain_stalled"), Some(&PyValue::Bool(true)));
        assert_eq!(
            response.get("drain_timeout_epoch"),
            Some(&h.public()["drain_timeout_epoch"])
        );
        assert_eq!(g13_attach_side_effects(&effects), 0);
        assert_eq!(h.fake_device.open_count(), opens);
    }
}

/// 審查 P8-140c92e-1：Python `attach_device` 的檢查順序為 drain → `already_attached` → `by_id not in self._devices`
/// → 在途表（`origin/main:sw_core/session_manager.py:3410-3443`）。`update_devices`（`:4022-4030`）先把
/// `_devices` 換成新快照，所以在途 attach 期間裝置已拔除時，第二次 `device.attach` 一律回 `DEVICE_NOT_PRESENT`
/// （先於在途表的 ok／SESSION_RECOVERING 分流，含 RELEASED），且不得重複開埠。
mod wp58_g13_inflight_attach_after_removal_returns_not_present {
    use super::*;

    /// Python `{"ok": False, "error_code": "DEVICE_NOT_PRESENT", "selector": selector, "device_by_id": by_id}`（`:3424`）。
    fn g13_not_present() -> String {
        let mut expected = PyDict::new();
        expected.insert("ok", PyValue::Bool(false));
        expected.insert("error_code", PyValue::from("DEVICE_NOT_PRESENT"));
        expected.insert("selector", PyValue::from("COM0"));
        expected.insert("device_by_id", PyValue::from(DEVICE_BY_ID));
        g13_wire(&expected)
    }

    /// manager 的拔除順序（`session_manager.rs` 先送 `DeviceMissing` 再送 `DeviceDetached`，對應 Python
    /// `_mark_missing_devices_locked`，審查 F60）。
    fn remove_device(h: &mut CoreHarness) {
        h.feed(ControlEvent::DeviceMissing);
        h.feed(ControlEvent::DeviceDetached {
            by_id: DEVICE_BY_ID.into(),
            reason: DetachReason::Removed,
        });
    }

    /// 對 `force` 兩值各呼叫一次（Python 的裝置在場檢查位於 holder 檢查之前，`force` 不影響）：回應逐位元組等於
    /// `DEVICE_NOT_PRESENT`，且不新增 `OpenBridge`／`StartLogin`／`Persist`／`Reattach`、不改 state。
    fn assert_not_present(h: &mut CoreHarness, phase: &str) {
        for force in [false, true] {
            let opens = h.fake_device.open_count();
            let state = h.public()["state"].clone();
            let (response, effects) = h.rpc_full(SessionRequest::DeviceAttach { force });
            let response = response.unwrap();
            assert_eq!(
                g13_wire(&response),
                g13_not_present(),
                "{phase}（force={force}）應回 DEVICE_NOT_PRESENT"
            );
            assert_eq!(
                g13_attach_side_effects(&effects),
                0,
                "{phase}（force={force}）不得重複開埠或登入"
            );
            assert_eq!(h.fake_device.open_count(), opens, "{phase}（force={force}）");
            assert_eq!(h.public()["state"], state, "{phase}（force={force}）");
        }
    }

    #[test]
    fn manual_opening_device_detached_only() {
        // 審查原情境：DETACHED、device.attach 開埠中，只收到 `DeviceDetached{Removed}`（state 為 DETACHED，
        // 不走 begin_stop，`pending_attach` 留著）。
        let mut h = g13_detached_with_device();
        let (first_rx, first_effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
        assert!(first_effects
            .iter()
            .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
        h.feed(ControlEvent::DeviceDetached {
            by_id: DEVICE_BY_ID.into(),
            reason: DetachReason::Removed,
        });
        assert!(!h.core.drain_in_progress());
        assert!(first_rx.try_recv().is_err(), "開埠完成前不回覆第一次 attach");
        assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
        assert_not_present(&mut h, "device.attach 開埠中拔除（僅 DeviceDetached）");
    }

    #[test]
    fn manual_opening() {
        let mut h = g13_detached_with_device();
        let (_first_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
        remove_device(&mut h);
        assert!(!h.core.drain_in_progress());
        assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
        assert_not_present(&mut h, "device.attach 開埠中拔除");
    }

    #[test]
    fn hotplug_opening() {
        // 自動 attach 開埠中拔除：開埠仍在途。裁決 v053 的 O5（BC-40）起，`DeviceMissing` 不再直接把 ATTACHING 收回
        // DETACHED，狀態等在途的開埠結算才改；沒有建立停止，第二次 attach 的回應不變。
        let mut h = CoreHarness::new(SHELL_PROFILE);
        let effects = h.feed(ControlEvent::DeviceAttached {
            by_id: DEVICE_BY_ID.into(),
            real_path: REAL_PATH.into(),
        });
        assert!(effects
            .iter()
            .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
        remove_device(&mut h);
        assert!(!h.core.drain_in_progress());
        assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
        assert_not_present(&mut h, "自動 attach 開埠中拔除");
        h.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(OpenFailure::Cancelled),
        });
        assert_eq!(h.public()["state"], PyValue::from("DETACHED"), "開埠結算後");
        assert_eq!(h.public()["last_error"], PyValue::from("DEVICE_REMOVED"));
    }

    #[test]
    fn opened_commit_pending() {
        // 已開埠等 unreleased 落盤時拔除：對應 Python `_preopened_ports`。
        let mut h = g13_detached_with_device();
        h.defer_state_commits();
        let (_first_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
        h.bridge_ok();
        let commits = h.pending_state_commit_ids();
        assert_eq!(commits.len(), 1, "開埠後應先落盤 unreleased");
        remove_device(&mut h);
        assert!(!h.core.drain_in_progress());
        assert_not_present(&mut h, "已開埠等落盤時拔除");
        assert_eq!(h.pending_state_commit_ids(), commits, "第二次 attach 不得再落盤");
    }

    #[test]
    fn released_attach_opening() {
        // 自 RELEASED 發起的 attach 開埠中拔除：Python 的裝置在場檢查先於 `_attach_inflight_draining_locked`
        // 的 RELEASED 判斷，回 DEVICE_NOT_PRESENT 而非 SESSION_RECOVERING。
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let (_rx, _) = h.rpc_deferred(release());
        let (epoch, stop) = h.pending_stop();
        h.receipt(epoch, stop).feed();
        let (_first, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
        remove_device(&mut h);
        assert!(!h.core.drain_in_progress());
        assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
        assert_not_present(&mut h, "RELEASED 開埠中拔除");
    }
}

// ---- WP5-8 第 3 項（G14，S1X-a-7）：clear 收尾在裝置在場時立即回報 `last_error=null` ----
//
// Python 基線（`origin/main:sw_core/session_manager.py`）：
// - 有 bridge（drain）：`_begin_drain_locked` `:2778-2779` 於 drain 進行中設 RECOVERING＋`last_error="CLEARED"`；
//   `_complete_drain` `:2939-2953` 先設 DETACHED＋`CLEARED`，`job.kind == "clear"` 且 by_id 在 `_devices` 時改為
//   `state="ATTACHING"`、`last_error=None`，再 `_spawn_attach`；`clear_session` `:3065-3082` 於 `_await_drain` 後
//   組回應，所以回應與即時狀態都是 ATTACHING＋null，不必等新的 `DeviceAttached`（裁決 D6，取代審查 F97）。
// - 無 bridge：`clear_session` `:3059-3064`，裝置在場 ATTACHING＋None，不在場 DETACHED＋`CLEARED`。
// 對應 Python `tests/test_s1x_a7_drain_fields.py:64-93`；該檔要求的 detached_at 更新與 reprobe 歸零見下方 G15 段。

/// clear 回應＝Python `{"ok": True, "session": session.to_public_dict()}`（同一時點逐位元組相同），並核對即時狀態。
fn g14_assert_clear(reply: &PyDict, h: &CoreHarness, state: &str, last_error: PyValue) {
    assert_eq!(g13_wire(reply), g13_ok_session(h), "clear 回應須為 ok＋同一時點公開欄位");
    let public = h.public();
    assert_eq!(public["state"], PyValue::from(state), "{}", g13_wire(&public));
    assert_eq!(public["last_error"], last_error, "{}", g13_wire(&public));
}

fn g14_has_reattach(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::Reattach { .. }))
}

fn g14_has_open_bridge(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { .. }))
}

#[test]
fn wp58_g14_clear_present_returns_null_before_reattach() {
    // Python `test_clear_with_device_present_clears_last_error`：READY（有 bridge）→ clear → drain 收尾後回應與
    // 即時狀態為 ATTACHING＋null。此處完成 drain receipt，但不投遞 manager 再解析後的 `DeviceAttached`。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (rx, _) = h.rpc_deferred(SessionRequest::Clear);
    assert!(rx.try_recv().is_err(), "drain 回條前不得回覆 clear");
    let during = h.public();
    assert_eq!(during["state"], PyValue::from("RECOVERING"));
    assert_eq!(
        during["last_error"],
        PyValue::from("CLEARED"),
        "drain 進行中維持 CLEARED（`_begin_drain_locked`）"
    );
    let (epoch, stop) = h.pending_stop();
    let effects = h.receipt(epoch, stop).feed();
    assert!(g14_has_reattach(&effects), "裝置在場需交 manager 再解析後 attach");
    assert!(!g14_has_open_bridge(&effects), "再解析前不得直接開埠");
    let reply = rx.try_recv().expect("drain 收尾後回覆 clear").expect("ok");
    g14_assert_clear(&reply, &h, "ATTACHING", PyValue::Null);

    // 再解析後的 DeviceAttached 仍被接受並開埠，last_error 維持 null。
    let effects = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert!(g14_has_open_bridge(&effects), "ATTACHING（等待再 attach）須接受 DeviceAttached 並開埠");
    assert_eq!(h.public()["last_error"], PyValue::Null);
}

#[test]
fn wp58_g14_clear_absent_keeps_cleared() {
    // Python `test_clear_without_device_keeps_cleared`：READY（有 bridge）時裝置已不在 `_devices`（tick 只記錄、
    // 不動有 bridge 的 session）→ clear → drain 收尾後 DETACHED＋CLEARED，不 `_spawn_attach`。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.feed(ControlEvent::DeviceMissing);
    assert_eq!(h.public()["state"], PyValue::from("READY"), "有 bridge 時 tick 不動 session");
    let (rx, _) = h.rpc_deferred(SessionRequest::Clear);
    assert!(rx.try_recv().is_err(), "drain 回條前不得回覆 clear");
    let (epoch, stop) = h.pending_stop();
    let effects = h.receipt(epoch, stop).feed();
    assert!(!g14_has_reattach(&effects) && !g14_has_open_bridge(&effects), "裝置不在不得再 attach");
    let reply = rx.try_recv().expect("drain 收尾後回覆 clear").expect("ok");
    g14_assert_clear(&reply, &h, "DETACHED", PyValue::from("CLEARED"));
}

#[test]
fn wp58_g14_clear_present_without_worker_returns_null() {
    // 無 worker 對照（Python `clear_session` `:3059-3064`）：DETACHED、裝置在場、沒有 bridge → 立即回覆
    // ATTACHING＋null，交 manager 再解析、不直接開埠。
    let mut h = g13_detached_with_device();
    assert_ne!(h.public()["last_error"], PyValue::Null, "前置：開埠失敗留有錯誤");
    let (rx, effects) = h.rpc_deferred(SessionRequest::Clear);
    assert!(g14_has_reattach(&effects), "裝置在場需交 manager 再解析後 attach");
    assert!(!g14_has_open_bridge(&effects), "再解析前不得直接開埠");
    let reply = rx.try_recv().expect("無 bridge 立即回覆").expect("ok");
    g14_assert_clear(&reply, &h, "ATTACHING", PyValue::Null);
}

#[test]
fn wp58_g14_clear_absent_without_worker_keeps_cleared() {
    // 無 worker 對照：DETACHED、沒有 bridge、裝置已不在 → 立即回覆 DETACHED＋CLEARED，不再 attach。
    let mut h = g13_detached_with_device();
    h.feed(ControlEvent::DeviceMissing);
    let (rx, effects) = h.rpc_deferred(SessionRequest::Clear);
    assert!(!g14_has_reattach(&effects) && !g14_has_open_bridge(&effects), "裝置不在不得再 attach");
    let reply = rx.try_recv().expect("無 bridge 立即回覆").expect("ok");
    g14_assert_clear(&reply, &h, "DETACHED", PyValue::from("CLEARED"));
}

// ---- WP5-8 第 4 項（G15，S1X-a-7）：release／clear 收尾更新 `detached_at` 並重置 reprobe 進度 ----
//
// Python 基線（`origin/main:sw_core/session_manager.py`）：
// - 有 bridge（drain）：`_complete_drain` release 分支 `:2920-2927` 設 RELEASED＋`released_*`，並比照 0.3.2
//   `detached_at = now_iso()`＋`_reset_reprobe_progress_locked`；clear 分支 `:2936-2953` 設 DETACHED＋
//   `detached_at = now_iso()`＋reset，裝置在場再改 ATTACHING＋`last_error=None`。
// - 無 bridge：release `:3176-3183` 與 clear `:3059-3064` 經 `_detach_session_locked` `:2702-2707`
//   （`detached_at`＋reset）。
// - reset＝`SessionRuntime.reset_reprobe_progress` `:651-654`：attempts=0、`next_reprobe_at=None`、exhausted=False。
// - 已 RELEASED 的冪等 release（`:3139-3141`；開埠在途 `_finish_attach_op` `:4343-4348` 只在非 RELEASED 才
//   detach）不更新 `detached_at`、`released_at`、`released_by`、`released_reason`。
// 對應 Python `tests/test_s1x_a7_drain_fields.py:49-93`；fixture 以真實 tick／登入結果事件累積 reprobe 進度，
// 不以預設為零的新 session 代替。

/// 第一個 `StartLogin` 的 `(epoch, fsm_gen)`。
fn g15_start_login(effects: &[Effect]) -> Option<(u64, u64)> {
    effects.iter().find_map(|effect| match effect {
        Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
        _ => None,
    })
}

/// 逐秒推進 FakeClock 並收集 Tick 效果。
fn g15_advance(h: &mut CoreHarness, secs: u64) -> Vec<Effect> {
    let mut all = Vec::new();
    for _ in 0..secs {
        all.extend(h.advance(Duration::from_secs(1)));
    }
    all
}

/// 對應 Python `_ready` fixture 的舊欄位：`detached_at` 為舊時間戳、`reprobe_attempts=2`、`reprobe_exhausted=True`。
/// 1. 自動開埠失敗 → DETACHED（`set_state` 寫入舊 `detached_at`）。
/// 2. 手動 attach → 登入未就緒 → ATTACHED＋`PROMPT_UNAVAILABLE`（不經 DETACHED，`detached_at` 維持舊值）。
/// 3. 第一次自動重探失敗 → attempts=1；第二次 RX 尾行為 bootloader → attempts=2＋exhausted＋`BOOTLOADER_STUCK`。
///
/// 回傳舊 `detached_at`；bridge 仍在（release／clear 走 drain）。
fn g15_attached_with_reprobe_history() -> (CoreHarness, PyValue) {
    let mut h = g13_detached_with_device();
    let old_detached_at = h.public()["detached_at"].clone();
    assert!(
        matches!(old_detached_at, PyValue::Str(_)),
        "前置：開埠失敗後 detached_at 已寫入：{old_detached_at:?}"
    );
    let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    let effects = h.bridge_ok();
    let (epoch, fsm_gen) = g15_start_login(&effects).expect("手動 attach 進入登入");
    assert_eq!(attach_rx.try_recv().unwrap().unwrap()["ok"], PyValue::Bool(true));
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        after_rx_seq: None,
    });
    assert_eq!(h.public()["state"], PyValue::from("ATTACHED"));

    let (epoch, fsm_gen) =
        g15_start_login(&g15_advance(&mut h, 4)).expect("ATTACHED＋PROMPT_UNAVAILABLE 自動重探");
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        after_rx_seq: None,
    });
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(1));

    let (epoch, fsm_gen) = g15_start_login(&g15_advance(&mut h, 3)).expect("退避後第二次自動重探");
    let now = sw_pal::traits::Clock::mono_ns(&*h.clock);
    h.rx.append(b"\r\n=> ", now, epoch, 9_999);
    h.rx(b"\r\n=> ");
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::NotReady("SHELL_PROMPT_TIMEOUT".into()),
        after_rx_seq: None,
    });
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("ATTACHED"));
    assert_eq!(public["last_error"], PyValue::from("BOOTLOADER_STUCK"));
    assert_eq!(public["reprobe_attempts"], PyValue::from(2), "前置：attempts 非零");
    assert_eq!(public["reprobe_exhausted"], PyValue::Bool(true), "前置：exhausted");
    assert_eq!(public["detached_at"], old_detached_at, "前置：ATTACHED 期間 detached_at 未變");
    assert!(h.core.generations().conn_epoch.is_some(), "前置：bridge 仍在");
    (h, old_detached_at)
}

/// 無 bridge 版：透過正式 UART reader 錯誤與後續開埠失敗建立 DETACHED，保留既有重探歷史。
/// 1. 開埠成功、ATTACHED 自動重探失敗，建立 `attempts=1`／`next_reprobe_at`。
/// 2. 正式 `UartIoError` 路徑排空 bridge，再發出重新開埠效果。
/// 3. 開埠失敗後停在 DETACHED，沒有 bridge；不合成登入錯誤字串。
fn g15_detached_with_reprobe_history() -> (CoreHarness, PyValue) {
    let mut h = g13_detached_with_device();
    let old_detached_at = h.public()["detached_at"].clone();
    let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    let fx = h.bridge_ok();
    let (epoch, fsm_gen) = g15_start_login(&fx).expect("手動 attach 進入登入");
    assert_eq!(attach_rx.try_recv().unwrap().unwrap()["ok"], PyValue::Bool(true));
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        after_rx_seq: None,
    });
    assert_eq!(h.public()["state"], PyValue::from("ATTACHED"));

    let (probe_epoch, probe_fsm_gen) =
        g15_start_login(&g15_advance(&mut h, 4)).expect("ATTACHED＋PROMPT_UNAVAILABLE 自動重探");
    h.feed(ControlEvent::LoginFinished {
        epoch: probe_epoch,
        fsm_gen: probe_fsm_gen,
        result: LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        after_rx_seq: None,
    });
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(1), "前置：已有一次重探失敗");
    assert!(matches!(h.public()["next_reprobe_at"], PyValue::Float(_)), "前置：有既存退避期限");

    // 以 reader 對 actor 的正式錯誤事件終止 bridge；不以合成 LoginOutcome 讓狀態進入 DETACHED。
    let reader_epoch = h.core.generations().conn_epoch.expect("reader error 前仍有 bridge");
    h.feed(ControlEvent::UartIoError {
        epoch: reader_epoch,
        reason: "SERIAL_READ:5".into(),
    });
    let (stop_epoch, stop) = h.pending_stop();
    let effects = h.receipt(stop_epoch, stop).feed();
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "reader drain 收尾後應走既有 known-device reopen 路徑"
    );
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Other(PalError::io(5, "open failed"))),
    });
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("DETACHED"));
    assert_eq!(public["reprobe_attempts"], PyValue::from(1), "前置：reader drain 保留已累積的重探次數");
    assert!(
        matches!(public["next_reprobe_at"], PyValue::Float(_)),
        "前置：reader drain 保留既有 next_reprobe_at：{:?}",
        public["next_reprobe_at"]
    );
    assert!(matches!(public["detached_at"], PyValue::Str(_)));
    assert_eq!(h.core.generations().conn_epoch, None, "前置：沒有 bridge");
    assert!(!h.core.drain_in_progress(), "前置：沒有開埠在途");
    (h, old_detached_at)
}

/// 推進 FakeClock 與 wall，讓收尾寫入的時間戳可與舊值區分。
fn g15_move_time(h: &mut CoreHarness) {
    g15_advance(h, 1);
    h.jump_wall_us(5_000_000);
}

fn g15_now_iso(h: &CoreHarness) -> PyValue {
    PyValue::from(format!("wall-us-{}", h.wall_us()))
}

/// reprobe 三欄已歸零（Python `reset_reprobe_progress`）。
fn g15_assert_reprobe_reset(public: &PyDict, case: &str) {
    assert_eq!(public["reprobe_attempts"], PyValue::from(0), "{case}：{}", g13_wire(public));
    assert_eq!(public["reprobe_exhausted"], PyValue::Bool(false), "{case}：{}", g13_wire(public));
    assert_eq!(public["next_reprobe_at"], PyValue::Null, "{case}：{}", g13_wire(public));
}

fn g15_assert_released(reply: &PyDict, h: &CoreHarness, old_detached_at: &PyValue, case: &str) {
    assert_eq!(reply["ok"], PyValue::Bool(true), "{case}：{}", g13_wire(reply));
    let public = h.public();
    assert_eq!(reply["session"], PyValue::Dict(public.clone()), "{case}：回應 session＝即時公開欄位");
    assert_eq!(public["state"], PyValue::from("RELEASED"), "{case}");
    assert_eq!(public["last_error"], PyValue::from("RELEASED"), "{case}");
    assert_ne!(&public["detached_at"], old_detached_at, "{case}：detached_at 須更新");
    assert_eq!(public["detached_at"], g15_now_iso(h), "{case}：detached_at＝收尾時刻");
    assert_eq!(public["released_at"], g15_now_iso(h), "{case}：released_at＝收尾時刻");
    g15_assert_reprobe_reset(&public, case);
    assert!(
        h.state_store.last_released().contains_key("t:COM0"),
        "{case}：release 已落盤"
    );
}

#[test]
fn wp58_g15_release_refreshes_detached_at_and_resets_reprobe() {
    // Python `test_release_refreshes_detached_at_and_resets_reprobe`：有 bridge 的 release 走 drain，
    // receipt 與落盤完成後 RELEASED、detached_at 更新、reprobe 歸零、last_error=RELEASED。
    let (mut h, old_detached_at) = g15_attached_with_reprobe_history();
    g15_move_time(&mut h);
    let (rx, _) = h.rpc_deferred(release());
    assert!(rx.try_recv().is_err(), "drain 回條前不得回覆 release");
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).handle_closed(true).feed();
    let reply = rx.try_recv().expect("drain 收尾後回覆 release").expect("ok");
    g15_assert_released(&reply, &h, &old_detached_at, "drain release");
}

#[test]
fn wp58_g15_release_without_worker_refreshes_detached_at_and_resets_reprobe() {
    // 無 bridge 對照（Python `release_device` `:3176-3183` → `_detach_session_locked`）。
    let (mut h, old_detached_at) = g15_detached_with_reprobe_history();
    g15_move_time(&mut h);
    let (rx, _) = h.rpc_deferred(release());
    let reply = rx.try_recv().expect("無 bridge 立即回覆 release").expect("ok");
    g15_assert_released(&reply, &h, &old_detached_at, "無 worker release");
}

#[test]
fn wp58_g15_clear_present_refreshes_detached_at_and_resets_reprobe() {
    // Python `test_clear_with_device_present_clears_last_error`：state=ATTACHING、last_error=None、
    // detached_at 更新、reprobe_attempts=0（另核對 exhausted／next_reprobe_at 也歸零）。
    let (mut h, old_detached_at) = g15_attached_with_reprobe_history();
    g15_move_time(&mut h);
    let (rx, _) = h.rpc_deferred(SessionRequest::Clear);
    assert!(rx.try_recv().is_err(), "drain 回條前不得回覆 clear");
    let (epoch, stop) = h.pending_stop();
    let effects = h.receipt(epoch, stop).feed();
    assert!(g14_has_reattach(&effects), "裝置在場需交 manager 再解析後 attach");
    let reply = rx.try_recv().expect("drain 收尾後回覆 clear").expect("ok");
    g14_assert_clear(&reply, &h, "ATTACHING", PyValue::Null);
    let public = h.public();
    assert_ne!(public["detached_at"], old_detached_at, "detached_at 須更新");
    assert_eq!(public["detached_at"], g15_now_iso(&h), "detached_at＝收尾時刻");
    g15_assert_reprobe_reset(&public, "drain clear（裝置在場）");
}

#[test]
fn wp58_g15_clear_absent_keeps_cleared_and_resets_reprobe() {
    // Python `test_clear_without_device_keeps_cleared`：state=DETACHED、last_error=CLEARED；`_complete_drain`
    // `:2936-2949` 同樣更新 detached_at 並 reset（不論裝置是否在場）。
    let (mut h, old_detached_at) = g15_attached_with_reprobe_history();
    h.feed(ControlEvent::DeviceMissing);
    g15_move_time(&mut h);
    let (rx, _) = h.rpc_deferred(SessionRequest::Clear);
    let (epoch, stop) = h.pending_stop();
    let effects = h.receipt(epoch, stop).feed();
    assert!(!g14_has_reattach(&effects) && !g14_has_open_bridge(&effects), "裝置不在不得再 attach");
    let reply = rx.try_recv().expect("drain 收尾後回覆 clear").expect("ok");
    g14_assert_clear(&reply, &h, "DETACHED", PyValue::from("CLEARED"));
    let public = h.public();
    assert_ne!(public["detached_at"], old_detached_at, "detached_at 須更新");
    assert_eq!(public["detached_at"], g15_now_iso(&h), "detached_at＝收尾時刻");
    g15_assert_reprobe_reset(&public, "drain clear（裝置不在）");
}

#[test]
fn wp58_g15_clear_without_worker_refreshes_detached_at_and_resets_reprobe() {
    // 無 bridge 對照（Python `clear_session` `:3059-3064`：`_detach_session_locked` `:2702-2707` 無條件寫
    // `detached_at`＋reset 後再 reset）：裝置在場 ATTACHING＋None、不在場 DETACHED＋CLEARED，兩路 detached_at
    // 皆更新（即使原本已是 DETACHED）、reprobe 皆歸零。
    let (mut h, old_detached_at) = g15_detached_with_reprobe_history();
    g15_move_time(&mut h);
    let (rx, effects) = h.rpc_deferred(SessionRequest::Clear);
    assert!(g14_has_reattach(&effects), "裝置在場需交 manager 再解析後 attach");
    let reply = rx.try_recv().expect("無 bridge 立即回覆").expect("ok");
    g14_assert_clear(&reply, &h, "ATTACHING", PyValue::Null);
    let public = h.public();
    assert_ne!(public["detached_at"], old_detached_at, "裝置在場：detached_at 須更新");
    assert_eq!(public["detached_at"], g15_now_iso(&h), "裝置在場：detached_at＝收尾時刻");
    g15_assert_reprobe_reset(&public, "無 worker clear（裝置在場）");

    let (mut h, old_detached_at) = g15_detached_with_reprobe_history();
    h.feed(ControlEvent::DeviceMissing);
    g15_move_time(&mut h);
    let (rx, effects) = h.rpc_deferred(SessionRequest::Clear);
    assert!(!g14_has_reattach(&effects) && !g14_has_open_bridge(&effects), "裝置不在不得再 attach");
    let reply = rx.try_recv().expect("無 bridge 立即回覆").expect("ok");
    g14_assert_clear(&reply, &h, "DETACHED", PyValue::from("CLEARED"));
    let public = h.public();
    assert_ne!(public["detached_at"], old_detached_at, "裝置不在：detached_at 須更新");
    assert_eq!(public["detached_at"], g15_now_iso(&h), "裝置不在：detached_at＝收尾時刻");
    g15_assert_reprobe_reset(&public, "無 worker clear（裝置不在）");
}

/// release 的 provenance 欄位（重複 release 不得改寫）。
fn g15_provenance(h: &CoreHarness) -> Vec<(&'static str, PyValue)> {
    let public = h.public();
    ["released_by", "released_at", "released_reason", "detached_at", "last_error", "state"]
        .into_iter()
        .map(|key| (key, public[key].clone()))
        .collect()
}

#[test]
fn wp58_g15_repeat_release_keeps_provenance() {
    // 已 RELEASED 的冪等 release（Python `release_device` `:3139-3141` → `already_released`）不 detach：
    // 第二次 release 不刷新 detached_at／released_*。
    let (mut h, _) = g15_attached_with_reprobe_history();
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert_eq!(rx.try_recv().unwrap().unwrap()["ok"], PyValue::Bool(true));
    let first = g15_provenance(&h);
    g15_move_time(&mut h);
    let again = h.rpc(release()).unwrap();
    assert_eq!(again["already_released"], PyValue::Bool(true));
    assert_eq!(g15_provenance(&h), first, "冪等 release 不得刷新 provenance");
}

#[test]
fn wp58_g15_repeat_release_during_released_attach_keeps_provenance() {
    // 自 RELEASED 發起 attach、開埠在途時再 release（Python `_finish_attach_op` `:4343-4348` 只在非 RELEASED
    // 才 detach、`released_at = released_at or now_iso()`）：開埠完成後 drain 收尾，provenance 與 detached_at 不變。
    let (mut h, _) = g15_attached_with_reprobe_history();
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert_eq!(rx.try_recv().unwrap().unwrap()["ok"], PyValue::Bool(true));
    let first = g15_provenance(&h);
    g15_move_time(&mut h);
    let (_attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    let (again_rx, _) = h.rpc_deferred(release());
    let opened = h.opened_bridge(REAL_PATH);
    let late_epoch = opened.epoch;
    let drain = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    let stop_id = drain
        .iter()
        .find_map(|effect| match effect {
            Effect::BeginDrain { stop_id, epoch } if *epoch == late_epoch => Some(*stop_id),
            _ => None,
        })
        .expect("晚到的 bridge 須 drain");
    h.receipt(late_epoch, stop_id).feed();
    let again = again_rx.try_recv().expect("drain 收尾後回覆").expect("ok");
    assert_eq!(again["already_released"], PyValue::Bool(true), "{}", g13_wire(&again));
    assert_eq!(g15_provenance(&h), first, "冪等 release 不得刷新 provenance");
}

#[test]
fn stale_bridge_opened_after_real_path_change_closed() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: "/fake/tty-new".into(),
    });
    let opened = h.opened_bridge(REAL_PATH);
    let opened_epoch = opened.epoch;
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(effects.iter().any(
        |effect| matches!(effect, Effect::BeginDrain { epoch, .. } if *epoch == opened_epoch)
    ));
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    assert_eq!(h.core.generations().conn_epoch, None);
}

#[test]
fn stale_bridge_opened_after_rebind_closed() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: "/fake/tty-new".into(),
    });
    let opened = h.opened_bridge(REAL_PATH);
    let opened_epoch = opened.epoch;
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(effects.iter().any(
        |effect| matches!(effect, Effect::BeginDrain { epoch, .. } if *epoch == opened_epoch)
    ));
    session_error(
        &attach_rx.try_recv().unwrap().unwrap(),
        "SESSION_RECOVERING",
    );
    assert_eq!(h.core.generations().conn_epoch, None);
}

#[test]
fn io_error_with_pending_auto_login_goes_recovering_not_attach() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.core.set_pending_auto_login_for_test(true);
    h.feed(ControlEvent::UartIoError {
        epoch: h.epoch(),
        reason: "SERIAL_READ:5".into(),
    });
    let (epoch, stop) = h.pending_stop();
    let effects = h.receipt(epoch, stop).feed();
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::OpenBridge { .. }))
    );
}

#[test]
fn release_response_closed_consoles_and_aborted_cmd() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.feed(ControlEvent::ConsoleCountChanged { count: 1 });
    let cmd = h.start_foreground_command("echo x");
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).confirmed(cmd.op_id, 1).feed();
    let response = rx.try_recv().unwrap().unwrap();
    assert_eq!(response["closed_consoles"], PyValue::from(1));
    assert_eq!(response["aborted_cmd"], PyValue::Bool(true));
}

#[test]
fn probe_stop_timeout_waits_late_receipt() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    let probe_fsm_gen = h.core.generations().fsm_gen;
    let opened = h.opened_bridge(REAL_PATH);
    let epoch = opened.epoch;
    let probe_effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(probe_effects.iter().any(|effect| matches!(
        effect,
        Effect::StartLogin { plan: LoginPlan::Probe, .. }
    )));
    let (rx, _) = h.rpc_deferred(release());
    let (stop_epoch, stop) = h.pending_stop();
    assert_eq!(stop_epoch, epoch);
    let before_receipt = h.advance(Duration::from_millis(3001));
    assert!(!before_receipt
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    h.feed(ControlEvent::Timer(TimerEvent::DrainTimeout {
        epoch: stop_epoch,
        stop_id: stop,
    }));
    assert_eq!(
        rx.try_recv().unwrap().unwrap()["error_code"],
        PyValue::from("DRAIN_STALLED")
    );
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    let late_effects = h.receipt(epoch, stop).feed();
    assert!(!late_effects
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    let stale_probe = h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: probe_fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert!(!stale_probe
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
}

#[test]
fn session_attach_with_release_request_session_recovering() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_rx, _) = h.rpc_deferred(release());
    let response = h.rpc(SessionRequest::SessionAttach).unwrap();
    session_error(&response, "SESSION_RECOVERING");
}

#[test]
fn gpx_session_attach_during_plain_attach_inflight_matches_python() {
    let mut mismatches = Vec::new();

    // 一般開埠仍在途：第二次 session.attach 回 ok＋session，並清除錯誤與重探歷史。
    let (mut h, _) = g15_detached_with_reprobe_history();
    let first = h.rpc_deferred(SessionRequest::SessionAttach);
    let first_opens = first
        .1
        .iter()
        .filter(|effect| matches!(effect, Effect::OpenBridge { .. }))
        .count();
    assert_eq!(first_opens, 1, "前置：第一次 session.attach 已發出 OpenBridge");
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    h.core.set_credentials_warned_for_test(true);
    assert!(h.core.credentials_warned_for_test(), "前置：測試旗標已設為 true");
    let (response, effects) = h.rpc_full(SessionRequest::SessionAttach);
    let response = response.unwrap();
    let expected = g13_ok_session(&h);
    if g13_wire(&response) != expected {
        mismatches.push(format!("一般在途：wire={} expected={expected}", g13_wire(&response)));
    }
    let public = h.public();
    for (field, expected_value) in [
        ("state", PyValue::from("ATTACHING")),
        ("last_error", PyValue::Null),
        ("reprobe_attempts", PyValue::from(0)),
        ("reprobe_exhausted", PyValue::Bool(false)),
        ("next_reprobe_at", PyValue::Null),
    ] {
        if public.get(field) != Some(&expected_value) {
            mismatches.push(format!("一般在途：{field}={:?} expected={expected_value:?}", public.get(field)));
        }
    }
    let duplicate_open_effects = effects
        .iter()
        .filter(|effect| matches!(effect, Effect::OpenBridge { .. }))
        .count();
    if duplicate_open_effects != 0 {
        mismatches.push(format!("一般在途：第二次 session.attach 產生 {duplicate_open_effects} 個 OpenBridge"));
    }
    if h.core.credentials_warned_for_test() {
        mismatches.push("一般在途：session.attach 沒有重置 credentials_warned".into());
    }

    // 開埠尚未返回時裝置已拔除：回 DEVICE_NOT_FOUND，session 收斂為 DETACHED。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let first_effects = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert!(first_effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    h.feed(ControlEvent::DeviceMissing);
    h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: DetachReason::Removed,
    });
    let (response, effects) = h.rpc_full(SessionRequest::SessionAttach);
    let response = response.unwrap();
    let mut expected_reply = PyDict::new();
    expected_reply.insert("ok", PyValue::Bool(false));
    expected_reply.insert("error_code", PyValue::from("DEVICE_NOT_FOUND"));
    expected_reply.insert("session", PyValue::Dict(h.public()));
    let expected = g13_wire(&expected_reply);
    if g13_wire(&response) != expected {
        mismatches.push(format!("裝置離線：wire={} expected={expected}", g13_wire(&response)));
    }
    let public = h.public();
    for (field, expected_value) in [
        ("state", PyValue::from("DETACHED")),
        ("last_error", PyValue::from("DEVICE_NOT_FOUND")),
    ] {
        if public.get(field) != Some(&expected_value) {
            mismatches.push(format!("裝置離線：{field}={:?} expected={expected_value:?}", public.get(field)));
        }
    }
    if g13_attach_side_effects(&effects) != 0 {
        mismatches.push("裝置離線：第二次 session.attach 產生 attach 副作用".into());
    }

    // 在途作業已有 release：仍回完整 SESSION_RECOVERING。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let first_effects = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert!(first_effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    let (_release_rx, _) = h.rpc_deferred(release());
    let (response, effects) = h.rpc_full(SessionRequest::SessionAttach);
    let response = response.unwrap();
    let expected = g13_recovering(&h);
    if g13_wire(&response) != expected {
        mismatches.push(format!("release 在途：wire={} expected={expected}", g13_wire(&response)));
    }
    if g13_attach_side_effects(&effects) != 0 {
        mismatches.push("release 在途：session.attach 產生 attach 副作用".into());
    }

    // RELEASED session 正在由 device.attach 開埠：session.attach 回 released:true。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_release_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).handle_closed(true).feed();
    let (first_rx, first_effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    assert!(first_effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert!(first_rx.try_recv().is_err(), "前置：device.attach 仍在開埠");
    let (response, effects) = h.rpc_full(SessionRequest::SessionAttach);
    let response = response.unwrap();
    let mut expected_reply = PyDict::new();
    expected_reply.insert("ok", PyValue::Bool(true));
    expected_reply.insert("released", PyValue::Bool(true));
    expected_reply.insert("recommended_action", PyValue::from("device_attach"));
    expected_reply.insert("session", PyValue::Dict(h.public()));
    let expected = g13_wire(&expected_reply);
    if g13_wire(&response) != expected {
        mismatches.push(format!("RELEASED 開埠在途：wire={} expected={expected}", g13_wire(&response)));
    }
    if g13_attach_side_effects(&effects) != 0 {
        mismatches.push("RELEASED 開埠在途：session.attach 產生 attach 副作用".into());
    }

    assert!(mismatches.is_empty(), "Python attach_session 分流不一致：\n{}", mismatches.join("\n"));
}

#[test]
fn gpx_release_without_bridge_clears_drain_stalled() {
    let mut direct = CoreHarness::new(SHELL_PROFILE);
    direct
        .rpc(SessionRequest::MarkAttachStalled { epoch: Some(9) })
        .unwrap();
    let direct_release = direct.rpc(release()).unwrap();
    let direct_stalled = matches!(
        direct_release.get("session"),
        Some(PyValue::Dict(session)) if session.get("drain_stalled") == Some(&PyValue::Bool(false))
    );
    let direct_state = direct.public().get("state") == Some(&PyValue::from("RELEASED"));

    let mut waited = CoreHarness::new(SHELL_PROFILE);
    let (epoch, stop) = wp510r_released_attach_commit_failure(&mut waited);
    let (bind_rx, _) = waited.rpc_deferred(bind_to(WP510R_BIND_TARGET));
    waited.advance(Duration::from_millis(3001));
    let timeout = bind_rx.try_recv().expect("BindWait 期限到應回覆").unwrap();
    let timeout_stalled = timeout.get("drain_stalled") == Some(&PyValue::Bool(true));
    waited.receipt(epoch, stop).handle_closed(true).feed();
    let late_state = waited.public()["state"].clone();
    let waited_release = waited.rpc(release()).unwrap();
    let waited_stalled = matches!(
        waited_release.get("session"),
        Some(PyValue::Dict(session)) if session.get("drain_stalled") == Some(&PyValue::Bool(false))
    );
    let waited_state = waited.public().get("state") == Some(&PyValue::from("RELEASED"));

    assert!(direct_stalled, "MarkAttachStalled 後無 bridge release 必須清 stalled：{direct_release:?}");
    assert!(direct_state, "無 bridge release 必須完成 RELEASED：{:?}", direct.public());
    assert!(timeout_stalled, "BindWait 先應回報 stalled：{timeout:?}");
    assert_eq!(late_state, PyValue::from("RECOVERING"), "遲到成功回條後仍是 RECOVERING");
    assert!(waited_stalled, "BindWait 遲到成功回條後 release 必須清 stalled：{waited_release:?}");
    assert!(waited_state, "BindWait 後的無 bridge release 必須完成 RELEASED：{:?}", waited.public());
}

#[test]
fn gpx_mark_attach_stalled_released_sets_recovering() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.init_released(Some("cli".into()), Some("old".into()), PyValue::Null);
    let response = h
        .rpc(SessionRequest::MarkAttachStalled { epoch: Some(77) })
        .unwrap();
    let public = h.public();
    let mut expected_reply = PyDict::new();
    expected_reply.insert("ok", PyValue::Bool(false));
    expected_reply.insert("error_code", PyValue::from("SESSION_RECOVERING"));
    expected_reply.insert("drain_stalled", PyValue::Bool(true));
    expected_reply.insert("drain_timeout_epoch", PyValue::from(77));
    expected_reply.insert("session", PyValue::Dict(public.clone()));
    assert_eq!(g13_wire(&response), g13_wire(&expected_reply));
    assert_eq!(public["state"], PyValue::from("RECOVERING"));
    assert_eq!(public["drain_stalled"], PyValue::Bool(true));
    assert_eq!(public["drain_timeout_epoch"], PyValue::from(77));
}

#[test]
fn release_during_pending_open_reply_is_stalled_until_close_receipt() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    let (rx, _) = h.rpc_deferred(release());
    let (_epoch, stop) = h.pending_stop();
    h.advance(Duration::from_millis(3001));
    assert_eq!(
        rx.try_recv().unwrap().unwrap()["error_code"],
        PyValue::from("DRAIN_STALLED")
    );
    let opened = h.opened_bridge(REAL_PATH);
    let opened_epoch = opened.epoch;
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    let drain_id = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::BeginDrain { stop_id, .. } => Some(*stop_id),
            _ => None,
        })
        .unwrap();
    assert_eq!(drain_id, stop);
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    h.receipt(opened_epoch, drain_id).handle_closed(true).feed();
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    assert_eq!(h.public()["drain_timeout_epoch"], PyValue::from(0));
    let _ = stop;
}

#[test]
fn stale_bridge_opened_epoch_after_released_attach_is_closed() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    let opened = h.opened_bridge(REAL_PATH);
    let new_epoch = opened.epoch;
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(
        attach_rx.try_recv().unwrap().unwrap()["ok"]
            .as_bool()
            .unwrap()
    );
    let stale = h.opened_bridge("/fake/tty-stale");
    let stale_epoch = stale.epoch;
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(stale),
    });
    assert!(
        effects.iter().any(
            |effect| matches!(effect, Effect::BeginDrain { epoch, .. } if *epoch == stale_epoch)
        )
    );
    assert_eq!(h.core.generations().conn_epoch, Some(new_epoch));
}

#[test]
fn worker_receipt_type_keeps_unsettled_only_ledger_shape() {
    let op = OpId(41);
    let mut ledger = TxLedger {
        epoch: 7,
        ..TxLedger::default()
    };
    ledger.ops.insert(
        op,
        TxOpLedger {
            confirmed_bytes: 3,
            ..TxOpLedger::default()
        },
    );
    let receipt = WorkerStoppedReceipt {
        epoch: 7,
        stop_id: StopId(2),
        ledger,
        unrecorded: vec![EvidenceGap {
            op_id: Some(op),
            dir: "TX",
            len: 1,
            error: PalError::io(28, "full"),
        }],
        wal_error: None,
        handle_closed: true,
        close_error: None,
    };
    assert_eq!(receipt.ledger.ops.len(), 1);
    assert_eq!(receipt.unrecorded.len(), 1);
}

#[test]
fn duplicate_pending_open_manual_attach_only_opens_once() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let (_first, first_effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    assert_eq!(
        first_effects
            .iter()
            .filter(|e| matches!(e, Effect::OpenBridge { .. }))
            .count(),
        1
    );
    let response = h
        .rpc(SessionRequest::DeviceAttach { force: false })
        .unwrap();
    session_error(&response, "SESSION_RECOVERING");
    assert_eq!(h.fake_device.open_count(), 1);
}

#[test]
fn session_attach_released_matches_python_without_opening() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_release_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));

    let (rx, effects) = h.rpc_deferred(SessionRequest::SessionAttach);
    assert!(!effects
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    let response = rx.try_recv().expect("RELEASED session.attach 應立即回覆").unwrap();
    assert_eq!(response["ok"], PyValue::Bool(true));
    assert_eq!(response["released"], PyValue::Bool(true));
    assert_eq!(response["recommended_action"], PyValue::from("device_attach"));
    assert_eq!(response["session"]["state"], PyValue::from("RELEASED"));
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
}

#[test]
fn session_attach_ready_matches_python_response_shape() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let response = h.rpc(SessionRequest::SessionAttach).unwrap();
    assert_eq!(response["ok"], PyValue::Bool(true));
    assert!(response.get("session").is_some());
    assert!(response.get("already_attached").is_none());
}

#[test]
fn session_attach_attaching_bridge_matches_python_response_shape() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    let opened = h.opened_bridge(REAL_PATH);
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));

    let response = h.rpc(SessionRequest::SessionAttach).unwrap();
    assert_eq!(response["ok"], PyValue::Bool(true));
    assert!(response.get("session").is_some());
    assert!(response.get("already_attached").is_none());
}

#[test]
fn pending_open_timeout_is_rearmed_with_opened_bridge_epoch() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    let (rx, _) = h.rpc_deferred(release());
    let (pending_epoch, stop_id) = h.pending_stop();
    assert_eq!(pending_epoch, 0);

    let opened = h.opened_bridge(REAL_PATH);
    let opened_epoch = opened.epoch;
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::BeginDrain { stop_id: actual_id, epoch }
            if *actual_id == stop_id && *epoch == opened_epoch
    )));

    h.advance(Duration::from_millis(3001));
    let response = rx.try_recv().expect("逾時應回覆").unwrap();
    session_error(&response, "DRAIN_STALLED");
    assert_eq!(response["drain_timeout_epoch"], PyValue::from(0));
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    let receipt_effects = h.receipt(opened_epoch, stop_id).feed();
    assert!(!receipt_effects
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
}

#[test]
fn shutdown_during_io_error_drain_never_reopens_device() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let epoch = h.epoch();
    h.feed(ControlEvent::UartIoError {
        epoch,
        reason: "read failed".into(),
    });
    let (stop_epoch, stop_id) = h.pending_stop();
    assert_eq!(stop_epoch, epoch);

    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    let effects = h.receipt(stop_epoch, stop_id).feed();
    assert!(!effects
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert!(h.core.shutdown_complete());
    assert!(shutdown_rx.try_recv().unwrap().unwrap()["ok"] == PyValue::Bool(true));
    let late_device = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: "/fake/tty-late-after-shutdown".into(),
    });
    assert!(!late_device
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    let attach = h
        .rpc(SessionRequest::DeviceAttach { force: false })
        .unwrap();
    session_error(&attach, "SESSION_RECOVERING");
}

#[test]
fn device_removed_clears_real_path_before_manual_attach() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let epoch = h.epoch();
    h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: DetachReason::Removed,
    });
    let (stop_epoch, stop_id) = h.pending_stop();
    assert_eq!(stop_epoch, epoch);
    h.receipt(stop_epoch, stop_id).feed();
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));

    let (rx, effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    let open_path = effects.iter().find_map(|effect| match effect {
        Effect::OpenBridge { dev, .. } => Some(dev.0.as_str()),
        _ => None,
    });
    assert!(open_path.is_none(), "已移除裝置不可重開舊 real_path");
    let response = rx.try_recv().expect("移除裝置 attach 應立即拒絕").unwrap();
    session_error(&response, "DEVICE_NOT_PRESENT");
}

#[test]
fn holder_unknown_is_true_when_no_pids_even_if_probe_flag_is_false() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Held(holder(vec![], false))),
    });
    let response = attach_rx.try_recv().unwrap().unwrap();
    session_error(&response, "DEVICE_STILL_HELD");
    assert_eq!(response["pids"], PyValue::List(vec![]));
    assert_eq!(response["holder_unknown"], PyValue::Bool(true));
}

#[test]
fn release_preserves_last_error_released_on_all_completion_paths() {
    let mut attached = CoreHarness::new(SHELL_PROFILE);
    attached.to_ready();
    let (_rx, _) = attached.rpc_deferred(release());
    let (epoch, stop) = attached.pending_stop();
    attached.receipt(epoch, stop).feed();
    assert_eq!(attached.public()["last_error"], PyValue::from("RELEASED"));

    let mut detached = CoreHarness::new(SHELL_PROFILE);
    detached.rpc(release()).unwrap();
    assert_eq!(detached.public()["last_error"], PyValue::from("RELEASED"));

    let mut late = CoreHarness::new(SHELL_PROFILE);
    late.to_ready();
    let (late_rx, _) = late.rpc_deferred(release());
    let (late_epoch, late_stop) = late.pending_stop();
    late.advance(Duration::from_millis(3001));
    session_error(&late_rx.try_recv().unwrap().unwrap(), "DRAIN_STALLED");
    late.receipt(late_epoch, late_stop).feed();
    assert_eq!(late.public()["last_error"], PyValue::from("RELEASED"));
}

#[test]
fn release_of_released_session_cancels_inflight_device_attach() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_initial_release, _) = h.rpc_deferred(release());
    let (initial_epoch, initial_stop) = h.pending_stop();
    h.receipt(initial_epoch, initial_stop).feed();
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));

    let (attach_rx, attach_effects) =
        h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    assert!(attach_effects
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    let (release_rx, release_effects) = h.rpc_deferred(release());
    assert!(!release_effects
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert!(release_rx.try_recv().is_err(), "release 應等候在途 open 關閉");

    let opened = h.opened_bridge(REAL_PATH);
    let opened_epoch = opened.epoch;
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    let drain_id = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::BeginDrain { stop_id, .. } => Some(*stop_id),
            _ => None,
        })
        .expect("遲到 handle 必須進 drain");
    assert!(attach_rx.try_recv().unwrap().unwrap()["error_code"] == PyValue::from("SESSION_RECOVERING"));
    h.receipt(opened_epoch, drain_id).feed();
    let response = release_rx.try_recv().unwrap().unwrap();
    assert_eq!(response["ok"], PyValue::Bool(true));
    assert_eq!(response["already_released"], PyValue::Bool(true));
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    assert!(h.state_store.last_released().contains_key("t:COM0"));
}

#[test]
fn shutdown_waits_for_opened_bridge_pending_state_commit() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_release_rx, _) = h.rpc_deferred(release());
    let (release_epoch, release_stop) = h.pending_stop();
    h.receipt(release_epoch, release_stop).feed();
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));

    h.defer_state_commits();
    let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    let opened = h.opened_bridge(REAL_PATH);
    let opened_epoch = opened.epoch;
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    let attach_commit = h.pending_state_commit_ids();
    assert_eq!(attach_commit.len(), 1);

    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    assert!(!h.core.shutdown_complete());
    assert!(shutdown_rx.try_recv().is_err());

    let effects = h.complete_state_commit(attach_commit[0]);
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::BeginDrain { epoch, .. } if *epoch == opened_epoch
    )));
    session_error(
        &attach_rx.try_recv().unwrap().unwrap(),
        "SESSION_RECOVERING",
    );
    assert!(!h.core.shutdown_complete());

    let (epoch, stop) = h.pending_stop();
    assert_eq!(epoch, opened_epoch);
    let effects = h.receipt(epoch, stop).feed();
    assert!(!effects
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert!(h.core.shutdown_complete());
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(shutdown_rx.try_recv().unwrap().unwrap()["ok"], PyValue::Bool(true));
}

#[test]
fn release_during_released_attach_commit_restores_original_metadata() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_initial_release, _) = h.rpc_deferred(release());
    let (initial_epoch, initial_stop) = h.pending_stop();
    h.receipt(initial_epoch, initial_stop).feed();
    let released_before = h.state_store.last_released()["t:COM0"].clone();

    h.defer_state_commits();
    let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    let opened = h.opened_bridge(REAL_PATH);
    let opened_epoch = opened.epoch;
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    let attach_commit = h.pending_state_commit_ids();
    assert_eq!(attach_commit.len(), 1);

    let (release_rx, _) = h.rpc_deferred(release());
    assert!(release_rx.try_recv().is_err());
    let (_epoch, _stop) = h.pending_stop();

    let effects = h.complete_state_commit(attach_commit[0]);
    assert!(effects.iter().any(|effect| matches!(
        effect,
        Effect::BeginDrain { epoch, .. } if *epoch == opened_epoch
    )));
    session_error(
        &attach_rx.try_recv().unwrap().unwrap(),
        "SESSION_RECOVERING",
    );
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let restore_commit = h.pending_state_commit_ids();
    assert_eq!(restore_commit.len(), 1, "Unreleased 成功後須恢復原 Released 列");
    h.complete_state_commit(restore_commit[0]);

    let response = release_rx.try_recv().unwrap().unwrap();
    assert_eq!(response["already_released"], PyValue::Bool(true));
    assert_eq!(h.state_store.last_released()["t:COM0"], released_before);
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
}

#[test]
fn release_closed_console_count_comes_from_owner_and_is_platform_independent() {
    let mut empty = CoreHarness::new(SHELL_PROFILE);
    empty.to_ready();
    empty.feed(ControlEvent::ConsoleCountChanged { count: 0 });
    let (empty_rx, _) = empty.rpc_deferred(release());
    let (epoch, stop) = empty.pending_stop();
    empty.receipt(epoch, stop).feed();
    assert_eq!(
        empty_rx.try_recv().unwrap().unwrap()["closed_consoles"],
        PyValue::from(0)
    );

    let mut several = CoreHarness::new(SHELL_PROFILE);
    several.to_ready();
    several.feed(ControlEvent::ConsoleCountChanged { count: 3 });
    let (several_rx, _) = several.rpc_deferred(release());
    let (epoch, stop) = several.pending_stop();
    several.receipt(epoch, stop).feed();
    assert_eq!(
        several_rx.try_recv().unwrap().unwrap()["closed_consoles"],
        PyValue::from(3)
    );
}

#[test]
fn clear_reopen_attaching_clears_last_error() {
    // P5-T20 黑箱揭露：Python `clear_session` drain 收尾設 ATTACHING＋`CLEARED` 後立即 `_spawn_attach`，
    // `_attach_by_id` 開埠前即 `last_error = None`（實測 recover 救援失敗 → clear → ATTACHING 期間 last_error 為 null）。
    // Rust 重新開埠（reopen_known_device）時亦須清除 last_error，不得帶著 `CLEARED` 停在 ATTACHING。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (rx, _) = h.rpc_deferred(SessionRequest::Clear);
    let (epoch, stop) = h.pending_stop();
    let effects = h.receipt(epoch, stop).feed();
    // 審查 F62：開埠前先交 manager 再解析（Python `_spawn_attach` → `_reresolve_profile_on_reattach`）。
    assert!(effects
        .iter()
        .any(|effect| matches!(effect, Effect::Reattach { .. })));
    // 裁決 D6（S1X-a-7，取代審查 F97）：`origin/main:sw_core/session_manager.py:2939-2953` 的 `_complete_drain`
    // 在 clear 且裝置在場時，鎖內即設 `ATTACHING`＋`last_error=None` 後才 `_spawn_attach`；`clear_session` 在
    // `_await_drain` 後組回應 → 回應與即時狀態皆為 null，不必等再解析後的 `DeviceAttached`。
    let reply = rx.try_recv().unwrap().expect("clear 回應");
    match reply.get("session") {
        Some(PyValue::Dict(session)) => {
            assert_eq!(session.get("state"), Some(&PyValue::from("ATTACHING")));
            assert_eq!(session.get("last_error"), Some(&PyValue::Null));
        }
        other => panic!("缺 session：{other:?}"),
    }
    let s = h.public();
    assert_eq!(s["state"], PyValue::from("ATTACHING"));
    assert_eq!(s["last_error"], PyValue::Null);
    let effects = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert!(effects
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(h.public()["last_error"], PyValue::Null, "開埠前清除（`_attach_by_id`）");
}

#[test]
fn aborted_in_flight_with_unknown_tail_writes_unknown_outcome() {
    // 審查 F42（Medium，afe4853）：帳本 `confirmed_bytes>0` 且 `unknown=true`（`TxOpLedger::record` 對
    // `Unknown{confirmed}` 同時累加 bytes 並設 unknown）時，Python `_map_aborted_result` 先看 unknown：
    // `COMMAND_ABORTED_IN_FLIGHT`＋META `tx_outcome:"unknown"`。舊 Rust 依長度寫 partial／complete。
    // 輸入：`echo x`（payload 7 bytes），帳本 confirmed 2＋unknown。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let cmd = h.start_foreground_command("echo x");
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop)
        .confirmed(cmd.op_id, 2)
        .unknown(cmd.op_id)
        .handle_closed(true)
        .feed();
    let _ = rx.try_recv();
    assert_eq!(
        h.reg.get(&cmd.cmd_id).unwrap().get("error_code"),
        Some(&PyValue::from("COMMAND_ABORTED_IN_FLIGHT"))
    );
    let meta = h
        .wal_meta_events()
        .into_iter()
        .find(|row| row.get("event") == Some(&PyValue::from("command_aborted_in_flight")))
        .expect("META");
    assert_eq!(meta.get("confirmed_tx_bytes"), Some(&PyValue::from(2)));
    assert_eq!(meta.get("tx_outcome"), Some(&PyValue::from("unknown")));
}

/// 審查 F41：Python `_begin_drain_locked` 在等回條前（Phase 1）即設 `last_error=<reason>`（setter 清 detail）、
/// 清前景欄位並停 capture；drain 中的 `GetState` 與 `DRAIN_STALLED` 的 `session` 皆為此快照。
#[test]
fn phase1_snapshot_sets_reason_and_clears_foreground() {
    for (request, reason) in [
        (release(), "RELEASED"),
        (SessionRequest::Clear, "CLEARED"),
        (
            SessionRequest::Bind {
                by_id: "/s/by-id/other".into(),
            },
            "REBOUND",
        ),
    ] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        h.core
            .set_last_error_for_test(Some("LOGIN_REQUIRED"), Some("keep-me"));
        let _running = h.start_foreground_command("sleep 20");
        assert_eq!(h.public()["foreground_busy"], PyValue::Bool(true));
        let (rx, _) = h.rpc_deferred(request);
        let snapshot = h.public();
        assert_eq!(snapshot["state"], PyValue::from("RECOVERING"), "{reason}");
        assert_eq!(snapshot["last_error"], PyValue::from(reason), "{reason}");
        assert_eq!(snapshot["last_error_detail"], PyValue::Null, "{reason}");
        assert_eq!(snapshot["foreground_busy"], PyValue::Bool(false), "{reason}");
        assert_eq!(snapshot["outstanding_commands"], PyValue::from(0), "{reason}");
        assert_eq!(snapshot["fg_cmd_expected_duration_s"], PyValue::Null, "{reason}");
        if reason == "RELEASED" {
            h.advance(Duration::from_millis(3001));
            let response = rx.try_recv().unwrap().unwrap();
            session_error(&response, "DRAIN_STALLED");
            let PyValue::Dict(session) = &response["session"] else {
                panic!("DRAIN_STALLED 應帶 session");
            };
            assert_eq!(session["last_error"], PyValue::from("RELEASED"));
            assert_eq!(session["last_error_detail"], PyValue::Null);
            assert_eq!(session["foreground_busy"], PyValue::Bool(false));
            assert_eq!(session["outstanding_commands"], PyValue::from(0));
        }
    }
}

// wp510 第 13 項：未確認關閉的 by_id（`UnconfirmedCloses`，Python `_draining_by_ids`）擋下 actor 內部的再開埠入口。

/// 正式 bridge 的關閉回條 `handle_closed:false`：by_id 登記為未確認關閉（Python session drain 未取得安全回條即留在
/// `_draining_by_ids`，`origin/main:sw_core/session_manager.py:2774-2775`、`:2918-2919`）。
#[test]
fn wp510_review7_worker_close_unconfirmed_registers_by_id() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.feed(ControlEvent::UartIoError {
        epoch: h.epoch(),
        reason: "BRIDGE_DOWN:EIO".into(),
    });
    let (epoch, stop) = h.pending_stop();
    assert!(!h.unconfirmed.contains(DEVICE_BY_ID), "回條前不得登記");
    let effects = h.receipt(epoch, stop).handle_closed(false).feed();
    assert!(h.unconfirmed.contains(DEVICE_BY_ID), "handle_closed:false 必須登記未確認關閉");
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "未確認關閉不得重新開埠"
    );
}

/// io_error 收尾的再 attach（`reopen_known_device`）：Python `_complete_drain` 設 ATTACHING＋last_error=None 後
/// `_spawn_attach`，因 `_draining_by_ids` 早退（`origin/main:sw_core/session_manager.py:2971-2988`、`:4113-4114`）。
#[test]
fn wp510_review7_io_error_reopen_blocked_by_unconfirmed_close() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.feed(ControlEvent::UartIoError {
        epoch: h.epoch(),
        reason: "TX_LEDGER_SATURATED".into(),
    });
    let (epoch, stop) = h.pending_stop();
    h.unconfirmed.insert(DEVICE_BY_ID);
    let effects = h.receipt(epoch, stop).feed();
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "未確認關閉的 by_id 不得重新開埠"
    );
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    assert_eq!(h.public()["last_error"], PyValue::Null);
}

/// 裝置改指收尾的再 attach：Python `recover` 類 drain 收尾維持 DETACHED＋DEVICE_REBOUND_REQUIRED，`_spawn_attach` 早退
/// （`origin/main:sw_core/session_manager.py:2936-2948`、`:2969-2970`、`:4113-4114`）。
#[test]
fn wp510_review7_rebound_reopen_blocked_by_unconfirmed_close() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: DetachReason::Rebound,
    });
    let (epoch, stop) = h.pending_stop();
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: "/fake/tty-B".into(),
    });
    h.unconfirmed.insert(DEVICE_BY_ID);
    let effects = h.receipt(epoch, stop).feed();
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "未確認關閉的 by_id 不得重新開埠"
    );
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(
        h.public()["last_error"],
        PyValue::from("DEVICE_REBOUND_REQUIRED")
    );
}

/// hotplug 的 `DeviceAttached`：Python `_spawn_attach`／`_attach_by_id` 早退、不改狀態
/// （`origin/main:sw_core/session_manager.py:4113-4114`、`:4847-4848`）。
#[test]
fn wp510_review7_device_attached_blocked_by_unconfirmed_close() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.unconfirmed.insert(DEVICE_BY_ID);
    let effects = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "未確認關閉的 by_id 不得開埠"
    );
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
}

/// 開埠 gate 於 `OpenBridge` 發出後才發現 by_id 未確認關閉（`OpenFailure::CloseBlocked`，未開埠）：`device.attach`
/// 照 Python 開埠後重驗 drain 的分支回 SESSION_RECOVERING、狀態不變（`origin/main:sw_core/session_manager.py:3576-3588`、
/// `:3614-3631`）；`session.attach` 照 `attach_session` 停在 ATTACHING 回成功（`:3933-3944`、`:3999-4000`）。
#[test]
fn wp510_review7_open_gate_close_blocked_maps_per_entry() {
    for session_attach in [false, true] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.feed(ControlEvent::DeviceAttached {
            by_id: DEVICE_BY_ID.into(),
            real_path: REAL_PATH.into(),
        });
        h.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(OpenFailure::Other(PalError::io(5, "open failed"))),
        });
        assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
        let request = if session_attach {
            SessionRequest::SessionAttach
        } else {
            SessionRequest::DeviceAttach { force: false }
        };
        let (rx, effects) = h.rpc_deferred(request);
        assert!(
            effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
            "前置：尚未登記時照常發出 OpenBridge"
        );
        h.unconfirmed.insert(DEVICE_BY_ID);
        h.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(OpenFailure::CloseBlocked),
        });
        let response = rx.try_recv().unwrap().unwrap();
        if session_attach {
            assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
            assert_eq!(nested_session_state(&response), PyValue::from("ATTACHING"));
            assert_eq!(h.public()["last_error"], PyValue::Null);
        } else {
            session_error(&response, "SESSION_RECOVERING");
            assert_eq!(response.get("drain_stalled"), Some(&PyValue::Bool(false)));
            assert_eq!(response.get("drain_timeout_epoch"), Some(&PyValue::Null));
            assert_eq!(nested_session_state(&response), PyValue::from("DETACHED"));
        }
    }
}

/// 出生即接管的帳本 token（CoreHarness 不經 manager；`CustodyClaimed`／`CustodyTerminal` 由測試代 executor 送入）。
const WP510R_CUSTODY_TOKEN: u64 = 77;

/// 出生即接管（設計 §3.1.4 W2）：actor 帶 `external_attach{token}` 出生、ATTACHING，啟動效果為 `ClaimCustody`。
fn wp510r_birth_takeover(h: &mut CoreHarness) {
    h.core.init_external_attach(WP510R_CUSTODY_TOKEN, REAL_PATH);
    let startup = h.core.take_startup_effects();
    assert!(
        startup.iter().any(|effect| matches!(
            effect,
            Effect::ClaimCustody { token, dev, .. } if *token == WP510R_CUSTODY_TOKEN && dev.0 == REAL_PATH
        )),
        "前置：actor 以啟動效果 ClaimCustody 開埠"
    );
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
}

/// `effects` 中針對 `token` 的 `ClaimForStop` 筆數。
fn wp510r_claims(effects: &[Effect], token: u64) -> usize {
    effects
        .iter()
        .filter(|effect| matches!(effect, Effect::ClaimForStop { token: t, .. } if *t == token))
        .count()
}

/// wp510 第 15 項（第九次整包審查 High P8-8463b22-1）：release 等待在途開埠（Python 作業在 `_active_attach_ops`）時設
/// RECOVERING（`origin/main:sw_core/session_manager.py:3133-3139`），release 於期限回 DRAIN_STALLED（`:3192-3204`）之後，
/// 在途開埠的結果才回報。`h` 停在遲到收尾前的狀態並回傳收尾所用的 token。
///
/// 設計第 2 版 §6 #1、#2（H*；擁有者 2026-11-10 D5 核准）：`ReleaseAttachPending`＋`PlaceholderAttachStalled／Settled`
/// 換成真實的 `Release{reason:"late-close"}`＋推進 3 s＋`CustodyTerminal`。出生即接管的 session 收到 release：
/// `ClaimForStop` 作用於帳本紀錄（`outcome` 由測試代 executor 回饋），首次期限到回 DRAIN_STALLED。
fn wp510_review11_release_stalled_with_open_in_flight(
    h: &mut CoreHarness,
    outcome: sw_core::mailbox::CustodyClaimOutcome,
) -> u64 {
    wp510r_birth_takeover(h);
    let (rx, effects) = h.rpc_deferred(SessionRequest::Release {
        source: "cli".into(),
        reason: PyValue::from("late-close"),
    });
    assert_eq!(wp510r_claims(&effects, WP510R_CUSTODY_TOKEN), 1, "前置：release 取消帳本紀錄");
    h.feed(ControlEvent::CustodyClaimed {
        token: WP510R_CUSTODY_TOKEN,
        outcome,
    });
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    h.advance(Duration::from_secs(4));
    let stalled = rx.try_recv().expect("首次期限到應回覆").unwrap();
    assert_eq!(stalled.get("drain_stalled"), Some(&PyValue::Bool(true)));
    WP510R_CUSTODY_TOKEN
}

/// 遲到的關閉收尾（Python `_finish_attach_op` 的 release 分支，`:4340-4363`）：不需第二次 release，即轉 RELEASED、
/// `released_by`／`released_reason` 取第一個 release 請求、清 `drain_stalled`／`drain_timeout_epoch` 並落盤。
fn wp510_review11_assert_late_settle_completes_release(h: &mut CoreHarness, token: u64) {
    wp510_review11_late_settle(h, token);
    wp510_review11_assert_release_completed(h);
}

/// 送出遲到的關閉收尾（設計 §6 #1、#2 H*：帳本紀錄的關閉終態 `CustodyTerminal`；第一個 release 請求為
/// `cli`／`late-close`）。
fn wp510_review11_late_settle(h: &mut CoreHarness, token: u64) {
    h.feed(ControlEvent::CustodyTerminal {
        token,
        closed: true,
        error: None,
    });
}

/// 遲到收尾完成 release 的斷言（見 `wp510_review11_assert_late_settle_completes_release`）。
fn wp510_review11_assert_release_completed(h: &mut CoreHarness) {
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("RELEASED"), "{public:?}");
    assert_eq!(public["released_by"], PyValue::from("cli"));
    assert_eq!(public["released_reason"], PyValue::from("late-close"));
    assert_eq!(public["drain_stalled"], PyValue::Bool(false));
    assert_eq!(public["drain_timeout_epoch"], PyValue::Null);
    assert!(
        h.state_store.last_released().contains_key("t:COM0"),
        "RELEASED 必須落盤"
    );
}

/// 被取消的開埠以一般開埠錯誤結束（審查實測：撤銷標記被清除後另開新 handle，因原 handle 仍開啟而失敗）：開埠已到終態，
/// actor 不得再把它當成在途開埠，遲到的關閉收尾須完成 RELEASED。
#[test]
fn wp510_review11_open_failure_after_release_stalled_lets_late_settle_release() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let token = wp510_review11_release_stalled_with_open_in_flight(
        &mut h,
        sw_core::mailbox::CustodyClaimOutcome::Closing,
    );
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Other(PalError::io(16, "Device or resource busy"))),
    });
    wp510_review11_assert_late_settle_completes_release(&mut h, token);
}

/// 同上，但遲到的開埠成功：actor 不接手（非 ATTACHING），退休 bridge 後開埠同樣已到終態，遲到收尾須完成 RELEASED。
/// 退休 bridge 的 handle 仍由其 worker 持有到排空回條（wp510 第十次整包審查 High P8-14fe592-1）：收尾須等配對且
/// `handle_closed:true` 的回條才完成 RELEASED 並落盤（Python `_finish_attach_op` 確認關閉後才完成，`:4320-4363`）。
///
/// 設計 §6 #2（H*）：開埠工作已取得 handle（open 成功）時 release 的取消寫在紀錄上（`Cancelled`），開埠工作在 adopt
/// 提交點看到取消而不接手（`OpenFailure::Cancelled`，不啟動 IoWorker），handle 的關閉回條改為 `CustodyTerminal`；原
/// 「退休 bridge 開始排空」的內部前置由「不接手、不發 AdoptBridge／BeginDrain」取代。
#[test]
fn wp510_review11_open_success_after_release_stalled_lets_late_settle_release() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let token = wp510_review11_release_stalled_with_open_in_flight(
        &mut h,
        sw_core::mailbox::CustodyClaimOutcome::Cancelled,
    );
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Cancelled),
    });
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::AdoptBridge { .. } | Effect::BeginDrain { .. })),
        "前置：開埠工作在提交點取消，不接手 bridge"
    );
    assert_eq!(
        h.public()["state"],
        PyValue::from("RECOVERING"),
        "退休 bridge 的 handle 確認關閉前不得完成 RELEASED"
    );
    assert!(
        !h.state_store.last_released().contains_key("t:COM0"),
        "退休 bridge 的 handle 確認關閉前不得落盤"
    );
    wp510_review11_late_settle(&mut h, token);
    wp510_review11_assert_release_completed(&mut h);
}

/// 撤銷標記的生命週期（wp510 第九次整包審查 High P8-8463b22-1）：開埠在途時 `ReleaseAttachPending` 不清除標記，
/// 留到該開埠的 `BridgeOpened` 終態才清除（開埠 worker 撞到標記即不開埠；Python 取消旗標隨作業保留，
/// `origin/main:sw_core/session_manager.py:3125`、`:4986-4996`），之後的開埠結果不再重複清除。
///
/// 設計第 2 版 §6 #4（S；擁有者 2026-11-10 D5 核准）：內部請求改為 `ClaimForStop`（取消寫在帳本紀錄上）與開埠終態序列；
/// 斷言改為「取消持續到開埠終態、只結算一次、第二個終態不再產生效果」。
#[test]
fn wp510_review11_revoke_kept_until_in_flight_open_terminal() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let (rx, effects) = h.rpc_deferred(release());
    assert_eq!(wp510r_claims(&effects, WP510R_CUSTODY_TOKEN), 1);
    h.feed(ControlEvent::CustodyClaimed {
        token: WP510R_CUSTODY_TOKEN,
        outcome: sw_core::mailbox::CustodyClaimOutcome::Cancelled,
    });
    // 開埠在途時取消持續：第二個 release 不重發取消、不提前回覆。
    let (rx2, effects) = h.rpc_deferred(release());
    assert_eq!(wp510r_claims(&effects, WP510R_CUSTODY_TOKEN), 0, "開埠在途時取消只發一次");
    assert!(rx.try_recv().is_err() && rx2.try_recv().is_err(), "開埠終態前不得回覆");
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    h.feed(ControlEvent::CustodyTerminal {
        token: WP510R_CUSTODY_TOKEN,
        closed: true,
        error: None,
    });
    assert!(rx.try_recv().is_err(), "開埠終態前不得回覆");
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Cancelled),
    });
    assert_eq!(rx.try_recv().expect("開埠終態後應回覆").unwrap().get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(rx2.try_recv().expect("開埠終態後應回覆").unwrap().get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    let commits = h.state_store.commits();
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Cancelled),
    });
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::Reply(..) | Effect::Persist { .. } | Effect::ClaimForStop { .. })),
        "第二個終態不再產生效果"
    );
    let effects = h.feed(ControlEvent::CustodyTerminal {
        token: WP510R_CUSTODY_TOKEN,
        closed: true,
        error: None,
    });
    assert!(effects.is_empty(), "重複的關閉終態只結算一次");
    assert_eq!(h.state_store.commits(), commits);
}

/// 無開埠在途：之後的 `DeviceAttached` 在 RECOVERING 不開埠（Python `_attach_by_id` 見取消中止），標記不會再被取用，
/// `ReleaseAttachPending` 即清除。
///
/// 設計第 2 版 §6 #3（S；擁有者 2026-11-10 D5 核准）：內部請求改為 `ClaimForStop` 與關閉終態序列；斷言改為「沒有開埠在途時
/// release 立即收斂，不留取消」。前置為 `AcceptCustody`（不立即開埠，例如 bind 改綁到 parked、`DeviceOnline` 之前）。
#[test]
fn wp510_review11_revoke_cleared_when_no_open_in_flight() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let accepted = h
        .rpc(SessionRequest::AcceptCustody {
            token: 78,
            by_id: DEVICE_BY_ID.into(),
            real_path: REAL_PATH.into(),
            open_now: false,
        })
        .unwrap();
    assert_eq!(accepted.get("ok"), Some(&PyValue::Bool(true)), "{accepted:?}");
    let (rx, effects) = h.rpc_deferred(release());
    assert_eq!(wp510r_claims(&effects, 78), 1);
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    h.feed(ControlEvent::CustodyClaimed {
        token: 78,
        outcome: sw_core::mailbox::CustodyClaimOutcome::Closing,
    });
    let effects = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::OpenBridge { .. } | Effect::ClaimCustody { .. })),
        "RECOVERING 的 DeviceAttached 不得開埠"
    );
    h.feed(ControlEvent::CustodyTerminal {
        token: 78,
        closed: true,
        error: None,
    });
    let response = rx.try_recv().expect("無開埠在途：關閉終態到即收斂").unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    // 不留取消：之後的 release 為 already_released，不再作用於帳本。
    let (again, effects) = h.rpc_full(release());
    assert_eq!(again.unwrap().get("already_released"), Some(&PyValue::Bool(true)));
    assert_eq!(wp510r_claims(&effects, 78), 0, "不留取消");
}

/// wp510 第十次整包審查 High（P8-14fe592-1）：bind 等待已取走交接 handle 的開埠逾時（`attach_op_stalled_reply` →
/// `MarkAttachStalled`，Python `bind_session` `origin/main:sw_core/session_manager.py:3697-3711`）把 session 設為
/// RECOVERING，之後開埠成功但 actor 不接手而退休 bridge。`h` 停在退休 bridge 已開始排空、關閉回條尚未抵達的時點，
/// 回傳該 bridge 的 `(epoch, stop_id)`。
fn wp510_review12_retired_bridge_after_bind_stall(h: &mut CoreHarness) -> (u64, StopId) {
    let effects = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert!(
        effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "前置：actor 已發出 OpenBridge"
    );
    let stalled = h
        .rpc(SessionRequest::MarkAttachStalled { epoch: Some(0) })
        .unwrap();
    assert_eq!(stalled.get("error_code"), Some(&PyValue::from("SESSION_RECOVERING")));
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    let opened = h.opened_bridge(REAL_PATH);
    let retired_epoch = opened.epoch;
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::BeginDrain { epoch, .. } if *epoch == retired_epoch
        )),
        "前置：非 ATTACHING 的開埠結果不接手、退休 bridge 並開始排空"
    );
    let (epoch, stop) = h.pending_stop();
    assert_eq!(epoch, retired_epoch);
    assert_eq!(h.core.generations().conn_epoch, None, "前置：退休 bridge 未被接手");
    (epoch, stop)
}

/// 退休 bridge 的 handle 尚未確認關閉時，release 不得回成功、不得轉 RELEASED 或落盤；收到配對且 `handle_closed:true`
/// 的回條後才完成 RELEASED 並落盤（Python release 等待被取消的作業 `done`，`_finish_attach_op` 確認關閉後才完成
/// RELEASED，`origin/main:sw_core/session_manager.py:3188-3214`、`:4320-4363`）。
#[test]
fn wp510_review12_release_waits_retired_bridge_close_after_bind_stall() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (epoch, stop) = wp510_review12_retired_bridge_after_bind_stall(&mut h);
    let commits_before = h.state_store.commits();
    let (rx, _) = h.rpc_deferred(release());
    assert!(
        rx.try_recv().is_err(),
        "退休 bridge 的 handle 關閉確認前不得回覆 release"
    );
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    assert_eq!(h.state_store.commits(), commits_before, "關閉確認前不得落盤");
    assert!(!h.state_store.last_released().contains_key("t:COM0"));

    // 不配對的回條（同 epoch、不同 stop_id）不得完成 release。
    h.receipt(epoch, StopId(stop.0 + 1000)).handle_closed(true).feed();
    assert!(rx.try_recv().is_err(), "不配對的回條不得完成 release");
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));

    h.receipt(epoch, stop).handle_closed(true).feed();
    let response = rx
        .try_recv()
        .expect("handle 確認關閉後 release 應回覆")
        .unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    assert_eq!(nested_session_state(&response), PyValue::from("RELEASED"));
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("RELEASED"), "{public:?}");
    assert_eq!(public["released_by"], PyValue::from("cli"));
    assert_eq!(public["drain_stalled"], PyValue::Bool(false));
    assert!(
        h.state_store.last_released().contains_key("t:COM0"),
        "RELEASED 必須落盤"
    );
    assert!(!h.unconfirmed.contains(DEVICE_BY_ID));
}

/// 同上，但退休 bridge 的 handle 關閉失敗（`handle_closed:false`）：release 回 DRAIN_STALLED，不轉 RELEASED、不落盤，
/// by_id 登記為未確認關閉（Python `_finish_attach_op` 關閉失敗即回 False、保留作業且不設 `done`，release 回
/// DRAIN_STALLED，`origin/main:sw_core/session_manager.py:4322-4332`、`:3192-3204`）；之後的 release 仍為 DRAIN_STALLED，
/// 推進時間也不會轉 RELEASED。
#[test]
fn wp510_review12_retired_bridge_close_failure_keeps_release_stalled() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (epoch, stop) = wp510_review12_retired_bridge_after_bind_stall(&mut h);
    let commits_before = h.state_store.commits();
    let (rx, _) = h.rpc_deferred(release());
    assert!(rx.try_recv().is_err(), "關閉回條前不得回覆 release");
    h.receipt(epoch, stop).handle_closed(false).feed();
    // 設計第 5 版 §6 #10（F，T-1；擁有者 2026-11-10 D1 改回 T-1）：等待期間收到失敗回條不提前回覆，首次期限才回。
    assert!(rx.try_recv().is_err(), "期限前不得回覆");
    h.advance(Duration::from_secs(4));
    let response = rx
        .try_recv()
        .expect("關閉失敗應回覆 release")
        .unwrap();
    session_error(&response, "DRAIN_STALLED");
    assert_eq!(response.get("drain_stalled"), Some(&PyValue::Bool(true)));
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(true));
    assert!(
        h.unconfirmed.contains(DEVICE_BY_ID),
        "退休 bridge 的 handle 關閉未確認須登記阻擋"
    );

    let again = h.rpc(release()).unwrap();
    session_error(&again, "DRAIN_STALLED");
    h.advance(Duration::from_secs(4));
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    assert_eq!(h.state_store.commits(), commits_before, "關閉未確認不得落盤");
    assert!(!h.state_store.last_released().contains_key("t:COM0"));
}

/// 關閉回條先於 release 抵達但為 `handle_closed:false`：之後的 release 不得因無 bridge 而直接 RELEASED，期限到回
/// DRAIN_STALLED（Python 作業保留在表內，release 找到作業後等待 `done` 至期限，`:3104-3107`、`:3188-3204`）。
#[test]
fn wp510_review12_release_after_retired_close_failure_reports_drain_stalled() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (epoch, stop) = wp510_review12_retired_bridge_after_bind_stall(&mut h);
    h.receipt(epoch, stop).handle_closed(false).feed();
    assert!(h.unconfirmed.contains(DEVICE_BY_ID));
    let commits_before = h.state_store.commits();
    let (rx, _) = h.rpc_deferred(release());
    assert!(rx.try_recv().is_err(), "期限前不得回覆");
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    h.advance(Duration::from_secs(4));
    let response = rx.try_recv().expect("期限到應回覆").unwrap();
    session_error(&response, "DRAIN_STALLED");
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    assert_eq!(h.state_store.commits(), commits_before);
    assert!(!h.state_store.last_released().contains_key("t:COM0"));
}

/// 開埠途中裝置改指（#50）：舊路徑的開埠結果不接手而退休，改以新路徑重開。release 等待新開埠時，新開埠即使失敗，
/// 也要等退休 bridge 的 handle 確認關閉才完成 RELEASED（開埠終態與 handle 關閉終態分開追蹤）。
///
/// 設計第 3 版 §6 #5（S，含前置斷言反轉；擁有者 2026-11-10 D5 核准）：單次在途下，舊路徑 BridgeOpened 時不再發出新路徑
/// OpenBridge（前置斷言反轉為「舊回條前不得發出」）；「新開埠失敗」一步不可達而刪除，改為 release 在舊回條前加入、
/// 舊回條後不重開、RELEASED。退休回條前不回覆、RECOVERING、未落盤；回條後 ok、RELEASED、已落盤等斷言保留。
#[test]
fn wp510_review12_release_after_rebound_open_failure_waits_retired_close() {
    const NEW_PATH: &str = "/fake/tty-A2";
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: NEW_PATH.into(),
    });
    let opened = h.opened_bridge(REAL_PATH);
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "前置：舊路徑回條前不得發出新路徑 OpenBridge（單次在途）"
    );
    let (epoch, stop) = h.pending_stop();
    let (rx, effects) = h.rpc_deferred(release());
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "release 在舊回條前加入：不得開埠"
    );
    assert!(
        rx.try_recv().is_err(),
        "退休 bridge 的 handle 關閉確認前不得回覆 release"
    );
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    assert!(!h.state_store.last_released().contains_key("t:COM0"));
    let effects = h.receipt(epoch, stop).handle_closed(true).feed();
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "舊回條後 release 在途：不重開"
    );
    let response = rx.try_recv().expect("確認關閉後應回覆").unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    assert!(h.state_store.last_released().contains_key("t:COM0"));
}

/// 同上，但新開埠成功並由 release 的排空接手：新 bridge 確認關閉後，仍要等退休 bridge 的 handle 確認關閉才完成
/// RELEASED。
///
/// 設計第 3 版 §6 #6（S；擁有者 2026-11-10 D5 核准）：「新舊 bridge 同時存在」在單次在途下不可達，改為依序存在：
/// 舊路徑 Ok → 舊回條（handle_closed:true）→ 才發新路徑 OpenBridge → release → 新路徑 Ok → 新回條。保留 RECOVERING、
/// 未落盤、RELEASED、已落盤，以及多回條配對：新回條前不回覆；重送一份舊 epoch 的回條不完成新的等待。
#[test]
fn wp510_review12_release_after_rebound_open_success_waits_retired_close() {
    const NEW_PATH: &str = "/fake/tty-A2";
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: NEW_PATH.into(),
    });
    let opened = h.opened_bridge(REAL_PATH);
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    let (retired_epoch, retired_stop) = h.pending_stop();
    let effects = h
        .receipt(retired_epoch, retired_stop)
        .handle_closed(true)
        .feed();
    assert!(
        effects
            .iter()
            .any(|effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == NEW_PATH)),
        "前置：舊回條（handle_closed:true）後才發新路徑 OpenBridge"
    );
    let (rx, _) = h.rpc_deferred(release());
    let opened = h.opened_bridge(NEW_PATH);
    let new_epoch = opened.epoch;
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    let new_stop = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::BeginDrain { stop_id, epoch } if *epoch == new_epoch => Some(*stop_id),
            _ => None,
        })
        .expect("前置：新 bridge 由 release 的排空接手");
    assert!(rx.try_recv().is_err(), "新 bridge 的回條前不得回覆 release");
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    assert!(!h.state_store.last_released().contains_key("t:COM0"));
    h.receipt(retired_epoch, retired_stop)
        .handle_closed(true)
        .feed();
    assert!(
        rx.try_recv().is_err(),
        "重送一份舊 epoch 的回條不得完成新的等待"
    );
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    assert!(!h.state_store.last_released().contains_key("t:COM0"));
    h.receipt(new_epoch, new_stop).handle_closed(true).feed();
    let response = rx.try_recv().expect("確認關閉後應回覆").unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    assert!(h.state_store.last_released().contains_key("t:COM0"));
}

/// RELEASED 上的 `device.attach` 開埠成功但 unreleased 落盤失敗：Rust 還原 RELEASED 並退休 bridge（Python 存檔失敗時
/// 作業留在 `_preopened_ports`，`origin/main:sw_core/session_manager.py:3633-3637`）。之後的 release 須等退休 bridge 的
/// handle 確認關閉才回 already_released（Python release 取出作業、`_finish_attach_op` 關閉後才回覆，`:3108-3111`、
/// `:3188-3214`）。
#[test]
fn wp510_review12_released_release_waits_retired_bridge_after_attach_commit_failure() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert_eq!(
        nested_session_state(&rx.try_recv().unwrap().unwrap()),
        PyValue::from("RELEASED")
    );
    h.state_store
        .fail_next_commit(PalError::io(28, "[Errno 28] No space left on device"));
    let (attach_rx, effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    assert!(
        effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "前置：device.attach 發出 OpenBridge"
    );
    let opened = h.opened_bridge(REAL_PATH);
    let retired_epoch = opened.epoch;
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(
        attach_rx.try_recv().expect("落盤失敗應回覆").is_err(),
        "前置：unreleased 落盤失敗"
    );
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    let (r_epoch, r_stop) = h.pending_stop();
    assert_eq!(r_epoch, retired_epoch, "前置：落盤失敗後退休 bridge");

    let (rx, _) = h.rpc_deferred(release());
    assert!(
        rx.try_recv().is_err(),
        "退休 bridge 的 handle 關閉確認前不得回覆 release"
    );
    h.receipt(r_epoch, r_stop).handle_closed(true).feed();
    let response = rx.try_recv().expect("確認關閉後應回覆").unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    assert_eq!(response.get("already_released"), Some(&PyValue::Bool(true)), "{response:?}");
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
}

// ---------------------------------------------------------------------------
// S2-PAR-wp510r R3（設計第 5 版 §3.1.3、§3.1.6、§4 R3）：retired_drains、單次在途、收斂規則與 retired drain 的 T-1。
// ---------------------------------------------------------------------------

const WP510R_NEW_PATH: &str = "/fake/tty-A2";

fn wp510r_open_bridge_paths(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::OpenBridge { dev, .. } => Some(dev.0.clone()),
            _ => None,
        })
        .collect()
}

fn wp510r_retired_epochs(h: &mut CoreHarness) -> Vec<i64> {
    let response = h.rpc(SessionRequest::RetiredDrainsForTest).unwrap();
    match response.get("epochs") {
        Some(PyValue::List(items)) => items.iter().filter_map(PyValue::as_i64).collect(),
        other => panic!("retired drains 查詢回應異常：{other:?}"),
    }
}

/// 一般 session 開埠在途時 `DeviceAttached` 改到新路徑，舊路徑開埠成功：actor 看到路徑不符而退休舊 bridge。回傳
/// `(退休 epoch, 退休 stop_id, 舊 BridgeOpened 的效果)`。
fn wp510r_rebound_retired(h: &mut CoreHarness) -> (u64, StopId, Vec<Effect>) {
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: WP510R_NEW_PATH.into(),
    });
    let opened = h.opened_bridge(REAL_PATH);
    let retired_epoch = opened.epoch;
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    let (epoch, stop) = h.pending_stop();
    assert_eq!(epoch, retired_epoch, "前置：舊路徑的 bridge 退休並開始排空");
    (epoch, stop, effects)
}

/// DR-8(a)(b)（擁有者 2026-11-11 SPEC-GAP 1 裁決的單次在途；規格 §5.2.4）：舊路徑開埠成功而退休後，舊回條前不得
/// 發出新路徑 OpenBridge；舊回條 `handle_closed:true` 之後才以目前路徑重開，任何時刻同一 session 最多一個 handle、零 TX
/// （Python attach worker 同步關閉舊 handle、結束後才重試，`origin/main:sw_core/session_manager.py:4126-4145`）。
#[test]
fn wp510r_r3_dr8_reopen_only_after_retired_receipt() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (epoch, stop, effects) = wp510r_rebound_retired(&mut h);
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "DR-8(a)：舊回條前不得發出新路徑 OpenBridge");
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::StartLogin { .. } | Effect::StartOp { .. })),
        "零 TX"
    );
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    // 不配對的回條（同 epoch、不同 stop_id）不得觸發重開。
    let effects = h.receipt(epoch, StopId(stop.0 + 1000)).handle_closed(true).feed();
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "不配對的回條不得觸發重開");
    let effects = h.receipt(epoch, stop).handle_closed(true).feed();
    assert_eq!(
        wp510r_open_bridge_paths(&effects),
        vec![WP510R_NEW_PATH.to_string()],
        "DR-8(b)：舊回條 handle_closed:true 之後才以新路徑重開"
    );
    // 重送一份舊 epoch 的回條：不得再開第二個 handle。
    let effects = h.receipt(epoch, stop).handle_closed(true).feed();
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "同一 handle 只重開一次");
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
}

/// DR-8：舊回條為 `handle_closed:false` 時不重開（Python by_id 留在 `_draining_by_ids`，attach worker finally 不再重試，
/// `origin/main:sw_core/session_manager.py:4126-4145`）：by_id 登記未確認關閉，session 停在 ATTACHING、零開埠。
#[test]
fn wp510r_r3_dr8_retired_close_failure_does_not_reopen() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (epoch, stop, effects) = wp510r_rebound_retired(&mut h);
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "舊回條前不得重開");
    let effects = h.receipt(epoch, stop).handle_closed(false).feed();
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "舊 handle 關閉未確認不得重開");
    assert!(h.unconfirmed.contains(DEVICE_BY_ID));
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
}

/// DR-8(d)：舊回條前 release：等到舊回條；release 在途不再重開；RELEASED 並落盤，drain 欄位 false/null（經在途作業收尾
/// 的路徑兩欄都清，編排者 2026-11-11 SPEC-GAP 3 裁決；Python `_finish_attach_op` 的 release 分支，
/// `origin/main:sw_core/session_manager.py:4339-4355`）。
#[test]
fn wp510r_r3_dr8_release_before_retired_receipt_does_not_reopen() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (epoch, stop, _) = wp510r_rebound_retired(&mut h);
    let (rx, effects) = h.rpc_deferred(release());
    assert!(wp510r_open_bridge_paths(&effects).is_empty());
    assert!(rx.try_recv().is_err(), "舊回條前不得回覆 release");
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    let effects = h.receipt(epoch, stop).handle_closed(true).feed();
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "release 在途：舊回條後不重開");
    let response = rx.try_recv().expect("舊回條後應回覆").unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("RELEASED"), "{public:?}");
    assert_eq!(public["drain_stalled"], PyValue::Bool(false));
    assert_eq!(public["drain_timeout_epoch"], PyValue::Null);
    assert!(h.state_store.last_released().contains_key("t:COM0"));
}

/// DR-8：等待舊路徑回條期間再收到 `DeviceAttached`（裝置再次改指）：不得另開；舊回條後以最新路徑開一次。
#[test]
fn wp510r_r3_dr8_device_attached_during_retired_wait_defers_to_latest_path() {
    const LATEST: &str = "/fake/tty-A3";
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (epoch, stop, _) = wp510r_rebound_retired(&mut h);
    let effects = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: LATEST.into(),
    });
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "舊回條前不得另開");
    let effects = h.receipt(epoch, stop).handle_closed(true).feed();
    assert_eq!(wp510r_open_bridge_paths(&effects), vec![LATEST.to_string()]);
}

/// DR-8(c)：新開埠在途時 release，新 bridge 排空回條後才 RELEASED。
#[test]
fn wp510r_r3_dr8_release_during_new_open_waits_new_bridge_receipt() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (epoch, stop, _) = wp510r_rebound_retired(&mut h);
    h.receipt(epoch, stop).handle_closed(true).feed();
    let (rx, effects) = h.rpc_deferred(release());
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "release 進行中不得再開埠");
    assert!(rx.try_recv().is_err());
    let opened = h.opened_bridge(WP510R_NEW_PATH);
    let new_epoch = opened.epoch;
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    let new_stop = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::BeginDrain { stop_id, epoch } if *epoch == new_epoch => Some(*stop_id),
            _ => None,
        })
        .expect("新 bridge 由 release 的排空接手");
    assert!(rx.try_recv().is_err(), "新回條前不得回覆");
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    h.receipt(new_epoch, new_stop).handle_closed(true).feed();
    let response = rx.try_recv().expect("新回條後應回覆").unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    assert!(h.state_store.last_released().contains_key("t:COM0"));
}

/// DR-8(e)：重送一份舊 epoch 的回條，不會完成新的等待（每個回條只結算自己 epoch 的等待）。
#[test]
fn wp510r_r3_dr8_stale_old_receipt_does_not_complete_new_wait() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (epoch, stop, _) = wp510r_rebound_retired(&mut h);
    h.receipt(epoch, stop).handle_closed(true).feed();
    let opened = h.opened_bridge(WP510R_NEW_PATH);
    let new_epoch = opened.epoch;
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    let (rx, _) = h.rpc_deferred(release());
    let (drain_epoch, drain_stop) = h.pending_stop();
    assert_eq!(drain_epoch, new_epoch, "前置：release 排空新 bridge");
    h.receipt(epoch, stop).handle_closed(true).feed();
    assert!(rx.try_recv().is_err(), "舊 epoch 的回條不得完成新的等待");
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    h.receipt(drain_epoch, drain_stop).handle_closed(true).feed();
    let response = rx.try_recv().expect("新回條後應回覆").unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
}

/// T-1 第三處（設計 §3.1.6）：自身 bridge 停止成功，但 retired drain 已失敗：不立即回覆，首次期限才回 DRAIN_STALLED。
/// 前置：READY 的 session 收到遲到的 `BridgeOpened`（S3／S4 退休來源），其回條 `handle_closed:false`。
#[test]
fn wp510r_r3_own_stop_success_with_failed_retired_drain_waits_first_deadline() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let live_epoch = h.epoch();
    let stale = h.opened_bridge("/fake/tty-stale");
    let stale_epoch = stale.epoch;
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(stale),
    });
    let (r_epoch, r_stop) = h.pending_stop();
    assert_eq!(r_epoch, stale_epoch, "前置：遲到的 bridge 退休並排空");
    assert_eq!(h.core.generations().conn_epoch, Some(live_epoch));
    h.receipt(r_epoch, r_stop).handle_closed(false).feed();
    assert!(h.unconfirmed.contains(DEVICE_BY_ID));
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    assert_eq!(epoch, live_epoch);
    h.advance(Duration::from_millis(1000));
    h.receipt(epoch, stop).handle_closed(true).feed();
    assert!(rx.try_recv().is_err(), "自身停止成功但 retired drain 已失敗：不立即回覆");
    h.advance(Duration::from_millis(1500));
    assert!(rx.try_recv().is_err(), "首次期限前不得回覆");
    h.advance(Duration::from_millis(700));
    let response = rx.try_recv().expect("首次期限到應回覆").unwrap();
    session_error(&response, "DRAIN_STALLED");
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(true));
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
}

/// DR-4(a) closed:false：RELEASED 上 device.attach 落盤失敗而退休的 bridge，release 等待期間收到失敗回條：回
/// DRAIN_STALLED、進集合、已 RELEASED 不改 state、不得回成功；之後的 release 也是 DRAIN_STALLED。回覆時點依 T-1：
/// 首次期限前不回覆（設計 §3.1.6 第二處）。
#[test]
fn wp510r_r3_dr4_released_attach_commit_failure_close_false_stalls() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (r_epoch, r_stop) = wp510r_released_attach_commit_failure(&mut h);
    let (rx, _) = h.rpc_deferred(release());
    assert!(rx.try_recv().is_err(), "回條前不得回覆");
    h.receipt(r_epoch, r_stop).handle_closed(false).feed();
    assert!(h.unconfirmed.contains(DEVICE_BY_ID));
    // T-1（審查 P8-566d90b-4）：失敗回條在等待期間到達不提前回覆。
    assert!(rx.try_recv().is_err(), "首次期限前不得回覆");
    h.advance(Duration::from_secs(4));
    let response = rx.try_recv().expect("期限內應回覆").unwrap();
    session_error(&response, "DRAIN_STALLED");
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    let again = h.rpc(release()).unwrap();
    session_error(&again, "DRAIN_STALLED");
}

/// RELEASED 上的 `device.attach` 開埠成功但 unreleased 落盤失敗（DR-4 前置，S2 退休來源）；回傳退休 bridge 的
/// `(epoch, stop_id)`。
fn wp510r_released_attach_commit_failure(h: &mut CoreHarness) -> (u64, StopId) {
    h.to_ready();
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert_eq!(
        nested_session_state(&rx.try_recv().unwrap().unwrap()),
        PyValue::from("RELEASED")
    );
    h.state_store
        .fail_next_commit(PalError::io(28, "[Errno 28] No space left on device"));
    let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    let opened = h.opened_bridge(REAL_PATH);
    let retired_epoch = opened.epoch;
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(attach_rx.try_recv().expect("落盤失敗應回覆").is_err());
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    let (r_epoch, r_stop) = h.pending_stop();
    assert_eq!(r_epoch, retired_epoch);
    assert_eq!(wp510r_retired_epochs(h), vec![retired_epoch as i64]);
    (r_epoch, r_stop)
}

/// DR-4(b)：退休 bridge 回條前 shutdown 不得報已排空；回條 handle_closed:true 後才完成。
#[test]
fn wp510r_r3_dr4_shutdown_before_retired_receipt_not_drained() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (r_epoch, r_stop) = wp510r_released_attach_commit_failure(&mut h);
    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    assert!(shutdown_rx.try_recv().is_err(), "回條前 shutdown 不得回覆");
    assert!(!h.core.shutdown_complete(), "回條前 shutdown 不得報已排空");
    h.receipt(r_epoch, r_stop).handle_closed(true).feed();
    assert!(h.core.shutdown_complete());
    assert!(shutdown_rx.try_recv().unwrap().unwrap()["ok"] == PyValue::Bool(true));
}

/// DR-4(b) closed:false：回條失敗時 shutdown 不回覆（未排空）。
#[test]
fn wp510r_r3_dr4_shutdown_retired_close_failure_reports_not_drained() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (r_epoch, r_stop) = wp510r_released_attach_commit_failure(&mut h);
    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    h.receipt(r_epoch, r_stop).handle_closed(false).feed();
    h.advance(Duration::from_secs(4));
    assert!(shutdown_rx.try_recv().is_err(), "失敗回條不得回覆 shutdown");
    assert!(!h.core.shutdown_complete());
}

/// DR-4(c)：退休 bridge 回條前再次 device.attach：回 SESSION_RECOVERING（五鍵），不開埠。
#[test]
fn wp510r_r3_dr4_device_attach_before_retired_receipt_recovering_without_open() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let _ = wp510r_released_attach_commit_failure(&mut h);
    let (response, effects) = h.rpc_full(SessionRequest::DeviceAttach { force: true });
    let response = response.unwrap();
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "retired drain 未收斂不得開埠");
    session_error(&response, "SESSION_RECOVERING");
    let keys: Vec<&str> = response.0.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec!["ok", "error_code", "drain_stalled", "drain_timeout_epoch", "session"]
    );
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
}

/// P8-c4913ae-1（設計 §1.6，單次在途下的可達順序見 DR-8）：一般 session 開埠在途 → 改指 → release → 推進超過 3 s →
/// 回條到達。任何時刻 list 與 release 回應頂層的 drain_stalled 一致；逾時後都是 true；全部回條成功後才 RELEASED 且
/// false/null；release 進行中不得再開埠；轉移等待對象時不清除 stalled 與 epoch（Python release 等作業至期限，
/// `_finish_attach_op` 的 release 分支收尾清除兩欄，`origin/main:sw_core/session_manager.py:3192-3204`、`:4346-4351`）。
#[test]
fn wp510r_r3_p8_c4913ae_open_in_flight_rebound_release_timeout_converges() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    let effects = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: WP510R_NEW_PATH.into(),
    });
    assert!(wp510r_open_bridge_paths(&effects).is_empty());
    let (rx, effects) = h.rpc_deferred(release());
    assert!(wp510r_open_bridge_paths(&effects).is_empty());
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(false));
    let effects = h.advance(Duration::from_millis(3500));
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "release 進行中不得再開埠");
    let response = rx.try_recv().expect("首次期限到應回覆").unwrap();
    session_error(&response, "DRAIN_STALLED");
    let epoch = response.get("drain_timeout_epoch").cloned();
    assert_eq!(response.get("drain_stalled"), Some(&PyValue::Bool(true)));
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(true), "list 與頂層一致");
    assert_eq!(h.public()["drain_timeout_epoch"], epoch.clone().unwrap());
    // 舊路徑開埠遲到成功：由 release 的停止排空（轉移等待對象），不清 stalled 與 epoch。
    let opened = h.opened_bridge(REAL_PATH);
    let old_epoch = opened.epoch;
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "release 進行中不得再開埠");
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(true), "轉移等待對象時不清除 stalled");
    let epoch_after_transfer = epoch.unwrap();
    assert_eq!(h.public()["drain_timeout_epoch"], epoch_after_transfer);
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    let (drain_epoch, drain_stop) = h.pending_stop();
    assert_eq!(drain_epoch, old_epoch);
    let effects = h.receipt(drain_epoch, drain_stop).handle_closed(true).feed();
    assert!(wp510r_open_bridge_paths(&effects).is_empty());
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("RELEASED"), "{public:?}");
    assert_eq!(public["drain_stalled"], PyValue::Bool(false));
    // 開埠在途轉自身 bridge 排空的收斂沿用既有凍結節點
    // `drain_release::release_during_pending_open_reply_is_stalled_until_close_receipt` 的 `drain_timeout_epoch` 保留
    // 語意（Python `_complete_drain` 只清 `drain_stalled`，`origin/main:sw_core/session_manager.py:2884-2913`）。編排者
    // 2026-11-11 SPEC-GAP 3 裁決：P8-c4913ae-1 的 false/null 只套用在經在途作業或帳本紀錄收尾的路徑（見
    // `wp510r_r3_p8_c4913ae_custody_path_clears_both_fields`）。
    assert_eq!(public["drain_timeout_epoch"], epoch_after_transfer);
    assert!(h.state_store.last_released().contains_key("t:COM0"));
}

/// P8-c4913ae-1（設計 v2 §1.6 的回條順序「新先、舊後」）：開埠途中改指 → 舊路徑開埠成功而退休 → release → 推進超過
/// 3 s 回 DRAIN_STALLED → 舊回條成功。逾時後 list 與頂層一致、轉移等待對象時不清除 stalled 與 epoch；全部回條成功後才
/// RELEASED 且 false/null；release 進行中不得再開埠（Python release 等作業至期限，`_finish_attach_op` 的 release 分支收尾
/// 清除兩欄，`origin/main:sw_core/session_manager.py:3192-3204`、`:4346-4351`；編排者 2026-11-11 SPEC-GAP 3 裁決：經在途
/// 作業收尾的路徑兩欄都清）。
///
/// 第 8 項（擁有者 2026-11-11 SPEC-GAP 1 裁決的單次在途）：「新路徑開埠、新回條先到」在單次在途下不可達（舊回條前不發
/// 新路徑 OpenBridge，release 在途也不重開），改為最接近的可達交錯：release 在等待舊路徑回條時加入，逾時後舊回條到達。
#[test]
fn wp510r_r3_p8_c4913ae_new_receipt_first_keeps_stalled_until_retired_receipt() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (old_epoch, old_stop, effects) = wp510r_rebound_retired(&mut h);
    assert!(
        wp510r_open_bridge_paths(&effects).is_empty(),
        "前置：單次在途，舊路徑回條前不以新路徑重開"
    );
    let (rx, effects) = h.rpc_deferred(release());
    assert!(wp510r_open_bridge_paths(&effects).is_empty());
    let effects = h.advance(Duration::from_millis(3500));
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "release 進行中不得再開埠");
    let response = rx.try_recv().expect("首次期限到應回覆").unwrap();
    session_error(&response, "DRAIN_STALLED");
    let stall_epoch = response.get("drain_timeout_epoch").cloned().unwrap();
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(true), "list 與頂層一致");
    assert_eq!(h.public()["drain_timeout_epoch"], stall_epoch);

    let public = h.public();
    assert_eq!(public["state"], PyValue::from("RECOVERING"), "retired drain 未收斂不得 RELEASED");
    assert_eq!(public["drain_stalled"], PyValue::Bool(true), "等待中不清除 stalled");
    assert_eq!(public["drain_timeout_epoch"], stall_epoch, "等待中不清除 epoch");
    assert!(!h.state_store.last_released().contains_key("t:COM0"));
    let again = h.rpc(release()).unwrap();
    session_error(&again, "DRAIN_STALLED");
    assert_eq!(again.get("drain_stalled"), Some(&PyValue::Bool(true)));

    let effects = h.receipt(old_epoch, old_stop).handle_closed(true).feed();
    assert!(wp510r_open_bridge_paths(&effects).is_empty());
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("RELEASED"), "{public:?}");
    assert_eq!(public["drain_stalled"], PyValue::Bool(false));
    assert_eq!(public["drain_timeout_epoch"], PyValue::Null);
    assert!(h.state_store.last_released().contains_key("t:COM0"));
}

// ---------------------------------------------------------------------------
// S2-PAR-wp510r R3 第 2 輪：審查 P8-566d90b-1～4 的回歸。
// ---------------------------------------------------------------------------

/// 開埠途中改指 → 舊路徑開埠成功而退休（DR-8 前置）→ `停止`。回傳退休 bridge 的 `(epoch, stop_id)`；`stop` 由呼叫端
/// 在等待舊路徑回條時送出。
///
/// 第 8 項（擁有者 2026-11-11 SPEC-GAP 1 裁決的單次在途）：原前置「以新路徑重開 → 新路徑開埠失敗」在單次在途下不可達
/// （舊回條前不發新路徑 OpenBridge），改為最接近的可達交錯：停止在等待舊路徑回條、沒有開埠在途時到達。
fn wp510r_rebound_new_open_fails_after(
    h: &mut CoreHarness,
    stop: impl FnOnce(&mut CoreHarness),
) -> (u64, StopId) {
    let (epoch, stop_id, effects) = wp510r_rebound_retired(h);
    assert!(
        wp510r_open_bridge_paths(&effects).is_empty(),
        "前置：單次在途，舊路徑回條前不以新路徑重開"
    );
    stop(h);
    (epoch, stop_id)
}

/// P8-566d90b-1：退休 bridge 回條未到時 `session.clear`：clear 不等退休 bridge 而回覆，不得因退休 bridge 而永不回覆；
/// 退休 bridge 回條 `handle_closed:false` 之後的 release 依 T-1 等到首次期限才回 DRAIN_STALLED（Python clear 不等被取消
/// 的 attach 作業，release 找到作業才等 `done` 至期限，`origin/main:sw_core/session_manager.py:3104-3107`、`:3188-3204`）。
///
/// 第 8 項（單次在途）：原前置「新路徑開埠在途、clear 等開埠終態、新開埠失敗」不可達，改為 clear 在等待舊路徑回條時到達。
/// Python `clear_session` 無 bridge 分支以 `_detach_session_locked` 收尾，裝置在線時回覆前即設 ATTACHING＋
/// `last_error=None` 再 `_spawn_attach`（同 by_id 在途去重，`:3058-3082`、`:4114`），故回覆後為 ATTACHING／null（原斷言
/// DETACHED／CLEARED 屬不可達路徑的開埠失敗收尾）；舊路徑回條前不重開，回條 `handle_closed:false` 後也不重開。
#[test]
fn wp510r_r3_p8_566d90b_clear_completes_when_new_open_fails_with_retired_drain() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (clear_tx, clear_rx) = bounded(1);
    let (epoch, stop) = wp510r_rebound_new_open_fails_after(&mut h, |h| {
        let (rx, effects) = h.rpc_deferred(SessionRequest::Clear);
        assert!(
            wp510r_open_bridge_paths(&effects).is_empty(),
            "舊路徑回條前 clear 不得開埠"
        );
        assert!(
            effects.iter().any(|effect| matches!(effect, Effect::Reattach { .. })),
            "clear 收尾交 manager 再解析（Python `_spawn_attach`）"
        );
        clear_tx.send(rx).unwrap();
    });
    let clear_rx = clear_rx.recv().unwrap();
    let response = clear_rx
        .try_recv()
        .expect("clear 不等退休 bridge 回條即回覆")
        .unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("ATTACHING"), "{public:?}");
    assert_eq!(public["last_error"], PyValue::Null, "{public:?}");
    // manager 再解析後送回 DeviceAttached：退休 bridge 未確認關閉，仍不開埠（單次在途）。
    let effects = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: WP510R_NEW_PATH.into(),
    });
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "舊路徑回條前不得開埠");

    let effects = h.receipt(epoch, stop).handle_closed(false).feed();
    assert!(
        wp510r_open_bridge_paths(&effects).is_empty(),
        "舊 handle 關閉未確認：不重開"
    );
    assert!(h.unconfirmed.contains(DEVICE_BY_ID));
    let (rx, _) = h.rpc_deferred(release());
    assert!(rx.try_recv().is_err(), "期限前不得回覆");
    h.advance(Duration::from_millis(2500));
    assert!(rx.try_recv().is_err(), "首次期限前不得回覆");
    h.advance(Duration::from_millis(700));
    let response = rx.try_recv().expect("首次期限到應回覆").unwrap();
    session_error(&response, "DRAIN_STALLED");
    let again = h.rpc(release()).unwrap();
    session_error(&again, "DRAIN_STALLED");
}

/// P8-566d90b-1（拔除版本）：同上，但新開埠在途時裝置拔除：新開埠失敗即以 DETACHED／DEVICE_REMOVED 收尾，不停在
/// RECOVERING。第 8 項（單次在途）：前置改為拔除在等待舊路徑回條時到達（見 `wp510r_rebound_new_open_fails_after`），
/// 斷言不變（Python `update_devices` 不等被取消的 attach 作業，`origin/main:sw_core/session_manager.py:4031-4063`）。
#[test]
fn wp510r_r3_p8_566d90b_removal_completes_when_new_open_fails_with_retired_drain() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let _ = wp510r_rebound_new_open_fails_after(&mut h, |h| {
        h.feed(ControlEvent::DeviceDetached {
            by_id: DEVICE_BY_ID.into(),
            reason: DetachReason::Removed,
        });
    });
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("DETACHED"), "{public:?}");
    assert_eq!(public["last_error"], PyValue::from("DEVICE_REMOVED"), "{public:?}");
}

/// P8-566d90b-2：READY（有自身 bridge）的 session 收到遲到的 `BridgeOpened` 而退休另一個 bridge，回條未到：
/// `device.attach` 回 `already_attached:true`、`session.attach` 照有 bridge 的冪等判斷回成功；回條 `handle_closed:false`
/// 之後 `session.attach` 亦同（Python 有 bridge 的冪等判斷先於在途表分流，`origin/main:sw_core/session_manager.py:3420`、
/// `:3427-3443`）。失敗回條後的 `device.attach` 依既有第 13 項先判未確認關閉，不在本案範圍。
#[test]
fn wp510r_r3_p8_566d90b_ready_with_retired_bridge_attach_stays_idempotent() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let stale = h.opened_bridge("/fake/tty-stale");
    let stale_epoch = stale.epoch;
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(stale),
    });
    let (r_epoch, r_stop) = h.pending_stop();
    assert_eq!(r_epoch, stale_epoch, "前置：遲到的 bridge 退休並排空");
    assert_eq!(h.public()["state"], PyValue::from("READY"));

    let (response, effects) = h.rpc_full(SessionRequest::DeviceAttach { force: false });
    let response = response.unwrap();
    assert!(wp510r_open_bridge_paths(&effects).is_empty());
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    assert_eq!(response.get("already_attached"), Some(&PyValue::Bool(true)), "{response:?}");
    let attached = h.rpc(SessionRequest::SessionAttach).unwrap();
    assert_eq!(attached.get("ok"), Some(&PyValue::Bool(true)), "{attached:?}");

    h.receipt(r_epoch, r_stop).handle_closed(false).feed();
    let attached = h.rpc(SessionRequest::SessionAttach).unwrap();
    assert_eq!(attached.get("ok"), Some(&PyValue::Bool(true)), "{attached:?}");
    assert_eq!(h.public()["state"], PyValue::from("READY"));
}

const WP510R_BIND_TARGET: &str = "/s/by-id/usb-wp510r-bind-target";

fn bind_to(target: &str) -> SessionRequest {
    SessionRequest::Bind {
        by_id: target.into(),
    }
}

/// P8-566d90b-3（設計 §3.1.3、§3.1.6 BindWait）：退休 bridge 回條未到時 `session.bind`：等到回條，成功回條後照原流程
/// 改綁，回 ok、DETACHED／DEVICE_NOT_FOUND（Python 取消作業並等 `done`，確認關閉後遞迴 bind，
/// `origin/main:sw_core/session_manager.py:3676-3694`、`:3727`）。
#[test]
fn wp510r_r3_p8_566d90b_bind_waits_retired_receipt_then_rebinds() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (r_epoch, r_stop) = wp510r_released_attach_commit_failure(&mut h);
    let (rx, effects) = h.rpc_deferred(bind_to(WP510R_BIND_TARGET));
    assert!(wp510r_open_bridge_paths(&effects).is_empty());
    assert!(rx.try_recv().is_err(), "退休 bridge 回條前 bind 不得回覆");
    assert_eq!(h.public()["device_by_id"], PyValue::from(DEVICE_BY_ID));
    h.advance(Duration::from_millis(1000));
    assert!(rx.try_recv().is_err(), "BindWait 期限前不得回覆");
    h.receipt(r_epoch, r_stop).handle_closed(true).feed();
    let response = rx.try_recv().expect("成功回條後 bind 應回覆").unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("DETACHED"), "{public:?}");
    assert_eq!(public["last_error"], PyValue::from("DEVICE_NOT_FOUND"), "{public:?}");
    assert_eq!(public["device_by_id"], PyValue::from(WP510R_BIND_TARGET));
    assert_eq!(public["drain_stalled"], PyValue::Bool(false));
}

/// P8-566d90b-3：bind 等待期間退休 bridge 回條 `handle_closed:false`：收到終態即回 SESSION_RECOVERING，state
/// RECOVERING、`drain_stalled:true` 與 epoch，不改綁（Python 關閉失敗時設 RECOVERING、drain_stalled 與 epoch，
/// `origin/main:sw_core/session_manager.py:3697-3711`；設計 §3.1.6 bind waiter 收到終態即回）。
#[test]
fn wp510r_r3_p8_566d90b_bind_retired_close_failure_reports_recovering_stalled() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (r_epoch, r_stop) = wp510r_released_attach_commit_failure(&mut h);
    let (rx, _) = h.rpc_deferred(bind_to(WP510R_BIND_TARGET));
    assert!(rx.try_recv().is_err());
    h.receipt(r_epoch, r_stop).handle_closed(false).feed();
    let response = rx.try_recv().expect("失敗回條後 bind 應立即回覆").unwrap();
    session_error(&response, "SESSION_RECOVERING");
    assert_eq!(response.get("drain_stalled"), Some(&PyValue::Bool(true)), "{response:?}");
    let public = h.public();
    assert_eq!(response.get("drain_timeout_epoch"), Some(&public["bridge_generation"]));
    assert_eq!(public["state"], PyValue::from("RECOVERING"), "{public:?}");
    assert_eq!(public["drain_stalled"], PyValue::Bool(true));
    assert_eq!(public["device_by_id"], PyValue::from(DEVICE_BY_ID), "關閉未確認不得改綁");
    assert!(h.unconfirmed.contains(DEVICE_BY_ID));
}

/// P8-566d90b-3：退休 bridge 回條在 BindWait 期限（3000 ms）內未到：bind 回 SESSION_RECOVERING、state RECOVERING、
/// `drain_stalled:true` 與 epoch；遲到的成功回條維持 RECOVERING 與 stalled、不改綁（設計 `design-v3.md` §3.1.4 bind）。
#[test]
fn wp510r_r3_p8_566d90b_bind_retired_receipt_timeout_reports_recovering_stalled() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (r_epoch, r_stop) = wp510r_released_attach_commit_failure(&mut h);
    let (rx, _) = h.rpc_deferred(bind_to(WP510R_BIND_TARGET));
    h.advance(Duration::from_millis(2900));
    assert!(rx.try_recv().is_err(), "BindWait 期限前不得回覆");
    h.advance(Duration::from_millis(200));
    let response = rx.try_recv().expect("BindWait 期限到應回覆").unwrap();
    session_error(&response, "SESSION_RECOVERING");
    assert_eq!(response.get("drain_stalled"), Some(&PyValue::Bool(true)), "{response:?}");
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    h.receipt(r_epoch, r_stop).handle_closed(true).feed();
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("RECOVERING"), "{public:?}");
    assert_eq!(public["drain_stalled"], PyValue::Bool(true), "{public:?}");
    assert_eq!(public["device_by_id"], PyValue::from(DEVICE_BY_ID), "遲到的終態不改綁");
}

/// P8-566d90b-3：退休 bridge 已回失敗之後才 bind：終態已知，立即回 SESSION_RECOVERING（stalled），不改綁。
#[test]
fn wp510r_r3_p8_566d90b_bind_after_retired_close_failure_reports_recovering_stalled() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (r_epoch, r_stop) = wp510r_released_attach_commit_failure(&mut h);
    h.receipt(r_epoch, r_stop).handle_closed(false).feed();
    let response = h.rpc(bind_to(WP510R_BIND_TARGET)).unwrap();
    session_error(&response, "SESSION_RECOVERING");
    assert_eq!(response.get("drain_stalled"), Some(&PyValue::Bool(true)), "{response:?}");
    assert_eq!(h.public()["device_by_id"], PyValue::from(DEVICE_BY_ID));
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
}

/// P8-566d90b-4（設計 §3.1.6 第二處 T-1）：release 等待退休 bridge 時失敗回條在首次期限前到達：處理失敗回條時只登記
/// 未確認關閉，不提前回覆、不改 drain 欄位；首次期限才回 DRAIN_STALLED（Python 作業關閉失敗不設 `done`，release 等滿
/// 期限，`origin/main:sw_core/session_manager.py:3188-3204`、`:4320-4332`）。
#[test]
fn wp510r_r3_p8_566d90b_retired_failure_during_release_waits_first_deadline() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (r_epoch, r_stop) = wp510r_released_attach_commit_failure(&mut h);
    let (rx, _) = h.rpc_deferred(release());
    h.advance(Duration::from_millis(1000));
    h.receipt(r_epoch, r_stop).handle_closed(false).feed();
    assert!(h.unconfirmed.contains(DEVICE_BY_ID), "失敗回條即登記未確認關閉");
    assert!(rx.try_recv().is_err(), "首次期限前不得回覆");
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(false), "回覆前不改 drain 欄位");
    let (second_rx, _) = h.rpc_deferred(release());
    assert!(second_rx.try_recv().is_err(), "期限內的 release 共用首次期限");
    h.advance(Duration::from_millis(1900));
    assert!(rx.try_recv().is_err(), "首次期限前不得回覆");
    h.advance(Duration::from_millis(200));
    let response = rx.try_recv().expect("首次期限到應回覆").unwrap();
    session_error(&response, "DRAIN_STALLED");
    session_error(&second_rx.try_recv().expect("共用首次期限").unwrap(), "DRAIN_STALLED");
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(true));
    let again = h.rpc(release()).unwrap();
    session_error(&again, "DRAIN_STALLED");
}

/// 設計 §3.1.6「不改的部分」：同時有 retired drain 時，自身 bridge 的不安全回條也依 T-1 等到首次期限才回
/// DRAIN_STALLED（Python release 先找作業，`origin/main:sw_core/session_manager.py:3104-3107`、`:3188-3204`）。
#[test]
fn wp510r_r3_own_stop_failure_with_retired_drain_waits_first_deadline() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let live_epoch = h.epoch();
    let stale = h.opened_bridge("/fake/tty-stale");
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(stale),
    });
    let (rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    assert_eq!(epoch, live_epoch, "前置：release 排空自身 bridge");
    h.advance(Duration::from_millis(500));
    h.receipt(epoch, stop).handle_closed(false).feed();
    assert!(h.unconfirmed.contains(DEVICE_BY_ID));
    assert!(rx.try_recv().is_err(), "有 retired drain 時自身不安全回條不提前回覆");
    h.advance(Duration::from_millis(2300));
    assert!(rx.try_recv().is_err(), "首次期限前不得回覆");
    h.advance(Duration::from_millis(300));
    let response = rx.try_recv().expect("首次期限到應回覆").unwrap();
    session_error(&response, "DRAIN_STALLED");
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(true));
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    let again = h.rpc(release()).unwrap();
    session_error(&again, "DRAIN_STALLED");
}

/// T14 凍結分類（設計 §3.1.7）：`TimerEvent::BindWaitTimeout` 屬生命週期 Timer。Permanent 期間照常處理（只回覆該 bind
/// waiter，不改綁、不啟動新工作）。
#[test]
fn wp510r_r3_t14_bind_wait_timeout_handled_under_permanent_freeze() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let _ = wp510r_released_attach_commit_failure(&mut h);
    let (rx, _) = h.rpc_deferred(bind_to(WP510R_BIND_TARGET));
    h.reg.admission_gate().freeze();
    let effects = h.advance(Duration::from_millis(3100));
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "永久凍結期間不啟動新工作");
    let response = rx.try_recv().expect("永久凍結期間仍須結算 bind 等待者").unwrap();
    session_error(&response, "SESSION_RECOVERING");
    assert_eq!(response.get("drain_stalled"), Some(&PyValue::Bool(true)), "{response:?}");
    assert_eq!(h.public()["device_by_id"], PyValue::from(DEVICE_BY_ID));
}

/// T14 凍結分類：`TimerEvent::BindWaitTimeout` 在 Pending（暫時凍結）期間延後，撤銷凍結後重播並回覆。
#[test]
fn wp510r_r3_t14_bind_wait_timeout_deferred_under_pending_freeze() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let _ = wp510r_released_attach_commit_failure(&mut h);
    let (rx, _) = h.rpc_deferred(bind_to(WP510R_BIND_TARGET));
    let token = match h.reg.admission_gate().freeze_if_idle("wp510r-bind-wait") {
        sw_core::admission::FreezeOutcome::Frozen { token, .. } => token,
        outcome => panic!("應建立暫時凍結：{outcome:?}"),
    };
    h.advance(Duration::from_millis(3100));
    assert!(rx.try_recv().is_err(), "暫時凍結期間 Timer 延後");
    assert!(h.reg.admission_gate().thaw(&token));
    h.advance(Duration::from_millis(1000));
    let response = rx.try_recv().expect("撤銷凍結後重播並回覆").unwrap();
    session_error(&response, "SESSION_RECOVERING");
    assert_eq!(response.get("drain_stalled"), Some(&PyValue::Bool(true)), "{response:?}");
}

/// SPEC-GAP 2：以 `ReleaseWithAck` 送 release（同 `release()`），回傳回覆通道與 actor 受理時回報的 `WaitAck`。
fn wp510r_release_with_ack(
    h: &mut CoreHarness,
) -> (
    crossbeam_channel::Receiver<Result<PyDict, sw_proto::pycompat::PyErr>>,
    sw_core::mailbox::WaitAck,
) {
    let (ack_tx, ack_rx) = bounded(1);
    let (rx, _) = h.rpc_deferred(SessionRequest::ReleaseWithAck {
        source: "cli".into(),
        reason: PyValue::Null,
        ack: ack_tx,
        deadline: None,
    });
    let wait = ack_rx.try_recv().expect("release 等待中須回報 WaitAck");
    (rx, wait)
}

/// `WaitAck` 對應的期限通知（RPC 執行緒在期限到仍未獲回覆時送出者）。
fn wp510r_notice(wait: &sw_core::mailbox::WaitAck) -> SessionRequest {
    match wait {
        sw_core::mailbox::WaitAck::Release { stop_id, deadline } => SessionRequest::ReleaseDeadlineElapsed {
            stop_id: *stop_id,
            deadline: *deadline,
        },
        sw_core::mailbox::WaitAck::Bind { id, .. } => SessionRequest::BindDeadlineElapsed { id: *id },
    }
}

/// T14 凍結分類：`SessionRequest::ReleaseDeadlineElapsed` 屬 Request（bypass）。Pending 與 Permanent 期間都處理，只回覆
/// 既有 release waiter（T-1 等待），不啟動新工作。
#[test]
fn wp510r_r3_t14_release_deadline_notice_handled_under_pending_and_permanent_freeze() {
    for permanent in [false, true] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        let (r_epoch, r_stop) = wp510r_released_attach_commit_failure(&mut h);
        let (rx, wait) = wp510r_release_with_ack(&mut h);
        h.receipt(r_epoch, r_stop).handle_closed(false).feed();
        assert!(rx.try_recv().is_err(), "前置：T-1 等待中");
        if permanent {
            h.reg.admission_gate().freeze();
        } else {
            let _ = h.reg.admission_gate().freeze_if_idle("wp510r-release-deadline");
        }
        // SPEC-GAP 2（編排者 2026-11-11）：通知帶 release 受理時回報的身分與首次期限。
        let (ack, effects) = h.rpc_full(wp510r_notice(&wait));
        assert_eq!(ack.unwrap().get("ok"), Some(&PyValue::Bool(true)));
        assert!(wp510r_open_bridge_paths(&effects).is_empty(), "不啟動新工作");
        let response = rx
            .try_recv()
            .unwrap_or_else(|_| panic!("凍結（permanent={permanent}）期間首次期限通知須回覆 release"))
            .unwrap();
        session_error(&response, "DRAIN_STALLED");
    }
}

/// `ReleaseDeadlineElapsed` 只作用在 T-1 等待（有 retired drain）：自身 bridge 排空中的 release 沿用自身期限，不受通知
/// 影響（凍結節點 `close_failure_keeps_recovering_and_no_success` 等依賴的基線時點不變）。
#[test]
fn wp510r_r3_release_deadline_notice_ignored_without_retired_drain() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (rx, wait) = wp510r_release_with_ack(&mut h);
    let (ack, _) = h.rpc_full(wp510r_notice(&wait));
    assert_eq!(ack.unwrap().get("ok"), Some(&PyValue::Bool(true)));
    assert!(rx.try_recv().is_err(), "沒有 retired drain 時不得提前結算自身排空");
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(false));
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).handle_closed(true).feed();
    let response = rx.try_recv().expect("回條後回覆").unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
}

// ---------------------------------------------------------------------------
// S2-PAR-wp510r 第 8 項（R3 之三）：出生即接管的帳本路徑、DR-6、SPEC-GAP 2、P8-d7af8df-1。
// ---------------------------------------------------------------------------

/// 出生即接管、開埠工作停在 pre-take（紀錄 `Held`）：bind 或 release 以 `ClaimForStop` 把紀錄轉 Closing。代 executor
/// 回饋 `outcome`（Closing＝關閉工作者關閉中）。
fn wp510r_custody_claimed(h: &mut CoreHarness, outcome: sw_core::mailbox::CustodyClaimOutcome) {
    h.feed(ControlEvent::CustodyClaimed {
        token: WP510R_CUSTODY_TOKEN,
        outcome,
    });
}

/// 帳本紀錄的關閉終態（關閉工作者送）與開埠工作的終態（claim 失敗：紀錄已是 Closing）。
fn wp510r_custody_close_and_open_terminal(h: &mut CoreHarness, closed: bool) -> Vec<Effect> {
    let mut effects = h.feed(ControlEvent::CustodyTerminal {
        token: WP510R_CUSTODY_TOKEN,
        closed,
        error: (!closed).then(|| "[Errno 5] Input/output error".to_string()),
    });
    effects.extend(h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::CloseBlocked),
    }));
    effects
}

/// DR-6(a)（設計 v3 §1.8；Python `bind_session`／`release_device` 各自的期限，`origin/main:sw_core/session_manager.py:3117-3124`、
/// `:3132-3136`、`:3192-3204`、`:3695-3726`）：t=0 bind → t=1 首次 release → t=3 bind 到期 → t=4 release 到期。t=1：
/// RECOVERING、drain false/null；t=3：bind 回 RECOV{true, g}，session drain true/g，release 繼續等；t=4：release 回
/// STALL{true, g}。
#[test]
fn wp510r_r3_dr6_a_bind_and_release_deadlines_independent() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let (bind_rx, effects) = h.rpc_deferred(bind_to(WP510R_BIND_TARGET));
    assert_eq!(wp510r_claims(&effects, WP510R_CUSTODY_TOKEN), 1, "bind 取消帳本紀錄");
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    h.advance(Duration::from_millis(1000));
    let (release_rx, effects) = h.rpc_deferred(release());
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::ClaimForStop { token, release_deadline: Some(_), .. } if *token == WP510R_CUSTODY_TOKEN
        )),
        "首次 release 的絕對期限記在帳本紀錄上（SPEC-GAP 2 條件 1）"
    );
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("RECOVERING"));
    assert_eq!(public["drain_stalled"], PyValue::Bool(false));
    assert_eq!(public["drain_timeout_epoch"], PyValue::Null);
    h.advance(Duration::from_millis(2100));
    let bind = bind_rx.try_recv().expect("t=3 bind 到期應回覆").unwrap();
    session_error(&bind, "SESSION_RECOVERING");
    assert_eq!(bind.get("drain_stalled"), Some(&PyValue::Bool(true)));
    let g = h.public()["bridge_generation"].clone();
    assert_eq!(bind.get("drain_timeout_epoch"), Some(&g));
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(true));
    assert!(release_rx.try_recv().is_err(), "t=3 release 繼續等自己的期限");
    h.advance(Duration::from_millis(1000));
    let stall = release_rx.try_recv().expect("t=4 release 到期應回覆").unwrap();
    session_error(&stall, "DRAIN_STALLED");
    assert_eq!(stall.get("drain_stalled"), Some(&PyValue::Bool(true)));
    assert_eq!(stall.get("drain_timeout_epoch"), Some(&g));
}

/// DR-6(b)：同 (a)，回條在 t=2.5：release 回 REL；bind 回 RECOV，帶回覆當下的 false/null 與 RELEASED（Python bind 等到
/// `done` 時 `release_request` 已設，回 SESSION_RECOVERING＋當下 session，`:3716-3726`）。
#[test]
fn wp510r_r3_dr6_b_receipt_before_both_deadlines() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let (bind_rx, _) = h.rpc_deferred(bind_to(WP510R_BIND_TARGET));
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    h.advance(Duration::from_millis(1000));
    let (release_rx, _) = h.rpc_deferred(release());
    h.advance(Duration::from_millis(1500));
    wp510r_custody_close_and_open_terminal(&mut h, true);
    let rel = release_rx.try_recv().expect("t=2.5 release 應回 REL").unwrap();
    assert_eq!(rel.get("ok"), Some(&PyValue::Bool(true)), "{rel:?}");
    let bind = bind_rx.try_recv().expect("t=2.5 bind 應回覆").unwrap();
    session_error(&bind, "SESSION_RECOVERING");
    assert_eq!(bind.get("drain_stalled"), Some(&PyValue::Bool(false)));
    assert_eq!(bind.get("drain_timeout_epoch"), Some(&PyValue::Null));
    assert_eq!(nested_session_state(&bind), PyValue::from("RELEASED"));
    assert_eq!(h.public()["device_by_id"], PyValue::from(DEVICE_BY_ID), "release 在途不改綁");
}

/// DR-6(c)：回條在 t=3.5：t=3 bind 回 RECOV(true)；t=3.5 release 回 REL，drain 為 false/null（帳本紀錄收尾兩欄都清，
/// 編排者 2026-11-11 SPEC-GAP 3 裁決；Python `_finish_attach_op` `:4345-4350`）。
#[test]
fn wp510r_r3_dr6_c_receipt_between_deadlines() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let (bind_rx, _) = h.rpc_deferred(bind_to(WP510R_BIND_TARGET));
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    h.advance(Duration::from_millis(1000));
    let (release_rx, _) = h.rpc_deferred(release());
    h.advance(Duration::from_millis(2100));
    let bind = bind_rx.try_recv().expect("t=3 bind 到期").unwrap();
    assert_eq!(bind.get("drain_stalled"), Some(&PyValue::Bool(true)));
    h.advance(Duration::from_millis(400));
    assert!(release_rx.try_recv().is_err());
    wp510r_custody_close_and_open_terminal(&mut h, true);
    let rel = release_rx.try_recv().expect("t=3.5 release 應回 REL").unwrap();
    assert_eq!(rel.get("ok"), Some(&PyValue::Bool(true)), "{rel:?}");
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("RELEASED"));
    assert_eq!(public["drain_stalled"], PyValue::Bool(false));
    assert_eq!(public["drain_timeout_epoch"], PyValue::Null);
}

/// DR-6(d)：t=0 bind → t=3 bind 到期 → t=5 首次 release → t=8 到期。t=5 時 drain 重設為 false/null（G-3：首次 release
/// 請求清兩欄，`:3132-3136`）；t=8 回 STALL；期間收到回條則回 REL（另一案）。
#[test]
fn wp510r_r3_dr6_d_release_after_bind_expiry_resets_drain_then_stalls() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let (bind_rx, _) = h.rpc_deferred(bind_to(WP510R_BIND_TARGET));
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    h.advance(Duration::from_millis(3100));
    let bind = bind_rx.try_recv().expect("t=3 bind 到期").unwrap();
    assert_eq!(bind.get("drain_stalled"), Some(&PyValue::Bool(true)));
    h.advance(Duration::from_millis(1900));
    let (release_rx, _) = h.rpc_deferred(release());
    let public = h.public();
    assert_eq!(public["drain_stalled"], PyValue::Bool(false), "t=5 首次 release 重設 drain");
    assert_eq!(public["drain_timeout_epoch"], PyValue::Null);
    assert_eq!(public["state"], PyValue::from("RECOVERING"));
    h.advance(Duration::from_millis(2900));
    assert!(release_rx.try_recv().is_err(), "t=8 前不得回覆");
    h.advance(Duration::from_millis(200));
    let stall = release_rx.try_recv().expect("t=8 release 到期").unwrap();
    session_error(&stall, "DRAIN_STALLED");
    // 遲到的成功回條補完 RELEASED。
    wp510r_custody_close_and_open_terminal(&mut h, true);
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(false));
}

/// 同 DR-6(d)，期間（t=5～8）收到回條：release 回 REL。
#[test]
fn wp510r_r3_dr6_d_receipt_during_release_wait_reports_released() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let (bind_rx, _) = h.rpc_deferred(bind_to(WP510R_BIND_TARGET));
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    h.advance(Duration::from_millis(3100));
    let _ = bind_rx.try_recv().expect("t=3 bind 到期").unwrap();
    h.advance(Duration::from_millis(1900));
    let (release_rx, _) = h.rpc_deferred(release());
    h.advance(Duration::from_millis(1500));
    wp510r_custody_close_and_open_terminal(&mut h, true);
    let rel = release_rx.try_recv().expect("回條後 release 應回 REL").unwrap();
    assert_eq!(rel.get("ok"), Some(&PyValue::Bool(true)), "{rel:?}");
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
}

/// SPEC-GAP 2 回歸 (1)（編排者 2026-11-11）：首次期限由第一次 release 決定並記在被等待的對象上，第二次 release 共用同一
/// 身分與期限（不以各自的 RPC 進入時間重算，WP2-2）。
#[test]
fn wp510r_r3_spec_gap2_first_release_deadline_shared_by_second_release() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let (rx1, wait1) = wp510r_release_with_ack(&mut h);
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    std::thread::sleep(Duration::from_millis(20));
    h.advance(Duration::from_millis(1000));
    let (rx2, wait2) = wp510r_release_with_ack(&mut h);
    assert_eq!(wait1, wait2, "第二次 release 沿用首次期限與同一身分");
    // 首次期限（實時）到：一筆通知結算兩個 waiter。
    let effects = h.rpc_full(wp510r_notice(&wait1)).1;
    assert!(wp510r_open_bridge_paths(&effects).is_empty());
    session_error(&rx1.try_recv().expect("首次期限到應回覆").unwrap(), "DRAIN_STALLED");
    session_error(&rx2.try_recv().expect("共用首次期限").unwrap(), "DRAIN_STALLED");
}

/// SPEC-GAP 2 回歸 (2)：過期（身分或期限不符）的通知對新的等待無效。
#[test]
fn wp510r_r3_spec_gap2_stale_notice_ignored_for_new_wait() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let (rx, wait) = wp510r_release_with_ack(&mut h);
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    let sw_core::mailbox::WaitAck::Release { stop_id, deadline } = wait.clone() else {
        panic!("release 應回報 WaitAck::Release：{wait:?}");
    };
    for stale in [
        SessionRequest::ReleaseDeadlineElapsed {
            stop_id: StopId(stop_id.0 + 1000),
            deadline,
        },
        SessionRequest::ReleaseDeadlineElapsed {
            stop_id,
            deadline: deadline - Duration::from_millis(1),
        },
    ] {
        let (ack, _) = h.rpc_full(stale);
        assert_eq!(ack.unwrap().get("ok"), Some(&PyValue::Bool(true)));
        assert!(rx.try_recv().is_err(), "身分或期限不符的通知不得結算目前的等待");
    }
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(false));
    let _ = h.rpc_full(wp510r_notice(&wait));
    session_error(&rx.try_recv().expect("相符的通知結算").unwrap(), "DRAIN_STALLED");
}

/// SPEC-GAP 2 回歸 (3)：actor 計時器與 RPC 通知同時到時只回覆一次（`mark_drain_timeout` 冪等）。
#[test]
fn wp510r_r3_spec_gap2_timer_and_notice_reply_once() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let (rx, wait) = wp510r_release_with_ack(&mut h);
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    let mut effects = h.advance(Duration::from_millis(3100));
    effects.extend(h.rpc_full(wp510r_notice(&wait)).1);
    effects.extend(h.rpc_full(wp510r_notice(&wait)).1);
    session_error(&rx.try_recv().expect("期限到應回覆").unwrap(), "DRAIN_STALLED");
    assert!(rx.try_recv().is_err(), "只回覆一次");
    let stall_epochs = h.public()["drain_timeout_epoch"].clone();
    assert_ne!(stall_epochs, PyValue::Null);
}

/// SPEC-GAP 2 回歸 (4)：BindWait 也以 `WaitAck::Bind` 告知身分；通知只結算目前那一筆 bind waiter，重複或過期的
/// 通知不產生效果（ServiceRig 的實時端到端見 sw-daemon `wp510r_r3_rpc_p8_14fe592_*`）。
#[test]
fn wp510r_r3_spec_gap2_bind_wait_notice_settles_once() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let (ack_tx, ack_rx) = bounded(1);
    let (bind_rx, _) = h.rpc_deferred(SessionRequest::BindWithAck {
        by_id: WP510R_BIND_TARGET.into(),
        ack: ack_tx,
        opening_token: None,
    });
    let wait = ack_rx.try_recv().expect("BindWait 須回報 WaitAck::Bind");
    let sw_core::mailbox::WaitAck::Bind { id, .. } = wait else {
        panic!("bind 應回報 WaitAck::Bind：{wait:?}");
    };
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    let _ = h.rpc_full(SessionRequest::BindDeadlineElapsed { id: id + 1000 });
    assert!(bind_rx.try_recv().is_err(), "不符的 bind 通知不得結算");
    let _ = h.rpc_full(SessionRequest::BindDeadlineElapsed { id });
    let bind = bind_rx.try_recv().expect("相符的 bind 通知結算").unwrap();
    session_error(&bind, "SESSION_RECOVERING");
    assert_eq!(bind.get("drain_stalled"), Some(&PyValue::Bool(true)));
    let effects = h.rpc_full(SessionRequest::BindDeadlineElapsed { id }).1;
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::ClaimForStop { .. } | Effect::Persist { .. } | Effect::Schedule { .. })),
        "重複通知不產生效果"
    );
    assert!(bind_rx.try_recv().is_err(), "重複通知不得再回覆 bind waiter");
    h.advance(Duration::from_millis(3100));
    assert!(bind_rx.try_recv().is_err(), "actor 計時器之後不得再回覆");
}

/// P8-d7af8df-1（Fable Low）第一個分支：BindWait 期間插入 release、再收成功回條：bind 回 SESSION_RECOVERING
/// （`drain_stalled:false`），release 回 already_released:true（佔位已 RELEASED 的 release 冪等），by_id 不變（Python
/// `:3716-3726`）。
#[test]
fn wp510r_r3_p8_d7af8df_bind_wait_with_release_then_success_receipt() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (r_epoch, r_stop) = wp510r_released_attach_commit_failure(&mut h);
    let (bind_rx, _) = h.rpc_deferred(bind_to(WP510R_BIND_TARGET));
    let (release_rx, _) = h.rpc_deferred(release());
    assert!(bind_rx.try_recv().is_err() && release_rx.try_recv().is_err());
    h.receipt(r_epoch, r_stop).handle_closed(true).feed();
    let bind = bind_rx.try_recv().expect("成功回條後 bind 應回覆").unwrap();
    session_error(&bind, "SESSION_RECOVERING");
    assert_eq!(bind.get("drain_stalled"), Some(&PyValue::Bool(false)), "{bind:?}");
    let rel = release_rx.try_recv().expect("成功回條後 release 應回覆").unwrap();
    assert_eq!(rel.get("already_released"), Some(&PyValue::Bool(true)), "{rel:?}");
    assert_eq!(h.public()["device_by_id"], PyValue::from(DEVICE_BY_ID), "release 在途不改綁");
}

/// P8-d7af8df-1 第二個分支：READY（有自身 bridge）的 session 帶著退休 bridge，release 的自身停止收到
/// `ReleaseDeadlineElapsed`（身分與首次期限相符）即回 DRAIN_STALLED（`release_deadline_elapsed` 的 `self.stop` 分支）。
#[test]
fn wp510r_r3_p8_d7af8df_ready_with_retired_bridge_release_notice_stalls() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let stale = h.opened_bridge("/fake/tty-stale");
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(stale),
    });
    let (rx, wait) = wp510r_release_with_ack(&mut h);
    assert!(rx.try_recv().is_err(), "前置：release 等待自身 bridge 與退休 bridge");
    let _ = h.rpc_full(wp510r_notice(&wait));
    let response = rx.try_recv().expect("首次期限通知即回 DRAIN_STALLED").unwrap();
    session_error(&response, "DRAIN_STALLED");
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(true));
}

/// P8-c4913ae-1（編排者 2026-11-11 SPEC-GAP 3 裁決：經帳本紀錄收尾的路徑兩欄都清）：出生即接管的 session，release 等待帳本
/// 紀錄逾時 → DRAIN_STALLED{true, g}（list 與頂層一致）→ 遲到的成功回條後 RELEASED 且 false/null；release 進行中不得
/// 再開埠。自身 bridge 排空的路徑保留 epoch，見 `wp510r_r3_p8_c4913ae_open_in_flight_rebound_release_timeout_converges`。
#[test]
fn wp510r_r3_p8_c4913ae_custody_path_clears_both_fields() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let (rx, _) = h.rpc_deferred(release());
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    let effects = h.advance(Duration::from_millis(3500));
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "release 進行中不得再開埠");
    let stall = rx.try_recv().expect("首次期限到應回覆").unwrap();
    session_error(&stall, "DRAIN_STALLED");
    let g = h.public()["bridge_generation"].clone();
    assert_eq!(stall.get("drain_timeout_epoch"), Some(&g));
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(true), "list 與頂層一致");
    assert_eq!(h.public()["drain_timeout_epoch"], g);
    let effects = wp510r_custody_close_and_open_terminal(&mut h, true);
    assert!(wp510r_open_bridge_paths(&effects).is_empty());
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("RELEASED"), "{public:?}");
    assert_eq!(public["drain_stalled"], PyValue::Bool(false));
    assert_eq!(public["drain_timeout_epoch"], PyValue::Null);
    assert!(h.state_store.last_released().contains_key("t:COM0"));
}

/// `RetiredDrainsForTest` 回覆的保管紀錄 token（actor 等待 `CustodyTerminal` 者）。
fn wp510r_custody_awaits(h: &mut CoreHarness) -> Vec<i64> {
    let response = h.rpc(SessionRequest::RetiredDrainsForTest).unwrap();
    match response.get("custody") {
        Some(PyValue::List(items)) => items.iter().filter_map(PyValue::as_i64).collect(),
        other => panic!("retired drains 查詢回應異常：{other:?}"),
    }
}

/// T14 凍結分類（設計第 5 版 §3.1.7；第 8 項新增的事件）：`CustodyClaimed`（`ClaimForStop` 的立即回饋）在 Pending 與
/// Permanent 都立即處理；`CustodyTerminal` 與開埠終態（生命週期）在 Pending 延後、撤銷後重播，在 Permanent 照常處理並
/// 回覆 release waiter（不啟動新工作）。
#[test]
fn wp510r_r3_t14_custody_events_under_pending_and_permanent_freeze() {
    for permanent in [false, true] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        wp510r_birth_takeover(&mut h);
        let (rx, _) = h.rpc_deferred(release());
        let token = if permanent {
            h.reg.admission_gate().freeze();
            None
        } else {
            match h.reg.admission_gate().freeze_if_idle("wp510r-custody") {
                sw_core::admission::FreezeOutcome::Frozen { token, .. } => Some(token),
                outcome => panic!("應建立暫時凍結：{outcome:?}"),
            }
        };
        h.feed(ControlEvent::CustodyClaimed {
            token: WP510R_CUSTODY_TOKEN,
            outcome: sw_core::mailbox::CustodyClaimOutcome::Closing,
        });
        assert_eq!(
            wp510r_custody_awaits(&mut h),
            vec![WP510R_CUSTODY_TOKEN as i64],
            "立即回饋（permanent={permanent}）立即處理"
        );
        let mut effects = h.feed(ControlEvent::CustodyTerminal {
            token: WP510R_CUSTODY_TOKEN,
            closed: true,
            error: None,
        });
        effects.extend(h.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(OpenFailure::CloseBlocked),
        }));
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::OpenBridge { .. } | Effect::ClaimCustody { .. })),
            "不啟動新工作"
        );
        match token {
            Some(token) => {
                assert!(rx.try_recv().is_err(), "Pending：生命週期事件延後");
                assert!(h.reg.admission_gate().thaw(&token));
                let _ = h.rpc(SessionRequest::GetState);
                let response = rx.try_recv().expect("撤銷凍結後重播並回覆").unwrap();
                assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
            }
            None => {
                let response = rx.try_recv().expect("Permanent：生命週期事件照常處理").unwrap();
                assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
            }
        }
    }
}

/// T14 凍結分類：`AcceptCustody`（Request，bypass）在 Pending／Permanent 下拒絕、不啟動新工作（不認領、不開埠）。
#[test]
fn wp510r_r3_t14_accept_custody_rejected_under_freeze() {
    for permanent in [false, true] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        if permanent {
            h.reg.admission_gate().freeze();
        } else {
            let _ = h.reg.admission_gate().freeze_if_idle("wp510r-accept");
        }
        let (response, effects) = h.rpc_full(SessionRequest::AcceptCustody {
            token: 91,
            by_id: DEVICE_BY_ID.into(),
            real_path: REAL_PATH.into(),
            open_now: true,
        });
        assert_eq!(response.unwrap().get("ok"), Some(&PyValue::Bool(false)));
        assert!(
            !effects.iter().any(|effect| matches!(
                effect,
                Effect::ClaimOffered { .. } | Effect::ClaimCustody { .. } | Effect::OpenBridge { .. }
            )),
            "凍結（permanent={permanent}）期間不接受保管、不開埠"
        );
    }
}

/// T14 凍結分類：`BindDeadlineElapsed`（Request，bypass）在 Pending／Permanent 下照常處理，只回覆該 bind waiter；
/// shutdown（Permanent 的停止）對保管紀錄發 `ClaimForStop`（資源收尾，三種狀態皆執行）。
#[test]
fn wp510r_r3_t14_bind_notice_and_claim_for_stop_under_freeze() {
    for permanent in [false, true] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        wp510r_birth_takeover(&mut h);
        let (ack_tx, ack_rx) = bounded(1);
        let (bind_rx, _) = h.rpc_deferred(SessionRequest::BindWithAck {
            by_id: WP510R_BIND_TARGET.into(),
            ack: ack_tx,
            opening_token: None,
        });
        let Ok(sw_core::mailbox::WaitAck::Bind { id, .. }) = ack_rx.try_recv() else {
            panic!("BindWait 須回報 WaitAck::Bind");
        };
        if permanent {
            h.reg.admission_gate().freeze();
        } else {
            let _ = h.reg.admission_gate().freeze_if_idle("wp510r-bind-notice");
        }
        let _ = h.rpc_full(SessionRequest::BindDeadlineElapsed { id });
        let bind = bind_rx.try_recv().expect("凍結期間 bind 通知照常處理").unwrap();
        session_error(&bind, "SESSION_RECOVERING");
        if permanent {
            let mut h2 = CoreHarness::new(SHELL_PROFILE);
            wp510r_birth_takeover(&mut h2);
            h2.reg.admission_gate().freeze();
            let (reply, _rx) = bounded(1);
            let effects = h2.feed(ControlEvent::Shutdown { reply });
            assert_eq!(
                wp510r_claims(&effects, WP510R_CUSTODY_TOKEN),
                1,
                "Permanent 下 shutdown 仍對保管紀錄發 ClaimForStop"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// S2-PAR-wp510r 第 8 項第 2 輪：Fable 審查 P8-7bb9935-1～4 的回歸。
// ---------------------------------------------------------------------------

/// `Recover` 請求（CLI `session.recover` 預設參數）。
fn wp510r_recover() -> SessionRequest {
    SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    }
}

/// `effects` 中針對 `token` 的 `ClaimCustody` 開埠路徑。
fn wp510r_custody_open_paths(effects: &[Effect], token: u64) -> Vec<String> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::ClaimCustody { token: t, dev, .. } if *t == token => Some(dev.0.clone()),
            _ => None,
        })
        .collect()
}

/// P8-7bb9935-1（Fable High）觸發點一：session 持有帳本紀錄、尚未開埠（`AcceptCustody{open_now:false}`；bind 改綁到
/// parked、`DeviceOnline` 之前）時 `session.recover`：回 REATTACH，以 `ClaimCustody` 認領原 handle，不另發一般
/// `OpenBridge`（Python `recover_session` 無 bridge、裝置在線即 ATTACHING 並 `_spawn_attach`，由同一作業的 handle 續行，
/// `origin/main:sw_core/session_manager.py:7970-7977`、`:4852-4854`）。之後的 `DeviceAttached` 不再開埠，停止仍作用於
/// 帳本紀錄。
#[test]
fn wp510r_r3_p8_7bb9935_recover_with_held_custody_claims_same_handle() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let accepted = h
        .rpc(SessionRequest::AcceptCustody {
            token: 78,
            by_id: DEVICE_BY_ID.into(),
            real_path: REAL_PATH.into(),
            open_now: false,
        })
        .unwrap();
    assert_eq!(accepted.get("ok"), Some(&PyValue::Bool(true)), "{accepted:?}");
    let (response, effects) = h.rpc_full(wp510r_recover());
    let response = response.unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    assert_eq!(response.get("action"), Some(&PyValue::from("REATTACH")), "{response:?}");
    assert!(
        wp510r_open_bridge_paths(&effects).is_empty(),
        "持有帳本紀錄時 recover 不得另發一般 OpenBridge：{:?}",
        wp510r_open_bridge_paths(&effects)
    );
    assert_eq!(
        wp510r_custody_open_paths(&effects, 78),
        vec![REAL_PATH.to_string()],
        "recover 以 ClaimCustody 認領原 handle"
    );
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    let effects = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert!(
        wp510r_open_bridge_paths(&effects).is_empty() && wp510r_custody_open_paths(&effects, 78).is_empty(),
        "開埠在途時 DeviceAttached 不再開埠"
    );
    let (_rx, effects) = h.rpc_deferred(release());
    assert_eq!(wp510r_claims(&effects, 78), 1, "停止仍作用於帳本紀錄");
}

/// P8-7bb9935-1 觸發點二：bind 等待帳本紀錄逾時後的 RECOVERING（沒有停止）不會開埠，`AcceptCustody{open_now:true}`
/// 必須拒絕（紀錄由 manager 收尾），不得只認領不開埠、讓之後的 recover 另開一般 OpenBridge。`DETACHED` 與 clear 後等待
/// 再解析的 ATTACHING 才接受（manager W6／DETACHED-rebind 的同一條件）。
#[test]
fn wp510r_r3_p8_7bb9935_accept_custody_rejected_when_state_would_not_open() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let (bind_rx, _) = h.rpc_deferred(bind_to(WP510R_BIND_TARGET));
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    h.advance(Duration::from_millis(3100));
    let bind = bind_rx.try_recv().expect("bind 等待逾時應回覆").unwrap();
    session_error(&bind, "SESSION_RECOVERING");
    wp510r_custody_close_and_open_terminal(&mut h, true);
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"), "前置：bind 逾時的 RECOVERING");
    assert!(wp510r_custody_awaits(&mut h).is_empty(), "前置：帳本紀錄已終態");
    let (response, effects) = h.rpc_full(SessionRequest::AcceptCustody {
        token: 79,
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
        open_now: true,
    });
    assert_eq!(response.unwrap().get("ok"), Some(&PyValue::Bool(false)), "不會開埠的狀態拒絕接受保管");
    assert!(
        !effects
            .iter()
            .any(|effect| matches!(effect, Effect::ClaimOffered { .. } | Effect::ClaimCustody { .. })),
        "拒絕時不認領"
    );
    let (response, effects) = h.rpc_full(wp510r_recover());
    assert_eq!(response.unwrap().get("action"), Some(&PyValue::from("REATTACH")));
    assert!(
        wp510r_custody_open_paths(&effects, 79).is_empty(),
        "未接受的紀錄不得由 recover 認領"
    );
}

/// P8-7bb9935-2（Fable Medium）：單次在途（DR-8 a）也涵蓋 `session.recover`。開埠途中改指、舊路徑開埠成功而退休，
/// session 在等舊回條（ATTACHING）時 recover：回 REATTACH、不發新路徑 OpenBridge（Python `_spawn_attach` 遇同 by_id 在途
/// 作業即去重，`origin/main:sw_core/session_manager.py:4115-4116`）；舊回條 `handle_closed:true` 之後才以目前路徑重開。
#[test]
fn wp510r_r3_p8_7bb9935_recover_during_retired_wait_defers_open() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (epoch, stop, _) = wp510r_rebound_retired(&mut h);
    let (response, effects) = h.rpc_full(wp510r_recover());
    let response = response.unwrap();
    assert_eq!(response.get("action"), Some(&PyValue::from("REATTACH")), "{response:?}");
    assert!(
        wp510r_open_bridge_paths(&effects).is_empty(),
        "DR-8(a)：舊回條前 recover 不得發出新路徑 OpenBridge：{:?}",
        wp510r_open_bridge_paths(&effects)
    );
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    let effects = h.receipt(epoch, stop).handle_closed(true).feed();
    assert_eq!(
        wp510r_open_bridge_paths(&effects),
        vec![WP510R_NEW_PATH.to_string()],
        "DR-8(b)：舊回條到了才以目前路徑重開"
    );
}

/// P8-7bb9935-3 前置：session 先完成一次等待過的 release（留下第一次 release 的身分與首次期限），再改綁到
/// `WP510R_BIND_TARGET` 並以 `AcceptCustody{open_now:true}` 取得新的帳本紀錄（開埠在途）。回傳第一次 release 的 `WaitAck`。
fn wp510r_custody_after_completed_release(h: &mut CoreHarness) -> sw_core::mailbox::WaitAck {
    h.to_ready();
    let (rx, wait) = wp510r_release_with_ack(h);
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).handle_closed(true).feed();
    let released = rx.try_recv().expect("前置：release 收尾").unwrap();
    assert_eq!(released.get("ok"), Some(&PyValue::Bool(true)), "{released:?}");
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    let bound = h.rpc(bind_to(WP510R_BIND_TARGET)).unwrap();
    assert_eq!(bound.get("ok"), Some(&PyValue::Bool(true)), "{bound:?}");
    let (accepted, effects) = h.rpc_full(SessionRequest::AcceptCustody {
        token: 78,
        by_id: WP510R_BIND_TARGET.into(),
        real_path: WP510R_NEW_PATH.into(),
        open_now: true,
    });
    assert_eq!(accepted.unwrap().get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(wp510r_custody_open_paths(&effects, 78), vec![WP510R_NEW_PATH.to_string()]);
    // 讓第二次 release 的實時起點確實晚於第一次。
    std::thread::sleep(Duration::from_millis(20));
    wait
}

/// 第二次等待的首次期限必須以本次 release 起算（SPEC-GAP 2 條件 1、DR-6）：不得沿用已結束的第一次 release 的期限。
fn wp510r_assert_fresh_release_deadline(
    first: &sw_core::mailbox::WaitAck,
    second: &sw_core::mailbox::WaitAck,
    before: std::time::Instant,
) {
    let (
        sw_core::mailbox::WaitAck::Release { stop_id: first_id, deadline: first_deadline },
        sw_core::mailbox::WaitAck::Release { stop_id, deadline },
    ) = (first, second)
    else {
        panic!("release 應回報 WaitAck::Release：{first:?} {second:?}");
    };
    assert_ne!(stop_id, first_id, "新的 release 停止");
    assert!(
        *deadline >= before + Duration::from_millis(sw_core::resources::DRAIN_TIMEOUT_MS),
        "首次期限須以本次 release 起算（第一次 {first_deadline:?}，本次 {deadline:?}）"
    );
}

/// P8-7bb9935-3（Fable Medium）情境 (a)：bind 取消新的帳本紀錄（BindWait，關閉進行中）之後的第一次 `device.release`。
#[test]
fn wp510r_r3_p8_7bb9935_bind_wait_release_deadline_not_inherited() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let first = wp510r_custody_after_completed_release(&mut h);
    let (bind_rx, effects) = h.rpc_deferred(bind_to("/s/by-id/usb-wp510r-bind-other"));
    assert_eq!(wp510r_claims(&effects, 78), 1, "bind 取消帳本紀錄");
    h.feed(ControlEvent::CustodyClaimed {
        token: 78,
        outcome: sw_core::mailbox::CustodyClaimOutcome::Closing,
    });
    assert!(bind_rx.try_recv().is_err(), "前置：BindWait 等待關閉終態");
    let before = std::time::Instant::now();
    let (rx, second) = wp510r_release_with_ack(&mut h);
    wp510r_assert_fresh_release_deadline(&first, &second, before);
    assert!(rx.try_recv().is_err(), "首次期限前不得回覆");
}

/// P8-7bb9935-3 情境 (b)：`session.clear` 取消新的帳本紀錄、clear 回覆後關閉仍在進行，之後的第一次 `device.release`。
#[test]
fn wp510r_r3_p8_7bb9935_clear_then_release_deadline_not_inherited() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let first = wp510r_custody_after_completed_release(&mut h);
    let (clear_rx, effects) = h.rpc_deferred(SessionRequest::Clear);
    assert_eq!(wp510r_claims(&effects, 78), 1, "clear 取消帳本紀錄");
    h.feed(ControlEvent::CustodyClaimed {
        token: 78,
        outcome: sw_core::mailbox::CustodyClaimOutcome::Closing,
    });
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::CloseBlocked),
    });
    let cleared = clear_rx.try_recv().expect("前置：clear 不等關閉終態").unwrap();
    assert_eq!(cleared.get("ok"), Some(&PyValue::Bool(true)), "{cleared:?}");
    assert_eq!(wp510r_custody_awaits(&mut h), vec![78], "前置：關閉仍在進行");
    let before = std::time::Instant::now();
    let (rx, second) = wp510r_release_with_ack(&mut h);
    wp510r_assert_fresh_release_deadline(&first, &second, before);
    assert!(rx.try_recv().is_err(), "首次期限前不得回覆");
}

/// P8-7bb9935-4（依 Python 對齊）：出生即接管、開埠在途時 `session.clear`，關閉工作者關閉中
/// （`CustodyClaimed(Closing)`）、開埠工作 claim 失敗回 `CloseBlocked` 之後，clear 不等帳本紀錄的關閉終態即回 ok，
/// 裝置在線時為 ATTACHING／null；關閉回條前不開埠，`closed:true` 後交 manager 重解析並只重試一次。
/// Python `clear_session` 設 ATTACHING／None 並呼叫 `_spawn_attach`（`origin/main:sw_core/session_manager.py:3058-3082`）；
/// 同 by_id 尚在 `_draining_by_ids` 時早退，worker 結束後才重試（`:4113-4145`）。
#[test]
fn wp510r_r3_p8_7bb9935_custody_clear_completes_before_close_terminal() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let (rx, effects) = h.rpc_deferred(SessionRequest::Clear);
    assert_eq!(wp510r_claims(&effects, WP510R_CUSTODY_TOKEN), 1, "clear 取消帳本紀錄");
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    assert!(rx.try_recv().is_err(), "開埠工作終態前不回覆");
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::CloseBlocked),
    });
    assert!(
        effects.iter().all(|effect| !matches!(effect, Effect::OpenBridge { .. } | Effect::ClaimCustody { .. })),
        "關閉回條前不得開埠"
    );
    let response = rx
        .try_recv()
        .expect("clear 不等帳本紀錄的關閉終態即回覆")
        .unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("ATTACHING"), "{public:?}");
    assert_eq!(public["last_error"], PyValue::Null, "{public:?}");
    g15_assert_reprobe_reset(&public, "保管開埠在途 clear");
    assert_eq!(
        wp510r_custody_awaits(&mut h),
        vec![WP510R_CUSTODY_TOKEN as i64],
        "帳本紀錄仍在等關閉終態"
    );
    let effects = h.feed(ControlEvent::CustodyTerminal {
        token: WP510R_CUSTODY_TOKEN,
        closed: true,
        error: None,
    });
    let reattaches = effects
        .iter()
        .filter(|effect| matches!(effect, Effect::Reattach { by_id, .. } if by_id == DEVICE_BY_ID))
        .count();
    assert_eq!(reattaches, 1, "closed:true 後恰好交 manager 重解析一次");
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "必須先交 manager 重解析，不得直接開埠");
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));

    let duplicate = h.feed(ControlEvent::CustodyTerminal {
        token: WP510R_CUSTODY_TOKEN,
        closed: true,
        error: None,
    });
    assert!(
        duplicate.iter().all(|effect| !matches!(effect, Effect::Reattach { .. } | Effect::OpenBridge { .. })),
        "重複終態不得再次重試"
    );
}

/// D1(iii)：保管開埠途中的 clear 已回 ATTACHING；若帳本關閉回條為 false，by_id 永久阻擋且不得重試。
#[test]
fn gpx_custody_clear_close_failure_never_reopens() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let (rx, effects) = h.rpc_deferred(SessionRequest::Clear);
    assert_eq!(wp510r_claims(&effects, WP510R_CUSTODY_TOKEN), 1, "clear 取消帳本紀錄");
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::CloseBlocked),
    });
    let response = rx.try_recv().expect("開埠工作結束後 clear 立即回覆").unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    assert_eq!(h.public()["last_error"], PyValue::Null);
    assert!(!h.unconfirmed.contains(DEVICE_BY_ID), "closed:false 前仍是待確認關閉");

    let effects = h.feed(ControlEvent::CustodyTerminal {
        token: WP510R_CUSTODY_TOKEN,
        closed: false,
        error: Some("close failed".into()),
    });
    assert!(
        effects.iter().all(|effect| !matches!(effect, Effect::Reattach { .. } | Effect::OpenBridge { .. } | Effect::ClaimCustody { .. })),
        "closed:false 不得再次開埠"
    );
    assert!(h.unconfirmed.contains(DEVICE_BY_ID), "未確認關閉須持續阻擋");
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    assert_eq!(h.public()["last_error"], PyValue::Null);
}

/// Python clear 在裝置已離線時保留 DETACHED／CLEARED，不要求 closed:true 後重新 attach。
#[test]
fn gpx_custody_clear_device_absent_keeps_cleared() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    h.feed(ControlEvent::DeviceMissing);
    // 裁決 v053 的 O5（BC-40）：開埠在途時清單判定消失不直接改成 DETACHED。
    assert_eq!(
        h.public()["state"],
        PyValue::from("ATTACHING"),
        "前置：裝置離線、開埠仍在途"
    );

    let (rx, effects) = h.rpc_deferred(SessionRequest::Clear);
    assert_eq!(wp510r_claims(&effects, WP510R_CUSTODY_TOKEN), 1, "clear 取消帳本紀錄");
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::CloseBlocked),
    });
    assert!(
        effects.iter().all(|effect| !matches!(effect, Effect::Reattach { .. } | Effect::OpenBridge { .. } | Effect::ClaimCustody { .. })),
        "clear 回覆前不得嘗試開埠"
    );
    let response = rx.try_recv().expect("開埠工作結束後 clear 立即回覆").unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(h.public()["last_error"], PyValue::from("CLEARED"));

    let effects = h.feed(ControlEvent::CustodyTerminal {
        token: WP510R_CUSTODY_TOKEN,
        closed: true,
        error: None,
    });
    assert!(
        effects.iter().all(|effect| !matches!(effect, Effect::Reattach { .. } | Effect::OpenBridge { .. } | Effect::ClaimCustody { .. })),
        "裝置離線後不得重試"
    );
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(h.public()["last_error"], PyValue::from("CLEARED"));
}

/// 開埠在途期間 clear 即使維持舊 DETACHED 收尾，也必須清掉 Python `_reset_reprobe_progress` 的三個欄位。
#[test]
fn gpx_pending_open_clear_resets_reprobe() {
    let (mut h, _) = g15_detached_with_reprobe_history();
    let before = h.public();
    assert_eq!(before["reprobe_attempts"], PyValue::from(1), "前置：已累積重探次數");
    assert!(matches!(before["next_reprobe_at"], PyValue::Float(_)), "前置：存在退避期限");

    let opened = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert!(wp510r_open_bridge_paths(&opened).contains(&REAL_PATH.to_string()), "前置：重探開埠在途");
    let (rx, _) = h.rpc_deferred(SessionRequest::Clear);
    assert!(rx.try_recv().is_err(), "開埠終態前 clear 等待在途開埠");
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Other(PalError::io(5, "open failed"))),
    });
    let response = rx.try_recv().expect("開埠失敗後 clear 回覆").unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("DETACHED"), "非保管收尾不改既有狀態語意");
    assert_eq!(public["last_error"], PyValue::from("CLEARED"));
    g15_assert_reprobe_reset(&public, "一般開埠在途 clear");
}

/// P8-7bb9935-4（拔除版本）：同上，裝置拔除：開埠工作終態後即 DETACHED／DEVICE_REMOVED，不等帳本紀錄的關閉終態
/// （Python `update_devices` 不等被取消的 attach 作業，`origin/main:sw_core/session_manager.py:4031-4063`）。
#[test]
fn wp510r_r3_p8_7bb9935_custody_removal_completes_before_close_terminal() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let effects = h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: DetachReason::Removed,
    });
    assert_eq!(wp510r_claims(&effects, WP510R_CUSTODY_TOKEN), 1, "拔除取消帳本紀錄");
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"), "前置：開埠工作終態前");
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::CloseBlocked),
    });
    let public = h.public();
    assert_eq!(public["state"], PyValue::from("DETACHED"), "{public:?}");
    assert_eq!(public["last_error"], PyValue::from("DEVICE_REMOVED"), "{public:?}");
    assert_eq!(
        wp510r_custody_awaits(&mut h),
        vec![WP510R_CUSTODY_TOKEN as i64],
        "帳本紀錄仍在等關閉終態"
    );
}

/// S2-PAR-wp510r R4：W6 外部 attach 的 token（`BeginExternalAttach`）。
const WP510R_W6_TOKEN: u64 = 91;

/// W6 第 1 步：actor 接受 `BeginExternalAttach`，回傳同次效果。
fn wp510r_w6_begin(h: &mut CoreHarness) -> Vec<Effect> {
    let (response, effects) = h.rpc_full(SessionRequest::BeginExternalAttach {
        token: WP510R_W6_TOKEN,
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    let response = response.unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "前置：接受外部 attach：{response:?}");
    effects
}

/// 效果中是否有任何開埠（正式開埠或保管開埠）。
fn wp510r_has_open(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { .. } | Effect::ClaimCustody { .. }))
}

/// 效果中 `PollCustody` 的 token 列表（每筆效果一組）。
fn wp510r_polls(effects: &[Effect]) -> Vec<Vec<u64>> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::PollCustody { tokens } => Some(tokens.clone()),
            _ => None,
        })
        .collect()
}

/// C4 自身 ClaimForStop 的等待也必須補收。CustodyPoll 在 Open 執行、Pending 延後、Permanent 只做收尾。
fn wp510r_i21_own_custody_poll(freeze: &str) {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_birth_takeover(&mut h);
    let (release_rx, _) = h.rpc_deferred(release());
    h.feed(ControlEvent::CustodyClaimed {
        token: WP510R_CUSTODY_TOKEN,
        outcome: sw_core::mailbox::CustodyClaimOutcome::Closing,
    });
    h.feed(ControlEvent::BridgeOpened { epoch_hint: 0, result: Err(OpenFailure::CloseBlocked) });
    let thaw = match freeze {
        "pending" => match h.reg.admission_gate().freeze_if_idle("i21-poll") {
            sw_core::admission::FreezeOutcome::Frozen { token, .. } => Some(token),
            other => panic!("Pending 前置失敗：{other:?}"),
        },
        "permanent" => { h.reg.admission_gate().freeze(); None },
        _ => None,
    };
    let mut effects = h.advance(Duration::from_millis(600));
    if let Some(token) = thaw {
        assert!(wp510r_polls(&effects).is_empty(), "Pending 延後計時器");
        assert!(h.reg.admission_gate().thaw(&token));
        effects.extend(h.rpc_full(SessionRequest::GetState).1);
    }
    assert_eq!(wp510r_polls(&effects), vec![vec![WP510R_CUSTODY_TOKEN]], "自身等待必須補收（{freeze}）");
    assert!(!wp510r_has_open(&effects), "補收只做收尾");
    assert!(release_rx.try_recv().is_err(), "尚未收到補收終態，不得回成功");
    // 代 executor 回報補收的配對終態；重送或過期的終態不能再次完成 release。
    h.feed(ControlEvent::CustodyTerminal { token: WP510R_CUSTODY_TOKEN, closed: true, error: None });
    let response = release_rx.try_recv().expect("補收後回覆").unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(false));
    assert_eq!(h.public()["drain_timeout_epoch"], PyValue::Null);
    assert!(!h.state_store.last_released().is_empty(), "成功落盤");
    let duplicate = h.feed(ControlEvent::CustodyTerminal { token: WP510R_CUSTODY_TOKEN, closed: true, error: None });
    assert!(duplicate.is_empty(), "重複終態無副作用");
    assert!(release_rx.try_recv().is_err(), "只回覆一次");
    assert!(wp510r_polls(&h.advance(Duration::from_secs(1))).is_empty(), "等待清空後停止補收");
}

#[test]
fn wp510r_i21_own_custody_poll_open() { wp510r_i21_own_custody_poll("open"); }

#[test]
fn wp510r_i21_own_custody_poll_pending() { wp510r_i21_own_custody_poll("pending"); }

#[test]
fn wp510r_i21_own_custody_poll_permanent() { wp510r_i21_own_custody_poll("permanent"); }

/// S2-PAR-wp510r R4（設計 §3.1.4 W6 第 1、3 步，C6、C7）：DETACHED 的 session 接受 `BeginExternalAttach` 只記下 token，
/// 不改 state、不開埠（Python `_preopen_auto_attach_port` 開埠成功前不公開 ATTACHING，
/// `origin/main:sw_core/session_manager.py:4152-4247`）；worker 仍在開埠時的 `DeviceAttached` 不認領、不另開；token
/// 不符的 offer 忽略；相符的 `CustodyOffer` 才以 `ClaimCustody` 開埠（ATTACHING），重複的 offer 忽略。
#[test]
fn wp510r_r4_w6_begin_external_attach_waits_offer_then_claims() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"), "前置：DETACHED");
    let effects = wp510r_w6_begin(&mut h);
    assert!(!wp510r_has_open(&effects), "接受只記下 token、不開埠");
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"), "開埠成功前不公開 ATTACHING");

    let effects = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert!(!wp510r_has_open(&effects), "W6 開埠在途時不另開：{}", effects.len());
    let effects = h.feed(ControlEvent::CustodyOffer { token: WP510R_W6_TOKEN + 1 });
    assert!(!wp510r_has_open(&effects), "token 不符的 offer 忽略");

    let effects = h.feed(ControlEvent::CustodyOffer { token: WP510R_W6_TOKEN });
    let claims: Vec<_> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::ClaimCustody { token, dev, .. } => Some((*token, dev.0.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(claims, vec![(WP510R_W6_TOKEN, REAL_PATH.to_string())], "offer 後以同 token 開埠");
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "不另開新 handle"
    );
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    let effects = h.feed(ControlEvent::CustodyOffer { token: WP510R_W6_TOKEN });
    assert!(!wp510r_has_open(&effects), "重複的 offer 忽略");
}

/// S2-PAR-wp510r R4（設計 C4「補收」）：等 offer 期間 actor 以本地計時器 `CustodyPoll` 每 500 ms 發 `PollCustody{token}`
/// 並重排；收到 offer 之後不再查詢。
#[test]
fn wp510r_r4_w6_custody_poll_polls_until_offer() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_w6_begin(&mut h);
    assert!(wp510r_polls(&h.advance(Duration::from_millis(400))).is_empty(), "500 ms 前不查詢");
    let first = h.advance(Duration::from_millis(100));
    assert_eq!(wp510r_polls(&first), vec![vec![WP510R_W6_TOKEN]], "500 ms 到查詢一次");
    let second = h.advance(Duration::from_millis(500));
    assert_eq!(wp510r_polls(&second), vec![vec![WP510R_W6_TOKEN]], "仍在等 offer 時重排");
    let effects = h.feed(ControlEvent::CustodyOffer { token: WP510R_W6_TOKEN });
    assert!(wp510r_has_open(&effects), "補收的 offer 照常開埠");
    assert!(wp510r_polls(&h.advance(Duration::from_secs(2))).is_empty(), "收到 offer 後不再查詢");
}

/// S2-PAR-wp510r R4（設計 §3.1.4 W6、C5；P8-e25b69c-2 的 actor 端）：等 offer 期間 release。actor 設 RECOVERING、
/// 對該 token 發 `ClaimForStop{Release}`；紀錄仍在開埠（`Cancelled`）就等它的 `CustodyTerminal`，回條（closed:true）後才
/// RELEASED 並落盤，drain 欄位兩欄皆清（SPEC-GAP 3：經在途作業收尾的路徑）；之後遲到的 offer 不開埠。另一路：紀錄尚未
/// 登記（`Gone`，executor 寫入 tombstone）時沒有 handle 要等，立即 RELEASED。
#[test]
fn wp510r_r4_w6_release_during_offer_wait_waits_custody_terminal() {
    for outcome in [
        sw_core::mailbox::CustodyClaimOutcome::Cancelled,
        sw_core::mailbox::CustodyClaimOutcome::Gone,
    ] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        wp510r_w6_begin(&mut h);
        let (rx, effects) = h.rpc_deferred(release());
        let claims: Vec<_> = effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::ClaimForStop { token, cancel, .. } => Some((*token, *cancel)),
                _ => None,
            })
            .collect();
        assert_eq!(
            claims,
            vec![(WP510R_W6_TOKEN, sw_core::custody::CustodyCancel::Release)],
            "release 對外部 attach 的 token 發 ClaimForStop"
        );
        assert!(rx.try_recv().is_err(), "ClaimForStop 回饋前不回覆");
        assert_eq!(h.public()["state"], PyValue::from("RECOVERING"), "G-3：找到在途作業即 RECOVERING");
        h.feed(ControlEvent::CustodyClaimed {
            token: WP510R_W6_TOKEN,
            outcome,
        });
        if outcome == sw_core::mailbox::CustodyClaimOutcome::Cancelled {
            assert!(rx.try_recv().is_err(), "紀錄仍在開埠：等其關閉終態");
            assert!(h.state_store.last_released().is_empty(), "回條前不落盤 RELEASED");
            h.feed(ControlEvent::CustodyTerminal {
                token: WP510R_W6_TOKEN,
                closed: true,
                error: None,
            });
        }
        let response = rx.try_recv().expect("終態後回覆 release").unwrap();
        assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{outcome:?}：{response:?}");
        let public = h.public();
        assert_eq!(public["state"], PyValue::from("RELEASED"), "{outcome:?}");
        assert_eq!(public["released_by"], PyValue::from("cli"));
        assert_eq!(public["drain_stalled"], PyValue::Bool(false));
        assert_eq!(public["drain_timeout_epoch"], PyValue::Null);
        assert!(h.state_store.last_released().contains_key("t:COM0"), "RELEASED 落盤");
        let effects = h.feed(ControlEvent::CustodyOffer { token: WP510R_W6_TOKEN });
        assert!(!wp510r_has_open(&effects), "release 之後遲到的 offer 不開埠");
        let response = h
            .rpc(SessionRequest::BeginExternalAttach {
                token: WP510R_W6_TOKEN + 1,
                by_id: DEVICE_BY_ID.into(),
                real_path: REAL_PATH.into(),
            })
            .unwrap();
        assert_eq!(response.get("ok"), Some(&PyValue::Bool(false)), "RELEASED 拒絕外部 attach");
    }
}

/// S2-PAR-wp510r R4（設計 §3.1.4 W6）：W6 worker 未交出 handle 就結束（開埠失敗、tombstone 中止）時以 `CustodyTerminal`
/// 通知；actor 結束外部 attach、不再等 offer，之後的 `DeviceAttached` 照一般路徑開埠（交 actor 回報 ATTACH_FAILED）。
#[test]
fn wp510r_r4_w6_offer_wait_aborted_by_terminal_allows_plain_attach() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_w6_begin(&mut h);
    let effects = h.feed(ControlEvent::CustodyTerminal {
        token: WP510R_W6_TOKEN,
        closed: true,
        error: None,
    });
    assert!(!wp510r_has_open(&effects), "中止通知本身不開埠");
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert!(wp510r_polls(&h.advance(Duration::from_secs(1))).is_empty(), "不再查詢 offer");
    let effects = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert_eq!(wp510r_open_bridge_paths(&effects), vec![REAL_PATH.to_string()], "外部 attach 結束後照一般路徑開埠");
}

/// S2-PAR-wp510r R4 DR-5(d)（設計 §3.1.7：Request `BeginExternalAttach` 屬 bypass，Pending／Permanent 回拒絕）：凍結
/// 期間不記下 token、不開埠、不排 `CustodyPoll`；開埠中的 session（ATTACHING）同樣拒絕。
#[test]
fn wp510r_r4_t14_begin_external_attach_rejected_under_freeze() {
    for permanent in [false, true] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        if permanent {
            h.reg.admission_gate().freeze();
        } else {
            let _ = h.reg.admission_gate().freeze_if_idle("wp510r-r4-begin");
        }
        let (response, effects) = h.rpc_full(SessionRequest::BeginExternalAttach {
            token: WP510R_W6_TOKEN,
            by_id: DEVICE_BY_ID.into(),
            real_path: REAL_PATH.into(),
        });
        assert_eq!(response.unwrap().get("ok"), Some(&PyValue::Bool(false)), "permanent={permanent}");
        assert!(!wp510r_has_open(&effects), "凍結（permanent={permanent}）期間不開埠");
        let effects = h.feed(ControlEvent::CustodyOffer { token: WP510R_W6_TOKEN });
        assert!(!wp510r_has_open(&effects), "未接受的 token 之 offer 忽略");
    }
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let effects = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert!(wp510r_has_open(&effects), "前置：一般開埠在途");
    let response = h
        .rpc(SessionRequest::BeginExternalAttach {
            token: WP510R_W6_TOKEN,
            by_id: DEVICE_BY_ID.into(),
            real_path: REAL_PATH.into(),
        })
        .unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(false)), "已有開埠在途時拒絕");
}

/// S2-PAR-wp510r R4 DR-5(a)（設計 §3.1.7：`CustodyOffer` 屬生命週期，Pending 延後、撤銷後重播；Permanent 只關閉）：
/// 凍結前接受外部 attach、凍結後才交付 offer。Pending：不開埠，撤銷凍結後重播並以 `ClaimCustody` 開埠。Permanent：不
/// adopt、不開埠，只以 `ClaimForStop{Freeze}` 交關閉者收尾；`CustodyPoll` 在 Permanent 下照常查詢（資源收尾）。
#[test]
fn wp510r_r4_t14_custody_offer_deferred_pending_closes_permanent() {
    for permanent in [false, true] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        wp510r_w6_begin(&mut h);
        let token = if permanent {
            h.reg.admission_gate().freeze();
            None
        } else {
            match h.reg.admission_gate().freeze_if_idle("wp510r-r4-offer") {
                sw_core::admission::FreezeOutcome::Frozen { token, .. } => Some(token),
                outcome => panic!("應建立暫時凍結：{outcome:?}"),
            }
        };
        if permanent {
            assert_eq!(
                wp510r_polls(&h.advance(Duration::from_millis(500))),
                vec![vec![WP510R_W6_TOKEN]],
                "Permanent 下 CustodyPoll 照常查詢"
            );
        }
        let effects = h.feed(ControlEvent::CustodyOffer { token: WP510R_W6_TOKEN });
        assert!(!wp510r_has_open(&effects), "凍結（permanent={permanent}）期間不 adopt、不開埠");
        match token {
            Some(token) => {
                assert_eq!(wp510r_claims(&effects, WP510R_W6_TOKEN), 0, "Pending：offer 延後");
                assert!(h.reg.admission_gate().thaw(&token));
                let (_, replayed) = h.rpc_full(SessionRequest::GetState);
                assert!(
                    replayed.iter().any(|effect| matches!(
                        effect,
                        Effect::ClaimCustody { token, .. } if *token == WP510R_W6_TOKEN
                    )),
                    "撤銷凍結後重播 offer 並開埠"
                );
            }
            None => {
                let claims: Vec<_> = effects
                    .iter()
                    .filter_map(|effect| match effect {
                        Effect::ClaimForStop { token, cancel, .. } => Some((*token, *cancel)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    claims,
                    vec![(WP510R_W6_TOKEN, sw_core::custody::CustodyCancel::Freeze)],
                    "Permanent：只關閉（ClaimForStop Freeze）"
                );
            }
        }
    }
}

/// S2-PAR-wp510r R4（設計 §3.1.4 W6；Python `clear_session` 無 bridge 分支不碰在途作業，
/// `origin/main:sw_core/session_manager.py:3058-3082`，`_spawn_attach` 遇同 by_id 在途即去重 `:4115-4116`）：W6 worker 仍在
/// 開埠／PROBE（等 offer）時 `session.clear` 立即回覆 ATTACHING＋`last_error=None`，不對外部 attach 發 `ClaimForStop`；
/// 之後的 offer 照常以 `ClaimCustody` 開埠。
#[test]
fn wp510r_r4_w6_clear_during_offer_wait_keeps_external_attach() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    wp510r_w6_begin(&mut h);
    let (response, effects) = h.rpc_full(SessionRequest::Clear);
    let response = response.unwrap();
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    assert_eq!(nested_session_state(&response), PyValue::from("ATTACHING"), "{response:?}");
    assert_eq!(wp510r_claims(&effects, WP510R_W6_TOKEN), 0, "clear 不取消在途的外部 attach");
    assert!(!wp510r_has_open(&effects), "clear 不另開");
    assert_eq!(h.public()["last_error"], PyValue::Null);
    let effects = h.feed(ControlEvent::CustodyOffer { token: WP510R_W6_TOKEN });
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::ClaimCustody { token, .. } if *token == WP510R_W6_TOKEN
        )),
        "clear 之後的 offer 照常開埠"
    );
}

// ---------------------------------------------------------------------------
// S2-PAR-wp510r R5（設計 §4 R5、§3.1.4 W1、§1.2、§1.3）：佔位 W1 改由 actor。佔位 actor 先準備交接 worker（D3）、再以
// PlaceholderRaw 模式開埠；開埠結果、退休結果都回到佔位 actor 自己的執行緒處理。
// ---------------------------------------------------------------------------

/// 佔位 Raw 開埠的帳本 token（executor 預配；測試直接以此回饋）。
const WP510R_R5_TOKEN: u64 = 7_510_005;

/// RELEASED 佔位 core（Python OD-63：template 不存在、保留持久化阻擋，`origin/main:sw_core/session_manager.py:1059-1116`），
/// 裝置在線。
fn wp510r_r5_placeholder(released_by: Option<&str>) -> CoreHarness {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.init_released(
        released_by.map(str::to_string),
        released_by.map(|_| "2026-10-21T00:00:00".to_string()),
        PyValue::Null,
    );
    h.core.init_placeholder();
    let _ = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    h
}

fn wp510r_r5_has_prepare(effects: &[Effect]) -> bool {
    effects.iter().any(|effect| matches!(effect, Effect::PrepareHandoffWorker))
}

fn wp510r_r5_has_raw_open(effects: &[Effect]) -> bool {
    effects.iter().any(|effect| matches!(effect, Effect::OpenPlaceholderRaw { .. }))
}

fn wp510r_r5_retire_kind(effects: &[Effect]) -> Option<sw_core::session_core::RetireKind> {
    effects.iter().find_map(|effect| match effect {
        Effect::RetirePlaceholder { token, kind, .. } if *token == WP510R_R5_TOKEN => Some(kind.clone()),
        _ => None,
    })
}

fn wp510r_r5_discards(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|effect| matches!(effect, Effect::DiscardHandoffWorker { token } if *token == WP510R_R5_TOKEN))
        .count()
}

/// 送出佔位 `device.attach`、回饋 worker 已準備，停在 PlaceholderRaw 開埠在途；回傳 attach 的回覆接收端。
fn wp510r_r5_attach_to_open(h: &mut CoreHarness, force: bool) -> crossbeam_channel::Receiver<Result<PyDict, sw_proto::pycompat::PyErr>> {
    let (rx, effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force });
    assert!(wp510r_r5_has_prepare(&effects), "D3：佔位 attach 先準備交接 worker");
    assert!(!wp510r_r5_has_raw_open(&effects) && !wp510r_has_open(&effects), "worker 準備好之前不得開埠");
    assert!(rx.try_recv().is_err(), "開埠返回前不回覆");
    let effects = h.feed(ControlEvent::HandoffWorkerPrepared {
        token: WP510R_R5_TOKEN,
        result: Ok(()),
    });
    assert!(
        effects.iter().any(|effect| matches!(
            effect,
            Effect::OpenPlaceholderRaw { token, precheck_holders, .. }
                if *token == WP510R_R5_TOKEN && *precheck_holders != force
        )),
        "worker 準備好才以 PlaceholderRaw 模式開埠（force={force}）"
    );
    assert!(!wp510r_has_open(&effects), "佔位不以一般 OpenBridge 開埠");
    assert!(rx.try_recv().is_err(), "開埠返回前不回覆");
    rx
}

/// WP5-2（設計 v3 §1.3；D3）：交接 worker 建立失敗時回 RPC 錯誤 `can't start new thread`，不開埠、不改狀態，之後可再交接
/// （Python 先存檔才 `worker.start()` 而例外穿出 RPC，`origin/main:sw_core/session_manager.py:3633-3637`、`:4147-4150`；
/// Rust 依 D3 先準備 worker）。
#[test]
fn wp510r_r5_wp5_2_prepare_failure_replies_thread_error_without_open() {
    let mut h = wp510r_r5_placeholder(Some("cli"));
    let (rx, effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    assert!(wp510r_r5_has_prepare(&effects));
    let effects = h.feed(ControlEvent::HandoffWorkerPrepared {
        token: WP510R_R5_TOKEN,
        result: Err("can't start new thread".to_string()),
    });
    assert!(!wp510r_r5_has_raw_open(&effects) && !wp510r_has_open(&effects), "不開埠");
    assert_eq!(
        rx.try_recv().expect("立即回覆"),
        Err(sw_proto::pycompat::PyErr { message: "can't start new thread".to_string() })
    );
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    assert_eq!(h.public()["released_by"], PyValue::from("cli"));
    let _rx = wp510r_r5_attach_to_open(&mut h, false);
}

/// B-6、WP4-3(a)（設計 v3 §1.1、§1.2）：開埠成功、沒有停止待決時發 RetirePlaceholder；退休成功後回 OKS（ATTACHING 快照：
/// last_state_change_at 為退休時刻、last_error 與 released_* 清空，Python `origin/main:sw_core/session_manager.py:3592-3604`），
/// 佔位 actor 進入 retired 終態（之後的請求回 SESSION_NOT_FOUND）並結束。
#[test]
fn wp510r_r5_b6_raw_open_retires_placeholder_with_attaching_snapshot() {
    let mut h = wp510r_r5_placeholder(Some("cli"));
    let loaded_at = h.public()["last_state_change_at"].clone();
    let rx = wp510r_r5_attach_to_open(&mut h, false);
    // 佔位於 T0 載入、T1 才退休（CoreHarness 的 wall 另行設定）。
    h.set_wall_us(1_790_000_005_000_000);
    let effects = h.feed(ControlEvent::PlaceholderOpened {
        token: WP510R_R5_TOKEN,
        result: Ok(()),
        cancel: None,
    });
    assert_eq!(wp510r_r5_retire_kind(&effects), Some(sw_core::session_core::RetireKind::Opened));
    assert_eq!(wp510r_claims(&effects, WP510R_R5_TOKEN), 0, "沒有停止待決時不關閉");
    assert!(rx.try_recv().is_err(), "退休結果之前不回覆");
    let effects = h.feed(ControlEvent::RetireResult {
        token: WP510R_R5_TOKEN,
        outcome: sw_core::mailbox::RetireOutcome::Retired,
    });
    assert_eq!(wp510r_r5_discards(&effects), 0, "已交給 worker，不丟棄");
    let reply = rx.try_recv().expect("退休後回覆").expect("OKS");
    assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{reply:?}");
    let PyValue::Dict(session) = reply["session"].clone() else {
        panic!("session dict：{reply:?}");
    };
    assert_eq!(session["state"], PyValue::from("ATTACHING"));
    assert_eq!(session["last_error"], PyValue::Null);
    assert_eq!(session["released_by"], PyValue::Null);
    assert_eq!(session["released_at"], PyValue::Null);
    assert_ne!(session["last_state_change_at"], loaded_at, "WP4-3：快照由 set_state 蓋上退休時刻");
    assert!(h.core.shutdown_complete(), "退休後佔位 actor 結束");
    let gone = h.rpc(SessionRequest::GetState).expect("retired 終態回覆");
    assert_eq!(gone.get("error_code"), Some(&PyValue::from("SESSION_NOT_FOUND")), "{gone:?}");
}

/// WP1-1、WP4-1(a)、G-2（設計 v3 §1.2、v1 §1.8）：開埠在途時 release 以 ClaimForStop 取消帳本紀錄（cancel＝Release，首次期限
/// 記在紀錄上）；A 在開埠返回後回 SESSION_RECOVERING（Python 判「operation」，`origin/main:sw_core/session_manager.py:3581-3582`、
/// `:3625-3631`）；B 在關閉回條之後才回 already_released，收尾補 released_by／released_at 並落盤（`_finish_attach_op`
/// `:4339-4355`），鍵序 ok／already_released／session（`release_device` `:3209`）。
#[test]
fn wp510r_r5_wp1_1_release_during_raw_open_waits_close_then_already_released() {
    let mut h = wp510r_r5_placeholder(None);
    let attach = wp510r_r5_attach_to_open(&mut h, false);
    let (release, effects) = h.rpc_deferred(SessionRequest::Release {
        source: "cli".into(),
        reason: PyValue::Null,
    });
    let claims: Vec<_> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::ClaimForStop { token, cancel, release_deadline } => Some((*token, *cancel, release_deadline.is_some())),
            _ => None,
        })
        .collect();
    assert_eq!(
        claims,
        vec![(WP510R_R5_TOKEN, sw_core::custody::CustodyCancel::Release, true)],
        "release 取消佔位開埠的帳本紀錄，首次期限記在紀錄上"
    );
    assert!(attach.try_recv().is_err(), "WP1-1：A 不得早於開埠返回回覆");
    let _ = h.feed(ControlEvent::CustodyClaimed {
        token: WP510R_R5_TOKEN,
        outcome: sw_core::mailbox::CustodyClaimOutcome::Cancelled,
    });
    assert!(attach.try_recv().is_err() && release.try_recv().is_err());
    let _ = h.feed(ControlEvent::CustodyTerminal { token: WP510R_R5_TOKEN, closed: true, error: None });
    assert!(release.try_recv().is_err(), "開埠終態之前 release 不完成");
    let effects = h.feed(ControlEvent::PlaceholderOpened {
        token: WP510R_R5_TOKEN,
        result: Err(OpenFailure::Cancelled),
        cancel: Some(sw_core::custody::CustodyCancel::Release),
    });
    assert!(wp510r_r5_retire_kind(&effects).is_none(), "有停止待決時不退休");
    assert_eq!(wp510r_r5_discards(&effects), 1, "丟棄預先準備的 worker");
    let a = attach.try_recv().expect("開埠返回後回覆").expect("dict");
    assert_eq!(
        a.0.keys().map(String::as_str).collect::<Vec<_>>(),
        ["ok", "error_code", "drain_stalled", "drain_timeout_epoch", "session"]
    );
    assert_eq!(a.get("error_code"), Some(&PyValue::from("SESSION_RECOVERING")));
    assert_eq!(a.get("drain_stalled"), Some(&PyValue::Bool(false)));
    assert_eq!(a.get("drain_timeout_epoch"), Some(&PyValue::Null));
    let b = release.try_recv().expect("關閉回條後回覆").expect("dict");
    assert_eq!(
        b.0.keys().map(String::as_str).collect::<Vec<_>>(),
        ["ok", "already_released", "session"],
        "G-2：Python `release_device` 鍵序（origin/main:sw_core/session_manager.py:3209）"
    );
    let PyValue::Dict(session) = b["session"].clone() else {
        panic!("session dict：{b:?}");
    };
    assert_eq!(session["state"], PyValue::from("RELEASED"));
    assert_eq!(session["released_by"], PyValue::from("cli"), "WP4-1：補 released_by");
    assert!(matches!(&session["released_at"], PyValue::Str(_)), "WP4-1：補 released_at：{session:?}");
    assert_eq!(session["drain_stalled"], PyValue::Bool(false));
    assert_eq!(session["drain_timeout_epoch"], PyValue::Null);
    let row = h.state_store.last_released();
    assert!(row.values().any(|row| row.get("released_by") == Some(&PyValue::from("cli"))), "WP4-1：已落盤：{row:?}");
}

/// P8-693a29e-1、B-8（設計 v3 §1.1、§1.2）：開埠失敗依 Python 映射回覆（Held → DEVICE_STILL_HELD{pids, holder_unknown}，
/// NotFound → DEVICE_NOT_PRESENT，鍵序同 Python `attach_device` `origin/main:sw_core/session_manager.py:3510-3526`），佔位不變；
/// release 已在等待時同樣以此回覆 A，release 完成 already_released。OSError 沒有停止待決時走退休（B-7），有停止待決時回
/// SESSION_RECOVERING（`:3555`、`:3561-3567`）。
#[test]
fn wp510r_r5_p8_693a29e_1_open_failures_map_python_replies() {
    for with_release in [false, true] {
        for (name, failure) in [
            ("Held", OpenFailure::Held(holder(vec![4242], false))),
            ("NotFound", OpenFailure::NotFound),
        ] {
            let mut h = wp510r_r5_placeholder(Some("cli"));
            let attach = wp510r_r5_attach_to_open(&mut h, false);
            let release = with_release.then(|| {
                let (rx, _effects) = h.rpc_deferred(SessionRequest::Release {
                    source: "cli".into(),
                    reason: PyValue::Null,
                });
                let _ = h.feed(ControlEvent::CustodyClaimed {
                    token: WP510R_R5_TOKEN,
                    outcome: sw_core::mailbox::CustodyClaimOutcome::Cancelled,
                });
                let _ = h.feed(ControlEvent::CustodyTerminal { token: WP510R_R5_TOKEN, closed: true, error: None });
                rx
            });
            let effects = h.feed(ControlEvent::PlaceholderOpened {
                token: WP510R_R5_TOKEN,
                result: Err(failure),
                cancel: None,
            });
            assert_eq!(wp510r_r5_discards(&effects), 1, "{name}：丟棄預先準備的 worker");
            let a = attach.try_recv().expect("開埠返回後回覆").expect("dict");
            let expected = match name {
                "Held" => r#"{"ok":false,"error_code":"DEVICE_STILL_HELD","pids":[4242],"holder_unknown":false,"selector":"COM0"}"#.to_string(),
                _ => format!(r#"{{"ok":false,"error_code":"DEVICE_NOT_PRESENT","selector":"COM0","device_by_id":"{DEVICE_BY_ID}"}}"#),
            };
            assert_eq!(sw_proto::pyjson::dumps(&PyValue::Dict(a), &sw_proto::pyjson::RPC_WIRE), expected, "{name}（release={with_release}）");
            assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
            if let Some(release) = release {
                let b = release.try_recv().expect("release 收尾").expect("dict");
                assert_eq!(b.get("already_released"), Some(&PyValue::Bool(true)), "{name}：{b:?}");
                assert_eq!(h.public()["drain_stalled"], PyValue::Bool(false));
            }
        }
    }
    // OSError：沒有停止待決 → 退休（dynamic 再開，B-7）；有停止待決 → SESSION_RECOVERING。
    let mut h = wp510r_r5_placeholder(Some("cli"));
    let attach = wp510r_r5_attach_to_open(&mut h, false);
    let effects = h.feed(ControlEvent::PlaceholderOpened {
        token: WP510R_R5_TOKEN,
        result: Err(OpenFailure::Other(PalError::plain(sw_pal::traits::PalErrorKind::PermissionDenied, "Permission denied"))),
        cancel: None,
    });
    assert_eq!(
        wp510r_r5_retire_kind(&effects),
        Some(sw_core::session_core::RetireKind::OsError),
        "OSError 且未取消：退休交 dynamic_only worker"
    );
    let _ = h.feed(ControlEvent::RetireResult {
        token: WP510R_R5_TOKEN,
        outcome: sw_core::mailbox::RetireOutcome::Retired,
    });
    let reply = attach.try_recv().expect("退休後回覆").expect("OKS");
    let PyValue::Dict(session) = reply["session"].clone() else {
        panic!("session dict：{reply:?}");
    };
    assert_eq!(session["state"], PyValue::from("DETACHED"));
    assert_eq!(session["last_error"], PyValue::from("ATTACH_FAILED:PermissionError"));
    assert!(matches!(&session["detached_at"], PyValue::Str(_)), "{session:?}");
}

/// DR-5(b)、設計 §3.1.7（T14）：佔位 Raw 的開埠結果在凍結前入列、凍結後交付——Pending 延後（撤銷後重播並退休），
/// Permanent 只關閉（ClaimForStop Freeze）、不退休，A 回 SESSION_RECOVERING。立即回饋（HandoffWorkerPrepared、RetireResult）
/// 三種狀態都立即處理；凍結時已準備好的 worker 不開埠（新工作不執行），以 `handoff_frozen` 回覆並丟棄 worker。
#[test]
fn wp510r_r5_t14_placeholder_opened_deferred_pending_closes_permanent() {
    for permanent in [false, true] {
        let mut h = wp510r_r5_placeholder(Some("cli"));
        let attach = wp510r_r5_attach_to_open(&mut h, false);
        let token = if permanent {
            h.reg.admission_gate().freeze();
            None
        } else {
            match h.reg.admission_gate().freeze_if_idle("wp510r-r5-raw") {
                sw_core::admission::FreezeOutcome::Frozen { token, .. } => Some(token),
                outcome => panic!("應建立暫時凍結：{outcome:?}"),
            }
        };
        let effects = h.feed(ControlEvent::PlaceholderOpened {
            token: WP510R_R5_TOKEN,
            result: Ok(()),
            cancel: None,
        });
        assert!(wp510r_r5_retire_kind(&effects).is_none(), "凍結期間不退休（permanent={permanent}）");
        match token {
            Some(token) => {
                assert_eq!(wp510r_claims(&effects, WP510R_R5_TOKEN), 0, "Pending：延後");
                assert!(attach.try_recv().is_err());
                assert!(h.reg.admission_gate().thaw(&token));
                let (_, replayed) = h.rpc_full(SessionRequest::GetState);
                assert_eq!(
                    wp510r_r5_retire_kind(&replayed),
                    Some(sw_core::session_core::RetireKind::Opened),
                    "撤銷凍結後重播並退休"
                );
            }
            None => {
                let claims: Vec<_> = effects
                    .iter()
                    .filter_map(|effect| match effect {
                        Effect::ClaimForStop { token, cancel, .. } => Some((*token, *cancel)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    claims,
                    vec![(WP510R_R5_TOKEN, sw_core::custody::CustodyCancel::Freeze)],
                    "Permanent：只關閉"
                );
                let a = attach.try_recv().expect("Permanent 下回覆").expect("dict");
                assert_eq!(a.get("error_code"), Some(&PyValue::from("SESSION_RECOVERING")), "{a:?}");
            }
        }
    }
    for permanent in [false, true] {
        let mut h = wp510r_r5_placeholder(Some("cli"));
        let (rx, effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
        assert!(wp510r_r5_has_prepare(&effects));
        if permanent {
            h.reg.admission_gate().freeze();
        } else {
            let _ = h.reg.admission_gate().freeze_if_idle("wp510r-r5-prepare");
        }
        let effects = h.feed(ControlEvent::HandoffWorkerPrepared {
            token: WP510R_R5_TOKEN,
            result: Ok(()),
        });
        assert!(!wp510r_r5_has_raw_open(&effects), "凍結期間不開埠（permanent={permanent}）");
        assert_eq!(wp510r_r5_discards(&effects), 1, "丟棄已準備的 worker");
        let reply = rx.try_recv().expect("立即回饋於凍結下立即處理").expect("dict");
        assert_eq!(reply.get("error_code"), Some(&PyValue::from("FLUSHED_BY_SHUTDOWN")), "{reply:?}");
        assert_eq!(reply.get("reason"), Some(&PyValue::from("handoff_frozen")), "{reply:?}");
        assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    }
    // RetireResult（立即回饋）在凍結下立即處理：executor 在鎖內看到凍結就不退休（Invalid），A 回 SESSION_RECOVERING。
    for permanent in [false, true] {
        let mut h = wp510r_r5_placeholder(Some("cli"));
        let attach = wp510r_r5_attach_to_open(&mut h, false);
        let effects = h.feed(ControlEvent::PlaceholderOpened {
            token: WP510R_R5_TOKEN,
            result: Ok(()),
            cancel: None,
        });
        assert_eq!(wp510r_r5_retire_kind(&effects), Some(sw_core::session_core::RetireKind::Opened));
        if permanent {
            h.reg.admission_gate().freeze();
        } else {
            let _ = h.reg.admission_gate().freeze_if_idle("wp510r-r5-retire");
        }
        let effects = h.feed(ControlEvent::RetireResult {
            token: WP510R_R5_TOKEN,
            outcome: sw_core::mailbox::RetireOutcome::Invalid { device: false, closing: false },
        });
        assert_eq!(wp510r_r5_discards(&effects), 1, "丟棄已準備的 worker（permanent={permanent}）");
        let reply = attach.try_recv().expect("凍結下立即回覆").expect("dict");
        assert_eq!(reply.get("error_code"), Some(&PyValue::from("SESSION_RECOVERING")), "{reply:?}");
        assert!(!h.core.retired(), "未退休");
        assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    }
}

/// P8-a07fdfb-1（審查第 1 輪 High）：佔位 Raw 開埠回一般 OSError，但帳本紀錄在開埠期間已被取消（裝置改指 Device、release
/// Release）時，佔位 actor 不得退休：丟棄預先準備的 worker，A 依 Python 已取消的 OSError 分支回 SESSION_RECOVERING
/// （RELEASED 佔位快照，`origin/main:sw_core/session_manager.py:3529-3531`、`:3561-3567`），佔位維持 RELEASED。未取消的
/// OSError 照舊退休（B-7），且退休效果帶原開埠路徑供 executor 在鎖內核對。
#[test]
fn wp510r_r5_p8_a07fdfb_1_cancelled_oserror_replies_recovering_without_retire() {
    let permission = || OpenFailure::Other(PalError::plain(sw_pal::traits::PalErrorKind::PermissionDenied, "Permission denied"));
    for cancel in [sw_core::custody::CustodyCancel::Device, sw_core::custody::CustodyCancel::Release] {
        let mut h = wp510r_r5_placeholder(Some("cli"));
        let attach = wp510r_r5_attach_to_open(&mut h, false);
        let before = h.public();
        let effects = h.feed(ControlEvent::PlaceholderOpened {
            token: WP510R_R5_TOKEN,
            result: Err(permission()),
            cancel: Some(cancel),
        });
        assert!(wp510r_r5_retire_kind(&effects).is_none(), "已取消（{cancel:?}）的 OSError 不退休");
        assert_eq!(wp510r_r5_discards(&effects), 1, "{cancel:?}：丟棄預先準備的 worker");
        let a = attach.try_recv().expect("開埠返回後回覆").expect("dict");
        let mut expected = PyDict::new();
        expected.insert("ok", PyValue::Bool(false));
        expected.insert("error_code", PyValue::from("SESSION_RECOVERING"));
        expected.insert("drain_stalled", PyValue::Bool(false));
        expected.insert("drain_timeout_epoch", PyValue::Null);
        expected.insert("session", PyValue::Dict(before.clone()));
        assert_eq!(
            sw_proto::pyjson::dumps(&PyValue::Dict(a), &sw_proto::pyjson::RPC_WIRE),
            sw_proto::pyjson::dumps(&PyValue::Dict(expected), &sw_proto::pyjson::RPC_WIRE),
            "{cancel:?}：A 回 SESSION_RECOVERING，佔位快照不變"
        );
        assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
        assert!(!h.core.retired(), "未退休");
    }
    let mut h = wp510r_r5_placeholder(Some("cli"));
    let _attach = wp510r_r5_attach_to_open(&mut h, false);
    let effects = h.feed(ControlEvent::PlaceholderOpened {
        token: WP510R_R5_TOKEN,
        result: Err(permission()),
        cancel: None,
    });
    let paths: Vec<_> = effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::RetirePlaceholder { token, real_path, .. } if *token == WP510R_R5_TOKEN => Some(real_path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(paths, vec![REAL_PATH.to_string()], "未取消的 OSError 退休，效果帶原開埠路徑");
}

// ---------------------------------------------------------------------------
// S2-PAR-wp510r R6（設計 §4 R6、§3.1.7）：T14 凍結案例收尾與本包累積的審查回歸。
// ---------------------------------------------------------------------------

/// 審查 P8-7bb9935-5（設計 §3.1.7「新工作的 OpenBridge：Pending／Permanent 不執行」）：出生即接管的 session 在交接凍結
/// 期間建構時，啟動效果不得執行 `ClaimCustody`。Pending：開埠延後，撤銷凍結後才以同一 token 開埠；Permanent：只關閉
/// （`ClaimForStop(Freeze)`，不 adopt），與 W6 offer 在 Permanent 下的處置相同（`custody_offer`）。
#[test]
fn wp510r_r6_t14_birth_takeover_claim_custody_deferred_pending_closes_permanent() {
    for permanent in [false, true] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        let freeze = if permanent {
            h.reg.admission_gate().freeze();
            None
        } else {
            match h.reg.admission_gate().freeze_if_idle("wp510r-r6-birth") {
                sw_core::admission::FreezeOutcome::Frozen { token, .. } => Some(token),
                outcome => panic!("應建立暫時凍結：{outcome:?}"),
            }
        };
        h.core.init_external_attach(WP510R_CUSTODY_TOKEN, REAL_PATH);
        let startup = h.core.take_startup_effects();
        assert!(
            wp510r_custody_open_paths(&startup, WP510R_CUSTODY_TOKEN).is_empty(),
            "凍結（permanent={permanent}）期間啟動效果不得 ClaimCustody"
        );
        assert!(!wp510r_has_open(&startup), "凍結期間不得開埠");
        assert_eq!(h.public()["state"], PyValue::from("ATTACHING"), "permanent={permanent}");
        match freeze {
            Some(freeze) => {
                assert_eq!(wp510r_claims(&startup, WP510R_CUSTODY_TOKEN), 0, "Pending：延後，不關閉");
                let (_, effects) = h.rpc_full(SessionRequest::GetState);
                assert!(
                    wp510r_custody_open_paths(&effects, WP510R_CUSTODY_TOKEN).is_empty(),
                    "Pending 期間其他事件不得帶出開埠"
                );
                assert!(h.reg.admission_gate().thaw(&freeze));
                let (_, replayed) = h.rpc_full(SessionRequest::GetState);
                assert_eq!(
                    wp510r_custody_open_paths(&replayed, WP510R_CUSTODY_TOKEN),
                    vec![REAL_PATH.to_string()],
                    "撤銷凍結後以同一 token 開埠"
                );
            }
            None => {
                let claims: Vec<_> = startup
                    .iter()
                    .filter_map(|effect| match effect {
                        Effect::ClaimForStop { token, cancel, .. } => Some((*token, *cancel)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(
                    claims,
                    vec![(WP510R_CUSTODY_TOKEN, sw_core::custody::CustodyCancel::Freeze)],
                    "Permanent：只關閉（ClaimForStop Freeze）"
                );
            }
        }
    }
}

/// 審查 P8-566d90b-5 之一（Python `shutdown_drain` 只收尾作業、不改 session 狀態，`origin/main:sw_core/session_manager.py:1181-1239`）：
/// RELEASED 的 session 帶著退休 bridge（DR-4 前置）收到 shutdown：等回條期間與回條之後都維持 RELEASED，`last_error`
/// 不被改寫。
#[test]
fn wp510r_r6_p8_566d90b_5_released_shutdown_keeps_released_state() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (r_epoch, r_stop) = wp510r_released_attach_commit_failure(&mut h);
    let before = h.public();
    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    assert!(shutdown_rx.try_recv().is_err(), "回條前 shutdown 不得回覆");
    let waiting = h.public();
    assert_eq!(waiting["state"], PyValue::from("RELEASED"), "等退休 bridge 期間維持 RELEASED：{waiting:?}");
    assert_eq!(waiting["last_error"], before["last_error"]);
    h.receipt(r_epoch, r_stop).handle_closed(true).feed();
    assert!(h.core.shutdown_complete());
    assert_eq!(shutdown_rx.try_recv().unwrap().unwrap()["ok"], PyValue::Bool(true));
    let after = h.public();
    assert_eq!(after["state"], PyValue::from("RELEASED"), "收尾後仍為 RELEASED：{after:?}");
    assert_eq!(after["last_error"], before["last_error"], "收尾不改寫 last_error：{after:?}");
}

/// 審查 P8-566d90b-5 之二（Python shutdown 等所有排空作業，含 attach 衍生的退休 bridge，`origin/main:sw_core/session_manager.py:1181-1239`）：
/// READY 的 session 同時有自身 bridge 與退休 bridge 時 shutdown：自身 bridge 的回條先到不得完成停止，退休 bridge 回條
/// `handle_closed:true` 之後才回覆 shutdown 並報已排空。
#[test]
fn wp510r_r6_p8_566d90b_5_shutdown_waits_retired_bridge_after_own_receipt() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let stale = h.opened_bridge("/fake/tty-stale");
    let stale_epoch = stale.epoch;
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(stale),
    });
    let (r_epoch, r_stop) = h.pending_stop();
    assert_eq!(r_epoch, stale_epoch, "前置：多餘的 bridge 退休並開始排空");
    assert_eq!(wp510r_retired_epochs(&mut h), vec![stale_epoch as i64]);
    let (shutdown_tx, shutdown_rx) = bounded(1);
    h.feed(ControlEvent::Shutdown { reply: shutdown_tx });
    let (own_epoch, own_stop) = h.pending_stop();
    assert_ne!(own_epoch, r_epoch, "前置：shutdown 排空自身 bridge");
    h.receipt(own_epoch, own_stop).handle_closed(true).feed();
    assert!(shutdown_rx.try_recv().is_err(), "自身 bridge 收尾後仍須等退休 bridge 回條");
    assert!(!h.core.shutdown_complete(), "退休 bridge 未確認關閉不得報已排空");
    h.receipt(r_epoch, r_stop).handle_closed(true).feed();
    assert!(h.core.shutdown_complete());
    assert_eq!(shutdown_rx.try_recv().unwrap().unwrap()["ok"], PyValue::Bool(true));
}

/// 審查 P8-c92ef3e-1 之一：持有尚未開埠的帳本紀錄（`AcceptCustody{open_now:false}`）時 bind 到他處，bind 的
/// `ClaimForStop(Bind)` 已認領該紀錄（關閉中）；此時 `session.recover` 回 REATTACH、ATTACHING，不得再以 `ClaimCustody`
/// 認領或另發一般 `OpenBridge`（Python `_spawn_attach` 遇同 by_id 在途作業即去重，`origin/main:sw_core/session_manager.py:4115-4116`）。
/// 關閉終態到了 bind 才完成改綁（DETACHED）。
#[test]
fn wp510r_r6_p8_c92ef3e_1_recover_after_bind_claimed_custody_does_not_open() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let accepted = h
        .rpc(SessionRequest::AcceptCustody {
            token: WP510R_CUSTODY_TOKEN,
            by_id: DEVICE_BY_ID.into(),
            real_path: REAL_PATH.into(),
            open_now: false,
        })
        .unwrap();
    assert_eq!(accepted.get("ok"), Some(&PyValue::Bool(true)), "{accepted:?}");
    let (bind_rx, effects) = h.rpc_deferred(bind_to(WP510R_BIND_TARGET));
    assert_eq!(wp510r_claims(&effects, WP510R_CUSTODY_TOKEN), 1, "前置：bind 取消帳本紀錄");
    assert!(bind_rx.try_recv().is_err(), "前置：bind 等關閉終態");
    // recover 在 bind 的 `ClaimForStop` 已發出、認領結果尚未交回時到達（取消者已在收尾）。
    let (response, effects) = h.rpc_full(wp510r_recover());
    let response = response.unwrap();
    assert_eq!(response.get("action"), Some(&PyValue::from("REATTACH")), "{response:?}");
    assert!(
        wp510r_custody_open_paths(&effects, WP510R_CUSTODY_TOKEN).is_empty(),
        "紀錄已由取消者認領：recover 不得再 ClaimCustody"
    );
    assert!(wp510r_open_bridge_paths(&effects).is_empty(), "recover 不得另發一般 OpenBridge");
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    wp510r_custody_claimed(&mut h, sw_core::mailbox::CustodyClaimOutcome::Closing);
    assert!(bind_rx.try_recv().is_err(), "bind 等關閉終態");
    let effects = h.feed(ControlEvent::CustodyTerminal {
        token: WP510R_CUSTODY_TOKEN,
        closed: true,
        error: None,
    });
    assert!(wp510r_custody_open_paths(&effects, WP510R_CUSTODY_TOKEN).is_empty());
    let bound = bind_rx.try_recv().expect("關閉終態後 bind 應回覆").unwrap();
    assert_eq!(bound.get("ok"), Some(&PyValue::Bool(true)), "{bound:?}");
    assert_eq!(h.public()["device_by_id"], PyValue::from(WP510R_BIND_TARGET));
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
}

/// 審查 P8-c92ef3e-1 之二（SPEC-GAP 2 條件 2：通知只結算目前仍在等的那一筆）：第一次（帶 ack 的）release 完成後，
/// session 重新 attach 到 READY 並帶著退休 bridge；以不帶 ack 的 `Release` 建立排空自身 bridge 的新停止（不更新
/// `release_wait_rt`）。第一次 release 遺留的 `ReleaseDeadlineElapsed` 遲到時不得讓新停止回 DRAIN_STALLED；兩個回條
/// `handle_closed:true` 後新 release 照常完成。
#[test]
fn wp510r_r6_p8_c92ef3e_1_stale_notice_does_not_stall_unacked_release() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (first_rx, first_wait) = wp510r_release_with_ack(&mut h);
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).handle_closed(true).feed();
    let first = first_rx.try_recv().expect("前置：第一次 release 收尾").unwrap();
    assert_eq!(first.get("ok"), Some(&PyValue::Bool(true)), "{first:?}");
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    h.bridge_ok();
    let attached = attach_rx.try_recv().expect("前置：device.attach 回覆").unwrap();
    assert_eq!(attached.get("ok"), Some(&PyValue::Bool(true)), "{attached:?}");
    let (epoch, fsm_gen) = (h.epoch(), h.core.generations().fsm_gen);
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(h.public()["state"], PyValue::from("READY"), "前置：重新 attach 到 READY");
    let stale = h.opened_bridge("/fake/tty-stale");
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(stale),
    });
    let (r_epoch, r_stop) = h.pending_stop();
    let (rx, _) = h.rpc_deferred(release());
    let (own_epoch, own_stop) = h.pending_stop();
    assert_ne!(own_epoch, r_epoch, "前置：新 release 排空自身 bridge");
    assert!(rx.try_recv().is_err(), "前置：新 release 等待中");
    let (ack, _) = h.rpc_full(wp510r_notice(&first_wait));
    assert_eq!(ack.unwrap().get("ok"), Some(&PyValue::Bool(true)));
    assert!(rx.try_recv().is_err(), "第一次 release 的遲到通知不得結算新的停止");
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(false));
    h.receipt(own_epoch, own_stop).handle_closed(true).feed();
    h.receipt(r_epoch, r_stop).handle_closed(true).feed();
    let done = rx.try_recv().expect("兩個回條到齊後 release 回覆").unwrap();
    assert_eq!(done.get("ok"), Some(&PyValue::Bool(true)), "{done:?}");
    assert_eq!(nested_session_state(&done), PyValue::from("RELEASED"), "{done:?}");
}

// ---------------------------------------------------------------------------
// S2-PAR-wp510r 第 12 項第 2 輪：審查 P8-add3ca0-1（parked 關閉逾時後遲到回條完成首次 release）。
// 第 15 項（擁有者 2026-11-11「wp510r release 等待改為 actor 主導」）改寫：manager 的 `CompleteStalledRelease` 遲到補送
// 已刪除，release 由 actor 以 `ClaimByIdForRelease` 認領 by_id 上的紀錄並保留停止待決，遲到的關閉終態
// （`CustodyTerminal`）直接完成首次 release。結果斷言不變（RELEASED、首次請求的來源與 reason、清 drain 欄位、落盤、
// 不啟動新工作）。Python `release_device` 在 RPC 執行緒同步處理（`origin/main:sw_core/session_manager.py:3095-3219`），
// 逾時後作業才收尾時 `_finish_attach_op` 完成 release（`:4340-4363`）。
// ---------------------------------------------------------------------------

/// 審查 P8-add3ca0-1 的 T14 凍結分類（設計 §3.1.7）：release 認領別的關閉者正在關閉的紀錄（DR-2 b），等滿首次期限回
/// DRAIN_STALLED（T-1）後，遲到的成功終態 `CustodyTerminal`（生命週期事件：Open／Permanent 處理、Pending 延後、撤銷後
/// 重播）完成首次 release：RELEASED、`released_by`／`released_reason` 取首次請求、清 `drain_stalled`／`drain_timeout_epoch`、
/// 落盤，且不啟動新工作（不發 OpenBridge）。第 15 項改寫：原本以 manager 送出的 `CompleteStalledRelease`（Request，bypass）
/// 驅動；actor 主導後完成由 actor 自己的停止待決承擔，Pending 期間的完成時點隨 `CustodyTerminal` 的分類延到撤銷之後。
#[test]
fn wp510r_r6_p8_add3ca0_1_complete_stalled_release_under_each_freeze_state() {
    const TOKEN: u64 = 0x15_0001;
    for freeze in ["open", "pending", "permanent"] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.next_release_claims = vec![sw_core::mailbox::ReleaseClaim {
            token: TOKEN,
            outcome: sw_core::mailbox::CustodyClaimOutcome::Closing,
            deadline: std::time::Instant::now() + Duration::from_secs(3),
        }];
        let (rx, _) = h.rpc_deferred(SessionRequest::Release {
            source: "agent".into(),
            reason: PyValue::from("late-close"),
        });
        assert_eq!(h.release_claim_requests.len(), 1, "{freeze}：release 先認領 by_id");
        assert_eq!(h.release_claim_requests[0].0, "/s/by-id/usb-A", "{freeze}");
        assert!(rx.try_recv().is_err(), "{freeze}：回條前不回覆");
        assert_eq!(h.public()["state"], PyValue::from("RECOVERING"), "{freeze}：G-3");
        let _ = h.advance(Duration::from_secs(4));
        let stalled = rx
            .try_recv()
            .unwrap_or_else(|_| panic!("{freeze}：首次期限回 DRAIN_STALLED"))
            .unwrap();
        assert_eq!(stalled.get("error_code"), Some(&PyValue::from("DRAIN_STALLED")), "{freeze}");
        assert_eq!(h.public()["drain_stalled"], PyValue::Bool(true), "前置（{freeze}）");
        assert!(!h.state_store.last_released().contains_key("t:COM0"), "{freeze}：逾時當下不落盤");
        let thaw = match freeze {
            "pending" => match h.reg.admission_gate().freeze_if_idle("wp510r-late-release") {
                sw_core::admission::FreezeOutcome::Frozen { token, .. } => Some(token),
                outcome => panic!("應建立暫時凍結：{outcome:?}"),
            },
            "permanent" => {
                h.reg.admission_gate().freeze();
                None
            }
            _ => None,
        };
        let effects = h.feed(ControlEvent::CustodyTerminal {
            token: TOKEN,
            closed: true,
            error: None,
        });
        assert!(wp510r_open_bridge_paths(&effects).is_empty(), "{freeze}：不啟動新工作");
        if let Some(token) = thaw {
            assert_eq!(h.public()["state"], PyValue::from("RECOVERING"), "Pending：關閉終態延後");
            assert!(h.reg.admission_gate().thaw(&token));
            let _ = h.rpc(SessionRequest::GetState);
        }
        let public = h.public();
        assert_eq!(public["state"], PyValue::from("RELEASED"), "{freeze}：{public:?}");
        assert_eq!(public["released_by"], PyValue::from("agent"), "{freeze}");
        assert_eq!(public["released_reason"], PyValue::from("late-close"), "{freeze}");
        assert_eq!(public["drain_stalled"], PyValue::Bool(false), "{freeze}");
        assert_eq!(public["drain_timeout_epoch"], PyValue::Null, "{freeze}");
        assert!(
            h.state_store.last_released().contains_key("t:COM0"),
            "{freeze}：RELEASED 必須落盤"
        );
        let again = h
            .rpc(SessionRequest::Release {
                source: "cli".into(),
                reason: PyValue::Null,
            })
            .unwrap();
        assert_eq!(again.get("already_released"), Some(&PyValue::Bool(true)), "{freeze}：{again:?}");
    }
}

/// 審查 P8-add3ca0-1：遲到的關閉終態抵達時 session 已是 RELEASED（例如之後另一個 release 已完成）：不屬目前等待的 token
/// 不產生效果，之後的 release 冪等回 `already_released`，不改動 drain 欄位、不刷新 `released_by`。第 15 項改寫：原本的
/// 遲到 `CompleteStalledRelease` 已刪除，改以 actor 模型下可達的遲到 `CustodyTerminal` 驗同一結果。
#[test]
fn wp510r_r6_p8_add3ca0_1_complete_stalled_release_on_released_is_idempotent() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let first = h
        .rpc(SessionRequest::Release {
            source: "cli".into(),
            reason: PyValue::Null,
        })
        .unwrap();
    assert_eq!(first.get("ok"), Some(&PyValue::Bool(true)), "{first:?}");
    let released_at = h.public()["released_at"].clone();
    let late = h.feed(ControlEvent::CustodyTerminal {
        token: 0x15_0002,
        closed: true,
        error: None,
    });
    assert!(late.is_empty(), "不屬目前等待的終態不產生效果：{} 個效果", late.len());
    let again = h
        .rpc(SessionRequest::Release {
            source: "agent".into(),
            reason: PyValue::from("late-close"),
        })
        .unwrap();
    assert_eq!(again.get("already_released"), Some(&PyValue::Bool(true)), "{again:?}");
    let public = h.public();
    assert_eq!(public["released_by"], PyValue::from("cli"), "不刷新 provenance");
    assert_eq!(public["released_at"], released_at);
    assert_eq!(public["drain_stalled"], PyValue::Bool(false));
}

// ---- device attach 成功後立即清除 last_error（Python `attach_device` 於設 ATTACHING 時清除）----

fn release_then_deferred_attach(h: &mut CoreHarness) -> crossbeam_channel::Receiver<Result<PyDict, sw_proto::pycompat::PyErr>> {
    h.to_ready();
    let (_release_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    attach_rx
}

fn assert_attach_reply_and_attaching_cleared(h: &mut CoreHarness, attach_rx: &crossbeam_channel::Receiver<Result<PyDict, sw_proto::pycompat::PyErr>>) {
    h.bridge_ok();
    let response = attach_rx.try_recv().unwrap().unwrap();
    let PyValue::Dict(session) = &response["session"] else {
        panic!("device.attach 應帶 session");
    };
    assert_eq!(session["state"], PyValue::from("ATTACHING"));
    assert_eq!(session["last_error"], PyValue::Null, "回應內 last_error");
    assert_eq!(session["last_error_detail"], PyValue::Null);
    let listed = h.public();
    assert_eq!(listed["state"], PyValue::from("ATTACHING"));
    assert_eq!(listed["last_error"], PyValue::Null, "ATTACHING 期間");
    assert_eq!(listed["last_error_detail"], PyValue::Null);
}

#[test]
fn attach_clears_released_last_error_before_reply() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let attach_rx = release_then_deferred_attach(&mut h);
    assert_eq!(h.public()["last_error"], PyValue::from("RELEASED"));
    assert_attach_reply_and_attaching_cleared(&mut h, &attach_rx);
    let (epoch, fsm_gen) = (h.epoch(), h.core.generations().fsm_gen);
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(h.public()["state"], PyValue::from("READY"));
    assert_eq!(h.public()["last_error"], PyValue::Null);
}

#[test]
fn attach_clears_other_last_error_before_reply() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (_release_rx, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    h.core.set_last_error_for_test(Some("LOGIN_REQUIRED"), Some("keep-me"));
    assert_eq!(h.public()["last_error"], PyValue::from("LOGIN_REQUIRED"));
    let (attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    assert_attach_reply_and_attaching_cleared(&mut h, &attach_rx);
}

#[test]
fn attach_failure_keeps_last_error_behaviour() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let attach_rx = release_then_deferred_attach(&mut h);
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::NotFound),
    });
    session_error(&attach_rx.try_recv().unwrap().unwrap(), "DEVICE_NOT_PRESENT");
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    assert_eq!(h.public()["last_error"], PyValue::from("RELEASED"));

    let mut other = CoreHarness::new(SHELL_PROFILE);
    let attach_rx = release_then_deferred_attach(&mut other);
    other.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Other(PalError::io(5, "open failed"))),
    });
    assert_eq!(attach_rx.try_recv().unwrap().unwrap()["ok"], PyValue::Bool(true));
    assert_eq!(other.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(other.public()["last_error"], PyValue::from("ATTACH_FAILED:OSError"));
}

/// issue 393（V053-e63bac8-1）：停止途中才拔除板子，也必須放開 com0com console；直接拔除的路徑已另有測試。
#[test]
fn i393_removal_during_a_pending_stop_stops_the_serial_console() {
    for request in [SessionRequest::Clear, release()] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let (_rx, _) = h.rpc_deferred(request);
        let _ = h.pending_stop();
        for reason in [DetachReason::Rebound, DetachReason::Removed] {
            let removed = matches!(reason, DetachReason::Removed);
            let effects = h.feed(ControlEvent::DeviceDetached { by_id: DEVICE_BY_ID.into(), reason });
            assert_eq!(effects.iter().filter(|e| matches!(e, Effect::ConsoleStopSerial)).count(), usize::from(removed));
        }
    }
}
