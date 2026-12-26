//! 0.5.3 覆蓋補測（sw-cli 二）：`daemon_cmd` 的啟動／停止／重啟／狀態／env 載入／
//! 衝突偵測／on-demand 自動啟動與端點正規化邊界。
//!
//! 全部以 `TestEnv` 替身執行，不碰真實 daemon、不碰主機家目錄、不使用固定 sleep。

mod support;

use std::path::Path;

use support::*;
use sw_cli::commands::daemon_cmd::{
    find_conflicting_daemon, load_daemon_env, locate_daemon_argv, maybe_autostart_on_demand,
    normalize_endpoint_for_compare, resolve_daemon_start_env_files, AutostartDecision,
};
use sw_cli::endpoint_resolve::ResolvedEndpoint;
use sw_pal::proc_scan::{DaemonProc, ProcIdentity};
use sw_pal::traits::PalErrorKind;
use sw_proto::pyjson::{PyDict, PyValue};
use sw_proto::pypath::PathFlavor;

// ---- daemon start 驗證與錯誤路徑 ------------------------------------------------------

#[test]
fn daemon_start_rejects_non_loopback_windows_endpoint_mismatch_bad_config_and_unserializable_mode()
{
    // 1) Windows 上非 loopback --endpoint → REMOTE_NOT_SUPPORTED（Windows 專屬訊息）
    let tw = TestEnv::windows();
    let (rc1, out1, _) = tw.run(&["--endpoint", "tcp://192.0.2.8:48700", "daemon", "start"]);
    assert_eq!(rc1, 2, "{out1}");
    let j1 = json(&out1);
    assert_eq!(s(&j1, "error_code"), "REMOTE_NOT_SUPPORTED");
    assert!(s(&j1, "message").contains("loopback tcp://"), "{j1:?}");

    // 2) --endpoint 與 --socket 不一致 → INVALID_ARGS
    let (rc2, out2, _) = tw.run(&[
        "--endpoint",
        "tcp://127.0.0.1:48700",
        "--socket",
        "tcp://127.0.0.1:48701",
        "daemon",
        "start",
    ]);
    assert_eq!(rc2, 2, "{out2}");
    let j2 = json(&out2);
    assert_eq!(s(&j2, "error_code"), "INVALID_ARGS");
    assert!(s(&j2, "message").contains("--endpoint 與 --socket 不一致"), "{j2:?}");

    // 3) config.yaml 損壞 → INTERNAL_ERROR (rc=1)
    let t_bad = TestEnv::posix().with_config("supervision_mode: [broken\n");
    let (rc3, out3, _) = t_bad.run(&["daemon", "start"]);
    assert_eq!(rc3, 1, "{out3}");
    assert_eq!(s(&json(&out3), "error_code"), "INTERNAL_ERROR");

    // 4) supervision_mode 為不可 JSON 序列化值（date）→ stderr 寫 TypeError、exit 1
    let t_date = TestEnv::posix().with_config("supervision_mode: 2026-01-01\n");
    let (rc4, out4, err4) = t_date.run(&["daemon", "start"]);
    assert_eq!(rc4, 1);
    assert!(out4.is_empty());
    assert!(err4.contains("TypeError") && err4.contains("date"), "{err4}");

    // 5) windows-task 鎖內重讀 config 變成不可序列化值 → fallback 回 1 並寫 stderr
    let t_reroute_err = TestEnv::windows()
        .with_install_root()
        .with_supervisor_state("windows-task", true, false)
        .with_config_rewritten_on_nth_read(2, b"supervision_mode: 2026-01-01\n");
    let (rc5, out5, err5) = t_reroute_err.run(&["daemon", "start"]);
    assert_eq!(rc5, 1);
    assert!(out5.is_empty());
    assert!(err5.contains("TypeError"), "{err5}");
}

