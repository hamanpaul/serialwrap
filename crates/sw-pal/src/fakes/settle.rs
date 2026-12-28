//! 測試台的靜止判定與延遲注入點（rulings v053「測試的決定性（二）」T1～T4）。
//!
//! 整個模組位於 `fakes` 之下，只在 feature `test-fakes` 編入；正式產物沒有任何觀察點或延遲點
//! （延遲點的環境變數以 `SERIALWRAP_TEST_` 開頭，若誤入正式執行檔會被 `check_test_hook_markers.py` 拒絕）。
//!

//! ===== 靜止判定（rulings v053「測試的決定性（二）」T1～T3）=====
//!
//! # 模型
//! - 每個 [`crate::fakes::FakeClock`] 帶一個 [`SettleTracker`]；產品執行緒以 `Clock::settle_tracker()` 取得
//!   （trait 方法只在 test-fakes 存在，預設 `None`）。
//! - **單位（unit）**：一條受追蹤的執行緒或一段受追蹤的工作。單位登記後即「忙」；只有停在受追蹤等待點
//!   （[`park`]）、且喚醒條件在目前假時間下未成立時才算「閒」。單位以 thread-local 綁定目前執行緒
//!   （[`Unit::bind`]），等待點不需改簽章即可找到它。
//! - **喚醒條件**：`wake_at`（假時鐘到期）、`gens`（外部世代計數；停放時記下的值落後即視為待喚醒）、
//!   `pending`（外部述詞）。待喚醒的等待者會被觀察者「戳」一次（[`ParkSpec::poke`]），不必等實時輪詢切片。
//!
//! # 一致性
//! 單位與排除的變更都在同一把鎖下進行並遞增 `activity`；掃描在同一把鎖下進行，是一致快照。
//! 世代計數與述詞所觀察的狀態只會由「忙」的一方（或觀察者自己）改變，因此快照中所有單位皆閒時，所有喚醒來源
//! 都已反映。前後各掃描一次，兩次都全閒且 `activity` 不變，才算靜止。
//! 工作從一條執行緒交給另一條時，交出端在離開「忙」之前先讓接收端可見（通道非空即為其 `pending`，或先建立接手
//! 執行緒的單位），交接沒有空窗。
//!
//! # 相連的追蹤器
//! 測試台裡有另一個以自己的假時鐘運作的元件（例如獨立建立的 EventEngine）時，以 [`SettleTracker::link`] 把它的
//! 追蹤器併入：等待本追蹤器靜止時一併掃描對方。每一輪依序掃描自己與對方，兩輪之間兩邊的 `activity` 都不變才算
//! 靜止，因此兩邊互相交接的工作（對方完成後喚醒自己，或反過來）不會落在兩次掃描之間的空窗。
//!
//! # 刻意停住（T3）
//! - 替身處於腳本化停住（寫入 `BlockForever`、`do_pause`、`hold_rx_reads` 等）時以 [`ParkSpec::stall`] 停放，
//!   該單位不計入。
//! - 其他情況由測試以 [`SettleTracker::exclude`] 宣告標籤前綴，守衛存活期間不計入。

use crate::fakes::clock::FakeClock;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

type Poke = Arc<dyn Fn() + Send + Sync>;
type Pending = Arc<dyn Fn() -> bool + Send + Sync>;
type Now = Arc<dyn Fn() -> u64 + Send + Sync>;

/// 等待靜止的實時安全網（T2：10 秒以上，只在真的卡住時失敗）：連續這麼久沒有任何進展才失敗。
pub const SETTLE_LIMIT: Duration = Duration::from_secs(10);

/// T2 的上限：尚未處理完的項目持續變動（仍有進展）時，等待從最後一次變動起再算 [`SETTLE_LIMIT`]；
/// 但總等待不超過本值（防止兩個單位互相喚醒、永遠到不了靜止的活鎖讓測試掛住）。
pub const SETTLE_HARD_LIMIT: Duration = Duration::from_secs(120);

/// 單一假時鐘範圍內的靜止判定狀態。
#[derive(Default)]
pub struct SettleTracker {
    state: Mutex<TrackerState>,
    changed: Condvar,
}

impl std::fmt::Debug for SettleTracker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SettleTracker").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct TrackerState {
    activity: u64,
    next_id: u64,
    units: BTreeMap<u64, UnitRec>,
    excluded: BTreeMap<u64, String>,
    /// 相連的追蹤器與其假時鐘讀取函式（[`SettleTracker::link`]）。
    links: Vec<(Weak<SettleTracker>, Now)>,
    /// 測試台啟用 `FakeClock::settle_on_advance` 時的假時鐘；假裝置據此在注入 RX 之前等到靜止（[`observer_clock`]）。
    observer: Option<Weak<FakeClock>>,
    /// 產品執行緒內的等待曾逾時：之後產品端不再等待（避免每片都吃滿安全網），觀察端照常回報失敗。
    poisoned: Option<String>,
}

struct UnitRec {
    label: String,
    /// 綁定中的執行緒名稱（診斷用）。
    thread: Option<String>,
    /// 綁定中的執行緒（產品執行緒自己等待靜止時略過自己）。
    thread_id: Option<ThreadId>,
    park: Option<ParkRec>,
    /// 停放次數（每次進入等待點加一）：忙碌中的單位次數增加＝做完了一段工作（T2 的「仍有進展」）。
    parks: u64,
    /// 上一次停放的等待點（診斷用：反覆停放又立刻離開的單位，逾時訊息看得出它在等什麼）。
    last_park: Option<&'static str>,
}

struct ParkRec {
    what: &'static str,
    wake_at: u64,
    gens: Vec<(Arc<AtomicU64>, u64)>,
    pending: Vec<Pending>,
    poke: Option<Poke>,
    stall: bool,
}

/// 停放規格：等待點在阻塞前描述自己的喚醒條件。
pub struct ParkSpec {
    rec: ParkRec,
}

impl ParkSpec {
    /// `what` 只用於診斷輸出。預設沒有期限、沒有世代：只能由其他明確事件喚醒。
    pub fn new(what: &'static str) -> ParkSpec {
        ParkSpec {
            rec: ParkRec {
                what,
                wake_at: u64::MAX,
                gens: Vec::new(),
                pending: Vec::new(),
                poke: None,
                stall: false,
            },
        }
    }

