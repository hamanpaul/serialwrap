//! Python 相容語意層：`int`／`float`／`str` 方法、UTF-8 解碼、`OSError` 字串（P3-T4）。
//!
//! 行為以 CPython 3.12.3 為基準（見 `scripts/rust/goldens/gen_pycompat.py`，golden 位於 `contracts/golden/`）。
//! Unicode 分類表（空白、十進位零點、`digit` 屬性、非可印字元區段）由 CPython 3.12.3 的 `unicodedata`
//! （Unicode 15.0.0）產生並內嵌於本檔末尾，不依賴 Rust 標準函式庫的 Unicode 版本，以確保與 Python 位元組一致。
//! 內嵌表的來源為 `scripts/rust/goldens/gen_unicode_tables.py` 產生的 `contracts/golden/unicode_tables.txt`；
//! 本檔單元測試以全部碼點逐一比對，表與 golden 任一漂移即失敗。

use crate::pyfmt::py_repr_str;
use crate::pyjson::{PyInt, PyValue};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fmt::Write as _;
use std::ops::Range;

#[cfg(feature = "test-fakes")]
pub mod block_reference;

mod blocks;
pub use blocks::{clean_text_cow, decode_utf8_replace_cow, strip_ansi_cow, to_printable_cow};

/// Python `str.isspace` 的 ASCII 與 Unicode 空白集合（與 `Py_UNICODE_ISSPACE` 一致，含 U+001C..U+001F）。
pub fn py_is_space(c: char) -> bool {
    matches!(
        c as u32,
        0x09..=0x0d
            | 0x1c..=0x20
            | 0x85
            | 0xa0
            | 0x1680
            | 0x2000..=0x200a
            | 0x2028
            | 0x2029
            | 0x202f
            | 0x205f
            | 0x3000
    )
}

/// `str.strip()`：剝除兩端 `py_is_space` 字元。
pub fn py_strip(s: &str) -> &str {
    s.trim_matches(py_is_space)
}

/// `bytes.strip()`：預設剝除 `b" \t\n\r\x0b\x0c"`（不含 `\x1c..\x1f`）。
pub fn py_bytes_strip(b: &[u8]) -> &[u8] {
    let is_ws = |c: &u8| matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
    let start = b.iter().position(|c| !is_ws(c)).unwrap_or(b.len());
    let end = b.iter().rposition(|c| !is_ws(c)).map_or(start, |i| i + 1);
    &b[start..end]
}

/// `str.isdigit`：非空且每個字元皆具 `digit` 屬性（含上標數字）。
pub fn py_isdigit(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| in_ranges(DIGIT_RANGES, c as u32))
}

/// `str.splitlines()`：換行集合為 `\n`、`\r`、`\r\n`、`\x0b`、`\x0c`、`\x1c`、`\x1d`、`\x1e`、`\x85`、`\u{2028}`、`\u{2029}`。
/// 結尾的換行不產生空的尾段。
pub fn splitlines(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut iter = s.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        match c {
            '\r' => {
                out.push(&s[start..i]);
                if let Some(&(_, '\n')) = iter.peek() {
                    iter.next();
                    start = i + 2;
                } else {
                    start = i + 1;
                }
            }
            '\n' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}'
            | '\u{2029}' => {
                out.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// universal newlines：`"\r\n"` 與單獨的 `"\r"` 統一轉為 `"\n"`。
pub fn universal_newlines(s: &str) -> String {
    s.replace("\r\n", "\n").replace('\r', "\n")
}

/// `errors="replace"` UTF-8 解碼：每個 maximal subpart 錯誤範圍以一個 U+FFFD 取代。
pub fn decode_utf8_replace(b: &[u8]) -> String {
    decode_utf8_replace_cow(b).into_owned()
}

/// UTF-8 strict 解碼錯誤（對齊 CPython `UnicodeDecodeError` 的欄位與字串格式）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnicodeDecodeError {
    /// 錯誤範圍起點（位元組位移）。
    pub start: usize,
    /// 錯誤範圍終點（開區間，位元組位移）。
    pub end: usize,
    /// 起點位元組的值（僅單位元組錯誤的格式使用）。
    pub byte: u8,
    /// 原因：`invalid start byte`、`invalid continuation byte` 或 `unexpected end of data`。
    pub reason: &'static str,
}

impl std::fmt::Display for UnicodeDecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.end - self.start == 1 {
            write!(
                f,
                "'utf-8' codec can't decode byte 0x{:02x} in position {}: {}",
                self.byte, self.start, self.reason
            )
        } else {
            write!(
                f,
                "'utf-8' codec can't decode bytes in position {}-{}: {}",
                self.start,
                self.end - 1,
                self.reason
            )
        }
    }
}

impl std::error::Error for UnicodeDecodeError {}

/// `errors="strict"` UTF-8 解碼。
pub fn decode_utf8_strict(b: &[u8]) -> Result<String, UnicodeDecodeError> {
    match std::str::from_utf8(b) {
        Ok(s) => Ok(s.to_string()),
        Err(e) => {
            let start = e.valid_up_to();
            let (end, reason) = match e.error_len() {
                Some(n) => {
                    let lead = b[start];
                    let reason = if (0x80..=0xc1).contains(&lead) || lead >= 0xf5 {
                        "invalid start byte"
                    } else {
                        "invalid continuation byte"
                    };
                    (start + n, reason)
                }
                None => (b.len(), "unexpected end of data"),
            };
            Err(UnicodeDecodeError {
                start,
                end,
                byte: b[start],
                reason,
            })
        }
    }
}

/// Python 字串字元長度（Unicode scalar count）。
pub fn py_len_chars(s: &str) -> usize {
    s.chars().count()
}

/// Python 字元索引轉 UTF-8 位元組位移；超出範圍時回傳 `s.len()`。
pub fn char_index_to_byte(s: &str, ci: usize) -> usize {
    s.char_indices().nth(ci).map_or(s.len(), |(b, _)| b)
}

/// UTF-8 位元組位移轉 Python 字元索引（計數起點嚴格小於 `bi` 的字元）。
pub fn byte_index_to_char(s: &str, bi: usize) -> usize {
    s.char_indices().take_while(|(b, _)| *b < bi).count()
}

/// Python truthy 判斷（`bool(v)`）。
pub fn py_truthy(v: &PyValue) -> bool {
    v.is_truthy()
}

/// CPython `OSError` 錯誤字串格式化結構。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyOsError {
    pub errno: Option<i64>,
    pub winerror: Option<i64>,
    pub strerror: Option<String>,
    pub filename: Option<String>,
    pub plain: Option<String>,
}

impl std::fmt::Display for PyOsError {
    /// 規則：`plain` 有值 → `plain`；`winerror` 有值 → `[WinError w] strerror`；否則 `errno` 有值 → `[Errno e] strerror`；
    /// 之後若有 `filename`，再接 `: ` 與 `repr(filename)`。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let strerror = self.strerror.as_deref().unwrap_or("");
        let mut out = if let Some(plain) = &self.plain {
            plain.clone()
        } else if let Some(w) = self.winerror {
            format!("[WinError {w}] {strerror}")
        } else if let Some(e) = self.errno {
            format!("[Errno {e}] {strerror}")
        } else {
            strerror.to_string()
        };
        if let Some(name) = &self.filename {
            out.push_str(": ");
            out.push_str(&py_repr_str(name));
        }
        f.write_str(&out)
    }
}

impl std::error::Error for PyOsError {}

/// SHA-256 小寫十六進位字串。
pub fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

// ---------------------------------------------------------------------------
// 數值解析（int／float）
// ---------------------------------------------------------------------------

/// 對應 CPython `_PyUnicode_TransformDecimalAndSpaceToASCII`：ASCII 原樣保留（含 U+001C..U+001F），
/// 非 ASCII 空白轉為 `' '`，非 ASCII 十進位數字轉為對應 ASCII 數字；其餘非 ASCII 字元無法解析（回傳 `None`）。
fn normalize_numeric(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if (c as u32) < 127 {
            out.push(c);
        } else if py_is_space(c) {
            out.push(' ');
        } else if let Some(d) = decimal_value(c) {
            out.push((b'0' + d as u8) as char);
        } else {
            return None;
        }
    }
    Some(out)
}

/// CPython `sys.get_int_max_str_digits()` 預設值（十進位字串位數上限）。
pub const INT_MAX_STR_DIGITS: usize = 4300;

/// [`py_int_parse_checked`] 失敗原因（對應 CPython 3.12 `int(str)` 的兩種 `ValueError`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PyIntParseError {
    /// `invalid literal for int() with base 10: ...`
    InvalidLiteral,
    /// 語法合法但十進位位數（含前導零、不含底線與符號）超過 [`INT_MAX_STR_DIGITS`]；值為位數。
    ExceedsDigitLimit(usize),
}

impl PyIntParseError {
    /// CPython 3.12 `str(ValueError)`；`s` 為原始輸入（invalid literal 以 `%.200R` 截斷 repr）。
    pub fn py_message(&self, s: &str) -> String {
        match self {
            Self::InvalidLiteral => {
                let repr: String = py_repr_str(s).chars().take(200).collect();
                format!("invalid literal for int() with base 10: {repr}")
            }
            Self::ExceedsDigitLimit(n) => format!(
                "Exceeds the limit ({INT_MAX_STR_DIGITS} digits) for integer string conversion: \
                 value has {n} digits; use sys.set_int_max_str_digits() to increase the limit"
            ),
        }
    }
}

/// `int(str)`：strip、正負號、底線、Unicode 十進位數字；拒絕 `"3.5"`、`"0x10"` 等；位數超過 [`INT_MAX_STR_DIGITS`] 回傳 `None`。
pub fn py_int_parse(s: &str) -> Option<PyInt> {
    py_int_parse_checked(s).ok()
}

/// 同 [`py_int_parse`]，但區分失敗原因。CPython 3.12 先驗完整語法再檢查位數上限，
/// 故 `"9"*5000 + "x"` 為 [`PyIntParseError::InvalidLiteral`]（3.11 則先報位數上限）。
pub fn py_int_parse_checked(s: &str) -> Result<PyInt, PyIntParseError> {
    use PyIntParseError::InvalidLiteral;
    let norm = normalize_numeric(s).ok_or(InvalidLiteral)?;
    let t = norm.trim_matches(is_ascii_numeric_space);
    let (neg, body) = match t.as_bytes().first() {
        Some(b'-') => (true, &t[1..]),
        Some(b'+') => (false, &t[1..]),
        _ => (false, t),
    };
    let bytes = body.as_bytes();
    let mut digits = String::with_capacity(bytes.len());
    for (i, &b) in bytes.iter().enumerate() {
        match b {
            b'0'..=b'9' => digits.push(b as char),
            b'_' => {
                let prev_ok = i > 0 && bytes[i - 1].is_ascii_digit();
                let next_ok = i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit();
                if !(prev_ok && next_ok) {
                    return Err(InvalidLiteral);
                }
            }
            _ => return Err(InvalidLiteral),
        }
    }
    if digits.is_empty() {
        return Err(InvalidLiteral);
    }
    // CPython 3.12 int 位數上限：十進位位數（含前導零、不含底線與符號）超過 4300 即 ValueError。
    if digits.len() > INT_MAX_STR_DIGITS {
        return Err(PyIntParseError::ExceedsDigitLimit(digits.len()));
    }
    let trimmed = digits.trim_start_matches('0');
    let mag = if trimmed.is_empty() { "0" } else { trimmed };
    let signed = if neg && mag != "0" {
        format!("-{mag}")
    } else {
        mag.to_string()
    };
    Ok(match signed.parse::<i128>() {
        Ok(v) => PyInt::Small(v),
        Err(_) => PyInt::Big(signed),
    })
}

