//! issue 364 人機仲裁閘門（0.5.2，OD-120、OD-122）：human 從 raw console 送出一行、板子尚未回 prompt 時，
//! agent 命令先在佇列等待，human 行結案（出現 prompt 候選）後才開始；等到上限仍未結案就回 SESSION_BUSY。
//!
//! 共同約定（與 `i363_364_guards.rs` 一致）：
//! - 一律使用 `ActorRig::new_with_controlled_clock`，FakeClock 只由測試以 `h.clock.advance` 加 `ControlEvent::Tick`
//!   推進；只等明確事件（`wait_tx`、`inject_rx_reader_processed`、RPC 回覆、命令紀錄），不以牆鐘 sleep 等待。
//! - 每個測試台建立後以 `set_line_quiet_override_for_test(None)` 清除 ActorRig 預設的靜置覆寫，使本檔跟隨產品 Q。
//! - human 列：`ActorRig::new_with_hub` 的 hub 不使用受控時鐘，因此比照 `i363_364_guards.rs` 的寫法，在受控時鐘
//!   測試台旁接上一個以 `h.clock` 建立的 ConsoleHub（PTY 替身），raw owner console 以 `SessionRequest::ConsoleAttach`
//!   登記後由 `HubCmd::AdoptPty` 交給該 hub；human 按鍵一律由 `console.push_input` 經 hub 送進 actor。
//! - 0.5.2 起 agent line 命令有靜置觀察期 Q 與 500 ms 上限（issue 363），所以 issue 364 的列**不斷言閘門打開或命令
//!   完成的確切時刻**：證明「還在等」就在條件成立前的某一刻斷言等待中；證明「已開始」「已完成」就把時鐘推進到該條件
//!   之後 900 ms 以上再斷言。W 與 Cmax 的到期邊界是例外：精確斷言到期前 1 ns 仍在等待、到期當下為 BUSY。
//! - issue 415（BC-27 擴充）的列例外：閘門的結案觀察與 agent line 命令同一套 Q、C（`line_quiet.rs`），這些列精確斷言
//!   開閘時刻（到期前 1 ns 仍在等待、到期當下送出 agent TX）。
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
use sw_pal::fakes::serial::FakeWriteStep;
use sw_pal::traits::Clock;
use sw_proto::pycompat::iso_utc_now;
use sw_proto::pyjson::{loads, PyDict, PyValue};

const READY_PROMPT: &str = "root@t:/# ";
/// R6：最後一次 human TX 起算的等待上限。
const W: Duration = Duration::from_secs(10);
/// R6：命令第一次被擋起算的總上限。
const CMAX: Duration = Duration::from_secs(60);
/// agent 預設命令 `printf X` 的回應批。
const R: &[u8] = b"printf X\r\nX\r\nroot@t:/# ";
const NOISE_PERIOD: Duration = Duration::from_millis(45);
const MS: u64 = 1_000_000;
const SEC: u64 = 1_000_000_000;
const HUMAN: &str = "i364-human";
const HUMAN_LINE_CONSOLE: &str = "i364-line";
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

fn submit_with(h: &ActorRig, cmd: &str, f: impl FnOnce(&mut sw_core::arbiter::SubmitReq)) -> String {
    h.submit_with(cmd, |req| {
        req.timeout_s = 2.0;
        f(req);
    })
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

fn rx_seq_after(h: &ActorRig, after_seq: i64, needle: &str) -> Option<i64> {
    h.wal_all_rows().into_iter().find_map(|row| {
        if row.get("dir").and_then(PyValue::as_str) != Some("RX") {
            return None;
        }
        let seq = row.get("seq").and_then(PyValue::as_i64)?;
        if seq <= after_seq {
            return None;
        }
        let b64 = row.get("payload_b64").and_then(PyValue::as_str).unwrap_or_default();
        let payload = sw_proto::pycompat::a2b_base64_lenient(b64.as_bytes()).unwrap_or_default();
        String::from_utf8_lossy(&payload).contains(needle).then_some(seq)
    })
}

fn last_seq(h: &ActorRig) -> i64 {
    h.wal_all_rows()
        .last()
        .and_then(|row| row.get("seq").and_then(PyValue::as_i64))
        .unwrap_or(0)
}

/// G04 的共同前段：human 送 `vi x\r`，th+1 ms 發布 `vi x\r\n`，agent 在 th+1 ms 提交（之後沒有 prompt）。
fn vi_waiting(g: &GateRig) -> (u64, String) {
    let th = g.human(b"vi x\r");
    advance_to(&g.h, th + MS);
    g.h.inject_rx_reader_processed(b"vi x\r\n");
    let id = submit(&g.h, "printf X");
    (th, id)
}

// ---------------------------------------------------------------------------
// 情況表
// ---------------------------------------------------------------------------

/// G01：human 行在途時 agent 等待，human prompt 到達後才送出，且不被 human prompt 誤判完成。
#[test]
fn i364_agent_waits_for_human_prompt() {
    let g = gate_rig();
    let h = &g.h;
    let tx0 = h.wal_tx_payloads().len();
    let th = g.human(b"sleep 1\r");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"sleep 1\r\n");
    advance_to(h, th + 2 * MS);
    let id = submit(h, "printf X");
    advance_to(h, th + SEC - 1);
    assert_waiting(h, &id, "th+1 s−1 ns");
    advance_to(h, th + SEC);
    let seq_before_prompt = last_seq(h);
    h.inject_rx_reader_processed(READY_PROMPT.as_bytes());
    advance_to(h, th + SEC + 900 * MS);
    let tx_seq = wait_agent_tx(h, &id);
    let prompt_seq = rx_seq_after(h, seq_before_prompt, READY_PROMPT).expect("human prompt 的 RX 列");
    assert!(tx_seq > prompt_seq, "agent TX 應晚於 human prompt 的發布：tx={tx_seq} prompt={prompt_seq}");
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_eq!(stdout_of(&record), "X", "{record:?}");
    assert_eq!(tx_since(h, tx0), vec![b"sleep 1\r".to_vec(), b"printf X\n".to_vec()]);
    wait_arbitration(h, &id, "opened");
}

/// G02：human 的 prompt 與 log 黏在同一批（中間候選）仍可開閘。
#[test]
fn i364_human_prompt_glued_with_log_opens_gate() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"echo H\r");
    advance_tick(h, Duration::from_micros(500));
    let id = submit(h, "printf X");
    advance_to(h, th + MS - 1);
    assert_waiting(h, &id, "th+1 ms−1 ns");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"echo H\r\nH\r\nroot@t:/# KDBG:tick:0\r\n");
    let mut noise = Noise::starting(th + MS + NOISE_PERIOD.as_nanos() as u64, 1);
    noise.advance_to(h, th + 900 * MS);
    wait_agent_tx(h, &id);
    let record = h.command_get(&id);
    assert_ne!(record.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{record:?}");
    advance_tick(h, Duration::from_millis(1));
    let t_r = h.clock.mono_ns();
    h.inject_rx_reader_processed(R);
    noise.advance_to(h, t_r + 900 * MS);
    let record = h.wait_done(&id);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_eq!(stdout_of(&record).split('\n').next(), Some("X"), "{record:?}");
    wait_arbitration(h, &id, "opened");
}

/// G03：human 的 prompt 單獨一批、log 之後才到。
#[test]
fn i364_human_prompt_alone_then_log() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"echo H\r");
    advance_tick(h, Duration::from_micros(500));
    let id = submit(h, "printf X");
    advance_to(h, th + MS - 1);
    assert_waiting(h, &id, "th+1 ms−1 ns");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"echo H\r\nH\r\nroot@t:/# ");
    let mut noise = Noise::starting(th + 46 * MS, 0);
    noise.advance_to(h, th + 900 * MS);
    wait_agent_tx(h, &id);
    let record = h.command_get(&id);
    assert_ne!(record.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{record:?}");
    advance_tick(h, Duration::from_millis(1));
    let t_r = h.clock.mono_ns();
    h.inject_rx_reader_processed(R);
    noise.advance_to(h, t_r + 900 * MS);
    let record = h.wait_done(&id);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_eq!(stdout_of(&record).split('\n').next(), Some("X"), "{record:?}");
    wait_arbitration(h, &id, "opened");
}

/// G04：human 行一直沒有 prompt：到 th+W 為 SESSION_BUSY。
#[test]
fn i364_gate_expiry_session_busy() {
    let g = gate_rig();
    let h = &g.h;
    let (th, id) = vi_waiting(&g);
    let w = W.as_nanos() as u64;
    advance_to(h, th + w - 1);
    assert_waiting(h, &id, "th+W−1 ns");
    advance_to(h, th + w);
    assert_busy(h, &id, "th+W", th + w);
    let meta = wait_arbitration(h, &id, "expired");
    assert_eq!(meta.get("human_client_id"), Some(&PyValue::from(HUMAN)), "{meta:?}");
}

/// G05：任何 human TX（含沒有終止符的單一按鍵）都會重設 W。
#[test]
fn i364_gate_timer_resets_on_human_tx() {
    let g = gate_rig();
    let h = &g.h;
    let (th, id) = vi_waiting(&g);
    let w = W.as_nanos() as u64;
    advance_to(h, th + w - 1);
    g.human(b"j");
    advance_to(h, th + 2 * w - 2);
    assert_waiting(h, &id, "th+2W−2 ns");
    advance_to(h, th + 2 * w - 1);
    assert_busy(h, &id, "th+2W−1 ns", th + 2 * w - 1);
    wait_arbitration(h, &id, "expired");
}

/// G05b：human 持續按鍵時，總上限 Cmax 仍會到期。
#[test]
fn i364_gate_total_cap_cmax() {
    let g = gate_rig();
    let h = &g.h;
    let (th, id) = vi_waiting(&g);
    let cap = th + MS + CMAX.as_nanos() as u64;
    let mut key_at = th + 9 * SEC;
    while key_at < cap {
        advance_to(h, key_at);
        g.human(b"j");
        key_at += 9 * SEC;
    }
    advance_to(h, cap - 1);
    assert_waiting(h, &id, "th+1 ms+Cmax−1 ns");
    advance_to(h, cap);
    assert_busy(h, &id, "th+1 ms+Cmax", cap);
    wait_arbitration(h, &id, "expired");
    while key_at <= th + 63 * SEC {
        advance_to(h, key_at);
        g.human(b"j");
        key_at += 9 * SEC;
    }
}

