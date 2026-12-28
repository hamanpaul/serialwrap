//! 計畫 C1（Q6）：一次 `session.list`／`health.status` 請求最多掃一次 `/proc`，所有 session 共用同一份結果。
//!
//! 計數以替身取得（不以耗時判定）：
//! - `FakeConsoleFactory::held_calls`：`held_slave_paths` 的呼叫次數；原生版每次呼叫都是一次全機 `/proc/*/fd` 掃描。
//! - `FakeProcScan::instances_calls`：`serialwrapd_instances` 的呼叫次數；原生版每次都列舉整個 `/proc`。
//! - `FakeProcScan::multi_open_calls`：`multi_open_tty_holders` 的呼叫次數；原生版每次都先重新列舉 serialwrapd。
//!
//! 假時鐘在量測期間不前進，hub 的 3 s 掃描不會落在量測窗口內；計數差只來自該次 RPC。
#![cfg(feature = "test-fakes")]
mod support;

use support::{RigSpec, ServiceRig};
use sw_proto::pyjson::{dumps, PyDict, PyValue, RPC_WIRE};

const TEMPLATES: &str =
    "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\n";

/// `n` 個 shell target（COM0…），全部等到 READY；console 走 PTY 替身（每個 session 有 hub）。
/// console 替身共用一個全域喚醒計數，每個 session 有一個 hub 執行緒：多個測試同時開滿 session 時互相叫醒，
/// 在慢的機器（覆蓋率插樁）上一直等不到靜止。開多個 session 的測試輪流執行。
fn many_sessions_turn() -> std::sync::MutexGuard<'static, ()> {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}

fn rig(n: usize) -> ServiceRig {
    let mut yaml = format!("{TEMPLATES}targets:\n");
    let mut devices = Vec::new();
    let mut wait_ready = Vec::new();
    for i in 0..n {
        let by_id = format!("/s/by-id/usb-C1-{i}");
        yaml.push_str(&format!("  - {{com: COM{i}, profile: t, device_by_id: {by_id}}}\n"));
        devices.push((by_id, format!("/fake/tty-C1-{i}")));
        wait_ready.push(format!("COM{i}"));
    }
    let r = ServiceRig::build_with_pty_console(RigSpec {
        yaml,
        devices,
        explicit_target_count: n,
        allowlist: None,
        wait_ready,
    });
    r.settle();
    r
}

fn held_calls(r: &ServiceRig) -> u64 {
    r.console.as_ref().expect("PTY console 替身").fake.held_calls()
}

fn sessions(out: &PyDict) -> Vec<PyDict> {
    match out.get("sessions") {
        Some(PyValue::List(rows)) => rows
            .iter()
            .map(|row| match row {
                PyValue::Dict(d) => d.clone(),
                other => panic!("session 列不是 dict：{other:?}"),
            })
            .collect(),
        other => panic!("sessions 欄位：{other:?}"),
    }
}

fn j(d: &PyDict) -> String {
    dumps(&PyValue::Dict(d.clone()), &RPC_WIRE)
}

/// Q6：1、4、8 個 session 的 `session.list` 掃描 `/proc` 都 ≤1 次；送給每個 session 的快照時間點一致。
#[test]
fn q6_session_list_scans_proc_at_most_once_and_shares_snapshot() {
    let _turn = many_sessions_turn();
    // 先量完三種規模再判定，失敗訊息同時列出 1／4／8 的實際次數。
    let mut counts = Vec::new();
    for n in [1usize, 4, 8] {
        let r = rig(n);
        let _ = r.mgr.take_rpc_console_scans_for_test();
        let before = held_calls(&r);
        let out = r.call("session.list", "{}");
        let scans = held_calls(&r) - before;
        assert_eq!(out.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&out));
        assert_eq!(sessions(&out).len(), n, "{}", j(&out));
        let sent = r.mgr.take_rpc_console_scans_for_test();
        assert_eq!(sent.len(), n, "每個 session 都要先收到 ConsoleScan 再查狀態：{sent:?}");
        let first = sent[0].1;
        assert!(
            sent.iter().all(|(_, taken_at)| *taken_at == first),
            "{n} 個 session 收到的掃描時間點不一致：{sent:?}"
        );
        counts.push((n, scans));
    }
    assert!(
        counts.iter().all(|(_, scans)| *scans <= 1),
        "session.list 掃描 /proc 次數（session 數, 次數）：{counts:?}；上限 1"
    );
}

