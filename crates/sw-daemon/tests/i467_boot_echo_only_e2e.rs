//! issue 467：bcm 範本的板子開機途中，核心訊息符合 prompt_regex、主控台又回顯 READY probe，session 不得判 READY；
//! 板子開完機出現登入提示後，不需人工 RPC 就登入並回到 READY。
//! 路徑：真 `Service`／`SessionManager`／actor／RX reader，配 FakeDevice 與 FakeClock。
#![cfg(feature = "test-fakes")]

mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use support::*;
use sw_pal::fakes::clock::FakeClock;
use sw_pal::fakes::env::FakeEnv;
use sw_pal::fakes::serial::{FakeDevice, FakeSerialBackend};
use sw_pal::traits::SerialBackend;
use sw_proto::pyjson::PyValue;

/// 實機開機途中的核心訊息：清理後有兩行以 `>` 結尾，結尾停在下一行中間。
const KERNEL: &str = "MPM Debug Timer Initialized\r\n\x1b[0;36;44mBroadcom HW Memory Pool Manager (MPM) Char Driver v0.1 Registered <342>\x1b[0m\r\nBroadcom BPM Module Char Driver v0.1 Registered<304>\x1b[0m\r\n\x1b[0;34m[NTC bpm] bpm_sw_pool_init\x1b[0m\r\n\x1b[0;";
const LOG: &str = "34m[NTC bpm] bpm_init_buf_pool: buf_top_idx:21576\x1b[0m\r\n";
const LOGIN: &str = "\r\nboard login: ";
const STEP: Duration = Duration::from_millis(50);

/// `booted` 之前沒有 shell，主控台只回顯；之後是 getty 與正常的 shell。
fn install_board(dev: &FakeDevice, booted: &Arc<AtomicBool>) {
    let reply = |pattern: &str, booting: fn(&str) -> String, ready: fn(&str) -> String| {
        let booted = booted.clone();
        dev.on_tx_match(
            pattern,
            Box::new(move |line: &[u8]| {
                let line = String::from_utf8_lossy(line).trim_end().to_string();
                let reply = if booted.load(Ordering::SeqCst) { ready(&line) } else { booting(&line) };
                reply.into_bytes()
            }),
        );
    };
    reply("^$", |_| KERNEL.into(), |_| LOGIN.into());
    reply("^sh$", |line| format!("{line}\r\n"), |line| format!("{line}\r\n\r\n# "));
    reply(
        r"__READY__[0-9a-f]+",
        |line| format!("{line}\r\n{LOG}"),
        |line| {
            let marker = &line[line.find("__READY__").expect("READY probe")..];
            format!("{line}\r\n{marker}\r\n# ")
        },
    );
    reply("^root$", |line| format!("{line}\r\n"), |line| format!("{line}\r\nPassword: "));
    reply("^pw-i467$", |_| "\r\n".into(), |_| "\r\n\r\n > ".into());
}

