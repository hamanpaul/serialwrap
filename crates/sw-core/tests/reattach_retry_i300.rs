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
use sw_pal::traits::{HolderReport, HolderScanStatus, PalError, PalErrorKind};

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

fn passthrough_io_error_then_not_found() -> CoreHarness {
    let mut h = CoreHarness::new(PASSTHROUGH_PROFILE);
    h.to_attached(None);
    h.advance(Duration::from_secs(31));
    assert_eq!(h.core.state(), SessionState::Ready, "passthrough 靜默後應為 READY");

    h.fake_device.remove();
    h.feed(ControlEvent::UartIoError {
        epoch: h.epoch(),
        reason: "SERIAL_READ:5".into(),
    });
    let (epoch, stop) = h.pending_stop();
    let effects = h.receipt(epoch, stop).feed();
    assert!(effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::NotFound),
    });
    assert_eq!(h.core.state(), SessionState::Detached);
    assert_eq!(h.public()["last_error"], PyValue::from(NOT_FOUND));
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

fn exhausted_retry() -> CoreHarness {
    let mut h = io_error_then_not_found();
    let delays = [1, 2, 4, 8, 15, 15, 15, 15, 15, 15];
    for delay in delays {
        if delay > 1 {
            h.advance(Duration::from_secs(delay - 1));
        }
        let effects = h.advance(Duration::from_secs(1));
        assert!(effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
        h.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(OpenFailure::NotFound),
        });
    }
    assert_eq!(h.public()["reprobe_exhausted"], PyValue::Bool(true));
    h
}

fn retry_open_inflight() -> CoreHarness {
    let mut h = waiting_retry();
    let effects = h.advance(Duration::from_secs(2));
    assert_eq!(
        effects
            .iter()
            .filter(|effect| matches!(effect, Effect::OpenBridge { .. }))
            .count(),
        1,
        "到期時只應有一個重試開埠"
    );
    assert_eq!(h.core.state(), SessionState::Attaching);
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
    let while_login_is_inflight = h.advance(Duration::from_secs(1));
    assert!(
        !while_login_is_inflight
            .iter()
            .any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "重試開埠後的 login 在途期間不得再開第二個 handle"
    );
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
fn i300_passthrough_quiet_ready_resets_budget_for_next_disconnect() {
    let mut h = passthrough_io_error_then_not_found();
    let delays = [1, 2, 4, 8, 15, 15, 15, 15, 15, 15];
    let mut recovered_device = None;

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

        if attempt < 10 {
            h.feed(ControlEvent::BridgeOpened {
                epoch_hint: 0,
                result: Err(OpenFailure::NotFound),
            });
            assert_eq!(h.core.state(), SessionState::Detached);
        } else {
            recovered_device = Some(h.add_serial_device(REAL_PATH));
            let effects = h.bridge_ok();
            assert!(!effects.iter().any(|effect| matches!(effect, Effect::StartLogin { .. })));
            assert_eq!(h.core.state(), SessionState::Attached);
        }
    }

    h.advance(Duration::from_secs(31));
    assert_eq!(h.core.state(), SessionState::Ready, "第十次開埠成功後 passthrough 靜默升 READY");

    recovered_device.expect("第十次自動重試須成功開埠").remove();
    h.feed(ControlEvent::UartIoError {
        epoch: h.epoch(),
        reason: "SERIAL_READ:5".into(),
    });
    let (epoch, stop) = h.pending_stop();
    let effects = h.receipt(epoch, stop).feed();
    assert!(effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::NotFound),
    });
    assert_eq!(h.core.state(), SessionState::Detached);
    assert_eq!(h.public()["last_error"], PyValue::from(NOT_FOUND));
    h.add_serial_device(REAL_PATH);

    let effects = h.advance(Duration::from_secs(60));
    assert!(
        effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == REAL_PATH)),
        "passthrough READY 後再次讀取錯誤與 FileNotFoundError，裝置仍在 manager 快照中，應重新自動重試；session={:?}",
        h.public()
    );
    assert_eq!(h.core.state(), SessionState::Attaching);
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(1));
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

