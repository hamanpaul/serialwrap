//! v053 體積 S1：內嵌的 Unicode 名稱雜湊表守門。
//!
//! 直接 `include!` 產生檔（與 `sw-proto` 編進執行檔的是同一份資料），再以 repo 的 `unicode_names.tsv`
//! 重新計算一次，確認逐筆相同、表內 44 位元鍵沒有碰撞，並核對誤認機率上限。

include!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/src/pyre/unicode_names_table.rs"
));

use sha2::{Digest, Sha256};

/// 每筆 8 位元組：高 44 位元是名稱鍵，低 20 位元是碼位。
const CODEPOINT_BITS: u32 = 20;
const CJK_PREFIX: &str = "CJK UNIFIED IDEOGRAPH-";
const HANGUL_PREFIX: &str = "HANGUL SYLLABLE ";

fn tsv_rows() -> Vec<(String, u32)> {
    let text = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/pyre/unicode_names.tsv"
    ))
    .expect("讀取 unicode_names.tsv");
    text.lines()
        .map(|line| {
            let (name, hex) = line.split_once('\t').expect("名稱與碼位以 TAB 分隔");
            (
                name.to_string(),
                u32::from_str_radix(hex, 16).expect("十六進位碼位"),
            )
        })
        .collect()
}

/// 名稱鍵：名稱位元組的 SHA-256 前 8 位元組（big-endian）右移 20 位元。
fn name_key(name: &str) -> u64 {
    let digest = Sha256::digest(name.as_bytes());
    let mut prefix = [0u8; 8];
    prefix.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(prefix) >> CODEPOINT_BITS
}

fn hashed_rows() -> Vec<(String, u32)> {
    tsv_rows()
        .into_iter()
        .filter(|(name, _)| !name.starts_with(CJK_PREFIX) && !name.starts_with(HANGUL_PREFIX))
        .collect()
}

#[test]
fn name_table_matches_the_tsv_exactly() {
    let mut expected: Vec<u64> = hashed_rows()
        .iter()
        .map(|(name, codepoint)| {
            assert!(
                *codepoint < 1 << CODEPOINT_BITS,
                "{name} 的碼位放不進 20 位元"
            );
            (name_key(name) << CODEPOINT_BITS) | u64::from(*codepoint)
        })
        .collect();
    expected.sort_unstable();
    assert_eq!(expected.len(), 35_296, "以雜湊查詢的名稱筆數");
    assert_eq!(NAME_TABLE.len(), expected.len(), "表的筆數");
    let first_difference = NAME_TABLE
        .iter()
        .zip(&expected)
        .position(|(left, right)| left != right);
    assert_eq!(first_difference, None, "內嵌表與 .tsv 重新計算的結果不同");
}

#[test]
fn name_table_keys_are_strictly_increasing() {
    // 表依值排序；鍵（高 44 位元）嚴格遞增即代表表內任兩個名稱的鍵都不相同，查表不會落到別人的碼位。
    let collisions: Vec<(usize, u64)> = NAME_TABLE
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[0] >> CODEPOINT_BITS >= pair[1] >> CODEPOINT_BITS)
        .map(|(index, pair)| (index, pair[1] >> CODEPOINT_BITS))
        .collect();
    assert!(
        collisions.is_empty(),
        "鍵未嚴格遞增（碰撞或未排序）：{collisions:?}"
    );
}

#[test]
fn cjk_unified_ranges_match_the_tsv() {
    let mut codepoints: Vec<u32> = tsv_rows()
        .into_iter()
        .filter(|(name, _)| name.starts_with(CJK_PREFIX))
        .map(|(name, codepoint)| {
            assert_eq!(
                &name[CJK_PREFIX.len()..],
                format!("{codepoint:X}"),
                "CJK 名稱必須由碼位推導"
            );
            codepoint
        })
        .collect();
    codepoints.sort_unstable();
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for codepoint in codepoints {
        match ranges.last_mut() {
            Some(last) if last.1 + 1 == codepoint => last.1 = codepoint,
            _ => ranges.push((codepoint, codepoint)),
        }
    }
    assert_eq!(CJK_UNIFIED_RANGES, ranges.as_slice());
}

#[test]
fn false_positive_bound_is_within_the_ruling() {
    // 不在表內、也不屬於 CJK／韓文推導規則的名稱，只有在它的 44 位元鍵恰好等於表內某一鍵時才會被誤認。
    // 以 SHA-256 輸出近似均勻分布：P(誤認) ≤ N / 2^44；N = 35,296 時約 2.0e-9，裁決上限 1e-8。
    let entries = NAME_TABLE.len() as f64;
    let bound = entries / 2f64.powi(64 - CODEPOINT_BITS as i32);
    assert!(bound <= 1e-8, "誤認機率上限 {bound:e} 超過 1e-8");
    assert_eq!(
        std::mem::size_of_val(NAME_TABLE),
        8 * NAME_TABLE.len(),
        "每筆 8 位元組"
    );
}

#[test]
fn max_name_len_is_the_longest_tsv_name() {
    // `unicode_name` 先以長度預檢拒絕；上限必須恰為表內最長名稱，否則合法名稱會被誤拒。
    let longest = tsv_rows().iter().map(|(name, _)| name.len()).max().unwrap();
    assert_eq!(MAX_NAME_LEN, longest);
}
