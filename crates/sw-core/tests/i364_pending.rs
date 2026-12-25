//! issue 364 第二張（0.5.2，OD-122 第 3 點）：SESSION_PENDING。human 行在途、human 已超過 W＝10 s 沒有輸入
//! （「卡住」）時，新送到的 agent 命令立即回非錯誤的 `pending_human` 結果：不執行、不排隊，提示 agent 協助排除。
//!
//! 共同約定沿用第一張 `i364_gate.rs`（情況表 C7）：
//! - 一律使用 `ActorRig::new_with_controlled_clock`，FakeClock 只由測試以 `h.clock.advance` 加 `ControlEvent::Tick`
//!   推進；只等明確事件（`wait_tx`、`inject_rx_reader_processed`、RPC 回覆、命令紀錄），不以牆鐘 sleep 等待。
//! - 每個測試台建立後以 `set_line_quiet_override_for_test(None)` 清除 ActorRig 預設的靜置覆寫，使本檔跟隨產品 Q。
//! - human 列：在受控時鐘測試台旁接上一個以 `h.clock` 建立的 ConsoleHub（PTY 替身），raw owner console 以
//!   `SessionRequest::ConsoleAttach` 登記後由 `HubCmd::AdoptPty` 交給該 hub；human 按鍵一律由 `console.push_input`
//!   經 hub 送進 actor。測試台與共用 helper 自 `i364_gate.rs` 複製（不移動，第一張測試的行為不變）。
//! - 不斷言閘門打開或命令完成的確切時刻：證明「已開始」「已完成」就把時鐘推進到該條件之後 900 ms 以上再斷言。
//!   W 與 Cmax 的到期邊界是例外：精確斷言到期前 1 ns 仍在等待、到期當下為 BUSY。
//! - 「PENDING」：S2 的回應與紀錄形狀（`ok:true`、`status=pending_human`、`started_at=null`、`detail` 三個鍵與值、
//!   零 agent TX、沒有完成 META）加上 S4 的 META（以 `contracts/wal_meta_events.schema.json` 驗證）。ActorRig 的
//!   `wall_iso` 是固定字串，不隨 FakeClock 推進，`done_at` 在本檔只斷言非 null（精確值由 RPC 列 P13 斷言）。
//! - interactive_open（S5，編排者更正第 7 點）：卡住時 #53 soft preempt 不受 human 活躍視窗
//!   （`HUMAN_ACTIVE_WINDOW_S`）阻擋，P06、P07 在 th+W+1 ms 取得 lease；沒有 human 行時照舊（P16），請求者為
//!   `human:` 時卡住也不 soft preempt（P17）。

#![cfg(feature = "test-fakes")]

mod common;
mod support;

use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use common::repo_path;
use support::*;
use sw_core::human_console::hub::{spawn_hub_with, HubCmd, HubHandle};
use sw_core::mailbox::ControlEvent;
use sw_core::session_core::{PtyInfo, SessionRequest};
use sw_pal::fakes::console::{FakeConsoleFactory, FakeConsoleRef, FakeIo};
use sw_pal::traits::Clock;
use sw_proto::constants::HUMAN_ACTIVE_WINDOW_S;
use sw_proto::pycompat::iso_utc_now;
use sw_proto::pyjson::{loads, PyDict, PyValue};

const READY_PROMPT: &str = "root@t:/# ";
/// R6：最後一次 human TX 起算的等待上限；S1：卡住的門檻。
const W: Duration = Duration::from_secs(10);
/// agent 預設命令 `printf X` 的回應批。
const R: &[u8] = b"printf X\r\nX\r\nroot@t:/# ";
const MS: u64 = 1_000_000;
const SEC: u64 = 1_000_000_000;
const HUMAN: &str = "i364-human";
const ARBITRATION: &str = "command_human_arbitration";
const PENDING_HUMAN: &str = "pending_human";

fn w_ns() -> u64 {
    W.as_nanos() as u64
}

// ---------------------------------------------------------------------------
// 測試台（自 i364_gate.rs 複製）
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

    /// 把 hub 送往 control lane 的事件轉交 actor（測試台的 control sender 不對外，由測試在固定點轉送）。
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

/// human 列的測試台：受控時鐘 ActorRig（READY）＋以 `h.clock` 建立的 hub＋一個 raw owner console。
struct GateRig {
    hub: GuardHub,
    h: ActorRig,
    fake: FakeConsoleFactory,
    console: FakeConsoleRef,
    /// raw owner console attach 時開的 human mirror lease。
    human_lease: String,
    lifetimes: u64,
}

/// 受控時鐘 READY 測試台（無 console）。
fn ready_rig(profile: &str) -> ActorRig {
    let h = ActorRig::new_with_controlled_clock(profile);
    h.rx.set_line_quiet_override_for_test(None);
    h.ready_with_prompt(READY_PROMPT.as_bytes())
}

fn gate_rig() -> GateRig {
    let h = ready_rig(SHELL_PROFILE);
    let fake = FakeConsoleFactory::new(sw_pal::ConsoleKind::Pty);
    let hub = GuardHub::spawn(&h, &fake);
    let mut rig = GateRig {
        hub,
        h,
        fake,
        console: FakeIo::unbounded().reference(),
        human_lease: String::new(),
        lifetimes: 0,
    };
    let (console, attach) = rig.attach_console(HUMAN);
    assert_eq!(
        attach.get("interactive_owner"),
        Some(&PyValue::Bool(true)),
        "第一個 console 應為 raw owner：{attach:?}"
    );
    rig.console = console;
    rig.human_lease = attach
        .get("interactive_session_id")
        .and_then(PyValue::as_str)
        .expect("raw owner console 開 human mirror lease")
        .to_string();
    rig
}

