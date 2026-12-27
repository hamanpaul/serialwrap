//! C6 X1：凍結組行對照、隨機跳脫與配置成本。
#![cfg(feature = "test-fakes")]
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use sw_proto::pyjson::{PyDict, PyValue};
use sw_proto::wal_types::WalRecord;
thread_local! { static COST: Cell<Option<(usize, usize)>> = const { Cell::new(None) }; }
struct Meter;
unsafe impl GlobalAlloc for Meter {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        COST.with(|c| {
            if let Some((n, b)) = c.get() {
                c.set(Some((n + 1, b + l.size())));
            }
        });
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        COST.with(|c| {
            if let Some((a, b)) = c.get() {
                c.set(Some((a + 1, b + n)));
            }
        });
        unsafe { System.realloc(p, l, n) }
    }
}
#[global_allocator]
static ALLOC: Meter = Meter;
fn record() -> WalRecord {
    WalRecord {
        seq: u64::MAX,
        mono_ts_ns: 42,
        wall_ts: "2026-12-26T00:00:00Z".into(),
        com: Some("COM0".into()),
        dir: "RX".into(),
        source: "device".into(),
        cmd_id: None,
        len: 11,
        crc32_hex: "01234567".into(),
        payload_b64: "YWJj".into(),
        loss_flag: false,
        meta: PyDict::new(),
        rotation_failed: None,
    }
}
#[test]
fn x1_random_lines_match_frozen_map() {
    let alphabet = [
        'a', '中', '🦀', '\n', '\r', '\t', '\\', '"', '\0', '\x1f', '\u{7f}',
    ];
    let mut seed = 0x123456789abcdefu64;
    for i in 0..2048 {
        let mut r = record();
        let text: String = (0..i % 71)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                alphabet[seed as usize % alphabet.len()]
            })
            .collect();
        r.source = text.clone();
        r.com = (i % 2 == 0).then_some(text.clone());
        r.cmd_id = (i % 3 == 0).then_some(text.clone());
        r.rotation_failed = (i % 4 == 0).then_some(i % 8 == 0);
        r.meta.insert("跳脫", PyValue::from(text));
        assert_eq!(
            r.to_line().as_bytes(),
            r.reference_line().as_bytes(),
            "X1 case {i}"
        );
    }
}
#[test]
fn x1_empty_meta_line_uses_at_most_two_allocations() {
    let r = record();
    COST.with(|c| c.set(Some((0, 0))));
    let line = r.to_line();
    let cost = COST.with(|c| c.replace(None).unwrap());
    eprintln!(
        "C6 line allocations={} bytes={} output={}",
        cost.0,
        cost.1,
        line.len()
    );
    assert!(cost.0 <= 2, "X1：固定欄位直接組行，實際 {cost:?}");
}

#[test]
fn x1_base64_matches_frozen_encoder_for_every_tail() {
    use sw_proto::pycompat::{b2a_base64, reference_b2a_base64};
    let data: Vec<u8> = (0..8192).map(|n| (n * 37 + n / 13) as u8).collect();
    for n in 0..data.len() {
        assert_eq!(b2a_base64(&data[..n]), reference_b2a_base64(&data[..n]));
    }
}
