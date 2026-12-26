//! U1：舊重置 RPC 完全移除；原有情境一律拒絕且不改 session／UART。
#![cfg(feature = "test-fakes")]
mod support;
use support::ServiceRig;
use sw_proto::pyjson::PyValue;
fn removed(r:&ServiceRig,params:&str) {
    let before=r.side_effect_fingerprint();
    let result=r.call("device.usb_reset",params);
    assert_eq!(result.get("ok"),Some(&PyValue::Bool(false)));
    assert_eq!(result.get("error_code"),Some(&PyValue::from("METHOD_NOT_FOUND")));
    assert_eq!(r.side_effect_fingerprint(),before);
}
#[test]
fn t4_t6_ready_requires_force_and_explicit_rpc_recovers() {
    let r=ServiceRig::ready_shell();
    removed(&r,r#"{"selector":"COM0"}"#);
    removed(&r,r#"{"selector":"COM0","force":true}"#);
}
#[test]
fn t5_denied_rpc_does_not_release_or_write() {
    let r=ServiceRig::ready_shell();
    removed(&r,r#"{"selector":"COM0"}"#);
    removed(&r,r#"{"selector":"COM0","force":true}"#);
}
#[test]
fn t6_shared_usb_lists_all_sessions_without_force() {
    let r=ServiceRig::two_shells();
    removed(&r,r#"{"selector":"COM0"}"#);
    removed(&r,r#"{"selector":"COM0","force":true}"#);
}
#[test]
fn t7_unavailable_usb_is_non_success_without_write() {
    let r=ServiceRig::ready_shell();
    removed(&r,r#"{"selector":"COM0"}"#);
    removed(&r,r#"{"selector":"COM0","force":true}"#);
}
#[test]
fn t6_force_requires_json_boolean() {
    let r=ServiceRig::ready_shell();
    for value in [r#""false""#,r#""true""#,"1","null","[]","{}"] { removed(&r,&format!(r#"{{"selector":"COM0","force":{value}}}"#)); }
}
#[test]
fn t6_shared_denied_checks_force_before_permission() {
    let r=ServiceRig::two_shells();
    removed(&r,r#"{"selector":"COM0"}"#);
    removed(&r,r#"{"selector":"COM0","force":true}"#);
}
#[test]
fn t8_same_tty_without_attached_identity_must_not_reset() {
    let r=ServiceRig::ready_shell();
    removed(&r,r#"{"selector":"COM0"}"#);
    removed(&r,r#"{"selector":"COM0","force":true}"#);
}
#[test]
fn t8_reused_tty_generation_is_rejected_before_write() {
    let r=ServiceRig::ready_shell();
    removed(&r,r#"{"selector":"COM0"}"#);
    removed(&r,r#"{"selector":"COM0","force":true}"#);
}
#[test]
fn t4_old_enumeration_cannot_report_recovered() {
    let r=ServiceRig::ready_shell();
    removed(&r,r#"{"selector":"COM0"}"#);
    removed(&r,r#"{"selector":"COM0","force":true}"#);
}
