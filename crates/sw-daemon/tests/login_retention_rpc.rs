//! BC-20：由 Service RPC 驗證明列／動態 session 的失敗保留與人工處理路徑。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::Arc;

use support::*;
use sw_pal::fakes::env::FakeEnv;
use sw_proto::pyjson::PyValue;

const PROFILE: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    login_regex: 'login: ?$'\n    password_regex: 'Password: ?$'\n    user_env: SW_USER\n    pass_env: SW_PASS\n    ready_probe: 'echo __BC20_READY__${nonce}'\n    timeout_s: 0.15\n";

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

#[test]
fn bc20_explicit_login_timeout_console_rx_and_manual_recovery() {
    verify_rpc_path(true);
}

#[test]
fn bc20_dynamic_login_timeout_console_rx_and_manual_recovery() {
    verify_rpc_path(false);
}