fn assert_non_not_found_retry_stops(error: OpenFailure, expected_error: &str) {
    let mut h = io_error_then_not_found();
    let effects = h.advance(Duration::from_secs(1));
    assert!(effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(error),
    });
    assert_eq!(h.core.state(), SessionState::Detached);
    assert_eq!(h.public()["last_error"], PyValue::from(expected_error));
    let later = h.advance(Duration::from_secs(60));
    assert!(!later.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(1));
}

#[test]
fn i300_held_open_error_stops_retry() {
    assert_non_not_found_retry_stops(
        OpenFailure::Held(HolderReport {
            pids: vec![4242],
            holder_unknown: false,
            status: HolderScanStatus::Ok,
        }),
        "ATTACH_FAILED:DeviceHeldError",
    );
}

#[test]
fn i300_other_open_error_stops_retry() {
    assert_non_not_found_retry_stops(
        OpenFailure::Other(PalError::plain(PalErrorKind::Io, "I/O error")),
        "ATTACH_FAILED:OSError",
    );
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

    let mut exhausted_attach = exhausted_retry();
    let (_reply, effects) = exhausted_attach.rpc_deferred(SessionRequest::SessionAttach);
    assert_eq!(
        effects
            .iter()
            .filter(|effect| matches!(effect, Effect::OpenBridge { .. }))
            .count(),
        1,
        "耗盡後有效的 session.attach 應立即接手一次"
    );
    assert_eq!(exhausted_attach.public()["reprobe_attempts"], PyValue::from(0));
    assert_eq!(exhausted_attach.public()["reprobe_exhausted"], PyValue::Bool(false));

    let mut exhausted_recover = exhausted_retry();
    let (_reply, effects) = exhausted_recover.rpc_deferred(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert_eq!(
        effects
            .iter()
            .filter(|effect| matches!(effect, Effect::OpenBridge { .. }))
            .count(),
        1,
        "耗盡後有效的 recover 應立即接手一次"
    );
    assert_eq!(exhausted_recover.public()["reprobe_attempts"], PyValue::from(0));
    assert_eq!(exhausted_recover.public()["reprobe_exhausted"], PyValue::Bool(false));

    let mut attach_inflight = retry_open_inflight();
    let (_reply, first) = attach_inflight.rpc_deferred(SessionRequest::SessionAttach);
    assert!(
        !first.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "自動重試開埠在途時，session.attach 必須沿用既有作業"
    );
    let (_reply, second) = attach_inflight.rpc_deferred(SessionRequest::SessionAttach);
    assert!(
        !second.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "重複 session.attach 不得建立第二個 handle"
    );
    assert_eq!(attach_inflight.public()["reprobe_attempts"], PyValue::from(0));

    let mut recover_inflight = retry_open_inflight();
    let (_reply, effects) = recover_inflight.rpc_deferred(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert!(
        !effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "自動重試開埠在途時，recover 必須沿用既有作業"
    );
    assert_eq!(recover_inflight.public()["reprobe_attempts"], PyValue::from(0));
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

    let mut release_inflight = retry_open_inflight();
    let (release_reply, release_effects) = release_inflight.rpc_deferred(SessionRequest::Release {
        source: "test".into(),
        reason: PyValue::Null,
    });
    assert!(!release_effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert!(release_reply.try_recv().is_err(), "開埠尚未收斂前 release 不得提前回覆");
    let opened = release_inflight.opened_bridge(REAL_PATH);
    let opened_epoch = opened.epoch;
    let late = release_inflight.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(
        late.iter().any(|effect| matches!(effect, Effect::BeginDrain { epoch, .. } if *epoch == opened_epoch)),
        "release 中遲到成功的 handle 必須進入 drain"
    );
    assert!(!late.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    let (epoch, stop) = release_inflight.pending_stop();
    release_inflight.receipt(epoch, stop).handle_closed(true).feed();
    let release_result = release_reply.try_recv().expect("遲到 handle 關閉後 release 回覆").unwrap();
    assert_eq!(release_result["ok"], PyValue::Bool(true));
    assert_eq!(release_inflight.public()["state"], PyValue::from("RELEASED"));
    assert!(!release_inflight.advance(Duration::from_secs(60)).iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));

    let mut shutdown_inflight = retry_open_inflight();
    let (shutdown_reply_tx, shutdown_reply_rx) = crossbeam_channel::bounded(1);
    shutdown_inflight.feed(ControlEvent::Shutdown {
        reply: shutdown_reply_tx,
    });
    let opened = shutdown_inflight.opened_bridge(REAL_PATH);
    let opened_epoch = opened.epoch;
    let late = shutdown_inflight.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(
        late.iter().any(|effect| matches!(effect, Effect::BeginDrain { epoch, .. } if *epoch == opened_epoch)),
        "shutdown 中遲到成功的 handle 必須進入 drain"
    );
    assert!(!late.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    let (epoch, stop) = shutdown_inflight.pending_stop();
    shutdown_inflight.receipt(epoch, stop).handle_closed(true).feed();
    assert!(shutdown_reply_rx.try_recv().is_ok(), "遲到 handle 關閉後 shutdown 完成");
    assert!(!shutdown_inflight.advance(Duration::from_secs(60)).iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
}

#[test]
fn i300_shutdown_during_backoff_prevents_retry() {
    let mut h = waiting_retry();
    let attempts_before_shutdown = h.fake_device.open_attempts();
    let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
    h.feed(ControlEvent::Shutdown { reply: reply_tx });
    assert!(reply_rx.try_recv().is_ok(), "等待退避中的 shutdown 應完成，不必等開埠");

    let after_shutdown = h.advance(Duration::from_secs(60));
    assert!(!after_shutdown
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(h.fake_device.open_attempts(), attempts_before_shutdown);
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

    let mut removed_inflight = retry_open_inflight();
    removed_inflight.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: sw_core::mailbox::DetachReason::Removed,
    });
    let opened = removed_inflight.opened_bridge(REAL_PATH);
    let late = removed_inflight.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(!late.iter().any(|effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == REAL_PATH)));
    let (epoch, stop) = removed_inflight.pending_stop();
    removed_inflight.receipt(epoch, stop).handle_closed(true).feed();
    let later = removed_inflight.advance(Duration::from_secs(60));
    assert!(!later.iter().any(|effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == REAL_PATH)));

    let mut bind_inflight = retry_open_inflight();
    let (reply, bind_effects) = bind_inflight.rpc_deferred(SessionRequest::Bind {
        by_id: "/s/by-id/usb-C".into(),
    });
    assert!(!bind_effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    let opened = bind_inflight.opened_bridge(REAL_PATH);
    let late = bind_inflight.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(!late.iter().any(|effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == REAL_PATH)));
    assert!(late.iter().any(|effect| matches!(effect, Effect::BeginDrain { .. })));
    let (epoch, stop) = bind_inflight.pending_stop();
    bind_inflight.receipt(epoch, stop).handle_closed(true).feed();
    for commit in bind_inflight.pending_state_commit_ids() {
        bind_inflight.complete_state_commit(commit);
    }
    let bind_result = reply.try_recv().expect("bind 提交後回覆").expect("bind 成功");
    assert_eq!(bind_result["ok"], PyValue::Bool(true));
    assert_eq!(bind_inflight.public()["device_by_id"], PyValue::from("/s/by-id/usb-C"));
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

    let mut retired = waiting_retry();
    let stale_open = retired.opened_bridge(REAL_PATH);
    let stale_epoch = stale_open.epoch;
    let effects = retired.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(stale_open),
    });
    assert!(
        effects.iter().any(|effect| matches!(effect, Effect::BeginDrain { epoch, .. } if *epoch == stale_epoch)),
        "舊世代遲到成功須登記並關閉 retired handle"
    );
    let retired_list = retired.rpc(SessionRequest::RetiredDrainsForTest).unwrap();
    assert!(matches!(retired_list.get("epochs"), Some(PyValue::List(epochs)) if !epochs.is_empty()));
    let blocked = retired.advance(Duration::from_secs(2));
    assert!(!blocked.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(retired.public()["reprobe_attempts"], PyValue::from(1));
    let (epoch, stop) = retired.pending_stop();
    let mut after_receipt = retired.receipt(epoch, stop).handle_closed(true).feed();
    after_receipt.extend(retired.advance(Duration::from_secs(1)));
    assert!(after_receipt.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));

}

