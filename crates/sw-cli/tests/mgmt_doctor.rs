//! P4-T13 `doctor` 全部檢查原生與 version_pairing（SC-25）失敗測試。
mod support;

use std::fs;
use std::process::Command;
use std::time::Duration;

use support::*;
use sw_cli::doctor_cmd::{PYSERIAL_CODE, PYYAML_CODE, PY_VERSION_CODE};
use sw_pal::fakes::FakeRegistry;
use sw_pal::proc_scan::{DaemonProc, ProcIdentity};
use sw_pal::PalErrorKind;
use sw_proto::pyjson::{PyDict, PyValue};
use tempfile::tempdir;

/// 固定修復提示（07 §7.3／Task 13 步驟 1：runtime 無法定位或無法執行）。
const FIX_REINSTALL: &str = "重新安裝發佈組合（serialwrap setup）";
const DOCTOR_INSTALLED_FP: &str = "111111111111";
const DOCTOR_STALE_FP: &str = "222222222222";
const FIX_DAEMON_CODE_CURRENT: &str = "serialwrap service restart（或 serialwrap setup，指紋不符時會自動重啟 systemd 服務；on-demand 模式：serialwrap daemon stop 後 serialwrap daemon start）；serialwrap daemon status 的 code_path 可看 daemon 載入的是哪份安裝";

/// 測試用 daemon runtime 絕對 argv 首項（與 doctor 執行時一致）。
fn runtime_path(t: &TestEnv) -> String {
    t.bundle_dir()
        .join("py")
        .join("bin")
        .join("python3")
        .to_string_lossy()
        .into_owned()
}

/// `TestEnv::posix()` 下 doctor 以 POSIX 旗標（Python `posixpath.join`）接上 `default.yaml`；
/// Linux 主機與 `Path::join` 相同，Windows 主機模擬 POSIX 時分隔符為 `/`（profile 目錄本身仍為主機路徑）。
fn posix_flavor_profile_path(t: &TestEnv) -> String {
    format!("{}/default.yaml", t.config_dir().join("profiles").display())
}

trait PyDictExt {
    fn contains_key(&self, k: &str) -> bool;
}

impl PyDictExt for PyDict {
    fn contains_key(&self, k: &str) -> bool {
        self.0.contains_key(k)
    }
}

trait AsDict {
    fn as_dict(&self) -> &PyDict;
}

impl AsDict for PyValue {
    fn as_dict(&self) -> &PyDict {
        match self {
            PyValue::Dict(d) => d,
            other => panic!("expected dict, got {other:?}"),
        }
    }
}

trait GetKey {
    fn get_key(&self, key: &str) -> Option<&PyValue>;
}

impl GetKey for PyValue {
    fn get_key(&self, key: &str) -> Option<&PyValue> {
        match self {
            PyValue::Dict(d) => d.get(key),
            _ => None,
        }
    }
}

impl GetKey for PyDict {
    fn get_key(&self, key: &str) -> Option<&PyValue> {
        self.get(key)
    }
}

impl<T: GetKey> GetKey for &T {
    fn get_key(&self, key: &str) -> Option<&PyValue> {
        (**self).get_key(key)
    }
}

fn list<'a>(val: &'a (impl GetKey + ?Sized), key: &str) -> &'a [PyValue] {
    match val.get_key(key) {
        Some(PyValue::List(l)) => l.as_slice(),
        other => panic!("expected list at key {key}, got {other:?}"),
    }
}

fn s<'a>(val: &'a (impl GetKey + ?Sized), key: &str) -> &'a str {
    match val.get_key(key) {
        Some(PyValue::Str(s)) => s.as_str(),
        other => panic!("expected str at key {key}, got {other:?}"),
    }
}

fn b(val: &(impl GetKey + ?Sized), key: &str) -> bool {
    match val.get_key(key) {
        Some(PyValue::Bool(b)) => *b,
        other => panic!("expected bool at key {key}, got {other:?}"),
    }
}

fn find_check<'a>(doc: &'a PyValue, name: &str) -> &'a PyDict {
    list(doc, "checks")
        .iter()
        .map(|c| c.as_dict())
        .find(|d| s(d, "check") == name)
        .unwrap_or_else(|| panic!("check {name} not found in output"))
}

fn doctor_code_current_env(
    windows: bool,
    installed_fingerprint: Option<&str>,
    ping_response: Option<&str>,
) -> (TestEnv, String) {
    let t = if windows {
        TestEnv::windows()
            .with_fake_registry(FakeRegistry::new(vec![], &[]))
            .with_doctor_bundle("3.12.7")
    } else {
        TestEnv::posix().with_doctor_bundle("3.12.7")
    };
    let endpoint = if windows {
        "tcp://127.0.0.1:48701".to_string()
    } else {
        format!("{}/doctor.sock", t.run_dir().display())
    };
    let t = t.with_config(&format!("socket_path: {endpoint}\n"));
    if let Some(fingerprint) = installed_fingerprint {
        let manifest_path = t.bundle_dir().join("release-manifest.json");
        let manifest = std::fs::read_to_string(&manifest_path).expect("測試 manifest 應可讀");
        let marker = "\"state_schema\":\"python-state-v0\"";
        assert!(manifest.contains(marker), "測試 manifest 欄位形狀改變");
        let updated = manifest.replace(
            marker,
            &format!("{marker},\"code_fingerprint\":\"{fingerprint}\""),
        );
        t.write_file(&manifest_path, updated.as_bytes());
    }
    let t = match ping_response {
        Some(response) => t
            .with_rpc_ok(&endpoint, "health.ping", response)
            .with_rpc_ok(
                &endpoint,
                "health.status",
                &format!(
                    r#"{{"ok":true,"pid":1234,"version":"{}"}}"#,
                    sw_cli::CLI_VERSION
                ),
            ),
        None => t.with_rpc_refused(&endpoint),
    };
    (t, endpoint)
}

#[test]
fn linux_check_order_and_advisory_stamp() {
    let t = TestEnv::posix().with_doctor_bundle("3.12.7");
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let names: Vec<String> = list(&doc, "checks")
        .iter()
        .map(|c| s(c.as_dict(), "check").to_string())
        .collect();
    assert_eq!(
        names,
        [
            "python",
            "pyyaml",
            "serialwrap_on_path",
            "serialwrapd_on_path",
            "other_serialwrap_installs",
            "dialout",
            "serialwrap_minicom_on_path",
            "jq_on_path",
            "minicom_on_path",
            "systemd",
            "supervision_mode",
            "single_daemon",
            "endpoint_reachable",
            "daemon_code_current",
            "wal_dir",
            "wal_writable",
            "profile_bootloader_prompts",
            "profile_template_fields",
            "devices",
            "wsl_systemd",
            "version_pairing"
        ]
    );
    for c in list(&doc, "checks") {
        let d = c.as_dict();
        let expect_adv = sw_cli::doctor_cmd::DOCTOR_ADVISORY_CHECKS.contains(&s(d, "check"));
        assert_eq!(b(d, "advisory"), expect_adv, "{}", s(d, "check"));
        if b(d, "ok") && d.contains_key("fix") {
            assert_eq!(s(d, "fix"), "");
        }
        if s(d, "check") == "version_pairing" {
            // 與 Python 基線（sw_core/doctor_cmd.py `_check_version_pairing`）相同：version_pairing 帶 fix（ok 時為 ""）。
            assert!(d.contains_key("fix") && d.contains_key("mismatches"));
        }
    }
}

#[test]
fn doctor_bundle_python_probes_disable_bytecode_writes() {
    let t = TestEnv::windows()
        .with_fake_registry(FakeRegistry::new(vec![], &[]))
        .with_doctor_bundle("3.12.7");
    let runtime = runtime_path(&t);
    let t = t
        .with_command(
            &[runtime.as_str(), "-I", "-c", sw_cli::doctor_cmd::PY_VERSION_CODE],
            0,
            "3.12.7\n",
            "",
        )
        .with_command(
            &[runtime.as_str(), "-I", "-c", sw_cli::doctor_cmd::PYYAML_CODE],
            0,
            "6.0.1\n",
            "",
        )
        .with_command(
            &[runtime.as_str(), "-I", "-c", sw_cli::doctor_cmd::PYSERIAL_CODE],
            0,
            "3.5\n",
            "",
        );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0, "doctor 應完成：{out}");
    let probes: Vec<Vec<String>> = t
        .calls()
        .into_iter()
        .filter(|argv| argv.first().is_some_and(|program| program == &runtime))
        .collect();
    assert!(!probes.is_empty(), "doctor 應呼叫 bundle Python runtime");
    assert!(
        probes.iter().all(|argv| argv.iter().any(|arg| arg == "-B")),
        "每個 bundle Python probe 都必須禁寫 bytecode：{probes:?}"
    );
}

#[test]
fn overall_ok_ignores_advisory_failures_only() {
    let t = TestEnv::posix()
        .with_doctor_bundle("3.12.7")
        .all_required_ok()
        .with_which_missing("jq");
    let doc1 = json(&t.run(&["doctor"]).1);
    assert!(b(&doc1, "ok"));
    let t2 = TestEnv::posix()
        .with_doctor_bundle("3.12.7")
        .all_required_ok()
        .without_group("dialout");
    let doc2 = json(&t2.run(&["doctor"]).1);
    assert!(!b(&doc2, "ok"));
}

