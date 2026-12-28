#![cfg(all(test, unix))]
#![cfg(feature = "test-fakes")]
//! W4：代理本身的回覆遺失也必須回報未知，不能啟動本機 daemon。
mod support;
use support::TestEnv;

#[test]
fn lost_submit_reply_never_replays_tx_when_local_proxy_dies() {
    let t = TestEnv::posix();
    let code = "share-0123456789abcdef";
    let endpoint = t
        .run_dir()
        .join("shares")
        .join(code)
        .join("rpc.sock")
        .to_string_lossy()
        .into_owned();
    let state = format!("{{\"{code}\":\"{endpoint}\"}}");
    let t = t
        .with_bench_state(&state)
        .with_rpc_ok(&endpoint, "command.submit", r#"{"ok":true}"#)
        .with_rpc_fail_after_send(&endpoint, "command.submit");
    let (rc, out, _) = t.run(&[
        "--bench",
        code,
        "--retries",
        "3",
        "cmd",
        "submit",
        "--selector",
        "COM20",
        "--cmd",
        "marker",
    ]);
    assert_eq!(rc, 2, "{out}");
    assert!(out.contains("SHARE_OUTCOME_UNKNOWN"), "{out}");
    assert_eq!(t.rpc().request_count(&endpoint, "command.submit"), 1);
    assert!(t.calls().is_empty(), "不得啟動本機 daemon");
}

#[test]
fn stale_share_alias_cannot_fall_back_to_local_com_proxy_missing() {
    let t = TestEnv::posix();
    let code = "share-0123456789abcdef";
    let endpoint = t
        .run_dir()
        .join("shares")
        .join(code)
        .join("rpc.sock")
        .to_string_lossy()
        .into_owned();
    let t = t
        .with_bench_state(&format!("{{\"{code}\":\"{endpoint}\"}}"))
        .with_rpc_refused(&endpoint);
    let (_, out, _) = t.run(&["--bench", code, "session", "list"]);
    assert!(out.contains("SHARE_TUNNEL_UNREACHABLE"), "{out}");
    assert!(t.calls().is_empty(), "不得啟動本機 daemon");
}
