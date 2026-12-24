//! regex 引擎標記的格式（v053 裁決「執行檔瘦身」R2／R3）。
//!
//! 標記由兩支執行檔各自宣告（見 `sw_proto::regex_engine`），建包時 `scripts/rust/check_regex_engine.py` 讀執行檔裡的標記，
//! 並核對執行檔真的帶有（或不帶有）對應的引擎程式碼。這裡只確認格式是核對器掃得到的樣子，
//! 以及兩支執行檔的標記互不相同（daemon 與 CLI 不會被誤用同一個）。引擎本身的行為見 `regex_engine_fallback.rs`。

use sw_proto::regex_engine;

#[test]
fn markers_have_the_format_the_build_checker_scans_for() {
    for marker in [regex_engine::DAEMON_MARKER, regex_engine::CLI_MARKER] {
        assert!(marker.starts_with("SW-REGEX-ENGINE=") && marker.ends_with(';'), "{marker}");
        assert!(marker.is_ascii() && !marker.contains(char::is_whitespace), "{marker}");
    }
}

#[test]
fn daemon_and_cli_declare_different_engines() {
    assert_ne!(regex_engine::DAEMON_MARKER, regex_engine::CLI_MARKER);
    assert_eq!(regex_engine::daemon_marker(), regex_engine::DAEMON_MARKER);
    assert_eq!(regex_engine::cli_marker(), regex_engine::CLI_MARKER);
    assert!(regex_engine::DAEMON_MARKER.contains("lazy-dfa"));
    assert!(!regex_engine::CLI_MARKER.contains("dfa"));
}
