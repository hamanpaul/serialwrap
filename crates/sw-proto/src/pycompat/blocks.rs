//! 計畫 C3：ASCII 控制位元組是 UTF-8 邊界，純文字區段以切片一次附加。
use super::{ansi_sequence_end, AnsiMode};
use std::borrow::Cow;

/// 與原逐批解碼相同；不跨 RX 批次保留不完整 UTF-8。
pub fn decode_utf8_replace_cow(bytes: &[u8]) -> Cow<'_, str> {
    String::from_utf8_lossy(bytes)
}

fn printable(byte: u8) -> bool {
    (0x20..=0x7e).contains(&byte) || matches!(byte, b'\t' | b'\n' | b'\r')
}

/// WAL mirror 可列印化；純 ASCII 區段直接借用，其餘一次配置後按區段附加。
pub fn to_printable_cow(bytes: &[u8]) -> Cow<'_, str> {
    let Some(first) = bytes.iter().position(|&byte| !printable(byte)) else {
        return Cow::Borrowed(std::str::from_utf8(bytes).expect("可列印位元組皆為 ASCII"));
    };
    let extra = bytes[first..].iter().filter(|&&byte| !printable(byte)).count() * 3;
    let mut out = String::with_capacity(bytes.len() + extra);
    let mut start = 0;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for (index, &byte) in bytes.iter().enumerate().skip(first) {
        if printable(byte) { continue; }
        out.push_str(std::str::from_utf8(&bytes[start..index]).expect("純 ASCII 區段"));
        out.push_str("\\x");
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 15) as usize] as char);
        start = index + 1;
    }
    out.push_str(std::str::from_utf8(&bytes[start..]).expect("純 ASCII 區段"));
    Cow::Owned(out)
}

/// 先移除所有 CR，保留既有「正規化後才解析 ANSI」的順序。
pub fn clean_text_cow(text: &str) -> Cow<'_, str> {
    let normalized = if let Some(first) = memchr::memchr(b'\r', text.as_bytes()) {
        let mut normalized = String::with_capacity(text.len());
        let mut start = 0;
        for offset in memchr::memchr_iter(b'\r', &text.as_bytes()[first..]) {
            let index = first + offset;
            normalized.push_str(&text[start..index]);
            start = index + 1;
        }
        normalized.push_str(&text[start..]);
        Cow::Owned(normalized)
    } else {
        Cow::Borrowed(text)
    };
    match clean_normalized(&normalized, AnsiMode::CleanText) {
        Cow::Borrowed(_) => normalized,
        Cow::Owned(out) => Cow::Owned(out),
    }
}

/// ANSI 規則與舊版共用解析器；不完整序列照原樣保留。
pub fn strip_ansi_cow(text: &str) -> Cow<'_, str> {
    clean_normalized(text, AnsiMode::StripAnsi)
}

fn clean_normalized(text: &str, mode: AnsiMode) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let clean = matches!(mode, AnsiMode::CleanText);
    let mut out: Option<String> = None;
    let mut start = 0;
    // 各自保留下一個命中位置，避免 ANSI 密集但沒有 DEL 時重掃整個尾端。
    let search = |bytes: &[u8]| if clean {
        memchr::memchr3(0x1b, 0x07, 0x08, bytes)
    } else {
        memchr::memchr(0x1b, bytes)
    };
    let mut control = search(bytes);
    let mut delete = if clean { memchr::memchr(0x7f, bytes) } else { None };
    loop {
        let next = match (control, delete) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let Some(index) = next else { break; };
        let byte = bytes[index];
        let end = if byte == 0x1b {
            ansi_sequence_end(text, index, mode)
        } else {
            Some(index + 1)
        };
        let resume = if let Some(end) = end {
            let out = out.get_or_insert_with(|| String::with_capacity(text.len()));
            out.push_str(&text[start..index]);
            if clean && matches!(byte, 0x08 | 0x7f) { out.pop(); }
            start = end;
            end
        } else {
            index + 1
        };
        if control.is_some_and(|position| position < resume) {
            control = search(&bytes[resume..]).map(|offset| resume + offset);
        }
        if delete.is_some_and(|position| position < resume) {
            delete = memchr::memchr(0x7f, &bytes[resume..]).map(|offset| resume + offset);
        }
    }
    match out {
        Some(mut out) => {
            out.push_str(&text[start..]);
            Cow::Owned(out)
        }
        None => Cow::Borrowed(text),
    }
}