/// G06：RX（含持續 log）不重設 W。
#[test]
fn i364_gate_timer_ignores_rx_log() {
    let g = gate_rig();
    let h = &g.h;
    let (th, id) = vi_waiting(&g);
    let w = W.as_nanos() as u64;
    let mut noise = Noise::starting(th + MS + NOISE_PERIOD.as_nanos() as u64, 0);
    noise.advance_to(h, th + w - 1);
    assert_waiting(h, &id, "th+W−1 ns");
    noise.advance_to(h, th + w);
    assert_busy(h, &id, "th+W（持續 log）", th + w);
    wait_arbitration(h, &id, "expired");
}

/// G07：等待時間不計入執行期限（timeout_s=0.2，R 在 agent TX 後 100 ms 才發布）。
#[test]
fn i364_gate_wait_excluded_from_exec_timeout() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"sleep 1\r");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"sleep 1\r\n");
    advance_to(h, th + 2 * MS);
    let waits_before = h.rx.regex_wait_starts_for_test();
    let id = submit_with(h, "printf X", |req| req.timeout_s = 0.2);
    advance_to(h, th + SEC - 1);
    assert_waiting(h, &id, "th+1 s−1 ns");
    advance_to(h, th + SEC);
    h.inject_rx_reader_processed(READY_PROMPT.as_bytes());
    // 以 10 ms 小步推進直到命令開始（started_at 由 actor 同步設定，之後 TX 不需再推進時鐘）。
    let mut started = false;
    for _ in 0..=90 {
        let _ = h.get_state();
        if !is_null(h.command_get(&id).get("started_at")) {
            started = true;
            break;
        }
        advance_tick(h, Duration::from_millis(10));
    }
    assert!(started, "human prompt 後 900 ms 內命令應已開始");
    wait_agent_tx(h, &id);
    // 靜置觀察期自 op 讀到 TX 結算的時刻起算（issue 363）。TX 的 WAL 列比這次讀取早可見，要等完成等待開始才推進時鐘。
    h.wait_for("完成等待已開始", |h| h.rx.regex_wait_starts_for_test() > waits_before);
    // TX 在目前時刻寫出；執行期限從 TX 起算 timeout_s=0.2（OpRunner 於 TX 後取時鐘計算，只可能更晚）。
    let t_tx = h.clock.mono_ns();
    advance_tick(h, Duration::from_millis(100));
    let t_r = h.clock.mono_ns();
    // 時序（審查 F05）：
    // - 先掛判定器的 accepted 觀察點（snapshot 判定並通過採用前的期限與狀態重驗後通知，不論是否匹配；觀察點
    //   不改變判定），再發布 R；把時鐘推到執行期限前 1 ns（R 後 100 ms−1 ns），讓判定器在期限內的任何時刻處理
    //   R：產品 Q=0 時在 R 當下，issue 363 恢復靜置觀察期（公式 Q 小於 100 ms）時在 R+Q，兩者都不被本測試鎖死。
    // - 等的是判定器處理含 R 的 snapshot 這個事件，不是命令終態；命令終態只在推進到 R 後 900 ms 之後才斷言。
    //   若等待時間被計入執行期限，判定器在期限重驗就離開、到不了觀察點，recv 逾時失敗。
    // - 必須在越過執行期限前取得這個事件：FakeClock 一次跳過期限時，若判定器執行緒尚未讀到 R，採用前的期限
    //   重驗會改走逾時路徑，結果取決於測試台執行緒排程而非產品行為。
    let (accepted, resume) = pause_on_snapshot_accepted(&h.rx, |snapshot| {
        snapshot.text.contains("X\r\nroot@t:/# ")
    });
    h.inject_rx_reader_processed(R);
    advance_to(h, t_tx + 200 * MS - 1);
    accepted
        .recv_timeout(Duration::from_secs(5))
        .expect("完成判定器應在執行期限內處理含 R 的 snapshot");
    resume.send(()).expect("釋放已處理的 snapshot");
    advance_to(h, t_r + 900 * MS);
    let record = h.wait_done(&id);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_eq!(stdout_of(&record), "X", "{record:?}");
}

/// G08：等待中取消：canceled、零 TX、沒有完成 META，arbitration META outcome=canceled。
#[test]
fn i364_cancel_while_gated_zero_tx() {
    let g = gate_rig();
    let h = &g.h;
    let (th, id) = vi_waiting(&g);
    advance_to(h, th + SEC);
    // daemon 的 command.cancel：先改登錄表紀錄，再通知 actor 移出佇列（service.rs 的寫法）。
    let canceled = h.op_ctx_for_test().registry.cancel(&id, "wall-rig");
    assert_eq!(canceled.get("ok"), Some(&PyValue::Bool(true)), "{canceled:?}");
    let resp = h.request(SessionRequest::CancelQueued { cmd_id: id.clone() });
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    let record = h.command_get(&id);
    assert_eq!(record.get("status"), Some(&PyValue::from("canceled")), "{record:?}");
    assert!(is_null(record.get("started_at")), "{record:?}");
    wait_arbitration(h, &id, "canceled");
    advance_to(h, th + W.as_nanos() as u64 + SEC);
    assert!(cmd_tx_rows(h, &id).is_empty(), "取消的命令零 TX");
    let other: Vec<String> = meta_events_of(h, &id)
        .into_iter()
        .filter(|event| event != ARBITRATION)
        .collect();
    assert!(other.is_empty(), "取消的命令不寫完成 META：{other:?}");
    assert_eq!(h.command_get(&id).get("status"), Some(&PyValue::from("canceled")));
}

/// G09：等待中 detach：FLUSHED_BY_RECOVERY、零 TX、META epoch_changed；再 attach 回 READY 後新命令不等待。
#[test]
fn i364_detach_while_gated_closes_human_line() {
    let g = gate_rig();
    let h = &g.h;
    let (th, id) = vi_waiting(&g);
    advance_to(h, th + SEC);
    // clear 收尾會在裝置在線時自動重新 attach（`request_reattach`），其 login probe 可能在本測試取得控制權前
    // 就送出；`on_tx_reply` 是一次性且以累積 TX 比對，故在 clear 之前先清掉累積 TX 並安排 prompt。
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
    let at = h.clock.mono_ns();
    let next = submit(h, "printf X");
    wait_agent_tx(h, &next);
    assert_eq!(h.clock.mono_ns(), at, "新命令不需等待即送出");
    let record = reply_and_finish(h, &next, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_no_arbitration(h, &next, "重新 READY 後的新命令");
}

/// G10：agent 等待期間 human 的 raw 輸入即時送出、不進 DeferredBuffer；`:q\r` 不加計數（R1）。
#[test]
fn i364_human_input_not_deferred_while_agent_waits() {
    let g = gate_rig();
    let h = &g.h;
    let tx0 = h.wal_tx_payloads().len();
    let th = g.human(b"vi x\r");
    advance_to(h, th + MS);
    let id = submit(h, "printf X");
    advance_to(h, th + 5 * MS);
    let at = g.human(b":q\r");
    assert_eq!(at, th + 5 * MS, "`:q\\r` 不推進時鐘即送出");
    advance_to(h, th + 6 * MS - 1);
    assert_waiting(h, &id, "th+6 ms−1 ns");
    advance_to(h, th + 6 * MS);
    h.inject_rx_reader_processed(READY_PROMPT.as_bytes());
    advance_to(h, th + 900 * MS);
    wait_agent_tx(h, &id);
    assert_eq!(
        tx_since(h, tx0),
        vec![b"vi x\r".to_vec(), b":q\r".to_vec(), b"printf X\n".to_vec()]
    );
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
}

/// G11：開閘後依 arbiter 既有排序挑下一筆，等待不改變命令的相對順序。
///
/// 期望順序的依據：`sw_core::arbiter::SessionQueue`（「priority 小者優先、相同 priority 依 admission FIFO 出列」）
/// 與 `tests/arbiter.rs` 的出列測試：C（priority 1）先於 A、B（priority 5），A、B 依提交順序。
#[test]
fn i364_priority_reselect_after_gate_opens() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"sleep 1\r");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"sleep 1\r\n");
    advance_to(h, th + 2 * MS);
    let a = submit_with(h, "printf A", |req| req.priority = 5);
    let b = submit_with(h, "printf B", |req| req.priority = 5);
    let c = submit_with(h, "printf C", |req| req.priority = 1);
    advance_to(h, th + SEC - 1);
    for (id, what) in [(&a, "A"), (&b, "B"), (&c, "C")] {
        assert_waiting(h, id, &format!("{what}：th+1 s−1 ns"));
    }
    advance_to(h, th + SEC);
    h.inject_rx_reader_processed(READY_PROMPT.as_bytes());
    advance_to(h, th + SEC + 900 * MS);
    let mut order = Vec::new();
    for (id, name, reply) in [
        (&c, "C", b"printf C\r\nC\r\nroot@t:/# ".as_slice()),
        (&a, "A", b"printf A\r\nA\r\nroot@t:/# ".as_slice()),
        (&b, "B", b"printf B\r\nB\r\nroot@t:/# ".as_slice()),
    ] {
        wait_agent_tx(h, id);
        for (other, other_name) in [(&a, "A"), (&b, "B"), (&c, "C")] {
            if !order.contains(&other_name) && other_name != name {
                assert!(!agent_sent(h, other), "{other_name} 不得先於 {name} 送出");
            }
        }
        order.push(name);
        let record = reply_and_finish(h, id, reply);
        assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{name}：{record:?}");
    }
    assert_eq!(order, vec!["C", "A", "B"]);
}

