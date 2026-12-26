//! Windows 服務的具名操作與錯誤還原；全部命令送到逐案例替身。
#![cfg(feature = "test-fakes")]

use sw_pal::fakes::{FakeClock, FakeSysEnv};
use sw_pal::service_ctl::{
    AutostartHoldKind, ServiceAction, ServiceCtl, SupervisionMode, WindowsServiceCtl,
};
use sw_pal::traits::PalErrorKind;

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| s.to_string()).collect()
}

#[test]
fn named_hold_release_preserves_service_name_and_command_order() {
    let name = "coverage service ' 測試";
    let query = ["sc.exe", "qc", name];
    let disable = ["sc.exe", "config", name, "start=", "disabled"];
    let enable = ["sc.exe", "config", name, "start=", "auto"];
    let env = FakeSysEnv::builder()
        .command_seq(
            &query,
            &[
                (0, "START_TYPE : 2 AUTO_START\n", ""),
                (0, "START_TYPE : 4 DISABLED\n", ""),
                (0, "START_TYPE : 2 AUTO_START\n", ""),
            ],
        )
        .command(&disable, 0, "disabled", "")
        .command(&enable, 0, "restored", "")
        .build();
    let ctl = WindowsServiceCtl::new(env.clone(), FakeClock::new());
    let mode = SupervisionMode::WindowsService;
    let hold = ctl.hold_autostart_named(&mode, name, true).unwrap();
    assert_eq!(hold.kind, AutostartHoldKind::ServiceDisabled);
    assert_eq!(hold.name.as_deref(), Some(name));
    assert_eq!(hold.prior_enabled, Some(true));
    assert_eq!(
        hold.ran.iter().map(|r| (&r.argv, r.rc)).collect::<Vec<_>>(),
        vec![(&args(&query), 0), (&args(&disable), 0), (&args(&query), 0)]
    );
    let released = ctl.release_autostart(&hold, Some(true), true).unwrap();
    assert_eq!(
        released.iter().map(|r| r.rc).collect::<Vec<_>>(),
        vec![0, 0]
    );
    assert_eq!(released[0].argv, args(&enable));
    assert_eq!(released[1].argv, args(&query));
    assert_eq!(
        env.calls(),
        vec![
            args(&query),
            args(&disable),
            args(&query),
            args(&enable),
            args(&query)
        ]
    );
}

#[test]
fn failed_disable_reports_both_failures_and_restores_only_prior_auto_start() {
    for (prior, rollback) in [("2 AUTO_START", true), ("3 DEMAND_START", false)] {
        let qc = format!("START_TYPE : {prior}\n");
        let env = FakeSysEnv::builder()
            .command(&["sc.exe", "qc", "named"], 0, &qc, "")
            .command(
                &["sc.exe", "config", "named", "start=", "disabled"],
                5,
                "",
                "disable denied",
            )
            .command_err(
                &["sc.exe", "config", "named", "start=", "auto"],
                PalErrorKind::PermissionDenied,
                "restore denied",
            )
            .build();
        let error = WindowsServiceCtl::new(env.clone(), FakeClock::new())
            .hold_autostart_named(&SupervisionMode::WindowsService, "named", true)
            .unwrap_err();
        assert!(!error.ok);
        assert_eq!(error.error_code, Some("INTERNAL_ERROR"));
        assert_eq!(error.phase, Some("autostart_hold"));
        let detail = error.hint.unwrap();
        assert!(detail.contains("disable denied"));
        assert_eq!(detail.contains("restore denied"), rollback);
        let mut expected = vec![
            args(&["sc.exe", "qc", "named"]),
            args(&["sc.exe", "config", "named", "start=", "disabled"]),
        ];
        if rollback {
            expected.push(args(&["sc.exe", "config", "named", "start=", "auto"]));
        }
        assert_eq!(env.calls(), expected);
    }
}

#[test]
fn named_actions_validate_admin_before_issuing_commands() {
    let env = FakeSysEnv::builder()
        .command(&["sc.exe", "start", "custom"], 5, "", "start denied")
        .build();
    let ctl = WindowsServiceCtl::new(env.clone(), FakeClock::new());
    let mode = SupervisionMode::WindowsService;
    let denied = ctl.action_named(&mode, "custom", ServiceAction::Start, false);
    assert!(!denied.ok);
    assert_eq!(denied.error_code, Some("NEEDS_SUDO"));
    assert!(env.calls().is_empty());
    for action in [ServiceAction::Stop, ServiceAction::Restart] {
        let blocked = ctl.action_named(&mode, "custom", action, true);
        assert!(!blocked.ok);
        assert_eq!(blocked.error_code, Some("INTERNAL_ERROR"));
        assert!(env.calls().is_empty());
    }
    let failed = ctl.action_named(&mode, "custom", ServiceAction::Start, true);
    assert!(!failed.ok);
    assert_eq!(failed.rc, Some(5));
    assert_eq!(failed.stderr.as_deref(), Some("start denied"));
    assert_eq!(env.calls(), vec![args(&["sc.exe", "start", "custom"])]);
}

