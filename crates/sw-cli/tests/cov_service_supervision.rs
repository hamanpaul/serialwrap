//! 0.5.3 覆蓋補測（sw-cli 二）：`service_cmd`、`supervision_cmd` 與 `supervisor_defs` 的完整分支。
//!
//! 涵蓋非字串 `supervision_mode` 的 YAML→JSON 型別轉換與錯誤（`yvalue_to_pyvalue`／`map_to_pydict`／
//! `json_float_key`／`py_type_name`）、`windows-task` 生命週期鎖內重讀設定／轉送／失敗、
//! `service stop/restart` 錯誤路徑、`supervision-mode` 錯誤與 `supervisor_defs::mode_str`。

mod support;

use support::*;
use sw_cli::argparse::{ArgValue, Namespace};
use sw_cli::commands::service_cmd::{
    run_service, run_service_action_with_endpoint, run_service_action_with_mode_value,
};
use sw_cli::commands::supervision_cmd::{run_supervision_mode, run_supervision_set};
use sw_cli::supervisor_defs::mode_str;
use sw_pal::service_ctl::{ServiceAction, ServiceResult};
use sw_pal::traits::{PalErrorKind, SupervisionMode};
use sw_proto::config_types::RuntimeConfig;
use sw_proto::pyjson::{PyInt, PyValue};

// ---- supervisor_defs.rs ---------------------------------------------------------------

#[test]
fn supervisor_defs_mode_str_returns_only_string_modes() {
    let cfg_str = RuntimeConfig::from_text(Some("supervision_mode: systemd-user\n")).unwrap();
    assert_eq!(mode_str(&cfg_str).as_deref(), Some("systemd-user"));

    let cfg_int = RuntimeConfig::from_text(Some("supervision_mode: 42\n")).unwrap();
    assert_eq!(mode_str(&cfg_int), None);

    let cfg_empty = RuntimeConfig::from_text(None).unwrap();
    assert_eq!(mode_str(&cfg_empty), None);
}

// ---- supervision_cmd.rs ---------------------------------------------------------------

#[test]
fn supervision_cmd_reports_os_read_error_falsy_mode_and_direct_words_variants() {
    // 1) config.yaml I/O 讀取失敗（非 YAML 錯）→ ConfigError::Os 單行摘要，exit 1
    let t_io = TestEnv::posix()
        .with_config("supervision_mode: on-demand\n")
        .with_fs_fault_read_suffix("config.yaml");
    let (rc, out, err) = t_io.run(&["supervision-mode"]);
    assert_eq!(rc, 1);
    assert!(out.is_empty());
    assert!(err.contains("config.yaml 解析失敗"), "{err}");
    assert_eq!(err.lines().count(), 1, "摘要不得跨行：{err:?}");

    // 2) supervision_mode 為 falsy（false）→ 查詢輸出 on-demand
    let t_falsy = TestEnv::posix().with_config("supervision_mode: false\n");
    let (rc2, out2, err2) = t_falsy.run(&["supervision-mode"]);
    assert_eq!(rc2, 0, "err={err2}");
    assert_eq!(out2, "on-demand\n");

    // 3) 直接以 Namespace 的 ArgValue::Str 與 ArgValue::None 呼叫 run_supervision_mode / run_supervision_set
    let t_ns = TestEnv::posix().with_config("supervision_mode: systemd-user\n");
    let mut ns_none = Namespace::default();
    ns_none.vals.insert("words".into(), ArgValue::None);
    let (rc_q, out_q, err_q) = t_ns.with_cli_ctx_io(|ctx| run_supervision_mode(&ns_none, ctx));
    assert_eq!(rc_q, 0, "err={err_q}");
    assert_eq!(out_q, "systemd-user\n");

    let mut ns_str = Namespace::default();
    ns_str.vals.insert("words".into(), ArgValue::Str("set".into()));
    let (rc_s, out_s, err_s) = t_ns.with_cli_ctx_io(|ctx| run_supervision_mode(&ns_str, ctx));
    assert_eq!(rc_s, 2);
    assert_eq!(s(&json(&out_s), "error_code"), "INVALID_ARGS");
    assert!(err_s.contains("supervision-mode failed: INVALID_ARGS"), "{err_s}");

    let (rc_s2, out_s2, _) = t_ns.with_cli_ctx_io(|ctx| run_supervision_set(&ns_none, ctx, "on-demand"));
    assert_eq!(rc_s2, 2);
    assert_eq!(s(&json(&out_s2), "error_code"), "INVALID_ARGS");
}

// ---- service_cmd.rs：非字串 supervision_mode 與 YAML→JSON 轉換 ------------------------