fn bind_during_retry_open_with_old_device_events(
    fail_commit: bool,
) -> (
    CoreHarness,
    crossbeam_channel::Receiver<Result<sw_proto::pyjson::PyDict, sw_proto::pycompat::PyErr>>,
) {
    const NEW_BINDING: &str = "/s/by-id/usb-B";
    let mut h = retry_open_inflight();
    h.defer_state_commits();
    if fail_commit {
        h.state_store
            .fail_next_commit(PalError::io(28, "No space left on device"));
    }
    let (ack_tx, _ack_rx) = crossbeam_channel::bounded(1);
    let (reply, effects) = h.rpc_deferred(SessionRequest::BindWithAck {
        by_id: NEW_BINDING.into(),
        ack: ack_tx,
        opening_token: None,
    });
    assert!(!effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert!(reply.try_recv().is_err(), "開埠仍在途時 bind 不得提前回覆");

    h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: sw_core::mailbox::DetachReason::Removed,
    });
    h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: sw_core::mailbox::DetachReason::Rebound,
    });
    let opened = h.opened_bridge(REAL_PATH);
    let late = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(late.iter().any(|effect| matches!(effect, Effect::BeginDrain { .. })));
    assert!(!late.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));

    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).handle_closed(true).feed();
    (h, reply)
}