/// G12：一次 TX 貼上兩行時開啟兩條 human 行，需兩個 prompt 才開閘。
#[test]
fn i364_multiline_paste_counts_lines() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"echo A\recho B\r");
    advance_tick(h, Duration::from_micros(500));
    let id = submit(h, "printf X");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"echo A\r\nA\r\nroot@t:/# ");
    advance_to(h, th + 2 * MS - 1);
    assert_waiting(h, &id, "th+2 ms−1 ns（第一個 prompt 只結掉一條）");
    advance_to(h, th + 2 * MS);
    h.inject_rx_reader_processed(b"echo B\r\nB\r\nroot@t:/# ");
    advance_to(h, th + 900 * MS);
    wait_agent_tx(h, &id);
}

/// G12b（已知限制）：已有 human 行在途時，另一次 TX 的終止符不加計數，閘門在第一個 prompt 候選就打開。
/// 分次 type-ahead 的第二行因此可能在 agent 命令之前或之後才回 prompt；這是 OD-122 第 4 點接受的已知限制。
#[test]
fn i364_followup_terminator_does_not_add_line() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"sleep 1\r");
    advance_tick(h, Duration::from_micros(500));
    let id = submit(h, "printf X");
    advance_to(h, th + 10 * MS);
    g.human(b"echo B\r");
    advance_to(h, th + SEC);
    h.inject_rx_reader_processed(READY_PROMPT.as_bytes());
    advance_to(h, th + SEC + 900 * MS);
    wait_agent_tx(h, &id);
}

/// G13：passthrough session 不設閘門。passthrough 不收 command.submit（SC-35）、file.push／file.pull 回
/// PROFILE_NOT_COMMAND_CAPABLE；現行接受且屬 R7 的入口為 `session.interactive_open`（READY 的 agent lease）。
/// 以同一入口比較「human 送 `ls\r` 後」與「沒有 human 行（只送不含終止符的 `ls`）」兩個測試台的結果。
#[test]
fn i364_passthrough_not_gated() {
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
    fn open(h: &ActorRig) -> PyDict {
        h.request(SessionRequest::InteractiveOpen {
            owner: "agent:a".into(),
            timeout_s: 3.0,
            command: String::new(),
            allow_attached: false,
        })
    }
    let baseline = passthrough_ready_rig();
    baseline.human(b"ls");
    let expected = open(&baseline.h);

    let g = passthrough_ready_rig();
    let tx0 = g.h.wal_tx_payloads().len();
    g.human(b"ls\r");
    let got = open(&g.h);
    let comparable = |d: &PyDict| -> Vec<(String, PyValue)> {
        d.0.iter()
            .filter(|(k, _)| !matches!(k.as_str(), "session" | "interactive_session_id"))
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    };
    assert_eq!(comparable(&got), comparable(&expected), "passthrough 不受閘門影響：{got:?} vs {expected:?}");
    assert_eq!(got.get("interactive_session_id").is_some(), expected.get("interactive_session_id").is_some());
    assert_eq!(tx_since(&g.h, tx0), vec![b"ls\r".to_vec()], "只有 human 的 TX");
    let arbitration: Vec<PyDict> = g
        .h
        .wal_meta_events()
        .into_iter()
        .filter(|m| m.get("event").and_then(PyValue::as_str) == Some(ARBITRATION))
        .collect();
    assert!(arbitration.is_empty(), "passthrough 不得有 arbitration META：{arbitration:?}");
}

/// G14：line-buffer console 的 HumanLine 不開啟 human 行；agent 只等前景槽（與現行相同），沒有 arbitration META。
#[test]
fn i364_line_console_line_not_double_gated() {
    let mut g = gate_rig();
    let (line_console, attach) = g.attach_console(HUMAN_LINE_CONSOLE);
    assert_ne!(
        attach.get("interactive_owner"),
        Some(&PyValue::Bool(true)),
        "第二個 console 應為 line-buffer：{attach:?}"
    );
    let h = &g.h;
    // human mirror lease 在時，另一個 human 的 HumanLine 依現行規則回 SESSION_INTERACTIVE_BUSY；比照
    // `session_core_console.rs` 的 `close_mirror_publicly`，以 interactive_close 關閉 lease（console 保留）。
    let closed = h.request(SessionRequest::InteractiveClose {
        interactive_id: g.human_lease.clone(),
    });
    assert_eq!(closed.get("ok"), Some(&PyValue::Bool(true)), "{closed:?}");
    let before = h.wal_tx_payloads().len();
    line_console.push_input(b"ls\n");
    h.wait_for("HumanLine 的 TX 寫出", |h| {
        tx_since(h, before).iter().any(|p| p.starts_with(b"ls"))
    });
    let id = submit(h, "printf X");
    advance_tick(h, Duration::from_millis(100));
    let record = h.command_get(&id);
    assert_eq!(record.get("status"), Some(&PyValue::from("accepted")), "HumanLine 執行中 agent 等前景槽：{record:?}");
    assert!(!agent_sent(h, &id));
    let t_p = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"ls\r\nf\r\nroot@t:/# ");
    advance_to(h, t_p + 900 * MS);
    wait_agent_tx(h, &id);
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_no_arbitration(h, &id, "只等前景槽的命令");
}

/// G15：等待中執行 session recover（救援鍵後回 prompt，Recovered）：FLUSHED_BY_RECOVERY、META recovered，
/// 之後的新命令不等待。
#[test]
fn i364_recover_closes_human_line() {
    let g = gate_rig();
    let h = &g.h;
    let (th, id) = vi_waiting(&g);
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
    assert_eq!(
        recovered.get("error_code"),
        Some(&PyValue::from("PROMPT_TIMEOUT_RECOVERED")),
        "{recovered:?}"
    );
    let record = h.wait_done(&id);
    assert_eq!(record.get("status"), Some(&PyValue::from("error")), "{record:?}");
    assert_eq!(record.get("error_code"), Some(&PyValue::from("FLUSHED_BY_RECOVERY")), "{record:?}");
    assert!(cmd_tx_rows(h, &id).is_empty(), "沖刷的命令零 agent TX");
    wait_arbitration(h, &id, "recovered");
    let at = h.clock.mono_ns();
    let next = submit(h, "printf X");
    wait_agent_tx(h, &next);
    assert_eq!(h.clock.mono_ns(), at, "recover 後新命令不等待");
    let record = reply_and_finish(h, &next, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_no_arbitration(h, &next, "recover 後的新命令");
}

fn assert_self_test_busy(h: &ActorRig, what: &str) {
    let tx0 = h.wal_tx_payloads().len();
    let result = h.request(SessionRequest::SelfTest {
        timeout_s: 2.0,
        strict_human_lock: false,
    });
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)), "{what}：{result:?}");
    assert_eq!(result.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{what}：{result:?}");
    assert_eq!(result.get("recommended_action"), Some(&PyValue::from("wait")), "{what}：{result:?}");
    let mut detail = PyDict::new();
    detail.insert("reason", PyValue::from("human_line_in_flight"));
    assert_eq!(result.get("detail"), Some(&PyValue::Dict(detail)), "{what}：{result:?}");
    let _ = h.get_state();
    assert_eq!(h.wal_tx_payloads().len(), tx0, "{what}：零 probe TX");
}

/// G16：human 行在途時 self-test 立即回 SESSION_BUSY（BC-13 被動忙碌形狀），零 probe TX、不 suspend human。
#[test]
fn i364_self_test_while_human_line() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"vi x\r");
    advance_to(h, th + MS);
    assert_self_test_busy(h, "th+1 ms");
    let at = g.human(b"j");
    assert_eq!(at, th + MS, "human 按鍵不推進時鐘即送出（未被 suspend）");
    advance_to(h, th + W.as_nanos() as u64 + SEC);
    assert_self_test_busy(h, "th+W+1 s");
}

/// G17：human TX 寫入結果不明（部分寫入後回錯誤）時視同已接受（fail closed）。
#[test]
fn i364_unknown_tx_outcome_fail_closed() {
    let g = gate_rig();
    let h = &g.h;
    h.dev.script_write(vec![FakeWriteStep::Unknown {
        confirmed: 1,
        error: io_error("i364 寫入結果不明"),
    }]);
    let before = tx_count(h, b"l");
    let th = h.clock.mono_ns();
    g.console.push_input(b"ls\r");
    h.wait_for("human TX（結果不明）寫出", |h| tx_count(h, b"l") > before);
    assert_eq!(h.clock.mono_ns(), th);
    advance_to(h, th + MS);
    let id = submit(h, "printf X");
    let w = W.as_nanos() as u64;
    advance_to(h, th + w - 1);
    assert_waiting(h, &id, "th+W−1 ns");
    advance_to(h, th + w);
    assert_busy(h, &id, "th+W", th + w);
    wait_arbitration(h, &id, "expired");
}

/// G19：帶 completion_regex 的命令同樣受閘門管理。
#[test]
fn i364_completion_regex_command_gated() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"sleep 1\r");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"sleep 1\r\n");
    advance_to(h, th + 2 * MS);
    let id = submit_with(h, "printf __M__", |req| req.completion_regex = Some("__M__".into()));
    advance_to(h, th + SEC - 1);
    assert_waiting(h, &id, "th+1 s−1 ns");
    advance_to(h, th + SEC);
    let seq_before_prompt = last_seq(h);
    h.inject_rx_reader_processed(READY_PROMPT.as_bytes());
    advance_to(h, th + SEC + 900 * MS);
    let tx_seq = wait_agent_tx(h, &id);
    let prompt_seq = rx_seq_after(h, seq_before_prompt, READY_PROMPT).expect("human prompt 的 RX 列");
    assert!(tx_seq > prompt_seq, "agent TX 應晚於 human prompt 的發布");
    let record = reply_and_finish(h, &id, b"printf __M__\r\n__M__\r\nroot@t:/# ");
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    wait_arbitration(h, &id, "opened");
}

/// G19b：mode=background 與 expect_reboot=true 的命令同樣等待，到 th+W 皆為 BUSY。
#[test]
fn i364_background_and_expect_reboot_gated() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"vi x\r");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"vi x\r\n");
    let bg = submit_with(h, "printf X", |req| req.mode = "background".into());
    let reboot = submit_with(h, "reboot", |req| req.expect_reboot = true);
    let w = W.as_nanos() as u64;
    advance_to(h, th + w - 1);
    assert_waiting(h, &bg, "background：th+W−1 ns");
    assert_waiting(h, &reboot, "expect_reboot：th+W−1 ns");
    advance_to(h, th + w);
    assert_busy(h, &bg, "background：th+W", th + w);
    assert_busy(h, &reboot, "expect_reboot：th+W", th + w);
    wait_arbitration(h, &bg, "expired");
    wait_arbitration(h, &reboot, "expired");
}

