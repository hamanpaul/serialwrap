//! 0.5.3 覆蓋補測（sw-cli 一）：`graceful_stop` 的停止失敗、hard stop 失敗、還原啟用失敗與交接鏈上限。
//!
//! 直接呼叫公開 API，以替身 RPC／行程掃描／服務控制製造單一失敗條件；斷言回傳的失敗種類與內容、
//! 實際執行過的服務動作（`ran` 與服務替身的記錄）以及 RPC 是否送出。

mod support;

use std::sync::Arc;
use std::time::Duration;

use support::*;
use sw_cli::graceful_stop::{
    ensure_released_or_rehandoff, graceful_stop, graceful_stop_with, wait_handoff_gone, DaemonIdentity, HandoffError,
    HandoffLink, HandoffWait, StopFailure, StopRpc, MAX_HANDOFF_CHAIN,
};
use sw_pal::proc_scan::{DaemonProc, ProcIdentity};
use sw_pal::service_ctl::ServiceResult;
use sw_pal::traits::SupervisionMode;

const POSIX_EP: &str = "/tmp/sw-cov/serialwrapd.sock";
const GRANT: &str = r#"{"ok":true,"stopping":true,"handoff_token":"0123456789abcdef0123456789abcdef"}"#;

fn failure_result(mode: &str, action: &str) -> ServiceResult {
    ServiceResult {
        ok: false,
        mode: mode.to_string(),
        action: action.to_string(),
        rc: Some(1),
        stdout: Some("out".into()),
        stderr: Some("err".into()),
        error_code: Some("INTERNAL_ERROR"),
        hint: None,
        phase: None,
    }
}

fn service_actions(t: &TestEnv) -> Vec<String> {
    t.service().actions().into_iter().map(|a| a.1).collect()
}

fn record(pid: u32, socket: &str, tree: Vec<u32>) -> DaemonProc {
    DaemonProc {
        pid,
        socket: Some(socket.to_string()),
        tree: tree.into_iter().map(|p| ProcIdentity { pid: p, start_ticks: Some(u64::from(p)) }).collect(),
    }
}

