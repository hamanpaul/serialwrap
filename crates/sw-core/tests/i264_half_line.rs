//! issue 264 半行閘門（0.5.2，OD-120、OD-122、OD-126）：human 在 raw console 打到一半、還沒按 Enter 的半行早已送到
//! 板子；半行在途時視同 human 行在途，agent 命令等待、到期、卡住（pending_human）與立即忙碌的規則全部沿用，並以
//! Ctrl-U、Ctrl-C 之後的 prompt、程式結束後 200 ms 的判定、agent 以 interactive_send 清行等方式結束半行。
//!
//! 共同約定（沿用 `i364_gate.rs`）：
//! - 一律使用 `ActorRig::new_with_controlled_clock`，FakeClock 只由測試以 `advance` 加 `ControlEvent::Tick` 推進；
//!   只等明確事件（`wait_tx`、`inject_rx_reader_processed`、RPC 回覆、命令紀錄），不以牆鐘 sleep 等待。
//! - 每個測試台建立後以 `set_line_quiet_override_for_test(None)` 清除靜置覆寫。
//! - raw owner console 的按鍵經以 `h.clock` 建立的 hub 送入 actor。
//! - 開閘與完成一律把時鐘推進到條件成立後 900 ms 以上再斷言；W、Cmax 的到期邊界與 H3(d) 的 200 ms 例外，
//!   精確斷言邊界前 1 ns 仍在等待。
//! - 凡斷言 `command_human_arbitration` META，都以 `contracts/wal_meta_events.schema.json` 驗證。

#![cfg(feature = "test-fakes")]

mod common;
mod support;

use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Duration;

use common::repo_path;
use support::*;
use sw_core::human_console::hub::{spawn_hub_with, HubCmd, HubHandle};
use sw_core::mailbox::{ControlEvent, DetachReason};
use sw_core::session_core::{PtyInfo, SessionRequest};
use sw_pal::fakes::console::{FakeConsoleFactory, FakeConsoleRef, FakeIo};
use sw_pal::traits::Clock;
use sw_proto::pycompat::iso_utc_now;
use sw_proto::pyjson::{loads, PyDict, PyValue};

const READY_PROMPT: &str = "root@t:/# ";
/// R6：最後一次 human TX 起算的等待上限。
const W: Duration = Duration::from_secs(10);
/// agent 預設命令 `printf X` 的回應批。
const R: &[u8] = b"printf X\r\nX\r\nroot@t:/# ";
const NOISE_PERIOD: Duration = Duration::from_millis(45);
const MS: u64 = 1_000_000;
const SEC: u64 = 1_000_000_000;
const HUMAN: &str = "i264-human";
const ARBITRATION: &str = "command_human_arbitration";

// ---------------------------------------------------------------------------
// 測試台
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
        assert_eq!(attach.get("ok"), Some(&PyValue::Bool(true)), "console attach：{attach:?}");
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
        human_via(&self.h, &self.console, bytes)
    }
}

/// 指定 console 送出 human 按鍵，等該次 TX 寫進 WAL（以筆數判斷，同內容可重複送）且 writer 回報完成。
fn human_via(h: &ActorRig, console: &FakeConsoleRef, bytes: &[u8]) -> u64 {
    let before = tx_count(h, bytes);
    let at = h.clock.mono_ns();
    console.push_input(bytes);
    h.wait_for("human TX 寫出", |h| tx_count(h, bytes) > before);
    // WAL 寫入早於 writer 回報完成。假時鐘在回報之前就往前跳，等於寫入延遲了數秒：BC-22 在寫入進行中不結清
    // `pending_human`，之後的命令會保守地不回 `done`。刻意停在回報之前的交錯另由 `hold_next_tx` 安排。
    h.wait_for("human TX 回報完成", |h| h.rx.human_in_flight_for_test() == 0);
    assert_eq!(h.clock.mono_ns(), at, "human TX 前時鐘不得被推進");
    at
}

fn tx_count(h: &ActorRig, payload: &[u8]) -> usize {
    h.wal_tx_payloads().iter().filter(|p| p.as_slice() == payload).count()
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

/// 雜訊批第 k 筆：`KDBG:tick:k\r\n`。
fn noise(k: usize) -> String {
    format!("KDBG:tick:{k}\r\n")
}

/// 每 45 ms 一批的雜訊排程：`advance_to` 會依序發布所有到期的雜訊批再推進到目標時刻。
struct Noise {
    next_at: u64,
    k: usize,
}

impl Noise {
    fn starting(first_at: u64, first_k: usize) -> Noise {
        Noise { next_at: first_at, k: first_k }
    }

    fn advance_to(&mut self, h: &ActorRig, at: u64) {
        while self.next_at <= at {
            advance_to(h, self.next_at);
            h.inject_rx_reader_processed(noise(self.k).as_bytes());
            self.k += 1;
            self.next_at += NOISE_PERIOD.as_nanos() as u64;
        }
        advance_to(h, at);
    }
}

fn submit(h: &ActorRig, cmd: &str) -> String {
    h.submit_with(cmd, |req| req.timeout_s = 2.0)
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
    assert_eq!(record.get("status"), Some(&PyValue::from("accepted")), "{what}：{record:?}");
    assert!(is_null(record.get("started_at")), "{what}：started_at 應為 null：{record:?}");
    assert!(is_null(record.get("done_at")), "{what}：done_at 應為 null：{record:?}");
    let tx = cmd_tx_rows(h, id);
    assert!(tx.is_empty(), "{what}：等待中不得有此命令的 TX：{tx:?}");
    let decisions = metas_of(h, id, "command_prompt_decision");
    assert!(decisions.is_empty(), "{what}：等待中不得有 command_prompt_decision：{decisions:?}");
}

/// 「BUSY」（R6 的結束形狀）：status=error、error_code=SESSION_BUSY、detail={"reason":"human_line_in_flight"}、
/// started_at=null、done_at 為到期時刻、零 TX、不寫完成 META（只允許 command_human_arbitration）。
///
/// `deadline` 為 R6 的到期時刻（單調 ns）；呼叫端都在時鐘恰好推到 `deadline` 時斷言，期望的 done_at 取同一個受控
/// 時鐘在該時刻的 wall 時間（`FakeClock::wall_unix_us`，隨 `advance` 推進），以 `iso_utc_now` 格式化。
fn assert_busy(h: &ActorRig, id: &str, what: &str, deadline: u64) -> PyDict {
    let record = h.wait_done(id);
    assert_eq!(record.get("status"), Some(&PyValue::from("error")), "{what}：{record:?}");
    assert_eq!(record.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{what}：{record:?}");
    let mut detail = PyDict::new();
    detail.insert("reason", PyValue::from("human_line_in_flight"));
    assert_eq!(record.get("detail"), Some(&PyValue::Dict(detail)), "{what}：{record:?}");
    assert!(is_null(record.get("started_at")), "{what}：started_at 應為 null：{record:?}");
    assert_eq!(h.clock.mono_ns(), deadline, "{what}：BUSY 須在時鐘恰為到期時刻時斷言");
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
    record
}

/// 等此命令恰有一筆 arbitration META，並以契約 schema 驗證；回傳 meta。
fn wait_arbitration(h: &ActorRig, id: &str, outcome: &str) -> PyDict {
    h.wait_for("command_human_arbitration META 寫出", |h| !metas_of(h, id, ARBITRATION).is_empty());
    let metas = metas_of(h, id, ARBITRATION);
    assert_eq!(metas.len(), 1, "每筆等待過的命令恰一筆 arbitration META：{metas:?}");
    let meta = metas[0].clone();
    assert_arbitration_schema(&meta);
    assert_eq!(meta.get("cmd_id"), Some(&PyValue::from(id)), "{meta:?}");
    assert_eq!(meta.get("outcome"), Some(&PyValue::from(outcome)), "{meta:?}");
    let started = meta.get("wait_started_mono_ns").and_then(PyValue::as_i64).expect("整數");
    let ended = meta.get("wait_ended_mono_ns").and_then(PyValue::as_i64).expect("整數");
    assert!(ended >= started, "等待結束不得早於開始：{meta:?}");
    meta
}

fn assert_no_arbitration(h: &ActorRig, id: &str, what: &str) {
    let _ = h.get_state();
    let metas = metas_of(h, id, ARBITRATION);
    assert!(metas.is_empty(), "{what}：不得有 arbitration META：{metas:?}");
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
    assert_eq!(entry.get("additionalProperties"), Some(&PyValue::Bool(false)));
    for (key, value) in meta.0.iter() {
        let Some(PyValue::Dict(prop)) = props.get(key) else {
            panic!("額外鍵 {key} 違反 additionalProperties:false：{meta:?}");
        };
        if let Some(constant) = prop.get("const") {
            assert_eq!(value, constant, "{key} 應為 const");
        }
        if let Some(PyValue::List(allowed)) = prop.get("enum") {
            assert!(allowed.contains(value), "{key}={value:?} 不在 enum {allowed:?}");
        }
        let types: Vec<String> = match prop.get("type") {
            Some(PyValue::Str(t)) => vec![t.to_string()],
            Some(PyValue::List(ts)) => ts.iter().filter_map(PyValue::as_str).map(str::to_string).collect(),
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
                types.iter().any(|t| t == kind || (t == "number" && kind == "integer")),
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
    cmd_tx_rows(h, id)[0].get("seq").and_then(PyValue::as_i64).expect("WAL seq")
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

/// WAL 的 TX payload（自第 n 筆起）。
fn tx_since(h: &ActorRig, n: usize) -> Vec<Vec<u8>> {
    h.wal_tx_payloads().into_iter().skip(n).collect()
}

/// H3(d) 的判定等待（常數，不可設定）。
const SETTLE: u64 = 200 * MS;

/// issue 415（BC-27）：閘門的靜置 Q，取自 `line_quiet.rs`（測試台為 115200 8N1）。
fn q_ns() -> u64 {
    sw_core::line_quiet::quiet_ns(115_200, 8, false, 1)
}
const PENDING_HUMAN: &str = "pending_human";

fn w_ns() -> u64 {
    W.as_nanos() as u64
}

/// 送出 `command.submit`（timeout_s 預設 2.0），回傳完整回應。
fn submit_resp(h: &ActorRig, cmd: &str) -> PyDict {
    let mut req = agent_submit(cmd);
    req.timeout_s = 2.0;
    let resp = h.request(SessionRequest::Submit(req));
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "submit 應成功：{resp:?}");
    resp
}

fn cmd_id_of(resp: &PyDict) -> String {
    resp.get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("submit 回應應含 cmd_id")
        .to_string()
}

/// 卡住時 `pending_human` 的 `detail`。
fn stuck_detail(idle_s: f64) -> PyValue {
    let mut detail = PyDict::new();
    detail.insert("reason", PyValue::from("human_line_stuck"));
    detail.insert("idle_s", PyValue::from(idle_s));
    detail.insert("recommended_action", PyValue::from("resolve_human_line"));
    PyValue::Dict(detail)
}

/// 「PENDING」（與 `i364_pending.rs` 相同）：回應與紀錄皆為 pending_human、detail 為卡住形狀、零 agent TX、
/// 不寫完成 META，恰一筆 outcome=pending 的 META（兩個 mono 都是提交時刻 `at`、human_client_id 為該 console）。
fn assert_pending(h: &ActorRig, resp: &PyDict, idle_s: f64, at: u64, what: &str) -> String {
    assert_eq!(resp.get("status"), Some(&PyValue::from(PENDING_HUMAN)), "{what}：{resp:?}");
    assert_eq!(resp.get("detail"), Some(&stuck_detail(idle_s)), "{what}：{resp:?}");
    let id = cmd_id_of(resp);
    let _ = h.get_state();
    let record = h.command_get(&id);
    assert_eq!(record.get("status"), Some(&PyValue::from(PENDING_HUMAN)), "{what}：{record:?}");
    assert!(is_null(record.get("started_at")), "{what}：{record:?}");
    assert!(!is_null(record.get("done_at")), "{what}：{record:?}");
    assert!(is_null(record.get("error_code")), "{what}：{record:?}");
    assert_eq!(record.get("detail"), Some(&stuck_detail(idle_s)), "{what}：{record:?}");
    assert!(cmd_tx_rows(h, &id).is_empty(), "{what}：PENDING 命令零 agent TX");
    let other: Vec<String> = meta_events_of(h, &id)
        .into_iter()
        .filter(|event| event != ARBITRATION)
        .collect();
    assert!(other.is_empty(), "{what}：PENDING 不寫完成 META：{other:?}");
    let meta = wait_arbitration(h, &id, "pending");
    assert_eq!(meta.get("wait_started_mono_ns").and_then(PyValue::as_i64), Some(at as i64), "{what}：{meta:?}");
    assert_eq!(meta.get("wait_ended_mono_ns").and_then(PyValue::as_i64), Some(at as i64), "{what}：{meta:?}");
    assert_eq!(meta.get("human_client_id"), Some(&PyValue::from(HUMAN)), "{what}：{meta:?}");
    id
}

/// 「不是 PENDING」：回應 status=accepted、沒有 detail。
fn assert_accepted_resp(resp: &PyDict, what: &str) {
    assert_eq!(resp.get("status"), Some(&PyValue::from("accepted")), "{what}：{resp:?}");
    assert!(resp.get("detail").is_none(), "{what}：accepted 回應不得帶 detail：{resp:?}");
}

/// 提交後不等待：時鐘不推進即送出 agent TX，且沒有 arbitration META；R 之後 status=done。回傳完成紀錄。
fn submit_not_waiting_done(h: &ActorRig, what: &str) -> PyDict {
    let at = h.clock.mono_ns();
    let resp = submit_resp(h, "printf X");
    assert_accepted_resp(&resp, what);
    let id = cmd_id_of(&resp);
    wait_agent_tx(h, &id);
    assert_eq!(h.clock.mono_ns(), at, "{what}：新命令不需等待即送出");
    assert_no_arbitration(h, &id, what);
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{what}：{record:?}");
    assert_no_arbitration(h, &id, what);
    record
}

fn interactive_open_agent(h: &ActorRig) -> PyDict {
    h.request(SessionRequest::InteractiveOpen {
        owner: "agent:a".into(),
        timeout_s: 3.0,
        command: String::new(),
        allow_attached: false,
    })
}

fn lease_id_of(resp: &PyDict) -> String {
    resp.get("interactive_id")
        .and_then(PyValue::as_str)
        .expect("interactive_open 回應應含 interactive_id")
        .to_string()
}

fn interactive_send(h: &ActorRig, lease: &str, data: &str) {
    let sent = h.request(SessionRequest::InteractiveSend {
        interactive_id: lease.to_string(),
        data: data.into(),
        encoding: "plain".into(),
    });
    assert_eq!(sent.get("ok"), Some(&PyValue::Bool(true)), "{sent:?}");
    wait_tx(h, data.as_bytes());
}

fn interactive_close(h: &ActorRig, lease: &str) {
    let closed = h.request(SessionRequest::InteractiveClose {
        interactive_id: lease.to_string(),
    });
    assert_eq!(closed.get("ok"), Some(&PyValue::Bool(true)), "{closed:?}");
}

/// issue 415：同步兩次後回傳 actor 排定中最早的 `HumanGateExpiry` 時刻。
fn human_gate_timer_at(h: &ActorRig) -> Option<u64> {
    let _ = h.get_state();
    let _ = h.get_state();
    h.actor_probe().human_gate_timer_at()
}

/// 同步兩次後回傳（目前排定的 `HumanGateExpiry` 筆數，累計已分派的 `HumanGateExpiry` 次數）。
fn human_gate_timers(h: &ActorRig) -> (usize, usize) {
    let _ = h.get_state();
    let _ = h.get_state();
    let probe = h.actor_probe();
    (
        probe.human_gate_timers_scheduled(),
        probe.entries("HumanGateExpiry").len(),
    )
}

/// HL12／HL14／HL16 的共同前段：human 送 `less f\r`，1 ms 後發布 `less f\r\nline1\r\n(END)`，2 s 後 human 送 `q`
/// （時刻 tq），agent 在 tq+0.5 ms 提交；時鐘停在 tq+1 ms（尚未發布 prompt）。回傳（tq，cmd_id）。
fn less_quit_waiting(g: &GateRig) -> (u64, String) {
    let h = &g.h;
    let t0 = g.human(b"less f\r");
    advance_to(h, t0 + MS);
    h.inject_rx_reader_processed(b"less f\r\nline1\r\n(END)");
    advance_to(h, t0 + MS + 2 * SEC);
    let tq = g.human(b"q");
    advance_to(h, tq + 500_000);
    let id = submit(h, "printf X");
    advance_to(h, tq + MS);
    (tq, id)
}

// ---------------------------------------------------------------------------
// 情況表一
// ---------------------------------------------------------------------------

/// HL01：半行在途時 agent 等待，human 按 Enter、板子回 prompt 後才送出。
#[test]
fn i264_half_line_waits_until_enter() {
    let g = gate_rig();
    let h = &g.h;
    let tx0 = h.wal_tx_payloads().len();
    let th = g.human(b"e");
    advance_to(h, th + MS);
    let id = submit(h, "printf X");
    advance_to(h, th + 2 * SEC - 1);
    assert_waiting(h, &id, "th+2 s−1 ns");
    advance_to(h, th + 2 * SEC);
    g.human(b"\r");
    advance_to(h, th + 2 * SEC + MS);
    h.inject_rx_reader_processed(b"e\r\n-sh: e: not found\r\nroot@t:/# ");
    advance_to(h, th + 2 * SEC + MS + 900 * MS);
    wait_agent_tx(h, &id);
    assert_eq!(
        tx_since(h, tx0),
        vec![b"e".to_vec(), b"\r".to_vec(), b"printf X\n".to_vec()]
    );
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_eq!(stdout_of(&record), "X", "{record:?}");
    wait_arbitration(h, &id, "opened");
}

/// HL02：半行一直沒有結束：th+W 為 SESSION_BUSY、零 agent TX，META 的 human_client_id 為開啟半行的 console。
#[test]
fn i264_half_line_expires_busy() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"e");
    advance_to(h, th + MS);
    let id = submit(h, "printf X");
    advance_to(h, th + w_ns() - 1);
    assert_waiting(h, &id, "th+W−1 ns");
    advance_to(h, th + w_ns());
    assert_busy(h, &id, "th+W", th + w_ns());
    let meta = wait_arbitration(h, &id, "expired");
    assert_eq!(meta.get("human_client_id"), Some(&PyValue::from(HUMAN)), "{meta:?}");
}

/// HL03：半行在途時任何 human TX 都重設 W。
#[test]
fn i264_half_line_timer_resets_on_human_tx() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"e");
    advance_to(h, th + MS);
    let id = submit(h, "printf X");
    advance_to(h, th + w_ns() - 1);
    g.human(b"x");
    advance_to(h, th + 2 * w_ns() - 2);
    assert_waiting(h, &id, "th+2W−2 ns");
    advance_to(h, th + 2 * w_ns() - 1);
    assert_busy(h, &id, "th+2W−1 ns", th + 2 * w_ns() - 1);
    wait_arbitration(h, &id, "expired");
}