/// G20：human 的 prompt 不得完成 agent 命令。
#[test]
fn i364_human_prompt_cannot_complete_agent() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"echo H\r");
    advance_tick(h, Duration::from_micros(1));
    let id = submit(h, "printf X");
    advance_to(h, th + MS - 1);
    assert_waiting(h, &id, "th+1 ms−1 ns");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"echo H\r\nH\r\nroot@t:/# ");
    advance_to(h, th + 900 * MS);
    wait_agent_tx(h, &id);
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_eq!(stdout_of(&record), "X", "{record:?}");
}

/// G21：DeferredBuffer 的 replay TX 同樣開啟 human 行。
#[test]
fn i364_replay_line_opens_gate() {
    let g = gate_rig();
    let h = &g.h;
    let a = submit(h, "sleep 1");
    wait_tx(h, b"sleep 1\n");
    h.wait_running(&a);
    // A 執行中（已 fg_begin），human 的 raw 輸入依現行規則進 DeferredBuffer。
    g.console.push_input(b"sleep 2\r");
    h.wait_for("hub 已取走 human 輸入且 actor 已處理", |h| {
        g.console.input_pending() == 0 && h.data_backlog() == 0
    });
    let _ = h.get_state();
    assert_eq!(tx_count(h, b"sleep 2\r"), 0, "A 執行中 human 輸入不得直接送出");
    advance_tick(h, Duration::from_millis(1));
    let t_a = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"sleep 1\r\nroot@t:/# ");
    advance_to(h, t_a + 900 * MS);
    let record = h.wait_done(&a);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    wait_tx(h, b"sleep 2\r");
    let t_replay = h.clock.mono_ns();
    let b = submit(h, "printf X");
    h.inject_rx_reader_processed(b"sleep 2\r\n");
    advance_to(h, t_replay + 2 * SEC - 1);
    assert_waiting(h, &b, "replay 行的 prompt 發布前 1 ns");
    advance_to(h, t_replay + 2 * SEC);
    h.inject_rx_reader_processed(READY_PROMPT.as_bytes());
    advance_to(h, t_replay + 2 * SEC + 900 * MS);
    wait_agent_tx(h, &b);
}

/// G22（issue 415 驗收一，BC-27 擴充）：human `cat` 的輸出中途出現 prompt 樣式行（`root@t:/# ls` 後面還有完整行），
/// 分類器把它判為中間候選；但輸出持續、間隔短於靜置 Q，且連續輸出短於飢餓上限 C，閘門維持關閉，agent 命令等到
/// 真正的 prompt 之後靜置滿 Q 才送出（0.5.2 在樣式行當下就開閘，是已知限制）。
///
/// 測試名稱沿用 L1 鎖與 coverage_map 的登記名（改名須擁有者裁決移除舊名，見 issue 415 回報的 SPEC-GAPS）。
#[test]
fn i364_human_cat_prompt_like_line_opens_gate_early() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"cat log.txt\r");
    advance_tick(h, Duration::from_micros(500));
    let id = submit(h, "printf X");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"cat log.txt\r\nline1\r\nroot@t:/# ls\r\nline2\r\n");
    // 45 ms 一批的 log（短於 Q），直到 th+300 ms（短於 C）。
    let mut noise = Noise::starting(th + 46 * MS, 0);
    noise.advance_to(h, th + 300 * MS);
    assert_waiting(h, &id, "th+300 ms（樣式行之後輸出持續）");
    let tp = th + 300 * MS;
    let seq_before_prompt = last_seq(h);
    h.inject_rx_reader_processed(b"line3\r\nroot@t:/# ");
    advance_to(h, tp + q_ns() - 1);
    assert_waiting(h, &id, "真正的 prompt＋Q−1 ns");
    advance_to(h, tp + q_ns());
    let tx_seq = wait_agent_tx(h, &id);
    assert_eq!(h.clock.mono_ns(), tp + q_ns(), "真正的 prompt 之後靜置滿 Q 即送出");
    let prompt_seq = rx_seq_after(h, seq_before_prompt, READY_PROMPT).expect("真正 prompt 的 RX 列");
    assert!(tx_seq > prompt_seq, "agent TX 應晚於真正的 prompt：tx={tx_seq} prompt={prompt_seq}");
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_eq!(stdout_of(&record), "X", "{record:?}");
    wait_arbitration(h, &id, "opened");
}

fn interactive_open_agent(h: &ActorRig) -> PyDict {
    h.request(SessionRequest::InteractiveOpen {
        owner: "agent:a".into(),
        timeout_s: 3.0,
        command: String::new(),
        allow_attached: false,
    })
}

fn assert_interactive_open_busy(g: &GateRig, what: &str) {
    let h = &g.h;
    let tx0 = h.wal_tx_payloads().len();
    let result = interactive_open_agent(h);
    assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)), "{what}：{result:?}");
    assert_eq!(result.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{what}：{result:?}");
    let reason = result
        .get("detail")
        .and_then(|d| d.get("reason"))
        .and_then(PyValue::as_str);
    assert_eq!(reason, Some("human_line_in_flight"), "{what}：{result:?}");
    assert!(result.get("interactive_session_id").is_none(), "{what}：不得開 lease：{result:?}");
    let _ = h.get_state();
    assert_eq!(h.wal_tx_payloads().len(), tx0, "{what}：零 TX");
    // 沒有 agent lease：human 仍是 raw owner，按鍵不推進時鐘即送出。
    let at = h.clock.mono_ns();
    assert_eq!(g.human(b"j"), at, "{what}：human 仍為 raw owner");
}

/// G24：human 行在途但未卡住時 interactive_open 立即回 SESSION_BUSY。卡住（issue 364 第二張 S5，編排者更正
/// 第 7 點）後閘門放行，#53 soft preempt 不受 human 活躍視窗（`HUMAN_ACTIVE_WINDOW_S`）阻擋，th+W+1 s 以 soft
/// preempt 取得 agent lease。
#[test]
fn i364_interactive_open_busy_while_human_line() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"vi x\r");
    advance_to(h, th + MS);
    // helper 結尾 human 於 th+1 ms 送出 `j`（最後一次 human 鍵入）。
    assert_interactive_open_busy(&g, "th+1 ms");
    advance_to(h, th + W.as_nanos() as u64 + SEC);
    assert!(
        h.rx.human_lines_open_for_test() > 0,
        "human 行仍在途（卡住），不是因結案而放行"
    );
    let tx0 = h.wal_tx_payloads().len();
    let opened = interactive_open_agent(h);
    assert_eq!(
        opened.get("ok"),
        Some(&PyValue::Bool(true)),
        "卡住後應取得 lease：{opened:?}"
    );
    assert_eq!(
        opened.get("soft_preempted"),
        Some(&PyValue::Bool(true)),
        "{opened:?}"
    );
    assert!(
        opened
            .get("interactive_id")
            .and_then(PyValue::as_str)
            .is_some(),
        "{opened:?}"
    );
    let _ = h.get_state();
    assert_eq!(h.wal_tx_payloads().len(), tx0, "開 lease 零 TX");
}

/// G26：human 行在途時 file.push 與 file.pull 立即回 SESSION_BUSY、零 TX。
#[test]
fn i364_file_transfer_busy_while_human_line() {
    use support::file_transfer_session::{pull_req, push_req};
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"sleep 1\r");
    advance_to(h, th + MS);
    for (what, req) in [
        ("file.push", push_req("/tmp/i364-local", "/tmp/i364-remote")),
        ("file.pull", pull_req("/tmp/i364-remote", Some("/tmp/i364-local"))),
    ] {
        let tx0 = h.wal_tx_payloads().len();
        let result = h.request(SessionRequest::FileTransfer(req));
        assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)), "{what}：{result:?}");
        assert_eq!(result.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{what}：{result:?}");
        let reason = result
            .get("detail")
            .and_then(|d| d.get("reason"))
            .and_then(PyValue::as_str);
        assert_eq!(reason, Some("human_line_in_flight"), "{what}：{result:?}");
        let _ = h.get_state();
        assert_eq!(h.wal_tx_payloads().len(), tx0, "{what}：零 TX");
    }
}

/// G28（G-11）：BC-22 pending_human 以與閘門相同的 prompt 候選分類器結案；prompt 後黏 log 的中間候選也算。
#[test]
fn i364_pending_human_settles_on_glued_prompt() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"echo H\r");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"echo H\r\nH\r\nroot@t:/# KDBG:tick:1\r\n");
    advance_to(h, th + MS + SEC);
    let at = h.clock.mono_ns();
    let id = submit(h, "printf X");
    wait_agent_tx(h, &id);
    assert_eq!(h.clock.mono_ns(), at, "agent 不等待即送出");
    let t_tx = h.clock.mono_ns();
    advance_tick(h, Duration::from_millis(1));
    h.inject_rx_reader_processed(R);
    advance_to(h, t_tx + 900 * MS);
    let record = h.wait_done(&id);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_eq!(stdout_of(&record).split('\n').next(), Some("X"), "{record:?}");
    assert_no_arbitration(h, &id, "human 行已結案後提交的命令");
}


// ---------------------------------------------------------------------------
// 審查修正輪（F01～F05）新增列
// ---------------------------------------------------------------------------

/// G30（F01）：prompt 樣式行之後同批還有未完成的尾行時，它不是「後面只有完整行」的中間候選（R2），閘門不得打開。
///
/// 後半段成立的原因：th+300 ms 的 `\r\n` 把尾行補完後，`root@t:/# log` 成了後面只有完整行的中間候選，閘門因此打開；
/// 這與 G22 同屬已知限制（human 輸出中途的 prompt 樣式行會讓閘門提早打開）。
#[test]
fn i364_gate_ignores_prompt_before_incomplete_tail() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"cat log.txt\r");
    advance_tick(h, Duration::from_micros(500));
    let id = submit(h, "printf X");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"cat log.txt\r\nroot@t:/# log\r\nincomplete");
    advance_to(h, th + 299 * MS);
    assert_waiting(h, &id, "th+299 ms（prompt 樣式行之後仍有未完成的尾行）");
    advance_to(h, th + 300 * MS);
    h.inject_rx_reader_processed(b"\r\n");
    advance_to(h, th + 300 * MS + 900 * MS);
    wait_agent_tx(h, &id);
}

