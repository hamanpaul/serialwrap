//! P5-T12b：Drain／Release 端到端（真 actor thread＋IoWorker＋login＋命令執行）。
//!
//! 斷言值以 Python 基線（`sw_core/session_manager.py` 的 `release_device`、`_DrainJob`、
//! `_mark_drain_stalled`）為準；`ActorRig` 由 Task 13／14 建立。
#![cfg(feature = "test-fakes")]
mod support;
use std::time::{Duration, Instant};
use support::*;
use sw_core::mailbox::{ControlEvent, DataEvent};
use sw_core::session_core::*;
use sw_core::tx_writer::OpId;
use sw_pal::fakes::serial::FakeWriteStep;
use sw_pal::fs_ops::TEXT_NEWLINE_STR;
use sw_pal::traits::PalError;
use sw_proto::pyjson::PyValue;

#[test]
fn release_waits_for_receipt_and_aborts_partial_in_flight() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::BlockUntilCancel { accept_before_cancel: 4 }]);
    let base = h.dev.os_submits();
    let cmd = h.submit_ok("sleep 20");
    h.wait_running(&cmd);
    wait_tx_in_flight(&h, base);
    // 停住 IoWorker 的 close（回條送不出）：drain 確定停在 Phase 1，中間態可嚴格斷言（審查 F46）。
    h.dev.pause_next_close();
    let pending = h.request_async(SessionRequest::Release { source: "agent:t".into(), reason: PyValue::from("r") });
    assert!(h.dev.wait_paused(Duration::from_secs(5)), "IoWorker 應已進入 close");
    let mid = h.get_state();
    assert_eq!(mid["state"], PyValue::from("RECOVERING"), "drain 中狀態應為 RECOVERING");
    assert_eq!(mid["last_error"], PyValue::from("RELEASED"));     // Python `_begin_drain_locked` Phase 1（F41）
    assert_eq!(mid["foreground_busy"], PyValue::Bool(false));
    assert!(pending.try_recv().is_err(), "release 應仍在等回條");
    h.dev.release_pause();
    let resp = pending.recv_timeout(Duration::from_secs(3)).unwrap().unwrap();
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(resp.get("aborted_cmd"), Some(&PyValue::Bool(true)));
    assert_eq!(h.dev.close_count(), 1);
    let rec = h.command_get(&cmd);
    assert_eq!((rec["status"].clone(), rec["error_code"].clone()), (PyValue::from("error"), PyValue::from("COMMAND_ABORTED_IN_FLIGHT")));
    assert_eq!(h.wal_tx_payloads().last().unwrap(), &b"slee".to_vec());   // 只記確認的 4 bytes
    assert!(h.state_store.last_released().contains_key("t:COM0"));
    assert_eq!(h.get_state()["state"], PyValue::from("RELEASED"));
}

#[test]
fn drain_timeout_marks_stalled_and_release_reports_drain_stalled() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::BlockForever]);
    let base = h.dev.os_submits();
    let cmd = h.submit_ok("x"); h.wait_running(&cmd);
    wait_tx_in_flight(&h, base);
    let generation = h.get_state()["bridge_generation"].clone();
    let pending = h.request_async(SessionRequest::Release { source: "cli".into(), reason: PyValue::Null });
    h.wait_state("RECOVERING");                                                // drain timer 已排程後才推進時鐘
    {
        // T3：TX 永久卡住，排空的收尾者等不到 writer；放行（`release_block`）之前不計入靜止。
        let _stalled_drain = h.clock.settle_tracker().exclude("drain ");
        h.clock.advance(Duration::from_millis(3001));                          // FakeClock::subscribe 立即喚醒 actor
    }
    let resp = h.recv_progress(&pending).unwrap().unwrap();
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(false)));                   // 審查 F47
    assert_eq!(resp.get("error_code"), Some(&PyValue::from("DRAIN_STALLED")));        // OD-14 #4
    assert_eq!(resp.get("drain_stalled"), Some(&PyValue::Bool(true)));
    assert_eq!(resp.get("drain_timeout_epoch"), Some(&generation));            // Python `job.epoch`
    assert_eq!(h.get_state()["state"], PyValue::from("RECOVERING"));
    assert_eq!(h.dev.open_count(), 1, "no reopen while stalled");
    h.dev.release_block();                                                     // 回條遲到
    h.wait_state("RELEASED");
    let again = h.request(SessionRequest::Release { source: "cli".into(), reason: PyValue::Null });
    assert_eq!(again.get("already_released"), Some(&PyValue::Bool(true)));
}

/// 等本命令的 TX 已交給假 OS（`wait_running` 只代表命令登錄為 running，OpRunner 可能尚未送出）。
fn wait_tx_in_flight(h: &ActorRig, base: usize) {
    h.wait_for("命令 TX 已交 OS", |h| h.dev.os_submits() > base);
}

/// ready 握手的 `\n`→prompt 回覆為一次性；重新 attach 前需再裝（nonce 比對規則常駐）。
fn rearm_login_reply(h: &ActorRig) {
    let _ = h.dev.take_tx();
    h.dev.on_tx_reply(b"\n", b"root@t:/# ");
}

fn release_cli() -> SessionRequest {
    SessionRequest::Release {
        source: "cli".into(),
        reason: PyValue::Null,
    }
}


