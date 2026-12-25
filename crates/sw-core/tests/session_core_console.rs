//! P6 Task 6：SessionCore 的 console 事件、前景 admission／suspend 與 BC-02 失效（07 Task 6 Step 1）。
//!
//! 06 `CoreHarness`＋FakeClock；預設 `set_auto_complete_human_tx(true)`；每個「拒絕／丟棄」列另斷言
//! `h.tx_effect_count()` 不變。
#![cfg(feature = "test-fakes")]
mod support;

use support::*;
use sw_core::arbiter::SubmitOrigin;
use sw_core::deferred::InvalidateReason;
use sw_core::drain::StopKind;
use sw_core::human_console::out_ring::OutItem;
use sw_core::human_console::ConsoleTransportKind;
use sw_core::mailbox::{ControlEvent, DataEvent};
use sw_core::op_runner::{OpOutcome, OpSpec};
use sw_core::session_core::*;
use sw_core::tx_writer::TxClass;
use sw_pal::traits::TxOutcome;
use sw_proto::pydict;
use sw_proto::pyjson::PyValue;

fn human_txs(effects: &[Effect]) -> Vec<(TxClass, String, Vec<u8>)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::HumanTx {
                permit, payload, ..
            } => Some((permit.class, permit.source.clone(), payload.clone())),
            _ => None,
        })
        .collect()
}

fn start_ops(effects: &[Effect]) -> Vec<&OpSpec> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::StartOp { spec, .. } => Some(spec),
            _ => None,
        })
        .collect()
}

fn ready_with_tcp(cids: &[&str]) -> CoreHarness {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    for cid in cids {
        h.connect_stream_console(cid, ConsoleTransportKind::TcpTelnet);
    }
    h
}

fn owner(h: &CoreHarness) -> Option<String> {
    h.core.human_console().ownership.interactive_owner.clone()
}

fn close_mirror_publicly(h: &mut CoreHarness, client_id: &str) {
    let lease = h.core.active_lease().expect("TCP raw owner mirror lease");
    assert_eq!(lease.owner, format!("human:{client_id}"));
    let interactive_id = lease.interactive_id.clone();
    let response = h
        .rpc(SessionRequest::InteractiveClose {
            interactive_id,
        })
        .expect("interactive-close RPC");
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    assert!(h.core.human_console().consoles.contains_key(client_id), "close lease 保留 console");
}

