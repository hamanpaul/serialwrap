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
use sw_pal::traits::{Clock, HolderReport, HolderScanStatus};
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
/// 一筆 `console_input_rejected`（reason=release），收回後不補送。c1 是 raw owner、c2 走 line-buffer（release 前已有半行）。
#[test]
fn l3_released_console_notice_and_input_dropped_not_replayed() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    h.attach_pty_console("c2", true);
    // release 前 c2（line-buffer）打了半行：收回後不得送出。
    h.input("c2", b"pre");
    let tx_before = h.tx_order().len();
    let (_reply, phase1, after) = release_full(&mut h, "agent:flasher", PyValue::from("flash fw"));
    assert!(h.core.human_console().consoles.contains_key("c1"), "有人開著的 PTY console 保留");
    assert!(h.core.human_console().consoles.contains_key("c2"));
    assert_eq!(
        release_rejected_metas(&h, "c2").len(),
        1,
        "release 前 line editor 的半行丟棄並記一筆：{:?}",
        h.wal_meta_events()
    );
    let mut fx = phase1;
    fx.extend(after);
    for cid in ["c1", "c2"] {
        let notice = console_out_text(&fx, cid);
        assert!(notice.contains("agent:flasher"), "說明行含 source：{notice:?}");
        assert!(notice.contains("flash fw"), "說明行含 reason：{notice:?}");
        assert!(notice.contains("不會送出"), "說明行註明收回前輸入不會送出：{notice:?}");
        assert_eq!(notice.matches("[serialwrap]").count(), 1, "只送一行：{notice:?}");
    }

    // RELEASED 期間：半行、整行、連打（raw 與 line-buffer 兩種 console）。
    let chunks: [(&str, &[u8]); 6] = [
        ("c1", b"ab"),
        ("c2", b"ls -l\r"),
        ("c1", b"x"),
        ("c1", b"y"),
        ("c1", b"z"),
        ("c2", b"cd"),
    ];
    for (cid, chunk) in chunks {
        let fx = h.input(cid, chunk);
        assert_eq!(count(&fx, |e| matches!(e, Effect::HumanTx { .. })), 0);
    }
    assert_eq!(release_rejected_metas(&h, "c1").len(), 4, "每段輸入恰記一筆（reason=release）");
    assert_eq!(release_rejected_metas(&h, "c2").len(), 3);
    assert_eq!(h.deferred_len("c1"), 0);
    assert_eq!(h.deferred_len("c2"), 0);

    let (_attach, fx) = reclaim_ready(&mut h);
    assert_eq!(h.input_barrier_tokens().len(), 1, "收回時要求一次輸入屏障");
    assert!(!console_out_text(&fx, "c1").contains("已收回"), "屏障到達前不宣告已收回");
    // adopt 之後、hub 的輸入屏障之前才送達 core 的輸入（RELEASED 期間打的、還在佇列中）也不得送出。
    let late = h.input("c1", b"late");
    assert_eq!(count(&late, |e| matches!(e, Effect::HumanTx { .. })), 0);
    assert_eq!(release_rejected_metas(&h, "c1").len(), 5);
    // hub 在屏障前從 PTY 讀到的（還在 kernel 緩衝內的）字同樣丟棄並記錄。
    let lifetime = h.lifetime("c2");
    let epoch = h.core.generations().input_epoch;
    let fx = h.deliver_input_barrier(vec![sw_core::mailbox::BarrierDrop {
        client_id: "c2".into(),
        client_lifetime: lifetime,
        input_epoch: epoch,
        bytes: 7,
    }]);
    assert_eq!(release_rejected_metas(&h, "c2").len(), 4);
    assert!(console_out_text(&fx, "c1").contains("已收回"), "屏障到達後顯示一行已收回");
    assert_eq!(count(&fx, |e| matches!(e, Effect::HumanTx { .. })), 0);
    for needle in [&b"pre"[..], b"ab", b"ls -l", b"late", b"cd"] {
        assert!(!uart_saw(&h, needle), "收回後不得補送 {:?}", String::from_utf8_lossy(needle));
    }
    assert_eq!(h.tx_order().len(), tx_before, "attach 後 UART 上看不到人在 RELEASED 期間打的任何 byte");
    // 屏障之後的輸入照一般規則送出（raw owner c1）。
    let fx = h.input("c1", b"\x1b[A");
    assert_eq!(count(&fx, |e| matches!(e, Effect::HumanTx { .. })), 1, "收回後的即時按鍵可用");
}

/// L3：說明行的 source／reason 清掉控制字元（C0、DEL、C1）並設長度上限；reason 為 null 時顯示「-」。
#[test]
fn l3_notice_fields_sanitized_and_capped() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    let long = "r".repeat(200);
    let reason = format!("a\r\nb\x1b[2J\u{9b}c{long}");
    let (_reply, _, after) = release_full(&mut h, "agent:\x1b[31mred\x07\x7f", PyValue::from(reason));
    let notice = console_out_text(&after, "c1");
    let body = notice.trim_start_matches("\r\n").trim_end_matches("\r\n");
    assert!(!body.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f || (0x80..=0x9f).contains(&(c as u32))), "{notice:?}");
    assert!(body.contains("agent:[31mred"), "{notice:?}");
    assert!(body.contains("ab[2Jc"), "{notice:?}");
    assert!(body.contains('…'), "超長 reason 截斷：{notice:?}");
    assert!(!body.contains(&"r".repeat(64)), "{notice:?}");

    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    let (_reply, _, after) = release_full(&mut h, "agent:t", PyValue::Null);
    assert!(console_out_text(&after, "c1").contains("原因：-"));
}

