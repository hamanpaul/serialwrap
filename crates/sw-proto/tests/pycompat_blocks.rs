//! 計畫 C3：保留逐字元參照，固定種子對打位元組區塊路徑。
#![cfg(feature = "test-fakes")]

use std::borrow::Cow;
use sw_proto::pycompat::{self, block_reference as old};

struct AllocationProbe;
thread_local! {
    static ALLOCATIONS: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}
// SAFETY：配置與釋放完全委派 System；只在目前執行緒的常數初始化 Cell 記數。
unsafe impl std::alloc::GlobalAlloc for AllocationProbe {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        ALLOCATIONS.with(|count| count.set(count.get().map(|n| n + 1)));
        unsafe { std::alloc::GlobalAlloc::alloc(&std::alloc::System, layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        unsafe { std::alloc::GlobalAlloc::dealloc(&std::alloc::System, ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, size: usize) -> *mut u8 {
        ALLOCATIONS.with(|count| count.set(count.get().map(|n| n + 1)));
        unsafe { std::alloc::GlobalAlloc::realloc(&std::alloc::System, ptr, layout, size) }
    }
}
#[global_allocator]
static ALLOCATOR: AllocationProbe = AllocationProbe;

fn allocations<T>(f: impl FnOnce() -> T) -> (T, usize) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) { ALLOCATIONS.with(|count| count.set(None)); }
    }
    let _reset = Reset;
    ALLOCATIONS.with(|count| count.set(Some(0)));
    let value = f();
    let count = ALLOCATIONS.with(|count| count.get().unwrap());
    (value, count)
}

#[test]
fn source_ranges_without_terminal_controls_only_allocate_the_result() {
    for (raw, expected, ranges) in [
        ("abc", "abc", vec![0..1, 1..2, 2..3]),
        ("é🙂\r\n中\r!", "é🙂\n中!", vec![0..2, 2..6, 6..8, 8..11, 12..13]),
        ("\0\t\u{01}", "\0\t\u{01}", vec![0..1, 1..2, 2..3]),
    ] {
        let ((cleaned, sources), count) = allocations(|| pycompat::clean_text_with_source_ranges(raw));
        assert_eq!(cleaned, expected);
        assert_eq!(sources, ranges);
        assert_eq!(count, 2, "不需終端控制清理時只配置輸出文字與來源範圍");
    }
}

#[test]
fn discarded_carriage_returns_do_not_allocate_source_ranges() {
    for raw in [String::new(), "\r".into(), "\r".repeat(131_072)] {
        let ((cleaned, sources), count) = allocations(|| pycompat::clean_text_with_source_ranges(&raw));
        assert!(cleaned.is_empty());
        assert!(sources.is_empty());
        assert_eq!(count, 0, "全部移除的 ASCII 區段不建立文字或座標儲存空間");
    }
}

fn next(seed: &mut u64) -> usize {
    *seed ^= *seed << 13;
    *seed ^= *seed >> 7;
    *seed ^= *seed << 17;
    *seed as usize
}

#[test]
fn c3_t1_random_100000_byte_streams_match_each_chunk_prefix() {
    let atoms: &[&[u8]] = &[
        b"plain", "繁體🙂".as_bytes(), b"\x1b[31m", b"\x1b]title\x1b\\",
        b"\x1b]a\x1b\\b\x07", b"\r\n", b"\r", b"\0", b"\x08\x7f\x07",
        b"\xf0\x80\xff\xe4\xb8", b"\x1b[?;", b"\t\x01\x0b", b"\x1b]a\x08\x08\x08",
    ];
    let mut seed = 0xc3_415_053_1234_abcd;
    for case in 0..100_000 {
        let mut raw = Vec::new();
        for _ in 0..1 + next(&mut seed) % 12 {
            raw.extend_from_slice(atoms[next(&mut seed) % atoms.len()]);
            if next(&mut seed) % 3 == 0 { raw.push(next(&mut seed) as u8); }
        }
        let mut text = String::new();
        let mut from = 0;
        while from < raw.len() {
            let to = (from + 1 + next(&mut seed) % 13).min(raw.len());
            let chunk = &raw[from..to];
            let decoded = pycompat::decode_utf8_replace_cow(chunk);
            assert_eq!(decoded, old::decode_utf8_replace(chunk), "T1 decode case={case} from={from}");
            assert_eq!(pycompat::to_printable_cow(chunk), old::to_printable(chunk), "T1 mirror case={case}");
            text.push_str(&decoded);
            assert_eq!(pycompat::clean_text_cow(&text), old::clean_text(&text), "T1 clean case={case} from={from}");
            assert_eq!(pycompat::strip_ansi_cow(&text), old::strip_ansi(&text), "T1 ANSI case={case} from={from}");
            from = to;
        }
    }
}

