//! OD-48（含修訂）、S1X-c-1 與 D8 的行為測試：0.4.0 `setup` 遇到 0.3.x 舊 daemon 時的停止與還原。
//!
//! 規格：`docs/rust-refactor/reviews/od48-design-v2.md`（docs/parity-amendments 分支）D1～D10；
//! 裁決：`reviews/rulings/s1.md` 的 OD-48、OD-48 修訂、S1X-c-1。legacy 專用的中斷注入點另立清單
//! （`LEGACY_CRASH_POINTS`），不加進 `support::CRASH_POINTS` 的凍結迴圈。

mod support;

use support::*;
use sw_pal::service_ctl::{EnabledQuery, TaskQuery};
use sw_proto::pyjson::{PyInt, PyValue};

fn acts(t: &TestEnv) -> Vec<String> {
    t.service().actions().into_iter().map(|a| a.1).collect()
}

fn methods(t: &TestEnv) -> Vec<String> {
    t.rpc().requests().iter().map(|r| r.1.clone()).collect()
}

/// 已在跑、unit 卻是 disabled 的 systemd-user 監管（真實 systemd：`is-active` 為 active、`is-enabled` 為 disabled）。
fn disabled_but_running_user_unit(t: &TestEnv) {
    t.service().query_script(vec![TaskQuery::Running]);
    t.service().set_enabled_query(Some(EnabledQuery::Known(Some(false))));
}

#[test]
fn d8_disabled_running_unit_stays_disabled_after_update() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", false, true)
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION);
    disabled_but_running_user_unit(&t);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 0, "{out}");
    let actions = acts(&t);
    assert!(
        !actions.iter().any(|a| a == "release_autostart:true" || a == "set_enabled:true"),
        "原本 disabled 的 unit 升級後不得被改成 enabled：{actions:?}"
    );
    assert!(actions.iter().any(|a| a == "release_autostart:false"), "{actions:?}");
}

#[test]
fn d8_disabled_running_unit_stays_disabled_after_refusal() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", false, true)
        .with_idle_daemon_default(4242)
        .with_rpc_ok_default(
            "daemon.handoff_stop",
            "{\"ok\":false,\"error_code\":\"SESSION_BUSY\",\"busy\":[{\"com\":\"COM0\",\"state\":\"READY\",\"foreground_busy\":true,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false,\"ops\":[\"file.push\"]}]}",
        );
    disabled_but_running_user_unit(&t);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 2, "{out}");
    assert_eq!(s(&json(&out), "error_code"), "SESSION_BUSY");
    let actions = acts(&t);
    assert!(
        !actions.iter().any(|a| a == "release_autostart:true" || a == "set_enabled:true"),
        "拒絕後撤銷 hold 不得把 disabled unit 改成 enabled：{actions:?}"
    );
    assert!(!methods(&t).iter().any(|m| m == "daemon.stop"));
}

const SYS_SOCKET: &str = "/run/serialwrap/serialwrapd.sock";
const FLASHING_LIST: &str = "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"FLASHING\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false}]}";

fn system_daemon_flashing(t: TestEnv) -> TestEnv {
    t.with_supervisor_state("systemd-system", true, true)
        .with_rpc_ok(SYS_SOCKET, "health.ping", "{\"ok\":true,\"pid\":4242}")
        .with_rpc_ok(SYS_SOCKET, "health.status", "{\"ok\":true,\"pid\":4242,\"version\":\"0.4.0\"}")
        .with_rpc_ok(SYS_SOCKET, "mcu.status", "{\"flashing\":true,\"ok\":true}")
        .with_rpc_ok(SYS_SOCKET, "session.list", FLASHING_LIST)
        .with_procs(vec![DaemonProc {
            pid: 4242,
            socket: Some(SYS_SOCKET.into()),
            tree: vec![ProcIdentity { pid: 4242, start_ticks: Some(9) }],
        }])
}

/// S1X-c-1／D9(i)：systemd-system 的 daemon 在固定 socket 上 flash 中，update 必須偵測到並拒絕。
#[test]
fn s1x_c1_update_detects_systemd_system_daemon_on_fixed_socket() {
    let t = system_daemon_flashing(
        TestEnv::posix()
            .with_install_root()
            .with_installed("0.4.0")
            .with_current("0.4.0", None)
            .with_bundle(CURRENT_VERSION),
    );
    let (rc, out, _) = t.run_from_bundle(&["setup", "--system", "--with-sudo"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("FLASHING_BUSY", "update_safety_check"), "{out}");
    let current = sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap();
    assert_eq!(current.bundle_version, "0.4.0");
    assert!(methods(&t).iter().all(|m| m != "daemon.handoff_stop" && m != "daemon.stop"));
    assert!(t.journal_json().is_none());
}

/// S1X-c-1／D9(i)：首次安裝（無 current-release.json）同樣以 systemd-system 固定 socket 偵測舊 daemon。
#[test]
fn s1x_c1_first_install_detects_systemd_system_daemon_on_fixed_socket() {
    let t = system_daemon_flashing(
        TestEnv::posix()
            .with_install_root()
            .with_bundle(CURRENT_VERSION),
    );
    let (rc, out, _) = t.run_from_bundle(&["setup", "--system", "--with-sudo"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("FLASHING_BUSY", "update_safety_check"), "{out}");
    assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none());
    assert!(methods(&t).iter().all(|m| m != "daemon.handoff_stop" && m != "daemon.stop"));
}

/// D3.2：ping 不通改掃 /proc 時，找到 socket 不符的同 uid serialwrapd 必須 fail-closed（DEVICE_STILL_HELD），
/// 不得當成 daemon 不存在繼續。
#[test]
fn d3_2_foreign_socket_daemon_without_rpc_fails_closed() {
    let other = "/tmp/elsewhere/serialwrapd.sock";
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("on-demand", false, false)
        .with_procs(vec![DaemonProc {
            pid: 5151,
            socket: Some(other.into()),
            tree: vec![ProcIdentity { pid: 5151, start_ticks: Some(3) }],
        }]);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("DEVICE_STILL_HELD", "update_safety_check"), "{out}");
    assert!(out.contains("5151") && out.contains(other), "需附 pids 與 socket：{out}");
    assert_eq!(sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version, "0.4.0");
}

/// D3.2：監管查詢顯示 running，卻沒有可 RPC 的 daemon → fail-closed。
#[test]
fn d3_2_supervisor_running_without_rpc_daemon_fails_closed() {
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("DEVICE_STILL_HELD", "update_safety_check"), "{out}");
    assert_eq!(sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version, "0.4.0");
}

/// S1X-c-1：supervision-mode set 也以舊模式的 instance endpoint 做安全檢查（systemd-system 固定 socket）。
#[test]
fn s1x_c1_supervision_switch_detects_systemd_system_daemon_on_fixed_socket() {
    let t = system_daemon_flashing(TestEnv::posix().with_systemd(true));
    let cfg = t.config_bytes();
    let (rc, out, _) = t.run(&["supervision-mode", "set", "on-demand", "--with-sudo"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("FLASHING_BUSY", "supervision_set_safety_check"), "{out}");
    assert_eq!(t.config_bytes(), cfg);
    assert!(methods(&t).iter().all(|m| m != "daemon.handoff_stop" && m != "daemon.stop"));
}

// ───────── OD-48 legacy 停止（D9 (a)～(l)） ─────────

fn legacy_capture_path(t: &TestEnv) -> std::path::PathBuf {
    t.install_root().join("install-journal.legacy.json")
}

fn step<'a>(j: &'a PyValue, op: &str, name: &str) -> PyValue {
    let steps = match dict(j, op) {
        PyValue::Dict(d) => match d.get("steps") { Some(PyValue::List(items)) => items.clone(), _ => Vec::new() },
        _ => Vec::new(),
    };
    steps
        .into_iter()
        .find(|item| matches!(item, PyValue::Dict(d) if d.get("step") == Some(&PyValue::Str(name.into()))))
        .unwrap_or(PyValue::Null)
}

fn detail_of(step: &PyValue) -> PyValue {
    match step {
        PyValue::Dict(d) => d.get("detail").cloned().unwrap_or(PyValue::Null),
        _ => PyValue::Null,
    }
}

fn legacy_on_demand_install() -> TestEnv {
    let base = TestEnv::posix().with_install_root().with_bundle("0.4.0").with_supervisor_state("on-demand", false, false);
    let ep = base.default_socket();
    base.with_legacy_daemon(&ep, 4242).with_new_daemon_after_legacy("0.4.0")
}

