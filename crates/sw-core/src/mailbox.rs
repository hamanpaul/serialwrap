//! P5-T11：Actor mailbox 事件與雙 lane 有界 `Mailbox`。
//!
//! 變體集依 plan 06 Task 11「Produces」凍結（T9 的 `ControlEvent::UartIoError` 形狀保留不變）。
//! 因部分 payload 含 `Sender`／`IoWorker` 等不可比較型別，`ControlEvent` 不再 derive `Clone`／`PartialEq`／`Eq`。
//! 控制事件依賴 RX watermark 時先暫存；獨立控制事件仍可越過暫存項目。

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crossbeam_channel::{bounded, Receiver, Sender};

use crate::lane::{box_bounded, box_unbounded, gated, BoxReceiver, BoxSender, GatedReceiver, GatedSender};
use sw_pal::traits::{Clock, HolderReport, PalError};
use sw_proto::pycompat::PyErr;
use sw_proto::pyjson::PyDict;

use crate::drain::{StopId, WorkerStoppedReceipt};
use crate::human_console::human_tx::HumanTxTag;
use crate::human_console::{ConsoleScanSnapshot, ConsoleTransportKind, ScanSource};
use crate::login_fsm::LoginOutcome;
use crate::op_runner::OpOutcome;
use crate::session_core::{FlashReject, FlashReply, ProbeGrant, ProbeId, SessionRequest};
use crate::tx_writer::{OpId, TxReport};
use crate::uart_bridge::{IoWorker, RxShared};
use crate::Mono;

/// RX 排空期限的旗標與容量一通知；旗標在送通知前發布，避免檢查與停放間漏喚醒。
#[derive(Debug)]
pub struct DrainExpiry {
    expired: AtomicBool,
    changed: (Sender<()>, Receiver<()>),
}
impl DrainExpiry {
    pub fn new() -> Self { Self { expired: AtomicBool::new(false), changed: bounded(1) } }
    pub fn load(&self, order: std::sync::atomic::Ordering) -> bool { self.expired.load(order) }
    pub fn store(&self, value: bool, order: std::sync::atomic::Ordering) {
        self.expired.store(value, order);
        if value { let _ = self.changed.0.try_send(()); }
    }
}

/// RPC 回覆通道（容量 1；接收端已離開時丟棄）。
pub type Reply = Sender<Result<PyDict, PyErr>>;

/// control／safety lane 的送出端（0.5.3 D1 M1：每格只放 `Box<ControlEvent>`；容量、FIFO 與滿載行為同
/// `crossbeam_channel::bounded`，錯誤帶回原事件）。
pub type ControlSender = BoxSender<ControlEvent>;

/// control／safety lane 的接收端（收到的事件已解 box）。
pub type ControlReceiver = BoxReceiver<ControlEvent>;

/// 建立容量 `cap` 的 control 通道（mailbox 以外的接收端，例如 executor 的立即回饋、測試台）。
pub fn control_channel(cap: usize) -> (ControlSender, ControlReceiver) {
    box_bounded(cap)
}

/// 建立無上限的 control 通道（同 `crossbeam_channel::unbounded()`）。
pub fn control_channel_unbounded() -> (ControlSender, ControlReceiver) {
    box_unbounded()
}

/// data lane 的送出端（0.5.3 D1 M2：按需成長，上限不變；滿載 `try_send` 回 `Full`、`send_timeout` 阻塞到騰出空位、
/// 期限到或接收端關閉，錯誤帶回原事件）。
pub type DataSender = GatedSender<DataEvent>;

/// data lane 的接收端。
pub type DataReceiver = GatedReceiver<DataEvent>;

/// 建立上限 `cap` 的 data 通道（`cap` 須大於 0）。
pub fn data_channel(cap: usize) -> (DataSender, DataReceiver) {
    gated(cap)
}

/// 資料 lane（RX chunk）。
/// C9：合併發布內的一次讀取。文字解碼與清理依賴讀取邊界（跨段的退格、ANSI、UTF-8），合併時不得改變。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RxSegment {
    /// 本段在合併內容中的結束位置。
    pub end: usize,
    pub rx_seq: u64,
    pub received_at: Mono,
    pub wal_seq: u64,
}

#[derive(Debug)]
pub enum DataEvent {
    UartRxChunk {
        epoch: u64,
        rx_seq: u64,
        /// reader 完成底層 read 時取得的單調時間；actor 延遲處理不得改寫 RX 發生時點。
        received_at: Mono,
        wal_seq: u64,
        bytes: Vec<u8>,
    },
    /// C9：低速時合併發布的 RX。`segments` 逐一記下每次讀取，actor 依序逐段處理，結果與各送一個 `UartRxChunk` 相同；
    /// RX 發生的時刻取該段的到達時間，不是處理時間。`rx_seq` 為最後一段的序號。
    UartRxMerged {
        epoch: u64,
        rx_seq: u64,
        segments: Vec<RxSegment>,
        bytes: Vec<u8>,
    },
    /// P6 增補 #7（07 D-02、D-17(5)）：console 輸入；`input_epoch` 為 hub 每輪 `mux.wait` 前取的快照。不帶 `rx_seq`。
    ConsoleInputBytes { client_id: String, client_lifetime: u64, input_epoch: u64, bytes: Vec<u8> },
    /// P6 增補 #7（07 D-17(3)）：與同 client 輸入走同一條 data lane，不得超車尚未處理的輸入。
    ConsoleDisconnected { client_id: String, client_lifetime: u64 },
    /// issue 329（BC-39 L3）：hub 處理 `HubHandle::input_barrier(token)` 時先讀完各 console 當下可讀的輸入（RELEASED
    /// 期間打的、還在 PTY 內的字），以 `dropped` 帶回各 client 讀到的 bytes 數（不帶內容），再送出本事件。走 data lane，
    /// 排在此前送出的所有 `ConsoleInputBytes` 之後；core 收到同一 token 之前一律丟棄 console 輸入。
    ConsoleInputBarrier { token: u64, dropped: Vec<BarrierDrop> },
    /// 測試用：確認此前排入 data lane 的事件及其 effects 已由 actor 處理。
    #[cfg(feature = "test-fakes")]
    TestBarrier { reply: Sender<()> },
}

/// issue 329（BC-39 L3）：hub 在輸入屏障前讀到並丟棄的 console 輸入（每個 client 一筆，不含內容）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BarrierDrop {
    pub client_id: String,
    pub client_lifetime: u64,
    pub input_epoch: u64,
    pub bytes: usize,
}

