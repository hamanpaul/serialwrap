//! 計畫 C1：console 持有者掃描事件開關的規則表測試（Q2～Q5；Q1 的真 PTY 隨機比對見 `cap_posix_pty__` 案例）。
//!
//! 事件來源以腳本替身取代 inotify，時鐘為手動推進的計數器，掃描以計數閉包取代全機 `/proc` 掃描：
//! 「掃了幾次」一律由替身計數取得，不以耗時判定。
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use sw_pal::console_pty::scan_gate::{
    FallbackReason, HeldEvent, HeldEventSource, ScanGate, WatchGuard, BACKSTOP_NS, RETRY_NS, SETTLE_DELAY_NS,
};

const MS: u64 = 1_000_000;
const S: u64 = 1_000_000_000;
/// hub 的 peer 掃描週期（`HUMAN_PEER_GRACE_S`）。
const HUB_TICK: u64 = 3 * S;

/// 腳本事件來源的共用狀態（模擬 inotify：同一路徑在監看期間回同一 wd；自己 `rm_watch` 後核心仍會送 IN_IGNORED）。
#[derive(Default)]
struct Script {
    next_wd: i32,
    live: HashMap<String, i32>,
    queue: Vec<HeldEvent>,
    fail_add: bool,
    fail_drain: bool,
}

struct ScriptSource(Arc<Mutex<Script>>);

impl HeldEventSource for ScriptSource {
    fn add_watch(&mut self, path: &str) -> Result<i32, String> {
        let mut s = self.0.lock().unwrap();
        if s.fail_add {
            return Err("ENOSPC".into());
        }
        if let Some(wd) = s.live.get(path) {
            return Ok(*wd);
        }
        s.next_wd += 1;
        let wd = s.next_wd;
        s.live.insert(path.to_string(), wd);
        Ok(wd)
    }

    fn rm_watch(&mut self, wd: i32) {
        let mut s = self.0.lock().unwrap();
        let before = s.live.len();
        s.live.retain(|_, w| *w != wd);
        if s.live.len() != before {
            s.queue.push(HeldEvent::Removed(wd));
        }
    }

    fn drain(&mut self, out: &mut Vec<HeldEvent>) -> Result<(), String> {
        let mut s = self.0.lock().unwrap();
        if s.fail_drain {
            return Err("EBADF".into());
        }
        out.append(&mut s.queue);
        Ok(())
    }
}

struct Harness {
    gate: Arc<ScanGate>,
    now: Arc<AtomicU64>,
    script: Arc<Mutex<Script>>,
    /// 「真實」持有者集合（掃描看到的結果）。
    held: Arc<Mutex<HashSet<String>>>,
    scans: Arc<AtomicU64>,
    warns: Arc<Mutex<Vec<String>>>,
    fail_open: Arc<AtomicBool>,
}

impl Harness {
    fn new() -> Harness {
        Self::build(true)
    }

    fn unsupported() -> Harness {
        Self::build(false)
    }

    fn build(supported: bool) -> Harness {
        let now = Arc::new(AtomicU64::new(1_000 * S));
        let script = Arc::new(Mutex::new(Script::default()));
        let warns = Arc::new(Mutex::new(Vec::new()));
        let fail_open = Arc::new(AtomicBool::new(false));
        let factory = {
            let script = Arc::clone(&script);
            let fail_open = Arc::clone(&fail_open);
            move || -> Result<Box<dyn HeldEventSource>, String> {
                if fail_open.load(Ordering::SeqCst) {
                    return Err("EMFILE".into());
                }
                // 新實例：舊監看全部失效。
                script.lock().unwrap().live.clear();
                Ok(Box::new(ScriptSource(Arc::clone(&script))))
            }
        };
        let clock = Arc::clone(&now);
        let sink = Arc::clone(&warns);
        let gate = ScanGate::new(
            supported.then(|| Box::new(factory) as sw_pal::console_pty::scan_gate::SourceFactory),
            Box::new(move || clock.load(Ordering::SeqCst)),
            Box::new(move |line: &str| sink.lock().unwrap().push(line.to_string())),
        );
        Harness {
            gate,
            now,
            script,
            held: Arc::new(Mutex::new(HashSet::new())),
            scans: Arc::new(AtomicU64::new(0)),
            warns,
            fail_open,
        }
    }

