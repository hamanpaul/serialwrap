//! BC-16 r2f4：ServiceRig 六個外部出口接線與遮罩 oracle。
//!
//! 每個樣本的作法：
//! 1. 窗口一律由正式入口建立（Password prompt＋human console 輸入的密碼行），不覆寫窗口狀態。
//! 2. 順序由 barrier 固定：reader 先在「門檻前的一次有效讀空」之後停住，停住期間不會再取得任何讀空結果；
//!    資料在這段期間排入 fake UART，假時鐘越過門檻後才放行 reader。
//! 3. 樣本結束、窗口關閉後送出一行收尾標記；六個出口都拿「起點到收尾標記」的完整增量做精確序列比較，
//!    重複、缺漏、順序對調都會讓比較失敗（見檔尾的 oracle 自檢）。
#![cfg(feature = "test-fakes")]

mod support;

use std::fmt::Debug;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, Receiver, Sender};
use support::{install_shell_replies, RigPathStyle, RigSpec, ServiceRig, BY_ID_A, REAL_A};
use sw_core::event_engine::{BridgeQueries, EngineDeps, EventEngine};
use sw_core::uart_bridge::{RxObserver, RxShared};
use sw_pal::fakes::serial::{FakeSerialBackend, FakeWriteStep};
use sw_pal::fakes::settle::stall_recv;
use sw_pal::fakes::{FakeClock, FakeEnv, FakeHandlerSpawner};
use sw_pal::traits::{Clock, HandlerSpawner, SerialBackend, SysEnv};
use sw_proto::pycompat::a2b_base64_lenient;
use sw_proto::pyjson::PyValue;

const SECRET: &str = "r2f4-password";
const FOLLOWING_PLAIN: &str = "NEXT-PLAIN";
const PROMPT: &str = "root@t:/# ";
const PASSWORD_PROMPT: &str = "Password: ";
/// 收尾標記：窗口關閉後才送出的一行明文，用來界定每個出口本樣本的結尾。
const END_MARK: &str = "R2F4-END";
const END_RX: &[u8] = b"\r\nR2F4-END\r\n";
/// 收尾標記後補回 shell prompt，供後面還要提交命令的樣本使用。
const END_RX_WITH_PROMPT: &[u8] = b"\r\nR2F4-END\r\nroot@t:/# ";
/// reader 單次讀取的緩衝區大小；連續資料樣本據此推算 chunk 數。
const READ_CHUNK: usize = 8192;
/// EventEngine 的單行上限；超過時每 16 KiB 切一段。
const EVENT_LINE_MAX: usize = 16 * 1024;
/// BC-16 的讀空結算門檻。
const WINDOW_THRESHOLD_NS: u64 = 5_000_000_000;
/// 沒有任何窗口保護時的狀態：`(input_open, writes_in_flight, rx_newlines_pending, prompt_seen)`。
const WINDOW_CLOSED: (bool, usize, u32, bool) = (false, 0, 0, false);
/// 密碼行已確認寫出、等待結束邊界。
const WINDOW_AWAIT_BOUNDARY: (bool, usize, u32, bool) = (false, 0, 1, false);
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
    clock: Arc<FakeClock>,
    _dir: tempfile::TempDir,
}

impl Drop for EventRig {
    fn drop(&mut self) {
        let _ = self.engine.stop(Instant::now() + Duration::from_secs(2));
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

/// rig 啟動時的 reader barrier：reader 發布 `R2F4-HOLD` 這段 RX 時停在 observer。
struct ReadBarrier {
    entered: Sender<()>,
    release: Receiver<()>,
    armed: AtomicBool,
}

impl RxObserver for ReadBarrier {
    fn on_rx(&self, _com: &str, data: &[u8], _wal_seq: u64) {
        let trigger = b"R2F4-HOLD";
        if data.windows(trigger.len()).any(|window| window == trigger)
            && self.armed.swap(false, Ordering::SeqCst)
        {
            let _ = self.entered.send(());
            stall_recv("reader 停在前置 chunk 的 barrier", &self.release)
                .expect("測試透過 barrier 釋放已讀取的前置 chunk");
        }
    }
}

/// reader 已遮罩 echo 並發布外部 prompt（`\r\n` 後十個星號）時停住。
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
            stall_recv("reader 停在 prompt chunk 的 barrier", &self.release)
                .expect("測試透過 barrier 釋放已遮罩的 prompt chunk");
        }
    }
}

/// 連續資料樣本用：開啟後 reader 每發布一段 RX（已遮罩、已寫 WAL）就停住，等測試推進時鐘後再放行。
struct StepBarrier {
    stepping: AtomicBool,
    entered: Sender<usize>,
    release: Receiver<()>,
}

impl RxObserver for StepBarrier {
    fn on_rx(&self, _com: &str, data: &[u8], _wal_seq: u64) {
        if self.stepping.load(Ordering::SeqCst) {
            let _ = self.entered.send(data.len());
            stall_recv("reader 停在逐段放行的 barrier", &self.release)
                .expect("測試逐段釋放連續資料的 reader barrier");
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
    read_entered: Receiver<()>,
    release: Sender<()>,
    prompt_barrier: Arc<PromptBarrier>,
    prompt_entered: Receiver<()>,
    prompt_release: Sender<()>,
    step_barrier: Arc<StepBarrier>,
    step_entered: Receiver<usize>,
    step_release: Sender<()>,
    _log_dir: tempfile::TempDir,
}

impl Drop for SinkRig {
    fn drop(&mut self) {
        // 測試中途失敗時放行所有 barrier，避免 reader thread 卡到 barrier 自己的安全網逾時。
        self.step_barrier.stepping.store(false, Ordering::SeqCst);
        self.rx.r2f4_set_idle_read_hook_for_test(None);
        let _ = self.release.try_send(());
        let _ = self.prompt_release.try_send(());
        let _ = self.step_release.try_send(());
    }
}

fn build_sink_rig() -> SinkRig {
    build_sink_rig_with_clock(FakeClock::at(0, 0))
}

fn build_sink_rig_with_clock(service_clock: Arc<FakeClock>) -> SinkRig {
    let event = event_rig();
    // matcher 以事件引擎自己的假時鐘登記；服務端判定靜止時一併計入。
    service_clock.link_settle(&event.clock);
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
    });
    let (prompt_entered_tx, prompt_entered) = bounded(1);
    let (prompt_release, prompt_release_rx) = bounded(1);
    let prompt_barrier = Arc::new(PromptBarrier {
        entered: prompt_entered_tx,
        release: prompt_release_rx,
        armed: AtomicBool::new(false),
    });
    let (step_entered_tx, step_entered) = bounded(1);
    let (step_release, step_release_rx) = bounded(1);
    let step_barrier = Arc::new(StepBarrier {
        stepping: AtomicBool::new(false),
        entered: step_entered_tx,
        release: step_release_rx,
    });
    // EventEngine 排在最前：barrier 停住 reader 時，這段 RX 已交給 EventEngine。
    let observers: Vec<Arc<dyn RxObserver>> = vec![
        event.engine.clone(),
        read_barrier.clone(),
        prompt_barrier.clone(),
        step_barrier.clone(),
    ];
    let service = ServiceRig::build_with_env_serial_console_observers_clock_and_paths(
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
        RigPathStyle::Native,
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
        read_entered: entered,
        release,
        prompt_barrier,
        prompt_entered,
        prompt_release,
        step_barrier,
        step_entered,
        step_release,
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

// ---------------------------------------------------------------------------
// 六個出口的讀取
// ---------------------------------------------------------------------------

fn wal_rows(rig: &SinkRig) -> Vec<PyValue> {
    let wal = rig
        .service
        .wfs
        .contents(&rig.service.wal.wal_path())
        .expect("WAL 內容");
    wal.split(|byte| *byte == b'\n')
        .filter_map(|line| std::str::from_utf8(line).ok())
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .collect()
}

/// 出口 1：WAL 中所有 RX 列解碼後依序串接的 payload。
fn wal_rx_payload(rig: &SinkRig) -> Vec<u8> {
    wal_rows(rig)
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .filter_map(|row| {
            row.get("payload_b64")
                .and_then(PyValue::as_str)
                .and_then(|payload| a2b_base64_lenient(payload.as_bytes()).ok())
        })
        .flatten()
        .collect()
}

/// WAL 中 human secret 的 META 列所記的 secret 長度總和；writer 完成整個密碼行寫出與回報後才會到齊。
fn secret_meta_len_total(rig: &SinkRig) -> i64 {
    wal_rows(rig)
        .iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("META")
                && row
                    .get("meta")
                    .and_then(|meta| meta.get("event"))
                    .and_then(PyValue::as_str)
                    == Some("secret_tx")
        })
        .filter_map(|row| {
            row.get("meta")
                .and_then(|meta| meta.get("secret_len"))
                .and_then(PyValue::as_i64)
        })
        .sum()
}

/// WAL 中 human 來源 TX 列的 payload 總長度。secret 本身只記 META，不會出現在 TX payload。
fn human_tx_payload_len(rig: &SinkRig) -> usize {
    wal_rows(rig)
        .iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("TX")
                && row
                    .get("source")
                    .and_then(PyValue::as_str)
                    .is_some_and(|source| source.starts_with("human:"))
        })
        .filter_map(|row| {
            row.get("payload_b64")
                .and_then(PyValue::as_str)
                .and_then(|payload| a2b_base64_lenient(payload.as_bytes()).ok())
        })
        .map(|payload| payload.len())
        .sum()
}

/// 出口 2：WAL mirror（依 WAL 順序串接的 RX 與 TX payload）。
fn mirror_bytes(rig: &SinkRig) -> Vec<u8> {
    rig.service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("mirror 內容")
}