/// `float(str)`：nan／inf／infinity 不分大小寫、空白、底線（僅限兩數字之間）。
pub fn py_float_parse(s: &str) -> Option<f64> {
    let norm = normalize_numeric(s)?;
    let t = norm.trim_matches(is_ascii_numeric_space);
    let bytes = t.as_bytes();
    let mut clean = String::with_capacity(bytes.len());
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'_' {
            let prev_ok = i > 0 && bytes[i - 1].is_ascii_digit();
            let next_ok = i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit();
            if !(prev_ok && next_ok) {
                return None;
            }
        } else {
            clean.push(b as char);
        }
    }
    let (neg, body) = match clean.as_bytes().first() {
        Some(b'-') => (true, &clean[1..]),
        Some(b'+') => (false, &clean[1..]),
        _ => (false, clean.as_str()),
    };
    let lower = body.to_ascii_lowercase();
    if lower == "inf" || lower == "infinity" {
        return Some(if neg {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        });
    }
    if lower == "nan" {
        return Some(f64::NAN);
    }
    if !is_decimal_float_literal(body) {
        return None;
    }
    clean.parse::<f64>().ok()
}

fn is_ascii_numeric_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// 十進位浮點文字語法（已去除底線與符號）：`digits [. digits?] | . digits`，可選 `[eE][+-]?digits`。
fn is_decimal_float_literal(body: &str) -> bool {
    let b = body.as_bytes();
    let mut i = 0;
    let mut mant_digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        mant_digits += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            mant_digits += 1;
        }
    }
    if mant_digits == 0 {
        return false;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        i += 1;
        if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            return false;
        }
    }
    i == b.len()
}

// ---------------------------------------------------------------------------
// Unicode 分類查詢（表格見檔案末尾）
// ---------------------------------------------------------------------------

