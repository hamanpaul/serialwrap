//! issue 300：裝置仍在 manager 快照時，NotFound 開埠失敗須沿既有 reprobe 重試。
#![cfg(feature = "test-fakes")]

mod support;

use std::time::Duration;
use std::time::Instant;

use support::*;
use sw_core::mailbox::{ControlEvent, OpenFailure};
use sw_core::session_core::{Effect, SessionState};
use sw_core::session_core::SessionRequest;
use sw_proto::pyjson::PyValue;
use sw_pal::traits::PalError;

const NOT_FOUND: &str = "ATTACH_FAILED:FileNotFoundError";

fn io_error_then_not_found() -> CoreHarness {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.fake_device.remove();
    h.feed(ControlEvent::UartIoError {
        epoch: h.epoch(),
        reason: "SERIAL_READ:5".into(),
    });
    let (epoch, stop) = h.pending_stop();
    let effects = h.receipt(epoch, stop).feed();
    assert!(
        effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "IoError 關閉回條後應沿既有路徑嘗試一次重新開埠"
    );
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::NotFound),
    });
    assert_eq!(h.core.state(), SessionState::Detached);
    assert_eq!(
        h.public()["last_error"],
        PyValue::from("ATTACH_FAILED:FileNotFoundError")
    );
    h.add_serial_device(REAL_PATH);
    h
}

#[test]
fn i300_io_error_not_found_retries_without_device_delta() {
    let mut h = io_error_then_not_found();
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(0));

    let effects = h.advance(Duration::from_secs(1));
    assert!(
        effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == REAL_PATH)),
        "裝置仍在原快照且沒有 DeviceAttached／DeviceDetached delta 時，actor Tick 必須重試目前路徑"
    );
    assert_eq!(h.core.state(), SessionState::Attaching);
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(1));
}

fn waiting_retry() -> CoreHarness {
    let mut h = io_error_then_not_found();
    let effects = h.advance(Duration::from_secs(1));
    assert!(effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::NotFound),
    });
    assert_eq!(h.core.state(), SessionState::Detached);
    assert_eq!(h.public()["last_error"], PyValue::from(NOT_FOUND));
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(1));
    h
}

#[test]
fn i300_not_found_backoff_exhausts_after_ten_attempts() {
    let mut h = io_error_then_not_found();
    let delays = [1, 2, 4, 8, 15, 15, 15, 15, 15, 15];
    for (index, delay) in delays.into_iter().enumerate() {
        let attempt = index + 1;
        if delay > 1 {
            let before_due = h.advance(Duration::from_secs(delay - 1));
            assert!(
                !before_due.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
                "第 {attempt} 次重試不得早於既有退避 {delay} 秒"
            );
        }
        let effects = h.advance(Duration::from_secs(1));
        assert!(
            effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == REAL_PATH)),
            "第 {attempt} 次重試應在退避到期後開啟同一路徑"
        );
        assert_eq!(h.public()["reprobe_attempts"], PyValue::from(attempt as i64));
        h.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(OpenFailure::NotFound),
        });
        assert_eq!(h.core.state(), SessionState::Detached);
    }
    assert_eq!(h.public()["last_error"], PyValue::from(NOT_FOUND));
    assert_eq!(h.public()["reprobe_exhausted"], PyValue::Bool(true));
    assert_eq!(h.public()["next_reprobe_at"], PyValue::Null);
    let after_exhaustion = h.advance(Duration::from_secs(60));
    assert!(!after_exhaustion.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(10));
}

#[test]
fn i300_retry_success_uses_login_and_ready_resets_progress() {
    let mut h = io_error_then_not_found();
    let effects = h.advance(Duration::from_secs(1));
    assert!(effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(1));

    let effects = h.bridge_ok();
    assert!(effects.iter().any(|effect| matches!(effect, Effect::StartLogin { .. })));
    let epoch = h.epoch();
    let fsm_gen = h.core.generations().fsm_gen;
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: sw_core::login_fsm::LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(h.core.state(), SessionState::Ready);
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(0));
    assert_eq!(h.public()["next_reprobe_at"], PyValue::Null);
    assert_eq!(h.public()["reprobe_exhausted"], PyValue::Bool(false));
}

#[test]
fn i300_non_not_found_failure_stops_retry() {
    let mut h = io_error_then_not_found();
    let effects = h.advance(Duration::from_secs(1));
    assert!(effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Other(PalError::io(13, "permission denied"))),
    });
    assert_eq!(h.core.state(), SessionState::Detached);
    assert_eq!(
        h.public()["last_error"],
        PyValue::from("ATTACH_FAILED:PermissionError")
    );
    let later = h.advance(Duration::from_secs(60));
    assert!(!later.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(1));
}

