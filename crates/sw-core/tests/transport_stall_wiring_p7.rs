//! P7 Task 6 接線（slice 出口「接線＋端到端驗收」發現）：`transport_stall::refine_probe_failure` 原本沒有正式呼叫端，
//! probe 失敗永遠不會翻轉為 `TRANSPORT_STALL`、也不寫 WAL META `transport_stall_suspected`
//! （Python `_refine_probe_failure`，`session_manager.py:1965`；呼叫點 `_probe_existing_bridge` `:4621`、
//! `_attach_by_id` `:4899`／`:4927`、dynamic attach `:5594`／`:5610`）。
//!
//! 本檔以 actor 層（`CoreHarness`）重現：曾有 RX、之後 RX 凍結 ≥ 30 s、probe 全程零 RX → 失敗碼翻轉為
//! `TRANSPORT_STALL`、`last_error_detail` 以 `零 RX ` 開頭、一次性 Warn＋WAL META；RX 恢復重臂後再 stall 再告警一次。
#![cfg(feature = "test-fakes")]

mod common;
mod support;

use std::time::Duration;

use support::*;
use sw_core::login_fsm::LoginOutcome;
use sw_core::mailbox::ControlEvent;
use sw_core::session_core::{Effect, SessionRequest, SessionState};
use sw_pal::traits::Clock;
use sw_proto::pyjson::PyValue;

fn start_login(effs: &[Effect]) -> Option<(u64, u64)> {
    effs.iter().find_map(|e| match e {
        Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
        _ => None,
    })
}

fn stall_metas(effs: &[Effect]) -> usize {
    effs.iter()
        .filter(|e| {
            matches!(e, Effect::WalMeta { meta, .. }
                if meta.get("event") == Some(&PyValue::from("transport_stall_suspected")))
        })
        .count()
}

fn s<'a>(d: &'a sw_proto::pyjson::PyDict, k: &str) -> Option<&'a str> {
    d.get(k).and_then(PyValue::as_str)
}

fn rx_now(h: &mut CoreHarness, bytes: &[u8], seq: u64) {
    let now = h.clock.mono_ns();
    let epoch = h.epoch();
    h.rx.append(bytes, now, epoch, seq);
    h.rx(bytes);
    h.feed(ControlEvent::SessionEventDelivered { name: "transport_recovered", delivered: true });
}

fn finish(h: &mut CoreHarness, (epoch, gen): (u64, u64)) -> Vec<Effect> {
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen,
        result: LoginOutcome::NotReady("LOGIN_PROMPT_TIMEOUT".into()),
        after_rx_seq: None,
    })
}

/// 手動 recover 起既有 bridge 再探（RX 剛到、自動 reprobe 尚未合格）；probe 期間 35 s 全程零 RX。
fn stalled_manual_reprobe(h: &mut CoreHarness, seq: u64) -> Vec<Effect> {
    rx_now(h, b"root@t:~# ", seq);
    let (_reply, fx) = h.rpc_deferred(SessionRequest::Recover {
        force: false,
        timeout_s: 10.0,
    });
    let run = start_login(&fx).expect("ATTACHED 的 recover 起再探 run");
    h.advance(Duration::from_secs(35));
    finish(h, run)
}

#[test]
fn reprobe_zero_rx_after_30s_flips_to_transport_stall_once() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("SHELL_PROMPT_TIMEOUT"));
    let fx = stalled_manual_reprobe(&mut h, 1);
    assert_eq!(h.core.state(), SessionState::Attached);
    let p = h.public();
    assert_eq!(
        s(&p, "last_error"),
        Some("TRANSPORT_STALL"),
        "probe 全程零 RX 且 RX 凍結 ≥ 30 s 應翻轉"
    );
    assert!(
        s(&p, "last_error_detail").is_some_and(|d| d.starts_with("零 RX ")),
        "detail 應為 transport stall 提示：{:?}",
        p.get("last_error_detail")
    );
    assert_eq!(
        stall_metas(&fx),
        1,
        "首次 stall 應寫一筆 WAL META transport_stall_suspected"
    );
    assert!(
        fx.iter()
            .any(|e| matches!(e, Effect::Warn(line) if line.contains("疑似 transport stall"))),
        "應有一次 stderr WARNING"
    );
}

