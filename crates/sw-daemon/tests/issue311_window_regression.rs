//! issue 312 回到 TX 寫出時的 session 密碼窗口。
#![cfg(feature = "test-fakes")]

mod support;

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use support::{RigPathStyle, RigSpec, ServiceRig, BY_ID_A, REAL_A};
use sw_core::event_engine::{BridgeQueries, EngineDeps, EventEngine};
use sw_pal::fakes::serial::FakeWriteStep;
use sw_pal::fakes::{FakeClock, FakeEnv, FakeHandlerSpawner, FakeSerialBackend};
use sw_pal::traits::{Clock, DeviceInfo, HandlerSpawner, PalError, PalErrorKind, SerialBackend, SysEnv};
use sw_proto::pycompat::a2b_base64_lenient;
use sw_proto::pyjson::PyValue;

const PREFIX: &str = "abc";
// 含 `-`：十六進位與標準 base64 字元集都沒有這個字元，隨機 hex 識別碼與任何 base64 欄位都不可能含有它，各 sink
// 的子字串搜尋才不會誤報外洩（issue 368）。
const SECRET: &str = "x-z";
const RAW_SECRET: &str = "raw-secret-i312";

#[derive(Default)]
struct StubBridge;

impl BridgeQueries for StubBridge {
    fn active_cmd_id_for(&self, _com: &str) -> Option<String> {
        None
    }

    fn profile_for(&self, _com: &str) -> Option<String> {
        Some("t".into())
    }

    fn known_coms(&self) -> Vec<String> {
        vec!["COM0".into()]
    }
}

struct EventRig {
    engine: Arc<EventEngine>,
    clock: Arc<FakeClock>,
    _dir: tempfile::TempDir,
}

/// h4t：測試結束時停止 EventEngine（dispatcher 的 `event-dispatch-N` 與 `event-matcher` thread 只有 `stop` 會結束；
/// 與 `event_rpc.rs` 的 `Rig` 同一做法），否則每個測試留下約十條 thread 直到 test binary 結束。
impl Drop for EventRig {
    fn drop(&mut self) {
        self.engine.stop(Instant::now() + Duration::from_secs(1));
    }
}

impl EventRig {
    /// 建立服務端的假時鐘，並把事件引擎併入它的靜止判定：事件引擎以自己的假時鐘運作，matcher 不在服務端的追蹤器裡；
    /// 沒有併入時，等 matcher 的 RPC（例如登記 secret 回顯）還沒回來，推進時鐘的一方就以為已靜止而把期限推過去。
    fn service_clock(&self) -> Arc<FakeClock> {
        let clock = FakeClock::new();
        clock.link_settle(&self.clock);
        clock
    }
}

fn event_rig() -> EventRig {
    let dir = tempfile::tempdir().expect("事件目錄位於 TMPDIR");
    let clock = FakeClock::new();
    let env: Arc<dyn SysEnv> = Arc::new(FakeEnv::default());
    let handlers: Arc<dyn HandlerSpawner> = FakeHandlerSpawner::scripted(vec![]);
    let platform = sw_pal::fakes::platform()
        .fs(sw_pal::native().fs)
        .clock(clock.clone() as Arc<dyn Clock>)
        .env(env)
        .handlers(handlers)
        .build();
    let engine = Arc::new(
        EventEngine::new(EngineDeps {
            events_dir: dir.path().join("events.d"),
            runtime_dir: dir.path().join("runtime"),
            log_path: dir.path().join("events.ndjson"),
            bridge: Arc::new(StubBridge),
            queue_max: 1024,
            per_daemon_max: 8,
            platform: Arc::new(platform),
            warn: Arc::new(|_message| {}),
        })
        .expect("建立 EventEngine"),
    );
    engine.start().expect("啟動 EventEngine");
    EventRig { engine, clock, _dir: dir }
}

struct WindowRig {
    service: ServiceRig,
    device: sw_pal::fakes::serial::FakeDevice,
    rx_observer: Arc<RecordingRxObserver>,
    _event: EventRig,
    _log_dir: tempfile::TempDir,
}

#[derive(Default)]
struct RecordingRxObserver {
    chunks: Mutex<Vec<Vec<u8>>>,
}

struct IsolatedRxDrainBarrier {
    entered: crossbeam_channel::Sender<()>,
    release: crossbeam_channel::Receiver<()>,
    armed: AtomicBool,
}

struct Issue311MaskedEchoDrainBarrier {
    entered: crossbeam_channel::Sender<()>,
    release: crossbeam_channel::Receiver<()>,
    armed: AtomicBool,
}

struct ReconnectPasswordPromptBarrier {
    entered: crossbeam_channel::Sender<()>,
    release: crossbeam_channel::Receiver<()>,
    armed: AtomicBool,
}

impl RecordingRxObserver {
    fn chunk_count(&self) -> usize {
        self.chunks.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    fn chunk_is(&self, index: usize, expected: &[u8]) -> bool {
        self.chunks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(index)
            .is_some_and(|chunk| chunk == expected)
    }
}

impl sw_core::uart_bridge::RxObserver for RecordingRxObserver {
    fn on_rx(&self, _com: &str, data: &[u8], _wal_seq: u64) {
        self.chunks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(data.to_vec());
    }
}

impl sw_core::uart_bridge::RxObserver for IsolatedRxDrainBarrier {
    fn on_rx(&self, _com: &str, data: &[u8], _wal_seq: u64) {
        if data == b"X" && self.armed.swap(false, Ordering::SeqCst) {
            let _ = self.entered.send(());
            self.release
                .recv_timeout(Duration::from_secs(5))
                .expect("測試釋放 reader drain barrier");
        }
    }
}

impl sw_core::uart_bridge::RxObserver for Issue311MaskedEchoDrainBarrier {
    fn on_rx(&self, _com: &str, data: &[u8], _wal_seq: u64) {
        if data
            .windows(RAW_SECRET.len())
            .any(|window| window.iter().all(|byte| *byte == b'*'))
            && self.armed.swap(false, Ordering::SeqCst)
        {
            let _ = self.entered.send(());
            self.release
                .recv_timeout(Duration::from_secs(5))
                .expect("測試釋放 issue311 masked echo reader barrier");
        }
    }
}

impl sw_core::uart_bridge::RxObserver for ReconnectPasswordPromptBarrier {
    fn on_rx(&self, _com: &str, data: &[u8], _wal_seq: u64) {
        if data
            .windows(b"Password: ".len())
            .any(|window| window == b"Password: ")
            && self.armed.swap(false, Ordering::SeqCst)
        {
            let _ = self.entered.send(());
            self.release
                .recv_timeout(Duration::from_secs(10))
                .expect("測試釋放重連 Password prompt reader barrier");
        }
    }
}

struct HeldRxReads<'a>(&'a sw_pal::fakes::serial::FakeDevice);

impl Drop for HeldRxReads<'_> {
    fn drop(&mut self) {
        self.0.release_rx_reads();
    }
}

fn issue311_reader_drain_barrier() -> (
    Arc<dyn sw_core::uart_bridge::RxObserver>,
    crossbeam_channel::Receiver<()>,
    crossbeam_channel::Sender<()>,
) {
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded(1);
    (
        Arc::new(IsolatedRxDrainBarrier {
            entered: entered_tx,
            release: release_rx,
            armed: AtomicBool::new(true),
        }),
        entered_rx,
        release_tx,
    )
}

fn issue311_masked_echo_drain_barrier() -> (
    Arc<dyn sw_core::uart_bridge::RxObserver>,
    crossbeam_channel::Receiver<()>,
    crossbeam_channel::Sender<()>,
) {
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded(1);
    (
        Arc::new(Issue311MaskedEchoDrainBarrier {
            entered: entered_tx,
            release: release_rx,
            armed: AtomicBool::new(true),
        }),
        entered_rx,
        release_tx,
    )
}

fn issue311_reconnect_password_prompt_barrier() -> (
    Arc<dyn sw_core::uart_bridge::RxObserver>,
    crossbeam_channel::Receiver<()>,
    crossbeam_channel::Sender<()>,
) {
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded(1);
    (
        Arc::new(ReconnectPasswordPromptBarrier {
            entered: entered_tx,
            release: release_rx,
            armed: AtomicBool::new(true),
        }),
        entered_rx,
        release_tx,
    )
}

fn build_window_rig() -> WindowRig {
    build_window_rig_with_readiness(false)
}

fn build_window_rig_ready() -> WindowRig {
    build_window_rig_with_readiness(true)
}

fn build_window_rig_with_readiness(ready: bool) -> WindowRig {
    build_window_rig_with_additional_observers(ready, Vec::new())
}

fn build_window_rig_with_additional_observers(
    ready: bool,
    additional_observers: Vec<Arc<dyn sw_core::uart_bridge::RxObserver>>,
) -> WindowRig {
    let event = event_rig();
    let log_dir = tempfile::tempdir().expect("agent log 目錄位於 TMPDIR");
    let profile = format!(
        "profiles:\n  t:\n    platform: {}\n    prompt_regex: '(?m)^root@t:/# '\n    password_regex: 'Password:'\n    timeout_s: 2.0\ndefaults:\n  log_dir: '{}'\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n",
        if ready { "shell" } else { "passthrough" },
        log_dir.path().display()
    );
    let serial = FakeSerialBackend::new();
    let device = serial.add_device(REAL_A);
    device.set_loopback(true);
    if ready {
        support::install_shell_replies(&device);
    }
    let rx_observer = Arc::new(RecordingRxObserver::default());
    let mut observers: Vec<Arc<dyn sw_core::uart_bridge::RxObserver>> =
        vec![event.engine.clone(), rx_observer.clone()];
    observers.extend(additional_observers);
    let service = ServiceRig::build_with_env_serial_console_observers_clock_and_paths(
        RigSpec {
            yaml: profile,
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: 1,
            allowlist: None,
            wait_ready: if ready { vec!["COM0".into()] } else { Vec::new() },
        },
        Arc::new(FakeEnv::default()),
        serial as Arc<dyn SerialBackend>,
        observers,
        event.service_clock(),
        RigPathStyle::Native,
    );
    assert!(service.svc.attach_engine(event.engine.clone()));
    service.wait_state("COM0", if ready { "READY" } else { "ATTACHED" });
    WindowRig {
        service,
        device,
        rx_observer,
        _event: event,
        _log_dir: log_dir,
    }
}

fn build_profile_race_rig() -> WindowRig {
    let event = event_rig();
    let log_dir = tempfile::tempdir().expect("agent log 目錄位於 TMPDIR");
    let profile = format!(
        "profiles:\n  t1:\n    platform: passthrough\n    prompt_regex: '(?m)^root@t:/# '\n    password_regex: 'Password:'\n    timeout_s: 2.0\n    log_dir: '{}'\n  t2:\n    platform: passthrough\n    prompt_regex: '(?m)^root@t:/# '\n    password_regex: 'Passcode:'\n    timeout_s: 2.0\n    log_dir: '{}'\n",
        log_dir.path().display(),
        log_dir.path().display()
    );
    let serial = FakeSerialBackend::new();
    let device = serial.add_device(REAL_A);
    device.set_loopback(true);
    let rx_observer = Arc::new(RecordingRxObserver::default());
    let observers: Vec<Arc<dyn sw_core::uart_bridge::RxObserver>> =
        vec![event.engine.clone(), rx_observer.clone()];
    let service = ServiceRig::build_with_env_serial_console_observers_clock_and_paths(
        RigSpec {
            yaml: profile,
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: 0,
            allowlist: None,
            wait_ready: Vec::new(),
        },
        Arc::new(FakeEnv::default()),
        serial as Arc<dyn SerialBackend>,
        observers,
        event.service_clock(),
        RigPathStyle::Native,
    );
    assert!(service.svc.attach_engine(event.engine.clone()));
    support::wait_until_within("動態 COM0 session 建立", Duration::from_secs(5), || {
        service.session("COM0").is_some()
    });
    WindowRig {
        service,
        device,
        rx_observer,
        _event: event,
        _log_dir: log_dir,
    }
}

fn attach_console(rig: &WindowRig) -> (String, sw_pal::fakes::console::FakeConsoleRef) {
    let before = rig
        .service
        .console
        .as_ref()
        .expect("fake PTY factory")
        .created()
        .len();
    let response = rig
        .service
        .call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    let client_id = response
        .get("client_id")
        .and_then(PyValue::as_str)
        .expect("console client_id")
        .to_string();
    let factory = rig.service.console.as_ref().expect("fake PTY factory");
    support::wait_until("human console 建立", || factory.created().len() > before);
    let console = factory.created()[before].1.clone();
    support::wait_until("human console 登記", || {
        matches!(
            rig.service
                .call("session.console_list", r#"{"selector":"COM0"}"#)
                .get("consoles"),
            Some(PyValue::List(rows))
                if rows.iter().any(|row| row.get("client_id").and_then(PyValue::as_str) == Some(client_id.as_str()))
        )
    });
    (client_id, console)
}

fn issue311_install_post_line_drain_wait_hook(
    rig: &WindowRig,
) -> crossbeam_channel::Receiver<()> {
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    let (rx, _, _, _) = rig
        .service
        .mgr
        .actor_snapshot_for_test("t:COM0")
        .expect("COM0 actor snapshot");
    rx.set_post_line_drain_wait_hook_for_test(Some(Box::new(move || {
        entered_tx
            .send(())
            .expect("測試仍等待 post-line reader drain")
    })));
    entered_rx
}

fn issue311_wait_for_masked_echo_during_post_line_drain(
    rig: &WindowRig,
    writer_waiting: &crossbeam_channel::Receiver<()>,
    reader_entered: &crossbeam_channel::Receiver<()>,
) -> (String, sw_pal::fakes::console::FakeConsoleRef, usize, Vec<u8>) {
    let (client_id, console) = attach_console(rig);
    let prompt_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Password: ");
    wait_controlled_rx(
        &rig.device,
        prompt_start + b"Password: ".len(),
        "reader 收到 drain 交錯測試的 password prompt",
    );
    wait_console_contains(&console, b"Password: ", "console 收到 password prompt");

    rig.device.hold_rx_reads();
    let held_reads = HeldRxReads(&rig.device);
    let tx_start = rig.device.tx_len();
    let secret_input = [RAW_SECRET.as_bytes(), b"\r"].concat();
    console.push_input(&secret_input);
    wait_tx(
        rig,
        tx_start + secret_input.len(),
        "secret 與換行已由 UART 接受",
    );
    writer_waiting
        .recv_timeout(Duration::from_secs(3))
        .expect("writer 已送出 post-line reader drain request 並等待回覆");

    rig.device.release_rx_reads();
    reader_entered
        .recv_timeout(Duration::from_secs(3))
        .expect("reader 在密碼 masked echo 的 observer barrier 停住");
    drop(held_reads);
    (client_id, console, tx_start, secret_input)
}

fn issue311_console_is_registered(rig: &WindowRig, client_id: &str) -> bool {
    matches!(
        rig.service
            .call("session.console_list", r#"{"selector":"COM0"}"#)
            .get("consoles"),
        Some(PyValue::List(rows))
            if rows.iter().any(|row| row.get("client_id").and_then(PyValue::as_str) == Some(client_id))
    )
}

fn issue311_wait_for_client_closed(rig: &WindowRig, console: &sw_pal::fakes::console::FakeConsoleRef) {
    support::wait_until_within("console hub 已關閉 fake PTY", Duration::from_secs(3), || {
        console.closed()
    });
    assert!(rig.service.mgr.wait_data_lane_barrier_for_test("COM0", Duration::from_secs(3)));
}

fn issue311_wait_for_human_lane(rig: &WindowRig) {
    assert!(rig
        .service
        .mgr
        .wait_human_tx_lane_quiescent_for_test("COM0", Duration::from_secs(5)));
}

fn install_event_probe(rig: &WindowRig, name: &str, value: &str) {
    let rule = format!(
        r#"{{"schema_version":1,"owner":"o","name":"{name}","kind":"tool","selectors":["COM0"],"pattern":{{"kind":"contains","value":"{value}"}},"handler":{{"exec":["true"]}}}}"#
    );
    let response = rig.service.call("event.rule_set", &rule);
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
}

/// issue 353 第 2 項：等 `console` 在位置 `from` 之後收到 `needle`。console 由 hub 執行緒非同步寫入，裝置 RX、
/// reader 與 hub 都依序處理；呼叫端選一個在受測回顯之後才出現的標記，收到它就代表回顯已送達 console。
/// 10 秒是安全網，不是判定依據。
fn wait_console_contains_from(
    console: &sw_pal::fakes::console::FakeConsoleRef,
    from: usize,
    needle: &[u8],
    label: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let written = console.written();
        if written
            .get(from..)
            .is_some_and(|tail| tail.windows(needle.len()).any(|window| window == needle))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "等待逾時（10s）：{label}；from={from}；console={:?}",
            String::from_utf8_lossy(&written)
        );
        thread::sleep(Duration::from_millis(2));
    }
}

fn wait_console_contains(
    console: &sw_pal::fakes::console::FakeConsoleRef,
    needle: &[u8],
    label: &str,
) {
    support::wait_until_within(label, Duration::from_secs(3), || {
        console
            .written()
            .windows(needle.len())
            .any(|window| window == needle)
    });
}

fn wait_controlled_rx(
    device: &sw_pal::fakes::serial::FakeDevice,
    expected_read: usize,
    label: &str,
) {
    support::wait_until_within(label, Duration::from_secs(2), || {
        device.rx_bytes_read() >= expected_read
    });
}

/// reader 讀到的 bytes 已發布給 actor（reader 沒有在途的讀取）且 actor 已處理完先前入 data lane 的事件。
/// `wait_controlled_rx` 只保證 reader「讀到」；reader 每筆處理被延遲（注入）時，讀到與發布之間可以相隔很久，
/// 需要「新 generation 已生效」的測試必須等這一步。
fn wait_rx_published_and_processed(rig: &WindowRig, label: &str) {
    let sid = rig.service.mgr.resolve("COM0").expect("COM0 session id");
    let (rx, _, _, _) = rig
        .service
        .mgr
        .actor_snapshot_for_test(&sid)
        .expect("COM0 actor RX snapshot");
    assert!(
        rx.wait_for_reader_idle_for_test(sw_pal::fakes::settle::SETTLE_HARD_LIMIT),
        "{label}：reader 的在途讀取未在安全網內發布"
    );
    assert!(
        rig.service
            .mgr
            .wait_data_lane_barrier_for_test("COM0", sw_pal::fakes::settle::SETTLE_HARD_LIMIT),
        "{label}：actor 未在安全網內處理完先前入 data lane 的事件"
    );
}

fn wait_event_rule_completed(rig: &WindowRig, rule_id: &str, expected: usize) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let tail = rig.service.call("event.tail", r#"{"n":-1}"#);
        let complete = matches!(
            tail.get("entries"),
            Some(PyValue::List(rows)) if {
                let count = |event_type| {
                    rows.iter()
                        .filter(|row| {
                            row.get("type").and_then(PyValue::as_str) == Some(event_type)
                                && row.get("rule_id").and_then(PyValue::as_str)
                                    == Some(rule_id)
                        })
                        .count()
                };
                count("match_recorded") >= expected && count("fire_completed") >= expected
            }
        );
        // `fire_completed` 先於 handler 收尾（`post_fire_counter_update` 寫回 counter 檔、再釋放 per-rule 名額）
        // 發出；只等事件就推送下一筆 RX 時，下一個 match 可能遇到同一規則仍 busy 而以 `per_rule_busy` 丟棄
        // （Windows 原生 counter 寫檔較慢，rc.2 r2w 重現）。另等 counter 已寫回第 `expected` 次 fire，
        // 確認該次 handler 已走到收尾。
        let counter_fires = || {
            rig.service
                .call("event.rule_get", &format!(r#"{{"rule_id":{}}}"#, support::json_string(rule_id)))
                .get("counter")
                .and_then(|counter| counter.get("fires"))
                .and_then(PyValue::as_i64)
                .unwrap_or(0)
        };
        if complete && counter_fires() >= expected as i64 {
            return;
        }
        if Instant::now() >= deadline {
            panic!(
                "event sink 未完成 {rule_id} 的 {expected} 筆輸出（counter fires={}）：{tail:?}",
                counter_fires()
            );
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn wait_tx(rig: &WindowRig, expected: usize, label: &str) {
    support::wait_until_within(label, Duration::from_secs(3), || rig.device.tx_len() >= expected);
    assert_eq!(rig.device.tx_len(), expected, "{label} 不得多送 UART bytes");
}

fn push_next_password_prompt(
    rig: &WindowRig,
    console: &sw_pal::fakes::console::FakeConsoleRef,
) {
    let prompt = b"\r\nPassword: ";
    let rx_start = rig.device.rx_bytes_read();
    let console_start = console.written().len();
    rig.device.push_rx(prompt);
    wait_controlled_rx(
        &rig.device,
        rx_start + prompt.len(),
        "reader 收到下一個 Password prompt",
    );
    support::wait_until_within(
        "console 收到下一個 Password prompt",
        Duration::from_secs(3),
        || {
            console
                .written()
                .get(console_start..)
                .is_some_and(|tail| tail.ends_with(b"Password: "))
        },
    );
}

fn read_wal(rig: &WindowRig) -> String {
    String::from_utf8(
        rig.service
            .wfs
            .contents(&rig.service.wal.wal_path())
            .expect("raw.wal.ndjson"),
    )
    .expect("WAL UTF-8")
}

fn decode_wal(wal: &str) -> Vec<u8> {
    wal.lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .filter_map(|row| row.get("payload_b64").and_then(PyValue::as_str).map(str::to_owned))
        .flat_map(|payload| a2b_base64_lenient(payload.as_bytes()).expect("WAL payload base64"))
        .collect()
}

fn decode_rx_wal(wal: &str) -> Vec<u8> {
    wal.lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .filter_map(|row| row.get("payload_b64").and_then(PyValue::as_str).map(str::to_owned))
        .flat_map(|payload| a2b_base64_lenient(payload.as_bytes()).expect("WAL RX base64"))
        .collect()
}

fn human_tx_payload(rig: &WindowRig, client_id: &str) -> Vec<u8> {
    let source = format!("human:{client_id}");
    read_wal(rig)
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("TX")
                && row.get("source").and_then(PyValue::as_str) == Some(source.as_str())
        })
        .flat_map(|row| {
            row.get("payload_b64")
                .and_then(PyValue::as_str)
                .map(str::to_owned)
        })
        .flat_map(|payload| a2b_base64_lenient(payload.as_bytes()).expect("human TX base64"))
        .collect()
}

fn secret_meta_rows_for(rig: &WindowRig, client_id: &str) -> Vec<PyValue> {
    let source = format!("human:{client_id}");
    read_wal(rig)
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("META")
                && row.get("source").and_then(PyValue::as_str) == Some(source.as_str())
                && row
                    .get("meta")
                    .and_then(|meta| meta.get("event"))
                    .and_then(PyValue::as_str)
                    == Some("secret_tx")
        })
        .collect()
}

fn prompted_secret_rig() -> (
    WindowRig,
    String,
    sw_pal::fakes::console::FakeConsoleRef,
    String,
) {
    prompted_secret_rig_with_probes(&[])
}

