//! issue 355 孤兒輸入（0.5.2，OD-120 DEC-10，BC-28）：raw console 在 agent 命令執行期間輸入的內容先放進
//! DeferredBuffer，等 agent 命令結束再回放。console 在回放之前離線（斷線、`session.console_detach`、reap、prune）時，
//! 該 client 的 deferred 內容稱為「孤兒輸入」：到最後一個行終止符為止的完整行保留到原本的 replay 點照樣送出；
//! 終止符之後的殘片、超過 30 秒未送出、或上下文失效時丟棄，並各留下一筆 WARNING 與一筆 `console_input_rejected`
//! WAL META，不得無聲消失。
//!
//! 共同約定（沿用 `i264_half_line.rs`、`i364_gate.rs`）：
//! - ActorRig 一律使用 `ActorRig::new_with_controlled_clock`，FakeClock 只由測試以 `advance` 加 `ControlEvent::Tick`
//!   推進；只等明確事件，不以牆鐘 sleep 等待。raw owner console 的按鍵經以 `h.clock` 建立的 hub 送入。
//! - profile 為 `SHELL_PROFILE`，prompt 為 `root@t:/# `。agent A 為 `sleep 1`：TX `sleep 1\n` 在 t0 完成；t0+1 ms 發布
//!   `sleep 1\r\n`；human 的輸入在 t0+10 ms 進 DeferredBuffer；td=t0+20 ms 為離線時刻；A 的 prompt 預設在 t0+1 s 發布。
//!   replay 送出 `echo H\r` 後 1 ms，板子發布 `echo H\r\nH\r\nroot@t:/# `。
//! - 凡斷言丟棄：恰一筆 WARNING 與恰一筆 META，核對 reason、client_id、bytes，且兩者都不含輸入內容。
//!   凡斷言送出：該段位元組在 WAL 的 TX 恰好出現一次。
//! - D07、D08、D14、D16 使用既有的 sans-IO 測試台 `CoreHarness`（離線路徑、lane 在途與 login probe 窗口須逐步控制，
//!   ActorRig 無法決定性地停在這些狀態）；其 TX 以 `tx_order`／`human_tx` 記錄、WARNING 以 `warns` 記錄。
//! - ActorRig 沒有讀取 DeferredBuffer 長度的入口；「進 DeferredBuffer」以「actor 已處理該輸入且沒有任何 TX」判定，
//!   CoreHarness 列則直接斷言 `deferred_len`。

#![cfg(feature = "test-fakes")]

mod common;
mod support;

use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use support::*;
use sw_core::deferred::InvalidateReason;
use sw_core::human_console::hub::{spawn_hub_with, HubCmd, HubHandle};
use sw_core::human_console::ConsoleTransportKind;
use sw_core::login_fsm::LoginOutcome;
use sw_core::mailbox::{ControlEvent, DetachReason};
use sw_core::op_runner::{OpOutcome, OpSpec};
use sw_core::session_core::{Effect, PtyInfo, SessionRequest, SessionState};
use sw_core::tx_writer::{FenceReject, OpId, TxClass};
use sw_pal::fakes::console::{FakeConsoleFactory, FakeConsoleRef, FakeIo};
use sw_pal::traits::{Clock, TxOutcome};
use sw_proto::constants::DEFERRED_INPUT_MAX_BYTES;
use sw_proto::pycompat::iso_utc_now;
use sw_proto::pydict;
use sw_proto::pyjson::{PyDict, PyValue};

const READY_PROMPT: &str = "root@t:/# ";
/// R6：最後一次 human TX 起算的等待上限。
const W: Duration = Duration::from_secs(10);
/// agent 命令 `printf X` 的回應批。
const R: &[u8] = b"printf X\r\nX\r\nroot@t:/# ";
const MS: u64 = 1_000_000;
const SEC: u64 = 1_000_000_000;
/// O6：孤兒輸入的保留上限（常數）。
const ORPHAN_AGE: u64 = 30 * SEC;
const HUMAN: &str = "i355-human";
const NEW_HUMAN: &str = "i355-new";
const OBSERVER: &str = "i355-observer";
const ARBITRATION: &str = "command_human_arbitration";
const REJECTED: &str = "console_input_rejected";
const A_ECHO: &[u8] = b"sleep 1\r\n";
const A_PROMPT: &[u8] = b"\r\nroot@t:/# ";
const H_LINE: &[u8] = b"echo H\r";
const H_REPLY: &[u8] = b"echo H\r\nH\r\nroot@t:/# ";
/// BC-02 失效點 boot_banner 的觸發 RX。
const BANNER: &[u8] = b"U-Boot 2024.04\r\n";
const PASSWORD_PROFILE: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    password_regex: 'Password:'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: t, act_no: 1, alias: t+1, device_by_id: /s/by-id/usb-A}\n";

// ---------------------------------------------------------------------------
// ActorRig 測試台（複製自 i264_half_line.rs／i364_gate.rs）
// ---------------------------------------------------------------------------

/// 以 `h.clock` 建立、接在受控時鐘測試台旁的 ConsoleHub（PTY 替身）；drop 時讓 hub thread 結束。
struct GuardHub {
    hub: HubHandle,
    control: sw_core::mailbox::ControlReceiver,
}

impl GuardHub {
    fn spawn(h: &ActorRig, fake: &FakeConsoleFactory) -> GuardHub {
        let (control_tx, control) = sw_core::mailbox::control_channel_unbounded();
        let input_epoch = Arc::new(AtomicU64::new(h.fence.with(|f| f.input_epoch)));
        let hub = spawn_hub_with(
            "COM0".into(),
            Arc::new(fake.clone()),
            control_tx,
            h.data_sender(),
            h.clock.clone(),
            input_epoch,
        )
        .expect("ConsoleMux 建立");
        GuardHub { hub, control }
    }

    fn forward_control(&self, h: &ActorRig) {
        for ev in self.control.try_iter() {
            h.send_control(ev);
        }
    }
}

impl Drop for GuardHub {
    fn drop(&mut self) {
        teardown_hub(&self.hub);
    }
}

/// 受控時鐘 ActorRig（READY）＋以 `h.clock` 建立的 hub＋一個 raw owner console。
struct GateRig {
    hub: GuardHub,
    h: ActorRig,
    fake: FakeConsoleFactory,
    console: FakeConsoleRef,
    lifetimes: u64,
}

fn ready_rig(profile: &str) -> ActorRig {
    let h = ActorRig::new_with_controlled_clock(profile);
    h.rx.set_line_quiet_override_for_test(None);
    h.ready_with_prompt(READY_PROMPT.as_bytes())
}

fn gate_rig() -> GateRig {
    gate_rig_on(ready_rig(SHELL_PROFILE))
}

fn gate_rig_on(h: ActorRig) -> GateRig {
    let fake = FakeConsoleFactory::new(sw_pal::ConsoleKind::Pty);
    let hub = GuardHub::spawn(&h, &fake);
    let mut rig = GateRig {
        hub,
        h,
        fake,
        console: FakeIo::unbounded().reference(),
        lifetimes: 0,
    };
    let (console, attach) = rig.attach_console(HUMAN);
    assert_eq!(
        attach.get("interactive_owner"),
        Some(&PyValue::Bool(true)),
        "第一個 console 應為 raw owner：{attach:?}"
    );
    rig.console = console;
    rig
}

impl GateRig {
    fn attach_console(&mut self, cid: &str) -> (FakeConsoleRef, PyDict) {
        let io = FakeIo::unbounded();
        let console = io.reference();
        console.set_client_id(cid);
        let pair = self.fake.pty_pair_from(io);
        self.lifetimes += 1;
        let attach = self.h.request(SessionRequest::ConsoleAttach {
            label: None,
            pty: Some(PtyInfo {
                token: self.lifetimes,
                slave_path: pair.slave_path.clone(),
                client_id: cid.into(),
            }),
        });
        assert_eq!(attach.get("ok"), Some(&PyValue::Bool(true)), "console attach：{attach:?}");
        self.hub
            .hub
            .cmd
            .send(HubCmd::AdoptPty {
                client_id: cid.into(),
                client_lifetime: self.lifetimes,
                label: "console".into(),
                pair,
                close_generation: self.hub.hub.close_generation(),
            })
            .expect("hub 命令佇列可送");
        self.hub.hub.waker.wake();
        self.hub.forward_control(&self.h);
        (console, attach)
    }
}

fn tx_count(h: &ActorRig, payload: &[u8]) -> usize {
    h.wal_tx_payloads().iter().filter(|p| p.as_slice() == payload).count()
}

fn wait_tx(h: &ActorRig, payload: &[u8]) {
    h.wait_for("TX 寫出", |h| tx_count(h, payload) > 0);
}

/// 等 human 回放 TX 寫進 WAL 且 writer 回報完成（WAL 寫入早於回報；回報前推進時鐘等於寫入延遲，見 i264 `human_via`）。
fn wait_replay_tx(h: &ActorRig, payload: &[u8]) {
    wait_tx(h, payload);
    h.wait_for("human TX 回報完成", |h| h.rx.human_in_flight_for_test() == 0);
}

fn advance_tick(h: &ActorRig, d: Duration) {
    h.clock.advance(d);
    h.send_control(ControlEvent::Tick);
    let _ = h.get_state();
}

fn advance_to(h: &ActorRig, at: u64) {
    let now = h.clock.mono_ns();
    assert!(at >= now, "時鐘不得倒退：now={now} at={at}");
    if at > now {
        advance_tick(h, Duration::from_nanos(at - now));
    } else {
        h.send_control(ControlEvent::Tick);
        let _ = h.get_state();
    }
}

fn submit(h: &ActorRig, cmd: &str) -> String {
    h.submit_with(cmd, |req| req.timeout_s = 2.0)
}

fn is_null(value: Option<&PyValue>) -> bool {
    value.is_none_or(|v| matches!(v, PyValue::Null))
}

fn tx_rows(h: &ActorRig) -> Vec<PyDict> {
    h.wal_all_rows()
        .into_iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("TX"))
        .collect()
}

fn cmd_tx_rows(h: &ActorRig, id: &str) -> Vec<PyDict> {
    tx_rows(h)
        .into_iter()
        .filter(|row| row.get("cmd_id").and_then(PyValue::as_str) == Some(id))
        .collect()
}

fn row_payload(row: &PyDict) -> Vec<u8> {
    let b64 = row.get("payload_b64").and_then(PyValue::as_str).unwrap_or("");
    sw_proto::pycompat::a2b_base64_lenient(b64.as_bytes()).expect("payload_b64 應為合法 base64")
}

/// 指定位元組的 TX 列（payload 完全相符）。
fn tx_rows_of(h: &ActorRig, payload: &[u8]) -> Vec<PyDict> {
    tx_rows(h)
        .into_iter()
        .filter(|row| row_payload(row) == payload)
        .collect()
}

/// source 以 `human:` 開頭的 TX 列。
fn human_tx_rows(h: &ActorRig) -> Vec<PyDict> {
    tx_rows(h)
        .into_iter()
        .filter(|row| {
            row.get("source")
                .and_then(PyValue::as_str)
                .is_some_and(|s| s.starts_with("human:"))
        })
        .collect()
}

fn meta_events_of(h: &ActorRig, id: &str) -> Vec<String> {
    h.wal_all_rows()
        .into_iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("META"))
        .filter_map(|row| {
            let Some(PyValue::Dict(meta)) = row.get("meta") else {
                return None;
            };
            let matches_cmd = row.get("cmd_id").and_then(PyValue::as_str) == Some(id)
                || meta.get("cmd_id").and_then(PyValue::as_str) == Some(id);
            matches_cmd.then(|| {
                meta.get("event")
                    .and_then(PyValue::as_str)
                    .unwrap_or_default()
                    .to_string()
            })
        })
        .collect()
}

fn assert_waiting(h: &ActorRig, id: &str, what: &str) {
    let _ = h.get_state();
    let record = h.command_get(id);
    assert_eq!(record.get("status"), Some(&PyValue::from("accepted")), "{what}：{record:?}");
    assert!(is_null(record.get("started_at")), "{what}：started_at 應為 null：{record:?}");
    assert!(cmd_tx_rows(h, id).is_empty(), "{what}：等待中不得有此命令的 TX");
}

/// R6 的 BUSY 形狀（與 i264／i364 相同）。
fn assert_busy(h: &ActorRig, id: &str, what: &str, deadline: u64) {
    let record = h.wait_done(id);
    assert_eq!(record.get("status"), Some(&PyValue::from("error")), "{what}：{record:?}");
    assert_eq!(record.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{what}：{record:?}");
    let mut detail = PyDict::new();
    detail.insert("reason", PyValue::from("human_line_in_flight"));
    assert_eq!(record.get("detail"), Some(&PyValue::Dict(detail)), "{what}：{record:?}");
    assert!(is_null(record.get("started_at")), "{what}：{record:?}");
    assert_eq!(h.clock.mono_ns(), deadline, "{what}：BUSY 須在時鐘恰為到期時刻時斷言");
    let expected_done_at = iso_utc_now(h.clock.wall_unix_us());
    assert_eq!(
        record.get("done_at"),
        Some(&PyValue::from(expected_done_at.as_str())),
        "{what}：done_at 須精確等於到期時刻：{record:?}"
    );
    assert!(cmd_tx_rows(h, id).is_empty(), "{what}：BUSY 命令零 TX");
    let other: Vec<String> = meta_events_of(h, id)
        .into_iter()
        .filter(|event| event != ARBITRATION)
        .collect();
    assert!(other.is_empty(), "{what}：BUSY 不寫完成 META：{other:?}");
}

fn wait_agent_tx(h: &ActorRig, id: &str) {
    h.wait_for("agent TX 寫出", |h| !cmd_tx_rows(h, id).is_empty());
}

fn reply_and_finish(h: &ActorRig, id: &str, reply: &[u8]) -> PyDict {
    advance_tick(h, Duration::from_millis(1));
    let t_r = h.clock.mono_ns();
    h.inject_rx_reader_processed(reply);
    advance_to(h, t_r + 900 * MS);
    h.wait_done(id)
}

fn tx_since(h: &ActorRig, n: usize) -> Vec<Vec<u8>> {
    h.wal_tx_payloads().into_iter().skip(n).collect()
}

// ---------------------------------------------------------------------------
// 孤兒輸入共用步驟與斷言
// ---------------------------------------------------------------------------

/// 送出 A（`sleep 1`），等 TX 寫出且命令執行中；t0+1 ms 發布 `sleep 1\r\n`。回傳（t0，A 的 cmd_id）。
fn start_a(h: &ActorRig, timeout_s: f64) -> (u64, String) {
    let a = h.submit_with("sleep 1", |req| req.timeout_s = timeout_s);
    wait_tx(h, b"sleep 1\n");
    h.wait_running(&a);
    let t0 = h.clock.mono_ns();
    advance_to(h, t0 + MS);
    h.inject_rx_reader_processed(A_ECHO);
    (t0, a)
}

/// t0+10 ms 由 console 輸入 `bytes`；等 hub 取走且 actor 處理完畢，斷言沒有任何 TX（已進 DeferredBuffer）。
fn defer_input(h: &ActorRig, console: &FakeConsoleRef, t0: u64, bytes: &[u8]) {
    advance_to(h, t0 + 10 * MS);
    let tx_before = h.wal_tx_payloads().len();
    console.push_input(bytes);
    h.wait_for("hub 已取走 human 輸入且 actor 已處理", |h| {
        console.input_pending() == 0 && h.data_backlog() == 0
    });
    let _ = h.get_state();
    assert_eq!(
        h.wal_tx_payloads().len(),
        tx_before,
        "A 執行中 human 輸入只進 DeferredBuffer，不得送出"
    );
}

fn console_ids(h: &ActorRig) -> Vec<String> {
    let list = h.request(SessionRequest::ConsoleList);
    let Some(PyValue::List(rows)) = list.get("consoles") else {
        panic!("console_list 應含 consoles：{list:?}");
    };
    rows.iter()
        .filter_map(|row| match row {
            PyValue::Dict(d) => d.get("client_id").and_then(PyValue::as_str).map(str::to_string),
            _ => None,
        })
        .collect()
}

/// td 斷線：hub 偵測 hangup 後送 `ConsoleDisconnected`；等 console_list 不再列出該 client（時鐘不推進）。
fn hangup_at(h: &ActorRig, console: &FakeConsoleRef, cid: &str, td: u64) {
    advance_to(h, td);
    console.hangup();
    h.wait_for("斷線已由 actor 處理", |h| !console_ids(h).iter().any(|id| id == cid));
    assert_eq!(h.clock.mono_ns(), td, "離線處理不得推進時鐘");
}

/// A 的 prompt 在 `at` 發布，推進到其後 900 ms 並等 A 完成（done）。
fn finish_a(h: &ActorRig, a: &str, at: u64) {
    advance_to(h, at);
    h.inject_rx_reader_processed(A_PROMPT);
    advance_to(h, at + 900 * MS);
    let record = h.wait_done(a);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "A：{record:?}");
}