#[test]
fn i300_bind_during_retry_open_commits_after_removed_rebound_and_close() {
    const NEW_BINDING: &str = "/s/by-id/usb-B";
    let (mut h, reply) = bind_during_retry_open_with_old_device_events(false);

    let commit_ids = h.pending_state_commit_ids();
    assert_eq!(commit_ids.len(), 1, "舊 handle 關閉後必須提交新的 bind B");
    assert!(reply.try_recv().is_err(), "state commit 完成前不得回 bind 成功");
    for commit_id in commit_ids {
        h.complete_state_commit(commit_id);
    }

    let result = reply.try_recv().expect("bind commit 後回覆").expect("bind 成功");
    assert_eq!(result["ok"], PyValue::Bool(true));
    assert_eq!(h.public()["device_by_id"], PyValue::from(NEW_BINDING));
    assert!(h.state_store.bindings().values().any(|by_id| by_id == NEW_BINDING));

    let stale_old_device = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert!(!stale_old_device
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == REAL_PATH)));
    let later = h.advance(Duration::from_secs(60));
    assert!(!later
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == REAL_PATH)));
}

#[test]
fn i300_bind_commit_failure_does_not_reply_success_after_removed_rebound() {
    const NEW_BINDING: &str = "/s/by-id/usb-B";
    let (mut h, reply) = bind_during_retry_open_with_old_device_events(true);
    let commit_ids = h.pending_state_commit_ids();
    assert_eq!(commit_ids.len(), 1, "舊 handle 關閉後必須嘗試提交 bind B");
    for commit_id in commit_ids {
        h.complete_state_commit(commit_id);
    }

    assert!(reply.try_recv().expect("state commit 失敗後必須回覆").is_err());
    assert_eq!(h.public()["device_by_id"], PyValue::from(NEW_BINDING));
    assert!(!h.state_store.bindings().values().any(|by_id| by_id == NEW_BINDING));
    let later = h.advance(Duration::from_secs(60));
    assert!(!later
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == REAL_PATH)));
}

