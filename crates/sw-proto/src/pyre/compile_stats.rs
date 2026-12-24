//! 計畫 C2（裁決 v053「正規表示式只編譯一次」）：編譯入口的次數統計，只在測試建置（`test` 或 `test-fakes`）存在。
//!
//! 鍵為（入口, pattern 原文）。統計是行程全域：編譯可能發生在 RPC、actor、op runner 與深層巢狀樣式的 parser
//! 執行緒上，thread-local 量不到。同一個測試 binary 內的測試若要比對增量，須自行依序執行。

use std::collections::BTreeMap;
use std::sync::Mutex;

/// [`super::compile`]。
pub const COMPILE: &str = "compile";
/// [`super::compile_capturing`]。
pub const CAPTURING: &str = "compile_capturing";
/// [`super::compile_open_ended`]。
pub const OPEN_ENDED: &str = "compile_open_ended";
/// [`super::PyRegex::line_matcher`]（重新解析並建 NFA）。
pub const LINE_MATCHER: &str = "line_matcher";

/// 各（入口, pattern）的累計編譯次數。
pub type CompileCounts = BTreeMap<(&'static str, String), u64>;

static COUNTS: Mutex<CompileCounts> = Mutex::new(BTreeMap::new());

pub(super) fn record(entry: &'static str, pattern: &str) {
    let mut counts = COUNTS.lock().unwrap_or_else(|error| error.into_inner());
    *counts.entry((entry, pattern.to_string())).or_insert(0) += 1;
}

/// 目前的累計值。
pub fn snapshot() -> CompileCounts {
    COUNTS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

/// `after` 相對 `before` 增加的項目；只列增量不為 0 者。
pub fn delta(before: &CompileCounts, after: &CompileCounts) -> CompileCounts {
    after
        .iter()
        .filter_map(|(key, count)| {
            let grown = count.saturating_sub(before.get(key).copied().unwrap_or(0));
            (grown > 0).then(|| (key.clone(), grown))
        })
        .collect()
}

/// 自 `before` 起增加的項目（[`delta`] 對目前累計值）。
pub fn since(before: &CompileCounts) -> CompileCounts {
    delta(before, &snapshot())
}

#[cfg(test)]
mod tests {
    use super::super::{compile, PyFlags};
    use super::*;

    /// `PyRegex::line_matcher` 的 NFA 隨 regex 建一次；同一個 regex 的後續取用只複製未推進的狀態，不重新解析。
    #[test]
    fn line_matcher_is_built_once_per_regex() {
        let regex = compile("c2-line-matcher.*[$#] $", PyFlags(0)).expect("測試 regex");
        let before = snapshot();
        for _ in 0..4 {
            let mut matcher = regex.line_matcher().expect("支援可延續比對");
            assert!(matcher.extend("c2-line-matcher root# ").at_end);
        }
        let built: u64 = since(&before)
            .iter()
            .filter(|((entry, pattern), _)| *entry == LINE_MATCHER && pattern.starts_with("c2-line-matcher"))
            .map(|(_, n)| *n)
            .sum();
        assert_eq!(built, 1);
    }
}
