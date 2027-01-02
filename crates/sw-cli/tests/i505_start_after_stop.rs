//! issue 505：on-demand 模式下 `daemon stop` 之後立刻 `daemon start`，舊 daemon 還在結束途中（尚未釋放單一執行個體鎖）時，
//! 新的 serialwrapd 會因拿不到鎖而結束。`daemon start` 必須先等同一個 socket 的舊 daemon 結束再啟動（紅燈測試）。
//!
//! 每個案例先斷言前提（舊行程確實還在、啟動前確實沒有 spawn），再斷言結果；只靠替身時鐘與存活腳本等待明確事件，不靠牆鐘。
//!
//! 測試台限制：`--foreground` 走 `call_foreground`，替身不記錄呼叫次數與時刻，所以 A07 的 `--foreground` 以
//! 「存活檢查累計次數、替身時鐘經過時間、回傳 rc 為前景替身的專用值」證明前景啟動發生在等待之後。

mod support;

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use support::*;

const OLD_PID: u32 = 4242;
const OTHER_PID: u32 = 4343;
/// 測試台第一個 spawn 出來的新 daemon pid。
const NEW_PID: i64 = 9000;
const OK_PING_LINE: &str = r#"{"ok":true,"pong":true}"#;
const NOT_OK_PING_LINE: &str = r#"{"ok":false,"error_code":"NOT_READY"}"#;
const FOREGROUND_RC: i64 = 17;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Os {
    Posix,
    Windows,
}

const OSES: [Os; 2] = [Os::Posix, Os::Windows];

impl Os {
    fn base(self) -> TestEnv {
        match self {
            Os::Posix => TestEnv::posix(),
            Os::Windows => TestEnv::windows(),
        }
    }
    fn endpoint(self, t: &TestEnv) -> String {
        match self {
            Os::Posix => t.default_socket(),
            Os::Windows => TestEnv::win_endpoint().to_string(),
        }
    }
    fn old_proc(self, pid: u32, ep: &str) -> DaemonProc {
        DaemonProc {
            pid,
            socket: Some(ep.to_string()),
            tree: vec![ProcIdentity { pid, start_ticks: None }],
        }
    }
    fn limit(self) -> Duration {
        Duration::from_secs(match self {
            Os::Posix => 3,
            Os::Windows => 5,
        })
    }
    fn newline(self) -> &'static str {
        match self {
            Os::Posix => "\n",
            Os::Windows => "\r\n",
        }
    }
}

/// 記錄每次「舊行程是否存活」檢查當下已發生的 spawn 次數，並依次數決定何時結束。
#[derive(Clone)]
struct Probe {
    seen: Arc<Mutex<Vec<usize>>>,
}

impl Probe {
    fn checks(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
    fn spawns_at_checks(&self) -> Vec<usize> {
        self.seen.lock().unwrap().clone()
    }
}

/// 沒有舊 daemon 的環境；`methods` 為 spawn 之後才回成功的 RPC。
fn clean_env(os: Os, methods: &[&str]) -> (TestEnv, String) {
    let t0 = os.base();
    let ep = os.endpoint(&t0);
    let t = t0
        .with_manifest_launcher()
        .with_process()
        .with_rpc_after_spawn(&ep, methods);
    (t, ep)
}

/// 有同一個 socket 的舊 daemon：前 `alive_checks` 次存活檢查回存活，之後回不存活（`None` 代表永遠存活）。
fn old_env(os: Os, alive_checks: Option<usize>, methods: &[&str]) -> (TestEnv, String, Probe) {
    let t0 = os.base();
    let ep = os.endpoint(&t0);
    let t = t0
        .with_procs(vec![os.old_proc(OLD_PID, &ep)])
        .with_manifest_launcher()
        .with_process()
        .with_rpc_after_spawn(&ep, methods);
    let probe = probe_old(&t, alive_checks);
    (t, ep, probe)
}

fn probe_old(t: &TestEnv, alive_checks: Option<usize>) -> Probe {
    let probe = Probe { seen: Arc::new(Mutex::new(Vec::new())) };
    let seen = Arc::clone(&probe.seen);
    let spawned = t.process().spawn_counter();
    t.procs().alive_while(
        OLD_PID,
        Arc::new(move || {
            let mut seen = seen.lock().unwrap();
            seen.push(spawned.load(Ordering::SeqCst));
            alive_checks.is_none_or(|n| seen.len() <= n)
        }),
    );
    probe
}

fn sleeps_total(t: &TestEnv) -> f64 {
    t.clock().sleeps_s().iter().sum()
}

/// 路徑在 JSON 輸出裡的寫法：在 Windows 主機上跑時，暫存目錄含反斜線，輸出會多一層跳脫。
fn json_text(path: &str) -> String {
    path.replace('\\', "\\\\")
}

fn argv_for(flavor: &str) -> Vec<&'static str> {
    match flavor {
        "foreground" => vec!["daemon", "start", "--foreground"],
        "force" => vec!["daemon", "start", "--force-spawn"],
        _ => vec!["daemon", "start"],
    }
}

