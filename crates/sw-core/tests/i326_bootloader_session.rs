//! issue 326（BC-37）：板子停在 bootloader 時不得判為 READY——session 層的四個入口、之後的恢復與 passthrough。
//!
//! 規則：rulings v053「issue 326」U4、U5、U7、U8。四個入口（首次 attach、`session recover`、自動重探、READY 再確認）
//! 同一出口：`ATTACHED`、`last_error=BOOTLOADER_STUCK`、`last_error_detail=matched_prompt=<pattern>`、不再自動重探。
//! 首次 attach 與 recover 另有帳密版（ensure_ready 回 `Failed`，走另一組收斂分支）；agent `reboot` 之後的恢復迴圈也走
//! 同一出口（不再每秒送空行）。
//!
//! 一律使用 `ActorRig::new_with_controlled_clock`，FakeClock 只由測試推進；只等明確事件（state、last_error、WAL TX、
//! quiet 欄位），實時上限只當安全網。唯一例外是自動重探結果晚到的競態：以 CoreHarness 逐一投遞事件固定先後。
#![cfg(feature = "test-fakes")]

mod support;

use std::time::Duration;

use support::*;
use sw_core::session_core::SessionRequest;
use sw_core::state_store::LoadedState;
use sw_pal::fakes::serial::FakeDevice;
use sw_proto::pyjson::{PyDict, PyValue};

const STUCK: &str = "BOOTLOADER_STUCK";

/// 出貨 brcm-template 的 prompt_regex（會命中 U-Boot 的 `=> `）與 post_login_cmd；bootloader 清單同出貨。
const PROFILE: &str = "profiles:\n  b:\n    platform: bcm\n    prompt_regex: '(?m)^(?:[ \\t]*|.*[^>#\\s])[>#][ \\t]*$'\n    login_regex: '(?mi)login:\\s*$'\n    post_login_cmd: sh\n    ready_probe: 'echo __READY__${nonce}'\n    bootloader_prompts: ['^CFE> $', '^=> $', '^BCM\\d+>> $']\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: b, act_no: 1, alias: b+1, device_by_id: /s/by-id/usb-A}\n";

/// 同 [`PROFILE`] 再加帳密：首次 attach 與 recover 走 ensure_ready，失敗以 `Failed` 回報（另一組收斂分支）。
const CRED_PROFILE: &str = "profiles:\n  b:\n    platform: bcm\n    prompt_regex: '(?m)^(?:[ \\t]*|.*[^>#\\s])[>#][ \\t]*$'\n    login_regex: '(?mi)login:\\s*$'\n    password_regex: '(?mi)password:\\s*$'\n    user_env: SW_T_U\n    pass_env: SW_T_P\n    post_login_cmd: sh\n    ready_probe: 'echo __READY__${nonce}'\n    bootloader_prompts: ['^CFE> $', '^=> $', '^BCM\\d+>> $']\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: b, act_no: 1, alias: b+1, device_by_id: /s/by-id/usb-A}\n";

const PASSTHROUGH: &str = "profiles:\n  p:\n    platform: passthrough\n    prompt_regex: '.*'\n    login_regex: '$^'\n    password_regex: '$^'\n    ready_probe: ''\ntargets:\n  - {com: COM0, profile: p, act_no: 1, alias: p+1, device_by_id: /s/by-id/usb-A}\n";

const BANNER: &[u8] = b"\r\nU-Boot 2024.04 (Nov 19 2026 - 10:00:00 +0800)\r\n";

fn marker(line: &[u8]) -> String {
    let text = String::from_utf8_lossy(line);
    let token: String = text
        .split("__READY__")
        .nth(1)
        .unwrap_or("")
        .chars()
        .take_while(|c| c.is_ascii_hexdigit())
        .collect();
    format!("__READY__{token}")
}

