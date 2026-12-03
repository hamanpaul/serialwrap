//! BC-16 r2f4：ServiceRig 六個外部出口接線與遮罩 oracle。
#![cfg(feature = "test-fakes")]

mod support;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, Receiver, Sender};
use support::{install_shell_replies, RigSpec, ServiceRig, BY_ID_A, REAL_A};
use sw_core::event_engine::{BridgeQueries, EngineDeps, EventEngine};
use sw_core::uart_bridge::{RxObserver, RxShared};
use sw_pal::fakes::serial::{FakeSerialBackend, FakeWriteStep};
use sw_pal::fakes::{FakeClock, FakeEnv, FakeHandlerSpawner};
use sw_pal::traits::{Clock, HandlerSpawner, SerialBackend, SysEnv};
use sw_proto::pycompat::a2b_base64_lenient;
use sw_proto::pyjson::PyValue;

const SECRET: &str = "r2f4-password";
const FOLLOWING_PLAIN: &str = "NEXT-PLAIN";
const EVENT_LINE_BUFFER_MAX_BYTES: usize = 16 * 1024;
static R2F4_TEST_LOCK: Mutex<()> = Mutex::new(());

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
    _dir: tempfile::TempDir,
}

impl Drop for EventRig {
    fn drop(&mut self) {
        let _ = self.engine.stop(Instant::now() + Duration::from_secs(2));
    }
}

fn event_rig() -> EventRig {
    let dir = tempfile::tempdir().expect("事件目錄位於 TMPDIR");
    let clock: Arc<dyn Clock> = FakeClock::new();
    let env: Arc<dyn SysEnv> = Arc::new(FakeEnv::default());
    let handlers: Arc<dyn HandlerSpawner> = FakeHandlerSpawner::scripted(vec![]);
    let platform = sw_pal::fakes::platform()
        .fs(sw_pal::native().fs)
        .clock(clock)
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
    EventRig { engine, _dir: dir }
}

struct ReadBarrier {
    entered: Sender<()>,
    release: Receiver<()>,
    armed: AtomicBool,
    trigger: Mutex<Vec<u8>>,
}

impl RxObserver for ReadBarrier {
    fn on_rx(&self, _com: &str, data: &[u8], _wal_seq: u64) {
        let trigger = self
            .trigger
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if !trigger.is_empty()
            && data.windows(trigger.len()).any(|window| window == trigger)
            && self.armed.swap(false, Ordering::SeqCst)
        {
            let _ = self.entered.send(());
            self.release
                .recv_timeout(Duration::from_secs(10))
                .expect("測試透過 barrier 釋放已讀取的前置 chunk");
        }
    }
}

struct PromptBarrier {
    entered: Sender<()>,
    release: Receiver<()>,
    armed: AtomicBool,
}

impl RxObserver for PromptBarrier {
    fn on_rx(&self, _com: &str, data: &[u8], _wal_seq: u64) {
        if data
            .windows(b"\r\n**********".len())
            .any(|window| window == b"\r\n**********")
            && self.armed.swap(false, Ordering::SeqCst)
        {
            let _ = self.entered.send(());
            self.release
                .recv_timeout(Duration::from_secs(10))
                .expect("測試透過 barrier 釋放已遮罩的 prompt chunk");
        }
    }
}

struct SinkRig {
    service: ServiceRig,
    device: sw_pal::fakes::serial::FakeDevice,
    rx: Arc<RxShared>,
    console: sw_pal::fakes::console::FakeConsoleRef,
    client_id: String,
    log_path: String,
    _event: EventRig,
    read_barrier: Arc<ReadBarrier>,
    read_entered: Receiver<()>,
    release: Sender<()>,
    prompt_barrier: Arc<PromptBarrier>,
    prompt_entered: Receiver<()>,
    prompt_release: Sender<()>,
    _log_dir: tempfile::TempDir,
}