fn assert_new_pid(out: &str) {
    assert_eq!(json(out)["pid"], NEW_PID, "回報的是新 daemon 的 pid：{out}");
}

/// A01 / A07 的共同流程：舊行程還在，經過 3 次檢查後結束。
fn assert_waits_then_starts(os: Os, flavor: &str) {
    let methods = ["health.ping", "health.status"];
    let (t, _ep, probe) = old_env(os, Some(4), &methods);
    if flavor == "foreground" {
        t.process().foreground_rc(FOREGROUND_RC);
    }
    assert_eq!(t.process().spawn_count(), 0, "前提：啟動前沒有 spawn");
    assert_eq!(probe.checks(), 0, "前提：尚未檢查過舊行程");
    let (rc, out, _) = t.run(&argv_for(flavor));
    // 前提：舊行程確實被檢查到仍存活，等它結束用了替身時鐘。
    assert!(probe.checks() >= 5, "{flavor} {os:?}：必須持續檢查到舊行程結束，實際 {} 次", probe.checks());
    assert_eq!(probe.spawns_at_checks(), vec![0; probe.checks()], "{flavor} {os:?}：舊行程還在時不得啟動");
    assert_eq!(t.clock().sleeps_s(), vec![0.005, 0.01, 0.02], "{flavor} {os:?}：以既有退避等待舊行程");
    if flavor == "foreground" {
        assert_eq!(rc as i64, FOREGROUND_RC, "{os:?}：等待結束後執行前景啟動：{out}");
        assert_eq!(t.process().spawn_count(), 0);
        return;
    }
    assert_eq!(rc, 0, "{flavor} {os:?}：{out}");
    assert_eq!(t.process().spawn_count(), 1, "{flavor} {os:?}：舊行程結束後恰好啟動一次");
    assert_new_pid(&out);
}

#[test]
fn i505_start_waits_for_the_old_daemon_to_exit() {
    for os in OSES {
        assert_waits_then_starts(os, "background");
    }
}

#[test]
fn i505_no_old_daemon_is_unchanged() {
    for os in OSES {
        let (t, ep) = clean_env(os, &["health.ping", "health.status"]);
        assert_eq!(t.procs().instances_calls(), 0, "前提：尚未掃描");
        let (rc, out, err) = t.run(&["daemon", "start"]);
        assert_eq!(rc, 0, "{os:?}：{out}");
        assert_eq!(out, format!("{{\"ok\":true,\"pid\":{NEW_PID},\"socket\":\"{}\"}}{}", json_text(&ep), os.newline()), "{os:?}：輸出與修正前逐字相同");
        assert_eq!(err, "", "{os:?}");
        assert_eq!(t.procs().instances_calls(), 1, "{os:?}：行程掃描恰好一次");
        assert!(t.clock().sleeps_s().is_empty(), "{os:?}：啟動前沒有任何 sleep");
        assert_eq!(t.process().spawn_count(), 1);
    }
}

