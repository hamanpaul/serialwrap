//! issue 480：READY 探測送出 `echo __READY__<nonce>` 後連回顯都沒有，session 停在 `ATTACHED`、`last_error` 為
//! `READY_NONCE_TIMEOUT`，之後不會自動再確認；板子其實已開完機也要手動 attach／recover。
//! 規則：ATTACHED 的 `READY_NONCE_TIMEOUT`（精確比對）取得既有自動重探資格（RX 靜默 3 s、退避 2～15 s、最多 10 次）；
//! DETACHED 不變；log 不停時不走不等靜默的重探（BC-33），等靜默 3 s 才重探。
//!
//! N01～N03 以 `ActorRig`（受控時鐘、FakeDevice 的真實 TX）驗證；N04～N07 以 `CoreHarness` 驗證決策與守門。
//! 時鐘只由測試推進，只等明確事件（state、TX 計數），不以牆鐘 sleep 等待。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use support::*;
use sw_core::login_fsm::LoginOutcome;
use sw_core::mailbox::ControlEvent;
use sw_core::session_core::{Effect, SessionRequest, SessionState};
use sw_proto::pyjson::PyValue;

const CODE: &str = "READY_NONCE_TIMEOUT";

/// shell 平台、預設 ready_probe（`echo __READY__<nonce>`）。
const SHELL_PROFILE: &str = "profiles:\n  b:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: b, act_no: 1, alias: b+1, device_by_id: /s/by-id/usb-A}\n";
const PRPL_PROFILE: &str = "profiles:\n  r:\n    platform: prpl\n    prompt_regex: '(?m)^root@prplOS:.*# '\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: r, act_no: 1, alias: r+1, device_by_id: /s/by-id/usb-A}\n";
const LOG: &[u8] = b"[    5.0] eth0: link up\r\n";

// ── ActorRig：板子開機途中的假 shell ────────────────────────────────────────

/// 換行探測回 prompt；nonce 探測在 `shell_up` 之前完全沒有回顯，之後正常回應。回傳 `shell_up` 旗標。
fn silent_then_shell(rig: &ActorRig) -> Arc<AtomicBool> {
    let up = Arc::new(AtomicBool::new(false));
    rig.dev.on_tx_match("^$", Box::new(|_| b"root@t:/# ".to_vec()));
    let flag = up.clone();
    rig.dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(move |line: &[u8]| {
            if !flag.load(Ordering::SeqCst) {
                return Vec::new();
            }
            let text = String::from_utf8_lossy(line).into_owned();
            let nonce: String = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .chars()
                .take_while(|c| c.is_ascii_hexdigit())
                .collect();
            format!("echo __READY__{nonce}\r\n__READY__{nonce}\r\nroot@t:/# ").into_bytes()
        }),
    );
    up
}

fn nonce_probes(rig: &ActorRig) -> usize {
    rig.wal_tx_payloads()
        .iter()
        .filter(|p| String::from_utf8_lossy(p).contains("echo __READY__"))
        .count()
}

/// 以 1 s 步長推進，直到 state＝ATTACHED 且 last_error＝READY_NONCE_TIMEOUT（初次登入的 nonce 等待逾時）。
fn drive_to_nonce_timeout(rig: &ActorRig) {
    for _ in 0..30 {
        let s = rig.get_state();
        if s["state"] == PyValue::from("ATTACHED") && s["last_error"] == PyValue::from(CODE) {
            return;
        }
        rig.advance(Duration::from_secs(1));
    }
    panic!("30 s 內未落在 ATTACHED＋READY_NONCE_TIMEOUT：{:?}", rig.get_state());
}

/// 以 1 s 步長推進（每步回報目前已送出的 nonce 探測數與假時鐘秒數）。
fn step(rig: &ActorRig, secs: u64, mut on_step: impl FnMut(u64, usize)) {
    for i in 1..=secs {
        rig.advance(Duration::from_secs(1));
        on_step(i, nonce_probes(rig));
    }
}

