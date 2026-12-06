//! BC-22 h4c6c：line 靜置等待（Q）的 Service／RPC 接線證據，以及等待期間控制事件不被阻塞。
//!
//! 全部經真 `Service::rpc`（`command.submit`／`command.get`／`session.list`／`device.release`…）、真
//! `SessionManager` actor、真 reader 發布與 WAL（`wal.range`）。時鐘是只由測試推進的 threaded FakeClock
//! （起點 0），產品 Q 取自 session 的 `UartProfile` 公式值（不設測試覆寫，見
//! `ServiceRig::build_product_line_quiet`）。
//!
//! 同步只等明確事件：`LineQuietEvent`（Armed／Deferred／Committed）、產品狀態（`wait_state`、
//! `command.get`、`foreground_busy`）與 RPC 回覆；10 秒實時上限只是安全網，不是判定依據。
//! 「事件在 Q 之前被處理」的證據是：時鐘凍結在 due 之前，RPC 已回覆、效果已可觀測，
//! 且沒有 Deferred／Committed 事件。
//!
//! 對照表：`docs/rust-refactor/reviews/r2f2d6-case-map.md` 的「h4c6c」一節。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{unbounded, Receiver};
use support::{wait_until, RigSpec, ServiceRig, BY_ID_A, REAL_A};
use sw_core::uart_bridge::LineQuietEvent;
use sw_pal::traits::DeviceInfo;
use sw_pal::Clock;
use sw_proto::pycompat::a2b_base64_lenient;
use sw_proto::pyjson::{PyDict, PyValue};

/// 8N1 在 115200 baud 的產品 Q（`line_quiet::quiet_ns` 對照值）。
const Q_115200: u64 = 55_555_555;
/// 8N1 在 9600 baud 的產品 Q。
const Q_9600: u64 = 116_666_666;
/// 等待明確事件的安全網（不是判定依據）。
const SAFETY: Duration = Duration::from_secs(10);

const PROMPT: &str = "root@t:/# ";
const BAUD_9600: &str = "    uart:\n      baud: 9600\n";

fn yaml(uart: &str) -> String {
    format!(
        "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\n{uart}targets:\n  - {{com: COM0, profile: t, device_by_id: {BY_ID_A}}}\n"
    )
}

fn spec_of(yaml: String, wait_ready: &[&str]) -> RigSpec {
    RigSpec {
        yaml,
        devices: vec![(BY_ID_A.to_string(), REAL_A.to_string())],
        explicit_target_count: 1,
        allowlist: None,
        wait_ready: wait_ready.iter().map(|com| (*com).to_string()).collect(),
    }
}

/// 產品值 rig（無測試覆寫、時鐘只由測試推進）與 COM0 的靜置事件通道。
fn product_rig(uart: &str) -> (ServiceRig, Receiver<LineQuietEvent>) {
    let rig = ServiceRig::build_product_line_quiet(spec_of(yaml(uart), &["COM0"]));
    // login／ready probe 屬排除路徑：bootstrap 到 READY 全程沒有任何時間消耗。
    assert_eq!(rig.clock.mono_ns(), 0, "bootstrap 登入與 ready probe 不得等 Q");
    let events = attach_quiet_events(&rig);
    (rig, events)
}

/// 在 COM0 現行 bridge 的 RX 上掛靜置事件觀察者（re-attach 後 RX 會換新，需重掛）。
fn attach_quiet_events(rig: &ServiceRig) -> Receiver<LineQuietEvent> {
    let sid = rig.mgr.resolve("COM0").expect("COM0 已建立");
    let (rx, _data, _probe, _epoch) = rig.mgr.actor_snapshot_for_test(&sid).expect("COM0 有 actor");
    let (tx, events) = unbounded();
    rx.set_line_quiet_hook_for_test(Some(Arc::new(move |event| {
        let _ = tx.send(event);
    })));
    events
}

/// COM0 現行 bridge 的 RX 測試覆寫值（`None`＝產品公式值）。
fn quiet_override(rig: &ServiceRig) -> Option<u64> {
    let sid = rig.mgr.resolve("COM0").expect("COM0 已建立");
    let (rx, _data, _probe, _epoch) = rig.mgr.actor_snapshot_for_test(&sid).expect("COM0 有 actor");
    rx.line_quiet_override_for_test()
}

fn next_event(events: &Receiver<LineQuietEvent>, what: &str) -> LineQuietEvent {
    events
        .recv_timeout(SAFETY)
        .unwrap_or_else(|error| panic!("等待靜置事件（{what}）失敗：{error}"))
}

/// 控制事件已被處理、而 Q 尚未到：不得有任何後續靜置事件（Deferred／Committed…）。
fn assert_no_event(events: &Receiver<LineQuietEvent>, what: &str) {
    assert_eq!(events.try_recv().ok(), None, "{what}：Q 之前不得有靜置事件");
}

