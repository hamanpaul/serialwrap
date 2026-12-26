//! issue 419：`command.submit mode=interactive` 遇既有 lease（裁決 v053「issue 419」表 B1～B10），以及併入的兩個
//! 既有缺陷（取消後各種收尾都要清除命令登錄表的在途指標；op 執行緒 panic 的隔離）。
//!
//! 全部經真 `Service::rpc` 與真 `SessionManager` actor；時鐘是只由測試推進的 FakeClock，`wait_until` 的 10 秒實時
//! 上限只是安全網。判定一律等明確事件（命令紀錄結案、session 狀態、UART 位元組、計數）。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use support::{rx_baseline, wait_reply_published, wait_until, ServiceRig, BY_ID_A, REAL_A, REAL_B};
use sw_core::uart_bridge::RxShared;
use sw_pal::fakes::console::FakeConsoleRef;
use sw_pal::fakes::FakeDevice;
use sw_pal::traits::DeviceInfo;
use sw_proto::constants::CMD_PENDING_MAX;
use sw_proto::pyjson::{dumps, PyDict, PyValue, RPC_WIRE};

// ───────────────────────────── 共用 ─────────────────────────────

fn j(d: &PyDict) -> String {
    dumps(&PyValue::Dict(d.clone()), &RPC_WIRE)
}

fn text(d: &PyDict, k: &str) -> String {
    d.get(k).and_then(PyValue::as_str).unwrap_or("").to_string()
}

