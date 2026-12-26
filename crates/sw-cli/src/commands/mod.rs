//! 原生指令群組分派（P3-T14～P3-T15）。
//!
//! `dispatch` 依 `ns.path()` 做平面 match；未命中回 `INVALID_ARGS`（exit 2）。

use crate::argparse::Namespace;
use crate::ctx::CliCtx;
use crate::output;
use sw_proto::error_codes::ErrorCode;

pub mod benches_cmd;
pub mod connect_cmd;
pub mod daemon_cmd;
pub mod event_cmd;
pub mod profile_cmd;
pub mod remote_cmd;
pub mod rpc_cmds;
pub mod service_cmd;
pub mod skill_cmd;
pub mod usb_reset_cmd;
pub mod supervision_cmd;

pub fn dispatch(ctx: &mut CliCtx, ns: &Namespace) -> i32 {
    let path = ns.path();
    match path.as_slice() {
        ["device", "usb-reset"] => return usb_reset_cmd::run(ctx, ns),
        ["event", ..] => return event_cmd::dispatch_event(ctx, ns),
        ["daemon", "start"] => return daemon_cmd::run_daemon_start(ns, ctx),
        ["daemon", "stop"] => return daemon_cmd::run_daemon_stop(ns, ctx),
        ["daemon", "reload"] => return daemon_cmd::run_daemon_reload(ns, ctx),
        ["daemon", "status"] => return daemon_cmd::run_daemon_status(ns, ctx),
        ["daemon", "restart"] => return daemon_cmd::run_daemon_restart(ns, ctx),
        ["remote", ..] => return remote_cmd::run_remote(ctx, ns),
        ["connect"] => return connect_cmd::run_connect(ns, ctx),
        ["benches"] => return benches_cmd::run_benches(ns, ctx),
        ["skill"] => return skill_cmd::run_skill(ctx, ns),
        ["service"] => return service_cmd::run_service(ns, ctx),
        ["setup"] => return crate::setup_cmd::run_setup(ns, ctx),
        ["doctor"] => return crate::doctor_cmd::run_doctor_cmd(ns, ctx),
        ["supervision-mode"] => return supervision_cmd::run_supervision_mode(ns, ctx),
        ["profile", "test"] => return profile_cmd::run_profile_test(ctx, ns),
        ["device", "release"] => {
            if rpc_cmds::reject_reserved_source(
                ctx,
                ns,
                "source",
                "cli",
                "source",
                "device.release",
                true,
            ) {
                return 1;
            }
        }
        ["session", "interactive-open"] => {
            if rpc_cmds::reject_reserved_source(
                ctx,
                ns,
                "owner",
                "agent",
                "owner",
                "session.interactive_open",
                false,
            ) {
                return 1;
            }
        }
        ["file", "push"] => {
            if rpc_cmds::reject_reserved_source(
                ctx,
                ns,
                "source",
                "agent",
                "source",
                "file.push",
                true,
            ) {
                return 1;
            }
        }
        ["file", "pull"] => {
            if rpc_cmds::reject_reserved_source(
                ctx,
                ns,
                "source",
                "agent",
                "source",
                "file.pull",
                true,
            ) {
                return 1;
            }
        }
        ["cmd", "submit"] => {
            if let Some(code) = rpc_cmds::check_completion_regex(ctx, ns) {
                return code;
            }
            if rpc_cmds::reject_reserved_source(
                ctx,
                ns,
                "source",
                "agent",
                "source",
                "command.submit",
                true,
            ) {
                return 1;
            }
            if let Some(code) = rpc_cmds::check_expect_reboot(ctx, ns) {
                return code;
            }
        }
        _ => {}
    }
    match rpc_cmds::request_for(ns) {
        Some((method, params)) => rpc_cmds::run_rpc(ctx, ns, method, params),
        None => {
            let resp = output::error_resp(ErrorCode::InvalidArgs, None);
            let _ = output::print_json(&mut ctx.io, &resp);
            let _ = output::mirror_err(&mut ctx.io, &resp, None);
            2
        }
    }
}
