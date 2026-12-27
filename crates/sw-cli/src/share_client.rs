//! W4 私有 pipe；主 CLI 不連結 TLS／WebSocket。
use crate::{bench_state, ctx::CliCtx, output, remote_tunnel::TunnelError};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use sw_pal::process::{HandlerAbort, HandlerOutcome, HandlerSpec};
use sw_proto::error_codes::ErrorCode;
use sw_proto::pyjson::{dumps_dict, loads, PyDict, PyValue, CLI_STDOUT};

pub(crate) const UNREACHABLE_MESSAGE: &str = "分享代理不可達；未改連本機 daemon。";

#[inline(never)]
fn alias_dir(ctx: &CliCtx<'_>, code: &str) -> PathBuf {
    let mut path = PathBuf::from(&ctx.paths.run_dir);
    path.push("shares");
    if !code.is_empty() {
        path.push(code);
    }
    path
}
pub(crate) fn has_entries(ctx: &CliCtx<'_>) -> bool {
    ctx.p
        .fs
        .exists(&alias_dir(ctx, ""))
}
pub(crate) fn is_temporary(ctx: &CliCtx<'_>, code: &str) -> bool {
    valid_alias(code)
        && ctx
            .p
            .fs
            .exists(&alias_dir(ctx, code))
}
pub(crate) fn valid_alias(code: &str) -> bool {
    code.strip_prefix("share-").is_some_and(|s| {
        s.len() == 16
            && s.bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}
pub(crate) fn owns_endpoint(ctx: &CliCtx<'_>, code: &str, endpoint: &str) -> bool {
    valid_alias(code) && {
        let mut path = alias_dir(ctx, code);
        path.push("rpc.sock");
        Path::new(endpoint) == path
    }
}
#[cold]
fn failure() -> TunnelError {
    TunnelError::coded(ErrorCode::ShareTunnelUnreachable.as_str(), Some(UNREACHABLE_MESSAGE.into()))
}
pub(crate) fn invoke(ctx: &CliCtx<'_>, op: &str, code: &str) -> Result<PyDict, TunnelError> {
    let exe = std::env::current_exe().map_err(|_| failure())?;
    let name = if ctx.p.caps.path_flavor == sw_pal::PalPathFlavor::Windows {
        "serialwrap-share-client.exe"
    } else {
        "serialwrap-share-client"
    };
    let helper = exe
        .parent()
        .ok_or_else(failure)?
        .join(name);
    let mut request = PyDict::new();
    for (key, value) in [
        ("op", if op == "connect" { "launch" } else { op }),
        ("code", code),
        ("run_dir", &ctx.paths.run_dir),
        ("state_path", &bench_state::state_path(ctx)),
        ("benches_path", &bench_state::benches_yaml_path(ctx)),
    ] {
        request.insert(key, PyValue::Str(value.into()));
    }
    #[cfg(feature = "test-fakes")]
    if let Some(address) = ctx.env.get("SERIALWRAP_TEST_SHARE_PROVIDER") {
        request.insert("test_provider", PyValue::Str(address.into()));
    }
    let mut input = dumps_dict(&request, &CLI_STDOUT).into_bytes();
    input.push(b'\n');
    // 重用既有的空環境、私有 stdin pipe 與有界輸出；背景代理由 helper 啟動。
    let spec = HandlerSpec {
        argv: vec![helper.to_string_lossy().into_owned()],
        env: Vec::new(),
        stdin: input,
        timeout: Duration::from_secs(120),
        tail_bytes: 65537,
    };
    let raw = match ctx.p.handlers.run(&spec, &HandlerAbort::new()) {
        HandlerOutcome::Completed { stdout_tail, .. } if stdout_tail.len() <= 65536 => stdout_tail,
        _ => return Err(failure()),
    };
    match loads(std::str::from_utf8(&raw).map_err(|_| failure())?).map_err(|_| failure())? {
        PyValue::Dict(reply) => Ok(reply),
        _ => Err(failure()),
    }
}
#[inline(never)]
pub(crate) fn stdin_connect(ctx: &mut CliCtx<'_>) -> i32 {
    let reply = match sw_pal::share_client::read_code() {
        Ok(code) => invoke(ctx, "connect", &code),
        Err(_) => Err(TunnelError::coded(
            ErrorCode::ShareInviteInvalid.as_str(),
            Some("無法讀取連線碼".into()),
        )),
    };
    let value = reply.unwrap_or_else(|e| crate::commands::benches_cmd::tunnel_error_response(&e));
    let _ = output::print_json(&mut ctx.io, &value);
    if value.get_truthy("ok") {
        0
    } else {
        1
    }
}
/// 先找同目錄；安裝根 `bin` 只有主執行檔的複本，這時改用同一安裝根、同版本的 `versions/<版本>/bin`。
#[cold]
fn helper(exe: &Path) -> PathBuf {
    let beside = exe.with_file_name("serialwrap-share.exe");
    let mut own = exe.with_file_name("..");
    for part in ["versions", sw_proto::version::VERSION, "bin", "serialwrap-share.exe"] {
        own.push(part);
    }
    if !beside.exists() && own.exists() { own } else { beside }
}
/// 分享端狀態機在獨立 helper；這裡只原樣轉交參數，成功時由 helper 決定結束碼。
#[inline(never)]
pub(crate) fn share(ctx: &mut CliCtx<'_>, tail: &[std::ffi::OsString]) -> i32 {
    if ctx.p.caps.native_backend == sw_pal::BackendKind::Win {
        if let Ok(exe) = std::env::current_exe() {
            let mut argv = vec![helper(&exe).into_os_string()];
            argv.extend_from_slice(tail);
            let _ = ctx.p.process.exec_or_wait(&argv, &[]);
        }
    }
    let resp = output::error_resp(ErrorCode::ShareUnsupported, Some("只能在 Windows 執行，並需要隨附的 serialwrap-share.exe"));
    let _ = output::print_json(&mut ctx.io, &resp);
    let _ = output::mirror_err(&mut ctx.io, &resp, Some("share"));
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installed_cli_finds_the_helper_in_its_own_version_directory() {
        let root = tempfile::tempdir().unwrap();
        let (bin, versions) = (root.path().join("bin"), root.path().join("versions"));
        let own = versions.join(sw_proto::version::VERSION).join("bin");
        let other = versions.join("0.0.1").join("bin");
        let at = |dir: &Path| dir.join("serialwrap-share.exe");
        for dir in [&bin, &own, &other] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(at(&other), b"").unwrap();
        assert_eq!(helper(&bin.join("serialwrap.exe")), at(&bin), "其他版本的 helper 不能用");
        std::fs::write(at(&own), b"").unwrap();
        assert_eq!(helper(&bin.join("serialwrap.exe")).canonicalize().unwrap(), at(&own).canonicalize().unwrap());
        assert_eq!(helper(&own.join("serialwrap.exe")), at(&own), "直接由版本目錄執行時就是同目錄");
    }
}
