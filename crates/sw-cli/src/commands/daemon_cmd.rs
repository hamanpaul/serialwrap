//! `daemon` 群組與 SC-18 首次需求啟動（P4-T7）。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use sw_pal::proc_scan::{DaemonProc, ProcIdentity};
use sw_pal::service_ctl::{ServiceAction, SupervisionMode};
use sw_proto::endpoint::{parse_endpoint, Endpoint};
use sw_proto::error_codes::ErrorCode;
use sw_proto::pycompat::py_truthy;
use sw_proto::pyjson::{PyDict, PyInt, PyValue};
use sw_proto::pypath::{self, HomeLookup, PathFlavor};
use sw_proto::runtime_paths::EnvSnapshot;
use sw_proto::yaml11::{py_str_of, py_truthy_of};

use crate::argparse::{ArgValue, Namespace};
use crate::cli_trace::{format_trace_line, resolve_cli_trace_level, trace_enabled};
use crate::client::{self, ClientCrash, FailPhase, RpcFailure};
use crate::commands::service_cmd;
use crate::commands::supervision_cmd::{load_config_or_report, ConfigErrorReport};
use crate::ctx::CliCtx;
use crate::endpoint_resolve::{
    local_default_endpoint, print_endpoint_resolution_error, resolve_endpoint_info, EndpointArgs,
    ResolveFailure, ResolvedEndpoint,
};
use crate::output;

pub fn run_daemon_start(ns: &Namespace, ctx: &mut CliCtx<'_>) -> i32 {
    let is_win = crate::endpoint_resolve::rpc_backend_is_win(ctx);
    if let Some(endpoint) = ns.str("endpoint").filter(|value| !value.is_empty()) {
        if !is_win || !loopback_endpoint(endpoint) {
            let message = if is_win {
                "--endpoint 於 daemon start 僅接受 loopback tcp://（127.0.0.1/localhost/::1）作為本機 bind 位址"
            } else {
                "--endpoint 不支援 daemon start（daemon 只能在本機啟動）"
            };
            let resp = error(ErrorCode::RemoteNotSupported, message);
            emit(ctx, &resp, Some("daemon start"), 2);
            return 2;
        }
    }
    if let (Some(endpoint), Some(socket)) = (ns.str("endpoint"), ns.str("socket")) {
        if !endpoint.is_empty() && endpoint != socket {
            let resp = error(
                ErrorCode::InvalidArgs,
                "--endpoint 與 --socket 不一致；daemon start 請擇一指定 bind 位址",
            );
            emit(ctx, &resp, Some("daemon start"), 2);
            return 2;
        }
    }
    let cfg = match load_config_or_report(
        ctx,
        ConfigErrorReport::JsonInternalError("daemon start".to_string()),
    ) {
        Ok(config) => config,
        Err(code) => return code,
    };
    let mode_name = cfg
        .mode()
        .filter(|value| py_truthy_of(value))
        .map(py_str_of)
        .unwrap_or_else(|| "on-demand".to_string());
    let mode = SupervisionMode::parse(&mode_name);
    if matches!(mode, SupervisionMode::OnDemand) {
        return run_daemon_start_on_demand(ns, ctx);
    }

    let raw_mode = match cfg.mode().filter(|value| py_truthy_of(value)) {
        Some(value) => match service_cmd::yvalue_to_pyvalue(value) {
            Ok(raw) => raw,
            Err(message) => {
                let _ = ctx.io.err_str(&format!("{message}\n"));
                return 1;
            }
        },
        None => PyValue::Str("on-demand".to_string()),
    };
    run_daemon_start_with_mode(ns, ctx, mode, Some(raw_mode))
}

fn run_daemon_start_with_mode(
    ns: &Namespace,
    ctx: &mut CliCtx<'_>,
    mode: SupervisionMode,
    raw_mode: Option<PyValue>,
) -> i32 {
    if matches!(mode, SupervisionMode::OnDemand) {
        return run_daemon_start_on_demand(ns, ctx);
    }
    service_cmd::run_service_action_with_mode_value_and_on_demand_fallback(
        ctx,
        &mode,
        flag(ns, "with_sudo"),
        raw_mode,
        |ctx, rerouted_mode, rerouted_raw_mode, serialization_error| {
            if let Some(message) = serialization_error {
                let _ = ctx.io.err_str(&format!("{message}\n"));
                return Some(1);
            }
            let Some(mode) = rerouted_mode else {
                return Some(1);
            };
            Some(run_daemon_start_with_mode(
                ns,
                ctx,
                mode.clone(),
                rerouted_raw_mode.cloned(),
            ))
        },
    )
}

fn run_daemon_start_on_demand(ns: &Namespace, ctx: &mut CliCtx<'_>) -> i32 {
    let is_win = crate::endpoint_resolve::rpc_backend_is_win(ctx);
    let resolved = match resolve_local(ns, ctx) {
        Ok(value) => value,
        Err(error) => return report_resolve_failure(ctx, error, "daemon start"),
    };
    if let Some(outcome) = rpc(
        ctx,
        &resolved,
        "health.ping",
        0.5,
        &PyValue::Dict(PyDict::new()),
    ) {
        trace(
            ctx,
            &resolved,
            "health.ping",
            0.5,
            &outcome.resp,
            &outcome.meta,
        );
        if outcome.resp.get_truthy("ok") {
            return print_already_running(ctx, &resolved.endpoint);
        }
    }

    let socket = resolved.endpoint.clone();
    // issue 505：一次啟動只掃描一次行程；同時給 D5（其他 socket）與 D1（同一個 socket 的舊 daemon）使用。
    let mut old_daemons: Vec<DaemonProc> = Vec::new();
    if let Ok(daemons) = ctx.p.procs.serialwrapd_instances() {
        let cwd = process_cwd();
        if !flag(ns, "force_spawn") {
            if let Some(existing) = find_conflicting_daemon_with_home(
                &socket,
                &daemons,
                &cwd,
                path_flavor(ctx),
                context_home(ctx).as_deref(),
            ) {
                let known_socket = existing.socket.as_deref();
                let shown_socket =
                    known_socket.unwrap_or("未知（無法從 /proc 讀出 --socket，可能是舊版 daemon）");
                let hint = match known_socket {
                    Some(value) => format!(
                        "改用 --socket {value} 指向現有 daemon；確認後要強制另起才加 --force-spawn"
                    ),
                    None => "先用 `serialwrap daemon status`（看 multi_open_detail）確認現有 daemon 的 socket；確認後要強制另起才加 --force-spawn".to_string(),
                };
                let mut resp = error(
                    ErrorCode::DaemonAlreadyRunningElsewhere,
                    &format!(
                        "偵測到另一個 serialwrapd（pid={}）綁在 {shown_socket}，與本次 daemon start 目標 {socket} 不同；為避免同一批裝置被兩個 daemon 同時開啟（two-reader），預設拒絕再 spawn 一個。",
                        existing.pid
                    ),
                );
                put_str(&mut resp, "hint", &hint);
                match known_socket {
                    Some(value) => put_str(&mut resp, "existing_socket", value),
                    None => resp.insert("existing_socket", PyValue::Null),
                }
                put_int(&mut resp, "existing_pid", i64::from(existing.pid));
                put_str(&mut resp, "target_socket", &socket);
                let _ = output::print_json(&mut ctx.io, &resp);
                return 2;
            }
        }
        old_daemons = same_socket_daemons(
            &socket,
            &daemons,
            &cwd,
            path_flavor(ctx),
            context_home(ctx).as_deref(),
        );
    }

    let daemon_argv = match locate_daemon_argv(ctx) {
        Ok(value) => value,
        Err(DaemonLocateError::NotFound) => {
            let resp = error(
                ErrorCode::DaemonBinaryNotFound,
                "找不到 serialwrapd（release manifest 的 launcher、CLI 同層 serialwrapd、manifest 的 Python runtime 皆不存在）；請確認發行包完整",
            );
            emit(ctx, &resp, Some("daemon start"), 2);
            return 2;
        }
        Err(DaemonLocateError::ManifestRuntimeMissing { launcher, runtime }) => {
            let runtime = runtime
                .unwrap_or_else(|| "（manifest 未宣告 components.daemon.runtime）".to_string());
            let message = format!(
                "release manifest 的 daemon launcher {launcher} 須由同一 manifest 的 Python runtime 執行，但 runtime 不存在：{runtime}；請確認發行包完整"
            );
            let resp = error(ErrorCode::DaemonBinaryNotFound, &message);
            emit(ctx, &resp, Some("daemon start"), 2);
            return 2;
        }
    };
    let profile_dir = ns
        .str("profile_dir")
        .unwrap_or(&ctx.paths.profile_dir)
        .to_string();
    let lock = ns.str("lock").unwrap_or(&ctx.paths.lock_path).to_string();
    let mut cmd = daemon_argv;
    cmd.extend([
        "--profile-dir".to_string(),
        profile_dir.clone(),
        "--socket".to_string(),
        socket.clone(),
        "--lock".to_string(),
        lock.clone(),
    ]);
    let env_files = resolve_daemon_start_env_files(ctx, &profile_dir);
    let (daemon_env, loaded_env_files) = match load_daemon_env(ctx, &env_files) {
        Ok(value) => value,
        Err(failure) => {
            let mut resp = error(ErrorCode::EnvFileSourceFailed, &failure.message);
            put_str(&mut resp, "env_file", &failure.path);
            if !env_files.is_empty() {
                let expanded = env_files
                    .iter()
                    .map(|path| expand_user(ctx, path))
                    .map(PyValue::Str)
                    .collect();
                resp.insert("env_files", PyValue::List(expanded));
            }
            emit(ctx, &resp, Some("daemon start"), 2);
            return 2;
        }
    };
    // issue 171（L2）：只有使用者直接下的 `serialwrap -v daemon start`（-vv）把記錄等級傳給啟動的 daemon；
    // 其他命令的 -v 只影響 CLI（on-demand 自動啟動的 namespace 沒有命令路徑，restart 的路徑為 daemon restart）。
    let mut daemon_env = daemon_env;
    if ctx.verbose >= 1 && ns.path().as_slice() == ["daemon", "start"] {
        let level = if ctx.verbose >= 2 { "debug" } else { "info" };
        set_env(
            &mut daemon_env,
            OsString::from("SERIALWRAP_LOG_LEVEL"),
            OsString::from(level),
        );
    }
    // issue 505 D1：同一個 socket 的舊 daemon 可能正在結束（尚未釋放單一執行個體鎖），先等它結束再啟動。
    // `daemon restart` 已經等過舊 daemon，啟動段不重複等待（D6）。
    let mut old_daemon_note: Option<(u32, u64)> = None;
    if !old_daemons.is_empty() && !flag(ns, RESTART_WAITED_KEY) {
        let limit = Duration::from_secs(if is_win { 5 } else { 3 });
        match wait_same_socket_daemons_gone(ctx, &resolved.endpoint, &old_daemons, limit) {
            OldDaemonWait::Gone => {}
            OldDaemonWait::Healthy => return print_already_running(ctx, &resolved.endpoint),
            OldDaemonWait::StillAlive(pid) => old_daemon_note = Some((pid, limit.as_secs())),
        }
    }
    if flag(ns, "foreground") {
        return ctx
            .p
            .process
            .call_foreground(&cmd, &daemon_env)
            .unwrap_or(1) as i32;
    }

    let daemon_cwd = background_daemon_cwd(ctx, &cmd, &[&profile_dir, &lock, &socket], &daemon_env);
    let child = match ctx.p.process.spawn_daemon_in(&cmd, &daemon_env, true, daemon_cwd.as_deref()) {
        Ok(child) => child,
        Err(spawn_error) => {
            let resp = error(ErrorCode::DaemonExited, &spawn_error.py_message);
            emit(ctx, &resp, Some("daemon start"), 2);
            return 2;
        }
    };
    let source = if ns.str("socket").is_some() {
        "--socket"
    } else if ns.str("endpoint").is_some_and(|value| !value.is_empty()) {
        "--endpoint"
    } else {
        "default"
    };
    let started_endpoint = ResolvedEndpoint {
        endpoint: socket.clone(),
        source,
    };
    let mut polls = crate::startup_poll::PollWindow::new(ctx.p.clock.as_ref(), Duration::from_secs(if is_win { 10 } else { 3 }));
    while polls.next(ctx.p.clock.as_ref()) {
        if let Some(rc) = ctx.p.process.poll(&child) { return daemon_start_exited(ctx, child.pid, rc, old_daemon_note); }
        let ping_result = rpc(
            ctx,
            &started_endpoint,
            "health.ping",
            0.5,
            &PyValue::Dict(PyDict::new()),
        );
        let Some(ping_outcome) = ping_result else {
            continue;
        };
        trace(
            ctx,
            &started_endpoint,
            "health.ping",
            0.5,
            &ping_outcome.resp,
            &ping_outcome.meta,
        );
        if !ping_outcome.resp.get_truthy("ok") {
            continue;
        }
        let mut resp = success();
        put_int(&mut resp, "pid", i64::from(child.pid));
        put_str(&mut resp, "socket", &socket);
        if !loaded_env_files.is_empty() {
            put_string_list(&mut resp, "env_files", &loaded_env_files);
        }
        if let Some(status) = rpc(
            ctx,
            &started_endpoint,
            "health.status",
            1.0,
            &PyValue::Dict(PyDict::new()),
        ) {
            trace(
                ctx,
                &started_endpoint,
                "health.status",
                1.0,
                &status.resp,
                &status.meta,
            );
            if let Some(warnings) = status.resp.get("warnings").filter(|value| py_truthy(value)) {
                resp.insert("warnings", warnings.clone());
            }
        }
        // Y1：健康查詢期間子行程可能因 singleton lock 衝突退出。
        if let Some(rc) = ctx.p.process.poll(&child) { return daemon_start_exited(ctx, child.pid, rc, old_daemon_note); }
        let _ = output::print_json(&mut ctx.io, &resp);
        return 0;
    }
    let mut resp = output::error_resp(ErrorCode::DaemonNotReady, None);
    put_int(&mut resp, "pid", i64::from(child.pid));
    emit(ctx, &resp, Some("daemon start"), 2);
    2
}