/// 假 U-Boot：空 Enter 回 `=> `；`sh` 是未知命令；`echo` 真的執行（U3）。
fn uboot(dev: &FakeDevice) {
    dev.clear_replies();
    dev.on_tx_match("^$", Box::new(|_| b"\r\n=> ".to_vec()));
    dev.on_tx_match(
        "^sh$",
        Box::new(|_| b"sh\r\nUnknown command 'sh' - try 'help'\r\n=> ".to_vec()),
    );
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let echo = String::from_utf8_lossy(line).trim_end().to_string();
            format!("{echo}\r\n{}\r\n=> ", marker(line)).into_bytes()
        }),
    );
}

/// 正常 shell（prompt `# `）。
fn shell(dev: &FakeDevice) {
    dev.clear_replies();
    dev.on_tx_match("^$", Box::new(|_| b"\r\n# ".to_vec()));
    dev.on_tx_match("^sh$", Box::new(|_| b"sh\r\n# ".to_vec()));
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let echo = String::from_utf8_lossy(line).trim_end().to_string();
            format!("{echo}\r\n{}\r\n# ", marker(line)).into_bytes()
        }),
    );
}

/// 板子停在 login 提示（無帳密的 profile → LOGIN_REQUIRED，不可自動重探）。
fn login_prompt(dev: &FakeDevice) {
    dev.clear_replies();
    dev.on_tx_match("^$", Box::new(|_| b"\r\nlogin: ".to_vec()));
}

fn rig() -> ActorRig {
    let h = ActorRig::new_with_controlled_clock(PROFILE);
    // 時鐘從 1 s 起跑：`last_rx_mono == 0` 表示從未收過 RX。
    h.advance(Duration::from_secs(1));
    h
}

fn s(d: &PyDict, key: &str) -> Option<String> {
    d.get(key).and_then(PyValue::as_str).map(str::to_string)
}

fn tx(h: &ActorRig) -> Vec<String> {
    h.wal_tx_payloads()
        .into_iter()
        .map(|p| String::from_utf8_lossy(&p).into_owned())
        .collect()
}

fn not_attaching(h: &ActorRig) -> PyDict {
    h.wait_for("attach 收斂（離開 ATTACHING）", |h| {
        s(&h.get_state(), "state").as_deref() != Some("ATTACHING")
    });
    h.get_state()
}

/// 四個入口的同一出口。
fn assert_stuck_exit(d: &PyDict, entry: &str) {
    assert_eq!(s(d, "state").as_deref(), Some("ATTACHED"), "{entry}：{d:?}");
    assert_eq!(s(d, "last_error").as_deref(), Some(STUCK), "{entry}：{d:?}");
    assert_eq!(
        s(d, "last_error_detail").as_deref(),
        Some("matched_prompt=^=> $"),
        "{entry}：{d:?}"
    );
    assert_eq!(
        d.get("reprobe_exhausted"),
        Some(&PyValue::Bool(true)),
        "{entry}：之後不自動重探（U7）"
    );
}

/// U5 入口 1：首次 attach。第一個 probe 就看到 `=> `（U2）：只送過一個空行。
#[test]
fn i326_u5_first_attach_bootloader_stuck() {
    let h = rig();
    uboot(&h.dev);
    let h = h.attach();
    let d = not_attaching(&h);
    assert_stuck_exit(&d, "首次 attach");
    assert_eq!(tx(&h), ["\n"], "U2：不送 post_login_cmd 與 ready probe");
}

/// U2：開埠時板子已印出 `=> `（PTY 假 U-Boot 開機即送 prompt），之後 probe 的空行也回 `=> `；只送一個空行。
#[test]
fn i326_u2_prompt_already_on_screen_at_open() {
    let h = rig();
    uboot(&h.dev);
    h.dev.push_rx(b"=> ");
    let h = h.attach();
    let d = not_attaching(&h);
    assert_stuck_exit(&d, "開埠時已在 `=> `");
    assert_eq!(tx(&h), ["\n"], "U2：不送 post_login_cmd 與 ready probe");
}