/// L3：已 RELEASED 的冪等 release（`already_released`）不重送說明行。
#[test]
fn l3_idempotent_release_does_not_resend_notice() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    release_full(&mut h, "agent:t", PyValue::Null);
    let (reply, fx) = h.rpc_full(release_req("agent:u", PyValue::Null));
    assert_eq!(reply.unwrap().get("already_released"), Some(&PyValue::Bool(true)));
    assert_eq!(console_out_text(&fx, "c1"), "");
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
    let fx = h.deliver_input_barrier(Vec::new());
    assert!(console_out_text(&fx, "c1").contains("已收回"), "console 顯示一行已收回");
    // UART 輸出恢復後照常送到原本的 console（RX fan-out 由 hub 依 consoles 送出；core 端確認 console 仍登記且為 primary）。
    assert_eq!(h.core.human_console().primary_client_id.as_deref(), Some("c1"));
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

/// `console_list` 的 label 列（依回應順序）。
fn console_list_labels(h: &mut CoreHarness) -> Vec<String> {
    let list = h.rpc(SessionRequest::ConsoleList).expect("console_list");
    let Some(PyValue::List(rows)) = list.get("consoles") else {
        panic!("console_list 應含 consoles：{list:?}")
    };
    rows.iter()
        .map(|row| match row {
            PyValue::Dict(d) => d.get("label").and_then(PyValue::as_str).unwrap_or_default().to_string(),
            other => panic!("console 列應為 dict：{other:?}"),
        })
        .collect()
}

/// L4：`serialwrap-minicom` 的預設流程——哨兵沒人開（但它是 `session list` 的 vtty）、router 自己 attach 的 console 有人開著。
/// 只要有人開著任一個 console，哨兵就一起保留：release、RELEASED 期間與收回後 vtty 都不變，不另建哨兵。過了 grace 的
/// `console_list` 不得清掉它；保留者正常離開後 vtty 仍有效（審查 V053-fbf0baa-1、V053-145f59a-1）。
#[test]
fn l4_unheld_sentinel_kept_with_held_console_vtty_unchanged() {
    let mut h = ready_with_sentinel();
    h.attach_pty_console("c1", true);
    h.advance(Duration::from_secs(3));
    rpc_scan(&mut h, Some(&["/dev/pts/101"]));
    let before = vtty(&mut h);
    assert_eq!(before, PyValue::from(SENTINEL_PTS));
    let (reply, phase1, _) = release_full(&mut h, "agent:t", PyValue::Null);
    assert_eq!(keep_of(&phase1), Some(vec![SENTINEL_CID.to_string(), "c1".to_string()]));
    assert_eq!(reply.get("closed_consoles"), Some(&PyValue::from(0)));
    assert_eq!(reply.get("retained_consoles"), Some(&PyValue::from(2)));
    assert_eq!(vtty(&mut h), before, "RELEASED 期間 vtty 不變");

    let (rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    let fx = bridge_with_sentinel(&mut h, 9_002, "/dev/pts/91", "sentinel0002");
    recv_ok(&rx);
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleDiscard { token: 9_002 })), 1, "沿用原本的哨兵");
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleAdopt { .. } | Effect::ConsoleClose { .. })), 0);
    login_ready(&mut h);
    h.deliver_input_barrier(Vec::new());
    let (rows, primary) = console_rows(&h);
    assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), vec![SENTINEL_CID, "c1"]);
    assert_eq!(primary.as_deref(), Some(SENTINEL_CID));
    assert_eq!(vtty(&mut h), before, "收回後 vtty 與 release 前相同");
    assert_eq!(h.core.active_lease().expect("收回後重建 human lease").owner, "human:c1", "操作權交還原本的 console（L5）");

    h.advance(Duration::from_secs(3));
    rpc_scan(&mut h, Some(&["/dev/pts/101"]));
    let (rx, fx) = h.rpc_deferred(SessionRequest::ConsoleList);
    recv_ok(&rx);
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleClose { .. })), 0, "哨兵不得被當成過期 console 清掉");
    assert_eq!(console_list_labels(&mut h), vec!["c1".to_string(), "primary".to_string()]);

    let resp = h.rpc(SessionRequest::ConsoleDetach { client_id: "c1".into() }).unwrap();
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    assert_eq!(h.core.state(), SessionState::Ready);
    assert_eq!(vtty(&mut h), before);
    assert_eq!(console_list_labels(&mut h), vec!["primary".to_string()]);
}

