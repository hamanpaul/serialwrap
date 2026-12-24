//! regex 引擎標記（v053 裁決「執行檔瘦身」R2／R3）。
//!
//! daemon 的大量輸出比對走 lazy DFA（只留 PikeVM 時大量輸出的 CPU 為 1.6～2.1 倍），並保留 PikeVM 作後備：
//! lazy DFA 放棄或反覆清快取時，`regex-automata` 的 meta 引擎自動退回 PikeVM，結果相同。CLI 不做大量比對，只留 PikeVM。
//! 引擎由 `regex-lazy-dfa`、`regex-perf` 兩個 Cargo 特徵選擇（只在 `Cargo.toml` 轉送給 `fancy-regex`，Rust 原始碼不依特徵分支：
//! 平台 cfg 邊界 `scripts/rust/check_cfg_boundary.py` 只放行 `test`／`test-fakes`）；cargo 會合併同一次建置的特徵，
//! 所以兩支執行檔必須分開建置。R6 停損（任一 R5 列超過 1.1 倍）的第一步是 daemon 加回字面前置過濾（`regex-perf`）：
//! 它不新增比對引擎，只在比對前用 memchr／Aho-Corasick 略過不可能命中的位置。
//!
//! 標記不由特徵推導，而是各執行檔宣告自己的角色：daemon 的 `main` 引用 [`daemon_marker`]、CLI 的 `main` 引用 [`cli_marker`]。
//! 宣告是否屬實由建包時的 `scripts/rust/check_regex_engine.py` 核對：它從建出的執行檔位元組讀回標記，並檢查執行檔裡是否真的
//! 帶有（或不帶有）對應的引擎程式碼，標記與程式碼不符就中止。兩個常數與核對器的 `EXPECTED` 由
//! `tests/test_regex_engine_split_build.py` 比對，不得漂移。

/// daemon 的標記：lazy DFA、字面前置過濾與 PikeVM 後備。格式固定為 `SW-REGEX-ENGINE=<引擎>;`（改格式須同步 `check_regex_engine.py`）。
pub const DAEMON_MARKER: &str = "SW-REGEX-ENGINE=lazy-dfa+perf+pikevm;";

/// CLI 的標記：只留 PikeVM。
pub const CLI_MARKER: &str = "SW-REGEX-ENGINE=pikevm;";

/// 回傳 [`DAEMON_MARKER`]，並以 `black_box` 阻止編譯器與連結器把它視為未使用（剝除符號後仍留在執行檔裡）。
pub fn daemon_marker() -> &'static str {
    std::hint::black_box(DAEMON_MARKER)
}

/// 回傳 [`CLI_MARKER`]，用途同 [`daemon_marker`]。
pub fn cli_marker() -> &'static str {
    std::hint::black_box(CLI_MARKER)
}
