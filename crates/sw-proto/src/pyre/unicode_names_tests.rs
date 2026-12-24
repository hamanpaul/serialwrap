//! v053：`\N{名稱}` 精確名稱資料解壓器的畸形輸入守門。
//!
//! 以測試端的位元寫入器手工構造 deflate 串流與名稱資料，逐一涵蓋解壓器拒絕的每一種情況（區塊型別、碼表、
//! 符號、距離、長度、截斷、多餘資料與補齊位元、索引、紀錄、CRC），再對內嵌資料做截斷、逐位元翻轉與隨機輸入。
//! 每個情況都必須回 `Err`（或對內嵌資料的翻轉回與原本相同的答案），不得 panic。

use super::unicode_names::{
    for_each_record, inflate, lookup_in, Bits, Chunk, Huffman, NameData, NameDataError as E,
    MAX_NAME_LEN, NAME_DATA, WINDOW,
};

/// 由 LSB 起寫的位元流（deflate 位元順序）。
#[derive(Default)]
struct BitWriter {
    bytes: Vec<u8>,
    used: u32,
}

impl BitWriter {
    /// 寫 `count` 個位元的數值（LSB 先）。
    fn bits(&mut self, value: u32, count: u32) -> &mut Self {
        for index in 0..count {
            if self.used == 0 {
                self.bytes.push(0);
            }
            let bit = ((value >> index) & 1) as u8;
            *self.bytes.last_mut().expect("剛推入") |= bit << self.used;
            self.used = (self.used + 1) % 8;
        }
        self
    }

    /// 寫 Huffman 碼（MSB 先）。
    fn code(&mut self, code: u32, length: u32) -> &mut Self {
        for index in (0..length).rev() {
            self.bits((code >> index) & 1, 1);
        }
        self
    }

    /// 以固定碼表寫一個長度／字面符號（RFC 1951 3.2.6）。
    fn fixed(&mut self, symbol: u32) -> &mut Self {
        match symbol {
            0..=143 => self.code(0x30 + symbol, 8),
            144..=255 => self.code(0x190 + symbol - 144, 9),
            256..=279 => self.code(symbol - 256, 7),
            _ => self.code(0xc0 + symbol - 280, 8),
        }
    }

    /// 最後一個位元組尚未使用的補齊位元數。
    fn padding(&self) -> u32 {
        (8 - self.used) % 8
    }

    fn finish(&self) -> Vec<u8> {
        self.bytes.clone()
    }
}

/// 一個只含字面位元組的固定碼表區塊。
fn fixed_literals(writer: &mut BitWriter, data: &[u8], last: bool) {
    writer.bits(u32::from(last), 1).bits(1, 2);
    for &byte in data {
        writer.fixed(u32::from(byte));
    }
    writer.fixed(256);
}

/// 一個只含字面位元組、作為最後區塊的固定碼表串流。
fn literal_stream(data: &[u8]) -> Vec<u8> {
    let mut writer = BitWriter::default();
    fixed_literals(&mut writer, data, true);
    writer.finish()
}

fn inflated(input: &[u8], len: usize) -> Result<Vec<u8>, E> {
    let mut out = vec![0u8; len];
    inflate(input, &mut out).map(|()| out)
}

/// 由碼長求標準 Huffman 碼（MSB 起）；與解壓器的建表規則相同。
fn canonical(lengths: &[u8]) -> Vec<u32> {
    let mut counts = [0u32; 16];
    for &length in lengths {
        counts[usize::from(length)] += 1;
    }
    counts[0] = 0;
    let mut next = [0u32; 16];
    for length in 1..16 {
        next[length] = (next[length - 1] + counts[length - 1]) << 1;
    }
    lengths
        .iter()
        .map(|&length| {
            let code = next[usize::from(length)];
            next[usize::from(length)] += 1;
            code
        })
        .collect()
}