// 啟動前後的檢查共用錯誤輸出，避免複製同一段程式碼。
#[inline(never)]
fn daemon_start_exited(
    ctx: &mut CliCtx<'_>,
    pid: u32,
    rc: i64,
    old_daemon_note: Option<(u32, u64)>,
) -> i32 {
    let mut resp = output::error_resp(ErrorCode::DaemonExited, None);
    put_int(&mut resp, "pid", i64::from(pid));
    put_int(&mut resp, "returncode", rc);
    emit(ctx, &resp, Some("daemon start"), 2);
    // issue 171（L10）：daemon 的記錄檔要等取得實例鎖才安裝，這之前結束就沒有記錄可查；只在 `-v` 時多印一行。
    if ctx.verbose > 0 {
        let _ = ctx.io.err_str(&format!(
            "serialwrap: daemon 在就緒前結束 returncode={rc}；以相同參數執行 `serialwrap daemon start --foreground` 可在終端機看到原因\n"
        ));
    }
    // issue 505 D3：等到上限舊 daemon 仍在，新的 daemon 又自行結束時，補一行說明。
    if let Some((old_pid, waited)) = old_daemon_note {
        let _ = ctx.io.err_str(&format!(
            "同一個 socket 的 serialwrapd（pid={old_pid}）還沒有結束，已等 {waited} 秒；請稍後再試，或用 `serialwrap daemon status` 查看。\n"
        ));
    }
    2
}

/// `daemon restart` 已等過舊 daemon 時，在啟動用的 namespace 設這個旗標，避免啟動段重複等待（issue 505 D6）。
const RESTART_WAITED_KEY: &str = "_old_daemon_waited";

fn print_already_running(ctx: &mut CliCtx<'_>, endpoint: &str) -> i32 {
    let mut resp = success();
    resp.insert("already_running", PyValue::Bool(true));
    put_str(&mut resp, "socket", endpoint);
    let _ = output::print_json(&mut ctx.io, &resp);
    0
}

enum OldDaemonWait {
    Gone,
    Healthy,
    StillAlive(u32),
}

/// issue 505 D1～D3：等同一個 socket 的舊 daemon 結束。以 `identity_alive` 判斷行程是否還在（不重新掃描）；
/// 等待期間 health.ping 回 ok 表示那是另一個正在啟動的 daemon；到期仍在就回報仍存活的 pid，由呼叫端照舊啟動。
fn wait_same_socket_daemons_gone(
    ctx: &CliCtx<'_>,
    endpoint: &str,
    olds: &[DaemonProc],
    timeout: Duration,
) -> OldDaemonWait {
    let started = ctx.p.clock.mono_ns();
    let limit = timeout.as_nanos().min(u64::MAX as u128) as u64;
    let mut backoff = crate::startup_poll::Backoff::new();
    loop {
        let alive = olds.iter().find(|daemon| {
            if daemon.tree.is_empty() {
                return ctx.p.procs.identity_alive(&ProcIdentity {
                    pid: daemon.pid,
                    start_ticks: None,
                });
            }
            daemon
                .tree
                .iter()
                .any(|identity| ctx.p.procs.identity_alive(identity))
        });
        let Some(alive) = alive else {
            return OldDaemonWait::Gone;
        };
        if ping(ctx, endpoint, 0.5) {
            return OldDaemonWait::Healthy;
        }
        let elapsed = ctx.p.clock.mono_ns().saturating_sub(started);
        if elapsed >= limit {
            return OldDaemonWait::StillAlive(alive.pid);
        }
        backoff.sleep(
            ctx.p.clock.as_ref(),
            Duration::from_nanos(limit.saturating_sub(elapsed)),
        );
    }
}

pub fn run_daemon_stop(ns: &Namespace, ctx: &mut CliCtx<'_>) -> i32 {
    let cfg = match load_config_or_report(
        ctx,
        ConfigErrorReport::JsonInternalError("daemon stop".to_string()),
    ) {
        Ok(config) => config,
        Err(code) => return code,
    };
    let mode_name = cfg
        .mode()
        .filter(|value| py_truthy_of(value))
        .map(py_str_of)
        .unwrap_or_else(|| "on-demand".to_string());
    let mode = SupervisionMode::parse(&mode_name);
    let explicit = ns.str("endpoint").is_some_and(|value| !value.is_empty())
        || ns.str("socket").is_some()
        || ns.str("bench").is_some_and(|value| !value.is_empty());
    if !explicit && (mode.is_supervised() || mode_name.starts_with("systemd")) {
        let routed = service_cmd::run_service_action(
            ctx,
            &mode,
            ServiceAction::Stop,
            flag(ns, "with_sudo"),
            "daemon stop",
            Some("service stop"),
        );
        return routed;
    }
    let resolved = match resolve_local(ns, ctx) {
        Ok(value) => value,
        Err(error) => return report_resolve_failure(ctx, error, "daemon.stop"),
    };
    let Some(outcome) = rpc(
        ctx,
        &resolved,
        "daemon.stop",
        2.0,
        &PyValue::Dict(PyDict::new()),
    ) else {
        return client_crash(
            ctx,
            &resolved,
            "daemon.stop",
            2.0,
            &PyValue::Dict(PyDict::new()),
        );
    };
    trace(
        ctx,
        &resolved,
        "daemon.stop",
        2.0,
        &outcome.resp,
        &outcome.meta,
    );
    let code = if outcome.resp.get_truthy("ok") { 0 } else { 2 };
    emit(ctx, &outcome.resp, Some("daemon.stop"), code);
    code
}