/// HL04：半行卡住時回 PENDING；agent 取得 lease 以 interactive_send 送 Ctrl-U 清行（不需任何 RX），關閉 lease
/// 後的命令不等待、R 之後 done。
#[test]
fn i264_half_line_stuck_then_agent_ctrl_u() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"e");
    advance_to(h, th + w_ns() + 500 * MS);
    let at = h.clock.mono_ns();
    let resp = submit_resp(h, "printf X");
    assert_pending(h, &resp, 10.5, at, "th+W+500 ms");
    let opened = interactive_open_agent(h);
    assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "卡住後應取得 lease：{opened:?}");
    let lease = lease_id_of(&opened);
    interactive_send(h, &lease, "\x15");
    interactive_close(h, &lease);
    submit_not_waiting_done(h, "Ctrl-U 清行之後");
}

/// HL05：同 HL04，但 agent 送 Ctrl-C：prompt 發布前仍為 PENDING；prompt 發布、關閉 lease 後的命令不等待。
#[test]
fn i264_half_line_stuck_then_agent_ctrl_c() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"e");
    advance_to(h, th + w_ns() + 500 * MS);
    let at = h.clock.mono_ns();
    let resp = submit_resp(h, "printf X");
    assert_pending(h, &resp, 10.5, at, "th+W+500 ms");
    let opened = interactive_open_agent(h);
    assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "卡住後應取得 lease：{opened:?}");
    let lease = lease_id_of(&opened);
    interactive_send(h, &lease, "\x03");
    let at = h.clock.mono_ns();
    let resp = submit_resp(h, "printf X");
    assert_pending(h, &resp, 10.5, at, "Ctrl-C 之後、prompt 發布之前");
    advance_tick(h, Duration::from_millis(1));
    h.inject_rx_reader_processed(b"^C\r\nroot@t:/# ");
    let _ = h.get_state();
    interactive_close(h, &lease);
    submit_not_waiting_done(h, "Ctrl-C 與 prompt 之後");
}

/// 兩種常見 shell 對 Ctrl-U 的回顯：bash readline 以退格加清到行尾；BusyBox ash 重畫 prompt 再清到螢幕尾。
const CTRL_U_ECHOES: [(&str, &[u8]); 2] = [
    ("readline", b"\x08\x08\x08\x1b[K"),
    ("busybox", b"\rroot@t:/# \x1b[J"),
];

/// 板端已回顯 `abc` 的半行；回傳 human TX 完成的時刻。
fn echoed_half_line(g: &GateRig) -> u64 {
    let th = g.human(b"abc");
    advance_to(&g.h, th + MS);
    g.h.inject_rx_reader_processed(b"abc");
    advance_tick(&g.h, Duration::from_millis(1));
    th
}

/// HL06：human 按 Ctrl-U 清行、板端照 shell 的方式回顯之後，agent 命令不等待，並正常完成。
#[test]
fn i264_ctrl_u_clears_half_line() {
    for (shell, echo) in CTRL_U_ECHOES {
        let g = gate_rig();
        let h = &g.h;
        echoed_half_line(&g);
        g.human(b"\x15");
        advance_tick(h, Duration::from_millis(1));
        h.inject_rx_reader_processed(echo);
        let record = submit_not_waiting_done(h, shell);
        assert_eq!(stdout_of(&record), "X", "{shell}: {record:?}");
    }
}

/// HL04 補列：human 留下已回顯的半行後離開；agent 收到 PENDING，以 interactive_send 送 Ctrl-U 清行，板端回顯之後
/// 重送的命令正常完成。這是文件教 agent 的排除步驟，必須整段走得通。
#[test]
fn i264_agent_ctrl_u_with_shell_echo_then_command_completes() {
    for (shell, echo) in CTRL_U_ECHOES {
        let g = gate_rig();
        let h = &g.h;
        let th = echoed_half_line(&g);
        advance_to(h, th + w_ns() + 500 * MS);
        let at = h.clock.mono_ns();
        let resp = submit_resp(h, "printf X");
        assert_pending(h, &resp, 10.5, at, shell);
        let opened = interactive_open_agent(h);
        assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "{shell}: {opened:?}");
        let lease = lease_id_of(&opened);
        interactive_send(h, &lease, "\x15");
        advance_tick(h, Duration::from_millis(1));
        h.inject_rx_reader_processed(echo);
        let _ = h.get_state();
        interactive_close(h, &lease);
        let record = submit_not_waiting_done(h, shell);
        assert_eq!(stdout_of(&record), "X", "{shell}: {record:?}");
    }
}

/// HL35（H4）：agent 以 interactive_send 送 CR 或 LF，立即結束半行，不必等 RX。
#[test]
fn i264_lease_enter_clears_half_line() {
    for enter in ["\r", "\n"] {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"e");
        advance_to(h, th + w_ns() + 500 * MS);
        let at = h.clock.mono_ns();
        let resp = submit_resp(h, "printf X");
        assert_pending(h, &resp, 10.5, at, "th+W+500 ms");
        let opened = interactive_open_agent(h);
        assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "{enter:?}: {opened:?}");
        let lease = lease_id_of(&opened);
        interactive_send(h, &lease, enter);
        interactive_close(h, &lease);
        submit_not_waiting_done(h, "agent 送 Enter 之後");
    }
}

/// HL36（H4）：interactive_send 送出沒有終止符的位元組不開半行；之後的命令不等待、沒有 arbitration META。
#[test]
fn i264_lease_send_never_opens_half_line() {
    let g = gate_rig();
    let h = &g.h;
    let opened = interactive_open_agent(h);
    assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "{opened:?}");
    let lease = lease_id_of(&opened);
    interactive_send(h, &lease, "abc");
    interactive_close(h, &lease);
    submit_not_waiting_done(h, "agent 送出未終止的字之後");
}

/// HL07：human 在半行上按 Ctrl-C，之後出現 prompt 時半行立即結束。
#[test]
fn i264_ctrl_c_then_prompt_clears_half_line() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"e");
    advance_to(h, th + MS);
    let tc = g.human(b"\x03");
    advance_to(h, tc + 500_000);
    let id = submit(h, "printf X");
    advance_to(h, tc + MS - 1);
    assert_waiting(h, &id, "tc+1 ms−1 ns");
    advance_to(h, tc + MS);
    h.inject_rx_reader_processed(b"^C\r\nroot@t:/# ");
    advance_to(h, tc + MS + 900 * MS);
    wait_agent_tx(h, &id);
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_eq!(stdout_of(&record), "X", "{record:?}");
}

/// HL08：Ctrl-C 之後 prompt 出現之前 human 又送了其他按鍵：這次 Ctrl-C 作廢，半行照一般半行到期。
#[test]
fn i264_ctrl_c_followed_by_key_keeps_half_line() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"e");
    advance_to(h, th + MS);
    let tc = g.human(b"\x03");
    advance_to(h, tc + MS);
    let tl = g.human(b"l");
    h.inject_rx_reader_processed(b"^C\r\nroot@t:/# l");
    advance_to(h, tl + 500_000);
    let id = submit(h, "printf X");
    advance_to(h, tl + w_ns() - 1);
    assert_waiting(h, &id, "tl+W−1 ns");
    advance_to(h, tl + w_ns());
    assert_busy(h, &id, "tl+W", tl + w_ns());
    wait_arbitration(h, &id, "expired");
}

/// HL09：同一次 TX 的 Ctrl-U 之後還有位元組：半行仍在途。
#[test]
fn i264_ctrl_u_with_trailing_bytes_keeps_half_line() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"abc\x15d");
    advance_to(h, th + MS);
    let id = submit(h, "printf X");
    advance_to(h, th + MS + 900 * MS);
    assert_waiting(h, &id, "推進 900 ms 之後");
}

/// HL10（已知限制）：用退格把字全部刪掉仍算半行在途。
#[test]
fn i264_backspace_to_empty_still_half_line() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"ab");
    advance_to(h, th + MS);
    g.human(b"\x7f\x7f");
    advance_to(h, th + 2 * MS);
    let id = submit(h, "printf X");
    advance_to(h, th + 2 * MS + 900 * MS);
    assert_waiting(h, &id, "推進 900 ms 之後");
}

/// HL11（已知限制）：方向鍵叫出歷史命令也算半行在途。
#[test]
fn i264_arrow_up_is_half_line() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"\x1b[A");
    advance_to(h, th + MS);
    let id = submit(h, "printf X");
    advance_to(h, th + MS + 900 * MS);
    assert_waiting(h, &id, "推進 900 ms 之後");
}

// ---------------------------------------------------------------------------
// 情況表二：程式執行中按的鍵（OD-126）
// ---------------------------------------------------------------------------

/// HL12：程式執行中按的 `q` 在 human 行結案後等 200 ms；最後一行只有 prompt，半行結束。
#[test]
fn i264_quit_key_cleared_after_settle() {
    let g = gate_rig();
    let h = &g.h;
    let (tq, id) = less_quit_waiting(&g);
    let tp = tq + MS;
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
    advance_to(h, tp + SETTLE - 1);
    assert_waiting(h, &id, "tp+200 ms−1 ns");
    advance_to(h, tp + SETTLE + 900 * MS);
    wait_agent_tx(h, &id);
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_eq!(stdout_of(&record), "X", "{record:?}");
    wait_arbitration(h, &id, "opened");
}

/// HL13：命令執行中先打好的 `ec` 在 prompt 之後被 shell 重新顯示：半行仍在途，依 W 到期。
#[test]
fn i264_type_ahead_redisplayed_stays_half_line() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"sleep 5\r");
    advance_to(h, th + SEC);
    g.human(b"ec");
    advance_to(h, th + SEC + MS);
    let id = submit(h, "printf X");
    advance_to(h, th + 5 * SEC);
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
    advance_to(h, th + 5 * SEC + 2 * MS);
    h.inject_rx_reader_processed(b"ec");
    advance_to(h, th + 5 * SEC + 1100 * MS);
    assert_waiting(h, &id, "th+5 s+1100 ms");
    let deadline = th + SEC + w_ns();
    advance_to(h, deadline - 1);
    assert_waiting(h, &id, "th+1 s+W−1 ns");
    advance_to(h, deadline);
    assert_busy(h, &id, "th+1 s+W", deadline);
}

/// HL14：prompt 與 log 黏在同一批、之後持續有完整 log 行：200 ms 後判定半行結束。
#[test]
fn i264_quit_key_settle_ignores_log_lines() {
    let g = gate_rig();
    let h = &g.h;
    let (tq, id) = less_quit_waiting(&g);
    let tp = tq + MS;
    h.inject_rx_reader_processed(b"\r\nroot@t:/# KDBG:tick:0\r\n");
    let mut noise = Noise::starting(tp + NOISE_PERIOD.as_nanos() as u64, 1);
    noise.advance_to(h, tp + SETTLE + 900 * MS);
    wait_agent_tx(h, &id);
    let record = h.command_get(&id);
    assert_ne!(record.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{record:?}");
}

/// HL15：200 ms 的判定期間不算卡住、也不到期（原期限早已過去）。
#[test]
fn i264_settle_is_neither_stuck_nor_expired() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"sleep 20\r");
    advance_to(h, th + SEC);
    g.human(b"j");
    advance_to(h, th + 20 * SEC);
    let tp = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
    advance_to(h, tp + 50 * MS);
    let resp = submit_resp(h, "printf X");
    assert_accepted_resp(&resp, "tp+50 ms");
    let id = cmd_id_of(&resp);
    assert_waiting(h, &id, "tp+50 ms 提交當下");
    advance_to(h, tp + SETTLE - 1);
    assert_waiting(h, &id, "tp+200 ms−1 ns");
    advance_to(h, tp + SETTLE - 1 + 900 * MS);
    wait_agent_tx(h, &id);
    let record = h.command_get(&id);
    assert_ne!(record.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{record:?}");
}

/// HL16：判定等待期間 human 又按鍵：取消這次等待，半行照一般半行到期。
#[test]
fn i264_key_during_settle_keeps_half_line() {
    let g = gate_rig();
    let h = &g.h;
    let (tq, id) = less_quit_waiting(&g);
    let tp = tq + MS;
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
    advance_to(h, tp + 100 * MS);
    let tl = g.human(b"l");
    h.inject_rx_reader_processed(b"l");
    advance_to(h, tl + w_ns() - 1);
    assert_waiting(h, &id, "tl+W−1 ns");
    advance_to(h, tl + w_ns());
    assert_busy(h, &id, "tl+W", tl + w_ns());
}

/// HL17：Ctrl-C 中斷執行中的程式，prompt 出現時 human 行與半行一起結束。
#[test]
fn i264_ctrl_c_interrupting_program() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"sleep 100\r");
    advance_to(h, th + SEC);
    let tc = g.human(b"\x03");
    let id = submit(h, "printf X");
    advance_to(h, tc + MS);
    h.inject_rx_reader_processed(b"^C\r\nroot@t:/# ");
    advance_to(h, tc + MS + 900 * MS);
    wait_agent_tx(h, &id);
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
}

/// HL18：一次 TX 開兩條 human 行、執行中按 `q`：等最後一條結案後的 200 ms 才判定。
#[test]
fn i264_quit_key_waits_for_last_line() {
    let g = gate_rig();
    let h = &g.h;
    let t0 = g.human(b"sleep 1\rsleep 1\r");
    advance_to(h, t0 + 500 * MS);
    g.human(b"q");
    let id = submit(h, "printf X");
    advance_to(h, t0 + SEC);
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
    advance_to(h, t0 + 2 * SEC);
    let tp2 = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
    advance_to(h, tp2 + SETTLE - 1);
    assert_waiting(h, &id, "tp2+200 ms−1 ns");
    advance_to(h, tp2 + SETTLE - 1 + 900 * MS);
    wait_agent_tx(h, &id);
}

// ---------------------------------------------------------------------------
// 情況表三：其他入口與歸零
// ---------------------------------------------------------------------------

/// HL19：半行在途時 self_test、file.push、file.pull、interactive_open 都立即回 SESSION_BUSY、零 TX、沒有 lease。
#[test]
fn i264_entries_busy_while_half_line() {
    use support::file_transfer_session::{pull_req, push_req};
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"e");
    advance_to(h, th + MS);
    let reason_of = |result: &PyDict| -> Option<String> {
        result
            .get("detail")
            .and_then(|d| d.get("reason"))
            .and_then(PyValue::as_str)
            .map(str::to_string)
    };

    let tx0 = h.wal_tx_payloads().len();
    let result = h.request(SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    });
    assert_eq!(result.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "self_test：{result:?}");
    assert_eq!(reason_of(&result).as_deref(), Some("human_line_in_flight"), "self_test：{result:?}");
    let _ = h.get_state();
    assert_eq!(h.wal_tx_payloads().len(), tx0, "self_test：零 TX");

    for (what, req) in [
        ("file.push", push_req("/tmp/i264-local", "/tmp/i264-remote")),
        ("file.pull", pull_req("/tmp/i264-remote", Some("/tmp/i264-local"))),
    ] {
        let tx0 = h.wal_tx_payloads().len();
        let result = h.request(SessionRequest::FileTransfer(req));
        assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)), "{what}：{result:?}");
        assert_eq!(result.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{what}：{result:?}");
        assert_eq!(reason_of(&result).as_deref(), Some("human_line_in_flight"), "{what}：{result:?}");
        let _ = h.get_state();
        assert_eq!(h.wal_tx_payloads().len(), tx0, "{what}：零 TX");
    }

    let tx0 = h.wal_tx_payloads().len();
    let result = interactive_open_agent(h);
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)), "interactive_open：{result:?}");
    assert_eq!(result.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "interactive_open：{result:?}");
    assert_eq!(reason_of(&result).as_deref(), Some("human_line_in_flight"), "interactive_open：{result:?}");
    assert!(
        result.get("interactive_id").is_none() && result.get("interactive_session_id").is_none(),
        "interactive_open：不得開 lease：{result:?}"
    );
    let _ = h.get_state();
    assert_eq!(h.wal_tx_payloads().len(), tx0, "interactive_open：零 TX");
}