fn build_sink_rig() -> SinkRig {
    let event = event_rig();
    let log_dir = tempfile::tempdir().expect("agent log 目錄");
    let profile = format!(
        "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:/# '\n    password_regex: 'Password:'\n    timeout_s: 20.0\ndefaults:\n  log_dir: '{}'\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n",
        log_dir.path().display()
    );
    let serial = FakeSerialBackend::new();
    let device = serial.add_device(REAL_A);
    install_shell_replies(&device);
    let (entered_tx, entered) = bounded(1);
    let (release, release_rx) = bounded(1);
    let read_barrier = Arc::new(ReadBarrier {
        entered: entered_tx,
        release: release_rx,
        armed: AtomicBool::new(true),
        trigger: Mutex::new(b"R2F4-HOLD".to_vec()),
    });
    let (prompt_entered_tx, prompt_entered) = bounded(1);
    let (prompt_release, prompt_release_rx) = bounded(1);
    let prompt_barrier = Arc::new(PromptBarrier {
        entered: prompt_entered_tx,
        release: prompt_release_rx,
        armed: AtomicBool::new(false),
    });
    let observers: Vec<Arc<dyn RxObserver>> = vec![
        event.engine.clone(),
        read_barrier.clone(),
        prompt_barrier.clone(),
    ];
    let service_clock = FakeClock::at(0, 0);
    let service = ServiceRig::build_with_env_serial_console_observers_and_clock(
        RigSpec {
            yaml: profile,
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: 1,
            allowlist: None,
            wait_ready: vec!["COM0".into()],
        },
        Arc::new(FakeEnv::default()),
        serial as Arc<dyn SerialBackend>,
        observers,
        service_clock,
    );
    device.clear_replies();
    assert!(service.svc.attach_engine(event.engine.clone()));
    set_event_probes(&service);

    let factory = service.console.as_ref().expect("fake PTY factory");
    let created_before = factory.created().len();
    let response = service.call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(
        response.get("ok"),
        Some(&PyValue::Bool(true)),
        "{response:?}"
    );
    support::wait_until("human console factory 建立 console", || {
        factory.created().len() > created_before
    });
    let console = factory.created()[created_before].1.clone();
    let client_id = response
        .get("client_id")
        .and_then(PyValue::as_str)
        .expect("console client id")
        .to_string();
    support::wait_until("human console 已登記", || {
        matches!(
            service
                .call("session.console_list", r#"{"selector":"COM0"}"#)
                .get("consoles"),
            Some(PyValue::List(rows))
                if rows.iter().any(|row| row.get("client_id").and_then(PyValue::as_str) == Some(client_id.as_str()))
        )
    });
    let log = service.call("session.log_start", r#"{"selector":"COM0"}"#);
    assert_eq!(log.get("ok"), Some(&PyValue::Bool(true)), "{log:?}");
    let log_path = log
        .get("log_path")
        .and_then(PyValue::as_str)
        .expect("agent log path")
        .to_string();

    let sid = service.mgr.resolve("COM0").expect("COM0 session id");
    let rx = service
        .mgr
        .actor_snapshot_for_test(&sid)
        .expect("COM0 actor snapshot")
        .0;
    device.push_rx(b"R2F4-HOLD\r\n");
    entered
        .recv_timeout(Duration::from_secs(5))
        .expect("reader 在前置 RX observer barrier 停住");

    SinkRig {
        service,
        device,
        rx,
        console,
        client_id,
        log_path,
        _event: event,
        read_barrier,
        read_entered: entered,
        release,
        prompt_barrier,
        prompt_entered,
        prompt_release,
        _log_dir: log_dir,
    }
}

fn attach_console(rig: &SinkRig) -> (String, sw_pal::fakes::console::FakeConsoleRef) {
    let factory = rig.service.console.as_ref().expect("fake PTY factory");
    let created_before = factory.created().len();
    let response = rig
        .service
        .call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(
        response.get("ok"),
        Some(&PyValue::Bool(true)),
        "{response:?}"
    );
    let client_id = response
        .get("client_id")
        .and_then(PyValue::as_str)
        .expect("console client id")
        .to_string();
    support::wait_until("human console factory 建立額外 console", || {
        factory.created().len() > created_before
    });
    let console = factory.created()[created_before].1.clone();
    support::wait_until("額外 console 已登記", || {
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

fn detach_console(rig: &SinkRig, client_id: &str) {
    let response = rig.service.call(
        "session.console_detach",
        &format!(r#"{{"selector":"COM0","client_id":"{client_id}"}}"#),
    );
    assert_eq!(
        response.get("ok"),
        Some(&PyValue::Bool(true)),
        "{response:?}"
    );
}


fn wal_rx_payload(rig: &SinkRig) -> Vec<u8> {
    let wal = rig
        .service
        .wfs
        .contents(&rig.service.wal.wal_path())
        .expect("WAL 內容");
    wal.split(|byte| *byte == b'\n')
        .filter_map(|line| std::str::from_utf8(line).ok())
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .filter_map(|row| {
            row.get("payload_b64")
                .and_then(PyValue::as_str)
                .and_then(|payload| a2b_base64_lenient(payload.as_bytes()).ok())
        })
        .flatten()
        .collect()
}

fn event_match_texts(rig: &SinkRig) -> Vec<String> {
    let tail = rig.service.call("event.tail", r#"{"n":-1}"#);
    tail.get("entries")
        .and_then(PyValue::as_array)
        .expect("event.tail entries")
        .iter()
        .filter(|row| row.get("type").and_then(PyValue::as_str) == Some("match_recorded"))
        .filter_map(|row| row.get("matched_text").and_then(PyValue::as_str))
        .map(str::to_string)
        .collect()
}

fn set_event_probes(rig: &ServiceRig) {
    for (name, value) in [
        ("baseline", "R2F4-BASELINE-READY".to_string()),
        ("secret-plain", SECRET.to_string()),
        ("secret-masked", "*".repeat(SECRET.len())),
        ("following-plain", FOLLOWING_PLAIN.to_string()),
    ] {
        set_event_probe(rig, name, &value);
    }
    let enabled = rig.call("event.com_enable", r#"{"selector":"COM0"}"#);
    assert_eq!(enabled.get("ok"), Some(&PyValue::Bool(true)), "{enabled:?}");
}

fn set_event_probe(rig: &ServiceRig, name: &str, value: &str) {
    let rule = format!(
        r#"{{"schema_version":1,"owner":"o","name":"r2f4-{name}","kind":"tool","selectors":["COM0"],"pattern":{{"kind":"contains","value":"{value}"}},"handler":{{"exec":["true"]}}}}"#
    );
    let response = rig.call("event.rule_set", &rule);
    assert_eq!(
        response.get("ok"),
        Some(&PyValue::Bool(true)),
        "{response:?}"
    );
}


fn submit_reply_with_timeout(rig: &SinkRig, continuous_len: usize, timeout_s: f64) -> String {
    let mut reply = SECRET.as_bytes().to_vec();
    reply.extend(std::iter::repeat(b'Z').take(continuous_len));
    reply.extend_from_slice(b"\r\n");
    reply.extend_from_slice(FOLLOWING_PLAIN.as_bytes());
    reply.extend_from_slice(b"\r\nroot@t:/# ");
    rig.device.on_tx_reply(b"r2f4-bg\n", &reply);
    let submitted = rig.service.call(
        "command.submit",
        &format!(r#"{{"selector":"COM0","cmd":"r2f4-bg","mode":"bg","timeout_s":{timeout_s},"completion_regex":"(?m)^root@t:/# "}}"#),
    );
    assert_eq!(
        submitted.get("ok"),
        Some(&PyValue::Bool(true)),
        "{submitted:?}"
    );
    submitted
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("background cmd id")
        .to_string()
}


fn run_six_exit_case(arrival_after_deadline: bool, continuous_len: usize, line_buffer: bool) {
    let rig = build_sink_rig();
    let route = prepare_console_route(&rig, line_buffer);
    release_initial_reader_barrier(&rig);
    let clock_advance_s = 6;
    run_six_exit_sample(
        &rig,
        &route,
        continuous_len,
        clock_advance_s,
        arrival_after_deadline,
    );
}

fn run_line_buffer_c06_case() {
    let rig = build_sink_rig();
    let route = prepare_console_route(&rig, true);
    release_initial_reader_barrier(&rig);
    send_password_prompt(&rig, &route);
    let _password_tx_start = submit_human_password_line(&rig, &route);
    let marks = sink_marks(&rig, &route);
    let (read_entered, read_release) = arm_reader_before_mask(&rig);
    let target_rx = format!("{SECRET}\r\n{FOLLOWING_PLAIN}\r\n");
    rig.device.push_rx(target_rx.as_bytes());
    read_entered
        .recv_timeout(Duration::from_secs(5))
        .expect("line-buffer human password 後，reader 在資料遮罩前停住");
    rig.service.clock.advance(Duration::from_secs(6));
    read_release
        .send(())
        .expect("釋放 line-buffer C06 遮罩前 reader barrier");

    let masked_rx = format!("{}\r\n{FOLLOWING_PLAIN}\r\n", "*".repeat(SECRET.len()));
    support::wait_until("line-buffer C06 WAL 收到完整 RX", || {
        wal_rx_payload(&rig).len() >= marks.wal_rx + masked_rx.len()
    });
    support::wait_until("line-buffer C06 mirror 收到完整 RX", || {
        rig.service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .is_some_and(|contents| contents.len() >= marks.mirror + masked_rx.len())
    });
    support::wait_until("line-buffer C06 console 收到完整 RX", || {
        route.output_console.written().len() >= marks.console + masked_rx.len()
    });
    support::wait_until("line-buffer C06 EventEngine 命中下一段明文", || {
        event_match_texts(&rig)
            .get(marks.events..)
            .is_some_and(|events| events.iter().any(|matched| matched == FOLLOWING_PLAIN))
    });

    let wal = wal_rx_payload(&rig);
    let wal_slice = &wal[marks.wal_rx..marks.wal_rx + masked_rx.len()];
    assert_eq!(wal_slice, masked_rx.as_bytes(), "line-buffer C06 WAL RX 精確值");
    let mirror = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("line-buffer C06 mirror");
    let mirror_slice = &mirror[marks.mirror..];
    assert_eq!(mirror_slice, masked_rx.as_bytes(), "line-buffer C06 mirror 精確值");
    let console = route.output_console.written();
    let console_slice = &console[marks.console..marks.console + masked_rx.len()];
    assert_eq!(console_slice, masked_rx.as_bytes(), "line-buffer C06 console 精確值");
    let events = event_match_texts(&rig);
    let event_slice = events.get(marks.events..).expect("line-buffer C06 events");
    assert_eq!(
        event_slice,
        ["*".repeat(SECRET.len()), FOLLOWING_PLAIN.to_string()],
        "line-buffer C06 EventEngine 精確序列"
    );
    let log = std::fs::read(&rig.log_path).expect("line-buffer C06 agent log");
    let log_slice = &log[marks.agent_log..];
    assert!(
        log_slice.is_empty(),
        "line-buffer human RX 依既有前景語意不進 agent log"
    );

    let outputs = [
        ("WAL", String::from_utf8_lossy(wal_slice).into_owned()),
        ("mirror", String::from_utf8_lossy(mirror_slice).into_owned()),
        ("console", String::from_utf8_lossy(console_slice).into_owned()),
        ("EventEngine", event_slice.join("\n")),
    ];
    for (name, sample) in &outputs {
        let mask = if *name == "EventEngine" {
            "*".repeat(SECRET.len())
        } else {
            format!("{}\r\n", "*".repeat(SECRET.len()))
        };
        assert!(
            audit_sink(sample, SECRET, &mask, FOLLOWING_PLAIN).is_ok(),
            "line-buffer C06 {name} 遮罩正例、明文反例與下一段明文正例：{sample:?}"
        );
        assert!(
            audit_sink(&format!("{sample}{SECRET}"), SECRET, &mask, FOLLOWING_PLAIN).is_err(),
            "line-buffer C06 {name} oracle 必須拒絕合成明文反例"
        );
    }
    // human console 輸入沒有 agent command id，且其 agent log 依既有前景語意排除；兩者在此列不適用。
}



fn run_secondary_six_exit_probe(rig: &SinkRig, route: &ConsoleRoute, continuous_len: usize) {
    run_authenticated_six_exit_sample(rig, route, continuous_len, None);
}

fn assert_six_exit_outputs(
    rig: &SinkRig,
    route: &ConsoleRoute,
    marks: &SinkMarks,
    cmd_id: &str,
    continuous_len: usize,
) {
    let tail = rig.service.call(
        "command.result_tail",
        &format!(r#"{{"cmd_id":"{cmd_id}","from_chunk":0,"limit":200}}"#),
    );
    let capture = match tail.get("chunks") {
        Some(PyValue::List(chunks)) => chunks
            .iter()
            .filter_map(PyValue::as_str)
            .collect::<String>(),
        other => panic!("result_tail chunks：{other:?}"),
    };
    let expected_mask = "*".repeat(SECRET.len() + continuous_len);
    let expected_rx = format!("{expected_mask}\r\n{FOLLOWING_PLAIN}\r\nroot@t:/# ");
    let expected_result = format!("{expected_mask}\n{FOLLOWING_PLAIN}\nroot@t:/# ");
    let expected_capture = expected_result.clone();
    let expected_mirror_delta = format!("r2f4-bg\n{expected_rx}");
    let target_arrived = || {
        let wal_len = wal_rx_payload(rig).len();
        let mirror_len = rig
            .service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .is_some_and(|contents| contents.len() >= marks.mirror + expected_rx.len());
        let console_len = route.output_console.written().len();
        wal_len >= marks.wal_rx + expected_rx.len()
            && mirror_len
            && event_match_texts(rig)
                .get(marks.events..)
                .is_some_and(|matches| matches.iter().any(|matched| matched == FOLLOWING_PLAIN))
            && console_len >= marks.console + expected_rx.len()
    };
    let target_deadline = Instant::now() + Duration::from_secs(10);
    while !target_arrived() && Instant::now() < target_deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        target_arrived(),
        "五出口 target RX 到達明確邊界：marks={marks:?}, expected_rx={expected_rx:?}, wal={:?}, mirror={:?}, events={:?}, console={:?}, result_tail={:?}",
        wal_rx_payload(rig),
        rig.service.wfs.contents(&rig.service.wal.mirror_path()),
        event_match_texts(rig),
        route.output_console.written(),
        rig.service.call("command.result_tail", &format!(r#"{{"cmd_id":"{cmd_id}","from_chunk":0,"limit":200}}"#)),
    );

    let decoded_rx = wal_rx_payload(rig);
    let mirror = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("mirror 內容");
    let event_matches = event_match_texts(rig);
    let console_bytes = route.output_console.written();
    let wal_slice = decoded_rx
        .get(marks.wal_rx..marks.wal_rx + expected_rx.len())
        .expect("WAL target 範圍");
    assert_eq!(wal_slice, expected_rx.as_bytes(), "WAL RX 目標切片精確值");
    let mirror_delta = mirror.get(marks.mirror..).expect("mirror baseline");
    assert_eq!(
        mirror_delta,
        expected_mirror_delta.as_bytes(),
        "mirror 本列完整切片含精確 RX、插入的 TX 命令與下一段明文"
    );
    let console_slice = console_bytes
        .get(marks.console..marks.console + expected_rx.len())
        .expect("human console target 範圍");
    assert_eq!(
        console_slice,
        expected_rx.as_bytes(),
        "human console 目標切片精確值"
    );
    assert_eq!(
        capture, expected_capture,
        "command.result_tail 目標切片精確值"
    );
    let event_delta = event_matches
        .get(marks.events..)
        .expect("EventEngine baseline");
    let following_pos = event_delta
        .iter()
        .position(|matched| matched == FOLLOWING_PLAIN)
        .expect("EventEngine 下一段明文事件");
    let event_slice = &event_delta[..=following_pos];
    let event_mask_count = (SECRET.len() + continuous_len)
        .div_ceil(EVENT_LINE_BUFFER_MAX_BYTES);
    let mut expected_events = vec!["*".repeat(SECRET.len()); event_mask_count];
    expected_events.push(FOLLOWING_PLAIN.to_string());
    assert_eq!(
        event_slice,
        expected_events,
        "EventEngine target matched_text 精確序列"
    );

    let event_text = event_slice.join("\n");
    let mirror_target = mirror_delta;
    let sinks = [
        (
            "WAL decoded payload",
            String::from_utf8_lossy(wal_slice).into_owned(),
        ),
        (
            "WAL mirror target slice",
            String::from_utf8_lossy(mirror_target).into_owned(),
        ),
        ("event match_recorded", event_text),
        (
            "human console",
            String::from_utf8_lossy(console_slice).into_owned(),
        ),
        ("command.result_tail", capture),
    ];
    let event_mask = "*".repeat(SECRET.len());
    for (name, sample) in &sinks {
        let sink_mask = if *name == "event match_recorded" {
            event_mask.as_str()
        } else {
            expected_mask.as_str()
        };
        assert!(
            audit_sink(
                &format!("{sample}{SECRET}{FOLLOWING_PLAIN}"),
                SECRET,
                sink_mask,
                FOLLOWING_PLAIN,
            )
            .is_err(),
            "{name} oracle 必須拒絕合成的明文外洩樣本"
        );
        audit_sink(sample, SECRET, sink_mask, FOLLOWING_PLAIN)
            .unwrap_or_else(|reason| panic!("{name}：{reason}; sample={sample:?}"));
    }
    assert_eq!(sinks.len(), 5, "前景 command target 精確涵蓋五個出口");
}

fn run_six_exit_prompt_candidate_case(line_buffer: bool) {
    let rig = build_sink_rig();
    let (input_id, input_console, output_console) = if line_buffer {
        let (line_id, line_console) = attach_console(&rig);
        let (_output_id, output_console) = attach_console(&rig);
        detach_console(&rig, &rig.client_id);
        support::wait_until(
            "raw owner 已關閉，line-buffer console 保持連線",
            || rig.console.closed(),
        );
        (line_id, line_console, output_console)
    } else {
        let (_output_id, output_console) = attach_console(&rig);
        (rig.client_id.clone(), rig.console.clone(), output_console)
    };

    rig.rx
        .set_password_prompt_matcher(None, Some("Password:".into()));
    set_event_probe(
        &rig.service,
        "prompt-masked",
        &"*".repeat(b"root@t:/# ".len()),
    );
    release_initial_reader_barrier(&rig);
    let rx_prompt_start = rig.rx.snapshot_len();
    let event_start = event_match_texts(&rig).len();
    rig.device.push_rx(b"Password: ");
    support::wait_until("password prompt 已到 RxWindow 與 console", || {
        rig.rx.text_from(rx_prompt_start).contains("Password: ")
            && String::from_utf8_lossy(&output_console.written()).contains("Password: ")
            && rig.rx.is_password_prompt_active()
    });

    rig.device.script_write(vec![FakeWriteStep::BlockForever]);
    let tx_start = rig.device.tx_len();
    let mut input = SECRET.as_bytes().to_vec();
    input.push(b'\r');
    input_console.push_input(&input);
    rig.device.wait_blocked();
    let expected_human_tx: &[u8] = if line_buffer {
        b"r2f4-password\n"
    } else {
        b"r2f4-password\r"
    };
    assert_eq!(
        rig.device.tx_since(tx_start),
        expected_human_tx,
        "human writer 已提交完整 secret line 並停在回報前"
    );

    let rx_start = rig.rx.snapshot_len();
    rig.prompt_barrier.armed.store(true, Ordering::SeqCst);
    rig.device.push_rx(b"r2f4-password\r\nroot@t:/# ");
    rig.prompt_entered
        .recv_timeout(Duration::from_secs(5))
        .expect("reader 已遮罩回顯並辨識 writer 回報前的 prompt");
    assert_eq!(
        rig.rx.r2f4_human_state_for_test(),
        (true, 1, 0, true),
        "prompt candidate 已處理，但 human writer 仍在途"
    );

    let (idle_tx, idle_rx) = bounded(1);
    let idle_armed = Arc::new(AtomicBool::new(false));
    let idle_armed_hook = Arc::clone(&idle_armed);
    let idle_hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        if idle_armed_hook.swap(false, Ordering::SeqCst) {
            let _ = idle_tx.try_send(());
        }
    });
    rig.rx.r2f4_set_idle_read_hook_for_test(Some(idle_hook));
    rig.service.clock.advance(Duration::from_secs(60));
    idle_armed.store(true, Ordering::SeqCst);
    rig.prompt_release
        .send(())
        .expect("釋放已完成遮罩與 prompt 判定的 RX barrier");
    idle_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("Clock 前進後 reader 實際取得有效 TimedOut/Data(0)");
    assert_eq!(
        rig.rx.r2f4_human_state_for_test(),
        (true, 1, 0, true),
        "writer 未回報時，idle 與時鐘前進不結束輸入保護或 prompt 證據"
    );
    rig.rx.r2f4_set_idle_read_hook_for_test(None);

    assert_eq!(
        rig.device.tx_since(tx_start),
        expected_human_tx,
        "reader 確認 prompt 前，human writer 仍未回報"
    );

    rig.device.release_block();
    support::wait_until("writer report 結束 prompt-seen 窗口", || {
        rig.rx.r2f4_human_state_for_test() == (false, 0, 0, false)
    });
    let next_reply = format!("{FOLLOWING_PLAIN}\r\nroot@t:/# ");
    rig.device
        .on_tx_reply(b"r2f4-after\n", next_reply.as_bytes());
    let submitted = rig.service.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"r2f4-after","mode":"bg","timeout_s":120.0}"#,
    );
    assert_eq!(
        submitted.get("ok"),
        Some(&PyValue::Bool(true)),
        "writer report 後提交的後續命令：{submitted:?}"
    );
    let cmd_id = submitted
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("後續 command id")
        .to_string();
    support::wait_until("後續 agent command 已送 UART", || {
        rig.device.tx_since(tx_start) == [expected_human_tx, b"r2f4-after\n"].concat()
    });
    support::wait_until("prompt-seen 後的後續命令完成", || {
        rig.service
            .registry
            .get(&cmd_id)
            .and_then(|row| {
                row.get("status")
                    .and_then(PyValue::as_str)
                    .map(str::to_string)
            })
            .as_deref()
            == Some("done")
    });
    assert!(rig
        .service
        .mgr
        .wait_for_rx_dispatch_for_test("COM0", Duration::from_secs(5)));
    rig.device
        .push_rx(format!("{FOLLOWING_PLAIN}\r\n").as_bytes());
    support::wait_until("command 完成後的非同步明文 RX 已發布", || {
        rig.rx
            .text_from(rx_start)
            .ends_with(&format!("{FOLLOWING_PLAIN}\r\n"))
    });
    support::wait_until(
        "command 完成後的非同步明文已進 agent log",
        || {
            std::fs::read_to_string(Path::new(&rig.log_path))
                .is_ok_and(|text| text.contains(FOLLOWING_PLAIN))
        },
    );

    let raw_internal = rig.rx.text_from(rx_start);
    let secret_mask = "*".repeat(SECRET.len());
    assert!(
        raw_internal.starts_with(&format!("{secret_mask}\r\nroot@t:/# ")),
        "prompt 原文只留在內部 RxWindow，secret 逐 byte 遮罩：{raw_internal:?}"
    );
    assert!(
        raw_internal.contains(FOLLOWING_PLAIN),
        "writer report 後的下一段 RX 進入 RxWindow：{raw_internal:?}"
    );

    let wal = String::from_utf8(
        rig.service
            .wfs
            .contents(&rig.service.wal.wal_path())
            .expect("WAL 內容"),
    )
    .expect("WAL UTF-8");
    let decoded_rx = wal
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .filter_map(|row| {
            row.get("payload_b64")
                .and_then(PyValue::as_str)
                .and_then(|payload| a2b_base64_lenient(payload.as_bytes()).ok())
        })
        .flatten()
        .collect::<Vec<_>>();
    let mirror = String::from_utf8(
        rig.service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .expect("mirror 內容"),
    )
    .expect("mirror UTF-8");
    let event_tail = rig.service.call("event.tail", r#"{"n":-1}"#);
    let event_text = event_tail
        .get("entries")
        .and_then(PyValue::as_array)
        .expect("event entries")
        .iter()
        .filter(|row| row.get("type").and_then(PyValue::as_str) == Some("match_recorded"))
        .filter_map(|row| row.get("matched_text").and_then(PyValue::as_str))
        .collect::<Vec<_>>()
        .join("\n");
    let agent_log = std::fs::read_to_string(Path::new(&rig.log_path)).expect("agent log");
    let tail = rig.service.call(
        "command.result_tail",
        &format!(r#"{{"cmd_id":"{cmd_id}","from_chunk":0,"limit":200}}"#),
    );
    let capture = match tail.get("chunks") {
        Some(PyValue::List(chunks)) => chunks
            .iter()
            .filter_map(PyValue::as_str)
            .collect::<String>(),
        other => panic!("result_tail chunks：{other:?}"),
    };
    let prompt_mask = "*".repeat(b"root@t:/# ".len());
    let sinks = [
        (
            "WAL decoded payload",
            String::from_utf8_lossy(&decoded_rx).into_owned(),
        ),
        ("mirror", mirror),
        ("event match_recorded", event_text),
        (
            "human console",
            String::from_utf8_lossy(&output_console.written()).into_owned(),
        ),
    ];
    for (name, sample) in &sinks {
        assert!(
            audit_sink(
                &format!("{sample}{SECRET}"),
                SECRET,
                &secret_mask,
                FOLLOWING_PLAIN,
            )
            .is_err(),
            "{name} oracle 必須拒絕合成明文反例"
        );
        assert!(!sample.contains(SECRET), "{name} 出現 secret 明文");
        assert!(
            sample.contains(&secret_mask),
            "{name} 缺少 secret 等長遮罩正例；sample={:?}",
            sample.chars().take(256).collect::<String>()
        );
        assert!(
            sample.contains(FOLLOWING_PLAIN),
            "{name} 缺少下一段明文正例；sample={:?}",
            sample.chars().take(256).collect::<String>()
        );
        assert!(
            sample.contains(&prompt_mask),
            "{name} 外部 prompt 必須等長遮罩"
        );
    }
    assert_eq!(
        sinks.len(),
        4,
        "human RX 的 WAL、mirror、event 與 console 各自接受 oracle"
    );
    assert!(!agent_log.contains(SECRET), "agent log 不含 secret 明文");
    if line_buffer {
        assert!(
            !agent_log.contains(&secret_mask) && !agent_log.contains(&prompt_mask),
            "line-buffer writer 的 foreground capture 依既有語意排除該 RX：{agent_log:?}"
        );
        assert!(
            audit_sink(
                &format!("{agent_log}{SECRET}"),
                SECRET,
                &secret_mask,
                FOLLOWING_PLAIN,
            )
            .is_err(),
            "line-buffer agent log oracle 必須拒絕個別合成的明文反例"
        );
    } else {
        assert!(
            agent_log.contains(&secret_mask) && agent_log.contains(&prompt_mask),
            "raw agent log 的 secret 與 prompt 都應有等長遮罩正例：{agent_log:?}"
        );
        assert!(
            audit_sink(
                &format!("{agent_log}{SECRET}"),
                SECRET,
                &secret_mask,
                FOLLOWING_PLAIN,
            )
            .is_err(),
            "raw agent log oracle 必須拒絕個別合成的明文反例"
        );
    }
    assert!(
        agent_log.contains(FOLLOWING_PLAIN),
        "agent log 有非同步明文正例"
    );
    assert!(
        capture.contains(FOLLOWING_PLAIN),
        "command.result_tail 有明文正例"
    );
    assert!(
        !capture.contains(SECRET),
        "command.result_tail 無 secret 明文"
    );
    assert!(
        audit_sink(
            &format!("{capture}{SECRET}"),
            SECRET,
            &secret_mask,
            FOLLOWING_PLAIN,
        )
        .is_err(),
        "command.result_tail oracle 必須拒絕個別合成的明文反例"
    );
    let prompt_mask = "*".repeat(b"root@t:/# ".len());
    support::wait_until("EventEngine prompt 證據已發布", || {
        event_match_texts(&rig)
            .get(event_start..)
            .is_some_and(|events| events.iter().any(|matched| matched == &prompt_mask))
    });
    set_event_probe(&rig.service, "prompt-masked", "R2F4-PROMPT-PROBE-OFF");
    rig.rx
        .set_password_prompt_matcher(None, Some("Password:".into()));
    let route = ConsoleRoute {
        input_id,
        input_console,
        output_console,
        line_buffer,
    };
    if line_buffer {
        let raw_control_route = attach_raw_control_route(&rig);
        run_secondary_six_exit_probe(&rig, &raw_control_route, 0);
    } else {
        run_secondary_six_exit_probe(&rig, &route, 0);
    }
}

fn audit_sink(
    sample: &str,
    secret: &str,
    masked: &str,
    following_plain: &str,
) -> Result<(), String> {
    if sample.contains(secret) {
        return Err("出現 secret 明文".into());
    }
    if !sample.contains(masked) {
        return Err("缺少等長遮罩正例".into());
    }
    if !sample.contains(following_plain) {
        return Err("缺少下一段明文正例".into());
    }
    Ok(())
}

#[test]
fn r2f4_bc16_six_exit_buffered_echo_after_deadline_is_masked() {
    let _test_lock = R2F4_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    run_six_exit_case(false, 0, false);
}

#[test]
fn r2f4_bc16_six_exit_unknown_nonempty_after_deadline_is_masked() {
    let _test_lock = R2F4_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    run_six_exit_case(true, 0, false);
}

#[test]
fn r2f4_bc16_six_exit_continuous_data_has_no_forced_cap() {
    let _test_lock = R2F4_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    run_six_exit_case(false, 70 * 1024, false);
}

#[test]
fn r2f4_bc16_six_exit_raw_prompt_candidate_stays_internal() {
    let _test_lock = R2F4_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    run_six_exit_prompt_candidate_case(false);
}

#[test]
fn r2f4_bc16_six_exit_line_buffer_prompt_candidate_stays_internal() {
    let _test_lock = R2F4_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    run_six_exit_prompt_candidate_case(true);
}

fn run_disconnect_backlog_case(line_buffer: bool) {
    let rig = build_sink_rig();
    release_initial_reader_barrier(&rig);
    let control_route = if line_buffer {
        // 先用 rig 初始 raw owner 完成六出口控制樣本，再建立第二條 line-buffer route；
        // 若先 attach line-buffer route，後接的控制 route 不是 raw owner。
        ConsoleRoute {
            input_id: rig.client_id.clone(),
            input_console: rig.console.clone(),
            output_console: rig.console.clone(),
            line_buffer: false,
        }
    } else {
        prepare_console_route(&rig, false)
    };
    run_authenticated_six_exit_sample(&rig, &control_route, 0, None);

    let route = if line_buffer {
        attach_line_buffer_route_preserving_raw_owner(&rig)
    } else {
        control_route.clone()
    };

    if line_buffer {
        detach_console(&rig, &rig.client_id);
        support::wait_until("raw control owner 關閉、line-buffer input 留存", || {
            rig.console.closed()
        });
        let console_list = rig
            .service
            .call("session.console_list", r#"{"selector":"COM0"}"#);
        let consoles = console_list
            .get("consoles")
            .and_then(PyValue::as_array)
            .expect("C20b line-buffer console list");
        let input = consoles
            .iter()
            .find(|row| {
                row.get("client_id").and_then(PyValue::as_str) == Some(route.input_id.as_str())
            })
            .expect("C20b line-buffer input route remains attached");
        assert_eq!(
            input.get("interactive_owner"),
            Some(&PyValue::Bool(false)),
            "C20b password and backlog input use the line-buffer console after raw owner detach"
        );
    }
    send_password_prompt(&rig, &route);
    let _password_tx_start = submit_human_password_line(&rig, &route);
    let marks = sink_marks(&rig, &route);
    let expected_rx = format!(
        "{}\r\n{FOLLOWING_PLAIN}\r\nroot@t:/# ",
        "*".repeat(SECRET.len())
    );
    let (read_entered, read_release) = arm_reader_before_mask(&rig);
    rig.device.script_write(vec![FakeWriteStep::BlockForever]);

    let tx_start = rig.device.tx_len();
    route.input_console.push_input(b"first\r");
    support::wait_until("第一筆 line-buffer/raw input 離開 console buffer", || {
        route.input_console.input_pending() == 0
    });
    assert!(rig
        .service
        .mgr
        .wait_data_lane_barrier_for_test("COM0", Duration::from_secs(5)));
    if !line_buffer {
        rig.device.wait_blocked();
        assert_eq!(
            rig.device.tx_since(tx_start),
            b"first\r",
            "第一筆 raw human TX 已進入明確的 fake writer barrier"
        );
    }

    route.input_console.push_input(b"second\r");
    support::wait_until("第二筆輸入已離開 console input buffer", || {
        route.input_console.input_pending() == 0
    });
    assert!(rig
        .service
        .mgr
        .wait_data_lane_barrier_for_test("COM0", Duration::from_secs(5)));

    if !line_buffer {
        let detached = rig.service.call(
            "session.console_detach",
            &format!(r#"{{"selector":"COM0","client_id":"{}"}}"#, route.input_id),
        );
        assert_eq!(
            detached.get("ok"),
            Some(&PyValue::Bool(true)),
            "{detached:?}"
        );
        support::wait_until("raw input console 已關閉", || route.input_console.closed());
    }

    if line_buffer {
        assert_eq!(
            rig.device.tx_since(tx_start),
            b"",
            "line-buffer password command 尚待 DUT prompt；兩筆已受理輸入仍在 backlog"
        );
    } else {
        assert_eq!(
            rig.device.tx_since(tx_start),
            b"first\r",
            "第一筆 raw 輸入在 writer 阻塞，第二筆已受理入 backlog"
        );
    }

    rig.device
        .push_rx(format!("{SECRET}\r\n{FOLLOWING_PLAIN}\r\nroot@t:/# ").as_bytes());
    read_entered
        .recv_timeout(Duration::from_secs(5))
        .expect("C20 主 reader 在遮罩前讀到正式 password echo");
    rig.service.clock.advance(Duration::from_secs(6));
    read_release
        .send(())
        .expect("釋放 C20 遮罩前 reader barrier");
    assert!(rig
        .service
        .mgr
        .wait_for_rx_dispatch_for_test("COM0", Duration::from_secs(5)));
    support::wait_until("C20 EventEngine 下一段明文事件已發布", || {
        event_match_texts(&rig)
            .get(marks.events..)
            .is_some_and(|events| events.iter().any(|matched| matched == FOLLOWING_PLAIN))
    });
    if line_buffer {
        rig.device.wait_blocked();
        assert_eq!(
            rig.device.tx_since(tx_start),
            b"first\n",
            "DUT prompt 結案後第一筆 line-buffer backlog 到達 writer barrier"
        );
        let detached = rig.service.call(
            "session.console_detach",
            &format!(r#"{{"selector":"COM0","client_id":"{}"}}"#, route.input_id),
        );
        assert_eq!(
            detached.get("ok"),
            Some(&PyValue::Bool(true)),
            "{detached:?}"
        );
        support::wait_until("line-buffer backlog input 已斷線", || {
            route.input_console.closed()
        });
    }
    rig.device.release_block();

    if line_buffer {
        let first_tx_mirror = format!("{expected_rx}first\n");
        support::wait_until("C20b first TX 已完整寫入 mirror", || {
            rig.service
                .wfs
                .contents(&rig.service.wal.mirror_path())
                .and_then(|mirror| mirror.get(marks.mirror..).map(<[u8]>::to_vec))
                .is_some_and(|delta| delta == first_tx_mirror.as_bytes())
        });
        rig.device.push_rx(b"root@t:/# ");
        assert!(rig
            .service
            .mgr
            .wait_for_rx_dispatch_for_test("COM0", Duration::from_secs(5)));
    }

    let expected_tx = if line_buffer {
        b"first\nsecond\n".as_slice()
    } else {
        b"first\rsecond\r".as_slice()
    };
    support::wait_until("兩筆斷線前已收輸入都送入 UART", || {
        rig.device.tx_since(tx_start) == expected_tx
    });
    assert_eq!(rig.device.tx_since(tx_start), expected_tx);

    let decoded_rx = wal_rx_payload(&rig);
    let c20_rx = decoded_rx
        .get(marks.wal_rx..marks.wal_rx + expected_rx.len())
        .expect("C20 WAL target 範圍");
    assert_eq!(c20_rx, expected_rx.as_bytes(), "C20 WAL target 精確切片");
    if line_buffer {
        let prompt_start = marks.wal_rx + expected_rx.len();
        let prompt_end = prompt_start + b"root@t:/# ".len();
        assert_eq!(
            decoded_rx.get(prompt_start..prompt_end),
            Some(b"root@t:/# ".as_slice()),
            "C20b 第一筆 line-buffer command 的 DUT prompt 精確 WAL 切片"
        );
    }

    let mirror = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("mirror 內容");
    let mirror_delta = mirror.get(marks.mirror..).expect("C20 mirror baseline");
    let expected_mirror_delta = if line_buffer {
        format!("{expected_rx}first\nroot@t:/# second\n")
    } else {
        format!("{expected_rx}first\rsecond\r")
    };
    assert_eq!(
        mirror_delta,
        expected_mirror_delta.as_bytes(),
        "C20 mirror 完整切片含遮罩 RX、下一段明文及兩筆 echo TX"
    );
    let mirror_target = mirror_delta;

    let matches = event_match_texts(&rig);
    let event_delta = matches
        .get(marks.events..)
        .expect("C20 EventEngine baseline");
    let following_pos = event_delta
        .iter()
        .position(|matched| matched == FOLLOWING_PLAIN)
        .expect("C20 EventEngine 下一段明文事件");
    let c20_matches = &event_delta[..=following_pos];
    assert_eq!(
        c20_matches,
        ["*".repeat(SECRET.len()), FOLLOWING_PLAIN.to_string()],
        "C20 EventEngine target matched_text 精確序列"
    );

    let console_bytes = route.output_console.written();
    let c20_output = console_bytes
        .get(marks.console..marks.console + expected_rx.len())
        .expect("C20 console target 範圍");
    assert_eq!(
        c20_output,
        expected_rx.as_bytes(),
        "C20 console target 精確切片"
    );
    if line_buffer {
        assert_eq!(
            console_bytes.get(marks.console + expected_rx.len()..),
            Some(b"root@t:/# ".as_slice()),
            "C20b line-buffer command completion prompt 精確 console 切片"
        );
    }

    let agent_log_bytes = std::fs::read(&rig.log_path).expect("agent log");
    let agent_log_slice = String::from_utf8_lossy(
        agent_log_bytes
            .get(marks.agent_log..)
            .expect("C20 agent log baseline"),
    )
    .into_owned();
    let secret_mask = "*".repeat(SECRET.len());
    let direct_sinks = [
        ("WAL", String::from_utf8_lossy(c20_rx).into_owned()),
        (
            "mirror",
            String::from_utf8_lossy(mirror_target).into_owned(),
        ),
        ("event", c20_matches.join("\n")),
        ("console", String::from_utf8_lossy(c20_output).into_owned()),
    ];
    for (name, sample) in &direct_sinks {
        assert!(
            audit_sink(sample, SECRET, &secret_mask, FOLLOWING_PLAIN).is_ok(),
            "C20 {name} 遮罩正例、下一段明文正例與明文反例：{sample:?}"
        );
        assert!(
            audit_sink(
                &format!("{sample}{SECRET}"),
                SECRET,
                &secret_mask,
                FOLLOWING_PLAIN,
            )
            .is_err(),
            "C20 {name} oracle 必須拒絕合成明文反例"
        );
    }

    if line_buffer {
        assert_eq!(
            agent_log_slice, "",
            "line-buffer human RX 與 completion prompt 不進 agent log"
        );
        assert!(
            !agent_log_slice.contains(SECRET),
            "line-buffer foreground agent capture 不含 human RX 明文"
        );
        assert!(
            audit_sink(
                &format!("{agent_log_slice}{SECRET}"),
                SECRET,
                &secret_mask,
                FOLLOWING_PLAIN,
            )
            .is_err(),
            "line-buffer agent log oracle 必須拒絕合成明文反例"
        );
    } else {
        let expected_agent = format!("{secret_mask}\n{FOLLOWING_PLAIN}\nroot@t:/# ");
        assert_eq!(
            agent_log_slice, expected_agent,
            "raw agent log 目標切片使用 LF 正規化且精確"
        );
        assert!(
            audit_sink(&agent_log_slice, SECRET, &secret_mask, FOLLOWING_PLAIN).is_ok(),
            "raw agent log 遮罩正例與下一段明文正例"
        );
        assert!(
            audit_sink(
                &format!("{agent_log_slice}{SECRET}"),
                SECRET,
                &secret_mask,
                FOLLOWING_PLAIN,
            )
            .is_err(),
            "raw agent log oracle 必須拒絕合成明文反例"
        );
    }

    assert_eq!(
        direct_sinks.len(),
        4,
        "C20 WAL、mirror、event、console 四出口精確切片"
    );
    assert_eq!(
        rig.device.tx_since(tx_start),
        expected_tx,
        "console detach 不得丟棄已收 backlog"
    );
    // Human console RX 沒有 command id，因此 command.result_tail 在本列不適用。
}

#[test]
fn r2f4_bc16_raw_disconnect_backlog_survives_window_expiry() {
    let _test_lock = R2F4_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    run_disconnect_backlog_case(false);
}

#[test]
fn r2f4_bc16_line_buffer_disconnect_backlog_survives_window_expiry() {
    let _test_lock = R2F4_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    run_disconnect_backlog_case(true);
}

impl Drop for SinkRig {
    fn drop(&mut self) {
        let _ = self.release.try_send(());
        let _ = self.prompt_release.try_send(());
    }
}

#[derive(Clone)]
struct ConsoleRoute {
    input_id: String,
    input_console: sw_pal::fakes::console::FakeConsoleRef,
    output_console: sw_pal::fakes::console::FakeConsoleRef,
    line_buffer: bool,
}

#[derive(Clone, Copy, Debug)]
struct SinkMarks {
    wal_rx: usize,
    mirror: usize,
    events: usize,
    console: usize,
    agent_log: usize,
}

fn prepare_console_route(rig: &SinkRig, line_buffer: bool) -> ConsoleRoute {
    if line_buffer {
        let (input_id, input_console) = attach_console(rig);
        let (_output_id, output_console) = attach_console(rig);
        detach_console(rig, &rig.client_id);
        support::wait_until("raw owner 關閉，line-buffer route 保持連線", || {
            rig.console.closed()
        });
        ConsoleRoute {
            input_id,
            input_console,
            output_console,
            line_buffer,
        }
    } else {
        let (_output_id, output_console) = attach_console(rig);
        ConsoleRoute {
            input_id: rig.client_id.clone(),
            input_console: rig.console.clone(),
            output_console,
            line_buffer,
        }
    }
}

fn attach_raw_control_route(rig: &SinkRig) -> ConsoleRoute {
    let (input_id, input_console) = attach_console(rig);
    let (_output_id, output_console) = attach_console(rig);
    ConsoleRoute {
        input_id,
        input_console,
        output_console,
        line_buffer: false,
    }
}

fn attach_line_buffer_route_preserving_raw_owner(rig: &SinkRig) -> ConsoleRoute {
    let (input_id, input_console) = attach_console(rig);
    let (_output_id, output_console) = attach_console(rig);
    ConsoleRoute {
        input_id,
        input_console,
        output_console,
        line_buffer: true,
    }
}

fn release_initial_reader_barrier(rig: &SinkRig) {
    rig.release
        .send(())
        .expect("釋放 ServiceRig 啟動時的 reader barrier");
    let rx_start = rig.rx.snapshot_len();
    rig.device.push_rx(b"R2F4-BASELINE-READY\r\n");
    support::wait_until("正式 reader 發布 EventEngine queue sentinel", || {
        rig.rx
            .text_from(rx_start)
            .ends_with("R2F4-BASELINE-READY\r\n")
            && event_match_texts(rig)
                .iter()
                .any(|matched| matched == "R2F4-BASELINE-READY")
    });
}

fn send_password_prompt(rig: &SinkRig, route: &ConsoleRoute) {
    rig.rx
        .set_password_prompt_matcher(None, Some("Password:".into()));
    let rx_start = rig.rx.snapshot_len();
    rig.device.push_rx(b"\r\nPassword: ");
    support::wait_until(
        "正式 reader 收到 password prompt 並啟用 matcher",
        || {
            rig.rx.text_from(rx_start).ends_with("\r\nPassword: ")
                && rig.rx.is_password_prompt_active()
                && String::from_utf8_lossy(&route.output_console.written()).contains("Password: ")
        },
    );
}

fn arm_reader_at_masked_secret(rig: &SinkRig) {
    *rig.read_barrier
        .trigger
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = "*".repeat(SECRET.len()).into_bytes();
    rig.read_barrier.armed.store(true, Ordering::SeqCst);
}

fn arm_reader_before_mask(rig: &SinkRig) -> (Receiver<()>, Sender<()>) {
    let (entered_tx, entered_rx) = bounded(1);
    let (release_tx, release_rx) = bounded(1);
    let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        let _ = entered_tx.try_send(());
        release_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("測試透過 before-mask hook 釋放正式 reader");
    });
    rig.rx.r2f4_set_before_mask_hook_for_test(Some(hook));
    (entered_rx, release_tx)
}

fn submit_human_password_line(rig: &SinkRig, route: &ConsoleRoute) -> usize {
    let tx_start = rig.device.tx_len();
    let input = [SECRET.as_bytes(), b"\r"].concat();
    route.input_console.push_input(&input);
    let expected_tx: &[u8] = if route.line_buffer {
        b"r2f4-password\n"
    } else {
        b"r2f4-password\r"
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while rig.device.tx_since(tx_start) != expected_tx && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        rig.device.tx_since(tx_start),
        expected_tx,
        "human password line 寫至 fake DUT；human={:?} input_pending={} rx={:?}",
        rig.rx.r2f4_human_state_for_test(),
        route.input_console.input_pending(),
        rig.rx.text_from(0),
    );
    support::wait_until("password writer report 建立 AwaitBoundary 窗口", || {
        rig.rx.r2f4_human_state_for_test() == (false, 0, 1, false)
    });
    assert_eq!(rig.device.tx_since(tx_start), expected_tx);
    tx_start
}

fn sink_marks(rig: &SinkRig, route: &ConsoleRoute) -> SinkMarks {
    SinkMarks {
        wal_rx: wal_rx_payload(rig).len(),
        mirror: rig
            .service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .expect("mirror baseline")
            .len(),
        events: event_match_texts(rig).len(),
        console: route.output_console.written().len(),
        agent_log: std::fs::read(&rig.log_path)
            .expect("agent log baseline")
            .len(),
    }
}

fn wait_background_done(rig: &SinkRig, cmd_id: &str, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut status = None;
    while Instant::now() < deadline {
        status = rig.service.registry.get(cmd_id).and_then(|row| {
            row.get("status")
                .and_then(PyValue::as_str)
                .map(str::to_string)
        });
        if status.as_deref() == Some("done") {
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let capture = rig.service.call(
        "command.result_tail",
        &format!(r#"{{"cmd_id":"{cmd_id}","from_chunk":0,"limit":200}}"#),
    );
    panic!(
        "{label}: status={status:?}, registry={:?}, tx={:?}, rx={:?}, human_state={:?}, result_tail={capture:?}",
        rig.service.registry.get(cmd_id),
        rig.device.tx_since(0),
        rig.rx.text_from(0),
        rig.rx.r2f4_human_state_for_test(),
    );
}

fn wait_background_tx(rig: &SinkRig, cmd_id: &str, tx_start: usize) {
    let expected_len = tx_start + b"r2f4-bg\n".len();
    let deadline = Instant::now() + Duration::from_secs(10);
    while rig.device.tx_len() < expected_len && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(
        rig.device.tx_len() >= expected_len,
        "background command TX event missing: cmd={:?}, sessions={:?}, tx={:?}, human={:?}, rx={:?}",
        rig.service.registry.get(cmd_id),
        rig.service.call("session.list", "{}"),
        rig.device.tx_since(tx_start),
        rig.rx.r2f4_human_state_for_test(),
        rig.rx.text_from(0),
    );
}

fn run_six_exit_sample(
    rig: &SinkRig,
    route: &ConsoleRoute,
    continuous_len: usize,
    clock_advance_s: u64,
    arrival_after_deadline: bool,
) {
    send_password_prompt(rig, route);
    let _password_tx_start = submit_human_password_line(rig, route);
    let marks = sink_marks(rig, route);
    let (read_entered, read_release) = arm_reader_before_mask(rig);
    if continuous_len > 0 {
        arm_reader_at_masked_secret(rig);
    }
    let command_tx_start = rig.device.tx_len();
    if arrival_after_deadline {
        rig.service
            .clock
            .advance(Duration::from_secs(clock_advance_s));
    }
    let cmd_id = submit_reply_with_timeout(rig, continuous_len, 120.0);
    wait_background_tx(rig, &cmd_id, command_tx_start);
    read_entered
        .recv_timeout(Duration::from_secs(5))
        .expect("主 reader 在正式 command 回覆遮罩前停住");
    if !arrival_after_deadline {
        rig.service
            .clock
            .advance(Duration::from_secs(clock_advance_s));
    }
    read_release.send(()).expect("釋放正式 reader 的遮罩前 barrier");
    if continuous_len > 0 {
        rig.read_entered
            .recv_timeout(Duration::from_secs(5))
            .expect("連續資料首段遮罩到達 observer barrier");
        rig.release
            .send(())
            .expect("釋放連續資料首段 observer barrier");
    }

    wait_background_done(rig, &cmd_id, "background command 完成");
    assert!(rig
        .service
        .mgr
        .wait_for_rx_dispatch_for_test("COM0", Duration::from_secs(5)));
    assert_six_exit_outputs(rig, route, &marks, &cmd_id, continuous_len);
    run_agent_log_async_sample(rig, route, &cmd_id);
}

fn run_authenticated_six_exit_sample(
    rig: &SinkRig,
    route: &ConsoleRoute,
    continuous_len: usize,
    advance_after_queue_s: Option<u64>,
) {
    send_password_prompt(rig, route);
    let _password_tx_start = submit_human_password_line(rig, route);
    let marks = sink_marks(rig, route);
    let (read_entered, read_release) = arm_reader_before_mask(rig);
    let command_tx_start = rig.device.tx_len();
    let cmd_id = submit_reply_with_timeout(rig, continuous_len, 120.0);
    wait_background_tx(rig, &cmd_id, command_tx_start);
    read_entered
        .recv_timeout(Duration::from_secs(5))
        .expect("主 reader 在已認證 command 回覆遮罩前停住");
    if let Some(seconds) = advance_after_queue_s {
        rig.service.clock.advance(Duration::from_secs(seconds));
    }
    read_release
        .send(())
        .expect("釋放已認證 sample 的遮罩前 barrier");
    wait_background_done(rig, &cmd_id, "已認證 sample background command 完成");
    assert!(rig
        .service
        .mgr
        .wait_for_rx_dispatch_for_test("COM0", Duration::from_secs(5)));
    assert_six_exit_outputs(rig, route, &marks, &cmd_id, continuous_len);
    run_agent_log_async_sample(rig, route, &cmd_id);
}

fn run_agent_log_async_sample(rig: &SinkRig, route: &ConsoleRoute, cmd_id: &str) {
    support::wait_until("前一背景命令已離開前景 busy 狀態", || {
        rig.service
            .registry
            .get(cmd_id)
            .is_some_and(|row| row.get("status").and_then(PyValue::as_str) == Some("done"))
    });
    set_event_probe(&rig.service, "secret-masked", &"*".repeat(SECRET.len()));
    send_password_prompt(rig, route);
    let _password_tx_start = submit_human_password_line(rig, route);
    let baseline = std::fs::read(&rig.log_path)
        .expect("agent log baseline")
        .len();
    let events_before = event_match_texts(rig).len();
    let rx_start = rig.rx.snapshot_len();
    let async_rx = format!("{SECRET}\r\n{FOLLOWING_PLAIN}\r\n");
    rig.device.push_rx(async_rx.as_bytes());
    let expected_rx = format!("{}\r\n{FOLLOWING_PLAIN}\r\n", "*".repeat(SECRET.len()));
    support::wait_until("非前景 async RX 經正式 reader 遮罩發布", || {
        rig.rx.text_from(rx_start).ends_with(&expected_rx)
    });
    let expected = format!("{}\n{FOLLOWING_PLAIN}\n", "*".repeat(SECRET.len()));
    support::wait_until("非前景 async RX 寫入 agent log", || {
        std::fs::read(&rig.log_path).is_ok_and(|bytes| bytes.len() >= baseline + expected.len())
    });
    support::wait_until("非前景 async RX EventEngine 命中已發布", || {
        event_match_texts(rig)
            .get(events_before..)
            .is_some_and(|matches| matches.iter().any(|matched| matched == FOLLOWING_PLAIN))
    });
    let async_events = event_match_texts(rig);
    assert_eq!(
        async_events.get(events_before..).expect("async EventEngine baseline"),
        ["*".repeat(SECRET.len()), FOLLOWING_PLAIN.to_string()],
        "async EventEngine 遮罩與下一段明文的精確序列"
    );
    let log = std::fs::read(&rig.log_path).expect("agent log async sample");
    let actual = log.get(baseline..).expect("agent log async baseline");
    assert_eq!(actual, expected.as_bytes(), "agent log async slice 精確值");
    assert!(
        audit_sink(
            &String::from_utf8_lossy(actual),
            SECRET,
            &"*".repeat(SECRET.len()),
            FOLLOWING_PLAIN,
        )
        .is_ok(),
        "agent log async slice 含遮罩正例與下一段明文正例"
    );
    assert!(
        audit_sink(
            &format!(
                "{}{}{}",
                String::from_utf8_lossy(actual),
                SECRET,
                FOLLOWING_PLAIN
            ),
            SECRET,
            &"*".repeat(SECRET.len()),
            FOLLOWING_PLAIN,
        )
        .is_err(),
        "agent log oracle 拒絕個別合成的明文反例"
    );
}

#[test]
fn r2f4_bc16_six_exit_line_buffered_echo_queued_before_deadline_stays_masked() {
    let _test_lock = R2F4_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    run_line_buffer_c06_case();
}