/// OD-69：reader 已送入的同 epoch RX 必須先完成 actor capture，再處理 WorkerStopped receipt。
#[test]
fn release_receipt_follows_queued_rx_capture_and_wal() {
    for round in 0..L1_GATE_REPEATS {
        queued_rx_receipt_round(false, false, round);
    }
}

/// OD-69：shutdown 與 release 使用相同成功條件，不能以另一條路徑的綠燈代替。
#[test]
fn shutdown_receipt_follows_queued_rx_capture_and_wal() {
    for round in 0..L1_GATE_REPEATS {
        queued_rx_receipt_round(true, false, round);
    }
}

/// OD-69：重掛後的 reader 從新序號開始，舊 epoch 的大序號不得提前放行新 bridge 的 barrier。
#[test]
fn new_bridge_receipt_ignores_old_epoch_rx_progress() {
    for round in 0..L1_GATE_REPEATS {
        queued_rx_receipt_round(false, true, round);
    }
}

fn queued_rx_receipt_round(shutdown: bool, reattach: bool, round: usize) {
    let tmp = tempfile::tempdir().unwrap();
    let log_dir = tmp.path().join("logs");
    let yaml = format!(
        "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\n    log_dir: {}\ntargets:\n  - {{com: COM0, profile: t, act_no: 1, alias: t+1, device_by_id: /s/by-id/usb-A}}\n",
        log_dir.display()
    );
    let h = ActorRig::new(&yaml).ready();
    let mut old_epoch = None;
    if reattach {
        old_epoch = Some(h.rx.watermark().0);
        assert_eq!(h.request(release_cli()).get("ok"), Some(&PyValue::Bool(true)));
        h.wait_state("RELEASED");
        rearm_login_reply(&h);
        assert_eq!(h.request(SessionRequest::DeviceAttach { force: false }).get("ok"), Some(&PyValue::Bool(true)));
        h.wait_state("READY");
        assert!(h.rx.watermark().0 > old_epoch.unwrap(), "重掛必須建立新 epoch");
    }
    // release 同時驗 background capture；shutdown 的 actor 會退出，agent log 則可在 receipt 前直接觀測。
    let background = if shutdown {
        None
    } else {
        h.dev.on_tx_reply(b"bgcmd\n", b"bgcmd\r\nroot@t:/# ");
        let id = h.submit_with("bgcmd", |req| req.mode = "bg".into());
        h.wait_done(&id);
        let tail = h.request(SessionRequest::ResultTail { cmd_id: id.clone(), from_chunk: 0, limit: 200 });
        assert_eq!(tail["status"], PyValue::from("active"));
        Some(id)
    };
    let capture = h.request(SessionRequest::LogStart);
    let log_path = capture["log_path"].as_str().unwrap().to_string();
    let initial_rx_rows = h
        .wal_rows()
        .iter()
        .filter(|row| row.get("dir").and_then(|value| value.as_str()) == Some("RX"))
        .count();
    let (epoch, initial_rx_seq) = h.rx.watermark();
    assert!(epoch > 0, "READY 後應有 bridge epoch");

    let drain_pause = h.pause_next_begin_drain();
    let receipt_pause = h.pause_before_event("WorkerStopped");
    let release = if shutdown {
        let (reply, response) = crossbeam_channel::bounded(1);
        h.send_control(ControlEvent::Shutdown { reply });
        response
    } else {
        h.request_async(release_cli())
    };
    drain_pause
        .before_entered
        .recv_timeout(Duration::from_secs(5))
        .expect("release 應進入 BeginDrain");
    // 現有探針將 DrainDataBarrier 標為 Control；此時沒有尚待完成的 login／command。
    let controls_before = h.actor_probe().entries("Control").len();

    let idle_deadline = Instant::now() + Duration::from_secs(5);
    while h.data_backlog() != 0 {
        assert!(Instant::now() < idle_deadline, "push RX 前 data lane 應先排空");
        std::thread::sleep(Duration::from_millis(1));
    }
    if let Some(old_epoch) = old_epoch {
        h.data_sender().send(DataEvent::UartRxChunk {
            epoch: old_epoch,
            rx_seq: u64::MAX,
            received_at: 0,
            wal_seq: 0,
            bytes: b"OD69-STALE\n".to_vec(),
        }).expect("舊 epoch RX 應可入列");
    }
    let markers = (0..8)
        .map(|index| format!("OD69-RX-{round}-{index}\n"))
        .collect::<String>();
    // Python 文字模式只轉換 agent log 檔的行尾；UART/RX/WAL 保留原始 LF。
    // 對照 origin/main:sw_core/session_manager.py:8158、4677-4679。
    let log_markers = markers.replace('\n', TEXT_NEWLINE_STR);
    h.dev.push_rx(markers.as_bytes());
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.rx.watermark().1 <= initial_rx_seq || h.data_backlog() == 0 {
        assert!(Instant::now() < deadline, "reader 應把 RX 排入 data lane");
        std::thread::sleep(Duration::from_millis(1));
    }
    let stale_count = usize::from(old_epoch.is_some());
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.data_backlog() < 1 + stale_count {
        assert!(Instant::now() < deadline, "指定 RX 必須完成入列");
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(h.data_backlog(), 1 + stale_count, "指定 RX 與舊 epoch 事件必須全在 lane 中");
    assert!(
        h.wal_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(|value| value.as_str()) == Some("RX"))
            .count()
            > initial_rx_rows,
        "reader 應先把 RX 寫入 WAL"
    );

    // 以同 epoch 已排入的 data item 保持 backlog，確保 receipt 不能靠排程碰巧落在 RX 後。
    let data = h.data_sender();
    for _ in 0..128u64 {
        data.send(DataEvent::UartRxChunk {
            epoch,
            // 這些是 test-only lane markers，沒有 reader watermark，不得讓 barrier 誤認已涵蓋 RX。
            rx_seq: 0,
            received_at: 0,
            wal_seq: 0,
            bytes: b"queued\n".to_vec(),
        })
        .expect("測試 backlog 應可排入 data lane");
    }
    assert_eq!(
        h.data_backlog(),
        129 + stale_count,
        "實際 RX 與測試 backlog 須全在 lane 中"
    );

    drain_pause.resume_before.send(()).expect("放行 BeginDrain");
    drain_pause
        .after_entered
        .recv_timeout(Duration::from_secs(5))
        .expect("BeginDrain 應啟動 IoWorker 收尾");
    let deadline = Instant::now() + Duration::from_secs(5);
    while h.safety_backlog() == 0 {
        assert!(
            Instant::now() < deadline,
            "worker 應送出 drain barrier 或 receipt"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    drain_pause.resume_after.send(()).expect("放行 actor");

    receipt_pause
        .entered
        .recv_timeout(Duration::from_secs(5))
        .expect("actor 應處理 WorkerStopped");
    let entry = h
        .actor_probe()
        .entries("WorkerStopped")
        .last()
        .cloned()
        .expect("應記錄 WorkerStopped 探針");
    assert_eq!(entry.pre_dependency_data, 0, "無依賴等待時 N_pre 必須為 0：{entry:?}");
    assert!(
        entry.data_backlog <= 128,
        "reader watermark dispatch 必須先於 receipt；後續 test data 可留在 lane: {entry:?}"
    );
    assert!(
        entry.data_while_waiting <= entry.pre_dependency_data + 1,
        "receipt 送入後處理的 data 不得超出 OD-64 界限: {entry:?}"
    );
    let captured = std::fs::read_to_string(&log_path).expect("capture 檔應存在");
    assert!(
        captured.contains(&log_markers),
        "receipt 處理前 RX 應已進 capture: {captured:?}"
    );
    assert!(!captured.contains("OD69-STALE"), "舊 epoch RX 不得寫入新 capture");
    assert_eq!(h.actor_probe().entries("Control").len(), controls_before + 1, "成功路徑必須先完成 barrier");
    assert!(
        h.wal_rows()
            .iter()
            .filter(|row| row.get("dir").and_then(|value| value.as_str()) == Some("RX"))
            .count()
            > initial_rx_rows,
        "receipt 處理前 RX 應已在 WAL"
    );
    let expected_payload = sw_proto::pycompat::b2a_base64(markers.as_bytes());
    assert!(h.wal_rows().iter().any(|row| {
        row.get("dir").and_then(PyValue::as_str) == Some("RX")
            && row.get("payload_b64").and_then(PyValue::as_str) == Some(expected_payload.as_str())
    }), "receipt 前 WAL 必須含全部指定標記");

    receipt_pause.resume.send(()).expect("放行 WorkerStopped");
    let response = release
        .recv_timeout(Duration::from_secs(5))
        .expect("release 應完成")
        .expect("release 成功");
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)));
    if let Some(id) = background {
        let tail = h.request(SessionRequest::ResultTail { cmd_id: id, from_chunk: 0, limit: 200 });
        assert_eq!(tail["status"], PyValue::from("done"));
        let PyValue::List(chunks) = &tail["chunks"] else { panic!("background chunks 應為串列") };
        let text = chunks.iter().filter_map(PyValue::as_str).collect::<String>();
        assert!(text.contains(&markers), "background capture 必須保留 receipt 前全部 RX：{tail:?}");
        assert!(!text.contains("OD69-STALE"));
    }
    assert!(h.stderr_lines().is_empty(), "成功輪次不得有逾時或證據缺口：{:?}", h.stderr_lines());
    println!("OD69 round={round} shutdown={shutdown} reattach={reattach} markers=8 capture=true wal=true N_pre={} witness={} gaps=0", entry.pre_dependency_data, entry.data_while_waiting);
}