/// 等 mirror 從樣本起點起的增量剛好是 `expected`。
///
/// TX 的 WAL 列在 writer 回報之後才寫入，fake DUT 的回覆卻在 TX 寫出當下就排入 RX。要讓 mirror 的 TX／RX
/// 順序確定，必須在 reader 停住（或沒有新 RX）的期間等到 TX 列寫入，再讓後面的 RX 發布。
fn wait_mirror_delta(rig: &SinkRig, marks: &SinkMarks, expected: &[u8], what: &str) {
    support::wait_until(what, || {
        mirror_bytes(rig).get(marks.mirror..) == Some(expected)
    });
}

/// 出口 3：EventEngine 已記錄的 `match_recorded.matched_text`，依記錄順序。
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

/// agent log 以 Python 文字模式寫入（Windows 的換行為 `\r\n`，見 `sw_pal::fs_ops::text_mode_bytes`）；
/// 預期內容一律以 `\n` 撰寫，比對前轉成本平台的文字模式位元組（POSIX 原樣不變）。
/// 只用於 agent log 預期值：WAL、mirror、console 為原始 RX bytes，capture／result_tail 為記憶體內
/// clean_text 結果，皆不經文字模式。
fn agent_log_text(expected: &str) -> Vec<u8> {
    sw_pal::fs_ops::text_mode_bytes(expected)
}

/// 出口 5：agent log 檔案全文。
fn agent_log_bytes(rig: &SinkRig) -> Vec<u8> {
    std::fs::read(&rig.log_path).expect("agent log")
}