    fn query(&self) -> HashSet<String> {
        let held = Arc::clone(&self.held);
        let scans = Arc::clone(&self.scans);
        self.gate
            .held_with(&move || {
                scans.fetch_add(1, Ordering::SeqCst);
                Some(held.lock().unwrap().clone())
            })
            .expect("替身掃描一律成功")
    }

    fn scans(&self) -> u64 {
        self.scans.load(Ordering::SeqCst)
    }

    fn advance(&self, ns: u64) {
        self.now.fetch_add(ns, Ordering::SeqCst);
    }

    fn wd(&self, path: &str) -> i32 {
        *self.script.lock().unwrap().live.get(path).expect("路徑有監看")
    }

    fn push(&self, ev: HeldEvent) {
        self.script.lock().unwrap().queue.push(ev);
    }

    /// 外部程式開啟 `path`：fd 立即可見並送出 IN_OPEN。
    fn open(&self, path: &str) {
        self.held.lock().unwrap().insert(path.to_string());
        if let Some(wd) = self.script.lock().unwrap().live.get(path).copied() {
            self.script.lock().unwrap().queue.push(HeldEvent::Activity(wd));
        }
    }

    /// 外部程式關閉 `path`：fd 立即消失並送出 IN_CLOSE。
    fn close(&self, path: &str) {
        self.held.lock().unwrap().remove(path);
        if let Some(wd) = self.script.lock().unwrap().live.get(path).copied() {
            self.script.lock().unwrap().queue.push(HeldEvent::Activity(wd));
        }
    }

    /// 只改變掃描結果、不送事件（漏掉的事件，或未監看的路徑）。
    fn set_silently(&self, path: &str, held: bool) {
        let mut h = self.held.lock().unwrap();
        if held {
            h.insert(path.to_string());
        } else {
            h.remove(path);
        }
    }

    /// 監看 `path` 並把開關帶到穩定：註冊後第一次查詢掃描，延遲後再掃一次。
    fn watch_settled(&self, path: &str) -> WatchGuard {
        let guard = self.gate.watch(path);
        self.query();
        self.advance(SETTLE_DELAY_NS);
        self.query();
        guard
    }

    fn warns(&self) -> Vec<String> {
        self.warns.lock().unwrap().clone()
    }
}

const VTTY: &str = "/dev/pts/7";
const VTTY2: &str = "/dev/pts/8";

/// Q2：閒置 10 分鐘（hub 每 3 s 查一次，共 200 次；假時鐘）掃描 0 次，結果都來自快取。
#[test]
fn q2_idle_ten_minutes_scans_zero_times() {
    let h = Harness::new();
    let _g = h.watch_settled(VTTY);
    let base = h.scans();
    for _ in 0..200 {
        h.advance(HUB_TICK);
        assert!(h.query().is_empty());
    }
    assert_eq!(h.scans() - base, 0, "閒置 600 s 內不得掃描");
    assert!(h.gate.stats().cached >= 200);
}

/// Q2：沒有任何監看（沒有 PTY console 的 session）時同樣不掃描。
#[test]
fn q2_no_watch_idle_scans_zero_times_after_first() {
    let h = Harness::new();
    h.query();
    h.advance(SETTLE_DELAY_NS);
    h.query();
    let base = h.scans();
    for _ in 0..100 {
        h.advance(HUB_TICK);
        h.query();
    }
    assert_eq!(h.scans() - base, 0);
}