fn rejections(h: &ActorRig, cid: &str) -> Vec<PyDict> {
    h.wal_meta_events()
        .into_iter()
        .filter(|meta| {
            meta.get("event").and_then(PyValue::as_str) == Some(REJECTED)
                && meta.get("client_id").and_then(PyValue::as_str) == Some(cid)
        })
        .collect()
}

fn warns_for(lines: &[String], cid: &str) -> Vec<String> {
    let needle = format!("client_id={cid}");
    lines.iter().filter(|line| line.contains(&needle)).cloned().collect()
}

fn int_of(meta: &PyDict, key: &str) -> Option<i64> {
    meta.get(key).and_then(PyValue::as_i64)
}

/// 丟棄的共同斷言：恰一筆 META 與恰一筆 WARNING；核對 reason、client_id、bytes；兩者都不含輸入內容。
fn assert_one_drop(metas: &[PyDict], warns: &[String], cid: &str, reason: &str, bytes: usize, content: &[u8], what: &str) {
    assert_eq!(metas.len(), 1, "{what}：恰一筆 {REJECTED} META：{metas:?}");
    let meta = &metas[0];
    assert_eq!(meta.get("reason").and_then(PyValue::as_str), Some(reason), "{what}：{meta:?}");
    assert_eq!(meta.get("client_id").and_then(PyValue::as_str), Some(cid), "{what}：{meta:?}");
    assert_eq!(int_of(meta, "bytes"), Some(bytes as i64), "{what}：{meta:?}");
    assert_eq!(int_of(meta, "items"), Some(1), "{what}：{meta:?}");
    assert!(int_of(meta, "client_lifetime").is_some(), "{what}：{meta:?}");
    assert!(int_of(meta, "input_epoch").is_some(), "{what}：{meta:?}");
    let content = String::from_utf8_lossy(content).trim_end_matches(['\r', '\n']).to_string();
    let meta_text = format!("{meta:?}");
    assert!(!meta_text.contains(&content), "{what}：META 不得含輸入內容：{meta_text}");
    assert_eq!(warns.len(), 1, "{what}：恰一筆 WARNING：{warns:?}");
    let warn = &warns[0];
    assert!(warn.contains(&format!("reason={reason}")), "{what}：{warn}");
    assert!(warn.contains(&format!("bytes={bytes}")), "{what}：{warn}");
    assert!(!warn.contains(&content), "{what}：WARNING 不得含輸入內容：{warn}");
}

fn assert_actor_drop(h: &ActorRig, cid: &str, reason: &str, bytes: usize, content: &[u8], what: &str) {
    let _ = h.get_state();
    let metas = rejections(h, cid);
    let warns = warns_for(&h.stderr_lines(), cid);
    assert_one_drop(&metas, &warns, cid, reason, bytes, content, what);
}

fn assert_actor_no_record(h: &ActorRig, cid: &str, what: &str) {
    let _ = h.get_state();
    let metas = rejections(h, cid);
    assert!(metas.is_empty(), "{what}：不得有 {REJECTED} META：{metas:?}");
    let warns = warns_for(&h.stderr_lines(), cid);
    assert!(warns.is_empty(), "{what}：不得有 WARNING：{warns:?}");
}

/// 該段位元組在 WAL 的 TX 恰好一次，source 為 `human:<cid>`。
fn assert_sent_once(h: &ActorRig, payload: &[u8], cid: &str, what: &str) {
    let rows = tx_rows_of(h, payload);
    assert_eq!(rows.len(), 1, "{what}：{:?} 應恰好送出一次：{rows:?}", String::from_utf8_lossy(payload));
    assert_eq!(
        rows[0].get("source").and_then(PyValue::as_str),
        Some(format!("human:{cid}").as_str()),
        "{what}：{:?}",
        rows[0]
    );
}

/// D01 的後半段（D05～D07 共用斷言的 ActorRig 版本）：td 之後沒有紀錄；A 完成後依序送出 `sleep 1\n`、`echo H\r`，
/// 第二筆 source 為 `human:<原 client_id>`；接著的 B 在 human 行結案前等待，結案後送出並完成。
fn assert_line_replayed_after_a(h: &ActorRig, tx0: usize, t0: u64, a: &str, cid: &str, what: &str) {
    assert_actor_no_record(h, cid, &format!("{what}：td 之後"));
    finish_a(h, a, t0 + SEC);
    wait_replay_tx(h, H_LINE);
    let t_replay = h.clock.mono_ns();
    assert_eq!(tx_since(h, tx0), vec![b"sleep 1\n".to_vec(), H_LINE.to_vec()], "{what}：TX 順序");
    assert_sent_once(h, H_LINE, cid, what);
    let b = submit(h, "printf X");
    assert_waiting(h, &b, &format!("{what}：B 在 human 行結案前"));
    advance_to(h, t_replay + MS);
    assert_waiting(h, &b, &format!("{what}：B 在板子回 prompt 前"));
    h.inject_rx_reader_processed(H_REPLY);
    advance_to(h, t_replay + MS + 900 * MS);
    wait_agent_tx(h, &b);
    let record = reply_and_finish(h, &b, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{what}：B：{record:?}");
    assert_eq!(
        tx_since(h, tx0),
        vec![b"sleep 1\n".to_vec(), H_LINE.to_vec(), b"printf X\n".to_vec()],
        "{what}：TX 順序（含 B）"
    );
    assert_actor_no_record(h, cid, &format!("{what}：結束時"));
}

// ---------------------------------------------------------------------------
// CoreHarness 共用
// ---------------------------------------------------------------------------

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

fn harness_rejections(h: &CoreHarness, cid: &str) -> Vec<PyDict> {
    h.wal_meta_events()
        .into_iter()
        .filter(|meta| {
            meta.get("event").and_then(PyValue::as_str) == Some(REJECTED)
                && meta.get("client_id").and_then(PyValue::as_str) == Some(cid)
        })
        .collect()
}

fn assert_harness_no_record(h: &CoreHarness, cid: &str, what: &str) {
    let metas = harness_rejections(h, cid);
    assert!(metas.is_empty(), "{what}：不得有 {REJECTED} META：{metas:?}");
    let warns = warns_for(&h.warns(), cid);
    assert!(warns.is_empty(), "{what}：不得有 WARNING：{warns:?}");
}

fn finish_op(h: &mut CoreHarness, op_id: sw_core::tx_writer::OpId) -> Vec<Effect> {
    let epoch = h.epoch();
    h.feed(ControlEvent::OpFinished {
        op_id,
        epoch,
        outcome: OpOutcome::CommandResult(pydict! { "ok" => true, "stdout" => "" }),
        after_rx_seq: None,
    })
}

fn count_tx(order: &[(TxClass, Vec<u8>)], payload: &[u8]) -> usize {
    order.iter().filter(|(_, p)| p.as_slice() == payload).count()
}

fn start_login(effects: &[Effect]) -> Option<(u64, u64)> {
    effects.iter().find_map(|effect| match effect {
        Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
        _ => None,
    })
}

// ---------------------------------------------------------------------------
// 情況表一
// ---------------------------------------------------------------------------

/// D01：完整行在斷線後照樣於原 replay 點送出，source 為原 client；之後的 agent 命令照一般 human 行進入閘門。
#[test]
fn i355_disconnect_line_replayed() {
    let g = gate_rig();
    let h = &g.h;
    let tx0 = h.wal_tx_payloads().len();
    let (t0, a) = start_a(h, 2.0);
    defer_input(h, &g.console, t0, H_LINE);
    hangup_at(h, &g.console, HUMAN, t0 + 20 * MS);
    assert_line_replayed_after_a(h, tx0, t0, &a, HUMAN, "D01");
}

/// D02：只有殘片時離線當下立即丟棄並記錄（client_gone_fragment，7 bytes）；A 完成後沒有任何 human TX。
#[test]
fn i355_disconnect_fragment_dropped_logged() {
    let g = gate_rig();
    let h = &g.h;
    let tx0 = h.wal_tx_payloads().len();
    let (t0, a) = start_a(h, 2.0);
    defer_input(h, &g.console, t0, b"echo HA");
    hangup_at(h, &g.console, HUMAN, t0 + 20 * MS);
    assert_actor_drop(h, HUMAN, "client_gone_fragment", 7, b"echo HA", "D02：td 當下");
    finish_a(h, &a, t0 + SEC);
    advance_to(h, t0 + 3 * SEC);
    assert_eq!(tx_since(h, tx0), vec![b"sleep 1\n".to_vec()], "D02：A 完成後沒有 human TX");
    assert!(human_tx_rows(h).is_empty(), "D02：零 human TX");
    assert_actor_drop(h, HUMAN, "client_gone_fragment", 7, b"echo HA", "D02：結束時");
}

/// D03：孤兒完整行在 replay 之前遇到 boot banner（BC-02 失效點）：丟棄並記錄 reason=boot_banner，零 human TX。
#[test]
fn i355_orphan_invalidated_by_boot_banner() {
    let g = gate_rig();
    let h = &g.h;
    let (t0, _a) = start_a(h, 2.0);
    defer_input(h, &g.console, t0, H_LINE);
    hangup_at(h, &g.console, HUMAN, t0 + 20 * MS);
    assert_actor_no_record(h, HUMAN, "D03：banner 之前");
    advance_to(h, t0 + 30 * MS);
    h.inject_rx_reader_processed(b"U-Boot 2024.04\r\n");
    // reader 的 RX 事件走 data lane，與 get_state 的 control lane 沒有先後保證：等到明確的失效紀錄出現。
    h.wait_for("banner 已由 actor 處理", |h| !rejections(h, HUMAN).is_empty());
    assert_actor_drop(h, HUMAN, "boot_banner", H_LINE.len(), H_LINE, "D03：banner 之後");
    advance_to(h, t0 + 5 * SEC);
    assert_eq!(tx_count(h, H_LINE), 0, "D03：孤兒輸入不得送出");
    assert!(human_tx_rows(h).is_empty(), "D03：零 human TX");
    assert_actor_drop(h, HUMAN, "boot_banner", H_LINE.len(), H_LINE, "D03：結束時");
}

/// D04：從離線時刻起算 30 秒仍未送出：td+30 s−1 ns 仍保留且沒有紀錄；td+30 s 丟棄（client_gone_expired）；
/// 之後 A 完成時沒有 human TX。
#[test]
fn i355_orphan_age_cap() {
    let g = gate_rig();
    let h = &g.h;
    let tx0 = h.wal_tx_payloads().len();
    let (t0, a) = start_a(h, 120.0);
    defer_input(h, &g.console, t0, H_LINE);
    let td = t0 + 20 * MS;
    hangup_at(h, &g.console, HUMAN, td);
    // A 持續執行：每 10 s 一行輸出，避免 A 的靜默上限（30 s）先觸發。
    for k in 1..=3u64 {
        advance_to(h, t0 + k * 10 * SEC);
        h.inject_rx_reader_processed(format!("tick {k}\r\n").as_bytes());
    }
    advance_to(h, td + ORPHAN_AGE - 1);
    assert_eq!(h.command_get(&a).get("status"), Some(&PyValue::from("running")), "D04：A 仍在執行");
    assert_actor_no_record(h, HUMAN, "D04：td+30 s−1 ns");
    advance_to(h, td + ORPHAN_AGE);
    assert_actor_drop(h, HUMAN, "client_gone_expired", H_LINE.len(), H_LINE, "D04：td+30 s");
    finish_a(h, &a, td + ORPHAN_AGE + SEC);
    advance_to(h, td + ORPHAN_AGE + 3 * SEC);
    assert_eq!(tx_since(h, tx0), vec![b"sleep 1\n".to_vec()], "D04：A 完成後沒有 human TX");
    assert!(human_tx_rows(h).is_empty(), "D04：零 human TX");
    assert_actor_drop(h, HUMAN, "client_gone_expired", H_LINE.len(), H_LINE, "D04：結束時");
}

// D05 i355_reap_path_same_as_disconnect：已移除（見 commit 1 訊息）。reap_stale_consoles 只回收「非 interactive owner、
// 非 suspended owner」的 PTY console；agent 命令執行期間 raw 輸入進 DeferredBuffer 的只有 raw owner（此時為 suspended
// owner，受 reaper 保護），非 owner console 的輸入走 line 路徑、不進 DeferredBuffer，故現有測試台做不出「以 reap 路徑
// 離線、斷言與 D01 相同」的情況。

/// D06：以 `session.console_detach` 離線，斷言與 D01 相同。
#[test]
fn i355_detach_path_same_as_disconnect() {
    let g = gate_rig();
    let h = &g.h;
    let tx0 = h.wal_tx_payloads().len();
    let (t0, a) = start_a(h, 2.0);
    defer_input(h, &g.console, t0, H_LINE);
    advance_to(h, t0 + 20 * MS);
    let detached = h.request(SessionRequest::ConsoleDetach { client_id: HUMAN.into() });
    assert_eq!(detached.get("ok"), Some(&PyValue::Bool(true)), "{detached:?}");
    assert!(!console_ids(h).iter().any(|id| id == HUMAN), "D06：detach 後 console_list 沒有該 client");
    assert_line_replayed_after_a(h, tx0, t0, &a, HUMAN, "D06");
}

/// D07：以 prune（`console_list` 的 `_prune_stale_consoles_locked`）離線，斷言與 D01 相同（CoreHarness）。
///
/// prune 只回收非 primary 的 console，故以 bridge 哨兵為 primary，使 raw owner console 成為非 primary。
/// CoreHarness 沒有 BC-27 閘門的 TX 回報，B 的等待由 D01 覆蓋；此列斷言離線當下、回放的位元組與 source。
#[test]
fn i355_prune_path_same_as_disconnect() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.attach_device();
    let mut opened = h.opened_bridge(REAL_PATH);
    opened.sentinel = Some(PtyInfo {
        token: 900,
        slave_path: "/dev/pts/900".into(),
        client_id: "sentinel0001".into(),
    });
    h.feed(ControlEvent::BridgeOpened { epoch_hint: 0, result: Ok(opened) });
    let (epoch, fsm_gen) = (h.epoch(), h.core.generations().fsm_gen);
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(h.core.state(), SessionState::Ready);
    h.attach_pty_console("c1", false);
    assert_eq!(h.core.human_console().primary_client_id.as_deref(), Some("sentinel0001"));
    assert_eq!(
        h.core.human_console().ownership.interactive_owner.as_deref(),
        Some("human:c1"),
        "非 primary 的 c1 為 raw owner"
    );
    let a = h.start_foreground_command("sleep 1");
    let fx = h.input("c1", H_LINE);
    assert!(human_txs(&fx).is_empty(), "A 執行中不得送出");
    assert_eq!(h.deferred_len("c1"), H_LINE.len());
    h.clock.advance(Duration::from_millis(2100));
    let (list, fx) = h.rpc_full(SessionRequest::ConsoleList);
    let list = list.expect("console_list");
    let Some(PyValue::List(rows)) = list.get("consoles") else {
        panic!("consoles：{list:?}");
    };
    assert!(
        !rows.iter().any(|row| matches!(row, PyValue::Dict(d)
            if d.get("client_id").and_then(PyValue::as_str) == Some("c1"))),
        "D07：prune 後 console_list 沒有 c1：{list:?}"
    );
    assert!(fx.iter().any(|e| matches!(e, Effect::ConsoleClose { client_id } if client_id == "c1")));
    assert!(!h.core.human_console().consoles.contains_key("c1"));
    assert_harness_no_record(&h, "c1", "D07：prune 之後");
    let fx = finish_op(&mut h, a.op_id);
    assert_eq!(
        human_txs(&fx),
        vec![(TxClass::HumanReplay, "human:c1".to_string(), H_LINE.to_vec())],
        "D07：A 完成後照樣回放孤兒完整行"
    );
    let order = h.tx_order();
    assert_eq!(
        order,
        vec![
            (TxClass::Command, b"sleep 1\n".to_vec()),
            (TxClass::HumanReplay, H_LINE.to_vec()),
        ],
        "D07：TX 順序"
    );
    assert_harness_no_record(&h, "c1", "D07：結束時");
}