/// `health.status` 查詢不經 SC-18，避免唯讀查詢啟動 daemon。
pub fn run_daemon_status(ns: &Namespace, ctx: &mut CliCtx<'_>) -> i32 {
    let resolved = match resolve_local(ns, ctx) {
        Ok(value) => value,
        Err(error) => return report_resolve_failure(ctx, error, "health.status"),
    };
    let timeout = timeout_arg(ns).unwrap_or(5.0);
    let retries = retries_arg(ns);
    let outcome = match client::call(
        ctx,
        &resolved.endpoint,
        "health.status",
        &PyValue::Dict(PyDict::new()),
        timeout,
        &retries,
    ) {
        Ok(outcome) => outcome,
        Err(ClientCrash::InvalidTimeout(message) | ClientCrash::EncodeError(message)) => {
            return crate::commands::rpc_cmds::internal_error(ctx, &message);
        }
    };
    trace(
        ctx,
        &resolved,
        "health.status",
        timeout,
        &outcome.resp,
        &outcome.meta,
    );
    emit_rpc_response(ctx, &outcome.resp, "health.status")
}

/// issue 182：明確要求 daemon 已在執行，不自動啟動或停止。
pub fn run_daemon_reload(ns: &Namespace, ctx: &mut CliCtx<'_>) -> i32 {
    let resolved = match resolve_local(ns, ctx) {
        Ok(value) => value,
        Err(error) => return report_resolve_failure(ctx, error, "daemon.reload"),
    };
    let timeout = timeout_arg(ns).unwrap_or(5.0);
    let retries = retries_arg(ns);
    let mut outcome = match client::call(
        ctx,
        &resolved.endpoint,
        "daemon.reload",
        &PyValue::Dict(PyDict::new()),
        timeout,
        &retries,
    ) {
        Ok(outcome) => outcome,
        Err(ClientCrash::InvalidTimeout(message) | ClientCrash::EncodeError(message)) => {
            return crate::commands::rpc_cmds::internal_error(ctx, &message);
        }
    };
    trace(
        ctx,
        &resolved,
        "daemon.reload",
        timeout,
        &outcome.resp,
        &outcome.meta,
    );
    if outcome.resp.get("error_code").and_then(PyValue::as_str) == Some(ErrorCode::MethodNotFound.as_str()) {
        outcome.resp.insert("message", PyValue::from("此 daemon 尚未支援 profile reload；請先升級 daemon。config.yaml 不在重讀範圍。"));
    }
    emit_rpc_response(ctx, &outcome.resp, "daemon.reload")
}

pub fn run_daemon_restart(ns: &Namespace, ctx: &mut CliCtx<'_>) -> i32 {
    let cfg = match load_config_or_report(
        ctx,
        ConfigErrorReport::JsonInternalError("daemon restart".to_string()),
    ) {
        Ok(config) => config,
        Err(code) => return code,
    };
    let mode_name = cfg
        .mode()
        .filter(|value| py_truthy_of(value))
        .map(py_str_of)
        .unwrap_or_else(|| "on-demand".to_string());
    let mode = SupervisionMode::parse(&mode_name);
    if mode_name.starts_with("systemd") {
        return service_cmd::run_service_action_with_endpoint(
            ctx,
            &mode,
            ServiceAction::Restart,
            flag(ns, "with_sudo"),
            "service restart",
            None,
            ns.str("endpoint").or(ns.str("socket")),
        );
    }
    if matches!(
        mode,
        SupervisionMode::WindowsTask | SupervisionMode::WindowsService
    ) {
        return service_cmd::run_service_action_with_endpoint(
            ctx,
            &mode,
            ServiceAction::Restart,
            flag(ns, "with_sudo"),
            "service restart",
            None,
            ns.str("endpoint").or(ns.str("socket")),
        );
    }
    if ns.str("bench").is_some_and(|value| !value.is_empty())
        || ns.str("endpoint").is_some_and(|value| {
            !value.is_empty()
                && (!crate::endpoint_resolve::rpc_backend_is_win(ctx) || !loopback_endpoint(value))
        })
    {
        let resp = error(
            ErrorCode::InvalidArgs,
            "daemon restart 只能重啟本機 daemon（不支援 --endpoint／--bench）",
        );
        emit(ctx, &resp, Some("daemon.restart"), 2);
        return 2;
    }
    let resolved = match resolve_local(ns, ctx) {
        Ok(value) => value,
        Err(error) => return report_resolve_failure(ctx, error, "daemon.restart"),
    };
    let stopped = ping(ctx, &resolved.endpoint, 0.5);
    let id = capture_daemon_identity(ctx, &resolved.endpoint);
    if stopped {
        if let Some(outcome) = rpc(
            ctx,
            &resolved,
            "daemon.stop",
            2.0,
            &PyValue::Dict(PyDict::new()),
        ) {
            trace(
                ctx,
                &resolved,
                "daemon.stop",
                2.0,
                &outcome.resp,
                &outcome.meta,
            );
        }
    }
    // RPC 即使已停止回應，舊行程仍可能持有 UART。確認已無法 ping 且原身分行程全數消失後才 spawn。
    if id.known && !wait_daemon_gone(ctx, &resolved.endpoint, &id, Duration::from_secs(10)) {
        let mut resp = PyDict::new();
        resp.insert(
            "error_code",
            PyValue::Str(ErrorCode::Timeout.as_str().to_string()),
        );
        resp.insert("ok", PyValue::Bool(false));
        put_str(&mut resp, "phase", "restart_wait_old_exit");
        let pids = crate::stop_diagnostics::identities(&id);
        crate::stop_diagnostics::attach(ctx, &mut resp, &pids);
        crate::stop_diagnostics::print(ctx, &resp);
        emit(ctx, &resp, Some("daemon.restart"), 1);
        return 1;
    }
    let mut start_ns = ns.clone();
    start_ns.vals.insert(
        "socket".to_string(),
        ArgValue::Str(resolved.endpoint.clone()),
    );
    start_ns.vals.insert("endpoint".to_string(), ArgValue::None);
    start_ns.vals.insert("bench".to_string(), ArgValue::None);
    start_ns
        .vals
        .insert("foreground".to_string(), ArgValue::Bool(false));
    start_ns
        .vals
        .insert("force_spawn".to_string(), ArgValue::Bool(false));
    // restart 已經等過舊 daemon（D6）。
    start_ns
        .vals
        .insert(RESTART_WAITED_KEY.to_string(), ArgValue::Bool(true));
    let (_start_rc, start_resp, start_stderr) = capture_start(ctx, &start_ns, None);
    if !start_stderr.is_empty() {
        let text = String::from_utf8_lossy(&start_stderr).replace("\r\n", "\n");
        let _ = ctx.io.err_str(&text);
    }
    let ok = start_resp.get_truthy("ok");
    let mut resp = PyDict::new();
    resp.insert("ok", PyValue::Bool(ok));
    resp.insert("restarted", PyValue::Bool(true));
    resp.insert("stopped", PyValue::Bool(stopped));
    resp.insert("start", PyValue::Dict(start_resp));
    let code = if ok { 0 } else { 2 };
    emit(ctx, &resp, Some("daemon.restart"), code);
    code
}

fn capture_start(
    ctx: &mut CliCtx<'_>,
    ns: &Namespace,
    autostart_lock: Option<sw_pal::fs_ops::FileLockGuard>,
) -> (i32, PyDict, Vec<u8>) {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let newline = ctx.p.caps.text_newline;
    let mut nested = CliCtx {
        p: ctx.p,
        env: ctx.env.clone(),
        paths: ctx.paths.clone(),
        io: crate::ctx::TextIo::new(&mut out, &mut err, newline),
        verbose: ctx.verbose,
        cli_version: ctx.cli_version,
        autostart_lock,
    };
    let rc = run_daemon_start(ns, &mut nested);
    drop(nested);
    let text = String::from_utf8_lossy(&out);
    let response = match sw_proto::pyjson::loads(text.trim()) {
        Ok(PyValue::Dict(value)) => value,
        _ => {
            let mut value = PyDict::new();
            value.insert("ok", PyValue::Bool(rc == 0));
            value
        }
    };
    (rc, response, err)
}

#[derive(Debug)]
pub enum DaemonLocateError {
    NotFound,
    /// manifest 宣告 `.py` launcher，但同一 manifest 的 runtime 未宣告（`None`）或檔案不存在。
    ManifestRuntimeMissing {
        launcher: String,
        runtime: Option<String>,
    },
}

