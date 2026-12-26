//! 0.5.3 覆蓋補測（sw-cli 二）：`event_cmd`、`profile_cmd`、`rpc_cmds`、`commands/mod` 與 `skill_cmd`。
//!
//! 驗證每個子命令的錯誤分類、on-demand 自動啟動重試、離線 regex 錯誤、保留來源檢查、
//! 孤立 surrogate 編碼失敗與 stdout 寫入錯誤處理。

mod support;

use std::io::{self, Write};

use support::*;
use sw_cli::argparse::{ArgValue, Namespace};
use sw_cli::commands::dispatch;
use sw_cli::commands::event_cmd::{dispatch_event, event_params};
use sw_cli::commands::profile_cmd::{bootloader_check, profile_test_check, run_profile_test};
use sw_cli::commands::rpc_cmds::{check_completion_regex, request_for};
use sw_cli::ctx::{CliCtx, TextIo};
use sw_proto::pyfmt::escape_surrogate;
use sw_proto::pyjson::PyValue;
use sw_proto::pypath::{HomeLookup, PathFlavor};
use sw_proto::runtime_paths::{EnvSnapshot, NativeTraits, RuntimePaths};

fn tainted_byte(byte: u8) -> String {
    let mut out = String::new();
    escape_surrogate(0xDC00 + u32::from(byte), &mut out);
    out
}

// ---- skill_cmd + commands/mod ---------------------------------------------------------

#[test]
fn skill_cmd_platform_flags_and_dispatch_reserved_sources_and_unknown_path() {
    // 1) skill --platform windows / linux
    let t = TestEnv::posix();
    let (rc_w, out_w, _) = t.run(&["skill", "--platform", "windows"]);
    assert_eq!(rc_w, 0);
    assert_eq!(out_w, sw_proto::pycompat::universal_newlines(sw_cli::assets::SKILL_WINDOWS_MD));

    let (rc_l, out_l, _) = t.run(&["skill", "--platform", "linux"]);
    assert_eq!(rc_l, 0);
    assert_eq!(out_l, sw_proto::pycompat::universal_newlines(sw_cli::assets::SKILL_MD));
    assert_ne!(out_w, out_l, "兩平台出貨文件必須保持各自內容");

    // 2) device release / session interactive-open 拒絕保留來源（system:* → SOURCE_RESERVED）
    let (rc_dr, out_dr, _) = t.run(&[
        "device",
        "release",
        "--selector",
        "COM0",
        "--source",
        "system:recovery",
        "--reason",
        "test",
    ]);
    assert_eq!(rc_dr, 1, "{out_dr}");
    assert_eq!(s(&json(&out_dr), "error_code"), "SOURCE_RESERVED");

    let (rc_io, out_io, _) = t.run(&[
        "session",
        "interactive-open",
        "--selector",
        "COM0",
        "--owner",
        "system:internal",
    ]);
    assert_eq!(rc_io, 1, "{out_io}");
    assert_eq!(s(&json(&out_io), "error_code"), "SOURCE_RESERVED");

    // 3) commands::dispatch 遇到空／未知 path → INVALID_ARGS, exit 2；request_for 回 None
    let ns_empty = Namespace::default();
    assert!(request_for(&ns_empty).is_none());
    let (rc_u, out_u, err_u) = t.with_cli_ctx_io(|ctx| dispatch(ctx, &ns_empty));
    assert_eq!(rc_u, 2);
    assert_eq!(s(&json(&out_u), "error_code"), "INVALID_ARGS");
    assert!(err_u.contains("failed: INVALID_ARGS"), "{err_u}");
}

// ---- rpc_cmds.rs ----------------------------------------------------------------------