/// D08：lane 有 backlog、deferred 同時有 `echo H\r` 時離線（既有的延後移除）：每段位元組恰好送出一次，backlog 在前
/// （CoreHarness；deferred 內容以 `seed_deferred` 放入，因 lane 忙碌時同 client 的新輸入一律排進 backlog）。
#[test]
fn i355_lane_backlog_and_deferred_sent_once() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    h.set_auto_complete_human_tx(false);
    h.input("c1", b"echo F\r"); // 在途、不結算
    h.input("c1", b"echo B\r"); // backlog
    let a = h.start_foreground_command("sleep 1");
    h.seed_deferred("c1", H_LINE);
    assert_eq!(h.deferred_len("c1"), H_LINE.len());
    h.disconnect("c1");
    assert_harness_no_record(&h, "c1", "D08：離線之後");
    finish_op(&mut h, a.op_id);
    // 依序結算在途 TX（FIFO 與 human_tx 發出順序一致），直到 lane 清空。
    let mut settled = 0;
    while settled < h.human_tx().len() {
        let (_, _, payload) = h.human_tx()[settled].clone();
        h.complete_human_tx(TxOutcome::Completed(payload.len()), None);
        settled += 1;
    }
    let order = h.tx_order();
    for payload in [b"echo F\r".as_slice(), b"echo B\r", H_LINE] {
        assert_eq!(count_tx(&order, payload), 1, "D08：{:?} 恰好送出一次：{order:?}", String::from_utf8_lossy(payload));
    }
    let pos = |p: &[u8]| order.iter().position(|(_, x)| x.as_slice() == p).unwrap();
    assert!(pos(b"echo B\r") < pos(H_LINE), "D08：backlog 在前：{order:?}");
    assert!(!h.core.human_console().consoles.contains_key("c1"), "D08：lane 清空後完成移除");
    assert_harness_no_record(&h, "c1", "D08：結束時");
}

// ---------------------------------------------------------------------------
// 情況表二
// ---------------------------------------------------------------------------

/// D09：同 D01，td+1 ms 由新的 client 連線並輸入 `echo N\r`（也進 deferred）；回放依序為 H、N，source 為各自 client。
///
/// 新 client 以 TCP（stream）console 連入：原 client 的 human lease 在 peer grace 內仍在，此時 attach 的 PTY console
/// 不是 raw owner、輸入走 line 路徑；stream console 依 `on_stream_accept` 成為 suspended owner，輸入進 deferred。
#[test]
fn i355_reconnect_preserves_arrival_order() {
    let g = gate_rig();
    let h = &g.h;
    let tx0 = h.wal_tx_payloads().len();
    let (t0, a) = start_a(h, 2.0);
    defer_input(h, &g.console, t0, H_LINE);
    hangup_at(h, &g.console, HUMAN, t0 + 20 * MS);
    advance_to(h, t0 + 21 * MS);
    const NEW_LIFETIME: u64 = 100;
    h.send_control(ControlEvent::ConsoleConnected {
        client_id: NEW_HUMAN.into(),
        client_lifetime: NEW_LIFETIME,
        label: "127.0.0.1:50100".into(),
        vtty: "127.0.0.1:50100".into(),
        kind: ConsoleTransportKind::TcpTelnet,
        close_gen: 0,
    });
    h.wait_for("新 client 已登記", |h| console_ids(h).iter().any(|id| id == NEW_HUMAN));
    let tx_before = h.wal_tx_payloads().len();
    h.data_sender()
        .send(sw_core::mailbox::DataEvent::ConsoleInputBytes {
            client_id: NEW_HUMAN.into(),
            client_lifetime: NEW_LIFETIME,
            input_epoch: h.fence.with(|f| f.input_epoch),
            bytes: b"echo N\r".to_vec(),
        })
        .expect("data lane 可送");
    h.wait_for("新 client 的輸入已處理", |h| h.data_backlog() == 0);
    let _ = h.get_state();
    assert_eq!(h.wal_tx_payloads().len(), tx_before, "D09：A 執行中新 client 的輸入也進 deferred");
    assert_eq!(h.clock.mono_ns(), t0 + 21 * MS);
    assert_actor_no_record(h, HUMAN, "D09：td 之後");
    finish_a(h, &a, t0 + SEC);
    wait_replay_tx(h, b"echo N\r");
    assert_eq!(
        tx_since(h, tx0),
        vec![b"sleep 1\n".to_vec(), H_LINE.to_vec(), b"echo N\r".to_vec()],
        "D09：回放依首次插入順序"
    );
    assert_sent_once(h, H_LINE, HUMAN, "D09");
    assert_sent_once(h, b"echo N\r", NEW_HUMAN, "D09");
    assert_actor_no_record(h, HUMAN, "D09：結束時");
    assert_actor_no_record(h, NEW_HUMAN, "D09：結束時");
}

/// D10：deferred 含密碼分段與一般分段，離線後送出（機密分段恰送出一次）；板子回顯密碼與一般輸出後，WAL、mirror、
/// 觀察 console 與 agent log 都只有等長遮罩，沒有明文；另一格密碼分段為殘片時，丟棄紀錄只有 bytes。
#[test]
fn i355_orphan_secret_masked() {
    const SECRET: &[u8] = b"s3cr3tPW";
    // 完整行：`s3cr3tPW\r` 為密碼分段、`echo P\r` 為一般分段（同一次輸入）。
    {
        let log_tmp = tempfile::tempdir().expect("agent log 目錄");
        let log_dir = log_tmp.path().join("logs").to_string_lossy().into_owned();
        let profile = PASSWORD_PROFILE.replace("    timeout_s: 2.0\n", &format!("    timeout_s: 2.0\n    log_dir: {log_dir}\n"));
        // 觀察 console 須收到 reader 經 hub 扇出的 RX，改用內建 hub 的受控時鐘測試台（GateRig 的 hub 未接 reader）。
        let rig = ActorRig::new_with_hub_controlled_clock(&profile);
        rig.rx.set_line_quiet_override_for_test(None);
        let rig = rig.ready_with_prompt(READY_PROMPT.as_bytes());
        let h = &rig;
        let human = h.attach_pty_console(HUMAN);
        let observer = h.attach_pty_console(OBSERVER);
        let start = h.request(SessionRequest::LogStart);
        assert_eq!(start.get("ok"), Some(&PyValue::Bool(true)), "D10：agent log capture 啟動：{start:?}");
        let log_path = start
            .get("log_path")
            .and_then(PyValue::as_str)
            .expect("log_start 應回 log_path")
            .to_string();
        let (t0, a) = start_a(h, 2.0);
        advance_to(h, t0 + 5 * MS);
        h.inject_rx_reader_processed(b"Password: ");
        let mut input = SECRET.to_vec();
        input.extend_from_slice(b"\recho P\r");
        defer_input(h, &human, t0, &input);
        hangup_at(h, &human, HUMAN, t0 + 20 * MS);
        assert_actor_no_record(h, HUMAN, "D10：完整行離線後");
        finish_a(h, &a, t0 + SEC);
        h.wait_for("一般分段回放寫出", |h| {
            human_tx_rows(h).iter().any(|r| row_payload(r).ends_with(b"echo P\r"))
        });
        h.wait_for("human TX 回報完成", |h| h.rx.human_in_flight_for_test() == 0);
        // 板子回顯密碼（明文）與一般輸出；等 RX 已處理且 human 行結案（明確事件）。issue 415（BC-27）：prompt 之後
        // 靜置滿 Q 才結清，時鐘推進 Q。
        let mut echo = SECRET.to_vec();
        echo.extend_from_slice(b"\r\nroot@t:/# echo P\r\nP\r\nroot@t:/# ");
        let tp = h.clock.mono_ns();
        h.inject_rx_reader_processed(&echo);
        advance_to(h, tp + sw_core::line_quiet::quiet_ns(115_200, 8, false, 1));
        h.wait_for("human 行結案", |h| !h.rx.human_tx_state().pending_human);
        h.wait_for("觀察 console 已收到回顯", |_| observer.written().ends_with(b"P\r\nroot@t:/# "));
        let _ = h.get_state();
        let stop = h.request(SessionRequest::LogStop);
        assert_eq!(stop.get("ok"), Some(&PyValue::Bool(true)), "D10：agent log capture 停止：{stop:?}");
        let rows = human_tx_rows(h);
        let wal_text: String = h
            .wal_all_rows()
            .iter()
            .map(|row| format!("{row:?}") + &String::from_utf8_lossy(&row_payload(row)))
            .collect();
        let mirror = String::from_utf8_lossy(&h.wal_mirror_bytes()).into_owned();
        let shown = String::from_utf8_lossy(&observer.written()).into_owned();
        let agent_log = String::from_utf8_lossy(&std::fs::read(&log_path).expect("agent log 檔")).into_owned();
        let secret_text = String::from_utf8_lossy(SECRET).to_string();
        let mask = "*".repeat(SECRET.len());
        // 機密分段成功送出恰一次（UART 實際寫出；WAL 不記其 TX payload，只留一筆 secret_tx META）。
        let uart = h.dev.tx_since(0);
        let mut secret_line = SECRET.to_vec();
        secret_line.push(b'\r');
        let count = |hay: &[u8], needle: &[u8]| hay.windows(needle.len()).filter(|w| *w == needle).count();
        assert_eq!(count(&uart, &secret_line), 1, "D10：機密分段恰好送出一次");
        assert_eq!(count(&uart, b"echo P\r"), 1, "D10：一般分段恰好送出一次");
        assert!(
            uart.windows(secret_line.len()).position(|w| w == secret_line.as_slice())
                < uart.windows(7).position(|w| w == b"echo P\r"),
            "D10：依原輸入順序送出"
        );
        let secret_metas: Vec<PyDict> = h
            .wal_meta_events()
            .into_iter()
            .filter(|m| m.get("event").and_then(PyValue::as_str) == Some("secret_tx"))
            .collect();
        assert_eq!(secret_metas.len(), 1, "D10：機密分段恰一筆 secret_tx META：{secret_metas:?}");
        assert_sent_once(h, b"echo P\r", HUMAN, "D10：一般分段");
        assert!(
            rows.iter().all(|r| !String::from_utf8_lossy(&row_payload(r)).contains(&secret_text)),
            "D10：WAL TX payload 不得含明文"
        );
        assert!(!wal_text.contains(&secret_text), "D10：WAL 不得含明文");
        assert!(wal_text.contains(&mask), "D10：WAL RX 應有等長遮罩");
        for (name, text) in [("mirror", &mirror), ("console", &shown), ("agent log", &agent_log)] {
            assert!(!text.contains(&secret_text), "D10：{name} 不得含明文：{text:?}");
            assert!(text.contains(&mask), "D10：{name} 應有等長遮罩：{text:?}");
            assert!(text.contains("echo P"), "D10：{name} 照常出現一般分段：{text:?}");
        }
        assert_actor_no_record(h, HUMAN, "D10：完整行送出後");
    }
    // 殘片：密碼分段沒有終止符。
    {
        let g = gate_rig_on(ready_rig(PASSWORD_PROFILE));
        let h = &g.h;
        let (t0, _a) = start_a(h, 2.0);
        advance_to(h, t0 + 5 * MS);
        h.inject_rx_reader_processed(b"Password: ");
        defer_input(h, &g.console, t0, SECRET);
        hangup_at(h, &g.console, HUMAN, t0 + 20 * MS);
        assert_actor_drop(h, HUMAN, "client_gone_fragment", SECRET.len(), SECRET, "D10：密碼殘片");
    }
}

/// D11：deferred 超過上限時與現況相同：整段清空並記一次溢位 WARNING，之後離線沒有孤兒紀錄、沒有 human TX。
#[test]
fn i355_overflow_unchanged() {
    let g = gate_rig();
    let h = &g.h;
    let tx0 = h.wal_tx_payloads().len();
    let (t0, a) = start_a(h, 2.0);
    defer_input(h, &g.console, t0, &vec![b'z'; DEFERRED_INPUT_MAX_BYTES]);
    let overflow = |h: &ActorRig| {
        h.stderr_lines()
            .iter()
            .filter(|line| line.contains("deferred input 超過 262144 bytes") && line.contains(HUMAN))
            .count()
    };
    assert_eq!(overflow(h), 0, "D11：剛好等於上限時不溢位");
    defer_input(h, &g.console, t0, b"\r");
    // 溢位 WARNING 可能晚於 defer_input 的屏障（hub 分批交付大量輸入）；等明確事件後再斷言恰一次。
    h.wait_for("溢位 WARNING 已寫出", |h| overflow(h) > 0);
    let _ = h.get_state();
    assert_eq!(overflow(h), 1, "D11：超過上限整段清空並記一次 WARNING");
    hangup_at(h, &g.console, HUMAN, t0 + 20 * MS);
    let _ = h.get_state();
    assert!(rejections(h, HUMAN).is_empty(), "D11：溢位清空後沒有孤兒紀錄");
    finish_a(h, &a, t0 + SEC);
    advance_to(h, t0 + 3 * SEC);
    assert_eq!(tx_since(h, tx0), vec![b"sleep 1\n".to_vec()], "D11：沒有 human TX");
    assert_eq!(overflow(h), 1, "D11：溢位 WARNING 恰一筆");
    let warns = warns_for(&h.stderr_lines(), HUMAN);
    assert_eq!(warns.len(), 1, "D11：只有溢位 WARNING：{warns:?}");
}

