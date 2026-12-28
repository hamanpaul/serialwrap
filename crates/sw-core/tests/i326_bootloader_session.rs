//! issue 326（BC-37）：板子停在 bootloader 時不得判為 READY——session 層的四個入口、之後的恢復與 passthrough。
//!
//! 規則：rulings v053「issue 326」U4、U5、U7（改版 L1～L10；情況表 T1～T17 在 `i326_bootloader_lock.rs`）、U8。
//! 四個入口（首次 attach、`session recover`、自動重探、READY 再確認）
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
use sw_pal::traits::Clock;
use sw_proto::pyjson::{PyDict, PyValue};

const STUCK: &str = "BOOTLOADER_STUCK";

/// 出貨 brcm-template 的 prompt_regex（會命中 U-Boot 的 `=> `）與 post_login_cmd；bootloader 清單同出貨。
const PROFILE: &str = "profiles:\n  b:\n    platform: bcm\n    prompt_regex: '(?m)^(?:[ \\t]*|.*[^>#\\s])[>#][ \\t]*$'\n    login_regex: '(?mi)login:\\s*$'\n    post_login_cmd: sh\n    ready_probe: 'echo __READY__${nonce}'\n    bootloader_prompts: ['^CFE> $', '^=> $', '^BCM\\d+>> $']\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: b, act_no: 1, alias: b+1, device_by_id: /s/by-id/usb-A}\n";

/// 同 [`PROFILE`] 再加帳密：首次 attach 與 recover 走 ensure_ready，失敗以 `Failed` 回報（另一組收斂分支）。
const CRED_PROFILE: &str = "profiles:\n  b:\n    platform: bcm\n    prompt_regex: '(?m)^(?:[ \\t]*|.*[^>#\\s])[>#][ \\t]*$'\n    login_regex: '(?mi)login:\\s*$'\n    password_regex: '(?mi)password:\\s*$'\n    user_env: SW_T_U\n    pass_env: SW_T_P\n    post_login_cmd: sh\n    ready_probe: 'echo __READY__${nonce}'\n    bootloader_prompts: ['^CFE> $', '^=> $', '^BCM\\d+>> $']\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: b, act_no: 1, alias: b+1, device_by_id: /s/by-id/usb-A}\n";

const PASSTHROUGH: &str = "profiles:\n  p:\n    platform: passthrough\n    prompt_regex: '.*'\n    login_regex: '$^'\n    password_regex: '$^'\n    ready_probe: ''\ntargets:\n  - {com: COM0, profile: p, act_no: 1, alias: p+1, device_by_id: /s/by-id/usb-A}\n";

/// 出貨 prpl-template 的 prompt、login 與 bootloader 清單（含大寫的 `^U-Boot> $`）；沒有帳密。
const PRPL: &str = "profiles:\n  p:\n    platform: prpl\n    prompt_regex: '(?m)^root@prplOS:.*# '\n    login_regex: '(?mi)^login:\\s*$'\n    password_regex: '(?mi)^password:\\s*$'\n    ready_probe: 'echo __READY__${nonce}'\n    bootloader_prompts: ['^=> $', '^U-Boot> $']\n    boot_done_regex: 'Please press Enter to activate this console'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: p, act_no: 1, alias: p+1, device_by_id: /s/by-id/usb-A}\n";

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
    assert_stuck_with(d, entry, "^=> $");
}

