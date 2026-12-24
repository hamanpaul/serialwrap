//! 計畫 C2（裁決 v053「正規表示式只編譯一次」第 1 點）：profile 樣式在 template 建立時編好並共用。
//!
//! [`TemplatePatterns::for_template`] 在 profile 建立或更換的那一點取得編好的樣式，與 profile 放在一起、以 `Arc` 共用
//! （`SessionCore`、op runner 的 `OpCtx`、manager 的模板清單）。內容相同的 template（同一份 YAML 的 clone、合併後未覆寫
//! 樣式的 target）共用同一份；登記表只記弱參照，最後一個持有者放掉後即釋放，template 換掉後舊樣式不再被使用。
//! 查表只發生在 profile 建立、更換與登入等低頻點，不在 RX 與命令的熱路徑上。
//!
//! 編譯結果連同錯誤一起保存：不合法的樣式只編一次，各呼叫點照舊處理錯誤（略過、raise、退回 `(?!)`）。

use std::sync::{Arc, LazyLock, Mutex, Weak};

use sw_proto::config_types::ProfileTemplate;
use sw_proto::pyre::{compile, PyFlags, PyRegex, SharedRegex};

use crate::reprobe::UBOOT_FALLBACK_PROMPTS;

/// 一個 template 的 regex 樣式（皆為 `PyFlags(0)`）。
pub struct TemplatePatterns {
    pub prompt: SharedRegex,
    pub login: SharedRegex,
    pub password: SharedRegex,
    pub boot_done: SharedRegex,
    /// profile 的 `bootloader_prompts`（可能為空；空時多數呼叫點改用 [`uboot_fallback`]）。
    pub bootloader: Vec<SharedRegex>,
}

static REGISTRY: Mutex<Vec<Weak<TemplatePatterns>>> = Mutex::new(Vec::new());

impl TemplatePatterns {
    /// 取得 `t` 的樣式：已有內容相同且仍被持有的就共用，否則立即編好並登記。
    pub fn for_template(t: &ProfileTemplate) -> Arc<TemplatePatterns> {
        let mut registry = REGISTRY.lock().unwrap_or_else(|error| error.into_inner());
        registry.retain(|entry| entry.strong_count() > 0);
        if let Some(found) = registry
            .iter()
            .filter_map(Weak::upgrade)
            .find(|patterns| patterns.same_source(t))
        {
            return found;
        }
        // 在登記表的鎖內編譯：同時建立同一個 template 的兩個持有者只會編一次。
        let built = Arc::new(TemplatePatterns::build(t));
        registry.push(Arc::downgrade(&built));
        built
    }

    fn build(t: &ProfileTemplate) -> TemplatePatterns {
        let eager = |pattern: &str| {
            if pattern.is_empty() {
                SharedRegex::new(pattern)
            } else {
                SharedRegex::compiled_now(pattern)
            }
        };
        TemplatePatterns {
            prompt: eager(&t.prompt_regex),
            login: eager(&t.login_regex),
            password: eager(&t.password_regex),
            boot_done: eager(&t.boot_done_regex),
            bootloader: t
                .bootloader_prompts
                .iter()
                .map(|pattern| eager(pattern))
                .collect(),
        }
    }

    /// 樣式原文與 `t` 完全相同。
    pub fn same_source(&self, t: &ProfileTemplate) -> bool {
        self.prompt.pattern() == t.prompt_regex
            && self.login.pattern() == t.login_regex
            && self.password.pattern() == t.password_regex
            && self.boot_done.pattern() == t.boot_done_regex
            && self.bootloader.len() == t.bootloader_prompts.len()
            && self
                .bootloader
                .iter()
                .zip(&t.bootloader_prompts)
                .all(|(compiled, source)| compiled.pattern() == source)
    }

    /// `bootloader_prompts`；空時為 `UBOOT_FALLBACK_PROMPTS`。
    pub fn bootloader_or_fallback(&self) -> &[SharedRegex] {
        if self.bootloader.is_empty() {
            uboot_fallback()
        } else {
            &self.bootloader
        }
    }

    /// `password_regex` 非空且可編譯時的共用 regex（`(!empty).then(|| compile(..).ok())`）。
    pub fn password_regex(&self) -> Option<Arc<PyRegex>> {
        if self.password.pattern().is_empty() {
            None
        } else {
            self.password.shared()
        }
    }
}

static UBOOT_FALLBACK: LazyLock<Vec<SharedRegex>> = LazyLock::new(|| {
    UBOOT_FALLBACK_PROMPTS
        .iter()
        .map(|pattern| SharedRegex::compiled_now(*pattern))
        .collect()
});

/// `UBOOT_FALLBACK_PROMPTS` 編好的版本（行程內一次）。
pub fn uboot_fallback() -> &'static [SharedRegex] {
    &UBOOT_FALLBACK
}

static NEVER: LazyLock<Arc<PyRegex>> =
    LazyLock::new(|| Arc::new(compile("(?!)", PyFlags(0)).expect("(?!) 必可編譯")));

/// `(?!)`（永不命中；行程內一次）。
pub fn never() -> &'static PyRegex {
    &NEVER
}

/// 可編譯時為該 regex，否則 `(?!)`（既有 `compile_or_never` 的語意）。
pub fn regex_or_never(pattern: &SharedRegex) -> &PyRegex {
    pattern.regex().unwrap_or_else(|| never())
}

/// 同 [`regex_or_never`]，回共用的 `Arc`。
pub fn shared_or_never(pattern: &SharedRegex) -> Arc<PyRegex> {
    pattern.shared().unwrap_or_else(|| NEVER.clone())
}