#[test]
fn c3_t1_every_byte_split_preserves_incomplete_sequences_and_nul() {
    for raw in ["中🙂\r\n\x1b[31mA\0\x08B\x1b]x\x1b\\y\x07".as_bytes(), b"\xf0\x9f\xff\r\x1b[?1;2m"] {
        for cut in 0..=raw.len() {
            let mut text = String::new();
            for chunk in [&raw[..cut], &raw[cut..]] {
                // 原版逐批解碼；切斷的 UTF-8 不能偷偷改成跨批解碼。
                text.push_str(&old::decode_utf8_replace(chunk));
                assert_eq!(pycompat::clean_text_cow(&text), old::clean_text(&text), "T1 cut={cut}");
            }
        }
    }
    assert_eq!(pycompat::clean_text_cow("A\0B\x01"), "A\0B\x01");
}

#[test]
fn c3_t2_clean_plain_blocks_borrow_original_storage() {
    let text = "純文字🙂\tline\n".repeat(32_768);
    let cleaned = pycompat::clean_text_cow(&text);
    assert!(matches!(cleaned, Cow::Borrowed(_)), "T2 沒有需清理的位元組不得複製");
    assert_eq!(cleaned.as_ptr(), text.as_ptr());
    assert!(matches!(pycompat::strip_ansi_cow(&text), Cow::Borrowed(_)));
    assert!(matches!(pycompat::decode_utf8_replace_cow(text.as_bytes()), Cow::Borrowed(_)));
    let ascii = "plain\tline\r\n".repeat(32_768);
    assert!(matches!(pycompat::to_printable_cow(ascii.as_bytes()), Cow::Borrowed(_)));
    let (_, count) = allocations(|| {
        (pycompat::clean_text_cow(&text), pycompat::strip_ansi_cow(&text),
         pycompat::decode_utf8_replace_cow(text.as_bytes()), pycompat::to_printable_cow(ascii.as_bytes()))
    });
    assert_eq!(count, 0, "T2 乾淨區塊不得配置");
}

#[test]
fn c3_t2_dirty_large_blocks_allocate_per_block() {
    for repeats in [1, 262_144] {
        let text = "中🙂plain\r\n\x1b[31m".repeat(repeats);
        let (cleaned, count) = allocations(|| pycompat::clean_text_cow(&text));
        assert_eq!(cleaned, old::clean_text(&text));
        assert!(count <= 2, "T2 配置不得隨字元數成長：{count}");
        let (_, count) = allocations(|| pycompat::to_printable_cow(text.as_bytes()));
        assert_eq!(count, 1, "T2 mirror 每塊只配置一次");
    }
}

#[test]
fn c3_t3_python_golden_dispatch_stays_byte_identical() {
    // T3：使用既有 golden 檔，不產生或更新契約。
    let mut checked = 0;
    for line in include_str!("../../../contracts/golden/pycompat_s21.tsv").lines() {
        let parts: Vec<_> = line.split('\t').collect();
        if parts.len() != 3 { continue; }
        if !matches!(parts[0], "clean_text" | "strip_ansi" | "to_printable") { continue; }
        let input = pycompat::a2b_base64_lenient(parts[1].as_bytes()).unwrap();
        let expected = pycompat::a2b_base64_lenient(parts[2].as_bytes()).unwrap();
        let text = std::str::from_utf8(&input).unwrap();
        let actual = match parts[0] {
            "clean_text" => pycompat::clean_text_cow(text),
            "strip_ansi" => pycompat::strip_ansi_cow(text),
            "to_printable" => {
                let raw: Vec<_> = (0..text.len()).step_by(2)
                    .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect();
                Cow::Owned(pycompat::to_printable_cow(&raw).into_owned())
            }
            _ => unreachable!(),
        };
        assert_eq!(actual.as_bytes(), expected, "T3 {}", parts[0]);
        checked += 1;
    }
    assert!(checked > 0, "T3 必須實際比對 golden");
}

#[test]
fn control_search_preserves_dense_and_incomplete_ansi_sequences() {
    for text in [
        format!("{}尾端", "中\x1b[31m🙂\x1b[0m".repeat(1024)),
        format!("{}\x7f尾端", "a\x1b[31m".repeat(1024)),
        format!("{}\x1b]未完成\x08\x07", "中\x7f".repeat(1024)),
        "a\x1b[3\r1m中\x08🙂\x7f尾\x07\x1b[".into(),
    ] {
        assert_eq!(pycompat::clean_text_cow(&text), old::clean_text(&text));
        assert_eq!(pycompat::strip_ansi_cow(&text), old::strip_ansi(&text));
    }
}