/// HL20a：等待中 detach 再 attach 回 READY：等待中的命令 FLUSHED_BY_RECOVERY、META epoch_changed；之後的命令不等待。
#[test]
fn i264_detach_clears_half_line() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"e");
    advance_to(h, th + MS);
    let id = submit(h, "printf X");
    advance_to(h, th + SEC);
    // clear 收尾會在裝置在線時自動重新 attach（同 i364 G09）。
    let _ = h.dev.take_tx();
    h.dev.on_tx_reply(b"\n", READY_PROMPT.as_bytes());
    let cleared = h.request(SessionRequest::Clear);
    assert_eq!(cleared.get("ok"), Some(&PyValue::Bool(true)), "{cleared:?}");
    let record = h.wait_done(&id);
    assert_eq!(record.get("status"), Some(&PyValue::from("error")), "{record:?}");
    assert_eq!(record.get("error_code"), Some(&PyValue::from("FLUSHED_BY_RECOVERY")), "{record:?}");
    assert!(cmd_tx_rows(h, &id).is_empty(), "沖刷的命令零 TX");
    wait_arbitration(h, &id, "epoch_changed");

    h.wait_state("READY");
    h.wait_for("重新 READY 的 prompt 已發布", |h| {
        h.rx.snapshot_from(0).text.ends_with(READY_PROMPT)
    });
    submit_not_waiting_done(h, "重新 READY 之後");
}

/// HL20b：等待中執行 session recover（救援鍵後板子回 prompt）：FLUSHED_BY_RECOVERY、META recovered；之後的命令不等待。
#[test]
fn i264_recover_clears_half_line() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"e");
    advance_to(h, th + MS);
    let id = submit(h, "printf X");
    advance_to(h, th + SEC);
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
    assert_eq!(recovered.get("ok"), Some(&PyValue::Bool(true)), "{recovered:?}");
    let record = h.wait_done(&id);
    assert_eq!(record.get("status"), Some(&PyValue::from("error")), "{record:?}");
    assert_eq!(record.get("error_code"), Some(&PyValue::from("FLUSHED_BY_RECOVERY")), "{record:?}");
    assert!(cmd_tx_rows(h, &id).is_empty(), "沖刷的命令零 agent TX");
    wait_arbitration(h, &id, "recovered");
    let at = h.clock.mono_ns();
    let next = submit(h, "printf X");
    wait_agent_tx(h, &next);
    assert_eq!(h.clock.mono_ns(), at, "recover 後新命令不等待");
    assert_no_arbitration(h, &next, "recover 後的新命令");
}

/// HL21：passthrough session 不設閘門。以現行接受且屬 R7 的入口 `session.interactive_open` 比較「human 送 `e`
/// （半行）」與「human 送 `e\r`（沒有半行）」兩個測試台的結果（比照 i364 G13）。
#[test]
fn i264_passthrough_not_gated() {
    fn passthrough_ready_rig() -> GateRig {
        let h = ActorRig::new_with_controlled_clock(PASSTHROUGH_PROFILE);
        h.rx.set_line_quiet_override_for_test(None);
        let h = h.attach();
        h.wait_state("ATTACHED");
        for _ in 0..31 {
            advance_tick(&h, Duration::from_secs(1));
        }
        h.wait_state("READY");
        gate_rig_on(h)
    }
    let baseline = passthrough_ready_rig();
    baseline.human(b"e\r");
    let expected = interactive_open_agent(&baseline.h);

    let g = passthrough_ready_rig();
    let tx0 = g.h.wal_tx_payloads().len();
    g.human(b"e");
    let got = interactive_open_agent(&g.h);
    let comparable = |d: &PyDict| -> Vec<(String, PyValue)> {
        d.0.iter()
            .filter(|(k, _)| !matches!(k.as_str(), "session" | "interactive_session_id" | "interactive_id"))
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    };
    assert_eq!(comparable(&got), comparable(&expected), "passthrough 不受閘門影響：{got:?} vs {expected:?}");
    assert_eq!(
        got.get("interactive_session_id").is_some(),
        expected.get("interactive_session_id").is_some()
    );
    assert_eq!(got.get("interactive_id").is_some(), expected.get("interactive_id").is_some());
    assert_eq!(tx_since(&g.h, tx0), vec![b"e".to_vec()], "只有 human 的 TX");
    let arbitration: Vec<PyDict> = g
        .h
        .wal_meta_events()
        .into_iter()
        .filter(|m| m.get("event").and_then(PyValue::as_str) == Some(ARBITRATION))
        .collect();
    assert!(arbitration.is_empty(), "passthrough 不得有 arbitration META：{arbitration:?}");
}

/// HL22：沒有 human 輸入時提交並完成一筆命令：沒有 HumanGateExpiry 計時器、沒有 arbitration META。
#[test]
fn i264_no_half_line_no_timer() {
    let g = gate_rig();
    let h = &g.h;
    let id = submit(h, "printf X");
    wait_agent_tx(h, &id);
    assert_eq!(human_gate_timers(h), (0, 0), "提交後不得排定 HumanGateExpiry");
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_eq!(human_gate_timers(h), (0, 0), "完成後不得排定或分派 HumanGateExpiry");
    assert_no_arbitration(h, &id, "沒有 human 輸入的命令");
}

/// HL23：DeferredBuffer 回放送出的半行同樣擋下 agent 命令；human 以 Ctrl-U 清行後才送出。
#[test]
fn i264_replayed_half_line_gates() {
    let g = gate_rig();
    let h = &g.h;
    let a = submit(h, "sleep 1");
    wait_tx(h, b"sleep 1\n");
    h.wait_running(&a);
    g.console.push_input(b"ec");
    h.wait_for("hub 已取走 human 輸入且 actor 已處理", |h| {
        g.console.input_pending() == 0 && h.data_backlog() == 0
    });
    let _ = h.get_state();
    assert_eq!(tx_count(h, b"ec"), 0, "A 執行中 human 輸入不得直接送出");
    advance_tick(h, Duration::from_millis(1));
    let t_a = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"sleep 1\r\nroot@t:/# ");
    advance_to(h, t_a + 900 * MS);
    let record = h.wait_done(&a);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    wait_tx(h, b"ec");
    let t_replay = h.clock.mono_ns();
    let b = submit(h, "printf X");
    advance_to(h, t_replay + 900 * MS);
    assert_waiting(h, &b, "回放半行之後");
    let tu = g.human(b"\x15");
    advance_to(h, tu + 900 * MS);
    wait_agent_tx(h, &b);
}

// ---------------------------------------------------------------------------
// 情況表五：第 1 輪審查（V052-f589abf-1、-2）之後的補列
// ---------------------------------------------------------------------------

/// 出貨 prompt：（template 名稱, 出貨的 prompt_regex, prompt 字面）。
const SHIPPED_PROMPTS: [(&str, &str, &str); 4] = [
    ("prpl-template", "(?m)^root@prplOS:.*# ", "root@prplOS:/# "),
    ("op3-template", ".*[$#] $", "root@t:/# "),
    ("brcm-template", "(?m)^(?:[ \\t]*|.*[^>#\\s])[>#][ \\t]*$", " > "),
    (
        "smart4R-profile",
        "(?m)^root@Speedport Smart 4 Typ [AB]:[^\\r\\n#]*#[ \\t]*",
        "root@Speedport Smart 4 Typ A:/# ",
    ),
];

/// 本檔的 regex 必須與出貨的 `default.yaml` 逐字相同：以產品的 profile 載入器解析該檔後比對，檔案改了就轉紅。
fn assert_shipped_prompt_regexes() {
    let shipped = std::fs::read_to_string(repo_path("sw_core/assets/profiles/default.yaml"))
        .expect("出貨 default.yaml 應存在");
    for (template, regex, _) in SHIPPED_PROMPTS {
        let yaml = format!(
            "{shipped}\ntargets:\n  - {{com: COM0, profile: {template}, act_no: 1, alias: a+1, device_by_id: {DEVICE_BY_ID}}}\n"
        );
        assert_eq!(
            profile_from_yaml(&yaml).template.prompt_regex,
            regex,
            "{template} 的出貨 prompt_regex 已改變：本檔的常數與情況表須一併更新"
        );
    }
}

/// 以出貨 regex 與 prompt 字面建立的 human 測試台（登入流程沿用 shell 平台）。
fn shipped_rig(regex: &str, prompt: &str) -> GateRig {
    let test_regex = "(?m)^root@t:.*# ";
    assert!(SHELL_PROFILE.contains(test_regex), "SHELL_PROFILE 的 regex 已改變");
    let h = ActorRig::new_with_controlled_clock(&SHELL_PROFILE.replace(test_regex, regex));
    h.rx.set_line_quiet_override_for_test(None);
    gate_rig_on(h.ready_with_prompt(prompt.as_bytes()))
}

/// 逐格執行並收集失敗的格：每格各自建立測試台，一格失敗不影響其他格；最後一次列出全部失敗的格。
fn each_cell<C>(cells: impl IntoIterator<Item = (String, C)>, check: impl Fn(&str, C)) {
    let mut failed = Vec::new();
    let mut total = 0usize;
    for (name, cell) in cells {
        total += 1;
        let run = std::panic::AssertUnwindSafe(|| check(&name, cell));
        match std::panic::catch_unwind(run) {
            Ok(()) => println!("[綠] {name}"),
            Err(_) => {
                println!("[紅] {name}");
                failed.push(name);
            }
        }
    }
    assert!(total > 0, "情況表不得為空");
    assert!(failed.is_empty(), "{} 格中有 {} 格失敗：{failed:#?}", total, failed.len());
}

/// 先打好的內容在 prompt 之後重新顯示的時點。
#[derive(Clone, Copy, Debug)]
enum Redisplay {
    /// prompt 之後 2 ms 另一批。
    NextBatch,
    /// 與 prompt 同一批。
    SameBatch,
    /// prompt 之後 150 ms。
    After150Ms,
}

const REDISPLAYS: [(&str, Redisplay); 3] = [
    ("分兩批", Redisplay::NextBatch),
    ("同一批", Redisplay::SameBatch),
    ("150 ms 後重顯", Redisplay::After150Ms),
];

/// HL26／HL27 的共同流程：human 送 `sleep 5\r`，1 s 後先打 `typed`，agent 隨即提交；th+5 s 發布 prompt，`typed`
/// 依 `when` 重新顯示。滿 200 ms 之後仍等待、零 agent TX，直到最後一次 human TX + W 為 BUSY。
fn assert_type_ahead_kept(what: &str, regex: &str, prompt: &str, typed: &str, when: Redisplay) {
    let g = shipped_rig(regex, prompt);
    let h = &g.h;
    let th = g.human(b"sleep 5\r");
    advance_to(h, th + SEC);
    g.human(typed.as_bytes());
    advance_to(h, th + SEC + MS);
    let id = submit(h, "printf X");
    let tp = th + 5 * SEC;
    advance_to(h, tp);
    match when {
        Redisplay::SameBatch => {
            h.inject_rx_reader_processed(format!("\r\n{prompt}{typed}").as_bytes());
        }
        Redisplay::NextBatch | Redisplay::After150Ms => {
            h.inject_rx_reader_processed(format!("\r\n{prompt}").as_bytes());
            let gap = if matches!(when, Redisplay::NextBatch) { 2 * MS } else { 150 * MS };
            advance_to(h, tp + gap);
            h.inject_rx_reader_processed(typed.as_bytes());
        }
    }
    advance_to(h, tp + SETTLE - 1);
    assert_waiting(h, &id, &format!("{what}：tp+200 ms−1 ns"));
    advance_to(h, tp + SETTLE + 900 * MS);
    assert_waiting(h, &id, &format!("{what}：tp+1100 ms"));
    let deadline = th + SEC + w_ns();
    advance_to(h, deadline - 1);
    assert_waiting(h, &id, &format!("{what}：到期前 1 ns"));
    advance_to(h, deadline);
    assert_busy(h, &id, &format!("{what}：到期"), deadline);
}

/// HL26：命令執行中先打好的 `ec` 在 prompt 之後被重新顯示：四種出貨 prompt、三種重顯時點都仍算半行在途。
#[test]
fn i264_redisplayed_type_ahead_kept_for_all_shipped_prompts() {
    assert_shipped_prompt_regexes();
    let cells = SHIPPED_PROMPTS.into_iter().flat_map(|(template, regex, prompt)| {
        REDISPLAYS
            .into_iter()
            .map(move |(name, when)| (format!("{template}／{name}"), (regex, prompt, when)))
    });
    each_cell(cells, |what, (regex, prompt, when)| {
        assert_type_ahead_kept(what, regex, prompt, "ec", when);
    });
}

/// HL27：先打好的內容本身以 prompt 的結尾符號加空白結尾，看起來像另一個 prompt，仍算半行在途。
#[test]
fn i264_type_ahead_ending_like_prompt_is_kept() {
    assert_shipped_prompt_regexes();
    let cells = SHIPPED_PROMPTS.into_iter().flat_map(|(template, regex, prompt)| {
        ["echo # ", "a$ ", "b> "].into_iter().flat_map(move |typed| {
            REDISPLAYS.into_iter().map(move |(name, when)| {
                (format!("{template}／{typed:?}／{name}"), (regex, prompt, typed, when))
            })
        })
    });
    each_cell(cells, |what, (regex, prompt, typed, when)| {
        assert_type_ahead_kept(what, regex, prompt, typed, when);
    });
}

/// HL28：程式執行中按 `q`，回到 prompt 之後沒有重新顯示任何內容：四種出貨 prompt 都在滿 200 ms 時結束半行，
/// 命令開始並完成；之後的雜訊（控制序列、完整行、未完成行）都不影響。
#[test]
fn i264_quit_key_cleared_for_all_shipped_prompts() {
    assert_shipped_prompt_regexes();
    // （名稱, 與 prompt 同一批的後綴, Q＋10 ms 後另一批）。未完成的雜訊行必須在 human 行結案之後另一批發布：與
    // prompt 同一批時，human 行依 issue 364 R2 暫緩結案，走不到 200 ms 的判定；issue 415 起落在靜置 Q 之內的下一批
    // 也重新分類（G2），效果與同一批相同（見 `i415_reclassified_within_q_keeps_line_open`）。
    let tails: [(&str, &str, &str); 4] = [
        ("只有 prompt", "", ""),
        ("ESC[6n", "\x1b[6n", ""),
        ("完整雜訊行", "KDBG:tick:0\r\n", ""),
        ("換行後未完成的雜訊行", "", "\r\nKDBG:tick:"),
    ];
    let cells = SHIPPED_PROMPTS.into_iter().flat_map(|(template, regex, prompt)| {
        tails
            .into_iter()
            .map(move |(name, same, later)| (format!("{template}／{name}"), (regex, prompt, same, later)))
    });
    each_cell(cells, |what, (regex, prompt, same, later)| {
        let g = shipped_rig(regex, prompt);
        let h = &g.h;
        let (tq, id) = less_quit_waiting(&g);
        let tp = tq + MS;
        h.inject_rx_reader_processed(format!("\r\n{prompt}{same}").as_bytes());
        if !later.is_empty() {
            advance_to(h, tp + q_ns() + 10 * MS);
            assert_eq!(h.rx.human_lines_open_for_test(), 0, "{what}：human 行已在 tp+Q 結案");
            h.inject_rx_reader_processed(later.as_bytes());
        }
        advance_to(h, tp + SETTLE - 1);
        assert_waiting(h, &id, &format!("{what}：tp+200 ms−1 ns"));
        advance_to(h, tp + SETTLE + 900 * MS);
        wait_agent_tx(h, &id);
        // 未完成的雜訊行先補完，再輪到命令的回顯與輸出。
        let rest = if later.is_empty() { "" } else { "0\r\n" };
        let reply = format!("{rest}printf X\r\nX\r\n{prompt}");
        let record = reply_and_finish(h, &id, reply.as_bytes());
        assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{what}：{record:?}");
        wait_arbitration(h, &id, "opened");
    });
}

