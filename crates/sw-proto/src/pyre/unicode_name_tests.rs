//! v053 體積 S1：`\N{名稱}` 查表的逐一等價、正規化、拒收與「執行檔不內嵌 .tsv」守門。
//!
//! 對照來源是 repo 的 `unicode_names.tsv`，一律在執行期讀檔；本檔不得以 `include_str!`／`include_bytes!`
//! 內嵌它，否則「執行檔不含 .tsv 內容」的位元組特徵檢查會被測試自己污染。檔案位於執行期資料根之下：
//! 與 `tests/common::data_root()` 相同，`SW_TEST_DATA_DIR`（Windows 交叉執行時是 win-runner 的 staging）優先，
//! 未設定時才退回編譯期的 repo 根；資料根缺檔時直接失敗。

use std::collections::HashSet;
use std::path::PathBuf;

use super::unicode_tables::unicode_name;

/// 名稱表允許的字元（大寫英文字母、數字、空白、連字號）。
const NAME_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789 -";

fn tsv_path() -> PathBuf {
    let root = match std::env::var_os("SW_TEST_DATA_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."),
    };
    root.join("crates/sw-proto/src/pyre/unicode_names.tsv")
}

fn tsv_text() -> String {
    let path = tsv_path();
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("讀取 {}：{error}", path.display()))
}

fn tsv_rows(text: &str) -> Vec<(&str, char)> {
    text.lines()
        .map(|line| {
            let (name, hex) = line.split_once('\t').expect("名稱與碼位以 TAB 分隔");
            let codepoint = u32::from_str_radix(hex, 16).expect("十六進位碼位");
            (name, char::from_u32(codepoint).expect("合法碼位"))
        })
        .collect()
}

/// 插樁時保留每個壓縮塊首尾、推導名稱區間首尾與固定種子樣本；一般執行仍逐名窮舉。
fn coverage_rows<'a>(rows: &[(&'a str, char)]) -> Vec<(&'a str, char)> {
    select_coverage_rows(rows, std::env::var("SW_COVERAGE_INSTRUMENTED").as_deref() == Ok("1"))
}

fn select_coverage_rows<'a>(rows: &[(&'a str, char)], instrumented: bool) -> Vec<(&'a str, char)> {
    if !instrumented {
        return rows.to_vec();
    }
    let mut selected = std::collections::BTreeSet::new();
    let first: Vec<&str> = std::str::from_utf8(super::unicode_names::NAME_DATA.first_names)
        .expect("名稱索引為 ASCII").lines().collect();
    for name in first {
        let index = rows.binary_search_by_key(&name, |(name, _)| *name).expect("塊首位於 TSV");
        selected.insert(index);
        if index > 0 { selected.insert(index - 1); }
    }
    selected.extend([0, rows.len() - 1]);
    let max_len = rows.iter().map(|(name, _)| name.len()).max().expect("名稱表非空");
    for (index, (name, ch)) in rows.iter().enumerate() {
        let cp = *ch as u32;
        if name.len() == max_len || name.starts_with("CJK UNIFIED IDEOGRAPH-") &&
            super::unicode_names::CJK_UNIFIED_RANGES.iter().any(|&(a,b)| cp == a || cp == b)
            || name.starts_with("HANGUL SYLLABLE ") &&
                ((cp - 0xac00) % 28 <= 1 || cp < 0xac00 + 28 || cp == 0xd7a3)
        { selected.insert(index); }
    }
    let mut rng = Rng(0x5eed_c053);
    for _ in 0..256 { selected.insert(rng.below(rows.len())); }
    eprintln!("SW_COVERAGE_INSTRUMENTED: Unicode 名稱抽樣 {} / {}", selected.len(), rows.len());
    selected.into_iter().map(|i| rows[i]).collect()
}

