//! Batch 6 補測：`argparse/{parser,help,usage,mod}.rs`、`lib.rs`、`cli_trace.rs`、
//! `client.rs`、`tree_digest.rs`、`state_migrate.rs`、`argv.rs`、`ctx.rs`。

#[allow(dead_code)]
mod support;

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::Path;
use std::sync::Arc;

use support::TestEnv;
use sw_cli::argparse::{
    format_help, format_usage, help_width, parse_args, ActionKind, ActionSpec, ArgValue, Conv,
    MutexSpec, Nargs, ParseResult, ParserSpec, SubTarget, SubparserEntry, SubparsersSpec,
};
use sw_cli::cli_trace::{
    describe_connect_failure, describe_post_send_failure, format_trace_line, TraceMeta,
};
use sw_cli::client::{call, sock_timeout};
use sw_cli::ctx::stdout_writer;
use sw_cli::state_migrate::migrate_legacy_state;
use sw_cli::{argv, json_boundary_command, run, run_process_with};
use sw_pal::fs_ops::FsOps;
use sw_pal::traits::{FsRead, PalError, PalErrorKind, PalResult, SockTimeout};
use sw_proto::pyjson::{PyDict, PyInt, PyValue};
use sw_proto::release_manifest::parse_manifest;

const INTERNAL_SYSTEM_PROFILE_MIGRATION_ENV: &str = "SW_INTERNAL_P290_MIGRATE_SYSTEM_PROFILES";

fn empty_spec(prog: &str) -> ParserSpec {
    ParserSpec {
        prog: prog.to_string(),
        description: None,
        epilog: None,
        raw_text: false,
        raw_description: false,
        add_help: true,
        allow_abbrev: true,
        actions: Vec::new(),
        mutex: Vec::new(),
        sub: None,
    }
}

fn action(
    option_strings: Vec<&'static str>,
    dest: &'static str,
    kind: ActionKind,
) -> ActionSpec {
    ActionSpec {
        option_strings,
        dest,
        kind,
        nargs: Nargs::One,
        conv: Conv::Str,
        default: ArgValue::None,
        choices: None,
        required: false,
        help: None,
        metavar: None,
        version: None,
    }
}

fn sv(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_string()).collect()
}

