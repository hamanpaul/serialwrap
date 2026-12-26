//! 假單調時鐘。

use crate::fakes::settle::{self, ParkSpec, SettleTracker};
use crate::traits::Clock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, TryLockError};
use std::time::Duration;

/// threaded 等待的固定交錯點；只存在於記憶體替身。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadedWaitEvent {
    BeforeSelect,
    SelectedWake,
    SelectedAdvance,
    WakeConsumed,
}

type ThreadedWaitCallback = Arc<dyn Fn(ThreadedWaitEvent) + Send + Sync>;

#[derive(Default)]
struct ThreadedWaitHook(Mutex<Option<ThreadedWaitCallback>>);

impl std::fmt::Debug for ThreadedWaitHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ThreadedWaitHook")
    }
}

#[derive(Debug)]
pub struct FakeClock {
    pub now_ns: AtomicU64,
    pub wall_us: AtomicI64,
    pub local_offset_s: AtomicI32,
    pub sleeps: Arc<Mutex<Vec<Duration>>>,
    idle_waits: Mutex<(std::collections::HashMap<&'static str, Option<Duration>>, Vec<crossbeam_channel::Sender<(&'static str, Option<Duration>)>>)>,
    is_threaded: bool,
    wait_mutex: Mutex<()>,
    cond: Condvar,
    subscribers: Mutex<Vec<crossbeam_channel::Sender<()>>>,
    /// 測試決定性（二）：本時鐘範圍內的靜止判定（產品執行緒以 `Clock::settle_tracker()` 取得）。
    settle: Arc<SettleTracker>,
    /// 測試台啟用後，測試執行緒每次 `advance` 之前先等到靜止（見 [`FakeClock::settle_on_advance`]）。
    settle_on_advance: AtomicBool,
    threaded_wait_hook: ThreadedWaitHook,
}

impl Default for FakeClock {
    fn default() -> Self {
        Self {
            now_ns: AtomicU64::new(0),
            wall_us: AtomicI64::new(0),
            local_offset_s: AtomicI32::new(0),
            sleeps: Arc::new(Mutex::new(Vec::new())),
            idle_waits: Mutex::new(Default::default()),
            is_threaded: false,
            wait_mutex: Mutex::new(()),
            cond: Condvar::new(),
            subscribers: Mutex::new(Vec::new()),
            settle: SettleTracker::new(),
            settle_on_advance: AtomicBool::new(false),
            threaded_wait_hook: ThreadedWaitHook::default(),
        }
    }
}

impl FakeClock {
    /// 建立共享用的假時鐘（P4-T1 替身介面；回 `Arc`）。
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 推進假時鐘。測試台啟用 [`FakeClock::settle_on_advance`] 時先等到靜止（T1）。
    pub fn advance(&self, d: Duration) {
        // 綁定了單位的執行緒是產品執行緒（或在產品執行緒上執行的替身回呼），不能等自己靜止。
        if self.settle_on_advance.load(Ordering::SeqCst) && !settle::bound() {
            self.settle("推進假時鐘之前");
        }
        self.advance_now(d);
    }

