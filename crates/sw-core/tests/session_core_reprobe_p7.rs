//! P7 Task 5（08-slice23-login-events.md）：SessionCore 1 s tick 的 readiness reprobe 接線
//! （`reconcile_readiness` → `_prepare_reprobe_locked` → `_probe_existing_bridge` → `_finish_probe_reprobe`）。
//!
//! 偏離計畫原文：`StartLogin.kind`（Task 7 `ExistingBridgeProbe{AutoReprobe}`）尚未凍結，本檔只斷言 StartLogin 發出與收斂；
//! `human_active` 依 P6 `lease_context`（07 T7 骨架），human lease 尚不可建立，列 BLOCKED-UPSTREAM。
#![cfg(feature = "test-fakes")]
mod support;

use std::time::Duration;

use support::*;
use sw_core::login_fsm::{LoginAbort, LoginOutcome};
use sw_core::mailbox::ControlEvent;
use sw_core::session_core::{Effect, SessionRequest, SessionState};
use sw_pal::traits::Clock;
use sw_proto::pyjson::PyValue;
use std::sync::atomic::{AtomicUsize, Ordering};

const PRPL_PROFILE: &str = "profiles:\n  r:\n    platform: prpl\n    prompt_regex: '(?m)^root@prplOS:.*# '\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: r, act_no: 1, alias: r+1, device_by_id: /s/by-id/usb-A}\n";

fn start_login(effs: &[Effect]) -> Option<(u64, u64)> {
    effs.iter().find_map(|e| match e {
        Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
        _ => None,
    })
}

/// 推進 FakeClock 並收集每秒 Tick 的效果。
fn advance_collect(h: &mut CoreHarness, secs: u64) -> Vec<Effect> {
    let mut all = Vec::new();
    for _ in 0..secs {
        all.extend(h.advance(Duration::from_secs(1)));
    }
    all
}

#[test]
fn attached_prompt_error_is_reprobed_after_rx_idle_and_ready_resets_progress() {
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    let fx = advance_collect(&mut h, 4);
    let (epoch, gen) =
        start_login(&fx).expect("ATTACHED＋PROMPT_UNAVAILABLE、RX 安靜 ≥3 s → tick 自動重探");
    let p = h.public();
    assert_eq!(
        p["reprobe_attempts"],
        PyValue::from(0),
        "排 probe 時不計 attempt"
    );
    assert!(
        matches!(p["next_reprobe_at"], PyValue::Float(_)),
        "next_reprobe_at 為 monotonic 秒"
    );
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("READY"));
    assert_eq!(p["reprobe_attempts"], PyValue::from(0));
    assert_eq!(p["next_reprobe_at"], PyValue::Null);
}

#[test]
fn auto_reprobe_result_does_not_change_state_after_handoff_freeze() {
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    let effects = advance_collect(&mut h, 4);
    let (epoch, gen) = start_login(&effects).expect("開始自動重探");
    h.reg.admission_gate().freeze();
    let effects = h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(h.core.state(), SessionState::Attached, "凍結後的 probe 結果不得升 READY");
    assert_eq!(h.public()["last_error"], PyValue::from("PROMPT_UNAVAILABLE"));
    assert!(!effects.iter().any(|e| matches!(e, Effect::Notify(_))), "凍結後不得發布狀態推進通知");
}

#[test]
fn reprobe_failure_records_attempt_and_backs_off() {
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    let fx = advance_collect(&mut h, 4);
    let (epoch, gen) = start_login(&fx).expect("自動重探");
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        after_rx_seq: None,
    });
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("ATTACHED"));
    assert_eq!(p["reprobe_attempts"], PyValue::from(1));
    // record_attempt：next = 完成時刻 + 2 s；1 s 後不再排、≥2 s 後才再排。
    assert!(start_login(&advance_collect(&mut h, 1)).is_none());
    assert!(start_login(&advance_collect(&mut h, 2)).is_some());
}

#[test]
fn credentials_unresolved_never_reprobes() {
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("CREDENTIALS_UNRESOLVED"));
    assert!(start_login(&advance_collect(&mut h, 20)).is_none());
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(0));
}

#[test]
fn reprobe_bootloader_tail_sets_bootloader_stuck() {
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    let fx = advance_collect(&mut h, 4);
    let (epoch, gen) = start_login(&fx).expect("自動重探");
    // reader 先把 RX 寫入共享視窗（RxShared）再投遞 data lane；harness 的 rx() 只投遞 data lane。
    let now = h.clock.mono_ns();
    h.rx.append(b"\r\n=> ", now, epoch, 9_999);
    h.rx(b"\r\n=> ");
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::NotReady("PRPL_PROMPT_TIMEOUT".into()),
        after_rx_seq: None,
    });
    let p = h.public();
    assert_eq!(p["last_error"], PyValue::from("BOOTLOADER_STUCK"));
    assert_eq!(
        p["last_error_detail"],
        PyValue::from("matched_prompt=^=> $")
    );
    assert_eq!(p["reprobe_exhausted"], PyValue::Bool(true));
    assert!(
        start_login(&advance_collect(&mut h, 30)).is_none(),
        "exhausted 後不再重探"
    );
}

#[test]
fn ready_pending_schedules_confirm_probe_and_failure_counts_reconfirm_attempt() {
    // #162：名義 READY＋pending、quiet 已過期 → 排確認 probe；失敗 → ATTACHED、ready_reconfirm 次數累加（不 flush）。
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_ready();
    h.rx(b"\r\nU-Boot 2024.04\r\n");
    h.rx(b"root@prplOS:~# "); // prompt 解除 quiet、保留 pending
    assert_eq!(h.public()["ready_reconfirm_pending"], PyValue::Bool(true));
    let fx = advance_collect(&mut h, 4);
    let (epoch, gen) = start_login(&fx).expect("READY＋pending → 確認 probe");
    let before = h.core.quiet_for_test().attempts;
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::NotReady("READY_NONCE_TIMEOUT".into()),
        after_rx_seq: None,
    });
    assert_eq!(h.core.state(), SessionState::Attached);
    assert_eq!(h.public()["ready_reconfirm_pending"], PyValue::Bool(true));
    // 審查 c11aa89_92e0223 Opus M-2：#162 A6 pending 中失敗累加 ready_reconfirm_attempts。
    assert_eq!(h.core.quiet_for_test().attempts, before + 1);
}

#[test]
fn detached_timeout_error_reattaches() {
    // BC-20 之後，Rust 正式路徑無法到達這個前置；本節點以注入方式驗證防禦性處理。
    // 未列入 BC-20 保留集合但仍符合逾時重探分類的錯誤，裝置在 → DETACHED 後 ATTACHING＋OpenBridge。
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    h.bridge_ok();
    let (epoch, gen) = (h.epoch(), h.core.generations().fsm_gen);
    h.set_env("UNUSED", "x");
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::Failed("CUSTOM_PROMPT_TIMEOUT".into()),
        after_rx_seq: None,
    });
    let (stop_epoch, stop) = h.pending_stop();
    h.receipt(stop_epoch, stop).feed();
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    let fx = advance_collect(&mut h, 4);
    assert!(
        fx.iter().any(|e| matches!(e, Effect::OpenBridge { .. })),
        "DETACHED 逾時類失敗 → 自動 attach"
    );
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(1));
}