#[test]
fn argparse_parser_covers_negative_decimals_short_clusters_backtracking_delegated_and_edge_cases() {
    // 1) 負小數參數、單一 "-"、非 '-' 開頭選項字串與負數選項比對（negative_number / parse_optional）
    let mut spec_neg = empty_spec("prog");
    spec_neg.actions = vec![
        action(vec!["plain", "-f"], "flag", ActionKind::StoreTrue),
        action(vec![], "val", ActionKind::Store),
    ];
    match parse_args(&spec_neg, &sv(&["-3.14"]), 80) {
        ParseResult::Ok(ns) => assert_eq!(ns.str("val"), Some("-3.14")),
        _ => panic!("負小數應被視為位置參數"),
    }
    match parse_args(&spec_neg, &sv(&["-"]), 80) {
        ParseResult::Ok(ns) => assert_eq!(ns.str("val"), Some("-")),
        _ => panic!("單一 '-' 應被視為位置參數"),
    }
    // 含負數選項（-1.5）時，-1.5 應解析為選項而非位置參數
    let mut spec_neg_opt = empty_spec("prog");
    spec_neg_opt.actions = vec![action(vec!["-1.5"], "neg", ActionKind::StoreTrue)];
    match parse_args(&spec_neg_opt, &sv(&["-1.5"]), 80) {
        ParseResult::Ok(ns) => assert_eq!(ns.get("neg"), &ArgValue::Bool(true)),
        _ => panic!("宣告為選項的 -1.5 應解析為選項"),
    }

    // 2) 單破折號長選項前綴縮寫（get_option_tuples lines 118-123）
    let mut spec_single_long = empty_spec("prog");
    spec_single_long.actions = vec![action(vec!["-foo"], "foo", ActionKind::StoreTrue)];
    match parse_args(&spec_single_long, &sv(&["-fo"]), 80) {
        ParseResult::Ok(ns) => assert_eq!(ns.get("foo"), &ArgValue::Bool(true)),
        _ => panic!("單破折號長選項縮寫應匹配 -foo"),
    }

    // 3) 短選項叢集：-ab=val（store_true + store 帶 =）、-a-x（ignored explicit）、-ax（未知短選項進 extras）
    let mut spec_cluster = empty_spec("prog");
    spec_cluster.actions = vec![
        action(vec!["-a"], "a", ActionKind::StoreTrue),
        action(vec!["-b"], "b", ActionKind::Store),
        action(vec!["-c"], "c", ActionKind::StoreTrue),
    ];
    match parse_args(&spec_cluster, &sv(&["-ab=hello"]), 80) {
        ParseResult::Ok(ns) => {
            assert_eq!(ns.get("a"), &ArgValue::Bool(true));
            assert_eq!(ns.str("b"), Some("hello"));
        }
        _ => panic!("-ab=hello 應同時設定 a=true 與 b=hello"),
    }
    match parse_args(&spec_cluster, &sv(&["-ac=boom"]), 80) {
        ParseResult::Exit(ex) => {
            assert_eq!(ex.code, 2);
            assert!(ex.stderr.contains("ignored explicit argument"), "{}", ex.stderr);
        }
        _ => panic!("-ac=boom 應以 ignored explicit argument 失敗"),
    }
    match parse_args(&spec_cluster, &sv(&["-a-x"]), 80) {
        ParseResult::Exit(ex) => {
            assert_eq!(ex.code, 2);
            assert!(ex.stderr.contains("ignored explicit argument"), "{}", ex.stderr);
        }
        _ => panic!("-a-x 應以 ignored explicit argument 失敗"),
    }
    match parse_args(&spec_cluster, &sv(&["-ax"]), 80) {
        ParseResult::Exit(ex) => {
            assert_eq!(ex.code, 2);
            assert!(ex.stderr.contains("unrecognized arguments: -x"), "{}", ex.stderr);
        }
        _ => panic!("-ax 應回報未知選項 -x"),
    }

    // 4) apply_action：Count 初始值為 Int(Small)、Append 搭配 Conv::Int 報錯、位置 Help/Version 動作
    let mut spec_actions = empty_spec("prog");
    let mut cnt = action(vec!["-v"], "v", ActionKind::Count);
    cnt.default = ArgValue::Int(PyInt::Small(2));
    let mut app_int = action(vec!["--num"], "num", ActionKind::Append);
    app_int.conv = Conv::Int;
    spec_actions.actions = vec![cnt, app_int];
    match parse_args(&spec_actions, &sv(&["-v"]), 80) {
        ParseResult::Ok(ns) => assert_eq!(ns.get("v"), &ArgValue::Count(3)),
        _ => panic!("Count 預設 Int(2) 加 1 應為 Count(3)"),
    }
    match parse_args(&spec_actions, &sv(&["--num", "42"]), 80) {
        ParseResult::Exit(ex) => {
            assert_eq!(ex.code, 2);
            assert!(
                ex.stderr.contains("append action requires a string value"),
                "{}",
                ex.stderr
            );
        }
        _ => panic!("Append 非字串轉換應失敗"),
    }
    let mut spec_pos_ver = empty_spec("prog");
    spec_pos_ver.actions = vec![action(vec![], "pv", ActionKind::Version)];
    match parse_args(&spec_pos_ver, &sv(&["anything"]), 80) {
        ParseResult::Ok(ns) => assert_eq!(ns.get("pv"), &ArgValue::None),
        _ => panic!("位置 Version 動作於 apply_action 應回 Ok(())"),
    }

    // 5) action_value 與 action_match_lengths：
    //    - 位置參數前後帶 "--"
    //    - ZeroOrMore 位置參數空值保留非 None 預設值
    //    - ZeroOrMore 帶 choices 驗非法選項
    //    - 兩個位置參數（ZeroOrMore + One）觸發 find_positional_match 回溯
    let mut spec_pos = empty_spec("prog");
    let mut p_one = action(vec![], "first", ActionKind::Store);
    p_one.nargs = Nargs::One;
    spec_pos.actions = vec![p_one];
    match parse_args(&spec_pos, &sv(&["--", "val"]), 80) {
        ParseResult::Ok(ns) => assert_eq!(ns.str("first"), Some("val")),
        _ => panic!("-- val 應解析 first=val"),
    }
    match parse_args(&spec_pos, &sv(&["val", "--"]), 80) {
        ParseResult::Ok(ns) => assert_eq!(ns.str("first"), Some("val")),
        _ => panic!("val -- 應解析 first=val"),
    }

    let mut spec_zm = empty_spec("prog");
    let mut p_zm = action(vec![], "items", ActionKind::Store);
    p_zm.nargs = Nargs::ZeroOrMore;
    p_zm.default = ArgValue::Str("fallback".into());
    p_zm.choices = Some(vec!["ok1", "ok2"]);
    spec_zm.actions = vec![p_zm];
    match parse_args(&spec_zm, &[], 80) {
        ParseResult::Ok(ns) => assert_eq!(ns.str("items"), Some("fallback")),
        _ => panic!("ZeroOrMore 位置參數無輸入時應保留 default"),
    }
    match parse_args(&spec_zm, &sv(&["ok1", "bad"]), 80) {
        ParseResult::Exit(ex) => {
            assert_eq!(ex.code, 2);
            assert!(ex.stderr.contains("invalid choice: 'bad'"), "{}", ex.stderr);
        }
        _ => panic!("ZeroOrMore choices 應拒絕非法值"),
    }

    let mut spec_bt = empty_spec("prog");
    let mut head = action(vec![], "head", ActionKind::Store);
    head.nargs = Nargs::ZeroOrMore;
    let tail = action(vec![], "tail", ActionKind::Store);
    spec_bt.actions = vec![head, tail];
    match parse_args(&spec_bt, &sv(&["a", "b", "c"]), 80) {
        ParseResult::Ok(ns) => {
            assert_eq!(
                ns.get("head"),
                &ArgValue::List(vec!["a".into(), "b".into()])
            );
            assert_eq!(ns.str("tail"), Some("c"));
        }
        _ => panic!("ZeroOrMore + One 應透過回溯正確切分"),
    }

    // 6) 額外位置參數出現在選項前（parse_level 805 / 808-809）
    let mut spec_extra = empty_spec("prog");
    spec_extra.actions = vec![action(vec!["--flag"], "flag", ActionKind::StoreTrue)];
    match parse_args(&spec_extra, &sv(&["stray", "--flag"]), 80) {
        ParseResult::Exit(ex) => {
            assert_eq!(ex.code, 2);
            assert!(ex.stderr.contains("unrecognized arguments: stray"), "{}", ex.stderr);
        }
        _ => panic!("選項前的多餘位置參數應回報 unrecognized"),
    }

    // 7) SubTarget::Delegated（consume_positionals 722 + parse_args 903）
    let mut spec_del = empty_spec("prog");
    spec_del.sub = Some(SubparsersSpec {
        dest: "cmd",
        required: true,
        title: None,
        metavar: None,
        entries: vec![SubparserEntry {
            name: "legacy",
            help: Some("delegated"),
            target: SubTarget::Delegated,
        }],
    });
    assert!(matches!(
        parse_args(&spec_del, &sv(&["legacy", "--anything"]), 80),
        ParseResult::Delegated
    ));
}