fn record(r: &ServiceRig, id: &str) -> PyDict {
    match r
        .call("command.get", &format!(r#"{{"cmd_id":"{id}"}}"#))
        .get("command")
    {
        Some(PyValue::Dict(d)) => d.clone(),
        other => panic!("command.get {id}：{other:?}"),
    }
}

fn done(r: &ServiceRig, id: &str) -> bool {
    !matches!(record(r, id).get("done_at"), None | Some(PyValue::Null))
}

fn uart(dev: &FakeDevice, mark: usize) -> String {
    String::from_utf8_lossy(&dev.tx_since(mark)).into_owned()
}

fn session_field(r: &ServiceRig, k: &str) -> PyValue {
    r.session("COM0")
        .and_then(|s| s.get(k).cloned())
        .unwrap_or(PyValue::Null)
}

fn state(r: &ServiceRig, sel: &str) -> String {
    r.session(sel)
        .map(|s| text(&s, "state"))
        .unwrap_or_default()
}

fn open(r: &ServiceRig, owner: &str, timeout_s: f64) -> PyDict {
    r.call(
        "session.interactive_open",
        &format!(r#"{{"selector":"COM0","owner":"{owner}","timeout_s":{timeout_s}}}"#),
    )
}

fn open_ok(r: &ServiceRig, owner: &str, timeout_s: f64) -> String {
    let resp = open(r, owner, timeout_s);
    let id = text(&resp, "interactive_id");
    assert!(!id.is_empty(), "interactive_open {owner}：{}", j(&resp));
    id
}

/// 送出 `mode=interactive` 命令，回傳 cmd_id（受理即回，不等結案）。
fn submit_interactive(r: &ServiceRig, cmd: &str, source: &str) -> String {
    let resp = r.call(
        "command.submit",
        &format!(
            r#"{{"selector":"COM0","cmd":"{cmd}","mode":"interactive","source":"{source}","timeout_s":60}}"#
        ),
    );
    let id = text(&resp, "cmd_id");
    assert!(
        !id.is_empty(),
        "submit interactive {cmd}／{source}：{}",
        j(&resp)
    );
    id
}

/// 送出 `mode=interactive` 命令並等它結案。
fn interactive_done(r: &ServiceRig, cmd: &str, source: &str) -> PyDict {
    let id = submit_interactive(r, cmd, source);
    wait_until(&format!("interactive 命令 {cmd} 結案"), || done(r, &id));
    record(r, &id)
}

fn assert_busy(rec: &PyDict, holder: &str, what: &str) {
    assert_eq!(text(rec, "status"), "error", "{what}：{}", j(rec));
    assert_eq!(
        text(rec, "error_code"),
        "SESSION_INTERACTIVE_BUSY",
        "{what}：{}",
        j(rec)
    );
    assert_eq!(
        text(rec, "interactive_session_id"),
        holder,
        "{what}：應附既有 lease 的 id：{}",
        j(rec)
    );
}

fn send_ok(r: &ServiceRig, id: &str, data: &str) {
    let resp = r.call(
        "session.interactive_send",
        &format!(r#"{{"interactive_id":"{id}","data":"{data}","encoding":"plain"}}"#),
    );
    assert_eq!(
        resp.get("ok"),
        Some(&PyValue::Bool(true)),
        "interactive_send：{}",
        j(&resp)
    );
}

fn close_ok(r: &ServiceRig, id: &str) {
    let resp = r.call(
        "session.interactive_close",
        &format!(r#"{{"interactive_id":"{id}"}}"#),
    );
    assert_eq!(
        resp.get("ok"),
        Some(&PyValue::Bool(true)),
        "interactive_close：{}",
        j(&resp)
    );
}

/// 小步推進 FakeClock 並送 tick（每步 1 秒）。
fn advance_ticks(r: &ServiceRig, seconds: u64) {
    for _ in 0..seconds {
        r.clock.advance(Duration::from_secs(1));
        r.mgr.on_tick();
    }
}

/// PTY console 後端的 rig：第一個 attach 的 console 取得 raw ownership 與 human lease。
fn human_rig() -> (ServiceRig, FakeDevice, String, String, FakeConsoleRef) {
    let r = ServiceRig::with_console_backend("pty");
    r.settle();
    let dev = r.device(REAL_A).clone();
    let att = r.call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(
        att.get("interactive_owner"),
        Some(&PyValue::Bool(true)),
        "前置：第一個 console 取得 raw ownership：{}",
        j(&att)
    );
    let lease = text(&att, "interactive_session_id");
    let client = text(&att, "client_id");
    let (_, io) = r
        .console
        .as_ref()
        .unwrap()
        .created()
        .last()
        .unwrap()
        .clone();
    (r, dev, lease, client, io)
}

fn current_rx(r: &ServiceRig) -> Arc<RxShared> {
    let sid = r.mgr.resolve("COM0").expect("COM0");
    let (rx, _, _, _) = r.mgr.actor_snapshot_for_test(&sid).expect("COM0 actor");
    rx
}

/// 推入 RX 並等它整段發布、actor 處理過此前的資料事件（明確事件，不靠睡眠）。
fn push_rx_published(r: &ServiceRig, dev: &FakeDevice, bytes: &[u8]) {
    let rx = current_rx(r);
    let base = rx_baseline(&rx);
    dev.push_rx(bytes);
    wait_reply_published(&rx, &base, bytes, "RX 發布");
    assert!(
        r.mgr
            .wait_data_lane_barrier_for_test("COM0", Duration::from_secs(10)),
        "data lane 屏障"
    );
}

/// human 打完一行並回到 prompt（無行在途；最近一次鍵入就是現在）。
fn human_runs_ls(r: &ServiceRig, dev: &FakeDevice, io: &FakeConsoleRef) {
    let rx = current_rx(r);
    let mark = dev.tx_len();
    io.push_input(b"ls\r");
    wait_until("human 按鍵上 UART", || uart(dev, mark) == "ls\r");
    wait_until("human 按鍵已回報", || {
        rx.human_in_flight_for_test() == 0
    });
    push_rx_published(r, dev, b"ls\r\nfile\r\nroot@t:/# ");
    wait_until("human 行已結束", || rx.human_lines_open_for_test() == 0);
}

/// human 按一個鍵：等它直通 UART（raw ownership 有效）。
fn human_key_reaches_uart(dev: &FakeDevice, io: &FakeConsoleRef, key: &[u8], what: &str) {
    let mark = dev.tx_len();
    io.push_input(key);
    let want = String::from_utf8_lossy(key).into_owned();
    wait_until(what, || uart(dev, mark) == want);
}

// ───────────────────────────── B1 ─────────────────────────────

/// B1：沒有 lease → agent 的 interactive 命令開 lease（不變）。
#[test]
fn i419_b1_no_lease_opens_lease() {
    let r = ServiceRig::ready_shell();
    r.settle();
    let dev = r.device(REAL_A).clone();
    let mark = dev.tx_len();
    let rec = interactive_done(&r, "top", "agent:b");
    assert_eq!(text(&rec, "status"), "interactive", "{}", j(&rec));
    let id = text(&rec, "interactive_session_id");
    assert!(!id.is_empty(), "{}", j(&rec));
    assert_eq!(
        session_field(&r, "interactive_session_id"),
        PyValue::from(id.clone())
    );
    assert_eq!(r.mgr.interactive_com(&id).as_deref(), Some("COM0"));
    wait_until("top 送上 UART", || uart(&dev, mark) == "top\n");
}

/// B1：既有 agent lease 已過期（出列時才惰性結束）→ 開新 lease；舊 id 的索引移除、回 `INTERACTIVE_EXPIRED`。
#[test]
fn i419_b1_expired_lease_is_replaced_at_dequeue() {
    let r = ServiceRig::ready_shell();
    r.settle();
    let dev = r.device(REAL_A).clone();
    let a = open_ok(&r, "agent:a", 1.0);
    r.clock.advance(Duration::from_secs(2));
    let mark = dev.tx_len();
    let rec = interactive_done(&r, "top", "agent:b");
    assert_eq!(text(&rec, "status"), "interactive", "{}", j(&rec));
    let b = text(&rec, "interactive_session_id");
    assert!(!b.is_empty() && b != a, "{}", j(&rec));
    wait_until("top 送上 UART", || uart(&dev, mark) == "top\n");
    let status = r.call(
        "session.interactive_status",
        &format!(r#"{{"interactive_id":"{a}"}}"#),
    );
    assert_eq!(
        text(&status, "error_code"),
        "INTERACTIVE_EXPIRED",
        "{}",
        j(&status)
    );
}

// ───────────────────────────── B3 ─────────────────────────────

fn run_b3(holder_owner: &str) {
    let r = ServiceRig::ready_shell();
    r.settle();
    let dev = r.device(REAL_A).clone();
    let a = open_ok(&r, holder_owner, 60.0);
    let mark = dev.tx_len();
    let rec = interactive_done(&r, "top", "agent:a");
    assert_busy(&rec, &a, "B3");
    assert_eq!(uart(&dev, mark), "", "B3：被拒的 interactive 命令零 TX");
    assert_eq!(
        session_field(&r, "interactive_session_id"),
        PyValue::from(a.clone())
    );
    assert_eq!(
        r.mgr.interactive_com(&a).as_deref(),
        Some("COM0"),
        "既有 lease 的索引保留"
    );
    // 既有 lease 照常可用。
    send_ok(&r, &a, "q");
    wait_until("既有 lease 的按鍵上 UART", || uart(&dev, mark) == "q");
}

/// B3：agent 遇別的 agent 的 lease → `SESSION_INTERACTIVE_BUSY`，附 `interactive_session_id`，零 TX。
#[test]
fn i419_b3_agent_vs_other_agent_lease_is_busy() {
    run_b3("agent:other");
}

/// B3：agent 遇自己（同一 owner）的 lease → 同樣 `SESSION_INTERACTIVE_BUSY`。
#[test]
fn i419_b3_agent_vs_own_lease_is_busy() {
    run_b3("agent:a");
}

// ───────────────────────────── B4 ─────────────────────────────

/// B4：human 60 秒內有輸入、沒有行在途 → `SESSION_INTERACTIVE_BUSY`、零 TX；human 之後打的字照常到達 UART。
#[test]
fn i419_b4_active_human_is_busy_and_human_keeps_typing() {
    let (r, dev, human_lease, _client, io) = human_rig();
    human_runs_ls(&r, &dev, &io);
    let opened = open(&r, "agent:b", 60.0);
    assert_eq!(
        text(&opened, "error_code"),
        "SESSION_INTERACTIVE_BUSY",
        "前置：interactive_open 的 human 活躍保護：{}",
        j(&opened)
    );
    let mark = dev.tx_len();
    let rec = interactive_done(&r, "top", "agent:b");
    assert_busy(&rec, &human_lease, "B4");
    assert_eq!(uart(&dev, mark), "", "B4：被拒的 interactive 命令零 TX");
    assert_eq!(
        session_field(&r, "interactive_session_id"),
        PyValue::from(human_lease.clone())
    );
    human_key_reaches_uart(&dev, &io, b"q", "B4：human 之後按 q 直通 UART");
    human_key_reaches_uart(&dev, &io, b"id\r", "B4：human 之後打 id<Enter> 直通 UART");
}

// ───────────────────────────── B5 ─────────────────────────────

/// B5：human 閒置超過 60 秒 → soft preempt；lease 期間 human 的按鍵不上 UART；關閉後還原 raw 並回放恰好一次，
/// 之後 human 打的字直通 UART。
#[test]
fn i419_b5_idle_human_soft_preempt_restores_and_replays() {
    let (r, dev, human_lease, _client, io) = human_rig();
    human_runs_ls(&r, &dev, &io);
    advance_ticks(&r, 61);
    let mark = dev.tx_len();
    let rec = interactive_done(&r, "top", "agent:b");
    assert_eq!(
        text(&rec, "status"),
        "interactive",
        "B5：soft preempt 開 lease：{}",
        j(&rec)
    );
    let agent_lease = text(&rec, "interactive_session_id");
    assert!(
        !agent_lease.is_empty() && agent_lease != human_lease,
        "{}",
        j(&rec)
    );
    wait_until("B5：top 送上 UART", || uart(&dev, mark) == "top\n");
    // lease 期間 human 按 q：不上 UART（進 deferred）。以 agent 的按鍵當屏障確認 q 已被處理。
    io.push_input(b"q");
    send_ok(&r, &agent_lease, "x");
    wait_until("B5：agent 的按鍵上 UART", || {
        uart(&dev, mark) == "top\nx"
    });
    close_ok(&r, &agent_lease);
    wait_until("B5：關閉後回放 human 的 q", || {
        uart(&dev, mark) == "top\nxq"
    });
    human_key_reaches_uart(&dev, &io, b"Z", "B5：關閉後 human 按 Z 直通 UART");
    assert_eq!(uart(&dev, mark), "top\nxqZ", "B5：q 只回放一次");
    assert_eq!(
        r.mgr.interactive_com(&agent_lease),
        None,
        "agent lease 關閉後索引移除"
    );
}

// ───────────────────────────── B6 ─────────────────────────────

/// B6：human 行在途 → agent 的 interactive 命令留在佇列、零 TX（BC-27，不變）。
#[test]
fn i419_b6_human_line_in_flight_holds_command_in_queue() {
    let (r, dev, _lease, _client, io) = human_rig();
    let mark = dev.tx_len();
    io.push_input(b"ec");
    wait_until("human 半行上 UART", || uart(&dev, mark) == "ec");
    let id = submit_interactive(&r, "top", "agent:b");
    // 以後送的唯讀查詢當屏障：actor 已處理過該命令的出列判斷。
    let _ = r.session("COM0");
    let rec = record(&r, &id);
    assert_eq!(text(&rec, "status"), "accepted", "B6：{}", j(&rec));
    assert_eq!(
        rec.get("started_at"),
        Some(&PyValue::Null),
        "B6：{}",
        j(&rec)
    );
    assert_eq!(uart(&dev, mark), "ec", "B6：命令零 TX");
}

/// B6 之後：human 行結束（回到 prompt）閘門才放行；此時 human 剛有輸入，依 B4 回 busy，不搶 lease。
#[test]
fn i419_b6_then_b4_after_human_line_completes() {
    let (r, dev, human_lease, _client, io) = human_rig();
    let mark = dev.tx_len();
    io.push_input(b"ec");
    wait_until("human 半行上 UART", || uart(&dev, mark) == "ec");
    let id = submit_interactive(&r, "top", "agent:b");
    io.push_input(b"ho\r");
    wait_until("human 行尾上 UART", || uart(&dev, mark) == "echo\r");
    push_rx_published(&r, &dev, b"echo\r\n\r\nroot@t:/# ");
    wait_until("閘門放行後命令結案", || done(&r, &id));
    assert_busy(&record(&r, &id), &human_lease, "B6→B4");
    assert_eq!(uart(&dev, mark), "echo\r", "B6→B4：命令零 TX");
    human_key_reaches_uart(&dev, &io, b"q", "B6→B4：human 之後按 q 直通 UART");
}

// ───────────────────────────── B7 ─────────────────────────────

/// B7：可信 human 遇自己的 human lease → 換新 id（不變）；舊 id 的索引一併移除。
#[test]
fn i419_b7_trusted_human_replaces_own_lease_and_drops_old_index() {
    let r = ServiceRig::ready_shell();
    r.settle();
    let dev = r.device(REAL_A).clone();
    let mark = dev.tx_len();
    let first = interactive_done(&r, "top", "human");
    assert_eq!(text(&first, "status"), "interactive", "{}", j(&first));
    let old = text(&first, "interactive_session_id");
    wait_until("第一筆送上 UART", || uart(&dev, mark) == "top\n");
    let second = interactive_done(&r, "vi", "human");
    assert_eq!(text(&second, "status"), "interactive", "B7：{}", j(&second));
    let new = text(&second, "interactive_session_id");
    assert!(!new.is_empty() && new != old, "B7：換新 id：{}", j(&second));
    wait_until("第二筆送上 UART", || uart(&dev, mark) == "top\nvi\n");
    assert_eq!(
        session_field(&r, "interactive_session_id"),
        PyValue::from(new.clone())
    );
    assert_eq!(r.mgr.interactive_com(&new).as_deref(), Some("COM0"));
    assert_eq!(
        r.mgr.interactive_com(&old),
        None,
        "B7：被取代的舊 id 索引要移除"
    );
}

// ───────────────────────────── B8 ─────────────────────────────

/// B8：第二個 human console 打 `vi`（可信 human）遇別的 human lease → 命令出列、raw owner 暫不變（不變）；
/// 被取代的舊 lease id 索引一併移除。
#[test]
fn i419_b8_second_console_interactive_dequeues_raw_owner_unchanged() {
    let (r, dev, human_lease, c1, _io1) = human_rig();
    let att2 = r.call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(att2.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&att2));
    let (_, io2) = r
        .console
        .as_ref()
        .unwrap()
        .created()
        .last()
        .unwrap()
        .clone();
    let mark = dev.tx_len();
    io2.push_input(b"vi\r");
    wait_until("B8：vi 出列送上 UART", || {
        uart(&dev, mark).starts_with("vi")
    });
    wait_until("B8：lease 換成第二個 console 的", || {
        let id = session_field(&r, "interactive_session_id");
        id != PyValue::Null && id != PyValue::from(human_lease.clone())
    });
    let list = r.call("session.console_list", r#"{"selector":"COM0"}"#);
    let rows = match list.get("consoles") {
        Some(PyValue::List(rows)) => rows.clone(),
        other => panic!("console_list：{other:?}"),
    };
    let owner_rows: Vec<String> = rows
        .iter()
        .filter_map(|row| match row {
            PyValue::Dict(d) if d.get("interactive_owner") == Some(&PyValue::Bool(true)) => {
                Some(text(d, "client_id"))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        owner_rows,
        vec![c1],
        "B8：raw owner 仍是第一個 console：{}",
        j(&list)
    );
    assert_eq!(
        r.mgr.interactive_com(&human_lease),
        None,
        "B8：被取代的舊 id 索引要移除"
    );
}

// ───────────────────────────── B9 ─────────────────────────────

/// B9：可信 human 遇 agent lease → `SESSION_INTERACTIVE_BUSY`（與 `line` 一致）、零 TX；agent lease 不受影響。
#[test]
fn i419_b9_trusted_human_vs_agent_lease_is_busy() {
    let r = ServiceRig::ready_shell();
    r.settle();
    let dev = r.device(REAL_A).clone();
    let a = open_ok(&r, "agent:a", 60.0);
    let mark = dev.tx_len();
    let line = r.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"ls","source":"human","timeout_s":60}"#,
    );
    let line_id = text(&line, "cmd_id");
    wait_until("對照：line 結案", || done(&r, &line_id));
    assert_busy(&record(&r, &line_id), &a, "對照 line");
    let rec = interactive_done(&r, "top", "human");
    assert_busy(&rec, &a, "B9");
    assert_eq!(uart(&dev, mark), "", "B9：零 TX");
    assert_eq!(
        session_field(&r, "interactive_session_id"),
        PyValue::from(a.clone())
    );
    send_ok(&r, &a, "q");
    wait_until("agent lease 照常可用", || uart(&dev, mark) == "q");
}

// ───────────────────────────── B10 ─────────────────────────────

/// B10：tick 到期還原中（回放尚未結算）送出的 interactive 命令 → `SESSION_INTERACTIVE_BUSY`（不變）、零 TX。
#[test]
fn i419_b10_tick_restore_in_progress_is_busy() {
    let (r, dev, _human_lease, _client, io) = human_rig();
    let opened = open(&r, "agent:old", 1.0);
    assert_eq!(
        opened.get("soft_preempted"),
        Some(&PyValue::Bool(true)),
        "{}",
        j(&opened)
    );
    let old = text(&opened, "interactive_id");
    // lease 期間 human 打一整行（deferred）；以 agent 的按鍵當屏障。
    let mark = dev.tx_len();
    io.push_input(b"T\r");
    send_ok(&r, &old, "x");
    wait_until("agent 按鍵上 UART", || uart(&dev, mark) == "x");
    // writer 送出 human 回報前停一次（既有 test-fakes 掛鉤）：回放已寫出、hold 尚未結算。
    let rx = current_rx(&r);
    let (reached_tx, reached_rx) = crossbeam_channel::bounded::<()>(1);
    let (release_tx, release_rx) = crossbeam_channel::bounded::<()>(1);
    let used = Arc::new(AtomicBool::new(false));
    rx.set_human_tx_report_hook_for_test(Some(Arc::new(move || {
        if used.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = reached_tx.send(());
        let _ = release_rx.recv_timeout(Duration::from_secs(10));
    })));
    advance_ticks(&r, 2);
    reached_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("tick 到期還原的回放到達 writer 回報前停點");
    assert_eq!(uart(&dev, mark), "xT\r");
    let id = submit_interactive(&r, "top", "agent:new");
    release_tx.send(()).expect("放行 writer");
    rx.set_human_tx_report_hook_for_test(None);
    // 回放的整行在 prompt 回來前屬 human 行在途（BC-27 閘門）；回 prompt 後命令出列。
    wait_until("回放已回報", || rx.human_in_flight_for_test() == 0);
    push_rx_published(&r, &dev, b"T\r\nroot@t:/# ");
    wait_until("還原結算後命令結案", || done(&r, &id));
    let rec = record(&r, &id);
    assert_eq!(text(&rec, "status"), "error", "B10：{}", j(&rec));
    assert_eq!(
        text(&rec, "error_code"),
        "SESSION_INTERACTIVE_BUSY",
        "B10：{}",
        j(&rec)
    );
    assert_eq!(uart(&dev, mark), "xT\r", "B10：零 TX");
}

// ───────────────────────────── 反例：排隊時 lease 被關閉 ─────────────────────────────

/// interactive 命令排在前景命令之後；排隊期間既有的 human lease 因 console 離線而關閉 → 出列時沒有 lease，依 B1 開 lease。
#[test]
fn i419_queued_interactive_opens_lease_after_existing_lease_closed() {
    let (r, dev, human_lease, client, _io) = human_rig();
    let mark = dev.tx_len();
    // agent 的 line 命令（human lease 下照常執行，suspend human）；不給回應，維持在前景。
    let cat = r.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"cat","source":"agent:a","timeout_s":60}"#,
    );
    let cat_id = text(&cat, "cmd_id");
    wait_until("cat 送上 UART", || uart(&dev, mark) == "cat\n");
    let id = submit_interactive(&r, "top", "agent:b");
    let detach = r.call(
        "session.console_detach",
        &format!(r#"{{"selector":"COM0","client_id":"{client}"}}"#),
    );
    assert_eq!(
        detach.get("ok"),
        Some(&PyValue::Bool(true)),
        "{}",
        j(&detach)
    );
    assert_eq!(
        r.mgr.interactive_com(&human_lease),
        None,
        "console 離線後 human lease 已關閉"
    );
    push_rx_published(&r, &dev, b"cat\r\nroot@t:/# ");
    wait_until("cat 結案", || done(&r, &cat_id));
    wait_until("interactive 命令結案", || done(&r, &id));
    let rec = record(&r, &id);
    assert_eq!(text(&rec, "status"), "interactive", "{}", j(&rec));
    wait_until("top 送上 UART", || uart(&dev, mark) == "cat\ntop\n");
}

// ───────────────────────────── 反例：background capture 進行中 ─────────────────────────────

fn capture_status(r: &ServiceRig, id: &str) -> String {
    let tail = r.call(
        "command.result_tail",
        &format!(r#"{{"cmd_id":"{id}","from_chunk":0,"limit":10}}"#),
    );
    text(&tail, "status")
}

/// background capture 進行中，agent 的 interactive 命令遇既有 agent lease 被拒（B3）：零 TX，capture 不被終結；
/// 對照：lease 關閉後同一命令依 B1 開 lease，照既有 D-44 終結 capture。
#[test]
fn i419_refused_interactive_keeps_background_capture() {
    let r = ServiceRig::ready_shell();
    r.settle();
    let dev = r.device(REAL_A).clone();
    dev.on_tx_reply(b"bgcmd\n", b"bgcmd\r\nx\r\nroot@t:/# ");
    let bg = r.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"bgcmd","mode":"background","source":"agent:bg","timeout_s":30}"#,
    );
    let bg_id = text(&bg, "cmd_id");
    wait_until("background 命令結案", || done(&r, &bg_id));
    assert_eq!(capture_status(&r, &bg_id), "active", "前置：capture 進行中");
    let a = open_ok(&r, "agent:a", 60.0);
    assert_eq!(
        capture_status(&r, &bg_id),
        "active",
        "前置：開 lease 不終結 capture"
    );
    let mark = dev.tx_len();
    let rec = interactive_done(&r, "top", "agent:b");
    assert_busy(&rec, &a, "background 進行中遇 agent lease");
    assert_eq!(uart(&dev, mark), "", "被拒的 interactive 命令零 TX");
    assert_eq!(
        capture_status(&r, &bg_id),
        "active",
        "被拒的 interactive 命令不終結 background capture"
    );
    close_ok(&r, &a);
    let rec = interactive_done(&r, "top", "agent:b");
    assert_eq!(text(&rec, "status"), "interactive", "{}", j(&rec));
    assert_eq!(
        capture_status(&r, &bg_id),
        "done",
        "對照：開 lease 的 interactive 命令照既有 D-44 終結 capture"
    );
}

// ───────────────────── 既有缺陷 1：取消後的收尾清除在途指標 ─────────────────────

#[derive(Clone, Copy, Debug)]
enum End {
    Clear,
    Detach,
    Release,
    Shutdown,
    Normal,
}

/// 送一筆不會回 prompt 的命令、等它上 UART 後取消；回傳 cmd_id。
fn cancel_running_cat(r: &ServiceRig, dev: &FakeDevice) -> String {
    let mark = dev.tx_len();
    let resp = r.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"cat","timeout_s":60}"#,
    );
    let id = text(&resp, "cmd_id");
    assert!(!id.is_empty(), "{}", j(&resp));
    wait_until("cat 送上 UART", || uart(dev, mark) == "cat\n");
    let c = r.call("command.cancel", &format!(r#"{{"cmd_id":"{id}"}}"#));
    assert_eq!(c.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&c));
    assert_eq!(text(&record(r, &id), "status"), "canceled");
    id
}

/// 佇列上限：第一筆卡在前景（不回 prompt），其餘入列，直到 `SESSION_QUEUE_FULL`。回傳（受理筆數, 滿額回應）。
fn fill_queue(r: &ServiceRig, dev: &FakeDevice) -> (usize, PyDict) {
    let mark = dev.tx_len();
    let first = r.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"sleep 99","timeout_s":60}"#,
    );
    assert_eq!(first.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&first));
    wait_until("sleep 送上 UART", || {
        uart(dev, mark).ends_with("sleep 99\n")
    });
    let mut accepted = 1usize;
    for n in 0..=CMD_PENDING_MAX {
        let resp = r.call(
            "command.submit",
            &format!(r#"{{"selector":"COM0","cmd":"echo {n}","timeout_s":60}}"#),
        );
        if resp.get("ok") == Some(&PyValue::Bool(true)) {
            accepted += 1;
            continue;
        }
        return (accepted, resp);
    }
    panic!("送出超過 CMD_PENDING_MAX 筆仍未 SESSION_QUEUE_FULL");
}

fn run_cancel_then(end: End) {
    let r = ServiceRig::ready_shell();
    r.settle();
    let dev = r.device(REAL_A).clone();
    let sid = r.mgr.resolve("COM0").expect("COM0");
    let id = cancel_running_cat(&r, &dev);
    // 重新 attach 的登入探測（空行）常駐回 prompt（`on_tx_reply` 為一次性，開機時已用掉）。
    dev.on_tx_match("^$", Box::new(|_| b"root@t:/# ".to_vec()));
    match end {
        End::Clear => {
            let resp = r.call("session.clear", r#"{"selector":"COM0"}"#);
            assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&resp));
            r.wait_state("COM0", "READY");
        }
        End::Detach => {
            r.mgr.update_devices(&[]);
            r.wait_state("COM0", "DETACHED");
            r.mgr.update_devices(&[(
                BY_ID_A.into(),
                DeviceInfo {
                    usb: None,
                    by_id: BY_ID_A.into(),
                    real_path: REAL_A.into(),
                    aliases: Vec::new(),
                },
            )]);
            r.wait_state("COM0", "READY");
        }
        End::Release => {
            let rel = r.call("device.release", r#"{"selector":"COM0"}"#);
            assert_eq!(rel.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&rel));
            r.wait_state("COM0", "RELEASED");
            let att = r.call("device.attach", r#"{"selector":"COM0"}"#);
            assert_eq!(att.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&att));
            r.wait_state("COM0", "READY");
        }
        End::Shutdown => {
            r.mgr.shutdown(Duration::from_secs(5));
        }
        End::Normal => {
            dev.push_rx(b"cat\r\nroot@t:/# ");
            wait_until("worker 正常收尾", || !r.registry.is_outstanding(&id));
        }
    }
    assert_eq!(
        text(&record(&r, &id), "status"),
        "canceled",
        "{end:?}：命令紀錄維持 canceled"
    );
    assert!(
        !r.registry.is_outstanding(&id),
        "{end:?}：收尾後命令不得仍算在途"
    );
    assert_eq!(r.registry.pending(&sid), 0, "{end:?}：pending 不得多算");
    if matches!(end, End::Shutdown) {
        return;
    }
    let (accepted, full) = fill_queue(&r, &dev);
    assert_eq!(
        text(&full, "error_code"),
        "SESSION_QUEUE_FULL",
        "{end:?}：{}",
        j(&full)
    );
    assert_eq!(
        full.get("pending"),
        Some(&PyValue::from(CMD_PENDING_MAX as i64)),
        "{end:?}：{}",
        j(&full)
    );
    assert_eq!(
        full.get("limit"),
        Some(&PyValue::from(CMD_PENDING_MAX as i64)),
        "{end:?}：{}",
        j(&full)
    );
    assert_eq!(
        accepted, CMD_PENDING_MAX,
        "{end:?}：下一批命令可用滿 CMD_PENDING_MAX"
    );
}

