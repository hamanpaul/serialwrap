//! BC-16 r2f4：reader idle 結算與有效讀取事件的整合回歸。
#![cfg(feature = "test-fakes")]

mod support;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use crossbeam_channel::{bounded, Receiver, Sender};
use support::{CoreHarness, SHELL_PROFILE};
use sw_core::mailbox::DataEvent;
use sw_core::uart_bridge::{
    spawn_reader, spawn_reader_with_r2f4_pre_mask_hook, ReaderCtx, ReaderExit,
};
use sw_pal::fakes::clock::FakeClock;
use sw_pal::traits::{
    Clock, IoWaker, PalError, PalErrorKind, ReadError, ReadOutcome, SerialReader,
};
use sw_proto::pycompat::a2b_base64_lenient;
use sw_proto::pyjson::PyValue;

enum ReadStep {
    Bytes(Vec<u8>),
    Outcome(ReadOutcome),
    Error(ReadError),
}

struct ScriptedReader {
    steps: Receiver<ReadStep>,
    entered: Sender<()>,
    /// 設為 true 時，下一次 `read` 進入後先停在 gate，放行後才取下一個腳本結果。
    gate_armed: Arc<AtomicBool>,
    gate: Receiver<()>,
}

struct SignalingWaker {
    wake: Sender<()>,
}

impl IoWaker for SignalingWaker {
    fn wake(&self) {
        self.wake.send(()).expect("通知 drain request 已排入");
    }
}

impl SerialReader for ScriptedReader {
    fn read(
        &mut self,
        buf: &mut [u8],
        _timeout: Option<Duration>,
    ) -> Result<ReadOutcome, ReadError> {
        let _ = self.entered.try_send(());
        if self.gate_armed.swap(false, Ordering::SeqCst) {
            self.gate
                .recv_timeout(Duration::from_secs(10))
                .expect("測試放行停在 read 入口的 reader");
        }
        match self.steps.recv().expect("測試提供下一個 reader outcome") {
            ReadStep::Bytes(bytes) => {
                buf[..bytes.len()].copy_from_slice(&bytes);
                Ok(ReadOutcome::Data(bytes.len()))
            }
            ReadStep::Outcome(outcome) => Ok(outcome),
            ReadStep::Error(error) => Err(error),
        }
    }
}

struct ReaderRig {
    steps: Sender<ReadStep>,
    entered: Receiver<()>,
    gate_armed: Arc<AtomicBool>,
    gate_release: Sender<()>,
    sleep_requested: Receiver<Duration>,
    sleep_release: Sender<()>,
    data: sw_core::mailbox::DataReceiver,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<ReaderExit>>,
}

struct ControlledReaderClock {
    inner: Arc<FakeClock>,
    sleep_requested: Sender<Duration>,
    sleep_release: Receiver<()>,
}

impl Clock for ControlledReaderClock {
    fn subscribe_changes(&self) -> sw_pal::clock::ClockChanges {
        self.inner.subscribe_changes()
    }

    fn mono_ns(&self) -> u64 {
        self.inner.mono_ns()
    }

    fn sleep(&self, duration: Duration) {
        self.sleep_requested
            .send(duration)
            .expect("測試接收 reader sleep 事件");
        self.sleep_release
            .recv()
            .expect("測試釋放 reader sleep barrier");
        self.inner.advance(duration);
    }

    fn wall_unix_us(&self) -> i64 {
        self.inner.wall_unix_us()
    }

    fn local_utc_offset_s(&self) -> i32 {
        self.inner.local_utc_offset_s()
    }
}

fn reader_rig(harness: &CoreHarness) -> ReaderRig {
    reader_rig_with_options(harness, None, false)
}

fn reader_rig_with_pre_mask_hook(
    harness: &CoreHarness,
    before_mask: Option<Arc<dyn Fn() + Send + Sync>>,
) -> ReaderRig {
    reader_rig_with_options(harness, before_mask, false)
}

/// 第一次 `read` 進入後就停在 gate 的 reader：測試可以在 reader 停住期間排入資料、推進時鐘。
fn reader_rig_gated(harness: &CoreHarness) -> ReaderRig {
    reader_rig_with_options(harness, None, true)
}

fn reader_rig_with_options(
    harness: &CoreHarness,
    before_mask: Option<Arc<dyn Fn() + Send + Sync>>,
    gate_first_read: bool,
) -> ReaderRig {
    let (steps, step_rx) = crossbeam_channel::unbounded();
    let (entered_tx, entered) = bounded(1);
    let gate_armed = Arc::new(AtomicBool::new(gate_first_read));
    let (gate_release, gate) = bounded(1);
    let (sleep_requested_tx, sleep_requested) = bounded(1);
    let (sleep_release, sleep_release_rx) = bounded(1);
    let (data_tx, data) = sw_core::mailbox::data_channel(32);
    let (control_tx, _control_rx) = sw_core::mailbox::control_channel(32);
    let stop = Arc::new(AtomicBool::new(false));
    let reader = Box::new(ScriptedReader {
        steps: step_rx,
        entered: entered_tx,
        gate_armed: Arc::clone(&gate_armed),
        gate,
    });
    let context = ReaderCtx {
        com: "COM0".into(),
        epoch: 1,
        wal: Arc::clone(&harness.wal),
        rx: Arc::clone(&harness.rx),
        sentinel: None,
        data: data_tx,
        control: control_tx,
        clock: Arc::new(ControlledReaderClock {
            inner: Arc::clone(&harness.clock),
            sleep_requested: sleep_requested_tx,
            sleep_release: sleep_release_rx,
        }),
        hub: None,
    };
    let worker = if let Some(before_mask) = before_mask {
        spawn_reader_with_r2f4_pre_mask_hook(reader, context, Arc::clone(&stop), before_mask)
    } else {
        spawn_reader(reader, context, Arc::clone(&stop))
    };
    ReaderRig {
        steps,
        entered,
        gate_armed,
        gate_release,
        sleep_requested,
        sleep_release,
        data,
        stop,
        worker: Some(worker),
    }
}

/// `r2f4_human_state_for_test()` 的回傳：`(input_open, writes_in_flight, rx_newlines_pending, prompt_seen)`。
const WINDOW_CLOSED: (bool, usize, u32, bool) = (false, 0, 0, false);
/// 輸入行尾已確認、等待結束邊界。
const WINDOW_AWAIT_BOUNDARY: (bool, usize, u32, bool) = (false, 0, 1, false);
const FIVE_SECONDS_NS: u64 = 5_000_000_000;

/// 等 reader 進入下一次 read：此前交給它的結果已全部處理完。
///
/// `entered` 容量為 1、每次進入 read 送一筆；只在「上一筆已被取走」的位置使用，才不會拿到舊的通知。
/// 非空資料不需要它：`next_rx` 收到的 DataEvent 是發布的最後一步，此時狀態、WAL、RxWindow 都已更新。
fn wait_next_read(rig: &ReaderRig, what: &str) {
    rig.entered
        .recv_timeout(Duration::from_secs(5))
        .unwrap_or_else(|_| panic!("{what}"));
}

/// 內部 RxWindow 從 `from` 起的內容。
fn rx_window(harness: &CoreHarness, from: u64) -> Vec<u8> {
    harness.rx.text_from(from).into_bytes()
}

fn start(rig: &ReaderRig) {
    rig.entered
        .recv_timeout(Duration::from_secs(5))
        .expect("reader 已進入可控 read barrier");
}

fn next_rx(rig: &ReaderRig) -> Vec<u8> {
    match rig
        .data
        .recv_timeout(Duration::from_secs(5))
        .expect("reader 發布 RX event")
    {
        DataEvent::UartRxChunk { bytes, .. } => bytes,
        other => panic!("預期 UartRxChunk，實際為 {other:?}"),
    }
}

fn stop(rig: &mut ReaderRig) {
    rig.stop.store(true, Ordering::Release);
    let _ = rig.steps.send(ReadStep::Outcome(ReadOutcome::Woken));
    if let Some(worker) = rig.worker.take() {
        worker.join().expect("reader 正常結束");
    }
}

fn set_window(harness: &CoreHarness, deadline_ns: Option<u64>) {
    let now = harness.clock.mono_ns();
    harness
        .rx
        .r2f4_set_human_window_for_test(now, deadline_ns, false, 1);
}

