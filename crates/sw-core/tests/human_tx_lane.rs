//! P6 Task 6：human TX lane（07 D-15、D-22）。
//!
//! 一律 `set_auto_complete_human_tx(false)`，以 `complete_human_tx` 手動結算。
#![cfg(feature = "test-fakes")]
mod support;

use support::*;
use sw_core::admission::{AdmissionFlag, FreezeOutcome};
use sw_core::deferred::InvalidateReason;
use sw_core::human_console::human_tx::{BacklogItem, BacklogKind, HumanTxTag};
use sw_core::human_console::ConsoleTransportKind;
use sw_core::mailbox::ControlEvent;
use sw_core::session_core::*;
use sw_core::tx_writer::{FenceReject, TxClass, TxReport};
use sw_pal::traits::{TxOutcome, TxResult};
use sw_proto::constants::HUMAN_TX_BACKLOG_MAX_BYTES;
use sw_proto::pyjson::PyValue;

fn human_txs(effects: &[Effect]) -> Vec<(TxClass, String, Vec<u8>)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::HumanTx { permit, payload, .. } => {
                Some((permit.class, permit.source.clone(), payload.clone()))
            }
            _ => None,
        })
        .collect()
}

fn manual(cids: &[&str]) -> CoreHarness {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    for cid in cids {
        h.connect_stream_console(cid, ConsoleTransportKind::TcpTelnet);
    }
    h
}

/// c1 human lease（PTY，自動開 lease 並成為 raw owner）。
fn manual_lease() -> CoreHarness {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    h.attach_pty_console("c1", true);
    h
}

#[test]
fn single_job_in_flight() {
    let mut h = manual(&["c1"]);
    let fx1 = h.input("c1", b"a");
    let fx2 = h.input("c1", b"b");
    assert_eq!(human_txs(&fx1), vec![(TxClass::HumanRaw, "human:c1".to_string(), b"a".to_vec())]);
    assert!(human_txs(&fx2).is_empty(), "同時只有一筆在途");
    let fx3 = h.complete_human_tx(TxOutcome::Completed(1), None);
    assert_eq!(human_txs(&fx3), vec![(TxClass::HumanRaw, "human:c1".to_string(), b"b".to_vec())]);
}

#[test]
fn tcp_disconnect_preserves_backlogged_input_until_the_lane_finishes() {
    let mut control = manual(&["c1"]);
    control.input("c1", b"first");
    control.input("c1", b"status\r");
    let control_next = control.complete_human_tx(TxOutcome::Completed(5), None);
    assert_eq!(
        human_txs(&control_next),
        vec![(TxClass::HumanRaw, "human:c1".to_string(), b"status\r".to_vec())],
        "不斷線對照仍依序送出 backlog"
    );

    let mut disconnected = manual(&["c1"]);
    disconnected.input("c1", b"first");
    disconnected.input("c1", b"status\r");
    disconnected.disconnect("c1");
    assert!(
        disconnected.core.human_console().consoles.contains_key("c1"),
        "backlog 尚未送出時不得移除 TCP console"
    );

    let next = disconnected.complete_human_tx(TxOutcome::Completed(5), None);
    assert_eq!(
        human_txs(&next),
        vec![(TxClass::HumanRaw, "human:c1".to_string(), b"status\r".to_vec())],
        "斷線前已入 lane 的輸入仍依序送出"
    );
    let finished = disconnected.complete_human_tx(TxOutcome::Completed(7), None);
    assert!(human_txs(&finished).is_empty());
    assert!(
        !disconnected.core.human_console().consoles.contains_key("c1"),
        "最後一筆 TX 結算後才移除 TCP console"
    );
    assert_eq!(
        disconnected
            .human_tx()
            .iter()
            .filter(|(_, _, payload)| payload == b"status\r")
            .count(),
        1,
        "status 只能送出一次"
    );
}

#[test]
fn pty_console_detach_rpc_preserves_backlogged_input_until_the_lane_finishes() {
    let mut h = manual_lease();
    h.input("c1", b"first");
    h.input("c1", b"status\r");

    let (reply, _) = h.rpc_full(SessionRequest::ConsoleDetach {
        client_id: "c1".into(),
    });
    assert_eq!(reply.expect("detach RPC 回覆")["ok"], PyValue::Bool(true));
    assert!(
        h.core.human_console().consoles.contains_key("c1"),
        "detach RPC 後仍需保留已受理輸入的 client"
    );

    let next = h.complete_human_tx(TxOutcome::Completed(5), None);
    assert_eq!(
        human_txs(&next),
        vec![(TxClass::HumanRaw, "human:c1".to_string(), b"status\r".to_vec())]
    );
    h.complete_human_tx(TxOutcome::Completed(7), None);
    assert!(
        !h.core.human_console().consoles.contains_key("c1"),
        "detach RPC 的 client 要在 backlog 結算後移除"
    );
    assert_eq!(
        h.human_tx()
            .iter()
            .filter(|(_, _, payload)| payload == b"status\r")
            .count(),
        1,
        "status 只能送出一次"
    );
}

#[test]
fn disconnect_pending_input_rejected_by_recovery_has_warning_and_wal() {
    let mut h = manual(&["c1"]);
    h.input("c1", b"first");
    h.input("c1", b"status\r");
    h.disconnect("c1");

    let invalidated = h.invalidate(InvalidateReason::Recovery);
    assert!(
        invalidated.iter().any(|effect| matches!(effect, Effect::Warn(message) if message.contains("client_id=c1") && message.contains("recovery"))),
        "recovery 拒絕待送輸入時必須有 WARNING"
    );
    assert!(
        invalidated.iter().any(|effect| matches!(effect, Effect::WalMeta { meta, .. } if meta.get("event").and_then(PyValue::as_str) == Some("console_input_rejected"))),
        "recovery 拒絕待送輸入時必須有 WAL META"
    );

    let settled = h.complete_human_tx(TxOutcome::Completed(5), None);
    assert!(human_txs(&settled).is_empty(), "失效輸入不得送到 UART");
    assert_eq!(
        h.human_tx()
            .iter()
            .filter(|(_, _, payload)| payload == b"status\r")
            .count(),
        0,
        "不可送狀態中的 backlog 不得重送"
    );
    assert!(
        !h.core.human_console().consoles.contains_key("c1"),
        "拒絕待送輸入並結算在途 job 後移除已斷線 client"
    );
}

