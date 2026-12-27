//! P7 Task 7（08-slice23-login-events.md）：SC-30——會擋 probe 的 quiet arm 當下取消進行中的 login run 並收斂
//! （OD-35，2026-10-28 擁有者裁決維持 SC-30）。Python 基線不取消（attach thread 照常寫終態），此為已核准的
//! Rust-only 行為（`contracts/behavior_changes.yaml` SC-30）。取消訊號經 `RxShared::cancel_login_runs`：run 端
//! 在 StartLogin 後以 `RunCancel::new(&rx)` 建立的旗標於 arm 同一事件內轉真。
#![cfg(feature = "test-fakes")]

mod common;
mod support;

use std::time::Duration;

use support::*;
use sw_core::login_fsm::LoginOutcome;
use sw_core::mailbox::ControlEvent;
use sw_core::op_runner::OpOutcome;
use sw_core::session_core::{Effect, SessionRequest, SessionState};
use sw_core::uart_bridge::RunCancel;
use sw_pal::traits::Clock;
use sw_proto::pyjson::PyValue;

const BANNER: &[u8] = b"\r\nU-Boot 2024.04 (Oct 01 2024)\r\n";
const UNLOCK_PROFILE: &str = "profiles:\n  c:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    console_unlock_env: SW_T_UNLOCK\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: c, act_no: 1, alias: c+1, device_by_id: /s/by-id/usb-A}\n";
const GENERAL_CREDENTIALS_PROFILE: &str = "profiles:\n  c:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    login_regex: ''\n    password_regex: '$^'\n    ready_probe: 'echo __READY__${nonce}'\n    user_env: SW_T_USER\n    pass_env: SW_T_PASS\n    env_file: /nonexistent/i268.env\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: c, act_no: 1, alias: c+1, device_by_id: /s/by-id/usb-A}\n";

fn start_login(effs: &[Effect]) -> Option<(u64, u64)> {
    effs.iter().find_map(|e| match e {
        Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
        _ => None,
    })
}

fn finish(h: &mut CoreHarness, epoch: u64, fsm_gen: u64, result: LoginOutcome) -> Vec<Effect> {
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result,
        after_rx_seq: None,
    })
}

fn advance_collect(h: &mut CoreHarness, secs: u64) -> Vec<Effect> {
    let mut fx = Vec::new();
    for _ in 0..secs {
        fx.extend(h.advance(Duration::from_secs(1)));
    }
    fx
}

#[test]
fn manual_reprobe_banner_cancels_run_and_late_ready_is_ignored_sc30() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("SHELL_PROMPT_TIMEOUT"));
    let (reply, fx) = h.rpc_deferred(SessionRequest::SessionAttach);
    let (epoch, gen) = start_login(&fx).expect("ATTACHED 的 SessionAttach 起再探 run");
    let cancel = RunCancel::new(&h.rx);
    assert!(!cancel.is_triggered());
    h.rx(BANNER);
    assert!(cancel.is_triggered(), "arm 同一事件內取消 run");
    let r = reply
        .try_recv()
        .expect("等待者於 arm 同一事件回覆")
        .expect("ok");
    assert_eq!(r["error_code"], PyValue::from("SESSION_NOT_READY"));
    assert_eq!(r["last_error"], PyValue::from("PROMPT_UNAVAILABLE"));
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("ATTACHED"));
    assert_eq!(p["last_error"], PyValue::from("PROMPT_UNAVAILABLE"));
    assert_eq!(p["last_error_detail"], PyValue::Null);
    // banner 之前 run 已取得、此時才抵達的 Ready：不得推 READY、不得解除 #162 gate。
    assert!(finish(&mut h, epoch, gen, LoginOutcome::Ready).is_empty());
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("ATTACHED"));
    assert_eq!(p["ready_reconfirm_pending"], PyValue::Bool(true));
}