#[test]
fn auto_reprobe_zero_rx_flips_to_transport_stall() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("SHELL_PROMPT_TIMEOUT"));
    rx_now(&mut h, b"root@t:~# ", 1);
    let mut run = None;
    for _ in 0..20 {
        let fx = h.advance(Duration::from_secs(1));
        if let Some(r) = start_login(&fx) {
            run = Some(r);
            break;
        }
    }
    let run = run.expect("ATTACHED＋prompt 錯誤：RX 靜默後自動 reprobe 起 run");
    h.advance(Duration::from_secs(35));
    let fx = finish(&mut h, run);
    assert_eq!(s(&h.public(), "last_error"), Some("TRANSPORT_STALL"));
    assert_eq!(stall_metas(&fx), 1);
}

#[test]
fn repeated_stall_warns_once_until_rx_resumes() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("SHELL_PROMPT_TIMEOUT"));
    let first = stalled_manual_reprobe(&mut h, 1);
    assert_eq!(stall_metas(&first), 1);
    // 持續 stall：再探仍翻轉、但不重複告警（`transport_stall_warned` 去重）。
    let (_r, fx) = h.rpc_deferred(SessionRequest::Recover {
        force: false,
        timeout_s: 10.0,
    });
    let run = start_login(&fx).expect("再探 run");
    h.advance(Duration::from_secs(1));
    let again = finish(&mut h, run);
    assert_eq!(s(&h.public(), "last_error"), Some("TRANSPORT_STALL"));
    assert_eq!(stall_metas(&again), 0, "未見 RX 恢復前不得重複告警");
    // RX 恢復即重臂（Python `_mark_session_rx`）：再 stall 再告警一次。
    let third = stalled_manual_reprobe(&mut h, 2);
    assert_eq!(s(&h.public(), "last_error"), Some("TRANSPORT_STALL"));
    assert_eq!(stall_metas(&third), 1, "RX 恢復後再 stall 應再告警一次");
}

#[test]
fn probe_with_rx_delta_is_not_stall() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("SHELL_PROMPT_TIMEOUT"));
    rx_now(&mut h, b"x", 1);
    let (_reply, fx) = h.rpc_deferred(SessionRequest::Recover {
        force: false,
        timeout_s: 10.0,
    });
    let run = start_login(&fx).expect("再探 run");
    h.advance(Duration::from_secs(35));
    // probe 期間有 RX（例如 TX echo）但未經 actor 記為 session RX：計數差非零 → 不翻轉，維持原失敗碼。
    let now = h.clock.mono_ns();
    let epoch = h.epoch();
    h.rx.append(b"\r\n=> ", now, epoch, 2);
    let fx = finish(&mut h, run);
    assert_eq!(s(&h.public(), "last_error"), Some("LOGIN_PROMPT_TIMEOUT"));
    assert_eq!(stall_metas(&fx), 0);
}

/// T2：同次 STALL 的三次重探不得重送；RX 恢復後才重新武裝。
#[test]
fn t2_session_events_survive_three_reprobes_and_error_rewrite() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("SHELL_PROMPT_TIMEOUT"));
    let first = stalled_manual_reprobe(&mut h, 1);
    let names = |fx: &[Effect]| fx.iter().filter_map(|e| match e {
        Effect::SessionEvent(name) => Some(*name), _ => None,
    }).collect::<Vec<_>>();
    assert_eq!(names(&first), ["transport_stall"]);
    h.feed(ControlEvent::SessionEventDelivered { name: "transport_stall", delivered: true });
    for _ in 0..3 {
        let (_, fx) = h.rpc_deferred(SessionRequest::Recover { force: false, timeout_s: 10.0 });
        let run = start_login(&fx).unwrap();
        h.advance(Duration::from_secs(35));
        assert!(names(&finish(&mut h, run)).is_empty());
    }
    let recovered = h.rx(b"x");
    assert_eq!(names(&recovered), ["transport_recovered"]);
    h.feed(ControlEvent::SessionEventDelivered { name: "transport_recovered", delivered: true });
    assert_eq!(names(&stalled_manual_reprobe(&mut h, 2)), ["transport_stall"]);
}

