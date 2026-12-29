//! issue 361 R361-4（情況表 E9）：prompt 與 log 在同一次發布、同一行（D1 的已知限制）使第一次登入失敗，之後 log 一直
//! 不停；`T_busy` 到期後 daemon 自動重探，不需人工 RPC 就回到 READY。
//! 另驗證命中來源的 debug 輸出（D7 b）。
//! 路徑：真 `Service`／`SessionManager`／actor／RX reader，配 FakeDevice 與 FakeClock；測試只送唯讀的 `session.get_state`。
#![cfg(feature = "test-fakes")]

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use support::*;
use sw_pal::fakes::clock::FakeClock;
use sw_pal::fakes::env::FakeEnv;
use sw_pal::fakes::serial::{FakeDevice, FakeSerialBackend};
use sw_pal::traits::{Clock, SerialBackend};
use sw_proto::pycompat::a2b_base64_lenient;
use sw_proto::pyjson::PyValue;

const LOG: &str = "[    5.0] eth0: link up\r\n";
const STEP: Duration = Duration::from_millis(50);
/// `T_busy`：`timeout_s` 為 2 s，取下限 30 s。
const T_BUSY_NS: u64 = 30_000_000_000;

/// 第一次被問 `\n` 時 prompt 與 log 同一次發布、同一行；之後回乾淨的 prompt。
fn install_replies(dev: &FakeDevice) {
    let asked = AtomicUsize::new(0);
    dev.on_tx_match(
        "^$",
        Box::new(move |_| {
            if asked.fetch_add(1, Ordering::SeqCst) == 0 {
                format!("\r\nroot@t:~# {LOG}").into_bytes()
            } else {
                b"\r\nroot@t:~# ".to_vec()
            }
        }),
    );
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let line = String::from_utf8_lossy(line).trim_end().to_string();
            let marker = &line[line.find("__READY__").expect("READY probe")..];
            format!("{line}\r\n{marker}\r\nroot@t:~# ").into_bytes()
        }),
    );
}

const PROBE_PROFILE: &str = "prompt_regex: '(?m)^root@t:~# $'\n    timeout_s: 2.0";
const LOGIN_PROFILE: &str = "prompt_regex: '(?m)^root@t:~# $'\n    login_regex: '(?mi)^login:\\s*$'\n    password_regex: '(?mi)^password:\\s*$'\n    user_env: SW_I361_USER\n    pass_env: SW_I361_PASS\n    timeout_s: 2.0";

fn rig(env: FakeEnv, install: fn(&FakeDevice)) -> (ServiceRig, FakeDevice) {
    rig_with_profile(PROBE_PROFILE, env, install)
}