#[test]
fn attach_login_banner_cancels_run_and_adopts_bridge_sc30() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.attach_device();
    let fx = h.bridge_ok();
    let (epoch, gen) = start_login(&fx).expect("attach 起 login run");
    let cancel = RunCancel::new(&h.rx);
    h.rx(BANNER);
    assert!(cancel.is_triggered());
    assert_eq!(h.core.state(), SessionState::Attached, "不得停在 ATTACHING");
    assert_ne!(h.core.generations().bridge_generation, 0, "bridge 已採用");
    assert!(finish(&mut h, epoch, gen, LoginOutcome::Ready).is_empty());
    assert_eq!(h.core.state(), SessionState::Attached);
}

#[test]
fn ready_reconfirm_probe_banner_keeps_ready_and_gate_sc30() {
    // READY＋pending 的確認 probe（自動重探）進行中再見 banner：取消 run、state 維持 READY、pending 保留
    // （#162 gate 不因 banner 前取得的 Ready 而解除）。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.rx(BANNER);
    assert_eq!(h.public()["ready_reconfirm_pending"], PyValue::Bool(true));
    let fx = advance_collect(&mut h, 190);
    let (epoch, gen) = start_login(&fx).expect("quiet 到期後起 READY 再確認 probe");
    let cancel = RunCancel::new(&h.rx);
    h.rx(BANNER);
    assert!(cancel.is_triggered(), "再確認 probe 被 banner 取消");
    assert!(finish(&mut h, epoch, gen, LoginOutcome::Ready).is_empty());
    let p = h.public();
    assert_eq!(p["state"], PyValue::from("READY"));
    assert_eq!(p["ready_reconfirm_pending"], PyValue::Bool(true), "不得解除 #162 gate");
    assert_ne!(p["boot_quiet_remaining_s"], PyValue::Null);
}

#[test]
fn reboot_recovery_banner_returns_to_wait_loop_sc30() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let started = h.start_foreground_command("reboot");
    let epoch = h.epoch();
    h.feed(ControlEvent::UartTxCompleted {
        epoch,
        op_id: started.op_id,
        confirmed_bytes: 7,
        unknown: false,
    });
    let mut fx = h.feed(ControlEvent::OpFinished {
        op_id: started.op_id,
        epoch,
        outcome: OpOutcome::RebootExpected,
        after_rx_seq: None,
    });
    assert_eq!(h.core.state(), SessionState::Recovering);
    fx.extend(h.rx(b"\r\nroot@t:/# "));
    fx.extend(advance_collect(&mut h, 2));
    let (epoch, gen) = start_login(&fx).expect("reboot recovery 起 ensure_ready");
    let cancel = RunCancel::new(&h.rx);
    h.rx(BANNER);
    assert!(cancel.is_triggered(), "reboot recovery 的 run 被取消");
    assert!(finish(&mut h, epoch, gen, LoginOutcome::Ready).is_empty());
    assert_eq!(h.core.state(), SessionState::Recovering, "回等待迴圈，不推 READY");
    // quiet 解除（prompt）後迴圈重新起 run，該 run 的 Ready 才推 READY。
    let mut fx = h.rx(b"\r\nroot@t:/# ");
    fx.extend(advance_collect(&mut h, 3));
    let (epoch2, gen2) = start_login(&fx).expect("quiet 解除後重新 ensure_ready");
    assert!(gen2 > gen);
    finish(&mut h, epoch2, gen2, LoginOutcome::Ready);
    assert_eq!(h.core.state(), SessionState::Ready);
}

#[test]
fn console_unlock_banner_does_not_cancel_run() {
    // console unlock：`boot_quiet_blocks_probe` 為假——不取消、fence 世代不推進，run 完成照常 READY（SC-30 範圍外）。
    let mut h = CoreHarness::new(UNLOCK_PROFILE);
    h.set_env("SW_T_UNLOCK", "k");
    h.attach_device();
    let fx = h.bridge_ok();
    let (epoch, gen) = start_login(&fx).expect("unlock profile 起 login run");
    let cancel = RunCancel::new(&h.rx);
    h.rx(BANNER);
    assert!(!cancel.is_triggered(), "console unlock 的 arm 不取消 run");
    assert_eq!(h.core.state(), SessionState::Attaching);
    finish(&mut h, epoch, gen, LoginOutcome::Ready);
    assert_eq!(h.core.state(), SessionState::Ready);
}

