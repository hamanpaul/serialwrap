//! 配對入口在建置端取得實際產物路徑；只有 WSL staging 由 runner 明確給路徑，不需要 Cargo 或 workspace。
use std::{ffi::OsString, path::PathBuf, sync::OnceLock};
use sw_pal::BackendKind;
#[path = "../common/mod.rs"]
mod common;
static CLI: OnceLock<PathBuf> = OnceLock::new();
/// 已備妥的（CLI, helper）配對；`None` 表示要由 Cargo 建置。平台只決定副檔名，不決定來源：
/// 原生 Windows CI 直接跑 `cargo test`，沒有 staging。給了路徑卻缺檔由呼叫端判為失敗，不改走 Cargo。
pub fn staged(native: BackendKind, configured: Option<OsString>) -> Option<(PathBuf, PathBuf)> {
    let dir = PathBuf::from(configured?);
    let suffix = if native == BackendKind::Win { ".exe" } else { "" };
    Some((dir.join(format!("serialwrap{suffix}")), dir.join(format!("serialwrap-share-client{suffix}"))))
}
/// 目前行程實際採用的配對；環境變數只由 `win-runner.sh` 設定。
pub fn staged_here() -> Option<(PathBuf, PathBuf)> {
    staged(sw_pal::native().caps.native_backend, std::env::var_os("SW_TEST_SHARE_PAIR_DIR"))
}
pub fn cli() -> &'static PathBuf {
    CLI.get_or_init(|| {
        let (cli, helper) = if let Some(pair) = staged_here() { pair } else {
            use std::process::Command;
            let test = std::env::current_exe().unwrap();
            let profile = test.parent().unwrap().parent().unwrap();
            // Cargo test 的外層 target 鎖可能仍在；使用獨立目錄，明確 target 也不會撞鎖。
            let target = profile.parent().unwrap().join("share-e2e-r2");
            let workspace = common::data_root();
            let mut build = Command::new(env!("CARGO"));
            build.current_dir(workspace)
                .args(["build", "--locked", "-p", "sw-cli", "-p", "sw-share", "--bins", "--message-format=json", "--target-dir"])
                .arg(&target);
            if cfg!(feature = "test-fakes") { build.args(["--features", "test-fakes"]); }
            let output = build.output().unwrap();
            assert!(output.status.success(), "跨執行檔測試建置失敗：{}", String::from_utf8_lossy(&output.stderr));
            use sw_proto::pyjson::{loads, PyValue};
            let artifacts: Vec<PyValue> = String::from_utf8(output.stdout).unwrap().lines()
                .filter_map(|line| loads(line).ok()).collect();
            let executable = |name: &str| artifacts.iter().find(|v|
                v.get("reason").and_then(PyValue::as_str) == Some("compiler-artifact")
                    && v.get("target").and_then(|t| t.get("name")).and_then(PyValue::as_str) == Some(name)
                    && v.get("target").and_then(|t| t.get("kind")).and_then(PyValue::as_array)
                        .is_some_and(|k| k.iter().any(|v| v.as_str() == Some("bin")))
                    && v.get("executable").and_then(PyValue::as_str).is_some()
            ).and_then(|v| v.get("executable")).and_then(PyValue::as_str).map(PathBuf::from)
                .unwrap_or_else(|| panic!("Cargo 未回報配對入口：{name}"));
            (executable("serialwrap"), executable("serialwrap-share-client"))
        };
        assert!(cli.is_file() && helper.is_file(), "缺少已建置的 CLI／helper 配對入口");
        assert_eq!(cli.parent(), helper.parent(), "配對入口必須在同一目錄");
        cli
    })
}
