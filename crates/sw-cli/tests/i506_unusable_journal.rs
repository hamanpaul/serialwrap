//! issue 506：升級或退回中斷後留下的 `install-journal.json` 損壞（例如斷電後內容變成全 0）時，
//! `setup`、`setup --rollback` 與用新安裝包重裝全部失敗，卻沒有說明是哪個檔案、也沒有說怎麼處理（紅燈測試）。
//!
//! 每個案例先斷言前提（故障確實發生、journal 確實損壞或存在），再斷言結果；只等明確事件，不靠牆鐘等待。
//! 情況表 B01～B10 對應 `docs/install.md`「升級中斷後 setup 一直失敗」與 doctor 的 `install_journal` 項目。

mod support;

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use support::*;
use sw_pal::service_ctl::{HoldState, ServiceResult};
use sw_proto::pyjson::PyValue;

const OLD_VERSION: &str = "0.4.0";

/// 損壞 journal 時使用者應看到的處理步驟（hint 必須逐項包含）。
const STEP_MARKERS: [&str; 8] = [
    "1.",
    "install-journal.json.bad",
    "2.",
    "`serialwrap setup`",
    "3.",
    "`serialwrap service start`",
    "`serialwrap daemon start`",
    "4.",
];

fn health(version: &str) -> String {
    format!(r#"{{"ok":true,"pid":5252,"version":"{version}","wal":{{"healthy":true}}}}"#)
}

/// 0.4.0 已安裝、daemon 執行中、要升級到目前版本的環境；`mode` 為 `systemd-user`、`windows-task` 或 `on-demand`。
fn upgrade_env(mode: &str) -> TestEnv {
    let base = if mode == "windows-task" { TestEnv::windows() } else { TestEnv::posix() };
    let mut t = base
        .with_install_root()
        .with_installed(OLD_VERSION)
        .with_current(OLD_VERSION, None)
        .with_bundle(CURRENT_VERSION)
        .with_var("USER", "alice");
    if mode.starts_with("systemd") {
        t = t.with_systemd(true);
    }
    t = t.with_supervisor_state(mode, true, true);
    t = if mode == "windows-task" {
        t.with_idle_daemon(TestEnv::win_endpoint(), 4242)
    } else {
        t.with_idle_daemon_default(4242)
    };
    t.with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_rpc_after_relaunch_seq("health.status", &[health(OLD_VERSION).as_str()])
}

/// 已安裝目前版本、沒有 journal 的環境（`mode` 可含 `systemd-system`）。
fn installed_env(mode: &str) -> TestEnv {
    let base = if mode == "windows-task" { TestEnv::windows() } else { TestEnv::posix() };
    let mut t = base
        .with_install_root()
        .with_installed(CURRENT_VERSION)
        .with_current(CURRENT_VERSION, None)
        .with_var("USER", "alice");
    if mode.starts_with("systemd") {
        t = t.with_systemd(true);
    }
    t = t.with_supervisor_state(mode, true, true);
    t = if mode == "windows-task" {
        t.with_idle_daemon(TestEnv::win_endpoint(), 4242)
    } else {
        t.with_idle_daemon_default(4242)
    };
    t.with_new_daemon_reporting_version(CURRENT_VERSION).with_installed_entry_exe()
}

fn endpoint(t: &TestEnv, mode: &str) -> String {
    if mode == "windows-task" { t.isolated_endpoint(TestEnv::win_endpoint()) } else { t.default_socket() }
}

fn journal_path(t: &TestEnv) -> PathBuf {
    t.install_root().join("install-journal.json")
}

fn acts(t: &TestEnv) -> Vec<String> {
    t.service().actions().into_iter().map(|a| a.1).collect()
}

/// 在指定中斷點停住升級，留下真實的 journal；前提：rc 137、journal 存在。
fn interrupted(mode: &str, point: &str) -> TestEnv {
    let mut t = upgrade_env(mode).with_crash_at(point);
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137, "{mode} {point}：中斷注入必須留下交易 journal");
    t.clear_crash();
    assert!(journal_path(&t).exists(), "{mode} {point}：前提：journal 必須存在");
    t
}

#[derive(Clone, Copy, Debug)]
enum Damage {
    Zeros,
    Truncated,
    NotObject,
}

const DAMAGES: [Damage; 3] = [Damage::Zeros, Damage::Truncated, Damage::NotObject];

fn damage_journal(t: &TestEnv, damage: Damage) -> Vec<u8> {
    let original = std::fs::read(journal_path(t)).unwrap();
    let damaged = match damage {
        Damage::Zeros => vec![0u8; 600],
        Damage::Truncated => original[..original.len() / 2].to_vec(),
        Damage::NotObject => b"[1,2,3]".to_vec(),
    };
    std::fs::write(journal_path(t), &damaged).unwrap();
    damaged
}

