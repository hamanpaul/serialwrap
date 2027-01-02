//! v053：`\N{名稱}` 的精確名稱資料與其最小解壓器（取代 S1 的 44 位元雜湊表）。
//!
//! 資料（`unicode_names_table.rs`）由 `scripts/rust/goldens/gen_pyre_names.py` 依 `unicode_names.tsv` 產生：
//! CJK 統一漢字與韓文音節以外的名稱（含別名）依名稱位元組排序，固定筆數為一塊、各自以 raw deflate 壓縮。
//! 塊內每筆紀錄為 `與前一筆共用的前綴長度（1 位元組）‖ 其餘名稱 ‖ '\n' ‖ zigzag varint（碼位 − 前一筆碼位）`，
//! 第一筆的前綴長度為 0、前一筆碼位視為 0。索引記錄每塊的第一個名稱、壓縮資料的結束位移、解壓後長度、筆數與 CRC-32。
//!
//! 查詢由索引挑出唯一可能含該名稱的一塊，只解壓這一塊（heap 緩衝區即該塊的解壓後長度，不超過 32 KiB），
//! 核對長度與 CRC-32 後逐筆重建並比對完整名稱；不存在的名稱一律拒絕，沒有誤認機率。資料只在樣式含 `\N{` 時讀取，
//! 不做任何快取。
//!
//! 解壓器只支援產生程式實際輸出的固定與動態 Huffman 區塊（BTYPE 1、2）；stored 與保留型別一律拒絕，
//! 三組碼表都必須完整（Kraft 等式成立）。格式錯誤、越界、截斷、多餘資料或校驗不符都回 `Err`，不會 panic。
//! 資料能完整通過驗證時，第一個名稱與塊內紀錄都嚴格遞增、塊內紀錄都小於下一塊的第一個名稱，
//! 所以查詢結果恰好等於「名稱是否為某筆紀錄」。

/// 單塊解壓後的上限（deflate 視窗大小）；查詢的解壓緩衝區不會超過這個大小。
pub(super) const WINDOW: usize = 32 * 1024;

/// 一塊的索引。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Chunk {
    /// 這一塊在 `deflate` 中的結束位移（不含）；開始位移是前一塊的結束位移。
    pub(super) end: u32,
    /// 解壓後的位元組數。
    pub(super) len: u16,
    /// 紀錄筆數。
    pub(super) records: u16,
    /// 解壓後內容的 CRC-32（IEEE）。
    pub(super) crc32: u32,
}

/// 精確名稱資料：每塊的第一個名稱（各以 `'\n'` 結尾）、索引與串接的壓縮資料。
#[derive(Clone, Copy)]
pub(super) struct NameData<'a> {
    pub(super) first_names: &'a [u8],
    pub(super) chunks: &'a [Chunk],
    pub(super) deflate: &'a [u8],
}

/// 名稱資料損壞或不一致。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NameDataError {
    /// 索引不一致：塊數、位移、第一個名稱未嚴格遞增、塊內第一筆與索引不同，或紀錄跨到下一塊的範圍。
    Index,
    /// 壓縮資料在最後區塊結束前用完。
    Truncated,
    /// stored（BTYPE 0）或保留（BTYPE 3）區塊。
    BlockType,
    /// 碼表不合法：碼長數量超界、過度訂閱或不完整、重複碼越界，或缺少區塊結尾碼。
    Code,
    /// 不存在的長度或距離符號（固定碼表的 286、287 與 30、31）。
    Symbol,
    /// 距離超出已解出的位元組。
    Distance,
    /// 解壓後長度與索引不符或超過 32 KiB，或最後區塊之後仍有資料或非零的補齊位元。
    Length,
    /// 解壓後內容的 CRC-32 與索引不符。
    Checksum,
    /// 紀錄格式不符、未嚴格遞增，或筆數與索引不符。
    Record,
}

use NameDataError as E;

include!("unicode_names_table.rs");

// 產生程式已拒絕超過視窗的塊；這裡在編譯期再確認一次內嵌資料的最大塊。
const _: () = assert!(MAX_CHUNK_LEN <= WINDOW);

