//! i267（BC-21）：終態 last_error 下的被動 transport health 紅／綠測試。
#![cfg(feature = "test-fakes")]

mod support;

use std::time::Duration;

use support::{CoreHarness, CRED_PROFILE, PASSTHROUGH_PROFILE, SHELL_PROFILE};
use sw_core::session_core::SessionRequest;
use sw_core::transport_stall::*;
use sw_core::tx_writer::TxClass;
use sw_pal::fakes::serial::FakeWriteStep;
use sw_pal::traits::Clock;
use sw_pal::traits::{PalError, PalErrorKind, TxOutcome};
use sw_proto::pyjson::{PyDict, PyValue};

fn dict<'a>(value: &'a PyValue, where_: &str) -> &'a PyDict {
    let PyValue::Dict(value) = value else {
        panic!("{where_}：預期 dict，實際 {value:?}")
    };
    value
}

#[test]
fn raw_rx_before_actor_dispatch_still_drives_rx_quiet() {
    let mut h = CoreHarness::new(CRED_PROFILE);
    h.to_attached(Some("CREDENTIALS_UNRESOLVED"));
    let epoch = h.epoch();

    h.rx.append(b"device-still-alive\n", h.clock.mono_ns(), epoch, 1);
    h.advance(Duration::from_secs(60));

    let public = h.public();
    assert_eq!(public["last_error"], PyValue::from("CREDENTIALS_UNRESOLVED"));
    assert_eq!(public["state"], PyValue::from("ATTACHED"));
    let health = public
        .get("transport_health")
        .expect("reader 已收非空 RX 且靜默滿 60 秒時須輸出診斷");
    let health = dict(health, "transport_health");
    assert_eq!(health["status"], PyValue::from("rx_quiet"));
    assert_eq!(health["tx_wait_s"], PyValue::Null);
    assert_eq!(
        health["evidence"],
        PyValue::from(vec![PyValue::from("rx_silence")])
    );
    assert_eq!(health["corroboration"], PyValue::from("not_collected"));
}

fn health(public: &PyDict) -> &PyDict {
    dict(
        public
            .get("transport_health")
            .expect("預期 transport_health"),
        "transport_health",
    )
}

fn attached_with_raw_rx(error: &str) -> CoreHarness {
    let mut h = CoreHarness::new(CRED_PROFILE);
    h.to_attached(Some(error));
    h.core.set_last_error_for_test(Some(error), None);
    h.rx.append(
        b"last periodic output\n",
        h.clock.mono_ns(),
        h.epoch(),
        1,
    );
    h
}

fn confirmed_human_tx(h: &CoreHarness, op: u64, payload: &[u8]) {
    let report = h.worker_tx_report(op, TxClass::HumanRaw, false, payload);
    assert!(
        matches!(report.result.outcome, TxOutcome::Completed(n) if n == payload.len()),
        "{report:?}"
    );
}

#[test]
fn passive_threshold_boundaries() {
    let rx = 20_000_000_000;
    let at_60 = PassiveTransportInput {
        last_rx_mono: Some(rx),
        first_unanswered_tx_mono: None,
        now: rx + PASSIVE_RX_QUIET_NS,
    };
    let quiet = classify_passive_transport(at_60).expect("等於 60 秒應標 rx_quiet");
    assert_eq!(quiet.status, PassiveTransportStatus::RxQuiet);
    assert_eq!(quiet.tx_wait_s, None);
    assert!(
        classify_passive_transport(PassiveTransportInput {
            now: at_60.now - 1,
            ..at_60
        })
        .is_none(),
        "60 秒前不得標記"
    );

    let at_tx_10 = PassiveTransportInput {
        last_rx_mono: Some(rx),
        first_unanswered_tx_mono: Some(at_60.now - PASSIVE_TX_WAIT_NS),
        now: at_60.now,
    };
    let stall = classify_passive_transport(at_tx_10).expect("60/10 秒等號應疑似");
    assert_eq!(stall.status, PassiveTransportStatus::StallSuspected);
    assert_eq!(stall.tx_wait_s, Some(10.0));
    let not_yet = classify_passive_transport(PassiveTransportInput {
        first_unanswered_tx_mono: Some(at_tx_10.now - PASSIVE_TX_WAIT_NS + 1),
        ..at_tx_10
    })
    .expect("RX 已達 60 秒，TX 還未滿 10 秒仍為 rx_quiet");
    assert_eq!(not_yet.status, PassiveTransportStatus::RxQuiet);
    assert_eq!(not_yet.tx_wait_s, None);
}