/// N01：開機途中收到探測、沒有任何回顯；之後 shell 可用 → 不需任何 RPC，RX 靜默後自動重探進入 READY。
#[test]
fn i480_silent_boot_then_shell_recovers() {
    let rig = ActorRig::new_with_controlled_clock(SHELL_PROFILE);
    let up = silent_then_shell(&rig);
    let rig = rig.attach();
    drive_to_nonce_timeout(&rig);
    let first = nonce_probes(&rig);
    assert_eq!(first, 1, "前置：初次登入只送一次 nonce 探測");

    up.store(true, Ordering::SeqCst);
    for _ in 0..30 {
        if rig.get_state()["state"] == PyValue::from("READY") {
            break;
        }
        rig.advance(Duration::from_secs(1));
    }
    let s = rig.get_state();
    assert_eq!(s["state"], PyValue::from("READY"), "自動重探後進入 READY：{s:?}");
    assert_eq!(s["last_error"], PyValue::Null);
    assert!(nonce_probes(&rig) > first, "READY 來自自動重探送出的新 nonce 探測");
}

/// N02：主控台一直不回應 → 重探間隔符合既有退避、最多 10 次，之後不再送出任何位元組。
#[test]
fn i480_never_shell_stops_after_budget() {
    let rig = ActorRig::new_with_controlled_clock(SHELL_PROFILE);
    let _up = silent_then_shell(&rig);
    let rig = rig.attach();
    drive_to_nonce_timeout(&rig);
    let base = nonce_probes(&rig);

    // 記錄每次重探（第 k 次）開始的假時鐘秒數。
    let mut starts: Vec<u64> = Vec::new();
    let mut seen = base;
    let mut t = 0u64;
    step(&rig, 400, |i, n| {
        t = i;
        if n > seen {
            starts.push(t);
            seen = n;
        }
    });
    assert_eq!(starts.len(), 10, "最多重探 10 次：{starts:?}");
    assert_eq!(rig.get_state()["reprobe_exhausted"], PyValue::Bool(true));
    // 退避：第 k 次失敗後至少等 min(2*2^(k-1), 15) 秒（另加每次探測本身 2 s 的逾時）。
    for (k, pair) in starts.windows(2).enumerate() {
        let backoff = (2u64 << k).min(15);
        let gap = pair[1] - pair[0];
        assert!(
            gap >= 2 + backoff && gap <= 2 + backoff.max(3) + 2,
            "第 {} → {} 次的間隔 {gap} s 不符合退避 {backoff} s：{starts:?}",
            k + 1,
            k + 2
        );
    }

    let tx = rig.dev.tx_len();
    rig.advance(Duration::from_secs(600));
    assert_eq!(rig.dev.tx_len(), tx, "次數用完後不再送出任何位元組");
    assert_eq!(nonce_probes(&rig), base + 10);
}

/// N03：落在 READY_NONCE_TIMEOUT 後持續印 log 90 秒 → 期間不重探；log 停 3 秒後才重探並進入 READY。
#[test]
fn i480_continuous_log_waits_for_idle() {
    let rig = ActorRig::new_with_controlled_clock(SHELL_PROFILE);
    let up = silent_then_shell(&rig);
    let rig = rig.attach();
    drive_to_nonce_timeout(&rig);
    let tx = rig.dev.tx_len();
    up.store(true, Ordering::SeqCst);

    for i in 0..90 {
        rig.inject_rx(LOG);
        rig.advance(Duration::from_secs(1));
        assert_eq!(rig.dev.tx_len(), tx, "log 不停時不得重探（第 {} 秒）", i);
    }
    assert_eq!(rig.get_state()["state"], PyValue::from("ATTACHED"));

    // log 停止：最後一行 log 之後已過 1 s；再過 2 s（靜默滿 3 s）才重探。
    for _ in 0..2 {
        assert_eq!(rig.dev.tx_len(), tx, "靜默未滿 3 s 不得重探");
        rig.advance(Duration::from_secs(1));
    }
    for _ in 0..10 {
        if rig.get_state()["state"] == PyValue::from("READY") {
            break;
        }
        rig.advance(Duration::from_secs(1));
    }
    let s = rig.get_state();
    assert_eq!(s["state"], PyValue::from("READY"), "{s:?}");
    assert_eq!(s["last_error"], PyValue::Null);
}

// ── CoreHarness：決策與守門 ─────────────────────────────────────────────────

fn start_login(effs: &[Effect]) -> Option<(u64, u64)> {
    effs.iter().find_map(|e| match e {
        Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
        _ => None,
    })
}

/// 每次推進 1 s，回傳期間第一個 StartLogin（最多 `max_s` 秒）。
fn next_login(h: &mut CoreHarness, max_s: u64) -> Option<(u64, u64)> {
    for _ in 0..max_s {
        if let Some(run) = start_login(&h.advance(Duration::from_secs(1))) {
            return Some(run);
        }
    }
    None
}