#[test]
fn i505_daemon_that_becomes_healthy_is_reused() {
    for os in OSES {
        let t0 = os.base();
        let ep = os.endpoint(&t0);
        let t = t0
            .with_procs(vec![os.old_proc(OLD_PID, &ep)])
            .with_process()
            .with_manifest_launcher();
        t.rpc().respond_seq(&ep, "health.ping", &[NOT_OK_PING_LINE, OK_PING_LINE]);
        let probe = probe_old(&t, None);
        assert_eq!(probe.checks(), 0, "前提：尚未檢查");
        let (rc, out, _) = t.run(&["daemon", "start"]);
        assert!(probe.checks() >= 2, "{os:?}：前提：舊行程確實存在，且掃描之後還被檢查過");
        assert_eq!(rc, 0, "{os:?}：{out}");
        // 既有 already_running 的輸出形狀（第一次 ping 就成功時相同）。
        assert_eq!(out, format!("{{\"already_running\":true,\"ok\":true,\"socket\":\"{}\"}}{}", json_text(&ep), os.newline()), "{os:?}：輸出與既有 already_running 完全相同");
        assert_eq!(t.process().spawn_count(), 0, "{os:?}：不啟動");
    }
}

/// A04 / A07 的共同前半：舊行程一直在。回傳 (環境, 探針)。
fn never_exits(os: Os, methods: &[&str]) -> (TestEnv, Probe) {
    let (t, _ep, probe) = old_env(os, None, methods);
    (t, probe)
}

fn assert_never_exits_ready(os: Os, flavor: &str) {
    let (t, ep, probe) = old_env(os, None, &["health.ping", "health.status"]);
    if flavor == "foreground" {
        t.process().foreground_rc(FOREGROUND_RC);
    }
    // 基準：沒有舊 daemon 時同樣的啟動輸出（各環境的暫存目錄不同，socket 路徑換成本環境的）。
    let (b, base_ep) = clean_env(os, &["health.ping", "health.status"]);
    if flavor == "foreground" {
        b.process().foreground_rc(FOREGROUND_RC);
    }
    let (_, base_out, base_err) = b.run(&argv_for(flavor));
    let base_out = base_out.replace(&json_text(&base_ep), &json_text(&ep));

    assert_eq!(t.process().spawn_count(), 0, "前提：啟動前沒有 spawn");
    let (rc, out, err) = t.run(&argv_for(flavor));
    assert!(probe.checks() >= 3, "{flavor} {os:?}：前提：舊行程整段期間都在");
    assert_eq!(probe.spawns_at_checks(), vec![0; probe.checks()], "{flavor} {os:?}：等待期間不得啟動");
    assert_eq!(t.clock().elapsed(), os.limit(), "{flavor} {os:?}：啟動前經過的時間等於上限");
    assert!((sleeps_total(&t) - os.limit().as_secs_f64()).abs() < 1e-8);
    if flavor == "foreground" {
        assert_eq!(rc as i64, FOREGROUND_RC, "{os:?}：{out}");
        assert_eq!(err, base_err, "{os:?}：前景啟動沒有 D3 說明");
        return;
    }
    assert_eq!(rc, 0, "{flavor} {os:?}：{out}");
    assert_eq!(t.process().spawn_count(), 1, "{flavor} {os:?}：到期後恰好啟動一次");
    assert_new_pid(&out);
    assert_eq!(out, base_out, "{flavor} {os:?}：輸出與沒有舊 daemon 時相同");
    assert_eq!(err, base_err, "{flavor} {os:?}：沒有多印說明");
}

fn assert_never_exits_child_exits(os: Os, flavor: &str) {
    let (t, probe) = never_exits(os, &["health.ping", "health.status"]);
    let t = t.with_spawn_exits(2);
    let (b, _) = clean_env(os, &["health.ping", "health.status"]);
    let b = b.with_spawn_exits(2);
    let (base_rc, base_out, base_err) = b.run(&argv_for(flavor));
    assert_eq!(base_rc, 2, "前提：基準為 DAEMON_EXITED：{base_out}");
    assert_eq!(s(&json(&base_out), "error_code"), "DAEMON_EXITED");

    assert_eq!(t.process().spawn_count(), 0, "前提：啟動前沒有 spawn");
    let (rc, out, err) = t.run(&argv_for(flavor));
    assert!(probe.checks() >= 3, "前提：舊行程整段期間都在");
    assert_eq!(probe.spawns_at_checks(), vec![0; probe.checks()], "等待期間不得啟動");
    assert_eq!(t.clock().elapsed(), os.limit(), "{os:?}：啟動前經過的時間等於上限");
    assert_eq!(t.process().spawn_count(), 1);
    assert_eq!(rc, 2, "{os:?}：{out}");
    assert_eq!(out, base_out, "{os:?}：JSON 與既有 DAEMON_EXITED 逐欄相同");
    let note = format!(
        "同一個 socket 的 serialwrapd（pid={OLD_PID}）還沒有結束，已等 {} 秒；請稍後再試，或用 `serialwrap daemon status` 查看。{}",
        os.limit().as_secs(),
        os.newline()
    );
    assert_eq!(err, format!("{base_err}{note}"), "{os:?}：stderr 在既有內容之後多一行說明");
}