#[test]
fn service_cmd_serializes_non_string_yaml_modes_and_rejects_unserializable_or_mixed_keys() {
    // 1) 包含 bool / big int / NaN / Infinity / -Infinity / 一般 float 的數值 key mapping
    //    （在 json.dumps sort_keys 下皆可序列化，並原樣帶入 mode 欄位回 NO_SYSTEMD）
    let t_num_map = TestEnv::posix().with_config(
        "supervision_mode:\n  true: [null, false, 1, 2.5, 'ok']\n  123456789012345678901234567890: big\n  .nan: nan_v\n  .inf: inf_v\n  -.inf: ninf_v\n  1.5: f_v\n",
    );
    let (rc1, out1, _) = t_num_map.run(&["service", "status"]);
    assert_eq!(rc1, 2, "{out1}");
    let j1 = json(&out1);
    assert_eq!(s(&j1, "error_code"), "NO_SYSTEMD");
    let mode_obj = &j1["mode"];
    assert_eq!(mode_obj["123456789012345678901234567890"], "big");
    assert_eq!(mode_obj["NaN"], "nan_v");
    assert_eq!(mode_obj["Infinity"], "inf_v");
    assert_eq!(mode_obj["-Infinity"], "ninf_v");
    assert_eq!(mode_obj["1.5"], "f_v");
    assert_eq!(mode_obj["true"].as_array().unwrap().len(), 5);

    // 2) 單一 null key mapping（可序列化為 "null"）
    let t_null_key = TestEnv::posix().with_config("supervision_mode:\n  null: only\n");
    let (rc2, out2, _) = t_null_key.run(&["service", "status"]);
    assert_eq!(rc2, 2, "{out2}");
    let j2 = json(&out2);
    assert_eq!(s(&j2, "error_code"), "NO_SYSTEMD");
    assert_eq!(j2["mode"]["null"], "only");

    // 3) 混用 str 與 int key → TypeError → INTERNAL_ERROR (rc=1)
    let t_mixed = TestEnv::posix().with_config("supervision_mode:\n  a: 1\n  2: 3\n");
    let (rc3, out3, _) = t_mixed.run(&["service", "status"]);
    assert_eq!(rc3, 1, "{out3}");
    let j3 = json(&out3);
    assert_eq!(s(&j3, "error_code"), "INTERNAL_ERROR");
    assert!(s(&j3, "message").contains("not supported between instances"), "{j3:?}");

    // 4) 各種不可 JSON 序列化值與不可當 JSON key 的可雜湊 YAML 型別（覆蓋 py_type_name 與 map_to_pydict）
    let bad_configs = [
        ("supervision_mode: 2026-01-01\n", "date"),
        ("supervision_mode: 2026-01-01 12:00:00\n", "datetime"),
        ("supervision_mode: !!binary \"YQ==\"\n", "bytes"),
        ("supervision_mode: !!set { a: null }\n", "set"),
        ("supervision_mode:\n  2026-01-01: val\n", "keys must be"),
        ("supervision_mode:\n  !!binary \"YQ==\": val\n", "bytes"),
        ("supervision_mode:\n  null: 1\n  a: 2\n", "not supported"),
    ];
    for (cfg, expected_type) in bad_configs {
        let t = TestEnv::posix().with_config(cfg);
        let (rc, out, err) = t.run(&["service", "status"]);
        assert_eq!(rc, 1, "cfg={cfg} out={out} err={err}");
        let j = json(&out);
        assert_eq!(s(&j, "error_code"), "INTERNAL_ERROR", "cfg={cfg}");
        assert!(
            s(&j, "message").contains(expected_type),
            "cfg={cfg} 訊息應包含 {expected_type}：{j:?}"
        );
    }
}

// ---- service_cmd.rs：公開入口、endpoint 解析失敗與無效 action -------------------------

