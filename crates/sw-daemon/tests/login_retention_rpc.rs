//! BC-20：由 Service RPC 驗證明列／動態 session 的失敗保留與人工處理路徑。
#![cfg(feature = "test-fakes")]
mod support;

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use support::*;
use sw_core::mailbox::ControlEvent;
use sw_pal::fakes::env::FakeEnv;
use sw_pal::fakes::serial::{FakeSerialBackend, FakeWriteStep};
use sw_pal::traits::SerialBackend;
use sw_proto::pyjson::PyValue;

const PROFILE: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    login_regex: 'login: ?$'\n    password_regex: 'Password: ?$'\n    user_env: SW_USER\n    pass_env: SW_PASS\n    ready_probe: 'echo __BC20_READY__${nonce}'\n    timeout_s: 0.15\n";
const RETENTION_TCP_PROFILE: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    ready_probe: 'echo __TCP_READY__${nonce}'\n    timeout_s: 5.0\n";
const PASSTHROUGH_PROFILE: &str = "profiles:\n  t:\n    platform: passthrough\n    prompt_regex: '(?m)^MCU> '\n    ready_probe: ''\n";
const TELNET_GREETING: &[u8] = &[0xff, 0xfb, 0x01, 0xff, 0xfb, 0x03, 0xff, 0xfd, 0x03, 0xff, 0xfb, 0x00];

fn rig(explicit: bool) -> ServiceRig {
    let yaml = if explicit {
        format!(
            "{PROFILE}targets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        )
    } else {
        PROFILE.to_string()
    };
    let env = Arc::new(FakeEnv::default());
    {
        let mut vars = env.vars.lock().unwrap_or_else(|e| e.into_inner());
        vars.insert("SW_USER".into(), "root".into());
        vars.insert("SW_PASS".into(), "pw-test".into());
    }
    ServiceRig::build_with_env_console_backend(
        RigSpec {
            yaml,
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: usize::from(explicit),
            allowlist: None,
            wait_ready: Vec::new(),
        },
        env,
        "pty",
    )
}

fn text(value: &PyValue) -> &str {
    value.as_str().expect("文字欄位")
}

fn verify_rpc_path(explicit: bool) {
    let rig = rig(explicit);
    rig.wait_state("COM0", "ATTACHED");
    let initial = rig.session("COM0").expect("COM0 session");
    let initial_error = text(&initial["last_error"]).to_string();
    let expected_error = if explicit {
        "READY_NONCE_TIMEOUT"
    } else {
        "LOGIN_PROMPT_TIMEOUT"
    };
    assert_eq!(
        initial_error,
        expected_error,
        "explicit={explicit}: preserve the precise initial login error"
    );
    assert_eq!(initial["bridge_generation"], PyValue::from(1));
    let dev = rig.device(REAL_A);
    assert_eq!(dev.open_count(), 1, "初次 readiness 失敗沿用已開 bridge");
    assert_eq!(dev.close_count(), 0, "核准 readiness 失敗不關閉原 bridge");

    let before_human = dev.tx_len();
    let attached = rig.call(
        "session.console_attach",
        r#"{"selector":"COM0","label":"manual recovery"}"#,
    );
    assert_eq!(attached["ok"], PyValue::Bool(true), "人工 console 應能接入：{attached:?}");
    assert_eq!(attached["interactive_owner"], PyValue::Bool(true));
    let client_id = text(&attached["client_id"]).to_string();
    let (_, console) = rig
        .console
        .as_ref()
        .expect("PTY 替身 factory")
        .created()
        .last()
        .cloned()
        .expect("已建立 human console PTY");

    dev.push_rx(b"manual RX after readiness failure\r\n");
    wait_until("保留 bridge 的 RX 傳到 human console", || {
        console
            .written()
            .windows(b"manual RX after readiness failure".len())
            .any(|w| w == b"manual RX after readiness failure")
    });

    console.push_input(b"manual-login\r\n");
    wait_until("human console bytes 經原 bridge 送出", || {
        dev.tx_since(before_human)
            .windows(b"manual-login\r\n".len())
            .any(|w| w == b"manual-login\r\n")
    });
    // 位元組出現在 UART 上只代表 writer 已寫出；writer 的結算回報（TX ledger）可能尚未回到 actor。TX 路徑每筆被
    // 延遲時，緊接著的 recover 會碰上仍在結算的 human 工作而不重探（recovered:false）。先等這個明確的結算事件，
    // 再進入「人工輸入之後的 recover」。
    wait_human_tx_lane_quiescent(&rig, "人工輸入的 writer 結算完成");
    let before_rejected_agent = dev.tx_len();
    let rejected = rig.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"echo agent-must-wait","timeout_s":1}"#,
    );
    assert_eq!(rejected["error_code"], PyValue::from("SESSION_NOT_READY"));
    assert_eq!(dev.tx_len(), before_rejected_agent, "ATTACHED 的 agent RPC 必須零 TX");

    let detached = rig.call(
        "session.console_detach",
        &format!(r#"{{"selector":"COM0","client_id":"{client_id}"}}"#),
    );
    assert_eq!(detached["ok"], PyValue::Bool(true), "{detached:?}");

    // 初次自動 probe 未回應此專用 nonce；手動恢復後才由 DUT fixture 回應，READY 因此受 nonce 證據約束。
    dev.on_tx_match("^$", Box::new(|_| b"root@t:/# ".to_vec()));
    dev.on_tx_match(
        r"__BC20_READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            let nonce = text
                .split("__BC20_READY__")
                .nth(1)
                .unwrap_or("")
                .chars()
                .take_while(|c| c.is_ascii_hexdigit())
                .collect::<String>();
            format!("__BC20_READY__{nonce}\r\nroot@t:/# ").into_bytes()
        }),
    );
    let recovered = rig.call("session.recover", r#"{"selector":"COM0"}"#);
    assert_eq!(recovered["ok"], PyValue::Bool(true), "{recovered:?}");
    rig.wait_state("COM0", "READY");
    let ready = rig.session("COM0").expect("READY session");
    assert_eq!(ready["last_error"], PyValue::Null);
    assert_eq!(ready["bridge_generation"], initial["bridge_generation"]);
    assert_eq!(dev.open_count(), 1, "重新驗證仍使用原 bridge");
    assert_eq!(dev.close_count(), 0, "重新驗證期間沒有 drain/reopen");
    assert!(
        dev.tx_since(before_human)
            .windows(b"__BC20_READY__".len())
            .any(|w| w == b"__BC20_READY__"),
        "恢復期間送出 nonce probe"
    );
}