#[test]
fn raw_input_becomes_human_tx() {
    let mut h = ready_with_tcp(&["c1"]);
    let fx = h.input("c1", b"\x1b[A");
    let txs: Vec<_> = fx
        .iter()
        .filter_map(|e| match e {
            Effect::HumanTx {
                permit, payload, ..
            } => Some((permit.clone(), payload.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(txs.len(), 1);
    let (permit, payload) = &txs[0];
    assert_eq!(permit.class, TxClass::HumanRaw);
    assert_eq!(permit.source, "human:c1");
    assert_eq!(permit.cmd_id, None);
    assert!(permit.log);
    assert_eq!(permit.input_epoch, Some(h.core.generations().input_epoch));
    assert_eq!(permit.owner_gen, h.fence.with(|f| f.owner_gen));
    assert_eq!(permit.replay_hold, None);
    assert_eq!(payload, b"\x1b[A");
}

#[test]
fn issue312_stale_actor_rx_does_not_rewind_reader_prompt_for_raw_or_line_input() {
    const PASSWORD_PROFILE: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    password_regex: 'Password:'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: t, act_no: 1, alias: t+1, device_by_id: /s/by-id/usb-A}\n";

    let mut raw = CoreHarness::new(PASSWORD_PROFILE);
    raw.to_ready();
    raw.connect_stream_console("raw", ConsoleTransportKind::TcpTelnet);
    raw.rx.observe_password_prompt_bytes(b"stale input\r\n");
    raw.rx.observe_password_prompt_bytes(b"Password: ");
    let raw_prompt = raw.rx.password_prompt_snapshot();
    assert!(raw_prompt.0, "reader 已辨識的 prompt 應保持 active");
    let raw_epoch = raw.epoch();
    raw.data(DataEvent::UartRxChunk {
        epoch: raw_epoch,
        rx_seq: 1,
        received_at: 0,
        wal_seq: 1,
        bytes: b"stale input\r\n".to_vec(),
    });
    assert_eq!(
        raw.rx.password_prompt_snapshot(),
        raw_prompt,
        "actor 處理舊 RX event 不得重放或回退 reader prompt generation"
    );
    let raw_effects = raw.input("raw", b"part");
    assert!(human_txs(&raw_effects).iter().any(|(class, source, payload)| {
        *class == TxClass::HumanRaw && source == "human:raw" && payload == b"part"
    }));

    let mut line = CoreHarness::new(PASSWORD_PROFILE);
    line.to_ready();
    line.connect_stream_console("owner", ConsoleTransportKind::TcpTelnet);
    line.connect_stream_console("line", ConsoleTransportKind::TcpTelnet);
    close_mirror_publicly(&mut line, "owner");
    line.rx.observe_password_prompt_bytes(b"stale input\r\n");
    line.rx.observe_password_prompt_bytes(b"Password: ");
    let line_prompt = line.rx.password_prompt_snapshot();
    assert!(line_prompt.0, "reader 已辨識的 line prompt 應保持 active");
    let line_epoch = line.epoch();
    line.data(DataEvent::UartRxChunk {
        epoch: line_epoch,
        rx_seq: 1,
        received_at: 0,
        wal_seq: 1,
        bytes: b"stale input\r\n".to_vec(),
    });
    assert_eq!(
        line.rx.password_prompt_snapshot(),
        line_prompt,
        "actor 處理舊 RX event 不得重放或回退 reader prompt generation"
    );
    let line_effects = line.input("line", b"part\r");
    assert!(start_ops(&line_effects).iter().any(|spec| matches!(spec, OpSpec::Command(command)
        if command.req.source == "human:line" && command.req.command == "part")));
}

#[test]
fn stale_epoch_input_dropped_and_diagnosed() {
    let mut h = ready_with_tcp(&["c1"]);
    let life = h.lifetime("c1");
    let old = h.core.generations().input_epoch;
    h.invalidate(InvalidateReason::QuietRearm);
    let before = h.tx_effect_count();
    let warns_before = h.warns().len();
    for _ in 0..2 {
        let fx = h.input_with("c1", life, old, b"x");
        assert!(human_txs(&fx).is_empty());
        assert!(!fx.iter().any(|e| matches!(e, Effect::ConsoleOut { .. })));
    }
    let new_warns: Vec<String> = h.warns()[warns_before..].to_vec();
    assert_eq!(new_warns.len(), 1, "D-19 限速：{new_warns:?}");
    assert!(new_warns[0].contains("client_id=c1") && new_warns[0].contains("reason=stale_epoch"));
    assert_eq!(h.tx_effect_count(), before);
}

#[test]
fn unknown_or_old_lifetime_dropped() {
    let mut h = ready_with_tcp(&["c1"]);
    let life = h.lifetime("c1");
    let epoch = h.core.generations().input_epoch;
    let before = h.tx_effect_count();
    let fx = h.input_with("ghost", 1, epoch, b"x");
    assert!(human_txs(&fx).is_empty());
    let fx = h.input_with("c1", life + 1000, epoch, b"x");
    assert!(human_txs(&fx).is_empty());
    assert!(h
        .warns()
        .iter()
        .any(|w| w.contains("client_id=ghost") && w.contains("reason=unknown_client")));
    assert!(h
        .warns()
        .iter()
        .any(|w| w.contains("client_id=c1") && w.contains("reason=unknown_client")));
    assert_eq!(h.tx_effect_count(), before);
}

#[test]
fn line_input_echo_then_submit_order() {
    let mut h = ready_with_tcp(&["c1", "c2"]);
    close_mirror_publicly(&mut h, "c1");
    let fx = h.input("c2", b"ls\r");
    let echo = fx
        .iter()
        .position(|e| {
            matches!(e, Effect::ConsoleOut { client_id, item: OutItem::Display { bytes, iac_escaped: false } }
                if client_id == "c2" && bytes == b"ls\r")
        })
        .expect("先回顯");
    let start = fx
        .iter()
        .position(|e| {
            matches!(
                e,
                Effect::StartOp {
                    spec: OpSpec::Command(_),
                    ..
                }
            )
        })
        .expect("後提交並出列");
    assert!(echo < start);
    let Some(OpSpec::Command(q)) = start_ops(&fx).into_iter().next() else {
        unreachable!()
    };
    assert_eq!(q.req.command, "ls");
    assert_eq!(q.req.source, "human:c2");
    assert_eq!(
        q.req.origin,
        SubmitOrigin::HumanConsole {
            client_id: "c2".into()
        }
    );
    assert_eq!(q.req.mode, "line");
    assert_eq!(q.req.timeout_s, 30.0);
    assert_eq!(q.req.priority, 100);
    assert_eq!(q.req.expected_duration_s, None);
    assert_eq!(q.req.completion_regex, None);
}

#[test]
fn issue311_line_console_folds_lfcr_within_chunk_and_keeps_split_chunk_behavior() {
    let mut same_chunk = ready_with_tcp(&["owner", "line"]);
    same_chunk.input("line", b"x\n\r");
    let same_chunk_rows = same_chunk
        .reg
        .records_for_test()
        .into_iter()
        .filter(|row| row.get("source").and_then(PyValue::as_str) == Some("human:line"))
        .collect::<Vec<_>>();
    assert_eq!(same_chunk_rows.len(), 1, "同一輸入 chunk 的 LFCR 只提交一行");
    assert_eq!(same_chunk_rows[0]["command"], PyValue::from("x"));

    let mut crlf = ready_with_tcp(&["owner", "line"]);
    crlf.input("line", b"z\r\n");
    let crlf_rows = crlf
        .reg
        .records_for_test()
        .into_iter()
        .filter(|row| row.get("source").and_then(PyValue::as_str) == Some("human:line"))
        .collect::<Vec<_>>();
    assert_eq!(crlf_rows.len(), 1, "同一輸入 chunk 的 CRLF 維持單一行尾");
    assert_eq!(crlf_rows[0]["command"], PyValue::from("z"));

    let mut split_chunks = ready_with_tcp(&["owner", "line"]);
    split_chunks.input("line", b"y\n");
    split_chunks.input("line", b"\r");
    let split_chunk_rows = split_chunks
        .reg
        .records_for_test()
        .into_iter()
        .filter(|row| row.get("source").and_then(PyValue::as_str) == Some("human:line"))
        .collect::<Vec<_>>();
    assert_eq!(split_chunk_rows.len(), 2, "分屬兩個輸入 chunk 的行尾維持既有行為");
    assert_eq!(split_chunk_rows[0]["command"], PyValue::from("y"));
    assert_eq!(split_chunk_rows[1]["command"], PyValue::from(""));
}

#[test]
fn line_rejected_logs_warning_zero_tx() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(None);
    h.connect_stream_console("c1", ConsoleTransportKind::TcpTelnet);
    h.connect_stream_console("c2", ConsoleTransportKind::TcpTelnet);
    let before = h.tx_effect_count();
    let fx = h.input("c2", b"ls\r");
    assert!(start_ops(&fx).is_empty());
    assert!(h
        .warns()
        .iter()
        .any(|w| w.contains("client_id=c2") && w.contains("error_code=SESSION_NOT_READY")));
    assert_eq!(h.tx_effect_count(), before);
}

#[test]
fn agent_command_suspends_and_resume_replays() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    h.attach_pty_console("c1", true);
    assert_eq!(owner(&h).as_deref(), Some("human:c1"));
    let (adm, fx) = h.fg_begin(true);
    assert!(adm.suspended_human);
    assert!(human_txs(&fx).is_empty());
    let fx = h.input("c1", b"x");
    assert!(human_txs(&fx).is_empty(), "fg 期間無 HumanRaw");
    let fx = h.fg_finish(adm);
    assert_eq!(
        human_txs(&fx),
        vec![(TxClass::HumanReplay, "human:c1".to_string(), b"x".to_vec())]
    );
    let permit = h.last_human_permit().expect("回放 permit");
    assert_eq!(permit.input_epoch, Some(h.core.generations().input_epoch));
    let hold = permit.replay_hold.expect("D-22 hold");
    assert_eq!(h.fence_replay_auth(), Some(hold));
    assert_eq!(owner(&h).as_deref(), Some("human:c1"));
    assert!(h.foreground_busy(), "回放結算前前景忙（D-22(2)）");
    h.complete_human_tx(TxOutcome::Completed(1), None);
    assert!(!h.foreground_busy());
    assert_eq!(h.fence_replay_auth(), None);
    assert_eq!(h.replay_hold(), None);
}

#[test]
fn gate_closed_input_replayed_on_finish() {
    let mut h = ready_with_tcp(&["c1"]);
    let (adm, _) = h.fg_begin(false);
    assert!(!adm.suspended_human);
    let fx = h.input("c1", b"y");
    assert!(human_txs(&fx).is_empty());
    assert_eq!(h.deferred_len("c1"), 1);
    let fx = h.fg_finish(adm);
    assert_eq!(
        human_txs(&fx),
        vec![(TxClass::HumanReplay, "human:c1".to_string(), b"y".to_vec())]
    );
}

#[test]
fn admission_toggle_does_not_bump_owner_gen() {
    let mut h = ready_with_tcp(&["c1"]);
    let g = h.core.generations().owner_gen;
    let (adm, _) = h.fg_begin(false);
    h.input("c1", b"y");
    let fx = h.fg_finish(adm);
    assert_eq!(
        h.core.generations().owner_gen,
        g,
        "D-02：admission 切換不遞增 owner_gen"
    );
    assert_eq!(h.fence.with(|f| f.owner_gen), g);
    assert_eq!(human_txs(&fx).len(), 1);
    assert!(
        !h.warns().iter().any(|w| w.contains("human TX")),
        "回放未被 OwnerMismatch 擋下"
    );
    assert_eq!(h.deferred_len("c1"), 0);
}

#[test]
fn banner_invalidates_deferred_and_bumps_epoch() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    let e0 = h.core.generations().input_epoch;
    let (adm, _) = h.fg_begin(true);
    h.input("c1", b"Z");
    h.invalidate(InvalidateReason::BootBanner);
    let fx = h.fg_finish(adm);
    assert!(human_txs(&fx).is_empty());
    assert_eq!(h.core.generations().input_epoch, e0 + 1);
    assert_eq!(h.fence.with(|f| f.input_epoch), e0 + 1);
    assert_eq!(h.input_epoch_pub(), e0 + 1);
    assert!(h.warns().iter().any(|w| w.contains("reason=boot_banner")));
}

