//! v053：內嵌的 Unicode 名稱精確資料守門。
//!
//! 以 `#[path]` 引入產品的解壓模組 `unicode_names.rs`（它 `include!` 的產生檔與 `sw-proto` 編進執行檔的是同一份），
//! 再以 repo 的 `unicode_names.tsv` 對照：逐塊解壓出的紀錄與 .tsv 逐筆相同、名稱嚴格遞增、CJK 區間、
//! 不存在的名稱零誤認（含與 S1 雜湊鍵碰撞的名稱）、每塊不超過解壓視窗，以及 `MAX_NAME_LEN`。
//! 節點名稱沿用 S1 雜湊表時期（已登記在 L1 必要集合），內容改測精確資料。

#[path = "../src/pyre/unicode_names.rs"]
#[allow(dead_code)]
mod unicode_names;

use std::collections::{BTreeSet, HashSet};

use unicode_names::{
    for_each_record, lookup, lookup_in, CJK_UNIFIED_RANGES, MAX_CHUNK_LEN, MAX_NAME_LEN, NAME_DATA,
    WINDOW,
};

const CJK_PREFIX: &str = "CJK UNIFIED IDEOGRAPH-";
const HANGUL_PREFIX: &str = "HANGUL SYLLABLE ";

/// 對照用名稱表；以 `include_str!` 內嵌於測試執行檔（不用 `CARGO_MANIFEST_DIR`，見 `check_cfg_boundary` 的
/// test-data-path 規則），產品執行檔不含此檔。
const TSV: &str = include_str!("../src/pyre/unicode_names.tsv");

fn tsv_rows() -> Vec<(String, u32)> {
    TSV.lines()
        .map(|line| {
            let (name, hex) = line.split_once('\t').expect("名稱與碼位以 TAB 分隔");
            (
                name.to_string(),
                u32::from_str_radix(hex, 16).expect("十六進位碼位"),
            )
        })
        .collect()
}

/// 規則（CJK 統一漢字、韓文音節）以外、放進精確資料的名稱，依名稱位元組排序。
fn exact_rows() -> Vec<(String, u32)> {
    let mut rows: Vec<(String, u32)> = tsv_rows()
        .into_iter()
        .filter(|(name, _)| !name.starts_with(CJK_PREFIX) && !name.starts_with(HANGUL_PREFIX))
        .collect();
    rows.sort_unstable();
    rows
}

/// 逐塊解壓出的全部紀錄（名稱、碼位），依資料順序。
fn decoded() -> Vec<(String, u32)> {
    let mut records = Vec::new();
    for_each_record(&NAME_DATA, |codepoint, name| {
        records.push((
            String::from_utf8(name.to_vec()).expect("名稱為 ASCII"),
            codepoint,
        ))
    })
    .expect("內嵌資料每塊都通過驗證");
    records
}

#[test]
fn name_table_matches_the_tsv_exactly() {
    let expected = exact_rows();
    assert_eq!(expected.len(), 35_296, "精確資料的名稱筆數（含別名）");
    let codepoints: HashSet<u32> = expected.iter().map(|(_, codepoint)| *codepoint).collect();
    assert_eq!(
        codepoints.len(),
        34_888,
        "精確資料涵蓋的碼位數（同一碼位可有多個名稱）"
    );
    let records = decoded();
    assert_eq!(records.len(), expected.len(), "解壓出的紀錄筆數");
    let first_difference = records
        .iter()
        .zip(&expected)
        .position(|(left, right)| left != right);
    assert_eq!(first_difference, None, "解壓結果與 .tsv 不同");
}

