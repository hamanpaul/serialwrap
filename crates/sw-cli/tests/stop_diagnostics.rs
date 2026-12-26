//! issue 228：W1～W5 的假 proc 回歸；不接觸主機 daemon 或 UART。
#![cfg(feature = "test-fakes")]
mod support;

use std::ffi::OsString;
use std::fs;
use std::sync::Arc;
use std::path::PathBuf;
use support::*;
use sw_pal::proc_scan::PosixProcScan;
use sw_pal::service_ctl::ServiceResult;
use sw_proto::pyjson::{PyDict, PyInt, PyValue};
use tempfile::TempDir;

const PID: u32 = 22801;
const UID: u32 = 999999;

struct ProcFixture {
    root: TempDir,
    uid: u32,
}

impl ProcFixture {
    fn path(&self) -> &std::path::Path { self.root.path() }
}

fn fixture(t: &TestEnv, state: &str, pending: &str) -> ProcFixture {
    fixture_with_uid(t, state, pending, UID)
}

fn fixture_with_uid(t: &TestEnv, state: &str, pending: &str, uid: u32) -> ProcFixture {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(PID.to_string());
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("cmdline"),
        format!("serialwrapd\0--socket\0{}\0", t.default_socket()).as_bytes(),
    )
    .unwrap();
    fs::write(dir.join("comm"), "serialwrapd\n").unwrap();
    fs::write(dir.join("cgroup"), user_cgroup(uid)).unwrap();
    fs::write(
        dir.join("status"),
        format!(
            "Name:\tserialwrapd\nUid:\t{uid} {uid} {uid} {uid}\nState:\t{state}\nSigPnd:\t{pending}\nShdPnd:\t0000000000000000\n"
        ),
    )
    .unwrap();
    fs::write(dir.join("wchan"), "usb_kill_urb\n").unwrap();
    // stat 的 state/start_ticks 僅供既有存活判定。
    fs::write(
        dir.join("stat"),
        format!(
            "{PID} (serialwrapd) {} 1 1 1 0 0 0 0 0 0 0 0 0 0 0 0 1 0 0 123 0\n",
            &state[..1]
        ),
    )
    .unwrap();
    ProcFixture { root, uid }
}

fn failed_stop(t: &TestEnv) {
    t.service().respond(ServiceResult {
        ok: false,
        mode: "systemd-user".into(),
        action: "stop".into(),
        rc: Some(1),
        stdout: Some(String::new()),
        stderr: Some("stop timed out".into()),
        error_code: Some("INTERNAL_ERROR"),
        hint: None,
        phase: None,
    });
}

fn run(t: &TestEnv, root: &ProcFixture, args: &[&str]) -> (i32, PyDict, String) {
    run_with_service(t, root, args, None)
}

fn run_with_service(t: &TestEnv, root: &ProcFixture, args: &[&str], service: Option<Arc<dyn ServiceCtl>>) -> (i32, PyDict, String) {
    let mut platform = t.platform();
    if let Some(service) = service { platform.service = service; }
    platform.procs = Arc::new(PosixProcScan::with_root_and_uid(root.path(), root.uid));
    let mut argv = vec![OsString::from("serialwrap")];
    argv.extend(args.iter().map(OsString::from));
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let rc = sw_cli::run(argv, &platform, &mut out, &mut err);
    let PyValue::Dict(doc) = json(&String::from_utf8(out).unwrap()) else {
        panic!("必須為 JSON")
    };
    (rc, doc, String::from_utf8(err).unwrap())
}

fn diagnostics(doc: &PyDict) -> &PyDict {
    let Some(PyValue::List(items)) = doc.get("stop_diagnostics") else {
        panic!("缺少 stop_diagnostics：{doc:?}")
    };
    let PyValue::Dict(d) = &items[0] else {
        panic!("診斷必須為物件")
    };
    d
}