/// 建好 COM0 與板子；`booted` 為初始狀態。
fn build(booted: bool) -> (ServiceRig, FakeDevice, Arc<AtomicBool>) {
    let env = FakeEnv::default();
    {
        let mut vars = env.vars.lock().unwrap_or_else(|e| e.into_inner());
        vars.insert("SW_I467_USER".into(), "root".into());
        vars.insert("SW_I467_PASS".into(), "pw-i467".into());
    }
    let booted = Arc::new(AtomicBool::new(booted));
    let serial = FakeSerialBackend::new();
    let dev = serial.add_device(REAL_A);
    install_board(&dev, &booted);
    let backend: Arc<dyn SerialBackend> = serial;
    let spec = RigSpec {
        yaml: format!(
            "profiles:\n  t:\n    platform: bcm\n    prompt_regex: '(?m)^(?:[ \\t]*|.*[^>#\\s])[>#][ \\t]*$'\n    login_regex: '(?mi)login:\\s*$'\n    password_regex: '(?mi)password:\\s*$'\n    post_login_cmd: sh\n    user_env: SW_I467_USER\n    pass_env: SW_I467_PASS\n    timeout_s: 2.0\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        ),
        devices: vec![(BY_ID_A.to_string(), REAL_A.to_string())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: Vec::new(),
    };
    // 從 1 s 起跑：`last_rx_mono == 0` 表示從未收過 RX。
    let clock = FakeClock::new();
    clock.advance(Duration::from_secs(1));
    let rig = ServiceRig::build_with_env_serial_console_observers_and_clock(
        spec,
        Arc::new(env),
        backend,
        Vec::new(),
        clock,
    );
    (rig, dev, booted)
}

/// 送出一段開機輸出並等它進入視窗，再推進時鐘。
fn push(rig: &ServiceRig, dev: &FakeDevice, text: &str, after: Duration) {
    let rx = rig.mgr.actor_snapshot_for_test(&rig.mgr.session_ids()[0]).expect("COM0 actor").0;
    let base = rx_baseline(&rx);
    dev.push_rx(text.as_bytes());
    wait_reply_published(&rx, &base, text.as_bytes(), "RX 進入視窗");
    rig.clock.advance(after);
}

/// 逐秒推進；每秒讀一次狀態，讓 actor 處理完這一秒。
fn seconds(rig: &ServiceRig, count: usize, mut check: impl FnMut()) {
    for _ in 0..count {
        rig.clock.advance(Duration::from_secs(1));
        rig.session("COM0").expect("COM0");
        check();
    }
}

fn sent_since(dev: &FakeDevice, at: usize) -> String {
    String::from_utf8(dev.tx_since(at)).expect("UTF-8")
}

/// 登入與 READY 確認完整走過一次。
const LOGIN_TX: &str = "\nroot\npw-i467\nsh\necho __READY__";

#[test]
fn i467_boot_log_and_echoed_probe_never_ready_then_login_recovers() {
    let (rig, dev, booted) = build(false);
    rig.wait_state("COM0", "ATTACHED");
    let booting = rig.session("COM0").expect("COM0");
    assert_eq!(booting["last_error"], PyValue::from("READY_PROMPT_TIMEOUT"), "可自動重探的失敗碼");
    assert_eq!(booting["last_ready_at"], PyValue::Null, "開機途中不得曾判 READY");
    let first = sent_since(&dev, 0);
    assert!(first.starts_with("\nsh\necho __READY__") && first.matches('\n').count() == 3, "{first:?}");

    // 開機訊息不停：滿 30 s 後自動重探（BC-33）一次，仍只有回顯，仍不得 READY。
    let sent = dev.tx_len();
    for _ in 0..35 {
        push(&rig, &dev, LOG, Duration::from_secs(1));
    }
    rig.wait_state("COM0", "ATTACHED");
    let again = sent_since(&dev, sent);
    assert!(again.starts_with("\nsh\necho __READY__") && again.matches('\n').count() == 3, "{again:?}");
    assert_eq!(rig.session("COM0").expect("COM0")["last_ready_at"], PyValue::Null, "重探後仍不得判 READY");

    // 開完機：getty 印出登入提示後靜默，自動重探接手登入。
    let sent = dev.tx_len();
    booted.store(true, Ordering::SeqCst);
    push(&rig, &dev, LOGIN, STEP);
    seconds(&rig, 8, || {});
    rig.wait_state("COM0", "READY");
    assert_eq!(rig.session("COM0").expect("COM0")["last_error"], PyValue::Null);
    let login = sent_since(&dev, sent);
    assert!(login.starts_with(LOGIN_TX) && login.matches('\n').count() == 5, "登入後才送 sh 與 probe：{login:?}");
}

/// 問題單的實際路徑：已是 READY 的板子重開，開機途中停頓 3 秒觸發再確認，只有回顯時不得解除「待確認」。
#[test]
fn i467_reboot_of_ready_board_is_not_reconfirmed_by_echo() {
    let (rig, dev, booted) = build(true);
    rig.wait_state("COM0", "READY");
    booted.store(false, Ordering::SeqCst);
    let sent = dev.tx_len();
    push(&rig, &dev, "\r\nU-Boot 2019.07 (Jan 01 2027)\r\nStarting kernel ...\r\n", STEP);
    push(&rig, &dev, KERNEL, STEP);
    seconds(&rig, 30, || {
        let session = rig.session("COM0").expect("COM0");
        assert_eq!(session["ready_reconfirm_pending"], PyValue::Bool(true), "開機途中：{session:?}");
    });
    let booting = sent_since(&dev, sent);
    assert!(booting.contains("\nsh\necho __READY__"), "開機途中確實再確認過：{booting:?}");
    assert!(!booting.contains('\x03'), "開機途中不得送 Ctrl-C：{booting:?}");
    assert_eq!(rig.session("COM0").expect("COM0")["last_error"], PyValue::from("READY_PROMPT_TIMEOUT"));

    let sent = dev.tx_len();
    booted.store(true, Ordering::SeqCst);
    push(&rig, &dev, LOGIN, STEP);
    seconds(&rig, 40, || {});
    rig.wait_state("COM0", "READY");
    assert_eq!(rig.session("COM0").expect("COM0")["ready_reconfirm_pending"], PyValue::Bool(false));
    let login = sent_since(&dev, sent);
    assert!(login.contains(LOGIN_TX), "登入後才確認：{login:?}");
}