/// DF-05：依 manifest launcher、CLI 同層 daemon、manifest runtime 的順序尋找啟動入口。
pub fn locate_daemon_argv(ctx: &CliCtx<'_>) -> Result<Vec<String>, DaemonLocateError> {
    let manifest = crate::install_layout::locate_manifest(ctx).ok();
    if let Some((path, parsed)) = &manifest {
        if let Some(relative) = manifest_component_path(&parsed.raw, "launcher") {
            let candidate = resolve_component_path(path, relative);
            if ctx.p.fs.is_file(&candidate) {
                let windows_python_script = path_flavor(ctx) == PathFlavor::Windows
                    && Path::new(relative).extension().is_some_and(|extension| {
                        extension.to_string_lossy().eq_ignore_ascii_case("py")
                    });
                if windows_python_script {
                    let runtime = manifest_component_path(&parsed.raw, "runtime")
                        .map(|runtime_relative| resolve_component_path(path, runtime_relative));
                    if let Some(runtime) = &runtime {
                        if ctx.p.fs.is_file(runtime) {
                            return Ok(vec![
                                absolute_path(ctx, runtime),
                                "-I".to_string(),
                                "-B".to_string(),
                                absolute_path(ctx, &candidate),
                            ]);
                        }
                    }
                    // `.py` launcher 只能由同一 manifest 的 runtime 執行；缺 runtime 時 fail-closed，
                    // 不得落到 CLI 同層 serialwrapd.exe 等候選而繞過 manifest 版本配對。
                    return Err(DaemonLocateError::ManifestRuntimeMissing {
                        launcher: absolute_path(ctx, &candidate),
                        runtime: runtime.map(|runtime| absolute_path(ctx, &runtime)),
                    });
                } else {
                    return Ok(vec![absolute_path(ctx, &candidate)]);
                }
            }
        }
    }
    if let Ok(executable) = ctx.p.env.current_exe() {
        let real = ctx.p.env.realpath(&executable).unwrap_or(executable);
        if let Some(directory) = real.parent() {
            let name = if path_flavor(ctx) == PathFlavor::Windows {
                "serialwrapd.exe"
            } else {
                "serialwrapd"
            };
            let candidate = directory.join(name);
            if ctx.p.fs.is_file(&candidate) {
                return Ok(vec![absolute_path(ctx, &candidate)]);
            }
        }
    }
    // T16A-7：退役 manifest 一律跳過第 3 步（manifest runtime ＋ `-I -B -m sw_core.daemon`），
    // 即使被竄改而帶 runtime（解析時已由 validate_retirement 拒絕；此處為縱深防禦）。
    if let Some((path, parsed)) = manifest.filter(|(_, parsed)| !parsed.python_daemon_retired()) {
        if let Some(relative) = manifest_component_path(&parsed.raw, "runtime") {
            let runtime = resolve_component_path(&path, relative);
            if ctx.p.fs.is_file(&runtime) {
                return Ok(vec![
                    absolute_path(ctx, &runtime),
                    "-I".to_string(),
                    "-B".to_string(),
                    "-m".to_string(),
                    "sw_core.daemon".to_string(),
                ]);
            }
        }
    }
    Err(DaemonLocateError::NotFound)
}

fn manifest_component_path<'a>(raw: &'a PyDict, key: &str) -> Option<&'a str> {
    let components = as_dict(raw.get("components")?)?;
    let daemon = as_dict(components.get("daemon")?)?;
    let component = as_dict(daemon.get(key)?)?;
    as_str(component.get("path")?)
}

fn resolve_component_path(manifest: &Path, relative: &str) -> PathBuf {
    let path = Path::new(relative);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        manifest
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(path)
    }
}

/// SC-10：把 unix URL 去掉，將檔案 endpoint 絕對化並正規化；TCP endpoint 保持字串原樣。
pub fn normalize_endpoint_for_compare(s: &str, cwd: &Path, flavor: PathFlavor) -> String {
    normalize_endpoint_for_compare_with_home(s, cwd, flavor, process_home(flavor).as_deref())
}

pub(crate) fn normalize_endpoint_for_compare_with_home(
    s: &str,
    cwd: &Path,
    flavor: PathFlavor,
    home: Option<&str>,
) -> String {
    if s.starts_with("tcp://") {
        return s.to_string();
    }
    let raw_path = s.strip_prefix("unix://").unwrap_or(s);
    let path = expand_home_path(raw_path, flavor, home);
    let path = if pypath::isabs(flavor, &path) {
        path
    } else {
        pypath::join(flavor, &cwd.to_string_lossy(), &[&path])
    };
    let normalized = pypath::normpath(flavor, &path);
    if flavor == PathFlavor::Windows {
        normalized.replace('/', "\\").to_lowercase()
    } else {
        normalized
    }
}

/// SC-10：回傳與本次 spawn endpoint 不同的第一個 serialwrapd。
pub fn find_conflicting_daemon<'a>(
    target: &str,
    daemons: &'a [DaemonProc],
    cwd: &Path,
    flavor: PathFlavor,
) -> Option<&'a DaemonProc> {
    find_conflicting_daemon_with_home(
        target,
        daemons,
        cwd,
        flavor,
        process_home(flavor).as_deref(),
    )
}

fn find_conflicting_daemon_with_home<'a>(
    target: &str,
    daemons: &'a [DaemonProc],
    cwd: &Path,
    flavor: PathFlavor,
    home: Option<&str>,
) -> Option<&'a DaemonProc> {
    let target = normalize_endpoint_for_compare_with_home(target, cwd, flavor, home);
    daemons.iter().find(|daemon| {
        daemon.socket.as_deref().is_none_or(|socket| {
            normalize_endpoint_for_compare_with_home(socket, cwd, flavor, home) != target
        })
    })
}

/// issue 505：與本次啟動目標 socket 相同（正規化後）的 serialwrapd。
fn same_socket_daemons(
    target: &str,
    daemons: &[DaemonProc],
    cwd: &Path,
    flavor: PathFlavor,
    home: Option<&str>,
) -> Vec<DaemonProc> {
    let target = normalize_endpoint_for_compare_with_home(target, cwd, flavor, home);
    daemons
        .iter()
        .filter(|daemon| {
            daemon.socket.as_deref().is_some_and(|socket| {
                normalize_endpoint_for_compare_with_home(socket, cwd, flavor, home) == target
            })
        })
        .cloned()
        .collect()
}

pub(crate) fn normalize_endpoint_for_context(
    ctx: &CliCtx<'_>,
    endpoint: &str,
    cwd: &Path,
) -> String {
    normalize_endpoint_for_compare_with_home(
        endpoint,
        cwd,
        path_flavor(ctx),
        context_home(ctx).as_deref(),
    )
}

/// SC-18：只處理 Windows、預設本機 endpoint、尚未送出且可確認為不存在的連線失敗。
pub fn maybe_autostart_on_demand(
    ctx: &mut CliCtx<'_>,
    method: &str,
    resolved: &ResolvedEndpoint,
    failure: Option<&RpcFailure>,
    resp: &PyDict,
) -> AutostartDecision {
    if !ctx.p.caps.on_demand_autostart
        || matches!(method, "health.ping" | "health.status" | "daemon.stop")
        || !matches!(resolved.source, "default" | "config.yaml")
        || dict_str(resp, "error_code") != Some(ErrorCode::SocketError.as_str())
        || !failure.is_some_and(|failure| {
            failure.phase == FailPhase::Connect
                && !failure.maybe_sent
                && matches!(
                    failure.pal_kind,
                    Some(sw_pal::PalErrorKind::ConnectionRefused | sw_pal::PalErrorKind::NotFound)
                )
        })
    {
        return AutostartDecision::NotApplicable;
    }
    let default_endpoint = local_default_endpoint(ctx);
    if normalize_endpoint_for_context(ctx, &resolved.endpoint, &process_cwd())
        != normalize_endpoint_for_context(ctx, &default_endpoint, &process_cwd())
    {
        return AutostartDecision::NotApplicable;
    }
    let mode = match crate::endpoint_resolve::load_runtime_config(ctx)
        .ok()
        .and_then(|config| config.mode().cloned())
    {
        None => "on-demand".to_string(),
        Some(value) => py_str_of(&value),
    };
    if mode != "on-demand" {
        return AutostartDecision::NotApplicable;
    }
    let lock_path = PathBuf::from(&ctx.paths.run_dir).join("autostart.lock");
    if let Some(parent) = lock_path.parent() {
        let _ = ctx.p.fs.mkdirs(parent);
    }
    let start = ctx.p.clock.mono_ns();
    let timeout = Duration::from_secs(15);
    let lock = loop {
        match ctx.p.fs.file_lock_exclusive(&lock_path, false) {
            Ok(guard) => break guard,
            Err(lock_error) if lock_error.kind == sw_pal::PalErrorKind::WouldBlock => {
                if ctx.p.clock.mono_ns().saturating_sub(start) >= timeout.as_nanos() as u64 {
                    return AutostartDecision::Failed(error(
                        ErrorCode::Timeout,
                        "等待 on-demand 啟動鎖逾時",
                    ));
                }
                ctx.p.clock.sleep(Duration::from_millis(200));
            }
            Err(lock_error) => {
                return AutostartDecision::Failed(error(
                    ErrorCode::InternalError,
                    &lock_error.py_message,
                ));
            }
        }
    };
    if ping(ctx, &resolved.endpoint, 0.5) {
        drop(lock);
        return AutostartDecision::AlreadyUp;
    }
    if install_journal_exists(ctx) {
        drop(lock);
        let _ = ctx.io.err_str("serialwrap: on-demand 自動啟動暫停：更新／回滾進行中（install-journal.json 存在），請待 serialwrap setup 完成\n");
        return AutostartDecision::NotApplicable;
    }
    let mut start_ns = Namespace::default();
    start_ns.vals.insert(
        "socket".to_string(),
        ArgValue::Str(resolved.endpoint.clone()),
    );
    start_ns
        .vals
        .insert("foreground".to_string(), ArgValue::Bool(false));
    let (start_rc, start_resp, _) = capture_start(ctx, &start_ns, Some(lock));
    if start_resp.get_truthy("already_running") {
        return AutostartDecision::AlreadyUp;
    }
    if start_resp.get_truthy("ok") {
        if let Some(pid) = positive_pid(&start_resp) {
            return AutostartDecision::Started { pid: Some(pid) };
        }
        if let Some(pid) = wait_for_daemon_ready(ctx, resolved) {
            return AutostartDecision::Started { pid };
        }
        return AutostartDecision::Failed(output::error_resp(ErrorCode::DaemonNotReady, None));
    }
    if ping(ctx, &resolved.endpoint, 0.5) {
        return AutostartDecision::AlreadyUp;
    }
    let mut failure = start_resp;
    if dict_str(&failure, "error_code").is_none() {
        let code = if start_rc == 1 {
            ErrorCode::InternalError
        } else {
            ErrorCode::DaemonNotReady
        };
        failure.insert("error_code", PyValue::Str(code.as_str().to_string()));
        failure.insert("ok", PyValue::Bool(false));
    }
    AutostartDecision::Failed(failure)
}