#[test]
fn windows_check_order() {
    // devices（Windows）需要 SERIALCOMM 登錄檢視；未配置時替身會 panic（support 契約），此處給空登錄。
    let t = TestEnv::windows()
        .with_fake_registry(FakeRegistry::new(vec![], &[]))
        .with_doctor_bundle("3.12.7");
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let names: Vec<String> = list(&doc, "checks")
        .iter()
        .map(|c| s(c.as_dict(), "check").to_string())
        .collect();
    assert_eq!(
        names,
        [
            "python",
            "pyyaml",
            "pyserial",
            "serialwrap_on_path",
            "serialwrapd_on_path",
            "other_serialwrap_installs",
            "supervision_mode",
            "daemon_endpoint",
            "daemon_code_current",
            "wal_dir",
            "wal_writable",
            "profile_bootloader_prompts",
            "profile_template_fields",
            "devices",
            "version_pairing"
        ]
    );
    for c in list(&doc, "checks") {
        let d = c.as_dict();
        let expect_adv = sw_cli::doctor_cmd::DOCTOR_ADVISORY_CHECKS_WIN.contains(&s(d, "check"));
        assert_eq!(b(d, "advisory"), expect_adv, "{}", s(d, "check"));
        if b(d, "ok") && d.contains_key("fix") {
            assert_eq!(s(d, "fix"), "");
        }
        if s(d, "check") == "version_pairing" {
            // 與 Python 基線（sw_core/doctor_cmd.py `_check_version_pairing`）相同：version_pairing 帶 fix（ok 時為 ""）。
            assert!(d.contains_key("fix") && d.contains_key("mismatches"));
        }
    }
}

#[test]
fn windows_stage2_bundle_does_not_require_pyserial_and_keeps_version_pairing() {
    let t = TestEnv::windows()
        .with_fake_registry(FakeRegistry::new(vec![], &[]))
        .with_doctor_bundle("3.12.7");
    let manifest_path = t.bundle_dir().join("release-manifest.json");
    let manifest = std::fs::read_to_string(&manifest_path).expect("測試 manifest 應可讀");
    let stage2 = manifest
        .replace("\"stage\":\"1A\"", "\"stage\":\"rust-2\"")
        .replace("\"implementation\":\"python\"", "\"implementation\":\"rust\"")
        .replacen(
            "\"state_schema\":\"python-state-v0\"",
            "\"state_schema\":\"python-state-v0\",\"code_fingerprint\":\"abcdef012345\"",
            1,
        );
    assert_ne!(stage2, manifest);
    t.write_file(&manifest_path, stage2.as_bytes());

    let endpoint = TestEnv::win_endpoint();
    let health = format!(
        r#"{{"ok":true,"pid":1234,"version":"{}","code_fingerprint":"abcdef012345"}}"#,
        sw_cli::CLI_VERSION
    );
    let t = t
        .with_rpc_ok(endpoint, "health.ping", r#"{"ok":true}"#)
        .with_rpc_ok(endpoint, "health.status", &health);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0, "{out}");
    let doc = json(&out);
    let names: Vec<String> = list(&doc, "checks")
        .iter()
        .map(|c| s(c.as_dict(), "check").to_string())
        .collect();
    assert!(names.contains(&"python".to_string()));
    assert!(names.contains(&"pyyaml".to_string()));
    assert!(!names.contains(&"pyserial".to_string()));
    assert!(names.contains(&"version_pairing".to_string()));
    assert!(b(find_check(&doc, "version_pairing"), "ok"));
}

#[test]
fn s1m241_doctor_daemon_code_current_matrix() {
    for windows in [false, true] {
        let matching_ping = format!(r#"{{"ok":true,"code_fingerprint":"{DOCTOR_INSTALLED_FP}"}}"#);
        let (t, endpoint) =
            doctor_code_current_env(windows, Some(DOCTOR_INSTALLED_FP), Some(&matching_ping));
        let (rc, out, _) = t.run(&["--bench", "must-not-route-doctor", "doctor"]);
        assert_eq!(rc, 0);
        let doc = json(&out);
        let check = find_check(&doc, "daemon_code_current");
        assert!(b(check, "ok"));
        assert!(b(check, "advisory"));
        assert_eq!(
            s(check, "detail"),
            format!("daemon 與目前安裝的程式碼相同（code {DOCTOR_INSTALLED_FP}）")
        );
        assert_eq!(s(check, "fix"), "");
        assert!(t.rpc().request_count(&endpoint, "health.ping") > 0);
        // 前兩筆為一般與本項 endpoint resolver 的 0.2 s 探測；C8 Y3：health 查詢本身固定 2 s。
        let expected_timeouts = vec![0.2, 0.2, 2.0, 2.0, 2.0, 0.2, 2.0];
        assert_eq!(
            t.rpc().timeouts_s(),
            expected_timeouts,
            "health.ping 固定逾時並沿用本機 config endpoint"
        );

        for (daemon_fingerprint, shown) in [
            (Some(DOCTOR_STALE_FP), DOCTOR_STALE_FP),
            (None, "未回報（升級前的舊版 daemon）"),
        ] {
            let response = match daemon_fingerprint {
                Some(fingerprint) => {
                    format!(r#"{{"ok":true,"code_fingerprint":"{fingerprint}"}}"#)
                }
                None => r#"{"ok":true}"#.to_string(),
            };
            let (t, endpoint) =
                doctor_code_current_env(windows, Some(DOCTOR_INSTALLED_FP), Some(&response));
            let (rc, out, _) = t.run(&["--bench", "must-not-route-doctor", "doctor"]);
            assert_eq!(rc, 0);
            let doc = json(&out);
            let check = find_check(&doc, "daemon_code_current");
            assert!(!b(check, "ok"));
            assert!(b(check, "advisory"));
            assert_eq!(
                s(check, "detail"),
                format!("daemon 載入的程式碼（code {shown}）與目前安裝的（code {DOCTOR_INSTALLED_FP}）不同")
            );
            assert_eq!(s(check, "fix"), FIX_DAEMON_CODE_CURRENT);
            assert!(t.rpc().request_count(&endpoint, "health.ping") > 0);
        }

        let (t, endpoint) = doctor_code_current_env(windows, Some(DOCTOR_INSTALLED_FP), None);
        let (rc, out, _) = t.run(&["--bench", "must-not-route-doctor", "doctor"]);
        assert_eq!(rc, 0);
        let doc = json(&out);
        let check = find_check(&doc, "daemon_code_current");
        assert!(b(check, "ok"));
        assert!(b(check, "advisory"));
        assert_eq!(s(check, "detail"), "daemon 未在跑或無法連線，略過");
        assert_eq!(s(check, "fix"), "");
        assert!(t.rpc().connect_count(&endpoint) > 0);

        let stale_ping = format!(r#"{{"ok":true,"code_fingerprint":"{DOCTOR_STALE_FP}"}}"#);
        let (t, endpoint) = doctor_code_current_env(windows, None, Some(&stale_ping));
        let (rc, out, _) = t.run(&["--bench", "must-not-route-doctor", "doctor"]);
        assert_eq!(rc, 0);
        let doc = json(&out);
        let check = find_check(&doc, "daemon_code_current");
        assert!(b(check, "ok"));
        assert!(b(check, "advisory"));
        assert_eq!(s(check, "detail"), "本行程無法計算程式碼指紋，略過");
        assert_eq!(s(check, "fix"), "");
        assert!(t.rpc().request_count(&endpoint, "health.ping") > 0);
    }
}

#[test]
fn s1m241_doctor_code_current_uses_resolved_endpoint() {
    for windows in [false, true] {
        let t = if windows {
            TestEnv::windows()
                .with_fake_registry(FakeRegistry::new(vec![], &[]))
                .with_doctor_bundle("3.12.7")
        } else {
            TestEnv::posix().with_doctor_bundle("3.12.7")
        };
        let configured_endpoint = "/tmp/serialwrap-dead.sock";
        let resolved_endpoint = if windows {
            TestEnv::win_endpoint().to_string()
        } else {
            t.default_socket()
        };
        let t = t.with_config(&format!("socket_path: {configured_endpoint}\n"));
        let manifest_path = t.bundle_dir().join("release-manifest.json");
        let manifest = std::fs::read_to_string(&manifest_path).expect("測試 manifest 應可讀");
        let marker = "\"state_schema\":\"python-state-v0\"";
        assert!(manifest.contains(marker), "測試 manifest 欄位形狀改變");
        let updated = manifest.replace(
            marker,
            &format!("{marker},\"code_fingerprint\":\"{DOCTOR_INSTALLED_FP}\""),
        );
        t.write_file(&manifest_path, updated.as_bytes());
        let stale_ping = format!(r#"{{"ok":true,"code_fingerprint":"{DOCTOR_STALE_FP}"}}"#);
        let version = format!(r#"{{"ok":true,"version":"{}"}}"#, sw_cli::CLI_VERSION);
        let t = t
            .with_rpc_refused(configured_endpoint)
            .with_rpc_ok(&resolved_endpoint, "health.ping", &stale_ping)
            .with_rpc_ok(&resolved_endpoint, "health.status", &version);

        let (rc, out, _) = t.run(&["doctor"]);
        assert_eq!(rc, 0);
        let doc = json(&out);
        let check = find_check(&doc, "daemon_code_current");
        assert!(
            !b(check, "ok"),
            "必須從解析後的 canonical endpoint 取得舊指紋"
        );
        assert!(b(check, "advisory"));
        assert_eq!(
            s(check, "detail"),
            format!(
                "daemon 載入的程式碼（code {DOCTOR_STALE_FP}）與目前安裝的（code {DOCTOR_INSTALLED_FP}）不同"
            )
        );
        assert_eq!(s(check, "fix"), FIX_DAEMON_CODE_CURRENT);
        assert!(t.rpc().request_count(&resolved_endpoint, "health.ping") > 0);
        assert_eq!(t.rpc().request_count(configured_endpoint, "health.ping"), 0);
    }
}

#[test]
fn s1m241_doctor_code_mismatch_is_advisory() {
    let t = TestEnv::posix()
        .with_doctor_bundle("3.12.7")
        .all_required_ok();
    let manifest_path = t.bundle_dir().join("release-manifest.json");
    let manifest = std::fs::read_to_string(&manifest_path).expect("測試 manifest 應可讀");
    let marker = "\"state_schema\":\"python-state-v0\"";
    assert!(manifest.contains(marker), "測試 manifest 欄位形狀改變");
    let updated = manifest.replace(
        marker,
        &format!("{marker},\"code_fingerprint\":\"{DOCTOR_INSTALLED_FP}\""),
    );
    t.write_file(&manifest_path, updated.as_bytes());
    let endpoint = t.default_socket();
    let stale_ping = format!(r#"{{"ok":true,"code_fingerprint":"{DOCTOR_STALE_FP}"}}"#);
    let t = t.with_rpc_ok(&endpoint, "health.ping", &stale_ping);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    assert!(b(&doc, "ok"), "advisory mismatch 不得拉低整體 doctor ok");
    let check = find_check(&doc, "daemon_code_current");
    assert!(!b(check, "ok"));
    assert!(b(check, "advisory"));
    assert!(list(&doc, "checks")
        .iter()
        .all(|item| b(item.as_dict(), "ok") || b(item.as_dict(), "advisory")));
}

#[test]
fn other_installs_single() {
    let t = TestEnv::posix().with_which_all("serialwrap", &["/bin/serialwrap"]);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "other_serialwrap_installs");
    assert!(b(check, "ok"));
    assert_eq!(s(check, "detail"), "僅偵測到目前這份");
    assert!(!t
        .calls()
        .iter()
        .any(|cmd| cmd.contains(&"--version".to_string())));
}

#[test]
fn other_installs_multi_versions_differ() {
    let t = TestEnv::posix()
        .with_which_all("serialwrap", &["/a/serialwrap", "/b/serialwrap"])
        .with_command(&["/a/serialwrap", "--version"], 0, "serialwrap 0.3.2\n", "")
        .with_command(&["/b/serialwrap", "--version"], 0, "serialwrap 0.4.0\n", "");
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "other_serialwrap_installs");
    assert!(!b(check, "ok"));
    assert_eq!(
        s(check, "detail"),
        "/a/serialwrap=serialwrap 0.3.2；/b/serialwrap=serialwrap 0.4.0"
    );
    // `--version` 探測為固定 2.0 s（不讀 --timeout／--retries）。
    let version_timeouts: Vec<_> = t
        .calls()
        .iter()
        .zip(t.sysenv_timeouts())
        .filter(|(argv, _)| argv.last().map(String::as_str) == Some("--version"))
        .map(|(_, timeout)| timeout)
        .collect();
    assert_eq!(version_timeouts.len(), 2);
    assert!(version_timeouts
        .iter()
        .all(|timeout| *timeout == Some(Duration::from_secs(2))));
}

#[test]
fn single_daemon_multi_open() {
    let p1 = DaemonProc {
        pid: 1001,
        socket: None,
        tree: vec![ProcIdentity {
            pid: 1001,
            start_ticks: None,
        }],
    };
    let p2 = DaemonProc {
        pid: 1002,
        socket: None,
        tree: vec![ProcIdentity {
            pid: 1002,
            start_ticks: None,
        }],
    };
    let t = TestEnv::posix().with_procs(vec![p1, p2]);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "single_daemon");
    assert!(!b(check, "ok"));
    assert_eq!(s(check, "detail"), "2 個 serialwrapd 在跑（偵測到多開）");
}

#[test]
fn endpoint_reachable_no_daemons() {
    let t = TestEnv::posix().with_procs(vec![]);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "endpoint_reachable");
    assert!(b(check, "ok"));
    let ep = t.default_socket();
    assert_eq!(
        s(check, "detail"),
        format!("未偵測到執行中的 serialwrapd（on-demand 模式正常）；本 client 解析到 {ep}（來源：預設（SOCKET_PATH，受 SERIALWRAP_STATE_DIR/XDG 環境變數影響））")
    );
}

#[test]
fn endpoint_reachable_tcp_always_alive_posix() {
    let p1 = DaemonProc {
        pid: 1001,
        socket: Some("tcp://127.0.0.1:1".into()),
        tree: vec![ProcIdentity {
            pid: 1001,
            start_ticks: None,
        }],
    };
    let t = TestEnv::posix()
        // runtime config 的鍵為 socket_path（runtime_config.py `socket_path()`）；原 fixture 寫成 socket 而未被讀取。
        .with_config("socket_path: tcp://127.0.0.1:1\n")
        .with_procs(vec![p1]);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "endpoint_reachable");
    assert!(b(check, "ok"));
    assert!(s(check, "detail").contains("可連上執行中 daemon"));
}

#[test]
fn endpoint_reachable_unreachable() {
    let p1 = DaemonProc {
        pid: 1001,
        socket: Some("/run/other2.sock".into()),
        tree: vec![ProcIdentity {
            pid: 1001,
            start_ticks: None,
        }],
    };
    let p2 = DaemonProc {
        pid: 1002,
        socket: Some("/run/other1.sock".into()),
        tree: vec![ProcIdentity {
            pid: 1002,
            start_ticks: None,
        }],
    };
    let t = TestEnv::posix().with_procs(vec![p1, p2]);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "endpoint_reachable");
    assert!(!b(check, "ok"));
    assert!(s(check, "detail")
        .contains("連不上；目前執行中 daemon 綁在 /run/other1.sock、/run/other2.sock"));
}

