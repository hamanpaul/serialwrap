//! WAL 有界讀取（issue 272，rulings v053「WAL 讀取」W1～W10）。
//!
//! 對外結果與 0.5.2 的整檔讀法逐位元組相同，只改讀法：
//! - 單行快速分類器：只接受嚴格的 JSON 子集，其餘一律退回 0.5.2 的完整解析（`decode_utf8_replace`＋`py_strip`＋`loads`）。
//!   快速路徑只用來「排除」不相關的列與取得 seq；凡是會被選入結果、或決定 `truncated` 的列，一律再以完整解析確認。
//! - 往前／往後的固定大小分塊讀取器（W1、W2、W4）。
//! - 寫入端維護的稀疏位移索引（W2、W3）。索引只是提示：查詢端以檔案身分、長度、第一列、索引位置那一列與記錄長度
//!   之前的尾端驗證，任何一項不符就放棄索引、從檔頭串流掃描（W5、W8、W9）。驗證全部在讀取端，不增加寫入成本；
//!   外部原地改寫中間的列而上述各項都不變時不保證察覺（W10）。

use sw_pal::{FileIdentity, PalResult, WalFs, WalReadFile};
use sw_proto::pycompat::{decode_utf8_replace, py_strip};
use sw_proto::pyjson::{loads, PyDict, PyInt, PyValue};

use std::path::Path;

// ---------------------------------------------------------------------------
// SWAR 位元工具：一次檢查 8 個 byte。
// ---------------------------------------------------------------------------

const ONES: u64 = 0x0101_0101_0101_0101;
const HIGHS: u64 = 0x8080_8080_8080_8080;

/// 8 個 byte 中是否有 0（布林判定精確）。
#[inline]
fn has_zero(v: u64) -> bool {
    v.wrapping_sub(ONES) & !v & HIGHS != 0
}

#[inline]
fn has_byte(v: u64, b: u8) -> bool {
    has_zero(v ^ (ONES * u64::from(b)))
}

#[inline]
fn word(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().expect("切片長度為 8"))
}

/// `bytes[start..]` 中第一個 `\n` 的位置。
pub(super) fn find_newline(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    while i + 8 <= bytes.len() {
        let x = word(bytes, i) ^ (ONES * u64::from(b'\n'));
        // 最低的 set bit 精確對應第一個 `\n`（借位只往高位傳）。
        let mask = x.wrapping_sub(ONES) & !x & HIGHS;
        if mask != 0 {
            return Some(i + (mask.trailing_zeros() / 8) as usize);
        }
        i += 8;
    }
    bytes[i..].iter().position(|&c| c == b'\n').map(|p| i + p)
}

/// `bytes` 中最後一個 `\n` 的位置。
fn rfind_newline(bytes: &[u8]) -> Option<usize> {
    let mut end = bytes.len();
    while end >= 8 {
        if has_byte(word(bytes, end - 8), b'\n') {
            break;
        }
        end -= 8;
    }
    bytes[..end].iter().rposition(|&c| c == b'\n')
}

// ---------------------------------------------------------------------------
// 單行快速分類器。
// ---------------------------------------------------------------------------

/// 第一層 `seq` 的值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SeqTok {
    Missing,
    /// 落在 i128 的整數（`PyInt::Small`）。
    Small(i128),
    /// 超出 i128 的正整數（`PyInt::Big`，不以 `-` 開頭）。
    BigPos,
    /// 超出 i128 的負整數。
    BigNeg,
    /// 浮點數、字串、布林、null、物件或陣列。
    NotInt,
}

/// 第一層 `com` 的值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ComTok<'a> {
    Missing,
    NotStr,
    /// 無跳脫、合法 UTF-8 的字串（解碼後與原始 bytes 相同）。
    Plain(&'a str),
    /// 含跳脫或非法 UTF-8 的字串：需完整解析才能比對。
    Complex,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Class<'a> {
    /// 只有 ASCII 空白 ` \t\r` 的列（`py_strip` 後為空）。
    Empty,
    /// 確定可由 `loads` 解析為 dict 的列。
    Dict { seq: SeqTok, com: ComRaw<'a> },
    /// 快速路徑不判定，交給完整解析。
    Fallback,
}

/// 第一層 `com` 值的原始 token（文法已由快速路徑驗證）。需要比對 COM 時才以 [`ComRaw::tok`] 判定，
/// 啟動掃描等不看 COM 的路徑不付 UTF-8 驗證的成本。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ComRaw<'a>(Option<&'a [u8]>);

impl<'a> ComRaw<'a> {
    pub(super) fn tok(self) -> ComTok<'a> {
        match self.0 {
            None => ComTok::Missing,
            Some(token) => com_token(token),
        }
    }
}

/// 巢狀深度超過此值即退回完整解析（pyjson 上限 2900）。
const FAST_MAX_DEPTH: usize = 64;

#[inline]
fn skip_ws(b: &[u8], mut i: usize) -> usize {
    // 寫入端輸出緊湊 JSON：大於空白的 byte 先判掉，絕大多數呼叫只比一次。
    while let Some(&c) = b.get(i) {
        if c > b' ' || !matches!(c, b' ' | b'\t' | b'\n' | b'\r') {
            break;
        }
        i += 1;
    }
    i
}

/// 8 個 byte 中 `"`、`\`、控制字元（< 0x20）的位置遮罩。最低的 set bit 精確對應第一個這類 byte
///（借位只會在真正命中的 byte 之上產生誤判）；>= 0x80 的 byte 一律不命中。
#[inline]
fn string_special_mask(v: u64) -> u64 {
    let quote = v ^ (ONES * u64::from(b'"'));
    let backslash = v ^ (ONES * u64::from(b'\\'));
    let zero = |x: u64| x.wrapping_sub(ONES) & !x;
    (zero(quote) | zero(backslash) | (v.wrapping_sub(ONES * 0x20) & !v)) & HIGHS
}

