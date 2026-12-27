//! P7 Task 17（08-slice23-login-events.md）：session RPC 接線（self_test／recover／attach／log_*）的 Slice 2.3 行為。
//!
//! 06 T18 已建立分支與參數轉型；本檔以 `ServiceRig`（真 `SessionManager`＋`Service`）回歸鎖定轉型並驗 2.3 新行為。
//! Python 基線：`service.py` 的 session.* 分支、`session_manager.recover_session`／`attach_session`／`log_*`。
//! 未承接（BLOCKED-UPSTREAM，見 p7-local-windows-todo）：`attach_human_lease_branch_last_error_field`（P6 human lease）、
//! `attach_credentials_unresolved_last_error_field`／`attach_resets_credentials_warned`／`attach_state_result_mapping`
//! 的 FLASHING／RECOVERING 子案（需 Task 7 收斂表與 FLASHING 夾具）。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use support::*;
use sw_proto::pyjson::{PyDict, PyValue};

fn keys(d: &PyDict) -> Vec<&str> {
    d.0.keys().map(String::as_str).collect()
}

const PASSTHROUGH: &str = "profiles:\n  u:\n    platform: passthrough\n    prompt_regex: '=> '\n    ready_probe: 'echo x'\ntargets:\n  - {com: COM0, profile: u, device_by_id: /s/by-id/usb-A}\n";

fn passthrough_attached() -> ServiceRig {
    let rig = ServiceRig::build(RigSpec {
        yaml: PASSTHROUGH.to_string(),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec![],
    });
    rig.wait_state("COM0", "ATTACHED");
    rig
}

/// 背景推進 FakeClock（每 20 ms 推 1 s 並送 Tick），直到 `stop` 設立。
fn drive_clock(rig: &ServiceRig, stop: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
    let clock = rig.clock.clone();
    let mgr = rig.mgr.clone();
    std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
            // 測試決定性（二）T1：每一步推進之前先等靜止；20 ms 只是自由推進的步速上限（保留清單），不代表處理完成。
            clock.settle("session_rpc_p7 drive_clock");
            clock.advance(Duration::from_secs(1));
            mgr.on_tick();
            std::thread::sleep(Duration::from_millis(20));
        }
    })
}

#[test]
fn self_test_invalid_args_has_no_command_capable() {
    // service 層 INVALID_ARGS 早退，不補 command_capable（06 T18 回歸）。
    let rig = ServiceRig::ready_shell();
    let r = rig.call("session.self_test", "{}");
    assert_eq!(keys(&r), ["ok", "error_code", "version"]);
    assert_eq!(r["error_code"], PyValue::from("INVALID_ARGS"));
}