#[test]
fn daemon_start_on_demand_covers_socketless_conflict_foreground_verbose_exit_and_warnings() {
    // 1) on-demand 帶 --bench 指向記憶損壞的 bench → resolve_local 失敗回 INVALID_BENCH_STATE
    let t_bench = TestEnv::posix()
        .with_config("supervision_mode: on-demand\n")
        .with_benches_yaml("benches:\n  remote1:\n    ssh: user@host\n")
        .with_bench_state(r#"{"remote1":"tcp://192.0.2.20:48700"}"#);
    let (rc_b, out_b, _) = t_bench.run(&["--bench", "remote1", "daemon", "start"]);
    assert_eq!(rc_b, 1, "{out_b}");
    assert_eq!(s(&json(&out_b), "error_code"), "INVALID_BENCH_STATE");

    // 2) 偵測到 socket 為 None 的衝突 daemon → existing_socket=null 且 hint 含 multi_open_detail
    let t_conflict = TestEnv::posix()
        .with_config("supervision_mode: on-demand\n")
        .with_procs(vec![DaemonProc {
            pid: 7777,
            socket: None,
            tree: vec![ProcIdentity {
                pid: 7777,
                start_ticks: None,
            }],
        }]);
    let (rc_c, out_c, _) = t_conflict.run(&["daemon", "start"]);
    assert_eq!(rc_c, 2, "{out_c}");
    let jc = json(&out_c);
    assert_eq!(s(&jc, "error_code"), "DAEMON_ALREADY_RUNNING_ELSEWHERE");
    assert_eq!(jc["existing_socket"], PyValue::Null);
    assert!(s(&jc, "hint").contains("multi_open_detail"), "{jc:?}");

    // 3) --foreground 轉呼 process.call_foreground 並回傳其結束碼
    let t_fg = TestEnv::posix()
        .with_config("supervision_mode: on-demand\n")
        .with_process();
    t_fg.write_file(&t_fg.bundle_dir().join("bin/serialwrapd"), b"fake-bin");
    t_fg.process().foreground_rc(42);
    let (rc_fg, _, _) = t_fg.run(&["daemon", "start", "--foreground"]);
    assert_eq!(rc_fg, 42);

    // 4) -v 啟動後 daemon 在就緒前結束 → stderr 額外提示 --foreground
    let t_exit = TestEnv::posix()
        .with_config("supervision_mode: on-demand\n")
        .with_spawn_exits(7);
    t_exit.write_file(&t_exit.bundle_dir().join("bin/serialwrapd"), b"fake-bin");
    let (rc_ex, out_ex, err_ex) = t_exit.run(&["-v", "daemon", "start"]);
    assert_eq!(rc_ex, 2);
    assert_eq!(s(&json(&out_ex), "error_code"), "DAEMON_EXITED");
    assert!(
        err_ex.contains("daemon 在就緒前結束 returncode=7"),
        "開啟 -v 應印出就緒前結束提示：{err_ex}"
    );

    // 5) 啟動輪詢中首次 health.ping 回 ok:false，下次才 ok:true，且 health.status 帶 warnings
    let t_warn = TestEnv::posix()
        .with_config("supervision_mode: on-demand\n")
        .with_process();
    t_warn.write_file(&t_warn.bundle_dir().join("bin/serialwrapd"), b"fake-bin");
    let ep = t_warn.default_socket();
    t_warn.rpc().respond_seq(
        &ep,
        "health.ping",
        &[
            r#"{"ok":false,"error_code":"NOT_READY"}"#,
            r#"{"ok":false,"error_code":"NOT_READY"}"#,
            r#"{"ok":true,"pong":true}"#,
        ],
    );
    t_warn.rpc().respond(
        &ep,
        "health.status",
        r#"{"ok":true,"pid":9001,"warnings":["profile fallback"]}"#,
    );
    let (rc_w, out_w, _) = t_warn.run(&["daemon", "start"]);
    assert_eq!(rc_w, 0, "{out_w}");
    let jw = json(&out_w);
    assert!(b(&jw, "ok"));
    assert_eq!(jw["warnings"].as_array().unwrap()[0], "profile fallback");
}

// ---- daemon stop / status / restart 分支 ----------------------------------------------

#[test]
fn daemon_stop_and_status_cover_config_error_local_bench_and_invalid_timeout() {
    // 1) daemon stop 遇到壞 config.yaml → INTERNAL_ERROR (rc=1)
    let t_bad = TestEnv::posix().with_config("supervision_mode: [broken\n");
    let (rc1, out1, _) = t_bad.run(&["daemon", "stop"]);
    assert_eq!(rc1, 1, "{out1}");
    assert_eq!(s(&json(&out1), "error_code"), "INTERNAL_ERROR");

    // 2) daemon status 透過 --bench 指向本機 loopback endpoint 成功，遠端則被拒絕
    let t_bench = TestEnv::posix()
        .with_benches_yaml(
            "benches:\n  local1:\n    ssh: user@host\n  remote1:\n    ssh: user@host2\n",
        )
        .with_bench_state(
            r#"{"local1":"tcp://127.0.0.1:48711","remote1":"tcp://192.0.2.30:48700"}"#,
        )
        .with_rpc_ok(
            "tcp://127.0.0.1:48711",
            "health.status",
            r#"{"ok":true,"pid":1234,"version":"test"}"#,
        );
    let (rc_loc, out_loc, _) =
        t_bench.run(&["--bench", "local1", "--retries", "1", "daemon", "status"]);
    assert_eq!(rc_loc, 0, "{out_loc}");
    assert!(b(&json(&out_loc), "ok"));

    let (rc_rem, out_rem, _) = t_bench.run(&[
        "--bench",
        "local1",
        "--endpoint",
        "tcp://192.0.2.30:48700",
        "daemon",
        "status",
    ]);
    assert_eq!(rc_rem, 1, "{out_rem}");
    assert_eq!(s(&json(&out_rem), "error_code"), "REMOTE_NOT_SUPPORTED");

    let (rc_bad_state, out_bad_state, _) =
        t_bench.run(&["--bench", "remote1", "daemon", "status"]);
    assert_eq!(rc_bad_state, 1, "{out_bad_state}");
    assert_eq!(s(&json(&out_bad_state), "error_code"), "INVALID_BENCH_STATE");

    let (rc_miss, out_miss, _) = t_bench.run(&["--bench", "nonexistent", "daemon", "status"]);
    assert_eq!(rc_miss, 1, "{out_miss}");
    assert_eq!(s(&json(&out_miss), "error_code"), "BENCH_ENDPOINT_NOT_REMEMBERED");

    // 3) daemon status 帶無效負數 timeout（ClientCrash::InvalidTimeout → internal_error rc=1, stderr 非空）
    let t_to = TestEnv::posix();
    let (rc_to, out_to, err_to) = t_to.run(&["--timeout", "-1", "daemon", "status"]);
    assert_eq!(rc_to, 1, "out={out_to} err={err_to}");
    assert!(out_to.is_empty());
    assert!(err_to.contains("serialwrap: internal error:"), "{err_to}");
}

#[test]
fn daemon_restart_covers_config_err_remote_reject_wait_timeout_and_success_and_start_failure() {
    // 1) config.yaml 損壞 → exit 1
    let t_bad = TestEnv::posix().with_config("supervision_mode: [broken\n");
    let (rc1, out1, _) = t_bad.run(&["daemon", "restart"]);
    assert_eq!(rc1, 1);
    assert_eq!(s(&json(&out1), "error_code"), "INTERNAL_ERROR");

    // 2) on-demand 帶 --bench 或非本機 --endpoint → INVALID_ARGS (rc=2)
    let t_rem = TestEnv::posix().with_config("supervision_mode: on-demand\n");
    let (rc2a, out2a, _) = t_rem.run(&["--bench", "lab", "daemon", "restart"]);
    assert_eq!(rc2a, 2);
    assert_eq!(s(&json(&out2a), "error_code"), "INVALID_ARGS");

    let (rc2b, out2b, _) =
        t_rem.run(&["--endpoint", "tcp://192.0.2.5:48700", "daemon", "restart"]);
    assert_eq!(rc2b, 2);
    assert_eq!(s(&json(&out2b), "error_code"), "INVALID_ARGS");

    // 3) on-demand Windows 允許 loopback --endpoint，且舊 daemon 逾時不結束 → restart_wait_old_exit (rc=1)
    let t_wait = TestEnv::windows()
        .with_config("supervision_mode: on-demand\n")
        .with_daemon_alive_forever("tcp://127.0.0.2:48700", 8888);
    t_wait.rpc().respond(
        "tcp://127.0.0.2:48700",
        "daemon.stop",
        r#"{"ok":true,"stopping":true}"#,
    );
    let (rc3, out3, _) = t_wait.run(&["--endpoint", "tcp://127.0.0.2:48700", "daemon", "restart"]);
    assert_eq!(rc3, 1, "{out3}");
    let j3 = json(&out3);
    assert_eq!(s(&j3, "error_code"), "TIMEOUT");
    assert_eq!(s(&j3, "phase"), "restart_wait_old_exit");

    // 4) on-demand restart：無舊 daemon 時直接啟動成功；另有舊 daemon 時先送 daemon.stop 並重啟成功
    let t_ok2 = TestEnv::posix().with_config("supervision_mode: on-demand\n");
    let ep2 = t_ok2.default_socket();
    let t_ok2 = t_ok2.with_rpc_after_spawn(&ep2, &["health.ping", "health.status"]);
    t_ok2.write_file(&t_ok2.bundle_dir().join("bin/serialwrapd"), b"fake-bin");
    let (rc4, out4, _) = t_ok2.run(&["daemon", "restart"]);
    assert_eq!(rc4, 0, "{out4}");
    let j4 = json(&out4);
    assert!(b(&j4, "ok"));
    assert!(b(&j4, "restarted"));
    assert!(!b(&j4, "stopped"));
    assert!(b(&j4["start"], "ok"));

    // 4b) on-demand restart：有舊 daemon 時先送 daemon.stop（trace），待結束後重啟成功
    let t_running = TestEnv::posix()
        .with_config("supervision_mode: on-demand\n")
        .with_process();
    let ep_run = t_running.default_socket();
    t_running.write_file(&t_running.bundle_dir().join("bin/serialwrapd"), b"fake-bin");
    t_running
        .rpc()
        .respond(&ep_run, "daemon.stop", r#"{"ok":true,"stopping":true}"#);
    t_running.rpc().respond_seq(
        &ep_run,
        "health.ping",
        &[
            r#"{"ok":true,"pong":true}"#,
            r#"{"ok":false}"#,
            r#"{"ok":true,"pong":true}"#,
        ],
    );
    t_running.rpc().respond(
        &ep_run,
        "health.status",
        r#"{"ok":true,"pid":9002,"version":"test"}"#,
    );
    let (rc4b, out4b, err4b) = t_running.run(&["-v", "daemon", "restart"]);
    assert_eq!(rc4b, 0, "out={out4b} err={err4b}");
    let j4b = json(&out4b);
    assert!(b(&j4b, "ok"));
    assert!(b(&j4b, "stopped"));
    assert!(err4b.contains("daemon.stop"), "開啟 -v 應印出 daemon.stop trace：{err4b}");

    // 5) on-demand restart：找不到 daemon binary 時回 ok=false, rc=2 並轉發 start stderr
    let t_fail = TestEnv::posix().with_config("supervision_mode: on-demand\n");
    let (rc5, out5, err5) = t_fail.run(&["daemon", "restart"]);
    assert_eq!(rc5, 2, "{out5}");
    let j5 = json(&out5);
    assert!(!b(&j5, "ok"));
    assert!(b(&j5, "restarted"));
    assert_eq!(s(&j5["start"], "error_code"), "DAEMON_BINARY_NOT_FOUND");
    assert!(err5.contains("daemon start failed: DAEMON_BINARY_NOT_FOUND"), "{err5}");
}

// ---- locate_daemon_argv / normalize_endpoint / find_conflicting_daemon ----------------

#[test]
fn locate_daemon_argv_covers_windows_py_launcher_sibling_exe_and_runtime_fallback() {
    // 1) Windows manifest 宣告 .py launcher 且 runtime 存在 → [runtime, -I, -B, launcher]
    let tw = TestEnv::windows();
    let dir = tw.bundle_dir();
    tw.write_file(&dir.join("bin/serialwrapd.py"), b"# py launcher");
    tw.write_file(&dir.join("py/python.exe"), b"fake-python");
    let manifest = format!(
        r#"{{"schema_version":1,"bundle_version":"0.5.2","stage":"test","target":"x86_64-pc-windows-gnu","git_revision":"t","components":{{"cli":{{"implementation":"rust","version":"0.5.2","path":"bin/serialwrap.exe","sha256":"{h}"}},"python_cli_delegate":{{"entry":["py/python.exe"]}},"daemon":{{"launcher":{{"path":"bin/serialwrapd.py","sha256":"{h}"}},"runtime":{{"path":"py/python.exe","sha256":"{h}"}}}}}}}}"#,
        h = "0".repeat(64)
    );
    tw.write_file(&dir.join("release-manifest.json"), manifest.as_bytes());
    let tw = tw.with_var(
        "SERIALWRAP_RELEASE_MANIFEST",
        &dir.join("release-manifest.json").to_string_lossy(),
    );
    let argv1 = tw
        .with_cli_ctx(|ctx| locate_daemon_argv(ctx))
        .expect("Windows .py launcher 搭配 runtime 應成功定位");
    assert_eq!(argv1.len(), 4);
    assert_eq!(&argv1[1..3], &["-I", "-B"]);
    assert!(argv1[0].ends_with("python.exe"), "{argv1:?}");
    assert!(argv1[3].ends_with("serialwrapd.py"), "{argv1:?}");

    // 2) Windows 無 manifest 時回退到 CLI 同層 serialwrapd.exe
    let tw2 = TestEnv::windows();
    tw2.write_file(&tw2.bundle_dir().join("bin/serialwrapd.exe"), b"fake-exe");
    let argv2 = tw2
        .with_cli_ctx(|ctx| locate_daemon_argv(ctx))
        .expect("CLI 同層 serialwrapd.exe 應可定位");
    assert_eq!(argv2.len(), 1);
    assert!(argv2[0].ends_with("serialwrapd.exe"), "{argv2:?}");

    // 3) 非退役 manifest 缺 launcher 與同層 serialwrapd，但 runtime（絕對路徑）存在 → [runtime, -I, -B, -m, sw_core.daemon]
    let tp = TestEnv::posix();
    let abs_rt = tp.home().join("abs-runtime/python3");
    tp.write_file(&abs_rt, b"fake-py");
    let manifest_abs = format!(
        r#"{{"schema_version":1,"bundle_version":"0.5.2","stage":"test","target":"x86_64-unknown-linux-gnu","git_revision":"t","components":{{"cli":{{"implementation":"rust","version":"0.5.2","path":"bin/serialwrap","sha256":"{h}"}},"python_cli_delegate":{{"entry":["py/bin/python3"]}},"daemon":{{"runtime":{{"path":{},"sha256":"{h}"}}}}}}}}"#,
        sw_proto::pyjson::dumps(&sw_proto::pyjson::PyValue::Str(abs_rt.to_string_lossy().into_owned()), &sw_proto::pyjson::CLI_STDOUT),
        h = "0".repeat(64)
    );
    let mp = tp.home().join("rt-manifest.json");
    tp.write_file(&mp, manifest_abs.as_bytes());
    let tp = tp.with_var("SERIALWRAP_RELEASE_MANIFEST", &mp.to_string_lossy());
    let argv3 = tp
        .with_cli_ctx(|ctx| locate_daemon_argv(ctx))
        .expect("應回退至 manifest runtime");
    assert_eq!(argv3[0], abs_rt.to_string_lossy());
    assert_eq!(&argv3[1..], &["-I", "-B", "-m", "sw_core.daemon"]);
}

#[test]
fn normalize_endpoint_and_find_conflicting_daemon_cover_posix_windows_tilde_and_relative() {
    let cwd = Path::new("/work/dir");
    assert_eq!(
        normalize_endpoint_for_compare("tcp://127.0.0.1:48700", cwd, PathFlavor::Posix),
        "tcp://127.0.0.1:48700"
    );
    assert_eq!(
        normalize_endpoint_for_compare("unix://rel/a.sock", cwd, PathFlavor::Posix),
        "/work/dir/rel/a.sock"
    );
    assert_eq!(
        normalize_endpoint_for_compare("~otheruser/a.sock", cwd, PathFlavor::Posix),
        "/work/dir/~otheruser/a.sock"
    );
    let win_norm = normalize_endpoint_for_compare(r"C:\Temp\..\Run\S.sock", Path::new(r"C:\"), PathFlavor::Windows);
    assert_eq!(win_norm, r"c:\run\s.sock");

    let daemons = vec![
        DaemonProc {
            pid: 100,
            socket: Some("/work/dir/rel/a.sock".into()),
            tree: Vec::new(),
        },
        DaemonProc {
            pid: 200,
            socket: Some("/other/b.sock".into()),
            tree: Vec::new(),
        },
    ];
    let conflict = find_conflicting_daemon("rel/a.sock", &daemons, cwd, PathFlavor::Posix)
        .expect("應回報第一個不同 socket 的 daemon");
    assert_eq!(conflict.pid, 200);

    // Windows context_home 走 HOMEDRIVE + HOMEPATH 回退與 expand_home_path ~ / ~\x
    let tw = TestEnv::windows()
        .with_var("USERPROFILE", "")
        .with_var("HOMEDRIVE", "C:")
        .with_var("HOMEPATH", r"\Users\Tester")
        .with_procs(vec![DaemonProc {
            pid: 300,
            socket: Some(r"~\serialwrapd.sock".into()),
            tree: Vec::new(),
        }]);
    let (rc, out, _) = tw.run(&["--socket", r"~", "daemon", "start"]);
    assert_eq!(rc, 2, "{out}");
    assert_eq!(s(&json(&out), "error_code"), "DAEMON_ALREADY_RUNNING_ELSEWHERE");
}

// ---- maybe_autostart_on_demand --------------------------------------------------------

#[test]
fn maybe_autostart_on_demand_covers_non_default_non_ondemand_lock_err_and_wait_ready() {
    let make_refused = || {
        let mut resp = PyDict::new();
        resp.insert("ok", PyValue::Bool(false));
        resp.insert("error_code", PyValue::Str("SOCKET_ERROR".into()));
        let failure = sw_cli::client::RpcFailure {
            phase: sw_cli::client::FailPhase::Connect,
            maybe_sent: false,
            pal_kind: Some(PalErrorKind::ConnectionRefused),
        };
        (resp, failure)
    };

    // 1) 非預設本機 endpoint → NotApplicable
    let t1 = TestEnv::windows().with_config("supervision_mode: on-demand\n");
    let (resp1, fail1) = make_refused();
    let d1 = t1.with_cli_ctx(|ctx| {
        maybe_autostart_on_demand(
            ctx,
            "session.list",
            &ResolvedEndpoint {
                endpoint: "tcp://127.0.0.1:49999".into(),
                source: "config.yaml",
            },
            Some(&fail1),
            &resp1,
        )
    });
    assert!(matches!(d1, AutostartDecision::NotApplicable), "{d1:?}");

    // 2) 非 on-demand 監管模式 → NotApplicable
    let t2 = TestEnv::windows().with_config("supervision_mode: windows-task\n");
    let (resp2, fail2) = make_refused();
    let d2 = t2.with_cli_ctx(|ctx| {
        maybe_autostart_on_demand(
            ctx,
            "session.list",
            &ResolvedEndpoint {
                endpoint: TestEnv::win_endpoint().into(),
                source: "default",
            },
            Some(&fail2),
            &resp2,
        )
    });
    assert!(matches!(d2, AutostartDecision::NotApplicable), "{d2:?}");

    // 3) autostart.lock 非 WouldBlock 失敗 → Failed(INTERNAL_ERROR)
    let t3 = TestEnv::windows()
        .with_config("supervision_mode: on-demand\n")
        .with_fs_fault_lock(PalErrorKind::PermissionDenied);
    let (resp3, fail3) = make_refused();
    let d3 = t3.with_cli_ctx(|ctx| {
        maybe_autostart_on_demand(
            ctx,
            "session.list",
            &ResolvedEndpoint {
                endpoint: TestEnv::win_endpoint().into(),
                source: "default",
            },
            Some(&fail3),
            &resp3,
        )
    });
    match d3 {
        AutostartDecision::Failed(dict) => {
            assert_eq!(dict.get("error_code"), Some(&PyValue::Str("INTERNAL_ERROR".into())));
        }
        other => panic!("預期 Failed(INTERNAL_ERROR)，得到 {other:?}"),
    }

    // 4) capture_start 失敗且輸出非 JSON（例如 unserializable supervision_mode 在鎖後改寫）→ 補上 error_code
    let t4 = TestEnv::windows()
        .with_config("supervision_mode: on-demand\n")
        .with_config_rewritten_on_nth_read(2, b"supervision_mode: 2026-01-01\n");
    let (resp4, fail4) = make_refused();
    let d4 = t4.with_cli_ctx(|ctx| {
        maybe_autostart_on_demand(
            ctx,
            "session.list",
            &ResolvedEndpoint {
                endpoint: TestEnv::win_endpoint().into(),
                source: "default",
            },
            Some(&fail4),
            &resp4,
        )
    });
    match d4 {
        AutostartDecision::Failed(dict) => {
            assert_eq!(dict.get("error_code"), Some(&PyValue::Str("INTERNAL_ERROR".into())));
            assert_eq!(dict.get("ok"), Some(&PyValue::Bool(false)));
        }
        other => panic!("預期 Failed(INTERNAL_ERROR)，得到 {other:?}"),
    }
}

// ---- resolve_daemon_start_env_files / load_daemon_env / parse_env_file_simple ---------

#[test]
fn daemon_env_loading_covers_empty_override_windows_parser_read_fault_and_posix_bash_errors() {
    // 1) SERIALWRAP_DAEMON_ENV_FILE 只有空白 → 空清單
    let t_empty = TestEnv::posix().with_var("SERIALWRAP_DAEMON_ENV_FILE", "   ");
    let files = t_empty.with_cli_ctx(|ctx| resolve_daemon_start_env_files(ctx, "/profiles"));
    assert!(files.is_empty());

    // 2) Windows 簡易解析器：跳過空白／註解／無等號／空鍵，解析 export 與單雙引號，忽略重複路徑
    let tw = TestEnv::windows();
    let env_path = tw.home().join("test.env");
    tw.write_file(
        &env_path,
        b"\n# comment\nNO_EQUALS\n=empty_key\nexport FOO='bar baz'\nQUOTED=\"hello\"\nPLAIN=123\n",
    );
    let env_s = env_path.display().to_string();
    let (env, loaded) = tw
        .with_cli_ctx(|ctx| {
            load_daemon_env(ctx, &["".into(), env_s.clone(), env_s.clone()])
        })
        .expect("Windows env 解析應成功");
    assert_eq!(loaded, vec![env_s.clone()]);
    let find_var = |k: &str| {
        env.iter()
            .find(|(ek, _)| ek == k)
            .map(|(_, ev)| ev.to_string_lossy().into_owned())
    };
    assert_eq!(find_var("FOO").as_deref(), Some("bar baz"));
    assert_eq!(find_var("QUOTED").as_deref(), Some("hello"));
    assert_eq!(find_var("PLAIN").as_deref(), Some("123"));

    // 3) Windows 讀取 env 檔失敗 → EnvFileSourceError
    let tw_err = TestEnv::windows().with_fs_fault_read_suffix("broken.env");
    let broken_path = tw_err.home().join("broken.env");
    tw_err.write_file(&broken_path, b"A=1\n");
    let err_w = tw_err
        .with_cli_ctx(|ctx| load_daemon_env(ctx, &[broken_path.display().to_string()]))
        .expect_err("讀取失敗應回 Err");
    assert!(err_w.message.contains("無法讀取 env 檔"), "{}", err_w.message);

    // 4) POSIX bash run_raw 回 PAL Err 與非 0 rc 且空 stderr（含 ~ 與 ~user 展開）
    let tp_err = TestEnv::posix();
    let opi = tp_err.home().join("OPI.env");
    tp_err.write_file(&opi, b"A=1\n");
    // `~/` 以 POSIX 規則展開（`/` 相接），Windows 主機上也一樣。
    let opi_s = format!("{}/OPI.env", tp_err.home().display());
    let bash_argv = [
        "bash",
        "-lc",
        "set -a && source \"$1\" >/dev/null && env -0",
        "serialwrap",
        &opi_s,
    ];
    let tp_pal_err = tp_err.with_command_err(&bash_argv, PalErrorKind::NotFound, "bash missing");
    let err_p1 = tp_pal_err
        .with_cli_ctx(|ctx| load_daemon_env(ctx, &["~/OPI.env".into(), "~tester/missing.env".into()]))
        .expect_err("bash 不可執行應回 Err");
    assert!(err_p1.message.contains("bash missing"), "{}", err_p1.message);

    let tp_rc = TestEnv::posix();
    let opi2 = tp_rc.home().join("OPI.env");
    tp_rc.write_file(&opi2, b"A=1\n");
    let opi2_s = format!("{}/OPI.env", tp_rc.home().display());
    let tp_rc = tp_rc.with_command_raw(
        &[
            "bash",
            "-lc",
            "set -a && source \"$1\" >/dev/null && env -0",
            "serialwrap",
            &opi2_s,
        ],
        1,
        b"",
        b"",
    );
    let err_p2 = tp_rc
        .with_cli_ctx(|ctx| load_daemon_env(ctx, &[opi2_s.clone()]))
        .expect_err("bash 非 0 且空 stderr 應回預設訊息");
    assert!(err_p2.message.contains("failed to source"), "{}", err_p2.message);
}
