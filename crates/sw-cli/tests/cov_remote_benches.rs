//! 0.5.3 覆蓋補測（sw-cli 二）：`remote_tunnel`、`benches_cmd`、`connect_cmd` 與 `bench_state`。
//!
//! 涵蓋 target 解析邊界、registry 讀寫／取鎖失敗與 `io_path_message`、`open_tunnel` 中途失敗與清理失敗、
//! `wait_ready` 中斷（exit 130）與探測逾時、`status`／`close` 錯誤、`benches`／`connect` 的 panic 邊界、
//! 狀態檔損壞／I/O 錯誤、rollback 失敗與 orphan 隧道處理。

mod support;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use support::*;
use sw_cli::argparse::{ArgValue, Namespace};
use sw_cli::bench_state::{
    benches_yaml_path, forget, load_configured_benches, remember, remembered_bench_endpoint,
    state_path, BenchStateError,
};
use sw_cli::commands::benches_cmd::status_tunnels_from;
use sw_cli::commands::connect_cmd::run_connect;
use sw_cli::ctx::{CliCtx, TextIo};
use sw_cli::remote_tunnel::{
    close, compute_identity, open_tunnel, parse_target, resolve_ssh_bin, run_remote, status,
    Registry, Role, TunnelSpec, Via,
};
use sw_pal::process_tunnel::{ProcGroupRef, ProcessTunnel, TunnelProc};
use sw_pal::traits::{
    CmdOutput, InterruptScope, PalError, PalErrorKind, PalResult, SysEnv,
};
use sw_proto::pyjson::{PyDict, PyInt, PyValue};
use sw_proto::pypath::{HomeLookup, PathFlavor};
use sw_proto::runtime_paths::{EnvSnapshot, NativeTraits, RuntimePaths};

const B1_YAML: &str = "\
benches:
  B1:
    target: tester@relay.example
    remote_socket: /run/serialwrap/serialwrapd.sock
    local_port: 49001
    ssh_opts: []
    autossh: false
  B2:
    target: tester@relay.example
    remote_socket: /run/serialwrap/serialwrapd.sock
    local_port: 49002
    ssh_opts: []
    autossh: true
";

fn spec_expose(port: u16) -> TunnelSpec {
    TunnelSpec {
        role: Role::Expose,
        ssh_target: "tester@relay.example".into(),
        port,
        local: None,
        forward_src: Some("/tmp/sw.sock".into()),
        remote_socket: None,
        via: Via::Ssh,
        ssh_opts: Vec::new(),
        ready_timeout: 1.0,
    }
}