/// 出口 6：`command.result_tail` 的 capture 狀態與全部 chunk 串接。
fn result_tail(rig: &SinkRig, cmd_id: &str) -> (String, String) {
    let tail = rig.service.call(
        "command.result_tail",
        &format!(r#"{{"cmd_id":"{cmd_id}","from_chunk":0,"limit":200}}"#),
    );
    let status = tail
        .get("status")
        .and_then(PyValue::as_str)
        .unwrap_or_else(|| panic!("result_tail status：{tail:?}"))
        .to_string();
    let text = match tail.get("chunks") {
        Some(PyValue::List(chunks)) => chunks
            .iter()
            .filter_map(PyValue::as_str)
            .collect::<String>(),
        other => panic!("result_tail chunks：{other:?}"),
    };
    (status, text)
}

fn result_tail_text(rig: &SinkRig, cmd_id: &str) -> String {
    result_tail(rig, cmd_id).1
}

/// 背景命令的 capture 在命令終態後的 quiet window（預設 2 秒）內仍收尾端 RX（BC-15 既有語意）。
/// 樣本比較完成、窗口已關閉後推進假時鐘讓 capture 結案，之後的樣本就不會再寫入這個 capture。
fn finalize_background_capture(rig: &SinkRig, cmd_id: &str) {
    assert_eq!(
        rig.rx.r2f4_human_state_for_test(),
        WINDOW_CLOSED,
        "只在沒有窗口時推進時鐘結案 capture，不影響任何門檻判定"
    );
    rig.service.clock.advance(Duration::from_secs(3));
    support::wait_until("背景命令 capture 已結案", || {
        result_tail(rig, cmd_id).0 == "done"
    });
}

/// session 目前是否有前景命令。agent log 在 reader 發布 RX 時同步寫入，但前景命令執行期間的 RX 不寫入；
/// actor 每處理完一個事件就同步這個旗標，再更新對外的 session 狀態，所以這裡看到的值不會比 agent log 用的旗標新。
fn foreground_busy(rig: &SinkRig) -> bool {
    match rig
        .service
        .session("COM0")
        .expect("COM0 session")
        .get("foreground_busy")
    {
        Some(PyValue::Bool(busy)) => *busy,
        other => panic!("session.foreground_busy：{other:?}"),
    }
}

/// 等前景狀態到達 `expected`：之後送出的 RX 是否寫入 agent log 才是確定的。
fn wait_foreground(rig: &SinkRig, expected: bool, what: &str) {
    support::wait_until(what, || foreground_busy(rig) == expected);
}

fn set_event_probes(rig: &ServiceRig) {
    for (name, value) in [
        ("baseline", "R2F4-BASELINE-READY".to_string()),
        ("secret-plain", SECRET.to_string()),
        ("secret-masked", "*".repeat(SECRET.len())),
        ("following-plain", FOLLOWING_PLAIN.to_string()),
        ("end-mark", END_MARK.to_string()),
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

#[derive(Clone)]
struct ConsoleRoute {
    input_id: String,
    input_console: sw_pal::fakes::console::FakeConsoleRef,
    output_console: sw_pal::fakes::console::FakeConsoleRef,
    line_buffer: bool,
}

/// 各出口在樣本起點的位置。
#[derive(Clone, Copy, Debug)]
struct SinkMarks {
    wal_rx: usize,
    mirror: usize,
    events: usize,
    console: usize,
    agent_log: usize,
}

/// 各出口從樣本起點到收尾標記的完整增量。
struct SinkDelta {
    wal_rx: Vec<u8>,
    mirror: Vec<u8>,
    events: Vec<String>,
    console: Vec<u8>,
    agent_log: Vec<u8>,
}

fn sink_marks(rig: &SinkRig, route: &ConsoleRoute) -> SinkMarks {
    SinkMarks {
        wal_rx: wal_rx_payload(rig).len(),
        mirror: mirror_bytes(rig).len(),
        events: event_match_texts(rig).len(),
        console: route.output_console.written().len(),
        agent_log: agent_log_bytes(rig).len(),
    }
}

/// agent log 在收尾時的同步方式。
#[derive(Clone, Copy)]
enum AgentLogEnd {
    /// 收尾標記會寫進 agent log：等到增量以這段 bytes 結尾。
    EndsWith(&'static [u8]),
    /// 收尾標記不進 agent log（前景擷取期間）：只以 actor data lane 屏障確認已處理完。
    DataLaneOnly,
}

/// 收尾屏障。窗口已關閉後送出一行明文標記：
/// - reader 側出口（WAL、mirror、EventEngine、console hub）各自看到標記，代表此前的發布都已完成；
/// - actor 側出口（agent log、capture）以 data lane 屏障確認。
///
/// 之後讀取的增量就是本樣本在各出口的完整內容，供呼叫端做精確序列比較。
fn close_sample(
    rig: &SinkRig,
    route: &ConsoleRoute,
    marks: &SinkMarks,
    end_rx: &'static [u8],
    agent_log_end: AgentLogEnd,
) -> SinkDelta {
    assert_eq!(
        rig.rx.r2f4_human_state_for_test(),
        WINDOW_CLOSED,
        "收尾標記只能在窗口已關閉後送出，否則標記本身會被遮罩或提早結束窗口"
    );
    rig.device.push_rx(end_rx);
    support::wait_until("收尾標記已寫入 WAL", || {
        wal_rx_payload(rig)
            .get(marks.wal_rx..)
            .is_some_and(|delta| delta.ends_with(end_rx))
    });
    support::wait_until("收尾標記已寫入 mirror", || {
        mirror_bytes(rig)
            .get(marks.mirror..)
            .is_some_and(|delta| delta.ends_with(end_rx))
    });
    support::wait_until("收尾標記已送到 human console", || {
        route
            .output_console
            .written()
            .get(marks.console..)
            .is_some_and(|delta| delta.ends_with(end_rx))
    });
    support::wait_until("EventEngine 已記錄收尾標記", || {
        event_match_texts(rig)
            .get(marks.events..)
            .is_some_and(|delta| delta.last().map(String::as_str) == Some(END_MARK))
    });
    assert!(
        rig.service
            .mgr
            .wait_for_rx_dispatch_for_test("COM0", Duration::from_secs(5)),
        "actor 已處理到收尾標記的 RX watermark"
    );
    assert!(
        rig.service
            .mgr
            .wait_data_lane_barrier_for_test("COM0", Duration::from_secs(5)),
        "actor data lane 已處理完收尾標記之前的資料"
    );
    if let AgentLogEnd::EndsWith(tail) = agent_log_end {
        // 標記以 `\n` 撰寫；agent log 是文字模式檔案，Windows 上為 `\r\n`。
        let tail = agent_log_text(std::str::from_utf8(tail).expect("agent log 收尾標記為 UTF-8"));
        support::wait_until("收尾標記已寫入 agent log", || {
            agent_log_bytes(rig)
                .get(marks.agent_log..)
                .is_some_and(|delta| delta.ends_with(&tail))
        });
    }
    SinkDelta {
        wal_rx: wal_rx_payload(rig)[marks.wal_rx..].to_vec(),
        mirror: mirror_bytes(rig)[marks.mirror..].to_vec(),
        events: event_match_texts(rig)[marks.events..].to_vec(),
        console: route.output_console.written()[marks.console..].to_vec(),
        agent_log: agent_log_bytes(rig)[marks.agent_log..].to_vec(),
    }
}

// ---------------------------------------------------------------------------
// oracle：有邊界的精確序列比較、明文稽核與逐出口自檢
// ---------------------------------------------------------------------------

/// 有邊界的精確序列比較：筆數與每個位置都要相同。重複、缺漏、順序對調都會回 `Err`。
fn exact_seq<T: PartialEq + Debug>(sink: &str, actual: &[T], expected: &[T]) -> Result<(), String> {
    if actual == expected {
        return Ok(());
    }
    let first = actual
        .iter()
        .zip(expected)
        .position(|(left, right)| left != right)
        .unwrap_or_else(|| actual.len().min(expected.len()));
    let window = |items: &[T]| {
        let start = first.saturating_sub(8);
        let end = items.len().min(first + 24);
        format!("{:?}", items.get(start..end).unwrap_or(&[]))
    };
    Err(format!(
        "{sink}：精確序列不符；actual {} 筆、expected {} 筆、第一個差異在第 {first} 筆；actual 附近={}；expected 附近={}",
        actual.len(),
        expected.len(),
        window(actual),
        window(expected),
    ))
}

fn assert_exact<T: PartialEq + Debug>(sink: &str, actual: &[T], expected: &[T]) {
    if let Err(reason) = exact_seq(sink, actual, expected) {
        panic!("{reason}");
    }
}

/// 明文稽核：樣本不得出現 secret 明文，且必須同時有遮罩正例與下一段明文正例。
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

/// 逐出口自檢：拿這個出口實際收到的內容各做一次「重複、缺漏、順序對調」，確認精確比較都會失敗。
fn oracle_rejects_reordered_actual<T: Clone + PartialEq + Debug>(
    sink: &str,
    actual: &[T],
    expected: &[T],
) {
    assert!(
        exact_seq(sink, actual, expected).is_ok(),
        "{sink} 自檢前提：實際內容與預期相同"
    );
    let last = actual
        .last()
        .unwrap_or_else(|| panic!("{sink} 自檢需要非空樣本"));
    let mut duplicated = actual.to_vec();
    duplicated.push(last.clone());
    assert!(
        exact_seq(sink, &duplicated, expected).is_err(),
        "{sink} oracle 必須拒絕尾端重複一筆"
    );
    assert!(
        exact_seq(sink, &actual[1..], expected).is_err(),
        "{sink} oracle 必須拒絕缺少第一筆"
    );
    let swap_at = actual
        .windows(2)
        .position(|pair| pair[0] != pair[1])
        .unwrap_or_else(|| panic!("{sink} 自檢需要至少一組相鄰且不同的項目"));
    let mut swapped = actual.to_vec();
    swapped.swap(swap_at, swap_at + 1);
    assert!(
        exact_seq(sink, &swapped, expected).is_err(),
        "{sink} oracle 必須拒絕相鄰兩筆對調"
    );
}

/// 逐出口自檢：把 secret 明文放進這個出口實際收到的內容，稽核必須失敗；原內容必須通過。
fn oracle_rejects_plaintext_in_actual(sink: &str, actual: &str, masked: &str) {
    audit_sink(actual, SECRET, masked, FOLLOWING_PLAIN)
        .unwrap_or_else(|reason| panic!("{sink}：{reason}；sample 前 256 字={:?}", head(actual)));
    assert!(
        audit_sink(
            &format!("{actual}{SECRET}"),
            SECRET,
            masked,
            FOLLOWING_PLAIN
        )
        .is_err(),
        "{sink} oracle 必須拒絕插入的 secret 明文"
    );
}

fn head(text: &str) -> String {
    text.chars().take(256).collect()
}

/// 對位元組型出口做精確比較＋兩種自檢。
fn check_byte_sink(sink: &str, actual: &[u8], expected: &[u8], masked: &str) {
    assert_exact(sink, actual, expected);
    oracle_rejects_reordered_actual(sink, actual, expected);
    oracle_rejects_plaintext_in_actual(sink, &String::from_utf8_lossy(actual), masked);
}

/// 對 EventEngine 出口做精確比較＋兩種自檢。
fn check_event_sink(sink: &str, actual: &[String], expected: &[String], masked: &str) {
    assert_exact(sink, actual, expected);
    oracle_rejects_reordered_actual(sink, actual, expected);
    oracle_rejects_plaintext_in_actual(sink, &actual.join("\n"), masked);
}

/// 本樣本不承載遮罩資料的位元組型出口：精確比較＋重排自檢，且插入 secret 明文必須被拒絕。
fn check_unmasked_byte_sink(sink: &str, actual: &[u8], expected: &[u8]) {
    assert_exact(sink, actual, expected);
    oracle_rejects_reordered_actual(sink, actual, expected);
    assert!(
        !String::from_utf8_lossy(actual).contains(SECRET),
        "{sink} 不得出現 secret 明文"
    );
    let leaked = [actual, SECRET.as_bytes()].concat();
    assert!(
        exact_seq(sink, &leaked, expected).is_err(),
        "{sink} oracle 必須拒絕插入的 secret 明文"
    );
}

/// 預期為空的出口：精確為空，且任何多出的 byte 都會被拒絕。
fn check_empty_byte_sink(sink: &str, actual: &[u8]) {
    assert_exact(sink, actual, b"");
    assert!(
        exact_seq(sink, SECRET.as_bytes(), b"").is_err(),
        "{sink} oracle 必須拒絕任何多出的內容"
    );
}

// ---------------------------------------------------------------------------
// 流程輔助：正式入口建立窗口、reader barrier、連續資料逐段放行
// ---------------------------------------------------------------------------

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
    assert!(
        rig.read_entered.try_recv().is_err(),
        "啟動 barrier 只觸發一次"
    );
}

fn send_password_prompt(rig: &SinkRig, route: &ConsoleRoute) {
    rig.rx
        .set_password_prompt_matcher(None, Some("Password:".into()));
    let rx_start = rig.rx.snapshot_len();
    let console_start = route.output_console.written().len();
    rig.device.push_rx(b"\r\nPassword: ");
    support::wait_until(
        "正式 reader 收到 password prompt 並啟用 matcher",
        || {
            rig.rx.text_from(rx_start).ends_with("\r\nPassword: ")
                && rig.rx.is_password_prompt_active()
                && route
                    .output_console
                    .written()
                    .get(console_start..)
                    .is_some_and(|delta| delta.ends_with(b"\r\nPassword: "))
        },
    );
}

/// 一個由正式密碼行建立的窗口。門檻 D＝writer 確認行尾當下的假時鐘＋5 秒，落在
/// `[before_ns + 5s, after_ns + 5s]`：ServiceRig 的假時鐘可能被其他等待者推進，所以用前後兩次讀數夾住 D。
struct WindowSpan {
    before_ns: u64,
    after_ns: u64,
}

impl WindowSpan {
    /// 現在一定還沒到門檻。
    fn assert_before_threshold(&self, rig: &SinkRig, what: &str) {
        let now = rig.service.clock.mono_ns();
        assert!(
            now < self.before_ns + WINDOW_THRESHOLD_NS,
            "{what}：假時鐘 {now} 應早於門檻下界 {}",
            self.before_ns + WINDOW_THRESHOLD_NS
        );
    }

    /// 現在一定已過門檻。
    fn assert_after_threshold(&self, rig: &SinkRig, what: &str) {
        let now = rig.service.clock.mono_ns();
        assert!(
            now >= self.after_ns + WINDOW_THRESHOLD_NS,
            "{what}：假時鐘 {now} 應不早於門檻上界 {}",
            self.after_ns + WINDOW_THRESHOLD_NS
        );
    }
}

/// 以正式 Password prompt 與 human console 的密碼行建立窗口，回傳夾住門檻的兩個時鐘讀數。
fn open_password_window(rig: &SinkRig, route: &ConsoleRoute) -> WindowSpan {
    send_password_prompt(rig, route);
    let before_ns = rig.service.clock.mono_ns();
    submit_human_password_line(rig, route);
    let after_ns = rig.service.clock.mono_ns();
    WindowSpan {
        before_ns,
        after_ns,
    }
}

fn submit_human_password_line(rig: &SinkRig, route: &ConsoleRoute) -> usize {
    let tx_start = rig.device.tx_len();
    let meta_before = secret_meta_len_total(rig);
    let human_tx_before = human_tx_payload_len(rig);
    let input = [SECRET.as_bytes(), b"\r"].concat();
    route.input_console.push_input(&input);
    let expected_tx: &[u8] = if route.line_buffer {
        b"r2f4-password\n"
    } else {
        b"r2f4-password\r"
    };
    // raw：整行（含行尾）只記 secret META；line-buffer：secret 記 META、行尾 `\n` 另記一筆 TX。
    let (expected_meta, expected_human_tx) = if route.line_buffer {
        (SECRET.len() as i64, 1)
    } else {
        (SECRET.len() as i64 + 1, 0)
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    while rig.device.tx_since(tx_start) != expected_tx && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        rig.device.tx_since(tx_start),
        expected_tx,
        "human password line 寫至 fake DUT；human={:?} input_pending={} consoles={:?} session={:?} rx 尾端={:?}",
        rig.rx.r2f4_human_state_for_test(),
        route.input_console.input_pending(),
        rig.service
            .call("session.console_list", r#"{"selector":"COM0"}"#)
            .get("consoles"),
        rig.service.session("COM0"),
        tail_text(&rig.rx.text_from(0)),
    );
    support::wait_until("password writer report 建立 AwaitBoundary 窗口", || {
        rig.rx.r2f4_human_state_for_test() == WINDOW_AWAIT_BOUNDARY
    });
    // secret META 與行尾 TX 在 writer 完成寫出、行尾後的 reader 排空與回報之後才寫入 WAL；等到它們，
    // 之後停住 reader 就不會卡到 writer 的排空請求，樣本起點也不會夾到這一行的紀錄。
    support::wait_until("human secret META 與行尾 TX 已寫入 WAL", || {
        secret_meta_len_total(rig) == meta_before + expected_meta
            && human_tx_payload_len(rig) == human_tx_before + expected_human_tx
    });
    assert_eq!(rig.device.tx_since(tx_start), expected_tx);
    assert_eq!(
        rig.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY,
        "密碼行確認寫出後，窗口等待結束邊界"
    );
    tx_start
}

/// reader 停在「一次有效讀空之後」的 barrier。
struct IdleBarrier {
    release: Sender<()>,
}

impl IdleBarrier {
    fn release(self) {
        self.release.send(()).expect("釋放停在讀空之後的 reader");
    }
}

/// 讓正式 reader 在下一次有效讀空（`TimedOut`／`Data(0)`）處理完之後停住。
///
/// reader 停住期間不會再呼叫 read，所以不會取得任何讀空結果；呼叫端在這段期間排入資料、推進假時鐘。
/// 回傳前確認窗口仍在等待邊界：這次讀空發生在門檻之前，沒有結算窗口。
fn hold_reader_after_idle(rig: &SinkRig, expected_state: (bool, usize, u32, bool)) -> IdleBarrier {
    let (entered_tx, entered) = bounded(1);
    let (release, release_rx) = bounded::<()>(1);
    let armed = AtomicBool::new(true);
    let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        if armed.swap(false, Ordering::SeqCst) {
            let _ = entered_tx.send(());
            // 測試決定性（二）T3：刻意扣住產品執行緒，宣告為 stall（放行之前不計入靜止）。
            stall_recv("bc16_window 測試鉤子停住", &release_rx)
                .expect("測試釋放停在讀空之後的 reader");
        }
    });
    rig.rx.r2f4_set_idle_read_hook_for_test(Some(hook));
    entered
        .recv_timeout(Duration::from_secs(5))
        .expect("正式 reader 在一次有效讀空之後停住");
    assert_eq!(
        rig.rx.r2f4_human_state_for_test(),
        expected_state,
        "reader 停住前的那次讀空發生在門檻之前，窗口狀態不變"
    );
    IdleBarrier { release }
}

/// 放行 reader。連續資料樣本逐段放行：每一段遮罩並寫入 WAL 後停住，推進 5 秒再放下一段。
/// 回傳逐段放行的段數。
fn release_reader(rig: &SinkRig, idle: IdleBarrier, queued_len: usize, step_chunks: bool) -> usize {
    assert_eq!(
        rig.device.rx_bytes_pending(),
        queued_len,
        "放行前整段資料仍排在 fake UART，reader 尚未讀取"
    );
    if !step_chunks {
        idle.release();
        return 0;
    }
    rig.step_barrier.stepping.store(true, Ordering::SeqCst);
    idle.release();
    let mut seen = 0usize;
    let mut chunks = 0usize;
    while seen < queued_len {
        let len = rig
            .step_entered
            .recv_timeout(Duration::from_secs(5))
            .expect("連續資料的下一段已遮罩並寫入 WAL");
        seen += len;
        chunks += 1;
        assert_eq!(
            rig.device.rx_bytes_pending(),
            queued_len - seen,
            "連續資料期間 fake UART 一直有資料可讀，reader 不會取得讀空結果"
        );
        rig.service.clock.advance(Duration::from_secs(5));
        if seen >= queued_len {
            rig.step_barrier.stepping.store(false, Ordering::SeqCst);
        }
        rig.step_release.send(()).expect("放行連續資料的下一段");
    }
    assert_eq!(seen, queued_len, "逐段放行的總長度等於排入的資料長度");
    assert_eq!(
        chunks,
        queued_len.div_ceil(READ_CHUNK),
        "reader 以 {READ_CHUNK} bytes 為單位連續讀完，中間沒有其他 RX"
    );
    chunks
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
    panic!(
        "{label}: status={status:?}, registry={:?}, tx={:?}, human_state={:?}, rx 尾端={:?}",
        rig.service.registry.get(cmd_id),
        String::from_utf8_lossy(&rig.device.tx_since(0)),
        rig.rx.r2f4_human_state_for_test(),
        tail_text(&rig.rx.text_from(0)),
    );
}

fn tail_text(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    chars[chars.len().saturating_sub(256)..].iter().collect()
}

fn wait_background_tx(rig: &SinkRig, cmd_id: &str, tx_start: usize, command: &[u8]) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while rig.device.tx_since(tx_start) != command && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        rig.device.tx_since(tx_start),
        command,
        "background command 已寫到 fake UART：cmd={:?}, human={:?}",
        rig.service.registry.get(cmd_id),
        rig.rx.r2f4_human_state_for_test(),
    );
}