fn in_ranges(table: &[(u32, u32)], cp: u32) -> bool {
    table
        .binary_search_by(|&(lo, hi)| {
            if hi < cp {
                Ordering::Less
            } else if lo > cp {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        })
        .is_ok()
}

/// 十進位數值（Unicode `decimal` 屬性）；非十進位數字回傳 `None`。
fn decimal_value(c: char) -> Option<u32> {
    let cp = c as u32;
    let idx = DECIMAL_ZEROS.partition_point(|&z| z <= cp);
    if idx == 0 {
        return None;
    }
    let zero = DECIMAL_ZEROS[idx - 1];
    (cp - zero <= 9).then_some(cp - zero)
}

/// Python `str.isprintable` 對單一字元的判定（`repr` 跳脫規則用）。
pub(crate) fn py_isprintable(c: char) -> bool {
    let cp = c as u32;
    cp == 0x20 || !in_ranges(NONPRINT_RANGES, cp)
}

// ---------------------------------------------------------------------------
// Unicode 15.0.0 表格（由 CPython 3.12.3 unicodedata 產生；勿手改）
// ---------------------------------------------------------------------------

/// Unicode `Nd` 十進位數字的零點（每組 10 個連續碼點，數值 0..=9）。
#[rustfmt::skip]
const DECIMAL_ZEROS: &[u32] = &[
    0x00030, 0x00660, 0x006F0, 0x007C0, 0x00966, 0x009E6, 0x00A66, 0x00AE6,
    0x00B66, 0x00BE6, 0x00C66, 0x00CE6, 0x00D66, 0x00DE6, 0x00E50, 0x00ED0,
    0x00F20, 0x01040, 0x01090, 0x017E0, 0x01810, 0x01946, 0x019D0, 0x01A80,
    0x01A90, 0x01B50, 0x01BB0, 0x01C40, 0x01C50, 0x0A620, 0x0A8D0, 0x0A900,
    0x0A9D0, 0x0A9F0, 0x0AA50, 0x0ABF0, 0x0FF10, 0x104A0, 0x10D30, 0x11066,
    0x110F0, 0x11136, 0x111D0, 0x112F0, 0x11450, 0x114D0, 0x11650, 0x116C0,
    0x11730, 0x118E0, 0x11950, 0x11C50, 0x11D50, 0x11DA0, 0x11F50, 0x16A60,
    0x16AC0, 0x16B50, 0x1D7CE, 0x1D7D8, 0x1D7E2, 0x1D7EC, 0x1D7F6, 0x1E140,
    0x1E2F0, 0x1E4F0, 0x1E950, 0x1FBF0,
];

/// `str.isdigit` 的 `digit` 屬性區段（閉區間）。
#[rustfmt::skip]
const DIGIT_RANGES: &[(u32, u32)] = &[
    (0x00030, 0x00039), (0x000B2, 0x000B3), (0x000B9, 0x000B9), (0x00660, 0x00669),
    (0x006F0, 0x006F9), (0x007C0, 0x007C9), (0x00966, 0x0096F), (0x009E6, 0x009EF),
    (0x00A66, 0x00A6F), (0x00AE6, 0x00AEF), (0x00B66, 0x00B6F), (0x00BE6, 0x00BEF),
    (0x00C66, 0x00C6F), (0x00CE6, 0x00CEF), (0x00D66, 0x00D6F), (0x00DE6, 0x00DEF),
    (0x00E50, 0x00E59), (0x00ED0, 0x00ED9), (0x00F20, 0x00F29), (0x01040, 0x01049),
    (0x01090, 0x01099), (0x01369, 0x01371), (0x017E0, 0x017E9), (0x01810, 0x01819),
    (0x01946, 0x0194F), (0x019D0, 0x019DA), (0x01A80, 0x01A89), (0x01A90, 0x01A99),
    (0x01B50, 0x01B59), (0x01BB0, 0x01BB9), (0x01C40, 0x01C49), (0x01C50, 0x01C59),
    (0x02070, 0x02070), (0x02074, 0x02079), (0x02080, 0x02089), (0x02460, 0x02468),
    (0x02474, 0x0247C), (0x02488, 0x02490), (0x024EA, 0x024EA), (0x024F5, 0x024FD),
    (0x024FF, 0x024FF), (0x02776, 0x0277E), (0x02780, 0x02788), (0x0278A, 0x02792),
    (0x0A620, 0x0A629), (0x0A8D0, 0x0A8D9), (0x0A900, 0x0A909), (0x0A9D0, 0x0A9D9),
    (0x0A9F0, 0x0A9F9), (0x0AA50, 0x0AA59), (0x0ABF0, 0x0ABF9), (0x0FF10, 0x0FF19),
    (0x104A0, 0x104A9), (0x10A40, 0x10A43), (0x10D30, 0x10D39), (0x10E60, 0x10E68),
    (0x11052, 0x1105A), (0x11066, 0x1106F), (0x110F0, 0x110F9), (0x11136, 0x1113F),
    (0x111D0, 0x111D9), (0x112F0, 0x112F9), (0x11450, 0x11459), (0x114D0, 0x114D9),
    (0x11650, 0x11659), (0x116C0, 0x116C9), (0x11730, 0x11739), (0x118E0, 0x118E9),
    (0x11950, 0x11959), (0x11C50, 0x11C59), (0x11D50, 0x11D59), (0x11DA0, 0x11DA9),
    (0x11F50, 0x11F59), (0x16A60, 0x16A69), (0x16AC0, 0x16AC9), (0x16B50, 0x16B59),
    (0x1D7CE, 0x1D7FF), (0x1E140, 0x1E149), (0x1E2F0, 0x1E2F9), (0x1E4F0, 0x1E4F9),
    (0x1E950, 0x1E959), (0x1F100, 0x1F10A), (0x1FBF0, 0x1FBF9),
];

/// 非可印字元區段（Cc／Cf／Cs／Co／Cn／Zl／Zp／Zs，不含 U+0020；閉區間）。
#[rustfmt::skip]
const NONPRINT_RANGES: &[(u32, u32)] = &[
    (0x00000, 0x0001F), (0x0007F, 0x000A0), (0x000AD, 0x000AD), (0x00378, 0x00379),
    (0x00380, 0x00383), (0x0038B, 0x0038B), (0x0038D, 0x0038D), (0x003A2, 0x003A2),
    (0x00530, 0x00530), (0x00557, 0x00558), (0x0058B, 0x0058C), (0x00590, 0x00590),
    (0x005C8, 0x005CF), (0x005EB, 0x005EE), (0x005F5, 0x00605), (0x0061C, 0x0061C),
    (0x006DD, 0x006DD), (0x0070E, 0x0070F), (0x0074B, 0x0074C), (0x007B2, 0x007BF),
    (0x007FB, 0x007FC), (0x0082E, 0x0082F), (0x0083F, 0x0083F), (0x0085C, 0x0085D),
    (0x0085F, 0x0085F), (0x0086B, 0x0086F), (0x0088F, 0x00897), (0x008E2, 0x008E2),
    (0x00984, 0x00984), (0x0098D, 0x0098E), (0x00991, 0x00992), (0x009A9, 0x009A9),
    (0x009B1, 0x009B1), (0x009B3, 0x009B5), (0x009BA, 0x009BB), (0x009C5, 0x009C6),
    (0x009C9, 0x009CA), (0x009CF, 0x009D6), (0x009D8, 0x009DB), (0x009DE, 0x009DE),
    (0x009E4, 0x009E5), (0x009FF, 0x00A00), (0x00A04, 0x00A04), (0x00A0B, 0x00A0E),
    (0x00A11, 0x00A12), (0x00A29, 0x00A29), (0x00A31, 0x00A31), (0x00A34, 0x00A34),
    (0x00A37, 0x00A37), (0x00A3A, 0x00A3B), (0x00A3D, 0x00A3D), (0x00A43, 0x00A46),
    (0x00A49, 0x00A4A), (0x00A4E, 0x00A50), (0x00A52, 0x00A58), (0x00A5D, 0x00A5D),
    (0x00A5F, 0x00A65), (0x00A77, 0x00A80), (0x00A84, 0x00A84), (0x00A8E, 0x00A8E),
    (0x00A92, 0x00A92), (0x00AA9, 0x00AA9), (0x00AB1, 0x00AB1), (0x00AB4, 0x00AB4),
    (0x00ABA, 0x00ABB), (0x00AC6, 0x00AC6), (0x00ACA, 0x00ACA), (0x00ACE, 0x00ACF),
    (0x00AD1, 0x00ADF), (0x00AE4, 0x00AE5), (0x00AF2, 0x00AF8), (0x00B00, 0x00B00),
    (0x00B04, 0x00B04), (0x00B0D, 0x00B0E), (0x00B11, 0x00B12), (0x00B29, 0x00B29),
    (0x00B31, 0x00B31), (0x00B34, 0x00B34), (0x00B3A, 0x00B3B), (0x00B45, 0x00B46),
    (0x00B49, 0x00B4A), (0x00B4E, 0x00B54), (0x00B58, 0x00B5B), (0x00B5E, 0x00B5E),
    (0x00B64, 0x00B65), (0x00B78, 0x00B81), (0x00B84, 0x00B84), (0x00B8B, 0x00B8D),
    (0x00B91, 0x00B91), (0x00B96, 0x00B98), (0x00B9B, 0x00B9B), (0x00B9D, 0x00B9D),
    (0x00BA0, 0x00BA2), (0x00BA5, 0x00BA7), (0x00BAB, 0x00BAD), (0x00BBA, 0x00BBD),
    (0x00BC3, 0x00BC5), (0x00BC9, 0x00BC9), (0x00BCE, 0x00BCF), (0x00BD1, 0x00BD6),
    (0x00BD8, 0x00BE5), (0x00BFB, 0x00BFF), (0x00C0D, 0x00C0D), (0x00C11, 0x00C11),
    (0x00C29, 0x00C29), (0x00C3A, 0x00C3B), (0x00C45, 0x00C45), (0x00C49, 0x00C49),
    (0x00C4E, 0x00C54), (0x00C57, 0x00C57), (0x00C5B, 0x00C5C), (0x00C5E, 0x00C5F),
    (0x00C64, 0x00C65), (0x00C70, 0x00C76), (0x00C8D, 0x00C8D), (0x00C91, 0x00C91),
    (0x00CA9, 0x00CA9), (0x00CB4, 0x00CB4), (0x00CBA, 0x00CBB), (0x00CC5, 0x00CC5),
    (0x00CC9, 0x00CC9), (0x00CCE, 0x00CD4), (0x00CD7, 0x00CDC), (0x00CDF, 0x00CDF),
    (0x00CE4, 0x00CE5), (0x00CF0, 0x00CF0), (0x00CF4, 0x00CFF), (0x00D0D, 0x00D0D),
    (0x00D11, 0x00D11), (0x00D45, 0x00D45), (0x00D49, 0x00D49), (0x00D50, 0x00D53),
    (0x00D64, 0x00D65), (0x00D80, 0x00D80), (0x00D84, 0x00D84), (0x00D97, 0x00D99),
    (0x00DB2, 0x00DB2), (0x00DBC, 0x00DBC), (0x00DBE, 0x00DBF), (0x00DC7, 0x00DC9),
    (0x00DCB, 0x00DCE), (0x00DD5, 0x00DD5), (0x00DD7, 0x00DD7), (0x00DE0, 0x00DE5),
    (0x00DF0, 0x00DF1), (0x00DF5, 0x00E00), (0x00E3B, 0x00E3E), (0x00E5C, 0x00E80),
    (0x00E83, 0x00E83), (0x00E85, 0x00E85), (0x00E8B, 0x00E8B), (0x00EA4, 0x00EA4),
    (0x00EA6, 0x00EA6), (0x00EBE, 0x00EBF), (0x00EC5, 0x00EC5), (0x00EC7, 0x00EC7),
    (0x00ECF, 0x00ECF), (0x00EDA, 0x00EDB), (0x00EE0, 0x00EFF), (0x00F48, 0x00F48),
    (0x00F6D, 0x00F70), (0x00F98, 0x00F98), (0x00FBD, 0x00FBD), (0x00FCD, 0x00FCD),
    (0x00FDB, 0x00FFF), (0x010C6, 0x010C6), (0x010C8, 0x010CC), (0x010CE, 0x010CF),
    (0x01249, 0x01249), (0x0124E, 0x0124F), (0x01257, 0x01257), (0x01259, 0x01259),
    (0x0125E, 0x0125F), (0x01289, 0x01289), (0x0128E, 0x0128F), (0x012B1, 0x012B1),
    (0x012B6, 0x012B7), (0x012BF, 0x012BF), (0x012C1, 0x012C1), (0x012C6, 0x012C7),
    (0x012D7, 0x012D7), (0x01311, 0x01311), (0x01316, 0x01317), (0x0135B, 0x0135C),
    (0x0137D, 0x0137F), (0x0139A, 0x0139F), (0x013F6, 0x013F7), (0x013FE, 0x013FF),
    (0x01680, 0x01680), (0x0169D, 0x0169F), (0x016F9, 0x016FF), (0x01716, 0x0171E),
    (0x01737, 0x0173F), (0x01754, 0x0175F), (0x0176D, 0x0176D), (0x01771, 0x01771),
    (0x01774, 0x0177F), (0x017DE, 0x017DF), (0x017EA, 0x017EF), (0x017FA, 0x017FF),
    (0x0180E, 0x0180E), (0x0181A, 0x0181F), (0x01879, 0x0187F), (0x018AB, 0x018AF),
    (0x018F6, 0x018FF), (0x0191F, 0x0191F), (0x0192C, 0x0192F), (0x0193C, 0x0193F),
    (0x01941, 0x01943), (0x0196E, 0x0196F), (0x01975, 0x0197F), (0x019AC, 0x019AF),
    (0x019CA, 0x019CF), (0x019DB, 0x019DD), (0x01A1C, 0x01A1D), (0x01A5F, 0x01A5F),
    (0x01A7D, 0x01A7E), (0x01A8A, 0x01A8F), (0x01A9A, 0x01A9F), (0x01AAE, 0x01AAF),
    (0x01ACF, 0x01AFF), (0x01B4D, 0x01B4F), (0x01B7F, 0x01B7F), (0x01BF4, 0x01BFB),
    (0x01C38, 0x01C3A), (0x01C4A, 0x01C4C), (0x01C89, 0x01C8F), (0x01CBB, 0x01CBC),
    (0x01CC8, 0x01CCF), (0x01CFB, 0x01CFF), (0x01F16, 0x01F17), (0x01F1E, 0x01F1F),
    (0x01F46, 0x01F47), (0x01F4E, 0x01F4F), (0x01F58, 0x01F58), (0x01F5A, 0x01F5A),
    (0x01F5C, 0x01F5C), (0x01F5E, 0x01F5E), (0x01F7E, 0x01F7F), (0x01FB5, 0x01FB5),
    (0x01FC5, 0x01FC5), (0x01FD4, 0x01FD5), (0x01FDC, 0x01FDC), (0x01FF0, 0x01FF1),
    (0x01FF5, 0x01FF5), (0x01FFF, 0x0200F), (0x02028, 0x0202F), (0x0205F, 0x0206F),
    (0x02072, 0x02073), (0x0208F, 0x0208F), (0x0209D, 0x0209F), (0x020C1, 0x020CF),
    (0x020F1, 0x020FF), (0x0218C, 0x0218F), (0x02427, 0x0243F), (0x0244B, 0x0245F),
    (0x02B74, 0x02B75), (0x02B96, 0x02B96), (0x02CF4, 0x02CF8), (0x02D26, 0x02D26),
    (0x02D28, 0x02D2C), (0x02D2E, 0x02D2F), (0x02D68, 0x02D6E), (0x02D71, 0x02D7E),
    (0x02D97, 0x02D9F), (0x02DA7, 0x02DA7), (0x02DAF, 0x02DAF), (0x02DB7, 0x02DB7),
    (0x02DBF, 0x02DBF), (0x02DC7, 0x02DC7), (0x02DCF, 0x02DCF), (0x02DD7, 0x02DD7),
    (0x02DDF, 0x02DDF), (0x02E5E, 0x02E7F), (0x02E9A, 0x02E9A), (0x02EF4, 0x02EFF),
    (0x02FD6, 0x02FEF), (0x02FFC, 0x03000), (0x03040, 0x03040), (0x03097, 0x03098),
    (0x03100, 0x03104), (0x03130, 0x03130), (0x0318F, 0x0318F), (0x031E4, 0x031EF),
    (0x0321F, 0x0321F), (0x0A48D, 0x0A48F), (0x0A4C7, 0x0A4CF), (0x0A62C, 0x0A63F),
    (0x0A6F8, 0x0A6FF), (0x0A7CB, 0x0A7CF), (0x0A7D2, 0x0A7D2), (0x0A7D4, 0x0A7D4),
    (0x0A7DA, 0x0A7F1), (0x0A82D, 0x0A82F), (0x0A83A, 0x0A83F), (0x0A878, 0x0A87F),
    (0x0A8C6, 0x0A8CD), (0x0A8DA, 0x0A8DF), (0x0A954, 0x0A95E), (0x0A97D, 0x0A97F),
    (0x0A9CE, 0x0A9CE), (0x0A9DA, 0x0A9DD), (0x0A9FF, 0x0A9FF), (0x0AA37, 0x0AA3F),
    (0x0AA4E, 0x0AA4F), (0x0AA5A, 0x0AA5B), (0x0AAC3, 0x0AADA), (0x0AAF7, 0x0AB00),
    (0x0AB07, 0x0AB08), (0x0AB0F, 0x0AB10), (0x0AB17, 0x0AB1F), (0x0AB27, 0x0AB27),
    (0x0AB2F, 0x0AB2F), (0x0AB6C, 0x0AB6F), (0x0ABEE, 0x0ABEF), (0x0ABFA, 0x0ABFF),
    (0x0D7A4, 0x0D7AF), (0x0D7C7, 0x0D7CA), (0x0D7FC, 0x0F8FF), (0x0FA6E, 0x0FA6F),
    (0x0FADA, 0x0FAFF), (0x0FB07, 0x0FB12), (0x0FB18, 0x0FB1C), (0x0FB37, 0x0FB37),
    (0x0FB3D, 0x0FB3D), (0x0FB3F, 0x0FB3F), (0x0FB42, 0x0FB42), (0x0FB45, 0x0FB45),
    (0x0FBC3, 0x0FBD2), (0x0FD90, 0x0FD91), (0x0FDC8, 0x0FDCE), (0x0FDD0, 0x0FDEF),
    (0x0FE1A, 0x0FE1F), (0x0FE53, 0x0FE53), (0x0FE67, 0x0FE67), (0x0FE6C, 0x0FE6F),
    (0x0FE75, 0x0FE75), (0x0FEFD, 0x0FF00), (0x0FFBF, 0x0FFC1), (0x0FFC8, 0x0FFC9),
    (0x0FFD0, 0x0FFD1), (0x0FFD8, 0x0FFD9), (0x0FFDD, 0x0FFDF), (0x0FFE7, 0x0FFE7),
    (0x0FFEF, 0x0FFFB), (0x0FFFE, 0x0FFFF), (0x1000C, 0x1000C), (0x10027, 0x10027),
    (0x1003B, 0x1003B), (0x1003E, 0x1003E), (0x1004E, 0x1004F), (0x1005E, 0x1007F),
    (0x100FB, 0x100FF), (0x10103, 0x10106), (0x10134, 0x10136), (0x1018F, 0x1018F),
    (0x1019D, 0x1019F), (0x101A1, 0x101CF), (0x101FE, 0x1027F), (0x1029D, 0x1029F),
    (0x102D1, 0x102DF), (0x102FC, 0x102FF), (0x10324, 0x1032C), (0x1034B, 0x1034F),
    (0x1037B, 0x1037F), (0x1039E, 0x1039E), (0x103C4, 0x103C7), (0x103D6, 0x103FF),
    (0x1049E, 0x1049F), (0x104AA, 0x104AF), (0x104D4, 0x104D7), (0x104FC, 0x104FF),
    (0x10528, 0x1052F), (0x10564, 0x1056E), (0x1057B, 0x1057B), (0x1058B, 0x1058B),
    (0x10593, 0x10593), (0x10596, 0x10596), (0x105A2, 0x105A2), (0x105B2, 0x105B2),
    (0x105BA, 0x105BA), (0x105BD, 0x105FF), (0x10737, 0x1073F), (0x10756, 0x1075F),
    (0x10768, 0x1077F), (0x10786, 0x10786), (0x107B1, 0x107B1), (0x107BB, 0x107FF),
    (0x10806, 0x10807), (0x10809, 0x10809), (0x10836, 0x10836), (0x10839, 0x1083B),
    (0x1083D, 0x1083E), (0x10856, 0x10856), (0x1089F, 0x108A6), (0x108B0, 0x108DF),
    (0x108F3, 0x108F3), (0x108F6, 0x108FA), (0x1091C, 0x1091E), (0x1093A, 0x1093E),
    (0x10940, 0x1097F), (0x109B8, 0x109BB), (0x109D0, 0x109D1), (0x10A04, 0x10A04),
    (0x10A07, 0x10A0B), (0x10A14, 0x10A14), (0x10A18, 0x10A18), (0x10A36, 0x10A37),
    (0x10A3B, 0x10A3E), (0x10A49, 0x10A4F), (0x10A59, 0x10A5F), (0x10AA0, 0x10ABF),
    (0x10AE7, 0x10AEA), (0x10AF7, 0x10AFF), (0x10B36, 0x10B38), (0x10B56, 0x10B57),
    (0x10B73, 0x10B77), (0x10B92, 0x10B98), (0x10B9D, 0x10BA8), (0x10BB0, 0x10BFF),
    (0x10C49, 0x10C7F), (0x10CB3, 0x10CBF), (0x10CF3, 0x10CF9), (0x10D28, 0x10D2F),
    (0x10D3A, 0x10E5F), (0x10E7F, 0x10E7F), (0x10EAA, 0x10EAA), (0x10EAE, 0x10EAF),
    (0x10EB2, 0x10EFC), (0x10F28, 0x10F2F), (0x10F5A, 0x10F6F), (0x10F8A, 0x10FAF),
    (0x10FCC, 0x10FDF), (0x10FF7, 0x10FFF), (0x1104E, 0x11051), (0x11076, 0x1107E),
    (0x110BD, 0x110BD), (0x110C3, 0x110CF), (0x110E9, 0x110EF), (0x110FA, 0x110FF),
    (0x11135, 0x11135), (0x11148, 0x1114F), (0x11177, 0x1117F), (0x111E0, 0x111E0),
    (0x111F5, 0x111FF), (0x11212, 0x11212), (0x11242, 0x1127F), (0x11287, 0x11287),
    (0x11289, 0x11289), (0x1128E, 0x1128E), (0x1129E, 0x1129E), (0x112AA, 0x112AF),
    (0x112EB, 0x112EF), (0x112FA, 0x112FF), (0x11304, 0x11304), (0x1130D, 0x1130E),
    (0x11311, 0x11312), (0x11329, 0x11329), (0x11331, 0x11331), (0x11334, 0x11334),
    (0x1133A, 0x1133A), (0x11345, 0x11346), (0x11349, 0x1134A), (0x1134E, 0x1134F),
    (0x11351, 0x11356), (0x11358, 0x1135C), (0x11364, 0x11365), (0x1136D, 0x1136F),
    (0x11375, 0x113FF), (0x1145C, 0x1145C), (0x11462, 0x1147F), (0x114C8, 0x114CF),
    (0x114DA, 0x1157F), (0x115B6, 0x115B7), (0x115DE, 0x115FF), (0x11645, 0x1164F),
    (0x1165A, 0x1165F), (0x1166D, 0x1167F), (0x116BA, 0x116BF), (0x116CA, 0x116FF),
    (0x1171B, 0x1171C), (0x1172C, 0x1172F), (0x11747, 0x117FF), (0x1183C, 0x1189F),
    (0x118F3, 0x118FE), (0x11907, 0x11908), (0x1190A, 0x1190B), (0x11914, 0x11914),
    (0x11917, 0x11917), (0x11936, 0x11936), (0x11939, 0x1193A), (0x11947, 0x1194F),
    (0x1195A, 0x1199F), (0x119A8, 0x119A9), (0x119D8, 0x119D9), (0x119E5, 0x119FF),
    (0x11A48, 0x11A4F), (0x11AA3, 0x11AAF), (0x11AF9, 0x11AFF), (0x11B0A, 0x11BFF),
    (0x11C09, 0x11C09), (0x11C37, 0x11C37), (0x11C46, 0x11C4F), (0x11C6D, 0x11C6F),
    (0x11C90, 0x11C91), (0x11CA8, 0x11CA8), (0x11CB7, 0x11CFF), (0x11D07, 0x11D07),
    (0x11D0A, 0x11D0A), (0x11D37, 0x11D39), (0x11D3B, 0x11D3B), (0x11D3E, 0x11D3E),
    (0x11D48, 0x11D4F), (0x11D5A, 0x11D5F), (0x11D66, 0x11D66), (0x11D69, 0x11D69),
    (0x11D8F, 0x11D8F), (0x11D92, 0x11D92), (0x11D99, 0x11D9F), (0x11DAA, 0x11EDF),
    (0x11EF9, 0x11EFF), (0x11F11, 0x11F11), (0x11F3B, 0x11F3D), (0x11F5A, 0x11FAF),
    (0x11FB1, 0x11FBF), (0x11FF2, 0x11FFE), (0x1239A, 0x123FF), (0x1246F, 0x1246F),
    (0x12475, 0x1247F), (0x12544, 0x12F8F), (0x12FF3, 0x12FFF), (0x13430, 0x1343F),
    (0x13456, 0x143FF), (0x14647, 0x167FF), (0x16A39, 0x16A3F), (0x16A5F, 0x16A5F),
    (0x16A6A, 0x16A6D), (0x16ABF, 0x16ABF), (0x16ACA, 0x16ACF), (0x16AEE, 0x16AEF),
    (0x16AF6, 0x16AFF), (0x16B46, 0x16B4F), (0x16B5A, 0x16B5A), (0x16B62, 0x16B62),
    (0x16B78, 0x16B7C), (0x16B90, 0x16E3F), (0x16E9B, 0x16EFF), (0x16F4B, 0x16F4E),
    (0x16F88, 0x16F8E), (0x16FA0, 0x16FDF), (0x16FE5, 0x16FEF), (0x16FF2, 0x16FFF),
    (0x187F8, 0x187FF), (0x18CD6, 0x18CFF), (0x18D09, 0x1AFEF), (0x1AFF4, 0x1AFF4),
    (0x1AFFC, 0x1AFFC), (0x1AFFF, 0x1AFFF), (0x1B123, 0x1B131), (0x1B133, 0x1B14F),
    (0x1B153, 0x1B154), (0x1B156, 0x1B163), (0x1B168, 0x1B16F), (0x1B2FC, 0x1BBFF),
    (0x1BC6B, 0x1BC6F), (0x1BC7D, 0x1BC7F), (0x1BC89, 0x1BC8F), (0x1BC9A, 0x1BC9B),
    (0x1BCA0, 0x1CEFF), (0x1CF2E, 0x1CF2F), (0x1CF47, 0x1CF4F), (0x1CFC4, 0x1CFFF),
    (0x1D0F6, 0x1D0FF), (0x1D127, 0x1D128), (0x1D173, 0x1D17A), (0x1D1EB, 0x1D1FF),
    (0x1D246, 0x1D2BF), (0x1D2D4, 0x1D2DF), (0x1D2F4, 0x1D2FF), (0x1D357, 0x1D35F),
    (0x1D379, 0x1D3FF), (0x1D455, 0x1D455), (0x1D49D, 0x1D49D), (0x1D4A0, 0x1D4A1),
    (0x1D4A3, 0x1D4A4), (0x1D4A7, 0x1D4A8), (0x1D4AD, 0x1D4AD), (0x1D4BA, 0x1D4BA),
    (0x1D4BC, 0x1D4BC), (0x1D4C4, 0x1D4C4), (0x1D506, 0x1D506), (0x1D50B, 0x1D50C),
    (0x1D515, 0x1D515), (0x1D51D, 0x1D51D), (0x1D53A, 0x1D53A), (0x1D53F, 0x1D53F),
    (0x1D545, 0x1D545), (0x1D547, 0x1D549), (0x1D551, 0x1D551), (0x1D6A6, 0x1D6A7),
    (0x1D7CC, 0x1D7CD), (0x1DA8C, 0x1DA9A), (0x1DAA0, 0x1DAA0), (0x1DAB0, 0x1DEFF),
    (0x1DF1F, 0x1DF24), (0x1DF2B, 0x1DFFF), (0x1E007, 0x1E007), (0x1E019, 0x1E01A),
    (0x1E022, 0x1E022), (0x1E025, 0x1E025), (0x1E02B, 0x1E02F), (0x1E06E, 0x1E08E),
    (0x1E090, 0x1E0FF), (0x1E12D, 0x1E12F), (0x1E13E, 0x1E13F), (0x1E14A, 0x1E14D),
    (0x1E150, 0x1E28F), (0x1E2AF, 0x1E2BF), (0x1E2FA, 0x1E2FE), (0x1E300, 0x1E4CF),
    (0x1E4FA, 0x1E7DF), (0x1E7E7, 0x1E7E7), (0x1E7EC, 0x1E7EC), (0x1E7EF, 0x1E7EF),
    (0x1E7FF, 0x1E7FF), (0x1E8C5, 0x1E8C6), (0x1E8D7, 0x1E8FF), (0x1E94C, 0x1E94F),
    (0x1E95A, 0x1E95D), (0x1E960, 0x1EC70), (0x1ECB5, 0x1ED00), (0x1ED3E, 0x1EDFF),
    (0x1EE04, 0x1EE04), (0x1EE20, 0x1EE20), (0x1EE23, 0x1EE23), (0x1EE25, 0x1EE26),
    (0x1EE28, 0x1EE28), (0x1EE33, 0x1EE33), (0x1EE38, 0x1EE38), (0x1EE3A, 0x1EE3A),
    (0x1EE3C, 0x1EE41), (0x1EE43, 0x1EE46), (0x1EE48, 0x1EE48), (0x1EE4A, 0x1EE4A),
    (0x1EE4C, 0x1EE4C), (0x1EE50, 0x1EE50), (0x1EE53, 0x1EE53), (0x1EE55, 0x1EE56),
    (0x1EE58, 0x1EE58), (0x1EE5A, 0x1EE5A), (0x1EE5C, 0x1EE5C), (0x1EE5E, 0x1EE5E),
    (0x1EE60, 0x1EE60), (0x1EE63, 0x1EE63), (0x1EE65, 0x1EE66), (0x1EE6B, 0x1EE6B),
    (0x1EE73, 0x1EE73), (0x1EE78, 0x1EE78), (0x1EE7D, 0x1EE7D), (0x1EE7F, 0x1EE7F),
    (0x1EE8A, 0x1EE8A), (0x1EE9C, 0x1EEA0), (0x1EEA4, 0x1EEA4), (0x1EEAA, 0x1EEAA),
    (0x1EEBC, 0x1EEEF), (0x1EEF2, 0x1EFFF), (0x1F02C, 0x1F02F), (0x1F094, 0x1F09F),
    (0x1F0AF, 0x1F0B0), (0x1F0C0, 0x1F0C0), (0x1F0D0, 0x1F0D0), (0x1F0F6, 0x1F0FF),
    (0x1F1AE, 0x1F1E5), (0x1F203, 0x1F20F), (0x1F23C, 0x1F23F), (0x1F249, 0x1F24F),
    (0x1F252, 0x1F25F), (0x1F266, 0x1F2FF), (0x1F6D8, 0x1F6DB), (0x1F6ED, 0x1F6EF),
    (0x1F6FD, 0x1F6FF), (0x1F777, 0x1F77A), (0x1F7DA, 0x1F7DF), (0x1F7EC, 0x1F7EF),
    (0x1F7F1, 0x1F7FF), (0x1F80C, 0x1F80F), (0x1F848, 0x1F84F), (0x1F85A, 0x1F85F),
    (0x1F888, 0x1F88F), (0x1F8AE, 0x1F8AF), (0x1F8B2, 0x1F8FF), (0x1FA54, 0x1FA5F),
    (0x1FA6E, 0x1FA6F), (0x1FA7D, 0x1FA7F), (0x1FA89, 0x1FA8F), (0x1FABE, 0x1FABE),
    (0x1FAC6, 0x1FACD), (0x1FADC, 0x1FADF), (0x1FAE9, 0x1FAEF), (0x1FAF9, 0x1FAFF),
    (0x1FB93, 0x1FB93), (0x1FBCB, 0x1FBEF), (0x1FBFA, 0x1FFFF), (0x2A6E0, 0x2A6FF),
    (0x2B73A, 0x2B73F), (0x2B81E, 0x2B81F), (0x2CEA2, 0x2CEAF), (0x2EBE1, 0x2F7FF),
    (0x2FA1E, 0x2FFFF), (0x3134B, 0x3134F), (0x323B0, 0xE00FF), (0xE01F0, 0x10FFFF),
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pyjson::{PyDict, PyInt, PyValue};

    /// `contracts/golden/unicode_tables.txt` 解析結果（由 `gen_unicode_tables.py` 以 CPython 3.12.3 產生）。
    struct GoldenTables {
        space: Vec<(u32, u32)>,
        decimal_zero: Vec<u32>,
        digit: Vec<(u32, u32)>,
        nonprint: Vec<(u32, u32)>,
    }

    fn parse_token(tok: &str) -> (u32, u32) {
        let hex = |s: &str| {
            u32::from_str_radix(s.trim_start_matches("0x"), 16).expect("golden 碼點必須為十六進位")
        };
        match tok.split_once('-') {
            Some((lo, hi)) => (hex(lo), hex(hi)),
            None => (hex(tok), hex(tok)),
        }
    }

    fn golden_tables() -> GoldenTables {
        const TEXT: &str = include_str!("../../../contracts/golden/unicode_tables.txt");
        let mut out = GoldenTables {
            space: Vec::new(),
            decimal_zero: Vec::new(),
            digit: Vec::new(),
            nonprint: Vec::new(),
        };
        for line in TEXT
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
        {
            let mut parts = line.split(' ');
            let key = parts.next().expect("golden 行必須有鍵");
            let tokens: Vec<(u32, u32)> = parts.map(parse_token).collect();
            match key {
                "space" => out.space = tokens,
                "decimal_zero" => out.decimal_zero = tokens.iter().map(|&(z, _)| z).collect(),
                "digit" => out.digit = tokens,
                "nonprint" => out.nonprint = tokens,
                other => panic!("未知 golden 表鍵：{other}"),
            }
        }
        assert!(
            !out.space.is_empty() && !out.decimal_zero.is_empty(),
            "golden 表缺漏"
        );
        assert!(
            !out.digit.is_empty() && !out.nonprint.is_empty(),
            "golden 表缺漏"
        );
        out
    }

    /// 內嵌表與 CPython 產生的 golden 逐項相等（表漂移時此測試即失敗）。
    #[test]
    fn embedded_tables_equal_cpython_golden() {
        let t = golden_tables();
        assert_eq!(DECIMAL_ZEROS, t.decimal_zero.as_slice());
        assert_eq!(DIGIT_RANGES, t.digit.as_slice());
        assert_eq!(NONPRINT_RANGES, t.nonprint.as_slice());
    }

    /// 全部 Unicode 純量值（排除代理區，Rust `char` 不含）逐一比對 `isspace`、`isdigit`、`isprintable`、`decimal`。
    #[test]
    fn predicates_match_cpython_for_every_codepoint() {
        let t = golden_tables();
        let mut points: Vec<u32> = (0..=0x10_ffffu32).collect();
        if std::env::var("SW_COVERAGE_INSTRUMENTED").as_deref() == Ok("1") {
            points = (0..=0x7f).chain([0xd7ff, 0xd800, 0xdfff, 0xe000, 0x10ffff]).collect();
            for &(start, end) in t.space.iter().chain(&t.digit).chain(&t.nonprint) {
                points.extend([start.saturating_sub(1), start, end, end + 1]);
            }
            for &zero in &t.decimal_zero {
                points.extend([zero - 1, zero, zero + 9, zero + 10]);
            }
            let mut seed = 0x5eed_c053u64;
            for _ in 0..1024 {
                seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17;
                points.push((seed % 0x110000) as u32);
            }
            points.sort_unstable(); points.dedup();
            eprintln!("SW_COVERAGE_INSTRUMENTED: Unicode 屬性抽樣 {}", points.len());
        }
        for cp in points {
            let Some(c) = char::from_u32(cp) else {
                continue;
            };
            assert_eq!(
                py_is_space(c),
                in_ranges(&t.space, cp),
                "isspace U+{cp:04X}"
            );
            assert_eq!(
                py_isdigit(&c.to_string()),
                in_ranges(&t.digit, cp),
                "isdigit U+{cp:04X}"
            );
            assert_eq!(
                py_isprintable(c),
                !in_ranges(&t.nonprint, cp),
                "isprintable U+{cp:04X}"
            );
            let idx = t.decimal_zero.partition_point(|&z| z <= cp);
            let expected = (idx > 0 && cp - t.decimal_zero[idx - 1] <= 9)
                .then(|| cp - t.decimal_zero[idx - 1]);
            assert_eq!(decimal_value(c), expected, "decimal U+{cp:04X}");
        }
    }

    #[test]
    fn strip_and_bytes_strip_recorded_cases() {
        assert_eq!(py_strip("\u{3000}x\u{2028}"), "x");
        assert_eq!(py_strip("\x1c\x1dtest\x1f"), "test");
        assert_eq!(py_bytes_strip(b" \t\x1cx\x0b\x0c\n\r"), b"\x1cx");
        assert_eq!(py_bytes_strip(b"\x1c\x1d"), b"\x1c\x1d");
        assert_eq!(py_bytes_strip(b"   "), b"");
        assert_eq!(py_bytes_strip(b""), b"");
    }

    #[test]
    fn isdigit_recorded_cases() {
        assert!(py_isdigit("123"));
        assert!(py_isdigit("\u{b2}"));
        assert!(py_isdigit("٤٢"));
        assert!(!py_isdigit("1\u{bd}"));
        assert!(!py_isdigit("1a"));
        assert!(!py_isdigit(""));
    }

    #[test]
    fn splitlines_and_universal_newlines_recorded_cases() {
        assert_eq!(universal_newlines("a\r\nb\rc\nd"), "a\nb\nc\nd");
        assert_eq!(splitlines("a\u{2028}b\u{2029}c\r\n"), vec!["a", "b", "c"]);
        assert_eq!(py_len_chars("a\u{1f600}\u{e9}"), 3);
    }

    #[test]
    fn char_and_byte_index_conversion() {
        // a（1 B）、😀（4 B）、é（2 B）：共 7 B、3 個字元。
        let s = "a\u{1f600}\u{e9}";
        assert_eq!(char_index_to_byte(s, 0), 0);
        assert_eq!(char_index_to_byte(s, 2), 5);
        assert_eq!(char_index_to_byte(s, 3), 7);
        assert_eq!(char_index_to_byte(s, 99), 7);
        assert_eq!(byte_index_to_char(s, 0), 0);
        assert_eq!(byte_index_to_char(s, 5), 2);
        assert_eq!(byte_index_to_char(s, 7), 3);
        // 位移落在字元中間（呼叫端不應如此使用；字元邊界才有定義）：計入該字元，即向後取整至字元數。
        assert_eq!(byte_index_to_char(s, 3), 2);
    }

    #[test]
    fn py_truthy_matches_python_bool() {
        assert!(!py_truthy(&PyValue::Null));
        assert!(py_truthy(&PyValue::Bool(true)));
        assert!(!py_truthy(&PyValue::Int(PyInt::Small(0))));
        assert!(py_truthy(&PyValue::Int(PyInt::Small(-1))));
        assert!(!py_truthy(&PyValue::Float(0.0)));
        assert!(!py_truthy(&PyValue::Float(-0.0)));
        assert!(py_truthy(&PyValue::Float(f64::NAN)));
        assert!(!py_truthy(&PyValue::Str(String::new())));
        assert!(py_truthy(&PyValue::Str("0".into())));
        assert!(!py_truthy(&PyValue::List(Vec::new())));
        assert!(py_truthy(&PyValue::List(vec![PyValue::Null])));
        assert!(!py_truthy(&PyValue::Dict(PyDict::new())));
    }

    #[test]
    fn sha256_hex_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    /// `int()` 位數上限 4300（CPython 3.12.3 實測）：含前導零、Unicode 數字計入；底線與正負號不計入。
    #[test]
    fn int_digit_limit_matches_cpython() {
        assert!(matches!(
            py_int_parse(&"9".repeat(4300)),
            Some(PyInt::Big(_))
        ));
        assert_eq!(py_int_parse(&"9".repeat(4301)), None);
        assert_eq!(py_int_parse(&format!("+{}", "9".repeat(4301))), None);
        assert_eq!(py_int_parse(&"0".repeat(4301)), None);
        assert_eq!(py_int_parse(&"0".repeat(4300)), Some(PyInt::Small(0)));
        assert_eq!(py_int_parse(&"\u{664}".repeat(4301)), None);
        assert!(py_int_parse(&"\u{664}".repeat(4300)).is_some());
        assert!(py_int_parse(&format!("{}1", "1_".repeat(4299))).is_some());
        assert!(py_int_parse(&format!("-{}", "9".repeat(4300))).is_some());
        assert!(py_int_parse(&format!(" {} ", "9".repeat(4300))).is_some());
    }

    /// CPython `repr(str)` 對 Zs／Zl／Zp 與 Cf 的跳脫形式（實測）。
    #[test]
    fn repr_str_separator_escapes_recorded_cases() {
        assert_eq!(py_repr_str("\u{2028}"), "'\\u2028'");
        assert_eq!(py_repr_str("\u{2029}"), "'\\u2029'");
        assert_eq!(py_repr_str("\u{3000}"), "'\\u3000'");
        assert_eq!(py_repr_str("\u{a0}"), "'\\xa0'");
        assert_eq!(py_repr_str("\u{85}"), "'\\x85'");
        assert_eq!(py_repr_str("\u{ad}"), "'\\xad'");
        assert_eq!(py_repr_str("é"), "'é'");
    }

    #[test]
    fn cleaned_marks_follow_the_characters_that_survive() {
        for (text, marks, cleaned, expected) in [
            ("a b", vec![1], "a b", vec![1]),
            ("\x1b[31ma b\x1b[0m c", vec![6, 12], "a b c", vec![1, 3]),
            // 被退格刪掉的字元連同標記消失；後面補上的字元沒有標記。
            ("a \x08 b", vec![1], "a b", vec![]),
            ("a \x08 b", vec![3], "a b", vec![1]),
            // 標記落在控制序列內：不得留給後面的字元。
            ("\x1b]0;t t\x07 b", vec![5], " b", vec![]),
            ("中 🙂\x07 \x7f\n", vec![1, 4, 6], "中 🙂\n", vec![1, 3]),
        ] {
            let mut actual = marks;
            assert_eq!(clean_controls_with_marks(text, &mut actual), cleaned, "{text:?}");
            assert_eq!(cleaned, clean_text(text), "{text:?}");
            assert_eq!(actual, expected, "{text:?}");
        }
    }

    #[test]
    fn clean_text_with_source_ranges_matches_text_and_byte_ranges_systematically() {
        let explicit: &[(&str, &str, &[std::ops::Range<usize>])] = &[
            ("A\x1b[31mB", "AB", &[0..1, 6..7]),
            ("A\x07é", "Aé", &[0..1, 2..4]),
            ("ab\x08c", "ac", &[0..1, 3..4]),
            ("ab\x7fc", "ac", &[0..1, 3..4]),
            ("A \r \x08", "A ", &[0..1, 1..2]),
            ("A \r\x08 ", "A ", &[0..1, 4..5]),
            ("a\rb", "ab", &[0..1, 2..3]),
            ("a\r\nb", "a\nb", &[0..1, 1..3, 3..4]),
            ("é😀z", "é😀z", &[0..2, 2..6, 6..7]),
            (
                "é\x1b[31mA\x07b\x08😀\x7fC\rD\r\nE\rZ",
                "éACD\nEZ",
                &[0..2, 7..8, 16..17, 18..19, 19..21, 21..22, 23..24],
            ),
            ("x\x1b]0;title\x07y", "xy", &[0..1, 11..12]),
        ];

        #[derive(Clone)]
        struct ExpectedChar {
            ch: char,
            source: std::ops::Range<usize>,
        }

        // 獨立依 raw char_indices 建立正規化來源，再逐字元套用清理規則；不讀取 API 回傳值，
        // 因而可辨識重複字元被移除後仍映射到錯誤來源位置的情形。
        fn expected_model(raw: &str) -> (String, Vec<std::ops::Range<usize>>) {
            fn ansi_end(text: &str, start: usize) -> Option<usize> {
                let bytes = text.as_bytes();
                if bytes.get(start) != Some(&0x1b) {
                    return None;
                }
                match *bytes.get(start + 1)? {
                    b'[' => {
                        let mut i = start + 2;
                        while bytes.get(i).is_some_and(|b| {
                            b.is_ascii_digit() || matches!(b, b';' | b'?')
                        }) {
                            i += 1;
                        }
                        bytes
                            .get(i)
                            .is_some_and(u8::is_ascii_alphabetic)
                            .then_some(i + 1)
                    }
                    b']' => {
                        let mut i = start + 2;
                        let mut last_st = None;
                        while i < bytes.len() {
                            if bytes[i] == 0x07 {
                                return Some(i + 1);
                            }
                            if bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\') {
                                last_st = Some(i + 2);
                            }
                            i += 1;
                        }
                        last_st
                    }
                    _ => None,
                }
            }

            let mut normalized = Vec::<ExpectedChar>::new();
            let mut input = raw.char_indices().peekable();
            while let Some((start, ch)) = input.next() {
                let end = start + ch.len_utf8();
                if ch == '\r' {
                    if let Some(&(next_start, '\n')) = input.peek() {
                        input.next();
                        normalized.push(ExpectedChar {
                            ch: '\n',
                            source: start..next_start + 1,
                        });
                    }
                    continue;
                }
                normalized.push(ExpectedChar {
                    ch,
                    source: start..end,
                });
            }
            let normalized_text: String = normalized.iter().map(|item| item.ch).collect();
            let mut output = Vec::<char>::new();
            let mut sources = Vec::<std::ops::Range<usize>>::new();
            let mut unit = 0usize;
            let mut byte = 0usize;
            while byte < normalized_text.len() {
                if let Some(end) = ansi_end(&normalized_text, byte) {
                    let skipped = normalized_text[byte..end].chars().count();
                    unit += skipped;
                    byte = end;
                    continue;
                }
                let item = &normalized[unit];
                unit += 1;
                byte += item.ch.len_utf8();
                match item.ch {
                    '\u{08}' | '\u{7f}' => {
                        output.pop();
                        sources.pop();
                    }
                    '\u{07}' => {}
                    ch => {
                        output.push(ch);
                        sources.push(item.source.clone());
                    }
                }
            }
            (output.into_iter().collect(), sources)
        }

        fn verify(raw: &str) {
            let (actual, sources) = clean_text_with_source_ranges(raw);
            assert_eq!(actual, clean_text(raw), "cleaned text differs for {raw:?}");
            let (expected_text, expected_sources) = expected_model(raw);
            assert_eq!(actual, expected_text, "independent model text for {raw:?}");
            assert_eq!(sources, expected_sources, "independent source model for {raw:?}");
            let chars: Vec<char> = actual.chars().collect();
            assert_eq!(chars.len(), sources.len(), "range count for {raw:?}");
            let mut previous_end = 0;
            for (ch, source) in chars.iter().zip(&sources) {
                assert!(source.start >= previous_end, "overlapping source ranges for {raw:?}: {sources:?}");
                assert!(source.start < source.end && source.end <= raw.len(), "invalid source range for {raw:?}: {source:?}");
                assert!(raw.is_char_boundary(source.start) && raw.is_char_boundary(source.end), "range splits UTF-8 for {raw:?}: {source:?}");
                let original = &raw[source.clone()];
                assert!(
                    original == ch.to_string() || (*ch == '\n' && matches!(original, "\n" | "\r\n")),
                    "output {ch:?} maps to unexpected original bytes {original:?} at {source:?} in {raw:?}"
                );
                previous_end = source.end;
            }
        }

        for (raw, expected, ranges) in explicit {
            let (actual, actual_ranges) = clean_text_with_source_ranges(raw);
            assert_eq!(&actual, expected, "cleaned text for {raw:?}");
            assert_eq!(&actual, &clean_text(raw), "clean_text equivalence for {raw:?}");
            assert_eq!(&actual_ranges, ranges, "source byte ranges for {raw:?}");
            verify(raw);
        }

        // 有界組合交錯 ANSI、BEL、BS、DEL、CR、LF、CRLF 與多位元組字元，避免只覆蓋手選排列。
        fn enumerate(atoms: &[&str], remaining: usize, current: &mut String) {
            verify(current);
            if remaining == 0 {
                return;
            }
            for atom in atoms {
                let previous_len = current.len();
                current.push_str(atom);
                enumerate(atoms, remaining - 1, current);
                current.truncate(previous_len);
            }
        }
        let atoms = [
            "A", " ", "é", "😀", "\x07", "\x08", "\x7f", "\r", "\n", "\r\n", "\x1b[31m",
            "\x1b]0;t\x07",
        ];
        enumerate(&atoms, 3, &mut String::new());
    }
}