/// G31（F01 的 R8 路徑）：BC-22 pending_human 與 human 行結案用同一個候選判定；prompt 樣式行之後同批還有未完成的
/// 尾行時不得結清 pending_human，尾行補完後才結清。
#[test]
fn i364_pending_human_not_settled_by_prompt_before_incomplete_tail() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"echo H\r");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"root@t:/# log\r\nincomplete");
    advance_to(h, th + 299 * MS);
    let _ = h.get_state();
    assert!(
        h.rx.human_tx_state().pending_human,
        "prompt 樣式行之後仍有未完成的尾行時 pending_human 不得結清：{:?}",
        h.rx.human_tx_state()
    );
    advance_to(h, th + 300 * MS);
    h.inject_rx_reader_processed(b"\r\n");
    advance_to(h, th + 300 * MS + 900 * MS);
    let _ = h.get_state();
    assert!(
        !h.rx.human_tx_state().pending_human,
        "尾行補完後 pending_human 應已結清：{:?}",
        h.rx.human_tx_state()
    );
}

/// G32 共同前段：agent 開 1 s interactive lease（soft preempt human），human 的 `sleep 2\r` 依現行規則進
/// DeferredBuffer；在 lease 期限前把 `cmds` 依序送進 mailbox，第一筆的 dispatch 先暫停，等時鐘越過 lease 期限才放行。
/// 第一筆出列時的 execute-time refresh 惰性結束過期 lease、建立回放 hold，命令停放（`replay_parked`，審查 F02 的路徑）；
/// 之後的命令因回放 hold 占用前景槽而留在佇列。回放 `sleep 2\r` 開啟 human 行（R1）。
///
/// 回傳（回放 TX 完成的時刻，各命令的 cmd_id）；回傳前已確認 actor 處理完回放的 `HumanTxCompleted`。
fn parked_behind_replay(g: &GateRig, cmds: &[&str]) -> (u64, Vec<String>) {
    let h = &g.h;
    let opened = h.request(SessionRequest::InteractiveOpen {
        owner: "agent:a".into(),
        timeout_s: 1.0,
        command: String::new(),
        allow_attached: false,
    });
    assert_eq!(opened.get("ok"), Some(&PyValue::Bool(true)), "agent lease：{opened:?}");
    assert_eq!(opened.get("soft_preempted"), Some(&PyValue::Bool(true)), "agent lease：{opened:?}");
    g.console.push_input(b"sleep 2\r");
    h.wait_for("hub 已取走 human 輸入且 actor 已處理", |h| {
        g.console.input_pending() == 0 && h.data_backlog() == 0
    });
    let _ = h.get_state();
    assert_eq!(tx_count(h, b"sleep 2\r"), 0, "agent lease 期間 human 輸入進 DeferredBuffer，不得直接送出");
    let replays_before = h.actor_probe().human_tx_completed_handled();

    let pause = h.pause_before_event("Request");
    let mut replies = Vec::new();
    for (index, cmd) in cmds.iter().enumerate() {
        let mut req = agent_submit(cmd);
        req.timeout_s = 2.0;
        replies.push(h.request_async(SessionRequest::Submit(req)));
        if index == 0 {
            pause
                .entered
                .recv_timeout(Duration::from_secs(5))
                .expect("第一筆提交的 dispatch 應已暫停");
        }
    }
    // lease 期限（open 後 1 s）已過，但 actor 尚未處理 LeaseExpiry／Tick：第一筆出列時才惰性結束 lease。
    h.clock.advance(Duration::from_millis(1500));
    pause.resume.send(()).expect("放行第一筆提交");
    let ids: Vec<String> = replies
        .into_iter()
        .map(|reply| {
            let resp = reply
                .recv_timeout(Duration::from_secs(5))
                .expect("submit 應回覆")
                .expect("submit 不應穿越例外");
            assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
            resp.get("cmd_id")
                .and_then(PyValue::as_str)
                .expect("cmd_id")
                .to_string()
        })
        .collect();
    wait_tx(h, b"sleep 2\r");
    let t_replay = h.clock.mono_ns();
    h.wait_for("actor 已處理回放的 HumanTxCompleted", |h| {
        h.actor_probe().human_tx_completed_handled() > replays_before
    });
    (t_replay, ids)
}

/// G32（F02）：停放在回放 hold 後的命令，回放結束時若 replay 已開啟 human 行，必須重新受閘門管理：等待中
/// （accepted、started_at=null、零 TX），開閘後依既有佇列排序送出；human 行一直沒有 prompt 時依 R6 到期為 BUSY。
#[test]
fn i364_replay_parked_commands_stay_gated_in_order() {
    // 開閘：A、B 都等到 prompt 之後才送出，A 的 TX 早於 B 的 TX。
    {
        let g = gate_rig();
        let h = &g.h;
        let (t_replay, ids) = parked_behind_replay(&g, &["printf A", "printf B"]);
        let (a, b) = (ids[0].clone(), ids[1].clone());
        h.inject_rx_reader_processed(b"sleep 2\r\n");
        advance_tick(h, Duration::from_millis(1));
        assert_waiting(h, &a, "A：回放送出後、prompt 發布前");
        assert_waiting(h, &b, "B：回放送出後、prompt 發布前");
        advance_to(h, t_replay + 2 * SEC - 1);
        assert_waiting(h, &a, "A：prompt 發布前 1 ns");
        assert_waiting(h, &b, "B：prompt 發布前 1 ns");
        advance_to(h, t_replay + 2 * SEC);
        h.inject_rx_reader_processed(READY_PROMPT.as_bytes());
        advance_to(h, t_replay + 2 * SEC + 900 * MS);
        let a_seq = wait_agent_tx(h, &a);
        assert!(!agent_sent(h, &b), "B 不得先於 A 送出");
        let record = reply_and_finish(h, &a, b"printf A\r\nA\r\nroot@t:/# ");
        assert_eq!(record.get("status"), Some(&PyValue::from("done")), "A：{record:?}");
        let b_seq = wait_agent_tx(h, &b);
        assert!(a_seq < b_seq, "A 的 TX 應早於 B：A={a_seq} B={b_seq}");
        let record = reply_and_finish(h, &b, b"printf B\r\nB\r\nroot@t:/# ");
        assert_eq!(record.get("status"), Some(&PyValue::from("done")), "B：{record:?}");
        wait_arbitration(h, &a, "opened");
        wait_arbitration(h, &b, "opened");
    }
    // 到期：human 行一直沒有 prompt，停放過的命令依 R6 在到期時刻（最後一次 human TX＝回放 TX ＋W）成為 BUSY。
    {
        let g = gate_rig();
        let h = &g.h;
        let (t_replay, ids) = parked_behind_replay(&g, &["printf A"]);
        let a = ids[0].clone();
        h.inject_rx_reader_processed(b"sleep 2\r\n");
        let w = W.as_nanos() as u64;
        advance_to(h, t_replay + w - 1);
        assert_waiting(h, &a, "A：到期前 1 ns");
        advance_to(h, t_replay + w);
        assert_busy(h, &a, "A：到期當下", t_replay + w);
        wait_arbitration(h, &a, "expired");
    }
}

/// 同步兩次（第二次請求被取出前，actor 已在迴圈開頭記下第一次請求處理後的計時器清單），回傳
/// （目前排定的 `HumanGateExpiry` 筆數，累計已分派的 `HumanGateExpiry` 次數）。觀察點只在 test-fakes 下存在。
fn human_gate_timers(h: &ActorRig) -> (usize, usize) {
    let _ = h.get_state();
    let _ = h.get_state();
    let probe = h.actor_probe();
    (
        probe.human_gate_timers_scheduled(),
        probe.entries("HumanGateExpiry").len(),
    )
}

/// G33（F03）：到期計時器只在有命令等待時存在，且同時只有一個（R9 零成本路徑）。human TX 延後期限時取代舊的
/// 計時器；最後一筆等待結束後撤銷實際的計時事件，越過原本的 W 與 Cmax 邊界都不得再分派。
#[test]
fn i364_gate_timer_lifecycle() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"sleep 1\r");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"sleep 1\r\n");
    let id = submit(h, "printf X");
    let first_blocked = th + MS;
    // (a) human 再送三次單鍵，每次都把期限延後到該次 TX＋W。
    for k in 1..=3u64 {
        advance_to(h, th + k * SEC);
        g.human(b"j");
    }
    assert_waiting(h, &id, "三次單鍵之後");
    let (scheduled, fired) = human_gate_timers(h);
    assert_eq!(scheduled, 1, "延後期限時應取代舊的計時器，排定的 HumanGateExpiry 恰為 1 個");
    assert_eq!(fired, 0, "期限未到不得分派 HumanGateExpiry");

    // (b) 取消唯一的等待命令，再以 prompt 結清 human 行。
    let canceled = h.op_ctx_for_test().registry.cancel(&id, "wall-rig");
    assert_eq!(canceled.get("ok"), Some(&PyValue::Bool(true)), "{canceled:?}");
    let resp = h.request(SessionRequest::CancelQueued { cmd_id: id.clone() });
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    wait_arbitration(h, &id, "canceled");
    h.inject_rx_reader_processed(READY_PROMPT.as_bytes());
    advance_to(h, th + W.as_nanos() as u64 + MS);
    assert_eq!(
        human_gate_timers(h),
        (0, 0),
        "越過原本的 W 邊界 1 ms：不得分派 HumanGateExpiry，排定數為 0"
    );
    advance_to(h, first_blocked + CMAX.as_nanos() as u64 + MS);
    assert_eq!(
        human_gate_timers(h),
        (0, 0),
        "越過 Cmax 邊界 1 ms：不得分派 HumanGateExpiry，排定數為 0"
    );
}