#[test]
fn argparse_help_usage_and_mod_covers_wrapping_emdash_mutex_epilog_and_width() {
    // 1) help_width：正大整數（PyInt::Big）、0、負數、無效字串與終端寬度 fallback
    assert_eq!(
        help_width(Some("9999999999999999999999999999999999999999"), None),
        usize::MAX - 2
    );
    assert_eq!(help_width(Some("0"), Some(100)), 98);
    assert_eq!(help_width(Some("-5"), Some(60)), 58);
    assert_eq!(help_width(Some("not-int"), None), 78);

    // 2) display_actions 自訂 Help 動作、ZeroOrMore 選項 invocation、空白 help、em-dash 與雙連字號斷行、
    //    超長含連字號字詞切斷、epilog、無 help 子命令、多行子命令 help
    let mut custom_help = action(vec!["-?", "--custom-help"], "help", ActionKind::Help);
    custom_help.help = Some("   ".to_string()); // 空白 help 觸發 wrap_help_text 空回傳與 action_lines 補換行

    let mut multi = action(vec!["--items"], "items", ActionKind::Store);
    multi.nargs = Nargs::ZeroOrMore;
    multi.help = Some(
        "alpha--beta a-b-cd ef-g-h superlongprefix-superlongsuffix-tail".to_string(),
    );

    let mut m_a = action(vec!["-a"], "a", ActionKind::StoreTrue);
    m_a.help = Some("opt a".into());
    let mut m_b = action(vec!["-b"], "b", ActionKind::StoreTrue);
    m_b.help = Some("opt b".into());

    let mut spec = empty_spec("mytool");
    spec.description = Some("short description");
    spec.epilog = Some("epilog footer line");
    // actions 刻意把 b 放前、mutex.dests 把 a 放前，覆蓋 usage_parts 的非首成員 skip；
    // 另加一個無對應成員的空 MutexSpec 覆蓋 mutex_usage None，以及 required mutex 覆蓋 '(' token
    spec.actions = vec![custom_help, multi, m_b, m_a];
    spec.mutex = vec![
        MutexSpec {
            required: false,
            dests: vec!["nonexistent"],
        },
        MutexSpec {
            required: true,
            dests: vec!["a", "b"],
        },
    ];
    spec.sub = Some(SubparsersSpec {
        dest: "sub",
        required: false, // 覆蓋 format_usage 非 required 的 "[sub ...]"
        title: None,
        metavar: None,
        entries: vec![
            SubparserEntry {
                name: "bare",
                help: None, // 覆蓋 SubparserEntryAction::lines None
                target: SubTarget::Native(Box::new(empty_spec("mytool bare"))),
            },
            SubparserEntry {
                name: "verbose-sub",
                help: Some("first part of long help description that definitely wraps over lines"),
                target: SubTarget::Native(Box::new(empty_spec("mytool verbose-sub"))),
            },
        ],
    });

    let rendered_help = format_help(&spec, 36);
    assert!(rendered_help.contains("--custom-help"), "{rendered_help}");
    assert!(rendered_help.contains("--items [ITEMS ...]"), "{rendered_help}");
    assert!(rendered_help.contains("alpha--beta") || rendered_help.contains("alpha\n"), "{rendered_help}");
    assert!(rendered_help.contains("epilog footer line"), "{rendered_help}");
    assert!(rendered_help.contains("    bare\n"), "{rendered_help}");
    assert!(rendered_help.contains("verbose-sub"), "{rendered_help}");

    let rendered_usage = format_usage(&spec, 36);
    assert!(rendered_usage.contains("(-a | -b)"), "{rendered_usage}");
    assert!(rendered_usage.contains("[sub ...]"), "{rendered_usage}");

    // 3) wrapped_usage 邊界：
    //    - 空 usage（無選項無位置參數）單行與超寬兩路
    //    - 只有位置參數且超寬（else if !pos_parts.is_empty()）
    //    - 超長 prog 觸發 prefix_len + prog_len > width * 0.75 且 wrapped.len() > 1
    //    - 尾端帶空白的 metavar 觸發 usage_tokens 尾空白跳出
    let mut bare_spec = empty_spec("tiny");
    bare_spec.add_help = false;
    assert_eq!(format_usage(&bare_spec, 80), "usage: tiny\n\n");

    let mut wide_bare = empty_spec("verylongprogramname");
    wide_bare.add_help = false;
    assert_eq!(
        format_usage(&wide_bare, 30),
        "usage: verylongprogramname\n\n"
    );

    let mut pos_only = empty_spec("p");
    pos_only.add_help = false;
    let mut p1 = action(vec![], "first_pos", ActionKind::Store);
    p1.metavar = Some("FIRST_ARG");
    let mut p2 = action(vec![], "second_pos", ActionKind::Store);
    p2.metavar = Some("SECOND_ARG ");
    pos_only.actions = vec![p1, p2];
    let u_pos = format_usage(&pos_only, 20);
    assert!(u_pos.contains("FIRST_ARG") && u_pos.contains("SECOND_ARG"), "{u_pos}");

    let mut narrow_prog = empty_spec("very-very-long-command-name");
    narrow_prog.actions = vec![
        action(vec!["--alpha"], "alpha", ActionKind::Store),
        action(vec!["--beta"], "beta", ActionKind::Store),
        action(vec![], "target", ActionKind::Store),
    ];
    let u_narrow = format_usage(&narrow_prog, 30);
    assert!(u_narrow.contains("--alpha") && u_narrow.contains("target"), "{u_narrow}");
}

