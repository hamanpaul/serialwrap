//! i267（BC-21）：終態 last_error 下的被動 transport health 紅／綠測試。
#![cfg(feature = "test-fakes")]

mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use support::{CoreHarness, CRED_PROFILE, PASSTHROUGH_PROFILE, SHELL_PROFILE};
use sw_core::mailbox::ControlEvent;
use sw_core::self_test::SelfTestProbes;
use sw_core::session_core::{SessionRequest, SessionState};
use sw_core::transport_stall::*;
use sw_core::tx_writer::TxClass;
use sw_core::uart_bridge::WorkerSnapshot;
use sw_pal::fakes::serial::FakeWriteStep;
use sw_pal::traits::{Clock, PalError, PalErrorKind, TxOutcome};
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

fn stalled_harness(ready: bool, rx: &[u8]) -> CoreHarness {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    if ready {
        h.to_ready();
    } else {
        h.to_attached(Some("PROMPT_UNAVAILABLE"));
    }
    h.rx.append(rx, h.clock.mono_ns(), h.epoch(), 1);
    // issue 264：不開 human 行、也不開半行的 human 按鍵（Ctrl-U，H3(a)）；一般按鍵開啟半行（H1），self-test 依 H2 立即回 SESSION_BUSY。
    confirmed_human_tx(&h, 451 + u64::from(ready), b"\x15");
    h.advance(Duration::from_secs(60));
    assert_eq!(
        health(&h.public())["status"],
        PyValue::from("stall_suspected"),
        "優先序測試必須先建立真 passive witness"
    );
    h
}

fn assert_priority_without_tx(
    h: &mut CoreHarness,
    strict_human_lock: bool,
    classification: &str,
    action: &str,
) {
    let side_effects = (
        h.fake_device.tx_len(),
        h.fake_device.write_calls(),
        h.fake_device.os_submits(),
        h.wal.current_seq(),
    );
    let result = h
        .rpc(SessionRequest::SelfTest {
            timeout_s: 2.0,
            strict_human_lock,
        })
        .expect("優先 self-test 分類");
    assert_eq!(result["classification"], PyValue::from(classification));
    assert_eq!(result["recommended_action"], PyValue::from(action));
    assert!(
        result.get("probe_ok").is_none(),
        "{classification} 不得送 self-test probe"
    );
    assert_eq!(
        (
            h.fake_device.tx_len(),
            h.fake_device.write_calls(),
            h.fake_device.os_submits(),
            h.wal.current_seq(),
        ),
        side_effects,
        "{classification} 不得增加 UART／WAL TX"
    );
}

fn set_self_test_bridge_health(h: &mut CoreHarness, serial_alive: bool, vtty_alive: bool) {
    h.core.set_self_test_probes(SelfTestProbes {
        bridge_snapshot: Some(Arc::new(move |_epoch| {
            Some(WorkerSnapshot {
                running: true,
                serial_alive,
            })
        })),
        vtty_alive: Some(Arc::new(move || Some(vtty_alive))),
        ..Default::default()
    });
}

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !ready() {
        assert!(Instant::now() < deadline, "等待 {what} 逾時");
        std::thread::yield_now();
    }
}

#[test]
fn reader_observes_rx_before_blocked_wal_and_uses_read_time() {
    let mut h = attached_with_raw_rx("CREDENTIALS_UNRESOLVED");
    h.advance(Duration::from_secs(60));
    assert_eq!(health(&h.public())["status"], PyValue::from("rx_quiet"));

    let pause = h
        .wfs
        .pause_after_next_write(Path::new("/fake/wal/raw.wal.ndjson"));
    let read_at = h.clock.mono_ns();
    h.fake_device.push_rx(b"RX while WAL is blocked\n");
    assert!(
        pause.wait_paused(Duration::from_secs(2)),
        "reader 應在 RX WAL append 後抵達測試閘門"
    );

    assert!(
        h.public().get("transport_health").is_none(),
        "reader 已讀到非空 RX 時，WAL 尚未返回也須立即清除舊診斷"
    );
    let snapshot = h
        .rx
        .passive_transport_snapshot(h.epoch(), h.clock.mono_ns())
        .expect("目前 epoch 的被動觀測");
    assert_eq!(
        snapshot.last_rx_mono,
        Some(read_at),
        "RX 時間應取 read 回傳當下"
    );

    h.advance(Duration::from_secs(5));
    pause.release();
    wait_until("reader 完成下游 dispatch", || {
        h.drain_data_lane_for_test() > 0
    });
    assert_eq!(
        h.rx
            .passive_transport_snapshot(h.epoch(), h.clock.mono_ns())
            .unwrap()
            .last_rx_mono,
        Some(read_at),
        "WAL 完成時間不得覆寫原始 RX 時間"
    );
}