fn rig_with_profile(
    profile: &str,
    env: FakeEnv,
    install: fn(&FakeDevice),
) -> (ServiceRig, FakeDevice) {
    let serial = FakeSerialBackend::new();
    let dev = serial.add_device(REAL_A);
    install(&dev);
    let backend: Arc<dyn SerialBackend> = serial;
    let spec = RigSpec {
        yaml: format!(
            "profiles:\n  t:\n    platform: shell\n    {profile}\ntargets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
        ),
        devices: vec![(BY_ID_A.to_string(), REAL_A.to_string())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: Vec::new(),
    };
    // 時鐘從 1 s 起跑：session 以 `last_rx_mono == 0` 表示「從未收過 RX」，從 0 起跑時第一次回應的 RX 也記成 0，
    // 靜默閘會當成沒有 RX 而放行，第一次登入失敗後的下一個 Tick 就立刻重探（正式環境的單調時鐘不會是 0）。
    let clock = FakeClock::new();
    clock.advance(Duration::from_secs(1));
    let rig = ServiceRig::build_with_env_serial_console_observers_and_clock(
        spec,
        Arc::new(env),
        backend,
        Vec::new(),
        clock,
    );
    (rig, dev)
}

/// 送一行 log，等 actor 處理完這一行，再推進 50 ms。先送再推進：重探由推進時鐘後的 Tick 發起，這一行 log 因此不會
/// 和假裝置對重探的回應落在同一次讀取。
fn push_log(rig: &ServiceRig, dev: &FakeDevice) {
    let rx = rig
        .mgr
        .actor_snapshot_for_test(&rig.mgr.session_ids()[0])
        .expect("COM0 actor")
        .0;
    let base = rx_baseline(&rx);
    let want = base.total_bytes + LOG.len() as u64;
    dev.push_rx(LOG.as_bytes());
    wait_reply_published(&rx, &base, LOG.as_bytes(), "log 進入 RX 視窗");
    wait_until_within("log 已計數", Duration::from_secs(30), || rx.total_bytes() >= want);
    assert!(
        rig.mgr
            .wait_for_rx_dispatch_for_test("COM0", Duration::from_secs(10)),
        "actor 須處理完這一行 log"
    );
    rig.clock.advance(STEP);
}

/// 已規劃重探（`next_reprobe_at` 有值）。連續讀兩次：第二次一定晚於推進時鐘後的那個 Tick。
fn reprobe_planned(rig: &ServiceRig) -> bool {
    rig.session("COM0").expect("COM0");
    rig.session("COM0").expect("COM0")["next_reprobe_at"] != PyValue::Null
}

#[test]
fn i361_service_same_chunk_failure_busy_reprobe_reaches_ready() {
    let (rig, dev) = rig(FakeEnv::default(), install_replies);
    rig.wait_state("COM0", "ATTACHED");
    let first = rig.session("COM0").expect("COM0");
    assert_eq!(first["last_error"], PyValue::from("PROMPT_UNAVAILABLE"));
    assert_eq!(dev.tx_since(0), b"\n", "第一次登入只送出 probe");

    // 失敗時刻不晚於此刻；到期前 2 s 為止都不得重探。
    let observed = rig.clock.mono_ns();
    while rig.clock.mono_ns() < observed + T_BUSY_NS - 2_000_000_000 {
        push_log(&rig, &dev);
    }
    assert!(!reprobe_planned(&rig), "T_busy 之前不得規劃重探");
    assert_eq!(dev.tx_len(), 1, "T_busy 之前不得送出任何 TX");

    while !reprobe_planned(&rig) {
        assert!(
            rig.clock.mono_ns() <= observed + T_BUSY_NS + 2_000_000_000,
            "log 不停時未自動重探：{:?}",
            rig.session("COM0")
        );
        push_log(&rig, &dev);
    }
    rig.wait_state("COM0", "READY");
    let ready = rig.session("COM0").expect("COM0");
    assert_eq!(ready["last_error"], PyValue::Null);
    assert_eq!(ready["reprobe_attempts"], PyValue::from(0));
    assert_eq!(dev.open_count(), 1, "沿用同一個 bridge");

    // WAL 的 TX 是兩輪登入：第一輪停在 probe，第二輪走完。
    rig.settle();
    let sent: Vec<String> = rig
        .wal
        .tail_raw_with_meta(Some(0), Some("COM0"), 10_000)
        .expect("讀 WAL")
        .0
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("TX"))
        .map(|row| {
            let b64 = row["payload_b64"].as_str().expect("payload_b64");
            let raw = a2b_base64_lenient(b64.as_bytes()).expect("base64");
            String::from_utf8(raw).expect("UTF-8")
        })
        .collect();
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert_eq!(&sent[..2], ["\n", "\n"]);
    let nonce = sent[2]
        .strip_prefix("echo __READY__")
        .and_then(|s| s.strip_suffix('\n'))
        .expect("READY probe");
    assert_eq!(nonce.len(), 8, "{sent:?}");
}

/// 每次都乾淨回應，只有 READY 的 prompt 後面同行接 log。
fn install_ready_same_line_log(dev: &FakeDevice) {
    dev.on_tx_match("^$", Box::new(|_| b"\r\nroot@t:~# ".to_vec()));
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let line = String::from_utf8_lossy(line).trim_end().to_string();
            let marker = &line[line.find("__READY__").expect("READY probe")..];
            format!("{line}\r\n{marker}\r\nroot@t:~# {LOG}").into_bytes()
        }),
    );
}