const CODE_LENGTH_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// 動態區塊的標頭：`hlit`／`hdist` 為欄位原值，`code_code` 為碼長碼各符號的碼長，`ops` 為
/// （碼長碼符號、額外位元值、額外位元數）。回傳寫好標頭的位元流與碼長碼的標準碼。
fn dynamic_header(
    hlit: u32,
    hdist: u32,
    code_code: &[(usize, u8)],
    ops: &[(usize, u32, u32)],
) -> BitWriter {
    let mut lengths = [0u8; 19];
    for &(symbol, length) in code_code {
        lengths[symbol] = length;
    }
    let used = CODE_LENGTH_ORDER
        .iter()
        .rposition(|symbol| lengths[*symbol] != 0)
        .map_or(4, |position| (position + 1).max(4));
    let mut writer = BitWriter::default();
    writer
        .bits(1, 1)
        .bits(2, 2)
        .bits(hlit, 5)
        .bits(hdist, 5)
        .bits(used as u32 - 4, 4);
    for symbol in &CODE_LENGTH_ORDER[..used] {
        writer.bits(u32::from(lengths[*symbol]), 3);
    }
    let codes = canonical(&lengths);
    for &(symbol, extra, extra_bits) in ops {
        writer
            .code(codes[symbol], u32::from(lengths[symbol]))
            .bits(extra, extra_bits);
    }
    writer
}

/// 合法動態區塊用的碼長碼：符號 0、1、2、16、17、18 中選 4 個，各 2 位元（完整）。
const CODE_CODE: [(usize, u8); 4] = [(0, 2), (1, 2), (17, 2), (18, 2)];
/// 257 個長度／字面碼長（只有 'A'＝65 與區塊結尾 256 長 1）＋ 2 個距離碼長（各長 1）。
const OPS: [(usize, u32, u32); 7] = [
    (18, 65 - 11, 7),
    (1, 0, 0),
    (18, 138 - 11, 7),
    (18, 52 - 11, 7),
    (1, 0, 0),
    (1, 0, 0),
    (1, 0, 0),
];

/// 合法的動態區塊：解出 "AA"。
fn dynamic_aa() -> Vec<u8> {
    let mut writer = dynamic_header(0, 1, &CODE_CODE, &OPS);
    // 'A' 的碼為 0、區塊結尾為 1（各長 1 位元）。
    writer.code(0, 1).code(0, 1).code(1, 1);
    writer.finish()
}

#[test]
fn fixed_and_dynamic_blocks_with_back_references_decode() {
    assert_eq!(inflated(&literal_stream(b"AB"), 2), Ok(b"AB".to_vec()));
    assert_eq!(inflated(&dynamic_aa(), 2), Ok(b"AA".to_vec()));
    // "A" 之後以長度 3（符號 257）、距離 1（符號 0）複製，得 "AAAA"；距離 2（符號 1）得 "ABAB" 型的重疊複製。
    let mut writer = BitWriter::default();
    writer
        .bits(1, 1)
        .bits(1, 2)
        .fixed(u32::from(b'A'))
        .fixed(257)
        .code(0, 5)
        .fixed(256);
    assert_eq!(inflated(&writer.finish(), 4), Ok(b"AAAA".to_vec()));
    let mut writer = BitWriter::default();
    writer
        .bits(1, 1)
        .bits(1, 2)
        .fixed(u32::from(b'A'))
        .fixed(u32::from(b'B'))
        .fixed(258)
        .code(1, 5)
        .fixed(256);
    assert_eq!(inflated(&writer.finish(), 6), Ok(b"ABABAB".to_vec()));
    // 非最後區塊之後接最後區塊。
    let mut writer = BitWriter::default();
    fixed_literals(&mut writer, b"X", false);
    fixed_literals(&mut writer, b"Y", true);
    assert_eq!(inflated(&writer.finish(), 2), Ok(b"XY".to_vec()));
    // 長度符號帶額外位元（符號 265：11＋1 位元）與距離符號帶額外位元（符號 4：5＋1 位元）。
    let mut writer = BitWriter::default();
    writer.bits(1, 1).bits(1, 2);
    for byte in b"ABCDEF" {
        writer.fixed(u32::from(*byte));
    }
    writer
        .fixed(265)
        .bits(1, 1)
        .code(4, 5)
        .bits(1, 1)
        .fixed(256);
    assert_eq!(
        inflated(&writer.finish(), 18),
        Ok(b"ABCDEFABCDEFABCDEF".to_vec())
    );
}

