//! issue 414 W5：分享端 supervisor。
//!
//! 狀態機只看下列介面，不直接碰行程、時間、網路或畫面；平台差異留在 `sw-pal`，原生接線在 [`native`]。
//! 啟動順序固定為 daemon 可用 → 本機固定 console → 閘道 → provider → 從公開入口回環驗證 → 公布連線碼。
//! 任何離開路徑都走同一個 `shutdown`：先撤權，再停 provider 與 console 轉接，最後才停 daemon 釋放 COM。
use crate::{Clock, Daemon, DaemonError};
use serde_json::Value;
use std::{
    net::SocketAddr,
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

pub mod native;
pub mod options;
pub mod record;
pub mod relay;
mod supervisor;
pub mod target;

pub use supervisor::run;

/// 可分辨的失敗；`message` 只放階段與處置，不含秘密。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub code: &'static str,
    pub message: String,
}
impl Failure {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}
pub const DAEMON_DOWN: &str = "SHARE_DAEMON_DOWN";
pub use sw_pal::share_device::EXCLUDED;
pub const PROVIDER_UNAVAILABLE: &str = "SHARE_PROVIDER_UNAVAILABLE";
pub const INTEGRITY_FAILED: &str = "SHARE_INTEGRITY_FAILED";
pub const PROBE_FAILED: &str = "SHARE_PROBE_FAILED";
pub const CLEANUP_PENDING: &str = "SHARE_CLEANUP_PENDING";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaemonState {
    /// 已啟動，尚未經私有 pipe 回報 endpoint。
    Starting,
    Up,
    /// 只由持有子程序 handle 的實作回報。
    Exited,
}
pub trait DaemonChild: Send + Sync {
    fn pid(&self) -> u32;
    fn state(&self) -> DaemonState;
    /// 只連這個子程序自己回報的 endpoint，不接受其他位址。
    fn connect(&self) -> Result<Box<dyn Daemon>, DaemonError>;
    /// 自上次詢問後，daemon 是否又回報 COM 被占用。
    fn busy(&self) -> bool;
    /// daemon 的輸出是否已全部讀完；讀取的執行緒可能比行程結束晚一步，之前的 `busy` 與 `reason` 還不是最後答案。
    fn settled(&self) -> bool;
    /// 退出原因；沒有可辨識的原因時由狀態機給一般說明。
    fn reason(&self) -> Option<Failure>;
    /// 有序停止，逾時才強制終止；`true` 表示已確認退出。
    fn stop(&self) -> bool;
}
/// 目前插在所選 COM 上的裝置，與分享開始時是否為同一個。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    Same,
    Missing,
    /// 不同裝置，或沒有可證明身分的序號；一律不沿用原有授權。
    Unproven,
    /// 裝置的身分讀不到，無從判斷；同樣不沿用授權，但這不是換了裝置。
    Unreadable,
    /// 序列埠清單讀不到，不知道裝置在不在。
    Unlisted,
}
pub trait Daemons {
    fn start(&mut self) -> Result<Arc<dyn DaemonChild>, Failure>;
    /// 首次啟動時，目前的裝置是否仍是使用者選定的那一個。與重建不同，這裡不要求有序號：
    /// 選定時就認不出身分的埠，仍認不出才算相同。只回 `Same`、`Unproven` 或 `Unreadable`。
    fn chosen(&mut self) -> Device;
    fn device(&mut self) -> Device;
}
/// 正在使用所選 COM 的程式；只有作業系統能證明它持有這個裝置時才會有。
pub use sw_pal::share_host::PortHolder as Holder;
/// 查詢誰占用了所選 COM。查詢可能永遠沒有答案，因此在別處進行，這裡的每個動作都立即返回。
pub trait Holders {
    /// `daemon` 是本次的隔離 daemon，它與 supervisor 自己都不算占用者。
    fn start(&mut self, daemon: u32);
    /// `None` 表示還沒有答案；空清單表示無法證明是誰。
    fn poll(&mut self) -> Option<Vec<Holder>>;
    /// 放棄查詢；沒有進行中的查詢時不做任何事。
    fn stop(&mut self);
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderState {
    Starting,
    Ready(String),
    Exited,
}
pub trait ProviderChild {
    fn state(&mut self) -> ProviderState;
    fn stop(&mut self) -> bool;
}
pub trait Providers {
    /// 在開啟 COM 之前核對執行檔；失敗時不得啟動任何行程。
    fn verify(&mut self) -> Result<(), Failure>;
    fn start(&mut self, origin: SocketAddr) -> Result<Box<dyn ProviderChild>, Failure>;
}
pub enum ProbeState {
    Pending,
    /// 內層握手完成前就失敗，一次性秘密尚未送出，可以重試。
    NotSent,
    /// 秘密可能已送達但沒有回覆，不可重送。
    Lost,
    Reply(Value),
}
/// 從 provider 的公開 hostname 連回自己的閘道。
pub trait Public {
    fn start(&mut self, host: &str, pin: &str, request: Value);
    fn poll(&mut self) -> ProbeState;
}
pub trait Timer: Clock {
    fn unix_seconds(&self) -> u64;
    /// 等候一段時間；收到停止要求時提早返回。
    fn wait(&self, d: Duration);
}
/// 使用者主動取得的內容；刻意不實作 Debug，連線碼只能交給畫面輸出。
pub struct Invitation {
    pub com: String,
    pub state: String,
    pub command: bool,
    pub console_url: String,
    pub code: String,
    pub expires_at: u64,
}
impl Drop for Invitation {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.code.zeroize();
    }
}
pub trait Screen {
    fn progress(&mut self, line: &str);
    fn invite(&mut self, invitation: &Invitation);
}

/// 停止要求；Ctrl+C 與 `share stop` 共用，只會增加不會撤回。
#[derive(Clone, Default)]
pub struct Stop(Arc<(Mutex<u32>, Condvar)>);
impl Stop {
    pub fn request(&self) {
        *self.0 .0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.0 .1.notify_all();
    }
    pub fn count(&self) -> u32 {
        *self.0 .0.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn requested(&self) -> bool {
        self.count() > 0
    }
    /// 等到逾時，或停止要求次數超過 `seen`。
    pub fn wait_beyond(&self, seen: u32, d: Duration) -> bool {
        let guard = self.0 .0.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = self.0 .1.wait_timeout_while(guard, d, |n| *n <= seen).unwrap_or_else(|e| e.into_inner());
        *guard > seen
    }
}

/// `share status` 可讀的快照；不放連線碼、hostname 或其他能力。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub phase: &'static str,
    /// 還在等使用者選擇時沒有。
    pub com: Option<String>,
    pub remote: bool,
    pub console_url: Option<String>,
    pub expires_at: Option<u64>,
}
#[derive(Clone, Default)]
pub struct Status(Arc<Mutex<Snapshot>>);
impl Status {
    pub fn get(&self) -> Snapshot {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    fn update(&self, change: impl FnOnce(&mut Snapshot)) {
        change(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()));
    }
}

pub struct Plan {
    pub com: String,
    /// 只看使用者是否明確給了 profile；不得由 READY 推導。
    pub commands: bool,
    pub profile: String,
}
pub struct Parts {
    pub daemons: Box<dyn Daemons>,
    pub holders: Box<dyn Holders>,
    pub providers: Box<dyn Providers>,
    pub public: Box<dyn Public>,
    pub timer: Arc<dyn Timer>,
    pub screen: Box<dyn Screen>,
    pub stop: Stop,
    pub status: Status,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// 尚未公布連線碼就取消。
    Cancelled,
    Stopped,
    /// 已達整場八小時上限。
    Expired,
}