/// 控制 lane 事件。
pub enum ControlEvent {
    /// SC-43：通知持久化與交付的確認；失敗留待既有 tick 重試。
    SessionEventDelivered { name: &'static str, delivered: bool },
    Request {
        req: SessionRequest,
        reply: Reply,
    },
    DeviceAttached {
        by_id: String,
        real_path: String,
    },
    /// 手動接上之前告知裝置在線（BC-34：等待名稱穩定期間 actor 尚未收到 `DeviceAttached`）：只記錄裝置事實、不開埠，
    /// 開埠由隨後的請求自行發起，回應與裝置早已在線時相同。
    DevicePresent {
        by_id: String,
        real_path: String,
    },
    /// 送達義務的重試通知；套用時重驗目前路徑與綁定世代。T14：Open 處理、Pending 延後、Permanent 丟棄。
    DeviceAttachedRetry {
        by_id: String,
        real_path: String,
        bind_gen: u64,
    },
    DeviceDetached {
        by_id: String,
        reason: DetachReason,
    },
    /// 裝置掃描後 by_id 不在快照（Python `_mark_missing_devices_locked`；審查 F60）：無 bridge 的非 RELEASED
    /// session 標 DETACHED、`last_error`（None 時）`DEVICE_NOT_FOUND`、`detached_at`（None 時）。
    DeviceMissing,
    /// 全域 background capture 上限的跨 session 淘汰（Python `_evict_background_locked`；審查 F28）。
    EvictCapture {
        cmd_id: String,
    },
    /// Console 擁有者更新目前附掛在 session 的 console 數量；供 release 回報實際關閉數。
    ConsoleCountChanged {
        count: usize,
    },
    BridgeOpened {
        epoch_hint: u64,
        result: Result<OpenedBridge, OpenFailure>,
    },
    UartIoError {
        epoch: u64,
        reason: String,
    },
    /// TX 每個 job 後送出（內部事件，阻塞送）；actor 用於 `last_tx_*`，BC-03 映射仍以 receipt 帳本為準。
    UartTxCompleted {
        epoch: u64,
        op_id: OpId,
        confirmed_bytes: usize,
        unknown: bool,
    },
    /// IoWorker 在 receipt 前等待同 epoch 已排入 data lane 的 RX 完成 actor dispatch。
    DrainDataBarrier {
        epoch: u64,
        rx_seq: u64,
        reply: Sender<()>,
        expired: Arc<DrainExpiry>,
    },
    WorkerStopped(WorkerStoppedReceipt),
    WorkerDrainTimeout {
        epoch: u64,
        stop_id: StopId,
    },
    OpFinished {
        op_id: OpId,
        epoch: u64,
        outcome: OpOutcome,
        after_rx_seq: Option<u64>,
    },
    /// 一般逾時恢復的開始屏障：actor 先依 op／bridge 世代驗證並使 deferred human 輸入失效，再允許 OpRunner 送鍵。
    /// 仍在途時回覆救援鍵專用的新 op id（issue 418：不受命令取消撤銷命令 op 的影響），否則回 `None`。
    RecoveryStart {
        op_id: OpId,
        epoch: u64,
        reply: Sender<Option<OpId>>,
    },
    LoginFinished {
        epoch: u64,
        fsm_gen: u64,
        result: LoginOutcome,
        after_rx_seq: Option<u64>,
    },
    Timer(TimerEvent),
    StateCommitted {
        commit_id: u64,
        result: Result<(), PalError>,
    },
    Tick,
    /// 真正期限、保底或 reader 結算通知：逐項檢查期限，不強制零秒窗口同時刻收尾。
    CheckDeadlines,
    /// admission 變動只重評真正期限，不強制零秒 capture 同時刻收尾。
    AdmissionChanged,
    /// 停機 gate：不終止目前前景工作，但立即阻止新命令出列並沖刷 queued commands。
    ShutdownGate {
        reply: Reply,
    },
    /// 停機 Phase 1 只沖刷在途等待者，不結束 actor、不改寫 DETACHED／RELEASED 狀態。
    ShutdownFlushWaiters,
    Shutdown {
        reply: Reply,
    },
    /// P6 增補 #8：stream console（TCP／com0com）accept 或 hub 註冊完成。`close_gen`＝accept 當下 hub 已處理的
    /// close-all 次數；小於 core 已送出的 `ConsoleCloseAll` 次數者屬已關閉世代，core 拒收（sol 補審 High #2）。
    ConsoleConnected {
        client_id: String,
        client_lifetime: u64,
        label: String,
        vtty: String,
        kind: ConsoleTransportKind,
        close_gen: u64,
    },
    /// P6 增補 #8（07 D-09）：actor thread 之外取得的 `/proc` 掃描快照。
    ConsoleScan { scan: ConsoleScanSnapshot, source: ScanSource },
    /// P6 增補 #8（07 D-15(5)）：human TX pump 的結算。
    HumanTxCompleted { tag: HumanTxTag, report: TxReport },
    /// 測試用：回報 actor lane 與 mailbox 是否已靜止；正式建置不含此事件。
    #[cfg(feature = "test-fakes")]
    TestHumanLaneSnapshot { reply: Sender<HumanLaneSnapshot> },
    /// 測試用：在 actor lane 建立一筆在途工作與一筆 backlog，驗證完成事件衍生的後續工作。
    #[cfg(feature = "test-fakes")]
    TestHumanLaneSeed {
        first: Vec<u8>,
        backlog: Vec<u8>,
        reply: Sender<bool>,
    },
    /// P8 Task 8：FlashCoordinator 以 `probe_id` 要求進入認線 probe 窗口（fence `Probe(probe_id)`、human 輸入丟棄）。
    FlashSyncProbeStart { probe_id: ProbeId, reply: FlashReply<Result<ProbeGrant, FlashReject>> },
    /// P8 Task 8：未匹配（逾時、取消、未命中）時解除**同一** probe 的窗口；其他 probe 的事件忽略。
    FlashProbeReleased { probe_id: ProbeId },
    /// P8 Task 8：同一 probe 命中 → FLASHING（同 handle 模式切換：不換 bridge、不 drain）。
    FlashSyncMatched { probe_id: ProbeId, reply: FlashReply<Result<(), FlashReject>> },
    /// P8 Task 8：flasher 離開（holder 歸零）→ exit flashing；舊 probe 的遲到事件只回覆、不改狀態。
    FlashHolderGone { probe_id: ProbeId, reply: FlashReply<()> },
    /// S2-PAR-wp510r R3（設計 §3.1.2 C4、§3.1.4 W3）：`Effect::ClaimForStop` 的立即回饋（executor 於 actor 執行緒在
    /// manager 鎖內處理該 token 的帳本紀錄後推入立即回饋佇列，先於下一個 mailbox 事件處理）。`outcome` 為處理結果：
    /// actor 依此決定是否等待該 token 的 `CustodyTerminal`。T14 分類：立即回饋，Open／Pending／Permanent 皆立即處理。
    CustodyClaimed { token: u64, outcome: CustodyClaimOutcome },
    /// S2-PAR-wp510r 第 15 項（設計 §3.1.4 release、§3.1.6）：`Effect::ClaimByIdForRelease` 的立即回饋。executor 在 manager
    /// 鎖內處理 `by_id` 上不屬本 session 擁有的在途作業與帳本紀錄後推入立即回饋佇列（先於下一個 mailbox 事件處理）；
    /// `claims` 為 actor 要等待終態的 token、結果與首次期限（記在被等待的對象上）。T14 分類：立即回饋，Open／Pending／
    /// Permanent 皆立即處理（資源收尾，不啟動新工作）。
    ReleaseClaimed { by_id: String, claims: Vec<ReleaseClaim> },
    /// S2-PAR-wp510r R3：session 擁有的帳本紀錄已有關閉終態（關閉工作者或開埠工作在提交點關閉）。`closed:false` 時
    /// 紀錄已轉 CloseFailed 並登記未確認關閉（D1 iii）。T14 分類：生命週期（Open 處理、Pending 延後、Permanent 處理）。
    CustodyTerminal { token: u64, closed: bool, error: Option<String> },
    /// S2-PAR-wp510r R4（設計 §3.1.4 W6 第 3 步、C4）：W6 worker 已把 PROBE 用過的 handle 存回本 session 擁有的帳本紀錄
    /// （`Held{Session}`）。只帶 token、不承載所有權：manager 在鎖內 `try_send`，送不出去時由 actor 的 `CustodyPoll`
    /// 計時器補收（`Effect::PollCustody` 的立即回饋）。actor 只在 `external_attach` 正在等 offer 且 token 相符時以
    /// `ClaimCustody` 開埠；其他情況忽略（C6）。T14 分類：生命週期（Open 認領後開埠、Pending 延後、Permanent 只關閉）。
    CustodyOffer { token: u64 },
    /// S2-PAR-wp510r R5（設計 §3.1.4 W1 第 3 步；對應設計的 `BridgeOpened(Raw{token})`）：佔位 Raw 開埠工作的結果。
    /// `Ok(())`：handle 已存回本 session 擁有的帳本紀錄 `token`（`Held{Session}`，parts 在帳本）。`Err`：沒有交出 handle；
    /// `Cancelled`／`CloseUnconfirmed(Cancelled)` 表示提交點看到取消、已關閉並另送 `CustodyTerminal`，`cancel` 為取消原因
    /// （裝置改指為 `Device`，Python 判「device」回 DEVICE_NOT_PRESENT；其餘判「operation」，
    /// `origin/main:sw_core/session_manager.py:3573-3631`）。只帶 token、不承載所有權；actor 已結束時由開埠工作自行把
    /// `Held` 轉 Closing 關閉（DR-1 h）。T14 分類：生命週期（Open 處理、Pending 延後、Permanent 只關閉、不退休）。
    PlaceholderOpened {
        token: u64,
        result: Result<(), OpenFailure>,
        cancel: Option<crate::custody::CustodyCancel>,
    },
    /// S2-PAR-wp510r R5（設計 §3.1.4 W1 第 2 步、D3）：`Effect::PrepareHandoffWorker` 的立即回饋。`token` 為 executor 預配的
    /// 帳本 token；`Err` 為 RPC 錯誤訊息（Python `worker.start()` 的 `can't start new thread`，
    /// `origin/main:sw_core/session_manager.py:3633-3637`）。T14 分類：立即回饋，Open／Pending／Permanent 皆立即處理。
    HandoffWorkerPrepared { token: u64, result: Result<(), String> },
    /// S2-PAR-wp510r R5（設計 §3.1.4 W1 第 5 步）：`Effect::RetirePlaceholder` 的立即回饋。T14 分類：立即回饋，三種凍結狀態皆
    /// 立即處理（凍結時 executor 在鎖內看到凍結就不退休、改關閉，回 `Invalid`）。
    RetireResult { token: u64, outcome: RetireOutcome },
    /// S2-PAR-wp510r: 測試注入 actor panic
    #[cfg(feature = "test-fakes")]
    ArmPanic { count: u8 },
}

/// `test-fakes` 下 actor 對 human TX lane 的快照。
#[cfg(feature = "test-fakes")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HumanLaneSnapshot {
    pub mailbox_empty: bool,
    pub backlog_empty: bool,
    pub lane_in_flight_empty: bool,
}