/// 提交背景命令 `r2f4-bg`；fake DUT 收到命令後把 `reply` 整段排入 RX。
/// issue 364（BC-27）R13 調整：human 密碼行（raw owner 或無 owner 時的 line-buffer 送出皆為 HumanRaw）被 UART
/// 接受後開啟 human 行，依 R5 背景命令會留在佇列等 human 的 prompt 候選；本檔要驗的是 BC-16 遮罩窗口與六出口，
/// 而 fake UART 只在命令 TX 寫出後才回覆。故在提交命令前把在途 human 行歸零（等同 R3 的歸零事件；不動 BC-16
/// 窗口、BC-22 pending_human、RX 與 TX），其餘斷言不變。
fn bc27_zero_human_lines(rig: &SinkRig) {
    assert!(
        rig.rx.human_lines_open_for_test() > 0,
        "human 密碼行應已開啟 human 行（R1）"
    );
    rig.rx.zero_human_lines_for_test();
}

fn submit_background_reply(rig: &SinkRig, reply: &[u8]) -> String {
    bc27_zero_human_lines(rig);
    rig.device.on_tx_reply(b"r2f4-bg\n", reply);
    let submitted = rig.service.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"r2f4-bg","mode":"bg","timeout_s":120.0,"completion_regex":"(?m)^root@t:/# "}"#,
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

/// 樣本的時序。
#[derive(Clone, Copy)]
struct SampleSpec {
    /// secret 之後接續的無換行資料長度。
    continuous_len: usize,
    /// `None`：期限未到的控制樣本，不推進時鐘；`Some(秒)`：放行 reader 前推進的秒數（越過門檻）。
    advance_s: Option<u64>,
    /// `false`：資料在門檻前排入、越過門檻後才放行讀取；`true`：先越過門檻才排入（到達時間未知）。
    arrival_after_threshold: bool,
}

impl SampleSpec {
    fn masked(&self) -> String {
        "*".repeat(SECRET.len() + self.continuous_len)
    }

    /// 遮罩規則在 EventEngine 的命中筆數：`Password: ` 與整段遮罩同一行，超過單行上限時每 16 KiB 一段。
    fn masked_event_count(&self) -> usize {
        (PASSWORD_PROMPT.len() + SECRET.len() + self.continuous_len).div_ceil(EVENT_LINE_MAX)
    }
}

fn sample_rx(spec: &SampleSpec, with_prompt: bool) -> Vec<u8> {
    let mut rx = SECRET.as_bytes().to_vec();
    rx.extend(std::iter::repeat_n(b'Z', spec.continuous_len));
    rx.extend_from_slice(b"\r\n");
    rx.extend_from_slice(FOLLOWING_PLAIN.as_bytes());
    rx.extend_from_slice(b"\r\n");
    if with_prompt {
        rx.extend_from_slice(PROMPT.as_bytes());
    }
    rx
}

/// 把資料排入 fake UART 並依 `spec` 推進時鐘，全程 reader 停在 `idle` barrier。
fn queue_and_cross_threshold(
    rig: &SinkRig,
    span: &WindowSpan,
    spec: &SampleSpec,
    queued_len: usize,
    queue: impl FnOnce(),
) {
    if spec.arrival_after_threshold {
        let seconds = spec
            .advance_s
            .expect("先越過門檻再排入的樣本必須指定推進秒數");
        rig.service.clock.advance(Duration::from_secs(seconds));
        span.assert_after_threshold(rig, "資料排入前已越過門檻");
        queue();
    } else {
        queue();
        span.assert_before_threshold(rig, "資料排入時尚未到門檻");
    }
    support::wait_until("整段資料已排在 fake UART", || {
        rig.device.rx_bytes_pending() == queued_len
    });
    if !spec.arrival_after_threshold {
        match spec.advance_s {
            Some(seconds) => {
                span.assert_before_threshold(rig, "整段資料排入完成時尚未到門檻");
                rig.service.clock.advance(Duration::from_secs(seconds));
                span.assert_after_threshold(rig, "放行 reader 前已越過門檻");
            }
            None => span.assert_before_threshold(rig, "控制樣本放行 reader 時尚未到門檻"),
        }
    }
    assert_eq!(
        rig.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY,
        "reader 停住期間沒有讀空結果，時鐘越過門檻本身不結束窗口"
    );
}

