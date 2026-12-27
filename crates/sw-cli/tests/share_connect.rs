//! W4：真實 CLI 的新路徑必須早於固定 bench 查詢，錯誤不反射秘密。
use std::{
    io::Write,
    process::{Command, Stdio},
};

#[path = "../../sw-share/tests/support/binaries.rs"]
mod binaries;

fn cli_at(exe: &std::path::Path, args: &[&str], input: &[u8]) -> std::process::Output {
    let root = tempfile::tempdir().unwrap();
    let mut child = Command::new(exe)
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

fn cli(args: &[&str], input: &[u8]) -> std::process::Output {
    cli_at(binaries::cli(), args, input)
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

#[test]
fn disconnect_diagnosis_requires_authenticated_evidence_missing_helper() {
    let bundle = tempfile::tempdir().unwrap();
    let exe = bundle.path().join(format!("serialwrap{}", std::env::consts::EXE_SUFFIX));
    // 只有 WSL staging 讀不到建置端的絕對路徑；其餘（含原生 Windows Cargo）直接用本次建置的 CLI。
    let source = binaries::staged_here().map_or_else(|| env!("CARGO_BIN_EXE_serialwrap").into(), |(cli, _)| cli);
    std::fs::copy(source, &exe).unwrap();
    let result = cli_at(&exe, &["connect", "--code-stdin"], b"sw1:missing-helper-canary\n");
    assert_eq!(result.status.code(), Some(1));
    let out = String::from_utf8(result.stdout).unwrap();
    assert!(out.contains("SHARE_TUNNEL_UNREACHABLE"), "{out}");
    assert!(!out.contains("missing-helper-canary"));
    assert!(!String::from_utf8(result.stderr).unwrap().contains("missing-helper-canary"));
}

/// 原生 Windows CI 直接跑 `cargo test --workspace`，沒有 staging；只有明確收到路徑才採用配對。
#[test]
fn pair_comes_from_staging_only_when_path_is_given() {
    use sw_pal::BackendKind::{Posix, Win};
    for native in [Posix, Win] {
        assert_eq!(binaries::staged(native, None), None, "{native:?} 未收到配對路徑時必須由 Cargo 提供");
    }
    let dir = std::path::Path::new("staging");
    for (native, suffix) in [(Posix, ""), (Win, ".exe")] {
        assert_eq!(
            binaries::staged(native, Some(dir.into())),
            Some((dir.join(format!("serialwrap{suffix}")), dir.join(format!("serialwrap-share-client{suffix}")))),
        );
    }
}