/// 掃過字串內容（`i` 指向開頭引號之後），回傳 `(結束引號之後, 是否含跳脫)`；不合 `loads` 嚴格語法回 `None`。
/// 字串內 >= 0x80 的 byte 一律接受（`decode_utf8_replace` 後必為合法字元，且不會吃掉 ASCII）。
fn scan_string(b: &[u8], mut i: usize) -> Option<(usize, bool)> {
    let mut escaped = false;
    loop {
        // 以 8 byte 為單位前進；命中時直接跳到第一個特殊 byte，不逐 byte 重算。
        while i + 8 <= b.len() {
            let mask = string_special_mask(word(b, i));
            if mask != 0 {
                i += (mask.trailing_zeros() / 8) as usize;
                break;
            }
            i += 8;
        }
        match *b.get(i)? {
            b'"' => return Some((i + 1, escaped)),
            b'\\' => {
                escaped = true;
                match *b.get(i + 1)? {
                    b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => i += 2,
                    b'u' => {
                        let hex = b.get(i + 2..i + 6)?;
                        if !hex.iter().all(u8::is_ascii_hexdigit) {
                            return None;
                        }
                        i += 6;
                    }
                    _ => return None,
                }
            }
            0..=0x1f => return None,
            _ => i += 1,
        }
    }
}

/// 掃過數字，回傳 `(結束位置, 是否為整數)`。pyjson 會報錯或另行處理的形式（`1.`、`1e`、NaN、Infinity）回 `None`。
fn scan_number(b: &[u8], start: usize) -> Option<(usize, bool)> {
    let digit = |i: usize| b.get(i).is_some_and(u8::is_ascii_digit);
    let mut i = start;
    if b.get(i) == Some(&b'-') {
        i += 1;
    }
    match *b.get(i)? {
        b'0' => i += 1,
        b'1'..=b'9' => {
            i += 1;
            while digit(i) {
                i += 1;
            }
        }
        _ => return None,
    }
    let mut integer = true;
    if b.get(i) == Some(&b'.') {
        if !digit(i + 1) {
            return None;
        }
        integer = false;
        i += 2;
        while digit(i) {
            i += 1;
        }
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(b.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        if !digit(j) {
            return None;
        }
        integer = false;
        i = j + 1;
        while digit(i) {
            i += 1;
        }
    }
    Some((i, integer))
}

/// 物件鍵：`i` 指向開頭引號，回傳冒號之後的位置。
fn expect_key(b: &[u8], i: usize) -> Option<usize> {
    if *b.get(i)? != b'"' {
        return None;
    }
    let (after, _) = scan_string(b, i + 1)?;
    let i = skip_ws(b, after);
    (*b.get(i)? == b':').then_some(i + 1)
}

fn expect_lit(b: &[u8], i: usize, lit: &[u8]) -> Option<usize> {
    (b.get(i..i + lit.len())? == lit).then_some(i + lit.len())
}

/// 掃過一個值（`i` 指向值的第一個 byte），`depth` 為所在容器的深度。以位元堆疊取代遞迴。
fn skip_value(b: &[u8], mut i: usize, depth: usize) -> Option<usize> {
    let mut objects: u64 = 0;
    let mut level = 0usize;
    loop {
        i = skip_ws(b, i);
        match *b.get(i)? {
            b'"' => i = scan_string(b, i + 1)?.0,
            open @ (b'{' | b'[') => {
                if depth + level + 1 > FAST_MAX_DEPTH {
                    return None;
                }
                let is_object = open == b'{';
                i = skip_ws(b, i + 1);
                let close = if is_object { b'}' } else { b']' };
                if b.get(i) == Some(&close) {
                    i += 1;
                } else {
                    if is_object {
                        objects |= 1 << level;
                        i = expect_key(b, i)?;
                    } else {
                        objects &= !(1 << level);
                    }
                    level += 1;
                    continue;
                }
            }
            b't' => i = expect_lit(b, i, b"true")?,
            b'f' => i = expect_lit(b, i, b"false")?,
            b'n' => i = expect_lit(b, i, b"null")?,
            b'-' | b'0'..=b'9' => i = scan_number(b, i)?.0,
            _ => return None,
        }
        loop {
            if level == 0 {
                return Some(i);
            }
            let is_object = objects & (1 << (level - 1)) != 0;
            i = skip_ws(b, i);
            match *b.get(i)? {
                b',' => {
                    i += 1;
                    if is_object {
                        i = expect_key(b, skip_ws(b, i))?;
                    }
                    break;
                }
                b'}' if is_object => {
                    i += 1;
                    level -= 1;
                }
                b']' if !is_object => {
                    i += 1;
                    level -= 1;
                }
                _ => return None,
            }
        }
    }
}

fn seq_token(token: &[u8]) -> SeqTok {
    // 常見情形：19 位以內的非負整數，必落在 u64 內，直接累加（scan_number 已驗證文法）。
    if token.len() <= 19 && token.iter().all(u8::is_ascii_digit) {
        let value = token
            .iter()
            .fold(0u64, |acc, digit| acc * 10 + u64::from(digit - b'0'));
        return SeqTok::Small(i128::from(value));
    }
    let first = token[0];
    if !(first == b'-' || first.is_ascii_digit())
        || token.iter().any(|c| matches!(c, b'.' | b'e' | b'E'))
    {
        return SeqTok::NotInt;
    }
    // 已由 scan_number 驗證為 `-?digits`，只剩溢位會失敗（同 pyjson `parse::<i128>`）。
    match std::str::from_utf8(token)
        .ok()
        .and_then(|text| text.parse::<i128>().ok())
    {
        Some(value) => SeqTok::Small(value),
        None if first == b'-' => SeqTok::BigNeg,
        None => SeqTok::BigPos,
    }
}

fn com_token(token: &[u8]) -> ComTok<'_> {
    if token[0] != b'"' {
        return ComTok::NotStr;
    }
    let inner = &token[1..token.len() - 1];
    if inner.contains(&b'\\') {
        return ComTok::Complex;
    }
    match std::str::from_utf8(inner) {
        Ok(text) => ComTok::Plain(text),
        Err(_) => ComTok::Complex,
    }
}

