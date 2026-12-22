//! i267（BC-21）：真 ServiceRig 的 RPC 被動 transport health 接線。
#![cfg(feature = "test-fakes")]

mod support;

use std::time::{Duration, Instant};

use support::{ServiceRig, RigSpec, BY_ID_A, REAL_A};
use sw_pal::fakes::console::FakeConsoleRef;
use sw_proto::pyjson::{PyDict, PyValue};

const CRED_SHELL: &str = "profiles:\n  c:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    login_regex: 'login: ?$'\n    password_regex: 'Password: ?$'\n    user_env: SW_T_U\n    pass_env: SW_T_P\n    env_file: /nonexistent/i267.env\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: c, device_by_id: /s/by-id/usb-A}\n";

fn dict<'a>(value: &'a PyValue, where_: &str) -> &'a PyDict {
    let PyValue::Dict(value) = value else {
        panic!("{where_}：預期 dict，實際 {value:?}")
    };
    value
}

fn keys(value: &PyDict) -> Vec<&str> {
    value.0.keys().map(String::as_str).collect()
}

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if ready() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("等待 {what} 逾時");
}

fn passive_snapshot(rig: &ServiceRig) -> PyDict {
    rig.mgr
        .passive_transport_snapshot_for_test("COM0")
        .expect("passive snapshot")
}

fn human_tx_wal_rows(rig: &ServiceRig, payload_b64: &str) -> usize {
    rig.wal
        .tail_raw_with_meta(None, Some("COM0"), 10_000)
        .expect("讀 WAL")
        .0
        .iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("TX")
                && row
                    .get("source")
                    .and_then(PyValue::as_str)
                    .is_some_and(|source| source.starts_with("human:"))
                && row.get("payload_b64").and_then(PyValue::as_str) == Some(payload_b64)
        })
        .count()
}

fn rx_wal_rows(rig: &ServiceRig, payload_b64: &str) -> usize {
    rig.wal
        .tail_raw_with_meta(None, Some("COM0"), 10_000)
        .expect("讀 WAL")
        .0
        .iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("RX")
                && row
                    .get("source")
                    .and_then(PyValue::as_str)
                    .is_some_and(|source| source == "device")
                && row.get("payload_b64").and_then(PyValue::as_str) == Some(payload_b64)
        })
        .count()
}

fn wait_for_passive_tx_barriers(
    rig: &ServiceRig,
    finish_before: i64,
    payload_b64: &str,
) {
    wait_for("passive witness 與 TX WAL 雙屏障", || {
        let snapshot = passive_snapshot(rig);
        snapshot["tx_finish_count"].as_i64().unwrap_or(0) > finish_before
            && !snapshot["first_unanswered_tx_mono"].is_null()
            && human_tx_wal_rows(rig, payload_b64) == 1
    });
}

fn cred_attached() -> ServiceRig {
    let rig = ServiceRig::build(RigSpec {
        yaml: CRED_SHELL.to_string(),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: Vec::new(),
    });
    rig.wait_state("COM0", "ATTACHED");
    rig
}

fn cred_attached_with_console() -> ServiceRig {
    let rig = ServiceRig::build_with_pty_console(RigSpec {
        yaml: CRED_SHELL.to_string(),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: Vec::new(),
    });
    rig.wait_state("COM0", "ATTACHED");
    rig
}

