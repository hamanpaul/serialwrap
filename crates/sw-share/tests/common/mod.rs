//! 測試資料根：Windows 使用 staging，WSL 建置端使用本 worktree。
use std::path::PathBuf;
pub fn data_root() -> PathBuf {
    std::env::var_os("SW_TEST_DATA_DIR").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
}