#[test]
fn manual_attach_during_auto_reprobe_waits_then_probes_afresh() {
    // Python：手動 attach／recover 取 probe 鎖時會等自動重探 worker 結束，再自行 `_probe_existing_bridge`；
    // 自動重探的（舊世代）結果不得回覆給手動請求。
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    let fx = advance_collect(&mut h, 4);
    let (epoch, auto_gen) = start_login(&fx).expect("自動重探");
    let (reply, fx) = h.rpc_deferred(sw_core::session_core::SessionRequest::SessionAttach);
    assert!(start_login(&fx).is_none(), "自動重探進行中：手動請求先等待");
    assert!(reply.try_recv().is_err());
    let fx = h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: auto_gen,
        result: LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        after_rx_seq: None,
    });
    let (_, manual_gen) = start_login(&fx).expect("auto 收斂後手動請求以新世代重新 probe");
    assert!(manual_gen > auto_gen);
    assert!(reply.try_recv().is_err(), "手動 probe 尚未完成前不回覆");
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: manual_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    let resp = reply
        .try_recv()
        .expect("手動 probe 完成即回覆")
        .expect("ok");
    assert_eq!(resp["ok"], PyValue::Bool(true));
    assert_eq!(h.public()["state"], PyValue::from("READY"));
}

#[test]
fn quiet_arm_during_auto_reprobe_settles_and_resumes() {
    // 審查 c11aa89_92e0223 Opus H-1：自動重探中 banner arm quiet → FSM 以原世代回報；Python `_login_tx_refused`
    // → probe_refused（ATTACHED＋PROMPT_UNAVAILABLE）＋`_finish_probe_reprobe` 記 attempt、清 inflight；手動 attach 照常回覆。
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    let fx = advance_collect(&mut h, 4);
    let (epoch, gen) = start_login(&fx).expect("自動重探");
    h.rx(b"\r\nU-Boot 2024.04\r\n");
    let (reply, fx) = h.rpc_deferred(sw_core::session_core::SessionRequest::SessionAttach);
    assert!(start_login(&fx).is_none());
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::Aborted(sw_core::login_fsm::LoginAbort::Cancelled),
        after_rx_seq: None,
    });
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("ATTACHED"));
    assert_eq!(p["last_error"], PyValue::from("PROMPT_UNAVAILABLE"));
    assert_eq!(p["reprobe_attempts"], PyValue::from(1));
    assert!(matches!(p["next_reprobe_at"], PyValue::Float(_)));
    // quiet 中手動 attach 不送 probe、直接回覆（`_probe_existing_bridge` quiet gate）。
    assert!(reply.try_recv().is_ok(), "手動 SessionAttach 須回覆");
    // quiet 到期且 RX 安靜後恢復重探。
    let fx = advance_collect(&mut h, 200);
    assert!(start_login(&fx).is_some(), "quiet 到期後恢復自動重探");
}

#[test]
fn quiet_arm_during_auto_reprobe_ready_result_is_ready() {
    // 審查 92e0223_76de0cf d5b2dd6-1 的原期望（Python `_probe_existing_bridge` 只依 probe 實際結果收斂；probe 期間 banner
    // 才 arm、FSM 仍回 ok → READY＋confirm_ready，#139）依 OD-35（2026-10-28）被已核准 SC-30 取代（非削弱）：
    // arm 當下即取消自動重探並以 quiet 拒絕收斂（記 attempt、#162 pending 保留），之後抵達的舊世代 Ready 被丟棄。
    // nodeid 已入 L1 鎖，名稱為歷史名稱。
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    let fx = advance_collect(&mut h, 4);
    let (epoch, gen) = start_login(&fx).expect("自動重探");
    h.rx(b"\r\nU-Boot 2024.04\r\n");
    assert_eq!(h.public()["ready_reconfirm_pending"], PyValue::Bool(true));
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("ATTACHED"));
    assert_eq!(p["last_error"], PyValue::from("PROMPT_UNAVAILABLE"));
    assert_eq!(p["ready_reconfirm_pending"], PyValue::Bool(true), "不得解除 #162 gate");
    assert_eq!(p["reprobe_attempts"], PyValue::from(1));
}

#[test]
fn quiet_arm_during_auto_reprobe_not_ready_keeps_failure_code() {
    // OD-35（SC-30）：原期望「舊世代 NotReady 的失敗碼照套用」被取代——arm 當下已以 quiet 拒絕收斂
    // （`PROMPT_UNAVAILABLE`、attempt 記一次），之後抵達的舊世代結果被丟棄、不再記第二次 attempt。名稱為歷史名稱。
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    let fx = advance_collect(&mut h, 4);
    let (epoch, gen) = start_login(&fx).expect("自動重探");
    h.rx(b"\r\nU-Boot 2024.04\r\n");
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::NotReady("READY_NONCE_TIMEOUT".into()),
        after_rx_seq: None,
    });
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("ATTACHED"));
    assert_eq!(p["last_error"], PyValue::from("PROMPT_UNAVAILABLE"));
    assert_eq!(p["reprobe_attempts"], PyValue::from(1));
}

#[test]
fn reprobe_tick_while_manual_probe_busy_advances_next_reprobe_at() {
    // 審查 92e0223_76de0cf d5b2dd6-3（L-3 回歸）：手動 attach 持有 probe 時 `_prepare_reprobe_locked` 照常排程，
    // worker 取不到 probe 鎖才跳過——`next_reprobe_at` 前移、不起新的 StartLogin。
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    assert_eq!(h.public()["next_reprobe_at"], PyValue::Null);
    let (_reply, fx) = h.rpc_deferred(sw_core::session_core::SessionRequest::SessionAttach);
    assert!(start_login(&fx).is_some(), "手動再探起 run");
    let fx = advance_collect(&mut h, 4);
    assert!(
        start_login(&fx).is_none(),
        "probe 被占用：不起新的 StartLogin"
    );
    assert!(
        matches!(h.public()["next_reprobe_at"], PyValue::Float(_)),
        "prepare 照常排程 next_reprobe_at"
    );
}