/// HL29：prompt 之後換行出現雜訊，再次出現同一個 prompt 並接著重顯的內容：半行仍在途。
#[test]
fn i264_noise_then_prompt_reprinted_with_text_is_kept() {
    assert_shipped_prompt_regexes();
    let noises = [
        ("雜訊另起一行", "\r\nKDBG:tick:0\r\n"),
        ("雜訊黏在 prompt 後", "KDBG:tick:0\r\n"),
    ];
    let cells = SHIPPED_PROMPTS.into_iter().flat_map(|(template, regex, prompt)| {
        noises
            .into_iter()
            .map(move |(name, noise)| (format!("{template}／{name}"), (regex, prompt, noise)))
    });
    each_cell(cells, |what, (regex, prompt, noise)| {
        let g = shipped_rig(regex, prompt);
        let h = &g.h;
        let th = g.human(b"sleep 5\r");
        advance_to(h, th + SEC);
        g.human(b"ec");
        advance_to(h, th + SEC + MS);
        let id = submit(h, "printf X");
        let tp = th + 5 * SEC;
        advance_to(h, tp);
        h.inject_rx_reader_processed(format!("\r\n{prompt}").as_bytes());
        advance_to(h, tp + 10 * MS);
        h.inject_rx_reader_processed(noise.as_bytes());
        advance_to(h, tp + 20 * MS);
        h.inject_rx_reader_processed(format!("{prompt}ec").as_bytes());
        advance_to(h, tp + SETTLE + 900 * MS);
        assert_waiting(h, &id, &format!("{what}：tp+1100 ms"));
        let deadline = th + SEC + w_ns();
        advance_to(h, deadline);
        assert_busy(h, &id, &format!("{what}：到期"), deadline);
    });
}

/// 「UART 已接受、寫入結果還沒回報」的兩個同步點。
#[derive(Clone, Copy, Debug)]
enum HoldPoint {
    /// OS submit 已返回，但 writer 還停在整筆寫入之內（`FakeWriteStep::AcceptThenWouldBlock`）。
    WriterNotReturned,
    /// OS 已收下位元組，但 submit 本身還沒返回（`on_os_submit_after_write`）；此時 writer 持有 Fence 鎖，放行之前
    /// 不得送任何 session 請求。
    SubmitNotReturned,
}

const HOLD_POINTS: [(&str, HoldPoint); 2] = [
    ("writer 未返回", HoldPoint::WriterNotReturned),
    ("submit 未返回", HoldPoint::SubmitNotReturned),
];

/// 停在 [`HoldPoint`] 的下一筆 TX。
struct HeldTx {
    point: HoldPoint,
    dev: sw_pal::fakes::FakeDevice,
    accepted: crossbeam_channel::Receiver<()>,
    release: crossbeam_channel::Sender<()>,
}

/// 讓下一筆 TX 在 UART 接受 `accept` 個位元組之後、寫入結果回報之前停住（只作用一次）。
fn hold_next_tx(h: &ActorRig, point: HoldPoint, accept: usize) -> HeldTx {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (accepted_tx, accepted) = crossbeam_channel::bounded(1);
    let (release, release_rx) = crossbeam_channel::bounded::<()>(1);
    match point {
        HoldPoint::WriterNotReturned => {
            h.dev
                .script_write(vec![sw_pal::fakes::FakeWriteStep::AcceptThenWouldBlock(accept)]);
        }
        HoldPoint::SubmitNotReturned => {
            let used = AtomicBool::new(false);
            h.dev.on_os_submit_after_write(Box::new(move || {
                if used.swap(true, Ordering::SeqCst) {
                    return;
                }
                accepted_tx.send(()).expect("測試等待 OS 接受");
                // 測試決定性（二）T3：刻意扣住產品執行緒，宣告為 stall（放行之前不計入靜止）。
                sw_pal::fakes::settle::stall_recv("i264_half_line 測試鉤子停住", &release_rx)
                    .expect("測試須放行已被 OS 接受的 TX");
            }));
        }
    }
    HeldTx { point, dev: h.dev.clone(), accepted, release }
}

impl HeldTx {
    fn wait_accepted(&self) {
        match self.point {
            HoldPoint::WriterNotReturned => {
                assert!(self.dev.wait_paused(Duration::from_secs(5)), "TX 未停在 writer 返回之前");
            }
            HoldPoint::SubmitNotReturned => self
                .accepted
                .recv_timeout(Duration::from_secs(5))
                .expect("TX 未停在 submit 返回之前"),
        }
    }

    fn release(self) {
        match self.point {
            HoldPoint::WriterNotReturned => self.dev.release_pause(),
            HoldPoint::SubmitNotReturned => self.release.send(()).expect("TX 仍在等待放行"),
        }
    }
}

/// human 按鍵停在 `point`，期間推進 1 ms 並發布 `rx`，再依序推進 `after`、執行 `before_release` 後放行；等該筆 TX
/// 寫進 WAL。回傳 `rx` 的發布時刻。放行之前不送任何 session 請求。
fn human_with_rx_before_report(
    g: &GateRig,
    point: HoldPoint,
    keys: &[u8],
    accept: usize,
    rx: &[u8],
    after: u64,
    before_release: impl FnOnce(&ActorRig),
) -> u64 {
    let h = &g.h;
    let before = tx_count(h, keys);
    let held = hold_next_tx(h, point, accept);
    g.console.push_input(keys);
    held.wait_accepted();
    h.clock.advance(Duration::from_millis(1));
    let tp = h.clock.mono_ns();
    h.inject_rx_reader_processed(rx);
    h.clock.advance(Duration::from_nanos(after));
    before_release(h);
    held.release();
    h.wait_for("放行後 human TX 寫出", |h| tx_count(h, keys) > before);
    tp
}

/// 半行卡住後 agent 取得 lease；回傳 lease id。
fn stuck_half_line_lease(g: &GateRig) -> String {
    let h = &g.h;
    let th = g.human(b"e");
    advance_to(h, th + w_ns() + 500 * MS);
    let opened = interactive_open_agent(h);
    assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "卡住後應取得 lease：{opened:?}");
    lease_id_of(&opened)
}

/// interactive_send 的 Ctrl-C 停在 `point`，期間發布 `^C` 與 prompt、執行 `before_release`，再放行並等 RPC 回覆。
fn lease_ctrl_c_with_prompt_before_report(
    h: &ActorRig,
    point: HoldPoint,
    lease: &str,
    before_release: impl FnOnce(&ActorRig),
) {
    let held = hold_next_tx(h, point, 1);
    let reply = h.request_async(SessionRequest::InteractiveSend {
        interactive_id: lease.to_string(),
        data: "\x03".into(),
        encoding: "plain".into(),
    });
    held.wait_accepted();
    h.inject_rx_reader_processed(b"^C\r\nroot@t:/# ");
    before_release(h);
    held.release();
    let sent = reply
        .recv_timeout(Duration::from_secs(5))
        .expect("interactive_send 應回覆")
        .expect("interactive_send 不應穿越例外");
    assert_eq!(sent.get("ok"), Some(&PyValue::Bool(true)), "{sent:?}");
    wait_tx(h, b"\x03");
}

/// HL30：interactive_send 的 Ctrl-C 已被 UART 接受、寫入結果還沒回報時 prompt 就發布了：回報時立即以現有 RX 結束
/// 半行，不等下一批 RX；關閉 lease 後的命令不等待並正常完成。
#[test]
fn i264_lease_ctrl_c_prompt_before_write_result() {
    each_cell(HOLD_POINTS.map(|(name, point)| (name.to_string(), point)), |what, point| {
        let g = gate_rig();
        let h = &g.h;
        let lease = stuck_half_line_lease(&g);
        lease_ctrl_c_with_prompt_before_report(h, point, &lease, |_| {});
        interactive_close(h, &lease);
        submit_not_waiting_done(h, what);
    });
}

/// HL31：同 HL30，改為 human 在 raw console 按 Ctrl-C。
#[test]
fn i264_human_ctrl_c_prompt_before_write_result() {
    each_cell(HOLD_POINTS.map(|(name, point)| (name.to_string(), point)), |what, point| {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"e");
        advance_to(h, th + MS);
        human_with_rx_before_report(&g, point, b"\x03", 1, b"^C\r\nroot@t:/# ", 0, |_| {});
        submit_not_waiting_done(h, what);
    });
}

/// HL32：human 行在途時按 `q`，prompt 在寫入結果回報之前發布：仍是給程式的輸入，200 ms 從 prompt 發布時刻起算；
/// 回報時已滿 200 ms 則立即結束。
#[test]
fn i264_quit_key_prompt_before_write_result() {
    let cells = HOLD_POINTS.into_iter().flat_map(|(name, point)| {
        [("回報時未滿 200 ms", 50 * MS), ("回報時已滿 200 ms", SETTLE)]
            .into_iter()
            .map(move |(when, after)| (format!("{name}／{when}"), (point, after)))
    });
    each_cell(cells, |what, (point, after)| {
        let g = gate_rig();
        let h = &g.h;
        let t0 = g.human(b"less f\r");
        advance_to(h, t0 + MS);
        h.inject_rx_reader_processed(b"less f\r\nline1\r\n(END)");
        advance_to(h, t0 + 2 * SEC);
        let tp = human_with_rx_before_report(&g, point, b"q", 1, b"\r\nroot@t:/# ", after, |_| {});
        if after >= SETTLE {
            submit_not_waiting_done(h, what);
            return;
        }
        let id = submit(h, "printf X");
        assert_waiting(h, &id, &format!("{what}：回報之後"));
        advance_to(h, tp + SETTLE - 1);
        assert_waiting(h, &id, &format!("{what}：tp+200 ms−1 ns"));
        advance_to(h, tp + SETTLE + 900 * MS);
        wait_agent_tx(h, &id);
        let record = reply_and_finish(h, &id, R);
        assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{what}：{record:?}");
    });
}

/// HL31／HL32 的另一種次序：agent 命令在寫入結果回報之前就已在等待。回報之後沒有新的 RX，等待中的命令仍要開始：
/// Ctrl-C 立即開閘（時鐘不推進），`q` 從 prompt 發布時刻起滿 200 ms 開閘。
///
/// `q` 在 submit 返回之後、登記之前還有一段空窗（human 行已結案、半行未登記），actor 可能剛好在此重新判定；本測試台
/// 無法停在那一點，由 `uart_bridge` 的單元測試 `i264_gate_stays_closed_until_submit_returns` 固定。
#[test]
fn i264_waiting_command_starts_after_late_write_result() {
    let cells = HOLD_POINTS.into_iter().flat_map(|(name, point)| {
        [("Ctrl-C", true), ("q", false)]
            .into_iter()
            .map(move |(key, ctrl_c)| (format!("{name}／{key}"), (point, ctrl_c)))
    });
    each_cell(cells, |what, (point, ctrl_c)| {
        let g = gate_rig();
        let h = &g.h;
        let t0 = g.human(if ctrl_c { b"e" } else { b"less f\r" });
        advance_to(h, t0 + MS);
        let id = submit(h, "printf X");
        assert_waiting(h, &id, &format!("{what}：回報之前"));
        if ctrl_c {
            let rx = b"^C\r\nroot@t:/# ";
            human_with_rx_before_report(&g, point, b"\x03", 1, rx, 0, |_| {});
        } else {
            h.inject_rx_reader_processed(b"less f\r\nline1\r\n(END)");
            let rx = b"\r\nroot@t:/# ";
            let tp = human_with_rx_before_report(&g, point, b"q", 1, rx, 0, |_| {});
            advance_to(h, tp + SETTLE - 1);
            assert_waiting(h, &id, &format!("{what}：tp+200 ms−1 ns"));
            advance_to(h, tp + SETTLE);
        }
        wait_agent_tx(h, &id);
        let record = reply_and_finish(h, &id, R);
        assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{what}：{record:?}");
    });
}

/// 程式執行中先打的內容由 tty 立刻回顯、黏在 prompt 前面時，雜訊之後再次出現的 prompt 仍認得：後面接著同樣的內容則
/// 半行在途，只有 prompt 則半行結束。
#[test]
fn i264_tty_echo_before_prompt_for_all_shipped_prompts() {
    let cells = SHIPPED_PROMPTS.into_iter().flat_map(|(name, regex, prompt)| {
        [("prompt 加重新顯示的文字", true), ("只有 prompt", false)]
            .into_iter()
            .map(move |(what, kept)| (format!("{name}／{what}"), (regex, prompt, kept)))
    });
    each_cell(cells, |what, (regex, prompt, kept)| {
        let g = shipped_rig(regex, prompt);
        let h = &g.h;
        let th = g.human(b"sleep 5\r");
        h.inject_rx_reader_processed(b"sleep 5\r\n");
        advance_to(h, th + SEC);
        g.human(b"ec");
        h.inject_rx_reader_processed(b"ec");
        advance_to(h, th + SEC + MS);
        let id = submit(h, "printf X");
        let tp = th + 5 * SEC;
        advance_to(h, tp);
        h.inject_rx_reader_processed(prompt.as_bytes());
        advance_to(h, tp + 10 * MS);
        h.inject_rx_reader_processed(b"\r\nKDBG:tick:0\r\n");
        advance_to(h, tp + 20 * MS);
        let last = format!("{prompt}{}", if kept { "ec" } else { "" });
        h.inject_rx_reader_processed(last.as_bytes());
        advance_to(h, tp + SETTLE - 1);
        assert_waiting(h, &id, &format!("{what}：tp+200 ms−1 ns"));
        advance_to(h, tp + SETTLE + 900 * MS);
        if kept {
            assert_waiting(h, &id, &format!("{what}：tp+1100 ms"));
        } else {
            wait_agent_tx(h, &id);
        }
    });
}

/// V052-49c3201-1：先打的 `ec` 在 prompt 之後重新顯示，隨即又被 shell 以清除字元（ECH）或游標儲存／還原擦掉。畫面上
/// 只剩 prompt 就在滿 200 ms 時結束半行，命令開始並完成；只要還有字留在畫面上，就等到 W 到期。
///
/// issue 415：重新顯示在 human 行結案（prompt 發布後靜置 Q）之後才發布；落在 Q 之內時 human 行重新分類（G2），見
/// `i415_reclassified_within_q_keeps_line_open`。
#[test]
fn i264_erased_redisplay_judged_by_screen_for_all_shipped_prompts() {
    assert_shipped_prompt_regexes();
    let erasures = [
        ("左移後以 ECH 全部清除", "ec\x1b[2D\x1b[2X", false),
        ("還原游標後清到行尾", "\x1b7ec\x1b8\x1b[K", false),
        ("左移後以 ECH 只清一個字", "ec\x1b[2D\x1b[X", true),
        ("還原游標但沒有清除", "\x1b7ec\x1b8", true),
    ];
    let cells = SHIPPED_PROMPTS.into_iter().flat_map(|(template, regex, prompt)| {
        erasures
            .into_iter()
            .map(move |(name, tail, kept)| (format!("{template}／{name}"), (regex, prompt, tail, kept)))
    });
    each_cell(cells, |what, (regex, prompt, tail, kept)| {
        let g = shipped_rig(regex, prompt);
        let h = &g.h;
        let th = g.human(b"sleep 5\r");
        advance_to(h, th + SEC);
        g.human(b"ec");
        advance_to(h, th + SEC + MS);
        let id = submit(h, "printf X");
        let tp = th + 5 * SEC;
        advance_to(h, tp);
        h.inject_rx_reader_processed(format!("\r\n{prompt}").as_bytes());
        advance_to(h, tp + q_ns() + MS);
        assert_eq!(h.rx.human_lines_open_for_test(), 0, "{what}：human 行已在 tp+Q 結案");
        h.inject_rx_reader_processed(tail.as_bytes());
        advance_to(h, tp + SETTLE - 1);
        assert_waiting(h, &id, &format!("{what}：tp+200 ms−1 ns"));
        advance_to(h, tp + SETTLE + 900 * MS);
        if kept {
            assert_waiting(h, &id, &format!("{what}：tp+1100 ms"));
            let deadline = th + SEC + w_ns();
            advance_to(h, deadline);
            assert_busy(h, &id, &format!("{what}：到期"), deadline);
            return;
        }
        wait_agent_tx(h, &id);
        let reply = format!("printf X\r\nX\r\n{prompt}");
        let record = reply_and_finish(h, &id, reply.as_bytes());
        assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{what}：{record:?}");
        assert_eq!(stdout_of(&record), "X", "{what}");
        wait_arbitration(h, &id, "opened");
    });
}