/// `ControlEvent::RetireResult` 的內容（設計 §3.1.4 W1 第 5 步）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetireOutcome {
    /// 鎖內已退休佔位並放行交接 worker（Python `_retire_released_placeholder_locked` 後存檔、`_spawn_attach(dynamic_only)`，
    /// `origin/main:sw_core/session_manager.py:3592-3638`）。
    Retired,
    /// 鎖內已退休，存檔失敗：不回滾（`:3633`）；handle 依 D2 存回 `Held{Parked}`（或有取消時關閉），worker 丟棄。
    PersistFailed(PyErr),
    /// 鎖內驗證失敗（stopping、凍結、Entry 已非本 actor、裝置路徑改變、紀錄已取消），未退休。`device` 為裝置改變（Python 判
    /// 「device」，`:3573-3577`）；`closing` 表示帳本仍有未終態紀錄；即使 handle 已由 watcher 取走，也必須等待與補收終態。
    Invalid { device: bool, closing: bool },
}

/// `ControlEvent::ReleaseClaimed` 的一筆等待（S2-PAR-wp510r 第 15 項）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseClaim {
    /// 等待身分：帳本紀錄 token，或在途作業收尾的等待 token（同一 token 空間）。
    pub token: u64,
    /// `Closing`／`Cancelled`：之後會有該 token 的 `CustodyTerminal`（或由 `CustodyPoll` 補收）；`Failed`：已是失敗終態。
    pub outcome: CustodyClaimOutcome,
    /// 首次 release 的絕對期限（實時），記在被等待的對象上，之後的 release 沿用。
    pub deadline: std::time::Instant,
}

/// `ControlEvent::CustodyClaimed` 的處理結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustodyClaimOutcome {
    /// 紀錄已轉 Closing（本次轉入或他人關閉中）：之後會有該 token 的 `CustodyTerminal`。
    Closing,
    /// 開埠工作持有中（`Taken`）：已寫入取消標記，開埠工作在提交點關閉並回報 `CustodyTerminal`。
    Cancelled,
    /// 紀錄已是 CloseFailed（D1 iii）。
    Failed,
    /// 紀錄已提交 adopt（`Bridged`）或已不存在：不會再有 `CustodyTerminal`，由 actor 自身的排空承擔。
    Gone,
}

/// S2-PAR-wp510r R3（編排者 2026-11-11 SPEC-GAP 2 裁決）：actor 受理 release／bind 等待後回給 RPC 執行緒的期限確認。
/// RPC 執行緒以 `deadline`（實時）為通知時點，到期仍未獲回覆即送帶同一身分的通知。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitAck {
    /// release 等待：`stop_id` 為該停止，`deadline` 為首次 release 決定的絕對期限（記在被等待的對象上，之後的 release
    /// 沿用）。
    Release { stop_id: StopId, deadline: std::time::Instant },
    /// bind 等待：`id` 為該 BindWait，`deadline` 為 bind 請求 +3000 ms。
    Bind { id: u64, deadline: std::time::Instant },
}

/// 到期 timer（`Effect::Schedule` 的內容）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimerEvent {
    BootQuietExpired { epoch: u64, fsm_gen: u64 },
    LeaseExpiry { lease_id: String, deadline: Mono },
    DrainTimeout { epoch: u64, stop_id: StopId },
    /// P7 Task 9：force recover 第 `n` 次 READY 輪詢（`_force_recover` 的 `time.sleep(1.0)`；`id` 為等待者）。
    ForceRecoverPoll { id: u64, n: u32 },
    /// S2-PAR-wp510r R1: CustodyPoll 本地計時器（每 500 ms 補收或確認終態/offer）。R4 起由 `BeginExternalAttach` 接受後
    /// 排程，只在 `external_attach` 正在等 offer 時發 `Effect::PollCustody` 並重排。T14 分類同其他 `Timer`（生命週期）：
    /// Open 處理、Pending 延後並於撤銷後重播、Permanent 處理（只查詢；補收到的 offer 只關閉）。
    CustodyPoll,
    /// S2-PAR-wp510r R3（設計 §3.1.6 BindWait）：`session.bind` 等待 retired drain 終態的期限（請求 +3000 ms）。
    /// T14 分類同其他 `Timer`（生命週期）：Open 處理、Pending 延後並於撤銷後重播、Permanent 處理（只回覆該 bind waiter，
    /// 不啟動新工作）。
    BindWaitTimeout { id: u64 },
    /// 0.5.3 收斂（BC-45，`docs/session-convergence.md` §5.5）：bind 等待逾時、在途工作都結算之後的寬限到期，session 離開
    /// `RECOVERING`。T14 分類同 `BindWaitTimeout`：Open 處理、Pending 延後並於撤銷後重播、Permanent 處理（只改狀態；欠重開
    /// 在凍結期間不執行）。
    BindStallSettle { id: u64 },
    /// issue 364（BC-27）：人機仲裁閘門的等待到期檢查（`at` 為排程時刻）；只在有命令等待 human 行時排程。
    HumanGateExpiry { at: crate::Mono },
    /// issue 355（BC-28）：孤兒輸入的保留期限到期檢查（`at` 為排程時刻）；只在有孤兒輸入時排程。
    OrphanInputExpiry { at: crate::Mono },
}