#[test]
fn i361_login_match_source_is_logged_only_at_debug_level() {
    for (level, want) in [
        (None, Vec::new()),
        (
            Some("DEBUG"),
            vec![
                "DEBUG session COM0 login_prompt_match step=probe_prompt rule=window publications_lost=false",
                "DEBUG session COM0 login_prompt_match step=ready_nonce rule=window publications_lost=false",
                "DEBUG session COM0 login_prompt_match step=ready_prompt rule=after_nonce_prefix publications_lost=false",
            ],
        ),
    ] {
        let env = FakeEnv::default();
        if let Some(level) = level {
            env.vars
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert("SERIALWRAP_LOG_LEVEL".into(), level.into());
        }
        let (rig, _dev) = rig(env, install_ready_same_line_log);
        rig.wait_state("COM0", "READY");
        let lines: Vec<String> = rig
            .stderr_lines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|line| line.contains("login_prompt_match"))
            .cloned()
            .collect();
        assert_eq!(lines, want, "SERIALWRAP_LOG_LEVEL={level:?}");
    }
}

#[test]
fn i361_service_busy_reprobe_cancelled_when_half_line_appears_after_planning() {
    let (rig, dev) = rig(FakeEnv::default(), install_replies);
    rig.wait_state("COM0", "ATTACHED");
    let rx = rig
        .mgr
        .actor_snapshot_for_test(&rig.mgr.session_ids()[0])
        .expect("COM0 actor")
        .0;
    // 規劃已完成、登入執行緒送出第一個 TX 之前：human 打了半行。
    let reached = Arc::new(AtomicUsize::new(0));
    rx.set_before_busy_login_hook_for_test(Some(Arc::new({
        let (rx, clock, reached) = (rx.clone(), rig.clock.clone(), reached.clone());
        move || {
            rx.record_human_tx_for_test(b"echo unfinished", &*clock);
            reached.fetch_add(1, Ordering::SeqCst);
        }
    })));
    let observed = rig.clock.mono_ns();
    while !reprobe_planned(&rig) && reached.load(Ordering::SeqCst) == 0 {
        assert!(
            rig.clock.mono_ns() <= observed + T_BUSY_NS + 2_000_000_000,
            "log 不停時未自動重探：{:?}",
            rig.session("COM0")
        );
        push_log(&rig, &dev);
    }
    wait_until("登入執行緒到達 human 行檢查", || reached.load(Ordering::SeqCst) == 1);
    wait_until("取消後不排退避", || !reprobe_planned(&rig));
    for _ in 0..60 {
        push_log(&rig, &dev);
    }
    let blocked = rig.session("COM0").expect("COM0");
    assert_eq!(dev.tx_len(), 1, "取消與等待期間零 TX");
    assert_eq!(blocked["state"], PyValue::from("ATTACHED"));
    assert_eq!(blocked["last_error"], PyValue::from("PROMPT_UNAVAILABLE"));
    assert_eq!(blocked["reprobe_attempts"], PyValue::from(0));

    // 守門：RX 靜默滿 3 s 後，既有重探照原行為進行，不看半行。
    for _ in 0..5 {
        rig.clock.advance(Duration::from_secs(1));
        rig.session("COM0").expect("COM0");
    }
    rig.wait_state("COM0", "READY");
}

/// getty 停在 login：第一次提示與 log 同一次發布、同一行；之後提示先自成一次發布（log 由測試接著送）。
fn install_getty(dev: &FakeDevice) {
    let asked = AtomicUsize::new(0);
    dev.on_tx_match(
        "^$",
        Box::new(move |_| {
            if asked.fetch_add(1, Ordering::SeqCst) == 0 {
                format!("\r\nlogin: {LOG}").into_bytes()
            } else {
                b"\r\nlogin: ".to_vec()
            }
        }),
    );
    dev.on_tx_match("^root$", Box::new(|_| b"root\r\nPassword: ".to_vec()));
    dev.on_tx_match("^pw-i361$", Box::new(|_| b"\r\nroot@t:~# ".to_vec()));
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let line = String::from_utf8_lossy(line).trim_end().to_string();
            let marker = &line[line.find("__READY__").expect("READY probe")..];
            format!("{line}\r\n{marker}\r\nroot@t:~# ").into_bytes()
        }),
    );
}

