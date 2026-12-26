//! `service_ctl`（`windows_service`、`systemd`、`windows_task`、`CompositeServiceCtl`）的失敗還原、
//! 權限檢查與錯誤回報補測。
#![cfg(feature = "test-fakes")]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use sw_pal::fakes::{real_fs, FakeClock, FakeSysEnv, FaultFs};
use sw_pal::service_ctl::{
    render_task_xml, split_windows_cmdline, AutostartHoldKind, AutostartHoldRecord,
    CompositeServiceCtl, EnabledQuery, HoldState, ServiceAction, ServiceCtl, SupervisionMode,
    SupervisorDefinition, SystemdCtl, TaskQuery, TaskXmlSpec, WindowsServiceCtl, WindowsTaskCtl,
};
use sw_pal::traits::{FsOps, FsRead, LinkKind, PalError, PalErrorKind, PalResult};

fn def_for(mode: SupervisionMode, name: &str, register_held: bool) -> SupervisorDefinition {
    SupervisorDefinition {
        mode,
        name: name.to_string(),
        exec: vec![r"C:\sw\serialwrapd.exe".into(), "--socket".into(), "tcp://127.0.0.1:48700".into()],
        working_dir: Some(PathBuf::from(r"C:\sw")),
        run_user: None,
        env: Vec::new(),
        definition_path: None,
        register_held,
    }
}

fn ps_query_argv(name: &str) -> Vec<String> {
    let escaped = name.replace('\'', "''");
    vec![
        "powershell.exe".into(),
        "-NoProfile".into(),
        "-NonInteractive".into(),
        "-Command".into(),
        format!(
            "try {{ (Get-ScheduledTask -TaskName '{escaped}' -ErrorAction Stop).State.ToString() }} catch {{ if ($_.CategoryInfo.Category -eq 'ObjectNotFound') {{ 'NotFound' }} else {{ exit 3 }} }}"
        ),
    ]
}