#[test]
fn lib_run_covers_invalid_tcp_port_system_migration_user_home_json_boundary_tracked_write_and_panics()
{
    // 1) SERIALWRAP_TCP_PORT 非法 → stderr 一行、exit 1（lib.rs 129-135）
    let t_port = TestEnv::posix().with_var("SERIALWRAP_TCP_PORT", "not-a-port");
    let (rc_p, out_p, err_p) = t_port.run(&["--version"]);
    assert_eq!(rc_p, 1);
    assert!(out_p.is_empty());
    assert!(
        err_p.contains("serialwrap: invalid SERIALWRAP_TCP_PORT: 'not-a-port'"),
        "{err_p}"
    );

    // 2) PlatformHome::user_home：SERIALWRAP_CONFIG_DIR=~tester/cfg（lib.rs 76-78）
    let t_uh = TestEnv::posix().with_var("SERIALWRAP_CONFIG_DIR", "~tester/cfg");
    let (rc_uh, out_uh, _) = t_uh.run(&["--version"]);
    assert_eq!(rc_uh, 0);
    assert!(out_uh.contains("serialwrap "), "{out_uh}");

    // 3) INTERNAL_SYSTEM_PROFILE_MIGRATION_ENV=1 → 直接進入 migrate_system_profiles（lib.rs 155）
    //    在 Windows 替身下會安全回報「只支援 POSIX」並結束（不碰主機 /etc/serialwrap/profiles）
    let t_mig = TestEnv::windows().with_var(INTERNAL_SYSTEM_PROFILE_MIGRATION_ENV, "1");
    let (rc_m, out_m, err_m) = t_mig.run(&[]);
    assert_eq!(rc_m, 1);
    assert!(out_m.is_empty());
    assert!(err_m.contains("只支援 POSIX"), "{err_m}");

    // 4) json_boundary_command：--socket=connect 與前置旗標 -v benches（lib.rs 248, 261）
    assert_eq!(
        json_boundary_command(&sv(&["--socket=connect"])),
        Some("connect")
    );
    assert_eq!(
        json_boundary_command(&sv(&["-v", "benches"])),
        Some("benches")
    );
    assert_eq!(json_boundary_command(&sv(&["-v", "session"])), None);

    // 5) Tracked::write 失敗 → exit 1（lib.rs 271-277）
    struct FailOnWrite;
    impl Write for FailOnWrite {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "broken"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let rc_tw = run_process_with(
        &|out, _err| {
            let _ = out.write(b"hello");
            0
        },
        Box::new(FailOnWrite),
        Box::new(Vec::<u8>::new()),
    );
    assert_eq!(rc_tw, 1);

    // 6) panic_message 三條分支：&str、String、非字串 payload（lib.rs 299-303）
    struct SharedBuf(Arc<std::sync::Mutex<Vec<u8>>>);
    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    for (kind, expected) in [
        (0u8, "serialwrap: internal error: boom-str\n"),
        (1u8, "serialwrap: internal error: boom-string-42\n"),
        (2u8, "serialwrap: internal error: unknown panic\n"),
    ] {
        let err_buf = Arc::new(std::sync::Mutex::new(Vec::new()));
        let rc_pan = run_process_with(
            &|_out, _err| match kind {
                0 => panic!("boom-str"),
                1 => panic!("boom-string-{}", 42),
                _ => std::panic::panic_any(999u32),
            },
            Box::new(Vec::<u8>::new()),
            Box::new(SharedBuf(Arc::clone(&err_buf))),
        );
        assert_eq!(rc_pan, 1);
        let text = String::from_utf8(err_buf.lock().unwrap().clone()).unwrap();
        assert_eq!(text, expected);
    }

    // 7) 直接呼叫 sw_cli::run 驗一般成功路徑
    let t_direct = TestEnv::posix();
    let plat = t_direct.platform();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let rc_d = run(
        vec![OsString::from("serialwrap"), OsString::from("--version")],
        &plat,
        &mut out,
        &mut err,
    );
    assert_eq!(rc_d, 0);
    assert!(String::from_utf8_lossy(&out).contains("serialwrap "));
}

#[test]
fn cli_trace_client_state_migrate_argv_ctx_and_tree_digest_edge_cases() {
    // 1) cli_trace.rs：format_trace_line（ok=false 缺 error_code 與非字串 error_code）、
    //    describe_target（unknown）、tilde_home（空根目錄 "/"、等於 home）、quoted（\" \\ \n \r \t \x01）
    let resp_none = PyDict::from_pairs(vec![("ok".into(), PyValue::Bool(false))]);
    let line_none = format_trace_line(
        "tcp://127.0.0.1:48700",
        "flag",
        "daemon.ping",
        1.0,
        &resp_none,
        &TraceMeta::default(),
    );
    assert!(line_none.contains("\"error_code\":null"), "{line_none}");

    let resp_int = PyDict::from_pairs(vec![
        ("ok".into(), PyValue::Bool(false)),
        ("error_code".into(), PyValue::Int(PyInt::Small(503))),
    ]);
    let line_int = format_trace_line(
        "tcp://127.0.0.1:48700",
        "flag",
        "daemon.ping",
        1.0,
        &resp_int,
        &TraceMeta::default(),
    );
    assert!(line_int.contains("\"error_code\":\"503\""), "{line_int}");

    let conn_unknown = describe_connect_failure(
        "bad://host\"\\\n\r\t\x01",
        "src\"\\\n\r\t\x7f",
        Some("/"),
        Some(111),
        Some("ECONNREFUSED"),
    );
    assert!(conn_unknown.contains("transport=unknown"), "{conn_unknown}");
    assert!(
        conn_unknown.contains("\\\"\\\\\\n\\r\\t\\x01"),
        "{conn_unknown}"
    );
    assert!(conn_unknown.contains("\\x7f"), "{conn_unknown}");

    let conn_root_home =
        describe_connect_failure("unix:///tmp/demo.sock", "default", Some("/"), None, None);
    assert!(
        conn_root_home.contains("endpoint=\"/tmp/demo.sock\""),
        "{conn_root_home}"
    );
    let post_exact_home = describe_post_send_failure(
        "recv",
        "unix:///opt/home",
        "default",
        Some("/opt/home"),
        None,
        None,
    );
    assert!(
        post_exact_home.contains("endpoint=\"~\""),
        "{post_exact_home}"
    );

    // 2) client.rs：sock_timeout(0.0) 與 attempt_limit（i64::MAX、Big("000")、Big 超大整數）
    assert_eq!(sock_timeout(0.0).unwrap(), SockTimeout::NonBlocking);

    let empty_params = PyValue::Dict(PyDict::new());
    // Small(i64::MAX) → 容許重試，第 2 次成功
    let t_c1 = TestEnv::posix();
    let ep1 = t_c1.default_socket();
    let t_c1 = t_c1.with_rpc_refused_then_ok(&ep1, "health.ping", r#"{"ok":true}"#);
    let out_max = t_c1
        .with_cli_ctx(|ctx| {
            call(
                ctx,
                &ep1,
                "health.ping",
                &empty_params,
                1.0,
                &PyInt::Small(i128::from(i64::MAX)),
            )
        })
        .expect("i64::MAX retries 應重試並成功");
    assert_eq!(out_max.resp.get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(out_max.meta.retry_count, 1);

    // Big("000") → digits.is_empty() → attempt_limit=1，第 1 次 refused 不重試直接回錯回應
    let t_c2 = TestEnv::posix();
    let ep2 = t_c2.default_socket();
    let t_c2 = t_c2.with_rpc_refused_then_ok(&ep2, "health.ping", r#"{"ok":true}"#);
    let out_zero = t_c2
        .with_cli_ctx(|ctx| {
            call(
                ctx,
                &ep2,
                "health.ping",
                &empty_params,
                1.0,
                &PyInt::Big("000".to_string()),
            )
        })
        .expect("Big(\"000\") 應回報連線失敗回應而非崩潰");
    assert_eq!(out_zero.resp.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(out_zero.meta.retry_count, 0);

    // Big 超出 i64 → 飽和為 i64::MAX，第 2 次成功
    let t_c3 = TestEnv::posix();
    let ep3 = t_c3.default_socket();
    let t_c3 = t_c3.with_rpc_refused_then_ok(&ep3, "health.ping", r#"{"ok":true}"#);
    let out_big = t_c3
        .with_cli_ctx(|ctx| {
            call(
                ctx,
                &ep3,
                "health.ping",
                &empty_params,
                1.0,
                &PyInt::Big("999999999999999999999999999999999999".to_string()),
            )
        })
        .expect("超大 Big retries 應重試並成功");
    assert_eq!(out_big.resp.get("ok"), Some(&PyValue::Bool(true)));
    assert_eq!(out_big.meta.retry_count, 1);

    // 3) state_migrate.rs：不存在、已存在、mkdirs 失敗、成功遷移
    let t_sm = TestEnv::posix().with_fs_fault_mkdirs_suffix("blocked");
    let sm_plat = t_sm.platform();
    let leg = t_sm.home().join("legacy/state.json");
    let dst_ok = t_sm.home().join("new_dir/state.json");
    let dst_blk = t_sm.home().join("blocked/state.json");
    assert!(!migrate_legacy_state(sm_plat.fs.as_ref(), &leg, &dst_ok));
    t_sm.write_file(&leg, br#"{"v":1}"#);
    assert!(!migrate_legacy_state(sm_plat.fs.as_ref(), &leg, &dst_blk));
    assert!(migrate_legacy_state(sm_plat.fs.as_ref(), &leg, &dst_ok));
    assert_eq!(sm_plat.fs.read(&dst_ok).unwrap(), br#"{"v":1}"#);
    assert!(!migrate_legacy_state(sm_plat.fs.as_ref(), &leg, &dst_ok));

    // 4) argv.rs：decode 遇到 ESCAPE_MARK 但後方不是代理偏移字元（line 42）
    let decoded = argv::decode("\0abc");
    assert_eq!(decoded.to_string_lossy(), "\0abc");

    // 5) ctx.rs：stdout_writer(true) 與 stdout_writer(false)
    let mut w_tty = stdout_writer(true);
    assert!(w_tty.flush().is_ok());
    let mut w_pipe = stdout_writer(false);
    assert!(w_pipe.flush().is_ok());

    // 6) tree_digest.rs：
    //    (a) symlink 目錄在 exclude_python_cache=false（verify_sha256_sums）回報錯誤並經遞迴層傳回（113-114, 124）
    //    (b) symlink 目錄在 exclude_python_cache=true（pairing_item）被略過（113-114）
    //    (c) PalError.py_message 為空時退回 strerror（pal_message 150）
    #[cfg(all(test, unix))]
    {
        let t_sym = TestEnv::posix().with_current("0.5.2", None);
        let sym_plat = t_sym.platform();
        let ver_dir = t_sym.install_root().join("versions/0.5.2");
        let manifest_raw = std::fs::read_to_string(ver_dir.join("release-manifest.json")).unwrap();
        let manifest = parse_manifest(&manifest_raw).unwrap();
        let real_sub = t_sym.home().join("external-sub");
        t_sym.write_file(&real_sub.join("x.txt"), b"x");

        // (b) 先在 py/sw_core 放目錄 symlink，驗 pairing_item（NativeTreeSource + exclude_python_cache=true）略過並通過
        let sw_core_dir = ver_dir.join("py/sw_core");
        {
            assert!(sw_core_dir.is_dir());
            assert_eq!(sym_plat
                .fs
                .symlink_or_copy_dir(&sw_core_dir.join("linked_dir"), &real_sub).unwrap(), sw_pal::fs_ops::LinkKind::Symlink);
            let item = sw_cli::pairing::pairing_item(&manifest, &ver_dir, "0.5.2", Some("0.5.2"));
            assert_eq!(item.get("ok"), Some(&PyValue::Bool(true)), "{item:?}");
            let _ = sym_plat.fs.remove_tree(&sw_core_dir.join("linked_dir"));
        }

        // (a) 在 bundle 子目錄 bin/sub 內放目錄 symlink（觸發 collect_into 遞迴錯誤傳播 line 124 與拒絕）
        let nested_dir = ver_dir.join("bin/sub");
        sym_plat.fs.mkdirs(&nested_dir).unwrap();
        let link_kind = sym_plat
            .fs
            .symlink_or_copy_dir(&nested_dir.join("loop_dir"), &real_sub)
            .unwrap();
        assert_eq!(link_kind, sw_pal::fs_ops::LinkKind::Symlink);
        {
            let chk = t_sym.with_cli_ctx(|ctx| {
                sw_cli::install_layout::verify_bundle(ctx, &ver_dir, &manifest)
            });
            assert!(chk.is_err(), "bundle 內含 symlink 目錄應驗失敗");
            let msg = format!("{:?}", chk.unwrap_err());
            assert!(msg.contains("symlink"), "{msg}");
        }

    }

    // (c) pal_message：py_message 為空字串時退回 strerror（tree_digest.rs:150）
    struct EmptyPyMsgFs {
        inner: Arc<dyn FsOps>,
        fail_dir: std::path::PathBuf,
    }
    impl FsRead for EmptyPyMsgFs {
        fn read(&self, path: &Path) -> PalResult<Vec<u8>> {
            self.inner.read(path)
        }
        fn exists(&self, path: &Path) -> bool {
            self.inner.exists(path)
        }
        fn is_dir(&self, path: &Path) -> bool {
            self.inner.is_dir(path)
        }
        fn is_file(&self, path: &Path) -> bool {
            self.inner.is_file(path)
        }
        fn list_dir(&self, path: &Path) -> PalResult<Vec<String>> {
            if path == self.fail_dir {
                return Err(PalError {
                    kind: PalErrorKind::Io,
                    os_code: None,
                    winerror: None,
                    strerror: "empty_py_msg_sentinel".to_string(),
                    py_message: String::new(),
                });
            }
            self.inner.list_dir(path)
        }
    }
    impl FsOps for EmptyPyMsgFs {
        fn read_link(&self, p: &Path) -> PalResult<Option<std::path::PathBuf>> {
            self.inner.read_link(p)
        }
    }
    let t_pm_base = TestEnv::posix().with_current("0.5.2", None);
    let ver_pm = t_pm_base.install_root().join("versions/0.5.2");
    let manifest_pm =
        parse_manifest(&std::fs::read_to_string(ver_pm.join("release-manifest.json")).unwrap())
            .unwrap();
    let fail_bin = ver_pm.join("bin");
    let t_pm = t_pm_base.with_fs_wrapper(|inner| {
        Arc::new(EmptyPyMsgFs {
            inner,
            fail_dir: fail_bin.clone(),
        })
    });
    let err_pm = t_pm
        .with_cli_ctx(|ctx| sw_cli::install_layout::verify_bundle(ctx, &ver_pm, &manifest_pm))
        .expect_err("list_dir 失敗時 verify_bundle 應回錯");
    let msg_pm = format!("{err_pm:?}");
    assert!(msg_pm.contains("empty_py_msg_sentinel"), "{msg_pm}");
}