/// D9(a)：on-demand 的 0.3.2 daemon → RPC daemon.stop → 切換成功 → 新 daemon 由 setup 啟動。
#[test]
fn legacy_a_on_demand_install_stops_with_rpc_and_setup_starts_new_daemon() {
    let t = legacy_on_demand_install().with_legacy_linger(Some(std::time::Duration::from_secs(40)));
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    let stop = detail_of(&step(&j, "install", "stop_supervisor"));
    assert_eq!(s(&stop, "handoff"), "legacy_stopped", "{out}");
    let legacy = dict(&stop, "legacy_stop");
    assert_eq!((s(legacy, "method"), s(legacy, "from_version")), ("rpc_daemon_stop", "0.3.2"));
    assert_eq!(legacy.get_key("stability_window_ms"), Some(&PyValue::Int(PyInt::Small(5000))));
    let waited = match legacy.get_key("waited_ms") { Some(PyValue::Int(PyInt::Small(ms))) => *ms, other => panic!("{other:?}") };
    assert!(waited >= 45_000, "必須等到行程結束後再穩定 5 s（socket 消失不代表 UART 已釋放）：{waited}");
    assert_eq!(methods(&t).iter().filter(|m| *m == "daemon.stop").count(), 1);
    assert_eq!(t.process().spawn_count(), 1, "新 daemon 必須由 setup 自己啟動");
    let start = detail_of(&step(&j, "install", "start_and_verify"));
    assert_eq!(start.get_key("started"), Some(&PyValue::Bool(true)), "{out}");
    assert_eq!(sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version, "0.4.0");
    assert!(t.journal_json().is_none());
    assert!(!legacy_capture_path(&t).exists(), "成功後擷取檔必須清除");
}

/// D9(a)／(g)：systemd-user unit 的 MainPID 相符 → 在 hold 之下 systemctl stop，不送 daemon.stop。
#[test]
fn legacy_a_systemd_user_main_pid_uses_systemctl_stop() {
    let base = TestEnv::posix().with_install_root().with_bundle("0.4.0").with_systemd(true).with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true);
    let ep = base.default_socket();
    let t = base.with_legacy_daemon(&ep, 4242).with_legacy_main_pid("systemd-user").with_new_daemon_after_legacy("0.4.0");
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    let stop = detail_of(&step(&j, "install", "stop_supervisor"));
    let legacy = dict(&stop, "legacy_stop");
    assert_eq!(s(legacy, "method"), "systemctl_stop");
    assert!(methods(&t).iter().all(|m| m != "daemon.stop"), "MainPID 相符時不得改送 RPC");
    let actions = acts(&t);
    let hold = actions.iter().position(|a| a == "hold_autostart").expect("hold");
    let stop = actions.iter().position(|a| a == "stop").expect("systemctl stop");
    let start = actions.iter().rposition(|a| a == "start").expect("新版由 setup 啟動");
    assert!(hold < stop && stop < start, "{actions:?}");
    assert!(!actions.iter().any(|a| a == "hard_stop"), "不得硬殺：{actions:?}");
}

fn legacy_on_demand_update() -> TestEnv {
    let base = TestEnv::posix().with_install_root().with_installed("0.3.9").with_current("0.3.9", None).with_bundle("0.4.0")
        .with_supervisor_state("on-demand", false, false);
    let ep = base.default_socket();
    base.with_legacy_daemon(&ep, 4242)
}

fn assert_fail_closed_untouched(t: &TestEnv, out: &str) {
    let j = json(out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("METHOD_NOT_FOUND", "update_safety_check"), "{out}");
    assert!(methods(t).iter().all(|m| m != "daemon.stop"), "fail-closed 不得送 daemon.stop");
    assert!(!acts(t).iter().any(|a| a == "stop" || a == "hard_stop"));
    assert!(t.journal_json().is_none() && !legacy_capture_path(t).exists());
    assert_eq!(t.service().hold_state_now(), HoldState::NotHeld);
}

/// D9(b)：METHOD_NOT_FOUND 帶 version 0.3.2，但行程是 bundle 下的原生執行檔（P5～P7 Rust daemon 也回 0.3.2）→ fail-closed。
#[test]
fn legacy_b_native_exe_in_bundle_path_fails_closed() {
    let t = legacy_on_demand_install();
    let native = t.install_root().join("versions/0.4.0/bin/serialwrapd").display().to_string();
    let t = t.with_legacy_details(|details| {
        details.exe = Some(native.clone());
        details.argv = vec![native.clone(), "--socket".into(), "x".into()];
    });
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 2, "{out}");
    assert_fail_closed_untouched(&t, &out);
    assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none());
}

/// D9(b)：Python 直譯器但 script 位於 `<install_root>/versions/`（bundle 管理的 daemon）→ fail-closed。
#[test]
fn legacy_b_python_script_under_versions_fails_closed() {
    let t = legacy_on_demand_install();
    // 此測試使用 POSIX caps；用 POSIX 字串連接，避免 Windows host 的 PathBuf::join 混入反斜線。
    let script = format!("{}/versions/0.3.9/py/serialwrapd.py", t.install_root().display());
    let t = t.with_legacy_details(|details| {
        details.argv = vec!["/usr/bin/python3".into(), "-I".into(), "-B".into(), script.clone()];
    });
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 2, "{out}");
    assert_fail_closed_untouched(&t, &out);
}

/// D1.2：版本 ≥ 0.4.0 的 METHOD_NOT_FOUND 不屬 legacy → fail-closed。
#[test]
fn legacy_b_version_not_below_040_fails_closed() {
    let t = legacy_on_demand_install();
    let ep = t.default_socket();
    let t = t
        .with_rpc_ok(&ep, "daemon.handoff_stop", "{\"ok\":false,\"error_code\":\"METHOD_NOT_FOUND\",\"version\":\"0.4.0\"}")
        .with_rpc_ok(&ep, "health.status", "{\"ok\":true,\"pid\":4242,\"version\":\"0.4.0\"}");
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 2, "{out}");
    assert_fail_closed_untouched(&t, &out);
}

/// D9(b)：版本取不到（拒絕回應與 health.status 皆無 version）→ fail-closed。
#[test]
fn legacy_b_unknown_version_fails_closed() {
    let t = legacy_on_demand_install();
    let ep = t.default_socket();
    let t = t
        .with_rpc_ok(&ep, "daemon.handoff_stop", "{\"ok\":false,\"error_code\":\"METHOD_NOT_FOUND\"}")
        .with_rpc_ok(&ep, "health.status", "{\"ok\":true,\"pid\":4242}");
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 2, "{out}");
    assert_fail_closed_untouched(&t, &out);
}

const BUSY_FG_LIST: &str = "{\"ok\":true,\"sessions\":[{\"com\":\"COM0\",\"state\":\"READY\",\"foreground_busy\":true,\"outstanding_commands\":1,\"interactive_session_id\":null,\"recovering\":false,\"attached_real_path\":\"/dev/ttyUSB0\"}]}";

/// D9(c)：停止前檢查（D3.3）發現 flash 進行中 → FLASHING_BUSY，未送任何 stop，hold 撤銷。
#[test]
fn legacy_c_flashing_at_precheck_refuses_without_stop() {
    let t = legacy_on_demand_install();
    let ep = t.default_socket();
    t.rpc().respond_seq(&t.isolated_endpoint(&ep), "mcu.status", &["{\"ok\":true,\"flashing\":false}", "{\"ok\":true,\"flashing\":true}"]);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("FLASHING_BUSY", "update_safety_check"), "{out}");
    assert_eq!(j.get_key("legacy_daemon_stopped"), Some(&PyValue::Bool(false)));
    assert!(methods(&t).iter().all(|m| m != "daemon.stop"));
    assert!(t.journal_json().is_none() && !legacy_capture_path(&t).exists());
    assert!(!t.autostart_lock_held());
}