/// 在內嵌資料中查完整名稱（呼叫端已做 ASCII 大寫化）。資料損壞時與不存在同樣回 `None`。
pub(super) fn lookup(name: &[u8]) -> Option<u32> {
    lookup_in(&NAME_DATA, name).ok().flatten()
}

/// 在 `data` 中查完整名稱：先驗證整份索引，再只解壓唯一可能含它的一塊，驗證整塊後才回答。
pub(super) fn lookup_in(data: &NameData<'_>, name: &[u8]) -> Result<Option<u32>, NameDataError> {
    let mut chosen = None;
    each_first(data, |index, first, next| {
        if first <= name {
            chosen = Some((index, first, next));
        }
        Ok(())
    })?;
    let Some((index, first, next)) = chosen else {
        return Ok(None);
    };
    let mut found = None;
    each_record(data, index, first, next, |codepoint, record| {
        if record == name {
            found = Some(codepoint);
        }
    })?;
    Ok(found)
}

/// 依序列出全部紀錄（碼位、名稱）；每塊都先通過驗證才列出該塊。只供測試逐筆對照。
#[cfg(test)]
pub(super) fn for_each_record(
    data: &NameData<'_>,
    mut each: impl FnMut(u32, &[u8]),
) -> Result<(), NameDataError> {
    each_first(data, |index, first, next| {
        each_record(data, index, first, next, &mut each)
    })
}

/// 依序以（塊序號、第一個名稱、下一塊的第一個名稱）呼叫 `visit`。`first_names` 必須以 `'\n'` 結尾、
/// 名稱嚴格遞增，且數量等於塊數。
fn each_first<'a>(
    data: &NameData<'a>,
    mut visit: impl FnMut(usize, &'a [u8], Option<&'a [u8]>) -> Result<(), NameDataError>,
) -> Result<(), NameDataError> {
    let names = data.first_names.strip_suffix(b"\n").ok_or(E::Index)?;
    let mut names = names.split(|byte| *byte == b'\n').peekable();
    let mut index = 0;
    while let Some(first) = names.next() {
        let next = names.peek().copied();
        if next.is_some_and(|next| next <= first) {
            return Err(E::Index);
        }
        visit(index, first, next)?;
        index += 1;
    }
    if index == data.chunks.len() {
        Ok(())
    } else {
        Err(E::Index)
    }
}

/// CRC-32（IEEE，與 `crc32fast`／zlib 相同），每次處理半個位元組。
/// 一次只核對一塊（不超過 32 KiB），不值得為此在 `serialwrap` 連進 `crc32fast` 的 16 KB 加速查表（issue 514）。
fn crc32(data: &[u8]) -> u32 {
    const POLYNOMIAL: u32 = 0xedb8_8320;
    const TABLE: [u32; 16] = {
        let mut table = [0u32; 16];
        let mut index = 0;
        while index < 16 {
            let mut value = index as u32;
            let mut bit = 0;
            while bit < 4 {
                value = if value & 1 == 1 { (value >> 1) ^ POLYNOMIAL } else { value >> 1 };
                bit += 1;
            }
            table[index] = value;
            index += 1;
        }
        table
    };
    !data.iter().fold(!0u32, |crc, &byte| {
        let crc = crc ^ u32::from(byte);
        let crc = (crc >> 4) ^ TABLE[(crc & 0xf) as usize];
        (crc >> 4) ^ TABLE[(crc & 0xf) as usize]
    })
}