    /// 假時鐘到達 `at`（含）即視為待喚醒。
    pub fn wake_at(mut self, at: u64) -> ParkSpec {
        self.rec.wake_at = self.rec.wake_at.min(at);
        self
    }

    /// `gen` 不等於 `seen` 即視為待喚醒；`seen` 必須在判斷喚醒條件之前讀取。
    pub fn gen(mut self, gen: &Arc<AtomicU64>, seen: u64) -> ParkSpec {
        self.rec.gens.push((Arc::clone(gen), seen));
        self
    }

    /// 述詞成立即視為待喚醒（在追蹤器鎖內呼叫，必須不阻塞、不取其他會與追蹤器交錯的鎖）。
    pub fn pending(mut self, pending: impl Fn() -> bool + Send + Sync + 'static) -> ParkSpec {
        self.rec.pending.push(Arc::new(pending));
        self
    }

    /// 待喚醒時由觀察者呼叫（例如通知等待者的 condvar）；必須不阻塞、可重入。
    pub fn poke(mut self, poke: impl Fn() + Send + Sync + 'static) -> ParkSpec {
        self.rec.poke = Some(Arc::new(poke));
        self
    }

    /// 腳本化停住（T3）：放行之前不計入靜止。放行以 [`ParkSpec::gen`]／
    /// [`ParkSpec::pending`] 描述：放行端先推進世代再送出放行訊號，等待者真正接手之前即算忙，沒有空窗。
    pub fn stall(mut self) -> ParkSpec {
        self.rec.stall = true;
        self
    }
}

thread_local! {
    static CURRENT: RefCell<Vec<(Weak<SettleTracker>, u64)>> = const { RefCell::new(Vec::new()) };
    static HINTS: RefCell<Vec<(u64, ParkRec)>> = const { RefCell::new(Vec::new()) };
    static NEXT_HINT: Cell<u64> = const { Cell::new(0) };
}

/// [`hint`] 的守衛；drop 時移除附加條件。
#[must_use = "HintGuard drop 即移除附加條件"]
pub struct HintGuard {
    id: u64,
    _not_send: std::marker::PhantomData<*const ()>,
}

/// 附加喚醒條件：存活期間目前執行緒的 [`park`] 會併入 `spec` 的期限、世代、述詞與戳記。
///
/// 用於等待點本身不知道、但呼叫端知道的喚醒來源（例如 reader 在讀取等待中另有假時鐘期限要處理）。
pub fn hint(spec: ParkSpec) -> HintGuard {
    let id = NEXT_HINT.with(|n| {
        let id = n.get().wrapping_add(1);
        n.set(id);
        id
    });
    HINTS.with(|h| h.borrow_mut().push((id, spec.rec)));
    HintGuard {
        id,
        _not_send: std::marker::PhantomData,
    }
}

impl Drop for HintGuard {
    fn drop(&mut self) {
        HINTS.with(|h| {
            let mut hints = h.borrow_mut();
            if let Some(pos) = hints.iter().rposition(|(id, _)| *id == self.id) {
                hints.remove(pos);
            }
        });
    }
}

fn merge_hints(rec: &mut ParkRec) {
    HINTS.with(|h| {
        for (_, hint) in h.borrow().iter() {
            rec.wake_at = rec.wake_at.min(hint.wake_at);
            rec.gens.extend(hint.gens.iter().map(|(g, seen)| (Arc::clone(g), *seen)));
            rec.pending.extend(hint.pending.iter().cloned());
            rec.poke = match (rec.poke.take(), hint.poke.clone()) {
                (Some(a), Some(b)) => Some(Arc::new(move || {
                    a();
                    b();
                })),
                (a, b) => a.or(b),
            };
        }
    });
}

/// 已登記的單位；drop 即結束（從追蹤中移除）。
#[must_use = "Unit drop 即結束追蹤"]
pub struct Unit {
    tracker: Weak<SettleTracker>,
    id: u64,
}

/// [`Unit::bind`] 的守衛；drop 時解除 thread-local 綁定（單位仍存在，直到 [`Unit`] drop）。
#[must_use = "Bound drop 即解除綁定"]
pub struct Bound {
    tracker: Weak<SettleTracker>,
    id: u64,
}

/// [`park`] 的守衛；drop 時回到「忙」。
#[must_use = "ParkGuard drop 即回到忙"]
pub struct ParkGuard {
    tracker: Option<(Weak<SettleTracker>, u64)>,
}

/// 排除守衛；drop 時恢復計入。
#[must_use = "ExcludeGuard drop 即恢復計入"]
pub struct ExcludeGuard {
    tracker: Weak<SettleTracker>,
    id: u64,
}

struct Scan {
    /// 自己與相連追蹤器的 `activity` 總和；各自只增不減，總和不變即兩邊都沒有變動。
    activity: u64,
    /// 自己的 `activity`（等待變更通知用；相連者的變更不經本追蹤器通知，由輪詢發現）。
    own_activity: u64,
    busy: Vec<String>,
    pokes: Vec<Poke>,
    /// 略過的（呼叫端自己的）單位中，有停放且喚醒條件已成立者（例如自推等待者的取消訊號已到）。
    own_due: bool,
    /// 進展標記（T2）：忙碌單位及其停放次數；與上次不同即代表仍有進展。閒置單位（例如以實時切片重新停放的輪詢者）
    /// 不列入，免得真的卡住時安全網被它們無限延長。以（追蹤器序號, 單位, 停放次數）記錄，相連追蹤器的編號不會混淆。
    progress: Vec<(usize, u64, u64)>,
}

