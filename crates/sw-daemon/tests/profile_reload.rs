//! issue 182：L1～L9 的 catalog／RPC 回歸；僅使用記憶體 UART，事件等待的安全網為 30 秒。
#![cfg(feature = "test-fakes")]
mod support;
use support::*;
use std::sync::{Arc, Mutex};
use sw_core::profile_catalog::{ProfileCandidate, ProfileRef, ProfileSource, ReloadError};
use sw_proto::config_types::{load_profiles, ProfileFs};
use sw_proto::pycompat::PyOsError;
use sw_proto::pyjson::{PyDict, PyValue};
use sw_proto::pypath::PathFlavor;

struct TextFs(String);
impl ProfileFs for TextFs {
    fn flavor(&self) -> PathFlavor { PathFlavor::Posix }
    fn is_dir(&self, _: &str) -> bool { true }
    fn list_dir(&self, _: &str) -> Result<Vec<String>, PyOsError> { Ok(vec!["test.yaml".into()]) }
    fn read_bytes(&self, _: &str) -> Result<Vec<u8>, PyOsError> { Ok(self.0.as_bytes().to_vec()) }
    fn expanduser(&self, p: &str) -> String { p.into() }
}
struct Source(Mutex<String>);
impl ProfileSource for Source {
    fn read(&self) -> Result<ProfileCandidate, ReloadError> {
        let text = self.0.lock().unwrap().clone();
        let load = load_profiles("/profiles", &TextFs(text.clone()))
            .map_err(|e| ReloadError::invalid("/profiles/test.yaml", e.to_string()))?;
        Ok(ProfileCandidate { load, refs: vec![ProfileRef {
            path: "/profiles/test.yaml".into(), mtime_ns: 42,
            digest: sw_proto::digest::sha256_hex(text.as_bytes()),
        }] })
    }
}
fn target_line(com: &str, by_id: &str) -> String {
    format!("  - {{com: {com}, profile: t, device_by_id: {by_id}}}\n")
}
fn yaml(timeout: u32, extra: &str) -> String {
    format!("profiles:\n  t:\n    platform: shell\n    prompt_regex: 'root@fake:~# '\n    ready_probe: 'echo {{nonce}}'\n    timeout_s: {timeout}\ntargets:\n{}{}{}", target_line("COM0", BY_ID_A), target_line("COM1", BY_ID_B), extra)
}
fn rig() -> (ServiceRig, Arc<Source>) {
    let rig = ServiceRig::two_shells();
    let source = Arc::new(Source(Mutex::new(yaml(10, ""))));
    rig.mgr.set_profile_source(source.clone(), source.read().unwrap());
    (rig, source)
}
fn reload(r: &ServiceRig) -> PyDict { r.call("daemon.reload", "{}") }
fn generation(r: &ServiceRig) -> PyValue {
    r.call("health.status", "{}").get("profile_generation").expect("L7 世代必須可見").clone()
}
fn assert_ok(r: &PyDict) { assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}"); }

#[test]
fn l1_invalid_yaml_preserves_catalog_and_names_file() {
    let (r, s) = rig(); let before = generation(&r);
    *s.0.lock().unwrap() = "profiles: [".into();
    let reply = reload(&r);
    assert_eq!(reply.get("ok"), Some(&PyValue::Bool(false)));
    assert!(format!("{reply:?}").contains("/profiles/test.yaml"));
    assert_eq!(generation(&r), before);
}
#[test]
fn l2_reload_preserves_two_ready_generations_and_uart_bytes() {
    let (r, s) = rig(); let before = r.call("session.list", "{}");
    let tx: Vec<_> = r.devices.values().map(|d| d.tx_since(0)).collect();
    *s.0.lock().unwrap() = yaml(19, ""); assert_ok(&reload(&r));
    assert_eq!(r.call("session.list", "{}"), before);
    assert_eq!(r.devices.values().map(|d| d.tx_since(0)).collect::<Vec<_>>(), tx);
}
#[test]
fn l3_catalog_snapshot_remains_immutable_across_reload() {
    let (r, s) = rig(); let old = r.mgr.profile_catalog();
    *s.0.lock().unwrap() = yaml(19, ""); assert_ok(&reload(&r));
    assert_eq!(old.load.templates[0].timeout_s, 10.0);
    assert_eq!(r.mgr.profile_catalog().load.templates[0].timeout_s, 19.0);
    assert!(old.generation < r.mgr.profile_catalog().generation);
}
#[test]
fn l4_yaml_target_updates_only_after_clear() {
    let (r, s) = rig(); let before = r.mgr.profile_for_test("t:COM0").unwrap();
    let other = r.mgr.profile_for_test("t:COM1").unwrap();
    *s.0.lock().unwrap() = yaml(19, ""); assert_ok(&reload(&r));
    assert_eq!(r.mgr.profile_for_test("t:COM0").unwrap(), before);
    assert_ok(&r.call("session.clear", r#"{"selector":"COM0"}"#));
    assert!(r.mgr.wait_attach_idle_for_test(BY_ID_A, std::time::Duration::from_secs(30)));
    assert_eq!(r.mgr.profile_for_test("t:COM0").unwrap().template.timeout_s, 19.0);
    assert_eq!(r.mgr.profile_for_test("t:COM1").unwrap(), other);
}
#[test]
fn l5_new_target_is_detached_without_open() {
    let (r, s) = rig(); *s.0.lock().unwrap() = yaml(10, &target_line("COM2", BY_ID_C));
    assert_ok(&reload(&r));
    let row = r.mgr.list_sessions().into_iter().find(|s| s.get("com").and_then(PyValue::as_str) == Some("COM2")).unwrap();
    assert_eq!(row.get("state").and_then(PyValue::as_str), Some("DETACHED"));
    assert!(r.mgr.profile_for_test("t:COM2").is_some());
}
#[test]
fn l6_changed_deleted_duplicate_and_claimed_owners_rollback() {
    let (r, s) = rig(); let before = generation(&r);
    for bad in [yaml(10, "").replace(BY_ID_A, BY_ID_C), yaml(10, "").replace(&target_line("COM0", BY_ID_A), ""), yaml(10, &target_line("COM2", BY_ID_A)), yaml(10, &target_line("COM0", BY_ID_C))] {
        *s.0.lock().unwrap() = bad; let reply = reload(&r);
        assert_eq!(reply.get("error_code").and_then(PyValue::as_str), Some("PROFILE_RELOAD_CONFLICT"), "{reply:?}");
        assert_eq!(generation(&r), before);
    }
}
#[test]
fn l7_initial_status_has_source_mtime_and_digest() {
    let (r, _) = rig(); let reply = r.call("health.status", "{}");
    assert!(reply.get("profile_generation").is_some());
    assert!(reply.get("profile_loaded_at").is_some());
    let refs = format!("{:?}", reply.get("profile_refs"));
    assert!(refs.contains("test.yaml") && refs.contains("mtime_ns") && refs.contains("digest"));
}
#[test]
fn l8_concurrent_reload_never_regresses_generation() {
    let (r, _) = rig(); let mgr = r.mgr.clone();
    let other = std::thread::spawn(move || mgr.reload_profiles());
    assert_ok(&reload(&r)); assert_ok(&other.join().unwrap());
    assert_eq!(r.mgr.profile_catalog().generation, 3);
}
#[test]
fn l9_reload_uses_profile_source_only() {
    let (r, s) = rig(); *s.0.lock().unwrap() = yaml(23, ""); assert_ok(&reload(&r));
    assert_eq!(r.mgr.profile_catalog().load.templates[0].timeout_s, 23.0);
}