#[test]
fn stored_and_reserved_block_types_are_rejected() {
    for block_type in [0, 3] {
        let mut writer = BitWriter::default();
        writer.bits(1, 1).bits(block_type, 2).bits(0, 5).bits(0, 32);
        assert_eq!(
            inflated(&writer.finish(), 0),
            Err(E::BlockType),
            "BTYPE {block_type}"
        );
    }
}

#[test]
fn truncated_streams_are_rejected() {
    assert_eq!(inflated(&[], 0), Err(E::Truncated));
    for stream in [literal_stream(b"ABCDEFGH"), dynamic_aa()] {
        for cut in 0..stream.len() {
            let result = inflated(&stream[..cut], 8);
            assert!(result.is_err(), "截斷到 {cut} 位元組仍成功");
        }
    }
    // 只剩標頭：固定區塊缺區塊結尾碼。
    let mut writer = BitWriter::default();
    writer.bits(1, 1).bits(1, 2);
    assert_eq!(inflated(&writer.finish(), 0), Err(E::Truncated));
}

#[test]
fn trailing_data_and_padding_bits_are_rejected() {
    let stream = literal_stream(b"AB");
    for extra in [0u8, 1, 0xff] {
        let longer = [stream.as_slice(), &[extra]].concat();
        assert_eq!(
            inflated(&longer, 2),
            Err(E::Length),
            "結尾多一個位元組 {extra:#x}"
        );
    }
    let mut writer = BitWriter::default();
    fixed_literals(&mut writer, b"AB", true);
    let padding = writer.padding();
    assert!(padding > 0, "前提：最後一個位元組有補齊位元");
    writer.bits(1 << (padding - 1), padding);
    assert_eq!(
        inflated(&writer.finish(), 2),
        Err(E::Length),
        "補齊位元非 0"
    );
}

#[test]
fn output_length_must_match_the_index() {
    let stream = literal_stream(b"ABC");
    assert_eq!(inflated(&stream, 2), Err(E::Length), "字面超出");
    assert_eq!(inflated(&stream, 4), Err(E::Length), "不足");
    let mut writer = BitWriter::default();
    writer
        .bits(1, 1)
        .bits(1, 2)
        .fixed(u32::from(b'A'))
        .fixed(257)
        .code(0, 5)
        .fixed(256);
    assert_eq!(inflated(&writer.finish(), 3), Err(E::Length), "複製超出");
}

#[test]
fn distances_and_symbols_outside_the_alphabet_are_rejected() {
    // 第一個符號就是複製：距離超出已解出的 0 個位元組。
    let mut writer = BitWriter::default();
    writer
        .bits(1, 1)
        .bits(1, 2)
        .fixed(257)
        .code(0, 5)
        .fixed(256);
    assert_eq!(inflated(&writer.finish(), 3), Err(E::Distance));
    let mut writer = BitWriter::default();
    writer
        .bits(1, 1)
        .bits(1, 2)
        .fixed(u32::from(b'A'))
        .fixed(257)
        .code(1, 5)
        .fixed(256);
    assert_eq!(
        inflated(&writer.finish(), 4),
        Err(E::Distance),
        "距離 2 > 1"
    );
    for symbol in [286, 287] {
        let mut writer = BitWriter::default();
        writer
            .bits(1, 1)
            .bits(1, 2)
            .fixed(u32::from(b'A'))
            .fixed(symbol)
            .code(0, 5);
        assert_eq!(
            inflated(&writer.finish(), 8),
            Err(E::Symbol),
            "長度符號 {symbol}"
        );
    }
    for symbol in [30, 31] {
        let mut writer = BitWriter::default();
        writer
            .bits(1, 1)
            .bits(1, 2)
            .fixed(u32::from(b'A'))
            .fixed(257)
            .code(symbol, 5);
        assert_eq!(
            inflated(&writer.finish(), 8),
            Err(E::Symbol),
            "距離符號 {symbol}"
        );
    }
}