/// G35（F01 修法的守門列，R2「同一個候選不得結掉兩條」）：一次 TX 開啟 2 條 human 行；跨批補完的 prompt 候選
/// （`root@t:/` ＋ `# echo 2\r\n`）只結掉 1 條，第 2 條要等尾端候選。G01～G29 沒有等價的列（G12 的兩個 prompt
/// 各在一批內完整出現，沒有跨批補完的候選）。
#[test]
fn i364_split_candidate_closes_single_line() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"echo 1\recho 2\r");
    advance_tick(h, Duration::from_micros(500));
    let id = submit(h, "printf X");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"echo 1\r\n1\r\nroot@t:/");
    advance_to(h, th + 100 * MS);
    h.inject_rx_reader_processed(b"# echo 2\r\n2\r\n");
    advance_to(h, th + 599 * MS);
    assert_waiting(h, &id, "th+599 ms（跨批補完的候選只結掉一條）");
    advance_to(h, th + 600 * MS);
    h.inject_rx_reader_processed(READY_PROMPT.as_bytes());
    advance_to(h, th + 600 * MS + 900 * MS);
    wait_agent_tx(h, &id);
}

// ---------------------------------------------------------------------------
// 第 2 輪審查修正（V052-28f1dfb-1）新增列
// ---------------------------------------------------------------------------

/// G36（E3／D1）：一次貼上兩行，板端已出現兩個 prompt 且停在 prompt，最後一個靜置滿 Q 即放行，
/// 不必再補換行；整批與換行零間隔切開各驗一次。
#[test]
fn i364_held_middle_candidate_survives_tail_adoption() {
    for split in [false, true] {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"echo A\recho B\r");
        advance_tick(h, Duration::from_micros(500));
        let id = submit(h, "printf X");
        let published = th + MS;
        advance_to(h, published);
        let text = "echo A\r\nA\r\nroot@t:/# echo B\r\nB\r\nroot@t:/# ";
        if split {
            for part in text.split_inclusive('\n') { h.inject_rx_reader_processed(part.as_bytes()); }
        } else {
            h.inject_rx_reader_processed(text.as_bytes());
        }
        let q = sw_core::line_quiet::quiet_ns(115_200, 8, false, 1);
        advance_to(h, published + q - 1);
        assert_waiting(h, &id, "最後一個 prompt 靜置 Q−1 ns");
        advance_to(h, published + q);
        wait_agent_tx(h, &id);
        let count = h.wal_all_rows().into_iter().filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("TX")
                && row.get("cmd_id").and_then(PyValue::as_str) == Some(id.as_str())
        }).count();
        assert_eq!(count, 1, "split={split}：Q 恰送一筆");
    }
}

/// G37（審查 V052-28f1dfb-1，R2「同一個候選不得結掉兩條」）：G36 的三行版。合批時尾端候選 `root@t:/# ` 已結掉一條；
/// 換行補到後，被暫緩的 `root@t:/# echo B` 結掉第二條，而已採用過的尾端候選補成完整行 `root@t:/# \r\n` 後不得再算一次，
/// 第三條要等下一個 prompt。第三個 prompt 在補換行後 1 s 才發布，其前 1 ns 仍在等待；之後推進 900 ms，agent TX 已送出。
#[test]
fn i364_adopted_tail_not_recounted_after_held_candidate_settles() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"echo A\recho B\recho C\r");
    advance_tick(h, Duration::from_micros(500));
    let id = submit(h, "printf X");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"echo A\r\nA\r\nroot@t:/# echo B\r\nB\r\nroot@t:/# ");
    advance_to(h, th + 300 * MS);
    h.inject_rx_reader_processed(b"\r\n");
    let third = th + 300 * MS + SEC;
    advance_to(h, third - 1);
    assert_waiting(
        h,
        &id,
        "第三個 prompt 前 1 ns（已採用的尾端候選不得再結掉一條）",
    );
    advance_to(h, third);
    h.inject_rx_reader_processed(b"echo C\r\nC\r\nroot@t:/# ");
    advance_to(h, third + 900 * MS);
    wait_agent_tx(h, &id);
}

// ---------------------------------------------------------------------------
// issue 415（BC-27 擴充）：human 行的結案觀察（靜置 Q、飢餓上限 C，與 BC-30 同一套時機）
// ---------------------------------------------------------------------------

/// SHELL_PROFILE（115200 8N1）的產品 Q。
fn q_ns() -> u64 {
    sw_core::line_quiet::quiet_ns(115_200, 8, false, 1)
}

/// 飢餓上限 C（不小於 2Q）。
fn c_ns() -> u64 {
    sw_core::line_quiet::starvation_cap_ns(q_ns())
}

/// 同步兩次後回傳 actor 排定中最早的 `HumanGateExpiry` 時刻（見 [`human_gate_timers`]）。
fn human_gate_timer_at(h: &ActorRig) -> Option<u64> {
    let _ = h.get_state();
    let _ = h.get_state();
    h.actor_probe().human_gate_timer_at()
}

/// 只推進受控時鐘、不送 Tick：之後的開閘只能來自 actor 計時器（`HumanGateExpiry`）。
fn advance_without_tick(h: &ActorRig, d: Duration) {
    h.clock.advance(d);
}

/// 共同前段：human 送 `echo H\r`、agent 在 th+0.5 ms 提交，時鐘停在 th+1 ms。回傳（th，cmd_id）。
fn echo_waiting(g: &GateRig) -> (u64, String) {
    let h = &g.h;
    let th = g.human(b"echo H\r");
    advance_tick(h, Duration::from_micros(500));
    let id = submit(h, "printf X");
    advance_to(h, th + MS);
    (th, id)
}

/// Q1（G1：靜置剛好 Q）：最後一條 human 行的 prompt 之後靜置滿 Q 才開閘；到期前 1 ns 仍在等待。開閘由排在到期
/// 時刻的 `HumanGateExpiry` 觸發（只推時鐘、不送 Tick），計時器清單恰一筆。
#[test]
fn i415_gate_opens_after_quiet_q() {
    let g = gate_rig();
    let h = &g.h;
    let (_, id) = echo_waiting(&g);
    let tp = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"echo H\r\nH\r\nroot@t:/# ");
    advance_to(h, tp + q_ns() - 1);
    assert_waiting(h, &id, "prompt＋Q−1 ns");
    assert_eq!(human_gate_timer_at(h), Some(tp + q_ns()), "計時器排在 prompt＋Q");
    assert_eq!(human_gate_timers(h).0, 1, "計時器清單恰一筆");
    advance_without_tick(h, Duration::from_nanos(1));
    wait_agent_tx(h, &id);
    assert_eq!(h.clock.mono_ns(), tp + q_ns(), "靜置剛好 Q 時送出");
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_eq!(stdout_of(&record), "X", "{record:?}");
    wait_arbitration(h, &id, "opened");
}

/// Q2（G1：差 1 ns；G2：新 RX 重算靜置起點）：prompt 與 log 黏在同一批（中間候選），Q−1 ns 後又來一行 log：
/// 靜置自該批重新起算，原本的 prompt＋Q 仍在等待，新的到期前 1 ns 也還在等，到期當下送出。
#[test]
fn i415_gate_quiet_restarts_on_rx() {
    let g = gate_rig();
    let h = &g.h;
    let (_, id) = echo_waiting(&g);
    let tp = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"echo H\r\nH\r\nroot@t:/# KDBG:tick:0\r\n");
    advance_to(h, tp + q_ns() - 1);
    let t2 = h.clock.mono_ns();
    h.inject_rx_reader_processed(noise(1).as_bytes());
    advance_to(h, tp + q_ns());
    assert_waiting(h, &id, "prompt＋Q（靜置已被 Q−1 ns 的 RX 重設）");
    advance_to(h, t2 + q_ns() - 1);
    assert_waiting(h, &id, "最後一批 RX＋Q−1 ns");
    advance_to(h, t2 + q_ns());
    wait_agent_tx(h, &id);
    assert_eq!(h.clock.mono_ns(), t2 + q_ns(), "最後一批 RX 之後靜置滿 Q 送出");
    wait_arbitration(h, &id, "opened");
}

/// Q3（G1：持續 log 時在 C 結案；差 1 ns）：prompt 之後 log 持續、間隔短於 Q，靜置永遠不滿；自首個足夠的候選起滿
/// C 結案，C−1 ns 仍在等待。開閘由排在 prompt＋C 的計時器觸發。
#[test]
fn i415_gate_starvation_cap_c() {
    let g = gate_rig();
    let h = &g.h;
    let (_, id) = echo_waiting(&g);
    let tp = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"echo H\r\nH\r\nroot@t:/# KDBG:tick:0\r\n");
    let mut noise = Noise::starting(tp + NOISE_PERIOD.as_nanos() as u64, 1);
    noise.advance_to(h, tp + c_ns() - 1);
    assert_waiting(h, &id, "prompt＋C−1 ns（log 持續）");
    assert_eq!(human_gate_timer_at(h), Some(tp + c_ns()), "計時器排在 prompt＋C");
    advance_without_tick(h, Duration::from_nanos(1));
    wait_agent_tx(h, &id);
    assert_eq!(h.clock.mono_ns(), tp + c_ns(), "持續 log 時在 C 結案");
    let record = h.command_get(&id);
    assert_ne!(record.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{record:?}");
}

/// Q4（G3：貼上兩行）：human 一次送 `echo A\recho B\r`。第一個 prompt 當下關閉第一條（不等 Q），第二個 prompt 在
/// 10 ms 後（短於 Q）發布，只有最後一條要觀察：開閘恰在第二個 prompt＋Q，不是各等一次。
#[test]
fn i415_pasted_two_lines_observe_only_last() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"echo A\recho B\r");
    advance_tick(h, Duration::from_micros(500));
    let id = submit(h, "printf X");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"echo A\r\nA\r\nroot@t:/# ");
    assert_eq!(h.rx.human_lines_open_for_test(), 1, "第一個 prompt 當下關閉第一條");
    let t2 = th + 11 * MS;
    advance_to(h, t2);
    h.inject_rx_reader_processed(b"echo B\r\nB\r\nroot@t:/# ");
    advance_to(h, t2 + q_ns() - 1);
    assert_waiting(h, &id, "第二個 prompt＋Q−1 ns");
    assert_eq!(human_gate_timer_at(h), Some(t2 + q_ns()), "計時器排在第二個 prompt＋Q");
    advance_without_tick(h, Duration::from_nanos(1));
    wait_agent_tx(h, &id);
    assert_eq!(h.clock.mono_ns(), t2 + q_ns(), "只有最後一條等 Q");
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    wait_arbitration(h, &id, "opened");
}