/// D12：孤兒完整行 `vi x\r` 送出後板子不回 prompt：之後的 agent 命令等待，replay TX 後 10 秒回 SESSION_BUSY。
#[test]
fn i355_orphan_line_opens_gate_until_expiry() {
    let g = gate_rig();
    let h = &g.h;
    let (t0, a) = start_a(h, 2.0);
    defer_input(h, &g.console, t0, b"vi x\r");
    hangup_at(h, &g.console, HUMAN, t0 + 20 * MS);
    finish_a(h, &a, t0 + SEC);
    wait_replay_tx(h, b"vi x\r");
    assert_sent_once(h, b"vi x\r", HUMAN, "D12");
    // replay TX 的實際時刻取 WAL TX 列的 mono_ts_ns：A 的 prompt 可能在 finish_a 推進 900 ms 之前就已判定完成，
    // 回放因此早於推進後的時鐘寫出，不能以推進後的時鐘當作 replay TX 時刻。
    let t_replay = tx_rows_of(h, b"vi x\r")[0]
        .get("mono_ts_ns")
        .and_then(PyValue::as_i64)
        .expect("TX 列應有 mono_ts_ns") as u64;
    assert!(t_replay <= h.clock.mono_ns(), "D12：replay TX 不晚於目前時鐘");
    let b = submit(h, "printf X");
    advance_to(h, (t_replay + MS).max(h.clock.mono_ns()));
    h.inject_rx_reader_processed(b"vi x\r\n");
    let w = W.as_nanos() as u64;
    advance_to(h, t_replay + w - 1);
    assert_waiting(h, &b, "D12：replay TX 後 10 s−1 ns");
    advance_to(h, t_replay + w);
    assert_busy(h, &b, "D12：replay TX 後 10 s", t_replay + w);
}

/// D13：`echo H\recho HA`：離線當下只丟棄 7 位元組殘片；A 完成後只送出 `echo H\r`。
#[test]
fn i355_mixed_lines_and_fragment() {
    let g = gate_rig();
    let h = &g.h;
    let tx0 = h.wal_tx_payloads().len();
    let (t0, a) = start_a(h, 2.0);
    defer_input(h, &g.console, t0, b"echo H\recho HA");
    hangup_at(h, &g.console, HUMAN, t0 + 20 * MS);
    assert_actor_drop(h, HUMAN, "client_gone_fragment", 7, b"echo HA", "D13：td 當下");
    finish_a(h, &a, t0 + SEC);
    wait_replay_tx(h, H_LINE);
    advance_to(h, t0 + 3 * SEC);
    assert_eq!(tx_since(h, tx0), vec![b"sleep 1\n".to_vec(), H_LINE.to_vec()], "D13：只送出完整行");
    assert_sent_once(h, H_LINE, HUMAN, "D13");
    assert_actor_drop(h, HUMAN, "client_gone_fragment", 7, b"echo HA", "D13：結束時");
}

/// D14：line-buffer console 在登入 probe 窗口內輸入的整行，離線後照送（CoreHarness）。沒有按 Enter 的半行見
/// `i485_probe_input.rs` 的 `i485_typist_leaving_drops_half_line_with_record`（issue 493）。
#[test]
fn i355_line_console_probe_window_line_kept() {
    for (input, command) in [(b"echo L\r".as_slice(), "echo L"), (b"echo M\n".as_slice(), "echo M")] {
        let what = format!("D14 {command:?}");
        let (mut h, epoch, fsm_gen) = probe_rig(SHELL_PROFILE, &["line"]);
        let fx = h.input("line", input);
        assert!(human_txs(&fx).is_empty(), "{what}：probe 期間不得送出");
        assert_eq!(h.deferred_len("line"), input.len(), "{what}：probe 期間進 deferred");
        h.disconnect("line");
        assert!(!h.core.human_console().consoles.contains_key("line"), "{what}：立即離線");
        assert_harness_no_record(&h, "line", &format!("{what}：離線之後"));
        let finished = h.feed(ControlEvent::LoginFinished {
            epoch,
            fsm_gen,
            result: LoginOutcome::Ready,
            after_rx_seq: None,
        });
        assert_eq!(h.core.state(), SessionState::Ready);
        assert!(
            !finished.iter().any(|e| matches!(e, Effect::HumanTx { tag, .. } if tag.client_id == "line")),
            "{what}：line console 不變成 raw TX"
        );
        let commands: Vec<PyDict> = h
            .reg
            .records_for_test()
            .into_iter()
            .filter(|r| r.get("source").and_then(PyValue::as_str) == Some("human:line"))
            .collect();
        assert_eq!(commands.len(), 1, "{what}：整行照送一次：{commands:?}");
        assert_eq!(commands[0].get("command"), Some(&PyValue::from(command)), "{what}");
        let started: Vec<String> = started_commands(&finished).into_iter().map(|(_, c)| c).collect();
        assert_eq!(started, vec![command.to_string()], "{what}：整行實際開始執行一次");
        assert_harness_no_record(&h, "line", &format!("{what}：結束時"));
    }
}

/// D15：離線後連線世代改變（裝置移除再重連）：孤兒輸入丟棄並記錄，之後沒有 human TX。
/// 實際先觸發的是裝置移除時 drain Phase 1 的 BC-02 失效點，reason 為 `recovery`。
#[test]
fn i355_connection_change_drops_orphan() {
    let g = gate_rig();
    let h = &g.h;
    let (t0, _a) = start_a(h, 2.0);
    defer_input(h, &g.console, t0, H_LINE);
    hangup_at(h, &g.console, HUMAN, t0 + 20 * MS);
    assert_actor_no_record(h, HUMAN, "D15：世代改變之前");
    advance_to(h, t0 + 30 * MS);
    h.send_control(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: DetachReason::Removed,
    });
    h.wait_state("DETACHED");
    assert_actor_drop(h, HUMAN, "recovery", H_LINE.len(), H_LINE, "D15：裝置移除");
    let _ = h.dev.take_tx();
    h.dev.on_tx_reply(b"\n", READY_PROMPT.as_bytes());
    h.send_control(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    h.wait_state("READY");
    advance_to(h, t0 + 5 * SEC);
    assert_eq!(tx_count(h, H_LINE), 0, "D15：孤兒輸入不得送出");
    assert!(human_tx_rows(h).is_empty(), "D15：零 human TX");
    assert_actor_drop(h, HUMAN, "recovery", H_LINE.len(), H_LINE, "D15：結束時");
}

/// D16：回放在送出途中被撤銷並放回前端，期間該 client 離線：之後送出一次，或依 O7 丟棄並記錄一次，不得無聲消失
/// （CoreHarness）。
#[test]
fn i355_restored_replay_of_gone_client_not_lost() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    h.set_auto_complete_human_tx(false);
    let a = h.start_foreground_command("sleep 1");
    h.input("c1", H_LINE);
    let fx = finish_op(&mut h, a.op_id);
    assert_eq!(
        human_txs(&fx),
        vec![(TxClass::HumanReplay, "human:c1".to_string(), H_LINE.to_vec())],
        "A 完成後回放在途"
    );
    h.disconnect("c1");
    assert!(!h.core.human_console().consoles.contains_key("c1"), "D16：立即離線");
    let (adm, _) = h.fg_begin(true);
    let revoked = h.complete_human_tx(TxOutcome::NotSubmitted, Some(FenceReject::ReplayRevoked));
    assert!(human_txs(&revoked).is_empty(), "D16：撤銷期間不得送出");
    let mut later = human_txs(&h.fg_finish(adm));
    if !later.is_empty() {
        let next = h.complete_human_tx(TxOutcome::Completed(H_LINE.len()), None);
        later.extend(human_txs(&next));
    }
    let resent = later
        .iter()
        .filter(|(class, source, payload)| {
            *class == TxClass::HumanReplay && source == "human:c1" && payload.as_slice() == H_LINE
        })
        .count();
    let records = harness_rejections(&h, "c1");
    assert_eq!(
        resent + records.len(),
        1,
        "D16：撤銷後恰好一個結果（送出一次或丟棄記錄一次）：sent={later:?} records={records:?}"
    );
    if resent == 0 {
        let warns = warns_for(&h.warns(), "c1");
        assert_one_drop(&records, &warns, "c1", records[0].get("reason").and_then(PyValue::as_str).unwrap_or(""), H_LINE.len(), H_LINE, "D16");
    } else {
        assert_harness_no_record(&h, "c1", "D16：送出時");
    }
}

/// D17：沒有孤兒輸入時，沒有排計時器、沒有新的紀錄；一般回放的 TX 與 WAL 與現況相同。
#[test]
fn i355_no_orphan_no_timer() {
    let g = gate_rig();
    let h = &g.h;
    let tx0 = h.wal_tx_payloads().len();
    let metas0 = h.wal_meta_events().len();
    let timers0 = h.actor_probe().entries("Timer").len();
    let (t0, a) = start_a(h, 2.0);
    defer_input(h, &g.console, t0, H_LINE);
    finish_a(h, &a, t0 + SEC);
    wait_replay_tx(h, H_LINE);
    let t_replay = h.clock.mono_ns();
    advance_to(h, t_replay + MS);
    h.inject_rx_reader_processed(H_REPLY);
    advance_to(h, t0 + 20 * MS + ORPHAN_AGE + SEC);
    let _ = h.get_state();
    let _ = h.get_state();
    assert_eq!(
        h.actor_probe().entries("Timer").len(),
        timers0,
        "D17：沒有孤兒輸入時不得排任何計時器（越過 30 s 也沒有分派）"
    );
    assert_eq!(tx_since(h, tx0), vec![b"sleep 1\n".to_vec(), H_LINE.to_vec()], "D17：一般回放");
    assert_sent_once(h, H_LINE, HUMAN, "D17");
    assert_actor_no_record(h, HUMAN, "D17");
    let new_metas: Vec<String> = h
        .wal_meta_events()
        .into_iter()
        .skip(metas0)
        .filter_map(|m| m.get("event").and_then(PyValue::as_str).map(str::to_string))
        .collect();
    assert!(
        !new_metas.iter().any(|e| e == REJECTED),
        "D17：不得多寫 {REJECTED}：{new_metas:?}"
    );
    assert!(console_ids(h).iter().any(|id| id == HUMAN), "D17：console 仍在線");
}

// ---------------------------------------------------------------------------
// 審查補測（F1～F5）
// ---------------------------------------------------------------------------

/// D08 的配置（lane 有 backlog、console 紀錄延後移除），deferred 為 `echo H\recho HA`，回傳 A。
fn backlog_rig(deferred: &[u8]) -> (CoreHarness, StartedCmd) {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    h.set_auto_complete_human_tx(false);
    h.input("c1", b"echo F\r"); // 在途、不結算
    h.input("c1", b"echo B\r"); // backlog
    let a = h.start_foreground_command("sleep 1");
    h.seed_deferred("c1", deferred);
    (h, a)
}

/// 依序結算所有在途 human TX，直到 lane 清空。
fn settle_all(h: &mut CoreHarness) {
    let mut settled = 0;
    while settled < h.human_tx().len() {
        let (_, _, payload) = h.human_tx()[settled].clone();
        h.complete_human_tx(TxOutcome::Completed(payload.len()), None);
        settled += 1;
    }
}

/// F1：lane 有 backlog 而延後移除 console 紀錄時，仍在實際離線當下切割：殘片立即丟棄並記錄，完整行在 backlog
/// 之後恰好送出一次。
#[test]
fn i355_lane_backlog_fragment_dropped_at_disconnect() {
    let (mut h, a) = backlog_rig(b"echo H\recho HA");
    h.disconnect("c1");
    let warns = warns_for(&h.warns(), "c1");
    assert_one_drop(&harness_rejections(&h, "c1"), &warns, "c1", "client_gone_fragment", 7, b"echo HA", "F1：離線當下");
    finish_op(&mut h, a.op_id);
    settle_all(&mut h);
    let order = h.tx_order();
    for payload in [b"echo F\r".as_slice(), b"echo B\r", H_LINE] {
        assert_eq!(count_tx(&order, payload), 1, "F1：{:?} 恰好送出一次：{order:?}", String::from_utf8_lossy(payload));
    }
    assert!(
        !order.iter().any(|(_, p)| p.windows(7).any(|w| w == b"echo HA")),
        "F1：殘片不得送出：{order:?}"
    );
    let pos = |p: &[u8]| order.iter().position(|(_, x)| x.as_slice() == p).unwrap();
    assert!(pos(b"echo B\r") < pos(H_LINE), "F1：backlog 在前：{order:?}");
    assert!(!h.core.human_console().consoles.contains_key("c1"), "F1：lane 清空後完成移除");
    let warns = warns_for(&h.warns(), "c1");
    assert_one_drop(&harness_rejections(&h, "c1"), &warns, "c1", "client_gone_fragment", 7, b"echo HA", "F1：結束時");
}

/// F1：延後移除期間的孤兒完整行同樣自實際離線時刻起算 30 秒：td+30 s−1 ns 仍保留，td+30 s 丟棄並記錄
/// `client_gone_expired`，之後不送出。
#[test]
fn i355_lane_backlog_orphan_expires() {
    let (mut h, a) = backlog_rig(H_LINE);
    h.disconnect("c1");
    assert_harness_no_record(&h, "c1", "F1：離線之後");
    h.advance(Duration::from_nanos(ORPHAN_AGE - 1));
    assert_harness_no_record(&h, "c1", "F1：td+30 s−1 ns");
    h.advance(Duration::from_nanos(1));
    let warns = warns_for(&h.warns(), "c1");
    assert_one_drop(&harness_rejections(&h, "c1"), &warns, "c1", "client_gone_expired", H_LINE.len(), H_LINE, "F1：td+30 s");
    finish_op(&mut h, a.op_id);
    settle_all(&mut h);
    let order = h.tx_order();
    assert_eq!(count_tx(&order, H_LINE), 0, "F1：逾時後不得送出：{order:?}");
    assert_eq!(count_tx(&order, b"echo B\r"), 1, "F1：backlog 照送：{order:?}");
    let warns = warns_for(&h.warns(), "c1");
    assert_one_drop(&harness_rejections(&h, "c1"), &warns, "c1", "client_gone_expired", H_LINE.len(), H_LINE, "F1：結束時");
}

/// login probe 窗口：primary（raw owner）＋兩個 line-buffer console，回傳 (harness, epoch, fsm_gen)。
fn probe_rig(profile: &str, lines: &[&str]) -> (CoreHarness, u64, u64) {
    let mut h = CoreHarness::new(profile);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    h.connect_stream_console("primary", ConsoleTransportKind::TcpTelnet);
    for cid in lines {
        h.connect_stream_console(cid, ConsoleTransportKind::TcpTelnet);
    }
    // primary 的 TCP mirror lease 關閉（console 保留），讓 line console 的命令得以實際執行。
    let interactive_id = h.core.active_lease().expect("TCP raw owner mirror lease").interactive_id.clone();
    let response = h
        .rpc(SessionRequest::InteractiveClose { interactive_id })
        .expect("interactive-close RPC");
    assert_eq!(response.get("ok"), Some(&PyValue::Bool(true)), "{response:?}");
    let (epoch, fsm_gen) = start_login(&h.advance(Duration::from_secs(4))).expect("應開始原橋自動 probe");
    (h, epoch, fsm_gen)
}

fn login_ready(h: &mut CoreHarness, epoch: u64, fsm_gen: u64) -> Vec<Effect> {
    let fx = h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(h.core.state(), SessionState::Ready);
    fx
}

fn human_line_records(h: &CoreHarness, cid: &str) -> Vec<PyDict> {
    h.reg
        .records_for_test()
        .into_iter()
        .filter(|r| r.get("source").and_then(PyValue::as_str) == Some(format!("human:{cid}").as_str()))
        .collect()
}