fn classify_object(b: &[u8], start: usize) -> Option<(SeqTok, ComRaw<'_>)> {
    if b[start] != b'{' {
        return None;
    }
    let mut seq = SeqTok::Missing;
    let mut com = ComRaw(None);
    let mut i = skip_ws(b, start + 1);
    if b.get(i) == Some(&b'}') {
        i += 1;
    } else {
        loop {
            if *b.get(i)? != b'"' {
                return None;
            }
            let (after, escaped) = scan_string(b, i + 1)?;
            // 跳脫的鍵可能解碼成 seq／com：交給完整解析。
            if escaped {
                return None;
            }
            let key = &b[i + 1..after - 1];
            i = skip_ws(b, after);
            if *b.get(i)? != b':' {
                return None;
            }
            let value_start = skip_ws(b, i + 1);
            i = skip_value(b, value_start, 1)?;
            // 重複鍵以最後一次為準（同 `json.loads`）。
            match key {
                b"seq" => seq = seq_token(&b[value_start..i]),
                b"com" => com = ComRaw(Some(&b[value_start..i])),
                _ => {}
            }
            i = skip_ws(b, i);
            match *b.get(i)? {
                b',' => i = skip_ws(b, i + 1),
                b'}' => {
                    i += 1;
                    break;
                }
                _ => return None,
            }
        }
    }
    while i < b.len() && matches!(b[i], b' ' | b'\t' | b'\r') {
        i += 1;
    }
    (i == b.len()).then_some((seq, com))
}

fn classify_fast(line: &[u8]) -> Class<'_> {
    let mut i = 0;
    while i < line.len() && matches!(line[i], b' ' | b'\t' | b'\r') {
        i += 1;
    }
    if i == line.len() {
        return Class::Empty;
    }
    match classify_object(line, i) {
        Some((seq, com)) => Class::Dict { seq, com },
        None => Class::Fallback,
    }
}

/// 分類一列（不含 `\n`）。測試建置下每次都以完整解析交叉驗證，任何不一致立即 panic。
pub(super) fn classify(line: &[u8]) -> Class<'_> {
    let class = classify_fast(line);
    #[cfg(test)]
    verify_against_slow(line, class);
    class
}

#[cfg(test)]
fn verify_against_slow(line: &[u8], class: Class<'_>) {
    let context = || {
        String::from_utf8_lossy(line)
            .chars()
            .take(200)
            .collect::<String>()
    };
    match (class, slow_line(line)) {
        (Class::Fallback, _) => {}
        (Class::Empty, SlowLine::Empty) => {}
        (Class::Dict { seq, com }, SlowLine::Dict(row)) => {
            let slow_seq = match row.get("seq") {
                None => SeqTok::Missing,
                Some(PyValue::Int(PyInt::Small(value))) => SeqTok::Small(*value),
                Some(PyValue::Int(PyInt::Big(text))) if text.starts_with('-') => SeqTok::BigNeg,
                Some(PyValue::Int(PyInt::Big(_))) => SeqTok::BigPos,
                Some(_) => SeqTok::NotInt,
            };
            assert_eq!(
                seq,
                slow_seq,
                "快速分類的 seq 與完整解析不同：{}",
                context()
            );
            match (com.tok(), row.get("com")) {
                (ComTok::Missing, None) => {}
                (ComTok::NotStr, Some(value)) if value.as_str().is_none() => {}
                (ComTok::Plain(text), Some(PyValue::Str(slow))) if text == slow => {}
                (ComTok::Complex, Some(PyValue::Str(_))) => {}
                (fast, slow) => panic!(
                    "快速分類的 com {fast:?} 與完整解析 {slow:?} 不同：{}",
                    context()
                ),
            }
        }
        (fast, slow) => panic!(
            "快速分類 {fast:?} 與完整解析（{}）不同：{}",
            match slow {
                SlowLine::Empty => "空列",
                SlowLine::NotDict => "非 dict",
                SlowLine::Dict(_) => "dict",
            },
            context()
        ),
    }
}

// ---------------------------------------------------------------------------
// 完整解析（0.5.2 `for_each_wal_row`／`scan_seq_bounds` 的單列判定）。
// ---------------------------------------------------------------------------

pub(super) enum SlowLine {
    Empty,
    NotDict,
    Dict(PyDict),
}

pub(super) fn slow_line(raw: &[u8]) -> SlowLine {
    let decoded = decode_utf8_replace(raw);
    let line = py_strip(&decoded);
    if line.is_empty() {
        return SlowLine::Empty;
    }
    match loads(line) {
        Ok(PyValue::Dict(row)) => SlowLine::Dict(row),
        _ => SlowLine::NotDict,
    }
}

pub(super) fn py_int_as_i128(value: &PyValue) -> Option<i128> {
    match value {
        PyValue::Int(PyInt::Small(value)) => Some(*value),
        PyValue::Int(PyInt::Big(value)) => value.parse().ok(),
        _ => None,
    }
}

fn py_int_exceeds_u64(value: &PyValue) -> bool {
    match value {
        PyValue::Int(PyInt::Small(value)) => *value > i128::from(u64::MAX),
        PyValue::Int(PyInt::Big(value)) => !value.starts_with('-') && value.parse::<u64>().is_err(),
        _ => false,
    }
}

fn wanted_com(com: Option<&str>) -> Option<&str> {
    com.filter(|wanted| !wanted.is_empty())
}

/// 完整解析的 dict 是否通過 0.5.2 的篩選（有 i128 seq、COM 符合）；通過時回傳 seq。
fn slow_visible(row: &PyDict, com: Option<&str>) -> Option<i128> {
    let seq = row.get("seq").and_then(py_int_as_i128)?;
    if wanted_com(com)
        .is_some_and(|wanted| row.get("com").and_then(PyValue::as_str) != Some(wanted))
    {
        return None;
    }
    Some(seq)
}