/// L4 邊界（審查 V053-fbf0baa-1）：哨兵在 release 之前就被 `console-detach` 移除，保留者裡沒有 internal 哨兵。收回時新開的
/// 哨兵要登記（不得丟棄）並接手 primary，否則 session 在 READY 卻沒有哨兵，保留者離開後 vtty 變成 null。
#[test]
fn l4_sentinel_detached_before_release_registers_new_sentinel_on_reclaim() {
    let mut h = ready_with_sentinel();
    h.attach_pty_console("c1", true);
    let resp = h.rpc(SessionRequest::ConsoleDetach { client_id: SENTINEL_CID.into() }).unwrap();
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    h.advance(Duration::from_secs(3));
    rpc_scan(&mut h, Some(&["/dev/pts/101"]));
    let (reply, _, _) = release_full(&mut h, "agent:t", PyValue::Null);
    assert_eq!(reply.get("closed_consoles"), Some(&PyValue::from(0)));
    assert_eq!(reply.get("retained_consoles"), Some(&PyValue::from(1)));
    assert_eq!(vtty(&mut h), PyValue::from("/dev/pts/101"));

    let (rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    let fx = bridge_with_sentinel(&mut h, 9_002, "/dev/pts/91", "sentinel0002");
    recv_ok(&rx);
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleDiscard { .. })), 0, "保留者沒有哨兵時不得丟棄新哨兵");
    assert_eq!(
        count(&fx, |e| matches!(e, Effect::ConsoleAdopt { client_id, response: None, .. } if client_id == "sentinel0002")),
        1,
        "新哨兵照常登記"
    );
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleClose { .. } | Effect::ConsoleCloseAll)), 0);
    login_ready(&mut h);
    h.deliver_input_barrier(Vec::new());
    let (rows, primary) = console_rows(&h);
    assert_eq!(
        rows.iter().map(|r| (r.0.as_str(), r.2.as_str(), r.4)).collect::<Vec<_>>(),
        vec![("c1", "c1", false), ("sentinel0002", "primary", true)],
        "保留者的順序不變，新哨兵排在後面"
    );
    assert_eq!(primary.as_deref(), Some("sentinel0002"), "新哨兵接手 primary，與 release 前的組成相同");
    assert_eq!(vtty(&mut h), PyValue::from("/dev/pts/91"), "vtty 指向新的 primary");
    assert_eq!(console_list_labels(&mut h), vec!["c1".to_string(), "primary".to_string()]);
    // L5：raw 操作權以新 lease 交還原本的 console，不落到新登記的哨兵。
    let lease = h.core.active_lease().expect("收回後重建 human lease");
    assert_eq!(lease.owner, "human:c1");
    let fx = h.input("c1", b"\x1b[A");
    let raw: Vec<_> = fx
        .iter()
        .filter_map(|e| match e {
            Effect::HumanTx { permit, payload, .. } => Some((permit.class, payload.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(raw, vec![(sw_core::tx_writer::TxClass::HumanRaw, b"\x1b[A".to_vec())], "方向鍵即時送出");
    let fx = h.input("sentinel0002", b"\x1b[A");
    assert_eq!(count(&fx, |e| matches!(e, Effect::HumanTx { .. })), 0, "操作權不落到新哨兵");

    // 過了 grace、掃描只看得到保留者：沒人開著的新哨兵是 primary，`console_list` 不得把它當成過期 console 關掉。
    h.advance(Duration::from_secs(3));
    rpc_scan(&mut h, Some(&["/dev/pts/101"]));
    let (rx, fx) = h.rpc_deferred(SessionRequest::ConsoleList);
    recv_ok(&rx);
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleClose { .. })), 0, "新哨兵不得被清掉");
    assert_eq!(console_list_labels(&mut h), vec!["c1".to_string(), "primary".to_string()]);

    // 保留者正常離開（router 退出時的 console-detach）：READY 的 session 不會沒有 vtty。
    let resp = h.rpc(SessionRequest::ConsoleDetach { client_id: "c1".into() }).unwrap();
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    assert_eq!(h.core.state(), SessionState::Ready);
    assert_eq!(h.core.human_console().primary_client_id.as_deref(), Some("sentinel0002"));
    assert_eq!(vtty(&mut h), PyValue::from("/dev/pts/91"));
    assert_eq!(console_list_labels(&mut h), vec!["primary".to_string()]);
}

/// L6（審查 V053-145f59a-2）：收回後保留者不經 `console-detach` 就消失（minicom 被關掉），由 hub 掃描回收：`session list`
/// 的 vtty 仍指向一起保留的哨兵，不會停在已消失的路徑。
#[test]
fn l6_retained_console_reaped_after_reclaim_leaves_live_vtty() {
    let mut h = ready_with_sentinel();
    h.attach_pty_console("c1", true);
    h.advance(Duration::from_secs(3));
    rpc_scan(&mut h, Some(&["/dev/pts/101"]));
    release_full(&mut h, "agent:t", PyValue::Null);
    let (rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    bridge_with_sentinel(&mut h, 9_002, "/dev/pts/91", "sentinel0002");
    recv_ok(&rx);
    login_ready(&mut h);
    h.deliver_input_barrier(Vec::new());
    h.advance(Duration::from_secs(3));
    let mut closed = 0;
    for _ in 0..3 {
        closed += count(&h.scan(Some(&[])), |e| matches!(e, Effect::ConsoleClose { client_id } if client_id == "c1"));
        h.advance(Duration::from_secs(3));
    }
    assert_eq!(closed, 1, "沒人開著的保留者由 hub 掃描回收");
    let (rows, primary) = console_rows(&h);
    assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), vec![SENTINEL_CID]);
    assert_eq!(primary.as_deref(), Some(SENTINEL_CID));
    assert_eq!(h.core.state(), SessionState::Ready);
    assert_eq!(vtty(&mut h), PyValue::from(SENTINEL_PTS), "vtty 指向仍存在的 primary");
}