#[test]
fn wp56_reprobe_tick_holds_confirm_probe_during_boot_evidence_wait() {
    // WP5-6 第 3 項（G8，#243）接線：1 s tick（`reprobe_tick`）→ `reprobe::prepare` 傳入同一份 `QuietState`。
    // `origin/main:sw_core/session_manager.py:2218-2223`：等待中不排確認 probe、不排 backoff、不增加 attempts；
    // 寬限到期（`now >= boot_evidence_wait_until`）後下一個 tick 恢復原規劃（`test_no_banner_confirms_after_grace`）。
    // 本項尚未接 reboot 路徑的 `begin`（後續子項），等待期限以 test-fakes hook 直接設定。
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_ready();
    h.rx(b"\r\nU-Boot 2024.04\r\n");
    h.rx(b"root@prplOS:~# "); // prompt 解除 quiet、保留 pending（等同非同步 reboot 後的過渡態）
    assert_eq!(h.public()["ready_reconfirm_pending"], PyValue::Bool(true));
    let deadline = h.core.quiet_for_test().deadline;
    let until = h.clock.mono_ns() + 60_000_000_000;
    h.core.set_boot_evidence_wait_until_for_test(until);

    // RX 閒置 ≥3 s 後，寬限內每個 tick 都不得起確認 probe。
    let fx = advance_collect(&mut h, 59);
    assert!(
        start_login(&fx).is_none(),
        "等待中 tick 不得送確認 probe"
    );
    assert!(h.clock.mono_ns() < until);
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("READY"));
    assert_eq!(p["ready_reconfirm_pending"], PyValue::Bool(true));
    assert_eq!(p["reprobe_attempts"], PyValue::from(0), "不增加 attempts");
    assert_eq!(p["next_reprobe_at"], PyValue::Null, "不排 backoff");
    assert_eq!(p["reprobe_exhausted"], PyValue::Bool(false));
    assert_eq!(p["boot_evidence_wait_remaining_s"], PyValue::Float(1.0));
    assert_eq!(h.core.quiet_for_test().attempts, 0, "不增加 reconfirm attempts");

    // 恰好到期的 tick 恢復確認 probe；reconfirm deadline 不因等待延長。
    let fx = advance_collect(&mut h, 1);
    assert_eq!(h.clock.mono_ns(), until);
    assert!(start_login(&fx).is_some(), "寬限到期後照常排確認 probe");
    assert_eq!(h.public()["boot_evidence_wait_remaining_s"], PyValue::Null);
    assert_eq!(h.core.quiet_for_test().deadline, deadline);
}

const WP56_UNLOCK_PROFILE: &str = "profiles:\n  c:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    console_unlock_env: SW_T_UNLOCK\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: c, act_no: 1, alias: c+1, device_by_id: /s/by-id/usb-A}\n";
const WP56_PASSTHROUGH_PROFILE: &str = "profiles:\n  u:\n    platform: passthrough\n    prompt_regex: '=> '\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: u, act_no: 1, alias: u+1, device_by_id: /s/by-id/usb-A}\n";
const WP56_GRACE_NS: u64 = 60_000_000_000;

fn wp56_self_test() -> sw_core::session_core::SessionRequest {
    sw_core::session_core::SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    }
}

fn wp56_has_self_test_probe(effs: &[Effect]) -> bool {
    effs.iter().any(|e| {
        matches!(
            e,
            Effect::StartOp {
                spec: sw_core::op_runner::OpSpec::SelfTestProbe { .. },
                ..
            }
        )
    })
}

fn wp56_has_start_op(effs: &[Effect]) -> bool {
    effs.iter().any(|e| matches!(e, Effect::StartOp { .. }))
}

/// 以 test-fakes hook 建立自「現在」起算 60 s 的證據等待（reboot 路徑的 `begin` 屬後續子項），回傳期限。
fn wp56_begin_wait(h: &mut CoreHarness) -> u64 {
    let until = h.clock.mono_ns() + WP56_GRACE_NS;
    h.core.set_boot_evidence_wait_until_for_test(until);
    until
}

#[test]
fn wp56_probe_existing_bridge_is_noop_during_wait() {
    // WP5-6 第 4 項（G8，#243）：`origin/main:sw_core/session_manager.py:4746-4753`——`_probe_existing_bridge`
    // 於 quiet 或證據等待有效時不送 probe TX、不開新登入世代；非 READY 誠實回報 PROMPT_UNAVAILABLE。
    // 手動 attach（`:3952`）與非 force recover（`:7998`）兩個 ATTACHED 入口共用此 gate。
    use sw_core::session_core::SessionRequest;
    let recover = || SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    };

    // 對照組：同一輸入未進等待時，手動 attach／recover 都會起 probe（證明下方的零 probe 來自等待守衛）。
    for (name, req) in [("attach", SessionRequest::SessionAttach), ("recover", recover())] {
        let mut h = CoreHarness::new(PRPL_PROFILE);
        h.to_attached(Some("READY_NONCE_TIMEOUT"));
        let (_reply, fx) = h.rpc_deferred(req);
        assert!(start_login(&fx).is_some(), "{name}：未等待時照常 probe");
    }

    for (name, req) in [("attach", SessionRequest::SessionAttach), ("recover", recover())] {
        let mut h = CoreHarness::new(PRPL_PROFILE);
        h.to_attached(Some("READY_NONCE_TIMEOUT"));
        let until = wp56_begin_wait(&mut h);
        let gen_before = h.core.generations().fsm_gen;
        let (reply, fx) = h.rpc_deferred(req);
        assert!(start_login(&fx).is_none(), "{name}：等待中不得起 probe");
        assert!(!wp56_has_start_op(&fx), "{name}：等待中不得有任何 TX op");
        let resp = reply
            .try_recv()
            .unwrap_or_else(|e| panic!("{name}：零 probe 時同步回覆：{e:?}"))
            .expect("ok");
        assert_eq!(
            h.core.generations().fsm_gen,
            gen_before,
            "{name}：不開新登入世代（`_begin_login_run_locked` 未執行）"
        );
        let p = h.public();
        assert_eq!(p["state"], PyValue::from("ATTACHED"));
        assert_eq!(p["last_error"], PyValue::from("PROMPT_UNAVAILABLE"), "{name}");
        assert_eq!(p["boot_evidence_wait_remaining_s"], PyValue::Float(60.0));
        assert_eq!(p["reprobe_attempts"], PyValue::from(0), "{name}：不加 attempts");
        assert_eq!(p["next_reprobe_at"], PyValue::Null, "{name}：不排 backoff");
        assert_eq!(resp["error_code"], PyValue::from("SESSION_NOT_READY"));
        assert_eq!(resp["last_error"], PyValue::from("PROMPT_UNAVAILABLE"));
        if name == "recover" {
            assert_eq!(resp["action"], PyValue::from("REPROBE"));
            assert_eq!(resp["recovered"], PyValue::Bool(false));
        }
        assert_eq!(h.core.quiet_for_test().boot_evidence_wait_until, until, "{name}：等待不被消耗");

        // 寬限恰好到期（`now >= until`）：同一入口恢復 probe。
        h.clock.advance(Duration::from_nanos(WP56_GRACE_NS));
        assert_eq!(h.clock.mono_ns(), until);
        let req = if name == "attach" {
            SessionRequest::SessionAttach
        } else {
            recover()
        };
        let (_reply, fx) = h.rpc_deferred(req);
        assert!(start_login(&fx).is_some(), "{name}：寬限到期後恢復 probe");
    }
}