#[test]
fn disconnect_preserves_replay_before_later_input_in_original_order() {
    let mut h = manual_lease();
    h.input("c1", b"first");

    let (adm, _) = h.fg_begin(true);
    h.seed_deferred("c1", b"x");
    let replayed = h.fg_finish(adm);
    assert!(human_txs(&replayed).is_empty(), "first 尚在途，x 應排在 lane 中");

    h.input("c1", b"y");
    h.disconnect("c1");

    let next = h.complete_human_tx(TxOutcome::Completed(5), None);
    assert_eq!(
        human_txs(&next),
        vec![(TxClass::HumanReplay, "human:c1".to_string(), b"x".to_vec())],
        "已受理的 Replay x 必須先於後續 Input y"
    );
    let last = h.complete_human_tx(TxOutcome::Completed(1), None);
    assert_eq!(
        human_txs(&last),
        vec![(TxClass::HumanRaw, "human:c1".to_string(), b"y".to_vec())]
    );
    assert!(human_txs(&h.complete_human_tx(TxOutcome::Completed(1), None)).is_empty());
    let sent = h.human_tx();
    for payload in [b"first".as_slice(), b"x".as_slice(), b"y".as_slice()] {
        assert_eq!(
            sent.iter().filter(|(_, _, actual)| actual.as_slice() == payload).count(),
            1,
            "每段已受理輸入只送出一次：{sent:?}"
        );
    }
    assert!(!h.core.human_console().consoles.contains_key("c1"));

    let mut invalidated = manual_lease();
    invalidated.input("c1", b"first");
    let (adm, _) = invalidated.fg_begin(true);
    invalidated.seed_deferred("c1", b"x");
    invalidated.fg_finish(adm);
    invalidated.input("c1", b"y");
    invalidated.disconnect("c1");
    let rejected = invalidated.invalidate(InvalidateReason::Recovery);
    assert!(
        rejected.iter().any(|effect| matches!(effect, Effect::WalMeta { meta, .. }
            if meta.get("event").and_then(PyValue::as_str) == Some("console_input_rejected")
                && meta.get("reason").and_then(PyValue::as_str) == Some("recovery")
                && meta.get("bytes").and_then(PyValue::as_i64) == Some(2)
                && meta.get("items").and_then(PyValue::as_i64) == Some(2))),
        "狀態失效須同時記錄待送 Replay x 與 Input y"
    );
    assert!(
        rejected.iter().any(|effect| matches!(effect, Effect::Warn(message) if message.contains("reason=recovery") && message.contains("bytes=2"))),
        "狀態失效時不得無聲丟棄已受理輸入"
    );
    assert!(human_txs(&invalidated.complete_human_tx(TxOutcome::Completed(5), None)).is_empty());
    assert_eq!(
        invalidated.human_tx().iter().filter(|(_, _, payload)| payload == b"x" || payload == b"y").count(),
        0,
        "Recovery 後不得送出已拒絕的 Replay／Input"
    );
}

#[test]
fn disconnected_in_flight_input_rejection_tracks_recovery_outcome() {
    let mut rejected = manual(&["c1"]);
    rejected.input("c1", b"first");
    rejected.input("c1", b"status\r");
    rejected.disconnect("c1");
    let started = rejected.complete_human_tx(TxOutcome::Completed(5), None);
    assert_eq!(human_txs(&started).len(), 1, "status 已出列並等待 writer 結算");
    let invalidated = rejected.invalidate(InvalidateReason::Recovery);
    assert!(
        !invalidated.iter().any(|effect| matches!(effect, Effect::WalMeta { meta, .. } if meta.get("event").and_then(PyValue::as_str) == Some("console_input_rejected"))),
        "在途輸入的提交結果未明前不得先記為拒絕"
    );

    let not_submitted = rejected.complete_human_tx(TxOutcome::NotSubmitted, None);
    assert!(
        not_submitted.iter().any(|effect| matches!(effect, Effect::Warn(message) if message.contains("client_id=c1") && message.contains("reason=recovery") && message.contains("bytes=7"))),
        "Recovery 下未提交的在途輸入必須有 WARNING"
    );
    assert!(
        not_submitted.iter().any(|effect| matches!(effect, Effect::WalMeta { meta, .. }
            if meta.get("event").and_then(PyValue::as_str) == Some("console_input_rejected")
                && meta.get("reason").and_then(PyValue::as_str) == Some("recovery")
                && meta.get("bytes").and_then(PyValue::as_i64) == Some(7)
                && meta.get("items").and_then(PyValue::as_i64) == Some(1))),
        "Recovery 下未提交的在途輸入必須寫入精確 WAL 拒絕紀錄"
    );
    assert!(human_txs(&not_submitted).is_empty(), "失效輸入不得重新送到 UART");
    assert!(
        !rejected.core.human_console().consoles.contains_key("c1"),
        "在途輸入結算後移除已斷線 client"
    );

    let mut accepted = manual(&["c1"]);
    accepted.input("c1", b"first");
    accepted.input("c1", b"status\r");
    accepted.disconnect("c1");
    accepted.complete_human_tx(TxOutcome::Completed(5), None);
    accepted.invalidate(InvalidateReason::Recovery);
    let completed = accepted.complete_human_tx(TxOutcome::Completed(7), None);
    assert!(
        !completed.iter().any(|effect| matches!(effect, Effect::WalMeta { meta, .. } if meta.get("event").and_then(PyValue::as_str) == Some("console_input_rejected"))),
        "已完整提交的輸入不得誤記為拒絕"
    );
    assert!(
        !completed.iter().any(|effect| matches!(effect, Effect::Warn(message) if message.contains("reason=recovery"))),
        "已完整提交的輸入不得產生拒絕 WARNING"
    );
}