/// 解壓第 `index` 塊、核對長度與 CRC-32，再逐筆列出。塊內第一筆必須等於索引的 `first`，
/// 紀錄必須嚴格遞增並小於下一塊的第一個名稱 `next`。
fn each_record(
    data: &NameData<'_>,
    index: usize,
    first: &[u8],
    next: Option<&[u8]>,
    mut each: impl FnMut(u32, &[u8]),
) -> Result<(), NameDataError> {
    let chunk = *data.chunks.get(index).ok_or(E::Index)?;
    let start = match index.checked_sub(1) {
        Some(previous) => data.chunks[previous].end,
        None => 0,
    };
    let input = data
        .deflate
        .get(start as usize..chunk.end as usize)
        .ok_or(E::Index)?;
    if usize::from(chunk.len) > WINDOW {
        return Err(E::Length);
    }
    let mut raw = vec![0u8; usize::from(chunk.len)];
    inflate(input, &mut raw)?;
    if crc32(&raw) != chunk.crc32 {
        return Err(E::Checksum);
    }
    let mut name = [0u8; MAX_NAME_LEN];
    let mut len = 0usize;
    let mut codepoint = 0u32;
    let mut records = 0u16;
    let mut rest = raw.as_slice();
    while let Some((&keep, after)) = rest.split_first() {
        let keep = usize::from(keep);
        let end = after
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or(E::Record)?;
        let suffix = &after[..end];
        // 新名稱嚴格大於前一筆：共用前綴之後的第一個位元組較大，或前一筆整個是它的前綴。
        let increasing = keep <= len
            && match name[..len].get(keep) {
                Some(&previous) => suffix.first().is_some_and(|&byte| byte > previous),
                None => !suffix.is_empty(),
            };
        let total = keep + suffix.len();
        if !increasing || total > MAX_NAME_LEN || !suffix.iter().copied().all(name_byte) {
            return Err(E::Record);
        }
        name[keep..total].copy_from_slice(suffix);
        len = total;
        let (delta, after) = varint(&after[end + 1..])?;
        codepoint = if delta & 1 == 0 {
            codepoint.checked_add(delta >> 1)
        } else {
            codepoint.checked_sub((delta >> 1) + 1)
        }
        .filter(|value| *value <= 0x10_ffff)
        .ok_or(E::Record)?;
        if records == 0 && name[..len] != *first {
            return Err(E::Index);
        }
        records = records.checked_add(1).ok_or(E::Record)?;
        each(codepoint, &name[..len]);
        rest = after;
    }
    if next.is_some_and(|next| name[..len] >= *next) {
        return Err(E::Index);
    }
    if records > 0 && records == chunk.records {
        Ok(())
    } else {
        Err(E::Record)
    }
}

fn name_byte(byte: u8) -> bool {
    byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b' ' || byte == b'-'
}

/// 最多 4 位元組的 varint（zigzag 後的碼位差值不超過 22 位元）。
fn varint(bytes: &[u8]) -> Result<(u32, &[u8]), NameDataError> {
    let mut value = 0u32;
    for (index, &byte) in bytes.iter().take(4).enumerate() {
        value |= u32::from(byte & 0x7f) << (7 * index);
        if byte & 0x80 == 0 {
            return Ok((value, &bytes[index + 1..]));
        }
    }
    Err(E::Record)
}

/// 由 LSB 起讀的位元流；讀過結尾一律回 `Truncated`，不會補零。`buf` 只保留尚未取用的 `count` 個位元。
pub(super) struct Bits<'a> {
    input: &'a [u8],
    pos: usize,
    buf: u32,
    count: u32,
}

impl<'a> Bits<'a> {
    pub(super) fn new(input: &'a [u8]) -> Self {
        Bits {
            input,
            pos: 0,
            buf: 0,
            count: 0,
        }
    }

    /// 在還有輸入時把緩衝補到至少 `need` 個位元（`need` ≤ 13）；輸入用完時保留現有位元，不補零。
    fn fill(&mut self, need: u32) {
        while self.count < need {
            let Some(&byte) = self.input.get(self.pos) else {
                return;
            };
            self.pos += 1;
            self.buf |= u32::from(byte) << self.count;
            self.count += 8;
        }
    }

    /// 取 `need` 個位元（`need` ≤ 13）。
    fn take(&mut self, need: u32) -> Result<u32, NameDataError> {
        self.fill(need);
        if self.count < need {
            return Err(E::Truncated);
        }
        let value = self.buf & ((1 << need) - 1);
        self.buf >>= need;
        self.count -= need;
        Ok(value)
    }
}

/// 快查表的位元數：碼長不超過此值的符號一次查表解出，更長的碼逐位元解。
const FAST_BITS: u32 = 9;

