//! BC-43（Rust 0.5.0 起；擁有者 2026-12-22 裁決「狀態資訊差異登記成行為變更」）：session 狀態比 Python 0.4.x
//! 多給資訊。Python 基線維持凍結（`sw_core/session_manager.py` 只在 agent 命令、救援、interactive、self-test 記
//! `last_tx_*`，只在 self-test 記 `last_probe_at`，且 login 結束後才公開連線欄位），以下只鎖 Rust 的現行行為：
//!
//! 1. `last_tx_at`／`last_tx_age_s`：TX 寫入器每處理完一筆寫入工作就更新——登入探測、human 打字、救援鍵，
//!    以及被 TX 閘拒絕、沒有寫出任何 byte 的工作。
//! 2. `last_probe_at`：bridge 接手（含零探測 TX 的 passthrough attach）、登入／重探結果（含 reboot 復原）時更新。
//! 3. ATTACHING 期間開埠後即公開 `attached_real_path`、`rx_bytes_last_10s`、`rx_rate_bps`，PTY 後端另公開
//!    `vtty`／`console_count`，TCP 後端另公開 `console_endpoint`；`console-attach` 仍回 `SESSION_NOT_READY`。

#![cfg(feature = "test-fakes")]

mod support;

use std::time::Duration;

use crossbeam_channel::bounded;
use support::*;
use sw_core::login_fsm::LoginOutcome;
use sw_core::mailbox::{ControlEvent, DetachReason};
use sw_core::op_runner::{OpOutcome, OpSpec};
use sw_core::session_core::{Effect, PtyInfo, SessionRequest, SessionState};
use sw_core::tx_writer::{FenceReject, OpId, TxClass, TxJob, TxPermit};
use sw_pal::traits::TxOutcome;
use sw_proto::pyjson::{PyDict, PyInt, PyValue};

/// `*_age_s` 欄位：浮點秒或 null。
fn age(state: &PyDict, key: &str) -> Option<f64> {
    match state.get(key) {
        Some(PyValue::Float(seconds)) => Some(*seconds),
        Some(PyValue::Null) => None,
        other => panic!("{key} 應為浮點或 null，實際 {other:?}"),
    }
}

/// 可控時鐘的 actor rig：先推進 100 s 再 attach，避免 TX 落在 mono 0（`*_age_s` 在 mono 0 回 null）。
fn ready_at_100s(rig: ActorRig) -> ActorRig {
    rig.advance(Duration::from_secs(100));
    rig.ready()
}

fn wal_tx_has(rig: &ActorRig, payload: &[u8]) -> bool {
    rig.wal_tx_payloads()
        .iter()
        .any(|p| p.as_slice() == payload)
}

fn start_login(effects: &[Effect]) -> Option<(u64, u64)> {
    effects.iter().find_map(|e| match e {
        Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
        _ => None,
    })
}

fn finish_login(h: &mut CoreHarness, run: (u64, u64), result: LoginOutcome) {
    h.feed(ControlEvent::LoginFinished {
        epoch: run.0,
        fsm_gen: run.1,
        result,
        after_rx_seq: None,
    });
}

/// `GetState` 回應內的 session（走 core 的 `public_ctx`，含 `vtty`／`console_count`／`console_endpoint`）。
fn state_of(h: &mut CoreHarness) -> PyDict {
    let reply = h.rpc(SessionRequest::GetState).expect("GetState 回覆");
    match reply.get("session") {
        Some(PyValue::Dict(session)) => session.clone(),
        other => panic!("GetState 回應應含 session，實際 {other:?}"),
    }
}

fn wall_iso_of(h: &CoreHarness) -> PyValue {
    PyValue::from(format!("wall-us-{}", h.wall_us()))
}

// ---------------------------------------------------------------------------
// 1. last_tx_at／last_tx_age_s
// ---------------------------------------------------------------------------

