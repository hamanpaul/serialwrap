//! issue 326（BC-37）整合測試：真 `serialwrapd` 行程＋PTY 假 U-Boot（`bb_faketarget.FakeTarget`，prompt `=> `、不登入；
//! 空 Enter 回 `=> `、`echo` 真的執行；prompt 與真的 U-Boot 一樣從新的一行開始，見 `isolated_env_with_pty_uboot`）。
//!
//! profile 為出貨 brcm-template 的 prompt_regex（會命中 `=> `）與 `post_login_cmd: sh`。規則 U2：第一個 probe 就看到
//! bootloader 尾行之後，不得再有任何命令打進 U-Boot——不送 `sh`、不送 ready probe、不自動重探、agent 命令被拒。
//! 判定只看明確事件：session 狀態（`last_error`、`reprobe_exhausted`、`next_reprobe_at`）與假板收到的位元組；
//! 實時上限只當安全網。
#![cfg(feature = "test-fakes")]

mod support;

use std::time::{Duration, Instant};

use support::*;

const PROFILE: &str = r#"profiles:
  b:
    platform: bcm
    prompt_regex: '(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$'
    post_login_cmd: "sh"
    ready_probe: "echo __READY__${nonce}"
    bootloader_prompts: ['^CFE> $', '^=> $', '^BCM\d+>> $']
    timeout_s: 5
targets:
  - com: COM0
    profile: b
    device_by_id: "{device}"
"#;

#[test]
fn i326_daemon_pty_uboot_no_command_after_first_probe() {
    if std::path::MAIN_SEPARATOR != '/' {
        eprintln!("略過：假 U-Boot 以 POSIX PTY 模擬，本主機沒有 PTY");
        return;
    }
    let mut env = isolated_env_with_pty_uboot(PROFILE);
    let mut daemon = DaemonProc::spawn(&env, &[]);
    wait_socket(&env.socket, LONG);

    // 等 attach 收斂（離開 ATTACHING）；READY 即為缺陷本身，直接判定。
    let deadline = Instant::now() + LONG;
    let state = loop {
        let state = get_state(&env.socket, "COM0");
        let name = state["state"].as_str().unwrap_or("").to_string();
        if name == "ATTACHED" || name == "READY" {
            break state;
        }
        assert!(
            Instant::now() < deadline,
            "COM0 未收斂：{state:?}；stderr={}",
            daemon.stderr()
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(
        state["state"], "ATTACHED",
        "停在 U-Boot 不得判 READY：{state:?}"
    );
    assert_eq!(state["last_error"], "BOOTLOADER_STUCK", "{state:?}");
    assert_eq!(
        state["last_error_detail"], "matched_prompt=^=> $",
        "{state:?}"
    );
    assert_eq!(
        state["reprobe_exhausted"], true,
        "U7：不再自動重探：{state:?}"
    );
    assert!(
        state["next_reprobe_at"].is_null(),
        "U7：沒有排定的重探：{state:?}"
    );

    // agent 命令被拒，不得打進 U-Boot。
    let reply = submit(&env.socket, "COM0", "cat /proc/uptime");
    assert_eq!(reply["ok"], false, "{reply:?}");

    let rx = env.target_rx();
    assert_eq!(
        String::from_utf8_lossy(&rx),
        "\n",
        "U2 之後不得有任何命令打進 U-Boot（只送過第一個 probe 的空行）"
    );

    rpc_once(&env.socket, STOP);
    assert_eq!(daemon.wait(LONG).code(), Some(0), "{}", daemon.stderr());
}
