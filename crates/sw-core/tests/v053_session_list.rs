//! BC-50：actor 未回應時保留 session 列，全部查詢共用期限。
#![cfg(feature = "test-fakes")]

mod support;

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use support::*;
use sw_core::session_core::SessionRequest;
use sw_core::session_manager::SessionManager;
use sw_core::state_store::LoadedState;
use sw_proto::pyjson::{PyDict, PyValue};

fn assert_schema_fields(row: &PyDict) {
    let schema = sw_proto::pyjson::loads(include_str!("../../../contracts/rpc_schema.json")).unwrap();
    let public = &schema["$defs"]["SessionPublic"];
    for required in public["required"].as_array().unwrap() {
        assert!(row.get(required.as_str().unwrap()).is_some(), "必要欄位：{required:?}");
    }
    let PyValue::Dict(properties) = &public["properties"] else { panic!("schema properties 應為物件"); };
    for (key, value) in &row.0 {
        let property = properties.get(key).unwrap_or_else(|| panic!("schema 未定義欄位 {key}"));
        let actual = match value {
            PyValue::Null => "null", PyValue::Bool(_) => "boolean", PyValue::Int(_) => "integer",
            PyValue::Float(_) => "number", PyValue::Str(_) => "string",
            PyValue::Dict(_) => "object", PyValue::List(_) => "array",
        };
        let declared = &property["type"];
        let accepts = |kind: &PyValue| kind.as_str().is_some_and(|kind| kind == actual || (kind == "number" && actual == "integer"));
        assert!(match declared { PyValue::List(kinds) => kinds.iter().any(accepts), kind => accepts(kind) }, "{key}: {value:?} 不符 {declared:?}");
        if let Some(values) = property["enum"].as_array() { assert!(values.contains(value), "{key}: {value:?}"); }
    }
}

/// 先以交握確認 actor 已停在 request，再查清單；解構時必定放行並回收測試執行緒。
struct PausedActor {
    resume: crossbeam_channel::Sender<()>,
    query: Option<JoinHandle<()>>,
}

impl PausedActor {
    fn new(manager: &Arc<SessionManager>, selector: &str) -> Self {
        let (entered, resume) = manager.pause_next_request_for_test(selector).unwrap();
        let sid = manager.resolve(selector).unwrap();
        let manager = manager.clone();
        let query = std::thread::spawn(move || {
            let _ = manager.route(&sid, SessionRequest::GetState, Duration::from_secs(10));
        });
        entered.recv_timeout(Duration::from_secs(5)).expect("actor 應進入暫停點");
        Self { resume, query: Some(query) }
    }
}

impl Drop for PausedActor {
    fn drop(&mut self) {
        let _ = self.resume.send(());
        if let Some(query) = self.query.take() {
            query.join().expect("測試查詢應正常結束");
        }
    }
}

fn two_sessions() -> ManagerRig {
    let yaml = manager_yaml(&[
        "{com: COM1, profile: t, act_no: 2, alias: second, device_by_id: /s/by-id/usb-B}",
        "{com: COM0, profile: t, act_no: 1, alias: first, device_by_id: /s/by-id/usb-A}",
    ]);
    ManagerRig::with(&yaml, LoadedState::default(), None)
}

#[test]
fn bc50_one_unresponsive_keeps_sorted_rows_and_healthy_content() {
    let m = two_sessions();
    let before = m.mgr.list_sessions();
    assert_eq!(before.len(), 2);
    assert_eq!(s_of(&before[0], "com").as_deref(), Some("COM0"));
    let _paused = PausedActor::new(&m.mgr, "COM0");
    m.mgr.set_query_timeout_for_test(Duration::from_millis(100));
    let rows = m.mgr.list_sessions();
    assert_eq!(rows.len(), 2, "列數只由 manager 登記決定");
    for row in &rows { assert_schema_fields(row); }
    assert_eq!(rows[1], before[1], "正常 actor 的內容不受另一列逾時影響");
    for key in ["session_id", "profile", "com", "alias", "act_no", "device_by_id", "platform", "profile_source", "command_capable", "state"] {
        assert_eq!(rows[0].get(key), before[0].get(key), "保留真實的 manager／最後已知資料：{key}");
    }
    for (key, value) in &before[0].0 {
        assert!(rows[0].get(key).is_some(), "必要欄位不得消失：{key}，原值 {value:?}");
    }
    assert_eq!(rows[0].get("stale"), Some(&PyValue::Bool(true)));
    assert_eq!(s_of(&rows[0], "stale_reason").as_deref(), Some("actor_unresponsive"));
    assert!(rows[1].get("stale").is_none());
    assert!(rows[1].get("stale_reason").is_none());
}