#[test]
fn disconnected_in_flight_input_rejection_survives_release_orphaning() {
    let mut h = manual(&["c1"]);
    h.input("c1", b"first");
    h.input("c1", b"status\r");
    h.disconnect("c1");
    h.complete_human_tx(TxOutcome::Completed(5), None);

    h.begin_stop(sw_core::drain::StopKind::Release);
    let not_submitted = h.complete_human_tx(TxOutcome::NotSubmitted, None);
    assert!(
        not_submitted.iter().any(|effect| matches!(effect, Effect::Warn(message) if message.contains("client_id=c1") && message.contains("reason=release") && message.contains("bytes=7"))),
        "Release drain 將在途 job 轉為 orphan 後仍須 WARNING"
    );
    assert!(
        not_submitted.iter().any(|effect| matches!(effect, Effect::WalMeta { meta, .. }
            if meta.get("event").and_then(PyValue::as_str) == Some("console_input_rejected")
                && meta.get("reason").and_then(PyValue::as_str) == Some("release")
                && meta.get("bytes").and_then(PyValue::as_i64) == Some(7)
                && meta.get("items").and_then(PyValue::as_i64) == Some(1))),
        "Release drain 的 orphan 未提交輸入仍須寫入 WAL 拒絕紀錄"
    );
}

#[test]
fn rejected_then_new_input_keeps_order() {
    let mut h = manual(&["c1"]);
    h.input("c1", b"a");
    let (adm, _) = h.fg_begin(true);
    h.input("c1", b"b");
    h.complete_human_tx(TxOutcome::NotSubmitted, Some(FenceReject::HumanAdmissionClosed));
    let fx = h.fg_finish(adm);
    assert_eq!(human_txs(&fx), vec![(TxClass::HumanReplay, "human:c1".to_string(), b"ab".to_vec())]);
}

#[test]
fn revoked_deferred_replay_preserves_each_classified_input() {
    const PASSWORD_PROFILE: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    password_regex: 'Password:'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: t, act_no: 1, alias: t+1, device_by_id: /s/by-id/usb-A}\n";

    let mut h = CoreHarness::new(PASSWORD_PROFILE);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    h.attach_pty_console("c1", true);
    h.rx.observe_password_prompt_bytes(b"Password: ");
    let (adm, _) = h.fg_begin(true);
    h.input("c1", b"first-secret\r");
    h.input("c1", b"second-secret");
    let first_replay = h.fg_finish(adm);
    assert!(!human_txs(&first_replay).is_empty(), "前景結束必須開始 deferred replay");

    let (second_adm, _) = h.fg_begin(true);
    let revoked = h.complete_human_tx(
        TxOutcome::NotSubmitted,
        Some(FenceReject::ReplayRevoked),
    );
    assert!(human_txs(&revoked).is_empty(), "撤銷的 replay 不得在新前景期間送出");

    let retry = h.fg_finish(second_adm);
    let mut replayed = human_txs(&retry);
    if let Some((_, _, payload)) = replayed.first() {
        let next = h.complete_human_tx(TxOutcome::Completed(payload.len()), None);
        replayed.extend(human_txs(&next));
    }
    assert_eq!(
        replayed,
        vec![
            (
                TxClass::HumanReplay,
                "human:c1".to_string(),
                b"first-secret\r".to_vec(),
            ),
            (
                TxClass::HumanReplay,
                "human:c1".to_string(),
                b"second-secret".to_vec(),
            ),
        ],
        "同一 secret snapshot 的各筆 actor 輸入，在撤銷後重放也必須保留原邊界"
    );
}

#[test]
fn late_rejection_after_finish_is_replayed() {
    let mut h = manual(&["c1"]);
    h.input("c1", b"a");
    let (adm, _) = h.fg_begin(true);
    h.fg_finish(adm);
    let fx = h.complete_human_tx(TxOutcome::NotSubmitted, Some(FenceReject::OwnerMismatch));
    assert_eq!(human_txs(&fx), vec![(TxClass::HumanReplay, "human:c1".to_string(), b"a".to_vec())]);
}

#[test]
fn rejected_with_stale_epoch_dropped() {
    let mut h = manual(&["c1"]);
    h.input("c1", b"a");
    h.invalidate(InvalidateReason::QuietRearm);
    let fx = h.complete_human_tx(TxOutcome::NotSubmitted, Some(FenceReject::InputStale));
    assert!(human_txs(&fx).is_empty());
    assert_eq!(h.deferred_len("c1"), 0);
    assert!(h.warns().iter().any(|w| w.contains("reason=stale_epoch")));
}

#[test]
fn human_raw_partial_not_resent() {
    let mut h = manual(&["c1"]);
    h.input("c1", b"abc");
    let fx = h.complete_human_tx(TxOutcome::Completed(1), None);
    assert!(human_txs(&fx).is_empty());
    assert_eq!(h.deferred_len("c1"), 0);
    assert!(h
        .warns()
        .iter()
        .any(|w| w.contains("outcome=partial") && w.contains("written=1") && w.contains("len=3")));
}

#[test]
fn human_raw_unknown_not_resent() {
    let mut h = manual(&["c1"]);
    h.input("c1", b"abc");
    let fx = h.complete_human_tx(TxOutcome::Unknown { confirmed: 1 }, None);
    assert!(human_txs(&fx).is_empty());
    assert!(h.warns().iter().any(|w| w.contains("outcome=unknown")));
}

#[test]
fn backlog_overflow_clears_client() {
    let mut h = manual(&["c1", "c2"]);
    h.input("c1", b"a"); // 在途、不結算
    h.input("c2", b"q\r"); // c2 line（不進 lane）
    let chunk = vec![b'z'; 8192];
    let mut sent = 0usize;
    while sent <= HUMAN_TX_BACKLOG_MAX_BYTES {
        h.input("c1", &chunk);
        sent += chunk.len();
    }
    assert!(h.warns().iter().any(|w| w.contains("human TX backlog") && w.contains("client_id=c1")));
    // 結算 a 後 lane 不會再送出 c1 被清空的 backlog
    let fx = h.complete_human_tx(TxOutcome::Completed(1), None);
    let after: usize = human_txs(&fx).iter().map(|(_, _, p)| p.len()).sum();
    assert!(after < HUMAN_TX_BACKLOG_MAX_BYTES, "溢位時整段清空");
}

