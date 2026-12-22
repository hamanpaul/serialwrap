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
use sw_core::mailbox::ControlEvent;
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
    control: crossbeam_channel::Receiver<ControlEvent>,
}

impl GuardHub {
    fn spawn(h: &ActorRig, fake: &FakeConsoleFactory) -> GuardHub {
        let (control_tx, control) = crossbeam_channel::unbounded();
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

/// 指定 console 送出 human 按鍵並等該次 TX 寫進 WAL（以筆數判斷，同內容可重複送）。
fn human_via(h: &ActorRig, console: &FakeConsoleRef, bytes: &[u8]) -> u64 {
    let before = tx_count(h, bytes);
    let at = h.clock.mono_ns();
    console.push_input(bytes);
    h.wait_for("human TX 寫出", |h| tx_count(h, bytes) > before);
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