fn set_resync_window(harness: &CoreHarness, deadline_ns: u64) {
    let now = harness.clock.mono_ns();
    harness
        .rx
        .r2f4_set_human_window_for_test(now, Some(deadline_ns), false, 2);
    harness.rx.r2f4_set_human_resync_for_test();
}

fn idle_observer() -> (Arc<dyn Fn() + Send + Sync>, Receiver<()>) {
    let (tx, rx) = bounded(1);
    let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = tx.try_send(());
    });
    (hook, rx)
}

fn rx_wal_payloads(harness: &CoreHarness) -> Vec<Vec<u8>> {
    let bytes = harness
        .wfs
        .contents(Path::new("/fake/wal/raw.wal.ndjson"))
        .unwrap_or_default();
    String::from_utf8(bytes)
        .expect("WAL UTF-8")
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("RX")
                && row.get("source").and_then(PyValue::as_str) == Some("device")
        })
        .map(|row| {
            let payload = row
                .get("payload_b64")
                .and_then(PyValue::as_str)
                .expect("WAL RX payload_b64");
            a2b_base64_lenient(payload.as_bytes()).expect("WAL RX base64")
        })
        .collect()
}

#[test]
fn r2f4_bc16_closed_window_bytes_are_plain() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    assert_eq!(harness.rx.r2f4_human_state_for_test(), WINDOW_CLOSED);
    let mut rig = reader_rig(&harness);
    start(&rig);
    rig.steps
        .send(ReadStep::Bytes(b"A\r\nP".to_vec()))
        .expect("送入 RX bytes");
    assert_eq!(next_rx(&rig), b"A\r\nP");
    assert_eq!(rx_window(&harness, rx_start), b"A\r\nP");
    assert_eq!(rx_wal_payloads(&harness), [b"A\r\nP".to_vec()]);
    assert_eq!(harness.rx.r2f4_human_state_for_test(), WINDOW_CLOSED);
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_reader_timeout_before_deadline_keeps_window() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    let now = harness.clock.mono_ns();
    set_window(&harness, Some(now + 1));
    let (hook, idle) = idle_observer();
    harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    let mut rig = reader_rig(&harness);
    start(&rig);
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("送入 timeout");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("reader 已處理 D 前 TimedOut");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY
    );
    assert_eq!(harness.rx.total_bytes(), 0, "讀空不產生 RX");
    rig.steps
        .send(ReadStep::Bytes(b"abc".to_vec()))
        .expect("送入 secret bytes");
    assert_eq!(next_rx(&rig), b"***");
    assert_eq!(rx_window(&harness, rx_start), b"***");
    assert_eq!(rx_wal_payloads(&harness), [b"***".to_vec()]);
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY
    );
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_reader_deadline_timeout_releases_following_data() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    let now = harness.clock.mono_ns();
    set_window(&harness, Some(now));
    let (hook, idle) = idle_observer();
    harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    let mut rig = reader_rig(&harness);
    start(&rig);
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("送入 deadline timeout");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("reader 已處理 D 的 TimedOut");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_CLOSED,
        "D 時有效讀空必須先結算窗口"
    );
    assert_eq!(harness.rx.total_bytes(), 0);
    assert!(rx_wal_payloads(&harness).is_empty());
    assert!(
        rx_window(&harness, rx_start).is_empty(),
        "讀空結算不寫入 RxWindow"
    );
    assert!(rig.data.try_recv().is_err(), "讀空結算不發布 RX event");
    rig.steps
        .send(ReadStep::Bytes(b"A\r\nP".to_vec()))
        .expect("送入下一段 RX");
    assert_eq!(next_rx(&rig), b"A\r\nP");
    assert_eq!(rx_window(&harness, rx_start), b"A\r\nP");
    assert_eq!(rx_wal_payloads(&harness), [b"A\r\nP".to_vec()]);
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_late_echo_after_deadline_idle_is_plain() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    let now = harness.clock.mono_ns();
    set_window(&harness, Some(now));
    let (hook, idle) = idle_observer();
    harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    let mut rig = reader_rig(&harness);
    start(&rig);
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("送入 D 後有效空讀");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("窗口在有效空讀事件結算");
    assert_eq!(harness.rx.r2f4_human_state_for_test(), WINDOW_CLOSED);
    rig.steps
        .send(ReadStep::Bytes(b"abc\r\n".to_vec()))
        .expect("窗口結束後送入晚到 echo");
    assert_eq!(next_rx(&rig), b"abc\r\n");
    assert_eq!(rx_window(&harness, rx_start), b"abc\r\n");
    assert_eq!(rx_wal_payloads(&harness), [b"abc\r\n".to_vec()]);
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_reader_data_zero_releases_without_rx() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    let now = harness.clock.mono_ns();
    set_window(&harness, Some(now));
    harness.clock.advance(Duration::from_nanos(1));
    let (hook, idle) = idle_observer();
    harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    let mut rig = reader_rig(&harness);
    start(&rig);
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::Data(0)))
        .expect("送入 Data(0)");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("reader 已處理 D+1ns 的 Data(0)");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        (false, 0, 0, false),
        "Data(0) 結算不發布 RX"
    );
    assert_eq!(harness.rx.total_bytes(), 0);
    assert!(rx_wal_payloads(&harness).is_empty());
    assert_eq!(
        rig.sleep_requested
            .recv_timeout(Duration::from_secs(5))
            .expect("Data(0) 觸發 reader 的既有 idle sleep"),
        Duration::from_millis(200)
    );
    rig.sleep_release.send(()).expect("釋放注入時鐘 sleep");
    rig.steps
        .send(ReadStep::Bytes(b"A\r\nP".to_vec()))
        .expect("送入下一段 RX");
    assert_eq!(next_rx(&rig), b"A\r\nP");
    assert_eq!(harness.rx.total_bytes(), 4);
    assert_eq!(rx_window(&harness, rx_start), b"A\r\nP");
    assert_eq!(rx_wal_payloads(&harness), [b"A\r\nP".to_vec()]);
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_zero_timeout_drain_uses_deadline_idle_rule() {
    for (label, outcome) in [
        ("TimedOut", ReadOutcome::TimedOut),
        ("Data(0)", ReadOutcome::Data(0)),
    ] {
        let harness = CoreHarness::new(SHELL_PROFILE);
        let now = harness.clock.mono_ns();
        set_window(&harness, Some(now));
        if label == "Data(0)" {
            harness.clock.advance(Duration::from_nanos(1));
        }
        let (wake_tx, wake_rx) = bounded(1);
        harness.rx.r2f4_install_reader_drain_for_test(
            1,
            Arc::new(SignalingWaker { wake: wake_tx }) as Arc<dyn IoWaker>,
        );
        let mut rig = reader_rig(&harness);
        start(&rig);

        let (done_tx, done_rx) = bounded(1);
        let rx_for_request = Arc::clone(&harness.rx);
        let request = thread::spawn(move || {
            let drained = rx_for_request.r2f4_request_reader_drain_for_test(1, false);
            done_tx.send(drained).expect("回傳 drain 結果");
        });
        wake_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("drain request 已排入並喚醒 reader");
        rig.steps
            .send(ReadStep::Outcome(ReadOutcome::Woken))
            .expect("喚醒主 reader 以接收 drain request");
        rig.steps
            .send(ReadStep::Outcome(outcome))
            .expect("零期限 drain 回傳有效 idle outcome");
        assert!(
            done_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("reader 回覆 drain request"),
            "drain {label} 應成功完成"
        );
        request.join().expect("drain request thread 正常結束");
        assert_eq!(
            harness.rx.r2f4_human_state_for_test(),
            (false, 0, 0, false),
            "drain {label} 與主 reader 使用相同 deadline idle 判準"
        );
        assert_eq!(harness.rx.total_bytes(), 0);
        assert!(rx_wal_payloads(&harness).is_empty());

        rig.steps
            .send(ReadStep::Bytes(b"A\r\nP".to_vec()))
            .expect("idle settlement 後送入明文資料");
        assert_eq!(next_rx(&rig), b"A\r\nP", "drain {label} 後窗口已關閉");
        assert_eq!(rx_wal_payloads(&harness), [b"A\r\nP".to_vec()]);
        stop(&mut rig);
    }
}