fn current_version(t: &TestEnv) -> Option<String> {
    sw_cli::install_layout::read_current(&t.root()).ok().flatten().map(|c| c.bundle_version)
}

/// 失敗回應：rc 2、既有欄位不變，另有 `journal_path` 與 `hint`，stderr 也印出同一段 hint。
fn assert_way_out(t: &TestEnv, argv: &[&str], reason: &str, version: &str, journal_before: &[u8]) {
    let (rc, out, err) = t.run(argv);
    let j = json(&out);
    assert_eq!(rc, 2, "{argv:?}：{out}");
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason")),
        ("INTERNAL_ERROR", "install_recover", reason),
        "{argv:?}：既有欄位必須不變：{out}"
    );
    assert!(!s(&j, "message").is_empty(), "{out}");
    assert_eq!(b(dict(&j, "recovered_journal"), "journal_kept"), true, "{out}");
    let PyValue::Dict(fields) = &j else { panic!("回應必須是物件：{out}") };
    let mut keys: Vec<&str> = fields.0.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["error_code", "hint", "journal_path", "message", "ok", "phase", "reason", "recovered_journal"],
        "只能多出 journal_path 與 hint：{out}"
    );
    let path = journal_path(t).display().to_string();
    assert_eq!(s(&j, "journal_path"), path, "{out}");
    let hint = s(&j, "hint");
    assert!(hint.contains(&path), "hint 必須有完整路徑：{hint}");
    assert!(hint.contains(reason), "hint 必須有原因：{hint}");
    assert!(hint.contains(&format!("目前安裝的版本是 {version}")), "hint 必須有目前版本 {version}：{hint}");
    for marker in STEP_MARKERS {
        assert!(hint.contains(marker), "hint 缺少「{marker}」：{hint}");
    }
    assert!(hint.contains("`serialwrap doctor`") && hint.contains("version_pairing"), "{hint}");
    assert!(err.contains(hint), "stderr 必須印出同一段 hint：{err}");
    assert_eq!(std::fs::read(journal_path(t)).unwrap(), journal_before, "{argv:?}：journal 必須逐位元組不變");
}

// ---- B01 ----------------------------------------------------------------------------------------

#[test]
fn i506_corrupt_journal_tells_the_way_out() {
    for damage in DAMAGES {
        let t = interrupted("windows-task", "stop_supervisor:after_hold");
        let before = damage_journal(&t, damage);
        assert_eq!(current_version(&t).as_deref(), Some(OLD_VERSION), "前提：目前安裝的是舊版");
        for argv in [&["setup"][..], &["setup", "--rollback"][..]] {
            assert_way_out(&t, argv, "journal_corrupt", OLD_VERSION, &before);
        }
        if matches!(damage, Damage::Zeros) {
            std::fs::remove_file(t.root().current_file).unwrap();
            let (rc, out, _) = t.run(&["setup"]);
            assert_eq!(rc, 2, "{out}");
            assert!(s(&json(&out), "hint").contains("目前安裝的版本是 讀不到"), "{out}");
        }
    }
}

// ---- B02 ----------------------------------------------------------------------------------------

#[test]
fn i506_damaged_backup_tells_the_way_out() {
    let t = interrupted("windows-task", "entries_switching:after_first_rename");
    let backup = t.backup_dir_of(&t.journal_json().unwrap());
    assert!(backup.exists(), "前提：備份已提交");
    t.write_file(&backup.join("config.yaml"), b"tampered\n");
    let before = std::fs::read(journal_path(&t)).unwrap();
    let version = current_version(&t).expect("前提：current 可讀");
    for argv in [&["setup"][..], &["setup", "--rollback"][..]] {
        assert_way_out(&t, argv, "backup_incomplete", &version, &before);
    }
}

// ---- B03 ----------------------------------------------------------------------------------------

fn assert_retry_hint(t: &TestEnv, out: &str, before: &[u8]) {
    let j = json(out);
    let path = journal_path(t).display().to_string();
    assert_eq!(s(&j, "journal_path"), path, "{out}");
    let hint = s(&j, "hint");
    assert!(hint.contains(&path), "hint 必須有完整路徑：{hint}");
    assert!(hint.contains("重跑同一個命令"), "{hint}");
    for word in ["改名", "刪除", "移除", ".bad", "rename", "rm "] {
        assert!(!hint.contains(word), "重試即可的原因不得建議改名或刪除（{word}）：{hint}");
    }
    assert_eq!(std::fs::read(journal_path(t)).unwrap(), before, "journal 必須逐位元組不變");
}

