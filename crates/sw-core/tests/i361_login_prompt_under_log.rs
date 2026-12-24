//! issue 361：持續印 log 的 console 上，登入步驟的 prompt 被緊接的 log 蓋掉。
//!
//! 情況表 A～D 組（OD-121：D1 a、D3 a、D5 a、D8 a）。全部用 `LoginRig` 的虛擬時鐘，不等實際時間。
//! - 「同次」：prompt 與 log 在同一次 RX 發布（一次 append）。
//! - 「分次同檢」：同一虛擬時刻的兩次 append，等待者在兩次之後才檢查（同一時刻的兩筆 `rx_after`）。
//! - 路徑 P：初次 probe 就命中 prompt；路徑 W：經 login、password。
#![cfg(feature = "test-fakes")]

mod common;
#[path = "common/login_rig.rs"]
mod login_rig;

use common::p7::session_profile_for;
use login_rig::{LoginRig, LoginRigBuilder};
use sw_core::login_fsm::*;
use sw_core::login_wait::LoginMatchRule;
use sw_core::session_auth::SessionAuth;
use sw_pal::fakes::FakeEnv;
use sw_proto::config_types::SessionProfile;

const LOG: &str = "[    5.0] eth0: link up";

fn prof(name: &str) -> SessionProfile {
    let mut sp = session_profile_for(name);
    sp.template.timeout_s = 2.0;
    sp
}

fn brcm() -> SessionProfile {
    prof("brcm-template")
}

fn op3() -> SessionProfile {
    prof("op3-template")
}

/// 自訂 profile：以多行模式錨定行首與行尾的 prompt。
fn custom() -> SessionProfile {
    let mut sp = prof("prpl-template");
    sp.template.prompt_regex = r"(?m)^root@t:~# $".into();
    sp.template.login_regex = r"(?mi)^login:\s*$".into();
    sp.template.password_regex = r"(?mi)^password:\s*$".into();
    sp
}

fn auth(password: &str) -> SessionAuth {
    SessionAuth {
        username: Some("root".into()),
        password: Some(password.into()),
        console_unlock: None,
    }
}

/// 路徑 W：完整登入。
fn login(rig: &LoginRig, sp: &SessionProfile) -> LoginOutcome {
    ensure_ready(&rig.io(), sp, &auth("pw"), &FakeEnv::default())
}

/// 路徑 P：只做 probe 與 READY 驗證。
fn probe(rig: &LoginRig, sp: &SessionProfile) -> LoginOutcome {
    probe_ready(&rig.io(), sp)
}

fn tx(rig: &LoginRig) -> Vec<String> {
    rig.sent_payloads()
        .into_iter()
        .map(|p| String::from_utf8(p).expect("測試 TX 為 UTF-8"))
        .collect()
}

const READY_TX: &str = "echo __READY__deadbeef\n";
const T_P: &[&str] = &["\n", READY_TX];
const T_PB: &[&str] = &["\n", "sh\n", READY_TX];
const T_W: &[&str] = &["\n", "root\n", "pw\n", READY_TX];
const T_WB: &[&str] = &["\n", "root\n", "pw\n", "sh\n", READY_TX];

fn failed(code: &str) -> LoginOutcome {
    LoginOutcome::Failed(code.into())
}

fn not_ready(code: &str) -> LoginOutcome {
    LoginOutcome::NotReady(code.into())
}

/// 乾淨的 READY 回應：回顯、輸出行、prompt。
fn ready_rx(prompt: &str) -> String {
    format!("echo __READY__{{nonce}}\r\n__READY__{{nonce}}\r\n{prompt}")
}

/// 路徑 W 的前半：login 與 password 立即出現。
fn to_password() -> LoginRigBuilder {
    LoginRig::new()
        .on_eq("", "\r\nlogin: ")
        .on_eq("root", "root\r\nPassword: ")
}