/// F2：probe 期間在線的 A 先輸入、之後輸入的 B 離線；probe 收尾依首次插入順序：A 的行先於 B 的孤兒行提交。
#[test]
fn i355_probe_orphan_keeps_insertion_order() {
    let (mut h, epoch, fsm_gen) = probe_rig(SHELL_PROFILE, &["la", "lb"]);
    h.input("la", b"echo A\r");
    h.input("lb", b"echo B\r");
    h.disconnect("lb");
    assert!(!h.core.human_console().consoles.contains_key("lb"), "F2：B 立即離線");
    let fx = login_ready(&mut h, epoch, fsm_gen);
    let _ = fx;
    let order: Vec<String> = h
        .reg
        .records_for_test()
        .into_iter()
        .filter_map(|r| r.get("source").and_then(PyValue::as_str).map(str::to_string))
        .filter(|s| s == "human:la" || s == "human:lb")
        .collect();
    assert_eq!(order, vec!["human:la".to_string(), "human:lb".to_string()], "F2：依首次插入順序提交");
    assert_harness_no_record(&h, "lb", "F2");
}

/// F3：line-buffer console 的孤兒整行跨兩個來源分段時，保留各段的 secret 判定：任一段在密碼窗口內收到，整行照
/// secret 處理（line 命令以整行為遮罩單位）；兩段都不在密碼窗口時照一般行。
#[test]
fn i355_orphan_line_secret_across_spans() {
    // (第一段在密碼窗口, 第二段在密碼窗口, 預期遮罩)
    for (first_secret, second_secret, masked) in [(true, false, true), (false, true, true), (false, false, false)] {
        let what = format!("F3 first={first_secret} second={second_secret}");
        let (mut h, epoch, fsm_gen) = probe_rig(PASSWORD_PROFILE, &["line"]);
        let window = |h: &mut CoreHarness, on: bool| {
            h.rx.observe_password_prompt_bytes(if on { b"Password: ".as_slice() } else { b"\r\n" });
        };
        window(&mut h, first_secret);
        h.input("line", b"s3cr");
        window(&mut h, false);
        window(&mut h, second_secret);
        h.input("line", b"etPW\r");
        window(&mut h, false);
        h.disconnect("line");
        assert_harness_no_record(&h, "line", &format!("{what}：離線之後"));
        let fx = login_ready(&mut h, epoch, fsm_gen);
        let commands: Vec<_> = fx
            .iter()
            .filter_map(|e| match e {
                Effect::StartOp { spec: sw_core::op_runner::OpSpec::Command(c), .. }
                    if c.req.source == "human:line" => Some(c.req.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(commands.len(), 1, "{what}：整行照送一次：{commands:?}");
        assert_eq!(commands[0].command, "s3cretPW", "{what}");
        let secret = commands[0].secret_tx.as_ref().is_some_and(|s| s.window_active_for_test());
        assert_eq!(secret, masked, "{what}：secret 判定");
        assert_eq!(human_line_records(&h, "line").len(), 1, "{what}");
        assert_harness_no_record(&h, "line", &format!("{what}：結束時"));
    }
}

/// F4：孤兒回放已交給 lane（第一筆在途、孤兒排在 backlog）時遇到 BC-02 失效點（boot banner）：backlog 中的孤兒
/// 未送出，照該 reason 恰記錄一次；在途的孤兒若因失效未送出，結算時同樣恰記錄一次。
#[test]
fn i355_lane_orphan_invalidated_recorded() {
    // backlog 中的孤兒回放。
    {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        h.attach_pty_console("c1", true);
        h.set_auto_complete_human_tx(false);
        h.input("c1", b"echo F\r"); // 在途、不結算
        let a = h.start_foreground_command("sleep 1");
        h.seed_deferred("c1", H_LINE);
        h.disconnect("c1");
        assert_harness_no_record(&h, "c1", "F4 backlog：離線之後");
        finish_op(&mut h, a.op_id);
        assert_eq!(h.human_tx().len(), 1, "F4 backlog：孤兒回放排在在途的 F 之後");
        h.rx(BANNER);
        let warns = warns_for(&h.warns(), "c1");
        assert_one_drop(&harness_rejections(&h, "c1"), &warns, "c1", "boot_banner", H_LINE.len(), H_LINE, "F4 backlog");
        settle_all(&mut h);
        assert_eq!(count_tx(&h.tx_order(), H_LINE), 0, "F4 backlog：不得送出");
        let warns = warns_for(&h.warns(), "c1");
        assert_one_drop(&harness_rejections(&h, "c1"), &warns, "c1", "boot_banner", H_LINE.len(), H_LINE, "F4 backlog：結束時");
    }
    // 在途的孤兒回放：失效後回報未送出。
    {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        h.attach_pty_console("c1", true);
        h.set_auto_complete_human_tx(false);
        let a = h.start_foreground_command("sleep 1");
        h.input("c1", H_LINE);
        assert_eq!(h.deferred_len("c1"), H_LINE.len());
        h.disconnect("c1");
        let fx = finish_op(&mut h, a.op_id);
        assert_eq!(human_txs(&fx).len(), 1, "孤兒回放在途");
        h.rx(BANNER);
        assert_harness_no_record(&h, "c1", "F4 在途：結算之前");
        h.complete_human_tx(TxOutcome::NotSubmitted, Some(FenceReject::InputStale));
        let warns = warns_for(&h.warns(), "c1");
        assert_one_drop(&harness_rejections(&h, "c1"), &warns, "c1", "boot_banner", H_LINE.len(), H_LINE, "F4 在途");
        assert_eq!(count_tx(&h.tx_order(), H_LINE), 1, "F4 在途：只有那一次未送出的嘗試");
    }
}

/// F5：line-buffer console 的孤兒整行超過 line 上限（未超過 deferred 上限）時，line editor 整行丟棄：照 O5 恰記錄
/// 一次（`line_overflow`），不送出；剛好等於 line 上限但超過命令上限者被 arbiter 拒絕，同樣恰記錄一次
/// （`line_rejected`）。
#[test]
fn i355_orphan_line_overflow_recorded() {
    use sw_proto::constants::CONSOLE_LINE_BUFFER_MAX;
    for (len, reason) in [(CONSOLE_LINE_BUFFER_MAX + 1, "line_overflow"), (CONSOLE_LINE_BUFFER_MAX, "line_rejected")] {
        let what = format!("F5 len={len}");
        let (mut h, epoch, fsm_gen) = probe_rig(SHELL_PROFILE, &["line"]);
        let mut input = vec![b'a'; len];
        input.push(b'\r');
        assert!(input.len() <= DEFERRED_INPUT_MAX_BYTES);
        h.input("line", &input);
        assert_eq!(h.deferred_len("line"), input.len(), "{what}：進 deferred");
        h.disconnect("line");
        assert_harness_no_record(&h, "line", &format!("{what}：離線之後"));
        login_ready(&mut h, epoch, fsm_gen);
        let admitted: Vec<PyDict> = human_line_records(&h, "line")
            .into_iter()
            .filter(|r| r.get("error_code").is_none_or(|c| matches!(c, PyValue::Null)))
            .collect();
        assert!(admitted.is_empty(), "{what}：不得送出：{admitted:?}");
        let warns = warns_for(&h.warns(), "line");
        assert_one_drop(&harness_rejections(&h, "line"), &warns, "line", reason, input.len(), &input, &what);
    }
}

// ---------------------------------------------------------------------------
// 第二輪審查補測（G1、G2）
// ---------------------------------------------------------------------------

/// G1：回放先出列成為在途（client 仍在線、沒有 backlog），client 才離線，接著遇到 BC-02 失效點（boot banner），
/// 在途那筆回報 `NotSubmitted`／`InputStale`：照實際失效 reason（boot_banner）恰記錄一次 WARNING 與 META，
/// 沒有成功送出的 human TX。
#[test]
fn i355_inflight_replay_then_disconnect_invalidated() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.attach_pty_console("c1", true);
    h.set_auto_complete_human_tx(false);
    let a = h.start_foreground_command("sleep 1");
    h.input("c1", H_LINE);
    assert_eq!(h.deferred_len("c1"), H_LINE.len(), "G1：進 deferred");
    let fx = finish_op(&mut h, a.op_id);
    assert_eq!(
        human_txs(&fx),
        vec![(TxClass::HumanReplay, "human:c1".to_string(), H_LINE.to_vec())],
        "G1：回放在途（client 仍在線）"
    );
    h.disconnect("c1");
    assert!(!h.core.human_console().consoles.contains_key("c1"), "G1：立即離線");
    assert_harness_no_record(&h, "c1", "G1：離線之後");
    h.rx(BANNER);
    assert_harness_no_record(&h, "c1", "G1：結算之前");
    let settled = h.complete_human_tx(TxOutcome::NotSubmitted, Some(FenceReject::InputStale));
    assert!(human_txs(&settled).is_empty(), "G1：結算後不得重送");
    let warns = warns_for(&h.warns(), "c1");
    assert_one_drop(&harness_rejections(&h, "c1"), &warns, "c1", "boot_banner", H_LINE.len(), H_LINE, "G1");
    assert!(
        !h.warns().iter().any(|w| w.contains("client_id=c1") && w.contains("stale_epoch")),
        "G1：不得改記 stale_epoch：{:?}",
        h.warns()
    );
    assert_eq!(count_tx(&h.tx_order(), H_LINE), 1, "G1：只有那一次未送出的嘗試");
}

/// G2：回放已出列但尚未寫入，client 離線後因 ReplayRevoked 回報 `NotSubmitted` 而放回前端：放回時照 O2 切割，
/// 殘片以 `client_gone_fragment` 恰記錄一次並丟棄，完整行（若有）在下一個 replay 點恰好送出一次。
#[test]
fn i355_restored_replay_of_gone_client_fragment_split() {
    const FRAGMENT: &[u8] = b"echo HA";
    for (input, kept) in [(FRAGMENT.to_vec(), None), ([H_LINE, FRAGMENT].concat(), Some(H_LINE))] {
        let what = format!("G2 input={:?}", String::from_utf8_lossy(&input));
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        h.attach_pty_console("c1", true);
        h.set_auto_complete_human_tx(false);
        let a = h.start_foreground_command("sleep 1");
        h.input("c1", &input);
        assert_eq!(h.deferred_len("c1"), input.len(), "{what}：進 deferred");
        let fx = finish_op(&mut h, a.op_id);
        assert_eq!(
            human_txs(&fx),
            vec![(TxClass::HumanReplay, "human:c1".to_string(), input.clone())],
            "{what}：回放在途（client 仍在線，尚未切割）"
        );
        h.disconnect("c1");
        assert_harness_no_record(&h, "c1", &format!("{what}：離線之後"));
        let (adm, _) = h.fg_begin(true);
        let revoked = h.complete_human_tx(TxOutcome::NotSubmitted, Some(FenceReject::ReplayRevoked));
        assert!(human_txs(&revoked).is_empty(), "{what}：撤銷期間不得送出");
        let warns = warns_for(&h.warns(), "c1");
        assert_one_drop(
            &harness_rejections(&h, "c1"),
            &warns,
            "c1",
            "client_gone_fragment",
            FRAGMENT.len(),
            FRAGMENT,
            &format!("{what}：放回當下"),
        );
        let mut later = human_txs(&h.fg_finish(adm));
        if !later.is_empty() {
            let (_, _, payload) = later[0].clone();
            later.extend(human_txs(&h.complete_human_tx(TxOutcome::Completed(payload.len()), None)));
        }
        let sent: Vec<Vec<u8>> = later.iter().map(|(_, _, p)| p.clone()).collect();
        match kept {
            Some(line) => {
                assert_eq!(sent, vec![line.to_vec()], "{what}：只送出完整行，且恰好一次");
                assert_eq!(later[0].0, TxClass::HumanReplay, "{what}");
                assert_eq!(later[0].1, "human:c1", "{what}：source 為原 client");
            }
            None => assert!(sent.is_empty(), "{what}：純殘片不得送出：{sent:?}"),
        }
        assert!(
            !h.tx_order()
                .iter()
                .skip(2) // A 的命令與放回前那一次未送出的嘗試
                .any(|(_, p)| p.windows(FRAGMENT.len()).any(|w| w == FRAGMENT)),
            "{what}：殘片不得在放回後送出：{:?}",
            h.tx_order()
        );
        let warns = warns_for(&h.warns(), "c1");
        assert_one_drop(
            &harness_rejections(&h, "c1"),
            &warns,
            "c1",
            "client_gone_fragment",
            FRAGMENT.len(),
            FRAGMENT,
            &format!("{what}：結束時"),
        );
    }
}

// ---------------------------------------------------------------------------
// O10：已交給命令佇列、尚未開始的孤兒整行（CoreHarness）
// ---------------------------------------------------------------------------

/// 第一行執行 5 秒，第二行排隊。
const QUEUED_INPUT: &[u8] = b"sleep 5\recho B\r";
const QUEUED_LINE: &[u8] = b"echo B\r";
/// probe 在離線後 29 秒完成。
const PROBE_DONE: u64 = 29 * SEC;

/// 效果中開始執行的 line 命令（op_id，命令文字）。
fn started_commands(effects: &[Effect]) -> Vec<(OpId, String)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::StartOp { grant, spec: OpSpec::Command(c) } => Some((grant.op_id, c.req.command.clone())),
            _ => None,
        })
        .collect()
}

/// `cid` 送出、文字為 `command` 的命令紀錄（恰一筆）。
fn line_record(h: &CoreHarness, cid: &str, command: &str) -> PyDict {
    let mut records: Vec<PyDict> = human_line_records(h, cid)
        .into_iter()
        .filter(|r| r.get("command").and_then(PyValue::as_str) == Some(command))
        .collect();
    assert_eq!(records.len(), 1, "{cid} 的 {command:?} 恰一筆紀錄：{records:?}");
    records.remove(0)
}

struct QueuedRig {
    h: CoreHarness,
    /// console 離線（或對照組的同一時刻）。
    td: u64,
    /// 第一行 `sleep 5` 的 op。
    first: OpId,
    /// 第二行 `echo B` 的 cmd_id。
    second: String,
}

/// line-buffer console 在登入 probe 期間送出 `sleep 5\recho B\r`（`offline` 時隨即離線），29 秒後 probe 完成：
/// 第一行開始執行，第二行排隊（accepted、`started_at` 為 null）。
fn queued_rig(offline: bool) -> QueuedRig {
    let (mut h, epoch, fsm_gen) = probe_rig(SHELL_PROFILE, &["line"]);
    h.input("line", QUEUED_INPUT);
    assert_eq!(h.deferred_len("line"), QUEUED_INPUT.len(), "O10：probe 期間進 deferred");
    let td = h.clock.mono_ns();
    if offline {
        h.disconnect("line");
        assert!(!h.core.human_console().consoles.contains_key("line"), "O10：立即離線");
    }
    h.advance(Duration::from_nanos(PROBE_DONE));
    let fx = login_ready(&mut h, epoch, fsm_gen);
    let started = started_commands(&fx);
    assert_eq!(started.len(), 1, "O10：只有第一行開始：{started:?}");
    assert_eq!(started[0].1, "sleep 5");
    let record = line_record(&h, "line", "echo B");
    assert_eq!(record.get("status"), Some(&PyValue::from("accepted")), "O10：第二行排隊：{record:?}");
    assert!(is_null(record.get("started_at")), "O10：第二行尚未開始：{record:?}");
    assert_harness_no_record(&h, "line", "O10：排隊當下");
    let second = record.get("cmd_id").and_then(PyValue::as_str).unwrap().to_string();
    QueuedRig { h, td, first: started[0].0, second }
}