#[test]
fn wal_dir_mismatch() {
    let t = TestEnv::posix().with_var("SERIALWRAP_WAL_DIR", "/a");
    let ep = t.default_socket();
    let t = t.with_rpc_ok(
        &ep,
        "health.status",
        r#"{"ok":true,"wal_path":"/b/raw.wal.ndjson"}"#,
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "wal_dir");
    assert!(!b(check, "ok"));
    assert_eq!(
        s(check, "detail"),
        "daemon 實際生效 WAL_DIR=/b，與 shell SERIALWRAP_WAL_DIR=/a 不一致"
    );
    assert!(
        s(check, "fix").contains("config.yaml")
            && s(check, "fix").contains("wal_dir"),
        "修正建議必須指向 config.yaml 的 wal_dir"
    );
    assert!(
        !s(check, "fix").contains("Environment=SERIALWRAP_WAL_DIR"),
        "不得再要求手動改 systemd unit Environment"
    );
}

#[test]
fn wal_dir_config_mismatch_is_reported() {
    let t = TestEnv::posix().with_config("wal_dir: ../audit/wal\n");
    let ep = t.default_socket();
    let daemon_dir = t.state_dir().join("wal");
    let t = t.with_rpc_ok(
        &ep,
        "health.status",
        &health_status_wal_path(&daemon_dir.join("raw.wal.ndjson").display().to_string()),
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "wal_dir");
    assert!(!b(check, "ok"), "daemon 未採用 config wal_dir 時 doctor 必須失敗");
    assert!(
        s(check, "detail").contains("config.yaml wal_dir"),
        "{}",
        s(check, "detail")
    );
    assert!(
        s(check, "fix").contains("config.yaml")
            && s(check, "fix").contains("wal_dir")
    );

    let windows_match = TestEnv::windows()
        .with_config("wal_dir: 'C:\\Audit\\Wal'\n")
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "health.status",
            &health_status_wal_path(r"\\?\c:/audit/wal/raw.wal.ndjson"),
        );
    let (rc, out, _) = windows_match.run(&["doctor"]);
    assert_eq!(rc, 0, "{out}");
    let windows_doc = json(&out);
    let windows_check = find_check(&windows_doc, "wal_dir");
    assert!(
        b(windows_check, "ok"),
        "Windows 的大小寫、分隔符與 verbatim prefix 不得造成誤報：{}",
        s(windows_check, "detail")
    );

    let windows_drive_mismatch = TestEnv::windows()
        .with_config("wal_dir: 'D:\\Audit\\Wal'\n")
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "health.status",
            &health_status_wal_path(r"C:\audit\wal\raw.wal.ndjson"),
        );
    let (rc, out, _) = windows_drive_mismatch.run(&["doctor"]);
    assert_eq!(rc, 0, "{out}");
    let windows_doc = json(&out);
    let windows_check = find_check(&windows_doc, "wal_dir");
    assert!(
        !b(windows_check, "ok"),
        "Windows 不得在比對時忽略不同磁碟機：{}",
        s(windows_check, "detail")
    );

    // BC-17：doctor 正式入口須核對 config 複本固化後的路徑、編輯後再改回的路徑，
    // 以及 daemon 與 doctor 工作目錄不同時的實際生效路徑。
    let copied_config = TestEnv::posix()
        .with_config("wal_dir: /isolated/system-config/archive/wal\n");
    assert_doctor_wal_dir(
        copied_config,
        "/isolated/system-config/archive/wal",
        true,
        "system config 複本重啟後固化的絕對 WAL 目錄",
    );

    let edited_and_restored_config = TestEnv::posix()
        .with_config("wal_dir: /isolated/user-config/archive/wal\n");
    assert_doctor_wal_dir(
        edited_and_restored_config,
        "/isolated/user-config/archive/wal",
        true,
        "user config 的 wal_dir 編輯後再改回",
    );

    let different_working_directories = TestEnv::posix()
        .with_var("SERIALWRAP_WAL_DIR", "/isolated/doctor-cwd/wal");
    assert_doctor_wal_dir(
        different_working_directories,
        "/isolated/daemon-cwd/wal",
        false,
        "daemon 與 doctor 工作目錄不同時的相對 WAL_DIR",
    );
}