#[test]
fn wp56_self_test_during_wait_returns_autoboot_quiet() {
    // WP5-6 第 4 項（G8，#243）：`origin/main:sw_core/session_manager.py:7816`——READY 且 quiet 或等待有效 →
    // `AUTOBOOT_QUIET`／`wait`，不送 nonce probe；分類優先序不變（PASSTHROUGH 與 ATTACHED 分支在前）。
    // 健康 READY bridge，banner＋prompt 後 quiet 已清、pending 保留（非同步 reboot 後的過渡態）。
    let setup = |h: &mut CoreHarness| {
        h.to_ready();
        h.rx(b"\r\nU-Boot 2024.04\r\n");
        h.rx(b"root@prplOS:~# ");
        assert!(!h.core.quiet_for_test().quiet_active(h.clock.mono_ns()));
        assert_eq!(h.public()["ready_reconfirm_pending"], PyValue::Bool(true));
    };

    // 對照組：同一狀態未進等待時，self-test 送 nonce probe。
    let mut h = CoreHarness::new(PRPL_PROFILE);
    setup(&mut h);
    let (_reply, fx) = h.rpc_deferred(wp56_self_test());
    assert!(wp56_has_self_test_probe(&fx), "未等待時照常送 self-test probe");

    let mut h = CoreHarness::new(PRPL_PROFILE);
    setup(&mut h);
    wp56_begin_wait(&mut h);
    let (reply, fx) = h.rpc_deferred(wp56_self_test());
    assert!(!wp56_has_self_test_probe(&fx), "等待中不得送 self-test probe");
    assert!(!wp56_has_start_op(&fx));
    let r = reply
        .try_recv()
        .expect("零 probe 時同步回覆")
        .expect("ok");
    assert_eq!(r["classification"], PyValue::from("AUTOBOOT_QUIET"));
    assert_eq!(r["recommended_action"], PyValue::from("wait"));
    assert_eq!(
        r.0.keys().cloned().collect::<Vec<_>>(),
        [
            "ok",
            "classification",
            "session",
            "recommended_action",
            "interactive_owner",
            "human_attached",
            "human_active",
            "recovery_mode",
            "command_capable"
        ],
        "與 quiet 分支同一形狀（Python 同一個 dict 字面量）"
    );
    let session = match &r["session"] {
        PyValue::Dict(d) => d.clone(),
        other => panic!("session 不是 object：{other:?}"),
    };
    assert_eq!(session["state"], PyValue::from("READY"));
    assert_eq!(session["boot_quiet_remaining_s"], PyValue::Null, "quiet 已清，分類來自等待");
    assert_eq!(session["boot_evidence_wait_remaining_s"], PyValue::Float(60.0));
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("READY"));
    assert_eq!(p["last_error"], PyValue::Null);
    assert_eq!(p["ready_reconfirm_pending"], PyValue::Bool(true));

    // 寬限恰好到期：恢復 nonce probe。
    h.clock.advance(Duration::from_nanos(WP56_GRACE_NS));
    let (_reply, fx) = h.rpc_deferred(wp56_self_test());
    assert!(wp56_has_self_test_probe(&fx), "寬限到期後恢復 self-test probe");

    // passthrough 反向斷言（SC-35）：READY＋等待仍回 PASSTHROUGH／none，零 probe（不另設 gate）。
    let mut h = CoreHarness::new(WP56_PASSTHROUGH_PROFILE);
    h.to_attached(None);
    assert_eq!(h.core.state(), SessionState::Attached);
    advance_collect(&mut h, 31);
    assert_eq!(h.core.state(), SessionState::Ready, "passthrough 安靜 30 s 升 READY");
    wp56_begin_wait(&mut h);
    let (resp, fx) = h.rpc_full(wp56_self_test());
    let r = resp.expect("ok");
    assert_eq!(r["classification"], PyValue::from("PASSTHROUGH"));
    assert_eq!(r["recommended_action"], PyValue::from("none"));
    assert!(!wp56_has_start_op(&fx));
}

#[test]
fn wp56_unlock_profile_wait_is_not_exempt() {
    // WP5-6 第 4 項（G8，#243）：`origin/main:sw_core/session_manager.py:4746`——console unlock 只豁免 quiet
    // （`_boot_quiet_blocks_probe` `:1888-1890`），`boot_evidence_wait_active()` 另以 `or` 判定、不受豁免。
    // banner 先 note 解除等待、再 arm quiet（`:4560-4564`）：之後只剩 quiet 條件，unlock 恢復豁免。
    use sw_core::session_core::SessionRequest;
    let mut h = CoreHarness::new(WP56_UNLOCK_PROFILE);
    h.set_env("SW_T_UNLOCK", "k");
    h.to_attached(Some("PROMPT_UNAVAILABLE"));

    wp56_begin_wait(&mut h);
    let gen_before = h.core.generations().fsm_gen;
    let (reply, fx) = h.rpc_deferred(SessionRequest::SessionAttach);
    assert!(start_login(&fx).is_none(), "unlock profile 等待中仍不得起 probe");
    assert!(!wp56_has_start_op(&fx));
    reply
        .try_recv()
        .expect("零 probe 時同步回覆")
        .expect("ok");
    assert_eq!(h.core.generations().fsm_gen, gen_before);
    assert_eq!(h.public()["last_error"], PyValue::from("PROMPT_UNAVAILABLE"));

    // banner：等待解除、quiet 重臂；unlock 對 quiet 的豁免恢復 → 手動 attach 起 unlock 登入 probe。
    h.rx(b"\r\nU-Boot 2024.04\r\n");
    let p = h.public();
    assert_eq!(p["boot_evidence_wait_remaining_s"], PyValue::Null, "banner 解除等待");
    assert_eq!(p["boot_quiet_remaining_s"], PyValue::Float(180.0), "banner 重臂 quiet");
    let (_reply, fx) = h.rpc_deferred(SessionRequest::SessionAttach);
    assert!(
        start_login(&fx).is_some(),
        "banner 後只剩 quiet 條件：unlock profile 照原豁免起 probe"
    );
}

/// wp510 第 13 項：DETACHED 逾時類失敗的自動 attach 遇未確認關閉的 by_id。Python `_prepare_reprobe_locked` 已設
/// ATTACHING＋last_error=None 並記 attempt（`origin/main:sw_core/session_manager.py:2248-2252`），`reconcile_readiness`
/// 的 `_spawn_attach` 因 `_draining_by_ids` 早退、不開埠（`:2513-2515`、`:4113-4114`）。
// BC-20 之後，Rust 正式路徑無法到達這個前置；本節點以注入方式驗證防禦性處理。
#[test]
fn wp510_review7_detached_reprobe_attach_blocked_by_unconfirmed_close() {
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    h.bridge_ok();
    let (epoch, gen) = (h.epoch(), h.core.generations().fsm_gen);
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::Failed("CUSTOM_PROMPT_TIMEOUT".into()),
        after_rx_seq: None,
    });
    let (stop_epoch, stop) = h.pending_stop();
    h.receipt(stop_epoch, stop).feed();
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    h.unconfirmed.insert(DEVICE_BY_ID);
    let fx = advance_collect(&mut h, 4);
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::OpenBridge { .. })),
        "未確認關閉的 by_id 不得自動開埠"
    );
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    assert_eq!(h.public()["last_error"], PyValue::Null);
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(1));
}