#[test]
fn r2f4_bc16_buffered_echo_after_deadline_is_masked() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    let now = harness.clock.mono_ns();
    let deadline = now + FIVE_SECONDS_NS;
    set_window(&harness, Some(deadline));
    let mut rig = reader_rig_gated(&harness);
    start(&rig); // 正式 reader 已進入 read 並停在 gate，尚未取得任何結果。

    // D 之前把 echo 排入輸入；reader 停在 gate，取不到它，也不會取得任何讀空結果。
    assert!(harness.clock.mono_ns() < deadline, "排入時尚未到 D");
    rig.steps
        .send(ReadStep::Bytes(b"abc\r\nP".to_vec()))
        .expect("D 前排入 echo");
    assert_eq!(rig.steps.len(), 1, "echo 排在輸入佇列，reader 尚未讀取");
    assert_eq!(harness.rx.total_bytes(), 0);

    // 時鐘推到 D+6s，窗口狀態不因時間本身改變；之後才放行 reader。
    harness
        .clock
        .advance(Duration::from_nanos(FIVE_SECONDS_NS) + Duration::from_secs(6));
    assert_eq!(harness.clock.mono_ns(), deadline + 6_000_000_000);
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY
    );
    assert_eq!(rig.steps.len(), 1, "放行前 echo 仍在佇列");
    rig.gate_release.send(()).expect("放行 reader");

    assert_eq!(next_rx(&rig), b"***\r\nP");
    assert!(
        !rig.gate_armed.load(Ordering::SeqCst),
        "reader 確實經過 gate 才讀到資料"
    );
    assert_eq!(harness.rx.r2f4_human_state_for_test(), WINDOW_CLOSED);
    assert_eq!(rx_window(&harness, rx_start), b"***\r\nP");
    assert_eq!(rx_wal_payloads(&harness), [b"***\r\nP".to_vec()]);
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_reader_data_return_pause_keeps_mask() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    let now = harness.clock.mono_ns();
    let deadline = now + FIVE_SECONDS_NS;
    set_window(&harness, Some(deadline));
    let (entered_tx, entered_rx) = bounded(1);
    let (release_tx, release_rx) = bounded(1);
    let before_mask: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = entered_tx.send(());
        // 測試決定性（二）T3：刻意扣住產品執行緒，宣告為 stall（放行之前不計入靜止）。
        sw_pal::fakes::settle::stall_recv("bc16_window 測試鉤子停住", &release_rx)
            .expect("測試釋放 read-return / mask 間 barrier");
    });
    let mut rig = reader_rig_with_pre_mask_hook(&harness, Some(before_mask));
    start(&rig);
    rig.steps
        .send(ReadStep::Bytes(b"abc".to_vec()))
        .expect("reader 取得非空資料");
    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("資料已 read-return 且停在遮罩前");
    assert!(harness.clock.mono_ns() < deadline, "read 返回時尚未到 D");
    harness.clock.advance(Duration::from_secs(6));
    assert!(harness.clock.mono_ns() > deadline, "遮罩前已越過 D");
    release_tx.send(()).expect("釋放遮罩前 barrier");

    assert_eq!(next_rx(&rig), b"***");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY
    );
    assert_eq!(rx_window(&harness, rx_start), b"***");
    assert_eq!(rx_wal_payloads(&harness), [b"***".to_vec()]);
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_reader_nonempty_after_deadline_stays_masked() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    let now = harness.clock.mono_ns();
    set_window(&harness, Some(now));
    harness.clock.advance(Duration::from_nanos(1));
    let mut rig = reader_rig(&harness);
    start(&rig);
    rig.steps
        .send(ReadStep::Bytes(b"Access granted".to_vec()))
        .expect("送入 deadline 後非空資料");
    assert_eq!(next_rx(&rig), b"**************");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY,
        "非空資料本身不結束窗口"
    );
    assert_eq!(rx_window(&harness, rx_start), b"**************");
    assert_eq!(rx_wal_payloads(&harness), [b"**************".to_vec()]);
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_reader_woken_does_not_settle() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    let now = harness.clock.mono_ns();
    set_window(&harness, Some(now));
    harness.clock.advance(Duration::from_nanos(1));
    let mut rig = reader_rig(&harness);
    start(&rig);
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::Woken))
        .expect("送入 Woken");
    rig.entered
        .recv_timeout(Duration::from_secs(5))
        .expect("Woken 後主 reader 回到下一次 read，且未結算窗口");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY
    );
    assert_eq!(harness.rx.total_bytes(), 0);
    rig.steps
        .send(ReadStep::Bytes(b"abc\r\nP".to_vec()))
        .expect("Woken 後送入積壓 RX");
    assert_eq!(next_rx(&rig), b"***\r\nP");
    assert_eq!(harness.rx.r2f4_human_state_for_test(), WINDOW_CLOSED);
    assert_eq!(rx_window(&harness, rx_start), b"***\r\nP");
    assert_eq!(rx_wal_payloads(&harness), [b"***\r\nP".to_vec()]);
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_open_input_idle_does_not_release() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    let now = harness.clock.mono_ns();
    harness
        .rx
        .r2f4_set_human_window_for_test(now, None, true, 0);
    let mut rig = reader_rig(&harness);
    start(&rig);

    // 先推進 60 秒，再讓 reader 取得空讀：時間與讀空都不結束尚未確認行尾的輸入。
    harness.clock.advance(Duration::from_secs(60));
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::Data(0)))
        .expect("送入 input-open Data(0)");
    assert_eq!(
        rig.sleep_requested
            .recv_timeout(Duration::from_secs(5))
            .expect("Data(0) 已處理並進入既有 idle sleep"),
        Duration::from_millis(200)
    );
    assert_eq!(harness.rx.r2f4_human_state_for_test(), (true, 1, 0, false));
    assert_eq!(harness.rx.total_bytes(), 0);
    rig.sleep_release.send(()).expect("釋放 reader sleep");
    wait_next_read(&rig, "Data(0) 之後 reader 進入下一次 read");
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("送入 input-open TimedOut");
    wait_next_read(&rig, "TimedOut 之後 reader 進入下一次 read");
    assert_eq!(harness.rx.r2f4_human_state_for_test(), (true, 1, 0, false));
    rig.steps
        .send(ReadStep::Bytes(b"abc".to_vec()))
        .expect("送入尚未確認行尾的資料");
    assert_eq!(next_rx(&rig), b"***");
    assert_eq!(harness.rx.r2f4_human_state_for_test(), (true, 1, 0, false));
    assert_eq!(rx_window(&harness, rx_start), b"***");
    assert_eq!(rx_wal_payloads(&harness), [b"***".to_vec()]);
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_early_prompt_survives_idle_and_clock_advance() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let now = harness.clock.mono_ns();
    harness
        .rx
        .r2f4_set_human_window_for_test(now, None, true, 0);
    let rx_start = harness.rx.snapshot_len();
    let mut rig = reader_rig(&harness);
    start(&rig);
    rig.steps
        .send(ReadStep::Bytes(b"abc\r\nroot@t:/# ".to_vec()))
        .expect("writer 尚未回報時送入 echo 與 prompt");
    assert_eq!(next_rx(&rig), b"***\r\n**********");
    assert_eq!(
        harness.rx.text_from(rx_start).as_bytes(),
        b"***\r\nroot@t:/# ",
        "prompt 原文只留在內部 RxWindow"
    );

    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        (true, 1, 0, true),
        "writer 未回報：InputOpen、prompt 已辨識"
    );
    harness.clock.advance(Duration::from_secs(60));
    let (hook, idle) = idle_observer();
    harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("writer 回報前送入 idle outcome");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("reader 已處理 writer 回報前的讀空");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        (true, 1, 0, true),
        "時鐘前進與讀空都不結束輸入保護，也不撤回 prompt 證據"
    );
    assert_eq!(
        harness.rx.text_from(rx_start).as_bytes(),
        b"***\r\nroot@t:/# ",
        "讀空不重播、不改寫內部 RxWindow"
    );
    rig.steps
        .send(ReadStep::Bytes(b"NEXT-PLAIN".to_vec()))
        .expect("確認 idle 不撤回已發布的 prompt 證據");
    assert_eq!(next_rx(&rig), b"**********", "InputOpen 仍遮罩外部輸出");
    assert_eq!(
        harness.rx.text_from(rx_start).as_bytes(),
        b"***\r\nroot@t:/# **********",
        "idle 不重播 RX，也不清除內部 prompt"
    );
    assert_eq!(
        rx_wal_payloads(&harness),
        [b"***\r\n**********".to_vec(), b"**********".to_vec()]
    );
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_continuous_rx_crosses_time_and_byte_budgets() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    let now = harness.clock.mono_ns();
    set_window(&harness, Some(now + FIVE_SECONDS_NS));
    let mut rig = reader_rig(&harness);
    start(&rig);

    let mut total = 0usize;
    for index in 0..9 {
        let len = if index == 8 { 6_144 } else { 8_192 };
        let bytes = vec![b'Z'; len];
        rig.steps
            .send(ReadStep::Bytes(bytes.clone()))
            .expect("送入持續 RX chunk");
        assert_eq!(next_rx(&rig), vec![b'*'; len]);
        total += len;
        assert_eq!(
            harness.rx.r2f4_human_state_for_test(),
            WINDOW_AWAIT_BOUNDARY,
            "第 {index} 段之後窗口仍等待邊界"
        );
        if index != 8 {
            rig.entered
                .recv_timeout(Duration::from_secs(5))
                .expect("正式 reader 已進入下一次 read，期間沒有空結果");
        }
        harness.clock.advance(Duration::from_secs(4));
    }
    assert_eq!(total, 70 * 1024);
    assert_eq!(
        harness.clock.mono_ns(),
        now + 36_000_000_000,
        "連續資料期間時鐘累進 36 秒（越過 D 與 30 秒）"
    );
    assert_eq!(rx_wal_payloads(&harness).concat(), vec![b'*'; 70 * 1024]);
    assert_eq!(rx_window(&harness, rx_start), vec![b'*'; 70 * 1024]);

    let (hook, idle) = idle_observer();
    harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("D 後排入有效 read-empty");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("D 後有效讀空已由主 reader 處理");
    assert_eq!(harness.rx.r2f4_human_state_for_test(), (false, 0, 0, false));
    rig.steps
        .send(ReadStep::Bytes(b"A".to_vec()))
        .expect("read-empty 結算後送入明文");
    assert_eq!(next_rx(&rig), b"A");
    assert_eq!(
        rx_wal_payloads(&harness).concat(),
        [vec![b'*'; 70 * 1024], b"A".to_vec()].concat()
    );
    assert_eq!(
        rx_window(&harness, rx_start),
        [vec![b'*'; 70 * 1024], b"A".to_vec()].concat()
    );
    assert_eq!(harness.rx.r2f4_human_state_for_test(), WINDOW_CLOSED);
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_stale_idle_cannot_close_new_window() {
    for reset_deadline_only in [false, true] {
        let harness = CoreHarness::new(SHELL_PROFILE);
        let initial_now = harness.clock.mono_ns();
        let initial_deadline = initial_now;
        set_window(&harness, Some(initial_deadline));
        let mut rig = reader_rig(&harness);
        start(&rig); // 此 read 已取得舊窗口 token，現在由測試控制其結果。

        let new_now = harness.clock.mono_ns();
        let new_deadline = new_now + 5_000_000_000;
        if reset_deadline_only {
            harness
                .rx
                .r2f4_set_human_deadline_for_test(new_now, new_deadline);
        } else {
            set_window(&harness, Some(new_deadline));
        }
        harness.clock.advance(Duration::from_secs(6));
        rig.steps
            .send(ReadStep::Outcome(ReadOutcome::TimedOut))
            .expect("新期限已到後回傳舊 read 的 idle outcome");
        rig.entered
            .recv_timeout(Duration::from_secs(5))
            .expect("舊 token 被 reader 拒絕後進入下一次 read");
        assert_eq!(
            harness.rx.r2f4_human_state_for_test(),
            (false, 0, 1, false),
            "舊空結果不得結算已到期的新窗口／期限版本"
        );
        rig.steps
            .send(ReadStep::Bytes(b"abc".to_vec()))
            .expect("舊空結果後的新窗口資料仍須遮罩");

        assert_eq!(next_rx(&rig), b"***");
        assert_eq!(rx_wal_payloads(&harness), [b"***".to_vec()]);

        let (hook, idle) = idle_observer();
        harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
        rig.steps
            .send(ReadStep::Outcome(ReadOutcome::TimedOut))
            .expect("以新 read token 提交有效空結果");
        idle.recv_timeout(Duration::from_secs(5))
            .expect("新 token 的有效空結果結算窗口");
        assert_eq!(
            harness.rx.r2f4_human_state_for_test(),
            (false, 0, 0, false),
            "新 token 的有效空結果關閉新窗口"
        );
        rig.steps
            .send(ReadStep::Bytes(b"A".to_vec()))
            .expect("有效空結果後的資料應為明文");
        assert_eq!(next_rx(&rig), b"A");
        assert_eq!(rx_wal_payloads(&harness), [b"***".to_vec(), b"A".to_vec()]);
        stop(&mut rig);
    }
}