impl SettleTracker {
    pub fn new() -> Arc<SettleTracker> {
        Arc::new(SettleTracker::default())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, TrackerState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn bump(&self, st: &mut TrackerState) {
        st.activity = st.activity.wrapping_add(1);
        self.changed.notify_all();
    }

    /// 登記一個「忙」的單位（尚未綁定執行緒）。可在交出端建立、交給接手的執行緒綁定，交接期間仍算忙。
    pub fn unit(self: &Arc<Self>, label: impl Into<String>) -> Unit {
        let mut st = self.lock();
        st.next_id += 1;
        let id = st.next_id;
        st.units.insert(
            id,
            UnitRec {
                label: label.into(),
                thread: None,
                thread_id: None,
                park: None,
                parks: 0,
                last_park: None,
            },
        );
        self.bump(&mut st);
        Unit {
            tracker: Arc::downgrade(self),
            id,
        }
    }

    /// T3：標籤以 `prefix` 開頭的單位，在守衛存活期間不計入靜止。
    pub fn exclude(self: &Arc<Self>, prefix: impl Into<String>) -> ExcludeGuard {
        let mut st = self.lock();
        st.next_id += 1;
        let id = st.next_id;
        st.excluded.insert(id, prefix.into());
        self.bump(&mut st);
        ExcludeGuard {
            tracker: Arc::downgrade(self),
            id,
        }
    }

    /// 把 `other` 併入本追蹤器的靜止判定（只相連一層；`other` 自己的等待不受影響）。
    ///
    /// `now` 讀取 `other` 所屬假時鐘的現在時間：兩邊的期限各以自己的時鐘判斷。以本追蹤器宣告的排除前綴
    /// （[`SettleTracker::exclude`]）同樣套用到 `other`。
    pub fn link(&self, other: &Arc<SettleTracker>, now: impl Fn() -> u64 + Send + Sync + 'static) {
        assert!(!std::ptr::eq(self, Arc::as_ptr(other)), "追蹤器不得與自己相連");
        let mut st = self.lock();
        st.links.push((Arc::downgrade(other), Arc::new(now)));
        self.bump(&mut st);
    }

    /// 記下測試台的假時鐘，供假裝置取得（[`observer_clock`]）。
    pub(crate) fn set_observer(&self, clock: Weak<FakeClock>) {
        self.lock().observer = Some(clock);
    }

    /// 單位與排除的變更次數。
    pub fn activity(&self) -> u64 {
        self.lock().activity
    }

    /// 標籤以 `prefix` 開頭、尚未結束的單位（刻意停住者除外）。
    ///
    /// 給「要等某類背景工作整個做完」的場合：工作停在自己的假時鐘等待點時算閒，靜止不代表它已結束。
    pub fn running_units(&self, prefix: &str, now: u64) -> Vec<String> {
        let st = self.lock();
        st.units
            .values()
            .filter(|unit| unit.label.starts_with(prefix))
            .filter(|unit| {
                !unit.park.as_ref().is_some_and(|park| park.stall && park_due(park, now).is_none())
            })
            .map(|unit| unit.label.clone())
            .collect()
    }

    /// 目前尚未處理完的項目說明（空＝全閒）。
    pub fn describe(&self, now: u64) -> Vec<String> {
        self.scan(now, None).busy
    }

    /// 掃描自己與相連的追蹤器並合併。
    fn scan(&self, now: u64, skip_owner: Option<ThreadId>) -> Scan {
        let (links, inherited): (Vec<_>, Vec<_>) = {
            let st = self.lock();
            (st.links.clone(), st.excluded.values().cloned().collect())
        };
        let mut all = self.scan_one(0, now, skip_owner, &[]);
        for (index, (other, other_now)) in links.iter().enumerate() {
            let Some(other) = other.upgrade() else { continue };
            let one = other.scan_one(index + 1, other_now(), skip_owner, &inherited);
            all.activity = all.activity.wrapping_add(one.activity);
            all.busy.extend(one.busy);
            all.pokes.extend(one.pokes);
            all.own_due |= one.own_due;
            all.progress.extend(one.progress);
        }
        all
    }

    fn scan_one(&self, index: usize, now: u64, skip_owner: Option<ThreadId>, inherited: &[String]) -> Scan {
        let st = self.lock();
        let excluded = |label: &str| {
            st.excluded.values().chain(inherited).any(|p| label.starts_with(p.as_str()))
        };
        let mut busy = Vec::new();
        let mut pokes = Vec::new();
        let mut own_due = false;
        let mut busy_units = Vec::new();
        for (&id, unit) in &st.units {
            if skip_owner.is_some() && unit.thread_id == skip_owner {
                own_due |= unit.park.as_ref().is_some_and(|park| park_due(park, now).is_some());
                continue;
            }
            if excluded(&unit.label) {
                continue;
            }
            let thread = unit.thread.as_deref().unwrap_or("未綁定");
            let Some(park) = &unit.park else {
                let last = unit.last_park.map(|what| format!("，上次停在 {what}")).unwrap_or_default();
                busy.push(format!("單位 {}（{thread}）執行中{last}", unit.label));
                busy_units.push((index, id, unit.parks));
                continue;
            };
            match park_due(park, now) {
                Some(why) => {
                    busy.push(format!("單位 {}（{thread}）停在 {}：{why}", unit.label, park.what));
                    busy_units.push((index, id, unit.parks));
                    if let Some(poke) = &park.poke {
                        pokes.push(Arc::clone(poke));
                    }
                }
                None => {}
            }
        }
        Scan {
            activity: st.activity,
            own_activity: st.activity,
            busy,
            pokes,
            own_due,
            progress: busy_units,
        }
    }

    /// 等到靜止（T1）；`limit` 是實時安全網（T2），逾時回 `Err(尚未處理完的項目)`。
    ///
    /// 已靜止時只做兩次鎖內掃描，不睡眠。輪詢間隔（1 ms）只用在外部世代與述詞這類不經本鎖通知的
    /// 喚醒來源，不是判定依據。
    pub fn wait_settled(&self, now: &dyn Fn() -> u64, limit: Duration) -> Result<(), String> {
        self.wait_settled_inner(now, limit, None)
    }

    fn wait_settled_inner(
        &self,
        now: &dyn Fn() -> u64,
        limit: Duration,
        skip_owner: Option<ThreadId>,
    ) -> Result<(), String> {
        // T2：只在「真的卡住」時失敗——忙碌的單位在 `limit` 內都沒有再停放過（沒做完任何一段工作）
        // 才算卡住；仍有進展（例如注入延遲下 actor 逐筆處理一長串工作）即從該刻重算，總等待以
        // SETTLE_HARD_LIMIT 為限。
        let start = Instant::now();
        let hard_deadline = start + limit.max(SETTLE_HARD_LIMIT);
        let mut deadline = start + limit;
        let mut last_busy;
        let mut last_progress = None;
        loop {
            let first = self.scan(now(), skip_owner);
            if last_progress.as_ref() != Some(&first.progress) {
                last_progress = Some(first.progress.clone());
                deadline = (Instant::now() + limit).min(hard_deadline);
            }
            // 產品端等待者自己的喚醒條件已成立（例如取消訊號已到）：先回去處理，不等其他單位（避免與正在等它的
            // 執行緒互等）。
            if first.own_due {
                return Ok(());
            }
            if first.busy.is_empty() {
                let second = self.scan(now(), skip_owner);
                if second.busy.is_empty() && second.activity == first.activity {
                    return Ok(());
                }
                last_busy = second.busy;
            } else {
                for poke in &first.pokes {
                    poke();
                }
                last_busy = first.busy;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                if last_busy.is_empty() {
                    last_busy.push("活動計數持續變動".to_string());
                }
                return Err(last_busy.join("；"));
            }
            let st = self.lock();
            if st.activity == first.own_activity {
                let _ = self
                    .changed
                    .wait_timeout(st, left.min(Duration::from_millis(1)))
                    .unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    /// 產品執行緒自行推進假時鐘之前（非 threaded FakeClock 的自推等待）等待靜止。
    ///
    /// 呼叫端必須已停放（[`park`]），否則會等自己。逾時只印一次診斷並把追蹤器標成失效，之後產品端不再等待
    /// （不讓每個切片都吃滿安全網）；觀察端的等待仍會回報失敗。
    pub fn wait_settled_from_product(&self, now: &dyn Fn() -> u64) {
        if self.lock().poisoned.is_some() {
            return;
        }
        let me = std::thread::current().id();
        if let Err(busy) = self.wait_settled_inner(now, SETTLE_LIMIT, Some(me)) {
            let name = std::thread::current().name().unwrap_or("?").to_string();
            let msg = format!(
                "執行緒 {name} 自推假時鐘前等待靜止逾時（{SETTLE_LIMIT:?} 內沒有進展或總計超過 {SETTLE_HARD_LIMIT:?}）：{busy}"
            );
            eprintln!("settle: {msg}");
            let mut st = self.lock();
            if st.poisoned.is_none() {
                st.poisoned = Some(msg);
            }
            self.bump(&mut st);
        }
    }

    /// 觀察端（測試台）等待靜止；逾時或追蹤器已失效即 panic 並列出尚未處理完的項目（T2）。
    pub fn settle_or_panic(&self, what: &str, now: &dyn Fn() -> u64) {
        if let Some(msg) = self.lock().poisoned.clone() {
            panic!("{what}：靜止判定已失效（{msg}）");
        }
        if let Err(busy) = self.wait_settled(now, SETTLE_LIMIT) {
            panic!(
                "{what}：等待靜止逾時（{SETTLE_LIMIT:?} 內沒有進展或總計超過 {SETTLE_HARD_LIMIT:?}），尚未處理完：{busy}"
            );
        }
    }

    fn set_park(&self, id: u64, park: Option<ParkRec>) {
        let mut st = self.lock();
        if let Some(unit) = st.units.get_mut(&id) {
            unit.park = park;
        }
        self.bump(&mut st);
    }
}

/// 停放的喚醒條件是否成立（成立時回傳原因）。腳本化停住只認放行訊號（世代、述詞），不認期限：放行之前不計入，
/// 放行之後到真正接手之前算忙。
fn park_due(park: &ParkRec, now: u64) -> Option<String> {
    if !park.stall && now >= park.wake_at {
        return Some(format!("期限 {} 已到（now={now}）", park.wake_at));
    }
    if let Some((gen, seen)) = park
        .gens
        .iter()
        .find(|(gen, seen)| gen.load(Ordering::SeqCst) != *seen)
    {
        return Some(format!("世代 {seen}→{} 未處理", gen.load(Ordering::SeqCst)));
    }
    if park.pending.iter().any(|pending| pending()) {
        return Some("有待處理的輸入".to_string());
    }
    None
}

impl Unit {
    /// 綁定到目前執行緒；之後此執行緒上的 [`park`] 都記到本單位。
    pub fn bind(&self) -> Bound {
        if let Some(tracker) = self.tracker.upgrade() {
            let mut st = tracker.lock();
            if let Some(unit) = st.units.get_mut(&self.id) {
                unit.thread = std::thread::current().name().map(str::to_string);
                unit.thread_id = Some(std::thread::current().id());
            }
            tracker.bump(&mut st);
        }
        CURRENT.with(|c| c.borrow_mut().push((self.tracker.clone(), self.id)));
        Bound {
            tracker: self.tracker.clone(),
            id: self.id,
        }
    }
}

impl Drop for Unit {
    fn drop(&mut self) {
        if let Some(tracker) = self.tracker.upgrade() {
            let mut st = tracker.lock();
            st.units.remove(&self.id);
            tracker.bump(&mut st);
        }
    }
}

impl Drop for Bound {
    fn drop(&mut self) {
        CURRENT.with(|c| {
            let mut stack = c.borrow_mut();
            if let Some(pos) = stack
                .iter()
                .rposition(|(t, id)| *id == self.id && Weak::ptr_eq(t, &self.tracker))
            {
                stack.remove(pos);
            }
        });
    }
}

impl Drop for ParkGuard {
    fn drop(&mut self) {
        if let Some((tracker, id)) = self.tracker.take() {
            if let Some(tracker) = tracker.upgrade() {
                tracker.set_park(id, None);
            }
        }
    }
}

impl Drop for ExcludeGuard {
    fn drop(&mut self) {
        if let Some(tracker) = self.tracker.upgrade() {
            let mut st = tracker.lock();
            st.excluded.remove(&self.id);
            tracker.bump(&mut st);
        }
    }
}

/// 目前執行緒綁定的單位停放於等待點；回傳的守衛 drop 即回到「忙」。
///
/// 沒有綁定單位或已停放（巢狀等待，外層已描述喚醒條件）時是空操作。
pub fn park(spec: ParkSpec) -> ParkGuard {
    let current = CURRENT.with(|c| c.borrow().last().cloned());
    let Some((weak, id)) = current else {
        return ParkGuard { tracker: None };
    };
    let Some(tracker) = weak.upgrade() else {
        return ParkGuard { tracker: None };
    };
    {
        let mut st = tracker.lock();
        let Some(unit) = st.units.get_mut(&id) else {
            return ParkGuard { tracker: None };
        };
        if unit.park.is_some() {
            return ParkGuard { tracker: None };
        }
        let mut rec = spec.rec;
        merge_hints(&mut rec);
        unit.last_park = Some(rec.what);
        unit.park = Some(rec);
        unit.parks = unit.parks.wrapping_add(1);
        tracker.bump(&mut st);
    }
    ParkGuard {
        tracker: Some((weak, id)),
    }
}

/// 目前產品執行緒所屬測試台的假時鐘（測試台已啟用 `FakeClock::settle_on_advance` 時）。
///
/// 假裝置在開埠時記下它，之後測試執行緒注入 RX 之前先等到靜止（T1）；裝置由測試自行建立時也不必逐處接線。
pub(crate) fn observer_clock() -> Option<Weak<FakeClock>> {
    let tracker = CURRENT.with(|c| c.borrow().last().and_then(|(tracker, _)| tracker.upgrade()))?;
    let observer = tracker.lock().observer.clone();
    observer
}

/// 目前執行緒是否綁定了單位（測試執行緒沒有綁定；自動等待靜止只對測試執行緒生效）。
pub fn bound() -> bool {
    CURRENT.with(|c| !c.borrow().is_empty())
}

/// `Select::ready` 可能沒有資料也返回（crossbeam 文件明載）：送出端先放入、後通知時，接收端可能已取走該筆並重新
/// 等待，遲到的通知只會叫醒它一次。呼叫端接著以「忙」的狀態阻塞取出，便會一直算忙。因此返回後核對確有資料，沒有就
/// 重新停放；連續數次都空才視為斷線（斷線時每次都立即返回）。`wait` 回 `false` 表示逾時。
pub fn wait_until_pending(pending: impl Fn() -> bool, mut wait: impl FnMut() -> bool) -> bool {
    const EMPTY_WAKES: usize = 4;
    for _ in 0..EMPTY_WAKES {
        if !wait() {
            return false;
        }
        if pending() {
            break;
        }
    }
    true
}

/// 以停放狀態等待 `rx` 可讀（不取出），回傳是否在 `timeout` 內就緒；就緒後由呼叫端在「忙」的狀態下取出，
/// 避免「已自 channel 取出、仍記為停放」的空窗。停放述詞為 channel 非空。
pub fn wait_ready_parked<T: Send + 'static>(
    what: &'static str,
    rx: &crossbeam_channel::Receiver<T>,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now().checked_add(timeout);
    wait_until_pending(|| !rx.is_empty(), || {
        let watched = rx.clone();
        let _park = park(ParkSpec::new(what).pending(move || !watched.is_empty()));
        let mut select = crossbeam_channel::Select::new();
        select.recv(rx);
        match deadline {
            Some(at) => select.ready_deadline(at).is_ok(),
            None => select.ready_timeout(timeout).is_ok(),
        }
    })
}

/// [`wait_ready_parked`] 的無期限版本：以停放狀態等 `rx` 可讀或斷線（不取出）。
pub fn wait_ready_parked_blocking<T: Send + 'static>(
    what: &'static str,
    rx: &crossbeam_channel::Receiver<T>,
) {
    wait_until_pending(|| !rx.is_empty(), || {
        let watched = rx.clone();
        let _park = park(ParkSpec::new(what).pending(move || !watched.is_empty()));
        let mut select = crossbeam_channel::Select::new();
        select.recv(rx);
        select.ready();
        true
    });
}

/// 腳本化停住（T3）：以 stall 停放等 `release` 可讀或斷線（不取出）。放行訊號送入之後即算忙，
/// 直到呼叫端真正接手；放行之前不計入靜止。
pub fn stall_until_ready<T: Send + 'static>(
    what: &'static str,
    release: &crossbeam_channel::Receiver<T>,
) {
    wait_until_pending(|| !release.is_empty(), || {
        let watched = release.clone();
        let _park = park(ParkSpec::new(what).stall().pending(move || !watched.is_empty()));
        let mut select = crossbeam_channel::Select::new();
        select.recv(release);
        select.ready();
        true
    });
}

/// 腳本化停住（T3）並取出放行訊號：以 stall 停放等 `release` 可讀，就緒後才在「忙」的狀態下取出。放行端已全數消失
/// 時回 `Err`（與 `Receiver::recv` 相同，由呼叫端決定是否失敗）。
///
/// 安全網（T2）：[`SETTLE_HARD_LIMIT`] 內沒有放行即 panic。扣住的目的是保證競爭窗口存在，期限若短到會在注入延遲或
/// 高負載下先到，窗口就默默消失、測試卻照樣通過；因此上限只用來攔真的卡住，而且到期一律明確失敗。
#[track_caller]
pub fn stall_recv<T: Send + 'static>(
    what: &'static str,
    release: &crossbeam_channel::Receiver<T>,
) -> Result<T, crossbeam_channel::RecvError> {
    stall_recv_within(what, release, SETTLE_HARD_LIMIT)
}