/// 命中來源中不得出現 361 的新規則。
fn assert_no_361_rule(rig: &LoginRig) {
    for m in rig.rx.take_login_matches() {
        assert!(
            !matches!(
                m.rule,
                Some(LoginMatchRule::Boundary | LoginMatchRule::AfterNonce)
            ),
            "issue 361 的規則不得成為命中來源：{m:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// A：BC-26 已解決的守門列
// ---------------------------------------------------------------------------

#[test]
fn i361_bcm_post_login_newline_log_ready() {
    let rig = to_password()
        .on_secret("\r\nCM> ")
        .on_eq("sh", &format!("sh\r\n# \r\n{LOG}\r\n"))
        .on_prefix("echo __READY__", &ready_rx("# "))
        .build();
    assert_eq!(login(&rig, &brcm()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_WB);
}

#[test]
fn i361_custom_ready_newline_log_ready() {
    let rig = to_password()
        .on_secret("\r\nroot@t:~# ")
        .on_prefix("echo __READY__", &ready_rx(&format!("root@t:~# \r\n{LOG}\r\n")))
        .build();
    assert_eq!(login(&rig, &custom()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_W);
}

#[test]
fn i361_blackbox_delay_noise_bytes_ready() {
    // 黑箱 `test_login_with_delay_and_noise` 的位元組：每個回應延遲 0.8 s，並與一行雜訊同次發布；背景每 50 ms 一行。
    const NOISE: &str = "\r\n[  12.345678] kernel: usb 1-1: noise\r\n";
    let mut sp = brcm();
    sp.template.timeout_s = 60.0;
    sp.template.bootloader_prompts = vec!["^CFE> $".into()];
    let mut b = LoginRig::new();
    let mut t = 0.05;
    while t < 75.0 {
        b = b.rx_after(t, NOISE);
        t += 0.05;
    }
    let rig = b
        .on_eq_after("", &format!("\r\nLogin: {NOISE}"), 0.8)
        .on_eq_after("root", &format!("\r\nPassword: {NOISE}"), 0.8)
        .on_eq_after("sh", &format!("\r\n# {NOISE}"), 0.8)
        .on_secret_after(&format!("\r\nCM> {NOISE}"), 0.8)
        .on_prefix_after("echo __READY__", &ready_rx(&format!("# {NOISE}")), 0.8)
        .build();
    let got = ensure_ready(&rig.io(), &sp, &auth("pw-noise"), &FakeEnv::default());
    assert_eq!(got, LoginOutcome::Ready);
    assert!(
        (rig.virtual_elapsed_s() - 63.2).abs() < 0.01,
        "虛擬耗時 {}",
        rig.virtual_elapsed_s()
    );
    assert_eq!(tx(&rig), ["\n", "root\n", "pw-noise\n", "sh\n", READY_TX]);
}

#[test]
fn i361_prpl_same_line_log_ready() {
    let rig = LoginRig::new()
        .on_eq("", &format!("\r\nroot@prplOS:~# {LOG}\r\n"))
        .on_prefix(
            "echo __READY__",
            &ready_rx(&format!("root@prplOS:~# {LOG}\r\n")),
        )
        .build();
    assert_eq!(probe(&rig, &prof("prpl-template")), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_P);
}

#[test]
fn i361_op3_fast_waiter_control_ready() {
    // 對照：prompt 與 log 分兩個時刻到達，等待者在中間醒來。
    let rig = LoginRig::new()
        .rx_after(0.5, "\r\nroot@opi:~# ")
        .rx_after(0.6, &format!("\r\n{LOG}\r\n"))
        .on_prefix("echo __READY__", &ready_rx("root@opi:~# "))
        .build();
    assert_eq!(probe(&rig, &op3()), LoginOutcome::Ready);
    assert_eq!(rig.virtual_elapsed_s(), 0.5);
    assert_eq!(tx(&rig), T_P);
}

// ---------------------------------------------------------------------------
// B：R361-1（發布邊界評估）
// ---------------------------------------------------------------------------

#[test]
fn i361_op3_probe_prompt_newline_log_split_ready() {
    let rig = LoginRig::new()
        .rx_after(0.5, "\r\nroot@opi:~# ")
        .rx_after(0.5, &format!("\r\n{LOG}\r\n"))
        .on_prefix("echo __READY__", &ready_rx("root@opi:~# "))
        .build();
    assert_eq!(probe(&rig, &op3()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_P);
}

#[test]
fn i361_bcm_after_password_same_line_log_split_ready() {
    let rig = to_password()
        .rx_after(2.5, "\r\nCM> ")
        .rx_after(2.5, &format!("{LOG}\r\n"))
        .on_eq("sh", "sh\r\n# ")
        .on_prefix("echo __READY__", &ready_rx("# "))
        .build();
    assert_eq!(login(&rig, &brcm()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_WB);
}

#[test]
fn i361_bcm_post_login_same_line_log_split_ready() {
    let rig = to_password()
        .on_secret("\r\nCM> ")
        .rx_after(2.5, "sh\r\n# ")
        .rx_after(2.5, &format!("{LOG}\r\n"))
        .on_prefix("echo __READY__", &ready_rx("# "))
        .build();
    assert_eq!(login(&rig, &brcm()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_WB);
}

#[test]
fn i361_custom_ready_prompt_same_line_log_split_ready() {
    let rig = to_password()
        .on_secret("\r\nroot@t:~# ")
        .on_prefix("echo __READY__", &ready_rx(""))
        .rx_after(2.5, "root@t:~# ")
        .rx_after(2.5, &format!("{LOG}\r\n"))
        .build();
    assert_eq!(login(&rig, &custom()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_W);
}

#[test]
fn i361_op3_after_password_newline_log_split_ready() {
    let rig = to_password()
        .rx_after(2.5, "\r\nroot@opi:~# ")
        .rx_after(2.5, &format!("\r\n{LOG}\r\n"))
        .on_prefix("echo __READY__", &ready_rx("root@opi:~# "))
        .build();
    assert_eq!(login(&rig, &op3()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_W);
}

#[test]
fn i361_custom_login_prompt_same_line_log_split_matches() {
    // 正常時序：login 提示在初次 probe 的等待期間（送 `\n` 後 20 ms）就出現，同一行接著 log。probe 等滿 2 s 才輪到
    // login 步，它的邊界要沿用 probe 的本步邊界，否則提示早已在邊界之前。
    let mut sp = custom();
    sp.template.login_regex = r"(?m)^test-host login:[ \t]*$".into();
    let rig = LoginRig::new()
        .rx_after(0.02, "\r\ntest-host login: ")
        .rx_after(0.02, &format!("{LOG}\r\n"))
        .rx_after(1.0, &format!("{LOG}\r\n"))
        .on_eq("root", "root\r\nPassword: ")
        .on_secret("\r\nroot@t:~# ")
        .on_prefix("echo __READY__", &ready_rx("root@t:~# "))
        .build();
    assert_eq!(login(&rig, &sp), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_W);
    assert_eq!(rig.virtual_elapsed_s(), 2.0, "probe 逾時後立即送出帳號");
}

#[test]
fn i361_op3_login_prompt_during_probe_newline_log_matches() {
    // 提示在 probe 期間出現，log 先換行。
    let rig = LoginRig::new()
        .rx_after(0.02, "\r\n(none) login: ")
        .rx_after(0.02, &format!("\r\n{LOG}\r\n"))
        .on_eq("root", "root\r\nPassword: ")
        .on_secret("\r\nroot@opi:~# ")
        .on_prefix("echo __READY__", &ready_rx("root@opi:~# "))
        .build();
    assert_eq!(login(&rig, &op3()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_W);
}

/// 空行 probe 的回應在 TX 返回之前分批到達，板子其實已在 shell；prompt 後同行接 log，probe 比不到。
fn logged_in_banner(first: &str) -> LoginRig {
    LoginRig::new()
        .on_eq_chunks(
            "",
            &[first, "Mon Dec 21 12:00:00\r\nroot@opi:~# LOG\r\n"],
        )
        .build()
}

#[test]
fn i361_login_record_line_is_not_login_prompt() {
    // `Last login: ` 剛好切在發布邊界：是已登入的紀錄，不得把帳號送進 shell。
    for first in [
        "\r\nLast login: ",
        "\r\nLast failed login: ",
        "\r\nLast unsuccessful login: ",
        "\r\n3 failed login: ",
        "\r\nLAST LOGIN: ",
    ] {
        for (name, sp) in [("op3", op3()), ("brcm", brcm())] {
            let rig = logged_in_banner(first);
            assert_eq!(login(&rig, &sp), failed("LOGIN_PROMPT_TIMEOUT"), "{name} {first:?}");
            assert_eq!(tx(&rig), ["\n"], "{name} {first:?}：零帳號 TX");
        }
    }
}

#[test]
fn i361_getty_hostname_login_prompt_still_matches() {
    // 真正的 getty 提示；主機名稱含 last、failed 但不是獨立單字時照樣成功。
    for host in ["(none)", "opi", "last01", "last-node", "failed_over", "blast"] {
        let rig = LoginRig::new()
            .on_eq_chunks("", &[&format!("\r\n{host} login: "), &format!("{LOG}\r\n")])
            .on_eq("root", "root\r\nPassword: ")
            .on_secret("\r\nroot@opi:~# ")
            .on_prefix("echo __READY__", &ready_rx("root@opi:~# "))
            .build();
        assert_eq!(login(&rig, &op3()), LoginOutcome::Ready, "{host}");
        assert_eq!(tx(&rig), T_W, "{host}");
    }
}

#[test]
fn i361_login_boundary_ignored_when_shell_prompt_follows() {
    // login 樣式之後已出現 shell prompt（自成一次發布）：板子在 shell，不採用較早的 login 邊界。
    let rig = LoginRig::new()
        .rx_after(2.5, "\r\nwelcome, console login: ")
        .rx_after(2.5, "ok\r\nroot@opi:~# ")
        .rx_after(2.5, "LOG\r\n")
        .build();
    assert_eq!(login(&rig, &op3()), failed("LOGIN_PROMPT_TIMEOUT"));
    assert_eq!(tx(&rig), ["\n"]);
}

#[test]
fn i361_password_boundary_ignored_when_shell_prompt_follows() {
    // 帳號 TX 之後的 `Password: ` 樣式後面已出現 shell prompt：不得把密碼送進 shell。
    let rig = LoginRig::new()
        .on_eq("", "\r\nlogin: ")
        .on_eq_chunks(
            "root",
            &["root\r\nPassword: ", "not required\r\nroot@opi:~# ", "LOG\r\n"],
        )
        .on_prefix("echo __READY__", &ready_rx("root@opi:~# "))
        .build();
    // 等滿 password 之後，user_prompt 步以發布邊界認出 prompt。
    assert_eq!(login(&rig, &op3()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), ["\n", "root\n", READY_TX]);
}

/// 提示（login 或 password）之後的內容與該步是否採用；`split` 為逐批發布的切法，`joined` 為同樣內容一次發布時的結果。
struct AfterHint {
    name: &'static str,
    split: Vec<String>,
    adopt: bool,
    joined: Option<bool>,
}

/// 裁決的情況表 S1～S4、S6、S7（S5 只有 login 步，另測）。提示所在行的延續一律不算 shell prompt；行終止符（LF）之後
/// 才找。
fn after_hint_rows() -> Vec<AfterHint> {
    let row = |name, split: &[&str], adopt, joined| AfterHint {
        name,
        split: split.iter().map(|s| s.to_string()).collect(),
        adopt,
        joined,
    };
    let mut rows = vec![
        row("S1 無", &[], true, None),
        row("S2 同行 log 切在 `# `", &["[ 6.0] eth0: port # ", "3 up\r\n"], true, Some(true)),
        row("S2 同行 log 切在 `$ `", &["[ 6.0] cost $ ", "5\r\n"], true, Some(true)),
        row("S2 同行 log 還沒換行", &["[ 6.0] eth0: port # ", "3"], true, Some(true)),
        row("S2 同行 log 以 `# ` 結尾", &["[ 6.0] ", "port # "], true, Some(true)),
        row(
            "S3 同行 log、換行、再一般 log",
            &["[ 6.0] eth0: port # ", "3 up\r\n", "[ 6.1] eth1: down\r\n"],
            true,
            Some(true),
        ),
        row("S4 換行後 shell prompt", &["x\r\n", "root@opi:~# "], false, Some(false)),
        // 同次發布、同一行時，行尾錨定的 prompt_regex 比不到 prompt（D1 a），不在這一列。
        row("S4 換行後 shell prompt，同行接 log", &["x\r\n", "root@opi:~# ", "LOG\r\n"], false, None),
        // 已知限制：寬鬆 prompt_regex 剛好在 log 行中段切批，寧可這次不登入；沒有切在那裡就照常。
        row(
            "S6 換行後的 log 行切在 `port # `",
            &["x\r\n", "[ 6.0] eth0: port # ", "3 up\r\n"],
            false,
            Some(true),
        ),
        row("S7 以 CR 重畫同一行", &["\r[ 6.0] wait # ", "\rretry $ ", "\r"], true, Some(true)),
    ];
    // S2：任意切批（逐字）。
    rows.push(AfterHint {
        name: "S2 同行 log 逐字發布",
        split: "[ 6.0] port # 3, cost $ 5 # \r\n".chars().map(String::from).collect(),
        adopt: true,
        joined: Some(true),
    });
    rows
}

/// 每一列各跑「逐批發布」與「一次發布」；等待者都在全部到達之後才檢查。
fn for_each_after_hint(mut check: impl FnMut(&str, &[&str], bool)) {
    for row in after_hint_rows() {
        let split: Vec<&str> = row.split.iter().map(String::as_str).collect();
        check(&format!("{}／逐批", row.name), &split, row.adopt);
        if let Some(adopt) = row.joined {
            check(&format!("{}／一次", row.name), &[&row.split.concat()], adopt);
        }
    }
}

fn op3_answers(b: LoginRigBuilder) -> LoginRig {
    b.on_secret("\r\nroot@opi:~# ")
        .on_prefix("echo __READY__", &ready_rx("root@opi:~# "))
        .build()
}

#[test]
fn i361_login_step_adoption_by_content_after_prompt() {
    for_each_after_hint(|name, after, adopt| {
        let mut b = LoginRig::new().rx_after(2.5, "\r\nopi login: ");
        for piece in after {
            b = b.rx_after(2.5, piece);
        }
        let rig = op3_answers(b.on_eq("root", "root\r\nPassword: "));
        let got = login(&rig, &op3());
        if adopt {
            assert_eq!(got, LoginOutcome::Ready, "{name}");
            assert_eq!(tx(&rig), T_W, "{name}");
        } else {
            assert_eq!(got, failed("LOGIN_PROMPT_TIMEOUT"), "{name}");
            assert_eq!(tx(&rig), ["\n"], "{name}：零帳號 TX");
        }
    });
    // S5：已登入紀錄本身就不採用，之後有沒有 shell prompt 都一樣。
    for after in [
        vec!["Mon Dec 21 12:00:00\r\n", "root@opi:~# "],
        vec!["Mon Dec 21 12:00:00\r\n", "root@opi:~# ", "LOG\r\n"],
        vec!["Mon Dec 21 12:00:00\r\nroot@opi:~# LOG\r\n"],
    ] {
        let mut b = LoginRig::new().rx_after(2.5, "\r\nLast login: ");
        for piece in &after {
            b = b.rx_after(2.5, piece);
        }
        let rig = op3_answers(b);
        assert_eq!(login(&rig, &op3()), failed("LOGIN_PROMPT_TIMEOUT"), "S5 {after:?}");
        assert_eq!(tx(&rig), ["\n"], "S5 {after:?}：零帳號 TX");
    }
}

#[test]
fn i361_password_step_adoption_by_content_after_prompt() {
    for_each_after_hint(|name, after, adopt| {
        let mut chunks = vec!["root\r\nPassword: "];
        chunks.extend(after);
        let rig = op3_answers(
            LoginRig::new()
                .on_eq("", "\r\nopi login: ")
                .on_eq_chunks("root", &chunks),
        );
        let got = login(&rig, &op3());
        let sent = tx(&rig);
        if adopt {
            assert_eq!(got, LoginOutcome::Ready, "{name}");
            assert_eq!(sent, T_W, "{name}");
        } else {
            assert!(!sent.contains(&"pw\n".to_string()), "{name}：零密碼 TX，{sent:?}");
        }
    });
}

#[test]
fn i361_password_prompt_right_after_user_echo_and_log_matches() {
    // 帳號回顯、password 提示、同行 log 三次發布都在帳號 TX 返回之前完成。
    let rig = LoginRig::new()
        .on_eq("", "\r\nlogin: ")
        .on_eq_chunks("root", &["root\r\n", "Password: ", &format!("{LOG}\r\n")])
        .on_secret("\r\nroot@t:~# ")
        .on_prefix("echo __READY__", &ready_rx("root@t:~# "))
        .build();
    assert_eq!(login(&rig, &custom()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_W);
}

#[test]
fn i361_password_step_ignores_prompt_before_user_tx() {
    // 帳號 TX 之前就有的 `Password: ` 狀態不得滿足 password 步。
    let rig = LoginRig::new()
        .rx_after(0.02, "\r\nPassword: ")
        .rx_after(0.02, &format!("{LOG}\r\nlogin: "))
        .on_eq("root", "root\r\n")
        .build();
    assert_eq!(login(&rig, &custom()), failed("PRPL_PROMPT_TIMEOUT"));
    assert_eq!(tx(&rig), ["\n", "root\n"]);
}

#[test]
fn i361_custom_login_prompt_after_probe_timeout_split_matches() {
    // 提示在初次 probe 逾時之後才出現（t=2.5 s）。
    let mut sp = custom();
    sp.template.login_regex = r"(?m)^test-host login:[ \t]*$".into();
    let rig = LoginRig::new()
        .rx_after(2.5, "\r\ntest-host login: ")
        .rx_after(2.5, &format!("{LOG}\r\n"))
        .on_eq("root", "root\r\nPassword: ")
        .on_secret("\r\nroot@t:~# ")
        .on_prefix("echo __READY__", &ready_rx("root@t:~# "))
        .build();
    assert_eq!(login(&rig, &sp), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_W);
}

#[test]
fn i361_boundary_ignores_states_before_step_start() {
    // 尾端是 prompt 的狀態出現在送出 secret 之前：密碼後的等待不得命中。
    let rig = LoginRig::new()
        .on_eq("", "\r\nlogin: ")
        .rx_after(2.5, "\r\nroot@t:~# ")
        .rx_after(2.5, "\r\nPassword: ")
        .on_secret("\r\nLogin incorrect\r\nlogin: ")
        .build();
    assert_eq!(login(&rig, &custom()), failed("PRPL_PROMPT_TIMEOUT"));
    assert_eq!(tx(&rig), ["\n", "root\n", "pw\n"]);
}

#[test]
fn i361_boundary_ignores_old_prompt_at_tx_time() {
    // READY TX 當下尾端是舊 prompt；之後只有回顯與輸出行，沒有新 prompt。
    let rig = LoginRig::new()
        .on_eq("", "\r\nroot@opi:~# ")
        .rx_after(0.5, "echo __READY__deadbeef")
        .rx_after(0.5, "\r\n__READY__deadbeef\r\n")
        .build();
    assert_eq!(probe(&rig, &op3()), not_ready("READY_PROMPT_TIMEOUT"));
    assert_eq!(tx(&rig), T_P);
}

#[test]
fn i361_ready_prompt_ignores_boundary_before_nonce() {
    // brcm probe 路徑：post_login 等待先被舊的 `CM> ` 滿足，READY probe 送出後才收到 `sh` 的回應。`# ` 自成一次發布，
    // 但那時 nonce 還沒出現，shell 還沒處理 READY probe；之後沒有新 prompt。
    let rig = LoginRig::new()
        .on_eq("", "\r\nCM> ")
        .rx_after(0.5, "sh\r\n# ")
        .rx_after(0.5, "echo __READY__deadbeef")
        .build();
    assert_eq!(probe(&rig, &brcm()), not_ready("READY_PROMPT_TIMEOUT"));
    assert_eq!(tx(&rig), T_PB);
}

#[test]
fn i361_boundary_midline_log_fragment_brcm() {
    // D8 a 明示接受的風險：發布邊界落在 log 行中段，寬鬆 regex 提早命中；結果由後續步驟決定。
    let rig = LoginRig::new()
        .rx_after(0.5, "\r\n[ 6.0] a->")
        .rx_after(0.5, "b\r\n")
        .on_eq("sh", "sh\r\n# ")
        .on_prefix("echo __READY__", &ready_rx("# "))
        .build();
    assert_eq!(probe(&rig, &brcm()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_PB);
}

#[test]
fn i361_boundary_midline_log_fragment_op3() {
    let rig = LoginRig::new()
        .rx_after(0.5, "\r\n[ 6.0] eth0: port # ")
        .rx_after(0.5, "3 up\r\n")
        .on_prefix("echo __READY__", &ready_rx("root@opi:~# "))
        .build();
    assert_eq!(probe(&rig, &op3()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_P);
}

// B 組補充：R361-5 第 2 項的守門與邊界紀錄上限（情況表沒有列，屬同一規則）。

#[test]
fn i361_boundary_ignores_old_prompt_followed_by_control_bytes() {
    // bash 收到 Enter 後先送 `ESC[?2004l CR`：清理後的視窗尾端仍是 TX 之前的舊 prompt。狀態雖然在本步邊界之後，
    // 內容卻是邊界之前的，不得命中。
    let rig = LoginRig::new()
        .on_eq("", "\r\nroot@opi:~# ")
        .rx_after(0.5, "\x1b[?2004l\r")
        .rx_after(0.5, "echo __READY__deadbeef\r\n__READY__deadbeef\r\n")
        .build();
    assert_eq!(probe(&rig, &op3()), not_ready("READY_PROMPT_TIMEOUT"));
    assert_eq!(tx(&rig), T_P);
}

#[test]
fn i361_boundary_rejects_bootloader_prompt() {
    // U-Boot 的 `=> ` 之後才印文字：邊界狀態命中 brcm 的寬鬆 regex，但屬 bootloader prompt，不得採用。
    let rig = LoginRig::new()
        .rx_after(0.5, "\r\n=> ")
        .rx_after(0.5, &format!("{LOG}\r\n"))
        .build();
    assert_eq!(probe(&rig, &brcm()), not_ready("PROMPT_UNAVAILABLE"));
    assert_eq!(tx(&rig), ["\n"]);
}

#[test]
fn i361_boundary_rejects_text_on_human_line() {
    // human 打的 `# ` 回顯剛好停在發布邊界：human TX 那一行的剩餘文字不是 prompt。
    let rig = LoginRig::new()
        .human_tx_after(0.5)
        .rx_after(0.5, "echo # ")
        .rx_after(0.5, "note\r\n")
        .build();
    assert_eq!(probe(&rig, &op3()), not_ready("PROMPT_UNAVAILABLE"));
    assert_eq!(tx(&rig), ["\n"]);
}

#[test]
fn i361_boundary_accepts_prompt_after_human_line() {
    // human TX 那一行結束之後的新 prompt 照常評估。
    let rig = LoginRig::new()
        .human_tx_after(0.5)
        .rx_after(0.5, "\r\nroot@opi:~# ")
        .rx_after(0.5, &format!("\r\n{LOG}\r\n"))
        .on_prefix("echo __READY__", &ready_rx("root@opi:~# "))
        .build();
    assert_eq!(probe(&rig, &op3()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_P);
}

#[test]
fn i361_boundary_record_keeps_newest_1024() {
    // 上限 1024 筆：prompt 之後同一時刻再發布 1023 次仍評估得到，1024 次就已被淘汰，並記下漏看旗標。
    for (after, want, lost) in [
        (1023, LoginOutcome::Ready, false),
        (1024, not_ready("PROMPT_UNAVAILABLE"), true),
    ] {
        let mut b = LoginRig::new().rx_after(0.5, "\r\nroot@opi:~# ");
        for _ in 0..after {
            b = b.rx_after(0.5, ".");
        }
        let rig = b
            .on_prefix("echo __READY__", &ready_rx("root@opi:~# "))
            .build();
        assert_eq!(probe(&rig, &op3()), want, "prompt 之後 {after} 次發布");
        let matches = rig.rx.take_login_matches();
        assert_eq!(matches[0].step, "probe_prompt");
        assert_eq!(matches[0].publications_lost, lost, "{matches:?}");
    }
}

// ---------------------------------------------------------------------------
// C：R361-2（READY 的 nonce 輸出行錨點）
// ---------------------------------------------------------------------------

#[test]
fn i361_custom_ready_same_line_log_after_nonce_ready() {
    let rig = to_password()
        .on_secret("\r\nroot@t:~# ")
        .on_prefix("echo __READY__", &ready_rx(&format!("root@t:~# {LOG}\r\n")))
        .build();
    assert_eq!(login(&rig, &custom()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_W);
}

#[test]
fn i361_custom_ready_same_line_log_probe_path_ready() {
    let rig = LoginRig::new()
        .on_eq("", "\r\nroot@t:~# ")
        .on_prefix("echo __READY__", &ready_rx(&format!("root@t:~# {LOG}\r\n")))
        .build();
    assert_eq!(probe(&rig, &custom()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_P);
}

#[test]
fn i361_bcm_ready_same_line_log_after_nonce_ready() {
    let rig = to_password()
        .on_secret("\r\nCM> ")
        .on_eq("sh", "sh\r\n# ")
        .on_prefix("echo __READY__", &ready_rx(&format!("# {LOG}\r\n")))
        .build();
    // `sh` 之後的 `# ` 會被 READY 的回顯接在同一行，不能滿足 BC-26 的完整行比對。
    assert_eq!(login(&rig, &brcm()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_WB);
}

#[test]
fn i361_op3_ready_newline_log_same_chunk_ready() {
    let rig = to_password()
        .on_secret("\r\nroot@opi:~# ")
        .on_prefix(
            "echo __READY__",
            &ready_rx(&format!("root@opi:~# \r\n{LOG}\r\n")),
        )
        .build();
    assert_eq!(login(&rig, &op3()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_W);
}

/// `root@opi:/` 加 260 個 `a`：prompt 結尾在第 272 個字元。
fn long_path() -> String {
    format!("root@opi:/{}", "a".repeat(260))
}

#[test]
fn i361_op3_ready_long_prompt_same_line_log_ready() {
    let prompt = format!("{}# ", long_path());
    let rig = LoginRig::new()
        .on_eq("", &format!("\r\n{prompt}"))
        .on_prefix("echo __READY__", &ready_rx(&format!("{prompt}{LOG}\r\n")))
        .build();
    assert_eq!(probe(&rig, &op3()), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_P);
}

#[test]
fn i361_custom_lookaround_prompt_same_line_log_ready() {
    // 自訂 prompt_regex 含環視：單獨比對 prompt 成立，整行（後面有 LOG）則不成立。
    let mut sp = op3();
    sp.template.prompt_regex = r"(?m)^root@opi:~# (?!.)$".into();
    let rig = LoginRig::new()
        .on_eq("", "\r\nroot@opi:~# ")
        .on_prefix("echo __READY__", &ready_rx("root@opi:~# LOG\r\n"))
        .build();
    assert_eq!(probe(&rig, &sp), LoginOutcome::Ready);
    assert_eq!(tx(&rig), T_P);
}

#[test]
fn i361_shipped_profiles_use_bounded_ready_prefix_match() {
    // 出貨範本的 prompt_regex 與 bootloader_prompts 都要走「每行固定次數 regex」的路徑。`others-template`（`.*`）是
    // passthrough，不登入。
    for name in ["prpl-template", "op3-template", "brcm-template", "smart4R-profile", "uboot-template"] {
        let t = session_profile_for(name).template;
        assert!(
            sw_core::login_wait::ready_prefix_is_linear_for_test(&t.prompt_regex, &t.bootloader_prompts),
            "{name}"
        );
    }
    assert!(!sw_core::login_wait::ready_prefix_is_linear_for_test(r"^# (?!.)$", &[]));
}

#[test]
fn i361_op3_ready_long_line_without_prompt_not_ready() {
    // 同樣長度、結尾不是 prompt。
    let rig = LoginRig::new()
        .on_eq("", &format!("\r\n{}# ", long_path()))
        .on_prefix(
            "echo __READY__",
            &ready_rx(&format!("{}: {LOG}\r\n", long_path())),
        )
        .build();
    assert_eq!(probe(&rig, &op3()), not_ready("READY_PROMPT_TIMEOUT"));
    assert_eq!(tx(&rig), T_P);
}

#[test]
fn i361_ready_anchor_requires_exact_nonce_output_line() {
    // nonce 只出現在回顯行：命令沒有真的執行，不得成立。
    let rig = to_password()
        .on_secret("\r\nroot@t:~# ")
        .on_prefix(
            "echo __READY__",
            &format!("echo __READY__{{nonce}}\r\nroot@t:~# {LOG}\r\n"),
        )
        .build();
    assert_eq!(login(&rig, &custom()), failed("READY_PROMPT_TIMEOUT"));
    assert_eq!(tx(&rig), T_W);
}

#[test]
fn i361_ready_anchor_rejects_bootloader_prompt() {
    // READY 步的 nonce 之後是 `=> ` 接 log：錨點不得把 bootloader prompt 當成 shell prompt。issue 326（BC-37 U2）之後
    // probe 看到 `=> ` 即收斂、到不了 READY 步，故 probe 改回正常 shell prompt；斷言不變。
    let rig = LoginRig::new()
        .on_eq("", "\r\n# ")
        .on_eq("sh", "sh\r\n# ")
        .on_prefix("echo __READY__", &ready_rx(&format!("=> {LOG}\r\n")))
        .build();
    assert_eq!(probe(&rig, &brcm()), not_ready("READY_PROMPT_TIMEOUT"));
    assert_eq!(tx(&rig), T_PB);
}

#[test]
fn i361_ready_anchor_rejected_after_human_tx() {
    let rig = LoginRig::new()
        .on_eq("", "\r\nroot@t:~# ")
        .human_tx_after(0.3)
        .on_prefix_after(
            "echo __READY__",
            &ready_rx(&format!("root@t:~# {LOG}\r\n")),
            0.5,
        )
        .build();
    assert_eq!(probe(&rig, &custom()), not_ready("READY_PROMPT_TIMEOUT"));
    assert_eq!(tx(&rig), T_P);
}

#[test]
fn i361_ready_anchor_not_applied_to_custom_probe() {
    let mut sp = custom();
    sp.template.ready_probe = "echo OK_${nonce}".into();
    let rig = LoginRig::new()
        .on_eq("", "\r\nroot@t:~# ")
        .on_prefix(
            "echo OK_",
            &format!("echo OK_{{nonce}}\r\nOK_{{nonce}}\r\nroot@t:~# {LOG}\r\n"),
        )
        .build();
    assert_eq!(probe(&rig, &sp), not_ready("READY_PROMPT_TIMEOUT"));
    assert_eq!(tx(&rig), ["\n", "echo OK_deadbeef\n"]);
}

#[test]
fn i361_uboot_hush_326_transcript_not_changed_by_361() {
    // issue 326 的轉錄（nonce 只在回顯裡、prompt 是 U-Boot 的 `=> `）。本列鎖定「361 的規則不得成為命中來源」；
    // 結果依 issue 326（BC-37）U1／U2：第一個 probe 的命中尾行就是 bootloader 尾行，不採用、立即收斂，
    // 不再送 post_login_cmd 與 ready probe。
    let rig = LoginRig::new()
        .on_eq("", "\r\n=> ")
        .on_prefix(
            "echo __READY__",
            "echo __READY__{nonce}\r\nsh\r\nHUSH_VERSION=0.01\r\n=> cho __READY__{nonce}\r\nUnknown command 'cho' - try 'help'\r\n=> ",
        )
        .build();
    assert_eq!(probe(&rig, &brcm()), not_ready("BOOTLOADER_STUCK"));
    assert_eq!(tx(&rig), ["\n"]);
    assert_no_361_rule(&rig);
}

#[test]
fn i361_bcm_uboot_prompt_same_line_text_not_prompt() {
    let rig = LoginRig::new()
        .on_eq("", &format!("\r\n=> {LOG}\r\n"))
        .build();
    assert_eq!(probe(&rig, &brcm()), not_ready("PROMPT_UNAVAILABLE"));
    assert_eq!(tx(&rig), ["\n"]);
}

// ---------------------------------------------------------------------------
// D：同次發布的同行 log 與 shell 範本（D1 a、D3 a：已知限制，靠 R361-4 恢復）
// ---------------------------------------------------------------------------

#[test]
fn i361_bcm_probe_same_line_log_same_chunk() {
    let rig = LoginRig::new()
        .on_eq("", &format!("\r\nCM> {LOG}\r\n"))
        .build();
    assert_eq!(probe(&rig, &brcm()), not_ready("PROMPT_UNAVAILABLE"));
    assert_eq!(tx(&rig), ["\n"]);
}

#[test]
fn i361_bcm_after_password_same_line_log_same_chunk() {
    let rig = to_password()
        .on_secret(&format!("\r\nCM> {LOG}\r\n"))
        .build();
    assert_eq!(login(&rig, &brcm()), failed("BCM_PROMPT_TIMEOUT"));
    assert_eq!(tx(&rig), ["\n", "root\n", "pw\n"]);
}

#[test]
fn i361_bcm_post_login_same_line_log_same_chunk() {
    let rig = to_password()
        .on_secret("\r\nCM> ")
        .on_eq("sh", &format!("sh\r\n# {LOG}\r\n"))
        .build();
    assert_eq!(login(&rig, &brcm()), failed("POST_LOGIN_CMD_TIMEOUT"));
    assert_eq!(tx(&rig), ["\n", "root\n", "pw\n", "sh\n"]);
}

#[test]
fn i361_custom_probe_same_line_log_same_chunk() {
    let rig = LoginRig::new()
        .on_eq("", &format!("\r\nroot@t:~# {LOG}\r\n"))
        .build();
    assert_eq!(probe(&rig, &custom()), not_ready("PROMPT_UNAVAILABLE"));
    assert_eq!(tx(&rig), ["\n"]);
}

#[test]
fn i361_op3_probe_newline_log_same_chunk() {
    let rig = LoginRig::new()
        .on_eq("", &format!("\r\nroot@opi:~# \r\n{LOG}\r\n"))
        .build();
    assert_eq!(probe(&rig, &op3()), not_ready("PROMPT_UNAVAILABLE"));
    assert_eq!(tx(&rig), ["\n"]);
}

#[test]
fn i361_op3_ensure_newline_log_same_chunk() {
    let rig = LoginRig::new()
        .on_eq("", &format!("\r\nroot@opi:~# \r\n{LOG}\r\n"))
        .build();
    assert_eq!(login(&rig, &op3()), failed("LOGIN_PROMPT_TIMEOUT"));
    assert_eq!(tx(&rig), ["\n"]);
}

#[test]
fn i361_op3_after_password_newline_log_same_chunk() {
    let rig = to_password()
        .on_secret(&format!("\r\nroot@opi:~# \r\n{LOG}\r\n"))
        .build();
    assert_eq!(login(&rig, &op3()), failed("SHELL_PROMPT_TIMEOUT"));
    assert_eq!(tx(&rig), ["\n", "root\n", "pw\n"]);
}

// ---------------------------------------------------------------------------
// D7 b：命中來源的觀測（只有步驟與規則名稱，不含視窗內容）；D6 a：console unlock 不納入
// ---------------------------------------------------------------------------

#[test]
fn i361_match_rule_is_observed_per_step() {
    let rig = to_password()
        .rx_after(2.5, "\r\nCM> ")
        .rx_after(2.5, &format!("{LOG}\r\n"))
        .on_eq("sh", "sh\r\n# ")
        .on_prefix("echo __READY__", &ready_rx(&format!("# {LOG}\r\n")))
        .build();
    assert_eq!(login(&rig, &brcm()), LoginOutcome::Ready);
    let got: Vec<(&str, Option<LoginMatchRule>)> = rig
        .rx
        .take_login_matches()
        .into_iter()
        .map(|m| (m.step, m.rule))
        .collect();
    use LoginMatchRule::{AfterNonce, Boundary, Window};
    assert_eq!(
        got,
        [
            ("probe_prompt", None),
            ("login", Some(Window)),
            ("password", Some(Window)),
            ("password_prompt", Some(Boundary)),
            ("post_login_prompt", Some(Window)),
            ("ready_nonce", Some(Window)),
            ("ready_prompt", Some(AfterNonce)),
        ]
    );
    assert!(rig.rx.take_login_matches().is_empty(), "取出後清空");
}

#[test]
fn i361_console_unlock_flow_is_not_covered() {
    // console unlock profile 的整條流程維持原行為：同一形狀（C1）在 unlock profile 仍為逾時。
    let mut sp = custom();
    sp.template.console_unlock_env = Some("SW_T_UNLOCK".into());
    sp.template.console_unlock_idle_s = 0.5;
    let auth = SessionAuth {
        username: None,
        password: None,
        console_unlock: Some("unlock".into()),
    };
    let rig = LoginRig::new()
        .initial_rx("\r\nroot@t:~# ")
        .on_prefix("echo __READY__", &ready_rx(&format!("root@t:~# {LOG}\r\n")))
        .build();
    let got = ensure_ready(&rig.io(), &sp, &auth, &FakeEnv::default());
    assert_eq!(got, failed("READY_PROMPT_TIMEOUT"));
    assert_eq!(tx(&rig), [READY_TX]);
    assert_no_361_rule(&rig);
}

// ---------------------------------------------------------------------------
// R361-4：log 不停時的重探在第一個 TX 之前再查一次 human 行與半行
// ---------------------------------------------------------------------------

#[test]
fn i361_busy_login_yields_to_human_line_with_zero_tx() {
    let run = |rig: &LoginRig| {
        run_login_plan_unless_human_line(
            &rig.io(),
            &custom(),
            &LoginPlan::Probe,
            &FakeEnv::default(),
        )
    };
    let rig = || {
        LoginRig::new()
            .on_eq("", "\r\nroot@t:~# ")
            .on_prefix("echo __READY__", &ready_rx("root@t:~# "))
            .build()
    };
    let half_line = rig();
    half_line
        .rx
        .record_human_tx_for_test(b"echo unfinished", &*half_line.clock);
    assert_eq!(run(&half_line), Some(LoginOutcome::Aborted(LoginAbort::HumanLine)));
    assert_eq!(half_line.tx_attempts(), 0, "半行在途：零 TX");

    let line = rig();
    line.rx.open_human_line_for_test(&*line.clock);
    assert_eq!(run(&line), Some(LoginOutcome::Aborted(LoginAbort::HumanLine)));
    assert_eq!(line.tx_attempts(), 0, "human 行在途：零 TX");

    // 沒有 human 行時與一般登入相同。
    let clear = rig();
    assert_eq!(run(&clear), Some(LoginOutcome::Ready));
    assert_eq!(tx(&clear), T_P);
}