#[test]
fn malformed_dynamic_headers_are_rejected() {
    // 長度／字面碼長數 287（欄位 30）、距離碼長數 31（欄位 30）超出 RFC 1951 上限。
    assert_eq!(
        inflated(&dynamic_header(30, 1, &CODE_CODE, &OPS).finish(), 2),
        Err(E::Code)
    );
    assert_eq!(
        inflated(&dynamic_header(0, 30, &CODE_CODE, &OPS).finish(), 2),
        Err(E::Code)
    );
    // 碼長碼過度訂閱、不完整、全為 0。
    let over = [(0, 1), (1, 1), (18, 1)];
    assert_eq!(
        inflated(&dynamic_header(0, 1, &over, &OPS).finish(), 2),
        Err(E::Code)
    );
    let incomplete = [(0, 2), (1, 2), (18, 2)];
    assert_eq!(
        inflated(&dynamic_header(0, 1, &incomplete, &OPS).finish(), 2),
        Err(E::Code)
    );
    assert_eq!(
        inflated(&dynamic_header(0, 1, &[], &[]).finish(), 2),
        Err(E::Code)
    );
    // 第一個碼長就用 16（重複前一個）。
    let with_16 = [(0, 2), (1, 2), (16, 2), (18, 2)];
    let ops = [(16, 0, 2)];
    assert_eq!(
        inflated(&dynamic_header(0, 1, &with_16, &ops).finish(), 2),
        Err(E::Code)
    );
    // 重複碼越過碼長總數（剩 1 個卻要 3 個以上）。
    let ops = [
        (18, 54, 7),
        (1, 0, 0),
        (18, 127, 7),
        (18, 41, 7),
        (1, 0, 0),
        (1, 0, 0),
        (17, 0, 3),
    ];
    assert_eq!(
        inflated(&dynamic_header(0, 1, &CODE_CODE, &ops).finish(), 2),
        Err(E::Code)
    );
    // 區塊結尾碼（256）碼長為 0。
    let ops = [
        (18, 54, 7),
        (1, 0, 0),
        (18, 127, 7),
        (18, 42, 7),
        (1, 0, 0),
        (1, 0, 0),
    ];
    assert_eq!(
        inflated(&dynamic_header(0, 1, &CODE_CODE, &ops).finish(), 2),
        Err(E::Code)
    );
    // 長度／字面碼不完整（65 長 1、256 長 2）。
    let with_2 = [(0, 2), (1, 2), (2, 2), (18, 2)];
    let ops = [
        (18, 54, 7),
        (1, 0, 0),
        (18, 127, 7),
        (18, 41, 7),
        (2, 0, 0),
        (1, 0, 0),
        (1, 0, 0),
    ];
    assert_eq!(
        inflated(&dynamic_header(0, 1, &with_2, &ops).finish(), 2),
        Err(E::Code)
    );
    // 距離碼不完整（只有一個長 1 的碼；產生程式所用的 zlib 一律輸出至少兩個距離碼）。
    let ops = [
        (18, 54, 7),
        (1, 0, 0),
        (18, 127, 7),
        (18, 41, 7),
        (1, 0, 0),
        (1, 0, 0),
        (0, 0, 0),
    ];
    assert_eq!(
        inflated(&dynamic_header(0, 1, &CODE_CODE, &ops).finish(), 2),
        Err(E::Code)
    );
}