// ── OD-81／DF-27（docs/rust-refactor/reviews/rulings/s2.md「OD-81」）：登入後命令逾時的完整重探生命週期。
// Python 基線：attach 登入（`_attach_by_id` 的 ensure_ready）回 `POST_LOGIN_CMD_TIMEOUT`（`origin/main:sw_core/login_fsm.py:174`）
// → 關 bridge、DETACHED；`_is_reprobe_prompt_error`（`origin/main:sw_core/session_manager.py:2112-2136`）不含此碼 → 永不重探。
// OD-81 仍要求 Rust 沿用既有退避重探；BC-20 取代「先 drain、DETACHED、重開 bridge」描述，改為原 bridge 上 probe，
// 依 RX idle 與 2／4／8／15 s 退避、共用最多 10 次預算；最後完成 ready nonce 驗證才回 READY。Python 斷言維持原樣。

const DF27_PROFILE: &str = "profiles:\n  b:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    post_login_cmd: sh\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: b, act_no: 1, alias: b+1, device_by_id: /s/by-id/usb-A}\n";
const DF27_D6_PROFILE: &str = "profiles:\n  b:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    post_login_cmd: sh\n    ready_probe: 'echo __READY__${nonce}'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: b, act_no: 1, alias: b+1, device_by_id: /s/by-id/usb-A}\n";
const D6_NONCE_ACTOR_PROFILE: &str = "profiles:\n  b:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    ready_probe: 'echo __READY__${nonce}'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: b, act_no: 1, alias: b+1, device_by_id: /s/by-id/usb-A}\n";
const DF27: &str = "POST_LOGIN_CMD_TIMEOUT";
const SEC: u64 = 1_000_000_000;

fn df27_open_count(effs: &[Effect]) -> usize {
    effs.iter()
        .filter(|e| matches!(e, Effect::OpenBridge { .. }))
        .count()
}

/// 任何 TX 類效果（系統登入、前景／背景 op、human 轉送）。
fn df27_has_tx(effs: &[Effect]) -> bool {
    effs.iter().any(|e| {
        matches!(
            e,
            Effect::StartLogin { .. } | Effect::StartOp { .. } | Effect::HumanTx { .. }
        )
    })
}

/// agent `command.submit`：非 READY 必須同步拒絕且零 TX。
fn df27_assert_submit_rejected(h: &mut CoreHarness, ctx: &str) {
    let (resp, fx) = h.rpc_full(sw_core::session_core::SessionRequest::Submit(agent_submit(
        "echo df27-must-not-tx",
    )));
    let resp = resp.unwrap_or_else(|e| panic!("{ctx}：submit 不應拋例外：{e:?}"));
    assert_eq!(resp["ok"], PyValue::Bool(false), "{ctx}：submit 必須被拒：{resp:?}");
    assert!(!df27_has_tx(&fx), "{ctx}：被拒的 agent 請求不得產生 TX 效果");
}

/// 原 bridge 上的自動 probe 回 `Failed(POST_LOGIN_CMD_TIMEOUT)`，保留 epoch 與 generation。
fn df27_fail_probe(h: &mut CoreHarness, epoch: u64, gen: u64, ctx: &str) {
    let fx = h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::Failed(DF27.into()),
        after_rx_seq: None,
    });
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::BeginDrain { .. } | Effect::OpenBridge { .. })),
        "{ctx}：readiness 失敗必須保留原 bridge，不 drain／重新開埠"
    );
    assert_eq!(h.core.state(), SessionState::Attached, "{ctx}：失敗應精確停 ATTACHED");
    assert_eq!(h.epoch(), epoch, "{ctx}：epoch 不變");
    assert_eq!(h.core.generations().bridge_generation, 1, "{ctx}：原 bridge 只採納一次");
    assert_eq!(h.public()["last_error"], PyValue::from(DF27), "{ctx}");
}

/// 由真登入 FSM 驗證 nonce＋prompt；錯 nonce 與缺 nonce 都必須留在原 bridge 的 ATTACHED。
fn df27_actor_nonce_handshake() {
    let rig = ActorRig::new(D6_NONCE_ACTOR_PROFILE);
    rig.dev.on_tx_match("^$", Box::new(|_| b"root@t:/# ".to_vec()));
    let response_index = AtomicUsize::new(0);
    rig.dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(move |line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            let nonce = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .chars()
                .take_while(|ch| ch.is_ascii_hexdigit())
                .collect::<String>();
            match response_index.fetch_add(1, Ordering::SeqCst) {
                0 => b"__READY__deadbeef\r\nroot@t:/# ".to_vec(),
                1 => b"root@t:/# ".to_vec(),
                _ => format!("__READY__{nonce}\r\nroot@t:/# ").into_bytes(),
            }
        }),
    );
    let rig = rig.attach();
    rig.wait_state("ATTACHED");
    let initial = rig.get_state();
    assert_eq!(initial.get("last_error"), Some(&PyValue::from("READY_NONCE_TIMEOUT")));
    assert_eq!(initial.get("bridge_generation"), Some(&PyValue::from(1)));
    assert_eq!(rig.dev.open_count(), 1, "nonce 失敗保留原 UART handle");
    assert_eq!(rig.dev.close_count(), 0, "nonce 失敗不關閉 bridge");

    let before_rejected_agent = rig.dev.tx_len();
    let rejected = rig.request(SessionRequest::Submit(agent_submit("echo must-not-tx")));
    assert_eq!(rejected.get("error_code"), Some(&PyValue::from("SESSION_NOT_READY")));
    assert_eq!(rig.dev.tx_len(), before_rejected_agent, "拒絕 agent 命令須零 TX");

    let recovered = rig.request(SessionRequest::Recover {
        timeout_s: 5.0,
        force: false,
    });
    assert_eq!(recovered.get("ok"), Some(&PyValue::Bool(true)), "缺少 nonce 的 probe：{recovered:?}");
    let after = rig.get_state();
    assert_eq!(after.get("state"), Some(&PyValue::from("ATTACHED")), "缺少 nonce 時不得 READY");
    assert_eq!(after.get("last_error"), Some(&PyValue::from("READY_NONCE_TIMEOUT")));
    assert_eq!(after.get("bridge_generation"), initial.get("bridge_generation"));
    assert_eq!(rig.dev.open_count(), 1, "缺少 nonce 時沿用原 handle");
    assert_eq!(rig.dev.close_count(), 0, "缺少 nonce 時不 drain bridge");

    let recovered = rig.request(SessionRequest::Recover {
        timeout_s: 5.0,
        force: false,
    });
    assert_eq!(recovered.get("ok"), Some(&PyValue::Bool(true)), "正確 nonce probe：{recovered:?}");
    let ready = rig.get_state();
    assert_eq!(ready.get("state"), Some(&PyValue::from("READY")));
    assert_eq!(ready.get("last_error"), Some(&PyValue::Null));
    assert_eq!(ready.get("bridge_generation"), initial.get("bridge_generation"));
    assert_eq!(rig.dev.open_count(), 1, "nonce 成功仍沿用原 handle");
    assert_eq!(rig.dev.close_count(), 0, "nonce 成功前後沒有 drain");
}

