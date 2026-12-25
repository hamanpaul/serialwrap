//! 計畫 C1：console 持有者掃描的事件開關（規則 Q1～Q5）。
//!
//! **判定不變（Q1）**：誰持有 vtty 一律由原本的全機掃描（`held_fd_targets`）決定；事件只回答「上次掃描之後，有沒有人
//! 開過或關過被監看的 vtty」。沒有事件時沿用上次掃描結果（Q2）；有事件時事件取出當下掃一次，並在
//! [`SETTLE_DELAY_NS`] 之後的下一次查詢再掃一次，才算穩定（Q3）。事件不可靠（建立失敗、佇列溢位、監看被非預期移除、
//! 不支援的平台）時退回每次都掃（Q4）。即使沒有事件，距上次掃描超過 [`BACKSTOP_NS`] 也重掃一次；保底掃描與快取對被監看
//! 的路徑結果不同時記 WARNING（Q5）。
//!
//! 拉取式：只在呼叫端（hub 每 3 s、RPC 前）查詢時讀乾事件並決定要不要掃，不另開執行緒，全 daemon 共用一個開關。
//! 快取只對「被監看的路徑」保證與掃描相同；未監看的路徑（別的終端機、ttyUSB 等）可能過期——消費端只查自己建立的 vtty。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};

/// Q3：事件之後至少要有一次「開始時間不早於最後事件加上此延遲」的掃描，才視為穩定（涵蓋 IN_OPEN 先於 fd 出現在
/// `/proc`、關閉後 fd 稍晚才消失）。
pub const SETTLE_DELAY_NS: u64 = 100_000_000;
/// Q5：沒有事件時的保底掃描間隔（距上次掃描「超過」此值的下一次查詢才掃）。
pub const BACKSTOP_NS: u64 = 600_000_000_000;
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
    path: String,
    wd: Option<i32>,
}

struct Fallback {
    reason: FallbackReason,
    retry_at: u64,
}

struct State {
    source: Source,
    regs: BTreeMap<u64, Reg>,
    next_reg: u64,
    /// wd → 使用中的註冊數。
    wds: HashMap<i32, usize>,
    /// 最近一次成功掃描的結果與開始時間。
    cache: Option<(HashSet<String>, u64)>,
    /// 最近一次觀察到變動（事件、註冊、移除註冊、恢復）的時間；`None` 為已穩定。
    unsettled_since: Option<u64>,
    fallback: Option<Fallback>,
    stats: GateStats,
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
                regs: BTreeMap::new(),
                next_reg: 1,
                wds: HashMap::new(),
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

    /// 監看 `path`（vtty slave）的開啟與關閉。
    pub fn watch(self: &Arc<Self>, path: &str) -> WatchGuard {
        let _ = path;
        WatchGuard {
            gate: Arc::clone(self),
            id: 0,
        }
    }

    fn unwatch(&self, id: u64) {
        let _ = id;
    }

    /// 以開關決定是否呼叫 `scan`（原本的全機掃描）；回傳值與 `scan` 的型別相同。
    pub fn held_with(&self, scan: &dyn Fn() -> Option<HashSet<String>>) -> Option<HashSet<String>> {
        let mut st = self.lock();
        st.stats.scans += 1;
        scan()
    }
}
