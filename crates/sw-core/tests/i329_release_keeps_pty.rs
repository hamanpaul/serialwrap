//! issue 329（BC-39）：`device release`／`device attach` 之後，人開著的 PTY console（minicom）不失效。
//!
//! 規則表 L1～L10 見 issue 329 第 1 輪 brief；本檔以 `CoreHarness`（FakeClock、替身 console 掃描）鎖定 core 端的
//! L1、L3～L8。L2（UART fd 不因 console 延後釋放）與真 PTY 端到端另見 hub 與 daemon 的測試。
//!
//! 測試慣例：`attach_pty_console(cid, true)` 代表外部程式開著該 PTY 的 slave；沒人開著者先推進超過
//! `STALE_CONSOLE_GRACE_S` 再以空的 held 掃描（非 internal 的會被回收，internal 哨兵留著但 `peer_present=false`）。
#![cfg(feature = "test-fakes")]
mod support;

use std::time::Duration;

use crossbeam_channel::Receiver;
use support::*;
use sw_core::human_console::out_ring::OutItem;
use sw_core::login_fsm::LoginOutcome;
use sw_core::mailbox::{ControlEvent, OpenFailure, OpenedBridge};
use sw_core::session_core::*;
use sw_pal::traits::{HolderReport, HolderScanStatus};
use sw_proto::pycompat::PyErr;
use sw_proto::pyjson::{PyDict, PyValue};

const SENTINEL_CID: &str = "sentinel0001";
const SENTINEL_PTS: &str = "/dev/pts/90";

/// 開埠成功且帶 internal 哨兵（POSIX bridge 的 primary PTY）。
fn bridge_with_sentinel(h: &mut CoreHarness, token: u64, slave: &str, cid: &str) -> Vec<Effect> {
    let epoch = h.epochs.next();
    let worker = h.start_worker_at(epoch, REAL_PATH);
    let opened = OpenedBridge {
        epoch,
        worker,
        real_path: REAL_PATH.into(),
        sentinel: Some(PtyInfo {
            token,
            slave_path: slave.into(),
            client_id: cid.into(),
        }),
        console_endpoint: None,
        rx: h.rx.clone(),
    };
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    })
}

fn login_ready(h: &mut CoreHarness) -> Vec<Effect> {
    let (epoch, fsm_gen) = (h.epoch(), h.core.generations().fsm_gen);
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    })
}

/// 帶哨兵的 READY session。
fn ready_with_sentinel() -> CoreHarness {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.attach_device();
    bridge_with_sentinel(&mut h, 9_001, SENTINEL_PTS, SENTINEL_CID);
    login_ready(&mut h);
    assert_eq!(h.core.state(), SessionState::Ready);
    h
}

fn release_req(source: &str, reason: PyValue) -> SessionRequest {
    SessionRequest::Release {
        source: source.into(),
        reason,
    }
}

/// 送出 release 並完成 Phase 2（worker 回條）；回 (回覆, Phase 1 效果, 回條之後的效果)。
fn release_full(
    h: &mut CoreHarness,
    source: &str,
    reason: PyValue,
) -> (PyDict, Vec<Effect>, Vec<Effect>) {
    let (rx, phase1) = h.rpc_deferred(release_req(source, reason));
    let (epoch, stop) = h.pending_stop();
    let after = h.receipt(epoch, stop).feed();
    let reply = rx
        .try_recv()
        .expect("release 回條後應回覆")
        .expect("release 不應回 Err");
    assert_eq!(h.core.state(), SessionState::Released, "{reply:?}");
    (reply, phase1, after)
}

/// `device.attach` 開埠成功並登入 READY；回 (回覆, 開埠到 READY 的全部效果)。
fn reclaim_ready(h: &mut CoreHarness) -> (PyDict, Vec<Effect>) {
    let (rx, mut fx) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    fx.extend(h.bridge_ok());
    let reply = recv_ok(&rx);
    fx.extend(login_ready(h));
    assert_eq!(h.core.state(), SessionState::Ready);
    (reply, fx)
}

fn recv_ok(rx: &Receiver<Result<PyDict, PyErr>>) -> PyDict {
    rx.try_recv().expect("應已回覆").expect("不應回 Err")
}