#[test]
fn login_probe_tx_updates_last_tx() {
    let rig = ready_at_100s(ActorRig::new_with_controlled_clock(SHELL_PROFILE));
    // 到此只有登入探測的 TX：沒有 agent 命令、interactive、self-test。
    let s = rig.get_state();
    assert_eq!(s["last_tx_at"], PyValue::from("wall-rig"));
    assert_eq!(age(&s, "last_tx_age_s"), Some(0.0));
}

#[test]
fn human_typing_updates_last_tx_and_lowers_idle_but_not_rx_age() {
    let rig = ready_at_100s(ActorRig::new_with_hub_controlled_clock(SHELL_PROFILE));
    let console = rig.attach_pty_console("c1");
    rig.advance(Duration::from_secs(60));
    // 前置：登入之後 60 s 沒有任何收送。
    let before = rig.get_state();
    assert_eq!(age(&before, "last_tx_age_s"), Some(60.0));
    assert_eq!(age(&before, "last_rx_age_s"), Some(60.0));

    console.push_input(b"x");
    rig.wait_for("human 打字的 TX 回報", |h| {
        age(&h.get_state(), "last_tx_age_s") == Some(0.0)
    });

    // DUT 什麼都沒回：idle_for_ms 被打字壓低，判斷板子有沒有反應要看 last_rx_age_s。
    let s = rig.get_state();
    assert_eq!(s["idle_for_ms"], PyValue::Int(PyInt::Small(0)));
    assert_eq!(age(&s, "last_rx_age_s"), Some(60.0));
    assert_eq!(s["activity_classification"], PyValue::from("active"));
}

#[test]
fn rescue_key_tx_updates_last_tx() {
    let rig = ready_at_100s(ActorRig::new_with_controlled_clock(SHELL_PROFILE));
    rig.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    rig.submit_with("cat", |r| r.timeout_s = 30.0);
    rig.wait_for("命令 TX 寫出", |h| wal_tx_has(h, b"cat\n"));

    // 小步推進到第一個救援鍵寫出（命令期限在命令 TX 之後才設好，一次推 30 s 可能早於期限）。
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !wal_tx_has(&rig, b"\x03") {
        assert!(std::time::Instant::now() < deadline, "等待逾時：救援鍵 TX");
        rig.advance(Duration::from_millis(500));
        std::thread::sleep(Duration::from_millis(2));
    }
    // 救援鍵距命令 TX 至少 30 s；救援鍵沒更新的話，這裡會停在 30 以上。
    rig.wait_for("救援鍵的 TX 回報", |h| {
        age(&h.get_state(), "last_tx_age_s").is_some_and(|a| a < 2.0)
    });
}

#[test]
fn tx_refused_by_fence_with_zero_bytes_still_updates_last_tx() {
    let rig = ready_at_100s(ActorRig::new_with_controlled_clock(SHELL_PROFILE));
    rig.advance(Duration::from_secs(60));
    assert_eq!(age(&rig.get_state(), "last_tx_age_s"), Some(60.0));
    let _ = rig.dev.take_tx();

    // 過期 epoch 的 permit：Fence 在寫出前拒絕（零 byte），寫入器照樣回報 `UartTxCompleted`。
    let (reply, report) = bounded(1);
    let handle = rig.tx_handle();
    handle
        .jobs
        .send(TxJob {
            permit: TxPermit {
                op_id: OpId(900_001),
                epoch: u64::MAX,
                owner_gen: 0,
                fsm_gen: 0,
                class: TxClass::Command,
                source: "agent".into(),
                cmd_id: None,
                log: true,
                secret_tx: None,
                input_epoch: None,
                replay_hold: None,
                probe_id: None,
            },
            payload: b"never-sent".to_vec(),
            reply,
            aggregate: None,
        })
        .expect("writer job 應可送出");
    let report = handle.wait_report(&report).expect("writer 應回傳 TxReport");
    assert_eq!(report.result.outcome, TxOutcome::NotSubmitted);
    assert_eq!(report.reject, Some(FenceReject::StaleEpoch));
    assert!(rig.dev.take_tx().is_empty(), "零 TX");

    rig.wait_for("被拒工作的 TX 回報", |h| {
        age(&h.get_state(), "last_tx_age_s") == Some(0.0)
    });
}