fn assert_doctor_wal_dir(
    t: TestEnv,
    daemon_wal_dir: &str,
    expected_ok: bool,
    scenario: &str,
) {
    let endpoint = t.default_socket();
    let wal_path = format!("{}/raw.wal.ndjson", daemon_wal_dir.trim_end_matches('/'));
    let t = t.with_rpc_ok(
        &endpoint,
        "health.status",
        &health_status_wal_path(&wal_path),
    );
    let (rc, out, err) = t.run(&["doctor"]);
    assert_eq!(rc, 0, "{scenario}：stdout={out} stderr={err}");
    let doc = json(&out);
    let check = find_check(&doc, "wal_dir");
    assert_eq!(
        b(check, "ok"),
        expected_ok,
        "{scenario}：{}",
        s(check, "detail")
    );
}

#[test]
fn wal_dir_comparison_resolves_symlink_before_dotdot() {
    assert_wal_dir_comparison_link_kind(false);
}

#[test]
fn wal_dir_comparison_copy_fallback_matches_path() {
    assert_wal_dir_comparison_link_kind(true);
}

fn assert_wal_dir_comparison_link_kind(force_copy: bool) {
    let path_flavor = sw_pal::native().caps.path_flavor;
    let t = match path_flavor {
        sw_pal::PalPathFlavor::Posix => TestEnv::posix(),
        sw_pal::PalPathFlavor::Windows => TestEnv::windows(),
    };
    let root = t
        .config_dir()
        .parent()
        .expect("config_dir parent")
        .to_path_buf();
    let project = root.join("vault/project");
    let config_link = root.join("linked-config");
    let actual = root.join("wal");
    let symlink_target = root.join("vault/wal");
    fs::create_dir_all(&project).expect("建立 config 實體目錄");
    fs::create_dir_all(&actual).expect("建立錯誤候選 WAL 目錄");
    fs::create_dir_all(&symlink_target).expect("建立 symlink 目標 WAL 目錄");
    fs::write(actual.join("wal-path-oracle"), "doctor-cwd")
        .expect("寫入 doctor 路徑標記");
    fs::write(symlink_target.join("wal-path-oracle"), "config-symlink")
        .expect("寫入 symlink 路徑標記");
    fs::write(project.join("config.yaml"), "wal_dir: ../wal\n").expect("寫入 config.yaml");
    let link_kind = if force_copy {
        fs::create_dir_all(&config_link).expect("建立 config 目錄複本");
        fs::copy(
            project.join("config.yaml"),
            config_link.join("config.yaml"),
        )
        .expect("複製 config.yaml");
        sw_pal::fs_ops::LinkKind::Copied
    } else {
        t.with_cli_ctx(|ctx| {
            ctx.p
                .fs
                .symlink_or_copy_dir(&config_link, &project)
                .expect("建立 config 目錄 symlink／複本")
        })
    };
    let doctor_cwd_marker = fs::read_to_string(actual.join("wal-path-oracle"))
        .expect("讀取 doctor cwd 候選目錄標記");
    let config_symlink_marker = fs::read_to_string(symlink_target.join("wal-path-oracle"))
        .expect("讀取 config symlink 候選目錄標記");
    assert_ne!(
        doctor_cwd_marker, config_symlink_marker,
        "兩個候選目錄的 fixture 標記必須可區分"
    );
    let config_path_marker = fs::read_to_string(config_link.join("../wal/wal-path-oracle"))
        .expect("以宿主檔案系統觀察 config symlink 與 .. 的解析結果");
    let daemon_path_marker = fs::read_to_string(actual.join("wal-path-oracle"))
        .expect("讀取 daemon 實際 WAL 目錄標記");
    let filesystem_match = config_path_marker == daemon_path_marker;
    let expected_filesystem_match = match path_flavor {
        sw_pal::PalPathFlavor::Posix => link_kind == sw_pal::fs_ops::LinkKind::Copied,
        sw_pal::PalPathFlavor::Windows => true,
    };
    assert_eq!(
        filesystem_match,
        expected_filesystem_match,
        "oracle 結果需符合宿主平台路徑語意；path_flavor={path_flavor:?} link_kind={link_kind:?}"
    );
    let t = t.with_var(
        "SERIALWRAP_CONFIG",
        &config_link.join("config.yaml").display().to_string(),
    );
    let ep = t.default_socket();
    let t = t.with_rpc_ok(
        &ep,
        "health.status",
        &health_status_wal_path(&actual.join("raw.wal.ndjson").display().to_string()),
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "wal_dir");
    assert_eq!(
        b(check, "ok"),
        filesystem_match,
        "doctor 必須符合檔案系統標記觀察到的 symlink 與 `..` 結果；link_kind={link_kind:?}"
    );
}

#[test]
fn wal_dir_relative_daemon_path_is_not_resolved_from_doctor_cwd() {
    const CHILD: &str = "SW_I304_DOCTOR_CWD_CHILD";
    const DAEMON_WAL: &str = "SW_I304_DAEMON_WAL_DIR";
    if std::env::var_os(CHILD).is_none() {
        let daemon_root = tempdir().expect("建立 daemon 隔離目錄");
        let doctor_root = tempdir().expect("建立 doctor 隔離目錄");
        let daemon_wal = daemon_root.path().join("wal");
        let doctor_wal = doctor_root.path().join("wal");
        fs::create_dir_all(&daemon_wal).expect("建立 daemon 實際 WAL 目錄");
        fs::create_dir_all(&doctor_wal).expect("建立 doctor cwd 下的同名目錄");
        assert_ne!(daemon_wal, doctor_wal, "兩個隔離 WAL 目錄必須是不同實體路徑");

        let output = Command::new(std::env::current_exe().expect("取得測試執行檔"))
            .args([
                "--exact",
                "wal_dir_relative_daemon_path_is_not_resolved_from_doctor_cwd",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env(DAEMON_WAL, &daemon_wal)
            .current_dir(doctor_root.path())
            .output()
            .expect("在 doctor 工作目錄啟動隔離測試行程");
        assert!(
            output.status.success(),
            "doctor 必須拒絕以自身 cwd 解讀 daemon 的相對 WAL 路徑；stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }

    let daemon_wal = std::path::PathBuf::from(
        std::env::var_os(DAEMON_WAL).expect("daemon 實際 WAL 目錄"),
    );
    let doctor_wal = std::env::current_dir()
        .expect("取得 doctor 工作目錄")
        .join("wal");
    assert_ne!(daemon_wal, doctor_wal, "daemon 與 doctor cwd 的 WAL 目錄必須不同");

    let t = TestEnv::posix().with_config(&format!("wal_dir: {}\n", doctor_wal.display()));
    let ep = t.default_socket();
    let t = t.with_rpc_ok(
        &ep,
        "health.status",
        r#"{"ok":true,"wal_path":"wal/raw.wal.ndjson"}"#,
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "wal_dir");
    assert!(
        !b(check, "ok"),
        "daemon 相對 wal_path 不得依 doctor cwd 比對成相同目錄：{}",
        s(check, "detail")
    );
}

#[test]
fn wal_writable_unhealthy_reasons() {
    let t = TestEnv::posix();
    let ep = t.default_socket();
    let payload = r#"{"ok":true,"wal":{"healthy":false,"wal_dir":"/wal/test","wal_dir_exists":true,"wal_dir_writable":false,"current_seq":5,"wal_file_exists":false,"write_failures":2,"last_write_error":"E"}}"#;
    let t = t.with_rpc_ok(&ep, "health.status", payload);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "wal_writable");
    assert!(!b(check, "ok"));
    assert_eq!(
        s(check, "detail"),
        "WAL 目錄 /wal/test 異常：目錄不可寫；已寫過 5 筆紀錄但現行 WAL 檔不存在；append 失敗 2 次（最後一次：E）"
    );
}

#[test]
fn wal_writable_recreated_suffix() {
    let t = TestEnv::posix();
    let ep = t.default_socket();
    let payload = r#"{"ok":true,"wal":{"healthy":true,"wal_dir":"/wal/test","current_seq":10,"recreated_count":2}}"#;
    let t = t.with_rpc_ok(&ep, "health.status", payload);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "wal_writable");
    assert!(b(check, "ok"));
    assert!(s(check, "detail").ends_with("；曾自癒重建 2 次（消失期間的紀錄無法復原）"));
}

#[test]
fn bootloader_prompts_drift() {
    let t = TestEnv::posix();
    let live_path = t.config_dir().join("profiles").join("default.yaml");
    t.write_file(
        &live_path,
        b"profiles:\n  brcm-template:\n    platform: broadcom\n",
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "profile_bootloader_prompts");
    assert!(!b(check, "ok"));
    assert_eq!(
        s(check, "detail"),
        format!(
            "線上 {} 的 brcm-template 缺 bootloader_prompts（出貨資產有）",
            posix_flavor_profile_path(&t)
        )
    );
}

#[test]
fn bootloader_prompts_not_materialized() {
    let t = TestEnv::posix();
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "profile_bootloader_prompts");
    assert!(b(check, "ok"));
    assert_eq!(
        s(check, "detail"),
        format!(
            "線上 profile 未物化（{}），略過",
            posix_flavor_profile_path(&t)
        )
    );
}

#[test]
fn profile_template_fields_drift() {
    let t = TestEnv::posix();
    let live_path = t.config_dir().join("profiles").join("default.yaml");
    t.write_file(
        &live_path,
        b"profiles:\n  prpl-template:\n    platform: prpl\n    prompt_regex: \"x\"\n    login_regex: \"\"\n    password_regex: \"\"\n    ready_probe: \"\"\n    uart: {}\n",
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "profile_template_fields");
    assert!(!b(check, "ok"));
    assert!(b(check, "advisory"));
    assert_eq!(s(check, "comparison_status"), "missing_fields");
    assert_eq!(
        check.get_key("missing_fields"),
        Some(&PyValue::Dict(PyDict::from_pairs(vec![(
            "prpl-template".into(),
            PyValue::List(vec![
                PyValue::Str("boot_done_regex".into()),
                PyValue::Str("bootloader_prompts".into()),
                PyValue::Str("timeout_recovery_keys".into()),
            ]),
        )])))
    );
    assert_eq!(
        check.get_key("compared_templates"),
        Some(&PyValue::List(vec![PyValue::Str("prpl-template".into())]))
    );
    assert_eq!(check.get_key("reason"), Some(&PyValue::Null));
    let detail = s(check, "detail");
    assert_eq!(
        detail,
        format!(
            "線上 {} 的共同 template 缺出貨資產已有的頂層欄位：prpl-template（boot_done_regex、bootloader_prompts、timeout_recovery_keys）",
            posix_flavor_profile_path(&t)
        )
    );
    assert!(s(check, "fix").contains("p290 的受控補欄例外由 setup 處理"));
    assert_eq!(
        list(&doc, "checks")
            .iter()
            .filter(|item| s(item, "check") == "profile_template_fields")
            .count(),
        1
    );
}

#[test]
fn profile_template_fields_matches_shipped_asset() {
    let t = TestEnv::posix();
    let live_path = t.config_dir().join("profiles").join("default.yaml");
    let asset = sw_cli::assets::PROFILE_ASSETS
        .iter()
        .find(|asset| asset.rel == "profiles/default.yaml")
        .expect("出貨 profile 資產");
    t.write_file(&live_path, asset.bytes);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "profile_template_fields");
    assert!(b(check, "ok"));
    assert_eq!(s(check, "comparison_status"), "matched");
    assert_eq!(
        check.get_key("missing_fields"),
        Some(&PyValue::Dict(PyDict::new()))
    );
    assert_eq!(
        check.get_key("compared_templates"),
        Some(&PyValue::List(vec![
            PyValue::Str("brcm-template".into()),
            PyValue::Str("op3-template".into()),
            PyValue::Str("others-template".into()),
            PyValue::Str("prpl-template".into()),
            PyValue::Str("smart4R-profile".into()),
            PyValue::Str("uboot-template".into()),
        ]))
    );
    assert_eq!(check.get_key("reason"), Some(&PyValue::Null));
    assert_eq!(s(check, "detail"), "共同 template 的頂層欄位無缺漏");
    assert_eq!(s(check, "fix"), "");
}

