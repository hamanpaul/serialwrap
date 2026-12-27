//! issue 311：自動登入／console unlock 的 secret 回顯在所有 reader 出口均已遮罩。
#![cfg(feature = "test-fakes")]
mod support;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use crossbeam_channel::{Receiver, Sender};
use std::time::{Duration, Instant};

use support::{RecvProgress as _, RigPathStyle, RigSpec, ServiceRig, BY_ID_A, REAL_A};
use sw_core::uart_bridge::{RxObserver, RxShared};
use sw_core::event_engine::{BridgeQueries, EngineDeps, EventEngine};
use sw_pal::fakes::settle::SETTLE_HARD_LIMIT;
use sw_pal::fakes::{FakeClock, FakeEnv, FakeHandlerSpawner, FakeSerialBackend, FakeWriteStep};
use sw_pal::traits::{Clock, HandlerSpawner, SerialBackend, SysEnv};
use sw_proto::pycompat::a2b_base64_lenient;
use sw_proto::pyjson::PyValue;

const SECRET: &str = "i311secret";
const PROMPT: &str = "root@t:/# ";

#[derive(Debug)]
enum Issue311SchemaError {
    Invalid(String),
    Unsupported(String),
}

impl std::fmt::Display for Issue311SchemaError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::Unsupported(message) => formatter.write_str(message),
        }
    }
}

fn issue311_schema_ref<'a>(
    root: &'a PyValue,
    reference: &str,
) -> Result<&'a PyValue, Issue311SchemaError> {
    let fragment = reference.strip_prefix('#').ok_or_else(|| {
        Issue311SchemaError::Unsupported(format!("非本地 JSON Schema reference：{reference}"))
    })?;
    if fragment.is_empty() {
        return Ok(root);
    }
    let pointer = fragment.strip_prefix('/').ok_or_else(|| {
        Issue311SchemaError::Unsupported(format!("不支援的 JSON Schema fragment：{reference}"))
    })?;
    let mut current = root;
    for encoded in pointer.split('/') {
        let key = encoded.replace("~1", "/").replace("~0", "~");
        current = match current {
            PyValue::Dict(dict) => dict.get(&key),
            PyValue::List(values) => key.parse::<usize>().ok().and_then(|index| values.get(index)),
            _ => None,
        }
        .ok_or_else(|| {
            Issue311SchemaError::Unsupported(format!("無法解析 JSON Schema reference：{reference}"))
        })?;
    }
    Ok(current)
}

fn issue311_schema_type_matches(instance: &PyValue, kind: &str) -> Option<bool> {
    match kind {
        "null" => Some(matches!(instance, PyValue::Null)),
        "object" => Some(matches!(instance, PyValue::Dict(_))),
        "string" => Some(matches!(instance, PyValue::Str(_))),
        _ => None,
    }
}

fn issue311_validate_schema(
    root: &PyValue,
    schema: &PyValue,
    instance: &PyValue,
    remaining_depth: usize,
) -> Result<(), Issue311SchemaError> {
    if remaining_depth == 0 {
        return Err(Issue311SchemaError::Unsupported(
            "JSON Schema 巢狀深度超出測試驗證器範圍".into(),
        ));
    }
    let schema = match schema {
        PyValue::Dict(schema) => &schema.0,
        _ => {
            return Err(Issue311SchemaError::Unsupported(
                "JSON Schema keyword 必須是物件".into(),
            ));
        }
    };
    // 僅驗證目前 x-outer-record 使用的關鍵字；遇到未支援項目即失敗，避免漏驗。
    const SUPPORTED_KEYWORDS: &[&str] = &[
        "$ref", "$schema", "$id", "$comment", "title", "description", "default", "examples",
        "deprecated", "readOnly", "writeOnly", "type", "const", "required", "properties",
        "pattern", "additionalProperties", "oneOf",
    ];
    for keyword in schema.keys() {
        if !SUPPORTED_KEYWORDS.contains(&keyword.as_str()) {
            return Err(Issue311SchemaError::Unsupported(format!(
                "JSON Schema keyword 尚未由 issue311 測試驗證器支援：{keyword}"
            )));
        }
    }

    if let Some(reference) = schema.get("$ref") {
        let reference = reference.as_str().ok_or_else(|| {
            Issue311SchemaError::Unsupported("$ref 必須是字串".into())
        })?;
        issue311_validate_schema(
            root,
            issue311_schema_ref(root, reference)?,
            instance,
            remaining_depth - 1,
        )?;
    }
    if let Some(type_schema) = schema.get("type") {
        let types = match type_schema {
            PyValue::Str(kind) => vec![kind.as_str()],
            PyValue::List(kinds) => kinds
                .iter()
                .map(|kind| {
                    kind.as_str().ok_or_else(|| {
                        Issue311SchemaError::Unsupported("type 陣列元素必須是字串".into())
                    })
                })
                .collect::<Result<Vec<_>, _>>()?,
            _ => {
                return Err(Issue311SchemaError::Unsupported(
                    "type 必須是字串或陣列".into(),
                ));
            }
        };
        let mut matches = false;
        for kind in types {
            matches |= issue311_schema_type_matches(instance, kind).ok_or_else(|| {
                Issue311SchemaError::Unsupported(format!("不支援 JSON Schema type：{kind}"))
            })?;
        }
        if !matches {
            return Err(Issue311SchemaError::Invalid("type 不符".into()));
        }
    }
    if let Some(expected) = schema.get("const") {
        if expected != instance {
            return Err(Issue311SchemaError::Invalid("const 不符".into()));
        }
    }
    if let Some(required) = schema.get("required") {
        let required = required.as_array().ok_or_else(|| {
            Issue311SchemaError::Unsupported("required 必須是陣列".into())
        })?;
        if let PyValue::Dict(object) = instance {
            for name in required {
                let name = name.as_str().ok_or_else(|| {
                    Issue311SchemaError::Unsupported("required 項目必須是字串".into())
                })?;
                if object.get(name).is_none() {
                    return Err(Issue311SchemaError::Invalid(format!(
                        "缺少 required 欄位：{name}"
                    )));
                }
            }
        }
    }

    let properties = match schema.get("properties") {
        Some(PyValue::Dict(properties)) => Some(&properties.0),
        Some(_) => {
            return Err(Issue311SchemaError::Unsupported(
                "properties 必須是物件".into(),
            ));
        }
        None => None,
    };
    if let (Some(properties), PyValue::Dict(object)) = (properties, instance) {
        for (name, property_schema) in properties {
            if let Some(value) = object.get(name) {
                issue311_validate_schema(root, property_schema, value, remaining_depth - 1)?;
            }
        }
    }

    if let Some(pattern) = schema.get("pattern") {
        let pattern = pattern
            .as_str()
            .ok_or_else(|| Issue311SchemaError::Unsupported("pattern 必須是字串".into()))?;
        if let PyValue::Str(value) = instance {
            let regex = fancy_regex::Regex::new(pattern).map_err(|error| {
                Issue311SchemaError::Unsupported(format!("無效 JSON Schema pattern：{error}"))
            })?;
            if !regex.is_match(value).map_err(|error| {
                Issue311SchemaError::Unsupported(format!("JSON Schema pattern 失敗：{error}"))
            })? {
                return Err(Issue311SchemaError::Invalid("pattern 不符".into()));
            }
        }
    }

    if let Some(additional) = schema.get("additionalProperties") {
        if let PyValue::Dict(object) = instance {
            for (name, value) in &object.0 {
                if properties.is_some_and(|properties| properties.contains_key(name)) {
                    continue;
                }
                match additional {
                    PyValue::Bool(true) => {}
                    PyValue::Bool(false) => {
                        return Err(Issue311SchemaError::Invalid(format!(
                            "不允許額外欄位：{name}"
                        )));
                    }
                    PyValue::Dict(_) => issue311_validate_schema(
                        root,
                        additional,
                        value,
                        remaining_depth - 1,
                    )?,
                    _ => {
                        return Err(Issue311SchemaError::Unsupported(
                            "additionalProperties 必須是布林值或 schema".into(),
                        ));
                    }
                }
            }
        }
    }

    if let Some(one_of) = schema.get("oneOf") {
        let branches = one_of
            .as_array()
            .ok_or_else(|| Issue311SchemaError::Unsupported("oneOf 必須是陣列".into()))?;
        let mut matches = 0;
        for branch in branches {
            match issue311_validate_schema(root, branch, instance, remaining_depth - 1) {
                Ok(()) => matches += 1,
                Err(Issue311SchemaError::Invalid(_)) => {}
                Err(error @ Issue311SchemaError::Unsupported(_)) => return Err(error),
            }
        }
        if matches != 1 {
            return Err(Issue311SchemaError::Invalid(format!(
                "oneOf 命中 {matches} 個分支"
            )));
        }
    }

    Ok(())
}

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

// issue 353 第 2 項：fake DUT 扣住 secret 回顯的位置。
//
// 舊寫法在 secret 行的 `on_tx_match` 回覆閉包裡等測試放行；該閉包在 fake OS 提交步驟內同步執行，而 OS 提交全程持有
// session 的 TX Fence 鎖。扣住期間 actor 只要碰到 Fence 就卡住，測試若同時在等 actor 回覆（例如 `session.log_start`）
// 就互等到閉包的 30 秒上限。正式序列埠以 O_NONBLOCK 開啟，OS 提交不會在 Fence 鎖內阻塞，所以這是測試替身的問題。
//
// 改法：在 secret 前一筆寫入的回覆閉包裡，把下一筆寫入（secret）排成 `FakeWriteStep::BlockForever`——位元組照常經
// Fence 提交，提交返回後才在 Fence 外阻塞；secret 閉包只通知「已提交」。放行執行緒收到回顯後先放入 RX，再解除阻塞，
// 所以回顯仍早於 secret 寫入返回，與舊寫法相同。登入執行緒停在 secret 寫入、不會自行推進假時間，扣住期間登入期限不動。

/// 回傳「只排一次 BlockForever」的動作，供 secret 前一筆寫入的回覆閉包呼叫（之後同樣內容的寫入不再排）。
fn arm_secret_block_once(device: &sw_pal::fakes::serial::FakeDevice) -> impl Fn() + Send + Sync {
    let device = device.clone();
    let armed = AtomicBool::new(false);
    move || {
        if !armed.swap(true, Ordering::SeqCst) {
            device.script_write(vec![FakeWriteStep::BlockForever]);
        }
    }
}

/// 放行執行緒：收到測試送來的回顯（可為空）後先放入 fake RX，再解除 secret 寫入的阻塞。測試沒有放行就結束時
/// （傳送端被丟棄），或安全網（`SETTLE_HARD_LIMIT`）到期，也解除阻塞，讓登入執行緒與 rig 能收尾；安全網不是判定依據。
fn spawn_secret_echo_release(
    device: sw_pal::fakes::serial::FakeDevice,
    release: crossbeam_channel::Receiver<Vec<u8>>,
) {
    std::thread::spawn(move || {
        if let Ok(echo) = release.recv_timeout(SETTLE_HARD_LIMIT) {
            if !echo.is_empty() {
                device.push_rx(&echo);
            }
        }
        device.release_block();
    });
}

struct LoginRig {
    service: ServiceRig,
    device: sw_pal::fakes::serial::FakeDevice,
    echo_release: crossbeam_channel::Sender<Vec<u8>>,
    _event: EventRig,
    _log_dir: tempfile::TempDir,
}

fn build_login_rig(console_unlock: bool) -> LoginRig {
    let event = event_rig();
    let log_dir = tempfile::tempdir().expect("agent log 目錄位於 TMPDIR");
    let log_path = log_dir.path().join("agent-log");
    let profile = if console_unlock {
        format!(
            "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:/# '\n    login_regex: 'login:'\n    post_login_cmd: sh\n    console_unlock_env: SW_I311_UNLOCK\n    console_unlock_idle_s: 0.01\n    timeout_s: 2.0\ndefaults:\n  log_dir: '{}'\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n",
            log_path.display()
        )
    } else {
        format!(
            "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:/# '\n    login_regex: 'login:'\n    password_regex: 'Password:'\n    user_env: SW_I311_USER\n    pass_env: SW_I311_PASS\n    timeout_s: 2.0\ndefaults:\n  log_dir: '{}'\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n",
            log_path.display()
        )
    };

    let env = Arc::new(FakeEnv::default());
    {
        let mut vars = env.vars.lock().unwrap();
        vars.insert("SW_I311_USER".into(), "root".into());
        vars.insert("SW_I311_PASS".into(), SECRET.into());
        vars.insert("SW_I311_UNLOCK".into(), SECRET.into());
    }

    let serial = FakeSerialBackend::new();
    let device = serial.add_device(REAL_A);
    let arm_secret_block = arm_secret_block_once(&device);
    if console_unlock {
        device.push_rx(b"locked console\r\n");
        // console unlock 在 secret 前只送一次空行辨識；該空行之後的寫入就是 secret。
        device.on_tx_match(
            "^$",
            Box::new(move |_| {
                arm_secret_block();
                Vec::new()
            }),
        );
    } else {
        // ensure_ready 會先清除 attach 前的 RX，再以空行 probe 取得 login prompt。
        device.on_tx_match("^$", Box::new(|_| b"\r\nlogin: ".to_vec()));
        device.on_tx_match(
            "^root$",
            Box::new(move |_| {
                arm_secret_block();
                b"\r\nPassword: ".to_vec()
            }),
        );
    }
    let (secret_seen_tx, secret_seen) = crossbeam_channel::bounded(1);
    let (echo_release, echo_release_rx) = crossbeam_channel::bounded(1);
    device.on_tx_match(
        SECRET,
        Box::new(move |_line| {
            let _ = secret_seen_tx.try_send(());
            Vec::new()
        }),
    );
    spawn_secret_echo_release(device.clone(), echo_release_rx);
    if !console_unlock {
        device.on_tx_match(
            r"__READY__[0-9a-f]+",
            Box::new(|line: &[u8]| {
                let text = String::from_utf8_lossy(line);
                let token = text
                    .split("__READY__")
                    .nth(1)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                format!("__READY__{token}\r\n{PROMPT}").into_bytes()
            }),
        );
    }

    let service = ServiceRig::build_with_env_serial_console_observers_clock_and_paths(
        RigSpec {
            yaml: profile,
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: 1,
            allowlist: None,
            wait_ready: Vec::new(),
        },
        env,
        serial as Arc<dyn SerialBackend>,
        vec![event.engine.clone()],
        event.service_clock(),
        RigPathStyle::Native,
    );
    assert!(service.svc.attach_engine(event.engine.clone()));
    if let Err(error) = secret_seen.recv_progress(Duration::from_secs(10)) {
        panic!(
            "未觀察到自動 secret TX：{error}; tx={:?}; session={:?}",
            String::from_utf8_lossy(&device.tx_since(0)),
            service.session("COM0")
        );
    }
    LoginRig {
        service,
        device,
        echo_release,
        _event: event,
        _log_dir: log_dir,
    }
}

fn build_prompt_prefix_overlap_rig(console_unlock: bool) -> LoginRig {
    const OVERLAP_SECRET: &str = "# secret";
    const OVERLAP_PROMPT: &str = "# ";

    let event = event_rig();
    let log_dir = tempfile::tempdir().expect("agent log 目錄位於 TMPDIR");
    let profile = if console_unlock {
        format!(
            "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^# '\n    console_unlock_env: SW_I311_OVERLAP_UNLOCK\n    console_unlock_idle_s: 0.01\n    timeout_s: 2.0\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        )
    } else {
        format!(
            "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^# '\n    login_regex: 'login:'\n    password_regex: 'Password:'\n    user_env: SW_I311_OVERLAP_USER\n    pass_env: SW_I311_OVERLAP_PASS\n    timeout_s: 2.0\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        )
    };
    let env = Arc::new(FakeEnv::default());
    {
        let mut vars = env.vars.lock().unwrap();
        vars.insert("SW_I311_OVERLAP_USER".into(), "root".into());
        vars.insert("SW_I311_OVERLAP_PASS".into(), OVERLAP_SECRET.into());
        vars.insert("SW_I311_OVERLAP_UNLOCK".into(), OVERLAP_SECRET.into());
    }

    let serial = FakeSerialBackend::new();
    let device = serial.add_device(REAL_A);
    let arm_secret_block = arm_secret_block_once(&device);
    if console_unlock {
        device.push_rx(b"locked console\r\n");
        // console unlock 在 secret 前只送一次空行辨識；該空行之後的寫入就是 secret。
        device.on_tx_match(
            "^$",
            Box::new(move |_| {
                arm_secret_block();
                Vec::new()
            }),
        );
    } else {
        device.on_tx_match("^$", Box::new(|_| b"\r\nlogin: ".to_vec()));
        device.on_tx_match(
            "^root$",
            Box::new(move |_| {
                arm_secret_block();
                b"\r\nPassword: ".to_vec()
            }),
        );
    }
    let (secret_seen_tx, secret_seen) = crossbeam_channel::bounded(1);
    let (echo_release, echo_release_rx) = crossbeam_channel::bounded(1);
    device.on_tx_match(
        OVERLAP_SECRET,
        Box::new(move |_line| {
            let _ = secret_seen_tx.try_send(());
            Vec::new()
        }),
    );
    spawn_secret_echo_release(device.clone(), echo_release_rx);
    device.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line);
            let token = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .trim()
                .to_string();
            format!("__READY__{token}\r\n{OVERLAP_PROMPT}").into_bytes()
        }),
    );

    let service = ServiceRig::build_with_env_serial_console_observers_clock_and_paths(
        RigSpec {
            yaml: profile,
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: 1,
            allowlist: None,
            wait_ready: Vec::new(),
        },
        env,
        serial as Arc<dyn SerialBackend>,
        vec![event.engine.clone()],
        event.service_clock(),
        RigPathStyle::Native,
    );
    assert!(service.svc.attach_engine(event.engine.clone()));
    if let Err(error) = secret_seen.recv_progress(Duration::from_secs(10)) {
        panic!(
            "未觀察到 prompt 前綴 secret TX：{error}; tx={:?}; session={:?}",
            String::from_utf8_lossy(&device.tx_since(0)),
            service.session("COM0")
        );
    }
    LoginRig {
        service,
        device,
        echo_release,
        _event: event,
        _log_dir: log_dir,
    }
}

struct ControlledLoginRig {
    service: ServiceRig,
    device: sw_pal::fakes::serial::FakeDevice,
    secret_seen: crossbeam_channel::Receiver<()>,
    echo_release: crossbeam_channel::Sender<Vec<u8>>,
    ready_probe_seen: crossbeam_channel::Receiver<()>,
    _event: EventRig,
    _log_dir: tempfile::TempDir,
}

fn build_controlled_login_rig(secret: &str, prompt: &str) -> ControlledLoginRig {
    build_controlled_login_rig_with_pause(secret, prompt, false)
}

fn build_controlled_login_rig_with_pause(
    secret: &str,
    prompt: &str,
    pause_secret_tx: bool,
) -> ControlledLoginRig {
    build_controlled_login_rig_with_step(
        secret,
        prompt,
        pause_secret_tx.then_some(FakeWriteStep::PauseBeforeSubmit),
        false,
    )
}

fn build_controlled_login_rig_with_result(
    secret: &str,
    prompt: &str,
    secret_tx_step: FakeWriteStep,
) -> ControlledLoginRig {
    build_controlled_login_rig_with_step(secret, prompt, Some(secret_tx_step), true)
}

fn build_controlled_login_rig_with_step(
    secret: &str,
    prompt: &str,
    secret_tx_step: Option<FakeWriteStep>,
    pause_after_secret_tx: bool,
) -> ControlledLoginRig {
    let event = event_rig();
    let log_dir = tempfile::tempdir().expect("agent log 目錄位於 TMPDIR");
    let log_path = log_dir.path().join("agent-log");
    let profile = format!(
        "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^{}'\n    login_regex: 'login:'\n    password_regex: 'Password:'\n    user_env: SW_I311_USER\n    pass_env: SW_I311_PASS\n    timeout_s: 2.0\ndefaults:\n  log_dir: '{}'\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n",
        prompt,
        log_path.display()
    );
    let env = Arc::new(FakeEnv::default());
    {
        let mut vars = env.vars.lock().unwrap();
        vars.insert("SW_I311_USER".into(), "root".into());
        vars.insert("SW_I311_PASS".into(), secret.into());
    }

    let serial = FakeSerialBackend::new();
    let device = serial.add_device(REAL_A);
    device.on_tx_match("^$", Box::new(|_| b"\r\nlogin: ".to_vec()));
    let password_prompt_device = device.clone();
    let submit_secret_crlf = Arc::new(AtomicBool::new(false));
    let submit_secret_crlf_hook = Arc::clone(&submit_secret_crlf);
    let submit_secret_crlf_device = device.clone();
    device.on_os_submit(Box::new(move || {
        if submit_secret_crlf_hook.swap(false, Ordering::SeqCst) {
            // 在 secret bytes 被 fake OS 接受前先把舊 CRLF 放入 RX queue，並讓實際 reader 等待受控釋放。
            submit_secret_crlf_device.hold_rx_reads();
            submit_secret_crlf_device.push_rx(b"\r\n");
        }
    }));
    let secret_tx_step_for_password_prompt = secret_tx_step.clone();
    let submit_secret_crlf_on_next_tx = Arc::clone(&submit_secret_crlf);
    let arm_secret_block = arm_secret_block_once(&device);
    device.on_tx_match(
        "^root$",
        Box::new(move |_| {
            if let Some(step) = &secret_tx_step_for_password_prompt {
                password_prompt_device.script_write(vec![step.clone()]);
                if pause_after_secret_tx {
                    submit_secret_crlf_on_next_tx.store(true, Ordering::SeqCst);
                }
            } else {
                arm_secret_block();
            }
            b"\r\nPassword: ".to_vec()
        }),
    );
    let (secret_seen_tx, secret_seen) = crossbeam_channel::bounded(1);
    let (echo_release, echo_release_rx) = crossbeam_channel::bounded(1);
    // secret 寫入已排了 PauseBeforeSubmit 時無法再排 BlockForever，仍在回覆閉包裡扣住回顯；
    // 這類測試在扣住期間只操作 fake 裝置，不呼叫需要 actor 回覆的 RPC。
    let hold_echo_in_submit = secret_tx_step.is_some() && !pause_after_secret_tx;
    let echo_release_in_submit = echo_release_rx.clone();
    let secret_pattern = format!("^{secret}$");
    device.on_tx_match(
        &secret_pattern,
        Box::new(move |_| {
            let _ = secret_seen_tx.try_send(());
            if hold_echo_in_submit {
                // 測試決定性（二）T3：刻意扣住回顯的 TX 宣告為 stall，不計入靜止判定。
                sw_pal::fakes::settle::stall_recv("issue311 扣住登入 secret 回顯", &echo_release_in_submit)
                    .expect("測試釋放分段登入 secret 回顯")
            } else {
                Vec::new()
            }
        }),
    );
    if secret_tx_step.is_none() {
        spawn_secret_echo_release(device.clone(), echo_release_rx);
    }
    let (ready_probe_seen_tx, ready_probe_seen) = crossbeam_channel::bounded(1);
    let prompt = prompt.to_string();
    device.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(move |line: &[u8]| {
            let text = String::from_utf8_lossy(line);
            let token = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .trim()
                .to_string();
            let _ = ready_probe_seen_tx.send(());
            format!("__READY__{token}\r\n{prompt}").into_bytes()
        }),
    );

    let service = ServiceRig::build_with_env_serial_console_observers_clock_and_paths(
        RigSpec {
            yaml: profile,
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: 1,
            allowlist: None,
            wait_ready: Vec::new(),
        },
        env,
        serial as Arc<dyn SerialBackend>,
        vec![event.engine.clone()],
        event.service_clock(),
        RigPathStyle::Native,
    );
    assert!(service.svc.attach_engine(event.engine.clone()));
    if secret_tx_step.is_some() {
        assert!(
            device.wait_paused(Duration::from_secs(10)),
            "受控登入 secret TX 未停在指定提交點；tx={:?}; session={:?}",
            String::from_utf8_lossy(&device.tx_since(0)),
            service.session("COM0")
        );
    } else if let Err(error) = secret_seen.recv_progress(Duration::from_secs(10)) {
        panic!(
            "未觀察到受控登入 secret TX：{error}; tx={:?}; session={:?}",
            String::from_utf8_lossy(&device.tx_since(0)),
            service.session("COM0")
        );
    }
    ControlledLoginRig {
        service,
        device,
        secret_seen,
        echo_release,
        ready_probe_seen,
        _event: event,
        _log_dir: log_dir,
    }
}

struct ConsoleUnlockRig {
    service: ServiceRig,
    device: sw_pal::fakes::serial::FakeDevice,
    secret_seen: crossbeam_channel::Receiver<()>,
    echo_release: crossbeam_channel::Sender<Vec<u8>>,
    _event: EventRig,
    _log_dir: tempfile::TempDir,
}

struct ControlledConsoleUnlockRig {
    service: ServiceRig,
    device: sw_pal::fakes::serial::FakeDevice,
    secret_seen: crossbeam_channel::Receiver<()>,
    echo_release: crossbeam_channel::Sender<Vec<u8>>,
    ready_probe_seen: crossbeam_channel::Receiver<()>,
    _event: EventRig,
    _log_dir: tempfile::TempDir,
}

fn build_controlled_console_unlock_rig(secret: &str, prompt: &str) -> ControlledConsoleUnlockRig {
    build_controlled_console_unlock_rig_with_pause(secret, prompt, false)
}

fn build_controlled_console_unlock_rig_with_pause(
    secret: &str,
    prompt: &str,
    pause_secret_tx: bool,
) -> ControlledConsoleUnlockRig {
    let event = event_rig();
    let log_dir = tempfile::tempdir().expect("agent log 目錄位於 TMPDIR");
    let log_path = log_dir.path().join("agent-log");
    let profile = format!(
        "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^{}'\n    console_unlock_env: SW_I311_UNLOCK\n    console_unlock_idle_s: 0.01\n    timeout_s: 2.0\ndefaults:\n  log_dir: '{}'\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n",
        prompt,
        log_path.display()
    );
    let env = Arc::new(FakeEnv::default());
    env.vars
        .lock()
        .unwrap()
        .insert("SW_I311_UNLOCK".into(), secret.into());
    let serial = FakeSerialBackend::new();
    let device = serial.add_device(REAL_A);
    device.on_tx_reply(b"\n", prompt.as_bytes());
    let initial_prompt = prompt.to_string();
    device.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(move |line: &[u8]| {
            let text = String::from_utf8_lossy(line);
            let token = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .trim()
                .to_string();
            format!("__READY__{token}\r\n{initial_prompt}").into_bytes()
        }),
    );
    let service = ServiceRig::build_with_env_serial_console_observers_clock_and_paths(
        RigSpec {
            yaml: profile,
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: 1,
            allowlist: None,
            wait_ready: vec!["COM0".into()],
        },
        env,
        serial as Arc<dyn SerialBackend>,
        vec![event.engine.clone()],
        event.service_clock(),
        RigPathStyle::Native,
    );
    assert!(service.svc.attach_engine(event.engine.clone()));

    let (secret_seen_tx, secret_seen) = crossbeam_channel::bounded(1);
    let (echo_release, echo_release_rx) = crossbeam_channel::bounded(1);
    let (ready_probe_seen_tx, ready_probe_seen) = crossbeam_channel::bounded(1);
    device.clear_replies();
    device.on_tx_match("^reboot$", Box::new(|_| b"rebooting\r\n".to_vec()));
    let locked_prompt_device = device.clone();
    let arm_secret_block = arm_secret_block_once(&device);
    device.on_tx_match(
        "^$",
        Box::new(move |_| {
            if pause_secret_tx {
                locked_prompt_device.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
            } else {
                arm_secret_block();
            }
            b"locked console\r\n".to_vec()
        }),
    );
    // secret 寫入已排了 PauseBeforeSubmit 時無法再排 BlockForever，仍在回覆閉包裡扣住回顯；
    // 這類測試在扣住期間只操作 fake 裝置，不呼叫需要 actor 回覆的 RPC。
    let echo_release_in_submit = echo_release_rx.clone();
    let secret_pattern = format!("^{secret}$");
    device.on_tx_match(
        &secret_pattern,
        Box::new(move |_| {
            let _ = secret_seen_tx.try_send(());
            if pause_secret_tx {
                // 測試決定性（二）T3：刻意扣住回顯的 TX 宣告為 stall，不計入靜止判定。
                sw_pal::fakes::settle::stall_recv("issue311 扣住 console unlock 回顯", &echo_release_in_submit)
                    .expect("測試釋放分段 console unlock 回顯")
            } else {
                Vec::new()
            }
        }),
    );
    if !pause_secret_tx {
        spawn_secret_echo_release(device.clone(), echo_release_rx);
    }
    let prompt = prompt.to_string();
    device.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(move |line: &[u8]| {
            let text = String::from_utf8_lossy(line);
            let token = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .trim()
                .to_string();
            let _ = ready_probe_seen_tx.send(());
            format!("__READY__{token}\r\n{prompt}").into_bytes()
        }),
    );
    ControlledConsoleUnlockRig {
        service,
        device,
        secret_seen,
        echo_release,
        ready_probe_seen,
        _event: event,
        _log_dir: log_dir,
    }
}

fn build_console_unlock_recovery_rig() -> ConsoleUnlockRig {
    let event = event_rig();
    let log_dir = tempfile::tempdir().expect("agent log 目錄位於 TMPDIR");
    let log_path = log_dir.path().join("agent-log");
    let profile = format!(
        "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:/# '\n    console_unlock_env: SW_I311_UNLOCK\n    console_unlock_idle_s: 0.01\n    timeout_s: 2.0\ndefaults:\n  log_dir: '{}'\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n",
        log_path.display()
    );
    let env = Arc::new(FakeEnv::default());
    env.vars
        .lock()
        .unwrap()
        .insert("SW_I311_UNLOCK".into(), SECRET.into());
    let serial = FakeSerialBackend::new();
    let device = serial.add_device(REAL_A);
    device.on_tx_reply(b"\n", PROMPT.as_bytes());
    device.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line);
            let token = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .trim()
                .to_string();
            format!("__READY__{token}\r\n{PROMPT}").into_bytes()
        }),
    );
    let service = ServiceRig::build_with_env_serial_console_observers_clock_and_paths(
        RigSpec {
            yaml: profile,
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: 1,
            allowlist: None,
            wait_ready: vec!["COM0".into()],
        },
        env,
        serial as Arc<dyn SerialBackend>,
        vec![event.engine.clone()],
        event.service_clock(),
        RigPathStyle::Native,
    );
    assert!(service.svc.attach_engine(event.engine.clone()));

    let (secret_seen_tx, secret_seen) = crossbeam_channel::bounded(1);
    let (echo_release, echo_release_rx) = crossbeam_channel::bounded(1);
    device.clear_replies();
    device.on_tx_match("^reboot$", Box::new(|_| b"rebooting\r\n".to_vec()));
    let arm_secret_block = arm_secret_block_once(&device);
    device.on_tx_match(
        "^$",
        Box::new(move |_| {
            arm_secret_block();
            b"locked console\r\n".to_vec()
        }),
    );
    device.on_tx_match(
        SECRET,
        Box::new(move |_line| {
            let _ = secret_seen_tx.try_send(());
            Vec::new()
        }),
    );
    spawn_secret_echo_release(device.clone(), echo_release_rx);
    ConsoleUnlockRig {
        service,
        device,
        secret_seen,
        echo_release,
        _event: event,
        _log_dir: log_dir,
    }
}

fn set_event_rules(rig: &ServiceRig) {
    let masked = "*".repeat(SECRET.len());
    for (name, needle) in [("masked", masked), ("plaintext", SECRET.into())] {
        let rule = format!(
            r#"{{"schema_version":1,"owner":"o","name":"{name}","kind":"tool","selectors":["COM0"],"pattern":{{"kind":"contains","value":"{needle}"}},"handler":{{"exec":["true"]}}}}"#
        );
        assert_eq!(
            rig.call("event.rule_set", &rule).get("ok"),
            Some(&PyValue::Bool(true)),
            "安裝 {name} event rule"
        );
    }
}