#[test]
fn r2f4_bc16_terminal_outcomes_do_not_settle_idle() {
    let eof_harness = CoreHarness::new(SHELL_PROFILE);
    let now = eof_harness.clock.mono_ns();
    set_window(&eof_harness, Some(now));
    let mut eof_rig = reader_rig(&eof_harness);
    start(&eof_rig);
    eof_rig
        .steps
        .send(ReadStep::Outcome(ReadOutcome::Eof))
        .expect("送入 EOF");
    assert_eq!(
        eof_rig
            .sleep_requested
            .recv_timeout(Duration::from_secs(5))
            .expect("EOF 路徑保留既有 IO poll sleep"),
        Duration::from_millis(200)
    );
    assert_eq!(
        eof_harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY,
        "EOF 已處理、reader 尚未結束：EOF 不當成讀空結算，窗口仍待結算"
    );
    eof_rig.stop.store(true, Ordering::Release);
    eof_rig.sleep_release.send(()).expect("釋放注入時鐘 sleep");
    let eof_exit = eof_rig
        .worker
        .take()
        .unwrap()
        .join()
        .expect("EOF reader 結束");
    assert!(eof_exit.error.is_none());
    assert_eq!(
        eof_harness.rx.r2f4_human_state_for_test(),
        (false, 0, 0, false),
        "EOF 後沿用 reader exit cleanup 關閉窗口"
    );
    assert_eq!(eof_harness.rx.total_bytes(), 0);
    assert!(rx_wal_payloads(&eof_harness).is_empty());

    let error_harness = CoreHarness::new(SHELL_PROFILE);
    let now = error_harness.clock.mono_ns();
    set_window(&error_harness, Some(now));
    let mut error_rig = reader_rig(&error_harness);
    start(&error_rig);
    error_rig
        .steps
        .send(ReadStep::Error(ReadError::Read(PalError::plain(
            PalErrorKind::Io,
            "scripted read failure",
        ))))
        .expect("送入 serial read error");
    let error_exit = error_rig
        .worker
        .take()
        .unwrap()
        .join()
        .expect("error reader 結束");
    assert_eq!(
        error_exit
            .error
            .as_ref()
            .map(|error| error.py_message.as_str()),
        Some("scripted read failure")
    );
    assert_eq!(
        error_harness.rx.r2f4_human_state_for_test(),
        (false, 0, 0, false),
        "read error 後沿用 reader exit cleanup 關閉窗口"
    );
    assert_eq!(error_harness.rx.total_bytes(), 0);
    assert!(rx_wal_payloads(&error_harness).is_empty());
}

#[test]
fn r2f4_bc16_stop_does_not_settle_idle() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let now = harness.clock.mono_ns();
    set_window(&harness, Some(now));
    let mut rig = reader_rig(&harness);
    start(&rig);
    stop(&mut rig);

    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        (false, 0, 0, false),
        "stop 沿用 reader exit cleanup 關閉窗口，且不發布 RX"
    );
    assert_eq!(harness.rx.total_bytes(), 0);
    assert!(rx_wal_payloads(&harness).is_empty());
}

