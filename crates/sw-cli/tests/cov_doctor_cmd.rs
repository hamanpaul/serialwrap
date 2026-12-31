//! 0.5.3 覆蓋補測（sw-cli 二）：`doctor_cmd` 的 manifest 結構驗證（含 Stage 3 退役形狀）、
//! profile 模板欄位與 bootloader prompt 比較、WAL／Python／多開／WSL／Windows exclude_coms 與版本配對。

mod support;

use std::path::Path;
use std::sync::Arc;

use support::*;
use sw_cli::doctor_cmd::{
    compare_profile_template_fields, profile_template_asset_errors_are_unavailable,
    ProfileTemplateComparisonStatus,
};
use sw_pal::fs_ops::{FileLockGuard, FsOps, LinkKind};
use sw_pal::traits::{FsRead, PalError, PalErrorKind, PalResult};
use sw_proto::pyjson::PyValue;

fn find_check<'a>(checks: &'a [PyValue], name: &str) -> &'a PyValue {
    checks
        .iter()
        .find(|item| item.get_key("check").and_then(|v| match v {
            PyValue::Str(s) => Some(s.as_str()),
            _ => None,
        }) == Some(name))
        .unwrap_or_else(|| panic!("找不到 doctor 檢查項 {name:?}：{checks:?}"))
}

fn base_manifest_json(stage: &str, extra_daemon: &str, extra_sup: &str) -> String {
    let h = "a".repeat(64);
    format!(
        r#"{{
  "schema_version": 1,
  "bundle_version": "0.5.3",
  "stage": "{stage}",
  "created_at": "2026-10-01T00:00:00Z",
  "target": "x86_64-unknown-linux-gnu",
  "git_revision": "abc1234",
  "contract_revision": "1",
  "components": {{
    "cli": {{"implementation":"rust","version":"0.5.3","git_revision":"abc1234","path":"bin/serialwrap","sha256":"{h}"}},
    "daemon": {{
      "implementation":"rust","version":"0.5.3","git_revision":"abc1234",
      "launcher":{{"path":"bin/serialwrapd","sha256":"{h}"}},
      "entry":["py/bin/python3","-m","sw_core.daemon"],
      "runtime":{{"path":"py/bin/python3","python_version":"3.12.0","sha256":"{h}"}},
      "package":{{"name":"serialwrap","version":"0.5.3","wheel_sha256":null,"tree_sha256":"{h}"}}
      {extra_daemon}
    }},
    "python_cli_delegate": {{"entry":["py/bin/python3","-I","delegate.py"],"tree_sha256":"{h}"}},
    "assets": {{"skill_sha256":"{h}","skill_windows_sha256":"{h}","profiles_sha256":"{h}"}},
    "supervisor": {{"default_mode":"systemd-user","definition_sha256":"{h}"{extra_sup}}}
  }},
  "pairing": {{"rule":"exact","cli_version":"0.5.3","daemon_version":"0.5.3"}}
}}"#
    )
}

fn retired_manifest_json() -> String {
    let h = "b".repeat(64);
    format!(
        r#"{{
  "schema_version": 1,
  "bundle_version": "0.5.3",
  "stage": "3",
  "created_at": "2026-10-01T00:00:00Z",
  "target": "x86_64-unknown-linux-gnu",
  "git_revision": "abc1234",
  "contract_revision": "1",
  "retirement": {{"python_daemon": "removed"}},
  "components": {{
    "cli": {{"implementation":"rust","version":"0.5.3","git_revision":"abc1234","path":"bin/serialwrap","sha256":"{h}"}},
    "daemon": {{
      "implementation":"rust","version":"0.5.3","git_revision":"abc1234",
      "launcher":{{"path":"bin/serialwrapd","sha256":"{h}"}}
    }},
    "assets": {{"skill_sha256":"{h}","skill_windows_sha256":"{h}","profiles_sha256":"{h}"}},
    "supervisor": {{"default_mode":"systemd-user","definition_sha256":"{h}"}}
  }},
  "pairing": {{"rule":"exact","cli_version":"0.5.3","daemon_version":"0.5.3"}}
}}"#
    )
}