/// 標準 Huffman 碼表：各碼長的碼數、依（碼長、符號）排序的符號，與短碼的快查表。
/// 欄位開放給同模組的測試直接構造不完整的碼表；正式路徑只經 `Huffman::new` 建表。
pub(super) struct Huffman {
    pub(super) counts: [u16; 16],
    pub(super) symbols: [u16; 288],
    /// 以接下來 `FAST_BITS` 個位元（LSB 起）為索引，值為 `碼長 << 9 | 符號`；0 表示碼長超過 `FAST_BITS`。
    pub(super) fast: [u16; 1 << FAST_BITS],
}

impl Huffman {
    /// 由各符號的碼長（0 表示不用、其餘 ≤ 15，至多 288 個）建表；碼必須完整。
    pub(super) fn new(lengths: &[u8]) -> Result<Self, NameDataError> {
        let mut table = Huffman {
            counts: [0; 16],
            symbols: [0; 288],
            fast: [0; 1 << FAST_BITS],
        };
        if lengths.len() > table.symbols.len() {
            return Err(E::Code);
        }
        for &length in lengths {
            *table.counts.get_mut(usize::from(length)).ok_or(E::Code)? += 1;
        }
        let mut left = 1i32;
        for &count in &table.counts[1..] {
            left = (left << 1) - i32::from(count);
            if left < 0 {
                return Err(E::Code);
            }
        }
        if left != 0 {
            return Err(E::Code);
        }
        let mut offsets = [0u16; 16];
        // 標準碼：同碼長的碼依符號遞增、連續；`next[碼長]` 是下一個要指派的碼（MSB 起）。
        let mut next = [0u32; 16];
        for length in 1..15 {
            offsets[length + 1] = offsets[length] + table.counts[length];
            next[length + 1] = (next[length] + u32::from(table.counts[length])) << 1;
        }
        for (symbol, &length) in lengths.iter().enumerate() {
            if length == 0 {
                continue;
            }
            let length = usize::from(length);
            table.symbols[usize::from(offsets[length])] = symbol as u16;
            offsets[length] += 1;
            let code = next[length];
            next[length] += 1;
            if length as u32 <= FAST_BITS {
                // deflate 由 LSB 起送出碼的 MSB；快查表以實際讀到的位元順序為索引。
                let reversed = (code.reverse_bits() >> (32 - length)) as usize;
                let entry = ((length as u16) << 9) | symbol as u16;
                for slot in (reversed..1 << FAST_BITS).step_by(1 << length) {
                    table.fast[slot] = entry;
                }
            }
        }
        Ok(table)
    }

