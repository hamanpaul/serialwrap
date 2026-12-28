//! 0.5.3 瘦身第四段：持鎖區段的成本不隨在途票數或歷史筆數放大（審查 V053-5a52f71-1、V053-5a52f71-2）。
//!
//! 以本執行緒的配置次數與單次最大配置判定，不看時間，結果不受機器負載影響。
#![cfg(feature = "test-fakes")]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use sw_core::admission::{AdmissionGate, FreezeOutcome};
use sw_core::arbiter::{CommandRegistry, SubmitOrigin, SubmitReq};
use sw_proto::constants::{CMD_HISTORY_MAX, CMD_PENDING_MAX};

/// 只計本執行緒的配置次數與單次最大 bytes（擴容以新大小計）。
struct Counting;

thread_local! {
    static CALLS: Cell<usize> = const { Cell::new(0) };
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

fn note(size: usize) {
    let _ = CALLS.try_with(|c| c.set(c.get() + 1));
    let _ = LARGEST.try_with(|c| c.set(c.get().max(size)));
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// 執行 `f`，回傳（結果，配置次數，單次最大 bytes）。
fn measured<T>(f: impl FnOnce() -> T) -> (T, usize, usize) {
    CALLS.with(|c| c.set(0));
    LARGEST.with(|c| c.set(0));
    let out = f();
    (out, CALLS.with(Cell::get), LARGEST.with(Cell::get))
}

/// 全 daemon 共用的 ticket 表不得是隨票數變大的連續區塊：依受理順序歸還時，連續區塊每次都要搬移其後全部的列。
#[test]
fn ticket_table_has_no_block_proportional_to_live_tickets() {
    const COMS: usize = 8;
    const PER_COM: usize = 128;
    let gate = AdmissionGate::new();
    let coms: Vec<String> = (0..COMS).map(|i| format!("COM{i}")).collect();
    let mut live = Vec::with_capacity(COMS * PER_COM);
    let ((), _, largest) = measured(|| {
        for _ in 0..PER_COM {
            for com in &coms {
                live.push(gate.admit("command.submit", Some(com)).expect("未凍結時應受理"));
            }
        }
    });
    assert!(largest <= 4096, "{} 張在途 ticket 時單次配置達 {largest} bytes", COMS * PER_COM);

    // 依受理順序逐張歸還；最後一張歸還之前都算忙碌，全部歸還後才可凍結。
    let last = live.pop().expect("至少一張");
    for ticket in live {
        gate.done(ticket);
    }
    assert!(matches!(gate.freeze_if_idle("update"), FreezeOutcome::Busy(_)));
    gate.done(last);
    assert!(matches!(gate.freeze_if_idle("update"), FreezeOutcome::Frozen { .. }));
}

/// 歷史已滿時每次受理只淘汰一筆：不得在登錄表鎖內複製並排序全部候選。完成順序與提交順序相反（原本最慢的輸入）。
#[test]
fn evicting_one_record_does_not_collect_every_candidate() {
    let submit = |session: usize| SubmitReq {
        session_id: format!("p:COM{session}"),
        command: "x".into(),
        source: "agent".into(),
        mode: "line".into(),
        timeout_s: 10.0,
        priority: 10,
        expected_duration_s: None,
        completion_regex: None,
        expect_reboot: false,
        trusted_human: false,
        secret_tx: None,
        origin: SubmitOrigin::Rpc,
    };
    let at = |i: usize| format!("2026-12-28T10:{:02}:{:02}.000000+00:00", i / 60, i % 60);
    let registry = CommandRegistry::new();
    for i in 0..CMD_HISTORY_MAX {
        registry.admit(submit(i / CMD_PENDING_MAX), true, format!("c{i}"), &at(0)).ok().expect("應受理");
    }
    for (n, i) in (0..CMD_HISTORY_MAX).rev().enumerate() {
        registry.cancel(&format!("c{i}"), &at(n));
    }
    assert_eq!(registry.len(), CMD_HISTORY_MAX);

    let (request, now) = (submit(0), at(CMD_HISTORY_MAX));
    let (admitted, calls, _) = measured(|| registry.admit(request, true, "next".into(), &now));
    assert!(admitted.is_ok());
    assert_eq!(registry.len(), CMD_HISTORY_MAX);
    assert!(registry.get("c511").is_none(), "最早完成的是最後提交的那一筆");
    assert!(registry.get("c510").is_some());
    assert!(calls <= 64, "淘汰一筆配置了 {calls} 次");
}