#[test]
fn i419_cancel_then_clear_releases_in_flight() {
    run_cancel_then(End::Clear);
}

#[test]
fn i419_cancel_then_detach_releases_in_flight() {
    run_cancel_then(End::Detach);
}

#[test]
fn i419_cancel_then_release_releases_in_flight() {
    run_cancel_then(End::Release);
}

#[test]
fn i419_cancel_then_shutdown_releases_in_flight() {
    run_cancel_then(End::Shutdown);
}

#[test]
fn i419_cancel_then_normal_end_releases_in_flight() {
    run_cancel_then(End::Normal);
}

// ───────────────────── 既有缺陷 2：op 執行緒 panic ─────────────────────

/// 在 COM0 的 op lane 掛一次性 panic（既有 test-fakes 掛鉤 `before_op_finished_watermark`：op 執行完、回報前）。
fn arm_op_panic(r: &ServiceRig) {
    current_rx(r).set_before_op_finished_watermark_hook_for_test(Some(Arc::new(|_| {
        panic!("issue 419 測試注入：op 執行緒 panic");
    })));
}

/// 前景命令的 op 執行緒 panic：前景槽釋放、命令以 `error`／`EXCEPTION` 結束、session 轉 `ATTACHED`；daemon 與
/// 另一個 session 不受影響；`session recover` 之後同一條 op lane 照常執行命令。
#[test]
fn i419_op_panic_command_ends_exception_and_isolated() {
    let r = ServiceRig::two_shells();
    r.settle();
    let dev = r.device(REAL_A).clone();
    let dev_b = r.device(REAL_B).clone();
    dev.on_tx_reply(b"echo hi\n", b"echo hi\r\nhi\r\nroot@t:/# ");
    arm_op_panic(&r);
    let resp = r.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"echo hi","timeout_s":60}"#,
    );
    let id = text(&resp, "cmd_id");
    wait_until("panic 的命令結案", || done(&r, &id));
    let rec = record(&r, &id);
    assert_eq!(text(&rec, "status"), "error", "{}", j(&rec));
    assert_eq!(text(&rec, "error_code"), "EXCEPTION", "{}", j(&rec));
    wait_until("COM0 轉 ATTACHED", || state(&r, "COM0") == "ATTACHED");
    assert_eq!(
        session_field(&r, "foreground_busy"),
        PyValue::Bool(false),
        "前景槽已釋放"
    );
    assert_eq!(r.registry.pending(&r.mgr.resolve("COM0").unwrap()), 0);
    // daemon 與另一個 session 不受影響。
    let ping = r.call("health.ping", "{}");
    assert_eq!(ping.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&ping));
    assert_eq!(state(&r, "COM1"), "READY");
    dev_b.on_tx_reply(b"echo b\n", b"echo b\r\nb\r\nroot@t:/# ");
    let b = r.call(
        "command.submit",
        r#"{"selector":"COM1","cmd":"echo b","timeout_s":60}"#,
    );
    let b_id = text(&b, "cmd_id");
    wait_until("COM1 命令結案", || done(&r, &b_id));
    assert_eq!(text(&record(&r, &b_id), "status"), "done");
    // COM0 經 recover 回 READY 後，同一條 op lane 照常執行。recover 的登入探測（空行）常駐回 prompt（`on_tx_reply`
    // 為一次性，開機時已用掉）。
    dev.on_tx_match("^$", Box::new(|_| b"root@t:/# ".to_vec()));
    let rec_resp = r.call("session.recover", r#"{"selector":"COM0"}"#);
    assert_eq!(
        rec_resp.get("ok"),
        Some(&PyValue::Bool(true)),
        "{}",
        j(&rec_resp)
    );
    r.wait_state("COM0", "READY");
    dev.on_tx_reply(b"echo again\n", b"echo again\r\nagain\r\nroot@t:/# ");
    let again = r.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"echo again","timeout_s":60}"#,
    );
    let again_id = text(&again, "cmd_id");
    wait_until("COM0 下一筆命令結案", || done(&r, &again_id));
    assert_eq!(text(&record(&r, &again_id), "status"), "done");
}

