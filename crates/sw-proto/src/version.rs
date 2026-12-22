//! 版本資訊（P3-T7）。
//!
//! CLI 與 daemon 的對外版本都取自本模組。預設為倉庫根目錄的 `VERSION` 檔（編譯期內嵌），與 `pyproject.toml` 的
//! dynamic version 同源；打包腳本可在編譯時以 `SW_BUNDLE_VERSION` 指定 bundle 版本。

/// 目前版本號。編譯時的 `SW_BUNDLE_VERSION` 去除首尾空白後非空就採用，否則為 `VERSION` 的內容。
///
/// cargo 會追蹤 `option_env!` 讀取的變數，值改變或移除時重新編譯本 crate 與相依它的 crate。
pub const VERSION: &str = resolve(option_env!("SW_BUNDLE_VERSION"), include_str!("../../../VERSION"));

const fn resolve(bundle: Option<&'static str>, repo: &'static str) -> &'static str {
    if let Some(bundle) = bundle {
        let bundle = bundle.trim_ascii();
        if !bundle.is_empty() {
            return bundle;
        }
    }
    repo.trim_ascii()
}

/// 目前版本號，同 [`VERSION`]。
pub fn version() -> &'static str {
    VERSION
}

/// `serialwrap <version>`（與 Python `--version` 首行相同）。
pub fn version_line() -> String {
    format!("serialwrap {}", version())
}
