//! issue 467：開機途中，核心訊息清理後以 `>` 結尾會符合 bcm 的 prompt_regex（BC-26），主控台又會回顯 READY probe。
//! 規則：預設 READY probe 的 nonce 必須出現在命令回顯以外（shell 真的執行過）才算數；只有回顯（包括被核心訊息切開的回顯）時以
//! `READY_PROMPT_TIMEOUT`
//! 結束（可自動重探），不判 READY。自訂 ready_probe、console unlock 與 prompt 步的比對不變。
#![cfg(feature = "test-fakes")]

mod common;
#[path = "common/login_rig.rs"]
mod login_rig;

use common::p7::session_profile_for;
use login_rig::LoginRig;
use sw_core::login_fsm::*;
use sw_proto::config_types::SessionProfile;

/// 實機（bcm 範本）重開時的核心訊息；清理後有兩行以 `>` 結尾。
const KERNEL: [&str; 5] = [
    "MPM Debug Timer Initialized\r\n\x1b[0;36;44mBroadcom HW Memory Pool Manager (MPM) Char Driver v0.1 Registered <342>",
    "\x1b[0m",
    "\r\n",
    "Broadcom BPM Module Char Driver v0.1 Registered<304>\x1b[0m\r\n",
    "\x1b[0;34m[NTC bpm] bpm_sw_pool_init: num_objs_per_slab:0\r\n\x1b[0;",
];
const ECHO: &str = "echo __READY__{nonce}\r\n";
const MORE_LOG: &str = "34m[NTC bpm] bpm_init_buf_pool: buf_top_idx:21576\x1b[0m\r\n";