#[test]
fn bc19_missing_unlock_terminal_keeps_bridge() {
    let mut h = CoreHarness::new(UNLOCK_PROFILE);
    h.attach_device();
    let fx = h.bridge_ok();
    let (epoch, gen) = start_login(&fx).expect("console unlock 使用登入 run");
    assert!(fx.iter().any(|effect| matches!(
        effect,
        Effect::StartLogin {
            plan: sw_core::login_fsm::LoginPlan::VerifyUnlockedConsole { .. },
            ..
        }
    )));

    let effects = finish(
        &mut h,
        epoch,
        gen,
        LoginOutcome::CredentialsUnresolved {
            reason: "key_absent",
            env_file: "/s21.env".into(),
        },
    );
    assert_eq!(h.core.state(), SessionState::Attached);
    assert_ne!(h.core.generations().bridge_generation, 0, "保留已開啟的 bridge");
    assert_eq!(h.public()["last_error"], PyValue::from("CREDENTIALS_UNRESOLVED"));
    assert_eq!(h.public()["last_error_detail"], PyValue::Null);
    assert_eq!(effects.len(), 2, "一次 META 與一次 WARNING，沒有 LoginFailed stop");
    assert!(matches!(&effects[0], Effect::WalMeta { .. }));
    assert!(matches!(&effects[1], Effect::Warn(_)));
    assert!(finish(
        &mut h,
        epoch,
        gen,
        LoginOutcome::CredentialsUnresolved {
            reason: "key_absent",
            env_file: "/s21.env".into(),
        },
    )
    .is_empty(), "過期／重複完成事件不得再次告警");

    // 自動重探也必須把被動觀察的無證據結果收斂成掛橋終態，且終態不再排下一次重探。
    let mut reprobe = CoreHarness::new(UNLOCK_PROFILE);
    reprobe.to_attached(Some("PROMPT_UNAVAILABLE"));
    let fx = advance_collect(&mut reprobe, 4);
    let (reprobe_epoch, reprobe_gen) = start_login(&fx).expect("排定自動重探");
    assert!(fx.iter().any(|effect| matches!(
        effect,
        Effect::StartLogin {
            plan: sw_core::login_fsm::LoginPlan::VerifyUnlockedConsole { .. },
            ..
        }
    )));
    finish(
        &mut reprobe,
        reprobe_epoch,
        reprobe_gen,
        LoginOutcome::CredentialsUnresolved {
            reason: "key_absent",
            env_file: "/s21.env".into(),
        },
    );
    assert_eq!(reprobe.core.state(), SessionState::Attached);
    assert_eq!(reprobe.public()["last_error"], PyValue::from("CREDENTIALS_UNRESOLVED"));
    assert_eq!(reprobe.public()["last_error_detail"], PyValue::Null);
    assert!(start_login(&advance_collect(&mut reprobe, 20)).is_none());

    let mut bootloader = CoreHarness::new(UNLOCK_PROFILE);
    bootloader.to_attached(Some("PROMPT_UNAVAILABLE"));
    let fx = advance_collect(&mut bootloader, 4);
    let (boot_epoch, boot_gen) = start_login(&fx).expect("排定第二次自動重探");
    let now = bootloader.clock.mono_ns();
    bootloader.rx.append(b"\r\n=> ", now, boot_epoch, 99_999);
    finish(
        &mut bootloader,
        boot_epoch,
        boot_gen,
        LoginOutcome::CredentialsUnresolved {
            reason: "key_absent",
            env_file: "/s21.env".into(),
        },
    );
    assert_eq!(bootloader.core.state(), SessionState::Attached);
    assert_eq!(bootloader.public()["last_error"], PyValue::from("CREDENTIALS_UNRESOLVED"));
    assert_eq!(bootloader.public()["last_error_detail"], PyValue::Null);
}

