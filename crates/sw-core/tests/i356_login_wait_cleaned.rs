//! issue 356（BC-26）：登入流程的等待先比「同一起點之後的視窗文字經 `clean_text` 清理後」的結果，再比原文。
//! 情況表第 1～8、10～12 列；第 9 列由既有登入與 file transfer 測試覆蓋。
#![cfg(feature = "test-fakes")]

mod common;
#[path = "common/login_rig.rs"]
mod login_rig;

use common::p7::session_profile_for;
use login_rig::LoginRig;
use sw_core::login_fsm::*;
use sw_core::session_auth::SessionAuth;
use sw_pal::fakes::FakeEnv;
use sw_proto::config_types::SessionProfile;

const PROMPT: &str = r"(?m)^root@t:~# $";

fn profile(prompt: &str, login: &str, password: &str) -> SessionProfile {
    let mut sp = session_profile_for("prpl-template");
    sp.template.prompt_regex = prompt.into();
    sp.template.login_regex = login.into();
    sp.template.password_regex = password.into();
    sp.template.timeout_s = 2.0;
    sp
}

fn auth() -> SessionAuth {
    SessionAuth {
        username: Some("root".into()),
        password: Some("pw".into()),
        console_unlock: None,
    }
}

fn run(rig: &LoginRig, sp: &SessionProfile) -> LoginOutcome {
    ensure_ready(&rig.io(), sp, &auth(), &FakeEnv::default())
}