#[test]
fn coverage_sample_is_stable_and_keeps_all_index_and_algorithm_boundaries() {
    let text = tsv_text(); let rows = tsv_rows(&text);
    let sampled = select_coverage_rows(&rows, true);
    assert_eq!(sampled, select_coverage_rows(&rows, true));
    assert_eq!(select_coverage_rows(&rows, false), rows);
    assert!(sampled.len() < rows.len() / 10);
    let names: HashSet<_> = sampled.iter().map(|(name, _)| *name).collect();
    // 從獨立 TSV 求出合法長度上限，不能沿用產品常數而漏驗同時改壞的邊界。
    let max_len = rows.iter().map(|(name, _)| name.len()).max().unwrap();
    for &(name, expected) in rows.iter().filter(|(name, _)| name.len() == max_len) {
        assert!(names.contains(name), "抽樣遺漏最長合法名稱：{name}");
        assert_eq!(unicode_name(name), Some(expected), "上限長度仍須可解析");
        assert_eq!(unicode_name(&format!("{name}A")), None, "超出上限須拒收");
    }
    for name in std::str::from_utf8(super::unicode_names::NAME_DATA.first_names).unwrap().lines() {
        let index = rows.binary_search_by_key(&name, |(name, _)| *name).unwrap();
        assert!(names.contains(name));
        if index > 0 { assert!(names.contains(rows[index-1].0)); }
    }
    let codepoints: HashSet<_> = sampled.iter().map(|(_, ch)| *ch as u32).collect();
    for &(start, end) in super::unicode_names::CJK_UNIFIED_RANGES { assert!(codepoints.contains(&start)); assert!(codepoints.contains(&end)); }
    for cp in 0xac00..0xac00+28 { assert!(codepoints.contains(&cp)); }
    assert!(codepoints.contains(&0xd7a3));
}

/// 固定種子的 xorshift64*，讓拒收測試每次產生同一組名稱（可重現）。
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// 平行驗證的工作執行緒數：配合 `RUST_TEST_THREADS` 與可用核心數（上限 4），消除大型唯讀窮舉迴圈在
/// 尾段只佔單核的閒置，不改動任何測試案例、隨機種子或斷言集合。
fn verification_workers() -> usize {
    let avail = std::thread::available_parallelism()
        .map(usize::from)
        .unwrap_or(1)
        .clamp(1, 4);
    match std::env::var("RUST_TEST_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    {
        Some(n) if n >= 1 => n.min(avail),
        _ => avail,
    }
}

/// 將唯讀切片等分為 `verification_workers()` 份於 `std::thread::scope` 平行驗證；任一執行緒 panic 即失敗。
fn for_each_chunk_parallel<T: Sync>(items: &[T], work: impl Fn(&[T]) + Sync) {
    let workers = verification_workers();
    if workers <= 1 || items.len() < workers * 64 {
        work(items);
        return;
    }
    let chunk_size = items.len().div_ceil(workers);
    std::thread::scope(|scope| {
        for chunk in items.chunks(chunk_size) {
            scope.spawn(|| work(chunk));
        }
    });
}

#[test]
fn every_tsv_name_resolves_to_its_codepoint() {
    let text = tsv_text();
    let rows = tsv_rows(&text);
    assert_eq!(rows.len(), 143_514, "名稱表列數");
    let sampled = coverage_rows(&rows);
    let mismatches: Vec<String> = sampled
        .iter()
        .filter(|(name, expected)| unicode_name(name) != Some(*expected))
        .take(20)
        .map(|(name, expected)| {
            format!(
                "{name} → {:?}（預期 U+{:04X}）",
                unicode_name(name),
                *expected as u32
            )
        })
        .collect();
    assert!(
        mismatches.is_empty(),
        "名稱解析與 .tsv 不同：{mismatches:?}"
    );
}

#[test]
fn ascii_case_is_folded_like_the_current_table() {
    // 現行實作只做 ASCII 大寫化（含 CJK／韓文等推導名稱）；大小寫混用的名稱必須解析到同一碼位。
    let text = tsv_text();
    let mut rng = Rng(0x5eed_0001);
    // 先依原種子決定性產生與單執行緒完全相同的測試對，再平行驗證每一筆。
    let cases: Vec<(String, String, char)> = coverage_rows(&tsv_rows(&text))
        .into_iter()
        .map(|(name, expected)| {
            let lower = name.to_ascii_lowercase();
            let mixed: String = name
                .chars()
                .map(|ch| {
                    if rng.below(2) == 0 {
                        ch.to_ascii_lowercase()
                    } else {
                        ch
                    }
                })
                .collect();
            (lower, mixed, expected)
        })
        .collect();
    for_each_chunk_parallel(&cases, |chunk| {
        for (lower, mixed, expected) in chunk {
            assert_eq!(unicode_name(lower), Some(*expected), "{lower}");
            assert_eq!(unicode_name(mixed), Some(*expected), "{mixed}");
        }
    });
}