#[track_caller]
fn stall_recv_within<T: Send + 'static>(
    what: &'static str,
    release: &crossbeam_channel::Receiver<T>,
    limit: Duration,
) -> Result<T, crossbeam_channel::RecvError> {
    let deadline = Instant::now() + limit;
    let ready = wait_until_pending(|| !release.is_empty(), || {
        let watched = release.clone();
        let _park = park(ParkSpec::new(what).stall().pending(move || !watched.is_empty()));
        let mut select = crossbeam_channel::Select::new();
        select.recv(release);
        select.ready_deadline(deadline).is_ok()
    });
    assert!(ready, "刻意停住逾時（{limit:?} 內沒有放行）：{what}");
    release.recv()
}

/// 延遲注入點（步驟 1：可重複的「變慢」手段）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum DelayPoint {
    /// actor 取出 mailbox 項目之後、dispatch 之前。
    Actor,
    /// reader 讀到 bytes 之後、發布之前。
    Reader,
    /// TxWriter 取出 job 之後、寫入之前；以及寫完之後、送 report 之前。
    Tx,
    /// event matcher 取出一行之後、比對之前。
    Matcher,
    /// console hub 取出一筆 RX／命令之後、處理之前。
    Hub,
}

/// 延遲設定的環境變數：`actor=200,reader=200`（毫秒）。
pub const DELAY_ENV: &str = "SERIALWRAP_TEST_SETTLE_DELAY_MS";