#[test]
fn drain_phase1_resets_console_state_keeps_consoles() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    let (_adm, _) = h.fg_begin(true);
    h.input("c1", b"q");
    let e0 = h.core.generations().input_epoch;
    h.begin_stop(StopKind::Recover);
    let hc = h.core.human_console();
    assert!(hc.consoles.contains_key("c1"), "consoles 保留");
    assert_eq!(
        hc.ownership,
        sw_core::human_console::ownership::OwnershipState::default()
    );
    assert_eq!(h.deferred_len("c1"), 0);
    assert_eq!(h.core.generations().input_epoch, e0 + 1);
    assert_eq!(h.core.retained_human_owner(), Some("human:c1"));
}

/// issue 329（BC-39 L1）：外部沒人開著（已過 attach grace、RPC 快照看不到 holder）的 PTY console 在 Release 照舊關閉。
/// 有人開著的保留情境見 `i329_release_keeps_pty.rs`。
fn make_unheld_past_grace(h: &mut CoreHarness) {
    h.advance(std::time::Duration::from_secs(3));
    let now = sw_pal::traits::Clock::mono_ns(&*h.clock);
    h.feed(ControlEvent::ConsoleScan {
        scan: sw_core::human_console::ConsoleScanSnapshot {
            held: Some(Default::default()),
            taken_at: now,
        },
        source: sw_core::human_console::ScanSource::Rpc,
    });
}

#[test]
fn release_phase1_closes_all_consoles() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", false);
    make_unheld_past_grace(&mut h);
    assert!(h.core.human_console().consoles.contains_key("c1"));
    let (rx, fx) = h.rpc_deferred(SessionRequest::Release {
        source: "agent".into(),
        reason: PyValue::Null,
    });
    assert_eq!(
        fx.iter()
            .filter(|e| matches!(e, Effect::ConsoleCloseAll))
            .count(),
        1
    );
    assert!(h.core.human_console().consoles.is_empty());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    let resp = rx.try_recv().unwrap().unwrap();
    assert_eq!(resp["closed_consoles"], PyValue::from(1));
}