/// L8 邊界（審查 V053-fbf0baa-1 的修法只限 release 收回）：clear 時保留的 console 裡沒有 internal 哨兵（哨兵先前已被
/// console-detach），照今天的 Python 規則沿用保留者、丟棄新開的哨兵。
#[test]
fn l8_clear_with_preserved_non_internal_console_still_discards_sentinel() {
    let mut h = ready_with_sentinel();
    h.attach_pty_console("c1", true);
    let resp = h.rpc(SessionRequest::ConsoleDetach { client_id: SENTINEL_CID.into() }).unwrap();
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    assert!(h.core.human_console().consoles.values().all(|c| !c.internal));
    let (rx, mut fx) = h.rpc_deferred(SessionRequest::Clear);
    if count(&fx, |e| matches!(e, Effect::BeginDrain { .. })) > 0 {
        let (epoch, stop) = h.pending_stop();
        fx.extend(h.receipt(epoch, stop).feed());
    }
    assert_eq!(h.core.state(), SessionState::Attaching);
    h.attach_device();
    let fx = bridge_with_sentinel(&mut h, 9_002, "/dev/pts/91", "sentinel0002");
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleDiscard { token: 9_002 })), 1);
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleAdopt { .. })), 0);
    login_ready(&mut h);
    let _ = rx.try_recv();
    assert_eq!(console_rows(&h).0.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), vec!["c1"]);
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

// ---------------- L1：release 時保留有人開著的 PTY console ----------------

/// `ControlEvent::ConsoleScan{source: Rpc}`（manager 在 release 前經 safety lane 送的快照；不做 reap）。
fn rpc_scan(h: &mut CoreHarness, held: Option<&[&str]>) -> Vec<Effect> {
    let now = h.clock.mono_ns();
    h.feed(ControlEvent::ConsoleScan {
        scan: sw_core::human_console::ConsoleScanSnapshot {
            held: held.map(|h| h.iter().map(|s| s.to_string()).collect()),
            taken_at: now,
        },
        source: sw_core::human_console::ScanSource::Rpc,
    })
}

/// (client_id, lifetime, label, vtty, internal) 依 consoles 順序；以及 primary。
fn console_rows(h: &CoreHarness) -> (Vec<(String, u64, String, String, bool)>, Option<String>) {
    let hc = h.core.human_console();
    (
        hc.consoles
            .values()
            .map(|c| (c.client_id.clone(), c.client_lifetime, c.label.clone(), c.vtty.clone(), c.internal))
            .collect(),
        hc.primary_client_id.clone(),
    )
}

fn keep_of(fx: &[Effect]) -> Option<Vec<String>> {
    fx.iter().find_map(|e| match e {
        Effect::ConsoleCloseAllExcept { keep } => Some(keep.clone()),
        _ => None,
    })
}

/// L1：一個 minicom 開著：保留，client id、lifetime、label、路徑、順序與 primary 都不變；hub 只關閉保留以外的。
#[test]
fn l1_one_held_console_retained_unchanged() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    let before = console_rows(&h);
    let gen = h.core.human_console().close_gen;
    let (reply, phase1, _) = release_full(&mut h, "agent:t", PyValue::Null);
    assert_eq!(keep_of(&phase1), Some(vec!["c1".to_string()]));
    assert_eq!(count(&phase1, |e| matches!(e, Effect::ConsoleCloseAll | Effect::ConsoleClose { .. })), 0);
    assert_eq!(h.core.human_console().close_gen, gen + 1, "close 世代照常遞增，撤銷在途的 accept");
    assert_eq!(console_rows(&h), before);
    assert_eq!(reply.get("closed_consoles"), Some(&PyValue::from(0)));
    assert_eq!(reply.get("retained_consoles"), Some(&PyValue::from(1)));
    assert_eq!(vtty(&mut h), PyValue::from("/dev/pts/101"), "RELEASED 期間 vtty 仍指向保留的 primary");
}

/// L1：兩個 minicom 開著：都保留，順序與 primary 不變。
#[test]
fn l1_two_held_consoles_retained_in_order() {
    let mut h = ready_with_sentinel();
    h.attach_pty_console("c1", true);
    h.attach_pty_console("c2", true);
    h.scan(Some(&[SENTINEL_PTS, "/dev/pts/101", "/dev/pts/102"]));
    let before = console_rows(&h);
    assert_eq!(before.1.as_deref(), Some(SENTINEL_CID));
    let (reply, phase1, _) = release_full(&mut h, "agent:t", PyValue::Null);
    assert_eq!(
        keep_of(&phase1),
        Some(vec![SENTINEL_CID.to_string(), "c1".to_string(), "c2".to_string()])
    );
    assert_eq!(console_rows(&h), before);
    assert_eq!(reply.get("closed_consoles"), Some(&PyValue::from(0)));
    assert_eq!(reply.get("retained_consoles"), Some(&PyValue::from(3)));
}