fn holder(pids: Vec<u32>) -> HolderReport {
    HolderReport {
        pids,
        holder_unknown: false,
        status: HolderScanStatus::Ok,
    }
}

/// 送往某 console 的 Display／Control 文字。
fn console_out_text(fx: &[Effect], cid: &str) -> String {
    let mut out = Vec::new();
    for e in fx {
        if let Effect::ConsoleOut { client_id, item } = e {
            if client_id == cid {
                match item {
                    OutItem::Control(b) => out.extend_from_slice(b),
                    OutItem::Display { bytes, .. } => out.extend_from_slice(bytes),
                }
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn count(fx: &[Effect], pred: impl Fn(&Effect) -> bool) -> usize {
    fx.iter().filter(|e| pred(e)).count()
}

/// `session list`／`get_state` 對外的 vtty（core 的 `public_ctx`）。
fn vtty(h: &mut CoreHarness) -> PyValue {
    let st = h.rpc(SessionRequest::GetState).expect("get_state");
    let Some(PyValue::Dict(session)) = st.get("session") else {
        panic!("get_state 應含 session：{st:?}")
    };
    session.get("vtty").cloned().unwrap_or(PyValue::Null)
}

fn release_rejected_metas(h: &CoreHarness, cid: &str) -> Vec<PyDict> {
    h.wal_meta_events()
        .into_iter()
        .filter(|m| {
            m.get("event") == Some(&PyValue::from("console_input_rejected"))
                && m.get("reason") == Some(&PyValue::from("release"))
                && m.get("client_id") == Some(&PyValue::from(cid))
        })
        .collect()
}

/// 人打的字是否以任何形式送往 UART（human TX、命令或 interactive 寫入）。
fn uart_saw(h: &CoreHarness, needle: &[u8]) -> bool {
    h.tx_order()
        .iter()
        .any(|(_, payload)| payload.windows(needle.len()).any(|w| w == needle))
}

// ---------------- L7：沒有人開著 console 時輸出逐位元組不變 ----------------

/// L7：完全沒有 console（無哨兵）時，release 與 attach 的回應與修正前逐位元組相同（基線於 1771d5b3 錄下）。
#[test]
fn l7_no_console_release_and_attach_json_unchanged() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (reply, phase1, _) = release_full(&mut h, "agent:t", PyValue::from("flash"));
    assert_eq!(count(&phase1, |e| matches!(e, Effect::ConsoleCloseAll)), 1);
    let release_wire = h.wire(&reply);
    let (attach, _) = reclaim_ready(&mut h);
    let attach_wire = h.wire(&attach);
    println!("L7A release={release_wire}");
    println!("L7A attach={attach_wire}");
    assert_eq!(release_wire, L7A_RELEASE);
    assert_eq!(attach_wire, L7A_ATTACH);
}

/// L7：只有沒人開著的 internal 哨兵時，release 照舊關閉（closed_consoles=1、不出現 retained_consoles），
/// attach 照舊建新的哨兵；回應與修正前逐位元組相同。
#[test]
fn l7_unheld_sentinel_release_and_attach_json_unchanged() {
    let mut h = ready_with_sentinel();
    h.advance(Duration::from_secs(3));
    h.scan(Some(&[]));
    assert!(h.core.human_console().consoles.contains_key(SENTINEL_CID));
    let (reply, phase1, _) = release_full(&mut h, "agent:t", PyValue::Null);
    assert_eq!(count(&phase1, |e| matches!(e, Effect::ConsoleCloseAll)), 1);
    assert!(h.core.human_console().consoles.is_empty());
    let release_wire = h.wire(&reply);
    let (rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    let fx = bridge_with_sentinel(&mut h, 9_002, "/dev/pts/91", "sentinel0002");
    assert_eq!(
        count(&fx, |e| matches!(e, Effect::ConsoleAdopt { client_id, .. } if client_id == "sentinel0002")),
        1,
        "沒有保留 console 時照舊登記新哨兵"
    );
    let attach = recv_ok(&rx);
    login_ready(&mut h);
    let attach_wire = h.wire(&attach);
    println!("L7B release={release_wire}");
    println!("L7B attach={attach_wire}");
    assert_eq!(release_wire, L7B_RELEASE);
    assert_eq!(attach_wire, L7B_ATTACH);
    assert_eq!(vtty(&mut h), PyValue::from("/dev/pts/91"));
}

const L7A_RELEASE: &str = r#"{"ok":true,"session":{"session_id":"t:COM0","profile":"t","com":"COM0","alias":"t+1","act_no":1,"device_by_id":"/s/by-id/usb-A","platform":"shell","profile_source":"yaml-target","command_capable":true,"state":"RELEASED","last_error":"RELEASED","last_error_detail":null,"detached_at":"wall-us-1790000000000000","last_ready_at":"wall-us-1790000000000000","vtty":null,"attached_real_path":null,"bridge_generation":1,"recovering":false,"interactive_session_id":null,"foreground_busy":false,"fg_cmd_expected_duration_s":null,"console_count":0,"last_state_change_at":"wall-us-1790000000000000","last_rx_at":null,"last_tx_at":null,"last_probe_at":"wall-us-1790000000000000","reprobe_attempts":0,"next_reprobe_at":null,"reprobe_exhausted":false,"boot_quiet_remaining_s":null,"ready_reconfirm_pending":false,"ready_reconfirm_failed":false,"ready_reconfirm_remaining_s":null,"boot_evidence_wait_remaining_s":null,"idle_for_ms":null,"last_rx_age_s":null,"last_tx_age_s":null,"rx_bytes_last_10s":null,"rx_rate_bps":null,"outstanding_commands":0,"activity_classification":"offline","released_by":"agent:t","released_at":"wall-us-1790000000000000","released_reason":"flash","capture":null,"drain_stalled":false,"drain_timeout_epoch":null},"closed_consoles":0,"aborted_cmd":false}"#;
const L7A_ATTACH: &str = r#"{"ok":true,"session":{"session_id":"t:COM0","profile":"t","com":"COM0","alias":"t+1","act_no":1,"device_by_id":"/s/by-id/usb-A","platform":"shell","profile_source":"yaml-target","command_capable":true,"state":"ATTACHING","last_error":null,"last_error_detail":null,"detached_at":"wall-us-1790000000000000","last_ready_at":"wall-us-1790000000000000","vtty":null,"attached_real_path":"/fake/tty-A","bridge_generation":1,"recovering":false,"interactive_session_id":null,"foreground_busy":false,"fg_cmd_expected_duration_s":null,"console_count":0,"last_state_change_at":"wall-us-1790000000000000","last_rx_at":null,"last_tx_at":null,"last_probe_at":"wall-us-1790000000000000","reprobe_attempts":0,"next_reprobe_at":null,"reprobe_exhausted":false,"boot_quiet_remaining_s":null,"ready_reconfirm_pending":false,"ready_reconfirm_failed":false,"ready_reconfirm_remaining_s":null,"boot_evidence_wait_remaining_s":null,"idle_for_ms":null,"last_rx_age_s":null,"last_tx_age_s":null,"rx_bytes_last_10s":0,"rx_rate_bps":0,"outstanding_commands":0,"activity_classification":"offline","released_by":null,"released_at":null,"released_reason":null,"capture":null,"drain_stalled":false,"drain_timeout_epoch":null}}"#;
const L7B_RELEASE: &str = r#"{"ok":true,"session":{"session_id":"t:COM0","profile":"t","com":"COM0","alias":"t+1","act_no":1,"device_by_id":"/s/by-id/usb-A","platform":"shell","profile_source":"yaml-target","command_capable":true,"state":"RELEASED","last_error":"RELEASED","last_error_detail":null,"detached_at":"wall-us-1790000000000000","last_ready_at":"wall-us-1790000000000000","vtty":null,"attached_real_path":null,"bridge_generation":1,"recovering":false,"interactive_session_id":null,"foreground_busy":false,"fg_cmd_expected_duration_s":null,"console_count":0,"last_state_change_at":"wall-us-1790000000000000","last_rx_at":null,"last_tx_at":null,"last_probe_at":"wall-us-1790000000000000","reprobe_attempts":0,"next_reprobe_at":null,"reprobe_exhausted":false,"boot_quiet_remaining_s":null,"ready_reconfirm_pending":false,"ready_reconfirm_failed":false,"ready_reconfirm_remaining_s":null,"boot_evidence_wait_remaining_s":null,"idle_for_ms":null,"last_rx_age_s":null,"last_tx_age_s":null,"rx_bytes_last_10s":null,"rx_rate_bps":null,"outstanding_commands":0,"activity_classification":"offline","released_by":"agent:t","released_at":"wall-us-1790000000000000","released_reason":null,"capture":null,"drain_stalled":false,"drain_timeout_epoch":null},"closed_consoles":1,"aborted_cmd":false}"#;
const L7B_ATTACH: &str = r#"{"ok":true,"session":{"session_id":"t:COM0","profile":"t","com":"COM0","alias":"t+1","act_no":1,"device_by_id":"/s/by-id/usb-A","platform":"shell","profile_source":"yaml-target","command_capable":true,"state":"ATTACHING","last_error":null,"last_error_detail":null,"detached_at":"wall-us-1790000000000000","last_ready_at":"wall-us-1790000000000000","vtty":"/dev/pts/91","attached_real_path":"/fake/tty-A","bridge_generation":1,"recovering":false,"interactive_session_id":null,"foreground_busy":false,"fg_cmd_expected_duration_s":null,"console_count":1,"last_state_change_at":"wall-us-1790000000000000","last_rx_at":null,"last_tx_at":null,"last_probe_at":"wall-us-1790000000000000","reprobe_attempts":0,"next_reprobe_at":null,"reprobe_exhausted":false,"boot_quiet_remaining_s":null,"ready_reconfirm_pending":false,"ready_reconfirm_failed":false,"ready_reconfirm_remaining_s":null,"boot_evidence_wait_remaining_s":null,"idle_for_ms":null,"last_rx_age_s":null,"last_tx_age_s":null,"rx_bytes_last_10s":0,"rx_rate_bps":0,"outstanding_commands":0,"activity_classification":"offline","released_by":null,"released_at":null,"released_reason":null,"capture":null,"drain_stalled":false,"drain_timeout_epoch":null}}"#;

// ---------------- L3：RELEASED 期間的說明行與輸入丟棄 ----------------

/// L3：保留的 console 在 RELEASED 時收到一行說明（誰、原因、收回前輸入不會送出）；半行、整行、連打一律丟棄並各記
/// 一筆 `console_input_rejected`（reason=release），收回後不補送。
#[test]
fn l3_released_console_notice_and_input_dropped_not_replayed() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    // release 前打了半行（line editor／deferred 內的殘片也不得在收回後送出）。
    h.input("c1", b"pre");
    let tx_before = h.tx_order().len();
    let (_reply, phase1, after) = release_full(&mut h, "agent:flasher", PyValue::from("flash fw"));
    let mut fx = phase1;
    fx.extend(after);
    assert!(h.core.human_console().consoles.contains_key("c1"), "有人開著的 PTY console 保留");
    let notice = console_out_text(&fx, "c1");
    assert!(notice.contains("agent:flasher"), "說明行含 source：{notice:?}");
    assert!(notice.contains("flash fw"), "說明行含 reason：{notice:?}");
    assert!(notice.contains("不會送出"), "說明行註明收回前輸入不會送出：{notice:?}");

    // RELEASED 期間：半行、整行、連打。
    let chunks: [&[u8]; 5] = [b"ab", b"ls -l\r", b"x", b"y", b"z"];
    for chunk in chunks {
        let fx = h.input("c1", chunk);
        assert_eq!(count(&fx, |e| matches!(e, Effect::HumanTx { .. })), 0);
    }
    assert_eq!(
        release_rejected_metas(&h, "c1").len(),
        chunks.len(),
        "每段輸入恰記一筆 console_input_rejected（reason=release）"
    );
    assert_eq!(h.deferred_len("c1"), 0);

    let (_attach, fx) = reclaim_ready(&mut h);
    // adopt 之後、hub 的輸入屏障之前才送達 core 的輸入（RELEASED 期間打的、還在 PTY／佇列中）也不得送出。
    let late = h.input("c1", b"late");
    assert_eq!(count(&late, |e| matches!(e, Effect::HumanTx { .. })), 0);
    assert_eq!(count(&fx, |e| matches!(e, Effect::HumanTx { .. })), 0);
    for needle in [&b"pre"[..], b"ab", b"ls -l", b"late"] {
        assert!(!uart_saw(&h, needle), "收回後不得補送 {:?}", String::from_utf8_lossy(needle));
    }
    assert_eq!(h.tx_order().len(), tx_before, "attach 後 UART 上看不到人在 RELEASED 期間打的任何 byte");
}

// ---------------- L4：收回沿用保留的 PTY ----------------

/// L4：attach 一次成功：vtty 與 release 前相同、不建新的 console、console 顯示一行已收回；UART 輸出照常送到原本的 console。
#[test]
fn l4_attach_reuses_retained_pty_and_vtty() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    let before = vtty(&mut h);
    assert_eq!(before, PyValue::from("/dev/pts/101"));
    let (reply, _, _) = release_full(&mut h, "agent:t", PyValue::from("flash"));
    assert_eq!(reply.get("closed_consoles"), Some(&PyValue::from(0)));
    assert_eq!(reply.get("retained_consoles"), Some(&PyValue::from(1)));
    let (_attach, fx) = reclaim_ready(&mut h);
    assert_eq!(vtty(&mut h), before, "收回後 vtty 與 release 前相同");
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleAdopt { .. })), 0, "不建新的 console");
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleCloseAll | Effect::ConsoleClose { .. })), 0);
    assert!(h.core.human_console().consoles.contains_key("c1"));
    assert!(console_out_text(&fx, "c1").contains("已收回"), "console 顯示一行已收回");
}