#[test]
fn profile_template_fields_not_materialized() {
    let t = TestEnv::posix();
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "profile_template_fields");
    assert!(!b(check, "ok"));
    assert!(b(check, "advisory"));
    assert_eq!(s(check, "comparison_status"), "not_materialized");
    assert_eq!(
        check.get_key("reason"),
        Some(&PyValue::Str("live_not_found".to_string()))
    );
    assert_eq!(check.get_key("missing_fields"), Some(&PyValue::Null));
    assert_eq!(
        check.get_key("compared_templates"),
        Some(&PyValue::List(vec![]))
    );
}

#[test]
fn profile_template_fields_invalid_yaml_is_unavailable() {
    let t = TestEnv::posix();
    let live_path = t.config_dir().join("profiles").join("default.yaml");
    t.write_file(&live_path, b"profiles: [secret-profile-value\n");
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "profile_template_fields");
    assert!(!b(check, "ok"));
    assert_eq!(s(check, "comparison_status"), "unavailable");
    assert_eq!(s(check, "reason"), "live_yaml");
    assert_eq!(check.get_key("missing_fields"), Some(&PyValue::Null));
    assert_eq!(
        check.get_key("compared_templates"),
        Some(&PyValue::List(vec![]))
    );
    assert!(!out.contains("secret-profile-value"));
}

#[test]
fn profile_template_fields_invalid_structure_is_unavailable() {
    let t = TestEnv::posix();
    let live_path = t.config_dir().join("profiles").join("default.yaml");
    for malformed in [
        b"[]".as_slice(),
        b"profiles: 42\n".as_slice(),
        b"profiles:\n  prpl-template: null\n".as_slice(),
        b"profiles:\n  prpl-template: 42\n".as_slice(),
    ] {
        t.write_file(&live_path, malformed);
        let (rc, out, _) = t.run(&["doctor"]);
        assert_eq!(rc, 0);
        let doc = json(&out);
        let check = find_check(&doc, "profile_template_fields");
        assert!(!b(check, "ok"));
        assert_eq!(s(check, "comparison_status"), "unavailable");
        assert_eq!(s(check, "reason"), "live_structure");
        assert_eq!(check.get_key("missing_fields"), Some(&PyValue::Null));
    }
}

#[test]
fn profile_template_fields_unreadable_is_unavailable() {
    let t = TestEnv::posix().with_fs_fault_read_suffix("default.yaml");
    let live_path = t.config_dir().join("profiles").join("default.yaml");
    t.write_file(
        &live_path,
        b"profiles:\n  prpl-template:\n    platform: prpl\n    prompt_regex: \"x\"\n    login_regex: \"\"\n    password_regex: \"\"\n    ready_probe: \"\"\n    uart: {}\n",
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "profile_template_fields");
    assert!(!b(check, "ok"));
    assert_eq!(s(check, "comparison_status"), "unavailable");
    assert_eq!(s(check, "reason"), "live_unreadable");
    assert_eq!(check.get_key("missing_fields"), Some(&PyValue::Null));

    let t = TestEnv::posix().with_fs_read_error_suffix("default.yaml", PalErrorKind::NotFound);
    let live_path = t.config_dir().join("profiles").join("default.yaml");
    t.write_file(
        &live_path,
        b"profiles:\n  prpl-template:\n    platform: prpl\n    prompt_regex: \"x\"\n    login_regex: \"\"\n    password_regex: \"\"\n    ready_probe: \"\"\n    uart: {}\n",
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "profile_template_fields");
    assert_eq!(s(check, "comparison_status"), "not_materialized");
    assert_eq!(s(check, "reason"), "live_not_found");
    assert_eq!(check.get_key("missing_fields"), Some(&PyValue::Null));
}

#[test]
fn profile_template_fields_invalid_utf8_is_unavailable() {
    let t = TestEnv::posix();
    let live_path = t.config_dir().join("profiles").join("default.yaml");
    let bytes = vec![0xff, 0xfe, 0xfd, b'\n'];
    t.write_file(&live_path, &bytes);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "profile_template_fields");
    assert!(!b(check, "ok"));
    assert_eq!(s(check, "comparison_status"), "unavailable");
    assert_eq!(s(check, "reason"), "live_encoding");
    assert_eq!(check.get_key("missing_fields"), Some(&PyValue::Null));
}

#[test]
fn profile_template_fields_presence_only() {
    let t = TestEnv::posix();
    let live_path = t.config_dir().join("profiles").join("default.yaml");
    t.write_file(
        &live_path,
        b"profiles:\n  prpl-template:\n    platform: null\n    prompt_regex: \"x\"\n    login_regex: \"\"\n    password_regex: null\n    ready_probe: []\n    bootloader_prompts: []\n    boot_done_regex: \"\"\n    timeout_recovery_keys: null\n    uart:\n      baud: 115200\n      data_bits: 8\n      parity: N\n      stop_bits: 1\n      flow_control: none\n      xonxoff: false\n",
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "profile_template_fields");
    assert!(b(check, "ok"));
    assert_eq!(s(check, "comparison_status"), "matched");
    assert_eq!(
        check.get_key("missing_fields"),
        Some(&PyValue::Dict(PyDict::new()))
    );
    assert_eq!(check.get_key("reason"), Some(&PyValue::Null));
}