#[test]
fn i361_service_getty_login_prompt_busy_reprobe_reaches_ready() {
    // 板子停在 getty、log 不停：第一次登入為 LOGIN_PROMPT_TIMEOUT；自動重探時 login 提示同樣在初次 probe 期間出現，
    // 同一行接著 log，但分兩次發布，要能登入成功。
    let env = FakeEnv::default();
    {
        let mut vars = env.vars.lock().unwrap_or_else(|e| e.into_inner());
        vars.insert("SW_I361_USER".into(), "root".into());
        vars.insert("SW_I361_PASS".into(), "pw-i361".into());
    }
    let (rig, dev) = rig_with_profile(LOGIN_PROFILE, env, install_getty);
    rig.wait_state("COM0", "ATTACHED");
    assert_eq!(
        rig.session("COM0").expect("COM0")["last_error"],
        PyValue::from("LOGIN_PROMPT_TIMEOUT")
    );
    let rx = rig
        .mgr
        .actor_snapshot_for_test(&rig.mgr.session_ids()[0])
        .expect("COM0 actor")
        .0;
    let observed = rig.clock.mono_ns();
    let mut published = rx.total_bytes();
    while !reprobe_planned(&rig) {
        assert!(
            rig.clock.mono_ns() <= observed + T_BUSY_NS + 2_000_000_000,
            "log 不停時未自動重探：{:?}",
            rig.session("COM0")
        );
        push_log(&rig, &dev);
        published += LOG.len() as u64;
    }
    // 重探的 login 提示已進視窗之後，log 才接在同一行。
    let prompt = published + b"\r\nlogin: ".len() as u64;
    wait_until("重探的 login 提示已發布", || {
        rx.total_bytes() >= prompt && rx.raw_publication_pending_for_test() == 0
    });
    dev.push_rx(LOG.as_bytes());
    rig.wait_state("COM0", "READY");
    let sent = String::from_utf8(dev.tx_since(0)).expect("UTF-8");
    assert!(
        sent.starts_with("\n\nroot\npw-i361\necho __READY__"),
        "兩輪登入：{sent:?}"
    );
}

// ── issue 458：background 命令的 prompt 與 log 黏在同一行 ──
//
// | 列 | 命令送出後的 RX | 期限到時 | 預期 |
// |---|---|---|---|
// | A1 | echo、輸出、prompt＋log 同一行，之後 log 不停 | 停在完整行 | 逾時、partial、READY、零額外 TX |
// | A2 | 同 A1 | 停在 log 的半行，該行隨後收完 | 同 A1 |
// | A3 | 同 A1，但 echo 帶 `EXEC:` 前綴而認不出 | 停在完整行 | 同 A1 |
// | A4 | prompt＋log 同一行，之後完全靜默 | 靜默 cutoff 早於期限 | 同 A1 |
// | B6 | 沒看過 prompt；期限停在半行，寬限內才收完該行並印出 prompt 樣式的行 | 停在半行 | 照舊送 Ctrl-C |
// | B5 | 同 A2，但該行過了期限＋200 ms 仍未收完 | 停在半行 | 照舊送 Ctrl-C |
// | B4 | prompt＋log 同一行，接著未換行的內容，之後靜默 | 停在半行，等不到換行 | 照舊送 Ctrl-C |
// | B3 | 先有一行舊 prompt＋log，echo、prompt 樣式的行與未換行的詢問同一批到達 | 停在詢問的半行 | 照舊送 Ctrl-C |
// | B2 | 命令參數含 prompt 字面，echo 與未換行的詢問同一批到達 | 停在詢問的半行 | 照舊送 Ctrl-C |
// | B1 | 命令沒有結束（沒有 prompt），一直輸出 | 停在完整行 | 照舊送 Ctrl-C、轉 ATTACHED；之後不自動送任何 TX |

/// READY 之後送一筆 background 命令 `cmd`，假裝置回 `reply`；其餘命令正常回 prompt。
fn i458_ready_rig() -> (ServiceRig, FakeDevice) {
    let (rig, dev) = rig(FakeEnv::default(), |dev| {
        dev.on_tx_match("^$", Box::new(|_| b"\r\nroot@t:~# ".to_vec()));
        dev.on_tx_match(
            r"__READY__[0-9a-f]+",
            Box::new(|line: &[u8]| {
                let line = String::from_utf8_lossy(line).trim_end().to_string();
                let marker = &line[line.find("__READY__").expect("READY probe")..];
                format!("{line}\r\n{marker}\r\nroot@t:~# ").into_bytes()
            }),
        );
        dev.on_tx_match(
            "^echo glued$",
            Box::new(|_| format!("echo glued\r\nglued\r\nroot@t:~# {LOG}").into_bytes()),
        );
        dev.on_tx_match(
            "^echo fake$",
            Box::new(|_| format!("EXEC:echo fake\r\nglued\r\nroot@t:~# {LOG}").into_bytes()),
        );
        dev.on_tx_match(
            "^ask ",
            Box::new(|_| b"EXEC:ask root@t:~# \r\nContinue [y/N]? ".to_vec()),
        );
        dev.on_tx_match("^upgrade$", Box::new(|_| b"upgrade\r\nwriting 1%\r\n".to_vec()));
        dev.on_tx_match("^echo next$", Box::new(|_| b"echo next\r\nnext\r\nroot@t:~# ".to_vec()));
    });
    rig.wait_state("COM0", "READY");
    (rig, dev)
}

