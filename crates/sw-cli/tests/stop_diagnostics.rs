//! issue 228：W1～W5 的假 proc 回歸；不接觸主機 daemon 或 UART。
mod support;

use std::ffi::OsString;
use std::fs;
use std::sync::Arc;
use support::*;
use sw_pal::proc_scan::PosixProcScan;
use sw_pal::service_ctl::ServiceResult;
use sw_proto::pyjson::{PyDict, PyValue};
use tempfile::TempDir;

const PID: u32 = 22801;

fn fixture(t: &TestEnv, state: &str, pending: &str) -> TempDir {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join(PID.to_string());
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("cmdline"),
        format!("serialwrapd\0--socket\0{}\0", t.default_socket()).as_bytes(),
    )
    .unwrap();
    fs::write(dir.join("comm"), "serialwrapd\n").unwrap();
    fs::write(
        dir.join("status"),
        format!(
            "Name:\tserialwrapd\nState:\t{state}\nSigPnd:\t{pending}\nShdPnd:\t0000000000000000\n"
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
    root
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

fn run(t: &TestEnv, root: &TempDir, args: &[&str]) -> (i32, PyDict, String) {
    let mut platform = t.platform();
    platform.procs = Arc::new(PosixProcScan::with_root(root.path()));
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