impl GateRig {
    /// 以 `SessionRequest::ConsoleAttach` 登記 PTY 替身 console，並以 `HubCmd::AdoptPty` 交給本測試台的 hub。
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
        assert_eq!(
            attach.get("ok"),
            Some(&PyValue::Bool(true)),
            "console attach：{attach:?}"
        );
        self.hub
            .hub
            .cmd
            .send(HubCmd::AdoptPty {
                client_id: cid.into(),
                // 本測試台沒有哨兵 console，core 依 attach 順序配發 lifetime 1、2…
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

    /// raw owner console 送出 human 按鍵，等該次 TX 寫進 WAL；回傳 TX 完成的時刻（時鐘未被推進）。
    fn human(&self, bytes: &[u8]) -> u64 {
        let h = &self.h;
        let before = tx_count(h, bytes);
        let at = h.clock.mono_ns();
        self.console.push_input(bytes);
        h.wait_for("human TX 寫出", |h| tx_count(h, bytes) > before);
        assert_eq!(h.clock.mono_ns(), at, "human TX 前時鐘不得被推進");
        at
    }
}

fn tx_count(h: &ActorRig, payload: &[u8]) -> usize {
    h.wal_tx_payloads()
        .iter()
        .filter(|p| p.as_slice() == payload)
        .count()
}

/// 等 WAL 出現指定 TX（不推進時鐘）。
fn wait_tx(h: &ActorRig, payload: &[u8]) {
    h.wait_for("TX 寫出", |h| tx_count(h, payload) > 0);
}

/// 只推進受控時鐘並送一次 Tick，再以同步請求確認 actor 已處理該 Tick（control lane 依序處理）。
fn advance_tick(h: &ActorRig, d: Duration) {
    h.clock.advance(d);
    h.send_control(ControlEvent::Tick);
    let _ = h.get_state();
}

/// 把時鐘推進到絕對時刻 `at`（不得倒退）。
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

/// 送出 `command.submit`（timeout_s 預設 2.0），回傳完整回應。
fn submit_resp(
    h: &ActorRig,
    cmd: &str,
    f: impl FnOnce(&mut sw_core::arbiter::SubmitReq),
) -> PyDict {
    let mut req = agent_submit(cmd);
    req.timeout_s = 2.0;
    f(&mut req);
    let resp = h.request(SessionRequest::Submit(req));
    assert_eq!(
        resp.get("ok"),
        Some(&PyValue::Bool(true)),
        "submit 應成功：{resp:?}"
    );
    resp
}

fn cmd_id_of(resp: &PyDict) -> String {
    resp.get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("submit 回應應含 cmd_id")
        .to_string()
}

fn submit(h: &ActorRig, cmd: &str) -> String {
    cmd_id_of(&submit_resp(h, cmd, |_| {}))
}

fn is_null(value: Option<&PyValue>) -> bool {
    value.is_none_or(|v| matches!(v, PyValue::Null))
}

/// WAL 內屬於此命令的 TX 列。
fn cmd_tx_rows(h: &ActorRig, id: &str) -> Vec<PyDict> {
    h.wal_all_rows()
        .into_iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("TX")
                && row.get("cmd_id").and_then(PyValue::as_str) == Some(id)
        })
        .collect()
}

/// 此命令的 META 列（外層 cmd_id 或內層 cmd_id 相符）中指定事件的 meta 物件。
fn metas_of(h: &ActorRig, id: &str, event: &str) -> Vec<PyDict> {
    h.wal_all_rows()
        .into_iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("META"))
        .filter_map(|row| {
            let Some(PyValue::Dict(meta)) = row.get("meta") else {
                return None;
            };
            let matches_cmd = row.get("cmd_id").and_then(PyValue::as_str) == Some(id)
                || meta.get("cmd_id").and_then(PyValue::as_str) == Some(id);
            (matches_cmd && meta.get("event").and_then(PyValue::as_str) == Some(event))
                .then(|| meta.clone())
        })
        .collect()
}

/// 此命令所有 META（不分事件）的事件名稱。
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

/// 「等待中」：status=accepted、started_at=null、WAL 沒有此命令的 TX、沒有此命令的 command_prompt_decision META。
fn assert_waiting(h: &ActorRig, id: &str, what: &str) {
    let _ = h.get_state();
    let record = h.command_get(id);
    assert_eq!(
        record.get("status"),
        Some(&PyValue::from("accepted")),
        "{what}：{record:?}"
    );
    assert!(
        is_null(record.get("started_at")),
        "{what}：started_at 應為 null：{record:?}"
    );
    assert!(
        is_null(record.get("done_at")),
        "{what}：done_at 應為 null：{record:?}"
    );
    let tx = cmd_tx_rows(h, id);
    assert!(tx.is_empty(), "{what}：等待中不得有此命令的 TX：{tx:?}");
    let decisions = metas_of(h, id, "command_prompt_decision");
    assert!(
        decisions.is_empty(),
        "{what}：等待中不得有 command_prompt_decision：{decisions:?}"
    );
}

/// 「BUSY」（第一張 R6 的結束形狀）：status=error、error_code=SESSION_BUSY、detail={"reason":"human_line_in_flight"}、
/// started_at=null、done_at 為到期時刻、零 TX、不寫完成 META（只允許 command_human_arbitration）。呼叫端都在時鐘
/// 恰好推到 `deadline` 時斷言（同第一張 `assert_busy`：到期的 done_at 以 WAL 的受控時鐘換算）。
fn assert_busy(h: &ActorRig, id: &str, what: &str, deadline: u64) {
    let record = h.wait_done(id);
    assert_eq!(
        record.get("status"),
        Some(&PyValue::from("error")),
        "{what}：{record:?}"
    );
    assert_eq!(
        record.get("error_code"),
        Some(&PyValue::from("SESSION_BUSY")),
        "{what}：{record:?}"
    );
    let mut detail = PyDict::new();
    detail.insert("reason", PyValue::from("human_line_in_flight"));
    assert_eq!(
        record.get("detail"),
        Some(&PyValue::Dict(detail)),
        "{what}：{record:?}"
    );
    assert!(
        is_null(record.get("started_at")),
        "{what}：started_at 應為 null：{record:?}"
    );
    assert_eq!(
        h.clock.mono_ns(),
        deadline,
        "{what}：BUSY 須在時鐘恰為到期時刻時斷言"
    );
    let expected_done_at = iso_utc_now(h.clock.wall_unix_us());
    assert_eq!(
        record.get("done_at"),
        Some(&PyValue::from(expected_done_at.as_str())),
        "{what}：done_at 須精確等於到期時刻（R6）：{record:?}"
    );
    assert!(cmd_tx_rows(h, id).is_empty(), "{what}：BUSY 命令零 TX");
    let other: Vec<String> = meta_events_of(h, id)
        .into_iter()
        .filter(|event| event != ARBITRATION)
        .collect();
    assert!(other.is_empty(), "{what}：BUSY 不寫完成 META：{other:?}");
}