#[test]
fn aliases_resolve_like_the_current_table() {
    // `pyre_unicode_aliases.tsv` 的別名已併入名稱表；抽查控制字元、縮寫與更正名。
    for (name, codepoint) in [
        ("LINE FEED", 0x0a),
        ("LF", 0x0a),
        ("NEW LINE", 0x0a),
        ("BYTE ORDER MARK", 0xfeff),
        ("NBSP", 0xa0),
        ("ZWJ", 0x200d),
        ("NULL", 0x00),
        ("DELETE", 0x7f),
        (
            "PRESENTATION FORM FOR VERTICAL RIGHT WHITE LENTICULAR BRACKET",
            0xfe18,
        ),
    ] {
        assert_eq!(unicode_name(name), char::from_u32(codepoint), "{name}");
        assert_eq!(
            unicode_name(&name.to_ascii_lowercase()),
            char::from_u32(codepoint),
            "{name}"
        );
    }
}

#[test]
fn hash_key_collision_with_a_table_name_is_rejected() {
    // 離線搜尋所得：`ZQAATAGFQB` 不在名稱表內，但它的 SHA-256 前 8 位元組（big-endian）右移 20 位元
    // （S1 雜湊表的 44 位元名稱鍵）與表內 `MATHEMATICAL MONOSPACE SMALL O`（U+1D698）相同。
    // 只比鍵的實作會把它誤認成 U+1D698；精確比對完整名稱必須拒絕（CPython 3.12.3 亦拒絕）。
    use sha2::{Digest, Sha256};

    let key = |name: &str| {
        let digest = Sha256::digest(name.as_bytes());
        u64::from_be_bytes(<[u8; 8]>::try_from(&digest[..8]).expect("8 位元組")) >> 20
    };
    let (fake, real) = ("ZQAATAGFQB", "MATHEMATICAL MONOSPACE SMALL O");
    assert_eq!(key(fake), key(real), "前提：兩個名稱的 44 位元鍵相同");
    let text = tsv_text();
    let known: HashSet<&str> = tsv_rows(&text).iter().map(|(name, _)| *name).collect();
    assert!(known.contains(real), "前提：{real} 在名稱表內");
    assert!(!known.contains(fake), "前提：{fake} 不在名稱表內");
    assert_eq!(unicode_name(real), Some('\u{1d698}'));
    for probe in [fake.to_string(), fake.to_ascii_lowercase()] {
        assert_eq!(unicode_name(&probe), None, "{probe}");
    }
}

#[test]
fn whitespace_and_underscore_variants_are_rejected() {
    // 現行實作不做空白或底線正規化：只要與表內名稱不逐字相同（忽略 ASCII 大小寫）就拒絕。
    let text = tsv_text();
    let rows = tsv_rows(&text);
    let known: HashSet<&str> = rows.iter().map(|(name, _)| *name).collect();
    for_each_chunk_parallel(&coverage_rows(&rows), |chunk| {
        for (name, _) in chunk {
            let mut variants = vec![
                format!(" {name}"),
                format!("{name} "),
                format!("{name}\t"),
                format!("{name}\n"),
                format!("\u{a0}{name}"),
                name.replace(' ', "_"),
                name.replace(' ', "  "),
                name.replace(' ', "\t"),
                name.replace(' ', ""),
                name.replace('-', " "),
                name.replace('-', "_"),
            ];
            variants.retain(|variant| variant != name && !known.contains(variant.as_str()));
            for variant in variants {
                assert_eq!(unicode_name(&variant), None, "{variant:?}");
            }
        }
    });
}

