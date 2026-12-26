//! 0.5.3 覆蓋補測（sw-cli 二）：`delegate` 與 `endpoint_resolve` 的安全檢查、錯誤回報與 YAML 保留編輯。
//!
//! 所有測試皆使用隔離 `TestEnv` 與記憶體替身，不執行主機程式、不觸及真實家目錄或設定檔。

mod support;

use std::ffi::OsString;
use std::path::PathBuf;

use support::*;
use sw_cli::delegate::{
    classify_with_groups, maybe_delegate, override_test_group, resolve_target, run_delegate,
    DelegateError, Route,
};
use sw_cli::endpoint_resolve::{
    config_write_path, endpoint_alive, probe_instance_lock_held, replace_root_yaml_scalar_value,
    resolve_endpoint_info, resolve_local_management_endpoint, save_runtime_config,
    save_runtime_config_preserving, target_instance_endpoint, EndpointArgs, ResolveFailure,
};
use sw_pal::service_ctl::SupervisionMode;
use sw_proto::config_types::RuntimeConfig;
use sw_proto::error_codes::ErrorCode;

fn os(items: &[&str]) -> Vec<OsString> {
    items.iter().map(OsString::from).collect()
}

// ---- delegate.rs ----------------------------------------------------------------------

#[test]
fn delegate_maybe_delegate_and_classify_edge_cases() {
    // Stage 1B 後 DELEGATED_GROUPS 為空，maybe_delegate 一律回 None
    assert_eq!(maybe_delegate(&os(&["daemon", "status"])), None);
    assert_eq!(maybe_delegate(&os(&[])), None);

    // `--` 後無群組、非委派群組、委派群組與前導選項跳過
    assert_eq!(classify_with_groups(&os(&["--"]), &["daemon"]), Route::Native);
    assert_eq!(
        classify_with_groups(&os(&["--", "session"]), &["daemon"]),
        Route::Native
    );
    assert_eq!(
        classify_with_groups(&os(&["--", "daemon"]), &["daemon"]),
        Route::Delegate { group: "daemon" }
    );
    assert_eq!(
        classify_with_groups(&os(&["--socket", "/tmp/a.sock", "daemon"]), &["daemon"]),
        Route::Delegate { group: "daemon" }
    );
    assert_eq!(
        classify_with_groups(&os(&["--socket=/tmp/a.sock", "daemon"]), &["daemon"]),
        Route::Delegate { group: "daemon" }
    );

    // 非白名單的 test_group_override 不得觸發委派（直接走原生命令）
    let _guard = override_test_group("not-in-candidates");
    let t = TestEnv::posix();
    let (rc, out, _) = t.run(&["supervision-mode"]);
    assert_eq!(rc, 0);
    assert_eq!(out, "on-demand\n");
}