/// Q6：共用快照不改變回應——`session.list` 每列與逐一 `session.get_state` 的 session 欄位逐欄相同。
#[test]
fn q6_session_list_rows_match_get_state_field_by_field() {
    let r = rig(4);
    let out = r.call("session.list", "{}");
    for row in sessions(&out) {
        let com = row.get("com").and_then(PyValue::as_str).expect("com").to_string();
        let single = r.session(&com).expect("get_state");
        assert_eq!(j(&row), j(&single), "{com} 的 session.list 列與 session.get_state 不同");
    }
}

/// Q6：1、4、8 個 session 的 `health.status` 掃描 console 持有者 ≤1 次、列舉 serialwrapd ≤1 次，且不再對每個 tty
/// 呼叫會重新列舉 `/proc` 的 `multi_open_tty_holders`（health 不隨 tty 數成長）。
#[test]
fn q6_health_status_scans_proc_once_regardless_of_session_count() {
    let _turn = many_sessions_turn();
    // （session 數, console 持有者掃描, serialwrapd 列舉, 重新列舉的 multi_open_tty_holders）
    let mut counts = Vec::new();
    for n in [1usize, 4, 8] {
        let r = rig(n);
        let (held0, inst0, multi0) = (held_calls(&r), r.procs.instances_calls(), r.procs.multi_open_calls());
        let out = r.call("health.status", "{}");
        assert_eq!(out.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&out));
        counts.push((
            n,
            held_calls(&r) - held0,
            r.procs.instances_calls() - inst0,
            r.procs.multi_open_calls() - multi0,
        ));
    }
    assert!(
        counts.iter().all(|&(_, held, inst, multi)| held <= 1 && inst <= 1 && multi == 0),
        "health.status 的掃描次數（session 數, console 持有者≤1, serialwrapd 列舉≤1, 重新列舉 multi_open=0）：{counts:?}"
    );
    // 編排者 12-26 裁決（Q6 health）：每次請求的持有者掃描最多一次、serialwrapd 列舉最多一次，兩者都不隨 session 數
    // 增加——1、4、8 個 session 的各項次數必須完全相同。
    let first = (counts[0].1, counts[0].2, counts[0].3);
    assert!(
        counts.iter().all(|&(_, held, inst, multi)| (held, inst, multi) == first),
        "health.status 的掃描次數隨 session 數改變（session 數, 持有者掃描, serialwrapd 列舉, multi_open）：{counts:?}"
    );
}

/// C8：已知 daemon 的 fd 也只掃一次；每次 RPC 重取，不沿用上一個請求的結果。
#[test]
fn c8_health_status_scans_daemon_fds_once_per_request() {
    let _turn = many_sessions_turn();
    let mut counts = Vec::new();
    for n in [0usize, 1, 4, 8] {
        let r = rig(n);
        for _ in 0..2 {
            let before = r.procs.multi_open_fd_scans();
            let out = r.call("health.status", "{}");
            assert_eq!(out.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&out));
            counts.push((n, r.procs.multi_open_fd_scans() - before));
        }
    }
    eprintln!("C8 fd 掃描（session 數, 次數）：{counts:?}");
    assert!(counts.iter().all(|(_, scans)| *scans == 1), "{counts:?}");
}

/// Q6（審查 V053-ecf0850-4）：沒有任何 session（開機中、全部移除）時 `session.list` 不掃描 `/proc`——同 0.5.2，
/// 沒有 actor 的 session 不取快照。
#[test]
fn q6_session_list_without_sessions_does_not_scan() {
    let r = rig(0);
    let before = held_calls(&r);
    let out = r.call("session.list", "{}");
    assert_eq!(out.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&out));
    assert!(sessions(&out).is_empty(), "{}", j(&out));
    assert_eq!(held_calls(&r) - before, 0, "沒有 session 時 session.list 不得掃描 /proc");
}