/// `DeviceDetached` 原因（→ `DEVICE_REMOVED`／`DEVICE_REBOUND_REQUIRED`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetachReason {
    Removed,
    Rebound,
    /// 改指時 manager 仍有這塊板的 attach 作業在途，改指取消了它。效果與 `Rebound` 相同，但不論 actor 處理時作業是否已經收尾，都
    /// 不自動開新路徑（issue 384、BC-45 的 Q6）：只看 actor 當下有沒有開埠在途，結果會隨 actor 快慢而不同。
    ReboundInterrupted,
}

/// bridge 開啟成功的結果（executor 在 `epochs.next()` 配號後送出）。
pub struct OpenedBridge {
    pub epoch: u64,
    pub worker: IoWorker,
    pub real_path: String,
    /// P6 Task 9 步驟 5：executor 於開埠成功時一併預建的哨兵 primary PTY（PTY 後端；`PtyPair` 留在 executor）。
    pub sentinel: Option<crate::session_core::PtyInfo>,
    /// TCP console 後端（SC-28 tcp／Windows）：executor 於開埠成功時一併綁定的 listener 端點（`"127.0.0.1:<port>"`）；
    /// PTY 後端或綁定失敗為 None（`uart_io.py` `_start_console_listener`）。
    pub console_endpoint: Option<String>,
    /// 本 bridge 專屬的 RX 視窗（Python 每次 attach 新建 `UARTBridge`，視窗／速率／總量歸零；審查 F51）。
    pub rx: Arc<RxShared>,
}

/// bridge 開啟失敗的分類。
#[derive(Debug)]
pub enum OpenFailure {
    Held(HolderReport),
    AccessDenied(HolderReport),
    NotFound,
    Other(PalError),
    /// 正式 bridge 接手前關閉 handle 的回條為 `closed:false`（Python `_finish_attach_op` 關閉失敗保留作業，
    /// `origin/main:sw_core/session_manager.py:4322-4332`）；內含原本要回報的開埠失敗。
    CloseUnconfirmed(Box<OpenFailure>),
    /// 開埠 gate 拒絕、未呼叫 `open_exclusive`：by_id 的關閉未確認（`session_core::UnconfirmedCloses`；Python
    /// `by_id in self._draining_by_ids` 時不開埠，`origin/main:sw_core/session_manager.py:3410-3417`、`:4847-4848`），
    /// 或交給本 session 的預開 handle 已被取消者轉為 Closing（Python 作業 `cancelled`，`_attach_by_id` 中止，`:4933-4944`）。
    CloseBlocked,
    /// S2-PAR-wp510r R3（設計 §3.1.4 W3 → W3′ 的 adopt 提交點）：開埠工作在提交點看到取消（release、bind、shutdown、
    /// 改指），關閉 handle 而不接手（handle 的關閉終態另以 `CustodyTerminal` 回報）；Python attach 見 `cancelled` 中止並經
    /// `_finish_attach_op` 關閉（`origin/main:sw_core/session_manager.py:5701-5712`、`:4320-4363`）。
    Cancelled,
}

/// `Mailbox::recv_next` 的輸出項目。
pub enum MailboxItem {
    Control(ControlEvent),
    Data(DataEvent),
}

/// 有界 mailbox：一般 control 與 safety control 各依 `control_cap` 限制，data 依 `data_cap` 限制；
/// 依賴 RX 的 control 另有 stash、pending 與有界延伸 queue。
pub struct Mailbox {
    /// admission 解凍或完成時重算期限；先訂閱後讀 gate，避免停放空窗。
    state_changes: Receiver<()>,
    control_tx: ControlSender,
    control_rx: ControlReceiver,
    safety_tx: ControlSender,
    safety_rx: ControlReceiver,
    data_tx: DataSender,
    data_rx: DataReceiver,
    // 0.5.3 D1 M1：暫存佇列同樣只放指標（事件本體 784 bytes）。
    stash: VecDeque<Box<ControlEvent>>,
    pending_control: Option<Box<ControlEvent>>,
    deferred_control: VecDeque<Box<ControlEvent>>,
    deferred_control_cap: usize,
    drain_barriers: VecDeque<Box<ControlEvent>>,
    stopped: VecDeque<WorkerStoppedReceipt>,
    control_closed: bool,
    safety_closed: bool,
    data_closed: bool,
    #[cfg(feature = "test-fakes")]
    full_backlog_notifier: Option<Sender<()>>,
    #[cfg(feature = "test-fakes")]
    full_backlog_notified: bool,
    #[cfg(feature = "test-fakes")]
    witness: Witness,
    /// 測試決定性（二）：觀察者「戳」停放中的 actor（假時鐘已越過期限時，不必等 50 ms 輪詢切片）。
    #[cfg(feature = "test-fakes")]
    settle_wake: (Sender<()>, Receiver<()>),
}

/// 測試用（方法審閱 [High]，2026-10-29）：逐事件的 data 見證數——事件送入 mailbox 後、被取出前，mailbox 回傳了幾個
/// data item。control／safety lane 以影子佇列（FIFO 位置 ↔ 累計數）計算，`stopped` 中的 receipt 以平行佇列計算；
/// 依賴 RX 的暫存事件（stash／pending／deferred）不追蹤（回 `None`）。
///
/// OD-64（2026-10-29）：receipt 因同 epoch 依賴移入 `stopped`（依賴等待開始）時，另記當下 data lane 中已讀入的筆數，
/// 之後依 FIFO 逐筆核對其 epoch，得「依賴等待前已讀入 mailbox 的同 epoch data」筆數（`stopped_pre`，與 `stopped` 平行）。
#[cfg(feature = "test-fakes")]
#[derive(Default)]
struct Witness {
    control: VecDeque<u64>,
    safety: VecDeque<u64>,
    stopped: VecDeque<u64>,
    stopped_pre: VecDeque<PreDependency>,
    /// 本次 `recv_next` 自 lane 取出之事件的見證數（尚未回傳或移入 `stopped`）。
    current: Option<u64>,
    /// 本次 `recv_next` 取出之事件的依賴等待前已讀入筆數（lane 事件為 0）。
    current_pre: Option<u64>,
    /// 最近一次回傳的 control 項目之見證數（`take_control_witness` 取走）。
    last: Option<u64>,
    /// 最近一次回傳的 control 項目之依賴等待前已讀入筆數（`take_control_pre_dependency_data` 取走）。
    last_pre: Option<u64>,
}

/// OD-64：單一 `stopped` receipt 的依賴等待前已讀入 data 計數。
#[cfg(feature = "test-fakes")]
struct PreDependency {
    epoch: u64,
    /// 依賴等待開始時 data lane 中、尚未回傳的筆數（之後回傳的前 `remaining` 筆即依賴等待前已讀入者）。
    remaining: usize,
    /// 其中屬同 epoch 者。
    same_epoch: u64,
}

#[cfg(feature = "test-fakes")]
fn bump_first(queue: &mut VecDeque<u64>, len: usize) {
    while queue.len() < len {
        queue.push_back(0);
    }
    for w in queue.iter_mut().take(len) {
        *w += 1;
    }
}

impl Mailbox {
    pub fn new(control_cap: usize, data_cap: usize) -> Mailbox {
        let (control_tx, control_rx) = box_bounded(control_cap);
        let (safety_tx, safety_rx) = box_bounded(control_cap);
        let (data_tx, data_rx) = gated(data_cap);
        Mailbox {
            state_changes: crossbeam_channel::never(),
            control_tx,
            control_rx,
            safety_tx,
            safety_rx,
            data_tx,
            data_rx,
            stash: VecDeque::with_capacity(crate::resources::MAILBOX_STASH_MAX),
            pending_control: None,
            // 0.5.3 D1 M2：按需成長；上限仍由 `deferred_control_cap` 判定（滿載後不再讀 control lane）。
            deferred_control: VecDeque::new(),
            deferred_control_cap: control_cap.max(1),
            drain_barriers: VecDeque::new(),
            stopped: VecDeque::new(),
            control_closed: false,
            safety_closed: false,
            data_closed: false,
            #[cfg(feature = "test-fakes")]
            full_backlog_notifier: None,
            #[cfg(feature = "test-fakes")]
            full_backlog_notified: false,
            #[cfg(feature = "test-fakes")]
            witness: Witness::default(),
            #[cfg(feature = "test-fakes")]
            settle_wake: bounded(1),
        }
    }