fn start_log(rig: &ServiceRig) -> String {
    let log = rig.call("session.log_start", r#"{"selector":"COM0"}"#);
    assert_eq!(log.get("ok"), Some(&PyValue::Bool(true)), "{log:?}");
    log.get("log_path")
        .and_then(PyValue::as_str)
        .expect("log_path")
        .to_string()
}

/// issue 353 第 2 項：等 human console 收到 `marker` 至少 `count` 次。console 由 hub 執行緒非同步寫入，裝置 RX、
/// reader 與 hub 都依序處理；呼叫端選一個在受測回顯之後才出現的標記，收到它就代表回顯已送達 console。
/// 10 秒是安全網，不是判定依據。
fn wait_console_marker_count(
    console: &sw_pal::fakes::console::FakeConsoleRef,
    marker: &str,
    count: usize,
    label: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let text = String::from_utf8_lossy(&console.written()).into_owned();
        if text.matches(marker).count() >= count {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "等待逾時（10s）：{label}；console={text:?}"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn register_secret_echo(rig: &ServiceRig, secret: &str) -> Vec<PyValue> {
    let mut rows = Vec::new();
    support::wait_until("event observer 記錄 secret 回顯", || {
        let tail = rig.call("event.tail", r#"{"n":-1}"#);
        rows = match tail.get("entries") {
            Some(PyValue::List(rows)) => rows.clone(),
            other => panic!("event.tail entries: {other:?}"),
        };
        rows.iter().any(|row| {
            row.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                && row
                    .get("matched_text")
                    .and_then(PyValue::as_str)
                    .is_some_and(|text| {
                        text.contains(secret) || text.contains(&"*".repeat(secret.len()))
                    })
        })
    });
    rows
}

fn decode_wal_payloads(wal: &str) -> Vec<u8> {
    let mut decoded = Vec::new();
    for line in wal.lines() {
        let Some(start) = line.find("\"payload_b64\":\"") else {
            continue;
        };
        let encoded_start = start + "\"payload_b64\":\"".len();
        let Some(encoded_end) = line[encoded_start..].find('"') else {
            continue;
        };
        if let Ok(bytes) =
            a2b_base64_lenient(line[encoded_start..encoded_start + encoded_end].as_bytes())
        {
            decoded.extend_from_slice(&bytes);
        }
    }
    decoded
}

fn assert_secret_tx_meta(wal: &str) {
    let records = wal
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .filter(|row| {
            row.get("meta")
                .and_then(|meta| meta.get("event"))
                .and_then(PyValue::as_str)
                == Some("secret_tx")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        records.len(),
        1,
        "每次登入 secret TX 應有一筆 META：{records:?}"
    );
    let row = &records[0];
    let meta = match row.get("meta") {
        Some(PyValue::Dict(meta)) => meta,
        other => panic!("secret_tx meta: {other:?}"),
    };
    assert_eq!(meta.0.len(), 2, "META 不得包含 secret 以外資訊：{meta:?}");
    assert_eq!(
        meta.get("secret_len").and_then(PyValue::as_i64),
        Some(SECRET.len() as i64)
    );
    assert_eq!(row.get("dir").and_then(PyValue::as_str), Some("META"));
    assert_eq!(
        row.get("source").and_then(PyValue::as_str),
        Some("system:secret")
    );
    assert_eq!(row.get("payload_b64").and_then(PyValue::as_str), Some(""));
}

fn assert_echo_outputs_masked(
    rig: &LoginRig,
    log_path: &str,
    console: Option<&sw_pal::fakes::console::FakeConsoleRef>,
) {
    let wal_text = String::from_utf8(
        rig.service
            .wfs
            .contents(&rig.service.wal.wal_path())
            .expect("raw.wal.ndjson"),
    )
    .expect("WAL UTF-8");
    assert!(
        !wal_text.contains(SECRET),
        "WAL JSON 外洩 secret：{wal_text:?}"
    );
    assert_secret_tx_meta(&wal_text);
    let wal = String::from_utf8(decode_wal_payloads(&wal_text)).expect("WAL payload UTF-8");
    let mirror = String::from_utf8(
        rig.service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .expect("raw.mirror.log"),
    )
    .expect("mirror UTF-8");
    let agent_log = std::fs::read_to_string(Path::new(log_path)).expect("agent log");
    let console_text = console.map(|io| String::from_utf8_lossy(&io.written()).into_owned());
    let events = register_secret_echo(&rig.service, SECRET);

    let mut sinks = vec![
        ("WAL", wal.as_str()),
        ("mirror", mirror.as_str()),
        ("agent log", agent_log.as_str()),
    ];
    if let Some(text) = console_text.as_deref() {
        sinks.push(("human console", text));
    }
    for (sink, text) in sinks {
        assert!(!text.contains(SECRET), "{sink} 外洩 secret：{text:?}");
    }
    let matched_events = events
        .iter()
        .filter_map(|event| event.get("matched_text").and_then(PyValue::as_str))
        .filter(|text| text.contains(SECRET) || text.contains(&"*".repeat(SECRET.len())))
        .collect::<Vec<_>>();
    assert!(
        !matched_events.is_empty(),
        "event 未記錄 secret echo：{events:?}"
    );
    for matched in matched_events {
        assert!(
            !matched.contains(SECRET),
            "event matched_text 外洩：{matched:?}"
        );
        assert!(
            matched.contains(&"*".repeat(SECRET.len())),
            "event 未保留等長遮罩：{matched:?}"
        );
    }
    assert!(
        wal.contains(&"*".repeat(SECRET.len())),
        "WAL 未保留等長遮罩"
    );
    assert!(
        mirror.contains(&"*".repeat(SECRET.len())),
        "mirror 未保留等長遮罩"
    );
    assert!(
        agent_log.contains(&"*".repeat(SECRET.len())),
        "agent log 未保留等長遮罩"
    );
    if let Some(text) = console_text.as_deref() {
        assert!(
            text.contains(&"*".repeat(SECRET.len())),
            "human console 未保留等長遮罩"
        );
    }
}

fn set_event_rules_for_secret(rig: &ServiceRig, secret: &str, include_plaintext: bool) {
    let mut rules = vec![("masked", "*".repeat(secret.len()))];
    if include_plaintext {
        rules.push(("plaintext", secret.to_string()));
    }
    for (name, needle) in rules {
        let rule = format!(
            r#"{{"schema_version":1,"owner":"o","name":"{name}","kind":"tool","selectors":["COM0"],"pattern":{{"kind":"contains","value":"{needle}"}},"handler":{{"exec":["true"]}}}}"#
        );
        assert_eq!(
            rig.call("event.rule_set", &rule).get("ok"),
            Some(&PyValue::Bool(true)),
            "安裝 {name} event rule"
        );
    }
}

fn login_sentinel_console(rig: &ServiceRig) -> sw_pal::fakes::console::FakeConsoleRef {
    support::wait_until("登入期間 sentinel console 建立", || {
        rig.console
            .as_ref()
            .is_some_and(|console| !console.created().is_empty())
    });
    rig.console
        .as_ref()
        .expect("fake PTY console factory")
        .created()
        .into_iter()
        .next()
        .expect("登入期間 sentinel console")
        .1
}

/// 等 reader 讀完受控 RX，且讀到的內容已處理完（T1：讀走之後才發布、遮罩並寫到各出口）。
fn wait_controlled_rx(
    service: &ServiceRig,
    device: &sw_pal::fakes::serial::FakeDevice,
    expected_read: usize,
    label: &str,
) {
    support::wait_until_within(label, Duration::from_secs(2), || {
        device.rx_bytes_read() >= expected_read
    });
    service.clock.settle(label);
}

fn assert_no_followup_tx(
    device: &sw_pal::fakes::serial::FakeDevice,
    ready_probe_seen: &crossbeam_channel::Receiver<()>,
    tx_before: usize,
    phase: &str,
) {
    assert!(
        ready_probe_seen
            .recv_timeout(Duration::from_millis(100))
            .is_err(),
        "真正 prompt 前已送出 ready probe（phase={phase}）；tx={:?}",
        String::from_utf8_lossy(&device.tx_since(tx_before))
    );
    assert_eq!(
        device.tx_len(),
        tx_before,
        "真正 prompt 前不得有後續 TX（phase={phase}）；tx={:?}",
        String::from_utf8_lossy(&device.tx_since(tx_before))
    );
}

fn assert_ready_probe_seen(
    service: &ServiceRig,
    ready_probe_seen: &crossbeam_channel::Receiver<()>,
    phase: &str,
) {
    ready_probe_seen
        .recv_progress(Duration::from_secs(3))
        .unwrap_or_else(|error| {
            // 診斷（測試決定性（二）步驟 4）：附上 session 狀態、假時鐘與靜止判定尚未處理完的項目。
            let now = service.clock.mono_ns();
            panic!(
                "真正 prompt 後未送出 ready probe（phase={phase}）：{error}；session={:?}；clock_ns={now}；busy={:?}",
                service.session("COM0"),
                service.clock.settle_tracker().describe(now)
            )
        });
}

fn assert_secret_tx_meta_for(wal: &str, secret: &str) {
    let records = wal
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .filter(|row| {
            row.get("meta")
                .and_then(|meta| meta.get("event"))
                .and_then(PyValue::as_str)
                == Some("secret_tx")
        })
        .collect::<Vec<_>>();
    assert_eq!(records.len(), 1, "secret TX 應只有一筆 META：{records:?}");
    let meta = records[0]
        .get("meta")
        .and_then(|value| match value {
            PyValue::Dict(dict) => Some(dict),
            _ => None,
        })
        .expect("secret_tx meta");
    assert_eq!(meta.0.len(), 2, "META 不得包含 secret 以外資訊：{meta:?}");
    assert_eq!(
        meta.get("secret_len").and_then(PyValue::as_i64),
        Some(secret.len() as i64)
    );
    assert_eq!(
        records[0].get("dir").and_then(PyValue::as_str),
        Some("META")
    );
    assert_eq!(
        records[0].get("source").and_then(PyValue::as_str),
        Some("system:secret")
    );
    assert_eq!(
        records[0].get("payload_b64").and_then(PyValue::as_str),
        Some("")
    );
}

struct ControlledOutputBaseline {
    wal_json_len: usize,
    wal_payload_len: usize,
    mirror_len: usize,
    agent_log_len: usize,
    console_len: usize,
    event_count: usize,
}

fn controlled_output_baseline(
    service: &ServiceRig,
    log_path: &str,
    console: &sw_pal::fakes::console::FakeConsoleRef,
) -> ControlledOutputBaseline {
    let wal = String::from_utf8(
        service
            .wfs
            .contents(&service.wal.wal_path())
            .expect("raw.wal.ndjson"),
    )
    .expect("WAL UTF-8");
    let mirror = service
        .wfs
        .contents(&service.wal.mirror_path())
        .expect("raw.mirror.log");
    let agent_log = std::fs::read(Path::new(log_path)).expect("agent log");
    let event_tail = service.call("event.tail", r#"{"n":-1}"#);
    let event_count = match event_tail.get("entries") {
        Some(PyValue::List(rows)) => rows.len(),
        other => panic!("event.tail entries: {other:?}"),
    };
    ControlledOutputBaseline {
        wal_json_len: wal.len(),
        wal_payload_len: decode_wal_payloads(&wal).len(),
        mirror_len: mirror.len(),
        agent_log_len: agent_log.len(),
        console_len: console.written_len(),
        event_count,
    }
}

struct FakeClockDriver {
    stop: Arc<AtomicBool>,
    join: Option<std::thread::JoinHandle<()>>,
}

impl FakeClockDriver {
    fn start(service: &ServiceRig) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let clock = service.clock.clone();
        let manager = service.mgr.clone();
        let thread_stop = stop.clone();
        let join = std::thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                support::drive_clock_step("FakeClockDriver", &clock, &manager);
            }
        });
        Self {
            stop,
            join: Some(join),
        }
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            join.join().expect("停止測試時鐘推進器");
        }
    }
}

impl Drop for FakeClockDriver {
    fn drop(&mut self) {
        self.stop();
    }
}

fn wait_for_session_error(service: &ServiceRig, expected: &str, label: &str) {
    let seen = support::poll_until(Duration::from_secs(5), || {
        service.session("COM0").is_some_and(|session| {
            session.get("last_error").and_then(PyValue::as_str) == Some(expected)
        })
    });
    assert!(
        seen,
        "{label}: 未取得預期錯誤碼 {expected}; session={:?}",
        service.session("COM0")
    );
}

fn assert_no_secret_leak_since(
    service: &ServiceRig,
    log_path: &str,
    console: &sw_pal::fakes::console::FakeConsoleRef,
    secret: &str,
    baseline: &ControlledOutputBaseline,
) {
    let wal = String::from_utf8(
        service
            .wfs
            .contents(&service.wal.wal_path())
            .expect("raw.wal.ndjson"),
    )
    .expect("WAL UTF-8");
    let payload = decode_wal_payloads(&wal);
    let mirror = service
        .wfs
        .contents(&service.wal.mirror_path())
        .expect("raw.mirror.log");
    let agent_log = std::fs::read(Path::new(log_path)).expect("agent log");
    let console_bytes = console.written();
    for (sink, bytes) in [
        ("WAL JSON", &wal.as_bytes()[baseline.wal_json_len..]),
        ("WAL payload", &payload[baseline.wal_payload_len..]),
        ("mirror", &mirror[baseline.mirror_len..]),
        ("agent log", &agent_log[baseline.agent_log_len..]),
        ("human console", &console_bytes[baseline.console_len..]),
    ] {
        assert!(
            !bytes.windows(secret.len()).any(|window| window == secret.as_bytes()),
            "{sink} 在 secret TX 後新增明文，bytes={}",
            bytes.len()
        );
    }
    let event_tail = service.call("event.tail", r#"{"n":-1}"#);
    let rows = match event_tail.get("entries") {
        Some(PyValue::List(rows)) => rows,
        other => panic!("event.tail entries: {other:?}"),
    };
    for row in rows.iter().skip(baseline.event_count) {
        assert!(
            !format!("{row:?}").contains(secret),
            "event 在 secret TX 後新增明文 matched_text"
        );
    }
}

fn assert_controlled_outputs(
    service: &ServiceRig,
    log_path: &str,
    console: &sw_pal::fakes::console::FakeConsoleRef,
    secret: &str,
    echo_expected: bool,
    prompt_equals_secret: bool,
    baseline: &ControlledOutputBaseline,
) {
    // T1：讀出口之前先等最後一段 RX 處理完（human console 由 hub 執行緒非同步寫出）。
    service.clock.settle("檢查受控輸出之前");
    let wal_text = String::from_utf8(
        service
            .wfs
            .contents(&service.wal.wal_path())
            .expect("raw.wal.ndjson"),
    )
    .expect("WAL UTF-8");
    assert!(
        !wal_text.contains(secret),
        "WAL JSON 外洩 secret：{wal_text:?}"
    );
    assert_secret_tx_meta_for(&wal_text, secret);
    let wal_payload = String::from_utf8(decode_wal_payloads(&wal_text)).expect("WAL payload UTF-8");
    let mirror = String::from_utf8(
        service
            .wfs
            .contents(&service.wal.mirror_path())
            .expect("raw.mirror.log"),
    )
    .expect("mirror UTF-8");
    let agent_log = std::fs::read_to_string(Path::new(log_path)).expect("agent log");
    let console_text = String::from_utf8_lossy(&console.written()).into_owned();
    if echo_expected {
        // issue 353 第 2 項：reader 對同一段 RX 先同步交給 EventEngine 的 `feed_rx`（推入 matcher 佇列）與 agent log，
        // 之後才寫 human console；`match_recorded` 由 matcher 執行緒非同步產生。console 已出現遮罩時 matcher 可能還沒
        // 處理到該行，直接讀 `event.tail` 會只看到 `rule_loaded`。先等「matcher 已處理回顯行」這個明確事件（明文或遮罩
        // 規則任一命中都算），下面再照舊斷言 event 不得含明文且必須有等長遮罩。
        let _ = register_secret_echo(service, secret);
    }
    let tail = service.call("event.tail", r#"{"n":-1}"#);
    let rows = match tail.get("entries") {
        Some(PyValue::List(rows)) => rows,
        other => panic!("event.tail entries: {other:?}"),
    };
    let event_text = format!("{rows:?}");

    if prompt_equals_secret {
        // 相同 bytes 同時是 public prompt；比較 secret TX 後的新增輸出，要求兩個 prompt
        // 都位於 CRLF 後（fake DUT prompt 與 ready probe 回覆），排除換行前的 secret echo。
        let prompt_line = format!("\n{secret}");
        let outputs = [
            (
                "WAL payload",
                String::from_utf8_lossy(&wal_payload.as_bytes()[baseline.wal_payload_len..])
                    .into_owned(),
            ),
            (
                "mirror",
                String::from_utf8_lossy(&mirror.as_bytes()[baseline.mirror_len..]).into_owned(),
            ),
            (
                "agent log",
                String::from_utf8_lossy(&agent_log.as_bytes()[baseline.agent_log_len..])
                    .into_owned(),
            ),
            (
                "console",
                String::from_utf8_lossy(&console_text.as_bytes()[baseline.console_len..])
                    .into_owned(),
            ),
        ];
        for (sink, text) in outputs {
            let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
            assert_eq!(
                text.matches(secret).count(),
                2,
                "{sink} 應只有行終止符後 fake prompt 與 probe prompt 的同值 bytes：{text:?}"
            );
            assert_eq!(
                normalized.matches(&prompt_line).count(),
                2,
                "{sink} 的同值 prompt 必須位於行終止符後：{text:?}"
            );
        }
        assert!(
            !event_text.contains(secret),
            "event 外洩 secret：{event_text:?}"
        );
    } else {
        for (sink, text) in [
            ("WAL payload", wal_payload.as_str()),
            ("mirror", mirror.as_str()),
            ("agent log", agent_log.as_str()),
            ("console", console_text.as_str()),
            ("event", event_text.as_str()),
        ] {
            assert!(!text.contains(secret), "{sink} 外洩 secret：{text:?}");
        }
    }

    if echo_expected {
        let masked = "*".repeat(secret.len());
        for (sink, text) in [
            ("WAL payload", wal_payload.as_str()),
            ("mirror", mirror.as_str()),
            ("agent log", agent_log.as_str()),
            ("console", console_text.as_str()),
            ("event", event_text.as_str()),
        ] {
            assert!(text.contains(&masked), "{sink} 未保留等長遮罩：{text:?}");
        }
    } else if !prompt_equals_secret {
        assert!(
            !wal_payload.contains(&"*".repeat(secret.len())),
            "DUT 不回顯時 WAL 不應製造遮罩：{wal_payload:?}"
        );
    }
}

fn controlled_output_leaks(
    service: &ServiceRig,
    log_path: &str,
    console: &sw_pal::fakes::console::FakeConsoleRef,
    secret: &str,
) -> Vec<&'static str> {
    let wal_text = String::from_utf8(
        service
            .wfs
            .contents(&service.wal.wal_path())
            .expect("raw.wal.ndjson"),
    )
    .expect("WAL UTF-8");
    let wal_payload = String::from_utf8(decode_wal_payloads(&wal_text)).expect("WAL payload UTF-8");
    let mirror = service
        .wfs
        .contents(&service.wal.mirror_path())
        .expect("raw.mirror.log");
    let mirror = String::from_utf8_lossy(&mirror);
    let agent_log = std::fs::read_to_string(Path::new(log_path)).expect("agent log");
    let console_bytes = console.written();
    let console_text = String::from_utf8_lossy(&console_bytes);
    let event_text = format!("{:?}", service.call("event.tail", r#"{"n":-1}"#));
    [
        ("WAL JSON", wal_text.contains(secret)),
        ("WAL payload", wal_payload.contains(secret)),
        ("mirror", mirror.contains(secret)),
        ("agent log", agent_log.contains(secret)),
        ("console", console_text.contains(secret)),
        ("event", event_text.contains(secret)),
    ]
    .into_iter()
    .filter_map(|(sink, leaked)| leaked.then_some(sink))
    .collect()
}

struct UnblockFakeTxOnDrop(sw_pal::fakes::serial::FakeDevice);

impl Drop for UnblockFakeTxOnDrop {
    fn drop(&mut self) {
        self.0.release_pause();
        self.0.release_rx_reads();
    }
}

fn run_login_secret_echo_while_tx_report_is_pending(
    secret_tx_step: FakeWriteStep,
    expected_tx_suffix: &[u8],
    tx_result: &str,
) {
    let rig = build_controlled_login_rig_with_result(SECRET, PROMPT, secret_tx_step);
    let _unblock = UnblockFakeTxOnDrop(rig.device.clone());
    let log_path = start_log(&rig.service);
    let console = login_sentinel_console(&rig.service);
    set_event_rules_for_secret(&rig.service, SECRET, true);
    let baseline = controlled_output_baseline(&rig.service, &log_path, &console);

    let tx = rig.device.tx_since(0);
    assert!(
        tx.ends_with(expected_tx_suffix),
        "{tx_result} fake UART TX bytes 不符合受控部分提交；tx={tx:?}"
    );
    assert_eq!(
        rig.device.rx_bytes_pending(),
        2,
        "secret 提交前放入的 CRLF 必須留在 fake OS RX queue"
    );

    let read_before_echo = rig.device.rx_bytes_read();
    let echo = format!("{SECRET}\r\n").into_bytes();
    let queued = rig.device.rx_bytes_pending() + echo.len();
    rig.device.push_rx(&echo);
    rig.device.release_rx_reads();
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        read_before_echo + queued,
        "正式 RX reader 消耗提交前 CRLF 與受控 secret echo",
    );
    // 測試決定性（二）T1：reader 讀到之後，WAL、mirror、agent log 與 human console（hub 非同步寫出）要等處理完
    // 才檢查五個出口；刻意暫停的 secret TX 回報宣告為 stall（不計入），登入清理不會因此先發生。
    rig.service.settle();
    let state = rig.service.session("COM0").expect("登入中的 session");
    assert_eq!(
        state.get("state").and_then(PyValue::as_str),
        Some("ATTACHING"),
        "TX 結果仍暫停，五出口檢查必須發生在登入清理之前：{state:?}"
    );
    let leaks = controlled_output_leaks(&rig.service, &log_path, &console, SECRET);
    assert!(
        leaks.is_empty(),
        "{tx_result} TX 回報尚未結算，正式 reader 五個出口都不得收到 secret 明文；leaks={leaks:?}"
    );
    assert_controlled_outputs(
        &rig.service,
        &log_path,
        &console,
        SECRET,
        true,
        false,
        &baseline,
    );

    rig.device.release_pause();
    support::wait_until("部分／未知 secret TX 結束登入流程", || {
        rig.service
            .session("COM0")
            .and_then(|session| {
                session
                    .get("state")
                    .and_then(PyValue::as_str)
                    .map(str::to_string)
            })
            .is_some_and(|state| state != "ATTACHING")
    });
}

fn run_controlled_login_case(
    secret: &str,
    prompt: &str,
    first_rx: &[u8],
    second_rx: &[u8],
    echo_expected: bool,
) {
    let rig = build_controlled_login_rig(secret, prompt);
    let log_path = start_log(&rig.service);
    let console = login_sentinel_console(&rig.service);
    set_event_rules_for_secret(&rig.service, secret, secret != prompt);
    rig.echo_release
        .send(Vec::new())
        .expect("完成登入 secret TX 的 fake DUT barrier");
    let tx_before = rig.device.tx_len();
    let baseline = controlled_output_baseline(&rig.service, &log_path, &console);

    let read_before = rig.device.rx_bytes_read();
    rig.device.push_rx(first_rx);
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        read_before + first_rx.len(),
        "reader 收到第一段登入 RX",
    );
    assert_no_followup_tx(
        &rig.device,
        &rig.ready_probe_seen,
        tx_before,
        "第一段登入 RX",
    );

    if !second_rx.is_empty() {
        let read_before = rig.device.rx_bytes_read();
        rig.device.push_rx(second_rx);
        wait_controlled_rx(
            &rig.service,
            &rig.device,
            read_before + second_rx.len(),
            "reader 收到第二段登入 RX",
        );
        assert_no_followup_tx(
            &rig.device,
            &rig.ready_probe_seen,
            tx_before,
            "第二段登入 RX",
        );
    }

    let read_before = rig.device.rx_bytes_read();
    rig.device.push_rx(prompt.as_bytes());
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        read_before + prompt.len(),
        "reader 收到真正登入 prompt",
    );
    assert_ready_probe_seen(&rig.service, &rig.ready_probe_seen, "一般登入");
    rig.service.wait_state("COM0", "READY");
    assert_controlled_outputs(
        &rig.service,
        &log_path,
        &console,
        secret,
        echo_expected,
        secret == prompt,
        &baseline,
    );
}

fn run_controlled_console_unlock_case(
    secret: &str,
    prompt: &str,
    first_rx: &[u8],
    second_rx: &[u8],
    echo_expected: bool,
) {
    let rig = build_controlled_console_unlock_rig(secret, prompt);
    let log_path = start_log(&rig.service);
    let attach = rig
        .service
        .call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attach.get("ok"), Some(&PyValue::Bool(true)), "{attach:?}");
    let console = rig
        .service
        .console
        .as_ref()
        .expect("fake PTY console")
        .created()
        .into_iter()
        .last()
        .expect("human console 已建立")
        .1;
    set_event_rules_for_secret(&rig.service, secret, secret != prompt);

    let stop_clock = Arc::new(AtomicBool::new(false));
    let driver_clock = rig.service.clock.clone();
    let driver_manager = rig.service.mgr.clone();
    let driver_stop = stop_clock.clone();
    let clock_driver = std::thread::spawn(move || {
        while !driver_stop.load(Ordering::SeqCst) {
            support::drive_clock_step("issue311 時鐘驅動器", &driver_clock, &driver_manager);
        }
    });
    let reboot = rig.service.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"reboot","timeout_s":1.0}"#,
    );
    let secret_result = rig.secret_seen.recv_progress(Duration::from_secs(10));
    stop_clock.store(true, Ordering::SeqCst);
    clock_driver.join().expect("停止測試時鐘推進器");
    assert_eq!(reboot.get("ok"), Some(&PyValue::Bool(true)), "{reboot:?}");
    secret_result.unwrap_or_else(|error| {
        panic!(
            "reboot recovery 未送出受控 console unlock secret：{error}; tx={:?}; session={:?}",
            String::from_utf8_lossy(&rig.device.tx_since(0)),
            rig.service.session("COM0")
        )
    });
    rig.echo_release
        .send(Vec::new())
        .expect("完成 console unlock secret TX 的 fake DUT barrier");
    let tx_before = rig.device.tx_len();
    let baseline = controlled_output_baseline(&rig.service, &log_path, &console);

    let read_before = rig.device.rx_bytes_read();
    rig.device.push_rx(first_rx);
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        read_before + first_rx.len(),
        "reader 收到第一段 console RX",
    );
    assert_no_followup_tx(
        &rig.device,
        &rig.ready_probe_seen,
        tx_before,
        "第一段 console unlock RX",
    );

    if !second_rx.is_empty() {
        let read_before = rig.device.rx_bytes_read();
        rig.device.push_rx(second_rx);
        wait_controlled_rx(
            &rig.service,
            &rig.device,
            read_before + second_rx.len(),
            "reader 收到第二段 console RX",
        );
        assert_no_followup_tx(
            &rig.device,
            &rig.ready_probe_seen,
            tx_before,
            "第二段 console unlock RX",
        );
    }

    let read_before = rig.device.rx_bytes_read();
    rig.device.push_rx(prompt.as_bytes());
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        read_before + prompt.len(),
        "reader 收到真正 console prompt",
    );
    assert_ready_probe_seen(&rig.service, &rig.ready_probe_seen, "console unlock");
    support::wait_until("console unlock recovery 完成", || {
        rig.service
            .session("COM0")
            .and_then(|session| {
                session
                    .get("state")
                    .and_then(PyValue::as_str)
                    .map(str::to_string)
            })
            .as_deref()
            == Some("READY")
    });
    assert_controlled_outputs(
        &rig.service,
        &log_path,
        &console,
        secret,
        echo_expected,
        secret == prompt,
        &baseline,
    );
}

#[test]
fn issue311_login_secret_equals_prompt_without_echo_waits_for_line_boundary() {
    const SECRET: &str = "# ";
    let rig = build_controlled_login_rig(SECRET, SECRET);
    let log_path = start_log(&rig.service);
    let console = login_sentinel_console(&rig.service);
    set_event_rules_for_secret(&rig.service, SECRET, true);
    let baseline = controlled_output_baseline(&rig.service, &log_path, &console);

    rig.echo_release.send(Vec::new()).expect("DUT 不回顯 secret");
    let read_before = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\n");
    wait_controlled_rx(&rig.service,&rig.device, read_before + 2, "等於 prompt 的 secret 前行終止符");
    let read_before = rig.device.rx_bytes_read();
    rig.device.push_rx(SECRET.as_bytes());
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        read_before + SECRET.len(),
        "不回顯 secret 時的同值 prompt",
    );

    let mut clock_driver = FakeClockDriver::start(&rig.service);
    wait_for_session_error(
        &rig.service,
        "SHELL_PROMPT_TIMEOUT",
        "等於 prompt 的 secret 應 fail-safe 逾時",
    );
    clock_driver.stop();
    assert_no_secret_leak_since(&rig.service, &log_path, &console, SECRET, &baseline);
}

#[test]
fn issue311_login_prompt_prefix_secret_echo_does_not_advance_early() {
    run_controlled_login_case("# secret", "# ", b"# ", b"secret\r\n", true);
}

#[test]
fn issue311_login_split_secret_echo_is_masked_until_line_end() {
    run_controlled_login_case(SECRET, PROMPT, b"i311", b"secret\r\n", true);
}

#[test]
fn issue311_login_prompt_after_line_boundary_without_echo_is_visible() {
    run_controlled_login_case(SECRET, PROMPT, b"\r\n", b"", false);
}

#[test]
fn issue311_console_unlock_secret_equals_prompt_without_echo_waits_for_line_boundary() {
    const SECRET: &str = "# ";
    let rig = build_controlled_console_unlock_rig(SECRET, SECRET);
    let log_path = start_log(&rig.service);
    let attach = rig
        .service
        .call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attach.get("ok"), Some(&PyValue::Bool(true)), "{attach:?}");
    let console = rig
        .service
        .console
        .as_ref()
        .expect("fake PTY console")
        .created()
        .into_iter()
        .last()
        .expect("human console 已建立")
        .1;
    set_event_rules_for_secret(&rig.service, SECRET, true);

    let mut clock_driver = FakeClockDriver::start(&rig.service);
    let reboot = rig.service.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"reboot","timeout_s":1.0}"#,
    );
    assert_eq!(reboot.get("ok"), Some(&PyValue::Bool(true)), "{reboot:?}");
    rig.secret_seen
        .recv_progress(Duration::from_secs(10))
        .expect("console unlock secret 已送出");
    let baseline = controlled_output_baseline(&rig.service, &log_path, &console);
    rig.echo_release
        .send(b"\r\n# ".to_vec())
        .expect("DUT 不回顯 secret，只回傳同值 prompt");
    wait_for_session_error(
        &rig.service,
        "CONSOLE_UNLOCK_PROMPT_TIMEOUT",
        "等於 prompt 的 console unlock secret 應 fail-safe 逾時",
    );
    clock_driver.stop();
    assert_no_secret_leak_since(&rig.service, &log_path, &console, SECRET, &baseline);
}

#[test]
fn issue311_console_unlock_prompt_prefix_secret_echo_does_not_advance_early() {
    run_controlled_console_unlock_case("# secret", "# ", b"# ", b"secret\r\n", true);
}

#[test]
fn issue311_console_unlock_split_secret_echo_is_masked_until_line_end() {
    run_controlled_console_unlock_case(SECRET, PROMPT, b"i311", b"secret\r\n", true);
}

#[test]
fn issue311_console_unlock_prompt_after_line_boundary_without_echo_is_visible() {
    run_controlled_console_unlock_case(SECRET, PROMPT, b"\r\n", b"", false);
}