/// Q5（G3：三行中第二行輸出含樣式行）：human 一次送 `echo 1\rcat log\recho 3\r`。第一個 prompt 關閉第一條；`cat`
/// 輸出中的 `root@t:/# ls` 照現行分類器關閉第二條（不是最後一條，不觀察）；第三條仍在途，`cat` 持續輸出期間閘門
/// 關閉。最後的 prompt 發布後靜置滿 Q 才開閘。
#[test]
fn i415_three_lines_style_line_in_second_output() {
    let g = gate_rig();
    let h = &g.h;
    let th = g.human(b"echo 1\rcat log\recho 3\r");
    advance_tick(h, Duration::from_micros(500));
    let id = submit(h, "printf X");
    advance_to(h, th + MS);
    h.inject_rx_reader_processed(b"echo 1\r\n1\r\nroot@t:/# ");
    assert_eq!(h.rx.human_lines_open_for_test(), 2, "第一個 prompt 當下關閉第一條");
    advance_to(h, th + 11 * MS);
    h.inject_rx_reader_processed(b"cat log\r\nline1\r\nroot@t:/# ls\r\nline2\r\n");
    assert_eq!(h.rx.human_lines_open_for_test(), 1, "樣式行關閉第二條");
    let mut at = th + 11 * MS;
    for index in 0..6 {
        at += 45 * MS;
        advance_to(h, at);
        h.inject_rx_reader_processed(format!("line{}\r\n", index + 3).as_bytes());
        assert_waiting(h, &id, &format!("cat 輸出第 {index} 批"));
    }
    let tp = at + 45 * MS;
    advance_to(h, tp);
    h.inject_rx_reader_processed(b"root@t:/# echo 3\r\n3\r\nroot@t:/# ");
    advance_to(h, tp + q_ns() - 1);
    assert_waiting(h, &id, "最後的 prompt＋Q−1 ns");
    advance_to(h, tp + q_ns());
    wait_agent_tx(h, &id);
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_eq!(stdout_of(&record), "X", "{record:?}");
    wait_arbitration(h, &id, "opened");
}

/// agent 命令在沒有 human 行時立即送出；其 TX 寫出後 1 ms 以 `record_human_tx_for_test` 登記一筆以換行結尾的 human TX
/// （BC-22 pending_human，不開 human 行、不留半行）。回傳（cmd_id，human TX 時刻）。
fn agent_running_with_pending_human(h: &ActorRig, cmd: &str) -> (String, u64) {
    let id = submit(h, cmd);
    wait_agent_tx(h, &id);
    advance_tick(h, Duration::from_millis(1));
    let th = h.clock.mono_ns();
    h.rx.record_human_tx_for_test(b"echo H\n", &*h.clock);
    assert!(h.rx.human_tx_state().pending_human, "登記後 pending_human");
    (id, th)
}

/// human 狀態事件中的 `PromptSettled` 時刻。
fn prompt_settled_at(h: &ActorRig) -> Vec<u64> {
    h.rx.human_state_events_for_test()
        .into_iter()
        .filter(|(_, kind)| *kind == sw_core::uart_bridge::HumanStateEventKind::PromptSettled)
        .map(|(at, _)| at)
        .collect()
}

/// Q6（G4：與 op_runner 完成判定的先後順序）：BC-22 pending_human 與 human 行同一時機結清。prompt 發布後 Q−1 ns 仍在
/// pending、agent 命令仍在執行；滿 Q 時結清，agent 命令在同一時刻照常完成（完成判定看得到這次結清）。
#[test]
fn i415_pending_human_settled_at_quiet_due() {
    let g = gate_rig();
    let h = &g.h;
    let (id, _) = agent_running_with_pending_human(h, "printf X");
    advance_tick(h, Duration::from_millis(1));
    let tp = h.clock.mono_ns();
    h.inject_rx_reader_processed(b"printf X\r\nX\r\nroot@t:/# ");
    advance_to(h, tp + q_ns() - 1);
    assert!(h.rx.human_tx_state().pending_human, "prompt＋Q−1 ns 仍在 pending");
    assert_eq!(h.command_get(&id).get("status"), Some(&PyValue::from("running")), "prompt＋Q−1 ns 命令仍在執行");
    advance_to(h, tp + q_ns());
    let record = h.wait_done(&id);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_eq!(stdout_of(&record), "X", "{record:?}");
    assert_eq!(h.clock.mono_ns(), tp + q_ns(), "在到期時刻完成");
    assert!(!h.rx.human_tx_state().pending_human, "滿 Q 結清");
}

/// Q7（G4：`PromptSettled` 的事件時間）：human TX 之後先發布一個沒有 agent 回顯的 prompt（結清 pending_human，但不結束
/// agent 命令，human 狀態事件在命令結束前可讀）。prompt 之後 (a) 時鐘逐步推到到期時刻，(b) 時鐘一次推過到期時刻
/// 100 ms、中間沒有任何事件（結清在處理當下才做）：兩者的事件時間都恰為到期時刻，排在 human TX 之後。
#[test]
fn i415_pending_human_settle_time_survives_processing_delay() {
    for delay in [0, 100 * MS] {
        let g = gate_rig();
        let h = &g.h;
        let (id, th) = agent_running_with_pending_human(h, "printf X");
        advance_tick(h, Duration::from_millis(1));
        let tp = h.clock.mono_ns();
        h.inject_rx_reader_processed(b"H\r\nroot@t:/# ");
        if delay == 0 {
            advance_to(h, tp + q_ns() - 1);
            assert!(h.rx.human_tx_state().pending_human, "prompt＋Q−1 ns 仍在 pending");
            assert!(prompt_settled_at(h).is_empty(), "到期前沒有 PromptSettled");
            advance_to(h, tp + q_ns());
        } else {
            advance_without_tick(h, Duration::from_nanos(q_ns() + delay));
            let _ = h.get_state();
        }
        assert!(!h.rx.human_tx_state().pending_human, "延遲 {delay} ns：已結清");
        assert_eq!(h.command_get(&id).get("status"), Some(&PyValue::from("running")), "延遲 {delay} ns：命令仍在執行");
        let events = h.rx.human_state_events_for_test();
        assert_eq!(prompt_settled_at(h), vec![tp + q_ns()], "延遲 {delay} ns：事件時間為到期時刻：{events:?}");
        assert_eq!(events.first().map(|event| event.0), Some(th), "第一筆為 human TX：{events:?}");
        assert!(events.windows(2).all(|pair| pair[0].0 <= pair[1].0), "事件依時間排序：{events:?}");
        let record = reply_and_finish(h, &id, R);
        assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
        assert_eq!(stdout_of(&record), "X", "{record:?}");
    }
}

/// Q8（G6：期限落在觀察期中）：human 行在途近 W，prompt 在 th+W−20 ms 發布；W 期限落在觀察期內，不判到期、不算卡住，
/// 觀察結案（prompt＋Q）時開閘，命令照常完成，META 為 opened。
#[test]
fn i415_deadline_inside_observation_opens_after_quiet() {
    let g = gate_rig();
    let h = &g.h;
    let (th, id) = echo_waiting(&g);
    let deadline = th + W.as_nanos() as u64;
    let tp = deadline - 20 * MS;
    advance_to(h, tp);
    h.inject_rx_reader_processed(b"echo H\r\nH\r\nroot@t:/# ");
    advance_to(h, deadline);
    assert_waiting(h, &id, "W 期限落在觀察期中");
    advance_to(h, tp + q_ns() - 1);
    assert_waiting(h, &id, "prompt＋Q−1 ns");
    advance_to(h, tp + q_ns());
    wait_agent_tx(h, &id);
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    wait_arbitration(h, &id, "opened");
}

/// Q9（G6：期限落在觀察期中，期限之後觀察期內又有 RX）：(a) prompt 之後同一行接著出現文字，重新分類後候選不足：
/// 延後的到期在重新分類的時刻處理，恰在該時刻回 SESSION_BUSY；(b) 新 RX 是完整行、候選仍足夠：靜置自新 RX
/// 重新起算，滿 Q 開閘，不判到期。
#[test]
fn i415_deadline_inside_observation_then_rx() {
    for (name, batch, insufficient) in [
        ("候選不足", "foo", true),
        ("候選仍足夠", "KDBG:tick:0\r\n", false),
    ] {
        let g = gate_rig();
        let h = &g.h;
        let (th, id) = echo_waiting(&g);
        let deadline = th + W.as_nanos() as u64;
        let tp = deadline - 20 * MS;
        advance_to(h, tp);
        h.inject_rx_reader_processed(b"echo H\r\nH\r\nroot@t:/# ");
        let tr = deadline + 10 * MS;
        advance_to(h, tr);
        assert_waiting(h, &id, &format!("{name}：期限之後、新 RX 之前仍在觀察"));
        h.inject_rx_reader_processed(batch.as_bytes());
        if insufficient {
            assert_busy(h, &id, &format!("{name}：重新分類時到期"), tr);
            continue;
        }
        advance_to(h, tr + q_ns() - 1);
        assert_waiting(h, &id, &format!("{name}：新 RX＋Q−1 ns"));
        advance_to(h, tr + q_ns());
        wait_agent_tx(h, &id);
        wait_arbitration(h, &id, "opened");
    }
}

/// G8 的收斂動作。
#[derive(Clone, Copy, Debug)]
enum Converge {
    Recover,
    Clear,
    Release,
    Removed,
    RebootBanner,
    Bootloader,
}