fn i458_submit(rig: &ServiceRig, cmd: &str, mode: &str) -> String {
    let accepted = rig.call(
        "command.submit",
        &format!(r#"{{"selector":"COM0","cmd":"{cmd}","mode":"{mode}","timeout_s":5}}"#),
    );
    assert_eq!(accepted.get("ok"), Some(&PyValue::Bool(true)), "{accepted:?}");
    accepted["cmd_id"].as_str().expect("cmd_id").to_string()
}

fn i458_command(rig: &ServiceRig, cmd_id: &str) -> sw_proto::pyjson::PyDict {
    match &rig.call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#))["command"] {
        PyValue::Dict(command) => command.clone(),
        other => panic!("command.get 應回 command：{other:?}"),
    }
}

/// 持續印 log 直到命令離開執行中，回傳終態紀錄。
fn i458_finish(rig: &ServiceRig, dev: &FakeDevice, cmd_id: &str) -> sw_proto::pyjson::PyDict {
    let started = rig.clock.mono_ns();
    loop {
        let command = i458_command(rig, cmd_id);
        if command["done_at"] != PyValue::Null {
            return command;
        }
        assert!(rig.clock.mono_ns() < started + 40_000_000_000, "命令未結束：{command:?}");
        push_log(rig, dev);
    }
}