#[test]
fn r2f4_bc16_drain_empty_preserves_resync_budget_until_deadline() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let now = harness.clock.mono_ns();
    let deadline = now;
    set_resync_window(&harness, deadline);
    let (wake_tx, wake_rx) = bounded(1);
    harness.rx.r2f4_install_reader_drain_for_test(
        1,
        Arc::new(SignalingWaker { wake: wake_tx }) as Arc<dyn IoWaker>,
    );
    let mut rig = reader_rig(&harness);
    start(&rig);

    let (done_tx, done_rx) = bounded(1);
    let rx_for_request = Arc::clone(&harness.rx);
    let request = thread::spawn(move || {
        let drained = rx_for_request.r2f4_request_reader_drain_for_test(1, false);
        done_tx.send(drained).expect("回傳 resync drain 結果");
    });
    wake_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("resync drain request 已排入並喚醒 reader");
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::Woken))
        .expect("喚醒主 reader 以接收 drain request");
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("resync drain 回傳有效 idle outcome");
    assert!(done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("drain 完成"));
    request
        .join()
        .expect("resync drain request thread 正常結束");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        (false, 0, 0, false),
        "deadline idle 結算整個窗口，不消耗虛構 RX 行尾"
    );
    assert_eq!(harness.rx.total_bytes(), 0);
    assert!(rx_wal_payloads(&harness).is_empty());

    rig.steps
        .send(ReadStep::Bytes(b"A\r\n".to_vec()))
        .expect("resync idle 後送入明文行");
    assert_eq!(next_rx(&rig), b"A\r\n");
    assert_eq!(rx_wal_payloads(&harness), [b"A\r\n".to_vec()]);
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_wall_forward_jump_before_deadline_keeps_mask() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let mono_start = harness.clock.mono_ns();
    set_window(&harness, Some(mono_start + 5_000_000_000));
    harness.clock.advance(Duration::from_nanos(4_999_999_999));
    let mono = harness.clock.mono_ns();
    harness
        .clock
        .set_wall_us(harness.clock.wall_unix_us() + 100 * 365 * 24 * 60 * 60 * 1_000_000);
    assert_eq!(harness.clock.mono_ns(), mono, "wall 前跳不得改變 mono");

    let (hook, idle) = idle_observer();
    harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    let mut rig = reader_rig(&harness);
    start(&rig);
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("wall 前跳、mono=D−1ns 時回傳有效空結果");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("reader 處理 wall 前跳後的 D−1ns 空結果");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY
    );
    assert_eq!(harness.rx.total_bytes(), 0, "讀空不產生 RX");
    rig.steps
        .send(ReadStep::Bytes(b"abc".to_vec()))
        .expect("wall 前跳後、mono 未到 D 的資料仍須遮罩");
    assert_eq!(next_rx(&rig), b"***");
    assert_eq!(harness.rx.text_from(0).as_bytes(), b"***");
    assert_eq!(rx_wal_payloads(&harness), [b"***".to_vec()]);
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_wall_backward_jump_before_deadline_keeps_mask() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let mono_start = harness.clock.mono_ns();
    set_window(&harness, Some(mono_start + 5_000_000_000));
    harness.clock.advance(Duration::from_nanos(4_999_999_999));
    let mono = harness.clock.mono_ns();
    harness
        .clock
        .set_wall_us(harness.clock.wall_unix_us() - 100 * 365 * 24 * 60 * 60 * 1_000_000);
    assert_eq!(harness.clock.mono_ns(), mono, "wall 倒退不得改變 mono");

    let (hook, idle) = idle_observer();
    harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    let mut rig = reader_rig(&harness);
    start(&rig);
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("wall 倒退、mono=D−1ns 時回傳有效空結果");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("reader 處理 wall 倒退後的 D−1ns 空結果");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY
    );
    assert_eq!(harness.rx.total_bytes(), 0, "讀空不產生 RX");
    rig.steps
        .send(ReadStep::Bytes(b"abc".to_vec()))
        .expect("wall 倒退後、mono 未到 D 的資料仍須遮罩");
    assert_eq!(next_rx(&rig), b"***");
    assert_eq!(harness.rx.text_from(0).as_bytes(), b"***");
    assert_eq!(rx_wal_payloads(&harness), [b"***".to_vec()]);
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_wall_forward_jump_at_deadline_allows_idle_settlement() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let mono_start = harness.clock.mono_ns();
    set_window(&harness, Some(mono_start + 5_000_000_000));
    harness.clock.advance(Duration::from_secs(5));
    let mono = harness.clock.mono_ns();
    harness
        .clock
        .set_wall_us(harness.clock.wall_unix_us() + 100 * 365 * 24 * 60 * 60 * 1_000_000);
    assert_eq!(harness.clock.mono_ns(), mono, "wall 前跳不得改變 mono");

    let (hook, idle) = idle_observer();
    harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    let mut rig = reader_rig(&harness);
    start(&rig);
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("wall 前跳、mono=D 時回傳有效空結果");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("reader 在 mono=D 結算 wall 前跳後的空結果");
    assert_eq!(harness.rx.r2f4_human_state_for_test(), WINDOW_CLOSED);
    assert!(rx_wal_payloads(&harness).is_empty(), "讀空不產生 WAL RX");
    assert_eq!(harness.rx.total_bytes(), 0, "讀空不產生 RX");
    rig.steps
        .send(ReadStep::Bytes(b"A".to_vec()))
        .expect("wall 前跳後、mono 已到 D 的下一段資料為明文");
    assert_eq!(next_rx(&rig), b"A");
    assert_eq!(harness.rx.text_from(0).as_bytes(), b"A");
    assert_eq!(rx_wal_payloads(&harness), [b"A".to_vec()]);
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_wall_backward_jump_at_deadline_allows_idle_settlement() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let mono_start = harness.clock.mono_ns();
    set_window(&harness, Some(mono_start + 5_000_000_000));
    harness.clock.advance(Duration::from_secs(5));
    let mono = harness.clock.mono_ns();
    harness
        .clock
        .set_wall_us(harness.clock.wall_unix_us() - 100 * 365 * 24 * 60 * 60 * 1_000_000);
    assert_eq!(harness.clock.mono_ns(), mono, "wall 倒退不得改變 mono");

    let (hook, idle) = idle_observer();
    harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    let mut rig = reader_rig(&harness);
    start(&rig);
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("wall 倒退、mono=D 時回傳有效空結果");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("reader 在 mono=D 結算 wall 倒退後的空結果");
    assert_eq!(harness.rx.r2f4_human_state_for_test(), WINDOW_CLOSED);
    assert!(rx_wal_payloads(&harness).is_empty(), "讀空不產生 WAL RX");
    assert_eq!(harness.rx.total_bytes(), 0, "讀空不產生 RX");
    rig.steps
        .send(ReadStep::Bytes(b"A".to_vec()))
        .expect("wall 倒退後、mono 已到 D 的下一段資料為明文");
    assert_eq!(next_rx(&rig), b"A");
    assert_eq!(harness.rx.text_from(0).as_bytes(), b"A");
    assert_eq!(rx_wal_payloads(&harness), [b"A".to_vec()]);
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_reader_idle_settles_unmatched_prompt_candidate_without_republication() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    harness
        .rx
        .r2f4_set_human_window_for_test(harness.clock.mono_ns(), None, true, 0);
    let mut rig = reader_rig(&harness);
    start(&rig);
    rig.steps
        .send(ReadStep::Bytes(b"\rroot@t:/#".to_vec()))
        .expect("InputOpen 期間送入早到行尾與未命中的 prompt candidate");
    assert_eq!(
        next_rx(&rig),
        b"\r*********",
        "candidate 外部 bytes 只發布一次遮罩"
    );
    rig.entered
        .recv_timeout(Duration::from_secs(5))
        .expect("正式 reader 已完成候選資料處理並進入下一次 read");
    assert_eq!(harness.rx.text_from(rx_start).as_bytes(), b"\r");
    assert_eq!(rx_wal_payloads(&harness), [b"\r*********".to_vec()]);

    let finish_now = harness.clock.mono_ns();
    harness.rx.r2f4_finish_human_line_for_test(finish_now);
    assert_eq!(harness.rx.r2f4_human_state_for_test(), (false, 0, 1, false));
    harness.clock.advance(Duration::from_secs(6));
    let (hook, idle) = idle_observer();
    harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::Woken))
        .expect("舊 read generation 收到 Woken，不得結算窗口");
    rig.entered
        .recv_timeout(Duration::from_secs(5))
        .expect("Woken 後主 reader 以新窗口 token 開始下一次 read");
    assert_eq!(harness.rx.r2f4_human_state_for_test(), (false, 0, 1, false));
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("deadline 後以新 token 的有效空結果結算窗口");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("主 reader 完成 idle settlement 後送出事件");

    assert_eq!(harness.rx.r2f4_human_state_for_test(), (false, 0, 0, false));
    assert_eq!(
        harness.rx.text_from(rx_start).as_bytes(),
        b"\r*********",
        "未命中 candidate 以精確遮罩補入 RxWindow"
    );
    assert_eq!(harness.rx.total_bytes(), 10);
    assert_eq!(rx_wal_payloads(&harness), [b"\r*********".to_vec()]);
    assert!(rig.data.try_recv().is_err(), "idle 不重播已發布 RX");
    stop(&mut rig);
}