    /// 不等靜止、立即推進：只用於測試刻意讓時間越過「還沒處理完」的工作（T7 的競爭窗口），呼叫端須註明窗口由什麼保證。
    pub fn advance_now(&self, d: Duration) {
        let ns = d.as_nanos().min(u64::MAX as u128) as u64;
        let _ = self
            .now_ns
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
                Some(v.saturating_add(ns))
            });
        let us = d.as_micros().min(i64::MAX as u128) as i64;
        let _ = self
            .wall_us
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |v| {
                Some(v.saturating_add(us))
            });

        // 喚醒 sleep 中的等待者
        let _guard = self.wait_mutex.lock().unwrap_or_else(|e| e.into_inner());
        self.cond.notify_all();
        drop(_guard);

        // 每次 advance 送一個 ()（容量 1、滿則略過）
        let mut subs = self.subscribers.lock().unwrap_or_else(|e| e.into_inner());
        subs.retain(|tx| {
            !matches!(
                tx.try_send(()),
                Err(crossbeam_channel::TrySendError::Disconnected(()))
            )
        });
    }

    /// 是否只由測試推進（`at` 建立）；否則等待者會自行推進時鐘。
    /// C5：訂閱等待參數與最近一次等待，測試不靠 sleep 猜執行緒是否已停放。
    pub fn subscribe_idle_waits(&self) -> crossbeam_channel::Receiver<(&'static str, Option<Duration>)> {
        let (tx, rx) = crossbeam_channel::unbounded();
        let mut state = self.idle_waits.lock().unwrap();
        for (&name, &timeout) in &state.0 {
            tx.send((name, timeout)).unwrap();
        }
        state.1.push(tx);
        rx
    }

    pub fn is_threaded(&self) -> bool {
        self.is_threaded
    }

    /// 自建立起所有 `sleep` 與 `advance` 的總和（單調時間差）。
    pub fn elapsed(&self) -> Duration {
        Duration::from_nanos(self.now_ns.load(Ordering::SeqCst))
    }

    /// Slice 2.1（threaded 模式）：建立 mono／wall 皆可控的假時鐘。
    pub fn at(mono_ns: u64, wall_unix_us: i64) -> Arc<FakeClock> {
        Arc::new(Self {
            now_ns: AtomicU64::new(mono_ns),
            wall_us: AtomicI64::new(wall_unix_us),
            local_offset_s: AtomicI32::new(0),
            sleeps: Arc::new(Mutex::new(Vec::new())),
            idle_waits: Mutex::new(Default::default()),
            is_threaded: true,
            wait_mutex: Mutex::new(()),
            cond: Condvar::new(),
            subscribers: Mutex::new(Vec::new()),
            settle: SettleTracker::new(),
            settle_on_advance: AtomicBool::new(false),
            threaded_wait_hook: ThreadedWaitHook::default(),
        })
    }

    /// 逐實例設定交握；呼叫 callback 時不持有替身內部鎖。
    pub fn set_threaded_wait_hook_for_test(&self, hook: Option<ThreadedWaitCallback>) {
        *self.threaded_wait_hook.0.lock().unwrap_or_else(|e| e.into_inner()) = hook;
    }

    fn threaded_wait_event_for_test(&self, event: ThreadedWaitEvent) {
        let hook = self.threaded_wait_hook.0.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(hook) = hook {
            hook(event);
        }
    }

    /// Slice 2.1：只改 wall 時間，不動 mono（Review Focus 4）。
    pub fn set_wall_us(&self, wall_unix_us: i64) {
        self.wall_us.store(wall_unix_us, Ordering::SeqCst);
    }

    /// Slice 2.1：本地時區偏移（秒）。
    pub fn set_local_offset_s(&self, s: i32) {
        self.local_offset_s.store(s, Ordering::SeqCst);
    }

    /// Slice 2.1：每次 `advance` 送一個 `()`（容量 1，滿則略過）。
    pub fn subscribe(&self) -> crossbeam_channel::Receiver<()> {
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.subscribers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(tx);
        rx
    }

    /// 本時鐘的靜止判定追蹤器。
    pub fn settle_tracker(&self) -> &Arc<SettleTracker> {
        &self.settle
    }

    /// 把以 `other` 為時鐘的元件（例如測試另建的 EventEngine）併入本時鐘的靜止判定；兩邊的時間各自獨立。
    pub fn link_settle(&self, other: &Arc<FakeClock>) {
        let clock = Arc::clone(other);
        self.settle.link(other.settle_tracker(), move || clock.mono_ns());
    }

    /// 測試台推進時鐘或注入 RX 之前等到靜止（T1）；卡住超過安全網即 panic 並列出尚未處理完的項目（T2）。
    pub fn settle(&self, what: &str) {
        self.settle.settle_or_panic(what, &|| self.mono_ns());
    }

    /// 測試台建立時啟用：之後測試執行緒的每次 [`FakeClock::advance`]，以及對本測試台開過的假裝置注入 RX
    /// （`FakeDevice::push_rx`），都先等到靜止（T1），不必逐處記得。
    pub fn settle_on_advance(self: &Arc<Self>) {
        self.settle_on_advance.store(true, Ordering::SeqCst);
        self.settle.set_observer(Arc::downgrade(self));
    }

    /// 非 threaded 模式的自推等待在推進之前等到靜止：自推等於測試台在推進時鐘，T1 同樣適用。
    /// 呼叫端必須已停放（否則會等自己）。
    fn settle_before_self_advance(&self) {
        self.settle.wait_settled_from_product(&|| self.mono_ns());
    }

    /// 產品執行緒記錄一筆 sleep。
    ///
    /// 測試決定性（二）T3：測試持有 `sleeps` 鎖凍結自推（刻意停住）時，等鎖期間宣告為 stall；鎖一放開即算待處理，
    /// 真正取得鎖並推進之前不會被判為靜止。
    fn record_sleep(&self, d: Duration) {
        let mut sleeps = match self.sleeps.try_lock() {
            Ok(sleeps) => sleeps,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => {
                let watched = Arc::clone(&self.sleeps);
                let _stall = settle::park(
                    ParkSpec::new("FakeClock 自推被測試凍結（測試持有 sleeps 鎖）")
                        .stall()
                        .pending(move || watched.try_lock().is_ok()),
                );
                self.sleeps.lock().unwrap_or_else(|e| e.into_inner())
            }
        };
        sleeps.push(d);
    }

    pub fn sleeps_s(&self) -> Vec<f64> {
        self.sleeps
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(Duration::as_secs_f64)
            .collect()
    }
}