/// L4：哨兵本身有人開著（`minicom -D <session list 的 vtty>`）：收回後 vtty 仍是同一個哨兵路徑，新開的哨兵 PTY 丟棄。
#[test]
fn l4_held_sentinel_keeps_vtty_and_discards_new_sentinel() {
    let mut h = ready_with_sentinel();
    h.scan(Some(&[SENTINEL_PTS]));
    let (reply, _, _) = release_full(&mut h, "agent:t", PyValue::Null);
    assert_eq!(reply.get("closed_consoles"), Some(&PyValue::from(0)));
    assert_eq!(reply.get("retained_consoles"), Some(&PyValue::from(1)));
    let (rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    let fx = bridge_with_sentinel(&mut h, 9_002, "/dev/pts/91", "sentinel0002");
    recv_ok(&rx);
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleDiscard { token: 9_002 })), 1);
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleAdopt { .. })), 0);
    login_ready(&mut h);
    assert_eq!(vtty(&mut h), PyValue::from(SENTINEL_PTS));
}

/// L4：先失敗（外部仍占用、裝置不在）再成功：失敗期間仍是 RELEASED、console 照樣保留，成功後沿用原本的 PTY。
#[test]
fn l4_attach_fails_then_succeeds_console_kept() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    release_full(&mut h, "agent:t", PyValue::from("flash"));

    // 外部仍占用。
    let (rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
    let fx = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Held(holder(vec![4242]))),
    });
    let resp = recv_ok(&rx);
    assert_eq!(resp.get("error_code"), Some(&PyValue::from("DEVICE_STILL_HELD")));
    assert_eq!(h.core.state(), SessionState::Released);
    assert!(h.core.human_console().consoles.contains_key("c1"));
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleClose { .. } | Effect::ConsoleCloseAll)), 0);

    // 裝置不在。
    h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: sw_core::mailbox::DetachReason::Removed,
    });
    let resp = h.rpc(SessionRequest::DeviceAttach { force: true }).unwrap();
    assert_eq!(resp.get("error_code"), Some(&PyValue::from("DEVICE_NOT_PRESENT")));
    assert_eq!(h.core.state(), SessionState::Released);
    assert!(h.core.human_console().consoles.contains_key("c1"));

    // 失敗期間打的字照樣丟棄。
    h.input("c1", b"oops\r");

    // 裝置回來，attach 成功。
    h.attach_device();
    assert_eq!(h.core.state(), SessionState::Released);
    let (_attach, fx) = reclaim_ready(&mut h);
    assert_eq!(vtty(&mut h), PyValue::from("/dev/pts/101"));
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleAdopt { .. })), 0);
    assert!(!uart_saw(&h, b"oops"));
}