#[test]
fn i506_retryable_failure_does_not_suggest_removing_the_journal() {
    // 暫停設定撤銷失敗。
    let t = interrupted("systemd-user", "stop_supervisor:after_hold");
    let before = std::fs::read(journal_path(&t)).unwrap();
    t.service().respond(ServiceResult {
        ok: false,
        mode: "systemd-user".into(),
        action: "release_autostart".into(),
        rc: Some(1),
        stdout: None,
        stderr: None,
        error_code: Some("INTERNAL_ERROR"),
        hint: Some("撤銷失敗（測試注入）".into()),
        phase: Some("autostart_release"),
    });
    let (rc, out, err) = t.run_from_bundle(&["setup"]);
    let j = json(&out);
    assert_eq!((rc, s(&j, "phase"), s(&j, "reason")), (2, "install_recover", "autostart_release_failed"), "{out}");
    assert_retry_hint(&t, &out, &before);
    assert!(err.contains(s(&j, "hint")), "stderr 必須印出同一段 hint：{err}");

    // daemon 還在執行（flash 進行中，拒絕交接）。
    let mut t = TestEnv::windows()
        .with_install_root()
        .with_installed(OLD_VERSION)
        .with_current(OLD_VERSION, None)
        .with_bundle(CURRENT_VERSION)
        .with_supervisor_state("windows-task", true, true)
        .with_idle_daemon(TestEnv::win_endpoint(), 4242)
        .with_new_daemon_reporting_version(CURRENT_VERSION)
        .with_crash_at("start_and_verify:after_effect");
    assert_eq!(t.run_from_bundle(&["setup"]).0, 137);
    t.clear_crash();
    let busy = "{\"ok\":false,\"error_code\":\"FLASHING_BUSY\",\"busy\":[{\"com\":\"COM0\",\"state\":\"FLASHING\",\"foreground_busy\":false,\"outstanding_commands\":0,\"interactive_session_id\":null,\"recovering\":false,\"ops\":[\"flash\"]}]}";
    t.rpc().respond_seq(&endpoint(&t, "windows-task"), "daemon.handoff_stop", &[busy]);
    let before = std::fs::read(journal_path(&t)).unwrap();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    let j = json(&out);
    assert_eq!((rc, s(&j, "error_code"), s(&j, "phase")), (2, "FLASHING_BUSY", "install_recover"), "{out}");
    assert_retry_hint(&t, &out, &before);
}

// ---- B04／B05 -----------------------------------------------------------------------------------

const STOP_POINTS: [&str; 4] = [
    "stop_supervisor:after_hold",
    "entries_switching:after_first_rename",
    "entries_switching:after_effect",
    "start_and_verify:before_effect",
];

/// 走完 hint 的四個步驟：弄壞 journal、確認 setup 停住、改名、（裝置端狀態回到真實的停用未執行）、執行 `setup`、啟動。
fn follow_the_steps(mode: &str, point: &str, full_bundle: bool) {
    let label = format!("{mode} {point} full_bundle={full_bundle}");
    let t = interrupted(mode, point);
    let before = damage_journal(&t, Damage::Zeros);
    let t = if full_bundle { t } else { t.with_installed_entry_exe() };
    let (rc, out, _) = t.run(&["setup"]);
    assert_eq!(rc, 2, "{label}：前提：損壞的 journal 讓 setup 停住：{out}");
    assert_eq!(s(&json(&out), "phase"), "install_recover", "{label}：{out}");
    assert_eq!(std::fs::read(journal_path(&t)).unwrap(), before, "{label}：停住時 journal 不得被動過");
    // 步驟 1：改名保留。
    std::fs::rename(journal_path(&t), t.install_root().join("install-journal.json.bad")).unwrap();
    // 真實的 systemd 與工作排程：中斷後服務停用、未執行；工作排程沒有 drop-in，停用本身就是暫停。
    t.service().set_model(Some(false), false);
    // 撤銷暫停設定時會依紀錄恢復開機啟動（真實 systemd 的 enable），測試台預設不動模型，這裡開啟。
    t.service().set_release_restores_enabled(true);
    if mode == "windows-task" {
        t.service().hold_signal().store(false, Ordering::SeqCst);
    }
    t.rpc().stop_endpoint(&endpoint(&t, mode));
    if mode == "systemd-user" {
        assert_eq!(t.service().hold_state_now(), HoldState::Held, "{label}：前提：暫停設定仍在");
    }
    // 步驟 2：執行 setup。
    let (rc, out, err) = t.run(&["setup"]);
    assert_eq!(rc, 0, "{label}：改名後 setup 必須成功：{out} / {err}");
    assert!(b(&json(&out), "ok"), "{label}：{out}");
    if full_bundle {
        assert_eq!(current_version(&t).as_deref(), Some(CURRENT_VERSION), "{label}：版本必須已是新版");
    }
    assert!(!journal_path(&t).exists(), "{label}：不得留下 journal");
    assert_eq!(t.service().hold_state_now(), HoldState::NotHeld, "{label}：不得殘留暫停設定：{:?}", acts(&t));
    // 步驟 3：啟動 daemon。
    // 真實安裝的入口是指向版本目錄的 symlink，CLI 的 current_exe 會解析到版本目錄（測試台的 current_exe 不解析 symlink）。
    let t = if mode == "on-demand" {
        let version = current_version(&t).expect("前提：current 可讀");
        let real_exe = t.root().versions.join(version).join("bin").join("serialwrap");
        t.with_current_exe_path(&real_exe)
    } else {
        t
    };
    let spawns = t.process().spawn_count();
    let (rc, out, err) = if mode == "on-demand" { t.run(&["daemon", "start"]) } else { t.run(&["service", "start"]) };
    assert_eq!(rc, 0, "{label}：啟動必須成功：{out} / {err}");
    assert!(b(&json(&out), "ok"), "{label}：{out}");
    if mode == "on-demand" {
        assert!(t.process().spawn_count() > spawns, "{label}：on-demand 必須啟動 daemon 行程");
    } else {
        let model = t.service().query_now();
        assert_eq!(model.enabled, Some(true), "{label}：開機啟動必須是啟用");
        assert!(model.running, "{label}：服務必須在執行");
    }
    assert_eq!(t.service().hold_state_now(), HoldState::NotHeld, "{label}");
}