/// U5 入口 2：`session recover`（ATTACHED 的 REPROBE）。
#[test]
fn i326_u5_recover_bootloader_stuck() {
    let h = rig();
    login_prompt(&h.dev);
    let h = h.attach();
    h.wait_for("probe 已送出", |h| !h.wal_tx_payloads().is_empty());
    h.advance(Duration::from_secs(3));
    let d = not_attaching(&h);
    assert_eq!(
        s(&d, "last_error").as_deref(),
        Some("LOGIN_REQUIRED"),
        "前置：{d:?}"
    );

    uboot(&h.dev);
    let before = tx(&h).len();
    let reply = h.request(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert_eq!(
        reply.get("recovered"),
        Some(&PyValue::Bool(false)),
        "{reply:?}"
    );
    assert_eq!(s(&reply, "last_error").as_deref(), Some(STUCK), "{reply:?}");
    assert_eq!(
        s(&reply, "classification").as_deref(),
        Some("BOOTLOADER"),
        "{reply:?}"
    );
    assert_stuck_exit(&h.get_state(), "session recover");
    assert_eq!(&tx(&h)[before..], ["\n"], "recover 只送一個空行");
}

/// 帳密已解析的 rig（ensure_ready 路徑）。
fn cred_rig() -> ActorRig {
    let h = ActorRig::new_with_controlled_clock(CRED_PROFILE);
    h.set_env("SW_T_U", "root");
    h.set_env("SW_T_P", "s3cret");
    h.advance(Duration::from_secs(1));
    h
}

/// U5 入口 1（帳密）：ensure_ready 回 `Failed(BOOTLOADER_STUCK)` → 保留 bridge 停 `ATTACHED`，走同一出口；帳號不送。
///
/// 改壞 `login_finished` 的 `Failed` 保留 bridge 分支裡的 `converge_bootloader_stuck` 即紅（detail 與 U7 不重探）。
#[test]
fn i326_u5_first_attach_with_credentials_bootloader_stuck() {
    let h = cred_rig();
    uboot(&h.dev);
    let h = h.attach();
    let d = not_attaching(&h);
    assert_stuck_exit(&d, "首次 attach（帳密）");
    assert_eq!(
        tx(&h),
        ["\n"],
        "U2：帳號、post_login_cmd、ready probe 都不送"
    );
}

/// U5 入口 2（帳密）：recover 走 ensure_ready 的 `Failed(BOOTLOADER_STUCK)`，同一出口、只送一個空行。
///
/// 改壞 `login_finished` 的 `Failed` 重探分支裡的 `converge_bootloader_stuck` 即紅（detail）。
#[test]
fn i326_u5_recover_with_credentials_bootloader_stuck() {
    let h = cred_rig();
    uboot(&h.dev);
    let h = h.attach();
    assert_stuck_exit(&not_attaching(&h), "前置：首次 attach（帳密）");
    let before = tx(&h).len();
    let reply = h.request(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert_eq!(s(&reply, "last_error").as_deref(), Some(STUCK), "{reply:?}");
    assert_stuck_exit(&h.get_state(), "session recover（帳密）");
    assert_eq!(&tx(&h)[before..], ["\n"], "recover 只送一個空行");
}

/// reboot 恢復（agent 送出 `reboot` 之後的恢復迴圈，`_spawn_reboot_recovery`）：板子停在 `=> ` → 同一出口，
/// 之後不再每秒送空行（U7）。
///
/// 改壞 `reboot_login_finished` 的 `converge_bootloader_stuck` 即紅。
#[test]
fn i326_u5_reboot_recovery_bootloader_stuck() {
    let h = rig();
    shell(&h.dev);
    let h = h.attach();
    h.wait_state("READY");
    let id = h.submit_ok("reboot");
    h.wait_for("reboot 送出", |h| {
        h.wal_tx_payloads().iter().any(|p| p == b"reboot\n")
    });
    for _ in 0..50 {
        if h.command_get(&id)
            .get("done_at")
            .is_some_and(|v| !v.is_null())
        {
            break;
        }
        h.advance(Duration::from_millis(200));
    }
    h.wait_state("RECOVERING");
    uboot(&h.dev);
    let before = tx(&h).len();
    h.inject_rx_reader_processed(BANNER);
    h.inject_rx_reader_processed(b"Hit any key to stop autoboot:  0 \r\n=> ");
    // 恢復迴圈先等 boot quiet（banner 起算 180 s）結束才登入；上限 300 s 只是安全網（硬上限 240 s 會先到）。
    let mut waited = 0;
    while s(&h.get_state(), "state").as_deref() == Some("RECOVERING") {
        assert!(waited < 300, "reboot 恢復未在上限內結束");
        h.advance(Duration::from_secs(1));
        waited += 1;
    }
    assert_stuck_exit(&h.get_state(), &format!("reboot 恢復（{waited} s）"));
    let sent = tx(&h)[before..].to_vec();
    assert!(sent.iter().all(|p| p == "\n"), "只送過空行：{sent:?}");
    let count = tx(&h).len();
    for _ in 0..60 {
        h.advance(Duration::from_secs(1));
    }
    assert_eq!(
        tx(&h).len(),
        count,
        "BOOTLOADER_STUCK 之後不得再送空行（U7）"
    );
    assert_stuck_exit(&h.get_state(), "reboot 恢復之後 60 s");
}

/// U5 入口 3：自動重探（ATTACHED、PROMPT_UNAVAILABLE 之後板子停在 `=> `）。
#[test]
fn i326_u5_auto_reprobe_bootloader_stuck() {
    let h = rig();
    // 板子不回應：初次 probe 逾時 → PROMPT_UNAVAILABLE（可自動重探）。
    let h = h.attach();
    h.wait_for("probe 已送出", |h| !h.wal_tx_payloads().is_empty());
    uboot(&h.dev);
    // 第一個 probe 的空行已送出、之後才裝上回應：下一次重探才會看到 `=> `。
    for _ in 0..40 {
        h.advance(Duration::from_secs(1));
        if s(&h.get_state(), "last_error").as_deref() == Some(STUCK) {
            break;
        }
    }
    assert_stuck_exit(&h.get_state(), "自動重探");
    let sent = tx(&h);
    assert!(sent.iter().all(|p| p == "\n"), "只送過空行：{sent:?}");
    let count = sent.len();
    h.advance(Duration::from_secs(60));
    assert_eq!(
        tx(&h).len(),
        count,
        "BOOTLOADER_STUCK 之後不得再自動重探（U7）"
    );
}

/// U5 入口 3 的競態：自動重探的登入狀態機已看到 `=> ` 而以 BOOTLOADER_STUCK 結束，結果送回 session 之前視窗又多了
/// 一行一般輸出（尾行不再是 bootloader 尾行）。結果仍是同一出口：重探次數耗盡、不排下一次重探；既有的重探收尾只看
/// 收尾當下的尾行，單靠它會排下一次重探。以 CoreHarness 逐一投遞事件固定先後（不經 actor 執行緒）。
#[test]
fn i326_u5_auto_reprobe_stuck_result_after_tail_moved_on() {
    use sw_core::login_fsm::LoginOutcome;
    use sw_core::mailbox::ControlEvent;
    use sw_core::session_core::Effect;
    use sw_pal::traits::Clock;

    fn start_login(effs: &[Effect]) -> Option<(u64, u64)> {
        effs.iter().find_map(|e| match e {
            Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
            _ => None,
        })
    }
    fn advance_collect(h: &mut CoreHarness, secs: u64) -> Vec<Effect> {
        let mut all = Vec::new();
        for _ in 0..secs {
            all.extend(h.advance(Duration::from_secs(1)));
        }
        all
    }

    let mut h = CoreHarness::new(PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    let (epoch, gen) = start_login(&advance_collect(&mut h, 4)).expect("自動重探");
    // reader 先寫共享視窗再投遞 data lane（harness 的 rx() 只投遞 data lane）。
    for (seq, chunk) in [
        (9_999, &b"\r\n=> "[..]),
        (10_000, &b"\r\nsome log line\r\n"[..]),
    ] {
        let now = h.clock.mono_ns();
        h.rx.append(chunk, now, epoch, seq);
        h.rx(chunk);
    }
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::NotReady(STUCK.into()),
        after_rx_seq: None,
    });
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("ATTACHED"), "{p:?}");
    assert_eq!(p["last_error"], PyValue::from(STUCK), "{p:?}");
    assert_eq!(p["reprobe_exhausted"], PyValue::Bool(true), "{p:?}");
    assert_eq!(p["next_reprobe_at"], PyValue::Null, "{p:?}");
    assert!(
        start_login(&advance_collect(&mut h, 30)).is_none(),
        "BOOTLOADER_STUCK 之後不得再自動重探（U7）"
    );
}