/// Python 例外的 RPC 邊界表示（Slice 2.1 Task 0c；紅燈階段骨架）。
///
/// framing 轉 `EXCEPTION` 時 `message` 即 `str(exc)`；`Display` 輸出 `message`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PyErr {
    pub message: String,
}

impl PyErr {
    /// Python `ValueError(msg)`。
    pub fn value_error(msg: impl Into<String>) -> PyErr {
        PyErr {
            message: msg.into(),
        }
    }
}

impl std::fmt::Display for PyErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

// ---------------------------------------------------------------------------
// Slice 2.1 Task 0c 符號（上游補齊；Task 0 只凍結簽章，本體由 Task 0c 實作）。
// ---------------------------------------------------------------------------

/// `shlex.split` 失敗（引號未閉合等）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShlexError {
    pub message: String,
}

/// RPC 參數的 bool 強制轉換（Python 真值語意；`"yes"`、`"0"`、`0`、`null`）。
pub fn coerce_rpc_bool(v: &crate::pyjson::PyValue) -> bool {
    use crate::pyjson::{PyInt, PyValue};

    match v {
        PyValue::Null => false,
        PyValue::Bool(value) => *value,
        PyValue::Int(PyInt::Small(value)) => *value != 0,
        PyValue::Int(PyInt::Big(value)) => value != "0" && !value.is_empty(),
        PyValue::Str(value) => matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        other => other.is_truthy(),
    }
}