/// D9(c)：停止前檢查發現 session 忙碌 → SESSION_BUSY 附明細，未送 stop（systemd：未送 systemctl stop、hold 撤銷）。
#[test]
fn legacy_c_session_busy_at_precheck_refuses_without_stop() {
    let base = TestEnv::posix().with_install_root().with_bundle("0.4.0").with_systemd(true).with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true);
    let ep = base.default_socket();
    let t = base.with_legacy_daemon(&ep, 4242).with_legacy_main_pid("systemd-user");
    t.rpc().respond_seq(&t.isolated_endpoint(&ep), "session.list", &[LEGACY_SESSION_LIST, BUSY_FG_LIST]);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("SESSION_BUSY", "update_safety_check"), "{out}");
    assert!(out.contains("\"busy\""), "需附忙碌明細：{out}");
    assert!(!acts(&t).iter().any(|a| a == "stop"), "{:?}", acts(&t));
    assert!(methods(&t).iter().all(|m| m != "daemon.stop"));
    assert_eq!(t.service().hold_state_now(), HoldState::NotHeld);
}

/// D9(d)：stop 後 330 s 仍未結束 → legacy_stop_pending；不重啟任何 daemon，journal 與擷取檔保留（含 pid＋start_ticks）。
#[test]
fn legacy_d_never_exits_is_pending_without_restart() {
    let base = TestEnv::posix().with_install_root().with_bundle("0.4.0").with_systemd(true).with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true);
    let ep = base.default_socket();
    let t = base.with_legacy_daemon(&ep, 4242).with_legacy_main_pid("systemd-user").with_legacy_linger(None)
        .with_new_daemon_after_legacy("0.4.0");
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")), ("TIMEOUT", "update_confirm_released", "legacy_stop_pending"), "{out}");
    let legacy = dict(&j, "legacy_daemon");
    assert_eq!(legacy.get_key("pid"), Some(&PyValue::Int(PyInt::Small(4242))));
    assert_eq!(legacy.get_key("start_ticks"), Some(&PyValue::Int(PyInt::Small(74242))));
    assert_eq!(s(&j, "holders_status"), "ok", "舊行程未結束（UART holder 掃描本身無誤）：{out}");
    let waited = match j.get_key("waited_ms") { Some(PyValue::Int(PyInt::Small(ms))) => *ms, other => panic!("{other:?}") };
    assert!(waited >= 330_000, "等待上限 330 s：{waited}");
    assert!(!acts(&t).iter().any(|a| a == "start" || a == "hard_stop"), "不得重啟或硬殺：{:?}", acts(&t));
    assert_eq!(t.process().spawn_count(), 0);
    let journal = t.journal_json().expect("journal 保留");
    assert_eq!(s(dict(&journal, "legacy"), "stage"), "stop_sent");
    assert!(legacy_capture_path(&t).exists());
    assert_eq!(t.service().hold_state_now(), HoldState::Held, "hold 保留");
    // 下一次 recover：舊行程仍在 → 維持 pending，不動任何東西。
    let pending = t.recover().expect("journal 存在");
    assert_eq!((pending.ok, pending.reason.as_deref()), (false, Some("legacy_stop_pending")));
    assert!(t.journal_json().is_some());
    // 舊行程結束後 → 依 D6 還原，仍不啟動任何 daemon。
    t.procs().alive_while(4242, std::sync::Arc::new(|| false));
    let recovered = t.recover().expect("journal 存在");
    assert!(recovered.ok, "{recovered:?}");
    assert_eq!(recovered.detail.get("legacy_daemon_stopped"), Some(&PyValue::Bool(true)));
    assert!(t.journal_json().is_none() && !legacy_capture_path(&t).exists());
    assert!(!acts(&t).iter().any(|a| a == "start"), "{:?}", acts(&t));
    assert_eq!(t.process().spawn_count(), 0);
}

/// D9(e)：stop 後一再被重拉 → 再停，總停止次數超過 3 → RelaunchLoop；不重啟任何 daemon。
#[test]
fn legacy_e_relaunch_loop_after_three_stops() {
    let t = legacy_on_demand_install().with_legacy_relaunches(&[5001, 5002, 5003]);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("DEVICE_STILL_HELD", "relaunch_loop"), "{out}");
    assert_eq!(methods(&t).iter().filter(|m| *m == "daemon.stop").count(), 3, "總共最多停 3 次");
    assert_eq!(j.get_key("legacy_daemon_stopped"), Some(&PyValue::Bool(true)));
    assert!(s(&j, "restart_hint").contains("serialwrapd"), "{out}");
    assert_eq!(t.process().spawn_count(), 0);
    assert!(t.journal_json().is_none());
    assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none());
}

/// D9(e)：重拉一次 → 對它重做 D1＋D3 再停 → 成功，relaunch_count 為 1，擷取檔記錄兩筆。
#[test]
fn legacy_e_single_relaunch_is_restopped() {
    let t = legacy_on_demand_install().with_legacy_relaunches(&[5001]);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    let stop = detail_of(&step(&j, "install", "stop_supervisor"));
    assert_eq!(dict(&stop, "legacy_stop").get_key("relaunch_count"), Some(&PyValue::Int(PyInt::Small(1))));
    assert_eq!(methods(&t).iter().filter(|m| *m == "daemon.stop").count(), 2);
    assert_eq!(t.process().spawn_count(), 1);
}

/// D9(f)：legacy stop 後、切換後失敗（新 daemon 立即結束）→ 安裝還原，之後不再啟動任何 daemon，報告附啟動指令。
#[test]
fn legacy_f_post_switch_failure_restores_install_without_restart() {
    let t = legacy_on_demand_install().with_spawn_exits(1);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(s(&j, "phase"), "update_start_and_verify", "{out}");
    assert!(b(&dict(&j, "install"), "reverted"), "{out}");
    assert_eq!(j.get_key("legacy_daemon_stopped"), Some(&PyValue::Bool(true)));
    assert_eq!(j.get_key("restored"), Some(&PyValue::Bool(true)));
    assert!(s(&j, "restart_hint").contains("/opt/legacy-home/.local/bin/serialwrapd"), "{out}");
    assert_eq!(t.process().spawn_count(), 1, "還原後不得再啟動任何 daemon");
    assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none());
    assert!(t.journal_json().is_none());
}

/// D9(f)：legacy stop 後、切換前失敗（confirm_released 發現 UART 仍被持有）→ 撤銷 hold，不啟動任何 daemon。
#[test]
fn legacy_f_pre_switch_failure_releases_hold_without_restart() {
    let base = TestEnv::posix().with_install_root().with_bundle("0.4.0").with_systemd(true).with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true);
    let ep = base.default_socket();
    let t = base.with_legacy_daemon(&ep, 4242).with_legacy_main_pid("systemd-user").with_new_daemon_after_legacy("0.4.0");
    t.procs().uart_holders_script(vec![(Vec::new(), sw_pal::proc_scan::HolderScanStatus::Ok)]);
    t.procs().holders(vec![7777], sw_pal::proc_scan::HolderScanStatus::Ok);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("DEVICE_STILL_HELD", "update_confirm_released"), "{out}");
    assert_eq!(j.get_key("legacy_daemon_stopped"), Some(&PyValue::Bool(true)));
    assert_eq!(s(&j, "restart_hint"), "systemctl --user start serialwrap");
    let actions = acts(&t);
    assert!(!actions.iter().any(|a| a == "start"), "不得啟動任何 daemon：{actions:?}");
    assert!(actions.iter().any(|a| a == "release_autostart:true"), "撤銷 hold 時還原原 enabled：{actions:?}");
    assert_eq!(t.service().hold_state_now(), HoldState::NotHeld);
}

/// D9(g)：systemd 模式但 MainPID 不是該 daemon（例如手動啟動）→ 改用 RPC daemon.stop。
#[test]
fn legacy_g_main_pid_mismatch_uses_rpc_stop() {
    let base = TestEnv::posix().with_install_root().with_bundle("0.4.0").with_systemd(true).with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true);
    let ep = base.default_socket();
    let t = base.with_legacy_daemon(&ep, 4242).with_new_daemon_after_legacy("0.4.0");
    t.service().set_main_pid(&SupervisionMode::SystemdUser, Ok(Some(9999)));
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    let stop = detail_of(&step(&j, "install", "stop_supervisor"));
    assert_eq!(s(dict(&stop, "legacy_stop"), "method"), "rpc_daemon_stop");
    assert_eq!(methods(&t).iter().filter(|m| *m == "daemon.stop").count(), 1);
}

/// D9(h)：除目標外還有同 uid 的 serialwrapd → 停止前 fail-closed（附 pids 與 socket）。
#[test]
fn legacy_h_other_same_uid_daemon_fails_closed_before_stop() {
    let t = legacy_on_demand_install().with_other_serialwrapd(6060, Some("/tmp/other/serialwrapd.sock"), LEGACY_UID);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("DEVICE_STILL_HELD", "other_daemon_present"), "{out}");
    assert!(out.contains("6060") && out.contains("/tmp/other/serialwrapd.sock"), "{out}");
    assert!(methods(&t).iter().all(|m| m != "daemon.stop"));
    assert!(t.journal_json().is_none());
}