    /// 測試用（延遲探針）：最近一次 `recv_next` 回傳的 control 項目，在 mailbox 中等待期間被回傳的 data item 數。
    /// data 項目、actor 內部事件或依賴暫存事件回 `None`。
    #[cfg(feature = "test-fakes")]
    pub fn take_control_witness(&mut self) -> Option<u64> {
        self.witness.last.take()
    }

    /// 測試用（OD-64 延遲探針）：最近一次 `recv_next` 回傳的 control 項目，於依賴等待開始前已讀入 mailbox 的同 epoch
    /// data 筆數——因同 epoch 依賴移入 `stopped` 的 receipt 為該數；其他 lane 事件為 0；data 項目、actor 內部事件或依賴
    /// 暫存事件回 `None`。drain_receipt 的 l1 界限為「見證數 ≤ 此數＋1」。
    #[cfg(feature = "test-fakes")]
    pub fn take_control_pre_dependency_data(&mut self) -> Option<u64> {
        self.witness.last_pre.take()
    }

    /// 一般控制與依賴 RX watermark 的完成事件使用此有界 lane。
    pub fn control_sender(&self) -> ControlSender {
        self.control_tx.clone()
    }

    /// Release、WorkerStopped 等 safety control 使用獨立有界 lane，避免被依賴 RX 的 backlog 擋住。
    pub fn safety_sender(&self) -> ControlSender {
        self.safety_tx.clone()
    }

    /// 測試用：觀察 data lane 積壓，不取走事件。
    #[cfg(feature = "test-fakes")]
    pub fn data_receiver_for_test(&self) -> DataReceiver {
        self.data_rx.clone()
    }

    /// 測試用：觀察 safety lane 積壓，不取走事件。
    #[cfg(feature = "test-fakes")]
    pub fn safety_receiver_for_test(&self) -> ControlReceiver {
        self.safety_rx.clone()
    }

    /// 測試用：依賴暫存、pending 與 deferred queue 全滿時通知同步端。
    #[cfg(feature = "test-fakes")]
    pub fn notify_when_dependency_backlog_full(&mut self, notifier: Sender<()>) {
        self.full_backlog_notifier = Some(notifier);
    }

    /// 測試用（Task 12b 延遲探針）：safety／control lane 尚有未取出的事件。
    #[cfg(feature = "test-fakes")]
    pub fn control_waiting(&self) -> bool {
        !self.safety_rx.is_empty() || !self.control_rx.is_empty() || !self.drain_barriers.is_empty() || !self.stopped.is_empty()
    }

    /// 測試用（0.5.3 D1 M2）：依賴 RX 的延伸佇列 `deferred_control` 目前的筆數與已配置的格數。
    #[cfg(feature = "test-fakes")]
    pub fn deferred_control_for_test(&self) -> (usize, usize) {
        (self.deferred_control.len(), self.deferred_control.capacity())
    }

    /// 測試用：包含 lane channel 與 mailbox 內部暫存佇列的完整待處理狀態。
    #[cfg(feature = "test-fakes")]
    pub fn has_pending_for_test(&self) -> bool {
        !self.safety_rx.is_empty()
            || !self.control_rx.is_empty()
            || !self.data_rx.is_empty()
            || !self.stash.is_empty()
            || self.pending_control.is_some()
            || !self.deferred_control.is_empty()
            || !self.drain_barriers.is_empty()
            || !self.stopped.is_empty()
    }

    /// 測試用（Task 12b 延遲探針）：data lane 目前積壓筆數。
    #[cfg(feature = "test-fakes")]
    pub fn data_backlog(&self) -> usize {
        self.data_rx.len()
    }

    pub fn data_sender(&self) -> DataSender {
        self.data_tx.clone()
    }

    /// `deadline` 以 `Mono` 表示；實作以訊息、時鐘通知與最早期限等待。
    /// `current_epoch` 用於丟棄舊 epoch 依賴。
    /// S2-PAR-wp510r R5：actor 結束前取出尚未處理的控制事件（不等待、不經依賴判定）。退休的 OD-63 佔位 actor 以此回覆已排入
    /// 的請求（SESSION_NOT_FOUND），不讓呼叫端等到逾時。
    pub fn drain_control_for_exit(&mut self) -> Vec<ControlEvent> {
        let mut out: Vec<ControlEvent> = self.pending_control.take().into_iter().map(|ev| *ev).collect();
        out.extend(self.stash.drain(..).map(|ev| *ev));
        out.extend(self.deferred_control.drain(..).map(|ev| *ev));
        out.extend(self.drain_barriers.drain(..).map(|ev| *ev));
        while let Ok(ev) = self.safety_rx.try_recv() {
            out.push(ev);
        }
        while let Ok(ev) = self.control_rx.try_recv() {
            out.push(ev);
        }
        out
    }

    pub fn recv_next(
        &mut self,
        processed: (u64, u64),
        current_epoch: Option<u64>,
        deadline: Option<Mono>,
        clock: &dyn Clock,
    ) -> Option<MailboxItem> {
        #[cfg(feature = "test-fakes")]
        {
            self.witness.current = None;
            self.witness.current_pre = None;
            self.witness.last = None;
            self.witness.last_pre = None;
        }
        let item = self.recv_next_inner(processed, current_epoch, deadline, clock);
        #[cfg(feature = "test-fakes")]
        self.note_item(&item);
        item
    }

    /// C9：actor 處理非 RX 事件之前，先取走已在 data lane 的合併 RX；不等待。
    pub(crate) fn try_take_data(&mut self) -> Option<MailboxItem> {
        let item = self.data_rx.try_recv().ok().map(MailboxItem::Data);
        #[cfg(feature = "test-fakes")]
        self.note_item(&item);
        item
    }

    #[cfg(feature = "test-fakes")]
    fn note_item(&mut self, item: &Option<MailboxItem>) {
        match item {
            Some(MailboxItem::Data(data)) => {
                // 此 data item 超越了目前仍在 lane／stopped 中等待的每個事件。
                bump_first(&mut self.witness.control, self.control_rx.len());
                bump_first(&mut self.witness.safety, self.safety_rx.len());
                for w in self.witness.stopped.iter_mut() {
                    *w += 1;
                }
                // OD-64：data lane 為 FIFO，依賴等待開始時已在 lane 中的筆數即其後最先回傳的那幾筆。
                // P6 console 事件（ConsoleInputBytes／ConsoleDisconnected）同走 data lane：佔 FIFO 位置，但不是同 epoch RX data。
                let rx_epoch = match data {
                    DataEvent::UartRxChunk { epoch, .. } | DataEvent::UartRxMerged { epoch, .. } => Some(*epoch),
                    _ => None,
                };
                for pre in self.witness.stopped_pre.iter_mut().filter(|p| p.remaining > 0) {
                    pre.remaining -= 1;
                    if rx_epoch == Some(pre.epoch) {
                        pre.same_epoch += 1;
                    }
                }
                self.witness.current = None;
                self.witness.current_pre = None;
            }
            Some(MailboxItem::Control(_)) => {
                self.witness.last = self.witness.current.take();
                self.witness.last_pre = self.witness.current_pre.take();
            }
            None => {
                self.witness.current = None;
                self.witness.current_pre = None;
            }
        }
    }