/// Q3：IN_OPEN 先於 fd 出現在 `/proc`——事件取出當下的掃描看不到 fd，延遲之前與之後的查詢都要重掃，直到穩定。
#[test]
fn q3_open_event_before_fd_visible_rescans_after_delay() {
    let h = Harness::new();
    let _g = h.watch_settled(VTTY);
    let wd = h.wd(VTTY);
    h.push(HeldEvent::Activity(wd)); // 事件先到，fd 尚未可見
    let base = h.scans();
    assert!(!h.query().contains(VTTY), "第一次掃描還看不到 fd");
    assert_eq!(h.scans() - base, 1, "事件到達掃一次");
    h.set_silently(VTTY, true); // fd 之後才出現（不再有事件）
    h.advance(SETTLE_DELAY_NS / 2);
    assert!(h.query().contains(VTTY), "延遲期間的查詢仍要重掃");
    assert_eq!(h.scans() - base, 2);
    h.advance(SETTLE_DELAY_NS);
    assert!(h.query().contains(VTTY), "延遲後再掃一次");
    assert_eq!(h.scans() - base, 3);
    h.advance(HUB_TICK);
    assert!(h.query().contains(VTTY));
    assert_eq!(h.scans() - base, 3, "穩定之後回快取");
}

/// Q3：就算事件取出時距事件已久（hub 3 s 後才查），事件取出當下掃一次之後，延遲後仍再掃一次。
#[test]
fn q3_event_always_gets_two_scans() {
    let h = Harness::new();
    let _g = h.watch_settled(VTTY);
    h.open(VTTY);
    h.advance(HUB_TICK);
    let base = h.scans();
    assert!(h.query().contains(VTTY));
    h.advance(HUB_TICK);
    assert!(h.query().contains(VTTY));
    h.advance(HUB_TICK);
    assert!(h.query().contains(VTTY));
    assert_eq!(h.scans() - base, 2, "事件後恰好掃兩次即穩定");
}

/// Q3：關閉事件之後 fd 稍晚才消失——第一次掃描仍看到 fd，延遲後的掃描看到已關閉。
#[test]
fn q3_close_event_before_fd_gone_rescans_after_delay() {
    let h = Harness::new();
    let _g = h.watch_settled(VTTY);
    h.open(VTTY);
    h.query();
    h.advance(SETTLE_DELAY_NS);
    assert!(h.query().contains(VTTY));
    let wd = h.wd(VTTY);
    h.push(HeldEvent::Activity(wd)); // IN_CLOSE 到了，fd 還在
    assert!(h.query().contains(VTTY), "第一次掃描仍看到 fd");
    h.set_silently(VTTY, false); // fd 稍晚消失
    h.advance(SETTLE_DELAY_NS);
    assert!(!h.query().contains(VTTY), "延遲後再掃一次看到已關閉");
    h.advance(HUB_TICK);
    assert!(!h.query().contains(VTTY), "不會把已關閉當成仍持有");
}

/// Q3：掃描途中又來事件——該事件留在佇列，下一次查詢一定重掃（即使已過延遲）。
#[test]
fn q3_event_during_scan_forces_next_rescan() {
    let h = Harness::new();
    let _g = h.watch_settled(VTTY);
    let wd = h.wd(VTTY);
    h.push(HeldEvent::Activity(wd));
    h.advance(SETTLE_DELAY_NS);
    // 這次掃描進行中，外部程式關閉 vtty：掃描結果仍是持有，事件在掃描之後才進佇列。
    h.set_silently(VTTY, true);
    let script = Arc::clone(&h.script);
    let held = Arc::clone(&h.held);
    let first = h
        .gate
        .held_with(&move || {
            let snapshot = held.lock().unwrap().clone();
            held.lock().unwrap().remove(VTTY);
            script.lock().unwrap().queue.push(HeldEvent::Activity(wd));
            Some(snapshot)
        })
        .unwrap();
    assert!(first.contains(VTTY));
    h.advance(HUB_TICK);
    let base = h.scans();
    assert!(!h.query().contains(VTTY), "掃描途中的事件使下一次查詢重掃");
    assert_eq!(h.scans() - base, 1);
}

