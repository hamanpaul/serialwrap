//! 計畫 C2（裁決 v053「正規表示式只編譯一次」）：編譯一次、clone 共用編譯結果的 pattern。
//!
//! 編譯結果（含錯誤）在第一次取用時產生並留存；之後的取用與所有 clone 都共用同一份，不再重新編譯。
//! 比對結果、錯誤分類與 completion regex 的判定順序與直接呼叫 [`super::compile`] 相同。

use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, OnceLock};

use super::{
    compile, compile_open_ended, completion_check_compiled, completion_length_ok, CompileError,
    CompletionCheck, PyFlags, PyRegex,
};

/// 共用編譯結果的 pattern（旗標固定為 `PyFlags(0)`，與 profile 樣式、completion regex 的既有編譯相同）。
#[derive(Clone)]
pub struct SharedRegex(Arc<Inner>);

struct Inner {
    pattern: String,
    compiled: OnceLock<Result<Arc<PyRegex>, CompileError>>,
    /// [`compile_open_ended`] 的結果（`.ok().flatten()`）。
    open_ended: OnceLock<Option<PyRegex>>,
}

impl SharedRegex {
    /// 尚未編譯；第一次取用時編譯。
    pub fn new(pattern: impl Into<String>) -> SharedRegex {
        SharedRegex(Arc::new(Inner {
            pattern: pattern.into(),
            compiled: OnceLock::new(),
            open_ended: OnceLock::new(),
        }))
    }

    /// 立即編譯（建立時編好）。
    pub fn compiled_now(pattern: impl Into<String>) -> SharedRegex {
        let shared = SharedRegex::new(pattern);
        let _ = shared.compiled();
        shared
    }

    /// pattern 原文。
    pub fn pattern(&self) -> &str {
        &self.0.pattern
    }

    /// 編譯結果；第一次呼叫時編譯，之後共用。
    pub fn compiled(&self) -> Result<&Arc<PyRegex>, &CompileError> {
        self.0
            .compiled
            .get_or_init(|| compile(&self.0.pattern, PyFlags(0)).map(Arc::new))
            .as_ref()
    }

    /// 編譯成功時的 regex。
    pub fn regex(&self) -> Option<&PyRegex> {
        self.compiled().ok().map(|regex| &**regex)
    }

    /// 編譯成功時的共用 regex。
    pub fn shared(&self) -> Option<Arc<PyRegex>> {
        self.compiled().ok().cloned()
    }

    /// `re.search(pattern, text)` 是否命中；編譯失敗為 `None`（呼叫端照舊略過不合法的樣式）。
    pub fn search_ok(&self, text: &str) -> Option<bool> {
        self.regex().map(|regex| regex.search(text).is_some())
    }

    /// 去掉結尾錨點的版本（[`compile_open_ended`] 的 `.ok().flatten()`）；第一次呼叫時編譯，之後共用。
    pub fn open_ended(&self) -> Option<&PyRegex> {
        self.0
            .open_ended
            .get_or_init(|| {
                compile_open_ended(&self.0.pattern, PyFlags(0))
                    .ok()
                    .flatten()
            })
            .as_ref()
    }

    /// 與 [`super::completion_regex_check`] 對同一字串的結果相同，但共用編譯結果。
    pub fn completion_check(&self) -> CompletionCheck {
        self.completion_check_mode(true)
    }

    /// 與 [`super::completion_regex_check_strict`] 對同一字串的結果相同，但共用編譯結果。
    pub fn completion_check_strict(&self) -> CompletionCheck {
        self.completion_check_mode(false)
    }

    /// [`SharedRegex::completion_check`] 是否為 `Valid`（等同 [`super::valid_completion_regex`]）。
    pub fn valid_completion(&self) -> bool {
        matches!(self.completion_check(), CompletionCheck::Valid)
    }

    fn completion_check_mode(&self, allow_untranslatable: bool) -> CompletionCheck {
        // 長度先於編譯（與字串值的既有判定同序）：空字串與超長者不編譯。
        if !completion_length_ok(&self.0.pattern) {
            return CompletionCheck::Invalid;
        }
        completion_check_compiled(self.compiled().map(|regex| &**regex), allow_untranslatable)
    }
}