#[test]
fn r2f4_bc16_reader_idle_does_not_disarm_login_matcher_prefix() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    let now = harness.clock.mono_ns();
    set_window(&harness, Some(now));
    let _guard = harness.rx.arm_secret_echo(b"secret");
    let (hook, idle) = idle_observer();
    harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    let mut rig = reader_rig(&harness);
    start(&rig);

    rig.steps
        .send(ReadStep::Bytes(b"sec".to_vec()))
        .expect("auto-login matcher 收到未決 secret prefix");
    rig.entered
        .recv_timeout(Duration::from_secs(5))
        .expect("正式 reader 已處理 secret prefix 並進入下一次 read");
    assert_eq!(harness.rx.issue311_test_pending_secret_echo_len(), 3);
    assert_eq!(harness.rx.r2f4_human_state_for_test(), (false, 0, 1, false));
    assert!(harness.rx.text_from(rx_start).is_empty());
    assert!(rx_wal_payloads(&harness).is_empty());

    harness.clock.advance(Duration::from_nanos(1));
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("D 後 human idle settlement");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("正式 reader 完成 human idle settlement");
    assert_eq!(harness.rx.r2f4_human_state_for_test(), (false, 0, 0, false));
    assert_eq!(harness.rx.issue311_test_pending_secret_echo_len(), 3);
    assert!(
        harness.rx.text_from(rx_start).is_empty(),
        "idle 不發布 auto-login prefix"
    );
    assert!(rx_wal_payloads(&harness).is_empty(), "idle 不新增 WAL RX");
    assert!(rig.data.try_recv().is_err(), "idle 不發布外部 RX event");

    rig.steps
        .send(ReadStep::Bytes(b"ret".to_vec()))
        .expect("auto-login secret 後綴完成原有 matcher");
    assert_eq!(next_rx(&rig), b"***");
    assert_eq!(next_rx(&rig), b"***");
    assert_eq!(harness.rx.issue311_test_pending_secret_echo_len(), 0);
    assert_eq!(harness.rx.text_from(rx_start).as_bytes(), b"******");
    assert_eq!(
        rx_wal_payloads(&harness),
        [b"***".to_vec(), b"***".to_vec()]
    );
    stop(&mut rig);
}

/// 以零期限 drain request 驅動 reader：先喚醒主 reader，再依序餵給 drain 迴圈 `outcomes`。
/// 回傳 drain 是否成功完成。
fn run_drain(
    harness: &CoreHarness,
    rig: &ReaderRig,
    wake_rx: &Receiver<()>,
    outcomes: Vec<ReadStep>,
) -> bool {
    let (done_tx, done_rx) = bounded(1);
    let rx_for_request = Arc::clone(&harness.rx);
    let request = thread::spawn(move || {
        let drained = rx_for_request.r2f4_request_reader_drain_for_test(1, false);
        done_tx.send(drained).expect("回傳 drain 結果");
    });
    wake_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("drain request 已排入並喚醒 reader");
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::Woken))
        .expect("喚醒主 reader 以接收 drain request");
    for outcome in outcomes {
        rig.steps.send(outcome).expect("送入 drain 迴圈的讀取結果");
    }
    let drained = done_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("reader 回覆 drain request");
    request.join().expect("drain request thread 正常結束");
    drained
}

fn install_drain(harness: &CoreHarness) -> Receiver<()> {
    let (wake_tx, wake_rx) = bounded(1);
    harness.rx.r2f4_install_reader_drain_for_test(
        1,
        Arc::new(SignalingWaker { wake: wake_tx }) as Arc<dyn IoWaker>,
    );
    wake_rx
}

/// C02b：前一行的門檻已過、下一筆 secret 寫出仍在途（InputOpen）。時間與讀空都不得結算前一行留下的保護。
#[test]
fn r2f4_bc16_open_input_with_expired_deadline_ignores_idle() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    let now = harness.clock.mono_ns();
    // 前一行已確認行尾（待遮一行、門檻 D=now），下一筆輸入的寫出尚未回報。
    harness
        .rx
        .r2f4_set_human_window_for_test(now, Some(now), true, 1);
    assert_eq!(harness.rx.r2f4_human_state_for_test(), (true, 1, 1, false));
    harness.clock.advance(Duration::from_secs(60));

    let (hook, idle) = idle_observer();
    harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    let wake_rx = install_drain(&harness);
    let mut rig = reader_rig(&harness);
    start(&rig);

    // 主 reader 的 TimedOut。
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("送入 InputOpen 期間、門檻已過的 TimedOut");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("reader 已處理 TimedOut");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        (true, 1, 1, false),
        "寫出在途時，門檻已過的讀空不結算窗口"
    );

    // 零期限 drain 的 Data(0)：同一判準。
    assert!(run_drain(
        &harness,
        &rig,
        &wake_rx,
        vec![ReadStep::Outcome(ReadOutcome::Data(0))]
    ));
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        (true, 1, 1, false),
        "寫出在途時，drain 的讀空也不結算窗口"
    );
    assert_eq!(harness.rx.total_bytes(), 0);
    assert!(rx_wal_payloads(&harness).is_empty());

    rig.steps
        .send(ReadStep::Bytes(b"abc".to_vec()))
        .expect("送入仍受保護的資料");
    assert_eq!(next_rx(&rig), b"***");
    assert_eq!(harness.rx.r2f4_human_state_for_test(), (true, 1, 1, false));
    assert_eq!(rx_window(&harness, rx_start), b"***");
    assert_eq!(rx_wal_payloads(&harness), [b"***".to_vec()]);
    stop(&mut rig);
}

/// C03a～C03e：門檻前，正式 reader 讀到的 RX 行尾結束窗口；CR／LF 原樣保留，CRLF 只算一個行尾。
#[test]
fn r2f4_bc16_reader_newline_ends_window_before_deadline() {
    type Step = (&'static [u8], &'static [u8], (bool, usize, u32, bool));
    let cases: Vec<(&str, u32, Vec<Step>)> = vec![
        ("C03a CR", 1, vec![(b"abc\r", b"***\r", WINDOW_CLOSED)]),
        ("C03b LF", 1, vec![(b"abc\n", b"***\n", WINDOW_CLOSED)]),
        (
            "C03c 同一 read 的 CRLF",
            1,
            vec![(b"abc\r\nP", b"***\r\nP", WINDOW_CLOSED)],
        ),
        (
            "C03d 跨 read 的 CRLF",
            1,
            vec![
                (b"abc\r", b"***\r", WINDOW_CLOSED),
                (b"\nP", b"\nP", WINDOW_CLOSED),
            ],
        ),
        (
            // 待遮兩行時才看得出 LF 有沒有被多算一行：若 `\r` 之後跨 read 的 `\n` 又消耗一行，first 會變明文。
            "C03e 待遮兩行、CRLF 都跨 read",
            2,
            vec![
                (b"abc\r", b"***\r", WINDOW_AWAIT_BOUNDARY),
                (b"\nfirst\r", b"\n*****\r", WINDOW_CLOSED),
                (b"\nsecond\r\n", b"\nsecond\r\n", WINDOW_CLOSED),
            ],
        ),
    ];
    for (label, pending, steps) in cases {
        let harness = CoreHarness::new(SHELL_PROFILE);
        let rx_start = harness.rx.snapshot_len();
        let now = harness.clock.mono_ns();
        harness
            .rx
            .r2f4_set_human_window_for_test(now, Some(now + FIVE_SECONDS_NS), false, pending);
        let mut rig = reader_rig(&harness);
        start(&rig);
        let mut expected_all: Vec<Vec<u8>> = Vec::new();
        for (index, (raw, expected, state)) in steps.iter().enumerate() {
            rig.steps
                .send(ReadStep::Bytes(raw.to_vec()))
                .expect("送入 RX");
            assert_eq!(
                next_rx(&rig),
                *expected,
                "{label} 第 {index} 段的外部 bytes"
            );
            assert_eq!(
                harness.rx.r2f4_human_state_for_test(),
                *state,
                "{label} 第 {index} 段之後的窗口狀態"
            );
            expected_all.push(expected.to_vec());
        }
        assert_eq!(harness.clock.mono_ns(), now, "{label} 全程在門檻之前");
        assert_eq!(
            rx_window(&harness, rx_start),
            expected_all.concat(),
            "{label} 的內部 RxWindow"
        );
        assert_eq!(
            rx_wal_payloads(&harness),
            expected_all,
            "{label} 的 WAL RX 逐筆"
        );
        stop(&mut rig);
    }
}