/// 審查第 2 題：連續大量開關不會無限重掃——每次查詢最多掃一次，掃描次數受查詢頻率限制；事件停止後收斂。
#[test]
fn q3_event_storm_scans_at_most_once_per_query_and_converges() {
    let h = Harness::new();
    let _g = h.watch_settled(VTTY);
    let base = h.scans();
    for round in 0..50 {
        for _ in 0..1_000 {
            if round % 2 == 0 {
                h.open(VTTY);
            } else {
                h.close(VTTY);
            }
        }
        h.advance(10 * MS);
        h.query();
        assert_eq!(h.scans() - base, round + 1, "每次查詢至多一次掃描");
    }
    let stormy = h.scans();
    h.advance(SETTLE_DELAY_NS);
    h.query();
    h.advance(HUB_TICK);
    h.query();
    h.advance(HUB_TICK);
    h.query();
    assert_eq!(h.scans() - stormy, 1, "事件停止後掃一次即穩定");
}

/// Q4：事件來源建立失敗 → 每次都掃（0.5.2 行為），退回只記一次；之後建立成功 → 恢復記一次，穩定後回到不掃。
#[test]
fn q4_init_failure_falls_back_then_recovers() {
    let h = Harness::new();
    h.fail_open.store(true, Ordering::SeqCst);
    let _g = h.gate.watch(VTTY);
    let base = h.scans();
    for i in 0..5 {
        h.advance(HUB_TICK);
        if i == 2 {
            h.set_silently(VTTY, true); // 退回期間沒有事件也要即時看到
        }
        let got = h.query();
        assert_eq!(got.contains(VTTY), i >= 2, "退回期間每次查詢都是新掃描");
    }
    assert_eq!(h.scans() - base, 5, "退回期間每次查詢都掃");
    assert!(matches!(h.gate.fallback_reason(), Some(FallbackReason::InitFailed(_))));
    assert_eq!(h.warns().iter().filter(|w| w.contains("退回")).count(), 1, "{:?}", h.warns());
    h.fail_open.store(false, Ordering::SeqCst);
    h.advance(RETRY_NS);
    h.query();
    assert!(h.gate.fallback_reason().is_none(), "重試成功即恢復");
    assert_eq!(h.warns().iter().filter(|w| w.contains("恢復")).count(), 1, "{:?}", h.warns());
    h.advance(SETTLE_DELAY_NS);
    h.query();
    let settled = h.scans();
    for _ in 0..10 {
        h.advance(HUB_TICK);
        h.query();
    }
    assert_eq!(h.scans(), settled, "恢復並穩定後不再掃描");
    let s = h.gate.stats();
    assert_eq!((s.fallbacks, s.recoveries), (1, 1));
}

/// Q4：佇列溢位 → 退回並一定補掃；恢復後先補掃到穩定，之後才回快取。
#[test]
fn q4_overflow_falls_back_and_always_rescans() {
    let h = Harness::new();
    let _g = h.watch_settled(VTTY);
    h.set_silently(VTTY, true); // 溢位吃掉了這次開啟的事件
    h.push(HeldEvent::Overflow);
    h.advance(HUB_TICK);
    let base = h.scans();
    assert!(h.query().contains(VTTY), "溢位後一定補掃");
    assert_eq!(h.scans() - base, 1);
    assert_eq!(h.warns().iter().filter(|w| w.contains("退回")).count(), 1, "{:?}", h.warns());
    assert_eq!(h.warns().iter().filter(|w| w.contains("恢復")).count(), 1, "{:?}", h.warns());
    h.advance(HUB_TICK);
    assert!(h.query().contains(VTTY));
    assert_eq!(h.scans() - base, 2, "恢復後再補掃一次才穩定");
    h.advance(HUB_TICK);
    h.query();
    assert_eq!(h.scans() - base, 2);
    // 恢復後事件照常生效。
    h.close(VTTY);
    h.advance(HUB_TICK);
    assert!(!h.query().contains(VTTY));
}