/// 排程 `/Run` 回成功只代表工作已接受；等待正式 health.ping 的 ok/pong，再由 health.status 讀取 PID。
/// 外層 `None` 代表期限內未就緒；`Some(None)` 代表已就緒，但 status 未提供可用 PID。
fn wait_for_daemon_ready(ctx: &mut CliCtx<'_>, resolved: &ResolvedEndpoint) -> Option<Option<u32>> {
    const WAIT_LIMIT: Duration = Duration::from_secs(10);
    let mut backoff = crate::startup_poll::Backoff::new();
    let started_ns = ctx.p.clock.mono_ns();
    loop {
        let elapsed_ns = ctx.p.clock.mono_ns().saturating_sub(started_ns);
        if elapsed_ns >= WAIT_LIMIT.as_nanos() as u64 {
            return None;
        }
        if let Some(outcome) = rpc(
            ctx,
            resolved,
            "health.ping",
            0.5,
            &PyValue::Dict(PyDict::new()),
        ) {
            trace(
                ctx,
                resolved,
                "health.ping",
                0.5,
                &outcome.resp,
                &outcome.meta,
            );
            if outcome.resp.get_truthy("ok") && outcome.resp.get_truthy("pong") {
                return Some(daemon_status_pid(ctx, resolved));
            }
        }
        let elapsed_ns = ctx.p.clock.mono_ns().saturating_sub(started_ns);
        if elapsed_ns >= WAIT_LIMIT.as_nanos() as u64 {
            return None;
        }
        let remaining = Duration::from_nanos(WAIT_LIMIT.as_nanos() as u64 - elapsed_ns);
        backoff.sleep(ctx.p.clock.as_ref(), remaining);
    }
}

fn daemon_status_pid(ctx: &mut CliCtx<'_>, resolved: &ResolvedEndpoint) -> Option<u32> {
    let outcome = rpc(
        ctx,
        resolved,
        "health.status",
        0.5,
        &PyValue::Dict(PyDict::new()),
    )?;
    trace(
        ctx,
        resolved,
        "health.status",
        0.5,
        &outcome.resp,
        &outcome.meta,
    );
    outcome
        .resp
        .get_truthy("ok")
        .then(|| positive_pid(&outcome.resp))
        .flatten()
}

fn positive_pid(response: &PyDict) -> Option<u32> {
    let pid = response.get("pid").and_then(int_as_i64)?;
    u32::try_from(pid).ok().filter(|pid| *pid > 0)
}

#[derive(Debug)]
pub enum AutostartDecision {
    NotApplicable,
    Started { pid: Option<u32> },
    AlreadyUp,
    Failed(PyDict),
}

#[derive(Debug)]
pub struct EnvFileSourceError {
    pub path: String,
    pub message: String,
}

/// 產生 daemon 啟動時要讀取的 env 檔清單。
pub fn resolve_daemon_start_env_files(ctx: &CliCtx<'_>, profile_dir: &str) -> Vec<String> {
    if let Some(raw) = ctx.env.get("SERIALWRAP_DAEMON_ENV_FILE") {
        let trimmed = raw.trim();
        return if trimmed.is_empty() {
            Vec::new()
        } else {
            vec![trimmed.to_string()]
        };
    }
    let mut files = vec!["~/OPI.env".to_string()];
    let profile = pypath::join(path_flavor(ctx), profile_dir, &["OPI.env"]);
    if !files.contains(&profile) {
        files.push(profile);
    }
    files
}

/// 載入 env 檔；POSIX 以 bash 保留 shell 語意及環境值原始位元組，Windows 使用簡易解析器。
pub fn load_daemon_env(
    ctx: &CliCtx<'_>,
    files: &[String],
) -> Result<(Vec<(OsString, OsString)>, Vec<String>), EnvFileSourceError> {
    let mut env: Vec<(OsString, OsString)> = ctx
        .p
        .env
        .vars()
        .into_iter()
        .map(|(key, value)| (OsString::from(key), OsString::from(value)))
        .collect();
    let mut loaded = Vec::new();
    let mut seen = Vec::new();
    for raw in files {
        let path = expand_user(ctx, raw.trim());
        if path.is_empty() || seen.contains(&path) {
            continue;
        }
        seen.push(path.clone());
        if !ctx.p.fs.is_file(Path::new(&path)) {
            continue;
        }
        if crate::endpoint_resolve::rpc_backend_is_win(ctx) {
            let bytes = ctx
                .p
                .fs
                .read(Path::new(&path))
                .map_err(|error| EnvFileSourceError {
                    path: path.clone(),
                    message: format!("無法讀取 env 檔：{}", error.py_message),
                })?;
            let entries = parse_env_file_simple(&bytes);
            for (key, value) in entries {
                set_env(&mut env, OsString::from(key), OsString::from(value));
            }
        } else {
            let argv = vec![
                "bash".to_string(),
                "-lc".to_string(),
                "set -a && source \"$1\" >/dev/null && env -0".to_string(),
                "serialwrap".to_string(),
                path.clone(),
            ];
            let output = ctx
                .p
                .env
                .run_raw(&argv, Some(&env), None)
                .map_err(|error| EnvFileSourceError {
                    path: path.clone(),
                    message: error.py_message,
                })?;
            if output.rc != 0 {
                let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
                return Err(EnvFileSourceError {
                    path: path.clone(),
                    message: if message.is_empty() {
                        format!("failed to source {path}")
                    } else {
                        message
                    },
                });
            }
            env = parse_env_zero(&output.stdout);
        }
        loaded.push(path);
    }
    Ok((env, loaded))
}

