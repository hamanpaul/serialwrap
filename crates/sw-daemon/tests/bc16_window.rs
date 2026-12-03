//! BC-16 r2f4：ServiceRig 六個外部出口接線與遮罩 oracle。
#![cfg(feature = "test-fakes")]

mod support;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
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
}

impl RxObserver for ReadBarrier {
    fn on_rx(&self, _com: &str, data: &[u8], _wal_seq: u64) {
        if data == b"R2F4-HOLD\r\n" && self.armed.swap(false, Ordering::SeqCst) {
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
        "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:/# '\n    timeout_s: 20.0\ndefaults:\n  log_dir: '{}'\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n",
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
    let service = ServiceRig::build_with_env_serial_console_observers(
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
    );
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

fn console_output_text(rig: &SinkRig) -> String {
    let factory = rig.service.console.as_ref().expect("fake PTY factory");
    let bytes = factory
        .created()
        .into_iter()
        .flat_map(|(_, console)| console.written())
        .collect::<Vec<_>>();
    String::from_utf8_lossy(&bytes).into_owned()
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
        ("secret-plain", SECRET.to_string()),
        ("secret-masked", "*".repeat(SECRET.len())),
        ("following-plain", FOLLOWING_PLAIN.to_string()),
        ("following-masked", "*".repeat(FOLLOWING_PLAIN.len())),
        ("prompt-masked", "*".repeat(b"root@t:/# ".len())),
    ] {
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
    let enabled = rig.call("event.com_enable", r#"{"selector":"COM0"}"#);
    assert_eq!(enabled.get("ok"), Some(&PyValue::Bool(true)), "{enabled:?}");
}

fn submit_reply(rig: &SinkRig, continuous_len: usize) -> String {
    submit_reply_with_timeout(rig, continuous_len, 20.0)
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
        &format!(r#"{{"selector":"COM0","cmd":"r2f4-bg","mode":"bg","timeout_s":{timeout_s}}}"#),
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

fn publish_nonforeground_masked_rx(rig: &SinkRig, continuous_len: usize, deadline_expired: bool) {
    rig.read_barrier.armed.store(true, Ordering::SeqCst);
    rig.device.push_rx(b"R2F4-HOLD\r\n");
    rig.read_entered
        .recv_timeout(Duration::from_secs(5))
        .expect("reader 在命令結束後的第二個 barrier 停住");

    let now = rig.service.clock.mono_ns();
    let deadline = if deadline_expired {
        now
    } else {
        now.saturating_add(3_600_000_000_000)
    };
    rig.rx
        .r2f4_set_human_window_for_test(now, Some(deadline), false, 1);
    let mut reply = Vec::with_capacity(SECRET.len() + continuous_len + FOLLOWING_PLAIN.len() + 32);
    reply.extend_from_slice(SECRET.as_bytes());
    reply.extend(std::iter::repeat(b'Z').take(continuous_len));
    reply.extend_from_slice(b"\r\n");
    reply.extend_from_slice(FOLLOWING_PLAIN.as_bytes());
    reply.extend_from_slice(b"\r\nroot@t:/# ");
    rig.device.push_rx(&reply);
    rig.release
        .send(())
        .expect("釋放 reader，命令結束後接收獨立 human RX");
    assert!(rig
        .service
        .mgr
        .wait_for_rx_dispatch_for_test("COM0", Duration::from_secs(5)));
}

fn run_six_exit_case(arrival_after_deadline: bool, continuous_len: usize) {
    let rig = build_sink_rig();
    run_initial_six_exit_case(&rig, arrival_after_deadline, continuous_len);
}

fn run_initial_six_exit_case(rig: &SinkRig, arrival_after_deadline: bool, continuous_len: usize) {
    let before = rig.service.clock.mono_ns();
    let deadline = before.saturating_add(5_000_000_000);
    let tx_before = rig.device.tx_len();
    rig.rx
        .r2f4_set_human_window_for_test(before, Some(deadline), false, 1);

    if arrival_after_deadline {
        rig.service.clock.advance(Duration::from_secs(6));
    }
    let cmd_id = if continuous_len > 0 {
        submit_reply_with_timeout(rig, continuous_len, 120.0)
    } else {
        submit_reply(rig, 0)
    };
    support::wait_until("command write 已送至 fake DUT", || {
        rig.device.tx_len() >= tx_before + b"r2f4-bg\n".len()
    });
    if !arrival_after_deadline {
        let delay = if continuous_len > 0 { 40 } else { 6 };
        rig.service.clock.advance(Duration::from_secs(delay));
    }
    // 相同絕對 deadline；修前 Instant test adapter 將已到期時間映射為 expired。
    rig.rx
        .r2f4_set_human_window_for_test(rig.service.clock.mono_ns(), Some(deadline), false, 1);
    rig.release
        .send(())
        .expect("釋放 reader barrier，讓排隊資料進正式六出口路徑");

    support::wait_until("background command 完成", || {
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
    assert!(
        rig.service
            .mgr
            .wait_for_rx_dispatch_for_test("COM0", Duration::from_secs(5)),
        "reader watermark 已完成 actor dispatch"
    );

    assert_six_exit_outputs(rig, &cmd_id, continuous_len, true);
}

fn run_initial_six_exit_control(rig: &SinkRig, continuous_len: usize) {
    let before = rig.service.clock.mono_ns();
    let deadline = before.saturating_add(3_600_000_000_000);
    let tx_before = rig.device.tx_len();
    rig.rx
        .r2f4_set_human_window_for_test(before, Some(deadline), false, 1);
    let cmd_id = submit_reply_with_timeout(rig, continuous_len, 120.0);
    support::wait_until("C20 六出口控制命令已送至 fake DUT", || {
        rig.device.tx_len() >= tx_before + b"r2f4-bg\n".len()
    });
    rig.rx
        .r2f4_set_human_window_for_test(rig.service.clock.mono_ns(), Some(deadline), false, 1);
    rig.release
        .send(())
        .expect("釋放 C20 六出口控制 reader barrier");
    support::wait_until("C20 六出口控制命令完成", || {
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
    assert_six_exit_outputs(rig, &cmd_id, continuous_len, false);
}

fn run_secondary_six_exit_probe(rig: &SinkRig, continuous_len: usize) {
    rig.read_barrier.armed.store(true, Ordering::SeqCst);
    rig.device.push_rx(b"R2F4-HOLD\r\n");
    rig.read_entered
        .recv_timeout(Duration::from_secs(5))
        .expect("六出口補充 probe 的 reader barrier");

    let before = rig.service.clock.mono_ns();
    let deadline = before.saturating_add(3_600_000_000_000);
    rig.rx
        .r2f4_set_human_window_for_test(before, Some(deadline), false, 1);
    let tx_before = rig.device.tx_len();
    let cmd_id = submit_reply_with_timeout(rig, continuous_len, 120.0);
    support::wait_until("補充 probe command write 已送至 fake DUT", || {
        rig.device.tx_len() >= tx_before + b"r2f4-bg\n".len()
    });
    rig.rx
        .r2f4_set_human_window_for_test(rig.service.clock.mono_ns(), Some(deadline), false, 1);
    rig.release
        .send(())
        .expect("釋放補充 probe barrier，讓背景回覆進入 reader");

    support::wait_until("補充 probe background command 完成", || {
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
    assert!(
        rig.service
            .mgr
            .wait_for_rx_dispatch_for_test("COM0", Duration::from_secs(5)),
        "補充 probe reader watermark 已完成 actor dispatch"
    );
    assert_six_exit_outputs(rig, &cmd_id, continuous_len, false);
}

fn assert_six_exit_outputs(
    rig: &SinkRig,
    cmd_id: &str,
    continuous_len: usize,
    deadline_expired: bool,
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
    // Background capture 是 command.result_tail 的來源；非同步 human RX 則單獨證明 agent log 接線。
    let event_mask = "*".repeat(SECRET.len());
    let log_path = Path::new(&rig.log_path);
    let log_start = std::fs::read(log_path).expect("agent log baseline").len();
    publish_nonforeground_masked_rx(&rig, continuous_len, deadline_expired);
    let expected_mask = "*".repeat(SECRET.len() + continuous_len);
    support::wait_until("agent log 收到本次非同步 RX 的明文邊界", || {
        std::fs::read_to_string(log_path)
            .ok()
            .and_then(|text| text.get(log_start..).map(str::to_string))
            .is_some_and(|text| text.contains(FOLLOWING_PLAIN) && text.contains("root@t:/# "))
    });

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
    support::wait_until(
        "EventEngine 記錄本次 RX 的下一段明文命中",
        || {
            let matches = event_match_texts(rig);
            matches.iter().any(|text| text == FOLLOWING_PLAIN)
        },
    );
    let event_text = event_match_texts(rig).join("\n");
    let console_text = console_output_text(rig);
    let agent_log = std::fs::read_to_string(Path::new(&rig.log_path)).expect("agent log");
    let raw_sample = format!("{expected_mask}\r\n{FOLLOWING_PLAIN}\r\nroot@t:/# ");
    let normalized_sample = format!("{expected_mask}\n{FOLLOWING_PLAIN}\nroot@t:/# ");
    let sinks = [
        (
            "WAL decoded payload",
            String::from_utf8_lossy(&decoded_rx).into_owned(),
            raw_sample.as_str(),
            expected_mask.as_str(),
        ),
        (
            "mirror",
            mirror,
            raw_sample.as_str(),
            expected_mask.as_str(),
        ),
        (
            "event match_recorded",
            event_text,
            event_mask.as_str(),
            event_mask.as_str(),
        ),
        (
            "human console",
            console_text,
            raw_sample.as_str(),
            expected_mask.as_str(),
        ),
        (
            "agent log",
            agent_log,
            normalized_sample.as_str(),
            expected_mask.as_str(),
        ),
        (
            "command.result_tail",
            capture,
            normalized_sample.as_str(),
            expected_mask.as_str(),
        ),
    ];
    for (name, sample, exact_fragment, sink_mask) in &sinks {
        assert!(
            sample.contains(exact_fragment),
            "{name} 未包含精確出口片段 {exact_fragment:?}"
        );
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
        audit_sink(sample, SECRET, sink_mask, FOLLOWING_PLAIN).unwrap_or_else(|reason| {
            let preview = sample.chars().take(256).collect::<String>();
            panic!(
                "{name}：{reason}; sample_prefix={preview:?}; sample_len={}",
                sample.len()
            )
        });
    }
    assert_eq!(sinks.len(), 6, "六個 sink 必須各自獨立通過 oracle");
}

fn run_six_exit_prompt_candidate_case(line_buffer: bool) {
    let rig = build_sink_rig();
    let (input_console, output_console) = if line_buffer {
        let (line_id, line_console) = attach_console(&rig);
        let (_output_id, output_console) = attach_console(&rig);
        detach_console(&rig, &rig.client_id);
        support::wait_until(
            "raw owner 已關閉，line-buffer console 保持連線",
            || rig.console.closed(),
        );
        let _ = line_id;
        (line_console, output_console)
    } else {
        let (_output_id, output_console) = attach_console(&rig);
        (rig.console.clone(), output_console)
    };

    rig.rx
        .set_password_prompt_matcher(None, Some("BC16_TEST_UNLOCK".into()));
    let rx_prompt_start = rig.rx.snapshot_len();
    rig.device.push_rx(b"Password: ");
    rig.release
        .send(())
        .expect("釋放 reader 的初始 observer barrier");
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
    run_secondary_six_exit_probe(&rig, 0);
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
    run_six_exit_case(false, 0);
}

#[test]
fn r2f4_bc16_six_exit_unknown_nonempty_after_deadline_is_masked() {
    run_six_exit_case(true, 0);
}

#[test]
fn r2f4_bc16_six_exit_continuous_data_has_no_forced_cap() {
    run_six_exit_case(false, 70 * 1024);
}

#[test]
fn r2f4_bc16_six_exit_raw_prompt_candidate_stays_internal() {
    run_six_exit_prompt_candidate_case(false);
}

#[test]
fn r2f4_bc16_six_exit_line_buffer_prompt_candidate_stays_internal() {
    run_six_exit_prompt_candidate_case(true);
}

fn run_disconnect_backlog_case(line_buffer: bool) {
    let rig = build_sink_rig();
    // 同一 ServiceRig 先以尚未到期的控制樣本驗證六出口，避免控制樣本先觸發 C20 目標缺陷。
    run_initial_six_exit_control(&rig, 0);
    let wal_before = wal_rx_payload(&rig).len();
    let mirror_before = rig
        .service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("mirror baseline")
        .len();
    let events_before = event_match_texts(&rig).len();
    let log_before = std::fs::read(&rig.log_path)
        .expect("agent log baseline")
        .len();
    let factory = rig.service.console.as_ref().expect("fake PTY factory");
    let created_before = factory.created().len();
    let observer_attach = rig
        .service
        .call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(
        observer_attach.get("ok"),
        Some(&PyValue::Bool(true)),
        "第二個 console 保留輸出觀察：{observer_attach:?}"
    );
    let observer_id = observer_attach
        .get("client_id")
        .and_then(PyValue::as_str)
        .expect("第二個 console client id")
        .to_string();
    support::wait_until("第二個觀察 console 已建立", || {
        factory.created().len() > created_before
    });
    let second_console = factory.created()[created_before].1.clone();
    support::wait_until("第二個 console 已登記", || {
        matches!(
            rig.service
                .call("session.console_list", r#"{"selector":"COM0"}"#)
                .get("consoles"),
            Some(PyValue::List(rows))
                if rows.iter().any(|row| row.get("client_id").and_then(PyValue::as_str) == Some(observer_id.as_str()))
        )
    });
    let (input_console, input_id, output_console) = if line_buffer {
        let created_before = factory.created().len();
        let output_attach = rig
            .service
            .call("session.console_attach", r#"{"selector":"COM0"}"#);
        assert_eq!(
            output_attach.get("ok"),
            Some(&PyValue::Bool(true)),
            "{output_attach:?}"
        );
        let output_id = output_attach
            .get("client_id")
            .and_then(PyValue::as_str)
            .expect("line-buffer 輸出 console id")
            .to_string();
        support::wait_until("第三個 console 已建立", || {
            factory.created().len() > created_before
        });
        let output_console = factory.created()[created_before].1.clone();
        support::wait_until("第三個輸出 console 已登記", || {
            matches!(
                rig.service
                    .call("session.console_list", r#"{"selector":"COM0"}"#)
                    .get("consoles"),
                Some(PyValue::List(rows))
                    if rows.iter().any(|row| row.get("client_id").and_then(PyValue::as_str) == Some(output_id.as_str()))
            )
        });

        let detached = rig.service.call(
            "session.console_detach",
            &format!(r#"{{"selector":"COM0","client_id":"{}"}}"#, rig.client_id),
        );
        assert_eq!(
            detached.get("ok"),
            Some(&PyValue::Bool(true)),
            "{detached:?}"
        );
        support::wait_until("raw owner 已關閉，line-buffer 保持連線", || {
            rig.console.closed()
        });
        (second_console, observer_id, output_console)
    } else {
        (rig.console.clone(), rig.client_id.clone(), second_console)
    };

    rig.device.script_write(vec![FakeWriteStep::BlockForever]);

    let now = rig.service.clock.mono_ns();
    let deadline = now.saturating_add(5_000_000_000);
    rig.rx
        .r2f4_set_human_window_for_test(now, Some(deadline), false, 1);
    let tx_start = rig.device.tx_len();
    input_console.push_input(b"first\r");
    support::wait_until("第一個 human TX 已進入 fake writer barrier", || {
        rig.device.tx_len() > tx_start
    });
    rig.device.wait_blocked();

    input_console.push_input(b"second\r");
    support::wait_until("第二筆輸入已離開 console input buffer", || {
        input_console.input_pending() == 0
    });
    assert!(rig
        .service
        .mgr
        .wait_data_lane_barrier_for_test("COM0", Duration::from_secs(5)));
    let detached = rig.service.call(
        "session.console_detach",
        &format!(r#"{{"selector":"COM0","client_id":"{}"}}"#, input_id),
    );
    assert_eq!(
        detached.get("ok"),
        Some(&PyValue::Bool(true)),
        "{detached:?}"
    );
    support::wait_until("斷線 console 已關閉", || input_console.closed());
    let expected_tx = if line_buffer {
        b"first\n".as_slice()
    } else {
        b"first\r".as_slice()
    };
    assert_eq!(
        rig.device.tx_since(tx_start),
        expected_tx,
        "在途輸入仍等待 writer 完成，第二筆仍在已收 backlog"
    );

    rig.device
        .push_rx(format!("{SECRET}\r\n{FOLLOWING_PLAIN}\r\nroot@t:/# ").as_bytes());
    rig.service.clock.advance(Duration::from_secs(6));
    rig.rx
        .r2f4_set_human_window_for_test(rig.service.clock.mono_ns(), Some(deadline), false, 1);
    rig.release.send(()).expect("釋放 reader observer barrier");
    rig.device.release_block();
    let expected_tx = if line_buffer {
        b"first\nsecond\n".as_slice()
    } else {
        b"first\rsecond\r".as_slice()
    };
    support::wait_until("兩筆斷線前已收輸入都送入 UART", || {
        rig.device.tx_since(tx_start) == expected_tx
    });
    assert!(rig
        .service
        .mgr
        .wait_for_rx_dispatch_for_test("COM0", Duration::from_secs(5)));
    if !line_buffer {
        support::wait_until("C20 raw agent log 收到本次 RX 的明文邊界", || {
            std::fs::read_to_string(&rig.log_path)
                .ok()
                .and_then(|text| text.get(log_before..).map(str::to_string))
                .is_some_and(|text| text.contains(FOLLOWING_PLAIN) && text.contains("root@t:/# "))
        });
    }

    let decoded_rx = wal_rx_payload(&rig);
    let c20_rx = String::from_utf8_lossy(&decoded_rx[wal_before..]).into_owned();
    let mirror = String::from_utf8(
        rig.service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .expect("mirror 內容"),
    )
    .expect("mirror UTF-8");
    let c20_mirror = mirror
        .get(mirror_before..)
        .expect("mirror baseline is a UTF-8 boundary")
        .to_string();
    support::wait_until("C20 EventEngine 記錄本次 RX 的下一段明文", || {
        let matches = event_match_texts(&rig);
        let c20_matches = matches.get(events_before..).unwrap_or_default();
        c20_matches.iter().any(|text| text == FOLLOWING_PLAIN)
    });
    let matches = event_match_texts(&rig);
    let c20_matches = matches.get(events_before..).unwrap_or_default();
    assert!(
        c20_matches
            .iter()
            .any(|text| text == &"*".repeat(SECRET.len())),
        "C20 EventEngine 必須記錄精確遮罩命中，實際為 {c20_matches:?}"
    );
    let event_text = c20_matches.join("\n");
    let console_text = String::from_utf8_lossy(&output_console.written()).into_owned();
    let agent_log_bytes = std::fs::read(&rig.log_path).expect("agent log");
    let agent_log = String::from_utf8_lossy(&agent_log_bytes[log_before..]).into_owned();
    let secret_mask = "*".repeat(SECRET.len());
    let raw_sample = format!("{secret_mask}\r\n{FOLLOWING_PLAIN}\r\nroot@t:/# ");
    let sinks = [
        ("WAL decoded payload", c20_rx, raw_sample.as_str()),
        ("mirror", c20_mirror, raw_sample.as_str()),
        (
            "event match_recorded",
            event_text.clone(),
            secret_mask.as_str(),
        ),
        (
            "attached observer console",
            console_text,
            raw_sample.as_str(),
        ),
    ];
    for (name, sample, expected_fragment) in &sinks {
        assert!(
            sample.contains(expected_fragment),
            "{name} 未包含 C20 精確輸出片段 {expected_fragment:?}"
        );
        assert!(
            audit_sink(
                &format!("{sample}{SECRET}{FOLLOWING_PLAIN}"),
                SECRET,
                &"*".repeat(SECRET.len()),
                FOLLOWING_PLAIN,
            )
            .is_err(),
            "{name} oracle 必須拒絕合成的明文外洩樣本"
        );
        audit_sink(sample, SECRET, &"*".repeat(SECRET.len()), FOLLOWING_PLAIN)
            .unwrap_or_else(|reason| panic!("{name}：{reason}"));
    }
    if line_buffer {
        assert!(
            !agent_log.contains(SECRET),
            "line-buffer foreground agent capture 不含 human RX 明文"
        );
    } else {
        let normalized_sample = format!("{secret_mask}\n{FOLLOWING_PLAIN}\nroot@t:/# ");
        assert!(
            agent_log.contains(&normalized_sample),
            "raw agent log 的 clean_text 輸出片段：{agent_log:?}"
        );
        assert!(
            audit_sink(
                &format!("{agent_log}{SECRET}{FOLLOWING_PLAIN}"),
                SECRET,
                &"*".repeat(SECRET.len()),
                FOLLOWING_PLAIN,
            )
            .is_err(),
            "raw agent log oracle 必須拒絕合成的明文外洩樣本"
        );
        audit_sink(&agent_log, SECRET, &secret_mask, FOLLOWING_PLAIN)
            .unwrap_or_else(|reason| panic!("agent log：{reason}"));
    }
    assert!(
        event_text.lines().any(|line| line == secret_mask)
            && event_text.lines().any(|line| line == FOLLOWING_PLAIN),
        "EventEngine matched_text 必須各自等於精確遮罩與下一段明文"
    );
    assert_eq!(sinks.len(), 4, "四個直接接收 human RX 的出口精確通過");
    assert_eq!(
        rig.device.tx_since(tx_start),
        expected_tx,
        "console detach 不得丟棄已收 backlog"
    );
}

#[test]
fn r2f4_bc16_raw_disconnect_backlog_survives_window_expiry() {
    run_disconnect_backlog_case(false);
}

#[test]
fn r2f4_bc16_line_buffer_disconnect_backlog_survives_window_expiry() {
    run_disconnect_backlog_case(true);
}