#[test]
fn delegate_resolve_target_covers_current_release_and_manifest_failure_paths() {
    // 1) current-release.json 讀取失敗、非 UTF-8、無效 JSON、無效 schema
    let t_read = TestEnv::posix()
        .with_current_exe_path(&PathBuf::from("/fake/root/bin/serialwrap"))
        .with_fs_read_override("/fake/root/bin/current-release.json", b"{}")
        .with_fs_fault_read_suffix("current-release.json");
    let pf_read = t_read.platform();
    let err_r = resolve_target(&pf_read, &os(&["daemon"])).err().unwrap();
    assert!(
        matches!(err_r, DelegateError::Unavailable(ref m) if m.contains("current-release.json")),
        "{err_r:?}"
    );

    let t_utf8 = TestEnv::posix()
        .with_current_exe_path(&PathBuf::from("/fake/root/bin/serialwrap"))
        .with_fs_read_override("/fake/root/bin/current-release.json", &[0xff, 0xfe]);
    let err_u = resolve_target(&t_utf8.platform(), &os(&["daemon"])).err().unwrap();
    assert!(
        matches!(err_u, DelegateError::Unavailable(ref m) if m.contains("current-release.json")),
        "{err_u:?}"
    );

    let t_bad_cur = TestEnv::posix()
        .with_current_exe_path(&PathBuf::from("/fake/root/bin/serialwrap"))
        .with_fs_read_override("/fake/root/bin/current-release.json", b"{bad");
    let err_bc = resolve_target(&t_bad_cur.platform(), &os(&["daemon"])).err().unwrap();
    assert!(
        matches!(err_bc, DelegateError::Unavailable(ref m) if m.contains("current-release.json")),
        "{err_bc:?}"
    );

    // 2) 無 current-release.json 且 exe 沒有上兩層目錄（例如 /serialwrap）→ manifest not found
    let t_shallow = TestEnv::posix().with_current_exe_path(&PathBuf::from("/serialwrap"));
    let err_sh = resolve_target(&t_shallow.platform(), &os(&["daemon"])).err().unwrap();
    assert!(
        matches!(err_sh, DelegateError::Unavailable(ref m) if m.contains("release manifest not found")),
        "{err_sh:?}"
    );

    // 3) current-release.json 指向絕對目錄（覆蓋 join_relative 絕對路徑分支），manifest 讀取失敗／非 UTF-8／RetirementInconsistent
    let t_abs = TestEnv::posix();
    let exe_dir = t_abs.home().join("inst/bin");
    let ver_dir = t_abs.home().join("abs-ver");
    std::fs::create_dir_all(&exe_dir).unwrap();
    std::fs::create_dir_all(&ver_dir).unwrap();
    let cur_json = format!(
        r#"{{"bundle_version":"0.5.3","dir":{},"previous":null}}"#,
        sw_proto::pyjson::dumps(&sw_proto::pyjson::PyValue::Str(ver_dir.to_string_lossy().into_owned()), &sw_proto::pyjson::CLI_STDOUT)
    );
    t_abs.write_file(&exe_dir.join("current-release.json"), cur_json.as_bytes());
    t_abs.write_file(&ver_dir.join("release-manifest.json"), b"{}");
    let t_mread = t_abs
        .with_current_exe_path(&exe_dir.join("serialwrap"))
        .with_fs_fault_read_suffix("release-manifest.json");
    let err_mr = resolve_target(&t_mread.platform(), &os(&["daemon"])).err().unwrap();
    assert!(
        matches!(err_mr, DelegateError::Unavailable(ref m) if m.contains("invalid release manifest")),
        "{err_mr:?}"
    );

    // 非 UTF-8 manifest（先寫 bin/serialwrap 讓 realpath 成功）
    let t_mutf8 = TestEnv::posix();
    let ver2 = t_mutf8.bundle_dir();
    t_mutf8.write_file(&ver2.join("bin/serialwrap"), b"fake-exe");
    t_mutf8.write_file(&ver2.join("release-manifest.json"), &[0xff, 0xfe]);
    let err_mu = resolve_target(&t_mutf8.platform(), &os(&["daemon"])).err().unwrap();
    assert!(
        matches!(err_mu, DelegateError::Unavailable(ref m) if m.contains("invalid release manifest")),
        "{err_mu:?}"
    );

    // RetirementInconsistent manifest（stage=3 但缺 retirement）→ 涵蓋 manifest_error_detail 的 RetirementInconsistent 分支
    let t_ret_bad = TestEnv::posix();
    let ver3 = t_ret_bad.bundle_dir();
    t_ret_bad.write_file(&ver3.join("bin/serialwrap"), b"fake-exe");
    let bad_ret_manifest = format!(
        r#"{{"schema_version":1,"bundle_version":"0.5.3","stage":"3","target":"x86_64-unknown-linux-gnu","git_revision":"t","components":{{"cli":{{"implementation":"rust","version":"0.5.3","path":"bin/serialwrap","sha256":"{h}"}},"daemon":{{"implementation":"rust","version":"0.5.3","launcher":{{"path":"bin/serialwrapd","sha256":"{h}"}}}}}}}}"#,
        h = "0".repeat(64)
    );
    t_ret_bad.write_file(&ver3.join("release-manifest.json"), bad_ret_manifest.as_bytes());
    let err_rb = resolve_target(&t_ret_bad.platform(), &os(&["daemon"])).err().unwrap();
    assert!(
        matches!(err_rb, DelegateError::Unavailable(ref m) if m.contains("invalid release manifest")),
        "{err_rb:?}"
    );

    // 4) delegate entry 為絕對路徑但指向目錄 → delegate entry not found；指向實檔且不含 -B → 自動插 -B
    let t_entry = TestEnv::posix();
    let ver4 = t_entry.bundle_dir();
    t_entry.write_file(&ver4.join("bin/serialwrap"), b"fake-exe");
    let entry_dir = ver4.join("py/dir_entry");
    std::fs::create_dir_all(&entry_dir).unwrap();
    let manifest_dir_entry = format!(
        r#"{{"schema_version":1,"bundle_version":"0.5.3","stage":"test","target":"x86_64-unknown-linux-gnu","git_revision":"t","components":{{"cli":{{"implementation":"rust","version":"0.5.3","path":"bin/serialwrap","sha256":"{h}"}},"python_cli_delegate":{{"entry":[{},"-I","m.py"]}}}}}}"#,
        sw_proto::pyjson::dumps(&sw_proto::pyjson::PyValue::Str(entry_dir.to_string_lossy().into_owned()), &sw_proto::pyjson::CLI_STDOUT),
        h = "0".repeat(64)
    );
    t_entry.write_file(&ver4.join("release-manifest.json"), manifest_dir_entry.as_bytes());
    let err_de = resolve_target(&t_entry.platform(), &os(&["daemon"])).err().unwrap();
    assert!(
        matches!(err_de, DelegateError::Unavailable(ref m) if m.contains("delegate entry not found")),
        "{err_de:?}"
    );

    let entry_file = ver4.join("py/python3");
    t_entry.write_file(&entry_file, b"fake-py");
    let manifest_file_entry = format!(
        r#"{{"schema_version":1,"bundle_version":"0.5.3","stage":"test","target":"x86_64-unknown-linux-gnu","git_revision":"t","components":{{"cli":{{"implementation":"rust","version":"0.5.3","path":"bin/serialwrap","sha256":"{h}"}},"python_cli_delegate":{{"entry":[{},"-I","m.py"]}}}}}}"#,
        sw_proto::pyjson::dumps(&sw_proto::pyjson::PyValue::Str(entry_file.to_string_lossy().into_owned()), &sw_proto::pyjson::CLI_STDOUT),
        h = "0".repeat(64)
    );
    t_entry.write_file(&ver4.join("release-manifest.json"), manifest_file_entry.as_bytes());
    let target = resolve_target(&t_entry.platform(), &os(&["daemon", "status"]))
        .expect("絕對路徑且存在檔案的 delegate entry 應成功解析");
    assert_eq!(target.argv[0], entry_file.as_os_str());
    assert_eq!(target.argv[1], OsString::from("-B"));

    // 5) run_delegate：FakeProcessCtl::exec_or_wait 回 Unsupported → INTERNAL_ERROR (rc=1)
    let t_run = t_entry.with_process();
    let (rc_run, out_run, err_run) =
        t_run.with_cli_ctx_io(|ctx| run_delegate(ctx, &os(&["daemon", "status"]), "daemon"));
    assert_eq!(rc_run, 1);
    assert_eq!(s(&json(&out_run), "error_code"), "INTERNAL_ERROR");
    assert!(s(&json(&out_run), "message").contains("exec failed"), "{out_run}");
    assert!(err_run.contains("daemon failed: INTERNAL_ERROR"), "{err_run}");

    // run_delegate 遞迴深度超限 → delegation recursion detected
    let t_rec = TestEnv::posix().with_var("SERIALWRAP_DELEGATE_DEPTH", "2");
    let (rc_rec, out_rec, _) =
        t_rec.with_cli_ctx_io(|ctx| run_delegate(ctx, &os(&["daemon"]), "daemon"));
    assert_eq!(rc_rec, 1);
    assert!(
        s(&json(&out_rec), "message").contains("delegation recursion detected"),
        "{out_rec}"
    );
}