/// §5.2.4：drain 進行中 mailbox 不阻塞，GetState 立即回 `RECOVERING`（原列於 Task 11）。
#[test]
fn actor_answers_get_state_while_drain_pending() {
    // 規則甲：本測試量的是 drain 進行中 actor 仍在 50 ms 內回應 get_state（門檻不改）；actor 每筆處理前延遲 N ms，
    // 回應時間必然超過門檻。
    if sw_pal::fakes::settle::not_applicable_under_injection(
        &[sw_pal::fakes::settle::DelayPoint::Actor],
        "量的是 drain 進行中 get_state 在 50 ms 內回應；actor 每筆都被延遲",
    ) {
        return;
    }
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::BlockForever]);
    let base = h.dev.os_submits();
    let cmd = h.submit_ok("sleep 20");
    h.wait_running(&cmd);
    wait_tx_in_flight(&h, base);
    let pending = h.request_async(release_cli());
    let started = std::time::Instant::now();
    let resp = h.request(SessionRequest::GetState);
    assert!(started.elapsed() < Duration::from_millis(50), "GetState 應於 50 ms 內回應：{:?}", started.elapsed());
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)));
    match resp.get("session") {
        Some(PyValue::Dict(s)) => assert_eq!(s["state"], PyValue::from("RECOVERING")),
        other => panic!("GetState 回應應含 session dict：{other:?}"),
    }
    assert!(pending.try_recv().is_err(), "release 應仍在等回條");
    h.dev.release_block();
    let done = pending.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
    assert_eq!(done.get("ok"), Some(&PyValue::Bool(true)));
    h.wait_state("RELEASED");
}