/// 樣本一：真實密碼行開窗後提交背景命令，回覆 `S+Z^N\r\nNEXT-PLAIN\r\nP` 在 reader 停住期間排入。
/// 精確比較 WAL、mirror、EventEngine、console、agent log、command.result_tail。
fn run_command_sample(rig: &SinkRig, route: &ConsoleRoute, spec: &SampleSpec) -> String {
    let span = open_password_window(rig, route);
    let marks = sink_marks(rig, route);
    let idle = hold_reader_after_idle(rig, WINDOW_AWAIT_BOUNDARY);
    let reply = sample_rx(spec, true);
    let mut cmd_id = String::new();
    queue_and_cross_threshold(rig, &span, spec, reply.len(), || {
        let tx_start = rig.device.tx_len();
        cmd_id = submit_background_reply(rig, &reply);
        wait_background_tx(rig, &cmd_id, tx_start, b"r2f4-bg\n");
    });
    wait_mirror_delta(
        rig,
        &marks,
        b"r2f4-bg\n",
        "命令的 TX 列已寫入 mirror（reader 仍停住，回覆尚未發布）",
    );
    let stepped = release_reader(rig, idle, reply.len(), spec.continuous_len > 0);
    wait_background_done(rig, &cmd_id, "background command 完成");
    wait_foreground(rig, false, "背景命令已離開前景，之後的 RX 會寫入 agent log");
    if spec.continuous_len > 0 {
        assert!(
            rig.service.clock.mono_ns() >= span.after_ns + 40_000_000_000,
            "連續資料樣本跨過 40 秒；逐段放行 {stepped} 段"
        );
        assert!(spec.continuous_len > 64 * 1024, "連續資料樣本超過 64 KiB");
    }
    let delta = close_sample(
        rig,
        route,
        &marks,
        END_RX,
        AgentLogEnd::EndsWith(b"R2F4-END\n"),
    );

    let masked = spec.masked();
    let secret_mask = "*".repeat(SECRET.len());
    let expected_rx = format!("{masked}\r\n{FOLLOWING_PLAIN}\r\n{PROMPT}");
    let expected_wal = [expected_rx.as_bytes(), END_RX].concat();
    let expected_mirror = [b"r2f4-bg\n".as_slice(), expected_rx.as_bytes(), END_RX].concat();
    let mut expected_events = vec![secret_mask.clone(); spec.masked_event_count()];
    expected_events.push(FOLLOWING_PLAIN.to_string());
    expected_events.push(END_MARK.to_string());
    // 命令執行期間的 RX 歸該命令的 capture，不寫入 agent log（既有語意）；命令結束後的收尾標記才寫入，
    // CRLF 依 clean_text 正規化成 LF。非前景的遮罩樣本由 `run_async_sample` 取得。
    let expected_agent_log = format!("\n{END_MARK}\n");
    // 收尾標記在命令終態後的 quiet window 內到達，仍屬這個 capture；它同時界定 capture 的結尾。
    let expected_capture = format!("{masked}\n{FOLLOWING_PLAIN}\n{PROMPT}\n{END_MARK}\n");
    let capture = result_tail_text(rig, &cmd_id);

    check_byte_sink("WAL decoded payload", &delta.wal_rx, &expected_wal, &masked);
    check_byte_sink("WAL mirror", &delta.mirror, &expected_mirror, &masked);
    check_event_sink(
        "EventEngine match_recorded",
        &delta.events,
        &expected_events,
        &secret_mask,
    );
    check_byte_sink("human console", &delta.console, &expected_wal, &masked);
    check_unmasked_byte_sink(
        "agent log",
        &delta.agent_log,
        &agent_log_text(&expected_agent_log),
    );
    check_byte_sink(
        "command.result_tail",
        capture.as_bytes(),
        expected_capture.as_bytes(),
        &masked,
    );
    finalize_background_capture(rig, &cmd_id);
    assert_eq!(
        result_tail_text(rig, &cmd_id),
        expected_capture,
        "capture 結案不改變已收內容"
    );
    cmd_id
}

/// 樣本二：命令結束後的非同步 RX `S+Z^N\r\nNEXT-PLAIN\r\n`，走與樣本一相同的排入、跨門檻與放行順序。
/// 精確比較 WAL、mirror、EventEngine、console、agent log；已結束命令的 result_tail 不得因此改變。
fn run_async_sample(rig: &SinkRig, route: &ConsoleRoute, spec: &SampleSpec, finished_cmd_id: &str) {
    let capture_before = result_tail_text(rig, finished_cmd_id);
    assert!(
        !foreground_busy(rig),
        "非同步樣本期間沒有前景命令，RX 會寫入 agent log"
    );
    let span = open_password_window(rig, route);
    let marks = sink_marks(rig, route);
    let idle = hold_reader_after_idle(rig, WINDOW_AWAIT_BOUNDARY);
    let rx = sample_rx(spec, false);
    queue_and_cross_threshold(rig, &span, spec, rx.len(), || rig.device.push_rx(&rx));
    let stepped = release_reader(rig, idle, rx.len(), spec.continuous_len > 0);
    support::wait_until("非同步樣本的 RX 行尾結束窗口", || {
        rig.rx.r2f4_human_state_for_test() == WINDOW_CLOSED
    });
    if spec.continuous_len > 0 {
        assert!(
            rig.service.clock.mono_ns() >= span.after_ns + 40_000_000_000,
            "非同步連續資料樣本跨過 40 秒；逐段放行 {stepped} 段"
        );
    }
    let delta = close_sample(
        rig,
        route,
        &marks,
        END_RX,
        AgentLogEnd::EndsWith(b"R2F4-END\n"),
    );

    let masked = spec.masked();
    let secret_mask = "*".repeat(SECRET.len());
    let expected_rx = format!("{masked}\r\n{FOLLOWING_PLAIN}\r\n");
    let expected_wal = [expected_rx.as_bytes(), END_RX].concat();
    let mut expected_events = vec![secret_mask.clone(); spec.masked_event_count()];
    expected_events.push(FOLLOWING_PLAIN.to_string());
    expected_events.push(END_MARK.to_string());
    let expected_agent_log = format!("{masked}\n{FOLLOWING_PLAIN}\n\n{END_MARK}\n");

    check_byte_sink(
        "async WAL decoded payload",
        &delta.wal_rx,
        &expected_wal,
        &masked,
    );
    check_byte_sink("async WAL mirror", &delta.mirror, &expected_wal, &masked);
    check_event_sink(
        "async EventEngine match_recorded",
        &delta.events,
        &expected_events,
        &secret_mask,
    );
    check_byte_sink(
        "async human console",
        &delta.console,
        &expected_wal,
        &masked,
    );
    check_byte_sink(
        "async agent log",
        &delta.agent_log,
        &agent_log_text(&expected_agent_log),
        &masked,
    );
    assert_eq!(
        result_tail_text(rig, finished_cmd_id),
        capture_before,
        "已結束命令的 command.result_tail 不追加之後的非同步 RX"
    );
}

/// 六出口樣本：命令樣本取得 result_tail，非同步樣本取得非前景的 agent log；兩者都走完整的六出口精確比較。
fn run_six_exit_samples(rig: &SinkRig, route: &ConsoleRoute, spec: &SampleSpec) {
    let cmd_id = run_command_sample(rig, route, spec);
    run_async_sample(rig, route, spec, &cmd_id);
}

/// 期限未到的控制樣本：同一個 rig 的六個出口確實接通，供 C13／C20 對照。
const CONTROL_SAMPLE: SampleSpec = SampleSpec {
    continuous_len: 0,
    advance_s: None,
    arrival_after_threshold: false,
};

fn run_six_exit_case(spec: SampleSpec) {
    let rig = build_sink_rig();
    let route = prepare_console_route(&rig, false);
    release_initial_reader_barrier(&rig);
    run_six_exit_samples(&rig, &route, &spec);
}

#[test]
fn r2f4_bc16_six_exit_buffered_echo_after_deadline_is_masked() {
    let _test_lock = R2F4_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    run_six_exit_case(SampleSpec {
        continuous_len: 0,
        advance_s: Some(6),
        arrival_after_threshold: false,
    });
}

#[test]
fn r2f4_bc16_six_exit_unknown_nonempty_after_deadline_is_masked() {
    let _test_lock = R2F4_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    run_six_exit_case(SampleSpec {
        continuous_len: 0,
        advance_s: Some(6),
        arrival_after_threshold: true,
    });
}

#[test]
fn r2f4_bc16_six_exit_continuous_data_has_no_forced_cap() {
    let _test_lock = R2F4_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    run_six_exit_case(SampleSpec {
        continuous_len: 70 * 1024,
        advance_s: Some(6),
        arrival_after_threshold: false,
    });
}

/// C06c：line-buffer 入口。密碼行由 line-buffer console 送出，echo 在門檻前排入、越過門檻後才放行讀取。
fn run_line_buffer_c06_case() {
    let rig = build_sink_rig();
    let route = prepare_console_route(&rig, true);
    release_initial_reader_barrier(&rig);
    let span = open_password_window(&rig, &route);
    let marks = sink_marks(&rig, &route);
    let idle = hold_reader_after_idle(&rig, WINDOW_AWAIT_BOUNDARY);
    let spec = SampleSpec {
        continuous_len: 0,
        advance_s: Some(6),
        arrival_after_threshold: false,
    };
    let rx = sample_rx(&spec, false);
    queue_and_cross_threshold(&rig, &span, &spec, rx.len(), || rig.device.push_rx(&rx));
    release_reader(&rig, idle, rx.len(), false);
    support::wait_until("line-buffer C06 的 RX 行尾結束窗口", || {
        rig.rx.r2f4_human_state_for_test() == WINDOW_CLOSED
    });
    assert!(
        foreground_busy(&rig),
        "line-buffer 密碼行這個前景 human 命令還沒等到 DUT prompt"
    );
    let delta = close_sample(&rig, &route, &marks, END_RX, AgentLogEnd::DataLaneOnly);

    let secret_mask = "*".repeat(SECRET.len());
    let expected_rx = [
        format!("{secret_mask}\r\n{FOLLOWING_PLAIN}\r\n").as_bytes(),
        END_RX,
    ]
    .concat();
    let expected_events = vec![
        secret_mask.clone(),
        FOLLOWING_PLAIN.to_string(),
        END_MARK.to_string(),
    ];
    check_byte_sink(
        "line-buffer C06 WAL",
        &delta.wal_rx,
        &expected_rx,
        &secret_mask,
    );
    check_byte_sink(
        "line-buffer C06 mirror",
        &delta.mirror,
        &expected_rx,
        &secret_mask,
    );
    check_event_sink(
        "line-buffer C06 EventEngine",
        &delta.events,
        &expected_events,
        &secret_mask,
    );
    check_byte_sink(
        "line-buffer C06 console",
        &delta.console,
        &expected_rx,
        &secret_mask,
    );
    // line-buffer 的密碼行是前景 human 命令，尚未等到 DUT prompt；前景期間的 RX 不寫入 agent log（既有語意）。
    // human 輸入沒有 command id，command.result_tail 在本列不適用。
    check_empty_byte_sink("line-buffer C06 agent log", &delta.agent_log);
}