fn doctor_with_manifest_bytes(bytes: &[u8]) -> PyValue {
    let t = TestEnv::posix();
    let mp = t.home().join("m.json");
    t.write_file(&mp, bytes);
    let t = t.with_var("SERIALWRAP_RELEASE_MANIFEST", &mp.to_string_lossy());
    let (_, out, _) = t.run(&["doctor"]);
    json(&out)
}

// ---- compare_profile_template_fields 純函式與 getters ---------------------------------

#[test]
fn compare_profile_template_fields_covers_all_statuses_and_getters() {
    let c_missing_asset = compare_profile_template_fields(None, Some("profiles: {}"));
    assert_eq!(c_missing_asset.comparison_status(), "unavailable");
    assert_eq!(c_missing_asset.reason(), Some("asset_missing"));
    assert!(c_missing_asset.compared_templates().is_empty());

    let c_bad_asset_yaml = compare_profile_template_fields(Some("profiles: [broken"), Some("profiles: {}"));
    assert_eq!(c_bad_asset_yaml.reason(), Some("asset_yaml"));

    let c_bad_asset_struct = compare_profile_template_fields(Some("- not-a-map\n"), Some("profiles: {}"));
    assert_eq!(c_bad_asset_struct.reason(), Some("asset_structure"));

    let c_bad_asset_profiles = compare_profile_template_fields(Some("profiles: [1]\n"), Some("profiles: {}"));
    assert_eq!(c_bad_asset_profiles.reason(), Some("asset_structure"));

    let c_not_mat = compare_profile_template_fields(Some("profiles:\n  p:\n    a: 1\n"), None);
    assert_eq!(c_not_mat.comparison_status(), "not_materialized");
    assert_eq!(c_not_mat.reason(), Some("live_not_found"));

    let c_bad_live_yaml =
        compare_profile_template_fields(Some("profiles:\n  p:\n    a: 1\n"), Some("profiles: [broken"));
    assert_eq!(c_bad_live_yaml.reason(), Some("live_yaml"));

    let c_bad_live_struct =
        compare_profile_template_fields(Some("profiles:\n  p:\n    a: 1\n"), Some("profiles: 123\n"));
    assert_eq!(c_bad_live_struct.reason(), Some("live_structure"));

    let c_asset_tpl_nondict = compare_profile_template_fields(
        Some("profiles:\n  p: scalar\n"),
        Some("profiles:\n  p:\n    a: 1\n"),
    );
    assert_eq!(c_asset_tpl_nondict.reason(), Some("asset_structure"));

    let c_live_tpl_nondict = compare_profile_template_fields(
        Some("profiles:\n  p:\n    a: 1\n"),
        Some("profiles:\n  p: scalar\n"),
    );
    assert_eq!(c_live_tpl_nondict.reason(), Some("live_structure"));

    let c_no_common = compare_profile_template_fields(
        Some("profiles:\n  a:\n    x: 1\n"),
        Some("profiles:\n  b:\n    x: 1\n"),
    );
    assert_eq!(c_no_common.comparison_status(), "no_common_templates");
    assert_eq!(c_no_common.reason(), Some("no_common_templates"));

    let c_matched = compare_profile_template_fields(
        Some("profiles:\n  a:\n    x: 1\n"),
        Some("profiles:\n  a:\n    x: null\n    extra: 2\n"),
    );
    assert_eq!(c_matched.comparison_status(), "matched");
    assert_eq!(c_matched.compared_templates(), &["a"]);
    assert_eq!(c_matched.reason(), None);

    let c_drift = compare_profile_template_fields(
        Some("profiles:\n  a:\n    x: 1\n    y: 2\n"),
        Some("profiles:\n  a:\n    x: 1\n"),
    );
    assert_eq!(c_drift.comparison_status(), "missing_fields");
    assert_eq!(c_drift.compared_templates(), &["a"]);
    assert_eq!(c_drift.missing_fields().get("a").unwrap(), &vec!["y".to_string()]);

    assert!(profile_template_asset_errors_are_unavailable(None));
    assert!(profile_template_asset_errors_are_unavailable(Some(&[0xff, 0xfe])));
    assert!(profile_template_asset_errors_are_unavailable(Some(b"profiles: [broken")));
    let _ = ProfileTemplateComparisonStatus::Matched;
}