// ---------------------------------------------------------------------------
// 2. last_probe_at
// ---------------------------------------------------------------------------

#[test]
fn passthrough_attach_sets_last_probe_at_without_any_tx() {
    let mut h = CoreHarness::new(PASSTHROUGH_PROFILE);
    h.attach_device();
    assert_eq!(h.public()["last_probe_at"], PyValue::Null, "開埠前");
    h.bridge_ok();
    assert_eq!(h.core.state(), SessionState::Attached);
    let s = h.public();
    assert_eq!(s["last_probe_at"], wall_iso_of(&h));
    assert_eq!(s["last_tx_at"], PyValue::Null, "沒有任何 TX");
    assert!(
        h.fake_device.take_tx().is_empty(),
        "passthrough attach 零 TX"
    );
}

#[test]
fn manual_reprobe_result_updates_last_probe_at() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("SHELL_PROMPT_TIMEOUT"));
    let first = h.public()["last_probe_at"].clone();
    h.jump_wall_us(60_000_000);
    let (_reply, fx) = h.rpc_deferred(SessionRequest::SessionAttach);
    let run = start_login(&fx).expect("ATTACHED 的 SessionAttach 起再探 run");
    finish_login(
        &mut h,
        run,
        LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
    );
    let s = h.public();
    assert_eq!(s["last_probe_at"], wall_iso_of(&h));
    assert_ne!(s["last_probe_at"], first);
}

/// 手動重探得到 READY：`last_probe_at` 仍更新（不只 NotReady）。
#[test]
fn manual_reprobe_ready_result_updates_last_probe_at() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("SHELL_PROMPT_TIMEOUT"));
    let first = h.public()["last_probe_at"].clone();
    h.jump_wall_us(60_000_000);
    let (_reply, fx) = h.rpc_deferred(SessionRequest::SessionAttach);
    let run = start_login(&fx).expect("ATTACHED 的 SessionAttach 起再探 run");
    h.jump_wall_us(60_000_000);
    finish_login(&mut h, run, LoginOutcome::Ready);
    assert_eq!(h.core.state(), SessionState::Ready);
    let s = h.public();
    assert_eq!(s["last_probe_at"], wall_iso_of(&h));
    assert_ne!(s["last_probe_at"], first);
}

/// 手動重探得到 Failed：仍停在 ATTACHED，但 `last_probe_at` 照樣更新。
#[test]
fn manual_reprobe_failed_result_updates_last_probe_at() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("SHELL_PROMPT_TIMEOUT"));
    let first = h.public()["last_probe_at"].clone();
    h.jump_wall_us(60_000_000);
    let (_reply, fx) = h.rpc_deferred(SessionRequest::SessionAttach);
    let run = start_login(&fx).expect("ATTACHED 的 SessionAttach 起再探 run");
    h.jump_wall_us(60_000_000);
    finish_login(&mut h, run, LoginOutcome::Failed("LOGIN_FAILED".into()));
    assert_eq!(h.core.state(), SessionState::Attached, "再探失敗仍停 ATTACHED");
    let s = h.public();
    assert_eq!(s["last_probe_at"], wall_iso_of(&h));
    assert_ne!(s["last_probe_at"], first);
}

#[test]
fn auto_reprobe_result_updates_last_probe_at() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    let first = h.public()["last_probe_at"].clone();
    let mut run = None;
    for _ in 0..30 {
        let fx = h.advance(Duration::from_secs(1));
        run = start_login(&fx);
        if run.is_some() {
            break;
        }
    }
    let run = run.expect("ATTACHED＋PROMPT_UNAVAILABLE、RX 安靜 → tick 自動重探");
    h.jump_wall_us(60_000_000);
    finish_login(
        &mut h,
        run,
        LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
    );
    let s = h.public();
    assert_eq!(s["last_probe_at"], wall_iso_of(&h));
    assert_ne!(s["last_probe_at"], first);
}

