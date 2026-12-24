//! v053：`\N{名稱}` 查詢期間的 heap 配置上限（計數配置器）。
//!
//! 裁決（名稱表改為精確比對）：查詢不得把整份名稱資料解開放在記憶體，暫存不超過一個解壓視窗（32 KiB）
//! 加一筆名稱。本檔是獨立的測試執行檔、只有一個測試，配置計數不會混入其他測試執行緒的配置；以 `#[path]`
//! 引入產品的 `unicode_tables.rs`，量的是與 `sw-proto` 相同的 `unicode_name` 入口與內嵌資料。
//!
//! 峰值必須「至少」有探測名稱所在那一塊的解壓緩衝區（塊長取自內嵌索引），證明量測區間確實走過解壓路徑
//! （只比雜湊鍵或查表的實作不會配置它），且「至多」一個視窗加一筆名稱與固定雜項；另外核對峰值不超過
//! 「該塊長度＋一筆名稱＋固定雜項」，確認沒有多解或多留其他塊。

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

#[path = "../src/pyre/unicode_names.rs"]
#[allow(dead_code)]
mod unicode_names;
#[path = "../src/pyre/unicode_tables.rs"]
#[allow(dead_code)]
mod unicode_tables;

/// 對照用名稱表（只用來求最長名稱；不在量測區間內讀取）。
const TSV: &str = include_str!("../src/pyre/unicode_names.tsv");
/// 裁決的解壓視窗上限。
const WINDOW: usize = 32 * 1024;
/// 固定雜項的餘量（位元組）。
const FIXED: usize = 256;
/// 每塊至少數百筆名稱；解壓緩衝區低於此值代表量測區間沒有走過解壓路徑。
const MIN_DECOMPRESSION_BUFFER: usize = 1024;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grow(bytes: usize) {
    let now = LIVE.fetch_add(bytes, Ordering::SeqCst) + bytes;
    PEAK.fetch_max(now, Ordering::SeqCst);
}

fn shrink(bytes: usize) {
    LIVE.fetch_sub(bytes, Ordering::SeqCst);
}

struct Counting;

// SAFETY：所有配置都轉交 `System`，只額外記錄位元組數。
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            grow(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            grow(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) };
        shrink(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let moved = unsafe { System.realloc(ptr, layout, new_size) };
        if !moved.is_null() {
            shrink(layout.size());
            grow(new_size);
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// `f` 執行期間相對於開始時的 heap 峰值增量（位元組）。
fn peak_during<T>(f: impl FnOnce() -> T) -> (T, usize) {
    let base = LIVE.load(Ordering::SeqCst);
    PEAK.store(base, Ordering::SeqCst);
    let value = f();
    (value, PEAK.load(Ordering::SeqCst) - base)
}

/// 名稱所在塊（第一個名稱不大於它的最後一塊）的解壓後長度；在量測區間外由內嵌索引求得。
fn chunk_len_for(name: &str) -> usize {
    let firsts = unicode_names::NAME_DATA
        .first_names
        .strip_suffix(b"\n")
        .expect("索引以換行結尾");
    let index = firsts
        .split(|byte| *byte == b'\n')
        .take_while(|first| *first <= name.as_bytes())
        .count()
        .checked_sub(1)
        .expect("探測名稱不小於第一塊的第一個名稱");
    usize::from(unicode_names::NAME_DATA.chunks[index].len)
}

#[test]
fn name_lookup_heap_peak_is_one_window_and_one_name_at_most() {
    let longest = TSV
        .lines()
        .map(|line| line.split_once('\t').expect("TAB 分隔").0.len())
        .max()
        .expect("名稱表非空");
    let ceiling = WINDOW + longest + FIXED;
    assert_eq!(unicode_names::WINDOW, WINDOW, "產品端的視窗上限");
    // 不存在的名稱（含與表內名稱雜湊鍵碰撞者）、表內名稱、別名與其小寫。
    let probes: [(&str, Option<char>); 6] = [
        ("ZQAATAGFQB", None),
        ("NO SUCH CHARACTER NAME", None),
        ("MATHEMATICAL MONOSPACE SMALL O", Some('\u{1d698}')),
        ("mathematical monospace small o", Some('\u{1d698}')),
        ("LINE FEED", Some('\n')),
        ("ZWJ", Some('\u{200d}')),
    ];
    for (name, expected) in probes {
        let buffer = chunk_len_for(&name.to_ascii_uppercase());
        assert!(
            buffer >= MIN_DECOMPRESSION_BUFFER,
            "{name}：所在塊只有 {buffer} 位元組"
        );
        let (resolved, peak) = peak_during(|| unicode_tables::unicode_name(name));
        assert_eq!(resolved, expected, "{name}");
        assert!(
            peak >= buffer,
            "{name}：查詢期間只配置 {peak} 位元組，少於所在塊的解壓後長度 {buffer}，量測區間沒有走過解壓路徑"
        );
        assert!(
            peak <= buffer + name.len() + FIXED,
            "{name}：查詢期間 heap 峰值 {peak} 位元組，超過所在塊 {buffer} 加一筆名稱與固定雜項"
        );
        assert!(
            peak <= ceiling,
            "{name}：查詢期間 heap 峰值 {peak} 位元組，超過一個視窗加一筆名稱與固定雜項（{ceiling}）"
        );
    }
}