/// Python 3 `round(x, ndigits)`（banker's rounding）。
pub fn py_round(x: f64, ndigits: i32) -> f64 {
    if !x.is_finite() || ndigits > 308 {
        return x;
    }
    if ndigits < -308 {
        return if x.is_sign_negative() { -0.0 } else { 0.0 };
    }
    if ndigits >= 0 {
        return format!("{:.*}", ndigits as usize, x)
            .parse::<f64>()
            .unwrap_or(x);
    }
    let scale = 10f64.powi(-ndigits);
    let rounded = format!("{:.0}", x / scale)
        .parse::<f64>()
        .unwrap_or(x / scale);
    rounded * scale
}

/// `datetime.now(timezone.utc).isoformat()`（微秒；`.000000` 省略）。
pub fn iso_utc_now(unix_us: i64) -> String {
    let parts = calendar_time(unix_us, 0);
    let mut out = format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        parts.year, parts.month, parts.day, parts.hour, parts.minute, parts.second
    );
    if parts.microsecond != 0 {
        let _ = write!(out, ".{:06}", parts.microsecond);
    }
    out.push_str("+00:00");
    out
}

/// `time.strftime(fmt, time.gmtime(...))`。
pub fn strftime_utc(unix_us: i64, fmt: &str) -> String {
    format_strftime(calendar_time(unix_us, 0), fmt)
}