/// C10b／C19e：零期限 drain 迴圈遇到 Woken 與 EOF 都不算讀空，不結算已過門檻的窗口。
#[test]
fn r2f4_bc16_drain_woken_and_eof_do_not_settle_idle() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    let now = harness.clock.mono_ns();
    set_window(&harness, Some(now));
    harness.clock.advance(Duration::from_nanos(1));
    let wake_rx = install_drain(&harness);
    let mut rig = reader_rig(&harness);
    start(&rig);

    // drain 迴圈：Woken（繼續讀）→ EOF（結束 drain）。
    assert!(
        run_drain(
            &harness,
            &rig,
            &wake_rx,
            vec![
                ReadStep::Outcome(ReadOutcome::Woken),
                ReadStep::Outcome(ReadOutcome::Eof),
            ]
        ),
        "EOF 結束 drain 並回報完成"
    );
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY,
        "drain 的 Woken 與 EOF 都不是讀空證據"
    );
    assert_eq!(harness.rx.total_bytes(), 0);
    assert!(rx_wal_payloads(&harness).is_empty());

    // drain 迴圈：Woken → 積壓資料 → TimedOut。資料先遮罩並由行尾結束窗口。
    assert!(run_drain(
        &harness,
        &rig,
        &wake_rx,
        vec![
            ReadStep::Outcome(ReadOutcome::Woken),
            ReadStep::Bytes(b"abc\r\nP".to_vec()),
            ReadStep::Outcome(ReadOutcome::TimedOut),
        ]
    ));
    assert_eq!(next_rx(&rig), b"***\r\nP");
    assert_eq!(harness.rx.r2f4_human_state_for_test(), WINDOW_CLOSED);
    assert_eq!(rx_window(&harness, rx_start), b"***\r\nP");
    assert_eq!(rx_wal_payloads(&harness), [b"***\r\nP".to_vec()]);
    stop(&mut rig);
}

/// C11c：零期限 drain 在門檻前讀空，與主 reader 相同，不結算窗口；到門檻後的 drain 讀空才結算。
#[test]
fn r2f4_bc16_zero_timeout_drain_before_deadline_keeps_window() {
    for label in ["TimedOut", "Data(0)"] {
        let outcome = || {
            if label == "TimedOut" {
                ReadOutcome::TimedOut
            } else {
                ReadOutcome::Data(0)
            }
        };
        let harness = CoreHarness::new(SHELL_PROFILE);
        let rx_start = harness.rx.snapshot_len();
        let now = harness.clock.mono_ns();
        set_window(&harness, Some(now + 1)); // 現在是 D−1ns
        let wake_rx = install_drain(&harness);
        let mut rig = reader_rig(&harness);
        start(&rig);

        assert!(run_drain(
            &harness,
            &rig,
            &wake_rx,
            vec![ReadStep::Outcome(outcome())]
        ));
        assert_eq!(
            harness.rx.r2f4_human_state_for_test(),
            WINDOW_AWAIT_BOUNDARY,
            "drain {label} 在 D−1ns 不結算窗口"
        );
        assert_eq!(harness.rx.total_bytes(), 0);

        rig.steps
            .send(ReadStep::Bytes(b"abc".to_vec()))
            .expect("門檻前的資料仍須遮罩");
        assert_eq!(next_rx(&rig), b"***", "drain {label} 之後窗口仍有效");

        // 同一個窗口到 D 之後，drain 的讀空才結算。
        harness.clock.advance(Duration::from_nanos(1));
        assert!(run_drain(
            &harness,
            &rig,
            &wake_rx,
            vec![ReadStep::Outcome(outcome())]
        ));
        assert_eq!(
            harness.rx.r2f4_human_state_for_test(),
            WINDOW_CLOSED,
            "drain {label} 在 D 結算窗口"
        );
        rig.steps
            .send(ReadStep::Bytes(b"A".to_vec()))
            .expect("結算後的資料為明文");
        assert_eq!(next_rx(&rig), b"A");
        assert_eq!(rx_window(&harness, rx_start), b"***A");
        assert_eq!(rx_wal_payloads(&harness), [b"***".to_vec(), b"A".to_vec()]);
        stop(&mut rig);
    }
}

/// C05e：門檻由「確認輸入行尾」的時刻起算，數值是 5 秒。正式的行尾完成函式設定門檻後，
/// D−1ns 的讀空不結算、D 的讀空結算；窗口開啟到行尾確認之間經過的時間不算在內。
#[test]
fn r2f4_bc16_finished_line_sets_five_second_idle_threshold() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    let opened = harness.clock.mono_ns();
    harness
        .rx
        .r2f4_set_human_window_for_test(opened, None, true, 0);
    assert_eq!(harness.rx.r2f4_human_state_for_test(), (true, 1, 0, false));

    // 寫出花了 3 秒才確認行尾；門檻從確認當下起算。
    harness.clock.advance(Duration::from_secs(3));
    let finished = harness.clock.mono_ns();
    harness.rx.r2f4_finish_human_line_for_test(finished);
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY
    );

    let (hook, idle) = idle_observer();
    harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    let mut rig = reader_rig(&harness);
    start(&rig);

    harness
        .clock
        .advance(Duration::from_nanos(FIVE_SECONDS_NS - 1));
    assert_eq!(harness.clock.mono_ns(), finished + FIVE_SECONDS_NS - 1);
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("行尾確認後 5s−1ns 的讀空");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("reader 已處理 5s−1ns 的讀空");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY,
        "行尾確認後 5s−1ns 的讀空不結算"
    );

    harness.clock.advance(Duration::from_nanos(1));
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("行尾確認後剛好 5s 的讀空");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("reader 已處理 5s 的讀空");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_CLOSED,
        "行尾確認後剛好 5s 的讀空結算窗口"
    );
    assert_eq!(harness.rx.total_bytes(), 0);
    assert!(rx_wal_payloads(&harness).is_empty());

    rig.steps
        .send(ReadStep::Bytes(b"A".to_vec()))
        .expect("結算後的資料為明文");
    assert_eq!(next_rx(&rig), b"A");
    assert_eq!(rx_window(&harness, rx_start), b"A");
    stop(&mut rig);
}

/// 不變式 14：窗口延長時，reader 保留的未決 prompt 候選不隨 RX 長度累積。
/// InputOpen 期間早到行尾之後接 70 KiB 不成 prompt 的資料：外部逐 byte 遮罩，內部 RxWindow 也以遮罩追上，
/// 不會把整段 RX 留在候選緩衝裡。
#[test]
fn r2f4_bc16_unmatched_prompt_candidate_storage_is_bounded() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    harness
        .rx
        .r2f4_set_human_window_for_test(harness.clock.mono_ns(), None, true, 0);
    let mut rig = reader_rig(&harness);
    start(&rig);

    rig.steps
        .send(ReadStep::Bytes(b"\r".to_vec()))
        .expect("InputOpen 期間的早到行尾");
    assert_eq!(next_rx(&rig), b"\r");
    assert_eq!(rx_window(&harness, rx_start), b"\r");

    let mut expected = b"\r".to_vec();
    for index in 0..9 {
        let len = if index == 8 { 6_144 } else { 8_192 };
        rig.steps
            .send(ReadStep::Bytes(vec![b'Z'; len]))
            .expect("送入不成 prompt 的連續資料");
        assert_eq!(next_rx(&rig), vec![b'*'; len]);
        expected.extend(std::iter::repeat_n(b'*', len));
        assert_eq!(
            rx_window(&harness, rx_start),
            expected,
            "第 {index} 段之後，內部 RxWindow 已以遮罩追上，候選緩衝沒有留住整段 RX"
        );
    }
    assert_eq!(expected.len(), 1 + 70 * 1024);
    assert_eq!(rx_wal_payloads(&harness).concat(), expected);
    assert_eq!(harness.rx.r2f4_human_state_for_test(), (true, 1, 0, false));
    stop(&mut rig);
}