#[test]
fn bc19_reboot_recovery_uses_console_observation() {
    let start_reboot = |h: &mut CoreHarness| {
        h.to_ready();
        let started = h.start_foreground_command("reboot");
        let epoch = h.epoch();
        h.feed(ControlEvent::UartTxCompleted {
            epoch,
            op_id: started.op_id,
            confirmed_bytes: 7,
            unknown: false,
        });
        let mut effects = h.feed(ControlEvent::OpFinished {
            op_id: started.op_id,
            epoch,
            outcome: OpOutcome::RebootExpected,
            after_rx_seq: None,
        });
        assert_eq!(h.core.state(), SessionState::Recovering);
        effects.extend(h.rx(b"\r\nroot@t:/# "));
        effects.extend(advance_collect(h, 2));
        let (epoch, gen) = start_login(&effects).expect("reboot recovery 啟動登入 run");
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::StartLogin {
                plan: sw_core::login_fsm::LoginPlan::VerifyUnlockedConsole { .. },
                ..
            }
        )), "reboot recovery 必須採用缺 secret 觀察計畫");
        (epoch, gen)
    };

    let mut ready = CoreHarness::new(UNLOCK_PROFILE);
    let (epoch, gen) = start_reboot(&mut ready);
    finish(&mut ready, epoch, gen, LoginOutcome::Ready);
    assert_eq!(ready.core.state(), SessionState::Ready, "READY 驗證成功才清除 gate");
    assert_eq!(ready.public()["last_error"], PyValue::Null);

    let mut locked = CoreHarness::new(UNLOCK_PROFILE);
    let (epoch, gen) = start_reboot(&mut locked);
    finish(
        &mut locked,
        epoch,
        gen,
        LoginOutcome::CredentialsUnresolved {
            reason: "key_absent",
            env_file: String::new(),
        },
    );
    assert_eq!(locked.core.state(), SessionState::Attached);
    assert_eq!(locked.public()["last_error"], PyValue::from("CREDENTIALS_UNRESOLVED"));
    assert_eq!(locked.public()["last_error_detail"], PyValue::Null);

    // 一般帳密缺失仍走原 reboot recovery gate，即使 login_regex 沒設定也不可落入 EnsureReady。
    let mut general_profile = profile_from_yaml(GENERAL_CREDENTIALS_PROFILE);
    general_profile.template.login_regex.clear();
    let mut general = CoreHarness::new_with_profile(general_profile);
    general.set_env("SW_T_USER", "root");
    general.set_env("SW_T_PASS", "pw");
    general.to_ready();
    general
        .env
        .vars
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    let started = general.start_foreground_command("reboot");
    let epoch = general.epoch();
    general.feed(ControlEvent::UartTxCompleted {
        epoch,
        op_id: started.op_id,
        confirmed_bytes: 7,
        unknown: false,
    });
    let mut effects = general.feed(ControlEvent::OpFinished {
        op_id: started.op_id,
        epoch,
        outcome: OpOutcome::RebootExpected,
        after_rx_seq: None,
    });
    assert_eq!(general.core.state(), SessionState::Recovering);
    effects.extend(general.rx(b"\r\nroot@t:/# "));
    effects.extend(advance_collect(&mut general, 2));
    assert!(start_login(&effects).is_none(), "一般未解析帳密必須在 recovery gate 終止");
    assert_eq!(general.core.state(), SessionState::Attached);
    assert_eq!(general.public()["last_error"], PyValue::from("CREDENTIALS_UNRESOLVED"));
    assert_eq!(general.public()["last_error_detail"], PyValue::Null);
}