#[test]
fn rx_read_during_tx_before_wal_finishes_does_not_create_witness() {
    let h = attached_with_raw_rx("CREDENTIALS_UNRESOLVED");
    h.fake_device
        .script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let finish_before = h.rx.passive_tx_finish_count_for_test();
    let (tx, report) = h.worker_tx_start(51, TxClass::HumanRaw, true, b"x");
    assert!(h.fake_device.wait_paused(Duration::from_secs(2)));

    let pause = h
        .wfs
        .pause_after_next_write(Path::new("/fake/wal/raw.wal.ndjson"));
    h.fake_device.push_rx(b"reply read before RX WAL finishes\n");
    assert!(
        pause.wait_paused(Duration::from_secs(2)),
        "reader 應停在 RX WAL 完成前"
    );

    h.fake_device.release_pause();
    wait_until("writer 完成 passive TX 結算", || {
        h.rx.passive_tx_finish_count_for_test() > finish_before
    });
    assert_eq!(
        h.rx
            .passive_transport_snapshot(h.epoch(), h.clock.mono_ns())
            .unwrap()
            .first_unanswered_tx_mono,
        None,
        "TX 進行期間 reader 已讀到 RX，不得建立 unanswered witness"
    );

    pause.release();
    let report = tx.wait_report(&report).expect("writer report");
    assert!(matches!(report.result.outcome, TxOutcome::Completed(1)));
}

