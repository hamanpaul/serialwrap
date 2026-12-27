//! 長 JSON 字串依區段讀寫，不隨字元數反覆配置。
#![cfg(feature = "test-fakes")]
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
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
fn parse_allocations(text: &str) -> usize {
    COST.with(|c| c.set(Some((0, 0))));
    let value = sw_proto::pyjson::loads(text).unwrap();
    let cost = COST.with(|c| c.replace(None).unwrap());
    assert_eq!(value.as_str(), Some(&text[1..text.len() - 1]));
    cost.0
}
#[test]
fn plain_json_string_allocation_count_is_independent_of_length() {
    let small = format!("\"{}\"", "x".repeat(16));
    let large = format!("\"{}\"", "x".repeat(131072));
    assert_eq!(parse_allocations(&large), parse_allocations(&small),
               "純文字應整段配置，不應隨長度反覆擴容");
}