/// `time.strftime(fmt, time.localtime(...))`（`offset_s` 為本地 UTC offset）。
pub fn strftime_local(unix_us: i64, offset_s: i32, fmt: &str) -> String {
    format_strftime(calendar_time(unix_us, offset_s), fmt)
}

/// `uuid.uuid4().hex`（隨機來源由呼叫端注入）。
pub fn uuid4_hex(rng: &mut dyn FnMut(&mut [u8])) -> String {
    let bytes = uuid4_bytes(rng);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `str(uuid.uuid4())`（含連字號）。
pub fn uuid4_dashed(rng: &mut dyn FnMut(&mut [u8])) -> String {
    let hex = uuid4_hex(rng);
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// WAL mirror 的可列印化規則。
pub fn to_printable(bytes: &[u8]) -> String {
    to_printable_cow(bytes).into_owned()
}

/// console 文字清理（`clean_text`，Python 基線）。
pub fn clean_text(text: &str) -> String {
    clean_text_cow(text).into_owned()
}

/// 清理 console 文字並保留每個輸出字元在原始 UTF-8 中的來源範圍。
///
/// ANSI 序列與 BEL 不產生輸出；backspace／DEL 會同時移除最後一個輸出字元及其來源；
/// CRLF 產生的 LF 對應整個原始 CRLF 範圍，孤立 CR 則不產生輸出。
pub fn clean_text_with_source_ranges(text: &str) -> (String, Vec<Range<usize>>) {
    if text.is_ascii()
        && !text.contains('\u{1b}') && !text.contains('\u{07}')
        && !text.contains('\u{08}') && !text.contains('\u{7f}')
    {
        return ascii_source_ranges(text);
    }
    let mut normalized = String::with_capacity(text.len());
    let mut normalized_sources = Vec::with_capacity(text.chars().count());
    let mut needs_cleaning = false;
    let mut input = text.char_indices().peekable();
    while let Some((start, ch)) = input.next() {
        let end = start + ch.len_utf8();
        if ch == '\r' {
            if let Some(&(next_start, '\n')) = input.peek() {
                input.next();
                normalized.push('\n');
                normalized_sources.push(start..next_start + 1);
            }
            continue;
        }
        needs_cleaning |= matches!(ch, '\u{1b}' | '\u{07}' | '\u{08}' | '\u{7f}');
        normalized.push(ch);
        normalized_sources.push(start..end);
    }

    // CRLF 與來源座標已在第一輪完成；沒有終端控制字元時直接沿用這兩份結果。
    if !needs_cleaning {
        return (normalized, normalized_sources);
    }

    let mut out = String::with_capacity(normalized.len());
    let mut sources = Vec::with_capacity(normalized_sources.len());
    let mut index = 0;
    let mut source_index = 0;
    while index < normalized.len() {
        if let Some(end) = ansi_sequence_end(&normalized, index, AnsiMode::CleanText) {
            source_index += normalized[index..end].chars().count();
            index = end;
            continue;
        }
        let ch = normalized[index..].chars().next().expect("字元邊界");
        index += ch.len_utf8();
        let source = normalized_sources[source_index].clone();
        source_index += 1;
        match ch {
            '\u{08}' | '\u{7f}' => {
                out.pop();
                sources.pop();
            }
            '\u{07}' => {}
            _ => {
                out.push(ch);
                sources.push(source);
            }
        }
    }
    (out, sources)
}

/// ASCII 的字元座標就是位元組座標，僅在 CR 邊界分段複製及建立來源範圍。
#[inline(never)]
fn ascii_source_ranges(text: &str) -> (String, Vec<Range<usize>>) {
    if text.bytes().all(|byte| byte == b'\r') {
        return (String::new(), Vec::new());
    }
    let mut normalized = String::with_capacity(text.len());
    let mut sources = Vec::with_capacity(text.len());
    let mut start = 0;
    while let Some(offset) = text[start..].find('\r') {
        let cr = start + offset;
        normalized.push_str(&text[start..cr]);
        sources.extend((start..cr).map(|i| i..i + 1));
        start = cr + 1;
        if text.as_bytes().get(start) == Some(&b'\n') {
            normalized.push('\n');
            sources.push(cr..cr + 2);
            start += 1;
        }
    }
    normalized.push_str(&text[start..]);
    sources.extend((start..text.len()).map(|i| i..i + 1));
    (normalized, sources)
}

/// 對已移除 CR 的文字做 [`clean_text`] 的終端控制清理，並把 `marks`（遞增的字元位置）換算成輸出座標。
/// 被控制序列或退格刪掉的字元，其位置一併移除。只記少數字元的來源時用它，不必為每個字元配置來源範圍。
pub fn clean_controls_with_marks(normalized: &str, marks: &mut Vec<usize>) -> String {
    let mut pending = std::mem::take(marks).into_iter().peekable();
    let mut out = String::with_capacity(normalized.len());
    let (mut index, mut position, mut written) = (0usize, 0usize, 0usize);
    while let Some(ch) = normalized[index..].chars().next() {
        while pending.next_if(|at| *at < position).is_some() {}
        if let Some(end) = ansi_sequence_end(normalized, index, AnsiMode::CleanText) {
            position += normalized[index..end].chars().count();
            index = end;
            continue;
        }
        let marked = pending.next_if_eq(&position).is_some();
        index += ch.len_utf8();
        position += 1;
        match ch {
            '\u{08}' | '\u{7f}' => {
                if out.pop().is_some() {
                    written -= 1;
                    if marks.last() == Some(&written) {
                        marks.pop();
                    }
                }
            }
            '\u{07}' => {}
            _ => {
                out.push(ch);
                if marked {
                    marks.push(written);
                }
                written += 1;
            }
        }
    }
    out
}

/// 移除 ANSI escape 序列（Python 基線 regex 語意）。
pub fn strip_ansi(text: &str) -> String {
    strip_ansi_cow(text).into_owned()
}

/// 非 strict Base64 解碼的 padding 錯誤。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum B64Error {
    /// 有效資料字元數除以四餘一。
    InvalidDataCharacters(usize),
    /// padding 缺漏或不完整。
    IncorrectPadding,
}

impl std::fmt::Display for B64Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            B64Error::InvalidDataCharacters(count) => write!(
                f,
                "Invalid base64-encoded string: number of data characters ({count}) cannot be 1 more than a multiple of 4"
            ),
            B64Error::IncorrectPadding => f.write_str("Incorrect padding"),
        }
    }
}