/// Q4：監看被核心非預期移除（IN_IGNORED）→ 退回每次掃描；重新監看成功後恢復。
#[test]
fn q4_unexpected_watch_removal_falls_back_then_recovers() {
    let h = Harness::new();
    let _g = h.watch_settled(VTTY);
    let wd = h.wd(VTTY);
    h.script.lock().unwrap().live.clear(); // 核心端監看已消失
    h.push(HeldEvent::Removed(wd));
    h.script.lock().unwrap().fail_add = true;
    let base = h.scans();
    for _ in 0..3 {
        h.advance(HUB_TICK);
        h.query();
    }
    assert_eq!(h.scans() - base, 3, "退回期間每次都掃");
    assert!(matches!(h.gate.fallback_reason(), Some(FallbackReason::WatchFailed(_) | FallbackReason::WatchRemoved(_))));
    assert_eq!(h.warns().iter().filter(|w| w.contains("退回")).count(), 1, "{:?}", h.warns());
    h.script.lock().unwrap().fail_add = false;
    h.advance(RETRY_NS);
    h.query();
    assert!(h.gate.fallback_reason().is_none());
    assert_eq!(h.warns().iter().filter(|w| w.contains("恢復")).count(), 1, "{:?}", h.warns());
    h.advance(SETTLE_DELAY_NS);
    h.query();
    h.open(VTTY);
    h.advance(HUB_TICK);
    assert!(h.query().contains(VTTY), "重新監看後事件照常生效");
}

/// Q4：自己移除的監看隨後到達的 IN_IGNORED 是預期的，不得退回。
#[test]
fn q4_own_rm_watch_ignored_event_is_expected() {
    let h = Harness::new();
    let g1 = h.watch_settled(VTTY);
    let _g2 = h.watch_settled(VTTY2);
    drop(g1);
    h.advance(HUB_TICK);
    h.query();
    h.advance(HUB_TICK);
    h.query();
    assert!(h.gate.fallback_reason().is_none(), "{:?}", h.warns());
    assert!(h.warns().is_empty(), "{:?}", h.warns());
}

/// Q4：讀取事件失敗 → 退回；重建來源後恢復。
#[test]
fn q4_drain_failure_falls_back_then_recovers() {
    let h = Harness::new();
    let _g = h.watch_settled(VTTY);
    h.script.lock().unwrap().fail_drain = true;
    h.advance(HUB_TICK);
    let base = h.scans();
    h.query();
    assert!(matches!(h.gate.fallback_reason(), Some(FallbackReason::SourceFailed(_))));
    h.script.lock().unwrap().fail_drain = false;
    h.advance(RETRY_NS);
    h.query();
    assert!(h.gate.fallback_reason().is_none());
    assert_eq!(h.scans() - base, 2);
}

/// Q4：不支援的平台 → 一律每次掃描（0.5.2 行為），退回記一次、永不恢復。
#[test]
fn q4_unsupported_platform_always_scans() {
    let h = Harness::unsupported();
    let _g = h.gate.watch(VTTY);
    for i in 0..10u64 {
        h.advance(HUB_TICK);
        h.set_silently(VTTY, i % 2 == 0);
        assert_eq!(h.query().contains(VTTY), i % 2 == 0);
    }
    assert_eq!(h.scans(), 10);
    h.advance(RETRY_NS);
    h.query();
    assert_eq!(h.gate.fallback_reason(), Some(FallbackReason::Unsupported));
    assert_eq!(h.warns().len(), 1, "{:?}", h.warns());
}

/// Q5：保底——即使沒有事件，距上次掃描超過 600 s 也重掃；被監看的路徑與快取不同時記 WARNING（事件有漏）。
#[test]
fn q5_backstop_rescans_and_warns_on_missed_event() {
    let h = Harness::new();
    let _g = h.watch_settled(VTTY);
    h.set_silently(VTTY, true); // 漏掉的開啟事件
    let base = h.scans();
    let mut elapsed = 0;
    while elapsed <= BACKSTOP_NS {
        h.advance(HUB_TICK);
        elapsed += HUB_TICK;
        let got = h.query();
        if elapsed <= BACKSTOP_NS {
            assert!(!got.contains(VTTY), "保底之前沿用快取");
        } else {
            assert!(got.contains(VTTY), "保底掃描看到漏掉的開啟");
        }
    }
    assert_eq!(h.scans() - base, 1, "600 s 保底掃一次");
    let warns = h.warns();
    assert_eq!(warns.len(), 1, "{warns:?}");
    assert!(warns[0].contains(VTTY), "{warns:?}");
    assert_eq!(h.gate.stats().backstop_mismatches, 1);
}