#[test]
fn hold_query_failure_and_verification_rollback_keep_exact_commands() {
    let mode = SupervisionMode::WindowsService;
    for (rc, text, stderr, expected) in [
        (1060, "", "", "Windows 服務不存在"),
        (5, "", "qc denied", "qc denied"),
        (0, "unrelated: value\n", "", "未回傳 START_TYPE"),
    ] {
        let env = FakeSysEnv::builder()
            .command(&["sc.exe", "qc", "named"], rc, text, stderr)
            .build();
        let error = WindowsServiceCtl::new(env.clone(), FakeClock::new())
            .hold_autostart_named(&mode, "named", true)
            .unwrap_err();
        assert_eq!(error.phase, Some("autostart_hold"));
        assert!(error.hint.unwrap().contains(expected));
        assert_eq!(env.calls(), vec![args(&["sc.exe", "qc", "named"])]);
    }
    let env = FakeSysEnv::builder()
        .command_err(&["sc.exe", "qc", "named"], PalErrorKind::Io, "query failed")
        .build();
    let error = WindowsServiceCtl::new(env.clone(), FakeClock::new())
        .hold_autostart_named(&mode, "named", true)
        .unwrap_err();
    assert!(error.hint.unwrap().contains("query failed"));
    assert_eq!(env.calls(), vec![args(&["sc.exe", "qc", "named"])]);
    for (rc, text, stderr, expected) in [
        (5, "", "verify denied", "verify denied"),
        (0, "START_TYPE : 2 AUTO_START\n", "", "停用驗證不符"),
    ] {
        let env = FakeSysEnv::builder()
            .command_seq(
                &["sc.exe", "qc", "named"],
                &[(0, "START_TYPE : 2 AUTO_START\n", ""), (rc, text, stderr)],
            )
            .command(
                &["sc.exe", "config", "named", "start=", "disabled"],
                0,
                "",
                "",
            )
            .command(&["sc.exe", "config", "named", "start=", "auto"], 0, "", "")
            .build();
        let error = WindowsServiceCtl::new(env.clone(), FakeClock::new())
            .hold_autostart_named(&mode, "named", true)
            .unwrap_err();
        assert_eq!(error.phase, Some("autostart_hold"));
        assert!(error.hint.unwrap().contains(expected));
        assert_eq!(
            env.calls(),
            vec![
                args(&["sc.exe", "qc", "named"]),
                args(&["sc.exe", "config", "named", "start=", "disabled"]),
                args(&["sc.exe", "qc", "named"]),
                args(&["sc.exe", "config", "named", "start=", "auto"])
            ]
        );
    }
}