/// 排隊的第二行被丟棄：恰一筆 WARNING 與 META、零執行；`error_code` 為 `None` 表示紀錄應為 canceled。
fn assert_queued_dropped(rig: &QueuedRig, reason: &str, error_code: Option<&str>, what: &str) {
    let h = &rig.h;
    let warns = warns_for(&h.warns(), "line");
    assert_one_drop(&harness_rejections(h, "line"), &warns, "line", reason, QUEUED_LINE.len(), QUEUED_LINE, what);
    let record = h.reg.get(&rig.second).expect("第二行的命令紀錄");
    let status = if error_code.is_some() { "error" } else { "canceled" };
    assert_eq!(record.get("status"), Some(&PyValue::from(status)), "{what}：{record:?}");
    assert_eq!(record.get("error_code").and_then(PyValue::as_str), error_code, "{what}：{record:?}");
    assert!(!is_null(record.get("done_at")), "{what}：{record:?}");
    assert_eq!(count_tx(&h.tx_order(), b"echo B\n"), 0, "{what}：零執行：{:?}", h.tx_order());
}

/// 第一行（若仍在執行）完成，再越過 35 秒；回傳期間開始執行的命令文字。
fn drain_first(rig: &mut QueuedRig) -> Vec<String> {
    let mut fx = Vec::new();
    if rig.h.core.generations().conn_epoch.is_some() {
        fx.extend(finish_op(&mut rig.h, rig.first));
    }
    fx.extend(rig.h.advance(Duration::from_secs(35)));
    started_commands(&fx).into_iter().map(|(_, c)| c).collect()
}

/// O10（審查反例）：孤兒整行排隊滿離線起 30 秒仍未開始：第 30 秒當下丟棄並恰記一筆 `client_gone_expired`；第 34 秒
/// 第一行完成後沒有 `echo B` 的 StartOp。到期計時器由排隊中的命令維持，丟棄後撤銷。
#[test]
fn i355_queued_orphan_line_expires() {
    let mut rig = queued_rig(true);
    assert_eq!(
        rig.h.core.take_orphan_input_timer_update(),
        Some(Some(rig.td + ORPHAN_AGE)),
        "O10：排隊中的孤兒整行仍有到期計時"
    );
    rig.h.advance(Duration::from_nanos(ORPHAN_AGE - PROBE_DONE - 1));
    assert_harness_no_record(&rig.h, "line", "O10：td+30 s−1 ns");
    assert_eq!(rig.h.reg.get(&rig.second).unwrap().get("status"), Some(&PyValue::from("accepted")));
    rig.h.advance(Duration::from_nanos(1));
    assert_eq!(rig.h.clock.mono_ns(), rig.td + ORPHAN_AGE);
    assert_queued_dropped(&rig, "client_gone_expired", Some("SESSION_BUSY"), "O10：td+30 s");
    assert!(is_null(rig.h.reg.get(&rig.second).unwrap().get("started_at")), "O10：從未開始");
    assert_eq!(rig.h.core.take_orphan_input_timer_update(), Some(None), "O10：丟棄後撤銷計時");
    rig.h.advance(Duration::from_secs(4));
    let started = drain_first(&mut rig);
    assert!(started.is_empty(), "O10：逾時後不得執行：{started:?}");
    assert_queued_dropped(&rig, "client_gone_expired", Some("SESSION_BUSY"), "O10：結束時");
}

/// O10：到期的計時或 Tick 尚未處理、第一行就先完成時，出列啟動前先檢查年齡：過期絕不執行。
#[test]
fn i355_queued_orphan_line_age_checked_at_dequeue() {
    let mut rig = queued_rig(true);
    rig.h.clock.advance(Duration::from_nanos(ORPHAN_AGE - PROBE_DONE));
    let started = started_commands(&finish_op(&mut rig.h, rig.first));
    assert!(started.is_empty(), "O10：過期的整行不得啟動：{started:?}");
    assert_queued_dropped(&rig, "client_gone_expired", Some("SESSION_BUSY"), "O10：出列時");
    assert!(is_null(rig.h.reg.get(&rig.second).unwrap().get("started_at")), "O10：從未開始");
}

/// O10：30 秒前輪到的孤兒整行照常執行；開始之後就是一般 human 命令，越過 30 秒或遇到失效點都沒有孤兒紀錄。
#[test]
fn i355_queued_orphan_line_runs_before_deadline() {
    let mut rig = queued_rig(true);
    rig.h.clock.advance(Duration::from_nanos(ORPHAN_AGE - PROBE_DONE - 1));
    let started = started_commands(&finish_op(&mut rig.h, rig.first));
    assert_eq!(started.len(), 1, "O10：期限前輪到就執行：{started:?}");
    assert_eq!(started[0].1, "echo B");
    assert_eq!(rig.h.core.take_orphan_input_timer_update(), Some(None), "O10：開始後撤銷計時");
    rig.h.advance(Duration::from_secs(1));
    rig.h.rx(BANNER);
    finish_op(&mut rig.h, started[0].0);
    let record = rig.h.reg.get(&rig.second).unwrap();
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "O10：{record:?}");
    assert_eq!(count_tx(&rig.h.tx_order(), b"echo B\n"), 1, "O10：恰執行一次");
    assert_harness_no_record(&rig.h, "line", "O10：開始後沒有孤兒紀錄");
}

/// O10：排隊期間遇到失效點、佇列沖刷、連線世代改變、release、停機：照實際 reason 恰一筆紀錄、零執行；命令紀錄維持
/// 既有的沖刷終態。
#[test]
fn i355_queued_orphan_line_invalidated() {
    type Trigger = fn(&mut QueuedRig);
    let cases: [(&str, Trigger, &str, &str); 7] = [
        ("boot banner", |r| { r.h.rx(BANNER); }, "boot_banner", "FLUSHED_BY_RECOVERY"),
        (
            "救援鍵送出前的失效點",
            |r| {
                let (reply, _keep) = crossbeam_channel::bounded(1);
                let epoch = r.h.epoch();
                r.h.feed(ControlEvent::RecoveryStart { op_id: r.first, epoch, reply });
            },
            "recovery",
            "FLUSHED_BY_RECOVERY",
        ),
        (
            "recovery 沖刷佇列",
            |r| {
                let epoch = r.h.epoch();
                r.h.feed(ControlEvent::OpFinished {
                    op_id: r.first,
                    epoch,
                    outcome: OpOutcome::Recovered { key: "CTRL_C".into(), stdout: String::new(), last_rx_wal_seq: None },
                    after_rx_seq: None,
                });
            },
            "recovery",
            "FLUSHED_BY_RECOVERY",
        ),
        (
            "連線世代改變",
            |r| {
                r.h.feed(ControlEvent::DeviceDetached { by_id: DEVICE_BY_ID.into(), reason: DetachReason::Removed });
            },
            "recovery",
            "FLUSHED_BY_RECOVERY",
        ),
        (
            "release",
            |r| {
                let _ = r.h.rpc_deferred(SessionRequest::Release { source: "agent".into(), reason: PyValue::from("t") });
            },
            "release",
            "FLUSHED_BY_RECOVERY",
        ),
        (
            "停機 gate",
            |r| {
                let (reply, _keep) = crossbeam_channel::bounded(1);
                r.h.feed(ControlEvent::ShutdownGate { reply });
            },
            "recovery",
            "FLUSHED_BY_SHUTDOWN",
        ),
        (
            "停機",
            |r| {
                let (reply, _keep) = crossbeam_channel::bounded(1);
                r.h.feed(ControlEvent::Shutdown { reply });
            },
            "recovery",
            "FLUSHED_BY_SHUTDOWN",
        ),
    ];
    for (name, trigger, reason, code) in cases {
        let what = format!("O10 {name}");
        let mut rig = queued_rig(true);
        trigger(&mut rig);
        assert_queued_dropped(&rig, reason, Some(code), &format!("{what}：當下"));
        assert!(is_null(rig.h.reg.get(&rig.second).unwrap().get("started_at")), "{what}：從未開始");
        let started = drain_first(&mut rig);
        assert!(started.is_empty(), "{what}：不得執行：{started:?}");
        assert_queued_dropped(&rig, reason, Some(code), &format!("{what}：結束時"));
    }
    // 其餘 BC-02 失效點直接呼叫唯一入口 `invalidate_human_input`（測試台不寫入這條路徑的 META，改由效果核對）。
    for reason in [InvalidateReason::QuietRearm, InvalidateReason::Flash] {
        let what = format!("O10 {}", reason.as_str());
        let mut rig = queued_rig(true);
        let metas: Vec<PyDict> = rig
            .h
            .invalidate(reason)
            .into_iter()
            .filter_map(|e| match e {
                Effect::WalMeta { meta, .. } => Some(meta),
                _ => None,
            })
            .collect();
        let warns = warns_for(&rig.h.warns(), "line");
        assert_one_drop(&metas, &warns, "line", reason.as_str(), QUEUED_LINE.len(), QUEUED_LINE, &what);
        let started = drain_first(&mut rig);
        assert!(started.is_empty(), "{what}：不得執行：{started:?}");
        assert_harness_unchanged(&rig, &what);
    }
}

/// 直接失效之後：不再有任何紀錄（META 已由效果核對，WARNING 仍為一筆），命令紀錄為既有的沖刷終態。
fn assert_harness_unchanged(rig: &QueuedRig, what: &str) {
    assert!(harness_rejections(&rig.h, "line").is_empty(), "{what}：不得重複記錄");
    assert_eq!(warns_for(&rig.h.warns(), "line").len(), 1, "{what}：不得重複記錄");
    let record = rig.h.reg.get(&rig.second).unwrap();
    assert_eq!(record.get("error_code"), Some(&PyValue::from("FLUSHED_BY_RECOVERY")), "{what}：{record:?}");
}

/// O10：排隊的孤兒整行被取消，或出列時被 execute-time 檢查拒絕（human lease 占用、第一行逾時後升格的 lease）：同樣
/// 沒有開始，恰記一筆 `line_rejected`；命令紀錄維持既有終態。
#[test]
fn i355_queued_orphan_line_rejected_recorded() {
    {
        let mut rig = queued_rig(true);
        assert_eq!(rig.h.reg.cancel(&rig.second, "wall")["ok"], PyValue::from(true));
        let cmd_id = rig.second.clone();
        rig.h.rpc(SessionRequest::CancelQueued { cmd_id }).unwrap();
        assert_queued_dropped(&rig, "line_rejected", None, "O10 取消：當下");
        assert!(drain_first(&mut rig).is_empty(), "O10 取消：不得執行");
        assert_queued_dropped(&rig, "line_rejected", None, "O10 取消：結束時");
    }
    {
        let mut rig = queued_rig(true);
        let epoch = rig.h.epoch();
        let fx = rig.h.feed(ControlEvent::OpFinished {
            op_id: rig.first,
            epoch,
            outcome: OpOutcome::PromptTimeout { stdout: String::new(), last_rx_wal_seq: None },
            after_rx_seq: None,
        });
        assert!(started_commands(&fx).is_empty(), "O10 lease 升格：不得執行");
        assert_queued_dropped(&rig, "line_rejected", Some("SESSION_INTERACTIVE_BUSY"), "O10 lease 升格");
    }
    // raw owner 的 mirror lease 仍在：整行一出列就被拒，不得無聲消失。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    h.connect_stream_console("primary", ConsoleTransportKind::TcpTelnet);
    h.connect_stream_console("line", ConsoleTransportKind::TcpTelnet);
    let (epoch, fsm_gen) = start_login(&h.advance(Duration::from_secs(4))).expect("應開始原橋自動 probe");
    h.input("line", QUEUED_LINE);
    h.disconnect("line");
    let fx = login_ready(&mut h, epoch, fsm_gen);
    assert!(started_commands(&fx).is_empty(), "O10 mirror lease：不得執行");
    let record = line_record(&h, "line", "echo B");
    assert_eq!(record.get("error_code"), Some(&PyValue::from("SESSION_INTERACTIVE_BUSY")), "{record:?}");
    let warns = warns_for(&h.warns(), "line");
    assert_one_drop(&harness_rejections(&h, "line"), &warns, "line", "line_rejected", QUEUED_LINE.len(), QUEUED_LINE, "O10 mirror lease");
}

/// O10：同一批孤兒整行中，前一行啟動了 reboot 命令（BC-02 失效點）：後面還沒開始的整行照 `reboot_command` 恰記一筆、
/// 零執行；同一 client 與另一個離線 client 都一樣。
#[test]
fn i355_queued_orphan_line_behind_reboot_dropped() {
    for (first_input, dropped_cid) in [(b"reboot\recho B\r".as_slice(), "la"), (b"reboot\r", "lb")] {
        let what = format!("O10 reboot {dropped_cid}");
        let (mut h, epoch, fsm_gen) = probe_rig(SHELL_PROFILE, &["la", "lb"]);
        h.input("la", first_input);
        if dropped_cid == "lb" {
            h.input("lb", QUEUED_LINE);
        }
        h.disconnect("la");
        h.disconnect("lb");
        let fx = login_ready(&mut h, epoch, fsm_gen);
        let started = started_commands(&fx);
        assert_eq!(started.len(), 1, "{what}：{started:?}");
        assert_eq!(started[0].1, "reboot", "{what}");
        let warns = warns_for(&h.warns(), dropped_cid);
        assert_one_drop(&harness_rejections(&h, dropped_cid), &warns, dropped_cid, "reboot_command", QUEUED_LINE.len(), QUEUED_LINE, &what);
        let mut later = finish_op(&mut h, started[0].0);
        later.extend(h.advance(Duration::from_secs(35)));
        assert!(started_commands(&later).is_empty(), "{what}：不得執行");
        assert_eq!(count_tx(&h.tx_order(), b"echo B\n"), 0, "{what}：零執行");
        assert_eq!(harness_rejections(&h, dropped_cid).len(), 1, "{what}：恰一筆");
    }
}

/// O9 守門：在線 console 排隊的整行、離線前就已入列的整行，30 秒後照常執行；沒有計時器、沒有紀錄。
#[test]
fn i355_online_queued_line_unaffected() {
    for disconnect_after_queued in [false, true] {
        let what = format!("O9 disconnect_after_queued={disconnect_after_queued}");
        let mut rig = queued_rig(false);
        if disconnect_after_queued {
            rig.h.disconnect("line");
        }
        rig.h.advance(Duration::from_nanos(ORPHAN_AGE + SEC));
        assert_eq!(rig.h.reg.get(&rig.second).unwrap().get("status"), Some(&PyValue::from("accepted")), "{what}");
        let started = started_commands(&finish_op(&mut rig.h, rig.first));
        assert_eq!(started.len(), 1, "{what}：排隊的整行照常執行：{started:?}");
        assert_eq!(started[0].1, "echo B", "{what}");
        assert_eq!(rig.h.core.take_orphan_input_timer_update(), None, "{what}：從未排計時器");
        assert_harness_no_record(&rig.h, "line", &what);
    }
}