#[test]
fn issue311_login_newline_before_secret_submit_does_not_end_echo_guard() {
    const SECRET: &str = "# secret";
    const PROMPT: &str = "# ";
    let rig = build_controlled_login_rig_with_pause(SECRET, PROMPT, true);
    let log_path = start_log(&rig.service);
    let console = login_sentinel_console(&rig.service);
    set_event_rules_for_secret(&rig.service, SECRET, true);
    let baseline = controlled_output_baseline(&rig.service, &log_path, &console);

    let tx_before_secret = rig.device.tx_len();
    let read_before = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\n");
    wait_controlled_rx(&rig.service,&rig.device, read_before + 2, "登入 secret 提交前的行終止符");
    assert_eq!(
        rig.device.tx_len(),
        tx_before_secret,
        "secret 尚未提交時不得有後續 TX"
    );

    rig.device.release_pause();
    rig.secret_seen
        .recv_progress(Duration::from_secs(3))
        .expect("secret 已越過 OS 提交點");
    let tx_before_echo = tx_before_secret + SECRET.len() + 1;
    let echo = b"# secret\r\n";
    let read_before = rig.device.rx_bytes_read();
    rig.echo_release
        .send(echo.to_vec())
        .expect("送出登入 secret echo");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        read_before + echo.len(),
        "reader 收到登入 secret echo",
    );
    let _ = register_secret_echo(&rig.service, SECRET);
    let leaks = controlled_output_leaks(&rig.service, &log_path, &console, SECRET);
    let early_probe = rig
        .ready_probe_seen
        .recv_timeout(Duration::from_millis(100))
        .is_ok();
    let early_tx = rig.device.tx_len();

    let prompt = PROMPT.as_bytes();
    let read_before = rig.device.rx_bytes_read();
    rig.device.push_rx(prompt);
    wait_controlled_rx(&rig.service,&rig.device, read_before + prompt.len(), "真正登入 prompt");
    if !early_probe {
        assert_ready_probe_seen(&rig.service, &rig.ready_probe_seen, "一般登入真實 prompt");
    }
    rig.service.wait_state("COM0", "READY");
    assert_controlled_outputs(
        &rig.service,
        &log_path,
        &console,
        SECRET,
        true,
        false,
        &baseline,
    );
    assert!(
        !early_probe && early_tx == tx_before_echo && leaks.is_empty(),
        "提交前換行後的 secret echo 必須保持遮罩，且真 prompt 前零後續 TX；early_probe={early_probe}; tx={:?}; leaks={leaks:?}",
        String::from_utf8_lossy(&rig.device.tx_since(tx_before_echo))
    );
}

#[test]
fn issue311_login_echo_is_masked_when_crlf_is_buffered_at_secret_submit() {
    const SECRET: &str = "# secret";
    const PROMPT: &str = "# ";
    let rig = build_controlled_login_rig_with_pause(SECRET, PROMPT, true);
    let log_path = start_log(&rig.service);
    let console = login_sentinel_console(&rig.service);
    set_event_rules_for_secret(&rig.service, SECRET, true);
    let baseline = controlled_output_baseline(&rig.service, &log_path, &console);

    let device = rig.device.clone();
    let crlf_buffered = Arc::new(AtomicBool::new(false));
    let crlf_buffered_in_submit = crlf_buffered.clone();
    rig.device.on_os_submit(Box::new(move || {
        if !crlf_buffered_in_submit.swap(true, Ordering::SeqCst) {
            device.push_rx(b"\r\n");
        }
    }));
    let read_before = rig.device.rx_bytes_read();
    rig.device.hold_rx_reads();
    rig.device.release_pause();
    rig.secret_seen
        .recv_progress(Duration::from_secs(3))
        .expect("secret TX 已抵達 fake OS submit，CRLF 先前已放入 RX buffer");
    assert_eq!(
        rig.device.rx_bytes_read(),
        read_before,
        "secret submit 時，OS RX buffer 中的 CRLF 尚未被 reader 讀取"
    );
    assert_eq!(
        rig.device.rx_bytes_pending(),
        2,
        "secret submit 時，CRLF 必須仍留在 fake OS RX buffer"
    );
    rig.device.release_rx_reads();
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        read_before + 2,
        "reader 在 secret submit 後才消耗已緩衝 CRLF",
    );
    let secret_echo = b"# secret\r\n";
    rig.echo_release
        .send(secret_echo.to_vec())
        .expect("釋放受控 secret echo");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        read_before + 2 + secret_echo.len(),
        "reader 消耗 submit 前已緩衝的 CRLF 與 secret echo",
    );
    let leaks = controlled_output_leaks(&rig.service, &log_path, &console, SECRET);
    assert!(
        leaks.is_empty(),
        "OS submit 前已緩衝的 CRLF 不得讓 secret echo 明文發布：{leaks:?}"
    );

    let prompt_before = rig.device.rx_bytes_read();
    rig.device.push_rx(PROMPT.as_bytes());
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        prompt_before + PROMPT.len(),
        "reader 收到真正登入 prompt",
    );
    assert_ready_probe_seen(&rig.service, &rig.ready_probe_seen, "CRLF buffer 交錯登入");
    rig.service.wait_state("COM0", "READY");
    assert_no_secret_leak_since(&rig.service, &log_path, &console, SECRET, &baseline);
    assert_controlled_outputs(
        &rig.service,
        &log_path,
        &console,
        SECRET,
        true,
        false,
        &baseline,
    );
}

#[test]
fn issue311_login_partial_secret_tx_masks_echo_before_login_cleanup() {
    run_login_secret_echo_while_tx_report_is_pending(
        FakeWriteStep::AcceptThenErrorPause(
            SECRET.len(),
            sw_pal::traits::PalError::io(5, "受控部分 TX"),
        ),
        SECRET.as_bytes(),
        "partial",
    );
}

#[test]
fn issue311_login_unknown_secret_tx_masks_echo_before_login_cleanup() {
    run_login_secret_echo_while_tx_report_is_pending(
        FakeWriteStep::UnknownPauseAfterSubmit {
            confirmed: 1,
            submitted: SECRET.len(),
            error: sw_pal::traits::PalError::io(5, "受控未知 TX"),
        },
        SECRET.as_bytes(),
        "unknown",
    );
}

#[test]
fn issue311_console_unlock_newline_before_secret_submit_does_not_end_echo_guard() {
    const SECRET: &str = "# secret";
    const PROMPT: &str = "# ";
    let rig = build_controlled_console_unlock_rig_with_pause(SECRET, PROMPT, true);
    let log_path = start_log(&rig.service);
    let attach = rig
        .service
        .call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attach.get("ok"), Some(&PyValue::Bool(true)), "{attach:?}");
    let console = rig
        .service
        .console
        .as_ref()
        .expect("fake PTY console")
        .created()
        .into_iter()
        .last()
        .expect("human console 已建立")
        .1;
    set_event_rules_for_secret(&rig.service, SECRET, true);

    let stop_clock = Arc::new(AtomicBool::new(false));
    let driver_clock = rig.service.clock.clone();
    let driver_manager = rig.service.mgr.clone();
    let driver_stop = stop_clock.clone();
    let clock_driver = std::thread::spawn(move || {
        while !driver_stop.load(Ordering::SeqCst) {
            support::drive_clock_step("issue311 時鐘驅動器", &driver_clock, &driver_manager);
        }
    });
    let rpc_service = rig.service.svc.clone();
    let (reboot_tx, reboot_rx) = crossbeam_channel::bounded(1);
    let reboot_thread = std::thread::spawn(move || {
        let params =
            match sw_proto::pyjson::loads(r#"{"selector":"COM0","cmd":"reboot","timeout_s":1.0}"#)
                .expect("reboot 參數")
            {
                PyValue::Dict(params) => params,
                other => panic!("reboot 參數必須是物件：{other:?}"),
            };
        let ok = rpc_service
            .rpc("command.submit", &params)
            .map(|reply| reply.get("ok") == Some(&PyValue::Bool(true)))
            .unwrap_or(false);
        let _ = reboot_tx.send(ok);
    });
    let paused = rig.device.wait_paused(Duration::from_secs(10));
    if !paused {
        stop_clock.store(true, Ordering::SeqCst);
        clock_driver.join().expect("停止測試時鐘推進器");
        panic!("console unlock secret TX 未停在 OS 提交前");
    }
    let baseline = controlled_output_baseline(&rig.service, &log_path, &console);
    let tx_before_secret = rig.device.tx_len();
    let read_before = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\n");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        read_before + 2,
        "console unlock secret 提交前的行終止符",
    );
    assert_eq!(
        rig.device.tx_len(),
        tx_before_secret,
        "console unlock secret 尚未提交時不得有後續 TX"
    );

    rig.device.release_pause();
    rig.secret_seen
        .recv_progress(Duration::from_secs(3))
        .expect("console unlock secret 已越過 OS 提交點");
    let tx_before_echo = tx_before_secret + SECRET.len() + 1;
    let echo = b"# secret\r\n";
    let read_before = rig.device.rx_bytes_read();
    rig.echo_release
        .send(echo.to_vec())
        .expect("送出 console unlock secret echo");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        read_before + echo.len(),
        "reader 收到 console unlock secret echo",
    );
    let _ = register_secret_echo(&rig.service, SECRET);
    let leaks = controlled_output_leaks(&rig.service, &log_path, &console, SECRET);
    let early_probe = rig
        .ready_probe_seen
        .recv_timeout(Duration::from_millis(100))
        .is_ok();
    let early_tx = rig.device.tx_len();

    let prompt = PROMPT.as_bytes();
    let read_before = rig.device.rx_bytes_read();
    rig.device.push_rx(prompt);
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        read_before + prompt.len(),
        "真正 console unlock prompt",
    );
    if !early_probe {
        assert_ready_probe_seen(&rig.service, &rig.ready_probe_seen, "console unlock 真實 prompt");
    }
    support::wait_until("console unlock 回到 READY", || {
        rig.service
            .session("COM0")
            .and_then(|session| {
                session
                    .get("state")
                    .and_then(PyValue::as_str)
                    .map(str::to_string)
            })
            .as_deref()
            == Some("READY")
    });
    let reboot_ok = reboot_rx
        .recv_progress(Duration::from_secs(10))
        .unwrap_or(false);
    reboot_thread.join().expect("完成 reboot RPC");
    stop_clock.store(true, Ordering::SeqCst);
    clock_driver.join().expect("停止測試時鐘推進器");
    assert!(reboot_ok, "reboot recovery command 應正常完成");
    assert_controlled_outputs(
        &rig.service,
        &log_path,
        &console,
        SECRET,
        true,
        false,
        &baseline,
    );
    assert!(
        !early_probe && early_tx == tx_before_echo && leaks.is_empty(),
        "提交前換行後的 console unlock secret echo 必須保持遮罩，且真 prompt 前零後續 TX；early_probe={early_probe}; tx={:?}; leaks={leaks:?}",
        String::from_utf8_lossy(&rig.device.tx_since(tx_before_echo))
    );
}

#[test]
fn issue311_login_echo_is_masked_at_rpc_and_every_rx_exit() {
    let rig = build_login_rig(false);
    let log_path = start_log(&rig.service);
    set_event_rules(&rig.service);

    rig.echo_release
        .send(format!("{SECRET}\r\n{PROMPT}").into_bytes())
        .expect("釋放一般密碼 echo");
    rig.service.wait_state("COM0", "READY");
    assert_echo_outputs_masked(&rig, &log_path, None);

    // 守衛解除後，相同字串屬普通 RX，必須原樣寫入。
    let before = rig.service.wal.current_seq();
    rig.device.push_rx(SECRET.as_bytes());
    support::wait_until("守衛外 RX 寫入 WAL", || {
        rig.service.wal.current_seq() > before
    });
    let wal = rig
        .service
        .wfs
        .contents(&rig.service.wal.wal_path())
        .unwrap();
    let wal_text = String::from_utf8(wal).unwrap();
    let decoded = decode_wal_payloads(&wal_text);
    assert!(decoded
        .windows(SECRET.len())
        .any(|window| window == SECRET.as_bytes()));
}

/// issue 353 第 2 項回歸：fake DUT 扣住 secret 回顯期間，secret 寫入不得持有 session 的 TX Fence 鎖，扣住期間
/// 假時間不前進，`session.log_start` 照常回覆。舊寫法在 Fence 鎖內的回覆閉包等放行，第一個等待必然逾時。
#[test]
fn issue353_secret_echo_hold_is_outside_tx_fence() {
    let rig = build_login_rig(false);
    let fence = rig
        .service
        .mgr
        .fence_for_test("COM0")
        .expect("COM0 的 TX Fence");
    // 其他執行緒可能短暫持有 Fence，所以用安全網等待；扣住若在 Fence 鎖內，鎖會一直被占用到放行為止。
    support::wait_until("扣住 secret 回顯期間可取得 TX Fence 鎖", || {
        fence.try_with(|_| ()).is_some()
    });
    rig.device.wait_blocked();
    // 上面那次可能早於阻塞開始；secret 寫入確定停在 Fence 外之後再確認一次，證明「扣住期間」Fence 可取得。
    support::wait_until("secret 寫入阻塞期間可取得 TX Fence 鎖", || {
        fence.try_with(|_| ()).is_some()
    });
    let frozen_at = rig.service.clock.mono_ns();
    let log_path = start_log(&rig.service);
    assert_eq!(
        rig.service.clock.mono_ns(),
        frozen_at,
        "扣住 secret 回顯期間假時間不得前進（登入期限必須停住）"
    );
    let state = rig.service.session("COM0").expect("登入中的 session");
    assert_eq!(
        state.get("state").and_then(PyValue::as_str),
        Some("ATTACHING"),
        "log_start 回覆時 secret 寫入仍被扣住，登入尚未結束：{state:?}"
    );
    set_event_rules(&rig.service);

    rig.echo_release
        .send(format!("{SECRET}\r\n{PROMPT}").into_bytes())
        .expect("釋放 secret 回顯");
    rig.service.wait_state("COM0", "READY");
    assert_echo_outputs_masked(&rig, &log_path, None);
}

#[test]
fn issue311_console_unlock_echo_is_masked_in_last_error_detail() {
    let rig = build_login_rig(true);
    let log_path = start_log(&rig.service);
    set_event_rules(&rig.service);

    rig.echo_release
        .send(format!("{SECRET}\r\nlogin: \r\n{PROMPT}").into_bytes())
        .expect("釋放 console unlock echo");
    support::wait_until("console unlock attach 結算", || {
        rig.service
            .session("COM0")
            .and_then(|session| {
                session
                    .get("state")
                    .and_then(PyValue::as_str)
                    .map(str::to_string)
            })
            .is_some_and(|state| state != "ATTACHING")
    });
    let session = rig.service.session("COM0").expect("session");
    assert_eq!(
        session.get("last_error").and_then(PyValue::as_str),
        Some("LOGIN_REQUIRED"),
        "state={:?}; last_error={:?}",
        session.get("state"),
        session.get("last_error")
    );
    let detail = session
        .get("last_error_detail")
        .and_then(PyValue::as_str)
        .unwrap_or_default();
    assert!(
        !detail.contains(SECRET),
        "last_error_detail 外洩 secret：{detail:?}"
    );
    assert!(
        detail.contains(&"*".repeat(SECRET.len())),
        "last_error_detail 沒有包含實際回顯的等長遮罩：{detail:?}"
    );
    assert_echo_outputs_masked(&rig, &log_path, None);
}

#[test]
fn issue311_login_prompt_prefix_overlapping_secret_does_not_timeout() {
    let rig = build_prompt_prefix_overlap_rig(false);
    let log_path = start_log(&rig.service);
    let console = login_sentinel_console(&rig.service);
    const SECRET: &str = "# secret";
    set_event_rules_for_secret(&rig.service, SECRET, true);
    let baseline = controlled_output_baseline(&rig.service, &log_path, &console);
    let mut clock_driver = FakeClockDriver::start(&rig.service);
    rig.echo_release
        .send(b"\r\n# ".to_vec())
        .expect("DUT 不回顯 secret，只回傳以 secret 開頭的 prompt");
    wait_for_session_error(
        &rig.service,
        "SHELL_PROMPT_TIMEOUT",
        "secret 以 prompt 開頭且 DUT 不回顯時應 fail-safe 逾時",
    );
    clock_driver.stop();
    assert_no_secret_leak_since(&rig.service, &log_path, &console, SECRET, &baseline);
}

#[test]
fn issue311_console_unlock_prompt_prefix_overlapping_secret_does_not_timeout() {
    const SECRET: &str = "# secret";
    const PROMPT: &str = "# ";
    let rig = build_controlled_console_unlock_rig(SECRET, PROMPT);
    let log_path = start_log(&rig.service);
    let attach = rig
        .service
        .call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attach.get("ok"), Some(&PyValue::Bool(true)), "{attach:?}");
    let console = rig
        .service
        .console
        .as_ref()
        .expect("fake PTY console")
        .created()
        .into_iter()
        .last()
        .expect("human console 已建立")
        .1;
    set_event_rules_for_secret(&rig.service, SECRET, true);
    let mut clock_driver = FakeClockDriver::start(&rig.service);
    let reboot = rig.service.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"reboot","timeout_s":1.0}"#,
    );
    assert_eq!(reboot.get("ok"), Some(&PyValue::Bool(true)), "{reboot:?}");
    rig.secret_seen
        .recv_progress(Duration::from_secs(10))
        .expect("console unlock secret 已送出");
    let baseline = controlled_output_baseline(&rig.service, &log_path, &console);
    rig.echo_release
        .send(b"\r\n# ".to_vec())
        .expect("DUT 不回顯 secret，只回傳以 secret 開頭的 console prompt");
    wait_for_session_error(
        &rig.service,
        "CONSOLE_UNLOCK_PROMPT_TIMEOUT",
        "secret 以 console prompt 開頭且 DUT 不回顯時應 fail-safe 逾時",
    );
    clock_driver.stop();
    assert_no_secret_leak_since(&rig.service, &log_path, &console, SECRET, &baseline);
}

#[test]
fn issue311_console_unlock_echo_is_masked_in_human_console() {
    let rig = build_console_unlock_recovery_rig();
    let log_path = start_log(&rig.service);
    let attach = rig
        .service
        .call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attach.get("ok"), Some(&PyValue::Bool(true)), "{attach:?}");
    let console = rig
        .service
        .console
        .as_ref()
        .expect("fake PTY console")
        .created()
        .into_iter()
        .last()
        .expect("human console 已建立")
        .1;
    set_event_rules(&rig.service);

    let stop_clock = Arc::new(AtomicBool::new(false));
    let driver_clock = rig.service.clock.clone();
    let driver_manager = rig.service.mgr.clone();
    let driver_stop = stop_clock.clone();
    let clock_driver = std::thread::spawn(move || {
        while !driver_stop.load(Ordering::SeqCst) {
            support::drive_clock_step("issue311 時鐘驅動器", &driver_clock, &driver_manager);
        }
    });
    let reboot = rig.service.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"reboot","timeout_s":1.0}"#,
    );
    let secret_result = rig.secret_seen.recv_progress(Duration::from_secs(10));
    stop_clock.store(true, Ordering::SeqCst);
    clock_driver.join().expect("停止測試時鐘推進器");
    assert_eq!(reboot.get("ok"), Some(&PyValue::Bool(true)), "{reboot:?}");
    secret_result.unwrap_or_else(|error| {
        panic!(
            "reboot recovery 未送出 console unlock secret：{error}; tx_bytes={}; session={:?}",
            rig.device.tx_since(0).len(),
            rig.service.session("COM0")
        )
    });
    rig.echo_release
        .send(format!("{SECRET}\r\nlocked console\r\n").into_bytes())
        .expect("釋放 human console unlock echo");

    // issue 353 第 2 項：human console 由 hub 執行緒非同步寫入（reader：WAL → observer → RX 視窗 → hub 佇列），下面等到
    // event 記錄回顯時 console 可能還沒收到（v0.5.1 加壓紀錄：console 只有 "rebooting\r\nlocked console\r\n"）。
    // secret 之前 DUT 只對空行辨識回過 1 行 `locked console`，回顯之後緊接第 2 行；裝置 RX、reader 與 hub 都依序處理，
    // console 收到第 2 行就代表回顯本身已送達 console，reader 也已處理完回顯（WAL、mirror、agent log 已寫入）。
    // 這個條件不看回顯是否遮罩，下面照舊逐一斷言。
    wait_console_marker_count(
        &console,
        "locked console\r\n",
        2,
        "human console 收到回顯之後的 locked console",
    );
    let mut rows = Vec::new();
    support::wait_until("console unlock event 記錄回顯", || {
        let tail = rig.service.call("event.tail", r#"{"n":-1}"#);
        rows = match tail.get("entries") {
            Some(PyValue::List(rows)) => rows.clone(),
            other => panic!("event.tail entries: {other:?}"),
        };
        rows.iter().any(|row| {
            row.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                && row
                    .get("matched_text")
                    .and_then(PyValue::as_str)
                    .is_some_and(|text| {
                        text.contains(SECRET) || text.contains(&"*".repeat(SECRET.len()))
                    })
        })
    });
    let wal_text = String::from_utf8(
        rig.service
            .wfs
            .contents(&rig.service.wal.wal_path())
            .unwrap(),
    )
    .unwrap();
    assert!(
        !wal_text.contains(SECRET),
        "WAL JSON 外洩 secret：{wal_text:?}"
    );
    assert_secret_tx_meta(&wal_text);
    let wal = String::from_utf8(decode_wal_payloads(&wal_text)).unwrap();
    let mirror = String::from_utf8(
        rig.service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .unwrap(),
    )
    .unwrap();
    let agent_log = std::fs::read_to_string(Path::new(&log_path)).expect("agent log");
    let console_text = String::from_utf8_lossy(&console.written()).into_owned();
    for (sink, text) in [
        ("WAL", wal.as_str()),
        ("mirror", mirror.as_str()),
        ("agent log", agent_log.as_str()),
        ("human console", console_text.as_str()),
    ] {
        assert!(!text.contains(SECRET), "{sink} 外洩 secret：{text:?}");
        assert!(
            text.contains(&"*".repeat(SECRET.len())),
            "{sink} 未保留等長遮罩：{text:?}"
        );
    }
    let matched_events = rows
        .iter()
        .filter_map(|event| event.get("matched_text").and_then(PyValue::as_str))
        .filter(|text| text.contains(SECRET) || text.contains(&"*".repeat(SECRET.len())))
        .collect::<Vec<_>>();
    assert!(
        !matched_events.is_empty(),
        "event 未記錄 console unlock echo：{rows:?}"
    );
    for matched in matched_events {
        assert!(
            !matched.contains(SECRET),
            "event matched_text 外洩：{matched:?}"
        );
        assert!(
            matched.contains(&"*".repeat(SECRET.len())),
            "event 未保留等長遮罩：{matched:?}"
        );
    }
}

#[test]
fn issue311_secret_split_across_one_byte_rx_chunks_is_masked() {
    let rig = build_login_rig(false);
    let log_path = start_log(&rig.service);
    set_event_rules(&rig.service);

    // ServiceRig 的 FakeClock 為非 threaded 模式：登入 FSM 送出密碼後等待 prompt 的 regex 等待，在沒有 RX 的
    // 空檔每約 5 ms 實時自行推進 10 ms，2 s 的登入期限約 1 s 實時就耗盡。測試逐 byte 送 echo 並等待每個 byte 的
    // 同步點，主機忙時累積的實時延遲被換成假時間，登入在 echo 送完前逾時，窗口結束使後續 byte 以明文落 WAL
    //（逐 byte 停頓 150 ms／400 ms 決定性重現：該 byte 的 RX WAL row 為明文）。
    // 自行推進每片都先取 `FakeClock::sleeps` 鎖，逐 byte 迴圈期間由測試持有
    // 該鎖凍結自行推進，送完 secret echo 才解凍，讓假時間只隨 DUT 回應前進；判準不變。
    // 密碼 TX 仍卡在 fake DUT（等 echo 釋放）時就凍結：登入的 prompt 等待在寫入完成後才開始，不會錯過起點。
    // 持鎖期間不得有其他執行緒需要此 FakeClock 的 sleep：reader 只在 Data(0)／EOF 時 sleep（fake 不會發生），
    // EventEngine 使用另一個 FakeClock。
    let frozen_clock = rig
        .service
        .clock
        .sleeps
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    rig.echo_release
        .send(Vec::new())
        .expect("先釋放 fake DUT 寫入");
    let mut read_bytes = rig.device.rx_bytes_read();
    let rx_payloads = || {
        let wal = rig
            .service
            .wfs
            .contents(&rig.service.wal.wal_path())
            .expect("raw.wal.ndjson");
        String::from_utf8_lossy(&wal)
            .lines()
            .filter_map(|line| sw_proto::pyjson::loads(line).ok())
            .filter(|row| {
                row.get("dir").and_then(PyValue::as_str) == Some("RX")
                    && row.get("source").and_then(PyValue::as_str) == Some("device")
            })
            .map(|row| {
                let encoded = row
                    .get("payload_b64")
                    .and_then(PyValue::as_str)
                    .expect("RX payload_b64");
                a2b_base64_lenient(encoded.as_bytes()).expect("RX payload base64")
            })
            .collect::<Vec<_>>()
    };
    let rx_rows_before_secret = rx_payloads().len();
    for (index, byte) in SECRET.as_bytes().iter().enumerate() {
        // 只有在 fake reader 確認消耗前一 byte 後才送下一 byte，確定每次 SerialReader::read 都只收到一 byte。
        rig.device.push_rx(&[*byte]);
        let expected = read_bytes + 1;
        support::wait_until("reader 確認消耗一個 secret byte", || {
            rig.device.rx_bytes_read() >= expected
        });
        assert_eq!(
            rig.device.rx_bytes_read(),
            expected,
            "下一個 secret byte 送出前，reader 必須恰好消耗一 byte"
        );
        read_bytes = expected;
        // fake 讀取計數在 `read()` 交出 bytes 時就遞增，reader 隨後才遮罩並寫 WAL；主機忙時直接檢查會早於
        // WAL append（rc.2 Linux 重現 row 4≠5）。改等這次 read 的 WAL row 寫出後再檢查；下一 byte 仍在檢查後才送，
        // 若遮罩 row 被併到後一筆 RX，此處等不到而判失敗，判準不變。
        support::wait_until("reader 為這次一 byte read 寫出 RX WAL row", || {
            rx_payloads().len() >= rx_rows_before_secret + index + 1
        });
        let rows = rx_payloads();
        assert_eq!(
            rows.len(),
            rx_rows_before_secret + index + 1,
            "每次實體 RX read 都要先寫出自己的遮罩 WAL row；不得把前綴併到後一筆 RX"
        );
        assert_eq!(
            rows.last().map(Vec::as_slice),
            Some(b"*".as_slice()),
            "未決的 secret 前綴只能以遮罩內容對應此 RX row"
        );
    }
    drop(frozen_clock);
    rig.device.push_rx(format!("\r\n{PROMPT}").as_bytes());
    rig.service.wait_state("COM0", "READY");
    assert_echo_outputs_masked(&rig, &log_path, None);
}

const ISSUE312_HUMAN_SECRET: &str = "manual-password-312";

struct Issue312HumanRig {
    service: ServiceRig,
    device: sw_pal::fakes::serial::FakeDevice,
    _event: Option<EventRig>,
    _log_dir: tempfile::TempDir,
}

fn issue312_rx_window_for_test(rig: &Issue312HumanRig) -> Arc<RxShared> {
    let sid = rig.service.mgr.resolve("COM0").expect("COM0 session id");
    rig.service
        .mgr
        .actor_snapshot_for_test(&sid)
        .expect("COM0 actor snapshot")
        .0
}

fn issue312_wait_rx_window_contains(
    rx: &RxShared,
    after: u64,
    total_bytes_before: u64,
    raw_chunk_len: usize,
    expected: &str,
    label: &str,
) {
    let expected_end = after.saturating_add(expected.chars().count() as u64);
    let published = rx.wait_for_reader_snapshot_for_test(
        total_bytes_before.saturating_add(raw_chunk_len as u64),
        expected_end,
        Duration::from_secs(3),
    );
    let observed = rx.text_from(after);
    assert!(
        published && observed.contains(expected),
        "{label}: 預期遮罩視窗 {expected:?}，reader_published={published}，實際視窗 {:?}",
        observed.replace("vim", "***")
    );
}

fn issue312_wait_rx_window_published(
    rx: &RxShared,
    after: u64,
    total_bytes_before: u64,
    raw_chunk_len: usize,
    label: &str,
) -> String {
    let expected_end = after.saturating_add(raw_chunk_len as u64);
    let published = rx.wait_for_reader_snapshot_for_test(
        total_bytes_before.saturating_add(raw_chunk_len as u64),
        expected_end,
        Duration::from_secs(3),
    );
    let observed = rx.text_from(after);
    assert!(
        published,
        "{label}: reader 尚未發布 RX chunk，實際視窗 {:?}",
        observed.replace("vim", "***")
    );
    observed
}

struct Issue312ReleaseBlockOnDrop(sw_pal::fakes::serial::FakeDevice);

impl Drop for Issue312ReleaseBlockOnDrop {
    fn drop(&mut self) {
        self.0.release_block();
    }
}

fn build_issue312_human_rig(ready: bool) -> Issue312HumanRig {
    build_issue312_human_rig_with_unlock_prompt(ready, false)
}

fn build_issue312_human_rig_with_unlock_prompt(
    ready: bool,
    unlock_prompt: bool,
) -> Issue312HumanRig {
    build_issue312_human_rig_with_options(ready, unlock_prompt, 2, Vec::new())
}

fn build_issue312_human_rig_with_observers(
    ready: bool,
    unlock_prompt: bool,
    observers: Vec<Arc<dyn RxObserver>>,
) -> Issue312HumanRig {
    build_issue312_human_rig_with_options(ready, unlock_prompt, 2, observers)
}

fn build_issue312_human_rig_with_timeout(ready: bool, timeout_s: u64) -> Issue312HumanRig {
    build_issue312_human_rig_with_options(ready, false, timeout_s, Vec::new())
}

fn build_issue312_human_rig_with_options(
    ready: bool,
    unlock_prompt: bool,
    timeout_s: u64,
    observers: Vec<Arc<dyn RxObserver>>,
) -> Issue312HumanRig {
    build_issue312_human_rig_with_prompt_regex(
        ready,
        unlock_prompt,
        timeout_s,
        observers,
        "(?m)^root@t:/# ",
    )
}

fn build_issue312_human_rig_with_prompt_regex(
    ready: bool,
    unlock_prompt: bool,
    timeout_s: u64,
    observers: Vec<Arc<dyn RxObserver>>,
    prompt_regex: &str,
) -> Issue312HumanRig {
    let event = event_rig();
    let log_dir = tempfile::tempdir().expect("agent log 目錄");
    let prompt_field = if unlock_prompt {
        "    password_regex: '$^'\n    console_unlock_env: SW_I312_UNLOCK\n"
    } else {
        "    password_regex: 'Password:'\n"
    };
    let profile = format!(
        "profiles:\n  t:\n    platform: {}\n    prompt_regex: '{prompt_regex}'\n{}    timeout_s: {timeout_s}.0\ndefaults:\n  log_dir: '{}'\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n",
        if ready { "shell" } else { "passthrough" },
        prompt_field,
        log_dir.path().display()
    );
    let env = Arc::new(FakeEnv::default());
    let serial = FakeSerialBackend::new();
    let device = serial.add_device(REAL_A);
    if ready {
        support::install_shell_replies(&device);
    }
    let mut observers = observers;
    observers.push(event.engine.clone());
    let service = ServiceRig::build_with_env_serial_console_observers_clock_and_paths(
        RigSpec {
            yaml: profile,
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: 1,
            allowlist: None,
            wait_ready: if ready {
                vec!["COM0".into()]
            } else {
                Vec::new()
            },
        },
        env,
        serial as Arc<dyn SerialBackend>,
        observers,
        event.service_clock(),
        RigPathStyle::Native,
    );
    assert!(service.svc.attach_engine(event.engine.clone()));
    if !ready {
        service.wait_state("COM0", "ATTACHED");
    }
    Issue312HumanRig {
        service,
        device,
        _event: Some(event),
        _log_dir: log_dir,
    }
}

