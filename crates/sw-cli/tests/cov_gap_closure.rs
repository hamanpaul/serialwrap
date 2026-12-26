//! Batch 7 缺口收斂補測：針對第 2 次量測後剩餘的 Part 2 高行數未測分支
//! （`daemon_cmd.rs`、`doctor_cmd.rs`、`delegate.rs`、`endpoint_resolve.rs`、
//! `remote_tunnel.rs`、`connect_cmd.rs`、`service_cmd.rs`、`event_cmd.rs`、
//! `rpc_cmds.rs`、`setup_cmd.rs`、`bench_state.rs`）。

#[allow(dead_code)]
mod support;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use support::{json, s, TestEnv};
use sw_cli::argparse::{ArgValue, Namespace};
use sw_cli::commands::daemon_cmd::run_daemon_stop;
use sw_cli::commands::rpc_cmds::run_rpc;
use sw_cli::delegate::resolve_target;
use sw_cli::endpoint_resolve::save_runtime_config_preserving;
use sw_cli::remote_tunnel::parse_target;
use sw_pal::traits::{
    CmdOutput, CmdOutputRaw, InterruptScope, PalError, PalErrorKind, PalResult, SysEnv,
};
use sw_proto::pyfmt::escape_surrogate;
use sw_proto::pypath::{join, normpath, PathFlavor};
use sw_proto::pyjson::{dumps, loads, PyDict, PyInt, PyValue, DISK_STABLE};

fn out_bs_codes(out: &str) -> Vec<String> {
    json(out).get("benches").unwrap().as_array().unwrap()
        .iter()
        .map(|row| s(row, "code").to_string())
        .collect()
}

fn tainted_byte(byte: u8) -> String {
    let mut out = String::new();
    escape_surrogate(0xDC00 + u32::from(byte), &mut out);
    out
}