/// O10：READY 再確認 probe 期間，agent lease 在命令出列時才惰性結束而走到回放點：line-buffer 孤兒整行在出列途中交給
/// 命令佇列。命令啟動鎖不可重入，actor 不得卡死；整行留在佇列由同一輪出列處理，恰好一個結果，之後照常可執行命令。
/// 測試台在另一個執行緒建立並逾時判定，回歸時是失敗而不是整套卡住。
/// probe 期間不能開 lease（issue 485），所以在 probe 開始前就開好：先量出 probe 何時開始，讓 lease 在其後 1 秒到期。
#[test]
fn i355_orphan_line_replayed_during_dequeue_no_deadlock() {
    let (done, finished) = crossbeam_channel::bounded(1);
    let worker = std::thread::spawn(move || {
        let rebooted = || {
            let mut h = CoreHarness::new(SHELL_PROFILE);
            h.to_ready();
            h.attach_pty_console("c1", true);
            h.attach_pty_console("line", true);
            h.rx(BANNER);
            h
        };
        let probe_start = |h: &mut CoreHarness| {
            (1..=400)
                .find_map(|step| start_login(&h.advance(Duration::from_millis(500))).map(|run| (step, run)))
                .expect("quiet 結束後應開始 READY 再確認 probe")
        };
        let (steps, _) = probe_start(&mut rebooted());
        let mut h = rebooted();
        let lease = h.rpc(open_req("agent:a", f64::from(steps) * 0.5 + 1.0, "", false)).unwrap();
        assert_eq!(lease.get("soft_preempted"), Some(&PyValue::Bool(true)), "{lease:?}");
        let (started_at, (epoch, fsm_gen)) = probe_start(&mut h);
        assert_eq!(started_at, steps, "lease 不影響 probe 的開始時刻");
        assert_eq!(h.core.state(), SessionState::Ready);
        h.input("line", QUEUED_LINE);
        assert_eq!(h.deferred_len("line"), QUEUED_LINE.len(), "probe 期間進 deferred");
        h.disconnect("line");
        assert_eq!(h.core.active_lease().map(|lease| lease.owner.as_str()), Some("agent:a"), "lease 還沒到期");
        h.clock.advance(Duration::from_millis(1500)); // lease 過期，尚未投遞 Tick
        let mut req = agent_submit("echo T");
        req.trusted_human = true;
        req.source = "human:cli".into();
        let resp = h.rpc(SessionRequest::Submit(req)).unwrap();
        assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
        // 還原後的 human lease（c1）仍在，line console 的整行照既有規則被拒。
        let record = line_record(&h, "line", "echo B");
        assert_eq!(record.get("error_code"), Some(&PyValue::from("SESSION_INTERACTIVE_BUSY")), "{record:?}");
        let warns = warns_for(&h.warns(), "line");
        assert_one_drop(&harness_rejections(&h, "line"), &warns, "line", "line_rejected", QUEUED_LINE.len(), QUEUED_LINE, "O10 重入");
        login_ready(&mut h, epoch, fsm_gen);
        h.start_foreground_command("echo C");
        let _ = done.send(());
    });
    match finished.recv_timeout(Duration::from_secs(30)) {
        Err(crossbeam_channel::RecvTimeoutError::Timeout) => panic!("O10 重入：actor 卡死"),
        _ => worker.join().expect("O10 重入"),
    }
}

// ---------------------------------------------------------------------------
// issue 416：清理程序移除 console 時的 lane 佇列（擴充 BC-28，rulings v053 的 P1～P4）
// ---------------------------------------------------------------------------
//
// console 不是正常斷線，而是由 `session.console_list` 順便清理（prune）或 hub 掃描回收（reap）時，該 client 已收進
// human TX lane、尚未處理的佇列項目比照正常斷線：先結算佇列，再移除 client。每格以同一套配置跑兩次（正常斷線的
// 對照組與清理路徑），斷言兩者的 TX、WARNING 與 `console_input_rejected` META 相同；另斷言絕對結果：每段輸入恰好
// 送出一次，或丟棄並恰記一筆 WARNING 與一筆 META（不含輸入內容）。
//
// 配置（CoreHarness）：bridge 哨兵為 primary（prune 不清 primary）；c1 為 PTY raw owner（attach 時自動開 human
// lease）、peer 不在；先送 `echo F\r`（在途、不結算），之後的輸入排進 lane backlog，再推進 2.1 s（過 grace）。
// - Raw：清理當下 c1 仍是 raw owner（console_list 會清 owner；reap 保護 owner）。佇列結算時照 raw 送出。
// - Line：輸入之後 c1 的 human lease 被關閉而失去 ownership（reap 只清非 owner）。佇列結算時改走 line 路由：
//   完整行交給命令佇列執行，留在 line editor 的半行於移除時丟棄並記錄（`client_gone_fragment`）。
// 「送不出去」：清理之後、佇列結算之前發生 BC-02 失效（recovery）。
// `invalidate`／`begin_stop` 走 harness 的直接呼叫，其 WAL META 不進 `wal_meta_events`；本節一律以每次呼叫回傳的
// 效果統計 META、ConsoleClose 與 StartOp。

const I416_F: &str = "echo F\r";
const I416_FULL: &[&str] = &["echo B\r"];
const I416_HALF: &[&str] = &["echo HA"];
const I416_MULTI: &[&str] = &["echo AB\r", "echo CD\r"];
const I416_BY_ID: &str = "/s/by-id/usb-A";

/// 離線方式；`Disconnect` 為對照組（正常斷線）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cleanup {
    Disconnect,
    ConsoleList,
    Reap,
}

/// 清理當下 c1 的路由（見本節開頭）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Route {
    Raw,
    Line,
}

/// 收集每次呼叫回傳效果的 CoreHarness。
struct I416Rig {
    h: CoreHarness,
    metas: Vec<PyDict>,
    closes: Vec<String>,
    ops: Vec<(OpId, String)>,
    settled: usize,
    /// 清理那一次呼叫送出的 ConsoleClose。
    closes_at_cleanup: Vec<String>,
    /// 清理後 c1 是否仍在 console 紀錄（延後移除中）。
    kept_at_cleanup: bool,
    /// 經 console_list 清理時的回應。
    list_reply: Option<PyDict>,
}

impl I416Rig {
    fn new() -> I416Rig {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.attach_device();
        let mut opened = h.opened_bridge(REAL_PATH);
        opened.sentinel = Some(PtyInfo {
            token: 900,
            slave_path: "/dev/pts/900".into(),
            client_id: "sentinel0001".into(),
        });
        h.feed(ControlEvent::BridgeOpened { epoch_hint: 0, result: Ok(opened) });
        let (epoch, fsm_gen) = (h.epoch(), h.core.generations().fsm_gen);
        h.feed(ControlEvent::LoginFinished {
            epoch,
            fsm_gen,
            result: LoginOutcome::Ready,
            after_rx_seq: None,
        });
        assert_eq!(h.core.state(), SessionState::Ready);
        h.set_auto_complete_human_tx(false);
        I416Rig {
            h,
            metas: Vec::new(),
            closes: Vec::new(),
            ops: Vec::new(),
            settled: 0,
            closes_at_cleanup: Vec::new(),
            kept_at_cleanup: false,
            list_reply: None,
        }
    }

    fn eat(&mut self, fx: Vec<Effect>) -> Vec<Effect> {
        for effect in &fx {
            match effect {
                Effect::WalMeta { meta, .. } if meta.get("event").and_then(PyValue::as_str) == Some(REJECTED) => {
                    self.metas.push(meta.clone());
                }
                Effect::ConsoleClose { client_id } => self.closes.push(client_id.clone()),
                _ => {}
            }
        }
        self.ops.extend(started_commands(&fx));
        fx
    }

    fn owner(&self) -> Option<String> {
        self.h.core.human_console().ownership.interactive_owner.clone()
    }

    /// `cid` 以 raw owner 身分 attach（peer 不在）並送出 `inputs`；第一筆在 lane 空閒時成為在途，其餘排進 backlog。
    /// Line 時之後關閉其 human lease，使其失去 ownership。
    fn owner_with_backlog(&mut self, cid: &str, route: Route, inputs: &[&str]) {
        let token = 100 + self.h.core.human_console().consoles.len() as u64;
        let fx = self.h.rpc_full(SessionRequest::ConsoleAttach {
            label: None,
            pty: Some(PtyInfo {
                token,
                slave_path: format!("/dev/pts/{cid}"),
                client_id: cid.into(),
            }),
        });
        let attach = fx.0.expect("console attach");
        self.eat(fx.1);
        assert_eq!(attach.get("ok"), Some(&PyValue::Bool(true)), "{cid} attach：{attach:?}");
        let fx = self.h.scan(Some(&[]));
        self.eat(fx);
        assert_eq!(self.owner().as_deref(), Some(format!("human:{cid}").as_str()), "{cid} 為 raw owner");
        for bytes in inputs {
            let fx = self.h.input(cid, bytes.as_bytes());
            self.eat(fx);
        }
        if route == Route::Line {
            let id = self.h.core.active_lease().expect("human lease").interactive_id.clone();
            let (closed, fx) = self.h.rpc_full(close_req(&id));
            self.eat(fx);
            assert_eq!(closed.expect("close").get("ok"), Some(&PyValue::Bool(true)));
            assert_eq!(self.owner(), None, "Line：{cid} 已失去 ownership");
        }
    }

    fn has_backlog(&self, cid: &str) -> bool {
        let lifetime = self.h.lifetime(cid);
        self.h.core.human_console().lane.has_backlogged_for(cid, lifetime)
    }

    /// 以 `via` 讓 c1（及同時符合條件者）離線。
    fn cleanup(&mut self, via: Cleanup) {
        let before = self.closes.len();
        match via {
            Cleanup::Disconnect => {
                let fx = self.h.disconnect("c1");
                self.eat(fx);
            }
            Cleanup::ConsoleList => {
                let (list, fx) = self.h.rpc_full(SessionRequest::ConsoleList);
                self.eat(fx);
                self.list_reply = Some(list.expect("console_list"));
            }
            Cleanup::Reap => {
                let fx = self.h.scan(Some(&[]));
                self.eat(fx);
            }
        }
        self.closes_at_cleanup = self.closes[before..].to_vec();
        self.kept_at_cleanup = self.h.core.human_console().consoles.contains_key("c1");
    }

    fn invalidate(&mut self) {
        let fx = self.h.invalidate(InvalidateReason::Recovery);
        self.eat(fx);
    }

    /// 依序結算所有 human TX（Completed）並完成啟動的命令，直到沒有在途者。
    fn drive(&mut self) {
        loop {
            if self.settled < self.h.human_tx().len() {
                let (_, _, payload) = self.h.human_tx()[self.settled].clone();
                self.settled += 1;
                let fx = self.h.complete_human_tx(TxOutcome::Completed(payload.len()), None);
                self.eat(fx);
                continue;
            }
            if !self.ops.is_empty() {
                let (op, _) = self.ops.remove(0);
                let fx = finish_op(&mut self.h, op);
                self.eat(fx);
                continue;
            }
            break;
        }
    }

    fn metas_of(&self, cid: &str) -> Vec<PyDict> {
        self.metas
            .iter()
            .filter(|meta| meta.get("client_id").and_then(PyValue::as_str) == Some(cid))
            .cloned()
            .collect()
    }

    /// 比對用：(reason, bytes, items)。
    fn record_keys(&self, cid: &str) -> Vec<(String, i64, i64)> {
        self.metas_of(cid)
            .iter()
            .map(|meta| {
                (
                    meta.get("reason").and_then(PyValue::as_str).unwrap_or_default().to_string(),
                    int_of(meta, "bytes").unwrap_or(-1),
                    int_of(meta, "items").unwrap_or(-1),
                )
            })
            .collect()
    }

    fn listed(&mut self) -> Vec<String> {
        let (list, fx) = self.h.rpc_full(SessionRequest::ConsoleList);
        self.eat(fx);
        list_ids(&list.expect("console_list"))
    }
}

fn list_ids(list: &PyDict) -> Vec<String> {
    let Some(PyValue::List(rows)) = list.get("consoles") else {
        panic!("console_list 應含 consoles：{list:?}");
    };
    rows.iter()
        .filter_map(|row| match row {
            PyValue::Dict(d) => d.get("client_id").and_then(PyValue::as_str).map(str::to_string),
            _ => None,
        })
        .collect()
}

fn list_console_count(list: &PyDict) -> Option<i64> {
    let Some(PyValue::Dict(session)) = list.get("session") else {
        panic!("console_list 應含 session：{list:?}");
    };
    session.get("console_count").and_then(PyValue::as_i64)
}

/// 單一 c1 的配置：送 `echo F\r`（在途）與 `backlog`，推進 2.1 s，以 `via` 離線。
fn i416_rig(via: Cleanup, route: Route, backlog: &[&str]) -> I416Rig {
    let mut rig = I416Rig::new();
    let mut inputs: Vec<&str> = vec![I416_F];
    inputs.extend_from_slice(backlog);
    rig.owner_with_backlog("c1", route, &inputs);
    assert_eq!(rig.h.human_tx().len(), 1, "只有 echo F 在途，其餘在 backlog");
    assert_eq!(rig.has_backlog("c1"), !backlog.is_empty(), "backlog 配置");
    rig.h.clock.advance(Duration::from_millis(2100));
    rig.cleanup(via);
    rig
}

/// 依序的 TX：`echo F\r` 之後接 `expect`。
fn i416_tx(expect: &[(TxClass, &str)]) -> Vec<(TxClass, Vec<u8>)> {
    let mut want = vec![(TxClass::HumanRaw, I416_F.as_bytes().to_vec())];
    want.extend(expect.iter().map(|(class, payload)| (*class, payload.as_bytes().to_vec())));
    want
}

/// `expect`：恰一筆紀錄 (reason, bytes, items)；`None`＝沒有任何紀錄。兩者都不得含輸入內容。
fn assert_i416_record(rig: &I416Rig, cid: &str, expect: Option<(&str, usize, usize)>, contents: &[&str], what: &str) {
    let metas = rig.metas_of(cid);
    let warns = warns_for(&rig.h.warns(), cid);
    let Some((reason, bytes, items)) = expect else {
        assert!(metas.is_empty(), "{what}：不得有 {REJECTED} META：{metas:?}");
        assert!(warns.is_empty(), "{what}：不得有 WARNING：{warns:?}");
        return;
    };
    assert_eq!(metas.len(), 1, "{what}：恰一筆 {REJECTED} META：{metas:?}");
    let meta = &metas[0];
    assert_eq!(meta.get("reason").and_then(PyValue::as_str), Some(reason), "{what}：{meta:?}");
    assert_eq!(int_of(meta, "bytes"), Some(bytes as i64), "{what}：{meta:?}");
    assert_eq!(int_of(meta, "items"), Some(items as i64), "{what}：{meta:?}");
    assert!(int_of(meta, "client_lifetime").is_some(), "{what}：{meta:?}");
    assert!(int_of(meta, "input_epoch").is_some(), "{what}：{meta:?}");
    assert_eq!(warns.len(), 1, "{what}：恰一筆 WARNING：{warns:?}");
    assert!(warns[0].contains(&format!("reason={reason}")), "{what}：{}", warns[0]);
    assert!(warns[0].contains(&format!("bytes={bytes}")), "{what}：{}", warns[0]);
    let meta_text = format!("{meta:?}");
    for content in contents {
        let content = content.trim_end_matches(['\r', '\n']);
        assert!(!meta_text.contains(content), "{what}：META 不得含輸入內容：{meta_text}");
        assert!(!warns[0].contains(content), "{what}：WARNING 不得含輸入內容：{}", warns[0]);
    }
}