#[test]
fn leaving_monitoring_clears_evidence_and_reentry_starts_fresh() {
    for ready in [false, true] {
        let mut with_old_witness = if ready {
            let mut h = CoreHarness::new(SHELL_PROFILE);
            h.to_ready();
            h
        } else {
            attached_with_raw_rx("CREDENTIALS_UNRESOLVED")
        };
        if ready {
            with_old_witness.rx.append(
                b"last READY RX",
                with_old_witness.clock.mono_ns(),
                with_old_witness.epoch(),
                1,
            );
        }
        confirmed_human_tx(&with_old_witness, 61, b"x");
        with_old_witness.advance(Duration::from_secs(60));
        assert_eq!(
            health(&with_old_witness.public())["status"],
            PyValue::from("stall_suspected")
        );
        let epoch = with_old_witness.epoch();
        with_old_witness.force_state(SessionState::Recovering);
        with_old_witness.advance(Duration::from_secs(30));
        with_old_witness.force_state(SessionState::Attached);
        assert_eq!(with_old_witness.epoch(), epoch, "受控測試須沿用同一 bridge");
        assert!(
            with_old_witness.public().get("transport_health").is_none(),
            "監測外的無 RX 逾時不得讓舊 witness 在重新 ATTACHED 後復活"
        );
        with_old_witness.advance(Duration::from_secs(60));
        assert!(
            with_old_witness.public().get("transport_health").is_none(),
            "重新進入監測後須從新證據累積"
        );

        let mut outside_tx = if ready {
            let mut h = CoreHarness::new(SHELL_PROFILE);
            h.to_ready();
            h.rx
                .append(b"last READY RX", h.clock.mono_ns(), h.epoch(), 1);
            h
        } else {
            attached_with_raw_rx("CREDENTIALS_UNRESOLVED")
        };
        let epoch = outside_tx.epoch();
        outside_tx.force_state(SessionState::Recovering);
        confirmed_human_tx(&outside_tx, 62, b"r");
        outside_tx.force_state(SessionState::Attached);
        assert_eq!(outside_tx.epoch(), epoch, "受控測試須沿用同一 bridge");
        outside_tx.advance(Duration::from_secs(60));
        assert!(
            outside_tx.public().get("transport_health").is_none(),
            "RECOVERING 期間的 TX 不得在重新 ATTACHED 後建立診斷"
        );

        let mut late_finish = if ready {
            let mut h = CoreHarness::new(SHELL_PROFILE);
            h.to_ready();
            h.rx
                .append(b"last READY RX", h.clock.mono_ns(), h.epoch(), 1);
            h
        } else {
            attached_with_raw_rx("CREDENTIALS_UNRESOLVED")
        };
        late_finish
            .fake_device
            .script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
        let finish_before = late_finish.rx.passive_tx_finish_count_for_test();
        let (tx, report) =
            late_finish.worker_tx_start(63, TxClass::HumanRaw, false, b"late");
        assert!(late_finish
            .fake_device
            .wait_paused(Duration::from_secs(2)));
        late_finish.force_state(SessionState::Recovering);
        late_finish.force_state(SessionState::Attached);
        late_finish.fake_device.release_pause();
        wait_until("跨監測邊界 TX 結算完成", || {
            late_finish.rx.passive_tx_finish_count_for_test() > finish_before
        });
        let report = tx.wait_report(&report).expect("晚到 writer report");
        assert!(matches!(report.result.outcome, TxOutcome::Completed(4)));
        late_finish.advance(Duration::from_secs(60));
        assert!(
            late_finish.public().get("transport_health").is_none(),
            "監測前開始、離開後才完成的 TX 不得沿用舊 token"
        );
    }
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
    h.rx.start_transport_monitoring_for_test(epoch + 1);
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
    // issue 264：不開 human 行、也不開半行的 human 按鍵（Ctrl-U，H3(a)）；一般按鍵開啟半行（H1），self-test 依 H2 立即回 SESSION_BUSY。
    confirmed_human_tx(&h, 301, b"\x15");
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
    // issue 264：不開 human 行、也不開半行的 human 按鍵（Ctrl-U，H3(a)）；一般按鍵開啟半行（H1），self-test 依 H2 立即回 SESSION_BUSY。
    confirmed_human_tx(&h, 401, b"\x15");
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
    // issue 264：不開 human 行、也不開半行的 human 按鍵（Ctrl-U，H3(a)）；一般按鍵開啟半行（H1），self-test 依 H2 立即回 SESSION_BUSY。
    confirmed_human_tx(&busy, 402, b"\x15");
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
fn stall_witness_does_not_preempt_quiet_classification() {
    for ready in [false, true] {
        let mut h = stalled_harness(ready, b"last RX");
        let quiet_until = h.clock.mono_ns().saturating_add(1_000_000_000);
        h.core.set_boot_quiet_until_for_test(quiet_until);
        assert_priority_without_tx(&mut h, false, "AUTOBOOT_QUIET", "wait");
    }
}

#[test]
fn stall_witness_does_not_preempt_strict_human_lock() {
    for ready in [false, true] {
        let mut h = stalled_harness(true, b"last RX");
        let opened = h
            .rpc(SessionRequest::InteractiveOpen {
                owner: "human:priority".into(),
                timeout_s: 60.0,
                command: String::new(),
                allow_attached: false,
            })
            .expect("human lease");
        assert_eq!(
            opened["ok"],
            PyValue::Bool(true),
            "state ready={ready}: {opened:?}"
        );
        if !ready {
            h.force_state(SessionState::Attached);
        }
        assert_priority_without_tx(
            &mut h,
            true,
            "HUMAN_INTERACTIVE_ACTIVE",
            "wait_or_detach_console",
        );
    }
}

#[test]
fn stall_witness_does_not_preempt_transport_safety_early_returns() {
    for ready in [false, true] {
        let mut missing = stalled_harness(ready, b"last RX");
        missing.feed(ControlEvent::DeviceMissing);
        assert_priority_without_tx(
            &mut missing,
            false,
            "DEVICE_MISSING",
            "check_cable_or_bind",
        );

        let mut rebound = stalled_harness(ready, b"last RX");
        rebound.feed(ControlEvent::DeviceAttached {
            by_id: support::DEVICE_BY_ID.into(),
            real_path: "/fake/tty-B".into(),
        });
        assert_priority_without_tx(
            &mut rebound,
            false,
            "DEVICE_REBOUND_REQUIRED",
            "reattach",
        );

        let mut bridge = stalled_harness(ready, b"last RX");
        set_self_test_bridge_health(&mut bridge, false, true);
        assert_priority_without_tx(&mut bridge, false, "BRIDGE_DOWN", "recover");

        let mut vtty = stalled_harness(ready, b"last RX");
        set_self_test_bridge_health(&mut vtty, true, false);
        assert_priority_without_tx(&mut vtty, false, "VTTY_STALE", "console_attach");
    }
}

#[test]
fn stall_witness_does_not_preempt_bootloader_classification() {
    let mut h = stalled_harness(false, b"\r\n=> ");
    assert_priority_without_tx(&mut h, false, "BOOTLOADER", "recover_interactive");
}

#[test]
fn ready_stall_classification_skips_probe() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.rx.append(b"last READY RX", h.clock.mono_ns(), h.epoch(), 1);
    // issue 264：不開 human 行、也不開半行的 human 按鍵（Ctrl-U，H3(a)）；一般按鍵開啟半行（H1），self-test 依 H2 立即回 SESSION_BUSY。
    confirmed_human_tx(&h, 501, b"\x15");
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