/// interactive 命令的 op 執行緒 panic：命令 `error`／`EXCEPTION`、本命令開的 lease 關閉、session 轉 `ATTACHED`。
#[test]
fn i419_op_panic_interactive_command_closes_its_lease() {
    let r = ServiceRig::ready_shell();
    r.settle();
    arm_op_panic(&r);
    let rec = interactive_done(&r, "top", "agent:b");
    assert_eq!(text(&rec, "status"), "error", "{}", j(&rec));
    assert_eq!(text(&rec, "error_code"), "EXCEPTION", "{}", j(&rec));
    wait_until("COM0 轉 ATTACHED", || state(&r, "COM0") == "ATTACHED");
    assert_eq!(
        session_field(&r, "interactive_session_id"),
        PyValue::Null,
        "本命令的 lease 已關閉"
    );
    assert_eq!(session_field(&r, "foreground_busy"), PyValue::Bool(false));
}

/// B5 soft preempt 之後 interactive 命令的 op 執行緒 panic：命令以 `EXCEPTION` 結束、本命令的 lease 關閉；被
/// stash 的 human 還原 raw，lease 期間按的鍵不遺失也不重複（不論它是進延後緩衝再回放，還是還原後才直通），
/// 之後 human 打的字照常到達 UART。
#[test]
fn i419_op_panic_after_soft_preempt_restores_human() {
    let (r, dev, human_lease, _client, io) = human_rig();
    human_runs_ls(&r, &dev, &io);
    advance_ticks(&r, 61);
    let mark = dev.tx_len();
    // op 執行緒送完 `top` 後、回報前：human 按 q（此時 lease 仍是 agent 的），等 console hub 讀走再 panic。
    let typing = io.clone();
    current_rx(&r).set_before_op_finished_watermark_hook_for_test(Some(Arc::new(move |_| {
        typing.push_input(b"q");
        wait_until("panic 前 human 的 q 已被 console hub 讀走", || {
            typing.input_pending() == 0
        });
        panic!("issue 419 測試注入：soft preempt 期間 op 執行緒 panic");
    })));
    let rec = interactive_done(&r, "top", "agent:b");
    assert_eq!(text(&rec, "status"), "error", "{}", j(&rec));
    assert_eq!(text(&rec, "error_code"), "EXCEPTION", "{}", j(&rec));
    let agent_lease = text(&rec, "interactive_session_id");
    wait_until("COM0 轉 ATTACHED", || state(&r, "COM0") == "ATTACHED");
    assert_ne!(agent_lease, human_lease, "{}", j(&rec));
    if !agent_lease.is_empty() {
        assert_eq!(
            r.mgr.interactive_com(&agent_lease),
            None,
            "本命令的 lease 已關閉"
        );
    }
    wait_until("lease 期間按的 q 到達 UART", || {
        uart(&dev, mark) == "top\nq"
    });
    // 回放 q 的期間前景仍在使用，送完才放開。
    wait_until("回放結束後前景不忙碌", || {
        session_field(&r, "foreground_busy") == PyValue::Bool(false)
    });
    human_key_reaches_uart(&dev, &io, b"Z", "panic 之後 human 按 Z 直通 UART");
    assert_eq!(uart(&dev, mark), "top\nqZ", "q 恰好一次");
}