#[test]
fn name_table_keys_are_strictly_increasing() {
    // 精確資料以名稱為鍵：全部紀錄（跨塊）嚴格遞增，索引的第一個名稱恰為各塊第一筆，查詢才能只解壓一塊。
    let records = decoded();
    let unsorted: Vec<usize> = records
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[0].0.as_bytes() >= pair[1].0.as_bytes())
        .map(|(index, _)| index)
        .collect();
    assert!(unsorted.is_empty(), "名稱未嚴格遞增：{unsorted:?}");
    let firsts: Vec<&[u8]> = NAME_DATA
        .first_names
        .strip_suffix(b"\n")
        .expect("索引以換行結尾")
        .split(|byte| *byte == b'\n')
        .collect();
    assert_eq!(firsts.len(), NAME_DATA.chunks.len(), "索引筆數等於塊數");
    let mut start = 0usize;
    for (index, chunk) in NAME_DATA.chunks.iter().enumerate() {
        assert_eq!(
            firsts[index],
            records[start].0.as_bytes(),
            "第 {index} 塊的第一個名稱"
        );
        start += usize::from(chunk.records);
    }
    assert_eq!(start, records.len(), "各塊筆數合計");
    assert_eq!(
        NAME_DATA.chunks.last().map(|chunk| chunk.end as usize),
        Some(NAME_DATA.deflate.len()),
        "最後一塊結束於壓縮資料結尾"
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
    // 精確比對沒有誤認機率（裁決上限 0）：不存在的名稱一律拒絕。探測每塊的邊界附近——第一個名稱的前一個
    // 字串、去掉最後一個字元、加一個字元、塊內最後一筆之後——以及與 S1 雜湊鍵碰撞的名稱。
    let records = exact_rows();
    let known: BTreeSet<&[u8]> = records.iter().map(|(name, _)| name.as_bytes()).collect();
    let mut probes: Vec<Vec<u8>> = vec![b"ZQAATAGFQB".to_vec(), b"ZZZZ".to_vec(), b"0".to_vec()];
    let mut start = 0usize;
    for chunk in NAME_DATA.chunks {
        let end = start + usize::from(chunk.records);
        for (name, _) in [&records[start], &records[end - 1]] {
            let name = name.as_bytes();
            let mut lowered = name.to_vec();
            *lowered.last_mut().unwrap() -= 1;
            probes.push(lowered);
            probes.push(name[..name.len() - 1].to_vec());
            probes.push([name, b"A"].concat());
            probes.push([name, b" A"].concat());
        }
        start = end;
    }
    let mut rejected = 0usize;
    for probe in probes
        .iter()
        .filter(|probe| !known.contains(probe.as_slice()))
    {
        assert_eq!(
            lookup_in(&NAME_DATA, probe),
            Ok(None),
            "{}",
            String::from_utf8_lossy(probe)
        );
        rejected += 1;
    }
    assert!(
        rejected > 4 * NAME_DATA.chunks.len(),
        "實際檢查的不存在名稱太少：{rejected}"
    );
    let (real, codepoint) = records
        .iter()
        .find(|(name, _)| name == "MATHEMATICAL MONOSPACE SMALL O")
        .expect("與碰撞名稱同鍵的表內名稱");
    assert_eq!(lookup(real.as_bytes()), Some(*codepoint));
}

#[test]
fn max_name_len_is_the_longest_tsv_name() {
    // `unicode_name` 先以長度預檢拒絕；上限必須恰為表內最長名稱，否則合法名稱會被誤拒。
    let longest = tsv_rows().iter().map(|(name, _)| name.len()).max().unwrap();
    assert_eq!(MAX_NAME_LEN, longest);
}

#[test]
fn every_chunk_fits_one_decompression_window() {
    // 查詢只配置一塊的解壓緩衝區；`MAX_CHUNK_LEN` 恰為最大塊，且不超過 32 KiB 視窗。
    let largest = NAME_DATA
        .chunks
        .iter()
        .map(|chunk| usize::from(chunk.len))
        .max()
        .expect("至少一塊");
    assert_eq!(MAX_CHUNK_LEN, largest);
    assert!(
        largest <= WINDOW,
        "最大塊 {largest} 位元組超過視窗 {WINDOW}"
    );
}
