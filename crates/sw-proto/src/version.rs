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
        let bundle = trim(bundle);
        if !bundle.is_empty() {
            return bundle;
        }
    }
    trim(repo)
}

/// 與 `str::trim` 相同（去除首尾的 Unicode White_Space）；標準庫的版本不是 const fn，無法在編譯期使用。
const fn trim(text: &str) -> &str {
    let (mut start, mut end) = (0, 0);
    let mut at = 0;
    while at < text.len() {
        let (ch, width) = char_at(text.as_bytes(), at);
        if !ch.is_whitespace() {
            if end == 0 {
                start = at;
            }
            end = at + width;
        }
        at += width;
    }
    text.split_at(end).0.split_at(start).1
}

/// 解出有效 UTF-8 位元組在字元邊界 `at` 的字元與其位元組寬度。
const fn char_at(bytes: &[u8], at: usize) -> (char, usize) {
    let lead = bytes[at] as u32;
    let (mut code, width) = match lead {
        0x00..=0x7f => (lead, 1),
        0x80..=0xdf => (lead & 0x1f, 2),
        0xe0..=0xef => (lead & 0x0f, 3),
        _ => (lead & 0x07, 4),
    };
    let mut offset = 1;
    while offset < width {
        code = (code << 6) | (bytes[at + offset] as u32 & 0x3f);
        offset += 1;
    }
    (char::from_u32(code).expect("str 必為有效 UTF-8"), width)
}

/// 目前版本號，同 [`VERSION`]。
pub fn version() -> &'static str {
    VERSION
}

/// `serialwrap <version>`（與 Python `--version` 首行相同）。
pub fn version_line() -> String {
    format!("serialwrap {}", version())
}

#[cfg(test)]
mod tests {
    use super::resolve;

    const REPO: &str = "0.5.1\n";

    /// 首尾空白的範圍與 `str::trim` 相同（Unicode White_Space），覆寫值與 `VERSION` 內容都適用。
    #[test]
    fn resolve_trims_every_unicode_whitespace() {
        let whitespace: Vec<char> = ('\0'..=char::MAX).filter(|ch| ch.is_whitespace()).collect();
        assert!(whitespace.contains(&'\u{b}') && whitespace.contains(&'\u{a0}') && whitespace.contains(&'\u{3000}'));
        for ch in whitespace {
            let blank: &'static str = format!("{ch}{ch}").leak();
            let wrapped: &'static str = format!("{ch} 9.8.7 {ch}").leak();
            assert_eq!(resolve(Some(blank), REPO), "0.5.1", "只有空白的覆寫：{ch:?}");
            assert_eq!(resolve(Some(wrapped), REPO), "9.8.7", "覆寫值首尾：{ch:?}");
            assert_eq!(resolve(None, wrapped), "9.8.7", "VERSION 首尾：{ch:?}");
        }
    }

    /// 只去除首尾空白；其他字元（各種 UTF-8 寬度、零寬空格、中間的空白）原樣保留。
    #[test]
    fn resolve_keeps_everything_but_surrounding_whitespace() {
        for text in [
            "9",
            "é",
            "版",
            "🦀",
            "é9.8.7é",
            "版9.8.7版",
            "🦀9.8.7🦀",
            "\u{200b}9.8.7\u{200b}",
            "9.8\u{a0}.7",
            "\u{85}\u{a0}é \u{3000}🦀\u{2028}",
        ] {
            assert_eq!(resolve(Some(text), REPO), text.trim(), "{text:?}");
            assert_eq!(resolve(None, text), text.trim(), "{text:?}");
        }
    }
}
