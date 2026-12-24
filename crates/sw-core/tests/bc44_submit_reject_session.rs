//! BC-44 的 core 層案例。狀態造成的拒絕（下列前六支）Rust 與 Python 都附 `session`，不在 BC-44 的差異內，
//! 這裡鎖住 Rust 側；最後一支「佇列未註冊」是命令登錄表的拒絕（Python 只回 `session_id`、不附 `session`），
//! 屬 BC-44，但正式流程中 READY 一定已註冊佇列，只能以 `force_state` 造出。
//! RPC 層的案例見 `crates/sw-daemon/tests/bc44_submit_reject_session.rs`。

#![cfg(feature = "test-fakes")]

mod support;

use std::time::Duration;

use support::*;
use sw_core::mailbox::ControlEvent;
use sw_core::op_runner::OpOutcome;
use sw_core::session_core::{SessionRequest, SessionState};
use sw_proto::pyjson::{PyDict, PyValue};

fn submit(h: &mut CoreHarness) -> PyDict {
    h.rpc(SessionRequest::Submit(agent_submit("ls")))
        .expect("submit 回覆")
}

fn assert_rejected_with_session(response: &PyDict, code: &str) {
    assert_eq!(response["ok"], PyValue::Bool(false), "{response:?}");
    assert_eq!(response["error_code"], PyValue::from(code), "{response:?}");
    assert!(
        matches!(response.get("session"), Some(PyValue::Dict(_))),
        "應附 session：{response:?}"
    );
}

#[test]
fn not_ready_rejection_has_session() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    assert_rejected_with_session(&submit(&mut h), "SESSION_NOT_READY");
}

#[test]
fn passthrough_not_ready_rejection_has_session() {
    let mut h = CoreHarness::new(PASSTHROUGH_PROFILE);
    h.attach_device();
    h.bridge_ok();
    assert_eq!(h.core.state(), SessionState::Attached);
    let response = submit(&mut h);
    assert_rejected_with_session(&response, "SESSION_NOT_READY");
    assert!(
        response.get("passthrough_ready_in_s").is_some(),
        "{response:?}"
    );
}

#[test]
fn profile_not_command_capable_rejection_has_session() {
    let mut h = CoreHarness::new(SHELL_NO_PROBE_PROFILE);
    h.attach_device();
    h.bridge_ok();
    assert_eq!(h.core.state(), SessionState::Attached);
    assert_rejected_with_session(&submit(&mut h), "PROFILE_NOT_COMMAND_CAPABLE");
}

#[test]
fn recovering_rejection_has_session() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let started = h.start_foreground_command("reboot");
    let epoch = h.epoch();
    h.feed(ControlEvent::UartTxCompleted {
        epoch,
        op_id: started.op_id,
        confirmed_bytes: 7,
        unknown: false,
    });
    h.feed(ControlEvent::OpFinished {
        op_id: started.op_id,
        epoch,
        outcome: OpOutcome::RebootExpected,
        after_rx_seq: None,
    });
    assert_eq!(h.core.state(), SessionState::Recovering);
    assert_rejected_with_session(&submit(&mut h), "SESSION_RECOVERING");
}

#[test]
fn flashing_rejection_has_session() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.force_state(SessionState::Flashing);
    assert_rejected_with_session(&submit(&mut h), "FLASHING_BUSY");
}

#[test]
fn quiet_gate_rejections_have_session() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.rx(b"\r\nU-Boot 2024.04 (Oct 01 2024)\r\n");
    assert_rejected_with_session(&submit(&mut h), "AUTOBOOT_QUIET");
    // 再確認期限（300 s）過後落終態。
    h.advance(Duration::from_secs(400));
    assert_rejected_with_session(&submit(&mut h), "READY_UNCONFIRMED");
}

#[test]
fn unregistered_queue_rejection_adds_session() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.force_state(SessionState::Ready);
    let response = submit(&mut h);
    assert_rejected_with_session(&response, "SESSION_NOT_READY");
    assert_eq!(
        response["session_id"],
        PyValue::from("t:COM0"),
        "{response:?}"
    );
}