impl std::error::Error for B64Error {}

/// `binascii.a2b_base64` 非 strict 版本：忽略非法字元，但保留 Python 的 padding 錯誤。
pub fn a2b_base64_lenient(input: &[u8]) -> Result<Vec<u8>, B64Error> {
    let mut values = Vec::new();
    let mut padding_started = false;
    let mut padding_count = 0usize;
    let mut padding_complete = false;
    for &byte in input {
        if padding_complete {
            break;
        }
        if let Some(value) = base64_value(byte) {
            if padding_started {
                return Err(B64Error::IncorrectPadding);
            }
            values.push(value);
        } else if byte == b'=' {
            if padding_started {
                padding_count += 1;
            } else {
                let remainder = values.len() % 4;
                if values.is_empty() || remainder == 1 {
                    continue;
                }
                padding_started = true;
                padding_count = 1;
            }
            let required = match values.len() % 4 {
                2 => 2,
                3 | 0 => 1,
                _ => unreachable!("餘數 1 的等號不會開始 padding"),
            };
            padding_complete = padding_count >= required;
        }
    }
    let remainder = values.len() % 4;
    if remainder == 1 {
        return Err(B64Error::InvalidDataCharacters(values.len()));
    }
    if (padding_started && !padding_complete) || (!padding_started && remainder != 0) {
        return Err(B64Error::IncorrectPadding);
    }
    let mut out = Vec::with_capacity(values.len() * 3 / 4);
    let mut chunks = values.chunks_exact(4);
    for group in &mut chunks {
        out.push((group[0] << 2) | (group[1] >> 4));
        out.push((group[1] << 4) | (group[2] >> 2));
        out.push((group[2] << 6) | group[3]);
    }
    match chunks.remainder() {
        [a, b] => out.push((a << 2) | (b >> 4)),
        [a, b, c] => {
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        }
        _ => {}
    }
    Ok(out)
}

/// `base64.b64encode(...).decode()`。
pub fn b2a_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0];
        let b = *chunk.get(1).unwrap_or(&0);
        let c = *chunk.get(2).unwrap_or(&0);
        out.extend_from_slice(&[
            TABLE[(a >> 2) as usize],
            TABLE[(((a & 0x03) << 4) | (b >> 4)) as usize],
            if chunk.len() > 1 { TABLE[(((b & 0x0f) << 2) | (c >> 6)) as usize] } else { b'=' },
            if chunk.len() > 2 { TABLE[(c & 0x3f) as usize] } else { b'=' },
        ]);
    }
    String::from_utf8(out).expect("base64 僅含 ASCII")
}