#[test]
fn huffman_tables_reject_lengths_outside_the_format() {
    assert!(Huffman::new(&[16]).is_err(), "碼長 16");
    assert!(Huffman::new(&[1; 289]).is_err(), "超過 288 個符號");
    assert!(Huffman::new(&[1, 1]).is_ok());
    // 直接構造的不完整碼表：任何 15 個位元都不落在碼上，必須回錯誤而不是越界或無限迴圈。
    let empty = Huffman {
        counts: [0; 16],
        symbols: [0; 288],
        fast: [0; 512],
    };
    assert_eq!(empty.decode(&mut Bits::new(&[0xff, 0xff])), Err(E::Code));
    assert_eq!(empty.decode(&mut Bits::new(&[0xff])), Err(E::Truncated));
    // 碼數與符號表不一致（宣稱 400 個 9 位元碼）：落到符號表之外時回錯誤。
    let mut counts = [0u16; 16];
    counts[9] = 400;
    let inconsistent = Huffman {
        counts,
        symbols: [0; 288],
        fast: [0; 512],
    };
    let mut writer = BitWriter::default();
    writer.code(300, 9);
    assert_eq!(
        inconsistent.decode(&mut Bits::new(&writer.finish())),
        Err(E::Code)
    );
}

#[test]
fn random_streams_never_panic() {
    let mut state = 0x5eed_0005_u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut accepted = 0usize;
    for _ in 0..20_000 {
        let len = (next() % 48) as usize;
        let mut input: Vec<u8> = (0..len).map(|_| next() as u8).collect();
        // 一半的輸入以固定或動態區塊標頭開始，讓解碼走得更深。
        if let Some(first) = input.first_mut() {
            if next() % 2 == 0 {
                *first = (*first & !0b110) | (((next() % 2 + 1) as u8) << 1);
            }
        }
        let mut out = vec![0u8; (next() % 64) as usize];
        if inflate(&input, &mut out).is_ok() {
            accepted += 1;
        }
    }
    // 只要求不 panic；接受的隨機輸入必然極少。
    assert!(accepted < 1_000, "隨機輸入被接受太多次：{accepted}");
}

/// 測試端的名稱資料：每塊為（原始紀錄串流、第一個名稱、筆數），各以固定碼表字面區塊壓縮。
struct Owned {
    first_names: Vec<u8>,
    chunks: Vec<Chunk>,
    deflate: Vec<u8>,
}

impl Owned {
    fn from_raw(parts: &[(Vec<u8>, &str, u16)]) -> Self {
        let mut owned = Owned {
            first_names: Vec::new(),
            chunks: Vec::new(),
            deflate: Vec::new(),
        };
        for (raw, first, records) in parts {
            owned.deflate.extend(literal_stream(raw));
            owned.first_names.extend(first.as_bytes());
            owned.first_names.push(b'\n');
            owned.chunks.push(Chunk {
                end: owned.deflate.len() as u32,
                len: raw.len() as u16,
                records: *records,
                crc32: crc32fast::hash(raw),
            });
        }
        owned
    }

    fn from_records(chunks: &[&[(&str, u32)]]) -> Self {
        let parts: Vec<(Vec<u8>, &str, u16)> = chunks
            .iter()
            .map(|records| (stream(records), records[0].0, records.len() as u16))
            .collect();
        Owned::from_raw(&parts)
    }

    fn view(&self) -> NameData<'_> {
        NameData {
            first_names: &self.first_names,
            chunks: &self.chunks,
            deflate: &self.deflate,
        }
    }
}

fn zigzag(delta: i64) -> Vec<u8> {
    let mut value = if delta >= 0 {
        (delta as u64) << 1
    } else {
        ((-delta as u64) << 1) - 1
    };
    let mut out = Vec::new();
    loop {
        let low = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(low);
            return out;
        }
        out.push(low | 0x80);
    }
}