#[test]
fn non_ascii_lookalikes_are_rejected() {
    // ASCII 大寫化不會把這些字元變成表內名稱。
    for name in [
        "ＡＢＡＣＵＳ",
        "ABACUſ",
        "\u{212a}EYBOARD",
        "LATİN SMALL LETTER A",
        "LATIN SMALL LETTER A\u{0301}",
        "CJK UNIFIED IDEOGRAPH-４E00",
        "HANGUL SYLLABLE ＧＡ",
        "",
        "\u{0}",
        "ABACUS\u{0}",
    ] {
        assert_eq!(unicode_name(name), None, "{name:?}");
    }
}

#[test]
fn random_names_are_rejected() {
    let text = tsv_text();
    let known: HashSet<String> = tsv_rows(&text)
        .into_iter()
        .map(|(name, _)| name.to_string())
        .collect();
    let mut rng = Rng(0x5eed_0002);
    let count = if std::env::var("SW_COVERAGE_INSTRUMENTED").as_deref() == Ok("1") { 512 } else { 200_000 };
    let mut probes = Vec::with_capacity(count);
    while probes.len() < count {
        let length = 1 + rng.below(48);
        let name: String = (0..length)
            .map(|_| NAME_ALPHABET[rng.below(NAME_ALPHABET.len())] as char)
            .collect();
        if known.contains(&name) {
            continue;
        }
        probes.push(name);
    }
    for_each_chunk_parallel(&probes, |chunk| {
        for name in chunk {
            assert_eq!(unicode_name(name), None, "{name:?}");
        }
    });
}

#[test]
fn single_character_edits_are_rejected() {
    // 每個表內名稱各做一次「改一字元」「刪一字元」「插一字元」；結果若不在表內就必須拒絕。
    let text = tsv_text();
    let rows = tsv_rows(&text);
    let known: HashSet<&str> = rows.iter().map(|(name, _)| *name).collect();
    let mut rng = Rng(0x5eed_0003);
    let mut probes: Vec<(&str, String)> = Vec::with_capacity(rows.len() * 3);
    let sampled = coverage_rows(&rows);
    for (name, _) in &sampled {
        let bytes = name.as_bytes();
        let position = rng.below(bytes.len());
        let mut index = rng.below(NAME_ALPHABET.len());
        if NAME_ALPHABET[index] == bytes[position] {
            index = (index + 1) % NAME_ALPHABET.len();
        }
        let mut substituted = bytes.to_vec();
        substituted[position] = NAME_ALPHABET[index];
        let mut deleted = bytes.to_vec();
        deleted.remove(position);
        let mut inserted = bytes.to_vec();
        inserted.insert(
            rng.below(bytes.len() + 1),
            NAME_ALPHABET[rng.below(NAME_ALPHABET.len())],
        );
        for edited in [substituted, deleted, inserted] {
            let edited = String::from_utf8(edited).expect("ASCII");
            if known.contains(edited.as_str()) {
                continue;
            }
            probes.push((*name, edited));
        }
    }
    let minimum = if sampled.len() == rows.len() { 400_000 } else { sampled.len() };
    assert!(probes.len() > minimum, "實際檢查的變造名稱太少：{}", probes.len());
    for_each_chunk_parallel(&probes, |chunk| {
        for (name, edited) in chunk {
            assert_eq!(unicode_name(edited), None, "{name} → {edited:?}");
        }
    });
}