/// T6：READY 拒絕重置預約；force 才准許，且預約期間拒絕其他修改。
#[test]
fn t6_usb_reset_reservation_gates_ready_and_concurrent_requests() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let r = h.rpc(SessionRequest::UsbResetBegin { force: false, real_path: None }).unwrap();
    assert_eq!(r["ok"], PyValue::Bool(false));
    let r = h.rpc(SessionRequest::UsbResetBegin { force: true, real_path: None }).unwrap();
    assert_eq!(r["ok"], PyValue::Bool(true));
    assert_eq!(h.rpc(SessionRequest::Recover { force: true, timeout_s: 10.0 }).unwrap()["ok"], PyValue::Bool(false));
    assert_eq!(h.rpc(SessionRequest::UsbResetEnd).unwrap()["ok"], PyValue::Bool(true));
}

/// T6：保留成功後才到達的 TCP accept 也不得取得 human ownership。
#[test]
fn t6_usb_reset_reservation_closes_late_console_accept() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(None);
    assert_eq!(h.rpc(SessionRequest::UsbResetBegin { force: false, real_path: None }).unwrap()["ok"], PyValue::Bool(true));
    let fx = h.feed(ControlEvent::ConsoleConnected {
        client_id: "late".into(), client_lifetime: 1, label: "fake".into(), vtty: "fake".into(),
        kind: sw_core::human_console::ConsoleTransportKind::TcpTelnet, close_gen: 0,
    });
    assert!(fx.iter().any(|e| matches!(e, Effect::ConsoleClose { client_id } if client_id == "late")));
}

/// T6：ATTACHED 但已有 human console 時仍須明確 force。
#[test]
fn t6_attached_human_requires_force() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(None);
    h.feed(ControlEvent::ConsoleConnected {
        client_id: "human".into(), client_lifetime: 1, label: "fake".into(), vtty: "fake".into(),
        kind: sw_core::human_console::ConsoleTransportKind::TcpTelnet, close_gen: 0,
    });
    assert_eq!(h.rpc(SessionRequest::UsbResetBegin { force: false, real_path: None }).unwrap()["error_code"], PyValue::from("USB_RESET_BUSY"));
    assert_eq!(h.rpc(SessionRequest::UsbResetBegin { force: true, real_path: None }).unwrap()["ok"], PyValue::Bool(true));
}

/// T2：通知尚未獲得交付確認時，actor 的既有 tick 必須保留重試機會。
#[test]
fn t2_unacknowledged_stall_is_retried_without_rx_or_reprobe() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.core.set_usb_topology(std::sync::Arc::new(sw_pal::fakes::usb::FakeUsb(None)));
    h.to_attached(Some("SHELL_PROMPT_TIMEOUT"));
    // 初始 RX 的恢復確認成功；只有真正 STALL 的保存失敗。
    rx_now(&mut h, b"root@t:~# ", 1);
    h.auto_ack_session_events = false;
    let (_, fx) = h.rpc_deferred(SessionRequest::Recover { force: false, timeout_s: 10.0 });
    let run = start_login(&fx).unwrap();
    h.advance(Duration::from_secs(35));
    finish(&mut h, run);
    h.feed(ControlEvent::SessionEventDelivered { name: "transport_stall", delivered: false });
    let fx = h.advance(Duration::from_secs(1));
    assert!(fx.iter().any(|e| matches!(e, Effect::SessionEvent("transport_stall"))));
}

/// T6：只有無人開啟的 internal primary 可救援；有人持有時仍須 force。
#[test]
fn t6_internal_primary_uses_observed_holder_presence() {
    for present in [false, true] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.attach_device();
        let mut opened = h.opened_bridge(REAL_PATH);
        opened.sentinel = Some(sw_core::session_core::PtyInfo { token: 10, slave_path: "/fake/primary".into(), client_id: "primary".into() });
        h.feed(ControlEvent::BridgeOpened { epoch_hint: 0, result: Ok(opened) });
        h.force_state(SessionState::Attached);
        h.feed(ControlEvent::ConsoleScan {
            scan: sw_core::human_console::ConsoleScanSnapshot { held: Some(if present { ["/fake/primary".to_string()].into_iter().collect() } else { Default::default() }), taken_at: h.clock.mono_ns() },
            source: sw_core::human_console::ScanSource::Hub,
        });
        let r = h.rpc(SessionRequest::UsbResetBegin { force: false, real_path: None }).unwrap();
        assert_eq!(r["ok"], PyValue::Bool(!present), "{r:?}");
    }
}
