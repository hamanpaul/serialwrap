//! W4 私有 pipe；主 CLI 不連結 TLS／WebSocket。
use crate::{bench_state, ctx::CliCtx, output, remote_tunnel::TunnelError};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::Path,
    process::{Command, Stdio},
};
use sw_proto::error_codes::ErrorCode;
use sw_proto::pyjson::{dumps_dict, loads, PyDict, PyValue, CLI_STDOUT};

pub(crate) fn has_entries(ctx: &CliCtx<'_>) -> bool {
    ctx.p
        .fs
        .exists(&Path::new(&ctx.paths.run_dir).join("shares"))
}
pub(crate) fn is_temporary(ctx: &CliCtx<'_>, code: &str) -> bool {
    valid_alias(code)
        && ctx
            .p
            .fs
            .exists(&Path::new(&ctx.paths.run_dir).join("shares").join(code))
}
pub(crate) fn valid_alias(code: &str) -> bool {
    code.strip_prefix("share-").is_some_and(|s| {
        s.len() == 16
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    })
}
pub(crate) fn owns_endpoint(ctx: &CliCtx<'_>, code: &str, endpoint: &str) -> bool {
    valid_alias(code)
        && Path::new(endpoint)
            == Path::new(&ctx.paths.run_dir)
                .join("shares")
                .join(code)
                .join("rpc.sock")
}
fn failure() -> TunnelError {
    TunnelError::coded(ErrorCode::ShareTunnelUnreachable.as_str(), Some("分享代理不可用；請確認同 bundle 的 serialwrap-share-client，或重新取得分享。未連到本機 daemon。".into()))
}
pub(crate) fn invoke(ctx: &CliCtx<'_>, op: &str, code: &str) -> Result<PyDict, TunnelError> {
    let exe = std::env::current_exe().map_err(|_| failure())?;
    let mut helper = exe
        .parent()
        .ok_or_else(failure)?
        .join("serialwrap-share-client");
    if ctx.p.caps.path_flavor == sw_pal::PalPathFlavor::Windows {
        helper.set_extension("exe");
    }
    let mut request = PyDict::new();
    for (key, value) in [
        ("op", op),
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
    let mut child = Command::new(helper)
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| failure())?;
    let sent = child.stdin.take().ok_or_else(failure).and_then(|mut pipe| {
        writeln!(pipe, "{}", dumps_dict(&request, &CLI_STDOUT)).map_err(|_| failure())
    });
    let result = sent.and_then(|_| {
        let mut raw = Vec::new();
        BufReader::new(child.stdout.take().ok_or_else(failure)?)
            .take(65537)
            .read_until(b'\n', &mut raw)
            .map_err(|_| failure())?;
        if raw.len() > 65536 {
            return Err(failure());
        }
        match loads(std::str::from_utf8(&raw).map_err(|_| failure())?).map_err(|_| failure())? {
            PyValue::Dict(reply) => Ok(reply),
            _ => Err(failure()),
        }
    });
    // 成功 connect 的 helper 自行持有 socket；其餘呼叫均回收本次子行程。
    if op != "connect"
        || !result
            .as_ref()
            .is_ok_and(|v| v.get_truthy("ok") && !v.get_truthy("already_running"))
    {
        let _ = child.wait();
    }
    result
}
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