/// 等此命令恰有一筆 arbitration META，並以契約 schema 驗證；回傳 meta。
fn wait_arbitration(h: &ActorRig, id: &str, outcome: &str) -> PyDict {
    h.wait_for("command_human_arbitration META 寫出", |h| {
        !metas_of(h, id, ARBITRATION).is_empty()
    });
    let metas = metas_of(h, id, ARBITRATION);
    assert_eq!(
        metas.len(),
        1,
        "每筆命令至多一筆 arbitration META：{metas:?}"
    );
    let meta = metas[0].clone();
    assert_arbitration_schema(&meta);
    assert_eq!(meta.get("cmd_id"), Some(&PyValue::from(id)), "{meta:?}");
    assert_eq!(
        meta.get("outcome"),
        Some(&PyValue::from(outcome)),
        "{meta:?}"
    );
    let started = meta
        .get("wait_started_mono_ns")
        .and_then(PyValue::as_i64)
        .expect("整數");
    let ended = meta
        .get("wait_ended_mono_ns")
        .and_then(PyValue::as_i64)
        .expect("整數");
    assert!(ended >= started, "等待結束不得早於開始：{meta:?}");
    meta
}

fn assert_no_arbitration(h: &ActorRig, id: &str, what: &str) {
    let _ = h.get_state();
    let metas = metas_of(h, id, ARBITRATION);
    assert!(
        metas.is_empty(),
        "{what}：不得有 arbitration META：{metas:?}"
    );
}

/// 以 `contracts/wal_meta_events.schema.json` 的 `command_human_arbitration` 分支驗證 meta 物件
/// （required、additionalProperties:false、event const、outcome enum 與各欄型別）。
fn assert_arbitration_schema(meta: &PyDict) {
    let text = std::fs::read_to_string(repo_path("contracts/wal_meta_events.schema.json"))
        .expect("契約 wal_meta_events.schema.json 應存在");
    let schema = loads(&text).expect("schema 應為合法 JSON");
    let PyValue::Dict(schema) = schema else {
        panic!("schema 應為 object");
    };
    let Some(PyValue::List(entries)) = schema.get("oneOf") else {
        panic!("oneOf 應為陣列");
    };
    let entry = entries
        .iter()
        .filter_map(|entry| match entry {
            PyValue::Dict(d) => Some(d),
            _ => None,
        })
        .find(|entry| {
            entry.get("title").and_then(PyValue::as_str) == Some(ARBITRATION)
                || entry
                    .get("properties")
                    .and_then(|p| p.get("event"))
                    .and_then(|e| e.get("const"))
                    .and_then(PyValue::as_str)
                    == Some(ARBITRATION)
        })
        .expect("wal_meta_events.schema.json 必須含 command_human_arbitration 分支");
    let Some(PyValue::Dict(props)) = entry.get("properties") else {
        panic!("分支應有 properties");
    };
    let Some(PyValue::List(required)) = entry.get("required") else {
        panic!("分支應有 required");
    };
    for key in required.iter().filter_map(PyValue::as_str) {
        assert!(meta.get(key).is_some(), "缺 required 鍵 {key}：{meta:?}");
    }
    assert_eq!(
        entry.get("additionalProperties"),
        Some(&PyValue::Bool(false))
    );
    for (key, value) in meta.0.iter() {
        let Some(PyValue::Dict(prop)) = props.get(key) else {
            panic!("額外鍵 {key} 違反 additionalProperties:false：{meta:?}");
        };
        if let Some(constant) = prop.get("const") {
            assert_eq!(value, constant, "{key} 應為 const");
        }
        if let Some(PyValue::List(allowed)) = prop.get("enum") {
            assert!(
                allowed.contains(value),
                "{key}={value:?} 不在 enum {allowed:?}"
            );
        }
        let types: Vec<String> = match prop.get("type") {
            Some(PyValue::Str(t)) => vec![t.to_string()],
            Some(PyValue::List(ts)) => ts
                .iter()
                .filter_map(PyValue::as_str)
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        };
        if !types.is_empty() {
            let kind = match value {
                PyValue::Null => "null",
                PyValue::Bool(_) => "boolean",
                PyValue::Int(_) => "integer",
                PyValue::Str(_) => "string",
                PyValue::Dict(_) => "object",
                PyValue::List(_) => "array",
                _ => "number",
            };
            assert!(
                types
                    .iter()
                    .any(|t| t == kind || (t == "number" && kind == "integer")),
                "{key}={value:?} 型別 {kind} 不符 schema {types:?}"
            );
        }
    }
}

/// agent TX 是否已送出（WAL 有此命令的 TX）。
fn agent_sent(h: &ActorRig, id: &str) -> bool {
    !cmd_tx_rows(h, id).is_empty()
}

/// 等此命令的 TX 寫出（不推進時鐘），回傳其 WAL seq。
fn wait_agent_tx(h: &ActorRig, id: &str) -> i64 {
    h.wait_for("agent TX 寫出", |h| agent_sent(h, id));
    cmd_tx_rows(h, id)[0]
        .get("seq")
        .and_then(PyValue::as_i64)
        .expect("WAL seq")
}

/// 在 agent TX 之後 1 ms 發布回應批，推進到其後 900 ms 以上，等命令完成。
fn reply_and_finish(h: &ActorRig, id: &str, reply: &[u8]) -> PyDict {
    advance_tick(h, Duration::from_millis(1));
    let t_r = h.clock.mono_ns();
    h.inject_rx_reader_processed(reply);
    advance_to(h, t_r + 900 * MS);
    h.wait_done(id)
}

fn stdout_of(record: &PyDict) -> String {
    record
        .get("stdout")
        .and_then(PyValue::as_str)
        .unwrap_or_default()
        .to_string()
}

/// 卡住的共同前段：human 送 `vi x\r`，th+1 ms 發布 `vi x\r\n`，之後沒有任何 human TX 或 prompt；回傳 th。
fn vi_opened(g: &GateRig) -> u64 {
    let th = g.human(b"vi x\r");
    advance_to(&g.h, th + MS);
    g.h.inject_rx_reader_processed(b"vi x\r\n");
    th
}

// ---------------------------------------------------------------------------
// PENDING 的形狀（S2、S4）
// ---------------------------------------------------------------------------