fn p(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

/// 完整成功登入的 TX 序列。
fn full_login_tx() -> Vec<Vec<u8>> {
    vec![p("\n"), p("root\n"), p("pw\n"), p("echo __READY__deadbeef\n")]
}

fn login_rig(first_rx: &str, user_rx: &str) -> LoginRig {
    LoginRig::new()
        .on_eq("", first_rx)
        .on_eq("root", user_rx)
        .on_secret("\r\nroot@t:~# ")
        .on_prefix("echo __READY__", "__READY__{nonce}\r\nroot@t:~# ")
        .build()
}

#[test]
fn i356_login_regex_crlf_matches() {
    let sp = profile(PROMPT, r"(?m)^test-host login:[ \t]*$", r"(?m)^Password:[ \t]*$");
    let rig = login_rig("test-host login: \r\n", "Password: ");
    assert_eq!(run(&rig, &sp), LoginOutcome::Ready);
    assert_eq!(rig.sent_payloads(), full_login_tx());
}

#[test]
fn i356_login_regex_crcrlf_matches() {
    let sp = profile(PROMPT, r"(?m)^test-host login:[ \t]*$", r"(?m)^Password:[ \t]*$");
    let rig = login_rig("test-host login: \r\r\n", "Password: ");
    assert_eq!(run(&rig, &sp), LoginOutcome::Ready);
    assert_eq!(rig.sent_payloads(), full_login_tx());
}

#[test]
fn i356_password_regex_crlf_matches() {
    let sp = profile(PROMPT, r"(?m)^test-host login:[ \t]*$", r"(?m)^Password:[ \t]*$");
    let rig = login_rig("test-host login: ", "\r\nPassword: \r\n");
    assert_eq!(run(&rig, &sp), LoginOutcome::Ready);
    assert_eq!(rig.sent_payloads(), full_login_tx());
}

#[test]
fn i356_prompt_followed_by_log_line_ready() {
    let sp = profile(PROMPT, r"(?m)^login:[ \t]*$", r"(?m)^Password:[ \t]*$");
    let rig = LoginRig::new()
        .on_eq("", "\r\nroot@t:~# \r\n[    5.0] some log line\r\n")
        .on_prefix(
            "echo __READY__",
            "__READY__{nonce}\r\nroot@t:~# \r\n[    6.0] more log\r\n",
        )
        .build();
    assert_eq!(probe_ready(&rig.io(), &sp), LoginOutcome::Ready);
    assert_eq!(rig.sent_payloads(), [p("\n"), p("echo __READY__deadbeef\n")]);
}

#[test]
fn i356_ansi_wrapped_prompt_matches() {
    let sp = profile(PROMPT, r"(?m)^login:[ \t]*$", r"(?m)^Password:[ \t]*$");
    let rig = LoginRig::new()
        .on_eq("", "\r\n\x1b[1;32mroot@t:~# \x1b[0m")
        .on_prefix("echo __READY__", "__READY__{nonce}\r\n\x1b[1;32mroot@t:~# \x1b[0m")
        .build();
    assert_eq!(probe_ready(&rig.io(), &sp), LoginOutcome::Ready);
    assert_eq!(rig.sent_payloads(), [p("\n"), p("echo __READY__deadbeef\n")]);
}

#[test]
fn i356_raw_only_pattern_still_matches() {
    // 明寫 `\r` 的 regex 只在原文比得到（清理後 CR 已消失）。
    let sp = profile(PROMPT, "(?m)^login: \r$", r"(?m)^Password:[ \t]*$");
    let rig = login_rig("login: \r\n", "Password: ");
    assert_eq!(run(&rig, &sp), LoginOutcome::Ready);
    assert_eq!(rig.sent_payloads(), full_login_tx());
}

#[test]
fn i356_match_does_not_cross_start_offset() {
    // 送出密碼之前視窗已有完整 prompt 行；起點（送出 secret 之後）之後沒有新 prompt → 照常逾時。
    let sp = profile(PROMPT, r"(?m)^login:[ \t]*$", r"(?m)^Password:[ \t]*$");
    let rig = LoginRig::new()
        .on_eq("", "\r\nlogin: ")
        .on_eq("root", "\r\nroot@t:~# \r\nPassword: ")
        .build();
    assert_eq!(
        run(&rig, &sp),
        LoginOutcome::Failed("PRPL_PROMPT_TIMEOUT".into())
    );
    assert_eq!(rig.sent_payloads(), [p("\n"), p("root\n"), p("pw\n")]);
}

#[test]
fn i356_no_newline_prompt_unchanged() {
    let sp = profile(PROMPT, "login: $", "Password: $");
    let rig = login_rig("login: ", "Password: ");
    assert_eq!(run(&rig, &sp), LoginOutcome::Ready);
    assert_eq!(rig.sent_payloads(), full_login_tx());
}

#[test]
fn i356_earlier_prompt_line_satisfies_ready_prompt() {
    let sp = profile(PROMPT, r"(?m)^login:[ \t]*$", r"(?m)^Password:[ \t]*$");
    let rig = LoginRig::new()
        .on_eq("", "\r\nroot@t:~# \r\nroot@t:~# ")
        .on_prefix("echo __READY__", "__READY__{nonce}\r\n")
        .build();
    assert_eq!(probe_ready(&rig.io(), &sp), LoginOutcome::Ready);
    assert_eq!(rig.sent_payloads(), [p("\n"), p("echo __READY__deadbeef\n")]);
}

#[test]
fn i356_bcm_earlier_cli_prompt_satisfies_post_login() {
    let sp = session_profile_for("brcm-template");
    let rig = LoginRig::new()
        .on_eq("", "\r\nCM> \r\n[    1.0] log line\r\n")
        .on_prefix("echo __READY__", "__READY__{nonce}\r\n")
        .build();
    assert_eq!(probe_ready(&rig.io(), &sp), LoginOutcome::Ready);
    assert_eq!(
        rig.sent_payloads(),
        [p("\n"), p("sh\n"), p("echo __READY__deadbeef\n")]
    );
}

#[test]
fn i356_login_prompt_followed_by_log_matches() {
    let sp = profile(PROMPT, r"(?m)^test-host login:[ \t]*$", r"(?m)^Password:[ \t]*$");
    let rig = login_rig(
        "\r\ntest-host login: \r\n[  5.0] crng init done\r\n",
        "Password: ",
    );
    assert_eq!(run(&rig, &sp), LoginOutcome::Ready);
    assert_eq!(rig.sent_payloads(), full_login_tx());
}