#[test]
fn input_without_active_epoch_dropped_sc31() {
    let mut h = ready_with_tcp(&["c1"]);
    h.begin_stop(StopKind::Recover);
    assert_eq!(h.fence.with(|f| f.active_epoch), None);
    let before = h.tx_effect_count();
    let fx = h.input("c1", b"R");
    assert!(human_txs(&fx).is_empty());
    assert_eq!(h.deferred_len("c1"), 0);
    assert!(h
        .warns()
        .iter()
        .any(|w| w.contains("client_id=c1") && w.contains("reason=no_active_epoch")));
    assert_eq!(h.tx_effect_count(), before);
}

#[test]
fn owner_change_updates_fence_before_tx() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let g = h.fence.with(|f| f.owner_gen);
    h.connect_stream_console("c1", ConsoleTransportKind::TcpTelnet); // owner None→human:c1
    let fx = h.input("c1", b"a");
    let permit = fx
        .iter()
        .find_map(|e| match e {
            Effect::HumanTx { permit, .. } => Some(permit.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(permit.owner_gen, g + 1);
    assert_eq!(h.fence.with(|f| f.owner_gen), g + 1);
}

#[test]
fn second_console_while_lease_gets_interactive_busy() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    h.connect_stream_console("c2", ConsoleTransportKind::TcpTelnet);
    let before = h.tx_effect_count();
    let fx = h.input("c2", b"ls\r");
    assert!(start_ops(&fx).is_empty());
    let row = h.last_human_command().expect("console 行已進 registry");
    assert_eq!(row["error_code"], PyValue::from("SESSION_INTERACTIVE_BUSY"));
    assert_eq!(h.tx_effect_count(), before);
}

#[test]
fn flash_drops_input_diagnosed() {
    let mut h = ready_with_tcp(&["c1"]);
    let (_adm, _) = h.fg_begin(false);
    h.input("c1", b"a");
    assert_eq!(h.deferred_len("c1"), 1);
    h.core.human_console_mut().ownership.flash_mode = true;
    let before = h.tx_effect_count();
    let fx = h.input("c1", b"b");
    assert!(human_txs(&fx).is_empty());
    assert!(h
        .warns()
        .iter()
        .any(|w| w.contains("client_id=c1") && w.contains("reason=flash")));
    assert_eq!(h.deferred_len("c1"), 1, "flash 輸入不進 deferred");
    h.invalidate(InvalidateReason::Flash);
    assert_eq!(h.deferred_len("c1"), 0);
    assert_eq!(h.tx_effect_count(), before);
}

#[test]
fn self_test_probe_suspends_human_without_admission() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    let (_rx, fx) = h.rpc_deferred(SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    });
    let grant = fx
        .iter()
        .find_map(|e| match e {
            Effect::StartOp {
                grant,
                spec: OpSpec::SelfTestProbe { .. },
            } => Some(grant.clone()),
            _ => None,
        })
        .expect("StartOp(SelfTestProbe)");
    let fx = h.input("c1", b"k");
    assert!(human_txs(&fx).is_empty(), "probe 期間無 HumanRaw");
    assert!(
        !h.fence.with(|f| f.human_admission_blocked),
        "self-test 只 suspend、不動 admission"
    );
    let epoch = h.epoch();
    let fx = h.feed(ControlEvent::OpFinished {
        op_id: grant.op_id,
        epoch,
        outcome: self_test_ok(),
        after_rx_seq: None,
    });
    assert_eq!(
        human_txs(&fx),
        vec![(TxClass::HumanReplay, "human:c1".to_string(), b"k".to_vec())]
    );
    let order = h.tx_order();
    let probe = order
        .iter()
        .position(|(c, _)| *c == TxClass::SelfTestProbe)
        .expect("probe");
    let replay = order
        .iter()
        .position(|(c, _)| *c == TxClass::HumanReplay)
        .expect("replay");
    assert!(probe < replay, "回放位於 SelfTestProbe 之後");
}

#[test]
fn last_line_before_disconnect_is_submitted() {
    let mut h = ready_with_tcp(&["c1", "c2"]);
    close_mirror_publicly(&mut h, "c1");
    h.input("c2", b"reboot\r");
    h.disconnect("c2");
    let row = h.last_human_command().expect("reboot 已提交");
    assert_eq!(row["command"], PyValue::from("reboot"));
    assert_eq!(row["source"], PyValue::from("human:c2"));
}

#[test]
fn queued_command_waits_for_replay_settle() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    h.attach_pty_console("c1", true);
    let a = h.start_foreground_command("echo a");
    h.input("c1", b"x");
    let b = h
        .rpc(SessionRequest::Submit(agent_submit("echo b")))
        .unwrap()["cmd_id"]
        .as_str()
        .unwrap()
        .to_string();
    let epoch = h.epoch();
    let fx = h.feed(ControlEvent::OpFinished {
        op_id: a.op_id,
        epoch,
        outcome: OpOutcome::CommandResult(pydict! { "ok" => true, "stdout" => "a" }),
        after_rx_seq: None,
    });
    assert_eq!(
        human_txs(&fx),
        vec![(TxClass::HumanReplay, "human:c1".to_string(), b"x".to_vec())]
    );
    assert!(start_ops(&fx).is_empty(), "回放結算前 B 不出列");
    assert_eq!(h.reg.get(&b).unwrap()["status"], PyValue::from("accepted"));
    assert!(h.foreground_busy());
    let fx = h.complete_human_tx(TxOutcome::Completed(1), None);
    assert_eq!(start_ops(&fx).len(), 1, "結算後 B 才出列");
    match start_ops(&fx)[0] {
        OpSpec::Command(q) => assert_eq!(q.cmd_id, b, "出列的是 B"),
        _ => panic!("應為 OpSpec::Command"),
    }
    assert_eq!(
        h.tx_order(),
        vec![
            (TxClass::Command, b"echo a\n".to_vec()),
            (TxClass::HumanReplay, b"x".to_vec()),
            (TxClass::Command, b"echo b\n".to_vec()),
        ]
    );
}