/// D3.2：他 uid 的 serialwrapd 排除在掃描之外並在報告標註，不阻擋升級。
#[test]
fn legacy_h_other_uid_daemon_is_noted_not_blocking() {
    let t = legacy_on_demand_install().with_other_serialwrapd(6061, Some("/run/other-user/serialwrapd.sock"), LEGACY_UID + 1);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    let stop = detail_of(&step(&j, "install", "stop_supervisor"));
    assert_eq!(dict(&stop, "legacy_stop").get_key("other_uid_pids"), Some(&PyValue::List(vec![PyValue::Int(PyInt::Small(6061))])));
}

/// D9(i)：systemd-system 固定 socket 上的 0.3.2 daemon（update 與 first-install）都被偵測、flash 中拒絕。
#[test]
fn legacy_i_systemd_system_fixed_socket_detected_for_update_and_install() {
    for update in [true, false] {
        let base = TestEnv::posix().with_install_root().with_bundle("0.4.0").with_supervisor_state("systemd-system", true, true);
        let base = if update { base.with_installed("0.3.9").with_current("0.3.9", None) } else { base };
        let t = base.with_legacy_daemon(SYS_SOCKET, 4242)
            .with_rpc_ok(SYS_SOCKET, "mcu.status", "{\"ok\":true,\"flashing\":true}");
        let (rc, out, _) = t.run_from_bundle(&["setup", "--system", "--with-sudo"]);
        assert_eq!(rc, 2, "{out}");
        let j = json(&out);
        assert_eq!((s(&j, "error_code"), s(&j, "phase")), ("FLASHING_BUSY", "update_safety_check"), "update={update} {out}");
        assert!(methods(&t).iter().all(|m| m != "daemon.stop" && m != "daemon.handoff_stop"));
    }
}

/// D9(k)：行程結束後的穩定窗內出現新 serialwrapd → 不算已停；視為重拉並再停。
#[test]
fn legacy_k_relaunch_inside_stability_window_is_not_stopped() {
    let t = legacy_on_demand_install().with_legacy_linger(Some(std::time::Duration::from_secs(2))).with_legacy_relaunches(&[5001]);
    // 5001 在第一次 daemon.stop 後 4 s 才出現（4242 已於 2 s 結束，穩定窗尚未滿 5 s）。
    let rpc = std::sync::Arc::clone(t.rpc());
    let clock = std::sync::Arc::clone(t.clock());
    let ep = t.isolated_endpoint(&t.default_socket());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(None::<u64>));
    t.procs().alive_while(5001, std::sync::Arc::new(move || {
        let stops = rpc.request_count(&ep, "daemon.stop");
        if stops == 0 { return false; }
        let now = clock.mono_ns();
        let at = *seen.lock().unwrap().get_or_insert(now);
        stops < 2 && now.saturating_sub(at) >= 4_000_000_000
    }));
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    let legacy = dict(&detail_of(&step(&j, "install", "stop_supervisor")), "legacy_stop").clone();
    assert_eq!(legacy.get_key("relaunch_count"), Some(&PyValue::Int(PyInt::Small(1))), "{out}");
    let waited = match legacy.get_key("waited_ms") { Some(PyValue::Int(PyInt::Small(ms))) => *ms, other => panic!("{other:?}") };
    assert!(waited >= 9_000, "重拉後必須重新計穩定窗：{waited}");
    assert_eq!(methods(&t).iter().filter(|m| *m == "daemon.stop").count(), 2);
    assert_eq!(t.clock().sleeps_s().iter().filter(|sleep| **sleep == 0.005).count(), 2,
        "Y1：再次送出停止後，退避必須重新從 5 ms 起算");
}

/// 2026-11-06 實機的掃描形狀：`systemd --user`（fd 目錄可讀、條目全部 PermissionDenied）與 `(sd-pam)`（fd 目錄讀不到）。
fn user_session_partial_scan(holders: Vec<u32>) -> sw_pal::proc_scan::HolderScan {
    partial_scan(holders, &[])
}

/// 測試替身的自身 uid。
const ME: u32 = 1000;

/// 整個無法檢查的行程；`uids` 為 `Uid:` 四欄（real、effective、saved、fs），四 uid 分類由此推得（與 sw-pal 相同規則）。
fn uninspectable(pid: u32, start_ticks: u64, comm: &str, reason: sw_pal::proc_scan::UninspectableReason, uids: [u32; 4]) -> sw_pal::proc_scan::UninspectableProc {
    use sw_pal::proc_scan::{UidMatch, UninspectableProc};
    let uid_match = if uids.iter().all(|uid| *uid == ME) { UidMatch::All } else { UidMatch::Partial };
    UninspectableProc { pid, start_ticks: Some(start_ticks), comm: Some(comm.into()), reason, uid_match, uids: Some(uids) }
}

/// `systemd --user`（407）、`(sd-pam)`（408）之外另有 `extra` 這些整個無法檢查的同 uid 行程（pid、start_ticks、comm）。
fn partial_scan(holders: Vec<u32>, extra: &[(u32, u64, &str)]) -> sw_pal::proc_scan::HolderScan {
    let extra = extra.iter().map(|(pid, start_ticks, comm)| (*pid, *start_ticks, *comm, [ME; 4])).collect::<Vec<_>>();
    partial_scan_with_uids(holders, &extra)
}

/// 同 `partial_scan`，`extra` 另帶 `Uid:` 四欄（例如 setuid 的 `fusermount3` 為 `[1000, 0, 0, 0]`）。
fn partial_scan_with_uids(holders: Vec<u32>, extra: &[(u32, u64, &str, [u32; 4])]) -> sw_pal::proc_scan::HolderScan {
    use sw_pal::proc_scan::{HolderScan, HolderScanOutcome, UninspectableReason, UninspectableSet};
    let mut procs = vec![
        uninspectable(407, 1407, "systemd", UninspectableReason::FdEntriesDenied, [ME; 4]),
        uninspectable(408, 1408, "(sd-pam)", UninspectableReason::FdDirDenied, [ME; 4]),
    ];
    for (pid, start_ticks, comm, uids) in extra {
        procs.retain(|item| item.pid != *pid);
        procs.push(uninspectable(*pid, *start_ticks, comm, UninspectableReason::FdDirDenied, *uids));
    }
    HolderScan { holders, outcome: HolderScanOutcome::Partial(UninspectableSet::new(procs).expect("非空")) }
}

fn systemd_user_legacy_with_linger(linger: std::time::Duration) -> TestEnv {
    let base = TestEnv::posix().with_install_root().with_bundle("0.4.0").with_systemd(true).with_var("USER", "alice")
        .with_supervisor_state("systemd-user", true, true);
    let ep = base.default_socket();
    base.with_legacy_daemon(&ep, 4242).with_legacy_main_pid("systemd-user").with_legacy_linger(Some(linger))
        .with_new_daemon_after_legacy("0.4.0")
}