/// 解析 [`DELAY_ENV`] 的值；格式錯誤時回 `Err`（呼叫端 panic，讓測試立刻失敗而不是默默不延遲）。
pub fn parse_delays(spec: &str) -> Result<BTreeMap<DelayPoint, Duration>, String> {
    let mut out = BTreeMap::new();
    for item in spec.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (name, ms) = item
            .split_once('=')
            .ok_or_else(|| format!("{DELAY_ENV} 格式應為 名稱=毫秒：{item:?}"))?;
        let point = match name.trim() {
            "actor" => DelayPoint::Actor,
            "reader" => DelayPoint::Reader,
            "tx" => DelayPoint::Tx,
            "matcher" => DelayPoint::Matcher,
            "hub" => DelayPoint::Hub,
            other => return Err(format!("{DELAY_ENV} 未知的延遲點：{other:?}")),
        };
        let ms: u64 = ms
            .trim()
            .parse()
            .map_err(|_| format!("{DELAY_ENV} 毫秒數無效：{item:?}"))?;
        out.insert(point, Duration::from_millis(ms));
    }
    Ok(out)
}

fn delays() -> &'static BTreeMap<DelayPoint, Duration> {
    static DELAYS: OnceLock<BTreeMap<DelayPoint, Duration>> = OnceLock::new();
    DELAYS.get_or_init(|| match std::env::var(DELAY_ENV) {
        Ok(spec) => parse_delays(&spec).unwrap_or_else(|error| panic!("{error}")),
        Err(_) => BTreeMap::new(),
    })
}