// ---- endpoint_resolve.rs --------------------------------------------------------------

#[test]
fn endpoint_resolve_covers_local_errors_lock_probe_guards_and_non_string_config() {
    // 1) local_endpoint_error：無效 endpoint 格式 → INVALID_ARGS
    let t = TestEnv::posix();
    let err_parse = t
        .with_cli_ctx(|ctx| {
            resolve_local_management_endpoint(ctx, Some("tcp://127.0.0.1:bad"), None, None)
        })
        .expect_err("無效埠號應回 InvalidArgs");
    assert_eq!(err_parse.code, ErrorCode::InvalidArgs);

    // 2) resolve_local_management_endpoint：config.yaml socket_path 非字串 → INVALID_ARGS
    let t_nonstr = TestEnv::posix().with_config("socket_path: 12345\n");
    let err_ns = t_nonstr
        .with_cli_ctx(|ctx| resolve_local_management_endpoint(ctx, None, None, None))
        .expect_err("非字串 socket_path 應回 InvalidArgs");
    assert_eq!(err_ns.code, ErrorCode::InvalidArgs);
    assert!(err_ns.message.contains("必須是字串"), "{}", err_ns.message);

    // 3) resolve_endpoint_info：falsy socket_path 落回 default；float/bool/list 回 Crash(TypeError)
    let t_falsy = TestEnv::posix().with_config("socket_path: false\n");
    let res_f = t_falsy
        .with_cli_ctx(|ctx| {
            resolve_endpoint_info(
                ctx,
                &EndpointArgs {
                    endpoint: None,
                    socket: None,
                    bench: None,
                },
            )
        })
        .expect("falsy socket_path 應回退 default");
    assert_eq!(res_f.source, "default");

    for (cfg, expected_ty) in [
        ("socket_path: 1.5\n", "float"),
        ("socket_path: true\n", "bool"),
        ("socket_path: [1, 2]\n", "object"),
    ] {
        let t_bad = TestEnv::posix().with_config(cfg);
        let crash = t_bad
            .with_cli_ctx(|ctx| {
                resolve_endpoint_info(
                    ctx,
                    &EndpointArgs {
                        endpoint: None,
                        socket: None,
                        bench: None,
                    },
                )
            })
            .expect_err(&format!("非字串 socket_path ({cfg}) 應回 Crash"));
        match crash {
            ResolveFailure::Crash(msg) => {
                assert!(msg.contains(expected_ty), "cfg={cfg} msg={msg}");
            }
            other => panic!("預期 Crash，得到 {other:?}"),
        }
    }

    // 4) probe_instance_lock_held 守衛：Unix socket、非 loopback TCP、POSIX 平台
    let tw = TestEnv::windows();
    assert!(
        tw.with_cli_ctx(|ctx| probe_instance_lock_held(ctx, "unix:///tmp/a.sock"))
            .unwrap_err()
            .contains("需要 TCP endpoint")
    );
    assert!(
        tw.with_cli_ctx(|ctx| probe_instance_lock_held(ctx, "tcp://192.0.2.5:48700"))
            .unwrap_err()
            .contains("非 loopback")
    );
    assert!(
        t.with_cli_ctx(|ctx| probe_instance_lock_held(ctx, "tcp://127.0.0.1:48700"))
            .unwrap_err()
            .contains("不適用於此平台")
    );

    // 5) endpoint_alive 對無法解析的 endpoint 保守回 true；target_instance_endpoint 涵蓋跨模式預設
    assert!(t.with_cli_ctx(|ctx| endpoint_alive(ctx, "tcp://127.0.0.1:badport")));
    let sys_ep = t.with_cli_ctx(|ctx| {
        target_instance_endpoint(
            ctx,
            &SupervisionMode::SystemdSystem,
            &SupervisionMode::OnDemand,
            "/tmp/old.sock",
        )
    });
    assert_eq!(sys_ep.unwrap(), "/run/serialwrap/serialwrapd.sock");

    // 6) config_write_path 展開 ~user（覆蓋 EnvHome::user_home）與 SERIALWRAP_TCP_PORT
    let t_cfg_user = TestEnv::windows()
        .with_var("SERIALWRAP_CONFIG", "~tester/custom.yaml")
        .with_var("SERIALWRAP_TCP_PORT", "48888");
    let write_p = t_cfg_user.with_cli_ctx(|ctx| config_write_path(ctx));
    assert!(write_p.to_string_lossy().ends_with("custom.yaml"), "{write_p:?}");
    let resolved_port = t_cfg_user
        .with_cli_ctx(|ctx| resolve_local_management_endpoint(ctx, None, None, None))
        .expect("應採用 SERIALWRAP_TCP_PORT");
    assert_eq!(resolved_port.endpoint, "tcp://127.0.0.1:48888");
    assert_eq!(resolved_port.source, "SERIALWRAP_TCP_PORT");

    // 7) save_runtime_config：mkdirs 失敗回 ConfigError::Os
    let t_mk = TestEnv::posix()
        .with_var("SERIALWRAP_CONFIG", "/nope/sub/config.yaml")
        .with_fs_fault_mkdirs_suffix("/sub");
    let cfg = RuntimeConfig::from_text(None).unwrap();
    let err_save = t_mk
        .with_cli_ctx(|ctx| save_runtime_config(ctx, &cfg))
        .expect_err("mkdirs 失敗應回 Err");
    assert!(format!("{err_save:?}").contains("Os"), "{err_save:?}");
}