#[test]
fn profile_template_fields_custom_templates_and_no_common() {
    let t = TestEnv::posix();
    let live_path = t.config_dir().join("profiles").join("default.yaml");
    t.write_file(
        &live_path,
        b"profiles:\n  custom-template:\n    platform: prpl\n    prompt_regex: \"x\"\n  prpl-template:\n    platform: prpl\n    prompt_regex: \"x\"\n",
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "profile_template_fields");
    assert!(!b(check, "ok"));
    assert_eq!(s(check, "comparison_status"), "missing_fields");
    assert_eq!(
        check.get_key("compared_templates"),
        Some(&PyValue::List(vec![PyValue::Str("prpl-template".into())]))
    );
    assert!(!check
        .get_key("missing_fields")
        .unwrap()
        .as_dict()
        .contains_key("custom-template"));

    t.write_file(
        &live_path,
        b"profiles:\n  custom-template:\n    platform: prpl\n    prompt_regex: \"x\"\n",
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "profile_template_fields");
    assert!(!b(check, "ok"));
    assert_eq!(s(check, "comparison_status"), "no_common_templates");
    assert_eq!(s(check, "reason"), "no_common_templates");
    assert_eq!(check.get_key("missing_fields"), Some(&PyValue::Null));
    assert_eq!(
        check.get_key("compared_templates"),
        Some(&PyValue::List(vec![]))
    );

    let live_path = t.config_dir().join("profiles").join("default.yaml");
    let asset = sw_cli::assets::PROFILE_ASSETS
        .iter()
        .find(|asset| asset.rel == "profiles/default.yaml")
        .expect("出貨 profile 資產");
    let asset_text = std::str::from_utf8(asset.bytes).expect("出貨 profile 資產為 UTF-8");
    let live_with_unshared_invalid_template = asset_text.replacen(
        "\n# targets 區段為可選：",
        "\n  custom-template: null\n\n# targets 區段為可選：",
        1,
    );
    assert_ne!(
        live_with_unshared_invalid_template.as_str(),
        asset_text,
        "非共同 template fixture 的替換錨點必須存在"
    );
    assert!(
        live_with_unshared_invalid_template.contains("custom-template: null"),
        "非共同 template fixture 必須含 custom-template: null"
    );
    t.write_file(&live_path, live_with_unshared_invalid_template.as_bytes());
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "profile_template_fields");
    let compared_templates = match check.get_key("compared_templates") {
        Some(PyValue::List(names)) => names,
        _ => panic!("compared_templates 應是陣列"),
    };
    let extra_template_result = (
        s(check, "comparison_status").to_string(),
        b(check, "ok"),
        check.get_key("reason").cloned(),
        compared_templates
            .iter()
            .any(|name| name == &PyValue::Str("custom-template".into())),
    );

    let mut malformed_profiles_results = Vec::new();
    for profiles in ["[]", "null", "false"] {
        t.write_file(&live_path, format!("profiles: {profiles}\n").as_bytes());
        let (rc, out, _) = t.run(&["doctor"]);
        assert_eq!(rc, 0);
        let doc = json(&out);
        let check = find_check(&doc, "profile_template_fields");
        malformed_profiles_results.push((
            s(check, "comparison_status").to_string(),
            b(check, "ok"),
            s(check, "reason").to_string(),
            check.get_key("missing_fields") == Some(&PyValue::Null),
        ));
    }

    assert_eq!(
        (extra_template_result, malformed_profiles_results),
        (
            ("matched".to_string(), true, Some(PyValue::Null), false,),
            vec![
                (
                    "unavailable".to_string(),
                    false,
                    "live_structure".to_string(),
                    true
                );
                3
            ],
        ),
        "只比較有效的共同 template，且 profiles 非 mapping 時須回 unavailable/live_structure"
    );
}

#[test]
fn profile_template_fields_windows_payload() {
    let t = TestEnv::windows()
        .with_fake_registry(FakeRegistry::new(vec![], &[]))
        .with_doctor_bundle("3.12.7");
    let live_path = t.config_dir().join("profiles").join("default.yaml");
    t.write_file(
        &live_path,
        b"profiles:\n  prpl-template:\n    platform: prpl\n    prompt_regex: \"x\"\n    login_regex: \"\"\n    password_regex: \"\"\n    ready_probe: \"\"\n    uart: {}\n",
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "profile_template_fields");
    assert!(!b(check, "ok"));
    assert!(b(check, "advisory"));
    assert_eq!(s(check, "comparison_status"), "missing_fields");
    assert_eq!(check.get_key("reason"), Some(&PyValue::Null));
    assert_eq!(
        check.get_key("compared_templates"),
        Some(&PyValue::List(vec![PyValue::Str("prpl-template".into())]))
    );
    assert_eq!(
        check.get_key("missing_fields"),
        Some(&PyValue::Dict(PyDict::from_pairs(vec![(
            "prpl-template".into(),
            PyValue::List(vec![
                PyValue::Str("boot_done_regex".into()),
                PyValue::Str("bootloader_prompts".into()),
                PyValue::Str("timeout_recovery_keys".into()),
            ]),
        )])))
    );
    assert_eq!(
        list(&doc, "checks")
            .iter()
            .filter(|item| s(item, "check") == "profile_template_fields")
            .count(),
        1
    );
}

#[test]
fn profile_template_fields_p290_transition() {
    let asset_before_p290 = r#"profiles:
  prpl-template:
    platform: prpl
    prompt_regex: "x"
    boot_done_regex: "done"
    bootloader_prompts:
      - "press any key"
"#;
    let asset_with_p290 = r#"profiles:
  prpl-template:
    platform: prpl
    prompt_regex: "x"
    boot_done_regex: "done"
    bootloader_prompts:
      - "press any key"
    timeout_recovery_keys:
      - CTRL_C
"#;
    let live_old_profile = r#"profiles:
  prpl-template:
    platform: prpl
    prompt_regex: "x"
    bootloader_prompts:
      - "press any key"
"#;
    let live_before_migration = r#"profiles:
  prpl-template:
    platform: prpl
    prompt_regex: "x"
    bootloader_prompts:
      - "press any key"
"#;
    let live_after_migration = r#"profiles:
  prpl-template:
    platform: prpl
    prompt_regex: "x"
    bootloader_prompts:
      - "press any key"
    timeout_recovery_keys:
      - CTRL_C
"#;
    let old_asset = sw_cli::doctor_cmd::compare_profile_template_fields(
        Some(asset_before_p290),
        Some(live_old_profile),
    );
    let before_migration = sw_cli::doctor_cmd::compare_profile_template_fields(
        Some(asset_with_p290),
        Some(live_before_migration),
    );
    let after_migration = sw_cli::doctor_cmd::compare_profile_template_fields(
        Some(asset_with_p290),
        Some(live_after_migration),
    );
    assert_eq!(old_asset.comparison_status(), "missing_fields");
    assert_eq!(before_migration.comparison_status(), "missing_fields");
    assert_eq!(after_migration.comparison_status(), "missing_fields");
    assert_eq!(
        old_asset
            .missing_fields()
            .get("prpl-template")
            .unwrap()
            .as_slice(),
        &["boot_done_regex".to_string()]
    );
    assert_eq!(
        before_migration
            .missing_fields()
            .get("prpl-template")
            .unwrap()
            .as_slice(),
        &[
            "boot_done_regex".to_string(),
            "timeout_recovery_keys".to_string(),
        ]
    );
    assert_eq!(
        after_migration
            .missing_fields()
            .get("prpl-template")
            .unwrap()
            .as_slice(),
        &["boot_done_regex".to_string()]
    );
}

#[test]
fn profile_template_fields_is_read_only() {
    let t = TestEnv::posix()
        .with_supervisor_state("on-demand", true, true)
        .with_process()
        .with_uart_operation_recording();
    let live_path = t.config_dir().join("profiles").join("default.yaml");
    t.write_file(
        &live_path,
        b"profiles:\n  prpl-template:\n    platform: prpl\n    prompt_regex: \"x\"\n",
    );
    let bytes_before = std::fs::read(&live_path).expect("profile 測試檔讀取");
    let mutations_before = t.fs_mutations();
    let service_actions_before = t.service().actions();
    let (rc, _out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    assert_eq!(
        std::fs::read(&live_path).expect("profile 測試檔讀取"),
        bytes_before
    );
    assert_eq!(t.fs_mutations(), mutations_before);
    assert_eq!(t.service().actions(), service_actions_before);
    assert_eq!(t.process().spawn_count(), 0);
    assert!(t.process().elevated_spawns().is_empty());
    assert!(t.calls().is_empty());
    assert_eq!(t.uart_operation_count(), 0);
}

#[test]
fn profile_template_asset_errors_are_unavailable() {
    assert!(sw_cli::doctor_cmd::profile_template_asset_errors_are_unavailable(None));
    assert!(sw_cli::doctor_cmd::profile_template_asset_errors_are_unavailable(Some(&[0xff, 0xfe])));
    assert!(
        sw_cli::doctor_cmd::profile_template_asset_errors_are_unavailable(Some(b"profiles: [\n"))
    );
    assert!(
        sw_cli::doctor_cmd::profile_template_asset_errors_are_unavailable(Some(
            b"profiles:\n  template: 42\n"
        ))
    );
    assert!(
        !sw_cli::doctor_cmd::profile_template_asset_errors_are_unavailable(Some(b"profiles: {}\n"))
    );
}

#[test]
fn devices_linux_counts_dangling() {
    let t = TestEnv::posix();
    let by_id = t.by_id_dir();
    t.write_file(&by_id.join("usb-normal-device"), b"");
    // dangling symlink 以 PAL 測試替身建立（不寫平台 cfg）；平台不允許建立 symlink 時退為一般檔案。
    let dangling = by_id.join("usb-dangling-device");
    if sw_pal::fakes::real_fs()
        .symlink_file(&dangling, std::path::Path::new("/nonexistent/target"))
        .is_err()
    {
        t.write_file(&dangling, b"");
    }
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "devices");
    assert!(b(check, "ok"));
    assert_eq!(s(check, "detail"), "2");
}

#[test]
fn devices_windows_excluded_suffix() {
    let reg = FakeRegistry::new(
        vec![
            ("Device0", "COM1"),
            ("Device1", "COM2"),
            ("Device2", "COM3"),
        ],
        &["COM1", "COM2"],
    );
    let t = TestEnv::windows().with_fake_registry(reg);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "devices");
    assert!(b(check, "ok"));
    assert_eq!(s(check, "detail"), "1（COM3）；排除 2（藍牙/exclude_coms）");
}