fn submit_json(rig: &ServiceRig, params: &str) -> String {
    let submitted = rig.call("command.submit", params);
    assert_eq!(submitted.get("ok"), Some(&PyValue::Bool(true)), "{submitted:?}");
    submitted
        .get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("command.submit 回 cmd_id")
        .to_string()
}

fn submit(rig: &ServiceRig, cmd: &str, timeout_s: f64) -> String {
    submit_json(
        rig,
        &format!(r#"{{"selector":"COM0","cmd":"{cmd}","timeout_s":{timeout_s}}}"#),
    )
}

/// `command.get` 的命令紀錄。
fn get(rig: &ServiceRig, cmd_id: &str) -> PyDict {
    let reply = rig.call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#));
    assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{reply:?}");
    match reply.get("command") {
        Some(PyValue::Dict(record)) => record.clone(),
        other => panic!("command.get 應回 command 字典：{other:?}"),
    }
}

fn text(record: &PyDict, key: &str) -> PyValue {
    record.get(key).cloned().unwrap_or(PyValue::Null)
}

fn status(rig: &ServiceRig, cmd_id: &str) -> PyValue {
    text(&get(rig, cmd_id), "status")
}

fn wait_status(rig: &ServiceRig, cmd_id: &str, wanted: &str) {
    wait_until(&format!("command {cmd_id} status={wanted}"), || {
        status(rig, cmd_id).as_str() == Some(wanted)
    });
}

/// 命令紀錄的終態 tuple（status／stdout／partial／error_code／recovery_action）逐欄精確比對。
fn assert_record(
    rig: &ServiceRig,
    cmd_id: &str,
    wanted: (&str, &str, bool, Option<&str>, Option<&str>),
    what: &str,
) {
    let (status, stdout, partial, error_code, recovery_action) = wanted;
    let record = get(rig, cmd_id);
    let opt = |value: Option<&str>| value.map_or(PyValue::Null, PyValue::from);
    assert_eq!(text(&record, "status"), PyValue::from(status), "{what}：status {record:?}");
    assert_eq!(text(&record, "stdout"), PyValue::from(stdout), "{what}：stdout {record:?}");
    assert_eq!(text(&record, "partial"), PyValue::Bool(partial), "{what}：partial {record:?}");
    assert_eq!(text(&record, "error_code"), opt(error_code), "{what}：error_code {record:?}");
    assert_eq!(
        text(&record, "recovery_action"),
        opt(recovery_action),
        "{what}：recovery_action {record:?}"
    );
}

/// running 時 `partial=false`（裁決第 10 點：照既有產品），`error_code`／`recovery_action` 為 null。
fn assert_running(rig: &ServiceRig, cmd_id: &str, what: &str) {
    assert_record(rig, cmd_id, ("running", "", false, None, None), what);
}

fn reply_bytes(cmd: &str, out: &str) -> Vec<u8> {
    format!("{cmd}\r\n{out}\r\n{PROMPT}").into_bytes()
}

/// 登記 `cmd` 的一次性應答（觸發字串為該命令，登記時尚未出現在累積 TX 中）、提交，
/// 並等真 reader 發布後的 `Armed`。回 (cmd_id, at_ns, due_ns)；時鐘凍結，故 `at_ns` 為發布當下的時鐘。
fn arm_candidate(
    rig: &ServiceRig,
    events: &Receiver<LineQuietEvent>,
    cmd: &str,
    out: &str,
) -> (String, u64, u64) {
    let dev = rig.device(REAL_A).clone();
    dev.on_tx_reply(format!("{cmd}\n").as_bytes(), &reply_bytes(cmd, out));
    let id = submit(rig, cmd, 2.0);
    let LineQuietEvent::Armed { at_ns, due_ns } = next_event(events, "發布後 Armed") else {
        panic!("第一個靜置事件應為 Armed");
    };
    assert_eq!(rig.clock.mono_ns(), at_ns, "時鐘只由測試推進");
    assert_running(rig, &id, "發布後、Q 之前");
    (id, at_ns, due_ns)
}

/// Q−1 ns 仍 running（Deferred）、Q 採用（Committed），等到命令 done。
fn finish_at_q(
    rig: &ServiceRig,
    events: &Receiver<LineQuietEvent>,
    id: &str,
    at_ns: u64,
    q: u64,
) {
    rig.clock.advance(Duration::from_nanos(q - 1));
    assert_eq!(
        next_event(events, "Q−1 ns Deferred"),
        LineQuietEvent::Deferred { at_ns: at_ns + q - 1 }
    );
    assert_running(rig, id, "Q−1 ns");
    rig.clock.advance(Duration::from_nanos(1));
    assert_eq!(
        next_event(events, "Q 採用"),
        LineQuietEvent::Committed { at_ns: at_ns + q }
    );
    wait_status(rig, id, "done");
}

fn wal_rows(rig: &ServiceRig) -> Vec<PyDict> {
    let reply = rig.call("wal.range", r#"{"from_seq":0,"limit":100000}"#);
    assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{reply:?}");
    match reply.get("records") {
        Some(PyValue::List(rows)) => rows
            .iter()
            .map(|row| match row {
                PyValue::Dict(row) => row.clone(),
                other => panic!("WAL 列應為字典：{other:?}"),
            })
            .collect(),
        other => panic!("wal.range 應回 records：{other:?}"),
    }
}

fn seq_of(row: &PyDict) -> i64 {
    row.get("seq").and_then(PyValue::as_i64).expect("WAL 列有 seq")
}

/// 某命令的 META 列：(seq, meta 字典)，依 seq 排序。
fn metas_of(rig: &ServiceRig, cmd_id: &str) -> Vec<(i64, PyDict)> {
    wal_rows(rig)
        .into_iter()
        .filter(|row| {
            row.get("dir").and_then(PyValue::as_str) == Some("META")
                && row.get("cmd_id").and_then(PyValue::as_str) == Some(cmd_id)
        })
        .map(|row| match row.get("meta") {
            Some(PyValue::Dict(meta)) => (seq_of(&row), meta.clone()),
            other => panic!("META 列應有 meta 字典：{other:?}"),
        })
        .collect()
}

fn metas_of_event(rig: &ServiceRig, cmd_id: &str, event: &str) -> Vec<(i64, PyDict)> {
    metas_of(rig, cmd_id)
        .into_iter()
        .filter(|(_, meta)| meta.get("event").and_then(PyValue::as_str) == Some(event))
        .collect()
}

fn int_of(meta: &PyDict, key: &str) -> i64 {
    meta.get(key)
        .and_then(PyValue::as_i64)
        .unwrap_or_else(|| panic!("META 缺整數欄位 {key}：{meta:?}"))
}

fn session_row(rig: &ServiceRig, com: &str) -> PyDict {
    let list = rig.call("session.list", "{}");
    let Some(PyValue::List(rows)) = list.get("sessions") else {
        panic!("session.list 應回 sessions：{list:?}");
    };
    rows.iter()
        .find_map(|row| match row {
            PyValue::Dict(row) if row.get("com").and_then(PyValue::as_str) == Some(com) => {
                Some(row.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("session.list 無 {com}：{list:?}"))
}

/// 登入探針 `\n` 的常駐應答。`on_tx_reply` 比對累積 TX，登記時若已含該字串會立刻推出回覆
/// （重新登入前就被消耗），故重新 attach 一律改用逐行比對的常駐應答。
fn install_login_reply(rig: &ServiceRig) {
    rig.device(REAL_A)
        .on_tx_match("^$", Box::new(|_| PROMPT.as_bytes().to_vec()));
}

fn replug(rig: &ServiceRig) {
    rig.mgr.update_devices(&[(
        BY_ID_A.into(),
        DeviceInfo { by_id: BY_ID_A.into(), real_path: REAL_A.into() },
    )]);
}

/// 控制事件之後的「後續命令」：同一 COM 的新命令走完整 Q 週期，終態為一般成功。
fn second_command_completes_after_q(rig: &ServiceRig, events: &Receiver<LineQuietEvent>, q: u64) {
    let (id, at, due) = arm_candidate(rig, events, "printf Y", "Y");
    assert_eq!(due, at + q);
    finish_at_q(rig, events, &id, at, q);
    assert_record(rig, &id, ("done", "Y", false, None, None), "後續命令");
}

// ---------------------------------------------------------------------------
// §5.3 第 1 點：command.submit → 真發布 → Q−1 ns／Q → command.get
// ---------------------------------------------------------------------------

fn submit_publish_quiet_get(uart: &str, q: u64) {
    let (rig, events) = product_rig(uart);
    let (id, at, due) = arm_candidate(&rig, &events, "printf X", "X");
    assert_eq!(at, 0);
    assert_eq!(due, at + q, "Q 取自該 session 的 UartProfile 公式值");
    finish_at_q(&rig, &events, &id, at, q);
    assert_record(&rig, &id, ("done", "X", false, None, None), "Q 採用後的 command.get");
    assert_eq!(session_row(&rig, "COM0").get("state"), Some(&PyValue::from("READY")));
    // 命令的 TX 在 WAL；唯一一筆決策 META 記下本次的 Q、起點與採用時刻。
    let tx_rows = wal_rows(&rig)
        .into_iter()
        .filter(|row| row.get("cmd_id").and_then(PyValue::as_str) == Some(id.as_str()))
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("TX"))
        .count();
    assert_eq!(tx_rows, 1, "命令只送出一次");
    let decisions = metas_of_event(&rig, &id, "command_prompt_decision");
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    let meta = &decisions[0].1;
    assert_eq!(meta.get("observation_mode"), Some(&PyValue::from("line_quiet")));
    assert_eq!(int_of(meta, "quiet_required_ns"), q as i64);
    assert_eq!(int_of(meta, "quiet_anchor_mono_ns"), at as i64);
    assert_eq!(int_of(meta, "decision_mono_ns"), (at + q) as i64);
    assert_eq!(meta.get("decision_kind"), Some(&PyValue::from("completed")));
    assert_eq!(meta.get("candidate_position"), Some(&PyValue::from("tail")));
    assert_eq!(meta.get("partial"), Some(&PyValue::Bool(false)));
}

#[test]
fn bc22_rpc_quiet_submit_publish_get_115200() {
    submit_publish_quiet_get("", Q_115200);
}

#[test]
fn bc22_rpc_quiet_submit_publish_get_9600() {
    submit_publish_quiet_get(BAUD_9600, Q_9600);
}

// ---------------------------------------------------------------------------
// 控制事件：human 輸入、detach、release、stop 在靜置等待期間不被阻塞（brief 範圍 1）
// ---------------------------------------------------------------------------

/// human 輸入：第一個 console 為 raw owner，agent 命令執行期間其按鍵進 deferred buffer。
/// 輸入在 Q 之前已被 hub 取走、actor 與 human lane 已結算；Q 採用後命令終態不受影響，
/// 按鍵在命令結束後才回放到 UART，且只一次。
#[test]
fn bc22_rpc_control_human_input_during_quiet() {
    let rig = ServiceRig::build_product_line_quiet_with_pty_console(spec_of(yaml(""), &["COM0"]));
    let events = attach_quiet_events(&rig);
    let attach = rig.call("session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attach.get("ok"), Some(&PyValue::Bool(true)), "{attach:?}");
    assert_eq!(attach.get("interactive_owner"), Some(&PyValue::Bool(true)));
    let (_, io) = rig.console.as_ref().expect("console 替身").created()[1].clone();
    let dev = rig.device(REAL_A).clone();
    let mut uart = dev.take_tx(); // 清掉 bootstrap 的 TX
    uart.clear();
    let (id, at, due) = arm_candidate(&rig, &events, "printf X", "X");
    assert_eq!(due, at + Q_115200);

    io.push_input(b"y");
    wait_until("hub 已取走 human 輸入", || io.input_pending() == 0);
    assert!(
        rig.mgr.wait_human_tx_lane_quiescent_for_test("COM0", SAFETY),
        "actor mailbox 與 human lane 應在 Q 之前結算"
    );
    // 控制 lane 仍可回應：console 清單回覆時等待仍在進行。
    let listed = rig.call("session.console_list", r#"{"selector":"COM0"}"#);
    assert_eq!(listed.get("ok"), Some(&PyValue::Bool(true)), "{listed:?}");
    uart.extend(dev.take_tx());
    assert_eq!(uart, b"printf X\n", "按鍵暫存在 deferred buffer，不插入命令 TX");
    assert_eq!(rig.clock.mono_ns(), at, "Q 尚未到");
    assert_no_event(&events, "human 輸入");
    assert_running(&rig, &id, "human 輸入之後");

    finish_at_q(&rig, &events, &id, at, Q_115200);
    assert_record(&rig, &id, ("done", "X", false, None, None), "human 輸入不改變命令終態");
    wait_until("deferred 按鍵在命令結束後回放到 UART", || {
        uart.extend(dev.take_tx());
        uart == b"printf X\ny"
    });
}

/// detach（裝置移除，DeviceWatcher 經 `update_devices` 進 manager）：session 立即進 DETACHED，
/// 命令以 `COMMAND_ABORTED_IN_FLIGHT` 結案；舊等待者之後不改寫紀錄；重新插回後新命令走完整 Q 週期。
#[test]
fn bc22_rpc_control_detach_during_quiet() {
    let (rig, events) = product_rig("");
    let (id, at, _) = arm_candidate(&rig, &events, "printf X", "X");

    rig.mgr.update_devices(&[]);
    rig.wait_state("COM0", "DETACHED");
    assert_eq!(rig.clock.mono_ns(), at, "Q 尚未到");
    assert_no_event(&events, "detach");
    let aborted = ("error", "", false, Some("COMMAND_ABORTED_IN_FLIGHT"), None);
    assert_record(&rig, &id, aborted, "detach 之後");

    // 舊等待者在時鐘越過 Q 與期限後不得復活命令。
    rig.clock.advance(Duration::from_secs(3));
    rig.settle();
    assert_record(&rig, &id, aborted, "時鐘越過 Q 與期限之後");
    assert_eq!(metas_of_event(&rig, &id, "command_aborted_in_flight").len(), 1);

    install_login_reply(&rig);
    replug(&rig);
    rig.wait_state("COM0", "READY");
    let events = attach_quiet_events(&rig);
    second_command_completes_after_q(&rig, &events, Q_115200);
    assert_record(&rig, &id, aborted, "後續命令完成後");
}

/// release（`device.release` RPC）：RPC 在 Q 之前回覆 RELEASED、命令以 `COMMAND_ABORTED_IN_FLIGHT` 結案；
/// 舊等待者之後不改寫紀錄；`device.attach` 後新命令走完整 Q 週期。
#[test]
fn bc22_rpc_control_release_during_quiet() {
    let (rig, events) = product_rig("");
    let (id, at, _) = arm_candidate(&rig, &events, "printf X", "X");

    let released = rig.call("device.release", r#"{"selector":"COM0"}"#);
    assert_eq!(released.get("ok"), Some(&PyValue::Bool(true)), "{released:?}");
    assert_eq!(released.get("aborted_cmd"), Some(&PyValue::Bool(true)));
    let Some(PyValue::Dict(session)) = released.get("session") else {
        panic!("release 回覆應含 session：{released:?}");
    };
    assert_eq!(session.get("state"), Some(&PyValue::from("RELEASED")));
    assert_eq!(rig.clock.mono_ns(), at, "Q 尚未到");
    assert_no_event(&events, "release");
    let aborted = ("error", "", false, Some("COMMAND_ABORTED_IN_FLIGHT"), None);
    assert_record(&rig, &id, aborted, "release 之後");

    rig.clock.advance(Duration::from_secs(3));
    rig.settle();
    assert_record(&rig, &id, aborted, "時鐘越過 Q 與期限之後");
    assert_eq!(metas_of_event(&rig, &id, "command_aborted_in_flight").len(), 1);

    install_login_reply(&rig);
    let attached = rig.call("device.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attached.get("ok"), Some(&PyValue::Bool(true)), "{attached:?}");
    rig.wait_state("COM0", "READY");
    let events = attach_quiet_events(&rig);
    second_command_completes_after_q(&rig, &events, Q_115200);
    assert_record(&rig, &id, aborted, "後續命令完成後");
}

/// stop（daemon 停止序的 manager 部分：`shutdown_freeze`→`shutdown`）：在 Q 之前完成排空，
/// 執行中的命令以 `COMMAND_ABORTED_IN_FLIGHT` 結案，排隊中的命令以 `FLUSHED_BY_SHUTDOWN` 結案且未送出。
#[test]
fn bc22_rpc_control_stop_during_quiet() {
    let (rig, events) = product_rig("");
    let dev = rig.device(REAL_A).clone();
    let (id, at, _) = arm_candidate(&rig, &events, "printf X", "X");
    let queued = submit(&rig, "printf Y", 2.0);
    assert_eq!(status(&rig, &queued), PyValue::from("accepted"));

    rig.svc.shutdown_freeze();
    let drained = rig.mgr.shutdown(SAFETY);
    assert_eq!(drained, vec![("t:COM0".to_string(), true)], "排空在 Q 之前收斂");
    assert_eq!(rig.clock.mono_ns(), at, "Q 尚未到");
    assert_no_event(&events, "stop");
    let aborted = ("error", "", false, Some("COMMAND_ABORTED_IN_FLIGHT"), None);
    assert_record(&rig, &id, aborted, "stop 之後的執行中命令");
    let flushed = ("error", "", false, Some("FLUSHED_BY_SHUTDOWN"), None);
    assert_record(&rig, &queued, flushed, "stop 之後的排隊命令");

    rig.clock.advance(Duration::from_secs(3));
    rig.settle();
    assert_record(&rig, &id, aborted, "時鐘越過 Q 與期限之後");
    assert_record(&rig, &queued, flushed, "時鐘越過 Q 與期限之後的排隊命令");
    let uart = dev.take_tx();
    let uart = String::from_utf8_lossy(&uart);
    assert!(uart.ends_with("printf X\n"), "只送出執行中那一筆：{uart:?}");
    assert!(!uart.contains("printf Y"), "排隊命令不得送出：{uart:?}");
}

// ---------------------------------------------------------------------------
// §5.3 第 2 點：等待中 session.list／取消仍能前進（停機見上一支）
// ---------------------------------------------------------------------------

#[test]
fn bc22_rpc_quiet_wait_session_list_and_cancel() {
    let (rig, events) = product_rig("");
    let dev = rig.device(REAL_A).clone();
    let (id, at, _) = arm_candidate(&rig, &events, "printf X", "X");
    dev.on_tx_reply(b"printf Y\n", &reply_bytes("printf Y", "Y"));
    let queued = submit(&rig, "printf Y", 2.0);

    // session.list：等待期間回覆，session 仍 READY、前景忙碌。
    let row = session_row(&rig, "COM0");
    assert_eq!(row.get("state"), Some(&PyValue::from("READY")));
    assert_eq!(row.get("foreground_busy"), Some(&PyValue::Bool(true)));
    assert_eq!(status(&rig, &queued), PyValue::from("accepted"));

    // 取消排隊中的命令：立即 canceled，且不會被送出。
    let canceled = rig.call("command.cancel", &format!(r#"{{"cmd_id":"{queued}"}}"#));
    assert_eq!(canceled.get("ok"), Some(&PyValue::Bool(true)), "{canceled:?}");
    assert_eq!(canceled.get("status"), Some(&PyValue::from("canceled")));
    assert_record(&rig, &queued, ("canceled", "", false, None, None), "取消排隊命令");

    // 取消執行中的命令：RPC 在 Q 之前回覆，紀錄立即 canceled。
    let canceled = rig.call("command.cancel", &format!(r#"{{"cmd_id":"{id}"}}"#));
    assert_eq!(canceled.get("ok"), Some(&PyValue::Bool(true)), "{canceled:?}");
    assert_eq!(canceled.get("status"), Some(&PyValue::from("canceled")));
    assert_eq!(rig.clock.mono_ns(), at, "Q 尚未到");
    assert_no_event(&events, "cancel");
    assert_record(&rig, &id, ("canceled", "", false, None, None), "取消執行中命令");

    // Q 到達後：舊命令不被改寫、被取消的排隊命令不會送出。
    rig.clock.advance(Duration::from_nanos(Q_115200));
    wait_until("前景槽在 Q 之後釋放", || {
        session_row(&rig, "COM0").get("foreground_busy") == Some(&PyValue::Bool(false))
    });
    rig.settle();
    assert_record(&rig, &id, ("canceled", "", false, None, None), "Q 之後執行中命令");
    assert_record(&rig, &queued, ("canceled", "", false, None, None), "Q 之後排隊命令");
    let uart = dev.take_tx();
    let uart = String::from_utf8_lossy(&uart);
    assert!(uart.ends_with("printf X\n"), "{uart:?}");
    assert!(!uart.contains("printf Y"), "被取消的排隊命令不得送出：{uart:?}");
}

// ---------------------------------------------------------------------------
// §5.3 第 3 點：產品預設 Q 不受 rig 的 0 ms 污染（從真入口驗證）
// ---------------------------------------------------------------------------

/// 同一行程內同時存在既有測試台（Q 覆寫 0）與兩個產品值 session（115200／9600）。
/// 三者都經 `command.submit`：既有測試台立即完成且不發靜置事件；產品值 session 各自等自己的 Q。
#[test]
fn bc22_rpc_product_quiet_not_polluted_by_zero_rig() {
    let legacy = ServiceRig::ready_shell();
    let legacy_events = attach_quiet_events(&legacy);
    let (fast, fast_events) = product_rig("");
    let (slow, slow_events) = product_rig(BAUD_9600);
    assert_eq!(quiet_override(&legacy), Some(0), "既有測試台的覆寫只在自己的 manager");
    assert_eq!(quiet_override(&fast), None);
    assert_eq!(quiet_override(&slow), None);

    let (fast_id, fast_at, fast_due) = arm_candidate(&fast, &fast_events, "printf X", "X");
    let (slow_id, slow_at, slow_due) = arm_candidate(&slow, &slow_events, "printf X", "X");
    assert_eq!(fast_due, fast_at + Q_115200);
    assert_eq!(slow_due, slow_at + Q_9600, "Q 取自各 session 自己的 UartProfile");

    let legacy_dev = legacy.device(REAL_A).clone();
    legacy_dev.on_tx_reply(b"printf X\n", &reply_bytes("printf X", "X"));
    let legacy_id = submit(&legacy, "printf X", 2.0);
    wait_status(&legacy, &legacy_id, "done");
    assert_record(&legacy, &legacy_id, ("done", "X", false, None, None), "既有測試台");
    assert_no_event(&legacy_events, "既有測試台（Q=0）不發靜置事件");

    // 既有測試台完成時，兩個產品值 session 仍在等自己的 Q，彼此互不影響。
    assert_running(&fast, &fast_id, "既有測試台完成之後");
    assert_running(&slow, &slow_id, "既有測試台完成之後");
    finish_at_q(&fast, &fast_events, &fast_id, fast_at, Q_115200);
    assert_running(&slow, &slow_id, "115200 session 完成之後");
    finish_at_q(&slow, &slow_events, &slow_id, slow_at, Q_9600);
    assert_record(&fast, &fast_id, ("done", "X", false, None, None), "115200 session");
    assert_record(&slow, &slow_id, ("done", "X", false, None, None), "9600 session");
}

// ---------------------------------------------------------------------------
// §5.3 第 4 點：中間候選 META 與實際 RX／WAL 範圍相同
// ---------------------------------------------------------------------------

#[test]
fn bc22_rpc_middle_candidate_meta_matches_rx_wal_range() {
    let (rig, events) = product_rig("");
    let log = "[   12.3] eth0: link up";
    let dev = rig.device(REAL_A).clone();
    let reply = format!("printf X\r\nX\r\n{PROMPT}{log}\r\n");
    dev.on_tx_reply(b"printf X\n", reply.as_bytes());
    let id = submit(&rig, "printf X", 2.0);
    let LineQuietEvent::Armed { at_ns, due_ns } = next_event(&events, "發布後 Armed") else {
        panic!("第一個靜置事件應為 Armed");
    };
    assert_eq!(due_ns, at_ns + Q_115200);
    finish_at_q(&rig, &events, &id, at_ns, Q_115200);
    // 中間成功一律 partial：prompt 之後的完整 log 行保留在 stdout。
    assert_record(
        &rig,
        &id,
        ("done", &format!("X\n{log}"), true, None, None),
        "中間候選的 command.get",
    );

    let decisions = metas_of_event(&rig, &id, "command_prompt_decision");
    assert_eq!(decisions.len(), 1, "只寫一筆決策 META：{decisions:?}");
    let (meta_seq, meta) = &decisions[0];
    assert_eq!(meta.get("candidate_position"), Some(&PyValue::from("middle")));
    assert_eq!(meta.get("decision_kind"), Some(&PyValue::from("completed")));
    assert_eq!(meta.get("partial"), Some(&PyValue::Bool(true)));
    assert_eq!(int_of(meta, "quiet_required_ns"), Q_115200 as i64);
    assert_eq!(int_of(meta, "quiet_anchor_mono_ns"), at_ns as i64);
    assert_eq!(int_of(meta, "decision_mono_ns"), (at_ns + Q_115200) as i64);

    // 候選座標：以獨立算出的 snapshot 文字（CRLF 正規化後）為準。
    let cleaned = reply.replace("\r\n", "\n");
    let prompt_at = cleaned.find(PROMPT).expect("回覆含 prompt") as i64;
    assert_eq!(int_of(meta, "candidate_start"), prompt_at);
    assert_eq!(int_of(meta, "candidate_end"), prompt_at + PROMPT.len() as i64);
    assert_eq!(int_of(meta, "cut_start"), prompt_at);

    // RX／WAL 範圍：META 的 rx_from／rx_through、wal_after_seq／wal_through_seq 必須等於
    // WAL 中實際記錄的 RX 列（命令之前累積字元數、本次命令視窗的位元組與字元數）。
    let rows = wal_rows(&rig);
    let rx_rows: Vec<(i64, Vec<u8>)> = rows
        .iter()
        .filter(|row| row.get("dir").and_then(PyValue::as_str) == Some("RX"))
        .map(|row| {
            let b64 = row.get("payload_b64").and_then(PyValue::as_str).expect("RX 有 payload_b64");
            (seq_of(row), a2b_base64_lenient(b64.as_bytes()).expect("payload_b64 可解碼"))
        })
        .collect();
    let (after, through) = (int_of(meta, "wal_after_seq"), int_of(meta, "wal_through_seq"));
    let chars = |bytes: &[u8]| String::from_utf8_lossy(bytes).chars().count() as i64;
    let before_chars: i64 = rx_rows.iter().filter(|(seq, _)| *seq <= after).map(|(_, b)| chars(b)).sum();
    let window: Vec<u8> = rx_rows
        .iter()
        .filter(|(seq, _)| *seq > after && *seq <= through)
        .flat_map(|(_, bytes)| bytes.clone())
        .collect();
    assert_eq!(window, reply.as_bytes(), "META 的 WAL 範圍恰為本次命令收到的 RX");
    assert_eq!(int_of(meta, "rx_from"), before_chars, "rx_from＝命令前已發布的字元數");
    assert_eq!(int_of(meta, "rx_through") - int_of(meta, "rx_from"), chars(&window));
    assert_eq!(
        rx_rows.iter().map(|(seq, _)| *seq).max(),
        Some(through),
        "wal_through_seq＝最後一筆 RX 列"
    );
    assert!(*meta_seq > through, "META 在其所涵蓋的 RX 之後寫入");
}

// ---------------------------------------------------------------------------
// §5.3 第 5 點：排除路徑不等 Q
// ---------------------------------------------------------------------------

/// 產品值 session、時鐘凍結：background、明示 `completion_regex`、self-test、recover、interactive
/// 都立即完成，不發任何靜置事件，時鐘全程不動（bootstrap 的登入與 ready probe 見 `product_rig`）。
#[test]
fn bc22_rpc_excluded_paths_do_not_wait_for_q() {
    let (rig, events) = product_rig("");
    let dev = rig.device(REAL_A).clone();

    // background：以 prompt 完成，capture 的 quiet 為既有 2 秒機制，與 line 的 Q 無關。
    dev.on_tx_reply(b"bgcmd\n", &reply_bytes("bgcmd", "BG"));
    let bg = submit_json(&rig, r#"{"selector":"COM0","cmd":"bgcmd","mode":"bg","timeout_s":2.0}"#);
    wait_status(&rig, &bg, "done");
    assert_record(&rig, &bg, ("done", "BG", false, None, None), "background");

    // 明示 completion_regex：以該 regex 完成。
    dev.on_tx_reply(b"cre\n", b"cre\r\nDONE_7\r\nroot@t:/# ");
    let cre = submit_json(
        &rig,
        r#"{"selector":"COM0","cmd":"cre","completion_regex":"DONE_[0-9]+","timeout_s":2.0}"#,
    );
    wait_status(&rig, &cre, "done");
    assert_record(&rig, &cre, ("done", "DONE_7", false, None, None), "completion_regex");

    // self-test：execution-marker probe。
    let test = rig.call("session.self_test", r#"{"selector":"COM0","timeout_s":2.0}"#);
    assert_eq!(test.get("ok"), Some(&PyValue::Bool(true)), "{test:?}");
    assert_eq!(test.get("classification"), Some(&PyValue::from("OK")));
    assert_eq!(test.get("probe_ok"), Some(&PyValue::Bool(true)));

    // recover：Ctrl-C 後等 prompt。
    dev.on_tx_reply(b"\x03", b"^C\r\nroot@t:/# ");
    let recover = rig.call("session.recover", r#"{"selector":"COM0","timeout_s":2.0}"#);
    assert_eq!(recover.get("ok"), Some(&PyValue::Bool(true)), "{recover:?}");
    assert_eq!(recover.get("error_code"), Some(&PyValue::from("PROMPT_TIMEOUT_RECOVERED")));
    assert_eq!(recover.get("stdout"), Some(&PyValue::from("^C")));
    assert_eq!(recover.get("partial"), Some(&PyValue::Bool(true)));
    assert_eq!(recover.get("recovery_action"), Some(&PyValue::from("CTRL_C")));

    // interactive：開啟 lease，不走 prompt 完成。
    let interactive = submit_json(
        &rig,
        r#"{"selector":"COM0","cmd":"top","mode":"interactive","timeout_s":2.0}"#,
    );
    wait_status(&rig, &interactive, "interactive");
    assert_record(&rig, &interactive, ("interactive", "", false, None, None), "interactive");

    assert_eq!(rig.clock.mono_ns(), 0, "排除路徑全程沒有時間消耗");
    assert_no_event(&events, "排除路徑");
}

/// reboot（單獨一條）先於一般完成判定分流。
#[test]
fn bc22_rpc_excluded_reboot_does_not_wait_for_q() {
    let (rig, events) = product_rig("");
    let dev = rig.device(REAL_A).clone();
    dev.on_tx_reply(b"reboot\n", b"reboot\r\nroot@t:/# ");
    let id = submit(&rig, "reboot", 2.0);
    wait_status(&rig, &id, "done");
    let record = get(&rig, &id);
    assert_eq!(text(&record, "partial"), PyValue::Bool(false), "{record:?}");
    assert_eq!(text(&record, "error_code"), PyValue::Null);
    assert_eq!(text(&record, "recovery_action"), PyValue::Null);
    assert_eq!(rig.clock.mono_ns(), 0, "reboot 不等 Q");
    assert_no_event(&events, "reboot");
}

/// passthrough：attach 零 TX 停在 ATTACHED，連續 30 秒無 RX 升 READY；之後的命令以可用 prompt 完成、不等 Q。
#[test]
fn bc22_rpc_excluded_passthrough_does_not_wait_for_q() {
    let rig = ServiceRig::build_product_line_quiet(spec_of(
        format!(
            "profiles:\n  u:\n    platform: passthrough\n    prompt_regex: '(?mi)^(=>|u-boot>|cfe>) $'\n    login_regex: '$^'\n    password_regex: '$^'\n    ready_probe: 'echo __READY__${{nonce}}'\ntargets:\n  - {{com: COM0, profile: u, device_by_id: {BY_ID_A}}}\n"
        ),
        &[],
    ));
    rig.wait_state("COM0", "ATTACHED");
    let events = attach_quiet_events(&rig);
    rig.clock.advance(Duration::from_secs(30));
    let sid = rig.mgr.resolve("COM0").expect("COM0 已建立");
    let control = rig.mgr.actor_control_for_test(&sid).expect("COM0 有 actor");
    control
        .send(sw_core::mailbox::ControlEvent::Tick)
        .expect("喚醒 actor 檢查 passthrough 靜置");
    rig.wait_state("COM0", "READY");
    let ready_at = rig.clock.mono_ns();
    rig.device(REAL_A)
        .on_tx_reply(b"printenv\n", b"printenv\r\nbootcmd=x\r\n=> ");
    let id = submit(&rig, "printenv", 2.0);
    wait_status(&rig, &id, "done");
    assert_record(&rig, &id, ("done", "bootcmd=x", false, None, None), "passthrough");
    assert_eq!(rig.clock.mono_ns(), ready_at, "passthrough 不等 Q");
    assert_no_event(&events, "passthrough");
}
