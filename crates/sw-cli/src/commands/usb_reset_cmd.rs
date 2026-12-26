//! SC-43：明確使用者命令才在本程序重置；RPC 僅讀狀態，不 release、不 attach。
use crate::{argparse::Namespace, ctx::CliCtx, output};
use sw_pal::usb_reset::{UsbResetError, UsbResetHost};
use sw_proto::pyjson::{PyDict, PyValue};
use sw_proto::{error_codes::ErrorCode, session_last_errors::SessionLastError};
fn text<'a>(d: &'a PyDict, k: &str) -> Option<&'a str> {
    d.get(k).and_then(PyValue::as_str)
}
fn fail(code: ErrorCode, message: impl Into<String>) -> PyDict {
    sw_proto::pydict! {"ok"=>false,"error_code"=>code.as_str(),"error"=>message.into()}
}
fn call(
    ctx: &CliCtx,
    endpoint: &str,
    method: &str,
    selector: Option<&str>,
) -> Result<PyDict, PyDict> {
    let params = selector
        .map(|s| sw_proto::pydict! {"selector"=>s})
        .unwrap_or_default();
    let (reply, _) =
        crate::client::rpc_call_once(ctx.p, endpoint, method, &PyValue::Dict(params), 1, 5.0)
            .map_err(|_| fail(ErrorCode::UsbResetUnavailable, "無法讀取 session 狀態"))?;
    if reply.get("ok") != Some(&PyValue::Bool(true)) {
        return Err(reply);
    }
    Ok(reply)
}
fn state(ctx: &CliCtx, endpoint: &str, selector: &str) -> Result<PyDict, PyDict> {
    let r = call(ctx, endpoint, "session.get_state", Some(selector))?;
    match r.get("session") {
        Some(PyValue::Dict(d)) => Ok(d.clone()),
        _ => Err(fail(
            ErrorCode::UsbResetUnavailable,
            "缺少 session 狀態；取消重置",
        )),
    }
}
fn busy(d: &PyDict) -> bool {
    text(d, "state").is_some_and(|s| s.eq_ignore_ascii_case("ready") || s.eq_ignore_ascii_case("flashing"))
        || d.get("foreground_busy") == Some(&PyValue::Bool(true))
        || d.get("outstanding_commands").and_then(PyValue::as_i64).unwrap_or(0) > 0
        // POSIX 的 console_count 含 internal primary；是否有人開著由本次 proc 掃描判定。
        || d.get("console_count").and_then(PyValue::as_i64).unwrap_or(0)
            > i64::from(text(d, "vtty").is_some() && d.get("console_endpoint").is_none())
        || text(d, "interactive_session_id").is_some_and(|s| !s.is_empty())
}
fn quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/_-.:".contains(&c))
    {
        s.into()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}