#[test]
fn reboot_recovery_ready_updates_last_probe_at() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let first = h.public()["last_probe_at"].clone();
    let started = h.start_foreground_command("reboot");
    let epoch = h.epoch();
    h.feed(ControlEvent::UartTxCompleted {
        epoch,
        op_id: started.op_id,
        confirmed_bytes: 7,
        unknown: false,
    });
    let finished = h.feed(ControlEvent::OpFinished {
        op_id: started.op_id,
        epoch,
        outcome: OpOutcome::RebootExpected,
        after_rx_seq: None,
    });
    assert_eq!(h.core.state(), SessionState::Recovering);
    let received = h.rx(b"\r\nroot@t:/# ");
    // J24：已到期的 recovery 可由命令結束或 RX 事件啟動，不再等下一個整秒 Tick。
    let mut run = start_login(&finished).or_else(|| start_login(&received));
    for _ in 0..5 {
        if run.is_some() { break; }
        let fx = h.advance(Duration::from_secs(1));
        run = start_login(&fx);
        if run.is_some() {
            break;
        }
    }
    let run = run.expect("reboot recovery 起 ensure_ready");
    h.jump_wall_us(60_000_000);
    finish_login(&mut h, run, LoginOutcome::Ready);
    assert_eq!(h.core.state(), SessionState::Ready);
    let s = h.public();
    assert_eq!(s["last_probe_at"], wall_iso_of(&h));
    assert_ne!(s["last_probe_at"], first);
}

/// 不起任何登入探測的接手（只供 console、帳密未解析、boot quiet 中重新接上）也會更新 `last_probe_at`。
#[test]
fn zero_probe_attach_paths_still_set_last_probe_at() {
    for profile in [SHELL_NO_PROBE_PROFILE, CRED_PROFILE] {
        let mut h = CoreHarness::new(profile);
        h.attach_device();
        let fx = h.bridge_ok();
        assert!(start_login(&fx).is_none(), "不起登入探測");
        assert_eq!(h.core.state(), SessionState::Attached);
        assert_eq!(h.public()["last_probe_at"], wall_iso_of(&h));
        assert!(h.fake_device.take_tx().is_empty(), "零 TX");
    }

    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.rx(b"U-Boot 2024.01\r\n");
    let first = h.public()["last_probe_at"].clone();
    let (_cleared, _) = h.rpc_deferred(SessionRequest::Clear);
    finish_drain(&mut h);
    let _ = h.fake_device.take_tx();
    h.jump_wall_us(60_000_000);
    h.attach_device();
    h.bridge_ok();
    assert_eq!(h.core.state(), SessionState::Attached);
    let s = h.public();
    assert_eq!(s["last_probe_at"], wall_iso_of(&h));
    assert_ne!(s["last_probe_at"], first);
    assert!(h.fake_device.take_tx().is_empty(), "quiet 中零 TX");
}

/// self-test 真的送出探測時更新 `last_probe_at`（忙碌等被動回應不更新，見 `self_test_safety.rs`）。
#[test]
fn self_test_probe_updates_last_probe_at() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let first = h.public()["last_probe_at"].clone();
    h.jump_wall_us(60_000_000);
    let (_reply, fx) = h.rpc_deferred(SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    });
    assert!(
        fx.iter().any(|e| matches!(
            e,
            Effect::StartOp {
                spec: OpSpec::SelfTestProbe { .. },
                ..
            }
        )),
        "READY 的 self-test 起探測 op"
    );
    let s = h.public();
    assert_eq!(s["last_probe_at"], wall_iso_of(&h));
    assert_ne!(s["last_probe_at"], first);
}

// ---------------------------------------------------------------------------
// 3. ATTACHING 期間的連線欄位
// ---------------------------------------------------------------------------

/// 開出的 bridge 由呼叫端加上 executor 會一併預建的哨兵 PTY（PTY 後端）或 TCP 端點（TCP 後端）。
fn open_bridge(
    h: &mut CoreHarness,
    sentinel: Option<PtyInfo>,
    endpoint: Option<&str>,
) -> Vec<Effect> {
    let mut opened = h.opened_bridge(REAL_PATH);
    opened.sentinel = sentinel;
    opened.console_endpoint = endpoint.map(str::to_string);
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    })
}