#[test]
fn i506_steps_with_the_installed_setup() {
    for mode in ["systemd-user", "windows-task", "on-demand"] {
        for point in STOP_POINTS {
            follow_the_steps(mode, point, false);
        }
    }
}

#[test]
fn i506_steps_with_the_full_bundle() {
    for mode in ["systemd-user", "windows-task", "on-demand"] {
        for point in STOP_POINTS {
            follow_the_steps(mode, point, true);
        }
    }
}

// ---- B06（守門）-----------------------------------------------------------------------------------

#[test]
fn i506_recorded_pause_is_left_to_recovery() {
    // journal 存在且可復原：走既有復原流程，服務呼叫順序照舊，沒有 orphan_released。
    let t = interrupted("systemd-user", "stop_supervisor:after_hold");
    assert!(t.journal_json().is_some(), "前提：journal 可解析");
    let t = t.with_new_daemon_reporting_version(OLD_VERSION);
    let before = acts(&t).len();
    let (rc, out, _) = t.run_from_bundle(&["setup"]);
    let j = json(&out);
    assert_eq!(rc, 2, "{out}");
    assert!(b(dict(&j, "recovered_journal"), "ok"), "{out}");
    assert!(j.get_key("recovered_autostart_hold").is_none(), "有 journal 時不得處理殘留設定：{out}");
    assert_eq!(
        acts(&t)[before..],
        [
            "release_autostart:true",
            "hold_autostart",
            "install",
            "release_autostart:true",
            "start",
            "hold_autostart",
            "release_autostart:true",
            "set_enabled:true",
            "start"
        ],
        "服務呼叫順序必須與修正前相同"
    );

    // autostart-hold.json 存在：走既有紀錄復原，沒有 orphan_released。
    let t = installed_env("systemd-user");
    t.rpc().stop_endpoint(&endpoint(&t, "systemd-user"));
    t.service().hold_signal().store(true, Ordering::SeqCst);
    let hold = t.state_dir().join("autostart-hold.json");
    t.write_file(
        &hold,
        br#"{"schema_version":1,"op":"supervision_set","old_mode":"systemd-user","target_mode":"on-demand","prior_enabled":true,"endpoint":"unix:///tmp/old.sock"}"#,
    );
    let (rc, out, _) = t.run(&["setup"]);
    let j = json(&out);
    assert_eq!(rc, 0, "{out}");
    assert_eq!(s(dict(&j, "recovered_autostart_hold"), "action"), "restored", "{out}");
    assert_eq!(acts(&t), ["release_autostart:true", "install", "set_enabled:true"], "服務呼叫順序必須與修正前相同");
    assert!(!hold.exists());
}

// ---- B07（守門）-----------------------------------------------------------------------------------

const POSIX_CHECKS: [&str; 20] = [
    "python", "pyyaml", "serialwrap_on_path", "serialwrapd_on_path", "other_serialwrap_installs", "dialout",
    "serialwrap_minicom_on_path", "jq_on_path", "minicom_on_path", "systemd", "supervision_mode", "single_daemon",
    "endpoint_reachable", "daemon_code_current", "wal_dir", "wal_writable", "profile_bootloader_prompts",
    "profile_template_fields", "devices", "wsl_systemd",
];
const WINDOWS_CHECKS: [&str; 15] = [
    "python", "pyyaml", "pyserial", "serialwrap_on_path", "serialwrapd_on_path", "other_serialwrap_installs",
    "supervision_mode", "daemon_endpoint", "daemon_code_current", "wal_dir", "wal_writable",
    "profile_bootloader_prompts", "profile_template_fields", "devices", "version_pairing",
];