    #[cfg(feature = "test-fakes")]
    fn note_lane_recv(&mut self, safety: bool) {
        let queue = if safety { &mut self.witness.safety } else { &mut self.witness.control };
        self.witness.current = Some(queue.pop_front().unwrap_or(0));
        self.witness.current_pre = Some(0);
    }

    /// receipt 因同 epoch 依賴移入 `stopped`：依賴等待由此開始，記下當下 data lane 已讀入的筆數（OD-64）。
    #[cfg(feature = "test-fakes")]
    fn note_stopped_push(&mut self, epoch: u64) {
        let w = self.witness.current.take().unwrap_or(0);
        self.witness.current_pre = None;
        self.witness.stopped.push_back(w);
        self.witness.stopped_pre.push_back(PreDependency {
            epoch,
            remaining: self.data_rx.len(),
            same_epoch: 0,
        });
    }

    pub(crate) fn set_state_changes(&mut self, changes: Receiver<()>) {
        self.state_changes = changes;
    }

    fn recv_next_inner(
        &mut self,
        processed: (u64, u64),
        current_epoch: Option<u64>,
        deadline: Option<Mono>,
        clock: &dyn Clock,
    ) -> Option<MailboxItem> {
        loop {
            if let Some(index) = self
                .stash
                .iter()
                .position(|ev| dependency_ready(ev, processed, current_epoch))
            {
                return self.stash.remove(index).map(|ev| MailboxItem::Control(*ev));
            }

            if let Some(ev) = self.pending_control.take() {
                if dependency_ready(&ev, processed, current_epoch) {
                    return Some(MailboxItem::Control(*ev));
                }
                if self.stash.len() < crate::resources::MAILBOX_STASH_MAX {
                    self.stash.push_back(ev);
                } else {
                    self.pending_control = Some(ev);
                    if let Ok(data) = self.data_rx.try_recv() {
                        return Some(MailboxItem::Data(data));
                    }
                }
            }

            if self.stash.len() < crate::resources::MAILBOX_STASH_MAX {
                if let Some(ev) = self.deferred_control.pop_front() {
                    self.return_deferred_capacity();
                    if dependency_ready(&ev, processed, current_epoch) {
                        return Some(MailboxItem::Control(*ev));
                    }
                    self.stash.push_back(ev);
                    continue;
                }
            }

            // OD-69：barrier 帶 reader join 時最後成功入列的 watermark；只等到該 RX 完成 dispatch，
            // 不必排空 reader 停止後仍可能持續收到的其他 data。actor 每次只取一筆，下一輪已更新 processed。
            if !self.drain_barriers.is_empty() {
                let (epoch, rx_seq, expired) = match self.drain_barriers.front().map(|ev| &**ev) {
                    Some(ControlEvent::DrainDataBarrier {
                        epoch,
                        rx_seq,
                        expired,
                        ..
                    }) => (*epoch, *rx_seq, expired.load(std::sync::atomic::Ordering::Acquire)),
                    _ => unreachable!("drain_barriers 僅存放 DrainDataBarrier"),
                };
                if rx_seq == 0 || processed >= (epoch, rx_seq) || expired {
                    let barrier = self.drain_barriers.pop_front().expect("front 已確認存在");
                    #[cfg(feature = "test-fakes")]
                    {
                        self.witness.current = Some(0);
                        self.witness.current_pre = Some(0);
                    }
                    return Some(MailboxItem::Control(*barrier));
                }
                if let Ok(data) = self.data_rx.try_recv() {
                    return Some(MailboxItem::Data(data));
                }
            }

            if let Some(receipt) = self.stopped.front() {
                if let Ok(data) = self.data_rx.try_recv() {
                    return Some(MailboxItem::Data(data));
                }
                if let Some(index) = self
                    .stash
                    .iter()
                    .position(|ev| dependency_epoch(ev) == Some(receipt.epoch))
                {
                    if let Some(ev) = self.stash.remove(index) {
                        return Some(MailboxItem::Control(*ev));
                    }
                }
                if self
                    .pending_control
                    .as_ref()
                    .is_some_and(|ev| dependency_epoch(ev) == Some(receipt.epoch))
                {
                    if let Some(ev) = self.pending_control.take() {
                        return Some(MailboxItem::Control(*ev));
                    }
                }
                if let Some(index) = self
                    .deferred_control
                    .iter()
                    .position(|ev| dependency_epoch(ev) == Some(receipt.epoch))
                {
                    if let Some(ev) = self.deferred_control.remove(index) {
                        self.return_deferred_capacity();
                        return Some(MailboxItem::Control(*ev));
                    }
                }
                if let Some(receipt) = self.stopped.pop_front() {
                    #[cfg(feature = "test-fakes")]
                    {
                        self.witness.current = self.witness.stopped.pop_front();
                        self.witness.current_pre =
                            self.witness.stopped_pre.pop_front().map(|p| p.same_epoch);
                    }
                    return Some(MailboxItem::Control(ControlEvent::WorkerStopped(receipt)));
                }
            }

            let full_backlog = self.pending_control.is_some()
                && self.stash.len() >= crate::resources::MAILBOX_STASH_MAX
                && self.deferred_control.len() >= self.deferred_control_cap;
            // 有可取訊息時不配置等待訂閱；真的要停放時，仍先訂閱再讀時鐘。
            let ready = !self.safety_rx.raw().is_empty() || !self.data_rx.raw().is_empty()
                || (!full_backlog && !self.control_rx.raw().is_empty());
            let changed = if ready { crossbeam_channel::never() } else { clock.subscribe_changes() };
            let now = clock.mono_ns();
            if deadline.is_some_and(|at| now >= at) {
                return None;
            }
            let wait = deadline.map(|at| Duration::from_nanos(at.saturating_sub(now)));

            #[cfg(feature = "test-fakes")]
            clock.observe_idle_wait("actor-mailbox", wait);
            let control_rx = if self.control_closed {
                crossbeam_channel::never()
            } else {
                self.control_rx.raw().clone()
            };
            let safety_rx = if self.safety_closed {
                crossbeam_channel::never()
            } else {
                self.safety_rx.raw().clone()
            };
            let data_rx = if self.data_closed {
                crossbeam_channel::never()
            } else {
                self.data_rx.raw().clone()
            };
            // 測試決定性（二）：以停放狀態等 lane 就緒（不取出），就緒後回到忙再由下方 select 立即取出。
            #[cfg(feature = "test-fakes")]
            let wait = settle_wait_lanes(
                &safety_rx,
                &data_rx,
                (!full_backlog).then_some(&control_rx),
                self.head_drain_expiry().into_iter().collect(),
                &self.settle_wake,
                &changed,
                &self.state_changes,
                deadline,
                wait,
            );
            let expiry = self.head_drain_expiry().map(|flag| flag.changed.1.clone())
                .unwrap_or_else(crossbeam_channel::never);
            let timeout = wait.map(crossbeam_channel::after).unwrap_or_else(crossbeam_channel::never);
            if full_backlog {
                #[cfg(feature = "test-fakes")]
                if !self.full_backlog_notified {
                    if let Some(notifier) = &self.full_backlog_notifier {
                        if notifier.try_send(()).is_ok() {
                            self.full_backlog_notified = true;
                        }
                    }
                }
                crossbeam_channel::select_biased! {
                    recv(safety_rx) -> safety => match safety.map(|ev| (self.lane_kind(&ev, None), ev)) {
                        Ok((LaneKind::Barrier, ev)) => {
                            #[cfg(feature = "test-fakes")]
                            self.note_lane_recv(true);
                            self.drain_barriers.push_back(ev);
                        }
                        Ok((LaneKind::Stopped, ev)) => {
                            let ControlEvent::WorkerStopped(receipt) = *ev else {
                                unreachable!("LaneKind::Stopped 僅對應 WorkerStopped")
                            };
                            #[cfg(feature = "test-fakes")]
                            { self.note_lane_recv(true); self.note_stopped_push(receipt.epoch); }
                            self.stopped.push_back(receipt);
                        }
                        Ok((_, ev)) => {
                            #[cfg(feature = "test-fakes")]
                            self.note_lane_recv(true);
                            return Some(MailboxItem::Control(*ev));
                        }
                        Err(_) => {
                            self.safety_closed = true;
                            if self.control_closed && self.data_closed { return None; }
                        }
                    },
                    recv(data_rx) -> data => match data {
                        Ok(data) => {
                            self.data_rx.mark_received();
                            return Some(MailboxItem::Data(data));
                        }
                        Err(_) => {
                            self.data_closed = true;
                            if self.control_closed && self.safety_closed { return None; }
                        }
                    },
                    recv(expiry) -> _ => {},
                    recv(changed) -> _ => {},
                    recv(self.state_changes) -> _ => return Some(MailboxItem::Control(ControlEvent::AdmissionChanged)),
                    recv(timeout) -> _ => {}
                }
            } else {
                crossbeam_channel::select_biased! {
                    recv(safety_rx) -> safety => match safety.map(|ev| (self.lane_kind(&ev, None), ev)) {
                        Ok((LaneKind::Barrier, ev)) => {
                            #[cfg(feature = "test-fakes")]
                            self.note_lane_recv(true);
                            self.drain_barriers.push_back(ev);
                        }
                        Ok((LaneKind::Stopped, ev)) => {
                            let ControlEvent::WorkerStopped(receipt) = *ev else {
                                unreachable!("LaneKind::Stopped 僅對應 WorkerStopped")
                            };
                            #[cfg(feature = "test-fakes")]
                            { self.note_lane_recv(true); self.note_stopped_push(receipt.epoch); }
                            self.stopped.push_back(receipt);
                        }
                        Ok((_, ev)) => {
                            #[cfg(feature = "test-fakes")]
                            self.note_lane_recv(true);
                            return Some(MailboxItem::Control(*ev));
                        }
                        Err(_) => {
                            self.safety_closed = true;
                            if self.control_closed && self.data_closed { return None; }
                        }
                    },
                    recv(control_rx) -> control => match control
                        .map(|ev| (self.lane_kind(&ev, Some((processed, current_epoch))), ev))
                    {
                        Ok((LaneKind::Barrier, ev)) => {
                            #[cfg(feature = "test-fakes")]
                            self.note_lane_recv(false);
                            self.drain_barriers.push_back(ev);
                        }
                        Ok((LaneKind::Stopped, ev)) => {
                            let ControlEvent::WorkerStopped(receipt) = *ev else {
                                unreachable!("LaneKind::Stopped 僅對應 WorkerStopped")
                            };
                            #[cfg(feature = "test-fakes")]
                            { self.note_lane_recv(false); self.note_stopped_push(receipt.epoch); }
                            self.stopped.push_back(receipt);
                        }
                        Ok((LaneKind::Dependent, ev)) => {
                            #[cfg(feature = "test-fakes")]
                            {
                                self.note_lane_recv(false);
                                self.witness.current = None; // 依賴暫存事件不追蹤
                                self.witness.current_pre = None;
                            }
                            if self.stash.len() < crate::resources::MAILBOX_STASH_MAX {
                                self.stash.push_back(ev);
                            } else if self.pending_control.is_none() {
                                self.pending_control = Some(ev);
                            } else {
                                self.deferred_control.push_back(ev);
                            }
                        }
                        Ok((LaneKind::Ready, ev)) => {
                            #[cfg(feature = "test-fakes")]
                            self.note_lane_recv(false);
                            return Some(MailboxItem::Control(*ev));
                        }
                        Err(_) => {
                            self.control_closed = true;
                            if self.data_closed && self.safety_closed {
                                return None;
                            }
                        }
                    },
                    recv(data_rx) -> data => match data {
                        Ok(data) => {
                            self.data_rx.mark_received();
                            return Some(MailboxItem::Data(data));
                        }
                        Err(_) => {
                            self.data_closed = true;
                            if self.control_closed && self.safety_closed {
                                return None;
                            }
                        }
                    },
                    recv(expiry) -> _ => {},
                    recv(changed) -> _ => {},
                    recv(self.state_changes) -> _ => return Some(MailboxItem::Control(ControlEvent::AdmissionChanged)),
                    recv(timeout) -> _ => {}
                }
            }
        }
    }