fn sentinel(n: u64) -> PtyInfo {
    PtyInfo {
        token: n,
        slave_path: format!("/fake/pts/{n}"),
        client_id: format!("primary-{n}"),
    }
}

/// 帶哨兵 PTY（`/fake/pts/7`）首次接上並達 READY，供「重新接上」的情況使用。
fn ready_with_sentinel(h: &mut CoreHarness) {
    h.attach_device();
    let fx = open_bridge(h, Some(sentinel(7)), None);
    let run = start_login(&fx).expect("開埠後起登入探測");
    finish_login(h, run, LoginOutcome::Ready);
    assert_eq!(h.core.state(), SessionState::Ready);
}

fn finish_drain(h: &mut CoreHarness) {
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
}

fn assert_attaching_login_in_flight(h: &CoreHarness, s: &PyDict) {
    assert_eq!(h.core.state(), SessionState::Attaching);
    assert_eq!(s["state"], PyValue::from("ATTACHING"));
}

#[test]
fn attaching_publishes_pty_connection_fields_once_port_is_open() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.attach_device();
    let before = state_of(&mut h);
    assert_attaching_login_in_flight(&h, &before);
    assert_eq!(before["attached_real_path"], PyValue::Null);
    assert_eq!(before["vtty"], PyValue::Null);
    assert_eq!(before["console_count"], PyValue::Int(PyInt::Small(0)));
    assert_eq!(before["rx_bytes_last_10s"], PyValue::Null);
    assert_eq!(before["rx_rate_bps"], PyValue::Null);

    open_bridge(&mut h, Some(sentinel(7)), None);
    let s = state_of(&mut h);
    assert_attaching_login_in_flight(&h, &s);
    assert_eq!(s["attached_real_path"], PyValue::from(REAL_PATH));
    assert_eq!(s["vtty"], PyValue::from("/fake/pts/7"));
    assert_eq!(s["console_count"], PyValue::Int(PyInt::Small(1)));
    assert_eq!(s["rx_bytes_last_10s"], PyValue::Int(PyInt::Small(0)));
    assert_eq!(s["rx_rate_bps"], PyValue::Int(PyInt::Small(0)));
}

/// 熱插拔拔除會保留 console，重新接上時 `vtty`／`console_count` 開埠前就有值（Python 也保留）；
/// 實體路徑與 RX 欄位仍要等開埠。
#[test]
fn hot_replug_keeps_console_fields_and_publishes_path_and_rx_once_port_is_open() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    ready_with_sentinel(&mut h);
    h.feed(ControlEvent::DeviceMissing);
    h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: DetachReason::Removed,
    });
    finish_drain(&mut h);
    assert_eq!(h.core.state(), SessionState::Detached);

    h.attach_device();
    let before = state_of(&mut h);
    assert_attaching_login_in_flight(&h, &before);
    assert_eq!(before["vtty"], PyValue::from("/fake/pts/7"));
    assert_eq!(before["console_count"], PyValue::Int(PyInt::Small(1)));
    assert_eq!(before["attached_real_path"], PyValue::Null);
    assert_eq!(before["rx_bytes_last_10s"], PyValue::Null);
    assert_eq!(before["rx_rate_bps"], PyValue::Null);

    open_bridge(&mut h, Some(sentinel(9)), None);
    let s = state_of(&mut h);
    assert_attaching_login_in_flight(&h, &s);
    // 沿用原 console：新預建的哨兵 PTY 丟棄。
    assert_eq!(s["vtty"], PyValue::from("/fake/pts/7"));
    assert_eq!(s["console_count"], PyValue::Int(PyInt::Small(1)));
    assert_eq!(s["attached_real_path"], PyValue::from(REAL_PATH));
    assert_eq!(s["rx_bytes_last_10s"], PyValue::Int(PyInt::Small(0)));
    assert_eq!(s["rx_rate_bps"], PyValue::Int(PyInt::Small(0)));
}