/// 執行收斂動作；回傳之後是否回到 READY（可再開 human 行）。
fn converge(g: &GateRig, action: Converge) -> bool {
    let h = &g.h;
    let _ = h.dev.take_tx();
    match action {
        Converge::Recover => {
            h.dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
            let reply = h.request_async(SessionRequest::Recover { timeout_s: 2.0, force: false });
            reply
                .recv_timeout(Duration::from_secs(5))
                .expect("recover 應回覆")
                .expect("recover 不應穿越例外");
            // 本測試台在 recover 之後 raw owner console 的按鍵不再寫出（bb32b2b5 相同），不驗下一條 human 行。
            false
        }
        Converge::Clear => {
            h.dev.on_tx_reply(b"\n", READY_PROMPT.as_bytes());
            let cleared = h.request(SessionRequest::Clear);
            assert_eq!(cleared.get("ok"), Some(&PyValue::Bool(true)), "{cleared:?}");
            h.wait_state("READY");
            true
        }
        Converge::Release => {
            let released = h.request(SessionRequest::Release {
                source: "agent:a".into(),
                reason: PyValue::Null,
            });
            assert_eq!(released.get("ok"), Some(&PyValue::Bool(true)), "{released:?}");
            h.wait_state("RELEASED");
            false
        }
        Converge::Removed => {
            h.dev.on_tx_reply(b"\n", READY_PROMPT.as_bytes());
            h.send_control(ControlEvent::DeviceDetached {
                by_id: DEVICE_BY_ID.into(),
                reason: sw_core::mailbox::DetachReason::Removed,
            });
            h.wait_state("DETACHED");
            h.send_control(ControlEvent::DeviceAttached {
                by_id: DEVICE_BY_ID.into(),
                real_path: REAL_PATH.into(),
            });
            h.wait_state("READY");
            true
        }
        Converge::RebootBanner => {
            h.inject_rx_reader_processed(b"\r\nCFE version 1.0\r\n");
            false
        }
        Converge::Bootloader => {
            h.inject_rx_reader_processed(b"\r\nU-Boot 2020.01\r\nHit any key to stop autoboot:  0\r\n=> ");
            false
        }
    }
}

/// Q10（G8）：human 行與 pending_human 都在結案觀察中時（到期之前），recover、clear、release、拔除、板端重開（banner）、
/// 重開進 bootloader 都把 human 行的觀察一起清掉；換了連線者舊的 pending_human 觀察也不留（BC-22 的 pending_human 本身
/// 不因 R3 結清，新連線自己的 prompt 可另起觀察）。之後回到 READY 的格子，新命令不等待即送出。
#[test]
fn i415_converge_clears_quiet_observation() {
    let actions = [
        ("recover", Converge::Recover, false),
        ("clear", Converge::Clear, true),
        ("release", Converge::Release, true),
        ("拔除後重接", Converge::Removed, true),
        ("板端重開 banner", Converge::RebootBanner, false),
        ("重開進 bootloader", Converge::Bootloader, false),
    ];
    for (name, action, new_connection) in actions {
        let g = gate_rig();
        let h = &g.h;
        let (_, id) = echo_waiting(&g);
        let tp = h.clock.mono_ns();
        h.inject_rx_reader_processed(b"echo H\r\nH\r\nroot@t:/# ");
        let [line, pending] = h.rx.human_gate_quiet_for_test();
        assert_eq!(line.and_then(|quiet| quiet.2), Some(tp + q_ns()), "{name}：human 行在觀察中");
        assert_eq!(pending.and_then(|quiet| quiet.2), Some(tp + q_ns()), "{name}：pending_human 在觀察中");
        // 收斂發生在觀察期中（到期之前）。
        let ta = tp + q_ns() / 2;
        advance_to(h, ta);
        let ready = converge(&g, action);
        // banner 由 actor 處理 RX 事件時才歸零（與 reader 發布不同 lane），等這個明確事件。
        h.wait_for("在途 human 行歸零", |h| h.rx.human_lines_open_for_test() == 0);
        let [line, pending] = h.rx.human_gate_quiet_for_test();
        assert_eq!(line, None, "{name}：human 行的觀察已清掉");
        if new_connection {
            // 新連線自己的 prompt 可另起觀察；舊連線的（首個候選在收斂之前者）不得留下。
            assert!(
                pending.is_none_or(|quiet| quiet.0 >= ta),
                "{name}：換連線後舊的 pending_human 觀察不留：{pending:?}"
            );
        }
        let record = h.wait_done(&id);
        assert_ne!(record.get("status"), Some(&PyValue::from("accepted")), "{name}：等待中的命令已結束：{record:?}");
        if !ready {
            continue;
        }
        // 回到 READY 之後沒有殘留的觀察讓閘門關著：新命令不等待即送出。
        let at = h.clock.mono_ns();
        let next = submit(h, "printf Y");
        wait_agent_tx(h, &next);
        assert_eq!(h.clock.mono_ns(), at, "{name}：新命令不需等待即送出");
    }
}


/// G9 的入口請求。
fn entry_request(entry: &str) -> SessionRequest {
    use support::file_transfer_session::push_req;
    match entry {
        "self-test" => SessionRequest::SelfTest {
            timeout_s: 2.0,
            strict_human_lock: false,
        },
        "file.push" => SessionRequest::FileTransfer(push_req("/tmp/i415-local", "/tmp/i415-remote")),
        _ => SessionRequest::InteractiveOpen {
            owner: "agent:a".into(),
            timeout_s: 3.0,
            command: String::new(),
            allow_attached: false,
        },
    }
}

/// Q11（G9）：self-test、file.push、interactive_open 看到的「在途」與閘門一致：觀察期間（prompt＋Q−1 ns）立即回
/// SESSION_BUSY（human_line_in_flight）、零 TX；滿 Q 結案之後不再因 human 行回 SESSION_BUSY：interactive_open 改由
/// #53 的 human 活躍規則決定，self-test 與 file.push 送出自己的 TX 或回覆其他結果（不等其完成）。
#[test]
fn i415_entries_busy_during_observation() {
    for entry in ["self-test", "file.push", "interactive_open"] {
        let g = gate_rig();
        let h = &g.h;
        let th = g.human(b"echo H\r");
        advance_to(h, th + MS);
        let tp = h.clock.mono_ns();
        h.inject_rx_reader_processed(b"echo H\r\nH\r\nroot@t:/# ");
        advance_to(h, tp + q_ns() - 1);
        let tx0 = h.wal_tx_payloads().len();
        let busy = h.request(entry_request(entry));
        assert_eq!(busy.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{entry}：{busy:?}");
        let reason = busy.get("detail").and_then(|d| d.get("reason")).and_then(PyValue::as_str);
        assert_eq!(reason, Some("human_line_in_flight"), "{entry}：{busy:?}");
        let _ = h.get_state();
        assert_eq!(h.wal_tx_payloads().len(), tx0, "{entry}：觀察期間零 TX");
        advance_to(h, tp + q_ns());
        assert_eq!(h.rx.human_lines_open_for_test(), 0, "{entry}：滿 Q 已結案");
        if entry == "interactive_open" {
            // human 仍是 raw owner 且剛活躍，lease 由 #53 的規則決定（SESSION_INTERACTIVE_BUSY），不再是 human 行。
            let opened = h.request(entry_request(entry));
            assert_ne!(opened.get("error_code"), Some(&PyValue::from("SESSION_BUSY")), "{entry}：{opened:?}");
            continue;
        }
        let reply = h.request_async(entry_request(entry));
        h.wait_for("入口送出自己的 TX 或回覆", |h| h.wal_tx_payloads().len() > tx0 || !reply.is_empty());
        if let Ok(Ok(result)) = reply.try_recv() {
            let reason = result.get("detail").and_then(|d| d.get("reason")).and_then(PyValue::as_str);
            assert_ne!(reason, Some("human_line_in_flight"), "{entry}：結案後不得因 human 行回 BUSY：{result:?}");
        }
    }
}

/// Q12（G7）：沒有 human TX（沒有在途 human 行、沒有 pending_human）時，含 prompt 樣式行的 RX 與一般 agent 命令都不
/// 開始結案觀察、不排 HumanGateExpiry（零成本路徑不變）；有命令等待的觀察期間計時器清單恰一筆，見 Q1。
#[test]
fn i415_no_human_zero_cost() {
    let g = gate_rig();
    let h = &g.h;
    h.inject_rx_reader_processed(b"KDBG:tick:0\r\nroot@t:/# ls\r\nroot@t:/# ");
    assert_eq!(h.rx.human_gate_quiet_for_test(), [None, None], "沒有 human 時 RX 不開始觀察");
    let at = h.clock.mono_ns();
    let id = submit(h, "printf X");
    wait_agent_tx(h, &id);
    assert_eq!(h.clock.mono_ns(), at, "一般 agent 命令不等待");
    let record = reply_and_finish(h, &id, R);
    assert_eq!(record.get("status"), Some(&PyValue::from("done")), "{record:?}");
    assert_eq!(h.rx.human_gate_quiet_for_test(), [None, None], "agent 命令不開始觀察");
    assert_eq!(human_gate_timers(h), (0, 0), "不排 HumanGateExpiry");
    assert_no_arbitration(h, &id, "沒有 human 的命令");
}


/// V053-289187e-3／D3：保留中間 prompt 但沒有可用期限，也必須以重判時刻結束等待。
#[test]
fn i415_d3_reclassified_middle_done_at_pair() {
    for split in [false, true] {
        let g = gate_rig();
        let h = &g.h;
        let (th, id) = echo_waiting(&g);
        let deadline = th + W.as_nanos() as u64;
        advance_to(h, deadline - 20 * MS);
        h.inject_rx_reader_processed(b"echo H\r\nH\r\nroot@t:/# ");
        let rejudged = deadline + 10 * MS;
        advance_to(h, rejudged);
        assert_waiting(h, &id, "W 後仍在觀察");
        if split {
            h.inject_rx_reader_processed(b"\r\n");
            h.inject_rx_reader_processed(b"log:");
        } else {
            h.inject_rx_reader_processed(b"\r\nlog:");
        }
        let record = assert_busy(h, &id, "中間 prompt 改為只能 C 且目前無期限", rejudged);
        assert_eq!(record.get("done_at"), Some(&PyValue::from(iso_utc_now(h.clock.wall_unix_us()))), "split={split}：不得倒填 W");
    }
}