#[test]
fn never_rx_and_new_epoch_do_not_inherit_stall() {
    let mut h = CoreHarness::new(CRED_PROFILE);
    h.to_attached(Some("CREDENTIALS_UNRESOLVED"));
    let before = (h.fake_device.tx_len(), h.fake_device.write_calls());
    h.advance(Duration::from_secs(180));
    assert!(
        h.public().get("transport_health").is_none(),
        "從未收過非空 RX 不得只因時間判定"
    );
    assert_eq!(
        (h.fake_device.tx_len(), h.fake_device.write_calls()),
        before,
        "被動等待不得額外 TX"
    );

    let epoch = h.epoch();
    h.rx.start_transport_epoch(epoch + 1);
    h.rx.append(
        b"late old-epoch RX",
        h.clock.mono_ns(),
        epoch,
        1,
    );
    h.advance(Duration::from_secs(180));
    let snapshot = h
        .rx
        .passive_transport_snapshot(epoch + 1, h.clock.mono_ns())
        .expect("新 epoch 已初始化");
    assert_eq!(snapshot.last_rx_mono, None, "舊 epoch 的晚到 RX 不可承接");
    assert!(h.public().get("transport_health").is_none());
}

#[test]
fn confirmed_tx_witness_uses_first_unanswered_write() {
    let mut h = attached_with_raw_rx("CREDENTIALS_UNRESOLVED");
    confirmed_human_tx(&h, 101, b"x");
    let first = h
        .rx
        .passive_transport_snapshot(h.epoch(), h.clock.mono_ns())
        .unwrap()
        .first_unanswered_tx_mono
        .expect("確認 TX 應建立 witness");

    h.advance(Duration::from_secs(5));
    confirmed_human_tx(&h, 102, b"y");
    let snapshot = h
        .rx
        .passive_transport_snapshot(h.epoch(), h.clock.mono_ns())
        .unwrap();
    assert_eq!(
        snapshot.first_unanswered_tx_mono,
        Some(first),
        "持續 TX 不得延後第一筆未獲 RX 的完成觀測"
    );

    h.advance(Duration::from_secs(5));
    assert!(
        h.public().get("transport_health").is_none(),
        "TX 等待 10 秒、RX 僅 10 秒時仍未達 RX 靜默門檻"
    );
    h.advance(Duration::from_secs(50));
    assert_eq!(health(&h.public())["status"], PyValue::from("stall_suspected"));
}

#[test]
fn human_agent_and_interactive_tx_share_passive_observation() {
    for (op, class) in [
        (110, TxClass::HumanRaw),
        (111, TxClass::Command),
        (112, TxClass::LeaseOwner),
    ] {
        let h = attached_with_raw_rx("CREDENTIALS_UNRESOLVED");
        let report = h.worker_tx_report(op, class, false, b"x");
        assert!(
            matches!(report.result.outcome, TxOutcome::Completed(1)),
            "{class:?}：{report:?}"
        );
        assert!(
            h.rx
                .passive_transport_snapshot(h.epoch(), h.clock.mono_ns())
                .unwrap()
                .first_unanswered_tx_mono
                .is_some(),
            "{class:?} 應共用同一 writer 觀測"
        );
    }
}

