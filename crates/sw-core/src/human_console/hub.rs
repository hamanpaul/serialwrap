//! 每 session 一條不阻塞的 ConsoleHub thread（P6 Task 9；07 D-05、D-12、D-17、D-18）。
//!
//! RX fan-out、Telnet 協商、peer 掃描、跨 `conn_epoch` 保留 console；平台差異只在 `sw-pal` 的
//! `ConsoleTransportFactory`／`ConsoleMux`。hub 對 mailbox 一律 `try_send`（滿載進有界 `pending` 並暫停讀取）；
//! actor 對 hub 只 `try_send` 或寫 `critical` 旁路，雙方都不阻塞。

use std::collections::hash_map::RandomState;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::BuildHasher;
use std::num::NonZeroU64;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{bounded, Receiver, Sender, TryRecvError, TrySendError};
use sw_pal::console_mux::{ConsoleMux, MuxEntry, MuxEvent, MuxId};
use sw_pal::console_pty::{ConsoleListener, ConsoleTransportFactory, KeepAlive};
use sw_pal::traits::{Clock, IoWaker, ReadOutcome, PalErrorKind};
use sw_pal::{ConsoleKind, Platform, PtyPair};
use sw_proto::constants::telnet::TELNET_GREETING;
use sw_proto::constants::{
    CONSOLE_CONTROL_MAX_BYTES, CONSOLE_HUB_CTRL_QUEUE, CONSOLE_HUB_LOOP_QUOTA,
    CONSOLE_HUB_PENDING_EVENTS, CONSOLE_HUB_RX_QUEUE, CONSOLE_OUT_RING_BYTES, HUMAN_PEER_GRACE_S,
    STALE_CONSOLE_GRACE_S, TELNET_CONSOLES_PER_SESSION,
};

use crate::human_console::out_ring::{OutItem, OutRing, PushOutcome};
use crate::human_console::{ConsoleScanSnapshot, ConsoleTransportKind, ScanSource};
use crate::mailbox::{ControlEvent, DataEvent};
use crate::telnet_console::{escape_iac, TelnetFilter};
use crate::Mono;

/// hub→mailbox control lane 送端。
pub use crate::mailbox::ControlSender;
/// hub→mailbox data lane 送端（`ConsoleInputBytes`／`ConsoleDisconnected` 同一條 FIFO，07 D-17(3)）。
pub use crate::mailbox::DataSender;

/// `ConsoleIo` 每次讀取的上限（`SERIAL_READ_CHUNK`）。
const SERIAL_READ_CHUNK: usize = 8192;
/// `HubStatus.warnings` 保留筆數。
const HUB_WARNINGS_MAX: usize = 256;
/// X14：處理 RX 後的尾端合併視窗；空閒時不安排此期限。
const RX_WINDOW: Duration = Duration::from_millis(50);
/// `mux.wait` 錯誤後的退避（`uart_io.py:1386-1390`，parity-amendments #37）。
const MUX_ERROR_BACKOFF: Duration = Duration::from_millis(20);

/// actor→hub 控制命令（bounded `CONSOLE_HUB_CTRL_QUEUE`）。
pub enum HubCmd {
    AdoptPty {
        client_id: String,
        client_lifetime: u64,
        label: String,
        pair: PtyPair,
        /// close-all 世代快照（送出端以 `close_generation()` 取值）；早於 close-all 排入的收養不得越過它。
        close_generation: u64,
    },
    /// TcpTelnet：bridge 起來時。
    StartListener,
    /// SC-40：在所屬 hub 安裝 listener。
    BindListener { bind: Box<dyn FnOnce() -> Option<Box<dyn ConsoleListener>> + Send> },
    /// bridge 停止時（ephemeral port，UIO-12.8-c）。
    StopListener,
    Out {
        client_id: String,
        item: OutItem,
    },
    /// 測試用：hub 在下一輪頂端（取 `input_epoch` 快照之後、`mux.wait` 之前）停住直到 gate 釋放。
    #[cfg(feature = "test-fakes")]
    TestStall(Arc<StallGate>),
    /// 測試用：本輪已查 critical、尚未讀 RX 時停住。
    #[cfg(feature = "test-fakes")]
    TestBeforeRx(Arc<StallGate>),
    /// 測試用：在佇列消費中交握，固定並發入列的順序。
    #[cfg(feature = "test-fakes")]
    TestRun(Box<dyn FnOnce() + Send>),
}

/// 測試用：`HubCmd::TestStall` 的閘門。
#[cfg(feature = "test-fakes")]
#[derive(Default)]
pub struct StallGate {
    pub released: Mutex<bool>,
    pub cond: std::sync::Condvar,
    /// hub 已進入停住狀態。
    pub entered: AtomicBool,
}