/// S2 的 `detail`：`{"reason":"human_line_stuck","idle_s":<秒>,"recommended_action":"resolve_human_line"}`。
fn stuck_detail(idle_s: f64) -> PyValue {
    let mut detail = PyDict::new();
    detail.insert("reason", PyValue::from("human_line_stuck"));
    detail.insert("idle_s", PyValue::from(idle_s));
    detail.insert("recommended_action", PyValue::from("resolve_human_line"));
    PyValue::Dict(detail)
}

/// 斷言 `resp` 與命令紀錄為 PENDING，並核對 S4 的 META（兩個 mono 都等於提交時刻 `at`、human_client_id 為該
/// console）。回傳 cmd_id。
fn assert_pending(h: &ActorRig, resp: &PyDict, idle_s: f64, at: u64, what: &str) -> String {
    assert_eq!(
        resp.get("ok"),
        Some(&PyValue::Bool(true)),
        "{what}：{resp:?}"
    );
    assert_eq!(
        resp.get("status"),
        Some(&PyValue::from(PENDING_HUMAN)),
        "{what}：{resp:?}"
    );
    assert!(
        resp.get("session_id").and_then(PyValue::as_str).is_some(),
        "{what}：{resp:?}"
    );
    assert_eq!(
        resp.get("detail"),
        Some(&stuck_detail(idle_s)),
        "{what}：回應的 detail：{resp:?}"
    );
    let id = cmd_id_of(resp);
    assert_pending_record(h, &id, idle_s, what);
    let meta = wait_arbitration(h, &id, "pending");
    assert_eq!(
        meta.get("wait_started_mono_ns").and_then(PyValue::as_i64),
        Some(at as i64),
        "{what}：wait_started_mono_ns 為提交時刻：{meta:?}"
    );
    assert_eq!(
        meta.get("wait_ended_mono_ns").and_then(PyValue::as_i64),
        Some(at as i64),
        "{what}：wait_ended_mono_ns 為提交時刻：{meta:?}"
    );
    assert_eq!(
        meta.get("human_client_id"),
        Some(&PyValue::from(HUMAN)),
        "{what}：{meta:?}"
    );
    id
}

/// 命令紀錄為 `pending_human`：started_at=null、done_at 非 null、error_code=null、stdout=""、partial=false、
/// detail 同 S2；零 agent TX、沒有完成 META（只允許 command_human_arbitration）。
fn assert_pending_record(h: &ActorRig, id: &str, idle_s: f64, what: &str) -> PyDict {
    let _ = h.get_state();
    let record = h.command_get(id);
    assert_eq!(
        record.get("status"),
        Some(&PyValue::from(PENDING_HUMAN)),
        "{what}：{record:?}"
    );
    assert!(
        is_null(record.get("started_at")),
        "{what}：started_at 應為 null：{record:?}"
    );
    assert!(
        !is_null(record.get("done_at")),
        "{what}：done_at 應為提交當下：{record:?}"
    );
    assert!(
        is_null(record.get("error_code")),
        "{what}：error_code 應為 null：{record:?}"
    );
    assert_eq!(
        record.get("stdout"),
        Some(&PyValue::from("")),
        "{what}：{record:?}"
    );
    assert_eq!(
        record.get("partial"),
        Some(&PyValue::Bool(false)),
        "{what}：{record:?}"
    );
    assert_eq!(
        record.get("detail"),
        Some(&stuck_detail(idle_s)),
        "{what}：紀錄的 detail：{record:?}"
    );
    assert!(
        cmd_tx_rows(h, id).is_empty(),
        "{what}：PENDING 命令零 agent TX"
    );
    let other: Vec<String> = meta_events_of(h, id)
        .into_iter()
        .filter(|event| event != ARBITRATION)
        .collect();
    assert!(other.is_empty(), "{what}：PENDING 不寫完成 META：{other:?}");
    record
}

/// 「不是 PENDING」：回應 status=accepted、沒有 detail。
fn assert_accepted_resp(resp: &PyDict, what: &str) {
    assert_eq!(
        resp.get("status"),
        Some(&PyValue::from("accepted")),
        "{what}：{resp:?}"
    );
    assert!(
        resp.get("detail").is_none(),
        "{what}：accepted 回應不得帶 detail：{resp:?}"
    );
}

fn interactive_open_agent(h: &ActorRig) -> PyDict {
    h.request(SessionRequest::InteractiveOpen {
        owner: "agent:a".into(),
        timeout_s: 3.0,
        command: String::new(),
        allow_attached: false,
    })
}

// ---------------------------------------------------------------------------
// 情況表
// ---------------------------------------------------------------------------

/// P01（S1、S2、S4）：human 送 `vi x\r` 後離開超過 W，新送到的命令立即回 PENDING，之後不會再執行。
#[test]
fn i364p_stuck_submit_returns_pending() {
    let g = gate_rig();
    let h = &g.h;
    let tx0 = h.wal_tx_payloads().len();
    let th = vi_opened(&g);
    advance_to(h, th + w_ns() + 500 * MS);
    let at = h.clock.mono_ns();
    let resp = submit_resp(h, "printf X", |_| {});
    let id = assert_pending(h, &resp, 10.5, at, "th+W+500 ms");
    // 再推進 2 s：紀錄仍是 pending_human、仍零 agent TX（不排隊、不會再執行）。
    advance_to(h, at + 2 * SEC);
    assert_pending_record(h, &id, 10.5, "再推進 2 s");
    assert_eq!(
        h.wal_tx_payloads()
            .into_iter()
            .skip(tx0)
            .collect::<Vec<_>>(),
        vec![b"vi x\r".to_vec()],
        "只有 human 的 TX"
    );
}

/// P02（S3）：W 邊界。已在等待的命令到期回 BUSY，同一時刻新送到的命令回 PENDING；邊界前 1 ns 送到的命令仍是等待。
#[test]
fn i364p_boundary_waiting_busy_new_pending() {
    let g = gate_rig();
    let h = &g.h;
    let th = vi_opened(&g);
    let a = submit(h, "printf A");
    advance_to(h, th + w_ns() - 1);
    let b_resp = submit_resp(h, "printf B", |_| {});
    assert_accepted_resp(&b_resp, "B：th+W−1 ns");
    let b = cmd_id_of(&b_resp);
    assert_waiting(h, &a, "A：th+W−1 ns");
    assert_waiting(h, &b, "B：th+W−1 ns");
    advance_to(h, th + w_ns());
    assert_busy(h, &a, "A：th+W", th + w_ns());
    assert_busy(h, &b, "B：th+W", th + w_ns());
    wait_arbitration(h, &a, "expired");
    wait_arbitration(h, &b, "expired");
    let at = h.clock.mono_ns();
    let c_resp = submit_resp(h, "printf C", |_| {});
    assert_pending(h, &c_resp, 10.0, at, "C：th+W");
}