/// D5.2（2026-11-06 實機：0.3.x → 0.4.0 等滿 330 s 回 legacy_stop_pending，`alive_pids` 與 `holder_pids` 皆空）：
/// systemd user session 的同 uid 行程整個無法檢查——`(sd-pam)` 為 non-dumpable，`/proc/<pid>/fd` 讀不到；
/// `systemd --user` 的 fd 目錄列得出，但條目全部 PermissionDenied。舊行程樹已結束、讀得到的同 uid 行程都沒有
/// 持有 UART、只剩這類行程時，照穩定窗放行，並在 `legacy_stop` 以 `holders_status: "partial"` 標註、
/// `uninspectable_procs` 列出 pid、comm 與原因。
#[test]
fn legacy_d5_2_uninspectable_same_uid_process_is_reported_not_blocking() {
    let t = systemd_user_legacy_with_linger(std::time::Duration::from_secs(3));
    t.procs().uart_holder_scan_script(vec![user_session_partial_scan(Vec::new())]);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    let legacy = dict(&detail_of(&step(&j, "install", "stop_supervisor")), "legacy_stop").clone();
    assert_eq!(s(&legacy, "method"), "systemctl_stop", "{out}");
    assert_eq!(s(&legacy, "holders_status"), "partial", "{out}");
    let procs = match legacy.get_key("uninspectable_procs") { Some(PyValue::List(items)) => items.clone(), other => panic!("{other:?}: {out}") };
    assert_eq!(procs.len(), 2, "{out}");
    assert_eq!((s(&procs[0], "comm"), s(&procs[0], "reason")), ("systemd", "fd_entries_denied"), "{out}");
    assert_eq!(procs[0].get_key("pid"), Some(&PyValue::Int(PyInt::Small(407))));
    assert_eq!(procs[0].get_key("start_ticks"), Some(&PyValue::Int(PyInt::Small(1407))));
    assert_eq!((s(&procs[1], "comm"), s(&procs[1], "reason")), ("(sd-pam)", "fd_dir_denied"), "{out}");
    assert_eq!(procs[1].get_key("pid"), Some(&PyValue::Int(PyInt::Small(408))));
    let waited = match legacy.get_key("waited_ms") { Some(PyValue::Int(PyInt::Small(ms))) => *ms, other => panic!("{other:?}") };
    assert!((8_000..330_000).contains(&waited), "行程結束（3 s）後照 5 s 穩定窗放行，不得等到上限：{waited}");
    assert!(acts(&t).iter().any(|a| a == "start"), "新 daemon 由 setup 啟動：{:?}", acts(&t));
    assert!(!acts(&t).iter().any(|a| a == "hard_stop"), "不得硬殺：{:?}", acts(&t));
    assert!(t.journal_json().is_none());
}

/// D5.2 範圍：只有「停止前就已存在的行程整個無法檢查」才放行。目標 tty 讀不到或同一行程部分 fd 讀不到（Permission）、
/// 原因不明（Unknown）、或讀得到的行程仍持有 UART 時，維持原本的保守行為，等到上限回 legacy_stop_pending；
/// 逾時回應以 `holders_status` 標出最後一次 holder 掃描的狀態（`alive_pids`／`holder_pids` 皆空時據此診斷）。
#[test]
fn legacy_d5_2_other_holder_scan_failures_still_block_until_limit() {
    use sw_pal::proc_scan::{HolderScan, HolderScanStatus};
    let cases = [
        ("permission", HolderScan::from_pair((Vec::new(), HolderScanStatus::Permission)), Vec::<i128>::new()),
        ("unknown", HolderScan::from_pair((Vec::new(), HolderScanStatus::Unknown)), Vec::new()),
        ("partial", user_session_partial_scan(vec![7777]), vec![7777]),
    ];
    for (name, scan, holder_pids) in cases {
        let t = systemd_user_legacy_with_linger(std::time::Duration::from_secs(1));
        t.procs().uart_holder_scan_script(vec![scan]);
        let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
        assert_eq!(rc, 2, "{name}: {out}");
        let j = json(&out);
        assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("TIMEOUT", "legacy_stop_pending"), "{name}: {out}");
        assert_eq!(j.get_key("alive_pids"), Some(&list(Vec::new())), "{name}：舊行程已結束：{out}");
        assert_eq!(
            j.get_key("holder_pids"),
            Some(&list(holder_pids.into_iter().map(|pid| PyValue::Int(PyInt::Small(pid))).collect())),
            "{name}: {out}"
        );
        assert_eq!(s(&j, "holders_status"), name, "{out}");
        let waited = match j.get_key("waited_ms") { Some(PyValue::Int(PyInt::Small(ms))) => *ms, other => panic!("{other:?}") };
        assert!(waited >= 330_000, "{name}：等待上限 330 s：{waited}");
        assert!(!acts(&t).iter().any(|a| a == "start" || a == "hard_stop"), "{name}：不得重啟或硬殺：{:?}", acts(&t));
        assert!(t.journal_json().is_some(), "{name}：journal 保留");
    }
}

fn int_of(value: &PyValue, key: &str) -> i128 {
    match value.get_key(key) {
        Some(PyValue::Int(PyInt::Small(number))) => *number,
        other => panic!("{key}: {other:?}"),
    }
}

fn list_of<'a>(value: &'a (impl GetKey + ?Sized), key: &str) -> &'a [PyValue] {
    match value.get_key(key) {
        Some(PyValue::List(items)) => items,
        other => panic!("{key}: {other:?}"),
    }
}

/// PR 250 審查必修 3：放行只限停止舊 daemon 前就已存在、且整個無法檢查的行程（停止前快照；編排者裁決 2026-11-07 起
/// 不論四 uid 分類）。停止後才出現的
/// 整個無法檢查行程（例如 `ssh-agent` 這類 non-dumpable 程式，或帶 file capability／`PR_SET_DUMPABLE=0` 的 UART 工具）
/// 可能正開著 UART，不得放行：維持等待，逾時回 legacy_stop_pending，並在 `uninspectable_procs` 指出是新出現的行程。
#[test]
fn legacy_d5_2_uninspectable_process_appearing_after_stop_blocks() {
    let t = systemd_user_legacy_with_linger(std::time::Duration::from_secs(1));
    // 第一筆是停止前快照（407、408）；之後的每次等待掃描都多出停止後才出現的 555。
    t.procs().uart_holder_scan_script(vec![
        user_session_partial_scan(Vec::new()),
        partial_scan(Vec::new(), &[(555, 1555, "ssh-agent")]),
    ]);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("TIMEOUT", "legacy_stop_pending"), "{out}");
    assert_eq!(s(&j, "holders_status"), "partial", "{out}");
    let procs = list_of(&j, "uninspectable_procs");
    let fresh = procs.iter().filter(|item| item.get_key("seen_before_stop") == Some(&PyValue::Bool(false))).collect::<Vec<_>>();
    assert_eq!(fresh.len(), 1, "{out}");
    assert_eq!((int_of(fresh[0], "pid"), s(fresh[0], "comm")), (555, "ssh-agent"), "{out}");
    let reasons = list_of(dict(&j, "last_unstable"), "reasons");
    assert_eq!(reasons, &[PyValue::Str("new_uninspectable".into())], "{out}");
    assert!(!acts(&t).iter().any(|a| a == "start" || a == "hard_stop"), "不得重啟或硬殺：{:?}", acts(&t));
    assert!(t.journal_json().is_some(), "journal 保留");
}

/// 編排者裁決 2026-11-07（PR 250 第二輪，放行依據改為停止前快照）：常駐的 setuid 行程（`fusermount3`，`Uid: 1000 0 0 0`）
/// 停止前就已存在、fd 讀不到 → 放行，並在 `legacy_stop.uninspectable_procs` 以 `uid_match: "partial"` 與 `uids`
/// 標出它是 uid 部分相同的行程。
#[test]
fn legacy_d5_2_preexisting_setuid_uninspectable_process_is_reported_not_blocking() {
    let t = systemd_user_legacy_with_linger(std::time::Duration::from_secs(1));
    t.procs().uart_holder_scan_script(vec![partial_scan_with_uids(Vec::new(), &[(902, 1902, "fusermount3", [ME, 0, 0, 0])])]);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 0, "{out}");
    let j = json(&out);
    let legacy = dict(&detail_of(&step(&j, "install", "stop_supervisor")), "legacy_stop").clone();
    assert_eq!(s(&legacy, "holders_status"), "partial", "{out}");
    let procs = list_of(&legacy, "uninspectable_procs");
    let setuid = procs.iter().find(|item| int_of(item, "pid") == 902).unwrap_or_else(|| panic!("{out}"));
    assert_eq!((s(setuid, "comm"), s(setuid, "uid_match")), ("fusermount3", "partial"), "{out}");
    assert_eq!(list_of(setuid, "uids"), &[1000, 0, 0, 0].map(|uid| PyValue::Int(PyInt::Small(uid))), "{out}");
    assert_eq!(setuid.get_key("seen_before_stop"), None, "成功報告不帶逾時診斷欄位：{out}");
    let same = procs.iter().find(|item| int_of(item, "pid") == 408).unwrap_or_else(|| panic!("{out}"));
    assert_eq!(s(same, "uid_match"), "all", "{out}");
    assert!(acts(&t).iter().any(|a| a == "start"), "新 daemon 由 setup 啟動：{:?}", acts(&t));
}