/// issue 415（G5）：程式執行中按 `q`、回到 prompt（沒有重新顯示）：半行 200 ms 自採用的 prompt 發布時刻起算，開閘取
/// 「human 行結案（prompt＋Q）」與「半行判定（prompt＋200 ms）」兩者較晚者，前 1 ns 仍在等待。Q 短於（115200 bps）、
/// 等於（測試台覆寫）、長於（2400 bps）200 ms 三格。
#[test]
fn i415_half_line_settle_and_quiet_later_wins() {
    let slow = SHELL_PROFILE.replace("    timeout_s: 2.0\n", "    timeout_s: 2.0\n    uart:\n      baud: 2400\n");
    assert_ne!(slow, SHELL_PROFILE, "SHELL_PROFILE 的 timeout_s 行已改變");
    let slow_q = sw_core::line_quiet::quiet_ns(2400, 8, false, 1);
    assert!(q_ns() < SETTLE && slow_q > SETTLE, "三格的 Q 須分別短於、長於 200 ms");
    let cells = [
        ("Q 短於 200 ms".to_string(), (SHELL_PROFILE.to_string(), None, q_ns())),
        ("Q 等於 200 ms".to_string(), (SHELL_PROFILE.to_string(), Some(SETTLE), SETTLE)),
        ("Q 長於 200 ms（2400 bps）".to_string(), (slow, None, slow_q)),
    ];
    each_cell(cells, |what, (profile, quiet, q)| {
        let h = ActorRig::new_with_controlled_clock(&profile);
        h.rx.set_line_quiet_override_for_test(None);
        let h = h.ready_with_prompt(READY_PROMPT.as_bytes());
        h.rx.set_line_quiet_override_for_test(quiet);
        let g = gate_rig_on(h);
        let h = &g.h;
        let (tq, id) = less_quit_waiting(&g);
        let tp = tq + MS;
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        let open = tp + q.max(SETTLE);
        advance_to(h, open - 1);
        assert_waiting(h, &id, &format!("{what}：開閘前 1 ns"));
        advance_to(h, open);
        wait_agent_tx(h, &id);
        assert_eq!(h.clock.mono_ns(), open, "{what}：取兩者較晚者開閘");
        let record = reply_and_finish(h, &id, R);
        assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{what}：{record:?}");
        wait_arbitration(h, &id, "opened");
    });
}

/// issue 415（G2、G6）：prompt 之後、靜置 Q 之內又有 RX，重新分類後候選不足：human 行維持在途（與 0.5.2 同一批
/// 發布時相同），計時器改排到原期限 W，到期回 SESSION_BUSY。畫面上只剩 prompt 的重新顯示（已擦掉）與換行後未完成
/// 的雜訊行都屬此類（已知限制：真的 prompt 因此失去候選資格，見 `docs/command-completion.md`）。
#[test]
fn i415_reclassified_within_q_keeps_line_open() {
    assert_shipped_prompt_regexes();
    // （名稱, 是否走 less／q 前段, prompt 之後多久, 第二批）。
    let batches = [
        ("重新顯示後以 ECH 全部清除", false, MS, "ec\x1b[2D\x1b[2X"),
        ("重新顯示後還原游標清到行尾", false, MS, "\x1b7ec\x1b8\x1b[K"),
        ("換行後未完成的雜訊行", true, 10 * MS, "\r\nKDBG:tick:"),
    ];
    let cells = SHIPPED_PROMPTS.into_iter().flat_map(|(template, regex, prompt)| {
        batches.into_iter().map(move |(name, less, after, batch)| {
            (format!("{template}／{name}"), (regex, prompt, less, after, batch))
        })
    });
    each_cell(cells, |what, (regex, prompt, less, after, batch)| {
        let g = shipped_rig(regex, prompt);
        let h = &g.h;
        let (tp, id, deadline) = if less {
            let (tq, id) = less_quit_waiting(&g);
            (tq + MS, id, tq + w_ns())
        } else {
            let th = g.human(b"sleep 5\r");
            advance_to(h, th + SEC);
            g.human(b"ec");
            advance_to(h, th + SEC + MS);
            let id = submit(h, "printf X");
            let tp = th + 5 * SEC;
            advance_to(h, tp);
            (tp, id, th + SEC + w_ns())
        };
        h.inject_rx_reader_processed(format!("\r\n{prompt}").as_bytes());
        advance_to(h, tp + after);
        h.inject_rx_reader_processed(batch.as_bytes());
        assert_eq!(human_gate_timer_at(h), Some(deadline), "{what}：計時器改排到原期限");
        advance_to(h, tp + SETTLE + 900 * MS);
        assert_eq!(h.rx.human_lines_open_for_test(), 1, "{what}：human 行仍在途（候選不足）");
        assert_waiting(h, &id, &format!("{what}：tp+1100 ms"));
        advance_to(h, deadline - 1);
        assert_waiting(h, &id, &format!("{what}：期限−1 ns"));
        advance_to(h, deadline);
        assert_busy(h, &id, &format!("{what}：到期"), deadline);
    });
}

/// issue 415（G2）：prompt 之後、靜置 Q 之內重新顯示先打好的 `ec`，重新分類後 human 行仍在途；human 按 Ctrl-U、
/// 板端照 shell 的方式回顯（readline 退格加清到行尾、BusyBox 重畫 prompt）之後，prompt 重新成為候選，自回顯起
/// 靜置滿 Q 開閘（C 自首個候選起算、未重設，此時尚未到）。文件教的 Ctrl-U 清行在這個時序仍走得通。
#[test]
fn i415_ctrl_u_after_redisplay_within_q_reopens_after_quiet() {
    let echoes: [(&str, &[u8]); 2] = [("readline", b"\x08\x08\x1b[K"), ("busybox", b"\rroot@t:/# \x1b[J")];
    let cells = echoes.into_iter().map(|(shell, echo)| (shell.to_string(), echo));
    each_cell(cells, |what, echo| {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"sleep 5\r");
        advance_to(h, th + SEC);
        g.human(b"ec");
        advance_to(h, th + SEC + MS);
        let id = submit(h, "printf X");
        let tp = th + 5 * SEC;
        advance_to(h, tp);
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        advance_to(h, tp + 2 * MS);
        h.inject_rx_reader_processed(b"ec");
        advance_to(h, tp + 300 * MS);
        assert_eq!(h.rx.human_lines_open_for_test(), 1, "{what}：重新顯示後 human 行仍在途");
        assert_waiting(h, &id, &format!("{what}：Ctrl-U 之前"));
        g.human(b"\x15");
        let te = tp + 301 * MS;
        advance_to(h, te);
        h.inject_rx_reader_processed(echo);
        assert!(te + q_ns() < tp + sw_core::line_quiet::starvation_cap_ns(q_ns()), "{what}：本格須早於 C");
        advance_to(h, te + q_ns() - 1);
        assert_waiting(h, &id, &format!("{what}：回顯後 Q−1 ns"));
        advance_to(h, te + q_ns());
        wait_agent_tx(h, &id);
        assert_eq!(h.clock.mono_ns(), te + q_ns(), "{what}：自回顯起靜置滿 Q 開閘");
        let record = reply_and_finish(h, &id, R);
        assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{what}：{record:?}");
        assert_eq!(stdout_of(&record), "X", "{what}");
        wait_arbitration(h, &id, "opened");
    });
}

/// V053-404692d-1（issue 415 G2）：prompt 之後、靜置 Q 之內重新顯示先打的 `ec`（或換行後出現未完成的雜訊行），尾端
/// 候選重新分類後不足；human 接著在這個 prompt 上按 Enter 送出新命令。這筆 TX 比照觀察中處理：先結掉舊行，以這筆 TX
/// 的位置開新行，板端回顯的整行（`root@t:/# echo hi; sleep 10`）不算新行的候選。閘門關到新命令結束後的 prompt，
/// 自該 prompt 起靜置滿 Q 才開，期間零 agent TX。Enter 在飢餓上限 C 之前、之後各一格。
#[test]
fn i415_enter_after_reclassified_tail_opens_new_line() {
    // （名稱, 命令執行中先打 `ec`, 第二批距 prompt, 第二批, Enter 距 prompt, human 送出, 板端回顯）。
    type Cell = (bool, u64, &'static str, u64, &'static [u8], &'static [u8]);
    let cells: [(&str, Cell); 4] = [
        ("重新顯示後 C 之後按 Enter", (true, 2 * MS, "ec", SEC, b"ho hi; sleep 10\r", b"ho hi; sleep 10\r\nhi\r\n")),
        ("重新顯示後 C 之內按 Enter", (true, 2 * MS, "ec", 20 * MS, b"ho hi; sleep 10\r", b"ho hi; sleep 10\r\nhi\r\n")),
        ("換行後未完成的雜訊行、C 之後按 Enter", (false, 10 * MS, "\r\nKDBG:tick:", SEC, b"sleep 10\r", b"sleep 10\r\n")),
        ("換行後未完成的雜訊行、C 之內按 Enter", (false, 10 * MS, "\r\nKDBG:tick:", 30 * MS, b"sleep 10\r", b"sleep 10\r\n")),
    ];
    let cells = cells.into_iter().map(|(name, cell)| (name.to_string(), cell));
    each_cell(cells, |what, (typed, after, batch, enter, line, echo)| {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"sleep 5\r");
        advance_to(h, th + SEC);
        if typed {
            g.human(b"ec");
        }
        advance_to(h, th + SEC + MS);
        let id = submit(h, "printf X");
        let tp = th + 5 * SEC;
        advance_to(h, tp);
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        advance_to(h, tp + after);
        h.inject_rx_reader_processed(batch.as_bytes());
        advance_to(h, tp + enter);
        let tn = g.human(line);
        let te = tn + MS;
        advance_to(h, te);
        h.inject_rx_reader_processed(echo);
        assert_eq!(h.rx.human_lines_open_for_test(), 1, "{what}：新命令的行在途");
        assert_eq!(human_gate_timer_at(h), Some(tn + w_ns()), "{what}：計時器排在新命令的 W，沒有觀察");
        advance_to(h, te + 900 * MS);
        assert_waiting(h, &id, &format!("{what}：回顯＋900 ms（新命令執行中）"));
        let tf = te + SEC;
        advance_to(h, tf);
        h.inject_rx_reader_processed(b"root@t:/# ");
        advance_to(h, tf + q_ns() - 1);
        assert_waiting(h, &id, &format!("{what}：新命令結束後的 prompt＋Q−1 ns"));
        advance_to(h, tf + q_ns());
        wait_agent_tx(h, &id);
        assert_eq!(h.clock.mono_ns(), tf + q_ns(), "{what}：新命令結束後的 prompt 靜置滿 Q 開閘");
        let record = reply_and_finish(h, &id, R);
        assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{what}：{record:?}");
        assert_eq!(stdout_of(&record), "X", "{what}");
        wait_arbitration(h, &id, "opened");
    });
}

/// V053-16b30d2-2：逐鍵輸入後單獨 Enter，以及採用過的中間候選再次暫緩後 Enter。
#[test]
fn i415_separate_enter_after_keys_or_held_middle() {
    for middle in [false, true] {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"sleep 5\r");
        let id = submit(h, "printf X");
        let tp = th + SEC;
        advance_to(h, tp);
        if middle {
            h.inject_rx_reader_processed(b"\r\nroot@t:/# ls\r\n");
            advance_to(h, tp + MS);
            h.inject_rx_reader_processed(b"KDBG:tick:");
            g.human(b"sleep 10");
        } else {
            h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
            for (i, byte) in b"sleep 10".iter().enumerate() {
                advance_to(h, tp + (i as u64 + 1) * MS);
                g.human(&[*byte]);
                h.inject_rx_reader_processed(&[*byte]);
            }
        }
        let tn = g.human(b"\r");
        h.inject_rx_reader_processed(b"\r\n");
        advance_to(h, tn + 900 * MS);
        assert_waiting(h, &id, "獨立 Enter 的回顯不得關掉新行");
        let tf = tn + SEC;
        advance_to(h, tf);
        h.inject_rx_reader_processed(b"root@t:/# ");
        advance_to(h, tf + q_ns() - 1);
        assert_waiting(h, &id, "新 prompt 的 Q−1 ns");
        advance_to(h, tf + q_ns());
        wait_agent_tx(h, &id);
        let record = reply_and_finish(h, &id, R);
        assert_eq!(record.get("status"), Some(&PyValue::from("done")));
        assert_eq!(stdout_of(&record), "X");
    }
}

/// issue 415（G2，已知限制列）：prompt 之後、靜置 Q 之內重新顯示先打的 `ec`，human 以退格（不是 Ctrl-U）刪掉，板端回顯
/// 把畫面還原成 prompt。舊行自回顯起靜置 Q 結案，但重新分類之後才打的按鍵不算給執行中程式的輸入（與 0.5.2 在 prompt
/// 當下結案相同），半行照已知限制「退格刪到空仍算半行」維持在途，閘門等到 W 回 SESSION_BUSY，不走 200 ms 的判定。
#[test]
fn i415_backspace_after_reclassified_tail_keeps_half_line() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"sleep 5\r");
    advance_to(h, th + SEC);
    g.human(b"ec");
    advance_to(h, th + SEC + MS);
    let id = submit(h, "printf X");
    let tp = th + 5 * SEC;
    advance_to(h, tp);
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
    advance_to(h, tp + 2 * MS);
    h.inject_rx_reader_processed(b"ec");
    advance_to(h, tp + 300 * MS);
    let tb = g.human(b"\x7f\x7f");
    let te = tp + 301 * MS;
    advance_to(h, te);
    h.inject_rx_reader_processed(b"\x08\x08\x1b[K");
    advance_to(h, te + q_ns());
    assert_eq!(h.rx.human_lines_open_for_test(), 0, "回顯後靜置 Q：舊行已結案");
    assert!(h.rx.human_tx_state().raw_line_open, "退格刪除後半行仍在途");
    advance_to(h, te + SETTLE + 900 * MS);
    assert_waiting(h, &id, "回顯＋1100 ms");
    let deadline = tb + w_ns();
    advance_to(h, deadline - 1);
    assert_waiting(h, &id, "W−1 ns");
    advance_to(h, deadline);
    assert_busy(h, &id, "W 到期", deadline);
}

/// HL33：human 送 `ls\r`，輸出與 prompt 在寫入結果回報之前發布：human 行正常結案，不留半行、不卡住。
///
/// issue 415（BC-27）：結案改在 prompt 發布後靜置滿 Q 時（不等下一批 RX）；Q−1 ns 時仍在途。
///
/// 只有「writer 未返回」一格。submit 返回之前到達的 prompt 可能早於 Enter，issue 364 的既有規則不拿它結案（既有測試
/// `i294_r19_stale_pending_timeout_consumes_after_one_partial` 釘住同一個交錯），本項不改該規則。
#[test]
fn i264_enter_prompt_before_write_result() {
    let cells = vec![("writer 未返回".to_string(), HoldPoint::WriterNotReturned)];
    each_cell(cells, |what, point| {
        let g = gate_rig();
        let h = &g.h;
        let rx = b"ls\r\nfile1\r\nroot@t:/# ";
        let tp = human_with_rx_before_report(&g, point, b"ls\r", 3, rx, 0, |_| {});
        advance_to(h, tp + q_ns() - 1);
        assert_eq!(h.rx.human_lines_open_for_test(), 1, "{what}：tp+Q−1 ns human 行仍在途");
        advance_to(h, tp + q_ns());
        assert_eq!(h.rx.human_lines_open_for_test(), 0, "{what}：human 行應已結案");
        assert!(!h.rx.human_tx_state().raw_line_open, "{what}：Enter 不留半行");
        submit_not_waiting_done(h, what);
    });
}

/// 把 RX 視窗的連線世代往前推一代（模擬接受與回報之間重新連線）。
fn next_epoch(h: &ActorRig) {
    let epoch = h.rx.watermark().0;
    h.rx.activate_epoch_for_test(epoch + 1);
}

/// HL34：舊的 prompt 候選不得結束半行。(a) 接受與回報之間連線世代改變；(b) Ctrl-C 之後 human 又送了 `l`，兩者都在
/// 回報之前、prompt 也已發布。兩種情況半行都仍在途，之後的命令等待。
#[test]
fn i264_late_write_result_ignores_stale_candidate() {
    #[derive(Clone, Copy, Debug)]
    enum Case {
        EpochHumanCtrlC,
        EpochHumanQuitKey,
        EpochLeaseCtrlC(HoldPoint),
        KeyAfterHumanCtrlC(HoldPoint),
        KeyAfterLeaseCtrlC(HoldPoint),
    }
    let mut cells = vec![
        ("(a) human Ctrl-C".to_string(), Case::EpochHumanCtrlC),
        ("(a) human q".to_string(), Case::EpochHumanQuitKey),
    ];
    for (name, point) in HOLD_POINTS {
        cells.push((format!("(a) lease Ctrl-C／{name}"), Case::EpochLeaseCtrlC(point)));
        cells.push((format!("(b) human Ctrl-C 後 l／{name}"), Case::KeyAfterHumanCtrlC(point)));
        cells.push((format!("(b) lease Ctrl-C 後 l／{name}"), Case::KeyAfterLeaseCtrlC(point)));
    }
    each_cell(cells, |what, case| {
        let g = gate_rig();
        let h = &g.h;
        let held = HoldPoint::SubmitNotReturned;
        match case {
            Case::EpochHumanCtrlC => {
                let th = g.human(b"e");
                advance_to(h, th + MS);
                human_with_rx_before_report(&g, held, b"\x03", 1, b"^C\r\nroot@t:/# ", 0, next_epoch);
            }
            Case::EpochHumanQuitKey => {
                let t0 = g.human(b"less f\r");
                advance_to(h, t0 + MS);
                h.inject_rx_reader_processed(b"less f\r\nline1\r\n(END)");
                advance_to(h, t0 + 2 * SEC);
                human_with_rx_before_report(&g, held, b"q", 1, b"\r\nroot@t:/# ", 0, next_epoch);
            }
            Case::EpochLeaseCtrlC(point) => {
                let lease = stuck_half_line_lease(&g);
                lease_ctrl_c_with_prompt_before_report(h, point, &lease, |h| {
                    next_epoch(h);
                    // 新世代開始之後 human 又打了半行。
                    h.rx.record_human_tx_for_test(b"x", &*h.clock);
                });
                interactive_close(h, &lease);
            }
            Case::KeyAfterHumanCtrlC(point) => {
                let th = g.human(b"e");
                advance_to(h, th + MS);
                let accept = if matches!(point, HoldPoint::WriterNotReturned) { 1 } else { 2 };
                human_with_rx_before_report(&g, point, b"\x03l", accept, b"^C\r\nroot@t:/# ", 0, |_| {});
            }
            Case::KeyAfterLeaseCtrlC(point) => {
                let lease = stuck_half_line_lease(&g);
                lease_ctrl_c_with_prompt_before_report(h, point, &lease, |h| {
                    h.rx.record_human_tx_for_test(b"l", &*h.clock);
                });
                interactive_close(h, &lease);
            }
        }
        let resp = submit_resp(h, "printf X");
        assert_accepted_resp(&resp, what);
        let id = cmd_id_of(&resp);
        assert_waiting(h, &id, &format!("{what}：回報之後"));
        // 重新顯示的 `l` 也是一批新的 RX：舊候選同樣不得在此時結束半行。
        advance_tick(h, Duration::from_millis(1));
        h.inject_rx_reader_processed(b"l");
        advance_tick(h, Duration::from_millis(900));
        assert_waiting(h, &id, &format!("{what}：推進 900 ms 之後"));
    });
}