#[test]
fn tx_outcome_eligibility_and_rx_during_write() {
    for kind in ["rejected", "unknown", "completed_zero"] {
        let h = attached_with_raw_rx("CREDENTIALS_UNRESOLVED");
        match kind {
            "rejected" => h.fence.with(|state| state.frozen = true),
            "unknown" => h.fake_device.script_write(vec![FakeWriteStep::Unknown {
                confirmed: 1,
                error: PalError::plain(PalErrorKind::Io, "unknown"),
            }]),
            "completed_zero" => h
                .fake_device
                .script_write(vec![FakeWriteStep::Accept(0)]),
            _ => unreachable!(),
        }
        let report = h.worker_tx_report(201, TxClass::HumanRaw, false, b"x");
        match kind {
            "rejected" => assert!(report.reject.is_some()),
            "unknown" => assert!(matches!(report.result.outcome, TxOutcome::Unknown { .. })),
            "completed_zero" => {
                assert!(matches!(report.result.outcome, TxOutcome::Completed(0)))
            }
            _ => unreachable!(),
        }
        assert_eq!(
            h.rx
                .passive_transport_snapshot(h.epoch(), h.clock.mono_ns())
                .unwrap()
                .first_unanswered_tx_mono,
            None,
            "{kind} 不得建立 confirmed TX witness"
        );
    }

    let h = attached_with_raw_rx("CREDENTIALS_UNRESOLVED");
    h.fake_device
        .script_write(vec![FakeWriteStep::AcceptThenWouldBlock(1)]);
    let (handle, report) = h.worker_tx_start(203, TxClass::HumanRaw, false, b"xy");
    assert!(h.fake_device.wait_paused(Duration::from_secs(2)));
    h.fence.with(|state| state.frozen = true);
    h.fake_device.release_pause();
    let report = handle.wait_report(&report).expect("partial writer report");
    assert!(
        matches!(report.result.outcome, TxOutcome::Completed(1)),
        "{report:?}"
    );
    assert!(report.reject.is_some(), "中途 admission 拒絕須保留 reject");
    assert_eq!(
        h.rx
            .passive_transport_snapshot(h.epoch(), h.clock.mono_ns())
            .unwrap()
            .first_unanswered_tx_mono,
        None,
        "已寫 1 byte 後遇 Fence rejected 不得建立 confirmed TX witness"
    );

    let h = attached_with_raw_rx("CREDENTIALS_UNRESOLVED");
    let rx = h.rx.clone();
    let clock = h.clock.clone();
    let epoch = h.epoch();
    h.fake_device.on_os_submit(Box::new(move || {
        rx.append(b"reply during TX", clock.mono_ns(), epoch, 2);
    }));
    let report = h.worker_tx_report(202, TxClass::HumanRaw, false, b"q");
    assert!(matches!(report.result.outcome, TxOutcome::Completed(1)));
    assert_eq!(
        h.rx
            .passive_transport_snapshot(epoch, h.clock.mono_ns())
            .unwrap()
            .first_unanswered_tx_mono,
        None,
        "TX 寫入期間已有 RX，不得建立 witness"
    );
}

#[test]
fn terminal_errors_do_not_mask_passive_health() {
    for (error, classification) in [
        ("CREDENTIALS_UNRESOLVED", "ATTACHED_NOT_READY"),
        ("LOGIN_REQUIRED", "LOGIN_REQUIRED"),
        ("PASS_ENV_MISSING", "ATTACHED_NOT_READY"),
    ] {
        let mut h = attached_with_raw_rx(error);
        h.advance(Duration::from_secs(60));
        let public = h.public();
        assert_eq!(public["last_error"], PyValue::from(error));
        assert_eq!(public["last_error_detail"], PyValue::Null);
        assert_eq!(public["state"], PyValue::from("ATTACHED"));
        assert_eq!(health(&public)["status"], PyValue::from("rx_quiet"));

        let result = h
            .rpc(SessionRequest::SelfTest {
                timeout_s: 2.0,
                strict_human_lock: false,
            })
            .expect("self-test 應回覆");
        assert_eq!(result["classification"], PyValue::from(classification));
        assert_eq!(result.get("probe_ok"), None);
        assert_eq!(
            dict(&result["session"], "self-test session")["last_error"],
            PyValue::from(error)
        );
    }
}

#[test]
fn rx_resumption_clears_health_and_preserves_terminal() {
    let mut h = attached_with_raw_rx("CREDENTIALS_UNRESOLVED");
    confirmed_human_tx(&h, 301, b"x");
    h.advance(Duration::from_secs(60));
    assert_eq!(
        health(&h.public())["status"],
        PyValue::from("stall_suspected")
    );

    let writes = (h.fake_device.tx_len(), h.fake_device.write_calls(), h.fake_device.os_submits());
    let wal = h.wal.current_seq();
    h.rx.append(
        b"RX restored",
        h.clock.mono_ns(),
        h.epoch(),
        2,
    );
    assert!(
        h.public().get("transport_health").is_none(),
        "非空 RX 恢復須立即清除診斷"
    );
    let result = h
        .rpc(SessionRequest::SelfTest {
            timeout_s: 2.0,
            strict_human_lock: false,
        })
        .expect("self-test");
    assert_eq!(
        result["classification"],
        PyValue::from("ATTACHED_NOT_READY")
    );
    assert_eq!(result.get("probe_ok"), None);
    assert_eq!(
        dict(&result["session"], "self-test session")["last_error"],
        PyValue::from("CREDENTIALS_UNRESOLVED")
    );
    assert_eq!(
        (h.fake_device.tx_len(), h.fake_device.write_calls(), h.fake_device.os_submits()),
        writes,
        "恢復與查詢不得送額外 TX"
    );
    assert_eq!(h.wal.current_seq(), wal);
}