fn p(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

fn bcm() -> SessionProfile {
    let mut sp = session_profile_for("brcm-template");
    sp.template.prompt_regex = r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$".into();
    sp.template.timeout_s = 15.0;
    sp
}

fn shell() -> SessionProfile {
    let mut sp = session_profile_for("prpl-template");
    sp.template.prompt_regex = r"(?m)^root@t:~# $".into();
    sp.template.timeout_s = 2.0;
    sp
}

fn echo_only() -> LoginOutcome {
    LoginOutcome::NotReady("READY_PROMPT_TIMEOUT".into())
}

/// 核心訊息依序分成 `chunks` 次發布；`sh` 與 probe 只被回顯，之後核心訊息繼續輸出。
fn boot_rig(chunks: &[&str]) -> LoginRig {
    LoginRig::new()
        .on_eq_chunks("", chunks)
        .on_eq("sh", "sh\r\n")
        .on_prefix("echo __READY__", &format!("{ECHO}{MORE_LOG}"))
        .build()
}

/// B1～B5：核心訊息的每一種發布切點（整段一次、`>` 之後、ANSI 之後、CRLF 之後、第二個 `<數字>` 行之後）都不得 READY。
#[test]
fn i467_kernel_line_and_echoed_probe_is_not_ready_at_any_publication_cut() {
    let sp = bcm();
    let whole = KERNEL.concat();
    let mut cuts: Vec<Vec<String>> = vec![vec![whole.clone()]];
    for at in 1..KERNEL.len() {
        cuts.push(vec![KERNEL[..at].concat(), KERNEL[at..].concat()]);
    }
    cuts.push(KERNEL.iter().map(|s| s.to_string()).collect());
    // 行中：切在 `Registered` 裡面。
    let mid = whole.find("Registered").expect("Registered") + 4;
    cuts.push(vec![whole[..mid].to_string(), whole[mid..].to_string()]);
    for chunks in cuts {
        let chunks: Vec<&str> = chunks.iter().map(String::as_str).collect();
        let rig = boot_rig(&chunks);
        assert_eq!(probe_ready(&rig.io(), &sp), echo_only(), "切點：{chunks:?}");
        assert_eq!(
            rig.sent_payloads(),
            [p("\n"), p("sh\n"), p("echo __READY__deadbeef\n")],
            "切點：{chunks:?}"
        );
    }
}

/// E1：真正的 prompt 出現過，但 probe 只被回顯、沒有執行（例如 shell 隨即停住）→ 不判 READY。
#[test]
fn i467_real_prompt_but_probe_only_echoed_is_not_ready() {
    let rig = LoginRig::new()
        .on_eq("", "\r\nroot@t:~# \r\n[    5.0] log\r\n")
        .on_prefix("echo __READY__", ECHO)
        .build();
    assert_eq!(probe_ready(&rig.io(), &shell()), echo_only());
}

/// E2：shell 還沒讀取時先由 tty 回顯一次、之後行編輯再回顯一次，仍沒有輸出 → 不判 READY。
#[test]
fn i467_probe_echoed_twice_without_output_is_not_ready() {
    let rig = LoginRig::new()
        .on_eq("", "\r\nroot@t:~# \r\n")
        .on_prefix("echo __READY__", &format!("{ECHO}root@t:~# {ECHO}"))
        .build();
    assert_eq!(probe_ready(&rig.io(), &shell()), echo_only());
}

/// E3：回顯被終端折行（任一位置，含剛好折在 `__READY__` 之前）仍是回顯。
#[test]
fn i467_wrapped_echo_is_still_an_echo() {
    let echo = "echo __READY__deadbeef";
    for wrap in ["\r\n", " \r", "\r\r\n"] {
        for at in 1..echo.len() {
            let wrapped = format!("{}{wrap}{}\r\n", &echo[..at], &echo[at..]);
            let only = LoginRig::new()
                .on_eq("", "\r\nroot@t:~# \r\n")
                .on_prefix("echo __READY__", &wrapped)
                .nonces(&["deadbeef"])
                .build();
            assert_eq!(probe_ready(&only.io(), &shell()), echo_only(), "折行 {wrap:?} 位置 {at}");
            let executed = LoginRig::new()
                .on_eq("", "\r\nroot@t:~# ")
                .on_prefix("echo __READY__", &format!("{wrapped}__READY__deadbeef\r\nroot@t:~# "))
                .nonces(&["deadbeef"])
                .build();
            assert_eq!(
                probe_ready(&executed.io(), &shell()),
                LoginOutcome::Ready,
                "折行 {wrap:?} 位置 {at}：有輸出"
            );
        }
    }
}

/// E4：回顯在任一位置被核心訊息切開（訊息自成一行或沒有換行）仍是回顯；之後真的有輸出才 READY。
#[test]
fn i467_echo_split_by_kernel_message_is_still_an_echo() {
    let echo = "echo __READY__deadbeef";
    for log in ["[    3.5] random: crng init done\r\n", "\r\n[    3.5] crng <342>\r\n", "[    3.5] crng"] {
        for at in 1..echo.len() {
            let split = format!("{}{log}{}\r\n", &echo[..at], &echo[at..]);
            let only = LoginRig::new()
                .on_eq_chunks("", &[KERNEL.concat().as_str()])
                .on_eq("sh", "sh\r\n")
                .on_prefix("echo __READY__", &format!("{split}{MORE_LOG}"))
                .nonces(&["deadbeef"])
                .build();
            assert_eq!(probe_ready(&only.io(), &bcm()), echo_only(), "{log:?} 切在 {at}");
            let executed = LoginRig::new()
                .on_eq("", "\r\nroot@t:~# ")
                .on_prefix("echo __READY__", &format!("{split}__READY__deadbeef\r\nroot@t:~# "))
                .nonces(&["deadbeef"])
                .build();
            assert_eq!(
                probe_ready(&executed.io(), &shell()),
                LoginOutcome::Ready,
                "{log:?} 切在 {at}：有輸出"
            );
        }
    }
}

/// E5：主控台沒有 `echo` 命令，只回顯與印錯誤訊息 → 不判 READY（要改用自訂 ready_probe）。
#[test]
fn i467_console_without_echo_command_is_not_ready() {
    let rig = LoginRig::new()
        .on_eq("", "\r\nroot@t:~# ")
        .on_prefix("echo __READY__", &format!("{ECHO}Unknown command: echo\r\nroot@t:~# "))
        .build();
    assert_eq!(probe_ready(&rig.io(), &shell()), echo_only());
}

/// O6：輸出前後有以 `ESC \` 結尾的 OSC 控制字串（systemd 的 shell 整合），之後可能還有以 BEL 結尾的視窗標題 → READY；
/// 視窗標題帶著命令、但沒有輸出 → 不判 READY。
#[test]
fn i467_osc_sequences_do_not_hide_the_output() {
    let osc = "\x1b]3008;start=1;type=command\x1b\\";
    for (reply, want) in [
        (format!("{ECHO}{osc}__READY__{{nonce}}\r\n{osc}root@t:~# "), LoginOutcome::Ready),
        (format!("{osc}{ECHO}{osc}__READY__{{nonce}}\r\n{osc}root@t:~# "), LoginOutcome::Ready),
        (format!("{ECHO}{osc}__READY__{{nonce}}\r\n{osc}\x1b]0;root@t: ~\x07root@t:~# "), LoginOutcome::Ready),
        (format!("{ECHO}\x1b]0;echo __READY__{{nonce}}\x07{osc}"), echo_only()),
        (format!("{ECHO}\x1b]0;echo __READY__{{nonce}}\x1b\\{osc}"), echo_only()),
    ] {
        let rig = LoginRig::new()
            .on_eq("", "\r\nroot@t:~# ")
            .on_prefix("echo __READY__", &reply)
            .build();
        assert_eq!(probe_ready(&rig.io(), &shell()), want, "{reply:?}");
    }
}

/// O1～O4：shell 真的執行過（有回顯、沒有回顯、輸出接在 log 之後或之前）→ READY。
#[test]
fn i467_executed_probe_is_ready_with_or_without_echo_and_under_log() {
    for reply in [
        "echo __READY__{nonce}\r\n__READY__{nonce}\r\nroot@t:~# ",
        "__READY__{nonce}\r\nroot@t:~# ",
        "echo __READY__{nonce}\r\n[    5.0] eth0: link up__READY__{nonce}\r\nroot@t:~# ",
        "echo __READY__{nonce}\r\n__READY__{nonce}[    5.0] eth0: link up\r\nroot@t:~# ",
        "echo __READY__{nonce}\r\n\x1b[0m__READY__{nonce}\x1b[0m\r\nroot@t:~# ",
    ] {
        let rig = LoginRig::new()
            .on_eq("", "\r\nroot@t:~# ")
            .on_prefix("echo __READY__", reply)
            .build();
        assert_eq!(probe_ready(&rig.io(), &shell()), LoginOutcome::Ready, "{reply:?}");
        assert_eq!(rig.sent_payloads(), [p("\n"), p("echo __READY__deadbeef\n")]);
    }
}

/// O7：主控台沒有回顯，輸出接在同一行較晚到達的 prompt 或訊息後面 → READY。
#[test]
fn i467_unechoed_output_after_text_on_the_same_line_is_ready() {
    for before in ["root@t:~# ", "# ", "Starting foo... ", "[    5.0] eth0: link up"] {
        let rig = LoginRig::new()
            .on_eq("", "\r\nroot@t:~# ")
            .on_prefix("echo __READY__", &format!("{before}__READY__{{nonce}}\r\nroot@t:~# "))
            .build();
        assert_eq!(probe_ready(&rig.io(), &shell()), LoginOutcome::Ready, "{before:?}");
    }
}

/// O5：先只有回顯，稍後才執行（shell 剛啟動）→ 逾時前等到輸出就 READY。
#[test]
fn i467_output_after_echo_within_timeout_is_ready() {
    let rig = LoginRig::new()
        .on_eq("", "\r\nroot@t:~# ")
        .on_prefix("echo __READY__", ECHO)
        .rx_after(1.5, "__READY__deadbeef\r\nroot@t:~# ")
        .nonces(&["deadbeef"])
        .build();
    assert_eq!(probe_ready(&rig.io(), &shell()), LoginOutcome::Ready);
}

/// F1：等待期間登入提示出現。只有回顯仍回可自動重探的碼；`LOGIN_REQUIRED` 不會自動重探，session 會停在 ATTACHED。
#[test]
fn i467_echo_only_with_login_prompt_at_tail_keeps_reprobe_eligible_code() {
    let mut sp = bcm();
    sp.template.login_regex = r"(?mi)login:\s*$".into();
    let chunks = [KERNEL.concat()];
    let rig = LoginRig::new()
        .on_eq_chunks("", &[chunks[0].as_str()])
        .on_eq("sh", "sh\r\n")
        .on_prefix("echo __READY__", ECHO)
        .rx_after(5.0, "\r\nboard login: ")
        .build();
    assert_eq!(probe_ready(&rig.io(), &sp), echo_only());
}

/// F2：nonce 完全沒有出現 → 失敗碼不變。
#[test]
fn i467_no_nonce_at_all_keeps_nonce_timeout() {
    let rig = LoginRig::new().on_eq("", "\r\nroot@t:~# ").build();
    assert_eq!(
        probe_ready(&rig.io(), &shell()),
        LoginOutcome::NotReady("READY_NONCE_TIMEOUT".into())
    );
}

/// C1：自訂 ready_probe 的輸出格式未知，照舊以 nonce 出現為準。
#[test]
fn i467_custom_ready_probe_is_unchanged() {
    let mut sp = shell();
    sp.template.ready_probe = "show ${nonce}".into();
    let rig = LoginRig::new()
        .on_eq("", "\r\nroot@t:~# ")
        .on_prefix("show ", "show {nonce}\r\nroot@t:~# ")
        .build();
    assert_eq!(probe_ready(&rig.io(), &sp), LoginOutcome::Ready);
}