/// 0.5.2 `for_each_wal_row` 會走訪此列時回傳其 seq；不走訪（空列、非 dict、無 i128 seq、COM 不符）回 `None`。
pub(super) fn row_seq(raw: &[u8], com: Option<&str>) -> Option<i128> {
    let slow = || match slow_line(raw) {
        SlowLine::Dict(row) => slow_visible(&row, com),
        SlowLine::Empty | SlowLine::NotDict => None,
    };
    match classify(raw) {
        Class::Empty => None,
        Class::Dict { seq, com: found } => {
            let SeqTok::Small(seq) = seq else {
                return None;
            };
            let Some(wanted) = wanted_com(com) else {
                return Some(seq);
            };
            match found.tok() {
                ComTok::Plain(text) => (text == wanted).then_some(seq),
                ComTok::Missing | ComTok::NotStr => None,
                ComTok::Complex => slow(),
            }
        }
        Class::Fallback => slow(),
    }
}

/// 以完整解析建出被選入結果的列；與 0.5.2 的判定不同時（不應發生）回 `None`。
fn selected_row(raw: &[u8], com: Option<&str>) -> Option<(PyDict, i128)> {
    match slow_line(raw) {
        SlowLine::Dict(row) => {
            let seq = slow_visible(&row, com)?;
            Some((row, seq))
        }
        SlowLine::Empty | SlowLine::NotDict => None,
    }
}

// ---------------------------------------------------------------------------
// 分塊讀取器。
// ---------------------------------------------------------------------------

/// 由 `start` 往後讀到 `end`（查詢開始時的長度），逐列交出 `(列位移, 列內容, 是否以 \n 結尾)`；列不含 `\n`。
/// 檔尾沒有 `\n` 的段落也是一列（同 `split(b'\n')`），空的最後段落略過（空列本來就不走訪）。
pub(super) struct Forward<'a> {
    file: &'a dyn WalReadFile,
    block: usize,
    pos: u64,
    end: u64,
    /// 重複使用的緩衝；只有 `buf[..filled]` 是有效資料（避免每塊重新填零）。
    buf: Vec<u8>,
    filled: usize,
    /// `buf[0]` 對應的檔案位移。
    buf_start: u64,
    head: usize,
    scanned: usize,
    eof: bool,
    /// 最後讀到的至多 [`TAIL_ANCHOR_BYTES`] 個 byte。
    tail: Vec<u8>,
}

impl<'a> Forward<'a> {
    pub(super) fn new(file: &'a dyn WalReadFile, start: u64, end: u64, block: usize) -> Self {
        Self {
            file,
            block: block.max(1),
            pos: start,
            end,
            buf: Vec::new(),
            filled: 0,
            buf_start: start,
            head: 0,
            scanned: 0,
            eof: start >= end,
            tail: Vec::new(),
        }
    }

    /// 實際讀到的檔案位置（讀完時即讀到的總長度）。
    pub(super) fn position(&self) -> u64 {
        self.pos
    }

    /// 最後讀到的至多 [`TAIL_ANCHOR_BYTES`] 個 byte。
    pub(super) fn tail(&self) -> &[u8] {
        &self.tail
    }

    pub(super) fn next_line(&mut self) -> PalResult<Option<(u64, &[u8], bool)>> {
        loop {
            let data = &self.buf[..self.filled];
            if let Some(newline) = find_newline(data, self.scanned.max(self.head)) {
                let start = self.head;
                self.head = newline + 1;
                self.scanned = self.head;
                return Ok(Some((
                    self.buf_start + start as u64,
                    &self.buf[start..newline],
                    true,
                )));
            }
            self.scanned = self.filled;
            if self.eof {
                if self.head < self.filled {
                    let start = self.head;
                    self.head = self.filled;
                    self.scanned = self.head;
                    return Ok(Some((
                        self.buf_start + start as u64,
                        &self.buf[start..self.filled],
                        false,
                    )));
                }
                return Ok(None);
            }
            if self.head > 0 {
                self.buf.copy_within(self.head..self.filled, 0);
                self.filled -= self.head;
                self.buf_start += self.head as u64;
                self.scanned -= self.head;
                self.head = 0;
            }
            let want = usize::try_from(self.end - self.pos)
                .unwrap_or(usize::MAX)
                .min(self.block);
            let old = self.filled;
            if self.buf.len() < old + want {
                // 只在需要更大空間（第一塊或跨塊的長列）時才擴充並填零。
                self.buf.resize(old + want, 0);
            }
            let count = self
                .file
                .read_at(self.pos, &mut self.buf[old..old + want])?;
            self.filled = old + count;
            self.pos += count as u64;
            push_tail(&mut self.tail, &self.buf[old..old + count]);
            if count == 0 || self.pos >= self.end {
                self.eof = true;
            }
        }
    }
}

/// 由 `end` 往前分塊讀，逐列（由後往前）交出列內容；跨塊的列以片段清單串接。
struct Backward<'a> {
    file: &'a dyn WalReadFile,
    block: usize,
    /// `[0, pos)` 尚未讀取。
    pos: u64,
    buf: Vec<u8>,
    /// `buf[..cut]` 尚未交出。
    cut: usize,
    /// 正在組合的列由右而左的片段。
    carry: Vec<Vec<u8>>,
    line: Vec<u8>,
    done: bool,
    /// 已讀到內容。
    seen: bool,
    /// 讀到內容之後又遇到讀不滿的塊：檔案在讀取途中被外部截斷，已讀的後段與剩下的前段不相連。
    gap: bool,
}

impl<'a> Backward<'a> {
    fn new(file: &'a dyn WalReadFile, end: u64, block: usize) -> Self {
        Self {
            file,
            block: block.max(1),
            pos: end,
            buf: Vec::new(),
            cut: 0,
            carry: Vec::new(),
            line: Vec::new(),
            done: false,
            seen: false,
            gap: false,
        }
    }

    fn assemble(&mut self, head: std::ops::Range<usize>) -> &[u8] {
        self.line.clear();
        self.line.extend_from_slice(&self.buf[head]);
        for piece in self.carry.iter().rev() {
            self.line.extend_from_slice(piece);
        }
        self.carry.clear();
        &self.line
    }