#[test]
fn devices_windows_registry_error() {
    let reg = FakeRegistry::new(vec![], &[]);
    reg.fail();
    let t = TestEnv::windows().with_fake_registry(reg);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "devices");
    assert!(!b(check, "ok"));
    assert_eq!(s(check, "detail"), "無法讀取 SERIALCOMM");
}

/// U1：SERIALCOMM 不可讀也必須保留獨立的設定警告。
#[test]
fn i322_u1_registry_error_preserves_usb_config_warning() {
    let reg = FakeRegistry::new(vec![], &[]);
    reg.fail();
    let t = TestEnv::windows().with_fake_registry(reg)
        .with_config("windows:\n  exclude_usb: [{vid_pid: bad}]\n");
    let (_, out, _) = t.run(&["doctor"]);
    let doc = json(&out);
    let check = find_check(&doc, "devices");
    assert!(!b(check, "ok"));
    assert_eq!(s(check, "detail"), "無法讀取 SERIALCOMM");
    assert_eq!(list(check, "usb_warnings").len(), 1);
}

/// U6：doctor 與 daemon 都應排除 console 兩端，不能把 peer 列為接管候選。
#[test]
fn i322_u6_doctor_excludes_both_serial_console_ports() {
    let t = TestEnv::windows()
        .with_fake_registry(FakeRegistry::new(vec![("Device0", "COM22"), ("Device1", "COM23"), ("Device2", "COM20")], &[]))
        .with_config("windows:\n  exclude_coms: [COM22]\n  serial_console:\n    COM20: {console_port: COM22, peer_port: COM23}\n");
    let (_, out, _) = t.run(&["doctor"]);
    let doc = json(&out);
    let check = find_check(&doc, "devices");
    assert_eq!(list(check, "usb_unknown"), &[PyValue::from("COM20")]);
    assert_eq!(s(check, "detail"), "1（COM20）；排除 2（藍牙/exclude_coms/serial_console）");
}

/// issue 322 U1：格式錯的排除項必須由 doctor 指出，不能無聲忽略。
#[test]
fn i322_u1_doctor_reports_invalid_usb_exclusion() {
    let t = TestEnv::windows()
        .with_fake_registry(FakeRegistry::new(vec![("Device0", "COM20")], &[]))
        .with_config("windows:\n  exclude_usb: [{vid_pid: bad}, {}]\n");
    let (_, out, _) = t.run(&["doctor"]);
    let doc = json(&out);
    let check = find_check(&doc, "devices");
    assert_eq!(list(check, "usb_warnings").len(), 2);
}

/// issue 322 U4、U5、U6：識別未知仍接管，doctor 說明；POSIX 不增加 Windows 欄位。
#[test]
fn i322_u4_u5_u6_doctor_reports_unknown_usb_only_on_windows() {
    let t = TestEnv::windows()
        .with_fake_registry(FakeRegistry::new(vec![("Device0", "COM20")], &[]));
    let (_, out, _) = t.run(&["doctor"]);
    let doc = json(&out);
    let check = find_check(&doc, "devices");
    assert!(b(check, "ok"));
    assert_eq!(list(check, "usb_unknown"), &[PyValue::from("COM20")]);
    assert!(s(check, "usb_identity_note").contains("維持自動接管"));
    let t = TestEnv::posix();
    let (_, out, _) = t.run(&["doctor"]);
    let doc = json(&out);
    assert!(!find_check(&doc, "devices").contains_key("usb_unknown"));
}

/// issue 322 U1、U3、U5：doctor 與來源共用 AND 比對，相同 VID:PID 的另一序號仍可接管。
#[test]
fn i322_u1_u3_u5_doctor_identifies_kept_usb_and_reports_excluded_com() {
    use sw_pal::device_source::windows_model::{RegistryView, SERIALCOMM_KEY};
    use sw_pal::traits::PalResult;
    struct UsbRegistry;
    impl RegistryView for UsbRegistry {
        fn present_instances(&self) -> PalResult<Vec<String>> { Ok(vec!["USB\\VID_10C4&PID_EA60\\ABC".into(), "USB\\VID_10C4&PID_EA60\\OTHER".into()]) }
        fn enum_values(&self, key: &str) -> PalResult<Vec<(String, String)>> {
            Ok(if key == SERIALCOMM_KEY {
                vec![("Device0".into(), "COM20".into()), ("Device1".into(), "COM21".into())]
            } else { vec![] })
        }
        fn enum_subkeys(&self, key: &str) -> PalResult<Vec<String>> {
            Ok(if key.ends_with("Enum\\USB") { vec!["VID_10C4&PID_EA60".into()] }
            else if key.ends_with("USB\\VID_10C4&PID_EA60") { vec!["ABC".into(), "OTHER".into()] }
            else { vec![] })
        }
        fn query_string(&self, key: &str, name: &str) -> PalResult<Option<String>> {
            Ok(if name != "PortName" { None }
            else if key.ends_with("\\ABC\\Device Parameters") { Some("COM20".into()) }
            else if key.ends_with("\\OTHER\\Device Parameters") { Some("COM21".into()) }
            else { None })
        }
    }
    let t = TestEnv::windows().with_config("windows:\n  exclude_usb: [{vid_pid: '10c4:ea60', serial: abc}]\n");
    let mut p = t.platform();
    p.registry = std::sync::Arc::new(UsbRegistry);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    assert_eq!(sw_cli::run(vec!["serialwrap".into(), "doctor".into()], &p, &mut out, &mut err), 0);
    let doc = json(std::str::from_utf8(&out).unwrap());
    let check = find_check(&doc, "devices");
    assert_eq!(list(check, "usb_excluded"), &[PyValue::from("COM20")]);
    let identified = list(check, "usb_devices");
    assert_eq!(identified.len(), 1);
    assert_eq!(s(identified[0].as_dict(), "com"), "COM21");
    assert_eq!(s(identified[0].as_dict(), "vid_pid"), "10c4:ea60");
    assert_eq!(s(identified[0].as_dict(), "instance"), "USB\\VID_10C4&PID_EA60\\OTHER");
}

#[test]
fn python_runtime_missing_manifest() {
    let t = TestEnv::posix();
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let py_check = find_check(&doc, "python");
    let yaml_check = find_check(&doc, "pyyaml");
    assert!(!b(py_check, "ok"));
    assert_eq!(
        s(py_check, "detail"),
        "無法定位 daemon Python runtime（找不到 release manifest）"
    );
    assert!(!b(yaml_check, "ok"));
    assert_eq!(
        s(yaml_check, "detail"),
        "無法定位 daemon Python runtime（找不到 release manifest）"
    );
    let names: Vec<String> = list(&doc, "checks")
        .iter()
        .map(|c| s(c.as_dict(), "check").to_string())
        .collect();
    assert!(!names.contains(&"version_pairing".to_string()));
}

#[test]
fn version_pairing_daemon_down_is_unreachable() {
    let t = TestEnv::posix().with_doctor_bundle("3.12.7");
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    assert!(!b(&doc, "ok"));
    let check = find_check(&doc, "version_pairing");
    assert_eq!(b(check, "advisory"), false);
    assert_eq!(s(check, "check"), "version_pairing");
    assert_eq!(s(check, "detail"), "daemon_unreachable");
    assert_eq!(b(check, "ok"), false);
    let mismatches: Vec<String> = list(check, "mismatches")
        .iter()
        .map(|v| match v {
            PyValue::Str(s) => s.clone(),
            _ => String::new(),
        })
        .collect();
    assert_eq!(mismatches, ["daemon_unreachable"]);
}

#[test]
fn version_pairing_mismatch_detail() {
    let t = TestEnv::posix().with_doctor_bundle("3.12.7");
    let ep = t.default_socket();
    // 與 CLI 版本（workspace 0.3.2）不同的舊版本，確保只產生 daemon_version 不符。
    let t = t.with_rpc_ok(&ep, "health.status", r#"{"ok":true,"version":"0.2.9"}"#);
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "version_pairing");
    assert_eq!(b(check, "ok"), false);
    assert_eq!(s(check, "detail"), "daemon_version");
    let mismatches: Vec<String> = list(check, "mismatches")
        .iter()
        .map(|v| match v {
            PyValue::Str(s) => s.clone(),
            _ => String::new(),
        })
        .collect();
    assert_eq!(mismatches, ["daemon_version"]);
}

#[test]
fn version_pairing_invalid_manifest() {
    let t = TestEnv::posix();
    // 完整 manifest 但缺 `pairing`（計畫 Task 13 表列案例）；Python 基線依 _REQUIRED 順序回報第一個缺漏鍵。
    let full = manifest_fixture(sw_cli::CLI_VERSION, &"0".repeat(64));
    let mut root = match json(&full) {
        PyValue::Dict(d) => d,
        other => panic!("manifest 應為物件：{other:?}"),
    };
    root.0.shift_remove("pairing");
    let bad_manifest = sw_proto::pyjson::dumps_dict(&root, &sw_proto::pyjson::DISK_STABLE);
    t.write_file(
        &t.bundle_dir().join("release-manifest.json"),
        bad_manifest.as_bytes(),
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "version_pairing");
    assert_eq!(b(check, "ok"), false);
    assert_eq!(s(check, "detail"), "invalid release manifest: pairing");
    let mismatches: Vec<String> = list(check, "mismatches")
        .iter()
        .map(|v| match v {
            PyValue::Str(s) => s.clone(),
            _ => String::new(),
        })
        .collect();
    assert!(mismatches.is_empty());
}