fn tcp_console_connect(endpoint: &str) -> TcpStream {
    let (host, port) = endpoint.rsplit_once(':').expect("TCP host:port");
    assert_eq!(host, "127.0.0.1", "console listener 只能綁 loopback");
    TcpStream::connect((host, port.parse::<u16>().expect("TCP port"))).expect("連接原生 TCP console")
}

fn tcp_console_greet(stream: &mut TcpStream) {
    stream.set_read_timeout(Some(Duration::from_secs(5))).expect("設定 TCP console read timeout");
    let mut greeting = [0u8; 12];
    stream.read_exact(&mut greeting).expect("讀取 Telnet greeting");
    assert_eq!(&greeting, TELNET_GREETING);
}

fn console_count_is(rig: &ServiceRig, expected: usize) -> bool {
    rig.call("session.console_list", r#"{"selector":"COM0"}"#)
        .get("consoles")
        .and_then(PyValue::as_array)
        .is_some_and(|rows| rows.len() == expected)
}

fn tcp_console_has_human_owner(rig: &ServiceRig) -> bool {
    rig.call("session.console_list", r#"{"selector":"COM0"}"#)
        .get("consoles")
        .and_then(PyValue::as_array)
        .and_then(|rows| rows.first())
        .and_then(|row| row.get("interactive_owner"))
        == Some(&PyValue::Bool(true))
}

fn tcp_console_input_bytes_enqueued(rig: &ServiceRig) -> u64 {
    rig.mgr
        .console_hub_for_test("COM0")
        .expect("COM0 ConsoleHub")
        .status
        .console_input_bytes_enqueued
        .load(std::sync::atomic::Ordering::Acquire)
}

fn wait_actor_data_barrier(rig: &ServiceRig, stage: &str) {
    assert!(
        rig.mgr
            .wait_data_lane_barrier_for_test("COM0", Duration::from_secs(5)),
        "{stage}：actor 必須完成先前已入 data lane 的事件與同步 effects"
    );
}

fn human_tx_pump_progress(rig: &ServiceRig) -> (u64, u64) {
    let hub = rig
        .mgr
        .console_hub_for_test("COM0")
        .expect("COM0 ConsoleHub");
    (
        hub.status
            .human_tx_pump_submitted
            .load(Ordering::Acquire),
        hub.status
            .human_tx_pump_completed
            .load(Ordering::Acquire),
    )
}

fn wait_human_tx_lane_quiescent(rig: &ServiceRig, stage: &str) {
    assert!(
        rig.mgr
            .wait_human_tx_lane_quiescent_for_test("COM0", Duration::from_secs(5)),
        "{stage}：actor mailbox、human backlog、pump 與 writer 必須在期限內完全靜止"
    );
}

fn wait_human_tx_pump_settled(rig: &ServiceRig, stage: &str) {
    wait_until(stage, || {
        let (submitted, completed) = human_tx_pump_progress(rig);
        submitted == completed
    });
}

fn assert_no_human_tx_since_probe(
    dev: &sw_pal::fakes::serial::FakeDevice,
    probe_tx_end: usize,
    stage: &str,
) {
    let leaked = dev.tx_since(probe_tx_end);
    assert!(
        leaked.is_empty(),
        "{stage}：readiness probe 完成前不得寫入任何 human byte，實際外洩={leaked:?}"
    );
}

#[test]
fn bc20_rpc_tcp_accept_replacement_after_initial_failure() {
    let backend = FakeSerialBackend::new();
    let dev = backend.add_device(REAL_A);
    dev.on_tx_match("^$", Box::new(|_| b"root@t:/# ".to_vec()));
    let spec = RigSpec {
        yaml: format!(
            "{RETENTION_TCP_PROFILE}targets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        ),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: Vec::new(),
    };
    let env = Arc::new(FakeEnv::default());
    let serial_backend: Arc<dyn SerialBackend> = backend;
    let rig = ServiceRig::build_with_native_tcp_console_and_serial_backend(spec, env, serial_backend);
    rig.wait_state("COM0", "ATTACHED");
    let initial = rig.session("COM0").expect("初次 readiness 失敗後仍有 session");
    assert_eq!(text(&initial["last_error"]), "READY_NONCE_TIMEOUT");
    assert_eq!(initial["bridge_generation"], PyValue::from(1));
    assert_eq!(dev.open_count(), 1, "初次 readiness 失敗保留原 handle");
    assert_eq!(dev.close_count(), 0, "初次 readiness 失敗不排空 bridge");

    let attached = rig.call("session.console_attach", r#"{"selector":"COM0","label":"A"}"#);
    assert_eq!(attached.get("ok"), Some(&PyValue::Bool(true)), "{attached:?}");
    let endpoint = text(&attached["endpoint"]).to_string();
    let tx_before_a = dev.tx_len();
    let mut a = tcp_console_connect(&endpoint);
    tcp_console_greet(&mut a);
    wait_until("A 經實際 TCP accept 登記", || console_count_is(&rig, 1));
    a.write_all(b"A").expect("A 傳送 raw human byte");
    wait_until("A 的 TX 經 hub 到原 bridge", || dev.tx_since(tx_before_a).contains(&b'A'));

    a.shutdown(Shutdown::Both).expect("關閉 A socket");
    drop(a);
    wait_until("A EOF 後移除 console", || console_count_is(&rig, 0));

    let tx_before_b = dev.tx_len();
    let mut b = tcp_console_connect(&endpoint);
    tcp_console_greet(&mut b);
    wait_until("B 經 listener accept 並替換 A", || console_count_is(&rig, 1));
    b.write_all(b"B").expect("B 傳送 raw human byte");
    wait_until("B 的 TX 經 hub 到原 bridge", || dev.tx_since(tx_before_b).contains(&b'B'));
    assert_eq!(rig.session("COM0").unwrap()["state"], PyValue::from("ATTACHED"));
    b.shutdown(Shutdown::Both).expect("關閉 B socket");
    drop(b);
    wait_until("B EOF 後移除 console", || console_count_is(&rig, 0));

    let after_replacement = rig.session("COM0").expect("TCP 換人後仍有 session");
    assert_eq!(after_replacement["state"], PyValue::from("ATTACHED"));
    assert_eq!(after_replacement["bridge_generation"], initial["bridge_generation"]);
    assert_eq!(dev.open_count(), 1, "TCP 換人沿用原 handle");
    assert_eq!(dev.close_count(), 0, "TCP 換人期間沒有 drain");
    assert!(dev.tx_since(tx_before_b).contains(&b'B'), "B 的 lease bytes 到達原 UART bridge");
}

#[test]
fn bc20_rpc_tcp_accept_replacement_during_probe_defers_and_replays_current_owner() {
    const A_MARK: &[u8] = b"__A_LOGIN_ONLY__\n";
    const B_MARK: &[u8] = b"__B_LOGIN_ONLY__\n";

    let backend = FakeSerialBackend::new();
    let dev = backend.add_device(REAL_A);
    let blank_probe_count = Arc::new(AtomicUsize::new(0));
    dev.on_tx_match(
        "^$",
        Box::new({
            let blank_probe_count = blank_probe_count.clone();
            move |_| match blank_probe_count.fetch_add(1, Ordering::SeqCst) {
                // 初次 attach 的正式 prompt probe 失敗，留在 ATTACHED 並保留 bridge。
                0 => Vec::new(),
                // 自動重探在同一 bridge 上看見 prompt，接著進入受控 ready nonce probe。
                _ => b"root@t:/# ".to_vec(),
            }
        }),
    );
    let (probe_entered_tx, probe_entered_rx) = crossbeam_channel::bounded::<Vec<u8>>(1);
    dev.on_tx_match(
        r"__TCP_READY__[0-9a-f]+",
        Box::new(move |line: &[u8]| {
            // 不阻塞 actor 的 UART TX；只擷取真實 nonce 命令，讓 FSM 等待測試稍後注入的 RX。
            probe_entered_tx
                .send(line.to_vec())
                .expect("通知自動重探已送出");
            Vec::new()
        }),
    );
    let spec = RigSpec {
        yaml: format!(
            "{RETENTION_TCP_PROFILE}targets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        ),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: Vec::new(),
    };
    let serial_backend: Arc<dyn SerialBackend> = backend;
    let rig = ServiceRig::build_with_native_tcp_console_and_serial_backend(
        spec,
        Arc::new(FakeEnv::default()),
        serial_backend,
    );
    rig.wait_state("COM0", "ATTACHED");
    let initial = rig.session("COM0").expect("初次 prompt failure 後保留 session");
    assert_eq!(initial["last_error"], PyValue::from("PROMPT_UNAVAILABLE"));
    assert_eq!(initial["bridge_generation"], PyValue::from(1));

    let attached = rig.call("session.console_attach", r#"{"selector":"COM0","label":"probe owner"}"#);
    assert_eq!(attached.get("ok"), Some(&PyValue::Bool(true)), "{attached:?}");
    let endpoint = text(&attached["endpoint"]).to_string();
    // 初次登入只送出 `\n`，而且沒有任何 RX，故失敗後的任何一個 Tick 都會開始重探，可能早於這裡。
    // 觀察起點取「初次 probe 之後」這個固定位置，不取「此刻」；也不推進時鐘，以免吃掉已開始的 nonce 等待期限。
    const INITIAL_PROBE: &[u8] = b"\n";
    assert!(dev.tx_since(0).starts_with(INITIAL_PROBE), "初次登入送出 prompt probe");
    let tx_mark = INITIAL_PROBE.len();

    // 以 DeviceWatcher 的正式 Tick control event 進入 ATTACHED 自動重探，避免同步 Recover RPC 持有測試呼叫端。
    assert!(rig.mgr.send_control("COM0", ControlEvent::Tick), "送出自動重探 Tick");
    let probe_line = probe_entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("ATTACHED 自動 nonce probe 應進入受控在途點");
    let probe_text = String::from_utf8_lossy(&probe_line);
    let nonce = probe_text
        .split("__TCP_READY__")
        .nth(1)
        .unwrap_or("")
        .chars()
        .take_while(|ch| ch.is_ascii_hexdigit())
        .collect::<String>();
    assert!(!nonce.is_empty(), "在途 TX 應包含 readiness nonce：{probe_text:?}");
    let probe_tx = dev.tx_since(tx_mark);
    assert!(
        probe_tx.windows(b"__TCP_READY__".len()).any(|w| w == b"__TCP_READY__"),
        "在途 TX 應是實際 ready nonce probe：{probe_tx:?}"
    );
    let probe_tx_end = dev.tx_len();

    let mut a = tcp_console_connect(&endpoint);
    tcp_console_greet(&mut a);
    wait_until("A 在自動重探期間經 TCP accept", || console_count_is(&rig, 1));
    let a_state = rig.session("COM0").expect("A accept 後查 session");
    assert_eq!(a_state["state"], PyValue::from("ATTACHED"));
    assert_eq!(a_state["bridge_generation"], initial["bridge_generation"]);
    assert!(tcp_console_has_human_owner(&rig), "真實 accept 應授予 A raw human lease");
    let input_before_a = tcp_console_input_bytes_enqueued(&rig);
    a.write_all(&A_MARK[..1]).expect("A 傳送第一個 deferred byte");
    wait_until("A 第一個 byte 已由 daemon 收入 session data lane", || {
        tcp_console_input_bytes_enqueued(&rig) == input_before_a + 1
    });
    wait_actor_data_barrier(&rig, "A 第一個 byte 已由 actor 處理");
    wait_human_tx_lane_quiescent(&rig, "A 第一個 byte 可能產生的 writer 工作已結算");
    assert_no_human_tx_since_probe(&dev, probe_tx_end, "A 第一個 byte 已入 daemon");

    a.write_all(&A_MARK[1..]).expect("A 傳送其餘 deferred bytes");
    wait_until("A 全部 bytes 已由 daemon 收入 session data lane", || {
        tcp_console_input_bytes_enqueued(&rig) == input_before_a + A_MARK.len() as u64
    });
    wait_actor_data_barrier(&rig, "A 其餘 bytes 已由 actor 處理");
    wait_human_tx_lane_quiescent(&rig, "A 其餘 bytes 可能產生的 writer 工作已結算");
    assert!(tcp_console_has_human_owner(&rig), "A 傳送 deferred bytes 後 owner 仍由真實 TCP lease 持有");
    assert_no_human_tx_since_probe(&dev, probe_tx_end, "A 完整輸入已入 daemon");
    a.shutdown(Shutdown::Both).expect("probe 中關閉 A socket");
    drop(a);
    wait_until("A EOF 在 probe 中移除舊 owner", || console_count_is(&rig, 0));
    assert_no_human_tx_since_probe(&dev, probe_tx_end, "A EOF 後");

    let mut b = tcp_console_connect(&endpoint);
    tcp_console_greet(&mut b);
    wait_until("B 在同一 probe 期間經 accept 換人", || console_count_is(&rig, 1));
    let b_state = rig.session("COM0").expect("B accept 後查 session");
    assert_eq!(b_state["state"], PyValue::from("ATTACHED"));
    assert_eq!(b_state["bridge_generation"], initial["bridge_generation"]);
    assert!(tcp_console_has_human_owner(&rig), "B 的真實 accept 應授予新 raw human lease");
    let input_before_b = tcp_console_input_bytes_enqueued(&rig);
    b.write_all(&B_MARK[..1]).expect("B 傳送第一個 deferred byte");
    wait_until("B 第一個 byte 已由 daemon 收入 session data lane", || {
        tcp_console_input_bytes_enqueued(&rig) == input_before_b + 1
    });
    wait_actor_data_barrier(&rig, "B 第一個 byte 已由 actor 處理");
    wait_human_tx_lane_quiescent(&rig, "B 第一個 byte 可能產生的 writer 工作已結算");
    assert_no_human_tx_since_probe(&dev, probe_tx_end, "B 第一個 byte 已入 daemon");

    // 受控重現完成回報與 backlog：先讓 writer 因 probe fence 回報未提交，再暫停 actor 收取 HumanTxCompleted。
    let (completion_entered, completion_release) = rig
        .mgr
        .pause_next_human_tx_completed_for_test("COM0")
        .expect("COM0 actor 完成事件延遲鉤子");
    assert!(rig.mgr.seed_human_tx_lane_for_test(
        "COM0",
        b"__I227_FIRST__".to_vec(),
        b"__I227_BACKLOG__".to_vec(),
        Duration::from_secs(5),
    ));
    completion_entered
        .recv_timeout(Duration::from_secs(5))
        .expect("actor 已取出 HumanTxCompleted 並停在 dispatch 前");
    wait_human_tx_pump_settled(&rig, "受控交錯中 pump 已收到 writer 結果");
    let (submitted, completed) = human_tx_pump_progress(&rig);
    assert_eq!(submitted, completed, "舊 pump 計數此時已相等");
    assert!(
        !rig
            .mgr
            .wait_human_tx_lane_quiescent_for_test("COM0", Duration::from_millis(40)),
        "完成事件尚未處理且 backlog 尚未結算時，human lane 屏障不得放行"
    );
    completion_release.send(()).expect("放行 HumanTxCompleted dispatch");
    wait_human_tx_lane_quiescent(&rig, "完成回報及其 backlog 衍生工作已完整結算");
    assert_no_human_tx_since_probe(&dev, probe_tx_end, "受控完成回報與 backlog 收斂後");

    // 若回歸錯誤路由了 B 輸入，先讓 writer 停在 UART submit 前；稍後在 probe 仍未完成時放行並核對結算結果。
    dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    b.write_all(&B_MARK[1..]).expect("B 傳送其餘 deferred bytes");
    wait_until("B 全部 bytes 已由 daemon 收入 session data lane", || {
        tcp_console_input_bytes_enqueued(&rig) == input_before_b + B_MARK.len() as u64
    });
    wait_actor_data_barrier(&rig, "B 其餘 bytes 已由 actor 處理");
    assert!(tcp_console_has_human_owner(&rig), "B 傳送 deferred bytes 後 owner 由 B 持有");
    assert_no_human_tx_since_probe(&dev, probe_tx_end, "B 完整輸入已由 actor 處理、writer 可能尚未結算");
    dev.release_pause();
    wait_human_tx_lane_quiescent(&rig, "B 輸入可能產生的 writer 工作已完成 UART 結算");
    assert_no_human_tx_since_probe(&dev, probe_tx_end, "B writer 結算後且 nonce probe 仍未完成");
    dev.clear_write_script();

    let during_probe = dev.tx_since(tx_mark);
    assert!(!during_probe.windows(A_MARK.len()).any(|w| w == A_MARK), "A bytes 不得交錯登入 TX");
    assert!(!during_probe.windows(B_MARK.len()).any(|w| w == B_MARK), "B bytes 在 probe 結束前不得 TX");
    wait_human_tx_lane_quiescent(&rig, "放行 nonce 回應前的第二次 human lane 靜止屏障");
    assert_no_human_tx_since_probe(&dev, probe_tx_end, "放行 nonce 回應前再次核對 TX 邊界");
    dev.push_rx(format!("__TCP_READY__{nonce}\r\nroot@t:/# ").as_bytes());

    rig.wait_state("COM0", "READY");
    wait_until("B deferred bytes 與 A 的孤兒完整行都已回放", || {
        let tx = dev.tx_since(tx_mark);
        tx.windows(B_MARK.len()).any(|w| w == B_MARK) && tx.windows(A_MARK.len()).any(|w| w == A_MARK)
    });
    let after_probe = dev.tx_since(tx_mark);
    let nonce_at = after_probe
        .windows(b"__TCP_READY__".len())
        .position(|w| w == b"__TCP_READY__")
        .expect("原 bridge 上送出 nonce probe");
    let b_at = after_probe
        .windows(B_MARK.len())
        .position(|w| w == B_MARK)
        .expect("B 的 deferred payload 回放到 UART");
    assert!(nonce_at < b_at, "B bytes 必須在 nonce probe 完成後回放");
    // issue 355（BC-28，O2／O4／O8）：A EOF 前已收下的完整行屬孤兒輸入，依 DeferredBuffer 的既有順序回放恰一次。
    // B 的輸入在 probe 中曾被取出回放、因 probe fence 未送出而依 D-15(3) 放回所有 entry 之前，故排在 A 之前。
    let a_hits: Vec<usize> = after_probe
        .windows(A_MARK.len())
        .enumerate()
        .filter(|(_, w)| *w == A_MARK)
        .map(|(i, _)| i)
        .collect();
    assert_eq!(a_hits.len(), 1, "A EOF 前收下的完整行必須恰好回放一次");
    assert!(nonce_at < a_hits[0], "A 的孤兒完整行必須在 nonce probe 完成後回放");
    assert!(b_at < a_hits[0], "依 DeferredBuffer 既有順序：放回前端的 B 在 A 的孤兒行之前");

    let ready = rig.session("COM0").expect("READY session");
    assert_eq!(ready["bridge_generation"], initial["bridge_generation"]);
    assert_eq!(ready["last_error"], PyValue::Null);
    assert_eq!(dev.open_count(), 1, "probe 中 accept／換人沿用同一 UART handle");
    assert_eq!(dev.close_count(), 0, "probe 中 accept／換人不 drain bridge");
    b.shutdown(Shutdown::Both).expect("關閉 B socket");
    drop(b);
    wait_until("B EOF 後移除 console", || console_count_is(&rig, 0));
}

fn passthrough_spec() -> RigSpec {
    RigSpec {
        yaml: format!(
            "{PASSTHROUGH_PROFILE}targets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        ),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: Vec::new(),
    }
}

#[test]
fn bc20_rpc_open_and_read_failures_remain_detaching_controls() {
    let backend = FakeSerialBackend::new();
    let dev = backend.add_device(REAL_A);
    let serial_backend: Arc<dyn SerialBackend> = backend.clone();
    let rig = ServiceRig::build_with_serial_backend(passthrough_spec(), Some(serial_backend));
    rig.wait_state("COM0", "ATTACHED");
    assert_eq!(dev.tx_len(), 0, "passthrough control 初始 attach 零 TX");

    let released = rig.call(
        "device.release",
        r#"{"selector":"COM0","source":"agent:i227","reason":"open failure control"}"#,
    );
    assert_eq!(released.get("ok"), Some(&PyValue::Bool(true)), "{released:?}");
    rig.wait_state("COM0", "RELEASED");
    backend.deny_access(REAL_A);
    let tx_before_open_failure = dev.tx_len();
    let open_failed = rig.call("device.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(open_failed.get("ok"), Some(&PyValue::Bool(false)), "{open_failed:?}");
    assert_eq!(open_failed.get("error_code"), Some(&PyValue::from("DEVICE_STILL_HELD")));
    assert_eq!(rig.session("COM0").unwrap()["state"], PyValue::from("RELEASED"));
    assert_eq!(dev.open_attempts(), 2, "release 後的 RPC attach 實際嘗試開埠");
    assert_eq!(dev.open_count(), 1, "被拒絕的 open 不建立第二個 handle");
    assert_eq!(dev.tx_len(), tx_before_open_failure, "開埠失敗控制零 TX");

    let read_backend = FakeSerialBackend::new();
    let read_dev = read_backend.add_device(REAL_A);
    let read_serial: Arc<dyn SerialBackend> = read_backend;
    let read_rig = ServiceRig::build_with_serial_backend(passthrough_spec(), Some(read_serial));
    read_rig.wait_state("COM0", "ATTACHED");
    let tx_before_read_failure = read_dev.tx_len();
    read_dev.remove();
    wait_until("FakeSerial read failure 進入 detach", || {
        read_dev.read_errors() > 0
            && read_rig
                .session("COM0")
                .is_some_and(|session| session.get("state") == Some(&PyValue::from("DETACHED")))
    });
    assert_eq!(read_dev.open_count(), 1, "read failure 來自已開啟的原 bridge");
    assert_eq!(read_dev.close_count(), 1, "read failure 關閉故障 bridge");
    assert_eq!(read_dev.tx_len(), tx_before_read_failure, "read failure control 不新增 TX");
}

#[test]
fn bc20_explicit_login_timeout_console_rx_and_manual_recovery() {
    verify_rpc_path(true);
}

#[test]
fn bc20_dynamic_login_timeout_console_rx_and_manual_recovery() {
    verify_rpc_path(false);
}