/// 舊連線的 human TX 已被 UART 接受、寫入結果還沒回報時裝置斷線重連。daemon 一定先收完舊 writer 的回報，才開新連線：
/// - 停止時 `IoWorker::finish_async` 先等 writer thread 結束才關閉序列埠並送 `WorkerStopped`，寫入結果由同一條 thread
///   回報，所以一定在 `WorkerStopped` 之前；
/// - `SessionCore` 收到 `WorkerStopped` 之前停在 RECOVERING，`device_attached` 不開埠；
/// - submit 還沒返回時 writer 持有 Fence 鎖，停止與換世代都要先取得同一把鎖。
///
/// 因此整合層做不出「重連之後舊回報才到」，由 `uart_bridge` 的單元測試（情況表 E1～E6）涵蓋；這裡鎖定上述保證，並確認
/// 重連回 READY 之後命令不等待、正常完成。
fn assert_old_report_precedes_new_connection(keys: &[u8]) {
    use sw_pal::fakes::FakeWriteStep;
    use sw_pal::{PalError, PalErrorKind};
    let lost = || PalError::plain(PalErrorKind::Io, "[Errno 5] Input/output error");
    let unknown = FakeWriteStep::UnknownPause { confirmed: 0, error: lost() };
    let confirmed = FakeWriteStep::AcceptThenErrorPause(keys.len(), lost());
    let cells = [
        ("結果不明".to_string(), Some(unknown)),
        ("已確認".to_string(), Some(confirmed)),
        ("submit 未返回".to_string(), None),
    ];
    each_cell(cells, |what, step| {
        let g = gate_rig();
        let h = &g.h;
        let held = match step {
            Some(step) => {
                h.dev.script_write(vec![step]);
                None
            }
            None => Some(hold_next_tx(h, HoldPoint::SubmitNotReturned, keys.len())),
        };
        let opened = h.dev.open_attempts();
        let _ = h.dev.take_tx();
        g.console.push_input(keys);
        match held.as_ref() {
            Some(held) => held.wait_accepted(),
            None => assert!(h.dev.wait_paused(Duration::from_secs(5)), "{what}：TX 未停在回報之前"),
        }
        // 新連線的登入探測（唯一的 `\n`；`keys` 不含換行）在舊連線關閉後自動送出，先備妥回應。
        h.dev.on_tx_reply(b"\n", READY_PROMPT.as_bytes());

        // 斷線後裝置馬上回來：舊 writer 還沒回報，不得開新連線。
        let attached = || ControlEvent::DeviceAttached {
            by_id: DEVICE_BY_ID.into(),
            real_path: REAL_PATH.into(),
        };
        h.send_control(ControlEvent::DeviceDetached {
            by_id: DEVICE_BY_ID.into(),
            reason: DetachReason::Removed,
        });
        h.send_control(attached());
        match held {
            Some(held) => {
                // actor 要取得 Fence 鎖才能停止舊連線，此時不得送 session 請求。
                assert!(h.fence.try_with(|_| ()).is_none(), "{what}：submit 期間不得換世代");
                assert_eq!(h.dev.open_attempts(), opened, "{what}：不得開新連線");
                held.release();
            }
            None => {
                h.wait_state("RECOVERING");
                h.send_control(attached());
                let _ = h.get_state();
                h.wait_state("RECOVERING");
                assert_eq!(h.fence.with(|f| f.active_epoch), None, "{what}：舊世代已失效");
                assert_eq!(h.dev.open_attempts(), opened, "{what}：不得開新連線");
                assert_eq!(h.dev.close_count(), 0, "{what}：舊連線尚未關閉");
                h.dev.release_pause();
            }
        }

        // BC-45（0.5.3 收斂 Q5）：排空期間的插回不再遺失，舊連線關閉後自動重新連線一次（0.5.2 停在 DETACHED，要再插一次）。
        h.wait_state("READY");
        assert_eq!(h.dev.close_count(), 1, "{what}：舊 writer 回報後才關閉舊連線");
        h.wait_for("重新 READY 的 prompt 已發布", |h| {
            h.rx.snapshot_from(0).text.ends_with(READY_PROMPT)
        });
        assert_eq!(h.dev.open_attempts(), opened + 1, "{what}：只開一條新連線");
        assert_eq!(h.rx.human_lines_open_for_test(), 0, "{what}：新連線沒有在途 human 行");
        assert!(!h.rx.human_tx_state().raw_line_open, "{what}：新連線沒有半行");
        submit_not_waiting_done(h, what);
    });
}

/// HL37：human 送 `e`，UART 已接受、回報未到時斷線重連；新連線上的命令不等待。
#[test]
fn i264_old_epoch_key_report_does_not_close_new_gate() {
    assert_old_report_precedes_new_connection(b"e");
}

/// HL38：同 HL37，human 送 `ls\r`：新連線上也不留在途 human 行。
#[test]
fn i264_old_epoch_enter_report_does_not_open_human_line() {
    assert_old_report_precedes_new_connection(b"ls\r");
}

/// HL39：TxWriter 回報 human raw 與 agent 命令的寫入結果時，帶的是送出當下的連線世代。正式路徑到不了這個交錯（見
/// HL37），所以在接受與回報之間以 `next_epoch` 直接把閘門推到下一個世代。
///
/// 不含 interactive_send：這個測試台只能以新的 human 位元組開出新半行，舊回報會先被 human 位元組次序的檢查擋下，分辨
/// 不出世代；由 `uart_bridge` 的單元測試 E3 涵蓋。
#[test]
fn i264_writer_reports_carry_sending_epoch() {
    use sw_pal::fakes::FakeWriteStep;
    use sw_pal::PalError;
    for keys in [&b"e"[..], b"ls\r"] {
        let what = String::from_utf8_lossy(keys).into_owned();
        let g = gate_rig();
        let h = &g.h;
        h.dev
            .script_write(vec![FakeWriteStep::UnknownPause { confirmed: 0, error: PalError::cancelled() }]);
        g.console.push_input(keys);
        assert!(h.dev.wait_paused(Duration::from_secs(5)), "{what:?}：TX 未停在回報之前");
        next_epoch(h);
        h.dev.release_pause();
        h.wait_for("human TX 回報完成", |h| h.rx.human_in_flight_for_test() == 0);
        assert_eq!(h.rx.human_lines_open_for_test(), 0, "{what:?}：不得在新世代開 human 行");
        assert!(!h.rx.human_tx_state().raw_line_open, "{what:?}：不得在新世代開半行");
    }

    let g = gate_rig();
    let h = &g.h;
    let command = b"printf X\n";
    let held = hold_next_tx(h, HoldPoint::WriterNotReturned, command.len());
    let id = submit(h, "printf X");
    held.wait_accepted();
    next_epoch(h);
    // 新世代開始之後 human 又打了半行。
    h.rx.record_human_tx_for_test(b"x", &*h.clock);
    held.release();
    // WAL 的 TX 列在回報之後才寫。
    wait_agent_tx(h, &id);
    assert!(h.rx.human_tx_state().raw_line_open, "舊命令的換行不得清掉新世代的半行");
}

/// B1：同批的 prompt＋未完成文字也留下「足夠後重分類」狀態，不能進入 200 ms 判定。
#[test]
fn i415_b1_same_batch_prompt_and_unfinished_tail() {
    for tail in ["ec", "\r\nKDBG:tick:"] {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"sleep 5\r");
        g.human(b"ec");
        let id = submit(h, "printf X");
        advance_to(h, th + SEC);
        h.inject_rx_reader_processed(format!("\r\nroot@t:/# {tail}").as_bytes());
        let [line, pending] = h.rx.human_gate_quiet_for_test();
        assert!(line.is_some() && pending.is_some(), "B1：同批須記住被重分類的候選：{line:?} {pending:?}");
        assert_eq!(line.unwrap().2, None, "B1：候選不足，不排 Q 結案");
        assert_eq!(pending.unwrap().2, None, "B1：pending 與閘門共用分類結果");
        advance_to(h, th + SEC + SETTLE + 900 * MS);
        assert_eq!(h.rx.human_lines_open_for_test(), 1);
        assert_waiting(h, &id, "B1：不走 200 ms、不開閘");
    }
}

/// 固定種子同時決定切分與 0～Q−1 ns 的批次間隔；mode=0 同批，mode=1 逐位元組。
fn b5_inject(h: &ActorRig, bytes: &[u8], seed: &mut u64, mode: u64) {
    let mut from = 0;
    while from < bytes.len() {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let n = match mode {
            0 => bytes.len(),
            1 => 1,
            _ => 1 + (*seed >> 32) as usize % 11,
        };
        let to = (from + n).min(bytes.len());
        if from > 0 {
            *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            advance_tick(h, Duration::from_nanos(*seed % q_ns()));
        }
        h.inject_rx_reader_processed(&bytes[from..to]);
        from = to;
    }
}

/// B2／B5：同一串 RX 任意切分，Enter 與回顯不開閘；新 prompt＋Q 才送 agent，結果一致。
fn b2_enter_scenario(regex: &str, prompt: &str, tail: &str, mode: u64) -> (u64, String, String) {
    let g = shipped_rig(regex, prompt);
    let h = &g.h;
    let mut seed = mode + 415;
    let th = g.human(b"sleep 5\r");
    g.human(b"ec");
    let id = submit(h, "printf X");
    advance_to(h, th + SEC);
    b5_inject(h, format!("\r\n{prompt}{tail}").as_bytes(), &mut seed, mode);
    advance_tick(h, Duration::from_millis(300));
    let tn = g.human(b"ho hi; sleep 10\r");
    b5_inject(h, b"ho hi; sleep 10\r\nhi\r\n", &mut seed, mode);
    advance_to(h, tn + 900 * MS);
    assert_waiting(h, &id, &format!("B2/B5：mode={mode} tail={tail:?}，新命令執行中零 TX"));
    let tf = tn + SEC;
    advance_to(h, tf);
    b5_inject(h, prompt.as_bytes(), &mut seed, mode);
    let tf = h.clock.mono_ns();
    advance_to(h, tf + q_ns() - 1);
    assert_waiting(h, &id, "B2/B5：Q−1 ns");
    advance_to(h, tf + q_ns());
    wait_agent_tx(h, &id);
    let elapsed = h.clock.mono_ns() - tf;
    advance_tick(h, Duration::from_millis(1));
    b5_inject(h, format!("printf X\r\nX\r\n{prompt}").as_bytes(), &mut seed, mode);
    advance_tick(h, Duration::from_millis(900));
    let record = h.wait_done(&id);
    (elapsed, record.get("status").and_then(PyValue::as_str).unwrap().to_string(), stdout_of(&record))
}

#[test]
fn i415_b2_same_batch_enter_opens_new_line() {
    for tail in ["ec", "\r\nKDBG:tick:"] {
        assert_eq!(b2_enter_scenario("(?m)^root@t:.*# ", READY_PROMPT, tail, 0), (q_ns(), "done".into(), "X".into()));
    }
}

#[test]
fn i415_b5_random_rx_partitions_preserve_gate_and_result() {
    // V053-6744bd9-4／C5：兩種 prompt，各跑同批、逐 byte、24 組固定種子；失敗一定印初始種子。
    for (name, regex, prompt) in [
        ("shell", "(?m)^root@t:.*# ", READY_PROMPT),
        ("op3", ".*[$#] $", "# "),
    ] {
        for tail in ["ec", "\r\nKDBG:tick:"] {
            let cells = (0..26).map(|mode| (format!("{name} tail={tail:?} seed={}", mode + 415), mode));
            each_cell(cells, |what, mode| {
                assert_eq!(b2_enter_scenario(regex, prompt, tail, mode),
                    (q_ns(), "done".into(), "X".into()), "C5：{what}");
            });
        }
    }
}

/// B3：Ctrl-U 的回顯恢復 prompt 後，自回顯起滿 Q 開閘（兩種 shell）。
#[test]
fn i415_b3_same_batch_ctrl_u_echo_reopens_after_quiet() {
    for echo in [b"\x08\x08\x1b[K".as_slice(), b"\rroot@t:/# \x1b[J".as_slice()] {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"sleep 5\r");
        g.human(b"ec");
        let id = submit(h, "printf X");
        advance_to(h, th + SEC);
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ec");
        advance_to(h, th + SEC + 300 * MS);
        g.human(b"\x15");
        let te = h.clock.mono_ns();
        h.inject_rx_reader_processed(echo);
        advance_to(h, te + q_ns() - 1);
        assert_waiting(h, &id, "B3：回顯＋Q−1 ns");
        advance_to(h, te + q_ns());
        wait_agent_tx(h, &id);
        let record = reply_and_finish(h, &id, R);
        assert_eq!(record.get("status"), Some(&PyValue::from("done")));
        assert_eq!(stdout_of(&record), "X");
    }
}

/// B4／C4：q、退格與方向鍵等到 W；Ctrl-C 依規則 3 在後續 prompt＋Q 開閘。
#[test]
fn i415_b4_same_batch_non_enter_keys_wait_until_w() {
    for key in [b"q".as_slice(), b"\x08\x08".as_slice(), b"\x1b[A".as_slice(), b"\x03".as_slice()] {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"less f\r");
        let id = submit(h, "printf X");
        advance_to(h, th + SEC);
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ls (END)");
        advance_to(h, th + SEC + 300 * MS);
        let tk = g.human(key);
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        if key == b"\x03" {
            advance_to(h, tk + q_ns() - 1);
            assert_waiting(h, &id, "C4：Ctrl-C prompt＋Q−1 ns");
            advance_to(h, tk + q_ns());
            wait_agent_tx(h, &id);
            assert_eq!(reply_and_finish(h, &id, R).get("status"), Some(&PyValue::from("done")));
            continue;
        }
        advance_to(h, tk + SETTLE + 900 * MS);
        assert_waiting(h, &id, "B4：半行不能走程式輸入判定");
        advance_to(h, tk + w_ns());
        assert_busy(h, &id, "B4：W 到期", tk + w_ns());
    }
}

/// B6：cat 完整樣式行照舊等 Q；真正給 less 的 q 照舊在 prompt＋200 ms 開閘。
#[test]
fn i415_b6_running_output_and_idle_path_unchanged() {
    let g = gate_rig();
    let h = &g.h;
    assert_eq!(h.rx.human_gate_quiet_for_test(), [None, None]);
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ec\r\nKDBG:tick:");
    assert_eq!(h.rx.human_gate_quiet_for_test(), [None, None], "B6：沒有 human 不做候選觀察");
    assert_eq!(human_gate_timer_at(h), None);
    g.human(b"cat f\r");
    let id = submit(h, "printf X");
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ls\r\nlog\r\n");
    let tp = h.clock.mono_ns();
    advance_to(h, tp + q_ns() - 1);
    assert_waiting(h, &id, "B6：cat 完整樣式行＋Q−1 ns");
    advance_to(h, tp + q_ns());
    wait_agent_tx(h, &id);
    assert_eq!(reply_and_finish(h, &id, R).get("status"), Some(&PyValue::from("done")));
    let g = gate_rig();
    let h = &g.h;
    let (tq, id) = less_quit_waiting(&g);
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
    let tp = tq + MS;
    advance_to(h, tp + SETTLE - 1);
    assert_waiting(h, &id, "B6：less 原本的 200 ms−1 ns");
    advance_to(h, tp + SETTLE);
    wait_agent_tx(h, &id);
    assert_eq!(reply_and_finish(h, &id, R).get("status"), Some(&PyValue::from("done")));
}