#[test]
fn service_cmd_handles_invalid_action_remote_endpoint_and_mode_value_helper() {
    // 1) 直接呼叫 run_service 帶未知 action → INVALID_ARGS, exit 2
    let t1 = TestEnv::posix();
    let mut ns_bad = Namespace::default();
    ns_bad.vals.insert("action".into(), ArgValue::Str("bogus".into()));
    let (rc1, out1, err1) = t1.with_cli_ctx_io(|ctx| run_service(&ns_bad, ctx));
    assert_eq!(rc1, 2);
    assert_eq!(s(&json(&out1), "error_code"), "INVALID_ARGS");
    assert!(err1.contains("service bogus failed: INVALID_ARGS"), "{err1}");

    // 2) `service stop` 帶非 loopback `--endpoint` → print_endpoint_resolution_error (rc=1)
    let t2 = TestEnv::windows().with_supervisor_state("windows-task", true, false);
    let (rc2, out2, _) = t2.run(&["--endpoint", "tcp://192.0.2.9:48700", "service", "stop"]);
    assert_eq!(rc2, 1, "{out2}");
    assert_eq!(s(&json(&out2), "error_code"), "REMOTE_NOT_SUPPORTED");

    // 3) `run_service_action_with_endpoint` 帶非 loopback endpoint → 回報 REMOTE_NOT_SUPPORTED (rc=2)
    let (rc3, out3, err3) = t2.with_cli_ctx_io(|ctx| {
        run_service_action_with_endpoint(
            ctx,
            &SupervisionMode::WindowsTask,
            ServiceAction::Stop,
            false,
            "daemon stop",
            Some("service stop"),
            Some("tcp://192.0.2.9:48700"),
        )
    });
    assert_eq!(rc3, 2);
    let j3 = json(&out3);
    assert_eq!(s(&j3, "error_code"), "REMOTE_NOT_SUPPORTED");
    assert_eq!(s(&j3, "mode"), "windows-task");
    assert_eq!(s(&j3, "action"), "stop");
    assert_eq!(s(&j3, "_routed_to"), "service stop");
    assert!(err3.contains("daemon stop failed: REMOTE_NOT_SUPPORTED"), "{err3}");

    // 4) `run_service_action_with_mode_value`：非字串 raw_mode + routed_to 轉送
    let (rc4, out4, _) = t1.with_cli_ctx_io(|ctx| {
        run_service_action_with_mode_value(
            ctx,
            &SupervisionMode::OnDemand,
            ServiceAction::Start,
            false,
            "daemon start",
            Some("service start"),
            Some(PyValue::Int(PyInt::Small(7))),
        )
    });
    assert_eq!(rc4, 2);
    let j4 = json(&out4);
    assert_eq!(j4["mode"], PyValue::Int(PyInt::Small(7)));
    assert_eq!(s(&j4, "_routed_to"), "service start");
    assert_eq!(s(&j4, "error_code"), "NO_SYSTEMD");
}

// ---- service_cmd.rs：windows-task 生命週期鎖與 stop/restart 失敗路徑 ------------------

#[test]
fn service_start_windows_task_handles_lock_errors_config_reload_and_reroute() {
    // 1) 取安裝鎖非 WouldBlock 錯誤 → exit 2，帶 mode 與 action
    let t1 = TestEnv::windows()
        .with_install_root()
        .with_supervisor_state("windows-task", true, false)
        .with_fs_fault_lock(PalErrorKind::PermissionDenied);
    let (rc1, out1, _) = t1.run(&["service", "start"]);
    assert_eq!(rc1, 2, "{out1}");
    let j1 = json(&out1);
    assert_eq!(s(&j1, "mode"), "windows-task");
    assert_eq!(s(&j1, "action"), "start");
    assert!(!b(&j1, "ok"));

    // 2) 鎖內重讀 config.yaml 失敗（第 2 次讀取改為壞 YAML）→ Reported(1)
    let t2 = TestEnv::windows()
        .with_install_root()
        .with_supervisor_state("windows-task", true, false)
        .with_config_rewritten_on_nth_read(2, b"supervision_mode: [broken\n");
    let (rc2, out2, _) = t2.run(&["service", "start"]);
    assert_eq!(rc2, 1, "{out2}");
    let j2 = json(&out2);
    assert_eq!(s(&j2, "error_code"), "INTERNAL_ERROR");
    assert!(s(&j2, "message").contains("config.yaml 解析失敗"), "{j2:?}");

    // 3) 鎖內重讀 config.yaml 變成不可 JSON 序列化值 → ModeSerializationFailed，無 fallback 走 INTERNAL_ERROR (rc=1)
    let t3 = TestEnv::windows()
        .with_install_root()
        .with_supervisor_state("windows-task", true, false)
        .with_config_rewritten_on_nth_read(2, b"supervision_mode: 2026-01-01\n");
    let (rc3, out3, _) = t3.run(&["service", "start"]);
    assert_eq!(rc3, 1, "{out3}");
    let j3 = json(&out3);
    assert_eq!(s(&j3, "error_code"), "INTERNAL_ERROR");
    assert!(s(&j3, "message").contains("date"), "{j3:?}");

    // 4) 鎖內重讀 config.yaml 變成 on-demand（service start 無 fallback → 轉走 NO_SYSTEMD, exit 2）
    let t4 = TestEnv::windows()
        .with_install_root()
        .with_supervisor_state("windows-task", true, false)
        .with_config_rewritten_on_nth_read(2, b"supervision_mode: on-demand\n");
    let (rc4, out4, _) = t4.run(&["service", "start"]);
    assert_eq!(rc4, 2, "{out4}");
    let j4 = json(&out4);
    assert_eq!(s(&j4, "error_code"), "NO_SYSTEMD");
    assert_eq!(s(&j4, "mode"), "on-demand");

    // 5) 鎖內重讀 config.yaml 變成非字串數字 mode → Reroute 帶 raw_mode，回 NO_SYSTEMD
    let t5 = TestEnv::windows()
        .with_install_root()
        .with_supervisor_state("windows-task", true, false)
        .with_config_rewritten_on_nth_read(2, b"supervision_mode: 99\n");
    let (rc5, out5, _) = t5.run(&["service", "start"]);
    assert_eq!(rc5, 2, "{out5}");
    let j5 = json(&out5);
    assert_eq!(s(&j5, "error_code"), "NO_SYSTEMD");
    assert_eq!(j5["mode"], PyValue::Int(PyInt::Small(99)));
}