/// U5 入口 4：READY 再確認。READY 後板子重開並停在 `=> `；quiet 到期後的再確認不得維持 READY。
#[test]
fn i326_u5_ready_reconfirm_bootloader_stuck() {
    let h = rig();
    shell(&h.dev);
    let h = h.attach();
    h.wait_state("READY");
    uboot(&h.dev);
    let before = tx(&h).len();
    h.inject_rx_reader_processed(BANNER);
    h.inject_rx_reader_processed(b"Hit any key to stop autoboot:  0 \r\n=> ");
    h.wait_for("banner 已 arm quiet、READY 再確認待辦", |h| {
        let d = h.get_state();
        d.get("ready_reconfirm_pending") == Some(&PyValue::Bool(true))
            && h.rx.snapshot_from(0).text.ends_with("=> ")
    });
    h.advance(Duration::from_secs(181));
    let d = h.get_state();
    assert_stuck_exit(&d, "READY 再確認");
    assert_eq!(
        &tx(&h)[before..],
        Vec::<String>::new(),
        "尾行已是 `=> `：不送任何 TX"
    );
}

/// U7：BOOTLOADER_STUCK 之後不自動重探；U-Boot 自己的輸出（尾行仍是 `=> `）不重新開始。
#[test]
fn i326_u7_no_auto_reprobe_while_stuck() {
    let h = rig();
    uboot(&h.dev);
    let h = h.attach();
    assert_stuck_exit(&not_attaching(&h), "首次 attach");
    h.advance(Duration::from_secs(30));
    h.inject_rx_reader_processed(
        b"help\r\n?       - alias for 'help'\r\nboot    - boot default\r\n=> ",
    );
    h.advance(Duration::from_secs(30));
    assert_eq!(
        tx(&h),
        ["\n"],
        "U7：空 Enter 會讓 U-Boot 重複上一個命令，不得自動送"
    );
    assert_stuck_exit(&h.get_state(), "U-Boot 輸出之後");
}