#[test]
fn rpc_cmds_covers_crash_timeout_autostart_branches_and_completion_regex() {
    // 1) config.yaml socket_path 非字串 → ResolveFailure::Crash → internal_error (exit 1, stdout 空)
    let t_crash = TestEnv::posix().with_config("socket_path: 123\n");
    let (rc_c, out_c, err_c) = t_crash.run(&["session", "list"]);
    assert_eq!(rc_c, 1);
    assert!(out_c.is_empty());
    assert!(err_c.contains("TypeError"), "{err_c}");

    // 2) --bench 含非 UTF-8 跳脫位元組且錯誤訊息含該 bench 名 → NOT_UTF8_MESSAGE (exit 1)
    let bad_bench = tainted_byte(0xff);
    let mut ns_bench = Namespace::default();
    ns_bench.vals.insert("bench".into(), ArgValue::Str(bad_bench));
    ns_bench.vals.insert("cmd".into(), ArgValue::Str("session".into()));
    ns_bench.vals.insert("session_cmd".into(), ArgValue::Str("list".into()));
    let t_nb = TestEnv::posix();
    let (rc_nb, out_nb, err_nb) = t_nb.with_cli_ctx_io(|ctx| dispatch(ctx, &ns_bench));
    assert_eq!(rc_nb, 1);
    assert!(out_nb.is_empty());
    assert!(err_nb.contains("not valid UTF-8"), "{err_nb}");

    // 3) --timeout -1 → ClientCrash::InvalidTimeout → internal_error (exit 1)
    let (rc_to, out_to, err_to) = t_nb.run(&["--timeout", "-1", "session", "list"]);
    assert_eq!(rc_to, 1);
    assert!(out_to.is_empty());
    assert!(err_to.contains("serialwrap: internal error:"), "{err_to}");

    // 4) Windows on-demand 自動啟動（Started、AlreadyUp、Failed）
    let tw_start = TestEnv::windows()
        .with_config("supervision_mode: on-demand\n")
        .with_rpc_after_spawn(TestEnv::win_endpoint(), &["health.ping", "health.status", "session.list"]);
    tw_start.write_file(&tw_start.bundle_dir().join("bin/serialwrapd.exe"), b"fake");
    let (rc_st, out_st, err_st) = tw_start.run(&["session", "list"]);
    assert_eq!(rc_st, 0, "out={out_st} err={err_st}");
    assert!(b(&json(&out_st), "ok"));
    assert!(err_st.contains("已自動啟動"), "{err_st}");

    // AlreadyUp：另一個行程持 autostart.lock 到 0.5 秒後釋放並已把 daemon 拉起
    let tw_up = TestEnv::windows()
        .with_config("supervision_mode: on-demand\n")
        .with_autostart_lock_holder(Some(0.5))
        .with_rpc_refused_then_ok(
            TestEnv::win_endpoint(),
            "session.list",
            r#"{"ok":true,"sessions":[]}"#,
        )
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "health.ping",
            r#"{"ok":true,"pong":true}"#,
        );
    let (rc_up, out_up, _) = tw_up.run(&["session", "list"]);
    assert_eq!(rc_up, 0, "{out_up}");
    assert!(b(&json(&out_up), "ok"));

    // Failed：無 serialwrapd.exe 導致自動啟動失敗 → stderr 印「on-demand 自動啟動失敗」
    let tw_fail = TestEnv::windows().with_config("supervision_mode: on-demand\n");
    let (rc_fl, out_fl, err_fl) = tw_fail.run(&["session", "list"]);
    assert_eq!(rc_fl, 2, "out={out_fl} err={err_fl}");
    assert!(err_fl.contains("on-demand 自動啟動失敗"), "{err_fl}");

    // 5) check_completion_regex：含非 UTF-8 跳脫 → INVALID_COMPLETION_REGEX；量詞溢位 → Crash (exit 1)
    let mut ns_esc = Namespace::default();
    ns_esc.vals.insert(
        "completion_regex".into(),
        ArgValue::Str(tainted_byte(0xfe)),
    );
    let (res_esc, out_esc, _) = t_nb.with_cli_ctx_io(|ctx| check_completion_regex(ctx, &ns_esc));
    assert_eq!(res_esc, Some(1));
    assert_eq!(s(&json(&out_esc), "error_code"), "INVALID_COMPLETION_REGEX");

    let mut ns_ov = Namespace::default();
    ns_ov.vals.insert(
        "completion_regex".into(),
        ArgValue::Str("a{9999999999999999999999999}".into()),
    );
    let (res_ov, out_ov, err_ov) = t_nb.with_cli_ctx_io(|ctx| check_completion_regex(ctx, &ns_ov));
    assert_eq!(res_ov, Some(1));
    assert!(out_ov.is_empty());
    assert!(err_ov.contains("serialwrap: internal error:"), "{err_ov}");

    // 6) request_for：缺數值／浮點欄位時 int()/float() 回 Null
    let mut ns_nulls = Namespace::default();
    ns_nulls.vals.insert("cmd".into(), ArgValue::Str("session".into()));
    ns_nulls
        .vals
        .insert("session_cmd".into(), ArgValue::Str("recover".into()));
    let (m_rec, p_rec) = request_for(&ns_nulls).expect("session recover 應命中");
    assert_eq!(m_rec, "session.recover");
    assert_eq!(p_rec["timeout_s"], PyValue::Null);

    let mut ns_wal = Namespace::default();
    ns_wal.vals.insert("cmd".into(), ArgValue::Str("wal".into()));
    ns_wal.vals.insert("wal_cmd".into(), ArgValue::Str("export".into()));
    let (m_wal, p_wal) = request_for(&ns_wal).expect("wal export 應命中");
    assert_eq!(m_wal, "wal.range");
    assert_eq!(p_wal["limit"], PyValue::Null);
}