struct FlagInterruptScope(Arc<AtomicBool>);
impl InterruptScope for FlagInterruptScope {
    fn interrupted(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// 包裝現有 `SysEnv`：可注入 `interrupt_scope` 立即回傳中斷或失敗。
struct InterruptEnv {
    inner: Arc<dyn SysEnv>,
    flag: Arc<AtomicBool>,
    fail_scope: bool,
}

impl SysEnv for InterruptEnv {
    fn var(&self, k: &str) -> Option<String> {
        self.inner.var(k)
    }
    fn vars(&self) -> Vec<(String, String)> {
        self.inner.vars()
    }
    fn which(&self, bin: &str) -> Option<PathBuf> {
        self.inner.which(bin)
    }
    fn which_all(&self, bin: &str) -> Vec<PathBuf> {
        self.inner.which_all(bin)
    }
    fn user_in_group(&self, name: &str) -> bool {
        self.inner.user_in_group(name)
    }
    fn has_systemd(&self) -> bool {
        self.inner.has_systemd()
    }
    fn is_wsl(&self) -> bool {
        self.inner.is_wsl()
    }
    fn current_exe(&self) -> PalResult<PathBuf> {
        self.inner.current_exe()
    }
    fn realpath(&self, p: &Path) -> PalResult<PathBuf> {
        self.inner.realpath(p)
    }
    fn user_identity(&self) -> String {
        self.inner.user_identity()
    }
    fn pid(&self) -> u32 {
        self.inner.pid()
    }
    fn current_user_home(&self) -> Option<String> {
        self.inner.current_user_home()
    }
    fn user_home(&self, user: &str) -> Option<String> {
        self.inner.user_home(user)
    }
    fn local_appdata(&self) -> Option<PathBuf> {
        self.inner.local_appdata()
    }
    fn terminal_columns(&self) -> Option<u16> {
        self.inner.terminal_columns()
    }
    fn stdout_is_terminal(&self) -> bool {
        self.inner.stdout_is_terminal()
    }
    fn errno_name(&self, code: i32) -> Option<&'static str> {
        self.inner.errno_name(code)
    }
    fn system_config_dir(&self) -> String {
        self.inner.system_config_dir()
    }
    fn run(&self, argv: &[String], timeout: Option<Duration>) -> PalResult<CmdOutput> {
        self.inner.run(argv, timeout)
    }
    fn run_merged(&self, argv: &[String], timeout: Option<Duration>) -> PalResult<CmdOutput> {
        self.inner.run_merged(argv, timeout)
    }
    fn run_raw(
        &self,
        argv: &[String],
        env: Option<&[(std::ffi::OsString, std::ffi::OsString)]>,
        timeout: Option<Duration>,
    ) -> PalResult<sw_pal::traits::CmdOutputRaw> {
        self.inner.run_raw(argv, env, timeout)
    }
    fn interrupt_scope(&self) -> PalResult<Box<dyn InterruptScope>> {
        if self.fail_scope {
            return Err(PalError::plain(PalErrorKind::Io, "interrupt scope failed"));
        }
        Ok(Box::new(FlagInterruptScope(Arc::clone(&self.flag))))
    }
}

/// 可讓 `spawn_detached` 失敗、或 `terminate`/`alive` panic 或傳回 `WinTree` 的測試隧道替身。
struct FaultTunnel {
    supports_cm: bool,
    fail_spawn: bool,
    panic_on_terminate: bool,
    panic_on_alive_after_spawn: bool,
    wintree_group: bool,
    spawned_once: AtomicBool,
}

impl ProcessTunnel for FaultTunnel {
    fn spawn_detached(&self, _argv: &[String], _log: &Path) -> PalResult<TunnelProc> {
        if self.fail_spawn {
            return Err(PalError::plain(PalErrorKind::Io, "spawn detached failed"));
        }
        self.spawned_once.store(true, Ordering::SeqCst);
        Ok(TunnelProc {
            pid: 5150,
            group: if self.wintree_group {
                ProcGroupRef::WinTree
            } else {
                ProcGroupRef::Pgid(5150)
            },
            start_ticks: Some(98765),
        })
    }
    fn alive(&self, _p: &TunnelProc) -> bool {
        if self.panic_on_alive_after_spawn && self.spawned_once.load(Ordering::SeqCst) {
            panic!("alive check exploded");
        }
        true
    }
    fn terminate(&self, _p: &TunnelProc, _grace: Duration) -> PalResult<()> {
        if self.panic_on_terminate {
            panic!("terminate exploded");
        }
        Err(PalError::plain(PalErrorKind::Io, "cannot terminate"))
    }
    fn stderr_tail(&self, _log: &Path, _max: usize) -> String {
        "ssh failed tail".into()
    }
    fn supports_control_master(&self) -> bool {
        self.supports_cm
    }
}

struct EnvLookup<'a>(&'a dyn SysEnv);
impl HomeLookup for EnvLookup<'_> {
    fn current_user_home(&self) -> Option<String> {
        self.0.current_user_home()
    }
    fn user_home(&self, user: &str) -> Option<String> {
        self.0.user_home(user)
    }
}