    /// lane 收到的事件要放到哪裡（與修正前 match 的分支順序相同：barrier → 有同 epoch 依賴的 WorkerStopped →
    /// 依賴 RX（只有 control lane 判定，`dependency` 為 `Some`）→ 立即回傳）。
    fn lane_kind(&self, ev: &ControlEvent, dependency: Option<((u64, u64), Option<u64>)>) -> LaneKind {
        match ev {
            ControlEvent::DrainDataBarrier { .. } => LaneKind::Barrier,
            ControlEvent::WorkerStopped(receipt) if self.has_dependency_epoch(receipt.epoch) => LaneKind::Stopped,
            _ if dependency.is_some_and(|(processed, current_epoch)| dependency_waits(ev, processed, current_epoch)) => {
                LaneKind::Dependent
            }
            _ => LaneKind::Ready,
        }
    }

    /// 0.5.3 D1 M2：`deferred_control` 清空時把超過 stash 上限（16 格）的容量還回去。
    ///
    /// 只在清空時歸還、且 16 格以內的容量不動：偶發的少量延伸（≤16 筆）不會每次配置／釋放；超過的部分只在一陣依賴 RX
    /// 的積壓（stash 與 pending 都滿）消化完之後歸還一次，下一陣積壓再依倍增成長。元素是指標（8 bytes），歸還的是佇列
    /// 本身的格子；事件本體在取出時就已釋放。
    fn return_deferred_capacity(&mut self) {
        if self.deferred_control.is_empty() && self.deferred_control.capacity() > crate::resources::MAILBOX_STASH_MAX {
            self.deferred_control.shrink_to_fit();
        }
    }

    fn has_dependency_epoch(&self, epoch: u64) -> bool {
        self.stash
            .iter()
            .any(|ev| dependency_epoch(ev) == Some(epoch))
            || self
                .pending_control
                .as_ref()
                .is_some_and(|ev| dependency_epoch(ev) == Some(epoch))
            || self
                .deferred_control
                .iter()
                .any(|ev| dependency_epoch(ev) == Some(epoch))
    }
    /// J18：正式等待與靜止判定共用隊首屏障，後續屏障不得提前叫醒信箱。
    fn head_drain_expiry(&self) -> Option<Arc<DrainExpiry>> {
        self.drain_barriers.front().and_then(|ev| match &**ev {
            ControlEvent::DrainDataBarrier { expired, .. } => Some(Arc::clone(expired)),
            _ => None,
        })
    }

}

