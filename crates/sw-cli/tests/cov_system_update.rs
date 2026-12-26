//! 0.5.3 覆蓋補測（sw-cli 一）：更新到 systemd-system 時安裝監管定義（unit、system profiles、daemon-reload）的
//! 命令序列與逐步失敗。以 on-demand → systemd-system 的 `setup --system` 驅動，斷言實際送出的 sudo 命令
//! 與每個失敗點的結果碼／`reason`／訊息；第一個失敗命令之後的命令不得再執行。

mod support;

use support::*;
use sw_pal::PalErrorKind;

const UNIT_TARGET: &str = "/etc/systemd/system/serialwrap.service";
const PROFILE_TARGET: &str = "/etc/serialwrap/profiles";

fn base() -> TestEnv {
    TestEnv::posix()
        .with_install_root()
        .with_installed("0.4.0")
        .with_current("0.4.0", None)
        .with_bundle(CURRENT_VERSION)
        .with_systemd(true)
        .with_var("USER", "alice")
        .with_supervisor_state("on-demand", true, true)
        .with_idle_daemon_default(4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
}

fn staged_unit(t: &TestEnv) -> String {
    t.home().join(".local/share/serialwrap/serialwrap.service").to_string_lossy().into_owned()
}

fn staged_profiles(t: &TestEnv) -> String {
    format!("{}/.", t.home().join(".local/share/serialwrap/system-profiles").display())
}

fn current_exe() -> String {
    std::env::current_exe().unwrap().to_string_lossy().into_owned()
}

fn migration_argv() -> Vec<String> {
    vec!["sudo".into(), "env".into(), "SW_INTERNAL_P290_MIGRATE_SYSTEM_PROFILES=1".into(), current_exe()]
}

fn sudo_calls(t: &TestEnv) -> Vec<Vec<String>> {
    t.calls().into_iter().filter(|c| c.first().map(String::as_str) == Some("sudo")).collect()
}

fn install_failure(t: &TestEnv) -> (PyValue, String) {
    let (rc, out, err) = t.run_from_bundle(&["setup", "--system", "--with-sudo"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(s(&j, "phase"), "update_start_and_verify", "{j:?}");
    assert_eq!(s(&j, "reason"), "supervisor_install_failed", "{j:?}");
    (j, err)
}

use sw_proto::pyjson::PyValue;

fn assert_nothing_switched(t: &TestEnv) {
    assert_eq!(
        sw_cli::install_layout::read_current(&t.root()).unwrap().unwrap().bundle_version,
        "0.4.0",
        "安裝監管定義失敗時 current 不得前進"
    );
}

#[test]
fn update_to_systemd_system_without_sudo_is_refused_before_touching_the_system() {
    let t = base().with_rpc_after_relaunch_seq("health.status", &[r#"{"ok":true,"pid":5252,"version":"0.4.0","wal":{"healthy":true}}"#]);
    let (rc, out, _) = t.run_from_bundle(&["setup", "--system"]);
    assert_eq!(rc, 2, "{out}");
    let j = json(&out);
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason"), s(&j, "message")),
        ("NEEDS_SUDO", "update_start_and_verify", "supervisor_install_failed", "systemd-system 更新須加 --with-sudo")
    );
    assert!(sudo_calls(&t).is_empty(), "沒有 --with-sudo 就不得呼叫 sudo：{:?}", t.calls());
    assert!(t.service().actions().iter().all(|a| a.1 != "install"), "不得安裝監管定義");
    assert_nothing_switched(&t);
}

#[test]
fn update_to_systemd_system_installs_unit_profiles_and_reloads_in_order() {
    let t = base();
    let (rc, out, _) = t.run_from_bundle(&["setup", "--system", "--with-sudo"]);
    let calls = sudo_calls(&t);
    let expected: Vec<Vec<String>> = vec![
        vec!["sudo".into(), "install".into(), "-m".into(), "0644".into(), staged_unit(&t), UNIT_TARGET.into()],
        vec!["sudo".into(), "mkdir".into(), "-p".into(), PROFILE_TARGET.into()],
        migration_argv(),
        vec!["sudo".into(), "cp".into(), "-r".into(), "-n".into(), staged_profiles(&t), PROFILE_TARGET.into()],
        vec!["sudo".into(), "systemctl".into(), "daemon-reload".into()],
    ];
    assert_eq!(calls[..5], expected[..], "rc={rc} out={out}");
    assert!(
        t.service().actions().iter().any(|a| a.0 == "systemd-system" && a.1 == "install" && a.2),
        "監管定義必須以 sudo 安裝：{:?}",
        t.service().actions()
    );
    // 暫存的 unit 內容指向穩定入口與系統 socket。
    let unit = std::fs::read_to_string(staged_unit(&t)).unwrap();
    assert!(unit.contains("--socket /run/serialwrap/serialwrapd.sock --profile-dir /etc/serialwrap/profiles"), "{unit}");
}

#[test]
fn each_failing_system_install_command_stops_the_sequence_and_reports_the_command() {
    type ArgvOf = fn(&TestEnv) -> Vec<String>;
    let cases: Vec<(ArgvOf, usize)> = vec![
        (|t| vec!["sudo".into(), "install".into(), "-m".into(), "0644".into(), staged_unit(t), UNIT_TARGET.into()], 1),
        (|_| vec!["sudo".into(), "mkdir".into(), "-p".into(), PROFILE_TARGET.into()], 2),
        (|_| migration_argv(), 3),
        (|t| vec!["sudo".into(), "cp".into(), "-r".into(), "-n".into(), staged_profiles(t), PROFILE_TARGET.into()], 4),
    ];
    for (argv_of, expected_count) in cases {
        // 命令的 argv 含此環境的家目錄路徑，必須用同一個環境推導。
        let probe = base();
        let argv = argv_of(&probe);
        let argv_refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let t = probe.with_command(&argv_refs, 1, "", "denied by policy\n");
        let (j, err) = install_failure(&t);
        assert!(s(&j, "message").starts_with("system unit 安裝失敗："), "{j:?}");
        assert!(s(&j, "message").contains(&argv[1]), "訊息必須帶出失敗的命令：{j:?}");
        assert_eq!(sudo_calls(&t).len(), expected_count, "失敗的命令之後不得再執行：{:?}", sudo_calls(&t));
        assert_nothing_switched(&t);
        if argv == migration_argv() {
            assert!(err.contains("denied by policy"), "遷移命令的 stderr 要轉給使用者：{err}");
        }
    }
}

#[test]
fn system_install_fails_when_daemon_reload_cannot_run() {
    let t = base().with_command_err(&["sudo", "systemctl", "daemon-reload"], PalErrorKind::NotFound, "sudo not found");
    let (j, _) = install_failure(&t);
    assert_eq!(s(&j, "message"), "systemd daemon-reload 失敗");
    assert_eq!(s(&j, "hint"), "systemd daemon-reload 失敗");
    assert_eq!(sudo_calls(&t).len(), 5, "前四個命令都已執行：{:?}", sudo_calls(&t));
    assert_nothing_switched(&t);
}

#[test]
fn system_install_reports_staging_failures_of_unit_and_profiles() {
    let t = base().with_fs_fault_write_suffix("serialwrap.service");
    let (j, _) = install_failure(&t);
    assert!(s(&j, "message").starts_with("system unit staging 失敗："), "{j:?}");
    assert!(s(&j, "message").contains("fake write fault"), "必須命中指定的寫入故障：{j:?}");
    assert_eq!(t.fs_write_fault_hits(), 1, "unit staging 寫入故障必須恰好命中一次");
    assert!(sudo_calls(&t).is_empty(), "staging 失敗就不得呼叫 sudo");
    assert_nothing_switched(&t);

    let t = base().with_fs_fault_write_suffix("system-profiles/default.yaml");
    let (j, _) = install_failure(&t);
    assert!(s(&j, "message").starts_with("system profile staging 失敗："), "{j:?}");
    assert!(s(&j, "message").contains("fake write fault"), "必須命中指定的 profile 寫入故障：{j:?}");
    assert_eq!(t.fs_write_fault_hits(), 1, "profile staging 寫入故障必須恰好命中一次");
    assert!(sudo_calls(&t).is_empty(), "unit 與 profiles 都要先暫存完成才會呼叫 sudo：{:?}", sudo_calls(&t));
    assert_nothing_switched(&t);
}

#[test]
fn system_install_refuses_unparsable_profile_like_staged_default_profile() {
    // stage_system_profiles 先呼叫 contains_timeout_key 檢查既有的 system-profiles/default.yaml；
    // 檔案像 profile 但 YAML 損壞時必須拒絕改寫並原樣保留，不呼叫 sudo。
    let t = base();
    let staged_default = t.home().join(".local/share/serialwrap/system-profiles/default.yaml");
    let broken = b"profiles: [\n";
    t.write_file(&staged_default, broken);
    let (j, _) = install_failure(&t);
    assert!(s(&j, "message").starts_with("system profile staging 失敗："), "{j:?}");
    assert!(s(&j, "message").contains("檢查既有 system profile"), "{j:?}");
    assert!(s(&j, "message").contains("YAML 無法解析"), "{j:?}");
    assert_eq!(std::fs::read(&staged_default).unwrap(), broken, "損壞的既有 profile 不得被覆寫");
    assert!(sudo_calls(&t).is_empty(), "staging 檢查失敗就不得呼叫 sudo");
    assert_nothing_switched(&t);
}