#[test]
fn release_failures_and_admin_guards_do_not_issue_unapproved_commands() {
    let mode = SupervisionMode::WindowsService;
    let env = FakeSysEnv::builder().build();
    let ctl = WindowsServiceCtl::new(env.clone(), FakeClock::new());
    assert_eq!(
        ctl.supported_modes(),
        vec![SupervisionMode::OnDemand, mode.clone()]
    );
    let mut hold = ctl
        .hold_autostart(&SupervisionMode::OnDemand, false)
        .unwrap();
    assert_eq!(hold.kind, AutostartHoldKind::NoSupervisor);
    assert!(ctl
        .release_autostart(&hold, Some(true), false)
        .unwrap()
        .is_empty());
    assert!(
        !ctl.hold_autostart(&SupervisionMode::SystemdUser, true)
            .unwrap_err()
            .ok
    );
    let error = ctl.hold_autostart(&mode, false).unwrap_err();
    assert_eq!(error.error_code, Some("NEEDS_SUDO"));
    assert_eq!(error.phase, Some("autostart_hold"));
    hold.mode = mode.clone();
    hold.kind = AutostartHoldKind::ServiceDisabled;
    hold.prior_enabled = Some(true);
    assert!(ctl
        .release_autostart(&hold, None, false)
        .unwrap()
        .is_empty());
    let error = ctl.release_autostart(&hold, Some(true), false).unwrap_err();
    assert_eq!(error.error_code, Some("NEEDS_SUDO"));
    assert_eq!(error.phase, Some("autostart_release"));
    hold.mode = SupervisionMode::OnDemand;
    assert_eq!(
        ctl.release_autostart(&hold, Some(true), true)
            .unwrap_err()
            .error_code,
        Some("INTERNAL_ERROR")
    );
    assert!(env.calls().is_empty());
    hold.mode = mode.clone();
    for (rc, text, stderr, expected) in [
        (5, "", "release query denied", "release query denied"),
        (0, "START_TYPE : 4 DISABLED\n", "", "還原驗證不符"),
    ] {
        let env = FakeSysEnv::builder()
            .command(
                &["sc.exe", "config", "serialwrap", "start=", "auto"],
                0,
                "",
                "",
            )
            .command(&["sc.exe", "qc", "serialwrap"], rc, text, stderr)
            .build();
        let error = WindowsServiceCtl::new(env.clone(), FakeClock::new())
            .release_autostart(&hold, Some(true), true)
            .unwrap_err();
        assert_eq!(error.phase, Some("autostart_release"));
        assert!(error.hint.unwrap().contains(expected));
        assert_eq!(
            env.calls(),
            vec![
                args(&["sc.exe", "config", "serialwrap", "start=", "auto"]),
                args(&["sc.exe", "qc", "serialwrap"])
            ]
        );
    }
    let env = FakeSysEnv::builder()
        .command_err(
            &["sc.exe", "config", "serialwrap", "start=", "auto"],
            PalErrorKind::Io,
            "enable failed",
        )
        .build();
    let error = WindowsServiceCtl::new(env.clone(), FakeClock::new())
        .release_autostart(&hold, Some(true), true)
        .unwrap_err();
    assert_eq!(error.phase, Some("autostart_release"));
    assert!(error.hint.unwrap().contains("enable failed"));
    assert_eq!(
        env.calls(),
        vec![args(&["sc.exe", "config", "serialwrap", "start=", "auto"])]
    );
}

#[test]
fn query_hold_state_and_hard_stop_use_only_the_fake_environment() {
    use sw_pal::service_ctl::{HoldState, TaskQuery};
    let mode = SupervisionMode::WindowsService;
    for (rc, text, stderr, expected) in [
        (1060, "", "", TaskQuery::NotFound),
        (
            0,
            "STATE : 1 STOPPED\n",
            "",
            TaskQuery::NotRunning("STOPPED".into()),
        ),
        (0, "STATE : 4 RUNNING\n", "", TaskQuery::Running),
        (
            5,
            "",
            " denied ",
            TaskQuery::QueryFailed("rc=5 stderr=denied".into()),
        ),
        (
            0,
            "unrelated",
            "",
            TaskQuery::QueryFailed("sc.exe query 未回傳 STATE 欄位".into()),
        ),
    ] {
        let env = FakeSysEnv::builder()
            .command(&["sc.exe", "query", "named"], rc, text, stderr)
            .build();
        let ctl = WindowsServiceCtl::new(env.clone(), FakeClock::new());
        assert_eq!(ctl.query_named(&mode, "named"), expected);
        assert_eq!(env.calls(), vec![args(&["sc.exe", "query", "named"])]);
    }
    for (rc, text, stderr, expected) in [
        (1060, "", "", HoldState::NotHeld),
        (0, "START_TYPE : 4 DISABLED\n", "", HoldState::Held),
        (0, "START_TYPE : 2 AUTO_START\n", "", HoldState::NotHeld),
        (
            0,
            "other",
            "",
            HoldState::QueryFailed("sc.exe qc 未回傳 START_TYPE 欄位".into()),
        ),
        (
            5,
            "",
            "denied",
            HoldState::QueryFailed("sc.exe qc 回傳 rc=5：denied".into()),
        ),
    ] {
        let env = FakeSysEnv::builder()
            .command(&["sc.exe", "qc", "serialwrap"], rc, text, stderr)
            .build();
        assert_eq!(
            WindowsServiceCtl::new(env.clone(), FakeClock::new()).autostart_hold_state(&mode),
            expected
        );
        assert_eq!(env.calls(), vec![args(&["sc.exe", "qc", "serialwrap"])]);
    }
    let env = FakeSysEnv::builder()
        .command(&["sc.exe", "stop", "serialwrap"], 0, "stopped", "")
        .build();
    let ctl = WindowsServiceCtl::new(env.clone(), FakeClock::new());
    assert_eq!(ctl.hard_stop(&mode, false).error_code, Some("NEEDS_SUDO"));
    assert!(!ctl.hard_stop(&SupervisionMode::OnDemand, true).ok);
    assert!(env.calls().is_empty());
    let stopped = ctl.hard_stop(&mode, true);
    assert!(stopped.ok);
    assert_eq!(stopped.rc, Some(0));
    assert_eq!(env.calls(), vec![args(&["sc.exe", "stop", "serialwrap"])]);
}