#[test]
fn bc19_stale_console_observation_cannot_set_ready() {
    // 同 epoch：舊缺 secret 觀察先取消收尾，再開始第二個真正的 VerifyUnlockedConsole。
    let mut same_epoch = CoreHarness::new(UNLOCK_PROFILE);
    same_epoch.to_attached(Some("CREDENTIALS_UNRESOLVED"));
    let (old_waiter, fx) = same_epoch.rpc_deferred(SessionRequest::SessionAttach);
    let (epoch, gen1) = start_login(&fx).expect("第一個缺 secret 觀察 run");
    assert!(fx.iter().any(|effect| matches!(
        effect,
        Effect::StartLogin {
            plan: sw_core::login_fsm::LoginPlan::VerifyUnlockedConsole { .. },
            ..
        }
    )));
    finish(
        &mut same_epoch,
        epoch,
        gen1,
        LoginOutcome::Aborted(sw_core::login_fsm::LoginAbort::Cancelled),
    );
    assert!(old_waiter.try_recv().is_ok(), "舊 run 結束時先結算舊 waiter");

    let (new_waiter, fx) = same_epoch.rpc_deferred(SessionRequest::SessionAttach);
    let (_, gen2) = start_login(&fx).expect("第二個缺 secret 觀察 run");
    assert!(gen2 > gen1);
    assert!(fx.iter().any(|effect| matches!(
        effect,
        Effect::StartLogin {
            plan: sw_core::login_fsm::LoginPlan::VerifyUnlockedConsole { .. },
            ..
        }
    )));
    assert!(finish(&mut same_epoch, epoch, gen1, LoginOutcome::Ready).is_empty());
    assert_eq!(same_epoch.core.state(), SessionState::Attached, "舊 fsm_gen 不得推 READY");
    assert!(new_waiter.try_recv().is_err(), "舊 fsm_gen 不得回覆新 waiter");
    finish(&mut same_epoch, epoch, gen2, LoginOutcome::Ready);
    assert_eq!(same_epoch.core.state(), SessionState::Ready);
    assert_eq!(
        new_waiter.try_recv().expect("新 waiter").expect("ok")["ok"],
        PyValue::Bool(true)
    );

    // 新 epoch：用同一個缺 secret 計畫開新 bridge，舊 bridge 的 Ready 不得污染新 waiter。
    let mut new_epoch = CoreHarness::new(UNLOCK_PROFILE);
    new_epoch.to_attached(Some("CREDENTIALS_UNRESOLVED"));
    let old_epoch = new_epoch.epoch();
    let (old_waiter, fx) = new_epoch.rpc_deferred(SessionRequest::SessionAttach);
    let (observed_epoch, old_gen) = start_login(&fx).expect("舊 bridge 缺 secret 觀察 run");
    assert_eq!(observed_epoch, old_epoch);
    assert!(fx.iter().any(|effect| matches!(
        effect,
        Effect::StartLogin {
            plan: sw_core::login_fsm::LoginPlan::VerifyUnlockedConsole { .. },
            ..
        }
    )));
    new_epoch.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: sw_core::mailbox::DetachReason::Removed,
    });
    let (stop_epoch, stop_id) = new_epoch.pending_stop();
    new_epoch.receipt(stop_epoch, stop_id).feed();
    assert_eq!(new_epoch.core.state(), SessionState::Detached);
    assert!(old_waiter.try_recv().is_ok(), "舊 bridge 關閉時結算舊 waiter");

    new_epoch.attach_device();
    let fx = new_epoch.bridge_ok();
    let (current_epoch, attach_gen) = start_login(&fx).expect("新 bridge 初次 attach run");
    assert_ne!(current_epoch, old_epoch);
    finish(
        &mut new_epoch,
        current_epoch,
        attach_gen,
        LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
    );
    assert_eq!(new_epoch.core.state(), SessionState::Attached);

    let (new_waiter, fx) = new_epoch.rpc_deferred(SessionRequest::SessionAttach);
    let (reprobe_epoch, new_gen) = start_login(&fx).expect("新 bridge 缺 secret 觀察 run");
    assert_eq!(reprobe_epoch, current_epoch);
    assert!(fx.iter().any(|effect| matches!(
        effect,
        Effect::StartLogin {
            plan: sw_core::login_fsm::LoginPlan::VerifyUnlockedConsole { .. },
            ..
        }
    )));
    assert!(finish(&mut new_epoch, old_epoch, old_gen, LoginOutcome::Ready).is_empty());
    assert_eq!(new_epoch.core.state(), SessionState::Attached, "舊 epoch 不得推 READY");
    assert!(new_waiter.try_recv().is_err(), "舊 epoch 不得回覆新 waiter");
    finish(&mut new_epoch, current_epoch, new_gen, LoginOutcome::Ready);
    assert_eq!(new_epoch.core.state(), SessionState::Ready);
    assert_eq!(
        new_waiter.try_recv().expect("新 bridge waiter").expect("ok")["ok"],
        PyValue::Bool(true)
    );
}