fn parse_env_file_simple(bytes: &[u8]) -> Vec<(String, String)> {
    let mut result = Vec::new();
    for raw in String::from_utf8_lossy(bytes).lines() {
        let mut line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("export ") {
            line = rest.trim_start();
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        let mut value = value.trim();
        if value.len() >= 2
            && ((value.starts_with('\'') && value.ends_with('\''))
                || (value.starts_with('"') && value.ends_with('"')))
        {
            value = &value[1..value.len() - 1];
        }
        result.push((key.to_string(), value.to_string()));
    }
    result
}

fn parse_env_zero(bytes: &[u8]) -> Vec<(OsString, OsString)> {
    bytes
        .split(|byte| *byte == 0)
        .filter_map(|entry| {
            let position = entry.iter().position(|byte| *byte == b'=')?;
            Some((
                sw_pal::os_string_from_bytes(&entry[..position]),
                sw_pal::os_string_from_bytes(&entry[position + 1..]),
            ))
        })
        .collect()
}

fn set_env(env: &mut Vec<(OsString, OsString)>, key: OsString, value: OsString) {
    if let Some(slot) = env.iter_mut().find(|(current, _)| *current == key) {
        slot.1 = value;
    } else {
        env.push((key, value));
    }
}

fn install_journal_exists(ctx: &CliCtx<'_>) -> bool {
    let journal = crate::install_layout::resolve_install_root(ctx)
        .root
        .join("install-journal.json");
    ctx.p.fs.exists(&journal)
}

pub fn capture_daemon_identity(
    ctx: &CliCtx<'_>,
    endpoint: &str,
) -> crate::graceful_stop::DaemonIdentity {
    capture_daemon_identity_with_status(ctx, endpoint).0
}

/// setup reconcile（SC-12）在停舊之前擷取舊 daemon 身分。
///
/// 與 Python `setup_cmd.reconcile` 一致：`health.status` 回報 pid 時，只以該 pid 判定舊 daemon 是否結束
/// （`multi_open.daemon_process_alive`），不再掃描並納入其他 socket 不明的 serialwrapd；
/// 只有 status 無 pid 時才由 [`capture_reconcile_daemon_identity`] 以行程掃描補足。
pub(crate) fn capture_setup_daemon_identity(
    ctx: &CliCtx<'_>,
    endpoint: &str,
) -> crate::graceful_stop::DaemonIdentity {
    let (identity, status_pid) = capture_daemon_identity_with_status(ctx, endpoint);
    match status_pid {
        Some(pid) if !identity.known => crate::graceful_stop::DaemonIdentity {
            pid: Some(pid),
            known: true,
            tree: vec![ProcIdentity {
                pid,
                start_ticks: None,
            }],
        },
        _ => identity,
    }
}

/// 回傳（身分, `health.status` 回報的 pid）。
fn capture_daemon_identity_with_status(
    ctx: &CliCtx<'_>,
    endpoint: &str,
) -> (crate::graceful_stop::DaemonIdentity, Option<u32>) {
    let status = client::call(
        ctx,
        endpoint,
        "health.status",
        &PyValue::Dict(PyDict::new()),
        1.0,
        &PyInt::Small(0),
    )
    .ok()
    .and_then(|outcome| outcome.resp.get("pid").and_then(int_as_i64))
    .and_then(|pid| u32::try_from(pid).ok());
    let cwd = process_cwd();
    let Ok(daemons) = ctx.p.procs.serialwrapd_instances() else {
        return (crate::graceful_stop::DaemonIdentity::default(), status);
    };
    let mut tree = Vec::new();
    let mut found_pid = None;
    for daemon in daemons {
        let endpoint_matches = daemon.socket.as_deref().is_some_and(|socket| {
            normalize_endpoint_for_context(ctx, socket, &cwd)
                == normalize_endpoint_for_context(ctx, endpoint, &cwd)
        });
        if endpoint_matches || status == Some(daemon.pid) {
            found_pid = Some(daemon.pid);
            tree.extend(daemon.tree);
            if !tree.iter().any(|item| item.pid == daemon.pid) {
                tree.push(ProcIdentity {
                    pid: daemon.pid,
                    start_ticks: None,
                });
            }
        }
    }
    sw_proto::sort::stable_sort_by_key(&mut tree, |item| item.pid);
    tree.dedup_by_key(|item| item.pid);
    (
        crate::graceful_stop::DaemonIdentity {
            pid: found_pid,
            known: !tree.is_empty(),
            tree,
        },
        status,
    )
}

pub(crate) fn wait_daemon_gone(
    ctx: &CliCtx<'_>,
    endpoint: &str,
    id: &crate::graceful_stop::DaemonIdentity,
    timeout: Duration,
) -> bool {
    let started = ctx.p.clock.mono_ns();
    let limit = timeout.as_nanos().min(u64::MAX as u128) as u64;
    let mut backoff = crate::startup_poll::Backoff::new();
    loop {
        let alive = ping(ctx, endpoint, 0.5);
        let process_alive = id
            .tree
            .iter()
            .any(|identity| ctx.p.procs.identity_alive(identity));
        if !alive && !process_alive {
            return true;
        }
        if ctx.p.clock.mono_ns().saturating_sub(started) >= limit {
            return false;
        }
        backoff.sleep(ctx.p.clock.as_ref(), Duration::from_nanos(limit.saturating_sub(ctx.p.clock.mono_ns().saturating_sub(started))));
    }
}

pub(crate) fn capture_daemon_identity_public(
    ctx: &CliCtx<'_>,
    endpoint: &str,
) -> crate::graceful_stop::DaemonIdentity {
    capture_daemon_identity(ctx, endpoint)
}

/// SC-12：daemon.status 無法提供 PID 時，以行程掃描補足可驗證的舊實例身分。
pub(crate) fn capture_reconcile_daemon_identity(
    ctx: &CliCtx<'_>,
    endpoint: &str,
) -> Result<crate::graceful_stop::DaemonIdentity, ()> {
    let mut identity = capture_daemon_identity(ctx, endpoint);
    if identity.known {
        return Ok(identity);
    }

    let cwd = process_cwd();
    let normalized_endpoint = normalize_endpoint_for_context(ctx, endpoint, &cwd);
    let daemons = ctx.p.procs.serialwrapd_instances().map_err(|_| ())?;
    for daemon in daemons {
        let matches = match daemon.socket.as_deref() {
            None => true,
            Some(socket) => match parse_endpoint(socket) {
                Ok(_) => normalize_endpoint_for_context(ctx, socket, &cwd) == normalized_endpoint,
                Err(_) => true,
            },
        };
        if !matches {
            continue;
        }
        identity.pid.get_or_insert(daemon.pid);
        identity.tree.extend(daemon.tree);
        if !identity.tree.iter().any(|item| item.pid == daemon.pid) {
            identity.tree.push(ProcIdentity {
                pid: daemon.pid,
                start_ticks: None,
            });
        }
    }
    sw_proto::sort::stable_sort_by_key(&mut identity.tree, |item| item.pid);
    identity.tree.dedup_by_key(|item| item.pid);
    identity.known = !identity.tree.is_empty();
    Ok(identity)
}

fn resolve_local(ns: &Namespace, ctx: &mut CliCtx<'_>) -> Result<ResolvedEndpoint, ResolveFailure> {
    if ns.str("bench").is_some_and(|value| !value.is_empty()) {
        let resolved = resolve_endpoint_info(
            ctx,
            &EndpointArgs {
                endpoint: ns.str("endpoint"),
                socket: ns.str("socket"),
                bench: ns.str("bench"),
            },
        )?;
        if crate::endpoint_resolve::is_local_management_endpoint(&resolved.endpoint) {
            return Ok(resolved);
        }
        return Err(ResolveFailure::Resolution(
            crate::endpoint_resolve::EndpointResolutionError {
                code: ErrorCode::RemoteNotSupported,
                message: format!(
                    "本機管理不支援非 loopback TCP endpoint：{}",
                    resolved.endpoint
                ),
            },
        ));
    }
    crate::endpoint_resolve::resolve_local_management_endpoint(
        ctx,
        ns.str("endpoint"),
        ns.str("socket"),
        None,
    )
    .map_err(ResolveFailure::Resolution)
}

fn report_resolve_failure(ctx: &mut CliCtx<'_>, error: ResolveFailure, context: &str) -> i32 {
    match error {
        ResolveFailure::Resolution(error) => print_endpoint_resolution_error(ctx, &error, context),
        ResolveFailure::Crash(message) => crate::commands::rpc_cmds::internal_error(ctx, &message),
    }
}

fn rpc(
    ctx: &CliCtx<'_>,
    endpoint: &ResolvedEndpoint,
    method: &str,
    timeout: f64,
    params: &PyValue,
) -> Option<client::RpcOutcome> {
    client::call(
        ctx,
        &endpoint.endpoint,
        method,
        params,
        timeout,
        &PyInt::Small(0),
    )
    .ok()
}

fn ping(ctx: &CliCtx<'_>, endpoint: &str, timeout: f64) -> bool {
    client::call(
        ctx,
        endpoint,
        "health.ping",
        &PyValue::Dict(PyDict::new()),
        timeout,
        &PyInt::Small(0),
    )
    .is_ok_and(|outcome| outcome.resp.get_truthy("ok"))
}

fn trace(
    ctx: &mut CliCtx<'_>,
    endpoint: &ResolvedEndpoint,
    method: &str,
    timeout: f64,
    resp: &PyDict,
    meta: &crate::cli_trace::TraceMeta,
) {
    let level = resolve_cli_trace_level(ctx.verbose, ctx.env.get("SERIALWRAP_LOG_LEVEL"));
    if trace_enabled(&level) {
        let line = format_trace_line(
            endpoint.endpoint.as_str(),
            endpoint.source,
            method,
            timeout,
            resp,
            meta,
        );
        let _ = ctx.io.err_str(&format!("{line}\n"));
    }
}

fn emit_rpc_response(ctx: &mut CliCtx<'_>, resp: &PyDict, method: &str) -> i32 {
    let _ = output::print_json(&mut ctx.io, resp);
    let _ = output::mirror_err(&mut ctx.io, resp, Some(method));
    let cli_fingerprint = crate::install_layout::code_fingerprint(ctx).ok().flatten();
    let _ = output::warn_version_mismatch_with_fingerprint(
        &mut ctx.io,
        resp,
        ctx.cli_version,
        cli_fingerprint.as_deref(),
    );
    if resp.get_truthy("ok") {
        0
    } else {
        2
    }
}

fn client_crash(
    ctx: &mut CliCtx<'_>,
    endpoint: &ResolvedEndpoint,
    method: &str,
    timeout: f64,
    params: &PyValue,
) -> i32 {
    match client::call(
        ctx,
        &endpoint.endpoint,
        method,
        params,
        timeout,
        &PyInt::Small(0),
    ) {
        Err(ClientCrash::InvalidTimeout(message) | ClientCrash::EncodeError(message)) => {
            crate::commands::rpc_cmds::internal_error(ctx, &message)
        }
        Ok(outcome) => emit_rpc_response(ctx, &outcome.resp, method),
    }
}

fn loopback_endpoint(value: &str) -> bool {
    match parse_endpoint(value) {
        Ok(Endpoint::Tcp { host, .. }) => {
            matches!(host.as_str(), "127.0.0.1" | "localhost" | "::1" | "[::1]")
                || host.starts_with("127.")
        }
        _ => false,
    }
}

fn path_flavor(ctx: &CliCtx<'_>) -> PathFlavor {
    match ctx.p.caps.path_flavor {
        sw_pal::PalPathFlavor::Windows => PathFlavor::Windows,
        sw_pal::PalPathFlavor::Posix => PathFlavor::Posix,
    }
}

fn process_cwd() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn process_home(flavor: PathFlavor) -> Option<String> {
    match flavor {
        PathFlavor::Posix => std::env::var("HOME").ok(),
        PathFlavor::Windows => std::env::var("USERPROFILE").ok().or_else(|| {
            Some(format!(
                "{}{}",
                std::env::var("HOMEDRIVE").ok()?,
                std::env::var("HOMEPATH").ok()?
            ))
        }),
    }
}

pub(crate) fn context_home(ctx: &CliCtx<'_>) -> Option<String> {
    match path_flavor(ctx) {
        PathFlavor::Posix => ctx
            .env
            .get("HOME")
            .map(str::to_string)
            .or_else(|| ctx.p.env.current_user_home()),
        PathFlavor::Windows => ctx
            .env
            .get("USERPROFILE")
            .map(str::to_string)
            .or_else(|| {
                Some(format!(
                    "{}{}",
                    ctx.env.get("HOMEDRIVE")?,
                    ctx.env.get("HOMEPATH")?
                ))
            })
            .or_else(|| ctx.p.env.current_user_home()),
    }
}

fn expand_home_path(path: &str, flavor: PathFlavor, home: Option<&str>) -> String {
    if !path.starts_with('~') {
        return path.to_string();
    }
    let remainder = &path[1..];
    let user_home = remainder.is_empty()
        || remainder.starts_with('/')
        || (flavor == PathFlavor::Windows && remainder.starts_with('\\'));
    if !user_home {
        return path.to_string();
    }
    let Some(home) = home else {
        return path.to_string();
    };
    let suffix = remainder.trim_start_matches(|c| c == '/' || c == '\\');
    if suffix.is_empty() {
        home.to_string()
    } else {
        pypath::join(flavor, home, &[suffix])
    }
}

fn absolute_path(ctx: &CliCtx<'_>, path: &Path) -> String {
    let flavor = path_flavor(ctx);
    let expanded = expand_user(ctx, &path.to_string_lossy());
    let cwd = process_cwd();
    // 候選路徑來自主機檔案系統（`ctx.p.fs.is_file` 已確認存在）：主機視為絕對者不得再接 cwd。
    // 真實平台的旗標即主機旗標，兩者判定一致；只在跨主機模擬（Windows 主機上的 POSIX 旗標）時有差。
    let absolute = if pypath::isabs(flavor, &expanded) || Path::new(&expanded).is_absolute() {
        expanded
    } else {
        pypath::join(flavor, &cwd.to_string_lossy(), &[&expanded])
    };
    pypath::normpath(flavor, &absolute)
}

struct EnvHome<'a>(&'a dyn sw_pal::SysEnv);
impl HomeLookup for EnvHome<'_> {
    fn current_user_home(&self) -> Option<String> {
        self.0.current_user_home()
    }
    fn user_home(&self, user: &str) -> Option<String> {
        self.0.user_home(user)
    }
}