fn stalled_terminal_console() -> (ServiceRig, FakeConsoleRef) {
    let rig = cred_attached_with_console();
    rig.mgr.set_usb_busid_for_test("COM0", Some("1-3"));
    rig.device(REAL_A).push_rx(b"periodic before stall\n");
    wait_for("reader 接收原始 RX", || {
        rig.session("COM0")
            .is_some_and(|session| !session["last_rx_at"].is_null())
    });

    let attached = rig.call("session.console_attach", r#"{"selector":"COM0"}"#);
    let vtty = attached["vtty"]
        .as_str()
        .expect("console_attach 應回 vtty");
    let io = rig
        .console
        .as_ref()
        .expect("PTY console")
        .created()
        .into_iter()
        .find(|(path, _)| path == vtty)
        .expect("console factory 應有 vtty")
        .1;
    let finish_before = passive_snapshot(&rig)["tx_finish_count"]
        .as_i64()
        .expect("tx finish count");
    // issue 264：human TX 用不開 human 行、也不開半行的 Ctrl-U（H3(a)）；一般按鍵會開啟半行（H1），之後的
    // self-test 依 H2 立即回 SESSION_BUSY。
    io.push_input(b"\x15");
    wait_for_passive_tx_barriers(&rig, finish_before, "FQ==");
    rig.clock.advance(Duration::from_secs(60));
    rig.mgr.on_tick();
    (rig, io)
}

#[test]
fn credentials_terminal_exposes_rx_quiet_through_list_and_self_test() {
    let rig = cred_attached();
    let device = rig.device(REAL_A);
    device.push_rx(b"periodic output\n");
    wait_for("reader 接收原始 RX", || {
        rig.session("COM0")
            .is_some_and(|session| !session["last_rx_at"].is_null())
    });

    rig.clock.advance(Duration::from_secs(60));
    rig.mgr.on_tick();
    let before_tx = (device.tx_len(), device.write_calls(), device.os_submits());
    let before_wal = rig.wal.current_seq();

    let session = rig.session("COM0").expect("COM0");
    assert_eq!(session["last_error"], PyValue::from("CREDENTIALS_UNRESOLVED"));
    let listed = session
        .get("transport_health")
        .expect("session.list 應揭露 60 秒 RX 靜默");
    assert_eq!(
        dict(listed, "session transport_health")["status"],
        PyValue::from("rx_quiet")
    );

    let result = rig.call("session.self_test", r#"{"selector":"COM0"}"#);
    assert_eq!(result["classification"], PyValue::from("ATTACHED_NOT_READY"));
    let nested = dict(&result["session"], "self-test session")
        .get("transport_health")
        .expect("self-test 應沿用 session 的相同診斷快照");
    assert_eq!(nested, listed, "session.list 與 self-test 應使用同一門檻與快照");
    assert_eq!(result.get("probe_ok"), None, "被動診斷不得送 self-test probe");
    assert_eq!(
        (device.tx_len(), device.write_calls(), device.os_submits()),
        before_tx,
        "被動診斷查詢不得增加 UART bytes、write 或 OS submit"
    );
    assert_eq!(rig.wal.current_seq(), before_wal, "被動診斷查詢不得寫 TX WAL");
}

#[test]
fn credentials_terminal_stall_is_visible_through_rpc_without_new_tx() {
    let (rig, _console) = stalled_terminal_console();
    let device = rig.device(REAL_A);
    let side_effects = (
        device.tx_len(),
        device.write_calls(),
        device.os_submits(),
        rig.wal.current_seq(),
        rig.fs.bytes(support::STATE_PATH),
    );

    let session = rig.session("COM0").expect("COM0");
    assert_eq!(session["state"], PyValue::from("ATTACHED"));
    assert_eq!(session["last_error"], PyValue::from("CREDENTIALS_UNRESOLVED"));
    assert_eq!(session["last_error_detail"], PyValue::Null);
    let listed = dict(
        session
            .get("transport_health")
            .expect("session.list 應顯示 suspected stall"),
        "listed transport_health",
    );
    assert_eq!(listed["status"], PyValue::from("stall_suspected"));
    assert_eq!(listed["busid"], PyValue::from("1-3"));
    assert_eq!(listed["corroboration"], PyValue::from("not_collected"));
    let hint = listed["hint"].as_str().expect("hint");
    assert!(hint.contains("/sys/bus/usb/devices/1-3/authorized"));
    assert!(hint.contains("尚未證實"));
    assert!(!hint.contains("probe 期間"));

    let result = rig.call("session.self_test", r#"{"selector":"COM0"}"#);
    assert_eq!(result["ok"], PyValue::Bool(true));
    assert_eq!(result["classification"], PyValue::from("TRANSPORT_STALL"));
    assert_eq!(
        keys(&result),
        [
            "ok",
            "classification",
            "session",
            "attached_real_path",
            "current_real_path",
            "attached_vtty",
            "bridge_generation",
            "transport_health",
            "recommended_action",
            "interactive_owner",
            "human_attached",
            "human_active",
            "recovery_mode",
            "command_capable",
            "version",
        ]
    );
    assert_eq!(
        result["recommended_action"],
        PyValue::from("check_host_transport")
    );
    assert_eq!(result.get("probe_ok"), None);
    assert_eq!(
        result["transport_health"],
        dict(&result["session"], "self-test session")["transport_health"]
    );
    assert_eq!(
        dict(&result["transport_health"], "top transport_health")["busid"],
        PyValue::from("1-3")
    );
    assert_eq!(
        (
            device.tx_len(),
            device.write_calls(),
            device.os_submits(),
            rig.wal.current_seq(),
            rig.fs.bytes(support::STATE_PATH),
        ),
        side_effects,
        "診斷查詢不得增加 UART bytes/write/OS submit/WAL/state"
    );
}

#[test]
fn rx_resumption_clears_health_and_rearms_without_changing_terminal() {
    let (rig, io) = stalled_terminal_console();
    let last_rx_before_restore = rig.session("COM0").expect("COM0")["last_rx_at"]
        .as_str()
        .expect("stall 前應已有 last_rx_at")
        .to_owned();
    rig.device(REAL_A).push_rx(b"RX restored\n");
    wait_for("RX 恢復清除診斷", || {
        rig.session("COM0")
            .is_some_and(|session| session.get("transport_health").is_none())
    });
    wait_for("RX 恢復 WAL 與 actor 收尾", || {
        rx_wal_rows(&rig, "UlggcmVzdG9yZWQK") == 1
            && rig.session("COM0").is_some_and(|session| {
                session["last_rx_at"].as_str() != Some(last_rx_before_restore.as_str())
            })
    });
    let after_restore = rig.session("COM0").expect("COM0");
    assert_eq!(
        after_restore["last_error"],
        PyValue::from("CREDENTIALS_UNRESOLVED")
    );
    assert_eq!(after_restore["last_error_detail"], PyValue::Null);
    let side_effects = (
        rig.device(REAL_A).tx_len(),
        rig.device(REAL_A).write_calls(),
        rig.device(REAL_A).os_submits(),
        rig.wal.current_seq(),
    );
    let result = rig.call("session.self_test", r#"{"selector":"COM0"}"#);
    assert_eq!(result["classification"], PyValue::from("ATTACHED_NOT_READY"));
    assert_eq!(result.get("probe_ok"), None);
    assert_eq!(
        (
            rig.device(REAL_A).tx_len(),
            rig.device(REAL_A).write_calls(),
            rig.device(REAL_A).os_submits(),
            rig.wal.current_seq(),
        ),
        side_effects,
        "RX 恢復後查詢不得新增副作用"
    );

    let finish_before = passive_snapshot(&rig)["tx_finish_count"]
        .as_i64()
        .expect("tx finish count");
    io.push_input(b"y");
    wait_for_passive_tx_barriers(&rig, finish_before, "eQ==");
    rig.clock.advance(Duration::from_secs(60));
    rig.mgr.on_tick();
    let again = rig.session("COM0").expect("COM0");
    assert_eq!(
        dict(&again["transport_health"], "rearmed health")["status"],
        PyValue::from("stall_suspected")
    );
    assert_eq!(
        again["last_error"],
        PyValue::from("CREDENTIALS_UNRESOLVED")
    );
}

#[test]
fn normal_quiet_and_never_rx_are_not_reported_as_stall() {
    let rig = cred_attached();
    rig.clock.advance(Duration::from_secs(120));
    rig.mgr.on_tick();
    assert!(
        rig.session("COM0")
            .expect("COM0")
            .get("transport_health")
            .is_none(),
        "從未 RX 的 session 不得因長時間無輸出得到 health"
    );

    rig.device(REAL_A).push_rx(b"normal output\n");
    wait_for("正常 RX 到 actor", || {
        rig.session("COM0")
            .is_some_and(|session| !session["last_rx_at"].is_null())
    });
    rig.clock.advance(Duration::from_secs(59));
    rig.mgr.on_tick();
    let session = rig.session("COM0").expect("COM0");
    assert!(session.get("transport_health").is_none());
    let self_test = rig.call("session.self_test", r#"{"selector":"COM0"}"#);
    assert_eq!(
        self_test["classification"],
        PyValue::from("ATTACHED_NOT_READY")
    );
    assert_eq!(self_test.get("probe_ok"), None);
}
