//! regex 引擎標記（v053 裁決「執行檔瘦身」R2／R3）。
//!
//! daemon 的大量輸出比對走 lazy DFA（只留 PikeVM 時大量輸出的 CPU 為 1.6～2.1 倍），並保留 PikeVM 作後備：
//! lazy DFA 放棄或反覆清快取時，`regex-automata` 的 meta 引擎自動退回 PikeVM，結果相同。CLI 不做大量比對，只留 PikeVM。
//! 兩者由 `regex-lazy-dfa` 特徵選擇；cargo 會合併同一次建置的特徵，所以兩支執行檔必須分開建置。
//! R6 停損（任一 R5 列超過 1.1 倍）的第一步是 daemon 加回字面前置過濾（`regex-perf`）：它不新增比對引擎，
//! 只在比對前用 memchr／Aho-Corasick 略過不可能命中的位置。
//!
//! 標記 [`MARKER`] 在建包時由 `scripts/rust/check_regex_engine.py` 從執行檔位元組讀回，核對 daemon 為
//! `lazy-dfa+perf+pikevm`、CLI 為 `pikevm`；兩支 `main` 以 [`marker`] 引用它，確保剝除符號與連結器回收後仍留在執行檔裡。

/// 本次建置的 regex 引擎：`regex-lazy-dfa` 與 `regex-perf`（字面前置過濾）兩個特徵的四種組合。
pub const ENGINE: &str = match (
    cfg!(feature = "regex-lazy-dfa"),
    cfg!(feature = "regex-perf"),
) {
    (true, true) => "lazy-dfa+perf+pikevm",
    (true, false) => "lazy-dfa+pikevm",
    (false, true) => "perf+pikevm",
    (false, false) => "pikevm",
};

/// 內嵌於執行檔的標記，格式固定為 `SW-REGEX-ENGINE=<引擎>;`（改格式須同步 `check_regex_engine.py`）。
pub const MARKER: &str = match (
    cfg!(feature = "regex-lazy-dfa"),
    cfg!(feature = "regex-perf"),
) {
    (true, true) => "SW-REGEX-ENGINE=lazy-dfa+perf+pikevm;",
    (true, false) => "SW-REGEX-ENGINE=lazy-dfa+pikevm;",
    (false, true) => "SW-REGEX-ENGINE=perf+pikevm;",
    (false, false) => "SW-REGEX-ENGINE=pikevm;",
};

/// 回傳 [`MARKER`]，並以 `black_box` 阻止編譯器與連結器把它視為未使用。
pub fn marker() -> &'static str {
    std::hint::black_box(MARKER)
}
