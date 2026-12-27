//! 計畫 C1：console 持有者掃描的事件開關（規則 Q1～Q5）。
//!
//! **判定不變（Q1）**：誰持有 vtty 一律由原本的全機掃描（`held_fd_targets`）決定；事件只回答「上次掃描之後，有沒有人
//! 開過或關過被監看的 vtty」。沒有事件時沿用上次掃描結果（Q2）；有事件時事件取出當下掃一次，並在
//! [`SETTLE_DELAY_NS`] 之後的下一次查詢再掃一次，才算穩定（Q3）。事件不可靠（建立失敗、佇列溢位、監看被非預期移除、
//! 不支援的平台）時退回每次都掃（Q4）。即使沒有事件，距上次掃描超過保底間隔也重掃一次：上次結果中有被監看的 vtty
//! 有人持有時為 [`BACKSTOP_HELD_NS`]（60 s），否則為 [`BACKSTOP_NS`]（600 s）；保底掃描與快取對被監看的路徑結果不同時
//! 記 WARNING（Q5）。持有中的間隔較短，是因為有一種關閉核心不會即時送事件：多執行緒程式在另一條執行緒卡在 `read()`
//! 時關閉，fd 先從 `/proc` 消失，IN_CLOSE 要等 `read` 返回（編排者 12-26 裁決，BC-48）。
//!
//! 拉取式：只在呼叫端（hub 每 3 s、RPC 前）查詢時讀乾事件並決定要不要掃，不另開執行緒，全 daemon 共用一個開關。
//! 快取只對「被監看的路徑」保證與掃描相同；未監看的路徑（別的終端機、ttyUSB 等）可能過期——消費端只查自己建立的 vtty。
//!
//! **時間戳規則**（審查 V053-ecf0850-1）：所有時間戳都在鎖內讀。「未穩定」的戳記在它涵蓋的動作（讀乾事件、加上
//! 監看、移除註冊）**之後**讀，而且只往後不往前（[`ScanGate::mark_unsettled`]）；掃描開始時間在鎖內、讀乾事件之後讀，
//! 放開鎖之後才真正開始掃描，所以它不晚於實際開始的時間。兩者都由同一把鎖排序：一次掃描只有在「開始時間不早於最後
//! 一次變動加上 [`SETTLE_DELAY_NS`]」時才清掉未穩定，因此不會被開始得比變動更早的掃描清掉。若在取鎖之前讀時鐘，讀完
//! 之後被停住的執行緒會帶著過去的時間進來，使進行中、其實早於變動開始的掃描誤判已穩定。

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard};

/// Q3：事件之後至少要有一次「開始時間不早於最後事件加上此延遲」的掃描，才視為穩定（涵蓋 IN_OPEN 先於 fd 出現在
/// `/proc`、關閉後 fd 稍晚才消失）。
pub const SETTLE_DELAY_NS: u64 = 100_000_000;
/// Q5：沒有事件時的保底掃描間隔（距上次掃描「超過」此值的下一次查詢才掃）；上次結果中沒有被監看的 vtty 有人持有時適用。
pub const BACKSTOP_NS: u64 = 600_000_000_000;
/// Q5（BC-48）：上次結果中有被監看的 vtty 有人持有時的保底間隔。未監看的路徑（別的終端機）有人持有不算。
pub const BACKSTOP_HELD_NS: u64 = 60_000_000_000;
/// Q4：退回後重新嘗試建立監看的間隔（佇列溢位不等待，下一次查詢即重建）。
pub const RETRY_NS: u64 = 30_000_000_000;

/// 事件來源送來的一筆事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeldEvent {
    /// 監看代號 `wd` 對應的檔案被開啟或關閉（IN_OPEN／IN_CLOSE_*）。
    Activity(i32),
    /// 監看 `wd` 被核心移除（IN_IGNORED）；自己移除的監看在移除當下即自對照表刪掉，之後到達者視為未知而忽略。
    Removed(i32),
    /// 事件佇列溢位（IN_Q_OVERFLOW）：之前的事件可能遺失。
    Overflow,
}

