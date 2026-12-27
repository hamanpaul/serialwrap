//! 跨執行檔測試明確建置本提交的兩個入口，不依賴其他 crate 的測試順序。
use std::{path::PathBuf, process::Command, sync::OnceLock};
static CLI: OnceLock<PathBuf> = OnceLock::new();
#[allow(dead_code)]
pub fn prepared() -> bool { CLI.get().is_some() }
pub fn cli() -> &'static PathBuf {
    CLI.get_or_init(|| {
        let test = std::env::current_exe().unwrap();
        let profile = test.parent().unwrap().parent().unwrap();
        // Cargo test 的外層 target 鎖可能仍在；用本 target 下的隔離建置目錄。
        let target = profile.parent().unwrap().join("share-e2e");
        let workspace = std::env::current_dir().unwrap();
        let mut build = Command::new(env!("CARGO"));
        build.current_dir(workspace)
            .args(["build", "--locked", "-p", "sw-cli", "-p", "sw-share", "--bins", "--target-dir"])
            .arg(&target);
        if cfg!(feature = "test-fakes") { build.args(["--features", "test-fakes"]); }
        let output = build.output().unwrap();
        assert!(output.status.success(), "跨執行檔測試建置失敗：{}", String::from_utf8_lossy(&output.stderr));
        let cli = target.join("debug").join(format!("serialwrap{}", std::env::consts::EXE_SUFFIX));
        let helper = target.join("debug").join(format!("serialwrap-share-client{}", std::env::consts::EXE_SUFFIX));
        assert!(cli.is_file() && helper.is_file());
        cli
    })
}