#[test]
fn pyyaml_import_failure_is_not_installed_with_fix() {
    // runtime 存在、可執行但匯入失敗（rc≠0）：07 §7.3 的 未安裝 與 安裝 PyYAML 提示。
    let t = TestEnv::posix().with_doctor_bundle_except("3.12.7", &[PYYAML_CODE]);
    let rt = runtime_path(&t);
    let t = t.with_command(
        &[rt.as_str(), "-I", "-B", "-c", sw_cli::doctor_cmd::RUNTIME_PROBE_CODE],
        0,
        r#"[[0,"3.12.7\n",""],[1,"","ModuleNotFoundError: yaml"]]"#,
        "",
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "pyyaml");
    assert!(!b(check, "ok"));
    assert_eq!(s(check, "detail"), "未安裝");
    assert_eq!(s(check, "fix"), "安裝 PyYAML（pipx 安裝會自動帶入）");
}

#[test]
fn windows_pyserial_import_failure_is_not_installed_with_fix() {
    let t = TestEnv::windows()
        .with_fake_registry(FakeRegistry::new(vec![], &[]))
        .with_doctor_bundle_except("3.12.7", &[PYSERIAL_CODE]);
    let rt = runtime_path(&t);
    let t = t.with_command(
        &[rt.as_str(), "-I", "-B", "-c", PYSERIAL_CODE],
        1,
        "",
        "ModuleNotFoundError: serial",
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "pyserial");
    assert!(!b(check, "ok"));
    assert_eq!(s(check, "detail"), "未安裝");
    assert_eq!(
        s(check, "fix"),
        "安裝 pyserial（pipx 於 Windows 自動帶入；release exe 已內嵌）"
    );
}

#[test]
fn python_runtime_nonzero_rc_is_unrunnable() {
    let t = TestEnv::posix().with_doctor_bundle_except("3.12.7", &[PY_VERSION_CODE]);
    let rt = runtime_path(&t);
    let t = t.with_command(&[rt.as_str(), "-I", "-B", "-c", sw_cli::doctor_cmd::RUNTIME_PROBE_CODE], 0, r#"[[2,"","boom"],[0,"6.0.1\n",""]]"#, "");
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "python");
    assert!(!b(check, "ok"));
    assert_eq!(s(check, "detail"), "無法執行 daemon Python runtime（rc=2）");
    assert_eq!(s(check, "fix"), FIX_REINSTALL);
}

#[test]
fn runtime_spawn_error_is_unrunnable_not_not_installed() {
    // spawn 失敗屬「無法執行」，不是「未安裝」（後者只指 runtime 有跑且匯入失敗）。
    let t = TestEnv::posix().with_doctor_bundle_except("3.12.7", &[PYYAML_CODE]);
    let rt = runtime_path(&t);
    let t = t.with_command_err(
        &[rt.as_str(), "-I", "-B", "-c", sw_cli::doctor_cmd::RUNTIME_PROBE_CODE],
        PalErrorKind::NotFound,
        "no such file",
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "pyyaml");
    assert!(!b(check, "ok"));
    assert!(s(check, "detail").starts_with("無法執行 daemon Python runtime（"));
    assert_eq!(s(check, "fix"), FIX_REINSTALL);
}

#[test]
fn runtime_timeout_is_unrunnable_not_not_installed() {
    let t = TestEnv::posix().with_doctor_bundle_except("3.12.7", &[PYYAML_CODE]);
    let rt = runtime_path(&t);
    let t = t.with_command(&[rt.as_str(), "-I", "-B", "-c", sw_cli::doctor_cmd::RUNTIME_PROBE_CODE], 0, r#"[[0,"3.12.7\n",""],[-1,"","TIMEOUT"]]"#, "");
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "pyyaml");
    assert!(!b(check, "ok"));
    assert_eq!(
        s(check, "detail"),
        "無法執行 daemon Python runtime（逾時（5 s））"
    );
    assert_eq!(s(check, "fix"), FIX_REINSTALL);
}

#[test]
fn version_pairing_unreadable_manifest() {
    // 位元組非 UTF-8：Python `load_release_manifest` 為 unreadable（非「找不到」）。
    let t = TestEnv::posix();
    t.write_file(
        &t.bundle_dir().join("release-manifest.json"),
        &[0xffu8, 0xfe, b'{', b'}'],
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "version_pairing");
    assert!(!b(check, "ok"));
    assert_eq!(s(check, "detail"), "invalid release manifest: unreadable");
    assert!(list(check, "mismatches").is_empty());
    let last = list(&doc, "checks").last().expect("checks 非空").as_dict();
    assert_eq!(s(last, "check"), "version_pairing");
}

#[test]
fn version_pairing_invalid_code_fingerprint_uses_its_own_key() {
    // 結構驗證通過、僅指紋格式被 sw_proto 拒絕時，必須回報該欄位自己的 key。
    // 不得落成 unreadable，也不得與其他可選欄位共用一個錯誤鍵。
    let t = TestEnv::posix();
    let manifest = manifest_fixture(sw_cli::CLI_VERSION, &"0".repeat(64)).replacen(
        "\"state_schema\":\"python-state-v0\"",
        "\"state_schema\":\"python-state-v0\",\"code_fingerprint\":\"ABC\"",
        1,
    );
    assert!(manifest.contains("\"code_fingerprint\":\"ABC\""));
    t.write_file(
        &t.bundle_dir().join("release-manifest.json"),
        manifest.as_bytes(),
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "version_pairing");
    assert!(!b(check, "ok"));
    assert_eq!(
        s(check, "detail"),
        "invalid release manifest: components.daemon.code_fingerprint"
    );
    assert!(list(check, "mismatches").is_empty());
}

#[test]
fn version_pairing_parse_only_optional_field_key() {
    // 結構驗證通過、僅 sw_proto 嚴格解析拒絕的可選欄位：回報該欄位 key，不得為 unreadable。
    let t = TestEnv::posix();
    let manifest = manifest_fixture(sw_cli::CLI_VERSION, &"0".repeat(64)).replacen(
        "\"task_xml_template_sha256\":\"",
        "\"task_xml_template_sha256\":\"ZZ",
        1,
    );
    t.write_file(
        &t.bundle_dir().join("release-manifest.json"),
        manifest.as_bytes(),
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "version_pairing");
    assert!(!b(check, "ok"));
    assert_eq!(
        s(check, "detail"),
        "invalid release manifest: components.supervisor.task_xml_template_sha256"
    );
    assert!(list(check, "mismatches").is_empty());
}

#[test]
fn version_pairing_schema_version_float_one_is_valid() {
    // Python 基線接受 schema_version 1.0；doctor 不得回報 invalid（其餘 mismatch 來自測試 manifest 的零摘要）。
    let t = TestEnv::posix();
    let manifest = manifest_fixture(sw_cli::CLI_VERSION, &"0".repeat(64)).replacen(
        "\"schema_version\":1,",
        "\"schema_version\":1.0,",
        1,
    );
    assert!(manifest.contains("\"schema_version\":1.0,"));
    t.write_file(
        &t.bundle_dir().join("release-manifest.json"),
        manifest.as_bytes(),
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let check = find_check(&doc, "version_pairing");
    assert!(!s(check, "detail").starts_with("invalid release manifest"));
}

#[test]
fn runtime_path_outside_bundle_is_not_executed() {
    // 絕對路徑 runtime 不得被執行（與 pairing 的 bundle 內相對路徑限制一致）。
    let t = TestEnv::posix();
    let manifest = manifest_fixture(sw_cli::CLI_VERSION, &"0".repeat(64)).replacen(
        "\"runtime\":{\"path\":\"py/bin/python3\"",
        "\"runtime\":{\"path\":\"/usr/bin/python3\"",
        1,
    );
    assert!(manifest.contains("/usr/bin/python3"));
    t.write_file(
        &t.bundle_dir().join("release-manifest.json"),
        manifest.as_bytes(),
    );
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    let py = find_check(&doc, "python");
    assert!(!b(py, "ok"));
    assert_eq!(
        s(py, "detail"),
        "無法定位 daemon Python runtime（invalid release manifest: components.daemon.runtime.path）"
    );
    assert!(!t
        .calls()
        .iter()
        .any(|argv| argv.first().map(String::as_str) == Some("/usr/bin/python3")));
}

#[test]
fn doctor_ignores_timeout_and_retries() {
    // doctor 的固定逾時（health.status 2 s、runtime 5 s、--version 2 s）不讀 --timeout／--retries（01 §4.6）。
    let t = TestEnv::posix().with_doctor_bundle("3.12.7");
    let (rc, _out, _) = t.run(&["--timeout", "99", "--retries", "5", "doctor"]);
    assert_eq!(rc, 0);
    let rpc = t.rpc().timeouts_s();
    assert!(!rpc.is_empty());
    assert!(
        rpc.iter().all(|seconds| (seconds - 2.0).abs() < 1e-9),
        "C8 Y3：health.status 逾時應為 2 s：{rpc:?}"
    );
    let runtime_timeouts: Vec<_> = t
        .calls()
        .iter()
        .zip(t.sysenv_timeouts())
        .filter(|(argv, _)| argv.get(1).map(String::as_str) == Some("-I"))
        .map(|(_, timeout)| timeout)
        .collect();
    assert!(!runtime_timeouts.is_empty());
    assert!(runtime_timeouts
        .iter()
        .all(|timeout| *timeout == Some(Duration::from_secs(5))));
}

#[test]
fn doctor_exit_always_zero() {
    let t = TestEnv::posix();
    let (rc, out, _) = t.run(&["doctor"]);
    assert_eq!(rc, 0);
    let doc = json(&out);
    assert!(!b(&doc, "ok"));
}