pub fn run(ctx: &mut CliCtx, ns: &Namespace) -> i32 {
    let args = crate::endpoint_resolve::EndpointArgs {
        endpoint: ns.str("endpoint"),
        socket: ns.str("socket"),
        bench: ns.str("bench"),
    };
    let endpoint = match crate::endpoint_resolve::resolve_endpoint_info(ctx, &args) {
        Ok(r) => r.endpoint,
        Err(_) => {
            let _ = output::print_json(
                &mut ctx.io,
                &fail(ErrorCode::UsbResetUnavailable, "無法解析 RPC endpoint"),
            );
            return 1;
        }
    };
    let host = UsbResetHost::native();
    #[cfg(feature = "test-fakes")]
    let host = ctx
        .p
        .env
        .var("SERIALWRAP_TEST_USB_ROOT")
        .map(|r| UsbResetHost::with_root(std::path::Path::new(&r)))
        .unwrap_or(host);
    let selector = ns.str("selector").unwrap_or("");
    let force = matches!(ns.get("force"), crate::argparse::ArgValue::Bool(true));
    let result = (|| -> Result<PyDict, PyDict> {
        // 只需 endpoint 就能拒絕的情形，必須在 RPC 與本機 USB 查詢之前決定。
        let spec = match sw_proto::endpoint::parse_endpoint(&endpoint) {
            Ok(sw_proto::endpoint::Endpoint::Unix(path)) => sw_pal::traits::EndpointSpec::Unix(crate::argv::decode(&path)),
            _ => return Err(fail(ErrorCode::UsbResetUnavailable,
                "USB 重置須在 daemon 主機使用本機 Unix socket；TCP／bench 端點無法確認裝置空間")),
        };
        let list = call(ctx, &endpoint, "session.list", None)?;
        let initial = state(ctx, &endpoint, selector)?;
        let by = text(&initial, "device_by_id")
            .ok_or_else(|| fail(ErrorCode::UsbResetUnavailable, "session 沒有 by-id"))?;
        let target = host
            .inspect(by)
            .map_err(|e| pal_error(ctx, &endpoint, selector, force, e))?;
        if let Some(attached) = text(&initial, "attached_real_path") {
            host.verify_attached(&target, attached)
                .map_err(|e| pal_error(ctx, &endpoint, selector, force, e))?;
        }
        let rows = list
            .get("sessions")
            .and_then(PyValue::as_array)
            .ok_or_else(|| fail(ErrorCode::UsbResetUnavailable, "缺少 session 清單"))?;
        let affected = PyValue::List(
            target
                .ports
                .iter()
                .map(|port| {
                    let coms = rows
                        .iter()
                        .filter_map(|v| {
                            if let PyValue::Dict(d) = v {
                                Some(d)
                            } else {
                                None
                            }
                        })
                        .filter(|d| {
                            text(d, "attached_real_path") == Some(port.as_str())
                                || text(d, "device_by_id")
                                    .and_then(|s| host.inspect(s).ok())
                                    .is_some_and(|t| t.tty.to_string_lossy() == port.as_str())
                        })
                        .filter_map(|d| text(d, "com").map(PyValue::from))
                        .collect();
                    PyValue::Dict(
                        sw_proto::pydict! {"port"=>port.clone(),"sessions"=>PyValue::List(coms)},
                    )
                })
                .collect(),
        );
        if target.ports.len() > 1 && !force {
            let mut r = fail(
                ErrorCode::UsbResetShared,
                "同一 USB 裝置有其他序列埠，請確認影響後加 --force",
            );
            r.insert("affected_ports", affected);
            return Err(r);
        }
        let health = call(ctx, &endpoint, "health.status", None)?;
        let pid = health
            .get("pid")
            .and_then(PyValue::as_i64)
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
            .ok_or_else(|| {
                fail(
                    ErrorCode::UsbResetUnavailable,
                    "缺少 daemon PID，無法排除其 holder",
                )
            })?;
        host.verify_local_daemon(&*ctx.p.rpc, &spec, pid)
            .map_err(|e| pal_error(ctx, &endpoint, selector, force, e))?;
        let current = state(ctx, &endpoint, selector)?;
        if text(&current, "device_by_id") != Some(by)
            || text(&current, "session_id") != text(&initial, "session_id")
        {
            return Err(fail(
                ErrorCode::UsbResetUnavailable,
                "session 裝置已變更；取消重置",
            ));
        }
        if let Some(attached) = text(&current, "attached_real_path") {
            host.verify_attached(&target, attached)
                .map_err(|e| pal_error(ctx, &endpoint, selector, force, e))?;
        }
        if busy(&current) && !force {
            return Err(fail(
                ErrorCode::UsbResetBusy,
                "session 為 READY／FLASHING、有前景／背景命令、lease 或 human console；請確認後加 --force",
            ));
        }
        let mut paths = target.ports.clone();
        if let Some(vtty) = text(&current, "vtty") {
            paths.push(vtty.into());
        }
        match host.holders(&paths, pid) {
            Ok(pids) if !pids.is_empty() && !force => {
                return Err(fail(
                    ErrorCode::UsbResetBusy,
                    format!("daemon 以外的行程正在使用序列埠／主控 console：{pids:?}"),
                ))
            }
            Err(e) if !force || e.code == ErrorCode::UsbResetPermissionDenied.as_str() =>
                return Err(pal_error(ctx, &endpoint, selector, force, e)),
            _ => {}
        }
        host.verify_local_daemon(&*ctx.p.rpc, &spec, pid)
            .map_err(|e| pal_error(ctx, &endpoint, selector, force, e))?;
        host.reset_attached(&target, text(&current, "attached_real_path"))
            .map_err(|e| pal_error(ctx, &endpoint, selector, force, e))?;
        let reenumerated = host.wait_reenumerated(&target, &*ctx.p.clock);
        let after = state(ctx, &endpoint, selector);
        let (session_state, last_error, recovered) = match after {
            Ok(d) => {
                let same = text(&d, "device_by_id") == Some(by)
                    && text(&d, "session_id") == text(&initial, "session_id");
                let last = d.get("last_error").cloned().unwrap_or(PyValue::Null);
                let cleared = d.get("last_error").is_some()
                    && last != PyValue::from(SessionLastError::TransportStall.as_string());
                (
                    d.get("state").cloned().unwrap_or(PyValue::Null),
                    last,
                    reenumerated && same && cleared,
                )
            }
            Err(_) => (PyValue::Null, PyValue::Null, false),
        };
        let mut r = sw_proto::pydict! {"ok"=>recovered,"reenumerated"=>reenumerated,"session_state"=>session_state,"last_error"=>last_error,"recovered"=>recovered,"busid"=>target.busid,"affected_ports"=>affected};
        r.insert(
            "message",
            PyValue::from(if recovered {
                "已重置，TRANSPORT_STALL 已清除"
            } else {
                "已重置，session 尚未恢復"
            }),
        );
        if !recovered {
            r.insert(
                "error_code",
                PyValue::from(ErrorCode::UsbResetNotRecovered.as_str()),
            );
            r.insert(
                "next_step",
                PyValue::from(format!(
                    "檢查 USB 與 session 狀態，再明確執行 serialwrap session recover --selector {}",
                    quote(selector)
                )),
            );
        }
        Ok(r)
    })();
    let response = result.unwrap_or_else(|r| r);
    let rc = if response.get("ok") == Some(&PyValue::Bool(true)) {
        0
    } else {
        1
    };
    let _ = output::print_json(&mut ctx.io, &response);
    rc
}
fn pal_error(
    ctx: &CliCtx,
    endpoint: &str,
    selector: &str,
    force: bool,
    e: UsbResetError,
) -> PyDict {
    if e.code == ErrorCode::UsbResetPermissionDenied.as_str() {
        let exe = ctx.p.env.current_exe().ok().filter(|p| p.is_absolute());
        let message=match exe {Some(p)=>format!("沒有 USB 重置權限；未變更裝置。請重新執行：sudo {} --socket {} device usb-reset --selector {}{}",quote(&p.to_string_lossy()),quote(endpoint),quote(selector),if force {" --force"}else{""}),None=>"沒有 USB 重置權限，且無法確認 CLI 絕對路徑；取消重置".into()};
        fail(ErrorCode::UsbResetPermissionDenied, message)
    } else {
        fail(
            ErrorCode::parse(e.code).unwrap_or(ErrorCode::UsbResetFailed),
            e.message,
        )
    }
}