#[test]
fn bc50_two_unresponsive_share_one_deadline() {
    let m = two_sessions();
    let _first = PausedActor::new(&m.mgr, "COM0");
    let _second = PausedActor::new(&m.mgr, "COM1");
    m.mgr.set_query_timeout_for_test(Duration::from_secs(1));
    let manager = m.mgr.clone();
    let (done, finished) = crossbeam_channel::bounded(1);
    let list = std::thread::spawn(move || { done.send(manager.list_sessions()).unwrap(); });
    // 兩個 actor 都已交握停住；一個期限加排程餘裕內必須完成，逐一等兩秒會轉紅。
    let result = finished.recv_timeout(Duration::from_millis(1750));
    let joined = list.join();
    let rows = result.expect("全部 session 必須共用一秒測試期限，不得逐一累加");
    joined.unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.get("stale") == Some(&PyValue::Bool(true))));
    assert_eq!(s_of(&rows[0], "com").as_deref(), Some("COM0"));
    assert_eq!(s_of(&rows[1], "com").as_deref(), Some("COM1"));
}

#[test]
fn bc50_checked_snapshot_still_fails_closed() {
    let m = two_sessions();
    let _paused = PausedActor::new(&m.mgr, "COM0");
    m.mgr.set_query_timeout_for_test(Duration::from_millis(100));
    assert_eq!(m.mgr.list_sessions_checked(), Err("COM0".to_string()));
}

#[test]
fn bc50_stale_attached_session_is_not_a_flash_candidate() {
    let m = ManagerRig::templates_only();
    m.devices(&["/s/by-id/usb-A"]);
    m.mgr.update_devices(&m.snapshot());
    m.mgr.bootstrap_attach();
    m.wait_sessions(1);
    m.wait_state("COM0", "ATTACHED");
    assert_eq!(m.mgr.flash_candidates().len(), 1);
    let _paused = PausedActor::new(&m.mgr, "COM0");
    m.mgr.set_query_timeout_for_test(Duration::from_millis(100));
    let rows = m.mgr.list_sessions();
    assert_eq!(rows.len(), 1, "未回應仍保留列");
    assert_eq!(s_of(&rows[0], "state").as_deref(), Some("ATTACHED"));
    assert!(m.mgr.flash_candidates().is_empty(), "最後已知 ATTACHED 不代表目前可燒錄");
}

#[test]
fn bc50_stale_busy_session_preserves_nondefault_values_without_invented_telemetry() {
    let m = ManagerRig::single_target(SHELL_PROFILE).ready();
    m.device("/dev/ttyOLD").script_write(vec![sw_pal::fakes::FakeWriteStep::BlockUntilCancel { accept_before_cancel: 4 }]);
    let sid = m.mgr.resolve("COM0").unwrap();
    let submitted = m.mgr.route(&sid, SessionRequest::Submit(agent_submit("sleep 1")), Duration::from_secs(5)).unwrap();
    assert_eq!(submitted.get("ok"), Some(&PyValue::Bool(true)));
    wait_until("命令已占用前景", || m.session("COM0").get("foreground_busy") == Some(&PyValue::Bool(true)));
    let before = m.session("COM0");
    let _paused = PausedActor::new(&m.mgr, "COM0");
    m.mgr.set_query_timeout_for_test(Duration::from_millis(100));
    let rows = m.mgr.list_sessions();
    assert_eq!(rows.len(), 1);
    assert_schema_fields(&rows[0]);
    for key in ["state", "bridge_generation", "foreground_busy", "outstanding_commands", "console_count"] {
        assert_eq!(rows[0].get(key), before.get(key), "非空欄位保留最後已知值：{key}");
    }
    assert_eq!(rows[0].get("foreground_busy"), Some(&PyValue::Bool(true)));
    for key in ["attached_real_path", "last_rx_age_s", "last_tx_age_s", "rx_bytes_last_10s", "idle_for_ms", "capture", "interactive_session_id"] {
        assert_eq!(rows[0].get(key), Some(&PyValue::Null), "未知欄位不能捏造正常值：{key}");
    }
    assert!(rows[0].get("transport_health").is_none());
}

#[test]
fn bc50_stopped_actors_do_not_remove_registered_rows() {
    let m = ManagerRig::single_target(SHELL_PROFILE).ready();
    let before = m.mgr.list_sessions();
    m.mgr.shutdown(Duration::from_secs(5));
    m.mgr.set_query_timeout_for_test(Duration::from_millis(100));
    let rows = m.mgr.list_sessions();
    assert_eq!(rows.len(), before.len());
    for (row, prior) in rows.iter().zip(before) {
        assert_eq!(row.get("session_id"), prior.get("session_id"));
        assert_eq!(row.get("stale"), Some(&PyValue::Bool(true)));
        assert_schema_fields(row);
    }
}