#[test]
fn i300_manual_attach_and_recover_replace_waiting_retry() {
    let mut attached = waiting_retry();
    let (_reply, effects) = attached.rpc_deferred(SessionRequest::SessionAttach);
    assert!(effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(attached.public()["reprobe_attempts"], PyValue::from(0));
    assert_eq!(attached.public()["next_reprobe_at"], PyValue::Null);
    assert_eq!(attached.public()["reprobe_exhausted"], PyValue::Bool(false));

    let mut recovered = waiting_retry();
    let (_reply, _) = recovered.rpc_deferred(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert_eq!(recovered.public()["reprobe_attempts"], PyValue::from(0));
    assert_eq!(recovered.public()["next_reprobe_at"], PyValue::Null);
    assert_eq!(recovered.public()["reprobe_exhausted"], PyValue::Bool(false));

    let mut device_attached = waiting_retry();
    let (_reply, effects) = device_attached.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    assert!(effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(device_attached.public()["reprobe_attempts"], PyValue::from(0));
    assert_eq!(device_attached.public()["next_reprobe_at"], PyValue::Null);
}

#[test]
fn i300_release_and_shutdown_cancel_retry_and_late_open() {
    let mut released = waiting_retry();
    let (reply, effects) = released.rpc_full(SessionRequest::Release {
        source: "test".into(),
        reason: PyValue::Null,
    });
    assert_eq!(reply.expect("release 回覆")["ok"], PyValue::Bool(true));
    assert!(!effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(released.core.state(), SessionState::Released);
    assert_eq!(released.public()["reprobe_attempts"], PyValue::from(1));
    assert_eq!(released.public()["next_reprobe_at"], PyValue::Null);
    assert!(!released.advance(Duration::from_secs(60)).iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));

    let mut shutdown = io_error_then_not_found();
    let effects = shutdown.advance(Duration::from_secs(1));
    assert!(effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    let (reply_tx, _reply_rx) = crossbeam_channel::bounded(1);
    shutdown.feed(ControlEvent::Shutdown { reply: reply_tx });
    let late = shutdown.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::NotFound),
    });
    assert!(!late.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert!(!shutdown.advance(Duration::from_secs(60)).iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
}

#[test]
fn i300_hotplug_rebind_clear_and_bind_invalidate_old_retry() {
    let mut hotplug = waiting_retry();
    hotplug.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: sw_core::mailbox::DetachReason::Removed,
    });
    assert_eq!(hotplug.public()["reprobe_attempts"], PyValue::from(1));
    assert_eq!(hotplug.public()["next_reprobe_at"], PyValue::Null);
    let absent = hotplug.advance(Duration::from_secs(60));
    assert!(!absent.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    let returned = hotplug.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: "/fake/tty-returned".into(),
    });
    assert!(returned.iter().any(|effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == "/fake/tty-returned")));

    let mut cleared = waiting_retry();
    cleared.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: sw_core::mailbox::DetachReason::Removed,
    });
    let (_, clear_effects) = cleared.rpc_full(SessionRequest::Clear);
    assert!(!clear_effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(cleared.public()["last_error"], PyValue::from("CLEARED"));
    assert!(!cleared.advance(Duration::from_secs(60)).iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));

    let mut bound = waiting_retry();
    let (reply, effects) = bound.rpc_full(SessionRequest::Bind {
        by_id: "/s/by-id/usb-B".into(),
    });
    assert_eq!(reply.expect("bind 回覆")["ok"], PyValue::Bool(true));
    assert!(!effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(bound.public()["next_reprobe_at"], PyValue::Null);
    assert!(!bound.advance(Duration::from_secs(60)).iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    let old_device = bound.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert!(!old_device.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    let new_device = bound.feed(ControlEvent::DeviceAttached {
        by_id: "/s/by-id/usb-B".into(),
        real_path: "/fake/tty-B".into(),
    });
    assert!(new_device.iter().any(|effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == "/fake/tty-B")));
}

#[test]
fn i300_close_barriers_and_frozen_admission_prevent_open() {
    let mut close_blocked = waiting_retry();
    close_blocked.unconfirmed.insert(DEVICE_BY_ID);
    let effects = close_blocked.advance(Duration::from_secs(2));
    assert!(!effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(close_blocked.public()["reprobe_attempts"], PyValue::from(1));
    assert_eq!(close_blocked.public()["last_error"], PyValue::from(NOT_FOUND));

    let mut custody = waiting_retry();
    let (reply, _) = custody.rpc_full(SessionRequest::BeginExternalAttach {
        token: 300,
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert_eq!(reply.expect("custody attach 接受")["ok"], PyValue::Bool(true));
    let effects = custody.advance(Duration::from_secs(2));
    assert!(!effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(custody.public()["reprobe_attempts"], PyValue::from(1));
    assert_eq!(custody.public()["last_error"], PyValue::from(NOT_FOUND));

    let mut frozen = waiting_retry();
    let _ = frozen
        .fence
        .freeze_for_handoff(Instant::now() + Duration::from_secs(1));
    let effects = frozen.advance(Duration::from_secs(2));
    assert!(!effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(frozen.public()["reprobe_attempts"], PyValue::from(1));
    assert_eq!(frozen.public()["last_error"], PyValue::from(NOT_FOUND));
}