#[test]
fn selftest_transport_priority_and_guards() {
    let mut h = attached_with_raw_rx("CREDENTIALS_UNRESOLVED");
    confirmed_human_tx(&h, 401, b"x");
    h.advance(Duration::from_secs(60));
    let result = h
        .rpc(SessionRequest::SelfTest {
            timeout_s: 2.0,
            strict_human_lock: false,
        })
        .expect("stall self-test");
    assert_eq!(result["classification"], PyValue::from("TRANSPORT_STALL"));
    assert_eq!(
        result["recommended_action"],
        PyValue::from("check_host_transport")
    );
    assert_eq!(result.get("probe_ok"), None);
    assert_eq!(
        result["transport_health"],
        dict(&result["session"], "self-test session")["transport_health"]
    );

    h.rx.set_rx_stats_override(Some(20_001));
    let flooded = h
        .rpc(SessionRequest::SelfTest {
            timeout_s: 2.0,
            strict_human_lock: false,
        })
        .expect("flood self-test");
    assert_eq!(flooded["classification"], PyValue::from("RX_FLOOD"));

    let mut passthrough = CoreHarness::new(PASSTHROUGH_PROFILE);
    passthrough.to_attached(None);
    passthrough.rx.append(
        b"quiet passthrough",
        passthrough.clock.mono_ns(),
        passthrough.epoch(),
        1,
    );
    passthrough.advance(Duration::from_secs(120));
    assert!(
        passthrough.public().get("transport_health").is_none(),
        "passthrough 的正常靜默不得套用 transport 判定"
    );
    assert_eq!(
        passthrough
            .rpc(SessionRequest::SelfTest {
                timeout_s: 2.0,
                strict_human_lock: false,
            })
            .unwrap()["classification"],
        PyValue::from("PASSTHROUGH")
    );

    let mut busy = CoreHarness::new(SHELL_PROFILE);
    busy.to_ready();
    busy.rx.append(b"last RX", busy.clock.mono_ns(), busy.epoch(), 1);
    confirmed_human_tx(&busy, 402, b"x");
    let mut req = support::agent_submit("sleep 300");
    req.timeout_s = 300.0;
    let (admitted, effects) = busy.rpc_full(SessionRequest::Submit(req));
    assert!(admitted.is_ok());
    assert!(effects
        .iter()
        .any(|effect| matches!(effect, sw_core::session_core::Effect::StartOp { .. })));
    busy.advance(Duration::from_secs(60));
    let result = busy
        .rpc(SessionRequest::SelfTest {
            timeout_s: 2.0,
            strict_human_lock: false,
        })
        .expect("busy self-test");
    assert_eq!(result["classification"], PyValue::from("SESSION_BUSY"));
    assert_eq!(result.get("probe_ok"), None);
}

#[test]
fn ready_stall_classification_skips_probe() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.rx.append(b"last READY RX", h.clock.mono_ns(), h.epoch(), 1);
    confirmed_human_tx(&h, 501, b"x");
    h.advance(Duration::from_secs(60));
    assert_eq!(
        health(&h.public())["status"],
        PyValue::from("stall_suspected")
    );
    let before = (
        h.fake_device.tx_len(),
        h.fake_device.write_calls(),
        h.fake_device.os_submits(),
        h.wal.current_seq(),
    );
    let result = h
        .rpc(SessionRequest::SelfTest {
            timeout_s: 2.0,
            strict_human_lock: false,
        })
        .expect("READY self-test");
    assert_eq!(result["classification"], PyValue::from("TRANSPORT_STALL"));
    assert_eq!(result.get("probe_ok"), None);
    assert_eq!(
        (
            h.fake_device.tx_len(),
            h.fake_device.write_calls(),
            h.fake_device.os_submits(),
            h.wal.current_seq(),
        ),
        before
    );
}

#[test]
fn passive_hint_is_platform_specific() {
    let input = PassiveTransportInput {
        last_rx_mono: Some(10),
        first_unanswered_tx_mono: Some(60_000_000_000),
        now: 70_000_000_010,
    };
    let health = classify_passive_transport(input).expect("stall");
    let posix = passive_transport_hint(health, Some("1-3"), false);
    assert!(posix.contains("/sys/bus/usb/devices/1-3/authorized"));
    assert!(posix.contains("疑似 transport stall"));
    assert!(posix.contains("尚未證實"));
    assert!(!posix.contains("probe 期間"));

    let no_busid = passive_transport_hint(health, None, false);
    assert!(!no_busid.contains("sudo sh -c"));
    let windows = passive_transport_hint(health, Some("1-3"), true);
    assert!(windows.contains("Windows"));
    assert!(!windows.contains("/sys/"));
    assert!(!windows.contains("sudo"));
}