// ---- profile_cmd.rs -------------------------------------------------------------------

#[test]
fn profile_cmd_covers_unknown_profile_home_expansion_io_errors_and_regex_failures() {
    // 1) UNKNOWN_PROFILE（exit 0，含排序去重的 available 清單）
    let t = TestEnv::posix();
    t.write_file(
        &t.config_dir().join("profiles/demo.yaml"),
        b"profiles:\n  beta:\n    platform: linux\n    prompt_regex: '# $'\n  alpha:\n    platform: linux\n    prompt_regex: '# $'\n",
    );
    let sample = t.home().join("sample.log");
    t.write_file(&sample, b"root@host:# \n");
    let (rc_u, out_u, _) = t.run(&[
        "profile",
        "test",
        "--profile",
        "nonexistent",
        "--sample",
        &sample.display().to_string(),
    ]);
    assert_eq!(rc_u, 0, "{out_u}");
    let ju = json(&out_u);
    assert!(!b(&ju, "ok"));
    assert_eq!(s(&ju, "error_code"), "UNKNOWN_PROFILE");
    let avail: Vec<&str> = ju["available"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| match v {
            PyValue::Str(s) => s.as_str(),
            _ => "",
        })
        .collect();
    assert_eq!(avail, vec!["alpha", "beta"]);

    // 2) 非 UTF-8 profile / sample / profile_dir → NOT_UTF8_MESSAGE (exit 1)
    let bad_s = tainted_byte(0xff);
    let mut ns_bad_p = Namespace::default();
    ns_bad_p.vals.insert("profile".into(), ArgValue::Str(bad_s.clone()));
    ns_bad_p
        .vals
        .insert("sample".into(), ArgValue::Str(sample.display().to_string()));
    let (rc_bp, out_bp, err_bp) = t.with_cli_ctx_io(|ctx| run_profile_test(ctx, &ns_bad_p));
    assert_eq!(rc_bp, 1);
    assert!(out_bp.is_empty());
    assert!(err_bp.contains("not valid UTF-8"), "{err_bp}");

    let mut ns_bad_s = Namespace::default();
    ns_bad_s.vals.insert("profile".into(), ArgValue::Str("alpha".into()));
    ns_bad_s.vals.insert(
        "profile_dir".into(),
        ArgValue::Str(t.config_dir().join("profiles").display().to_string()),
    );
    ns_bad_s.vals.insert("sample".into(), ArgValue::Str(bad_s.clone()));
    // 讀不到 sample 時先回 SAMPLE_READ_FAILED（exit 0）
    let (rc_sr, out_sr, _) = t.with_cli_ctx_io(|ctx| run_profile_test(ctx, &ns_bad_s));
    assert_eq!(rc_sr, 0);
    assert_eq!(s(&json(&out_sr), "error_code"), "SAMPLE_READ_FAILED");

    // 讀得到 sample 但 sample 路徑本身含非 UTF-8 → 觸發 run_profile_test 輸出前的 NOT_UTF8_MESSAGE（exit 1）
    struct SampleOkFs {
        inner: std::sync::Arc<dyn sw_pal::fs_ops::FsOps>,
        target: std::path::PathBuf,
    }
    impl sw_pal::traits::FsRead for SampleOkFs {
        fn read(&self, path: &std::path::Path) -> sw_pal::traits::PalResult<Vec<u8>> {
            if path == self.target {
                return Ok(b"root@dut:/# \n".to_vec());
            }
            self.inner.read(path)
        }
        fn exists(&self, path: &std::path::Path) -> bool { self.inner.exists(path) }
        fn is_dir(&self, path: &std::path::Path) -> bool { self.inner.is_dir(path) }
        fn is_file(&self, path: &std::path::Path) -> bool { self.inner.is_file(path) }
        fn list_dir(&self, path: &std::path::Path) -> sw_pal::traits::PalResult<Vec<String>> {
            self.inner.list_dir(path)
        }
    }
    impl sw_pal::fs_ops::FsOps for SampleOkFs {
        fn write_file(&self, p: &std::path::Path, b: &[u8]) -> sw_pal::traits::PalResult<()> {
            self.inner.write_file(p, b)
        }
        fn mkdirs(&self, p: &std::path::Path) -> sw_pal::traits::PalResult<()> {
            self.inner.mkdirs(p)
        }
    }
    let bad_path = std::path::PathBuf::from(sw_cli::argv::decode(&bad_s));
    let t_bad_ok = TestEnv::posix().with_fs_wrapper(|inner| {
        std::sync::Arc::new(SampleOkFs {
            inner,
            target: bad_path.clone(),
        })
    });
    t_bad_ok.write_file(
        &t_bad_ok.config_dir().join("profiles/alpha.yaml"),
        b"profiles:\n  alpha:\n    platform: linux\n",
    );
    let mut ns_bad_ok = Namespace::default();
    ns_bad_ok.vals.insert("profile".into(), ArgValue::Str("alpha".into()));
    ns_bad_ok.vals.insert("sample".into(), ArgValue::Str(bad_s));
    let (rc_bok, out_bok, err_bok) = t_bad_ok.with_cli_ctx_io(|ctx| run_profile_test(ctx, &ns_bad_ok));
    assert_eq!(rc_bok, 1);
    assert!(out_bok.is_empty());
    assert!(err_bok.contains("not valid UTF-8"), "{err_bok}");

    // 3) defaults.log_dir 的 ~ 與 ~tester 展開（覆蓋 CliProfileFs::expanduser、path_flavor、SysEnvHome）及讀取 I/O 失敗（os_error）
    let t_home_base = TestEnv::posix().with_fs_fault_read_suffix("z_broken.yaml");
    let pw_fix = t_home_base.passwd_home_fixture();
    let pw_home = pw_fix.path().join("passwd-home");
    let t_home = t_home_base.with_passwd_home(&pw_home);
    let pdir = t_home.config_dir().join("myprofiles");
    t_home.write_file(
        &pdir.join("a_good.yaml"),
        b"defaults:\n  log_dir: ~/logs\nprofiles:\n  t1:\n    platform: linux\n    log_dir: ~tester/logs\n",
    );
    t_home.write_file(&pdir.join("z_broken.yaml"), b"profiles: {}");
    let mut ns_home = Namespace::default();
    ns_home.vals.insert("profile".into(), ArgValue::Str("alpha".into()));
    ns_home
        .vals
        .insert("profile_dir".into(), ArgValue::Str(pdir.display().to_string()));
    ns_home
        .vals
        .insert("sample".into(), ArgValue::Str(sample.display().to_string()));
    // 清空 ctx.env 讓 HOME 缺席，迫使 defaults.log_dir 的 ~ 展開呼叫 SysEnvHome::current_user_home()，
    // profiles.t1.log_dir 的 ~tester 展開呼叫 SysEnvHome::user_home()，隨後讀 z_broken.yaml 觸發 os_error
    let (rc_io, out_io, err_io) = t_home.with_cli_ctx_io(|ctx| {
        ctx.env = sw_proto::runtime_paths::EnvSnapshot::from_pairs(Vec::<(String, String)>::new());
        run_profile_test(ctx, &ns_home)
    });
    assert_eq!(rc_io, 1, "out={out_io} err={err_io}");
    assert!(out_io.is_empty());
    assert!(err_io.contains("serialwrap: internal error:"), "{err_io}");

    // Windows 路徑風格（覆蓋 CliProfileFs::path_flavor Windows 分支）
    let tw_prof = TestEnv::windows();
    let (rc_wp, out_wp, _) = tw_prof.run(&[
        "profile",
        "test",
        "--profile",
        "nonexistent",
        "--sample",
        &sample.display().to_string(),
    ]);
    assert_eq!(rc_wp, 0);
    assert_eq!(s(&json(&out_wp), "error_code"), "UNKNOWN_PROFILE");

    // 4) bootloader_check 與 profile_test_check：空 pattern、re.error、ValueError（(?a)(?u)）、OverflowError、Recursion
    let b_empty = bootloader_check("", Some("U-Boot>"));
    assert_eq!(b_empty.get("matched"), Some(&PyValue::Bool(false)));
    assert_eq!(b_empty.get("error"), Some(&PyValue::Null));

    let b_re_err = bootloader_check("[unclosed", Some("U-Boot>"));
    assert_eq!(b_re_err.get("matched"), Some(&PyValue::Bool(false)));
    assert!(b_re_err.get("error").is_some_and(|v| !matches!(v, PyValue::Null)));

    let b_uncaught = bootloader_check("a{9999999999999999999999999}", Some("aaa"));
    assert!(b_uncaught.get("error").is_some_and(|v| !matches!(v, PyValue::Null)));

    let p_val_err = profile_test_check("(?a)(?u)x", "x");
    assert!(p_val_err.get("error").is_some_and(|v| !matches!(v, PyValue::Null)));

    let deep = format!("{}{}", "(".repeat(500), ")".repeat(500));
    let p_rec = profile_test_check(&deep, "x");
    assert!(
        matches!(p_rec.get("error"), Some(PyValue::Str(m)) if m.contains("recursion")),
        "{p_rec:?}"
    );

    let p_untrans = profile_test_check(r"\ud800", "x");
    assert!(
        matches!(p_untrans.get("error"), Some(PyValue::Str(m)) if m.contains("untranslatable")),
        "{p_untrans:?}"
    );

    // 在 run_profile_test 內觸發 Uncaught regex 例外 → internal_error (exit 1)
    let t_reg = TestEnv::posix();
    t_reg.write_file(
        &t_reg.config_dir().join("profiles/badre.yaml"),
        b"profiles:\n  boom:\n    platform: linux\n    prompt_regex: 'a{9999999999999999999999999}'\n",
    );
    let (rc_br, out_br, err_br) = t_reg.run(&[
        "profile",
        "test",
        "--profile",
        "boom",
        "--sample",
        &sample.display().to_string(),
    ]);
    assert_eq!(rc_br, 1);
    assert!(out_br.is_empty());
    assert!(err_br.contains("serialwrap: internal error:"), "{err_br}");
}