/// P03（S1、S3，守門列）：human 仍有輸入（間隔 < W）時不算卡住，命令照第一張等待，到期回 BUSY。
#[test]
fn i364p_recent_human_tx_not_stuck() {
    let g = gate_rig();
    let h = &g.h;
    let th = vi_opened(&g);
    advance_to(h, th + 9 * SEC);
    g.human(b"j");
    advance_to(h, th + w_ns() + SEC);
    let resp = submit_resp(h, "printf X", |_| {});
    assert_accepted_resp(&resp, "th+W+1 s");
    let id = cmd_id_of(&resp);
    assert_waiting(h, &id, "th+W+1 s");
    let deadline = th + 9 * SEC + w_ns();
    advance_to(h, deadline - 1);
    assert_waiting(h, &id, "th+9 s+W−1 ns");
    advance_to(h, deadline);
    assert_busy(h, &id, "th+9 s+W", deadline);
    wait_arbitration(h, &id, "expired");
}

/// P04（S2）：所有受管模式（background、completion_regex、expect_reboot）卡住時都回 PENDING、零 TX。
#[test]
fn i364p_all_managed_modes_pending() {
    let g = gate_rig();
    let h = &g.h;
    let th = vi_opened(&g);
    advance_to(h, th + w_ns() + MS);
    let at = h.clock.mono_ns();
    let bg = submit_resp(h, "printf X", |req| req.mode = "background".into());
    assert_pending(h, &bg, 10.001, at, "background");
    let regex = submit_resp(h, "printf __M__", |req| {
        req.completion_regex = Some("__M__".into())
    });
    assert_pending(h, &regex, 10.001, at, "completion_regex");
    let reboot = submit_resp(h, "reboot", |req| req.expect_reboot = true);
    assert_pending(h, &reboot, 10.001, at, "expect_reboot");
    assert_eq!(
        reboot.get("expect_reboot"),
        Some(&PyValue::Bool(true)),
        "{reboot:?}"
    );
    advance_to(h, at + 900 * MS);
    for resp in [&bg, &regex, &reboot] {
        let id = cmd_id_of(resp);
        assert!(
            cmd_tx_rows(h, &id).is_empty(),
            "PENDING 命令零 TX：{resp:?}"
        );
    }
}

/// P05（S2、第一張 R4）：可信 human 的提交不受管：卡住時也不是 PENDING，照第一張不等待即送出。
///
/// 可信 human 的提交方式取 `session_core_lease.rs` 的 `wp61_trusted_rpc`（RPC bare `human` 經 service 正規化後的
/// 形狀：`source=human:cli`、`trusted_human=true`）。raw owner console 的 human mirror lease 在時，可信 human 的
/// 非 interactive 命令依既有 execute-time lease 規則回 SESSION_INTERACTIVE_BUSY（與閘門無關），故先比照第一張 G14
/// 以 interactive_close 關閉 mirror lease（console 保留；human 行不受影響，仍為卡住）。
#[test]
fn i364p_trusted_human_not_pending() {
    let g = gate_rig();
    let h = &g.h;
    let th = vi_opened(&g);
    advance_to(h, th + w_ns() + MS);
    let closed = h.request(SessionRequest::InteractiveClose {
        interactive_id: g.human_lease.clone(),
    });
    assert_eq!(closed.get("ok"), Some(&PyValue::Bool(true)), "{closed:?}");
    assert!(
        h.rx.human_lines_open_for_test() > 0,
        "關閉 mirror lease 不結束 human 行（仍為卡住）"
    );
    let at = h.clock.mono_ns();
    let resp = submit_resp(h, "printf X", |req| {
        req.source = "human:cli".into();
        req.trusted_human = true;
    });
    assert_accepted_resp(&resp, "可信 human");
    let id = cmd_id_of(&resp);
    wait_agent_tx(h, &id);
    assert_eq!(h.clock.mono_ns(), at, "可信 human 不等待即送出");
    let record = reply_and_finish(h, &id, R);
    assert_eq!(
        record.get("status"),
        Some(&PyValue::from("done")),
        "{record:?}"
    );
    assert_eq!(stdout_of(&record), "X", "{record:?}");
    assert_no_arbitration(h, &id, "可信 human");
}

/// interactive_open 回應中可比較的部分（去掉每次不同的 lease id 與 session 快照），依鍵排序。
fn lease_shape(resp: &PyDict) -> Vec<(String, PyValue)> {
    let mut shape: Vec<(String, PyValue)> = resp
        .0
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "interactive_id" | "session"))
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    shape.sort_by(|a, b| a.0.cmp(&b.0));
    shape
}

fn lease_id_of(resp: &PyDict) -> String {
    resp.get("interactive_id")
        .and_then(PyValue::as_str)
        .expect("interactive_open 回應應含 interactive_id")
        .to_string()
}

/// #53 soft preempt 取得的 agent lease，照既有 soft preempt 測試的斷言方式（`ok:true`、`soft_preempted:true`、
/// `recovery_mode:false`），並確認回應除 `interactive_id` 與 `session` 外沒有其他鍵。回傳 lease id。
fn assert_soft_preempted(resp: &PyDict, what: &str) -> String {
    assert_eq!(
        lease_shape(resp),
        vec![
            ("ok".to_string(), PyValue::Bool(true)),
            ("recovery_mode".to_string(), PyValue::Bool(false)),
            ("soft_preempted".to_string(), PyValue::Bool(true)),
        ],
        "{what}：{resp:?}"
    );
    assert!(resp.get("session").is_some(), "{what}：{resp:?}");
    lease_id_of(resp)
}

/// raw owner console 的 human lease 在時，interactive_open 不開 lease 的回應：SESSION_INTERACTIVE_BUSY，帶該 human
/// lease 的 id。
fn human_lease_busy(g: &GateRig) -> PyDict {
    let mut busy = PyDict::new();
    busy.insert("ok", PyValue::Bool(false));
    busy.insert("error_code", PyValue::from("SESSION_INTERACTIVE_BUSY"));
    busy.insert(
        "interactive_session_id",
        PyValue::from(g.human_lease.clone()),
    );
    busy
}