fn ps_refs(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

/// 攔截指定路徑的 `read`，回傳非 NotFound 的權限錯誤（供 systemd hold 讀取失敗測試）。
struct FailReadFs {
    inner: Arc<FaultFs>,
    fail_path: PathBuf,
}

impl FsRead for FailReadFs {
    fn read(&self, p: &Path) -> PalResult<Vec<u8>> {
        if p == self.fail_path {
            return Err(PalError::new(
                PalErrorKind::PermissionDenied,
                Some(13),
                None,
                "Permission denied",
                "[Errno 13] Permission denied",
            ));
        }
        self.inner.read(p)
    }
    fn exists(&self, p: &Path) -> bool { self.inner.exists(p) }
    fn is_dir(&self, p: &Path) -> bool { self.inner.is_dir(p) }
    fn is_file(&self, p: &Path) -> bool { self.inner.is_file(p) }
    fn list_dir(&self, p: &Path) -> PalResult<Vec<String>> { self.inner.list_dir(p) }
}

impl FsOps for FailReadFs {
    fn atomic_write(&self, p: &Path, d: &[u8], m: Option<u32>) -> PalResult<()> { self.inner.atomic_write(p, d, m) }
    fn write_file(&self, p: &Path, d: &[u8]) -> PalResult<()> { self.inner.write_file(p, d) }
    fn mkdirs(&self, p: &Path) -> PalResult<()> { self.inner.mkdirs(p) }
    fn replace(&self, a: &Path, b: &Path) -> PalResult<()> { self.inner.replace(a, b) }
    fn remove_file(&self, p: &Path) -> PalResult<()> { self.inner.remove_file(p) }
    fn remove_dir(&self, p: &Path) -> PalResult<()> { self.inner.remove_dir(p) }
    fn copy_preserving(&self, a: &Path, b: &Path) -> PalResult<()> { self.inner.copy_preserving(a, b) }
    fn sync_file(&self, p: &Path) -> PalResult<()> { self.inner.sync_file(p) }
    fn copy_tree(&self, a: &Path, b: &Path) -> PalResult<()> { self.inner.copy_tree(a, b) }
    fn remove_tree(&self, p: &Path) -> PalResult<()> { self.inner.remove_tree(p) }
    fn read_link(&self, p: &Path) -> PalResult<Option<PathBuf>> { self.inner.read_link(p) }
    fn set_mode(&self, p: &Path, m: u32) -> PalResult<()> { self.inner.set_mode(p, m) }
    fn sync_dir(&self, p: &Path) -> PalResult<()> { self.inner.sync_dir(p) }
    fn symlink_file(&self, a: &Path, b: &Path) -> PalResult<()> { self.inner.symlink_file(a, b) }
    fn symlink_or_copy_dir(&self, a: &Path, b: &Path) -> PalResult<LinkKind> { self.inner.symlink_or_copy_dir(a, b) }
    fn file_lock_exclusive(&self, p: &Path, b: bool) -> PalResult<sw_pal::traits::FileLockGuard> { self.inner.file_lock_exclusive(p, b) }
}

// ===========================================================================
// WindowsServiceCtl（sc.exe）
// ===========================================================================

#[test]
fn windows_service_actions_queries_and_install_plans() {
    let env = FakeSysEnv::builder()
        .command(&["sc.exe", "start", "serialwrap"], 0, "START_PENDING\n", "")
        .command_err(&["sc.exe", "query", "errsvc"], PalErrorKind::NotFound, "sc.exe missing")
        .command(&["sc.exe", "query", "missing"], 1060, "", "not found")
        .command(&["sc.exe", "query", "rc5"], 5, "", "access denied")
        .command(&["sc.exe", "query", "stopped"], 0, "        STATE              : 1  STOPPED\n", "")
        .command(&["sc.exe", "query", "running"], 0, "        STATE              : 4  RUNNING\n", "")
        .command(&["sc.exe", "query", "nostate"], 0, "SERVICE_NAME: nostate\n", "")
        .command(&["sc.exe", "stop", "serialwrap"], 0, "STOP_PENDING\n", "")
        .command(&["sc.exe", "delete", "serialwrap"], 0, "DeleteService SUCCESS\n", "")
        .command(&["sc.exe", "config", "serialwrap", "start=", "auto"], 0, "OK", "")
        .command(&["sc.exe", "config", "serialwrap", "start=", "disabled"], 0, "OK", "")
        .build();
    let ctl = WindowsServiceCtl::new(env.clone(), FakeClock::new());

    assert_eq!(
        ctl.supported_modes(),
        vec![SupervisionMode::OnDemand, SupervisionMode::WindowsService]
    );

    // 不支援模式與 Windows stop/restart 封鎖、Start 無 sudo → NEEDS_SUDO。
    let r = ctl.action(&SupervisionMode::SystemdUser, ServiceAction::Status, false);
    assert_eq!(r.error_code, Some("NO_SYSTEMD"));
    let r = ctl.action(&SupervisionMode::WindowsService, ServiceAction::Stop, true);
    assert_eq!(r.error_code, Some("INTERNAL_ERROR"));
    let r = ctl.action(&SupervisionMode::WindowsService, ServiceAction::Restart, true);
    assert_eq!(r.error_code, Some("INTERNAL_ERROR"));
    let r = ctl.action(&SupervisionMode::WindowsService, ServiceAction::Start, false);
    assert_eq!(r.error_code, Some("NEEDS_SUDO"));
    let r = ctl.action(&SupervisionMode::WindowsService, ServiceAction::Start, true);
    assert!(r.ok && r.rc == Some(0));
    let r = ctl.action_named(&SupervisionMode::WindowsService, "errsvc", ServiceAction::Status, false);
    assert!(!r.ok && r.error_code == Some("INTERNAL_ERROR"));
    assert_eq!(r.stderr.as_deref(), Some("sc.exe missing"));

    // install 固定回空；install_plan 檢查不支援模式、空 exec、register_held=false/true。
    let d_wrong = def_for(SupervisionMode::WindowsTask, "serialwrap", false);
    assert!(ctl.install(&d_wrong, true).is_empty());
    assert!(ctl.install_plan(&d_wrong).is_empty());
    let mut d_empty = def_for(SupervisionMode::WindowsService, "serialwrap", false);
    d_empty.exec.clear();
    assert!(ctl.install_plan(&d_empty).is_empty());
    let plan_active = ctl.install_plan(&def_for(SupervisionMode::WindowsService, "serialwrap", false));
    assert_eq!(plan_active.len(), 3);
    assert_eq!(plan_active[2], vec!["sc.exe", "start", "serialwrap"]);
    let plan_held = ctl.install_plan(&def_for(SupervisionMode::WindowsService, "serialwrap", true));
    assert_eq!(plan_held.len(), 2);
    assert!(plan_held[0].iter().any(|a| a == "disabled"));

    // uninstall / set_enabled 在不支援模式回空，在 WindowsService 呼叫 sc.exe。
    assert!(ctl.uninstall(&SupervisionMode::SystemdUser, true).is_empty());
    assert_eq!(ctl.uninstall(&SupervisionMode::WindowsService, true)[0].rc, 0);
    assert!(ctl.set_enabled(&SupervisionMode::SystemdUser, true, true).is_empty());
    assert_eq!(ctl.set_enabled(&SupervisionMode::WindowsService, true, true)[0].rc, 0);
    assert_eq!(ctl.set_enabled(&SupervisionMode::WindowsService, false, true)[0].rc, 0);

    // query_named 各狀態與錯誤分支。
    assert!(matches!(ctl.query(&SupervisionMode::OnDemand), TaskQuery::QueryFailed(_)));
    assert!(matches!(ctl.query_named(&SupervisionMode::WindowsService, "errsvc"), TaskQuery::QueryFailed(_)));
    assert_eq!(ctl.query_named(&SupervisionMode::WindowsService, "missing"), TaskQuery::NotFound);
    assert!(matches!(ctl.query_named(&SupervisionMode::WindowsService, "rc5"), TaskQuery::QueryFailed(m) if m.contains("rc=5")));
    assert_eq!(ctl.query_named(&SupervisionMode::WindowsService, "stopped"), TaskQuery::NotRunning("STOPPED".into()));
    assert_eq!(ctl.query_named(&SupervisionMode::WindowsService, "running"), TaskQuery::Running);
    assert!(matches!(ctl.query_named(&SupervisionMode::WindowsService, "nostate"), TaskQuery::QueryFailed(m) if m.contains("STATE")));

    // hard_stop：不支援模式、無 sudo、有 sudo。
    assert_eq!(ctl.hard_stop(&SupervisionMode::OnDemand, true).error_code, Some("NO_SYSTEMD"));
    assert_eq!(ctl.hard_stop(&SupervisionMode::WindowsService, false).error_code, Some("NEEDS_SUDO"));
    let stop_ok = ctl.hard_stop(&SupervisionMode::WindowsService, true);
    assert!(stop_ok.ok && stop_ok.rc == Some(0));
}

#[test]
fn windows_service_hold_rollback_release_and_state_queries() {
    let qc_auto = "SERVICE_NAME: serialwrap\n        START_TYPE         : 2   AUTO_START\n";
    let qc_demand = "SERVICE_NAME: serialwrap\n        START_TYPE         : 3   DEMAND_START\n";
    let qc_disabled = "SERVICE_NAME: serialwrap\n        START_TYPE         : 4   DISABLED\n";

    // 1) OnDemand / 不支援模式 / 無 sudo admin_error。
    let ctl_basic = WindowsServiceCtl::new(FakeSysEnv::builder().build(), FakeClock::new());
    let rec = ctl_basic.hold_autostart(&SupervisionMode::OnDemand, false).unwrap();
    assert_eq!(rec.kind, AutostartHoldKind::NoSupervisor);
    assert!(ctl_basic.release_autostart(&rec, Some(true), false).unwrap().is_empty());
    assert_eq!(
        ctl_basic.hold_autostart(&SupervisionMode::SystemdUser, true).unwrap_err().error_code,
        Some("NO_SYSTEMD")
    );
    let err = ctl_basic.hold_autostart(&SupervisionMode::WindowsService, false).unwrap_err();
    assert_eq!(err.error_code, Some("NEEDS_SUDO"));
    assert_eq!(err.phase, Some("autostart_hold"));
    assert!(err.hint.as_deref().unwrap().contains("start= disabled"));

    // 2) read_start_type 各種失敗：spawn 失敗、1060 NotFound、非 0 rc、缺 START_TYPE。
    for (builder, expected) in [
        (
            FakeSysEnv::builder().command_err(&["sc.exe", "qc", "serialwrap"], PalErrorKind::Io, "exec fail"),
            "exec fail",
        ),
        (
            FakeSysEnv::builder().command(&["sc.exe", "qc", "serialwrap"], 1060, "", "missing"),
            "rc=1060",
        ),
        (
            FakeSysEnv::builder().command(&["sc.exe", "qc", "serialwrap"], 5, "", "denied"),
            "rc=5",
        ),
        (
            FakeSysEnv::builder().command(&["sc.exe", "qc", "serialwrap"], 0, "NO_COLON_LINE\nTYPE: 10\n", ""),
            "START_TYPE",
        ),
    ] {
        let ctl = WindowsServiceCtl::new(builder.build(), FakeClock::new());
        let err = ctl.hold_autostart(&SupervisionMode::WindowsService, true).unwrap_err();
        assert_eq!(err.error_code, Some("INTERNAL_ERROR"));
        assert!(err.hint.as_deref().unwrap().contains(expected), "hint={:?}", err.hint);
    }

    // 3) config disabled 失敗 → rollback（auto 亦失敗 → append_rollback 附加還原失敗）。
    let env_cfg_fail = FakeSysEnv::builder()
        .command(&["sc.exe", "qc", "serialwrap"], 0, qc_auto, "")
        .command_err(&["sc.exe", "config", "serialwrap", "start=", "disabled"], PalErrorKind::Io, "cfg spawn fail")
        .command(&["sc.exe", "config", "serialwrap", "start=", "auto"], 5, "", "rollback denied")
        .build();
    let ctl = WindowsServiceCtl::new(env_cfg_fail, FakeClock::new());
    let err = ctl.hold_autostart(&SupervisionMode::WindowsService, true).unwrap_err();
    assert!(err.hint.as_deref().unwrap().contains("cfg spawn fail"));
    assert!(err.hint.as_deref().unwrap().contains("還原失敗"));
    assert!(err.hint.as_deref().unwrap().contains("rollback denied"));

    // 4) verify qc 失敗 → rollback；verify START_TYPE 仍為 2 → rollback；prior_enabled=false 時不呼 auto。
    let env_verify_err = FakeSysEnv::builder()
        .command_seq(&["sc.exe", "qc", "serialwrap"], &[(0, qc_auto, ""), (5, "", "qc2 denied")])
        .command(&["sc.exe", "config", "serialwrap", "start=", "disabled"], 0, "OK", "")
        .command(&["sc.exe", "config", "serialwrap", "start=", "auto"], 0, "OK", "")
        .build();
    let err = WindowsServiceCtl::new(env_verify_err.clone(), FakeClock::new())
        .hold_autostart(&SupervisionMode::WindowsService, true)
        .unwrap_err();
    assert!(err.hint.as_deref().unwrap().contains("qc2 denied"));
    assert!(env_verify_err.calls().iter().any(|c| c == &["sc.exe", "config", "serialwrap", "start=", "auto"]));

    let env_verify_mismatch = FakeSysEnv::builder()
        .command_seq(&["sc.exe", "qc", "serialwrap"], &[(0, qc_demand, ""), (0, qc_demand, "")])
        .command(&["sc.exe", "config", "serialwrap", "start=", "disabled"], 0, "OK", "")
        .build();
    let err = WindowsServiceCtl::new(env_verify_mismatch.clone(), FakeClock::new())
        .hold_autostart(&SupervisionMode::WindowsService, true)
        .unwrap_err();
    assert!(err.hint.as_deref().unwrap().contains("服務停用驗證不符"));
    assert!(!env_verify_mismatch.calls().iter().any(|c| c == &["sc.exe", "config", "serialwrap", "start=", "auto"]));

    // 5) hold 成功 → release 各種邊界（錯 kind/mode、restore_enabled=false、缺 sudo、config auto 失敗、verify 不符、成功）。
    let env_ok = FakeSysEnv::builder()
        .command_seq(&["sc.exe", "qc", "serialwrap"], &[(0, qc_auto, ""), (0, qc_disabled, ""), (0, qc_disabled, ""), (0, qc_auto, "")])
        .command(&["sc.exe", "config", "serialwrap", "start=", "disabled"], 0, "OK", "")
        .command(&["sc.exe", "config", "serialwrap", "start=", "auto"], 0, "OK", "")
        .build();
    let ctl_ok = WindowsServiceCtl::new(env_ok, FakeClock::new());
    let hold = ctl_ok.hold_autostart_named(&SupervisionMode::WindowsService, "serialwrap", true).unwrap();
    assert_eq!(hold.kind, AutostartHoldKind::ServiceDisabled);
    assert_eq!(hold.prior_enabled, Some(true));

    let bad_hold = AutostartHoldRecord {
        mode: SupervisionMode::SystemdUser,
        kind: AutostartHoldKind::SystemdDropIn,
        name: Some("serialwrap".into()),
        dropin_path: None,
        prior_enabled: Some(true),
        prior_restart: None,
        ran: Vec::new(),
    };
    assert_eq!(ctl_ok.release_autostart(&bad_hold, Some(true), true).unwrap_err().error_code, Some("INTERNAL_ERROR"));
    assert!(ctl_ok.release_autostart(&hold, Some(false), false).unwrap().is_empty());
    let err_sudo = ctl_ok.release_autostart(&hold, Some(true), false).unwrap_err();
    assert_eq!(err_sudo.error_code, Some("NEEDS_SUDO"));
    assert!(err_sudo.hint.as_deref().unwrap().contains("start= auto"));
    // 第三次 qc 回 disabled → 還原驗證不符。
    let err_rel_mismatch = ctl_ok.release_autostart(&hold, Some(true), true).unwrap_err();
    assert!(err_rel_mismatch.hint.as_deref().unwrap().contains("自動啟動還原驗證不符"));
    // 第四次 qc 回 auto → 成功。
    let ran = ctl_ok.release_autostart(&hold, Some(true), true).unwrap();
    assert_eq!(ran.len(), 2);

    // 6) autostart_hold_state 全部結果。
    let env_state = FakeSysEnv::builder()
        .command_seq(
            &["sc.exe", "qc", "serialwrap"],
            &[
                (0, qc_disabled, ""),
                (0, qc_auto, ""),
                (0, "NO_FIELD\n", ""),
                (1060, "", "missing"),
                (5, "", "denied"),
            ],
        )
        .build();
    let ctl_state = WindowsServiceCtl::new(env_state, FakeClock::new());
    assert_eq!(ctl_state.autostart_hold_state(&SupervisionMode::OnDemand), HoldState::NotHeld);
    assert!(matches!(ctl_state.autostart_hold_state(&SupervisionMode::WindowsTask), HoldState::QueryFailed(_)));
    assert_eq!(ctl_state.autostart_hold_state(&SupervisionMode::WindowsService), HoldState::Held);
    assert_eq!(ctl_state.autostart_hold_state(&SupervisionMode::WindowsService), HoldState::NotHeld);
    assert!(matches!(ctl_state.autostart_hold_state(&SupervisionMode::WindowsService), HoldState::QueryFailed(m) if m.contains("START_TYPE")));
    assert_eq!(ctl_state.autostart_hold_state(&SupervisionMode::WindowsService), HoldState::NotHeld);
    assert!(matches!(ctl_state.autostart_hold_state(&SupervisionMode::WindowsService), HoldState::QueryFailed(m) if m.contains("rc=5")));
}

// ===========================================================================
// SystemdCtl（systemd-user / systemd-system）
// ===========================================================================

#[test]
fn systemd_ctl_install_query_enabled_main_pid_and_hold_rollback_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let fs = FaultFs::wrap(real_fs());
    let home = tmp.path().join("op");
    std::fs::create_dir_all(&home).unwrap();

    // 1) supported_modes / install / install_plan / uninstall / set_enabled / query / hard_stop / query_enabled / main_pid。
    let env = FakeSysEnv::builder()
        .home(&home)
        .command(&["systemctl", "--user", "daemon-reload"], 0, "", "")
        .command(&["systemctl", "--user", "enable", "serialwrap"], 0, "", "")
        .command(&["systemctl", "--user", "start", "serialwrap"], 0, "", "")
        .command(&["systemctl", "--user", "disable", "serialwrap"], 0, "", "")
        .command(&["systemctl", "--user", "stop", "serialwrap"], 0, "", "")
        .command_err(&["systemctl", "--user", "is-active", "errunit"], PalErrorKind::Io, "spawn err")
        .command(&["systemctl", "--user", "is-active", "unknown"], 3, "weird-state\n", "bad")
        .command(&["systemctl", "--user", "is-enabled", "serialwrap"], 1, "disabled\n", "")
        .command_seq(
            &["systemctl", "--user", "show", "serialwrap", "-p", "MainPID", "--value"],
            &[(0, "4321\n", ""), (1, "", "bus error")],
        )
        .build();
    let ctl = SystemdCtl::new(env.clone(), fs.clone(), FakeClock::new());
    assert_eq!(
        ctl.supported_modes(),
        vec![
            SupervisionMode::OnDemand,
            SupervisionMode::SystemdUser,
            SupervisionMode::SystemdSystem,
        ]
    );
    assert!(ctl.install(&def_for(SupervisionMode::OnDemand, "serialwrap", false), false).is_empty());
    assert!(ctl.install(&def_for(SupervisionMode::SystemdSystem, "serialwrap", false), false).is_empty());
    assert_eq!(ctl.install(&def_for(SupervisionMode::SystemdUser, "serialwrap", false), false).len(), 3);
    assert_eq!(ctl.install(&def_for(SupervisionMode::SystemdUser, "serialwrap", true), false).len(), 1);
    assert!(ctl.install_plan(&def_for(SupervisionMode::SystemdUser, "serialwrap", false)).is_empty());
    assert_eq!(ctl.install_plan(&def_for(SupervisionMode::SystemdSystem, "serialwrap", false)).len(), 3);
    assert_eq!(ctl.install_plan(&def_for(SupervisionMode::SystemdSystem, "serialwrap", true)).len(), 1);
    assert!(ctl.uninstall(&SupervisionMode::SystemdSystem, false).is_empty());
    assert!(ctl.uninstall(&SupervisionMode::WindowsTask, true).is_empty());
    assert!(ctl.set_enabled(&SupervisionMode::SystemdSystem, true, false).is_empty());
    assert!(ctl.set_enabled(&SupervisionMode::WindowsTask, true, true).is_empty());
    assert_eq!(ctl.set_enabled(&SupervisionMode::SystemdUser, true, false)[0].rc, 0);

    assert!(matches!(ctl.query(&SupervisionMode::WindowsTask), TaskQuery::QueryFailed(_)));
    assert!(matches!(ctl.query_named(&SupervisionMode::SystemdUser, "errunit"), TaskQuery::QueryFailed(m) if m.contains("spawn err")));
    assert!(matches!(ctl.query_named(&SupervisionMode::SystemdUser, "unknown"), TaskQuery::QueryFailed(m) if m.contains("rc=3")));
    assert!(ctl.hard_stop(&SupervisionMode::SystemdUser, false).ok);

    assert_eq!(ctl.query_enabled(&SupervisionMode::OnDemand), EnabledQuery::NotSupported);
    assert_eq!(ctl.query_enabled(&SupervisionMode::SystemdUser), EnabledQuery::Known(Some(false)));
    assert_eq!(ctl.main_pid(&SupervisionMode::OnDemand), Ok(None));
    assert_eq!(ctl.main_pid(&SupervisionMode::SystemdUser), Ok(Some(4321)));
    assert!(ctl.main_pid(&SupervisionMode::SystemdUser).unwrap_err().contains("bus error"));

    // query_enabled 與 main_pid spawn 失敗。
    let env_spawn_err = FakeSysEnv::builder()
        .command_err(&["systemctl", "--user", "is-enabled", "serialwrap"], PalErrorKind::Io, "no systemctl")
        .command_err(&["systemctl", "--user", "show", "serialwrap", "-p", "MainPID", "--value"], PalErrorKind::Io, "no systemctl")
        .build();
    let ctl_err = SystemdCtl::new(env_spawn_err, fs.clone(), FakeClock::new());
    assert!(matches!(ctl_err.query_enabled(&SupervisionMode::SystemdUser), EnabledQuery::Failed(m) if m.contains("no systemctl")));
    assert!(ctl_err.main_pid(&SupervisionMode::SystemdUser).unwrap_err().contains("no systemctl"));

    // 2) hold_named 與 autostart_hold_state 權限／路徑／錯誤分支。
    let env_no_home = FakeSysEnv::builder().build();
    let ctl_no_home = SystemdCtl::new(env_no_home, fs.clone(), FakeClock::new());
    assert!(matches!(ctl_no_home.autostart_hold_state(&SupervisionMode::WindowsTask), HoldState::QueryFailed(_)));
    assert_eq!(ctl_no_home.autostart_hold_state(&SupervisionMode::OnDemand), HoldState::NotHeld);
    assert!(matches!(ctl_no_home.hold_autostart(&SupervisionMode::SystemdUser, false), Err(e) if e.error_code == Some("INTERNAL_ERROR")));
    assert!(matches!(ctl_no_home.hold_autostart(&SupervisionMode::WindowsTask, false), Err(e) if e.error_code == Some("NO_SYSTEMD")));
    assert_eq!(
        ctl_no_home.hold_autostart(&SupervisionMode::SystemdSystem, false).unwrap_err().error_code,
        Some("NEEDS_SUDO")
    );

    // 讀取既有 hold drop-in 發生非 NotFound 錯誤。
    let dropin = home.join(".config/systemd/user/serialwrap.service.d/90-serialwrap-update-hold.conf");
    let fail_read = Arc::new(FailReadFs {
        inner: FaultFs::wrap(real_fs()),
        fail_path: dropin.clone(),
    });
    let ctl_fail_read = SystemdCtl::new(FakeSysEnv::builder().home(&home).build(), fail_read, FakeClock::new());
    assert!(matches!(ctl_fail_read.autostart_hold_state(&SupervisionMode::SystemdUser), HoldState::QueryFailed(m) if m.contains("Permission denied")));
    let err = ctl_fail_read.hold_autostart(&SupervisionMode::SystemdUser, false).unwrap_err();
    assert!(err.hint.as_deref().unwrap().contains("讀取既有 hold drop-in 失敗"));

    // is-enabled spawn 失敗；run_recorded spawn 失敗；mkdirs / atomic_write 失敗。
    let env_is_en_err = FakeSysEnv::builder()
        .home(&home)
        .command(&["systemctl", "--user", "show", "serialwrap", "-p", "Restart", "--value"], 0, "\n", "")
        .command_err(&["systemctl", "--user", "is-enabled", "serialwrap"], PalErrorKind::Io, "is-enabled fail")
        .build();
    let err = SystemdCtl::new(env_is_en_err, fs.clone(), FakeClock::new())
        .hold_autostart(&SupervisionMode::SystemdUser, false)
        .unwrap_err();
    assert!(err.hint.as_deref().unwrap().contains("is-enabled fail"));

    let fs_mk_fail = FaultFs::wrap(real_fs());
    fs_mk_fail.fail_mkdirs_when_path_ends_with("serialwrap.service.d");
    let env_ok_queries = FakeSysEnv::builder()
        .home(&home)
        .command(&["systemctl", "--user", "show", "serialwrap", "-p", "Restart", "--value"], 0, "on-failure\n", "")
        .command(&["systemctl", "--user", "is-enabled", "serialwrap"], 0, "enabled\n", "")
        .build();
    let err = SystemdCtl::new(env_ok_queries.clone(), fs_mk_fail, FakeClock::new())
        .hold_autostart(&SupervisionMode::SystemdUser, false)
        .unwrap_err();
    assert!(err.hint.as_deref().unwrap().contains("建立 hold 目錄失敗"));

    let fs_wr_fail = FaultFs::wrap(real_fs());
    fs_wr_fail.fail_writes_to_suffix("90-serialwrap-update-hold.conf");
    let err = SystemdCtl::new(env_ok_queries, fs_wr_fail, FakeClock::new())
        .hold_autostart(&SupervisionMode::SystemdUser, false)
        .unwrap_err();
    assert!(err.hint.as_deref().unwrap().contains("寫入 hold drop-in 失敗"));

    // SystemdUser：daemon-reload 失敗 + remove_file 失敗 + rollback daemon-reload/enable 失敗 → append_rollback。
    let fs_rm_fail = FaultFs::wrap(real_fs());
    fs_rm_fail.fail_remove_when_path_ends_with("90-serialwrap-update-hold.conf");
    let env_reload_fail = FakeSysEnv::builder()
        .home(&home)
        .command(&["systemctl", "--user", "show", "swrb", "-p", "Restart", "--value"], 0, "on-failure\n", "")
        .command(&["systemctl", "--user", "is-enabled", "swrb"], 0, "enabled\n", "")
        .command(&["systemctl", "--user", "daemon-reload"], 1, "", "reload boom")
        .command(&["systemctl", "--user", "enable", "swrb"], 1, "", "enable boom")
        .build();
    let err = SystemdCtl::new(env_reload_fail, fs_rm_fail, FakeClock::new())
        .hold_autostart_named(&SupervisionMode::SystemdUser, "swrb", false)
        .unwrap_err();
    let hint = err.hint.as_deref().unwrap();
    assert!(hint.contains("reload boom") && hint.contains("回復失敗") && hint.contains("drop-in 移除失敗") && hint.contains("enable boom"));

    // SystemdUser：disable 失敗與 verify show 失敗觸發 rollback。
    let env_dis_fail = FakeSysEnv::builder()
        .home(&home)
        .command(&["systemctl", "--user", "show", "swdis", "-p", "Restart", "--value"], 0, "on-failure\n", "")
        .command(&["systemctl", "--user", "is-enabled", "swdis"], 0, "disabled\n", "")
        .command(&["systemctl", "--user", "daemon-reload"], 0, "", "")
        .command(&["systemctl", "--user", "disable", "swdis"], 1, "", "disable boom")
        .build();
    let err = SystemdCtl::new(env_dis_fail, FaultFs::wrap(real_fs()), FakeClock::new())
        .hold_autostart_named(&SupervisionMode::SystemdUser, "swdis", false)
        .unwrap_err();
    assert!(err.hint.as_deref().unwrap().contains("disable boom"));

    let env_ver_fail = FakeSysEnv::builder()
        .home(&home)
        .command(&["systemctl", "--user", "show", "swver", "-p", "Restart", "--value"], 0, "on-failure\n", "")
        .command(&["systemctl", "--user", "is-enabled", "swver"], 0, "static\n", "")
        .command(&["systemctl", "--user", "daemon-reload"], 0, "", "")
        .command(&["systemctl", "--user", "disable", "swver"], 0, "", "")
        .command(&["systemctl", "--user", "show", "swver", "-p", "Restart", "-p", "RefuseManualStart", "-p", "UnitFileState"], 1, "", "verify boom")
        .build();
    let err = SystemdCtl::new(env_ver_fail, FaultFs::wrap(real_fs()), FakeClock::new())
        .hold_autostart_named(&SupervisionMode::SystemdUser, "swver", false)
        .unwrap_err();
    assert!(err.hint.as_deref().unwrap().contains("verify boom"));

    // SystemdSystem：sudo install 失敗觸發 sudo rm + sudo rmdir + rollback（且 sudo rm 失敗記入回復失敗）。
    let sys_dropin = "/etc/systemd/system/swsys.service.d/90-serialwrap-update-hold.conf";
    let stage_file = home.join(".local/share/serialwrap/update-hold.conf");
    let env_sys_fail = FakeSysEnv::builder()
        .home(&home)
        .command(&["systemctl", "show", "swsys", "-p", "Restart", "--value"], 0, "on-failure\n", "")
        .command(&["systemctl", "is-enabled", "swsys"], 0, "enabled\n", "")
        .command(
            &["sudo", "install", "-D", "-m", "0644", stage_file.to_string_lossy().as_ref(), sys_dropin],
            1,
            "",
            "install failed",
        )
        .command(&["sudo", "rm", "-f", sys_dropin], 1, "", "rm failed")
        .command(&["sudo", "rmdir", "--ignore-fail-on-non-empty", "/etc/systemd/system/swsys.service.d"], 0, "", "")
        .command(&["sudo", "systemctl", "daemon-reload"], 0, "", "")
        .command(&["sudo", "systemctl", "enable", "swsys"], 0, "", "")
        .build();
    let err = SystemdCtl::new(env_sys_fail, FaultFs::wrap(real_fs()), FakeClock::new())
        .hold_autostart_named(&SupervisionMode::SystemdSystem, "swsys", true)
        .unwrap_err();
    assert!(err.hint.as_deref().unwrap().contains("install failed"));
    assert!(err.hint.as_deref().unwrap().contains("rm failed"));

    // 3) release_named 各種失敗與驗證：NoSupervisor、錯 kind、SystemdSystem 無 sudo、缺 dropin_path、remove_file 失敗、verify 失敗。
    let ctl_rel = SystemdCtl::new(
        FakeSysEnv::builder()
            .home(&home)
            .command(&["systemctl", "--user", "daemon-reload"], 0, "", "")
            .command(&["systemctl", "--user", "show", "swrel", "-p", "Restart", "-p", "RefuseManualStart"], 0, "Restart=no\nRefuseManualStart=no\n", "")
            .build(),
        FaultFs::wrap(real_fs()),
        FakeClock::new(),
    );
    let no_sup = AutostartHoldRecord {
        mode: SupervisionMode::OnDemand,
        kind: AutostartHoldKind::NoSupervisor,
        name: None,
        dropin_path: None,
        prior_enabled: None,
        prior_restart: None,
        ran: Vec::new(),
    };
    assert!(ctl_rel.release_autostart(&no_sup, Some(true), false).unwrap().is_empty());

    let wrong_kind = AutostartHoldRecord {
        mode: SupervisionMode::WindowsTask,
        kind: AutostartHoldKind::TaskDisabled,
        name: None,
        dropin_path: None,
        prior_enabled: None,
        prior_restart: None,
        ran: Vec::new(),
    };
    assert_eq!(ctl_rel.release_autostart(&wrong_kind, None, false).unwrap_err().error_code, Some("INTERNAL_ERROR"));

    let sys_no_sudo = AutostartHoldRecord {
        mode: SupervisionMode::SystemdSystem,
        kind: AutostartHoldKind::SystemdDropIn,
        name: Some("serialwrap".into()),
        dropin_path: Some(PathBuf::from(sys_dropin)),
        prior_enabled: None,
        prior_restart: None,
        ran: Vec::new(),
    };
    assert_eq!(ctl_rel.release_autostart(&sys_no_sudo, None, false).unwrap_err().error_code, Some("NEEDS_SUDO"));

    let missing_path = AutostartHoldRecord {
        mode: SupervisionMode::SystemdUser,
        kind: AutostartHoldKind::SystemdDropIn,
        name: Some("swrel".into()),
        dropin_path: None,
        prior_enabled: None,
        prior_restart: None,
        ran: Vec::new(),
    };
    assert!(ctl_rel.release_autostart(&missing_path, None, false).unwrap_err().hint.unwrap().contains("缺少 drop-in 路徑"));

    let rel_path = home.join(".config/systemd/user/swrel.service.d/90-serialwrap-update-hold.conf");
    std::fs::create_dir_all(rel_path.parent().unwrap()).unwrap();
    std::fs::write(&rel_path, b"hold").unwrap();
    let valid_hold = AutostartHoldRecord {
        mode: SupervisionMode::SystemdUser,
        kind: AutostartHoldKind::SystemdDropIn,
        name: Some("swrel".into()),
        dropin_path: Some(rel_path.clone()),
        prior_enabled: None,
        prior_restart: None,
        ran: Vec::new(),
    };
    // remove_file 失敗。
    let fs_rel_rm = FaultFs::wrap(real_fs());
    fs_rel_rm.fail_remove_when_path_ends_with("90-serialwrap-update-hold.conf");
    let ctl_rel_rm = SystemdCtl::new(FakeSysEnv::builder().home(&home).build(), fs_rel_rm, FakeClock::new());
    assert!(ctl_rel_rm.release_autostart(&valid_hold, None, false).unwrap_err().hint.unwrap().contains("移除 hold drop-in 失敗"));

    // Restart=no → 撤銷驗證不符。
    assert!(ctl_rel.release_autostart(&valid_hold, None, false).unwrap_err().hint.unwrap().contains("撤銷驗證不符"));
}