/// `device release` 會關閉沒有人開著的 console，之後 `device attach` 重新接上時，開埠後就公開新的連線欄位。
#[test]
fn device_attach_after_release_publishes_connection_fields_once_port_is_open() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    ready_with_sentinel(&mut h);
    // issue 329（BC-39 L1）：有人開著或持有者未知的 console 在 release 時保留；本案例驗「全部關閉後重建」，
    // 故先讓哨兵過了寬限期、掃描確認沒有人開著。
    h.advance(Duration::from_secs(3));
    let now = sw_pal::traits::Clock::mono_ns(&*h.clock);
    h.feed(ControlEvent::ConsoleScan {
        scan: sw_core::human_console::ConsoleScanSnapshot {
            held: Some(Default::default()),
            taken_at: now,
        },
        source: sw_core::human_console::ScanSource::Rpc,
    });
    let (_released, _) = h.rpc_deferred(SessionRequest::Release {
        source: "cli".into(),
        reason: PyValue::Null,
    });
    finish_drain(&mut h);
    assert_eq!(h.core.state(), SessionState::Released);

    let (_attached, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    // 開埠在途時 state 仍是 RELEASED，開埠並落盤後才轉 ATTACHING。
    let before = state_of(&mut h);
    assert_eq!(before["state"], PyValue::from("RELEASED"));
    assert_eq!(before["vtty"], PyValue::Null);
    assert_eq!(before["console_count"], PyValue::Int(PyInt::Small(0)));
    assert_eq!(before["attached_real_path"], PyValue::Null);
    assert_eq!(before["rx_bytes_last_10s"], PyValue::Null);
    assert_eq!(before["rx_rate_bps"], PyValue::Null);

    open_bridge(&mut h, Some(sentinel(9)), None);
    let s = state_of(&mut h);
    assert_attaching_login_in_flight(&h, &s);
    assert_eq!(s["vtty"], PyValue::from("/fake/pts/9"));
    assert_eq!(s["console_count"], PyValue::Int(PyInt::Small(1)));
    assert_eq!(s["attached_real_path"], PyValue::from(REAL_PATH));
    assert_eq!(s["rx_bytes_last_10s"], PyValue::Int(PyInt::Small(0)));
    assert_eq!(s["rx_rate_bps"], PyValue::Int(PyInt::Small(0)));
}

#[test]
fn attaching_publishes_tcp_console_endpoint_once_port_is_open() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.set_tcp_console(true);
    h.attach_device();
    let before = state_of(&mut h);
    assert_attaching_login_in_flight(&h, &before);
    assert_eq!(before["console_endpoint"], PyValue::Null);

    open_bridge(&mut h, None, Some("127.0.0.1:50000"));
    let s = state_of(&mut h);
    assert_attaching_login_in_flight(&h, &s);
    assert_eq!(s["console_endpoint"], PyValue::from("127.0.0.1:50000"));
}

#[test]
fn console_attach_is_still_refused_while_attaching() {
    // PTY 與 TCP 兩條分支：看得到 vtty／console_endpoint 不代表能接。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.attach_device();
    open_bridge(&mut h, Some(sentinel(7)), None);
    let s = state_of(&mut h);
    assert_attaching_login_in_flight(&h, &s);
    let r = h
        .rpc(SessionRequest::ConsoleAttach {
            label: None,
            pty: Some(PtyInfo {
                token: 8,
                slave_path: "/fake/pts/8".into(),
                client_id: "human-8".into(),
            }),
        })
        .expect("console-attach 回覆");
    assert_eq!(r["error_code"], PyValue::from("SESSION_NOT_READY"));

    h.core.set_tcp_console(true);
    let r = h
        .rpc(SessionRequest::ConsoleAttach {
            label: None,
            pty: None,
        })
        .expect("TCP console-attach 回覆");
    assert_eq!(r["error_code"], PyValue::from("SESSION_NOT_READY"));
}