/// L1：一個有人、一個沒人：保留有人的，以及作為 `session list` vtty 的 internal 哨兵（即使它沒人開著）；沒人開著的其他
/// console 照舊關閉，計數只算真的關掉的。
#[test]
fn l1_held_kept_unheld_closed() {
    let mut h = ready_with_sentinel();
    h.attach_pty_console("c2", false);
    h.attach_pty_console("c1", true);
    h.advance(Duration::from_secs(3));
    // RPC 快照不做 reap：沒人開著的 c2（human lease owner，reap 也會保護）與哨兵仍在、但 peer 為 false。
    rpc_scan(&mut h, Some(&["/dev/pts/102"]));
    assert_eq!(h.core.human_console().consoles.len(), 3);
    let (reply, phase1, _) = release_full(&mut h, "agent:t", PyValue::Null);
    assert_eq!(keep_of(&phase1), Some(vec![SENTINEL_CID.to_string(), "c1".to_string()]));
    let (rows, primary) = console_rows(&h);
    assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), vec![SENTINEL_CID, "c1"]);
    assert_eq!(primary.as_deref(), Some(SENTINEL_CID));
    assert_eq!(reply.get("closed_consoles"), Some(&PyValue::from(1)));
    assert_eq!(reply.get("retained_consoles"), Some(&PyValue::from(2)));
    assert_eq!(vtty(&mut h), PyValue::from(SENTINEL_PTS));
    assert_eq!(h.core.retained_human_owner(), None, "owner 的 console 已關閉，不保留 human lease");
}

/// L1：掃描失敗（不知道有沒有人開著）視為有人：全部 PTY console（含 internal 哨兵）保留。
#[test]
fn l1_scan_failure_retains_all_pty() {
    let mut h = ready_with_sentinel();
    h.attach_pty_console("c1", false);
    h.advance(Duration::from_secs(3));
    rpc_scan(&mut h, None);
    let (reply, phase1, _) = release_full(&mut h, "agent:t", PyValue::Null);
    assert_eq!(keep_of(&phase1), Some(vec![SENTINEL_CID.to_string(), "c1".to_string()]));
    assert_eq!(reply.get("retained_consoles"), Some(&PyValue::from(2)));
    assert_eq!(reply.get("closed_consoles"), Some(&PyValue::from(0)));
}

/// L1：剛 attach、還在 `STALE_CONSOLE_GRACE_S` 內（minicom 尚未開啟 slave）的 console 照一般回收規則視為可能有人，保留。
#[test]
fn l1_console_within_attach_grace_retained() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", false);
    rpc_scan(&mut h, Some(&[]));
    let (reply, phase1, _) = release_full(&mut h, "agent:t", PyValue::Null);
    assert_eq!(keep_of(&phase1), Some(vec!["c1".to_string()]));
    assert_eq!(reply.get("retained_consoles"), Some(&PyValue::from(1)));
}

/// L1：已 RELEASED（attach 開埠在途）再 release：再跑一次 Phase 1，有人開著的保留 console 不被關閉。
#[test]
fn l1_rerelease_while_released_keeps_retained() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    release_full(&mut h, "agent:t", PyValue::Null);
    let (_attach_rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    let (_rx, phase1) = h.rpc_deferred(release_req("agent:u", PyValue::Null));
    assert_eq!(keep_of(&phase1), Some(vec!["c1".to_string()]));
    assert!(h.core.human_console().consoles.contains_key("c1"));
}

/// L9：TCP console 不在保留之列（照舊 close-all，回應不出現 retained_consoles）。
#[test]
fn l9_tcp_console_still_closed_on_release() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.connect_stream_console("t1", sw_core::human_console::ConsoleTransportKind::TcpTelnet);
    let (reply, phase1, _) = release_full(&mut h, "agent:t", PyValue::Null);
    assert_eq!(count(&phase1, |e| matches!(e, Effect::ConsoleCloseAll)), 1);
    assert_eq!(keep_of(&phase1), None);
    assert!(h.core.human_console().consoles.is_empty());
    assert_eq!(reply.get("closed_consoles"), Some(&PyValue::from(1)));
    assert_eq!(reply.get("retained_consoles"), None);
}

// ---------------- L4（其餘路徑）、L5：DF-20 與 raw 操作權 ----------------

/// L4：RELEASED 時 `session.attach` 只回 `released:true`（沒有另一條收回路徑），保留的 console 與輸入閘門不變。
#[test]
fn l4_session_attach_in_released_leaves_retained_console() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    release_full(&mut h, "agent:t", PyValue::Null);
    let (resp, fx) = h.rpc_full(SessionRequest::SessionAttach);
    let resp = resp.unwrap();
    assert_eq!(resp.get("released"), Some(&PyValue::Bool(true)), "{resp:?}");
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleClose { .. } | Effect::ConsoleCloseAll | Effect::OpenBridge { .. })), 0);
    assert!(h.core.human_console().consoles.contains_key("c1"));
    h.input("c1", b"q");
    assert_eq!(release_rejected_metas(&h, "c1").len(), 1, "閘門仍開著");
}