/// U7：之後出現正常 prompt 樣式的新尾行 → 重新開始確認，板子已在 shell 時自動回到 READY。
#[test]
fn i326_u7_normal_prompt_tail_restarts_confirmation() {
    let h = rig();
    uboot(&h.dev);
    let h = h.attach();
    assert_stuck_exit(&not_attaching(&h), "首次 attach");
    shell(&h.dev);
    // human 在 console 打 `boot`：kernel 開完、停在 shell prompt。
    h.inject_rx_reader_processed(b"boot\r\nStarting kernel ...\r\n\r\nBusyBox v1.36\r\n# ");
    for _ in 0..20 {
        h.advance(Duration::from_secs(1));
        if s(&h.get_state(), "state").as_deref() == Some("READY") {
            break;
        }
    }
    let d = h.get_state();
    assert_eq!(s(&d, "state").as_deref(), Some("READY"), "{d:?}");
    assert_eq!(d.get("last_error"), Some(&PyValue::Null), "{d:?}");
}

/// U7：之後收到開機 banner → 重新開始確認；quiet 期滿後板子已在 shell 時自動回到 READY。
#[test]
fn i326_u7_boot_banner_restarts_confirmation() {
    let h = rig();
    uboot(&h.dev);
    let h = h.attach();
    assert_stuck_exit(&not_attaching(&h), "首次 attach");
    shell(&h.dev);
    h.inject_rx_reader_processed(BANNER);
    h.wait_for("banner 已 arm quiet", |h| {
        h.get_state()
            .get("boot_quiet_remaining_s")
            .is_some_and(|v| !v.is_null())
    });
    h.advance(Duration::from_secs(185));
    let d = h.get_state();
    assert_eq!(s(&d, "state").as_deref(), Some("READY"), "{d:?}");
}