#[test]
fn r2f4_bc16_six_exit_line_buffered_echo_queued_before_deadline_stays_masked() {
    let _test_lock = R2F4_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    run_line_buffer_c06_case();
}

/// C13／C14a：writer 尚未回報時 reader 已處理 echo 與 prompt。外部六出口的 prompt 仍是遮罩，
/// 只有內部 RxWindow 保留 prompt 原文；時鐘前進與讀空都不撤回 prompt 證據。
fn run_six_exit_prompt_candidate_case(line_buffer: bool) {
    let rig = build_sink_rig();
    let route = prepare_console_route(&rig, line_buffer);
    let secret_mask = "*".repeat(SECRET.len());
    let prompt_mask = "*".repeat(PROMPT.len());
    set_event_probe(&rig.service, "prompt-masked", &prompt_mask);
    release_initial_reader_barrier(&rig);
    send_password_prompt(&rig, &route);

    // human writer 把整個密碼行交給 fake UART 後卡在回報前。
    rig.device.script_write(vec![FakeWriteStep::BlockForever]);
    let tx_start = rig.device.tx_len();
    let input = [SECRET.as_bytes(), b"\r"].concat();
    route.input_console.push_input(&input);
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
    assert_eq!(
        rig.rx.r2f4_human_state_for_test(),
        (true, 1, 0, false),
        "writer 未回報：InputOpen、一筆寫出在途"
    );

    let marks = sink_marks(&rig, &route);
    let rx_start = rig.rx.snapshot_len();
    rig.prompt_barrier.armed.store(true, Ordering::SeqCst);
    rig.device
        .push_rx(format!("{SECRET}\r\n{PROMPT}").as_bytes());
    rig.prompt_entered
        .recv_timeout(Duration::from_secs(5))
        .expect("reader 已遮罩回顯並辨識 writer 回報前的 prompt");
    assert_eq!(
        rig.rx.r2f4_human_state_for_test(),
        (true, 1, 0, true),
        "prompt candidate 已處理，但 human writer 仍在途"
    );

    // 時鐘前進 60 秒後，reader 取得一次有效讀空。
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
        rig.rx.text_from(rx_start),
        format!("{secret_mask}\r\n{PROMPT}"),
        "內部 RxWindow：secret 逐 byte 遮罩、prompt 保留原文，讀空不重播也不撤回"
    );
    assert_eq!(
        rig.device.tx_since(tx_start),
        expected_human_tx,
        "reader 確認 prompt 前後，human writer 都還沒回報"
    );

    rig.device.release_block();
    support::wait_until("writer report 依 prompt-seen 結束窗口", || {
        rig.rx.r2f4_human_state_for_test() == WINDOW_CLOSED
    });
    // line-buffer 的密碼行是前景 human 命令：writer 回報後它依已看到的 prompt 完成。等它離開前景再送收尾標記，
    // 標記是否寫入 agent log 才是確定的（raw 輸入不是前景命令，本來就不在前景）。
    wait_foreground(&rig, false, "密碼行已依 prompt-seen 完成並離開前景");
    // mirror 依 WAL 順序：line-buffer 密碼行的行尾 `\n` 在 writer 回報時記成一筆 human TX（secret 只記 META），
    // 排在回報前已發布的 RX 之後；raw 密碼行整行只記 META，mirror 沒有 TX。等這筆 TX 寫入後才送收尾標記。
    let human_mirror = if line_buffer {
        format!("{secret_mask}\r\n{prompt_mask}\n")
    } else {
        format!("{secret_mask}\r\n{prompt_mask}")
    };
    wait_mirror_delta(
        &rig,
        &marks,
        human_mirror.as_bytes(),
        "human RX 與密碼行的行尾 TX 都已寫入 mirror",
    );
    let human_delta = close_sample(
        &rig,
        &route,
        &marks,
        END_RX_WITH_PROMPT,
        AgentLogEnd::EndsWith(b"R2F4-END\nroot@t:/# "),
    );

    // human RX 的外部出口：secret 與 prompt 都是等長遮罩；收尾標記之後才是明文 prompt。
    let expected_rx = [
        format!("{secret_mask}\r\n{prompt_mask}").as_bytes(),
        END_RX_WITH_PROMPT,
    ]
    .concat();
    assert_exact("C13 WAL", &human_delta.wal_rx, &expected_rx);
    oracle_rejects_reordered_actual("C13 WAL", &human_delta.wal_rx, &expected_rx);
    let expected_mirror = [human_mirror.as_bytes(), END_RX_WITH_PROMPT].concat();
    assert_exact("C13 mirror", &human_delta.mirror, &expected_mirror);
    oracle_rejects_reordered_actual("C13 mirror", &human_delta.mirror, &expected_mirror);
    assert_exact("C13 console", &human_delta.console, &expected_rx);
    oracle_rejects_reordered_actual("C13 console", &human_delta.console, &expected_rx);
    // EventEngine 逐行比對：`Password: ` 與遮罩後的 secret 同一行，secret 遮罩（13 個星號）同時命中
    // secret-masked 與 prompt-masked（10 個星號）兩條規則；遮罩後的 prompt 自成一行，只命中 prompt-masked。
    let expected_events = vec![
        secret_mask.clone(),
        prompt_mask.clone(),
        prompt_mask.clone(),
        END_MARK.to_string(),
    ];
    assert_exact("C13 EventEngine", &human_delta.events, &expected_events);
    oracle_rejects_reordered_actual("C13 EventEngine", &human_delta.events, &expected_events);
    // agent log：raw 的 human RX 不在前景命令期間，遮罩後的內容寫入；line-buffer 的 human RX 發生在
    // 前景 human 命令期間，不寫入，只有命令完成後的收尾標記寫入。
    let expected_agent_log = if line_buffer {
        format!("\n{END_MARK}\n{PROMPT}")
    } else {
        format!("{secret_mask}\n{prompt_mask}\n{END_MARK}\n{PROMPT}")
    };
    assert_exact(
        "C13 agent log",
        &human_delta.agent_log,
        &agent_log_text(&expected_agent_log),
    );
    for (sink, sample) in [
        (
            "C13 WAL",
            String::from_utf8_lossy(&human_delta.wal_rx).into_owned(),
        ),
        (
            "C13 mirror",
            String::from_utf8_lossy(&human_delta.mirror).into_owned(),
        ),
        ("C13 EventEngine", human_delta.events.join("\n")),
        (
            "C13 console",
            String::from_utf8_lossy(&human_delta.console).into_owned(),
        ),
    ] {
        // 這一段的「下一段明文正例」是收尾標記。
        audit_sink(&sample, SECRET, &secret_mask, END_MARK)
            .unwrap_or_else(|reason| panic!("{sink}：{reason}；sample={sample:?}"));
        assert!(
            audit_sink(&format!("{sample}{SECRET}"), SECRET, &secret_mask, END_MARK).is_err(),
            "{sink} oracle 必須拒絕插入的 secret 明文"
        );
        // 收尾標記之前是 human RX 段：外部只有遮罩後的 prompt，沒有 prompt 原文。
        let human_part = sample
            .split(END_MARK)
            .next()
            .expect("收尾標記之前的 human RX 段");
        assert!(
            human_part.contains(&prompt_mask) && !human_part.contains(PROMPT.trim_end()),
            "{sink} 的 human RX 段：外部 prompt 必須等長遮罩，不得出現原文；sample={sample:?}"
        );
    }
    assert_eq!(
        rig.rx.text_from(rx_start),
        format!(
            "{secret_mask}\r\n{PROMPT}{}",
            String::from_utf8_lossy(END_RX_WITH_PROMPT)
        ),
        "內部 RxWindow：human RX 段的 prompt 原文只有一份（沒有重播），之後是收尾標記與它補回的 prompt"
    );

    // prompt-seen 結案後，後續命令正常完成；其回覆是下一段明文。
    // reader 先停在一次讀空之後再提交命令：命令的 TX 列寫入 mirror 後才放行，回覆的 RX 一定排在 TX 之後。
    let command_marks = sink_marks(&rig, &route);
    let command_idle = hold_reader_after_idle(&rig, WINDOW_CLOSED);
    let next_reply = format!("{FOLLOWING_PLAIN}\r\n{PROMPT}");
    rig.device
        .on_tx_reply(b"r2f4-after\n", next_reply.as_bytes());
    let command_tx_start = rig.device.tx_len();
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
    wait_background_tx(&rig, &cmd_id, command_tx_start, b"r2f4-after\n");
    wait_mirror_delta(
        &rig,
        &command_marks,
        b"r2f4-after\n",
        "後續命令的 TX 列已寫入 mirror（reader 仍停住）",
    );
    release_reader(&rig, command_idle, next_reply.len(), false);
    wait_background_done(&rig, &cmd_id, "prompt-seen 後的後續命令完成");
    wait_foreground(&rig, false, "後續命令已離開前景");
    assert_eq!(
        rig.device.tx_since(tx_start),
        [expected_human_tx, b"r2f4-after\n"].concat(),
        "human 密碼行與後續命令各送出一次"
    );
    let command_delta = close_sample(
        &rig,
        &route,
        &command_marks,
        END_RX,
        AgentLogEnd::EndsWith(b"R2F4-END\n"),
    );
    let expected_command_rx = [next_reply.as_bytes(), END_RX].concat();
    assert_exact(
        "C13 後續命令 WAL",
        &command_delta.wal_rx,
        &expected_command_rx,
    );
    assert_exact(
        "C13 後續命令 mirror",
        &command_delta.mirror,
        &[b"r2f4-after\n".as_slice(), &expected_command_rx].concat(),
    );
    assert_exact(
        "C13 後續命令 console",
        &command_delta.console,
        &expected_command_rx,
    );
    assert_exact(
        "C13 後續命令 EventEngine",
        &command_delta.events,
        &[FOLLOWING_PLAIN.to_string(), END_MARK.to_string()],
    );
    assert_exact(
        "C13 後續命令 agent log",
        &command_delta.agent_log,
        &agent_log_text(&format!("\n{END_MARK}\n")),
    );
    assert_exact(
        "C13 後續命令 command.result_tail",
        result_tail_text(&rig, &cmd_id).as_bytes(),
        format!("{FOLLOWING_PLAIN}\n{PROMPT}\n{END_MARK}\n").as_bytes(),
    );

    // 同一個 rig 的六出口控制樣本（期限未到的背景回覆＋非同步 RX）。line-buffer 案例另接一組 raw console；
    // 要在推進時鐘結案 capture 之前接上，新 console 才會取得 raw ownership。
    set_event_probe(&rig.service, "prompt-masked", "R2F4-PROMPT-PROBE-OFF");
    let control_route = if line_buffer {
        attach_raw_control_route(&rig)
    } else {
        route.clone()
    };
    finalize_background_capture(&rig, &cmd_id);
    run_six_exit_samples(&rig, &control_route, &CONTROL_SAMPLE);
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