/// L4：收回開埠遇 OSError（照 Python 轉 DETACHED）時 console 照樣保留、輸入照樣丟棄；之後 attach 成功再沿用同一個 PTY。
#[test]
fn l4_attach_oserror_then_success_keeps_console() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    release_full(&mut h, "agent:t", PyValue::Null);
    let (rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Other(sw_pal::traits::PalError::io(5, "[Errno 5] Input/output error"))),
    });
    let _ = rx.try_recv();
    assert_eq!(h.core.state(), SessionState::Detached);
    assert!(h.core.human_console().consoles.contains_key("c1"));
    h.input("c1", b"oops\r");
    assert_eq!(release_rejected_metas(&h, "c1").len(), 1);
    let (_attach, fx) = reclaim_ready(&mut h);
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleAdopt { .. })), 0);
    assert_eq!(vtty(&mut h), PyValue::from("/dev/pts/101"));
    h.deliver_input_barrier(Vec::new());
    assert!(!uart_saw(&h, b"oops"));
}

fn lease_id(h: &CoreHarness) -> Option<String> {
    h.core.active_lease().map(|l| l.interactive_id.clone())
}

/// L5（DF-20）：release 前的 interactive_id 失效（RELEASED 期間與收回後都拒絕）；收回後以新 id 重建 human 的 raw 操作權，
/// 仍由原本的 console 取得，不落到另一個保留的 console；方向鍵等即時按鍵可用。
#[test]
fn l5_old_lease_invalid_and_raw_owner_restored_on_same_console() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let reply = h.attach_pty_console("c1", true);
    h.attach_pty_console("c2", true);
    let old = reply
        .get("interactive_session_id")
        .and_then(PyValue::as_str)
        .expect("第一個 console 取得 human lease")
        .to_string();
    assert_eq!(lease_id(&h).as_deref(), Some(old.as_str()));
    release_full(&mut h, "agent:t", PyValue::Null);
    assert_eq!(lease_id(&h), None, "release 使舊 lease 失效");
    let r = h.rpc(send_req(&old, "x", "utf8")).unwrap();
    assert_ne!(r.get("ok"), Some(&PyValue::Bool(true)), "RELEASED 期間舊 id 被拒：{r:?}");

    reclaim_ready(&mut h);
    h.deliver_input_barrier(Vec::new());
    let lease = h.core.active_lease().expect("收回後重建 human lease");
    assert_eq!(lease.owner, "human:c1", "仍由原本的 console 取得");
    assert_ne!(lease.interactive_id, old, "以新 id 重建");
    assert_eq!(
        h.core.human_console().ownership.interactive_owner.as_deref(),
        Some("human:c1")
    );
    let r = h.rpc(send_req(&old, "x", "utf8")).unwrap();
    assert_eq!(r.get("error_code"), Some(&PyValue::from("INTERACTIVE_NOT_FOUND")), "收回後舊 id 仍被拒：{r:?}");
    assert!(
        h.lease_index_ops().iter().any(|op| matches!(
            op,
            LeaseIndexOp::Remove { interactive_id } if *interactive_id == old
        )),
        "舊 id 自全域索引移除"
    );
    let fx = h.input("c1", b"\x1b[A");
    let raw: Vec<_> = fx
        .iter()
        .filter_map(|e| match e {
            Effect::HumanTx { permit, payload, .. } => Some((permit.class, payload.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(raw, vec![(sw_core::tx_writer::TxClass::HumanRaw, b"\x1b[A".to_vec())], "方向鍵即時送出");
    let fx = h.input("c2", b"\x1b[A");
    assert_eq!(count(&fx, |e| matches!(e, Effect::HumanTx { .. })), 0, "操作權不落到另一個 console");
}

// ---------------- L6：RELEASED 期間人離開 minicom ----------------

/// L6：RELEASED 期間人離開 minicom，hub 掃描照一般規則（`reap_stale_consoles`）回收；全部離開後 attach 的行為與今天相同：
/// 關閉一起保留而沒人開著的哨兵、建新的哨兵、不要求輸入屏障、不再丟棄輸入，回應與 L7（沒人開著）的基線逐位元組相同。
#[test]
fn l6_all_leave_while_released_then_attach_same_as_today() {
    let mut h = ready_with_sentinel();
    h.attach_pty_console("c1", true);
    h.advance(Duration::from_secs(3));
    rpc_scan(&mut h, Some(&["/dev/pts/101"]));
    let (reply, _, _) = release_full(&mut h, "agent:t", PyValue::Null);
    assert_eq!(reply.get("retained_consoles"), Some(&PyValue::from(2)));
    assert_eq!(reply.get("closed_consoles"), Some(&PyValue::from(0)));
    assert_eq!(h.core.retained_human_owner(), Some("human:c1"));

    // c1 的 minicom 結束：下一次 hub 掃描看不到 holder，照一般規則回收（RELEASED 時沒有 interactive owner 可保護）。
    let fx = h.scan(Some(&[]));
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleClose { client_id } if client_id == "c1")), 1);
    assert_eq!(h.core.human_console().consoles.keys().collect::<Vec<_>>(), vec![SENTINEL_CID], "哨兵不由掃描回收");
    assert_eq!(vtty(&mut h), PyValue::from(SENTINEL_PTS));

    let (rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    let fx = bridge_with_sentinel(&mut h, 9_002, "/dev/pts/91", "sentinel0002");
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleClose { client_id } if client_id == SENTINEL_CID)), 1);
    assert_eq!(
        count(&fx, |e| matches!(e, Effect::ConsoleAdopt { client_id, .. } if client_id == "sentinel0002")),
        1,
        "全部離開後照今天的行為登記新哨兵"
    );
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleInputBarrier { .. })), 0);
    assert!(h.input_barrier_tokens().is_empty());
    let attach = recv_ok(&rx);
    login_ready(&mut h);
    assert_eq!(h.wire(&attach), L7B_ATTACH, "attach 回應與沒人開著時逐位元組相同");
    assert_eq!(vtty(&mut h), PyValue::from("/dev/pts/91"));
    assert_eq!(h.core.retained_human_owner(), None, "已離開的 owner 不保留 human lease");
    let before = h.wal_meta_events().len();
    h.input("sentinel0002", b"x");
    assert!(
        h.wal_meta_events()[before..]
            .iter()
            .all(|m| m.get("reason") != Some(&PyValue::from("release"))),
        "閘門已關閉，不再以 release 理由丟棄輸入"
    );
}