#[test]
fn w1_service_and_routed_daemon_stop_report_d_state() {
    for args in [vec!["service", "stop"], vec!["daemon", "stop"]] {
        let t = TestEnv::posix().with_supervisor_state("systemd-user", true, true);
        let root = fixture(&t, "D (disk sleep)", "0000000000000100");
        failed_stop(&t);
        let (rc, doc, err) = run(&t, &root, &args);
        assert_eq!(rc, 2);
        let d = diagnostics(&doc);
        assert_eq!(d.get("state"), Some(&PyValue::Str("D".into())));
        assert_eq!(d.get("wchan"), Some(&PyValue::Str("usb_kill_urb".into())));
        assert_eq!(d.get("sigkill_sent"), Some(&PyValue::Bool(true)));
        assert!(err.contains("再送 SIGKILL 無效"));
        assert!(err.contains("docs/serialwrap-spec.md"));
    }
}

#[test]
fn w2_doctor_reports_kill_pending_d_separately_from_multi_open() {
    let t = TestEnv::posix();
    let root = fixture(&t, "D (disk sleep)", "0000000000000100");
    // exit_group 期間 cmdline 可能已清空，仍須以 comm 找到殘留的 Rust daemon。
    fs::write(root.path().join(PID.to_string()).join("cmdline"), b"").unwrap();
    let (_, doc, _) = run(&t, &root, &["doctor"]);
    let Some(PyValue::List(checks)) = doc.get("checks") else {
        panic!("缺 checks")
    };
    let check = checks
        .iter()
        .find_map(|c| match c {
            PyValue::Dict(c) if c.get("check") == Some(&PyValue::Str("single_daemon".into())) => {
                Some(c)
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(check.get("ok"), Some(&PyValue::Bool(false)));
    let text = format!("{check:?}");
    assert!(text.contains("再送 SIGKILL 無效"));
    assert!(!text.contains("偵測到多開"));
    assert_eq!(
        diagnostics(check).get("sigkill_sent"),
        Some(&PyValue::Bool(true))
    );
}

#[test]
fn w3_zombie_and_vanished_are_stopped_and_unreadable_is_unknown() {
    for state in ["Z (zombie)", "R (running)"] {
        let t = TestEnv::posix().with_supervisor_state("systemd-user", true, true);
        let root = fixture(&t, state, "0000000000000000");
        if state.starts_with('R') {
            fs::remove_file(root.path().join(PID.to_string()).join("status")).unwrap();
        }
        failed_stop(&t);
        let (_, doc, err) = run(&t, &root, &["service", "stop"]);
        assert_eq!(
            diagnostics(&doc).get("status"),
            Some(&PyValue::Str("stopped".into()))
        );
        assert!(!err.contains("再送 SIGKILL 無效"));
    }
    let t = TestEnv::posix().with_supervisor_state("systemd-user", true, true);
    let root = fixture(&t, "R (running)", "0000000000000000");
    let status = root.path().join(PID.to_string()).join("status");
    fs::remove_file(&status).unwrap();
    fs::create_dir(&status).unwrap();
    failed_stop(&t);
    let (_, doc, _) = run(&t, &root, &["service", "stop"]);
    assert_eq!(
        diagnostics(&doc).get("status"),
        Some(&PyValue::Str("unavailable".into()))
    );
    assert_eq!(diagnostics(&doc).get("state"), Some(&PyValue::Null));
}

#[test]
fn w4_diagnostics_preserve_stop_result_clock_and_actions() {
    let t = TestEnv::posix().with_supervisor_state("systemd-user", true, true);
    let root = fixture(&t, "R (running)", "0000000000000000");
    failed_stop(&t);
    let before = t.clock().elapsed();
    let (rc, doc, err) = run(&t, &root, &["service", "stop"]);
    assert_eq!(rc, 2);
    assert_eq!(
        doc.get("rc"),
        Some(&PyValue::Int(sw_proto::pyjson::PyInt::Small(1)))
    );
    assert_eq!(
        doc.get("error_code"),
        Some(&PyValue::Str("INTERNAL_ERROR".into()))
    );
    assert_eq!(before, t.clock().elapsed());
    let actions: Vec<_> = t.service().actions().into_iter().map(|a| a.1).collect();
    assert_eq!(actions, ["stop"]);
    assert_eq!(diagnostics(&doc).get("sigkill_sent"), Some(&PyValue::Null));
    assert!(!err.contains("再送 SIGKILL 無效"));
}

#[test]
fn w4_success_has_no_diagnostic_or_extra_stop() {
    let t = TestEnv::posix().with_supervisor_state("systemd-user", true, true);
    let root = fixture(&t, "R (running)", "0000000000000000");
    let (rc, doc, _) = run(&t, &root, &["service", "stop"]);
    assert_eq!(rc, 0);
    assert!(doc.get("stop_diagnostics").is_none());
}

#[test]
fn w5_recovery_documents_separate_stall_from_stuck_stop() {
    let readme = include_str!("../../../README.md");
    assert!(readme.contains("Stop diagnostics (issue 228)"));
    assert!(readme.contains("停止診斷（issue 228）"));
    for text in [
        readme,
        include_str!("../../../docs/serialwrap-spec.md"),
        include_str!("../../../sw_core/assets/skill/SKILL.md"),
        include_str!("../../../sw_core/assets/skill/SKILL_WINDOWS.md"),
    ] {
        assert!(text.contains("stop_diagnostics"));
        assert!(text.contains("wsl --shutdown"));
    }
}

#[test]
fn w3_missing_wchan_with_live_status_is_not_stopped() {
    let t = TestEnv::posix().with_supervisor_state("systemd-user", true, true);
    let root = fixture(&t, "R (running)", "0000000000000000");
    fs::remove_file(root.path().join(PID.to_string()).join("wchan")).unwrap();
    failed_stop(&t);
    let (_, doc, _) = run(&t, &root, &["service", "stop"]);
    let d = diagnostics(&doc);
    assert_eq!(d.get("status"), Some(&PyValue::Str("observed".into())));
    assert_eq!(d.get("state"), Some(&PyValue::Str("R".into())));
    assert_eq!(d.get("wchan"), Some(&PyValue::Null));
    assert_eq!(
        d.get("unavailable"),
        Some(&PyValue::Str("wchan_unreadable".into()))
    );
}

#[test]
fn w2_doctor_d_without_pending_kill_and_zombie_are_not_stuck() {
    for state in ["D (disk sleep)", "Z (zombie)"] {
        let t = TestEnv::posix();
        let root = fixture(&t, state, "0000000000000000");
        let (_, doc, _) = run(&t, &root, &["doctor"]);
        let text = format!("{doc:?}");
        assert!(!text.contains("再送 SIGKILL 無效"));
        assert!(!text.contains("stop_diagnostics"));
        assert!(!text.contains("偵測到多開"));
    }
}

#[test]
fn w3_failed_stop_with_unknown_pid_explicitly_degrades() {
    let t = TestEnv::posix().with_supervisor_state("systemd-user", true, true);
    let root = fixture(&t, "D (disk sleep)", "0000000000000100");
    failed_stop(&t);
    fs::remove_file(root.path().join(PID.to_string()).join("cmdline")).unwrap();
    let (rc, doc, err) = run(&t, &root, &["service", "stop"]);
    assert_eq!(rc, 2);
    let d = diagnostics(&doc);
    assert_eq!(d.get("pid"), Some(&PyValue::Null));
    assert_eq!(d.get("status"), Some(&PyValue::Str("unavailable".into())));
    assert!(err.contains("未知"));
    assert!(!err.contains("再送 SIGKILL 無效"));
}

#[test]
fn w4_failed_stop_does_not_add_systemctl_query_or_timeout() {
    // 使用真 PAL＋假命令執行器，避免 FakeServiceCtl 掩蓋 MainPID 額外的五秒等待。
    let mut t = TestEnv::posix()
        .with_supervisor_state("systemd-user", true, true)
        .with_command_raw(
            &["systemctl", "--user", "stop", "serialwrap"],
            1,
            b"",
            b"stop timed out\n",
        );
    t.use_real_service();
    let root = fixture(&t, "D (disk sleep)", "0000000000000100");
    let (rc, _, _) = run(&t, &root, &["service", "stop"]);
    assert_eq!(rc, 2);
    assert_eq!(
        t.calls(),
        vec![vec!["systemctl", "--user", "stop", "serialwrap"]]
    );
    assert_eq!(t.sysenv_timeouts(), vec![None]);
}


fn user_cgroup(uid: u32) -> String {
    format!("0::/user.slice/user-{uid}.slice/user@{uid}.service/app.slice/serialwrap.service\n")
}

#[test]
fn w1_w3_fake_proc_uid_is_independent_of_host() {
    // V053-26ae292-3：fixture 與讀取端共用身分，不採主機 UID 或平台預設。
    for uid in [0, 1000, UID, u32::MAX] {
        let t = TestEnv::posix().with_supervisor_state("systemd-user", true, true);
        let root = fixture_with_uid(&t, "D (disk sleep)", "0000000000000100", uid);
        failed_stop(&t);
        let (rc, doc, err) = run(&t, &root, &["service", "stop"]);
        assert_eq!(rc, 2);
        assert_eq!(diagnostics(&doc).get("pid"), Some(&PyValue::Int(PyInt::Small(PID.into()))), "UID={uid}");
        assert_eq!(diagnostics(&doc).get("state"), Some(&PyValue::Str("D".into())));
        assert!(err.contains("再送 SIGKILL 無效"));

        fs::write(root.path().join(PID.to_string()).join("cgroup"), user_cgroup(uid.wrapping_add(1))).unwrap();
        failed_stop(&t);
        let (rc, doc, err) = run(&t, &root, &["service", "stop"]);
        assert_eq!(rc, 2);
        assert_eq!(diagnostics(&doc).get("pid"), Some(&PyValue::Null));
        assert_eq!(diagnostics(&doc).get("status"), Some(&PyValue::Str("unavailable".into())));
        assert!(!err.contains("再送 SIGKILL 無效"));
    }
}

#[test]
fn w1_w4_system_unit_accepts_only_slice_ancestors() {
    // V053-26ae292-2：system manager 可在根或巢狀 slice，不能穿過別的 manager／service／scope。
    for hierarchy in ["0::", "1:name=systemd:"] {
        for (path, accepted) in [
            ("/serialwrap.service".to_string(), true),
            ("/system.slice/serialwrap.service".to_string(), true),
            ("/lab.slice/serialwrap.service".to_string(), true),
            ("/lab.slice/lab-uart.slice/serialwrap.service".to_string(), true),
            (user_cgroup(UID).trim().trim_start_matches("0::").to_string(), false),
            (user_cgroup(UID.wrapping_add(1)).trim().trim_start_matches("0::").to_string(), false),
            ("/lab.slice/other.service/serialwrap.service".to_string(), false),
            ("/lab.slice/other.scope/serialwrap.service".to_string(), false),
            ("/lab.slice/serialwrap.service/child.scope".to_string(), false),
            ("/lab.slice/other.service".to_string(), false),
        ] {
            let mut t = TestEnv::posix().with_supervisor_state("systemd-system", true, true)
                .with_command_raw(&["sudo", "systemctl", "stop", "serialwrap"], 1, b"", b"stop timed out\n");
            t.use_real_service();
            let root = fixture(&t, "D (disk sleep)", "0000000000000100");
            let dir = root.path().join(PID.to_string());
            fs::write(dir.join("cmdline"), b"serialwrapd\0").unwrap();
            fs::write(dir.join("cgroup"), format!("{hierarchy}{path}\n")).unwrap();
            let (rc, doc, err) = run(&t, &root, &["service", "stop", "--with-sudo"]);
            assert_eq!(rc, 2);
            let d = diagnostics(&doc);
            let expected_pid = if accepted { PyValue::Int(PyInt::Small(PID.into())) } else { PyValue::Null };
            assert_eq!(d.get("pid"), Some(&expected_pid), "{hierarchy}{path}");
            assert_eq!(d.get("state"), Some(&if accepted { PyValue::Str("D".into()) } else { PyValue::Null }));
            assert_eq!(err.contains("再送 SIGKILL 無效"), accepted);
            assert_eq!(t.calls(), vec![vec!["sudo", "systemctl", "stop", "serialwrap"]]);
            assert_eq!(t.sysenv_timeouts(), vec![None]);
        }
    }
}

#[test]
fn w1_w4_installed_unit_without_socket_still_has_diagnostics() {
    // V053-a6c3bf4-1：setup 的 ExecStart 只有執行檔，診斷須以 unit 辨識。
    for mode in ["systemd-user", "systemd-system"] {
        let mut t = TestEnv::posix().with_supervisor_state(mode, true, true);
        let argv: Vec<&str> = if mode == "systemd-user" {
            vec!["systemctl", "--user", "stop", "serialwrap"]
        } else {
            vec!["sudo", "systemctl", "stop", "serialwrap"]
        };
        t = t.with_command_raw(&argv, 1, b"", b"stop timed out\n");
        t.use_real_service();
        let root = fixture(&t, "D (disk sleep)", "0000000000000100");
        let dir = root.path().join(PID.to_string());
        fs::write(dir.join("cmdline"), format!("{}\0", t.home().join(".local/bin/serialwrapd").display())).unwrap();
        if mode == "systemd-system" {
            fs::write(dir.join("cgroup"), "0::/system.slice/serialwrap.service\n").unwrap();
        }
        let (rc, doc, err) = run(&t, &root, &["service", "stop", "--with-sudo"]);
        assert_eq!(rc, 2);
        assert_eq!(diagnostics(&doc).get("state"), Some(&PyValue::Str("D".into())));
        assert!(err.contains("再送 SIGKILL 無效"));
        assert_eq!(t.calls(), vec![argv]);
        assert_eq!(t.sysenv_timeouts(), vec![None]);
    }
}

#[test]
fn w1_unit_diagnostic_ignores_explicit_socket_of_other_daemon() {
    // V053-a6c3bf4-2：監管器停 A，即使 --socket 指 B 也只能診斷 A。
    let t = TestEnv::posix().with_supervisor_state("systemd-user", true, true);
    let root = fixture(&t, "D (disk sleep)", "0000000000000100");
    let b = PID + 1;
    let dir = root.path().join(b.to_string());
    fs::create_dir(&dir).unwrap();
    for file in ["status", "stat", "comm", "wchan"] {
        fs::copy(root.path().join(PID.to_string()).join(file), dir.join(file)).unwrap();
    }
    fs::write(dir.join("cmdline"), b"serialwrapd\0--socket\0/run/bench/b.sock\0").unwrap();
    fs::write(dir.join("cgroup"), "0::/user.slice/session-3.scope\n").unwrap();
    failed_stop(&t);
    let (rc, doc, _) = run(&t, &root, &["--socket", "/run/bench/b.sock", "service", "stop"]);
    assert_eq!(rc, 2);
    assert_eq!(diagnostics(&doc).get("pid"), Some(&PyValue::Int(PyInt::Small(PID.into()))));
    assert!(!format!("{doc:?}").contains(&b.to_string()));
}

#[test]
fn w3_unproven_unit_or_scope_degrades_without_socket_fallback() {
    for cgroup in [
        "0::/system.slice/serialwrap.service\n".to_string(),
        user_cgroup(UID.wrapping_add(1)),
        "0::/user.slice/serialwrap.service/child.scope\n".to_string(),
        "0::/unknown\n".to_string(),
        String::new(),
    ] {
        let t = TestEnv::posix().with_supervisor_state("systemd-user", true, true);
        let root = fixture(&t, "D (disk sleep)", "0000000000000100");
        fs::write(root.path().join(PID.to_string()).join("cgroup"), cgroup).unwrap();
        failed_stop(&t);
        let (_, doc, err) = run(&t, &root, &["service", "stop"]);
        assert_eq!(diagnostics(&doc).get("pid"), Some(&PyValue::Null));
        assert_eq!(diagnostics(&doc).get("status"), Some(&PyValue::Str("unavailable".into())));
        assert!(!err.contains("再送 SIGKILL 無效"));
    }
}

struct StopMutation {
    inner: Arc<dyn ServiceCtl>,
    stat: PathBuf,
    replacement: Option<String>,
}

// 僅在假停止事件中換掉 stat，不使用睡眠或真實 PID 競態。
impl ServiceCtl for StopMutation {
    fn action(&self, mode: &SupervisionMode, action: ServiceAction, sudo: bool) -> ServiceResult {
        if let Some(text) = &self.replacement {
            fs::write(&self.stat, text).unwrap();
        } else {
            fs::remove_file(&self.stat).unwrap();
            fs::create_dir(&self.stat).unwrap();
        }
        self.inner.action(mode, action, sudo)
    }
    fn supported_modes(&self) -> Vec<SupervisionMode> { self.inner.supported_modes() }
    fn action_named(&self, mode: &SupervisionMode, name: &str, action: ServiceAction, sudo: bool) -> ServiceResult { self.inner.action_named(mode, name, action, sudo) }
    fn install(&self, def: &SupervisorDefinition, sudo: bool) -> Vec<CmdRecord> { self.inner.install(def, sudo) }
    fn install_plan(&self, def: &SupervisorDefinition) -> Vec<Vec<String>> { self.inner.install_plan(def) }
    fn uninstall(&self, mode: &SupervisionMode, sudo: bool) -> Vec<CmdRecord> { self.inner.uninstall(mode, sudo) }
    fn uninstall_named(&self, mode: &SupervisionMode, name: &str, sudo: bool) -> Vec<CmdRecord> { self.inner.uninstall_named(mode, name, sudo) }
    fn set_enabled(&self, mode: &SupervisionMode, enabled: bool, sudo: bool) -> Vec<CmdRecord> { self.inner.set_enabled(mode, enabled, sudo) }
    fn query(&self, mode: &SupervisionMode) -> TaskQuery { self.inner.query(mode) }
    fn query_named(&self, mode: &SupervisionMode, name: &str) -> TaskQuery { self.inner.query_named(mode, name) }
    fn hard_stop(&self, mode: &SupervisionMode, sudo: bool) -> ServiceResult { self.inner.hard_stop(mode, sudo) }
    fn hold_autostart(&self, mode: &SupervisionMode, sudo: bool) -> Result<AutostartHoldRecord, ServiceResult> { self.inner.hold_autostart(mode, sudo) }
    fn release_autostart(&self, hold: &AutostartHoldRecord, enabled: Option<bool>, sudo: bool) -> Result<Vec<CmdRecord>, ServiceResult> { self.inner.release_autostart(hold, enabled, sudo) }
    fn autostart_hold_state(&self, mode: &SupervisionMode) -> HoldState { self.inner.autostart_hold_state(mode) }
    fn hold_autostart_named(&self, mode: &SupervisionMode, name: &str, sudo: bool) -> Result<AutostartHoldRecord, ServiceResult> { self.inner.hold_autostart_named(mode, name, sudo) }
}

#[test]
fn w1_w3_reused_pid_is_stopped_and_unverifiable_identity_is_unknown() {
    // V053-a6c3bf4-3：停止前 123、停止後 456；不得讀新行程的 D 狀態。
    for replacement in [Some("456"), None] {
        let t = TestEnv::posix().with_supervisor_state("systemd-user", true, true);
        let root = fixture(&t, "D (disk sleep)", "0000000000000100");
        let stat = root.path().join(PID.to_string()).join("stat");
        let text = fs::read_to_string(&stat).unwrap();
        let service = Arc::new(StopMutation {
            inner: t.service().clone(),
            stat,
            replacement: replacement.map(|ticks| text.replace("123", ticks)),
        });
        failed_stop(&t);
        let (rc, doc, err) = run_with_service(&t, &root, &["service", "stop"], Some(service));
        assert_eq!(rc, 2);
        let expected = if replacement.is_some() { "stopped" } else { "unavailable" };
        assert_eq!(diagnostics(&doc).get("status"), Some(&PyValue::Str(expected.into())));
        assert_eq!(diagnostics(&doc).get("state"), Some(&PyValue::Null));
        assert!(!err.contains("再送 SIGKILL 無效"));
    }
}