/// 同 [`assert_stuck_exit`]，命中的樣式由呼叫端指定（例如 `^U-Boot> $`）。
fn assert_stuck_with(d: &PyDict, entry: &str, pattern: &str) {
    assert_eq!(s(d, "state").as_deref(), Some("ATTACHED"), "{entry}：{d:?}");
    assert_eq!(s(d, "last_error").as_deref(), Some(STUCK), "{entry}：{d:?}");
    assert_eq!(
        s(d, "last_error_detail").as_deref(),
        Some(format!("matched_prompt={pattern}").as_str()),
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

/// U5 入口 2（帳密）：recover 走 ensure_ready 的 `Failed(BOOTLOADER_STUCK)`，同一出口、只送一個空行。之後再 recover：
/// 已鎖定而尾行 `=> ` 不像 prompt → 回 BOOTLOADER_STUCK、零 TX（U7 改版 L5）。
///
/// 前置使用帳密未解析的 ATTACHED 終態，補帳密後才 Recover，確保只有手動重探送 TX。舊前置讓首次登入逾時，
/// 同時刻的 Tick 可能先對仍回 `login: ` 的替身啟動自動重探；Recover 加入後，假時鐘不再推進而卡住。
/// 不能直接讓首次 attach 就停在 `=> `：那樣已鎖定，Recover 依 L5 不送出，到不了本格的 `Failed` 重探分支。
///
/// 改壞 `login_finished` 的 `Failed` 重探分支裡的 `converge_bootloader_stuck` 即紅（detail）；改壞
/// `reprobe_existing_bridge` 的 L5 檢查即紅（第二次 recover 多送一個 `\n`）。
#[test]
fn i326_u5_recover_with_credentials_bootloader_stuck() {
    recover_with_credentials_interleaved(None, false);
}

/// 將真正 reader 的 Recover RX 固定發布在指定等待窗口，不注入額外 RX、不推進假時鐘。
fn recover_with_credentials_interleaved(event: Option<sw_core::uart_bridge::CancellableWaitEvent>, raw_first: bool) {
    recover_with_credentials_after_attach(event, raw_first, false);
}

fn recover_with_credentials_after_attach(event: Option<sw_core::uart_bridge::CancellableWaitEvent>, raw_first: bool, late_tick: bool) {
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    let h = ActorRig::new_with_controlled_clock(CRED_PROFILE);
    h.advance(Duration::from_secs(1));
    login_prompt(&h.dev);
    let h = h.attach();
    h.wait_for("帳密未解析終態", |h| s(&h.get_state(), "last_error").as_deref() == Some("CREDENTIALS_UNRESOLVED"));
    let d = h.get_state();
    assert_eq!(s(&d, "state").as_deref(), Some("ATTACHED"), "前置：{d:?}");
    assert_ne!(
        s(&d, "last_error").as_deref(),
        Some(STUCK),
        "前置（未鎖定）：{d:?}"
    );
    if late_tick {
        // 固定最不利順序：初次 LoginFinished 已處理，推進同一秒時留下的 Tick 才抵達。
        h.send_control(sw_core::mailbox::ControlEvent::Tick);
        h.settle("初次登入失敗後的同時刻 Tick");
    }
    assert!(tx(&h).is_empty(), "前置不送 TX，也不啟動自動重探");
    uboot(&h.dev);
    h.set_env("SW_T_U", "root");
    h.set_env("SW_T_P", "s3cret");
    let crossed = Arc::new(AtomicBool::new(false));
    let (before_sleep_tx, before_sleep_rx) = crossbeam_channel::bounded(1);
    let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
    if raw_first {
        h.dev.hold_rx_reads();
        let wake_count = std::sync::atomic::AtomicUsize::new(0);
        h.clock.set_threaded_wait_hook_for_test(Some(Arc::new(move |at| {
            if at == sw_pal::fakes::clock::ThreadedWaitEvent::WakeConsumed
                && wake_count.fetch_add(1, Ordering::SeqCst) == 1
            {
                // 第二次通知已由真正 FakeClock 取走、尚未返回登入迴圈；沒有推進時間。
                before_sleep_tx.send(()).unwrap();
                sw_pal::fakes::settle::stall_recv("i326 等待確認 RX 已分派", &resume_rx)
                    .expect("測試已確認 Recover RX 分派");
            }
        })));
    }
    if let Some(event) = event {
        let (ready_tx, ready_rx) = crossbeam_channel::bounded(1);
        let (release_tx, release_rx) = crossbeam_channel::bounded(1);
        let (published_tx, published_rx) = crossbeam_channel::bounded(1);
        h.rx.set_before_watermark_hook_for_test(Some(Arc::new(move |bytes| {
            assert_eq!(bytes, b"\r\n=> ", "只暫停真實的 Recover 板端回覆");
            ready_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(10)).expect("等待者放行 reader");
        })));
        h.rx.set_after_line_publication_hook_for_test(Some(Arc::new(move || {
            published_tx.send(()).unwrap();
        })));
        let crossed = crossed.clone();
        let dev = h.dev.clone();
        let raw_released = AtomicBool::new(false);
        h.rx.set_cancellable_wait_hook_for_test(Some(Arc::new(move |at| {
            if raw_first && at == event && !raw_released.swap(true, Ordering::SeqCst) {
                // 第一次睡前才讓 reader 讀到 raw RX；文字發布仍停在 watermark 鉤子。
                dev.release_rx_reads();
                ready_rx.recv_timeout(Duration::from_secs(10)).expect("raw 活動已喚醒等待者");
                return;
            }
            if at == event && !crossed.swap(true, Ordering::SeqCst) {
                if !raw_first {
                    ready_rx.recv_timeout(Duration::from_secs(10)).expect("reader 已取得回覆");
                }
                release_tx.send(()).unwrap();
                published_rx.recv_timeout(Duration::from_secs(10)).expect("回覆已發布到視窗");
            }
        })));
    }
    let before = tx(&h).len();
    let before_sleeps = h.clock.sleeps.lock().unwrap().len();
    let before_data = h.actor_probe().data_items();
    let at_ns = h.clock.mono_ns();
    let request = SessionRequest::Recover { timeout_s: 2.0, force: false };
    let reply = if raw_first {
        let reply = h.request_async(request);
        before_sleep_rx.recv_timeout(Duration::from_secs(10)).expect("第二次 Clock 等待已取走文字發布通知");
        // 登入工作被刻意停住（T3）；等待其餘 reader／actor 靜止，不以 RPC 輪詢增加事件。
        h.clock.settle("i326 第二次喚醒後等待 RX dispatch");
        assert_eq!(h.actor_probe().data_items(), before_data + 1, "Recover RX 已分派");
        assert!(reply.is_empty(), "仍停在第二次 Clock 等待返回前，流程尚未結束");
        assert_eq!(h.clock.sleeps.lock().unwrap().len() - before_sleeps, 2, "Recover 已多等兩次");
        eprintln!("雙喚醒交錯：clock_ns={}；fake_sleeps={}（Recover 前={}）；data_items={}；op_finished={}；Control={}；last_rx_dispatched={:?}",
            h.clock.mono_ns(), h.clock.sleeps.lock().unwrap().len(), before_sleeps, h.actor_probe().data_items(),
            h.actor_probe().op_finished_count(), h.actor_probe().entries("Control").len(), h.actor_probe().last_rx_dispatched());
        resume_tx.send(()).unwrap();
        reply.recv_timeout(Duration::from_secs(10)).expect("既存喚醒讓 Recover 結束").unwrap()
    } else {
        h.request(request)
    };
    h.rx.set_cancellable_wait_hook_for_test(None);
    h.rx.set_before_watermark_hook_for_test(None);
    h.rx.set_after_line_publication_hook_for_test(None);
    h.clock.set_threaded_wait_hook_for_test(None);
    if let Some(event) = event {
        assert!(crossed.load(Ordering::SeqCst), "指定交錯確實發生：{event:?}");
        assert_eq!(h.clock.mono_ns(), at_ns, "Recover 不依賴推進假時鐘");
        assert_eq!(h.actor_probe().data_items(), before_data + 1, "Recover RX 已分派");
        let extra_sleeps = h.clock.sleeps.lock().unwrap().len() - before_sleeps;
        assert_eq!(extra_sleeps, if raw_first { 2 } else { usize::from(event == sw_core::uart_bridge::CancellableWaitEvent::BeforeSleep) },
            "只有睡前重驗之後的交錯會進入一次 Clock 等待，且立刻被既存喚醒喚回");
    }
    assert_eq!(s(&reply, "last_error").as_deref(), Some(STUCK), "{reply:?}");
    assert_stuck_exit(&h.get_state(), "session recover（帳密）");
    assert_eq!(&tx(&h)[before..], ["\n"], "recover 只送一個空行");
    let before = tx(&h).len();
    let reply = h.request(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert_eq!(s(&reply, "last_error").as_deref(), Some(STUCK), "{reply:?}");
    assert_stuck_exit(&h.get_state(), "鎖定中再 recover");
    assert_eq!(&tx(&h)[before..], Vec::<String>::new(), "L5：鎖定中零 TX");
}

/// 初次登入完成與同時刻 Tick 的先後不得讓 Recover 等到未被推進的假時鐘。
#[test]
fn i326_recover_with_credentials_after_initial_login_tick() {
    recover_with_credentials_after_attach(None, false, true);
}

/// 固定原始卡住的順序與計數：Tick 先以舊 login 回覆啟動 auto run，Recover 再加入。
/// 切換未來的回覆不會改寫已收到的 RX；真正發布 bootloader 提示後，不推進時鐘即可結束。
#[test]
fn i326_recover_joins_auto_probe_with_old_login_reply() {
    use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
    use sw_core::uart_bridge::CancellableWaitEvent;
    use sw_pal::fakes::{clock::ThreadedWaitEvent, settle::stall_recv};

    let h = cred_rig();
    login_prompt(&h.dev);
    let (published_tx, published_rx) = crossbeam_channel::bounded(1);
    h.rx.set_after_line_publication_hook_for_test(Some(Arc::new(move || {
        published_tx.send(()).unwrap();
    })));
    let first_tx = AtomicBool::new(true);
    h.dev.on_os_submit_after_write(Box::new(move || {
        if first_tx.swap(false, Ordering::SeqCst) {
            published_rx.recv_timeout(Duration::from_secs(10)).expect("初次提示先發布再返回 TX");
        }
    }));
    let (expired_tx, expired_rx) = crossbeam_channel::bounded(1);
    let (finish_tx, finish_rx) = crossbeam_channel::bounded(1);
    let clock = h.clock.clone();
    let paused = AtomicBool::new(false);
    h.rx.set_cancellable_wait_hook_for_test(Some(Arc::new(move |at| {
        if at == CancellableWaitEvent::Judged(false) && clock.mono_ns() == 7_000_000_000
            && !paused.swap(true, Ordering::SeqCst)
        {
            expired_tx.send(()).unwrap();
            stall_recv("初次登入到期，先處理當秒自動 Tick", &finish_rx).unwrap();
        }
    })));
    let (initial_sleep_tx, initial_sleep_rx) = crossbeam_channel::bounded(1);
    let (initial_wake_tx, initial_wake_rx) = crossbeam_channel::bounded(1);
    let clock = h.clock.clone();
    h.clock.set_threaded_wait_hook_for_test(Some(Arc::new(move |at| {
        if at == ThreadedWaitEvent::BeforeSelect {
            initial_sleep_tx.send(clock.mono_ns()).unwrap();
            stall_recv("初次登入每秒確實進入假等待才推進", &initial_wake_rx).unwrap();
        }
    })));
    let h = h.attach();
    // 舊回覆的 raw 與文字各喚醒一次；第二次若晚於進入等待，會在同一秒重新等待一次。時鐘沒有前進，只放行並計數。
    let mut rewaits = 0;
    for second in 1..=6 {
        let target = second * 1_000_000_000;
        loop {
            let at = initial_sleep_rx.recv_timeout(Duration::from_secs(10)).expect("初次登入等待");
            initial_wake_tx.send(()).unwrap();
            if at == target {
                break;
            }
            assert_eq!(at, target - 1_000_000_000, "重複等待只會停在前一秒");
            rewaits += 1;
        }
        h.settle("初次登入已進入 Clock Select");
        if second < 6 {
            h.advance(Duration::from_secs(1));
        }
    }
    // 最後一秒暫不投遞 advance 的顯式 Tick，讓它固定晚於 LoginFinished。
    h.clock.advance(Duration::from_secs(1));
    expired_rx.recv_timeout(Duration::from_secs(10)).expect("初次登入到期但尚未完成");
    h.settle("初次登入仍在途，處理自動 Tick");
    finish_tx.send(()).unwrap();
    h.wait_for("初次登入已失敗", |h| s(&h.get_state(), "state").as_deref() == Some("ATTACHED"));
    h.rx.set_cancellable_wait_hook_for_test(None);
    h.rx.set_after_line_publication_hook_for_test(None);
    h.clock.set_threaded_wait_hook_for_test(None);
    h.dev.on_os_submit_after_write(Box::new(|| {}));
    assert_eq!(s(&h.get_state(), "last_error").as_deref(), Some("BCM_PROMPT_TIMEOUT"));
    assert_eq!(h.clock.sleeps.lock().unwrap().len(), 6 + rewaits, "初次三段等待各推進兩秒");
    assert_eq!(h.actor_probe().data_items(), 1);
    assert_eq!(h.actor_probe().entries("Control").len(), 5);

    h.dev.hold_rx_reads();
    let (sleep_tx, sleep_rx) = crossbeam_channel::bounded(1);
    let (wake_tx, wake_rx) = crossbeam_channel::bounded(1);
    let paused = AtomicBool::new(false);
    h.clock.set_threaded_wait_hook_for_test(Some(Arc::new(move |at| {
        if at == ThreadedWaitEvent::BeforeSelect && !paused.swap(true, Ordering::SeqCst) {
            sleep_tx.send(()).unwrap();
            stall_recv("auto probe 已開始等候，先合併 raw 與文字通知", &wake_rx).unwrap();
        }
    })));
    // 首次失敗後的一秒重試期限到達才啟動；只推進時鐘，讓 actor 自己檢查期限。
    // 另送 Tick 會與它競爭：actor 先醒就多算一次。
    h.settle("首次重探期限之前");
    h.clock.advance(Duration::from_secs(1));
    sleep_rx.recv_timeout(Duration::from_secs(10)).expect("首次重探期限啟動 auto probe");
    h.dev.release_rx_reads();
    h.settle("舊 login 回覆的 raw、文字與 actor RX 都已發布");
    wake_tx.send(()).unwrap();
    h.settle("auto probe 已看見 login，仍等 shell prompt");
    h.clock.set_threaded_wait_hook_for_test(None);
    uboot(&h.dev);
    let reply = h.request_async(SessionRequest::Recover { timeout_s: 2.0, force: false });
    h.settle("Recover 加入尚未結束的 auto probe");
    assert!(reply.is_empty(), "Recover 正確等待同一 bridge 的 auto run");
    assert_eq!(h.clock.mono_ns(), 8_000_000_000);
    assert_eq!(h.clock.sleeps.lock().unwrap().len(), 8 + rewaits, "舊回覆喚醒後仍須等待 prompt，多兩次假等待");
    assert_eq!(h.actor_probe().data_items(), 2);
    assert_eq!(h.actor_probe().op_finished_count(), 0);
    assert_eq!(h.actor_probe().last_rx_dispatched(), Some((1, 2)));
    assert_eq!(h.actor_probe().entries("Control").len(), 6);
    // 初次登入的明送 Tick 與到期檢查共六次，重試期限到達時 actor 自行檢查一次。
    assert_eq!(h.actor_probe().entries("Tick").len(), 7);
    assert_eq!(h.rx.tail(512), "\r\nlogin: ", "第二筆 RX 不是 bootloader 提示");
    eprintln!("固定原始卡住：{}；rx_tail={:?}", h.progress_diag("Recover"), h.rx.tail(512));

    h.inject_rx(b"\r\n=> ");
    let result = reply.recv_timeout(Duration::from_secs(10)).expect("真正提示喚醒既有等待").unwrap();
    assert_eq!(s(&result, "last_error").as_deref(), Some(STUCK));
    assert_stuck_exit(&h.get_state(), "auto probe 收到真正 bootloader 提示");
    assert_eq!(h.clock.mono_ns(), 8_000_000_000, "流程完成沒有推進假時鐘");
    assert_eq!(tx(&h), ["\n", "root\n", "\n"], "Recover 等待既有 run，鎖定後沒有再送 TX");
}

#[test]
fn i326_recover_rx_after_login_snapshot() {
    recover_with_credentials_interleaved(Some(sw_core::uart_bridge::CancellableWaitEvent::Snapshot), false);
}

#[test]
fn i326_recover_rx_after_login_judge() {
    recover_with_credentials_interleaved(Some(sw_core::uart_bridge::CancellableWaitEvent::Judged(false)), false);
}

#[test]
fn i326_recover_rx_after_login_wake_drain() {
    recover_with_credentials_interleaved(Some(sw_core::uart_bridge::CancellableWaitEvent::WakeDrained), false);
}

#[test]
fn i326_recover_rx_before_login_clock_wait() {
    recover_with_credentials_interleaved(Some(sw_core::uart_bridge::CancellableWaitEvent::BeforeSleep), false);
}

/// raw 活動與文字發布分開：兩次 Clock 等待且 Recover RX 已分派時，既存喚醒仍須完成 Recover。
#[test]
fn i326_recover_rx_raw_then_publication_wakes_twice() {
    recover_with_credentials_interleaved(Some(sw_core::uart_bridge::CancellableWaitEvent::BeforeSleep), true);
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

/// U7 改版 L3 (a)：之後出現 kernel 開機訊息（`Starting kernel`）→ 解除並重新開始確認，板子已在 shell 時自動回到 READY。
/// 尾行只有 `# `（沒有 `名稱@名稱`）不是證據，這一格靠的是 kernel 訊息。
#[test]
fn i326_u7_kernel_message_restarts_confirmation() {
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

/// U7 改版 L3：開機 banner 不是解除證據（取代第一版 U7「收到 banner 即重新開始確認」）。banner arm quiet 之後 quiet
/// 期滿，鎖定仍在：`last_error` 維持 BOOTLOADER_STUCK、零 TX。
///
/// 改壞 `bootloader_exit_evidence`（把 banner 當成證據，例如把 `detect_boot_banner` 併入判斷）即紅：解除後 quiet 期滿的
/// 自動重探送出 `\n`。
#[test]
fn i326_u7_boot_banner_keeps_lock_no_tx() {
    let h = rig();
    uboot(&h.dev);
    let h = h.attach();
    assert_stuck_exit(&not_attaching(&h), "首次 attach");
    let before = tx(&h).len();
    shell(&h.dev);
    h.inject_rx_reader_processed(BANNER);
    h.wait_for("banner 已 arm quiet", |h| {
        h.get_state()
            .get("boot_quiet_remaining_s")
            .is_some_and(|v| !v.is_null())
    });
    assert_eq!(
        s(&h.get_state(), "last_error").as_deref(),
        Some(STUCK),
        "banner 不解除"
    );
    h.advance(Duration::from_secs(185));
    assert_eq!(&tx(&h)[before..], Vec::<String>::new(), "鎖定中零 TX");
    assert_eq!(
        s(&h.get_state(), "last_error").as_deref(),
        Some(STUCK),
        "quiet 期滿之後仍鎖定"
    );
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

/// 假 U-Boot（prompt 為大寫 `U-Boot> `，prpl 出貨清單有這一項）：空 Enter 回 `U-Boot> `。
fn uboot_upper(dev: &FakeDevice) {
    dev.clear_replies();
    dev.on_tx_match("^$", Box::new(|_| b"\r\nU-Boot> ".to_vec()));
}

/// prpl 出貨 prompt 的正常 shell（`root@prplOS:~# `）。
fn prpl_shell(dev: &FakeDevice) {
    dev.clear_replies();
    dev.on_tx_match("^$", Box::new(|_| b"\r\nroot@prplOS:~# ".to_vec()));
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let echo = String::from_utf8_lossy(line).trim_end().to_string();
            format!("{echo}\r\n{}\r\nroot@prplOS:~# ", marker(line)).into_bytes()
        }),
    );
}

/// U5 入口 1（`U-Boot> `）：probe 的回應 `U-Boot> ` 本身含開機 banner 字樣 `U-Boot`，一到就 arm quiet、撤銷這次
/// probe；尾行是 bootloader 尾行，仍立即走同一出口——不改記 PROMPT_UNAVAILABLE，quiet 期滿後也不自動再送空 Enter（U1、
/// U7）。本輪寫 C 格的前置時發現：登入狀態機層的矩陣（`i326_bootloader_login.rs`）沒有 quiet，看不到這條路徑。
///
/// 改壞 `bootloader_abort_as_stuck`（撤銷且尾行是 bootloader 尾行時改判 BOOTLOADER_STUCK）即紅：停在
/// PROMPT_UNAVAILABLE，180 s 後多送一個 `\n`。
#[test]
fn i326_u5_first_attach_uboot_prompt_revoked_by_own_banner_text() {
    let h = ActorRig::new_with_controlled_clock(PRPL);
    h.advance(Duration::from_secs(1));
    uboot_upper(&h.dev);
    let h = h.attach();
    assert_stuck_with(
        &not_attaching(&h),
        "首次 attach（`U-Boot> `）",
        "^U-Boot> $",
    );
    h.advance(Duration::from_secs(200));
    assert_eq!(tx(&h), ["\n"], "U2／U7：只送過第一個 probe 的空行");
    assert_stuck_with(&h.get_state(), "quiet 期滿之後", "^U-Boot> $");
}

/// U5 入口 2（`U-Boot> `）：`session recover` 的 probe 同樣被回應裡的 `U-Boot` 字樣撤銷，仍走同一出口。
///
/// 改壞同一處即紅（recover 回 PROMPT_UNAVAILABLE）。
#[test]
fn i326_u5_recover_uboot_prompt_revoked_by_own_banner_text() {
    let h = ActorRig::new_with_controlled_clock(PRPL);
    h.advance(Duration::from_secs(1));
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
    uboot_upper(&h.dev);
    let before = tx(&h).len();
    let reply = h.request(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    assert_eq!(s(&reply, "last_error").as_deref(), Some(STUCK), "{reply:?}");
    assert_stuck_with(
        &h.get_state(),
        "session recover（`U-Boot> `）",
        "^U-Boot> $",
    );
    h.advance(Duration::from_secs(200));
    assert_eq!(
        &tx(&h)[before..],
        ["\n"],
        "recover 只送一個空行，之後不自動再送"
    );
}

/// reboot 恢復（`U-Boot> `）：板子重開後停在 `U-Boot> `，恢復迴圈的 probe 被回應裡的 `U-Boot` 字樣撤銷；仍走同一出口，
/// 不繼續送空行等到恢復逾時。
///
/// 改壞 `reboot_login_finished` 裡的 `bootloader_abort_as_stuck` 即紅（以 RECOVERY_TIMEOUT 之類結束，或多送空行）。
#[test]
fn i326_u5_reboot_recovery_uboot_prompt_revoked_by_own_banner_text() {
    // 恢復迴圈起跑時還沒看到 prompt（倒數行結束）：probe 送出一個空行，回應才帶出 `U-Boot> `。
    reboot_recovery_at_uboot_prompt(b"Hit any key to stop autoboot:  0 \r\n", &["\n"]);
}

/// issue 325（BC-38 R12）：恢復迴圈起跑時尾行已是 `U-Boot> ` → 不送空行（U-Boot 會重跑上一個命令），直接走同一出口。
#[test]
fn i325_r12_reboot_recovery_uboot_prompt_already_shown_zero_tx() {
    reboot_recovery_at_uboot_prompt(b"Hit any key to stop autoboot:  0 \r\nU-Boot> ", &[]);
}

fn reboot_recovery_at_uboot_prompt(after_banner: &[u8], expected_tx: &[&str]) {
    let h = ActorRig::new_with_controlled_clock(PRPL);
    h.advance(Duration::from_secs(1));
    prpl_shell(&h.dev);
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
    uboot_upper(&h.dev);
    let before = tx(&h).len();
    h.inject_rx_reader_processed(BANNER);
    h.inject_rx_reader_processed(after_banner);
    let mut waited = 0;
    while s(&h.get_state(), "state").as_deref() == Some("RECOVERING") {
        assert!(waited < 300, "reboot 恢復未在上限內結束");
        h.advance(Duration::from_secs(1));
        waited += 1;
    }
    assert_stuck_with(
        &h.get_state(),
        &format!("reboot 恢復（`U-Boot> `，{waited} s）"),
        "^U-Boot> $",
    );
    assert_eq!(&tx(&h)[before..], expected_tx, "到收斂為止的 TX");
    h.advance(Duration::from_secs(200));
    assert_eq!(
        &tx(&h)[before..],
        expected_tx,
        "BOOTLOADER_STUCK 之後不得再送空行（U7）"
    );
}

/// U7 改版（審查 V053-cdda083-1）的共用流程：首次 attach 停在 bootloader 之後，依序注入 U-Boot 自己的輸出——第一版 U7
/// 會被這些輸出解除（尾行像 prompt，或含 `U-Boot` 字樣而 arm quiet）。改版後都不是 L3 的解除證據：每塊處理完 `last_error`
/// 仍是 BOOTLOADER_STUCK，推進 `wait_s` 秒零 TX（U-Boot 的空 Enter 會重複上一個命令）。
fn lock_holds_through_bootloader_output(
    profile: &str,
    board: fn(&FakeDevice),
    pattern: &str,
    chunks: &[&[u8]],
    wait_s: u64,
    entry: &str,
) {
    let h = ActorRig::new_with_controlled_clock(profile);
    h.advance(Duration::from_secs(1));
    board(&h.dev);
    let h = h.attach();
    assert_stuck_with(&not_attaching(&h), &format!("{entry}：前置"), pattern);
    let before = tx(&h).len();
    for (i, chunk) in chunks.iter().enumerate() {
        h.inject_rx_reader_processed(chunk);
        h.settle("RX 已處理");
        assert_eq!(
            s(&h.get_state(), "last_error").as_deref(),
            Some(STUCK),
            "{entry}：第 {i} 塊之後不得解除"
        );
        h.advance(Duration::from_secs(1));
    }
    h.advance(Duration::from_secs(wait_s));
    assert_eq!(
        &tx(&h)[before..],
        Vec::<String>::new(),
        "{entry}：鎖定中不得送任何 TX"
    );
    assert_stuck_with(&h.get_state(), entry, pattern);
}

/// U7 改版：tftp 進度輸出切在 `\t #`（brcm 的 prompt_regex 命中這一行，但沒有 `名稱@名稱`）→ 不解除；傳完回到 `=> `，
/// 零 TX。
///
/// 改壞 `bootloader_exit_evidence` 的 (c)（拿掉 `has_user_at_host` 條件）即紅：第 0 塊之後解除。
#[test]
fn i326_u7_lock_holds_on_progress_line_then_prompt_no_tx() {
    lock_holds_through_bootloader_output(
        PROFILE,
        uboot,
        "^=> $",
        &[
            b"tftpboot 0x1000000 openwrt.itb\r\nUsing ethernet@1e100000 device\r\nTFTP from server 192.168.1.10; our IP address is 192.168.1.1\r\nFilename 'openwrt.itb'.\r\nLoad address: 0x1000000\r\nLoading: #################################################################\r\n\t #",
            b"################\r\n\t 1.2 MiB/s\r\ndone\r\nBytes transferred = 5242880 (500000 hex)\r\n=> ",
        ],
        70,
        "tftp 進度切在 `\\t #`",
    );
}

/// U7 改版：`help gpio` 的用法行切在 `<pin>\r\n`（以 `>` 結尾，brcm 的 prompt_regex 命中，但沒有 `名稱@名稱`）→ 不解除；
/// 之後回到 `=> `，零 TX。
///
/// 改壞同一處（拿掉 `has_user_at_host` 條件）即紅。
#[test]
fn i326_u7_lock_holds_on_usage_line_then_prompt_no_tx() {
    lock_holds_through_bootloader_output(
        PROFILE,
        uboot,
        "^=> $",
        &[
            b"help gpio\r\ngpio - query and control gpio pins\r\n\r\nUsage:\r\ngpio <input|set|clear|toggle> <pin>\r\n",
            b"    - input/set/clear/toggle the specified pin\r\n=> ",
        ],
        70,
        "用法行切在 `<pin>`",
    );
}

/// U7 改版：prpl 清單的 `U-Boot> `，human 按一次 Enter 的 prompt 重畫含 `U-Boot` 字樣、會 arm quiet，但不是解除證據；
/// quiet 期滿後仍鎖定，零 TX。
///
/// 改壞 `rx_chunk` 的鎖定判斷（quiet arm 也解除，第一版 U7 的條件）即紅。
#[test]
fn i326_u7_lock_holds_on_uboot_prompt_redraw_no_tx() {
    lock_holds_through_bootloader_output(
        PRPL,
        uboot_upper,
        "^U-Boot> $",
        &[b"\r\nU-Boot> "],
        260,
        "`U-Boot> ` 重畫",
    );
}

/// U7 改版：`printenv ver` 的輸出含 `U-Boot` 字樣（arm quiet）→ 不解除；quiet 期滿後仍鎖定，零 TX。
///
/// 改壞 `rx_chunk` 的鎖定判斷（quiet arm 也解除）即紅。
#[test]
fn i326_u7_lock_holds_on_printenv_uboot_text_no_tx() {
    lock_holds_through_bootloader_output(
        PROFILE,
        uboot,
        "^=> $",
        &[b"printenv ver\r\nver=U-Boot 2024.04 (Nov 19 2026 - 10:00:00 +0800)\r\n=> "],
        260,
        "`printenv ver`",
    );
}

/// U7 改版：自動重探入口（不是 `converge_bootloader_stuck` 直接設的 STUCK，而是既有 `finish_probe` 的 bootloader 證據
/// 分支）停在 `U-Boot> ` 之後同樣鎖定：`U-Boot> ` 重畫不解除、零 TX；之後 kernel 訊息解除、開到 shell 回到 READY。
///
/// 改壞 `finish_auto_reprobe_with_match` 在 `finish_probe` 判為 BOOTLOADER_STUCK 時的 `converge_bootloader_stuck` 即紅
/// （沒有建立鎖定：kernel 訊息不解除，一直停在 BOOTLOADER_STUCK）。
#[test]
fn i326_u7_lock_after_auto_reprobe_stuck_then_kernel_ready() {
    let h = ActorRig::new_with_controlled_clock(PRPL);
    h.advance(Duration::from_secs(1));
    // 板子不回應：初次 probe 逾時 → PROMPT_UNAVAILABLE（可自動重探）。
    let h = h.attach();
    h.wait_for("probe 已送出", |h| !h.wal_tx_payloads().is_empty());
    uboot_upper(&h.dev);
    for _ in 0..40 {
        h.advance(Duration::from_secs(1));
        if s(&h.get_state(), "last_error").as_deref() == Some(STUCK) {
            break;
        }
    }
    assert_stuck_with(&h.get_state(), "自動重探停在 `U-Boot> `", "^U-Boot> $");
    let before = tx(&h).len();
    h.inject_rx_reader_processed(b"\r\nU-Boot> ");
    h.settle("重畫已處理");
    assert_eq!(
        s(&h.get_state(), "last_error").as_deref(),
        Some(STUCK),
        "重畫不解除"
    );
    h.advance(Duration::from_secs(260));
    assert_eq!(
        &tx(&h)[before..],
        Vec::<String>::new(),
        "鎖定中不得送任何 TX"
    );
    assert_stuck_with(&h.get_state(), "quiet 期滿之後", "^U-Boot> $");
    prpl_shell(&h.dev);
    h.inject_rx_reader_processed(
        b"boot\r\nStarting kernel ...\r\n\r\nBusyBox v1.36\r\nroot@prplOS:~# ",
    );
    for _ in 0..20 {
        h.advance(Duration::from_secs(1));
        if s(&h.get_state(), "state").as_deref() == Some("READY") {
            break;
        }
    }
    let d = h.get_state();
    assert_eq!(
        s(&d, "state").as_deref(),
        Some("READY"),
        "kernel 訊息解除後開到 shell：{d:?}"
    );
}

/// U7 改版護欄（審查第 3 點）：鎖定中 U-Boot 自己的輸出（`printenv ver`）不解除；之後板子真的開機到 shell，kernel 訊息
/// 解除鎖定、自動回到 READY——送出前的尾行檢查只在尾行是 bootloader 尾行時擋下，不會把板子鎖在 BOOTLOADER_STUCK。
///
/// 改壞 `reprobe_tick` 送出前檢查裡的 `bootloader_evidence().is_some()` 條件（拿掉、`ATTACHED` 一律收斂）即紅。
#[test]
fn i326_u7_boot_to_shell_after_uboot_output_ready() {
    let h = rig();
    uboot(&h.dev);
    let h = h.attach();
    assert_stuck_exit(&not_attaching(&h), "首次 attach");
    h.inject_rx_reader_processed(
        b"printenv ver\r\nver=U-Boot 2024.04 (Nov 19 2026 - 10:00:00 +0800)\r\n=> ",
    );
    h.settle("printenv 已處理");
    h.advance(Duration::from_secs(260));
    assert_stuck_exit(&h.get_state(), "鎖定不變");
    let before = tx(&h).len();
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
    assert_eq!(
        tx(&h)[before..].first().map(String::as_str),
        Some("\n"),
        "重新確認先送一個空行"
    );
}

/// READY 後板子重開並停在 `=> `：t0 注入 banner 與 `=> `；t0+170 s 再來一段含 `U-Boot` 字樣的輸出（重新 arm quiet
/// 到 t0+350 s，但不延長 t0+300 s 的再確認期限，#162），所以期限到時再確認的 probe 還被 quiet 擋著、沒有跑過。
fn ready_then_reboot_to_bootloader_with_rearm() -> ActorRig {
    let h = rig();
    shell(&h.dev);
    let h = h.attach();
    h.wait_state("READY");
    uboot(&h.dev);
    h.inject_rx_reader_processed(BANNER);
    h.inject_rx_reader_processed(b"Hit any key to stop autoboot:  0 \r\n=> ");
    h.wait_for("banner 已 arm quiet、READY 再確認待辦", |h| {
        let d = h.get_state();
        d.get("ready_reconfirm_pending") == Some(&PyValue::Bool(true))
            && h.rx.snapshot_from(0).text.ends_with("=> ")
    });
    h.advance(Duration::from_secs(170));
    h.inject_rx_reader_processed(
        b"version\r\nU-Boot 2024.04 (Nov 19 2026 - 10:00:00 +0800)\r\n\r\naarch64-linux-gcc 12.2\r\n=> ",
    );
    h.settle("重新 arm quiet");
    let d = h.get_state();
    assert_eq!(s(&d, "state").as_deref(), Some("READY"), "前置：{d:?}");
    assert_eq!(
        d.get("ready_reconfirm_pending"),
        Some(&PyValue::Bool(true)),
        "前置：{d:?}"
    );
    h
}

/// U5 入口 4（審查 V053-cdda083-2）：READY 再確認以期限結束（不是在 quiet 期滿後的確認點）時尾行是 bootloader 尾行 →
/// 同一出口，不維持 READY、零 TX。
///
/// 改壞 `tick` 在 `expire_reconfirm` 之後的 READY 再確認失敗收斂即紅（停在 READY、ready_reconfirm_failed=true）。
#[test]
fn i326_u5_ready_reconfirm_deadline_bootloader_stuck() {
    let h = ready_then_reboot_to_bootloader_with_rearm();
    let before = tx(&h).len();
    // t0+171 s → t0+301 s：越過再確認期限，quiet（到 t0+350 s）仍擋著 probe。
    h.advance(Duration::from_secs(131));
    assert_stuck_exit(&h.get_state(), "READY 再確認以期限結束");
    h.advance(Duration::from_secs(60));
    assert_eq!(
        &tx(&h)[before..],
        Vec::<String>::new(),
        "尾行是 `=> `：不送任何 TX"
    );
    assert_stuck_exit(&h.get_state(), "quiet 期滿之後");
}

/// U5 入口 4：期限先由 agent submit 的 gate 判定（只推進時鐘、不送 tick，submit 先看到期限），下一個 tick 仍收斂到
/// 同一出口；收斂不依賴是哪個地點先把再確認翻成失敗。
///
/// 改壞同一處收斂即紅；把收斂改成只在 `expire_reconfirm` 回報「本次翻轉」時才做也會紅（翻轉已被 submit 用掉）。
#[test]
fn i326_u5_ready_reconfirm_flipped_by_submit_then_tick_converges() {
    let h = ready_then_reboot_to_bootloader_with_rearm();
    let before = tx(&h).len();
    h.settle("越過期限之前");
    h.clock.advance(Duration::from_secs(131));
    let reply = h.request(SessionRequest::Submit(agent_submit("ls")));
    assert_eq!(reply.get("ok"), Some(&PyValue::Bool(false)), "{reply:?}");
    h.advance(Duration::from_secs(1));
    assert_stuck_exit(&h.get_state(), "submit 先翻轉、tick 收斂");
    h.advance(Duration::from_secs(60));
    assert_eq!(
        &tx(&h)[before..],
        Vec::<String>::new(),
        "尾行是 `=> `：不送任何 TX（agent 的 ls 也不得送出）"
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
