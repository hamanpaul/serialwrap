//! P8 Task 14：Rust daemon 承接 SC-11 交接停止 `daemon.handoff_stop`（R1-F1；arch §6.2 第 7 步、計畫 09 Task 14）。
//!
//! 行為基準＝origin/main Python：`sw_core/service.py::handoff_stop`／`rpc()` 的 admission、`sw_core/admission.py`、
//! `SessionManager.freeze_for_handoff`、`sw_core/daemon.py` 的 `HANDOFF_DRAIN_GRACE_S`（3 秒排空窗口），以及
//! `tests/test_stage0_handoff_stop.py` 的雙邊案例。
//!
//! - Service 層（`ServiceRig`：真 `SessionManager`＋`Service`，FakeSerial／FakeClock）：busy 判定、凍結後零副作用、
//!   TX fence 逾時的撤銷、shutdown 凍結不被撤銷、flash sync-probe 與交接的競態、四個 reason 同語意。
//! - daemon 層（`run_with_hooks` in-process，FakeSerial＋原生時鐘）：預檢後才開始的 `file.push` 擋下交接、放行後
//!   交接成立、framing 層回應無 `version`、排空窗口內有副作用請求回 `FLUSHED_BY_SHUTDOWN`／`handoff_frozen` 而
//!   `health.ping` 仍可回應、窗口結束才進停止序且 exit 0。
//! - 行程層（`CARGO_BIN_EXE_serialwrapd`＋PTY 假 DUT）：交接成立後舊 daemon 退出才啟動繼任者，全程連續取樣 tty
//!   holder，任一時刻至多一個持有者（兩個 daemon 不同時持有 UART／socket）。
#![cfg(feature = "test-fakes")]

mod support;
#[path = "support/handoff_cli.rs"]
mod handoff_cli;

use std::collections::BTreeMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use support::*;
use sw_core::file_transfer::templates as t;
use sw_core::session_core::SessionState;
use sw_core::tx_writer::{OpId, TxClass, TxJob, TxPermit, TxReport};
use sw_pal::fakes::clock::FakeClock;
use sw_pal::fakes::serial::{FakeDevice, FakeWriteStep};
use sw_pal::TxOutcome;
use sw_pal::traits::DeviceInfo;
use sw_proto::pycompat::a2b_base64_lenient;
use sw_proto::pydict;
use sw_proto::pyjson::{self, PyDict, PyValue};

/// Python `HANDOFF_DRAIN_GRACE_S`（`sw_core/daemon.py:134`）；黑箱不得 import 產品常數，於此重述。
const HANDOFF_DRAIN_GRACE: Duration = Duration::from_secs(3);
/// 停止序總上限（flash join 2.0 s＋步驟 3～5 共用 5 s）＋排程餘裕。
const STOP_CAP: Duration = Duration::from_millis(2_000 + 5_000 + 1_500);
const BUSY_ROW_KEYS: [&str; 7] = [
    "com",
    "state",
    "foreground_busy",
    "outstanding_commands",
    "interactive_session_id",
    "recovering",
    "ops",
];

// ---------------------------------------------------------------------------
// 共用 helper
// ---------------------------------------------------------------------------

fn keys(d: &PyDict) -> Vec<&str> {
    d.0.keys().map(String::as_str).collect()
}

fn wire(d: &PyDict) -> String {
    pyjson::dumps(&PyValue::Dict(d.clone()), &pyjson::RPC_WIRE)
}

fn s<'a>(d: &'a PyDict, k: &str) -> Option<&'a str> {
    d.get(k).and_then(PyValue::as_str)
}

fn is_hex32(v: &str) -> bool {
    v.len() == 32 && v.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn reason(r: &str) -> PyDict {
    pydict! { "reason" => r }
}

/// 交接成功：`{"ok":true,"stopping":true,"handoff_token":<32 hex>}`，無 `version`（rpc_schema `version_absent_for`）。
fn assert_granted(r: &PyDict, what: &str) -> String {
    assert_eq!(keys(r), ["ok", "stopping", "handoff_token"], "{what}：{}", wire(r));
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{what}");
    assert_eq!(r.get("stopping"), Some(&PyValue::Bool(true)), "{what}");
    let token = s(r, "handoff_token").unwrap_or_default().to_string();
    assert!(is_hex32(&token), "{what}：token 須為 32 hex：{token}");
    token
}

/// 交接忙碌：`{"ok":false,"error_code":<code>,"busy":[{com,state,foreground_busy,outstanding_commands,
/// interactive_session_id,recovering,ops}]}`，無 `version`；回傳 busy 列。
fn assert_refused(r: &PyDict, code: &str, what: &str) -> Vec<PyDict> {
    assert_eq!(keys(r), ["ok", "error_code", "busy"], "{what}：{}", wire(r));
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(false)), "{what}");
    assert_eq!(s(r, "error_code"), Some(code), "{what}：{}", wire(r));
    let rows: Vec<PyDict> = match r.get("busy") {
        Some(PyValue::List(items)) => items
            .iter()
            .map(|v| match v {
                PyValue::Dict(d) => d.clone(),
                other => panic!("{what}：busy 列須為 object：{other:?}"),
            })
            .collect(),
        other => panic!("{what}：busy 須為 list：{other:?}"),
    };
    assert!(!rows.is_empty(), "{what}：busy 不得為空");
    for row in &rows {
        assert_eq!(keys(row), BUSY_ROW_KEYS, "{what}：{}", wire(row));
    }
    rows
}

fn ops(row: &PyDict) -> Vec<String> {
    match row.get("ops") {
        Some(PyValue::List(items)) => items.iter().filter_map(PyValue::as_str).map(str::to_string).collect(),
        _ => Vec::new(),
    }
}

fn row_for<'a>(rows: &'a [PyDict], com: &str) -> &'a PyDict {
    rows.iter()
        .find(|r| s(r, "com") == Some(com))
        .unwrap_or_else(|| panic!("busy 缺 {com}：{rows:?}"))
}

fn flushed_frozen(r: &PyDict) -> bool {
    r.get("ok") == Some(&PyValue::Bool(false))
        && s(r, "error_code") == Some("FLUSHED_BY_SHUTDOWN")
        && s(r, "reason") == Some("handoff_frozen")
}

fn wait_for(what: &str, limit: Duration, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + limit;
    while !cond() {
        assert!(Instant::now() < deadline, "等待逾時：{what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// `contracts/rpc_schema.json` 中 `side_effects` 非空且 `retryable_readonly==false` 的方法（排除 daemon.stop／handoff_stop）。
/// 計數由契約動態產生，不硬編碼（OD-06）。
fn mutating_methods() -> Vec<String> {
    let path = support::serde_free::repo_file("contracts/rpc_schema.json");
    let text = std::fs::read_to_string(path).expect("讀取 rpc_schema.json");
    let PyValue::Dict(schema) = pyjson::loads(&text).expect("rpc_schema 為合法 JSON") else {
        panic!("rpc_schema 頂層須為 object");
    };
    let Some(PyValue::Dict(methods)) = schema.get("x-methods") else {
        panic!("rpc_schema 缺 x-methods");
    };
    let mut out: Vec<String> = methods
        .0
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "daemon.stop" | "daemon.handoff_stop"))
        .filter(|(_, spec)| {
            let PyValue::Dict(spec) = spec else { return false };
            let effects = matches!(spec.get("side_effects"), Some(PyValue::List(items)) if !items.is_empty());
            let readonly = spec.get("retryable_readonly") == Some(&PyValue::Bool(true));
            effects && !readonly
        })
        .map(|(name, _)| name.clone())
        .collect();
    out.sort();
    assert!(!out.is_empty(), "rpc_schema 至少有一個有副作用方法");
    out
}

// ---------------------------------------------------------------------------
// busybox 傳檔 shell（可扣住第一個 chunk 的回應，讓 file.push 停在進行中）
// ---------------------------------------------------------------------------

type Fs = Arc<Mutex<BTreeMap<String, Vec<u8>>>>;

fn words(cmd: &str) -> Vec<String> {
    cmd.split(' ').map(|w| w.replace('\'', "").trim_end_matches(';').to_string()).collect()
}

/// busybox shell 的最小解譯（只認 T3 樣板；同 `file_transfer_rpc.rs`）；回傳 prompt 之前的輸出。
fn mini_shell(fs: &Fs, cmd: &str) -> String {
    if cmd == t::with_status(&t::decoder_probe_command()) {
        return format!("{}\r\n", t::DECODER_B64_SENTINEL);
    }
    if cmd == t::with_status(&t::encoder_probe_command()) {
        return format!("{}\r\n", t::ENCODER_B64_SENTINEL);
    }
    let w = words(cmd);
    let mut fs = fs.lock().unwrap();
    match w.first().map(String::as_str) {
        Some("printf") if w.get(1).map(String::as_str) == Some("%s") => {
            let data = a2b_base64_lenient(w[2].as_bytes()).expect("chunk base64");
            let (op, path) = (w[6].as_str(), w[7].clone());
            if op == ">" {
                fs.insert(path, data);
            } else {
                fs.entry(path).or_default().extend_from_slice(&data);
            }
            format!("{}\r\n", t::CHUNK_SENTINEL)
        }
        Some("(set") => {
            // (set …; printf SW'_<id>=%b=<id>\n' $(md5sum < <path>; …))
            let at = w.iter().position(|word| word == "<").expect("md5sum < <path>");
            let data = fs.get(&w[at + 1]).cloned().unwrap_or_default();
            let mark = w.iter().find_map(|word| word.strip_prefix("SW_")).expect("checksum 的標記");
            let [open, close] = t::checksum_marks(mark.split('=').next().unwrap_or_default());
            format!("{open}{}{close}\r\n{}\r\n", t::md5_hex(&data), t::MD5_SENTINEL)
        }
        Some("mv") => {
            let data = fs.remove(&w[1]).unwrap_or_default();
            fs.insert(w[2].clone(), data);
            format!("{}\r\n", t::MV_SENTINEL)
        }
        Some("rm") => {
            fs.remove(&w[2]);
            format!("{}\r\n", t::CLEANUP_SENTINEL)
        }
        _ => format!("sh: {cmd}: not found\r\n"),
    }
}

/// DUT 端傳檔 shell：`hold` 為 true 時扣住第一個 chunk 的回應（push 停在等 chunk ACK，傳輸進行中）。
struct XferShell {
    dev: FakeDevice,
    fs: Fs,
    commands: Arc<Mutex<Vec<String>>>,
    held: Arc<Mutex<Option<Vec<u8>>>>,
    hold_finalize: Arc<AtomicBool>,
    held_finalize: Arc<Mutex<Option<Vec<u8>>>>,
}

impl XferShell {
    fn install(dev: &FakeDevice, prompt: &'static str, hold: bool) -> XferShell {
        let fs: Fs = Arc::new(Mutex::new(BTreeMap::new()));
        let commands: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let held: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
        let armed = Arc::new(AtomicBool::new(hold));
        let hold_finalize = Arc::new(AtomicBool::new(false));
        let held_finalize: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
        let (f, c, h, finalize_armed, finalize_held) = (
            fs.clone(),
            commands.clone(),
            held.clone(),
            hold_finalize.clone(),
            held_finalize.clone(),
        );
        dev.on_tx_match(
            "SW_XFER_",
            Box::new(move |line: &[u8]| {
                let cmd = String::from_utf8_lossy(line).trim_end_matches(['\r', '\n']).to_string();
                c.lock().unwrap().push(cmd.clone());
                let reply = format!("{}{prompt}", mini_shell(&f, &cmd)).into_bytes();
                if cmd.starts_with("printf '%s' ") && armed.swap(false, Ordering::SeqCst) {
                    *h.lock().unwrap() = Some(reply);
                    return Vec::new();
                }
                if cmd.starts_with("mv ") && finalize_armed.swap(false, Ordering::SeqCst) {
                    *finalize_held.lock().unwrap() = Some(reply);
                    return Vec::new();
                }
                reply
            }),
        );
        XferShell { dev: dev.clone(), fs, commands, held, hold_finalize, held_finalize }
    }

    fn wait_held(&self) {
        wait_for("第一個 chunk 已送達 DUT（回應扣住）", LONG, || self.held.lock().unwrap().is_some());
    }

    fn release(&self) {
        let reply = self.held.lock().unwrap().take().expect("有扣住的 chunk 回應");
        self.dev.push_rx(&reply);
    }

    fn arm_finalize_reply(&self) {
        self.hold_finalize.store(true, Ordering::SeqCst);
    }

    fn wait_finalize_reply(&self) {
        let deadline = Instant::now() + SHORT;
        while self.held_finalize.lock().unwrap().is_none() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            self.held_finalize.lock().unwrap().is_some(),
            "file.push 完成命令未送達 DUT；已看到命令：{:?}",
            self.commands()
        );
    }

    fn commands(&self) -> Vec<String> {
        self.commands.lock().unwrap().clone()
    }

    fn release_finalize_reply(&self) {
        let reply = self.held_finalize.lock().unwrap().take().expect("有扣住的完成回應");
        self.dev.push_rx(&reply);
    }

    fn file(&self, path: &str) -> Option<Vec<u8>> {
        self.fs.lock().unwrap().get(path).cloned()
    }
}