/// 命令已回到 prompt 的逾時：不救援、不降級，session 可以繼續用。
fn i458_assert_settled_ready(rig: &ServiceRig, dev: &FakeDevice, command: &sw_proto::pyjson::PyDict, tx: usize) {
    let sent = format!("{}\n", command["command"].as_str().expect("command"));
    assert_eq!(command["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{command:?}");
    assert_eq!(command["partial"], PyValue::Bool(true), "{command:?}");
    assert_eq!(command["recovery_action"], PyValue::from("NONE"), "{command:?}");
    assert!(command["stdout"].as_str().is_some_and(|out| out.contains("glued")), "{command:?}");
    assert_eq!(dev.tx_since(tx), sent.as_bytes(), "shell 已回到 prompt，不得再送救援鍵");
    let row = rig.session("COM0").expect("COM0");
    assert_eq!((&row["state"], &row["last_error"]), (&PyValue::from("READY"), &PyValue::Null));
}

#[test]
fn i458_a1_background_prompt_glued_to_log_keeps_session_ready() {
    let (rig, dev) = i458_ready_rig();
    let tx = dev.tx_len();
    let cmd_id = i458_submit(&rig, "echo glued", "background");
    let command = i458_finish(&rig, &dev, &cmd_id);
    i458_assert_settled_ready(&rig, &dev, &command, tx);

    // 之後的命令照常執行。
    let next = i458_submit(&rig, "echo next", "line");
    let next = i458_finish(&rig, &dev, &next);
    assert_eq!(next["status"], PyValue::from("done"), "{next:?}");
    assert!(next["stdout"].as_str().is_some_and(|out| out.starts_with("next")), "{next:?}");
}

/// 送出 `echo glued`，並在期限前停在 log 的半行；回傳（命令 id、期限）。
fn i458_half_line_at_deadline(rig: &ServiceRig, dev: &FakeDevice) -> (String, u64) {
    let tx = dev.tx_len();
    let cmd_id = i458_submit(rig, "echo glued", "background");
    wait_until_within("命令已送出", Duration::from_secs(10), || dev.tx_since(tx) == b"echo glued\n");
    let deadline = rig.clock.mono_ns() + 5_000_000_000;
    while rig.clock.mono_ns() < deadline - 500_000_000 {
        push_log(rig, dev);
    }
    i458_push(rig, dev, b"[    9.9] half");
    (cmd_id, deadline)
}

fn i458_advance_to(rig: &ServiceRig, at: u64) {
    while rig.clock.mono_ns() < at {
        rig.clock.advance(Duration::from_millis(10));
    }
}

#[test]
fn i458_a2_deadline_inside_a_half_log_line_keeps_session_ready() {
    let (rig, dev) = i458_ready_rig();
    let tx = dev.tx_len();
    let (cmd_id, deadline) = i458_half_line_at_deadline(&rig, &dev);
    i458_advance_to(&rig, deadline + 100_000_000);
    // 寬限內收完這一行。
    let rx = rig.mgr.actor_snapshot_for_test(&rig.mgr.session_ids()[0]).expect("COM0 actor").0;
    let base = rx_baseline(&rx);
    dev.push_rx(b" done\r\n");
    wait_reply_published(&rx, &base, b" done\r\n", "半行收完");
    wait_until_within("命令以期限結束", Duration::from_secs(10), || {
        i458_command(&rig, &cmd_id)["done_at"] != PyValue::Null
    });
    let command = i458_command(&rig, &cmd_id);
    i458_assert_settled_ready(&rig, &dev, &command, tx);
    assert!(command["stdout"].as_str().is_some_and(|out| out.ends_with("half")), "stdout 仍取期限當下：{command:?}");
}

#[test]
fn i458_b5_line_end_grace_is_bounded() {
    let (rig, dev) = i458_ready_rig();
    let tx = dev.tx_len();
    let (_, deadline) = i458_half_line_at_deadline(&rig, &dev);
    i458_advance_to(&rig, deadline + 100_000_000);
    assert_eq!(dev.tx_since(tx), b"echo glued\n", "寬限內不得先救援");
    i458_advance_to(&rig, deadline + 300_000_000);
    wait_until_within("寬限到期後照舊送 Ctrl-C", Duration::from_secs(10), || dev.tx_since(tx).contains(&0x03));
}

#[test]
fn i458_b6_prompt_text_first_seen_after_the_deadline_is_still_rescued() {
    let (rig, dev) = i458_ready_rig();
    let tx = dev.tx_len();
    let cmd_id = i458_submit(&rig, "bulk", "background");
    wait_until_within("命令已送出", Duration::from_secs(10), || dev.tx_since(tx) == b"bulk\n");
    let deadline = rig.clock.mono_ns() + 5_000_000_000;
    i458_push(&rig, &dev, b"bulk\r\nwriting 1%");
    i458_push(&rig, &dev, b" 2%");
    // 每 1 秒有輸出，讓命令走到絕對期限而不是靜默 cutoff。
    while rig.clock.mono_ns() < deadline - 500_000_000 {
        rig.clock.advance(Duration::from_millis(900));
        i458_push(&rig, &dev, b".");
    }
    i458_advance_to(&rig, deadline);
    dev.push_rx(b" done\r\nroot@t:~# transcript\r\n");
    wait_until_within("照舊送 Ctrl-C", Duration::from_secs(10), || {
        rig.clock.advance(Duration::from_millis(10));
        dev.tx_since(tx).contains(&0x03)
    });
    let command = i458_finish_in_silence(&rig, &cmd_id);
    assert_eq!(command["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{command:?}");
}

#[test]
fn i458_b1_running_program_is_rescued_once_and_never_gets_an_automatic_enter() {
    let (rig, dev) = i458_ready_rig();
    let tx = dev.tx_len();
    let cmd_id = i458_submit(&rig, "upgrade", "background");
    let command = i458_finish(&rig, &dev, &cmd_id);
    assert_eq!(command["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{command:?}");
    rig.wait_state("COM0", "ATTACHED");
    assert_eq!(rig.session("COM0").expect("COM0")["last_error"], PyValue::from("PROMPT_TIMEOUT"));
    assert_eq!(dev.tx_since(tx), b"upgrade\n\x03");

    // 程式可能還在等輸入：log 不停時，過了 `T_busy` 也不得自動送空行。
    let attached = rig.clock.mono_ns();
    while rig.clock.mono_ns() < attached + T_BUSY_NS + 5_000_000_000 {
        push_log(&rig, &dev);
    }
    assert_eq!(dev.tx_since(tx), b"upgrade\n\x03", "不得自動送出任何 TX");
}

#[test]
fn i458_a3_unrecognised_echo_with_glued_prompt_keeps_session_ready() {
    let (rig, dev) = i458_ready_rig();
    let tx = dev.tx_len();
    let cmd_id = i458_submit(&rig, "echo fake", "background");
    let command = i458_finish(&rig, &dev, &cmd_id);
    i458_assert_settled_ready(&rig, &dev, &command, tx);
}

/// 不再有 RX，只推進時鐘直到命令結束。
fn i458_finish_in_silence(rig: &ServiceRig, cmd_id: &str) -> sw_proto::pyjson::PyDict {
    let started = rig.clock.mono_ns();
    wait_until_within("命令結束", Duration::from_secs(20), || {
        assert!(rig.clock.mono_ns() < started + 60_000_000_000, "命令未在 60 秒內結束");
        rig.clock.advance(Duration::from_millis(100));
        i458_command(rig, cmd_id)["done_at"] != PyValue::Null
    });
    i458_command(rig, cmd_id)
}

#[test]
fn i458_a4_silence_cutoff_after_glued_prompt_keeps_session_ready() {
    let (rig, dev) = i458_ready_rig();
    let tx = dev.tx_len();
    let submitted = rig.clock.mono_ns();
    let accepted = rig.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"echo glued","mode":"background","timeout_s":5,"expected_duration_s":50}"#,
    );
    let cmd_id = accepted["cmd_id"].as_str().expect("cmd_id").to_string();
    let command = i458_finish_in_silence(&rig, &cmd_id);
    assert!(rig.clock.mono_ns() < submitted + 40_000_000_000, "應由靜默 cutoff 結案，早於 50 秒的期限");
    i458_assert_settled_ready(&rig, &dev, &command, tx);
}

#[test]
fn i458_b2_prompt_text_in_the_same_batch_as_a_question_is_still_rescued() {
    let (rig, dev) = i458_ready_rig();
    let tx = dev.tx_len();
    let cmd_id = i458_submit(&rig, "ask root@t:~# ", "background");
    let command = i458_finish_in_silence(&rig, &cmd_id);
    assert_eq!(command["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{command:?}");
    assert!(dev.tx_since(tx).contains(&0x03), "程式仍在等輸入，須照舊送 Ctrl-C：{command:?}");
}

/// 注入一批 RX 並等它進入視窗。
fn i458_push(rig: &ServiceRig, dev: &FakeDevice, bytes: &[u8]) {
    let rx = rig.mgr.actor_snapshot_for_test(&rig.mgr.session_ids()[0]).expect("COM0 actor").0;
    let base = rx_baseline(&rx);
    dev.push_rx(bytes);
    wait_reply_published(&rx, &base, bytes, "RX 進入視窗");
    rig.clock.advance(STEP);
}

#[test]
fn i458_b4_half_line_that_never_ends_is_still_rescued() {
    let (rig, dev) = i458_ready_rig();
    let tx = dev.tx_len();
    let cmd_id = i458_submit(&rig, "bulk", "background");
    wait_until_within("命令已送出", Duration::from_secs(10), || dev.tx_since(tx) == b"bulk\n");
    i458_push(&rig, &dev, format!("root@t:~# {LOG}").as_bytes());
    i458_push(&rig, &dev, b"Continue [y/N]? ");
    let command = i458_finish_in_silence(&rig, &cmd_id);
    assert_eq!(command["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{command:?}");
    assert!(dev.tx_since(tx).contains(&0x03), "可能在等輸入，須照舊送 Ctrl-C：{command:?}");
}

#[test]
fn i458_b3_earlier_prompt_does_not_vouch_for_text_batched_with_a_question() {
    let (rig, dev) = i458_ready_rig();
    let tx = dev.tx_len();
    let cmd_id = i458_submit(&rig, "bulk", "background");
    wait_until_within("命令已送出", Duration::from_secs(10), || dev.tx_since(tx) == b"bulk\n");
    i458_push(&rig, &dev, format!("root@t:~# {LOG}").as_bytes());
    i458_push(&rig, &dev, b"bulk\r\nroot@t:~# transcript\r\nContinue [y/N]? ");
    let command = i458_finish_in_silence(&rig, &cmd_id);
    assert_eq!(command["error_code"], PyValue::from("PROMPT_TIMEOUT"), "{command:?}");
    assert!(dev.tx_since(tx).contains(&0x03), "程式仍在等輸入，須照舊送 Ctrl-C：{command:?}");
}