#[test]
fn cjk_names_outside_the_unified_ranges_are_rejected() {
    let text = tsv_text();
    let rows = tsv_rows(&text);
    let cjk: HashSet<u32> = rows
        .iter()
        .filter(|(name, _)| name.starts_with("CJK UNIFIED IDEOGRAPH-"))
        .map(|(_, ch)| *ch as u32)
        .collect();
    assert_eq!(cjk.len(), 97_046, "CJK 統一漢字筆數");
    // 每一段的前一碼與後一碼（不在表內者）都要拒絕；另含 0、BMP 尾、平面上限與超出 Unicode 的值。
    let mut probes: Vec<u32> = vec![0, 0x41, 0x33ff, 0xffff, 0x10ffff, 0x110000, 0xffff_ffff];
    for &codepoint in &cjk {
        for neighbour in [codepoint.wrapping_sub(1), codepoint + 1] {
            if !cjk.contains(&neighbour) {
                probes.push(neighbour);
            }
        }
    }
    for codepoint in probes {
        let name = format!("CJK UNIFIED IDEOGRAPH-{codepoint:X}");
        assert_eq!(unicode_name(&name), None, "{name}");
    }
    for name in [
        "CJK UNIFIED IDEOGRAPH-",
        "CJK UNIFIED IDEOGRAPH-04E00",
        "CJK UNIFIED IDEOGRAPH-+4E00",
        "CJK UNIFIED IDEOGRAPH- 4E00",
        "CJK UNIFIED IDEOGRAPH-4E00 ",
        "CJK UNIFIED IDEOGRAPH-4E0G",
        "CJK UNIFIED IDEOGRAPH-0X4E00",
        "CJK UNIFIED IDEOGRAPH--4E00",
        "CJK UNIFIED IDEOGRAPH-4E00-",
        "CJK UNIFIED IDEOGRAPH 4E00",
        "CJK UNIFIED IDEOGRAPH-100000000",
        "CJK UNIFIED IDEOGRAPH-1000000004E00",
    ] {
        assert_eq!(unicode_name(name), None, "{name:?}");
    }
}

#[test]
fn invalid_hangul_syllable_names_are_rejected() {
    let text = tsv_text();
    let known: HashSet<String> = tsv_rows(&text)
        .into_iter()
        .map(|(name, _)| name.to_string())
        .collect();
    assert_eq!(
        known
            .iter()
            .filter(|name| name.starts_with("HANGUL SYLLABLE "))
            .count(),
        11_172
    );
    for name in [
        "HANGUL SYLLABLE ",
        "HANGUL SYLLABLE G",
        "HANGUL SYLLABLE KKA",
        "HANGUL SYLLABLE NGA",
        "HANGUL SYLLABLE GGGA",
        "HANGUL SYLLABLE GAX",
        "HANGUL SYLLABLE GAGGG",
        "HANGUL SYLLABLE GA ",
        "HANGUL SYLLABLE  GA",
        "HANGUL SYLLABLE GA-",
        "HANGUL SYLLABLE 1",
        "HANGUL SYLLABLEGA",
        "HANGUL SYLLABLE-GA",
    ] {
        assert!(!known.contains(name), "{name:?} 不應在表內");
        assert_eq!(unicode_name(name), None, "{name:?}");
    }
    // 由韓文字母拼出的隨機字串：不在表內者一律拒絕。
    let letters = b"ABCDEGHIJKLMNOPRSTUWY";
    let mut rng = Rng(0x5eed_0004);
    for _ in 0..100_000 {
        let length = 1 + rng.below(8);
        let tail: String = (0..length)
            .map(|_| letters[rng.below(letters.len())] as char)
            .collect();
        let name = format!("HANGUL SYLLABLE {tail}");
        if !known.contains(&name) {
            assert_eq!(unicode_name(&name), None, "{name:?}");
        }
    }
}

#[test]
fn test_binary_does_not_embed_the_name_table_text() {
    // 以 .tsv 開頭三列與中段三列為位元組特徵（執行期由檔案組出，不是字面常數）；
    // 本測試執行檔連結了 sw-proto 的 `unicode_name`，若名稱表仍以 .tsv 原文內嵌，特徵就會出現。
    let text = tsv_text();
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let head = lines[..3].concat();
    let middle = lines[70_000..70_003].concat();
    let executable = std::env::current_exe().expect("目前測試執行檔路徑");
    let bytes = std::fs::read(&executable).expect("讀取測試執行檔");
    assert_eq!(
        unicode_name("ABACUS"),
        Some('\u{1f9ee}'),
        "確認查表函式確實被連結"
    );
    for signature in [head, middle] {
        assert!(
            !contains_subslice(&bytes, signature.as_bytes()),
            "{} 內含 unicode_names.tsv 原文：{signature:?}",
            executable.display()
        );
    }
}