#[test]
fn service_stop_and_restart_windows_task_cover_hard_stop_io_and_enable_start_failures() {
    // 1) windows-task stop 走 hard_stop 帶回 stdout/stderr 與 rc，並回 ok=true, graceful=false
    let t1 = TestEnv::windows()
        .with_supervisor_state("windows-task", true, true)
        .with_daemon_alive_then_gone(TestEnv::win_endpoint(), 4444, 100);
    t1.service()
        .stop_rpc_on_hard_stop(t1.rpc().clone(), TestEnv::win_endpoint());
    t1.service().respond(ServiceResult {
        ok: true,
        mode: "windows-task".into(),
        action: "hard_stop".into(),
        rc: Some(0),
        stdout: Some("task ended".into()),
        stderr: Some("forced".into()),
        error_code: None,
        hint: None,
        phase: None,
    });
    // 設 daemon 活到 hard_stop 把 RPC 關掉（10 秒逾時觸發 hard_stop）
    let t1_hs = TestEnv::windows()
        .with_supervisor_state("windows-task", true, true)
        .with_rpc_ok(TestEnv::win_endpoint(), "health.ping", r#"{"ok":true,"pong":true}"#)
        .with_rpc_ok(TestEnv::win_endpoint(), "daemon.stop", r#"{"ok":true,"stopping":true}"#);
    t1_hs
        .service()
        .stop_rpc_on_hard_stop(t1_hs.rpc().clone(), TestEnv::win_endpoint());
    t1_hs.service().respond(ServiceResult {
        ok: true,
        mode: "windows-task".into(),
        action: "hard_stop".into(),
        rc: Some(0),
        stdout: Some("task ended".into()),
        stderr: Some("forced".into()),
        error_code: None,
        hint: None,
        phase: None,
    });
    let (rc1, out1, _) = t1_hs.run(&["service", "stop"]);
    assert_eq!(rc1, 0, "{out1}");
    let j1 = json(&out1);
    assert!(b(&j1, "ok"));
    assert!(!b(&j1, "graceful"));
    assert_eq!(s(&j1, "stdout"), "task ended");
    assert_eq!(s(&j1, "stderr"), "forced");

    // 2) windows-task restart：stop 成功但重新 set_enabled(true) 失敗 → phase=service_restart_enable, exit 2
    let t2 = TestEnv::windows().with_supervisor_state("windows-task", true, false);
    t2.service().fail_records("set_enabled:true", 5);
    let (rc2, out2, _) = t2.run(&["service", "restart"]);
    assert_eq!(rc2, 2, "{out2}");
    let j2 = json(&out2);
    assert_eq!(s(&j2, "phase"), "service_restart_enable");
    assert_eq!(s(&j2, "error_code"), "INTERNAL_ERROR");
    assert!(b(&j2, "graceful"));

    // 3) windows-task restart：重新啟用成功但 Start 失敗 → action=restart, ok=false, exit 2
    let t3 = TestEnv::windows().with_supervisor_state("windows-task", true, false);
    t3.service().respond(ServiceResult {
        ok: false,
        mode: "windows-task".into(),
        action: "start".into(),
        rc: Some(1),
        stdout: None,
        stderr: Some("start denied".into()),
        error_code: Some("INTERNAL_ERROR"),
        hint: None,
        phase: None,
    });
    let (rc3, out3, _) = t3.run(&["service", "restart"]);
    assert_eq!(rc3, 2, "{out3}");
    let j3 = json(&out3);
    assert!(!b(&j3, "ok"));
    assert_eq!(s(&j3, "action"), "restart");
    assert!(b(&j3, "graceful"));

    // 4) windows-task stop：disable 失敗 → StopFailure::Service → graceful=false, exit 2
    let t4 = TestEnv::windows().with_supervisor_state("windows-task", true, false);
    t4.service().fail_records("set_enabled:false", 5);
    let (rc4, out4, _) = t4.run(&["service", "stop"]);
    assert_eq!(rc4, 2, "{out4}");
    let j4 = json(&out4);
    assert!(!b(&j4, "ok"));
    assert!(!b(&j4, "graceful"));
    assert_eq!(s(&j4, "action"), "stop");
}