/// 事件來源（Linux：inotify；測試：腳本替身）。
pub trait HeldEventSource: Send {
    /// 監看 `path` 的開啟與關閉；回監看代號。同一 inode 重複監看可回同一代號（呼叫端以參照計數處理）。
    fn add_watch(&mut self, path: &str) -> Result<i32, String>;
    /// 移除監看（已不存在者忽略）。
    fn rm_watch(&mut self, wd: i32);
    /// 不阻塞地讀乾目前佇列；`Err` 代表來源本身故障（之後不再使用此來源）。
    fn drain(&mut self, out: &mut Vec<HeldEvent>) -> Result<(), String>;
}

/// 建立事件來源；`Err` 為建立失敗（例如 inotify 實例數達上限）。
pub type SourceFactory = Box<dyn Fn() -> Result<Box<dyn HeldEventSource>, String> + Send + Sync>;

/// 單調時鐘（奈秒）。
pub type NowFn = Box<dyn Fn() -> u64 + Send + Sync>;

/// WARNING 行出口。
pub type WarnFn = Box<dyn Fn(&str) + Send + Sync>;

/// 退回每次掃描的原因（Q4）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FallbackReason {
    /// 平台沒有事件來源。
    Unsupported,
    /// 事件來源建立失敗。
    InitFailed(String),
    /// 新增監看失敗。
    WatchFailed(String),
    /// 監看被核心非預期移除。
    WatchRemoved(String),
    /// 事件佇列溢位。
    Overflow,
    /// 讀取事件失敗。
    SourceFailed(String),
}

impl FallbackReason {
    fn describe(&self) -> String {
        match self {
            FallbackReason::Unsupported => "此平台沒有檔案事件監看".to_string(),
            FallbackReason::InitFailed(e) => format!("事件監看建立失敗：{e}"),
            FallbackReason::WatchFailed(e) => format!("新增監看失敗：{e}"),
            FallbackReason::WatchRemoved(p) => format!("監看被非預期移除：{p}"),
            FallbackReason::Overflow => "事件佇列溢位".to_string(),
            FallbackReason::SourceFailed(e) => format!("讀取事件失敗：{e}"),
        }
    }
}

/// 診斷與測試用的累計數字。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GateStats {
    /// 實際執行的掃描次數。
    pub scans: u64,
    /// 直接回快取的查詢次數。
    pub cached: u64,
    /// 進入退回狀態的次數。
    pub fallbacks: u64,
    /// 自退回恢復的次數。
    pub recoveries: u64,
    /// 保底掃描與快取（被監看的路徑）不一致的次數。
    pub backstop_mismatches: u64,
}

enum Source {
    /// 尚未建立（第一次註冊或查詢時才建立，CLI 等不用 console 的行程不付成本）。
    NotOpened,
    Open(Box<dyn HeldEventSource>),
    /// 建立失敗或故障；退回中，由恢復流程重建。
    Broken,
}

struct Reg {
    id: u64,
    path: String,
    wd: Option<i32>,
}

struct Fallback {
    reason: FallbackReason,
    retry_at: u64,
}

// 註冊數與 wd 數都很小（每個 vtty 一筆），以 Vec 線性查找：比 BTreeMap／HashMap 少約 5 KB 執行檔（daemon 體積守門）。
struct State {
    source: Source,
    /// 依註冊順序排列。
    regs: Vec<Reg>,
    next_reg: u64,
    /// （wd, 使用中的註冊數）。
    wds: Vec<(i32, usize)>,
    /// 最近一次成功掃描的結果與開始時間。
    cache: Option<(HashSet<String>, u64)>,
    /// 最近一次觀察到變動（事件、註冊、移除註冊、恢復）的時間；`None` 為已穩定。
    unsettled_since: Option<u64>,
    fallback: Option<Fallback>,
    stats: GateStats,
}