fn prompted_secret_rig_with_probes(
    extra_probes: &[(&str, &str)],
) -> (
    WindowRig,
    String,
    sw_pal::fakes::console::FakeConsoleRef,
    String,
) {
    let rig = build_window_rig();
    let (client_id, console) = attach_console(&rig);
    let log = rig.service.call("session.log_start", r#"{"selector":"COM0"}"#);
    assert_eq!(log.get("ok"), Some(&PyValue::Bool(true)), "{log:?}");
    let log_path = log
        .get("log_path")
        .and_then(PyValue::as_str)
        .expect("log_path")
        .to_string();
    install_event_probe(&rig, "racy-secret-plain", RAW_SECRET);
    install_event_probe(&rig, "racy-secret-masked", "***");
    for (name, value) in extra_probes {
        install_event_probe(&rig, name, value);
    }
    let enabled = rig
        .service
        .call("event.com_enable", r#"{"selector":"COM0"}"#);
    assert_eq!(enabled.get("ok"), Some(&PyValue::Bool(true)), "{enabled:?}");
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Password: ");
    support::wait_until_within("reader 看到 Password prompt", Duration::from_secs(3), || {
        rig.device.rx_bytes_read() >= rx_start + b"Password: ".len()
    });
    wait_console_contains(&console, b"Password: ", "輸入前 console prompt barrier");
    (rig, client_id, console, log_path)
}

fn wait_secret_meta(rig: &WindowRig) -> Vec<PyValue> {
    support::wait_until_within("human secret META 寫入 WAL", Duration::from_secs(3), || {
        read_wal(rig)
            .lines()
            .filter_map(|line| sw_proto::pyjson::loads(line).ok())
            .any(|row| {
                row.get("dir").and_then(PyValue::as_str) == Some("META")
                    && row
                        .get("meta")
                        .and_then(|meta| meta.get("event"))
                        .and_then(PyValue::as_str)
                        == Some("secret_tx")
            })
    });
    read_wal(rig)
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("META")
                && row
                    .get("meta")
                    .and_then(|meta| meta.get("event"))
                    .and_then(PyValue::as_str)
                    == Some("secret_tx")
        })
        .collect()
}

fn wait_secret_meta_count(rig: &WindowRig, client_id: &str, expected: usize) {
    let source = format!("human:{client_id}");
    support::wait_until_within(
        "已寫 UART 的 secret chunk 立即有對應 META",
        Duration::from_secs(3),
        || {
            read_wal(rig)
                .lines()
                .filter_map(|line| sw_proto::pyjson::loads(line).ok())
                .filter(|row| {
                    row.get("dir").and_then(PyValue::as_str) == Some("META")
                        && row.get("source").and_then(PyValue::as_str) == Some(source.as_str())
                        && row
                            .get("meta")
                            .and_then(|meta| meta.get("event"))
                            .and_then(PyValue::as_str)
                            == Some("secret_tx")
                })
                .count()
                >= expected
        },
    );
    let count = read_wal(rig)
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("META")
                && row.get("source").and_then(PyValue::as_str) == Some(source.as_str())
                && row
                    .get("meta")
                    .and_then(|meta| meta.get("event"))
                    .and_then(PyValue::as_str)
                    == Some("secret_tx")
        })
        .count();
    assert_eq!(count, expected, "已寫 TX chunk 的 META 筆數必須精確：{source}");
}

fn wait_secret_meta_bytes(rig: &WindowRig, client_id: &str, expected: usize) {
    let source = format!("human:{client_id}");
    support::wait_until_within("長密碼每個已寫 secret chunk 都有 META", Duration::from_secs(3), || {
        secret_meta_rows_for(rig, client_id)
            .iter()
            .filter_map(|row| {
                row.get("meta")
                    .and_then(|meta| meta.get("secret_len"))
                    .and_then(PyValue::as_i64)
            })
            .sum::<i64>()
            == expected as i64
    });
    let total = secret_meta_rows_for(rig, client_id)
        .iter()
        .filter_map(|row| {
            row.get("meta")
                .and_then(|meta| meta.get("secret_len"))
                .and_then(PyValue::as_i64)
        })
        .sum::<i64>();
    assert_eq!(total, expected as i64, "secret META 長度總和：{source}");
}