/// 依 [`DELAY_ENV`] 在 `point` 實時睡眠（未設定時是空操作）。呼叫端必須處於「忙」（已取出工作、尚未處理）。
pub fn delay(point: DelayPoint) {
    if let Some(d) = delays().get(&point) {
        std::thread::sleep(*d);
    }
}

/// 注入下已設定、且落在 `points` 內的延遲點（毫秒為 0 者不算）。純函式，供 [`not_applicable_under_injection`] 與單元測試共用。
fn injected_among(
    delays: &BTreeMap<DelayPoint, Duration>,
    points: &[DelayPoint],
) -> Vec<(DelayPoint, Duration)> {
    points
        .iter()
        .filter_map(|point| delays.get(point).map(|d| (*point, *d)))
        .filter(|(_, d)| !d.is_zero())
        .collect()
}

/// 檢查目前 [`DELAY_ENV`] 是否對 `points` 之一設了非零延遲，但不印略過訊息。
///
/// 供核心正確性已由決定性交握覆蓋、僅在無注入時額外執行高頻實時抖動競態迴圈的測試使用。
pub fn has_injection(points: &[DelayPoint]) -> bool {
    !injected_among(delays(), points).is_empty()
}

/// 登記「本測試本來就在量延遲或吞吐，對 `points` 這幾個來源的注入不適用」（規則甲）。
///
/// 回 `true` 表示目前的 [`DELAY_ENV`] 對 `points` 之一設了非零延遲，呼叫端應立即 `return`：在那樣的注入下，被量測的
/// 路徑本來就變慢，測試必然紅燈，這不是產品或測試台的問題。判準數字一律不改、也不放寬；沒有注入、或注入的是其他來源時
/// 回 `false`，測試照常完整執行。
///
/// 只比對呼叫端明列的來源，不維護任何全域清單：未登記的測試不受影響，登記的測試也只在被列出的來源之下略過。
/// 略過時在 stderr 留一行（含測試執行緒名稱、原因與注入值），掃描記錄可以統計；不使用 `#[ignore]`，因此
/// 一般執行與覆蓋率量測都不受影響。`reason` 必填，寫明為何此來源的注入與測試的目的互斥。
pub fn not_applicable_under_injection(points: &[DelayPoint], reason: &str) -> bool {
    let hit = injected_among(delays(), points);
    if hit.is_empty() {
        return false;
    }
    let injected = hit
        .iter()
        .map(|(point, d)| format!("{point:?}={}ms", d.as_millis()))
        .collect::<Vec<_>>()
        .join(",");
    let name = std::thread::current().name().unwrap_or("?").to_string();
    eprintln!("settle: 略過 {name}：不適用此來源的注入（{injected}）：{reason}");
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHORT: Duration = Duration::from_millis(30);

    fn settled(t: &SettleTracker, now: u64) -> Result<(), String> {
        t.wait_settled(&|| now, SHORT)
    }

    #[test]
    fn unit_is_busy_until_parked_and_due_wake_counts_as_busy() {
        let t = SettleTracker::new();
        assert!(settled(&t, 0).is_ok(), "沒有任何單位即靜止");
        let unit = t.unit("op");
        let err = settled(&t, 0).unwrap_err();
        assert!(err.contains("單位 op（未綁定）執行中"), "{err}");
        let bound = unit.bind();
        {
            let _park = park(ParkSpec::new("等待點").wake_at(100));
            assert!(settled(&t, 99).is_ok(), "期限未到的停放算閒");
            let err = settled(&t, 100).unwrap_err();
            assert!(err.contains("期限 100 已到"), "{err}");
        }
        assert!(settled(&t, 0).is_err(), "離開等待點即回到忙");
        drop(bound);
        drop(unit);
        assert!(settled(&t, 0).is_ok(), "單位結束即不再追蹤");
    }

    #[test]
    fn generation_and_pending_block_settle() {
        let t = SettleTracker::new();
        let gen = Arc::new(AtomicU64::new(0));
        let unit = t.unit("reader");
        let _bound = unit.bind();
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let watched = Arc::clone(&flag);
        let _park = park(
            ParkSpec::new("讀取")
                .gen(&gen, 0)
                .pending(move || watched.load(Ordering::SeqCst)),
        );
        assert!(settled(&t, 0).is_ok());
        gen.fetch_add(1, Ordering::SeqCst);
        assert!(settled(&t, 0).unwrap_err().contains("世代 0→1 未處理"));
        gen.fetch_sub(1, Ordering::SeqCst);
        flag.store(true, Ordering::SeqCst);
        assert!(settled(&t, 0).unwrap_err().contains("有待處理的輸入"));
        flag.store(false, Ordering::SeqCst);
        assert!(settled(&t, 0).is_ok());
    }

    #[test]
    fn progress_extends_safety_net_and_only_stuck_units_fail() {
        // T2：忙碌單位持續做完工作（每段之間停放一次）時，安全網從最後一次進展起重算；沒有任何進展才失敗。
        let t = SettleTracker::new();
        let mine = t.unit("actor");
        let (done_tx, done_rx) = crossbeam_channel::bounded::<()>(1);
        let worker = std::thread::spawn(move || {
            let _b = mine.bind();
            // 9 段、每段 SHORT/3（總長約 3×SHORT）；段與段之間停放且喚醒條件成立（仍有下一筆工作）。
            for _ in 0..9 {
                std::thread::sleep(SHORT / 3);
                let _p = park(ParkSpec::new("下一筆").pending(|| true));
            }
            let _p = park(ParkSpec::new("做完"));
            let _ = done_rx.recv();
        });
        let started = Instant::now();
        assert!(t.wait_settled(&|| 0, SHORT).is_ok(), "仍有進展時不得在 SHORT 就失敗");
        assert!(started.elapsed() >= SHORT, "靜止只能在全部做完之後成立");
        done_tx.send(()).unwrap();
        worker.join().unwrap();

        // 完全沒有進展（忙碌單位不再停放）：照舊在 SHORT 失敗。
        let stuck = t.unit("stuck");
        let started = Instant::now();
        let err = t.wait_settled(&|| 0, SHORT).unwrap_err();
        assert!(err.contains("單位 stuck（未綁定）執行中"), "{err}");
        assert!(started.elapsed() < SETTLE_HARD_LIMIT, "卡住時不得等到總上限");
        drop(stuck);
    }

    #[test]
    fn nested_park_is_noop() {
        let t = SettleTracker::new();
        let unit = t.unit("lane");
        let _bound = unit.bind();
        let outer = park(ParkSpec::new("外層").wake_at(50));
        {
            let _inner = park(ParkSpec::new("內層").wake_at(10));
            assert!(settled(&t, 20).is_ok(), "巢狀等待沿用外層的喚醒條件");
        }
        drop(outer);
    }

    #[test]
    fn stall_is_excluded_until_released() {
        let t = SettleTracker::new();
        let release = Arc::new(AtomicU64::new(0));
        let unit = t.unit("tx");
        let _bound = unit.bind();
        let _park = park(ParkSpec::new("BlockForever").stall().gen(&release, 0).wake_at(5));
        assert!(settled(&t, 100).is_ok(), "腳本化停住不計入、也不認期限");
        release.fetch_add(1, Ordering::SeqCst);
        let err = settled(&t, 100).unwrap_err();
        assert!(err.contains("BlockForever"), "放行後到接手之前算忙：{err}");
    }

    #[test]
    fn exclude_guard_restores_on_drop() {
        let t = SettleTracker::new();
        let _unit = t.unit("hub-x");
        let guard = t.exclude("hub");
        assert!(settled(&t, 0).is_ok(), "排除的前綴不計入");
        drop(guard);
        assert!(settled(&t, 0).is_err());
    }

    #[test]
    fn linked_tracker_is_part_of_settle() {
        // 例如 EventEngine 以自己的假時鐘運作：服務端等待靜止時必須看得到 matcher 還在處理。
        let service = SettleTracker::new();
        let engine = SettleTracker::new();
        let engine_now = Arc::new(AtomicU64::new(0));
        let read = Arc::clone(&engine_now);
        assert!(settled(&service, 0).is_ok());
        service.link(&engine, move || read.load(Ordering::SeqCst));
        let unit = engine.unit("event matcher");
        assert!(settled(&service, 0).unwrap_err().contains("單位 event matcher（未綁定）執行中"));
        let bound = unit.bind();
        {
            // 期限以對方自己的時鐘判斷，與本端的時間無關。
            let _park = park(ParkSpec::new("等工作").wake_at(100));
            assert!(settled(&service, 1_000).is_ok());
            engine_now.store(100, Ordering::SeqCst);
            assert!(settled(&service, 0).unwrap_err().contains("期限 100 已到"));
            engine_now.store(0, Ordering::SeqCst);
        }
        assert!(settled(&service, 0).is_err(), "對方回到忙碌");
        {
            // 本端宣告的排除同樣適用於對方的單位。
            let _guard = service.exclude("event ");
            assert!(settled(&service, 0).is_ok());
        }
        assert_eq!(engine.running_units("event ", 0), ["event matcher"], "停放中的單位仍未結束");
        assert!(engine.running_units("attach ", 0).is_empty());
        {
            let _stall = park(ParkSpec::new("刻意停住").stall());
            assert!(engine.running_units("event ", 0).is_empty(), "刻意停住者不計入");
        }
        drop(bound);
        drop(unit);
        drop(engine);
        assert!(settled(&service, 0).is_ok(), "對方已消失即不再計入");
    }

    #[test]
    fn poke_is_called_for_due_waiters_and_poison_is_reported() {
        let t = SettleTracker::new();
        let pokes = Arc::new(AtomicU64::new(0));
        let counter = Arc::clone(&pokes);
        let unit = t.unit("rx");
        let bound = unit.bind();
        let park_guard = park(ParkSpec::new("快照等待").wake_at(1).poke(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        assert!(settled(&t, 1).is_err());
        assert!(pokes.load(Ordering::SeqCst) >= 1, "到期的等待者會被戳");
        drop(park_guard);
        drop(bound);
        // 另一條執行緒仍在忙：產品端等待逾時後標成失效，觀察端立即回報。
        let t2 = Arc::clone(&t);
        std::thread::spawn(move || {
            let mine = t2.unit("self");
            let _b = mine.bind();
            let _p = park(ParkSpec::new("自推"));
            let started = Instant::now();
            t2.wait_settled_inner(&|| 0, SHORT, Some(std::thread::current().id())).unwrap_err();
            assert!(started.elapsed() >= SHORT);
        })
        .join()
        .unwrap();
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut st = t.lock();
            st.poisoned = Some("測試".to_string());
            drop(st);
            t.settle_or_panic("推進", &|| 0);
        }));
        assert!(caught.is_err(), "失效的追蹤器在觀察端必須 panic");
        drop(unit);
    }

    #[test]
    fn hint_merges_into_park_and_stall_until_ready_releases_on_signal() {
        let t = SettleTracker::new();
        let unit = t.unit("reader");
        let bound = unit.bind();
        {
            let _hint = hint(ParkSpec::new("附加").wake_at(7));
            let _park = park(ParkSpec::new("讀取"));
            assert!(settled(&t, 6).is_ok());
            assert!(settled(&t, 7).unwrap_err().contains("期限 7 已到"), "附加條件併入停放");
        }
        {
            let _park = park(ParkSpec::new("讀取"));
            assert!(settled(&t, 1_000).is_ok(), "附加條件守衛結束後不再併入");
        }
        drop(bound);
        drop(unit);

        // 刻意停住：放行訊號送入之前不計入；送入之後、接手之前算忙。
        let (release_tx, release_rx) = crossbeam_channel::bounded::<()>(1);
        let (entered_tx, entered_rx) = crossbeam_channel::bounded::<()>(1);
        let (go_tx, go_rx) = crossbeam_channel::bounded::<()>(1);
        let t2 = Arc::clone(&t);
        let worker = std::thread::spawn(move || {
            let mine = t2.unit("op");
            let _b = mine.bind();
            let _ = entered_tx.send(());
            stall_until_ready("測試暫停", &release_rx);
            // 接手前再等一次（模擬接手之前的空窗），此時必須算忙。
            let _ = go_rx.recv();
            let _ = release_rx.recv();
        });
        entered_rx.recv().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while t.wait_settled(&|| 0, SHORT).is_err() {
            assert!(Instant::now() < deadline, "停住的單位應不計入");
        }
        release_tx.send(()).unwrap();
        assert!(settled(&t, 0).is_err(), "放行之後、接手之前算忙");
        go_tx.send(()).unwrap();
        worker.join().unwrap();
        assert!(settled(&t, 0).is_ok());
    }

    #[test]
    fn stall_recv_is_bounded_and_fails_loudly() {
        // 放行：取出訊號；放行端消失：回 Err，不等安全網。
        let (tx, rx) = crossbeam_channel::bounded::<u8>(1);
        tx.send(7).unwrap();
        assert_eq!(stall_recv_within("放行", &rx, SHORT), Ok(7));
        drop(tx);
        assert!(stall_recv_within("放行端消失", &rx, SETTLE_HARD_LIMIT).is_err());

        // 沒有人放行：到安全網即明確失敗，不得無限等待，也不得默默放行（競爭窗口會無聲消失）。
        let (_keep, never) = crossbeam_channel::bounded::<u8>(1);
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = stall_recv_within("永不放行", &never, SHORT);
        }));
        let message = *caught.expect_err("逾時必須失敗").downcast::<String>().expect("panic 訊息");
        assert!(message.contains("永不放行"), "{message}");
    }

    #[test]
    fn injected_among_only_matches_listed_nonzero_points() {
        let delays = parse_delays("actor=30,hub=0,reader=100").unwrap();
        // 列出的來源有非零注入才命中。
        assert_eq!(
            injected_among(&delays, &[DelayPoint::Actor, DelayPoint::Tx]),
            vec![(DelayPoint::Actor, Duration::from_millis(30))]
        );
        // 零毫秒不算注入。
        assert!(injected_among(&delays, &[DelayPoint::Hub]).is_empty());
        // 有注入但不在登記範圍內：不命中（未登記的來源不受影響）。
        assert!(injected_among(&delays, &[DelayPoint::Matcher, DelayPoint::Tx]).is_empty());
        // 沒有注入。
        assert!(injected_among(&BTreeMap::new(), &[DelayPoint::Actor, DelayPoint::Hub]).is_empty());
        // 沒有列出任何來源就永遠不命中。
        assert!(injected_among(&delays, &[]).is_empty());
        assert!(!has_injection(&[]));
    }

    #[test]
    fn parse_delays_reads_each_point_and_rejects_unknown() {
        let parsed = parse_delays("actor=200, reader=5,tx=0").unwrap();
        assert_eq!(parsed.get(&DelayPoint::Actor), Some(&Duration::from_millis(200)));
        assert_eq!(parsed.get(&DelayPoint::Reader), Some(&Duration::from_millis(5)));
        assert_eq!(parsed.get(&DelayPoint::Tx), Some(&Duration::ZERO));
        assert_eq!(parsed.get(&DelayPoint::Matcher), None);
        assert!(parse_delays("").unwrap().is_empty());
        assert!(parse_delays("actor").is_err());
        assert!(parse_delays("op=1").is_err());
        assert!(parse_delays("hub=x").is_err());
    }

    #[test]
    fn empty_wake_is_waited_again_and_disconnect_returns() {
        // 第一次醒來沒有資料：必須再等一次，而不是交給呼叫端阻塞取出。
        let (tx, rx) = crossbeam_channel::bounded::<()>(1);
        let mut waits = 0;
        assert!(wait_until_pending(|| !rx.is_empty(), || {
            waits += 1;
            if waits == 2 {
                tx.send(()).unwrap();
            }
            true
        }));
        assert_eq!((waits, rx.len()), (2, 1));
        // 逾時照實回報。
        rx.recv().unwrap();
        assert!(!wait_until_pending(|| !rx.is_empty(), || false));
        // 斷線：不得一直重等。
        drop(tx);
        wait_ready_parked_blocking("斷線", &rx);
        assert!(rx.recv().is_err());
    }
}