/// L6：離開又重開同一個 pts。hub 掃描在 minicom 重開前沒有看到空窗時（非 internal console），以及哨兵（internal 不回收，
/// 只更新 peer 判定）在 RELEASED 期間看到空窗又重開時，收回都沿用原本的 PTY 與 vtty。
#[test]
fn l6_leave_and_reopen_same_pts_kept() {
    // 非 internal：minicom 在兩次掃描之間退出又重開同一個 pts，掃描看到的仍是有人開著。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    release_full(&mut h, "agent:t", PyValue::Null);
    let fx = h.scan(Some(&["/dev/pts/101"]));
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleClose { .. })), 0);
    let (_attach, fx) = reclaim_ready(&mut h);
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleAdopt { .. } | Effect::ConsoleClose { .. })), 0);
    assert_eq!(vtty(&mut h), PyValue::from("/dev/pts/101"));

    // 哨兵：RELEASED 期間掃描看到空窗（不回收），之後重開同一個 pts。
    let mut h = ready_with_sentinel();
    h.scan(Some(&[SENTINEL_PTS]));
    release_full(&mut h, "agent:t", PyValue::Null);
    h.advance(Duration::from_secs(3));
    let fx = h.scan(Some(&[]));
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleClose { .. })), 0, "internal 哨兵不由掃描回收");
    assert!(h.core.human_console().consoles.contains_key(SENTINEL_CID));
    h.scan(Some(&[SENTINEL_PTS]));
    let (rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    let fx = bridge_with_sentinel(&mut h, 9_002, "/dev/pts/91", "sentinel0002");
    recv_ok(&rx);
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleDiscard { token: 9_002 })), 1);
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleClose { .. } | Effect::ConsoleAdopt { .. })), 0);
    login_ready(&mut h);
    assert_eq!(vtty(&mut h), PyValue::from(SENTINEL_PTS));
}

/// L6：保留的哨兵在 RELEASED 期間沒人開了（掃描只更新 peer 判定），另一個 console 仍有人開著：收回時哨兵一起沿用，
/// primary 與 vtty 不變，不另建哨兵（審查 V053-145f59a-1、-2）。
#[test]
fn l6_sentinel_left_while_released_kept_with_other_held_console() {
    let mut h = ready_with_sentinel();
    h.attach_pty_console("c1", true);
    h.scan(Some(&[SENTINEL_PTS, "/dev/pts/101"]));
    let (reply, _, _) = release_full(&mut h, "agent:t", PyValue::Null);
    assert_eq!(reply.get("retained_consoles"), Some(&PyValue::from(2)));
    h.advance(Duration::from_secs(3));
    h.scan(Some(&["/dev/pts/101"]));
    assert_eq!(h.core.human_console().consoles.len(), 2, "掃描不回收 internal 哨兵");
    let (rx, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    let fx = bridge_with_sentinel(&mut h, 9_002, "/dev/pts/91", "sentinel0002");
    recv_ok(&rx);
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleDiscard { token: 9_002 })), 1);
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleClose { .. } | Effect::ConsoleAdopt { .. })), 0);
    login_ready(&mut h);
    let (rows, primary) = console_rows(&h);
    assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), vec![SENTINEL_CID, "c1"]);
    assert_eq!(primary.as_deref(), Some(SENTINEL_CID));
    assert_eq!(vtty(&mut h), PyValue::from(SENTINEL_PTS));
}

// ---------------- L8：其他停止路徑的 console 處理 ----------------

/// 本輪新增的保留／閘門機制是否出現在這批效果裡（release 保留、輸入屏障、說明行）。
fn touched_by_retain(fx: &[Effect]) -> bool {
    fx.iter().any(|e| {
        matches!(e, Effect::ConsoleCloseAllExcept { .. } | Effect::ConsoleInputBarrier { .. })
            || matches!(e, Effect::ConsoleOut { item: OutItem::Display { bytes, .. }, .. }
                if String::from_utf8_lossy(bytes).contains("[serialwrap]"))
    })
}