fn assert_secret_sinks_clear(
    rig: &WindowRig,
    console: &sw_pal::fakes::console::FakeConsoleRef,
    log_path: &str,
    secret: &[u8],
) {
    let wal = read_wal(rig);
    let decoded = decode_wal(&wal);
    let mirror = String::from_utf8(
        rig.service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .expect("raw.mirror.log"),
    )
    .expect("mirror UTF-8");
    let event_text = format!("{:?}", rig.service.call("event.tail", r#"{"n":-1}"#));
    let console_text = String::from_utf8_lossy(&console.written()).into_owned();
    let agent_log = std::fs::read_to_string(Path::new(log_path)).unwrap_or_default();
    let secret = String::from_utf8_lossy(secret);
    assert!(
        !wal.contains(secret.as_ref())
            && !String::from_utf8_lossy(&decoded).contains(secret.as_ref())
            && !mirror.contains(secret.as_ref())
            && !event_text.contains(secret.as_ref())
            && !console_text.contains(secret.as_ref())
            && !agent_log.contains(secret.as_ref()),
        "TX/RX sink 洩漏明文密碼：WAL={wal:?}; mirror={mirror:?}; event={event_text:?}; console={console_text:?}; agent_log={agent_log:?}"
    );
}

fn wait_event_rule_recorded(rig: &WindowRig, rule_id: &str, expected: usize) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let tail = rig.service.call("event.tail", r#"{"n":-1}"#);
        let recorded = matches!(
            tail.get("entries"),
            Some(PyValue::List(rows))
                if rows.iter().filter(|row| {
                    row.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                        && row.get("rule_id").and_then(PyValue::as_str) == Some(rule_id)
                }).count() >= expected
        );
        if recorded {
            return;
        }
        if Instant::now() >= deadline {
            panic!("event sink 未記錄 {rule_id} 的 {expected} 筆 match：{tail:?}");
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn assert_human_echo_outputs(
    rig: &WindowRig,
    console: &sw_pal::fakes::console::FakeConsoleRef,
    log_path: &str,
    wal_start: usize,
    mirror_start: usize,
    console_start: usize,
    log_start: usize,
    expected_rx: &[u8],
    expected_mirror: &[u8],
    expected_log: Option<&[u8]>,
    masked_rule: &str,
    expected_masked_events: usize,
    plaintext_rules: &[&str],
) {
    // console 由 hub 執行緒寫出，可能晚於 event 規則與 WAL；各輸出面都靜止後才比對。
    rig.service.settle();
    let masked_rule_id = format!("o.{masked_rule}");
    let plaintext_rule_ids = plaintext_rules
        .iter()
        .map(|rule| format!("o.{rule}"))
        .collect::<Vec<_>>();
    let wal = decode_rx_wal(&read_wal(rig));
    assert_eq!(
        &wal[wal_start..],
        expected_rx,
        "RX WAL 必須遮罩每筆 secret 並維持原始位元組順序"
    );
    let mirror = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log");
    assert_eq!(
        &mirror[mirror_start..],
        expected_mirror,
        "raw.mirror.log 必須遮罩每筆 secret 並維持原始位元組順序"
    );
    assert_eq!(
        &console.written()[console_start..],
        expected_rx,
        "human console 必須遮罩每筆 secret 並維持原始位元組順序"
    );
    if let Some(expected_log) = expected_log {
        wait_capture_len(rig, log_path, log_start + expected_log.len());
        let log = std::fs::read_to_string(Path::new(log_path)).expect("agent log");
        assert_eq!(
            &log.as_bytes()[log_start..],
            expected_log,
            "agent log 必須遮罩每筆 secret 並維持原始行序"
        );
    }

    let event_tail = rig.service.call("event.tail", r#"{"n":-1}"#);
    let events = match event_tail.get("entries") {
        Some(PyValue::List(events)) => events,
        other => panic!("event.tail entries: {other:?}"),
    };
    assert!(
        !events.iter().any(|event| {
            event.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                && plaintext_rule_ids.iter().any(|rule_id| {
                    event.get("rule_id").and_then(PyValue::as_str) == Some(rule_id.as_str())
                })
        }),
        "event sink 不得收到 secret 明文：{events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| {
                event.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                    && event.get("rule_id").and_then(PyValue::as_str)
                        == Some(masked_rule_id.as_str())
            })
            .count(),
        expected_masked_events,
        "event sink 必須依序收到各行遮罩輸出：{events:?}"
    );
}

fn wait_for_mask_or_plain_event(
    rig: &WindowRig,
    masked_rule: &str,
    expected_masked: usize,
    plaintext_rules: &[&str],
) {
    let masked_rule_id = format!("o.{masked_rule}");
    let plaintext_rule_ids = plaintext_rules
        .iter()
        .map(|rule| format!("o.{rule}"))
        .collect::<Vec<_>>();
    support::wait_until_within("event sink 完成遮罩或觀察到反例明文", Duration::from_secs(3), || {
        let tail = rig.service.call("event.tail", r#"{"n":-1}"#);
        let Some(PyValue::List(rows)) = tail.get("entries") else {
            return false;
        };
        let masked = rows
            .iter()
            .filter(|event| {
                event.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                    && event.get("rule_id").and_then(PyValue::as_str)
                        == Some(masked_rule_id.as_str())
            })
            .count();
        masked >= expected_masked
            || rows.iter().any(|event| {
                event.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                    && plaintext_rule_ids.iter().any(|rule_id| {
                        event.get("rule_id").and_then(PyValue::as_str)
                            == Some(rule_id.as_str())
                    })
            })
    });
}

/// agent log 以 Python 文字模式寫入（Windows 的換行為 `\r\n`，見 `sw_pal::fs_ops::text_mode_bytes`）；
/// 預期內容一律以 `\n` 撰寫，比對與計算長度前轉成本平台的文字模式位元組（POSIX 原樣不變）。
fn agent_log_bytes(expected: &[u8]) -> Vec<u8> {
    sw_pal::fs_ops::text_mode_bytes(std::str::from_utf8(expected).expect("agent log 預期內容為 UTF-8"))
}

/// 同 `support::wait_until_within`（真實時間上限不變），但輪詢之間以 `yield_now` 讓出、不 sleep。
///
/// 產品的 human secret 手動窗口以實時 5 s 為上限（`uart_bridge` 的 `human_window_deadline`）。逐 byte 驗證
/// 1061 個 over-cap echo 時，每個 byte 以 2 ms sleep 輪詢：Linux 約 2.3 ms／byte，Windows 原生因每次輪詢讀檔
/// 較慢約 5 ms／byte，第 927 byte 起已超過 5 s 窗口而以明文出現。改為不 sleep 的輪詢，只縮短觀測延遲，
/// 每個 byte 的四個 sink 與 EventEngine 判準不變。
fn wait_until_yielding_within(what: &str, limit: Duration, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !cond() {
        assert!(Instant::now() < deadline, "等待逾時（{limit:?}）：{what}");
        thread::yield_now();
    }
}

fn wait_for_masked_echo(log_path: &str) {
    support::wait_until_within("agent log 收到 masked DUT echo", Duration::from_secs(3), || {
        std::fs::read_to_string(Path::new(log_path))
            .is_ok_and(|text| text.contains("***"))
    });
}

fn wait_capture_len(rig: &WindowRig, log_path: &str, expected_len: usize) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if std::fs::metadata(Path::new(log_path))
            .is_ok_and(|metadata| metadata.len() as usize >= expected_len)
        {
            return;
        }
        if Instant::now() >= deadline {
            let contents = std::fs::read(log_path).unwrap_or_default();
            let status = rig.service.call("session.log_status", r#"{"selector":"COM0"}"#);
            panic!(
                "agent log 未達到 {expected_len} bytes；目前 {} bytes {:?}；log_status={status:?}",
                contents.len(),
                String::from_utf8_lossy(&contents)
            );
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn submit_blocked_secret(rig: &WindowRig, console: &sw_pal::fakes::console::FakeConsoleRef) {
    rig.device
        .script_write(vec![FakeWriteStep::BlockForever]);
    console.push_input(&[RAW_SECRET.as_bytes(), b"\r"].concat());
    rig.device.wait_blocked();
}

fn assert_one_secret_meta(rig: &WindowRig, client_id: &str, expected_len: usize) {
    let rows = wait_secret_meta(rig);
    assert_eq!(rows.len(), 1, "每個單一 secret chunk 恰有一筆 META：{rows:?}");
    let meta = rows[0].get("meta").expect("META 欄位");
    assert_eq!(
        meta.get("secret_len").and_then(PyValue::as_i64),
        Some(expected_len as i64)
    );
    assert_eq!(
        rows[0].get("source").and_then(PyValue::as_str),
        Some(format!("human:{client_id}").as_str())
    );
}

#[test]
fn issue312_in_flight_secret_disconnect_keeps_wal_meta() {
    let (rig, client_id, console, log_path) = prompted_secret_rig();
    submit_blocked_secret(&rig, &console);
    console.hangup();
    support::wait_until_within("human console 自然斷線移除", Duration::from_secs(3), || {
        !matches!(
            rig.service
                .call("session.console_list", r#"{"selector":"COM0"}"#)
                .get("consoles"),
            Some(PyValue::List(rows)) if rows.iter().any(|row| row.get("client_id").and_then(PyValue::as_str) == Some(client_id.as_str()))
        )
    });
    rig.device.release_block();
    assert_one_secret_meta(&rig, &client_id, RAW_SECRET.len() + 1);
    wait_for_masked_echo(&log_path);
    assert_secret_sinks_clear(&rig, &console, &log_path, RAW_SECRET.as_bytes());
}

#[test]
fn issue312_in_flight_secret_detach_keeps_wal_meta() {
    let (rig, client_id, console, log_path) = prompted_secret_rig();
    submit_blocked_secret(&rig, &console);
    let detached = rig.service.call(
        "session.console_detach",
        &format!(r#"{{"selector":"COM0","client_id":"{client_id}"}}"#),
    );
    assert_eq!(detached.get("ok"), Some(&PyValue::Bool(true)), "{detached:?}");
    rig.device.release_block();
    assert_one_secret_meta(&rig, &client_id, RAW_SECRET.len() + 1);
    wait_for_masked_echo(&log_path);
    assert_secret_sinks_clear(&rig, &console, &log_path, RAW_SECRET.as_bytes());
}

#[test]
fn issue312_in_flight_secret_stop_keeps_wal_meta() {
    let (rig, client_id, console, log_path) = prompted_secret_rig();
    submit_blocked_secret(&rig, &console);
    rig.service.mgr.begin_shutdown();
    rig.device.release_block();
    assert_one_secret_meta(&rig, &client_id, RAW_SECRET.len() + 1);
    wait_for_masked_echo(&log_path);
    assert_secret_sinks_clear(&rig, &console, &log_path, RAW_SECRET.as_bytes());
}

#[test]
fn issue312_line_buffer_loopback_masks_each_secret_echo_byte() {
    let rig = build_window_rig_ready();
    let (raw_id, raw_console) = attach_console(&rig);
    let (line_id, line_console) = attach_console(&rig);
    let detached = rig.service.call(
        "session.console_detach",
        &format!(r#"{{"selector":"COM0","client_id":"{raw_id}"}}"#),
    );
    assert_eq!(detached.get("ok"), Some(&PyValue::Bool(true)), "{detached:?}");
    rig.device.set_loopback(false);
    let log = rig.service.call("session.log_start", r#"{"selector":"COM0"}"#);
    assert_eq!(log.get("ok"), Some(&PyValue::Bool(true)), "{log:?}");
    let log_path = log
        .get("log_path")
        .and_then(PyValue::as_str)
        .expect("log_path")
        .to_string();
    install_event_probe(&rig, "line-secret-plain", RAW_SECRET);
    install_event_probe(&rig, "line-secret-masked", "***");
    let enabled = rig
        .service
        .call("event.com_enable", r#"{"selector":"COM0"}"#);
    assert_eq!(enabled.get("ok"), Some(&PyValue::Bool(true)), "{enabled:?}");

    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Password: ");
    support::wait_until_within("reader 收到 line-buffer password prompt", Duration::from_secs(3), || {
        rig.device.rx_bytes_read() >= rx_start + b"Password: ".len()
    });
    wait_console_contains(&line_console, b"Password: ", "line console prompt barrier");
    // prompt 之前的 RX 都已送達 line console（hub 依序寫入）；之後到 DUT 回顯結束前，console 只會收到本地回顯，
    // 而 line editor 對 Enter 只回顯 `\r`，不會寫 `\n`。
    let console_after_prompt = line_console.written_len();

    let tx_start = rig.device.tx_len();
    line_console.push_input(&[RAW_SECRET.as_bytes(), b"\r"].concat());
    wait_tx(
        &rig,
        tx_start + RAW_SECRET.len() + 1,
        "line-buffer secret 寫出 UART",
    );
    assert_one_secret_meta(&rig, &line_id, RAW_SECRET.len());
    let echo_start = rig.device.rx_bytes_read();
    for (index, byte) in RAW_SECRET.bytes().chain(b"\r\n".iter().copied()).enumerate() {
        rig.device.push_rx(&[byte]);
        support::wait_until_within("line-buffer DUT 逐 byte 回顯經 reader", Duration::from_secs(3), || {
            rig.device.rx_bytes_read() > echo_start + index
        });
    }
    // issue 353 第 2 項：上面只等到 reader 讀出最後一個 byte；reader 之後才寫 WAL、交給 EventEngine 的 matcher 佇列、
    // 再推給 hub 執行緒寫 console，matcher 與 hub 都是非同步的。CI（run 50968690094 attempt 1，job 157348484683）
    // 在這裡讀 event.tail 只看到兩筆 rule_loaded，沒有 match_recorded，也沒有 dropped。斷言前先等兩個與遮罩結果無關的
    // 明確事件：(1) console 收到 DUT 回顯結尾的 `\n`（hub 依序寫入，代表整段回顯已送達 console，reader 也已處理完，
    // WAL 已寫入）；(2) matcher 已處理回顯行（既有的 wait_for_mask_or_plain_event：遮罩或明文規則任一命中）。
    // 下面照舊斷言遮罩存在、明文不存在。
    wait_console_contains_from(
        &line_console,
        console_after_prompt,
        b"\n",
        "line console 收到 DUT 回顯結尾",
    );
    wait_for_mask_or_plain_event(&rig, "line-secret-masked", 1, &["line-secret-plain"]);
    let wal = read_wal(&rig);
    assert!(
        decode_wal(&wal).windows(3).any(|part| part == b"***"),
        "line-buffer DUT echo 應在 RX WAL 以遮罩內容記錄：{wal}"
    );
    let event_text = format!("{:?}", rig.service.call("event.tail", r#"{"n":-1}"#));
    assert!(event_text.contains("***"), "line-buffer event 應看到遮罩回顯：{event_text}");
    assert!(
        line_console.written().windows(3).any(|part| part == b"***"),
        "line-buffer console 應看到遮罩回顯：{:?}",
        String::from_utf8_lossy(&line_console.written())
    );
    let rows = read_wal(&rig)
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .collect::<Vec<_>>();
    let metas = rows
        .iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("META")
                && row.get("source").and_then(PyValue::as_str)
                    == Some(format!("human:{line_id}").as_str())
                && row
                    .get("meta")
                    .and_then(|meta| meta.get("event"))
                    .and_then(PyValue::as_str)
                    == Some("secret_tx")
        })
        .collect::<Vec<_>>();
    assert_eq!(metas.len(), 1, "line-buffer 的整行 TX 是一個 secret chunk");
    assert_eq!(
        metas[0]
            .get("meta")
            .and_then(|meta| meta.get("secret_len"))
            .and_then(PyValue::as_i64),
        Some(RAW_SECRET.len() as i64)
    );
    assert_secret_sinks_clear(&rig, &line_console, &log_path, RAW_SECRET.as_bytes());
    assert!(
        !String::from_utf8_lossy(&raw_console.written()).contains(RAW_SECRET),
        "其他 console 也不得收到 line-buffer 密碼明文"
    );
}

#[test]
fn issue312_f7_deferred_replay_preserves_each_secret_input_at_all_sinks() {
    const FIRST: &[u8] = b"alpha-deferred-secret";
    const SECOND: &[u8] = b"bravo-deferred-secret";

    let rig = build_window_rig_ready();
    let (client_id, console) = attach_console(&rig);
    let log = rig.service.call("session.log_start", r#"{"selector":"COM0"}"#);
    assert_eq!(log.get("ok"), Some(&PyValue::Bool(true)), "{log:?}");
    let log_path = log
        .get("log_path")
        .and_then(PyValue::as_str)
        .expect("log_path")
        .to_string();
    install_event_probe(
        &rig,
        "deferred-first-leak",
        std::str::from_utf8(FIRST).unwrap(),
    );
    install_event_probe(
        &rig,
        "deferred-second-leak",
        std::str::from_utf8(SECOND).unwrap(),
    );
    install_event_probe(&rig, "deferred-masked-output", "***");
    let enabled = rig
        .service
        .call("event.com_enable", r#"{"selector":"COM0"}"#);
    assert_eq!(enabled.get("ok"), Some(&PyValue::Bool(true)), "{enabled:?}");
    rig.device.clear_replies();
    rig.device.set_loopback(false);

    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Password: ");
    wait_controlled_rx(
        &rig.device,
        rx_start + b"Password: ".len(),
        "reader 在 deferred 輸入前開啟密碼窗口",
    );
    wait_console_contains(
        &console,
        b"Password: ",
        "console 在 deferred 輸入前收到密碼提示",
    );

    let tx_start = rig.device.tx_len();
    let submitted = rig.service.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"hold","source":"agent:deferred-test","timeout_s":30}"#,
    );
    let cmd_id = submitted
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("前景命令 cmd_id");
    support::wait_until_within("前景命令佔住 human admission", Duration::from_secs(3), || {
        let state = rig
            .service
            .call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
        matches!(
            state.get("command").and_then(|row| row.get("status")).and_then(PyValue::as_str),
            Some("running")
        )
    });
    wait_tx(&rig, tx_start + b"hold\n".len(), "前景命令先送出 UART");

    console.push_input(FIRST);
    // 測試決定性（二）T5：以靜止判定（hub 已讀入並交給 actor、TX 已處理或停住）取代固定 100 ms。
    rig.service.settle();
    console.push_input(b"\r");
    // 測試決定性（二）T5：以靜止判定（hub 已讀入並交給 actor、TX 已處理或停住）取代固定 100 ms。
    rig.service.settle();
    console.push_input(SECOND);
    // 測試決定性（二）T5：以靜止判定（hub 已讀入並交給 actor、TX 已處理或停住）取代固定 100 ms。
    rig.service.settle();
    rig.device
        .script_write(vec![FakeWriteStep::BlockForever]);
    rig.device.push_rx(b"root@t:/# ");
    rig.device.wait_blocked();
    wait_console_contains(
        &console,
        b"root@t:/# ",
        "前景完成 prompt 在第一段 replay 阻塞前已送達 console",
    );

    let echo_start = rig.device.rx_bytes_read();
    let console_echo_start = console.written().len();
    let wal_echo_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_echo_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let log_echo_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    let partial = &FIRST[..3];
    rig.device.push_rx(&[partial, b"\r\n"].concat());
    wait_controlled_rx(
        &rig.device,
        echo_start + partial.len() + 2,
        "writer 阻塞時 reader 先收第一段 secret 前綴與行尾",
    );
    rig.device.release_block();
    let expected_tx = [b"hold\n".as_slice(), FIRST, b"\r", SECOND].concat();
    wait_tx(
        &rig,
        tx_start + expected_tx.len(),
        "deferred 兩筆 secret 依 actor 邊界回放",
    );
    support::wait_until_within("前景命令完成", Duration::from_secs(3), || {
        let state = rig
            .service
            .call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
        matches!(
            state.get("command").and_then(|row| row.get("status")).and_then(PyValue::as_str),
            Some("done")
        )
    });
    rig.service.settle();
    wait_secret_meta_count(&rig, &client_id, 2);

    let second_echo = [SECOND, b"\r\n"].concat();
    rig.device.push_rx(&second_echo);
    wait_controlled_rx(
        &rig.device,
        echo_start + partial.len() + 2 + second_echo.len(),
        "writer 解除後 reader 收到第二筆 deferred secret 的 DUT echo",
    );
    rig.service.settle();

    let expected_masked = [
        vec![b'*'; partial.len()],
        b"\r\n".to_vec(),
        vec![b'*'; SECOND.len()],
        b"\r\n".to_vec(),
    ]
    .concat();
    let expected_mirror = [
        vec![b'*'; partial.len()],
        b"\r\n".to_vec(),
        b"\r".to_vec(),
        vec![b'*'; SECOND.len()],
        b"\r\n".to_vec(),
    ]
    .concat();
    let expected_log = agent_log_bytes(&[
        vec![b'*'; SECOND.len()],
        b"\n".to_vec(),
    ]
    .concat());
    assert_eq!(
        rig.device.tx_since(tx_start),
        expected_tx,
        "兩筆 secret 原文仍須完整送往 UART"
    );
    assert_eq!(
        human_tx_payload(&rig, &client_id),
        b"\r",
        "TX WAL 不得釋出任一 deferred secret；只保留真正非 secret 的行尾"
    );
    let meta_lengths = secret_meta_rows_for(&rig, &client_id)
        .iter()
        .map(|row| {
            row.get("meta")
                .and_then(|meta| meta.get("secret_len"))
                .and_then(PyValue::as_i64)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        meta_lengths,
        vec![Some(FIRST.len() as i64), Some(SECOND.len() as i64)],
        "每筆 actor 輸入必須各有一筆 secret META"
    );
    assert_eq!(
        decode_rx_wal(&read_wal(&rig))[wal_echo_start..],
        expected_masked,
        "RX WAL 必須依 actor 輸入邊界遮罩兩段 secret"
    );
    assert_eq!(
        &rig
            .service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .expect("raw.mirror.log")[mirror_echo_start..],
        expected_mirror,
        "RX mirror 必須依 actor 輸入邊界遮罩兩段 secret"
    );
    assert_eq!(
        console.written()[console_echo_start..],
        expected_masked,
        "human console 必須依 actor 輸入邊界遮罩兩段 secret"
    );
    assert_eq!(
        std::fs::read_to_string(Path::new(&log_path))
            .expect("agent log")
            .as_bytes()[log_echo_start..],
        expected_log,
        "foreground 期間不記錄 partial；hold 解除後的 agent log 必須遮罩第二段 secret"
    );
    let event_tail = rig.service.call("event.tail", r#"{"n":-1}"#);
    let events = match event_tail.get("entries") {
        Some(PyValue::List(events)) => events,
        other => panic!("event.tail entries: {other:?}"),
    };
    assert!(
        !events.iter().any(|event| {
            event.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                && matches!(
                    event.get("rule_id").and_then(PyValue::as_str),
                    Some("o.deferred-first-leak" | "o.deferred-second-leak")
                )
        }),
        "event sink 不得收到任一 deferred secret：{events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| {
                event.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                    && event.get("rule_id").and_then(PyValue::as_str)
                        == Some("o.deferred-masked-output")
            })
            .count(),
        2,
        "event sink 必須收到兩行遮罩輸出：{events:?}"
    );
    assert_secret_sinks_clear(&rig, &console, &log_path, FIRST);
    assert_secret_sinks_clear(&rig, &console, &log_path, SECOND);
}

#[test]
fn issue311_deferred_same_chunk_stops_secret_tx_after_first_line() {
    let rig = build_window_rig_ready();
    let (client_id, console) = attach_console(&rig);
    let log = rig.service.call("session.log_start", r#"{"selector":"COM0"}"#);
    assert_eq!(log.get("ok"), Some(&PyValue::Bool(true)), "{log:?}");
    let log_path = log
        .get("log_path")
        .and_then(PyValue::as_str)
        .expect("log_path")
        .to_string();
    install_event_probe(&rig, "same-chunk-status-plain", "status");
    let enabled = rig
        .service
        .call("event.com_enable", r#"{"selector":"COM0"}"#);
    assert_eq!(enabled.get("ok"), Some(&PyValue::Bool(true)), "{enabled:?}");
    rig.device.clear_replies();
    rig.device.set_loopback(false);

    let prompt_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Password: ");
    wait_controlled_rx(
        &rig.device,
        prompt_start + b"Password: ".len(),
        "reader 在 deferred 輸入前開啟密碼窗口",
    );
    wait_console_contains(&console, b"Password: ", "console 收到密碼提示");

    let tx_start = rig.device.tx_len();
    let submitted = rig.service.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"hold","source":"agent:issue311-deferred","timeout_s":30}"#,
    );
    let cmd_id = submitted
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("前景命令 cmd_id");
    support::wait_until_within("前景命令佔住 human admission", Duration::from_secs(3), || {
        let state = rig
            .service
            .call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
        matches!(
            state.get("command").and_then(|row| row.get("status")).and_then(PyValue::as_str),
            Some("running")
        )
    });
    wait_tx(&rig, tx_start + b"hold\n".len(), "前景命令先送出 UART");

    let input = [RAW_SECRET.as_bytes(), b"\rstatus\r"].concat();
    console.push_input(&input);
    // 測試決定性（二）T5：以靜止判定（hub 已讀入並交給 actor、TX 已處理或停住）取代固定 100 ms。
    rig.service.settle();

    let prompt_rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"root@t:/# ");
    wait_controlled_rx(
        &rig.device,
        prompt_rx_start + b"root@t:/# ".len(),
        "完成前景命令並開始 deferred replay",
    );
    wait_console_contains(&console, b"root@t:/# ", "完成 prompt 到達 console");
    let expected_tx = [b"hold\n".as_slice(), input.as_slice()].concat();
    wait_tx(
        &rig,
        tx_start + expected_tx.len(),
        "同一個 deferred chunk 依 secret／普通行送入 UART",
    );
    support::wait_until_within("前景命令完成", Duration::from_secs(3), || {
        let state = rig
            .service
            .call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
        matches!(
            state.get("command").and_then(|row| row.get("status")).and_then(PyValue::as_str),
            Some("done")
        )
    });
    rig.service.settle();

    let echo = [RAW_SECRET.as_bytes(), b"\r\nstatus\r\n"].concat();
    let rx_start = rig.device.rx_bytes_read();
    let wal_rx_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let console_start = console.written().len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    rig.device.push_rx(&echo);
    wait_controlled_rx(
        &rig.device,
        rx_start + echo.len(),
        "reader 收到 deferred 密碼回顯及後續普通行",
    );
    wait_event_rule_completed(&rig, "o.same-chunk-status-plain", 1);
    rig.service.settle();

    let expected_rx = [vec![b'*'; RAW_SECRET.len()], b"\r\nstatus\r\n".to_vec()].concat();
    let expected_log = agent_log_bytes(&[vec![b'*'; RAW_SECRET.len()], b"\nstatus\n".to_vec()].concat());
    assert_eq!(rig.device.tx_since(tx_start), expected_tx, "UART 保留兩行原始輸入");
    assert_eq!(
        human_tx_payload(&rig, &client_id),
        b"status\r",
        "TX WAL 省略密碼本文與其換行，普通 status 行必須保留"
    );
    let meta_rows = secret_meta_rows_for(&rig, &client_id);
    assert_eq!(meta_rows.len(), 1, "同一輸入只有第一行各有一筆 secret META：{meta_rows:?}");
    assert_eq!(
        meta_rows[0]
            .get("meta")
            .and_then(|meta| meta.get("secret_len"))
            .and_then(PyValue::as_i64),
        Some((RAW_SECRET.len() + 1) as i64)
    );
    assert_eq!(
        &decode_rx_wal(&read_wal(&rig))[wal_rx_start..],
        expected_rx,
        "RX WAL 遮罩密碼行並原文發布後續普通行"
    );
    assert_eq!(
        &rig
            .service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .expect("raw.mirror.log")[mirror_start..],
        expected_rx,
        "RX mirror 遮罩密碼行並原文發布後續普通行"
    );
    assert_eq!(
        &console.written()[console_start..],
        expected_rx,
        "human console 遮罩密碼行並原文發布後續普通行"
    );
    wait_capture_len(&rig, &log_path, log_start + expected_log.len());
    assert_eq!(
        &std::fs::read_to_string(Path::new(&log_path))
            .expect("agent log")
            .as_bytes()[log_start..],
        expected_log,
        "agent log 遮罩密碼行並原文發布後續普通行"
    );
    assert_secret_sinks_clear(&rig, &console, &log_path, RAW_SECRET.as_bytes());
}

#[test]
fn issue312_f7_raw_actor_decision_survives_writer_window_open() {
    let rig = build_window_rig_ready();
    let (client_id, console) = attach_console(&rig);
    rig.device.set_loopback(false);
    rig.device
        .script_write(vec![FakeWriteStep::BlockForever]);

    let tx_start = rig.device.tx_len();
    console.push_input(b"alpha");
    rig.device.wait_blocked();
    console.push_input(b"beta");
    // 測試決定性（二）T5：以靜止判定（hub 已讀入並交給 actor、TX 已處理或停住）取代固定 100 ms。
    rig.service.settle();

    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Password: ");
    wait_controlled_rx(
        &rig.device,
        rx_start + b"Password: ".len(),
        "第二筆 raw 已被 actor 接收後才開啟密碼窗口",
    );
    wait_console_contains(
        &console,
        b"Password: ",
        "writer 暫停時 console 已收到密碼提示",
    );

    rig.device.release_block();
    wait_tx(
        &rig,
        tx_start + b"alpha".len() + b"beta".len(),
        "兩筆 actor 外窗口輸入都完整送入 UART",
    );
    rig.service.settle();
    assert_eq!(
        human_tx_payload(&rig, &client_id),
        b"alphabeta",
        "raw backlog 必須保留 actor 接收當下的明文判定"
    );
    assert!(
        secret_meta_rows_for(&rig, &client_id).is_empty(),
        "writer 晚點才看到的 password prompt 不得改寫既接收 raw 輸入"
    );
}

#[test]
fn issue312_f7_interactive_actor_decision_survives_writer_window_open() {
    let rig = build_window_rig_ready();
    let (raw_id, raw_console) = attach_console(&rig);
    let (line_id, line_console) = attach_console(&rig);
    assert_ne!(raw_id, line_id);
    rig.device.set_loopback(false);
    rig.device
        .on_tx_match("^vim$", Box::new(|_| b"vim\r\nroot@t:/# ".to_vec()));
    rig.device
        .script_write(vec![FakeWriteStep::BlockForever]);

    let tx_start = rig.device.tx_len();
    raw_console.push_input(b"busy");
    rig.device.wait_blocked();
    let detached = rig.service.call(
        "session.console_detach",
        &format!(r#"{{"selector":"COM0","client_id":"{raw_id}"}}"#),
    );
    assert_eq!(
        detached.get("ok"),
        Some(&PyValue::Bool(true)),
        "{detached:?}"
    );
    line_console.push_input(b"vim\r");
    support::wait_until_within(
        "vim 在 actor 出列時已建立 interactive lease",
        Duration::from_secs(3),
        || {
            let state = rig.service.call("session.get_state", r#"{"selector":"COM0"}"#);
            matches!(
                state.get("session").and_then(|value| value.get("interactive_session_id")),
                Some(PyValue::Str(_))
            )
        },
    );

    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Password: ");
    wait_controlled_rx(
        &rig.device,
        rx_start + b"Password: ".len(),
        "lease 建立後才開啟密碼窗口",
    );
    wait_console_contains(
        &line_console,
        b"Password: ",
        "writer 仍受阻時 console 收到密碼提示",
    );

    rig.device.release_block();
    wait_tx(
        &rig,
        tx_start + b"busy".len() + b"vim\n".len(),
        "blocked writer 依序送出 raw 與 interactive line",
    );
    rig.service.settle();
    assert_eq!(
        human_tx_payload(&rig, &line_id),
        b"vim\n",
        "interactive writer 必須沿用 actor 的明文判定"
    );
    assert!(
        secret_meta_rows_for(&rig, &line_id).is_empty(),
        "窗口在 actor 判定後開啟不得讓 interactive TX 產生 secret META"
    );
    let state = rig
        .service
        .call("session.get_state", r#"{"selector":"COM0"}"#);
    assert!(
        matches!(
            state
                .get("session")
                .and_then(|value| value.get("interactive_session_id")),
            Some(PyValue::Str(_))
        ),
        "actor 建立的 lease 決策不得被晚到窗口撤銷：{state:?}"
    );
}

#[test]
fn issue312_f7_partial_echo_line_end_masks_prefix_in_rx_order() {
    let (rig, client_id, console, log_path) = prompted_secret_rig();
    install_event_probe(&rig, "partial-prefix-after-line", "Access granted");
    install_event_probe(&rig, "partial-prefix-mismatch", "root@t:/#");
    install_event_probe(&rig, "partial-window-masked", "***");
    rig.device.set_loopback(false);
    let tx_start = rig.device.tx_len();
    submit_blocked_secret(&rig, &console);

    let console_start = console.written().len();
    let wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    let prefix = &RAW_SECRET.as_bytes()[..3];

    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(prefix);
    wait_controlled_rx(
        &rig.device,
        rx_start + prefix.len(),
        "writer 在途時 reader 收到 secret 部分 echo",
    );
    rig.device.push_rx(b"\r\n");
    wait_controlled_rx(
        &rig.device,
        rx_start + prefix.len() + 2,
        "reader 收到部分 echo 後的行尾",
    );
    // fake 讀取計數只代表 reader 已從 fake 取走 bytes，不代表 daemon 已遮罩並發布；主機忙時 reader 可能在
    // 讀出後、遮罩前被搶占，先釋放 writer 會讓輸入行尾在 RX 行尾之前回報，變成另一種順序（rc.2 Windows 重現）。
    // 釋放 writer 前改等 reader 已把這個 RX 行尾發布到 WAL 與 human console，判準不變。
    support::wait_until_within(
        "writer 釋放前 reader 已發布部分 echo 後的 RX 行尾",
        Duration::from_secs(3),
        || {
            let console_tail = console.written()[console_start..].to_vec();
            let wal_tail = decode_rx_wal(&read_wal(&rig))[wal_start..].to_vec();
            console_tail.windows(2).any(|pair| pair == b"\r\n")
                && wal_tail.windows(2).any(|pair| pair == b"\r\n")
        },
    );
    rig.device.release_block();
    wait_tx(
        &rig,
        tx_start + RAW_SECRET.len() + 1,
        "在途 secret 與輸入行尾完成寫入",
    );
    wait_secret_meta_count(&rig, &client_id, 1);

    let ordinary_output = b"Access granted\r\n";
    rig.device.push_rx(ordinary_output);
    wait_controlled_rx(
        &rig.device,
        rx_start + prefix.len() + 2 + ordinary_output.len(),
        "輸入行尾寫出後，下一個 DUT 行仍在窗口內",
    );
    let next_prompt = b"root@t:/# \r\n";
    rig.device.push_rx(next_prompt);
    wait_controlled_rx(
        &rig.device,
        rx_start + prefix.len() + 2 + ordinary_output.len() + next_prompt.len(),
        "窗口內第一個 RX 換行後下一個 prompt 保持原文",
    );
    wait_event_rule_recorded(&rig, "o.partial-window-masked", 2);
    wait_event_rule_recorded(&rig, "o.partial-prefix-mismatch", 1);
    rig.service.settle();

    let console_rx = console.written()[console_start..].to_vec();
    let wal_rx = decode_rx_wal(&read_wal(&rig))[wal_start..].to_vec();
    let log_rx = std::fs::read_to_string(Path::new(&log_path))
        .expect("agent log")
        .as_bytes()[log_start..]
        .to_vec();
    let event_tail = rig.service.call("event.tail", r#"{"n":-1}"#);
    let event_matches = match event_tail.get("entries") {
        Some(PyValue::List(rows)) => rows
            .iter()
            .filter(|row| {
                row.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                    && matches!(
                        row.get("rule_id").and_then(PyValue::as_str),
                        Some("o.partial-window-masked" | "o.partial-prefix-mismatch")
                    )
            })
            .filter_map(|row| {
                row.get("matched_text")
                    .and_then(PyValue::as_str)
                    .map(str::to_owned)
            })
            .collect::<Vec<_>>(),
        other => panic!("event.tail entries: {other:?}"),
    };
    let events = match event_tail.get("entries") {
        Some(PyValue::List(rows)) => rows,
        other => panic!("event.tail entries: {other:?}"),
    };
    assert!(
        !events.iter().any(|row| {
            row.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                && row.get("rule_id").and_then(PyValue::as_str)
                    == Some("o.partial-prefix-after-line")
        }),
        "窗口結束前的 Access granted 不得以明文觸發 event"
    );

    let expected = [
        b"***\r\n".as_slice(),
        vec![b'*'; ordinary_output.len() - 2].as_slice(),
        b"\r\nroot@t:/# \r\n".as_slice(),
    ]
    .concat();
    let expected_log = agent_log_bytes(&[
        b"***\n".as_slice(),
        vec![b'*'; ordinary_output.len() - 2].as_slice(),
        b"\nroot@t:/# \n".as_slice(),
    ]
    .concat());
    assert_eq!(wal_rx, expected, "RX WAL 必須維持遮罩前綴、行尾、後續資料順序");
    assert_eq!(
        console_rx, expected,
        "human console 必須維持遮罩前綴、行尾、後續資料順序"
    );
    assert_eq!(
        log_rx, expected_log,
        "agent log 必須維持遮罩前綴、行尾、後續資料順序"
    );
    assert_eq!(
        event_matches,
        vec![
            "***".to_string(),
            "***".to_string(),
            "root@t:/#".to_string(),
        ],
        "event sink 必須先看到兩段窗口遮罩輸出，再看到窗口外 prompt 原文"
    );
    assert_secret_sinks_clear(&rig, &console, &log_path, RAW_SECRET.as_bytes());
}

#[test]
fn issue312_f7_overflow_keeps_masking_across_registered_secret_lines() {
    const SECRET_LEN: usize = 600;

    let (rig, client_id, console, log_path) = prompted_secret_rig();
    rig.device.set_loopback(false);
    install_event_probe(&rig, "overflow-first-secret-plain", &"A".repeat(16));
    install_event_probe(&rig, "overflow-second-secret-plain", &"B".repeat(16));
    install_event_probe(&rig, "overflow-secret-masked", "***");

    let first = vec![b'A'; SECRET_LEN];
    let second = vec![b'B'; SECRET_LEN];
    let input = [first.as_slice(), b"\r", second.as_slice()].concat();
    let tx_start = rig.device.tx_len();
    let first_line = [first.as_slice(), b"\r"].concat();
    console.push_input(&first_line);
    wait_tx(&rig, tx_start + first_line.len(), "第一筆已分類 secret 送入 UART");
    wait_secret_meta_count(&rig, &client_id, 1);
    push_next_password_prompt(&rig, &console);
    console.push_input(&second);
    wait_tx(&rig, tx_start + input.len(), "兩筆已分類 secret 依序送入 UART");
    wait_secret_meta_count(&rig, &client_id, 2);
    let meta_lengths = secret_meta_rows_for(&rig, &client_id)
        .iter()
        .filter_map(|row| {
            row.get("meta")
                .and_then(|meta| meta.get("secret_len"))
                .and_then(PyValue::as_i64)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        meta_lengths,
        vec![(SECRET_LEN + 1) as i64, SECRET_LEN as i64]
    );
    assert_eq!(human_tx_payload(&rig, &client_id), b"");

    let console_start = console.written().len();
    let wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();

    let first_echo = [first.as_slice(), b"\r\n"].concat();
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(&first_echo);
    wait_controlled_rx(
        &rig.device,
        rx_start + first_echo.len(),
        "第一筆超限 secret echo 與行尾已由 reader 消耗",
    );
    wait_event_rule_completed(&rig, "o.overflow-secret-masked", 1);
    let second_echo = [second.as_slice(), b"\r\n"].concat();
    rig.device.push_rx(&second_echo);
    wait_controlled_rx(
        &rig.device,
        rx_start + first_echo.len() + second_echo.len(),
        "第一個行尾後仍須遮罩第二筆超限 secret echo",
    );
    wait_event_rule_completed(&rig, "o.overflow-secret-masked", 2);
    rig.service.settle();

    let expected_rx = [
        vec![b'*'; SECRET_LEN],
        b"\r\n".to_vec(),
        vec![b'*'; SECRET_LEN],
        b"\r\n".to_vec(),
    ]
    .concat();
    let expected_log = agent_log_bytes(&[
        vec![b'*'; SECRET_LEN],
        b"\n".to_vec(),
        vec![b'*'; SECRET_LEN],
        b"\n".to_vec(),
    ]
    .concat());
    assert_eq!(
        decode_rx_wal(&read_wal(&rig))[wal_start..],
        expected_rx,
        "RX WAL 必須跨已登記的多筆 secret 行維持 fail-safe 遮罩"
    );
    assert_eq!(
        &rig
            .service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .expect("raw.mirror.log")[mirror_start..],
        expected_rx,
        "raw.mirror.log 必須跨已登記的多筆 secret 行維持 fail-safe 遮罩"
    );
    assert_eq!(
        console.written()[console_start..],
        expected_rx,
        "human console 必須跨已登記的多筆 secret 行維持 fail-safe 遮罩"
    );
    assert_eq!(
        std::fs::read_to_string(Path::new(&log_path))
            .expect("agent log")
            .as_bytes()[log_start..],
        expected_log,
        "agent log 必須跨已登記的多筆 secret 行維持 fail-safe 遮罩"
    );
    let event_tail = rig.service.call("event.tail", r#"{"n":-1}"#);
    let events = match event_tail.get("entries") {
        Some(PyValue::List(events)) => events,
        other => panic!("event.tail entries: {other:?}"),
    };
    assert!(
        !events.iter().any(|event| {
            event.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                && matches!(
                    event.get("rule_id").and_then(PyValue::as_str),
                    Some("o.overflow-first-secret-plain" | "o.overflow-second-secret-plain")
                )
        }),
        "event sink 不得收到超限 secret 明文：{events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| {
                event.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                    && event.get("rule_id").and_then(PyValue::as_str)
                        == Some("o.overflow-secret-masked")
            })
            .count(),
        2,
        "event sink 必須收到兩行遮罩輸出：{events:?}"
    );
    assert_secret_sinks_clear(&rig, &console, &log_path, &first);
    assert_secret_sinks_clear(&rig, &console, &log_path, &second);
}

#[test]
fn issue312_f7_queued_matcher_preserves_partial_secret_for_later_echo() {
    let (rig, client_id, console, log_path) = prompted_secret_rig();
    rig.device.set_loopback(false);
    install_event_probe(&rig, "queued-first-secret-plain", "alpha");
    install_event_probe(&rig, "queued-second-secret-plain", "bravo");
    install_event_probe(&rig, "queued-secret-masked", "**");

    let input = b"alpha\rbravo";
    let tx_start = rig.device.tx_len();
    console.push_input(b"alpha\r");
    wait_tx(&rig, tx_start + b"alpha\r".len(), "第一筆已分類 secret 送入 UART");
    wait_secret_meta_count(&rig, &client_id, 1);
    push_next_password_prompt(&rig, &console);
    console.push_input(b"bravo");
    wait_tx(&rig, tx_start + input.len(), "已分類 alpha 與 bravo 依序送入 UART");
    wait_secret_meta_count(&rig, &client_id, 2);
    let meta_lengths = secret_meta_rows_for(&rig, &client_id)
        .iter()
        .filter_map(|row| {
            row.get("meta")
                .and_then(|meta| meta.get("secret_len"))
                .and_then(PyValue::as_i64)
        })
        .collect::<Vec<_>>();
    assert_eq!(meta_lengths, vec![6, 5]);
    assert_eq!(human_tx_payload(&rig, &client_id), b"");

    let console_start = console.written().len();
    let wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    let echoes: [&[u8]; 3] = [b"al\r\n", b"alpha\r\n", b"bravo\r\n"];
    let rx_start = rig.device.rx_bytes_read();
    let mut expected_read = rx_start;
    for (index, echo) in echoes.iter().enumerate() {
        rig.device.push_rx(echo);
        expected_read += echo.len();
        wait_controlled_rx(
            &rig.device,
            expected_read,
            [
                "reader 收到第一筆 secret 的部分 echo 與行尾",
                "reader 收到第一筆 secret 延後的完整重繪",
                "reader 收到第二筆 secret echo",
            ][index],
        );
        wait_event_rule_completed(&rig, "o.queued-secret-masked", index + 1);
    }
    rig.service.settle();

    let expected_rx = b"**\r\n*****\r\n*****\r\n".to_vec();
    let expected_log = agent_log_bytes(b"**\n*****\n*****\n");
    assert_eq!(
        decode_rx_wal(&read_wal(&rig))[wal_start..],
        expected_rx,
        "RX WAL 必須保留部分 echo 前綴遮罩，並依序辨識 alpha、bravo"
    );
    assert_eq!(
        &rig
            .service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .expect("raw.mirror.log")[mirror_start..],
        expected_rx,
        "raw.mirror.log 必須維持遮罩後的 RX 位元組順序"
    );
    assert_eq!(
        console.written()[console_start..],
        expected_rx,
        "human console 必須維持遮罩後的 RX 位元組順序"
    );
    assert_eq!(
        std::fs::read_to_string(Path::new(&log_path))
            .expect("agent log")
            .as_bytes()[log_start..],
        expected_log,
        "agent log 必須維持遮罩後的行序"
    );
    let event_tail = rig.service.call("event.tail", r#"{"n":-1}"#);
    let events = match event_tail.get("entries") {
        Some(PyValue::List(events)) => events,
        other => panic!("event.tail entries: {other:?}"),
    };
    assert!(
        !events.iter().any(|event| {
            event.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                && matches!(
                    event.get("rule_id").and_then(PyValue::as_str),
                    Some("o.queued-first-secret-plain" | "o.queued-second-secret-plain")
                )
        }),
        "event sink 不得收到未遮罩的 secret：{events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| {
                event.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                    && event.get("rule_id").and_then(PyValue::as_str)
                        == Some("o.queued-secret-masked")
            })
            .count(),
        3,
        "event sink 必須依序看到三行遮罩輸出：{events:?}"
    );
    assert_secret_sinks_clear(&rig, &console, &log_path, b"alpha");
    assert_secret_sinks_clear(&rig, &console, &log_path, b"bravo");
}

#[test]
fn issue312_f7_overflow_repaint_keeps_later_secret_echo_masked() {
    const SECRET_LEN: usize = 600;

    let (rig, client_id, console, log_path) = prompted_secret_rig();
    rig.device.set_loopback(false);
    install_event_probe(&rig, "overflow-repaint-first-plain", &"A".repeat(16));
    install_event_probe(&rig, "overflow-repaint-second-plain", &"B".repeat(16));
    install_event_probe(&rig, "overflow-repaint-masked", "***");
    install_event_probe(&rig, "overflow-repaint-output-plain", "Access granted");

    let first = vec![b'A'; SECRET_LEN];
    let second = vec![b'B'; SECRET_LEN];
    let first_line = [first.as_slice(), b"\r"].concat();
    let second_line = [second.as_slice(), b"\r"].concat();
    let input = [first_line.as_slice(), second_line.as_slice()].concat();
    let tx_start = rig.device.tx_len();
    console.push_input(&first_line);
    wait_tx(
        &rig,
        tx_start + first_line.len(),
        "第一筆超限 secret 已送入 UART",
    );
    wait_secret_meta_count(&rig, &client_id, 1);

    let first_console_start = console.written().len();
    let first_wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let first_mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let first_log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    let first_echo = [first.as_slice(), b"\r\n"].concat();
    let first_rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(&first_echo);
    wait_controlled_rx(
        &rig.device,
        first_rx_start + first_echo.len(),
        "reader 收到第一筆超限 secret echo 與行尾",
    );
    wait_event_rule_completed(&rig, "o.overflow-repaint-masked", 1);
    rig.service.settle();

    let first_expected_rx = [vec![b'*'; SECRET_LEN], b"\r\n".to_vec()].concat();
    let first_expected_log = agent_log_bytes(&[vec![b'*'; SECRET_LEN], b"\n".to_vec()].concat());
    assert_human_echo_outputs(
        &rig,
        &console,
        &log_path,
        first_wal_start,
        first_mirror_start,
        first_console_start,
        first_log_start,
        &first_expected_rx,
        &first_expected_rx,
        Some(&first_expected_log),
        "overflow-repaint-masked",
        1,
        &["overflow-repaint-first-plain", "overflow-repaint-second-plain"],
    );

    push_next_password_prompt(&rig, &console);
    console.push_input(&second_line);
    wait_tx(
        &rig,
        tx_start + input.len(),
        "第二筆超限 secret 已送入 UART",
    );
    wait_secret_meta_count(&rig, &client_id, 2);

    let prompt_log_len = agent_log_bytes(b"\nPassword: ").len();
    wait_capture_len(
        &rig,
        &log_path,
        first_log_start + first_expected_log.len() + prompt_log_len,
    );
    let second_console_start = console.written().len();
    let second_wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let second_mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let second_log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    let ordinary_output = b"Access granted\r\n";
    let second_echo = [second.as_slice(), b"\r\n"].concat();
    let echoes = [
        second_echo,
        ordinary_output.to_vec(),
    ];
    let rx_start = rig.device.rx_bytes_read();
    let mut expected_read = rx_start;
    for echo in &echoes {
        rig.device.push_rx(echo);
        expected_read += echo.len();
        wait_controlled_rx(
            &rig.device,
            expected_read,
            "reader 收到第二筆 secret echo 與後續一般輸出",
        );
    }
    wait_for_mask_or_plain_event(
        &rig,
        "overflow-repaint-masked",
        2,
        &[
            "overflow-repaint-first-plain",
            "overflow-repaint-second-plain",
            "overflow-repaint-output-plain",
        ],
    );
    wait_event_rule_recorded(&rig, "o.overflow-repaint-output-plain", 1);
    rig.service.settle();

    let expected_rx = [
        vec![b'*'; SECRET_LEN],
        b"\r\n".to_vec(),
        ordinary_output.to_vec(),
    ]
    .concat();
    let expected_log = agent_log_bytes(&[
        vec![b'*'; SECRET_LEN],
        b"\n".to_vec(),
        b"Access granted\n".to_vec(),
    ]
    .concat());
    assert_human_echo_outputs(
        &rig,
        &console,
        &log_path,
        second_wal_start,
        second_mirror_start,
        second_console_start,
        second_log_start,
        &expected_rx,
        &expected_rx,
        Some(&expected_log),
        "overflow-repaint-masked",
        2,
        &["overflow-repaint-first-plain", "overflow-repaint-second-plain"],
    );
    assert_eq!(secret_meta_rows_for(&rig, &client_id).len(), 2);
    assert_eq!(human_tx_payload(&rig, &client_id), b"");
    assert_secret_sinks_clear(&rig, &console, &log_path, &first);
    assert_secret_sinks_clear(&rig, &console, &log_path, &second);
}

#[test]
fn issue312_f7_queued_matcher_masks_later_secret_before_earlier_echo() {
    let (rig, client_id, console, log_path) = prompted_secret_rig();
    rig.device.set_loopback(false);
    install_event_probe(&rig, "queued-reverse-first-plain", "alpha");
    install_event_probe(&rig, "queued-reverse-second-plain", "bravo");
    install_event_probe(&rig, "queued-reverse-masked", "**");

    let input = b"alpha\rbravo";
    let tx_start = rig.device.tx_len();
    console.push_input(b"alpha\r");
    wait_tx(&rig, tx_start + b"alpha\r".len(), "第一筆已分類 secret 送入 UART");
    wait_secret_meta_count(&rig, &client_id, 1);
    push_next_password_prompt(&rig, &console);
    console.push_input(b"bravo");
    wait_tx(&rig, tx_start + input.len(), "已分類 alpha 與 bravo 依序送入 UART");
    wait_secret_meta_count(&rig, &client_id, 2);
    assert_eq!(human_tx_payload(&rig, &client_id), b"");

    let console_start = console.written().len();
    let wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    let echoes: [&[u8]; 3] = [b"al\r\n", b"bravo\r\n", b"alpha\r\n"];
    let rx_start = rig.device.rx_bytes_read();
    let mut expected_read = rx_start;
    for echo in &echoes {
        rig.device.push_rx(echo);
        expected_read += echo.len();
        wait_controlled_rx(
            &rig.device,
            expected_read,
            "reader 收到第一筆部分 echo、第二筆完整 echo 與延後的第一筆",
        );
    }
    wait_for_mask_or_plain_event(
        &rig,
        "queued-reverse-masked",
        echoes.len(),
        &["queued-reverse-first-plain", "queued-reverse-second-plain"],
    );
    rig.service.settle();

    assert_human_echo_outputs(
        &rig,
        &console,
        &log_path,
        wal_start,
        mirror_start,
        console_start,
        log_start,
        b"**\r\n*****\r\n*****\r\n",
        b"**\r\n*****\r\n*****\r\n",
        Some(&agent_log_bytes(b"**\n*****\n*****\n")),
        "queued-reverse-masked",
        echoes.len(),
        &["queued-reverse-first-plain", "queued-reverse-second-plain"],
    );
    assert_eq!(secret_meta_rows_for(&rig, &client_id).len(), 2);
}

#[test]
fn issue312_f7_overflow_protection_survives_prompt_generation_change() {
    const SECRET_LEN: usize = 1100;

    let (rig, client_id, console, log_path) = prompted_secret_rig();
    rig.device.set_loopback(false);
    let first_prefix = "A".repeat(16);
    install_event_probe(&rig, "generation-old-secret-plain", &first_prefix);
    install_event_probe(&rig, "generation-new-secret-plain", "new-secret");
    install_event_probe(&rig, "generation-secret-masked", "***");

    let old_secret = vec![b'A'; SECRET_LEN];
    let first_input = [old_secret.as_slice(), b"\r"].concat();
    let tx_start = rig.device.tx_len();
    rig.device
        .script_write(vec![FakeWriteStep::BlockForever]);
    console.push_input(&first_input);
    rig.device.wait_blocked();

    let prompt = b"\r\nPassword: ";
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(prompt);
    wait_controlled_rx(
        &rig.device,
        rx_start + prompt.len(),
        "舊 secret TX 在途時 reader 收到新 password generation",
    );
    wait_rx_published_and_processed(&rig, "舊 secret TX 在途時新 password generation 已生效");

    rig.device.release_block();
    wait_tx(
        &rig,
        tx_start + first_input.len(),
        "舊 generation 的超限 secret TX 完成",
    );
    let second_input = b"new-secret\r";
    let second_tx_start = rig.device.tx_len();
    console.push_input(second_input);
    wait_tx(
        &rig,
        second_tx_start + second_input.len(),
        "新 generation secret TX 完成",
    );
    wait_secret_meta_count(&rig, &client_id, 2);
    assert_eq!(
        secret_meta_rows_for(&rig, &client_id)
            .iter()
            .filter_map(|row| {
                row.get("meta")
                    .and_then(|meta| meta.get("secret_len"))
                    .and_then(PyValue::as_i64)
            })
            .collect::<Vec<_>>(),
        vec![(SECRET_LEN + 1) as i64, (b"new-secret".len() + 1) as i64],
        "兩個 prompt generation 都應維持 secret TX META"
    );

    let console_start = console.written().len();
    let wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    let old_echo = [old_secret.as_slice(), b"\r\n"].concat();
    let expected_read = rig.device.rx_bytes_read() + old_echo.len();
    rig.device.push_rx(&old_echo);
    wait_controlled_rx(
        &rig.device,
        expected_read,
        "新 generation 登記後 reader 收到舊 generation secret echo",
    );
    wait_for_mask_or_plain_event(
        &rig,
        "generation-secret-masked",
        1,
        &["generation-old-secret-plain"],
    );
    rig.service.settle();

    let expected_rx = [vec![b'*'; SECRET_LEN], b"\r\n".to_vec()].concat();
    let expected_log = agent_log_bytes(&[vec![b'*'; SECRET_LEN], b"\n".to_vec()].concat());
    assert_human_echo_outputs(
        &rig,
        &console,
        &log_path,
        wal_start,
        mirror_start,
        console_start,
        log_start,
        &expected_rx,
        &expected_rx,
        Some(&expected_log),
        "generation-secret-masked",
        1,
        &["generation-old-secret-plain", "generation-new-secret-plain"],
    );
    assert_secret_sinks_clear(&rig, &console, &log_path, &old_secret);
}

#[test]
fn issue312_would_block_human_tx_keeps_rx_and_shutdown_moving() {
    let first_line = b"unblocked-input-123";
    let first_line_masked = "*".repeat(first_line.len());
    let (rig, _client_id, console, log_path) = prompted_secret_rig_with_probes(&[
        ("blocked-progress-plain", "unblocked-input-123"),
        ("blocked-progress-masked", &first_line_masked),
    ]);
    rig.device
        .script_write(vec![FakeWriteStep::AcceptThenWouldBlock(0)]);

    let tx_start = rig.device.tx_len();
    console.push_input(&[RAW_SECRET.as_bytes(), b"\r"].concat());
    assert!(
        rig.device.wait_paused(Duration::from_secs(3)),
        "human TX 應在 0 bytes 已送出時停在 would-block"
    );
    assert_eq!(
        rig.device.tx_since(tx_start),
        b"",
        "would-block 期間不得已送出任何 secret byte"
    );

    let second_line = b"later-output";
    let progress = [
        first_line.as_slice(),
        b"\r\n".as_slice(),
        second_line.as_slice(),
        b"\r\n".as_slice(),
    ]
    .concat();
    let expected_rx = [
        vec![b'*'; first_line.len()],
        b"\r\n".to_vec(),
        vec![b'*'; second_line.len()],
        b"\r\n".to_vec(),
    ]
    .concat();
    let expected_log = agent_log_bytes(&[
        vec![b'*'; first_line.len()],
        b"\n".to_vec(),
        vec![b'*'; second_line.len()],
        b"\n".to_vec(),
    ]
    .concat());
    let wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let console_start = console.written().len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(&progress);
    wait_controlled_rx(
        &rig.device,
        rx_start + progress.len(),
        "0-byte would-block 期間 reader 消費完所有 DUT 輸出",
    );
    assert_eq!(
        rig.device.rx_bytes_read(),
        rx_start + progress.len(),
        "reader 消費的 RX byte 數必須與 DUT 輸入相同"
    );
    wait_event_rule_completed(&rig, "o.blocked-progress-masked", 1);
    assert_human_echo_outputs(
        &rig,
        &console,
        &log_path,
        wal_start,
        mirror_start,
        console_start,
        log_start,
        &expected_rx,
        &expected_rx,
        Some(&expected_log),
        "blocked-progress-masked",
        1,
        &["blocked-progress-plain"],
    );
    assert_eq!(
        rig.device.tx_since(tx_start),
        b"",
        "DUT RX 前進期間 secret TX 仍須維持 0 bytes"
    );

    let manager = rig.service.mgr.clone();
    let stop = thread::spawn(move || manager.shutdown(Duration::from_secs(3)));
    let drained = stop.join().expect("shutdown thread 不應 panic");
    if !drained.iter().all(|(_, ok)| *ok) {
        rig.device.release_pause();
    }

    assert!(
        rig.device.rx_bytes_read() >= rx_start + progress.len(),
        "TX writer 等待可寫期間，reader 必須持續前進"
    );
    assert!(
        drained.iter().all(|(_, ok)| *ok),
        "TX would-block 後 shutdown 應收斂：{drained:?}"
    );
}

#[test]
fn issue312_partial_write_would_block_keeps_rx_and_shutdown_moving() {
    let progress_line = b"partial-write-progress";
    let masked_probe = "*".repeat(progress_line.len());
    let (rig, _client_id, console, log_path) = prompted_secret_rig_with_probes(&[
        ("partial-progress-plain", "partial-write-progress"),
        ("partial-progress-masked", &masked_probe),
    ]);
    rig.device.set_loopback(false);
    rig.device
        .script_write(vec![FakeWriteStep::AcceptThenWouldBlock(3)]);

    let tx_start = rig.device.tx_len();
    console.push_input(&[RAW_SECRET.as_bytes(), b"\r"].concat());
    assert!(
        rig.device.wait_paused(Duration::from_secs(3)),
        "human TX 應在接受前綴後停在 would-block"
    );
    assert_eq!(
        rig.device.tx_since(tx_start),
        &RAW_SECRET.as_bytes()[..3],
        "would-block 前只能確認前三個 secret bytes"
    );

    let progress = [progress_line.as_slice(), b"\r\n".as_slice()].concat();
    let expected_rx = [vec![b'*'; progress_line.len()], b"\r\n".to_vec()].concat();
    let expected_log = agent_log_bytes(&[vec![b'*'; progress_line.len()], b"\n".to_vec()].concat());
    let wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let console_start = console.written().len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(&progress);
    wait_controlled_rx(
        &rig.device,
        rx_start + progress.len(),
        "部分 TX would-block 期間 reader 消費完整 DUT 輸出",
    );
    assert_eq!(
        rig.device.rx_bytes_read(),
        rx_start + progress.len(),
        "部分 TX would-block 期間 reader 必須消費相同數量的 RX bytes"
    );
    wait_event_rule_completed(&rig, "o.partial-progress-masked", 1);
    assert_human_echo_outputs(
        &rig,
        &console,
        &log_path,
        wal_start,
        mirror_start,
        console_start,
        log_start,
        &expected_rx,
        &expected_rx,
        Some(&expected_log),
        "partial-progress-masked",
        1,
        &["partial-progress-plain"],
    );
    assert_eq!(
        rig.device.tx_since(tx_start),
        &RAW_SECRET.as_bytes()[..3],
        "RX 前進期間 writer 仍須停在已接受的前三個 secret bytes"
    );

    let manager = rig.service.mgr.clone();
    let stop = thread::spawn(move || manager.shutdown(Duration::from_secs(3)));
    let drained = stop.join().expect("shutdown thread 不應 panic");
    if !drained.iter().all(|(_, ok)| *ok) {
        rig.device.release_pause();
    }
    assert_eq!(
        rig.device.rx_bytes_read(),
        rx_start + progress.len(),
        "shutdown 前 reader 已完整前進"
    );
    assert!(
        drained.iter().all(|(_, ok)| *ok),
        "部分 TX would-block 時、手動解除 pause 前 shutdown 應收斂：{drained:?}"
    );
}

#[test]
fn issue312_window_reader_line_end_before_writer_return_masks_one_more_line() {
    let access_content = b"Access granted: DUT is ready";
    let masked_access_probe = "*".repeat(access_content.len());
    let (rig, client_id, console, log_path) = prompted_secret_rig_with_probes(&[
        ("interleave-access-plain", "Access granted"),
        ("interleave-access-masked", &masked_access_probe),
        ("interleave-prompt-plain", "root@t:/#"),
        ("interleave-general-plain", "ordinary-output"),
    ]);
    rig.device.set_loopback(false);
    rig.device
        .script_write(vec![FakeWriteStep::AcceptThenWouldBlock(RAW_SECRET.len() + 1)]);

    let tx_start = rig.device.tx_len();
    let tx = [RAW_SECRET.as_bytes(), b"\r"].concat();
    console.push_input(&tx);
    assert!(
        rig.device.wait_paused(Duration::from_secs(3)),
        "writer 應在 UART 已接受 secret 與換行後、write_gated 返回前暫停"
    );
    wait_tx(
        &rig,
        tx_start + tx.len(),
        "受控交錯點確認 UART 已接受 secret 與換行",
    );
    assert_eq!(
        rig.device.tx_since(tx_start),
        tx,
        "writer 暫停時 UART 應已接受完整 secret TX 與 CR"
    );

    let wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let console_start = console.written().len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    let first_echo = [vec![b'*'; RAW_SECRET.len()], b"\r\n".to_vec()].concat();
    let first_echo_log = agent_log_bytes(&[vec![b'*'; RAW_SECRET.len()], b"\n".to_vec()].concat());
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(&[RAW_SECRET.as_bytes(), b"\r\n"].concat());
    wait_controlled_rx(
        &rig.device,
        rx_start + RAW_SECRET.len() + 2,
        "writer 尚未返回時 reader 已處理密碼回顯行尾",
    );
    support::wait_until_within("writer 未返回時 echo 已進入四個 RX 出口", Duration::from_secs(3), || {
        let wal = decode_rx_wal(&read_wal(&rig));
        let mirror = rig
            .service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .unwrap_or_default();
        let console_bytes = console.written();
        let log = std::fs::read_to_string(Path::new(&log_path)).unwrap_or_default();
        wal.get(wal_start..) == Some(first_echo.as_slice())
            && mirror.get(mirror_start..) == Some(first_echo.as_slice())
            && console_bytes.get(console_start..) == Some(first_echo.as_slice())
            && log.as_bytes().get(log_start..) == Some(first_echo_log.as_slice())
    });
    wait_event_rule_completed(&rig, "o.racy-secret-masked", 1);
    assert!(
        rig.device.wait_paused(Duration::from_millis(1)),
        "writer 必須仍停在 UART 寫出後、write_gated 返回前"
    );
    assert_human_echo_outputs(
        &rig,
        &console,
        &log_path,
        wal_start,
        mirror_start,
        console_start,
        log_start,
        &first_echo,
        &first_echo,
        Some(&first_echo_log),
        "racy-secret-masked",
        1,
        &["racy-secret-plain", "interleave-access-plain"],
    );

    rig.device.release_pause();
    wait_tx(&rig, tx_start + tx.len(), "解除 pause 後 secret writer 返回");
    wait_secret_meta_count(&rig, &client_id, 1);

    let follow_wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let follow_mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let follow_console_start = console.written().len();
    let follow_log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    let extra_masked = [access_content.as_slice(), b"\r\n".as_slice()].concat();
    let prompt_and_output = b"root@t:/#\r\nordinary-output\r\n";
    let echo_start = rig.device.rx_bytes_read();
    rig.device.push_rx(&extra_masked);
    wait_controlled_rx(
        &rig.device,
        echo_start + extra_masked.len(),
        "writer 返回後僅多遮一行一般輸出",
    );
    wait_event_rule_completed(&rig, "o.interleave-access-masked", 1);
    let prompt_start = rig.device.rx_bytes_read();
    rig.device.push_rx(prompt_and_output);
    wait_controlled_rx(
        &rig.device,
        prompt_start + prompt_and_output.len(),
        "多遮一行結束後 prompt 與一般輸出經 reader",
    );
    rig.service.settle();

    let expected_follow_rx = [
        vec![b'*'; access_content.len()],
        b"\r\n".to_vec(),
        prompt_and_output.to_vec(),
    ]
    .concat();
    let expected_log = agent_log_bytes(&[
        vec![b'*'; access_content.len()],
        b"\n".to_vec(),
        b"root@t:/#\nordinary-output\n".to_vec(),
    ]
    .concat());
    assert_human_echo_outputs(
        &rig,
        &console,
        &log_path,
        follow_wal_start,
        follow_mirror_start,
        follow_console_start,
        follow_log_start,
        &expected_follow_rx,
        &expected_follow_rx,
        Some(&expected_log),
        "interleave-access-masked",
        1,
        &["interleave-access-plain"],
    );
    wait_event_rule_completed(&rig, "o.interleave-prompt-plain", 1);
    wait_event_rule_completed(&rig, "o.interleave-general-plain", 1);
}

#[test]
fn issue312_rx_line_end_during_human_tx_would_block_keeps_secret_matcher() {
    let (rig, client_id, console, log_path) = prompted_secret_rig();
    rig.device.set_loopback(false);
    rig.device
        .script_write(vec![FakeWriteStep::AcceptThenWouldBlock(3)]);

    let tx_start = rig.device.tx_len();
    console.push_input(&[RAW_SECRET.as_bytes(), b"\r"].concat());
    assert!(
        rig.device.wait_paused(Duration::from_secs(3)),
        "human TX 應停在前 3 bytes 已接受、剩餘可重試"
    );

    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\n");
    wait_console_contains(&console, b"\r\n", "writer 阻塞時 RX 行尾仍發布");
    assert!(
        rig.device.rx_bytes_read() >= rx_start + 2,
        "reader 必須先消費先於 TX 完成的行尾"
    );

    rig.device.release_pause();
    wait_tx(
        &rig,
        tx_start + RAW_SECRET.len() + 1,
        "would-block 解除後 secret TX 完成",
    );
    wait_secret_meta_count(&rig, &client_id, 1);

    let echo_start = rig.device.rx_bytes_read();
    for (index, byte) in RAW_SECRET.bytes().chain(b"\r\n".iter().copied()).enumerate() {
        rig.device.push_rx(&[byte]);
        support::wait_until_within(
            "writer 返回後逐 byte DUT echo 經 reader",
            Duration::from_secs(3),
            || rig.device.rx_bytes_read() > echo_start + index,
        );
    }
    wait_for_masked_echo(&log_path);
    assert_secret_sinks_clear(&rig, &console, &log_path, RAW_SECRET.as_bytes());
}

#[test]
fn issue312_echo_registration_over_1024_masks_the_entire_rx_line() {
    let rig = build_window_rig();
    let (client_id, console) = attach_console(&rig);
    let log = rig.service.call("session.log_start", r#"{"selector":"COM0"}"#);
    assert_eq!(log.get("ok"), Some(&PyValue::Bool(true)), "{log:?}");
    let log_path = log
        .get("log_path")
        .and_then(PyValue::as_str)
        .expect("log_path")
        .to_string();
    rig.device.set_loopback(false);
    let secret = vec![b'Z'; 1024 + 37];
    install_event_probe(&rig, "over-cap-secret-plain", "Z");
    install_event_probe(&rig, "over-cap-secret-masked", "***");
    let enabled = rig
        .service
        .call("event.com_enable", r#"{"selector":"COM0"}"#);
    assert_eq!(enabled.get("ok"), Some(&PyValue::Bool(true)), "{enabled:?}");
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Password: ");
    support::wait_until_within("reader 收到 over-cap password prompt", Duration::from_secs(3), || {
        rig.device.rx_bytes_read() >= rx_start + b"Password: ".len()
    });
    wait_console_contains(&console, b"Password: ", "over-cap 輸入 prompt barrier");

    let tx_start = rig.device.tx_len();
    let chunks = secret
        .chunks(137)
        .map(<[u8]>::to_vec)
        .collect::<Vec<_>>();
    let mut sent = 0;
    for chunk in &chunks {
        console.push_input(chunk);
        sent += chunk.len();
        wait_tx(
            &rig,
            tx_start + sent,
            "超限後仍持續送出沒有換行的 secret stream",
        );
    }
    console.push_input(b"\r");
    wait_tx(&rig, tx_start + secret.len() + 1, "secret stream 最後換行");
    wait_secret_meta_count(&rig, &client_id, chunks.len());
    rig.service.settle();

    let console_start = console.written().len();
    let wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    let echo_start = rig.device.rx_bytes_read();
    let observer_start = rig.rx_observer.chunk_count();
    let mut expected_rx = Vec::with_capacity(secret.len() + 2);
    // 產品的 human secret 手動窗口以實時 5 s 為上限：整段 1061 byte 的逐 byte echo 必須在窗口內被 reader 處理完。
    // 舊版每個 byte 都輪詢讀 agent log 檔與整份 WAL，觀測本身把 echo 拖過 5 s（Windows 原生每次讀檔約 8.65 ms，
    // rc.2 調查 B1）。逐 byte 只保留記憶體內的同步點與判準：fake reader 恰好讀出一 byte（每次實體 read 只含
    // 一 byte），以及 EventEngine 之後的 observer 收到這次 read 的遮罩 chunk（observer 在 WAL append 後依序呼叫，
    // 代表 reader 已處理完這個 byte）；console、WAL、mirror、agent log 與 event.tail 改在整行結束後一次比對完整內容。
    for (index, byte) in secret.iter().enumerate() {
        rig.device.push_rx(&[*byte]);
        expected_rx.push(b'*');
        wait_until_yielding_within(
            "over-cap 每個 echo byte 經 reader 處理並送達 EventEngine 後的 observer",
            Duration::from_secs(3),
            || rig.rx_observer.chunk_count() > observer_start + index,
        );
        assert_eq!(
            rig.device.rx_bytes_read(),
            echo_start + index + 1,
            "over-cap reader 必須逐 byte 按序消費 RX"
        );
        assert!(
            rig.rx_observer.chunk_is(observer_start + index, b"*"),
            "EventEngine 處理後送往下一個 observer 的 over-cap RX byte {index} 必須已遮罩"
        );
    }
    rig.device.push_rx(b"\r\n");
    expected_rx.extend_from_slice(b"\r\n");
    let expected_log = agent_log_bytes(&[vec![b'*'; secret.len()], b"\n".to_vec()].concat());
    support::wait_until_within(
        "over-cap 完整 echo 逐 byte 同步到四個 RX 出口",
        Duration::from_secs(3),
        || {
            console.written().get(console_start..) == Some(expected_rx.as_slice())
                && decode_rx_wal(&read_wal(&rig)).get(wal_start..)
                    == Some(expected_rx.as_slice())
                && rig
                    .service
                    .wfs
                    .contents(&rig.service.wal.mirror_path())
                    .is_some_and(|bytes| {
                        bytes.get(mirror_start..) == Some(expected_rx.as_slice())
                    })
                && std::fs::read_to_string(Path::new(&log_path)).is_ok_and(|log| {
                    log.as_bytes().get(log_start..) == Some(expected_log.as_slice())
                })
        },
    );
    let console_bytes = console.written();
    let wal_bytes = decode_rx_wal(&read_wal(&rig));
    let mirror_bytes = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log");
    let log_bytes = std::fs::read_to_string(Path::new(&log_path)).expect("agent log");
    for index in 0..secret.len() {
        assert_eq!(console_bytes[console_start + index], b'*', "console byte {index}");
        assert_eq!(wal_bytes[wal_start + index], b'*', "WAL byte {index}");
        assert_eq!(mirror_bytes[mirror_start + index], b'*', "mirror byte {index}");
        assert_eq!(log_bytes.as_bytes()[log_start + index], b'*', "agent log byte {index}");
    }
    let line_end_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let console_bytes = console.written();
        let wal_bytes = decode_rx_wal(&read_wal(&rig));
        let mirror_bytes = rig
            .service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .unwrap_or_default();
        let log_bytes = std::fs::read_to_string(Path::new(&log_path)).unwrap_or_default();
        let console_tail = console_bytes.get(console_start..);
        let wal_tail = wal_bytes.get(wal_start..);
        let mirror_tail = mirror_bytes.get(mirror_start..);
        let log_tail = log_bytes.as_bytes().get(log_start..);
        if console_tail == Some(expected_rx.as_slice())
            && wal_tail == Some(expected_rx.as_slice())
            && mirror_tail == Some(expected_rx.as_slice())
            && log_tail == Some(expected_log.as_slice())
        {
            break;
        }
        assert!(
            Instant::now() < line_end_deadline,
            "over-cap 完整 echo 未同步到所有 sink：console_len={} WAL_len={} log_len={} expected_len={}",
            console_tail.map_or(0, <[u8]>::len),
            wal_tail.map_or(0, <[u8]>::len),
            log_tail.map_or(0, <[u8]>::len),
            expected_rx.len()
        );
        thread::sleep(Duration::from_millis(2));
    }
    wait_event_rule_completed(&rig, "o.over-cap-secret-masked", 1);
    let event_text = format!("{:?}", rig.service.call("event.tail", r#"{"n":-1}"#));
    assert!(
        !event_text.contains('Z'),
        "over-cap 完整 event 不得包含任何明文 secret byte：{event_text}"
    );

    let rows = read_wal(&rig)
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .collect::<Vec<_>>();
    let metas = rows
        .iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("META")
                && row.get("source").and_then(PyValue::as_str)
                    == Some(format!("human:{client_id}").as_str())
                && row
                    .get("meta")
                    .and_then(|meta| meta.get("event"))
                    .and_then(PyValue::as_str)
                    == Some("secret_tx")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        metas.len(),
        chunks.len(),
        "每個 over-cap secret TX job 恰有一筆 META"
    );
    for (meta, chunk) in metas.iter().zip(&chunks) {
        assert_eq!(
            meta.get("meta")
                .and_then(|meta| meta.get("secret_len"))
                .and_then(PyValue::as_i64),
            Some(chunk.len() as i64),
            "META 仍記錄每個 job 實際寫出的 secret 長度"
        );
    }
    let event_text = format!("{:?}", rig.service.call("event.tail", r#"{"n":-1}"#));
    assert!(
        !event_text.contains('Z'),
        "event 完整行不得包含任何明文 secret byte：{event_text}"
    );
    assert!(
        event_text.contains("***"),
        "event 應收到逐行遮罩結果：{event_text}"
    );
    assert_secret_sinks_clear(&rig, &console, &log_path, &secret);
}

#[test]
fn issue312_echo_registration_clears_after_newline_without_echo_prefix() {
    let rig = build_window_rig();
    let (client_id, console) = attach_console(&rig);
    let log = rig.service.call("session.log_start", r#"{"selector":"COM0"}"#);
    assert_eq!(log.get("ok"), Some(&PyValue::Bool(true)), "{log:?}");
    let log_path = log
        .get("log_path")
        .and_then(PyValue::as_str)
        .expect("log_path")
        .to_string();
    let secret = "ZebraEchoTail-i312";
    install_event_probe(&rig, "after-terminator-prefix", "Z");
    install_event_probe(&rig, "after-terminator-secret", secret);
    install_event_probe(&rig, "after-terminator-mask", "***");
    let enabled = rig
        .service
        .call("event.com_enable", r#"{"selector":"COM0"}"#);
    assert_eq!(enabled.get("ok"), Some(&PyValue::Bool(true)), "{enabled:?}");
    rig.device.set_loopback(false);

    let prompt_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Password: ");
    support::wait_until_within("reader 收到 no-echo 測試提示", Duration::from_secs(3), || {
        rig.device.rx_bytes_read() >= prompt_start + b"Password: ".len()
    });
    wait_console_contains(&console, b"Password: ", "no-echo 測試輸入 prompt barrier");

    let tx_start = rig.device.tx_len();
    console.push_input(&[secret.as_bytes(), b"\r"].concat());
    wait_tx(
        &rig,
        tx_start + secret.len() + 1,
        "no-echo secret TX 與換行",
    );
    wait_secret_meta_count(&rig, &client_id, 1);

    let rx_end = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\n");
    support::wait_until_within("reader 收到沒有 echo prefix 的行尾", Duration::from_secs(3), || {
        rig.device.rx_bytes_read() >= rx_end + 2
    });
    rig.device.push_rx(b"Z");
    support::wait_until_within("行尾後新 RX prefix 送達 console", Duration::from_secs(3), || {
        console.written().contains(&b'Z')
    });
    support::wait_until_within("行尾後新 RX prefix 送達 agent log", Duration::from_secs(3), || {
        std::fs::read_to_string(Path::new(&log_path))
            .is_ok_and(|text| text.contains('Z'))
    });
    support::wait_until_within("行尾後新 RX prefix 觸發 event", Duration::from_secs(3), || {
        format!("{:?}", rig.service.call("event.tail", r#"{"n":-1}"#))
            .contains("after-terminator-prefix")
    });

    let wal = read_wal(&rig);
    assert!(
        decode_wal(&wal).contains(&b'Z'),
        "已清除 echo matcher 後的 RX prefix 應進入 WAL：{wal}"
    );
    assert_secret_sinks_clear(&rig, &console, &log_path, secret.as_bytes());
}

#[test]
fn issue311_raw_same_chunk_stops_secret_tx_after_first_line() {
    let (rig, client_id, console, log_path) = prompted_secret_rig();
    install_event_probe(&rig, "same-chunk-status-plain", "status");
    rig.device.set_loopback(false);

    let tx_start = rig.device.tx_len();
    let input = [RAW_SECRET.as_bytes(), b"\rstatus\r"].concat();
    console.push_input(&input);
    wait_tx(
        &rig,
        tx_start + input.len(),
        "同一個 raw chunk 的密碼行與普通行送入 UART",
    );
    rig.service.settle();

    let rx_start = rig.device.rx_bytes_read();
    let wal_rx_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let console_start = console.written().len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    let echo = [RAW_SECRET.as_bytes(), b"\r\nstatus\r\n"].concat();
    rig.device.push_rx(&echo);
    wait_controlled_rx(
        &rig.device,
        rx_start + echo.len(),
        "reader 收到兩行 RX echo",
    );
    rig.service.settle();

    let actual_tx_wal = human_tx_payload(&rig, &client_id);
    let meta_rows = secret_meta_rows_for(&rig, &client_id);
    let expected_rx = [vec![b'*'; RAW_SECRET.len()], b"\r\nstatus\r\n".to_vec()].concat();
    let expected_log = agent_log_bytes(&[vec![b'*'; RAW_SECRET.len()], b"\nstatus\n".to_vec()].concat());
    let actual_rx_wal = decode_rx_wal(&read_wal(&rig))[wal_rx_start..].to_vec();
    assert_eq!(
        actual_tx_wal,
        b"status\r",
        "第一個行尾後的普通 TX 必須保留 WAL payload；META={meta_rows:?}; RX WAL={actual_rx_wal:?}"
    );
    assert_eq!(rig.device.tx_since(tx_start), input, "UART 原樣送出兩行");
    assert_eq!(meta_rows.len(), 1, "只有密碼行寫 secret META：{meta_rows:?}");
    assert_eq!(
        meta_rows[0]
            .get("meta")
            .and_then(|meta| meta.get("secret_len"))
            .and_then(PyValue::as_i64),
        Some((RAW_SECRET.len() + 1) as i64)
    );
    assert_eq!(actual_rx_wal, expected_rx, "RX WAL 只遮罩密碼 echo");
    assert_eq!(
        &rig
            .service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .expect("raw.mirror.log")[mirror_start..],
        expected_rx,
        "RX mirror 只遮罩密碼 echo"
    );
    assert_eq!(
        &console.written()[console_start..],
        expected_rx,
        "human console 只遮罩密碼 echo"
    );
    wait_capture_len(&rig, &log_path, log_start + expected_log.len());
    assert_eq!(
        &std::fs::read_to_string(Path::new(&log_path))
            .expect("agent log")
            .as_bytes()[log_start..],
        expected_log,
        "agent log 只遮罩密碼 echo"
    );
    wait_event_rule_completed(&rig, "o.same-chunk-status-plain", 1);
    assert_secret_sinks_clear(&rig, &console, &log_path, RAW_SECRET.as_bytes());
}

#[test]
fn issue311_raw_disconnect_after_uart_accept_keeps_entire_chunk_in_one_wal() {
    let rig = build_window_rig();
    let (client_id, console) = attach_console(&rig);
    let input = b"a\rb\r";
    let tx_start = rig.device.tx_len();
    rig.device
        .script_write(vec![FakeWriteStep::BlockForever]);
    console.push_input(input);
    rig.device.wait_blocked();
    assert!(
        !rig.device.tx_since(tx_start).is_empty(),
        "UART 接受部分輸入後 writer 必須仍在回報前阻塞"
    );

    console.hangup();
    support::wait_until_within("raw console 斷線已由 actor 處理", Duration::from_secs(3), || {
        !matches!(
            rig.service
                .call("session.console_list", r#"{"selector":"COM0"}"#)
                .get("consoles"),
            Some(PyValue::List(rows))
                if rows.iter().any(|row| row.get("client_id").and_then(PyValue::as_str) == Some(client_id.as_str()))
        )
    });
    rig.device.release_block();
    wait_tx(
        &rig,
        tx_start + input.len(),
        "斷線前已作為單一 job 提交的 raw chunk 尾段仍送入 UART",
    );
    rig.service.settle();

    let source = format!("human:{client_id}");
    let wal = read_wal(&rig);
    let rows = wal
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("TX")
                && row.get("source").and_then(PyValue::as_str) == Some(source.as_str())
        })
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 1, "一次普通 raw 輸入只寫一筆 TX WAL：{rows:?}");
    let payload = rows[0]
        .get("payload_b64")
        .and_then(PyValue::as_str)
        .and_then(|value| a2b_base64_lenient(value.as_bytes()).ok())
        .expect("raw TX payload");
    assert_eq!(payload, input, "單筆 TX WAL 保留整個 raw 輸入 chunk");
}

fn run_issue311_partial_line_end_during_secret_write(
    deferred: bool,
    line_ending: &[u8],
    label: &str,
) {
    let rig = if deferred {
        build_window_rig_ready()
    } else {
        build_window_rig()
    };
    let (client_id, console) = attach_console(&rig);
    rig.device.clear_replies();
    rig.device.set_loopback(false);

    let prompt_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Password: ");
    wait_controlled_rx(
        &rig.device,
        prompt_start + b"Password: ".len(),
        "受控部分行尾測試收到 password prompt",
    );
    wait_console_contains(&console, b"Password: ", "console 收到 password prompt");

    let tx_start = rig.device.tx_len();
    let mut expected_prefix = Vec::new();
    if deferred {
        let submitted = rig.service.call(
            "command.submit",
            r#"{"selector":"COM0","cmd":"hold","source":"agent:issue311-paired-ending","timeout_s":30}"#,
        );
        let cmd_id = submitted
            .get("cmd_id")
            .and_then(PyValue::as_str)
            .expect("佔住 admission 的 command id")
            .to_string();
        support::wait_until_within("前景命令佔住 human admission", Duration::from_secs(3), || {
            let state = rig
                .service
                .call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
            matches!(
                state.get("command").and_then(|row| row.get("status")).and_then(PyValue::as_str),
                Some("running")
            )
        });
        wait_tx(&rig, tx_start + b"hold\n".len(), "前景命令先送入 UART");
        expected_prefix.extend_from_slice(b"hold\n");
    }

    let secret_input = [RAW_SECRET.as_bytes(), line_ending].concat();
    let accepted_secret_len = RAW_SECRET.len() + 1;
    if deferred {
        console.push_input(&secret_input);
        support::wait_until_within(
            "console hub 已讀取 deferred secret 輸入",
            Duration::from_secs(3),
            || console.input_pending() == 0,
        );
        // 測試決定性（二）T5：以靜止判定（hub 已讀入並交給 actor、TX 已處理或停住）取代固定 100 ms。
        rig.service.settle();
    }
    rig.device.script_write(vec![FakeWriteStep::AcceptThenErrorPause(
        accepted_secret_len,
        sw_pal::traits::PalError::io(5, "i311 受控第一個行終止符部分寫入"),
    )]);

    if deferred {
        let command_prompt_start = rig.device.rx_bytes_read();
        rig.device.push_rx(b"root@t:/# ");
        wait_controlled_rx(
            &rig.device,
            command_prompt_start + b"root@t:/# ".len(),
            "前景命令完成並開始 deferred replay",
        );
        wait_console_contains(&console, b"root@t:/# ", "完成 prompt 到達 console");
    } else {
        console.push_input(&secret_input);
    }

    assert!(
        rig.device.wait_paused(Duration::from_secs(3)),
        "{label} writer 應在 UART 接受第一個行終止符後暫停"
    );
    let zero_timeout_reads_before = rig.device.zero_timeout_read_count();
    rig.device.hold_rx_reads();
    let rx_reads_hold = HeldRxReads(&rig.device);
    let drain_wait_started_at = Instant::now();
    rig.device.release_pause();
    let drain_waiting_before_ordinary_input = rig.device.wait_for_zero_timeout_read_after(
        zero_timeout_reads_before,
        Duration::from_secs(3),
    );
    assert!(
        drain_waiting_before_ordinary_input,
        "{label} reader 必須已取走 drain request"
    );
    let zero_timeout_reads_after_drain_request = rig.device.zero_timeout_read_count();
    assert!(
        rig.device.wait_for_zero_timeout_read_after(
            zero_timeout_reads_after_drain_request,
            Duration::from_millis(100),
        ),
        "{label} reader 必須仍在 drain loop，writer 尚未收到 drain reply"
    );
    assert!(
        drain_wait_started_at.elapsed() < Duration::from_secs(2),
        "{label} reader 尚未回覆，writer drain 也必須仍在兩秒期限內"
    );

    let ordinary_input = b"status\r";
    let classification =
        sw_core::session_core::ConsoleInputClassificationProbe::register(&client_id);
    console.push_input(ordinary_input);
    support::wait_until_within(
        "console hub 已讀取 drain 交錯期間的普通輸入",
        Duration::from_secs(3),
        || console.input_pending() == 0,
    );
    let classified_secret_len = classification
        .recv_timeout(Duration::from_secs(3))
        .expect("actor 已接收普通輸入並完成 secret 分類");
    assert_eq!(
        classified_secret_len, 0,
        "{label} actor 必須在 reader 放行前把普通輸入分類為非 secret"
    );
    let zero_timeout_reads_after_classification = rig.device.zero_timeout_read_count();
    assert!(
        rig.device.wait_for_zero_timeout_read_after(
            zero_timeout_reads_after_classification,
            Duration::from_millis(100),
        ),
        "{label} actor 分類完成時 reader drain 仍未回覆"
    );
    assert!(
        drain_wait_started_at.elapsed() < Duration::from_secs(2),
        "{label} 等待 actor 分類期間 writer drain 不得回覆或逾時"
    );
    drop(rx_reads_hold);

    let expected_tx = [
        expected_prefix.as_slice(),
        &secret_input[..accepted_secret_len],
        ordinary_input,
    ]
    .concat();
    wait_tx(
        &rig,
        tx_start + expected_tx.len(),
        "第一個行終止符部分寫入後的普通命令仍送入 UART",
    );
    rig.service.settle();

    assert_eq!(
        human_tx_payload(&rig, &client_id),
        ordinary_input,
        "{label} 第一個行終止符已由 UART 接受後，一般輸入仍保留 TX WAL payload"
    );
    assert!(
        drain_waiting_before_ordinary_input,
        "{label} 一般輸入前 reader 必須已收到 drain request 且尚未回覆"
    );
    assert_eq!(rig.device.tx_since(tx_start), expected_tx, "{label} UART bytes");
    let meta_rows = secret_meta_rows_for(&rig, &client_id);
    assert_eq!(meta_rows.len(), 1, "{label} secret 行恰有一筆 META：{meta_rows:?}");
    assert_eq!(
        meta_rows[0]
            .get("meta")
            .and_then(|meta| meta.get("secret_len"))
            .and_then(PyValue::as_i64),
        Some(accepted_secret_len as i64),
        "只確認到第一個行終止符時，META 長度應限於已確認前綴"
    );
}

#[test]
fn issue311_raw_crlf_partial_write_consumes_first_terminator() {
    run_issue311_partial_line_end_during_secret_write(false, b"\r\n", "raw CRLF");
}

#[test]
fn issue311_raw_lfcr_partial_write_consumes_first_terminator() {
    run_issue311_partial_line_end_during_secret_write(false, b"\n\r", "raw LFCR");
}

#[test]
fn issue311_deferred_crlf_partial_write_consumes_first_terminator() {
    run_issue311_partial_line_end_during_secret_write(true, b"\r\n", "deferred CRLF");
}

#[test]
fn issue311_deferred_lfcr_partial_write_consumes_first_terminator() {
    run_issue311_partial_line_end_during_secret_write(true, b"\n\r", "deferred LFCR");
}

#[test]
fn issue311_raw_secret_generation_is_consumed_before_reader_drain_reply() {
    run_issue311_partial_line_end_during_secret_write(false, b"\r", "raw drain ordering");
}

#[test]
fn issue311_raw_same_chunk_records_secret_line_as_meta_and_command_as_tx() {
    let (rig, client_id, console, _log_path) = prompted_secret_rig();
    let input = [RAW_SECRET.as_bytes(), b"\rstatus\r"].concat();
    let tx_start = rig.device.tx_len();
    console.push_input(&input);
    wait_tx(
        &rig,
        tx_start + input.len(),
        "同一 raw chunk 的密碼行與普通命令完整送入 UART",
    );
    rig.service.settle();

    assert_eq!(rig.device.tx_since(tx_start), input, "UART bytes 維持原始 chunk");
    let source = format!("human:{client_id}");
    let wal = read_wal(&rig);
    let rows = wal
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .collect::<Vec<_>>();
    let tx_rows = rows
        .iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("TX")
                && row.get("source").and_then(PyValue::as_str) == Some(source.as_str())
        })
        .collect::<Vec<_>>();
    assert_eq!(tx_rows.len(), 1, "同一輸入的普通後綴只產生一筆 TX WAL：{tx_rows:?}");
    let tx_payload = tx_rows[0]
        .get("payload_b64")
        .and_then(PyValue::as_str)
        .and_then(|value| a2b_base64_lenient(value.as_bytes()).ok())
        .expect("普通 TX payload");
    assert_eq!(tx_payload, b"status\r", "TX WAL 只保留密碼行之後的普通內容");

    let meta_rows = secret_meta_rows_for(&rig, &client_id);
    assert_eq!(meta_rows.len(), 1, "密碼行只產生一筆長度 META：{meta_rows:?}");
    assert_eq!(
        meta_rows[0]
            .get("meta")
            .and_then(|meta| meta.get("secret_len"))
            .and_then(PyValue::as_i64),
        Some((RAW_SECRET.len() + 1) as i64),
        "密碼本文與其換行同屬 META 範圍"
    );
    assert!(!wal.contains(RAW_SECRET), "WAL 不得包含密碼本文：{wal}");
}

#[test]
fn issue311_raw_after_secret_newline_is_logged_while_reader_drain_waits() {
    let (barrier, entered, release) = issue311_masked_echo_drain_barrier();
    let rig = build_window_rig_with_additional_observers(false, vec![barrier]);
    let writer_waiting = issue311_install_post_line_drain_wait_hook(&rig);
    let (client_id, console, tx_start, secret_input) =
        issue311_wait_for_masked_echo_during_post_line_drain(&rig, &writer_waiting, &entered);

    let ordinary_input = b"status\r";
    console.push_input(ordinary_input);
    support::wait_until_within(
        "console hub 已讀取 drain 等待期間的普通輸入",
        Duration::from_secs(3),
        || console.input_pending() == 0,
    );
    console.hangup();
    issue311_wait_for_client_closed(&rig, &console);
    assert!(
        issue311_console_is_registered(&rig, &client_id),
        "排空中的 backlog 尚未送完，actor 應保留已斷線 client"
    );
    assert_eq!(
        rig.device.tx_len(),
        tx_start + secret_input.len(),
        "reader barrier 釋放前 status 不得提前送出"
    );
    release.send(()).expect("釋放 reader drain barrier");
    wait_tx(
        &rig,
        tx_start + secret_input.len() + ordinary_input.len(),
        "排空等待期間接收的一般輸入仍完整送入 UART",
    );
    issue311_wait_for_human_lane(&rig);
    rig.service.settle();
    assert!(
        !issue311_console_is_registered(&rig, &client_id),
        "status 結算後才移除已斷線 client"
    );

    assert_eq!(
        human_tx_payload(&rig, &client_id),
        ordinary_input,
        "writer drain 等待期間接收的一般 raw 輸入保留原文 TX WAL"
    );
    let meta_rows = secret_meta_rows_for(&rig, &client_id);
    assert_eq!(meta_rows.len(), 1, "普通輸入不得增加 secret META：{meta_rows:?}");
    assert_eq!(
        meta_rows[0]
            .get("meta")
            .and_then(|meta| meta.get("secret_len"))
            .and_then(PyValue::as_i64),
        Some((RAW_SECRET.len() + 1) as i64)
    );
}

#[test]
fn issue311_raw_after_secret_newline_control_without_disconnect_is_logged() {
    let (barrier, entered, release) = issue311_masked_echo_drain_barrier();
    let rig = build_window_rig_with_additional_observers(false, vec![barrier]);
    let writer_waiting = issue311_install_post_line_drain_wait_hook(&rig);
    let (client_id, console, tx_start, secret_input) =
        issue311_wait_for_masked_echo_during_post_line_drain(&rig, &writer_waiting, &entered);

    let ordinary_input = b"status\r";
    console.push_input(ordinary_input);
    support::wait_until_within(
        "console hub 已讀取 drain 等待期間的普通輸入",
        Duration::from_secs(3),
        || console.input_pending() == 0,
    );
    assert!(rig.service.mgr.wait_data_lane_barrier_for_test("COM0", Duration::from_secs(3)));
    assert!(issue311_console_is_registered(&rig, &client_id));
    assert_eq!(rig.device.tx_len(), tx_start + secret_input.len());

    release.send(()).expect("釋放 reader drain barrier");
    wait_tx(
        &rig,
        tx_start + secret_input.len() + ordinary_input.len(),
        "不斷線時排空期間的輸入仍送入 UART",
    );
    issue311_wait_for_human_lane(&rig);
    assert_eq!(human_tx_payload(&rig, &client_id), ordinary_input);
    assert!(issue311_console_is_registered(&rig, &client_id));
}

#[test]
fn issue311_raw_after_secret_newline_console_detach_rpc_preserves_backlog() {
    let (barrier, entered, release) = issue311_masked_echo_drain_barrier();
    let rig = build_window_rig_with_additional_observers(false, vec![barrier]);
    let writer_waiting = issue311_install_post_line_drain_wait_hook(&rig);
    let (client_id, console, tx_start, secret_input) =
        issue311_wait_for_masked_echo_during_post_line_drain(&rig, &writer_waiting, &entered);

    let ordinary_input = b"status\r";
    console.push_input(ordinary_input);
    support::wait_until_within(
        "console hub 已讀取 drain 等待期間的普通輸入",
        Duration::from_secs(3),
        || console.input_pending() == 0,
    );
    assert!(rig.service.mgr.wait_data_lane_barrier_for_test("COM0", Duration::from_secs(3)));
    let detached = rig.service.call(
        "session.console_detach",
        &format!(r#"{{"selector":"COM0","client_id":"{client_id}"}}"#),
    );
    assert_eq!(detached.get("ok"), Some(&PyValue::Bool(true)), "{detached:?}");
    issue311_wait_for_client_closed(&rig, &console);
    assert!(
        issue311_console_is_registered(&rig, &client_id),
        "detach RPC 不得在已受理 backlog 送完前移除 client"
    );
    assert_eq!(rig.device.tx_len(), tx_start + secret_input.len());

    release.send(()).expect("釋放 reader drain barrier");
    wait_tx(
        &rig,
        tx_start + secret_input.len() + ordinary_input.len(),
        "detach RPC 後已受理輸入仍送入 UART",
    );
    issue311_wait_for_human_lane(&rig);
    assert!(
        !issue311_console_is_registered(&rig, &client_id),
        "detach RPC 的 client 在 backlog 結算後移除"
    );
    assert_eq!(human_tx_payload(&rig, &client_id), ordinary_input);
}

#[test]
fn issue312_reconnect_prompt_prebuffered_before_reader_masks_retained_console_secret() {
    let (barrier, prompt_seen, release_reader) = issue311_reconnect_password_prompt_barrier();
    let rig = build_window_rig_with_additional_observers(false, vec![barrier]);
    let (client_id, console) = attach_console(&rig);
    let log = rig.service.call("session.log_start", r#"{"selector":"COM0"}"#);
    assert_eq!(log.get("ok"), Some(&PyValue::Bool(true)), "{log:?}");
    let log_path = log
        .get("log_path")
        .and_then(PyValue::as_str)
        .expect("log_path")
        .to_string();
    let old_generation = rig
        .service
        .session("COM0")
        .and_then(|row| row.get("bridge_generation").cloned())
        .expect("重建前 bridge_generation");
    let (open_entered_tx, open_entered_rx) = crossbeam_channel::bounded(1);
    let (open_release_tx, open_release_rx) = crossbeam_channel::bounded(1);
    rig.service
        .mgr
        .set_open_bridge_pre_take_hook_for_test(Box::new(move || {
            let _ = open_entered_tx.send(());
            // 測試決定性（二）T3：刻意扣住產品執行緒，宣告為 stall（放行之前不計入靜止）。
            sw_pal::fakes::settle::stall_recv("issue311_window_regression 測試鉤子停住", &open_release_rx)
                .expect("測試釋放新 bridge 開埠");
        }));

    thread::scope(|scope| {
        let clear = scope.spawn(|| {
            rig.service
                .call("session.clear", r#"{"selector":"COM0"}"#)
        });
        open_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("重建 bridge 已到受控開埠點");
        // 舊 bridge 已排空且新 reader 尚未啟動，DUT prompt 留在 UART receive buffer。
        rig.device.push_rx(b"Password: ");
        open_release_tx
            .send(())
            .expect("允許新 bridge 啟動 reader");
        prompt_seen
            .recv_timeout(Duration::from_secs(5))
            .expect("reader 已先於 actor adopt 讀取預緩衝 Password prompt");

        support::wait_until_within("新 bridge 已由 actor adopt", Duration::from_secs(5), || {
            rig.service
                .session("COM0")
                .and_then(|row| row.get("bridge_generation").cloned())
                .is_some_and(|generation| generation != old_generation)
        });
        let clear_result = clear.join().expect("session.clear RPC thread");
        assert_eq!(clear_result.get("ok"), Some(&PyValue::Bool(true)), "{clear_result:?}");
        assert!(
            !console.closed(),
            "bridge 重建期間保留的 console 不可斷線"
        );
        let consoles = rig
            .service
            .call("session.console_list", r#"{"selector":"COM0"}"#);
        assert!(
            matches!(consoles.get("consoles"), Some(PyValue::List(rows)) if rows.iter().any(|row|
                row.get("client_id").and_then(PyValue::as_str) == Some(client_id.as_str()))),
            "同一個 human console 必須留在新 bridge：{consoles:?}"
        );

        release_reader
            .send(())
            .expect("釋放新 reader 的 prompt 發布");
        wait_console_contains(&console, b"Password: ", "保留的 console 收到預緩衝 prompt");
        let wal_rx_start = decode_rx_wal(&read_wal(&rig)).len();
        let input = [RAW_SECRET.as_bytes(), b"\r"].concat();
        let tx_start = rig.device.tx_len();
        let rx_start = rig.device.rx_bytes_read();
        console.push_input(&input);
        wait_tx(
            &rig,
            tx_start + input.len(),
            "重連後密碼與換行送入 UART",
        );
        wait_controlled_rx(
            &rig.device,
            rx_start + input.len(),
            "重連 bridge 收到密碼 echo",
        );
        rig.service.settle();

        assert_eq!(rig.device.tx_since(tx_start), input, "UART TX 維持原始輸入");
        assert_eq!(
            human_tx_payload(&rig, &client_id),
            b"",
            "新 bridge 的 prompt generation 必須在 TX WAL 前辨識為 secret"
        );
        let expected_rx = [vec![b'*'; RAW_SECRET.len()], b"\r".to_vec()].concat();
        assert_eq!(
            &decode_rx_wal(&read_wal(&rig))[wal_rx_start..],
            expected_rx,
            "reader 啟動時已有的 prompt 必須在 WAL RX 出口辨識並遮罩 echo"
        );
        let meta_rows = secret_meta_rows_for(&rig, &client_id);
        assert_eq!(meta_rows.len(), 1, "密碼輸入只寫一筆 secret META：{meta_rows:?}");
        assert_eq!(
            meta_rows[0]
                .get("meta")
                .and_then(|meta| meta.get("secret_len"))
                .and_then(PyValue::as_i64),
            Some((RAW_SECRET.len() + 1) as i64)
        );
        assert_secret_sinks_clear(&rig, &console, &log_path, RAW_SECRET.as_bytes());
    });
}

#[test]
fn issue312_parallel_attach_uses_actor_accepted_password_profile() {
    let rig = build_profile_race_rig();
    let pinned = rig
        .service
        .call("session.pin", r#"{"selector":"COM0","profile":"t1"}"#);
    assert_eq!(pinned.get("ok"), Some(&PyValue::Bool(true)), "{pinned:?}");
    let cleared = rig
        .service
        .call("session.clear", r#"{"selector":"COM0"}"#);
    assert_eq!(cleared.get("ok"), Some(&PyValue::Bool(true)), "{cleared:?}");
    rig.service.wait_state("COM0", "ATTACHED");

    let (client_id, console) = attach_console(&rig);
    let old_generation = rig
        .service
        .session("COM0")
        .and_then(|row| row.get("bridge_generation").cloned())
        .expect("重連前 bridge_generation");

    // 移除裝置令 actor 進入 DETACHED，同一個 console 保留供重連使用。
    rig.service.mgr.update_devices(&[]);
    support::wait_until_within("裝置移除後 session 進入 DETACHED", Duration::from_secs(5), || {
        matches!(
            rig.service.session("COM0"),
            Some(row)
                if row.get("state").and_then(PyValue::as_str) == Some("DETACHED")
        )
    });
    assert!(!console.closed(), "裝置暫時移除不得關閉保留的 console");

    let pinned_t2 = rig
        .service
        .call("session.pin", r#"{"selector":"COM0","profile":"t2"}"#);
    assert_eq!(pinned_t2.get("ok"), Some(&PyValue::Bool(true)), "{pinned_t2:?}");
    let old_sid = rig.service.mgr.resolve("COM0").expect("dynamic session sid");
    let (profile_entered_tx, profile_entered_rx) = crossbeam_channel::bounded(1);
    let (profile_release_tx, profile_release_rx) = crossbeam_channel::bounded(1);
    rig.service
        .mgr
        .set_rematerialize_after_set_profile_hook_for_test(
            &old_sid,
            Box::new(move || {
                let _ = profile_entered_tx.send(());
                // 測試決定性（二）T3：刻意扣住產品執行緒，宣告為 stall（放行之前不計入靜止）。
                sw_pal::fakes::settle::stall_recv("issue311_window_regression 測試鉤子停住", &profile_release_rx)
                    .expect("測試釋放 SetProfile 後的 manager profile 更新");
            }),
        );

    let (open_entered_tx, open_entered_rx) = crossbeam_channel::bounded(1);
    let (open_release_tx, open_release_rx) = crossbeam_channel::bounded(1);
    rig.service
        .mgr
        .set_open_bridge_pre_take_hook_for_test(Box::new(move || {
            let _ = open_entered_tx.send(());
            // 測試決定性（二）T3：刻意扣住產品執行緒，宣告為 stall（放行之前不計入靜止）。
            sw_pal::fakes::settle::stall_recv("issue311_window_regression 測試鉤子停住", &open_release_rx)
                .expect("測試釋放並行 attach 開埠");
        }));

    thread::scope(|scope| {
        let snapshot = vec![(
            BY_ID_A.to_string(),
            DeviceInfo {
                by_id: BY_ID_A.to_string(),
                real_path: REAL_A.to_string(),
                aliases: Vec::new(),
            },
        )];
        let mgr = Arc::clone(&rig.service.mgr);
        let update_devices = scope.spawn(move || mgr.update_devices(&snapshot));
        profile_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("actor 已接受 t2 SetProfile，manager 鏡像仍是 t1");

        let bind = scope.spawn(|| {
            rig.service.call(
                "session.bind",
                &format!(r#"{{"selector":"COM0","device_by_id":"{BY_ID_A}"}}"#),
            )
        });
        open_entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("profile rematerialize 期間的並行 bind/device-online 已發出 OpenBridge");

        // 新 reader 尚未啟動時，DUT 已把新 profile 的提示放進 UART RX buffer。
        let rx_start = rig.device.rx_bytes_read();
        rig.device.push_rx(b"Passcode: ");
        open_release_tx
            .send(())
            .expect("允許 OpenBridge 啟動 reader");
        wait_controlled_rx(
            &rig.device,
            rx_start + b"Passcode: ".len(),
            "新 reader 消費預緩衝 Passcode prompt",
        );
        wait_console_contains(&console, b"Passcode: ", "保留 console 收到新 profile prompt");
        support::wait_until_within("新 bridge 已採用", Duration::from_secs(5), || {
            rig.service
                .session("COM0")
                .and_then(|row| row.get("bridge_generation").cloned())
                .is_some_and(|generation| generation != old_generation)
        });
        assert!(!console.closed(), "新 bridge adopt 後同一個 console 仍連線");
        let bind_result = bind.join().expect("session.bind RPC thread");
        assert_eq!(bind_result.get("ok"), Some(&PyValue::Bool(true)), "{bind_result:?}");

        profile_release_tx
            .send(())
            .expect("允許 manager 完成 t2 profile 鏡像更新");
        update_devices.join().expect("裝置重加 thread");
    });

    let log = rig
        .service
        .call("session.log_start", r#"{"selector":"COM0"}"#);
    assert_eq!(log.get("ok"), Some(&PyValue::Bool(true)), "{log:?}");
    let log_path = log
        .get("log_path")
        .and_then(PyValue::as_str)
        .expect("log_path")
        .to_string();
    let wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let console_start = console.written().len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    let input = [RAW_SECRET.as_bytes(), b"\r"].concat();
    let tx_start = rig.device.tx_len();
    let rx_start = rig.device.rx_bytes_read();
    console.push_input(&input);
    wait_tx(&rig, tx_start + input.len(), "新 profile 密碼與 Enter 送入 UART");
    wait_controlled_rx(
        &rig.device,
        rx_start + input.len(),
        "密碼回顯進入新 bridge reader",
    );
    support::wait_until_within("human TX WAL 或 secret META 完成", Duration::from_secs(3), || {
        !human_tx_payload(&rig, &client_id).is_empty()
            || !secret_meta_rows_for(&rig, &client_id).is_empty()
    });
    rig.service.settle();

    assert_eq!(rig.device.tx_since(tx_start), input, "UART TX 維持原始輸入");
    let expected_rx = [vec![b'*'; RAW_SECRET.len()], b"\r".to_vec()].concat();
    let tx_payload = human_tx_payload(&rig, &client_id);
    let actual_rx = decode_rx_wal(&read_wal(&rig));
    let actual_rx_tail = &actual_rx[wal_start..];
    assert!(
        tx_payload.is_empty() && actual_rx_tail == expected_rx,
        "actor 已接受的新 profile matcher 必須同時遮住 TX WAL 與 RX WAL；TX payload={tx_payload:?}; RX={actual_rx_tail:?}"
    );
    let mirror = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log");
    assert_eq!(
        &mirror[mirror_start..],
        expected_rx,
        "新 profile prompt 後的 echo 在 mirror 必須遮罩"
    );
    assert_eq!(
        &console.written()[console_start..],
        expected_rx,
        "新 profile prompt 後的 echo 在保留 console 必須遮罩"
    );
    assert_eq!(
        secret_meta_rows_for(&rig, &client_id).len(),
        1,
        "密碼行只寫一筆 secret META"
    );
    let expected_log = agent_log_bytes(&vec![b'*'; RAW_SECRET.len()]);
    wait_capture_len(&rig, &log_path, log_start + expected_log.len());
    let agent_log = std::fs::read(Path::new(&log_path)).expect("agent log");
    assert_eq!(
        &agent_log[log_start..],
        expected_log,
        "新 profile prompt 後的 echo 在 agent log 必須遮罩"
    );
    assert_secret_sinks_clear(&rig, &console, &log_path, RAW_SECRET.as_bytes());
}

#[test]
fn issue312_unknown_zero_confirmed_keeps_retry_secret_across_all_rx_sinks() {
    let masked_secret = "*".repeat(RAW_SECRET.len());
    let (rig, client_id, console, log_path) = prompted_secret_rig_with_probes(&[
        ("unknown-zero-plain", RAW_SECRET),
        ("unknown-zero-masked", masked_secret.as_str()),
    ]);
    rig.device.set_loopback(false);
    let input = [RAW_SECRET.as_bytes(), b"\r"].concat();
    let source = format!("human:{client_id}");
    rig.device.script_write(vec![FakeWriteStep::Unknown {
        confirmed: 0,
        error: PalError::plain(PalErrorKind::Io, "controlled unknown write"),
    }]);

    let tx_start = rig.device.tx_len();
    console.push_input(&input);
    support::wait_until_within("Unknown(confirmed=0) META 已完成", Duration::from_secs(3), || {
        read_wal(&rig).lines().filter_map(|line| sw_proto::pyjson::loads(line).ok()).any(|row| {
            row.get("source").and_then(PyValue::as_str) == Some(source.as_str())
                && row.get("meta").and_then(|meta| meta.get("event")).and_then(PyValue::as_str)
                    == Some("tx_outcome_unknown")
                && row.get("meta").and_then(|meta| meta.get("confirmed_bytes"))
                    .and_then(PyValue::as_i64) == Some(0)
        })
    });
    assert_eq!(rig.device.tx_len(), tx_start, "Unknown(0) 未確認任何 UART byte");

    console.push_input(&input);
    wait_tx(&rig, tx_start + input.len(), "相同密碼的第二次輸入送入 UART");
    rig.service.settle();
    let rx_start = rig.device.rx_bytes_read();
    let echo = [RAW_SECRET.as_bytes(), b"\r\n"].concat();
    rig.device.push_rx(&echo);
    wait_controlled_rx(
        &rig.device,
        rx_start + echo.len(),
        "reader 收到 Unknown(0) 後重送密碼的 echo",
    );
    rig.service.settle();

    assert_eq!(rig.device.tx_since(tx_start), input, "重送原樣抵達 UART");
    let secret_rows = secret_meta_rows_for(&rig, &client_id);
    assert_eq!(secret_rows.len(), 1, "重送密碼只產生一筆 secret META：{secret_rows:?}");
    assert_eq!(
        secret_rows[0]
            .get("meta")
            .and_then(|meta| meta.get("secret_len"))
            .and_then(PyValue::as_i64),
        Some((RAW_SECRET.len() + 1) as i64)
    );
    assert_eq!(
        human_tx_payload(&rig, &client_id),
        b"",
        "未知結果後仍省略重送密碼本文與 CR"
    );
    assert_secret_sinks_clear(&rig, &console, &log_path, RAW_SECRET.as_bytes());
    wait_event_rule_recorded(&rig, "o.unknown-zero-masked", 1);
}

#[test]
fn issue312_drain_timeout_recovers_and_masks_at_most_one_extra_line() {
    let (barrier, entered, release) = issue311_reader_drain_barrier();
    let rig = build_window_rig_with_additional_observers(false, vec![barrier]);
    let (client_id, console) = attach_console(&rig);
    let log = rig.service.call("session.log_start", r#"{"selector":"COM0"}"#);
    assert_eq!(log.get("ok"), Some(&PyValue::Bool(true)), "{log:?}");
    let log_path = log
        .get("log_path")
        .and_then(PyValue::as_str)
        .expect("log_path")
        .to_string();
    let masked_secret = "*".repeat(RAW_SECRET.len());
    install_event_probe(&rig, "drain-recovery-masked", &masked_secret);
    install_event_probe(&rig, "drain-recovery-second", "second");
    let enabled = rig
        .service
        .call("event.com_enable", r#"{"selector":"COM0"}"#);
    assert_eq!(enabled.get("ok"), Some(&PyValue::Bool(true)), "{enabled:?}");
    let prompt_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Password: ");
    wait_controlled_rx(
        &rig.device,
        prompt_start + b"Password: ".len(),
        "reader 收到受控 drain timeout 測試的 password prompt",
    );
    wait_console_contains(&console, b"Password: ", "console 收到 password prompt");

    rig.device.set_loopback(false);
    let wal_rx_start = decode_rx_wal(&read_wal(&rig)).len();
    let console_start = console.written().len();
    rig.device.push_rx(b"X");
    entered
        .recv_timeout(Duration::from_secs(3))
        .expect("reader 在已消耗 X、尚未完成 publish 時停住");
    let read_before_reply = rig.device.rx_bytes_read();
    let input = [RAW_SECRET.as_bytes(), b"\r"].concat();
    let tx_start = rig.device.tx_len();
    console.push_input(&input);
    support::wait_until_within("兩秒 drain timeout 後 secret TX 完成", Duration::from_secs(5), || {
        rig.device.tx_len() >= tx_start + input.len()
    });
    assert_eq!(rig.device.tx_since(tx_start), input, "timeout 不得改變 UART TX");
    support::wait_until_within("timeout 後 secret META 完成", Duration::from_secs(3), || {
        secret_meta_rows_for(&rig, &client_id).len() == 1
    });

    let reply = [RAW_SECRET.as_bytes(), b"\r\nfirst\r\nsecond\r\n"].concat();
    rig.device.push_rx(&reply);
    release.send(()).expect("reader 已恢復，開始追上 UART RX");
    wait_controlled_rx(
        &rig.device,
        read_before_reply + reply.len(),
        "reader drain 成功追上密碼 echo 與後續兩行",
    );
    rig.service.settle();

    let expected_rx = [
        b"X".to_vec(),
        vec![b'*'; RAW_SECRET.len()],
        b"\r\n".to_vec(),
        vec![b'*'; b"first".len()],
        b"\r\nsecond\r\n".to_vec(),
    ]
    .concat();
    let actual_rx = decode_rx_wal(&read_wal(&rig))[wal_rx_start..].to_vec();
    assert_eq!(
        actual_rx,
        expected_rx,
        "drain timeout 後最多多遮一行，第二行一般輸出必須恢復原文"
    );
    assert_eq!(
        &console.written()[console_start..],
        expected_rx,
        "保留 console 收到一行額外遮罩後的原文輸出"
    );
    let log_bytes = std::fs::read(Path::new(&log_path)).expect("agent log");
    assert!(
        log_bytes.windows(b"second".len()).any(|window| window == b"second"),
        "agent log 必須恢復 second 原文：{log_bytes:?}"
    );
    let mirror = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log");
    assert!(
        mirror.windows(b"second".len()).any(|window| window == b"second"),
        "mirror 必須恢復 second 原文：{mirror:?}"
    );
    let event_tail = rig.service.call("event.tail", r#"{"n":-1}"#);
    assert!(
        format!("{event_tail:?}").contains("second"),
        "event sink 必須恢復 second 原文：{event_tail:?}"
    );
    assert_secret_sinks_clear(&rig, &console, &log_path, RAW_SECRET.as_bytes());
    wait_event_rule_recorded(&rig, "o.drain-recovery-second", 1);
}

#[test]
fn issue312_raw_loopback_records_each_secret_chunk_at_write_time() {
    let rig = build_window_rig();
    let (client_id, console) = attach_console(&rig);
    let log = rig.service.call("session.log_start", r#"{"selector":"COM0"}"#);
    assert_eq!(log.get("ok"), Some(&PyValue::Bool(true)), "{log:?}");
    let log_path = log
        .get("log_path")
        .and_then(PyValue::as_str)
        .expect("log_path")
        .to_string();
    install_event_probe(&rig, "raw-secret-plain", RAW_SECRET);
    install_event_probe(&rig, "raw-secret-masked", "***");
    let enabled = rig
        .service
        .call("event.com_enable", r#"{"selector":"COM0"}"#);
    assert_eq!(enabled.get("ok"), Some(&PyValue::Bool(true)), "{enabled:?}");

    let prompt_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Password: ");
    support::wait_until_within("reader 收到 password prompt", Duration::from_secs(3), || {
        rig.device.rx_bytes_read() >= prompt_start + b"Password: ".len()
    });
    wait_console_contains(&console, b"Password: ", "human console 收到提示 barrier");

    let tx_start = rig.device.tx_len();
    for (index, byte) in RAW_SECRET.bytes().enumerate() {
        console.push_input(&[byte]);
        wait_tx(&rig, tx_start + index + 1, "raw password 逐鍵送出");
        wait_secret_meta_count(&rig, &client_id, index + 1);
    }
    console.push_input(b"\r");
    wait_tx(&rig, tx_start + RAW_SECRET.len() + 1, "raw password 換行送出");
    support::wait_until_within("raw loopback echo 經 reader", Duration::from_secs(3), || {
        rig.device.rx_bytes_read() > prompt_start + b"Password: ".len() + RAW_SECRET.len()
    });

    let wal = read_wal(&rig);
    let rows = wal
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .collect::<Vec<_>>();
    let secret_meta = rows
        .iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("META")
                && row.get("source").and_then(PyValue::as_str)
                    == Some(format!("human:{client_id}").as_str())
                && row
                    .get("meta")
                    .and_then(|meta| meta.get("event"))
                    .and_then(PyValue::as_str)
                    == Some("secret_tx")
        })
        .collect::<Vec<_>>();
    let decoded = decode_wal(&wal);
    let mirror = String::from_utf8(
        rig.service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .expect("raw.mirror.log"),
    )
    .expect("mirror UTF-8");
    let event_text = format!("{:?}", rig.service.call("event.tail", r#"{"n":-1}"#));
    support::wait_until_within("agent log 收到 masked RX", Duration::from_secs(3), || {
        std::fs::read_to_string(Path::new(&log_path)).is_ok_and(|text| text.contains("***"))
    });
    let agent_log = std::fs::read_to_string(Path::new(&log_path)).expect("agent log");
    let console_text = String::from_utf8_lossy(&console.written()).into_owned();
    let sink_leaks = [
        wal.contains(RAW_SECRET),
        String::from_utf8_lossy(&decoded).contains(RAW_SECRET),
        mirror.contains(RAW_SECRET),
        event_text.contains(RAW_SECRET),
        console_text.contains(RAW_SECRET),
        agent_log.contains(RAW_SECRET),
    ];
    assert!(
        !sink_leaks.into_iter().any(|leak| leak),
        "TX/RX sink 不得含明文密碼：WAL={wal:?}; mirror={mirror:?}; event={event_text:?}; console={console_text:?}; agent_log={agent_log:?}"
    );
    assert_eq!(
        secret_meta.len(),
        RAW_SECRET.len(),
        "逐鍵 raw TX 每個已寫 secret chunk 各有一筆 META: {secret_meta:?}; WAL={wal:?}"
    );
    assert!(secret_meta.iter().all(|row| {
        row.get("meta")
            .and_then(|meta| meta.get("secret_len"))
            .and_then(PyValue::as_i64)
            == Some(1)
    }));
}

#[test]
fn issue312_plain_raw_without_newline_has_immediate_tx_wal() {
    let rig = build_window_rig();
    let (_client_id, console) = attach_console(&rig);
    let tx_start = rig.device.tx_len();
    console.push_input(b"ordinary-open");
    wait_tx(&rig, tx_start + b"ordinary-open".len(), "普通未換行 raw TX 寫出");

    let wal_path = rig.service.wal.wal_path();
    support::wait_until_within("普通未換行 raw TX 立即落 WAL", Duration::from_secs(1), || {
        rig.service
            .wfs
            .contents(&wal_path)
            .is_some_and(|bytes| String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(|line| sw_proto::pyjson::loads(line).ok())
            .any(|row| {
                row.get("dir").and_then(PyValue::as_str) == Some("TX")
                    && row
                        .get("payload_b64")
                        .and_then(PyValue::as_str)
                        .and_then(|payload| a2b_base64_lenient(payload.as_bytes()).ok())
                        .as_deref()
                        == Some(b"ordinary-open".as_slice())
            }))
    });
    rig.service.mgr.begin_shutdown();
    let wal_after_stop = read_wal(&rig);
    assert!(
        decode_wal(&wal_after_stop)
            .windows(b"ordinary-open".len())
            .any(|part| part == b"ordinary-open"),
        "daemon stop 前未換行普通輸入的 WAL payload 應已落盤：{wal_after_stop}"
    );
}

#[test]
fn issue312_unfinished_wal_record_survives_abrupt_process_exit() {
    const CHILD_DIR: &str = "SERIALWRAP_I312_CRASH_CHILD_DIR";
    const CHILD_MARKER: &str = "SERIALWRAP_I312_CRASH_CHILD_MARKER";
    const CHILD_ROOT_MARKER: &str = "SERIALWRAP_I312_CRASH_CHILD_ROOT_MARKER";

    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        let wal_dir = PathBuf::from(dir);
        let marker = PathBuf::from(
            std::env::var_os(CHILD_MARKER).expect("child marker path"),
        );
        let root_marker = PathBuf::from(
            std::env::var_os(CHILD_ROOT_MARKER).expect("child root marker path"),
        );
        let mut env = support::isolated_env();
        fs::write(&root_marker, env.root.display().to_string())
            .expect("提供 parent 清理 child 隔離目錄所需的路徑");
        env.vars.insert(
            "SERIALWRAP_WAL_DIR".into(),
            wal_dir.display().to_string(),
        );
        let device_info = sw_pal::traits::DeviceInfo {
            by_id: support::TARGET_BY_ID.into(),
            real_path: "/fake/serialwrap-i312-crash".into(),
            aliases: Vec::new(),
        };
        let (platform, handles) = support::in_process_platform_with_handles(
            &env.vars,
            vec![(support::TARGET_BY_ID.into(), device_info)],
            support::Fixture::ReadyShell,
        );
        let device = handles.devices[0].clone();
        device.set_loopback(true);
        let profile_path = Path::new(&env.vars["SERIALWRAP_CONFIG_DIR"])
            .join("profiles/inproc.yaml");
        let profile = fs::read_to_string(&profile_path).expect("讀取隔離測試 profile");
        fs::write(
            &profile_path,
            profile.replace(
                "timeout_s: 2.0",
                "timeout_s: 2.0\n    password_regex: 'Password:'",
            ),
        )
        .expect("設定隔離 profile 的 password_regex");

        let socket = env.socket.clone();
        let manager_slot: Arc<std::sync::OnceLock<Arc<sw_core::session_manager::SessionManager>>> =
            Arc::new(std::sync::OnceLock::new());
        let hook_slot = Arc::clone(&manager_slot);
        let _daemon = std::thread::spawn(move || {
            support::run_with_hooks(
                vec!["serialwrapd".into()],
                platform,
                support::DaemonHooks {
                    on_manager: Some(Box::new(move |manager| {
                        let _ = hook_slot.set(manager);
                    })),
                    ..support::DaemonHooks::default()
                },
            )
        });
        support::wait_socket(&socket, Duration::from_secs(30));
        support::wait_ready(&env, "COM0");
        // 先等 ConsoleHub 把登入期間累積的 RX 都處理完：這個 PTY console 的 peer 就是本行程自己，hub 只給它約 5 秒
        // 寬限期；hub 每筆處理被延遲（注入）時，積壓會讓提示字元晚到而 console 先被收掉。
        let hub = manager_slot
            .get()
            .expect("on_manager 已提供 SessionManager")
            .console_hub_for_test("COM0")
            .expect("COM0 ConsoleHub");
        {
            // 佇列已空之後 hub 再完整跑過兩輪，代表先前入列的項目都已處理（每輪最多處理一個配額，注入延遲下以進展為準）。
            let stall_limit = Duration::from_secs(30);
            let mut deadline = Instant::now() + stall_limit;
            let mut seen = (hub.status.loops.load(Ordering::Acquire), hub.rx.len(), hub.cmd.len());
            let mut quiet_since: Option<u64> = None;
            loop {
                let loops = hub.status.loops.load(Ordering::Acquire);
                let (rx, cmd) = (hub.rx.len(), hub.cmd.len());
                if (loops, rx, cmd) != seen {
                    seen = (loops, rx, cmd);
                    deadline = Instant::now() + stall_limit;
                }
                if rx == 0 && cmd == 0 {
                    let base = *quiet_since.get_or_insert(loops);
                    if loops >= base + 2 {
                        break;
                    }
                } else {
                    quiet_since = None;
                }
                assert!(Instant::now() < deadline, "ConsoleHub 積壓 {stall_limit:?} 內沒有進展");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        let attached = support::rpc_value(
            &socket,
            "session.console_attach",
            r#"{"selector":"COM0"}"#,
        );
        assert_eq!(attached.get("ok"), Some(&PyValue::Bool(true)), "{attached:?}");
        let (mut console_reader, console_writer) = issue312_open_human_console(&attached);
        let (prompt_tx, prompt_rx) = crossbeam_channel::bounded(1);
        std::thread::spawn(move || {
            let mut received = Vec::new();
            let mut chunk = [0u8; 256];
            loop {
                match console_reader.read(&mut chunk) {
                    Ok(0) | Err(_) => return,
                    Ok(count) => {
                        received.extend_from_slice(&chunk[..count]);
                        if received
                            .windows(support::TARGET_PROMPT.len())
                            .any(|window| window == support::TARGET_PROMPT.as_bytes())
                        {
                            let _ = prompt_tx.send(());
                            return;
                        }
                    }
                }
            }
        });
        device.push_rx(support::TARGET_PROMPT.as_bytes());
        prompt_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("human 等待自己的 console 收到 shell prompt");
        let mut console = console_writer.open();
        console
            .write_all(b"ordinary-open")
            .expect("透過 human console 送出未換行輸入");
        console.flush().expect("flush 隔離 human console PTY");

        let wal_path = wal_dir.join("raw.wal.ndjson");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(
                Instant::now() < deadline,
                "TX WAL 未在異常終止前記錄普通未換行輸入；UART tx_len={}",
                device.tx_len()
            );
            if device.tx_len() >= b"ordinary-open".len()
                && fs::read_to_string(&wal_path)
                    .is_ok_and(|wal| wal_has_tx_payload(&wal, b"ordinary-open"))
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        fs::write(&marker, env.root.display().to_string())
            .expect("通知 parent WAL 已寫入且尚未送換行");
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }

    let dir = tempfile::tempdir().expect("abnormal-exit WAL directory");
    let wal_dir = dir.path().join("wal");
    let marker = dir.path().join("written.marker");
    let root_marker = dir.path().join("child-root.marker");
    let stdout_path = dir.path().join("child.stdout");
    let stderr_path = dir.path().join("child.stderr");
    let stdout = std::fs::File::create(&stdout_path).expect("child stdout log");
    let stderr = std::fs::File::create(&stderr_path).expect("child stderr log");
    let mut child = Command::new(std::env::current_exe().expect("test binary path"))
        .args([
            "--exact",
            "issue312_unfinished_wal_record_survives_abrupt_process_exit",
        ])
        .env(CHILD_DIR, &wal_dir)
        .env(CHILD_MARKER, &marker)
        .env(CHILD_ROOT_MARKER, &root_marker)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr))
        .spawn()
        .expect("spawn isolated WAL writer process");
    // 實時安全網自 child 最後一次有進展起算（T2）：child 是另一個行程，注入延遲下啟動與 attach 要很久，但 stdout、
    // stderr 或 WAL 目錄的檔案大小有變動就是仍在進行；固定 5 秒會把「慢」誤判成「卡住」。
    let child_progress = || -> u64 {
        let size = |path: &Path| fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        let mut total = size(&stdout_path) + size(&stderr_path);
        if let Ok(entries) = fs::read_dir(&wal_dir) {
            total += entries.flatten().map(|entry| size(&entry.path())).sum::<u64>();
        }
        total
    };
    let stall_limit = Duration::from_secs(10);
    let mut last_progress = child_progress();
    let mut deadline = std::time::Instant::now() + stall_limit;
    loop {
        if marker.exists() {
            break;
        }
        let progress = child_progress();
        if progress != last_progress {
            last_progress = progress;
            deadline = std::time::Instant::now() + stall_limit;
        }
        if let Some(status) = child.try_wait().expect("檢查 child 是否提早結束") {
            panic!(
                "child 未在普通未換行 TX 後建立 marker；status={status}; stdout={}; stderr={}",
                fs::read_to_string(&stdout_path).unwrap_or_default(),
                fs::read_to_string(&stderr_path).unwrap_or_default()
            );
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child 未在普通未換行 TX 後建立 marker");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let child_root = PathBuf::from(
        fs::read_to_string(&root_marker).expect("讀取 child 隔離目錄路徑"),
    );
    assert!(
        child_root.starts_with(std::env::temp_dir())
            && child_root.file_name().is_some_and(|name| {
                name.to_string_lossy()
                    .starts_with(&format!("sw21-{}-", child.id()))
            }),
        "child 隔離目錄必須位於測試 TMPDIR 且屬於此 child：{}",
        child_root.display()
    );
    child.kill().expect("terminate WAL child before line terminator");
    let status = child.wait().expect("wait for abruptly terminated WAL child");
    assert!(!status.success(), "child termination must be abnormal");
    fs::remove_dir_all(&child_root).expect("移除被終止 child 留下的隔離 daemon 狀態");

    let wal = std::fs::read_to_string(wal_dir.join("raw.wal.ndjson"))
        .expect("原生 WAL survives abrupt daemon-process exit");
    assert!(
        wal_has_tx_payload(&wal, b"ordinary-open"),
        "human console 的普通未換行 TX WAL 必須在 child 異常終止後仍可還原：{wal}"
    );
}

/// human console 寫入端：TCP 與讀取端共用同一連線；PTY 照原流程在收到 prompt 後才開啟 `vtty`。
enum Issue312ConsoleWriter {
    Tcp(std::net::TcpStream),
    Pty(String),
}

impl Issue312ConsoleWriter {
    fn open(self) -> Box<dyn Write + Send> {
        match self {
            Issue312ConsoleWriter::Tcp(stream) => Box::new(stream),
            Issue312ConsoleWriter::Pty(vtty) => Box::new(
                OpenOptions::new()
                    .write(true)
                    .open(vtty)
                    .expect("開啟隔離 human console PTY"),
            ),
        }
    }
}

/// 依 `session.console_attach` 回應開啟 human console 的讀取端，並準備寫入端。
///
/// 回應帶 `transport: "tcp"`（Windows 原生 console）時以 loopback TCP 連 `endpoint`，先讀掉 12 bytes
/// Telnet greeting；其餘（POSIX PTY，回應無 `transport`）照舊以檔案開 `vtty`。
fn issue312_open_human_console(attached: &PyValue) -> (Box<dyn Read + Send>, Issue312ConsoleWriter) {
    if attached.get("transport").and_then(PyValue::as_str) == Some("tcp") {
        const TELNET_GREETING: &[u8] = &[
            0xff, 0xfb, 0x01, 0xff, 0xfb, 0x03, 0xff, 0xfd, 0x03, 0xff, 0xfb, 0x00,
        ];
        let endpoint = attached
            .get("endpoint")
            .and_then(PyValue::as_str)
            .expect("TCP console endpoint");
        let (host, port) = endpoint.rsplit_once(':').expect("host:port endpoint");
        assert_eq!(host, "127.0.0.1", "console listener 只能綁 loopback：{endpoint}");
        let mut stream = std::net::TcpStream::connect((
            host,
            port.parse::<u16>().expect("TCP console port"),
        ))
        .expect("連線隔離 human console TCP");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("設定 Telnet greeting 讀取逾時");
        let mut greeting = [0u8; 12];
        stream
            .read_exact(&mut greeting)
            .expect("讀取隔離 human console 的 Telnet greeting");
        assert_eq!(&greeting, TELNET_GREETING);
        stream
            .set_read_timeout(None)
            .expect("恢復 human console 阻塞讀取");
        let writer = stream.try_clone().expect("複製 human console TCP 寫入端");
        return (Box::new(stream), Issue312ConsoleWriter::Tcp(writer));
    }
    let vtty = attached
        .get("vtty")
        .and_then(PyValue::as_str)
        .expect("隔離 PTY vtty");
    let reader = OpenOptions::new()
        .read(true)
        .open(vtty)
        .expect("讀取隔離 human console PTY");
    (Box::new(reader), Issue312ConsoleWriter::Pty(vtty.to_string()))
}

fn wal_has_tx_payload(wal: &str, expected: &[u8]) -> bool {
    wal.lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("TX"))
        .filter_map(|row| row.get("payload_b64").and_then(PyValue::as_str).map(str::to_owned))
        .filter_map(|payload| a2b_base64_lenient(payload.as_bytes()).ok())
        .any(|payload| payload == expected)
}

#[test]
fn issue312_prompt_after_raw_prefix_keeps_tx_and_rx_boundaries() {
    let rig = build_window_rig();
    let (client_id, console) = attach_console(&rig);
    let log = rig.service.call("session.log_start", r#"{"selector":"COM0"}"#);
    assert_eq!(log.get("ok"), Some(&PyValue::Bool(true)), "{log:?}");
    let log_path = log
        .get("log_path")
        .and_then(PyValue::as_str)
        .expect("log_path")
        .to_string();
    install_event_probe(&rig, "prefix-plain", PREFIX);
    install_event_probe(&rig, "secret-plain", SECRET);
    install_event_probe(&rig, "secret-masked", "***");
    let enabled = rig
        .service
        .call("event.com_enable", r#"{"selector":"COM0"}"#);
    assert_eq!(enabled.get("ok"), Some(&PyValue::Bool(true)), "{enabled:?}");

    let tx_start = rig.device.tx_len();
    let mut rx_cursor = rig.device.rx_bytes_read();
    for (index, byte) in PREFIX.bytes().enumerate() {
        console.push_input(&[byte]);
        wait_tx(&rig, tx_start + index + 1, "提示前 raw 前綴逐鍵送出");
        rx_cursor += 1;
        support::wait_until_within("DUT 提示前逐鍵回顯", Duration::from_secs(3), || {
            rig.device.rx_bytes_read() >= rx_cursor
        });
    }
    wait_console_contains(&console, PREFIX.as_bytes(), "console 收到提示前回顯");

    let rx_before_prompt = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Password: ");
    support::wait_until_within("reader 讀到測試提示", Duration::from_secs(3), || {
        rig.device.rx_bytes_read() >= rx_before_prompt + b"Password: ".len()
    });
    wait_console_contains(&console, b"Password: ", "human console 收到提示 barrier");

    for byte in SECRET.bytes() {
        let expected = rig.device.tx_len() + 1;
        console.push_input(&[byte]);
        wait_tx(&rig, expected, "提示後 raw password 逐鍵送出");
        rx_cursor += 1;
        support::wait_until_within("DUT 提示後逐鍵即時回顯", Duration::from_secs(3), || {
            rig.device.rx_bytes_read() >= rx_cursor
        });
    }
    let expected = rig.device.tx_len() + 1;
    console.push_input(b"\r");
    wait_tx(&rig, expected, "raw password 換行送出");
    rx_cursor += 1;
    support::wait_until_within("DUT echo 結束 RX 行", Duration::from_secs(3), || {
        rig.device.rx_bytes_read() >= rx_cursor
    });
    support::wait_until_within("提示後 echo 到達 console", Duration::from_secs(3), || {
        let text = String::from_utf8_lossy(&console.written()).into_owned();
        text.contains(SECRET) || text.contains("***")
    });
    rig.service.settle();

    let wal = read_wal(&rig);
    let decoded = decode_wal(&wal);
    let mirror = String::from_utf8(
        rig.service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .expect("raw.mirror.log"),
    )
    .expect("mirror UTF-8");
    support::wait_until_within("agent log 收到提示後 echo", Duration::from_secs(3), || {
        std::fs::read_to_string(Path::new(&log_path))
            .is_ok_and(|text| text.contains(SECRET) || text.contains("***"))
    });
    let event_text = format!("{:?}", rig.service.call("event.tail", r#"{"n":-1}"#));
    let agent_log = std::fs::read_to_string(Path::new(&log_path)).expect("agent log");
    let console_text = String::from_utf8_lossy(&console.written()).into_owned();
    let rows = wal
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .collect::<Vec<_>>();
    let human_tx = rows
        .iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("TX")
                && row.get("source").and_then(PyValue::as_str)
                    == Some(format!("human:{client_id}").as_str())
        })
        .filter_map(|row| row.get("payload_b64").and_then(PyValue::as_str))
        .flat_map(|payload| a2b_base64_lenient(payload.as_bytes()).expect("human TX base64"))
        .collect::<Vec<_>>();
    let human_tx_text = String::from_utf8_lossy(&human_tx);
    let tx_leaks_secret = human_tx_text.contains(SECRET);
    let tx_lost_prompt_prefix = !human_tx_text.contains(PREFIX);
    let tx_wal_wrong = human_tx != [PREFIX.as_bytes(), b"\r"].concat();
    let rx_leaks_secret = [
        String::from_utf8_lossy(&decoded).contains(SECRET),
        mirror.contains(SECRET),
        event_text.contains(SECRET),
        console_text.contains(SECRET),
        agent_log.contains(SECRET),
    ]
    .into_iter()
    .any(|leak| leak);
    assert!(
        !tx_leaks_secret && !tx_lost_prompt_prefix && !tx_wal_wrong && !rx_leaks_secret,
        "TX/RX 方向必須分開保護：TX 明文密碼={tx_leaks_secret}、提示前綴遺失={tx_lost_prompt_prefix}、TX WAL 不等於 prefix+CR={tx_wal_wrong}、RX sink 明文密碼={rx_leaks_secret}; TX={:?}; WAL={wal:?}; mirror={mirror:?}; event={event_text:?}; console={console_text:?}; agent_log={agent_log:?}",
        String::from_utf8_lossy(&human_tx)
    );
}

#[test]
fn issue312_manual_window_masks_async_rx_until_next_newline() {
    let (rig, client_id, console, log_path) = prompted_secret_rig_with_probes(&[
        ("manual-window-async-plain", "Access granted"),
        ("manual-window-async-masked", "***"),
        ("manual-window-prompt-plain", "root@t:/#"),
    ]);
    rig.device.set_loopback(false);

    let tx_start = rig.device.tx_len();
    console.push_input(&[RAW_SECRET.as_bytes(), b"\r"].concat());
    wait_tx(
        &rig,
        tx_start + RAW_SECRET.len() + 1,
        "手動密碼與換行已寫入 UART",
    );
    wait_secret_meta_count(&rig, &client_id, 1);

    let wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let console_start = console.written().len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();

    let asynchronous_output = b"Access granted\r\n";
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(asynchronous_output);
    wait_controlled_rx(
        &rig.device,
        rx_start + asynchronous_output.len(),
        "密碼窗口內的 DUT 輸出已經 reader",
    );
    let next_prompt = b"root@t:/# \r\n";
    rig.device.push_rx(next_prompt);
    wait_controlled_rx(
        &rig.device,
        rx_start + asynchronous_output.len() + next_prompt.len(),
        "窗口結束後的下一個 prompt 已經 reader",
    );
    rig.service.settle();

    let expected_rx = [
        vec![b'*'; asynchronous_output.len() - 2],
        b"\r\n".to_vec(),
        next_prompt.to_vec(),
    ]
    .concat();
    let expected_log = agent_log_bytes(&[
        vec![b'*'; asynchronous_output.len() - 2],
        b"\n".to_vec(),
        b"root@t:/# \n".to_vec(),
    ]
    .concat());
    assert_eq!(
        &decode_rx_wal(&read_wal(&rig))[wal_start..],
        expected_rx,
        "RX WAL 必須遮罩窗口內非回顯資料、保留行尾，並發布窗口後 prompt"
    );
    assert_eq!(
        &rig
            .service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .expect("raw.mirror.log")[mirror_start..],
        expected_rx,
        "raw.mirror.log 必須維持遮罩後的 RX 位元組順序"
    );
    assert_eq!(
        &console.written()[console_start..],
        expected_rx,
        "human console 必須維持遮罩後的 RX 位元組順序"
    );
    assert_eq!(
        &std::fs::read_to_string(Path::new(&log_path))
            .expect("agent log")
            .as_bytes()[log_start..],
        expected_log,
        "agent log 必須維持遮罩後的 RX 行序"
    );
    wait_event_rule_recorded(&rig, "o.manual-window-async-masked", 1);
    wait_event_rule_recorded(&rig, "o.manual-window-prompt-plain", 1);
    let event_tail = rig.service.call("event.tail", r#"{"n":-1}"#);
    let events = match event_tail.get("entries") {
        Some(PyValue::List(events)) => events,
        other => panic!("event.tail entries: {other:?}"),
    };
    assert!(
        !events.iter().any(|event| {
            event.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                && (event.get("rule_id").and_then(PyValue::as_str)
                    == Some("o.manual-window-async-plain")
                    || event
                        .get("matched_text")
                        .and_then(PyValue::as_str)
                        .is_some_and(|text| text.contains("Access granted")))
        }),
        "event sink 不得收到窗口內非同步輸出明文：{events:?}"
    );
    assert_secret_sinks_clear(&rig, &console, &log_path, RAW_SECRET.as_bytes());
}

#[test]
fn issue312_manual_window_masks_bytewise_echo_and_async_output() {
    let (rig, client_id, console, log_path) = prompted_secret_rig_with_probes(&[
        ("manual-bytewise-async-plain", "DUT diagnostic: ready"),
        ("manual-bytewise-masked", "***"),
        ("manual-bytewise-prompt", "root@t:/#"),
    ]);
    rig.device.set_loopback(false);

    let tx_start = rig.device.tx_len();
    let wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let console_start = console.written().len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();

    for (index, byte) in RAW_SECRET.bytes().enumerate() {
        console.push_input(&[byte]);
        wait_tx(&rig, tx_start + index + 1, "raw secret 逐鍵送入 UART");
        wait_secret_meta_count(&rig, &client_id, index + 1);
        let rx_start = rig.device.rx_bytes_read();
        rig.device.push_rx(&[byte]);
        wait_controlled_rx(&rig.device, rx_start + 1, "DUT 逐鍵回顯進入 RX reader");
    }
    console.push_input(b"\r");
    wait_tx(
        &rig,
        tx_start + RAW_SECRET.len() + 1,
        "raw secret 輸入者換行寫入 UART",
    );
    support::wait_until_within("raw secret 換行 TX WAL 已結算", Duration::from_secs(3), || {
        human_tx_payload(&rig, &client_id) == b"\r"
    });

    let asynchronous_suffix = b" DUT diagnostic: ready\r\n";
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(asynchronous_suffix);
    wait_controlled_rx(
        &rig.device,
        rx_start + asynchronous_suffix.len(),
        "第一個 RX 換行前的非同步輸出經過遮罩窗口",
    );
    let next_prompt = b"root@t:/# \r\n";
    rig.device.push_rx(next_prompt);
    wait_controlled_rx(
        &rig.device,
        rx_start + asynchronous_suffix.len() + next_prompt.len(),
        "遮罩窗口後的 prompt 經過 reader",
    );
    wait_event_rule_recorded(&rig, "o.manual-bytewise-masked", 1);
    wait_event_rule_recorded(&rig, "o.manual-bytewise-prompt", 1);
    rig.service.settle();

    let expected_rx = [
        vec![b'*'; RAW_SECRET.len() + asynchronous_suffix.len() - 2],
        b"\r\n".to_vec(),
        next_prompt.to_vec(),
    ]
    .concat();
    let expected_log = agent_log_bytes(&[
        vec![b'*'; RAW_SECRET.len() + asynchronous_suffix.len() - 2],
        b"\n".to_vec(),
        b"root@t:/# \n".to_vec(),
    ]
    .concat());
    let expected_mirror = [
        vec![b'*'; RAW_SECRET.len()],
        b"\r".to_vec(),
        vec![b'*'; asynchronous_suffix.len() - 2],
        b"\r\n".to_vec(),
        next_prompt.to_vec(),
    ]
    .concat();
    assert_human_echo_outputs(
        &rig,
        &console,
        &log_path,
        wal_start,
        mirror_start,
        console_start,
        log_start,
        &expected_rx,
        &expected_mirror,
        Some(&expected_log),
        "manual-bytewise-masked",
        1,
        &["manual-bytewise-async-plain", "racy-secret-plain"],
    );
    assert_secret_sinks_clear(&rig, &console, &log_path, RAW_SECRET.as_bytes());
}

#[test]
fn issue312_manual_window_masks_line_echo_and_preserves_next_prompt() {
    let rig = build_window_rig_ready();
    let (raw_client_id, raw_console) = attach_console(&rig);
    let (line_client_id, line_console) = attach_console(&rig);
    let detached = rig.service.call(
        "session.console_detach",
        &format!(r#"{{"selector":"COM0","client_id":"{raw_client_id}"}}"#),
    );
    assert_eq!(detached.get("ok"), Some(&PyValue::Bool(true)), "{detached:?}");
    let log = rig.service.call("session.log_start", r#"{"selector":"COM0"}"#);
    assert_eq!(log.get("ok"), Some(&PyValue::Bool(true)), "{log:?}");
    let log_path = log
        .get("log_path")
        .and_then(PyValue::as_str)
        .expect("log_path")
        .to_string();
    install_event_probe(&rig, "manual-line-secret-plain", RAW_SECRET);
    install_event_probe(&rig, "manual-line-async-plain", "DUT diagnostic: ready");
    install_event_probe(&rig, "manual-line-masked", "***");
    install_event_probe(&rig, "manual-line-prompt", "root@t:/#");
    let enabled = rig
        .service
        .call("event.com_enable", r#"{"selector":"COM0"}"#);
    assert_eq!(enabled.get("ok"), Some(&PyValue::Bool(true)), "{enabled:?}");

    let prompt_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Password: ");
    wait_controlled_rx(
        &rig.device,
        prompt_start + b"Password: ".len(),
        "line-buffer 密碼提示已由 reader 消耗",
    );
    wait_console_contains(&line_console, b"Password: ", "line-buffer 輸入前提示 barrier");
    rig.device.set_loopback(false);

    let tx_start = rig.device.tx_len();
    line_console.push_input(&[RAW_SECRET.as_bytes(), b"\r"].concat());
    wait_tx(
        &rig,
        tx_start + RAW_SECRET.len() + 1,
        "line-buffer secret 與換行送入 UART",
    );
    wait_secret_meta_count(&rig, &line_client_id, 1);
    // 換行的本機回顯由 hub 執行緒寫給 console，可能晚於 TX 與 META：取比對起點前先靜止。
    rig.service.settle();
    let wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let console_start = line_console.written().len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();

    let asynchronous_suffix = b" DUT diagnostic: ready\r\n";
    let echo_line = [RAW_SECRET.as_bytes(), asynchronous_suffix].concat();
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(&echo_line);
    wait_controlled_rx(
        &rig.device,
        rx_start + echo_line.len(),
        "整段回顯與窗口內非同步輸出經過 reader",
    );
    let next_prompt = b"root@t:/# \r\n";
    rig.device.push_rx(next_prompt);
    wait_controlled_rx(
        &rig.device,
        rx_start + echo_line.len() + next_prompt.len(),
        "line-buffer 窗口後的 prompt 經過 reader",
    );
    wait_event_rule_recorded(&rig, "o.manual-line-masked", 1);
    wait_event_rule_recorded(&rig, "o.manual-line-prompt", 1);
    rig.service.settle();

    let expected_rx = [
        vec![b'*'; RAW_SECRET.len() + asynchronous_suffix.len() - 2],
        b"\r\n".to_vec(),
        next_prompt.to_vec(),
    ]
    .concat();
    assert_human_echo_outputs(
        &rig,
        &line_console,
        &log_path,
        wal_start,
        mirror_start,
        console_start,
        log_start,
        &expected_rx,
        &expected_rx,
        None,
        "manual-line-masked",
        1,
        &["manual-line-secret-plain", "manual-line-async-plain"],
    );
    assert_secret_sinks_clear(&rig, &line_console, &log_path, RAW_SECRET.as_bytes());
    assert!(
        !String::from_utf8_lossy(&raw_console.written()).contains(RAW_SECRET),
        "其他 console 也不得收到 line-buffer 密碼明文"
    );
}

#[test]
fn issue312_manual_window_over_1024_echo_keeps_following_output_plain() {
    const SECRET_LEN: usize = 1024 + 37;
    let secret = vec![b'A'; SECRET_LEN];
    let secret_prefix = "A".repeat(16);
    let (rig, client_id, console, log_path) = prompted_secret_rig_with_probes(&[
        ("manual-long-secret-plain", &secret_prefix),
        ("manual-long-output-plain", "Access granted"),
        ("manual-long-masked", "***"),
        ("manual-long-prompt", "root@t:/#"),
    ]);
    rig.device.set_loopback(false);
    let input = [secret.as_slice(), b"\r"].concat();
    let tx_start = rig.device.tx_len();
    console.push_input(&input);
    wait_tx(&rig, tx_start + input.len(), "超過 1024 bytes 的手動密碼行已送出");
    wait_secret_meta_bytes(&rig, &client_id, SECRET_LEN + 1);
    assert_eq!(human_tx_payload(&rig, &client_id), b"");

    let wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let console_start = console.written().len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    let echo = [secret.as_slice(), b"\r\n"].concat();
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(&echo);
    wait_controlled_rx(&rig.device, rx_start + echo.len(), "超長密碼完整回顯經過 reader");
    let ordinary_output = b"Access granted\r\n";
    rig.device.push_rx(ordinary_output);
    wait_controlled_rx(
        &rig.device,
        rx_start + echo.len() + ordinary_output.len(),
        "回顯窗口結束後的一般輸出經過 reader",
    );
    let next_prompt = b"root@t:/# \r\n";
    rig.device.push_rx(next_prompt);
    wait_controlled_rx(
        &rig.device,
        rx_start + echo.len() + ordinary_output.len() + next_prompt.len(),
        "回顯窗口結束後的 prompt 經過 reader",
    );
    wait_event_rule_recorded(&rig, "o.manual-long-masked", 1);
    wait_event_rule_recorded(&rig, "o.manual-long-output-plain", 1);
    wait_event_rule_recorded(&rig, "o.manual-long-prompt", 1);
    rig.service.settle();

    let expected_rx = [
        vec![b'*'; SECRET_LEN],
        b"\r\n".to_vec(),
        ordinary_output.to_vec(),
        next_prompt.to_vec(),
    ]
    .concat();
    let expected_log = agent_log_bytes(&[
        vec![b'*'; SECRET_LEN],
        b"\n".to_vec(),
        b"Access granted\n".to_vec(),
        b"root@t:/# \n".to_vec(),
    ]
    .concat());
    assert_human_echo_outputs(
        &rig,
        &console,
        &log_path,
        wal_start,
        mirror_start,
        console_start,
        log_start,
        &expected_rx,
        &expected_rx,
        Some(&expected_log),
        "manual-long-masked",
        1,
        &["manual-long-secret-plain"],
    );
    assert_secret_sinks_clear(&rig, &console, &log_path, &secret);
}

#[test]
fn issue312_manual_window_expires_five_seconds_after_input_newline() {
    const SECRET_LEN: usize = 1024 + 37;
    let secret = vec![b'A'; SECRET_LEN];
    let secret_prefix = "A".repeat(16);
    let (rig, client_id, console, log_path) = prompted_secret_rig_with_probes(&[
        ("manual-timeout-secret-plain", &secret_prefix),
        ("manual-timeout-output-plain", "Access granted"),
        ("manual-timeout-masked", "***"),
        ("manual-timeout-prompt", "root@t:/#"),
    ]);
    rig.device.set_loopback(false);
    let input = [secret.as_slice(), b"\r"].concat();
    let tx_start = rig.device.tx_len();
    console.push_input(&input);
    wait_tx(&rig, tx_start + input.len(), "逾時測試的長密碼行已送出");
    wait_secret_meta_bytes(&rig, &client_id, SECRET_LEN + 1);
    assert_eq!(human_tx_payload(&rig, &client_id), b"");

    let wal_start = decode_rx_wal(&read_wal(&rig)).len();
    let mirror_start = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
        .len();
    let console_start = console.written().len();
    let log_start = std::fs::read_to_string(Path::new(&log_path))
        .unwrap_or_default()
        .len();
    // 窗口門檻用注入的 FakeClock 計時：推進假時鐘 5.2 秒，再等 reader 的一次有效讀空把窗口結算掉。
    let (window_rx, _, _, _) = rig
        .service
        .mgr
        .actor_snapshot_for_test("t:COM0")
        .expect("COM0 actor snapshot");
    assert_eq!(
        window_rx.r2f4_human_state_for_test(),
        (false, 0, 1, false),
        "推進時鐘前窗口仍等待結束邊界"
    );
    rig.service.clock.advance(Duration::from_millis(5_200));
    support::wait_until("5 秒門檻後 reader 的有效讀空已結算窗口", || {
        window_rx.r2f4_human_state_for_test() == (false, 0, 0, false)
    });

    let ordinary_output = b"Access granted\r\n";
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(ordinary_output);
    wait_controlled_rx(
        &rig.device,
        rx_start + ordinary_output.len(),
        "5 秒上限後一般輸出經過 reader",
    );
    let next_prompt = b"root@t:/# \r\n";
    rig.device.push_rx(next_prompt);
    wait_controlled_rx(
        &rig.device,
        rx_start + ordinary_output.len() + next_prompt.len(),
        "5 秒上限後 prompt 經過 reader",
    );
    wait_event_rule_recorded(&rig, "o.manual-timeout-output-plain", 1);
    wait_event_rule_recorded(&rig, "o.manual-timeout-prompt", 1);
    rig.service.settle();

    let expected_rx = [ordinary_output.as_slice(), next_prompt].concat();
    let expected_log = agent_log_bytes(b"Access granted\nroot@t:/# \n");
    assert_human_echo_outputs(
        &rig,
        &console,
        &log_path,
        wal_start,
        mirror_start,
        console_start,
        log_start,
        &expected_rx,
        &expected_rx,
        Some(&expected_log),
        "manual-timeout-masked",
        0,
        &["manual-timeout-secret-plain"],
    );
    assert_secret_sinks_clear(&rig, &console, &log_path, &secret);
}
