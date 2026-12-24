//! regex 引擎的內嵌標記與特徵接線（v053 裁決「執行檔瘦身」R2／R3）。
//!
//! daemon 開 `regex-lazy-dfa` 與 `regex-perf`（R6 停損第一步：字面前置過濾）、CLI 都不開；建包時 `scripts/rust/check_regex_engine.py` 讀執行檔裡的標記核對。
//! 這個測試在不同特徵組合下各跑一次（`cargo test -p sw-proto`、
//! `cargo test -p sw-proto --features regex-lazy-dfa,regex-perf`），標記必須跟著特徵走，
//! 且 lazy DFA 的程式碼真的只在開特徵時存在。

use sw_proto::regex_engine;

#[test]
fn marker_names_the_engine_selected_by_the_features() {
    let (engine, marker) = match (
        cfg!(feature = "regex-lazy-dfa"),
        cfg!(feature = "regex-perf"),
    ) {
        (true, true) => ("lazy-dfa+perf+pikevm", "SW-REGEX-ENGINE=lazy-dfa+perf+pikevm;"),
        (true, false) => ("lazy-dfa+pikevm", "SW-REGEX-ENGINE=lazy-dfa+pikevm;"),
        (false, true) => ("perf+pikevm", "SW-REGEX-ENGINE=perf+pikevm;"),
        (false, false) => ("pikevm", "SW-REGEX-ENGINE=pikevm;"),
    };
    assert_eq!(regex_engine::ENGINE, engine);
    assert_eq!(regex_engine::MARKER, marker);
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

/// 開 `regex-perf` 時 regex-automata 的字面前置過濾（aho-corasick／memchr）必須接上；不開時 CLI 的相依圖沒有它們
/// （`tests/test_regex_engine_cargo_tree.py` 以 `cargo tree` 核對）。這裡只確認特徵接線在編譯期成立。
#[cfg(feature = "regex-perf")]
#[test]
fn perf_feature_enables_the_literal_prefilter() {
    let prefilter = regex_automata::util::prefilter::Prefilter::new(
        regex_automata::MatchKind::LeftmostFirst,
        &["abc"],
    );
    assert!(prefilter.is_some(), "regex-perf 開啟時應建得出字面前置過濾");
}
