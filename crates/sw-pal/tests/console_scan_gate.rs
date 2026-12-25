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

thread_local! {
    /// 這條執行緒下一次讀時鐘時停住（模擬讀完時鐘後被排程延遲或 major page fault 停住；審查 V053-ecf0850-1）。
    static STALL_NEXT_CLOCK_READ: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 時鐘停頓掛鉤：被標記的執行緒讀完時鐘後通知 `entered`，等 `release` 放行才回傳（回傳停住前讀到的值）。
#[derive(Default)]
struct StallHook {
    entered: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    release: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl StallHook {
    fn pause(&self) {
        if let Some(tx) = self.entered.lock().unwrap().take() {
            let _ = tx.send(());
        }
        if let Some(rx) = self.release.lock().unwrap().take() {
            let _ = rx.recv_timeout(std::time::Duration::from_secs(10));
        }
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
    stall: Arc<StallHook>,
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
        let stall = Arc::new(StallHook::default());
        let hook = Arc::clone(&stall);
        let gate = ScanGate::new(
            supported.then(|| Box::new(factory) as sw_pal::console_pty::scan_gate::SourceFactory),
            Box::new(move || {
                let v = clock.load(Ordering::SeqCst);
                if STALL_NEXT_CLOCK_READ.with(|s| s.replace(false)) {
                    hook.pause();
                }
                v
            }),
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
            stall,
        }
    }

    /// 布置一次時鐘停頓：回（停住通知, 放行）。被停住的執行緒須先設 `STALL_NEXT_CLOCK_READ`。
    fn arm_stall(&self) -> (std::sync::mpsc::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        *self.stall.entered.lock().unwrap() = Some(entered_tx);
        *self.stall.release.lock().unwrap() = Some(release_rx);
        (entered_rx, release_tx)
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
        self.notify(path);
    }

    /// 外部程式關閉 `path`：fd 立即消失並送出 IN_CLOSE。
    fn close(&self, path: &str) {
        self.held.lock().unwrap().remove(path);
        self.notify(path);
    }

    /// `path` 有監看時送一筆開關事件（模擬核心的 IN_OPEN／IN_CLOSE）。
    fn notify(&self, path: &str) {
        let mut script = self.script.lock().unwrap();
        if let Some(wd) = script.live.get(path).copied() {
            script.queue.push(HeldEvent::Activity(wd));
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

/// Q4（恢復的穩定窗口，ecf08500；審查 V053-ecf0850-4）：恢復時監看在掃描「結束後」才重新加上，穩定窗口要從那一刻
/// 起算。退回期間沒有監看，掃描末段發生的開啟不會有事件；若從掃描開始起算，恢復後 100 ms 內那次（fd 還沒出現在
/// `/proc`）的掃描就會被當成穩定，之後一直回「沒有人持有」。
#[test]
fn q4_recovery_settle_window_starts_after_rewatch() {
    let h = Harness::new();
    h.fail_open.store(true, Ordering::SeqCst);
    let _g = h.gate.watch(VTTY);
    h.advance(HUB_TICK);
    h.query();
    assert!(matches!(h.gate.fallback_reason(), Some(FallbackReason::InitFailed(_))));
    h.fail_open.store(false, Ordering::SeqCst);
    h.advance(RETRY_NS);
    // 掃描費時 `dur`（掃描閉包推進假時鐘），回傳「沒有人持有」。
    let scan_taking = |dur: u64| {
        let now = Arc::clone(&h.now);
        move || {
            now.fetch_add(dur, Ordering::SeqCst);
            Some(HashSet::new())
        }
    };
    // 恢復前最後一次掃描費時 150 ms；minicom 在掃描末段開啟（沒有監看、沒有事件），fd 還沒出現。
    assert!(!h.gate.held_with(&scan_taking(150 * MS)).unwrap().contains(VTTY));
    assert!(h.gate.fallback_reason().is_none(), "掃描後重新監看即恢復");
    // 重新監看後 10 ms 的查詢：仍看不到 fd；距重新監看未滿延遲，不得算穩定。
    h.advance(10 * MS);
    assert!(!h.gate.held_with(&scan_taking(0)).unwrap().contains(VTTY));
    // fd 出現；開啟發生在重新監看之前，之後不會再有事件。
    h.set_silently(VTTY, true);
    h.advance(HUB_TICK);
    assert!(
        h.query().contains(VTTY),
        "恢復後的穩定窗口須從重新監看起算；stats={:?}",
        h.gate.stats()
    );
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

/// 編排者 12-26 裁決（BC-48）：被監看的 vtty 目前有持有者時，保底間隔 60 s（沒有持有者時維持 [`BACKSTOP_NS`]）。
const HELD_BACKSTOP: u64 = 60 * S;

/// 監看 `path` 並讓它在快取中「有人持有」：開啟事件取出掃一次、延遲後再掃一次，最後一次掃描就在此刻。
fn watch_held_settled(h: &Harness, path: &str) -> WatchGuard {
    let guard = h.watch_settled(path);
    h.open(path);
    h.query();
    h.advance(SETTLE_DELAY_NS);
    assert!(h.query().contains(path));
    guard
}

/// Q5（編排者 12-26 裁決，BC-48）：被監看的 vtty 有持有者時保底 60 s。多執行緒程式在另一條執行緒卡在 `read()` 時
/// 關閉，fd 先從 `/proc` 消失、IN_CLOSE 要等 `read` 返回才送出；沒有任何事件時，距上次掃描剛好 60 s 仍沿用快取，
/// 超過 60 s 的下一次查詢重掃並更新，差異照 Low 2 的規則記一次 WARNING。
#[test]
fn q5_backstop_with_holder_rescans_after_60s() {
    let h = Harness::new();
    let _g = watch_held_settled(&h, VTTY);
    let base = h.scans();
    h.set_silently(VTTY, false); // 已關閉，但沒有事件
    h.advance(HELD_BACKSTOP);
    assert!(h.query().contains(VTTY), "距上次掃描剛好 60 s：還沒到保底，沿用快取");
    assert_eq!(h.scans() - base, 0);
    h.advance(MS);
    assert!(!h.query().contains(VTTY), "超過 60 s：保底重掃看到已關閉；stats={:?}", h.gate.stats());
    assert_eq!(h.scans() - base, 1);
    let warns = h.warns();
    assert_eq!(warns.len(), 1, "{warns:?}");
    assert!(warns[0].contains(VTTY), "{warns:?}");
    assert_eq!(h.gate.stats().backstop_mismatches, 1);
}

/// Q5（同上）：被監看的 vtty 沒有持有者時維持 600 s——60 s 剛過不掃，剛好 600 s 不掃，超過 600 s 才掃。未監看的路徑
/// （別的終端機）有人持有不算「目前有持有者」。
#[test]
fn q5_backstop_without_holder_stays_600s() {
    let h = Harness::new();
    h.set_silently("/dev/pts/99", true); // 未監看的終端機一直有人開著
    let _g = h.watch_settled(VTTY);
    let base = h.scans();
    h.advance(HELD_BACKSTOP + MS);
    h.query();
    assert_eq!(h.scans() - base, 0, "沒有持有者時 60 s 不掃");
    h.advance(BACKSTOP_NS - HELD_BACKSTOP - MS);
    h.query();
    assert_eq!(h.scans() - base, 0, "剛好 600 s 不掃");
    h.advance(MS);
    h.query();
    assert_eq!(h.scans() - base, 1, "超過 600 s 才掃");
    assert!(h.warns().is_empty(), "{:?}", h.warns());
}

/// Q5（同上）：持有者一直開著、沒有變化時，60 s 保底照常掃但不記 WARNING；漏掉的關閉只記一次，之後沒有持有者即回到
/// 600 s，不會每 60 s 重複洗版。
#[test]
fn q5_backstop_with_holder_does_not_repeat_warnings() {
    let h = Harness::new();
    let _g = watch_held_settled(&h, VTTY);
    let base = h.scans();
    for i in 1..=10 {
        h.advance(HELD_BACKSTOP + MS);
        assert!(h.query().contains(VTTY));
        assert_eq!(h.scans() - base, i, "有持有者時每次超過 60 s 保底掃一次");
    }
    assert!(h.warns().is_empty(), "持有者沒有變化不記 WARNING：{:?}", h.warns());
    h.set_silently(VTTY, false); // 漏掉的關閉
    h.advance(HELD_BACKSTOP + MS);
    assert!(!h.query().contains(VTTY));
    let after = h.scans();
    h.advance(HUB_TICK);
    h.query();
    assert_eq!(h.scans() - after, 1, "發現不一致後，下一次查詢再掃一次確認");
    for _ in 0..200 {
        h.advance(HUB_TICK);
        h.query();
    }
    assert_eq!(h.scans() - after, 1, "沒有持有者後回到 600 s 保底");
    h.advance(HUB_TICK);
    h.query();
    assert_eq!(h.scans() - after, 2, "超過 600 s 才再掃");
    assert_eq!(h.warns().len(), 1, "漏掉的關閉只記一次：{:?}", h.warns());
    assert_eq!(h.gate.stats().backstop_mismatches, 1);
}

/// Q5：保底掃描剛好落在 fd 交接途中（SCM_RIGHTS）而看不到持有者時，不得單次採信：下一次查詢再掃一次就更正，不必等
/// 沒有持有者時的 600 s 保底。
#[test]
fn q5_backstop_mismatch_is_confirmed_by_next_query() {
    let h = Harness::new();
    let _g = watch_held_settled(&h, VTTY);
    h.advance(HELD_BACKSTOP + MS);
    h.set_silently(VTTY, false); // 交接途中：沒有任何行程的 fd 表持有，也沒有事件
    assert!(!h.query().contains(VTTY));
    h.set_silently(VTTY, true); // 接收端已取得
    h.advance(HUB_TICK);
    assert!(h.query().contains(VTTY), "下一次查詢再掃一次即更正；stats={:?}", h.gate.stats());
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

/// Q7（startup 守門）：掃描進行中（真機約 30～50 ms）不得擋住另一條執行緒建立監看（PTY 建立）、移除監看與查詢。
/// 0.5.2 沒有共用鎖；掃描若持鎖，開機時 `wait_ready` 的每次 `session.list` 掃描都會擋住 attach 建 PTY。
#[test]
fn scan_in_progress_does_not_block_watch_or_other_queries() {
    let h = Arc::new(Harness::new());
    let _g = h.watch_settled(VTTY);
    h.open(VTTY);
    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let a = {
        let h = Arc::clone(&h);
        std::thread::spawn(move || {
            h.gate.held_with(&move || {
                started_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(std::time::Duration::from_secs(10));
                Some(HashSet::new())
            })
        })
    };
    started_rx.recv_timeout(std::time::Duration::from_secs(5)).expect("掃描已開始");
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let b = {
        let h = Arc::clone(&h);
        std::thread::spawn(move || {
            let g = h.gate.watch("/dev/pts/77");
            drop(g);
            let _ = h.query();
            done_tx.send(()).unwrap();
        })
    };
    let finished = done_rx.recv_timeout(std::time::Duration::from_secs(2)).is_ok();
    release_tx.send(()).unwrap();
    a.join().unwrap();
    b.join().unwrap();
    assert!(finished, "掃描進行中，建立／移除監看與另一次查詢不得等這次掃描結束");
}

/// 不持鎖掃描的寫回規則：較早開始的掃描晚完成時，不得覆蓋較新的掃描結果（否則「已有人開著」會被舊結果蓋成沒人）。
#[test]
fn older_scan_finishing_late_does_not_overwrite_newer_result() {
    let h = Arc::new(Harness::new());
    let _g = h.watch_settled(VTTY);
    let wd = h.wd(VTTY);
    h.set_silently(VTTY, true);
    h.push(HeldEvent::Activity(wd)); // 開啟事件已到，但較早那次掃描還看不到 fd
    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let a = {
        let h = Arc::clone(&h);
        std::thread::spawn(move || {
            h.gate.held_with(&move || {
                started_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(std::time::Duration::from_secs(10));
                Some(HashSet::new())
            })
        })
    };
    started_rx.recv_timeout(std::time::Duration::from_secs(5)).expect("較早的掃描已開始");
    h.advance(SETTLE_DELAY_NS + 50 * MS);
    let newer = {
        let (tx, rx) = std::sync::mpsc::channel();
        let h2 = Arc::clone(&h);
        std::thread::spawn(move || tx.send(h2.query()).unwrap());
        rx.recv_timeout(std::time::Duration::from_secs(2))
    };
    release_tx.send(()).unwrap();
    let older = a.join().unwrap().unwrap();
    let newer = newer.expect("較新的查詢不等較早的掃描");
    assert!(!older.contains(VTTY));
    assert!(newer.contains(VTTY));
    h.advance(HUB_TICK);
    let base = h.scans();
    assert!(h.query().contains(VTTY), "快取保留較新的結果");
    assert_eq!(h.scans() - base, 0, "較新的掃描已穩定，之後無事件不再掃");
}

/// 停頓情境的共用部分：開一條執行緒做第二次掃描（掃描閉包先取快照，等放行才回傳），回（掃描已開始, 放行, join）。
fn spawn_second_scan(
    h: &Arc<Harness>,
) -> (
    std::sync::mpsc::Receiver<()>,
    std::sync::mpsc::Sender<()>,
    std::thread::JoinHandle<Option<HashSet<String>>>,
) {
    let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
    let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
    let h = Arc::clone(h);
    let join = std::thread::spawn(move || {
        let held = Arc::clone(&h.held);
        h.gate.held_with(&move || {
            let snap = held.lock().unwrap().clone();
            let _ = started_tx.send(());
            let _ = go_rx.recv_timeout(std::time::Duration::from_secs(10));
            Some(snap)
        })
    });
    (started_rx, go_tx, join)
}

/// 審查 V053-ecf0850-1（Medium）：查詢 T1 讀完時鐘之後、取鎖之前被停住 ≥ 延遲。這段期間另一次查詢 T3 開始第二次掃描
/// （已走過 minicom 的 pid），minicom 開啟 vtty；T1 恢復後讀出開啟事件。事件戳記若用停住前讀的時鐘，T3 結束時會
/// 誤判已穩定，把「沒有人持有」寫進快取，之後每次查詢都回錯的結果，直到下一個事件或 600 s 保底。
///
/// 時鐘改在鎖內讀之後，停頓點落在鎖內：T3 等 T1 放開鎖才開始掃描（短暫等待後照常進行）。兩種順序都必須回報持有。
#[test]
fn stalled_query_between_clock_read_and_lock_keeps_open_event() {
    let h = Arc::new(Harness::new());
    let _g = h.watch_settled(VTTY);
    // 先前的一筆事件（別人開關過一次），讓接下來的查詢需要第二次掃描。
    h.notify(VTTY);
    h.query();
    let (entered, release) = h.arm_stall();
    let t1 = {
        let h = Arc::clone(&h);
        std::thread::spawn(move || {
            STALL_NEXT_CLOCK_READ.with(|s| s.set(true));
            h.query()
        })
    };
    entered.recv_timeout(std::time::Duration::from_secs(5)).expect("T1 已讀時鐘並停住");
    h.advance(SETTLE_DELAY_NS + 20 * MS);
    let (started, go, t3) = spawn_second_scan(&h);
    let t3_first = started.recv_timeout(std::time::Duration::from_millis(300)).is_ok();
    // minicom 開啟 vtty：fd 立即可見、IN_OPEN 進佇列。
    h.open(VTTY);
    release.send(()).unwrap();
    assert!(t1.join().unwrap().contains(VTTY), "T1 自己的掃描看得到");
    if !t3_first {
        started.recv_timeout(std::time::Duration::from_secs(5)).expect("T3 在 T1 放開鎖後開始掃描");
    }
    go.send(()).unwrap();
    t3.join().unwrap();
    for i in 0..5 {
        h.advance(HUB_TICK);
        assert!(
            h.query().contains(VTTY),
            "第 {i} 次 hub 查詢：minicom 開著卻回報沒有人持有（T3 先於 T1 開始掃描：{t3_first}）；stats={:?}",
            h.gate.stats()
        );
    }
}

/// 審查 V053-ecf0850-1 的同類情境（編排者 12-26 裁決：其他先讀時鐘再取鎖的地方一併檢查）：建立 vtty 的 `watch` 讀完
/// 時鐘後、取鎖之前被停住；這段期間另一次查詢開始第二次掃描，新 vtty 被外部程式開啟（監看還沒加上，不會有事件）。
/// 註冊的戳記若用停住前讀的時鐘，那次掃描結束時會誤判已穩定，之後一直回「沒有人持有」。
#[test]
fn stalled_watch_between_clock_read_and_lock_keeps_registration_unsettled() {
    let h = Arc::new(Harness::new());
    let _g = h.watch_settled(VTTY);
    h.notify(VTTY);
    h.query();
    let (entered, release) = h.arm_stall();
    let tw = {
        let h = Arc::clone(&h);
        std::thread::spawn(move || {
            STALL_NEXT_CLOCK_READ.with(|s| s.set(true));
            h.gate.watch(VTTY2)
        })
    };
    entered.recv_timeout(std::time::Duration::from_secs(5)).expect("watch 已讀時鐘並停住");
    h.advance(SETTLE_DELAY_NS + 20 * MS);
    let (started, go, t3) = spawn_second_scan(&h);
    let t3_first = started.recv_timeout(std::time::Duration::from_millis(300)).is_ok();
    // 外部程式開啟新 vtty（監看尚未加上，沒有事件）。
    h.set_silently(VTTY2, true);
    release.send(()).unwrap();
    let _g2 = tw.join().unwrap();
    if !t3_first {
        started.recv_timeout(std::time::Duration::from_secs(5)).expect("第二次掃描在 watch 放開鎖後開始");
    }
    go.send(()).unwrap();
    t3.join().unwrap();
    for i in 0..5 {
        h.advance(HUB_TICK);
        assert!(
            h.query().contains(VTTY2),
            "第 {i} 次 hub 查詢：新 vtty 有人開著卻回報沒有人持有（掃描先於註冊開始：{t3_first}）；stats={:?}",
            h.gate.stats()
        );
    }
}

/// Q5（審查 V053-ecf0850-2）：保底掃描進行中剛好有人開啟被監看的 vtty——掃描看到了 fd、IN_OPEN 還在佇列。這不是漏掉
/// 的事件，不得記 WARNING、不得計入 `backstop_mismatches`；該事件照常讓下一次查詢補掃到穩定。
#[test]
fn q5_backstop_change_during_scan_with_event_is_not_reported_as_miss() {
    let h = Harness::new();
    let _g = h.watch_settled(VTTY);
    h.advance(BACKSTOP_NS + HUB_TICK);
    let got = h
        .gate
        .held_with(&|| {
            h.scans.fetch_add(1, Ordering::SeqCst);
            h.open(VTTY); // 掃描途中 minicom 開啟：掃描看得到 fd，事件進佇列
            Some(h.held.lock().unwrap().clone())
        })
        .unwrap();
    assert!(got.contains(VTTY));
    assert!(h.warns().is_empty(), "掃描途中有事件的變化不是漏事件：{:?}", h.warns());
    assert_eq!(h.gate.stats().backstop_mismatches, 0);
    let base = h.scans();
    h.advance(HUB_TICK);
    assert!(h.query().contains(VTTY));
    assert_eq!(h.scans() - base, 1, "掃描途中的事件讓下一次查詢補掃");
    h.advance(HUB_TICK);
    assert!(h.query().contains(VTTY));
    assert_eq!(h.scans() - base, 1, "補掃後穩定");
}

/// 計畫 C1（編排者 12-26 裁決：事件開關由 daemon 注入）：daemon 的組裝點 `native_daemon` 在 POSIX 掛上開關，CLI 的
/// `native_client` 不掛（CLI 不連結開關的實作）；Windows 兩者都不掛（Q8）。只建立工廠，不建立 PTY、不讀事件。
#[test]
fn native_daemon_has_scan_gate_and_native_client_does_not() {
    assert!(sw_pal::native_client().console.scan_gate_stats().is_none(), "CLI 的組裝點不掛開關");
    assert_eq!(
        sw_pal::native_daemon().console.scan_gate_stats().is_some(),
        cfg!(unix),
        "daemon 的組裝點在 POSIX 掛開關"
    );
}

/// Q1：真 PTY＋真 inotify＋真 `/proc` 掃描的隨機等價比對（`cap:posix_pty`）。
///
/// 執行：`cargo test -p sw-pal --features test-fakes --test console_scan_gate -- --ignored cap_posix_pty__`。
/// 重現：`SW_C1_Q1_SEED=<種子> SW_C1_Q1_ROUNDS=<輪數>`（預設種子 0x5eedc153、400 輪；開頭印出實際使用的種子）。
#[cfg(target_os = "linux")]
#[allow(non_snake_case)]
mod real_pty {
    use std::collections::{BTreeMap, BTreeSet, HashSet};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::process::CommandExt;
    use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
    use std::time::Duration;

    use sw_pal::console_pty::scan_gate::SETTLE_DELAY_NS;
    use sw_pal::console_pty::{ConsoleTransportFactory, GatedConsoleFactory, NativeConsoleFactory, PtyPair};
    use sw_pal::proc_scan::PosixProcScan;
    use sw_pal::ConsoleKind;

    /// 開啟後持有（`exec sleep` 保留 fd，等同 exec 繼承）；收到一行即關閉、行程留著。
    const OPEN: &str = r#"exec 3<>"$1"; echo ok; read x; exec 3>&-; echo closed; exec sleep 600"#;
    /// 開啟後 dup 到 fd 4 再關掉原 fd（不產生關閉事件，仍持有）；收到一行即關閉 fd 4。
    const DUP: &str = r#"exec 3<>"$1"; exec 4>&3; exec 3>&-; echo ok; read x; exec 4>&-; echo closed; exec sleep 600"#;
    /// 開啟後 fork 子行程繼承，父行程關掉自己的 fd（不產生關閉事件，由子行程持有）；收到一行即結束子行程。
    const FORK: &str = r#"exec 3<>"$1"; sleep 600 & exec 3>&-; echo ok; read x; kill $!; wait $! 2>/dev/null; echo closed; exec sleep 600"#;

    struct Ext {
        child: Child,
        stdin: ChildStdin,
        stdout: BufReader<ChildStdout>,
        path: String,
        holding: bool,
    }

    impl Ext {
        fn spawn(script: &str, path: &str) -> Ext {
            let mut child = Command::new("sh")
                .arg("-c")
                .arg(script)
                .arg("sh")
                .arg(path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .process_group(0)
                .spawn()
                .expect("啟動 sh");
            let stdin = child.stdin.take().unwrap();
            let mut stdout = BufReader::new(child.stdout.take().unwrap());
            expect_line(&mut stdout, "ok");
            Ext { child, stdin, stdout, path: path.to_string(), holding: true }
        }

        /// 行程留著、只關閉持有的 fd。
        fn close(&mut self) {
            writeln!(self.stdin).unwrap();
            self.stdin.flush().unwrap();
            expect_line(&mut self.stdout, "closed");
            self.holding = false;
        }

        /// SIGKILL 整個行程群組並收屍（核心代為關閉 fd）。
        fn kill(mut self) {
            // SAFETY: 群組 id 即子行程 pid（process_group(0)）。
            unsafe {
                libc::killpg(self.child.id() as libc::pid_t, libc::SIGKILL);
            }
            let _ = self.child.wait();
            // 背景 sleep（FORK）由 init 收屍；等它從 /proc 消失，避免殭屍期間的 fd 狀態干擾比對。
            for _ in 0..200 {
                // SAFETY: 只探測群組是否仍存在。
                if unsafe { libc::killpg(self.child.id() as libc::pid_t, 0) } != 0 {
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("行程群組 {} 未於 1 s 內結束", self.child.id());
        }
    }

    fn expect_line(r: &mut BufReader<ChildStdout>, want: &str) {
        let mut line = String::new();
        r.read_line(&mut line).expect("讀子行程輸出");
        assert_eq!(line.trim(), want, "子行程回應");
    }

    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            // xorshift64*
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    fn env_u64(key: &str, default: u64) -> u64 {
        match std::env::var(key) {
            Ok(v) => {
                let v = v.trim();
                match v.strip_prefix("0x") {
                    Some(hex) => u64::from_str_radix(hex, 16).expect("十六進位"),
                    None => v.parse().expect("整數"),
                }
            }
            Err(_) => default,
        }
    }

    fn restrict(held: &Option<HashSet<String>>, paths: &[String]) -> BTreeSet<String> {
        let held = held.as_ref().expect("/proc 可讀");
        paths.iter().filter(|p| held.contains(*p)).cloned().collect()
    }

    #[test]
    #[ignore = "cap:posix_pty"]
    fn cap_posix_pty__q1_gate_matches_scan_every_time_on_random_ops() {
        let seed = env_u64("SW_C1_Q1_SEED", 0x5eed_c153);
        let rounds = env_u64("SW_C1_Q1_ROUNDS", 400) as usize;
        eprintln!("Q1 隨機比對：seed=0x{seed:x} rounds={rounds}");
        let mut rng = Rng(seed.max(1));
        let factory = GatedConsoleFactory::new(NativeConsoleFactory::new(ConsoleKind::Pty));
        let pairs: Vec<PtyPair> = (0..4).map(|_| factory.create_pty().expect("openpty")).collect();
        let paths: Vec<String> = pairs.iter().map(|p| p.slave_path.clone()).collect();
        let settle = Duration::from_nanos(SETTLE_DELAY_NS) + Duration::from_millis(20);
        let scan_now = || PosixProcScan::new().held_fd_targets();
        // 起點：開關先穩定。
        factory.held_slave_paths();
        std::thread::sleep(settle);
        factory.held_slave_paths();
        let mut live: Vec<Ext> = Vec::new();
        let mut ops: BTreeMap<&str, usize> = BTreeMap::new();
        let mut cached_rounds = 0usize;
        for round in 0..rounds {
            let before = factory.scan_gate_stats().unwrap();
            let op = match rng.below(10) {
                0 | 1 if live.len() < 6 => "open",
                2 if live.len() < 6 => "dup",
                3 if live.len() < 6 => "fork",
                4 | 5 if live.iter().any(|e| e.holding) => "close",
                6 | 7 if !live.is_empty() => "kill",
                _ => "noop",
            };
            match op {
                "open" | "dup" | "fork" => {
                    let path = &paths[rng.below(paths.len())];
                    let script = match op {
                        "open" => OPEN,
                        "dup" => DUP,
                        _ => FORK,
                    };
                    live.push(Ext::spawn(script, path));
                }
                "close" => {
                    let holders: Vec<usize> = (0..live.len()).filter(|i| live[*i].holding).collect();
                    let i = holders[rng.below(holders.len())];
                    live[i].close();
                }
                "kill" => {
                    let i = rng.below(live.len());
                    live.swap_remove(i).kill();
                }
                _ => {}
            }
            *ops.entry(op).or_default() += 1;
            let expected: BTreeSet<String> = live.iter().filter(|e| e.holding).map(|e| e.path.clone()).collect();
            // hub 的兩次拉取：動作後立即一次、延遲後一次；兩次都與「每次都掃」的版本逐步比對。
            let first = restrict(&factory.held_slave_paths(), &paths);
            let truth_first = restrict(&scan_now(), &paths);
            assert_eq!(first, truth_first, "第 {round} 輪（{op}）第一次拉取與每次都掃不同；seed=0x{seed:x}");
            std::thread::sleep(settle);
            let second = restrict(&factory.held_slave_paths(), &paths);
            let truth = restrict(&scan_now(), &paths);
            assert_eq!(second, truth, "第 {round} 輪（{op}）穩定後與每次都掃不同；seed=0x{seed:x}");
            assert_eq!(truth, expected, "第 {round} 輪（{op}）掃描與實況不同；seed=0x{seed:x}");
            let after = factory.scan_gate_stats().unwrap();
            if after.scans == before.scans {
                cached_rounds += 1;
            }
        }
        for ext in live {
            ext.kill();
        }
        let stats = factory.scan_gate_stats().unwrap();
        eprintln!("Q1 結果：seed=0x{seed:x} rounds={rounds} ops={ops:?} 全程沿用快取的輪數={cached_rounds} stats={stats:?}");
        assert_eq!(stats.fallbacks, 0, "不得退回：{stats:?}");
        assert_eq!(stats.backstop_mismatches, 0);
        assert!(
            cached_rounds >= ops.get("noop").copied().unwrap_or(0),
            "沒有動作的輪次必須全程回快取（不掃描）：cached={cached_rounds} ops={ops:?}"
        );
        drop(pairs);
    }

    /// 審查第 1 題（真 PTY）：vtty 關閉後重建、拿到同一個 pts 編號時，舊監看的 IN_IGNORED 不造成退回，新監看照常收
    /// 開啟與「行程被殺」的關閉事件。（未監看期間別的程式持有同一編號的情境見替身案例
    /// `reuse_registration_invalidates_stale_cache`。）
    #[test]
    #[ignore = "cap:posix_pty"]
    fn cap_posix_pty__rebuild_same_pts_number_keeps_tracking() {
        let factory = GatedConsoleFactory::new(NativeConsoleFactory::new(ConsoleKind::Pty));
        let settle = Duration::from_nanos(SETTLE_DELAY_NS) + Duration::from_millis(20);
        let a = factory.create_pty().unwrap();
        let path = a.slave_path.clone();
        factory.held_slave_paths();
        std::thread::sleep(settle);
        factory.held_slave_paths();
        drop(a);
        // 重建：devpts 配最小的空號，通常拿回同一編號；拿不到時改找重用到同一編號的那一個。
        let mut spare = Vec::new();
        let b = loop {
            let p = factory.create_pty().unwrap();
            if p.slave_path == path || spare.len() >= 8 {
                break p;
            }
            spare.push(p);
        };
        let reused = b.slave_path == path;
        let paths = vec![b.slave_path.clone()];
        factory.held_slave_paths();
        std::thread::sleep(settle);
        assert!(restrict(&factory.held_slave_paths(), &paths).is_empty());
        let ext = Ext::spawn(OPEN, &b.slave_path);
        assert_eq!(restrict(&factory.held_slave_paths(), &paths).len(), 1, "新監看收到開啟事件");
        ext.kill();
        assert!(restrict(&factory.held_slave_paths(), &paths).is_empty(), "行程被殺後收到關閉事件");
        let stats = factory.scan_gate_stats().unwrap();
        eprintln!("重建同編號：reused={reused} path={path} stats={stats:?}");
        assert_eq!(stats.fallbacks, 0, "舊監看的 IN_IGNORED 是預期的：{stats:?}");
        drop(spare);
    }

    /// 錯誤的可比較部分（種類與 Python 訊息）。
    fn err_key(e: &sw_pal::traits::PalError) -> String {
        format!("{:?}|{}", e.kind, e.py_message)
    }

    /// 計畫 C1（編排者 12-26 裁決：開關改由 daemon 注入）：`GatedConsoleFactory` 除了 `create_pty` 加監看、
    /// `held_slave_paths` 經開關之外，每個 trait 方法都與內層 `NativeConsoleFactory` 結果相同。trait 方法多半有預設
    /// 實作（`Unsupported`／`None`），漏掉委派會靜默落到預設值，這裡逐一比對。
    #[test]
    #[ignore = "cap:posix_pty"]
    fn cap_posix_pty__gated_factory_delegates_every_method() {
        let inner = NativeConsoleFactory::new(ConsoleKind::Pty);
        let gated = GatedConsoleFactory::new(NativeConsoleFactory::new(ConsoleKind::Pty));
        assert_eq!(gated.kind(), inner.kind());
        // create_pty：兩者都建得出真 PTY。
        let pa = inner.create_pty().expect("內層 create_pty");
        let pb = gated.create_pty().expect("包裝 create_pty");
        // held_slave_paths：兩者都讀得到 /proc（內容依時間不同，只比是否可讀）；開關只在包裝層。
        assert_eq!(gated.held_slave_paths().is_some(), inner.held_slave_paths().is_some());
        assert!(inner.scan_gate_stats().is_none());
        assert!(gated.scan_gate_stats().is_some());
        // bind_tcp_console、new_mux：都成功。
        assert!(inner.bind_tcp_console().is_ok());
        assert!(gated.bind_tcp_console().is_ok(), "bind_tcp_console 未委派");
        assert!(inner.new_mux().is_ok());
        assert!(gated.new_mux().is_ok(), "new_mux 未委派");
        // open_com0com_console：不存在的埠，錯誤相同（預設實作的錯誤訊息不同）。
        let (ea, eb) = (
            inner.open_com0com_console("/nonexistent/c1-com").err().expect("內層應失敗"),
            gated.open_com0com_console("/nonexistent/c1-com").err().expect("包裝應失敗"),
        );
        assert_eq!(err_key(&eb), err_key(&ea), "open_com0com_console 未委派");
        // slave_path_exists。
        for path in [pb.slave_path.as_str(), "/nonexistent/c1-pts"] {
            assert_eq!(gated.slave_path_exists(path), inner.slave_path_exists(path), "{path}");
        }
        // link／unlink。
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("ttyMCU");
        gated.link(&pb.slave_path, &link).expect("link 未委派");
        assert_eq!(std::fs::read_link(&link).unwrap().to_str().unwrap(), pb.slave_path);
        gated.unlink(&link).expect("unlink 未委派");
        assert!(std::fs::symlink_metadata(&link).is_err());
        // tty_setraw、tcgetattr_speed：對包裝層建立的 slave 結果與內層相同。
        gated.tty_setraw(&pb.slave_ref).expect("tty_setraw 未委派");
        inner.tty_setraw(&pa.slave_ref).expect("內層 tty_setraw");
        assert_eq!(
            gated.tcgetattr_speed(&pb.slave_ref).expect("tcgetattr_speed 未委派"),
            inner.tcgetattr_speed(&pb.slave_ref).expect("內層 tcgetattr_speed")
        );
        drop((pa, pb));
    }
}