/// V053-6744bd9-1／B3、B5：重新顯示到清行超過 C，仍須從清行回顯重新觀察完整 Q。
#[test]
fn i415_review_late_ctrl_u_waits_full_quiet() {
    each_cell([("同批".into(), false), ("分批".into(), true)], |what, split| {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"sleep 5\r");
        g.human(b"ec");
        let id = submit(h, "printf X");
        advance_to(h, th + SEC);
        if split {
            h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
            advance_tick(h, Duration::from_millis(2));
            h.inject_rx_reader_processed(b"ec");
        } else {
            h.inject_rx_reader_processed(b"\r\nroot@t:/# ec");
        }
        advance_to(h, th + 2 * SEC);
        g.human(b"\x15");
        let te = h.clock.mono_ns();
        h.inject_rx_reader_processed(b"\x08\x08\x1b[K");
        assert_waiting(h, &id, &format!("{what}：清行回顯當下"));
        let [line, pending] = h.rx.human_gate_quiet_for_test();
        assert_eq!(line, pending, "{what}：兩邊須重設同一觀察");
        assert_eq!(line.unwrap().0, te, "{what}：C 從恢復候選的發布時刻起算");
        advance_to(h, te + q_ns() - 1);
        assert_waiting(h, &id, &format!("{what}：清行回顯＋Q−1 ns"));
        advance_to(h, te + q_ns());
        wait_agent_tx(h, &id);
        assert_eq!(reply_and_finish(h, &id, R).get("status"), Some(&PyValue::from("done")));
    });
}

/// V053-6744bd9-1／C2、C3：不足候選停頓滿 Q，補完後的連續輸出須等新的 C。
#[test]
fn i415_review_first_sufficient_output_starts_cap() {
    let cells = [
        ("shell", "(?m)^root@t:.*# ", "root@t:/# make all", " -j4\r\n"),
        ("op3", ".*[$#] $", "# checking deps...", "ok\r\n"),
    ].map(|(name, regex, partial, end)| (name.into(), (regex, partial, end)));
    each_cell(cells, |what, (regex, partial, end)| {
        let g = shipped_rig(regex, READY_PROMPT);
        let h = &g.h;
        let th = g.human(b"sh job.sh\r");
        advance_to(h, th + 10 * MS);
        h.inject_rx_reader_processed(partial.as_bytes());
        let id = submit(h, "printf X");
        advance_to(h, th + 2 * SEC);
        let tp = h.clock.mono_ns();
        h.inject_rx_reader_processed(end.as_bytes());
        assert_waiting(h, &id, &format!("{what}：首次足夠的候選當下"));
        let [line, pending] = h.rx.human_gate_quiet_for_test();
        assert_eq!(line, pending, "{what}：pending 與閘門須用同一觀察");
        assert_eq!(line.unwrap().0, tp, "{what}：未完成輸出不得消耗 C");
        let cap = sw_core::line_quiet::starvation_cap_ns(q_ns());
        for k in 1..=(cap / (45 * MS)) {
            advance_to(h, tp + k * 45 * MS);
            h.inject_rx_reader_processed(noise(k as usize).as_bytes());
            assert_waiting(h, &id, &format!("{what}：連續輸出第 {k} 批"));
        }
        advance_to(h, tp + cap - 1);
        assert_waiting(h, &id, &format!("{what}：新的 C−1 ns"));
        advance_to(h, tp + cap);
        wait_agent_tx(h, &id);
        assert_eq!(reply_and_finish(h, &id, R).get("status"), Some(&PyValue::from("done")));
    });
}

/// V053-6744bd9-2／B6：Ctrl-C 取消重新顯示的半行，prompt＋Q 結清，分批與同批一致。
#[test]
fn i415_review_ctrl_c_cancels_redisplayed_half_line() {
    each_cell([("同批".into(), false), ("分批".into(), true)], |what, split| {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"sleep 5\r");
        g.human(b"ec");
        let id = submit(h, "printf X");
        advance_to(h, th + SEC);
        if split {
            h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
            advance_tick(h, Duration::from_millis(2));
            h.inject_rx_reader_processed(b"ec");
        } else {
            h.inject_rx_reader_processed(b"\r\nroot@t:/# ec");
        }
        advance_to(h, th + SEC + 300 * MS);
        g.human(b"\x03");
        let tp = h.clock.mono_ns();
        h.inject_rx_reader_processed(b"^C\r\nroot@t:/# ");
        assert!(!h.rx.human_tx_state().raw_line_open, "{what}：Ctrl-C 後的 prompt 結束半行");
        advance_to(h, tp + q_ns() - 1);
        assert_waiting(h, &id, &format!("{what}：Ctrl-C prompt＋Q−1 ns"));
        advance_to(h, tp + q_ns());
        wait_agent_tx(h, &id);
        assert_eq!(reply_and_finish(h, &id, R).get("status"), Some(&PyValue::from("done")));
    });
}

/// V053-6744bd9-2／B6：執行中 cat 的樣式行加未完成尾行，仍能以 Ctrl-C 與新 prompt 結束。
#[test]
fn i415_review_ctrl_c_interrupts_partial_program_output() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"cat f\r");
    let id = submit(h, "printf X");
    advance_to(h, th + 10 * MS);
    h.inject_rx_reader_processed(b"root@t:/# ls\r\npartial");
    advance_to(h, th + 300 * MS);
    g.human(b"\x03");
    let tp = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"^C\r\nroot@t:/# ");
    assert!(!h.rx.human_tx_state().raw_line_open, "執行中程式的 Ctrl-C 仍結束半行");
    advance_to(h, tp + q_ns() - 1);
    assert_waiting(h, &id, "cat：Ctrl-C prompt＋Q−1 ns");
    advance_to(h, tp + q_ns());
    wait_agent_tx(h, &id);
    assert_eq!(reply_and_finish(h, &id, R).get("status"), Some(&PyValue::from("done")));
}

/// C1：115200 持續 log 多數批次停在半行；同批與分批的第一個候選都在首批＋C 開閘。
#[test]
fn i415_c1_continuous_partial_logs_keep_first_cap() {
    for split in [false, true] {
        for (period, width) in [(10 * MS, 1), (27 * MS, 7), (45 * MS, 29)] {
            let g = gate_rig();
            let h = &g.h;
            let th = g.human(b"sh job.sh\r");
            let id = submit(h, "printf X");
            let tp = th + SEC;
            advance_to(h, tp);
            if split {
                h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
                advance_to(h, tp + MS);
                h.inject_rx_reader_processed(b"\r\nlog:");
            } else {
                h.inject_rx_reader_processed(b"\r\nroot@t:/# \r\nlog:");
            }
            let cap = sw_core::line_quiet::starvation_cap_ns(q_ns());
            let mut at = tp + MS;
            let mut k = 0;
            // 每五批才補一個換行，其餘持續追加未完成文字；每次恢復都重設 C 會永遠等不到。
            while at + period < tp + cap - 1 {
                at += period;
                advance_to(h, at);
                k += 1;
                let text = if k % 5 == 0 { "x\r\n".into() } else { "x".repeat(width) };
                h.inject_rx_reader_processed(text.as_bytes());
                assert_waiting(h, &id, "C1：連續 RX 尚未到首批＋C");
            }
            advance_to(h, tp + cap - 1);
            h.inject_rx_reader_processed(b"end\r\n");
            let [line, pending] = h.rx.human_gate_quiet_for_test();
            assert_eq!(line, pending, "C1：human 與 pending 同一起點");
            assert_eq!(line.unwrap().0, tp, "C1：split={split} period={period} width={width}");
            assert_waiting(h, &id, "C1：首批＋C−1 ns");
            advance_to(h, tp + cap);
            wait_agent_tx(h, &id);
            assert_eq!(h.clock.mono_ns(), tp + cap, "C1：首批＋C 開閘");
            assert!(!h.rx.human_tx_state().pending_human, "C1：pending 同時結清");
            // 開閘後仍持續印到三秒，不靠輸出停止才送 agent。
            while at + period < tp + 3 * SEC {
                at = (at + period).max(h.clock.mono_ns() + period);
                advance_to(h, at);
                h.inject_rx_reader_processed(if k % 5 == 0 { b"x\r\n" } else { b"x" });
                k += 1;
            }
            advance_to(h, tp + 3 * SEC);
            h.inject_rx_reader_processed(b"x");
            let record = reply_and_finish(h, &id, b"\r\nprintf X\r\nX\r\nroot@t:/# ");
            assert_eq!(record.get("status"), Some(&PyValue::from("done")));
        }
    }
}

/// V053-9daecc9-1／C1、C5：同流在換行兩側切分，C 前不補換行，批末半行也必須在 C 開閘。
#[test]
fn i415_review_continuous_log_partition_at_cap() {
    for (regex, prompt) in [("(?m)^root@t:.*# ", READY_PROMPT), (".*[$#] $", "op3# ")] {
        for mode in 0..3 {
            for (period, width) in [(13 * MS, 4), (20 * MS, 1), (31 * MS, 12), (49 * MS, 37)] {
                let g = shipped_rig(regex, prompt);
                let h = &g.h;
                let th = g.human(b"sh job.sh\r");
                let id = submit(h, "printf X");
                let tp = th + SEC;
                advance_to(h, tp);
                h.inject_rx_reader_processed(format!("\r\n{prompt}\r\nlog:").as_bytes());
                let cap = sw_core::line_quiet::starvation_cap_ns(q_ns());
                let mut at = tp;
                let initial_seed = 0x415_9daecc9_u64;
                let mut seed = initial_seed;
                while at + period < tp + cap {
                    at += period;
                    advance_to(h, at);
                    let line = format!("{}\r\n", "x".repeat(width));
                    let batch = format!("{line}log:");
                    match mode {
                        0 => h.inject_rx_reader_processed(batch.as_bytes()),
                        1 => {
                            h.inject_rx_reader_processed(line.as_bytes());
                            h.inject_rx_reader_processed(b"log:");
                        }
                        _ => {
                            // 隨機切分全部使用 0 ns 間隔，同一資料流與發布時間只改切分位置。
                            let mut from = 0;
                            while from < batch.len() {
                                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                                let to = (from + 1 + (seed >> 32) as usize % 9).min(batch.len());
                                h.inject_rx_reader_processed(&batch.as_bytes()[from..to]);
                                from = to;
                            }
                        }
                    }
                    assert_waiting(
                        h,
                        &id,
                        &format!("mode={mode} period={period} width={width} seed={initial_seed}"),
                    );
                }
                advance_to(h, tp + cap - 1);
                assert_waiting(h, &id, "批末半行：C−1 ns");
                advance_to(h, tp + cap);
                let record = h.command_get(&id);
                assert_eq!(record.get("status"), Some(&PyValue::from("running")),
                "C：prompt={prompt} mode={mode} period={period} width={width} seed={initial_seed}：{record:?}");
                wait_agent_tx(h, &id);
                assert!(!h.rx.human_tx_state().pending_human, "C：pending 同時結清");
                while at + period < tp + 3 * SEC {
                    at = (at + period).max(h.clock.mono_ns() + period);
                    advance_to(h, at);
                    h.inject_rx_reader_processed(b"x\r\nlog:");
                }
                assert_eq!(cmd_tx_rows(h, &id).len(), 1, "三秒持續輸出只送一次 agent");
                assert_eq!(
                    reply_and_finish(h, &id, format!("\r\nprintf X\r\nX\r\n{prompt}").as_bytes())
                        .get("status"),
                    Some(&PyValue::from("done"))
                );
            }
        }
    }
}

/// V053-9daecc9-2／C2、C5：停頓後同批新 prompt＋半行，C 起點與零間隔分批一致。
#[test]
fn i415_review_restart_cap_uses_new_prompt_inside_batch() {
    for split in [false, true] {
        for (regex, prompt) in [("(?m)^root@t:.*# ", "root@t:/# "), (".*[$#] $", "op3# ")] {
            let g = shipped_rig(regex, prompt);
            let h = &g.h;
            let th = g.human(b"sh job.sh\r");
            let id = submit(h, "printf X");
            advance_to(h, th + 10 * MS);
            h.inject_rx_reader_processed(format!("{prompt}ec").as_bytes());
            let tp = th + SEC;
            advance_to(h, tp);
            if split {
                h.inject_rx_reader_processed(format!("\r\n{prompt}").as_bytes());
                h.inject_rx_reader_processed(b"\r\nlog:");
            } else {
                h.inject_rx_reader_processed(format!("\r\n{prompt}\r\nlog:").as_bytes());
            }
            let [line, pending] = h.rx.human_gate_quiet_for_test();
            assert_eq!(
                line.unwrap().0,
                tp,
                "split={split} prompt={prompt}：新候選當批重啟 C"
            );
            assert_eq!(pending.unwrap().0, tp, "pending 同一起點");
            let cap = sw_core::line_quiet::starvation_cap_ns(q_ns());
            for k in 1..=(cap / (20 * MS) - 1) {
                advance_to(h, tp + k * 20 * MS);
                // 完成尾行前只有普通文字，不能把舊 prompt 重掃成新起點。
                h.inject_rx_reader_processed(if k < 15 { b"more" } else { b"x\r\nlog:" });
                assert_waiting(h, &id, "新 C 之前");
                for quiet in h.rx.human_gate_quiet_for_test().into_iter().flatten() {
                    assert_eq!(quiet.0, tp, "普通輸出不得再次重啟 C");
                }
            }
            advance_to(h, tp + cap - 1);
            assert_waiting(h, &id, "新 C−1 ns");
            advance_to(h, tp + cap);
            wait_agent_tx(h, &id);
            assert!(!h.rx.human_tx_state().pending_human);
            let response = format!("\r\nprintf X\r\nX\r\n{prompt}");
            assert_eq!(
                reply_and_finish(h, &id, response.as_bytes()).get("status"),
                Some(&PyValue::from("done"))
            );
        }
    }
}

/// V053-9daecc9-3：Ctrl-U 的跨 TX 清行候選，尾端／完整 log／未完成 log 兩份觀察必須同步。
#[test]
fn i415_review_ctrl_u_echo_with_log_keeps_pending_in_sync() {
    for suffix in [b"".as_slice(), b"\r\nlog\r\n", b"\r\nlog:"] {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"sleep 5\r");
        g.human(b"ec");
        let id = submit(h, "printf X");
        advance_to(h, th + SEC);
        h.inject_rx_reader_processed(b"\r\nroot@t:/# ec");
        advance_to(h, th + 2 * SEC);
        g.human(b"\x15");
        let te = h.clock.mono_ns();
        let mut echo = b"\x08\x08\x1b[K".to_vec();
        echo.extend_from_slice(suffix);
        h.inject_rx_reader_processed(&echo);
        let [line, pending] = h.rx.human_gate_quiet_for_test();
        assert_eq!(line, pending, "suffix={suffix:?}：清行後觀察同步");
        assert_eq!(line.unwrap().0, te, "清行當批重新起算 C");
        advance_to(h, te + q_ns() - 1);
        assert_waiting(h, &id, "Ctrl-U＋Q−1 ns");
        advance_to(h, te + q_ns());
        if suffix == b"\r\nlog:" {
            assert_waiting(h, &id, "未完成 log 不得僅因靜置 Q 開閘");
            assert!(h.rx.human_tx_state().pending_human);
            h.inject_rx_reader_processed(b"end\r\n");
            advance_tick(h, Duration::from_nanos(q_ns()));
        }
        wait_agent_tx(h, &id);
        assert!(
            !h.rx.human_tx_state().pending_human,
            "開閘時 pending 必須結清"
        );
        assert_eq!(
            reply_and_finish(h, &id, R).get("status"),
            Some(&PyValue::from("done"))
        );
    }
}

/// C2 的反向防線：普通文字只是延長舊 prompt 半行，不得消耗 restart_cap 或啟用舊 C。
#[test]
fn i415_review_old_prompt_prefix_cannot_restart_cap() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"sh job.sh\r");
    let id = submit(h, "printf X");
    let old = th + 10 * MS;
    advance_to(h, old);
    h.inject_rx_reader_processed(b"root@t:/# ec");
    let resume = th + 2 * SEC;
    for k in 0..=35 {
        advance_to(h, resume + k * 20 * MS);
        h.inject_rx_reader_processed(b"more");
        assert_waiting(h, &id, "靜置後普通文字不能充當新 prompt");
        for quiet in h.rx.human_gate_quiet_for_test().into_iter().flatten() {
            assert_eq!(quiet.0, old, "舊前綴不是新證據");
            assert_eq!(quiet.2, None, "編輯半行不排 Q 或 C");
        }
    }
    let tp = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
    for quiet in h.rx.human_gate_quiet_for_test().into_iter().flatten() {
        assert_eq!(quiet.0, tp, "新 prompt 才重新起算");
    }
    advance_to(h, tp + q_ns() - 1);
    assert_waiting(h, &id, "新 prompt＋Q−1 ns");
    advance_to(h, tp + q_ns());
    wait_agent_tx(h, &id);
    assert!(!h.rx.human_tx_state().pending_human);
    assert_eq!(
        reply_and_finish(h, &id, R).get("status"),
        Some(&PyValue::from("done"))
    );
}