/// 與產生程式相同的塊內紀錄串流（前綴共用、其餘名稱、換行、zigzag varint 碼位差值）。
fn stream(records: &[(&str, u32)]) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut previous, mut codepoint) = (&b""[..], 0i64);
    for (name, value) in records {
        let name = name.as_bytes();
        let keep = name
            .iter()
            .zip(previous)
            .take_while(|(left, right)| left == right)
            .count();
        out.push(keep as u8);
        out.extend(&name[keep..]);
        out.push(b'\n');
        out.extend(zigzag(i64::from(*value) - codepoint));
        previous = name;
        codepoint = i64::from(*value);
    }
    out
}

const FIRST: &[(&str, u32)] = &[("ALPHA", 0x41), ("ALPHABET", 0x10ffff), ("BETA", 0)];
const SECOND: &[(&str, u32)] = &[("GAMMA", 0x393), ("GAMMA RAY", 0x1f300)];

#[test]
fn hand_built_name_data_answers_exactly() {
    let owned = Owned::from_records(&[FIRST, SECOND]);
    let data = owned.view();
    for (name, codepoint) in FIRST.iter().chain(SECOND) {
        assert_eq!(
            lookup_in(&data, name.as_bytes()),
            Ok(Some(*codepoint)),
            "{name}"
        );
    }
    for absent in [
        "",
        "A",
        "ALPH",
        "ALPHAB",
        "ALPHABETS",
        "B",
        "BETAA",
        "C",
        "GAMMA R",
        "ZZ",
    ] {
        assert_eq!(lookup_in(&data, absent.as_bytes()), Ok(None), "{absent}");
    }
    let mut all = Vec::new();
    for_each_record(&data, |codepoint, name| {
        all.push((name.to_vec(), codepoint))
    })
    .unwrap();
    assert_eq!(all.len(), FIRST.len() + SECOND.len());
}

#[test]
fn inconsistent_indexes_are_rejected() {
    let good = Owned::from_records(&[FIRST, SECOND]);
    let probe = b"GAMMA";
    let check = |owned: &Owned, expected: E, what: &str| {
        assert_eq!(lookup_in(&owned.view(), probe), Err(expected), "{what}");
        assert_eq!(
            for_each_record(&owned.view(), |_, _| {}),
            Err(expected),
            "{what}"
        );
    };
    let mut owned = Owned::from_records(&[FIRST, SECOND]);
    owned.first_names.pop();
    check(&owned, E::Index, "索引不以換行結尾");
    let mut owned = Owned::from_records(&[FIRST, SECOND]);
    owned.first_names.extend(b"ZETA\n");
    check(&owned, E::Index, "索引多於塊數");
    let mut owned = Owned::from_records(&[FIRST, SECOND]);
    owned.chunks.push(good.chunks[1]);
    check(&owned, E::Index, "塊數多於索引");
    let mut owned = Owned::from_records(&[FIRST, SECOND]);
    owned.first_names = b"GAMMA\nALPHA\n".to_vec();
    check(&owned, E::Index, "索引未遞增");
    let mut owned = Owned::from_records(&[FIRST, SECOND]);
    owned.first_names = b"ALPHA\nALPHA\n".to_vec();
    assert_eq!(lookup_in(&owned.view(), probe), Err(E::Index), "索引重複");
    let mut owned = Owned::from_records(&[FIRST, SECOND]);
    owned.first_names = b"ALPHA\nGAMMA RAY\n".to_vec();
    assert_eq!(
        lookup_in(&owned.view(), b"GAMMA RAY"),
        Err(E::Index),
        "塊內第一筆與索引不同"
    );
    let mut owned = Owned::from_records(&[FIRST, SECOND]);
    owned.chunks[1].end += 1;
    check(&owned, E::Index, "結束位移越過壓縮資料");
    let mut owned = Owned::from_records(&[FIRST, SECOND]);
    owned.chunks[0].end = owned.chunks[1].end + 1;
    assert_eq!(
        lookup_in(&owned.view(), probe),
        Err(E::Index),
        "開始位移大於結束位移"
    );
    // 第一塊的紀錄跨進第二塊的範圍（ALPHA ≤ BETA，但 BETA ≥ 下一塊第一個名稱 BAD）。
    let overlap = Owned::from_records(&[FIRST, &[("BAD", 1), ("BIG", 2)]]);
    assert_eq!(
        lookup_in(&overlap.view(), b"ALPHA"),
        Err(E::Index),
        "紀錄跨塊"
    );
}