#[test]
fn self_test_bad_timeout_before_selector_is_exception() {
    // `py_float(params.get("timeout_s") or 2.0)` 在 selector 驗證之前：非法數字字串即使 selector 空也是 EXCEPTION。
    let rig = ServiceRig::ready_shell();
    let err = rig.call_err("session.self_test", r#"{"timeout_s":"x"}"#);
    assert!(err.message.contains("could not convert string to float"), "{}", err.message);
}

#[test]
fn self_test_not_found_has_lease_ctx_and_command_capable_false() {
    let rig = ServiceRig::ready_shell();
    let r = rig.call("session.self_test", r#"{"selector":"COM9"}"#);
    assert_eq!(r["error_code"], PyValue::from("SESSION_NOT_FOUND"));
    assert_eq!(r["selector"], PyValue::from("COM9"));
    for k in ["interactive_owner", "human_attached", "human_active", "recovery_mode"] {
        assert!(r.get(k).is_some(), "缺 {k}：{r:?}");
    }
    assert_eq!(r["command_capable"], PyValue::Bool(false));
}

#[test]
fn recover_force_string_false_is_true() {
    // `force = bool(params.get("force"))`：`"false"` 為非空字串 → 真，ATTACHED 走 force（clear＋reattach）而非 REPROBE。
    let rig = passthrough_attached();
    let stop = Arc::new(AtomicBool::new(false));
    let driver = drive_clock(&rig, stop.clone());
    let r = rig.call("session.recover", r#"{"selector":"COM0","force":"false"}"#);
    stop.store(true, Ordering::SeqCst);
    driver.join().unwrap();
    assert_eq!(r["action"], PyValue::from("FORCE_CLEAR_REATTACH"), "{r:?}");
    // 對照：force 缺省 → REPROBE（passthrough 不 probe，SC-35）。
    let rig = passthrough_attached();
    let r = rig.call("session.recover", r#"{"selector":"COM0"}"#);
    assert_eq!(r["action"], PyValue::from("REPROBE"), "{r:?}");
}

#[test]
fn attach_passthrough_attached_ok_no_probe() {
    // SC-35：passthrough（有 ready_probe）ATTACHED 的 session.attach → `{"ok":true,"session":…}`、零 TX、仍 ATTACHED。
    let rig = passthrough_attached();
    let before = rig.device(REAL_A).write_calls();
    let r = rig.call("session.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(keys(&r), ["ok", "session", "version"]);
    assert_eq!(r["ok"], PyValue::Bool(true));
    assert_eq!(rig.device(REAL_A).write_calls(), before, "passthrough 不得 probe");
    assert_eq!(
        rig.session("COM0").unwrap()["state"],
        PyValue::from("ATTACHED")
    );
}

#[test]
fn log_rpcs_shapes() {
    // `log_responses` golden 的鍵序（service 層另附 `version`）；`session.log_status` 屬可安全重送的唯讀方法。
    let rig = ServiceRig::ready_shell();
    let st = rig.call("session.log_status", r#"{"selector":"COM0"}"#);
    assert_eq!(keys(&st), ["ok", "active", "session", "version"]);
    let stop = rig.call("session.log_stop", r#"{"selector":"COM0"}"#);
    assert_eq!(keys(&stop), ["ok", "error_code", "session", "version"]);
    assert_eq!(stop["error_code"], PyValue::from("NO_ACTIVE_CAPTURE"));
    for m in ["session.log_start", "session.log_stop", "session.log_status"] {
        let r = rig.call(m, r#"{"selector":"COM9"}"#);
        assert_eq!(keys(&r), ["ok", "error_code", "selector", "version"], "{m}");
        assert_eq!(r["error_code"], PyValue::from("SESSION_NOT_FOUND"), "{m}");
    }
    assert!(sw_proto::constants::RETRYABLE_READONLY_METHODS.contains(&"session.log_status"));
    assert!(!sw_proto::constants::RETRYABLE_READONLY_METHODS.contains(&"session.log_start"));
}

#[test]
fn session_public_fields_p7() {
    // `session.get_state` 的 session 鍵序＝Python `SessionRuntime.to_public_dict()`（golden `log_responses:001` 擷取）。
    let rig = ServiceRig::ready_shell();
    let s = rig.session("COM0").expect("COM0");
    assert_eq!(
        keys(&s),
        [
            "session_id", "profile", "com", "alias", "act_no", "device_by_id", "platform", "profile_source",
            "command_capable", "state", "last_error", "last_error_detail", "detached_at", "last_ready_at", "vtty",
            "attached_real_path", "bridge_generation", "recovering", "interactive_session_id", "foreground_busy",
            "fg_cmd_expected_duration_s", "console_count", "last_state_change_at", "last_rx_at", "last_tx_at",
            "last_probe_at", "reprobe_attempts", "next_reprobe_at", "reprobe_exhausted", "boot_quiet_remaining_s",
            // origin/main `sw_core/session_manager.py:897-903` 於 reconfirm 剩餘秒數後插入證據等待剩餘秒數（#243）。
            "ready_reconfirm_pending", "ready_reconfirm_failed", "ready_reconfirm_remaining_s",
            "boot_evidence_wait_remaining_s", "idle_for_ms",
            "last_rx_age_s", "last_tx_age_s", "rx_bytes_last_10s", "rx_rate_bps", "outstanding_commands",
            "activity_classification", "released_by", "released_at", "released_reason", "capture",
            "drain_stalled", "drain_timeout_epoch",
        ]
    );
    // 2.3 起 reprobe 欄位為實值：READY 時 attempts 0、未排程、未耗盡。
    assert_eq!(s["reprobe_attempts"], PyValue::from(0));
    assert_eq!(s["next_reprobe_at"], PyValue::Null);
    assert_eq!(s["reprobe_exhausted"], PyValue::Bool(false));
    // 未進非同步 reboot 證據等待：`boot_evidence_wait_active` 為假 → None（`session_manager.py:898-902`）。
    assert_eq!(s["boot_evidence_wait_remaining_s"], PyValue::Null);
}

// --- Task 17 剩餘列（Task 7 OD-35 後解除阻擋）：帳密未解析的 attach 回應與再告警（SC-34、#140）。

const CRED_SHELL: &str = "profiles:\n  c:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    login_regex: 'login: ?$'\n    password_regex: 'Password: ?$'\n    user_env: SW_T_U\n    pass_env: SW_T_P\n    env_file: /nonexistent/s21.env\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: c, device_by_id: /s/by-id/usb-A}\n";

fn cred_attached() -> ServiceRig {
    let rig = ServiceRig::build(RigSpec {
        yaml: CRED_SHELL.to_string(),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec![],
    });
    rig.wait_state("COM0", "ATTACHED");
    rig
}

const CRED_UNLOCK: &str = "profiles:\n  c:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    ready_probe: 'echo __READY__${nonce} && true'\n    console_unlock_env: SW_T_UNLOCK\n    console_unlock_idle_s: 0.01\n    timeout_s: 3.0\ntargets:\n  - {com: COM0, profile: c, device_by_id: /s/by-id/usb-A}\n";

fn unlock_attached() -> ServiceRig {
    let rig = ServiceRig::build(RigSpec {
        yaml: CRED_UNLOCK.to_string(),
        devices: vec![(BY_ID_A.into(), REAL_A.into())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: vec![],
    });
    rig.wait_state("COM0", "ATTACHED");
    assert_eq!(rig.session("COM0").unwrap()["last_error"], PyValue::from("CREDENTIALS_UNRESOLVED"));
    rig
}

/// COM0 目前 actor 的 RX 視窗（等待與診斷用）。
fn com0_rx(rig: &ServiceRig) -> Arc<sw_core::uart_bridge::RxShared> {
    let sid = rig.mgr.resolve("COM0").expect("COM0 session id");
    rig.mgr
        .actor_snapshot_for_test(&sid)
        .expect("COM0 actor RX snapshot")
        .0
}

fn inject_visible_unlock_prompt(rig: &ServiceRig) {
    let prompt = b"\r\nroot@t:/# ";
    let rx = com0_rx(rig);
    let base = rx_baseline(&rx);
    rig.device(REAL_A).push_rx(prompt);
    wait_visible_unlock_prompt(rig, &rx, &base, prompt);
}

fn wait_visible_unlock_prompt(
    rig: &ServiceRig,
    rx: &sw_core::uart_bridge::RxShared,
    base: &RxBaseline,
    prompt: &[u8],
) {
    // issue 383：計數已增加時 reader 仍可能停在發布之前，必須等這整段 prompt 進入視窗。
    wait_reply_published(rx, base, prompt, "visible console prompt");
    wait_until_within("visible console prompt reaches session RX", Duration::from_secs(30), || {
        rig.session("COM0")
            .and_then(|session| session.get("rx_bytes_last_10s").and_then(PyValue::as_i64))
            .is_some_and(|bytes| bytes > 0)
    });
}

/// 離開測試（包含斷言失敗）也放行 reader，避免 rig 收尾被測試的屏障卡住。
struct PromptPublicationPause(crossbeam_channel::Sender<()>);

impl Drop for PromptPublicationPause {
    fn drop(&mut self) {
        let _ = self.0.try_send(());
    }
}

fn bc19_rpc_waits_for_prompt_publication(method: &str, command: &str) {
    let rig = unlock_attached();
    let rx = com0_rx(&rig);
    let base = rx_baseline(&rx);
    let prompt = b"\r\nroot@t:/# ";
    let (paused_tx, paused_rx) = crossbeam_channel::bounded(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded(1);
    let pause = PromptPublicationPause(release_tx.clone());
    rx.set_before_wal_hook_for_test(Some(Arc::new(move |bytes| {
        assert_eq!(bytes, prompt);
        paused_tx.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(30)).expect("放行 prompt 發布");
    })));
    rig.device(REAL_A).push_rx(prompt);
    paused_rx.recv_timeout(Duration::from_secs(30)).expect("reader 已計數、尚未發布");
    assert_eq!(rx.total_bytes(), base.total_bytes + prompt.len() as u64);
    assert_eq!(rx.snapshot_len(), base.window_end);
    assert_eq!(rx.raw_publication_pending_for_test(), 1);
    assert!(rig.session("COM0").unwrap()["rx_bytes_last_10s"].as_i64().is_some_and(|n| n > 0));

    // 負對照：舊等待此時已放行，重現 issue 的原始回應，且不能送出任何 TX。
    let before_tx = rig.device(REAL_A).tx_len();
    let early = rig.call(method, r#"{"selector":"COM0"}"#);
    if method == "session.attach" {
        assert_eq!(early.get("ok"), Some(&PyValue::Bool(false)), "{early:?}");
        assert_eq!(early.get("error_code"), Some(&PyValue::from("SESSION_NOT_READY")));
        assert_eq!(early.get("last_error"), Some(&PyValue::from("CREDENTIALS_UNRESOLVED")));
    } else {
        assert_eq!(early.get("action"), Some(&PyValue::from("REPROBE")));
        assert_eq!(early.get("recovered"), Some(&PyValue::Bool(false)), "{early:?}");
    }
    assert_eq!(rig.session("COM0").unwrap()["state"], PyValue::from("ATTACHED"));
    assert_eq!(rig.session("COM0").unwrap()["last_error"], PyValue::from("CREDENTIALS_UNRESOLVED"));
    assert_eq!(rig.device(REAL_A).tx_len(), before_tx);

    // 只有真正進入發布等待才放行 reader。若退回只等計數，hook 不會被呼叫，下方成功斷言必紅。
    rx.set_reader_snapshot_wait_hook_for_test(Some(Arc::new(move || {
        release_tx.send(()).unwrap();
    })));
    wait_visible_unlock_prompt(&rig, &rx, &base, prompt);
    let response = rig.call(method, r#"{"selector":"COM0"}"#);
    let success = if method == "session.attach" { "ok" } else { "recovered" };
    assert_eq!(response.get(success), Some(&PyValue::Bool(true)), "{response:?}；{}", bc19_diag(&rig));
    assert_eq!(rig.session("COM0").unwrap()["state"], PyValue::from("READY"));
    assert_rpc_command_completes(&rig, command);
    drop(pause);
}

#[test]
fn bc19_attach_waits_for_prompt_publication() {
    bc19_rpc_waits_for_prompt_publication("session.attach", "echo bc19-attach-publication");
}

#[test]
fn bc19_recover_waits_for_prompt_publication() {
    bc19_rpc_waits_for_prompt_publication("session.recover", "echo bc19-recover-publication");
}

/// issue 383 的失敗診斷：bc19 attach／recover 未成功時附上 RX 視窗、idle、假時鐘、session 列與裝置收到的 TX。
/// 固定 reader 的計數／發布順序已重現舊等待的失敗；保留視窗證據以診斷其他失敗。
fn bc19_diag(rig: &ServiceRig) -> String {
    let rx = com0_rx(rig);
    let now = sw_pal::traits::Clock::mono_ns(&*rig.clock);
    format!(
        "診斷：rx_window={:?}；idle_s={}；total_bytes={}；clock_ns={now}；session={:?}；tx={:?}",
        rx.text_from(0),
        rx.idle_s(now),
        rx.total_bytes(),
        rig.session("COM0")
            .map(|session| sw_proto::pyjson::dumps_dict(&session, &sw_proto::pyjson::RPC_WIRE)),
        String::from_utf8_lossy(&rig.device(REAL_A).tx_since(0)),
    )
}

fn assert_rpc_command_completes(rig: &ServiceRig, command: &str) {
    let device = rig.device(REAL_A);
    device.on_tx_reply(
        format!("{command}\n").as_bytes(),
        b"\r\nbc19-rpc-command\r\nroot@t:/# ",
    );
    let tx_mark = device.tx_len();
    let submit = rig.call(
        "command.submit",
        &format!(r#"{{"selector":"COM0","cmd":"{command}","mode":"foreground","timeout_s":5}}"#),
    );
    assert_eq!(submit.get("ok"), Some(&PyValue::Bool(true)));
    let command_id = submit
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("command.submit 回傳 cmd_id")
        .to_string();
    let mut record = PyDict::default();
    wait_until("command.get 回報命令完成", || {
        let response = rig.call("command.get", &format!(r#"{{"cmd_id":"{command_id}"}}"#));
        if let Some(PyValue::Dict(command)) = response.get("command") {
            record = command.clone();
            !matches!(record.get("done_at"), None | Some(PyValue::Null))
        } else {
            false
        }
    });
    assert_eq!(record.get("status"), Some(&PyValue::from("done")));
    let sent = device.tx_since(tx_mark);
    assert!(
        sent.windows(command.len() + 1)
            .any(|window| window == format!("{command}\n").as_bytes()),
        "RPC command must reach FakeDevice: {:?}",
        String::from_utf8_lossy(&sent)
    );
}

fn credentials_metas(rig: &ServiceRig) -> usize {
    let r = rig.call("log.tail_raw", r#"{"selector":"COM0","limit":500}"#);
    match &r["records"] {
        PyValue::List(rows) => rows
            .iter()
            .filter(|row| {
                let PyValue::Dict(d) = row else { return false };
                d.get("dir").and_then(PyValue::as_str) == Some("META")
                    && sw_proto::pyjson::dumps_dict(d, &sw_proto::pyjson::RPC_WIRE)
                        .contains("credentials_unresolved")
            })
            .count(),
        other => panic!("records：{other:?}"),
    }
}

#[test]
fn attach_credentials_unresolved_last_error_field() {
    // SC-34（OD-14 #1）：ATTACHED＋CREDENTIALS_UNRESOLVED，`session.attach` 再探仍未解析 → `_attach_state_result`：
    // `{"ok":false,"error_code":"SESSION_NOT_READY","last_error":"CREDENTIALS_UNRESOLVED","last_error_detail":null,
    // "session":…}`（error_code 不得為 CREDENTIALS_UNRESOLVED）。
    let rig = cred_attached();
    let r = rig.call("session.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(
        keys(&r),
        ["ok", "error_code", "last_error", "last_error_detail", "session", "version"]
    );
    assert_eq!(r["ok"], PyValue::Bool(false));
    assert_eq!(r["error_code"], PyValue::from("SESSION_NOT_READY"));
    assert_eq!(r["last_error"], PyValue::from("CREDENTIALS_UNRESOLVED"));
    assert_eq!(r["last_error_detail"], PyValue::Null);
    match &r["session"] {
        PyValue::Dict(s) => {
            assert_eq!(s["state"], PyValue::from("ATTACHED"));
            assert_eq!(s["last_error"], PyValue::from("CREDENTIALS_UNRESOLVED"));
        }
        other => panic!("session：{other:?}"),
    }
}

#[test]
fn attach_resets_credentials_warned() {
    // #140：手動 attach 為重新介入（`credentials_warned = False`）——仍未解析時再告警一次（WAL META +1）。
    let rig = cred_attached();
    let before = credentials_metas(&rig);
    assert_eq!(before, 1, "首次 attach 告警一次");
    rig.call("session.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(credentials_metas(&rig), before + 1);
}

#[test]
fn bc19_attach_without_unlock_executes_command() {
    let rig = unlock_attached();
    inject_visible_unlock_prompt(&rig);
    let response = rig.call("session.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(
        response.get("ok"),
        Some(&PyValue::Bool(true)),
        "{response:?}；{}",
        bc19_diag(&rig)
    );
    assert_eq!(
        rig.session("COM0").unwrap()["state"],
        PyValue::from("READY"),
        "{}",
        bc19_diag(&rig)
    );
    assert_rpc_command_completes(&rig, "echo bc19-attach");
}

#[test]
fn bc19_recover_without_unlock_executes_command() {
    let rig = unlock_attached();
    inject_visible_unlock_prompt(&rig);
    let response = rig.call("session.recover", r#"{"selector":"COM0"}"#);
    assert_eq!(
        response.get("action"),
        Some(&PyValue::from("REPROBE")),
        "{response:?}；{}",
        bc19_diag(&rig)
    );
    assert_eq!(
        response.get("recovered"),
        Some(&PyValue::Bool(true)),
        "{response:?}；{}",
        bc19_diag(&rig)
    );
    assert_eq!(
        rig.session("COM0").unwrap()["state"],
        PyValue::from("READY"),
        "{}",
        bc19_diag(&rig)
    );
    assert_rpc_command_completes(&rig, "echo bc19-recover");
}

#[test]
fn bc19_locked_without_unlock_stays_terminal_zero_tx() {
    let rig = unlock_attached();
    let device = rig.device(REAL_A);
    let tx_before = device.tx_len();
    let attach = rig.call("session.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attach.get("error_code"), Some(&PyValue::from("SESSION_NOT_READY")));
    assert_eq!(attach.get("last_error"), Some(&PyValue::from("CREDENTIALS_UNRESOLVED")));
    let recover = rig.call("session.recover", r#"{"selector":"COM0"}"#);
    assert_eq!(recover.get("action"), Some(&PyValue::from("REPROBE")));
    assert_eq!(recover.get("recovered"), Some(&PyValue::Bool(false)));
    rig.clock.advance(Duration::from_secs(30));
    rig.mgr.on_tick();
    assert_eq!(rig.session("COM0").unwrap()["state"], PyValue::from("ATTACHED"));
    assert_eq!(rig.session("COM0").unwrap()["last_error"], PyValue::from("CREDENTIALS_UNRESOLVED"));
    assert_eq!(device.tx_len(), tx_before, "locked終態維持零 TX，也不自動重探");
}
