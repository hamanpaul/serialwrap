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
use sw_proto::pyjson::PyValue;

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