struct PasswordPromptBarrier {
    seen: Sender<()>,
    release: Receiver<()>,
}

impl RxObserver for PasswordPromptBarrier {
    fn on_rx(&self, _com: &str, data: &[u8], _wal_seq: u64) {
        if data
            .windows(b"Password: ".len())
            .any(|part| part == b"Password: ")
        {
            let _ = self.seen.send(());
            // 測試決定性（二）T3：刻意停住的 reader 宣告為 stall。
            sw_pal::fakes::settle::stall_recv("issue312 password prompt reader barrier", &self.release)
            .expect("測試釋放 password prompt reader barrier");
        }
    }
}

fn issue312_password_prompt_barrier() -> (Arc<dyn RxObserver>, Receiver<()>, Sender<()>) {
    let (seen_tx, seen_rx) = crossbeam_channel::bounded(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded(1);
    (
        Arc::new(PasswordPromptBarrier {
            seen: seen_tx,
            release: release_rx,
        }),
        seen_rx,
        release_tx,
    )
}

struct IsolatedCrBarrier {
    armed: Arc<AtomicBool>,
    seen: Sender<()>,
    release: Receiver<()>,
}

impl RxObserver for IsolatedCrBarrier {
    fn on_rx(&self, _com: &str, data: &[u8], _wal_seq: u64) {
        if data == b"\r" && self.armed.swap(false, Ordering::SeqCst) {
            let _ = self.seen.send(());
            // 測試決定性（二）T3：刻意停住的 reader 宣告為 stall。
            sw_pal::fakes::settle::stall_recv("issue312 isolated CR reader barrier", &self.release)
            .expect("測試釋放 isolated CR reader barrier");
        }
    }
}

fn issue312_isolated_cr_barrier() -> (Arc<dyn RxObserver>, Arc<AtomicBool>, Receiver<()>, Sender<()>) {
    let (seen_tx, seen_rx) = crossbeam_channel::bounded(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded(1);
    let armed = Arc::new(AtomicBool::new(false));
    (
        Arc::new(IsolatedCrBarrier {
            armed: armed.clone(),
            seen: seen_tx,
            release: release_rx,
        }),
        armed,
        seen_rx,
        release_tx,
    )
}

fn issue312_attach_console(
    rig: &Issue312HumanRig,
) -> (String, sw_pal::fakes::console::FakeConsoleRef) {
    let created_before = rig.service.console.as_ref().expect("fake PTY factory").created().len();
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
    support::wait_until("issue312 fake console 建立", || factory.created().len() > created_before);
    let io = factory.created()[created_before].1.clone();
    support::wait_until("issue312 console client 登記", || {
        matches!(rig.service.call("session.console_list", r#"{"selector":"COM0"}"#).get("consoles"),
            Some(PyValue::List(rows)) if rows.iter().any(|row| row.get("client_id").and_then(PyValue::as_str) == Some(client_id.as_str())))
    });
    (client_id, io)
}

/// detach 一個 PTY console，並把「hub 已收養」「hub 已關閉」固定在 detach 的前後。
///
/// `session.console_attach` 與 `session.console_detach` 的回覆都不等 ConsoleHub：收養走 hub 的命令佇列，
/// 關閉走 critical 旁路，hub 每輪先處理後者。hub 還沒收養就 detach 時，關閉請求會落空，這個 console
/// 之後被收養並持續收到全部 RX（rc.1 起既有的產品行為，另案回報）。這裡用兩個事件把順序固定在
/// 「已收養 → detach → 已關閉」這一側：
/// - detach 之前：hub 每輪結尾發布的 client 清單已列出這個 console；
/// - detach 之後：hub 已關閉它的 PTY master，之後的 fan-out 不再包含它。
fn issue312_detach_console_closed(
    rig: &Issue312HumanRig,
    client_id: &str,
    console: &sw_pal::fakes::console::FakeConsoleRef,
) {
    support::wait_until_within("detach 前 ConsoleHub 已收養 console", Duration::from_secs(3), || {
        rig.service
            .mgr
            .console_hub_diagnostics("COM0")
            .iter()
            .any(|(id, _, _)| id == client_id)
    });
    let detached = rig.service.call(
        "session.console_detach",
        &format!(r#"{{"selector":"COM0","client_id":"{client_id}"}}"#),
    );
    assert_eq!(detached.get("ok"), Some(&PyValue::Bool(true)), "{detached:?}");
    support::wait_until_within("detach 後 ConsoleHub 已關閉 console", Duration::from_secs(3), || {
        console.closed()
    });
}

fn issue312_wait_tx(device: &sw_pal::fakes::serial::FakeDevice, expected_len: usize, label: &str) {
    support::wait_until_within(label, Duration::from_secs(3), || device.tx_len() >= expected_len);
    assert_eq!(device.tx_len(), expected_len, "{label} 不得多送 UART bytes");
}

struct Issue312AgentCompletion<'a> {
    cmd_id: &'a str,
    tx_before: usize,
    expected_tx_len: usize,
    rx_after: u64,
    rx_total_before: u64,
    agent_reply_bytes: usize,
    expected_agent_reply: &'a str,
    completion_wait_started_before: u64,
    snapshot_progress_before: (u64, u64),
    prompt_evidence_before: Option<String>,
}

fn issue312_wait_tx_and_command_done(
    rig: &Issue312HumanRig,
    rx: &RxShared,
    completion: Issue312AgentCompletion<'_>,
    label: &str,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let expected_rx_total = completion
        .rx_total_before
        .saturating_add(completion.agent_reply_bytes as u64);
    let expected_rx_end = completion
        .rx_after
        .saturating_add(completion.expected_agent_reply.chars().count() as u64);
    let published = rx.wait_for_reader_snapshot_for_test(
        expected_rx_total,
        expected_rx_end,
        deadline.saturating_duration_since(std::time::Instant::now()),
    );
    let observed_rx = rx.text_from(completion.rx_after);
    assert!(
        published && observed_rx.contains(completion.expected_agent_reply),
        "{label}: reader 未發布預期 agent 回覆，reader_published={published}, rx_window={:?}",
        observed_rx.replace("vim", "***")
    );
    loop {
        let response = rig
            .service
            .call("command.get", &format!(r#"{{"cmd_id":"{}"}}"#, completion.cmd_id));
        let status = response
            .get("command")
            .and_then(|row| row.get("status"))
            .and_then(PyValue::as_str)
            .unwrap_or("missing");
        let tx_len = rig.device.tx_len();
        if status == "done" && tx_len >= completion.expected_tx_len {
            assert_eq!(tx_len, completion.expected_tx_len, "{label} 不得多送 UART bytes");
            return;
        }
        let wait_started = rx.regex_wait_starts_for_test();
        let snapshot_progress = rx.snapshot_wait_progress_for_test();
        let prompt_evidence = rx.prompt_evidence_literal_for_test();
        let human_tx_state = rx.human_tx_state();
        let human_in_flight = rx.human_in_flight_for_test();
        let command_record = response.get("command");
        assert!(
            std::time::Instant::now() < deadline,
            "{label}: command status={status:?}, tx_len={tx_len}, tx={:?}, rx_window={:?}, rx_bytes_read={}, completion_wait_started={} (before {}), snapshot_progress={:?} (before {:?}), prompt_evidence={prompt_evidence:?} (before {:?}), human_tx_state={human_tx_state:?}, human_in_flight={human_in_flight}, command_record={command_record:?}",
            String::from_utf8_lossy(&rig.device.tx_since(completion.tx_before))
                .replace("vim", "***"),
            observed_rx.replace("vim", "***"),
            rig.device.rx_bytes_read(),
            wait_started,
            completion.completion_wait_started_before,
            snapshot_progress,
            completion.snapshot_progress_before,
            completion.prompt_evidence_before
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn issue312_wait_console_prompt(console: &sw_pal::fakes::console::FakeConsoleRef, prompt: &[u8]) {
    support::wait_until_within(
        "human 輸入前自己的 console 已收到提示",
        Duration::from_secs(3),
        || {
            console
                .written()
                .windows(prompt.len())
                .any(|part| part == prompt)
        },
    );
}

fn issue312_records(response: &sw_proto::pyjson::PyDict) -> Vec<PyValue> {
    response
        .get("records")
        .and_then(PyValue::as_array)
        .expect("RPC records")
        .clone()
}

fn issue312_assert_secret_wal(rig: &Issue312HumanRig, secret: &str, client_id: &str, visible_tx: &[u8]) {
    issue312_assert_secret_wal_chunks(rig, secret, &[secret.len()], client_id, visible_tx);
}

fn issue312_wait_secret_meta_count(rig: &Issue312HumanRig, client_id: &str, expected_count: usize) {
    let source = format!("human:{client_id}");
    support::wait_until_within(
        "writer 回報後 secret META 已寫入 WAL",
        Duration::from_secs(3),
        || {
            let bytes = rig
                .service
                .wfs
                .contents(&rig.service.wal.wal_path())
                .expect("raw.wal.ndjson");
            String::from_utf8_lossy(&bytes)
                .lines()
                .filter_map(|line| sw_proto::pyjson::loads(line).ok())
                .filter(|row| {
                    row.get("dir").and_then(PyValue::as_str) == Some("META")
                        && row.get("source").and_then(PyValue::as_str)
                            == Some(source.as_str())
                        && row
                            .get("meta")
                            .and_then(|meta| meta.get("event"))
                            .and_then(PyValue::as_str)
                            == Some("secret_tx")
                })
                .count()
                >= expected_count
        },
    );
}

fn issue312_wait_secret_writer_report(
    rig: &Issue312HumanRig,
    client_id: &str,
    expected_count: usize,
) {
    issue312_wait_secret_meta_count(rig, client_id, expected_count);
    let source = format!("human:{client_id}");
    support::wait_until_within(
        "writer 回報後 secret newline TX 已寫入 WAL",
        Duration::from_secs(3),
        || {
            let bytes = rig
                .service
                .wfs
                .contents(&rig.service.wal.wal_path())
                .expect("raw.wal.ndjson");
            String::from_utf8_lossy(&bytes)
                .lines()
                .filter_map(|line| sw_proto::pyjson::loads(line).ok())
                .filter(|row| {
                    row.get("dir").and_then(PyValue::as_str) == Some("TX")
                        && row.get("source").and_then(PyValue::as_str) == Some(source.as_str())
                        && row
                            .get("payload_b64")
                            .and_then(PyValue::as_str)
                            .and_then(|payload| a2b_base64_lenient(payload.as_bytes()).ok())
                            .as_deref()
                            == Some(b"\n")
                })
                .count()
                >= expected_count
        },
    );
}

fn issue312_assert_secret_wal_chunks(
    rig: &Issue312HumanRig,
    secret: &str,
    expected_chunk_lens: &[usize],
    client_id: &str,
    visible_tx: &[u8],
) {
    let source = format!("human:{client_id}");
    support::wait_until_within(
        "已確認 UART write 的 secret META 完成 WAL append",
        Duration::from_secs(3),
        || {
            let bytes = rig
                .service
                .wfs
                .contents(&rig.service.wal.wal_path())
                .expect("raw.wal.ndjson");
            String::from_utf8_lossy(&bytes)
                .lines()
                .filter_map(|line| sw_proto::pyjson::loads(line).ok())
                .filter(|row| {
                    row.get("dir").and_then(PyValue::as_str) == Some("META")
                        && row.get("source").and_then(PyValue::as_str)
                            == Some(source.as_str())
                        && row
                            .get("meta")
                            .and_then(|meta| meta.get("event"))
                            .and_then(PyValue::as_str)
                            == Some("secret_tx")
                })
                .count()
                >= expected_chunk_lens.len()
        },
    );
    let wal_text = String::from_utf8(
        rig.service
            .wfs
            .contents(&rig.service.wal.wal_path())
            .expect("raw.wal.ndjson"),
    )
    .expect("WAL UTF-8");
    assert!(!wal_text.contains(secret), "WAL JSON 外洩 human password：{wal_text:?}");
    let wal_payload = decode_wal_payloads(&wal_text);
    assert!(
        !String::from_utf8_lossy(&wal_payload).contains(secret),
        "WAL TX payload 外洩 human password：{wal_payload:?}"
    );
    for chunk in visible_tx
        .split(|&b| b == b'\r' || b == b'\n')
        .filter(|s| !s.is_empty())
    {
        let chunk_str = String::from_utf8_lossy(chunk);
        assert!(
            String::from_utf8_lossy(&wal_payload).contains(&*chunk_str),
            "提示外或換行後的反例 TX 應照常保留：{wal_payload:?}"
        );
    }
    let mirror = String::from_utf8(
        rig.service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .expect("raw.mirror.log"),
    )
    .expect("mirror UTF-8");
    assert!(!mirror.contains(secret), "mirror 外洩 human password：{mirror:?}");
    assert!(!mirror.is_empty(), "mirror 應保留可讀的 WAL 紀錄");

    for (method, params) in [
        ("log.tail_raw", r#"{"selector":"COM0","from_seq":0,"limit":500}"#),
        ("wal.range", r#"{"from_seq":0,"limit":500}"#),
    ] {
        let response = rig.service.call(method, params);
        assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{method}: {response:?}");
        let rendered = format!("{response:?}");
        assert!(!rendered.contains(secret), "{method} 外洩 human password：{rendered}");
        let records = issue312_records(&response);
        let public_human_tx = records
            .iter()
            .filter(|row| {
                row.get("dir").and_then(PyValue::as_str) == Some("TX")
                    && row.get("source").and_then(PyValue::as_str)
                        == Some(format!("human:{client_id}").as_str())
            })
            .flat_map(|row| row.get("payload_b64").and_then(PyValue::as_str).into_iter())
            .flat_map(|payload| a2b_base64_lenient(payload.as_bytes()).expect("RPC human TX payload"))
            .collect::<Vec<_>>();
        assert_eq!(public_human_tx, visible_tx, "{method} 應只省略密碼本文並保留 human TX 其他 bytes");
        for row in records {
            if let Some(payload) = row.get("payload_b64").and_then(PyValue::as_str) {
                let decoded = a2b_base64_lenient(payload.as_bytes()).expect("RPC payload base64");
                assert!(!String::from_utf8_lossy(&decoded).contains(secret), "{method} payload 外洩：{row:?}");
            }
        }
    }
    let tail_text = rig
        .service
        .call("log.tail_text", r#"{"selector":"COM0","from_seq":0,"limit":500}"#);
    let rendered = format!("{tail_text:?}");
    assert!(!rendered.contains(secret), "log.tail_text 外洩 human password：{rendered}");
    let text_lines = tail_text
        .get("lines")
        .and_then(PyValue::as_array)
        .expect("log.tail_text lines")
        .iter()
        .filter_map(PyValue::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!text_lines.contains(secret), "log.tail_text 內容外洩 human password：{text_lines:?}");

    let rows = wal_text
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
        .flat_map(|row| row.get("payload_b64").and_then(PyValue::as_str).into_iter())
        .flat_map(|payload| a2b_base64_lenient(payload.as_bytes()).expect("human TX payload"))
        .collect::<Vec<_>>();
    assert_eq!(human_tx, visible_tx, "human TX WAL 僅省略密碼內容，換行與 UART 行為要保留");
    let human_secret_metas = rows
        .iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("META")
                && row.get("source").and_then(PyValue::as_str) == Some(format!("human:{client_id}").as_str())
                && row
                    .get("meta")
                    .and_then(|meta| meta.get("event"))
                    .and_then(PyValue::as_str)
                    == Some("secret_tx")
        })
        .collect::<Vec<_>>();
    assert_eq!(
        human_secret_metas.len(),
        expected_chunk_lens.len(),
        "每個已寫 human secret chunk 恰有一筆 META：{human_secret_metas:?}"
    );
    let actual_chunk_lens = human_secret_metas
        .iter()
        .map(|row| {
            let meta = row.get("meta").expect("secret meta");
            let field_count = match meta {
                PyValue::Dict(fields) => fields.0.len(),
                other => panic!("secret meta 應為 dict：{other:?}"),
            };
            assert_eq!(field_count, 2, "META 只含事件與長度：{meta:?}");
            meta.get("secret_len")
                .and_then(PyValue::as_i64)
                .expect("secret_len") as usize
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual_chunk_lens, expected_chunk_lens,
        "逐筆 META 長度須對應 UART 寫出的 secret chunk"
    );
}

fn issue312_set_event_probes(rig: &Issue312HumanRig, needles: &[&str]) {
    for (index, needle) in needles.iter().enumerate() {
        for (suffix, value) in [
            ("plain", (*needle).to_string()),
            ("masked", "*".repeat(needle.len())),
        ] {
            let rule = format!(
                r#"{{"schema_version":1,"owner":"o","name":"i312-{suffix}-{index}","kind":"tool","selectors":["COM0"],"pattern":{{"kind":"contains","value":"{value}"}},"handler":{{"exec":["true"]}}}}"#
            );
            let response = rig.service.call("event.rule_set", &rule);
            assert_eq!(
                response.get("ok"),
                Some(&PyValue::Bool(true)),
                "event probe: {response:?}"
            );
        }
    }
    let enabled = rig
        .service
        .call("event.com_enable", r#"{"selector":"COM0"}"#);
    assert_eq!(
        enabled.get("ok"),
        Some(&PyValue::Bool(true)),
        "event probes enable: {enabled:?}"
    );
}

fn issue312_push_secret_echo(rig: &Issue312HumanRig, secret: &str) {
    let mut echo = secret.as_bytes().to_vec();
    echo.extend_from_slice(b"\r\n");
    rig.device.push_rx(&echo);
}

fn issue312_wait_secret_event(rig: &Issue312HumanRig, needles: &[&str]) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let tail = rig.service.call("event.tail", r#"{"n":-1}"#);
        let recorded = matches!(tail.get("entries"), Some(PyValue::List(rows)) if rows.iter().any(|row| {
            row.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                && row.get("matched_text").and_then(PyValue::as_str).is_some_and(|text| {
                    needles.iter().any(|needle| {
                        text.contains(needle) || text.contains(&"*".repeat(needle.len()))
                    })
                })
        }));
        if recorded {
            return;
        }
        if std::time::Instant::now() >= deadline {
            let wal_bytes = rig
                .service
                .wfs
                .contents(&rig.service.wal.wal_path())
                .expect("raw.wal.ndjson");
            let wal = String::from_utf8_lossy(&wal_bytes);
            panic!("event 未記錄 human password echo：{tail:?}; WAL={wal}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn issue312_assert_all_sinks_masked(
    rig: &Issue312HumanRig,
    needles: &[&str],
    consoles: &[&sw_pal::fakes::console::FakeConsoleRef],
    log_path: &str,
) {
    issue312_wait_secret_event(rig, needles);
    // T1：event 已記錄不代表 human console 已寫出（hub 執行緒非同步）。
    rig.service.clock.settle("檢查所有出口之前");
    issue312_assert_sinks_do_not_contain(rig, needles, consoles, log_path);
}

fn issue312_assert_sinks_do_not_contain(
    rig: &Issue312HumanRig,
    needles: &[&str],
    consoles: &[&sw_pal::fakes::console::FakeConsoleRef],
    log_path: &str,
) {
    let wal = String::from_utf8_lossy(
        &rig.service
            .wfs
            .contents(&rig.service.wal.wal_path())
            .expect("raw.wal.ndjson"),
    )
    .into_owned();
    let mirror = String::from_utf8_lossy(
        &rig.service
            .wfs
            .contents(&rig.service.wal.mirror_path())
            .expect("raw.mirror.log"),
    )
    .into_owned();
    let agent_log = std::fs::read_to_string(Path::new(log_path)).expect("agent log");
    let event_tail = rig.service.call("event.tail", r#"{"n":-1}"#);
    let event_text = format!("{event_tail:?}");
    let event_rows = match event_tail.get("entries") {
        Some(PyValue::List(rows)) => rows,
        other => panic!("event.tail entries: {other:?}"),
    };
    assert!(
        event_rows.iter().any(|row| {
            row.get("type").and_then(PyValue::as_str) == Some("match_recorded")
                && row.get("matched_text").and_then(PyValue::as_str).is_some()
        }),
        "event sink 必須實際記錄受控 echo：{event_tail:?}"
    );
    let decoded_wal = issue312_decode_wal_payloads(&wal);
    let console_texts = consoles
        .iter()
        .map(|console| String::from_utf8_lossy(&console.written()).into_owned())
        .collect::<Vec<_>>();
    let leaks = issue312_find_sink_leaks(
        &wal,
        &decoded_wal,
        &mirror,
        &event_text,
        &agent_log,
        &console_texts,
        needles,
    );
    assert!(leaks.is_empty(), "human password sink 外洩：{leaks:?}");
}

fn issue312_decode_wal_payloads(wal_json: &str) -> String {
    let wal_rows = wal_json
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .collect::<Vec<_>>();
    let decoded = wal_rows
        .iter()
        .filter_map(|row| row.get("payload_b64").and_then(PyValue::as_str))
        .flat_map(|payload| a2b_base64_lenient(payload.as_bytes()).expect("WAL payload base64"))
        .collect::<Vec<_>>();
    String::from_utf8_lossy(&decoded).into_owned()
}

fn issue312_find_sink_leaks(
    wal_json: &str,
    decoded_wal: &str,
    mirror: &str,
    event: &str,
    agent_log: &str,
    consoles: &[String],
    needles: &[&str],
) -> Vec<String> {
    let mut leaks = Vec::new();
    for needle in needles.iter().filter(|needle| !needle.is_empty()) {
        for (sink, text) in [
            ("WAL JSON", wal_json),
            ("mirror", mirror),
            ("event", event),
            ("agent log", agent_log),
        ] {
            if text.contains(needle) {
                leaks.push(format!("{sink} contains {needle:?}"));
            }
        }
        if decoded_wal.contains(needle) {
            leaks.push(format!("WAL payload contains {needle:?}"));
        }
        for (index, console) in consoles.iter().enumerate() {
            if console.contains(needle) {
                leaks.push(format!("console[{index}] contains {needle:?}"));
            }
        }
    }
    leaks
}

#[test]
fn issue312_sink_guard_detects_plaintext_mutations_in_every_sink() {
    let secret = "manual-password-312";
    let encoded = sw_proto::pycompat::b2a_base64(secret.as_bytes());
    let encoded_wal = format!(r#"{{"payload_b64":"{encoded}"}}"#);
    let decoded_wal = issue312_decode_wal_payloads(&encoded_wal);
    assert_eq!(decoded_wal, secret, "WAL fixture must decode the payload bytes");
    let mutations = [
        ("WAL JSON", secret, "", "", "", "", vec![]),
        ("WAL payload", &encoded_wal, &decoded_wal, "", "", "", vec![]),
        ("mirror", "", "", secret, "", "", vec![]),
        ("event", "", "", "", secret, "", vec![]),
        ("agent log", "", "", "", "", secret, vec![]),
        ("console", "", "", "", "", "", vec![secret.to_string()]),
    ];
    for (expected_sink, wal, decoded, mirror, event, agent_log, console_texts) in mutations {
        let leaks = issue312_find_sink_leaks(
            wal,
            decoded,
            mirror,
            event,
            agent_log,
            &console_texts,
            &[secret],
        );
        assert!(
            leaks.iter().any(|leak| leak.starts_with(expected_sink)),
            "{expected_sink} 洩漏突變未被 sink guard 偵測：{leaks:?}"
        );
    }
}

#[test]
fn issue312_raw_password_input_is_meta_only_until_enter() {
    let rig = build_issue312_human_rig(false);
    let log_path = start_log(&rig.service);
    let (client_id, console) = issue312_attach_console(&rig);
    issue312_set_event_probes(&rig, &[ISSUE312_HUMAN_SECRET]);
    let tx_start = rig.device.tx_len();

    console.push_input(b"before-312\r");
    issue312_wait_tx(&rig.device, tx_start + b"before-312\r".len(), "raw prompt 外輸入");
    let rx_before = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    wait_controlled_rx(&rig.service,&rig.device, rx_before + b"\r\nPassword: ".len(), "reader 收到 password prompt");
    issue312_wait_console_prompt(&console, b"Password: ");
    rig.service.settle();
    rig.device.set_loopback(true);

    let echo_rx_start = rig.device.rx_bytes_read();
    for byte in ISSUE312_HUMAN_SECRET.as_bytes() {
        let expected = rig.device.tx_len() + 1;
        console.push_input(&[*byte]);
        issue312_wait_tx(&rig.device, expected, "raw password 逐鍵送出");
    }
    let expected = rig.device.tx_len() + 1;
    console.push_input(b"\r");
    issue312_wait_tx(&rig.device, expected, "raw password 結尾 CR 送出");
    let echo_wal = [b"*".repeat(ISSUE312_HUMAN_SECRET.len()), b"\r".to_vec()].concat();
    support::wait_until("raw password echo 完成 WAL 記錄", || {
        let bytes = rig
            .service
            .wfs
            .contents(&rig.service.wal.wal_path())
            .expect("raw.wal.ndjson");
        let rx_bytes = String::from_utf8_lossy(&bytes)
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
        rx_bytes
            .windows(echo_wal.len())
            .any(|window| window == echo_wal)
    });
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        echo_rx_start + ISSUE312_HUMAN_SECRET.len() + 1,
        "DUT 逐鍵回顯到 CR",
    );
    rig.device.push_rx(b"\n");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        echo_rx_start + ISSUE312_HUMAN_SECRET.len() + 2,
        "DUT 回顯行尾 LF，結束 event 行",
    );
    rig.service.settle();
    console.push_input(b"after-312");
    issue312_wait_tx(&rig.device, expected + b"after-312".len(), "raw 換行後輸入");
    rig.service.settle();
    support::wait_until("raw 換行後 TX WAL 落盤", || {
        let bytes = rig
            .service
            .wfs
            .contents(&rig.service.wal.wal_path())
            .expect("raw.wal.ndjson");
        String::from_utf8_lossy(&decode_wal_payloads(&String::from_utf8_lossy(&bytes)))
            .contains("after-312")
    });

    assert_eq!(
        rig.device.tx_since(tx_start),
        [b"before-312\r".as_slice(), ISSUE312_HUMAN_SECRET.as_bytes(), b"\rafter-312"].concat(),
        "送到 UART 的位元組不得改變"
    );
    issue312_assert_secret_wal_chunks(
        &rig,
        ISSUE312_HUMAN_SECRET,
        &vec![1; ISSUE312_HUMAN_SECRET.len()],
        &client_id,
        b"before-312\r\rafter-312",
    );
    issue312_assert_all_sinks_masked(&rig, &[ISSUE312_HUMAN_SECRET], &[&console], &log_path);
}

#[test]
fn issue312_console_unlock_prompt_without_password_regex_match_is_meta_only() {
    let rig = build_issue312_human_rig_with_unlock_prompt(false, true);
    let log_path = start_log(&rig.service);
    let (client_id, console) = issue312_attach_console(&rig);
    issue312_set_event_probes(&rig, &[ISSUE312_HUMAN_SECRET]);
    let tx_start = rig.device.tx_len();

    console.push_input(b"before-312\r");
    issue312_wait_tx(&rig.device, tx_start + b"before-312\r".len(), "unlock prompt 外輸入");
    let rx_before = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Unlock passphrase: ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_before + b"Unlock passphrase: ".len(),
        "reader 收到 console unlock prompt",
    );
    issue312_wait_console_prompt(&console, b"Unlock passphrase: ");
    rig.service.settle();
    rig.device.set_loopback(true);

    let echo_rx_start = rig.device.rx_bytes_read();
    for byte in ISSUE312_HUMAN_SECRET.as_bytes() {
        let expected = rig.device.tx_len() + 1;
        console.push_input(&[*byte]);
        issue312_wait_tx(&rig.device, expected, "unlock password 逐鍵送出");
    }
    let expected = rig.device.tx_len() + 1;
    console.push_input(b"\r");
    issue312_wait_tx(&rig.device, expected, "unlock password 結尾 CR 送出");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        echo_rx_start + ISSUE312_HUMAN_SECRET.len() + 1,
        "DUT 逐鍵回顯到 CR",
    );
    rig.device.push_rx(b"\n");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        echo_rx_start + ISSUE312_HUMAN_SECRET.len() + 2,
        "DUT 回顯行尾 LF，結束 event 行",
    );
    console.push_input(b"after-312");
    issue312_wait_tx(&rig.device, expected + b"after-312".len(), "unlock 換行後輸入");
    rig.service.settle();
    support::wait_until("unlock 換行後 TX WAL 落盤", || {
        let bytes = rig
            .service
            .wfs
            .contents(&rig.service.wal.wal_path())
            .expect("raw.wal.ndjson");
        let wal_text = String::from_utf8_lossy(&bytes);
        let decoded = decode_wal_payloads(&wal_text);
        let payload = String::from_utf8_lossy(&decoded);
        payload.contains("after-312")
    });

    assert_eq!(
        rig.device.tx_since(tx_start),
        [b"before-312\r".as_slice(), ISSUE312_HUMAN_SECRET.as_bytes(), b"\rafter-312"].concat(),
        "送到 UART 的位元組不得改變"
    );
    issue312_assert_secret_wal_chunks(
        &rig,
        ISSUE312_HUMAN_SECRET,
        &vec![1; ISSUE312_HUMAN_SECRET.len()],
        &client_id,
        b"before-312\r\rafter-312",
    );
    issue312_assert_all_sinks_masked(&rig, &[ISSUE312_HUMAN_SECRET], &[&console], &log_path);
}

#[test]
fn issue312_line_buffer_password_input_is_meta_only_until_enter() {
    let rig = build_issue312_human_rig(true);
    let log_path = start_log(&rig.service);
    issue312_set_event_probes(&rig, &[ISSUE312_HUMAN_SECRET]);
    let (raw_id, raw_console) = issue312_attach_console(&rig);
    let (line_id, line_console) = issue312_attach_console(&rig);
    assert_ne!(raw_id, line_id);
    assert_eq!(
        rig.service
            .call("session.console_list", r#"{"selector":"COM0"}"#)
            .get("consoles")
            .and_then(PyValue::as_array)
            .expect("consoles")
            .iter()
            .find(|row| row.get("client_id").and_then(PyValue::as_str) == Some(line_id.as_str()))
            .and_then(|row| row.get("interactive_owner")),
        Some(&PyValue::Bool(false)),
        "第二個 console 應走 line-buffer"
    );
    issue312_detach_console_closed(&rig, &raw_id, &raw_console);
    assert_eq!(
        rig.service
            .call("session.console_list", r#"{"selector":"COM0"}"#)
            .get("consoles")
            .and_then(PyValue::as_array)
            .expect("保留 line-buffer console")
            .iter()
            .find(|row| row.get("client_id").and_then(PyValue::as_str) == Some(line_id.as_str()))
            .and_then(|row| row.get("interactive_owner")),
        Some(&PyValue::Bool(false)),
        "移除 raw owner 後保留的 console 仍走 line-buffer"
    );
    rig.device.on_tx_match("^before-line-312$", Box::new(|_| b"\r\nroot@t:/# ".to_vec()));
    rig.device.on_tx_match("^after-line-312$", Box::new(|_| b"\r\nroot@t:/# ".to_vec()));

    let tx_start = rig.device.tx_len();
    line_console.push_input(b"before-line-312\r");
    support::wait_until("line editor 收到 prompt 外輸入", || {
        String::from_utf8_lossy(&line_console.written()).contains("before-line-312")
    });
    issue312_wait_tx(&rig.device, tx_start + b"before-line-312\n".len(), "line prompt 外輸入");
    rig.service.settle();
    let rx_before = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    wait_controlled_rx(&rig.service,&rig.device, rx_before + b"\r\nPassword: ".len(), "reader 收到 line password prompt");
    issue312_wait_console_prompt(&line_console, b"Password: ");
    rig.service.settle();

    let secret_tx = [ISSUE312_HUMAN_SECRET.as_bytes(), b"\n"].concat();
    line_console.push_input(&[ISSUE312_HUMAN_SECRET.as_bytes(), b"\r"].concat());
    issue312_wait_tx(&rig.device, tx_start + b"before-line-312\n".len() + secret_tx.len(), "line-buffer password 送出");
    issue312_wait_secret_writer_report(&rig, &line_id, 1);
    let reply = format!("{ISSUE312_HUMAN_SECRET}\r\nroot@t:/# ");
    let rx_before = rig.device.rx_bytes_read();
    rig.device.push_rx(reply.as_bytes());
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_before + reply.len(),
        "writer 回報後 fake DUT 才回傳 line-buffer password echo 與 prompt",
    );
    rig.service.settle();
    line_console.push_input(b"after-line-312\r");
    support::wait_until("窗口結算後 line-buffer 一般輸入完成本地回顯", || {
        String::from_utf8_lossy(&line_console.written()).contains("after-line-312")
    });
    issue312_wait_tx(
        &rig.device,
        tx_start + b"before-line-312\n".len() + secret_tx.len() + b"after-line-312\n".len(),
        "line 換行後輸入",
    );
    rig.service.settle();

    let mut expected_uart = b"before-line-312\n".to_vec();
    expected_uart.extend_from_slice(&secret_tx);
    expected_uart.extend_from_slice(b"after-line-312\n");
    assert_eq!(rig.device.tx_since(tx_start), expected_uart, "送到 UART 的位元組不得改變");
    issue312_assert_secret_wal(
        &rig,
        ISSUE312_HUMAN_SECRET,
        &line_id,
        b"before-line-312\n\nafter-line-312\n",
    );
    issue312_assert_all_sinks_masked(
        &rig,
        &[ISSUE312_HUMAN_SECRET],
        &[&raw_console, &line_console],
        &log_path,
    );
}

#[test]
fn issue312_line_buffer_command_shaped_password_is_meta_only() {
    let rig = build_issue312_human_rig(true);
    let log_path = start_log(&rig.service);
    issue312_set_event_probes(&rig, &["vim"]);
    let (raw_id, raw_console) = issue312_attach_console(&rig);
    let (line_id, line_console) = issue312_attach_console(&rig);
    issue312_detach_console_closed(&rig, &raw_id, &raw_console);

    rig.device.on_tx_match("^before-line-312$", Box::new(|_| b"\r\nroot@t:/# ".to_vec()));
    rig.device.on_tx_match("^after-cmd$", Box::new(|_| b"\r\nroot@t:/# ".to_vec()));

    let tx_start = rig.device.tx_len();
    line_console.push_input(b"before-line-312\r");
    issue312_wait_tx(&rig.device, tx_start + b"before-line-312\n".len(), "line prompt 外輸入");
    rig.service.settle();

    let rx_before = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    wait_controlled_rx(&rig.service,&rig.device, rx_before + b"\r\nPassword: ".len(), "reader 收到 password prompt");
    issue312_wait_console_prompt(&line_console, b"Password: ");
    rig.service.settle();

    let secret = "vim";
    let rx = issue312_rx_window_for_test(&rig);
    let console_before_input = line_console.written().len();
    line_console.push_input(b"vim\r");
    issue312_wait_tx(&rig.device, tx_start + b"before-line-312\n".len() + b"vim\n".len(), "line-buffer vim 密碼送出");
    issue312_wait_secret_writer_report(&rig, &line_id, 1);
    // writer 已回報、在途 guard 已釋放：之後才到的回覆，echo 行尾結束密碼窗口，prompt 以原文發布。
    issue312_wait_human_guard_released(&rx);
    issue312_wait_console_enter_echo(&line_console, console_before_input);
    let sink_mark = issue312_mark_sinks(&rig, &raw_console, &line_console, &log_path);
    let rx_before_echo = rig.device.rx_bytes_read();
    rig.device.push_rx(b"vim\r\nroot@t:/# ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_before_echo + b"vim\r\nroot@t:/# ".len(),
        "writer 回報後 fake DUT 才回傳 command-shaped password echo 與 prompt",
    );
    issue312_assert_password_reply_sinks_exact(&rig, &sink_mark, &line_console, "***\r\nroot@t:/# ");
    rig.service.settle();

    let state = rig.service.call("session.get_state", r#"{"selector":"COM0"}"#);
    let session = match state.get("session") {
        Some(PyValue::Dict(session)) => session,
        other => panic!("interactive command session state: {other:?}"),
    };
    assert_eq!(
        session.get("interactive_session_id"),
        Some(&PyValue::Null),
        "密碼行即使文字像互動命令，也不得建立 interactive lease：{session:?}"
    );

    line_console.push_input(b"after-cmd\r");
    issue312_wait_tx(
        &rig.device,
        tx_start + b"before-line-312\n".len() + b"vim\n".len() + b"after-cmd\n".len(),
        "line-buffer 換行後輸入送出",
    );
    rig.service.settle();

    issue312_assert_secret_wal(&rig, secret, &line_id, b"before-line-312\n\nafter-cmd\n");
    assert_eq!(rig.device.tx_since(tx_start), b"before-line-312\nvim\nafter-cmd\n", "送到 UART 的位元組不得改變");
    issue312_assert_all_sinks_masked(&rig, &[secret], &[&raw_console, &line_console], &log_path);
    // 邊界之後的 RX：密碼回覆加 `after-cmd` 的回覆；含遮罩的完整行只有 echo 那一行。
    let rx_after_mark = "***\r\nroot@t:/# \r\nroot@t:/# ";
    // line console 在兩段 RX 之間另有 `after-cmd` 這一行的本地回顯（字元加 Enter 的單一 `\r`）。
    // 等到最後一段回覆送到 line console（reader 已把它交給 observer）才讀 WAL、送 event 屏障；
    // 只等 WAL 寫入並不保證 observer 已收到。
    let console_after_mark = "***\r\nroot@t:/# after-cmd\r\r\nroot@t:/# ";
    issue312_console_delta_exact(
        &line_console,
        &sink_mark,
        console_after_mark,
        "after-cmd 的回覆已送到 line console",
    );
    let (wal_rx, _, _, first_rx_seq) = issue312_wal_delta(&rig, &sink_mark);
    assert_eq!(wal_rx, rx_after_mark, "WAL 的 RX 列在邊界之後的完整內容");
    let masked_seqs = issue312_assert_events_exact(
        &rig,
        &sink_mark,
        &line_console,
        console_after_mark,
        issue312_masked_line_count(&wal_rx),
    );
    assert_eq!(
        masked_seqs,
        vec![first_rx_seq.as_ref().and_then(PyValue::as_i64).expect("第一筆 RX 列的 seq")],
        "event 只有一筆命中，指向帶遮罩 echo 的那一筆 RX 列"
    );
}

#[test]
fn issue312_line_buffer_password_prompt_before_writer_return_completes_next_command() {
    let rig = build_issue312_human_rig_with_timeout(true, 30);
    let log_path = start_log(&rig.service);
    issue312_set_event_probes(&rig, &["vim"]);
    let (raw_id, raw_console) = issue312_attach_console(&rig);
    let (line_id, line_console) = issue312_attach_console(&rig);
    issue312_detach_console_closed(&rig, &raw_id, &raw_console);
    rig.device.clear_replies();

    let rx_before_prompt = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_before_prompt + b"\r\nPassword: ".len(),
        "reader 收到強制交錯測試的 password prompt",
    );
    issue312_wait_console_prompt(&line_console, b"Password: ");

    let rx = issue312_rx_window_for_test(&rig);
    let generation_before = rx.human_tx_state().generation;
    rig.device
        .script_write(vec![FakeWriteStep::BlockForever]);
    let _release_block = Issue312ReleaseBlockOnDrop(rig.device.clone());
    let tx_start = rig.device.tx_len();
    let console_before_input = line_console.written().len();
    line_console.push_input(b"vim\r");
    // BlockForever 進入阻塞＝OS submit 已返回＝human TX 邊界已登錄；DUT 回覆在這之後才由測試送出，
    // 不再於 write 內產生，reader 發布與邊界登錄的先後因此固定。
    rig.device.wait_blocked();
    issue312_wait_tx(&rig.device, tx_start + b"vim\n".len(), "writer 已送出 vim 並停在回報前");
    let (rx_window_start, rx_total_start) =
        issue312_assert_human_boundary_registered(&rx, generation_before);
    issue312_wait_console_enter_echo(&line_console, console_before_input);
    let sink_mark = issue312_mark_sinks(&rig, &raw_console, &line_console, &log_path);
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"vim\r\nroot@t:/# ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + b"vim\r\nroot@t:/# ".len(),
        "reader 已處理 writer 尚未回報時的 echo 與 prompt",
    );
    issue312_wait_rx_window_contains(
        &rx,
        rx_window_start,
        rx_total_start,
        b"vim\r\nroot@t:/# ".len(),
        "***\r\nroot@t:/# ",
        "reader 已把遮罩 echo 與完整 prompt 發布到 RxWindow",
    );
    support::wait_until_within(
        "reader 在 writer 回報前已發布遮罩 echo 與 prompt",
        Duration::from_secs(3),
        || {
            let wal = rig
                .service
                .wfs
                .contents(&rig.service.wal.wal_path())
                .expect("raw.wal.ndjson");
            issue312_decode_wal_payloads(&String::from_utf8_lossy(&wal))
                .contains("***\r\n**********")
        },
    );
    issue312_assert_all_sinks_masked(
        &rig,
        &["vim"],
        &[&raw_console, &line_console],
        &log_path,
    );

    let agent_reply = "agent-after-312\r\nresult-312\r\nroot@t:/# ";
    rig.device.on_tx_match(
        "^agent-after-312$",
        Box::new(move |_| agent_reply.as_bytes().to_vec()),
    );
    // RX 基準在提交前取得：human 行仍在途，agent command 不可能已送出。
    // agent command 的 write 先停在 OS submit 之前（既有 PauseBeforeSubmit）：
    // guard 釋放時的 pending 要在 agent TX 與其回覆出現之前核對，回覆裡的 prompt 會讓 pending 結案。
    rig.device
        .script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let _release_agent_pause = Issue312ReleasePauseOnDrop(rig.device.clone());
    let agent_rx_start = rx.snapshot_len();
    let agent_rx_total_start = rx.total_bytes();
    let submitted = rig.service.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"agent-after-312","source":"agent:issue312-forced-order","timeout_s":30}"#,
    );
    assert_eq!(submitted.get("ok"), Some(&PyValue::Bool(true)), "{submitted:?}");
    let cmd_id = submitted
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("後續 agent command cmd_id")
        .to_string();
    assert_eq!(
        rig.device.tx_len(),
        tx_start + b"vim\n".len(),
        "human 行在途時提交的 agent command 不得先送出"
    );

    rig.device.release_block();
    issue312_wait_secret_writer_report(&rig, &line_id, 1);
    issue312_wait_human_guard_released(&rx);
    assert!(
        !rx.human_tx_state().pending_human,
        "prompt 全部在 human TX 邊界之後，guard 釋放時必須結清 pending"
    );
    issue312_assert_password_reply_sinks_exact(&rig, &sink_mark, &line_console, "***\r\n**********");
    issue312_release_held_agent_write(&rig, tx_start + b"vim\n".len());
    issue312_wait_tx(
        &rig.device,
        tx_start + b"vim\nagent-after-312\n".len(),
        "完成 prompt 後佇列中的 agent command 已送出",
    );
    assert!(
        rx.wait_for_reader_snapshot_for_test(
            agent_rx_total_start + agent_reply.len() as u64,
            agent_rx_start + agent_reply.chars().count() as u64,
            Duration::from_secs(3),
        ),
        "reader 未發布 agent 回覆，實際視窗 {:?}",
        rx.text_from(agent_rx_start)
    );
    support::wait_until_within("後續 agent command 由 prompt 完成", Duration::from_secs(3), || {
        let state = rig
            .service
            .call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
        matches!(
            state
                .get("command")
                .and_then(|row| row.get("status"))
                .and_then(PyValue::as_str),
            Some("done")
        )
    });
    issue312_assert_command_done_exact(&rig, &cmd_id, "result-312");
    issue312_assert_secret_wal(&rig, "vim", &line_id, b"\n");
    issue312_assert_all_sinks_masked(
        &rig,
        &["vim"],
        &[&raw_console, &line_console],
        &log_path,
    );
    issue312_assert_sinks_exact(
        &rig,
        &sink_mark,
        &raw_console,
        &line_console,
        &log_path,
        &format!("***\r\n**********{agent_reply}"),
        "\nagent-after-312\n",
    );
}

/// 外部出口在某一刻的邊界；之後一律取「邊界之後的完整位元組」做相等比較。
struct Issue312SinkMark {
    line_console: usize,
    raw_console: usize,
    wal_rows: usize,
    mirror: usize,
    agent_log: usize,
    events: usize,
}

fn issue312_wal_rows(rig: &Issue312HumanRig) -> Vec<PyValue> {
    let wal = rig
        .service
        .wfs
        .contents(&rig.service.wal.wal_path())
        .expect("raw.wal.ndjson");
    String::from_utf8_lossy(&wal)
        .lines()
        .map(|line| sw_proto::pyjson::loads(line).expect("WAL 每列為 JSON"))
        .collect()
}

fn issue312_mirror_bytes(rig: &Issue312HumanRig) -> Vec<u8> {
    rig.service
        .wfs
        .contents(&rig.service.wal.mirror_path())
        .expect("raw.mirror.log")
}

fn issue312_event_entries(rig: &Issue312HumanRig) -> Vec<PyValue> {
    match rig.service.call("event.tail", r#"{"n":-1}"#).get("entries") {
        Some(PyValue::List(rows)) => rows.clone(),
        other => panic!("event.tail entries: {other:?}"),
    }
}

/// event 屏障：只有屏障規則會命中的一行，直接餵給 EventEngine，不經 UART、不進 WAL。
const ISSUE312_EVENT_BARRIER_TEXT: &str = "i312-event-barrier";
/// 屏障那一行帶的 `wal_seq`；遠大於測試裡任何一筆 WAL 的 seq。
const ISSUE312_EVENT_BARRIER_SEQ: u64 = 4_000_000_000;

/// 表定的命中筆數：`expected_rx`（邊界之後的外部 RX 串流）中，以 `\n` 結尾且含 `***` 的行數。
/// 最後沒有行尾的殘行（prompt）尚未成行，不計。邊界之前留在 engine 行緩衝的殘行是未遮罩的提示字樣，不影響計數。
fn issue312_masked_line_count(expected_rx: &str) -> usize {
    expected_rx
        .split('\n')
        .rev()
        .skip(1)
        .filter(|line| line.contains("***"))
        .count()
}

/// event 出口：邊界之後的命中（`match_recorded`）逐筆精確比對，回傳遮罩規則各筆命中的 `wal_seq`。
///
/// EventEngine 把收到的 RX（與 WAL 的 RX 列一一對應）依 `\n` 切成完整行，依序交給單一 matcher 執行緒；
/// 一條規則對一行至多命中一次，命中紀錄的 `wal_seq` 是「含該行行尾的那一筆 RX 列」。預期清單因此可由
/// WAL 的 RX 列直接推得：邊界之後完成、且含 `***` 的每一行各一筆。
///
/// matcher 與 reader 非同步。比對前先送一行屏障：它排在所有 RX 行之後，屏障規則的命中出現時，
/// 之前的每一行都已求值完畢，筆數不會因時序多一筆或少一筆。
///
/// 屏障必須晚於最後一段 RX 進入 EventEngine。reader 對每一段 RX 依序寫 WAL、通知 observer（EventEngine）、
/// 發布 RxWindow，最後才交給 console hub；「WAL 已有該列」不代表 observer 已收到。所以送屏障之前先確認：
/// - line console 在邊界之後的完整內容等於 `console_after_mark`（最後一段 RX 已送到 console）；
/// - WAL 在邊界之後的每一筆 RX 列都依序出現在這份內容裡（WAL 沒有 console 還沒收到的 RX 列）。
/// 兩者成立時，用來推算預期命中的每一筆 RX 列都已通過 observer。
fn issue312_assert_events_exact(
    rig: &Issue312HumanRig,
    mark: &Issue312SinkMark,
    line_console: &sw_pal::fakes::console::FakeConsoleRef,
    console_after_mark: &str,
    expected_masked_lines: usize,
) -> Vec<i64> {
    issue312_console_delta_exact(
        line_console,
        mark,
        console_after_mark,
        "送 event 屏障前 line console 已收到最後一段 RX",
    );
    // 由 WAL 的 RX 列推出預期命中；`pending` 是 engine 行緩衝目前的殘行。
    let mut pending: Vec<u8> = Vec::new();
    let mut expected: Vec<(String, String, i64)> = Vec::new();
    let mut console_cursor = 0;
    for (index, row) in issue312_wal_rows(rig).into_iter().enumerate() {
        if row.get("dir").and_then(PyValue::as_str) != Some("RX") {
            continue;
        }
        let payload = row
            .get("payload_b64")
            .and_then(PyValue::as_str)
            .and_then(|payload| a2b_base64_lenient(payload.as_bytes()).ok())
            .expect("WAL RX 列的 payload");
        let seq = row.get("seq").and_then(PyValue::as_i64).expect("WAL RX 列的 seq");
        if index >= mark.wal_rows {
            let text = String::from_utf8_lossy(&payload).into_owned();
            let found = console_after_mark[console_cursor..].find(text.as_str());
            assert!(
                found.is_some(),
                "WAL 的 RX 列 seq={seq} {text:?} 尚未依序送到 line console：{console_after_mark:?}"
            );
            console_cursor += found.unwrap_or_default() + text.len();
        }
        for byte in payload {
            if byte != b'\n' {
                pending.push(byte);
                continue;
            }
            if index >= mark.wal_rows && pending.windows(3).any(|part| part == b"***") {
                expected.push(("o.i312-masked-0".to_string(), "***".to_string(), seq));
            }
            pending.clear();
        }
    }
    assert_eq!(
        expected.len(),
        expected_masked_lines,
        "邊界之後含遮罩的完整行數應等於情況表的預期：{expected:?}"
    );
    let masked_seqs = expected.iter().map(|(_, _, seq)| *seq).collect::<Vec<_>>();

    // 屏障行＝目前的殘行接上屏障字樣；殘行若含遮罩，遮罩規則也會對這一行命中一次（規則依登記順序求值）。
    let barrier_rule = format!(
        r#"{{"schema_version":1,"owner":"o","name":"i312-barrier","kind":"tool","selectors":["COM0"],"pattern":{{"kind":"contains","value":"{ISSUE312_EVENT_BARRIER_TEXT}"}},"handler":{{"exec":["true"]}}}}"#
    );
    let response = rig.service.call("event.rule_set", &barrier_rule);
    assert_eq!(
        response.get("ok"),
        Some(&PyValue::Bool(true)),
        "event 屏障規則：{response:?}"
    );
    if pending.windows(3).any(|part| part == b"***") {
        expected.push((
            "o.i312-masked-0".to_string(),
            "***".to_string(),
            ISSUE312_EVENT_BARRIER_SEQ as i64,
        ));
    }
    expected.push((
        "o.i312-barrier".to_string(),
        ISSUE312_EVENT_BARRIER_TEXT.to_string(),
        ISSUE312_EVENT_BARRIER_SEQ as i64,
    ));
    rig._event
        .as_ref()
        .expect("issue312 rig 的 EventEngine")
        .engine
        .feed_rx(
            "COM0",
            format!("{ISSUE312_EVENT_BARRIER_TEXT}\n").as_bytes(),
            ISSUE312_EVENT_BARRIER_SEQ,
        );
    let recorded = || {
        issue312_event_entries(rig)
            .into_iter()
            .skip(mark.events)
            .filter(|row| row.get("type").and_then(PyValue::as_str) == Some("match_recorded"))
            .map(|row| {
                (
                    row.get("rule_id").and_then(PyValue::as_str).unwrap_or("").to_string(),
                    row.get("matched_text").and_then(PyValue::as_str).unwrap_or("").to_string(),
                    row.get("wal_seq").and_then(PyValue::as_i64).unwrap_or(-1),
                )
            })
            .collect::<Vec<_>>()
    };
    support::wait_until_within("event 屏障行已由 matcher 求值", Duration::from_secs(3), || {
        recorded().iter().any(|(rule_id, _, _)| rule_id == "o.i312-barrier")
    });
    assert_eq!(
        recorded(),
        expected,
        "event 在邊界之後的命中：遮罩規則每個含遮罩的完整行各一筆，最後是屏障"
    );
    masked_seqs
}

/// line console 已收到 Enter 的本地回顯（單一 `\r`）；之後它只會再收到 DUT 的 RX。
fn issue312_wait_console_enter_echo(
    console: &sw_pal::fakes::console::FakeConsoleRef,
    before_input: usize,
) {
    support::wait_until_within("line console 收到 Enter 回顯", Duration::from_secs(3), || {
        console.written().len() > before_input
    });
    assert_eq!(
        String::from_utf8_lossy(&console.written()[before_input..]),
        "\r",
        "密碼行送出後、DUT 回覆前，line console 只多一個 Enter 回顯"
    );
}

/// 在推送密碼回覆之前記下各出口的邊界。
fn issue312_mark_sinks(
    rig: &Issue312HumanRig,
    raw_console: &sw_pal::fakes::console::FakeConsoleRef,
    line_console: &sw_pal::fakes::console::FakeConsoleRef,
    log_path: &str,
) -> Issue312SinkMark {
    Issue312SinkMark {
        line_console: line_console.written().len(),
        raw_console: raw_console.written().len(),
        wal_rows: issue312_wal_rows(rig).len(),
        mirror: issue312_mirror_bytes(rig).len(),
        agent_log: std::fs::read(Path::new(log_path)).expect("agent log").len(),
        events: issue312_event_entries(rig).len(),
    }
}

/// 邊界之後的 WAL：（RX payload 串接, TX payload 串接, 全部列 payload 依序串接, 第一筆 RX 列的 seq）。
fn issue312_wal_delta(
    rig: &Issue312HumanRig,
    mark: &Issue312SinkMark,
) -> (String, String, Vec<u8>, Option<PyValue>) {
    let mut rx = Vec::new();
    let mut tx = Vec::new();
    let mut all = Vec::new();
    let mut first_rx_seq = None;
    for row in issue312_wal_rows(rig).into_iter().skip(mark.wal_rows) {
        let payload = row
            .get("payload_b64")
            .and_then(PyValue::as_str)
            .and_then(|payload| a2b_base64_lenient(payload.as_bytes()).ok())
            .unwrap_or_default();
        all.extend_from_slice(&payload);
        match row.get("dir").and_then(PyValue::as_str) {
            Some("RX") => {
                if first_rx_seq.is_none() {
                    first_rx_seq = row.get("seq").cloned();
                }
                rx.extend_from_slice(&payload);
            }
            Some("TX") => tx.extend_from_slice(&payload),
            _ => {}
        }
    }
    (
        String::from_utf8_lossy(&rx).into_owned(),
        String::from_utf8_lossy(&tx).into_owned(),
        all,
        first_rx_seq,
    )
}

/// 等 line console 在邊界之後至少收到 `expected` 那麼多位元組（事件：位元組已送達），再取完整內容比對。
fn issue312_console_delta_exact(
    line_console: &sw_pal::fakes::console::FakeConsoleRef,
    mark: &Issue312SinkMark,
    expected: &str,
    label: &str,
) {
    support::wait_until_within(label, Duration::from_secs(3), || {
        line_console.written().len() >= mark.line_console + expected.len()
    });
    assert_eq!(
        String::from_utf8_lossy(&line_console.written()[mark.line_console..]),
        expected,
        "{label}: line console 在邊界之後的完整內容"
    );
}

/// 密碼回覆已完整發布、agent command 的 write 仍停在 OS submit 之前：
/// line console 與 WAL 的 RX 列在邊界之後的完整內容，精確等於這一列預期的外部形狀。
fn issue312_assert_password_reply_sinks_exact(
    rig: &Issue312HumanRig,
    mark: &Issue312SinkMark,
    line_console: &sw_pal::fakes::console::FakeConsoleRef,
    expected: &str,
) {
    issue312_console_delta_exact(line_console, mark, expected, "密碼回覆的外部形狀");
    let (wal_rx, _, _, _) = issue312_wal_delta(rig, mark);
    assert_eq!(wal_rx, expected, "WAL 的 RX 列在邊界之後的完整內容");
}

/// 測試結束前：每個有檢查的外部出口在邊界之後的完整內容。
/// - line console、WAL RX 列：等於預期的 RX 串流（密碼回覆的外部形狀加後續 agent 回覆）；
/// - 已 detach 的 raw console：記邊界之前已由 hub 關閉（`issue312_detach_console_closed`），沒有新增；
/// - WAL TX 列：只有密碼行的換行（secret 本身只記 META）與 agent command；
/// - mirror：等於 WAL 各列 payload 依序串接；
/// - agent log：這些回覆都落在前景操作期間，capture 不寫入，沒有新增；
/// - event：邊界之後的命中逐筆精確（`issue312_assert_events_exact`）：每個含遮罩的完整行各一筆、
///   matched_text 為 `***`、`wal_seq` 指向含該行行尾的 RX 列；第一筆指向帶遮罩 echo 的那一筆 RX 列。
#[allow(clippy::too_many_arguments)]
fn issue312_assert_sinks_exact(
    rig: &Issue312HumanRig,
    mark: &Issue312SinkMark,
    raw_console: &sw_pal::fakes::console::FakeConsoleRef,
    line_console: &sw_pal::fakes::console::FakeConsoleRef,
    log_path: &str,
    expected_rx: &str,
    expected_tx: &str,
) {
    issue312_console_delta_exact(line_console, mark, expected_rx, "結束前的外部 RX 串流");
    // raw console 在記邊界之前已由 hub 關閉，不在 fan-out 名單內；line console 已收到完整串流，
    // 表示 hub 對這些 RX 的 fan-out 都已做完。
    assert!(raw_console.closed(), "已 detach 的 console 必須已由 ConsoleHub 關閉");
    assert_eq!(
        String::from_utf8_lossy(&raw_console.written()[mark.raw_console..]),
        "",
        "已 detach 的 console 在邊界之後不得再收到輸出"
    );
    let (wal_rx, wal_tx, wal_all, first_rx_seq) = issue312_wal_delta(rig, mark);
    assert_eq!(wal_rx, expected_rx, "WAL 的 RX 列在邊界之後的完整內容");
    assert_eq!(wal_tx, expected_tx, "WAL 的 TX 列在邊界之後的完整內容");
    assert_eq!(
        String::from_utf8_lossy(&issue312_mirror_bytes(rig)[mark.mirror..]),
        String::from_utf8_lossy(&wal_all),
        "mirror 在邊界之後的完整內容等於 WAL 各列 payload 依序串接"
    );
    let agent_log = std::fs::read(Path::new(log_path)).expect("agent log");
    assert_eq!(
        String::from_utf8_lossy(&agent_log[mark.agent_log..]),
        "",
        "agent log 在前景操作期間不寫入"
    );
    let masked_seqs = issue312_assert_events_exact(
        rig,
        mark,
        line_console,
        expected_rx,
        issue312_masked_line_count(expected_rx),
    );
    assert_eq!(
        masked_seqs.first().copied(),
        first_rx_seq.as_ref().and_then(PyValue::as_i64),
        "第一筆 event 命中指向帶遮罩 echo 的 RX 列"
    );
}

/// 密碼窗口內的回覆：非 CR/LF 位元組一律換成等長星號。
fn issue312_mask_non_crlf(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|byte| match byte {
            b'\r' => '\r',
            b'\n' => '\n',
            _ => '*',
        })
        .collect()
}

/// human 密碼行的 OS submit 已返回、TX 邊界已登錄：generation 前進一次、pending 成立、
/// 邊界等於目前 RxWindow 尾端（之後發布的 RX 全部在邊界之後）、在途數為 1。回傳（視窗尾端, 已讀 bytes）。
fn issue312_assert_human_boundary_registered(rx: &RxShared, generation_before: u64) -> (u64, u64) {
    let human = rx.human_tx_state();
    let window_end = rx.snapshot_len();
    assert_eq!(
        human.generation,
        generation_before + 1,
        "human TX 邊界應已登錄一次：{human:?}"
    );
    assert!(human.pending_human, "邊界登錄後 human 行為 pending：{human:?}");
    assert_eq!(
        human.rx_offset, window_end,
        "邊界等於 DUT 回覆發布前的 RxWindow 尾端：{human:?}"
    );
    assert_eq!(rx.human_in_flight_for_test(), 1, "writer 尚未回報，human 行仍在途");
    (window_end, rx.total_bytes())
}

/// 等 human 在途 guard 釋放（與 pending 結算在同一臨界區）；逾時只作安全網。
fn issue312_wait_human_guard_released(rx: &RxShared) {
    support::wait_until_within("human 在途 guard 釋放", Duration::from_secs(3), || {
        rx.human_in_flight_for_test() == 0
    });
}

fn issue312_command_row(rig: &Issue312HumanRig, cmd_id: &str) -> sw_proto::pyjson::PyDict {
    let response = rig
        .service
        .call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
    match response.get("command") {
        Some(PyValue::Dict(row)) => row.clone(),
        other => panic!("command.get 應回 command record：{other:?}"),
    }
}

fn issue312_command_status(rig: &Issue312HumanRig, cmd_id: &str) -> String {
    issue312_command_row(rig, cmd_id)
        .get("status")
        .and_then(PyValue::as_str)
        .unwrap_or("missing")
        .to_string()
}

/// 已完成的 agent command：無錯誤碼、非 partial、stdout 為精確值。
fn issue312_assert_command_done_exact(rig: &Issue312HumanRig, cmd_id: &str, stdout: &str) {
    let row = issue312_command_row(rig, cmd_id);
    assert_eq!(row.get("status"), Some(&PyValue::from("done")), "{row:?}");
    assert!(
        matches!(row.get("error_code"), None | Some(PyValue::Null)),
        "prompt 完成不得記為 timeout：{row:?}"
    );
    assert_eq!(row.get("partial"), Some(&PyValue::Bool(false)), "{row:?}");
    assert_eq!(row.get("stdout"), Some(&PyValue::from(stdout)), "{row:?}");
}

fn issue312_assert_forced_prompt_before_writer_report(
    prompt_regex: &str,
    password_reply: &'static [u8],
    password_reply_window: &'static [u8],
    password_reply_tail: &'static [u8],
    agent_reply: &'static [u8],
    label: &str,
) {
    let rig = build_issue312_human_rig_with_prompt_regex(
        true,
        false,
        30,
        Vec::new(),
        prompt_regex,
    );
    let log_path = start_log(&rig.service);
    issue312_set_event_probes(&rig, &["vim"]);
    let (raw_id, raw_console) = issue312_attach_console(&rig);
    let (line_id, line_console) = issue312_attach_console(&rig);
    issue312_detach_console_closed(&rig, &raw_id, &raw_console);
    rig.device.clear_replies();
    let rx = issue312_rx_window_for_test(&rig);

    let rx_before_prompt = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_before_prompt + b"\r\nPassword: ".len(),
        "reader 收到受控交錯測試的 password prompt",
    );
    issue312_wait_console_prompt(&line_console, b"Password: ");

    let expected_password_reply_len = password_reply.len();
    let expected_first_rx = String::from_utf8_lossy(password_reply_window).into_owned();
    let mut expected_rx = expected_first_rx.clone();
    let generation_before = rx.human_tx_state().generation;
    rig.device
        .script_write(vec![FakeWriteStep::BlockForever]);
    let _release_block = Issue312ReleaseBlockOnDrop(rig.device.clone());
    let tx_start = rig.device.tx_len();
    let console_before_input = line_console.written().len();
    line_console.push_input(b"vim\r");
    // BlockForever 進入阻塞＝OS submit 已返回＝human TX 邊界已登錄；DUT 回覆在這之後才由測試送出，
    // 不再於 write 內產生，reader 發布與邊界登錄的先後因此固定。
    rig.device.wait_blocked();
    issue312_wait_tx(&rig.device, tx_start + b"vim\n".len(), "writer 已送出密碼行並停在回報前");
    let (rx_before_reply, rx_total_before_reply) =
        issue312_assert_human_boundary_registered(&rx, generation_before);
    issue312_wait_console_enter_echo(&line_console, console_before_input);
    let sink_mark = issue312_mark_sinks(&rig, &raw_console, &line_console, &log_path);
    // 整個回覆都在密碼窗口內（行尾尚未結算）：外部出口全部以等長星號發布。
    let external_reply = issue312_mask_non_crlf(&[password_reply, password_reply_tail].concat());
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(password_reply);
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + expected_password_reply_len,
        label,
    );
    let first_window = issue312_wait_rx_window_published(
        &rx,
        rx_before_reply,
        rx_total_before_reply,
        expected_password_reply_len,
        "遮罩 echo 與第一段 prompt 已發布到內部 RxWindow",
    );
    if !password_reply_tail.is_empty() {
        let tail_rx_start = rig.device.rx_bytes_read();
        let tail_window_start = rx.snapshot_len();
        let tail_total_before = rx.total_bytes();
        let tail_text = String::from_utf8_lossy(password_reply_tail).into_owned();
        rig.device.push_rx(password_reply_tail);
        wait_controlled_rx(
            &rig.service,
            &rig.device,
            tail_rx_start + password_reply_tail.len(),
            "reader 已消耗 writer 回報前的後續 prompt 尾隨空白 chunk",
        );
        let _tail_window = issue312_wait_rx_window_published(
            &rx,
            tail_window_start,
            tail_total_before,
            password_reply_tail.len(),
            "reader 已把後續尾隨空白 chunk 發布到內部 RxWindow",
        );
        expected_rx.push_str(&tail_text);
    }
    assert!(
        first_window.contains(&expected_first_rx),
        "遮罩 echo 與第一段 prompt 發布內容不符，預期 {password_reply_window:?}，實際視窗 {:?}",
        first_window.replace("vim", "***")
    );
    issue312_wait_rx_window_contains(
        &rx,
        rx_before_reply,
        rx_total_before_reply,
        expected_password_reply_len + password_reply_tail.len(),
        &expected_rx,
        "writer 釋放前，完整遮罩 echo 與 prompt 已發布到內部 RxWindow",
    );
    assert!(
        rx.human_tx_state().pending_human,
        "writer 尚未回報，已發布的 prompt 不得提前結清 pending"
    );
    issue312_assert_all_sinks_masked(
        &rig,
        &["vim"],
        &[&raw_console, &line_console],
        &log_path,
    );

    let agent_reply_window = String::from_utf8_lossy(agent_reply).into_owned();
    let expected_prompt = agent_reply_window
        .rsplit("\r\n")
        .next()
        .expect("agent 回覆最後一行為 prompt")
        .to_string();
    let agent_reply = agent_reply.to_vec();
    rig.device
        .on_tx_match("^agent-after-312$", Box::new(move |_| agent_reply.clone()));
    // RX 基準與診斷基準都在提交前取得：human 行仍在途，agent command 不可能已送出。
    let agent_rx_start = rx.snapshot_len();
    let agent_rx_total_start = rx.total_bytes();
    let completion_wait_started_before = rx.regex_wait_starts_for_test();
    let snapshot_progress_before = rx.snapshot_wait_progress_for_test();
    let prompt_evidence_before = rx.prompt_evidence_literal_for_test();
    let prompt_evidence_at_submit = prompt_evidence_before.clone();
    let agent_has_echo = agent_reply_window.starts_with("agent-after-312\r\n");
    // agent command 的 write 先停在 OS submit 之前（既有 PauseBeforeSubmit）：
    // guard 釋放時的 pending 要在 agent TX 與其回覆出現之前核對，回覆裡的 prompt 會讓 pending 結案。
    rig.device
        .script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let _release_agent_pause = Issue312ReleasePauseOnDrop(rig.device.clone());
    let submitted = rig.service.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"agent-after-312","source":"agent:issue312-forced-order","timeout_s":30}"#,
    );
    assert_eq!(submitted.get("ok"), Some(&PyValue::Bool(true)), "{submitted:?}");
    let cmd_id = submitted
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("後續 agent command cmd_id")
        .to_string();
    assert_eq!(
        rig.device.tx_len(),
        tx_start + b"vim\n".len(),
        "human 行在途時提交的 agent command 不得先送出"
    );

    rig.device.release_block();
    issue312_wait_secret_writer_report(&rig, &line_id, 1);
    issue312_wait_human_guard_released(&rx);
    assert!(
        !rx.human_tx_state().pending_human,
        "prompt 全部在 human TX 邊界之後，guard 釋放時必須結清 pending"
    );
    issue312_assert_password_reply_sinks_exact(&rig, &sink_mark, &line_console, &external_reply);
    issue312_release_held_agent_write(&rig, tx_start + b"vim\n".len());
    issue312_wait_tx_and_command_done(
        &rig,
        &rx,
        Issue312AgentCompletion {
            cmd_id: &cmd_id,
            tx_before: tx_start,
            expected_tx_len: tx_start + b"vim\nagent-after-312\n".len(),
            rx_after: agent_rx_start,
            rx_total_before: agent_rx_total_start,
            agent_reply_bytes: agent_reply_window.len(),
            expected_agent_reply: &agent_reply_window,
            completion_wait_started_before,
            snapshot_progress_before,
            prompt_evidence_before,
        },
        "writer 回報後，在途時提交的 agent command 已送出並完成",
    );
    issue312_assert_command_done_exact(&rig, &cmd_id, "result-312");
    if agent_has_echo {
        assert_eq!(
            rx.prompt_evidence_literal_for_test().as_deref(),
            Some(expected_prompt.as_str()),
            "agent command 完成後 prompt evidence 為密碼行之後的 prompt"
        );
    } else {
        assert_eq!(
            rx.prompt_evidence_literal_for_test(),
            prompt_evidence_at_submit,
            "無 echo 的完成不學習 prompt evidence"
        );
    }
    issue312_wait_tx(
        &rig.device,
        tx_start + b"vim\nagent-after-312\n".len(),
        "human writer 回報後 agent command 已送出",
    );
    issue312_assert_secret_wal(&rig, "vim", &line_id, b"\n");
    issue312_assert_all_sinks_masked(
        &rig,
        &["vim"],
        &[&raw_console, &line_console],
        &log_path,
    );
    issue312_assert_sinks_exact(
        &rig,
        &sink_mark,
        &raw_console,
        &line_console,
        &log_path,
        &format!("{external_reply}{agent_reply_window}"),
        "\nagent-after-312\n",
    );
}

#[test]
fn issue312_line_buffer_bcm_prompt_trailing_space_before_writer_report_completes() {
    issue312_assert_forced_prompt_before_writer_report(
        r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
        b"vim\r\nrouter> ",
        b"***\r\nrouter> ",
        b"",
        b"agent-after-312\r\nresult-312\r\nrouter> ",
        "BCM 尾隨空白 prompt 已在 writer 回報前由 reader 處理",
    );
}

#[test]
fn issue312_line_buffer_prompt_after_intermediate_line_before_writer_report_completes() {
    issue312_assert_forced_prompt_before_writer_report(
        "(?m)^root@t:/# ",
        b"vim\r\nWelcome\r\nroot@t:/# ",
        b"***\r\n*******\r\nroot@t:/# ",
        b"",
        b"agent-after-312\r\nresult-312\r\nroot@t:/# ",
        "一般輸出行後的 prompt 已在 writer 回報前由 reader 處理",
    );
}

#[test]
fn issue312_line_buffer_bcm_prompt_trailing_space_next_chunk_completes() {
    issue312_assert_forced_prompt_before_writer_report(
        r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$",
        b"vim\r\nrouter>",
        b"***\r\nrouter>",
        b" ",
        b"agent-after-312\r\nresult-312\r\nrouter> ",
        "BCM prompt 尾隨空白在後續 RX chunk 到達",
    );
}

struct Issue312ReleasePauseOnDrop(sw_pal::fakes::serial::FakeDevice);

impl Drop for Issue312ReleasePauseOnDrop {
    fn drop(&mut self) {
        self.0.release_pause();
    }
}

/// writer 送出 human 回報前停一次（既有 test-fakes 掛鉤）；回傳（已到達, 釋放）。
fn issue312_hold_writer_before_human_report(rx: &RxShared) -> (Receiver<()>, Sender<()>) {
    let (reached_tx, reached_rx) = crossbeam_channel::bounded::<()>(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded::<()>(1);
    let used = Arc::new(AtomicBool::new(false));
    rx.set_human_tx_report_hook_for_test(Some(Arc::new(move || {
        if used.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = reached_tx.send(());
        // 測試決定性（二）T3：刻意停住的 writer 宣告為 stall。
        let _ = sw_pal::fakes::settle::stall_recv("issue312 writer human 回報前停住", &release_rx);
    })));
    (reached_rx, release_tx)
}

fn issue312_advance_fake_clock(rig: &Issue312HumanRig, seconds: u64) {
    for _ in 0..seconds {
        rig.service.clock.advance(Duration::from_secs(1));
        rig.service.mgr.on_tick();
    }
}

/// agent command 的 write 已停在 OS submit 之前：human 密碼行已結案（不需推進時鐘），agent 尚未送出任何 byte。
/// 核對後放行。
fn issue312_release_held_agent_write(rig: &Issue312HumanRig, tx_before_agent: usize) {
    assert!(
        rig.device.wait_paused(Duration::from_secs(3)),
        "agent command 的 write 未到達 OS submit 前停點（human 密碼行尚未結案）"
    );
    assert_eq!(
        rig.device.tx_len(),
        tx_before_agent,
        "停點上 agent command 尚未送出任何 byte"
    );
    rig.device.release_pause();
}

/// 等 completion evaluator「接受」一份快照（已判定、未過期、仍為 running 的那一輪），
/// 其內容等於 `expected_text` 且接受當下的 FakeClock 為 `expected_mono_ns`。
/// 連續兩次都符合才返回：第二次那一輪的期限檢查必然在第一次接受之後，排除時鐘推進前就已開始的一輪。
/// 用的是既有掛鉤 `set_snapshot_wait_accepted_hook_for_test`；逾時只作安全網。
fn issue312_wait_accepted_snapshot(
    rig: &Issue312HumanRig,
    rx: &RxShared,
    expected_text: &str,
    expected_mono_ns: u64,
    label: &str,
) {
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    let mut qualified = 0;
    let mut last = (String::new(), 0u64);
    while qualified < 2 {
        let (accepted_tx, accepted_rx) = crossbeam_channel::bounded::<(String, u64)>(1);
        let clock = rig.service.clock.clone();
        rx.set_snapshot_wait_accepted_hook_for_test(Some(Arc::new(
            move |snapshot: &sw_core::uart_bridge::RxSnapshot| {
                let _ = accepted_tx.try_send((snapshot.text.clone(), clock.mono_ns()));
            },
        )));
        // 評估器只在有事件時醒來；沒有新資料時須主動要求重看，才有第二次接受。
        rx.wake_snapshot_observer_for_test();
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        match accepted_rx.recv_timeout(remaining) {
            Ok(accepted) => {
                if accepted.0 == expected_text && accepted.1 == expected_mono_ns {
                    qualified += 1;
                } else {
                    qualified = 0;
                }
                last = accepted;
            }
            Err(_) => {
                rx.set_snapshot_wait_accepted_hook_for_test(None);
                panic!(
                    "{label}: evaluator 未接受預期快照（text={expected_text:?}, mono_ns={expected_mono_ns}），最後一次接受 {last:?}"
                );
            }
        }
    }
}

/// 密碼回覆第二段（prompt 的尾隨空白）到達的時機。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Issue312TailTiming {
    /// OS submit 返回之前：與第一段一樣早於 human TX 邊界登錄。
    BeforeTxBoundary,
    /// human TX 邊界已登錄、write 已返回，密碼窗口行尾尚未結算。
    BeforeLineFinish,
    /// 行尾已結算，writer 尚未回報（在途 guard 仍在）。
    BeforeWriterReport,
    /// writer 已回報、在途 guard 已釋放。
    AfterWriterReport,
}

struct Issue312EarlyPromptCase {
    prompt_regex: &'static str,
    /// 密碼行之後 DUT 的 prompt（含尾隨空白）。
    prompt: &'static str,
    /// 去掉尾隨空白的第一段是否已符合 prompt regex（BCM 類為 true；要求尾隨空白的 shell 類為 false）。
    head_matches_regex: bool,
    /// `Some`：尾隨空白在下一個 chunk，於該時機到達；`None`：整個回覆同一個 chunk。
    tail: Option<Issue312TailTiming>,
    /// agent command 的回覆是否帶自身 echo。
    agent_echo: bool,
}

/// 密碼回覆的第一段在 human 密碼行的 OS submit 返回之前（TX 邊界尚未登錄）就由 reader 處理。
/// BC-22：human pending 只由「整行都在邊界之後」的 prompt 結案。
/// - prompt 行首已進 RxWindow 才登錄邊界：pending 不結案，下一筆 agent command 帶著起點 pending——
///   有 echo 且尾端等於已知字面則完成；否則 30 秒期限回 PROMPT_TIMEOUT、partial、零救援，且只影響一筆。
/// - 第一段還不是 prompt（regex 要求尾隨空白）：reader 把它留在候選區，尾隨空白到了才整行進 RxWindow，
///   行首不早於邊界，pending 照常結案，下一筆 agent command 正常完成。
fn issue312_assert_prompt_before_human_tx_boundary(case: Issue312EarlyPromptCase) {
    let prompt = case.prompt;
    let known_prompt = prompt == PROMPT;
    let split = case.tail.is_some();
    let head = prompt.trim_end_matches(' ');
    let first_chunk = if split {
        format!("vim\r\n{head}")
    } else {
        format!("vim\r\n{prompt}")
    };
    let window_full = format!("***\r\n{prompt}");
    let window_after_first = if !split {
        window_full.clone()
    } else if case.head_matches_regex {
        format!("***\r\n{head}")
    } else {
        "***\r\n".to_string()
    };
    let tail_before_boundary = case.tail == Some(Issue312TailTiming::BeforeTxBoundary);
    // prompt 行首在邊界之前就進了 RxWindow → 這個 prompt 永遠不能替 human 行結案。
    let pending_stays = !split || case.head_matches_regex || tail_before_boundary;
    let pending_at_guard_release =
        pending_stays || case.tail == Some(Issue312TailTiming::AfterWriterReport);
    let external_masked = if split
        && case.head_matches_regex
        && !tail_before_boundary
        && case.tail != Some(Issue312TailTiming::BeforeLineFinish)
    {
        // 第一段在密碼窗口內全遮；行尾結算後才到的尾隨空白不在窗口內。
        format!("***\r\n{} ", "*".repeat(head.len()))
    } else {
        format!("***\r\n{}", "*".repeat(prompt.len()))
    };

    let rig = build_issue312_human_rig_with_prompt_regex(
        true,
        false,
        30,
        Vec::new(),
        case.prompt_regex,
    );
    let log_path = start_log(&rig.service);
    issue312_set_event_probes(&rig, &["vim"]);
    let (raw_id, raw_console) = issue312_attach_console(&rig);
    let (line_id, line_console) = issue312_attach_console(&rig);
    issue312_detach_console_closed(&rig, &raw_id, &raw_console);
    rig.device.clear_replies();
    let rx = issue312_rx_window_for_test(&rig);

    let rx_before_prompt = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_before_prompt + b"\r\nPassword: ".len(),
        "reader 收到 password prompt",
    );
    issue312_wait_console_prompt(&line_console, b"Password: ");
    let console_before = line_console.written().len();
    let evidence_before = rx.prompt_evidence_literal_for_test();

    // 推一段密碼回覆並等 reader 處理完：raw bytes 已讀、RxWindow 尾端到達預期位置、內容精確相符。
    let reply_start = rx.snapshot_len();
    let publish = |bytes: &[u8], window: &str, label: &str| {
        let total = rx.total_bytes();
        let rx_start = rig.device.rx_bytes_read();
        rig.device.push_rx(bytes);
        wait_controlled_rx(&rig.service,&rig.device, rx_start + bytes.len(), label);
        assert!(
            rx.wait_for_reader_snapshot_for_test(
                total + bytes.len() as u64,
                reply_start + window.chars().count() as u64,
                Duration::from_secs(3),
            ),
            "{label}: reader 未發布，實際視窗 {:?}",
            rx.text_from(reply_start)
        );
        assert_eq!(rx.text_from(reply_start), window, "{label}: 內部 RxWindow 內容");
    };

    let generation_before = rx.human_tx_state().generation;
    let hold_before_line_finish = case.tail == Some(Issue312TailTiming::BeforeLineFinish);
    let (os_reached_tx, os_reached) = crossbeam_channel::bounded::<()>(1);
    let (os_release, os_release_rx) = crossbeam_channel::bounded::<()>(1);
    if hold_before_line_finish {
        // 同一次 write 要先停在 OS submit 內、再停在行尾結算前：BlockForever 加既有的 on_os_submit 掛鉤。
        let used = Arc::new(AtomicBool::new(false));
        rig.device.on_os_submit(Box::new(move || {
            if used.swap(true, Ordering::SeqCst) {
                return;
            }
            let _ = os_reached_tx.send(());
            // 測試決定性（二）T3：刻意停在 OS submit 內的 writer 宣告為 stall。
            let _ = sw_pal::fakes::settle::stall_recv("issue312 OS submit 內停住", &os_release_rx);
        }));
        rig.device
            .script_write(vec![FakeWriteStep::BlockForever]);
    } else {
        rig.device
            .script_write(vec![FakeWriteStep::PauseInsideSubmit]);
    }
    let _release_block = Issue312ReleaseBlockOnDrop(rig.device.clone());
    let _release_pause = Issue312ReleasePauseOnDrop(rig.device.clone());
    let (report_reached, report_release) = issue312_hold_writer_before_human_report(&rx);
    let tx_start = rig.device.tx_len();
    line_console.push_input(b"vim\r");
    // writer 停在 OS submit 內：密碼窗口已開、TX 邊界尚未登錄。
    if hold_before_line_finish {
        os_reached
            .recv_progress(Duration::from_secs(3))
            .expect("writer 未進入密碼行的 OS submit");
    } else {
        assert!(
            rig.device.wait_paused(Duration::from_secs(3)),
            "writer 未進入密碼行的 OS submit"
        );
    }
    assert_eq!(
        rx.human_tx_state().generation,
        generation_before,
        "OS submit 返回前 human TX 邊界尚未登錄"
    );
    assert_eq!(rx.human_in_flight_for_test(), 1, "human 行在途");
    issue312_wait_console_enter_echo(&line_console, console_before);
    let sink_mark = issue312_mark_sinks(&rig, &raw_console, &line_console, &log_path);
    publish(
        first_chunk.as_bytes(),
        &window_after_first,
        "OS submit 返回前的密碼回覆第一段",
    );
    issue312_assert_all_sinks_masked(
        &rig,
        &["vim"],
        &[&raw_console, &line_console],
        &log_path,
    );
    if tail_before_boundary {
        publish(b" ", &window_full, "OS submit 返回前到達的尾隨空白");
    }
    let boundary = reply_start
        + if tail_before_boundary {
            window_full.chars().count() as u64
        } else {
            window_after_first.chars().count() as u64
        };
    let assert_boundary = |label: &str| {
        let human = rx.human_tx_state();
        assert_eq!(human.generation, generation_before + 1, "{label}: {human:?}");
        assert!(human.pending_human, "{label}: {human:?}");
        assert_eq!(
            human.rx_offset, boundary,
            "{label}: human TX 邊界在邊界登錄前已發布的回覆之後：{human:?}"
        );
    };

    if hold_before_line_finish {
        os_release.send(()).expect("釋放 OS submit 停點");
        // BlockForever 進入阻塞＝邊界已登錄、write 未返回、行尾未結算。
        rig.device.wait_blocked();
        assert_boundary("write 返回前");
        publish(b" ", &window_full, "行尾結算前到達的尾隨空白");
        assert!(rx.human_tx_state().pending_human, "在途期間 pending 不得結清");
        rig.device.release_block();
    } else {
        rig.device.release_pause();
    }
    // writer 已寫出、行尾已結算，停在回報前。
    report_reached
        .recv_progress(Duration::from_secs(3))
        .expect("writer 到達 human 回報前停點");
    assert_boundary("writer 回報前");
    issue312_wait_tx(&rig.device, tx_start + b"vim\n".len(), "密碼行已交 OS");
    if case.tail == Some(Issue312TailTiming::BeforeWriterReport) {
        publish(b" ", &window_full, "writer 回報前到達的尾隨空白");
        assert!(rx.human_tx_state().pending_human, "在途期間 pending 不得結清");
    }

    let (agent_reply, second_reply) = if case.agent_echo {
        (
            format!("agent-after-312\r\nresult-312\r\n{prompt}"),
            format!("agent-second-312\r\nresult-second\r\n{prompt}"),
        )
    } else {
        (
            format!("result-312\r\n{prompt}"),
            format!("result-second\r\n{prompt}"),
        )
    };
    {
        let reply = agent_reply.clone().into_bytes();
        rig.device
            .on_tx_match("^agent-after-312$", Box::new(move |_| reply.clone()));
        let reply = second_reply.clone().into_bytes();
        rig.device
            .on_tx_match("^agent-second-312$", Box::new(move |_| reply.clone()));
    }
    // 一律在 writer 在途時提交 agent command。它的 write 先停在 OS submit 之前（既有 PauseBeforeSubmit）：
    // pending 與外部出口都要在 agent TX 與其回覆出現之前核對，回覆裡的 prompt 會讓 pending 結案。
    rig.device
        .script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let clock_base = rig.service.clock.mono_ns();
    let submitted = rig.service.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"agent-after-312","source":"agent:issue312-forced-order","timeout_s":30}"#,
    );
    assert_eq!(submitted.get("ok"), Some(&PyValue::Bool(true)), "{submitted:?}");
    let cmd_id = submitted
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("agent command cmd_id")
        .to_string();
    assert_eq!(
        rig.device.tx_len(),
        tx_start + b"vim\n".len(),
        "human 行在途時提交的 agent command 不得先送出"
    );
    report_release.send(()).expect("釋放 writer 的 human 回報");
    issue312_wait_secret_writer_report(&rig, &line_id, 1);
    issue312_wait_human_guard_released(&rx);
    assert_eq!(
        rx.human_tx_state().pending_human,
        pending_at_guard_release,
        "guard 釋放時的 pending（prompt 整行都在 human TX 邊界之後才可結案）"
    );
    if case.tail == Some(Issue312TailTiming::AfterWriterReport) {
        if case.head_matches_regex {
            // 第一段已是 prompt：human 行不等尾隨空白就結案。先等 agent command 的 write 到停點
            // （human 行已結案、agent 佔住前景），再送尾隨空白；agent TX 邊界與前景狀態因此固定。
            assert!(
                rig.device.wait_paused(Duration::from_secs(3)),
                "agent command 的 write 未到達 OS submit 前停點（human 密碼行尚未結案）"
            );
        }
        publish(b" ", &window_full, "writer 回報後到達的尾隨空白");
        assert_eq!(
            rx.human_tx_state().pending_human,
            pending_stays,
            "尾隨空白發布後的 pending"
        );
    }
    // 外部出口（console 與 WAL 的 RX 列）：密碼回覆的完整位元組精確等於這一列預期的形狀；
    // 此時 agent command 的 write 仍停在 OS submit 之前，邊界之後只有密碼回覆。
    issue312_assert_password_reply_sinks_exact(&rig, &sink_mark, &line_console, &external_masked);
    // RX 基準在放行 agent 的 write 之前取得：密碼回覆已全部發布，agent 尚未送出。
    let agent_rx_start = rx.snapshot_len();
    let agent_rx_total_start = rx.total_bytes();
    issue312_release_held_agent_write(&rig, tx_start + b"vim\n".len());


    // human 密碼行本身已由內部視窗的 prompt 完成（不需推進時鐘），agent command 才會送出並得到回覆。
    assert!(
        rx.wait_for_reader_snapshot_for_test(
            agent_rx_total_start + agent_reply.len() as u64,
            agent_rx_start + agent_reply.chars().count() as u64,
            Duration::from_secs(3),
        ),
        "reader 未發布 agent 回覆，實際視窗 {:?}",
        rx.text_from(agent_rx_start)
    );
    assert_eq!(rx.text_from(agent_rx_start), agent_reply, "agent 回覆不受密碼窗口遮罩");
    issue312_wait_tx(
        &rig.device,
        tx_start + b"vim\nagent-after-312\n".len(),
        "密碼行完成後只送出 agent command",
    );

    let completes = !pending_stays || (case.agent_echo && known_prompt);
    if completes {
        support::wait_until_within("agent command 完成", Duration::from_secs(3), || {
            issue312_command_status(&rig, &cmd_id) == "done"
        });
        issue312_assert_command_done_exact(&rig, &cmd_id, "result-312");
    } else {
        // 屏障：evaluator 已接受「完整 agent 回覆、時鐘在命令起點」的快照，命令仍未完成。
        issue312_wait_accepted_snapshot(
            &rig,
            &rx,
            &agent_reply,
            clock_base,
            "命令起點的完整回覆",
        );
        assert_eq!(
            issue312_command_status(&rig, &cmd_id),
            "running",
            "起點 pending：不屬於自己的 prompt 身分不得完成命令"
        );
        issue312_advance_fake_clock(&rig, 29);
        // 屏障：evaluator 已接受「完整 agent 回覆、時鐘在 29 秒」的快照，才檢查 running。
        issue312_wait_accepted_snapshot(
            &rig,
            &rx,
            &agent_reply,
            clock_base + 29_000_000_000,
            "29 秒的完整回覆",
        );
        assert_eq!(
            issue312_command_status(&rig, &cmd_id),
            "running",
            "30 秒期限前不得結束"
        );
        issue312_advance_fake_clock(&rig, 1);
        support::wait_until_within("30 秒期限到達後命令結束", Duration::from_secs(3), || {
            issue312_command_status(&rig, &cmd_id) != "running"
        });
        let row = issue312_command_row(&rig, &cmd_id);
        assert_eq!(row.get("status"), Some(&PyValue::from("error")), "{row:?}");
        assert_eq!(
            row.get("error_code"),
            Some(&PyValue::from("PROMPT_TIMEOUT")),
            "{row:?}"
        );
        assert_eq!(row.get("partial"), Some(&PyValue::Bool(true)), "{row:?}");
        assert_eq!(
            row.get("recovery_action"),
            Some(&PyValue::from("NONE")),
            "{row:?}"
        );
        // 已知字面可從尾端裁掉；字面未知時整個尾行留在 partial stdout。
        let timeout_stdout = if known_prompt {
            "result-312".to_string()
        } else {
            format!("result-312\n{prompt}")
        };
        assert_eq!(
            row.get("stdout"),
            Some(&PyValue::from(timeout_stdout.as_str())),
            "{row:?}"
        );
        issue312_wait_tx(
            &rig.device,
            tx_start + b"vim\nagent-after-312\n".len(),
            "逾時不得送出救援鍵",
        );
    }

    // 保守代價最多一筆：下一筆 agent command 正常完成。
    let submitted = rig.service.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"agent-second-312","source":"agent:issue312-forced-order","timeout_s":30}"#,
    );
    assert_eq!(submitted.get("ok"), Some(&PyValue::Bool(true)), "{submitted:?}");
    let second_id = submitted
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("第二筆 agent command cmd_id")
        .to_string();
    support::wait_until_within("下一筆 agent command 完成", Duration::from_secs(3), || {
        issue312_command_status(&rig, &second_id) == "done"
    });
    issue312_assert_command_done_exact(&rig, &second_id, "result-second");
    if case.agent_echo {
        assert_eq!(
            rx.prompt_evidence_literal_for_test().as_deref(),
            Some(prompt),
            "有 echo 的命令完成後 prompt evidence 為目前的 prompt"
        );
    } else {
        assert_eq!(
            rx.prompt_evidence_literal_for_test(),
            evidence_before,
            "無 echo 的命令不學習 prompt evidence"
        );
    }
    issue312_wait_tx(
        &rig.device,
        tx_start + b"vim\nagent-after-312\nagent-second-312\n".len(),
        "只多送出兩筆 agent command",
    );
    issue312_assert_secret_wal(&rig, "vim", &line_id, b"\n");
    issue312_assert_all_sinks_masked(
        &rig,
        &["vim"],
        &[&raw_console, &line_console],
        &log_path,
    );
    issue312_assert_sinks_exact(
        &rig,
        &sink_mark,
        &raw_console,
        &line_console,
        &log_path,
        &format!("{external_masked}{agent_reply}{second_reply}"),
        "\nagent-after-312\nagent-second-312\n",
    );
}