    fn next_line(&mut self) -> PalResult<Option<&[u8]>> {
        loop {
            if let Some(newline) = rfind_newline(&self.buf[..self.cut]) {
                let segment = newline + 1..self.cut;
                self.cut = newline;
                if self.carry.is_empty() {
                    return Ok(Some(&self.buf[segment]));
                }
                return Ok(Some(self.assemble(segment)));
            }
            if self.cut > 0 {
                self.carry.push(self.buf[..self.cut].to_vec());
                self.cut = 0;
            }
            if self.pos == 0 {
                if self.done || self.carry.is_empty() {
                    self.done = true;
                    return Ok(None);
                }
                self.done = true;
                return Ok(Some(self.assemble(0..0)));
            }
            let start = self.pos.saturating_sub(self.block as u64);
            let want = (self.pos - start) as usize;
            self.buf.clear();
            self.buf.resize(want, 0);
            let mut filled = 0;
            while filled < want {
                let count = self
                    .file
                    .read_at(start + filled as u64, &mut self.buf[filled..])?;
                if count == 0 {
                    break;
                }
                filled += count;
            }
            // 檔案已被外部截短：缺的部分視為不存在。
            self.buf.truncate(filled);
            self.gap |= self.seen && filled < want;
            self.seen |= filled > 0;
            self.pos = start;
            self.cut = self.buf.len();
        }
    }
}

// ---------------------------------------------------------------------------
// 查詢。
// ---------------------------------------------------------------------------

/// W1：最新 `limit` 筆。由檔尾往前讀，湊滿 `limit` 筆後再確認是否還有一筆符合者（決定 `truncated`）即停。
///
/// 讀取途中被外部截斷時，已讀的後段與截斷點之前的列中間有缺口：捨棄後以同一長度重讀，結果就是截斷後的連續內容（W8）。
pub(super) fn tail_latest(
    file: &dyn WalReadFile,
    len: u64,
    com: Option<&str>,
    limit: usize,
    block: usize,
) -> PalResult<(Vec<PyDict>, bool)> {
    loop {
        let mut back = Backward::new(file, len, block);
        let found = collect_latest(&mut back, com, limit)?;
        if !back.gap {
            return Ok(found);
        }
    }
}

fn collect_latest(
    back: &mut Backward<'_>,
    com: Option<&str>,
    limit: usize,
) -> PalResult<(Vec<PyDict>, bool)> {
    let mut rows = Vec::new();
    let mut truncated = false;
    while let Some(raw) = back.next_line()? {
        if row_seq(raw, com).is_none() {
            continue;
        }
        let Some((row, _)) = selected_row(raw, com) else {
            continue;
        };
        if rows.len() == limit {
            truncated = true;
            break;
        }
        rows.push(row);
    }
    rows.reverse();
    Ok((rows, truncated))
}

/// W2：由 `start`（索引位置或檔頭）往後循序讀到 `len`，`limit` 滿後再遇到一筆即停。
pub(super) fn tail_range(
    file: &dyn WalReadFile,
    len: u64,
    start: u64,
    from: i128,
    com: Option<&str>,
    limit: usize,
    block: usize,
) -> PalResult<(Vec<PyDict>, bool)> {
    let (rows, truncated, _) =
        tail_range_with_first(file, len, start, from, com, limit, block, false)?;
    Ok((rows, truncated))
}

/// W2＋FR-io-07：同 [`tail_range`]；`track_first` 為真（須由檔頭 `start == 0` 起掃）時順便記錄第一個
/// 可見列的 seq（無視 `com` 篩選），供 BC-36 `available_from_seq` 使用而不重複讀檔。
#[allow(clippy::too_many_arguments)]
pub(super) fn tail_range_with_first(
    file: &dyn WalReadFile,
    len: u64,
    start: u64,
    from: i128,
    com: Option<&str>,
    limit: usize,
    block: usize,
    track_first: bool,
) -> PalResult<(Vec<PyDict>, bool, Option<i128>)> {
    let mut fwd = Forward::new(file, start, len, block);
    let mut rows = Vec::new();
    let mut truncated = false;
    let mut first_seen = None;
    while let Some((_, raw, _)) = fwd.next_line()? {
        let mut parsed_first: Option<(PyDict, i128)> = None;
        if track_first && first_seen.is_none() && row_seq(raw, None).is_some() {
            if let Some((row, seq)) = selected_row(raw, None) {
                first_seen = Some(seq);
                parsed_first = Some((row, seq));
            }
        }
        if row_seq(raw, com).is_none_or(|seq| seq <= from) {
            continue;
        }
        let Some((row, _)) = parsed_first
            .filter(|(row, _)| slow_visible(row, com).is_some())
            .or_else(|| selected_row(raw, com))
        else {
            continue;
        };
        if rows.len() == limit {
            truncated = true;
            break;
        }
        rows.push(row);
    }
    Ok((rows, truncated, first_seen))
}