#[test]
fn chunk_lengths_and_checksums_must_match() {
    let mut owned = Owned::from_records(&[FIRST]);
    owned.chunks[0].len = (WINDOW + 1) as u16;
    assert_eq!(
        lookup_in(&owned.view(), b"ALPHA"),
        Err(E::Length),
        "超過 32 KiB 視窗"
    );
    let mut owned = Owned::from_records(&[FIRST]);
    owned.chunks[0].len += 1;
    assert_eq!(
        lookup_in(&owned.view(), b"ALPHA"),
        Err(E::Length),
        "長度不符"
    );
    let mut owned = Owned::from_records(&[FIRST]);
    owned.chunks[0].crc32 ^= 1;
    assert_eq!(lookup_in(&owned.view(), b"ALPHA"), Err(E::Checksum));
}

#[test]
fn malformed_records_are_rejected() {
    let long = "A".repeat(MAX_NAME_LEN + 1);
    let mut too_long = vec![0u8];
    too_long.extend(long.as_bytes());
    too_long.extend(b"\n\x00");
    let mut beyond_unicode = b"\x00A\n".to_vec();
    beyond_unicode.extend(zigzag(0x11_0000));
    let cases: [(&str, Vec<u8>, u16); 13] = [
        ("缺換行", b"\x00A".to_vec(), 1),
        ("小寫字母", b"\x00a\n\x00".to_vec(), 1),
        ("共用前綴長於前一筆", b"\x00A\n\x02\x02B\n\x02".to_vec(), 2),
        ("重複名稱", b"\x00A\n\x02\x01\n\x02".to_vec(), 2),
        ("遞減", b"\x00B\n\x02\x00A\n\x02".to_vec(), 2),
        ("共用前綴不是最長", b"\x00AB\n\x02\x00AC\n\x02".to_vec(), 2),
        ("空名稱", b"\x00\n\x00".to_vec(), 1),
        ("名稱過長", too_long, 1),
        (
            "varint 超過 4 位元組",
            b"\x00A\n\x80\x80\x80\x80\x00".to_vec(),
            1,
        ),
        ("varint 截斷", b"\x00A\n\x80".to_vec(), 1),
        ("碼位小於 0", b"\x00A\n\x01".to_vec(), 1),
        ("碼位超出 Unicode", beyond_unicode, 1),
        ("筆數不符", b"\x00A\n\x02".to_vec(), 2),
    ];
    for (what, raw, records) in cases {
        let owned = Owned::from_raw(&[(raw, "A", records)]);
        let result = lookup_in(&owned.view(), b"A");
        assert!(
            matches!(result, Err(E::Record) | Err(E::Index)),
            "{what}：{result:?}"
        );
    }
    let empty = Owned::from_raw(&[(Vec::new(), "A", 0)]);
    assert_eq!(lookup_in(&empty.view(), b"A"), Err(E::Record), "零筆");
}