/// P06（S5，編排者更正第 7 點）：human 行在途但未卡住時 interactive_open 回 SESSION_BUSY；卡住後（th+W+1 ms，
/// human 最後一次鍵入仍在 `HUMAN_ACTIVE_WINDOW_S` 內）以 #53 soft preempt 取得 lease。agent 以 lease 送 `:q\r`、
/// 板子回 prompt 後 human 行結案，關閉 lease 後的命令不是 PENDING、不等待。
#[test]
fn i364p_interactive_open_allowed_when_stuck() {
    let g = gate_rig();
    let h = &g.h;
    let th = vi_opened(&g);
    // th+W−1 ns：未卡住，閘門照第一張 R7 拒絕。
    advance_to(h, th + w_ns() - 1);
    let tx0 = h.wal_tx_payloads().len();
    let busy = interactive_open_agent(h);
    assert_eq!(
        busy.get("ok"),
        Some(&PyValue::Bool(false)),
        "th+W−1 ns：{busy:?}"
    );
    assert_eq!(
        busy.get("error_code"),
        Some(&PyValue::from("SESSION_BUSY")),
        "th+W−1 ns：{busy:?}"
    );
    assert_eq!(
        busy.get("detail")
            .and_then(|d| d.get("reason"))
            .and_then(PyValue::as_str),
        Some("human_line_in_flight"),
        "th+W−1 ns：{busy:?}"
    );
    assert!(
        busy.get("interactive_session_id").is_none() && busy.get("interactive_id").is_none(),
        "th+W−1 ns：不得開 lease：{busy:?}"
    );
    let _ = h.get_state();
    assert_eq!(h.wal_tx_payloads().len(), tx0, "th+W−1 ns：零 TX");

    // th+W+1 ms：卡住，soft preempt 不受 human 活躍視窗阻擋。
    advance_to(h, th + w_ns() + MS);
    assert!(
        h.rx.human_lines_open_for_test() > 0,
        "human 行仍在途（卡住），不是因結案而放行"
    );
    let opened = interactive_open_agent(h);
    let lease = assert_soft_preempted(&opened, "th+W+1 ms 卡住後應以 soft preempt 取得 lease");

    // agent 以 lease 送 `:q\r`，板子其後 1 ms 回 prompt：human 行依第一張 R2 結案。不斷言結案的確切時刻
    // （C7），推進到 prompt 之後 900 ms 再斷言（agent lease 的 3 s 期限尚未到）。
    let sent = h.request(SessionRequest::InteractiveSend {
        interactive_id: lease.clone(),
        data: ":q\r".into(),
        encoding: "plain".into(),
    });
    assert_eq!(sent.get("ok"), Some(&PyValue::Bool(true)), "{sent:?}");
    wait_tx(h, b":q\r");
    advance_tick(h, Duration::from_millis(1));
    let t_p = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
    advance_to(h, t_p + 900 * MS);
    assert_eq!(
        h.rx.human_lines_open_for_test(),
        0,
        "prompt 出現後 human 行結案"
    );
    let closed = h.request(SessionRequest::InteractiveClose {
        interactive_id: lease,
    });
    assert_eq!(closed.get("ok"), Some(&PyValue::Bool(true)), "{closed:?}");

    let resp = submit_resp(h, "printf X", |_| {});
    assert_accepted_resp(&resp, "關閉 lease 之後");
    let id = cmd_id_of(&resp);
    let t_s = h.clock.mono_ns();
    advance_to(h, t_s + 900 * MS);
    wait_agent_tx(h, &id);
    let record = reply_and_finish(h, &id, R);
    assert_eq!(
        record.get("status"),
        Some(&PyValue::from("done")),
        "{record:?}"
    );
    assert_eq!(stdout_of(&record), "X", "{record:?}");
    assert_no_arbitration(h, &id, "關閉 lease 之後的命令");
}

/// P07（S1、S5；補第一張未測的規則）：interactive_send 的位元組不更新「最後一次 human TX」。卡住後於 th+W+1 ms
/// 以 soft preempt 取得 lease、th+W+2 ms 以 interactive_send 送 `j`（沒有終止符，板子不回 prompt），th+W+3 ms 在
/// lease 仍開著時提交的命令回 PENDING，`idle_s` 從 human 的 TX 起算（若 interactive_send 重計 W，命令會改為等待中）。
#[test]
fn i364p_interactive_send_does_not_reset_idle() {
    let g = gate_rig();
    let h = &g.h;
    let th = vi_opened(&g);
    let ta = th + w_ns() + MS;
    advance_to(h, ta);
    let opened = interactive_open_agent(h);
    let lease = assert_soft_preempted(&opened, "th+W+1 ms 卡住後應以 soft preempt 取得 lease");
    advance_to(h, ta + MS);
    let sent = h.request(SessionRequest::InteractiveSend {
        interactive_id: lease,
        data: "j".into(),
        encoding: "plain".into(),
    });
    assert_eq!(sent.get("ok"), Some(&PyValue::Bool(true)), "{sent:?}");
    wait_tx(h, b"j");
    advance_to(h, ta + 2 * MS);
    let at = h.clock.mono_ns();
    let resp = submit_resp(h, "printf X", |_| {});
    assert_pending(h, &resp, 10.003, at, "lease 仍開著時提交");
}

/// P16（編排者更正第 7 點，守門：不卡住時照舊）：沒有 human 行、也沒有半行（human 只送 Ctrl-U）時 #53 不變。human
/// 最後一次鍵入後 `HUMAN_ACTIVE_WINDOW_S`（60 s，含邊界）內 interactive_open 回 SESSION_INTERACTIVE_BUSY（帶 human
/// lease 的 id、零 TX），超過後才以 soft preempt 取得 lease。tj+W+1 ms 是 human 行在途時已算卡住的時點。
/// issue 264：不含終止符的一般按鍵（原本的 `j`）會開啟半行（H1），tj+W+1 ms 即算卡住而放行（H2），故改送不開
/// human 行、也不開半行的 Ctrl-U（H3(a)），斷言不變。
#[test]
fn i364p_no_line_keeps_human_active_window() {
    let g = gate_rig();
    let h = &g.h;
    let tj = g.human(b"\x15");
    assert_eq!(
        h.rx.human_lines_open_for_test(),
        0,
        "不含終止符的按鍵不開 human 行"
    );

    advance_to(h, tj + w_ns() + MS);
    let tx0 = h.wal_tx_payloads().len();
    let busy = interactive_open_agent(h);
    assert_eq!(busy, human_lease_busy(&g), "tj+W+1 ms：human 仍視為活躍");
    let _ = h.get_state();
    assert_eq!(h.wal_tx_payloads().len(), tx0, "tj+W+1 ms：零 TX");
    assert_eq!(
        h.rx.human_lines_open_for_test(),
        0,
        "tj+W+1 ms：仍沒有 human 行"
    );

    // 超過 human 活躍視窗 1 s。
    let past_active = (HUMAN_ACTIVE_WINDOW_S * 1e9) as u64 + SEC;
    advance_to(h, tj + past_active);
    let opened = interactive_open_agent(h);
    assert_soft_preempted(&opened, "human 活躍視窗之後應以 soft preempt 取得 lease");
}

