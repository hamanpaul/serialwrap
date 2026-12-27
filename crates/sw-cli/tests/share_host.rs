//! issue 414 W5：主 CLI 的 `share` 只轉交隨附 helper（安裝後的位置見 `share_client` 的單元測試）；非 Windows 回明確的不支援錯誤。
use std::{
    ffi::OsString,
    sync::{Arc, Mutex},
};
use sw_pal::{BackendKind, PalError, PalErrorKind, ProcessCtl};

#[derive(Default)]
struct Recorder(Mutex<Vec<(Vec<OsString>, usize)>>);
impl ProcessCtl for Recorder {
    fn exec_or_wait(&self, argv: &[OsString], env_add: &[(String, String)]) -> PalError {
        self.0.lock().unwrap().push((argv.to_vec(), env_add.len()));
        PalError::plain(PalErrorKind::NotFound, "替身不執行")
    }
}
/// 回傳（結束碼、stdout、stderr、實際啟動的行程）。
fn run(backend: BackendKind, args: &[&str]) -> (i32, String, String, Vec<(Vec<OsString>, usize)>) {
    let recorder = Arc::new(Recorder::default());
    let mut platform = sw_pal::native_client();
    platform.caps.native_backend = backend;
    platform.process = recorder.clone();
    let argv = std::iter::once("serialwrap").chain(args.iter().copied()).map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = sw_cli::run(argv, &platform, &mut out, &mut err);
    let calls = recorder.0.lock().unwrap().clone();
    (code, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap(), calls)
}

#[test]
fn share_is_rejected_clearly_where_it_is_not_supported() {
    for args in [&["share"][..], &["share", "COM5"], &["share", "COM5", "--json"], &["share", "stop"], &["share", "status"], &["share", "--help"]] {
        let (code, out, err, calls) = run(BackendKind::Posix, args);
        assert_eq!(code, 1, "{args:?}");
        assert!(out.contains("\"error_code\":\"SHARE_UNSUPPORTED\"") && out.contains("\"ok\":false"), "{out}");
        assert!(out.contains("Windows"), "{out}");
        assert_eq!(out.lines().count(), 1, "{out}");
        assert!(err.contains("SHARE_UNSUPPORTED"), "{err}");
        assert!(calls.is_empty(), "不支援時不得啟動任何行程");
    }
}
#[test]
fn share_hands_over_to_the_sibling_helper_without_interpreting_arguments() {
    let (code, out, _, calls) = run(BackendKind::Win, &["share", "COM5", "--profile", "op3-template", "--json"]);
    assert_eq!(calls.len(), 1);
    let (argv, env) = &calls[0];
    let expected = std::env::current_exe().unwrap().with_file_name("serialwrap-share.exe");
    assert_eq!(argv[0], expected.as_os_str(), "只用隨附 helper，不查 PATH");
    assert_eq!(argv[1..], ["share", "COM5", "--profile", "op3-template", "--json"].map(OsString::from));
    assert_eq!(*env, 0, "不得以環境變數傳遞任何內容");
    // 不帶 COM 時 helper 仍要收到 `share`，否則會被當成沒有參數的私有 pipe 模式。
    let (_, _, _, calls) = run(BackendKind::Win, &["share"]);
    assert_eq!(calls[0].0[1..], ["share"].map(OsString::from));
    // helper 不存在時也要有明確錯誤。
    assert_eq!(code, 1);
    assert!(out.contains("SHARE_UNSUPPORTED"), "{out}");
}
#[test]
fn other_commands_named_like_share_keep_their_parser_result() {
    let baseline = run(BackendKind::Posix, &["sharex"]);
    assert_eq!(baseline.0, 2);
    assert!(baseline.2.contains("invalid choice"), "{}", baseline.2);
    let (code, _, err, calls) = run(BackendKind::Win, &["--socket", "tcp://127.0.0.1:9", "share"]);
    assert_eq!(code, 2, "只辨識第一個參數，全域選項之後維持原本的解析結果");
    assert!(err.contains("invalid choice"), "{err}");
    assert!(calls.is_empty());
}