#[test]
fn replay_items_are_serialized() {
    let mut h = manual(&["c1", "c2"]);
    let (adm, _) = h.fg_begin(false);
    h.input("c1", b"x"); // owner＋admission 關 → defer
    h.seed_deferred("c2", b"y");
    let fx = h.fg_finish(adm);
    assert_eq!(human_txs(&fx), vec![(TxClass::HumanReplay, "human:c1".to_string(), b"x".to_vec())]);
    let hold = h.last_human_permit().unwrap().replay_hold;
    assert!(hold.is_some());
    assert_eq!(h.replay_hold().unwrap().remaining, 2);
    let fx = h.complete_human_tx(TxOutcome::Completed(1), None);
    assert_eq!(human_txs(&fx), vec![(TxClass::HumanReplay, "human:c2".to_string(), b"y".to_vec())]);
    assert_eq!(h.last_human_permit().unwrap().replay_hold, hold, "同一 hold");
    assert!(h.replay_hold().is_some());
    h.complete_human_tx(TxOutcome::Completed(1), None);
    assert_eq!(h.replay_hold(), None, "remaining 降到 0 後才釋放");
    assert_eq!(h.fence_replay_auth(), None);
}

#[test]
fn ownership_change_mid_replay_redefers_unsent() {
    let mut h = manual_lease();
    h.connect_stream_console("c2", ConsoleTransportKind::TcpTelnet);
    // 建立 c1 "x"、c2 "y" 的 deferred：c1 suspend 期間 defer；c2 以 owner 身分在 admission 關閉時 defer
    let (adm, _) = h.fg_begin(true);
    h.input("c1", b"x");
    h.seed_deferred("c2", b"y");
    let fx = h.fg_finish(adm);
    assert_eq!(human_txs(&fx), vec![(TxClass::HumanReplay, "human:c1".to_string(), b"x".to_vec())]);
    let first_hold = h.last_human_permit().unwrap().replay_hold.unwrap();
    let mark = h.human_tx().len();
    let (adm2, _) = h.fg_begin(true);
    assert_eq!(h.fence_replay_auth(), None);
    assert_eq!(h.deferred_len("c2"), 1, "y 已立即放回");
    h.input("c1", b"n");
    h.complete_human_tx(TxOutcome::NotSubmitted, Some(FenceReject::ReplayRevoked));
    assert_eq!(h.human_tx().len(), mark, "兩次 fg 之間無新 HumanTx");
    let fx = h.fg_finish(adm2);
    assert_eq!(human_txs(&fx), vec![(TxClass::HumanReplay, "human:c1".to_string(), b"xn".to_vec())]);
    let second_hold = h.last_human_permit().unwrap().replay_hold.unwrap();
    assert_ne!(second_hold, first_hold);
    let fx = h.complete_human_tx(TxOutcome::Completed(2), None);
    assert_eq!(human_txs(&fx), vec![(TxClass::HumanReplay, "human:c2".to_string(), b"y".to_vec())]);
    assert_eq!(h.last_human_permit().unwrap().replay_hold, Some(second_hold));
}

#[test]
fn revoked_replay_completed_before_revoke_is_kept() {
    let mut h = manual_lease();
    h.connect_stream_console("c2", ConsoleTransportKind::TcpTelnet);
    let (adm, _) = h.fg_begin(true);
    h.input("c1", b"x");
    h.seed_deferred("c2", b"y");
    h.fg_finish(adm);
    let (adm2, _) = h.fg_begin(true);
    let warns = h.warns().len();
    let fx = h.complete_human_tx(TxOutcome::Completed(1), None);
    assert!(human_txs(&fx).is_empty(), "不重送 x");
    assert_eq!(h.warns().len(), warns, "已提交者照實記錄、無 WARNING");
    assert_eq!(h.deferred_len("c2"), 1);
    let fx = h.fg_finish(adm2);
    assert_eq!(human_txs(&fx), vec![(TxClass::HumanReplay, "human:c2".to_string(), b"y".to_vec())]);
}

#[test]
fn replay_hold_released_on_stale_epoch() {
    let mut h = manual_lease();
    let (adm, _) = h.fg_begin(true);
    h.input("c1", b"x");
    h.fg_finish(adm);
    assert!(h.replay_hold().is_some());
    h.invalidate(InvalidateReason::QuietRearm);
    h.complete_human_tx(TxOutcome::NotSubmitted, Some(FenceReject::InputStale));
    assert_eq!(h.deferred_len("c1"), 0);
    assert!(h.warns().iter().any(|w| w.contains("reason=stale_epoch")));
    assert_eq!(h.replay_hold(), None);
    assert_eq!(h.fence_replay_auth(), None);
    assert!(!h.foreground_busy(), "失效不會讓 hold 卡住前景");
}

#[test]
fn new_replay_point_waits_for_revoked_in_flight() {
    let mut h = manual_lease();
    let (adm, _) = h.fg_begin(true);
    h.input("c1", b"x");
    h.fg_finish(adm);
    let (adm2, _) = h.fg_begin(true); // 撤銷
    h.input("c1", b"n");
    let fx = h.fg_finish(adm2);
    assert!(human_txs(&fx).is_empty(), "revoked 在途未結算前不回放");
    assert!(!h.foreground_busy(), "revoked hold 不算前景忙");
    let fx = h.complete_human_tx(TxOutcome::NotSubmitted, Some(FenceReject::ReplayRevoked));
    assert_eq!(human_txs(&fx), vec![(TxClass::HumanReplay, "human:c1".to_string(), b"xn".to_vec())]);
}

#[test]
fn human_tx_settles_ledger_each_chunk() {
    let mut h = manual(&["c1"]);
    h.set_auto_complete_human_tx(true);
    let mut settles = 0usize;
    let mut ops = Vec::new();
    let mut settled_ops = Vec::new();
    for _ in 0..1000 {
        let fx = h.input("c1", b"k");
        for e in &fx {
            match e {
                Effect::HumanTx { permit, .. } => ops.push(permit.op_id),
                Effect::SettleTx { op_id, .. } => {
                    settles += 1;
                    assert!(ops.contains(op_id));
                    settled_ops.push(*op_id);
                }
                _ => {}
            }
        }
    }
    assert_eq!(ops.len(), 1000);
    assert_eq!(settles, 1000, "每個 HumanTxCompleted 恰一個 SettleTx（D-15(6)）");
    assert_eq!(settled_ops, ops, "SettleTx 的 op_id 與各 HumanTx permit 一一對應（不重複、不遺漏）");
}