/// 此平台的事件來源：Linux 為 inotify，其餘平台不支援（`None`，一律每次掃描）。
pub fn native_source_factory() -> Option<SourceFactory> {
    #[cfg(target_os = "linux")]
    {
        Some(Box::new(|| {
            super::inotify::InotifySource::open().map(|source| Box::new(source) as Box<dyn HeldEventSource>)
        }))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// console 持有者掃描的事件開關（見模組說明）。
pub struct ScanGate {
    state: Mutex<State>,
    open_source: Option<SourceFactory>,
    now: NowFn,
    warn: WarnFn,
}

/// 監看註冊；drop 時移除監看並把開關標為未穩定（下一次查詢重掃）。放在 [`super::KeepAlive`] 內、宣告於 slave fd 之前，
/// 使監看先於 fd 關閉而移除。
pub struct WatchGuard {
    gate: Arc<ScanGate>,
    id: u64,
}

impl Drop for WatchGuard {
    fn drop(&mut self) {
        self.gate.unwatch(self.id);
    }
}

impl std::fmt::Debug for WatchGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchGuard").field("id", &self.id).finish()
    }
}

impl ScanGate {
    /// `open_source` 為 `None` 代表平台不支援（一律退回每次掃描）。
    pub fn new(open_source: Option<SourceFactory>, now: NowFn, warn: WarnFn) -> Arc<ScanGate> {
        Arc::new(ScanGate {
            state: Mutex::new(State {
                source: Source::NotOpened,
                regs: Vec::new(),
                next_reg: 1,
                wds: Vec::new(),
                cache: None,
                unsettled_since: None,
                fallback: None,
                stats: GateStats::default(),
            }),
            open_source,
            now,
            warn,
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 目前的累計數字。
    pub fn stats(&self) -> GateStats {
        self.lock().stats
    }

    /// 目前是否處於退回（每次掃描）狀態。
    pub fn fallback_reason(&self) -> Option<FallbackReason> {
        self.lock().fallback.as_ref().map(|f| f.reason.clone())
    }

    /// 監看 `path`（vtty slave）的開啟與關閉。註冊當下即標為未穩定：同一 pts 編號先前可能由別的程式持有（未監看時
    /// 快取可能已過期），下一次查詢必須重掃（審查第 1 題）。
    pub fn watch(self: &Arc<Self>, path: &str) -> WatchGuard {
        let mut guard = self.lock();
        let st: &mut State = &mut guard;
        self.ensure_source(st);
        let id = st.next_reg;
        st.next_reg += 1;
        let mut wd = None;
        if let Source::Open(source) = &mut st.source {
            match source.add_watch(path) {
                Ok(w) => {
                    wd = Some(w);
                    add_ref(&mut st.wds, w);
                }
                Err(e) => self.enter_fallback(st, FallbackReason::WatchFailed(format!("{path}：{e}")), RETRY_NS),
            }
        }
        st.regs.push(Reg {
            id,
            path: path.to_string(),
            wd,
        });
        // 加上監看之後才讀時鐘：監看加上之前的開關不會有事件，只能由開始時間晚於此刻加延遲的掃描涵蓋。
        self.mark_unsettled(st);
        WatchGuard {
            gate: Arc::clone(self),
            id,
        }
    }

    /// 移除註冊；同一 wd 已無其他註冊時才 `rm_watch`。wd 在此當下自對照表刪除，之後到達的 IN_IGNORED 視為預期。
    /// 移除後標為未穩定：保守地讓下一次查詢重掃（vtty 關閉、重建時 core 的 console 紀錄可能仍在途）。
    fn unwatch(&self, id: u64) {
        let mut guard = self.lock();
        let st: &mut State = &mut guard;
        let Some(pos) = st.regs.iter().position(|reg| reg.id == id) else {
            return;
        };
        let reg = st.regs.remove(pos);
        if let Some(wd) = reg.wd {
            if let Some(i) = st.wds.iter().position(|(w, _)| *w == wd) {
                if st.wds[i].1 > 1 {
                    st.wds[i].1 -= 1;
                } else {
                    st.wds.swap_remove(i);
                    if let Source::Open(source) = &mut st.source {
                        source.rm_watch(wd);
                    }
                }
            }
        }
        self.mark_unsettled(st);
    }

    /// 保底間隔（Q5、BC-48）：`held`（上次掃描結果）中有任何被監看的路徑有人持有時為 [`BACKSTOP_HELD_NS`]，否則為
    /// [`BACKSTOP_NS`]。
    fn backstop_interval(regs: &[Reg], held: &HashSet<String>) -> u64 {
        if regs.iter().any(|reg| held.contains(&reg.path)) {
            BACKSTOP_HELD_NS
        } else {
            BACKSTOP_NS
        }
    }

    /// 標為未穩定：戳記在鎖內、於呼叫端涵蓋的動作之後讀，且只往後不往前（見模組說明的時間戳規則）。
    fn mark_unsettled(&self, st: &mut State) {
        let now = (self.now)();
        st.unsettled_since = Some(st.unsettled_since.map_or(now, |since| since.max(now)));
    }

    /// 以開關決定是否呼叫 `scan`（原本的全機掃描）；回傳值與 `scan` 的型別相同。
    ///
    /// 順序固定為「讀乾事件 → 讀時鐘 → 決定 → 掃描」：掃描途中到達的事件留在佇列，下一次查詢一定看得到（反過來先掃
    /// 再讀會吃掉事件，使已關閉的 vtty 一直被當成持有）。退回狀態下每次都掃（0.5.2 行為）；恢復在掃描之後嘗試，恢復後
    /// 先標為未穩定，讓之後的查詢補掃到穩定。
    pub fn held_with(&self, scan: &dyn Fn() -> Option<HashSet<String>>) -> Option<HashSet<String>> {
        self.held_with_policy(scan, true)
    }

    /// X15：快速 RX 查詢遇到退回狀態即視為未知，掃描與恢復留給原有 3 秒查詢。
    pub fn held_for_rx(&self, scan: &dyn Fn() -> Option<HashSet<String>>) -> Option<HashSet<String>> {
        self.held_with_policy(scan, false)
    }

    // 一般查詢與 RX 快速查詢共用掃描流程，避免將整段恢復／穩定判斷各自展開。
    #[inline(never)]
    fn held_with_policy(&self, scan: &dyn Fn() -> Option<HashSet<String>>, allow_fallback: bool) -> Option<HashSet<String>> {
        let (now, backstop_only) = {
            let mut guard = self.lock();
            let st: &mut State = &mut guard;
            self.ensure_source(st);
            self.drain(st);
            if !allow_fallback && st.fallback.is_some() { return None; }
            // 掃描開始時間：鎖內、讀乾事件之後（時間戳規則）。
            let now = (self.now)();
            let backstop_due = st
                .cache
                .as_ref()
                .is_some_and(|(held, at)| now.saturating_sub(*at) > Self::backstop_interval(&st.regs, held));
            let must_scan =
                st.fallback.is_some() || st.cache.is_none() || st.unsettled_since.is_some() || backstop_due;
            if !must_scan {
                st.stats.cached += 1;
                return st.cache.as_ref().map(|(held, _)| held.clone());
            }
            st.stats.scans += 1;
            (now, st.fallback.is_none() && st.unsettled_since.is_none() && backstop_due)
        };
        // 掃描期間不持鎖（真機一次約 30～50 ms）：建立／移除監看（attach 建 PTY、console 拆除）與 hub 的查詢不等這次
        // 掃描，與 0.5.2 各自掃描互不阻塞相同。掃描途中到達的事件留在佇列或由別的查詢讀出；讀出的戳記在鎖內、晚於本次
        // 開始時間，下面的穩定判斷因此不會清掉它。
        let result = scan();
        let mut guard = self.lock();
        let st: &mut State = &mut guard;
        // 只有本次是最新開始的掃描才寫回：較早開始、較晚完成的結果不得覆蓋較新的結果。
        if !matches!(&st.cache, Some((_, at)) if *at > now) {
            match &result {
                None => st.cache = None,
                Some(held) => {
                    if backstop_only {
                        // 比對前再讀一次事件（審查 V053-ecf0850-2）：掃描途中有開關事件或註冊變動時，差異可能就是這段
                        // 期間的變化，不算漏事件；讀出的事件照常標為未穩定，下一次查詢補掃。
                        self.drain(st);
                        if st.unsettled_since.is_none() {
                            self.check_backstop(st, held);
                        }
                    }
                    if st
                        .unsettled_since
                        .is_some_and(|since| now >= since.saturating_add(SETTLE_DELAY_NS))
                    {
                        st.unsettled_since = None;
                    }
                    st.cache = Some((held.clone(), now));
                }
            }
        }
        // 恢復時監看在掃描結束後才重新加上，穩定窗口從重新監看之後起算（`try_recover` 內讀時鐘），不能用掃描開始的時間。
        self.try_recover(st);
        result
    }

    /// 第一次使用時建立事件來源；平台不支援或建立失敗即退回。
    fn ensure_source(&self, st: &mut State) {
        if !matches!(st.source, Source::NotOpened) {
            return;
        }
        match &self.open_source {
            None => {
                st.source = Source::Broken;
                self.enter_fallback(st, FallbackReason::Unsupported, u64::MAX);
            }
            Some(open) => match open() {
                Ok(source) => st.source = Source::Open(source),
                Err(e) => {
                    st.source = Source::Broken;
                    self.enter_fallback(st, FallbackReason::InitFailed(e), RETRY_NS);
                }
            },
        }
    }

    /// 讀乾事件。被監看路徑的開關事件 → 未穩定；溢位、非預期的監看移除、讀取失敗 → 退回。未穩定的戳記在讀乾之後才讀
    /// 時鐘（時間戳規則），一批事件只讀一次。
    fn drain(&self, st: &mut State) {
        let Source::Open(source) = &mut st.source else {
            return;
        };
        let mut events = Vec::new();
        if let Err(e) = source.drain(&mut events) {
            st.source = Source::Broken;
            self.enter_fallback(st, FallbackReason::SourceFailed(e), RETRY_NS);
            return;
        }
        let mut changed = false;
        let mut fallback = None;
        for ev in events {
            match ev {
                HeldEvent::Activity(wd) => {
                    if st.wds.iter().any(|(w, _)| *w == wd) {
                        changed = true;
                    }
                }
                HeldEvent::Removed(wd) => {
                    let Some(i) = st.wds.iter().position(|(w, _)| *w == wd) else {
                        continue; // 自己移除的監看，或已處理過
                    };
                    st.wds.swap_remove(i);
                    let mut paths = Vec::new();
                    for reg in st.regs.iter_mut() {
                        if reg.wd == Some(wd) {
                            reg.wd = None;
                            paths.push(reg.path.clone());
                        }
                    }
                    changed = true;
                    fallback = Some(FallbackReason::WatchRemoved(paths.join(",")));
                }
                HeldEvent::Overflow => {
                    changed = true;
                    fallback = Some(FallbackReason::Overflow);
                }
            }
        }
        if changed {
            self.mark_unsettled(st);
        }
        // 同一批事件只進入一次，原因以最後一個為準；已在退回中則只更新原因。
        if let Some(reason) = fallback {
            self.enter_fallback(st, reason, 0);
        }
    }

    /// 進入退回狀態（已在退回中只更新原因與重試時間，不重複記錄）。
    fn enter_fallback(&self, st: &mut State, reason: FallbackReason, retry_after: u64) {
        let retry_at = (self.now)().saturating_add(retry_after);
        match &mut st.fallback {
            Some(fallback) => {
                fallback.reason = reason;
                fallback.retry_at = retry_at;
            }
            None => {
                (self.warn)(&format!(
                    "WARNING console 持有者事件監看退回每次掃描（{}）",
                    reason.describe()
                ));
                st.stats.fallbacks += 1;
                st.fallback = Some(Fallback { reason, retry_at });
            }
        }
    }

    /// 退回中且到了重試時間：重建事件來源（必要時）並重新監看全部註冊；全部成功即恢復，標為未穩定以補掃。
    fn try_recover(&self, st: &mut State) {
        let Some(fallback) = st.fallback.as_ref() else {
            return;
        };
        if fallback.reason == FallbackReason::Unsupported || (self.now)() < fallback.retry_at {
            return;
        }
        if !matches!(st.source, Source::Open(_)) {
            let Some(open) = &self.open_source else {
                return;
            };
            match open() {
                Ok(source) => {
                    st.source = Source::Open(source);
                    st.wds.clear();
                    for reg in st.regs.iter_mut() {
                        reg.wd = None;
                    }
                }
                Err(e) => {
                    self.enter_fallback(st, FallbackReason::InitFailed(e), RETRY_NS);
                    return;
                }
            }
        }
        let Source::Open(source) = &mut st.source else {
            return;
        };
        // 重新監看全部註冊（同一 inode 回同一 wd；監看已失效者得到新 wd），對照表依結果重建。溢位可能連 IN_IGNORED 都吃掉，
        // 所以不沿用舊 wd。
        let mut wds = Vec::new();
        let mut failed = None;
        for reg in st.regs.iter_mut() {
            match source.add_watch(&reg.path) {
                Ok(wd) => {
                    reg.wd = Some(wd);
                    add_ref(&mut wds, wd);
                }
                Err(e) => {
                    reg.wd = None;
                    failed.get_or_insert_with(|| format!("{}：{e}", reg.path));
                }
            }
        }
        st.wds = wds;
        if let Some(e) = failed {
            self.enter_fallback(st, FallbackReason::WatchFailed(e), RETRY_NS);
            return;
        }
        st.fallback = None;
        st.stats.recoveries += 1;
        // 重新監看之後才讀時鐘（時間戳規則）。
        self.mark_unsettled(st);
        (self.warn)("WARNING console 持有者事件監看已恢復（之後無事件時沿用上次掃描結果）");
    }

    /// Q5：保底掃描與快取對被監看路徑的結果不同 → 事件有漏，記 WARNING，並標為未穩定讓下一次查詢再掃一次確認
    /// （單次掃描可能剛好落在 fd 交接途中而看不到持有者）。
    fn check_backstop(&self, st: &mut State, held: &HashSet<String>) {
        let Some((cached, _)) = st.cache.as_ref() else {
            return;
        };
        // 依註冊順序列出、去重（同一路徑可能註冊多次）；不排序，免得為一行警告多帶一組排序實作。
        let mut changed: Vec<&str> = Vec::new();
        for reg in &st.regs {
            let path = reg.path.as_str();
            if cached.contains(path) != held.contains(path) && !changed.contains(&path) {
                changed.push(path);
            }
        }
        if changed.is_empty() {
            return;
        }
        st.stats.backstop_mismatches += 1;
        (self.warn)(&format!(
            "WARNING console 持有者保底掃描與事件結果不一致（可能漏了開關事件）：{}",
            changed.join(",")
        ));
        self.mark_unsettled(st);
    }
}

/// wd 的使用中註冊數加一（同一 inode 重複監看會回同一 wd）。
fn add_ref(wds: &mut Vec<(i32, usize)>, wd: i32) {
    match wds.iter_mut().find(|(w, _)| *w == wd) {
        Some((_, n)) => *n += 1,
        None => wds.push((wd, 1)),
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

    struct ScriptSource {
        fail_watch: Arc<AtomicBool>,
        rm_count: Arc<AtomicUsize>,
    }
    impl HeldEventSource for ScriptSource {
        fn add_watch(&mut self, _path: &str) -> Result<i32, String> {
            if self.fail_watch.load(Ordering::SeqCst) {
                Err("watch denied".into())
            } else {
                Ok(7)
            }
        }
        fn rm_watch(&mut self, _wd: i32) {
            self.rm_count.fetch_add(1, Ordering::SeqCst);
        }
        fn drain(&mut self, _out: &mut Vec<HeldEvent>) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn unsupported_fallback_shared_wd_refcount_and_recovery_failures_work() {
        // 1) open_source = None → Unsupported 退回與 describe 文案 + WatchGuard Debug。
        let warns: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let w_out = Arc::clone(&warns);
        let gate_u = ScanGate::new(
            None,
            Box::new(|| 1_000),
            Box::new(move |m| w_out.lock().unwrap().push(m.to_string())),
        );
        let g = gate_u.watch("/dev/pts/10");
        assert!(format!("{g:?}").contains("WatchGuard"));
        assert_eq!(gate_u.fallback_reason(), Some(FallbackReason::Unsupported));
        assert!(warns.lock().unwrap().iter().any(|m| m.contains("此平台沒有檔案事件監看")));
        drop(g);

        // 2) 共用同一 wd 的雙重 watch：先 drop 一個時不呼 rm_watch，兩個都 drop 才呼一次。
        let rm_count = Arc::new(AtomicUsize::new(0));
        let rm_c = Arc::clone(&rm_count);
        let gate_shared = ScanGate::new(
            Some(Box::new(move || Ok(Box::new(ScriptSource { fail_watch: Arc::new(AtomicBool::new(false)), rm_count: Arc::clone(&rm_c) })))),
            Box::new(|| 1_000),
            Box::new(|_| {}),
        );
        let g1 = gate_shared.watch("/dev/pts/1");
        let g2 = gate_shared.watch("/dev/pts/1");
        drop(g1);
        assert_eq!(rm_count.load(Ordering::SeqCst), 0);
        drop(g2);
        assert_eq!(rm_count.load(Ordering::SeqCst), 1);

        // 3) watch 時 add_watch 失敗 → 進入 WatchFailed 退回；try_recover 依序經歷 InitFailed、WatchFailed、最後恢復。
        let now = Arc::new(AtomicU64::new(10));
        let now_c = Arc::clone(&now);
        let open_step = Arc::new(AtomicUsize::new(0));
        let open_c = Arc::clone(&open_step);
        let fail_watch_flag = Arc::new(AtomicBool::new(true));
        let fail_watch_c = Arc::clone(&fail_watch_flag);
        let rm2 = Arc::new(AtomicUsize::new(0));
        let gate_rec = ScanGate::new(
            Some(Box::new(move || {
                let s = open_c.fetch_add(1, Ordering::SeqCst);
                match s {
                    0 => Err("init fail 1".into()),
                    1 => Err("init fail 2".into()),
                    _ => Ok(Box::new(ScriptSource {
                        fail_watch: Arc::clone(&fail_watch_c),
                        rm_count: Arc::clone(&rm2),
                    })),
                }
            })),
            Box::new(move || now_c.load(Ordering::SeqCst)),
            Box::new(|_| {}),
        );
        let _w = gate_rec.watch("/dev/pts/2");
        assert!(matches!(gate_rec.fallback_reason(), Some(FallbackReason::InitFailed(_))));
        assert_eq!(open_step.load(Ordering::SeqCst), 1);
        // 到期後 retry 仍 InitFailed，且退回狀態下 held_with 回傳掃描結果。
        now.fetch_add(RETRY_NS + 1, Ordering::SeqCst);
        let held1 = gate_rec.held_with(&|| Some(HashSet::from(["/dev/pts/2".to_string()])));
        assert_eq!(held1, Some(HashSet::from(["/dev/pts/2".to_string()])));
        assert_eq!(open_step.load(Ordering::SeqCst), 2);
        assert!(matches!(gate_rec.fallback_reason(), Some(FallbackReason::InitFailed(_))));
        // 下一次 retry：open 成功但 add_watch 失敗 → WatchFailed。
        now.fetch_add(RETRY_NS + 1, Ordering::SeqCst);
        let held2 = gate_rec.held_with(&|| Some(HashSet::new()));
        assert_eq!(held2, Some(HashSet::new()));
        assert_eq!(open_step.load(Ordering::SeqCst), 3);
        assert!(matches!(gate_rec.fallback_reason(), Some(FallbackReason::WatchFailed(_))));
        // 解除 watch 失敗後再次 retry：沿用已開啟的 source 重掛監看並退出 fallback。
        fail_watch_flag.store(false, Ordering::SeqCst);
        now.fetch_add(RETRY_NS + 1, Ordering::SeqCst);
        let held3 = gate_rec.held_with(&|| Some(HashSet::new()));
        assert_eq!(held3, Some(HashSet::new()));
        assert_eq!(gate_rec.fallback_reason(), None, "恢復成功後應退出 fallback");
        assert_eq!(gate_rec.stats().recoveries, 1);
        // watch 階段 add_watch 失敗直接進入 WatchFailed。
        let gate_wf = ScanGate::new(
            Some(Box::new(|| Ok(Box::new(ScriptSource { fail_watch: Arc::new(AtomicBool::new(true)), rm_count: Arc::new(AtomicUsize::new(0)) })))),
            Box::new(|| 100),
            Box::new(|_| {}),
        );
        let _w2 = gate_wf.watch("/dev/pts/3");
        assert!(matches!(gate_wf.fallback_reason(), Some(FallbackReason::WatchFailed(_))));
    }
}