fn run_with_platform<R>(
    pf: &sw_pal::Platform,
    f: impl FnOnce(&mut CliCtx<'_>) -> R,
) -> (R, String, String) {
    let pairs = pf.env.vars();
    let env = EnvSnapshot::from_pairs(pairs);
    let native = NativeTraits {
        default_endpoint_is_tcp: pf.caps.native_backend == sw_pal::BackendKind::Win,
        path_flavor: match pf.caps.path_flavor {
            sw_pal::PalPathFlavor::Windows => PathFlavor::Windows,
            sw_pal::PalPathFlavor::Posix => PathFlavor::Posix,
        },
    };
    let paths = RuntimePaths::resolve(&env, native, &EnvLookup(pf.env.as_ref())).unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let res = {
        let mut ctx = CliCtx {
            p: pf,
            env,
            paths,
            io: TextIo::new(&mut out, &mut err, "\n"),
            verbose: 0,
            cli_version: "test",
            autostart_lock: None,
        };
        f(&mut ctx)
    };
    (
        res,
        String::from_utf8_lossy(&out).into_owned(),
        String::from_utf8_lossy(&err).into_owned(),
    )
}

// ---- remote_tunnel::parse_target / compute_identity / resolve_ssh_bin -----------------

#[test]
fn parse_target_rejects_malformed_authority_extra_colon_bad_at_and_out_of_range_ports() {
    for bad in [
        "hostonly",
        ":7777",
        "host:",
        "host:abc",
        "a:b:7777",
        "@host:7777",
        "user@:7777",
        "u@h@x:7777",
    ] {
        let err = parse_target(bad).expect_err(&format!("應拒絕無效 target：{bad}"));
        assert_eq!(err.code, "INVALID_TARGET");
        assert!(err.message.unwrap().contains("target 需為"), "{bad}");
    }
    for bad_port in [
        "host:0",
        "host:65536",
        "host:9999999999999999999999999999999999999999",
    ] {
        let err = parse_target(bad_port).expect_err(&format!("應拒絕超界 port：{bad_port}"));
        assert_eq!(err.code, "INVALID_TARGET");
        assert!(err.message.unwrap().contains("port 超出範圍"), "{bad_port}");
    }
    assert_eq!(
        parse_target("tester@relay.example:7777\n").unwrap(),
        ("tester@relay.example".into(), 7777)
    );

    let mut s_auto = spec_expose(7777);
    s_auto.via = Via::Autossh;
    assert_ne!(compute_identity(&spec_expose(7777)), compute_identity(&s_auto));

    let t = TestEnv::posix().with_which_missing("autossh");
    let err = t
        .with_cli_ctx(|ctx| resolve_ssh_bin(ctx, Via::Autossh))
        .expect_err("缺 autossh 應回 SSH_NOT_FOUND");
    assert_eq!(err.code, "SSH_NOT_FOUND");
    assert!(err.message.unwrap().contains("autossh"));
}

// ---- Registry::lock / read / read_all / write / status / close 失敗分支 ----------------

#[test]
fn registry_and_status_close_handle_non_dict_json_missing_port_lock_errors_and_orphan_cm() {
    let t = TestEnv::posix().with_tunnel_ready();
    let reg = Registry::new(&t.run_dir());

    // 1) remote 目錄不存在時 read_all 回空清單
    assert!(reg.read_all().is_empty());

    // 2) 非物件 JSON（陣列）在 read / read_all 皆被忽略，缺 listen_port 的 state 在 write 被拒
    let bad_dir = t.run_dir().join("remote");
    std::fs::create_dir_all(&bad_dir).unwrap();
    t.write_file(&bad_dir.join("7001.json"), b"[1, 2, 3]");
    assert!(reg.read(7001).is_none());
    assert!(reg.read_all().is_empty());
    let no_port = PyDict::from_pairs(vec![("role".into(), PyValue::Str("connect".into()))]);
    assert!(reg.write(&no_port, 1234).is_err());

    // 3) 放入缺 listen_port 的 state JSON 與 orphan cm-7009 與含 PyInt::Big pid_start_ticks 的 state
    t.write_file(&bad_dir.join("7002.json"), br#"{"role":"connect","pid":12}"#);
    t.write_file(
        &bad_dir.join("7003.json"),
        br#"{"listen_port":7003,"role":"connect","pid":8888,"pid_start_ticks":999999999999999999999999999999999999999}"#,
    );
    t.write_file(&bad_dir.join("cm-7009"), b"orphan");
    t.tunnel().set_alive(8888, true);
    let st = t.with_cli_ctx(|ctx| status(ctx, &t.run_dir()));
    assert!(st.get_truthy("ok"));
    let list = match st.get("tunnels") {
        Some(PyValue::List(v)) => v,
        _ => panic!("tunnels"),
    };
    assert!(
        list.iter().any(|item| matches!(item, PyValue::Dict(d) if d.get("status") == Some(&PyValue::Str("orphan".into())))),
        "應回報 orphan cm-7009：{list:?}"
    );

    // 4) close 遇缺 listen_port 跳過；terminate 失敗時改寫 status=error；若狀態檔路徑變成目錄則 write 失敗回 INTERNAL_ERROR
    t.tunnel().terminate_fails(8888);
    let cl = t.with_cli_ctx(|ctx| close(ctx, &t.run_dir(), "all"));
    assert!(cl.get_truthy("ok"));
    let retained = reg.read(7003).expect("terminate 失敗應保留狀態檔");
    assert_eq!(retained.get("status"), Some(&PyValue::Str("error".into())));

    // 讓 7003.json 變成目錄以觸發 close 內 registry.write 失敗（io_path_message）
    std::fs::remove_file(bad_dir.join("7003.json")).unwrap();
    // 放一筆其他檔名（8001.json）卻宣告 listen_port: 7003，而 7003.json 是目錄，使 rename 失敗！
    std::fs::create_dir_all(bad_dir.join("7003.json")).unwrap();
    t.write_file(
        &bad_dir.join("8001.json"),
        br#"{"listen_port":7003,"role":"connect","pid":8888}"#,
    );
    let cl_err = t.with_cli_ctx(|ctx| close(ctx, &t.run_dir(), "7003"));
    assert!(!cl_err.get_truthy("ok"));
    assert_eq!(
        cl_err.get("error_code"),
        Some(&PyValue::Str("INTERNAL_ERROR".into()))
    );
    // 清理目錄以免干擾後續
    std::fs::remove_dir_all(bad_dir.join("7003.json")).unwrap();

    // 5) Registry::lock：mkdirs 失敗與 file_lock_exclusive 失敗在 status 與 close 皆回 INTERNAL_ERROR
    let t_mkdir = TestEnv::posix()
        .with_tunnel_ready()
        .with_fs_fault_mkdirs_suffix("/remote");
    let st_m = t_mkdir.with_cli_ctx(|ctx| status(ctx, &t_mkdir.run_dir()));
    assert_eq!(
        st_m.get("error_code"),
        Some(&PyValue::Str("INTERNAL_ERROR".into()))
    );
    let cl_m = t_mkdir.with_cli_ctx(|ctx| close(ctx, &t_mkdir.run_dir(), "all"));
    assert_eq!(
        cl_m.get("error_code"),
        Some(&PyValue::Str("INTERNAL_ERROR".into()))
    );

    let t_lock = TestEnv::posix()
        .with_tunnel_ready()
        .with_fs_fault_lock(PalErrorKind::PermissionDenied);
    let st_l = t_lock.with_cli_ctx(|ctx| status(ctx, &t_lock.run_dir()));
    assert_eq!(
        st_l.get("error_code"),
        Some(&PyValue::Str("INTERNAL_ERROR".into()))
    );
}

// ---- run_remote / open_tunnel / wait_ready / role_probe / run_probe / cleanup_spawn ---

#[test]
fn run_remote_validates_flags_local_range_endpoint_and_catches_panic() {
    // 1) 未配置 tunnel 時觸發 panic → run_remote catch_unwind 回 INTERNAL_ERROR JSON, exit 1
    let t_panic = TestEnv::posix();
    let (rc_p, out_p, err_p) = t_panic.run(&["remote", "status"]);
    assert_eq!(rc_p, 1);
    let jp = json(&out_p);
    assert_eq!(s(&jp, "error_code"), "INTERNAL_ERROR");
    assert!(s(&jp, "message").contains("tunnel"), "{jp:?}");
    assert!(err_p.contains("remote failed: INTERNAL_ERROR"), "{err_p}");

    // 2) 直接以非 List words 呼叫 run_remote → 當作空清單執行 status
    let t_ok = TestEnv::posix().with_tunnel_ready();
    let mut ns_empty = Namespace::default();
    ns_empty.vals.insert("words".into(), ArgValue::None);
    let (rc_e, out_e, _) = t_ok.with_cli_ctx_io(|ctx| run_remote(&ns_empty, ctx));
    assert_eq!(rc_e, 0, "{out_e}");
    assert!(b(&json(&out_e), "ok"));

    // 3) -R 與 -L 同時指定 → INVALID_ARGS
    let (rc_rl, out_rl, _) = t_ok.run(&["remote", "-R", "-L", "user@host:7777"]);
    assert_eq!(rc_rl, 1);
    assert_eq!(s(&json(&out_rl), "error_code"), "INVALID_ARGS");
    assert!(s(&json(&out_rl), "message").contains("-R 與 -L"), "{out_rl}");

    // 4) --local 搭配 -R（expose）→ INVALID_ARGS
    let (rc_lr, out_lr, _) = t_ok.run(&["remote", "-R", "--local", "7778", "user@host:7777"]);
    assert_eq!(rc_lr, 1);
    assert_eq!(s(&json(&out_lr), "error_code"), "INVALID_ARGS");
    assert!(s(&json(&out_lr), "message").contains("--local 僅用於"), "{out_lr}");

    // 5) --local 超界（0、70000、超大整數 BigInt）→ INVALID_ARGS
    for bad in ["0", "70000", "999999999999999999999999999999999999999999"] {
        let (rc, out, _) = t_ok.run(&["remote", "-L", "--local", bad, "user@host:7777"]);
        assert_eq!(rc, 1, "bad={bad}");
        let j = json(&out);
        assert_eq!(s(&j, "error_code"), "INVALID_ARGS");
        assert!(s(&j, "message").contains("--local 超出範圍"), "{j:?}");
    }

    // 6) expose 帶 --endpoint tcp://127.0.0.1:48700、--autossh、--remote-socket、--ready-timeout、--ssh-opt
    let t_exp = TestEnv::posix()
        .with_tunnel_ready()
        .with_which("autossh", "/usr/bin/autossh");
    let (rc_ex, out_ex, _) = t_exp.run(&[
        "--endpoint",
        "tcp://127.0.0.1:48700",
        "remote",
        "-R",
        "--autossh",
        "--remote-socket",
        "/run/relay.sock",
        "--ready-timeout",
        "2.0",
        "--ssh-opt=-v",
        "tester@relay.example:7780",
    ]);
    assert_eq!(rc_ex, 0, "{out_ex}");
    let jex = json(&out_ex);
    assert!(b(&jex, "ok"));
    assert_eq!(s(&jex, "forward_target"), "127.0.0.1:48700");
    assert_eq!(s(&jex, "via"), "autossh");
    assert_eq!(s(&jex, "status"), "active");

    // 7) expose 帶 --bench 解析失敗（print_endpoint_resolution_error）與無效 endpoint（INVALID_ENDPOINT）
    let (rc_bf, out_bf, _) = t_ok.run(&["--bench", "missing", "remote", "-R", "tester@host:7781"]);
    assert_eq!(rc_bf, 1);
    assert_eq!(s(&json(&out_bf), "error_code"), "BENCH_ENDPOINT_NOT_REMEMBERED");

    let (rc_ie, out_ie, _) =
        t_ok.run(&["--endpoint", "tcp://127.0.0.1:badport", "remote", "-R", "tester@host:7782"]);
    assert_eq!(rc_ie, 1);
    assert_eq!(s(&json(&out_ie), "error_code"), "INVALID_ENDPOINT");
}

#[test]
fn open_tunnel_covers_probe_timeout_non_loopback_bind_interrupt_and_cleanup_failures() {
    // 1) probe timeout (rc == -1 → 124) 與 run_merged Err → 清理並回報錯誤
    let t_to = TestEnv::posix().with_tunnel_ready();
    let cm = t_to.run_dir().join("remote").join("cm-7801").display().to_string();
    let cm_opt = format!("ControlPath={cm}");
    let t_to = t_to
        .with_command_merged(
            &["ssh", "-O", "check", "-o", &cm_opt, "tester@relay.example"],
            -1,
            "timed out",
        );
    let res_to = t_to.with_cli_ctx(|ctx| open_tunnel(ctx, &spec_expose(7801), &t_to.run_dir()));
    let dict_to = res_to.expect("probe 逾時超過 ready_timeout 應回 starting");
    assert_eq!(dict_to.get("status"), Some(&PyValue::Str("starting".into())));

    // 2) control_master=true 時 ss 回 0.0.0.0:7802 → REMOTE_BIND_UNVERIFIED 並觸發 cleanup_spawn
    let t_pub = TestEnv::posix().with_tunnel_ready();
    let cm2 = t_pub.run_dir().join("remote").join("cm-7802").display().to_string();
    let cm2_opt = format!("ControlPath={cm2}");
    let t_pub = t_pub
        .with_command_merged(
            &["ssh", "-O", "check", "-o", &cm2_opt, "tester@relay.example"],
            0,
            "",
        )
        .with_command_merged(
            &[
                "ssh",
                "-o",
                &cm2_opt,
                "tester@relay.example",
                "ss",
                "-ltnH",
                "sport = :7802",
            ],
            0,
            "LISTEN 0 128 0.0.0.0:7802 0.0.0.0:*\n",
        );
    let err_pub = t_pub
        .with_cli_ctx(|ctx| open_tunnel(ctx, &spec_expose(7802), &t_pub.run_dir()))
        .expect_err("非 loopback bind 必須拒絕");
    assert_eq!(err_pub.code, "REMOTE_BIND_UNVERIFIED");

    // 3) run_merged 回 PAL Err → INTERNAL_ERROR
    let t_pe = TestEnv::posix().with_tunnel_ready();
    let cm3 = t_pe.run_dir().join("remote").join("cm-7803").display().to_string();
    let cm3_opt = format!("ControlPath={cm3}");
    let t_pe = t_pe.with_command_err(
        &["ssh", "-O", "check", "-o", &cm3_opt, "tester@relay.example"],
        PalErrorKind::Io,
        "probe exec failed",
    );
    let err_pe = t_pe
        .with_cli_ctx(|ctx| open_tunnel(ctx, &spec_expose(7803), &t_pe.run_dir()))
        .expect_err("probe 失敗應回 INTERNAL_ERROR");
    assert_eq!(err_pe.code, "INTERNAL_ERROR");

    // 4) 中斷（interrupt_scope.interrupted() == true）→ run_remote 回 130、open_tunnel 清理隧道
    let t_int = TestEnv::posix().with_tunnel_ready();
    let mut pf_int = t_int.platform();
    pf_int.env = Arc::new(InterruptEnv {
        inner: Arc::clone(&pf_int.env),
        flag: Arc::new(AtomicBool::new(true)),
        fail_scope: false,
    });
    let mut ns_int = Namespace::default();
    ns_int
        .vals
        .insert("words".into(), ArgValue::List(vec!["tester@relay.example:7804".into()]));
    let (rc_int, _, _) = run_with_platform(&pf_int, |ctx| run_remote(&ns_int, ctx));
    assert_eq!(rc_int, 130);

    // interrupt_scope 建立失敗 → INTERNAL_ERROR
    let mut pf_sc_err = t_int.platform();
    pf_sc_err.env = Arc::new(InterruptEnv {
        inner: Arc::clone(&pf_sc_err.env),
        flag: Arc::new(AtomicBool::new(false)),
        fail_scope: true,
    });
    let (res_sc, _, _) = run_with_platform(&pf_sc_err, |ctx| {
        open_tunnel(ctx, &spec_expose(7805), &t_int.run_dir())
    });
    assert_eq!(res_sc.unwrap_err().code, "INTERNAL_ERROR");

    // 5) setup 內 spawn_detached 失敗、registry.write 失敗（目錄阻擋）＋ cleanup_spawn 失敗
    let t_flt = TestEnv::posix().with_tunnel_ready();
    let mut pf_sp_fail = t_flt.platform();
    pf_sp_fail.tunnel = Arc::new(FaultTunnel {
        supports_cm: true,
        fail_spawn: true,
        panic_on_terminate: false,
        panic_on_alive_after_spawn: false,
        wintree_group: false,
        spawned_once: AtomicBool::new(false),
    });
    let (res_sp, _, _) = run_with_platform(&pf_sp_fail, |ctx| {
        open_tunnel(ctx, &spec_expose(7806), &t_flt.run_dir())
    });
    assert_eq!(res_sp.unwrap_err().code, "INTERNAL_ERROR");

    // 讓 7807.json 是目錄 → setup registry.write 失敗，且 FaultTunnel terminate 失敗（alive=true）→ cleanup_spawn 寫保留也失敗
    let remote_dir = t_flt.run_dir().join("remote");
    std::fs::create_dir_all(remote_dir.join("7807.json")).unwrap();
    let mut pf_cl_fail = t_flt.platform();
    pf_cl_fail.tunnel = Arc::new(FaultTunnel {
        supports_cm: true,
        fail_spawn: false,
        panic_on_terminate: true,
        panic_on_alive_after_spawn: false,
        wintree_group: true,
        spawned_once: AtomicBool::new(false),
    });
    let (res_cl, _, _) = run_with_platform(&pf_cl_fail, |ctx| {
        open_tunnel(ctx, &spec_expose(7807), &t_flt.run_dir())
    });
    let err_cl = res_cl.unwrap_err();
    assert_eq!(err_cl.code, "INTERNAL_ERROR");
    assert!(
        err_cl.message.unwrap().contains("隧道清理失敗"),
        "清理寫回也失敗時應回報複合訊息"
    );

    // cleanup_spawn 時 alive() panic（覆蓋 cleanup_spawn Err(error) 與 ready panic 攔截）
    let mut pf_ap = t_flt.platform();
    pf_ap.tunnel = Arc::new(FaultTunnel {
        supports_cm: true,
        fail_spawn: false,
        panic_on_terminate: false,
        panic_on_alive_after_spawn: true,
        wintree_group: false,
        spawned_once: AtomicBool::new(false),
    });
    let mut ns_ap = Namespace::default();
    ns_ap
        .vals
        .insert("words".into(), ArgValue::List(vec!["tester@relay.example:7808".into()]));
    let (rc_ap, out_ap, _) = run_with_platform(&pf_ap, |ctx| run_remote(&ns_ap, ctx));
    assert_eq!(rc_ap, 1);
    assert_eq!(s(&json(&out_ap), "error_code"), "INTERNAL_ERROR");
}

// ---- bench_state / benches_cmd / connect_cmd ------------------------------------------

#[test]
fn bench_state_covers_io_utf8_corrupt_entries_nested_error_and_home_expansion() {
    // 1) benches.yaml 讀取失敗 → INTERNAL_ERROR；非 UTF-8 → INVALID_BENCH_CONFIG
    let t_io = TestEnv::posix()
        .with_benches_yaml(B1_YAML)
        .with_fs_fault_read_suffix("benches.yaml");
    let e_io = t_io
        .with_cli_ctx(|ctx| load_configured_benches(ctx))
        .expect_err("讀取失敗應回 Err");
    assert_eq!(e_io.code, "INTERNAL_ERROR");

    let t_utf8 = TestEnv::posix();
    t_utf8.write_file(&t_utf8.config_dir().join("benches.yaml"), &[0xff, 0xfe]);
    let e_utf8 = t_utf8
        .with_cli_ctx(|ctx| load_configured_benches(ctx))
        .expect_err("非 UTF-8 應回 INVALID_BENCH_CONFIG");
    assert_eq!(e_utf8.code, "INVALID_BENCH_CONFIG");

    // 2) remembered_bench_endpoint：非字串、純空白、非 loopback 皆報記憶損壞
    let doc = PyDict::from_pairs(vec![
        ("num".into(), PyValue::Int(PyInt::Small(123))),
        ("blank".into(), PyValue::Str("   ".into())),
        ("remote".into(), PyValue::Str("tcp://192.0.2.1:49001".into())),
        ("ok".into(), PyValue::Str("tcp://127.0.0.1:49001".into())),
    ]);
    assert!(remembered_bench_endpoint(&doc, "num").unwrap_err().contains("記憶損壞"));
    assert!(remembered_bench_endpoint(&doc, "blank").unwrap_err().contains("記憶損壞"));
    assert!(remembered_bench_endpoint(&doc, "remote").unwrap_err().contains("記憶損壞"));
    assert_eq!(
        remembered_bench_endpoint(&doc, "ok").unwrap().as_deref(),
        Some("tcp://127.0.0.1:49001")
    );

    // 3) update_benches：benches 欄位非物件 → BenchStateError::Value；mkdirs 失敗 → BenchStateError::Os
    let t_bad = TestEnv::posix().with_bench_state(r#"{"benches":123}"#);
    assert!(matches!(
        t_bad.with_cli_ctx(|ctx| remember(ctx, "B1", "tcp://127.0.0.1:49001")),
        Err(BenchStateError::Value(_))
    ));
    assert!(matches!(
        t_bad.with_cli_ctx(|ctx| forget(ctx, "B1")),
        Err(BenchStateError::Value(_))
    ));

    // 4) SysEnvHome 展開 ~ 與 ~user
    let t_home = TestEnv::posix()
        .with_var("HOME", "")
        .with_var("SERIALWRAP_BENCHES_FILE", "~tester/benches.yaml")
        .with_var("SERIALWRAP_BENCH_STATE", "~/benches.state.json");
    let (bp, sp) = t_home.with_cli_ctx(|ctx| (benches_yaml_path(ctx), state_path(ctx)));
    assert!(bp.ends_with("benches.yaml"), "{bp}");
    assert!(sp.ends_with("benches.state.json"), "{sp}");
}

#[test]
fn benches_cmd_covers_panic_errors_port_coercions_and_status_tunnels_from() {
    // 1) 未配置 tunnel 時觸發 panic → run_benches catch_unwind 回 INTERNAL_ERROR, exit 1
    let t_panic = TestEnv::posix().with_benches_yaml(B1_YAML);
    let (rc_p, out_p, err_p) = t_panic.run(&["benches"]);
    assert_eq!(rc_p, 1);
    assert_eq!(s(&json(&out_p), "error_code"), "INTERNAL_ERROR");
    assert!(err_p.contains("benches failed: INTERNAL_ERROR"), "{err_p}");

    // 2) benches.state.json I/O 錯 → BENCH_STATE_IO_ERROR；損壞的記憶項目 → INVALID_BENCH_STATE
    let t_sio = TestEnv::posix()
        .with_benches_yaml(B1_YAML)
        .with_bench_state("{}")
        .with_tunnel_ready()
        .with_fs_fault_read_suffix("benches.state.json");
    let (rc_sio, out_sio, _) = t_sio.run(&["benches"]);
    assert_eq!(rc_sio, 1);
    assert_eq!(s(&json(&out_sio), "error_code"), "BENCH_STATE_IO_ERROR");

    let t_corrupt = TestEnv::posix()
        .with_benches_yaml(B1_YAML)
        .with_bench_state(r#"{"B1":42}"#)
        .with_tunnel_ready();
    let (rc_c, out_c, _) = t_corrupt.run(&["benches"]);
    assert_eq!(rc_c, 1);
    assert_eq!(s(&json(&out_c), "error_code"), "INVALID_BENCH_STATE");

    // 3) status_tunnels_from：ok:false 缺 error_code/message、缺 tunnels 清單、含非 dict 項目
    let err_no_code = status_tunnels_from(&PyDict::from_pairs(vec![(
        "ok".into(),
        PyValue::Bool(false),
    )]))
    .unwrap_err();
    assert_eq!(err_no_code.code, "TUNNEL_STATUS_ERROR");
    assert_eq!(err_no_code.message.as_deref(), Some("無法確認 tunnel 狀態"));

    let err_no_list = status_tunnels_from(&PyDict::from_pairs(vec![(
        "ok".into(),
        PyValue::Bool(true),
    )]))
    .unwrap_err();
    assert_eq!(err_no_list.code, "TUNNEL_STATUS_ERROR");

    let filtered = status_tunnels_from(&PyDict::from_pairs(vec![
        ("ok".into(), PyValue::Bool(true)),
        (
            "tunnels".into(),
            PyValue::List(vec![
                PyValue::Str("not-a-dict".into()),
                PyValue::Dict(PyDict::from_pairs(vec![(
                    "role".into(),
                    PyValue::Str("connect".into()),
                )])),
            ]),
        ),
    ]))
    .unwrap();
    assert_eq!(filtered.len(), 1);

    // 4) benches 忽略 expose 隧道，接受字串／浮點／布林 listen_port 與 cm-<n> control_path
    let t_mix = TestEnv::posix()
        .with_benches_yaml(B1_YAML)
        .with_bench_state(r#"{"B1":"tcp://127.0.0.1:49001"}"#)
        .with_tunnel_ready();
    let remote_dir = t_mix.run_dir().join("remote");
    std::fs::create_dir_all(&remote_dir).unwrap();
    t_mix.write_file(
        &remote_dir.join("49001.json"),
        br#"{"listen_port":"49001","role":"connect","pid":7001}"#,
    );
    t_mix.write_file(
        &remote_dir.join("49002.json"),
        br#"{"listen_port":49002.0,"role":"expose","pid":7002}"#,
    );
    t_mix.write_file(
        &remote_dir.join("49003.json"),
        br#"{"listen_port":true,"role":"connect","pid":7003}"#,
    );
    t_mix.write_file(
        &remote_dir.join("49004.json"),
        br#"{"listen_port":"bad","control_path":"/tmp/cm-49004","role":"connect","pid":7004}"#,
    );
    for pid in [7001, 7002, 7003, 7004] {
        t_mix.tunnel().set_alive(pid, true);
    }
    let (rc_m, out_m, _) = t_mix.run(&["benches"]);
    assert_eq!(rc_m, 0, "{out_m}");
    let jm = json(&out_m);
    let rows = jm["benches"].as_array().unwrap();
    assert!(b(&rows[0], "alive"), "B1 應由字串 listen_port 判為 alive：{rows:?}");
    assert!(!b(&rows[1], "alive"), "B2 未記住 endpoint 應為 alive=false：{rows:?}");
}

#[test]
fn connect_cmd_covers_panic_autossh_interrupt_rollback_warnings_and_close_edge_cases() {
    // 1) 未配置 tunnel 時 panic → run_connect catch_unwind 回 INTERNAL_ERROR, exit 1
    let t_panic = TestEnv::posix()
        .with_benches_yaml(B1_YAML)
        .with_which("ssh", "/usr/bin/ssh");
    let (rc_p, out_p, err_p) = t_panic.run(&["connect", "B1"]);
    assert_eq!(rc_p, 1);
    assert_eq!(s(&json(&out_p), "error_code"), "INTERNAL_ERROR");
    assert!(err_p.contains("connect failed: INTERNAL_ERROR"), "{err_p}");

    // 2) autossh bench（B2）開通隧道成功（涵蓋 entry.autossh == true 分支）
    let t_auto = TestEnv::posix()
        .with_benches_yaml(B1_YAML)
        .with_which("autossh", "/usr/bin/autossh")
        .with_tunnel_ready()
        .with_rpc_ok("tcp://127.0.0.1:49002", "health.ping", r#"{"ok":true,"pong":true}"#);
    let (rc_a, out_a, _) = t_auto.run(&["connect", "B2"]);
    assert_eq!(rc_a, 0, "{out_a}");
    assert_eq!(s(&json(&out_a), "via"), "autossh");

    // 3) connect 過程中斷 → exit 130
    let t_int = TestEnv::posix()
        .with_benches_yaml(B1_YAML)
        .with_tunnel_ready();
    let mut pf_int = t_int.platform();
    pf_int.env = Arc::new(InterruptEnv {
        inner: Arc::clone(&pf_int.env),
        flag: Arc::new(AtomicBool::new(true)),
        fail_scope: false,
    });
    let mut ns_int = Namespace::default();
    ns_int.vals.insert("code".into(), ArgValue::Str("B1".into()));
    let (rc_int, _, _) = run_with_platform(&pf_int, |ctx| run_connect(&ns_int, ctx));
    assert_eq!(rc_int, 130);

    // 4) remember 失敗（benches.state.json 寫入錯誤）且 rollback close 無法結束剛開的隧道 → rollback_warning
    let t_rb_alive = TestEnv::posix()
        .with_benches_yaml(B1_YAML)
        .with_tunnel_ready()
        .with_rpc_ok("tcp://127.0.0.1:49001", "health.ping", r#"{"ok":true,"pong":true}"#)
        .with_fs_fault_write_suffix("benches.state.json");
    // FakeTunnel 第一個分配的 pid 為 4000
    t_rb_alive.tunnel().terminate_fails(4000);
    let (rc_rb1, out_rb1, _) = t_rb_alive.run(&["connect", "B1"]);
    assert_eq!(rc_rb1, 1, "{out_rb1}");
    let jrb1 = json(&out_rb1);
    assert_eq!(s(&jrb1, "error_code"), "BENCH_STATE_IO_ERROR");
    assert!(
        s(&jrb1, "rollback_warning").contains("tunnel 仍存在"),
        "rollback 後隧道未關閉應附警告：{jrb1:?}"
    );

    // 5) remember 失敗（benches.state.json 值損壞）→ INVALID_BENCH_STATE，且已執行中 tunnel 不 rollback
    let t_rb_val = TestEnv::posix()
        .with_benches_yaml(B1_YAML)
        .with_bench_state(r#"{"benches":123}"#)
        .with_tunnel_ready()
        .with_rpc_ok("tcp://127.0.0.1:49001", "health.ping", r#"{"ok":true,"pong":true}"#);
    let (rc_rb2, out_rb2, _) = t_rb_val.run(&["connect", "B1"]);
    assert_eq!(rc_rb2, 1, "{out_rb2}");
    assert_eq!(s(&json(&out_rb2), "error_code"), "INVALID_BENCH_STATE");

    // 6) connect --close：記憶損壞 → INVALID_BENCH_STATE；orphan 佔住 port → TUNNEL_STILL_ACTIVE；
    //    expose 佔住 port → TUNNEL_CONFLICT
    let t_cl_bad = TestEnv::posix()
        .with_benches_yaml(B1_YAML)
        .with_bench_state(r#"{"B1":999}"#)
        .with_tunnel_ready();
    let (rc_cb, out_cb, _) = t_cl_bad.run(&["connect", "B1", "--close"]);
    assert_eq!(rc_cb, 1);
    assert_eq!(s(&json(&out_cb), "error_code"), "INVALID_BENCH_STATE");

    let t_cl_orphan = TestEnv::posix()
        .with_benches_yaml(B1_YAML)
        .with_bench_state(r#"{"B1":"tcp://127.0.0.1:49001"}"#)
        .with_tunnel_ready();
    t_cl_orphan.write_file(&t_cl_orphan.run_dir().join("remote/cm-49001"), b"orphan");
    let (rc_co, out_co, _) = t_cl_orphan.run(&["connect", "B1", "--close"]);
    assert_eq!(rc_co, 1, "{out_co}");
    assert_eq!(s(&json(&out_co), "error_code"), "TUNNEL_STILL_ACTIVE");

    let t_cl_conflict = TestEnv::posix()
        .with_benches_yaml(B1_YAML)
        .with_bench_state(r#"{"B1":"tcp://127.0.0.1:49001"}"#)
        .with_registry_state(49001, alive_state("expose", 9100))
        .with_tunnel_ready();
    t_cl_conflict.tunnel().set_alive(9100, true);
    let (rc_cc, out_cc, _) = t_cl_conflict.run(&["connect", "B1", "--close"]);
    assert_eq!(rc_cc, 1, "{out_cc}");
    assert_eq!(s(&json(&out_cc), "error_code"), "TUNNEL_CONFLICT");
}