/// Q5：未監看的路徑（別的終端機、ttyUSB）在保底時不同不算漏事件，不記 WARNING。
#[test]
fn q5_backstop_ignores_unwatched_paths() {
    let h = Harness::new();
    let _g = h.watch_settled(VTTY);
    h.set_silently("/dev/pts/99", true);
    h.set_silently("/dev/ttyUSB0", true);
    h.advance(BACKSTOP_NS + HUB_TICK);
    let got = h.query();
    assert!(got.contains("/dev/pts/99"));
    assert!(h.warns().is_empty(), "{:?}", h.warns());
}

/// 審查第 1 題：同一個 pts 編號被別的程式重用。未監看時別的程式持有過 `/dev/pts/7`（快取為持有），之後放掉、
/// 本 daemon 新建的 PTY 拿到同一編號——註冊當下即標為未穩定，下一次查詢重掃，不沿用舊快取。
#[test]
fn reuse_registration_invalidates_stale_cache() {
    let h = Harness::new();
    h.set_silently(VTTY, true); // 別的程式持有（未監看）
    h.query();
    h.advance(SETTLE_DELAY_NS);
    h.query();
    h.set_silently(VTTY, false); // 別的程式放掉（未監看，沒有事件）
    h.advance(HUB_TICK);
    assert!(h.query().contains(VTTY), "未監看的路徑沿用快取（不被消費）");
    let _g = h.gate.watch(VTTY); // 本 daemon 的新 PTY 拿到同一編號
    assert!(!h.query().contains(VTTY), "註冊後第一次查詢必須重掃");
}

/// 審查第 1 題：監看移除（vtty 關閉、重建）之後下一次查詢重掃；舊監看的 IN_IGNORED 不影響新監看。
#[test]
fn unwatch_marks_unsettled_and_rebuild_keeps_events() {
    let h = Harness::new();
    let g = h.watch_settled(VTTY);
    drop(g);
    let base = h.scans();
    h.advance(HUB_TICK);
    h.query();
    assert_eq!(h.scans() - base, 1, "移除監看後下一次查詢重掃");
    // vtty 重建拿到同一路徑：新監看照常收事件。
    let _g = h.watch_settled(VTTY);
    h.open(VTTY);
    h.advance(HUB_TICK);
    assert!(h.query().contains(VTTY));
    assert!(h.gate.fallback_reason().is_none(), "{:?}", h.warns());
}

/// 同一路徑重複註冊（同一 inode 同一 wd）：移除其中一個不得拆掉另一個的監看。
#[test]
fn shared_wd_refcount_keeps_watch_until_last_guard() {
    let h = Harness::new();
    let g1 = h.watch_settled(VTTY);
    let _g2 = h.watch_settled(VTTY);
    drop(g1);
    h.advance(HUB_TICK);
    h.query();
    h.advance(HUB_TICK);
    h.query();
    h.open(VTTY);
    h.advance(HUB_TICK);
    assert!(h.query().contains(VTTY), "仍有註冊時監看不得被移除");
    assert!(h.gate.fallback_reason().is_none(), "{:?}", h.warns());
}

/// 掃描失敗（`/proc` 不可讀）回 `None`，不得快取；下一次查詢重掃。
#[test]
fn scan_failure_is_not_cached() {
    let h = Harness::new();
    let _g = h.watch_settled(VTTY);
    h.open(VTTY);
    h.advance(HUB_TICK);
    let calls = Arc::new(AtomicU64::new(0));
    let c = Arc::clone(&calls);
    assert!(h.gate.held_with(&move || { c.fetch_add(1, Ordering::SeqCst); None }).is_none());
    h.advance(HUB_TICK);
    assert!(h.query().contains(VTTY), "失敗後下一次查詢重掃");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