/// 推進至同一 bridge 上的第一次自動 probe，回傳秒數、epoch 與 generation。
fn df27_secs_until_probe(h: &mut CoreHarness, max_s: u64, ctx: &str) -> (u64, u64, u64) {
    for s in 1..=max_s {
        let fx = h.advance(Duration::from_secs(1));
        assert!(
            !fx.iter().any(|e| matches!(e, Effect::OpenBridge { .. } | Effect::StartOp { .. })),
            "{ctx}：保留 bridge 的等待期間不得重開埠或送 agent TX"
        );
        if let Some((epoch, gen)) = start_login(&fx) {
            return (s, epoch, gen);
        }
    }
    panic!("{ctx}：{max_s} s 內未在原 bridge 上重新 probe");
}

#[test]
fn df27_failed_login_drains_then_retries_to_ready() {
    let mut h = CoreHarness::new(DF27_D6_PROFILE);
    h.attach_device();
    let fx = h.bridge_ok();
    let (epoch, gen) = start_login(&fx).expect("首次 attach 起登入");
    // 登入期間的 RX（post_login_cmd 的 echo）：reader 先寫共享視窗再投遞 data lane；RX idle 由此起算。
    let t0 = h.clock.mono_ns();
    h.rx.append(b"sh\r\n", t0, epoch, 9_001);
    h.rx(b"sh\r\n");
    df27_fail_probe(&mut h, epoch, gen, "初次 attach 失敗");
    let p = h.public();
    assert_eq!(p["last_error"], PyValue::from(DF27));
    assert_eq!(p["reprobe_attempts"], PyValue::from(0));
    assert_eq!(p["next_reprobe_at"], PyValue::Null);
    assert_eq!(p["state"], PyValue::from("ATTACHED"));
    df27_assert_submit_rejected(&mut h, "保留 bridge 的 ATTACHED");

    // 首次重試：依既有 RX idle（≥3 s，`REPROBE_RX_IDLE_S`）語意，在最後一筆 RX 後第一個合格 tick probe 原橋。
    let (waited, probe_epoch, probe_gen) = df27_secs_until_probe(&mut h, 30, "首次重試");
    assert_eq!(h.clock.mono_ns(), t0 + 3 * SEC, "首次重試應落在 RX idle 3 s 的第一個 tick（等了 {waited} s）");
    assert_eq!(probe_epoch, epoch);
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("ATTACHED"));
    assert_eq!(p["last_error"], PyValue::from(DF27));
    assert_eq!(p["reprobe_attempts"], PyValue::from(0), "啟動 probe 不計失敗次數");
    assert_eq!(p["bridge_generation"], PyValue::from(1));
    df27_assert_submit_rejected(&mut h, "probe 在途");
    let fx = advance_collect(&mut h, 5);
    assert!(start_login(&fx).is_none(), "probe 在途不得另起登入");
    assert_eq!(df27_open_count(&fx), 0, "probe 在途不得重開橋");

    // 連續失敗沿原 bridge 記一次 attempt；後續間隔仍是 2／4／8／15 秒。
    df27_fail_probe(&mut h, probe_epoch, probe_gen, "第 1 次原橋 probe");
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(1));
    for (attempt, gap) in [(2i64, 2u64), (3, 4), (4, 8)] {
        let ctx = format!("第 {attempt} 次重試");
        let (waited, next_epoch, next_gen) = df27_secs_until_probe(&mut h, 30, &ctx);
        assert_eq!(waited, gap, "{ctx}：原橋 probe 間隔應為退避 {gap} s");
        assert_eq!(next_epoch, epoch, "{ctx}：不重開 bridge");
        assert_eq!(h.public()["reprobe_attempts"], PyValue::from(attempt - 1));
        df27_fail_probe(&mut h, next_epoch, next_gen, &ctx);
        assert_eq!(h.public()["reprobe_attempts"], PyValue::from(attempt), "{ctx}");
    }

    // 最後一次：沿用原 bridge，登入在途期間不重開、不起第二個登入；nonce 驗證成功後才 READY。
    let (waited, ready_epoch, ready_gen) = df27_secs_until_probe(&mut h, 30, "最後一次重試");
    assert_eq!(waited, 15, "最後一次 probe 間隔應保留 15 s 上限");
    assert_eq!(ready_epoch, epoch);
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(4));
    let fx = advance_collect(&mut h, 20);
    assert_eq!(df27_open_count(&fx), 0, "登入在途不得重開橋");
    assert!(start_login(&fx).is_none(), "登入在途不得另起登入");
    df27_assert_submit_rejected(&mut h, "登入在途");
    assert_eq!(ready_epoch, epoch, "等待實際 nonce FSM 時仍為原 bridge epoch");
    assert_eq!(ready_gen, h.core.generations().fsm_gen, "最後一次 readiness run 世代仍有效");
    assert_eq!(h.core.state(), SessionState::Attached, "CoreHarness 不得用合成 Ready 代替 nonce 驗證");
    assert_eq!(h.core.generations().bridge_generation, 1);
    df27_actor_nonce_handshake();

    // ActorRig 上方已實跑錯誤／缺少／正確 nonce 對照；此原始 CoreHarness 繼續完成同一重試歷程，
    // 鎖定成功後的狀態清理，避免 nonce 對照取代原本的 cleanup 斷言。
    h.feed(ControlEvent::LoginFinished {
        epoch: ready_epoch,
        fsm_gen: ready_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    let ready = h.public();
    assert_eq!(ready["state"], PyValue::from("READY"));
    assert_eq!(ready["last_error"], PyValue::Null);
    assert_eq!(ready["reprobe_attempts"], PyValue::from(0));
    assert_eq!(ready["next_reprobe_at"], PyValue::Null);
    assert_eq!(ready["reprobe_exhausted"], PyValue::Bool(false));
    assert_eq!(ready["bridge_generation"], PyValue::from(1));
}

#[test]
fn df27_attached_post_login_timeout_reprobes_existing_bridge_to_ready() {
    // DF-27 的 ATTACHED 路徑：既有 bridge 自動重探（`_probe_existing_bridge`）的登入回 `Failed(POST_LOGIN_CMD_TIMEOUT)`
    // → 停 ATTACHED（不 drain）、`_finish_probe_reprobe` 記一次 attempt；之後依 backoff（2 s）與 RX idle 再排 probe，成功回 READY。
    // Python 基線此時 `_is_reprobe_prompt_error("ATTACHED", "POST_LOGIN_CMD_TIMEOUT")` 為 False，不再重探。
    let mut h = CoreHarness::new(DF27_PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    let fx = advance_collect(&mut h, 4);
    let (epoch, gen) = start_login(&fx).expect("ATTACHED＋PROMPT_UNAVAILABLE → 自動重探");
    let fx = h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::Failed(DF27.into()),
        after_rx_seq: None,
    });
    assert!(
        !fx.iter().any(|e| matches!(e, Effect::BeginDrain { .. })),
        "既有 bridge 重探失敗停 ATTACHED、不 drain"
    );
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("ATTACHED"));
    assert_eq!(p["last_error"], PyValue::from(DF27));
    assert_eq!(p["reprobe_attempts"], PyValue::from(1));
    df27_assert_submit_rejected(&mut h, "ATTACHED＋DF-27");
    // backoff(0)=2 s：1 s 後不排、2 s 時排下一次 probe（同一 bridge，不重新開橋）。
    let fx = advance_collect(&mut h, 1);
    assert!(start_login(&fx).is_none(), "未到退避期限不得 probe");
    let fx = advance_collect(&mut h, 1);
    assert_eq!(df27_open_count(&fx), 0, "ATTACHED 重探沿用既有 bridge");
    let (epoch, gen) = start_login(&fx).expect("DF-27：ATTACHED＋POST_LOGIN_CMD_TIMEOUT 應依退避重探");
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("READY"));
    assert_eq!(p["last_error"], PyValue::Null);
    assert_eq!(p["reprobe_attempts"], PyValue::from(0));
    assert_eq!(p["next_reprobe_at"], PyValue::Null);
}