// ---------------------------------------------------------------------------
// p6-cloud 審查回歸（ac46a0e..1f1fa67）
// ---------------------------------------------------------------------------

/// High（2f4f76a）：revoked 在途回放結算時，若新前景命令已出列，延後的回放不得在命令執行中送出。
#[test]
fn deferred_replay_after_revoked_waits_for_idle_foreground() {
    use sw_core::mailbox::ControlEvent;
    use sw_core::op_runner::OpOutcome;
    use sw_proto::pydict;
    let mut h = manual_lease();
    let (adm, _) = h.fg_begin(true);
    h.input("c1", b"x");
    h.fg_finish(adm); // x 以 HumanReplay 在途
    let (adm2, _) = h.fg_begin(true); // 撤銷
    h.input("c1", b"n");
    h.fg_finish(adm2); // revoked 在途 → 延後
    let c = h.start_foreground_command("echo c");
    let fx = h.complete_human_tx(TxOutcome::NotSubmitted, Some(FenceReject::ReplayRevoked));
    assert!(human_txs(&fx).is_empty(), "前景命令執行中不得回放：{:?}", human_txs(&fx));
    assert_eq!(h.fence_replay_auth(), None, "命令執行中不得授權回放");
    assert_eq!(h.deferred_len("c1"), 2, "x、n 仍留在 deferred");
    let epoch = h.epoch();
    let fx = h.feed(ControlEvent::OpFinished {
        op_id: c.op_id,
        epoch,
        outcome: OpOutcome::CommandResult(pydict! { "ok" => true, "stdout" => "c" }),
        after_rx_seq: None,
    });
    assert_eq!(human_txs(&fx), vec![(TxClass::HumanReplay, "human:c1".to_string(), b"xn".to_vec())]);
    let order = h.tx_order();
    let pos_cmd = order.iter().position(|(c, p)| *c == TxClass::Command && p == b"echo c\n").unwrap();
    let pos_xn = order.iter().position(|(c, p)| *c == TxClass::HumanReplay && p == b"xn").unwrap();
    assert!(pos_cmd < pos_xn, "回放在命令之後：{order:?}");
}

/// 斷線前已接受的 Replay backlog 依序送出，直到完成後才移除 console。
#[test]
fn disconnect_settles_backlogged_replay_hold() {
    let mut h = manual(&["c1", "c2"]);
    let (adm, _) = h.fg_begin(false);
    h.input("c1", b"x");
    h.seed_deferred("c2", b"y");
    h.fg_finish(adm);
    assert_eq!(h.replay_hold().unwrap().remaining, 2);
    h.disconnect("c2");
    let next = h.complete_human_tx(TxOutcome::Completed(1), None);
    assert_eq!(
        human_txs(&next),
        vec![(TxClass::HumanReplay, "human:c2".to_string(), b"y".to_vec())],
        "c2 唯一的 Replay backlog 必須在 c1 的在途 job 後送出"
    );
    assert_eq!(h.replay_hold().unwrap().remaining, 1, "c2 的 Replay 尚未結算");
    assert!(h.core.human_console().consoles.contains_key("c2"));
    assert!(human_txs(&h.complete_human_tx(TxOutcome::Completed(1), None)).is_empty());
    assert_eq!(h.replay_hold(), None, "所有 Replay 結算後才釋放 hold");
    assert_eq!(h.fence_replay_auth(), None);
    assert!(!h.foreground_busy(), "hold 釋放後前景不忙");
    let sent = h.human_tx();
    assert_eq!(
        sent.iter().filter(|(_, source, payload)| source == "human:c2" && payload == b"y").count(),
        1,
        "斷線前已接受的 Replay 只能送出一次"
    );
    assert!(!h.core.human_console().consoles.contains_key("c2"));
    let c = h.start_foreground_command("echo after");
    let _ = c;

    let mut invalidated = manual(&["c1", "c2"]);
    let (adm, _) = invalidated.fg_begin(false);
    invalidated.input("c1", b"x");
    invalidated.seed_deferred("c2", b"y");
    invalidated.fg_finish(adm);
    invalidated.disconnect("c2");
    let rejected = invalidated.invalidate(InvalidateReason::Recovery);
    assert!(
        rejected.iter().any(|effect| matches!(effect, Effect::Warn(message)
            if message.contains("client_id=c2") && message.contains("reason=recovery") && message.contains("bytes=1"))),
        "Replay backlog 因 Recovery 失效時必須寫 WARNING"
    );
    assert!(
        rejected.iter().any(|effect| matches!(effect, Effect::WalMeta { meta, .. }
            if meta.get("event").and_then(PyValue::as_str) == Some("console_input_rejected")
                && meta.get("client_id").and_then(PyValue::as_str) == Some("c2")
                && meta.get("reason").and_then(PyValue::as_str) == Some("recovery")
                && meta.get("bytes").and_then(PyValue::as_i64) == Some(1)
                && meta.get("items").and_then(PyValue::as_i64) == Some(1))),
        "Replay backlog 因 Recovery 失效時必須寫完整 WAL 拒絕紀錄"
    );
    assert!(human_txs(&invalidated.complete_human_tx(TxOutcome::Completed(1), None)).is_empty());
    assert_eq!(
        invalidated
            .human_tx()
            .iter()
            .filter(|(_, source, payload)| source == "human:c2" && payload == b"y")
            .count(),
        0,
        "Recovery 後不得送出已拒絕的 Replay"
    );
}