/// P1 一格：清理路徑與正常斷線對照組各跑一次。
fn i416_p1_cell(
    via: Cleanup,
    route: Route,
    backlog: &[&str],
    sendable: bool,
    expect_tx: &[(TxClass, &str)],
    expect_record: Option<(&str, usize, usize)>,
) {
    let what = format!(
        "P1 {via:?}/{route:?} backlog={backlog:?} sendable={sendable}"
    );
    let mut runs = Vec::new();
    for path in [Cleanup::Disconnect, via] {
        let mut rig = i416_rig(path, route, backlog);
        if !sendable {
            rig.invalidate();
        }
        rig.drive();
        let what = format!("{what} [{path:?}]");
        assert_eq!(rig.h.tx_order(), i416_tx(expect_tx), "{what}：TX（每段恰好送出一次）");
        assert_i416_record(&rig, "c1", expect_record, backlog, &what);
        assert!(!rig.h.core.human_console().consoles.contains_key("c1"), "{what}：佇列結算後移除 client");
        assert!(!rig.listed().iter().any(|id| id == "c1"), "{what}：console_list 不列 c1");
        runs.push(rig);
    }
    let (control, rig) = (&runs[0], &runs[1]);
    assert_eq!(rig.h.tx_order(), control.h.tx_order(), "{what}：TX 與正常斷線相同");
    assert_eq!(rig.record_keys("c1"), control.record_keys("c1"), "{what}：紀錄與正常斷線相同");
    assert_eq!(
        warns_for(&rig.h.warns(), "c1"),
        warns_for(&control.h.warns(), "c1"),
        "{what}：WARNING 與正常斷線相同"
    );
    assert!(rig.kept_at_cleanup, "{what}：佇列有項目時延後移除 client");
    assert_eq!(rig.closes_at_cleanup, vec!["c1".to_string()], "{what}：清理當下即送 ConsoleClose");
    assert_eq!(
        rig.closes.iter().filter(|cid| cid.as_str() == "c1").count(),
        1,
        "{what}：ConsoleClose 恰一次：{:?}",
        rig.closes
    );
    if let Some(list) = &rig.list_reply {
        assert_eq!(list_ids(list), vec!["sentinel0001".to_string()], "{what}：清理的回應不列 c1：{list:?}");
        assert_eq!(list_console_count(list), Some(1), "{what}：console_count 不計入 c1：{list:?}");
    }
}

/// P1：console_list 清理 raw owner，佇列一筆完整行，結算後照 raw 送出一次。
#[test]
fn i416_p1_list_full_sent() {
    i416_p1_cell(Cleanup::ConsoleList, Route::Raw, I416_FULL, true, &[(TxClass::HumanRaw, "echo B\r")], None);
}

/// P1：console_list 清理，佇列一筆完整行，結算前 BC-02 失效：恰一筆 WARNING 與一筆 META，不送出。
#[test]
fn i416_p1_list_full_rejected() {
    i416_p1_cell(Cleanup::ConsoleList, Route::Raw, I416_FULL, false, &[], Some(("recovery", 7, 1)));
}

/// P1：console_list 清理，佇列一筆半行（raw 按鍵沒有行的概念），結算後照 raw 送出一次。
#[test]
fn i416_p1_list_half_sent() {
    i416_p1_cell(Cleanup::ConsoleList, Route::Raw, I416_HALF, true, &[(TxClass::HumanRaw, "echo HA")], None);
}

/// P1：console_list 清理，佇列一筆半行，結算前失效：恰一筆紀錄。
#[test]
fn i416_p1_list_half_rejected() {
    i416_p1_cell(Cleanup::ConsoleList, Route::Raw, I416_HALF, false, &[], Some(("recovery", 7, 1)));
}

/// P1：console_list 清理，佇列兩筆完整行，依序各送出一次。
#[test]
fn i416_p1_list_multi_sent() {
    i416_p1_cell(
        Cleanup::ConsoleList,
        Route::Raw,
        I416_MULTI,
        true,
        &[(TxClass::HumanRaw, "echo AB\r"), (TxClass::HumanRaw, "echo CD\r")],
        None,
    );
}

/// P1：console_list 清理，佇列兩筆，結算前失效：合併為恰一筆紀錄（items=2）。
#[test]
fn i416_p1_list_multi_rejected() {
    i416_p1_cell(Cleanup::ConsoleList, Route::Raw, I416_MULTI, false, &[], Some(("recovery", 16, 2)));
}

/// P1：reap 清理失去 ownership 的 console，佇列一筆完整行，結算時走 line 路由，命令執行一次。
#[test]
fn i416_p1_reap_full_sent() {
    i416_p1_cell(Cleanup::Reap, Route::Line, I416_FULL, true, &[(TxClass::Command, "echo B\n")], None);
}

/// P1：reap 清理，佇列一筆完整行，結算前失效：恰一筆紀錄，不執行。
#[test]
fn i416_p1_reap_full_rejected() {
    i416_p1_cell(Cleanup::Reap, Route::Line, I416_FULL, false, &[], Some(("recovery", 7, 1)));
}

/// P1：reap 清理，佇列一筆半行：結算時留在 line editor，移除時丟棄並記錄一次（`client_gone_fragment`）。
#[test]
fn i416_p1_reap_half_fragment_recorded() {
    i416_p1_cell(Cleanup::Reap, Route::Line, I416_HALF, true, &[], Some(("client_gone_fragment", 7, 1)));
}

/// P1：reap 清理，佇列一筆半行，結算前失效：恰一筆 recovery 紀錄，移除時不再另記殘片。
#[test]
fn i416_p1_reap_half_rejected() {
    i416_p1_cell(Cleanup::Reap, Route::Line, I416_HALF, false, &[], Some(("recovery", 7, 1)));
}

/// P1：reap 清理，佇列兩筆完整行，依序各執行一次（client 移除後仍在命令佇列的那行照常執行）。
#[test]
fn i416_p1_reap_multi_sent() {
    i416_p1_cell(
        Cleanup::Reap,
        Route::Line,
        I416_MULTI,
        true,
        &[(TxClass::Command, "echo AB\n"), (TxClass::Command, "echo CD\n")],
        None,
    );
}

/// P1：reap 清理，佇列兩筆，結算前失效：合併為恰一筆紀錄（items=2）。
#[test]
fn i416_p1_reap_multi_rejected() {
    i416_p1_cell(Cleanup::Reap, Route::Line, I416_MULTI, false, &[], Some(("recovery", 16, 2)));
}

/// P2：佇列沒有項目（只有在途的 `echo F\r`）時立即移除：清理當下就沒有 console 紀錄、ConsoleClose 同一事件送出、
/// 沒有紀錄；console_list 的回應與佇列有項目時逐欄相同（延後移除不改變回應內容）。
#[test]
fn i416_p2_no_backlog_removed_immediately() {
    for (via, route) in [(Cleanup::ConsoleList, Route::Raw), (Cleanup::Reap, Route::Line)] {
        let what = format!("P2 {via:?}/{route:?}");
        let mut rig = i416_rig(via, route, &[]);
        assert!(!rig.kept_at_cleanup, "{what}：清理當下即移除");
        assert_eq!(rig.closes_at_cleanup, vec!["c1".to_string()], "{what}：ConsoleClose 同一事件送出");
        assert!(!rig.listed().iter().any(|id| id == "c1"), "{what}");
        rig.drive();
        assert_eq!(rig.h.tx_order(), i416_tx(&[]), "{what}：TX");
        assert_i416_record(&rig, "c1", None, &[], &what);
        if via == Cleanup::ConsoleList {
            let with_backlog = i416_rig(via, route, I416_MULTI);
            assert_eq!(
                with_backlog.list_reply, rig.list_reply,
                "{what}：佇列有項目時 console_list 的回應與沒有時相同"
            );
        }
    }
}

/// P3：延後移除期間同一 client 再被清理（console_list、reap 各再一次）以及 hub 的斷線事件：不重複送出、不重複記錄、
/// ConsoleClose 不重送。
#[test]
fn i416_p3_cleaned_again_no_duplicate() {
    for (via, route) in [(Cleanup::ConsoleList, Route::Raw), (Cleanup::Reap, Route::Line)] {
        for sendable in [true, false] {
            let what = format!("P3 {via:?}/{route:?} sendable={sendable}");
            let mut rig = i416_rig(via, route, I416_MULTI);
            assert!(rig.kept_at_cleanup, "{what}：延後移除");
            for again in [Cleanup::ConsoleList, Cleanup::Reap, Cleanup::Disconnect] {
                rig.cleanup(again);
                assert!(rig.closes_at_cleanup.is_empty(), "{what}：再清理 {again:?} 不重送 ConsoleClose");
            }
            if !sendable {
                rig.invalidate();
            }
            rig.drive();
            let (tx, record): (Vec<(TxClass, &str)>, _) = match (route, sendable) {
                (_, false) => (vec![], Some(("recovery", 16, 2))),
                (Route::Raw, true) => (vec![(TxClass::HumanRaw, "echo AB\r"), (TxClass::HumanRaw, "echo CD\r")], None),
                (Route::Line, true) => (vec![(TxClass::Command, "echo AB\n"), (TxClass::Command, "echo CD\n")], None),
            };
            assert_eq!(rig.h.tx_order(), i416_tx(&tx), "{what}：TX");
            assert_i416_record(&rig, "c1", record, I416_MULTI, &what);
            assert_eq!(rig.closes, vec!["c1".to_string()], "{what}：ConsoleClose 恰一次");
            assert!(!rig.h.core.human_console().consoles.contains_key("c1"), "{what}：結算後移除");
        }
    }
}

/// P4：延後移除期間 session 離線（裝置移除）、release 或關機：依各自既有規則（BC-02 失效點，reason 為
/// recovery／release），佇列恰記一筆，不送出；與正常斷線相同。
#[test]
fn i416_p4_stop_during_settlement() {
    for (via, route) in [(Cleanup::ConsoleList, Route::Raw), (Cleanup::Reap, Route::Line)] {
        for stop in ["removed", "release", "shutdown"] {
            let what = format!("P4 {via:?}/{route:?} {stop}");
            let mut keys = Vec::new();
            for path in [Cleanup::Disconnect, via] {
                let what = format!("{what} [{path:?}]");
                let mut rig = i416_rig(path, route, I416_MULTI);
                let fx = match stop {
                    "removed" => rig.h.feed(ControlEvent::DeviceDetached {
                        by_id: I416_BY_ID.into(),
                        reason: DetachReason::Removed,
                    }),
                    "release" => rig.h.begin_stop(sw_core::drain::StopKind::Release),
                    _ => rig.h.begin_stop(sw_core::drain::StopKind::Shutdown),
                };
                rig.eat(fx);
                rig.drive();
                let reason = if stop == "release" { "release" } else { "recovery" };
                assert_eq!(rig.h.tx_order(), i416_tx(&[]), "{what}：TX");
                assert_i416_record(&rig, "c1", Some((reason, 16, 2)), I416_MULTI, &what);
                assert!(!rig.h.core.human_console().consoles.contains_key("c1"), "{what}：client 已移除");
                keys.push(rig.record_keys("c1"));
            }
            assert_eq!(keys[0], keys[1], "{what}：與正常斷線相同");
        }
    }
}

/// 審查反例：兩個 console 在同一次清理被移除（各自佇列一筆完整行）：各自結算、各執行一次、各一次 ConsoleClose。
#[test]
fn i416_two_consoles_cleaned_together() {
    for via in [Cleanup::ConsoleList, Cleanup::Reap] {
        let what = format!("兩個 console {via:?}");
        let mut rig = I416Rig::new();
        rig.owner_with_backlog("c1", Route::Line, &[I416_F, "echo B\r"]);
        rig.owner_with_backlog("c2", Route::Line, &["echo C\r"]);
        assert!(rig.has_backlog("c1") && rig.has_backlog("c2"), "{what}：兩者都有 backlog");
        rig.h.clock.advance(Duration::from_millis(2100));
        rig.cleanup(via);
        let mut closed = rig.closes_at_cleanup.clone();
        closed.sort();
        assert_eq!(closed, vec!["c1".to_string(), "c2".to_string()], "{what}：同一次清理");
        let listed = rig.listed();
        assert!(!listed.iter().any(|id| id == "c1" || id == "c2"), "{what}：{listed:?}");
        rig.drive();
        assert_eq!(
            rig.h.tx_order(),
            i416_tx(&[(TxClass::Command, "echo B\n"), (TxClass::Command, "echo C\n")]),
            "{what}：TX"
        );
        assert_i416_record(&rig, "c1", None, &[], &what);
        assert_i416_record(&rig, "c2", None, &[], &what);
        assert_eq!(rig.closes.len(), 2, "{what}：ConsoleClose 各一次：{:?}", rig.closes);
        let consoles = &rig.h.core.human_console().consoles;
        assert!(!consoles.contains_key("c1") && !consoles.contains_key("c2"), "{what}：都已移除");
    }
}

/// 審查反例：清理之後、佇列結算之前 agent 命令開始：佇列項目進 deferred，命令結束後照回放送出一次，再移除 client；
/// 與正常斷線相同。
#[test]
fn i416_command_starts_during_settlement() {
    let mut orders = Vec::new();
    for path in [Cleanup::Disconnect, Cleanup::ConsoleList] {
        let what = format!("命令交錯 [{path:?}]");
        let mut rig = i416_rig(path, Route::Raw, I416_FULL);
        let (resp, fx) = rig.h.rpc_full(SessionRequest::Submit(agent_submit("sleep 1")));
        rig.eat(fx);
        assert_eq!(resp.expect("submit").get("ok"), Some(&PyValue::Bool(true)), "{what}");
        assert_eq!(rig.ops.len(), 1, "{what}：agent 命令已開始：{:?}", rig.ops);
        rig.drive();
        assert_eq!(
            rig.h.tx_order(),
            vec![
                (TxClass::HumanRaw, I416_F.as_bytes().to_vec()),
                (TxClass::Command, b"sleep 1\n".to_vec()),
                (TxClass::HumanReplay, b"echo B\r".to_vec()),
            ],
            "{what}：TX"
        );
        assert_i416_record(&rig, "c1", None, &[], &what);
        assert!(!rig.h.core.human_console().consoles.contains_key("c1"), "{what}：結算後移除");
        orders.push(rig.h.tx_order());
    }
    assert_eq!(orders[0], orders[1], "命令交錯：與正常斷線相同");
}

/// 延後移除期間的對外視圖：console_list 不列、console_count 不計、`session.console_detach` 回 CONSOLE_NOT_FOUND
/// （與清理後立即移除時相同），且不影響佇列結算。
#[test]
fn i416_hidden_while_settling() {
    for (via, route) in [(Cleanup::ConsoleList, Route::Raw), (Cleanup::Reap, Route::Line)] {
        let what = format!("延後移除期間 {via:?}");
        let mut rig = i416_rig(via, route, I416_FULL);
        assert!(rig.kept_at_cleanup, "{what}：延後移除");
        let (list, fx) = rig.h.rpc_full(SessionRequest::ConsoleList);
        rig.eat(fx);
        let list = list.expect("console_list");
        assert_eq!(list_ids(&list), vec!["sentinel0001".to_string()], "{what}：{list:?}");
        assert_eq!(list_console_count(&list), Some(1), "{what}：{list:?}");
        let state = rig.h.rpc(SessionRequest::GetState).expect("get_state");
        let Some(PyValue::Dict(session)) = state.get("session") else {
            panic!("{what}：get_state 應含 session：{state:?}");
        };
        assert_eq!(session.get("console_count").and_then(PyValue::as_i64), Some(1), "{what}：{session:?}");
        let (detached, fx) = rig.h.rpc_full(SessionRequest::ConsoleDetach { client_id: "c1".into() });
        rig.eat(fx);
        let detached = detached.expect("console_detach");
        assert_eq!(
            detached.get("error_code").and_then(PyValue::as_str),
            Some("CONSOLE_NOT_FOUND"),
            "{what}：{detached:?}"
        );
        rig.drive();
        let tx: &[(TxClass, &str)] = match route {
            Route::Raw => &[(TxClass::HumanRaw, "echo B\r")],
            Route::Line => &[(TxClass::Command, "echo B\n")],
        };
        assert_eq!(rig.h.tx_order(), i416_tx(tx), "{what}：TX");
        assert_i416_record(&rig, "c1", None, &[], &what);
        assert_eq!(rig.closes, vec!["c1".to_string()], "{what}：ConsoleClose 恰一次");
    }
}