#[test]
fn embedded_data_uses_only_fixed_and_dynamic_blocks() {
    // 產生程式（zlib level 9）實際輸出的區塊型別：兩種都出現，stored 不出現；解壓器只支援這兩種。
    let mut types = [0usize; 4];
    let mut start = 0usize;
    for chunk in NAME_DATA.chunks {
        let first = NAME_DATA.deflate[start];
        types[usize::from((first >> 1) & 0b11)] += 1;
        start = chunk.end as usize;
    }
    assert_eq!(types[0], 0, "stored 區塊");
    assert_eq!(types[3], 0, "保留型別");
    assert!(
        types[1] > 0 && types[2] > 0,
        "固定與動態區塊都要出現：{types:?}"
    );
}

#[test]
fn embedded_data_detects_truncation_and_bit_flips() {
    let firsts: Vec<&[u8]> = NAME_DATA
        .first_names
        .strip_suffix(b"\n")
        .unwrap()
        .split(|byte| *byte == b'\n')
        .collect();
    let answers: Vec<Option<u32>> = firsts
        .iter()
        .map(|first| lookup_in(&NAME_DATA, first).expect("內嵌資料完好"))
        .collect();
    assert!(answers.iter().all(Option::is_some));
    let mut start = 0usize;
    let mut chunks = NAME_DATA.chunks.to_vec();
    let mut deflate = NAME_DATA.deflate.to_vec();
    for index in 0..chunks.len() {
        let end = chunks[index].end as usize;
        // 少一個位元組：該塊解壓必須失敗。
        chunks[index].end -= 1;
        let data = NameData {
            first_names: NAME_DATA.first_names,
            chunks: &chunks,
            deflate: &deflate,
        };
        assert!(
            lookup_in(&data, firsts[index]).is_err(),
            "第 {index} 塊截斷"
        );
        chunks[index].end += 1;
        // 逐塊翻轉 8 個位置的位元：必須回錯誤，或（翻到不影響輸出的位元時）回與原本相同的答案。
        for step in 0..8 {
            let bit = (start * 8 + step * (end - start) + index) % ((end - start) * 8) + start * 8;
            deflate[bit / 8] ^= 1 << (bit % 8);
            let data = NameData {
                first_names: NAME_DATA.first_names,
                chunks: &chunks,
                deflate: &deflate,
            };
            let result = lookup_in(&data, firsts[index]);
            assert!(
                result.is_err() || result == Ok(answers[index]),
                "第 {index} 塊翻轉位元 {bit}：{result:?}"
            );
            deflate[bit / 8] ^= 1 << (bit % 8);
        }
        start = end;
    }
    // 整份壓縮資料截在中段：之後的塊位移越界。
    let half = &NAME_DATA.deflate[..NAME_DATA.deflate.len() / 2];
    let data = NameData {
        first_names: NAME_DATA.first_names,
        chunks: NAME_DATA.chunks,
        deflate: half,
    };
    assert_eq!(lookup_in(&data, firsts[firsts.len() - 1]), Err(E::Index));
    // 最小一塊的每一個位元都翻轉一次。
    let (smallest, _) = NAME_DATA
        .chunks
        .iter()
        .enumerate()
        .min_by_key(|(index, chunk)| {
            chunk.end
                - index
                    .checked_sub(1)
                    .map_or(0, |previous| NAME_DATA.chunks[previous].end)
        })
        .unwrap();
    let begin = smallest
        .checked_sub(1)
        .map_or(0, |previous| NAME_DATA.chunks[previous].end as usize);
    for bit in begin * 8..NAME_DATA.chunks[smallest].end as usize * 8 {
        deflate[bit / 8] ^= 1 << (bit % 8);
        let data = NameData {
            first_names: NAME_DATA.first_names,
            chunks: NAME_DATA.chunks,
            deflate: &deflate,
        };
        let result = lookup_in(&data, firsts[smallest]);
        assert!(
            result.is_err() || result == Ok(answers[smallest]),
            "最小塊翻轉位元 {bit}：{result:?}"
        );
        deflate[bit / 8] ^= 1 << (bit % 8);
    }
}