#[test]
fn detach_preserves_replay_only_backlog_until_the_lane_finishes() {
    let mut h = manual_lease();
    h.input("c1", b"first");
    let (adm, _) = h.fg_begin(true);
    h.seed_deferred("c1", b"replay");
    h.fg_finish(adm);
    assert_eq!(h.replay_hold().unwrap().remaining, 1);

    let (reply, _) = h.rpc_full(SessionRequest::ConsoleDetach {
        client_id: "c1".into(),
    });
    assert_eq!(reply.expect("detach RPC 回覆")["ok"], PyValue::Bool(true));
    assert!(
        h.core.human_console().consoles.contains_key("c1"),
        "Replay-only backlog 尚未送完時不得移除 detach 的 console"
    );

    let next = h.complete_human_tx(TxOutcome::Completed(5), None);
    assert_eq!(
        human_txs(&next),
        vec![(TxClass::HumanReplay, "human:c1".to_string(), b"replay".to_vec())],
        "detach 前已接受的 Replay 須排在在途輸入之後"
    );
    assert!(h.core.human_console().consoles.contains_key("c1"));
    assert!(human_txs(&h.complete_human_tx(TxOutcome::Completed(6), None)).is_empty());
    assert_eq!(h.replay_hold(), None);
    assert!(!h.core.human_console().consoles.contains_key("c1"));
    assert_eq!(
        h.human_tx()
            .iter()
            .filter(|(_, source, payload)| source == "human:c1" && payload == b"replay")
            .count(),
        1,
        "detach 前已接受的 Replay 只能送出一次"
    );
}

#[test]
fn disconnect_preserves_deferred_input_until_it_is_replayed() {
    let mut h = manual_lease();
    h.input("c1", b"first");
    let (adm, _) = h.fg_begin(true);
    h.seed_deferred("c1", b"deferred");
    assert_eq!(h.deferred_len("c1"), b"deferred".len());

    let replayed = h.fg_finish(adm);
    assert!(human_txs(&replayed).is_empty(), "Replay 應排在 first 的在途 job 後");
    assert_eq!(h.deferred_len("c1"), 0, "deferred input 已轉成 Replay");
    let backlog = h
        .core
        .human_console()
        .lane
        .backlog_front()
        .expect("deferred input 已形成 Replay backlog");
    assert!(matches!(backlog.kind, BacklogKind::Replay { .. }));
    assert_eq!(backlog.payload, b"deferred");

    h.disconnect("c1");
    assert!(
        h.core.human_console().consoles.contains_key("c1"),
        "已轉成 Replay 的已接受輸入仍須延後移除 console"
    );

    let next = h.complete_human_tx(TxOutcome::Completed(5), None);
    assert_eq!(
        human_txs(&next),
        vec![(TxClass::HumanReplay, "human:c1".to_string(), b"deferred".to_vec())],
        "斷線前已接受的 Replay 須在 first 的在途 job 後送出"
    );
    assert!(human_txs(&h.complete_human_tx(TxOutcome::Completed(8), None)).is_empty());
    assert!(!h.core.human_console().consoles.contains_key("c1"));
    assert_eq!(
        h.human_tx()
            .iter()
            .filter(|(_, source, payload)| source == "human:c1" && payload == b"deferred")
            .count(),
        1,
        "deferred input 回放只能送出一次"
    );
}

/// High（2f4f76a）：backlog 溢位清掉某 client 的回放時同樣要結算 hold，且 hold 釋放後佇列可出列。
#[test]
fn overflow_settles_backlogged_replay_hold() {
    let mut h = manual(&["c1", "c2"]);
    let (adm, _) = h.fg_begin(false);
    h.input("c1", b"x");
    h.seed_deferred("c2", b"y");
    h.fg_finish(adm);
    assert_eq!(h.replay_hold().unwrap().remaining, 2);
    // c2 的 "y" 回放在 backlog；c2 後續輸入排在其後直到溢位、整段清空（含 y）。
    let chunk = vec![b'z'; 8192];
    let mut sent = 0usize;
    while sent <= HUMAN_TX_BACKLOG_MAX_BYTES {
        h.input("c2", &chunk);
        sent += chunk.len();
    }
    assert!(h.warns().iter().any(|w| w.contains("human TX backlog") && w.contains("client_id=c2")));
    let fx = h.complete_human_tx(TxOutcome::Completed(1), None);
    assert!(human_txs(&fx).is_empty(), "c2 的 backlog 已清空：{:?}", human_txs(&fx).len());
    assert_eq!(h.replay_hold(), None, "hold 應釋放");
    assert!(!h.foreground_busy());
}

/// Medium（8fdf62f）：溢位只清該 client（含觸發的那一筆），其他 client 的 backlog 保留。
#[test]
fn backlog_overflow_clears_only_that_client() {
    let mut h = manual(&["c1", "c2"]);
    h.input("c1", b"a"); // c1 在途、不結算
    let (adm, _) = h.fg_begin(false);
    h.seed_deferred("c2", b"q");
    let _ = adm; // c2 的 q 以 owner 外 client 的 deferred 保留，稍後回放
    let chunk = vec![b'z'; 8192];
    let mut sent = 0usize;
    while sent <= HUMAN_TX_BACKLOG_MAX_BYTES {
        h.input("c1", &chunk);
        sent += chunk.len();
    }
    assert!(h.warns().iter().any(|w| w.contains("human TX backlog") && w.contains("client_id=c1")));
    let fx = h.complete_human_tx(TxOutcome::Completed(1), None);
    assert!(
        human_txs(&fx).iter().all(|(_, src, _)| src != "human:c1"),
        "c1 的 backlog 應整段清空：{} 筆",
        human_txs(&fx).len()
    );
    assert_eq!(h.deferred_len("c2"), 1, "其他 client 不受影響");
}

#[test]
fn ledger_deadline_rejects_settlement_after_two_seconds_despite_late_observer() {
    use std::time::{Duration, Instant};
    let completed = Instant::now();
    let empty = completed + Duration::from_secs(3);
    assert!(
        !ledger_empty_in_time(completed, empty),
        "觀察者晚於歸零才被排程時，仍須以最後完成事件的時間判定"
    );
    assert!(ledger_empty_in_time(
        completed,
        completed + Duration::from_secs(1)
    ));
}

fn ledger_empty_in_time(
    completed: std::time::Instant,
    empty: std::time::Instant,
) -> bool {
    empty <= completed + std::time::Duration::from_secs(2)
}