/// writer 回 `Unknown` 時 release → 命令 `SEND_FAILED`，且之後不再寫 UART（不重送）。
#[test]
fn in_flight_unknown_is_send_failed_no_resend() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::Unknown {
        confirmed: 0,
        error: PalError::io(5, "Input/output error"),
    }]);
    let base = h.dev.write_calls();
    let cmd = h.submit_ok("sleep 20");
    h.wait_for("writer 回 Unknown", |h| h.dev.write_calls() > base);
    let writes = h.dev.write_calls();
    let resp = h.request(release_cli());
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    let rec = h.wait_done(&cmd);
    assert_eq!(rec["status"], PyValue::from("error"));
    assert_eq!(rec["error_code"], PyValue::from("SEND_FAILED"));
    h.wait_state("RELEASED");
    // 測試決定性（二）T5：以靜止判定取代固定 50 ms 的負向等待。
    h.settle("RELEASED 之後");
    assert_eq!(h.dev.write_calls(), writes, "release 後不得重送");
}

/// 審查 F44：release 時命令仍在途、writer 於 cancel 後才回 `Unknown { confirmed: 0 }` → `aborted_cmd:true`、
/// 命令 `SEND_FAILED`（Python `_map_aborted_result` confirmed 0＋unknown），重新 attach 後不重送。
#[test]
fn in_flight_unknown_during_drain_is_send_failed_no_resend() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::BlockUntilCancelThenUnknown {
        confirmed: 0,
        error: PalError::io(5, "Input/output error"),
    }]);
    let base = h.dev.os_submits();
    let cmd = h.submit_ok("sleep 20");
    h.wait_running(&cmd);
    wait_tx_in_flight(&h, base);
    assert_eq!(h.command_get(&cmd)["status"], PyValue::from("running"));
    let resp = h
        .request_async(release_cli())
        .recv_timeout(RIG_WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    assert_eq!(resp.get("aborted_cmd"), Some(&PyValue::Bool(true)));
    let rec = h.wait_done(&cmd);
    assert_eq!(rec["status"], PyValue::from("error"));
    assert_eq!(rec["error_code"], PyValue::from("SEND_FAILED"));
    h.wait_state("RELEASED");
    rearm_login_reply(&h);
    let attach = h.request(SessionRequest::DeviceAttach { force: false });
    assert_eq!(attach.get("ok"), Some(&PyValue::Bool(true)), "{attach:?}");
    h.wait_state("READY");
    // 測試決定性（二）T5：以靜止判定取代固定 50 ms。
    h.settle("重新 READY 之後");
    let tx = h.dev.take_tx();
    assert!(
        !tx.windows(b"sleep 20".len()).any(|w| w == b"sleep 20"),
        "重新 attach 後不得重送：{:?}",
        String::from_utf8_lossy(&tx)
    );
}

/// drain 期間 WAL 不可寫 → release 仍完成、WAL 不健康、stderr WARNING 列出未落盤證據。
#[test]
fn wal_unwritable_does_not_block_close_but_lists_gap() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::BlockUntilCancel { accept_before_cancel: 4 }]);
    let base = h.dev.os_submits();
    let cmd = h.submit_ok("sleep 20");
    h.wait_running(&cmd);
    wait_tx_in_flight(&h, base);
    h.fail_wal_writes(PalError::io(28, "No space left on device"));
    let resp = h
        .request_async(release_cli())
        .recv_timeout(RIG_WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    assert_eq!(h.dev.close_count(), 1);
    assert_eq!(h.get_state()["state"], PyValue::from("RELEASED"));
    assert!(!h.wal_health().healthy, "WAL 應標記不健康");
    let warns = h.stderr_lines();
    assert!(
        warns.iter().any(|l| l.contains("未落盤")),
        "stderr 應含未落盤 WARNING：{warns:?}"
    );
}

/// close 失敗 → 維持 `RECOVERING`、`drain_stalled:true`，release waiter 收 `DRAIN_STALLED`（OD-14 #4）。
#[test]
fn close_failure_keeps_recovering_and_no_success() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.fail_close(PalError::io(5, "Input/output error"));
    let resp = h
        .request_async(release_cli())
        .recv_timeout(RIG_WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(false)), "{resp:?}");
    assert_eq!(resp.get("error_code"), Some(&PyValue::from("DRAIN_STALLED")));
    assert_eq!(resp.get("drain_stalled"), Some(&PyValue::Bool(true)));
    assert_eq!(resp.get("drain_timeout_epoch"), Some(&h.get_state()["bridge_generation"])); // 審查 F47
    let s = h.get_state();
    assert_eq!(s["state"], PyValue::from("RECOVERING"));
    assert_eq!(s["drain_stalled"], PyValue::Bool(true));
    assert!(h.state_store.last_released().is_empty(), "close 失敗不得落 released 列");
    let again = h.request(release_cli());
    assert_eq!(again.get("error_code"), Some(&PyValue::from("DRAIN_STALLED")));
}