/// C12c：read 開始於輸入行尾確認之前；行尾確認設定門檻之後，這次 read 才回傳空結果。
/// 舊 read 的空結果不得結算剛設定的門檻；下一次 read 的有效讀空才結算。
#[test]
fn r2f4_bc16_idle_read_started_before_line_finish_cannot_settle() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let rx_start = harness.rx.snapshot_len();
    harness
        .rx
        .r2f4_set_human_window_for_test(harness.clock.mono_ns(), None, true, 0);
    let mut rig = reader_rig(&harness);
    start(&rig); // 這次 read 開始時輸入仍開啟，尚未有門檻。

    // 正式的行尾完成函式：設定門檻 D＝現在＋5 秒。
    harness
        .rx
        .r2f4_finish_human_line_for_test(harness.clock.mono_ns());
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY
    );
    harness.clock.advance(Duration::from_secs(6));

    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("門檻已過後，行尾確認前就開始的 read 才回傳空結果");
    wait_next_read(&rig, "舊 read 的空結果處理完，reader 進入下一次 read");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY,
        "行尾確認前就開始的 read，其空結果不結算之後才設定的門檻"
    );
    assert_eq!(harness.rx.total_bytes(), 0);

    rig.steps
        .send(ReadStep::Bytes(b"abc".to_vec()))
        .expect("舊空結果之後的資料仍須遮罩");
    assert_eq!(next_rx(&rig), b"***");

    let (hook, idle) = idle_observer();
    harness.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::TimedOut))
        .expect("行尾確認後才開始的 read 回傳空結果");
    idle.recv_timeout(Duration::from_secs(5))
        .expect("reader 已處理新 read 的空結果");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_CLOSED,
        "行尾確認後才開始的 read，其有效讀空結算窗口"
    );
    rig.steps
        .send(ReadStep::Bytes(b"A".to_vec()))
        .expect("結算後的資料為明文");
    assert_eq!(next_rx(&rig), b"A");
    assert_eq!(rx_window(&harness, rx_start), b"***A");
    assert_eq!(rx_wal_payloads(&harness), [b"***".to_vec(), b"A".to_vec()]);
    stop(&mut rig);
}

/// 照 C15 受控順序建立未決 prompt candidate 並推過門檻：
/// 外部 RX 為 `\r*********`、內部 RxWindow 暫時只有 `\r`、九個位元組留在未決 candidate；
/// 行尾確認並推過 5 秒門檻後，經一次 Woken 讓主 reader 以新窗口 token 進入下一次 read。
fn setup_pending_candidate_past_deadline(harness: &CoreHarness) -> (u64, ReaderRig) {
    let rx_start = harness.rx.snapshot_len();
    harness
        .rx
        .r2f4_set_human_window_for_test(harness.clock.mono_ns(), None, true, 0);
    let rig = reader_rig(harness);
    start(&rig);

    rig.steps
        .send(ReadStep::Bytes(b"\rroot@t:/#".to_vec()))
        .expect("InputOpen 期間送入早到行尾與未命中的 prompt candidate");
    assert_eq!(
        next_rx(&rig),
        b"\r*********",
        "candidate 外部 bytes 只發布一次遮罩"
    );
    wait_next_read(&rig, "正式 reader 已完成候選資料處理並進入下一次 read");
    assert_eq!(
        rx_window(harness, rx_start),
        b"\r",
        "九個位元組留在未決 prompt candidate，內部 RxWindow 暫時只有 CR"
    );
    assert_eq!(rx_wal_payloads(harness), [b"\r*********".to_vec()]);

    let finish_now = harness.clock.mono_ns();
    harness.rx.r2f4_finish_human_line_for_test(finish_now);
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY
    );
    harness.clock.advance(Duration::from_secs(6));

    rig.steps
        .send(ReadStep::Outcome(ReadOutcome::Woken))
        .expect("舊 read generation 收到 Woken，不得結算窗口");
    wait_next_read(&rig, "Woken 後主 reader 以新窗口 token 開始下一次 read");
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY
    );
    assert_eq!(
        rx_window(harness, rx_start),
        b"\r",
        "Woken 不得結算未決 candidate"
    );
    (rx_start, rig)
}

/// C19f：未決 prompt candidate 推過門檻後，主 reader 遇到 read error。
/// read error 不得當成有效讀空結算：exit cleanup 清除未決 candidate，RxWindow 維持 `\r`，不得補入九個星號。
#[test]
fn r2f4_bc16_read_error_with_pending_candidate_does_not_settle() {
    let harness = CoreHarness::new(SHELL_PROFILE);
    let (rx_start, mut rig) = setup_pending_candidate_past_deadline(&harness);

    rig.steps
        .send(ReadStep::Error(ReadError::Read(PalError::plain(
            PalErrorKind::Io,
            "scripted read failure",
        ))))
        .expect("送入門檻後的 serial read error");
    let exit = rig
        .worker
        .take()
        .unwrap()
        .join()
        .expect("error reader 結束");

    assert_eq!(
        exit.error
            .as_ref()
            .map(|error| error.py_message.as_str()),
        Some("scripted read failure")
    );
    assert_eq!(
        harness.rx.r2f4_human_state_for_test(),
        WINDOW_CLOSED,
        "read error 後由既有 exit cleanup 關閉窗口"
    );
    assert_eq!(
        rx_window(&harness, rx_start),
        b"\r",
        "read error 不得當成讀空結算：cleanup 後 RxWindow 維持 CR，不得補入九個星號"
    );
    assert_eq!(harness.rx.total_bytes(), 10, "read error 不得新增 RX bytes");
    assert_eq!(
        rx_wal_payloads(&harness),
        [b"\r*********".to_vec()],
        "WAL 維持原先一筆遮罩 payload"
    );
    assert!(
        rig.data.try_recv().is_err(),
        "read error cleanup 不得發布或重播外部 RX event"
    );
}

/// C19g：未決 prompt candidate 推過門檻後，主 reader 收到 stop（涵蓋 Woken、TimedOut、Data(0) 三種返回）。
/// stop 不得當成有效讀空結算：exit cleanup 清除未決 candidate，RxWindow 維持 `\r`，不得補入九個星號。
#[test]
fn r2f4_bc16_stop_with_pending_candidate_does_not_settle() {
    for (label, outcome) in [
        ("Woken", ReadOutcome::Woken),
        ("TimedOut", ReadOutcome::TimedOut),
        ("Data(0)", ReadOutcome::Data(0)),
    ] {
        let harness = CoreHarness::new(SHELL_PROFILE);
        let (rx_start, mut rig) = setup_pending_candidate_past_deadline(&harness);

        rig.stop.store(true, Ordering::Release);
        rig.steps
            .send(ReadStep::Outcome(outcome))
            .expect("stop 已設後送出 read outcome 以喚醒主 reader");
        let exit = rig
            .worker
            .take()
            .unwrap()
            .join()
            .expect("stop reader 結束");

        assert!(exit.error.is_none(), "stop ({label}) 正常結束不帶錯誤");
        assert_eq!(
            harness.rx.r2f4_human_state_for_test(),
            WINDOW_CLOSED,
            "stop ({label}) 後由既有 exit cleanup 關閉窗口"
        );
        assert_eq!(
            rx_window(&harness, rx_start),
            b"\r",
            "stop ({label}) 不得當成讀空結算：cleanup 後 RxWindow 維持 CR，不得補入九個星號"
        );
        assert_eq!(
            harness.rx.total_bytes(),
            10,
            "stop ({label}) 不得新增 RX bytes"
        );
        assert_eq!(
            rx_wal_payloads(&harness),
            [b"\r*********".to_vec()],
            "stop ({label}) 的 WAL 維持原先一筆遮罩 payload"
        );
        assert!(
            rig.data.try_recv().is_err(),
            "stop ({label}) cleanup 不得發布或重播外部 RX event"
        );
    }
}
