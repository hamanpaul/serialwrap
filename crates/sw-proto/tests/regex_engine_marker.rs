//! regex 引擎的內嵌標記與特徵接線（v053 裁決「執行檔瘦身」R2／R3）。
//!
//! daemon 開 `regex-lazy-dfa`、CLI 不開；建包時 `scripts/rust/check_regex_engine.py` 讀執行檔裡的標記核對。
//! 這個測試在兩種特徵組合下各跑一次（`cargo test -p sw-proto`、`cargo test -p sw-proto --features regex-lazy-dfa`），
//! 標記必須跟著特徵走，且 lazy DFA 的程式碼真的只在開特徵時存在。

use sw_proto::regex_engine;

#[test]
fn marker_names_the_engine_selected_by_the_feature() {
    if cfg!(feature = "regex-lazy-dfa") {
        assert_eq!(regex_engine::ENGINE, "lazy-dfa+pikevm");
        assert_eq!(regex_engine::MARKER, "SW-REGEX-ENGINE=lazy-dfa+pikevm;");
    } else {
        assert_eq!(regex_engine::ENGINE, "pikevm");
        assert_eq!(regex_engine::MARKER, "SW-REGEX-ENGINE=pikevm;");
    }
}

#[test]
fn marker_text_is_what_the_build_checker_scans_for() {
    let marker = regex_engine::marker();
    assert!(marker.starts_with("SW-REGEX-ENGINE=") && marker.ends_with(';'));
    assert_eq!(marker, regex_engine::MARKER);
    assert!(marker.is_ascii() && !marker.contains(char::is_whitespace));
}

/// 開特徵時 regex-automata 的 `hybrid` 模組必須存在：特徵接線若斷了，這裡編譯不過。
#[cfg(feature = "regex-lazy-dfa")]
#[test]
fn lazy_dfa_feature_enables_the_hybrid_engine() {
    let config = regex_automata::hybrid::dfa::Config::new();
    let _ = config.get_cache_capacity();
}