#[cfg(feature = "test-fakes")]
impl StallGate {
    fn wait(self: &Arc<Self>) {
        self.entered.store(true, Ordering::Release);
        let mut released = self.released.lock().unwrap_or_else(|e| e.into_inner());
        // T3：測試刻意停住 hub；放行之前不計入靜止（放行即改旗標，旗標成立即算忙）。
        let watched = Arc::clone(self);
        let _settle = sw_pal::fakes::settle::park(
            sw_pal::fakes::settle::ParkSpec::new("hub 測試暫停").stall().pending(move || {
                watched.released.try_lock().map_or(true, |released| *released)
            }),
        );
        while !*released {
            released = self.cond.wait(released).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// com0com 開啟要求（07 D-12）：不經控制佇列，佇列滿時也不會遺失。
pub struct SerialOpen {
    pub port: String,
    /// 所屬 bridge 的 serial 關閉世代；DUT 移除前提出的要求不得重新取得 handle。
    pub serial_generation: u64,
    /// close-all 世代快照；release 之前提出的要求不得越過 close-all。
    pub close_generation: u64,
    /// 提出當下已成功入列的 RX 序號：只顯示之後的 RX。
    rx_before: u64,
}

/// 控制佇列滿時改由 critical 交付的 PTY 收養。還在這裡就被關閉的，由關閉端直接移除，不需要世代或標記。
pub struct OverflowAdopt {
    client_id: String,
    client_lifetime: u64,
    pair: PtyPair,
    rx_before: u64,
}

/// channel 滿時的關閉旁路（07 D-17(4)）；不得遺失的開啟要求與收養也由此交付。
#[derive(Default)]
pub struct HubCritical {
    /// 目前應開的 com0com 埠，只留最新一筆（重複要求沿用原來的，見 `HubHandle::open_serial`）。
    pub open_serial: Option<SerialOpen>,
    /// ≤ console 數（關閉時移除）。
    pub adopt: Vec<OverflowAdopt>,
    pub stop_serial: bool,
    pub serial_generation: u64,
    /// ≤ console 數。
    pub close: Vec<String>,
    pub close_all: bool,
    /// issue 329（BC-39 L1）：待處理的 close-all 要保留的 client（`None`＝全部關閉）。多筆請求合併：任一筆不保留即全部
    /// 關閉，都帶保留清單時取交集。
    pub close_all_keep: Option<Vec<String>>,
    /// 自上次取出以來的 close_all 請求數（hub 累加為已處理的 close 世代）。
    pub close_all_requests: u64,
    /// 單調遞增的已提出 close-all 世代；不隨 pending 請求取出而歸零。
    pub close_generation: u64,
    pub shutdown: bool,
    /// issue 329（BC-39 L3）：待處理的輸入屏障（token 單調遞增，只需最新者）。
    pub input_barrier: Option<u64>,
    /// hub 不再讀取這裡的要求；與取走最後一個輸入屏障在同一次持鎖內設定。
    pub finished: bool,
}

impl HubCritical {
    /// 還有尚未套用的關閉要求。
    fn closing(&self) -> bool {
        self.stop_serial || self.close_all || self.shutdown || !self.close.is_empty()
    }
}

/// RX 入列、控制界線與視窗關閉共用鎖，避免 reader 在關窗交界漏喚醒。
#[derive(Default)]
struct RxOrder { produced: u64, batching: bool }

/// hub 對外可讀的狀態。
pub struct HubStatus {
    /// X11：未知 holder 或 grace 內保守地立即喚醒。
    rx_immediate: AtomicBool,
    /// critical 內有待處理的開啟要求或收養；只在持有 critical 鎖時改寫，hub 處理每筆命令與 RX 之前先看它。
    handoff: AtomicBool,
    rx_order: Mutex<RxOrder>,
    /// C9：目前 reader 可能保留低速 RX 的視窗；取 RX 界線之前要先發布。
    held_rx: Mutex<Weak<crate::uart_bridge::RxShared>>,
    /// 本 hub 結束後在原地接手的 hub 的入口（[`HubStatus::succeed`]）；reader 仍拿著本 hub 的入口時由此轉送。
    successor: Mutex<Option<HubTap>>,
    #[cfg(feature = "test-fakes")]
    pub c6_rx_batches: AtomicU64,
    /// X17：單輪實際處理的 RX 塊數上限。
    #[cfg(feature = "test-fakes")]
    pub c6_max_rx_batch: AtomicU64,
    /// C6：正式 reader 向 hub 發出的喚醒次數。
    #[cfg(feature = "test-fakes")]
    pub c6_rx_wakes: AtomicU64,
    /// 測試用：hub 選過的最短等待（ns）；用來核對關窗時沒有把已入列的尾塊排到下一個 200 ms。
    #[cfg(feature = "test-fakes")]
    pub c6_min_wait_ns: AtomicU64,
    /// 不經控制佇列或 mux wake，停在到期關窗判定之前。
    #[cfg(feature = "test-fakes")]
    pub c6_rx_wait_gate: Mutex<Option<Arc<StallGate>>>,
    /// SC-29：沒有開成時也保留原因，公開清單不必依賴 console 已登記。
    pub serial_console: Mutex<Option<SerialConsoleStatus>>,
    pub endpoint: Mutex<Option<String>>,
    pub listener_up: AtomicBool,
    pub rx_dropped_chunks: AtomicU64,
    pub out_dropped: AtomicU64,
    /// reader 端：rx channel 目前是否已滿（每次由未滿轉滿寫一筆 WARNING，D-18）。
    pub rx_full: AtomicBool,
    /// hub 迴圈輪數（測試與診斷）。
    pub loops: AtomicU64,
    /// 測試用：累計交給 hub 的 com0com 開啟要求。
    #[cfg(feature = "test-fakes")]
    pub open_com0com_enqueued: AtomicU64,
    /// 測試用：目前「收養前已關閉」標記數（issue 354）。
    #[cfg(feature = "test-fakes")]
    pub closed_markers: std::sync::atomic::AtomicUsize,
    /// 測試用：已成功送入 session data lane 的 TCP／console human input bytes。
    #[cfg(feature = "test-fakes")]
    pub console_input_bytes_enqueued: AtomicU64,
    /// 測試用：actor 已提交至 human TX pump 的工作數。
    #[cfg(feature = "test-fakes")]
    pub human_tx_pump_submitted: AtomicU64,
    /// 測試用：human TX pump 已收到 TxWriter 結果的工作數。
    #[cfg(feature = "test-fakes")]
    pub human_tx_pump_completed: AtomicU64,
    /// 測試用：actor 已產生的 human TX 效果數（包含 pump 拒收時直接回報的工作）。
    #[cfg(feature = "test-fakes")]
    pub human_tx_effects_issued: AtomicU64,
    /// 測試用：pump 尚未送出完成回報的在途工作數。
    #[cfg(feature = "test-fakes")]
    pub human_tx_pump_in_flight: AtomicU64,
    /// 測試用：pump 已交給 writer、尚未收到 TxReport 的 human TX 數。
    #[cfg(feature = "test-fakes")]
    pub human_tx_writer_in_flight: AtomicU64,
    /// hub 的 `pending` 長度（測試與診斷）。
    pub pending: AtomicU64,
    /// 最近的 WARNING（上限 `HUB_WARNINGS_MAX`，同時寫 stderr）。
    pub warnings: Mutex<VecDeque<String>>,
    /// 各 console 出向 ring 的 Display bytes（每輪更新，診斷用）。
    pub ring_display: Mutex<HashMap<String, usize>>,
    /// `test-fakes`：各 console ring 累計丟棄的 Display bytes。
    #[cfg(feature = "test-fakes")]
    pub ring_dropped: Mutex<HashMap<String, u64>>,
    /// WARNING 模板用的 COM（`spawn_hub` 設定）。
    pub com: OnceLock<String>,
    /// hub thread 已結束。
    pub exited: AtomicBool,
    /// 測試用：下一個 console 輸入處理 panic（#89）。
    #[cfg(feature = "test-fakes")]
    pub panic_next_input: AtomicBool,
}

impl Default for HubStatus {
    fn default() -> Self {
        HubStatus::new()
    }
}

impl HubStatus {
    // 排序鎖的中毒處理由各條 RX／控制路徑共用，避免在執行檔重複展開。
    #[inline(never)]
    fn lock_rx_order(&self) -> MutexGuard<'_, RxOrder> {
        self.rx_order.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 跨輪界線共用一次取鎖與釋鎖；與 reader 的成功入列保持同一排序。
    #[cold]
    #[inline(never)]
    fn rx_boundary(&self) -> u64 {
        // C9：界線之前到達、仍保留在 reader 端的 RX 先入列，歸屬與逐段發布相同。
        let held = self.held_rx.lock().unwrap_or_else(|e| e.into_inner()).upgrade();
        if let Some(rx) = held {
            rx.flush_held_rx();
        }
        self.lock_rx_order().produced
    }

    pub(crate) fn set_held_rx(&self, rx: Weak<crate::uart_bridge::RxShared>) {
        *self.held_rx.lock().unwrap_or_else(|e| e.into_inner()) = rx;
    }

    /// 有 console 正在看（或還不能確定沒有）：RX 必須逐段立即送出。
    pub(crate) fn rx_immediate(&self) -> bool {
        self.rx_immediate.load(Ordering::Acquire)
    }

    /// `next` 在原地接手（同一塊板、bridge 不重開）：之後送不進本 hub 的 RX 改送 `next`。須在 `next` 對外可見之前呼叫，
    /// `next` 的第一個 RX 界線才會涵蓋 reader 仍保留的內容。
    pub(crate) fn succeed(&self, next: HubTap) {
        next.status.set_held_rx(self.held_rx.lock().unwrap_or_else(|e| e.into_inner()).clone());
        *self.successor.lock().unwrap_or_else(|e| e.into_inner()) = Some(next);
        // 本 hub 不再更新旗標；reader 之後逐段立即送出。
        self.rx_immediate.store(true, Ordering::Release);
    }

    #[cold]
    #[inline(never)]
    fn successor(&self) -> Option<HubTap> {
        self.successor.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(HubTap::share)
    }

    /// 標記 critical 內有待處理的交付，回傳當下的 RX 界線。旗標與界線在同一次排序鎖內決定：hub 取到界線之後的 RX 時必定
    /// 看得到旗標。呼叫端持有 critical 鎖（鎖序固定為 critical → rx_order）。
    ///
    /// 這裡不用像 `rx_boundary` 那樣先發布保留的 RX（C9）：呼叫端是執行 effect 的 session actor，收養與開埠都來自非 RX
    /// 事件；actor 處理這類事件之前已由 `settle_held_rx` 收回合併許可並取回保留的 RX，到下次等待事件才再給許可。
    #[cold]
    #[inline(never)]
    fn mark_handoff(&self) -> u64 {
        let order = self.lock_rx_order();
        self.handoff.store(true, Ordering::Release);
        order.produced
    }

    pub fn new() -> HubStatus {
        HubStatus {
            rx_immediate: AtomicBool::new(true),
            handoff: AtomicBool::new(false),
            rx_order: Mutex::new(RxOrder::default()),
            held_rx: Mutex::new(Weak::new()),
            successor: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            c6_rx_batches: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            c6_max_rx_batch: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            c6_rx_wakes: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            c6_min_wait_ns: AtomicU64::new(u64::MAX),
            #[cfg(feature = "test-fakes")]
            c6_rx_wait_gate: Mutex::new(None),
            serial_console: Mutex::new(None),
            endpoint: Mutex::new(None),
            listener_up: AtomicBool::new(false),
            rx_dropped_chunks: AtomicU64::new(0),
            out_dropped: AtomicU64::new(0),
            rx_full: AtomicBool::new(false),
            loops: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            open_com0com_enqueued: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            closed_markers: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "test-fakes")]
            console_input_bytes_enqueued: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            human_tx_pump_submitted: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            human_tx_pump_completed: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            human_tx_effects_issued: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            human_tx_pump_in_flight: AtomicU64::new(0),
            #[cfg(feature = "test-fakes")]
            human_tx_writer_in_flight: AtomicU64::new(0),
            pending: AtomicU64::new(0),
            warnings: Mutex::new(VecDeque::new()),
            ring_display: Mutex::new(HashMap::new()),
            #[cfg(feature = "test-fakes")]
            ring_dropped: Mutex::new(HashMap::new()),
            com: OnceLock::new(),
            exited: AtomicBool::new(false),
            #[cfg(feature = "test-fakes")]
            panic_next_input: AtomicBool::new(false),
        }
    }

    /// POSIX：primary 的 vtty 路徑存在；TcpTelnet：`listener_up`（06 §7.7）。
    pub fn vtty_alive(
        &self,
        primary_vtty: Option<&str>,
        fs_exists: &dyn Fn(&str) -> bool,
        kind: ConsoleKind,
    ) -> bool {
        match kind {
            ConsoleKind::Pty => primary_vtty.is_some_and(fs_exists),
            ConsoleKind::TcpTelnet => self.listener_up.load(Ordering::Acquire),
        }
    }

    fn com(&self) -> &str {
        self.com.get().map(String::as_str).unwrap_or("")
    }

    /// 記錄並輸出一筆 WARNING。
    pub fn warn(&self, line: String) {
        crate::daemon_log::line(crate::daemon_log::Level::Warning, &line);
        let mut w = self.warnings.lock().unwrap_or_else(|e| e.into_inner());
        if w.len() >= HUB_WARNINGS_MAX {
            w.pop_front();
        }
        w.push_back(line);
    }
}

/// 控制入列時記下已成功入列的 RX 界線；與 RX 共用短臨界區，不等待 hub。
struct QueuedCmd { cmd: HubCmd, rx_before: u64 }
#[derive(Clone)]
pub struct HubCmdSender {
    tx: Sender<QueuedCmd>,
    status: Arc<HubStatus>,
}
impl HubCmdSender {
    pub fn try_send(&self, cmd: HubCmd) -> Result<(), TrySendError<HubCmd>> {
        let rx_before = self.status.lock_rx_order();
        self.tx.try_send(QueuedCmd { cmd, rx_before: rx_before.produced }).map_err(|e| match e {
            TrySendError::Full(q) => TrySendError::Full(q.cmd),
            TrySendError::Disconnected(q) => TrySendError::Disconnected(q.cmd),
        })
    }
    /// 開埠工作（不是 actor）與測試用的阻塞入口；只有佇列滿載才每 1 ms 重試，期間不持排序鎖，讓 hub 能繼續排空。
    /// hub 已結束時立即回錯誤。
    pub fn send(&self, mut cmd: HubCmd) -> Result<(), crossbeam_channel::SendError<HubCmd>> {
        loop {
            match self.try_send(cmd) {
                Ok(()) => return Ok(()),
                Err(TrySendError::Disconnected(cmd)) => return Err(crossbeam_channel::SendError(cmd)),
                Err(TrySendError::Full(pending)) => cmd = pending,
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    pub fn is_empty(&self) -> bool { self.tx.is_empty() }
    #[cfg(feature = "test-fakes")]
    pub fn len(&self) -> usize { self.tx.len() }
    /// 單元測試：不啟動 hub 執行緒，直接觀察送進控制佇列的命令。
    #[cfg(all(test, feature = "test-fakes"))]
    pub(crate) fn observed(capacity: usize, status: Arc<HubStatus>) -> (Self, HubCmdObserver) {
        let (tx, rx) = bounded(capacity);
        (Self { tx, status }, HubCmdObserver(rx))
    }
}
#[cfg(all(test, feature = "test-fakes"))]
pub(crate) struct HubCmdObserver(Receiver<QueuedCmd>);
#[cfg(all(test, feature = "test-fakes"))]
impl HubCmdObserver {
    pub(crate) fn recv_timeout(&self, wait: Duration) -> Result<HubCmd, crossbeam_channel::RecvTimeoutError> {
        self.0.recv_timeout(wait).map(|queued| queued.cmd)
    }
    pub(crate) fn try_recv(&self) -> Result<HubCmd, crossbeam_channel::TryRecvError> {
        self.0.try_recv().map(|queued| queued.cmd)
    }
}

#[derive(Clone, Debug)]
pub struct SerialConsoleStatus {
    pub port: String,
    pub connected: bool,
    pub error: Option<String>,
}

struct SerialRetry {
    port: String,
    generation: u64,
    /// 只顯示此序號之後的 RX；重開時早已越過，從尚未處理的 RX 接著顯示。
    rx_after: u64,
    last_client_id: Option<String>,
    next: Option<Mono>,
    failures: u32,
    last_error: Option<String>,
    ever_opened: bool,
}

/// actor 持有的 hub 句柄；所有方法永不阻塞。
pub struct HubHandle {
    /// bounded(`CONSOLE_HUB_CTRL_QUEUE`)。
    pub cmd: HubCmdSender,
    /// bounded(`CONSOLE_HUB_RX_QUEUE`)。
    pub rx: Sender<Arc<[u8]>>,
    pub critical: Arc<Mutex<HubCritical>>,
    pub waker: Arc<dyn IoWaker>,
    pub status: Arc<HubStatus>,
    /// = `CoreDeps.input_epoch_pub`。
    pub input_epoch: Arc<AtomicU64>,
    /// hub thread（`shutdown` 後可 join）。
    pub join: Mutex<Option<JoinHandle<()>>>,
    /// P12：hub 關閉全部資源並離開後，送端卸除；可供多個等待者觀察。
    pub closed: Receiver<()>,
}

impl HubHandle {
    fn critical(&self, f: impl FnOnce(&mut HubCritical)) {
        f(&mut self.critical.lock().unwrap_or_else(|e| e.into_inner()));
        self.waker.wake();
    }

    /// hub 是否已結束（或正因 panic 收尾）；之後交給它的 console 沒有人讀寫。
    pub fn has_ended(&self) -> bool {
        self.status.exited.load(Ordering::Acquire) || self.closed.try_recv() == Err(TryRecvError::Disconnected)
    }

    /// 要求開啟 com0com console；寫 critical＋wake，永不阻塞。只留最新一筆，但與待處理的那筆同埠、同世代時保留原來的：
    /// 換成新的 RX 界線會讓兩筆之間的 RX 不顯示。回 false＝hub 已結束。
    pub fn open_serial(&self, port: &str) -> bool {
        if self.has_ended() {
            return false;
        }
        #[cfg(feature = "test-fakes")]
        self.status.open_com0com_enqueued.fetch_add(1, Ordering::AcqRel);
        self.critical(|c| {
            let (serial_generation, close_generation) = (c.serial_generation, c.close_generation);
            let repeated = c.open_serial.as_ref().is_some_and(|open| {
                open.port == port && open.serial_generation == serial_generation && open.close_generation == close_generation
            });
            if !repeated {
                let rx_before = self.status.mark_handoff();
                c.open_serial = Some(SerialOpen { port: port.to_string(), serial_generation, close_generation, rx_before });
            }
        });
        true
    }

    /// 把 PTY console 交給 hub，永不阻塞；控制佇列滿時改由 critical 交付。回 false＝hub 已結束。
    pub fn adopt_pty(&self, client_id: String, client_lifetime: u64, label: String, pair: PtyPair) -> bool {
        let cmd = HubCmd::AdoptPty { client_id, client_lifetime, label, pair, close_generation: self.close_generation() };
        match self.cmd.try_send(cmd) {
            Ok(()) => self.waker.wake(),
            Err(TrySendError::Full(HubCmd::AdoptPty { client_id, client_lifetime, pair, .. })) => self.critical(|c| {
                let rx_before = self.status.mark_handoff();
                c.adopt.push(OverflowAdopt { client_id, client_lifetime, pair, rx_before });
            }),
            Err(_) => return false,
        }
        // 入列之後才確認：hub 先標記結束再清空佇列，所以此時仍未結束者，這筆收養一定會被處理或回報斷線。
        !self.has_ended()
    }

    /// 寫 critical＋wake，永不阻塞。
    pub fn close(&self, cid: &str) {
        // 尚未交給 hub 的 PTY 在此移除，於鎖外關閉。
        let mut _unadopted = None;
        self.critical(|c| {
            if let Some(at) = c.adopt.iter().position(|a| a.client_id == cid) {
                _unadopted = Some(c.adopt.remove(at));
            } else if !c.close.iter().any(|x| x == cid) {
                c.close.push(cid.to_string());
            }
        });
    }
    pub fn close_all(&self) {
        let mut _unadopted = Vec::new();
        self.critical(|c| {
            _unadopted = std::mem::take(&mut c.adopt);
            c.close_all = true;
            c.close_all_keep = None;
            c.close_all_requests += 1;
            c.close_generation += 1;
        });
    }

    /// DUT 移除時撤銷 serial console 的持有與重開；不影響同 session 的 PTY／TCP console。
    pub fn stop_serial(&self) {
        self.critical(|c| {
            c.stop_serial = true;
            c.serial_generation += 1;
        });
    }

    pub fn serial_generation(&self) -> u64 {
        self.critical.lock().unwrap_or_else(|e| e.into_inner()).serial_generation
    }

    /// issue 329（BC-39 L1、L2）：關閉 `keep` 以外的全部 console，close 世代照 [`Self::close_all`] 遞增；寫 critical＋wake，
    /// 永不阻塞（不等 hub 處理，UART 的釋放不受 console 影響）。
    pub fn close_all_except(&self, keep: &[String]) {
        let mut _unadopted = Vec::new();
        self.critical(|c| {
            let (kept, dropped) = std::mem::take(&mut c.adopt).into_iter().partition(|a| keep.contains(&a.client_id));
            c.adopt = kept;
            _unadopted = dropped;
            c.close_all_keep = match (c.close_all, c.close_all_keep.take()) {
                // 已有不保留的 close-all 待處理：照舊全部關閉。
                (true, None) => None,
                (true, Some(pending)) => Some(pending.into_iter().filter(|cid| keep.contains(cid)).collect()),
                (false, _) => Some(keep.to_vec()),
            };
            c.close_all = true;
            c.close_all_requests += 1;
            c.close_generation += 1;
        });
    }

    /// 讀取下一個 hub 命令應綁定的 close-all 世代。
    pub fn close_generation(&self) -> u64 {
        self.critical
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .close_generation
    }
    pub fn shutdown(&self) {
        self.critical(|c| c.shutdown = true);
    }

    /// issue 329（BC-39 L3）：請 hub 讀完各 console 當下可讀的輸入後，在 data lane 送 `ConsoleInputBarrier{token}`。
    /// 寫 critical＋wake，永不阻塞。回 true＝hub 一定會送出屏障；false＝hub 已離開，它送出的事件都已在 data lane，
    /// 由呼叫端自己送回。
    #[must_use]
    pub fn input_barrier(&self, token: u64) -> bool {
        let mut accepted = false;
        self.critical(|c| {
            accepted = !c.finished;
            if accepted {
                c.input_barrier = Some(c.input_barrier.map_or(token, |t| t.max(token)));
            }
        });
        accepted
    }

    /// reader 用的 tap（clone `rx`／`waker`／`status`）。
    pub fn tap(&self) -> HubTap {
        HubTap {
            rx: self.rx.clone(),
            waker: Arc::clone(&self.waker),
            status: Arc::clone(&self.status),
        }
    }

    /// actor 的 `ConsoleOut`：`try_send`，滿載只丟棄並計數（D-17(4)）。
    pub fn out(&self, client_id: String, item: OutItem) {
        match self.cmd.try_send(HubCmd::Out { client_id, item }) {
            Ok(()) => self.waker.wake(),
            Err(_) => {
                self.status.out_dropped.fetch_add(1, Ordering::AcqRel);
            }
        }
    }
}

/// reader 對 hub 的 RX 入口（增補 #21）：WAL 之後 `try_send`，滿載只計數＋WARNING，永不阻塞。
pub struct HubTap {
    pub rx: Sender<Arc<[u8]>>,
    pub waker: Arc<dyn IoWaker>,
    pub status: Arc<HubStatus>,
}

/// [`HubTap::vacant`] 用：沒有 hub 可喚醒。
struct NoHubWaker;

impl IoWaker for NoHubWaker {
    fn wake(&self) {}
}

impl HubTap {
    /// 還沒有 hub 時的入口：什麼都送不進去，直到重建的 hub 以 [`HubStatus::succeed`] 接手 `status`。
    pub(crate) fn vacant(status: Arc<HubStatus>) -> HubTap {
        HubTap { rx: bounded(0).0, waker: Arc::new(NoHubWaker), status }
    }

    /// 同一個 hub 的另一個入口（C9：合併發布與 reader 共用 hub）。
    pub(crate) fn share(&self) -> HubTap {
        HubTap { rx: self.rx.clone(), waker: self.waker.clone(), status: self.status.clone() }
    }

    /// 回 true＝已送進 hub。
    // 共用 reader 與 actor 的入口，避免各自內嵌整份合併與滿載判定。
    #[inline(never)]
    pub fn push(&self, bytes: &[u8], warning_sink: &dyn Fn(&str)) -> bool {
        // 成功入列與界線發布不可被控制訊息穿插；失敗不消耗序號。
        let mut order = self.status.lock_rx_order();
        let sent = self.rx.try_send(Arc::from(bytes));
        let wake = if sent.is_ok() {
            order.produced += 1;
            let wake = self.status.rx_immediate.load(Ordering::Acquire) || !order.batching
                || self.rx.len() == CONSOLE_HUB_LOOP_QUOTA;
            order.batching = true;
            wake
        } else { false };
        drop(order);
        match sent {
            Ok(()) => {
                self.status.rx_full.store(false, Ordering::Release);
                // 佇列接近 quota 時提早喚醒，避免全速 RX 因合併而額外溢位。
                if wake {
                    #[cfg(feature = "test-fakes")]
                    self.status.c6_rx_wakes.fetch_add(1, Ordering::Relaxed);
                    self.waker.wake();
                }
                true
            }
            Err(TrySendError::Full(_)) => {
                let dropped = self.status.rx_dropped_chunks.fetch_add(1, Ordering::AcqRel) + 1;
                if !self.status.rx_full.swap(true, Ordering::AcqRel) {
                    let line = format!(
                        "console fan-out 佇列已滿，丟棄顯示資料（com={} dropped={dropped}）",
                        self.status.com()
                    );
                    warning_sink(&line);
                }
                false
            }
            // hub 已結束或還沒建成：改送原地接手的 hub（沒有就丟棄，內容仍在 WAL）。
            Err(TrySendError::Disconnected(bytes)) => {
                self.status.successor().is_some_and(|next| next.push(&bytes, warning_sink))
            }
        }
    }
}

/// thread 名 `serialwrap-console-<COM>`。
pub fn spawn_hub(
    com: String,
    platform: &Platform,
    control: ControlSender,
    data: DataSender,
    clock: Arc<dyn Clock>,
    input_epoch: Arc<AtomicU64>,
) -> HubHandle {
    spawn_hub_with(
        com,
        Arc::clone(&platform.console),
        control,
        data,
        clock,
        input_epoch,
    )
    .expect("ConsoleMux 建立失敗")
}

/// 同 `spawn_hub`，直接取 console 工廠建立 PAL mux；建立失敗時將錯誤回傳給呼叫端。
pub fn spawn_hub_with(
    com: String,
    factory: Arc<dyn sw_pal::console_pty::ConsoleTransportFactory>,
    control: ControlSender,
    data: DataSender,
    clock: Arc<dyn Clock>,
    input_epoch: Arc<AtomicU64>,
) -> sw_pal::traits::PalResult<HubHandle> {
    spawn_hub_with_generation(com, factory, control, data, clock, input_epoch, 0)
}

/// 新 hub 沿用 actor 的既有 close-all 計數，僅用於拒絕在途的舊連線登記事件；RX 通道完全獨立。
pub(crate) fn spawn_hub_with_generation(
    com: String,
    factory: Arc<dyn ConsoleTransportFactory>,
    control: ControlSender,
    data: DataSender,
    clock: Arc<dyn Clock>,
    input_epoch: Arc<AtomicU64>,
    close_generation: u64,
) -> sw_pal::traits::PalResult<HubHandle> {
    let mux = factory.new_mux()?;
    let waker = mux.waker();
    let (closed_tx, closed) = bounded::<()>(0);
    let (cmd_tx, cmd_rx) = bounded::<QueuedCmd>(CONSOLE_HUB_CTRL_QUEUE);
    let (rx_tx, rx_rx) = bounded::<Arc<[u8]>>(CONSOLE_HUB_RX_QUEUE);
    let critical = Arc::new(Mutex::new(HubCritical { close_generation, ..HubCritical::default() }));
    let status = Arc::new(HubStatus::new());
    let _ = status.com.set(com.clone());
    let now = clock.mono_ns();
    let mut hub = Hub {
        com: com.clone(),
        factory,
        mux,
        clock,
        control,
        data,
        cmd_rx,
        rx_rx,
        critical: Arc::clone(&critical),
        status: Arc::clone(&status),
        input_epoch: Arc::clone(&input_epoch),
        clients: BTreeMap::new(),
        by_cid: HashMap::new(),
        closed_before_adopt: VecDeque::new(),
        active_serial_consoles: HashMap::new(),
        serial_retry: None,
        listener: None,
        parked_listener: None,
        next_id: 1,
        pending: VecDeque::new(),
        pending_full_warned: false,
        next_scan: None,
        next_holder_check: now,
        rx_deadline: None,
        deferred_cmd: None,
        continue_rx: false,
        rx_holders: None,
        rx_consumed: 0,
        stream_lifetime: 1 << 40,
        close_gen: close_generation,
        keep_unadopted: HashMap::new(),
        id_seq: 0,
        id_hash: RandomState::new(),
        #[cfg(feature = "test-fakes")]
        stall_next: None,
        #[cfg(feature = "test-fakes")]
        stall_before_rx: None,
        #[cfg(feature = "test-fakes")]
        settle_waker: Arc::clone(&waker),
    };
    // 測試決定性（二）：hub 是靜止判定的單位；在交出端登記，執行緒啟動之前即算忙。
    #[cfg(feature = "test-fakes")]
    let settle_unit = hub
        .clock
        .settle_tracker()
        .map(|tracker| tracker.unit(format!("hub {com}")));
    let join = std::thread::Builder::new()
        .name(format!("serialwrap-console-{com}"))
        .spawn(move || {
            #[cfg(feature = "test-fakes")]
            let _settle_bound = settle_unit.as_ref().map(sw_pal::fakes::settle::Unit::bind);
            if catch_unwind(AssertUnwindSafe(|| hub.run())).is_err() {
                let _ = catch_unwind(AssertUnwindSafe(|| hub.abandon()));
            }
            let _ = catch_unwind(AssertUnwindSafe(|| hub.finish()));
            drop(hub);
            drop(closed_tx);
        })
        .map_err(|error| sw_pal::traits::PalError::plain(sw_pal::traits::PalErrorKind::Io, &format!("建立 ConsoleHub thread：{error}")))?;
    Ok(HubHandle {
        cmd: HubCmdSender { tx: cmd_tx, status: Arc::clone(&status) },
        rx: rx_tx,
        critical,
        waker,
        status,
        input_epoch,
        join: Mutex::new(Some(join)),
        closed,
    })
}

fn secs_ns(s: f64) -> u64 {
    (s.max(0.0) * 1_000_000_000.0) as u64
}

struct HubClient {
    /// 只接收此成功入列序號之後的 RX；跨輪仍保留 accept／清空時的歸屬。
    rx_after: u64,
    cid: String,
    lifetime: u64,
    kind: ConsoleTransportKind,
    ring: OutRing,
    telnet: Option<TelnetFilter>,
    attached_at: Mono,
    pty_path: Option<String>,
    _keepalive: Option<KeepAlive>,
}

enum Pending {
    Data(DataEvent),
    Control(ControlEvent),
}

struct Hub {
    com: String,
    factory: Arc<dyn ConsoleTransportFactory>,
    mux: Box<dyn ConsoleMux>,
    clock: Arc<dyn Clock>,
    control: ControlSender,
    data: DataSender,
    cmd_rx: Receiver<QueuedCmd>,
    rx_rx: Receiver<Arc<[u8]>>,
    critical: Arc<Mutex<HubCritical>>,
    status: Arc<HubStatus>,
    input_epoch: Arc<AtomicU64>,
    clients: BTreeMap<MuxId, HubClient>,
    by_cid: HashMap<String, MuxId>,
    /// 「收養前已關閉」標記（issue 354）：critical close 的 client id 不在 `by_cid`（PTY 尚未收養）時記入，
    /// 之後同 id 的 `AdoptPty` 命中即丟棄並移除。容量固定為 `CONSOLE_HUB_CTRL_QUEUE`：在途的 `AdoptPty`
    /// 不會超過控制佇列容量，故最舊標記對應的收養必已處理完；滿時淘汰最舊一筆。
    closed_before_adopt: VecDeque<String>,
    /// 實際已加入 mux 的 com0com console；close_all/remove_client 時同步移除。
    active_serial_consoles: HashMap<MuxId, String>,
    /// 每 session 最多一個設定；跟 hub 一起退休，絕不交給另一塊板的新 hub。
    serial_retry: Option<SerialRetry>,
    listener: Option<MuxId>,
    /// 達 Telnet 上限時暫停 accept：listener 自 mux 移出暫存於此（SC-31(d)）。
    parked_listener: Option<Box<dyn ConsoleListener>>,
    next_id: MuxId,
    pending: VecDeque<Pending>,
    pending_full_warned: bool,
    next_scan: Option<Mono>,
    next_holder_check: Mono,
    // 視窗期限至少為 50 ms；非零表示讓無期限狀態不另占一個 Mono 欄位。
    rx_deadline: Option<NonZeroU64>,
    deferred_cmd: Option<QueuedCmd>,
    continue_rx: bool,
    rx_holders: Option<HashSet<String>>,
    rx_consumed: u64,
    stream_lifetime: u64,
    /// 已處理的 close-all 次數（`ConsoleConnected.close_gen`；sol 補審 High #2）。
    close_gen: u64,
    /// issue 329（BC-39 L1）：保留的 close-all 處理當下尚未收養（`AdoptPty` 仍在控制佇列）的 client 與該次 close 世代。
    /// 世代仍相同（之後沒有新的 close-all）時，該 client 的收養不受世代核對阻擋；收養後或下一次 close-all 時移除。
    /// 筆數 ≤ 保留的 console 數。
    keep_unadopted: HashMap<String, u64>,
    id_seq: u64,
    id_hash: RandomState,
    #[cfg(feature = "test-fakes")]
    stall_next: Option<Arc<StallGate>>,
    #[cfg(feature = "test-fakes")]
    stall_before_rx: Option<Arc<StallGate>>,
    /// 測試決定性（二）：觀察者「戳」停放中的 hub（假時鐘已越過 peer scan 期限時）。
    #[cfg(feature = "test-fakes")]
    settle_waker: Arc<dyn IoWaker>,
}

impl Hub {
    fn warn(&self, line: String) {
        self.status.warn(line);
    }

    fn run(&mut self) {
        loop {
            // (a) D-17(5)：每輪 wait 之前取一次 input_epoch 快照。
            let epoch_snapshot = self.input_epoch.load(Ordering::Acquire);
            #[cfg(feature = "test-fakes")]
            if let Some(gate) = self.stall_next.take() {
                gate.wait();
            }
            // (b)
            let now = self.clock.mono_ns();
            let to_rx = self.rx_wait(now);
            let to_scan = Duration::from_nanos(self.next_deadline().saturating_sub(now));
            let idle = if self.pending.is_empty() {
                // 已登記的 mux、佇列與停止事件負責喚醒；peer scan／RX 尾端有自己的期限。
                Duration::MAX
            } else {
                Duration::from_millis(10)
            };
            // D-17(1)：pending 已滿時暫停讀取，背壓留在 OS；不呼叫 level-triggered 的 `mux.wait`（fd 仍可讀時會立即
            // 返回而空轉），改以 10 ms 逾時重試，期間照常處理 critical、cmd、rx 與 pending flush。
            if self.pending.len() >= CONSOLE_HUB_PENDING_EVENTS {
                // 測試決定性（二）：10 ms 重試睡眠也是停放點（喚醒條件同 mux 等待）。
                #[cfg(feature = "test-fakes")]
                let settle_park = sw_pal::fakes::settle::park(self.settle_spec("hub pending 滿載重試"));
                std::thread::sleep(to_scan.min(to_rx).min(Duration::from_millis(10)));
                #[cfg(feature = "test-fakes")]
                drop(settle_park);
                if self.process_critical() {
                    break;
                }
                self.process_queues();
                self.retry_serial();
                self.maybe_scan();
                self.flush_pending();
                self.flush_rings();
                self.publish();
                self.status.loops.fetch_add(1, Ordering::AcqRel);
                continue;
            }
            // 測試決定性（二）：mux 等待點（替身）會停放；另附 hub 自己的喚醒條件：cmd／rx 佇列非空、假時鐘到 peer scan。
            #[cfg(feature = "test-fakes")]
            let settle_hint = sw_pal::fakes::settle::hint(self.settle_spec("hub 附加條件"));
            // close-all 後已無目的地時沿用等待步調，不為剩餘 RX 連續空轉。
            let timeout = if self.deferred_cmd.is_some() || !self.cmd_rx.is_empty() || self.continue_rx {
                Duration::ZERO
            } else { to_scan.min(idle).min(to_rx) };
            #[cfg(feature = "test-fakes")]
            self.status.c6_min_wait_ns.fetch_min(timeout.as_nanos() as u64, Ordering::AcqRel);
            let waited = self.mux.wait(timeout);
            #[cfg(feature = "test-fakes")]
            drop(settle_hint);
            let events = match waited {
                Ok(events) => events,
                Err(_) => {
                    if self.take_critical_shutdown() {
                        break;
                    }
                    std::thread::sleep(MUX_ERROR_BACKOFF);
                    self.status.loops.fetch_add(1, Ordering::AcqRel);
                    continue;
                }
            };
            // (c) critical 旁路
            if self.process_critical() {
                break;
            }
            // (d) 依控制入列的 RX 界線處理兩條有界佇列。
            self.process_queues();
            // (e) mux 事件
            for ev in events {
                self.process_mux_event(ev, epoch_snapshot);
            }
            // peer scan（以注入的 Clock 計算到期）
            self.retry_serial();
            self.maybe_scan();
            // (f) pending FIFO
            self.flush_pending();
            // (g) 出向 ring
            self.flush_rings();
            self.publish();
            self.status.loops.fetch_add(1, Ordering::AcqRel);
        }
        self.close_everything(false);
        if let Some(id) = self.listener.take() {
            let _ = self.mux.remove(id);
        }
        self.status.listener_up.store(false, Ordering::Release);
        self.pending.clear();
        self.status.exited.store(true, Ordering::Release);
    }

    /// 執行緒離開前的最後一步：送完還沒送出的事件，並回答還沒回答的輸入屏障（hub 在收到要求之後、回答之前結束）。
    /// actor 沒收到屏障會一直丟棄 console 的輸入。shutdown 時只試送一次，不等空位：actor 可能正在等本執行緒結束。
    fn finish(&mut self) {
        loop {
            {
                let mut critical = self.critical.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(token) = critical.input_barrier.take() {
                    // console 都已關閉，沒有未讀的輸入。
                    self.pending.push_back(Pending::Data(DataEvent::ConsoleInputBarrier { token, dropped: Vec::new() }));
                } else if self.pending.is_empty() || critical.shutdown {
                    critical.finished = true;
                    return;
                }
            }
            self.flush_pending();
            if !self.pending.is_empty() {
                std::thread::sleep(MUX_ERROR_BACKOFF);
            }
        }
    }

    /// `run` 因未攔截的 panic 結束：console 隨之全部關閉。逐一通知 session（與對端斷線相同），操作權與 lease 才不會留在
    /// 已關閉的 console 上；已交出、尚未收養的 PTY 也算在內。
    fn abandon(&mut self) {
        self.warn(format!("ConsoleHub 因 panic 結束，console 全部關閉（com={}）；下次 console-attach 重建", self.com));
        self.close_everything(true);
        if let Some(id) = self.listener.take() {
            let _ = self.mux.remove(id);
        }
        self.parked_listener = None;
        self.status.listener_up.store(false, Ordering::Release);
        self.flush_pending();
        // 標記結束之後隨時可能重建：先關閉 RX 佇列，之後的 RX 才會改送新的 hub；控制佇列則在標記之後才清空（見
        // [`HubHandle::adopt_pty`]）。
        self.rx_rx = bounded(0).1;
        self.status.exited.store(true, Ordering::Release);
        let overflow = std::mem::take(&mut self.critical.lock().unwrap_or_else(|e| e.into_inner()).adopt);
        let queued = self.deferred_cmd.take().into_iter().chain(self.cmd_rx.try_iter());
        let unadopted: Vec<_> = queued
            .filter_map(|queued| match queued.cmd {
                HubCmd::AdoptPty { client_id, client_lifetime, .. } => Some((client_id, client_lifetime)),
                _ => None,
            })
            .chain(overflow.into_iter().map(|adopt| (adopt.client_id, adopt.client_lifetime)))
            .collect();
        for (client_id, client_lifetime) in unadopted {
            self.pending.push_back(Pending::Data(DataEvent::ConsoleDisconnected { client_id, client_lifetime }));
        }
    }

    /// 關窗與 reader 入列共用 rx_order：先入列者由到期輪處理，後入列者自己喚醒。
    #[inline(never)]
    fn rx_wait(&mut self, now: Mono) -> Duration {
        if self.rx_deadline.is_some_and(|at| now >= at.get()) {
            #[cfg(feature = "test-fakes")]
            {
                let gate = self.status.c6_rx_wait_gate.lock().unwrap().take();
                if let Some(gate) = gate { gate.wait(); }
            }
            let mut order = self.status.lock_rx_order();
            if self.rx_rx.is_empty() {
                self.rx_deadline = None;
                order.batching = false;
            }
        }
        self.rx_deadline.map_or(Duration::MAX, |at| Duration::from_nanos(at.get().saturating_sub(now)))
    }

    // 兩種等待分支共用排空流程，避免 release daemon 重複展開整段配額處理。
    #[inline(never)]
    fn process_queues(&mut self) {
        self.serve_handoffs();
        let before = self.rx_consumed;
        let mut rx_left = CONSOLE_HUB_LOOP_QUOTA;
        for _ in 0..CONSOLE_HUB_LOOP_QUOTA {
            let Some(queued) = self.deferred_cmd.take().or_else(|| self.cmd_rx.try_recv().ok()) else { break; };
            // 前後共用配額；界線未到時保留隊首控制，先讓可寫 ring 排空。
            while self.rx_consumed < queued.rx_before && rx_left > 0 {
                let Ok(chunk) = self.rx_rx.try_recv() else { break; };
                self.consume_rx(&chunk);
                rx_left -= 1;
            }
            if self.rx_consumed < queued.rx_before {
                self.deferred_cmd = Some(queued);
                break;
            }
            self.process_cmd(queued.cmd);
        }
        #[cfg(feature = "test-fakes")]
        if let Some(gate) = self.stall_before_rx.take() {
            gate.entered.store(true, Ordering::Release);
            let watched = gate.clone();
            let _settle = sw_pal::fakes::settle::park(
                sw_pal::fakes::settle::ParkSpec::new("hub 已查 critical、未取 RX").stall()
                    .pending(move || watched.released.try_lock().map_or(true, |v| *v)),
            );
            let mut released = gate.released.lock().unwrap();
            while !*released { released = gate.cond.wait(released).unwrap(); }
        }
        while rx_left > 0 && self.deferred_cmd.is_none() {
            let next = {
                let _order = self.status.lock_rx_order();
                if !self.cmd_rx.is_empty() { break; }
                self.rx_rx.try_recv()
            };
            match next {
                Ok(chunk) => { self.consume_rx(&chunk); rx_left -= 1; }
                Err(_) => break,
            }
        }
        self.continue_rx = rx_left == 0 && !self.rx_rx.is_empty() && !self.clients.is_empty();
        if self.rx_consumed != before {
            self.rx_deadline = NonZeroU64::new(self.clock.mono_ns().saturating_add(RX_WINDOW.as_nanos() as u64));
            #[cfg(feature = "test-fakes")]
            {
                self.status.c6_rx_batches.fetch_add(1, Ordering::Relaxed);
                self.status.c6_max_rx_batch.fetch_max(self.rx_consumed - before, Ordering::Relaxed);
            }
        }
    }

    fn consume_rx(&mut self, chunk: &[u8]) {
        // 要求之後才到的 RX 必須等 console 開好才 fan-out。
        self.serve_handoffs();
        self.refresh_rx_holders(self.clock.mono_ns());
        self.rx_consumed += 1;
        self.fanout(chunk);
    }

    fn refresh_rx_holders(&mut self, now: Mono) {
        if self.clients.is_empty() {
            // 沒有目的地時直接合併，不建立臨時 holder 集合。
            self.status.rx_immediate.store(false, Ordering::Release);
            return;
        }
        if now >= self.next_holder_check {
            self.rx_holders = self.factory.rx_held_slave_paths();
            self.next_holder_check = now.saturating_add(RX_WINDOW.as_nanos() as u64);
        }
        let immediate = self.rx_holders.as_ref().is_none_or(|held| {
            self.clients.values().any(|c| c.kind != ConsoleTransportKind::Pty
                || now.saturating_sub(c.attached_at) < secs_ns(STALE_CONSOLE_GRACE_S)
                || c.pty_path.as_ref().is_none_or(|p| held.contains(p)))
        });
        self.status.rx_immediate.store(immediate, Ordering::Release);
    }

    fn take_critical_shutdown(&self) -> bool {
        self.critical
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .shutdown
    }

    /// 回 true＝shutdown。
    /// 測試決定性（二）：hub 停放時的喚醒條件——cmd／rx 佇列非空、pending 隊首可送出（目標 channel 有空位）、
    /// 有 critical 請求、假時鐘到 peer scan；觀察者以 waker 戳醒。
    #[cfg(feature = "test-fakes")]
    fn settle_spec(&self, what: &'static str) -> sw_pal::fakes::settle::ParkSpec {
        let (cmd, rx) = (self.cmd_rx.clone(), self.rx_rx.clone());
        let (data, control) = (self.data.clone(), self.control.clone());
        let front = self.pending.front().map(|front| matches!(front, Pending::Data(_)));
        let critical = Arc::clone(&self.critical);
        let status = Arc::clone(&self.status);
        let waker = Arc::clone(&self.settle_waker);
        let continue_queues = self.deferred_cmd.is_some() || self.continue_rx;
        sw_pal::fakes::settle::ParkSpec::new(what)
            .wake_at(self.next_deadline().min(self.rx_deadline.map_or(u64::MAX, NonZeroU64::get)))
            .pending(move || {
                let flushable = match front {
                    Some(true) => !data.is_full(),
                    Some(false) => !control.is_full(),
                    None => false,
                };
                // critical 鎖被他人持有時保守視為待處理。
                let critical = critical.try_lock().map_or(true, |c| {
                    !c.close.is_empty()
                        || c.close_all
                        || c.stop_serial
                        || c.close_all_requests > 0
                        || c.shutdown
                        || c.input_barrier.is_some()
                        || c.open_serial.is_some()
                        || !c.adopt.is_empty()
                });
                continue_queues || !cmd.is_empty() || (!rx.is_empty() && (status.rx_immediate.load(Ordering::Acquire)
                    || rx.len() >= CONSOLE_HUB_LOOP_QUOTA)) || flushable || critical
            })
            .poke(move || waker.wake())
    }

    /// 處理 critical 交付的收養與 com0com 開啟要求；每筆都先套用已到達的關閉，再核對世代。
    #[inline]
    fn serve_handoffs(&mut self) {
        while self.status.handoff.load(Ordering::Acquire) {
            if self.process_critical() {
                return;
            }
            self.take_serial_open();
        }
    }

    #[cold]
    #[inline(never)]
    fn take_serial_open(&mut self) {
        let open = {
            let mut critical = self.critical.lock().unwrap_or_else(|e| e.into_inner());
            // 套用之後又來了關閉：先留著要求，下一圈套用後再取，否則這次開的埠會被要求提出之前的關閉帶走。
            if critical.closing() {
                return;
            }
            self.status.handoff.store(!critical.adopt.is_empty(), Ordering::Release);
            let (serial_generation, close_generation) = (critical.serial_generation, critical.close_generation);
            critical.open_serial.take().filter(|open| {
                open.serial_generation == serial_generation && open.close_generation == close_generation
            })
        };
        let Some(SerialOpen { port, serial_generation, rx_before, .. }) = open else { return; };
        self.status.rx_immediate.store(true, Ordering::Release);
        if self.active_serial_consoles.values().any(|active| active == &port) { return; }
        if self.serial_retry.as_ref().is_some_and(|r| r.port == port) { return; }
        self.close_serial();
        self.serial_retry = Some(SerialRetry { port, generation: serial_generation, rx_after: rx_before,
            next: Some(self.clock.mono_ns()), last_client_id: None, failures: 0, last_error: None, ever_opened: false });
        self.retry_serial();
    }

    fn process_critical(&mut self) -> bool {
        let taken = {
            let mut critical = self.critical.lock().unwrap_or_else(|e| e.into_inner());
            let adopt = std::mem::take(&mut critical.adopt);
            if self.status.handoff.load(Ordering::Acquire) {
                self.status.handoff.store(critical.open_serial.is_some(), Ordering::Release);
            }
            HubCritical {
                adopt,
                // 留在原處，由 `take_serial_open` 取用。
                open_serial: None,
                stop_serial: std::mem::replace(&mut critical.stop_serial, false),
                serial_generation: critical.serial_generation,
                close: std::mem::take(&mut critical.close),
                close_all: std::mem::replace(&mut critical.close_all, false),
                close_all_keep: critical.close_all_keep.take(),
                close_all_requests: std::mem::replace(&mut critical.close_all_requests, 0),
                close_generation: critical.close_generation,
                shutdown: critical.shutdown,
                // 留在原處，送出後才清除：途中結束（shutdown 或 panic）時由 `finish` 回答。
                input_barrier: critical.input_barrier,
                finished: false,
            }
        };
        if taken.shutdown {
            return true;
        }
        if taken.stop_serial {
            // 先取消重開再移除：板子拔除不是 console 的 I/O 失敗，不得記成失敗或排重試；仍要通知 actor 連線已結束。
            self.cancel_serial();
            let ids: Vec<_> = self.active_serial_consoles.keys().copied().collect();
            for id in ids { self.remove_client(id, true); }
        }
        if taken.close_all {
            match taken.close_all_keep.as_deref() {
                Some(keep) => self.close_everything_except(keep, taken.close_generation),
                None => {
                    self.keep_unadopted.clear();
                    self.close_everything(false);
                }
            }
        }
        self.close_gen = taken.close_generation;
        for cid in taken.close {
            if let Some(id) = self.by_cid.get(&cid).copied() {
                self.remove_client(id, false);
            } else if self.serial_retry.as_ref().is_some_and(|r| r.last_client_id.as_ref() == Some(&cid)) {
                // I/O 撤除後仍記住原 id，明確移除必須取消尚未到期的重開。
                self.close_serial();
            } else {
                if self.closed_before_adopt.len() >= CONSOLE_HUB_CTRL_QUEUE {
                    self.closed_before_adopt.pop_front();
                }
                self.closed_before_adopt.push_back(cid);
            }
        }
        for OverflowAdopt { client_id, client_lifetime, pair, rx_before } in taken.adopt {
            self.keep_unadopted.remove(&client_id);
            self.adopt_pty(client_id, client_lifetime, pair, rx_before);
        }
        #[cfg(feature = "test-fakes")]
        self.status
            .closed_markers
            .store(self.closed_before_adopt.len(), Ordering::Release);
        if let Some(token) = taken.input_barrier {
            let dropped = self.drain_input_for_barrier();
            // 屏障不受 pending 上限限制（每次收回一筆）：遺失會讓 core 一直丟棄輸入。
            self.pending
                .push_back(Pending::Data(DataEvent::ConsoleInputBarrier { token, dropped }));
            let mut critical = self.critical.lock().unwrap_or_else(|e| e.into_inner());
            // 期間換成更新的要求時留給下一輪。
            if critical.input_barrier == Some(token) {
                critical.input_barrier = None;
            }
        }
        false
    }

    /// issue 329（BC-39 L3）：讀完每個 PTY console 當下可讀的輸入（非阻塞，每個 client 至多 `BARRIER_DRAIN_READS` 次），
    /// 內容丟棄、只回報 bytes 數。這些是收回前打的字，不得在收回後送出；EOF／讀取錯誤照一般規則移除並通知。
    /// 次數上限只防止對端持續寫入時不返回：Linux 的 PTY 最多只能積約 12 KB（2026-12-26 實測 11,776 bytes），前兩次就讀完
    /// 收回前的全部輸入；之後讀到的都是收回之後才打的字。
    fn drain_input_for_barrier(&mut self) -> Vec<crate::mailbox::BarrierDrop> {
        const BARRIER_DRAIN_READS: usize = 64;
        let epoch = self.input_epoch.load(Ordering::Acquire);
        // 只讀 PTY（保留的 console 只有 PTY）；TCP 的 telnet 協商不在此截斷，其輸入由 core 的閘門照樣丟棄並記錄。
        let ids: Vec<MuxId> = self
            .clients
            .iter()
            .filter(|(_, c)| c.kind == ConsoleTransportKind::Pty)
            .map(|(id, _)| *id)
            .collect();
        let mut dropped = Vec::new();
        let mut buf = vec![0u8; SERIAL_READ_CHUNK];
        for id in ids {
            let mut bytes = 0usize;
            let mut gone = false;
            for _ in 0..BARRIER_DRAIN_READS {
                match self.mux.read(id, &mut buf) {
                    Ok(ReadOutcome::Data(n)) if n > 0 => bytes += n,
                    Ok(ReadOutcome::Data(_) | ReadOutcome::TimedOut | ReadOutcome::Woken) => break,
                    Ok(ReadOutcome::Eof) | Err(_) => {
                        gone = true;
                        break;
                    }
                }
            }
            if let Some(client) = self.clients.get(&id) {
                if bytes > 0 {
                    dropped.push(crate::mailbox::BarrierDrop {
                        client_id: client.cid.clone(),
                        client_lifetime: client.lifetime,
                        input_epoch: epoch,
                        bytes,
                    });
                }
            }
            if gone {
                self.remove_client(id, true);
            }
        }
        dropped
    }

    fn close_everything(&mut self, notify: bool) {
        let ids: Vec<MuxId> = self.clients.keys().copied().collect();
        for id in ids {
            self.remove_client(id, notify);
        }
        if !notify { self.cancel_serial(); }
    }

    /// issue 329（BC-39 L1）：保留 `keep` 的 console（fd、路徑、ring 不動），其餘照 [`Self::close_everything`] 關閉；`keep`
    /// 中尚未收養者記下 `generation`，讓已排入的收養越過這次 close-all。
    fn close_everything_except(&mut self, keep: &[String], generation: u64) {
        let ids: Vec<MuxId> = self
            .clients
            .iter()
            .filter(|(_, client)| !keep.contains(&client.cid))
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.remove_client(id, false);
        }
        if self.active_serial_consoles.is_empty() { self.cancel_serial(); }
        self.keep_unadopted.retain(|cid, _| keep.contains(cid));
        for cid in keep {
            if !self.by_cid.contains_key(cid) {
                self.keep_unadopted.insert(cid.clone(), generation);
            }
        }
    }

    fn alloc_id(&mut self) -> MuxId {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// `uuid.uuid4().hex[:12]` 等價的 12-hex client id。
    fn new_client_id(&mut self) -> String {
        self.id_seq += 1;
        loop {
            let v = self.id_hash.hash_one((self.id_seq, self.clock.mono_ns()));
            let cid = format!("{:012x}", v & 0xffff_ffff_ffff);
            if !self.by_cid.contains_key(&cid) {
                return cid;
            }
            self.id_seq += 1;
        }
    }

    fn insert_client(&mut self, id: MuxId, client: HubClient) {
        if self.clients.is_empty() {
            self.next_scan = Some(self.clock.mono_ns().saturating_add(secs_ns(HUMAN_PEER_GRACE_S)));
        }
        self.by_cid.insert(client.cid.clone(), id);
        self.clients.insert(id, client);
    }

    /// 移除並關閉 console；`notify` 時以 data lane 送 `ConsoleDisconnected`（與輸入同序）。
    fn remove_client(&mut self, id: MuxId, notify: bool) {
        let Some(client) = self.clients.remove(&id) else {
            return;
        };
        if self.clients.is_empty() { self.next_scan = None; }
        if let Some(port) = self.active_serial_consoles.remove(&id) {
            crate::daemon_log::line(crate::daemon_log::Level::Info,
                &format!("serial console 關閉（com={} port={port}）", self.com));
            if notify { self.serial_failed("console I/O 中斷或裝置消失".into(), false); }
            else { self.cancel_serial(); }
        }
        self.by_cid.remove(&client.cid);
        if let Some(MuxEntry::Io(io)) = self.mux.remove(id) {
            io.close();
        }
        if notify {
            self.pending
                .push_back(Pending::Data(DataEvent::ConsoleDisconnected {
                    client_id: client.cid.clone(),
                    client_lifetime: client.lifetime,
                }));
        }
        self.status
            .ring_display
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&client.cid);
        self.maybe_resume_accept();
    }

    fn tcp_count(&self) -> usize {
        self.clients
            .values()
            .filter(|c| c.kind == ConsoleTransportKind::TcpTelnet)
            .count()
    }

    /// 把 PTY 掛上 mux；只接收 `rx_after` 之後的 RX。
    fn adopt_pty(&mut self, client_id: String, client_lifetime: u64, pair: PtyPair, rx_after: u64) {
        self.status.rx_immediate.store(true, Ordering::Release);
        let id = self.alloc_id();
        let PtyPair {
            master,
            slave_keepalive,
            slave_path,
            ..
        } = pair;
        if let Err(e) = self.mux.add_io(id, master) {
            self.warn(format!(
                "console RX handler 例外（com={}），略過此塊、console 續行：{}",
                self.com, e.py_message
            ));
            return;
        }
        let now = self.clock.mono_ns();
        self.insert_client(
            id,
            HubClient {
                cid: client_id,
                lifetime: client_lifetime,
                kind: ConsoleTransportKind::Pty,
                ring: OutRing::new(CONSOLE_OUT_RING_BYTES),
                telnet: None,
                attached_at: now,
                rx_after,
                pty_path: Some(slave_path),
                _keepalive: Some(slave_keepalive),
            },
        );
    }

    fn process_cmd(&mut self, cmd: HubCmd) {
        // 先於之後才入列的命令（例如送給剛收養的 console 的輸出）。
        self.serve_handoffs();
        self.status.rx_immediate.store(true, Ordering::Release);
        // 測試決定性（二）步驟 1：延遲注入點（test-fakes）：取出一筆之後、處理之前。
        #[cfg(feature = "test-fakes")]
        sw_pal::fakes::settle::delay(sw_pal::fakes::settle::DelayPoint::Hub);
        match cmd {
            HubCmd::AdoptPty {
                client_id,
                client_lifetime,
                label: _,
                pair,
                close_generation,
            } => {
                // 先套用已到達的 critical（close／close-all），再核對世代與標記；丟棄＝drop 整個 PtyPair，靜默。
                if self.process_critical() {
                    return;
                }
                let requested_generation = self
                    .critical
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .close_generation;
                let kept = self.keep_unadopted.get(&client_id) == Some(&self.close_gen)
                    && self.close_gen == requested_generation;
                self.keep_unadopted.remove(&client_id);
                if !kept
                    && (close_generation != self.close_gen || close_generation != requested_generation)
                {
                    return;
                }
                if let Some(pos) = self.closed_before_adopt.iter().position(|c| c == &client_id) {
                    self.closed_before_adopt.remove(pos);
                    #[cfg(feature = "test-fakes")]
                    self.status
                        .closed_markers
                        .store(self.closed_before_adopt.len(), Ordering::Release);
                    return;
                }
                self.adopt_pty(client_id, client_lifetime, pair, 0);
            }
            HubCmd::StartListener => self.start_listener(),
            HubCmd::BindListener { bind } => {
                if let Some(listener) = bind() { self.install_listener(listener); }
            }
            HubCmd::StopListener => {
                if let Some(id) = self.listener.take() {
                    let _ = self.mux.remove(id);
                }
                self.parked_listener = None;
                self.status.listener_up.store(false, Ordering::Release);
                *self.status.endpoint.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            HubCmd::Out { client_id, item } => {
                let Some(id) = self.by_cid.get(&client_id).copied() else {
                    return;
                };
                let telnet = self.clients.get(&id).is_some_and(|c| c.telnet.is_some());
                let item = match item {
                    OutItem::Display {
                        bytes,
                        iac_escaped: false,
                    } if telnet => OutItem::Display {
                        bytes: escape_iac(&bytes).into_owned(),
                        iac_escaped: true,
                    },
                    other => other,
                };
                self.push_item(id, item);
            }
            #[cfg(feature = "test-fakes")]
            HubCmd::TestStall(gate) => self.stall_next = Some(gate),
            #[cfg(feature = "test-fakes")]
            HubCmd::TestBeforeRx(gate) => self.stall_before_rx = Some(gate),
            #[cfg(feature = "test-fakes")]
            HubCmd::TestRun(run) => run(),
        }
    }

    fn next_deadline(&self) -> Mono {
        self.serial_retry.as_ref().and_then(|r| r.next).into_iter().chain(self.next_scan).min().unwrap_or(Mono::MAX)
    }

    fn cancel_serial(&mut self) {
        self.serial_retry = None;
        if let Some(status) = self.status.serial_console.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            status.connected = false;
            status.error = Some("console 已主動關閉".into());
        }
    }

    fn close_serial(&mut self) {
        let ids: Vec<_> = self.active_serial_consoles.keys().copied().collect();
        for id in ids { self.remove_client(id, false); }
        self.cancel_serial();
    }

    fn serial_failed(&mut self, error: String, opening: bool) {
        let Some(retry) = self.serial_retry.as_mut() else { return; };
        retry.failures = retry.failures.saturating_add(1).min(6);
        let seconds = (1u64 << (retry.failures - 1)).min(30);
        retry.next = Some(self.clock.mono_ns().saturating_add(secs_ns(seconds as f64)));
        let port = retry.port.clone();
        let changed = retry.last_error.as_ref() != Some(&error);
        retry.last_error = Some(error.clone());
        *self.status.serial_console.lock().unwrap_or_else(|e| e.into_inner()) = Some(SerialConsoleStatus {
            port: port.clone(), connected: false, error: Some(error.clone()),
        });
        let phase = if opening { "開啟失敗" } else { "I/O 失敗" };
        if changed { self.warn(format!("serial console {phase}（com={} port={port}）：{error}", self.com)); }
    }

    fn retry_serial(&mut self) {
        if !self.serial_retry.as_ref().and_then(|r| r.next).is_some_and(|n| n <= self.clock.mono_ns()) { return; }
        // 重開與初次開啟都受 critical close-all 約束，不能在 release 後復活。
        if self.process_critical() { return; }
        let Some(retry) = self.serial_retry.as_ref() else { return; };
        let generation = retry.generation;
        if generation != self.critical.lock().unwrap_or_else(|e| e.into_inner()).serial_generation { return; }
        let (port, rx_after) = (retry.port.clone(), retry.rx_after);
        let reopening = retry.ever_opened;
        let io = match self.factory.open_com0com_console(&port) {
            Ok(io) => io,
            Err(error) => { self.serial_failed(error.py_message, true); return; }
        };
        // 開埠期間若已要求關閉，尚未加入 mux 的唯一 handle 直接釋放。
        if self.process_critical() || self.serial_retry.is_none()
            || generation != self.critical.lock().unwrap_or_else(|e| e.into_inner()).serial_generation {
            io.close(); return;
        }
        let id = self.alloc_id();
        if let Err(error) = self.mux.add_io(id, io) {
            self.serial_failed(error.py_message, true); return;
        }
        self.active_serial_consoles.insert(id, port.clone());
        let cid = self.new_client_id();
        self.stream_lifetime += 1;
        let lifetime = self.stream_lifetime;
        self.insert_client(id, HubClient { cid: cid.clone(), lifetime,
            kind: ConsoleTransportKind::Com0com, ring: OutRing::new(CONSOLE_OUT_RING_BYTES),
            rx_after,
            telnet: None, attached_at: self.clock.mono_ns(), pty_path: None, _keepalive: None });
        if let Some(retry) = self.serial_retry.as_mut() {
            retry.next = None; retry.failures = 0; retry.last_error = None; retry.ever_opened = true;
            retry.last_client_id = Some(cid.clone());
        }
        *self.status.serial_console.lock().unwrap_or_else(|e| e.into_inner()) = Some(SerialConsoleStatus {
            port: port.clone(), connected: true, error: None,
        });
        crate::daemon_log::line(crate::daemon_log::Level::Info,
            &format!("serial console {}（com={} port={port}）", if reopening { "重開" } else { "開啟" }, self.com));
        self.pending.push_back(Pending::Control(ControlEvent::ConsoleConnected {
            client_id: cid, client_lifetime: lifetime, label: format!("serial:{port}"),
            vtty: port, kind: ConsoleTransportKind::Com0com, close_gen: self.close_gen,
        }));
    }

    fn start_listener(&mut self) {
        if self.listener.is_some() {
            return;
        }
        match self.factory.bind_tcp_console() {
            Ok(listener) => self.install_listener(listener),
            Err(e) => self.warn(format!(
                "console listener 建立失敗（com={}）：{}",
                self.com, e.py_message
            )),
        }
    }

    fn install_listener(&mut self, listener: Box<dyn ConsoleListener>) {
        let endpoint = listener.endpoint();
        let id = self.alloc_id();
        if self.tcp_count() >= TELNET_CONSOLES_PER_SESSION {
            self.parked_listener = Some(listener);
        } else if let Err(e) = self.mux.add_listener(id, listener) {
            self.warn(format!(
                "console listener 建立失敗（com={}）：{}",
                self.com, e.py_message
            ));
            return;
        }
        self.listener = Some(id);
        *self
            .status
            .endpoint
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(endpoint);
        self.status.listener_up.store(true, Ordering::Release);
    }

    /// 達上限時把 listener 移出 mux（不再 Acceptable）並寫一筆 WARNING（D-18 pause_accept）。
    fn maybe_pause_accept(&mut self) {
        let Some(id) = self.listener else {
            return;
        };
        if self.parked_listener.is_some() || self.tcp_count() < TELNET_CONSOLES_PER_SESSION {
            return;
        }
        if let Some(MuxEntry::Listener(l)) = self.mux.remove(id) {
            self.parked_listener = Some(l);
            self.warn(format!(
                "console 數已達 32，暫停接受新的 Telnet 連線（com={}）",
                self.com
            ));
        }
    }

    fn maybe_resume_accept(&mut self) {
        let Some(id) = self.listener else {
            return;
        };
        if self.tcp_count() >= TELNET_CONSOLES_PER_SESSION {
            return;
        }
        if let Some(l) = self.parked_listener.take() {
            if self.mux.add_listener(id, l).is_err() {
                self.listener = None;
                self.status.listener_up.store(false, Ordering::Release);
            }
        }
    }

    fn accept(&mut self, listener_id: MuxId) {
        loop {
            if self.tcp_count() >= TELNET_CONSOLES_PER_SESSION {
                self.maybe_pause_accept();
                return;
            }
            let accepted = match self.mux.accept(listener_id) {
                Ok(Some(pair)) => pair,
                Ok(None) | Err(_) => return,
            };
            // C9：先停止合併再取 RX 界線，連上之後到達的資料立即送出。
            self.status.rx_immediate.store(true, Ordering::Release);
            let (io, peer) = accepted;
            let id = self.alloc_id();
            if self.mux.add_io(id, io).is_err() {
                continue;
            }
            let cid = self.new_client_id();
            self.stream_lifetime += 1;
            let lifetime = self.stream_lifetime;
            let now = self.clock.mono_ns();
            let mut ring = OutRing::new(CONSOLE_OUT_RING_BYTES);
            // #131：greeting 先於加入 fan-out 集合並立即嘗試寫出，避免與 RX bytes 交錯。
            ring.push(OutItem::Control(TELNET_GREETING.to_vec()));
            let mut client = HubClient {
                cid: cid.clone(),
                lifetime,
                kind: ConsoleTransportKind::TcpTelnet,
                ring,
                telnet: Some(TelnetFilter::new()),
                attached_at: now,
                rx_after: self.status.rx_boundary(),
                pty_path: None,
                _keepalive: None,
            };
            let _ = Self::write_ring(&mut *self.mux, id, &mut client.ring, client.kind == ConsoleTransportKind::Com0com);
            self.insert_client(id, client);
            let endpoint = self
                .status
                .endpoint
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
                .unwrap_or_else(|| peer.clone());
            self.pending
                .push_back(Pending::Control(ControlEvent::ConsoleConnected {
                    client_id: cid,
                    client_lifetime: lifetime,
                    label: peer,
                    vtty: endpoint,
                    kind: ConsoleTransportKind::TcpTelnet,
                    close_gen: self.close_gen,
                }));
        }
    }

    fn fanout(&mut self, chunk: &[u8]) {
        // 測試決定性（二）步驟 1：延遲注入點（test-fakes）：取出一筆之後、處理之前。
        #[cfg(feature = "test-fakes")]
        sw_pal::fakes::settle::delay(sw_pal::fakes::settle::DelayPoint::Hub);
        let ids: Vec<MuxId> = self.clients.keys().copied().collect();
        let mut escaped: Option<Vec<u8>> = None;
        for id in ids {
            let Some(client) = self.clients.get(&id) else { continue; };
            if self.rx_consumed <= client.rx_after { continue; }
            let telnet = client.telnet.is_some();
            let item = if telnet {
                let bytes = escaped
                    .get_or_insert_with(|| escape_iac(chunk).into_owned())
                    .clone();
                OutItem::Display {
                    bytes,
                    iac_escaped: true,
                }
            } else {
                OutItem::Display {
                    bytes: chunk.to_vec(),
                    iac_escaped: false,
                }
            };
            self.push_item(id, item);
        }
    }

    fn push_item(&mut self, id: MuxId, item: OutItem) {
        let Some(client) = self.clients.get_mut(&id) else {
            return;
        };
        let control = matches!(item, OutItem::Control(_));
        match client.ring.push(item) {
            PushOutcome::Queued => {}
            PushOutcome::DroppedOldest { bytes } => {
                let line = format!(
                    "console 出向佇列溢位，丟棄最舊顯示資料（com={} client_id={} dropped={bytes}）",
                    self.com, client.cid
                );
                self.status.warn(line);
            }
            PushOutcome::DroppedNewest { bytes } => {
                let line = format!(
                    "console 出向佇列溢位，丟棄最新顯示資料（com={} client_id={} dropped={bytes}）",
                    self.com, client.cid
                );
                self.status.warn(line);
            }
        }
        if control && client.ring.control_bytes() > CONSOLE_CONTROL_MAX_BYTES {
            // D-05／SC-31(c)：只送不讀的 client 讓協商回覆無限累積 → 關閉並走一般斷線流程。
            let line = format!(
                "console 協商回覆累積超過 65536 bytes，關閉該 console（com={} client_id={}）",
                self.com, client.cid
            );
            self.status.warn(line);
            self.remove_client(id, true);
        }
    }

    fn process_mux_event(&mut self, ev: MuxEvent, epoch_snapshot: u64) {
        // 測試決定性（二）步驟 1：延遲注入點（test-fakes）：取出一筆之後、處理之前。
        #[cfg(feature = "test-fakes")]
        sw_pal::fakes::settle::delay(sw_pal::fakes::settle::DelayPoint::Hub);
        match ev {
            MuxEvent::Woken => {}
            MuxEvent::Acceptable(id) if Some(id) == self.listener => self.accept(id),
            MuxEvent::Acceptable(_) => {}
            MuxEvent::Readable(id) => {
                if !self.clients.contains_key(&id) {
                    return;
                }
                if self.pending.len() >= CONSOLE_HUB_PENDING_EVENTS {
                    // 背壓留在 OS buffer（D-17(1)）。
                    return;
                }
                let outcome =
                    catch_unwind(AssertUnwindSafe(|| self.read_client(id, epoch_snapshot)));
                if outcome.is_err() {
                    self.warn(format!(
                        "console RX handler 例外（com={}），略過此塊、console 續行",
                        self.com
                    ));
                }
            }
            MuxEvent::Writable(id) => {
                if let Some(client) = self.clients.get_mut(&id) {
                    if Self::write_ring(&mut *self.mux, id, &mut client.ring, client.kind == ConsoleTransportKind::Com0com).is_err() {
                        self.remove_client(id, true);
                    }
                }
            }
            MuxEvent::Hangup(id) => self.remove_client(id, true),
        }
    }

    fn read_client(&mut self, id: MuxId, epoch_snapshot: u64) {
        let mut buf = vec![0u8; SERIAL_READ_CHUNK];
        let outcome = self.mux.read(id, &mut buf);
        match outcome {
            Ok(ReadOutcome::Data(n)) if n > 0 => {
                #[cfg(feature = "test-fakes")]
                if self.status.panic_next_input.swap(false, Ordering::AcqRel) {
                    panic!("測試注入的 console RX handler panic");
                }
                let data = &buf[..n];
                let Some(client) = self.clients.get_mut(&id) else {
                    return;
                };
                let (bytes, reply) = match client.telnet.as_mut() {
                    Some(filter) => {
                        let feed = filter.feed(data);
                        (feed.uart, feed.reply)
                    }
                    None => (data.to_vec(), Vec::new()),
                };
                let (cid, lifetime) = (client.cid.clone(), client.lifetime);
                if !reply.is_empty() {
                    self.push_item(id, OutItem::Control(reply));
                    if !self.clients.contains_key(&id) {
                        return; // Control 溢位已關閉
                    }
                }
                if !bytes.is_empty() {
                    self.pending
                        .push_back(Pending::Data(DataEvent::ConsoleInputBytes {
                            client_id: cid,
                            client_lifetime: lifetime,
                            input_epoch: epoch_snapshot,
                            bytes,
                        }));
                }
            }
            Ok(ReadOutcome::Data(_) | ReadOutcome::TimedOut | ReadOutcome::Woken) => {}
            Ok(ReadOutcome::Eof) | Err(_) => self.remove_client(id, true),
        }
    }

    fn maybe_scan(&mut self) {
        let now = self.clock.mono_ns();
        let Some(mut next) = self.next_scan else { return; };
        if now < next { return; }
        while next <= now { next = next.saturating_add(secs_ns(HUMAN_PEER_GRACE_S)); }
        self.next_scan = Some(next);
        // 合併期限撞上 scan 時，先給既有可寫端一次送出機會，避免尾段在 ring 中被清掉。
        self.flush_rings();
        let held: Option<HashSet<String>> = self.factory.held_slave_paths();
        let rx_before = self.status.rx_boundary();
        // D-05：無外部 holder 且已過 grace 的 PTY console 清空 Display（Control 保留）。
        if let Some(h) = held.as_ref() {
            for client in self.clients.values_mut() {
                if client.kind != ConsoleTransportKind::Pty {
                    continue;
                }
                let held_now = client.pty_path.as_ref().is_some_and(|p| h.contains(p));
                if !held_now
                    && now.saturating_sub(client.attached_at) >= secs_ns(STALE_CONSOLE_GRACE_S)
                {
                    // flush 後仍受阻的端點：清空範圍也涵蓋尚未 fan-out 的 RX。
                    // 可寫端已排空，不越過配額強制處理，下一輪仍有送出舊 RX 的機會。
                    if !client.ring.is_empty() {
                        client.rx_after = rx_before;
                        client.ring.clear_display();
                    }
                }
            }
        }
        let scan = Pending::Control(ControlEvent::ConsoleScan {
            scan: ConsoleScanSnapshot {
                held,
                taken_at: now,
            },
            source: ScanSource::Hub,
        });
        // D-18：pending 有界。尚未送出的 hub 掃描以新快照就地取代（只需最新者）；pending 已滿則略過本次。
        let queued = self.pending.iter().position(|p| {
            matches!(
                p,
                Pending::Control(ControlEvent::ConsoleScan {
                    source: ScanSource::Hub,
                    ..
                })
            )
        });
        match queued {
            Some(i) => self.pending[i] = scan,
            None if self.pending.len() < CONSOLE_HUB_PENDING_EVENTS => self.pending.push_back(scan),
            None => {}
        }
    }

    fn flush_pending(&mut self) {
        while let Some(front) = self.pending.pop_front() {
            let result = match front {
                Pending::Data(ev) => {
                    #[cfg(feature = "test-fakes")]
                    let console_input_bytes = match &ev {
                        DataEvent::ConsoleInputBytes { bytes, .. } => bytes.len() as u64,
                        _ => 0,
                    };
                    let result = self.data.try_send(ev).map_err(|e| match e {
                        TrySendError::Full(ev) => Some(Pending::Data(ev)),
                        TrySendError::Disconnected(_) => None,
                    });
                    #[cfg(feature = "test-fakes")]
                    if result.is_ok() && console_input_bytes > 0 {
                        self.status
                            .console_input_bytes_enqueued
                            .fetch_add(console_input_bytes, Ordering::AcqRel);
                    }
                    result
                }
                Pending::Control(ev) => self.control.try_send(ev).map_err(|e| match e {
                    TrySendError::Full(ev) => Some(Pending::Control(ev)),
                    TrySendError::Disconnected(_) => None,
                }),
            };
            match result {
                Ok(()) => {}
                Err(Some(back)) => {
                    self.pending.push_front(back);
                    break;
                }
                Err(None) => {}
            }
        }
        if self.pending.len() >= CONSOLE_HUB_PENDING_EVENTS {
            if !self.pending_full_warned {
                self.pending_full_warned = true;
                self.warn(format!(
                    "console 輸入暫停讀取：session mailbox 已滿（com={} pending={}）",
                    self.com,
                    self.pending.len()
                ));
            }
        } else if self.pending.is_empty() {
            self.pending_full_warned = false;
        }
        self.status
            .pending
            .store(self.pending.len() as u64, Ordering::Release);
    }

    /// 寫出 ring front；`Err` 表示 io 已失效。
    fn write_ring(mux: &mut dyn ConsoleMux, id: MuxId, ring: &mut OutRing, serial: bool) -> Result<(), ()> {
        while let Some(front) = ring.front() {
            match mux.try_write(id, front) {
                Ok(0) => break,
                Ok(n) => ring.consume(n),
                Err(error) if serial && error.kind == PalErrorKind::TimedOut => {
                    // 替身直接回傳完成逾時；原生 PAL 的 worker 在完成時做同樣分類。
                    let remaining = front.len();
                    ring.consume(remaining);
                    ring.clear_display();
                    break;
                }
                Err(_) => return Err(()),
            }
        }
        mux.set_write_interest(id, !ring.is_empty());
        Ok(())
    }

    fn flush_rings(&mut self) {
        let ids: Vec<MuxId> = self.clients.keys().copied().collect();
        for id in ids {
            let failed = match self.clients.get_mut(&id) {
                Some(client) if !client.ring.is_empty() => {
                    Self::write_ring(&mut *self.mux, id, &mut client.ring, client.kind == ConsoleTransportKind::Com0com).is_err()
                }
                _ => false,
            };
            if failed {
                self.remove_client(id, true);
            }
        }
    }

    fn publish(&self) {
        let mut m = self
            .status
            .ring_display
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "test-fakes")]
        let mut dropped = self
            .status
            .ring_dropped
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "test-fakes")]
        dropped.clear();
        for c in self.clients.values() {
            m.insert(c.cid.clone(), c.ring.display_bytes());
            #[cfg(feature = "test-fakes")]
            dropped.insert(c.cid.clone(), c.ring.dropped_total());
        }
    }
}