/// 由檔頭找第一個會被 0.5.2 走訪的列（`available_from_seq` 的退回掃描）。
pub(super) fn first_visible(
    file: &dyn WalReadFile,
    len: u64,
    block: usize,
) -> PalResult<Option<i128>> {
    let mut fwd = Forward::new(file, 0, len, block);
    while let Some((_, raw, _)) = fwd.next_line()? {
        if row_seq(raw, None).is_some() {
            if let Some((_, seq)) = selected_row(raw, None) {
                return Ok(Some(seq));
            }
        }
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// 啟動串流掃描（W4）。
// ---------------------------------------------------------------------------

/// 0.5.2 `scan_seq_bounds` 的結果與 dirty tail。
pub(super) struct StartupScan {
    pub max_seq: u64,
    pub first_seq: Option<u64>,
    pub first_nonempty_seen: bool,
    pub overflow: bool,
    pub dirty_tail: bool,
}

/// 單列在 `scan_seq_bounds` 中的效果。
enum Bound {
    None,
    Overflow,
    Value(u64),
}

/// 回傳 `(是否為非空列, scan_seq_bounds 效果, 0.5.2 走訪時的 seq)`。
fn startup_line(raw: &[u8]) -> (bool, Bound, Option<i128>) {
    match classify(raw) {
        Class::Empty => (false, Bound::None, None),
        Class::Dict { seq, .. } => match seq {
            SeqTok::Missing | SeqTok::NotInt | SeqTok::BigNeg => (true, Bound::None, None),
            SeqTok::BigPos => (true, Bound::Overflow, None),
            SeqTok::Small(value) => (true, small_bound(value), Some(value)),
        },
        Class::Fallback => match slow_line(raw) {
            SlowLine::Empty => (false, Bound::None, None),
            SlowLine::NotDict => (true, Bound::None, None),
            SlowLine::Dict(row) => {
                let Some(value) = row.get("seq") else {
                    return (true, Bound::None, None);
                };
                let visible = py_int_as_i128(value);
                if py_int_exceeds_u64(value) {
                    return (true, Bound::Overflow, visible);
                }
                match visible {
                    Some(seq) => (true, small_bound(seq), visible),
                    None => (true, Bound::None, None),
                }
            }
        },
    }
}

fn small_bound(value: i128) -> Bound {
    if value < 0 {
        Bound::None
    } else {
        u64::try_from(value).map_or(Bound::Overflow, Bound::Value)
    }
}

/// W4：以固定大小緩衝串流掃描現行檔，不建 JSON 物件（壞列等需完整解析者除外），同時建立稀疏索引。
/// 路徑不存在回 `Ok(None)`；任何讀取錯誤回 `Err`（同 0.5.2 `read_all` 失敗）。
pub(super) fn startup_scan(
    fs: &dyn WalFs,
    path: &Path,
    block: usize,
    index: &mut WalIndex,
) -> PalResult<Option<StartupScan>> {
    index.detach();
    let Some(file) = fs.open_read(path)? else {
        return Ok(None);
    };
    let len = file.len()?;
    if let Ok(identity) = file.identity() {
        index.reset_fresh(identity);
    }
    let mut scan = StartupScan {
        max_seq: 0,
        first_seq: None,
        first_nonempty_seen: false,
        overflow: false,
        dirty_tail: false,
    };
    let mut fwd = Forward::new(&*file, 0, len, block);
    loop {
        let line = match fwd.next_line() {
            Ok(Some(line)) => line,
            Ok(None) => break,
            Err(error) => {
                index.detach();
                return Err(error);
            }
        };
        let (offset, raw, terminated) = line;
        let (nonempty, bound, visible) = startup_line(raw);
        if let Some(seq) = visible {
            index.observe_row(offset, seq, raw, terminated);
        }
        if !nonempty {
            continue;
        }
        let first_nonempty = !scan.first_nonempty_seen;
        scan.first_nonempty_seen = true;
        match bound {
            Bound::None => {}
            Bound::Overflow => {
                scan.overflow = true;
                scan.max_seq = u64::MAX;
            }
            Bound::Value(seq) => {
                scan.max_seq = scan.max_seq.max(seq);
                if first_nonempty {
                    scan.first_seq = Some(seq);
                }
            }
        }
    }
    index.finish_scan(len, fwd.position(), fwd.tail());
    scan.dirty_tail = fwd.tail().last().is_some_and(|byte| *byte != b'\n');
    Ok(Some(scan))
}

// ---------------------------------------------------------------------------
// 稀疏位移索引（寫入端維護；W2、W3、W5）。
// ---------------------------------------------------------------------------

/// 尾端錨點長度：索引記住 `[0, end)` 最後這麼多 byte，查詢時比對，偵測同一檔案被外部截斷後又長回（W8）。
const TAIL_ANCHOR_BYTES: usize = 64;
/// 驗證索引位置那一列時的讀取塊大小（一般的列一次就讀完）。
const ENTRY_BLOCK_BYTES: usize = 4096;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a 64（只用於偵測內容是否改變，不作安全用途）。
fn fnv1a(mut hash: u64, bytes: &[u8]) -> u64 {
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// 把 `chunk` 接到 `tail` 後，只留最後 [`TAIL_ANCHOR_BYTES`] 個 byte。
fn push_tail(tail: &mut Vec<u8>, chunk: &[u8]) {
    if chunk.len() >= TAIL_ANCHOR_BYTES {
        tail.clear();
        tail.extend_from_slice(&chunk[chunk.len() - TAIL_ANCHOR_BYTES..]);
        return;
    }
    tail.extend_from_slice(chunk);
    if tail.len() > TAIL_ANCHOR_BYTES {
        tail.drain(..tail.len() - TAIL_ANCHOR_BYTES);
    }
}

/// 第一列錨點：現行檔第一個可見列位於位移 0、以 `\n` 結尾時，記住它的 seq、長度（含 `\n`）與內容雜湊。
/// 查詢時 `[0, len)` 的內容雜湊相同 → 第一列逐位元組相同 → `available_from_seq` 必與 0.5.2 相同。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct FirstAnchor {
    pub seq: i128,
    pub len: u64,
    pub hash: u64,
}

/// 範圍查詢用的索引快照：定位的索引項與驗證它的依據（在索引鎖內複製出來，檔案 I/O 期間不持鎖）。
#[derive(Clone, Debug)]
pub(super) struct IndexHint {
    pub identity: FileIdentity,
    end: u64,
    /// `[0, end)` 最後至多 [`TAIL_ANCHOR_BYTES`] 個 byte。
    tail: Vec<u8>,
    pub(super) first: FirstAnchor,
    /// `seq <= from` 的最後一筆索引項 `(位移, seq)`。
    entry: (u64, u64),
}

/// 稀疏位移索引。
///
/// 不變式（`valid` 時）：檔案身分為 `identity` 的檔案，`[0, end)` 的內容都經過本索引觀察；每筆 `(o, s)` 都滿足
/// 「`o` 是列首、該列 seq 為 `s`，且 `[0, o)` 內每個可見列的 seq 都小於 `s`」。因此由 `o` 開始掃描、以 `from >= s`
/// 篩選，與由檔頭掃描的結果完全相同；seq 不遞增時只是不再新增索引項，不影響正確性。
///
/// 索引只是提示：查詢端驗證後才採用（[`tail_indexed`]），不符就放棄索引、由檔頭掃描（W5、W8、W9）。
pub(super) struct WalIndex {
    identity: Option<FileIdentity>,
    valid: bool,
    end: u64,
    tail: Vec<u8>,
    /// `[0, end)` 內可見列 seq 的最大值。
    running_max: Option<i128>,
    /// 還沒觀察到第一個可見列。
    first_pending: bool,
    first: Option<FirstAnchor>,
    entries: Vec<(u64, u64)>,
    stride: u64,
    initial_stride: u64,
    max_entries: usize,
}

impl WalIndex {
    pub(super) fn new(initial_stride: u64, max_entries: usize) -> Self {
        Self {
            identity: None,
            valid: false,
            end: 0,
            tail: Vec::new(),
            running_max: None,
            first_pending: false,
            first: None,
            entries: Vec::new(),
            stride: initial_stride.max(1),
            initial_stride: initial_stride.max(1),
            max_entries: max_entries.max(2),
        }
    }

    /// 參數相同、尚未描述任何檔案的索引。
    pub(super) fn empty_like(&self) -> Self {
        Self::new(self.initial_stride, self.max_entries)
    }

    /// 新的空檔：從頭開始追蹤。
    pub(super) fn reset_fresh(&mut self, identity: FileIdentity) {
        self.identity = Some(identity);
        self.valid = true;
        self.end = 0;
        self.tail.clear();
        self.running_max = None;
        self.first_pending = true;
        self.first = None;
        self.entries.clear();
        self.stride = self.initial_stride;
    }

    /// 內容與索引可能不符：放棄索引（W5），直到下一個新檔。
    pub(super) fn invalidate(&mut self) {
        self.valid = false;
        self.end = 0;
        self.tail = Vec::new();
        self.running_max = None;
        self.first_pending = false;
        self.first = None;
        self.entries = Vec::new();
    }

    /// 路徑已不指向索引描述的檔案（輪替、reset、重建）。
    pub(super) fn detach(&mut self) {
        self.invalidate();
        self.identity = None;
    }

    /// 查詢端發現檔案身分為 `identity` 的檔案與索引不符（W8、W9）：放棄索引。寫入端已換到別的檔案時不動。
    pub(super) fn abandon(&mut self, identity: &FileIdentity) {
        if self.identity.as_ref() == Some(identity) {
            self.invalidate();
        }
    }

    /// 啟動掃描結束：記錄掃到的長度與最後的 byte。沒有掃到開始時的長度 `len`（掃描期間被截斷）→ 放棄索引。
    pub(super) fn finish_scan(&mut self, len: u64, position: u64, tail: &[u8]) {
        if position != len {
            self.invalidate();
        }
        if self.valid {
            self.end = position;
            self.tail.clear();
            self.tail.extend_from_slice(tail);
        }
    }

    /// 寫入端開啟常駐 handle 後同步：同一檔且長度與索引相符 → 沿用；空檔 → 重新追蹤；其餘 → 放棄。
    pub(super) fn sync_open(&mut self, identity: Option<&FileIdentity>, size: Option<u64>) {
        let Some(identity) = identity else {
            self.detach();
            return;
        };
        if self.valid && self.identity.as_ref() == Some(identity) && size == Some(self.end) {
            return;
        }
        if size == Some(0) {
            self.reset_fresh(identity.clone());
            return;
        }
        self.invalidate();
        self.identity = Some(identity.clone());
    }

    /// 寫入前觀察到的現行檔長度與索引不符（外部截斷、追加或替換）→ 放棄索引。
    pub(super) fn check_observed_size(&mut self, size: Option<u64>) {
        if self.valid && size != Some(self.end) {
            self.invalidate();
        }
    }

    /// 寫入端確認寫出的 bytes（含部分寫入、補換行）。
    pub(super) fn add_written(&mut self, bytes: &[u8]) {
        if self.valid {
            self.end = self.end.saturating_add(bytes.len() as u64);
            push_tail(&mut self.tail, bytes);
        }
    }

    /// 觀察到位於 `offset` 的可見列；`line` 不含 `\n`，`terminated` 表示其後緊接 `\n`。
    pub(super) fn observe_row(&mut self, offset: u64, seq: i128, line: &[u8], terminated: bool) {
        if !self.valid {
            return;
        }
        if self.first_pending {
            self.first_pending = false;
            if offset == 0 && terminated {
                self.first = Some(FirstAnchor {
                    seq,
                    len: line.len() as u64 + 1,
                    hash: fnv1a(fnv1a(FNV_OFFSET, line), b"\n"),
                });
            }
        }
        let new_max = self.running_max.is_none_or(|max| seq > max);
        if new_max {
            if let Ok(seq) = u64::try_from(seq) {
                let due = self
                    .entries
                    .last()
                    .is_none_or(|&(last, _)| offset >= last.saturating_add(self.stride));
                if due {
                    if self.entries.len() >= self.max_entries {
                        let mut position = 0usize;
                        self.entries.retain(|_| {
                            let keep = position.is_multiple_of(2);
                            position += 1;
                            keep
                        });
                        self.stride = self.stride.saturating_mul(2);
                    }
                    self.entries.push((offset, seq));
                }
            }
            self.running_max = Some(seq);
        }
    }

    /// 寫入端完整寫出一列（含結尾 `\n`）後呼叫；列首位移 = 目前長度 − 列長。
    pub(super) fn note_written_row(&mut self, seq: u64, line: &[u8]) {
        if !self.valid {
            return;
        }
        let body = line.strip_suffix(b"\n").unwrap_or(line);
        #[cfg(test)]
        assert_eq!(
            row_seq(body, None),
            Some(i128::from(seq)),
            "寫入端的列必須是 seq 為 {seq} 的可見列"
        );
        let Some(offset) = self.end.checked_sub(line.len() as u64) else {
            self.invalidate();
            return;
        };
        self.observe_row(offset, i128::from(seq), body, body.len() < line.len());
    }

    /// 寫入失敗（可能留下半列）：保守地把 seq 計入最大值；第一列尚未出現時不再記錄第一列錨點。
    pub(super) fn note_failed_row(&mut self, seq: u64) {
        if !self.valid {
            return;
        }
        let seq = i128::from(seq);
        self.running_max = Some(self.running_max.map_or(seq, |max| max.max(seq)));
        self.first_pending = false;
    }

    /// 複製範圍查詢需要的快照。索引失效、`from` 之前沒有索引項，或沒有第一列錨點（無從驗證）時回 `None`。
    pub(super) fn hint(&self, from: i128) -> Option<IndexHint> {
        let after = self
            .entries
            .partition_point(|&(_, seq)| i128::from(seq) <= from);
        Some(IndexHint {
            identity: self.identity.clone()?,
            end: self.end,
            tail: self.tail.clone(),
            first: self.first?,
            entry: self.entries[after.checked_sub(1)?],
        })
    }

    /// 現行檔的第一列錨點（索引失效時為 `None`）。
    pub(super) fn first_anchor(&self) -> Option<FirstAnchor> {
        self.first
    }

    #[cfg(test)]
    pub(super) fn entry_count(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn entry_capacity(&self) -> usize {
        self.entries.capacity()
    }

    /// 測試用：索引記錄的檔案長度（索引失效時為 `None`）。
    #[cfg(test)]
    pub(super) fn tracked_end(&self) -> Option<u64> {
        self.valid.then_some(self.end)
    }

    /// 測試用：目前索引項的列首位移（索引失效時為空）。
    #[cfg(test)]
    pub(super) fn entry_offsets(&self) -> Vec<u64> {
        self.entries.iter().map(|&(offset, _)| offset).collect()
    }
}

/// 讀滿 `buf`（遇檔尾提早結束），回傳讀到的長度。
fn read_full(file: &dyn WalReadFile, offset: u64, buf: &mut [u8]) -> PalResult<usize> {
    let mut filled = 0;
    while filled < buf.len() {
        let count = file.read_at(offset + filled as u64, &mut buf[filled..])?;
        if count == 0 {
            break;
        }
        filled += count;
    }
    Ok(filled)
}

/// `[0, first.len)` 的內容是否仍是寫入端記住的第一列：以固定塊大小分塊讀取並累加雜湊，
/// 不配置與列等長的記憶體（FR-io-06）。
fn first_row_matches(file: &dyn WalReadFile, first: FirstAnchor, block: usize) -> PalResult<bool> {
    let chunk_size = usize::try_from(first.len)
        .unwrap_or(usize::MAX)
        .min(block.max(1));
    let mut buf = vec![0u8; chunk_size];
    let mut offset = 0u64;
    let mut hash = FNV_OFFSET;
    while offset < first.len {
        let want = usize::try_from(first.len - offset)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let got = read_full(file, offset, &mut buf[..want])?;
        if got < want {
            return Ok(false);
        }
        hash = fnv1a(hash, &buf[..got]);
        offset += got as u64;
    }
    Ok(hash == first.hash)
}

/// W9：索引位置必須是列首，該列必須能解析且 seq 與索引記錄相同。由前一個 byte（必須是 `\n`）讀起。
fn entry_matches(file: &dyn WalReadFile, hint: &IndexHint, block: usize) -> PalResult<bool> {
    let (offset, seq) = hint.entry;
    let start = offset.saturating_sub(1);
    let mut fwd = Forward::new(file, start, hint.end, block.min(ENTRY_BLOCK_BYTES));
    if offset > 0 && !matches!(fwd.next_line()?, Some((_, [], true))) {
        return Ok(false);
    }
    Ok(fwd
        .next_line()?
        .is_some_and(|(_, raw, _)| row_seq(raw, None) == Some(i128::from(seq))))
}

/// W8：記錄長度之前的尾端是否逐位元組相同。
fn tail_matches(file: &dyn WalReadFile, hint: &IndexHint) -> PalResult<bool> {
    let mut window = vec![0u8; hint.tail.len()];
    let start = hint.end - hint.tail.len() as u64;
    Ok(read_full(file, start, &mut window)? == window.len() && window == hint.tail)
}

/// W2：由索引位置讀出範圍查詢的結果；檔案身分已與 `hint` 相同。檔案與索引不符時回 `None`，由呼叫端放棄索引、從檔頭重讀。
///
/// 依據（第一列、索引位置那一列、尾端）在資料讀完之後才驗證：資料讀取之前或途中的外部截斷、改寫，都會在這裡被看到。
#[allow(clippy::too_many_arguments)]
pub(super) fn tail_indexed(
    file: &dyn WalReadFile,
    len: u64,
    hint: &IndexHint,
    from: i128,
    com: Option<&str>,
    limit: usize,
    block: usize,
) -> PalResult<Option<(Vec<PyDict>, bool)>> {
    // 正常的 append 只會讓檔案變長：比索引記錄的長度短，必是被外部截斷。
    if len < hint.end {
        return Ok(None);
    }
    let found = tail_range(file, len, hint.entry.0, from, com, limit, block)?;
    let intact = first_row_matches(file, hint.first, block)?
        && entry_matches(file, hint, block)?
        && tail_matches(file, hint)?;
    Ok(intact.then_some(found))
}

// 範圍查詢實際走的路徑（測試觀測用）：`[索引定位成功, 索引與檔案不符改由檔頭, 無可用索引由檔頭]`。
#[cfg(test)]
thread_local! {
    pub(super) static RANGE_PATHS: std::cell::Cell<[u64; 3]> = const { std::cell::Cell::new([0; 3]) };
}

#[cfg(test)]
pub(super) fn count_range_path(kind: usize) {
    RANGE_PATHS.with(|paths| {
        let mut value = paths.get();
        value[kind] += 1;
        paths.set(value);
    });
}

/// `available_from_seq`（W3）：第一列的內容仍是寫入端記住的那一列時只讀該列，否則由檔頭掃描；
/// 讀取錯誤以 `Err` 傳回，不偽裝成 `Ok(None)`（FR-io-07）。
pub(super) fn available_with(
    file: &dyn WalReadFile,
    len: u64,
    first: Option<FirstAnchor>,
    block: usize,
) -> PalResult<Option<i128>> {
    if let Some(first) = first.filter(|first| first.len <= len) {
        if first_row_matches(file, first, block)? {
            return Ok(Some(first.seq));
        }
    }
    first_visible(file, len, block)
}