#[test]
fn i505_old_daemon_that_never_exits() {
    for os in OSES {
        assert_never_exits_ready(os, "background");
        assert_never_exits_child_exits(os, "background");
    }
}

#[test]
fn i505_scan_failure_is_unchanged() {
    for os in OSES {
        let (t, ep) = clean_env(os, &["health.ping", "health.status"]);
        t.procs().fail();
        assert_eq!(t.procs().instances_calls(), 0, "前提：尚未掃描");
        let (rc, out, err) = t.run(&["daemon", "start"]);
        assert_eq!(t.procs().instances_calls(), 1, "{os:?}：掃描恰好一次（且失敗）");
        assert_eq!(rc, 0, "{os:?}：{out}");
        assert_eq!(out, format!("{{\"ok\":true,\"pid\":{NEW_PID},\"socket\":\"{}\"}}{}", json_text(&ep), os.newline()));
        assert_eq!(err, "");
        assert!(t.clock().sleeps_s().is_empty(), "{os:?}：行程掃描失敗時直接啟動，不等待");
        assert_eq!(t.process().spawn_count(), 1);
    }
}

#[test]
fn i505_other_socket_is_still_refused() {
    for os in OSES {
        let t0 = os.base();
        let ep = os.endpoint(&t0);
        let other = match os {
            Os::Posix => "/run/other.sock".to_string(),
            Os::Windows => "tcp://127.0.0.1:48799".to_string(),
        };
        let t = t0
            .with_procs(vec![os.old_proc(OLD_PID, &ep), os.old_proc(OTHER_PID, &other)])
            .with_process()
            .with_manifest_launcher();
        let probe = probe_old(&t, None);
        assert_eq!(t.process().spawn_count(), 0, "前提：尚未 spawn");
        let (rc, out, _) = t.run(&["daemon", "start"]);
        assert_eq!(rc, 2, "{os:?}：{out}");
        assert_eq!(s(&json(&out), "error_code"), "DAEMON_ALREADY_RUNNING_ELSEWHERE", "{os:?}");
        assert!(t.clock().sleeps_s().is_empty(), "{os:?}：立刻拒絕，不等待");
        // 替身的行程掃描本身會檢查一次存活；先於 D1 判斷表示掃描之後沒有任何等待用的檢查。
        assert_eq!(probe.checks(), 1, "{os:?}：先於 D1 判斷，不檢查舊行程");
        assert_eq!(t.process().spawn_count(), 0);
    }
}

#[test]
fn i505_foreground_and_force_spawn_also_wait() {
    for os in OSES {
        for flavor in ["foreground", "force"] {
            assert_waits_then_starts(os, flavor);
            assert_never_exits_ready(os, flavor);
        }
    }
}