fn finish(h: &mut CoreHarness, run: (u64, u64), result: LoginOutcome) {
    h.feed(ControlEvent::LoginFinished {
        epoch: run.0,
        fsm_gen: run.1,
        result,
        after_rx_seq: None,
    });
}

/// N04（守門）：DETACHED＋READY_NONCE_TIMEOUT 不重探；對照組 DETACHED＋READY_PROMPT_TIMEOUT 會重新 attach。
#[test]
fn i480_detached_not_retried() {
    for (code, reattaches) in [(CODE, false), ("READY_PROMPT_TIMEOUT", true)] {
        let mut h = CoreHarness::new(PRPL_PROFILE);
        h.to_attached(Some(code));
        h.force_state(SessionState::Detached);
        let mut opened = false;
        let mut logged = false;
        for _ in 0..60 {
            let fx = h.advance(Duration::from_secs(1));
            opened |= fx.iter().any(|e| matches!(e, Effect::OpenBridge { .. }));
            logged |= start_login(&fx).is_some();
        }
        assert_eq!(opened, reattaches, "{code}：DETACHED 的重新 attach");
        if !reattaches {
            assert!(!logged, "{code}：DETACHED 不得起 probe");
            assert_eq!(h.public()["reprobe_attempts"], PyValue::from(0));
        }
    }
}

/// N05：console 剛打過字時不重探（沿用 human 規則）；超過 human 視窗後才重探。
#[test]
fn i480_human_typing_defers() {
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some(CODE));
    h.attach_pty_console("c1", true);
    h.input("c1", b"x");
    let clock = h.clock.clone();
    h.rx.record_human_tx_for_test(b"x", &*clock);
    assert!(next_login(&mut h, 30).is_none(), "human 剛打過字：30 s 內不得重探");
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(0));
    assert!(next_login(&mut h, 90).is_some(), "human 視窗過後照一般條件重探");
}

/// N06：只精確比對這一個碼；大小寫不同、加前後綴、`REPROBE_FAILED:` 前綴都不取得資格。
#[test]
fn i480_exact_code_only() {
    for code in [
        "ready_nonce_timeout",
        "Ready_Nonce_Timeout",
        "READY_NONCE_TIMEOUT_X",
        "X_READY_NONCE_TIMEOUT",
        "READY_NONCE_TIMEOUT ",
        "REPROBE_FAILED:READY_NONCE_TIMEOUT",
        "READY_NONCE",
    ] {
        assert!(
            !sw_core::reprobe::is_reprobe_prompt_error("ATTACHED", Some(code)),
            "{code:?} 不得取得資格"
        );
        let mut h = CoreHarness::new(PRPL_PROFILE);
        h.to_attached(Some(code));
        assert!(next_login(&mut h, 40).is_none(), "{code:?}：不得重探");
    }
    // 對照：精確的碼取得資格，且 DETACHED 不取得。
    assert!(sw_core::reprobe::is_reprobe_prompt_error("ATTACHED", Some(CODE)));
    assert!(!sw_core::reprobe::is_reprobe_prompt_error("DETACHED", Some(CODE)));
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some(CODE));
    assert!(next_login(&mut h, 10).is_some());
}

/// N07（守門）：次數用完後不再自動重探，手動 session attach 仍會重新探測。
/// 前 9 次失敗用 READY_PROMPT_TIMEOUT，第 10 次才落到 READY_NONCE_TIMEOUT，使前置在修正前後相同。
#[test]
fn i480_manual_attach_after_exhausted() {
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("READY_PROMPT_TIMEOUT"));
    for k in 1..=10 {
        let run = next_login(&mut h, 40).unwrap_or_else(|| panic!("第 {k} 次重探未起跑"));
        let code = if k < 10 { "READY_PROMPT_TIMEOUT" } else { CODE };
        finish(&mut h, run, LoginOutcome::NotReady(code.into()));
    }
    let p = h.public();
    assert_eq!(p["last_error"], PyValue::from(CODE));
    assert_eq!(p["reprobe_exhausted"], PyValue::Bool(true));
    assert!(next_login(&mut h, 600).is_none(), "次數用完後不再自動重探");

    let (_reply, fx) = h.rpc_deferred(SessionRequest::SessionAttach);
    assert!(start_login(&fx).is_some(), "手動 attach 仍重新探測");
}