// ===========================================================================
// WindowsTaskCtl（schtasks / Task XML）
// ===========================================================================

#[test]
fn windows_task_hold_rollback_release_state_xml_and_install_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let xml_enabled = "<Task><Settings><Enabled>true</Enabled></Settings></Task>";
    let xml_disabled = "<Task><Settings><Enabled>false</Enabled></Settings></Task>";
    let xml_bad = "<Task><Settings><Enabled>maybe</Enabled></Settings></Task>";
    // UTF-16BE BOM 編碼測試 decode_xml 的 BE 分支。
    let mut xml_be = vec![0xfe, 0xff];
    for u in xml_enabled.encode_utf16() {
        xml_be.extend_from_slice(&u.to_be_bytes());
    }
    let ps = ps_query_argv("serialwrap");
    let ps_r = ps_refs(&ps);

    // 1) supported_modes / action_named / install / install_plan / uninstall / set_enabled / query_named / hard_stop 負向與邊界。
    let env_misc = FakeSysEnv::builder()
        .command(&["schtasks", "/Run", "/TN", "serialwrap"], 0, "OK", "")
        .command(&["schtasks", "/End", "/TN", "serialwrap"], 0, "OK", "")
        .build();
    let fs_err = FaultFs::wrap(real_fs());
    fs_err.fail_mkdirs_when_path_ends_with("bad-mkdir");
    fs_err.fail_writes_to_suffix("bad-write.xml");
    let ctl_misc = WindowsTaskCtl::new(env_misc, fs_err, FakeClock::new());
    assert_eq!(ctl_misc.supported_modes(), vec![SupervisionMode::OnDemand, SupervisionMode::WindowsTask]);
    assert_eq!(ctl_misc.action(&SupervisionMode::SystemdUser, ServiceAction::Start, false).error_code, Some("NO_SYSTEMD"));
    assert_eq!(ctl_misc.action(&SupervisionMode::WindowsTask, ServiceAction::Restart, false).error_code, Some("INTERNAL_ERROR"));
    assert!(ctl_misc.action(&SupervisionMode::WindowsTask, ServiceAction::Start, false).ok);
    assert!(ctl_misc.install(&def_for(SupervisionMode::OnDemand, "serialwrap", false), false).is_empty());
    assert_eq!(ctl_misc.install(&def_for(SupervisionMode::WindowsTask, "serialwrap", false), false)[0].rc, -1);
    let mut d_empty_exec = def_for(SupervisionMode::WindowsTask, "serialwrap", false);
    d_empty_exec.definition_path = Some(tmp.path().join("t.xml"));
    d_empty_exec.exec.clear();
    assert_eq!(ctl_misc.install(&d_empty_exec, false)[0].rc, -1);
    let mut d_mk_fail = def_for(SupervisionMode::WindowsTask, "serialwrap", false);
    d_mk_fail.definition_path = Some(tmp.path().join("bad-mkdir/task.xml"));
    assert_eq!(ctl_misc.install(&d_mk_fail, false)[0].rc, -1);
    let mut d_wr_fail = def_for(SupervisionMode::WindowsTask, "serialwrap", false);
    d_wr_fail.definition_path = Some(tmp.path().join("bad-write.xml"));
    assert_eq!(ctl_misc.install(&d_wr_fail, false)[0].rc, -1);
    assert!(ctl_misc.install_plan(&def_for(SupervisionMode::OnDemand, "serialwrap", false)).is_empty());
    assert!(ctl_misc.install_plan(&def_for(SupervisionMode::WindowsTask, "serialwrap", false)).is_empty());
    assert!(ctl_misc.uninstall(&SupervisionMode::OnDemand, false).is_empty());
    assert!(ctl_misc.set_enabled(&SupervisionMode::OnDemand, true, false).is_empty());
    assert!(matches!(ctl_misc.query(&SupervisionMode::OnDemand), TaskQuery::QueryFailed(_)));
    assert_eq!(ctl_misc.hard_stop(&SupervisionMode::OnDemand, false).error_code, Some("NO_SYSTEMD"));
    assert!(ctl_misc.hard_stop(&SupervisionMode::WindowsTask, false).ok);

    // 2) hold_named：OnDemand、錯模式、DISABLE 失敗（rc 與 spawn err）、Running+XML 仍 enabled 觸發 rollback 失敗、Running+XML spawn err 觸發 rollback、query spawn err。
    let rec = ctl_misc.hold_autostart(&SupervisionMode::OnDemand, false).unwrap();
    assert_eq!(rec.kind, AutostartHoldKind::NoSupervisor);
    assert!(ctl_misc.release_autostart(&rec, Some(true), false).unwrap().is_empty());
    assert_eq!(ctl_misc.hold_autostart(&SupervisionMode::SystemdUser, false).unwrap_err().error_code, Some("NO_SYSTEMD"));

    let env_dis_err = FakeSysEnv::builder()
        .command_raw(&["schtasks", "/Query", "/TN", "serialwrap", "/XML"], 0, &xml_be, b"")
        .command_err(&["schtasks", "/Change", "/TN", "serialwrap", "/DISABLE"], PalErrorKind::Io, "schtasks missing")
        .build();
    let err = WindowsTaskCtl::new(env_dis_err, FaultFs::wrap(real_fs()), FakeClock::new())
        .hold_autostart(&SupervisionMode::WindowsTask, false)
        .unwrap_err();
    assert!(err.hint.as_deref().unwrap().contains("schtasks missing"));

    // Running 且第二次 XML 仍為 Enabled=true → rollback /ENABLE 失敗 → append_rollback。
    let env_still_enabled = FakeSysEnv::builder()
        .command_raw(&["schtasks", "/Query", "/TN", "serialwrap", "/XML"], 0, &xml_be, b"")
        .command(&["schtasks", "/Change", "/TN", "serialwrap", "/DISABLE"], 0, "OK", "")
        .command(&ps_r, 0, "Running\n", "")
        .command(&["schtasks", "/Change", "/TN", "serialwrap", "/ENABLE"], 1, "", "enable denied")
        .build();
    let err = WindowsTaskCtl::new(env_still_enabled, FaultFs::wrap(real_fs()), FakeClock::new())
        .hold_autostart(&SupervisionMode::WindowsTask, false)
        .unwrap_err();
    let hint = err.hint.as_deref().unwrap();
    assert!(hint.contains("工作仍可拉起") && hint.contains("還原失敗") && hint.contains("enable denied"));

    // Running 且第二次 XML 執行失敗 → rollback；prior_enabled=None 時不呼叫 /ENABLE。
    let env_xml_err = FakeSysEnv::builder()
        .command_err(&["schtasks", "/Query", "/TN", "serialwrap", "/XML"], PalErrorKind::Io, "xml boom")
        .command(&["schtasks", "/Change", "/TN", "serialwrap", "/DISABLE"], 0, "OK", "")
        .command(&ps_r, 0, "Running\n", "")
        .build();
    let err = WindowsTaskCtl::new(env_xml_err.clone(), FaultFs::wrap(real_fs()), FakeClock::new())
        .hold_autostart(&SupervisionMode::WindowsTask, false)
        .unwrap_err();
    assert!(err.hint.as_deref().unwrap().contains("xml boom"));
    assert!(!env_xml_err.calls().iter().any(|c| c.iter().any(|a| a == "/ENABLE")));

    // query_task_recorded 執行失敗。
    let env_q_err = FakeSysEnv::builder()
        .command(&["schtasks", "/Query", "/TN", "serialwrap", "/XML"], 0, xml_enabled, "")
        .command(&["schtasks", "/Change", "/TN", "serialwrap", "/DISABLE"], 0, "OK", "")
        .command_err(&ps_r, PalErrorKind::Io, "ps missing")
        .build();
    let err = WindowsTaskCtl::new(env_q_err, FaultFs::wrap(real_fs()), FakeClock::new())
        .hold_autostart(&SupervisionMode::WindowsTask, false)
        .unwrap_err();
    assert!(err.hint.as_deref().unwrap().contains("ps missing"));

    // 3) release_autostart 各種分支（錯 kind/mode、restore_enabled=false、ENABLE 成功與失敗）。
    let env_rel = FakeSysEnv::builder()
        .command_seq(&["schtasks", "/Change", "/TN", "serialwrap", "/ENABLE"], &[(0, "OK", ""), (1, "", "re-enable fail")])
        .build();
    let ctl_rel = WindowsTaskCtl::new(env_rel, FaultFs::wrap(real_fs()), FakeClock::new());
    let wrong = AutostartHoldRecord {
        mode: SupervisionMode::SystemdUser,
        kind: AutostartHoldKind::SystemdDropIn,
        name: None,
        dropin_path: None,
        prior_enabled: None,
        prior_restart: None,
        ran: Vec::new(),
    };
    assert_eq!(ctl_rel.release_autostart(&wrong, Some(true), false).unwrap_err().error_code, Some("INTERNAL_ERROR"));
    let task_hold = AutostartHoldRecord {
        mode: SupervisionMode::WindowsTask,
        kind: AutostartHoldKind::TaskDisabled,
        name: Some("serialwrap".into()),
        dropin_path: None,
        prior_enabled: Some(true),
        prior_restart: None,
        ran: Vec::new(),
    };
    assert!(ctl_rel.release_autostart(&task_hold, Some(false), false).unwrap().is_empty());
    assert_eq!(ctl_rel.release_autostart(&task_hold, Some(true), false).unwrap().len(), 1);
    assert!(ctl_rel.release_autostart(&task_hold, Some(true), false).unwrap_err().hint.unwrap().contains("re-enable fail"));

    // 4) autostart_hold_state 全部結果。
    let env_hs = FakeSysEnv::builder()
        .command_seq(
            &ps_r,
            &[
                (0, "NotFound\n", ""),
                (3, "", "ps err"),
                (0, "Ready\n", ""),
                (0, "Ready\n", ""),
                (0, "Ready\n", ""),
                (0, "Ready\n", ""),
            ],
        )
        .command_seq(
            &["schtasks", "/Query", "/TN", "serialwrap", "/XML"],
            &[
                (0, xml_disabled, ""),
                (0, xml_enabled, ""),
                (0, xml_bad, ""),
                (1, "", "xml rc1"),
            ],
        )
        .build();
    let ctl_hs = WindowsTaskCtl::new(env_hs, FaultFs::wrap(real_fs()), FakeClock::new());
    assert_eq!(ctl_hs.autostart_hold_state(&SupervisionMode::OnDemand), HoldState::NotHeld);
    assert!(matches!(ctl_hs.autostart_hold_state(&SupervisionMode::SystemdUser), HoldState::QueryFailed(_)));
    assert_eq!(ctl_hs.autostart_hold_state(&SupervisionMode::WindowsTask), HoldState::NotHeld);
    assert!(matches!(ctl_hs.autostart_hold_state(&SupervisionMode::WindowsTask), HoldState::QueryFailed(m) if m.contains("ps err")));
    assert_eq!(ctl_hs.autostart_hold_state(&SupervisionMode::WindowsTask), HoldState::Held);
    assert_eq!(ctl_hs.autostart_hold_state(&SupervisionMode::WindowsTask), HoldState::NotHeld);
    assert!(matches!(ctl_hs.autostart_hold_state(&SupervisionMode::WindowsTask), HoldState::QueryFailed(m) if m.contains("Settings/Enabled")));
    assert!(matches!(ctl_hs.autostart_hold_state(&SupervisionMode::WindowsTask), HoldState::QueryFailed(m) if m.contains("rc=1")));

    // autostart_hold_state 的 XML spawn 失敗。
    let env_hs_err = FakeSysEnv::builder()
        .command(&ps_r, 0, "Ready\n", "")
        .command_err(&["schtasks", "/Query", "/TN", "serialwrap", "/XML"], PalErrorKind::Io, "xml spawn fail")
        .build();
    let ctl_hs_err = WindowsTaskCtl::new(env_hs_err, FaultFs::wrap(real_fs()), FakeClock::new());
    assert!(matches!(ctl_hs_err.autostart_hold_state(&SupervisionMode::WindowsTask), HoldState::QueryFailed(m) if m.contains("xml spawn fail")));
}

