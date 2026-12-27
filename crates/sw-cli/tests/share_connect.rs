//! W4：真實 CLI 的新路徑必須早於固定 bench 查詢，錯誤不反射秘密。
use std::{
    io::Write,
    process::{Command, Stdio},
};

fn cli(args: &[&str], input: &[u8]) -> std::process::Output {
    let root = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_serialwrap"))
        .args(args)
        .env_clear()
        .env("HOME", root.path())
        .env("SERIALWRAP_CONFIG_DIR", root.path().join("config"))
        .env("SERIALWRAP_STATE_DIR", root.path().join("state"))
        .env("SERIALWRAP_RUN_DIR", root.path().join("run"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn used_invite_and_url_only_have_no_authority_invalid_code_before_bench_lookup() {
    let result = cli(&["connect", "sw1:private-canary"], b"");
    assert!(!result.status.success());
    let out = String::from_utf8(result.stdout).unwrap();
    assert!(out.contains("SHARE_INVITE_INVALID"), "{out}");
    assert!(!out.contains("private-canary"));
    assert!(!String::from_utf8(result.stderr)
        .unwrap()
        .contains("private-canary"));
}

#[test]
fn used_invite_and_url_only_have_no_authority_code_stdin() {
    let result = cli(&["connect", "--code-stdin"], b"sw1:stdin-canary\n");
    assert_eq!(result.status.code(), Some(1));
    assert!(String::from_utf8(result.stdout)
        .unwrap()
        .contains("SHARE_INVITE_INVALID"));
    assert!(!String::from_utf8(result.stderr)
        .unwrap()
        .contains("stdin-canary"));
}