// ── issue 361 R361-4（OD-121 D2 b）：log 不停時的有界重探接線（情況表 E7、E8）。

const I361_LOG: &[u8] = b"[    5.0] eth0: link up\r\n";
/// `T_busy`：PRPL_PROFILE 的 `timeout_s` 為 2 s，取下限 30 s。
const I361_T_BUSY: Duration = Duration::from_secs(30);
const I361_STEP: Duration = Duration::from_millis(50);

/// 每推進 50 ms 注入一行 log，直到 `d`；回傳期間的效果。
fn i361_advance_with_log(h: &mut CoreHarness, d: Duration) -> Vec<Effect> {
    let mut all = Vec::new();
    let mut left = d;
    while left > Duration::ZERO {
        let step = left.min(I361_STEP);
        left -= step;
        all.extend(h.advance(step));
        all.extend(h.rx(I361_LOG));
    }
    all
}

fn i361_login_count(fx: &[Effect]) -> usize {
    fx.iter()
        .filter(|e| matches!(e, Effect::StartLogin { .. }))
        .count()
}

fn i361_finish(h: &mut CoreHarness, run: (u64, u64), result: LoginOutcome) {
    h.feed(ControlEvent::LoginFinished {
        epoch: run.0,
        fsm_gen: run.1,
        result,
        after_rx_seq: None,
    });
}

/// 從失敗起一直有 log：恰好在 `T_busy` 發起一次重探。
fn i361_next_busy_probe(h: &mut CoreHarness, what: &str) -> (u64, u64) {
    let fx = i361_advance_with_log(h, I361_T_BUSY - I361_STEP);
    assert_eq!(i361_login_count(&fx), 0, "{what}：T_busy 之前不得重探");
    let fx = i361_advance_with_log(h, I361_STEP);
    assert_eq!(i361_login_count(&fx), 1, "{what}：T_busy 到期恰好一次");
    start_login(&fx).unwrap()
}

#[test]
fn i361_core_busy_rx_auto_reprobe_reaches_ready() {
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("READY_PROMPT_TIMEOUT"));
    h.rx(I361_LOG);
    let run = i361_next_busy_probe(&mut h, "第 1 次");
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(0), "完成才計次");
    i361_finish(&mut h, run, LoginOutcome::Ready);
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("READY"));
    assert_eq!(p["last_error"], PyValue::Null);
    assert_eq!(p["reprobe_attempts"], PyValue::from(0));
    assert_eq!(p["next_reprobe_at"], PyValue::Null);
}

/// issue 458：命令逾時後救援沒有取得 prompt（`PROMPT_TIMEOUT`），log 不停時也要能自動恢復。
#[test]
fn i458_core_busy_rx_after_command_timeout_reaches_ready() {
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("PROMPT_TIMEOUT"));
    h.rx(I361_LOG);
    let run = i361_next_busy_probe(&mut h, "命令逾時");
    i361_finish(&mut h, run, LoginOutcome::Ready);
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("READY"));
    assert_eq!(p["last_error"], PyValue::Null);
}

#[test]
fn i361_core_busy_rx_reprobe_failure_backs_off() {
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("READY_PROMPT_TIMEOUT"));
    h.rx(I361_LOG);
    for k in 1..=3i64 {
        let run = i361_next_busy_probe(&mut h, &format!("第 {k} 次"));
        i361_finish(&mut h, run, LoginOutcome::Failed("READY_PROMPT_TIMEOUT".into()));
        let p = h.public();
        assert_eq!(p["state"], PyValue::from("ATTACHED"));
        assert_eq!(p["last_error"], PyValue::from("READY_PROMPT_TIMEOUT"));
        assert_eq!(p["reprobe_attempts"], PyValue::from(k));
    }
    let fx = i361_advance_with_log(&mut h, Duration::from_secs(120));
    assert_eq!(i361_login_count(&fx), 0, "N_busy 用完、RX 不靜默：不再重探");
    assert_eq!(h.public()["reprobe_exhausted"], PyValue::Bool(false));

    // RX 靜默滿 3 s：回到原本的靜默閘；失敗後 log 又不停，另起一段。
    let fx = advance_collect(&mut h, 3);
    assert_eq!(i361_login_count(&fx), 1, "靜默後照原規則重探");
    i361_finish(
        &mut h,
        start_login(&fx).unwrap(),
        LoginOutcome::Failed("READY_PROMPT_TIMEOUT".into()),
    );
    h.rx(I361_LOG);
    i361_next_busy_probe(&mut h, "靜默後的新一段");
}

#[test]
fn i361_core_busy_rx_probe_skipped_while_manual_attach_does_not_consume_n_busy() {
    // 手動 attach 占用 probe 期間，重探規劃會被跳過；沒有真的送出的規劃不得消耗 N_busy。
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("READY_PROMPT_TIMEOUT"));
    h.rx(I361_LOG);
    let (_reply, fx) = h.rpc_deferred(SessionRequest::SessionAttach);
    let manual = start_login(&fx).expect("手動 attach 起 probe");
    let fx = i361_advance_with_log(&mut h, Duration::from_secs(120));
    assert_eq!(i361_login_count(&fx), 0, "probe 被占用");
    i361_finish(&mut h, manual, LoginOutcome::Failed("READY_PROMPT_TIMEOUT".into()));
    for k in 1..=3 {
        let run = i361_next_busy_probe(&mut h, &format!("手動 probe 失敗後第 {k} 次"));
        i361_finish(&mut h, run, LoginOutcome::Failed("READY_PROMPT_TIMEOUT".into()));
    }
}

/// 半行／在途 human 行期間 log 不停：零 StartLogin，計數不變。
fn i361_assert_no_busy_probe(h: &mut CoreHarness, d: Duration, what: &str) {
    let before = h.public();
    let fx = i361_advance_with_log(h, d);
    assert_eq!(i361_login_count(&fx), 0, "{what}：不得重探");
    let after = h.public();
    for key in ["state", "last_error", "reprobe_attempts", "next_reprobe_at", "reprobe_exhausted"] {
        assert_eq!(after[key], before[key], "{what}：{key} 不得變動");
    }
}