impl Clock for FakeClock {
    fn subscribe_changes(&self) -> crossbeam_channel::Receiver<()> {
        self.subscribe()
    }

    fn observe_idle_wait(&self, name: &'static str, timeout: Option<Duration>) {
        let mut state = self.idle_waits.lock().unwrap();
        state.0.insert(name, timeout);
        state.1.retain(|tx| tx.send((name, timeout)).is_ok());
    }

    fn wall_unix_us(&self) -> i64 {
        self.wall_us.load(Ordering::SeqCst)
    }

    fn local_utc_offset_s(&self) -> i32 {
        self.local_offset_s.load(Ordering::SeqCst)
    }

    fn mono_ns(&self) -> u64 {
        self.now_ns.load(Ordering::SeqCst)
    }

    fn sleep(&self, d: Duration) {
        let ns = d.as_nanos().min(u64::MAX as u128) as u64;
        if self.is_threaded {
            let mut guard = self.wait_mutex.lock().unwrap_or_else(|e| e.into_inner());
            let target = self.now_ns.load(Ordering::SeqCst).saturating_add(ns);
            self.record_sleep(d);
            // 停放：期限未到即為閒；`advance` 推過期限後、本執行緒醒來之前算忙。
            let _park = settle::park(ParkSpec::new("FakeClock::sleep").wake_at(target));
            while self.now_ns.load(Ordering::SeqCst) < target {
                guard = self.cond.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
        } else {
            {
                let target = self.mono_ns().saturating_add(ns);
                let _park = settle::park(ParkSpec::new("FakeClock::sleep（自推）").wake_at(target));
                self.settle_before_self_advance();
            }
            self.record_sleep(d);
            self.advance_now(d);
        }
    }

    fn settle_tracker(&self) -> Option<Arc<SettleTracker>> {
        Some(Arc::clone(&self.settle))
    }

    fn wait_until_or_cancel(
        &self,
        deadline_ns: u64,
        cancel: &crossbeam_channel::Receiver<()>,
    ) -> bool {
        if !self.is_threaded {
            // 非 threaded 模式（`sleep` 自行推進）：沒有其他 thread 會推進時鐘，故比照 `sleep` 以 10 ms 切片自行
            // 推進；每片先讓其他 thread 有機會交付 RX 或取消等待，再推進假時鐘
            //（P7 Task 3：`RxShared::wait_for_regex_cancellable`；與 P5 login 等待的輪詢節奏相同）。
            //
            // 測試決定性（二）：每片推進之前先等其他執行緒靜止（自推等於測試台在推進時鐘，T1 同樣適用），
            // 假時間不再跑在處理之前；5 ms 的合作式讓出保留為既有節奏（取消即提早返回），不是判定依據。
            const SLICE: Duration = Duration::from_millis(10);
            loop {
                let now = self.mono_ns();
                if now >= deadline_ns {
                    return true;
                }
                let spec = || {
                    let watched = cancel.clone();
                    ParkSpec::new("FakeClock::wait_until_or_cancel（自推）")
                        .wake_at(deadline_ns)
                        .pending(move || !watched.is_empty())
                };
                // 停放期間只看「可讀」、不取出；取出前先回到忙，取消訊號已被取走卻仍記為停放的空窗不存在。
                let mut park = Some(settle::park(spec()));
                #[cfg(windows)]
                if !cancel.is_empty() {
                    drop(park.take());
                    if cancel.try_recv().is_ok() {
                        return false;
                    }
                    park = Some(settle::park(spec()));
                }
                #[cfg(not(windows))]
                if wait_cancel_ready(cancel, Duration::from_millis(5)) {
                    drop(park.take());
                    match cancel.try_recv() {
                        Ok(()) => return false,
                        Err(crossbeam_channel::TryRecvError::Empty) => continue,
                        // 取消端已全數消失：比照原本的 `recv_timeout` 立即返回，不等 5 ms，直接推進。
                        Err(crossbeam_channel::TryRecvError::Disconnected) => {
                            park = Some(settle::park(spec()));
                        }
                    }
                }
                // 用高精度單調時鐘界定 5 ms 的合作式讓出，避免 Windows 一般 timer 的 15.6 ms 粒度。
                // 這仍讓背景 RX producer 有實際執行時間；虛擬時間每片固定推進 10 ms。
                #[cfg(windows)]
                {
                    let real_deadline = std::time::Instant::now() + Duration::from_millis(5);
                    while std::time::Instant::now() < real_deadline {
                        if !cancel.is_empty() {
                            drop(park.take());
                            if cancel.try_recv().is_ok() {
                                return false;
                            }
                            park = Some(settle::park(spec()));
                        }
                        std::thread::yield_now();
                    }
                }
                self.settle_before_self_advance();
                // 等靜止期間取消訊號已到（等待會因此提早返回）：不推進，回到迴圈開頭照原本的取消路徑返回。
                if !cancel.is_empty() {
                    continue;
                }
                drop(park);
                // 等靜止期間測試台可能已推進時鐘：以推進後的時刻重新判定，不越過期限多推一片。
                let now = self.mono_ns();
                if now >= deadline_ns {
                    return true;
                }
                let step = SLICE.min(Duration::from_nanos(deadline_ns - now));
                self.record_sleep(step);
                self.advance_now(step);
            }
        }
        let advanced = self.subscribe_changes();
        loop {
            let now = self.mono_ns();
            if now >= deadline_ns {
                return true;
            }

            let remaining = Duration::from_nanos(deadline_ns - now);
            self.record_sleep(remaining);
            self.threaded_wait_event_for_test(ThreadedWaitEvent::BeforeSelect);
            // 停放期間只等「可讀」、不取出；醒來回到忙之後才取出，取消訊號已被取走卻仍記為停放的空窗不存在。
            let cancel_ready = {
                let watched = cancel.clone();
                let _park = settle::park(
                    ParkSpec::new("FakeClock::wait_until_or_cancel")
                        .wake_at(deadline_ns)
                        .pending(move || !watched.is_empty()),
                );
                let mut select = crossbeam_channel::Select::new();
                let cancel_index = select.recv(cancel);
                select.recv(&advanced);
                select.ready() == cancel_index
            };
            self.threaded_wait_event_for_test(if cancel_ready {
                ThreadedWaitEvent::SelectedWake
            } else {
                ThreadedWaitEvent::SelectedAdvance
            });
            if cancel_ready {
                match cancel.try_recv() {
                    Ok(()) => {
                        self.threaded_wait_event_for_test(ThreadedWaitEvent::WakeConsumed);
                        return false;
                    }
                    Err(crossbeam_channel::TryRecvError::Disconnected) => return false,
                    Err(crossbeam_channel::TryRecvError::Empty) => {}
                }
            } else {
                let _ = advanced.try_recv();
            }
        }
    }
}

/// 以停放狀態等待取消訊號可讀（不取出）；逾時回 `false`。
#[cfg(not(windows))]
fn wait_cancel_ready(cancel: &crossbeam_channel::Receiver<()>, timeout: Duration) -> bool {
    let mut select = crossbeam_channel::Select::new();
    select.recv(cancel);
    select.ready_timeout(timeout).is_ok()
}

#[cfg(test)]
mod wait_tests;