// ===========================================================================
// CompositeServiceCtl 與 service_ctl 工具函式
// ===========================================================================

#[test]
fn composite_service_ctl_and_cmdline_xml_helpers_cover_all_routes() {
    // SupervisionMode::is_supervised & ServiceAction::parse。
    assert!(!SupervisionMode::OnDemand.is_supervised());
    assert!(!SupervisionMode::Other("custom".into()).is_supervised());
    assert!(SupervisionMode::SystemdUser.is_supervised());
    assert!(SupervisionMode::SystemdSystem.is_supervised());
    assert!(SupervisionMode::WindowsTask.is_supervised());
    assert!(SupervisionMode::WindowsService.is_supervised());

    assert_eq!(ServiceAction::parse("start"), Some(ServiceAction::Start));
    assert_eq!(ServiceAction::parse("stop"), Some(ServiceAction::Stop));
    assert_eq!(ServiceAction::parse("restart"), Some(ServiceAction::Restart));
    assert_eq!(ServiceAction::parse("status"), Some(ServiceAction::Status));
    assert_eq!(ServiceAction::parse("reload"), None);

    // split_windows_cmdline：前導尾端空白、引號內 "" 跳脫、奇偶反斜線加引號。
    assert_eq!(split_windows_cmdline("   \t  "), Vec::<String>::new());
    assert_eq!(
        split_windows_cmdline(r#""a""b" "c\\""d" e\"f   "#),
        vec![r#"a"b"#, r#"c\"d"#, r#"e"f"#]
    );

    // xml_escape（經 render_task_xml 驗證五個 XML 特殊字元）。
    let xml = render_task_xml(&TaskXmlSpec {
        name: "n".into(),
        user_id: r"DOM\u&<>".into(),
        command: r#"C:\p\"a"'b'.exe"#.into(),
        arguments: "--x <1>&'2'".into(),
        working_dir: r"C:\dir&1".into(),
        enabled: true,
    });
    assert!(xml.contains("&amp;&lt;&gt;"));
    assert!(xml.contains("&quot;"));
    assert!(xml.contains("&apos;"));

    // CompositeServiceCtl 涵蓋所有支援與不支援模式轉派。
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("op");
    std::fs::create_dir_all(&home).unwrap();
    let env = FakeSysEnv::builder()
        .home(&home)
        .command(&["systemctl", "--user", "daemon-reload"], 0, "", "")
        .command(&["systemctl", "--user", "enable", "serialwrap"], 0, "", "")
        .command(&["systemctl", "--user", "start", "serialwrap"], 0, "", "")
        .command(&["systemctl", "--user", "disable", "serialwrap"], 0, "", "")
        .command(&["systemctl", "--user", "stop", "serialwrap"], 0, "", "")
        .command(&["systemctl", "--user", "is-enabled", "serialwrap"], 0, "enabled\n", "")
        .command(&["systemctl", "--user", "show", "serialwrap", "-p", "MainPID", "--value"], 0, "888\n", "")
        .command(&["sc.exe", "delete", "serialwrap"], 0, "OK", "")
        .build();
    let fs = FaultFs::wrap(real_fs());
    let clk = FakeClock::new();
    let modes = vec![
        SupervisionMode::OnDemand,
        SupervisionMode::SystemdUser,
        SupervisionMode::WindowsTask,
        SupervisionMode::WindowsService,
        SupervisionMode::Other("unknown".into()),
    ];
    let comp = CompositeServiceCtl::new(
        modes.clone(),
        SystemdCtl::new(env.clone(), fs.clone(), clk.clone()),
        WindowsTaskCtl::new(env.clone(), fs.clone(), clk.clone()),
        WindowsServiceCtl::new(env.clone(), clk.clone()),
    );
    assert_eq!(comp.supported_modes(), modes);

    // Other 與未列於 modes 的 SystemdSystem 都走無後端分支。
    let unsupported = SupervisionMode::SystemdSystem;
    let other = SupervisionMode::Other("unknown".into());
    assert!(comp.install(&def_for(unsupported.clone(), "serialwrap", false), true).is_empty());
    assert!(comp.install_plan(&def_for(unsupported.clone(), "serialwrap", false)).is_empty());
    assert!(comp.uninstall(&unsupported, true).is_empty());
    assert!(comp.set_enabled(&unsupported, true, true).is_empty());
    assert_eq!(comp.hard_stop(&unsupported, true).error_code, Some("NO_SYSTEMD"));
    assert_eq!(comp.hold_autostart(&other, false).unwrap_err().error_code, Some("NO_SYSTEMD"));
    let fake_hold = AutostartHoldRecord {
        mode: unsupported.clone(),
        kind: AutostartHoldKind::SystemdDropIn,
        name: None,
        dropin_path: None,
        prior_enabled: None,
        prior_restart: None,
        ran: Vec::new(),
    };
    assert_eq!(comp.release_autostart(&fake_hold, None, false).unwrap_err().error_code, Some("NO_SYSTEMD"));
    assert_eq!(comp.query_enabled(&unsupported), EnabledQuery::NotSupported);
    assert_eq!(comp.main_pid(&unsupported), Ok(None));

    // 已支援模式委派驗證。
    assert_eq!(comp.install(&def_for(SupervisionMode::SystemdUser, "serialwrap", false), false).len(), 3);
    assert_eq!(comp.install_plan(&def_for(SupervisionMode::WindowsService, "serialwrap", false)).len(), 3);
    assert_eq!(comp.uninstall(&SupervisionMode::WindowsService, true)[0].rc, 0);
    assert_eq!(comp.set_enabled(&SupervisionMode::SystemdUser, false, false)[0].rc, 0);
    assert!(comp.hard_stop(&SupervisionMode::SystemdUser, false).ok);
    let od_hold = comp.hold_autostart(&SupervisionMode::OnDemand, false).unwrap();
    assert_eq!(od_hold.kind, AutostartHoldKind::NoSupervisor);
    assert!(comp.release_autostart(&od_hold, None, false).unwrap().is_empty());
    assert_eq!(comp.query_enabled(&SupervisionMode::SystemdUser), EnabledQuery::Known(Some(true)));
    assert_eq!(comp.main_pid(&SupervisionMode::SystemdUser), Ok(Some(888)));
}