impl fmt::Debug for SharedRegex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0.pattern, f)
    }
}

impl Deref for SharedRegex {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0.pattern
    }
}

impl PartialEq for SharedRegex {
    fn eq(&self, other: &SharedRegex) -> bool {
        self.0.pattern == other.0.pattern
    }
}

impl Eq for SharedRegex {}

impl From<String> for SharedRegex {
    fn from(pattern: String) -> SharedRegex {
        SharedRegex::new(pattern)
    }
}

impl From<&str> for SharedRegex {
    fn from(pattern: &str) -> SharedRegex {
        SharedRegex::new(pattern)
    }
}

impl From<&String> for SharedRegex {
    fn from(pattern: &String) -> SharedRegex {
        SharedRegex::new(pattern.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::super::compile_stats;
    use super::super::{completion_regex_check, completion_regex_check_strict};
    use super::*;
    use crate::pyjson::PyValue;

    /// 測試在同一個 binary 內並行；以本測試專用的 pattern 前綴區分計數。
    fn count(prefix: &str, delta: &compile_stats::CompileCounts) -> u64 {
        delta
            .iter()
            .filter(|((_, pattern), _)| pattern.starts_with(prefix))
            .map(|(_, n)| *n)
            .sum()
    }

    #[test]
    fn compiles_once_and_clones_share_result() {
        let before = compile_stats::snapshot();
        let shared = SharedRegex::new("c2-shared-once-[0-9]+");
        let other = shared.clone();
        for _ in 0..5 {
            assert_eq!(shared.search_ok("x c2-shared-once-42 y"), Some(true));
            assert_eq!(other.search_ok("nothing"), Some(false));
            let _ = shared.completion_check();
            let _ = other.completion_check_strict();
        }
        assert_eq!(count("c2-shared-once-", &compile_stats::since(&before)), 1);
    }

    #[test]
    fn invalid_pattern_error_is_cached_and_identical() {
        let before = compile_stats::snapshot();
        let shared = SharedRegex::new("(c2-shared-invalid");
        let direct = compile("(c2-shared-invalid", PyFlags(0))
            .err()
            .expect("語法錯誤");
        for _ in 0..5 {
            assert_eq!(shared.compiled().err(), Some(&direct));
            assert_eq!(shared.search_ok("(c2-shared-invalid"), None);
        }
        // 直接 compile 一次＋共用的一次。
        assert_eq!(
            count("(c2-shared-invalid", &compile_stats::since(&before)),
            2
        );
    }

    #[test]
    fn completion_checks_match_string_checks() {
        let long = "x".repeat(1025);
        for pattern in [
            "(?m)^DONE\\r?$",
            "(",
            "",
            "a*",
            "(?a)(?u)x",
            "x{4294967296}",
            "(((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((((a)))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))))",
            long.as_str(),
            "[\\s\\S]",
            "C2_DONE_\\d+",
        ] {
            let value = PyValue::from(pattern);
            let shared = SharedRegex::new(pattern);
            assert_eq!(
                shared.completion_check(),
                completion_regex_check(Some(&value)),
                "{pattern:?}"
            );
            assert_eq!(
                shared.completion_check_strict(),
                completion_regex_check_strict(Some(&value)),
                "{pattern:?}"
            );
        }
    }

    #[test]
    fn open_ended_matches_direct_and_is_cached() {
        let before = compile_stats::snapshot();
        let shared = SharedRegex::new("c2-open-ended[#>] $");
        let direct = compile_open_ended("c2-open-ended[#>] $", PyFlags(0))
            .ok()
            .flatten()
            .expect("可去掉結尾錨點");
        for _ in 0..3 {
            let open = shared.open_ended().expect("可去掉結尾錨點");
            assert_eq!(
                open.search("c2-open-ended# tail"),
                direct.search("c2-open-ended# tail")
            );
        }
        let delta = compile_stats::since(&before);
        let open_count: u64 = delta
            .iter()
            .filter(|((entry, pattern), _)| {
                *entry == compile_stats::OPEN_ENDED && pattern.starts_with("c2-open-ended")
            })
            .map(|(_, n)| *n)
            .sum();
        assert_eq!(open_count, 2, "直接一次＋共用一次：{delta:?}");
    }
}