// ---- manifest 驗證、退役形狀、parse_only_rejection_key 與 fingerprint_rejected ----------

#[test]
fn doctor_manifest_validation_reports_exact_keys_for_legacy_strict_and_retired_failures() {
    // 1) 非 UTF-8、非物件 JSON、無法讀取
    let j_utf8 = doctor_with_manifest_bytes(&[0xff, 0xfe]);
    let vp_utf8 = find_check(j_utf8["checks"].as_array().unwrap(), "version_pairing");
    assert!(s(vp_utf8, "detail").contains("unreadable"), "{vp_utf8:?}");

    let j_root = doctor_with_manifest_bytes(b"[1, 2, 3]");
    let vp_root = find_check(j_root["checks"].as_array().unwrap(), "version_pairing");
    assert!(s(vp_root, "detail").contains("invalid release manifest: root"), "{vp_root:?}");

    let t_unr = TestEnv::posix().with_fs_fault_read_suffix("m.json");
    let mp = t_unr.home().join("m.json");
    t_unr.write_file(&mp, b"{}");
    let t_unr = t_unr.with_var("SERIALWRAP_RELEASE_MANIFEST", &mp.to_string_lossy());
    let (_, out_unr, _) = t_unr.run(&["doctor"]);
    let j_unr = json(&out_unr);
    let vp_unr = find_check(j_unr["checks"].as_array().unwrap(), "version_pairing");
    assert!(s(vp_unr, "detail").contains("unreadable"), "{vp_unr:?}");

    // 2) Windows current-release.json 損壞 → parse_failure_key 回 unreadable（不得誤報 schema_version）
    let tw_cur = TestEnv::windows()
        .with_install_root()
        .with_installed_entry_exe();
    tw_cur.write_file(&tw_cur.root().current_file, b"{broken-current");
    let (_, out_cur, _) = tw_cur.run(&["doctor"]);
    let j_cur = json(&out_cur);
    let vp_cur = find_check(j_cur["checks"].as_array().unwrap(), "version_pairing");
    assert!(s(vp_cur, "detail").contains("unreadable"), "{vp_cur:?}");

    // 3) parse_only_rejection_key：state_schema 非字串、code_fingerprint 格式錯/非字串、task_xml_template_sha256 格式錯/非字串、fallback unreadable
    let strict_cases = [
        (base_manifest_json("1", r#","state_schema":123"#, ""), "components.daemon.state_schema"),
        (base_manifest_json("1", r#","code_fingerprint":"SHORT""#, ""), "components.daemon.code_fingerprint"),
        (base_manifest_json("1", r#","code_fingerprint":999"#, ""), "components.daemon.code_fingerprint"),
        (base_manifest_json("1", "", r#","task_xml_template_sha256":"BAD""#), "components.supervisor.task_xml_template_sha256"),
        (base_manifest_json("1", "", r#","task_xml_template_sha256":999"#), "components.supervisor.task_xml_template_sha256"),
    ];
    for (text, expected_key) in strict_cases {
        let j = doctor_with_manifest_bytes(text.as_bytes());
        let vp = find_check(j["checks"].as_array().unwrap(), "version_pairing");
        assert!(
            s(vp, "detail").contains(expected_key),
            "預期 {expected_key}：{vp:?}"
        );
    }

    // 4) validate_manifest 各失敗分支：schema_version、缺頂層鍵、非 dict 中間鍵、空字串葉、空 list 葉、非字串 wheel_sha256、pairing.rule
    let base = base_manifest_json("1", "", "");
    let legacy_cases = [
        (base.replace("\"schema_version\": 1", "\"schema_version\": 2"), "schema_version"),
        (base.replace("\"bundle_version\": \"0.5.3\",", ""), "bundle_version"),
        (base.replace("\"components\": {", "\"components\": \"bad\", \"_drop\": {"), "components"),
        (base.replace("\"bundle_version\": \"0.5.3\"", "\"bundle_version\": \"   \""), "bundle_version"),
        (base.replace("\"entry\":[\"py/bin/python3\",\"-m\",\"sw_core.daemon\"]", "\"entry\":[]"), "components.daemon.entry"),
        (base.replace("\"wheel_sha256\":null", "\"wheel_sha256\":123"), "components.daemon.package.wheel_sha256"),
        (base.replace("\"rule\":\"exact\"", "\"rule\":\"loose\""), "pairing.rule"),
    ];
    for (text, expected_key) in legacy_cases {
        let j = doctor_with_manifest_bytes(text.as_bytes());
        let vp = find_check(j["checks"].as_array().unwrap(), "version_pairing");
        assert!(
            s(vp, "detail").contains(expected_key),
            "預期 {expected_key}：{vp:?}"
        );
    }

    // 5) validate_retired_manifest 各失敗分支（schema_version、缺鍵、retirement 多鍵/錯值、stage!=3、daemon impl!=rust、禁止鍵、空字串、pairing.rule）
    let ret = retired_manifest_json();
    let retired_cases = [
        (ret.replace("\"schema_version\": 1", "\"schema_version\": 2"), "schema_version"),
        (ret.replace("\"bundle_version\": \"0.5.3\",", ""), "bundle_version"),
        (ret.replace("\"python_daemon\": \"removed\"", "\"python_daemon\": \"removed\", \"extra\": 1"), "retirement"),
        (ret.replace("\"python_daemon\": \"removed\"", "\"python_daemon\": \"kept\""), "retirement.python_daemon"),
        (ret.replace("\"stage\": \"3\"", "\"stage\": \"2\""), "stage"),
        (ret.replace("\"implementation\":\"rust\",\"version\":\"0.5.3\",\"git_revision\":\"abc1234\",\n      \"launcher\"", "\"implementation\":\"python\",\"version\":\"0.5.3\",\"git_revision\":\"abc1234\",\n      \"launcher\""), "components.daemon.implementation"),
        (ret.replace("\"assets\": {", "\"python_cli_delegate\": {}, \"assets\": {"), "components.python_cli_delegate"),
        (ret.replace("\"bundle_version\": \"0.5.3\"", "\"bundle_version\": \"\""), "bundle_version"),
        (ret.replace("\"rule\":\"exact\"", "\"rule\":\"loose\""), "pairing.rule"),
    ];
    for (text, expected_key) in retired_cases {
        let j = doctor_with_manifest_bytes(text.as_bytes());
        let vp = find_check(j["checks"].as_array().unwrap(), "version_pairing");
        assert!(
            s(vp, "detail").contains(expected_key),
            "retired 預期 {expected_key}：{vp:?}"
        );
    }
}

// ---- doctor 各項環境檢查分支 ----------------------------------------------------------

struct ListDirFailFs {
    inner: Arc<dyn FsOps>,
    fail_suffix: String,
}
impl FsRead for ListDirFailFs {
    fn read(&self, p: &Path) -> PalResult<Vec<u8>> { self.inner.read(p) }
    fn exists(&self, p: &Path) -> bool { self.inner.exists(p) }
    fn is_dir(&self, p: &Path) -> bool { self.inner.is_dir(p) }
    fn is_file(&self, p: &Path) -> bool { self.inner.is_file(p) }
    fn list_dir(&self, p: &Path) -> PalResult<Vec<String>> {
        if p.to_string_lossy().replace('\\', "/").ends_with(&self.fail_suffix) {
            return Err(PalError::plain(PalErrorKind::PermissionDenied, "denied"));
        }
        self.inner.list_dir(p)
    }
}
impl FsOps for ListDirFailFs {
    fn atomic_write(&self, p: &Path, d: &[u8], m: Option<u32>) -> PalResult<()> { self.inner.atomic_write(p, d, m) }
    fn atomic_replace_preserving_metadata(&self, p: &Path, d: &[u8]) -> PalResult<()> { self.inner.atomic_replace_preserving_metadata(p, d) }
    fn write_file(&self, p: &Path, d: &[u8]) -> PalResult<()> { self.inner.write_file(p, d) }
    fn mkdirs(&self, p: &Path) -> PalResult<()> { self.inner.mkdirs(p) }
    fn replace(&self, f: &Path, t: &Path) -> PalResult<()> { self.inner.replace(f, t) }
    fn remove_file(&self, p: &Path) -> PalResult<()> { self.inner.remove_file(p) }
    fn remove_dir(&self, p: &Path) -> PalResult<()> { self.inner.remove_dir(p) }
    fn copy_preserving(&self, f: &Path, t: &Path) -> PalResult<()> { self.inner.copy_preserving(f, t) }
    fn copy_preserving_owner_group(&self, f: &Path, t: &Path) -> PalResult<()> { self.inner.copy_preserving_owner_group(f, t) }
    fn sync_file(&self, p: &Path) -> PalResult<()> { self.inner.sync_file(p) }
    fn copy_tree(&self, f: &Path, t: &Path) -> PalResult<()> { self.inner.copy_tree(f, t) }
    fn remove_tree(&self, p: &Path) -> PalResult<()> { self.inner.remove_tree(p) }
    fn read_link(&self, p: &Path) -> PalResult<Option<std::path::PathBuf>> { self.inner.read_link(p) }
    fn set_mode(&self, p: &Path, m: u32) -> PalResult<()> { self.inner.set_mode(p, m) }
    fn sync_dir(&self, p: &Path) -> PalResult<()> { self.inner.sync_dir(p) }
    fn symlink_file(&self, l: &Path, t: &Path) -> PalResult<()> { self.inner.symlink_file(l, t) }
    fn symlink_or_copy_dir(&self, l: &Path, t: &Path) -> PalResult<LinkKind> { self.inner.symlink_or_copy_dir(l, t) }
    fn file_lock_exclusive(&self, p: &Path, b: bool) -> PalResult<FileLockGuard> { self.inner.file_lock_exclusive(p, b) }
}

#[test]
fn doctor_covers_wal_types_python_errors_other_installs_wsl_devices_and_profile_checks() {
    // 1) WAL unhealthy（無具體理由 → REASON_UNKNOWN）、recreated_count BigInt / float / bool / str 轉型、
    //    daemon_code_current 遇到非字串 code_fingerprint、WSL systemd=true/false、which_all 空與多版本
    let t1 = TestEnv::posix()
        .with_wsl(true)
        .with_systemd(true)
        .with_which_all("serialwrap", &[])
        .with_var("HOME", "")
        .with_var("SERIALWRAP_BY_ID_DIR", "~tester/missing-by-id")
        .with_rpc_ok_default("health.ping", r#"{"ok":true,"pong":true,"code_fingerprint":123}"#)
        .with_rpc_ok_default(
            "health.status",
            r#"{"ok":true,"version":"   ","wal":{"healthy":false,"wal_dir_exists":true,"wal_dir_writable":true,"current_seq":"0","write_failures":0.0,"recreated_count":99999999999999999999999999999999999999}}"#,
        );
    // 線上 default.yaml：缺少 bootloader_prompts（觸發 check_profile_bootloader_prompts ok=false）且缺頂層欄位
    t1.write_file(
        &t1.config_dir().join("profiles/default.yaml"),
        b"profiles:\n  prpl-template:\n    platform: prpl\n",
    );
    let (_, out1, _) = t1.run(&["doctor"]);
    let j1 = json(&out1);
    let checks1 = j1["checks"].as_array().unwrap();
    let wal1 = find_check(checks1, "wal_writable");
    assert!(!b(wal1, "ok"));
    assert!(s(wal1, "detail").contains("異常：未知"), "{wal1:?}");
    let wsl1 = find_check(checks1, "wsl_systemd");
    assert!(b(wsl1, "ok"));
    let other1 = find_check(checks1, "other_serialwrap_installs");
    assert!(b(other1, "ok"));
    let bp1 = find_check(checks1, "profile_bootloader_prompts");
    assert!(!b(bp1, "ok"), "prpl-template 缺 bootloader_prompts 應標為 false：{bp1:?}");
    let dev1 = find_check(checks1, "devices");
    assert_eq!(s(dev1, "detail"), "0");

    // 2) WAL healthy 且 recreated_count 為正、current_seq 為 bool/float/str、by-id 目錄 list_dir 失敗、
    //    WSL systemd=false、profile_template_fields 讀取失敗與非 UTF-8、endpoint_reachable 解析失敗
    let t2 = TestEnv::posix()
        .with_wsl(true)
        .with_systemd(false)
        .with_config("socket_path: 999\n")
        .with_which_all("serialwrap", &["/bin/a", "/bin/b"])
        .with_command(&["/bin/a", "--version"], 0, "serialwrap 0.5.3\n", "")
        .with_command(&["/bin/b", "--version"], 1, "", "err")
        .with_fs_wrapper(|inner| {
            Arc::new(ListDirFailFs {
                inner,
                fail_suffix: "/by-id".into(),
            })
        })
        .with_fs_fault_read_suffix("default.yaml");
    t2.write_file(&t2.config_dir().join("profiles/default.yaml"), b"profiles: {}");
    let (_, out2, _) = t2.run(&["doctor"]);
    let checks2 = json(&out2)["checks"].as_array().unwrap().clone();
    assert!(!b(find_check(&checks2, "wsl_systemd"), "ok"));
    assert!(!b(find_check(&checks2, "other_serialwrap_installs"), "ok"));
    assert!(b(find_check(&checks2, "endpoint_reachable"), "ok"));
    assert!(!b(find_check(&checks2, "devices"), "ok"));
    let ptf2 = find_check(&checks2, "profile_template_fields");
    assert!(!b(ptf2, "ok"));
    assert_eq!(s(ptf2, "reason"), "live_unreadable");

    // 3) profile_template_fields：非 UTF-8 線上檔（live_encoding）與無共同 template（no_common_templates）
    let t3 = TestEnv::posix();
    t3.write_file(&t3.config_dir().join("profiles/default.yaml"), &[0xff, 0xfe]);
    let (_, out3, _) = t3.run(&["doctor"]);
    let j3 = json(&out3);
    let ptf3 = find_check(j3["checks"].as_array().unwrap(), "profile_template_fields");
    assert_eq!(s(ptf3, "reason"), "live_encoding");

    let t4 = TestEnv::posix();
    t4.write_file(
        &t4.config_dir().join("profiles/default.yaml"),
        b"profiles:\n  only-custom:\n    platform: linux\n",
    );
    let (_, out4, _) = t4.run(&["doctor"]);
    let j4 = json(&out4);
    let ptf4 = find_check(j4["checks"].as_array().unwrap(), "profile_template_fields");
    assert_eq!(s(ptf4, "comparison_status"), "no_common_templates");

    // 4) python runtime 回傳非數字版本（version_at_least=false）與非 0 退出碼（unrunnable）
    let t5 = TestEnv::posix().with_doctor_bundle("not-a-semver");
    let (_, out5, _) = t5.run(&["doctor"]);
    let j5 = json(&out5);
    let py5 = find_check(j5["checks"].as_array().unwrap(), "python");
    assert!(!b(py5, "ok"));
    assert_eq!(s(py5, "detail"), "not-a-semver");

    let t6 = TestEnv::posix();
    let rt_path = t6.bundle_dir().join("py").join("bin").join("python3").display().to_string();
    let t6 = t6
        .with_command(
            &[
                &rt_path,
                "-I",
                "-B",
                "-c",
                sw_cli::doctor_cmd::RUNTIME_PROBE_CODE,
            ],
            0,
            r#"[[2,"","crash"],[0,"6.0.1\n",""]]"#,
            "",
        )
        .with_doctor_bundle("3.12.0");
    let (_, out6, _) = t6.run(&["doctor"]);
    let j6 = json(&out6);
    let py6 = find_check(j6["checks"].as_array().unwrap(), "python");
    assert!(!b(py6, "ok"));
    assert!(s(py6, "detail").contains("rc=2"), "{py6:?}");

    // 5) Windows doctor：windows.exclude_coms 排除手動指定 COM，以及 WAL healthy + recreated_count + version_pairing mismatch
    let tw = TestEnv::windows()
        .with_config("windows:\n  exclude_coms:\n    - COM9\n")
        .with_fake_registry(sw_pal::fakes::FakeRegistry::new(
            vec![("\\Device\\Serial0", "COM3"), ("\\Device\\Serial1", "COM9")],
            &[],
        ))
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "health.status",
            r#"{"ok":true,"version":"0.0.1","wal":{"healthy":true,"wal_dir":"C:\\wal","current_seq":true,"recreated_count":2}}"#,
        )
        .with_doctor_bundle("3.12.0");
    tw.write_file(
        &tw.config_dir().join("profiles/default.yaml"),
        b"profiles: [not-a-map]\n",
    );
    let (_, out_w, _) = tw.run(&["doctor"]);
    let checks_w = json(&out_w)["checks"].as_array().unwrap().clone();
    let dev_w = find_check(&checks_w, "devices");
    assert!(b(dev_w, "ok"));
    assert!(s(dev_w, "detail").contains("COM3") && s(dev_w, "detail").contains("排除 1"), "{dev_w:?}");
    let wal_w = find_check(&checks_w, "wal_writable");
    assert!(b(wal_w, "ok"));
    assert!(s(wal_w, "detail").contains("自癒重建 2 次"), "{wal_w:?}");
    let vp_w = find_check(&checks_w, "version_pairing");
    assert!(!b(vp_w, "ok"));
    assert!(s(vp_w, "detail").contains("daemon_version"), "{vp_w:?}");
}

#[test]
fn y3_retired_manifest_never_runs_python_and_keeps_runtime_check_order() {
    let t = TestEnv::posix();
    let manifest = t.home().join("retired.json");
    t.write_file(&manifest, retired_manifest_json().as_bytes());
    let t = t.with_var("SERIALWRAP_RELEASE_MANIFEST", &manifest.to_string_lossy());
    let (_, out, _) = t.run(&["doctor"]);
    let doc = json(&out);
    let checks = doc["checks"].as_array().unwrap();
    assert_eq!(s(&checks[0], "check"), "python");
    assert_eq!(s(&checks[1], "check"), "pyyaml");
    for check in &checks[..2] {
        assert_eq!(s(check, "detail"), "python daemon retired");
        assert!(b(check, "ok") && b(check, "advisory"));
    }
    assert!(!t.calls().iter().any(|args| args.iter().any(|arg| arg == "-I" || arg.contains("python"))), "Y3：不得啟動 Python runtime 檢查");
}

#[test]
fn windows_retired_bundle_does_not_check_pyserial() {
    // 不含 Python daemon 的安裝包沒有 daemon runtime；Windows 不得再檢查 pyserial（它不是 advisory，會讓 doctor 失敗）。
    let t = TestEnv::windows().with_fake_registry(sw_pal::fakes::FakeRegistry::new(vec![], &[])).with_doctor_bundle("3.12.7");
    t.write_file(&t.bundle_dir().join("release-manifest.json"), retired_manifest_json().as_bytes());
    let (_, out, _) = t.run(&["doctor"]);
    let doc = json(&out);
    let checks = doc["checks"].as_array().unwrap();
    assert!(checks.iter().all(|c| c["check"] != "pyserial"), "{checks:?}");
    for name in ["python", "pyyaml"] {
        assert_eq!(s(find_check(checks, name), "detail"), "python daemon retired");
    }
}