#[test]
fn i300_manual_device_attach_then_bind_waits_for_retry_open_terminal() {
    const NEW_BINDING: &str = "/s/by-id/usb-after-manual-attach";
    let mut h = retry_open_inflight();

    let (attach_reply, attach_effects) =
        h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    assert!(
        !attach_effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "重試開埠已在途時 device.attach 應沿用該作業"
    );
    let attach_result = attach_reply
        .try_recv()
        .expect("device.attach 應立即回覆")
        .expect("device.attach 成功");
    assert_eq!(attach_result["ok"], PyValue::Bool(true));
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(0));

    h.defer_state_commits();
    let (ack_tx, _ack_rx) = crossbeam_channel::bounded(1);
    let (bind_reply, bind_effects) = h.rpc_deferred(SessionRequest::BindWithAck {
        by_id: NEW_BINDING.into(),
        ack: ack_tx,
        opening_token: None,
    });
    assert!(
        !bind_effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "bind 不得再開第二個 handle"
    );
    assert!(
        bind_reply.try_recv().is_err(),
        "在途重試開埠必須進入取消及等待路徑，不得立即回 SESSION_RECOVERING"
    );

    let opened = h.opened_bridge(REAL_PATH);
    let opened_epoch = opened.epoch;
    let late = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(
        late.iter().any(|effect| matches!(effect, Effect::BeginDrain { epoch, .. } if *epoch == opened_epoch)),
        "bind 等待中的遲到 handle 必須關閉"
    );
    assert!(!late.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));

    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).handle_closed(true).feed();
    let commits = h.pending_state_commit_ids();
    assert_eq!(commits.len(), 1, "舊 handle 關閉後提交新綁定");
    for commit in commits {
        h.complete_state_commit(commit);
    }

    let bind_result = bind_reply
        .try_recv()
        .expect("新綁定提交後回覆")
        .expect("bind 成功");
    assert_eq!(bind_result["ok"], PyValue::Bool(true));
    assert_eq!(h.public()["device_by_id"], PyValue::from(NEW_BINDING));
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert!(h
        .state_store
        .bindings()
        .values()
        .any(|by_id| by_id == NEW_BINDING));

    let stale_old_device = h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    assert!(!stale_old_device
        .iter()
        .any(|effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == REAL_PATH)));

    const NEW_REAL_PATH: &str = "/fake/tty-after-manual-attach";
    let new_device = h.feed(ControlEvent::DeviceAttached {
        by_id: NEW_BINDING.into(),
        real_path: NEW_REAL_PATH.into(),
    });
    assert!(new_device.iter().any(
        |effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == NEW_REAL_PATH)
    ));
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));

    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::NotFound),
    });
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(h.public()["device_by_id"], PyValue::from(NEW_BINDING));
    assert_eq!(h.public()["last_error"], PyValue::from(NOT_FOUND));
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(0));

    let retried_new_binding = h.advance(Duration::from_secs(1));
    assert!(retried_new_binding.iter().any(
        |effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == NEW_REAL_PATH)
    ));
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    assert_eq!(h.public()["device_by_id"], PyValue::from(NEW_BINDING));
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(1));
}

#[test]
fn i300_manual_device_attach_close_blocked_restores_reset_budget_and_retries() {
    let mut h = retry_open_inflight();

    let (attach_reply, attach_effects) =
        h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    assert!(
        !attach_effects.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })),
        "重試開埠已在途時 device.attach 應沿用該作業"
    );
    let attach_result = attach_reply
        .try_recv()
        .expect("device.attach 應立即回覆")
        .expect("device.attach 成功");
    assert_eq!(attach_result["ok"], PyValue::Bool(true));
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    assert_eq!(h.public()["device_by_id"], PyValue::from(DEVICE_BY_ID));
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(0));
    assert_eq!(h.public()["next_reprobe_at"], PyValue::Null);
    assert_eq!(h.public()["reprobe_exhausted"], PyValue::Bool(false));

    let blocked = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::CloseBlocked),
    });
    assert!(!blocked.iter().any(|effect| matches!(effect, Effect::OpenBridge { .. })));
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(h.public()["device_by_id"], PyValue::from(DEVICE_BY_ID));
    assert_eq!(h.public()["last_error"], PyValue::from(NOT_FOUND));
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(0));
    assert_eq!(h.public()["next_reprobe_at"], PyValue::Null);
    assert_eq!(h.public()["reprobe_exhausted"], PyValue::Bool(false));

    let retried = h.advance(Duration::from_secs(1));
    assert!(
        retried.iter().any(|effect| matches!(effect, Effect::OpenBridge { dev, .. } if dev.0 == REAL_PATH)),
        "屏障拒絕後應以重置後預算再次自動開埠"
    );
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    assert_eq!(h.public()["device_by_id"], PyValue::from(DEVICE_BY_ID));
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(1));
}