#[test]
fn i361_core_busy_rx_waits_for_half_line_after_human_active_window() {
    // human 打了 `echo unfinished` 沒按 Enter，停手超過 60 s（human_active 已過）：半行仍在途，重探等於替人按 Enter。
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("READY_PROMPT_TIMEOUT"));
    h.rx(I361_LOG);
    h.attach_pty_console("c1", true);
    h.input("c1", b"echo unfinished");
    let clock = h.clock.clone();
    h.rx.record_human_tx_for_test(b"echo unfinished", &*clock);
    i361_assert_no_busy_probe(&mut h, Duration::from_secs(120), "半行在途");
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(0));

    // 半行結束：T_busy 早已計滿，下一個 tick 就重探；N_busy 沒有被消耗（仍可連續 3 次）。
    h.rx.record_human_tx_for_test(b"\x15", &*clock);
    let fx = i361_advance_with_log(&mut h, I361_STEP);
    assert_eq!(i361_login_count(&fx), 1, "半行清掉後照一般條件重探");
    let run = start_login(&fx).unwrap();
    i361_finish(&mut h, run, LoginOutcome::Failed("READY_PROMPT_TIMEOUT".into()));
    for k in 2..=3 {
        let run = i361_next_busy_probe(&mut h, &format!("第 {k} 次"));
        i361_finish(&mut h, run, LoginOutcome::Failed("READY_PROMPT_TIMEOUT".into()));
    }
}

#[test]
fn i361_core_busy_rx_waits_for_human_line_in_flight() {
    // 已按 Enter、還沒看到 prompt：human 行在途。
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("READY_PROMPT_TIMEOUT"));
    h.rx(I361_LOG);
    let clock = h.clock.clone();
    h.rx.open_human_line_for_test(&*clock);
    assert!(!h.rx.human_tx_state().raw_line_open, "前置：不是半行");
    i361_assert_no_busy_probe(&mut h, Duration::from_secs(90), "human 行在途");
    h.rx.zero_human_lines_for_test();
    let fx = i361_advance_with_log(&mut h, I361_STEP);
    assert_eq!(i361_login_count(&fx), 1, "human 行結束後照一般條件重探");
}

#[test]
fn i361_core_busy_rx_cancelled_by_human_line_consumes_nothing() {
    // 規劃之後、第一個 TX 之前才出現 human 行：登入執行緒取消（零 TX），不計次、不重新計滿 T_busy。
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("READY_PROMPT_TIMEOUT"));
    h.rx(I361_LOG);
    let run = i361_next_busy_probe(&mut h, "第 1 次");
    let clock = h.clock.clone();
    h.rx.record_human_tx_for_test(b"x", &*clock);
    i361_finish(&mut h, run, LoginOutcome::Aborted(LoginAbort::HumanLine));
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("ATTACHED"));
    assert_eq!(p["last_error"], PyValue::from("READY_PROMPT_TIMEOUT"), "錯誤碼不變");
    assert_eq!(p["reprobe_attempts"], PyValue::from(0), "不消耗總預算");
    assert_eq!(p["next_reprobe_at"], PyValue::Null, "不排退避");
    i361_assert_no_busy_probe(&mut h, Duration::from_secs(40), "半行在途");

    h.rx.record_human_tx_for_test(b"\x15", &*clock);
    let fx = i361_advance_with_log(&mut h, I361_STEP);
    assert_eq!(i361_login_count(&fx), 1, "不必重新計滿 T_busy");
    i361_finish(
        &mut h,
        start_login(&fx).unwrap(),
        LoginOutcome::Failed("READY_PROMPT_TIMEOUT".into()),
    );
    for k in 2..=3 {
        let run = i361_next_busy_probe(&mut h, &format!("取消的那次不算，第 {k} 次"));
        i361_finish(&mut h, run, LoginOutcome::Failed("READY_PROMPT_TIMEOUT".into()));
    }
}

#[test]
fn i361_core_idle_rx_reprobe_ignores_half_line_as_before() {
    // 守門：RX 靜默滿 3 s 的既有重探不看半行（human_active 過後），行為不變。
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("READY_PROMPT_TIMEOUT"));
    h.rx(I361_LOG);
    let clock = h.clock.clone();
    h.rx.record_human_tx_for_test(b"echo unfinished", &*clock);
    assert!(h.rx.human_tx_state().raw_line_open);
    let fx = advance_collect(&mut h, 3);
    assert_eq!(i361_login_count(&fx), 1);
}

#[test]
fn i361_core_busy_rx_waits_for_half_line_after_console_left() {
    // 打了半行就關掉 minicom：peer 不在線，human_active 立即不成立，半行仍留在板子上。
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("READY_PROMPT_TIMEOUT"));
    h.rx(I361_LOG);
    h.attach_pty_console("c1", true);
    h.input("c1", b"echo unfinished");
    let clock = h.clock.clone();
    h.rx.record_human_tx_for_test(b"echo unfinished", &*clock);
    h.disconnect("c1");
    i361_assert_no_busy_probe(&mut h, Duration::from_secs(45), "console 已離線、半行仍在");
    assert!(h.rx.human_tx_state().raw_line_open);
}

const I361_LOGIN_PROFILE: &str = "profiles:\n  r:\n    platform: prpl\n    prompt_regex: '(?m)^root@prplOS:.*# '\n    login_regex: '(?mi)^login:\\s*$'\n    password_regex: '(?mi)^password:\\s*$'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: r, act_no: 1, alias: r+1, device_by_id: /s/by-id/usb-A}\n";

fn i361_open_agent_lease(h: &mut CoreHarness) {
    let now = h.clock.mono_ns();
    let epoch = h.epoch();
    h.rx.append(b"\r\nlogin: ", now, epoch, 9_999);
    h.rx(b"\r\nlogin: ");
    let opened = h
        .rpc(SessionRequest::InteractiveOpen {
            owner: "agent:a".into(),
            timeout_s: 40.0,
            command: String::new(),
            allow_attached: true,
        })
        .expect("interactive_open");
    assert_eq!(opened["ok"], PyValue::Bool(true), "{opened:?}");
}

#[test]
fn i361_core_busy_rx_waits_for_agent_interactive_lease() {
    // agent 以 ATTACHED 救援 lease 手動登入中：log 不停的重探不得插進來送 TX。lease 到期後照一般條件重探。
    let mut h = CoreHarness::new(I361_LOGIN_PROFILE);
    h.to_attached(Some("LOGIN_PROMPT_TIMEOUT"));
    i361_open_agent_lease(&mut h);
    i361_assert_no_busy_probe(&mut h, Duration::from_secs(39), "agent lease 有效");
    let fx = i361_advance_with_log(&mut h, Duration::from_secs(2));
    assert_eq!(i361_login_count(&fx), 1, "lease 到期後重探");
    i361_finish(
        &mut h,
        start_login(&fx).unwrap(),
        LoginOutcome::Failed("LOGIN_PROMPT_TIMEOUT".into()),
    );
    assert_eq!(h.public()["reprobe_attempts"], PyValue::from(1), "只計實際送出的一次");
}

#[test]
fn i361_core_idle_rx_reprobe_ignores_agent_lease_as_before() {
    // 守門：RX 靜默的既有重探不看 agent lease，行為不變。
    let mut h = CoreHarness::new(I361_LOGIN_PROFILE);
    h.to_attached(Some("LOGIN_PROMPT_TIMEOUT"));
    i361_open_agent_lease(&mut h);
    assert_eq!(i361_login_count(&advance_collect(&mut h, 3)), 1);
}