/// 編排者更正（2026-11-08，rulings s2「OD-82 的前提不成立」；DF-28 作廢）：D-22 回放保留期間的 `file.push`／`file.pull`
/// 與 Python 一致——`session_manager.py` 的 `_finish_foreground_operation` 在鎖外寫回放、寫完才清前景 token，期間
/// `file_push`／`file_pull` 經 `_begin_foreground_operation_locked`（`foreground_busy or _foreground_operation is not None`）
/// 立即回 `SESSION_BUSY`＋selector；不排隊（07 D-22(2)、09 EVT-D-F6）。回放照常寫出、結算後也不補執行傳檔。
#[test]
fn file_transfer_busy_during_replay_hold_not_queued() {
    use support::file_transfer_session::{pull_req, push_req};

    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.set_auto_complete_human_tx(false);
    h.attach_pty_console("c1", true);
    let a = h.start_foreground_command("echo a");
    h.input("c1", b"x");
    let epoch = h.epoch();
    let fx = h.feed(ControlEvent::OpFinished {
        op_id: a.op_id,
        epoch,
        outcome: OpOutcome::CommandResult(pydict! { "ok" => true, "stdout" => "a" }),
        after_rx_seq: None,
    });
    assert_eq!(
        human_txs(&fx),
        vec![(TxClass::HumanReplay, "human:c1".to_string(), b"x".to_vec())]
    );
    let hold = h
        .last_human_permit()
        .unwrap()
        .replay_hold
        .expect("回放帶 replay_hold");
    assert_eq!(h.fence_replay_auth(), Some(hold));
    assert!(h.foreground_busy(), "回放未結算：前景仍忙");
    let file_ops = |effects: &[Effect]| {
        effects
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    Effect::StartOp {
                        spec: OpSpec::FileTransfer(_),
                        ..
                    }
                )
            })
            .count()
    };
    for req in [push_req("/l", "/r"), pull_req("/r", None)] {
        let kind = req.kind;
        let before = h.tx_effect_count();
        let (r, fx) = h.rpc_full(SessionRequest::FileTransfer(req));
        assert_eq!(
            h.wire(&r.unwrap()),
            r#"{"ok":false,"error_code":"SESSION_BUSY","selector":"COM0"}"#,
            "{kind:?}：回放保留期間立即回 SESSION_BUSY"
        );
        assert!(start_ops(&fx).is_empty(), "{kind:?}：傳檔未啟動");
        assert_eq!(h.tx_effect_count(), before, "{kind:?}：零 TX");
        let still = h.replay_hold().expect("拒絕不動回放保留");
        assert!(!still.revoked, "{kind:?}：回放未被撤銷");
        assert_eq!(h.fence_replay_auth(), Some(hold));
    }
    let fx = h.complete_human_tx(TxOutcome::Completed(1), None);
    assert_eq!(file_ops(&fx), 0, "回放結算後不補執行傳檔");
    assert!(start_ops(&fx).is_empty());
    assert_eq!(h.replay_hold(), None);
    assert!(!h.foreground_busy());
    let fx = h.advance_s(5.0);
    assert_eq!(file_ops(&fx), 0, "之後也不延後執行");
    assert_eq!(
        h.effect_kinds().iter().filter(|k| **k == "StartOp").count(),
        1,
        "整段只有命令 A 的 StartOp"
    );
    assert_eq!(
        h.tx_order(),
        vec![
            (TxClass::Command, b"echo a\n".to_vec()),
            (TxClass::HumanReplay, b"x".to_vec())
        ],
        "UART 上只有命令與回放"
    );
}

#[test]
fn foreground_busy_tracks_foreground_without_hold() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    assert!(!h.foreground_busy());
    let a = h.start_foreground_command("echo a");
    assert!(h.foreground_busy());
    let epoch = h.epoch();
    h.feed(ControlEvent::OpFinished {
        op_id: a.op_id,
        epoch,
        outcome: OpOutcome::CommandResult(pydict! { "ok" => true, "stdout" => "a" }),
        after_rx_seq: None,
    });
    assert!(!h.foreground_busy());
}

#[test]
fn console_disconnect_drops_owner_and_deferred() {
    let mut h = ready_with_tcp(&["c1"]);
    let (_adm, _) = h.fg_begin(false);
    h.input("c1", b"z");
    assert_eq!(h.deferred_len("c1"), 1);
    h.disconnect("c1");
    assert!(!h.core.human_console().consoles.contains_key("c1"));
    assert_eq!(h.deferred_len("c1"), 0);
    assert_eq!(owner(&h), None);
}

#[test]
fn reboot_command_invalidates_before_send() {
    // 增補 #13：`bridge.invalidate_deferred("reboot")` 在送出 reboot 之前（session_manager.py `_execute_command_inner`）。
    let mut h = ready_with_tcp(&["c1"]);
    let e0 = h.core.generations().input_epoch;
    let started = h.start_foreground_command("reboot");
    let _ = started;
    assert_eq!(
        h.core.generations().input_epoch,
        e0 + 1,
        "StartOp(reboot) 時 input_epoch 已遞增"
    );
    assert_eq!(h.fence.with(|f| f.input_epoch), e0 + 1);
    let life = h.lifetime("c1");
    let fx = h.input_with("c1", life, e0, b"k");
    assert!(human_txs(&fx).is_empty(), "reboot 前擷取的輸入一律 stale");
}