const ISSUE312_SHELL_PROMPT_REGEX: &str = "(?m)^root@t:/# ";
const ISSUE312_BCM_PROMPT_REGEX: &str = r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$";

#[test]
fn issue312_line_buffer_prompt_before_tx_boundary_known_prompt_completes_next_command() {
    issue312_assert_prompt_before_human_tx_boundary(Issue312EarlyPromptCase {
        prompt_regex: ISSUE312_SHELL_PROMPT_REGEX,
        prompt: "root@t:/# ",
        head_matches_regex: false,
        tail: None,
        agent_echo: true,
    });
}

#[test]
fn issue312_line_buffer_prompt_before_tx_boundary_changed_prompt_times_out_one_command() {
    issue312_assert_prompt_before_human_tx_boundary(Issue312EarlyPromptCase {
        prompt_regex: ISSUE312_BCM_PROMPT_REGEX,
        prompt: "router> ",
        head_matches_regex: true,
        tail: None,
        agent_echo: true,
    });
}

#[test]
fn issue312_line_buffer_prompt_before_tx_boundary_known_prompt_without_echo_times_out_one_command() {
    issue312_assert_prompt_before_human_tx_boundary(Issue312EarlyPromptCase {
        prompt_regex: ISSUE312_SHELL_PROMPT_REGEX,
        prompt: "root@t:/# ",
        head_matches_regex: false,
        tail: None,
        agent_echo: false,
    });
}

