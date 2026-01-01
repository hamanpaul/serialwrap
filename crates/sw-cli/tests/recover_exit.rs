//! issue 362（OD-117／BC-25）：`session recover` 結束碼情況表。

mod support;

use support::TestEnv;

const RECOVER: [&str; 4] = ["session", "recover", "--selector", "COM0"];

fn recover(resp: &str) -> (i32, String, String) {
    let t = TestEnv::posix();
    let sock = t.default_socket();
    t.rpc()
        .respond(&t.isolated_endpoint(&sock), "session.recover", resp);
    t.run(&RECOVER)
}

fn rc(resp: &str) -> i32 {
    recover(resp).0
}

#[test]
fn bc25_ok_false_exits_2() {
    for code in [
        "FLASHING_BUSY",
        "SESSION_NOT_READY",
        "SESSION_RECOVERING",
        "STATE_CHANGED",
        "FORCE_RECOVER_TIMEOUT",
        "PROMPT_TIMEOUT",
    ] {
        let resp = format!(r#"{{"ok":false,"error_code":"{code}","recovered":true}}"#);
        assert_eq!(rc(&resp), 2, "{code}");
    }
    // ok:false 優先於 passthrough 例外
    assert_eq!(
        rc(r#"{"ok":false,"error_code":"X","session":{"platform":"passthrough"}}"#),
        2
    );
    // ok 不是布林 true（字串、數字、清單）一律 2，即使帶 passthrough
    for ok in [r#""false""#, "1", "[false]", r#""true""#] {
        assert_eq!(rc(&format!(r#"{{"ok":{ok}}}"#)), 2, "{ok}");
        assert_eq!(
            rc(&format!(r#"{{"ok":{ok},"session":{{"platform":"passthrough"}}}}"#)),
            2,
            "{ok}"
        );
    }
}

#[test]
fn bc25_passthrough_ok_true_exits_0() {
    let p = r#""session":{"platform":"passthrough"}"#;
    assert_eq!(rc(&format!(r#"{{"ok":true,"action":"REPROBE","recovered":false,{p}}}"#)), 0);
    assert_eq!(rc(&format!(r#"{{"ok":true,"action":"REATTACH",{p}}}"#)), 0);
    assert_eq!(rc(&format!(r#"{{"ok":true,"released":true,{p}}}"#)), 0);
}

#[test]
fn bc25_reprobe_not_recovered_exits_2() {
    assert_eq!(
        rc(r#"{"ok":true,"action":"REPROBE","recovered":false,"session":{"platform":"shell"}}"#),
        2
    );
    assert_eq!(
        rc(r#"{"ok":true,"action":"REPROBE","recovered":false,"session":{"platform":"shell","command_capable":false}}"#),
        2
    );
}

#[test]
fn bc25_reattach_exits_2() {
    assert_eq!(
        rc(r#"{"ok":true,"action":"REATTACH","session":{"platform":"bcm"}}"#),
        2
    );
}

#[test]
fn bc25_released_exits_2() {
    assert_eq!(
        rc(r#"{"ok":true,"released":true,"session":{"platform":"shell"}}"#),
        2
    );
}

#[test]
fn bc25_recovered_or_rescued_exits_0() {
    for resp in [
        r#"{"ok":true,"action":"REPROBE","recovered":true,"session":{"platform":"shell"}}"#,
        r#"{"ok":true,"action":"FORCE_CLEAR_REATTACH","recovered":true,"session":{"platform":"shell"}}"#,
        r#"{"ok":true,"error_code":"PROMPT_TIMEOUT_RECOVERED","stdout":"x","partial":true,"recovery_action":"CTRL_C"}"#,
        r#"{"ok":true,"error_code":"PROMPT_TIMEOUT_FORCE_RECOVERED","partial":true,"recovery_action":"FORCE_CLEAR_REATTACH","session":{"platform":"shell"}}"#,
    ] {
        assert_eq!(rc(resp), 0, "{resp}");
    }
}

#[test]
fn bc25_missing_fields_follow_defaults() {
    // 沒有 session／session 非物件／沒有 platform：都不算 passthrough 例外
    assert_eq!(rc(r#"{"ok":true,"recovered":false}"#), 2);
    assert_eq!(rc(r#"{"ok":true,"recovered":false,"session":"passthrough"}"#), 2);
    assert_eq!(rc(r#"{"ok":true,"recovered":false,"session":{}}"#), 2);
    assert_eq!(rc(r#"{"ok":true,"action":"REATTACH","session":null}"#), 2);
    assert_eq!(rc(r#"{"ok":true,"released":true}"#), 2);
    // recovered／released 只認布林
    assert_eq!(rc(r#"{"ok":true,"recovered":0}"#), 0);
    assert_eq!(rc(r#"{"ok":true,"recovered":"false"}"#), 0);
    assert_eq!(rc(r#"{"ok":true,"recovered":null}"#), 0);
    assert_eq!(rc(r#"{"ok":true,"released":1}"#), 0);
    assert_eq!(rc(r#"{"ok":true,"released":"true"}"#), 0);
    assert_eq!(rc(r#"{"ok":true}"#), 0);
    // action 需精確等於 REATTACH
    assert_eq!(rc(r#"{"ok":true,"action":"reattach"}"#), 0);
    assert_eq!(rc(r#"{"ok":true,"action":["REATTACH"]}"#), 0);
    // platform 非字串
    assert_eq!(rc(r#"{"ok":true,"recovered":false,"session":{"platform":1}}"#), 2);
}

#[test]
fn bc25_stdout_stderr_unchanged() {
    let resp = r#"{"ok":true,"action":"REATTACH","session":{"platform":"shell"}}"#;
    let (code, out, err) = recover(resp);
    assert_eq!(code, 2);
    assert_eq!(
        out,
        "{\"action\":\"REATTACH\",\"ok\":true,\"session\":{\"platform\":\"shell\"}}\n"
    );
    assert_eq!(err, "");
    let (code, out, err) = recover(r#"{"ok":true,"recovered":false}"#);
    assert_eq!(code, 2);
    assert_eq!(out, "{\"ok\":true,\"recovered\":false}\n");
    assert_eq!(err, "");
}

#[test]
fn bc25_other_commands_unaffected() {
    let body = r#"{"ok":true,"action":"REATTACH","recovered":false,"released":true,"session":{"platform":"shell"}}"#;
    for (argv, method) in [
        (vec!["session", "attach", "--selector", "COM0"], "session.attach"),
        (vec!["session", "self-test", "--selector", "COM0"], "session.self_test"),
        (vec!["session", "activity", "--selector", "COM0"], "session.activity"),
    ] {
        let t = TestEnv::posix();
        let sock = t.default_socket();
        t.rpc().respond(&t.isolated_endpoint(&sock), method, body);
        assert_eq!(t.run(&argv).0, 0, "{method}");
    }
}