/// 編排者裁決 2026-11-07：停止後才出現、fd 讀不到的行程不論 uid 都擋下——`fusermount3` 型（`Uid: 1000 0 0 0`）與
/// 第一輪 setuid `cu` 情境（`Uid: 1000 10 10 10`）停止後才出現時，維持等待到上限，逾時回應以 `seen_before_stop: false`
/// 與 `uid_match: "partial"` 指出它。
#[test]
fn legacy_d5_2_setuid_uninspectable_process_appearing_after_stop_blocks() {
    for (pid, comm, uids) in [(902, "fusermount3", [ME, 0, 0, 0]), (900, "cu", [ME, 10, 10, 10])] {
        let t = systemd_user_legacy_with_linger(std::time::Duration::from_secs(1));
        t.procs().uart_holder_scan_script(vec![
            user_session_partial_scan(Vec::new()),
            partial_scan_with_uids(Vec::new(), &[(pid, 1000 + u64::from(pid), comm, uids)]),
        ]);
        let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
        assert_eq!(rc, 2, "{comm}: {out}");
        let j = json(&out);
        assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("TIMEOUT", "legacy_stop_pending"), "{comm}: {out}");
        let procs = list_of(&j, "uninspectable_procs");
        let fresh = procs.iter().filter(|item| item.get_key("seen_before_stop") == Some(&PyValue::Bool(false))).collect::<Vec<_>>();
        assert_eq!(fresh.len(), 1, "{comm}: {out}");
        assert_eq!((int_of(fresh[0], "pid"), s(fresh[0], "comm"), s(fresh[0], "uid_match")), (i128::from(pid), comm, "partial"), "{comm}: {out}");
        assert_eq!(list_of(fresh[0], "uids"), &uids.map(|uid| PyValue::Int(PyInt::Small(i128::from(uid)))), "{comm}: {out}");
        assert_eq!(list_of(dict(&j, "last_unstable"), "reasons"), &[PyValue::Str("new_uninspectable".into())], "{comm}: {out}");
        assert!(!acts(&t).iter().any(|a| a == "start" || a == "hard_stop"), "{comm}：不得重啟或硬殺：{:?}", acts(&t));
    }
}

/// 編排者裁決 2026-11-07：停止前快照取得失敗（送出 stop 前的掃描另有讀取失敗，`Permission`／`Unknown`）時 fail-closed——
/// 不得把那次掃描附帶的清單當成快照，也不得因拿不到快照就全部放行：停止後的無法檢查行程一律不放行，等到上限，
/// 逾時回應以 `before_stop_snapshot: "failed"` 標出。
#[test]
fn legacy_d5_2_before_stop_snapshot_failure_admits_nothing() {
    use sw_pal::proc_scan::{HolderScan, HolderScanOutcome};
    for name in ["permission", "unknown"] {
        let t = systemd_user_legacy_with_linger(std::time::Duration::from_secs(1));
        let listed = user_session_partial_scan(Vec::new()).uninspectable().to_vec();
        let failed = HolderScan {
            holders: Vec::new(),
            outcome: if name == "permission" { HolderScanOutcome::Permission(listed) } else { HolderScanOutcome::Unknown(listed) },
        };
        t.procs().uart_holder_scan_script(vec![failed, user_session_partial_scan(Vec::new())]);
        let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
        assert_eq!(rc, 2, "{name}: {out}");
        let j = json(&out);
        assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("TIMEOUT", "legacy_stop_pending"), "{name}: {out}");
        assert_eq!(s(&j, "before_stop_snapshot"), "failed", "{name}: {out}");
        let procs = list_of(&j, "uninspectable_procs");
        assert_eq!(procs.len(), 2, "{name}: {out}");
        assert!(procs.iter().all(|item| item.get_key("seen_before_stop") == Some(&PyValue::Bool(false))), "{name}: {out}");
        assert_eq!(list_of(dict(&j, "last_unstable"), "reasons"), &[PyValue::Str("new_uninspectable".into())], "{name}: {out}");
        assert!(!acts(&t).iter().any(|a| a == "start" || a == "hard_stop"), "{name}：不得重啟或硬殺：{:?}", acts(&t));
    }
}

/// PR 250 審查一併處理 6：`Partial` 一定附帶無法檢查的行程清單；組不出（或收到）空清單的 `Partial` 時，
/// 不得被當成「只剩停止前就已存在的行程無法檢查」而無聲放行。
#[test]
fn legacy_d5_2_partial_without_uninspectable_list_does_not_pass() {
    use sw_pal::proc_scan::{HolderScan, HolderScanStatus};
    let t = systemd_user_legacy_with_linger(std::time::Duration::from_secs(1));
    // 型別上組不出空清單的 `Partial`；替身或舊介面只給 `(holders, Partial)` 時一律降為 `Unknown`。
    t.procs().uart_holder_scan_script(vec![HolderScan::from_pair((Vec::new(), HolderScanStatus::Partial))]);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("TIMEOUT", "legacy_stop_pending"), "{out}");
    assert_eq!(s(&j, "holders_status"), "unknown", "{out}");
    assert!(!acts(&t).iter().any(|a| a == "start" || a == "hard_stop"), "不得重啟或硬殺：{:?}", acts(&t));
}

/// PR 250 審查必修 3（pid 重用）：停止前快照以 pid＋start_ticks 辨識；同 pid 但 start_ticks 不同的無法檢查行程是
/// 停止後才出現的另一個行程，不得因 pid 相同而放行。
#[test]
fn legacy_d5_2_reused_pid_of_uninspectable_process_blocks() {
    let t = systemd_user_legacy_with_linger(std::time::Duration::from_secs(1));
    t.procs().uart_holder_scan_script(vec![
        user_session_partial_scan(Vec::new()),
        partial_scan(Vec::new(), &[(408, 9408, "cu")]),
    ]);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("TIMEOUT", "legacy_stop_pending"), "{out}");
    let procs = list_of(&j, "uninspectable_procs");
    let fresh = procs.iter().filter(|item| item.get_key("seen_before_stop") == Some(&PyValue::Bool(false))).collect::<Vec<_>>();
    assert_eq!(fresh.len(), 1, "{out}");
    assert_eq!((int_of(fresh[0], "pid"), int_of(fresh[0], "start_ticks")), (408, 9408), "{out}");
    assert!(!acts(&t).iter().any(|a| a == "start" || a == "hard_stop"), "不得重啟或硬殺：{:?}", acts(&t));
}

/// PR 250 審查一併處理 4：逾時回應要看得出上一次穩定窗被什麼打斷。舊行程到 326 s 才結束、之後的掃描都乾淨，
/// 330 s 逾時當下 `alive_pids`、`holder_pids` 皆空且 `holders_status` 為 ok；`last_unstable` 須指出最後一次
/// 不穩定的時間與原因（舊行程仍存活），`uninspectable_procs` 列出最後一次掃描的結果（此處為空）。
#[test]
fn legacy_d5_timeout_reports_last_stability_break() {
    let t = systemd_user_legacy_with_linger(std::time::Duration::from_secs(326));
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("TIMEOUT", "legacy_stop_pending"), "{out}");
    assert_eq!(j.get_key("alive_pids"), Some(&list(Vec::new())), "{out}");
    assert_eq!(s(&j, "holders_status"), "ok", "{out}");
    assert!(list_of(&j, "uninspectable_procs").is_empty(), "{out}");
    assert_eq!(s(&j, "daemon_scan"), "ok", "{out}");
    let last = dict(&j, "last_unstable");
    assert_eq!(list_of(last, "reasons"), &[PyValue::Str("legacy_alive".into())], "{out}");
    let at = int_of(last, "waited_ms");
    assert!((325_000..330_000).contains(&at), "最後一次不穩定在舊行程結束前：{at}");
}