// ---------------------------------------------------------------------------
// p6-cloud 審查回歸（ac46a0e..1f1fa67）
// ---------------------------------------------------------------------------

/// High（1f1fa67）：reboot 送出後 arm quiet 時再失效一次（Python `arm_boot_quiet` → `invalidate_deferred("boot_quiet")`）。
#[test]
fn reboot_tx_settled_invalidates_again_on_quiet_arm() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    let e0 = h.core.generations().input_epoch;
    let started = h.start_foreground_command("reboot");
    assert_eq!(h.core.generations().input_epoch, e0 + 1);
    h.input("c1", b"k"); // agent 命令 suspend 中 → deferred（epoch e0+1）
    assert_eq!(h.deferred_len("c1"), 1);
    let epoch = h.epoch();
    h.feed(ControlEvent::UartTxCompleted {
        epoch,
        op_id: started.op_id,
        confirmed_bytes: 7,
        unknown: false,
    });
    assert_eq!(
        h.core.generations().input_epoch,
        e0 + 2,
        "arm quiet 為第二個失效點"
    );
    assert_eq!(h.fence.with(|f| f.input_epoch), e0 + 2);
    assert_eq!(h.deferred_len("c1"), 0, "reboot 在途期間的按鍵被清掉");
    let fx = h.feed(ControlEvent::OpFinished {
        op_id: started.op_id,
        epoch,
        outcome: OpOutcome::RebootExpected,
        after_rx_seq: None,
    });
    assert!(
        human_txs(&fx).iter().all(|(_, _, p)| p != b"k"),
        "resume 不得回放 k：{:?}",
        human_txs(&fx)
    );
}

/// 對照：reboot TX 完全未送出（confirmed 0、非 unknown）時不 arm、不做第二次失效。
#[test]
fn reboot_tx_not_submitted_no_second_invalidation() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    let e0 = h.core.generations().input_epoch;
    let started = h.start_foreground_command("reboot");
    h.input("c1", b"k");
    let epoch = h.epoch();
    h.feed(ControlEvent::UartTxCompleted {
        epoch,
        op_id: started.op_id,
        confirmed_bytes: 0,
        unknown: false,
    });
    assert_eq!(h.core.generations().input_epoch, e0 + 1);
    assert_eq!(h.deferred_len("c1"), 1);
    assert!(!h.fence.with(|f| f.quiet_active));
}

/// Medium（2f4f76a）：interactive 模式先關 admission 再開 lease（Python `_begin_foreground_operation_locked`
/// 先於 `_open_interactive_locked`）；第二個 console 的 interactive 命令只把自己記為 pending owner。
#[test]
fn interactive_line_command_does_not_steal_raw_owner() {
    let mut h = ready_with_tcp(&["c1", "c2"]);
    assert_eq!(owner(&h).as_deref(), Some("human:c1"));
    let fx = h.input("c2", b"vi\r");
    assert_eq!(start_ops(&fx).len(), 1, "interactive 命令出列");
    assert_eq!(owner(&h).as_deref(), Some("human:c1"), "raw owner 仍是 c1");
    assert_eq!(
        h.core.human_console().ownership.pending_owner.as_deref(),
        Some("human:c2")
    );
    // c1 的按鍵仍以 raw 路徑處理（admission 關 → defer），不會走 line editor 成為命令。
    let before = h.reg.records_for_test().len();
    h.input("c1", b"ls\r");
    assert_eq!(
        h.reg.records_for_test().len(),
        before,
        "c1 的輸入不得被當成命令送出"
    );
}

/// Medium（2f4f76a）：空命令的 interactive 也要成對 begin／finish（admission 恢復開放）。
#[test]
fn empty_interactive_command_reopens_admission() {
    let mut h = ready_with_tcp(&["c1"]);
    let (resp, _fx) = h.rpc_full(SessionRequest::Submit({
        let mut r = agent_submit("");
        r.mode = "interactive".into();
        r
    }));
    assert_eq!(resp.unwrap().get("ok"), Some(&PyValue::Bool(true)));
    assert!(
        !h.fence.with(|f| f.human_admission_blocked),
        "admission 應恢復開放"
    );
    assert!(!h.core.human_console().ownership.admission_blocked);
}

/// Low（2f4f76a）：drain Phase 1 時在途的 human TX，若 report 仍屬現行 conn_epoch，晚到的結算照樣送 SettleTx（D-15(6)）。
#[test]
fn phase1_in_flight_human_tx_still_settles_ledger() {
    let mut h = ready_with_tcp(&["c1"]);
    h.set_auto_complete_human_tx(false);
    h.input("c1", b"a");
    let permit = h.last_human_permit().unwrap();
    h.begin_stop(StopKind::IoError);
    assert_eq!(h.epoch(), permit.epoch, "Phase 1 期間 conn_epoch 仍為舊值");
    let fx = h.complete_human_tx(TxOutcome::Completed(1), None);
    assert!(
        fx.iter()
            .any(|e| matches!(e, Effect::SettleTx { op_id, .. } if *op_id == permit.op_id)),
        "晚到結算仍須結算帳本"
    );
    assert!(human_txs(&fx).is_empty(), "不得因此送出新的 human TX");
}

// ---------------------------------------------------------------------------
// p6-cloud 審查回歸（1f1fa67..4f710c3）：core reap（Python `reap_stale_consoles`，#76）
// ---------------------------------------------------------------------------