#[test]
fn i505_windows_autostart_after_stop() {
    let os = Os::Windows;
    let methods = ["health.ping", "health.status", "session.list"];
    // 舊 daemon 幾次檢查後結束：自動啟動成功並重送命令。
    let (t, _ep, probe) = old_env(os, Some(4), &methods);
    assert_eq!(t.process().spawn_count(), 0, "前提：尚未 spawn");
    let (rc, out, err) = t.run(&["session", "list"]);
    assert!(probe.checks() >= 5, "前提：舊行程確實被等到結束，實際 {} 次", probe.checks());
    assert_eq!(probe.spawns_at_checks(), vec![0; probe.checks()], "舊行程還在時不得啟動");
    assert_eq!(rc, 0, "{out}\n{err}");
    assert!(err.contains("已自動啟動"), "須留下自動啟動證據：{err}");
    assert_eq!(t.process().spawn_count(), 1);
    assert_eq!(
        t.rpc().requests().iter().filter(|r| r.1 == "session.list").count(),
        1,
        "自動啟動後重送命令一次"
    );

    // 舊 daemon 一直在：等到上限後恰好啟動一次，照既有自動啟動流程處理。
    let (t, _ep, probe) = old_env(os, None, &methods);
    assert_eq!(t.process().spawn_count(), 0, "前提：尚未 spawn");
    let (rc, out, err) = t.run(&["session", "list"]);
    assert!(probe.checks() >= 3, "前提：舊行程整段期間都在");
    assert_eq!(probe.spawns_at_checks(), vec![0; probe.checks()], "等待期間不得啟動");
    assert_eq!(t.clock().elapsed(), os.limit(), "啟動前經過的時間等於上限");
    assert_eq!(rc, 0, "{out}\n{err}");
    assert!(err.contains("已自動啟動"), "{err}");
    assert_eq!(t.process().spawn_count(), 1, "到期後恰好啟動一次");
}

/// 在 daemon restart 的呼叫過程中記錄 RPC 方法順序。
fn rpc_methods(t: &TestEnv) -> Vec<String> {
    t.rpc().requests().iter().map(|r| r.1.clone()).collect()
}

#[test]
fn i505_restart_is_unchanged() {
    // 舊 daemon 正常結束：restart 自己等過，啟動段不得再等。
    let t0 = TestEnv::posix();
    let sock = t0.default_socket();
    let t = t0
        .with_process()
        .with_manifest_launcher()
        .with_restart_cycle(&sock, 4321, 9000);
    assert_eq!(t.process().spawn_count(), 0, "前提：尚未 spawn");
    let (rc, out, err) = t.run(&["daemon", "restart"]);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(err, "");
    let j = json(&out);
    assert!(j.get("restarted").is_some() && j.get("stopped").is_some());
    assert_eq!(t.process().spawn_count(), 1);
    assert_eq!(t.procs().instances_calls(), 2, "行程掃描次數與修正前相同（身分擷取一次、啟動段一次）");
    assert_eq!(t.clock().sleeps_s(), RESTART_OK_SLEEPS.to_vec(), "restart 的等待序列與修正前相同");
    assert_eq!(rpc_methods(&t), RESTART_OK_RPCS.iter().map(|m| m.to_string()).collect::<Vec<_>>(), "呼叫順序與修正前相同");
    assert_eq!(out, RESTART_OK_OUT.replace("{SOCK}", &json_text(&sock)) + "\n");

    // 舊 daemon 一直不結束：restart 等到上限回 TIMEOUT，不啟動。
    let t0 = TestEnv::posix();
    let sock = t0.default_socket();
    let t = t0
        .with_process()
        .with_manifest_launcher()
        .with_daemon_alive_forever(&sock, 4321);
    assert_eq!(t.process().spawn_count(), 0, "前提：尚未 spawn");
    let (rc, out, _) = t.run(&["daemon", "restart"]);
    assert_eq!(rc, 1, "{out}");
    let j = json(&out);
    assert_eq!(s(&j, "error_code"), "TIMEOUT");
    assert_eq!(s(&j, "phase"), "restart_wait_old_exit");
    assert_eq!(t.process().spawn_count(), 0, "舊 daemon 不結束時不啟動");
    assert_eq!(t.clock().elapsed(), Duration::from_secs(10), "只等一次，上限 10 秒");
}

const RESTART_OK_SLEEPS: [f64; 0] = [];
const RESTART_OK_RPCS: [&str; 5] = ["health.ping", "health.status", "daemon.stop", "health.ping", "health.status"];
const RESTART_OK_OUT: &str =
    r#"{"ok":true,"restarted":true,"start":{"ok":true,"pid":9000,"socket":"{SOCK}"},"stopped":true}"#;