#[test]
fn issue312_line_buffer_prompt_before_tx_boundary_changed_prompt_without_echo_times_out_one_command() {
    issue312_assert_prompt_before_human_tx_boundary(Issue312EarlyPromptCase {
        prompt_regex: ISSUE312_BCM_PROMPT_REGEX,
        prompt: "router> ",
        head_matches_regex: true,
        tail: None,
        agent_echo: false,
    });
}

#[test]
fn issue312_line_buffer_split_prompt_before_tx_boundary_tail_before_tx_boundary_known_prompt_completes() {
    issue312_assert_prompt_before_human_tx_boundary(Issue312EarlyPromptCase {
        prompt_regex: ISSUE312_SHELL_PROMPT_REGEX,
        prompt: "root@t:/# ",
        head_matches_regex: false,
        tail: Some(Issue312TailTiming::BeforeTxBoundary),
        agent_echo: true,
    });
}

#[test]
fn issue312_line_buffer_split_prompt_before_tx_boundary_tail_before_tx_boundary_changed_prompt_times_out() {
    issue312_assert_prompt_before_human_tx_boundary(Issue312EarlyPromptCase {
        prompt_regex: ISSUE312_BCM_PROMPT_REGEX,
        prompt: "router> ",
        head_matches_regex: true,
        tail: Some(Issue312TailTiming::BeforeTxBoundary),
        agent_echo: true,
    });
}

#[test]
fn issue312_line_buffer_split_prompt_before_tx_boundary_tail_before_line_finish_settles_withheld_prompt() {
    issue312_assert_prompt_before_human_tx_boundary(Issue312EarlyPromptCase {
        prompt_regex: ISSUE312_SHELL_PROMPT_REGEX,
        prompt: "root@t:/# ",
        head_matches_regex: false,
        tail: Some(Issue312TailTiming::BeforeLineFinish),
        agent_echo: true,
    });
}

#[test]
fn issue312_line_buffer_split_prompt_before_tx_boundary_tail_before_line_finish_keeps_pending() {
    issue312_assert_prompt_before_human_tx_boundary(Issue312EarlyPromptCase {
        prompt_regex: ISSUE312_BCM_PROMPT_REGEX,
        prompt: "router> ",
        head_matches_regex: true,
        tail: Some(Issue312TailTiming::BeforeLineFinish),
        agent_echo: true,
    });
}