/// P17（編排者更正第 7 點，守門：卡住時放寬的其餘條件不變）：卡住時請求者為 `human:` 開頭的 owner，
/// interactive_open 不 soft preempt，回應與修改前相同（既有 human lease 的 SESSION_INTERACTIVE_BUSY），零 TX，
/// human 仍為 raw owner。
#[test]
fn i364p_stuck_human_requester_not_preempted() {
    let g = gate_rig();
    let h = &g.h;
    let th = vi_opened(&g);
    advance_to(h, th + w_ns() + MS);
    assert!(
        h.rx.human_lines_open_for_test() > 0,
        "human 行仍在途（卡住）"
    );
    let tx0 = h.wal_tx_payloads().len();
    let resp = h.request(SessionRequest::InteractiveOpen {
        owner: "human:i364-other".into(),
        timeout_s: 3.0,
        command: String::new(),
        allow_attached: false,
    });
    assert_eq!(resp, human_lease_busy(&g), "卡住時 human: 請求者");
    let _ = h.get_state();
    assert_eq!(h.wal_tx_payloads().len(), tx0, "零 TX");
    // human 仍為 raw owner：按鍵不推進時鐘即送出（沒有進 DeferredBuffer）。
    let at = h.clock.mono_ns();
    assert_eq!(g.human(b"j"), at, "human 仍為 raw owner");
}

/// P08（第一張 R1，補未測的規則）：interactive_send 的終止符不開啟 human 行。
#[test]
fn i364p_interactive_send_terminator_opens_no_line() {
    let g = gate_rig();
    let h = &g.h;
    let opened = interactive_open_agent(h);
    assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "{opened:?}");
    let lease = opened
        .get("interactive_id")
        .and_then(PyValue::as_str)
        .expect("lease id")
        .to_string();
    let sent = h.request(SessionRequest::InteractiveSend {
        interactive_id: lease.clone(),
        data: "ls\r".into(),
        encoding: "plain".into(),
    });
    assert_eq!(sent.get("ok"), Some(&PyValue::Bool(true)), "{sent:?}");
    wait_tx(h, b"ls\r");
    let closed = h.request(SessionRequest::InteractiveClose {
        interactive_id: lease,
    });
    assert_eq!(closed.get("ok"), Some(&PyValue::Bool(true)), "{closed:?}");
    let resp = submit_resp(h, "printf X", |_| {});
    assert_accepted_resp(&resp, "interactive_send 之後");
    let id = cmd_id_of(&resp);
    let t_s = h.clock.mono_ns();
    advance_to(h, t_s + 900 * MS);
    wait_agent_tx(h, &id);
    let record = reply_and_finish(h, &id, R);
    assert_eq!(
        record.get("status"),
        Some(&PyValue::from("done")),
        "{record:?}"
    );
    assert_no_arbitration(h, &id, "interactive_send 之後的命令");
}

/// P09（第一張 R1，補未測的規則）：一次 TX 的相鄰 CR LF 只開 1 條 human 行，一個 prompt 就結案。
#[test]
fn i364p_crlf_counts_one_line() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"ls\r\n");
    advance_tick(h, Duration::from_micros(500));
    let id = submit(h, "printf X");
    advance_to(h, th + MS - 1);
    assert_waiting(h, &id, "th+1 ms−1 ns");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"ls\r\nf\r\nroot@t:/# ");
    advance_to(h, th + 900 * MS);
    wait_agent_tx(h, &id);
    let record = reply_and_finish(h, &id, R);
    assert_eq!(
        record.get("status"),
        Some(&PyValue::from("done")),
        "{record:?}"
    );
}

fn assert_self_test_busy(h: &ActorRig, what: &str) {
    let tx0 = h.wal_tx_payloads().len();
    let result = h.request(SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    });
    assert_eq!(
        result.get("ok"),
        Some(&PyValue::Bool(false)),
        "{what}：{result:?}"
    );
    assert_eq!(
        result.get("error_code"),
        Some(&PyValue::from("SESSION_BUSY")),
        "{what}：{result:?}"
    );
    assert_eq!(
        result.get("recommended_action"),
        Some(&PyValue::from("wait")),
        "{what}：{result:?}"
    );
    let mut detail = PyDict::new();
    detail.insert("reason", PyValue::from("human_line_in_flight"));
    assert_eq!(
        result.get("detail"),
        Some(&PyValue::Dict(detail)),
        "{what}：{result:?}"
    );
    let _ = h.get_state();
    assert_eq!(h.wal_tx_payloads().len(), tx0, "{what}：零 probe TX");
}

/// P10（S6，守門列）：卡住時 self-test、file.push、file.pull 仍回 SESSION_BUSY（human_line_in_flight）、零 TX。
#[test]
fn i364p_self_test_and_file_transfer_busy_when_stuck() {
    use support::file_transfer_session::{pull_req, push_req};
    let g = gate_rig();
    let h = &g.h;
    let th = vi_opened(&g);
    advance_to(h, th + w_ns() + MS);
    assert_self_test_busy(h, "self-test");
    for (what, req) in [
        (
            "file.push",
            push_req("/tmp/i364p-local", "/tmp/i364p-remote"),
        ),
        (
            "file.pull",
            pull_req("/tmp/i364p-remote", Some("/tmp/i364p-local")),
        ),
    ] {
        let tx0 = h.wal_tx_payloads().len();
        let result = h.request(SessionRequest::FileTransfer(req));
        assert_eq!(
            result.get("ok"),
            Some(&PyValue::Bool(false)),
            "{what}：{result:?}"
        );
        assert_eq!(
            result.get("error_code"),
            Some(&PyValue::from("SESSION_BUSY")),
            "{what}：{result:?}"
        );
        let reason = result
            .get("detail")
            .and_then(|d| d.get("reason"))
            .and_then(PyValue::as_str);
        assert_eq!(reason, Some("human_line_in_flight"), "{what}：{result:?}");
        let _ = h.get_state();
        assert_eq!(h.wal_tx_payloads().len(), tx0, "{what}：零 TX");
    }
}