fn vtty_of(d: &sw_proto::pyjson::PyDict) -> String {
    d.get("vtty").and_then(PyValue::as_str).unwrap().to_string()
}

fn closes(fx: &[Effect]) -> Vec<String> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::ConsoleClose { client_id } => Some(client_id.clone()),
            _ => None,
        })
        .collect()
}

/// High（4f710c3）：hub 掃描時回收非 internal、PTY、非 owner、已滿 2 s、不在 held 的 console。
#[test]
fn reap_stale_console_without_holder() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let a = h.attach_pty_console("c1", true); // primary＋human lease owner
    h.attach_pty_console("c2", true);
    h.advance_s(2.1);
    let fx = h.scan(Some(&[vtty_of(&a).as_str()]));
    assert_eq!(closes(&fx), ["c2"]);
    assert!(!h.core.human_console().consoles.contains_key("c2"));
    let st = h.rpc(SessionRequest::GetState).unwrap();
    let PyValue::Dict(session) = &st["session"] else {
        panic!("session")
    };
    assert_eq!(session.get("console_count"), Some(&PyValue::from(1i64)));
}

/// owner／未滿 grace／held=None 不回收。
#[test]
fn reap_skips_owner_young_and_unknown_scan() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    h.attach_pty_console("c2", true);
    let fx = h.scan(Some(&[])); // 未滿 2 s
    assert!(closes(&fx).is_empty());
    h.advance_s(2.1);
    let fx = h.scan(None); // 掃描失敗：視為全部仍被持有
    assert!(closes(&fx).is_empty());
    let fx = h.scan(Some(&[]));
    assert_eq!(closes(&fx), ["c2"], "owner c1 受保護，只回收 c2");
}

/// 死掉的非 internal primary 也回收，primary 轉給剩下的第一個 console；TCP console 不受 reaper。
#[test]
fn reap_dead_primary_transfers_primary() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    // 先有 agent lease：之後 attach 的 PTY console 都不是 owner。
    h.rpc(open_req("agent", 60.0, "", false)).unwrap();
    h.attach_pty_console("c1", true);
    let b = h.attach_pty_console("c2", true);
    h.connect_stream_console("t1", ConsoleTransportKind::TcpTelnet);
    assert_eq!(
        h.core.human_console().primary_client_id.as_deref(),
        Some("c1")
    );
    h.advance_s(2.1);
    let fx = h.scan(Some(&[vtty_of(&b).as_str()]));
    assert_eq!(closes(&fx), ["c1"]);
    assert_eq!(
        h.core.human_console().primary_client_id.as_deref(),
        Some("c2"),
        "primary 轉移"
    );
    assert!(
        h.core.human_console().consoles.contains_key("t1"),
        "TCP console 不受 reaper"
    );
}

// ---------------------------------------------------------------------------
// p6-cloud 審查回歸（1fb9612..f6859e8）
// ---------------------------------------------------------------------------

/// Medium（03ba902）：哨兵與 bridge adopt 同一事件登記（Python `start()` 先建哨兵再發布 ATTACHED／vtty），
/// passthrough 立即 ATTACHED 時也不存在 human attach 搶先成為 primary 的窗口。
#[test]
fn sentinel_registered_in_same_event_as_adopt() {
    let mut h = CoreHarness::new(PASSTHROUGH_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: "/s/by-id/usb-A".into(),
        real_path: "/fake/tty-A".into(),
    });
    let mut opened = h.opened_bridge("/fake/tty-A");
    opened.sentinel = Some(PtyInfo {
        token: 77,
        slave_path: "/dev/pts/77".into(),
        client_id: "sentinel0001".into(),
    });
    let fx = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(
        fx.iter()
            .any(|e| matches!(e, Effect::ConsoleAdopt { token: 77, .. })),
        "同一事件 adopt 哨兵"
    );
    let hc = h.core.human_console();
    let rec = hc.consoles.get("sentinel0001").expect("哨兵已登記");
    assert!(rec.internal);
    assert_eq!(rec.label, "primary");
    assert_eq!(hc.primary_client_id.as_deref(), Some("sentinel0001"));
}

/// Medium（e2e8a57）：Release 後 SessionPublic 的 vtty 為 null（Python release 關閉全部 console，vtty_path=None）。
/// issue 329（BC-39 L1）：只限沒人開著的 console；有人開著而保留時 vtty 指向保留的 primary（`i329_release_keeps_pty.rs`）。
#[test]
fn release_clears_public_vtty() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", false);
    make_unheld_past_grace(&mut h);
    h.begin_stop(StopKind::Release);
    let st = h.rpc(SessionRequest::GetState).unwrap();
    let PyValue::Dict(session) = &st["session"] else {
        panic!("session")
    };
    assert_eq!(session.get("vtty"), Some(&PyValue::Null));
}