/// PR 250 審查一併處理 4：停止後 `serialwrapd_instances()` 一直失敗（無法確認沒有重拉）時，逾時回應要看得出來。
#[test]
fn legacy_d5_timeout_reports_daemon_scan_failure() {
    let t = systemd_user_legacy_with_linger(std::time::Duration::from_secs(1));
    let stopped = t.service().stop_signal();
    t.procs().fail_instances_while(std::sync::Arc::new(move || stopped.load(std::sync::atomic::Ordering::SeqCst)));
    let (rc, out, _) = t.run_from_bundle(&["setup", "--user"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!((s(&j, "error_code"), s(&j, "reason")), ("TIMEOUT", "legacy_stop_pending"), "{out}");
    assert_eq!(s(&j, "daemon_scan"), "failed", "{out}");
    assert_eq!(list_of(dict(&j, "last_unstable"), "reasons"), &[PyValue::Str("daemon_scan_failed".into())], "{out}");
}

/// D9(l)：legacy 專用中斷注入點（`support::LEGACY_CRASH_POINTS`，不屬凍結的 CRASH_POINTS 迴圈）。

#[test]
fn legacy_l_crash_points_are_separate_from_frozen_list() {
    for point in LEGACY_CRASH_POINTS {
        assert!(!CRASH_POINTS.contains(point), "{point} 不得加進凍結的 CRASH_POINTS");
    }
}

#[test]
fn legacy_l_crash_loop_recover_journal() {
    for point in LEGACY_CRASH_POINTS {
        let mut t = legacy_on_demand_update().with_legacy_linger(Some(std::time::Duration::from_secs(40))).with_legacy_crash_at(point);
        let cur0 = std::fs::read(t.root().current_file).unwrap();
        let (rc, _, _) = t.run_from_bundle(&["setup", "--on-demand"]);
        assert_eq!(rc, 137, "{point}");
        t.clear_crash();
        assert!(t.journal_json().is_some() && legacy_capture_path(&t).exists(), "{point}：中斷後 journal 與擷取檔保留");
        let stop_sent = methods(&t).iter().any(|m| m == "daemon.stop");
        assert_eq!(stop_sent, *point != "legacy_stop:after_capture", "{point}");
        if *point == "legacy_stop:after_stop_sent" {
            // stop 已送出但舊行程仍在收尾 → 不得還原或繼續。
            let pending = t.recover().expect("journal");
            assert_eq!(pending.reason.as_deref(), Some("legacy_stop_pending"), "{point}: {pending:?}");
            t.clock().advance(std::time::Duration::from_secs(60));
        }
        let recovered = t.recover().expect("journal");
        assert!(recovered.ok, "{point}: {recovered:?}");
        assert!(t.journal_json().is_none() && !legacy_capture_path(&t).exists(), "{point}");
        assert_eq!(std::fs::read(t.root().current_file).unwrap(), cur0, "{point}：current 回到升級前");
        assert_eq!(t.process().spawn_count(), 0, "{point}：recover 不得啟動任何 daemon");
        let stopped = *point != "legacy_stop:after_capture";
        assert_eq!(recovered.detail.get("legacy_daemon_stopped").cloned().unwrap_or(PyValue::Bool(false)), PyValue::Bool(stopped), "{point}: {recovered:?}");
        if !stopped {
            assert_eq!(methods(&t).iter().filter(|m| *m == "daemon.stop").count(), 0, "擷取後 stop 前中斷：舊 daemon 繼續服務");
        }
    }
}

/// S1-4baca8c-1：首次 pipx 升級（無 current-release.json）在 legacy 中斷點中斷後，`recover_journal` 必須以
/// 「不要求 bundle current」的 legacy 驗證收尾：擷取後 stop 前中斷 → 舊 daemon 繼續服務、journal 清除、不得回
/// `restore_verify_failed`；其餘中斷點 → 舊 daemon 已停、還原安裝但不重啟。
#[test]
fn legacy_l_first_install_crash_loop_recovers_without_current() {
    for point in LEGACY_CRASH_POINTS {
        let mut t = legacy_on_demand_install().with_legacy_linger(Some(std::time::Duration::from_secs(40))).with_legacy_crash_at(point);
        let (rc, _, _) = t.run_from_bundle(&["setup", "--on-demand"]);
        assert_eq!(rc, 137, "{point}");
        t.clear_crash();
        assert!(t.journal_json().is_some() && legacy_capture_path(&t).exists(), "{point}：中斷後 journal 與擷取檔保留");
        if *point == "legacy_stop:after_stop_sent" {
            let pending = t.recover().expect("journal");
            assert_eq!(pending.reason.as_deref(), Some("legacy_stop_pending"), "{point}: {pending:?}");
            t.clock().advance(std::time::Duration::from_secs(60));
        }
        let recovered = t.recover().expect("journal");
        assert!(recovered.ok, "{point}: {recovered:?}");
        assert_ne!(recovered.reason.as_deref(), Some("restore_verify_failed"), "{point}: {recovered:?}");
        assert!(t.journal_json().is_none() && !legacy_capture_path(&t).exists(), "{point}");
        assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none(), "{point}：首次安裝不得留下 current");
        assert_eq!(t.process().spawn_count(), 0, "{point}：recover 不得啟動任何 daemon");
        let stopped = *point != "legacy_stop:after_capture";
        assert_eq!(recovered.detail.get("legacy_daemon_stopped").cloned().unwrap_or(PyValue::Bool(false)), PyValue::Bool(stopped), "{point}: {recovered:?}");
        if !stopped {
            assert_eq!(methods(&t).iter().filter(|m| *m == "daemon.stop").count(), 0, "擷取後 stop 前中斷：舊 daemon 繼續服務");
        }
    }
}

/// S1-4baca8c-1 反例：首次安裝沒有 current、也沒有 legacy 擷取時，endpoint 上出現的 daemon 不得被當成已還原。
#[test]
fn legacy_l_first_install_recover_still_rejects_unknown_daemon_without_capture() {
    let mut t = legacy_on_demand_install().with_legacy_crash_at("legacy_stop:after_capture");
    assert_eq!(t.run_from_bundle(&["setup", "--on-demand"]).0, 137);
    t.clear_crash();
    // 擷取檔遺失（或被移除）→ journal 的 sha256 對不上，必須拒絕而非當成 legacy 已還原。
    std::fs::remove_file(legacy_capture_path(&t)).unwrap();
    let recovered = t.recover().expect("journal");
    assert!(!recovered.ok, "{recovered:?}");
    assert!(t.journal_json().is_some(), "拒絕時 journal 必須保留");
}

/// S1-4baca8c-2：跨模式升級（舊 on-demand socket X → 目標 systemd-user socket Y）在 `start_and_verify:started`
/// 中斷、新版 daemon 仍在 Y 持有 UART 時，`recover_journal` 必須以 journal 保存的目標模式與 endpoint 先停止 Y，
/// 確認釋放後才還原；不得只以舊 endpoint X 判定而啟動第二個 daemon 或回 `tty_holder_remains`。
#[test]
fn s1_4baca8c_2_cross_mode_crash_after_start_stops_target_instance_first() {
    let old = "/tmp/sw-od48-x/serialwrapd.sock";
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("on-demand", false, false)
        .with_config(&format!("supervision_mode: on-demand\nsocket_path: {old}\n"))
        .with_idle_daemon(old, 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_crash_at("start_and_verify:started");
    let target = t.default_socket();
    assert_ne!(t.isolated_endpoint(old), t.isolated_endpoint(&target));
    assert_eq!(t.run_from_bundle(&["setup", "--user"]).0, 137);
    let mut t = t;
    t.clear_crash();
    let journal = t.journal_json().expect("journal");
    assert_eq!(s(&journal, "step"), "start_and_verify");
    let target_ep = t.isolated_endpoint(&target);
    let before = t.rpc().request_count(&target_ep, "daemon.handoff_stop");
    // 還原後舊版 daemon 由 recover 以舊 endpoint X 重新啟動（下一次 spawn 後 X 才回應）。
    let old_ep = t.isolated_endpoint(old);
    t.rpc().revive_after_spawn(&old_ep, t.process().spawn_counter(), 4243);
    t.rpc().respond_after_relaunch(&old_ep, "health.ping", "{\"ok\":true,\"pid\":4243}");
    t.rpc().respond_after_relaunch(&old_ep, "health.status", "{\"ok\":true,\"pid\":4243,\"version\":\"0.4.0\",\"wal\":{\"healthy\":true}}");
    t.rpc().respond_after_relaunch(&old_ep, "session.list", "{\"ok\":true,\"sessions\":[]}");
    t.rpc().respond_after_relaunch(&old_ep, "alias.list", "{\"ok\":true,\"aliases\":[]}");
    t.rpc().respond_after_relaunch(&old_ep, "device.list", "{\"ok\":true,\"devices\":[]}");
    let recovered = t.recover().expect("journal");
    assert!(
        t.rpc().request_count(&target_ep, "daemon.handoff_stop") > before,
        "恢復必須先以目標 endpoint 停止新版 daemon：{recovered:?}"
    );
    assert_ne!(recovered.reason.as_deref(), Some("tty_holder_remains"), "{recovered:?}");
    assert!(recovered.ok, "{recovered:?}");
    assert!(t.journal_json().is_none());
    assert_eq!(sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version, "0.4.0");
    let spawned = t.process().spawns();
    let last = spawned.last().expect("舊版 daemon 由 recover 重新啟動");
    let socket_arg = last.0.iter().position(|arg| arg == "--socket").map(|index| last.0[index + 1].clone());
    assert_eq!(socket_arg.as_deref().map(|value| t.isolated_endpoint(value)), Some(old_ep), "{spawned:?}");
}

/// OD-48 OWNER-BATCH #3（rulings/s1.md 編排者裁決）：daemon 落在非 serialwrap 的 systemd service unit
/// → 停止前 fail-closed；父行程為一般 init／shell 也不得放行。
#[test]
fn legacy_d3_4_foreign_service_cgroup_fails_closed_before_stop() {
    for cgroup in [
        "0::/system.slice/my-wrapper.service\n",
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/sw-custom.service\n",
        "0::/system.slice/foo.service\n",
    ] {
        let t = legacy_on_demand_install();
        t.procs().set_cgroup(4242, cgroup);
        let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
        assert_eq!(rc, 2, "{cgroup}: {out}");
        let j = json(&out);
        assert_eq!(s(&j, "error_code"), "DEVICE_STILL_HELD", "{cgroup}: {out}");
        assert!(out.contains("external_supervisor"), "{cgroup}: {out}");
        assert!(methods(&t).iter().all(|m| m != "daemon.stop"), "{cgroup}：停止前就必須拒絕");
        assert!(sw_cli::install_layout::read_current(&t.root()).unwrap().is_none());
        assert_eq!(t.process().spawn_count(), 0);
    }
}

/// OD-48 OWNER-BATCH #3：system.slice／user.slice 的 scope 皆視為一般 session，不得拒絕。
#[test]
fn legacy_d3_4_session_scope_cgroup_is_not_external() {
    for cgroup in [
        "0::/system.slice/docker-0123abcd.scope\n",
        "0::/system.slice/init.scope\n",
        "0::/system.slice/boot-foo.scope\n",
        "0::/user.slice/user-1000.slice/session-3.scope\n",
        "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-tmux.slice/tmux-spawn-9.scope\n",
        "12:cpu,cpuacct:/\n1:name=systemd:/system.slice/docker-0123abcd.scope\n",
    ] {
        let t = legacy_on_demand_install();
        t.procs().set_cgroup(4242, cgroup);
        let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
        assert_eq!(rc, 0, "{cgroup}: {out}");
        assert_eq!(methods(&t).iter().filter(|m| *m == "daemon.stop").count(), 1, "{cgroup}: {out}");
    }
}

/// SPEC-GAP #5（rulings/s1.md 編排者裁決）：legacy stop 後切換失敗、還原本身也失敗 → revert_pending、journal 保留，
/// 報告逐項列出未還原項（entries／config／unit／enabled／current；已還原者不列）。
#[test]
fn legacy_spec_gap5_restore_failure_lists_unrestored_items() {
    let t = legacy_on_demand_update()
        .with_new_daemon_after_legacy("0.4.0")
        .with_spawn_exits(1)
        .with_fs_fault_replace_source_contains("current-release.restore.tmp");
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    let update = dict(&j, "update");
    assert!(b(update, "revert_pending"), "{out}");
    let error = dict(update, "revert_error");
    assert_eq!(
        error.get_key("unrestored"),
        Some(&list(vec![PyValue::Str("entries".into()), PyValue::Str("unit".into()), PyValue::Str("enabled".into()), PyValue::Str("current".into())])),
        "config 已還原、current 失敗後的 entries／unit／enabled 未還原：{out}"
    );
    assert_eq!(j.get_key("legacy_daemon_stopped"), Some(&PyValue::Bool(true)));
    assert_eq!(j.get_key("restored"), Some(&PyValue::Bool(false)), "{out}");
    assert!(t.journal_json().is_some(), "還原失敗時 journal 必須保留");
    assert_eq!(t.process().spawn_count(), 1, "還原失敗也不得重啟任何 daemon");
}

/// SPEC-GAP #5：recover_journal 在 legacy 停止後還原失敗時，同樣逐項列出未還原項。
#[test]
fn legacy_spec_gap5_recover_restore_failure_lists_unrestored_items() {
    let mut t = legacy_on_demand_update()
        .with_legacy_linger(Some(std::time::Duration::from_secs(1)))
        .with_legacy_crash_at("legacy_stop:after_stopped");
    assert_eq!(t.run_from_bundle(&["setup", "--on-demand"]).0, 137);
    t.clear_crash();
    let t = t.with_fs_fault_replace_source_contains("current-release.restore.tmp");
    let recovered = t.recover().expect("journal");
    assert!(!recovered.ok, "{recovered:?}");
    assert_eq!(recovered.reason.as_deref(), Some("restore_failed"), "{recovered:?}");
    assert_eq!(
        recovered.detail.get("unrestored"),
        Some(&list(vec![PyValue::Str("entries".into()), PyValue::Str("unit".into()), PyValue::Str("enabled".into()), PyValue::Str("current".into())])),
        "{recovered:?}"
    );
    assert!(t.journal_json().is_some());
}

/// S1-f3c66b4-2：跨模式中斷的第一次恢復停止目標 instance、取得目標 hold 後再次中斷
/// （`restore_supervisor_and_daemon:after_registration`），下一次恢復不得重用缺 drop-in 路徑的 hold 計畫；
/// 替身以 strict drop-in 模式對齊 `SystemdCtl::release_named`（缺路徑即拒絕撤銷）。
#[test]
fn s1_f3c66b4_2_recover_reinterrupted_after_target_hold_completes() {
    let old = "/tmp/sw-od48-x/serialwrapd.sock";
    let t = TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("on-demand", false, false)
        .with_config(&format!("supervision_mode: on-demand\nsocket_path: {old}\n"))
        .with_idle_daemon(old, 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_crash_at("start_and_verify:started");
    t.service().set_strict_dropin(true);
    assert_eq!(t.run_from_bundle(&["setup", "--user"]).0, 137);
    let mut t = t;
    t.clear_crash();
    let old_ep = t.isolated_endpoint(old);
    t.rpc().revive_after_spawn(&old_ep, t.process().spawn_counter(), 4243);
    t.rpc().respond_after_relaunch(&old_ep, "health.ping", "{\"ok\":true,\"pid\":4243}");
    t.rpc().respond_after_relaunch(&old_ep, "health.status", "{\"ok\":true,\"pid\":4243,\"version\":\"0.4.0\",\"wal\":{\"healthy\":true}}");
    t.rpc().respond_after_relaunch(&old_ep, "session.list", "{\"ok\":true,\"sessions\":[]}");
    t.rpc().respond_after_relaunch(&old_ep, "alias.list", "{\"ok\":true,\"aliases\":[]}");
    t.rpc().respond_after_relaunch(&old_ep, "device.list", "{\"ok\":true,\"devices\":[]}");
    // 第一次恢復：停止 Y、取得目標 hold 後於還原註冊後中斷。
    sw_cli::rollback::set_test_crash_point(Some("restore_supervisor_and_daemon:after_registration".into()));
    let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| t.recover()));
    sw_cli::rollback::set_test_crash_point(None);
    assert!(interrupted.is_err(), "第一次恢復必須在還原註冊後中斷");
    assert!(t.journal_json().is_some(), "中斷後 journal 必須保留");
    // 第二次恢復必須完成，且撤銷目標 hold 時帶 drop-in 路徑。
    let recovered = t.recover().expect("journal");
    assert_ne!(recovered.reason.as_deref(), Some("autostart_release_failed"), "{recovered:?}");
    assert!(recovered.ok, "{recovered:?}");
    assert!(t.journal_json().is_none());
    assert_eq!(t.service().hold_state_now(), HoldState::NotHeld);
}

#[test]
fn y1_legacy_stop_polls_immediately_with_five_ms_backoff() {
    let t = legacy_on_demand_install();
    let (rc, out, _) = t.run_from_bundle(&["setup", "--on-demand"]);
    assert_eq!(rc, 0, "{out}");
    let sleeps = t.clock().sleeps_s();
    assert_eq!(&sleeps[..4], &[0.005, 0.01, 0.02, 0.04], "Y1：舊版 daemon 結束等待也使用退避");
    assert!(t.clock().elapsed() >= std::time::Duration::from_secs(5), "Y6：原穩定窗口不得縮短");
}