/// U7：`session self-test` 仍可手動觸發，分類為 BOOTLOADER。
#[test]
fn i326_u7_self_test_classifies_bootloader() {
    let h = rig();
    uboot(&h.dev);
    let h = h.attach();
    assert_stuck_exit(&not_attaching(&h), "首次 attach");
    let reply = h.request(SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    });
    assert_eq!(
        s(&reply, "classification").as_deref(),
        Some("BOOTLOADER"),
        "{reply:?}"
    );
    assert_eq!(
        s(&reply, "recommended_action").as_deref(),
        Some("recover_interactive"),
        "{reply:?}"
    );
}

/// U8：passthrough 不變——停在 `=> ` 也照原規則（30 s 無 RX）升 READY，零 TX、last_error 不設。
#[test]
fn i326_u8_passthrough_unchanged() {
    let h = ActorRig::new_with_controlled_clock(PASSTHROUGH);
    h.advance(Duration::from_secs(1));
    let h = h.attach();
    h.wait_state("ATTACHED");
    h.inject_rx_reader_processed(b"\r\n=> ");
    // READY 會清掉 last_error，故在 ATTACHED 時也要看：接上 bridge 時不得記 BOOTLOADER_STUCK。
    let d = h.get_state();
    assert_eq!(s(&d, "state").as_deref(), Some("ATTACHED"), "{d:?}");
    assert_eq!(d.get("last_error"), Some(&PyValue::Null), "{d:?}");
    h.advance(Duration::from_secs(31));
    let d = h.get_state();
    assert_eq!(s(&d, "state").as_deref(), Some("READY"), "{d:?}");
    assert_eq!(d.get("last_error"), Some(&PyValue::Null), "{d:?}");
    assert!(tx(&h).is_empty(), "passthrough 零 TX：{:?}", tx(&h));
}

/// U4：動態偵測時尾行是 bootloader 尾行 → 不選任何 template（走 fallback）、不寫 sticky、`last_error=BOOTLOADER_STUCK`。
#[test]
fn i326_u4_dynamic_detect_at_bootloader() {
    const TEMPLATES: &str = "profiles:\n  b-template:\n    platform: bcm\n    prompt_regex: '(?m)^(?:[ \\t]*|.*[^>#\\s])[>#][ \\t]*$'\n    post_login_cmd: sh\n    bootloader_prompts: ['^CFE> $', '^=> $']\n    timeout_s: 2.0\n  others-template:\n    platform: passthrough\n    prompt_regex: '.*'\n    login_regex: '$^'\n    password_regex: '$^'\n    ready_probe: ''\n";
    let m = ManagerRig::with(TEMPLATES, LoadedState::default(), None);
    m.devices(&["/s/by-id/usb-U"]);
    m.reply_probe(&m.real_of("/s/by-id/usb-U"), b"\r\n=> ");
    m.mgr.update_devices(&m.snapshot());
    m.mgr.bootstrap_attach();
    assert_eq!(
        m.wait_profile_source("COM0"),
        "fallback",
        "不得選到 b-template"
    );
    m.wait_state("COM0", "ATTACHED");
    let d = m.session("COM0");
    assert_eq!(
        s(&d, "profile").as_deref(),
        Some("others-template"),
        "{d:?}"
    );
    assert_eq!(s(&d, "last_error").as_deref(), Some(STUCK), "{d:?}");
    assert!(
        m.state_text().contains("\"profile_detected\":{}"),
        "不得寫 sticky：{}",
        m.state_text()
    );
}