/// data lane 滿載的背景執行緒（drop 時停止）：
/// - FakeDevice 持續 push RX（真 IoWorker reader 路徑）；
/// - reader 單獨推不滿 data lane（actor 消化較快），另以 data lane 送出端直接注入現行 epoch 的 RX chunk，
///   讓 lane 維持滿載（bounded send 阻塞＝已滿）。
struct Flood {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    joins: Vec<std::thread::JoinHandle<()>>,
    /// 注入端遇到 data lane 已滿（bounded send 逾時）的次數。
    full_hits: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl Flood {
    fn start(h: &ActorRig) -> Flood {
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let epoch = match h.get_state()["bridge_generation"] {
            PyValue::Int(sw_proto::pyjson::PyInt::Small(n)) => n as u64,
            ref other => panic!("bridge_generation 應為整數：{other:?}"),
        };
        let dev = h.dev.clone();
        let flag = stop.clone();
        let pusher = std::thread::spawn(move || {
            let chunk = [b'f'; 64];
            while !flag.load(std::sync::atomic::Ordering::Relaxed) {
                // 不等靜止：這裡要的就是讀取端永遠有資料可讀。
                dev.push_rx_now(&chunk);
                std::thread::yield_now();
            }
        });
        let data = h.data_sender();
        let flag = stop.clone();
        let full_hits = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let hits = full_hits.clone();
        let injector = std::thread::spawn(move || {
            while !flag.load(std::sync::atomic::Ordering::Relaxed) {
                let ev = DataEvent::UartRxChunk { epoch, rx_seq: 0, received_at: 0, wal_seq: 0, bytes: b"flood".to_vec() };
                if let Err(crossbeam_channel::TrySendError::Full(ev)) = data.try_send(ev) {
                    hits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let _ = data.send_timeout(ev, Duration::from_millis(5));
                }
            }
        });
        Flood { stop, joins: vec![pusher, injector], full_hits }
    }

    /// 等 data lane 首次滿載（注入端 try_send 回 Full；依 T2 使用總安全網上限）。
    fn wait_full(&self) {
        let deadline = std::time::Instant::now() + sw_pal::fakes::settle::SETTLE_HARD_LIMIT;
        while self.full_hits.load(std::sync::atomic::Ordering::Relaxed) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "data lane 未於安全網內達滿載（full_hits=0）"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// 停止 flood，並斷言期間 data lane 確實曾經滿載（注入端 send 逾時至少一次）。
    fn finish(self) {
        let hits = self.full_hits.clone();
        drop(self);
        assert!(hits.load(std::sync::atomic::Ordering::Relaxed) > 0, "flood 期間 data lane 應曾滿載");
    }
}

impl Drop for Flood {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for j in self.joins.drain(..) {
            let _ = j.join();
        }
    }
}

/// 等 actor 在 flood 下已處理足夠 data item（確認 data lane 確實有負載）。
/// 依 T2 以 `probe.data_items()` 追蹤進展：無進展停滯上限為 [`RIG_WAIT`]，總計以 `SETTLE_HARD_LIMIT` 為限。
fn wait_flowing(h: &ActorRig, more: u64) {
    let probe = h.actor_probe();
    let base = probe.data_items();
    let target = base + more;
    let started = std::time::Instant::now();
    let hard = started + sw_pal::fakes::settle::SETTLE_HARD_LIMIT.max(RIG_WAIT);
    let mut stall_deadline = (started + RIG_WAIT).min(hard);
    let mut last = base;
    while probe.data_items() < target {
        let cur = probe.data_items();
        let now = std::time::Instant::now();
        if cur > last {
            last = cur;
            stall_deadline = (now + RIG_WAIT).min(hard);
        }
        assert!(
            now < stall_deadline,
            "flood 未產生足夠 data item（目前新增 {}/{more}，耗時 {:?}）",
            cur.saturating_sub(base),
            now.saturating_duration_since(started)
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// 顯式完成 actor 關機並等收尾回覆，避免在 20 輪重複測試中把仍在途的指令與 1024 筆 flood 積壓丟給
/// `ActorRig::drop` 的 1 秒安全網而逾時外洩執行緒（run 51765090270 Windows shard 4 歸因）。
fn shutdown_rig_cleanly(h: &ActorRig) {
    let (reply, rx) = crossbeam_channel::bounded(1);
    h.send_control(ControlEvent::Shutdown { reply });
    let resp = rx
        .recv_timeout(sw_pal::fakes::settle::SETTLE_HARD_LIMIT)
        .expect("收尾 Shutdown 須於安全網內回覆")
        .expect("收尾 Shutdown 回 dict");
    assert!(resp.get("ok").is_some(), "收尾 Shutdown 回應異常：{resp:?}");
}

/// 斷言標籤事件在 data 滿載下等待期間 actor 最多再處理 1 個 data item（event_latency.l1_bound）。
fn assert_within_one_data_item(h: &ActorRig, label: &str) {
    let entries = h.actor_probe().entries(label);
    assert!(!entries.is_empty(), "探針應記錄 {label}");
    for e in &entries {
        assert!(e.data_while_waiting <= 1, "{label} 等待期間處理了 {} 個 data item（上限 1）：{e:?}", e.data_while_waiting);
    }
}

/// OD-64（擁有者裁決 (a)，2026-10-29）：drain_receipt（`WorkerStopped`）的界限——receipt 送出後至多處理「依賴等待前已讀入
/// mailbox 的同 epoch data」再加 1 筆（`ProbeEntry::pre_dependency_data`；無依賴等待者為 0，即 1 筆）。
fn assert_drain_receipt_within_od64_bound(h: &ActorRig) {
    let entries = h.actor_probe().entries("WorkerStopped");
    assert!(!entries.is_empty(), "探針應記錄 WorkerStopped");
    for e in &entries {
        assert!(
            e.data_while_waiting <= e.pre_dependency_data + 1,
            "WorkerStopped 等待期間處理了 {} 個 data item（OD-64 上限 {}＋1）：{e:?}",
            e.data_while_waiting,
            e.pre_dependency_data
        );
    }
}

/// event_latency 審閱 2 C4：l1_gate 每個標籤（Release、CancelQueued、LeaseExpiry、Shutdown、WorkerStopped）的 flood 情境
/// 重複次數——單次取樣對間歇性違規（如 data 越過 control 至多 3 筆、timer 延後檢查）的偵測力不足。
const L1_GATE_REPEATS: usize = 20;

/// §5.2.4／`resource_limits.event_latency.l1_bound`：data lane 滿載時 release／cancel／lease expiry
/// 皆在最多再處理 1 個 data item 後被處理（各重複 `L1_GATE_REPEATS` 次）。
#[test]
fn release_handled_within_one_data_item_under_flood() {
    // 規則甲（洪流類）：本測試在 data lane 滿載的洪流下，各重複 60 輪（release／cancel／lease）核對 control 最多被 data 超越 1 筆；
    // 每輪要先讓 actor 消化 200 筆洪流 data。actor 每筆延遲 30 ms 時，光是消化洪流就超過 6 秒一輪，單測需 10 分鐘以上，
    // 洪流的吞吐前提不成立。
    if sw_pal::fakes::settle::not_applicable_under_injection(
        &[sw_pal::fakes::settle::DelayPoint::Actor],
        "洪流類：每輪要 actor 在滿載下消化 200 筆 data，60 輪；actor 每筆延遲 30 ms 時單測要 10 分鐘以上",
    ) {
        return;
    }
    for round in 0..L1_GATE_REPEATS {
        release_flood_round();
        println!("OD45 flood=release round={round} full=true flowing=200 bound=1");
    }
    for round in 0..L1_GATE_REPEATS {
        cancel_flood_round();
        println!("OD45 flood=cancel round={round} full=true flowing=200 bound=1");
    }
    for round in 0..L1_GATE_REPEATS {
        lease_flood_round();
        println!("OD45 flood=lease round={round} full=true flowing=200 bound=1");
    }
}

fn release_flood_round() {
    // release
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let flood = Flood::start(&h);
    wait_flowing(&h, 200);
    flood.wait_full();
    let resp = h
        .request_async(release_cli())
        .recv_timeout(RIG_WAIT)
        .unwrap()
        .unwrap();
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    flood.finish();
    assert_within_one_data_item(&h, "Release");
    h.wait_state("RELEASED");
    // OD-45 drain_receipt：release 的排空回條（WorkerStopped）同樣最多再處理 1 個 data item（本情境無同 epoch 依賴，
    // OD-64 界限亦為 1 筆）。
    assert_within_one_data_item(&h, "WorkerStopped");
    assert_drain_receipt_within_od64_bound(&h);
}

fn cancel_flood_round() {
    // command.cancel（排隊中的命令）
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.script_write(vec![FakeWriteStep::BlockForever]);
    let base = h.dev.os_submits();
    let hold = h.submit_ok("sleep 20");
    h.wait_running(&hold);
    wait_tx_in_flight(&h, base);
    let queued = h.submit_ok("echo q");
    let flood = Flood::start(&h);
    wait_flowing(&h, 200);
    flood.wait_full();
    let resp = h.request(SessionRequest::CancelQueued { cmd_id: queued.clone() });
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    flood.finish();
    assert_within_one_data_item(&h, "CancelQueued");
    h.dev.release_block();
    shutdown_rig_cleanly(&h);
}

fn lease_flood_round() {
    // agent interactive lease expiry
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let open = h.request(SessionRequest::InteractiveOpen {
        owner: "agent:a".into(),
        timeout_s: 3.0,
        command: String::new(),
        allow_attached: false,
    });
    assert_eq!(open.get("ok"), Some(&PyValue::Bool(true)), "{open:?}");
    let flood = Flood::start(&h);
    wait_flowing(&h, 200);
    flood.wait_full();
    // 持續灌入期間 actor 一直有工作，本來就沒有靜止可等；「到期時 data lane 滿載」由 flood 保證，結束時再核對。
    h.clock.advance_now(Duration::from_millis(3_500));
    let probe = h.actor_probe();
    let deadline = std::time::Instant::now() + RIG_WAIT;
    while probe.entries("LeaseExpiry").is_empty() {
        assert!(std::time::Instant::now() < deadline, "lease expiry timer 未處理");
        std::thread::sleep(Duration::from_millis(1));
    }
    flood.finish();
    assert_within_one_data_item(&h, "LeaseExpiry");
    h.wait_for("lease 到期收回", |h| h.get_state()["interactive_session_id"].is_null());
    shutdown_rig_cleanly(&h);
}

/// OD-45：`stop_request`（daemon.stop → actor 收到 Shutdown）與 `drain_receipt`（WorkerStopped）的 L1 結構 gate——
/// data lane 滿載時兩者皆在最多再處理 1 個 data item 後被處理（`resource_limits.event_latency.l1_bound`；重複
/// `L1_GATE_REPEATS` 次，審閱 2 C4）。
#[test]
fn shutdown_and_drain_receipt_handled_within_one_data_item_under_flood() {
    // 規則甲（洪流類）：本測試在 data lane 滿載的洪流下多輪核對 shutdown 與 drain 回條最多被 data 超越的筆數；
    // 每輪要先讓 actor 消化洪流 data。actor 每筆延遲 30 ms 時單測需數分鐘以上，洪流的吞吐前提不成立。
    if sw_pal::fakes::settle::not_applicable_under_injection(
        &[sw_pal::fakes::settle::DelayPoint::Actor],
        "洪流類：每輪要 actor 在滿載下消化洪流 data，多輪；actor 每筆延遲 30 ms 時單測需數分鐘",
    ) {
        return;
    }
    for round in 0..L1_GATE_REPEATS {
        shutdown_flood_round();
        println!("OD45 flood=shutdown round={round} full=true flowing=200 bound=1");
    }
}

fn shutdown_flood_round() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let flood = Flood::start(&h);
    wait_flowing(&h, 200);
    flood.wait_full();
    let (reply, rx) = crossbeam_channel::bounded(1);
    h.send_control(ControlEvent::Shutdown { reply });
    let resp = rx
        .recv_timeout(sw_pal::fakes::settle::SETTLE_HARD_LIMIT)
        .expect("Shutdown 須於排空期限內回覆")
        .expect("Shutdown 回 dict");
    assert!(resp.get("ok").is_some(), "{resp:?}");
    flood.finish();
    assert_within_one_data_item(&h, "Shutdown");
    assert_within_one_data_item(&h, "WorkerStopped");
    assert_drain_receipt_within_od64_bound(&h);
}

/// 依賴情境 gate 的 executor：`BeginDrain` 即以同 `(epoch, stop_id)` 送出 `WorkerStopped`（模擬 finisher），其餘只回覆。
struct DrainReceiptExec;

impl sw_core::actor::EffectExecutor for DrainReceiptExec {
    fn execute(
        &mut self,
        effect: Effect,
        _tx: &sw_core::mailbox::ControlSender,
        safety: &sw_core::mailbox::ControlSender,
    ) {
        match effect {
            Effect::BeginDrain { stop_id, epoch } => {
                let _ = safety.send(ControlEvent::WorkerStopped(receipt(epoch, stop_id.0)));
            }
            Effect::Reply(reply, result) => {
                let _ = reply.try_send(result);
            }
            _ => {}
        }
    }
}

/// OD-64／event_latency 審閱 2 C3：在途命令的 `OpFinished` 帶 `after_rx_seq = backlog`、data lane 有限 backlog（前置 1 筆
/// 舊 epoch data，其後 `backlog` 筆同 epoch data）時觸發排空（release 或 shutdown）。receipt 因同 epoch 依賴移入 `stopped`，
/// N_pre＝`backlog`（舊 epoch 那筆計入「＋1」）；回傳 receipt 的探針紀錄。
fn receipt_entry_with_dependency_backlog(backlog: u64, stop_event: ControlEvent) -> sw_core::actor::ProbeEntry {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let started = h.start_foreground_command("sleep 5");
    let epoch = h.epoch();
    let clock: std::sync::Arc<dyn sw_pal::traits::Clock> = h.clock.clone();
    let core = h.core;
    let mb = sw_core::mailbox::Mailbox::new(256, 1024);
    mb.control_sender()
        .send(ControlEvent::OpFinished {
            op_id: started.op_id,
            epoch,
            outcome: sw_core::op_runner::OpOutcome::SendFailed,
            after_rx_seq: Some(backlog),
        })
        .expect("OpFinished 送出");
    let data = mb.data_sender();
    data.send(DataEvent::UartRxChunk { epoch: epoch - 1, rx_seq: 99, received_at: 0, wal_seq: 0, bytes: b"stale".to_vec() })
        .expect("舊 epoch data 送出");
    for seq in 1..=backlog {
        data.send(DataEvent::UartRxChunk { epoch, rx_seq: seq, received_at: 0, wal_seq: seq, bytes: b"rx".to_vec() })
            .expect("data 送出");
    }
    mb.control_sender().send(stop_event).expect("排空請求送出");
    let handle = sw_core::actor::spawn_actor(core, mb, Box::new(DrainReceiptExec), clock);
    let deadline = std::time::Instant::now() + RIG_WAIT;
    while handle.probe.entries("WorkerStopped").is_empty() {
        assert!(std::time::Instant::now() < deadline, "actor 未處理 receipt");
        std::thread::sleep(Duration::from_millis(1));
    }
    let entry = handle.probe.entries("WorkerStopped")[0].clone();
    // 在途命令的 OpFinished 須在 receipt 之前被處理（Python 同序：reader join 後才有回條）。
    assert_eq!(handle.probe.entries("OpFinished").len(), 1, "OpFinished 應先於 receipt 被處理：{entry:?}");
    entry
}

/// 審閱 2 C3／C4：同一情境重複次數（間歇性違規的偵測力）。
const DEPENDENCY_GATE_REPEATS: usize = 20;

fn assert_dependency_receipt_within_od64_bound(e: &sw_core::actor::ProbeEntry, backlog: u64) {
    assert_eq!(e.pre_dependency_data, backlog, "receipt 須走到依賴等待（`stopped`），N_pre＝同 epoch backlog：{e:?}");
    assert_eq!(e.data_while_waiting, backlog + 1, "receipt 送入後處理 backlog＋1 筆舊 epoch data：{e:?}");
    assert!(
        e.data_while_waiting <= e.pre_dependency_data + 1,
        "OD-64：receipt 等待期間處理了 {} 個 data item（上限 N_pre {}＋1）：{e:?}",
        e.data_while_waiting,
        e.pre_dependency_data
    );
}

/// OD-64（drain_receipt l1_only）＋審閱 2 C3：release 排空時 receipt 因在途命令的同 epoch 依賴進入等待，
/// 至多處理依賴等待前已讀入的同 epoch data＋1 筆。
#[test]
fn drain_receipt_dependency_wait_on_release_within_od64_bound() {
    for round in 0..DEPENDENCY_GATE_REPEATS {
        let backlog = 3 + round as u64 % 5;
        let e = receipt_entry_with_dependency_backlog(
            backlog,
            ControlEvent::Request { req: release_cli(), reply: crossbeam_channel::bounded(1).0 },
        );
        assert_dependency_receipt_within_od64_bound(&e, backlog);
        println!("OD64 release round={round} backlog={backlog} N_pre={} witness={} op_finished_before_receipt=true", e.pre_dependency_data, e.data_while_waiting);
    }
}

/// OD-64＋審閱 2 C3：shutdown 排空的 receipt 同上。
#[test]
fn drain_receipt_dependency_wait_on_shutdown_within_od64_bound() {
    for round in 0..DEPENDENCY_GATE_REPEATS {
        let backlog = 3 + round as u64 % 5;
        let e = receipt_entry_with_dependency_backlog(backlog, ControlEvent::Shutdown { reply: crossbeam_channel::bounded(1).0 });
        assert_dependency_receipt_within_od64_bound(&e, backlog);
        println!("OD64 shutdown round={round} backlog={backlog} N_pre={} witness={} op_finished_before_receipt=true", e.pre_dependency_data, e.data_while_waiting);
    }
}

/// release→attach→READY 後，舊 epoch writer 晚到的 `UartTxCompleted` 不改變新 session；WAL 保有該 TX 紀錄。
#[test]
fn old_epoch_tx_completion_after_reattach_keeps_evidence() {
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.dev.on_tx_reply(b"echo old\n", b"echo old\r\nold\r\nroot@t:/# ");
    let cmd = h.submit_ok("echo old");
    assert_eq!(h.wait_done(&cmd)["stdout"], PyValue::from("old"));
    let old_tx = h
        .wal_all_rows()
        .into_iter()
        .filter(|r| r.get("dir").and_then(|v| v.as_str()) == Some("TX"))
        .find(|r| r.get("cmd_id").and_then(|v| v.as_str()) == Some(cmd.as_str()))
        .expect("舊 epoch TX 應已由 TxWriter 寫入 WAL");
    assert_eq!(h.request(release_cli()).get("ok"), Some(&PyValue::Bool(true)));
    h.wait_state("RELEASED");
    rearm_login_reply(&h);
    let attach = h.request(SessionRequest::DeviceAttach { force: false });
    assert_eq!(attach.get("ok"), Some(&PyValue::Bool(true)), "{attach:?}");
    h.wait_state("READY");
    assert_eq!(h.dev.open_count(), 2);
    // 推進時鐘：若誤收舊 epoch 完成事件，`last_tx_age_s` 會被歸零而可觀察。
    h.advance(Duration::from_secs(2));
    let before = h.get_state();
    assert_eq!(before["state"], PyValue::from("READY"));
    let rows_before = h.wal_all_rows().len();
    h.send_control(ControlEvent::UartTxCompleted {
        epoch: 1,
        op_id: OpId(1),
        confirmed_bytes: 9,
        unknown: false,
    });
    let after = h.get_state();
    assert_eq!(after, before, "舊 epoch 完成事件不得改變新 session");
    let rows = h.wal_all_rows();
    assert_eq!(rows.len(), rows_before, "舊 epoch 完成事件不另寫 WAL");
    assert!(rows.contains(&old_tx), "舊 epoch TX 證據應保留");
}