/// Medium（8fdf62f）：真 actor＋TxWriter 下，1000 個按鍵的 op 逐一結算、最後一個 `HumanTxCompleted` 後 2 s 內帳本歸 0
/// （`07-slice22-console.md:1644`）。
#[test]
fn human_tx_ledger_drains_after_1000_keys() {
    use std::time::{Duration, Instant};
    use sw_core::mailbox::{ControlEvent, DataEvent};
    let rig = ActorRig::new(SHELL_PROFILE).ready();
    rig.send_control(ControlEvent::ConsoleConnected {
        client_id: "c1".into(),
        client_lifetime: 1,
        label: "127.0.0.1:50000".into(),
        vtty: "127.0.0.1:50000".into(),
        kind: ConsoleTransportKind::TcpTelnet,
        close_gen: 0,
    });
    let _ = rig.get_state();
    rig.settle("開始人工 TX 前的基準");
    let base_completed = rig.actor_probe().human_tx_completed_handled();
    let target_settled = rig.tx_ledger_gauge().settled_total + 1001;
    for _ in 0..1000 {
        let epoch = rig.fence.with(|f| f.input_epoch);
        rig.data_sender()
            .send(DataEvent::ConsoleInputBytes {
                client_id: "c1".into(),
                client_lifetime: 1,
                input_epoch: epoch,
                bytes: b"k".to_vec(),
            })
            .unwrap();
    }
    // raw 行要完整分類後才寫回 WAL；先結束該行，再核對 1000 筆 TX 記錄（共 1001 筆 HumanTxCompleted）。
    let epoch = rig.fence.with(|f| f.input_epoch);
    rig.data_sender()
        .send(DataEvent::ConsoleInputBytes {
            client_id: "c1".into(),
            client_lifetime: 1,
            input_epoch: epoch,
            bytes: b"\r".to_vec(),
        })
        .unwrap();
    // 前段等待（T2）：注入延遲下 1001 筆按鍵逐筆寫出與回報要很久，安全網自最後一次完成進展起算 [`RIG_WAIT`]；
    // 按鍵數有上限（1001），不需要另設總上限。等到最後一筆 `HumanTxCompleted`（含送出 `Effect::SettleTx`）完成為止。
    let target_completed = base_completed + 1001;
    let mut completed = base_completed;
    let mut stall_deadline = Instant::now() + RIG_WAIT;
    loop {
        let now_completed = rig.actor_probe().human_tx_completed_handled();
        if now_completed >= target_completed {
            break;
        }
        if now_completed != completed {
            completed = now_completed;
            stall_deadline = Instant::now() + RIG_WAIT;
        }
        assert!(
            Instant::now() < stall_deadline,
            "1001 筆按鍵未全部完成結算（{RIG_WAIT:?} 內沒有進展，已完成 {}/{target_completed}）",
            now_completed.saturating_sub(base_completed)
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    // 尾端驗收門檻（`07-slice22-console.md:1644`）：以最後一筆 `HumanTxCompleted` 為起點，
    // 不可重設的 2 秒內 `live_ops` 必須歸 0（TxWriter 處理 settle 通道沒有注入延遲）。
    let completed_at = rig.actor_probe().human_tx_completed_at()
        .expect("最後一筆完成事件應有時間");
    let settle_deadline = completed_at + Duration::from_secs(2);
    loop {
        if rig.tx_ledger_gauge().live_ops == 0 {
            if let Some((settled, empty_at)) = rig.tx_ledger_last_empty_at() {
                if settled >= target_settled {
                    assert!(
                        ledger_empty_in_time(completed_at, empty_at),
                        "帳本在最後完成事件後超過 2 s 才歸零"
                    );
                    break;
                }
            }
        }
        assert!(
            Instant::now() < settle_deadline,
            "最後結算後 2 s 內 live_ops 應歸 0：{:?}",
            rig.tx_ledger_gauge().live_ops
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let written = rig
        .wal_tx_payloads()
        .iter()
        .filter(|p| p.as_slice() == b"k")
        .count();
    assert_eq!(written, 1000, "1000 個按鍵應全部寫入 WAL");
}

#[test]
fn i294_r13_human_completion_preflight_covers_later_backlog_job() {
    let mut h = manual_lease();
    h.set_auto_complete_human_tx(false);
    let first_effects = h.input("c1", b"in-flight");
    let (first_tag, first_permit, first_payload) = first_effects
        .iter()
        .find_map(|effect| match effect {
            Effect::HumanTx { tag, permit, payload } => {
                Some((tag.clone(), permit.clone(), payload.clone()))
            }
            _ => None,
        })
        .expect("第一筆 HumanTx 已進入 lane");

    h.invalidate(InvalidateReason::QuietRearm);
    let epoch = h.core.generations().input_epoch;
    let lifetime = h.lifetime("c1");
    {
        let lane = &mut h.core.human_console_mut().lane;
        let stale_seq = lane.next_seq();
        lane.push_backlog(BacklogItem {
            tag: HumanTxTag::new_for_test(
                stale_seq,
                "c1",
                lifetime,
                epoch.saturating_sub(1),
                TxClass::HumanRaw,
                5,
            ),
            payload: b"stale".to_vec(),
            kind: BacklogKind::Input,
        })
        .expect("第一個 backlog 項目已排入");
        let later_seq = lane.next_seq();
        lane.push_backlog(BacklogItem {
            tag: HumanTxTag::new_for_test(
                later_seq,
                "c1",
                lifetime,
                epoch,
                TxClass::HumanReplay,
                5,
            ),
            payload: b"later".to_vec(),
            kind: BacklogKind::Replay { hold: 1 },
        })
        .expect("後續可送出的 backlog 項目已排入");
    }

    let make_completion = || ControlEvent::HumanTxCompleted {
        tag: first_tag.clone(),
        report: TxReport {
            op_id: first_permit.op_id,
            epoch: first_permit.epoch,
            result: TxResult {
                outcome: TxOutcome::Completed(first_payload.len()),
                error: None,
            },
            wal: None,
            reject: None,
        },
    };
    let starts_before = h.rx.human_submit_start_count_for_test();
    assert_eq!(h.rx.human_in_flight_for_test(), 0, "transition 前不建立預判 guard");
    let effects = h.feed(make_completion());
    assert_eq!(
        human_txs(&effects),
        vec![(TxClass::HumanReplay, "human:c1".into(), b"later".to_vec())],
        "首項因 stale epoch 略過後，transition 仍會送出後續 replay job"
    );
    let effect_guard = h.rx.begin_human_tx_effect();
    assert_eq!(h.rx.human_in_flight_for_test(), 1, "只對實際輸出的 HumanTx 建 guard");
    assert_eq!(h.rx.human_submit_start_count_for_test(), starts_before);
    drop(effect_guard);
    assert_eq!(h.rx.human_in_flight_for_test(), 0);
    assert_eq!(h.rx.human_submit_start_count_for_test(), starts_before);
}

#[test]
fn i294_r13_handoff_replay_is_included_in_preflight() {
    let mut h = manual_lease();
    h.set_auto_complete_human_tx(false);
    let gate = h.reg.admission_gate();
    // CoreHarness 的 human lease 已在 gate 發布旗標；此測試只需建立可撤銷凍結，保留 raw ownership。
    gate.set_flag("COM0", AdmissionFlag::Lease, false);
    let token = match gate.freeze_if_idle("i294-r13-handoff-replay") {
        FreezeOutcome::Frozen { token, .. } => token,
        FreezeOutcome::Busy(busy) => panic!("測試 gate 應可凍結：{busy:?}"),
    };
    assert!(h.input("c1", b"echo HANDOFF\n").is_empty());
    assert!(gate.thaw(&token), "測試凍結已解除");

    assert_eq!(h.rx.human_in_flight_for_test(), 0);
    let effects = h.feed(ControlEvent::Tick);
    assert_eq!(
        human_txs(&effects),
        vec![(TxClass::HumanRaw, "human:c1".into(), b"echo HANDOFF\n".to_vec())],
        "解凍後處理 Tick 前，core 先重放 handoff queue 中的 console event"
    );
    let effect_guard = h.rx.begin_human_tx_effect();
    assert_eq!(h.rx.human_in_flight_for_test(), 1);
    assert_eq!(h.rx.human_submit_start_count_for_test(), 0);
    drop(effect_guard);
    assert_eq!(h.rx.human_in_flight_for_test(), 0);
    assert_eq!(h.rx.human_submit_start_count_for_test(), 0);
}

#[test]
fn i294_r13_overprediction_without_effect_drops_guard_and_history() {
    let mut h = manual_lease();
    h.set_auto_complete_human_tx(false);
    let first_effects = h.input("c1", b"in-flight");
    let (first_tag, first_permit, first_payload) = first_effects
        .iter()
        .find_map(|effect| match effect {
            Effect::HumanTx { tag, permit, payload } => {
                Some((tag.clone(), permit.clone(), payload.clone()))
            }
            _ => None,
        })
        .expect("第一筆 HumanTx 已進入 lane");
    h.invalidate(InvalidateReason::QuietRearm);
    let lifetime = h.lifetime("c1");
    let epoch = h.core.generations().input_epoch;
    let seq = h.core.human_console_mut().lane.next_seq();
    h.core
        .human_console_mut()
        .lane
        .push_backlog(BacklogItem {
            tag: HumanTxTag::new_for_test(
                seq,
                "c1",
                lifetime,
                epoch.saturating_sub(1),
                TxClass::HumanRaw,
                5,
            ),
            payload: b"stale".to_vec(),
            kind: BacklogKind::Input,
        })
        .expect("stale backlog 項目已排入");
    let make_completion = || ControlEvent::HumanTxCompleted {
        tag: first_tag.clone(),
        report: TxReport {
            op_id: first_permit.op_id,
            epoch: first_permit.epoch,
            result: TxResult {
                outcome: TxOutcome::Completed(first_payload.len()),
                error: None,
            },
            wal: None,
            reject: None,
        },
    };
    let starts_before = h.rx.human_submit_start_count_for_test();
    assert_eq!(h.rx.human_in_flight_for_test(), 0);
    let effects = h.feed(make_completion());
    assert!(human_txs(&effects).is_empty(), "唯一 backlog 項目因 stale epoch 被略過");
    assert_eq!(h.rx.human_in_flight_for_test(), 0);
    assert_eq!(h.rx.human_submit_start_count_for_test(), starts_before);
}

#[test]
fn i294_r13_pre_event_guard_does_not_record_submit_without_human_tx() {
    let mut h = manual_lease();
    let starts_before = h.rx.human_submit_start_count_for_test();
    let effects = h.feed(ControlEvent::Tick);
    assert!(human_txs(&effects).is_empty());
    assert_eq!(h.rx.human_in_flight_for_test(), 0);
    assert_eq!(
        h.rx.human_submit_start_count_for_test(),
        starts_before,
        "沒有實際 HumanTx effect 的 transition 不碰 submit 訊號"
    );
}

#[test]
fn i294_r13_pre_event_guard_cleans_up_on_panic_refusal_and_cancel() {
    use std::panic::{catch_unwind, AssertUnwindSafe};

    let h = manual_lease();
    let panic_guard = h.rx.begin_human_tx_effect();
    let panic_result = catch_unwind(AssertUnwindSafe(|| {
        let _guard = panic_guard;
        panic!("inject actor panic while transition guard is held");
    }));
    assert!(panic_result.is_err());
    assert_eq!(h.rx.human_in_flight_for_test(), 0, "panic 展開時 guard 由 RAII 清理");

    let refused_guard = h.rx.begin_human_tx_effect();
    drop(refused_guard);
    assert_eq!(h.rx.human_in_flight_for_test(), 0, "writer 拒絕後 drop 清理 guard");
    assert_eq!(h.rx.human_submit_start_count_for_test(), 0, "拒絕 enqueue 不記 submit 起點");

    let cancelled_guard = h.rx.begin_human_tx_effect();
    drop(cancelled_guard);
    assert_eq!(h.rx.human_in_flight_for_test(), 0, "pump 取消後 drop 清理 guard");
    assert_eq!(h.rx.human_submit_start_count_for_test(), 0, "取消且未 enqueue 不記 submit 起點");
}