/// C20：密碼行之後還有已受理的輸入 backlog，console 在窗口仍等待邊界時 detach；窗口跨過 detach 與門檻。
/// 第 1 項行為不變（已受理輸入依序送出），窗口與遮罩不綁 console 的存續。
fn run_disconnect_backlog_case(line_buffer: bool) {
    let rig = build_sink_rig();
    release_initial_reader_barrier(&rig);
    let control_route = if line_buffer {
        // 先用 rig 初始的 raw owner 完成六出口控制樣本，再建立 line-buffer route；
        // 若先 attach line-buffer route，之後接上的控制 route 不會是 raw owner。
        ConsoleRoute {
            input_id: rig.client_id.clone(),
            input_console: rig.console.clone(),
            output_console: rig.console.clone(),
            line_buffer: false,
        }
    } else {
        prepare_console_route(&rig, false)
    };
    run_six_exit_samples(&rig, &control_route, &CONTROL_SAMPLE);

    let route = if line_buffer {
        let route = attach_line_buffer_route_preserving_raw_owner(&rig);
        detach_console(&rig, &rig.client_id);
        support::wait_until(
            "raw control owner 關閉、line-buffer input 留存",
            || rig.console.closed(),
        );
        let console_list = rig
            .service
            .call("session.console_list", r#"{"selector":"COM0"}"#);
        let consoles = console_list
            .get("consoles")
            .and_then(PyValue::as_array)
            .expect("C20b console list");
        let input = consoles
            .iter()
            .find(|row| {
                row.get("client_id").and_then(PyValue::as_str) == Some(route.input_id.as_str())
            })
            .expect("C20b line-buffer input route 仍在");
        assert_eq!(
            input.get("interactive_owner"),
            Some(&PyValue::Bool(false)),
            "C20b 的密碼行與 backlog 都由 line-buffer console 輸入"
        );
        route
    } else {
        control_route.clone()
    };

    let span = open_password_window(&rig, &route);
    let marks = sink_marks(&rig, &route);
    let secret_mask = "*".repeat(SECRET.len());
    let echo = format!("{SECRET}\r\n{FOLLOWING_PLAIN}\r\n{PROMPT}");
    let masked_echo = format!("{secret_mask}\r\n{FOLLOWING_PLAIN}\r\n{PROMPT}");
    let tx_start = rig.device.tx_len();

    // 兩筆輸入在 detach 之前都已被受理。
    if !line_buffer {
        rig.device.script_write(vec![FakeWriteStep::BlockForever]);
    }
    route.input_console.push_input(b"first\r");
    support::wait_until("第一筆輸入離開 console input buffer", || {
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
            "第一筆 raw human TX 停在 fake writer barrier"
        );
    }
    route.input_console.push_input(b"second\r");
    support::wait_until("第二筆輸入離開 console input buffer", || {
        route.input_console.input_pending() == 0
    });
    assert!(rig
        .service
        .mgr
        .wait_data_lane_barrier_for_test("COM0", Duration::from_secs(5)));
    let tx_before_detach: &[u8] = if line_buffer {
        // line-buffer 的密碼行是前景 human 命令，尚待 DUT 回覆；兩筆已受理輸入排在它後面。
        b""
    } else {
        b"first\r"
    };
    assert_eq!(rig.device.tx_since(tx_start), tx_before_detach);
    assert_eq!(
        rig.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY,
        "detach 前窗口仍等待邊界：密碼 echo 還沒到"
    );

    // 窗口仍開著時 detach 輸入 console。
    detach_console(&rig, &route.input_id);
    support::wait_until("輸入 console 已關閉", || route.input_console.closed());
    assert_eq!(
        rig.rx.r2f4_human_state_for_test(),
        WINDOW_AWAIT_BOUNDARY,
        "窗口不綁 console 存續：detach 之後仍等待邊界"
    );
    assert_eq!(
        rig.device.tx_since(tx_start),
        tx_before_detach,
        "detach 本身不改變已送出的 TX"
    );

    // detach 之後才出現密碼 echo；reader 停住期間排入，越過門檻後放行。
    let idle = hold_reader_after_idle(&rig, WINDOW_AWAIT_BOUNDARY);
    let spec = SampleSpec {
        continuous_len: 0,
        advance_s: Some(6),
        arrival_after_threshold: false,
    };
    queue_and_cross_threshold(&rig, &span, &spec, echo.len(), || {
        rig.device.push_rx(echo.as_bytes())
    });
    release_reader(&rig, idle, echo.len(), false);
    support::wait_until("密碼 echo 的 RX 行尾結束窗口", || {
        rig.rx.r2f4_human_state_for_test() == WINDOW_CLOSED
    });

    let (expected_tx, expected_mirror, expected_rx): (&[u8], Vec<u8>, Vec<u8>) = if line_buffer {
        // echo 後的 prompt 結束密碼行這個前景命令，backlog 第一筆送出；它完成後第二筆才送出。
        support::wait_until("C20b 第一筆 backlog 已送到 UART", || {
            rig.device.tx_since(tx_start) == b"first\n"
        });
        let first_mirror = [masked_echo.as_bytes(), b"first\n".as_slice()].concat();
        support::wait_until("C20b 第一筆 backlog 的 TX 已寫入 mirror", || {
            mirror_bytes(&rig).get(marks.mirror..) == Some(first_mirror.as_slice())
        });
        rig.device.push_rx(PROMPT.as_bytes());
        support::wait_until("C20b 第二筆 backlog 已送到 UART", || {
            rig.device.tx_since(tx_start) == b"first\nsecond\n"
        });
        let second_mirror = [first_mirror.as_slice(), PROMPT.as_bytes(), b"second\n"].concat();
        support::wait_until("C20b 第二筆 backlog 的 TX 已寫入 mirror", || {
            mirror_bytes(&rig).get(marks.mirror..) == Some(second_mirror.as_slice())
        });
        (
            b"first\nsecond\n",
            [second_mirror.as_slice(), END_RX].concat(),
            [masked_echo.as_bytes(), PROMPT.as_bytes(), END_RX].concat(),
        )
    } else {
        rig.device.release_block();
        support::wait_until(
            "C20a 兩筆斷線前已受理的輸入都送到 UART",
            || rig.device.tx_since(tx_start) == b"first\rsecond\r",
        );
        let tx_mirror = [masked_echo.as_bytes(), b"first\rsecond\r".as_slice()].concat();
        support::wait_until("C20a 兩筆 TX 已寫入 mirror", || {
            mirror_bytes(&rig).get(marks.mirror..) == Some(tx_mirror.as_slice())
        });
        (
            b"first\rsecond\r",
            [tx_mirror.as_slice(), END_RX].concat(),
            [masked_echo.as_bytes(), END_RX].concat(),
        )
    };
    let agent_log_end = if line_buffer {
        wait_foreground(
            &rig,
            true,
            "第二筆 backlog 這個前景 human 命令還在等 DUT prompt",
        );
        AgentLogEnd::DataLaneOnly
    } else {
        wait_foreground(&rig, false, "raw 輸入送完後沒有前景命令");
        AgentLogEnd::EndsWith(b"R2F4-END\n")
    };
    let delta = close_sample(&rig, &route, &marks, END_RX, agent_log_end);

    assert_eq!(
        rig.device.tx_since(tx_start),
        expected_tx,
        "console detach 不得丟棄、重複或對調已受理的 backlog"
    );
    let expected_events = vec![
        secret_mask.clone(),
        FOLLOWING_PLAIN.to_string(),
        END_MARK.to_string(),
    ];
    check_byte_sink("C20 WAL", &delta.wal_rx, &expected_rx, &secret_mask);
    check_byte_sink("C20 mirror", &delta.mirror, &expected_mirror, &secret_mask);
    check_event_sink(
        "C20 EventEngine",
        &delta.events,
        &expected_events,
        &secret_mask,
    );
    check_byte_sink("C20 console", &delta.console, &expected_rx, &secret_mask);
    if line_buffer {
        // line-buffer 的 human 命令在前景期間，RX 不寫入 agent log（既有語意）。
        check_empty_byte_sink("C20b agent log", &delta.agent_log);
    } else {
        let expected_agent_log =
            format!("{secret_mask}\n{FOLLOWING_PLAIN}\n{PROMPT}\n{END_MARK}\n");
        check_byte_sink(
            "C20a agent log",
            &delta.agent_log,
            &agent_log_text(&expected_agent_log),
            &secret_mask,
        );
    }
    // human 輸入沒有 command id，command.result_tail 在本列不適用；控制樣本已驗證該出口。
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

/// C05f／C05g：正式 writer 設門檻、正式 reader 比門檻，兩邊都只看注入時鐘的單調時間。
/// wall clock 與單調時間相差百年，且在行尾確認後再跳到另一端；門檻前的讀空不結算，單調時間過門檻後的
/// 讀空才結算，之後的 RX 是明文。
fn run_wall_skew_case(wall_at_build_us: i64, wall_after_line_us: i64) {
    // 單調時間從 1000 秒起算：任何把 wall（或 0）當成單調時間的實作都會得到不同的門檻。
    let rig = build_sink_rig_with_clock(FakeClock::at(1_000_000_000_000, wall_at_build_us));
    let route = prepare_console_route(&rig, false);
    release_initial_reader_barrier(&rig);
    let span = open_password_window(&rig, &route);
    let mono_before_jump = rig.service.clock.mono_ns();
    rig.service.clock.set_wall_us(wall_after_line_us);
    assert_eq!(
        rig.service.clock.mono_ns(),
        mono_before_jump,
        "wall 跳動不改變單調時間"
    );
    let marks = sink_marks(&rig, &route);

    // 門檻前：一次有效讀空之後窗口仍等待邊界（由 hold_reader_after_idle 斷言）。
    let idle = hold_reader_after_idle(&rig, WINDOW_AWAIT_BOUNDARY);
    span.assert_before_threshold(&rig, "wall 跳動後、單調時間仍在門檻前");

    // 單調時間越過門檻；reader 停住期間沒有讀空，窗口不因時間本身結束。
    rig.service.clock.advance(Duration::from_secs(6));
    span.assert_after_threshold(&rig, "單調時間已過門檻");
    assert_eq!(rig.rx.r2f4_human_state_for_test(), WINDOW_AWAIT_BOUNDARY);
    idle.release();
    support::wait_until(
        "單調時間過門檻後，reader 的有效讀空結算窗口",
        || rig.rx.r2f4_human_state_for_test() == WINDOW_CLOSED,
    );

    // 結算後的 RX 是明文；讀空結算本身沒有在任何出口留下內容。
    assert!(!foreground_busy(&rig), "raw 密碼行不是前景命令");
    let plain = b"Access granted\r\n";
    rig.device.push_rx(plain);
    let delta = close_sample(
        &rig,
        &route,
        &marks,
        END_RX,
        AgentLogEnd::EndsWith(b"R2F4-END\n"),
    );
    let expected_rx = [plain.as_slice(), END_RX].concat();
    check_unmasked_byte_sink("wall skew WAL", &delta.wal_rx, &expected_rx);
    check_unmasked_byte_sink("wall skew mirror", &delta.mirror, &expected_rx);
    check_unmasked_byte_sink("wall skew console", &delta.console, &expected_rx);
    assert_exact(
        "wall skew EventEngine",
        &delta.events,
        &[END_MARK.to_string()],
    );
    check_unmasked_byte_sink(
        "wall skew agent log",
        &delta.agent_log,
        &agent_log_text(&format!("Access granted\n\n{END_MARK}\n")),
    );
}

const HUNDRED_YEARS_US: i64 = 100 * 365 * 24 * 60 * 60 * 1_000_000;

#[test]
fn r2f4_bc16_wall_ahead_then_behind_does_not_move_formal_writer_threshold() {
    let _test_lock = R2F4_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    run_wall_skew_case(HUNDRED_YEARS_US, -HUNDRED_YEARS_US);
}

#[test]
fn r2f4_bc16_wall_behind_then_ahead_does_not_move_formal_writer_threshold() {
    let _test_lock = R2F4_TEST_LOCK
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    run_wall_skew_case(-HUNDRED_YEARS_US, HUNDRED_YEARS_US);
}

// ---------------------------------------------------------------------------
// oracle 自檢：比較用的 helper 對重複、缺漏、順序對調都必須失敗
// ---------------------------------------------------------------------------

#[test]
fn r2f4_bc16_oracle_exact_sequence_rejects_duplicate_missing_and_swapped_events() {
    let mask = "*".repeat(SECRET.len());
    let expected = vec![
        mask.clone(),
        FOLLOWING_PLAIN.to_string(),
        END_MARK.to_string(),
    ];
    assert!(exact_seq("event", &expected, &expected).is_ok());

    // 重複：任一筆多出現一次，包含審查指出的 [遮罩, NEXT-PLAIN, NEXT-PLAIN]（重複在尾端或中間）。
    for index in 0..expected.len() {
        let mut duplicated = expected.clone();
        duplicated.insert(index, expected[index].clone());
        let error = exact_seq("event", &duplicated, &expected).expect_err("重複事件必須讓比較失敗");
        assert!(
            error.contains("actual 4 筆、expected 3 筆"),
            "錯誤訊息要報出筆數：{error}"
        );
    }
    let trailing_duplicate = vec![
        mask.clone(),
        FOLLOWING_PLAIN.to_string(),
        FOLLOWING_PLAIN.to_string(),
    ];
    assert!(
        exact_seq(
            "event",
            &trailing_duplicate,
            &[mask.clone(), FOLLOWING_PLAIN.to_string()]
        )
        .is_err(),
        "截在第一筆 NEXT-PLAIN 會漏掉的重複事件，精確比較必須抓到"
    );

    // 缺漏：任一筆不見。
    for index in 0..expected.len() {
        let mut missing = expected.clone();
        missing.remove(index);
        assert!(
            exact_seq("event", &missing, &expected).is_err(),
            "缺少第 {index} 筆必須讓比較失敗"
        );
    }
    assert!(exact_seq::<String>("event", &[], &expected).is_err());

    // 順序對調：任兩筆相鄰事件交換。
    for index in 0..expected.len() - 1 {
        let mut swapped = expected.clone();
        swapped.swap(index, index + 1);
        let error =
            exact_seq("event", &swapped, &expected).expect_err("事件順序對調必須讓比較失敗");
        assert!(
            error.contains(&format!("第一個差異在第 {index} 筆")),
            "錯誤訊息要報出第一個差異的位置：{error}"
        );
    }

    // 內容被換成明文。
    let leaked = vec![
        SECRET.to_string(),
        FOLLOWING_PLAIN.to_string(),
        END_MARK.to_string(),
    ];
    assert!(exact_seq("event", &leaked, &expected).is_err());
}

#[test]
fn r2f4_bc16_oracle_exact_sequence_rejects_duplicate_missing_and_swapped_bytes() {
    let mask = "*".repeat(SECRET.len());
    let lines: [Vec<u8>; 3] = [
        format!("{mask}\r\n").into_bytes(),
        format!("{FOLLOWING_PLAIN}\r\n").into_bytes(),
        END_RX.to_vec(),
    ];
    let expected = lines.concat();
    assert!(exact_seq("bytes", &expected, &expected).is_ok());

    for index in 0..lines.len() {
        // 重複一行。
        let mut duplicated = lines.to_vec();
        duplicated.insert(index, lines[index].clone());
        assert!(
            exact_seq("bytes", &duplicated.concat(), &expected).is_err(),
            "第 {index} 行重複必須讓比較失敗"
        );
        // 缺一行。
        let mut missing = lines.to_vec();
        missing.remove(index);
        assert!(
            exact_seq("bytes", &missing.concat(), &expected).is_err(),
            "缺少第 {index} 行必須讓比較失敗"
        );
    }
    for index in 0..lines.len() - 1 {
        let mut swapped = lines.to_vec();
        swapped.swap(index, index + 1);
        assert!(
            exact_seq("bytes", &swapped.concat(), &expected).is_err(),
            "第 {index} 行與下一行對調必須讓比較失敗"
        );
    }
    // 只比前綴切片會漏掉的尾端多餘內容。
    let trailing = [expected.as_slice(), b"*"].concat();
    assert!(exact_seq("bytes", &trailing, &expected).is_err());
    // 單一 byte 的遮罩換成明文。
    let mut one_plain = expected.clone();
    one_plain[0] = SECRET.as_bytes()[0];
    assert!(exact_seq("bytes", &one_plain, &expected).is_err());

    // 逐出口自檢用的 helper 本身：對相同內容通過，且確實做了三種變形。
    oracle_rejects_reordered_actual("bytes", &expected, &expected);
    check_empty_byte_sink("empty", b"");
}

#[test]
fn r2f4_bc16_oracle_audit_rejects_plaintext_missing_mask_and_missing_following_plain() {
    let mask = "*".repeat(SECRET.len());
    let good = format!("{mask}\r\n{FOLLOWING_PLAIN}\r\n");
    assert!(audit_sink(&good, SECRET, &mask, FOLLOWING_PLAIN).is_ok());
    assert_eq!(
        audit_sink(&format!("{good}{SECRET}"), SECRET, &mask, FOLLOWING_PLAIN),
        Err("出現 secret 明文".to_string())
    );
    assert_eq!(
        audit_sink(
            &format!("{FOLLOWING_PLAIN}\r\n"),
            SECRET,
            &mask,
            FOLLOWING_PLAIN
        ),
        Err("缺少等長遮罩正例".to_string()),
        "什麼都沒遮（或什麼都沒收到）不能通過"
    );
    assert_eq!(
        audit_sink(&format!("{mask}\r\n"), SECRET, &mask, FOLLOWING_PLAIN),
        Err("缺少下一段明文正例".to_string()),
        "窗口沒有結束、下一段仍被遮住不能通過"
    );
    assert_eq!(
        audit_sink("", SECRET, &mask, FOLLOWING_PLAIN),
        Err("缺少等長遮罩正例".to_string()),
        "空樣本不能通過"
    );
    oracle_rejects_plaintext_in_actual("audit", &good, &mask);
}