/// 測試決定性（二）：actor 在 mailbox 阻塞等待前停放；期限＝最近的 timer／tick，述詞＝任一 lane 非空或 drain
/// barrier 已逾時。只等就緒、不取出：就緒後回到忙，回傳零等待讓呼叫端的 select 立即取出。目前執行緒沒有綁定
/// 單位時維持原本的等待。
#[cfg(feature = "test-fakes")]
fn settle_wait_lanes(
    safety: &Receiver<Box<ControlEvent>>,
    data: &Receiver<DataEvent>,
    control: Option<&Receiver<Box<ControlEvent>>>,
    expiry: Vec<Arc<DrainExpiry>>,
    wake: &(Sender<()>, Receiver<()>),
    changed: &Receiver<()>,
    state_changes: &Receiver<()>,
    deadline: Option<Mono>,
    wait: Option<Duration>,
) -> Option<Duration> {
    use sw_pal::fakes::settle::{bound, park, ParkSpec};
    if !bound() {
        return wait;
    }
    let (s, d, c) = (safety.clone(), data.clone(), control.cloned());
    let state_pending = state_changes.clone();
    let expiry_changed: Vec<_> = expiry.iter().map(|flag| flag.changed.1.clone()).collect();
    let mut spec = ParkSpec::new("actor mailbox").pending(move || {
        !state_pending.is_empty()
            || !s.is_empty()
            || !d.is_empty()
            || c.as_ref().is_some_and(|c| !c.is_empty())
            || expiry
                .iter()
                .any(|flag| flag.load(std::sync::atomic::Ordering::Acquire))
    });
    if let Some(at) = deadline {
        let poke = wake.0.clone();
        spec = spec.wake_at(at).poke(move || {
            let _ = poke.try_send(());
        });
    }
    let park = park(spec);
    let mut select = crossbeam_channel::Select::new();
    select.recv(safety);
    select.recv(data);
    if let Some(control) = control {
        select.recv(control);
    }
    select.recv(&wake.1);
    select.recv(changed);
    select.recv(state_changes);
    for changed in &expiry_changed { select.recv(changed); }
    match wait { Some(wait) => { let _ = select.ready_timeout(wait); }, None => { select.ready(); } }
    drop(park);
    // 戳記只用來提前醒來；醒來後由呼叫端重新判定期限。
    let _ = wake.1.try_recv();
    Some(Duration::ZERO)
}

/// lane 事件的去處（[`Mailbox::lane_kind`]）。
enum LaneKind {
    Barrier,
    Stopped,
    Dependent,
    Ready,
}

fn dependency_epoch(ev: &ControlEvent) -> Option<u64> {
    match ev {
        ControlEvent::OpFinished {
            epoch,
            after_rx_seq: Some(_),
            ..
        }
        | ControlEvent::LoginFinished {
            epoch,
            after_rx_seq: Some(_),
            ..
        } => Some(*epoch),
        _ => None,
    }
}

fn dependency(ev: &ControlEvent) -> Option<(u64, u64)> {
    match ev {
        ControlEvent::OpFinished {
            epoch,
            after_rx_seq: Some(rx_seq),
            ..
        }
        | ControlEvent::LoginFinished {
            epoch,
            after_rx_seq: Some(rx_seq),
            ..
        } => Some((*epoch, *rx_seq)),
        _ => None,
    }
}

fn dependency_ready(ev: &ControlEvent, processed: (u64, u64), current_epoch: Option<u64>) -> bool {
    let Some((epoch, rx_seq)) = dependency(ev) else {
        return true;
    };
    rx_seq == 0 || current_epoch != Some(epoch) || processed >= (epoch, rx_seq)
}

fn dependency_waits(ev: &ControlEvent, processed: (u64, u64), current_epoch: Option<u64>) -> bool {
    dependency(ev).is_some() && !dependency_ready(ev, processed, current_epoch)
}

#[cfg(all(test, feature = "test-fakes"))]
mod idle_deadline_tests {
    use super::*;
    use sw_pal::fakes::clock::FakeClock;
    const GUARD: Duration = Duration::from_secs(30);

    #[test]
    fn j18_only_head_barrier_can_wake_settle_or_native_wait() {
        use sw_pal::fakes::settle::SettleTracker;
        for tracked in [false, true] {
            let tracker = SettleTracker::new();
            let unit = tracker.unit("J18 信箱");
            let clock = FakeClock::at(0, 0);
            let waits = clock.subscribe_idle_waits();
            let mut mailbox = Mailbox::new(4, 4);
            let safety = mailbox.safety_sender();
            let flags: Vec<_> = (0..2).map(|_| Arc::new(DrainExpiry::new())).collect();
            for (i, flag) in flags.iter().enumerate() {
                let (reply, _rx) = crossbeam_channel::bounded(1);
                mailbox.drain_barriers.push_back(Box::new(ControlEvent::DrainDataBarrier {
                    epoch: 1, rx_seq: i as u64 + 1, reply, expired: flag.clone(),
                }));
            }
            let (done, finished) = crossbeam_channel::bounded(2);
            let actor = std::thread::spawn(move || {
                let _bound = tracked.then(|| unit.bind());
                for _ in 0..2 {
                    let item = mailbox.recv_next((1, 0), Some(1), None, &*clock);
                    done.send(match item {
                        Some(MailboxItem::Control(ControlEvent::DrainDataBarrier { rx_seq, .. })) => rx_seq,
                        _ => 0,
                    }).unwrap();
                }
            });
            waits.recv_timeout(GUARD).unwrap();
            flags[1].store(true, std::sync::atomic::Ordering::Release);
            let extra = waits.recv_timeout(Duration::from_millis(100));
            let settled = !tracked || (extra.is_err() && tracker.wait_settled(&|| 0, Duration::from_millis(100)).is_ok());
            let premature = finished.try_recv();
            flags[0].store(true, std::sync::atomic::Ordering::Release);
            let first = finished.recv_timeout(GUARD).unwrap();
            let second = finished.recv_timeout(GUARD).unwrap();
            actor.join().unwrap();
            drop(safety);
            assert!(extra.is_err(), "J18：不得訂閱非隊首屏障 tracked={tracked}");
            assert!(settled, "J18：非隊首到期後仍須能靜止");
            assert!(premature.is_err());
            assert_eq!((first, second), (1, 2));
        }
    }

    // J9：同一等待入口接收 actor 已選好的最早期限；假時鐘到期即返回。
    fn deadline(name: &str, ns: u64) {
        let clock = FakeClock::at(0, 0);
        let waits = clock.subscribe_idle_waits();
        let c = clock.clone();
        let (done, rx) = crossbeam_channel::bounded(1);
        let mut mailbox = Mailbox::new(4, 4);
        let control = mailbox.control_sender();
        let j = std::thread::spawn(move || {
            done.send(mailbox.recv_next((0, 0), None, Some(ns), &*c).is_none()).unwrap();
        });
        let (_, timeout) = waits.recv_timeout(GUARD).unwrap();
        clock.advance(Duration::from_nanos(ns));
        assert!(rx.recv_timeout(GUARD).unwrap(), "{name} 到期必須返回");
        j.join().unwrap();
        drop(control);
        assert_eq!(timeout, Some(Duration::from_nanos(ns)), "{name} 不可切成 50 ms");
    }
    #[test]
    fn j9_login_deadline() { deadline("登入", 9_000_000_000); }
    #[test]
    fn j9_quiet_deadline() { deadline("靜置", 200_000_000); }
    #[test]
    fn j9_lease_deadline() { deadline("lease", 3_000_000_000); }
    #[test]
    fn j9_stop_budget_deadline() { deadline("停止", 2_000_000_000); }
    #[test]
    fn j9_tick_deadline_is_unchanged() { deadline("Tick", 1_000_000_000); }
    #[test]
    fn j9_mailbox_without_deadline_waits_only_for_message() {
        let clock = FakeClock::at(0, 0);
        let waits = clock.subscribe_idle_waits();
        let c = clock.clone();
        let mut mailbox = Mailbox::new(4, 4);
        let control = mailbox.control_sender();
        let j = std::thread::spawn(move || mailbox.recv_next((0, 0), None, None, &*c).is_some());
        let (_, timeout) = waits.recv_timeout(GUARD).unwrap();
        control.send(ControlEvent::Tick).unwrap();
        assert!(j.join().unwrap());
        assert_eq!(timeout, None, "J9：沒有期限不可定時醒來");
    }
}