/// sol 補審 p6-20261028 High #2（4f710c3，`hub.rs:503`）：hub 已 accept、但 `ConsoleConnected` 仍在 hub pending 或
/// mailbox 時 release Phase 1 先完成；晚到事件帶舊的 close 世代，core 須拒收並要求關閉該 client，維持
/// console_count=0、無 owner（Python accept 與 begin_drain 同鎖，release 必關閉所有 client）。之後 reclaim 的新連線正常取得 raw owner。
#[test]
fn late_console_connected_after_release_is_rejected() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let stale_gen = h.core.human_console().close_gen;
    let (_rx, fx) = h.rpc_deferred(SessionRequest::Release {
        source: "agent".into(),
        reason: PyValue::Null,
    });
    assert_eq!(
        fx.iter()
            .filter(|e| matches!(e, Effect::ConsoleCloseAll))
            .count(),
        1,
        "release 一律送 close-all（撤銷 hub 已 accept、尚未登記的連線）"
    );
    assert_eq!(h.core.human_console().close_gen, stale_gen + 1);
    let fx = h.feed(ControlEvent::ConsoleConnected {
        client_id: "t1".into(),
        client_lifetime: 1,
        label: "127.0.0.1:50001".into(),
        vtty: "127.0.0.1:50001".into(),
        kind: ConsoleTransportKind::TcpTelnet,
        close_gen: stale_gen,
    });
    assert!(
        h.core.human_console().consoles.is_empty(),
        "已關閉的 console 不得復活"
    );
    assert_eq!(owner(&h), None, "幽靈 owner");
    assert!(
        fx.iter()
            .any(|e| matches!(e, Effect::ConsoleClose { client_id } if client_id == "t1")),
        "要求 hub 關閉該 client"
    );
    // 帶現行世代的連線（release 之後才 accept）照常登記並取得 raw owner。
    h.connect_stream_console("t2", ConsoleTransportKind::TcpTelnet);
    assert!(h.core.human_console().consoles.contains_key("t2"));
    assert_eq!(owner(&h).as_deref(), Some("human:t2"));
}

/// 取 rpc_deferred 回傳效果中的前景 SelfTestProbe／side-lane Recover grant。
fn side_grant(fx: &[Effect]) -> OpGrant {
    fx.iter()
        .find_map(|e| match e {
            Effect::StartOp {
                grant,
                spec: OpSpec::SelfTestProbe { .. } | OpSpec::Recover { .. },
            } => Some(grant.clone()),
            _ => None,
        })
        .expect("StartOp(SelfTestProbe／Recover)")
}

fn self_test_ok() -> OpOutcome {
    OpOutcome::SelfTest(pydict! {
        "probe_ok" => true,
        "probe_evidence" => pydict! {
            "tx_complete" => true,
            "execution_marker" => true,
            "probe_rc_zero" => true,
            "prompt_after_marker" => true,
        },
        "rx_bytes_last_10s" => 0,
    })
}

/// OD-114 核准：第二次 self-test 被動回覆，不再 suspend 或送 probe；第一次結束後 deferred human bytes 恰回放一次。
#[test]
fn overlapping_self_tests_each_resume_their_own_suspend() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    let (_r1, fx1) = h.rpc_deferred(SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    });
    let s1 = side_grant(&fx1);
    let (r2, fx2) = h.rpc_deferred(SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    });
    assert!(
        !fx2.iter().any(|effect| matches!(
            effect,
            Effect::StartOp {
                spec: OpSpec::SelfTestProbe { .. },
                ..
            }
        )),
        "第二次 self-test 不得建立第二個 probe"
    );
    let r2 = r2
        .try_recv()
        .expect("busy 回覆應立即完成")
        .expect("busy 回覆為字典");
    assert_eq!(r2["classification"], PyValue::from("SESSION_BUSY"));
    assert_eq!(r2["recommended_action"], PyValue::from("wait"));
    assert!(r2.get("probe_ok").is_none());
    assert_eq!(
        h.core.human_console().ownership.suspend_depth,
        1,
        "第二次不得增加 suspend"
    );
    let fx = h.input("c1", b"k");
    assert!(
        human_txs(&fx).is_empty(),
        "probe 期間 human input 必須 deferred"
    );
    let epoch = h.epoch();
    let fx = h.feed(ControlEvent::OpFinished {
        op_id: s1.op_id,
        epoch,
        outcome: self_test_ok(),
        after_rx_seq: None,
    });
    assert_eq!(
        human_txs(&fx),
        vec![(TxClass::HumanReplay, "human:c1".to_string(), b"k".to_vec())]
    );
    assert_eq!(
        h.core.human_console().ownership.suspend_depth,
        0,
        "第一次 suspend 已配對 resume"
    );
    let fx = h.input("c1", b"z");
    assert_eq!(
        human_txs(&fx),
        vec![(TxClass::HumanRaw, "human:c1".to_string(), b"z".to_vec())],
        "resume 後按鍵直送"
    );
}

/// sol P6-e9b5c61-1（High）：READY recover 並行 side op 完成時不得解除另一個 self-test probe 的 suspend
/// （Python `recover_session` 不碰 self-test 的 suspend 旗標）。修正前 Recover 完成無條件 `self_test_suspend_end`。
#[test]
fn recover_side_op_does_not_resume_self_test_suspend() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    let (_r1, fx1) = h.rpc_deferred(SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    });
    let s1 = side_grant(&fx1);
    h.input("c1", b"k");
    let (_rr, fxr) = h.rpc_deferred(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    let rec = side_grant(&fxr);
    let epoch = h.epoch();
    let fx = h.feed(ControlEvent::OpFinished {
        op_id: rec.op_id,
        epoch,
        outcome: OpOutcome::Recovered {
            key: "CTRL_C",
            stdout: String::new(),
            last_rx_wal_seq: None,
        },
        after_rx_seq: None,
    });
    assert!(
        human_txs(&fx).is_empty(),
        "self-test probe 仍在途：recover 完成不得回放"
    );
    assert_eq!(
        h.core.human_console().ownership.suspend_depth,
        1,
        "recover 不解除 self-test 的 suspend"
    );
    let fx = h.feed(ControlEvent::OpFinished {
        op_id: s1.op_id,
        epoch,
        outcome: self_test_ok(),
        after_rx_seq: None,
    });
    assert_eq!(
        human_txs(&fx),
        vec![(TxClass::HumanReplay, "human:c1".to_string(), b"k".to_vec())]
    );
    assert_eq!(h.core.human_console().ownership.suspend_depth, 0);
}