/// P11（S2、第一張 R3）：卡住時的 PENDING 命令不受 recover 影響；recover 結清 human 行後新命令不等待。
#[test]
fn i364p_recover_clears_stuck() {
    let g = gate_rig();
    let h = &g.h;
    let th = vi_opened(&g);
    advance_to(h, th + w_ns() + MS);
    let at = h.clock.mono_ns();
    let a_resp = submit_resp(h, "printf A", |_| {});
    let a = assert_pending(h, &a_resp, 10.001, at, "A");
    let _ = h.dev.take_tx();
    h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let reply = h.request_async(SessionRequest::Recover {
        timeout_s: 2.0,
        force: false,
    });
    let recovered = reply
        .recv_timeout(Duration::from_secs(5))
        .expect("recover 應回覆")
        .expect("recover 不應穿越例外");
    assert_eq!(
        recovered.get("error_code"),
        Some(&PyValue::from("PROMPT_TIMEOUT_RECOVERED")),
        "{recovered:?}"
    );
    let t_b = h.clock.mono_ns();
    let b_resp = submit_resp(h, "printf X", |_| {});
    assert_accepted_resp(&b_resp, "recover 後的 B");
    let b = cmd_id_of(&b_resp);
    wait_agent_tx(h, &b);
    assert_eq!(h.clock.mono_ns(), t_b, "recover 後新命令不等待");
    let record = reply_and_finish(h, &b, R);
    assert_eq!(
        record.get("status"),
        Some(&PyValue::from("done")),
        "{record:?}"
    );
    assert_no_arbitration(h, &b, "recover 後的 B");
    assert_pending_record(h, &a, 10.001, "recover 之後的 A");
}

/// P12（S1、第一張 R2）：卡住時板子自己發布 prompt（human 的程式自行結束），human 行結案，之後的命令不等待。
#[test]
fn i364p_prompt_ends_stuck() {
    let g = gate_rig();
    let h = &g.h;
    let th = vi_opened(&g);
    advance_to(h, th + w_ns() + MS);
    let t_p = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
    // 不斷言 human 行結案的確切時刻（C7）：推進到 prompt 之後 900 ms 再提交。
    advance_to(h, t_p + 900 * MS);
    let resp = submit_resp(h, "printf X", |_| {});
    assert_accepted_resp(&resp, "prompt 之後");
    let id = cmd_id_of(&resp);
    let t_s = h.clock.mono_ns();
    advance_to(h, t_s + 900 * MS);
    wait_agent_tx(h, &id);
    let record = reply_and_finish(h, &id, R);
    assert_eq!(
        record.get("status"),
        Some(&PyValue::from("done")),
        "{record:?}"
    );
    assert_eq!(stdout_of(&record), "X", "{record:?}");
    assert_no_arbitration(h, &id, "prompt 之後的命令");
}

/// P15（S2 終態）：`pending_human` 是終態。command.cancel 對它的回應與對已 `done` 的命令相同、不改寫紀錄；
/// detach 再 attach 的佇列沖刷也不改寫它。
#[test]
fn i364p_pending_is_terminal() {
    let g = gate_rig();
    let h = &g.h;
    // D：human 行開啟前提交並完成。
    let d = submit(h, "printf X");
    wait_agent_tx(h, &d);
    let record = reply_and_finish(h, &d, R);
    assert_eq!(
        record.get("status"),
        Some(&PyValue::from("done")),
        "D：{record:?}"
    );

    let th = vi_opened(&g);
    advance_to(h, th + w_ns() + MS);
    let at = h.clock.mono_ns();
    let a_resp = submit_resp(h, "printf A", |_| {});
    let a = assert_pending(h, &a_resp, 10.001, at, "A");
    let before = h.command_get(&a);

    // daemon 的 command.cancel：先改登錄表紀錄，成功時才通知 actor 移出佇列（service.rs 的寫法）。
    let registry = h.op_ctx_for_test().registry;
    let cancel_a = registry.cancel(&a, "wall-rig");
    let cancel_d = registry.cancel(&d, "wall-rig");
    let without_id = |resp: &PyDict| -> Vec<(String, PyValue)> {
        resp.0
            .iter()
            .filter(|(k, _)| k.as_str() != "cmd_id")
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    };
    assert_eq!(
        without_id(&cancel_a),
        without_id(&cancel_d),
        "cancel 對 pending_human 與 done 的回應形狀應相同：A={cancel_a:?} D={cancel_d:?}"
    );
    assert_eq!(
        cancel_a.get("cmd_id"),
        Some(&PyValue::from(a.as_str())),
        "{cancel_a:?}"
    );
    if cancel_a.get("ok") == Some(&PyValue::Bool(true)) {
        let _ = h.request(SessionRequest::CancelQueued { cmd_id: a.clone() });
    }
    assert_eq!(
        h.command_get(&a),
        before,
        "cancel 不得改寫 pending_human 紀錄"
    );

    // detach 再 attach 回 READY（寫法同第一張 G09）。
    let _ = h.dev.take_tx();
    h.dev.on_tx_reply(b"\n", READY_PROMPT.as_bytes());
    let cleared = h.request(SessionRequest::Clear);
    assert_eq!(cleared.get("ok"), Some(&PyValue::Bool(true)), "{cleared:?}");
    h.wait_state("READY");
    h.wait_for("重新 READY 的 prompt 已發布", |h| {
        h.rx.snapshot_from(0).text.ends_with(READY_PROMPT)
    });
    let after = h.command_get(&a);
    assert_ne!(
        after.get("error_code"),
        Some(&PyValue::from("FLUSHED_BY_RECOVERY")),
        "{after:?}"
    );
    assert_eq!(after, before, "detach／attach 不得改寫 pending_human 紀錄");
}