// ---- event_cmd.rs ---------------------------------------------------------------------

struct FailingWriter {
    kind: Option<io::ErrorKind>,
    raw_errno: Option<i32>,
}

impl Write for FailingWriter {
    fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
        if let Some(code) = self.raw_errno {
            return Err(io::Error::from_raw_os_error(code));
        }
        match self.kind {
            Some(k) => Err(io::Error::new(k, "injected write error")),
            None => Err(io::Error::other("plain write error")),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct Lookup<'a>(&'a dyn sw_pal::SysEnv);
impl HomeLookup for Lookup<'_> {
    fn current_user_home(&self) -> Option<String> {
        self.0.current_user_home()
    }
    fn user_home(&self, user: &str) -> Option<String> {
        self.0.user_home(user)
    }
}

#[test]
fn event_cmd_covers_unknown_subcommand_timeouts_surrogates_autostart_and_stdout_io_errors() {
    let t = TestEnv::posix();

    // 1) 缺 event_cmd（context = "event.None"）→ UNKNOWN_EVENT_CMD (exit 2)
    let ns_none = Namespace::default();
    let (rc_n, out_n, _) = t.with_cli_ctx_io(|ctx| dispatch_event(ctx, &ns_none));
    assert_eq!(rc_n, 2);
    assert_eq!(s(&json(&out_n), "error_code"), "UNKNOWN_EVENT_CMD");
    assert_eq!(json(&out_n)["cmd"], PyValue::Null);

    // 2) endpoint 解析失敗：--bench 缺記憶、--bench 非 UTF-8、config socket_path 非字串（Crash → python_exc_text）
    let (rc_bm, out_bm, _) = t.run(&["--bench", "missing", "event", "list"]);
    assert_eq!(rc_bm, 1);
    assert_eq!(s(&json(&out_bm), "error_code"), "BENCH_ENDPOINT_NOT_REMEMBERED");

    let mut ns_nb = Namespace::default();
    ns_nb
        .vals
        .insert("bench".into(), ArgValue::Str(tainted_byte(0xff)));
    ns_nb.vals.insert("event_cmd".into(), ArgValue::Str("list".into()));
    let (rc_nb, out_nb, err_nb) = t.with_cli_ctx_io(|ctx| dispatch_event(ctx, &ns_nb));
    assert_eq!(rc_nb, 1);
    assert!(out_nb.is_empty());
    assert!(err_nb.contains("not valid UTF-8"), "{err_nb}");

    let t_crash = TestEnv::posix().with_config("socket_path: 42\n");
    let (rc_cr, out_cr, _) = t_crash.run(&["event", "list"]);
    assert_eq!(rc_cr, 1);
    let jcr = json(&out_cr);
    assert_eq!(s(&jcr, "error_code"), "INTERNAL_ERROR");
    assert!(!s(&jcr, "message").starts_with("TypeError: "), "{jcr:?}");

    // 3) python_timeout_message 三分支：NaN、有限負數、+inf / 超界
    for (timeout_str, expected_msg) in [
        ("nan", "Invalid value NaN"),
        ("-1.5", "Timeout value out of range"),
        ("inf", "timestamp out of range"),
    ] {
        let (rc, out, _) = t.run(&["--timeout", timeout_str, "event", "list"]);
        assert_eq!(rc, 1, "timeout={timeout_str}");
        let j = json(&out);
        assert_eq!(s(&j, "error_code"), "INTERNAL_ERROR");
        assert!(
            s(&j, "message").contains(expected_msg),
            "timeout={timeout_str} got {j:?}"
        );
    }

    // 4) event_params 直接呼叫 add（覆蓋 read_rule_file）與含孤立 surrogate＋合法 NUL＋反斜線跳脫（覆蓋 encode_crash_text／wire_unit）
    let rule_ok = t.home().join("rule_ok.json");
    t.write_file(&rule_ok, br#"{"id":"r1","pattern":"ok"}"#);
    let mut ns_add_ok = Namespace::default();
    ns_add_ok.vals.insert("event_cmd".into(), ArgValue::Str("add".into()));
    ns_add_ok
        .vals
        .insert("file".into(), ArgValue::Str(rule_ok.display().to_string()));
    let parsed_ok = t
        .with_cli_ctx(|ctx| event_params(ctx, &ns_add_ok))
        .expect("合法規則檔應成功解析");
    assert_eq!(parsed_ok["id"], "r1");

    let t_surr = TestEnv::posix()
        .with_rpc_ok_default("event.rule_set", r#"{"ok":true}"#)
        .with_rpc_ok_default("event.rule_delete", r#"{"ok":true}"#);
    let rule_surr = t_surr.home().join("rule_surr.json");
    t_surr.write_file(
        &rule_surr,
        br#"{"nul":"\u0000","esc":"\\n","pair":"\uD800\uD801"}"#,
    );
    let (rc_sr, out_sr, _) =
        t_surr.run(&["event", "add", "--file", &rule_surr.display().to_string()]);
    assert_eq!(rc_sr, 1, "{out_sr}");
    let jsr = json(&out_sr);
    assert_eq!(s(&jsr, "error_code"), "INTERNAL_ERROR");
    assert!(s(&jsr, "message").contains("surrogates not allowed"), "{jsr:?}");

    // 單一孤立 surrogate（argv tainted）
    let mut ns_rm_bad = Namespace::default();
    ns_rm_bad.vals.insert("event_cmd".into(), ArgValue::Str("rm".into()));
    ns_rm_bad
        .vals
        .insert("rule_id".into(), ArgValue::Str(tainted_byte(0xfe)));
    let (rc_rm, out_rm, _) = t_surr.with_cli_ctx_io(|ctx| dispatch_event(ctx, &ns_rm_bad));
    assert_eq!(rc_rm, 1, "{out_rm}");
    assert!(
        s(&json(&out_rm), "message").contains("surrogates not allowed"),
        "{out_rm}"
    );
    assert!(t_surr.rpc().requests().is_empty(), "編碼失敗前不得送出任何 RPC 請求");

    // 5) Windows on-demand 自動啟動（Started、AlreadyUp、Failed）在 dispatch_event 的三條路徑
    let tw_start = TestEnv::windows()
        .with_config("supervision_mode: on-demand\n")
        .with_rpc_after_spawn(
            TestEnv::win_endpoint(),
            &["health.ping", "health.status", "event.rule_list"],
        );
    tw_start.write_file(&tw_start.bundle_dir().join("bin/serialwrapd.exe"), b"fake");
    let (rc_es, out_es, err_es) = tw_start.run(&["event", "list"]);
    assert_eq!(rc_es, 0, "out={out_es} err={err_es}");
    assert!(err_es.contains("已自動啟動"), "{err_es}");

    let tw_up = TestEnv::windows()
        .with_config("supervision_mode: on-demand\n")
        .with_autostart_lock_holder(Some(0.5))
        .with_rpc_refused_then_ok(
            TestEnv::win_endpoint(),
            "event.rule_list",
            r#"{"ok":true,"rules":[]}"#,
        )
        .with_rpc_ok(
            TestEnv::win_endpoint(),
            "health.ping",
            r#"{"ok":true,"pong":true}"#,
        );
    let (rc_eu, out_eu, _) = tw_up.run(&["event", "list"]);
    assert_eq!(rc_eu, 0, "{out_eu}");
    assert!(b(&json(&out_eu), "ok"));

    let tw_fail = TestEnv::windows().with_config("supervision_mode: on-demand\n");
    let (rc_ef, _, err_ef) = tw_fail.run(&["-v", "event", "list"]);
    assert_eq!(rc_ef, 2);
    assert!(err_ef.contains("on-demand 自動啟動失敗"), "{err_ef}");

    // 6) stdout 寫入失敗（BrokenPipe / raw os error / plain error → py_io_error_text 全分支）
    let t_io = TestEnv::posix().with_rpc_ok_default("event.rule_list", r#"{"ok":true,"rules":[]}"#);
    let pf = t_io.platform();
    let env_snap = EnvSnapshot::from_pairs(pf.env.vars());
    let native = NativeTraits {
        default_endpoint_is_tcp: false,
        path_flavor: PathFlavor::Posix,
    };
    let paths = RuntimePaths::resolve(&env_snap, native, &Lookup(pf.env.as_ref())).unwrap();
    let mut ns_list = Namespace::default();
    ns_list.vals.insert("event_cmd".into(), ArgValue::Str("list".into()));

    for (writer, expected_err) in [
        (
            FailingWriter {
                kind: Some(io::ErrorKind::BrokenPipe),
                raw_errno: None,
            },
            "[Errno 32] Broken pipe",
        ),
        (
            FailingWriter {
                kind: None,
                raw_errno: Some(28),
            },
            "[Errno 28]",
        ),
        (
            FailingWriter {
                kind: None,
                raw_errno: None,
            },
            "plain write error",
        ),
    ] {
        let mut out_w = writer;
        let mut err_buf = Vec::new();
        let rc = {
            let mut ctx = CliCtx {
                p: &pf,
                env: env_snap.clone(),
                paths: paths.clone(),
                io: TextIo::new(&mut out_w, &mut err_buf, "\n"),
                verbose: 0,
                cli_version: "test",
                autostart_lock: None,
            };
            dispatch_event(&mut ctx, &ns_list)
        };
        assert_eq!(rc, 1);
        let err_text = String::from_utf8_lossy(&err_buf);
        assert!(err_text.contains(expected_err), "預期 {expected_err}：{err_text}");
    }
}