/// 停止排空、worker 回條、重新開埠與登入（clear、recover 共用的收尾）。
fn finish_stop_and_reattach(h: &mut CoreHarness, rx: &Receiver<Result<PyDict, PyErr>>, mut fx: Vec<Effect>) -> Vec<Effect> {
    // READY 的 recover 不一定排空（Python 照狀態走再探）；有 drain 才送回條。
    if count(&fx, |e| matches!(e, Effect::BeginDrain { .. })) > 0 {
        let (epoch, stop) = h.pending_stop();
        fx.extend(h.receipt(epoch, stop).feed());
    }
    if h.core.state() == SessionState::Attaching {
        // clear／recover 交 manager 再解析裝置（`Reattach`），再由 DeviceAttached 開埠。
        h.attach_device();
        fx.extend(h.bridge_ok());
        fx.extend(login_ready(h));
    }
    let _ = rx.try_recv();
    fx
}

/// L8：`clear`、`recover`、拔除、`FLASHING` 的 console 處理不變：不走保留路徑、不送說明行、不丟棄輸入；console 照今天的
/// drain 規則保留（只有 release 會關閉 console），停止後 vtty 與 console 列不變。
#[test]
fn l8_nonrelease_paths_console_handling_unchanged() {
    // clear 與 recover。
    for (name, req) in [
        ("clear", SessionRequest::Clear),
        ("recover", SessionRequest::Recover { timeout_s: 5.0, force: true }),
    ] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        h.attach_pty_console("c1", true);
        let before = console_rows(&h);
        let (rx, fx) = h.rpc_deferred(req);
        let fx = finish_stop_and_reattach(&mut h, &rx, fx);
        assert!(!touched_by_retain(&fx), "{name} 不走保留路徑");
        assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleCloseAll | Effect::ConsoleClose { .. })), 0, "{name}");
        assert_eq!(console_rows(&h), before, "{name} 照今天保留 console 列");
        assert_eq!(h.core.state(), SessionState::Ready, "{name}");
        let n = h.wal_meta_events().len();
        h.input("c1", b"k");
        assert!(
            h.wal_meta_events()[n..].iter().all(|m| m.get("reason") != Some(&PyValue::from("release"))),
            "{name} 後不以 release 理由丟棄輸入"
        );
    }

    // 拔除：照今天進 DETACHED、console 列保留；插回後照常重新 attach。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    let before = console_rows(&h);
    let mut fx = h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: sw_core::mailbox::DetachReason::Removed,
    });
    let (epoch, stop) = h.pending_stop();
    fx.extend(h.receipt(epoch, stop).feed());
    assert_eq!(h.core.state(), SessionState::Detached);
    assert!(!touched_by_retain(&fx), "拔除不走保留路徑");
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleCloseAll | Effect::ConsoleClose { .. })), 0);
    assert_eq!(console_rows(&h), before);

    // FLASHING：release 照今天回 FLASHING_BUSY，console 不動。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    h.force_state(SessionState::Flashing);
    let before = console_rows(&h);
    let (reply, fx) = h.rpc_full(release_req("agent:t", PyValue::Null));
    assert_eq!(reply.unwrap().get("error_code"), Some(&PyValue::from("FLASHING_BUSY")));
    assert!(!touched_by_retain(&fx));
    assert_eq!(console_rows(&h), before);
}

/// L8：`RELEASED` 期間再下 `session clear`（照今天只回 `released:true`）、拔插（照今天維持 RELEASED）時，保留的 console
/// 照該操作原本的規則不動、輸入照樣丟棄；之後 `device attach` 收回沿用同一個 PTY。
#[test]
fn l8_clear_and_hotplug_while_released_keep_retained() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    release_full(&mut h, "agent:t", PyValue::Null);
    let before = console_rows(&h);

    let (reply, fx) = h.rpc_full(SessionRequest::Clear);
    assert_eq!(reply.unwrap().get("released"), Some(&PyValue::Bool(true)));
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleClose { .. } | Effect::ConsoleCloseAll | Effect::OpenBridge { .. })), 0);
    assert_eq!(h.core.state(), SessionState::Released);

    let mut fx = h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: sw_core::mailbox::DetachReason::Removed,
    });
    assert_eq!(h.core.state(), SessionState::Released);
    fx.extend(h.input("c1", b"x"));
    h.attach_device();
    assert_eq!(h.core.state(), SessionState::Released, "插回照今天維持 RELEASED 保護");
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleClose { .. } | Effect::ConsoleCloseAll)), 0);
    assert_eq!(console_rows(&h), before);
    assert_eq!(release_rejected_metas(&h, "c1").len(), 1, "拔插期間輸入照樣丟棄");

    let (_attach, fx) = reclaim_ready(&mut h);
    assert_eq!(count(&fx, |e| matches!(e, Effect::ConsoleAdopt { .. } | Effect::ConsoleClose { .. })), 0);
    assert_eq!(vtty(&mut h), PyValue::from("/dev/pts/101"));
    h.deliver_input_barrier(Vec::new());
    assert!(!uart_saw(&h, b"x"));
}