    /// 解一個符號：短碼查快查表，長碼（或輸入將盡）逐位元解。經 `new` 建立的碼完整，
    /// 15 個位元內一定落在某個碼上；只有直接構造的不完整碼表才會走到最後的 `Err`。
    pub(super) fn decode(&self, bits: &mut Bits<'_>) -> Result<u16, NameDataError> {
        bits.fill(FAST_BITS);
        let entry = self.fast[(bits.buf & ((1 << FAST_BITS) - 1)) as usize];
        let length = u32::from(entry >> 9);
        if entry != 0 && length <= bits.count {
            bits.buf >>= length;
            bits.count -= length;
            return Ok(entry & 0x1ff);
        }
        let (mut code, mut first, mut index) = (0u32, 0u32, 0usize);
        for &count in &self.counts[1..] {
            code |= bits.take(1)?;
            let count = u32::from(count);
            if code < first + count {
                return self
                    .symbols
                    .get(index + (code - first) as usize)
                    .copied()
                    .ok_or(E::Code);
            }
            index += count as usize;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(E::Code)
    }
}

/// 長度符號 257～285 的基底與額外位元數。
const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LENGTH_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
/// 距離符號 0～29 的基底與額外位元數。
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
/// 動態區塊碼長碼的傳送順序。
const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// 解壓 raw deflate 串流到 `out`；輸出必須恰好填滿 `out`，輸入必須恰好用完（只剩最後一個位元組的 0 補齊位元）。
pub(super) fn inflate(input: &[u8], out: &mut [u8]) -> Result<(), NameDataError> {
    let mut bits = Bits::new(input);
    let mut written = 0usize;
    loop {
        let last = bits.take(1)?;
        let (literals, distances) = match bits.take(2)? {
            1 => fixed_tables()?,
            2 => dynamic_tables(&mut bits)?,
            _ => return Err(E::BlockType),
        };
        codes(&mut bits, &literals, &distances, out, &mut written)?;
        if last == 1 {
            break;
        }
    }
    if written == out.len() && bits.pos == input.len() && bits.count < 8 && bits.buf == 0 {
        Ok(())
    } else {
        Err(E::Length)
    }
}

/// 固定 Huffman 碼表（RFC 1951 3.2.6）：288 個長度符號、32 個距離符號，兩者都是完整的碼。
fn fixed_tables() -> Result<(Huffman, Huffman), NameDataError> {
    let mut lengths = [8u8; 288];
    lengths[144..256].fill(9);
    lengths[256..280].fill(7);
    Ok((Huffman::new(&lengths)?, Huffman::new(&[5; 32])?))
}

/// 讀動態區塊的標頭並建立長度與距離碼表。
fn dynamic_tables(bits: &mut Bits<'_>) -> Result<(Huffman, Huffman), NameDataError> {
    let literals = bits.take(5)? as usize + 257;
    let distances = bits.take(5)? as usize + 1;
    let code_lengths = bits.take(4)? as usize + 4;
    if literals > 286 || distances > 30 {
        return Err(E::Code);
    }
    let mut order = [0u8; 19];
    for &symbol in &CODE_LENGTH_ORDER[..code_lengths] {
        order[symbol] = bits.take(3)? as u8;
    }
    let length_code = Huffman::new(&order)?;
    let total = literals + distances;
    let mut lengths = [0u8; 286 + 30];
    let mut filled = 0usize;
    while filled < total {
        let (value, repeat) = match length_code.decode(bits)? {
            symbol @ 0..=15 => (symbol as u8, 1),
            16 => (
                *lengths[..filled].last().ok_or(E::Code)?,
                3 + bits.take(2)? as usize,
            ),
            17 => (0, 3 + bits.take(3)? as usize),
            _ => (0, 11 + bits.take(7)? as usize),
        };
        if repeat > total - filled {
            return Err(E::Code);
        }
        lengths[filled..filled + repeat].fill(value);
        filled += repeat;
    }
    if lengths[256] == 0 {
        return Err(E::Code);
    }
    Ok((
        Huffman::new(&lengths[..literals])?,
        Huffman::new(&lengths[literals..total])?,
    ))
}

/// 依碼表解出一個區塊的資料，直到區塊結尾碼。
fn codes(
    bits: &mut Bits<'_>,
    literals: &Huffman,
    distances: &Huffman,
    out: &mut [u8],
    written: &mut usize,
) -> Result<(), NameDataError> {
    loop {
        let symbol = literals.decode(bits)?;
        if symbol == 256 {
            return Ok(());
        }
        if symbol < 256 {
            *out.get_mut(*written).ok_or(E::Length)? = symbol as u8;
            *written += 1;
            continue;
        }
        let index = usize::from(symbol - 257);
        let (base, extra) = LENGTH_BASE
            .get(index)
            .zip(LENGTH_EXTRA.get(index))
            .ok_or(E::Symbol)?;
        let length = usize::from(*base) + bits.take(u32::from(*extra))? as usize;
        let index = usize::from(distances.decode(bits)?);
        let (base, extra) = DIST_BASE
            .get(index)
            .zip(DIST_EXTRA.get(index))
            .ok_or(E::Symbol)?;
        let distance = usize::from(*base) + bits.take(u32::from(*extra))? as usize;
        if distance > *written {
            return Err(E::Distance);
        }
        if length > out.len() - *written {
            return Err(E::Length);
        }
        for _ in 0..length {
            out[*written] = out[*written - distance];
            *written += 1;
        }
    }
}