/// Ctrl-U 跨 TX 邊界只接受已還原的 prompt；完整 log 不能把仍有字的編輯列變成 pending 候選。
#[test]
fn i415_review_ctrl_u_partial_clear_cannot_cross_tx_boundary() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"sleep 5\r");
    g.human(b"ec");
    advance_to(h, th + SEC);
    h.inject_rx_reader_processed(b"\r\nroot@t:/# ec");
    advance_to(h, th + 2 * SEC);
    g.human(b"\x15");
    let te = h.clock.mono_ns();
    // 只擦掉 c，畫面仍是 root@t:/# e；這不是已還原的 prompt。
    h.inject_rx_reader_processed(b"\x08\x1b[K\r\nlog\r\n");
    assert_eq!(h.rx.human_gate_quiet_for_test()[1], None, "未還原 prompt 不可跨 TX 邊界");
    advance_to(h, te + q_ns());
    assert!(h.rx.human_tx_state().pending_human, "未還原的 echo 不結清 BC-22");
}


/// D1／D2：舊 log 補完與下一行在同批出現，兩種零間隔切法都在新的 C 開閘。
fn segmented_review_pair(program_input: bool) {
    each_cell([("整批".into(), false), ("換行切開".into(), true)], |what, split| {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(if program_input { b"less f\r" } else { b"sh job.sh\r" });
        if program_input {
            h.inject_rx_reader_processed(b"less f\r\nline1\r\n(END)");
            g.human(b"q");
        }
        let id = submit(h, "printf X");
        let first = th + 10 * MS;
        advance_to(h, first);
        if split {
            for part in "\r\nroot@t:/# \r\nlog:".split_inclusive('\n') {
                h.inject_rx_reader_processed(part.as_bytes());
            }
        } else {
            h.inject_rx_reader_processed(b"\r\nroot@t:/# \r\nlog:");
        }
        let start = if program_input { first } else { first + SEC };
        advance_to(h, start);
        let cap = sw_core::line_quiet::starvation_cap_ns(q_ns());
        for k in 0..(cap / (20 * MS)) {
            advance_to(h, start + k * 20 * MS);
            if split {
                h.inject_rx_reader_processed(b"x\r\n");
                h.inject_rx_reader_processed(b"log:");
            } else {
                h.inject_rx_reader_processed(b"x\r\nlog:");
            }
            assert_waiting(h, &id, what);
        }
        advance_to(h, start + cap - 1);
        assert_waiting(h, &id, "C−1 ns");
        advance_to(h, start + cap);
        assert_eq!(h.command_get(&id).get("status"), Some(&PyValue::from("running")), "{what}：C 當下開閘");
        wait_agent_tx(h, &id);
        assert_eq!(cmd_tx_rows(h, &id).len(), 1, "{what}：只送一次");
        assert!(!h.rx.human_tx_state().pending_human, "{what}：pending 同時清除");
        assert_eq!(reply_and_finish(h, &id, R).get("status"), Some(&PyValue::from("done")));
    });
}

/// V053-289187e-1：停頓後沒有新 prompt，補完舊 log 仍必須重啟 C。
#[test]
fn i415_d1_old_log_completed_after_gap_pair() {
    segmented_review_pair(false);
}

/// V053-289187e-2：同一 prompt 切換 Q／C 資格，不得重設 less／q 的 200 ms。
#[test]
fn i415_d2_less_quit_prompt_identity_pair() {
    segmented_review_pair(true);
}


/// V053-1dc74e3-1：同一行清除後的新 prompt（連字面相同也算）必須重新等滿 200 ms。
#[test]
fn i415_review_redrawn_prompt_gets_own_half_line_deadline() {
    for prompt in ["root@t:/new# ", "root@t:/old# "] {
        for split in [false, true] {
            let g = gate_rig();
            let h = &g.h;
            let th = g.human(b"less f\r");
            h.inject_rx_reader_processed(b"less f\r\n(END)");
            g.human(b"q");
            let id = submit(h, "printf X");
            let first = th + MS;
            advance_to(h, first);
            if split {
                h.inject_rx_reader_processed(b"\r\n");
                h.inject_rx_reader_processed(b"root@t:/old# ");
            } else {
                h.inject_rx_reader_processed(b"\r\nroot@t:/old# ");
            }
            advance_to(h, first + MS);
            h.inject_rx_reader_processed(b"output\r\x1b[2K");
            let redrawn = first + 300 * MS;
            advance_to(h, redrawn);
            assert_waiting(h, &id, "清行後沒有候選");
            h.inject_rx_reader_processed(prompt.as_bytes());
            advance_to(h, redrawn + q_ns());
            assert_waiting(h, &id, "新 prompt 滿 Q 仍須等 200 ms");
            advance_to(h, redrawn + SETTLE - 1);
            assert_waiting(h, &id, "新 prompt＋200 ms−1 ns");
            advance_to(h, redrawn + SETTLE);
            wait_agent_tx(h, &id);
            let rows = cmd_tx_rows(h, &id);
            assert_eq!(rows.len(), 1, "split={split} prompt={prompt}");
            assert_eq!(rows[0].get("mono_ts_ns").and_then(PyValue::as_i64), Some((redrawn + SETTLE) as i64));
            assert!(!h.rx.human_tx_state().pending_human);
            assert_eq!(reply_and_finish(h, &id, R).get("status"), Some(&PyValue::from("done")));
        }
    }
}

/// E1：整批與換行零間隔切開皆走相同發布入口。
fn inject_prompt_identity_rx(h: &ActorRig, text: &str, split: bool) {
    if split {
        for part in text.split_inclusive('\n') {
            h.inject_rx_reader_processed(part.as_bytes());
        }
    } else {
        h.inject_rx_reader_processed(text.as_bytes());
    }
}

/// V053-8ac6347-1：log 的 CR 沒有新 prompt，不能丟掉已定下的重顯半行判定。
#[test]
fn i415_e1_log_cr_preserves_redisplayed_half_line() {
    for split in [false, true] {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"less f\r");
        h.inject_rx_reader_processed(b"less f\r\n(END)");
        g.human(b"q");
        let id = submit(h, "printf X");
        let first = th + MS;
        advance_to(h, first);
        inject_prompt_identity_rx(h, "\r\nroot@t:/# ", split);
        advance_to(h, first + MS);
        h.inject_rx_reader_processed(b"q");
        advance_to(h, first + SETTLE);
        assert_waiting(h, &id, "已定下重顯 q 的半行判定");
        advance_to(h, first + 300 * MS);
        inject_prompt_identity_rx(h, "\rlog\r\n", split);
        advance_to(h, first + 501 * MS);
        assert_waiting(h, &id, "log 的 CR 不是新 prompt，半行仍受保護");
        g.human(b"\x15");
        h.inject_rx_reader_processed(b"\r\x1b[2Kroot@t:/# ");
        advance_to(h, first + 501 * MS + q_ns());
        wait_agent_tx(h, &id);
        assert_eq!(cmd_tx_rows(h, &id).len(), 1, "split={split}：清行後恰一筆 TX");
        assert_eq!(reply_and_finish(h, &id, R).get("status"), Some(&PyValue::from("done")));
    }
}

/// V053-c9c2508-1：各次清行都沒有完整 prompt，不能跨重畫拼接並丟掉既定半行保護。
#[test]
fn i415_e1_separate_redraws_cannot_form_new_prompt() {
    let cells = ["\r", "\x1b[G", "\x1b[1G"].into_iter().flat_map(|home| {
        [false, true].into_iter().map(move |split| (format!("home={home:?} split={split}"), (home, split)))
    });
    each_cell(cells, |what, (home, split)| {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"less f\r");
        h.inject_rx_reader_processed(b"less f\r\n(END)");
        g.human(b"q");
        let id = submit(h, "printf X");
        let first = th + MS;
        advance_to(h, first);
        inject_prompt_identity_rx(h, "\r\nroot@t:/# ", split);
        advance_to(h, first + MS);
        h.inject_rx_reader_processed(b"q");
        advance_to(h, first + 300 * MS);
        assert_waiting(h, &id, "200 ms 已定下重顯 q 的半行判定");
        // root@ 與 t:/# 分別出現在兩次清行後，任何一次畫面都不含完整 prompt。
        let redraws = format!("{home}\x1b[2Kroot@{home}\x1b[2Kt:/# \r\nlog\r\n");
        inject_prompt_identity_rx(h, &redraws, split);
        advance_to(h, first + 501 * MS);
        assert_waiting(h, &id, what);
        // BC-22 的 prompt 觀察可已結清；阻擋 agent 的是 issue 264 的重顯半行。
        let state = h.rx.human_tx_state();
        assert!(state.raw_line_open, "重顯半行仍在途");
        assert!(!state.pending_human, "BC-22 已依舊 prompt 靜置結清");
        g.human(b"\x15");
        h.inject_rx_reader_processed(b"\r\x1b[2Kroot@t:/# ");
        advance_to(h, first + 501 * MS + q_ns());
        wait_agent_tx(h, &id);
        assert_eq!(cmd_tx_rows(h, &id).len(), 1, "清行後恰一筆 TX");
        assert!(!h.rx.human_tx_state().pending_human);
        assert_eq!(reply_and_finish(h, &id, R).get("status"), Some(&PyValue::from("done")));
    });
}

fn redrawn_prompt_identity_pair(home: &str) {
    for prompt in ["root@t:/new# ", "root@t:/old# "] {
        for split in [false, true] {
            let g = gate_rig();
            let h = &g.h;
            let th = g.human(b"less f\r");
            h.inject_rx_reader_processed(b"less f\r\n(END)");
            g.human(b"q");
            let id = submit(h, "printf X");
            let first = th + MS;
            advance_to(h, first);
            inject_prompt_identity_rx(h, "\r\nroot@t:/old# ", split);
            advance_to(h, first + MS);
            h.inject_rx_reader_processed(format!("output{home}\x1b[2K").as_bytes());
            let redrawn = first + 300 * MS;
            advance_to(h, redrawn);
            assert_waiting(h, &id, "清行後沒有候選");
            h.inject_rx_reader_processed(prompt.as_bytes());
            advance_to(h, redrawn + q_ns());
            assert_waiting(h, &id, "新 prompt 滿 Q 仍須等 200 ms");
            advance_to(h, redrawn + SETTLE - 1);
            assert_waiting(h, &id, "新 prompt＋200 ms−1 ns");
            advance_to(h, redrawn + SETTLE);
            wait_agent_tx(h, &id);
            let rows = cmd_tx_rows(h, &id);
            assert_eq!(rows.len(), 1, "home={home:?} split={split} prompt={prompt}");
            assert_eq!(rows[0].get("mono_ts_ns").and_then(PyValue::as_i64), Some((redrawn + SETTLE) as i64));
            assert!(!h.rx.human_tx_state().pending_human);
            assert_eq!(reply_and_finish(h, &id, R).get("status"), Some(&PyValue::from("done")));
        }
    }
}

/// V053-1dc74e3-1：CSI 1G／G 回第一欄清行後的新 prompt 有自己的 200 ms。
#[test]
fn i415_e1_cursor_home_redraw_gets_new_identity() {
    for home in ["\x1b[1G", "\x1b[G"] {
        redrawn_prompt_identity_pair(home);
    }
}

/// E1 反方向：CR 清行後真的出現新 prompt 時，同字面也不能沿用舊判定。
#[test]
fn i415_e1_cr_redraw_gets_new_identity() {
    redrawn_prompt_identity_pair("\r");
}

/// V053-1dc74e3-2：C 已過之後補換行才恢復候選，結清不能倒填成舊 C。
#[test]
fn i415_review_restored_candidate_settles_at_restoring_rx() {
    for split in [false, true] {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"sh job.sh\r");
        let id = submit(h, "printf X");
        let first = th + MS;
        advance_to(h, first);
        if split {
            h.inject_rx_reader_processed(b"\r\n");
            h.inject_rx_reader_processed(READY_PROMPT.as_bytes());
        } else {
            h.inject_rx_reader_processed(b"\r\nroot@t:/# ");
        }
        for k in 1..40 {
            advance_to(h, first + k * 20 * MS);
            h.inject_rx_reader_processed(b"x");
            assert_waiting(h, &id, "未完成 log 沒有可用候選");
            assert!(h.rx.human_tx_state().pending_human);
        }
        let restored = first + 800 * MS;
        advance_to(h, restored);
        assert_waiting(h, &id, "補換行之前");
        h.inject_rx_reader_processed(b"\r\n");
        wait_agent_tx(h, &id);
        assert_eq!(cmd_tx_rows(h, &id).len(), 1);
        assert!(!h.rx.human_tx_state().pending_human);
        assert_eq!(h.rx.pending_settled_at_for_test(), Some(restored), "split={split}：只能在恢復當批結清");
        assert_eq!(reply_and_finish(h, &id, R).get("status"), Some(&PyValue::from("done")));
    }
}

/// D1／D5：固定種子組合 prompt、完整／未完 log、Q 兩側停頓與 less／q，實際比較 TX、終態及 pending 事件。
#[test]
fn i415_d1_seeded_partition_property_200() {
    fn next(seed: &mut u64) -> u64 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        *seed >> 32
    }
    fn run(case: u64, mode: u64) -> (i64, Option<u64>, PyValue) {
        let mut seed = 0x415_d1_d2_d3 ^ case;
        let (regex, prompt) = if next(&mut seed) % 2 == 0 {
            ("(?m)^root@t:.*# ", READY_PROMPT)
        } else { (".*[$#] $", "op3# ") };
        let g = shipped_rig(regex, prompt);
        let h = &g.h;
        let program = next(&mut seed) % 2 == 0;
        let th = g.human(if program { b"less f\r" } else { b"sh job.sh\r" });
        if program {
            h.inject_rx_reader_processed(b"less f\r\n(END)");
            g.human(b"q");
        }
        let mut req = agent_submit("printf X");
        req.timeout_s = 30.0;
        let response = h.request(SessionRequest::Submit(req));
        let id = cmd_id_of(&response);
        let mut at = th + MS;
        let mut events = vec![(at, format!("\r\n{prompt}\r\nlog:"))];
        for _ in 0..6 {
            at += match next(&mut seed) % 4 {
                0 => q_ns() + 3 * MS,
                1 => SEC,
                _ => 1 + next(&mut seed) % (q_ns() - 1),
            };
            let text = match next(&mut seed) % 5 {
                0 => format!("x\r\n{prompt}\r\nlog:"),
                1 => "x\r\ncomplete\r\n".into(),
                2 => "more".into(),
                _ => "x\r\nlog:".into(),
            };
            events.push((at, text));
        }
        if case < 2 {
            let start = th + if program { MS } else { SEC };
            events.truncate(1);
            for k in 0..25 {
                events.push((start + k * 20 * MS, "x\r\nlog:".into()));
            }
            at = start + 500 * MS;
        }
        // 最後補完半行並提供明確 prompt；即使前段沒有可用候選，也須在 W 前完成。
        at += q_ns() + MS;
        events.push((at, format!("end\r\n{prompt}")));
        let mut cuts = 0x415_cafe ^ case;
        for (at, text) in events {
            advance_to(h, at);
            match mode {
                0 => h.inject_rx_reader_processed(text.as_bytes()),
                1 => for part in text.split_inclusive('\n') { h.inject_rx_reader_processed(part.as_bytes()); },
                _ => {
                    let mut from = 0;
                    while from < text.len() {
                        let to = (from + 1 + next(&mut cuts) as usize % 7).min(text.len());
                        h.inject_rx_reader_processed(&text.as_bytes()[from..to]);
                        from = to;
                    }
                }
            }
        }
        advance_to(h, at + q_ns() + SETTLE);
        wait_agent_tx(h, &id);
        let rows = cmd_tx_rows(h, &id);
        assert_eq!(rows.len(), 1, "case={case} mode={mode}：恰一次 TX");
        let tx = rows[0].get("mono_ts_ns").and_then(PyValue::as_i64).expect("TX 時刻");
        assert!(!h.rx.human_tx_state().pending_human, "case={case} mode={mode}");
        let record = reply_and_finish(h, &id, format!("\r\nprintf X\r\nX\r\n{prompt}").as_bytes());
        assert_eq!(record.get("status"), Some(&PyValue::from("done")), "case={case} mode={mode}：{record:?}");
        (tx, h.rx.pending_settled_at_for_test(), record.get("status").unwrap().clone())
    }
    // 彼此獨立的純替身測試台；四條測試執行緒只縮短牆鐘時間，不共享時鐘或 RX。
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..4).map(|worker| scope.spawn(move || {
            for case in (worker..200).step_by(4) {
                let whole = run(case, 0);
                let newline = run(case, 1);
                let arbitrary = run(case, 2);
                assert_eq!(whole, newline, "seed=0x415_d1_d2_d3 case={case}：換行切分完全一致");
                assert_eq!(whole.2, arbitrary.2, "case={case}：命令終態");
                // D5：任意切分不得提早送出；至多延遲 Q＋200 ms。
                assert!(arbitrary.0 >= whole.0 && arbitrary.0 - whole.0 <= (q_ns() + SETTLE) as i64,
                    "case={case}：TX whole={whole:?} arbitrary={arbitrary:?}");
                let (Some(a), Some(b)) = (whole.1, arbitrary.1) else { panic!("case={case}：必須有 pending 清除事件") };
                assert!(a.abs_diff(b) <= q_ns() + SETTLE, "case={case}：pending whole={a} arbitrary={b}");
            }
        })).collect();
        for worker in workers { worker.join().unwrap(); }
    });
}