#[test]
fn rx_cancel_login_runs_wakes_waiter_and_spares_later_runs() {
    // `RxShared::cancel_login_runs`：既存 RunCancel 轉真、等待中的 `wait_for_regex_cancellable` 立即回 Cancelled；
    // 之後新建的 RunCancel（arm 之後才起的 run）不受影響。
    use std::sync::Arc;
    use sw_core::uart_bridge::{RxShared, WaitOutcome};
    let rx = RxShared::new(4096, 0);
    let clock: Arc<dyn sw_pal::traits::Clock> = sw_pal::native().clock;
    let re = sw_proto::pyre::compile("never-matches", Default::default()).expect("regex");
    let old = RunCancel::new(&rx);
    let waiter = {
        let (rx, old, clock) = (rx.clone(), old.clone(), clock.clone());
        std::thread::spawn(move || {
            let t0 = std::time::Instant::now();
            let out = rx.wait_for_regex_cancellable(&re, None, Duration::from_secs(10), &*clock, &old);
            (out, t0.elapsed())
        })
    };
    std::thread::sleep(Duration::from_millis(50));
    rx.cancel_login_runs();
    let (out, elapsed) = waiter.join().unwrap();
    assert_eq!(out, WaitOutcome::Cancelled);
    assert!(elapsed < Duration::from_secs(2), "取消須立即喚醒：{elapsed:?}");
    assert!(old.is_triggered());
    assert!(!RunCancel::new(&rx).is_triggered(), "取消後新建的 run 不受影響");
}

#[test]
fn attach_state_result_mapping() {
    // P7 Task 17 `attach_state_result_mapping`（Python `_attach_state_result`，SC-34）：bridge 存在時
    // FLASHING → FLASHING_BUSY；RECOVERING（無 pending drain）→ SESSION_RECOVERING；ATTACHED 再探失敗
    // READY_NONCE_TIMEOUT → SESSION_NOT_READY＋last_error＋last_error_detail（＝session 快照）。
    use sw_proto::pyjson::PyDict;
    let keys = |d: &PyDict| d.0.keys().cloned().collect::<Vec<_>>();
    // FLASHING
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.force_state(SessionState::Flashing);
    let r = h.rpc(SessionRequest::SessionAttach).expect("ok");
    assert_eq!(keys(&r), ["ok", "error_code", "session"]);
    assert_eq!(r["error_code"], PyValue::from("FLASHING_BUSY"));
    // RECOVERING（reboot recovery 等待中）
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let started = h.start_foreground_command("reboot");
    let epoch = h.epoch();
    h.feed(ControlEvent::UartTxCompleted {
        epoch,
        op_id: started.op_id,
        confirmed_bytes: 7,
        unknown: false,
    });
    h.feed(ControlEvent::OpFinished {
        op_id: started.op_id,
        epoch,
        outcome: OpOutcome::RebootExpected,
        after_rx_seq: None,
    });
    assert_eq!(h.core.state(), SessionState::Recovering);
    let r = h.rpc(SessionRequest::SessionAttach).expect("ok");
    assert_eq!(keys(&r), ["ok", "error_code", "session"]);
    assert_eq!(r["error_code"], PyValue::from("SESSION_RECOVERING"));
    // ATTACHED 再探 READY_NONCE_TIMEOUT
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("SHELL_PROMPT_TIMEOUT"));
    let (reply, fx) = h.rpc_deferred(SessionRequest::SessionAttach);
    let (epoch, gen) = start_login(&fx).expect("再探");
    finish(&mut h, epoch, gen, LoginOutcome::NotReady("READY_NONCE_TIMEOUT".into()));
    let r = reply.try_recv().expect("回覆").expect("ok");
    assert_eq!(
        keys(&r),
        ["ok", "error_code", "last_error", "last_error_detail", "session"]
    );
    assert_eq!(r["error_code"], PyValue::from("SESSION_NOT_READY"));
    assert_eq!(r["last_error"], PyValue::from("READY_NONCE_TIMEOUT"));
    let PyValue::Dict(s) = &r["session"] else { panic!("session") };
    // detail＝`login_error_detail(rx tail)`；CoreHarness 不經 reader 寫 RxShared 視窗（tail 空 → None，同 Python
    // `if not tail: None`），此處只鎖「頂層與 session 快照同值」。
    assert_eq!(r["last_error_detail"], s["last_error_detail"]);
}