#[test]
fn issue312_line_buffer_split_prompt_before_tx_boundary_tail_before_writer_report_settles_withheld_prompt() {
    issue312_assert_prompt_before_human_tx_boundary(Issue312EarlyPromptCase {
        prompt_regex: ISSUE312_SHELL_PROMPT_REGEX,
        prompt: "root@t:/# ",
        head_matches_regex: false,
        tail: Some(Issue312TailTiming::BeforeWriterReport),
        agent_echo: true,
    });
}

#[test]
fn issue312_line_buffer_split_prompt_before_tx_boundary_tail_before_writer_report_keeps_pending() {
    issue312_assert_prompt_before_human_tx_boundary(Issue312EarlyPromptCase {
        prompt_regex: ISSUE312_BCM_PROMPT_REGEX,
        prompt: "router> ",
        head_matches_regex: true,
        tail: Some(Issue312TailTiming::BeforeWriterReport),
        agent_echo: true,
    });
}

#[test]
fn issue312_line_buffer_split_prompt_before_tx_boundary_tail_after_writer_report_settles_withheld_prompt() {
    issue312_assert_prompt_before_human_tx_boundary(Issue312EarlyPromptCase {
        prompt_regex: ISSUE312_SHELL_PROMPT_REGEX,
        prompt: "root@t:/# ",
        head_matches_regex: false,
        tail: Some(Issue312TailTiming::AfterWriterReport),
        agent_echo: true,
    });
}

#[test]
fn issue312_line_buffer_split_prompt_before_tx_boundary_tail_after_writer_report_keeps_pending() {
    issue312_assert_prompt_before_human_tx_boundary(Issue312EarlyPromptCase {
        prompt_regex: ISSUE312_BCM_PROMPT_REGEX,
        prompt: "router> ",
        head_matches_regex: true,
        tail: Some(Issue312TailTiming::AfterWriterReport),
        agent_echo: true,
    });
}

/// 起點無 pending、agent command 沒有自身 echo：以最後一行 prompt 完成，stdout 精確、不學習 prompt evidence。
#[test]
fn issue312_line_buffer_prompt_before_writer_report_completes_next_command_without_echo() {
    issue312_assert_forced_prompt_before_writer_report(
        ISSUE312_BCM_PROMPT_REGEX,
        b"vim\r\nrouter> ",
        b"***\r\nrouter> ",
        b"",
        b"result-312\r\nrouter> ",
        "無 echo 案例：BCM prompt 已在 writer 回報前由 reader 處理",
    );
}

/// 密碼回覆在「行尾已結算、writer 尚未回報」時到達：密碼窗口以 TX 換行後的第一個 RX 行尾結束，
/// prompt 在內部視窗與外部出口都是原文；在途期間不結清 pending，guard 釋放時結清。
#[test]
fn issue312_line_buffer_prompt_after_line_finish_before_writer_report_completes_next_command() {
    let prompt = "router> ";
    let rig = build_issue312_human_rig_with_prompt_regex(
        true,
        false,
        30,
        Vec::new(),
        ISSUE312_BCM_PROMPT_REGEX,
    );
    let log_path = start_log(&rig.service);
    issue312_set_event_probes(&rig, &["vim"]);
    let (raw_id, raw_console) = issue312_attach_console(&rig);
    let (line_id, line_console) = issue312_attach_console(&rig);
    issue312_detach_console_closed(&rig, &raw_id, &raw_console);
    rig.device.clear_replies();
    let rx = issue312_rx_window_for_test(&rig);

    let rx_before_prompt = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_before_prompt + b"\r\nPassword: ".len(),
        "reader 收到 password prompt",
    );
    issue312_wait_console_prompt(&line_console, b"Password: ");
    let console_before = line_console.written().len();

    let generation_before = rx.human_tx_state().generation;
    let (report_reached, report_release) = issue312_hold_writer_before_human_report(&rx);
    let tx_start = rig.device.tx_len();
    line_console.push_input(b"vim\r");
    // writer 已寫出、行尾已結算、post-line drain 已做，停在回報前。
    report_reached
        .recv_progress(Duration::from_secs(3))
        .expect("writer 到達 human 回報前停點");
    issue312_wait_tx(&rig.device, tx_start + b"vim\n".len(), "密碼行已交 OS");
    let (reply_start, reply_total_start) =
        issue312_assert_human_boundary_registered(&rx, generation_before);
    issue312_wait_console_enter_echo(&line_console, console_before);
    let sink_mark = issue312_mark_sinks(&rig, &raw_console, &line_console, &log_path);
    let password_reply = format!("vim\r\n{prompt}");
    let reply_window = format!("***\r\n{prompt}");
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(password_reply.as_bytes());
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + password_reply.len(),
        "reader 已處理行尾結算後、writer 回報前的 echo 與 prompt",
    );
    issue312_wait_rx_window_contains(
        &rx,
        reply_start,
        reply_total_start,
        password_reply.len(),
        &reply_window,
        "行尾結算後的遮罩 echo 與 prompt 已發布到內部 RxWindow",
    );
    assert_eq!(rx.text_from(reply_start), reply_window, "內部 RxWindow 內容");
    assert!(
        rx.human_tx_state().pending_human,
        "writer 尚未回報，已發布的 prompt 不得提前結清 pending"
    );
    // 外部出口：echo 遮罩、行尾之後的 prompt 為原文；agent command 尚未提交，邊界之後只有密碼回覆。
    issue312_assert_password_reply_sinks_exact(&rig, &sink_mark, &line_console, &reply_window);
    issue312_assert_all_sinks_masked(
        &rig,
        &["vim"],
        &[&raw_console, &line_console],
        &log_path,
    );

    let agent_reply = format!("agent-after-312\r\nresult-312\r\n{prompt}");
    {
        let reply = agent_reply.clone().into_bytes();
        rig.device
            .on_tx_match("^agent-after-312$", Box::new(move |_| reply.clone()));
    }
    // agent command 的 write 先停在 OS submit 之前（既有 PauseBeforeSubmit）：
    // guard 釋放時的 pending 要在 agent TX 與其回覆出現之前核對，回覆裡的 prompt 會讓 pending 結案。
    rig.device
        .script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let _release_agent_pause = Issue312ReleasePauseOnDrop(rig.device.clone());
    let agent_rx_start = rx.snapshot_len();
    let agent_rx_total_start = rx.total_bytes();
    let submitted = rig.service.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"agent-after-312","source":"agent:issue312-forced-order","timeout_s":30}"#,
    );
    assert_eq!(submitted.get("ok"), Some(&PyValue::Bool(true)), "{submitted:?}");
    let cmd_id = submitted
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("agent command cmd_id")
        .to_string();
    assert_eq!(
        rig.device.tx_len(),
        tx_start + b"vim\n".len(),
        "human 行在途時提交的 agent command 不得先送出"
    );
    report_release.send(()).expect("釋放 writer 的 human 回報");
    issue312_wait_secret_writer_report(&rig, &line_id, 1);
    issue312_wait_human_guard_released(&rx);
    assert!(
        !rx.human_tx_state().pending_human,
        "prompt 全部在 human TX 邊界之後，guard 釋放時必須結清 pending"
    );
    issue312_release_held_agent_write(&rig, tx_start + b"vim\n".len());
    assert!(
        rx.wait_for_reader_snapshot_for_test(
            agent_rx_total_start + agent_reply.len() as u64,
            agent_rx_start + agent_reply.chars().count() as u64,
            Duration::from_secs(3),
        ),
        "reader 未發布 agent 回覆，實際視窗 {:?}",
        rx.text_from(agent_rx_start)
    );
    assert_eq!(rx.text_from(agent_rx_start), agent_reply);
    support::wait_until_within("agent command 完成", Duration::from_secs(3), || {
        issue312_command_status(&rig, &cmd_id) == "done"
    });
    issue312_assert_command_done_exact(&rig, &cmd_id, "result-312");
    assert_eq!(rx.prompt_evidence_literal_for_test().as_deref(), Some(prompt));
    issue312_wait_tx(
        &rig.device,
        tx_start + b"vim\nagent-after-312\n".len(),
        "只多送出 agent command",
    );
    issue312_assert_secret_wal(&rig, "vim", &line_id, b"\n");
    issue312_assert_all_sinks_masked(
        &rig,
        &["vim"],
        &[&raw_console, &line_console],
        &log_path,
    );
    // 密碼行的換行 TX 在邊界之前（writer 已寫出才停在回報前），邊界之後的 TX 只有 agent command。
    issue312_assert_sinks_exact(
        &rig,
        &sink_mark,
        &raw_console,
        &line_console,
        &log_path,
        &format!("{reply_window}{agent_reply}"),
        "agent-after-312\n",
    );
}

#[test]
fn issue312_line_buffer_batched_vim_after_secret_reopens_interactive_at_execution() {
    let rig = build_issue312_human_rig(true);
    let (raw_id, raw_console) = issue312_attach_console(&rig);
    let (line_id, line_console) = issue312_attach_console(&rig);
    issue312_detach_console_closed(&rig, &raw_id, &raw_console);
    let rx_before = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_before + b"\r\nPassword: ".len(),
        "reader 收到批次 vim prompt",
    );
    issue312_wait_console_prompt(&line_console, b"Password: ");

    let tx_start = rig.device.tx_len();
    line_console.push_input(b"vim\rvim\r");
    issue312_wait_tx(
        &rig.device,
        tx_start + b"vim\n".len(),
        "command-shaped secret 先送出",
    );
    issue312_wait_secret_writer_report(&rig, &line_id, 1);
    let rx_before_echo = rig.device.rx_bytes_read();
    rig.device.push_rx(b"vim\r\nroot@t:/# ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_before_echo + b"vim\r\nroot@t:/# ".len(),
        "writer 回報後 fake DUT 才回傳第一個 vim echo 與 prompt",
    );
    issue312_wait_tx(
        &rig.device,
        tx_start + b"vim\nvim\n".len(),
        "prompt 完成後第二個 vim 以一般輸入送出並開 lease",
    );
    rig.service.settle();

    let state = rig.service.call("session.get_state", r#"{"selector":"COM0"}"#);
    let session = match state.get("session") {
        Some(PyValue::Dict(session)) => session,
        other => panic!("batch vim session state: {other:?}"),
    };
    assert!(
        session
            .get("interactive_session_id")
            .and_then(PyValue::as_str)
            .is_some(),
        "第一行消耗 secret 窗口後，第二個 vim 必須以執行當下模式建立 lease：{session:?}"
    );
    assert!(
        !String::from_utf8_lossy(&raw_console.written()).contains("vim"),
        "已 detach 的 console 不得收到後續 vim：{:?}",
        raw_console.written()
    );
}

#[test]
fn issue312_line_buffer_vim_queued_before_prompt_is_secret_at_execution() {
    let rig = build_issue312_human_rig(true);
    rig.device.clear_replies();
    let (raw_id, raw_console) = issue312_attach_console(&rig);
    let (line_id, line_console) = issue312_attach_console(&rig);
    issue312_detach_console_closed(&rig, &raw_id, &raw_console);
    let tx_start = rig.device.tx_len();
    line_console.push_input(b"hold-312\rvim\r");
    issue312_wait_tx(
        &rig.device,
        tx_start + b"hold-312\n".len(),
        "同批第一行占住執行槽、vim 留在佇列",
    );
    rig.service.settle();

    let rx_before = rig.device.rx_bytes_read();
    rig.device.push_rx(b"root@t:/# Password: ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_before + b"root@t:/# Password: ".len(),
        "reader 發布前景完成提示與新密碼窗口",
    );
    issue312_wait_tx(
        &rig.device,
        tx_start + b"hold-312\nvim\n".len(),
        "secret 窗口開啟後的排隊 vim 送出",
    );
    issue312_wait_secret_meta_count(&rig, &line_id, 1);
    let rx_before_echo = rig.device.rx_bytes_read();
    rig.device.push_rx(b"vim\r\nroot@t:/# ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_before_echo + b"vim\r\nroot@t:/# ".len(),
        "writer 回報後 fake DUT 才回傳排隊 vim echo 與 prompt",
    );
    rig.service.settle();

    let state = rig.service.call("session.get_state", r#"{"selector":"COM0"}"#);
    let session = match state.get("session") {
        Some(PyValue::Dict(session)) => session,
        other => panic!("queued vim session state: {other:?}"),
    };
    assert_eq!(
        session.get("interactive_session_id"),
        Some(&PyValue::Null),
        "入列時普通、實際 TX 時已成 secret 的 vim 不得建立 lease：{session:?}"
    );
    assert!(
        !String::from_utf8_lossy(&raw_console.written()).contains("hold-312"),
        "已 detach 的 console 不得收到排隊命令：{:?}",
        raw_console.written()
    );
}

#[test]
fn issue312_split_utf8_prompt_and_isolated_cr_masking() {
    let log_dir = tempfile::tempdir().expect("agent log 目錄");
    let profile = format!(
        "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:/# '\n    password_regex: '密碼[:：] *'\n    timeout_s: 2.0\ndefaults:\n  log_dir: '{}'\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n",
        log_dir.path().display()
    );
    let env = Arc::new(FakeEnv::default());
    let serial = FakeSerialBackend::new();
    let device = serial.add_device(REAL_A);
    let event = event_rig();
    support::install_shell_replies(&device);
    let service = ServiceRig::build_with_env_serial_console_observers_clock_and_paths(
        RigSpec {
            yaml: profile,
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: 1,
            allowlist: None,
            wait_ready: vec!["COM0".into()],
        },
        env,
        serial as Arc<dyn SerialBackend>,
        vec![event.engine.clone()],
        event.service_clock(),
        RigPathStyle::Native,
    );
    assert!(service.svc.attach_engine(event.engine.clone()));
    let rig = Issue312HumanRig {
        service,
        device,
        _event: Some(event),
        _log_dir: log_dir,
    };
    let log_path = start_log(&rig.service);
    let (client_id, console) = issue312_attach_console(&rig);
    issue312_set_event_probes(&rig, &["secret888"]);
    let tx_start = rig.device.tx_len();

    console.push_input(b"before-312\r");
    issue312_wait_tx(&rig.device, tx_start + b"before-312\r".len(), "提示前輸入");
    rig.service.settle();

    // 跨 chunk 分段 UTF-8："密" 是 0xE5 0xAF 0x86
    let rx_before = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\n\xe5");
    wait_controlled_rx(&rig.service,&rig.device, rx_before + 3, "第一段 utf8 chunk");
    rig.service.settle();

    let rx_before2 = rig.device.rx_bytes_read();
    let chunk2 = [b"\xaf\x86".as_slice(), "碼: ".as_bytes()].concat();
    rig.device.push_rx(&chunk2);
    wait_controlled_rx(&rig.service,&rig.device, rx_before2 + chunk2.len(), "第二段 utf8 chunk 拼出完整提示");
    issue312_wait_console_prompt(&console, "密碼: ".as_bytes());
    rig.service.settle();

    let secret = "secret888";
    for byte in secret.as_bytes() {
        let expected = rig.device.tx_len() + 1;
        console.push_input(&[*byte]);
        issue312_wait_tx(&rig.device, expected, "分段 utf8 後逐鍵送出");
    }
    let expected = rig.device.tx_len() + 1;
    console.push_input(b"\r");
    issue312_wait_tx(&rig.device, expected, "以 CR 換行");
    rig.service.settle();

    console.push_input(b"after-utf8\r");
    issue312_wait_tx(&rig.device, expected + b"after-utf8\r".len(), "CR 後普通輸入");
    rig.service.settle();
    let rx_before_echo = rig.device.rx_bytes_read();
    issue312_push_secret_echo(&rig, secret);
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_before_echo + secret.len() + 2,
        "reader 收到分段 UTF-8 後的 secret echo",
    );

    assert_eq!(
        rig.device.tx_since(tx_start),
        [b"before-312\r".as_slice(), secret.as_bytes(), b"\rafter-utf8\r"].concat(),
        "送到 UART 的位元組不得改變"
    );
    issue312_assert_secret_wal_chunks(
        &rig,
        secret,
        &vec![1; secret.len()],
        &client_id,
        b"before-312\r\rafter-utf8\r",
    );
    issue312_assert_all_sinks_masked(&rig, &[secret], &[&console], &log_path);
}

#[test]
fn issue312_reader_cr_clears_prompt_before_actor_and_preserves_general_tx() {
    let (observer, armed, cr_seen, release_cr) = issue312_isolated_cr_barrier();
    let rig = build_issue312_human_rig_with_observers(false, false, vec![observer]);
    let log_path = start_log(&rig.service);
    let (client_id, console) = issue312_attach_console(&rig);
    issue312_set_event_probes(&rig, &[ISSUE312_HUMAN_SECRET]);

    let mut rx_seen = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    rx_seen += b"\r\nPassword: ".len();
    wait_controlled_rx(&rig.service,&rig.device, rx_seen, "reader 收到第一個 password prompt");
    issue312_wait_console_prompt(&console, b"Password: ");
    rig.service.settle();

    let tx_start = rig.device.tx_len();
    console.push_input(&[ISSUE312_HUMAN_SECRET.as_bytes(), b"\r"].concat());
    issue312_wait_tx(
        &rig.device,
        tx_start + ISSUE312_HUMAN_SECRET.len() + 1,
        "第一個 prompt 的 secret 輸入",
    );
    issue312_push_secret_echo(&rig, ISSUE312_HUMAN_SECRET);
    rx_seen += ISSUE312_HUMAN_SECRET.len() + 2;
    wait_controlled_rx(&rig.service,&rig.device, rx_seen, "reader 收到第一個 secret echo");
    rig.service.settle();
    issue312_wait_secret_event(&rig, &[ISSUE312_HUMAN_SECRET]);

    rig.device.push_rx(b"\r\nPassword: ");
    rx_seen += b"\r\nPassword: ".len();
    wait_controlled_rx(&rig.service,&rig.device, rx_seen, "reader 收到第二個 password prompt");
    issue312_wait_console_prompt(&console, b"Password: ");
    rig.service.settle();

    armed.store(true, Ordering::SeqCst);
    rig.device.push_rx(b"\r");
    cr_seen
        .recv_progress(Duration::from_secs(3))
        .expect("reader 已清除提示狀態；actor 尚未收到獨立 CR event");
    let ordinary = b"ordinary-after-reader-cr\r";
    console.push_input(ordinary);
    issue312_wait_tx(
        &rig.device,
        tx_start + ISSUE312_HUMAN_SECRET.len() + 1 + ordinary.len(),
        "reader 已清提示後的一般 raw TX",
    );
    release_cr
        .send(())
        .expect("釋放 isolated CR reader barrier");
    rx_seen += 1;
    wait_controlled_rx(&rig.service,&rig.device, rx_seen, "actor 收到獨立 CR event");
    rig.service.settle();

    assert_eq!(
        rig.device.tx_since(tx_start),
        [ISSUE312_HUMAN_SECRET.as_bytes(), b"\r", ordinary].concat(),
        "UART 上的 secret 與提示窗外一般 TX 位元組都不得改變"
    );
    issue312_assert_secret_wal_chunks(
        &rig,
        ISSUE312_HUMAN_SECRET,
        &[ISSUE312_HUMAN_SECRET.len() + 1],
        &client_id,
        ordinary,
    );
    issue312_assert_all_sinks_masked(&rig, &[ISSUE312_HUMAN_SECRET], &[&console], &log_path);
}

#[test]
fn issue312_raw_password_without_enter_settles_meta_on_disconnect() {
    let rig = build_issue312_human_rig(false);
    let log_path = start_log(&rig.service);
    let (client_id, console) = issue312_attach_console(&rig);
    let partial_secret = b"partial-312";
    issue312_set_event_probes(&rig, &["partial-312"]);

    let rx_before = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_before + b"\r\nPassword: ".len(),
        "reader 收到 password prompt",
    );
    issue312_wait_console_prompt(&console, b"Password: ");
    rig.service.settle();

    for byte in partial_secret {
        let expected = rig.device.tx_len() + 1;
        console.push_input(&[*byte]);
        issue312_wait_tx(&rig.device, expected, "raw 部分密碼");
    }
    issue312_assert_secret_wal_chunks(
        &rig,
        "partial-312",
        &vec![1; partial_secret.len()],
        &client_id,
        b"",
    );
    rig.service.settle();

    rig.device.hold_rx_reads();
    let echo_rx_start = rig.device.rx_bytes_read();
    issue312_push_secret_echo(&rig, "partial-312");
    support::wait_until("斷線前的 partial secret echo 留在 reader buffer", || {
        rig.device.rx_bytes_pending() == partial_secret.len() + 2
    });

    let detached = rig.service.call(
        "session.console_detach",
        &format!(r#"{{"selector":"COM0","client_id":"{client_id}"}}"#),
    );
    assert_eq!(detached.get("ok"), Some(&PyValue::Bool(true)));
    rig.service.settle();
    rig.device.release_rx_reads();
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        echo_rx_start + partial_secret.len() + 2,
        "結算後 reader 遮罩未完成密碼的 echo",
    );

    let wal_text = String::from_utf8(
        rig.service
            .wfs
            .contents(&rig.service.wal.wal_path())
            .expect("raw.wal.ndjson"),
    )
    .expect("WAL UTF-8");
    assert!(
        !wal_text.contains("partial-312"),
        "WAL 不得含有未完成密碼明文：{wal_text}"
    );
    let rows = wal_text
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .collect::<Vec<_>>();
    let metas = rows
        .iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("META")
                && row
                    .get("meta")
                    .and_then(|meta| meta.get("event"))
                    .and_then(PyValue::as_str)
                    == Some("secret_tx")
        })
        .collect::<Vec<_>>();
    let actual_chunk_lens = metas
        .iter()
        .map(|row| {
            row.get("meta")
                .and_then(|meta| meta.get("secret_len"))
                .and_then(PyValue::as_i64)
                .expect("secret_len") as usize
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual_chunk_lens,
        vec![1; partial_secret.len()],
        "斷線不應延後或合併已寫 chunk 的 META：{metas:?}"
    );
    issue312_assert_all_sinks_masked(&rig, &["partial-312"], &[&console], &log_path);
}

/// 斷線重連案例的部分密碼哨兵。含 `-`：十六進位與標準 base64 字元集都沒有這個字元，WAL 的隨機 hex 欄位
/// （`source`、`cmd_id`、`crc32`）與任何 `payload_b64` 都不可能含有它，原始 WAL JSON 的子字串搜尋才不會誤報外洩
/// （短哨兵 `abc` 曾撞到 `human:e43abc2e3900`，issue 368）。
const ISSUE312_PARTIAL_SECRET: &str = "x-z";

#[test]
fn issue312_disconnect_halfway_clears_password_state_for_reconnect() {
    let rig = build_issue312_human_rig(false);
    let log_path = start_log(&rig.service);
    let (client_id, console) = issue312_attach_console(&rig);
    issue312_set_event_probes(&rig, &[ISSUE312_PARTIAL_SECRET]);

    let rx_before = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    wait_controlled_rx(&rig.service,&rig.device, rx_before + b"\r\nPassword: ".len(), "reader 收到 password prompt");
    issue312_wait_console_prompt(&console, b"Password: ");
    rig.service.settle();

    for byte in ISSUE312_PARTIAL_SECRET.bytes() {
        let expected = rig.device.tx_len() + 1;
        console.push_input(&[byte]);
        issue312_wait_tx(&rig.device, expected, "raw 部分密碼");
    }
    issue312_assert_secret_wal_chunks(
        &rig,
        ISSUE312_PARTIAL_SECRET,
        &[1; ISSUE312_PARTIAL_SECRET.len()],
        &client_id,
        b"",
    );
    rig.service.settle();

    rig.device.hold_rx_reads();
    let echo_rx_start = rig.device.rx_bytes_read();
    issue312_push_secret_echo(&rig, ISSUE312_PARTIAL_SECRET);
    support::wait_until("明確 detach 前的 partial echo 留在 reader buffer", || {
        rig.device.rx_bytes_pending() == ISSUE312_PARTIAL_SECRET.len() + b"\r\n".len()
    });

    let detached = rig.service.call(
        "session.console_detach",
        &format!(r#"{{"selector":"COM0","client_id":"{client_id}"}}"#),
    );
    assert_eq!(detached.get("ok"), Some(&PyValue::Bool(true)));
    rig.service.settle();
    rig.device.release_rx_reads();
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        echo_rx_start + ISSUE312_PARTIAL_SECRET.len() + b"\r\n".len(),
        "detach 結算後 reader 遮罩 partial echo",
    );

    let (client_id2, console2) = issue312_attach_console(&rig);
    let tx_start2 = rig.device.tx_len();

    console2.push_input(b"status\r");
    issue312_wait_tx(&rig.device, tx_start2 + b"status\r".len(), "重連後普通輸入");
    rig.service.settle();

    let wal_text = String::from_utf8(
        rig.service
            .wfs
            .contents(&rig.service.wal.wal_path())
            .expect("raw.wal.ndjson"),
    )
    .expect("WAL UTF-8");
    let wal_payload = decode_wal_payloads(&wal_text);
    assert!(
        String::from_utf8_lossy(&wal_payload).contains("status"),
        "重連後的普通 human 輸入應恢復明文記錄：{wal_text}"
    );
    let rows = wal_text
        .lines()
        .filter_map(|line| sw_proto::pyjson::loads(line).ok())
        .collect::<Vec<_>>();
    let human2_tx = rows
        .iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("TX")
                && row.get("source").and_then(PyValue::as_str)
                    == Some(format!("human:{client_id2}").as_str())
        })
        .flat_map(|row| row.get("payload_b64").and_then(PyValue::as_str).into_iter())
        .flat_map(|payload| a2b_base64_lenient(payload.as_bytes()).expect("human2 TX payload"))
        .collect::<Vec<_>>();
    assert_eq!(human2_tx, b"status\r", "新 console 的普通輸入應完整保留");
    issue312_assert_all_sinks_masked(&rig, &[ISSUE312_PARTIAL_SECRET], &[&console, &console2], &log_path);
}

#[test]
fn issue312_reader_actor_console_interleave_masks_raw_password_before_rx_delivery() {
    let (observer, prompt_seen, release_reader) = issue312_password_prompt_barrier();
    let rig = build_issue312_human_rig_with_observers(false, false, vec![observer]);
    let log_path = start_log(&rig.service);
    let (client_id, console) = issue312_attach_console(&rig);
    issue312_set_event_probes(&rig, &[ISSUE312_HUMAN_SECRET]);

    let tx_start = rig.device.tx_len();
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    prompt_seen
        .recv_progress(Duration::from_secs(3))
        .expect("reader 已讀取提示；actor 尚未收到該 RX event");
    release_reader
        .send(())
        .expect("釋放 raw console password prompt reader");
    issue312_wait_console_prompt(&console, b"Password: ");

    console.push_input(&[ISSUE312_HUMAN_SECRET.as_bytes(), b"\r"].concat());
    issue312_wait_tx(
        &rig.device,
        tx_start + ISSUE312_HUMAN_SECRET.len() + 1,
        "reader 發布提示前送出 raw password",
    );
    issue312_push_secret_echo(&rig, ISSUE312_HUMAN_SECRET);
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + b"\r\nPassword: ".len() + ISSUE312_HUMAN_SECRET.len() + 2,
        "reader 發布 prompt 與遮罩後的 raw password echo",
    );
    rig.service.settle();
    issue312_wait_secret_event(&rig, &[ISSUE312_HUMAN_SECRET]);

    assert_eq!(
        rig.device.tx_since(tx_start),
        [ISSUE312_HUMAN_SECRET.as_bytes(), b"\r"].concat(),
        "raw console 的 UART bytes 不得改變"
    );
    issue312_assert_secret_wal_chunks(
        &rig,
        ISSUE312_HUMAN_SECRET,
        &[ISSUE312_HUMAN_SECRET.len() + 1],
        &client_id,
        b"",
    );
    issue312_assert_all_sinks_masked(&rig, &[ISSUE312_HUMAN_SECRET], &[&console], &log_path);
}

#[test]
fn issue312_reader_actor_console_interleave_masks_line_buffer_password_before_rx_delivery() {
    let (observer, prompt_seen, release_reader) = issue312_password_prompt_barrier();
    let rig = build_issue312_human_rig_with_observers(true, false, vec![observer]);
    let log_path = start_log(&rig.service);
    let (raw_id, raw_console) = issue312_attach_console(&rig);
    let (line_id, line_console) = issue312_attach_console(&rig);
    assert_ne!(raw_id, line_id);
    issue312_detach_console_closed(&rig, &raw_id, &raw_console);
    issue312_set_event_probes(&rig, &[ISSUE312_HUMAN_SECRET]);
    rig.device.on_tx_match(
        &format!("^{ISSUE312_HUMAN_SECRET}$"),
        Box::new(|_| [ISSUE312_HUMAN_SECRET.as_bytes(), b"\r\nroot@t:/# "].concat()),
    );

    let tx_start = rig.device.tx_len();
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    prompt_seen
        .recv_progress(Duration::from_secs(3))
        .expect("reader 已讀取提示；actor 尚未收到該 RX event");
    release_reader
        .send(())
        .expect("釋放 line-buffer password prompt reader");
    issue312_wait_console_prompt(&line_console, b"Password: ");

    line_console.push_input(&[ISSUE312_HUMAN_SECRET.as_bytes(), b"\r"].concat());
    issue312_wait_tx(
        &rig.device,
        tx_start + ISSUE312_HUMAN_SECRET.len() + 1,
        "reader 發布提示前送出 line-buffer password",
    );
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + b"\r\nPassword: ".len() + ISSUE312_HUMAN_SECRET.len() + b"\r\nroot@t:/# ".len(),
        "reader 發布 prompt 與遮罩後的 line-buffer password echo",
    );
    rig.service.settle();
    issue312_wait_secret_event(&rig, &[ISSUE312_HUMAN_SECRET]);

    assert_eq!(
        rig.device.tx_since(tx_start),
        [ISSUE312_HUMAN_SECRET.as_bytes(), b"\n"].concat(),
        "line-buffer console 的 UART bytes 不得改變"
    );
    issue312_assert_secret_wal(&rig, ISSUE312_HUMAN_SECRET, &line_id, b"\n");
    issue312_assert_all_sinks_masked(
        &rig,
        &[ISSUE312_HUMAN_SECRET],
        &[&raw_console, &line_console],
        &log_path,
    );
}

#[test]
fn issue312_invalid_utf8_before_password_prompt_does_not_disable_masking() {
    let (observer, prompt_seen, release_reader) = issue312_password_prompt_barrier();
    let rig = build_issue312_human_rig_with_observers(false, false, vec![observer]);
    let log_path = start_log(&rig.service);
    let (client_id, console) = issue312_attach_console(&rig);
    issue312_set_event_probes(&rig, &[ISSUE312_HUMAN_SECRET]);

    let tx_start = rig.device.tx_len();
    let rx_start = rig.device.rx_bytes_read();
    let prompt = b"\xffPassword: ";
    rig.device.push_rx(prompt);
    prompt_seen
        .recv_progress(Duration::from_secs(3))
        .expect("reader 已讀取含無效 byte 的提示；actor 尚未收到該 RX event");
    release_reader
        .send(())
        .expect("釋放含無效 byte 的 password prompt reader");
    issue312_wait_console_prompt(&console, b"Password: ");
    console.push_input(&[ISSUE312_HUMAN_SECRET.as_bytes(), b"\r"].concat());
    issue312_wait_tx(
        &rig.device,
        tx_start + ISSUE312_HUMAN_SECRET.len() + 1,
        "無效 UTF-8 後逐鍵送出 human password",
    );
    issue312_push_secret_echo(&rig, ISSUE312_HUMAN_SECRET);
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + prompt.len() + ISSUE312_HUMAN_SECRET.len() + 2,
        "reader 收到 password echo",
    );
    rig.service.settle();
    issue312_wait_secret_event(&rig, &[ISSUE312_HUMAN_SECRET]);

    assert_eq!(
        rig.device.tx_since(tx_start),
        [ISSUE312_HUMAN_SECRET.as_bytes(), b"\r"].concat(),
        "UART bytes 不得因 tracker 的 UTF-8 解碼改變"
    );
    issue312_assert_secret_wal_chunks(
        &rig,
        ISSUE312_HUMAN_SECRET,
        &[ISSUE312_HUMAN_SECRET.len() + 1],
        &client_id,
        b"",
    );
    issue312_assert_all_sinks_masked(&rig, &[ISSUE312_HUMAN_SECRET], &[&console], &log_path);
}