/// X1：C6 前的逐字元 base64，僅供對照。
#[cfg(feature = "test-fakes")]
pub fn reference_b2a_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0];
        let b = *chunk.get(1).unwrap_or(&0);
        let c = *chunk.get(2).unwrap_or(&0);
        out.push(TABLE[(a >> 2) as usize] as char);
        out.push(TABLE[(((a & 0x03) << 4) | (b >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(((b & 0x0f) << 2) | (c >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(c & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// `shlex.quote`（09 §4.3 逐字）。
pub fn shlex_quote(text: &str) -> String {
    if text.is_empty() {
        return "''".to_string();
    }
    if text
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&byte))
    {
        return text.to_string();
    }
    format!("'{}'", text.replace('\'', "'\"'\"'"))
}

/// `shlex.split`（POSIX 模式）。
pub fn shlex_split(text: &str) -> Result<Vec<String>, ShlexError> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Quote {
        None,
        Single,
        Double,
    }

    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut quote = Quote::None;
    let mut started = false;
    let mut escaped = false;
    for ch in text.chars() {
        if escaped {
            if quote == Quote::Double {
                if ch == '\n' {
                    token.push('\\');
                    token.push('\n');
                } else if matches!(ch, '\\' | '"') {
                    token.push(ch);
                } else {
                    token.push('\\');
                    token.push(ch);
                }
            } else {
                token.push(ch);
            }
            started = true;
            escaped = false;
            continue;
        }
        match quote {
            Quote::Single => {
                if ch == '\'' {
                    quote = Quote::None;
                } else {
                    token.push(ch);
                }
                started = true;
            }
            Quote::Double => match ch {
                '"' => quote = Quote::None,
                '\\' => escaped = true,
                _ => token.push(ch),
            },
            Quote::None => match ch {
                '\'' => {
                    quote = Quote::Single;
                    started = true;
                }
                '"' => {
                    quote = Quote::Double;
                    started = true;
                }
                '\\' => {
                    escaped = true;
                }
                ' ' | '\t' | '\r' | '\n' => {
                    if started {
                        tokens.push(std::mem::take(&mut token));
                        started = false;
                    }
                }
                _ => {
                    token.push(ch);
                    started = true;
                }
            },
        }
    }
    if escaped {
        return Err(ShlexError {
            message: "No escaped character".to_string(),
        });
    }
    if quote != Quote::None {
        return Err(ShlexError {
            message: "No closing quotation".to_string(),
        });
    }
    if started {
        tokens.push(token);
    }
    Ok(tokens)
}

/// `shlex.shlex(..., posix=True, punctuation_chars=True)` 且 `commenters=""`。
///
/// Python 預設 punctuation 字元為 `();<>|&`；連續字元會形成單一 token，
/// 引號與反斜線仍依 POSIX `shlex` 規則處理。
pub fn shlex_split_punctuation(text: &str) -> Result<Vec<String>, ShlexError> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Quote {
        None,
        Single,
        Double,
    }

    fn flush_word(tokens: &mut Vec<String>, token: &mut String, started: &mut bool) {
        if *started {
            tokens.push(std::mem::take(token));
            *started = false;
        }
    }

    fn flush_punctuation(tokens: &mut Vec<String>, punctuation: &mut String) {
        if !punctuation.is_empty() {
            tokens.push(std::mem::take(punctuation));
        }
    }

    let mut tokens = Vec::new();
    let mut token = String::new();
    let mut punctuation = String::new();
    let mut quote = Quote::None;
    let mut started = false;
    let mut escaped = false;

    for ch in text.chars() {
        if escaped {
            if quote == Quote::Double {
                if ch == '\n' {
                    token.push('\\');
                    token.push('\n');
                } else if matches!(ch, '\\' | '"') {
                    token.push(ch);
                } else {
                    token.push('\\');
                    token.push(ch);
                }
            } else {
                token.push(ch);
            }
            started = true;
            escaped = false;
            continue;
        }

        match quote {
            Quote::Single => {
                if ch == '\'' {
                    quote = Quote::None;
                } else {
                    token.push(ch);
                }
                started = true;
            }
            Quote::Double => match ch {
                '"' => quote = Quote::None,
                '\\' => escaped = true,
                _ => token.push(ch),
            },
            Quote::None => match ch {
                '\'' => {
                    flush_punctuation(&mut tokens, &mut punctuation);
                    quote = Quote::Single;
                    started = true;
                }
                '"' => {
                    flush_punctuation(&mut tokens, &mut punctuation);
                    quote = Quote::Double;
                    started = true;
                }
                '\\' => {
                    flush_punctuation(&mut tokens, &mut punctuation);
                    escaped = true;
                }
                ' ' | '\t' | '\r' | '\n' => {
                    flush_punctuation(&mut tokens, &mut punctuation);
                    flush_word(&mut tokens, &mut token, &mut started);
                }
                ';' | '(' | ')' | '<' | '>' | '|' | '&' => {
                    flush_word(&mut tokens, &mut token, &mut started);
                    punctuation.push(ch);
                }
                _ => {
                    flush_punctuation(&mut tokens, &mut punctuation);
                    token.push(ch);
                    started = true;
                }
            },
        }
    }

    if escaped {
        return Err(ShlexError {
            message: "No escaped character".to_string(),
        });
    }
    if quote != Quote::None {
        return Err(ShlexError {
            message: "No closing quotation".to_string(),
        });
    }
    flush_punctuation(&mut tokens, &mut punctuation);
    flush_word(&mut tokens, &mut token, &mut started);
    Ok(tokens)
}

fn uuid4_bytes(rng: &mut dyn FnMut(&mut [u8])) -> [u8; 16] {
    let mut bytes = [0; 16];
    rng(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    bytes
}

fn base64_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum AnsiMode {
    CleanText,
    StripAnsi,
}

fn ansi_sequence_end(text: &str, start: usize, mode: AnsiMode) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(start) != Some(&0x1b) {
        return None;
    }
    let next = *bytes.get(start + 1)?;
    if next == b'[' {
        let mut i = start + 2;
        match mode {
            AnsiMode::CleanText => {
                while bytes
                    .get(i)
                    .is_some_and(|b| b.is_ascii_digit() || matches!(b, b';' | b'?'))
                {
                    i += 1;
                }
                if bytes.get(i).is_some_and(u8::is_ascii_alphabetic) {
                    return Some(i + 1);
                }
            }
            AnsiMode::StripAnsi => {
                while bytes.get(i).is_some_and(|b| (0x30..=0x3f).contains(b)) {
                    i += 1;
                }
                while bytes.get(i).is_some_and(|b| (0x20..=0x2f).contains(b)) {
                    i += 1;
                }
                if bytes.get(i).is_some_and(|b| (0x40..=0x7e).contains(b)) {
                    return Some(i + 1);
                }
            }
        }
        return None;
    }
    if next == b']' {
        let mut i = start + 2;
        let mut last_string_terminator = None;
        while i < bytes.len() {
            if bytes[i] == 0x07 {
                return Some(i + 1);
            }
            if matches!(mode, AnsiMode::CleanText)
                && bytes[i] == 0x1b
                && bytes.get(i + 1) == Some(&b'\\')
            {
                last_string_terminator = Some(i + 2);
            }
            i += 1;
        }
        return match mode {
            AnsiMode::CleanText => last_string_terminator,
            AnsiMode::StripAnsi => Some(start + 2),
        };
    }
    if matches!(mode, AnsiMode::StripAnsi) && (b'@'..=b'Z').contains(&next) {
        return Some(start + 2);
    }
    if matches!(mode, AnsiMode::StripAnsi) && (b'\\'..=b'_').contains(&next) {
        return Some(start + 2);
    }
    None
}

#[derive(Clone, Copy)]
struct CalendarTime {
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    microsecond: i64,
    weekday_sun: i64,
    yearday: i64,
}

fn calendar_time(unix_us: i64, offset_s: i32) -> CalendarTime {
    let second = unix_us
        .div_euclid(1_000_000)
        .saturating_add(i64::from(offset_s));
    let microsecond = unix_us.rem_euclid(1_000_000);
    let days = second.div_euclid(86_400);
    let day_seconds = second.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    CalendarTime {
        year,
        month,
        day,
        hour: day_seconds / 3_600,
        minute: day_seconds / 60 % 60,
        second: day_seconds % 60,
        microsecond,
        weekday_sun: (days + 4).rem_euclid(7),
        yearday: days - days_from_civil(year, 1, 1) + 1,
    }
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 }.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_part + 2) / 5 + 1;
    let month = month_part + if month_part < 10 { 3 } else { -9 };
    year += if month <= 2 { 1 } else { 0 };
    (year, month, day)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 }.div_euclid(400);
    let year_of_era = year - era * 400;
    let month = month + if month > 2 { -3 } else { 9 };
    let day_of_year = (153 * month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn format_strftime(parts: CalendarTime, fmt: &str) -> String {
    const WEEKDAYS: [&str; 7] = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    const WEEKDAYS_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    const MONTHS_SHORT: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];

    let mut out = String::with_capacity(fmt.len() + 24);
    let mut chars = fmt.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        let Some(specifier) = chars.next() else {
            out.push('%');
            break;
        };
        let week_day = parts.weekday_sun as usize;
        let month = parts.month.saturating_sub(1).clamp(0, 11) as usize;
        let iso_weekday = (parts.weekday_sun + 6).rem_euclid(7) + 1;
        let year_day_zero = parts.yearday - 1;
        let iso_thursday = days_from_civil(parts.year, parts.month, parts.day) + (4 - iso_weekday);
        let (iso_year, _, _) = civil_from_days(iso_thursday);
        let jan4 = days_from_civil(iso_year, 1, 4);
        let jan4_weekday = (jan4 + 3).rem_euclid(7);
        let iso_week1_monday = jan4 - jan4_weekday;
        let current_day = days_from_civil(parts.year, parts.month, parts.day);
        let iso_week = (current_day - iso_week1_monday).div_euclid(7) + 1;
        let value = match specifier {
            '%' => "%".to_string(),
            'a' => WEEKDAYS_SHORT[week_day].to_string(),
            'A' => WEEKDAYS[week_day].to_string(),
            'b' | 'h' => MONTHS_SHORT[month].to_string(),
            'B' => MONTHS[month].to_string(),
            'c' => format!(
                "{} {} {:2} {:02}:{:02}:{:02} {:04}",
                WEEKDAYS_SHORT[week_day],
                MONTHS_SHORT[month],
                parts.day,
                parts.hour,
                parts.minute,
                parts.second,
                parts.year
            ),
            'C' => format!("{:02}", parts.year.div_euclid(100)),
            'd' => format!("{:02}", parts.day),
            'D' => format!(
                "{:02}/{:02}/{:02}",
                parts.month,
                parts.day,
                parts.year.rem_euclid(100)
            ),
            'e' => format!("{:2}", parts.day),
            'F' => format!("{:04}-{:02}-{:02}", parts.year, parts.month, parts.day),
            'g' => format!("{:02}", iso_year.rem_euclid(100)),
            'G' => format!("{:04}", iso_year),
            'H' => format!("{:02}", parts.hour),
            'I' => format!(
                "{:02}",
                if parts.hour % 12 == 0 {
                    12
                } else {
                    parts.hour % 12
                }
            ),
            'j' => format!("{:03}", parts.yearday),
            'k' => format!("{:2}", parts.hour),
            'l' => format!(
                "{:2}",
                if parts.hour % 12 == 0 {
                    12
                } else {
                    parts.hour % 12
                }
            ),
            'm' => format!("{:02}", parts.month),
            'M' => format!("{:02}", parts.minute),
            'n' => "\n".to_string(),
            'p' => if parts.hour < 12 { "AM" } else { "PM" }.to_string(),
            'r' => format!(
                "{:02}:{:02}:{:02} {}",
                if parts.hour % 12 == 0 {
                    12
                } else {
                    parts.hour % 12
                },
                parts.minute,
                parts.second,
                if parts.hour < 12 { "AM" } else { "PM" }
            ),
            'R' => format!("{:02}:{:02}", parts.hour, parts.minute),
            'S' => format!("{:02}", parts.second),
            't' => "\t".to_string(),
            'T' | 'X' => format!("{:02}:{:02}:{:02}", parts.hour, parts.minute, parts.second),
            'u' => iso_weekday.to_string(),
            'U' => format!("{:02}", (year_day_zero + 7 - parts.weekday_sun) / 7),
            'V' => format!("{:02}", iso_week),
            'w' => parts.weekday_sun.to_string(),
            'W' => format!(
                "{:02}",
                (year_day_zero + 7 - ((parts.weekday_sun + 6) % 7)) / 7
            ),
            'x' => format!(
                "{:02}/{:02}/{:02}",
                parts.month,
                parts.day,
                parts.year.rem_euclid(100)
            ),
            'y' => format!("{:02}", parts.year.rem_euclid(100)),
            'Y' => format!("{:04}", parts.year),
            'z' => "+0000".to_string(),
            'Z' => "GMT".to_string(),
            _ => format!("%{specifier}"),
        };
        out.push_str(&value);
    }
    out
}