#[test]
fn stale_reboot_recovery_result_after_sc30_does_not_hijack_new_run() {
    // 審查 27b5bf4_030d294 P7-030d294-1：取消 run A（g1）後 quiet 解除、run B（g2）起跑，A 的舊 Ready 才抵達——
    // 須丟棄：維持 RECOVERING、run B 保留，只有 B 的結果能推 READY。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let started = h.start_foreground_command("reboot");
    let epoch = h.epoch();
    h.feed(ControlEvent::UartTxCompleted {
        epoch,
        op_id: started.op_id,
        confirmed_bytes: 7,
        unknown: false,
    });
    let mut fx = h.feed(ControlEvent::OpFinished {
        op_id: started.op_id,
        epoch,
        outcome: OpOutcome::RebootExpected,
        after_rx_seq: None,
    });
    fx.extend(h.rx(b"\r\nroot@t:/# "));
    fx.extend(advance_collect(&mut h, 2));
    let (epoch, g1) = start_login(&fx).expect("run A");
    h.rx(BANNER);
    let mut fx = h.rx(b"\r\nroot@t:/# ");
    fx.extend(advance_collect(&mut h, 3));
    let (_, g2) = start_login(&fx).expect("run B");
    assert!(g2 > g1);
    assert!(finish(&mut h, epoch, g1, LoginOutcome::Ready).is_empty(), "A 的舊結果須丟棄");
    assert_eq!(h.core.state(), SessionState::Recovering);
    finish(&mut h, epoch, g2, LoginOutcome::Ready);
    assert_eq!(h.core.state(), SessionState::Ready, "B 的結果照常套用");
}

#[test]
fn stale_manual_reprobe_result_after_sc30_does_not_answer_new_waiter() {
    // 同上，手動再探：A（g1）被 banner 取消並回覆；quiet 解除後第二個 SessionAttach 起 B（g2）；A 的舊 Ready 抵達
    // 不得回覆 B 的等待者、不得推 READY。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("SHELL_PROMPT_TIMEOUT"));
    let (first, fx) = h.rpc_deferred(SessionRequest::SessionAttach);
    let (epoch, g1) = start_login(&fx).expect("run A");
    h.rx(BANNER);
    assert!(first.try_recv().is_ok(), "A 的等待者於 arm 時回覆");
    h.rx(b"\r\nroot@t:/# ");
    assert_eq!(h.public()["boot_quiet_remaining_s"], PyValue::Null, "prompt 解除 quiet");
    let (second, fx) = h.rpc_deferred(SessionRequest::SessionAttach);
    let (_, g2) = start_login(&fx).expect("run B");
    assert!(g2 > g1);
    assert!(finish(&mut h, epoch, g1, LoginOutcome::Ready).is_empty(), "A 的舊結果須丟棄");
    assert!(second.try_recv().is_err(), "B 的等待者不得收到 A 的結果");
    assert_eq!(h.core.state(), SessionState::Attached);
    finish(&mut h, epoch, g2, LoginOutcome::Ready);
    assert_eq!(second.try_recv().expect("B 回覆").expect("ok")["ok"], PyValue::Bool(true));
    assert_eq!(h.core.state(), SessionState::Ready);
}