/// 行程掃描有 socket 資訊、永遠回應 ping 的 daemon：`ensure_released_or_rehandoff` 以 socket 比對 endpoint。
fn scanned_daemon(pid: u32, mode: SupervisionMode) -> TestEnv {
    let t = TestEnv::posix()
        .with_supervisor_state(mode, true, true)
        .with_procs(vec![record(pid, POSIX_EP, vec![pid])])
        .with_rpc_ok(POSIX_EP, "health.ping", r#"{"ok":true}"#)
        .with_rpc_ok(POSIX_EP, "health.status", &format!(r#"{{"ok":true,"pid":{pid},"version":"test"}}"#));
    t.rpc().respond(&t.isolated_endpoint(POSIX_EP), "daemon.handoff_stop", GRANT);
    t
}

fn handoff(t: &TestEnv, mode: SupervisionMode) -> Result<sw_cli::graceful_stop::StopReport, StopFailure> {
    t.with_cli_ctx(|ctx| {
        graceful_stop_with(ctx, &mode, POSIX_EP, false, false, "service_stop_wait_stop", StopRpc::Handoff { reason: "update" })
    })
}

// ---- Plain stop（service stop）-----------------------------------------------------------

#[test]
fn plain_stop_fails_when_disabling_windows_task_fails_and_sends_no_stop() {
    let t = TestEnv::windows()
        .with_config("supervision_mode: windows-task\n")
        .with_real_service()
        .with_daemon_alive_forever(TestEnv::win_endpoint(), 900)
        .with_command(&["schtasks", "/Change", "/TN", "serialwrap", "/DISABLE"], 5, "", "denied");
    let (rc, out, _) = t.run(&["service", "stop"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(s(&j, "error_code"), "INTERNAL_ERROR");
    assert_eq!(s(&j, "phase"), "service_disable");
    assert!(t.rpc().requests().iter().all(|r| r.1 != "daemon.stop"), "停用失敗就不得送 daemon.stop");
}

#[test]
fn plain_stop_reports_failed_re_enable_after_a_graceful_exit() {
    let t = TestEnv::windows()
        .with_config("supervision_mode: windows-task\n")
        .with_real_service()
        .with_daemon_alive_then_gone(TestEnv::win_endpoint(), 900, 4)
        .with_command(&["schtasks", "/Change", "/TN", "serialwrap", "/ENABLE"], 7, "", "denied");
    let (rc, out, _) = t.run(&["service", "stop"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(s(&j, "error_code"), "INTERNAL_ERROR");
    assert_eq!(s(&j, "phase"), "service_enable", "{j:?}");
    assert!(
        t.calls().iter().all(|c| c.get(1).map(String::as_str) != Some("/End")),
        "已正常結束不得硬殺：{:?}",
        t.calls()
    );
}

#[test]
fn plain_stop_hard_stop_failure_still_tries_to_re_enable_and_reports_the_hard_stop() {
    let t = TestEnv::windows()
        .with_config("supervision_mode: windows-task\n")
        .with_real_service()
        .with_daemon_alive_forever(TestEnv::win_endpoint(), 900)
        .with_command(&["schtasks", "/End", "/TN", "serialwrap"], 9, "", "cannot end");
    let (rc, out, _) = t.run(&["service", "stop"]);
    assert_eq!(rc, 2, "{out}");
    let calls = t.calls();
    let end = calls.iter().position(|c| c.get(1).map(String::as_str) == Some("/End")).expect("逾時後必須嘗試 /End");
    let enable = calls
        .iter()
        .position(|c| c.last().map(String::as_str) == Some("/ENABLE"))
        .expect("硬殺失敗後仍要把工作還原為啟用");
    assert!(end < enable, "{calls:?}");
}

#[test]
fn plain_stop_of_systemd_daemon_that_never_exits_times_out_without_hard_stop() {
    let t = TestEnv::posix()
        .with_supervisor_state(SupervisionMode::SystemdUser, true, true)
        .with_daemon_alive_forever(POSIX_EP, 4242);
    let err = t
        .with_cli_ctx(|ctx| graceful_stop(ctx, &SupervisionMode::SystemdUser, POSIX_EP, false, false, "service_stop_wait_stop"))
        .expect_err("daemon 不結束必須逾時");
    match err {
        StopFailure::Timeout { phase, id, ran } => {
            assert_eq!(phase, "service_stop_wait_stop");
            assert_eq!(id.pid, Some(4242));
            assert_eq!(ran, vec![vec!["serialwrap".to_string(), "daemon".into(), "stop".into()]]);
        }
        other => panic!("{other:?}"),
    }
    assert!(!service_actions(&t).iter().any(|a| a == "hard_stop"), "plain stop 對 systemd 不硬殺");
}

// ---- 交接路徑 ---------------------------------------------------------------------------

#[test]
fn handoff_hard_stop_failure_is_reported_with_hold_and_chain() {
    let t = TestEnv::posix()
        .with_supervisor_state(SupervisionMode::SystemdUser, true, true)
        .with_daemon_alive_forever(POSIX_EP, 4242);
    t.rpc().respond(&t.isolated_endpoint(POSIX_EP), "daemon.handoff_stop", GRANT);
    // hold_autostart 成功，緊接的 hard_stop 失敗。
    t.service().respond(ServiceResult { ok: true, ..failure_result("systemd-user", "hold_autostart") });
    t.service().respond(failure_result("systemd-user", "hard_stop"));
    let err = handoff(&t, SupervisionMode::SystemdUser).expect_err("hard stop 失敗必須回報");
    match err.cause() {
        StopFailure::Service(result) => {
            assert!(!result.ok);
            assert_eq!(result.action, "hard_stop");
            assert_eq!(result.stdout.as_deref(), Some("out"));
        }
        other => panic!("{other:?}"),
    }
    assert!(err.hold().is_some(), "失敗仍須帶出已取得的 hold，讓呼叫端撤銷");
    assert_eq!(err.chain().len(), 1);
    assert_eq!(err.chain()[0].pid, Some(4242));
    assert!(!err.chain()[0].relaunched);
    assert_eq!(service_actions(&t).iter().filter(|a| *a == "hard_stop").count(), 1);
}

#[test]
fn handoff_follows_successor_identity_that_the_scan_reports_without_a_tree() {
    // 舊實例交接後，endpoint 上出現新 pid 的實例（process scan 沒給樹）：視為接手者並重新交接。
    let t = TestEnv::posix()
        .with_supervisor_state(SupervisionMode::SystemdUser, true, true)
        .with_daemon_alive_forever(POSIX_EP, 4242)
        .with_identity_swap_after(10.0, 4242, 5151);
    t.service().stop_rpc_on_hard_stop(t.rpc().clone(), &t.isolated_endpoint(POSIX_EP));
    t.rpc().respond(&t.isolated_endpoint(POSIX_EP), "daemon.handoff_stop", GRANT);
    let report = handoff(&t, SupervisionMode::SystemdUser).expect("接手者取得新 grant 後可停止");
    assert_eq!(report.chain.len(), 2);
    assert_eq!(report.chain[1].pid, Some(5151));
    assert!(report.chain[1].relaunched, "第二段必須標為被重新拉起的實例");
}

#[test]
fn wait_handoff_gone_names_the_successor_even_when_its_tree_lacks_its_own_pid() {
    let t = TestEnv::posix()
        .with_procs(vec![record(5151, POSIX_EP, vec![])])
        .with_rpc_ok(POSIX_EP, "health.ping", r#"{"ok":true}"#)
        .with_rpc_ok(POSIX_EP, "health.status", r#"{"ok":true,"pid":4242}"#);
    let old = DaemonIdentity { pid: Some(4242), tree: vec![ProcIdentity { pid: 4242, start_ticks: Some(4242) }], known: true };
    let outcome = t.with_cli_ctx(|ctx| wait_handoff_gone(ctx, POSIX_EP, &old, Duration::from_secs(1)));
    match outcome {
        HandoffWait::Relaunched(id) => {
            assert_eq!(id.pid, Some(5151));
            assert!(id.known);
            assert_eq!(id.tree, vec![ProcIdentity { pid: 5151, start_ticks: None }], "樹裡必須補上自己的 pid");
        }
        other => panic!("{other:?}"),
    }
}

// ---- ensure_released_or_rehandoff ----------------------------------------------------------

#[test]
fn ensure_released_times_out_when_endpoint_answers_but_no_process_owns_it() {
    let t = TestEnv::posix()
        .with_supervisor_state(SupervisionMode::SystemdUser, true, true)
        .with_rpc_ok(POSIX_EP, "health.ping", r#"{"ok":true}"#);
    let mut chain = Vec::new();
    let err = t
        .with_cli_ctx(|ctx| ensure_released_or_rehandoff(ctx, &SupervisionMode::SystemdUser, POSIX_EP, false, "update", "update_confirm_released", &mut chain))
        .expect_err("有人回應卻找不到行程：不得當成已釋放");
    match err {
        StopFailure::Timeout { phase, id, ran } => {
            assert_eq!(phase, "update_confirm_released");
            assert_eq!(id, DaemonIdentity::default());
            assert!(ran.is_empty());
        }
        other => panic!("{other:?}"),
    }
    assert!(chain.is_empty());
    assert_eq!(t.rpc().requests().iter().filter(|r| r.1 == "daemon.handoff_stop").count(), 0);
}

#[test]
fn ensure_released_stops_after_the_relaunch_chain_limit_and_lists_pids() {
    let t = TestEnv::posix()
        .with_supervisor_state(SupervisionMode::SystemdUser, true, true)
        .with_procs(vec![record(9100, POSIX_EP, vec![9100])])
        .with_rpc_ok(POSIX_EP, "health.ping", r#"{"ok":true}"#);
    let mut chain: Vec<HandoffLink> = (0..MAX_HANDOFF_CHAIN)
        .map(|n| HandoffLink { token: format!("t{n}"), pid: Some(9000 + n as u32), relaunched: n > 0 })
        .collect();
    let err = t
        .with_cli_ctx(|ctx| ensure_released_or_rehandoff(ctx, &SupervisionMode::SystemdUser, POSIX_EP, false, "update", "update_confirm_released", &mut chain))
        .expect_err("鏈已滿且仍有實例：必須停止");
    match err {
        StopFailure::RelaunchLoop { pids } => assert_eq!(pids, vec![9001, 9002, 9100], "只列被重新拉起的連結與目前實例"),
        other => panic!("{other:?}"),
    }
    assert_eq!(chain.len(), MAX_HANDOFF_CHAIN, "不得再追加交接連結");
    assert_eq!(t.rpc().requests().iter().filter(|r| r.1 == "daemon.handoff_stop").count(), 0, "鏈滿後不得再送交接");
}

#[test]
fn ensure_released_hard_stops_only_a_still_running_same_identity_and_reports_failures() {
    // 交接後 10 秒同一實例仍在：監管模式下 hard stop；hard stop 失敗要原樣回報。
    let t = scanned_daemon(4242, SupervisionMode::SystemdUser);
    t.service().respond(failure_result("systemd-user", "hard_stop"));
    let mut chain = Vec::new();
    let err = t
        .with_cli_ctx(|ctx| ensure_released_or_rehandoff(ctx, &SupervisionMode::SystemdUser, POSIX_EP, false, "update", "update_confirm_released", &mut chain))
        .expect_err("hard stop 失敗必須回報");
    assert!(matches!(&err, StopFailure::Service(r) if r.action == "hard_stop"), "{err:?}");
    assert_eq!(chain.len(), 1);
    assert_eq!(chain[0].pid, Some(4242));
    assert_eq!(service_actions(&t), ["hard_stop"]);

    // 同一實例、hard stop 成功但實例仍不消失：逾時。
    let t = scanned_daemon(4242, SupervisionMode::SystemdUser);
    let mut chain = Vec::new();
    let err = t
        .with_cli_ctx(|ctx| ensure_released_or_rehandoff(ctx, &SupervisionMode::SystemdUser, POSIX_EP, false, "update", "update_confirm_released", &mut chain))
        .expect_err("實例不消失必須逾時");
    match err {
        StopFailure::Timeout { phase, id, .. } => {
            assert_eq!(phase, "update_confirm_released");
            assert_eq!(id.pid, Some(4242));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(service_actions(&t), ["hard_stop"]);
}

#[test]
fn ensure_released_never_hard_stops_an_unsupervised_daemon() {
    // on-demand 沒有監管項可 hard stop：同一實例不結束時只重新要求交接，達到鏈上限後以 RelaunchLoop 失敗。
    let t = scanned_daemon(4242, SupervisionMode::OnDemand);
    let mut chain = Vec::new();
    let err = t
        .with_cli_ctx(|ctx| ensure_released_or_rehandoff(ctx, &SupervisionMode::OnDemand, POSIX_EP, false, "update", "update_confirm_released", &mut chain))
        .expect_err("daemon 不結束必須失敗");
    match err {
        StopFailure::RelaunchLoop { pids } => assert_eq!(pids, vec![4242, 4242, 4242], "第 2、3 次連結標為重新拉起，再加上目前實例"),
        other => panic!("{other:?}"),
    }
    assert_eq!(chain.len(), MAX_HANDOFF_CHAIN);
    assert_eq!(
        t.rpc().requests().iter().filter(|r| r.1 == "daemon.handoff_stop").count(),
        MAX_HANDOFF_CHAIN,
        "交接要求恰好到鏈上限"
    );
    assert!(t.service().actions().iter().all(|a| a.1 != "hard_stop"), "on-demand 不得 hard stop");
}

// ---- request_handoff 的回應判讀 ----------------------------------------------------------

#[test]
fn handoff_refusal_without_error_code_is_reported_as_unknown_error() {
    let t = TestEnv::posix()
        .with_supervisor_state(SupervisionMode::SystemdUser, true, true)
        .with_idle_daemon(POSIX_EP, 4242);
    t.rpc().respond(&t.isolated_endpoint(POSIX_EP), "daemon.handoff_stop", r#"{"ok":false,"error_code":5}"#);
    let err = handoff(&t, SupervisionMode::SystemdUser).expect_err("沒有字串錯誤碼的拒絕必須回報");
    match err.cause() {
        StopFailure::Handoff(HandoffError::Unconfirmed { code, probe, .. }) => {
            assert_eq!(probe, &"daemon.handoff_stop");
            assert_eq!(code, "UNKNOWN_ERROR");
        }
        StopFailure::Handoff(other) => panic!("{other:?}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(service_actions(&t).iter().filter(|a| *a == "hard_stop").count(), 0);
}

#[test]
fn on_demand_handoff_reports_unexpected_autostart_lock_errors() {
    let t = TestEnv::posix()
        .with_supervisor_state(SupervisionMode::OnDemand, true, true)
        .with_idle_daemon(POSIX_EP, 4242)
        .with_fs_fault_lock(sw_pal::PalErrorKind::Io);
    let err = handoff(&t, SupervisionMode::OnDemand).expect_err("取不到 autostart.lock 必須拒絕交接");
    match err.cause() {
        StopFailure::Hold(result) => {
            assert_eq!(result.phase, Some("autostart_lock"));
            assert_eq!(result.error_code, Some("INTERNAL_ERROR"), "非逾時的鎖錯誤維持 INTERNAL_ERROR");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(t.rpc().requests().iter().filter(|r| r.1 == "daemon.handoff_stop").count(), 0);
    let _ = Arc::strong_count(t.rpc());
}

#[test]
fn wait_handoff_gone_ignores_a_non_numeric_pid_in_health_status() {
    // health.status 回的 pid 不是整數：不能當成「換了一個 pid」而誤判為被重新拉起。
    let t = TestEnv::posix()
        .with_procs(vec![record(4242, POSIX_EP, vec![4242])])
        .with_rpc_ok(POSIX_EP, "health.ping", r#"{"ok":true}"#)
        .with_rpc_ok(POSIX_EP, "health.status", r#"{"ok":true,"pid":"4242"}"#);
    let old = DaemonIdentity { pid: Some(4242), tree: vec![ProcIdentity { pid: 4242, start_ticks: Some(4242) }], known: true };
    let outcome = t.with_cli_ctx(|ctx| wait_handoff_gone(ctx, POSIX_EP, &old, Duration::ZERO));
    assert_eq!(outcome, HandoffWait::TimedOut);
}