fn check_names(j: &PyValue) -> Vec<String> {
    j["checks"].as_array().unwrap().iter().map(|c| c["check"].as_str().unwrap().to_string()).collect()
}

#[test]
fn i506_ordinary_setup_is_unchanged() {
    let setup_tail = r#""ok":true,"setup":{"applied":true,"mode":"MODE","pending_sudo":[],"ran":[],"transitioned":false}}"#;
    let head = r#"{"console_hint":"human console 請用 serialwrap-minicom COMx（勿直接 minicom -D /dev/ttyUSBx，避免與 daemon two-reader 衝突）","doctor_hint":"serialwrap doctor 可驗證環境","legacy":null,"#;
    for (mode, expected_acts) in [
        ("systemd-user", vec!["install", "set_enabled:true"]),
        ("systemd-system", vec![]),
        ("windows-task", vec!["install"]),
        ("on-demand", vec![]),
    ] {
        let t = installed_env(mode).with_hold_state_query_counter();
        let (rc, out, _) = t.run(&["setup"]);
        let expected_mode = if mode == "systemd-system" { "systemd-system" } else { mode };
        assert_eq!(rc, 0, "{mode}：{out}");
        if mode == "systemd-system" {
            assert!(out.starts_with(head) && out.contains(r#""applied":false,"mode":"systemd-system""#), "{mode}：{out}");
        } else {
            assert_eq!(out.trim_end(), format!("{head}{}", setup_tail.replace("MODE", expected_mode)), "{mode}");
        }
        assert_eq!(acts(&t), expected_acts, "{mode}：服務呼叫順序必須與修正前相同");
        assert!(!t.install_root().join(".install.lock").exists() || mode.starts_with("systemd") || mode == "windows-task", "{mode}");
        let (rc, out, _) = t.run(&["doctor"]);
        assert_eq!(rc, 0, "{mode}：{out}");
        let expected: Vec<&str> = if mode == "windows-task" { WINDOWS_CHECKS.to_vec() } else { POSIX_CHECKS.to_vec() };
        assert_eq!(check_names(&json(&out)), expected, "{mode}：doctor 的檢查清單必須與修正前相同");
        if mode == "on-demand" || mode == "windows-task" {
            assert_eq!(t.hold_state_queries(), 0, "{mode}：不得多查詢 hold 狀態");
        }
    }
}

// ---- B08 ----------------------------------------------------------------------------------------

fn orphan_env(mode: &str) -> TestEnv {
    let t = installed_env(mode);
    t.rpc().stop_endpoint(&endpoint(&t, mode));
    t.service().set_model(Some(false), false);
    t.service().hold_signal().store(true, Ordering::SeqCst);
    assert!(!journal_path(&t).exists() && !t.state_dir().join("autostart-hold.json").exists(), "前提：沒有任何紀錄");
    assert_eq!(t.service().hold_state_now(), HoldState::Held, "前提：暫停設定仍在");
    t
}

#[test]
fn i506_system_mode_needs_sudo() {
    let t = orphan_env("systemd-system");
    let (_, out, err) = t.run(&["setup"]);
    assert!(err.contains("--with-sudo"), "沒有 --with-sudo 必須說明：{err}");
    assert!(json(&out).get_key("recovered_autostart_hold").is_none(), "{out}");
    assert!(!acts(&t).iter().any(|a| a.starts_with("release_autostart")), "不得移除：{:?}", acts(&t));
    assert_eq!(t.service().hold_state_now(), HoldState::Held);

    let t = orphan_env("systemd-system");
    let (_, out, err) = t.run(&["setup", "--with-sudo"]);
    let j = json(&out);
    let recovered = dict(&j, "recovered_autostart_hold");
    assert_eq!((s(recovered, "action"), s(recovered, "mode")), ("orphan_released", "systemd-system"), "{out}");
    assert!(err.contains("serialwrap service start"), "{err}");
    assert_eq!(t.service().hold_state_now(), HoldState::NotHeld);
    let releases: Vec<_> = t.service().actions().into_iter().filter(|a| a.1 == "release_autostart:true").collect();
    assert_eq!(releases.len(), 1, "{:?}", t.service().actions());
    assert!(releases[0].2, "必須帶 sudo");
}

// ---- B09 ----------------------------------------------------------------------------------------

#[test]
fn i506_release_failure_is_reported() {
    let t = orphan_env("systemd-user");
    let ok = ServiceResult {
        ok: true, mode: "systemd-user".into(), action: "hold_autostart".into(), rc: Some(0), stdout: None,
        stderr: None, error_code: None, hint: None, phase: None,
    };
    t.service().respond(ok.clone());
    t.service().respond(ServiceResult {
        ok: false, action: "release_autostart".into(), rc: Some(1), error_code: Some("INTERNAL_ERROR"),
        hint: Some("撤銷失敗（測試注入）".into()), phase: Some("autostart_release"), ..ok
    });
    let (rc, out, err) = t.run(&["setup"]);
    let j = json(&out);
    assert_eq!(rc, 2, "{out}");
    assert_eq!(
        (s(&j, "error_code"), s(&j, "phase"), s(&j, "reason"), s(&j, "message")),
        ("INTERNAL_ERROR", "supervision_set_recover", "autostart_release_failed", "撤銷失敗（測試注入）"),
        "{out}"
    );
    assert!(err.contains("撤銷失敗（測試注入）"), "{err}");
    assert_eq!(t.service().hold_state_now(), HoldState::Held, "殘留仍在");
    assert!(j.get_key("setup").is_none() && j.get_key("recovered_autostart_hold").is_none(), "{out}");
}

// ---- B10 ----------------------------------------------------------------------------------------

fn install_journal_check(t: &TestEnv) -> Option<PyValue> {
    let (_, out, _) = t.run(&["doctor"]);
    json(&out)["checks"].as_array().unwrap().iter().find(|c| c["check"] == "install_journal").cloned()
}

fn lock_path(t: &TestEnv) -> PathBuf {
    t.install_root().join(".install.lock")
}

#[test]
fn i506_doctor_reports_the_journal() {
    // 進行中：別的行程持有安裝鎖。
    let t = interrupted("windows-task", "stop_supervisor:after_hold").with_install_lock_holder();
    let check = install_journal_check(&t).expect("journal 存在必須有 install_journal 項目");
    assert_eq!(check["ok"], true, "{check:?}");
    assert!(check["detail"].as_str().unwrap().contains("進行中"), "{check:?}");

    // 可解析、沒有人持有安裝鎖：說明中斷的步驟與完整路徑，修法是 `serialwrap setup`。
    let t = interrupted("windows-task", "stop_supervisor:after_hold");
    assert!(lock_path(&t).exists(), "前提：鎖檔已存在");
    let before = std::fs::read(journal_path(&t)).unwrap();
    let check = install_journal_check(&t).expect("journal 存在必須有 install_journal 項目");
    assert_eq!(check["ok"], false, "{check:?}");
    let detail = check["detail"].as_str().unwrap();
    assert!(detail.contains(&journal_path(&t).display().to_string()), "{check:?}");
    assert!(detail.contains("stop_supervisor"), "{check:?}");
    assert!(check["fix"].as_str().unwrap().contains("`serialwrap setup`"), "{check:?}");
    assert!(lock_path(&t).exists() && t.install_lock_available(), "探測後鎖檔狀態不變且已釋放");
    assert_eq!(std::fs::read(journal_path(&t)).unwrap(), before, "doctor 不得動 journal");
    // 鎖檔不存在時不得建立。
    std::fs::remove_file(lock_path(&t)).unwrap();
    assert!(install_journal_check(&t).is_some());
    assert!(!lock_path(&t).exists(), "doctor 不得建立鎖檔");

    // 無法解析：修法是 hint 的處理步驟。
    let t = interrupted("windows-task", "stop_supervisor:after_hold");
    let before = damage_journal(&t, Damage::Zeros);
    let check = install_journal_check(&t).expect("journal 存在必須有 install_journal 項目");
    assert_eq!(check["ok"], false, "{check:?}");
    let fix = check["fix"].as_str().unwrap();
    for marker in STEP_MARKERS {
        assert!(fix.contains(marker), "fix 缺少「{marker}」：{fix}");
    }
    assert!(check["detail"].as_str().unwrap().contains(&journal_path(&t).display().to_string()), "{check:?}");
    assert_eq!(std::fs::read(journal_path(&t)).unwrap(), before);

    // 沒有 journal、有殘留的暫停設定。
    let t = orphan_env("systemd-user");
    let check = install_journal_check(&t).expect("有殘留必須有 install_journal 項目");
    assert_eq!(check["ok"], false, "{check:?}");
    let fix = check["fix"].as_str().unwrap();
    assert!(fix.contains("serialwrap setup") && !fix.contains("--with-sudo"), "{check:?}");
    let t = orphan_env("systemd-system");
    let check = install_journal_check(&t).expect("有殘留必須有 install_journal 項目");
    assert!(check["fix"].as_str().unwrap().contains("serialwrap setup --with-sudo"), "{check:?}");

    // 沒有 journal、沒有殘留：沒有這一項。
    for mode in ["systemd-user", "windows-task", "on-demand"] {
        let t = installed_env(mode);
        assert!(install_journal_check(&t).is_none(), "{mode}：一般安裝不得出現 install_journal");
    }
}

// ---- R01～R04：issue 510 復原沿用 --with-sudo、hint 與 doctor 說明 -----------------------------------

/// 復原完成、本次交易開始之後的第一個中斷點：rc 137 代表復原已經走完。
const AFTER_RECOVERY: &str = "safety_check:after_effect";

const SUDO_ACTIONS: [&str; 4] = ["hold_autostart", "release_autostart", "start", "set_enabled"];

/// R01(a)／R02(a)：systemd-user 在暫停後中斷（測試台無法註冊 systemd-system 的既有安裝，以 systemd-user 檢查旗標）。
fn user_mode_journal(entry: &str) -> TestEnv {
    let t = interrupted("systemd-user", "stop_supervisor:after_hold").with_crash_at(AFTER_RECOVERY);
    if entry == "installed" { t.with_installed_entry_exe() } else { t }
}

/// R01(b)／R02(b)：on-demand 升級並切換到 systemd-system（第一次執行就帶 `--system --with-sudo`），
/// 在 start_and_verify 已有效果之後中斷。
fn system_mode_journal() -> TestEnv {
    let mut t = upgrade_env("on-demand").with_systemd(true).with_crash_at("start_and_verify:started");
    let (rc, out, _) = t.run_from_bundle(&["setup", "--system", "--with-sudo"]);
    assert_eq!(rc, 137, "前提：中斷注入必須留下交易 journal：{out}");
    t.clear_crash();
    assert!(journal_path(&t).exists(), "前提：journal 必須存在");
    let t = t.with_crash_at(AFTER_RECOVERY);
    let text = std::fs::read_to_string(journal_path(&t)).unwrap();
    assert!(text.contains("systemd-system"), "前提：journal 必須牽涉 systemd-system：{text}");
    // 中斷時所有 daemon 行程都已經結束。
    t.rpc().stop_endpoint(&t.default_socket());
    t.with_procs(Vec::new())
}

/// 這次執行新增、與 sudo 有關的服務紀錄（名稱、是否帶 sudo）。復原之後的一般 setup 從 install 開始重新登記監管項，
/// 那之後的紀錄不屬於復原，不計入。
fn new_sudo_records(t: &TestEnv, before: usize) -> Vec<(String, bool)> {
    t.service()
        .actions()
        .into_iter()
        .skip(before)
        .take_while(|a| a.1 != "install")
        .filter(|a| SUDO_ACTIONS.iter().any(|name| a.1.starts_with(name)))
        .map(|a| (a.1, a.2))
        .collect()
}

fn recovery_records(t: &TestEnv, argv: &[&str], before_len: usize) -> Vec<(String, bool)> {
    // 復原之後會接著處理本次的升級；以 safety_check 之後的中斷注入截斷，讓紀錄只剩復原期間的動作。
    let (rc, out, err) = t.run(argv);
    // rc 2 只允許出現在復原之後的動作（例如 rollback 沒有 previous）；復原本身必須成功。
    assert!(rc == 0 || rc == 137 || rc == 2, "{argv:?}：{rc} {out} / {err}");
    if rc == 2 {
        let recovered = dict(&json(&out), "recovered_journal").clone();
        assert!(b(&recovered, "ok") && !b(&recovered, "journal_kept"), "{argv:?}：復原必須成功：{out}");
    }
    if rc == 0 {
        assert!(!journal_path(t).exists(), "{argv:?}：復原後不得留下 journal：{out}");
    }
    new_sudo_records(t, before_len)
}

/// 三種 (a) 的入口與 (b)，各回傳（標籤、journal 環境、argv 的基礎部分）。
fn recovery_cases() -> Vec<(&'static str, TestEnv, Vec<&'static str>)> {
    vec![
        ("bundle setup", user_mode_journal("bundle"), vec!["setup"]),
        ("installed setup", user_mode_journal("installed"), vec!["setup"]),
        ("installed rollback", user_mode_journal("installed"), vec!["setup", "--rollback"]),
        ("systemd-system setup", system_mode_journal(), vec!["setup"]),
    ]
}

#[test]
fn i510_recovery_uses_with_sudo() {
    for (label, t, base) in recovery_cases() {
        let before = t.service().actions().len();
        let mut argv = base.clone();
        argv.push("--with-sudo");
        let records = recovery_records(&t, &argv, before);
        assert!(!records.is_empty(), "{label}：必須有復原動作：{:?}", t.service().actions());
        for (name, sudo) in &records {
            assert!(*sudo, "{label}：{name} 必須帶 sudo：{records:?}");
        }
    }
}

#[test]
fn i510_recovery_without_the_flag_is_unchanged() {
    for (label, t, base) in recovery_cases() {
        let before = t.service().actions().len();
        let records = recovery_records(&t, &base, before);
        assert!(!records.is_empty(), "{label}：必須有復原動作：{:?}", t.service().actions());
        for (name, sudo) in &records {
            assert!(!*sudo, "{label}：沒有 --with-sudo 時 {name} 不得帶 sudo：{records:?}");
        }
    }
    // 動作順序與帶旗標時相同。
    for ((label, with_flag, base), (_, without, _)) in recovery_cases().into_iter().zip(recovery_cases()) {
        let mut argv = base.clone();
        argv.push("--with-sudo");
        let before = with_flag.service().actions().len();
        let flagged: Vec<String> = recovery_records(&with_flag, &argv, before).into_iter().map(|r| r.0).collect();
        let before = without.service().actions().len();
        let plain: Vec<String> = recovery_records(&without, &base, before).into_iter().map(|r| r.0).collect();
        assert_eq!(flagged, plain, "{label}：動作順序必須相同");
    }
}

fn needs_sudo_failure() -> ServiceResult {
    ServiceResult {
        ok: false,
        mode: "systemd-system".into(),
        action: "stop".into(),
        rc: Some(1),
        stdout: None,
        stderr: None,
        error_code: Some("NEEDS_SUDO"),
        hint: Some("需要 root（測試注入）".into()),
        phase: None,
    }
}

const SUDO_SENTENCE: &str = "--with-sudo";

#[test]
fn i510_hint_names_with_sudo() {
    // systemd-system 的 journal、沒有加旗標：hint 與 stderr 都要說明。
    let t = system_mode_journal();
    let before = std::fs::read(journal_path(&t)).unwrap();
    t.service().respond(needs_sudo_failure());
    let (rc, out, err) = t.run(&["setup"]);
    let j = json(&out);
    assert_eq!((rc, s(&j, "phase")), (2, "install_recover"), "前提：復原必須失敗：{out}");
    let hint = s(&j, "hint");
    assert!(hint.contains("重跑同一個命令"), "前提：屬於重跑即可的原因：{hint}");
    assert!(hint.contains(SUDO_SENTENCE), "hint 必須說明加 --with-sudo 重跑：{hint}");
    assert!(err.contains(SUDO_SENTENCE), "stderr 必須有同一段說明：{err}");
    assert_eq!(std::fs::read(journal_path(&t)).unwrap(), before, "journal 必須逐位元組不變");

    // 已加 --with-sudo 仍失敗（其他錯誤）：沒有這一句。
    let t = system_mode_journal();
    let mut other = needs_sudo_failure();
    other.error_code = Some("INTERNAL_ERROR");
    t.service().respond(other);
    let (rc, out, err) = t.run(&["setup", "--with-sudo"]);
    let j = json(&out);
    assert_eq!((rc, s(&j, "phase")), (2, "install_recover"), "前提：復原必須失敗：{out}");
    assert!(s(&j, "hint").contains("重跑同一個命令"), "{out}");
    assert!(!s(&j, "hint").contains(SUDO_SENTENCE), "已加旗標時不得再叫人加：{out}");
    assert!(!err.contains(SUDO_SENTENCE), "{err}");

    // systemd-user 的 journal：沒有這一句。
    let t = user_mode_journal("bundle");
    let mut failure = needs_sudo_failure();
    failure.mode = "systemd-user".into();
    t.service().respond(failure);
    let (rc, out, err) = t.run(&["setup"]);
    let j = json(&out);
    assert_eq!((rc, s(&j, "phase")), (2, "install_recover"), "前提：復原必須失敗：{out}");
    assert!(s(&j, "hint").contains("重跑同一個命令"), "{out}");
    assert!(!s(&j, "hint").contains(SUDO_SENTENCE), "{out}");
    assert!(!err.contains(SUDO_SENTENCE), "{err}");
}

#[test]
fn i510_doctor_names_with_sudo() {
    let t = system_mode_journal();
    assert!(!t.install_lock_available() || lock_path(&t).exists(), "前提：沒有人持有安裝鎖");
    let check = install_journal_check(&t).expect("journal 存在必須有 install_journal 項目");
    assert_eq!(check["ok"], false, "{check:?}");
    assert!(check["detail"].as_str().unwrap().contains("start_and_verify"), "前提：journal 可解析：{check:?}");
    assert!(check["fix"].as_str().unwrap().contains("serialwrap setup --with-sudo"), "{check:?}");

    let t = user_mode_journal("bundle");
    let check = install_journal_check(&t).expect("journal 存在必須有 install_journal 項目");
    assert_eq!(check["ok"], false, "{check:?}");
    let fix = check["fix"].as_str().unwrap();
    assert!(fix.contains("`serialwrap setup`") && !fix.contains("--with-sudo"), "{check:?}");
}