#[test]
fn issue312_buffered_crlf_cannot_revoke_human_echo_mask() {
    let rig = build_issue312_human_rig(false);
    let log_path = start_log(&rig.service);
    let (client_id, console) = issue312_attach_console(&rig);
    issue312_set_event_probes(&rig, &[ISSUE312_HUMAN_SECRET]);

    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + b"\r\nPassword: ".len(),
        "reader 收到 password prompt",
    );
    issue312_wait_console_prompt(&console, b"Password: ");
    rig.service.settle();

    rig.device.hold_rx_reads();
    let pending_rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\n");
    support::wait_until("submit 前 CRLF 留在 fake OS RX buffer", || {
        rig.device.rx_bytes_pending() == 2
    });
    let tx_start = rig.device.tx_len();
    let classification =
        sw_core::session_core::ConsoleInputClassificationProbe::register(&client_id);
    console.push_input(&[ISSUE312_HUMAN_SECRET.as_bytes(), b"\r"].concat());
    assert_eq!(
        classification
            .recv_timeout(Duration::from_secs(3))
            .expect("actor 已在 reader 釋放前分類 human password"),
        ISSUE312_HUMAN_SECRET.len() + 1,
        "緩衝 CRLF drain 不得撤銷 actor 已取得的 secret 判定"
    );
    rig.device.release_rx_reads();
    issue312_wait_tx(
        &rig.device,
        tx_start + ISSUE312_HUMAN_SECRET.len() + 1,
        "reader 尚未消耗緩衝 CRLF 時送出 human password",
    );
    issue312_push_secret_echo(&rig, ISSUE312_HUMAN_SECRET);
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        pending_rx_start + 2 + ISSUE312_HUMAN_SECRET.len() + 2,
        "reader 依序消耗 submit 前 CRLF 與 password echo",
    );
    rig.service.settle();
    issue312_wait_secret_event(&rig, &[ISSUE312_HUMAN_SECRET]);

    assert_eq!(
        rig.device.tx_since(tx_start),
        [ISSUE312_HUMAN_SECRET.as_bytes(), b"\r"].concat(),
        "UART bytes 不得因 reader 先消耗 CRLF 而改變"
    );
    issue312_assert_secret_wal_chunks(
        &rig,
        ISSUE312_HUMAN_SECRET,
        &[ISSUE312_HUMAN_SECRET.len() + 1],
        &client_id,
        b"",
    );
    issue312_assert_all_sinks_masked(&rig, &[ISSUE312_HUMAN_SECRET], &[&console], &log_path);
}

#[test]
fn issue312_detaching_second_console_does_not_settle_raw_owner_secret() {
    let rig = build_issue312_human_rig(false);
    let log_path = start_log(&rig.service);
    let (owner_id, owner_console) = issue312_attach_console(&rig);
    let (other_id, other_console) = issue312_attach_console(&rig);
    issue312_set_event_probes(
        &rig,
        &["first-part-", "second-part", "first-part-second-part"],
    );

    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + b"\r\nPassword: ".len(),
        "reader 收到雙 console password prompt",
    );
    issue312_wait_console_prompt(&owner_console, b"Password: ");
    rig.service.settle();
    let tx_start = rig.device.tx_len();
    owner_console.push_input(b"first-part-");
    issue312_wait_tx(
        &rig.device,
        tx_start + b"first-part-".len(),
        "raw owner 輸入部分 password",
    );

    let detached = rig.service.call(
        "session.console_detach",
        &format!(r#"{{"selector":"COM0","client_id":"{other_id}"}}"#),
    );
    assert_eq!(
        detached.get("ok"),
        Some(&PyValue::Bool(true)),
        "{detached:?}"
    );
    owner_console.push_input(b"second-part\r");
    issue312_wait_tx(
        &rig.device,
        tx_start + b"first-part-second-part\r".len(),
        "raw owner 完成同一 password 行",
    );
    issue312_push_secret_echo(&rig, "first-part-second-part");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + b"\r\nPassword: ".len() + b"first-part-second-part\r\n".len(),
        "reader 收到雙 console password echo",
    );
    rig.service.settle();
    issue312_wait_secret_event(&rig, &["first-part-second-part"]);

    assert_eq!(
        rig.device.tx_since(tx_start),
        b"first-part-second-part\r",
        "送到 UART 的 password bytes 不得改變"
    );
    issue312_assert_secret_wal_chunks(
        &rig,
        "first-part-second-part",
        &[b"first-part-".len(), b"second-part".len() + 1],
        &owner_id,
        b"",
    );
    issue312_assert_all_sinks_masked(
        &rig,
        &["first-part-", "second-part", "first-part-second-part"],
        &[&owner_console, &other_console],
        &log_path,
    );
}

#[test]
fn issue312_natural_disconnect_settles_meta_with_human_source() {
    let rig = build_issue312_human_rig(false);
    let log_path = start_log(&rig.service);
    let (client_id, console) = issue312_attach_console(&rig);
    issue312_set_event_probes(&rig, &["natural-secret-312"]);

    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + b"\r\nPassword: ".len(),
        "reader 收到自然斷線測試的 password prompt",
    );
    issue312_wait_console_prompt(&console, b"Password: ");
    rig.service.settle();
    let tx_before_partial = rig.device.tx_len();
    console.push_input(b"natural-secret-312");
    issue312_wait_tx(
        &rig.device,
        tx_before_partial + b"natural-secret-312".len(),
        "自然斷線前輸入未完成 password",
    );
    issue312_push_secret_echo(&rig, "natural-secret-312");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + b"\r\nPassword: ".len() + b"natural-secret-312\r\n".len(),
        "reader 收到未完成 password 的 echo",
    );

    console.hangup();
    support::wait_until("自然 EOF 從 console_list 移除 owner", || {
        !matches!(
            rig.service
                .call("session.console_list", r#"{"selector":"COM0"}"#)
                .get("consoles"),
            Some(PyValue::List(rows)) if rows.iter().any(|row| {
                row.get("client_id").and_then(PyValue::as_str) == Some(client_id.as_str())
            })
        )
    });
    rig.service.settle();

    issue312_assert_secret_wal(&rig, "natural-secret-312", &client_id, b"");
    let wal = String::from_utf8_lossy(
        &rig.service
            .wfs
            .contents(&rig.service.wal.wal_path())
            .expect("raw.wal.ndjson"),
    )
    .into_owned();
    assert!(
        wal.contains(&format!("\"source\":\"human:{client_id}\"")),
        "自然斷線 META source 必須指向實際輸入者 human:{client_id}：{wal}"
    );
    issue312_assert_all_sinks_masked(&rig, &["natural-secret-312"], &[&console], &log_path);
}

#[test]
fn issue312_raw_line_latches_prompt_seen_after_first_byte() {
    let (observer, prompt_seen, release_reader) = issue312_password_prompt_barrier();
    let rig = build_issue312_human_rig_with_observers(false, false, vec![observer]);
    let log_path = start_log(&rig.service);
    let (client_id, console) = issue312_attach_console(&rig);
    let secret = "manual-password-312";
    let prefix = "manual-";
    let suffix = "password-312";
    issue312_set_event_probes(&rig, &[secret, "Password:"]);
    let tx_start = rig.device.tx_len();
    console.push_input(prefix.as_bytes());
    issue312_wait_tx(&rig.device, tx_start + prefix.len(), "prompt 前 raw line prefix");
    rig.service.settle();

    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    prompt_seen
        .recv_progress(Duration::from_secs(3))
        .expect("reader 已讀取提示；actor 尚未收到該 RX event");
    release_reader
        .send(())
        .expect("釋放 raw line password prompt reader");
    issue312_wait_console_prompt(&console, b"Password: ");
    console.push_input(&[suffix.as_bytes(), b"\r"].concat());
    issue312_wait_tx(
        &rig.device,
        tx_start + secret.len() + 1,
        "raw line 在 prompt 後完成",
    );
    rig.service.settle();
    issue312_push_secret_echo(&rig, secret);
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + b"\r\nPassword: ".len() + secret.len() + 2,
        "reader 收到完整 raw password echo",
    );
    rig.service.settle();
    issue312_wait_secret_event(&rig, &["Password:"]);

    assert_eq!(
        rig.device.tx_since(tx_start),
        [prefix.as_bytes(), suffix.as_bytes(), b"\r"].concat(),
        "提示前綴與提示後輸入的 UART bytes 不得改變"
    );
    issue312_assert_sinks_do_not_contain(&rig, &[suffix], &[&console], &log_path);
    issue312_assert_secret_wal_chunks(
        &rig,
        suffix,
        &[suffix.len() + 1],
        &client_id,
        prefix.as_bytes(),
    );
    let wal_contents = rig
        .service
        .wfs
        .contents(&rig.service.wal.wal_path())
        .expect("raw.wal.ndjson");
    let wal_text = String::from_utf8_lossy(&wal_contents);
    let wal_payload = decode_wal_payloads(&wal_text);
    assert!(
        String::from_utf8_lossy(&wal_payload).contains(prefix),
        "提示窗口前已寫出的 TX prefix 應留在 WAL：{wal_payload:?}"
    );
    assert!(
        console
            .written()
            .windows(secret.len())
            .any(|bytes| bytes == vec![b'*'; secret.len()]),
        "輸入窗口內的完整 echo（包括提示前已送出的同一行前綴）都應遮罩"
    );
}

#[test]
fn issue312_line_buffer_open_line_latches_prompt_before_enter() {
    let (observer, prompt_seen, release_reader) = issue312_password_prompt_barrier();
    let rig = build_issue312_human_rig_with_observers(true, false, vec![observer]);
    let log_path = start_log(&rig.service);
    let (raw_id, raw_console) = issue312_attach_console(&rig);
    let (line_id, line_console) = issue312_attach_console(&rig);
    issue312_detach_console_closed(&rig, &raw_id, &raw_console);

    let secret = "manual-password-312";
    let prefix = "manual-";
    let suffix = "password-312";
    issue312_set_event_probes(&rig, &[secret]);
    let tx_start = rig.device.tx_len();
    let rx_start = rig.device.rx_bytes_read();

    line_console.push_input(prefix.as_bytes());
    support::wait_until("line editor 回顯提示前 prefix", || {
        String::from_utf8_lossy(&line_console.written()).contains(prefix)
    });
    rig.device.push_rx(b"\r\nPassword: ");
    prompt_seen
        .recv_progress(Duration::from_secs(3))
        .expect("reader 已讀取 password prompt；actor 尚未收到 RX event");
    release_reader
        .send(())
        .expect("釋放 line-buffer password prompt reader");
    issue312_wait_console_prompt(&line_console, b"Password: ");
    line_console.push_input(&[suffix.as_bytes(), b"\r"].concat());
    issue312_wait_tx(
        &rig.device,
        tx_start + secret.len() + 1,
        "line-buffer 在 prompt 後完成既有輸入行",
    );
    issue312_push_secret_echo(&rig, secret);
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + b"\r\nPassword: ".len() + secret.len() + 2,
        "reader 收到 line-buffer password echo",
    );
    rig.service.settle();

    assert_eq!(
        rig.device.tx_since(tx_start),
        [secret.as_bytes(), b"\n"].concat(),
        "line-buffer UART bytes 不得改變"
    );
    issue312_assert_all_sinks_masked(
        &rig,
        &[secret],
        &[&raw_console, &line_console],
        &log_path,
    );
    issue312_assert_secret_wal(&rig, secret, &line_id, b"\n");
}

#[test]
fn issue312_buffered_prefix_crlf_same_rx_chunk_keeps_echo_mask_armed() {
    let rig = build_issue312_human_rig(false);
    let log_path = start_log(&rig.service);
    let (client_id, console) = issue312_attach_console(&rig);
    let (sync_client_id, sync_console) = issue312_attach_console(&rig);
    issue312_set_event_probes(&rig, &[ISSUE312_HUMAN_SECRET]);
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + b"\r\nPassword: ".len(),
        "reader 收到 password prompt",
    );
    issue312_wait_console_prompt(&console, b"Password: ");
    rig.service.settle();

    let tx_start = rig.device.tx_len();
    rig.device.hold_rx_reads();
    rig.device.push_rx(b"m\r\n");
    console.push_input(&[ISSUE312_HUMAN_SECRET.as_bytes(), b"\r"].concat());
    support::wait_until("console hub 已讀取 secret input 並排入 actor data lane", || {
        console.input_pending() == 0
    });
    sync_console.hangup();
    support::wait_until("actor 已依 data lane FIFO 消費 secret input 後的同步 EOF", || {
        !matches!(
            rig.service
                .call("session.console_list", r#"{"selector":"COM0"}"#)
                .get("consoles"),
            Some(PyValue::List(rows)) if rows.iter().any(|row| {
                row.get("client_id").and_then(PyValue::as_str) == Some(sync_client_id.as_str())
            })
        )
    });
    rig.device.release_rx_reads();
    issue312_wait_tx(
        &rig.device,
        tx_start + ISSUE312_HUMAN_SECRET.len() + 1,
        "送出 human password 與 Enter",
    );
    let echo_start = rx_start + b"\r\nPassword: ".len();
    wait_controlled_rx(&rig.service,&rig.device, echo_start + 3, "reader 先排空密碼 TX 前已緩衝的前綴與 CRLF");
    rig.service.settle();
    let echo = [ISSUE312_HUMAN_SECRET.as_bytes(), b"\r\n"].concat();
    rig.device.push_rx(&echo);
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        echo_start + 3 + echo.len(),
        "密碼窗口遮罩經過 CRLF barrier 後的真正 password echo",
    );
    rig.service.settle();

    assert_eq!(
        rig.device.tx_since(tx_start),
        [ISSUE312_HUMAN_SECRET.as_bytes(), b"\r"].concat(),
        "UART password bytes 不得改變"
    );
    issue312_assert_all_sinks_masked(
        &rig,
        &[ISSUE312_HUMAN_SECRET],
        &[&console, &sync_console],
        &log_path,
    );
    issue312_assert_secret_wal_chunks(
        &rig,
        ISSUE312_HUMAN_SECRET,
        &[ISSUE312_HUMAN_SECRET.len() + 1],
        &client_id,
        b"",
    );
}

#[test]
fn issue312_buffered_prefix_crlf_across_rx_chunks_keeps_echo_mask_armed() {
    let rig = build_issue312_human_rig(false);
    let log_path = start_log(&rig.service);
    let (client_id, console) = issue312_attach_console(&rig);
    issue312_set_event_probes(&rig, &[ISSUE312_HUMAN_SECRET]);
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPassword: ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + b"\r\nPassword: ".len(),
        "reader 收到 password prompt",
    );
    issue312_wait_console_prompt(&console, b"Password: ");
    rig.service.settle();

    let tx_start = rig.device.tx_len();
    let echo_start = rx_start + b"\r\nPassword: ".len();
    rig.device.push_rx(b"m");
    wait_controlled_rx(&rig.service,&rig.device, echo_start + 1, "reader 先收到密碼 TX 前的前綴 byte");
    rig.device.hold_rx_reads();
    rig.device.push_rx(b"\r\n");
    console.push_input(&[ISSUE312_HUMAN_SECRET.as_bytes(), b"\r"].concat());
    issue312_wait_tx(
        &rig.device,
        tx_start + ISSUE312_HUMAN_SECRET.len() + 1,
        "reader 暫停時先確認 password TX 已開始並建立遮罩窗口",
    );
    rig.device.release_rx_reads();
    rig.service.settle();
    wait_controlled_rx(&rig.service,&rig.device, echo_start + 3, "reader 收到前綴後 CRLF");
    issue312_push_secret_echo(&rig, ISSUE312_HUMAN_SECRET);
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        echo_start + 3 + ISSUE312_HUMAN_SECRET.len() + 2,
        "reader 收到跨 chunk 的真正 password echo",
    );
    rig.service.settle();

    assert_eq!(
        rig.device.tx_since(tx_start),
        [ISSUE312_HUMAN_SECRET.as_bytes(), b"\r"].concat(),
        "UART password bytes 不得改變"
    );
    issue312_assert_all_sinks_masked(
        &rig,
        &[ISSUE312_HUMAN_SECRET],
        &[&console],
        &log_path,
    );
    issue312_assert_secret_wal_chunks(
        &rig,
        ISSUE312_HUMAN_SECRET,
        &[ISSUE312_HUMAN_SECRET.len() + 1],
        &client_id,
        b"",
    );
}

#[test]
fn issue312_line_buffer_filters_echo_per_line_in_one_input_chunk() {
    let rig = build_issue312_human_rig(true);
    let log_path = start_log(&rig.service);
    let (raw_id, raw_console) = issue312_attach_console(&rig);
    let (line_id, line_console) = issue312_attach_console(&rig);
    issue312_detach_console_closed(&rig, &raw_id, &raw_console);
    issue312_set_event_probes(&rig, &[ISSUE312_HUMAN_SECRET]);
    rig.device.on_tx_match(
        &format!("^{ISSUE312_HUMAN_SECRET}$"),
        Box::new(|_| [ISSUE312_HUMAN_SECRET.as_bytes(), b"\r\nroot@t:/# "].concat()),
    );
    rig.device.on_tx_match(
        "^status$",
        Box::new(|_| b"OK\r\nroot@t:/# ".to_vec()),
    );

    let tx_start = rig.device.tx_len();
    let rx_start = rig.device.rx_bytes_read();
    rig.device.push_rx(b"Password: ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + b"Password: ".len(),
        "reader 收到 line-buffer 多行測試的 password prompt",
    );
    issue312_wait_console_prompt(&line_console, b"Password: ");
    rig.service.settle();
    line_console.push_input(&[ISSUE312_HUMAN_SECRET.as_bytes(), b"\rstatus\r"].concat());
    issue312_wait_tx(
        &rig.device,
        tx_start + ISSUE312_HUMAN_SECRET.len() + 1 + b"status\n".len(),
        "同一輸入 chunk 內送出 secret 行與後續一般命令",
    );
    let response_len = ISSUE312_HUMAN_SECRET.len() + b"\r\nroot@t:/# ".len()
        + b"OK\r\nroot@t:/# ".len();
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_start + b"Password: ".len() + response_len,
        "reader 收到 secret 與一般命令的 DUT echo",
    );

    issue312_assert_all_sinks_masked(
        &rig,
        &[ISSUE312_HUMAN_SECRET],
        &[&raw_console, &line_console],
        &log_path,
    );
    let console_bytes = line_console.written();
    let console_text = String::from_utf8_lossy(&console_bytes);
    assert!(
        !console_text.contains(ISSUE312_HUMAN_SECRET),
        "line-buffer console 外洩 secret：{console_text:?}"
    );
    assert!(
        console_text.contains("status"),
        "secret 行之後的普通命令必須照常本地回顯：{console_text:?}"
    );
    assert_eq!(
        rig.device.tx_since(tx_start),
        [ISSUE312_HUMAN_SECRET.as_bytes(), b"\nstatus\n"].concat(),
        "line-buffer UART bytes 不得改變"
    );
    issue312_assert_secret_wal(&rig, ISSUE312_HUMAN_SECRET, &line_id, b"\nstatus\n");
}

#[test]
fn issue312_set_profile_updates_password_regex() {
    let log_dir = tempfile::tempdir().expect("agent log 目錄");
    let profile = format!(
        "profiles:\n  t1:\n    platform: passthrough\n    prompt_regex: '(?m)^root@t:/# '\n    password_regex: 'Password:'\n    timeout_s: 2.0\n  t2:\n    platform: passthrough\n    prompt_regex: '(?m)^root@t:/# '\n    password_regex: 'Passcode:'\n    timeout_s: 2.0\ndefaults:\n  log_dir: '{}'\n",
        log_dir.path().display()
    );
    let env = Arc::new(FakeEnv::default());
    let serial = FakeSerialBackend::new();
    let device = serial.add_device(REAL_A);
    let event = event_rig();
    let service = ServiceRig::build_with_env_serial_console_observers_clock_and_paths(
        RigSpec {
            yaml: profile,
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: 0,
            allowlist: None,
            wait_ready: Vec::new(),
        },
        env,
        serial as Arc<dyn SerialBackend>,
        vec![event.engine.clone()],
        event.service_clock(),
        RigPathStyle::Native,
    );
    support::wait_until("動態 COM0 session 建立", || {
        service.session("COM0").is_some()
    });
    assert!(service.svc.attach_engine(event.engine.clone()));
    let rig = Issue312HumanRig {
        service,
        device,
        _event: Some(event),
        _log_dir: log_dir,
    };
    let log_path = start_log(&rig.service);

    // 初始狀態為動態 session，先 pin 到 t1
    let pinned1 = rig
        .service
        .call("session.pin", r#"{"selector":"COM0","profile":"t1"}"#);
    assert_eq!(pinned1.get("ok"), Some(&PyValue::Bool(true)), "{pinned1:?}");

    // 切換 profile 為 t2（新的 password_regex 為 Passcode:）
    let pinned2 = rig
        .service
        .call("session.pin", r#"{"selector":"COM0","profile":"t2"}"#);
    assert_eq!(pinned2.get("ok"), Some(&PyValue::Bool(true)), "{pinned2:?}");
    let cleared = rig.service.call("session.clear", r#"{"selector":"COM0"}"#);
    assert_eq!(cleared.get("ok"), Some(&PyValue::Bool(true)), "{cleared:?}");
    support::wait_until("COM0 依新 profile t2 re-attach", || {
        rig.service.session("COM0").and_then(|session| {
            session
                .get("profile")
                .and_then(PyValue::as_str)
                .map(str::to_string)
        }) == Some("t2".to_string())
    });
    rig.service.wait_state("COM0", "ATTACHED");

    let (client_id, console) = issue312_attach_console(&rig);
    issue312_set_event_probes(&rig, &["passcode123"]);
    let tx_start = rig.device.tx_len();

    console.push_input(b"before-312\r");
    issue312_wait_tx(&rig.device, tx_start + b"before-312\r".len(), "提示前輸入");
    rig.service.settle();

    let rx_before = rig.device.rx_bytes_read();
    rig.device.push_rx(b"\r\nPasscode: ");
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_before + b"\r\nPasscode: ".len(),
        "reader 收到新 profile 的 passcode prompt",
    );
    issue312_wait_console_prompt(&console, b"Passcode: ");
    rig.service.settle();

    let secret = "passcode123";
    for byte in secret.as_bytes() {
        let expected = rig.device.tx_len() + 1;
        console.push_input(&[*byte]);
        issue312_wait_tx(&rig.device, expected, "passcode 逐鍵送出");
    }
    let expected = rig.device.tx_len() + 1;
    console.push_input(b"\r");
    issue312_wait_tx(&rig.device, expected, "passcode 結尾 CR 送出");
    console.push_input(b"after-312\r");
    issue312_wait_tx(&rig.device, expected + b"after-312\r".len(), "換行後普通輸入");
    rig.service.settle();

    let rx_before_echo = rig.device.rx_bytes_read();
    issue312_push_secret_echo(&rig, secret);
    wait_controlled_rx(
        &rig.service,
        &rig.device,
        rx_before_echo + secret.len() + 2,
        "reader 收到 profile 切換後的 passcode echo",
    );
    rig.service.settle();
    issue312_wait_secret_event(&rig, &[secret]);

    assert_eq!(
        rig.device.tx_since(tx_start),
        [b"before-312\r".as_slice(), secret.as_bytes(), b"\rafter-312\r"].concat()
    );
    issue312_assert_secret_wal_chunks(
        &rig,
        secret,
        &vec![1; secret.len()],
        &client_id,
        b"before-312\r\rafter-312\r",
    );
    issue312_assert_all_sinks_masked(&rig, &[secret], &[&console], &log_path);
}

#[test]
fn issue311_secret_tx_auto_and_manual_records_match_contract_outer_shapes() {
    fn secret_tx_rows(service: &ServiceRig) -> Vec<PyValue> {
        let wal = String::from_utf8(
            service
                .wfs
                .contents(&service.wal.wal_path())
                .expect("raw.wal.ndjson"),
        )
        .expect("WAL UTF-8");
        wal.lines()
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

    let automatic = build_controlled_login_rig(SECRET, PROMPT);
    automatic
        .echo_release
        .send(format!("{SECRET}\r\n{PROMPT}").into_bytes())
        .expect("釋放自動登入 secret echo");
    support::wait_until("自動登入 secret WAL META 寫入", || {
        secret_tx_rows(&automatic.service).iter().any(|row| {
            row.get("source").and_then(PyValue::as_str) == Some("system:secret")
        })
    });
    let automatic_record = secret_tx_rows(&automatic.service)
        .into_iter()
        .find(|row| row.get("source").and_then(PyValue::as_str) == Some("system:secret"))
        .expect("實際自動登入 secret_tx WAL record");
    automatic.service.settle();

    let manual = build_issue312_human_rig(true);
    let log_path = start_log(&manual.service);
    let (raw_id, raw_console) = issue312_attach_console(&manual);
    let (line_id, line_console) = issue312_attach_console(&manual);
    issue312_detach_console_closed(&manual, &raw_id, &raw_console);
    issue312_set_event_probes(&manual, &[ISSUE312_HUMAN_SECRET]);
    manual.device.on_tx_match(
        &format!("^{}$", ISSUE312_HUMAN_SECRET),
        Box::new(|_| [ISSUE312_HUMAN_SECRET.as_bytes(), b"\r\nroot@t:/# "].concat()),
    );
    let prompt_start = manual.device.rx_bytes_read();
    manual.device.push_rx(b"Password: ");
    wait_controlled_rx(
        &manual.service,
        &manual.device,
        prompt_start + b"Password: ".len(),
        "reader 收到 line-buffer secret_tx 契約測試提示",
    );
    issue312_wait_console_prompt(&line_console, b"Password: ");
    let tx_start = manual.device.tx_len();
    line_console.push_input(&[ISSUE312_HUMAN_SECRET.as_bytes(), b"\r"].concat());
    issue312_wait_tx(
        &manual.device,
        tx_start + ISSUE312_HUMAN_SECRET.len() + 1,
        "line 模式實際送出 manual secret",
    );
    issue312_wait_secret_event(&manual, &[ISSUE312_HUMAN_SECRET]);
    support::wait_until("手動輸入 secret WAL META 寫入", || {
        secret_tx_rows(&manual.service).iter().any(|row| {
            row.get("source")
                .and_then(PyValue::as_str)
                .is_some_and(|source| source == format!("human:{line_id}"))
        })
    });
    let manual_record = secret_tx_rows(&manual.service)
        .into_iter()
        .find(|row| {
            row.get("source")
                .and_then(PyValue::as_str)
                .is_some_and(|source| source == format!("human:{line_id}"))
        })
        .expect("實際手動輸入 secret_tx WAL record");
    manual.service.settle();
    issue312_assert_all_sinks_masked(
        &manual,
        &[ISSUE312_HUMAN_SECRET],
        &[&raw_console, &line_console],
        &log_path,
    );

    let schema_path = support::serde_free::repo_file("contracts/wal_meta_events.schema.json");
    let schema_text = std::fs::read_to_string(&schema_path).expect("WAL META schema");
    let schema = sw_proto::pyjson::loads(&schema_text).expect("WAL META schema JSON");
    let meta_branch = schema
        .get("oneOf")
        .and_then(PyValue::as_array)
        .expect("secret_tx schema oneOf")
        .iter()
        .find(|branch| branch.get("title").and_then(PyValue::as_str) == Some("secret_tx"))
        .expect("secret_tx schema branch");
    let outer_shapes = meta_branch
        .get("x-outer-record")
        .and_then(|outer| outer.get("oneOf"))
        .and_then(PyValue::as_array)
        .expect("secret_tx x-outer-record.oneOf must describe automatic and manual shapes");
    let automatic_shape = outer_shapes
        .iter()
        .find(|shape| shape.get("title").and_then(PyValue::as_str) == Some("automatic_login"))
        .expect("automatic_login outer shape");
    let manual_shape = outer_shapes
        .iter()
        .find(|shape| shape.get("title").and_then(PyValue::as_str) == Some("manual_human_input"))
        .expect("manual_human_input outer shape");

    let automatic_properties = automatic_shape
        .get("properties")
        .expect("automatic outer properties");
    assert_eq!(
        automatic_properties
            .get("dir")
            .and_then(|dir| dir.get("const"))
            .and_then(PyValue::as_str),
        Some("META"),
        "自動登入外層契約必須限制 dir 為 META"
    );
    assert_eq!(
        automatic_properties
            .get("source")
            .and_then(|source| source.get("const"))
            .and_then(PyValue::as_str),
        Some("system:secret")
    );
    assert_eq!(
        automatic_properties
            .get("cmd_id")
            .and_then(|cmd_id| cmd_id.get("type"))
            .and_then(PyValue::as_str),
        Some("null")
    );
    assert_eq!(
        automatic_record.get("source").and_then(PyValue::as_str),
        Some("system:secret")
    );
    assert_eq!(automatic_record.get("cmd_id"), Some(&PyValue::Null));
    assert_eq!(automatic_record.get("dir").and_then(PyValue::as_str), Some("META"));
    assert_eq!(
        automatic_record
            .get("payload_b64")
            .and_then(PyValue::as_str),
        Some(""),
        "自動登入 secret_tx 外層本文必須為空"
    );

    let manual_properties = manual_shape
        .get("properties")
        .expect("manual outer properties");
    assert_eq!(
        manual_properties
            .get("dir")
            .and_then(|dir| dir.get("const"))
            .and_then(PyValue::as_str),
        Some("META"),
        "手動輸入外層契約必須限制 dir 為 META"
    );
    assert_eq!(
        manual_properties
            .get("source")
            .and_then(|source| source.get("pattern"))
            .and_then(PyValue::as_str),
        Some("^human:.+$")
    );
    let manual_cmd_types = manual_properties
        .get("cmd_id")
        .and_then(|cmd_id| cmd_id.get("type"))
        .and_then(PyValue::as_array)
        .expect("manual cmd_id accepts line command IDs and raw null");
    assert!(manual_cmd_types.iter().any(|kind| kind.as_str() == Some("string")));
    assert!(manual_cmd_types.iter().any(|kind| kind.as_str() == Some("null")));
    assert_eq!(
        manual_record.get("source").and_then(PyValue::as_str),
        Some(format!("human:{line_id}").as_str())
    );
    assert!(matches!(manual_record.get("cmd_id"), Some(PyValue::Str(cmd_id)) if !cmd_id.is_empty()));
    assert_eq!(manual_record.get("dir").and_then(PyValue::as_str), Some("META"));
    assert_eq!(
        manual_record.get("payload_b64").and_then(PyValue::as_str),
        Some(""),
        "手動輸入 secret_tx 外層本文必須為空"
    );

    let outer_record_schema = meta_branch
        .get("x-outer-record")
        .expect("secret_tx 完整外層紀錄 schema");
    for (kind, record) in [
        ("automatic", &automatic_record),
        ("manual", &manual_record),
    ] {
        issue311_validate_schema(&schema, outer_record_schema, record, 64).unwrap_or_else(
            |error| panic!("實際 {kind} secret_tx WAL 紀錄不符合完整 x-outer-record：{error:?}"),
        );
    }

    let sibling_properties = sw_proto::pyjson::loads(r#"{"dir":{"const":"TX"}}"#)
        .expect("outer sibling mutation JSON")
        .get("dir")
        .cloned()
        .expect("outer sibling dir property");
    let mut mutated_outer = outer_record_schema.clone();
    let PyValue::Dict(mutated_outer) = &mut mutated_outer else {
        panic!("x-outer-record 必須是物件");
    };
    mutated_outer.insert(
        "properties",
        PyValue::Dict(sw_proto::pyjson::PyDict::from_pairs(vec![(
            "dir".into(),
            sibling_properties,
        )])),
    );
    for record in [&automatic_record, &manual_record] {
        let result = issue311_validate_schema(&schema, &PyValue::Dict(mutated_outer.clone()), record, 64);
        assert!(
            matches!(&result, Err(Issue311SchemaError::Invalid(_))),
            "完整 x-outer-record 必須套用 sibling properties.dir.const：{result:?}"
        );
    }
}
