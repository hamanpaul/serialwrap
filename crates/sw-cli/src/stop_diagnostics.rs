//! issue 228：停止失敗與 doctor 共用的診斷輸出。
use crate::ctx::CliCtx;
use sw_pal::proc_scan::{stop_probe::StopProbe, ProcIdentity};
use sw_proto::pyjson::{PyDict, PyInt, PyValue};

pub const RECOVERY: &str = "docs/serialwrap-spec.md#停止診斷與復原issue-228";

pub fn message(probe: &StopProbe) -> String {
    if probe.status == "stopped" {
        return "行程已停止（已消失或為殭屍）".into();
    }
    let mut text = format!(
        "行程狀態={}，等待位置={}，是否已送過 SIGKILL={}{}",
        probe
            .state
            .map(|s| s.to_string())
            .unwrap_or_else(|| "未知".into()),
        probe.wchan.as_deref().unwrap_or("未知"),
        if probe.sigkill_sent == Some(true) {
            "是（pending 位元）"
        } else {
            "未知（沒有可確認的送出紀錄）"
        },
        if probe.unavailable.is_some() {
            "；/proc 診斷不完整或平台不支援"
        } else {
            ""
        }
    );
    if probe.state == Some('D') {
        text.push_str("；D state 為核心不可中斷等待，再送 SIGKILL 無效（等待解除前）；不能僅憑此判定 USB/IP 根因。復原：");
        text.push_str(RECOVERY);
    }
    text
}

pub fn entry(pid: Option<u32>, probe: &StopProbe) -> PyValue {
    let mut d = PyDict::new();
    d.insert(
        "pid",
        pid.map(|pid| PyValue::Int(PyInt::Small(i128::from(pid))))
            .unwrap_or(PyValue::Null),
    );
    d.insert("status", PyValue::Str(probe.status.into()));
    d.insert(
        "state",
        probe
            .state
            .map(|s| PyValue::Str(s.to_string()))
            .unwrap_or(PyValue::Null),
    );
    d.insert(
        "wchan",
        probe
            .wchan
            .clone()
            .map(PyValue::Str)
            .unwrap_or(PyValue::Null),
    );
    d.insert(
        "sigkill_sent",
        probe
            .sigkill_sent
            .map(PyValue::Bool)
            .unwrap_or(PyValue::Null),
    );
    d.insert(
        "unavailable",
        probe
            .unavailable
            .map(|s| PyValue::Str(s.into()))
            .unwrap_or(PyValue::Null),
    );
    d.insert("message", PyValue::Str(message(probe)));
    PyValue::Dict(d)
}

/// restart／Windows 停止沿用原身分；只有裸 PID 時保留未知世代，禁止猜測。
pub fn identities(id: &crate::graceful_stop::DaemonIdentity) -> Vec<ProcIdentity> {
    let mut identities = id.tree.clone();
    if let Some(pid) = id.pid {
        if !identities.iter().any(|id| id.pid == pid) {
            identities.push(ProcIdentity { pid, start_ticks: None });
        }
    }
    sw_proto::sort::stable_sort_by_key(&mut identities, |id| id.pid);
    identities.dedup_by_key(|id| id.pid);
    identities
}

pub fn attach(ctx: &CliCtx<'_>, response: &mut PyDict, pids: &[ProcIdentity]) {
    let entries = if pids.is_empty() {
        vec![entry(None, &StopProbe::unavailable("pid_unavailable"))]
    } else {
        pids.iter()
            .map(|id| entry(Some(id.pid), &ctx.p.procs.stop_probe_identity(id)))
            .collect()
    };
    response.insert("stop_diagnostics", PyValue::List(entries));
}

pub fn print(ctx: &mut CliCtx<'_>, response: &PyDict) {
    if let Some(PyValue::List(items)) = response.get("stop_diagnostics") {
        for item in items {
            if let PyValue::Dict(d) = item {
                if let Some(PyValue::Str(message)) = d.get("message") {
                    let _ = ctx.io.err_str(&format!("serialwrap: {message}\n"));
                }
            }
        }
    }
}