/// `SERIALWRAP_*` 之中不是路徑的變數。未列在這裡的一律當成可能是路徑：漏列只會沿用呼叫端的目錄，
/// 不會讓 daemon 讀寫到別處的檔案。
fn is_plain_setting(name: &str) -> bool {
    const NAMES: [&str; 7] = [
        "SERIALWRAP_LOG_LEVEL",
        "SERIALWRAP_TCP_PORT",
        "SERIALWRAP_SOCKET_MODE",
        "SERIALWRAP_SOCKET_GROUP",
        "SERIALWRAP_PREFERRED_COM",
        "SERIALWRAP_AUTO_START_DAEMON",
        "SERIALWRAP_RELEASE_BASE_URL",
    ];
    const PREFIXES: [&str; 4] =
        ["SERIALWRAP_DELEGATE_", "SERIALWRAP_EVENT_", "SERIALWRAP_MINICOM_", "SERIALWRAP_ATTACH_"];
    NAMES.contains(&name) || name.ends_with("_BACKEND") || PREFIXES.iter().any(|prefix| name.starts_with(prefix))
}

/// 值不受工作目錄影響：空值、TCP endpoint 或絕對路徑。以原字串判斷（daemon 也不去頭尾空白）；`~` 開頭的值不算，
/// 因為不是每個設定都會展開它。Windows 的 `\\dir` 隨目前磁碟機改變，必須有磁碟機代號或是 UNC 路徑。
fn independent_of_cwd(flavor: PathFlavor, value: &str) -> bool {
    if value.is_empty() || value.starts_with("tcp://") {
        return true;
    }
    let path = value.strip_prefix("unix://").unwrap_or(value);
    // 主機視為絕對者必定固定；真實平台與 `flavor` 的判定相同，只有跨主機模擬時有差（同 `absolute_path`）。
    if Path::new(path).is_absolute() {
        return true;
    }
    let path = path.as_bytes();
    let slash = |index: usize| matches!(path.get(index), Some(b'/' | b'\\'));
    match flavor {
        PathFlavor::Posix => path.first() == Some(&b'/'),
        PathFlavor::Windows => {
            (slash(0) && slash(1))
                || (path.first().is_some_and(u8::is_ascii_alphabetic) && path.get(1) == Some(&b':') && slash(2))
        }
    }
}

/// 背景 daemon 的工作目錄：使用者家目錄（與 systemd user service 相同），不沿用呼叫端的目錄，
/// 否則 daemon 停止前那個目錄無法刪除（Windows）或卸載（issue 487）。
///
/// 執行檔、`paths`（`--profile-dir` 等參數）或 daemon 會讀的路徑變數只要有一個不是絕對路徑，就沿用呼叫端的目錄：
/// 這些路徑由 daemon 再解析一次，換目錄會指到別處。家目錄不存在時也沿用。
pub(crate) fn background_daemon_cwd(
    ctx: &CliCtx<'_>,
    argv: &[String],
    paths: &[&str],
    env: &[(OsString, OsString)],
) -> Option<PathBuf> {
    const XDG_PATHS: [&str; 4] = ["XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME", "XDG_RUNTIME_DIR"];
    let flavor = path_flavor(ctx);
    let pairs: Vec<(String, String)> = env
        .iter()
        .map(|(name, value)| (name.to_string_lossy().into_owned(), value.to_string_lossy().into_owned()))
        .collect();
    let may_be_path = |name: &str| {
        let name = name.to_ascii_uppercase();
        XDG_PATHS.contains(&name.as_str()) || (name.starts_with("SERIALWRAP_") && !is_plain_setting(&name))
    };
    let values = argv
        .first()
        .map(String::as_str)
        .into_iter()
        .chain(paths.iter().copied())
        .chain(pairs.iter().filter(|(name, _)| may_be_path(name)).map(|(_, value)| value.as_str()));
    if values.into_iter().any(|value| !independent_of_cwd(flavor, value)) {
        return None;
    }
    // 以 daemon 的環境取家目錄：env 檔可以改寫 `HOME`／`USERPROFILE`，要和 daemon 展開 `~` 的結果一致。
    let daemon_env = match flavor {
        PathFlavor::Windows => EnvSnapshot::from_pairs_fold_upper(pairs),
        PathFlavor::Posix => EnvSnapshot::from_pairs(pairs),
    };
    let home = pypath::expanduser(flavor, "~", &daemon_env, &EnvHome(ctx.p.env.as_ref()));
    (!home.is_empty() && independent_of_cwd(flavor, &home) && ctx.p.fs.is_dir(Path::new(&home)))
        .then(|| PathBuf::from(home))
}

fn expand_user(ctx: &CliCtx<'_>, value: &str) -> String {
    pypath::expanduser(
        path_flavor(ctx),
        value,
        &ctx.env,
        &EnvHome(ctx.p.env.as_ref()),
    )
}

fn timeout_arg(ns: &Namespace) -> Option<f64> {
    match ns.get("timeout_s") {
        ArgValue::Float(value) => Some(*value),
        _ => None,
    }
}

fn retries_arg(ns: &Namespace) -> PyInt {
    match ns.get("retries") {
        ArgValue::Int(value) => value.clone(),
        _ => PyInt::Small(0),
    }
}

fn flag(ns: &Namespace, key: &str) -> bool {
    matches!(ns.get(key), ArgValue::Bool(true))
}

fn error(code: ErrorCode, message: &str) -> PyDict {
    let mut resp = output::error_resp(code, Some(message));
    resp.insert("ok", PyValue::Bool(false));
    resp
}

fn success() -> PyDict {
    PyDict::from_pairs(vec![("ok".to_string(), PyValue::Bool(true))])
}

fn emit(ctx: &mut CliCtx<'_>, resp: &PyDict, context: Option<&str>, _code: i32) {
    let _ = output::print_json(&mut ctx.io, resp);
    let _ = output::mirror_err(&mut ctx.io, resp, context);
}

fn put_str(resp: &mut PyDict, key: &str, value: &str) {
    resp.insert(key, PyValue::Str(value.to_string()));
}

fn put_int(resp: &mut PyDict, key: &str, value: i64) {
    resp.insert(key, PyValue::Int(PyInt::Small(i128::from(value))));
}

fn put_string_list(resp: &mut PyDict, key: &str, values: &[String]) {
    resp.insert(
        key,
        PyValue::List(values.iter().cloned().map(PyValue::Str).collect()),
    );
}

fn as_dict(value: &PyValue) -> Option<&PyDict> {
    match value {
        PyValue::Dict(value) => Some(value),
        _ => None,
    }
}

fn as_str(value: &PyValue) -> Option<&str> {
    match value {
        PyValue::Str(value) => Some(value),
        _ => None,
    }
}

fn int_as_i64(value: &PyValue) -> Option<i64> {
    match value {
        PyValue::Int(PyInt::Small(value)) => i64::try_from(*value).ok(),
        _ => None,
    }
}

fn dict_str<'a>(dict: &'a PyDict, key: &str) -> Option<&'a str> {
    dict.get(key).and_then(as_str)
}

/// Stage 3 T16-a1（T16A-7，T-12）：退役 manifest 下的 DF-05 daemon 定位。
///
/// 退役 manifest 一律跳過第 3 步（manifest runtime ＋ `-I -B -m sw_core.daemon`），即使被竄改而帶有
/// runtime；第 1、2 步不變，都不可用時沿用既有 `DaemonLocateError::NotFound`
/// （CLI 映射為 `DAEMON_BINARY_NOT_FOUND`，不新增錯誤碼）。只使用現有函式與型別，於執行期斷言。
#[cfg(test)]
mod cwd_rule_tests {
    use super::*;