#[test]
fn gap_daemon_cmd_client_crash_restart_start_env_and_locate_fallback() {
    // 1) daemon stop 遇到非 loopback TCP endpoint → resolve_local 回 REMOTE_NOT_SUPPORTED
    let bad_ep = format!("tcp://127.{}:48700", tainted_byte(0xfe));
    let t_crash = TestEnv::windows();
    let mut ns_stop = Namespace::default();
    ns_stop
        .vals
        .insert("endpoint".into(), ArgValue::Str(bad_ep));
    let (rc_c, out_c, _) = t_crash.with_cli_ctx_io(|ctx| run_daemon_stop(&ns_stop, ctx));
    assert_eq!(rc_c, 1);
    assert_eq!(s(&json(&out_c), "error_code"), "REMOTE_NOT_SUPPORTED");

    // 2) daemon restart：Windows windows-task 模式導向 service restart；POSIX 帶 --bench 回 INVALID_ARGS
    let tw_rst = TestEnv::windows()
        .with_config("supervision_mode: windows-task\n")
        .with_supervisor_state("windows-task", true, true);
    let (rc_wr, out_wr, _) = tw_rst.run(&["daemon", "restart"]);
    assert_eq!(rc_wr, 0, "out={out_wr}");
    let j_wr = json(&out_wr);
    assert_eq!(j_wr.get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(s(&j_wr, "action"), "restart");

    let tp_bench = TestEnv::posix();
    let (rc_rb, out_rb, _) = tp_bench.run(&["--bench", "b1", "daemon", "restart"]);
    assert_eq!(rc_rb, 2);
    assert_eq!(s(&json(&out_rb), "error_code"), "INVALID_ARGS");

    // 3) -vv daemon start --foreground → 帶 SERIALWRAP_LOG_LEVEL=debug 呼叫 foreground
    let t_fg = TestEnv::posix()
        .with_current("0.5.2", None)
        .with_process();
    let fg_exe = t_fg.install_root().join("versions/0.5.2/bin/serialwrap");
    let t_fg = t_fg.with_current_exe_path(&fg_exe);
    t_fg.process().foreground_rc(0);
    let (rc_fg, _, _) = t_fg.run(&["-vv", "daemon", "start", "--foreground"]);
    assert_eq!(rc_fg, 0);

    // 4) -v daemon start 但子行程在就緒前退出 → stderr 印提示並回 DAEMON_EXITED
    let t_ex = TestEnv::posix()
        .with_current("0.5.2", None)
        .with_process();
    let ex_exe = t_ex.install_root().join("versions/0.5.2/bin/serialwrap");
    let t_ex = t_ex.with_current_exe_path(&ex_exe);
    t_ex.process().poll_script(vec![Some(42)]);
    let (rc_ex, out_ex, err_ex) = t_ex.run(&["-v", "daemon", "start"]);
    assert_eq!(rc_ex, 2, "out={out_ex}");
    let j_ex = json(&out_ex);
    assert_eq!(s(&j_ex, "error_code"), "DAEMON_EXITED");
    assert!(err_ex.contains("returncode=42"), "{err_ex}");

    // 5) daemon start 成功且 health.status 含 warnings → 回應攜帶 warnings
    let t_warn = TestEnv::posix()
        .with_current("0.5.2", None)
        .with_process();
    let warn_exe = t_warn.install_root().join("versions/0.5.2/bin/serialwrap");
    let ep_w = t_warn.default_socket();
    let t_warn = t_warn
        .with_current_exe_path(&warn_exe)
        .with_rpc_refused_then_ok(&ep_w, "health.ping", r#"{"ok":true}"#)
        .with_rpc_ok(
            &ep_w,
            "health.status",
            r#"{"ok":true,"warnings":["multi_open_warning"]}"#,
        );
    let (rc_w, out_w, _) = t_warn.run(&["daemon", "start"]);
    assert_eq!(rc_w, 0, "out={out_w}");
    let j_w = json(&out_w);
    assert_eq!(j_w.get("ok"), Some(&PyValue::Bool(true)));
    assert!(j_w.get("warnings").is_some(), "{j_w:?}");

    // 6) daemon start 讀取預設 ~/OPI.env（HOME 缺席觸發 EnvHome::current_user_home 與 context_home）
    //    及 SERIALWRAP_DAEMON_ENV_FILE=~tester/OPI.env（觸發 EnvHome::user_home）
    let t_eh_base = TestEnv::posix()
        .with_current("0.5.2", None)
        .with_process();
    let eh_exe = t_eh_base.install_root().join("versions/0.5.2/bin/serialwrap");
    let pw_fix = t_eh_base.passwd_home_fixture();
    let pw_home = pw_fix.path().join("passwd-home");
    let t_eh = t_eh_base
        .with_current_exe_path(&eh_exe)
        .with_passwd_home(&pw_home);
    t_eh.write_file(&pw_home.join("OPI.env"), b"K=V\n");
    let (rc_ef, out_ef, _) = t_eh.with_cli_ctx_io(|ctx| {
        ctx.env = sw_proto::runtime_paths::EnvSnapshot::from_pairs(Vec::<(String, String)>::new());
        sw_cli::commands::daemon_cmd::run_daemon_start(&Namespace::default(), ctx)
    });
    assert_eq!(rc_ef, 2, "out={out_ef}");
    assert_eq!(s(&json(&out_ef), "error_code"), "DAEMON_NOT_READY");
    let joined_calls: String = t_eh
        .calls()
        .iter()
        .map(|argv| argv.join(" "))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        joined_calls.contains(&pw_home.join("OPI.env").display().to_string()),
        "應經由 EnvHome::current_user_home 展開 ~/OPI.env：{joined_calls}"
    );

    let t_eh2 = TestEnv::posix()
        .with_current("0.5.2", None)
        .with_process()
        .with_var("SERIALWRAP_DAEMON_ENV_FILE", "~tester/OPI.env");
    let eh2_exe = t_eh2.install_root().join("versions/0.5.2/bin/serialwrap");
    let t_eh2 = t_eh2.with_current_exe_path(&eh2_exe);
    let (rc_ef2, out_ef2, _) = t_eh2.run(&["daemon", "start"]);
    assert_eq!(rc_ef2, 2, "out={out_ef2}");
    assert_eq!(s(&json(&out_ef2), "error_code"), "DAEMON_NOT_READY");

    // 7) locate_daemon_argv 第 3 步 fallback：manifest 僅存 runtime（無 launcher 且同層無 serialwrapd）
    let t_loc = TestEnv::posix()
        .with_manifest_runtime_ok("3.12")
        .with_process();
    let rt_path = t_loc.bundle_dir().join("py/bin/python3");
    let ep_loc = t_loc.default_socket();
    let t_loc = t_loc.with_rpc_after_spawn(&ep_loc, &["health.ping", "health.status"]);
    let (rc_loc, out_loc, _) = t_loc.run(&["daemon", "start"]);
    assert_eq!(rc_loc, 0, "out={out_loc}");
    assert_eq!(json(&out_loc).get("ok"), Some(&PyValue::Bool(true)));
    let spawned = t_loc.process().spawns();
    assert_eq!(spawned.len(), 1);
    assert_eq!(spawned[0].0, vec![
        // runtime 由模擬 POSIX realpath 正規化；不以宿主平台的路徑規則推算。
        normpath(PathFlavor::Posix, &rt_path.to_string_lossy()), "-I".into(), "-B".into(),
        "-m".into(), "sw_core.daemon".into(), "--profile-dir".into(),
        t_loc.config_dir().join("profiles").to_string_lossy().into_owned(),
        "--socket".into(), ep_loc, "--lock".into(),
        join(PathFlavor::Posix, &t_loc.run_dir().to_string_lossy(), &["serialwrapd.lock"]),
    ]);
}

#[test]
fn gap_doctor_cmd_parse_only_rejections_exclude_coms_truthy_int_and_home() {
    // 1) parse_only_rejection_key / fingerprint_rejected / is_lower_sha256_hex / parse_failure_key
    //    直接以 with_current 產生的完整合法 manifest 為基底，只注入嚴格欄位違規
    for (target_section, field, bad_val, expected_key) in [
        (
            "daemon",
            "state_schema",
            PyValue::Int(PyInt::Small(123)),
            "components.daemon.state_schema",
        ),
        (
            "daemon",
            "code_fingerprint",
            PyValue::Str("short".into()),
            "components.daemon.code_fingerprint",
        ),
        (
            "daemon",
            "code_fingerprint",
            PyValue::Int(PyInt::Small(999)),
            "components.daemon.code_fingerprint",
        ),
        (
            "supervisor",
            "task_xml_template_sha256",
            PyValue::Str("NOT_HEX".into()),
            "components.supervisor.task_xml_template_sha256",
        ),
        (
            "supervisor",
            "task_xml_template_sha256",
            PyValue::Int(PyInt::Small(42)),
            "components.supervisor.task_xml_template_sha256",
        ),
    ] {
        let t = TestEnv::posix().with_current("0.5.2", None);
        let ver = t.install_root().join("versions/0.5.2");
        let raw = std::fs::read_to_string(ver.join("release-manifest.json")).unwrap();
        let mut root = match loads(&raw).unwrap() {
            PyValue::Dict(d) => d,
            other => panic!("expected dict, got {other:?}"),
        };
        if let Some(PyValue::Dict(components)) = root.0.get_mut("components") {
            if let Some(PyValue::Dict(sec)) = components.0.get_mut(target_section) {
                sec.insert(field, bad_val);
            }
        }
        let mutated = dumps(&PyValue::Dict(root), &DISK_STABLE);
        t.write_file(&ver.join("release-manifest.json"), mutated.as_bytes());
        let t = t.with_current_exe_path(&ver.join("bin/serialwrap"));
        let (_, out, _) = t.run(&["doctor"]);
        let j = json(&out);
        let checks = match j.get("checks") {
            Some(PyValue::List(items)) => items,
            other => panic!("expected checks list, got {other:?}"),
        };
        let vp = checks
            .iter()
            .find_map(|c| match c {
                PyValue::Dict(d)
                    if d.get("check") == Some(&PyValue::Str("version_pairing".into())) =>
                {
                    Some(d)
                }
                _ => None,
            })
            .expect("應有 version_pairing check");
        let detail = s(vp, "detail");
        assert!(
            detail.contains(expected_key),
            "expected_key={expected_key} detail={detail}"
        );
    }

    // Windows 壞掉的 current-release.json → parse_failure_key 回 unreadable
    let tw_cr = TestEnv::windows().with_install_root().with_installed_entry_exe();
    tw_cr.write_file(&tw_cr.root().current_file, b"{bad");
    let (rc_cr, out_cr, _) = tw_cr.run(&["doctor"]);
    assert_eq!(rc_cr, 0);
    let doc_cr = json(&out_cr);
    let checks_cr = doc_cr.get("checks").unwrap().as_array().unwrap();
    let vp_cr = checks_cr.iter().find(|item| s(*item, "check") == "version_pairing").unwrap();
    assert_eq!(vp_cr.get("ok"), Some(&PyValue::Bool(false)), "{vp_cr:?}");
    assert!(s(vp_cr, "detail").contains("unreadable"), "{vp_cr:?}");

    // 2) Windows load_exclude_coms：非 UTF-8、非 map、非 seq、合法 seq 四條分支
    for (cfg, detail) in [
        (&b"\xff\xfe"[..], "2（COM3, COM9）"),
        (&b"- not-a-map\n"[..], "2（COM3, COM9）"),
        (&b"windows:\n  exclude_coms: not-a-seq\n"[..], "2（COM3, COM9）"),
        (&b"windows:\n  exclude_coms:\n    - COM9\n"[..], "1（COM3）；排除 1（藍牙/exclude_coms）"),
    ] {
        let tw = TestEnv::windows().with_fake_registry(sw_pal::fakes::FakeRegistry::new(
            vec![("Device0", "COM3"), ("Device1", "COM9")], &[]));
        tw.write_file(&tw.config_path(), cfg);
        let (rc, out, _) = tw.run(&["doctor"]);
        assert_eq!(rc, 0);
        let j = json(&out);
        let checks = j.get("checks").unwrap().as_array().unwrap();
        let devices = checks.iter().find(|item| s(*item, "check") == "devices").unwrap();
        assert_eq!(devices.get("ok"), Some(&PyValue::Bool(true)));
        assert_eq!(s(devices, "detail"), detail);
    }

    // 3) EnvHome::current_user_home（SERIALWRAP_BY_ID_DIR=~/by-id 且 HOME 缺席）
    //    及 truthy / int_or_zero（Bool/Float/Str/BigInt/List/Dict 各種型別的 health.status 回應）
    let t_st_base = TestEnv::posix().with_doctor_bundle("3.12.3");
    let pw_fix = t_st_base.passwd_home_fixture();
    let pw_home = pw_fix.path().join("passwd-home");
    let ep_st = t_st_base.default_socket();
    let t_st = t_st_base
        .with_passwd_home(&pw_home)
        .with_rpc_ok(&ep_st, "health.ping", r#"{"ok":true,"version":"0.5.2"}"#)
        .with_rpc_ok(
            &ep_st,
            "health.status",
            r#"{"ok":true,"version":"0.5.2","sessions_count":"3","active_sessions":true,"multi_open":99999999999999999999999999999999,"extra_float":1.5,"extra_list":[1],"extra_dict":{"a":1}}"#,
        );
    let checks_st = t_st.with_cli_ctx(|ctx| {
        ctx.env = sw_proto::runtime_paths::EnvSnapshot::from_pairs(vec![(
            "SERIALWRAP_BY_ID_DIR".to_string(),
            "~/by-id".to_string(),
        )]);
        sw_cli::doctor_cmd::run_doctor(ctx)
    });
    assert!(!checks_st.is_empty());

    // 4) stage2 manifest 的 daemon 結構錯誤在載入階段被拒絕。
    let t_s2 = TestEnv::posix().with_current("0.5.2", None);
    let ver2 = t_s2.install_root().join("versions/0.5.2");
    let raw = std::fs::read_to_string(ver2.join("release-manifest.json")).unwrap();
    let mut root = match loads(&raw).unwrap() { PyValue::Dict(d) => d, _ => panic!("manifest 應為物件") };
    root.insert("stage", PyValue::Str("rust-2".into()));
    let Some(PyValue::Dict(components)) = root.0.get_mut("components") else { panic!("components 應為物件") };
    components.insert("daemon", PyValue::Str("invalid".into()));
    t_s2.write_file(&ver2.join("release-manifest.json"), dumps(&PyValue::Dict(root), &DISK_STABLE).as_bytes());
    let t_s2 = t_s2.with_current_exe_path(&ver2.join("bin/serialwrap"));
    let (rc_s2, out_s2, _) = t_s2.run(&["doctor"]);
    assert_eq!(rc_s2, 0);
    let doc = json(&out_s2);
    let checks = doc.get("checks").unwrap().as_array().unwrap();
    let pairing = checks.iter().find(|item| s(*item, "check") == "version_pairing").unwrap();
    assert_eq!(pairing.get("ok"), Some(&PyValue::Bool(false)));
    assert!(s(pairing, "detail").contains("components.daemon"), "{pairing:?}");

}

#[test]
fn gap_delegate_resolve_target_and_endpoint_resolve_yaml_shapes() {
    // 1) delegate::resolve_target 各種失敗與錯誤路徑
    struct ExeEnv {
        inner: Arc<dyn SysEnv>,
        exe_result: Result<PathBuf, PalError>,
        realpath_result: Option<Result<PathBuf, PalError>>,
    }
    impl SysEnv for ExeEnv {
        fn var(&self, k: &str) -> Option<String> { self.inner.var(k) }
        fn vars(&self) -> Vec<(String, String)> { self.inner.vars() }
        fn which(&self, bin: &str) -> Option<PathBuf> { self.inner.which(bin) }
        fn which_all(&self, bin: &str) -> Vec<PathBuf> { self.inner.which_all(bin) }
        fn user_in_group(&self, name: &str) -> bool { self.inner.user_in_group(name) }
        fn has_systemd(&self) -> bool { self.inner.has_systemd() }
        fn is_wsl(&self) -> bool { self.inner.is_wsl() }
        fn current_exe(&self) -> PalResult<PathBuf> { self.exe_result.clone() }
        fn realpath(&self, p: &Path) -> PalResult<PathBuf> {
            self.realpath_result.clone().unwrap_or_else(|| self.inner.realpath(p))
        }
        fn user_identity(&self) -> String { self.inner.user_identity() }
        fn pid(&self) -> u32 { self.inner.pid() }
        fn current_user_home(&self) -> Option<String> { self.inner.current_user_home() }
        fn user_home(&self, u: &str) -> Option<String> { self.inner.user_home(u) }
        fn local_appdata(&self) -> Option<PathBuf> { self.inner.local_appdata() }
        fn terminal_columns(&self) -> Option<u16> { self.inner.terminal_columns() }
        fn stdout_is_terminal(&self) -> bool { self.inner.stdout_is_terminal() }
        fn errno_name(&self, code: i32) -> Option<&'static str> { self.inner.errno_name(code) }
        fn system_config_dir(&self) -> String { self.inner.system_config_dir() }
        fn run(&self, argv: &[String], timeout: Option<Duration>) -> PalResult<CmdOutput> { self.inner.run(argv, timeout) }
        fn run_merged(&self, argv: &[String], timeout: Option<Duration>) -> PalResult<CmdOutput> { self.inner.run_merged(argv, timeout) }
        fn run_raw(&self, argv: &[String], env: Option<&[(OsString, OsString)]>, timeout: Option<Duration>) -> PalResult<CmdOutputRaw> { self.inner.run_raw(argv, env, timeout) }
        fn interrupt_scope(&self) -> PalResult<Box<dyn InterruptScope>> { self.inner.interrupt_scope() }
    }

    let t_base = TestEnv::posix().with_current("0.5.2", None);
    let mut plat_no_exe = t_base.platform();
    plat_no_exe.env = Arc::new(ExeEnv {
        inner: Arc::clone(&plat_no_exe.env),
        exe_result: Err(PalError::plain(PalErrorKind::Io, "no exe")),
        realpath_result: None,
    });
    assert!(resolve_target(&plat_no_exe, &[]).is_err());

    let mut plat_root_exe = t_base.platform();
    plat_root_exe.env = Arc::new(ExeEnv {
        inner: Arc::clone(&plat_root_exe.env),
        exe_result: Ok(PathBuf::from("/")),
        realpath_result: None,
    });
    assert!(resolve_target(&plat_root_exe, &[]).is_err());

    let mut plat_bad_rp = t_base.platform();
    plat_bad_rp.env = Arc::new(ExeEnv {
        inner: Arc::clone(&plat_bad_rp.env),
        exe_result: Ok(t_base.home().join("loose/serialwrap")),
        realpath_result: Some(Err(PalError::plain(PalErrorKind::Io, "no rp"))),
    });
    assert!(resolve_target(&plat_bad_rp, &[]).is_err());

    let mut plat_short_rp = t_base.platform();
    plat_short_rp.env = Arc::new(ExeEnv {
        inner: Arc::clone(&plat_short_rp.env),
        exe_result: Ok(t_base.home().join("loose/serialwrap")),
        realpath_result: Some(Ok(PathBuf::from("/serialwrap"))),
    });
    assert!(resolve_target(&plat_short_rp, &[]).is_err());

    // current-release.json 存在但讀取失敗 / 解析失敗（觸發 manifest_error_detail）
    let t_cr_err = TestEnv::windows()
        .with_current("0.5.2", None)
        .with_fs_fault_read_suffix("current-release.json");
    let exe_w = t_cr_err.install_root().join("bin/serialwrap.exe");
    let t_cr_err = t_cr_err.with_current_exe_path(&exe_w);
    let err_cr = resolve_target(&t_cr_err.platform(), &[]).err().expect("應失敗");
    assert!(
        format!("{err_cr:?}").contains("current-release.json")
            || format!("{err_cr:?}").contains("release manifest"),
        "{err_cr:?}"
    );

    let t_cr_parse = TestEnv::windows().with_current("0.5.2", None);
    let exe_w2 = t_cr_parse.install_root().join("bin/serialwrap.exe");
    t_cr_parse.write_file(
        &t_cr_parse.install_root().join("bin/current-release.json"),
        b"{\"dir\": 123}",
    );
    let t_cr_parse = t_cr_parse.with_current_exe_path(&exe_w2);
    assert!(resolve_target(&t_cr_parse.platform(), &[]).is_err());

    // release-manifest.json 讀取失敗（resolve_target 248-250）
    let t_m_err = TestEnv::posix()
        .with_current("0.5.2", None)
        .with_fs_fault_read_suffix("release-manifest.json");
    let ver_exe = t_m_err.install_root().join("versions/0.5.2/bin/serialwrap");
    let t_m_err = t_m_err.with_current_exe_path(&ver_exe);
    assert!(resolve_target(&t_m_err.platform(), &[]).is_err());

    // 2) endpoint_resolve.rs：classify_root_yaml_shape、mapping_key_colon、save_runtime_config_preserving 與 EnvHome::user_home
    // 各種不合法或複雜 YAML 結構
    for (yaml_body, expect_ok) in [
        ("  indented: 1\n", false),
        ("- seq_item\n", false),
        ("{}\n# trailing comment\n", true),
        ("\"a\\\"b\": 1\n'c''d': 2 # inline\nsupervision_mode: on-demand\n", true),
    ] {
        let t_y = TestEnv::posix();
        t_y.write_file(&t_y.config_path(), yaml_body.as_bytes());
        let res = t_y.with_cli_ctx(|ctx| {
            save_runtime_config_preserving(ctx, Some("on-demand"), Some("unix:///tmp/s.sock"))
        });
        assert_eq!(res.is_ok(), expect_ok, "yaml={yaml_body:?} res={res:?}");
    }

    // 讀檔失敗與寫檔失敗路徑（save_runtime_config_preserving 873 / 879-882 / 892）
    let t_rf = TestEnv::posix().with_fs_fault_read_suffix("config.yaml");
    t_rf.write_file(&t_rf.config_path(), b"supervision_mode: on-demand\n");
    assert!(t_rf
        .with_cli_ctx(|ctx| save_runtime_config_preserving(ctx, Some("on-demand"), None))
        .is_err());

    let t_wf = TestEnv::posix().with_fs_fault_write_suffix("config.yaml");
    assert!(t_wf
        .with_cli_ctx(|ctx| save_runtime_config_preserving(ctx, Some("on-demand"), None))
        .is_err());

    // EnvHome::user_home：SERIALWRAP_CONFIG=~tester/cfg.yaml
    let t_eu = TestEnv::posix().with_var("SERIALWRAP_CONFIG", "~tester/cfg.yaml");
    let (rc_eu, _, _) = t_eu.run(&["supervision-mode"]);
    assert_eq!(rc_eu, 0);
}

#[test]
fn gap_remote_connect_service_event_rpc_and_bench_state_paths() {
    // 1) remote_tunnel：parse_target 邊界、registry_lock 失敗、open_tunnel 寫檔失敗觸發 cleanup_spawn
    assert!(parse_target(":48700").is_err());
    assert!(parse_target("a@b@c:48700").is_err());
    assert!(parse_target("u@:48700").is_err());
    assert!(parse_target("host:9999999999999999999999999999999999").is_err());

    // registry_lock 失敗
    let t_rl = TestEnv::posix()
        .with_which("ssh", "/usr/bin/ssh")
        .with_tunnel_ready()
        .with_fs_fault_lock(PalErrorKind::PermissionDenied);
    let (rc_rl, out_rl, _) = t_rl.run(&["remote", "status"]);
    assert_eq!(rc_rl, 1, "out={out_rl}");
    assert_eq!(s(&json(&out_rl), "error_code"), "INTERNAL_ERROR");

    // open_tunnel 在 spawn 後首次 registry.write 失敗 → 觸發 cleanup_spawn（open_tunnel 463-464, 503-511）
    // 預先於 <run_dir>/remote/49101.json 建立同名目錄，讓 rename 原子覆蓋以 IsADirectory 失敗
    let t_ow1 = TestEnv::posix()
        .with_which("ssh", "/usr/bin/ssh")
        .with_tunnel_ready();
    std::fs::create_dir_all(t_ow1.run_dir().join("remote/49101.json")).unwrap();
    let (rc_ow1, out_ow1, _) = t_ow1.run(&[
        "remote",
        "-L",
        "u@relay:49101",
        "--remote-socket",
        "/tmp/r.sock",
    ]);
    assert_eq!(rc_ow1, 1, "out={out_ow1}");
    assert_eq!(s(&json(&out_ow1), "error_code"), "INTERNAL_ERROR");
    assert_eq!(t_ow1.tunnel().spawned().len(), 1);
    assert_eq!(t_ow1.tunnel().terminated(), vec![4000]);
    assert!(t_ow1.run_dir().join("remote/49101.json").is_dir());

    // 2) connect_cmd：bench state 寫入失敗後 rollback_connect_open
    let b_yaml = "benches:\n  b1:\n    target: u@relay\n    remote_socket: /tmp/r.sock\n    local_port: 49103\n    ssh_opts: []\n    autossh: false\n";
    let t_conn = TestEnv::posix()
        .with_which("ssh", "/usr/bin/ssh")
        .with_tunnel_ready()
        .with_benches_yaml(b_yaml)
        .with_fs_fault_write_suffix("benches.state.json");
    let (rc_conn, out_conn, _) = t_conn.run(&["connect", "b1"]);
    assert_eq!(rc_conn, 1, "out={out_conn}");
    assert_eq!(s(&json(&out_conn), "error_code"), "BENCH_STATE_IO_ERROR");
    assert_eq!(t_conn.tunnel().spawned().len(), 1);
    assert_eq!(t_conn.tunnel().terminated(), vec![4000]);
    assert!(!t_conn.run_dir().join("remote/49103.json").exists());
    assert!(json(&out_conn).get("rollback_warning").is_none());

    // 3) service_cmd：py_type_name（datetime、!!set、!!binary）於 config.yaml 序列化失敗
    for (bad_cfg, expected_type) in [
        ("supervision_mode: 2026-01-01 12:00:00\n", "datetime"),
        ("supervision_mode: !!set {a: null}\n", "set"),
        ("supervision_mode: !!binary R0lGODlh\n", "bytes"),
    ] {
        let t_sc = TestEnv::posix().with_config(bad_cfg);
        let (rc_sc, out_sc, _) = t_sc.run(&["service", "status"]);
        assert_eq!(rc_sc, 1, "cfg={bad_cfg} out={out_sc}");
        let result = json(&out_sc);
        assert_eq!(s(&result, "error_code"), "INTERNAL_ERROR");
        assert_eq!(s(&result, "message"),
            format!("Object of type {expected_type} is not JSON serializable"));
    }

    // 無關欄位的特殊 YAML 值不會進入 service 回應，不得序列化整份設定。
    for extra in ["2026-01-01 12:00:00", "!!set {a: null}", "!!binary R0lGODlh"] {
        let cfg = format!("supervision_mode: on-demand\nextra: {extra}\n");
        let t = TestEnv::posix().with_config(&cfg);
        let (rc, out, _) = t.run(&["service", "status"]);
        assert_eq!(rc, 2, "cfg={cfg} out={out}");
        let result = json(&out);
        assert_eq!(result.get("ok"), Some(&PyValue::Bool(false)));
        assert_eq!(s(&result, "error_code"), "NO_SYSTEMD");
        assert_eq!(s(&result, "mode"), "on-demand");
    }

    // 4) rpc_cmds：--bench 含非 UTF-8 位元組且回顯於錯誤訊息 → internal_error (exit 1, stdout 空)
    let bad_bench = format!("bad{}", tainted_byte(0xff));
    let t_rb = TestEnv::posix();
    let mut ns_rb = Namespace::default();
    ns_rb.vals.insert("bench".into(), ArgValue::Str(bad_bench));
    let (rc_rb, out_rb, err_rb) = t_rb.with_cli_ctx_io(|ctx| {
        run_rpc(ctx, &ns_rb, "session.list", PyValue::Dict(PyDict::new()))
    });
    assert_eq!(rc_rb, 1);
    assert!(out_rb.is_empty());
    assert!(err_rb.contains("not valid UTF-8"), "{err_rb}");

    // 5) HOME 缺席時以 passwd 家目錄展開明示的 benches 設定檔。
    let t_bs_base = TestEnv::posix().with_tunnel_ready();
    let pw_fix = t_bs_base.passwd_home_fixture();
    let pw_home = pw_fix.path().join("passwd-home");
    t_bs_base.write_file(&pw_home.join("cfg/benches.yaml"), b"benches:\n  unique_bench:\n    target: u@relay\n    remote_socket: /tmp/r.sock\n    local_port: 49104\n    ssh_opts: []\n    autossh: false\n");
    let t_bs = t_bs_base.with_passwd_home(&pw_home);
    let (rc_bs, out_bs, err_bs) = t_bs.with_cli_ctx_io(|ctx| {
        ctx.env = sw_proto::runtime_paths::EnvSnapshot::from_pairs(vec![(
            "SERIALWRAP_BENCHES_FILE".to_string(),
            "~/cfg/benches.yaml".to_string(),
        )]);
        sw_cli::commands::benches_cmd::run_benches(&Namespace::default(), ctx)
    });
    assert_eq!(rc_bs, 0, "{out_bs} {err_bs}");
    assert!(err_bs.is_empty(), "{err_bs}");
    assert_eq!(json(&out_bs).get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(out_bs_codes(&out_bs), vec!["unique_bench"]);

    // 保留上方 HOME 缺席的 passwd fallback，另從正式 CLI 分派驗證同一份設定。
    let t_bs = t_bs
        .with_var("HOME", &pw_home.to_string_lossy())
        .with_var("SERIALWRAP_BENCHES_FILE", "~/cfg/benches.yaml");
    let (rc, out, err) = t_bs.run(&["benches"]);
    assert_eq!(rc, 0, "{out} {err}");
    assert!(err.is_empty(), "{err}");
    assert_eq!(json(&out).get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(out_bs_codes(&out), vec!["unique_bench"]);

}

#[test]
fn gap_setup_cmd_assets_staging_rollback_args_and_daemon_verify() {
    // 1) --rollback 與 --with-com0com 互斥 → INVALID_ARGS (exit 2)
    let t_mut = TestEnv::windows();
    let (rc_m, out_m, _) = t_mut.run(&["setup", "--rollback", "--with-com0com"]);
    assert_eq!(rc_m, 2);
    assert_eq!(s(&json(&out_m), "error_code"), "INVALID_ARGS");

    // 2) materialize_assets：write_asset 寫檔失敗 / mkdirs 失敗；--force 遇既有含 timeout_recovery_keys 與損壞 YAML
    let t_wfail = TestEnv::posix()
        .with_supervisor_state("on-demand", false, false)
        .with_fs_fault_write_suffix("default.yaml");
    let (rc_wf, out_wf, _) = t_wfail.run(&["setup", "--on-demand"]);
    assert_eq!(rc_wf, 1, "out={out_wf}");
    assert_eq!(s(&json(&out_wf), "error_code"), "INTERNAL_ERROR");

    let t_mfail = TestEnv::posix()
        .with_supervisor_state("on-demand", false, false)
        .with_fs_fault_mkdirs_suffix("profiles");
    let (rc_mf, out_mf, _) = t_mfail.run(&["setup", "--on-demand"]);
    assert_eq!(rc_mf, 1, "out={out_mf}");

    let t_force = TestEnv::posix().with_supervisor_state("on-demand", false, false);
    t_force.write_file(
        &t_force.config_dir().join("profiles/default.yaml"),
        b"profiles:\n  p1:\n    platform: prpl\n    timeout_recovery_keys: [CTRL_C]\n",
    );
    let (rc_f, out_f, _) = t_force.run(&["setup", "--on-demand", "--force"]);
    assert_eq!(rc_f, 0, "out={out_f}");

    let t_badp = TestEnv::posix().with_supervisor_state("on-demand", false, false);
    t_badp.write_file(
        &t_badp.config_dir().join("profiles/default.yaml"),
        b"\xff\xfe",
    );
    let (rc_bp, out_bp, _) = t_badp.run(&["setup", "--on-demand", "--force"]);
    assert_eq!(rc_bp, 1, "out={out_bp}");

    // 3) stage_system_profiles（已有含 timeout_recovery_keys 與需遷移的既有 system-profiles）
    //    及 system_profile_migration_argv / service_argv（systemd-system + --with-sudo）
    let t_sys = TestEnv::posix()
        .with_systemd(true)
        .with_supervisor_state("systemd-system", false, false);
    let staging_def = t_sys
        .home()
        .join(".local/share/serialwrap/system-profiles/default.yaml");
    t_sys.write_file(
        &staging_def,
        b"profiles:\n  p1:\n    platform: prpl\n",
    );
    let (rc_sys, out_sys, _) = t_sys.run(&["setup", "--system", "--with-sudo"]);
    assert_eq!(rc_sys, 0, "out={out_sys}");
    let staged = std::fs::read_to_string(&staging_def).unwrap();
    let parsed = sw_proto::yaml11::safe_load(&staged).unwrap();
    let sw_proto::yaml11::YValue::Map(root) = parsed else { panic!("{staged}") };
    let Some(sw_proto::yaml11::YValue::Map(profiles)) = root.get_str("profiles") else { panic!("{staged}") };
    let expected = sw_proto::yaml11::safe_load("platform: prpl\ntimeout_recovery_keys: [CTRL_C]\n").unwrap();
    assert_eq!(profiles.get_str("p1"), Some(&expected), "{staged}");
    let calls = t_sys.calls();
    let migration_argv = vec![
        "sudo".to_string(), "env".to_string(),
        "SW_INTERNAL_P290_MIGRATE_SYSTEM_PROFILES=1".to_string(),
        std::env::current_exe().unwrap().to_string_lossy().into_owned(),
    ];
    let migrations: Vec<_> = calls.iter().filter(|argv|
        argv.iter().any(|arg| arg == "SW_INTERNAL_P290_MIGRATE_SYSTEM_PROFILES=1")).collect();
    assert_eq!(migrations, vec![&migration_argv], "{calls:?}");

    // 4) 外部 bundle 執行 setup 時 current-release.json 損壞 → current_read_failed
    let t_ext = TestEnv::posix()
        .with_supervisor_state("on-demand", false, false)
        .with_current("0.5.2", None);
    let ext_bundle = t_ext.home().join("ext-bundle");
    let ver_src = t_ext.install_root().join("versions/0.5.2");
    t_ext.write_file(
        &ext_bundle.join("release-manifest.json"),
        &std::fs::read(ver_src.join("release-manifest.json")).unwrap(),
    );
    t_ext.write_file(&ext_bundle.join("bin/serialwrap"), b"bin");
    t_ext.write_file(&t_ext.install_root().join("current-release.json"), b"{corrupt");
    let t_ext = t_ext.with_current_exe_path(&ext_bundle.join("bin/serialwrap"));
    let (rc_ext, out_ext, _) = t_ext.run(&["setup"]);
    assert_eq!(rc_ext, 2, "out={out_ext}");
    assert_eq!(s(&json(&out_ext), "reason"), "current_read_failed");

    // 5) 舊 daemon 與安裝版指紋不同，重啟後分別驗相符與不相符。
    for (after_fp, expected_after) in [("a1b2c3d4e5f6", "match"), ("different0001", "mismatch")] {
        let base = TestEnv::posix().with_real_service().with_systemd(true)
            .with_config("supervision_mode: systemd-user\n");
        let root = base.bundle_dir();
        let version = sw_cli::CLI_VERSION;
        let ver = root.join("versions").join(version);
        support::write_complete_bundle(&ver, version, "x86_64-unknown-linux-gnu", false, &[], &[]);
        let manifest = ver.join("release-manifest.json");
        let raw = std::fs::read_to_string(&manifest).unwrap();
        let needle = "\"state_schema\":\"python-state-v0\"";
        let updated = raw.replacen(needle, "\"code_fingerprint\":\"a1b2c3d4e5f6\",\"state_schema\":\"python-state-v0\"", 1);
        assert_ne!(raw, updated);
        std::fs::write(&manifest, updated).unwrap();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        for name in ["serialwrap", "serialwrapd"] {
            std::fs::copy(ver.join("bin").join(name), root.join("bin").join(name)).unwrap();
        }
        base.write_file(&root.join("current-release.json"), format!(r#"{{"bundle_version":"{version}","dir":"versions/{version}"}}"#).as_bytes());
        let ep = base.default_socket();
        let t = base.with_var("SERIALWRAP_INSTALL_ROOT", &root.to_string_lossy())
            .with_var("SERIALWRAP_RELEASE_MANIFEST", &manifest.to_string_lossy())
            .with_command(&["systemctl", "--user", "is-active", "serialwrap"], 0, "active\n", "")
            .with_command(&["systemctl", "--user", "daemon-reload"], 0, "", "")
            .with_command(&["systemctl", "--user", "enable", "serialwrap"], 0, "", "")
            .with_command(&["systemctl", "--user", "restart", "serialwrap"], 0, "", "")
            .with_rpc_ok(&ep, "health.status", r#"{"ok":true,"pid":1234}"#)
            .with_rpc_ok(&ep, "mcu.status", r#"{"ok":true,"flashing":false}"#);
        t.rpc().respond_seq(&ep, "health.ping", &[
            r#"{"ok":true,"code_fingerprint":"deadbeef0001"}"#,
            &format!(r#"{{"ok":true,"code_fingerprint":"{after_fp}"}}"#),
        ]);
        let (rc, out, err) = t.run(&["setup", "--user"]);
        assert_eq!(rc, 0, "{out} {err}");
        let result = json(&out);
        let code = result.get("daemon_code").unwrap();
        assert_eq!(s(code, "action"), "restarted");
        assert_eq!(s(code, "after"), expected_after);
        assert_eq!(t.rpc().request_count(&ep, "health.ping"), 2);
        let calls = t.calls();
        let restart_argv = vec!["systemctl".to_string(), "--user".to_string(),
            "restart".to_string(), "serialwrap".to_string()];
        assert_eq!(calls.iter().filter(|argv| **argv == restart_argv).count(), 1,
            "after={expected_after} calls={calls:?}");
        assert!(!calls.iter().any(|argv| argv == &vec!["systemctl", "--user", "start", "serialwrap"]),
            "after={expected_after} calls={calls:?}");
        if expected_after == "mismatch" {
            assert!(err.contains("after=mismatch"), "{err}");
        } else {
            assert!(err.is_empty(), "{err}");
        }
    }

}