struct Tmp(PathBuf);

impl Tmp {
    fn new(tag: &str) -> Tmp {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!(
            "sw-p8t14-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }

    fn write(&self, name: &str, data: &[u8]) -> String {
        let path = self.0.join(name);
        std::fs::write(&path, data).unwrap();
        path.to_string_lossy().into_owned()
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn payload(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i % 251) as u8).collect()
}

fn push_params(local: &str, remote: &str) -> String {
    format!(
        r#"{{"selector":"COM0","local_path":{},"remote_path":"{remote}","ack_mode":"none","chunk_size":256,"chunk_timeout_s":60}}"#,
        json_string(local)
    )
}

// ---------------------------------------------------------------------------
// Service 層
// ---------------------------------------------------------------------------

/// 閒置 → 交接成立：凍結後對 rpc_schema 每個有副作用方法皆回 `FLUSHED_BY_SHUTDOWN`＋`reason:"handoff_frozen"`
/// （零 UART 寫入、WAL 無新紀錄、state.json 未改寫）；`health.ping`／`session.list`／`mcu.status` 仍 ok。
#[test]
fn handoff_frozen_rejects_mutating_methods() {
    let r = ServiceRig::ready_shell();
    let granted = r.svc.handoff_stop(&reason("update"));
    assert_granted(&granted, "閒置交接");
    assert!(r.svc.admission().frozen(), "交接成立後 admission 凍結");
    let before = r.side_effect_fingerprint();
    let params = r#"{"selector":"COM0","command":"echo 1","data_b64":"eA==","cmd_id":"c-1","interactive_id":"i-1","local_path":"/nonexistent/x","remote_path":"/tmp/x","by_id":"usb-x","device_by_id":"usb-x","alias":"a","profile":"t","rule_id":"r1","session_id":"t:COM0"}"#;
    for method in mutating_methods() {
        let resp = r.call(&method, params);
        assert_eq!(
            keys(&resp),
            ["ok", "error_code", "reason", "version"],
            "{method}：{}",
            wire(&resp)
        );
        assert!(flushed_frozen(&resp), "{method}：{}", wire(&resp));
    }
    assert_eq!(r.side_effect_fingerprint(), before, "凍結後零 TX、WAL 無新紀錄、state.json 未改寫");
    for method in ["health.ping", "session.list", "mcu.status"] {
        let resp = r.call(method, "{}");
        assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{method} 仍可回應：{}", wire(&resp));
    }
    // 重複交接：回既有 token（冪等），仍凍結。
    let again = r.svc.handoff_stop(&reason("update"));
    assert_eq!(assert_granted(&again, "重複交接"), s(&granted, "handoff_token").unwrap());
}

/// S2-PAR-wp510r（審查 sol-7d19d5c8_6a679fb0「既有碼待辦」）：DeviceAttached 送達者的凍結狀態取自正式的 admission
/// 邊界——daemon 組裝的 `Service::admission()`（命令登錄表的 gate）與 manager 的送達者是同一個物件，不是送達者自建的
/// gate。`daemon.handoff_stop` 成立（`freeze_if_idle` → TX fence 收斂 → `commit_handoff`）後送達者看到 Permanent（設計
/// §3.1.7 送達者列：丟棄義務）；Pending 暫停與不計時限見 sw-core `custody::test_dr7_deliverer_pauses_on_formal_handoff_freeze_without_counting_deadline`。
#[test]
fn handoff_stop_freezes_custody_deliverer_gate() {
    let r = ServiceRig::ready_shell();
    let deliverer_gate = r.mgr.deliverer_gate_for_test();
    assert!(
        Arc::ptr_eq(r.svc.admission(), &deliverer_gate),
        "送達者必須與 Service 共用正式的 admission gate"
    );
    assert_eq!(deliverer_gate.handoff_freeze_state(), sw_core::admission::HandoffFreezeState::Open);
    let granted = r.svc.handoff_stop(&reason("update"));
    assert_granted(&granted, "閒置交接");
    assert_eq!(
        deliverer_gate.handoff_freeze_state(),
        sw_core::admission::HandoffFreezeState::Permanent,
        "交接成立後送達者看到 Permanent"
    );
}

/// 合併 P8 線與整合線 wp57（S2-PAR mergep8x）：admission 凍結的早退回應同樣經 Python `_versioned_response`
/// （`origin/main:sw_core/service.py:870-874` 凍結回應、`:894-901` 補欄位），啟動指紋可用時在 `version` 之後補
/// `code_fingerprint`；逐位元組比對 RPC wire。
#[test]
fn handoff_frozen_response_carries_startup_fingerprint() {
    let r = ServiceRig::ready_shell_with_code_identity(Some("0123456789ab"), Some("/opt/serialwrap"));
    let granted = r.svc.handoff_stop(&reason("update"));
    assert_granted(&granted, "閒置交接");
    let expected = wire(&pydict! {
        "ok" => false,
        "error_code" => "FLUSHED_BY_SHUTDOWN",
        "reason" => "handoff_frozen",
        "version" => RIG_VERSION,
        "code_fingerprint" => "0123456789ab",
    });
    let params = r#"{"selector":"COM0","command":"echo 1","data_b64":"eA==","cmd_id":"c-1","interactive_id":"i-1","local_path":"/nonexistent/x","remote_path":"/tmp/x","by_id":"usb-x","device_by_id":"usb-x","alias":"a","profile":"t","rule_id":"r1","session_id":"t:COM0"}"#;
    for method in mutating_methods() {
        let resp = r.call(&method, params);
        assert_eq!(wire(&resp), expected, "{method}");
    }
}

/// lease 開啟 → `SESSION_BUSY`（`ops:["session.interactive_open"]`）；recovering → `SESSION_BUSY`（`recovering:true`）；
/// 兩者皆不凍結，之後 `command.submit` 照常受理（不回 `FLUSHED_BY_SHUTDOWN`）。
#[test]
fn handoff_busy_lease_and_recovering() {
    let r = ServiceRig::ready_shell();
    let open = r.call("session.interactive_open", r#"{"selector":"COM0","owner":"agent:t14","timeout_s":60}"#);
    assert_eq!(open.get("ok"), Some(&PyValue::Bool(true)), "{}", wire(&open));
    let iid = s(&open, "interactive_id").expect("interactive_id").to_string();
    let busy = r.svc.handoff_stop(&reason("update"));
    let rows = assert_refused(&busy, "SESSION_BUSY", "lease");
    let row = row_for(&rows, "COM0");
    assert_eq!(ops(row), ["session.interactive_open"], "{}", wire(row));
    assert_eq!(s(row, "interactive_session_id"), Some(iid.as_str()), "{}", wire(row));
    assert!(!r.svc.admission().frozen(), "忙碌不得凍結");
    let sub = r.call("command.submit", r#"{"selector":"COM0","command":"echo 1"}"#);
    assert!(!flushed_frozen(&sub), "lease 忙碌未凍結，submit 不得回 handoff_frozen：{}", wire(&sub));
    let close = r.call("session.interactive_close", &format!(r#"{{"interactive_id":"{iid}"}}"#));
    assert_eq!(close.get("ok"), Some(&PyValue::Bool(true)), "{}", wire(&close));

    let r = ServiceRig::ready_shell();
    r.mgr.force_session_state("COM0", SessionState::Recovering);
    let busy = r.svc.handoff_stop(&reason("update"));
    let rows = assert_refused(&busy, "SESSION_BUSY", "recovering");
    assert_eq!(row_for(&rows, "COM0").get("recovering"), Some(&PyValue::Bool(true)), "{}", wire(&busy));
    assert!(!r.svc.admission().frozen(), "忙碌不得凍結");
    r.mgr.force_session_state("COM0", SessionState::Ready);
    let sub = r.call("command.submit", r#"{"selector":"COM0","command":"echo 1"}"#);
    assert_eq!(sub.get("ok"), Some(&PyValue::Bool(true)), "recovering 解除後 submit 照常受理：{}", wire(&sub));
}

/// 審查 P8X-ee2b64c-1：`command.submit` 的 admission 在 selector 解析、session 狀態閘門與命令驗證之後、入列之前
/// （Python `command.submit` 不在 `service._ADMISSION_METHODS`；ticket 於 `CommandArbiter.submit()` 的
/// `CMD_CONTAINS_NEWLINE` 檢查之後取得，`sw_core/arbiter.py:230-233`）。交接或 shutdown 凍結期間，參數／狀態錯誤照
/// Python 回原錯誤碼（不帶 `reason`），只有通過全部驗證者才回 `FLUSHED_BY_SHUTDOWN`＋`handoff_frozen`（形狀與其他
/// 有副作用方法相同）；每次呼叫零 UART 寫入、WAL 無新紀錄、不留 ticket。
#[test]
fn frozen_submit_validation_errors_precede_admission() {
    for freeze in ["handoff", "shutdown"] {
        let r = ServiceRig::ready_shell();
        if freeze == "handoff" {
            assert_granted(&r.svc.handoff_stop(&reason("update")), "閒置交接");
        } else {
            r.svc.shutdown_freeze();
        }
        assert!(r.svc.admission().frozen(), "{freeze}：admission 已凍結");
        let submit = |params: &str| {
            let before = r.side_effect_fingerprint();
            let resp = r.call("command.submit", params);
            assert_eq!(r.side_effect_fingerprint(), before, "{freeze}：{params:.80} 不得有副作用");
            assert_eq!(r.svc.admission().live_tickets(), 0, "{freeze}：{params:.80} 不得留下 ticket");
            resp
        };
        let long = format!(r#"{{"selector":"COM0","command":"{}"}}"#, "x".repeat(16_385));
        let cases = [
            (r#"{"selector":"COM9","command":"echo 1"}"#, "SESSION_NOT_FOUND"),
            (r#"{"command":"echo 1"}"#, "INVALID_ARGS"),
            (r#"{"selector":"COM0","command":"echo 1","completion_regex":"("}"#, "INVALID_COMPLETION_REGEX"),
            (r#"{"selector":"COM0","command":"echo 1","expect_reboot":"yes"}"#, "INVALID_EXPECT_REBOOT"),
            (r#"{"selector":"COM0","command":"a\nb"}"#, "CMD_CONTAINS_NEWLINE"),
            (long.as_str(), "CMD_TOO_LONG"),
        ];
        for (params, code) in cases {
            let resp = submit(params);
            assert_eq!(s(&resp, "error_code"), Some(code), "{freeze}：{params:.80}：{:.300}", wire(&resp));
            assert!(resp.get("reason").is_none(), "{freeze}：{params:.80} 不得帶 handoff_frozen：{:.300}", wire(&resp));
        }
        for (state, code) in [
            (SessionState::Recovering, "SESSION_RECOVERING"),
            (SessionState::Flashing, "FLASHING_BUSY"),
            (SessionState::Detached, "SESSION_NOT_READY"),
        ] {
            r.mgr.force_session_state("COM0", state);
            let resp = submit(r#"{"selector":"COM0","command":"echo 1"}"#);
            assert_eq!(s(&resp, "error_code"), Some(code), "{freeze}：{state:?}：{}", wire(&resp));
            assert!(resp.get("reason").is_none(), "{freeze}：{state:?}：{}", wire(&resp));
        }
        r.mgr.force_session_state("COM0", SessionState::Ready);
        let resp = submit(r#"{"selector":"COM0","command":"echo 1"}"#);
        assert_eq!(keys(&resp), ["ok", "error_code", "reason", "version"], "{freeze}：{}", wire(&resp));
        assert!(flushed_frozen(&resp), "{freeze}：{}", wire(&resp));
    }
}

/// 接線（審查 P8X-ee2b64c-1 修正）：RPC 受理的命令由命令登錄表持有 `command.submit` ticket 到終態，且與 RPC 分派
/// 共用同一個 gate——命令在途時交接回 `SESSION_BUSY`（`ops` 含 `command.submit`）、不凍結、之後的 submit 照常受理；
/// 命令完成後交接成立（Python `CommandArbiter._admission_tickets`／`_finish_admission_locked`）。
#[test]
fn handoff_busy_while_rpc_command_outstanding() {
    let r = ServiceRig::ready_shell();
    let dev = r.device(REAL_A).clone();
    let from = dev.tx_len();
    let sub = r.call("command.submit", r#"{"selector":"COM0","command":"echo slow"}"#);
    assert_eq!(sub.get("ok"), Some(&PyValue::Bool(true)), "{}", wire(&sub));
    let cmd_id = s(&sub, "cmd_id").expect("cmd_id").to_string();
    wait_for("命令寫出", SHORT, || dev.tx_since(from).windows(9).any(|w| w == b"echo slow"));
    let busy = r.svc.handoff_stop(&reason("update"));
    let rows = assert_refused(&busy, "SESSION_BUSY", "命令在途");
    assert!(ops(row_for(&rows, "COM0")).contains(&"command.submit".to_string()), "{}", wire(&busy));
    assert!(!r.svc.admission().frozen(), "忙碌不得凍結");
    dev.push_rx(b"slow\r\nroot@t:/# ");
    let get = format!(r#"{{"cmd_id":"{cmd_id}"}}"#);
    wait_for("命令完成", SHORT, || {
        let rec = r.call("command.get", &get);
        matches!(rec.get("command"), Some(PyValue::Dict(c)) if c.get("done_at").is_some_and(|v| !v.is_null()))
    });
    assert_granted(&r.svc.handoff_stop(&reason("update")), "命令終結後交接");
}

/// 預檢（session.list 閒置）之後才開始的 `file.push`：交接回 `SESSION_BUSY`（`ops:["file.push"]`），不凍結；push 完成且
/// DUT 端檔案相符後，交接才成立。
#[test]
fn handoff_service_push_ticket_blocks_until_done() {
    let r = Arc::new(ServiceRig::ready_shell());
    let shell = XferShell::install(r.device(REAL_A), "root@t:/# ", true);
    let list = r.call("session.list", "{}");
    assert!(
        wire(&list).contains("\"foreground_busy\":false"),
        "CLI 預檢看到閒置：{}",
        wire(&list)
    );
    let tmp = Tmp::new("svc-push");
    let data = payload(700);
    let local = tmp.write("src.bin", &data);
    let rig = r.clone();
    let params = push_params(&local, "/tmp/svc.bin");
    let push = thread::spawn(move || rig.call("file.push", &params));
    shell.wait_held();
    let busy = r.svc.handoff_stop(&reason("update"));
    let rows = assert_refused(&busy, "SESSION_BUSY", "push 進行中");
    assert_eq!(ops(row_for(&rows, "COM0")), ["file.push"], "{}", wire(&busy));
    assert!(!r.svc.admission().frozen());
    shell.release();
    let done = push.join().expect("push thread");
    assert_eq!(done.get("ok"), Some(&PyValue::Bool(true)), "{}", wire(&done));
    assert_eq!(shell.file("/tmp/svc.bin"), Some(data), "DUT 端檔案內容完整");
    assert_granted(&r.svc.handoff_stop(&reason("update")), "push 完成後交接");
}

/// file.push 已回覆但 human replay hold 尚未結算時，原 admission ticket 仍須阻擋交接；hold 清空後才放行。
#[test]
fn handoff_file_push_ticket_survives_human_replay() {
    let r = Arc::new(ServiceRig::with_console_backend("tcp"));
    let console = r.console.as_ref().expect("TCP console fixture").fake.connect();
    wait_for("TCP console 登記", SHORT, || {
        matches!(r.call("session.console_list", r#"{"selector":"COM0"}"#).get("consoles"),
            Some(PyValue::List(rows)) if rows.len() == 1)
    });
    let shell = XferShell::install(r.device(REAL_A), "root@t:/# ", true);
    shell.arm_finalize_reply();
    let tmp = Tmp::new("svc-push-replay");
    let local = tmp.write("src.bin", b"payload");
    let params = push_params(&local, "/tmp/svc-push-replay.bin");
    let rig = r.clone();
    let push = thread::spawn(move || rig.call("file.push", &params));

    shell.wait_held();
    console.push_input(b"k");
    thread::sleep(Duration::from_millis(200));
    shell.release();
    shell.wait_finalize_reply();
    let dev = r.device(REAL_A).clone();
    dev.script_write(vec![FakeWriteStep::PauseBeforeSubmit]);
    let replay_start = dev.tx_len();
    shell.release_finalize_reply();
    let replay_paused = dev.wait_paused(SHORT);
    let done = push.join().expect("file.push thread");
    assert_eq!(done.get("ok"), Some(&PyValue::Bool(true)), "{}", wire(&done));

    let busy = r.svc.handoff_stop(&reason("update"));
    dev.release_pause();
    wait_for("human replay hold 結束", SHORT, || {
        r.session("COM0").and_then(|session| session.get("foreground_busy").cloned())
            == Some(PyValue::Bool(false))
    });

    assert!(replay_paused, "file.push 結束後仍須有尚未提交的 human replay");
    let rows = assert_refused(&busy, "SESSION_BUSY", "human replay 尚未完成");
    assert_eq!(ops(row_for(&rows, "COM0")), ["file.push"], "票據須涵蓋 replay：{}", wire(&busy));
    assert!(!r.svc.admission().frozen(), "replay 忙碌時交接不得凍結");
    assert_eq!(dev.tx_since(replay_start), b"k", "放行後 replay 須完整送出一次");
    assert_granted(&r.svc.handoff_stop(&reason("update")), "human replay 完成後才交接");
}

/// Actor 等待期限到達時傳輸仍在 FakeClock 設定的 chunk deadline 內；handoff 不得回收仍屬於傳輸的 admission ticket。
#[test]
fn handoff_file_push_ticket_survives_rpc_timeout() {
    let r = Arc::new(ServiceRig::ready_shell());
    let shell = XferShell::install(r.device(REAL_A), "root@t:/# ", true);
    r.mgr.set_file_transfer_timeout_for_test(Duration::from_millis(40));
    let tmp = Tmp::new("svc-push-timeout");
    let data = payload(700);
    let local = tmp.write("src.bin", &data);
    let rig = r.clone();
    let params = format!(
        r#"{{"selector":"COM0","local_path":{},"remote_path":"/tmp/svc-timeout.bin","ack_mode":"none","chunk_size":256,"chunk_timeout_s":3600}}"#,
        json_string(&local)
    );
    let push = thread::spawn(move || rig.call_err("file.push", &params));
    shell.wait_held();
    r.clock.advance(Duration::from_secs(600));
    let timeout = push.join().expect("file.push RPC thread");
    assert_eq!(timeout.message, "internal timeout", "RPC 先逾時但 actor 傳輸仍在途");

    let handoff = r.svc.handoff_stop(&reason("update"));
    shell.release();
    wait_until("RPC 逾時後傳輸終結", || {
        matches!(r.call("session.list", "{}").get("sessions"), Some(PyValue::List(rows))
            if matches!(rows.first(), Some(PyValue::Dict(session))
                if session.get("foreground_busy") == Some(&PyValue::Bool(false))))
    });
    let rows = assert_refused(&handoff, "SESSION_BUSY", "RPC 逾時後傳輸仍在途");
    assert_eq!(ops(row_for(&rows, "COM0")), ["file.push"]);
    assert_eq!(shell.file("/tmp/svc-timeout.bin"), Some(data), "handoff 不得中止傳輸");
    assert!(!r.svc.admission().frozen(), "在途傳輸不得凍結 admission");
}

/// 交接查詢持 lease actor 逾時時必須 fail closed，並保留原 lease admission ticket。
#[test]
fn handoff_session_query_timeout_preserves_lease_ticket() {
    let r = Arc::new(ServiceRig::ready_shell());
    let open = r.call("session.interactive_open", r#"{"selector":"COM0","owner":"agent:t14","timeout_s":60}"#);
    assert_eq!(open.get("ok"), Some(&PyValue::Bool(true)), "{}", wire(&open));
    let iid = s(&open, "interactive_id").expect("interactive_id").to_string();
    assert_eq!(r.svc.admission().live_tickets(), 1, "lease 持有一張 admission ticket");
    r.mgr.set_query_timeout_for_test(Duration::from_millis(40));

    let (entered, resume) = r.mgr.pause_next_request_for_test("COM0").expect("COM0 actor");
    let mgr = r.mgr.clone();
    let incomplete = thread::spawn(move || mgr.list_sessions());
    entered.recv_timeout(Duration::from_secs(2)).expect("GetState request 進入 actor");
    let rows = incomplete.join().expect("session.list query");
    resume.send(()).expect("放行 actor");
    // BC-50：一般清單必須保留未回應列；交接仍須使用完整快照，不能拿最後已知 READY 授權。
    assert_eq!(rows.len(), 1, "actor GetState 逾時不得漏列：{rows:?}");
    assert_eq!(s(&rows[0], "com"), Some("COM0"));
    assert_eq!(s(&rows[0], "state"), Some("READY"));
    assert_eq!(rows[0].get("stale"), Some(&PyValue::Bool(true)));
    assert_eq!(s(&rows[0], "stale_reason"), Some("actor_unresponsive"));
    assert_eq!(rows[0].get("interactive_session_id"), Some(&PyValue::Null), "未知 lease 不得捏造");

    let (entered, resume) = r.mgr.pause_next_request_for_test("COM0").expect("COM0 actor");
    let svc = r.svc.clone();
    let handoff = thread::spawn(move || svc.handoff_stop(&reason("update")));
    entered.recv_timeout(Duration::from_secs(2)).expect("handoff GetState request 進入 actor");
    let result = handoff.join().expect("handoff thread");
    resume.send(()).expect("放行 actor");
    let rows = assert_refused(&result, "SESSION_BUSY", "session query 不完整");
    assert_eq!(s(row_for(&rows, "COM0"), "interactive_session_id"), Some(iid.as_str()));
    assert_eq!(r.svc.admission().live_tickets(), 1, "查詢不完整不得回收 lease ticket");
    assert!(!r.svc.admission().frozen(), "查詢不完整不得凍結 admission");
}

/// 以 TxWriter 直接安排一筆在途的背景命令 TX（不經 admission、不持 lease）。
/// BC-13 的 SelfTestProbe 必須先有 actor reservation；此處測交接的通用在途 TX，使用 Command permit。
/// epoch 取 Fence 的 `active_epoch`，permit 仍由 Fence 重驗；回傳 TxWriter 的回條通道。
fn inject_background_tx(r: &ServiceRig, payload: &[u8], op: u64) -> crossbeam_channel::Receiver<TxReport> {
    inject_background_tx_on(r, "COM0", payload, op)
}

fn inject_background_tx_on(
    r: &ServiceRig,
    com: &str,
    payload: &[u8],
    op: u64,
) -> crossbeam_channel::Receiver<TxReport> {
    let handle = r.mgr.tx_for(com).unwrap_or_else(|| panic!("{com} 有 TxWriter"));
    let epoch = r
        .mgr
        .fence_for_test(com)
        .and_then(|f| f.with(|st| st.active_epoch))
        .unwrap_or_else(|| panic!("{com} 有 active epoch"));
    let (reply, report) = crossbeam_channel::bounded(1);
    let job = TxJob {
        permit: TxPermit {
            op_id: OpId(0x7414_0000_0000 | op),
            epoch,
            owner_gen: 0,
            fsm_gen: 0,
            class: TxClass::Command,
            source: "agent".to_string(),
            cmd_id: Some(format!("handoff-bg-{op}")),
            log: true,
            secret_tx: None,
            input_epoch: None,
            replay_hold: None,
            probe_id: None,
        },
        payload: payload.to_vec(),
        reply,
        aggregate: None,
    };
    handle.jobs.send(job).expect("送出背景 TX job");
    report
}

fn confirmed(report: &crossbeam_channel::Receiver<TxReport>) -> usize {
    let r = report.recv_timeout(SHORT).expect("TxWriter 回條");
    match r.result.outcome {
        TxOutcome::Completed(n) => n,
        TxOutcome::Unknown { confirmed, .. } => confirmed,
        _ => 0,
    }
}

/// READY shell（無 console、無 lease），一筆背景 TX 已通過提交檢查並停在 TX fence 內：`inside_submit` 時停在 `os_submit`
/// 閉包內（持 fence 鎖、bytes 尚未落地，對應 Python `_GuardHeldPort`），否則已交 OS、在 gate 外阻塞（in_flight 未清）。
fn rig_with_inflight_background_tx(inside_submit: bool) -> (ServiceRig, crossbeam_channel::Receiver<TxReport>) {
    let r = ServiceRig::ready_shell();
    let dev = r.device(REAL_A).clone();
    let _ = dev.take_tx();
    let step = if inside_submit { FakeWriteStep::PauseInsideSubmit } else { FakeWriteStep::BlockForever };
    dev.script_write(vec![step]);
    let report = inject_background_tx(&r, b"probe\n", 1);
    if inside_submit {
        assert!(dev.wait_paused(SHORT), "背景寫入未進入 TX fence");
    } else {
        dev.wait_blocked();
    }
    (r, report)
}

fn release_inflight(dev: &FakeDevice, inside_submit: bool) {
    if inside_submit {
        dev.release_pause();
    } else {
        dev.release_block();
    }
}

/// 已通過提交檢查的背景 TX 停在 fence 內超過交接收斂期限：`SESSION_BUSY`（`ops` 含 `tx.in_flight`），交接未成立、
/// admission／bridge 回到未凍結；放行原 TX 後新的背景 TX 照常寫出，之後再交接成立且成功回覆後零 TX
/// （Python `test_handoff_refused_when_background_write_holds_tx_fence`）。
#[test]
fn handoff_tx_fence_timeout_thaws_without_stop() {
    let (r, inflight) = rig_with_inflight_background_tx(true);
    let dev = r.device(REAL_A).clone();
    let busy = r.svc.handoff_stop(&reason("update"));
    let rows = assert_refused(&busy, "SESSION_BUSY", "TX fence 未收斂");
    assert!(ops(row_for(&rows, "COM0")).contains(&"tx.in_flight".to_string()), "{}", wire(&busy));
    assert!(dev.take_tx().is_empty(), "回覆當下在途 TX 尚未落地");
    assert!(!r.svc.admission().frozen(), "撤銷本次凍結：admission 恢復受理");
    release_inflight(&dev, true);
    assert_eq!(confirmed(&inflight), b"probe\n".len(), "交接未成立，已通過提交檢查的寫入照常完成");
    assert_eq!(dev.take_tx(), b"probe\n");
    let next = inject_background_tx(&r, b"after\n", 2);
    assert_eq!(confirmed(&next), b"after\n".len(), "交接未成立：bridge 未凍結、新的背景 TX 照常寫出");
    assert_eq!(dev.take_tx(), b"after\n");
    // 假 DUT 對 `echo after` 回輸出與 prompt（`install_shell_replies` 的 `\n` 應答為一次性）。
    dev.on_tx_match(r"echo after", Box::new(|_line: &[u8]| b"after\r\nroot@t:/# ".to_vec()));
    let sub = r.call("command.submit", r#"{"selector":"COM0","command":"echo after"}"#);
    assert!(!flushed_frozen(&sub), "{}", wire(&sub));
    r.settle();
    wait_for("命令完成", SHORT, || {
        r.session("COM0").and_then(|s| s.get("foreground_busy").cloned()) == Some(PyValue::Bool(false))
    });
    assert_granted(&r.svc.handoff_stop(&reason("update")), "放行後再交接");
    let at_reply = dev.tx_len();
    let late = inject_background_tx(&r, b"late\n", 3);
    assert_eq!(confirmed(&late), 0, "交接成功回覆後背景 TX 被 fence 拒絕");
    thread::sleep(Duration::from_millis(100));
    assert_eq!(dev.tx_len(), at_reply, "交接成功回覆後零 TX");
}

/// COM1 背景 TX 讓交接的 TX fence 逾時；COM0 的自動重探成功結果在暫時凍結中抵達，撤銷後仍須回填 READY。
#[test]
fn auto_reprobe_ready_result_survives_failed_handoff_tx_fence() {
    let yaml = format!(
        "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 1.0\n  reprobe:\n    platform: shell\n    prompt_regex: '(?m)^root@ready:.*# '\n    ready_probe: 'echo __HANDOFF__${{nonce}}'\n    timeout_s: 1.0\ntargets:\n  - {{com: COM1, profile: t, device_by_id: {BY_ID_B}}}\n  - {{com: COM0, profile: reprobe, device_by_id: {BY_ID_A}}}\n"
    );
    // 時鐘從 1 s 起跑：session 以 `last_rx_mono == 0` 表示「從未收過 RX」，從 0 起跑時初次 probe 的 RX 也記成 0，
    // 自動重探會不等靜默就立刻起跑，下方的暫停點便攔到那一次（正式環境的單調時鐘不會是 0）。
    let clock = FakeClock::new();
    clock.advance(Duration::from_secs(1));
    let spec = RigSpec {
        yaml,
        devices: vec![
            (BY_ID_B.into(), REAL_B.into()),
            (BY_ID_A.into(), REAL_A.into()),
        ],
        explicit_target_count: 2,
        allowlist: None,
        wait_ready: vec!["COM1".into()],
    };
    let r = ServiceRig::build_with_clock(spec, clock);
    r.wait_state("COM0", "ATTACHED");
    wait_for("COM0 初始 nonce probe 失敗", LONG, || {
        r.session("COM0").is_some_and(|session| {
            s(&session, "last_error") == Some("PROMPT_UNAVAILABLE")
        })
    });

    let com0 = r.device(REAL_A).clone();
    com0.on_tx_match("^$", Box::new(|_| b"root@ready:/# ".to_vec()));
    let (nonce_tx, nonce_rx) = crossbeam_channel::bounded::<Vec<u8>>(1);
    com0.on_tx_match(
        r"__HANDOFF__[0-9a-f]+",
        Box::new(move |line: &[u8]| {
            let _ = nonce_tx.send(line.to_vec());
            Vec::new()
        }),
    );

    // 讓自動重探先進入 nonce 等待，避免凍結後才由 tick 啟動；這裡只推 FakeClock。
    let (login_entered, login_resume) = r
        .mgr
        .pause_next_login_finished_for_test("COM0")
        .expect("COM0 actor");
    r.clock.advance(Duration::from_secs(3));
    let command = nonce_rx
        .recv_timeout(LONG)
        .expect("COM0 自動重探應送出 nonce probe");
    let command = String::from_utf8_lossy(&command);
    let nonce = command
        .split("__HANDOFF__")
        .nth(1)
        .unwrap_or_default()
        .chars()
        .take_while(|c| c.is_ascii_hexdigit())
        .collect::<String>();
    assert!(!nonce.is_empty(), "nonce command: {command:?}");

    let com1 = r.device(REAL_B).clone();
    com1.script_write(vec![FakeWriteStep::PauseInsideSubmit]);
    let tx_report = inject_background_tx_on(&r, "COM1", b"probe\n", 1);
    assert!(com1.wait_paused(SHORT), "COM1 TX 未進入 fence");

    // 以較長的 test-fakes fence 等待保留確定性窗口；產品預設仍是 50 ms。
    r.svc
        .set_handoff_tx_fence_timeout_for_test(Duration::from_millis(800));
    let svc = r.svc.clone();
    let handoff = thread::spawn(move || svc.handoff_stop(&reason("update")));
    let deadline = Instant::now() + SHORT;
    while !r.svc.admission().frozen() {
        if handoff.is_finished() {
            let result = handoff.join().expect("提前結束的 handoff_stop");
            panic!("handoff 在凍結 admission 前拒絕：{}", wire(&result));
        }
        assert!(Instant::now() < deadline, "handoff admission 凍結逾時");
        thread::sleep(Duration::from_millis(1));
    }

    // LoginFinished 在 actor dispatch 暫停點等候；此時 handoff 的 admission 凍結已成立。
    com0.push_rx(format!("__HANDOFF__{nonce}\r\nroot@ready:/# ").as_bytes());
    login_entered
        .recv_timeout(SHORT)
        .expect("成功的自動重探結果應抵達 actor");
    login_resume.send(()).expect("交接窗口內放行 LoginFinished");
    let during_freeze = r.session("COM0").expect("凍結期間 session query");
    assert_eq!(s(&during_freeze, "state"), Some("ATTACHED"));

    let handoff = handoff.join().expect("handoff_stop thread");
    release_inflight(&com1, true);
    assert_eq!(confirmed(&tx_report), b"probe\n".len());
    let rows = assert_refused(&handoff, "SESSION_BUSY", "COM1 TX fence 未收斂");
    assert!(ops(row_for(&rows, "COM1")).contains(&"tx.in_flight".to_string()));
    assert!(!r.svc.admission().frozen(), "交接失敗須撤銷暫時凍結");

    // 真實手動交接結果已拒絕，FakeClock tick 應回填凍結期間成功的 probe。
    r.clock.advance(Duration::from_secs(1));
    wait_for("交接撤銷後 COM0 probe 回填 READY", SHORT, || {
        state_of(&r, "COM0").as_deref() == Some("READY")
    });
}

/// shutdown 凍結（admission `freeze()`、stopping gate、bridge fence frozen）已建立時，交接遇 TX fence 未收斂：
/// 回滾只能保留 shutdown 凍結——admission 與 bridge 仍凍結、新的背景 TX 零寫出，原在途 TX 可完成；不得 thaw。
#[test]
fn handoff_rollback_preserves_shutdown_freeze() {
    // 在途段已交 OS（gate 外阻塞）：測試需在途期間取 fence 鎖建立 shutdown 的 bridge 凍結。
    let (r, inflight) = rig_with_inflight_background_tx(false);
    let dev = r.device(REAL_A).clone();
    r.svc.shutdown_freeze();
    r.mgr.begin_shutdown();
    let fence = r.mgr.fence_for_test("COM0").expect("COM0 fence");
    fence.with(|f| f.frozen = true);
    let busy = r.svc.handoff_stop(&reason("update"));
    let rows = assert_refused(&busy, "SESSION_BUSY", "shutdown 中 TX fence 未收斂");
    assert!(ops(row_for(&rows, "COM0")).contains(&"tx.in_flight".to_string()), "{}", wire(&busy));
    assert!(r.svc.admission().frozen(), "shutdown 凍結不得被交接回滾撤銷");
    assert!(fence.with(|f| f.frozen), "bridge 的 shutdown 凍結不得被撤銷");
    let sub = r.call("command.submit", r#"{"selector":"COM0","command":"echo x"}"#);
    assert!(flushed_frozen(&sub), "admission 仍凍結：{}", wire(&sub));
    release_inflight(&dev, false);
    assert_eq!(confirmed(&inflight), b"probe\n".len(), "原在途 TX 可完成");
    assert_eq!(dev.take_tx(), b"probe\n");
    let next = inject_background_tx(&r, b"z\n", 2);
    assert_eq!(confirmed(&next), 0, "bridge 仍拒絕新 TX");
    thread::sleep(Duration::from_millis(100));
    assert!(dev.take_tx().is_empty(), "bridge 仍拒絕新 TX");
}

/// flash rig：COM0 shell READY、COM1 passthrough MCU（ATTACHED，sync→ACK）；admission 已接到 coordinator。
fn flash_rig() -> ServiceRig {
    ServiceRig::with_flash(FlashSetup {
        yaml: format!(
            "{FLASH_TEMPLATES}targets:\n{}{}",
            flash_target_line("COM0", "t", BY_ID_A),
            flash_target_line("COM1", "m", BY_ID_B)
        ),
        devices: vec![
            (BY_ID_A.into(), REAL_A.into(), DevKind::Shell),
            (BY_ID_B.into(), REAL_B.into(), DevKind::Mcu),
        ],
        caps_flash: true,
        coord_clock: sw_pal::native().clock.clone(),
        wait_states: vec![("COM0".into(), "READY".into()), ("COM1".into(), "ATTACHED".into())],
    })
}

fn state_of(r: &ServiceRig, com: &str) -> Option<String> {
    r.session(com)
        .and_then(|s| s.get("state").and_then(PyValue::as_str).map(str::to_string))
}

fn probe_started(r: &ServiceRig) -> bool {
    r.flash_events().iter().any(|(_, kind)| *kind == "FlashSyncProbeStart")
}

fn finish_flash_rig(r: &ServiceRig) {
    let _ = r.stop_flash_endpoint();
    let _ = r.mgr.shutdown(Duration::from_secs(3));
}

/// `first == "handoff"` 的結果：交接成立 ⇒ probe 被拒、MCU 收到 0 bytes、session 從未 FLASHING。
fn assert_probe_refused(r: &ServiceRig, what: &str) {
    let flash = r.flash.as_ref().expect("flash rig");
    wait_for(&format!("{what}：端點已處理 flasher 寫入且 admission 拒絕"), SHORT, || {
        flash.coord.admission_refusals_for_test() >= 1
    });
    thread::sleep(Duration::from_millis(50));
    assert!(!probe_started(r), "{what}：凍結後不得開始 sync-probe：{:?}", r.flash_events());
    assert!(r.device(REAL_B).tx_since(0).is_empty(), "{what}：MCU 收到 0 bytes");
    assert_ne!(state_of(r, "COM1").as_deref(), Some("FLASHING"), "{what}");
    assert!(r.flasher_take().is_empty(), "{what}：端點保持沉默");
}

/// `first == "probe"` 的結果：probe 先 admit ⇒ 交接 `FLASHING_BUSY`、未凍結，flash 照常進行（FLASHING、ACK 回放）。
fn assert_flash_proceeds(r: &ServiceRig, resp: &PyDict, what: &str) {
    assert_refused(resp, "FLASHING_BUSY", what);
    assert!(!r.svc.admission().frozen(), "{what}：未凍結");
    wait_for(&format!("{what}：COM1 進入 FLASHING"), SHORT, || state_of(r, "COM1").as_deref() == Some("FLASHING"));
    let mut to_flasher = Vec::new();
    wait_for(&format!("{what}：ACK 回放給 flasher"), SHORT, || {
        to_flasher.extend(r.flasher_take());
        to_flasher.len() >= MCU_ACK.len()
    });
    assert_eq!(to_flasher, MCU_ACK, "{what}");
}

#[test]
fn handoff_flash_races_prepare_probe_first() {
    let r = flash_rig();
    r.flasher_write(MCU_SYNC);
    wait_for("sync-probe 已 admit 並開始", SHORT, || probe_started(&r));
    let resp = r.svc.handoff_stop(&reason("rollback"));
    assert_flash_proceeds(&r, &resp, "probe 先");
    finish_flash_rig(&r);
}

#[test]
fn handoff_flash_races_prepare_handoff_first() {
    let r = flash_rig();
    assert_granted(&r.svc.handoff_stop(&reason("rollback")), "交接先");
    r.flasher_write(MCU_SYNC);
    assert_probe_refused(&r, "交接先");
    finish_flash_rig(&r);
}

#[test]
fn handoff_flash_races_prepare() {
    const ROUNDS: usize = 200;
    let (mut granted, mut busy) = (0usize, 0usize);
    for round in 0..ROUNDS {
        let r = Arc::new(flash_rig());
        let barrier = Arc::new(Barrier::new(2));
        let (r1, b1) = (r.clone(), barrier.clone());
        let probe = thread::spawn(move || {
            b1.wait();
            r1.flasher_write(MCU_SYNC);
        });
        let (r2, b2) = (r.clone(), barrier.clone());
        let handoff = thread::spawn(move || {
            b2.wait();
            r2.svc.handoff_stop(&reason("rollback"))
        });
        probe.join().expect("probe thread");
        let resp = handoff.join().expect("handoff thread");
        let what = format!("第 {round} 輪");
        if resp.get("ok") == Some(&PyValue::Bool(true)) {
            assert_granted(&resp, &what);
            assert_probe_refused(&r, &what);
            granted += 1;
        } else {
            assert_flash_proceeds(&r, &resp, &what);
            busy += 1;
        }
        finish_flash_rig(&r);
    }
    assert_eq!(granted + busy, ROUNDS);
}

/// 四個 reason（update／rollback／revert／supervision_set）語意相同：file.push ticket → `SESSION_BUSY`；flash sync-probe
/// ticket → `FLASHING_BUSY`；全閒置 → 32 hex token 且凍結；除 token 外回應逐欄相同。
#[test]
fn handoff_reason_supervision_set_same_semantics() {
    let mut push_resps = Vec::new();
    let mut flash_resps = Vec::new();
    let mut idle_resps = Vec::new();
    for why in ["update", "rollback", "revert", "supervision_set"] {
        // file.push ticket
        let r = Arc::new(ServiceRig::ready_shell());
        let shell = XferShell::install(r.device(REAL_A), "root@t:/# ", true);
        let tmp = Tmp::new("reason");
        let data = payload(600);
        let local = tmp.write("src.bin", &data);
        let rig = r.clone();
        let params = push_params(&local, "/tmp/reason.bin");
        let push = thread::spawn(move || rig.call("file.push", &params));
        shell.wait_held();
        let resp = r.svc.handoff_stop(&reason(why));
        let rows = assert_refused(&resp, "SESSION_BUSY", why);
        assert!(ops(row_for(&rows, "COM0")).contains(&"file.push".to_string()), "{why}：{}", wire(&resp));
        assert!(!r.svc.admission().frozen(), "{why}：未凍結");
        shell.release();
        let done = push.join().expect("push");
        assert_eq!(done.get("ok"), Some(&PyValue::Bool(true)), "{why}：{}", wire(&done));
        assert_eq!(s(&done, "md5"), Some(t::md5_hex(&data).as_str()), "{why}");
        assert_eq!(shell.file("/tmp/reason.bin"), Some(data), "{why}：DUT 端內容相符");
        push_resps.push(wire(&resp));

        // flash sync-probe ticket
        let f = flash_rig();
        f.flasher_write(MCU_SYNC);
        // 等 COM1 進入 FLASHING 再交接，使四個 reason 的 busy 列（state）可逐欄比較。
        wait_for(&format!("{why}：COM1 FLASHING"), SHORT, || state_of(&f, "COM1").as_deref() == Some("FLASHING"));
        let resp = f.svc.handoff_stop(&reason(why));
        assert_flash_proceeds(&f, &resp, why);
        flash_resps.push(wire(&resp));
        finish_flash_rig(&f);

        // 全閒置
        let r = ServiceRig::ready_shell();
        let mut resp = r.svc.handoff_stop(&reason(why));
        assert_granted(&resp, why);
        assert!(r.svc.admission().frozen(), "{why}：閒置交接凍結");
        resp.0.shift_remove("handoff_token");
        idle_resps.push(wire(&resp));
    }
    for set in [&push_resps, &flash_resps, &idle_resps] {
        assert!(set.windows(2).all(|w| w[0] == w[1]), "四個 reason 的回應須逐欄相同：{set:?}");
    }
}

// ---------------------------------------------------------------------------
// daemon 層（in-process，FakeSerial＋原生時鐘）
// ---------------------------------------------------------------------------

const BY_ID: &str = "usb-SER-A-if00";
const REAL: &str = "/dev/pts/10";

fn device(by_id: &str, real_path: &str) -> (String, DeviceInfo) {
    (
        by_id.to_string(),
        DeviceInfo {
            usb: None,
            by_id: by_id.to_string(),
            real_path: real_path.to_string(),
            aliases: Vec::new(),
        },
    )
}

fn rpc_dict(socket: &Path, method: &str, params: &str) -> PyDict {
    let line = format!(r#"{{"id":9,"method":"{method}","params":{params}}}"#);
    let text = rpc_once(socket, &line);
    match pyjson::loads(text.trim_end()).unwrap_or_else(|e| panic!("{method} 回應非 JSON：{text:?}：{e:?}")) {
        PyValue::Dict(mut d) => {
            assert_eq!(d.get("id"), Some(&PyValue::from(9i64)), "framing 回應帶原 id：{text}");
            d.0.shift_remove("id");
            d
        }
        other => panic!("{method} 回應非 object：{other:?}"),
    }
}

fn wait_ready(socket: &Path) {
    wait_for("COM0 READY", LONG, || get_state(socket, "COM0")["state"] == "READY");
}

/// in-process daemon（READY shell 目標 COM0，FakeSerial）；`client` 在 daemon 執行期間運行，結束（含 panic）後若 daemon
/// 仍在服務則送 `daemon.stop`，避免測試卡住。回傳（exit code、trace、client 結果）。
fn run_daemon<T: Send + 'static>(
    client: impl FnOnce(PathBuf, FakeDevice, Arc<Mutex<Vec<TraceEvent>>>) -> T + Send + 'static,
) -> (i32, Vec<TraceEvent>, std::thread::Result<T>, Instant) {
    let env = isolated_env();
    let (platform, h) = in_process_platform_with_handles(&env.vars, vec![device(BY_ID, REAL)], Fixture::ReadyShell);
    let dev = h.devices[0].clone();
    let sink: Arc<Mutex<Vec<TraceEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let hooks = {
        let sink = sink.clone();
        DaemonHooks {
            trace: Some(Box::new(move |ev| sink.lock().unwrap().push(ev))),
            ..DaemonHooks::default()
        }
    };
    let socket = env.socket.clone();
    let client_thread = {
        let (socket, sink) = (socket.clone(), sink.clone());
        spawn_stop_guarded_client(socket.clone(), move || {
            wait_socket(&socket, LONG);
            let out = catch_unwind(AssertUnwindSafe(|| client(socket.clone(), dev, sink)));
            if out.is_err() {
                // client 失敗：確保 daemon 結束（STOP 送不到時 daemon 已在停止）。
                let _ = std::panic::catch_unwind(|| rpc_once(&socket, STOP));
            }
            out
        })
    };
    let code = run_with_hooks(vec!["serialwrapd".to_string()], platform, hooks);
    let exited = Instant::now();
    let out = client_thread.join().unwrap_or_else(Err);
    let trace = sink.lock().unwrap().clone();
    (code, trace, out, exited)
}

fn shutdown_steps(trace: &[TraceEvent]) -> Vec<&'static str> {
    trace.iter().filter_map(TraceEvent::shutdown_step).collect()
}

/// 預檢（session.list 閒置）後才開始的 file.push：交接回 `SESSION_BUSY{ops:["file.push"]}`，停止序未開始、push 未被中止；
/// 放行後 push ok 且 DUT 收到完整檔案；再交接 → `ok/stopping/token`、回應無 `version`；排空窗口內 file.push 回
/// `FLUSHED_BY_SHUTDOWN`／`handoff_frozen`、`health.ping` 仍 ok；窗口結束後才進停止序，`SessionsDrained{flushed:[],stalled:[]}`、
/// exit 0（Python `test_handoff_file_push_after_last_probe`＋`test_handoff_drain_window_flushes_mutating_answers_ping_and_exits_bounded`）。
#[test]
fn handoff_file_push_after_last_probe() {
    let tmp = Arc::new(Tmp::new("daemon-push"));
    let data = payload(900);
    let local = tmp.write("src.bin", &data);
    let data_c = data.clone();
    let (code, trace, out, exited) = run_daemon(move |socket, dev, sink| {
        wait_ready(&socket);
        let shell = XferShell::install(&dev, "root@t:/# ", true);
        let list = rpc_dict(&socket, "session.list", "{}");
        assert!(wire(&list).contains("\"foreground_busy\":false"), "預檢閒置：{}", wire(&list));
        let (s2, params) = (socket.clone(), push_params(&local, "/tmp/daemon.bin"));
        let push = thread::spawn(move || rpc_dict(&s2, "file.push", &params));
        shell.wait_held();
        let busy = rpc_dict(&socket, "daemon.handoff_stop", r#"{"reason":"update"}"#);
        let rows = assert_refused(&busy, "SESSION_BUSY", "daemon：push 進行中");
        assert_eq!(rows.len(), 1, "{}", wire(&busy));
        assert_eq!(s(&rows[0], "com"), Some("COM0"));
        assert_eq!(ops(&rows[0]), ["file.push"]);
        assert!(shutdown_steps(&sink.lock().unwrap()).is_empty(), "交接被拒：停止序不得開始");
        thread::sleep(HANDOFF_DRAIN_GRACE + Duration::from_millis(500));
        assert_eq!(rpc_dict(&socket, "health.ping", "{}").get("ok"), Some(&PyValue::Bool(true)), "被拒的交接不停止 daemon");
        assert!(shutdown_steps(&sink.lock().unwrap()).is_empty());
        shell.release();
        let done = push.join().expect("push thread");
        assert_eq!(done.get("ok"), Some(&PyValue::Bool(true)), "{}", wire(&done));
        assert_eq!(shell.file("/tmp/daemon.bin"), Some(data_c), "DUT 收到完整 payload");
        let granted = rpc_dict(&socket, "daemon.handoff_stop", r#"{"reason":"update"}"#);
        assert_granted(&granted, "daemon：push 完成後交接");
        let replied = Instant::now();
        let tx_at_reply = dev.tx_len();
        let flushed = rpc_dict(&socket, "file.push", &push_params("/nonexistent/a.bin", "/tmp/a.bin"));
        assert!(flushed_frozen(&flushed), "排空窗口內有副作用請求：{}", wire(&flushed));
        assert_eq!(rpc_dict(&socket, "health.ping", "{}").get("ok"), Some(&PyValue::Bool(true)), "窗口內 ping 仍可回應");
        assert!(
            shutdown_steps(&sink.lock().unwrap()).is_empty(),
            "排空窗口內停止序尚未開始：{:?}",
            sink.lock().unwrap()
        );
        assert_eq!(dev.tx_len(), tx_at_reply, "交接成功回覆後零 TX");
        (replied, tx_at_reply, dev)
    });
    let (replied, tx_at_reply, dev) = out.expect("client 斷言");
    let took = exited.saturating_duration_since(replied);
    assert_eq!(code, 0, "交接成立的停止為有序停止：{trace:?}");
    assert!(took + Duration::from_millis(500) >= HANDOFF_DRAIN_GRACE, "窗口結束前不得結束（{took:?}）");
    assert!(took <= HANDOFF_DRAIN_GRACE + STOP_CAP, "停止有界：{took:?}");
    assert!(
        trace.contains(&TraceEvent::SessionsDrained { flushed: vec![], stalled: vec![] }),
        "{trace:?}"
    );
    assert_eq!(shutdown_steps(&trace).first(), Some(&"server.stop_accept"), "{trace:?}");
    assert_eq!(dev.tx_len(), tx_at_reply, "停止序（drain）期間同樣零 TX");
}

/// 閒置交接成立：framing 層回應無 `version`、窗口內 `session.recover` 與 `command.submit` 回 `handoff_frozen`；
/// DeviceWatcher 重探與 console 行零 TX；停止序在窗口後才開始、exit 0（Python `test_handoff_ok_then_sc11_stop_order`）。
#[test]
fn handoff_ok_then_sc11_stop_order() {
    let (code, trace, out, exited) = run_daemon(move |socket, dev, sink| {
        wait_ready(&socket);
        let granted = rpc_dict(&socket, "daemon.handoff_stop", r#"{"reason":"update"}"#);
        assert_granted(&granted, "閒置");
        let replied = Instant::now();
        let tx = dev.tx_len();
        for (method, params) in [
            ("command.submit", r#"{"selector":"COM0","command":"echo 1"}"#),
            ("session.recover", r#"{"selector":"COM0"}"#),
            ("device.release", r#"{"selector":"COM0"}"#),
        ] {
            let r = rpc_dict(&socket, method, params);
            assert!(flushed_frozen(&r), "{method}：{}", wire(&r));
        }
        thread::sleep(Duration::from_millis(1_500));
        assert!(shutdown_steps(&sink.lock().unwrap()).is_empty(), "窗口內停止序未開始");
        assert_eq!(dev.tx_len(), tx, "窗口內零 TX");
        replied
    });
    let replied = out.expect("client 斷言");
    let took = exited.saturating_duration_since(replied);
    assert_eq!(code, 0, "{trace:?}");
    assert!(took + Duration::from_millis(500) >= HANDOFF_DRAIN_GRACE, "窗口結束前不得結束：{took:?}");
    assert!(took <= HANDOFF_DRAIN_GRACE + STOP_CAP, "停止有界：{took:?}");
    assert!(trace.contains(&TraceEvent::SessionsDrained { flushed: vec![], stalled: vec![] }), "{trace:?}");
}

/// force recover 的最後輪詢與一般 daemon.stop 交錯時，handler 收尾並讓 daemon exit 0。
/// 0.5.1 起（BC-06，rulings/v051.md「i297 驗收重跑：handoff_stop force recover 期望」）：裝置拔除後 session 已是 DETACHED、
/// 仍在輪詢的 force recover 等待者，於 Shutdown Phase 1 以 FLUSHED_BY_SHUTDOWN 立即回覆，不再等到自身逾時回 FORCE_RECOVER_TIMEOUT。
#[test]
fn shutdown_during_force_recover_poll_finishes_handler_and_exits_zero() {
    let env = isolated_env();
    let (platform, handles) = in_process_platform_with_handles(
        &env.vars,
        vec![device(BY_ID, REAL)],
        Fixture::ReadyShell,
    );
    let dev = handles.devices[0].clone();
    let script = handles.script.clone();
    let manager_slot = Arc::new(Mutex::new(None));
    let manager_hook = manager_slot.clone();
    let trace: Arc<Mutex<Vec<TraceEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let trace_hook = trace.clone();
    let hooks = DaemonHooks {
        on_manager: Some(Box::new(move |manager| {
            *manager_hook.lock().unwrap() = Some(manager.clone());
        })),
        trace: Some(Box::new(move |event| trace_hook.lock().unwrap().push(event))),
        ..DaemonHooks::default()
    };
    let socket = env.socket.clone();
    let client = spawn_stop_guarded_client(socket.clone(), move || {
        wait_socket(&socket, LONG);
        wait_ready(&socket);
        // READY 的 force recover 依 Python 先送 CTRL_C／CTRL_D；此測試要覆蓋 ATTACHED 的直接 clear＋輪詢路徑。
        // 無回應命令逾時會依實際恢復流程轉為 ATTACHED，避免把兩種不同終態混在同一案例。
        let setup = submit(&socket, "COM0", "t14-force-recover-poll-setup");
        assert_eq!(setup["ok"], PyValue::Bool(true), "建立 ATTACHED 前置狀態：{setup:?}");
        wait_for("force recover 前置命令轉為 ATTACHED", LONG, || {
            get_state(&socket, "COM0")["state"] == "ATTACHED"
        });
        dev.pause_next_close();
        let recover_socket = socket.clone();
        let recover = thread::spawn(move || {
            rpc_once(
                &recover_socket,
                r#"{"id":11,"method":"session.recover","params":{"selector":"COM0","force":true,"timeout_s":2.0}}"#,
            )
        });

        assert!(dev.wait_paused(SHORT), "force recover Clear drain 應停在 fake close");
        script.lock().unwrap().as_ref().expect("裝置來源已建立").set(Vec::new());
        let deadline = Instant::now() + SHORT;
        let manager = loop {
            if let Some(manager) = manager_slot.lock().unwrap().clone() {
                break manager;
            }
            assert!(Instant::now() < deadline, "manager hook 尚未就緒");
            thread::sleep(Duration::from_millis(5));
        };
        manager.update_devices(&[]);
        dev.release_pause();
        wait_for("force recover clear 後 DETACHED", LONG, || {
            get_state(&socket, "COM0")["state"] == "DETACHED"
        });

        // ForceRecoverPoll 每秒一次；於第 9、10 次輪詢前後進入一般停止序。
        thread::sleep(Duration::from_millis(8_500));
        let stop = rpc_once(&socket, STOP);
        let recover = recover.join().expect("recover RPC thread");
        (stop, recover)
    });
    let code = run_with_hooks(vec!["serialwrapd".to_string()], platform, hooks);
    let (stop, recover) = client.join().expect("daemon client thread");

    assert!(!stop.is_empty(), "daemon.stop 應收到 RPC 回覆");
    assert!(recover.contains("\"error_code\":\"FLUSHED_BY_SHUTDOWN\""), "force recover 終態（BC-06 停機沖刷）：{recover}");
    assert_eq!(code, 0, "force recover handler 收斂後 daemon 應 exit 0：{:?}", trace.lock().unwrap());
}

// ---------------------------------------------------------------------------
// 行程層：交接後才啟動繼任者，任何時刻至多一個 daemon 持有 UART
// ---------------------------------------------------------------------------

/// 背景連續取樣 tty holder（10 ms）：回傳觀察到的最大同時持有數與曾出現過的 pid 序。
struct HolderSampler {
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<(usize, Vec<u32>)>>,
}

impl HolderSampler {
    fn start(path: PathBuf) -> HolderSampler {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = thread::spawn(move || {
            let mut max = 0usize;
            let mut seen: Vec<u32> = Vec::new();
            while !flag.load(Ordering::SeqCst) {
                let holders: Vec<u32> = path_holders(&path)
                    .into_iter()
                    .filter(|(_, comm)| comm.contains("serialwrapd"))
                    .map(|(pid, _)| pid)
                    .collect();
                max = max.max(holders.len());
                for pid in holders {
                    if !seen.contains(&pid) {
                        seen.push(pid);
                    }
                }
                thread::sleep(Duration::from_millis(10));
            }
            (max, seen)
        });
        HolderSampler { stop, handle: Some(handle) }
    }

    fn finish(mut self) -> (usize, Vec<u32>) {
        self.stop.store(true, Ordering::SeqCst);
        self.handle.take().expect("sampler").join().expect("sampler thread")
    }
}

impl Drop for HolderSampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// 舊 daemon 存活時繼任者實際競爭實例鎖並失敗；再由正式 setup update 交接並啟動繼任者。
/// 交接鏈與舊 PID 取自產品輸出，持有者取樣驗證全程沒有雙重持有。
#[cfg(all(test, unix))]
#[test]
fn handoff_then_successor_never_double_held() {
    let env = isolated_env_with_pty_target();
    let cli = handoff_cli::feature_cli_path();
    let (_bundle_dir, manifest) = handoff_cli::feature_bundle(&cli);
    let base_bundle = handoff_cli::old_bundle_dir();
    let install_root = env.root.join("install");
    handoff_cli::seed_install_from_old_bundle(&base_bundle, &install_root);
    let endpoint = handoff_cli::endpoint(&env.socket);
    std::fs::write(
        env.config_dir.join("config.yaml"),
        format!("supervision_mode: on-demand\nsocket_path: \"{endpoint}\"\n"),
    )
    .expect("寫入隔離 on-demand config");
    let vars = handoff_cli::isolated_cli_env(&env, &endpoint, &manifest, &install_root);
    let mut cleanup = handoff_cli::ProductDaemonCleanup::new(
        cli.clone(), vars.clone(), endpoint.clone(), install_root, &env.run_dir,
    );

    let sampler = HolderSampler::start(env.pty_slave.clone());
    let daemon_args = ["--socket", endpoint.as_str()];
    let mut old = DaemonProc::spawn(&env, &daemon_args);
    support::wait_ready(&env, "COM0");
    let old_pid = old.pid();
    let mut contender = DaemonProc::spawn(&env, &daemon_args);
    let contended = contender.wait(Duration::from_secs(5));
    assert!(!contended.success(), "舊 daemon 存活時繼任者不得取得實例鎖");
    assert!(
        contender.stderr().contains("DAEMON_ALREADY_RUNNING"),
        "繼任者必須實際遇到鎖衝突：{}",
        contender.stderr()
    );
    assert!(old.try_alive(), "競爭鎖時舊 daemon 仍存活");

    let update = handoff_cli::run_audited_cli(
        &cli,
        &vars,
        &["--socket", endpoint.as_str(), "setup", "--on-demand"],
        "handoff-successor",
        Duration::from_secs(180),
    );
    let report = handoff_cli::update_report(&update);
    let chain = handoff_cli::handoff_chain(&report);
    assert_eq!(chain.len(), 1, "產品 update 必須恰回報一筆交接鏈：{chain:?}");
    assert_eq!(
        chain[0].get("pid").and_then(PyValue::as_i64),
        Some(i64::from(old_pid)),
        "產品交接鏈 PID 必須是實際舊 daemon：{chain:?}"
    );
    assert_eq!(chain[0].get("relaunched"), Some(&PyValue::Bool(false)), "初次交接不得標記 relaunched：{chain:?}");
    let token = s(&chain[0], "token").unwrap_or_default();
    assert!(is_hex32(token), "產品交接鏈須含有效 32 hex token：{chain:?}");
    assert!(
        update.status.success() && report.get("ok") == Some(&PyValue::Bool(true)),
        "正式 setup update 必須成功：stdout={} stderr={}",
        String::from_utf8_lossy(&update.stdout),
        String::from_utf8_lossy(&update.stderr)
    );
    let start = handoff_cli::update_step(&report, "start_and_verify");
    let Some(PyValue::Dict(start_detail)) = start.get("detail") else {
        panic!("start_and_verify 缺 detail：{start:?}");
    };
    assert_eq!(start_detail.get("started"), Some(&PyValue::Bool(true)), "繼任者必須由產品 update 啟動：{start_detail:?}");

    let status = old.wait(HANDOFF_DRAIN_GRACE + STOP_CAP + Duration::from_secs(2));
    assert_eq!(status.code(), Some(0), "交接後有序停止：{}", old.stderr());
    assert!(path_holders(&env.pty_slave).iter().all(|(pid, _)| *pid != old_pid), "舊 daemon 已釋放 UART");
    support::wait_ready(&env, "COM0");
    let new_status = handoff_cli::run_cli(
        &cli,
        &vars,
        &["--socket", endpoint.as_str(), "daemon", "status"],
        Duration::from_secs(15),
    );
    assert!(new_status.status.success(), "產品繼任者 daemon.status 必須成功：{}{}", String::from_utf8_lossy(&new_status.stdout), String::from_utf8_lossy(&new_status.stderr));
    let new_pid = handoff_cli::daemon_pid(&new_status).expect("產品 daemon.status 必須回報繼任者 PID");
    assert_ne!(new_pid, old_pid, "繼任者 PID 必須不同於舊 daemon");
    let holders = path_holders(&env.pty_slave)
        .into_iter()
        .filter(|(_, comm)| comm.contains("serialwrapd"))
        .map(|(pid, _)| pid)
        .collect::<Vec<_>>();
    assert_eq!(holders, vec![new_pid], "UART holder 必須是產品回報的繼任者：{holders:?}");
    let (max, seen) = sampler.finish();
    assert!(max <= 1, "任一時刻至多一個 daemon 持有 UART：max={max} seen={seen:?}");
    assert_eq!(seen, vec![old_pid, new_pid], "持有者依序恰為舊 → 新：{seen:?}");
    cleanup.stop(new_pid);
    assert!(path_holders(&env.pty_slave).is_empty(), "隔離繼任者清理後 UART 不得有 holder");
}

#[test]
fn handoff_artifact_dir_uses_cargo_target_tmpdir_with_relative_target_dir() {
    // 編譯期路徑在本平台是絕對路徑（Linux 原生建置）且執行期未覆寫時，必須沿用 Cargo 提供的目錄；
    // 交叉建置的 Windows 執行檔拿到 Linux 路徑時，必須改用執行期覆寫或本機暫存目錄，不得解析到磁碟根目錄。
    let compiled_tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    let runtime_tmp = std::env::var_os("CARGO_TARGET_TMPDIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let cargo_tmp = handoff_cli::cargo_target_tmpdir();
    let expected_base = match (&runtime_tmp, compiled_tmp.is_absolute()) {
        (Some(runtime), _) => runtime.clone(),
        (None, true) => compiled_tmp.clone(),
        (None, false) => std::env::temp_dir(),
    };
    assert_eq!(
        cargo_tmp, expected_base,
        "handoff 證據基底目錄選擇錯誤：編譯期={} 執行期={runtime_tmp:?}",
        compiled_tmp.display()
    );
    assert!(
        cargo_tmp.is_absolute(),
        "Cargo 提供的測試暫存目錄必須是絕對路徑：{}",
        cargo_tmp.display()
    );

    if std::env::var_os("SW_TEST_REQUIRE_RELATIVE_CARGO_TARGET_DIR").is_some() {
        let target_dir = std::env::var_os("CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .expect("相對 target 回歸需設定 CARGO_TARGET_DIR");
        assert!(
            target_dir.is_relative(),
            "相對 target 回歸須以相對 CARGO_TARGET_DIR 執行：{}",
            target_dir.display()
        );
        let expected_target = std::env::var_os("SW_TEST_EXPECTED_CARGO_TARGET_DIR")
            .map(PathBuf::from)
            .expect("相對 target 回歸需提供 Cargo 啟動目錄解析後的 target 絕對路徑");
        let resolved_target = expected_target
            .canonicalize()
            .expect("解析 Cargo 實際 target 目錄");
        assert_eq!(
            cargo_tmp, compiled_tmp,
            "相對 target 回歸必須使用 Cargo 編譯期提供的測試暫存目錄"
        );
        let resolved_tmp = cargo_tmp.canonicalize().expect("解析 Cargo 測試暫存目錄");
        assert!(
            resolved_tmp.starts_with(&resolved_target),
            "Cargo 測試暫存目錄必須位於實際 target 內：tmp={} target={}",
            resolved_tmp.display(),
            resolved_target.display()
        );
    }

    let expected = cargo_tmp.join("s2-par/gpz/i4/handoff-stop");
    let actual = handoff_cli::artifact_dir_path();
    assert_eq!(
        actual, expected,
        "handoff 證據目錄必須使用 Cargo 提供的絕對測試暫存目錄"
    );
    let created = handoff_cli::artifact_dir();
    assert_eq!(created, expected);
    assert!(created.is_dir(), "handoff 證據目錄必須建立於 Cargo target 下");
}

/// 正式建置忽略測試範圍變數；外部 daemon 仍須使 update 在安全檢查階段 fail-closed。
#[test]
fn default_cli_update_scope_cannot_bypass_foreign_daemon() {
    let feature_cli = handoff_cli::feature_cli_path();
    let default_cli = handoff_cli::no_fakes_cli_path();
    assert_ne!(feature_cli, default_cli, "正式 CLI 必須來自獨立的 no-fakes target");
    let (bundle_dir, manifest) = handoff_cli::feature_bundle(&feature_cli);
    let audit_run =
        std::env::var("SW_TEST_AUDIT_LABEL").unwrap_or_else(|_| "product".to_string());
    assert!(
        audit_run
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
        "SW_TEST_AUDIT_LABEL 只接受英數字與連字號"
    );

    for (label, explicit_socket) in [("explicit-socket", true), ("implicit-socket", false)] {
        let daemon_env = isolated_env();
        let socket_a = daemon_env.socket.clone();
        let endpoint_a = handoff_cli::endpoint(&socket_a);
        let daemon_args = if explicit_socket {
            vec!["--socket", endpoint_a.as_str()]
        } else {
            Vec::new()
        };
        let mut daemon = DaemonProc::spawn(&daemon_env, &daemon_args);
        support::wait_socket(&socket_a, Duration::from_secs(10));
        let ping = support::rpc_value(&socket_a, "health.ping", "{}");
        assert_eq!(ping["ok"], PyValue::Bool(true), "測試 daemon A 已可回 ping：{ping:?}");
        let daemon_pid = daemon.pid();

        let cli_env = isolated_env();
        let socket_b = cli_env.socket.clone();
        let endpoint_b = handoff_cli::endpoint(&socket_b);
        assert_ne!(socket_a, socket_b, "A、B 必須使用不同隔離 endpoint");
        assert!(
            !support::endpoint_is_serving(&socket_b),
            "CLI 的隔離 endpoint B 不得有 listener：{}",
            socket_b.display()
        );
        std::fs::write(
            cli_env.config_dir.join("config.yaml"),
            format!("supervision_mode: on-demand\nsocket_path: \"{endpoint_b}\"\n"),
        )
        .expect("寫入隔離 on-demand config");

        let install_root = cli_env.root.join("install");
        handoff_cli::seed_install(&bundle_dir, &install_root);
        let before = handoff_cli::install_snapshot(&install_root);
        let vars = handoff_cli::isolated_cli_env(&cli_env, &endpoint_b, &manifest, &install_root);
        let args = ["--socket", endpoint_b.as_str(), "setup", "--on-demand"];
        let audit_label = format!("{audit_run}-{label}");
        let output = handoff_cli::run_audited_cli(
            &default_cli,
            &vars,
            &args,
            &audit_label,
            Duration::from_secs(90),
        );

        assert!(daemon.try_alive(), "安全檢查後測試 daemon A 仍存活（pid={daemon_pid}）");
        let ping_after = support::rpc_value(&socket_a, "health.ping", "{}");
        assert_eq!(ping_after["ok"], PyValue::Bool(true), "測試 daemon A 仍可回 ping：{ping_after:?}");
        assert_eq!(
            handoff_cli::install_snapshot(&install_root),
            before,
            "CLI 在拒絕更新前不得變更隔離安裝入口或 current（{label}）"
        );

        let stdout = String::from_utf8_lossy(&output.stdout);
        let result = match pyjson::loads(stdout.trim()) {
            Ok(PyValue::Dict(result)) => result,
            other => panic!("正式 CLI stdout 須為 JSON object（{label}）：{other:?}\n{stdout}\n{}", String::from_utf8_lossy(&output.stderr)),
        };
        assert_eq!(output.status.code(), Some(2), "正式 CLI 必須拒絕更新（{label}）：{stdout}");
        assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)), "{label}：{stdout}");
        assert_eq!(result.get("error_code").and_then(PyValue::as_str), Some("DEVICE_STILL_HELD"), "{label}：{stdout}");
        assert_eq!(result.get("phase").and_then(PyValue::as_str), Some("update_safety_check"), "{label}：{stdout}");
        let has_test_daemon_pid = matches!(result.get("pids"), Some(PyValue::List(pids)) if pids.iter().any(|pid| pid.as_i64() == Some(i64::from(daemon_pid))));
        assert!(has_test_daemon_pid, "拒絕詳情須列出測試 daemon A 的 PID {daemon_pid}（{label}）：{stdout}");
    }
}


fn rpc_handoff(socket: &Path) -> PyDict {
    let text = rpc_once(socket, r#"{"id":3,"method":"daemon.handoff_stop","params":{"reason":"update"}}"#);
    match pyjson::loads(text.trim_end()) {
        Ok(PyValue::Dict(mut d)) => {
            d.0.shift_remove("id");
            d
        }
        other => panic!("handoff 回應：{other:?}"),
    }
}

/// 以外部行程對 tty 寫一行（`O_NOCTTY`，不讓測試行程取得控制終端）。
fn write_tty_line(path: &str, line: &str) {
    let status = std::process::Command::new("python3")
        .arg("-I")
        .arg("-c")
        .arg("import os,sys; fd=os.open(sys.argv[1], os.O_WRONLY|os.O_NOCTTY); os.write(fd, sys.argv[2].encode()); os.close(fd)")
        .arg(path)
        .arg(line)
        .status()
        .expect("執行 python3 寫 vtty");
    assert!(status.success(), "寫入 vtty 失敗：{path}");
}

/// SC-11 排空窗口的 L1.5 證據（真 daemon 行程＋PTY 假 DUT；owner-decisions-addenda `PENDING-EVID-S1X-HANDOFF-WINDOW-L15`
/// 的 Rust 承接）：交接成立後、窗口內以背景來源驅動 TX——DeviceWatcher（移除 by-id 連結一個輪詢週期後加回）與 console 行
/// （對 session 的 vtty 寫一行）——DUT 自交接回覆起至 daemon 結束零新增 bytes；窗口內 `health.ping` 仍回應、daemon 未退出，
/// 窗口結束後有序停止（exit 0）。
#[cfg(all(test, unix))]
#[test]
fn handoff_drain_window_background_triggers_zero_tx() {
    let mut env = isolated_env_with_pty_target();
    let mut d = DaemonProc::spawn(&env, &[]);
    support::wait_ready(&env, "COM0");
    let vtty = get_state(&env.socket, "COM0")["vtty"].as_str().unwrap_or_default().to_string();
    assert!(!vtty.is_empty(), "COM0 有 vtty");
    let link = env.by_id_dir.join(TARGET_BY_ID);
    let link_target = std::fs::read_link(&link).expect("by-id 連結");
    assert_granted(&rpc_handoff(&env.socket), "行程層閒置交接");
    let replied = Instant::now();
    let rx_at_reply = env.target_rx();
    // DeviceWatcher：移除連結一個輪詢週期（1.0 s）後加回。
    std::fs::remove_file(&link).expect("移除 by-id 連結");
    thread::sleep(Duration::from_millis(1_100));
    let relinked = std::process::Command::new("ln")
        .arg("-s")
        .arg(&link_target)
        .arg(&link)
        .status()
        .expect("執行 ln -s");
    assert!(relinked.success(), "加回 by-id 連結");
    // console 行。
    write_tty_line(&vtty, "echo HANDOFF_WINDOW_MARK\n");
    thread::sleep(Duration::from_millis(300));
    assert!(replied.elapsed() < HANDOFF_DRAIN_GRACE, "背景觸發須落在排空窗口內：{:?}", replied.elapsed());
    assert!(d.try_alive(), "窗口內 daemon 未退出");
    let pong = rpc_value(&env.socket, "health.ping", "{}");
    assert_eq!(pong["ok"], true, "窗口內 health.ping 仍回應：{pong:?}");
    let status = d.wait(HANDOFF_DRAIN_GRACE + STOP_CAP + Duration::from_secs(2));
    assert_eq!(status.code(), Some(0), "{}", d.stderr());
    assert!(replied.elapsed() + Duration::from_millis(500) >= HANDOFF_DRAIN_GRACE, "窗口結束前不得退出");
    let rx_after = env.target_rx();
    assert_eq!(
        String::from_utf8_lossy(&rx_after[rx_at_reply.len().min(rx_after.len())..]),
        "",
        "交接回覆起 DUT 零新增 bytes（重探、re-attach 與 console 行皆零 TX）"
    );
    assert_eq!(rx_after.len(), rx_at_reply.len());
}