/// 回 RPC 的 op（`session.interactive_send`）panic：RPC 回 framing 例外（`EXCEPTION`）、session 轉 `ATTACHED`。
#[test]
fn i419_op_panic_interactive_send_replies_exception() {
    let r = ServiceRig::ready_shell();
    r.settle();
    let a = open_ok(&r, "agent:a", 60.0);
    arm_op_panic(&r);
    let err = r.call_err(
        "session.interactive_send",
        &format!(r#"{{"interactive_id":"{a}","data":"q","encoding":"plain"}}"#),
    );
    assert!(err.message.contains("panic"), "{}", err.message);
    wait_until("COM0 轉 ATTACHED", || state(&r, "COM0") == "ATTACHED");
    assert_eq!(session_field(&r, "foreground_busy"), PyValue::Bool(false));
}

/// F3（FR-io-03）：前景命令 op 執行緒 panic 的結算警告（會寫進記錄檔的那一條）不得含 panic 本文。
#[test]
fn f3_op_panic_settlement_warning_omits_payload() {
    const MARKER: &str = "F3-SECRET-MARKER-9f3a";
    let r = ServiceRig::ready_shell();
    r.settle();
    current_rx(&r).set_before_op_finished_watermark_hook_for_test(Some(Arc::new(|_| {
        panic!("{}", "F3-SECRET-MARKER-9f3a");
    })));
    let dev = r.device(REAL_A).clone();
    dev.on_tx_reply(b"echo hi\n", b"echo hi\r\nhi\r\nroot@t:/# ");
    let resp = r.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"echo hi","timeout_s":60}"#,
    );
    let id = text(&resp, "cmd_id");
    wait_until("panic 的命令結案", || done(&r, &id));
    wait_until("COM0 轉 ATTACHED", || state(&r, "COM0") == "ATTACHED");
    let lines = r.stderr_lines.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let panic_lines: Vec<&String> = lines.iter().filter(|l| l.contains("op 執行緒 panic")).collect();
    assert_eq!(panic_lines.len(), 1, "{lines:?}");
    for l in &lines {
        assert!(!l.contains(MARKER), "結算警告（會落檔）不得含 panic 本文：{l}");
    }
}