#[test]
fn replace_root_yaml_scalar_and_save_preserving_cover_quoting_comments_shapes_and_errors() {
    // 1) 雙引號 key/value（含 \" 與 \\ 跳脫與引號內 #）、單引號 key/value（含 '' 跳脫）、
    //    空白值加註解、NaN/Seq/Set/Map 等型別（覆蓋 yaml_comment_start / mapping_key_colon / yaml_values_equal）
    let rich_yaml = "\
%YAML 1.1
--- # doc start
\"socket_path\": \"tcp://127.0.0.1:48700#keep\\\"esc\\\\\" # trailing comment
'supervision_mode': 'on''demand' # single quote
empty_key:   # empty scalar
nan_val: .nan
seq_val: [1, 2]
set_val: !!set { a: null, b: null }
nested_map:
  k: v
";
    let updated =
        replace_root_yaml_scalar_value(rich_yaml, "socket_path", "tcp://127.0.0.1:48701")
            .expect("雙引號鍵值含跳脫與註解應可安全替換");
    assert!(
        updated.contains("\"socket_path\": \"tcp://127.0.0.1:48701\" # trailing comment"),
        "{updated}"
    );
    assert!(updated.contains("nan_val: .nan"), "其他鍵須原樣保留：{updated}");

    let updated_sq = replace_root_yaml_scalar_value(&updated, "supervision_mode", "a'b")
        .expect("單引號鍵值應可安全替換並跳脫單引號");
    assert!(updated_sq.contains("'supervision_mode': 'a''b' # single quote"), "{updated_sq}");

    let updated_empty = replace_root_yaml_scalar_value(&updated_sq, "empty_key", "filled")
        .expect("空純量加註解應補值並保留註解");
    assert!(updated_empty.contains("empty_key: 'filled'   # empty scalar"), "{updated_empty}");

    // 2) 空文件（只有註解）與空 flow mapping `{}`、以及無尾換行的 CRLF 檔案
    let from_empty = replace_root_yaml_scalar_value("# only comment\n", "socket_path", "tcp://127.0.0.1:48701")
        .expect("僅註解的空白檔應可追加根鍵");
    assert!(from_empty.contains("socket_path: 'tcp://127.0.0.1:48701'\n"), "{from_empty}");

    let from_flow = replace_root_yaml_scalar_value("{} # empty\n", "socket_path", "tcp://127.0.0.1:48701")
        .expect("空 flow mapping 應可轉寫為單行根鍵");
    assert!(from_flow.starts_with("socket_path: 'tcp://127.0.0.1:48701' # empty\n"), "{from_flow}");

    let from_crlf = replace_root_yaml_scalar_value("a: 1\r\nb: 2", "socket_path", "tcp://127.0.0.1:48702")
        .expect("無尾換行 CRLF 應補 CRLF 再追加");
    assert!(from_crlf.ends_with("\r\nsocket_path: 'tcp://127.0.0.1:48702'\r\n"), "{from_crlf:?}");

    // 3) 不安全根結構皆必須拒絕（縮排根內容、非空 flow mapping、根為序列或純量）
    for (bad, reason) in [
        ("  socket_path: a\n", "縮排"),
        ("{a: 1}\n", "非空根 flow mapping"),
        ("- item1\n- item2\n", "block mapping"),
        ("just_scalar\n", "block mapping"),
    ] {
        let err = replace_root_yaml_scalar_value(bad, "socket_path", "x")
            .expect_err(&format!("應拒絕不安全根形狀：{bad:?}"));
        assert!(
            err.to_string().contains(reason),
            "bad={bad:?} err={err}"
        );
    }

    // 4) save_runtime_config_preserving：同時改 mode + socket_path、不存在時新建、
    //    不安全根形狀印手動提示到 stderr、read/write 失敗皆回 ConfigError::Os
    let t_new = TestEnv::windows();
    t_new
        .with_cli_ctx(|ctx| {
            save_runtime_config_preserving(ctx, Some("windows-task"), Some("tcp://127.0.0.1:48705"))
        })
        .expect("檔案不存在時應建立並寫入兩鍵");
    let written = std::fs::read_to_string(t_new.config_path()).unwrap();
    assert!(written.contains("supervision_mode: 'windows-task'"), "{written}");
    assert!(written.contains("socket_path: 'tcp://127.0.0.1:48705'"), "{written}");

    let t_hint = TestEnv::windows().with_config("{a: 1}\n");
    let (res_hint, _, err_hint) = t_hint.with_cli_ctx_io(|ctx| {
        save_runtime_config_preserving(ctx, Some("on-demand"), Some("tcp://127.0.0.1:48705"))
    });
    assert!(res_hint.is_err());
    assert!(err_hint.contains("請手動設定 socket_path"), "{err_hint}");

    let t_wfail = TestEnv::windows()
        .with_config("supervision_mode: on-demand\n")
        .with_fs_fault_write_suffix("config.yaml");
    assert!(t_wfail
        .with_cli_ctx(|ctx| save_runtime_config_preserving(ctx, None, Some("tcp://127.0.0.1:48709")))
        .is_err());

    let t_rfail = TestEnv::windows()
        .with_config("supervision_mode: on-demand\n")
        .with_fs_fault_read_suffix("config.yaml");
    assert!(t_rfail
        .with_cli_ctx(|ctx| save_runtime_config_preserving(ctx, None, Some("tcp://127.0.0.1:48709")))
        .is_err());
}