    #[test]
    fn only_paths_with_a_fixed_root_are_independent_of_the_working_directory() {
        for (flavor, value, expected) in [
            (PathFlavor::Posix, "", true),
            (PathFlavor::Posix, "/run/sw.sock", true),
            (PathFlavor::Posix, "unix:///run/sw.sock", true),
            (PathFlavor::Posix, "tcp://127.0.0.1:48700", true),
            (PathFlavor::Posix, " /run/sw.sock", false),
            (PathFlavor::Posix, "~/wal", false),
            (PathFlavor::Posix, "unix://sw.sock", false),
            (PathFlavor::Windows, r"C:\sw\state", true),
            (PathFlavor::Windows, "d:/sw/state", true),
            (PathFlavor::Windows, r"\\server\share\sw", true),
            // 隨目前磁碟機或該磁碟機的目前目錄改變。
            (PathFlavor::Windows, r"\sw\state", false),
            (PathFlavor::Windows, r"C:state", false),
            (PathFlavor::Windows, "state", false),
        ] {
            assert_eq!(independent_of_cwd(flavor, value), expected, "{flavor:?} {value:?}");
        }
    }
}

#[cfg(test)]
mod retired_tests {
    use super::*;
    use crate::ctx::TextIo;
    use std::sync::Arc;
    use sw_pal::fakes::{platform, sysenv::FakeSysEnv, MemFs};
    use sw_pal::traits::SysEnv;
    use sw_proto::runtime_paths::{EnvSnapshot, NativeTraits, RuntimePaths};

    const HOME: &str = "/sw-t12/home";
    const CLI_EXE: &str = "/sw-t12/cli/serialwrap";
    const SIBLING: &str = "/sw-t12/cli/serialwrapd";
    const MANIFEST: &str = "/sw-t12/bundle/release-manifest.json";
    const LAUNCHER: &str = "/sw-t12/bundle/bin/serialwrapd";
    const RUNTIME: &str = "/sw-t12/bundle/py/bin/python3";

    /// 預期 argv 以主機 `Path::join` 組出（與產品解析 manifest 相對路徑、CLI 同層候選的方式相同）：
    /// POSIX 主機上即上方常數本身；Windows 主機上分隔字元由主機決定，避免對照列因寫死 `/` 而失真。
    /// 同時斷言組出的路徑與植入記憶體檔案系統的常數在元件層級相同，不新增平台 cfg（T16A-11）。
    fn expected(base: &str, relative: &str, planted: &str) -> String {
        let joined = Path::new(base).join(relative);
        assert_eq!(joined.as_path(), Path::new(planted), "預期路徑與植入檔案不一致");
        joined.to_string_lossy().into_owned()
    }

    fn expected_launcher() -> String {
        expected("/sw-t12/bundle", "bin/serialwrapd", LAUNCHER)
    }

    fn expected_sibling() -> String {
        expected("/sw-t12/cli", "serialwrapd", SIBLING)
    }

    fn expected_runtime() -> String {
        expected("/sw-t12/bundle", "py/bin/python3", RUNTIME)
    }

    /// 依參數組出 release manifest JSON（形狀同 `contracts/release_manifest.schema.json`）。
    fn manifest_json(
        stage: &str,
        retired: bool,
        implementation: &str,
        with_runtime: bool,
        with_delegate: bool,
    ) -> String {
        let hex = |c: char| c.to_string().repeat(64);
        let retirement = if retired {
            r#""retirement":{"python_daemon":"removed"},"#
        } else {
            ""
        };
        let daemon_extra = if with_runtime {
            format!(
                r#","entry":["py/bin/python3","-I","-B","py/serialwrapd.py"],"runtime":{{"path":"py/bin/python3","python_version":"3.12.7","sha256":"{}"}},"package":{{"name":"serialwrap","version":"1.0.0","wheel_sha256":null,"tree_sha256":"{}"}}"#,
                hex('7'),
                hex('8')
            )
        } else {
            String::new()
        };
        let delegate = if with_delegate {
            format!(
                r#""python_cli_delegate":{{"entry":["py/bin/python3","-I","-B","-m","sw_core.cli"],"tree_sha256":"{}"}},"#,
                hex('8')
            )
        } else {
            String::new()
        };
        let revision = "0".repeat(40);
        format!(
            r#"{{"schema_version":1,"bundle_version":"1.0.0","stage":"{stage}","created_at":"2026-12-19T00:00:00+00:00","target":"x86_64-unknown-linux-gnu","git_revision":"{revision}","contract_revision":"{contract}",{retirement}"components":{{"cli":{{"implementation":"rust","version":"1.0.0","git_revision":"{revision}","path":"bin/serialwrap","sha256":"{cli}"}},"daemon":{{"implementation":"{implementation}","version":"1.0.0","git_revision":"{revision}","launcher":{{"path":"bin/serialwrapd","sha256":"{launcher}"}}{daemon_extra}}},{delegate}"assets":{{"skill_sha256":"{c}","skill_windows_sha256":"{d}","profiles_sha256":"{e}"}},"supervisor":{{"default_mode":"systemd-user","definition_sha256":"{f}"}}}},"pairing":{{"rule":"exact","cli_version":"1.0.0","daemon_version":"1.0.0"}}}}"#,
            contract = "1".repeat(40),
            cli = hex('a'),
            launcher = hex('b'),
            c = hex('c'),
            d = hex('d'),
            e = hex('e'),
            f = hex('f'),
        )
    }

    /// 以記憶體檔案系統建 ctx：manifest 經 `SERIALWRAP_RELEASE_MANIFEST` 指定；`files` 為其餘存在的檔案。
    fn locate(manifest: &str, files: &[&str]) -> Result<Vec<String>, DaemonLocateError> {
        let fs = Arc::new(MemFs::default());
        {
            let mut table = fs.files.lock().unwrap();
            table.insert(PathBuf::from(MANIFEST), Ok(manifest.as_bytes().to_vec()));
            for file in files {
                table.insert(PathBuf::from(file), Ok(b"stub".to_vec()));
            }
        }
        let sysenv = FakeSysEnv::builder()
            .home(Path::new(HOME))
            .var("HOME", HOME)
            .var("SERIALWRAP_RELEASE_MANIFEST", MANIFEST)
            .current_exe(Path::new(CLI_EXE))
            .build();
        let platform = platform().env(sysenv.clone()).fs(fs).build();
        let env = EnvSnapshot::from_pairs(sysenv.vars());
        let native = NativeTraits {
            default_endpoint_is_tcp: false,
            path_flavor: PathFlavor::Posix,
        };
        let home = crate::PlatformHome(platform.env.as_ref());
        let paths = RuntimePaths::resolve(&env, native, &home).expect("測試環境路徑應有效");
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let ctx = CliCtx {
            p: &platform,
            env,
            paths,
            io: TextIo::new(&mut stdout, &mut stderr, "\n"),
            verbose: 0,
            cli_version: "test",
            autostart_lock: None,
        };
        locate_daemon_argv(&ctx)
    }

    #[test]
    fn retired_manifest_never_falls_back_to_python_runtime() {
        // 被竄改的退役 manifest：退役標記＋rust，卻注入 runtime（並帶 delegate，使現行解析器可讀入）。
        // launcher 與 CLI 同層 serialwrapd 都不存在，只有 runtime 檔存在 → 不得退回 Python runtime。
        let tampered = manifest_json("3", true, "rust", true, true);
        let located = locate(&tampered, &[RUNTIME]);
        assert!(
            matches!(located, Err(DaemonLocateError::NotFound)),
            "退役 manifest 不得退回 manifest runtime（-I -B -m sw_core.daemon）：{located:?}"
        );

        // 同樣竄改但不帶 delegate（退役形狀＋注入 runtime）。
        let tampered_no_delegate = manifest_json("3", true, "rust", true, false);
        let located = locate(&tampered_no_delegate, &[RUNTIME]);
        assert!(
            matches!(located, Err(DaemonLocateError::NotFound)),
            "退役 manifest（無 delegate）不得退回 manifest runtime：{located:?}"
        );

        // 第 1、2 步不變：合法退役 manifest 的 launcher 存在 → 用 launcher；只有同層 serialwrapd → 用同層。
        let retired = manifest_json("3", true, "rust", false, false);
        assert_eq!(
            locate(&retired, &[LAUNCHER, SIBLING, RUNTIME]).expect("退役 manifest 的 launcher"),
            vec![expected_launcher()],
            "退役 manifest 第 1 步（manifest launcher）必須照常"
        );
        assert_eq!(
            locate(&retired, &[SIBLING, RUNTIME]).expect("CLI 同層 serialwrapd"),
            vec![expected_sibling()],
            "退役 manifest 第 2 步（CLI 同層 serialwrapd）必須照常"
        );
    }

    #[test]
    fn unretired_keeps_df05_order() {
        // 對照：未退役 Python daemon manifest 的 DF-05 順序 launcher → 同層 serialwrapd → runtime 不變。
        let unretired = manifest_json("1B", false, "python", true, true);
        assert_eq!(
            locate(&unretired, &[LAUNCHER, SIBLING, RUNTIME]).expect("第 1 步"),
            vec![expected_launcher()]
        );
        assert_eq!(
            locate(&unretired, &[SIBLING, RUNTIME]).expect("第 2 步"),
            vec![expected_sibling()]
        );
        let argv = locate(&unretired, &[RUNTIME]).expect("第 3 步");
        assert_eq!(argv[0], expected_runtime());
        assert_eq!(&argv[1..], ["-I", "-B", "-m", "sw_core.daemon"]);
        assert!(matches!(
            locate(&unretired, &[]),
            Err(DaemonLocateError::NotFound)
        ));
    }
}
