//! P5-T11：sans-IO `SessionCore` 狀態機。
//!
//! 型別與公開簽章依 `docs/rust-refactor/plans/06-slice21-daemon-core.md` Task 11「Produces」與 Task 0 骨架凍結；
//! 事件處理只更新 session 狀態並產生效果，I/O 由 actor executor 執行。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

use indexmap::IndexMap;
use sw_pal::traits::{DevicePath, PalError, SerialConfig, SysEnv};
use sw_proto::config_types::SessionProfile;
use sw_proto::constants::{HUMAN_ACTIVE_WINDOW_S, PASSTHROUGH_READY_QUIET_S};
use sw_proto::pycompat::{clean_text, py_round, strftime_local, uuid4_dashed, uuid4_hex, PyErr};
use sw_proto::pydict;
use sw_proto::pyjson::{PyDict, PyInt, PyValue};
use sw_proto::pyre::PyRegex;

use crate::admission::AdmissionTicket;
use crate::arbiter::{
    CmdOutcome, CommandRegistry, QueuedCommand, RunDecision, SessionQueue, SubmitOrigin, SubmitReq,
};
use crate::capture::{AgentLogCapture, BackgroundCapture, CaptureEnv, BG_CAPTURE_MAX_BYTES};
use crate::deferred::InvalidateReason;
use crate::drain::{StopId, StopKind, StopOp, WorkerStoppedReceipt};
use crate::file_transfer::FileTransferRequest;
use crate::generations::{EpochAllocator, Generations};
use crate::human_console::human_tx::HumanTxTag;
use crate::human_console::out_ring::OutItem;
use crate::lease::{InteractiveLease, Tombstones};
use crate::login_fsm::{choose_login_plan, LoginPlan};
use crate::mailbox::{
    ControlEvent, DataEvent, DetachReason, MailboxItem, OpenFailure, OpenedBridge, Reply,
    TimerEvent,
};
use crate::op_runner::{
    encode_interactive_payload, reject_reason, self_test_probe_payload, OpOutcome, OpSpec,
};
use crate::quiet_gate::{
    boot_quiet_blocks_probe, existing_bridge_probe_blocked, is_reboot_command, QuietState,
    QuietTransition,
};
use crate::self_test::{NeedProbe, SelfTestBase, SelfTestCtx, SelfTestProbes};
use crate::session_auth::{credentials_declared_but_unresolved, resolve_session_auth};
use crate::state_store::{ReleasedRow, StateDelta};
use crate::template_patterns::{shared_or_never, TemplatePatterns};
use crate::tx_writer::{Fence, FenceReject, FlashMode, OpId, TxPermit, TX_LEDGER_LIVE_MAX};
use crate::uart_bridge::RxShared;
use crate::wal::WalWriter;
use crate::Mono;

/// P6 Task 6：human console 狀態機（分檔，見 `session_core/console.rs`）。
mod console;
/// P8 Task 6：`file.push`／`file.pull` 的閘門、前景槽與結果收斂（分檔，見 `session_core/file_xfer.rs`）。
mod file_xfer;
#[cfg(feature = "test-fakes")]
pub use console::ConsoleInputClassificationProbe;
/// P8 Task 8：FLASHING 仲裁（分檔，見 `session_core/flash.rs`）。
mod flash;
/// P6 Task 7：interactive lease 差量（分檔，見 `session_core/lease_p6.rs`）。
mod lease_p6;
/// issue 364（BC-27）：人機仲裁閘門（分檔，見 `session_core/human_gate.rs`）。
mod human_gate;
/// issue 171：狀態與閘門的記錄視圖（分檔，見 `session_core/log_view.rs`）。
mod log_view;
pub use human_gate::{HUMAN_GATE_IDLE_WAIT_NS, HUMAN_GATE_TOTAL_CAP_NS};

/// P8 Task 8：flash 認線 probe 的身分（FlashCoordinator 單調遞增配號；`TxPermit.probe_id` 與 `FlashMode::Probe` 共用）。
pub type ProbeId = u64;

/// 交接嘗試期間的 actor 事件暫存上限；滿載時回壓至 admission 凍結結束。
const HANDOFF_DEFERRED_EVENTS_MAX: usize = 1024;
/// S2-PAR-wp510r R4（設計 C4）：W6 等 offer 時的補收週期（`TimerEvent::CustodyPoll`）。
const CUSTODY_POLL_INTERVAL_NS: Mono = 500_000_000;

/// 只讀 manager 的裝置與綁定事實；在事件實際套用（含凍結重播）時查詢。
type DeviceDeliveryValidator = Arc<dyn Fn(&str, &str, u64) -> bool + Send + Sync>;

/// P8 Task 8：`FlashSyncProbeStart`／`FlashSyncMatched` 的拒絕原因（09 計畫 Task 8 狀態轉移表）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlashReject {
    /// profile 為 command_capable（非 flash 候選）。
    CommandCapable,
    /// 狀態不在 {READY, ATTACHED}。
    BadState(SessionState),
    /// RELEASED 轉移中的競態（release 已登記但尚未離開候選態）。
    Released,
    /// recovering 旗標為真。
    Recovering,
    /// Two-Phase Drain 進行中。
    DrainInProgress,
    /// 前景槽占用（SC-14）。
    ForegroundBusy,
    /// 已有 probe 或 FLASHING（fence `flash_mode != Off`）。
    FlashAlreadyActive,
    /// `FlashSyncMatched` 的 probe_id 與目前 `Probe(id)` 不符。
    ProbeMismatch,
    /// S2-PAR-wp510r R6（G-6）：by_id 的 handle 尚未確認關閉——退休 bridge 排空中或已登記未確認關閉集合（Python
    /// `_draining_by_ids`：`collect_flash_candidates_and_mark` 略過、`enter_flashing` 回 SESSION_RECOVERING，
    /// `origin/main:sw_core/session_manager.py:3282-3288`、`:3317-3326`）。
    ByIdDraining,
}

/// P8 Task 8：probe 授權（`epoch`＝授權當下的 `active_epoch`，TX permit 須帶同一 epoch）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeGrant {
    pub epoch: u64,
    pub probe_id: ProbeId,
}

/// P8 Task 8：flash 事件的回覆通道（P5 `Reply` 固定為 `Result<PyDict, PyErr>`，故另立；容量由呼叫端決定，actor 以
/// `try_send` 回覆、永不阻塞）。
pub type FlashReply<T> = crossbeam_channel::Sender<T>;

/// daemon stderr／state.json 相關通知（Task 0 骨架型別）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManagerNote {
    /// 全域 background capture 淘汰到其他 session（manager 以 COM 解析擁有者後送 `EvictCapture`；審查 F28）。
    EvictCapture {
        com: String,
        cmd_id: String,
    },
    SessionReady {
        sid: String,
        /// 由 attach 登入 run 本身到 READY（Python `_attach_by_id_dynamic` 的 sticky 寫入點；reprobe／passthrough
        /// 安靜升 READY／reboot recovery 為 false，審查 F65）。
        via_attach: bool,
    },
    SessionDetached {
        sid: String,
        reason: Option<String>,
    },
    StickyCandidate {
        sid: String,
        by_id: String,
        profile: String,
        real_path: String,
    },
    InteractiveOpened {
        sid: String,
        interactive_id: String,
    },
    InteractiveClosed {
        interactive_id: String,
    },
    /// P7 Task 0（08 §0.3）：請 manager 對 `by_id` 排 attach（依 06 T16 inflight 去重；Task 5 reprobe 使用）。
    RequestAttach {
        by_id: String,
    },
}

/// BC-50：只有 schema 不允許空值的執行期純量；不持有動態字串、capture 或完整公開快照。
#[derive(Clone, Copy)]
pub(crate) struct SessionListStatus {
    pub state: SessionState,
    pub bridge_generation: u64,
    pub recovering: bool,
    pub foreground_busy: bool,
    pub console_count: usize,
    pub reprobe_attempts: u32,
    pub reprobe_exhausted: bool,
    pub ready_reconfirm_pending: bool,
    pub ready_reconfirm_failed: bool,
    pub outstanding_commands: usize,
    pub activity_classification: &'static str,
    pub drain_stalled: bool,
}

/// session 狀態（02 §6.1 `state` 欄位）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    Detached,
    Attaching,
    Attached,
    Ready,
    Recovering,
    Released,
    Flashing,
}

impl SessionState {
    pub fn as_str(&self) -> &'static str {
        match self {
            SessionState::Detached => "DETACHED",
            SessionState::Attaching => "ATTACHING",
            SessionState::Attached => "ATTACHED",
            SessionState::Ready => "READY",
            SessionState::Recovering => "RECOVERING",
            SessionState::Released => "RELEASED",
            SessionState::Flashing => "FLASHING",
        }
    }
}

/// 進入 `SessionCore` 的請求（RPC 分派後的內部表示）。
#[derive(Clone, Debug)]
pub enum SessionRequest {
    GetState,
    Activity,
    Submit(SubmitReq),
    Release {
        source: String,
        reason: PyValue,
    },
    DeviceAttach {
        force: bool,
    },
    /// S2-PAR-wp510r R5：manager 的 `device.attach` 路由（G-8、P8-3786805-1）。`device` 為 manager 在鎖內取得的裝置快照
    /// （real_path；`None`＝不在線），actor 以此判斷在線（Python `attach_device` 讀 `self._devices`，
    /// `origin/main:sw_core/session_manager.py:3422-3423`、`:3482-3488`）；`selector` 為呼叫者原 selector（`None`＝以 COM
    /// 回顯），OD-63 佔位的回應帶原 selector（`:3423`、`:3448-3453`、`:3510-3526`）。T14 分類同 `DeviceAttach`（Request；
    /// Pending／Permanent 由 RPC admission 拒絕，已入列者回 `handoff_frozen`）。
    DeviceAttachRouted {
        force: bool,
        selector: Option<String>,
        device: Option<String>,
    },
    SessionAttach,
    Recover {
        timeout_s: f64,
        force: bool,
    },
    Clear,
    /// 內部 DETACHED-rebind：先發布 actor binding，manager 完成 handle 保管移交後提交；RPC 改綁使用 `BindWithAck`。
    Bind {
        by_id: String,
    },
    InteractiveOpen {
        owner: String,
        timeout_s: f64,
        command: String,
        allow_attached: bool,
    },
    InteractiveSend {
        interactive_id: String,
        data: String,
        encoding: String,
    },
    InteractiveStatus {
        interactive_id: String,
        screen_chars: i128,
    },
    InteractiveClose {
        interactive_id: String,
    },
    SelfTest {
        timeout_s: f64,
        strict_human_lock: bool,
    },
    LogStart,
    LogStop,
    LogStatus,
    ResultTail {
        cmd_id: String,
        from_chunk: i128,
        limit: i128,
    },
    /// 只查本 session 的 background capture（Python `get_background_result` 的單 session 部分；
    /// 查無回 CMD_NOT_FOUND、不走登錄表 fallback，審查 F76）。
    BackgroundResult {
        cmd_id: String,
        from_chunk: i128,
        limit: i128,
    },
    CancelQueued {
        cmd_id: String,
    },
    /// P6 增補 #9（07 Task 10）：`pty` 為 RPC thread 預建 PTY 的資料（實際 `PtyPair` 留在 executor）。
    ConsoleAttach {
        label: Option<String>,
        pty: Option<PtyInfo>,
    },
    /// P6 增補 #9。
    ConsoleDetach {
        client_id: String,
    },
    /// P6 增補 #9。
    ConsoleList,
    /// 離線套用 catalog 時一併更新 self-test 建議來源，不影響實體化的 profile。
    SetSuggestionTemplates {
        templates: Arc<Vec<sw_proto::config_types::ProfileTemplate>>,
    },
    /// P5-T16：manager 的 profile 再解析（#181 `_rematerialize_profile_locked`）：無 bridge 時原地換 template，
    /// `session_id` 依新 `profile_name` 重算；有 bridge 或 drain 中回 `SESSION_RECOVERING`（manager 不在此時呼叫）。
    SetProfile {
        profile: SessionProfile,
        profile_source: String,
    },
    /// `alias.set`（Python `set_alias_for_session`）：任何狀態皆原地更新 profile 的 alias，回套用後的活 session
    /// （sol-backfill p5 #3：manager 鏡像與 actor 回應須一致）。
    SetAlias {
        alias: String,
    },
    /// bind 等待舊 by_id 的 attach op 逾時（#26；Python `bind_session` 直接寫活 session）：state RECOVERING、
    /// `drain_stalled=true`、`drain_timeout_epoch=epoch`，回 SESSION_RECOVERING 回應（審查 F64）。
    MarkAttachStalled {
        /// 查詢快照成功時沿用當時 generation；查詢失敗時由 actor 讀取目前 generation。
        epoch: Option<u64>,
    },
    /// S2-PAR-wp510r R3（設計 §3.1.6 T-1；SPEC-GAP 2 的處理）：release 的首次期限（RPC 進入時刻 +3000 ms，實時）
    /// 已到而 actor 尚未回覆。由 manager 的 release RPC 執行緒送出（Python `release_device` 在取得 manager lock 前起算
    /// 期限並以實時等待作業 `done`，`origin/main:sw_core/session_manager.py:3117-3124`、`:3188-3204`）；actor 只在 T-1
    /// 等待（有 retired drain）時，以等同自身 `DrainTimeout` 的方式回 DRAIN_STALLED（`mark_drain_timeout`，冪等）。
    /// 正式環境 actor 時鐘即實時，兩者同時到期；測試 rig 的 FakeClock 不自行推進時由此通知收尾。
    /// T14 分類：Request（bypass），Open／Pending／Permanent 皆處理；只回覆既有 release waiter，不啟動新工作。
    ///
    /// 編排者 2026-11-11 SPEC-GAP 2 裁決：通知帶被等待對象的身分（release 停止的 `stop_id`）與首次期限 `deadline`
    /// （由 RPC 進入時建立，並以 `WaitAck::Release` 告知 RPC 執行緒）；actor 只結算目前仍在等、身分與期限都相符的那一筆，重複或
    /// 過期的通知不產生效果。actor 自己的期限計時器保留，兩者誰先到都只結算一次（`mark_drain_timeout` 冪等）。
    ReleaseDeadlineElapsed {
        stop_id: StopId,
        deadline: std::time::Instant,
    },
    /// 同 `ReleaseDeadlineElapsed`，作用於 BindWait（`WaitAck::Bind` 的 `id`）：期限到仍在等即回 SESSION_RECOVERING＋
    /// stalled（`bind_wait_timeout`，已結算者冪等）。T14 分類同上。
    BindDeadlineElapsed {
        id: u64,
    },
    /// 同 `Release`，另於受理（加入或建立 release 停止）後以 `ack` 回報 `WaitAck::Release`（SPEC-GAP 2 的身分與首次
    /// 期限），供 RPC 執行緒以實時到期通知。manager 的 `device.release` 一律經此送出。
    ReleaseWithAck {
        source: String,
        reason: PyValue,
        ack: crossbeam_channel::Sender<crate::mailbox::WaitAck>,
        /// 從 RPC 進入時刻起算的絕對期限；直接送入 actor 的測試／內部請求可留空。
        deadline: Option<std::time::Instant>,
    },
    /// 同 `Bind`，另於建立 BindWait 時以 `ack` 回報 `WaitAck::Bind`。manager 的 `session.bind` 一律經此送出；
    /// `opening_token` 是一般開埠的帳本紀錄時，actor 以 `ClaimForStop` 取消並等待終態。T14 分類仍為 Request bypass。
    BindWithAck {
        by_id: String,
        ack: crossbeam_channel::Sender<crate::mailbox::WaitAck>,
        opening_token: Option<u64>,
    },
    /// manager 的改綁請求另外取得實際舊 hub 的關閉回條，不使用 RPC 事前快照。
    BindWithConsoleAck {
        by_id: String,
        ack: crossbeam_channel::Sender<crate::mailbox::WaitAck>,
        opening_token: Option<u64>,
        receipt: crossbeam_channel::Sender<Option<Arc<crate::session_manager::ConsoleRetirement>>>,
    },
    /// S2-PAR-wp510r R3（設計 C7、§3.1.4 W6 協定的同步接受）：manager 把預開 handle（帳本紀錄 `token`）交給既有 session
    /// 之前先同步詢問。actor 可接受時（by_id 相符、非 RELEASED、無停止、無 bridge、無其他保管在途）記下
    /// `external_attach{token}` 並發 `Effect::ClaimOffered` 把紀錄轉為本 session 所有，`open_now` 時立即以
    /// `ClaimCustody` 開埠；否則回 `ok:false`，紀錄不動（由 manager 收尾）。T14 分類：Request（bypass）；Pending／
    /// Permanent 下拒絕（不啟動新工作）。
    AcceptCustody {
        token: u64,
        by_id: String,
        real_path: String,
        open_now: bool,
    },
    /// S2-PAR-wp510r R4（設計 §3.1.4 W6 第 1 步、C7）：W6 worker（#181 再解析、既有 session 接手 parked）在開埠或認領
    /// 之前先同步詢問。actor 可接受時（條件同 `AcceptCustody`）記下 `external_attach{token}` 並開始等 offer
    /// （`CustodyOffer`；送不出去時由 `CustodyPoll` 計時器補收），不改 state、不開埠；之後的停止以 `ClaimForStop{token}`
    /// 收尾（紀錄尚未登記時寫入 tombstone，worker 登記即中止）。拒絕時回 `ok:false`，worker 不開埠、不認領。T14 分類：
    /// Request（bypass）；Pending／Permanent 下拒絕（不啟動新工作）。
    BeginExternalAttach {
        token: u64,
        by_id: String,
        real_path: String,
    },
    /// 同 `ControlEvent::DeviceAttached`，但經請求通道並回覆套用後的活 session（bind 改綁到在線裝置時，
    /// Python 於回覆前即 ATTACHING＋`last_error=None`；審查 F70）。
    DeviceOnline {
        by_id: String,
        real_path: String,
        bind_gen: u64,
    },
    /// P8 Task 6：`file.push`／`file.pull`（RPC 層已轉型；閘門、lease、前景槽在 actor 內原子判定）。
    FileTransfer(FileTransferRequest),
    /// P8 Task 14：RPC 等待逾時後，仍由實際傳輸 pending op 持有 admission ticket。
    FileTransferAdmitted {
        req: FileTransferRequest,
        admission: Arc<AdmissionTicket>,
    },
    /// 只供測試（test-fakes）：直接設定狀態（FLASHING／RECOVERING 等無法由 RPC 到達者；Task 16 `force_session_state`）。
    #[cfg(feature = "test-fakes")]
    ForceStateForTest(SessionState),
    /// 只供測試（test-fakes）：佇列長度 `{len, physical_len}`（審查 F74：RPC cancel 的實體移除）。
    #[cfg(feature = "test-fakes")]
    QueueLensForTest,
    /// 只供測試（test-fakes）：查詢 retired drains 的 epoch 列表。
    #[cfg(feature = "test-fakes")]
    RetiredDrainsForTest,
    /// 只供測試（test-fakes）：替換 USB busid 解析結果，驗證 BC-21 的平台提示。
    #[cfg(feature = "test-fakes")]
    SetUsbBusidForTest(Option<String>),
    /// U7：只在測試送出通知，走正式 executor 與有界 control lane。
    #[cfg(feature = "test-fakes")]
    EmitSessionEventForTest,
    /// 只供測試（test-fakes）：查詢 passive witness 與 writer 結算屏障。
    #[cfg(feature = "test-fakes")]
    PassiveTransportSnapshotForTest,
}

/// `SessionCore::on_event` 的輸出效果；由 actor executor 執行（sans-IO）。
pub enum Effect {
    Reply(Reply, Result<PyDict, PyErr>),
    /// 綁定請求與內部關閉回條配對；不改變對外 RPC 回應。
    WatchBindConsole {
        reply: Reply,
        receipt: crossbeam_channel::Sender<Option<Arc<crate::session_manager::ConsoleRetirement>>>,
    },
    /// actor 已套用的綁定事實；先於 RPC 回覆同步 manager，回覆逾時也不撤銷。
    /// T14：只同步既成事實與撤銷舊義務，Open／Pending／Permanent 均執行，不啟動 I/O。
    PublishBinding {
        by_id: String,
        bind_gen: u64,
    },
    /// 成功開啟的 worker 交由 actor executor 持有，供後續依 epoch drain。
    AdoptBridge {
        epoch: u64,
        worker: crate::uart_bridge::IoWorker,
        real_path: String,
    },
    OpenBridge {
        dev: DevicePath,
        cfg: SerialConfig,
        precheck_holders: bool,
        password_regex: Option<Arc<PyRegex>>,
        unlock_env: Option<String>,
    },
    /// 交 manager 依 Python `_spawn_attach` 重新 attach（開埠前再解析 pin／fallback 偵測）；
    /// manager 完成後以 `DeviceAttached` 回送（審查 F61／F62）。
    Reattach {
        by_id: String,
        real_path: String,
    },
    /// L3：明確 attach 的未交付 handle 已確認關閉；保留原 RPC，重新解析時可沿用尚未撤銷的 RELEASED 保護列。
    RetryProfileAttach { by_id: String },
    /// S2-PAR-wp510r R3（設計 §3.1.4 W2／W3）：出生即接管或 `AcceptCustody` 之後的開埠：開埠工作以 `token` 認領本
    /// session 的帳本紀錄（`Held` → `Taken{OpenJob}`），在 adopt 提交點（manager 鎖內）看到取消就關閉而不接手
    /// （`OpenFailure::Cancelled`，另送 `CustodyTerminal`）。紀錄已轉 Closing、已有取消或不存在時不開埠
    /// （`OpenFailure::CloseBlocked`）。新 actor 以啟動效果送出（不依賴訊息，DR-1 a）。T14 分類：新工作的 OpenBridge。
    ClaimCustody {
        token: u64,
        dev: DevicePath,
        cfg: SerialConfig,
        password_regex: Option<Arc<PyRegex>>,
        unlock_env: Option<String>,
    },
    /// S2-PAR-wp510r R3（設計 C5、C6）：停止（release、bind、shutdown、clear、拔除、改指）作用於本 session 的帳本紀錄：
    /// `Held` 轉 Closing 交關閉工作者，`Taken` 寫入取消標記，executor 以立即回饋 `CustodyClaimed` 回報結果。
    /// `release_deadline`（實時）為首次 release 的絕對期限，寫入紀錄的 `release_deadline`（之後的 release 沿用）。
    /// T14 分類：資源收尾，Open／Pending／Permanent 皆執行。
    ClaimForStop {
        token: u64,
        cancel: crate::custody::CustodyCancel,
        release_deadline: Option<std::time::Instant>,
    },
    /// S2-PAR-wp510r R3：`AcceptCustody` 接受後，executor 在 manager 鎖內把 `token` 的紀錄轉為本 session 所有
    /// （parked 以 C1′ 同 token 認領給本 session 的開埠工作）。T14 分類：資源收尾（只改帳本歸屬，不開埠）。
    ClaimOffered {
        token: u64,
    },
    BeginDrain {
        stop_id: StopId,
        epoch: u64,
    },
    StartLogin {
        epoch: u64,
        fsm_gen: u64,
        plan: LoginPlan,
    },
    StartOp {
        grant: OpGrant,
        spec: OpSpec,
    },
    Schedule {
        at: Mono,
        ev: TimerEvent,
    },
    WalMeta {
        cmd_id: Option<String>,
        meta: PyDict,
    },
    Persist {
        commit_id: u64,
        delta: StateDelta,
    },
    Notify(ManagerNote),
    /// daemon stderr WARNING（GAP-G-01 模板）。
    Warn(String),
    SessionEvent(&'static str),
    /// 首次排入即固定通知決定；即使前方事件尚未保存，也不延後到交付時才決定。
    PrepareSessionEvent(&'static str),
    /// R1-F8：op 終態處理點產生；executor 只對現行 worker epoch 呼叫 `tx().settle`（非阻塞）。
    SettleTx {
        epoch: u64,
        op_id: OpId,
    },
    /// P6 增補 #10：送往某 console 的出向資料（hub `try_send`，Display 滿載丟棄）。
    ConsoleOut {
        client_id: String,
        item: OutItem,
    },
    /// issue 484：輸入世代已改變並發布（`input_epoch_pub`）；喚醒 console hub 一次，讓它在下一輪等待之前重新取快照。
    /// 沒有 hub 的平台或組態忽略。
    WakeConsoleHub,
    /// P6 增補 #10：關閉單一 console（channel 滿時走 `HubCritical`）。
    ConsoleClose {
        client_id: String,
    },
    /// P6 增補 #10：release 時關閉全部 console。
    ConsoleCloseAll,
    /// issue 393 O3/O4：DUT 移除時撤銷 serial console 的重開資格並釋放 handle。
    ConsoleStopSerial,
    /// issue 329（BC-39 L1）：release 時關閉 `keep` 以外的全部 console；`keep` 為外部仍開著（或掃描失敗而不知道）的
    /// PTY console，fd、路徑與 client id 不變。close 世代照 `ConsoleCloseAll` 遞增。沒有任何保留時仍送 `ConsoleCloseAll`。
    ConsoleCloseAllExcept {
        keep: Vec<String>,
    },
    /// issue 329（BC-39 L3）：收回 release 保留的 console 時，請 hub 讀完各 console 當下可讀的輸入後在 data lane 送
    /// `DataEvent::ConsoleInputBarrier{token}`（hub critical 旁路，永不阻塞）；沒有 hub 或 hub 已結束時 executor 直接送該事件。
    ConsoleInputBarrier {
        token: u64,
    },
    /// P6 增補 #10（07 Task 10）：executor 把 `pending_pty[token]` 交給 hub（`HubCmd::AdoptPty`）。
    ConsoleAdopt {
        token: u64,
        client_id: String,
        client_lifetime: u64,
        label: String,
        /// 成功 handoff 後可供已逾時 handler 回傳的同一份 RPC 結果；哨兵沒有呼叫端。
        response: Option<PyDict>,
    },
    /// P6 增補 #10：executor drop `pending_pty[token]`。
    ConsoleDiscard {
        token: u64,
    },
    /// P6 增補 #10（07 D-15）：交給 human TX pump（`try_send`）。
    HumanTx {
        tag: HumanTxTag,
        permit: TxPermit,
        payload: Vec<u8>,
    },
    /// P6 增補 #10（07 Task 7）：全域 `interactive_id → session_id` 索引；同批 Effects 中一律排在 `Reply` 之前。
    LeaseIndex(LeaseIndexOp),
    /// S2-PAR-wp510r R1: 輪詢保管帳本終態與 offer。R4：executor 在 manager 鎖內查詢，紀錄已是本 session 的 `Held` 就以
    /// 立即回饋補送 `CustodyOffer`，已轉 CloseFailed 或已移除且有終態／tombstone 就補送 `CustodyTerminal`；不改帳本。
    /// T14 分類：資源收尾，Open／Pending／Permanent 皆執行。
    PollCustody {
        tokens: Vec<u64>,
    },
    /// S2-PAR-wp510r 第 15 項（設計 §3.1.4 release「`ClaimForStop{by_id, Release}`」；擁有者 2026-11-11「wp510r release 等待
    /// 改為 actor 主導」）：release 在 actor 執行緒上、manager 鎖內處理 `by_id` 上的在途作業與帳本紀錄（包括自身 owner）
    /// （parked 轉 Closing 並加入 watcher、在途作業寫入取消、別人的 Closing 只加入 watcher），以立即回饋 `ReleaseClaimed`
    /// 回報要等待的 token 與首次期限。`release_deadline`（實時）為本次 release 的候選首次期限；紀錄或作業已有期限者沿用。
    /// T14 分類：資源收尾，Open／Pending／Permanent 皆執行。
    ClaimByIdForRelease {
        by_id: String,
        release_deadline: std::time::Instant,
    },
    /// S2-PAR-wp510r R5（設計 §3.1.4 W1 第 2 步、D3）：OD-63 佔位的 `device.attach` 先準備交接用的 attach worker（建立執行緒、
    /// 不開埠）。executor 預配帳本 token、把 worker 存入 `prepared`，以立即回饋 `HandoffWorkerPrepared` 回報；建立失敗時
    /// 告警（含 by_id）並回報錯誤，不開埠、不改狀態。T14 分類：新工作（Pending／Permanent 不發出）。
    PrepareHandoffWorker,
    /// S2-PAR-wp510r R5（設計 §3.1.4 W1 第 3 步；對應設計的 `OpenBridge{mode: PlaceholderRaw}`）：佔位 Raw 開埠。開埠工作以
    /// 預配的 `token` 登記 `Opening{PlaceholderOpen}`（C1 閘門）→ 預掃 holder（`precheck_holders`）→ `open_exclusive`
    /// （佔位 profile 的 UART 設定）→ 提交點（manager 鎖內）有取消就關閉、否則存回 `Held{Session}`，以 `PlaceholderOpened`
    /// 回報。T14 分類：新工作（Pending／Permanent 不發出）。
    OpenPlaceholderRaw {
        token: u64,
        dev: DevicePath,
        cfg: SerialConfig,
        precheck_holders: bool,
    },
    /// S2-PAR-wp510r R5（設計 §3.1.4 W1 第 5 步）：在佔位 actor 執行緒上、manager 鎖內一次完成退休（驗證沒有 stopping 或
    /// 凍結、Entry 仍是本 actor、裝置路徑未變、紀錄未取消 → 移除佔位、設 `pending_com`、紀錄改歸交接 worker），鎖外落盤並
    /// 放行 worker；結果以立即回饋 `RetireResult` 回報。T14 分類：新工作（凍結時 executor 不退休、改關閉）。
    /// `real_path` 為本次開埠的原路徑：無 handle（OSError）的退休沒有帳本紀錄可對照，executor 以它在鎖內核對裝置未改指
    /// （審查 P8-a07fdfb-1；Python 的取消檢查與退休在同一鎖區段，`origin/main:sw_core/session_manager.py:3527-3531`）。
    RetirePlaceholder {
        token: u64,
        kind: RetireKind,
        real_path: String,
    },
    /// S2-PAR-wp510r R5：佔位 attach 沒有退休就結束（開埠失敗、取消、停止、凍結）時丟棄 `PrepareHandoffWorker` 準備的 worker
    /// （未放行即結束，WP5-2 `prepared_for_test()` 為空）。T14 分類：資源收尾，Open／Pending／Permanent 皆執行。
    DiscardHandoffWorker {
        token: u64,
    },
}

/// `Effect::RetirePlaceholder` 的來源（設計 §3.1.4 W1 第 4、6 步）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RetireKind {
    /// 開埠成功：handle 在帳本 `Held{Session}`，退休後交給交接 worker（Python `:3590-3638`）。
    Opened,
    /// 開埠遇一般 OSError 且未取消：沒有 handle，退休後由 dynamic_only worker 自己開埠（Python `:3527-3560`，B-7）。
    OsError,
}

/// `Effect` 的有序容器。
pub struct Effects(pub Vec<Effect>);

impl Effects {
    pub fn push(&mut self, e: Effect) {
        self.0.push(e)
    }
}

/// 前景命令授權（與 TX permit 的世代比對用）。
#[derive(Clone, Debug)]
pub struct OpGrant {
    pub op_id: OpId,
    pub epoch: u64,
    pub owner_gen: u64,
    pub fsm_gen: u64,
    pub cmd_id: Option<String>,
}

/// 未確認關閉的 UART by_id 集合：Python `_draining_by_ids` 的對照（attach 清理 `_track_attach_bridge_stop`
/// `origin/main:sw_core/session_manager.py:1286-1348`；session drain 未取得安全回條同樣留在表內），另含 Python 作業因
/// `_finish_attach_op` 關閉失敗而留在 `_attach_ops`／`_preopened_ports`／`_active_attach_ops` 的情形（`:4322-4332`；
/// actor 不讀 manager 的在途表，以此集合阻擋）。Python 已先自表取出的作業（release／bind／`update_devices` 取出的
/// 未消費作業 `:3108-3111`、`:3680-3681`、`:4045-4063`）關閉失敗只告警，不登記。manager 與各
/// session actor 共用；所有會開啟 UART 的入口在開埠前檢查（`attach_device` `:3410-3417`、`_spawn_attach` `:4113`、
/// `_attach_by_id` `:4847`、`_preopen_*_attach_port` `:4171-4176`／`:4258`）。Python 只在安全回條時移除；Rust 的
/// handle 只關閉一次、`closed:false` 之後沒有遲到回條，因此登記後持續到 daemon 結束。
///
/// 鎖序：葉節點鎖，持有期間不取其他鎖（manager 可在 `inner` 鎖內登記，actor 不持 manager 鎖讀取）。
#[derive(Debug, Default)]
pub struct UnconfirmedCloses {
    by_ids: std::sync::Mutex<HashSet<String>>,
}

impl UnconfirmedCloses {
    pub fn new() -> Arc<UnconfirmedCloses> {
        Arc::new(UnconfirmedCloses::default())
    }

    /// 登記 by_id 的 handle 關閉未確認（空字串不登記）。
    pub fn insert(&self, by_id: &str) {
        if by_id.is_empty() {
            return;
        }
        self.by_ids
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(by_id.to_string());
    }

    pub fn contains(&self, by_id: &str) -> bool {
        !by_id.is_empty()
            && self
                .by_ids
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains(by_id)
    }
}

/// `SessionCore` 的注入依賴。
pub struct CoreDeps {
    pub fence: Arc<Fence>,
    pub registry: Arc<CommandRegistry>,
    pub wal: Arc<WalWriter>,
    pub rx: Arc<RxShared>,
    pub epochs: Arc<EpochAllocator>,
    pub wall_iso: Arc<dyn Fn() -> String + Send + Sync>,
    pub rng: Arc<dyn Fn(&mut [u8]) + Send + Sync>,
    /// 帳密解析用 env（P5 Task 0 雙審修正：計畫 Task 11 Produces 補記；供 Task 13 `resolve_session_auth(p, env, read)` 於 attach／recover 時重新讀取）。
    pub env: Arc<dyn SysEnv>,
    /// 帳密解析用 env 檔讀取（P5 Task 0 雙審修正：計畫 Task 11 Produces 補記；`None`＝檔案不存在，`Some(Err)`＝不可讀）。
    pub read_env_file: Arc<dyn Fn(&str) -> Option<std::io::Result<String>> + Send + Sync>,
    /// P6 增補 #2（07 D-02）：hub 讀取用的 `input_epoch`；只在 `Fence::with` 內寫入。
    pub input_epoch_pub: Arc<AtomicU64>,
    /// 全 daemon 共用的 background capture 索引（`BG_CAPTURE_MAX_COUNT` 為全域上限，審查 F28）。
    pub bg_index: Arc<crate::capture::BackgroundIndex>,
    /// 全 daemon 共用的未確認關閉 by_id 集合（見 `UnconfirmedCloses`）。
    pub unconfirmed_closes: Arc<UnconfirmedCloses>,
}

/// `public()` 需要由 actor 外部提供的欄位（console 計數與 endpoint）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicCtx {
    pub console_count: i128,
    pub vtty: Option<String>,
    /// `None`：POSIX（不輸出 `console_endpoint`）；`Some(x)`：輸出 `console_endpoint: x`（Windows 2.1 範圍）。
    pub console_endpoint: Option<Option<String>>,
}

/// 等已接收的 HumanLane 輸入結算後才完成的 console 移除。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PendingConsoleRemoval {
    Drop,
    Detach,
    /// issue 416：`console_list` 的 prune 或 hub 掃描的 reap。結算後比照斷線（`on_drop`）移除；延後期間對外視為已移除
    /// （console_list 不列、console_count 不計、`console_detach` 回 CONSOLE_NOT_FOUND）。
    Cleanup,
}

/// 延後結算的 console TX 只有在 writer 回報 NotSubmitted 後才記拒絕。
#[derive(Debug, Clone)]
pub(super) struct PendingConsoleInputRejection {
    seq: u64,
    client_id: String,
    client_lifetime: u64,
    input_epoch: u64,
    bytes: usize,
    reason: InvalidateReason,
    /// 待移除的 console（true）：結算時照原本寫 WARNING（reason 為失效原因）與 META；
    /// 在線 console（false，issue 484）：WARNING 維持原本的 `stale_epoch`，另寫 META。
    warn: bool,
}

/// sans-IO session 狀態機（05 §1.6 `SessionRuntime` 對應；bridge 物件改為 `conn_epoch`）。
pub struct SessionCore {
    profile: SessionProfile,
    /// `profile.template` 已編譯的樣式（計畫 C2）；與 `profile` 同時建立、同時更換。
    patterns: Arc<TemplatePatterns>,
    password_regex: Option<Arc<PyRegex>>,
    /// 最近一次發布到 fence 的 `foreground_busy`（P7 Task 16-wire）。
    published_foreground_busy: bool,
    sid: String,
    /// session 綁定世代；舊 by-id 的晚到完成事件不得作用在後續 bind 上。
    binding_generation: u64,
    profile_source: String,
    deps: CoreDeps,
    state: SessionState,
    generations: Generations,
    last_error: Option<String>,
    last_error_detail: Option<String>,
    credentials_warned: bool,
    detached_at: Option<String>,
    last_ready_at: Option<String>,
    attached_real_path: Option<String>,
    last_state_change_at: Option<String>,
    last_rx_at: Option<String>,
    last_tx_at: Option<String>,
    last_probe_at: Option<String>,
    last_rx_mono: Mono,
    last_tx_mono: Mono,
    recovering: bool,
    pending_open_stop: Option<PendingOpenStop>,
    pending_attach: Option<PendingAttach>,
    open_real_path: Option<String>,
    /// S2-PAR-wp510r R3（設計 §3.1.3）：本 session 擁有、尚未由正式 bridge 接手的帳本紀錄 token（出生即接管或
    /// `AcceptCustody`）。有值時開埠以 `ClaimCustody{token}` 認領，停止以 `ClaimForStop{token}` 收尾；開埠工作回報
    /// 終態（`BridgeOpened`）或 `ClaimForStop` 回報紀錄已不在本 session 手上時清除。
    external_attach: Option<u64>,
    /// 目前 `external_attach` 已發過 `ClaimForStop`（同一 token 只發一次，C6 冪等）。
    external_claimed: bool,
    /// S2-PAR-wp510r R4（設計 §3.1.4 W6）：`external_attach` 來自已接受的 `BeginExternalAttach`，W6 worker 仍在開埠／PROBE，
    /// 正在等 `CustodyOffer`（期間以 `CustodyPoll` 計時器補收）。收到 offer 後以 `ClaimCustody` 開埠；worker 中止（紀錄
    /// 以 NoHandle 或關閉終態結算）時由 `CustodyTerminal` 清除。
    external_offer_pending: bool,
    /// 開埠在途的是保管開埠（`ClaimCustody`，由 `custody_open_effect` 設定、`BridgeOpened` 取走）。開埠種類明確記錄，
    /// 不以「有開埠在途且有 `external_attach`」推定：一般開埠的終態不得清除保管（審查 P8-7bb9935-1）。
    custody_opening: bool,
    /// issue 384（BC-40）：開埠被取消（`CloseBlocked`，by_id 沒有未確認關閉）後已收斂為 DETACHED，而取消原因（改指、
    /// 拔除）的 `DeviceDetached` 尚未到。到了時以該原因寫 `last_error`（Python `_detach_by_id` 對沒有 bridge 的 session
    /// 照樣寫入原因，`origin/main:sw_core/session_manager.py:4443-4473`）。設定點：`open_cancelled_without_stop`；清除點：
    /// `device_detached`（消耗）、`device_attached`、`begin_stop`、attach／recover／bind 請求、接受保管或外部 attach。
    open_cancel_cause_pending: bool,
    /// issue 384（BC-40）：改指取消了在途的 attach 並已收斂為 DETACHED＋DEVICE_REBOUND_REQUIRED；同一次改指之後送來的
    /// `DeviceAttached` 只更新裝置事實、不開埠（Python `_spawn_attach` 遇同 by_id 在途作業即去重，`:4115-4116`），使
    /// 收斂結果與事件先後無關。設定點：`device_detached`（有 `open_cancel_cause_pending` 的改指）、`finish_pending_open_stop`
    /// （改指的停止、期間沒有收到 `DeviceAttached`）；清除點：吸收一次 `DeviceAttached`、任何 `DeviceDetached`、
    /// `mark_missing_device`、`begin_stop`、attach／recover／bind 請求、接受保管或外部 attach。
    rebound_absorb_attach: bool,
    /// issue 384：開埠在途的停止（`pending_open_stop`，或由它轉成的 `StopOp::from_open`）期間已收到 `DeviceAttached`（狀態
    /// 不是 DETACHED 而未開埠）；同一次改指的 `DeviceAttached` 已經到過，停止收斂時不再吸收下一個。拔除的停止則表示裝置已
    /// 插回，收斂後接回（BC-40 的 O3）。建立 `pending_open_stop`、任何 `DeviceDetached` 與停止收尾時歸零。
    attach_seen_during_open_stop: bool,
    /// 0.5.3 收斂（Q5）：一般開埠在途時收到同路徑的 `DeviceAttached`，由那次開埠代表而沒有另外處理。那次開埠因 by_id 被占用而
    /// 沒有開（`CloseBlocked`）時改記欠重開，通知不遺失。設定點：`device_attached`；清除點：該次開埠的 `BridgeOpened`。
    attach_absorbed_by_open: bool,
    /// BC-40（O2、O3、O5）：開埠在途時裝置被拔除或自清單消失，見 `OpenRemoval`。設定點：`note_open_removal`、
    /// `device_attached`（在途的開埠已不是目前路徑）；清除點：在途結算（`finish_open_removal`）、停止接管（`begin_stop`）、
    /// 改綁（`apply_bind`）。
    open_removal: Option<OpenRemoval>,
    /// 0.5.3 收斂（`docs/session-convergence.md` §3.1）：欠重開。合併原本的兩個旗標——`Reattach`（原
    /// `reattach_after_settle`，BC-40 O3：在途的結算之後裝置仍插著，交 manager 再解析、重新 attach 一次）與 `Direct`（原
    /// `reopen_after_retired`，DR-8 單次在途：退休 bridge 的回條到了才以目前路徑重開）。兩者同時成立時 `Direct` 優先；
    /// 任何停止開始即清除，由 `converge` 在沒有在途工作時執行。
    owed_reopen: Option<OwedReopen>,
    /// SPEC-GAP 2：目前 release 停止的身分與首次期限（實時，`WaitAck::Release`）。
    release_wait_rt: Option<(StopId, std::time::Instant)>,
    /// release 的 RPC 期限種子，僅在同步建立等待時供 `ensure_release_wait_rt` 消費。
    release_deadline_seed: Option<std::time::Instant>,
    /// S2-PAR-wp510r 第 15 項：已發 `ClaimByIdForRelease`、等立即回饋 `ReleaseClaimed` 的 release（回饋先於下一個 mailbox
    /// 事件處理，期間不會有其他請求）。
    release_claim: Option<PendingReleaseClaim>,
    /// `TimerEvent::CustodyPoll` 已排程（同時只有一條補收計時鏈）。
    custody_poll_armed: bool,
    /// issue 364：人機仲裁閘門的等待命令與計時器。
    human_gate: human_gate::HumanGateState,
    /// issue 355：孤兒輸入到期計時應排定的時刻（`None`＝不應有任何 `OrphanInputExpiry`）。
    orphan_timer_at: Option<Mono>,
    /// issue 355：`orphan_timer_at` 自上次取用後已改變。
    orphan_timer_dirty: bool,
    /// issue 355：已離線 client（同一 lifetime）的離線標記；只在其仍有 lane 項目或延後移除時保留（restore_front 用）。
    offline_marks: HashMap<(String, u64), crate::deferred::OrphanMark>,
    /// issue 355（O8）：在途孤兒回放於 BC-02 失效時記下的 reason（以 lane seq 為 key），結算為未送出時據以記錄。
    orphan_inflight_reasons: HashMap<u64, &'static str>,
    /// issue 355（O10）：已交給命令佇列、尚未開始執行的孤兒整行；開始、丟棄或離開佇列時移除。
    orphan_lines: Vec<console::QueuedOrphanLine>,
    /// issue 355：正在 `start_next` 內（命令啟動鎖不可重入）；每個事件開頭歸零，處理中 panic 也不會殘留。
    start_next_active: bool,
    /// issue 355（O5）：沒有 effect 出口的路徑（撤銷回放授權時放回前端）產生的孤兒丟棄紀錄，於事件結尾送出。
    orphan_pending_fx: Vec<Effect>,
    /// 單次事件的帳本觀測值；事件結束即丟棄，不保存第二份生命週期狀態。
    custody_observation: Option<crate::custody::CustodyBarrier>,
    /// 本事件明確發出 AdoptBridge 的 epoch；不能從既有 conn_epoch 推定這次已完成所有權移交。
    custody_transfers: Vec<u64>,
    /// attach 的清理回覆等配對終態；所有等待 token 仍由 retired_drains 統一管理。
    custody_attach_replies: Vec<(u64, Reply, Result<PyDict, PyErr>)>,
    /// 最後一個成功回覆被安全網攔下時，保留原呼叫端的 already_released 形狀。
    custody_release_shapes: Vec<(Reply, bool)>,
    /// 保管開埠的 clear 已回覆 ATTACHING，等該 token 的 closed:true 後才交 manager 重解析一次。
    custody_clear_retry_token: Option<u64>,
    /// clear 收尾後等 manager 再解析（Python `_spawn_attach` → `_reresolve_profile_on_reattach`）再送
    /// `DeviceAttached`：期間 state 為 ATTACHING、無開埠（審查 F61／F62）。
    reattach_pending: bool,
    open_generation: u64,
    known_real_path: Option<String>,
    device_delivery_validator: Option<DeviceDeliveryValidator>,
    device_present: bool,
    /// P7 Task 5：readiness reprobe 進度（`reprobe_attempts`／`next_reprobe_at`／`reprobe_exhausted`、single-flight）。
    reprobe: crate::reprobe::ReprobeState,
    /// issue 361（R361-4）：log 不停時重探的進度；READY 時歸零。
    busy_reprobe: crate::reprobe::BusyReprobe,
    /// i300 使用共用 reprobe 預算後，release／clear 取消等待但不得重置該預算。
    i300_retry_budget_active: bool,
    /// i300 的開埠在途標記；延遲完成仍受既有世代與生命週期屏障約束。
    pending_not_found_retry: Option<PendingNotFoundRetry>,
    /// P7 Task 6 接線：login run 啟動當下的 RX 總 bytes（Python `_bridge_rx_total(bridge)` 的 `rx_before`）。
    login_rx_before: Option<u64>,
    /// `transport_stall_warned`：transport stall 一次性告警去重；每筆 RX 重臂（Python `_mark_session_rx`）。
    transport_stall_warned: bool,
    pending_session_events: VecDeque<&'static str>,
    session_event_in_flight: bool,
    session_event_retry_at: Option<Mono>,
    /// 首次自動重探原本等下一次 Tick；保存成一次性 1 秒重試期限，其他事件不重設它。
    first_reprobe_at: Option<Mono>,
    reprobe_tick_origin: Option<Mono>,
    reprobe_dequeued_at: Option<Mono>,
    /// `resolve_usb_busid` 來源（transport stall 提示的 busid）；預設原生實作，測試可替換。
    usb: Arc<dyn sw_pal::traits::UsbTopology>,
    console_count: usize,
    queue: SessionQueue,
    /// Recover 屏障遮蔽 file transfer 終止時，暫存當時佇列命令的 SESSION_BUSY 結算資格。
    deferred_file_transfer_rejections: HashSet<String>,
    foreground: Option<OpGrant>,
    /// 與前景並行的 READY recover（審查 F25）：不是 Python 的前景 operation，不佔前景槽；
    /// epoch 結束時清空，遲到的完成事件以 stale 回覆。
    side_ops: HashMap<OpId, OpGrant>,
    queue_registered: bool,
    stop: Option<StopOp>,
    next_stop_id: u64,
    next_commit_id: u64,
    pending_commit: Option<PendingCommit>,
    /// 開埠失敗的 unreleased 落盤等待（見 [`PendingAttachFailed`]；前一筆未結算時又失敗者依序排隊）。
    attach_failed_commit: Vec<PendingAttachFailed>,
    /// Bind 存檔可與 release 的快照提交並行；各自依 commit_id 結算，避免互相覆寫等待者。
    pending_bind_commit: Option<PendingBindCommit>,
    /// [`Self::restore_released_row`] 送出、還沒有結果的存檔；存檔依序處理，同時至多一筆。
    restoring_release_commit: Option<u64>,
    /// 補寫還沒有結果，或已失敗：`state.json` 可能沒有這筆釋出紀錄，下一次 `device.release` 要真的存檔。與
    /// `release_persist_pending` 分開，因為後者會讓 `device.attach` 回 `SESSION_RECOVERING`，補寫失敗不擋接上。
    release_row_unsaved: bool,
    release_persist_pending: bool,
    retired_stops: VecDeque<RetiredStop>,
    /// S2-PAR-wp510r R3（設計 §3.1.3）：退休 bridge 的排空項目（由 `retired_open_closes` 改寫而來），承接所有
    /// `retire_opened_bridge` 的來源——S1 開埠返回時路徑不符或非 ATTACHING、S2 `PendingCommit::Attach` 落盤失敗後還原、
    /// S3 遲到的舊 epoch `BridgeOpened`、S4 其他不接手就排空的已開啟 bridge。開埠終態（`open_real_path`）與 handle
    /// 關閉終態分開追蹤：release、shutdown、bind、attach 都查這張表；收斂規則見 `retired_drain_receipt`。
    retired_drains: Vec<RetiredDrain>,
    /// 設計 §3.1.3、§3.1.6 BindWait：`session.bind` 等待 retired drain 的終態（期限＝請求 +3000 ms，只回 bind
    /// waiter）。Python `bind_session` 取消作業後等 `done`，確認關閉才遞迴 bind（`origin/main:sw_core/session_manager.py:3676-3694`、
    /// `:3727`），逾時或關閉失敗設 RECOVERING＋drain_stalled＋epoch（`:3697-3711`）。審查 P8-566d90b-3。
    bind_waits: Vec<BindWait>,
    next_bind_wait_id: u64,
    /// 0.5.3 收斂（Q1）：bind 等在途工作逾時後的 `RECOVERING`（`bind_wait_timeout` 設定）。在途工作都結算後由
    /// `BindStallSettle` 計時器離開（`settle_bind_stall`、`bind_stall_settle`）；其他操作把 session 帶離 `RECOVERING`、
    /// 停止接手或 shutdown 時清除。
    bind_stall: Option<BindStall>,
    /// 目前的 `RECOVERING` 是由 `RELEASED` 直接轉入（bind 等在途工作逾時、關閉失敗，或 attach 作業逾時）：釋出沒有解除，
    /// 只有 `set_state_with` 設定與清除，見 `release_protected`。
    released_hold: bool,
    next_op_id: u64,
    next_uuid: u64,
    quiet_since: Option<Mono>,
    /// boot quiet／Ready Reconfirm（P5-T13 `QuietState`；fence 旗標於同一次 `Fence::with` 同步）。
    quiet: QuietState,
    /// 進行中的登入 run（StartLogin 已發出、LoginFinished 未到）。
    login_run: Option<LoginRun>,
    /// 暫時交接凍結期間收到的背景事件，回滾後依 actor 收到順序重播。
    deferred_handoff_events: VecDeque<MailboxItem>,
    /// 前景命令為 reboot 類且尚未因 TX 結算 arm quiet（parity-amendments-2026-10-26 #55）。
    foreground_reboot: bool,
    /// issue 468（BC-55）：板子重開時可以中止等待的前景命令。
    reboot_abortable: Option<OpId>,
    /// issue 468（BC-55）：已決定中止、尚未回報結束的前景命令；這段期間不再重探，也不受理它的逾時救援。
    reboot_aborted: Option<OpId>,
    /// 最近一次開機 banner 的 `(epoch, rx_seq)`。
    last_boot_banner: Option<(u64, u64)>,
    drain_stalled: bool,
    drain_timeout_epoch: Option<u64>,
    /// S2-PAR-wp510r R5：OD-63 RELEASED 佔位（template 不存在、保留持久化阻擋；manager 於 spawn 前 `init_placeholder`）。
    /// `device.attach` 改走 W1：先準備交接 worker（D3），再以 PlaceholderRaw 開埠，開埠成功後由本 actor 執行緒退休。
    placeholder: bool,
    /// issue 326（BC-37 U4）：動態偵測時 RX 尾行是 bootloader 尾行（命中的樣式）；fallback 的 passthrough 接上 bridge 時
    /// 以此設 `last_error=BOOTLOADER_STUCK`（manager 於 spawn 前 `init_detect_bootloader`）。
    detect_bootloader: Option<String>,
    /// issue 326（BC-37 U7 改版 L1）：本連線停在 bootloader 的鎖定。任何入口收斂為 BOOTLOADER_STUCK 時建立；L3 的正面
    /// 證據、READY 或換 bridge 才解除。見 [`BootloaderLock`]。
    bootloader_lock: Option<BootloaderLock>,
    /// S2-PAR-wp510r R5（設計 §3.1.3）：佔位已退休的終態；之後的請求一律回 SESSION_NOT_FOUND，actor 隨即結束。
    retired: bool,
    released_by: Option<String>,
    released_at: Option<String>,
    /// Python `released_reason`：RPC `device.release` 的 `reason` 原樣（任意 JSON；未帶為 null）。
    released_reason: PyValue,
    /// 啟動時由 `state.json` 還原的那一列（原值），釋出解除時清除。保護以它的 `by_id` 為準，可能是目前綁定裝置的另一個路徑；
    /// 再存檔時沿用（[`Self::released_row`]），不得改記目前的綁定。
    restored_release: Option<ReleasedRow>,
    /// agent Interactive Lease（P5-T14；`interactive_session_id` 由此導出）。
    lease: Option<InteractiveLease>,
    /// p279：明確 close／detach 撤權的 TCP client lifetime；只供 mirror lease 簿記判斷。
    /// Recovery／Clear 等保留既有 client lifetime 的 drain 不清此集合；EOF 或新 accept 才結算。
    tcp_mirror_revocations: HashSet<(String, u64)>,
    /// 已到期 lease 的 tombstone（每 session FIFO 16，#54）。
    tombstones: Tombstones,
    /// 前景 op 的待辦（以 op_id 索引；回覆與狀態副作用於 `OpFinished` 套用）。
    pending_ops: HashMap<OpId, PendingOp>,
    /// issue 418：逾時救援鍵專用的 op id（命令／recover op → 救援 op）。`RecoveryStart` 時配發，命令取消只撤銷命令
    /// op、不影響救援鍵；命令 op 的 `OpFinished` 時移除，命令 op 結算（`SettleTx`）處一併結算救援 op。
    recovery_ops: HashMap<OpId, OpId>,
    /// background capture（`command.result_tail`；05 §1.1）。
    background: IndexMap<String, BackgroundCapture>,
    background_cmd_ids: Vec<String>,
    background_seq: u64,
    /// agent log capture（`session.log_start`）。
    log_capture: Option<AgentLogCapture>,
    /// P7 Task 10：reader 端 agent log 寫入者（掛在現行 bridge 的 `RxShared`；不經 actor 佇列）。
    capture_observer: Arc<crate::capture::CaptureObserver>,
    capture_env: CaptureEnv,
    /// reboot 後自動恢復（`_spawn_reboot_recovery` 的 actor 驅動版）。
    reboot_recovery: Option<RebootRecovery>,
    /// issue 325（BC-38 R7）：開機週期內（READY 再確認待決或 reboot 恢復的被動等待段）開過 boot_interrupt lease，lease
    /// 結束後的第一個 tick 要重新評估（停在 bootloader 即收斂、否則恢復確認）。
    boot_lease_resume: bool,
    /// file.* 的 admission ticket 保留至完成回放的 HumanTx 結算（P8 Task 14 handoff busy）。
    replay_admission: Option<Arc<AdmissionTicket>>,
    /// force recover（clear＋reattach＋等待 READY 10 s）的等待者。
    /// force recover 的等待者（每個呼叫各自 10 次 × 1 s 輪詢，Python 各 thread 獨立 `_force_recover`）。
    force_recover: Vec<ForceRecover>,
    next_force_id: u64,
    /// 本次 force 建立的 clear drain 尚未結束（收到回條或 3 s 逾時）的 force id：Python `_force_recover` 在
    /// `clear_session` 的 `_await_drain` 返回後才開始 `for _ in range(10): sleep(1.0)`（審查 a6b24f7-1）。
    force_poll_after_clear: Vec<u64>,
    /// self-test 的外部觀測注入（RELEASED holder 掃描、哨兵 PTY 存活）。
    self_test_probes: SelfTestProbes,
    /// 已由 actor 結算的最後一筆 RX watermark；Tick 需先確認 reader watermark 不超過此值。
    last_rx_dispatched: (u64, u64),
    /// Tick 遇到 reader 在途或尚未 dispatch 的 RX 後，等 reader／data lane 事件重新判斷收尾。
    capture_finalize_pending: bool,
    /// 明確 Tick 已要求收尾、但仍受 reader 屏障阻擋的 capture；不得擴及後來的新 capture。
    capture_finalize_explicit: HashSet<String>,
    pending_release: Option<PendingRelease>,
    /// issue 329（BC-39 L1）：release 受理時算好的保留 console，交給同一事件的 Phase 1（`human_phase1`）取用。
    release_keep: Option<Vec<String>>,
    /// issue 329（BC-39 L3）：release 保留 console 後的輸入閘門（RELEASED 期間與收回後到 hub 屏障之前一律丟棄並記錄）。
    released_input_gate: ReleasedInputGate,
    /// issue 329（BC-39 L3）：上一個送出的輸入屏障 token（單調遞增）。
    last_input_barrier: u64,
    pending_auto_login: bool,
    shutdown_requested: bool,
    shutdown_complete: bool,
    /// P5-T16：`StopKind::Bind` drain 完成後要改綁的 by_id（Python `_DrainJob.target_by_id`）。
    pending_bind: Option<String>,
    pending_bind_persist: bool,
    #[cfg(feature = "test-fakes")]
    panic_events_remaining: u8,
    /// P6：human console 狀態（ownership、line editor、DeferredBuffer、human TX lane、回放保留）。
    human: crate::human_console::HumanConsoleState,
    /// 已要求關閉但仍有已接收 Input backlog 的 console，待輸入結算後依原路徑移除。
    pending_console_removals: HashMap<(String, u64), PendingConsoleRemoval>,
    /// 已失效且待移除 console 的在途輸入，待 writer 結果確認是否真的未提交。
    pending_console_input_rejections: HashMap<u64, PendingConsoleInputRejection>,
    /// P6 增補 #11：drain Phase 1 時的 human lease owner 與 timeout（05 §3.1 第 1 步）。
    retained_human: Option<(String, f64, Option<u64>)>,
    /// P6 Task 6：目前前景命令的 admission（`fg_finish` 依此 resume）。
    fg_adm: Option<FgAdmission>,
    /// P6 增補 #12：self-test suspend 的世代（drain Phase 1 重設 ownership 時遞增）；各 probe 的 suspend 旗標
    /// 記在自己的 `PendingOp::SelfTest`，只有同世代者完成時才 resume（sol P6-e9b5c61-1）。
    self_test_suspend_gen: u64,
    /// boot、Recover 與 bridge 收尾使在途 self-test 證據失效的世代。
    self_test_evidence_gen: u64,
    /// P6 D-19：輸入丟棄 WARNING 的限速鍵。
    input_drop_warned: std::collections::HashSet<(String, &'static str, u64)>,
    /// P6 Task 3／6：human line mode 的 basename 路徑風格（`Pal.caps.path_flavor`；預設 POSIX）。
    path_flavor: sw_pal::PalPathFlavor,
    /// P6 Task 7：soft preempt／ATTACHED 救援 stash 的 human lease（`_stashed_human_lease`）。
    stashed_human: Option<InteractiveLease>,
    /// P6 Task 7：worker `snapshot()` 的 running／serial_alive（executor 注入；`None` 視為健康）。
    worker_health: Option<Arc<dyn Fn() -> crate::uart_bridge::WorkerSnapshot + Send + Sync>>,
    /// P6 Task 7（#56）：tick 到期還原所建立的回放 hold（結算前 lease 類操作回 SESSION_INTERACTIVE_BUSY）。
    tick_close_hold: Option<u64>,
    /// lane 刪除回放使 replay hold 釋放（D-22(3)）；事件結尾讓佇列繼續出列。
    hold_release_kick: bool,
    /// 前景命令的 `timeout_s`（human 逾時開 lease 的 `max(timeout_s, hard_timeout_s)`）。
    fg_cmd_timeout_s: f64,
    /// parity #56：tick 到期還原結算前提交的 interactive 模式命令（出列時回 SESSION_INTERACTIVE_BUSY）。
    tick_close_interactive: HashSet<String>,
    /// sol 補審 p6-20261028 High #1：已出列、通過執行期檢查，但其 refresh（lazy expiry）剛建立回放 hold 的命令。
    /// Python `execute_command` 於送出前同步 `post.execute()`；Rust 回放為非同步，命令停在此槽（registry 已為
    /// running）待 hold 結算後於 `start_next` 優先送出，不再重做出列檢查。drain／flush 時以 NotSubmitted 結束。
    replay_parked: Option<QueuedCommand>,
    /// P6 Task 7：P5 既有函式內產生、於本事件結尾併入的效果（LeaseIndex 一律排在 Reply 之前）。
    fx_buf: Vec<Effect>,
    /// P6 Task 7：目前事件的 monotonic 時刻（不帶 `now` 參數的既有 helper 使用）。
    now_cache: Mono,
    /// P6 Task 7：目前前景命令的來源（human reboot／逾時升格判定，D-10）。
    fg_origin: Option<SubmitOrigin>,
    /// WP6-1（OD-74、rulings s2 D5）：目前前景命令請求的 `trusted_human` 快照（RPC 依原始 source 判定）；
    /// 與 `fg_origin` 的 `HumanConsole` 取 OR 決定逾時／reboot 升格，永不由 `source` 字首或 `source_class` 推定。
    fg_trusted_human: bool,
    /// WP6-1：目前前景命令請求的（已正規化）`source` 快照；可信 RPC human 升格 lease 的 owner（Python `owner=source`）。
    fg_source: Option<String>,
    /// 只供測試（test-fakes）：`last_error` 每次變更為非 None 時的觀察者（Task 16 `last_error_history`）。
    #[cfg(feature = "test-fakes")]
    last_error_observer: Option<Box<dyn Fn(&str) + Send>>,
    /// 只供測試：移除保管 token 後、加入退休 epoch 前的排程窗口；不持有 fence 或 manager 鎖。
    #[cfg(feature = "test-fakes")]
    retired_drain_replace_hook: Option<Box<dyn Fn() + Send>>,
    /// P8 Task 8：目前授權的 flash probe（`FlashSyncProbeStart` 設定；同一 probe 的 Released／HolderGone 清除）。
    flash_probe_id: Option<ProbeId>,
    /// P8 Task 8：進 FLASHING 前的狀態（Python `flash_prev_state`；HolderGone 還原，I/O error／停止清除）。
    flash_prev_state: Option<SessionState>,
    /// P8 Task 8（SC-32）：Probe／FLASHING 期間延後的 `DeviceDetached` 原因（flash 結束後 reconcile）。
    pending_detach: Option<DetachReason>,
    /// S2-PAR-wp510r R1: actor 啟動效果（在 actor 啟動進入 loop 前執行）。
    startup_effects: Vec<Effect>,
}

struct PendingOpenStop {
    id: StopId,
    generation: u64,
    kind: StopKind,
    waiters: Vec<Reply>,
    started: Mono,
    stalled: bool,
    close_failed: bool,
    already_released: bool,
    post_kind: Option<StopKind>,
    /// S2-PAR-wp510r R5（WP4-1）：已 RELEASED 的 session 上首次 release 的來源；開埠在途的停止收尾時補 `released_by`
    /// （Python `release_source = session.released_by or source`，`origin/main:sw_core/session_manager.py:3117-3122`）。
    release_source: Option<String>,
    /// 保管開埠在途時 clear 的 token 與可能先到的關閉終態；開埠與關閉兩個回條不保證順序。
    custody_clear_token: Option<u64>,
    custody_clear_closed: Option<bool>,
}

/// issue 326（BC-37 U7 改版 L1）：本連線停在 bootloader 的鎖定。鎖定期間 daemon 不主動送出任何位元組（L2），只有 L3 的
/// 正面證據、READY 或換 bridge 才解除。
struct BootloaderLock {
    /// 鎖定的 bridge（`conn_epoch`）；不跨連線（L7）。
    epoch: u64,
    /// 下一次解除判斷的起點（RX 視窗的絕對字元 offset，恆為某一行的開頭）：鎖定當下的最後一行，之後每塊 RX 移到當時的
    /// 最後一行開頭。被切成多塊 RX 的一行因此在後一塊到達時以完整的一行判斷，鎖定之前的歷史行不參與。
    scan_from: u64,
    /// 鎖定時命中的樣式（`matched_prompt=<樣式>`）；手動確認失敗而尾行已不是 bootloader 尾行時沿用。
    detail: Option<String>,
}

/// 進行中的登入 run（`Effect::StartLogin` 已發出）。
struct LoginRun {
    epoch: u64,
    kind: LoginRunKind,
    /// 啟動當下的 `fsm_gen`（審查 F15）：quiet arm 會令 core 的 `fsm_gen` 前進，但不是新的 login run；
    /// 完成事件以 run 自己的世代比對（Python attach thread 照常寫終態）。
    fsm_gen: u64,
    /// `SessionAttach`／`Recover` 再探的等待者（attach 路徑無）。
    waiters: Vec<(Reply, ReprobeWaiter)>,
}

/// C2（BC-47）：離開 READY 時佇列的處置（[`SessionCore::set_state_with`]）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LeaveReadyQueue {
    /// 預設：以 `FLUSHED_BY_RECOVERY` 沖刷（[`SessionCore::flush_queue`]）。
    Flush,
    /// 停止流程（drain Phase 1，SC-04）已在轉 RECOVERING 之前依停止種類沖刷佇列（shutdown 為 `FLUSHED_BY_SHUTDOWN`），
    /// 而且照既有規則不清 file transfer 的延後拒絕；這裡只解除註冊，不再沖刷一次。
    StopFlushed,
    /// READY → FLASHING：以 `FLASHING_BUSY` 沖刷。依據：Python `enter_flashing` 不解除 arbiter 註冊，佇列中的命令在
    /// FLASHING 期間出列時由 `execute_command` 回 `FLASHING_BUSY`（`origin/main:sw_core/session_manager.py:6561-6562`）；
    /// 這裡在轉 FLASHING 時就以同一碼結束，佇列不跨 flash 保留（flash probe 授權後、Matched 之前仍是 READY，這段期間
    /// 收下的命令可能排在佇列裡）。
    FlashingBusy,
    /// 只供測試掛鉤（`force_state`、`ForceStateForTest`）：維持修正前的語意，只改狀態、完全不動佇列註冊（轉入 READY 也
    /// 不註冊），讓測試能造出生產路徑不會出現的組合（例如 READY 但未註冊，`bc44_submit_reject_session`）。
    #[cfg(feature = "test-fakes")]
    Untouched,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoginRunKind {
    /// bridge 開啟後的 attach 登入（`_attach_by_id`）。
    Attach,
    /// 既有 bridge 再探（`_probe_existing_bridge`）。
    Reprobe,
    /// reboot 後自動恢復（`_spawn_reboot_recovery` 的 `ensure_ready`）。
    RebootRecovery,
    /// P7 Task 5：1 s tick 的自動 readiness reprobe（`_spawn_reprobe_probe` → `_probe_existing_bridge`）。
    AutoReprobe,
}

/// 再探等待者的回應形狀。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReprobeWaiter {
    /// `attach_session`：`_attach_state_result`。
    Attach,
    /// `recover_session` ATTACHED 分支：REPROBE payload（SC-34）。
    Recover { force: bool },
}

/// `SessionCore::release_claim` 的內容（S2-PAR-wp510r 第 15 項）。
struct PendingReleaseClaim {
    source: String,
    reason: PyValue,
    reply: Reply,
    ack: Option<crossbeam_channel::Sender<crate::mailbox::WaitAck>>,
    release_deadline: std::time::Instant,
}

/// issue 329（BC-39 L3）：release 保留 console 時的輸入閘門。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReleasedInputGate {
    /// 沒有保留的 console（或已收回且屏障已到）：輸入照一般規則處理。
    Off,
    /// release Phase 1 保留了 console、尚未收回：輸入一律丟棄並記錄。
    Released,
    /// 已收回（新 bridge 已接上），等 hub 讀完收回前的輸入並送回同一 token 的屏障；之前到的輸入一律丟棄並記錄。
    AwaitBarrier(u64),
}

struct PendingRelease {
    source: String,
    reason: PyValue,
    closed_consoles: i128,
    /// issue 329（BC-39 L7）：保留的 console 數；0 時回覆不出現 `retained_consoles`。
    retained_consoles: i128,
    aborted_cmd: bool,
}

struct PendingAttach {
    generation: u64,
    by_id: String,
    real_path: String,
    reply: Reply,
    previous_state: SessionState,
    /// `session.attach`（true）或 `device.attach`（false）；開埠 gate 拒絕時依 Python 各自的回應收尾。
    session_attach: bool,
    /// M2：catalog 世代重試沿用原請求的 holder 預查（force=false）。
    precheck_holders: bool,
    /// S2-PAR-wp510r R5（P8-3786805-1）：呼叫者原 selector（`None`＝以 COM 回顯）。
    selector: Option<String>,
    /// S2-PAR-wp510r R5（設計 §3.1.3 `mode: PlaceholderRaw`）：OD-63 佔位的 W1 進度；`None`＝一般開埠（`Normal`）。
    placeholder: Option<PlaceholderAttach>,
}

/// issue 300 的一次自動開埠；只用於把屏障拒絕還原成未消耗預算。
struct PendingNotFoundRetry {
    generation: u64,
    last_error: String,
    reprobe_before: crate::reprobe::ReprobeState,
    retry_active_before: bool,
}

/// S2-PAR-wp510r R5：佔位 W1 的開埠在途狀態（`PendingAttach::placeholder`）。
#[derive(Clone, Debug, PartialEq, Eq)]
struct PlaceholderAttach {
    /// executor 預配的帳本 token（`HandoffWorkerPrepared` 之前為 0）。
    token: u64,
    phase: PlaceholderPhase,
    force: bool,
    /// 開埠遇一般 OSError 而退休時的例外類別（快照的 `ATTACH_FAILED:<class>`）。
    os_error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlaceholderPhase {
    /// 已發 `PrepareHandoffWorker`，等立即回饋。
    Preparing,
    /// 已發 `OpenPlaceholderRaw`，等 `PlaceholderOpened`。
    Opening,
    /// 已發 `RetirePlaceholder`，等立即回饋 `RetireResult`。
    Retiring,
    /// 退休驗證失敗、handle 交關閉工作者，等 `CustodyTerminal` 才回覆（Python 先 `_finish_attach_op` 關閉再回覆，
    /// `origin/main:sw_core/session_manager.py:3611-3631`）；`device` 為回 DEVICE_NOT_PRESENT。
    ClosingInvalid { device: bool },
}

enum PendingCommit {
    Release {
        id: u64,
        owner: Option<(Reply, bool)>,
        waiters: Vec<(Reply, bool)>,
    },
    Attach {
        id: u64,
        opened: OpenedBridge,
        reply: Reply,
        previous_state: SessionState,
        session_attach: bool,
    },
}

/// 開埠失敗後的 unreleased 落盤等待（`attach_open_failed`）。0.5.3 收斂（`docs/session-convergence.md` §3）：與
/// `pending_commit` 分開保存——落盤期間到達的新 attach 開埠成功時會建立 `PendingCommit::Attach`，同一槽位會把這個
/// 等待者覆寫掉（回覆遺失）。
struct PendingAttachFailed {
    id: u64,
    reply: Reply,
}

struct PendingBindCommit {
    id: u64,
    waiters: Vec<Reply>,
    response: PyDict,
    /// bind 等待期間同一 by_id 拔除又插回（`apply_bind` 清除拔除標記與欠重開之前記下）；落盤失敗時用。
    replugged: bool,
}

/// 只供測試（test-fakes）：`SessionCore::convergence_probe` 的快照（docs/session-convergence.md 第 3 節的標記）。
#[cfg(feature = "test-fakes")]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConvergenceProbe {
    pub state: String,
    pub last_error: Option<String>,
    /// `released_by`／`released_at`／`released_reason` 任一還有值。
    pub released_provenance: bool,
    pub bridge: bool,
    pub open_in_flight: bool,
    pub open_real_path: Option<String>,
    /// （`session.attach`、OD-63 佔位）
    pub pending_attach: Option<(bool, bool)>,
    pub external_attach: bool,
    pub external_offer_pending: bool,
    pub external_claimed: bool,
    pub custody_opening: bool,
    pub pending_commit_attach: bool,
    pub pending_commit: bool,
    /// （等待者數、bind 等待期間曾插回）
    pub pending_bind_commit: Option<(usize, bool)>,
    pub attach_failed_commits: usize,
    pub pending_open_stop: Option<String>,
    /// （已逾時、關閉失敗、原本已 `RELEASED`、clear 等保管關閉、該關閉的終態）
    pub pending_open_stop_flags: Option<(bool, bool, bool, bool, Option<bool>)>,
    pub stop: Option<String>,
    pub stop_stalled: bool,
    pub retired_drains: usize,
    pub retired_failed: usize,
    pub bind_waits: usize,
    pub bind_waits_release_joined: bool,
    /// bind 等待逾時後的 `RECOVERING`（原本 `RELEASED`、寬限計時器已排程）。
    pub bind_stall: Option<(bool, bool)>,
    pub custody_clear_retry: bool,
    /// issue 300 重試與重探的預算（次數、用完）。
    pub reprobe: (u32, bool),
    /// （detached、replugged）
    pub open_removal: Option<(bool, bool)>,
    /// 欠重開的種類（`Reattach`／`Direct`）。
    pub owed_reopen: Option<&'static str>,
    pub reattach_pending: bool,
    pub device_present: bool,
    pub known_real_path: Option<String>,
    pub rebound_absorb_attach: bool,
    pub attach_seen_during_open_stop: bool,
    pub attach_absorbed_by_open: bool,
    pub open_cancel_cause_pending: bool,
    pub shutdown_requested: bool,
    pub shutdown_complete: bool,
    pub drain_stalled: bool,
    pub close_unconfirmed: bool,
    pub login_run: bool,
    pub not_found_retry: bool,
    pub release_persist_pending: bool,
    pub pending_bind: bool,
}

/// 0.5.3 收斂（Q2）：加入既有停止的等待者是否立即回覆。release、clear、bind 在停止已逾時（`stalled`）後立即回覆（Python
/// `clear_session`／`bind_session` 遇待決 drain 即回 SESSION_RECOVERING，release 回 DRAIN_STALLED）。shutdown 不是用戶端
/// RPC，照舊排進停止、隨停止收尾（Python `shutdown_drain` 在 drain 期限後仍等到整體期限；關閉未確認時不回覆，manager 停止序
/// 以期限判為未排空，DR-4(b)）。
fn joins_stalled_stop(kind: &StopKind, stalled: bool) -> bool {
    matches!(kind, StopKind::Release | StopKind::Clear | StopKind::Bind) && stalled
}

/// 欠重開的種類（`SessionCore::owed_reopen`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwedReopen {
    /// 交 manager 再解析（`request_reattach`）。BC-40（O3）：在途的結算之後裝置仍插著。
    Reattach,
    /// 以目前路徑直接重開（`reopen_known_device`）。S2-PAR-wp510r R3 單次在途（設計 DR-8；擁有者 2026-11-11 SPEC-GAP 1
    /// 裁決）：退休 bridge 或帳本紀錄的 handle 尚未確認關閉時設定，回條（`handle_closed:true`）到了才重開；回條前不得送
    /// 新路徑的 `OpenBridge`（規格 §5.2.4；Python attach worker 同步關閉舊 handle、結束後才重試，
    /// `origin/main:sw_core/session_manager.py:4126-4145`）。
    Direct,
}

/// BC-40（O2、O3、O5）：開埠在途（`open_in_flight`）時裝置離線的紀錄。在途的開埠結算之前不改狀態、不另開；結算後 handle 一律
/// 關閉，session 收斂為 DETACHED，期間已插回者等舊 handle 確認關閉後才重新 attach。
#[derive(Clone, Copy, Debug)]
struct OpenRemoval {
    /// 已收到 `DeviceDetached`：收斂時寫 `DEVICE_REMOVED`；只有清單判定消失（`DeviceMissing`）時沿用 `DEVICE_NOT_FOUND`。
    detached: bool,
    /// 之後又收到 `DeviceAttached`。
    replugged: bool,
}

struct RetiredStop {
    epoch: u64,
    id: StopId,
    aborted_op: Option<(OpId, String)>,
}

/// 退休 bridge 的排空項目（見 `SessionCore::retired_drains`）。Python 對應：被取消的 attach 作業在
/// `_finish_attach_op` 確認關閉 handle 前留在 `_active_attach_ops`、不設 `done`，release 等待 `done`
/// （`origin/main:sw_core/session_manager.py:3104-3107`、`:3188-3204`、`:4320-4363`）。
/// 安全網的純觀察也在此補收 token，但 `purpose` 明確區分觀察與關閉，集合存在本身不代表取消。
struct RetiredDrain {
    epoch: u64,
    stop_id: StopId,
    by_id: String,
    receipt: RetiredReceipt,
    /// S2-PAR-wp510r R3：保管帳本紀錄的關閉等待（`ClaimForStop` 回報 Closing／Cancelled 後加入，`CustodyTerminal`
    /// 結算）；為 `Some` 時不以 `WorkerStopped` 配對（`epoch`／`stop_id` 無意義）。
    custody_token: Option<u64>,
    /// SPEC-GAP 2：首次 release 的絕對期限（實時），記在被等待的對象上，之後的 release 沿用。
    release_deadline_rt: Option<std::time::Instant>,
    /// S2-PAR-wp510r 第 15 項：由 release 的 `ClaimByIdForRelease` 登記（by_id 上不屬本 session 擁有的紀錄或在途作業），
    /// 不另發 `ClaimForStop{token}`；以 `CustodyPoll` 補收終態。
    by_id_claim: bool,
    /// 安全網補登記的等待不能在首次逾時後拋棄；它沒有 manager 再次認領／補送的保證。
    safety_observed: bool,
    /// P8-5f67955-1：觀察等待不取消開埠；只有明確的關閉義務才把遲到 bridge 轉成排空。
    purpose: CustodyWaitPurpose,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CustodyWaitPurpose {
    /// attach 回覆等待帳本終態或配對接手確認，不要求關閉。
    Observe,
    /// release、bind、shutdown 或失效 attach 已要求關閉，必須等真實關閉回條。
    Close,
}

/// 等待 retired drain 終態的 `session.bind`（見 `SessionCore::bind_waits`）。
struct BindWait {
    id: u64,
    target: String,
    reply: Reply,
    persist: bool,
    /// SPEC-GAP 2：bind 請求 +3000 ms（實時），`WaitAck::Bind` 告知 RPC 執行緒。
    deadline_rt: std::time::Instant,
    /// 等待期間有 release 加入（Python 作業的 `release_request` 已設）：終態到時不改綁、回 SESSION_RECOVERING＋當下的
    /// session（`origin/main:sw_core/session_manager.py:3716-3726`；DR-6 b）。
    release_joined: bool,
    /// 釋出中（`release_protected`）的 session 不處理拔插；改綁落盤失敗時仍須知道目標是否拔除後又插回（見 `apply_bind`）。
    replug: Replug,
}

/// bind 等待期間目標裝置的拔插（只在 `release_protected` 時記錄）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Replug {
    /// 沒有拔除，或最後的裝置事件是改指（Q6：不自動開新路徑）。
    None,
    Unplugged,
    Replugged,
}

/// bind 等在途工作逾時後停在 `RECOVERING` 的紀錄（見 `SessionCore::bind_stall`）。
#[derive(Clone, Copy, Debug)]
struct BindStall {
    /// 已排程的寬限計時器（`TimerEvent::BindStallSettle` 的 `id`）；在途工作還沒都結算時為 `None`。
    timer: Option<u64>,
}

/// 退休排空項目的回條狀態（D1 三態：成功回條即移除項目，不留在表內）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RetiredReceipt {
    /// （i）仍待回條。
    Pending,
    /// （iii）回條為 `handle_closed:false`：Python 作業保留在表內（`:4322-4332`），項目永不移除；之後的 release 依 T-1
    /// 等到首次期限回 DRAIN_STALLED。
    Failed,
}

impl SessionCore {
    pub fn new(profile: SessionProfile, profile_source: &str, deps: CoreDeps) -> SessionCore {
        let sid = format!("{}:{}", profile.template.profile_name, profile.com);
        let patterns = TemplatePatterns::for_template(&profile.template);
        let password_regex = patterns.password_regex();
        deps.rx.set_password_prompt_matcher(
            password_regex.clone(),
            profile.template.console_unlock_env.clone(),
        );
        // issue 415（BC-27）：人機仲裁閘門的靜置 Q 與一般 line 命令同源（`line_quiet.rs`）。
        deps.rx.set_human_gate_line_quiet_ns(crate::line_quiet::product_quiet_ns_for_uart(
            &profile.template.uart,
        ));
        SessionCore {
            profile,
            patterns,
            password_regex,
            published_foreground_busy: false,
            sid,
            binding_generation: 0,
            profile_source: profile_source.to_string(),
            deps,
            state: SessionState::Detached,
            generations: Generations::default(),
            last_error: None,
            last_error_detail: None,
            credentials_warned: false,
            detached_at: None,
            last_ready_at: None,
            attached_real_path: None,
            last_state_change_at: None,
            last_rx_at: None,
            last_tx_at: None,
            last_probe_at: None,
            last_rx_mono: 0,
            last_tx_mono: 0,
            recovering: false,
            pending_open_stop: None,
            pending_attach: None,
            open_real_path: None,
            external_attach: None,
            external_claimed: false,
            external_offer_pending: false,
            custody_opening: false,
            open_cancel_cause_pending: false,
            rebound_absorb_attach: false,
            attach_seen_during_open_stop: false,
            attach_absorbed_by_open: false,
            open_removal: None,
            owed_reopen: None,
            release_wait_rt: None,
            release_deadline_seed: None,
            release_claim: None,
            custody_poll_armed: false,
            human_gate: human_gate::HumanGateState::default(),
            orphan_timer_at: None,
            orphan_timer_dirty: false,
            offline_marks: HashMap::new(),
            orphan_inflight_reasons: HashMap::new(),
            orphan_lines: Vec::new(),
            start_next_active: false,
            orphan_pending_fx: Vec::new(),
            custody_observation: None,
            custody_transfers: Vec::new(),
            custody_attach_replies: Vec::new(),
            custody_release_shapes: Vec::new(),
            custody_clear_retry_token: None,
            reattach_pending: false,
            open_generation: 0,
            known_real_path: None,
            device_delivery_validator: None,
            device_present: false,
            reprobe: crate::reprobe::ReprobeState::default(),
            busy_reprobe: crate::reprobe::BusyReprobe::default(),
            i300_retry_budget_active: false,
            pending_not_found_retry: None,
            login_rx_before: None,
            transport_stall_warned: false,
            pending_session_events: VecDeque::new(),
            session_event_in_flight: false,
            session_event_retry_at: None,
            first_reprobe_at: None,
            reprobe_tick_origin: None,
            reprobe_dequeued_at: None,
            usb: Arc::new(sw_pal::device_source::NativeUsbTopology),
            console_count: 0,
            queue: SessionQueue::new(),
            deferred_file_transfer_rejections: HashSet::new(),
            foreground: None,
            side_ops: HashMap::new(),
            queue_registered: false,
            stop: None,
            next_stop_id: 0,
            next_commit_id: 0,
            pending_commit: None,
            attach_failed_commit: Vec::new(),
            pending_bind_commit: None,
            restoring_release_commit: None,
            release_row_unsaved: false,
            release_persist_pending: false,
            retired_stops: VecDeque::new(),
            retired_drains: Vec::new(),
            bind_waits: Vec::new(),
            next_bind_wait_id: 0,
            bind_stall: None,
            released_hold: false,
            next_op_id: 0,
            next_uuid: 0,
            quiet_since: None,
            quiet: QuietState::default(),
            login_run: None,
            deferred_handoff_events: VecDeque::new(),
            foreground_reboot: false,
            reboot_abortable: None,
            reboot_aborted: None,
            last_boot_banner: None,
            drain_stalled: false,
            drain_timeout_epoch: None,
            placeholder: false,
            detect_bootloader: None,
            bootloader_lock: None,
            retired: false,
            released_by: None,
            released_at: None,
            released_reason: PyValue::Null,
            restored_release: None,
            lease: None,
            tcp_mirror_revocations: HashSet::new(),
            tombstones: Tombstones::new(),
            pending_ops: HashMap::new(),
            recovery_ops: HashMap::new(),
            background: IndexMap::new(),
            background_cmd_ids: Vec::new(),
            background_seq: 0,
            log_capture: None,
            capture_observer: crate::capture::CaptureObserver::new(),
            capture_env: CaptureEnv::default(),
            reboot_recovery: None,
            boot_lease_resume: false,
            replay_admission: None,
            force_recover: Vec::new(),
            next_force_id: 0,
            force_poll_after_clear: Vec::new(),
            self_test_probes: SelfTestProbes::default(),
            last_rx_dispatched: (0, 0),
            capture_finalize_pending: false,
            capture_finalize_explicit: HashSet::new(),
            pending_release: None,
            release_keep: None,
            released_input_gate: ReleasedInputGate::Off,
            last_input_barrier: 0,
            pending_auto_login: false,
            shutdown_requested: false,
            shutdown_complete: false,
            pending_bind: None,
            pending_bind_persist: false,
            #[cfg(feature = "test-fakes")]
            panic_events_remaining: 0,
            human: crate::human_console::HumanConsoleState::new(),
            pending_console_removals: HashMap::new(),
            pending_console_input_rejections: HashMap::new(),
            retained_human: None,
            fg_adm: None,
            self_test_suspend_gen: 0,
            self_test_evidence_gen: 0,
            input_drop_warned: std::collections::HashSet::new(),
            path_flavor: sw_pal::PalPathFlavor::Posix,
            stashed_human: None,
            worker_health: None,
            tick_close_hold: None,
            hold_release_kick: false,
            fg_cmd_timeout_s: 0.0,
            tick_close_interactive: HashSet::new(),
            replay_parked: None,
            fx_buf: Vec::new(),
            now_cache: 0,
            fg_origin: None,
            fg_trusted_human: false,
            fg_source: None,
            #[cfg(feature = "test-fakes")]
            last_error_observer: None,
            #[cfg(feature = "test-fakes")]
            retired_drain_replace_hook: None,
            flash_probe_id: None,
            flash_prev_state: None,
            pending_detach: None,
            startup_effects: Vec::new(),
        }
    }

    /// S2-PAR-wp510r R1: actor 啟動效果管理。
    pub fn push_startup_effect(&mut self, e: Effect) {
        self.startup_effects.push(e);
    }

    /// 取出啟動效果（actor 執行緒進入事件迴圈前執行）。S2-PAR-wp510r R6（審查 P8-7bb9935-5；設計 §3.1.7「新工作的
    /// 開埠：Pending／Permanent 不執行」）：交接凍結期間建構的出生即接管 session 不執行 `ClaimCustody`，改依凍結狀態處置
    /// （見 `startup_custody_under_freeze`）；未凍結時照舊回傳。
    pub fn take_startup_effects(&mut self) -> Vec<Effect> {
        let effects = std::mem::take(&mut self.startup_effects);
        let state = self.handoff_freeze_state();
        if state == crate::admission::HandoffFreezeState::Open {
            return effects;
        }
        let mut out = Vec::with_capacity(effects.len());
        for effect in effects {
            match effect {
                Effect::ClaimCustody { token, .. } if self.external_attach == Some(token) => {
                    out.extend(self.startup_custody_under_freeze(token, state));
                }
                other => out.push(other),
            }
        }
        out
    }

    /// 凍結期間出生即接管的處置。帳本紀錄已是本 session 的 `Held`，等同已收到 offer：撤回 `custody_open_effect` 設下的
    /// 開埠在途標記（開埠工作未提交），交給 offer 的凍結規則（`custody_offer`）——Pending 時把 offer 放進交接延後佇列，
    /// 撤銷凍結後重播並以同一 token 開埠；Permanent 時只關閉（`ClaimForStop(Freeze)`，不 adopt）。
    fn startup_custody_under_freeze(
        &mut self,
        token: u64,
        state: crate::admission::HandoffFreezeState,
    ) -> Vec<Effect> {
        self.custody_opening = false;
        self.open_real_path = None;
        if state == crate::admission::HandoffFreezeState::Pending {
            self.external_offer_pending = true;
            self.deferred_handoff_events
                .push_back(MailboxItem::Control(ControlEvent::CustodyOffer { token }));
            return Vec::new();
        }
        self.external_offer_pending = false;
        self.external_claimed = true;
        vec![Effect::ClaimForStop {
            token,
            cancel: crate::custody::CustodyCancel::Freeze,
            release_deadline: None,
        }]
    }

    /// P6：設定 human line mode 的路徑風格（daemon 依 `Pal.caps.path_flavor` 呼叫）。
    pub fn set_path_flavor(&mut self, flavor: sw_pal::PalPathFlavor) {
        self.path_flavor = flavor;
    }

    /// SC-28：TCP console 後端（human console 經 127.0.0.1 Telnet listener；SessionPublic 輸出 `console_endpoint`）。
    pub fn set_tcp_console(&mut self, on: bool) {
        self.human.tcp_console = on;
    }

    /// manager 注入目前裝置路徑／綁定世代的只讀查詢，避免重試事件使用入列時的舊快照。
    pub fn set_device_delivery_validator(&mut self, validator: DeviceDeliveryValidator) {
        self.device_delivery_validator = Some(validator);
    }

    fn device_delivery_current(&self, by_id: &str, real_path: &str, bind_gen: u64) -> bool {
        self.profile.device_by_id == by_id
            && self.binding_generation == bind_gen
            && self
                .device_delivery_validator
                .as_ref()
                .is_none_or(|validate| validate(by_id, real_path, bind_gen))
    }

    /// 處理一個事件；`now` 為 monotonic（Mono）。
    pub fn on_event_with_custody(
        &mut self,
        ev: MailboxItem,
        now: Mono,
        observation: Option<crate::custody::CustodyBarrier>,
    ) -> Effects {
        self.custody_observation = observation;
        self.custody_transfers.clear();
        let drain_pending_before = !self.retired_drains.is_empty()
            || self.stop.is_some()
            || self.pending_open_stop.is_some();
        // 所有 attach 結束點在同一出口檢查，包括早退、開埠失敗、取消與落盤回覆。
        let mut attach_replies: Vec<Reply> = self
            .pending_attach
            .as_ref()
            .map(|pending| pending.reply.clone())
            .into_iter()
            .collect();
        if let Some(PendingCommit::Attach { reply, .. }) = &self.pending_commit {
            attach_replies.push(reply.clone());
        }
        for pending in &self.attach_failed_commit {
            attach_replies.push(pending.reply.clone());
        }
        // device.attach 的成功回覆須等待 custody 接手確認；Python session.attach 是觀察既有作業，
        // 遇到在途 attach 應立即回覆，不能被同一個開埠作業的 custody barrier 延後。
        let incoming_device_attach = if let MailboxItem::Control(ControlEvent::Request {
            req: SessionRequest::DeviceAttach { .. } | SessionRequest::DeviceAttachRouted { .. },
            reply,
        }) = &ev
        {
            Some(reply.clone())
        } else {
            None
        };
        let effects = self.on_event(ev, now);
        let mut guarded = Vec::new();
        for effect in effects.0 {
            if let Effect::Reply(reply, _) = &effect {
                self.custody_release_shapes
                    .retain(|(saved, _)| !saved.same_channel(reply));
            }
            match effect {
                // 退休成功已在鎖內把所有權交給後繼作業；D2 落盤失敗則明確留為 parked。
                // 兩者是具名的移交結果，並非宣告 UART 已關閉，不能等待後繼工作的整段生命週期。
                Effect::Reply(reply, result)
                    if !self.retired
                        && (attach_replies
                            .iter()
                            .any(|pending| pending.same_channel(&reply))
                            || incoming_device_attach
                                .as_ref()
                                .is_some_and(|incoming| incoming.same_channel(&reply))
                                && result.as_ref().is_ok_and(|value| {
                                    value.get("ok") == Some(&PyValue::Bool(true))
                                        && value.get("recommended_action").is_none()
                                })) =>
                {
                    guarded.extend(self.attach_reply(reply, result, now));
                }
                other => guarded.push(other),
            }
        }
        guarded.extend(self.flush_custody_attach_replies(now));
        let drain_pending_after = !self.retired_drains.is_empty()
            || self.stop.is_some()
            || self.pending_open_stop.is_some();
        if drain_pending_before != drain_pending_after {
            self.publish_retired_drains();
        }
        self.custody_observation = None;
        self.custody_transfers.clear();
        Effects(guarded)
    }

    /// 處理一個 sans-IO 事件；帳本輸入由 on_event_with_custody 提供。
    pub fn on_event(&mut self, ev: MailboxItem, now: Mono) -> Effects {
        #[cfg(feature = "test-fakes")]
        if self.panic_events_remaining > 0 {
            self.panic_events_remaining -= 1;
            panic!("測試注入的 session actor panic");
        }

        self.start_next_active = false;
        let mut effects = self.dispatch_with_handoff(ev, now);
        effects.0.extend(self.human_gate_after_event(now));
        effects.0.extend(self.orphan_input_after_event(now));
        effects
    }

    /// 測試用（`test-fakes`）：快照 actor 持有的 human TX lane 是否已清空。
    #[cfg(feature = "test-fakes")]
    pub fn human_tx_lane_snapshot_for_test(&self) -> (bool, bool) {
        (
            self.human.lane.backlog_is_empty(),
            self.human.lane.in_flight().is_none(),
        )
    }

    fn dispatch_with_handoff(&mut self, ev: MailboxItem, now: Mono) -> Effects {
        match self.handoff_freeze_state() {
            crate::admission::HandoffFreezeState::Pending => {
                if Self::is_handoff_bypass_event(&ev) {
                    self.dispatch_event(ev, now, false)
                } else {
                    self.defer_handoff_event(ev, now)
                }
            }
            crate::admission::HandoffFreezeState::Permanent => {
                self.dispatch_handoff_permanent(ev, now)
            }
            crate::admission::HandoffFreezeState::Open => {
                let mut effects = self.replay_handoff_events(now);
                match self.handoff_freeze_state() {
                    crate::admission::HandoffFreezeState::Open => {
                        effects.0.extend(self.dispatch_event(ev, now, true).0);
                    }
                    crate::admission::HandoffFreezeState::Pending => {
                        if Self::is_handoff_bypass_event(&ev) {
                            effects.0.extend(self.dispatch_event(ev, now, false).0);
                        } else {
                            effects.0.extend(self.defer_handoff_event(ev, now).0);
                        }
                    }
                    crate::admission::HandoffFreezeState::Permanent => {
                        effects.0.extend(self.dispatch_handoff_permanent(ev, now).0);
                    }
                }
                effects
            }
        }
    }

    fn is_handoff_bypass_event(ev: &MailboxItem) -> bool {
        matches!(
            ev,
            MailboxItem::Control(ControlEvent::Request { .. })
                | MailboxItem::Control(ControlEvent::ShutdownGate { .. })
                | MailboxItem::Control(ControlEvent::ShutdownFlushWaiters)
                | MailboxItem::Control(ControlEvent::Shutdown { .. })
                // S2-PAR-wp510r R3（設計 §3.1.7）：`ClaimForStop` 的立即回饋，三種凍結狀態皆立即處理。
                | MailboxItem::Control(ControlEvent::CustodyClaimed { .. })
                // S2-PAR-wp510r 第 15 項：`ClaimByIdForRelease` 的立即回饋，三種凍結狀態皆立即處理。
                | MailboxItem::Control(ControlEvent::ReleaseClaimed { .. })
                // S2-PAR-wp510r R5（設計 §3.1.7）：`PrepareHandoffWorker`／`RetirePlaceholder` 的立即回饋，三種凍結狀態皆立即處理。
                | MailboxItem::Control(ControlEvent::HandoffWorkerPrepared { .. })
                | MailboxItem::Control(ControlEvent::RetireResult { .. })
                | MailboxItem::Control(ControlEvent::FlashSyncProbeStart { .. })
                | MailboxItem::Control(ControlEvent::FlashProbeReleased { .. })
                | MailboxItem::Control(ControlEvent::FlashSyncMatched { .. })
                | MailboxItem::Control(ControlEvent::FlashHolderGone { .. })
                | MailboxItem::Control(ControlEvent::RecoveryStart { .. })
        )
    }

    /// 已成立的凍結仍須讓既有工作與 drain 協定收斂；這些是完成回條／生命週期控制，不是背景狀態輸入。
    fn is_handoff_lifecycle_event(ev: &MailboxItem) -> bool {
        matches!(
            ev,
            MailboxItem::Control(
                ControlEvent::DeviceDetached { .. }
                    | ControlEvent::EvictCapture { .. }
                    | ControlEvent::ConsoleCountChanged { .. }
                    | ControlEvent::BridgeOpened { .. }
                    | ControlEvent::UartIoError { .. }
                    | ControlEvent::UartTxCompleted { .. }
                    | ControlEvent::DrainDataBarrier { .. }
                    | ControlEvent::WorkerStopped(_)
                    | ControlEvent::WorkerDrainTimeout { .. }
                    | ControlEvent::ShutdownFlushWaiters
                    | ControlEvent::RecoveryStart { .. }
                    // S2-PAR-wp510r R3（設計 §3.1.7）：帳本紀錄的關閉終態（Pending 延後、Permanent 處理）。
                    | ControlEvent::CustodyTerminal { .. }
                    // S2-PAR-wp510r R4（設計 §3.1.7）：W6 的 offer 通知（Pending 延後、Permanent 只關閉）。
                    | ControlEvent::CustodyOffer { .. }
                    // S2-PAR-wp510r R5（設計 §3.1.7）：佔位 Raw 的開埠結果（Pending 延後、Permanent 只關閉、不退休）。
                    | ControlEvent::PlaceholderOpened { .. }
                    | ControlEvent::OpFinished { .. }
                    | ControlEvent::LoginFinished { .. }
                    | ControlEvent::Timer(_)
                    | ControlEvent::StateCommitted { .. }
                    | ControlEvent::HumanTxCompleted { .. }
                    | ControlEvent::FlashSyncProbeStart { .. }
                    | ControlEvent::FlashProbeReleased { .. }
                    | ControlEvent::FlashSyncMatched { .. }
                    | ControlEvent::FlashHolderGone { .. }
            ) | MailboxItem::Data(DataEvent::ConsoleDisconnected { .. })
        )
    }

    fn defer_handoff_event(&mut self, ev: MailboxItem, now: Mono) -> Effects {
        if self.deferred_handoff_events.len() >= HANDOFF_DEFERRED_EVENTS_MAX {
            self.deps.registry.admission_gate().wait_handoff_settled();
            return self.dispatch_with_handoff(ev, now);
        }
        self.deferred_handoff_events.push_back(ev);
        Effects(Vec::new())
    }

    fn replay_handoff_events(&mut self, now: Mono) -> Effects {
        let mut effects = Effects(Vec::new());
        loop {
            match self.handoff_freeze_state() {
                crate::admission::HandoffFreezeState::Open => {
                    let Some(ev) = self.deferred_handoff_events.pop_front() else {
                        break;
                    };
                    effects.0.extend(self.dispatch_event(ev, now, true).0);
                }
                crate::admission::HandoffFreezeState::Pending => break,
                crate::admission::HandoffFreezeState::Permanent => {
                    effects
                        .0
                        .extend(self.discard_handoff_events_permanent(now).0);
                    break;
                }
            }
        }
        effects
    }

    fn discard_handoff_events_permanent(&mut self, now: Mono) -> Effects {
        let mut effects = Effects(Vec::new());
        while let Some(ev) = self.deferred_handoff_events.pop_front() {
            if Self::is_handoff_lifecycle_event(&ev) {
                effects.0.extend(self.dispatch_event(ev, now, false).0);
            }
        }
        effects
    }

    /// 已受理操作的收尾不得因永久凍結而失聯。Mailbox 全量分類（Python 對照位置見本項回報）：
    /// (a) 抑制會開啟或推進新工作：Control::{Request, DeviceAttached, DevicePresent, DeviceMissing, Tick, ConsoleConnected,
    ///     ConsoleScan}、Data::ConsoleInputBytes。Request 仍分派，但只能回唯讀資料或 admission 拒絕；不啟動新副作用。
    ///     Python 凍結 readiness／attach／lease／human TX：session_manager.py:1127-1137, 2488-2504, 2572-2579。
    /// (b) 保留已受理操作的完成、逾時與收尾：Control::{Shutdown, ShutdownFlushWaiters, DeviceDetached, EvictCapture,
    ///     ConsoleCountChanged, BridgeOpened, UartIoError, UartTxCompleted, DrainDataBarrier, WorkerStopped,
    ///     WorkerDrainTimeout, OpFinished, LoginFinished, StateCommitted, HumanTxCompleted, FlashSyncProbeStart,
    ///     FlashProbeReleased, FlashSyncMatched, FlashHolderGone}、Timer::{BootQuietExpired, LeaseExpiry,
    ///     DrainTimeout, ForceRecoverPoll, BindWaitTimeout, BindStallSettle}、Data::ConsoleDisconnected；S2-PAR-wp510r R5 的
    ///     `PlaceholderOpened`（Pending 延後；Permanent 只關閉、不退休）。立即回饋 `HandoffWorkerPrepared`、`RetireResult`
    ///     三種狀態都立即處理（凍結時不發 `OpenPlaceholderRaw`、RetirePlaceholder 在鎖內看到凍結即不退休）。Request 中的
    ///     `ReleaseDeadlineElapsed`（wp510r R3）只回覆既有 release waiter，三種狀態都處理。BridgeOpened／LoginFinished 僅結算凍結前已
    ///     接受的開啟／探測，不在凍結後繼續 readiness。Python 收尾對照：session_manager.py:1734-1792, 4443-4462,
    ///     8042-8064, 8067-8088；console close：uart_io.py:1505-1525。
    /// (c) Data::UartRxChunk 依 rulings/s2.md「P8X-9e51abd-1 降為 Low」維持現況，不在本項改 RX 記帳
    ///     （Python 對照：session_manager.py:4622-4670）。
    fn dispatch_handoff_permanent(&mut self, ev: MailboxItem, now: Mono) -> Effects {
        let mut effects = self.discard_handoff_events_permanent(now);
        if Self::is_handoff_bypass_event(&ev) || Self::is_handoff_lifecycle_event(&ev) {
            effects.0.extend(self.dispatch_event(ev, now, false).0);
        }
        effects
    }

    fn dispatch_event(&mut self, ev: MailboxItem, now: Mono, finalize: bool) -> Effects {
        let explicit_tick = matches!(&ev, MailboxItem::Control(ControlEvent::Tick));
        self.now_cache = now;
        let mut effects = Effects(Vec::new());
        if self.retired {
            // S2-PAR-wp510r R5（設計 §3.1.3 `retired`）：佔位已退休，身分不再存在（Python 已自 `_sessions` 移除，之後以該身分
            // 解析一律查無，`origin/main:sw_core/session_manager.py:3640-3653`）。
            match ev {
                MailboxItem::Control(ControlEvent::Request { reply, .. }) => {
                    effects.push(Effect::Reply(
                        reply,
                        Ok(self.selector_error("SESSION_NOT_FOUND")),
                    ));
                }
                MailboxItem::Control(ControlEvent::Shutdown { reply }) => {
                    self.shutdown_complete = true;
                    effects.push(Effect::Reply(reply, Ok(pydict! { "ok" => true })));
                }
                MailboxItem::Control(ControlEvent::ShutdownFlushWaiters) => {
                    self.shutdown_requested = true;
                    self.flush_shutdown_phase1_waiters(&mut effects.0);
                }
                MailboxItem::Control(ControlEvent::ShutdownGate { reply }) => {
                    self.flush_shutdown_queue();
                    effects.push(Effect::Reply(reply, Ok(pydict! { "ok" => true })));
                }
                MailboxItem::Control(ControlEvent::RecoveryStart { reply, .. }) => {
                    let _ = reply.try_send(None);
                }
                _ => {}
            }
            return effects;
        }
        match ev {
            MailboxItem::Control(ControlEvent::Request { req, reply }) => {
                effects.0.extend(self.handle_request(req, reply, now));
            }
            MailboxItem::Control(ControlEvent::ShutdownGate { reply }) => {
                self.flush_shutdown_queue();
                effects.push(Effect::Reply(reply, Ok(pydict! { "ok" => true })));
            }
            MailboxItem::Control(ControlEvent::ShutdownFlushWaiters) => {
                self.shutdown_requested = true;
                self.flush_shutdown_phase1_waiters(&mut effects.0);
            }
            MailboxItem::Control(ControlEvent::Shutdown { reply }) => {
                effects
                    .0
                    .extend(self.begin_stop(StopKind::Shutdown, Some(reply), now).0);
            }
            MailboxItem::Control(ControlEvent::DeviceAttached { by_id, real_path }) => {
                // watcher 的目前裝置事實與「重試開埠」分開：合法改指即使在 READY／FLASHING 也要供 self-test／收尾讀取，
                // 但先以 manager 目前路徑重驗；送達義務不能走這條不帶原綁定世代的觀測入口。
                if self.device_delivery_current(&by_id, &real_path, self.binding_generation) {
                    self.device_present = true;
                    self.known_real_path = Some(real_path.clone());
                    effects
                        .0
                        .extend(self.device_attached(&by_id, &real_path, false, now));
                }
            }
            MailboxItem::Control(ControlEvent::DevicePresent { by_id, real_path }) => {
                if self.device_delivery_current(&by_id, &real_path, self.binding_generation) {
                    self.device_present = true;
                    self.known_real_path = Some(real_path);
                }
            }
            MailboxItem::Control(ControlEvent::DeviceAttachedRetry {
                by_id,
                real_path,
                bind_gen,
            }) => {
                if self.device_delivery_current(&by_id, &real_path, bind_gen) {
                    effects
                        .0
                        .extend(self.device_attached(&by_id, &real_path, false, now));
                }
            }
            MailboxItem::Control(ControlEvent::DeviceDetached { by_id, reason }) => {
                if by_id == self.profile.device_by_id {
                    self.device_present = false;
                    self.known_real_path = None;
                    self.cancel_not_found_retry();
                }
                // P8 Task 9（編排者裁決 2026-11-08）：manager 已標 flash-critical、ProbeStart 尚未到時對齊 Python 略過。
                // P8 Task 8（SC-32）：Probe／FLASHING 期間延後到 flash 結束後再 reconcile（#83 RACE-2）。
                let own = by_id == self.profile.device_by_id;
                let skipped = own && self.flash_critical_skips_detach();
                if !skipped && (!own || !self.flash_defer_detach(reason)) {
                    effects.0.extend(self.device_detached(&by_id, reason, now));
                }
            }
            MailboxItem::Control(ControlEvent::DeviceMissing) => {
                self.mark_missing_device(now);
            }
            MailboxItem::Control(ControlEvent::EvictCapture { cmd_id }) => {
                self.drop_background_capture(&cmd_id);
            }
            MailboxItem::Control(ControlEvent::ConsoleCountChanged { count }) => {
                self.console_count = count;
            }
            MailboxItem::Control(ControlEvent::BridgeOpened { epoch_hint, result }) => {
                effects
                    .0
                    .extend(self.bridge_opened(epoch_hint, result, now));
            }
            MailboxItem::Control(ControlEvent::CustodyClaimed { token, outcome }) => {
                effects.0.extend(self.custody_claimed(token, outcome, now));
            }
            MailboxItem::Control(ControlEvent::ReleaseClaimed { by_id, claims }) => {
                effects.0.extend(self.release_claimed(by_id, claims, now));
            }
            MailboxItem::Control(ControlEvent::CustodyTerminal {
                token,
                closed,
                error,
            }) => {
                effects
                    .0
                    .extend(self.custody_terminal(token, closed, error, now));
            }
            MailboxItem::Control(ControlEvent::CustodyOffer { token }) => {
                effects.0.extend(self.custody_offer(token, now));
            }
            MailboxItem::Control(ControlEvent::PlaceholderOpened {
                token,
                result,
                cancel,
            }) => {
                effects
                    .0
                    .extend(self.placeholder_opened(token, result, cancel, now));
            }
            MailboxItem::Control(ControlEvent::HandoffWorkerPrepared { token, result }) => {
                effects
                    .0
                    .extend(self.handoff_worker_prepared(token, result, now));
            }
            MailboxItem::Control(ControlEvent::RetireResult { token, outcome }) => {
                effects.0.extend(self.retire_result(token, outcome, now));
            }
            MailboxItem::Control(ControlEvent::UartIoError { epoch, reason }) => {
                if self.generations.conn_epoch == Some(epoch) {
                    if self.stop.is_none() {
                        self.set_last_error(Some(format!("BRIDGE_DOWN:{reason}")), None);
                    }
                    if reason == "TX_LEDGER_SATURATED" {
                        effects.0.push(Effect::Warn(format!(
                            "session {} TX 帳本未結算 op 達 {TX_LEDGER_LIVE_MAX} 上限，以 IoError drain 收斂（R1-F8）",
                            self.profile.com,
                        )));
                    }
                    effects
                        .0
                        .extend(self.begin_stop(StopKind::IoError, None, now).0);
                    // P8 Task 8（SC-32）：begin_stop 已清 flash_mode；Probe／FLASHING 期間延後的 detach 併入本次 drain。
                    effects.0.extend(self.flash_reconcile_detach(now));
                }
            }
            MailboxItem::Control(ControlEvent::UartTxCompleted {
                epoch,
                op_id,
                confirmed_bytes,
                unknown,
            }) => {
                if self.generations.conn_epoch == Some(epoch) {
                    self.last_tx_mono = now;
                    self.last_tx_at = Some((self.deps.wall_iso)());
                    effects.0.extend(self.reboot_tx_settled(
                        epoch,
                        op_id,
                        confirmed_bytes,
                        unknown,
                        now,
                    ));
                }
            }
            MailboxItem::Control(ControlEvent::DrainDataBarrier { reply, .. }) => {
                // Python RX callback 在取得 drain lock 前同步完成 capture；Rust 的 RX 先進 data lane。
                // Mailbox 僅在 barrier 前的 data dispatch 完成後交付此事件，故此處才停止 capture。
                self.detach_captures();
                let _ = reply.try_send(());
            }
            MailboxItem::Control(ControlEvent::WorkerStopped(receipt)) => {
                effects.0.extend(self.worker_stopped(receipt, now));
            }
            MailboxItem::Control(ControlEvent::WorkerDrainTimeout { epoch, stop_id }) => {
                effects
                    .0
                    .extend(self.mark_drain_timeout(epoch, stop_id, now));
            }
            MailboxItem::Control(ControlEvent::OpFinished {
                op_id,
                epoch,
                outcome,
                ..
            }) => {
                effects
                    .0
                    .extend(self.op_finished(op_id, epoch, outcome, now));
            }
            MailboxItem::Control(ControlEvent::RecoveryStart {
                op_id,
                epoch,
                reply,
            }) => {
                let current = !self.retired
                    && !self.shutdown_requested
                    && self.stop.is_none()
                    && self.pending_open_stop.is_none()
                    && self.generations.conn_epoch == Some(epoch)
                    && self.pending_ops.contains_key(&op_id)
                    && self.reboot_aborted != Some(op_id);
                let rescue_op = if current {
                    self.invalidate_input(InvalidateReason::Recovery, &mut effects.0);
                    Some(self.recovery_op_for(op_id))
                } else {
                    None
                };
                let _ = reply.try_send(rescue_op);
            }
            MailboxItem::Control(ControlEvent::LoginFinished {
                epoch,
                fsm_gen,
                result,
                ..
            }) => {
                effects
                    .0
                    .extend(self.login_finished(epoch, fsm_gen, result, now));
            }
            MailboxItem::Control(ControlEvent::Timer(timer)) => {
                effects.0.extend(self.timer(timer, now));
            }
            MailboxItem::Control(ControlEvent::SessionEventDelivered { name, delivered }) => {
                if self.pending_session_events.front() == Some(&name) {
                    self.session_event_in_flight = false;
                    if delivered {
                        self.pending_session_events.pop_front();
                        self.session_event_retry_at = None;
                    } else {
                        self.session_event_retry_at = Some(now.saturating_add(1_000_000_000));
                    }
                }
            }
            MailboxItem::Control(ControlEvent::Tick | ControlEvent::CheckDeadlines | ControlEvent::AdmissionChanged) => {
                // 與其他喚醒共用下方的期限推進，單次事件只處理一次。
            }
            MailboxItem::Control(ControlEvent::StateCommitted { commit_id, result }) => {
                effects
                    .0
                    .extend(self.state_committed(commit_id, result, now));
            }
            MailboxItem::Data(DataEvent::UartRxChunk {
                epoch,
                rx_seq,
                received_at,
                wal_seq,
                bytes,
            }) => {
                if !bytes.is_empty() && self.generations.conn_epoch == Some(epoch) {
                    // 引擎持久化的 edge latch 決定是否發出恢復；新 actor 的第一筆 RX 也能解除舊 STALL。
                    effects.0.push(Effect::SessionEvent("transport_recovered"));
                    self.last_rx_at = Some(self.wall_iso());
                }
                effects
                    .0
                    .extend(self.rx_chunk(epoch, rx_seq, &bytes, wal_seq, received_at, now));
            }
            MailboxItem::Data(DataEvent::UartRxMerged {
                epoch,
                segments,
                bytes,
                ..
            }) => {
                if !bytes.is_empty() && self.generations.conn_epoch == Some(epoch) {
                    effects.0.push(Effect::SessionEvent("transport_recovered"));
                    // 最後一段到達的時間，與下方 `rx_chunk` 記下的 `last_rx_mono`（`last_rx_age_s`）是同一刻。
                    let arrived = segments.last().map_or(now, |segment| segment.received_at);
                    let at = arrived.max(self.last_rx_mono).min(now);
                    self.last_rx_at = Some(self.deps.wal.wall_iso_at_mono(at));
                }
                // C9：逐段處理，解碼、清理與開機判定的邊界和逐段發布相同；判定以各段實際到達的時間為準，不受合併與
                // 排隊影響，也不早於已處理的 RX。
                let mut start = 0;
                for segment in segments {
                    let at = segment.received_at.max(self.last_rx_mono).min(now);
                    effects.0.extend(self.rx_chunk(
                        epoch,
                        segment.rx_seq,
                        &bytes[start..segment.end],
                        segment.wal_seq,
                        segment.received_at,
                        at,
                    ));
                    start = segment.end;
                }
            }
            // P6 Slice 2.2 console 事件（07 Task 6；`session_core/console.rs`）。
            MailboxItem::Data(DataEvent::ConsoleInputBytes {
                client_id,
                client_lifetime,
                input_epoch,
                bytes,
            }) => {
                effects.0.extend(self.console_input(
                    &client_id,
                    client_lifetime,
                    input_epoch,
                    bytes,
                    now,
                ));
            }
            MailboxItem::Data(DataEvent::ConsoleDisconnected {
                client_id,
                client_lifetime,
            }) => {
                effects
                    .0
                    .extend(self.console_disconnected(&client_id, client_lifetime));
            }
            MailboxItem::Data(DataEvent::ConsoleInputBarrier { token, dropped }) => {
                effects.0.extend(self.console_input_barrier(token, dropped));
            }
            #[cfg(feature = "test-fakes")]
            MailboxItem::Data(DataEvent::TestBarrier { .. }) => {}
            MailboxItem::Control(ControlEvent::ConsoleConnected {
                client_id,
                client_lifetime,
                label,
                vtty,
                kind,
                close_gen,
            }) => {
                effects.0.extend(self.console_connected(
                    client_id,
                    client_lifetime,
                    label,
                    vtty,
                    kind,
                    close_gen,
                    now,
                ));
            }
            MailboxItem::Control(ControlEvent::ConsoleScan { scan, source }) => {
                effects.0.extend(self.console_scan(scan, source, now));
            }
            MailboxItem::Control(ControlEvent::HumanTxCompleted { tag, report }) => {
                effects.0.extend(self.human_tx_completed(tag, report, now));
            }
            #[cfg(feature = "test-fakes")]
            MailboxItem::Control(ControlEvent::TestHumanLaneSnapshot { reply }) => {
                let _ = reply.try_send(crate::mailbox::HumanLaneSnapshot::default());
            }
            #[cfg(feature = "test-fakes")]
            MailboxItem::Control(ControlEvent::TestHumanLaneSeed { reply, .. }) => {
                let _ = reply.try_send(false);
            }
            // P8 Task 8 FLASHING 仲裁（`session_core/flash.rs`）。
            MailboxItem::Control(ControlEvent::FlashSyncProbeStart { probe_id, reply }) => {
                effects
                    .0
                    .extend(self.flash_probe_start(probe_id, reply, now));
            }
            MailboxItem::Control(ControlEvent::FlashProbeReleased { probe_id }) => {
                effects.0.extend(self.flash_probe_released(probe_id, now));
            }
            MailboxItem::Control(ControlEvent::FlashSyncMatched { probe_id, reply }) => {
                effects
                    .0
                    .extend(self.flash_sync_matched(probe_id, reply, now));
            }
            MailboxItem::Control(ControlEvent::FlashHolderGone { probe_id, reply }) => {
                effects
                    .0
                    .extend(self.flash_holder_gone(probe_id, reply, now));
            }
            #[cfg(feature = "test-fakes")]
            MailboxItem::Control(ControlEvent::ArmPanic { count }) => {
                self.arm_panic_on_next_events(count);
            }
        }
        // 閘門解除或工作完成就是新的喚醒來源；已逾期但先前被阻擋的工作不等保底。
        self.arm_first_reprobe(now);
        // 舊 Tick 仍可明確要求收尾；一般事件只處理真正到期的 capture，避免零秒窗口在同時刻提早封口。
        self.finalize_due_background_captures(now, !explicit_tick);
        effects.0.extend(self.tick(now));
        // BC-40（O2、O3）：所有開埠終態、保管終態與排空回條都在這裡收斂，不逐一列舉來源。
        effects.0.extend(self.converge(now));
        // issue 325（BC-38 R7，V053-f8730cc-2、-5）：boot_interrupt lease 不論由哪條路徑結束（close、到期 timer、tick、
        // 惰性到期、DF-20），或結束時在途的 op／登入 run／READY recover 剛結束，都在同一個事件內重新評估，不逐一列舉來源。
        self.resume_after_boot_lease(now);
        if !finalize {
            return effects;
        }
        if std::mem::take(&mut self.hold_release_kick) && !self.fg_slot_busy() {
            effects.0.extend(self.start_next(now));
        }
        effects.0.extend(self.release_force_polls(now));
        // P6 Task 7：retained human 還原（READY／ATTACHED）與緩衝效果併入（LeaseIndex 先於 Reply）。
        self.restore_retained_human(now);
        self.drain_fx_buf(&mut effects.0);
        // P7 Task 10／16-wire：發布命令或有效 replay_hold 的忙碌狀態（合併裁決 D8、EVT-D-L1）。
        // interactive open／send 本身不計前景命令；狀態供 reader agent log 與 EventEngine 共用。
        self.publish_foreground_busy();
        // 通知與 WARNING 各自去重。保存失敗時保留順序，恢復通知不得越過尚未交付的 STALL。
        let mut first_events = Vec::new();
        effects.0.retain(|effect| {
            if let Effect::SessionEvent(name) = effect {
                if self.pending_session_events.back() != Some(name) {
                    self.pending_session_events.push_back(name);
                    first_events.push(Effect::PrepareSessionEvent(name));
                }
                false
            } else { true }
        });
        // 先固定決定，再發布同事件的 RPC 回覆；避免呼叫端收到回覆後啟停搶在快照之前。
        first_events.append(&mut effects.0);
        effects.0 = first_events;
        if !self.session_event_in_flight && self.session_event_retry_at.is_none_or(|at| now >= at) {
            if let Some(name) = self.pending_session_events.front() {
                self.session_event_in_flight = true;
                self.session_event_retry_at = None;
                effects.0.push(Effect::SessionEvent(name));
            }
        }
        effects
    }

    /// `to_public_dict()` 的 capture 子 dict。計數由 reader 端 `CaptureObserver` 即時累加（Python `_on_bridge_rx` 寫
    /// `active_capture.line_count`；審查 a0cad06_4221ba2 397a473-1）；`counts` 給定時沿用呼叫端已取的同一快照
    /// （`log_status` 頂層與巢狀一致，審查 71fe017_27b5bf4 P7-27b5bf4-1）。
    fn capture_value(&self, counts: Option<(u64, u64)>) -> PyValue {
        let Some(cap) = &self.log_capture else {
            return PyValue::Null;
        };
        let (line_count, byte_count) = counts.unwrap_or_else(|| {
            self.capture_observer
                .counts(&cap.capture_id)
                .unwrap_or((cap.line_count, cap.byte_count))
        });
        let mut d = PyDict::new();
        d.insert("capture_id", PyValue::from(cap.capture_id.clone()));
        d.insert("log_path", PyValue::from(cap.log_path.clone()));
        d.insert("status", PyValue::from(cap.status));
        d.insert("line_count", py_int(line_count as i128));
        d.insert("byte_count", py_int(byte_count as i128));
        PyValue::Dict(d)
    }

    fn passive_transport_health(&self, now: Mono) -> Option<PyValue> {
        if self.recovering
            || self.stop.is_some()
            || self.is_passthrough()
            || !matches!(self.state, SessionState::Attached | SessionState::Ready)
        {
            return None;
        }
        let epoch = self.generations.conn_epoch?;
        let input = self.deps.rx.passive_transport_snapshot(epoch, now)?;
        let health = crate::transport_stall::classify_passive_transport(input)?;
        let busid = if health.status
            == crate::transport_stall::PassiveTransportStatus::StallSuspected
        {
            self.open_real_path
                .as_deref()
                .or(self.attached_real_path.as_deref())
                .or(self.known_real_path.as_deref())
                .and_then(|path| self.usb.usb_busid(path))
        } else {
            None
        };
        let hint = crate::transport_stall::passive_transport_hint(
            health,
            busid.as_deref(),
            self.path_flavor == sw_pal::PalPathFlavor::Windows,
        );
        let evidence = match health.status {
            crate::transport_stall::PassiveTransportStatus::RxQuiet => {
                vec![PyValue::from("rx_silence")]
            }
            crate::transport_stall::PassiveTransportStatus::StallSuspected => vec![
                PyValue::from("rx_silence"),
                PyValue::from("confirmed_tx_without_rx"),
            ],
        };
        let mut out = PyDict::new();
        out.insert("status", PyValue::from(health.status.as_str()));
        out.insert("evidence", PyValue::from(evidence));
        out.insert(
            "rx_age_s",
            PyValue::Float(py_round(health.rx_age_s, 1)),
        );
        out.insert(
            "tx_wait_s",
            health
                .tx_wait_s
                .map(|wait| PyValue::Float(py_round(wait, 1)))
                .unwrap_or(PyValue::Null),
        );
        out.insert(
            "bridge_generation",
            py_int(self.generations.bridge_generation as i128),
        );
        out.insert("busid", option_string(busid.as_deref()));
        out.insert(
            "corroboration",
            PyValue::from("not_collected"),
        );
        out.insert("hint", PyValue::from(hint));
        Some(PyValue::Dict(out))
    }

    /// 02 §6.1 欄位順序的 `SessionPublic`＋SC-04 兩欄。
    pub fn public(&self, now: Mono, ctx: &PublicCtx) -> PyDict {
        let (rx_bytes, rx_rate) = if self.generations.conn_epoch.is_some() {
            let (bytes, rate) = self.deps.rx.rx_stats(now);
            (Some(bytes), Some(rate))
        } else {
            (None, None)
        };
        let idle_for_ms = self
            .idle_ms(now)
            .map(|n| PyValue::Int(PyInt::Small(n as i128)))
            .unwrap_or(PyValue::Null);
        let boot_quiet_remaining = self
            .quiet
            .remaining_s(now)
            .map(PyValue::from)
            .unwrap_or(PyValue::Null);
        let reconfirm_remaining = self
            .quiet
            .reconfirm_remaining_s(now)
            .map(PyValue::from)
            .unwrap_or(PyValue::Null);
        // `session_manager.py:898-902`：與其他欄位共用同一個 `now_mono`；等待中 `round(until - now, 1)`，否則 None。
        let boot_evidence_remaining = self
            .quiet
            .boot_evidence_wait_remaining_s(now)
            .map(PyValue::from)
            .unwrap_or(PyValue::Null);
        // Python：`len(background_cmd_ids) + (1 if foreground_busy else 0)`（審查 F27）。
        let outstanding = self.background_cmd_ids.len() + usize::from(self.foreground_busy());
        let expected_duration = self
            .foreground
            .as_ref()
            .and_then(|grant| {
                grant
                    .cmd_id
                    .as_deref()
                    .and_then(|id| self.deps.registry.get_meta(id))
                    .and_then(|record| record.get("expected_duration_s").cloned())
                    .filter(|v| !v.is_null())
            })
            .unwrap_or(PyValue::Null);

        let mut out = PyDict::new();
        out.insert("session_id", PyValue::from(self.sid.clone()));
        out.insert(
            "profile",
            PyValue::from(self.profile.template.profile_name.clone()),
        );
        out.insert("com", PyValue::from(self.profile.com.clone()));
        out.insert("alias", PyValue::from(self.profile.alias.clone()));
        out.insert("act_no", PyValue::from(self.profile.act_no.clone()));
        out.insert(
            "device_by_id",
            PyValue::from(self.profile.device_by_id.clone()),
        );
        out.insert(
            "platform",
            PyValue::from(self.profile.template.platform.clone()),
        );
        out.insert("profile_source", PyValue::from(self.profile_source.clone()));
        out.insert(
            "command_capable",
            PyValue::from(self.profile.template.command_capable()),
        );
        out.insert("state", PyValue::from(self.state.as_str()));
        out.insert("last_error", option_string(self.last_error.as_deref()));
        out.insert(
            "last_error_detail",
            option_string(self.last_error_detail.as_deref()),
        );
        out.insert("detached_at", option_string(self.detached_at.as_deref()));
        out.insert(
            "last_ready_at",
            option_string(self.last_ready_at.as_deref()),
        );
        out.insert("vtty", option_string(ctx.vtty.as_deref()));
        out.insert(
            "attached_real_path",
            option_string(self.attached_real_path.as_deref()),
        );
        out.insert(
            "bridge_generation",
            py_int(self.generations.bridge_generation as i128),
        );
        if let Some(health) = self.passive_transport_health(now) {
            out.insert("transport_health", health);
        }
        out.insert("recovering", PyValue::from(self.recovering));
        out.insert(
            "interactive_session_id",
            option_string(self.lease.as_ref().map(|l| l.interactive_id.as_str())),
        );
        out.insert("foreground_busy", PyValue::from(self.foreground_busy()));
        out.insert("fg_cmd_expected_duration_s", expected_duration);
        out.insert("console_count", py_int(ctx.console_count));
        out.insert(
            "last_state_change_at",
            option_string(self.last_state_change_at.as_deref()),
        );
        out.insert("last_rx_at", option_string(self.last_rx_at.as_deref()));
        out.insert("last_tx_at", option_string(self.last_tx_at.as_deref()));
        out.insert(
            "last_probe_at",
            option_string(self.last_probe_at.as_deref()),
        );
        out.insert(
            "reprobe_attempts",
            py_int(i128::from(self.reprobe.attempts)),
        );
        // Python `next_reprobe_at` 為 `time.monotonic()` 秒（float）。
        out.insert(
            "next_reprobe_at",
            self.reprobe.next_reprobe_at.map_or(PyValue::Null, |m| {
                PyValue::Float(m as f64 / 1_000_000_000.0)
            }),
        );
        out.insert("reprobe_exhausted", PyValue::from(self.reprobe.exhausted));
        out.insert("boot_quiet_remaining_s", boot_quiet_remaining);
        out.insert("ready_reconfirm_pending", PyValue::from(self.quiet.pending));
        out.insert("ready_reconfirm_failed", PyValue::from(self.quiet.failed));
        out.insert("ready_reconfirm_remaining_s", reconfirm_remaining);
        out.insert("boot_evidence_wait_remaining_s", boot_evidence_remaining);
        out.insert("idle_for_ms", idle_for_ms);
        out.insert("last_rx_age_s", age_s(self.last_rx_mono, now));
        out.insert("last_tx_age_s", age_s(self.last_tx_mono, now));
        out.insert(
            "rx_bytes_last_10s",
            rx_bytes.map(|n| py_int(n as i128)).unwrap_or(PyValue::Null),
        );
        out.insert(
            "rx_rate_bps",
            rx_rate.map(|n| py_int(n as i128)).unwrap_or(PyValue::Null),
        );
        out.insert("outstanding_commands", py_int(outstanding as i128));
        out.insert(
            "activity_classification",
            PyValue::from(self.activity_classification(now)),
        );
        out.insert("released_by", option_string(self.released_by.as_deref()));
        out.insert("released_at", option_string(self.released_at.as_deref()));
        out.insert("released_reason", self.released_reason.clone());
        out.insert("capture", self.capture_value(None));
        out.insert("drain_stalled", PyValue::from(self.drain_stalled));
        out.insert(
            "drain_timeout_epoch",
            self.drain_timeout_epoch
                .map(|n| py_int(n as i128))
                .unwrap_or(PyValue::Null),
        );
        if let Some(endpoint) = &ctx.console_endpoint {
            out.insert("console_endpoint", option_string(endpoint.as_deref()));
        }
        out
    }

    /// actor 在事件之間發布，停住時仍可讀取最後已知的非空欄位。
    pub(crate) fn list_status(&self, now: Mono) -> SessionListStatus {
        SessionListStatus {
            state: self.state,
            bridge_generation: self.generations.bridge_generation,
            recovering: self.recovering,
            foreground_busy: self.foreground_busy(),
            console_count: self.public_console_count(),
            reprobe_attempts: self.reprobe.attempts,
            reprobe_exhausted: self.reprobe.exhausted,
            ready_reconfirm_pending: self.quiet.pending,
            ready_reconfirm_failed: self.quiet.failed,
            outstanding_commands: self.background_cmd_ids.len() + usize::from(self.foreground_busy()),
            activity_classification: self.activity_classification(now),
            drain_stalled: self.drain_stalled,
        }
    }

    pub fn state(&self) -> SessionState {
        self.state
    }

    pub fn session_id(&self) -> &str {
        &self.sid
    }

    pub fn generations(&self) -> &Generations {
        &self.generations
    }

    /// 只供測試（test-fakes）：收斂窮舉（`tests/v053_convergence.rs`）讀取的在途標記快照，同時作為去重指紋。
    #[cfg(feature = "test-fakes")]
    pub fn convergence_probe(&self) -> ConvergenceProbe {
        ConvergenceProbe {
            state: format!("{:?}", self.state),
            last_error: self.last_error.clone(),
            released_provenance: self.released_by.is_some()
                || self.released_at.is_some()
                || self.released_reason != PyValue::Null,
            bridge: self.generations.conn_epoch.is_some(),
            open_in_flight: self.open_in_flight(),
            open_real_path: self.open_real_path.clone(),
            pending_attach: self
                .pending_attach
                .as_ref()
                .map(|pending| (pending.session_attach, pending.placeholder.is_some())),
            external_attach: self.external_attach.is_some(),
            external_offer_pending: self.external_offer_pending,
            external_claimed: self.external_claimed,
            custody_opening: self.custody_opening,
            pending_commit_attach: matches!(
                &self.pending_commit,
                Some(PendingCommit::Attach { .. })
            ),
            pending_commit: self.pending_commit.is_some()
                || self.pending_bind_commit.is_some()
                || !self.attach_failed_commit.is_empty(),
            pending_bind_commit: self
                .pending_bind_commit
                .as_ref()
                .map(|pending| (pending.waiters.len(), pending.replugged)),
            attach_failed_commits: self.attach_failed_commit.len(),
            pending_open_stop: self
                .pending_open_stop
                .as_ref()
                .map(|pending| format!("{:?}/{:?}", pending.kind, pending.post_kind)),
            pending_open_stop_flags: self.pending_open_stop.as_ref().map(|pending| {
                (
                    pending.stalled,
                    pending.close_failed,
                    pending.already_released,
                    pending.custody_clear_token.is_some(),
                    pending.custody_clear_closed,
                )
            }),
            stop: self
                .stop
                .as_ref()
                .map(|stop| format!("{:?}/{:?}/{}", stop.kind, stop.post_kind, stop.from_open)),
            stop_stalled: self.stop.as_ref().is_some_and(|stop| stop.stalled),
            retired_drains: self.retired_drains.len(),
            retired_failed: self
                .retired_drains
                .iter()
                .filter(|entry| entry.receipt == RetiredReceipt::Failed)
                .count(),
            bind_waits: self.bind_waits.len(),
            bind_waits_release_joined: self.bind_waits.iter().any(|wait| wait.release_joined),
            bind_stall: self
                .bind_stall
                .map(|stall| (self.released_hold, stall.timer.is_some())),
            custody_clear_retry: self.custody_clear_retry_token.is_some(),
            reprobe: (self.reprobe.attempts, self.reprobe.exhausted),
            open_removal: self
                .open_removal
                .map(|removal| (removal.detached, removal.replugged)),
            owed_reopen: self.owed_reopen.map(|owed| match owed {
                OwedReopen::Reattach => "Reattach",
                OwedReopen::Direct => "Direct",
            }),
            reattach_pending: self.reattach_pending,
            device_present: self.device_present,
            known_real_path: self.known_real_path.clone(),
            rebound_absorb_attach: self.rebound_absorb_attach,
            attach_seen_during_open_stop: self.attach_seen_during_open_stop,
            attach_absorbed_by_open: self.attach_absorbed_by_open,
            open_cancel_cause_pending: self.open_cancel_cause_pending,
            shutdown_requested: self.shutdown_requested,
            shutdown_complete: self.shutdown_complete,
            drain_stalled: self.drain_stalled,
            close_unconfirmed: self.close_unconfirmed(),
            login_run: self.login_run.is_some(),
            not_found_retry: self.pending_not_found_retry.is_some(),
            release_persist_pending: self.release_persist_pending,
            pending_bind: self.pending_bind.is_some(),
        }
    }

    /// 只供測試（test-fakes）：直接設定狀態（例如 FLASHING 碼映射）。
    #[cfg(feature = "test-fakes")]
    pub fn force_state(&mut self, s: SessionState) {
        self.set_state_with(s, 0, LeaveReadyQueue::Untouched);
    }

    /// 只供測試（test-fakes）：下一個事件處理時 panic（actor panic 隔離測試用）。
    #[cfg(feature = "test-fakes")]
    pub fn arm_panic_on_next_event(&mut self) {
        self.panic_events_remaining = 1;
    }

    /// 只供測試（test-fakes）：連續注入多次 actor 事件 panic。
    #[cfg(feature = "test-fakes")]
    pub fn arm_panic_on_next_events(&mut self, count: u8) {
        self.panic_events_remaining = count;
    }

    /// 只供測試（test-fakes）：建立 last_error/detail 組合以驗證值改變時的清除語意。
    #[cfg(feature = "test-fakes")]
    pub fn set_last_error_for_test(&mut self, error: Option<&str>, detail: Option<&str>) {
        self.set_last_error(error.map(str::to_string), detail.map(str::to_string));
    }

    /// 只供測試（test-fakes）：設定／讀取私有帳密告警去重旗標，驗證手動 attach 會重置它。
    #[cfg(feature = "test-fakes")]
    pub fn set_credentials_warned_for_test(&mut self, value: bool) {
        self.credentials_warned = value;
    }

    #[cfg(feature = "test-fakes")]
    pub fn credentials_warned_for_test(&self) -> bool {
        self.credentials_warned
    }

    /// 只供測試（test-fakes）：reader 端 agent log 寫入者（注入 RX 寫入、取樣交錯）。
    #[cfg(feature = "test-fakes")]
    pub fn capture_observer_for_test(&self) -> Arc<crate::capture::CaptureObserver> {
        self.capture_observer.clone()
    }

    /// 只供測試（test-fakes）：讀 boot quiet／Ready Reconfirm 狀態（`ready_reconfirm_attempts` 不在 public 投影）。
    #[cfg(feature = "test-fakes")]
    pub fn quiet_for_test(&self) -> &crate::quiet_gate::QuietState {
        &self.quiet
    }

    /// 只供測試（test-fakes）：在 attach 前建立仍有效的 boot-quiet deadline。
    #[cfg(feature = "test-fakes")]
    pub fn set_boot_quiet_until_for_test(&mut self, deadline: Mono) {
        self.quiet.boot_quiet_until = deadline;
    }

    /// 只供測試（test-fakes）：直接設定非同步 reboot 的開機證據等待期限（`boot_evidence_wait_until`；0＝未設定）。
    #[cfg(feature = "test-fakes")]
    pub fn set_boot_evidence_wait_until_for_test(&mut self, deadline: Mono) {
        self.quiet.boot_evidence_wait_until = deadline;
    }

    /// 只供測試（test-fakes）：`last_error` 變更觀察者（spawn 前設定；Task 16 `last_error_history`）。
    #[cfg(feature = "test-fakes")]
    pub fn set_last_error_observer(&mut self, observer: Box<dyn Fn(&str) + Send>) {
        self.last_error_observer = Some(observer);
    }

    /// 只供測試：觀察保管 token 轉退休 epoch 的中間窗口。
    #[cfg(feature = "test-fakes")]
    pub fn set_retired_drain_replace_hook_for_test(&mut self, hook: Box<dyn Fn() + Send>) {
        self.retired_drain_replace_hook = Some(hook);
    }

    /// P5-T16：manager 啟動時還原 `state.json` 的 RELEASED 列（spawn 前呼叫；Python `__init__` 的 released 實體化）。
    pub fn init_released(
        &mut self,
        released_by: Option<String>,
        released_at: Option<String>,
        reason: PyValue,
    ) {
        // Python 啟動還原 `s.state = "RELEASED"`（`origin/main:sw_core/session_manager.py:1114-1115`）經 state setter
        // （`:612-631`）：建構時 `_state` 預設 DETACHED（`:596`），值改變即寫入 `last_state_change_at`。
        if self.state != SessionState::Released {
            self.last_state_change_at = Some(self.wall_iso());
        }
        self.quiet_since = None;
        self.state = SessionState::Released;
        self.released_by = released_by;
        self.released_at = released_at;
        self.released_reason = reason;
    }

    /// 同 [`Self::init_released`]，並保留 `state.json` 那一列的原值。
    pub fn init_released_row(&mut self, row: ReleasedRow) {
        let (by, at, reason) = row.public_fields();
        self.init_released(by, at, reason);
        self.restored_release = Some(row);
    }

    /// P5-T16：還原 RELEASED 動態 session 時沿用 `state.json` 的 session_id（Python `session_id_override`；
    /// template 經 pin／sticky 改變時 sid 不隨之重算）。spawn 前呼叫。
    pub fn init_session_id(&mut self, sid: String) {
        self.sid = sid;
    }

    /// P5-T16：動態 attach 開埠失敗時保留可診斷的 DETACHED session（spawn 前呼叫；`_record_dynamic_open_failure`）。
    /// S2-PAR-wp510r R5：標記本 session 為 OD-63 RELEASED 佔位（spawn 前呼叫；manager 的 `Entry::released_placeholder`）。
    pub fn init_placeholder(&mut self) {
        self.placeholder = true;
    }

    /// issue 326（BC-37 U4）：動態偵測看到 bootloader 尾行、未選任何 template（spawn 前呼叫）。
    pub fn init_detect_bootloader(&mut self, matched_prompt: String) {
        self.detect_bootloader = Some(matched_prompt);
    }

    pub fn init_detached_error(&mut self, last_error: String, detached_at: String) {
        self.state = SessionState::Detached;
        self.last_error = Some(last_error);
        self.detached_at = Some(detached_at);
    }
}

impl SessionCore {
    /// Two-Phase Drain 第一階段的發起點（Task 12；SC-04、arch §5.5）：`kind` 與 `waiter` 凍結簽章（P6 07 計畫依此呼叫）。
    pub fn begin_stop(&mut self, kind: StopKind, waiter: Option<Reply>, now: Mono) -> Effects {
        let mut effects = Effects(Vec::new());
        if matches!(
            kind,
            StopKind::Release
                | StopKind::Shutdown
                | StopKind::Removed
                | StopKind::Rebound
                | StopKind::Bind
                | StopKind::Clear
        ) {
            self.cancel_not_found_retry();
        }
        self.capture_finalize_pending = false;
        self.capture_finalize_explicit.clear();
        self.deps.rx.cancel_pending_reader_finalize();
        if kind != StopKind::Clear {
            self.custody_clear_retry_token = None;
        }
        if matches!(kind, StopKind::Release | StopKind::Shutdown) {
            effects.0.extend(self.await_observed_custody(now).1);
        }
        // issue 384（BC-40）：停止本身就是取消原因已到或新的生命週期事件，之前的取消原因與吸收窗口一律結束。
        self.clear_rebound_markers();
        // BC-40：停止接管在途的開埠，拔除標記由停止的收尾取代；拔除後已插回者只有 clear 需要記得（收尾後接回）。
        let open_removal = self.open_removal.take();
        // 欠重開由停止接管；單次在途（DR-8 d）：停止待決時，舊路徑回條到達也不重開。
        self.owed_reopen = None;
        // P8 Task 8（SC-32）：停止是 flash 結束路徑之一，無條件清 Fence／Ownership 的 flash_mode。
        self.flash_end_for_stop();
        // 再探進行中被 drain 搶進：Attach waiter 照 Python `attach_session` 的 pending drain 分支回 SESSION_RECOVERING。
        // Shutdown 只先取走 Attach waiter；Recover waiter 留待 Fence 凍結後以 FLUSHED_BY_SHUTDOWN 沖刷。
        if kind == StopKind::Shutdown {
            let recovering_reply = self.session_recovering_reply(now);
            if let Some(run) = self.login_run.as_mut() {
                let mut index = 0;
                while index < run.waiters.len() {
                    if matches!(&run.waiters[index].1, ReprobeWaiter::Attach) {
                        let (waiter, _) = run.waiters.remove(index);
                        effects.push(Effect::Reply(waiter, Ok(recovering_reply.clone())));
                    } else {
                        index += 1;
                    }
                }
            }
        } else {
            if let Some(run) = self.login_run.take() {
                for (waiter, _) in run.waiters {
                    effects.push(Effect::Reply(
                        waiter,
                        Ok(self.session_recovering_reply(now)),
                    ));
                }
            }
        }
        self.reboot_recovery = None;
        let already_released = kind == StopKind::Release && self.state == SessionState::Released;
        if kind == StopKind::Shutdown {
            self.shutdown_requested = true;
        }
        if kind == StopKind::Shutdown && (self.stop.is_some() || self.pending_open_stop.is_some()) {
            // 既有 stop／pending-open 分支的 Fence 已在首次 Phase 1 凍結；仍須在早退前沖刷 Shutdown waiters。
            self.flush_shutdown_phase1_waiters(&mut effects.0);
        }
        if let Some(stop) = &self.stop {
            if (kind == stop.kind || kind == StopKind::Shutdown)
                && joins_stalled_stop(&kind, stop.stalled)
            {
                // 0.5.3 收斂（Q2）：停止已逾時或關閉未確認時，新加入的等待者立即照既有錯誤碼回覆，不排進不會完成的停止。
                if let Some(waiter) = waiter {
                    let response = self
                        .stalled_stop_reply(&kind, now)
                        .unwrap_or_else(|| self.drain_stalled_reply(now));
                    effects.push(Effect::Reply(waiter, Ok(response)));
                }
                return effects;
            }
        }
        if let Some(stop) = &mut self.stop {
            if kind == StopKind::Clear && stop.kind == StopKind::Clear && stop.post_kind.is_some() {
                // 0.5.3 收斂（Q5、Q6）：clear 期間又有拔除或改指，收尾照最後的裝置事件；之後的 clear 不併入（併入會回 ok 卻
                // 不接回），照 Python `clear_session` 遇待決 drain 回 SESSION_RECOVERING。
                if let Some(waiter) = waiter {
                    effects.push(Effect::Reply(
                        waiter,
                        Ok(self.session_recovering_reply(now)),
                    ));
                }
                return effects;
            }
            if kind == stop.kind
                && stop.post_kind.is_some()
                && matches!(
                    kind,
                    StopKind::Removed | StopKind::Rebound | StopKind::IoError
                )
            {
                // 0.5.3 收斂（Q6 優先於 Q5）：停止期間的裝置事件以最後一個為準；例如改指 → 拔除又插回 → 再改指，收尾
                // 照改指，不因中間的插回而接回新路徑。
                // issue 393 O4：停止途中拔除也要放開 com0com console；直接拔除時由 `human_phase1` 送出。
                if kind == StopKind::Removed { effects.push(Effect::ConsoleStopSerial); }
                stop.post_kind = Some(kind);
                return effects;
            }
            if kind == stop.kind || kind == StopKind::Shutdown {
                if let Some(waiter) = waiter {
                    stop.waiters.push(waiter);
                }
            } else if matches!(
                kind,
                StopKind::Removed | StopKind::Rebound | StopKind::IoError
            ) {
                if kind == StopKind::Removed { effects.push(Effect::ConsoleStopSerial); }
                stop.post_kind = Some(kind);
            } else if let Some(waiter) = waiter {
                effects.push(Effect::Reply(
                    waiter,
                    Ok(self.session_recovering_reply(now)),
                ));
            }
            return effects;
        }
        if let Some(pending) = &self.pending_open_stop {
            if (kind == pending.kind || kind == StopKind::Shutdown)
                && joins_stalled_stop(
                    &kind,
                    pending.stalled || (pending.close_failed && pending.kind != StopKind::Release),
                )
            {
                // 同上（Q2）：停止已逾時或關閉未確認時，新加入的等待者立即回覆（release 的關閉未確認照 T-1 等首次期限）。
                if let Some(waiter) = waiter {
                    let response = self
                        .stalled_stop_reply(&kind, now)
                        .unwrap_or_else(|| self.drain_stalled_reply(now));
                    effects.push(Effect::Reply(waiter, Ok(response)));
                }
                return effects;
            }
        }
        if let Some(pending) = &mut self.pending_open_stop {
            if kind == StopKind::Clear
                && pending.kind == StopKind::Clear
                && pending.post_kind.is_some()
            {
                // 同上：拔除或改指之後的 clear 不併入開埠在途的 clear（Q5、Q6）。
                if let Some(waiter) = waiter {
                    effects.push(Effect::Reply(
                        waiter,
                        Ok(self.session_recovering_reply(now)),
                    ));
                }
                return effects;
            }
            if kind == pending.kind
                && pending.post_kind.is_some()
                && matches!(
                    kind,
                    StopKind::Removed | StopKind::Rebound | StopKind::IoError
                )
            {
                // 同上：停止期間的裝置事件以最後一個為準（Q6 優先於 Q5）。
                if kind == StopKind::Removed { effects.push(Effect::ConsoleStopSerial); }
                pending.post_kind = Some(kind);
                return effects;
            }
            if kind == pending.kind || kind == StopKind::Shutdown {
                if let Some(waiter) = waiter {
                    pending.waiters.push(waiter);
                }
            } else if matches!(
                kind,
                StopKind::Removed | StopKind::Rebound | StopKind::IoError
            ) {
                if kind == StopKind::Removed { effects.push(Effect::ConsoleStopSerial); }
                pending.post_kind = Some(kind);
            } else if let Some(waiter) = waiter {
                effects.push(Effect::Reply(
                    waiter,
                    Ok(self.session_recovering_reply(now)),
                ));
            }
            return effects;
        }
        // P6 增補 #11（07 Task 6 Step 3 第 7 點）：回放撤銷、BC-02 失效、ownership 重設與 retained human。
        self.human_phase1(&kind, now, &mut effects.0);
        let Some(epoch) = self.generations.conn_epoch else {
            // S2-PAR-wp510r R4：W6 worker 仍在開埠／PROBE（等 offer、handle 尚未交出）時的 clear 不取消該作業，照無 bridge
            // 的 clear 收尾（裝置在線 → ATTACHING＋`last_error=None`，再解析由在途作業續行）：Python `clear_session` 無 bridge
            // 分支不碰在途作業，`_spawn_attach` 遇同 by_id 在途即去重（`origin/main:sw_core/session_manager.py:3058-3082`、
            // `:4115-4116`）。之後的 offer 照常開埠。
            let w6_clear = kind == StopKind::Clear
                && self.external_offer_pending
                && self.open_real_path.is_none()
                && self.pending_attach.is_none()
                && !matches!(&self.pending_commit, Some(PendingCommit::Attach { .. }))
                && self.retired_drains.is_empty();
            if w6_clear {
                // clear 不取消 W6 作業：拔除標記留到該作業結算，`CLEARED` 不改寫成 `DEVICE_REMOVED`。
                self.open_removal = open_removal.map(|removal| OpenRemoval {
                    detached: false,
                    ..removal
                });
                return Effects(self.finish_stop_without_worker(
                    kind,
                    waiter.into_iter().collect(),
                    now,
                ));
            }
            // issue 384（BC-40）：「開埠在途」只看明確的在途標記（`open_in_flight`），不由 ATTACHING 推斷。單次在途的等待
            // （改指時退休的舊 bridge 回條）、clear 收尾後等 manager 再解析（`reattach_pending`）與被取消的開埠之後都不是
            // 開埠在途：clear、拔除、改指等停止照無 bridge 收尾，不等退休 bridge 的回條（Python clear／`update_devices` 不等
            // 被取消的 attach 作業，`origin/main:sw_core/session_manager.py:3058-3082`、`:4031-4063`）；release／shutdown 仍依
            // 下方 retired_drains 條件等待（DR-8 d、DR-4 b）。
            if self.open_in_flight()
                // 未確認關閉擋下的 ATTACHING（舊 handle 的關閉未確認，Python by_id 留在 `_draining_by_ids`）：照 0.5.2
                // 建立停止並等未確認關閉的結算，不以無 bridge 收尾。
                || self.state == SessionState::Attaching && self.close_unconfirmed()
                // 退休 bridge 的 handle 尚未確認關閉（retired_drains）：release 等其回條（`retired_drain_receipt`），不得以
                // 無 bridge 直接完成 RELEASED（Python release 等待被取消作業的 `done`，`:3188-3204`）；shutdown 同樣等到
                // 終態才報已排空（DR-4 b；Python shutdown 收集作業並等待 `done`，`:1181-1185`、`:1228-1239`）。
                || matches!(kind, StopKind::Release | StopKind::Shutdown) && !self.retired_drains.is_empty()
            {
                self.next_stop_id = self.next_stop_id.saturating_add(1);
                let id = StopId(self.next_stop_id);
                let generation = self.generations.bridge_generation;
                self.attach_seen_during_open_stop = kind == StopKind::Clear
                    && open_removal.is_some_and(|removal| removal.replugged);
                self.pending_open_stop = Some(PendingOpenStop {
                    id,
                    generation,
                    kind: kind.clone(),
                    waiters: waiter.into_iter().collect(),
                    started: now,
                    stalled: false,
                    close_failed: false,
                    already_released,
                    post_kind: None,
                    release_source: None,
                    custody_clear_token: if kind == StopKind::Clear {
                        self.custody_opening
                            .then_some(self.external_attach)
                            .flatten()
                            .or(self.custody_clear_retry_token)
                    } else {
                        None
                    },
                    custody_clear_closed: None,
                });
                self.generations.owner_gen = self.generations.owner_gen.saturating_add(1);
                self.generations.fsm_gen = self.generations.fsm_gen.saturating_add(1);
                self.open_generation = self.generations.fsm_gen;
                self.deps.fence.with(|f| {
                    f.active_epoch = None;
                    f.frozen = true;
                    f.owner_gen = self.generations.owner_gen;
                    f.fsm_gen = self.generations.fsm_gen;
                });
                // P8 Task 5：與 fence 凍結同處喚醒檔案傳輸等待（不動 login run 的取消世代）。
                self.deps.rx.cancel_transfer_runs();
                if kind == StopKind::Shutdown {
                    self.flush_shutdown_phase1_waiters(&mut effects.0);
                }
                if !already_released
                    && (kind != StopKind::Shutdown || self.state != SessionState::Released)
                {
                    self.set_state(SessionState::Recovering, now);
                }
                if kind == StopKind::Release && !already_released {
                    // G-3（設計 v1 §1.8）：release 找到在途作業即設 RECOVERING，首次 release 請求清 `drain_stalled`／
                    // `drain_timeout_epoch`（Python `release_device` `origin/main:sw_core/session_manager.py:3132-3138`）。
                    self.drain_stalled = false;
                    self.drain_timeout_epoch = None;
                }
                self.phase1_detach(&kind, already_released);
                if let Some(token) = self.external_attach {
                    if !self.external_claimed {
                        // 停止作用於本 session 的帳本紀錄（設計 C5）：Held 轉 Closing、Taken 寫入取消；首次 release 的
                        // 絕對期限記在紀錄上（SPEC-GAP 2）。
                        self.external_claimed = true;
                        let release_deadline = if kind == StopKind::Release {
                            self.ensure_release_wait_rt().map(|(_, deadline)| deadline)
                        } else {
                            None
                        };
                        effects.push(Effect::ClaimForStop {
                            token,
                            cancel: match kind {
                                StopKind::Release => crate::custody::CustodyCancel::Release,
                                StopKind::Shutdown => crate::custody::CustodyCancel::Shutdown,
                                StopKind::Bind => crate::custody::CustodyCancel::Bind,
                                StopKind::Removed | StopKind::Rebound => {
                                    crate::custody::CustodyCancel::Device
                                }
                                _ => crate::custody::CustodyCancel::Release,
                            },
                            release_deadline,
                        });
                    }
                }
                if kind == StopKind::Release {
                    // 已在等待關閉終態的帳本紀錄（例如 bind 先取消者）：首次 release 的絕對期限同樣記在紀錄上，之後的
                    // release（含在途表的 close_failed 作業）沿用（SPEC-GAP 2 條件 1；Python `attach_op.release_deadline`
                    // 只在首次 release 設定，`origin/main:sw_core/session_manager.py:3117-3124`）。
                    let deadline = self.ensure_release_wait_rt().map(|(_, deadline)| deadline);
                    let claimed_now = effects.0.iter().find_map(|effect| match effect {
                        Effect::ClaimForStop { token, .. } => Some(*token),
                        _ => None,
                    });
                    let tokens: Vec<u64> = self
                        .retired_drains
                        .iter()
                        .filter(|entry| !entry.by_id_claim)
                        .filter_map(|entry| entry.custody_token)
                        .filter(|token| Some(*token) != claimed_now)
                        .collect();
                    for token in tokens {
                        effects.push(Effect::ClaimForStop {
                            token,
                            cancel: crate::custody::CustodyCancel::Release,
                            release_deadline: deadline,
                        });
                    }
                }
                // G8（#243）：bridge 尚未接上時 clear（`session_manager.py:3059`）與拔除／重綁（`:4470`，
                // `_begin_drain_locked` 無 bridge 回 None）都在請求當下以 `_detach_session_locked`（`:2704`）同步
                // 歸零證據等待；release 改在開埠收斂時歸零（`_finish_attach_op` `:4344`），見 `drain_opened_bridge`。
                if matches!(
                    kind,
                    StopKind::Clear | StopKind::Removed | StopKind::Rebound
                ) {
                    self.quiet.boot_evidence_wait_until = 0;
                }
                // issue 384（BC-40）；0.5.3 收斂（V053-decd40e-1，`docs/session-convergence.md` §5.2）：停止接管在途開埠時，
                // 等待中的 attach RPC 不論停止種類（release、改指、clear、shutdown、拔除等）一律回 SESSION_RECOVERING
                // （對齊落盤中的 `state_committed` 與 Python `attach_device` `:3581-3631`）；開埠終態仍由停止等待。之後的
                // 開埠結算不會再碰 `pending_attach`，不在此回覆就會永久殘留。
                if self
                    .pending_attach
                    .as_ref()
                    .is_some_and(|pending| pending.placeholder.is_none())
                {
                    if let Some(pending_attach) = self.pending_attach.take() {
                        effects.push(Effect::Reply(
                            pending_attach.reply,
                            Ok(self.session_recovering_reply(now)),
                        ));
                    }
                }
                if self.close_unconfirmed()
                    || self
                        .retired_drains
                        .iter()
                        .any(|entry| entry.receipt == RetiredReceipt::Failed)
                {
                    // 0.5.3 收斂（Q2）：要等的舊 handle 已是關閉未確認（D1 iii），這個停止不會完成；clear、bind 的等待者
                    // 立即回覆，release 照 T-1 等首次期限，shutdown 照舊不回覆（DR-4(b)）。
                    effects.0.extend(self.pending_open_close_unconfirmed(now));
                }
                effects.push(Effect::Schedule {
                    at: now.saturating_add(
                        crate::resources::DRAIN_TIMEOUT_MS.saturating_mul(1_000_000),
                    ),
                    ev: TimerEvent::DrainTimeout {
                        epoch: generation,
                        stop_id: id,
                    },
                });
                return effects;
            }
            let mut stop_effects = Vec::new();
            if kind == StopKind::Shutdown {
                // 其他 drain 完成後再停機會走無 worker 分支；仍須凍結 Fence 並沖刷 Shutdown waiters。
                self.flush_shutdown_phase1_waiters(&mut stop_effects);
            }
            stop_effects.extend(self.finish_stop_without_worker(
                kind,
                waiter.into_iter().collect(),
                now,
            ));
            return Effects(stop_effects);
        };

        if kind == StopKind::IoError && self.last_error.is_none() {
            self.set_last_error(Some("BRIDGE_DOWN:SERIAL_READ".to_string()), None);
        }

        self.next_stop_id = self.next_stop_id.saturating_add(1);
        let stop_id = StopId(self.next_stop_id);
        let waiters = waiter.into_iter().collect();
        let aborted_op = self
            .foreground
            .as_ref()
            .and_then(|grant| grant.cmd_id.clone().map(|cmd_id| (grant.op_id, cmd_id)));
        self.stop = Some(StopOp {
            id: stop_id,
            kind: kind.clone(),
            epoch,
            waiters,
            started: now,
            stalled: false,
            already_released,
            aborted_op,
            post_kind: None,
            from_open: false,
        });
        self.invalidate_self_test_evidence();
        self.generations.owner_gen = self.generations.owner_gen.saturating_add(1);
        self.generations.fsm_gen = self.generations.fsm_gen.saturating_add(1);
        self.deps.fence.with(|f| {
            f.frozen = true;
            f.active_epoch = None;
            f.self_test_probe_owner = None;
            f.owner_gen = self.generations.owner_gen;
            f.fsm_gen = self.generations.fsm_gen;
        });
        // P8 Task 5（brief 不符 #1）：drain Phase 1 喚醒進行中的檔案傳輸等待（`RunCancel::watching_transfers`），
        // 其 TX 已由上方凍結擋下；不呼叫 `cancel_login_runs`（P7 login 行為不變）。
        self.deps.rx.cancel_transfer_runs();
        if kind == StopKind::Shutdown {
            self.flush_shutdown_phase1_waiters(&mut effects.0);
        }
        let code = if kind == StopKind::Shutdown {
            "FLUSHED_BY_SHUTDOWN"
        } else {
            "FLUSHED_BY_RECOVERY"
        };
        // issue 364 R3：連線世代變更（detach／release／flash／停止）時所有在途 human 行歸零。
        self.clear_human_lines();
        // issue 415（G8）：連線結束時結案觀察（含 pending_human 的）一起作廢，不得以舊連線的 prompt 在之後結清。
        self.deps.rx.drop_human_quiet_observations();
        let _ = self.queue.drain_all();
        self.abort_parked_command();
        self.deps
            .registry
            .flush_session(&self.sid, code, &self.wall_iso());
        self.clear_interactive();
        if !already_released {
            // C2：上方已依停止種類沖刷佇列（Phase 1 不論原本的狀態都沖刷），轉 RECOVERING 只解除註冊。
            self.set_state_with(SessionState::Recovering, now, LeaveReadyQueue::StopFlushed);
        }
        self.phase1_detach(&kind, already_released);
        effects.push(Effect::BeginDrain { stop_id, epoch });
        effects.push(Effect::Schedule {
            at: now.saturating_add(crate::resources::DRAIN_TIMEOUT_MS.saturating_mul(1_000_000)),
            ev: TimerEvent::DrainTimeout { epoch, stop_id },
        });
        effects
    }

    /// Shutdown Phase 1：先凍結 Fence，再取消 RX 等待、移除需立即沖刷的 op／recover／interactive waiter 並回覆 RPC。
    /// 不等待 OpFinished 或 force-recover timer；晚到事件因 pending／side 登錄或等待者已移除而無副作用。
    fn flush_shutdown_phase1_waiters(&mut self, effects: &mut Vec<Effect>) {
        if !self.deps.fence.with(|fence| fence.frozen) {
            self.generations.owner_gen = self.generations.owner_gen.saturating_add(1);
            self.generations.fsm_gen = self.generations.fsm_gen.saturating_add(1);
        }
        self.deps.fence.with(|fence| {
            fence.frozen = true;
            fence.active_epoch = None;
            fence.self_test_probe_owner = None;
            fence.owner_gen = self.generations.owner_gen;
            fence.fsm_gen = self.generations.fsm_gen;
        });
        self.deps.rx.cancel_shutdown_waits();
        let op_ids: Vec<OpId> = self
            .pending_ops
            .iter()
            .filter_map(|(op_id, pending)| {
                matches!(
                    pending,
                    PendingOp::SelfTest { .. }
                        | PendingOp::Recover { .. }
                        | PendingOp::InteractiveOpen { .. }
                        | PendingOp::InteractiveSend { .. }
                )
                .then_some(*op_id)
            })
            .collect();
        for op_id in op_ids {
            let Some(pending) = self.pending_ops.remove(&op_id) else {
                continue;
            };
            self.side_ops.remove(&op_id);
            if matches!(&pending, PendingOp::SelfTest { .. }) {
                self.clear_self_test_probe_owner(op_id);
                if self
                    .foreground
                    .as_ref()
                    .is_some_and(|grant| grant.op_id == op_id)
                {
                    self.foreground = None;
                    self.foreground_reboot = false;
                }
            }
            let reply = match pending {
                PendingOp::SelfTest { reply, .. }
                | PendingOp::Recover { reply }
                | PendingOp::InteractiveOpen { reply, .. }
                | PendingOp::InteractiveSend { reply, .. } => reply,
                _ => unreachable!("只沖刷 self-test、recover 與 interactive op"),
            };
            effects.push(Effect::Reply(reply, Ok(flushed_by_shutdown_reply())));
        }

        // Force recover 不在 pending_ops：清 drain 回條後的輪詢與等待者各自存於兩個欄位。
        self.force_poll_after_clear.clear();
        for pending in std::mem::take(&mut self.force_recover) {
            effects.push(Effect::Reply(
                pending.reply,
                Ok(flushed_by_shutdown_reply()),
            ));
        }

        // Attach waiter 已沿用既有 stop 路徑回覆；此處只沖刷並取走 Recover waiter。
        // take LoginRun 令晚到 LoginFinished 失效，但不會清除或改寫 Attach waiter 的既有回覆。
        if let Some(mut run) = self.login_run.take() {
            debug_assert!(run
                .waiters
                .iter()
                .all(|(_, waiter)| matches!(waiter, ReprobeWaiter::Recover { .. })));
            for (reply, _) in run.waiters.drain(..) {
                effects.push(Effect::Reply(reply, Ok(flushed_by_shutdown_reply())));
            }
        }
    }

    /// Python `_begin_drain_locked` Phase 1（等回條前）：非 shutdown 設 `last_error=<reason>`（Removed／Rebound／
    /// IoError 已由呼叫端設定）並清前景欄位；Rust 的 RX capture 延至 reader dispatch barrier 後停止，以符合同步
    /// Python callback 的既有排序；`aborted_op` 已抄進 stop，BC-03 不受影響（審查 F41、OD-69）。
    fn phase1_detach(&mut self, kind: &StopKind, already_released: bool) {
        let reason = match kind {
            StopKind::Release if !already_released => Some("RELEASED"),
            StopKind::Clear => Some("CLEARED"),
            StopKind::Bind => Some("REBOUND"),
            _ => None,
        };
        if let Some(reason) = reason {
            self.set_last_error(Some(reason.to_string()), None);
        }
        self.foreground = None;
    }

    fn finish_stop_without_worker(
        &mut self,
        kind: StopKind,
        waiters: Vec<Reply>,
        now: Mono,
    ) -> Vec<Effect> {
        self.invalidate_self_test_evidence();
        if let Some(op_id) = self.foreground.as_ref().and_then(|grant| {
            matches!(
                self.pending_ops.get(&grant.op_id),
                Some(PendingOp::SelfTest { .. })
            )
            .then_some(grant.op_id)
        }) {
            self.clear_self_test_probe_owner(op_id);
        }
        if matches!(kind, StopKind::Release | StopKind::Shutdown) {
            let (blocked, mut effects) = self.await_observed_custody(now);
            if blocked {
                effects.extend(self.begin_stop(kind.clone(), None, now).0);
                if let Some(pending) = self.pending_open_stop.as_mut() {
                    pending.waiters.extend(waiters);
                }
                return effects;
            }
        }
        let mut effects = Vec::new();
        self.reattach_pending = false;
        // G8（#243）：無 bridge 的同步 detach＝Python `_detach_session_locked`（`session_manager.py:2704`），歸零非同步
        // reboot 的證據等待；quiet／READY reconfirm 照既有規則保留。呼叫端有 clear（`:3059`）、release（`:3177`）、
        // 開埠在途的 release（`_finish_attach_op` `:4344`）、拔除／重綁（`:4470`）；shutdown（`stop()` 無 bridge 不
        // detach）、bind 與已 RELEASED 的冪等 release 不清。開埠在途（`pending_open_stop`）的對應見 `begin_stop`、
        // `drain_opened_bridge` 與 `finish_pending_open_stop`；有 worker 的 drain 收斂（`_complete_drain`
        // `:2884-2960`）不碰此欄，見 `worker_stopped`。
        let detaches = match kind {
            StopKind::Clear | StopKind::Removed | StopKind::Rebound => true,
            StopKind::Release => self.state != SessionState::Released,
            _ => false,
        };
        if detaches {
            self.quiet.boot_evidence_wait_until = 0;
        }
        if kind == StopKind::Release {
            self.drain_stalled = false;
            self.finish_release(now);
            effects.extend(
                self.persist_release(waiters.into_iter().map(|reply| (reply, false)).collect()),
            );
        } else {
            self.attached_real_path = None;
            self.generations.conn_epoch = None;
            self.foreground = None;
            self.side_ops.clear();
            self.console_count = 0;
            self.foreground_reboot = false;
            self.login_run = None;
            self.clear_interactive();
            self.detach_captures();
            match &kind {
                StopKind::Clear => {
                    self.set_last_error(Some("CLEARED".into()), None);
                    // S1X-a-7（G15）：Python `clear_session` 無 bridge 分支（`session_manager.py:3059-3064`）經
                    // `_detach_session_locked`（`:2705-2707`）無條件寫 `detached_at`（原本已是 DETACHED 也寫；
                    // `set_state` 同狀態不寫）並重置 reprobe 進度，回覆前再 reset 一次。
                    self.detached_at = Some(self.wall_iso());
                    self.reset_reprobe_for_lifecycle();
                }
                StopKind::Removed => {
                    self.device_present = false;
                    self.known_real_path = None;
                    self.set_last_error(Some("DEVICE_REMOVED".into()), None)
                }
                StopKind::Rebound => {
                    self.set_last_error(Some("DEVICE_REBOUND_REQUIRED".into()), None)
                }
                StopKind::IoError if !self.pending_auto_login => self.set_last_error(None, None),
                _ => {}
            }
            self.set_state(SessionState::Detached, now);
            if kind == StopKind::Clear {
                // Python `clear_session` 無 bridge 分支：裝置在線 → 回覆前即 ATTACHING＋`last_error=None`，
                // 再 `_spawn_attach`（審查 F61）；不在線維持 DETACHED＋CLEARED。
                effects.extend(self.request_reattach(now));
                if self.state == SessionState::Attaching {
                    self.set_last_error(None, None);
                }
            }
            for waiter in waiters {
                effects.push(Effect::Reply(waiter, Ok(self.ok_session(now))));
            }
            // 開埠失敗的落盤還在等時先不結束：actor 結束會丟掉該 RPC 的回覆（Q2），落盤結算後完成。
            if kind == StopKind::Shutdown && self.attach_failed_commit.is_empty() {
                self.shutdown_complete = true;
            }
        }
        effects
    }

    /// Drain 進行中（SC-05 attach 與 manager 的 open 前檢查用；Task 12）。
    pub fn drain_in_progress(&self) -> bool {
        self.stop.is_some() || self.pending_open_stop.is_some()
    }

    /// 只供測試（test-fakes）：session 的 `background_cmd_ids`（#45 D-94 淘汰同步）。
    #[cfg(feature = "test-fakes")]
    pub fn background_cmd_ids_for_test(&self) -> Vec<String> {
        self.background_cmd_ids.clone()
    }

    /// 只供測試（test-fakes）：`pending_auto_login` 旗標（reboot 進 RECOVERING 斷言）。
    #[cfg(feature = "test-fakes")]
    pub fn pending_auto_login_for_test(&self) -> bool {
        self.pending_auto_login
    }

    #[cfg(feature = "test-fakes")]
    pub fn release_persist_pending_for_test(&self) -> bool {
        self.release_persist_pending
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_pending_auto_login_for_test(&mut self, value: bool) {
        self.pending_auto_login = value;
    }

    /// S2-PAR-wp510r R5：OD-63 佔位已退休（終態）。
    pub fn retired(&self) -> bool {
        self.retired
    }

    /// actor 迴圈據此結束，結束時丟棄 core 與其持有的回覆通道。停機已排空，但 file.push／file.pull 的回覆仍在等
    /// OpRunner 的 `OpFinished` 時不結束：drain 收尾執行緒的 `WorkerStopped`（safety lane，mailbox 優先取）可能先於
    /// 傳輸 op 的 `OpFinished`（control lane）被處理，此時結束會讓 RPC 端只拿到「session actor stopped」
    /// （framing `EXCEPTION`），違反 OD-62。傳輸的等待已由 Phase 1 的 `cancel_transfer_runs` 喚醒、之後的 TX 一律被
    /// 凍結拒絕，`OpFinished` 隨即抵達；萬一未抵達，由停止序步驟 5 的期限判定未收斂。退休的佔位 actor 不承接傳輸，照舊結束。
    pub fn shutdown_complete(&self) -> bool {
        self.shutdown_complete && (self.retired || !self.awaits_transfer_reply())
    }

    fn next_commit(&mut self) -> u64 {
        self.next_commit_id = self.next_commit_id.saturating_add(1);
        self.next_commit_id
    }

    /// Python `_save_state` 的 released 列直接取 session 欄位（`origin/main:sw_core/session_manager.py:1453-1461`）；
    /// 首次 release 已由 `finish_release` 寫入，已 RELEASED（含佔位）的重試沿用既有或補齊後的值。
    /// 啟動時還原、之後沒有解除過的釋出沿用原本那一列。
    fn released_row(&self) -> ReleasedRow {
        if let Some(row) = &self.restored_release {
            return row.clone();
        }
        ReleasedRow {
            by_id: PyValue::from(self.profile.device_by_id.clone()),
            released_by: option_string(self.released_by.as_deref()),
            released_at: option_string(self.released_at.as_deref()),
            reason: self.released_reason.clone(),
        }
    }

    /// 釋出已解除：公開欄位與還原的原值一起清掉。
    fn clear_release_record(&mut self) {
        self.released_by = None;
        self.released_at = None;
        self.released_reason = PyValue::Null;
        self.restored_release = None;
        self.release_row_unsaved = false;
    }

    fn persist_release(&mut self, waiters: Vec<(Reply, bool)>) -> Vec<Effect> {
        if let Some(PendingCommit::Release {
            waiters: pending, ..
        }) = &mut self.pending_commit
        {
            pending.extend(waiters);
            return Vec::new();
        }
        let mut waiters = waiters.into_iter();
        let owner = waiters.next();
        let waiters = waiters.collect();
        let id = self.next_commit();
        let row = self.released_row();
        self.pending_commit = Some(PendingCommit::Release { id, owner, waiters });
        vec![Effect::Persist {
            commit_id: id,
            delta: StateDelta::Released {
                sid: self.sid.clone(),
                row,
            },
        }]
    }

    /// 同 `persist_release`，但第一次提交沒有呼叫端（失敗只告警，`waiters` 依序重試）：OD-63 佔位等開埠在途 release 收尾
    /// （Python `_finish_attach_op` 的持久化，`origin/main:sw_core/session_manager.py:4352-4363`）。
    fn persist_release_unowned(&mut self, waiters: Vec<(Reply, bool)>) -> Vec<Effect> {
        if let Some(PendingCommit::Release {
            waiters: pending, ..
        }) = &mut self.pending_commit
        {
            pending.extend(waiters);
            return Vec::new();
        }
        let mut effects = self.persist_release(Vec::new());
        if let Some(PendingCommit::Release {
            waiters: pending, ..
        }) = &mut self.pending_commit
        {
            pending.extend(waiters);
        } else {
            effects.extend(self.persist_release(waiters));
        }
        effects
    }

    fn retry_release_persistence(&mut self, reply: Reply) -> Vec<Effect> {
        self.persist_release(vec![(reply, true)])
    }

    fn state_committed(
        &mut self,
        commit_id: u64,
        result: Result<(), PalError>,
        now: Mono,
    ) -> Vec<Effect> {
        if self
            .pending_bind_commit
            .as_ref()
            .is_some_and(|pending| pending.id == commit_id)
        {
            let pending = self
                .pending_bind_commit
                .take()
                .expect("已確認的 bind commit");
            let PendingBindCommit {
                waiters,
                response,
                replugged,
                ..
            } = pending;
            if self.shutdown_requested
                && self.pending_commit.is_none()
                && self.attach_failed_commit.is_empty()
            {
                self.shutdown_complete = true;
            }
            return match result {
                Ok(()) => {
                    let orphaned = waiters.is_empty();
                    let mut effects: Vec<Effect> = waiters
                        .into_iter()
                        .map(|reply| Effect::Reply(reply, Ok(response.clone())))
                        .collect();
                    if orphaned {
                        effects.extend(self.reattach_after_orphaned_bind());
                    }
                    effects
                }
                Err(error) => {
                    let mut effects: Vec<Effect> = waiters
                        .into_iter()
                        .map(|reply| {
                            Effect::Reply(reply, Err(PyErr::value_error(error.py_message.clone())))
                        })
                        .collect();
                    // 落盤失敗不回滾記憶體中的改綁（Python `bind_session` 同），manager 收到例外不送 `DeviceOnline`，session
                    // 照 0.5.2 停在 DETACHED、由使用者的下一次操作或熱插接回（OD-63 parked 的既有契約以此為前置）。0.5.3
                    // 收斂（Q5）：bind 等待期間同一 by_id 曾拔除又插回時，這次插回不會再通知，由 actor 交 manager 再解析一次。
                    if replugged {
                        effects.extend(self.reattach_after_orphaned_bind());
                    }
                    effects
                }
            };
        }
        if let Some(index) = self
            .attach_failed_commit
            .iter()
            .position(|pending| pending.id == commit_id)
        {
            let pending = self.attach_failed_commit.remove(index);
            return self.attach_failed_committed(pending.reply, result, now);
        }
        if self.restoring_release_commit == Some(commit_id) {
            self.restoring_release_commit = None;
            // 沒有等待者可以收到這個錯誤：先告警，下一次 `device.release` 再存檔並回報結果。
            return result.err().map_or_else(
                || {
                    self.release_row_unsaved = false;
                    Vec::new()
                },
                |error| vec![Effect::Warn(format!(
                    "釋出紀錄補寫失敗（session={}）：{}；下次存檔成功之前重啟 daemon，可能不會維持 RELEASED",
                    self.sid, error.py_message
                ))],
            );
        }
        let Some(pending) = self.pending_commit.take() else {
            return Vec::new();
        };
        let matches = match &pending {
            PendingCommit::Release { id, .. } | PendingCommit::Attach { id, .. } => {
                *id == commit_id
            }
        };
        if !matches {
            self.pending_commit = Some(pending);
            return Vec::new();
        }

        match pending {
            PendingCommit::Release { owner, waiters, .. } => {
                match result {
                    Ok(()) => {
                        self.release_persist_pending = false;
                        self.release_row_unsaved = false;
                        if self.shutdown_requested
                            && self.pending_bind_commit.is_none()
                            && self.attach_failed_commit.is_empty()
                        {
                            self.shutdown_complete = true;
                        }
                        let mut effects = Vec::new();
                        for (reply, already_released) in owner.into_iter().chain(waiters) {
                            effects.extend(self.release_reply(reply, already_released, now));
                        }
                        effects
                    }
                    Err(error) => {
                        self.release_persist_pending = true;
                        let mut effects: Vec<_> = Vec::new();
                        if owner.is_none() {
                            // 無 RPC 呼叫端可承接例外（如佔位 attach 收尾的持久化）：比照 Python `_finish_attach_op`
                            // 記錄錯誤後保持 RELEASED 阻擋（`origin/main:sw_core/session_manager.py:4354-4362`）。
                            effects.push(Effect::Warn(format!(
                                "release 持久化失敗（session={}）：{}",
                                self.sid, error.py_message
                            )));
                        }
                        effects.extend(owner.into_iter().map(|(reply, _)| {
                            Effect::Reply(reply, Err(PyErr::value_error(error.py_message.clone())))
                        }));
                        let mut waiters = waiters.into_iter();
                        if let Some(next_owner) = waiters.next() {
                            effects.extend(self.persist_release(
                                std::iter::once(next_owner).chain(waiters).collect(),
                            ));
                        } else if self.shutdown_requested
                            && self.pending_bind_commit.is_none()
                            && self.attach_failed_commit.is_empty()
                        {
                            self.shutdown_complete = true;
                        }
                        effects
                    }
                }
            }
            PendingCommit::Attach {
                opened,
                reply,
                previous_state,
                session_attach,
                ..
            } => match result {
                Ok(()) => {
                    if let Some(pending_stop) = self.pending_open_stop.take() {
                        if pending_stop.kind == StopKind::Release && pending_stop.already_released {
                            self.release_persist_pending = true;
                        } else {
                            self.release_persist_pending = false;
                            self.clear_release_record();
                            if pending_stop.kind != StopKind::Release {
                                self.pending_release = None;
                            }
                        }
                        self.pending_attach = None;
                        let mut effects = self.drain_opened_bridge(pending_stop, opened, now);
                        effects.push(Effect::Reply(reply, Ok(self.session_recovering_reply(now))));
                        return effects;
                    }
                    self.release_persist_pending = false;
                    self.clear_release_record();
                    self.pending_release = None;
                    self.pending_attach = None;
                    if self.open_removal.is_some() {
                        // BC-40（O2）：落盤期間裝置已拔除：unreleased 已寫入，離開 RELEASED；handle 只關閉、不接手。落盤成功即
                        // attach 生效，與下方正常路徑同樣先清除 last_error（Python `attach_device` 於 `:3599` 清除後才落盤），
                        // 原本的錯誤（含 DETACHED 上的終局錯誤）不再保留，由拔除的結算寫入原因。
                        let opened_path = opened.real_path.clone();
                        self.set_last_error(None, None);
                        self.set_state(SessionState::Detached, now);
                        let mut effects = self.retire_opened_bridge(opened);
                        self.finish_open_removal(now);
                        let response =
                            self.removed_attach_reply(session_attach, &opened_path, None, now);
                        effects.push(Effect::Reply(reply, Ok(response)));
                        return effects;
                    }
                    // Python `attach_device` 於 `:3599` 設 ATTACHING，setter 寫入當下時間（`:617-620`）後才產生回應（`:3602`）。
                    // Python 同處清除 last_error（契約：RELEASED 由 device.attach 清除），須早於回應。
                    self.set_last_error(None, None);
                    self.set_state(SessionState::Attaching, now);
                    let mut effects = self.adopt_opened_bridge(opened, now);
                    let reply = Effect::Reply(reply, Ok(self.ok_session(now)));
                    let start_login = effects
                        .iter()
                        .position(|effect| matches!(effect, Effect::StartLogin { .. }));
                    effects.insert(start_login.unwrap_or(effects.len()), reply);
                    effects
                }
                Err(error) => {
                    // 釋出沒有解除（停止途中也一樣）：先補回 manager 已拿掉的釋出紀錄。
                    let restored = (previous_state == SessionState::Released)
                        .then(|| self.restore_released_row());
                    if let Some(pending_stop) = self.pending_open_stop.take() {
                        self.pending_attach = None;
                        let mut effects: Vec<Effect> = restored.into_iter().collect();
                        effects.extend(self.drain_opened_bridge(pending_stop, opened, now));
                        effects.push(Effect::Reply(
                            reply,
                            Err(PyErr::value_error(error.py_message.clone())),
                        ));
                        return effects;
                    }
                    self.pending_attach = None;
                    // 還原同樣經 setter 語意：狀態若在開埠期間改變，還原即為一次狀態變更（`:617-620`）。
                    self.set_state(previous_state, now);
                    let mut effects: Vec<Effect> = restored.into_iter().collect();
                    effects.extend(self.retire_opened_bridge(opened));
                    effects.push(Effect::Reply(
                        reply,
                        Err(PyErr::value_error(error.py_message.clone())),
                    ));
                    effects
                }
            },
        }
    }

    /// 開埠失敗的 unreleased 落盤結算（`attach_open_failed`）。落盤期間 session 已由別的事件接手（新的開埠、bridge、
    /// 停止）時只回覆，不把狀態改回 DETACHED（0.5.3 收斂：DETACHED 卻持有 bridge 會讓登入結果被丟棄）。released 欄位已在
    /// 開埠失敗當下清除（`attach_open_failed`），這裡不再碰。
    fn attach_failed_committed(
        &mut self,
        reply: Reply,
        result: Result<(), PalError>,
        now: Mono,
    ) -> Vec<Effect> {
        let moved_on = self.generations.conn_epoch.is_some()
            || self.open_in_flight()
            || self.drain_in_progress()
            || self.state != SessionState::Detached;
        let effects = match result {
            Ok(()) => {
                if !moved_on {
                    self.release_persist_pending = false;
                    self.pending_release = None;
                    self.set_state(SessionState::Detached, now);
                }
                vec![Effect::Reply(reply, Ok(self.ok_session(now)))]
            }
            Err(error) => vec![Effect::Reply(
                reply,
                Err(PyErr::value_error(error.py_message.clone())),
            )],
        };
        if self.shutdown_requested
            && self.pending_commit.is_none()
            && self.pending_bind_commit.is_none()
            && self.attach_failed_commit.is_empty()
            && self.stop.is_none()
            && self.pending_open_stop.is_none()
        {
            self.shutdown_complete = true;
        }
        effects
    }
}

impl SessionCore {
    fn wall_iso(&self) -> String {
        (self.deps.wall_iso)()
    }

    fn is_passthrough(&self) -> bool {
        self.profile.template.platform == "passthrough"
    }

    /// Python `_mark_missing_devices_locked`：非 RELEASED、無 bridge（含 drain 中）時才標記。
    fn mark_missing_device(&mut self, now: Mono) {
        self.device_present = false;
        // issue 384：裝置已不在快照，改指的 `DeviceAttached` 不會再來；取消原因留給隨後的 `DeviceDetached`。
        self.rebound_absorb_attach = false;
        self.cancel_not_found_retry();
        // BC-40（O5）：停止流程或開埠在途時不直接改成 DETACHED，由停止的收尾或在途的結算收斂。
        if self.generations.conn_epoch.is_some() || self.drain_in_progress() {
            return;
        }
        if self.removable_open_in_flight() {
            self.note_open_removal(false);
            return;
        }
        if self.release_protected() {
            return;
        }
        self.reattach_pending = false;
        self.set_state(SessionState::Detached, now);
        if self.last_error.is_none() {
            self.set_last_error(Some("DEVICE_NOT_FOUND".into()), None);
        }
        if self.detached_at.is_none() {
            self.detached_at = Some(self.wall_iso());
        }
    }

    /// `DeviceDetached` 的套用（Python `_detach_by_id`）：非 RELEASED／DETACHED 時設 last_error 並進 drain。
    fn device_detached(&mut self, by_id: &str, reason: DetachReason, now: Mono) -> Vec<Effect> {
        if by_id != self.profile.device_by_id {
            return Vec::new();
        }
        if self.release_protected() {
            for wait in self.bind_waits.iter_mut().filter(|wait| wait.target == by_id) {
                wait.replug = match reason {
                    DetachReason::Removed => Replug::Unplugged,
                    DetachReason::Rebound | DetachReason::ReboundInterrupted => Replug::None,
                };
            }
            if self.removable_open_in_flight() {
                // BC-40（O2）：RELEASED 上的 `device.attach` 開埠在途：拔除或改指後不接手，結算時關閉 handle、維持 RELEASED
                // （Python `attach_device` 取得 handle 後重驗裝置，`origin/main:sw_core/session_manager.py:3576-3631`）。
                self.note_open_removal(true);
            }
            return Vec::new();
        }
        // issue 384（BC-40）：任何 `DeviceDetached` 都結束上一次改指的吸收窗口；之後要吸收的是這一次改指隨後的
        // `DeviceAttached`，開埠停止期間先前收到的 `DeviceAttached` 不再算數。
        self.rebound_absorb_attach = false;
        self.attach_seen_during_open_stop = false;
        // 0.5.3 收斂（`docs/session-convergence.md` §5）：欠重開 `Direct` 是「以目前路徑重開」；裝置消失或改指後目前路徑已不
        // 成立，由之後的插回（`DeviceAttached` 或 W6）重新記下欠重開。
        self.cancel_owed(OwedReopen::Direct);
        if matches!(reason, DetachReason::Removed)
            && self.removable_open_in_flight()
            && (self.state == SessionState::Detached || self.open_removal.is_some())
        {
            return self.open_removed();
        }
        if self.state == SessionState::Detached {
            if std::mem::take(&mut self.open_cancel_cause_pending) {
                // 開埠被取消後已收斂為 DETACHED，取消原因此時才到：照 Python `_detach_by_id` 對沒有 bridge 的 session 寫入
                // 原因（`origin/main:sw_core/session_manager.py:4443-4473`）。改指另開吸收窗口：同一次改指的
                // `DeviceAttached` 不再開埠（Python `_spawn_attach` 遇同 by_id 在途作業即去重，`:4115-4116`）。
                match reason {
                    DetachReason::Rebound | DetachReason::ReboundInterrupted => {
                        self.set_last_error(Some("DEVICE_REBOUND_REQUIRED".into()), None);
                        self.rebound_absorb_attach = true;
                    }
                    DetachReason::Removed => {
                        self.set_last_error(Some("DEVICE_REMOVED".into()), None);
                    }
                }
                return Vec::new();
            }
            let interrupted = matches!(reason, DetachReason::ReboundInterrupted);
            if (interrupted || matches!(reason, DetachReason::Rebound))
                && !self.removable_open_in_flight()
                && (interrupted
                    || self.open_removal.is_some()
                    || !self.retired_drains.is_empty())
            {
                // 0.5.3 收斂（Q6 優先於 Q5）：被取消的開埠還在結算（拔除標記未結算，或 W6／退休 bridge 的舊 handle 仍在關閉）時
                // 改指；或改指取消了在途的 attach 作業，但輪到這裡時它已經收尾（`ReboundInterrupted`）。最後的裝置事件是改指，之前的拔除與插回不再算數：照 Python `_detach_by_id` 對沒有 bridge 的 session 寫入
                // 原因，同一次改指的 `DeviceAttached` 不開埠（`update_devices` 的 `_spawn_attach` 遇同 by_id 在途作業即去重，作業
                // 收尾時 session 不是 ATTACHING、不重試，`origin/main:sw_core/session_manager.py:4031-4078`、`:4115-4116`、
                // `:4126-4145`）。
                self.open_removal = None;
                self.owed_reopen = None;
                self.set_last_error(Some("DEVICE_REBOUND_REQUIRED".into()), None);
                self.rebound_absorb_attach = true;
                return Vec::new();
            }
            // issue 384（BC-40）：改指時 DETACHED 上仍有開埠在途（等開埠結果或落盤的 attach RPC、W6 外部 attach）。
            // Python `_detach_by_id` 對 DETACHED session 照樣以 `_begin_drain_locked` 等在途的 attach 作業
            // （`origin/main:sw_core/session_manager.py:4443-4473`）；照一般停止等開埠終態，同一次改指隨後的
            // `DeviceAttached` 不在舊開埠在途時另開新路徑。拔除由 `open_removed` 處理：在途期間的 `device.attach` 仍回
            // DEVICE_NOT_PRESENT（審查 P8-140c92e-1）。OD-63 佔位的 attach 不在此列。
            if matches!(reason, DetachReason::Removed) {
                // BC-40（O4）：沒有 bridge 也沒有開埠在途的 DETACHED 收到拔除，照 Python `_detach_session_locked` 寫入原因
                // （`:2706`、`:4469-4470`）。
                self.record_device_removed();
                return Vec::new();
            }
            if !self.removable_open_in_flight() {
                return Vec::new();
            }
        }
        let (kind, error) = match reason {
            DetachReason::Removed if self.state == SessionState::Attaching => {
                (StopKind::Removed, "DEVICE_REMOVED_DURING_ATTACH")
            }
            DetachReason::Removed => (StopKind::Removed, "DEVICE_REMOVED"),
            DetachReason::Rebound | DetachReason::ReboundInterrupted => {
                (StopKind::Rebound, "DEVICE_REBOUND_REQUIRED")
            }
        };
        self.set_last_error(Some(error.to_string()), None);
        self.begin_stop(kind, None, now).0
    }

    fn set_state(&mut self, state: SessionState, now: Mono) {
        self.set_state_with(state, now, LeaveReadyQueue::Flush);
    }

    /// C2（BC-47）：佇列註冊等同於 READY，只在這個切換點改變。轉入 READY 即註冊；離開 READY 時依 `leave` 處置佇列
    /// 並解除註冊（Python `_on_detached` 的 `unregister_session`：沖刷到重新 READY 為止）。非 READY 時 console 整行因此
    /// 立即以 `SESSION_NOT_READY` 被拒並記 WARNING，佇列中的命令也不會在日後回 READY 時誤送。正在執行的命令（前景槽、
    /// `running`）不在佇列內，不受影響。
    fn set_state_with(&mut self, state: SessionState, now: Mono, leave: LeaveReadyQueue) {
        if self.state != state {
            self.last_state_change_at = Some(self.wall_iso());
            if state == SessionState::Detached {
                self.detached_at = Some(self.wall_iso());
            }
        }
        if state != SessionState::Recovering {
            self.released_hold = false;
        } else if self.state == SessionState::Released {
            self.released_hold = true;
        }
        if state == SessionState::Attached && self.is_passthrough() {
            if self.state != SessionState::Attached || self.quiet_since.is_none() {
                self.quiet_since = Some(now);
            }
        } else if state != SessionState::Attached {
            self.quiet_since = None;
        }
        self.state = state;
        // R361-4：登入、重探與 reboot recovery 的失敗都經此落在 ATTACHED，每次都重新計滿 `T_busy`；READY 結束這一段。
        match state {
            SessionState::Ready => {
                self.busy_reprobe = crate::reprobe::BusyReprobe::default();
                self.bootloader_lock = None;
            }
            SessionState::Attached => self.busy_reprobe.note_failure(now),
            _ => {}
        }
        if !self.is_passthrough()
            && matches!(self.state, SessionState::Attached | SessionState::Ready)
        {
            if let Some(epoch) = self.generations.conn_epoch {
                self.deps.rx.start_transport_monitoring(epoch);
            }
        } else {
            self.deps.rx.stop_transport_monitoring();
        }
        self.sync_tcp_console_lease(now);
        #[cfg(feature = "test-fakes")]
        if leave == LeaveReadyQueue::Untouched {
            return;
        }
        if state == SessionState::Ready {
            self.queue_registered = true;
        } else if self.queue_registered {
            match leave {
                LeaveReadyQueue::Flush => self.flush_queue(),
                LeaveReadyQueue::FlashingBusy => self.flush_queue_as("FLASHING_BUSY"),
                LeaveReadyQueue::StopFlushed => {}
                #[cfg(feature = "test-fakes")]
                LeaveReadyQueue::Untouched => {}
            }
            self.queue_registered = false;
        }
    }

    /// 釋出仍有效：狀態是 `RELEASED`，或只是暫時停在 `RECOVERING`（`released_hold`）而沒有停止在收尾。後者的釋出者、時間、
    /// 理由與 `state.json` 的紀錄都還在，拔插、recover、clear 一律比照 `RELEASED`，不得只解除一半
    /// （`docs/session-convergence.md` §5.5）。
    fn release_protected(&self) -> bool {
        self.state == SessionState::Released || self.released_hold && !self.drain_in_progress()
    }

    /// 由暫時的 `RECOVERING` 回到 `RELEASED`（寬限到期，或 recover、clear）；已是 `RELEASED` 時不動。關閉未確認（D1 iii）是要人處理的證據，
    /// 保留 `drain_stalled`。
    fn return_to_released(&mut self, now: Mono) {
        if !self.released_hold {
            return;
        }
        self.bind_stall = None;
        if !self.close_unconfirmed() {
            self.drain_stalled = false;
            self.drain_timeout_epoch = None;
        }
        self.set_state(SessionState::Released, now);
    }

    /// `device.attach` 的落盤失敗而狀態還原為 `RELEASED`：manager 送出落盤時已把釋出紀錄從記憶體 model 拿掉（存檔寫的是整份
    /// model），再送一次讓 model 與 `state.json` 補回這筆紀錄。model 在送出當下就補回。沒有等待者；存檔又失敗時由
    /// `state_committed` 告警，並由下一次成功的存檔寫入。在那之前磁碟上通常仍是原本的內容；但紀錄拿掉到補回之間若有別的
    /// 存檔成功（例如另一個 session 改 alias），磁碟上就暫時少了這筆。
    fn restore_released_row(&mut self) -> Effect {
        let commit_id = self.next_commit();
        self.restoring_release_commit = Some(commit_id);
        self.release_row_unsaved = true;
        Effect::Persist {
            commit_id,
            delta: StateDelta::Released {
                sid: self.sid.clone(),
                row: self.released_row(),
            },
        }
    }

    fn set_last_error(&mut self, error: Option<String>, detail: Option<String>) {
        if self.last_error != error {
            self.last_error_detail = None;
            #[cfg(feature = "test-fakes")]
            if let (Some(observer), Some(value)) =
                (self.last_error_observer.as_ref(), error.as_deref())
            {
                observer(value);
            }
        }
        self.last_error = error;
        if detail.is_some() {
            self.last_error_detail = detail;
        }
    }

    /// 重置共用預算；若 issue 300 開埠仍在途，更新屏障拒絕時要還原的快照，但保留該作業身分到終態。
    fn reset_reprobe_budget(&mut self) {
        crate::reprobe::reset(&mut self.reprobe);
        self.i300_retry_budget_active = false;
        if let Some(retry) = self.pending_not_found_retry.as_mut() {
            retry.reprobe_before = self.reprobe.clone();
            retry.retry_active_before = self.i300_retry_budget_active;
        }
    }

    /// 重置預算並清除在途身分。只供確定要取消／結束該作業的路徑使用。
    fn reset_reprobe_progress(&mut self) {
        self.reset_reprobe_budget();
        self.pending_not_found_retry = None;
    }

    /// Clear／release 沿用既有語意；若本 session 已使用 i300 預算或仍有開埠在途，只取消等待並保留共用次數。
    fn reset_reprobe_for_lifecycle(&mut self) {
        if self.i300_retry_budget_active || self.pending_not_found_retry.is_some() {
            crate::reprobe::cancel_pending(&mut self.reprobe);
            self.pending_not_found_retry = None;
        } else {
            self.reset_reprobe_budget();
        }
    }

    /// 停止、拔除或改綁時取消等待／在途標記，但不清除已消耗的 reprobe 預算。
    fn cancel_not_found_retry(&mut self) {
        if self.i300_retry_budget_active || self.pending_not_found_retry.is_some() {
            crate::reprobe::cancel_pending(&mut self.reprobe);
            self.pending_not_found_retry = None;
        }
    }

    fn ok_session(&self, now: Mono) -> PyDict {
        pydict! {
            "ok" => true,
            "session" => self.public(now, &self.public_ctx())
        }
    }

    fn error_session(&self, code: &str, now: Mono) -> PyDict {
        pydict! {
            "ok" => false,
            "error_code" => code,
            "session" => self.public(now, &self.public_ctx())
        }
    }

    fn session_recovering_reply(&self, now: Mono) -> PyDict {
        pydict! {
            "ok" => false,
            "error_code" => "SESSION_RECOVERING",
            "drain_stalled" => self.drain_stalled,
            "drain_timeout_epoch" => self.drain_timeout_epoch.map(|epoch| py_int(epoch as i128)).unwrap_or(PyValue::Null),
            "session" => self.public(now, &self.public_ctx())
        }
    }

    /// 停止的 drain 逾時或關閉未確認時，等待者的回覆（Q2：不得等到用戶端逾時）。release 回 DRAIN_STALLED（併入 release
    /// 停止的 shutdown 同回，與 0.5.2 相同）；clear 與 bind 照 Python `_await_drain` 回 None 時的
    /// `SESSION_RECOVERING`＋`drain_stalled:true`（`origin/main:sw_core/session_manager.py:3067-3075`、`:3800-3808`）。
    /// 其他停止種類（含 shutdown 自己的停止）沒有對應的回覆，留給停止的收尾（`joins_stalled_stop`）。
    fn stalled_stop_reply(&self, kind: &StopKind, now: Mono) -> Option<PyDict> {
        match kind {
            StopKind::Release => Some(self.drain_stalled_reply(now)),
            StopKind::Clear | StopKind::Bind => Some(self.session_recovering_reply(now)),
            _ => None,
        }
    }

    fn drain_stalled_reply(&self, now: Mono) -> PyDict {
        pydict! {
            "ok" => false,
            "error_code" => "DRAIN_STALLED",
            "drain_stalled" => true,
            "drain_timeout_epoch" => self.drain_timeout_epoch.map(|epoch| py_int(epoch as i128)).unwrap_or(PyValue::Null),
            "session" => self.public(now, &self.public_ctx())
        }
    }

    /// 統一安全網：不從「沒有 parts／bridge／本地等待」推定 UART 已安全交還。
    /// 所有未終態 token 進同一 awaits 表，通知遺失由 CustodyPoll 補收；失敗永久保留。
    fn await_observed_custody(&mut self, now: Mono) -> (bool, Vec<Effect>) {
        self.wait_observed_custody(now, CustodyWaitPurpose::Close)
    }

    fn wait_observed_custody(
        &mut self,
        now: Mono,
        purpose: CustodyWaitPurpose,
    ) -> (bool, Vec<Effect>) {
        use crate::custody::CustodyBarrier;
        let Some(observation) = self.custody_observation.clone() else {
            return (false, Vec::new());
        };
        if matches!(&observation, CustodyBarrier::Pending(rec)
            if matches!(rec.phase, crate::custody::CustodyPhaseSnapshot::Bridged { epoch, .. }
                if Some(epoch) == self.generations.conn_epoch)
                && self.custody_transfers.contains(&self.generations.conn_epoch.unwrap_or(0))
        ) {
            // 本事件正在配對 AdoptBridge；若直接轉自身 StopOp，真正關閉仍由該 stop_id 回條負責。
            return (self.stop.is_some(), Vec::new());
        }
        if matches!(&observation, CustodyBarrier::Pending(rec)
            if matches!(rec.phase, crate::custody::CustodyPhaseSnapshot::Bridged { epoch, .. }
                if self.custody_transfers.contains(&epoch)
                    && self.retired_drains.iter().any(|entry| entry.custody_token.is_none() && entry.epoch == epoch))
        ) {
            // 本事件已把同一資源轉成 epoch／stop_id 等待；不得再加 token，亦不得把 ack 的 tombstone 當關閉回條。
            return (true, self.arm_custody_poll(now));
        }
        let (token, receipt, deadline) = match observation {
            CustodyBarrier::Pending(rec) => (
                Some(rec.token),
                RetiredReceipt::Pending,
                rec.release_deadline,
            ),
            CustodyBarrier::Failed {
                token,
                release_deadline,
            } => (token, RetiredReceipt::Failed, release_deadline),
        };
        if let Some(entry) = self.retired_drains.iter_mut().find(|entry| {
            entry.by_id == self.profile.device_by_id
                && entry.custody_token == token
                && (token.is_some() || entry.receipt == RetiredReceipt::Failed)
        }) {
            // 停止加入既有觀察等待時升級義務；後來的 attach 不得把關閉義務降回觀察。
            if purpose == CustodyWaitPurpose::Close {
                entry.purpose = purpose;
            }
        } else {
            self.retired_drains.push(RetiredDrain {
                epoch: 0,
                stop_id: StopId(0),
                by_id: self.profile.device_by_id.clone(),
                receipt,
                custody_token: token,
                release_deadline_rt: deadline,
                // 安全網只等待；不得拿其他 owner 的 token 發 ClaimForStop。
                by_id_claim: true,
                safety_observed: true,
                purpose,
            });
            self.publish_retired_drains();
        }
        (true, self.arm_custody_poll(now))
    }

    fn release_reply(&mut self, reply: Reply, already_released: bool, now: Mono) -> Vec<Effect> {
        let shape = self
            .custody_release_shapes
            .iter()
            .position(|(saved, _)| saved.same_channel(&reply));
        let already_released = shape
            .map(|index| self.custody_release_shapes[index].1)
            .unwrap_or(already_released);
        let (blocked, mut effects) = self.await_observed_custody(now);
        if blocked {
            if shape.is_none() {
                self.custody_release_shapes
                    .push((reply.clone(), already_released));
            }
            effects.extend(self.begin_released_release("cli", reply, now));
        } else {
            if let Some(index) = shape {
                self.custody_release_shapes.remove(index);
            }
            effects.push(Effect::Reply(
                reply,
                Ok(self.release_success_reply(now, already_released)),
            ));
        }
        effects
    }

    /// attach 接受新 bridge 是配對的所有權移交；其餘回覆必須先等仍在帳本中的清理。
    fn attach_reply(
        &mut self,
        reply: Reply,
        result: Result<PyDict, PyErr>,
        now: Mono,
    ) -> Vec<Effect> {
        let handoff = matches!(&self.custody_observation,
            Some(crate::custody::CustodyBarrier::Pending(rec))
                if matches!(rec.phase, crate::custody::CustodyPhaseSnapshot::Bridged { epoch, .. }
                    if Some(epoch) == self.generations.conn_epoch && self.custody_transfers.contains(&epoch))
        );
        if handoff {
            return vec![Effect::Reply(reply, result)];
        }
        match self.custody_observation.clone() {
            Some(crate::custody::CustodyBarrier::Pending(rec)) => {
                let handed_to_drain = matches!(rec.phase, crate::custody::CustodyPhaseSnapshot::Bridged { epoch, .. }
                    if self.custody_transfers.contains(&epoch)
                        && self.retired_drains.iter().any(|entry| entry.custody_token.is_none() && entry.epoch == epoch));
                // 已明確移交 actor 的 epoch／stop_id 排空責任，保持 DR-4 的 attach 例外回覆時點。
                // release 仍等該 epoch 的真實回條；AdoptBridge 的 tombstone 不結算這個等待。
                if handed_to_drain {
                    return vec![Effect::Reply(reply, result)];
                }
                let effects = self
                    .wait_observed_custody(now, CustodyWaitPurpose::Observe)
                    .1;
                self.custody_attach_replies.push((rec.token, reply, result));
                effects
            }
            Some(crate::custody::CustodyBarrier::Failed { .. }) => {
                vec![Effect::Reply(reply, result)]
            }
            None => vec![Effect::Reply(reply, result)],
        }
    }

    fn flush_custody_attach_replies(&mut self, now: Mono) -> Vec<Effect> {
        if matches!(
            self.custody_observation,
            Some(crate::custody::CustodyBarrier::Pending(_))
        ) || self
            .retired_drains
            .iter()
            .any(|entry| entry.receipt == RetiredReceipt::Pending)
        {
            return Vec::new();
        }
        let failed = self.close_unconfirmed()
            || matches!(
                self.custody_observation,
                Some(crate::custody::CustodyBarrier::Failed { .. })
            )
            || self
                .retired_drains
                .iter()
                .any(|entry| entry.receipt == RetiredReceipt::Failed);
        std::mem::take(&mut self.custody_attach_replies)
            .into_iter()
            .map(|(_, reply, mut result)| {
                if let Ok(value) = &mut result {
                    if failed && value.get("ok") == Some(&PyValue::Bool(true)) {
                        *value = self.session_recovering_reply(now);
                    } else if value.get("session").is_some() {
                        value.insert(
                            "session",
                            PyValue::Dict(self.public(now, &self.public_ctx())),
                        );
                        if value.get("drain_stalled").is_some() {
                            value.insert("drain_stalled", PyValue::Bool(self.drain_stalled));
                            value.insert(
                                "drain_timeout_epoch",
                                self.drain_timeout_epoch
                                    .map(|epoch| py_int(epoch as i128))
                                    .unwrap_or(PyValue::Null),
                            );
                        }
                    }
                }
                Effect::Reply(reply, result)
            })
            .collect()
    }

    fn release_success_reply(&self, now: Mono, already_released: bool) -> PyDict {
        if already_released {
            // G-2：Python `release_device` 的鍵序 ok／already_released／session
            // （`origin/main:sw_core/session_manager.py:3209`、`:3219`）。
            return pydict! {
                "ok" => true,
                "already_released" => true,
                "session" => self.public(now, &self.public_ctx())
            };
        }
        let (closed_consoles, retained_consoles, aborted_cmd) = self
            .pending_release
            .as_ref()
            .map(|release| (release.closed_consoles, release.retained_consoles, release.aborted_cmd))
            .unwrap_or((0, 0, false));
        let mut reply = pydict! {
            "ok" => true,
            "session" => self.public(now, &self.public_ctx()),
            "closed_consoles" => py_int(closed_consoles)
        };
        // issue 329（BC-39 L7）：有保留才出現，鍵序在 closed_consoles 之後；沒有保留時回應與修正前逐位元組相同。
        if retained_consoles > 0 {
            reply.insert("retained_consoles", py_int(retained_consoles));
        }
        reply.insert("aborted_cmd", PyValue::Bool(aborted_cmd));
        reply
    }

    fn handle_request(&mut self, req: SessionRequest, reply: Reply, now: Mono) -> Vec<Effect> {
        match req {
            SessionRequest::GetState => vec![Effect::Reply(reply, Ok(self.ok_session(now)))],
            SessionRequest::Activity => {
                let mut result = self.ok_session(now);
                result.insert(
                    "activity_classification",
                    PyValue::from(self.activity_classification(now)),
                );
                vec![Effect::Reply(reply, Ok(result))]
            }
            SessionRequest::Submit(req) => self.submit(req, reply, now),
            SessionRequest::Release { source, reason } => {
                self.release_request_with_ack(source, reason, reply, None, None, now)
            }
            SessionRequest::ReleaseWithAck {
                source,
                reason,
                ack,
                deadline,
            } => self.release_request_with_ack(source, reason, reply, Some(ack), deadline, now),
            SessionRequest::BindWithConsoleAck { by_id, ack, opening_token, receipt } => {
                let mut effects = vec![Effect::WatchBindConsole { reply: reply.clone(), receipt }];
                effects.extend(self.handle_request(SessionRequest::BindWithAck { by_id, ack, opening_token }, reply, now));
                effects
            }
            SessionRequest::BindWithAck { .. } if self.drain_in_progress() => {
                vec![Effect::Reply(reply, Ok(self.session_recovering_reply(now)))]
            }
            SessionRequest::BindWithAck {
                by_id,
                ack,
                opening_token,
            } => {
                let before = self.next_bind_wait_id;
                let effects = self.bind_request(by_id, reply, opening_token, true, now);
                if self.next_bind_wait_id != before {
                    if let Some(wait) = self
                        .bind_waits
                        .iter()
                        .find(|w| w.id == self.next_bind_wait_id)
                    {
                        let _ = ack.try_send(crate::mailbox::WaitAck::Bind {
                            id: wait.id,
                            deadline: wait.deadline_rt,
                        });
                    }
                }
                effects
            }
            SessionRequest::AcceptCustody {
                token,
                by_id,
                real_path,
                open_now,
            } => self.accept_custody(token, by_id, real_path, open_now, reply, now),
            SessionRequest::BeginExternalAttach {
                token,
                by_id,
                real_path,
            } => self.begin_external_attach(token, by_id, real_path, reply, now),
            other => self.handle_request_rest(other, reply, now),
        }
    }

    /// `SessionRequest::Release`／`ReleaseWithAck` 的入口（S2-PAR-wp510r 第 15 項，設計 §3.1.4 release）：會建立新的 release
    /// 停止（或在已 RELEASED 的 session 上收尾）時，先以 `ClaimByIdForRelease` 請 executor 在 manager 鎖內處理 by_id 上
    /// 的在途作業與帳本紀錄（包括自身 owner），立即回饋 `ReleaseClaimed` 到達後才走 `release_request_inner`（回饋先於下一個
    /// mailbox 事件處理）。Python `release_device` 先找 by_id 的在途作業與未消費的預開 handle，再處理 session
    /// （`origin/main:sw_core/session_manager.py:3104-3111`）。加入既有停止、FLASHING 等直接回覆者不認領。
    fn release_request_with_ack(
        &mut self,
        source: String,
        reason: PyValue,
        reply: Reply,
        ack: Option<crossbeam_channel::Sender<crate::mailbox::WaitAck>>,
        deadline: Option<std::time::Instant>,
        now: Mono,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self
            .pending_open_stop
            .as_ref()
            .is_some_and(|pending| pending.kind != StopKind::Release)
            && !self.retired_drains.is_empty()
            && self
                .retired_drains
                .iter()
                .all(|entry| entry.receipt == RetiredReceipt::Failed)
            && self.generations.conn_epoch.is_none()
            && self.open_real_path.is_none()
            && self.external_attach.is_none()
            && self.pending_attach.is_none()
        {
            // 前一個停止已到失敗終態：保留永久阻擋，但本次 release 仍須建立自己的 T-1 等待。
            let pending = self.pending_open_stop.take().expect("剛確認的失敗停止");
            for waiter in pending.waiters {
                effects.push(Effect::Reply(
                    waiter,
                    Ok(self.session_recovering_reply(now)),
                ));
            }
        }
        if self.release_claim.is_some() {
            // 立即回饋必定先於下一個 mailbox 事件；仍有未結算的認領代表 executor 未回饋（例如效果執行時 unwind），以空認領
            // 收尾，不讓先到的 release 永遠等不到回覆。
            let by_id = self.profile.device_by_id.clone();
            effects.extend(self.release_claimed(by_id, Vec::new(), now));
        }
        let claims_by_id = !self.profile.device_by_id.is_empty()
            && self.release_claim.is_none()
            && self.stop.is_none()
            && self.pending_open_stop.is_none()
            && (self.state == SessionState::Released || !self.flash_busy());
        if claims_by_id {
            let deadline = deadline.unwrap_or_else(|| {
                std::time::Instant::now()
                    + std::time::Duration::from_millis(crate::resources::DRAIN_TIMEOUT_MS)
            });
            self.release_claim = Some(PendingReleaseClaim {
                source,
                reason,
                reply,
                ack,
                release_deadline: deadline,
            });
            effects.push(Effect::ClaimByIdForRelease {
                by_id: self.profile.device_by_id.clone(),
                release_deadline: deadline,
            });
            return effects;
        }
        self.release_deadline_seed = deadline;
        effects.extend(self.release_request_inner(source, reason, reply, now));
        self.release_deadline_seed = None;
        if let Some(ack) = ack {
            self.send_release_ack(&ack);
        }
        effects
    }

    /// `ControlEvent::ReleaseClaimed`（`ClaimByIdForRelease` 的立即回饋）：把要等待的 token 登記為 retired drain（與退休
    /// bridge、保管紀錄同表，收斂規則與 T-1 共用；首次期限記在被等待的對象上），再走原 release 流程。首次期限已過
    /// （之前的 release 已在該對象上設定）時立即回 DRAIN_STALLED（T-1「期限已過的 release 立即回」，設計 §3.1.6）。
    /// 仍待終態者排 `CustodyPoll` 補收（設計 C4：終態通知送不進去時留在帳本）。
    fn release_claimed(
        &mut self,
        by_id: String,
        claims: Vec<crate::mailbox::ReleaseClaim>,
        now: Mono,
    ) -> Vec<Effect> {
        use crate::mailbox::CustodyClaimOutcome;
        let Some(pending) = self.release_claim.take() else {
            return Vec::new();
        };
        let mut effects = Vec::new();
        if by_id == self.profile.device_by_id {
            let mut added = false;
            for claim in claims {
                if let Some(entry) = self
                    .retired_drains
                    .iter_mut()
                    .find(|entry| entry.custody_token == Some(claim.token))
                {
                    entry.purpose = CustodyWaitPurpose::Close;
                    continue;
                }
                let receipt = match claim.outcome {
                    CustodyClaimOutcome::Failed => RetiredReceipt::Failed,
                    _ => RetiredReceipt::Pending,
                };
                if receipt == RetiredReceipt::Failed {
                    self.deps
                        .unconfirmed_closes
                        .insert(&self.profile.device_by_id);
                }
                self.retired_drains.push(RetiredDrain {
                    epoch: 0,
                    stop_id: StopId(0),
                    by_id: by_id.clone(),
                    receipt,
                    custody_token: Some(claim.token),
                    release_deadline_rt: Some(claim.deadline),
                    by_id_claim: true,
                    safety_observed: false,
                    purpose: CustodyWaitPurpose::Close,
                });
                added = true;
            }
            if added {
                self.publish_retired_drains();
            }
        }
        self.release_deadline_seed = Some(pending.release_deadline);
        effects.extend(self.release_request_inner(
            pending.source,
            pending.reason,
            pending.reply,
            now,
        ));
        self.release_deadline_seed = None;
        // T-1：首次期限已過（記在被等待對象上的期限早於本次 release）時立即回 DRAIN_STALLED。
        if let Some((stop_id, deadline)) = self
            .current_release_stop_id()
            .zip(self.current_release_deadline_rt())
        {
            if std::time::Instant::now() >= deadline {
                effects.extend(self.release_deadline_elapsed(stop_id, deadline, now));
            }
        }
        if let Some(ack) = pending.ack {
            self.send_release_ack(&ack);
        }
        effects.extend(self.arm_custody_poll(now));
        effects
    }

    /// `SessionRequest::Release` 的本體（`release_request_with_ack` 於 by_id 認領之後呼叫）。
    fn release_request_inner(
        &mut self,
        source: String,
        reason: PyValue,
        reply: Reply,
        now: Mono,
    ) -> Vec<Effect> {
        for wait in &mut self.bind_waits {
            wait.release_joined = true;
        }
        {
            {
                if self.state == SessionState::Released {
                    if self
                        .pending_open_stop
                        .as_ref()
                        .is_some_and(|pending| pending.already_released)
                    {
                        return self.begin_released_release(&source, reply, now);
                    }
                    if matches!(&self.pending_commit, Some(PendingCommit::Attach { .. })) {
                        return self.begin_released_release(&source, reply, now);
                    }
                    if self
                        .pending_attach
                        .as_ref()
                        .is_some_and(|pending| pending.placeholder.is_some())
                    {
                        // S2-PAR-wp510r R5（WP1-1）：OD-63 佔位的開埠在途（W1）：release 取消帳本紀錄並等關閉回條；A 不提前回覆，
                        // 於開埠返回後依 Python 映射回覆（「operation」→ SESSION_RECOVERING，
                        // `origin/main:sw_core/session_manager.py:3581-3582`、`:3625-3631`）。
                        return self.begin_released_release(&source, reply, now);
                    }
                    if self.pending_attach.is_some() {
                        let mut effects = Vec::new();
                        if let Some(pending) = self.pending_attach.take() {
                            effects.push(Effect::Reply(
                                pending.reply,
                                Ok(self.session_recovering_reply(now)),
                            ));
                        }
                        effects.extend(self.begin_released_release(&source, reply, now));
                        return effects;
                    }
                    if !self.retired_drains.is_empty() {
                        // 退休 bridge 的 handle 尚未確認關閉（例如 RELEASED 上的 device.attach 落盤失敗而退休）：Python
                        // release 找到作業即等待 `done` 再回 already_released（`origin/main:sw_core/session_manager.py:3104-3111`、
                        // `:3188-3214`）。
                        return self.begin_released_release(&source, reply, now);
                    }
                    if self.release_persist_pending
                        || self.release_row_unsaved
                        || matches!(&self.pending_commit, Some(PendingCommit::Release { .. }))
                    {
                        return self.retry_release_persistence(reply);
                    }
                    return self.release_reply(reply, true, now);
                }
                if self.flash_busy() {
                    // P8 Task 8：FLASHING 或 probe 窗口／flash-critical（Python `_flash_busy_locked`）。
                    return vec![Effect::Reply(reply, Ok(self.flash_busy_reply(now)))];
                }
                let another_drain_is_active = self
                    .stop
                    .as_ref()
                    .is_some_and(|stop| stop.kind != StopKind::Release)
                    || self
                        .pending_open_stop
                        .as_ref()
                        .is_some_and(|pending| pending.kind != StopKind::Release);
                if another_drain_is_active {
                    return vec![Effect::Reply(reply, Ok(self.session_recovering_reply(now)))];
                }
                if self.stop.is_some() || self.pending_open_stop.is_some() {
                    return self.begin_stop(StopKind::Release, Some(reply), now).0;
                }
                // issue 329（BC-39 L1）：保留判定只做一次，回覆的計數與 Phase 1 的關閉共用同一份結果。
                let keep = self.release_retain_set(now);
                let retained = keep.len();
                self.pending_release = Some(PendingRelease {
                    source,
                    reason,
                    // 增補 #11：取進入 Phase 1 時的 console 數（human.consoles 含 internal 哨兵）；issue 329：只算真的關掉的。
                    closed_consoles: (self.console_count + self.human.consoles.len() - retained) as i128,
                    retained_consoles: retained as i128,
                    aborted_cmd: self.foreground_busy(),
                });
                self.console_count = 0;
                self.release_keep = Some(keep);
                let effects = self.begin_stop(StopKind::Release, Some(reply), now).0;
                self.release_keep = None;
                effects
            }
        }
    }

    /// 已 RELEASED 的 session 上加入或建立 release 停止；首次 release 的來源記在停止上，收尾時補 `released_by`（WP4-1；
    /// Python `release_source = session.released_by or source`，`origin/main:sw_core/session_manager.py:3117-3122`）。
    fn begin_released_release(&mut self, source: &str, reply: Reply, now: Mono) -> Vec<Effect> {
        let effects = self.begin_stop(StopKind::Release, Some(reply), now).0;
        if let Some(pending) = self.pending_open_stop.as_mut() {
            if pending.kind == StopKind::Release && pending.already_released {
                pending
                    .release_source
                    .get_or_insert_with(|| source.to_string());
            }
        }
        effects
    }

    fn handle_request_rest(&mut self, req: SessionRequest, reply: Reply, now: Mono) -> Vec<Effect> {
        match req {
            SessionRequest::InteractiveOpen {
                owner,
                timeout_s,
                command,
                allow_attached,
            } => self.interactive_open(owner, timeout_s, command, allow_attached, reply, now),
            SessionRequest::InteractiveClose { interactive_id } => {
                vec![Effect::Reply(
                    reply,
                    Ok(self.interactive_close(&interactive_id)),
                )]
            }
            SessionRequest::CancelQueued { cmd_id } => {
                self.queue.remove(&cmd_id);
                // Python `revoke_tx_op`：取消的命令若正是前景 op，撤銷其 TX permit——之後以該 op 提交的
                // TX（含 gate 外等待中的尾段）一律 Cancelled、零 TX（parity-amendments-2026-10-26 #52）。
                if let Some(grant) = self
                    .foreground
                    .as_ref()
                    .filter(|grant| grant.cmd_id.as_deref() == Some(cmd_id.as_str()))
                {
                    self.deps.fence.revoke_ops(&[grant.op_id]);
                }
                vec![Effect::Reply(reply, Ok(pydict! { "ok" => true }))]
            }
            // P6 Slice 2.2 console 請求（行為由 07 Task 9／10 交付）。
            SessionRequest::ConsoleAttach { label, pty } => {
                self.console_attach(label, pty, reply, now)
            }
            SessionRequest::ConsoleDetach { client_id } => {
                vec![Effect::Reply(
                    reply,
                    Ok(self.console_detach_request(&client_id, now)),
                )]
            }
            SessionRequest::ConsoleList => {
                vec![Effect::Reply(reply, Ok(self.console_list_request(now)))]
            }
            // P8 Task 8：FLASHING 或 probe 窗口不得 detach bridge（Python `clear_session` 的 `_flash_busy_locked`）。
            SessionRequest::Clear if self.flash_busy() => {
                vec![Effect::Reply(reply, Ok(self.flash_busy_reply(now)))]
            }
            // manager 的 clear 先查狀態才送出這筆請求，release 走優先通道、可能在其間完成：已 RELEASED 且沒有停止待決時照
            // Python `clear_session`（同一把鎖內的檢查）只回覆，不解除釋出、不重新開埠。
            // bind 逾時而暫時停在 RECOVERING 者相同（`release_protected`），並立即回到 RELEASED。
            SessionRequest::Clear if self.release_protected() && !self.drain_in_progress() => {
                self.return_to_released(now);
                let response = pydict! {
                    "ok" => true,
                    "released" => true,
                    "session" => self.public(now, &self.public_ctx())
                };
                vec![Effect::Reply(reply, Ok(response))]
            }
            SessionRequest::Clear => self.begin_stop(StopKind::Clear, Some(reply), now).0,
            SessionRequest::Recover { timeout_s, force } => {
                self.recover_request(timeout_s, force, reply, now)
            }
            SessionRequest::DeviceAttach { force } => {
                self.credentials_warned = false;
                self.attach_request(force, false, None, reply, now)
            }
            SessionRequest::DeviceAttachRouted {
                force,
                selector,
                device,
            } => {
                // G-8：以 manager 在鎖內取得的裝置快照判斷在線（重啟後載入的 RELEASED session 可能從未收到
                // `DeviceAttached`；Python `attach_device` 讀 `self._devices`，`origin/main:sw_core/session_manager.py:3422-3423`）。
                match device {
                    Some(real_path) => {
                        self.device_present = true;
                        self.known_real_path = Some(real_path);
                    }
                    None => {
                        self.device_present = false;
                        self.known_real_path = None;
                    }
                }
                self.credentials_warned = false;
                self.attach_request(force, false, selector, reply, now)
            }
            SessionRequest::SessionAttach => {
                self.credentials_warned = false;
                self.attach_request(false, true, None, reply, now)
            }
            SessionRequest::Bind { .. } if self.drain_in_progress() => {
                vec![Effect::Reply(reply, Ok(self.session_recovering_reply(now)))]
            }
            SessionRequest::Bind { by_id } => self.bind_request(by_id, reply, None, false, now),
            SessionRequest::SetSuggestionTemplates { templates } => {
                self.self_test_probes.templates = templates;
                vec![Effect::Reply(reply, Ok(self.ok_session(now)))]
            }
            SessionRequest::SetProfile {
                profile,
                profile_source,
            } => {
                if (profile_source == "yaml-target" && self.release_protected())
                    || self.generations.conn_epoch.is_some()
                    || self.drain_in_progress()
                    || self.open_real_path.is_some()
                {
                    return vec![Effect::Reply(reply, Ok(self.session_recovering_reply(now)))];
                }
                let binding_changed = self.profile.device_by_id != profile.device_by_id;
                let patterns = TemplatePatterns::for_template(&profile.template);
                self.deps
                    .rx
                    .set_human_prompt_regex_shared(shared_or_never(&patterns.prompt));
                self.deps.rx.set_human_gate_line_quiet_ns(
                    crate::line_quiet::product_quiet_ns_for_uart(&profile.template.uart),
                );
                self.sid = format!("{}:{}", profile.template.profile_name, profile.com);
                self.password_regex = patterns.password_regex();
                self.patterns = patterns;
                self.deps.rx.set_password_prompt_matcher(
                    self.password_regex.clone(),
                    profile.template.console_unlock_env.clone(),
                );
                self.profile = profile;
                self.profile_source = profile_source;
                let mut effects = Vec::new();
                if binding_changed {
                    self.clear_console_registration();
                    self.human.console_endpoint = None;
                    effects.push(self.publish_binding());
                }
                effects.push(Effect::Reply(reply, Ok(self.ok_session(now))));
                effects
            }
            SessionRequest::SetAlias { alias } => {
                self.profile.alias = alias;
                vec![Effect::Reply(reply, Ok(self.ok_session(now)))]
            }
            SessionRequest::DeviceOnline {
                by_id,
                real_path,
                bind_gen,
            } => {
                // 回覆先於 OpenBridge（executor 依序執行；開埠可能阻塞）。
                let opened = if self.device_delivery_current(&by_id, &real_path, bind_gen) {
                    self.device_attached(&by_id, &real_path, true, now)
                } else {
                    Vec::new()
                };
                let mut effects = vec![Effect::Reply(reply, Ok(self.ok_session(now)))];
                effects.extend(opened);
                effects
            }
            SessionRequest::FileTransfer(req) => self.file_transfer_request(req, None, reply, now),
            SessionRequest::FileTransferAdmitted { req, admission } => {
                self.file_transfer_request(req, Some(admission), reply, now)
            }
            SessionRequest::MarkAttachStalled { epoch } => {
                self.set_state(SessionState::Recovering, now);
                self.drain_stalled = true;
                self.drain_timeout_epoch =
                    Some(epoch.unwrap_or(self.generations.bridge_generation));
                let mut response = self.drain_stalled_reply(now);
                response.insert("error_code", PyValue::from("SESSION_RECOVERING"));
                vec![Effect::Reply(reply, Ok(response))]
            }
            #[cfg(feature = "test-fakes")]
            SessionRequest::QueueLensForTest => vec![Effect::Reply(
                reply,
                Ok(pydict! {
                    "len" => PyValue::from(self.queue.len() as i64),
                    "physical_len" => PyValue::from(self.queue.physical_len() as i64),
                }),
            )],
            SessionRequest::ReleaseDeadlineElapsed { stop_id, deadline } => {
                let mut effects = self.release_deadline_elapsed(stop_id, deadline, now);
                effects.push(Effect::Reply(reply, Ok(pydict! { "ok" => true })));
                effects
            }
            SessionRequest::BindDeadlineElapsed { id } => {
                let mut effects = self.bind_wait_timeout(id, now);
                effects.push(Effect::Reply(reply, Ok(pydict! { "ok" => true })));
                effects
            }
            #[cfg(feature = "test-fakes")]
            SessionRequest::RetiredDrainsForTest => {
                let epochs: Vec<PyValue> = self
                    .retired_drains
                    .iter()
                    .filter(|r| r.custody_token.is_none())
                    .map(|r| PyValue::Int(PyInt::Small(r.epoch as i128)))
                    .collect();
                let custody: Vec<PyValue> = self
                    .retired_drains
                    .iter()
                    .filter_map(|r| r.custody_token)
                    .map(|token| PyValue::Int(PyInt::Small(token as i128)))
                    .collect();
                let observers: Vec<PyValue> = self
                    .custody_attach_replies
                    .iter()
                    .map(|(token, _, _)| PyValue::Int(PyInt::Small(*token as i128)))
                    .collect();
                vec![Effect::Reply(
                    reply,
                    Ok(
                        pydict! { "epochs" => PyValue::List(epochs), "custody" => PyValue::List(custody), "observers" => PyValue::List(observers) },
                    ),
                )]
            }
            #[cfg(feature = "test-fakes")]
            SessionRequest::ForceStateForTest(state) => {
                self.set_state_with(state, now, LeaveReadyQueue::Untouched);
                vec![Effect::Reply(reply, Ok(self.ok_session(now)))]
            }
            #[cfg(feature = "test-fakes")]
            SessionRequest::EmitSessionEventForTest => vec![Effect::SessionEvent("transport_stall"), Effect::Reply(reply, Ok(self.ok_session(now)))],
            #[cfg(feature = "test-fakes")]
            SessionRequest::SetUsbBusidForTest(busid) => {
                self.set_usb_topology(Arc::new(sw_pal::fakes::usb::FakeUsb(busid)));
                vec![Effect::Reply(reply, Ok(self.ok_session(now)))]
            }
            #[cfg(feature = "test-fakes")]
            SessionRequest::PassiveTransportSnapshotForTest => {
                let snapshot = self
                    .generations
                    .conn_epoch
                    .and_then(|epoch| self.deps.rx.passive_transport_snapshot(epoch, now));
                vec![Effect::Reply(
                    reply,
                    Ok(pydict! {
                        "monitoring" => PyValue::from(snapshot.is_some()),
                        "tx_finish_count" => py_int(self.deps.rx.passive_tx_finish_count_for_test() as i128),
                        "first_unanswered_tx_mono" => snapshot
                            .and_then(|input| input.first_unanswered_tx_mono)
                            .map(|value| py_int(value as i128))
                            .unwrap_or(PyValue::Null),
                    }),
                )]
            }
            SessionRequest::InteractiveSend {
                interactive_id,
                data,
                encoding,
            } => self.interactive_send(interactive_id, &data, &encoding, reply, now),
            SessionRequest::InteractiveStatus {
                interactive_id,
                screen_chars,
            } => vec![Effect::Reply(
                reply,
                Ok(self.interactive_status(&interactive_id, screen_chars, now)),
            )],
            SessionRequest::SelfTest {
                timeout_s,
                strict_human_lock,
            } => self.self_test_request(timeout_s, strict_human_lock, reply, now),
            SessionRequest::LogStart => vec![Effect::Reply(reply, self.log_start(now))],
            SessionRequest::LogStop => vec![Effect::Reply(reply, Ok(self.log_stop(now)))],
            SessionRequest::LogStatus => vec![Effect::Reply(reply, Ok(self.log_status(now)))],
            SessionRequest::BackgroundResult {
                cmd_id,
                from_chunk,
                limit,
            } => vec![Effect::Reply(
                reply,
                match self.background.get(&cmd_id) {
                    Some(capture) => capture_reply(capture, from_chunk, limit),
                    None => Ok(
                        pydict! { "ok" => false, "error_code" => "CMD_NOT_FOUND", "cmd_id" => cmd_id },
                    ),
                },
            )],
            SessionRequest::ResultTail {
                cmd_id,
                from_chunk,
                limit,
            } => vec![Effect::Reply(
                reply,
                self.result_tail(&cmd_id, from_chunk, limit),
            )],
            // 其餘請求已於 `handle_request` 分派（GetState、Activity、Submit、Release 系列、AcceptCustody 等）。
            _ => vec![Effect::Reply(
                reply,
                Err(PyErr::value_error("internal error: 未分派的請求")),
            )],
        }
    }

    fn submit(&mut self, mut req: SubmitReq, reply: Reply, now: Mono) -> Vec<Effect> {
        if self.state == SessionState::Recovering {
            return vec![Effect::Reply(
                reply,
                Ok(self.error_session("SESSION_RECOVERING", now)),
            )];
        }
        if self.state == SessionState::Flashing {
            return vec![Effect::Reply(
                reply,
                Ok(self.error_session("FLASHING_BUSY", now)),
            )];
        }
        if self.state != SessionState::Ready {
            if self.state == SessionState::Attached
                && !self.is_passthrough()
                && !self.profile.template.command_capable()
            {
                let mut result =
                    pydict! { "ok" => false, "error_code" => "PROFILE_NOT_COMMAND_CAPABLE" };
                result.insert(
                    "hint",
                    PyValue::from("此 profile 僅支援 console。command_capable 純粹由 profile 的 ready_probe 決定，與 session state 或 console 是否被佔用無關。要下命令：先 `serialwrap session self-test --selector <COM>` 看有無 suggested_profile，再 `serialwrap session pin --selector <COM> --profile <template>` 釘定、`serialwrap session clear --selector <COM>` 套用；或為該 profile 設定 ready_probe。"),
                );
                result.insert(
                    "session",
                    PyValue::Dict(self.public(now, &self.public_ctx())),
                );
                return vec![Effect::Reply(reply, Ok(result))];
            }
            if self.state == SessionState::Attached && self.is_passthrough() {
                let elapsed = self
                    .quiet_since
                    .map(|t| now.saturating_sub(t) as f64 / 1_000_000_000.0)
                    .unwrap_or(0.0);
                let ready_in = py_round((PASSTHROUGH_READY_QUIET_S - elapsed).max(0.0), 1);
                let mut result = pydict! { "ok" => false, "error_code" => "SESSION_NOT_READY" };
                result.insert("passthrough_ready_in_s", PyValue::from(ready_in));
                result.insert(
                    "session",
                    PyValue::Dict(self.public(now, &self.public_ctx())),
                );
                return vec![Effect::Reply(reply, Ok(result))];
            }
            return vec![Effect::Reply(
                reply,
                Ok(self.error_session("SESSION_NOT_READY", now)),
            )];
        }

        if !self.is_passthrough() {
            // `service._resolve_session_id` 的 gate 段：有界化終態照 `get_session_state` 先評估（不論來源），
            // 三個拒絕分支只對非可信者生效（`if not trusted_human`，`service.py:800`）。可信＝RPC 依原始 source
            // 判定的 `trusted_human` OR HumanConsole（OD-74、rulings s2 D5）；永不看 `source` 字首（DF-02）。
            self.expire_reconfirm(now);
            if !req.is_trusted_human()
                && (self.quiet.failed || self.quiet.quiet_active(now) || self.quiet.pending)
            {
                let public = self.public(now, &self.public_ctx());
                if let Some(result) = crate::quiet_gate::submit_gate_reject(&public, &req.source) {
                    return vec![Effect::Reply(reply, Ok(result))];
                }
            }
        }

        req.session_id = self.sid.clone();
        let cmd_id = self.next_uuid();
        // Rust-only（OD-111）：command.submit 取 session 現行 profile 的 `max_console_line_chars` 交給 arbiter；
        // human console 的整行輸入走 `console.rs` 的 `admit`，不套用。
        let line_limit = self.profile.template.max_console_line_chars.clone();
        let admitted =
            match self.deps.registry.admit_with_line_limit(
                req,
                line_limit.as_ref(),
                self.queue_registered,
                cmd_id,
                &self.wall_iso(),
            ) {
                Ok(admitted) => admitted,
                Err(mut result) => {
                    if result.get("session").is_none() {
                        result.insert(
                            "session",
                            PyValue::Dict(self.public(now, &self.public_ctx())),
                        );
                    }
                    return vec![Effect::Reply(reply, Ok(result))];
                }
            };
        // issue 364（BC-27）S2：human 行卡住時，受管命令在 admission 之後直接結束為 `pending_human`（不入列、零 TX）。
        if let Some((meta, response)) = self.human_gate_pending_submit(&admitted, now) {
            return vec![meta, Effect::Reply(reply, Ok(response))];
        }
        self.note_tick_close_interactive(&admitted.queued);
        self.queue.push(admitted.queued, &self.deps.registry);
        let mut effects = vec![Effect::Reply(reply, Ok(admitted.response))];
        effects.extend(self.start_next(now));
        effects
    }

    fn attach_request(
        &mut self,
        force: bool,
        session_attach: bool,
        selector: Option<String>,
        reply: Reply,
        now: Mono,
    ) -> Vec<Effect> {
        // issue 384：人工 attach 結束開埠取消後的取消原因等待與改指吸收窗口。
        self.clear_rebound_markers();
        // P8-3786805-1：OD-63 佔位的回應帶呼叫者原 selector（Python `attach_device` 一律回 `selector`，
        // `origin/main:sw_core/session_manager.py:3423`、`:3448-3453`、`:3513-3526`）；一般 session 維持以 COM 回顯。
        let echo = match (&selector, self.placeholder) {
            (Some(selector), true) => selector.clone(),
            _ => self.profile.com.clone(),
        };
        if self.shutdown_requested {
            return vec![Effect::Reply(reply, Ok(self.session_recovering_reply(now)))];
        }
        // wp510 第 13 項：未確認關閉的 by_id（`UnconfirmedCloses`）。Python `attach_device` 在 stopping 檢查後、任何其他
        // 分支前即回 SESSION_RECOVERING 並附 session 的 drain 欄位（`origin/main:sw_core/session_manager.py:3410-3417`）。
        if !session_attach && self.close_unconfirmed() {
            return vec![Effect::Reply(reply, Ok(self.session_recovering_reply(now)))];
        }
        // P5-T16：`attach_session` 的未綁定早退（Python 同樣只在 device_by_id 為空時；config 會丟棄無 by_id 的 target）。
        if session_attach && self.profile.device_by_id.is_empty() {
            return vec![Effect::Reply(
                reply,
                Ok(self.error_session("DEVICE_NOT_BOUND", now)),
            )];
        }
        let release_inflight = self
            .pending_open_stop
            .as_ref()
            .is_some_and(|pending| pending.kind == StopKind::Release);
        if session_attach && self.state == SessionState::Released && !release_inflight {
            return vec![Effect::Reply(
                reply,
                Ok(pydict! {
                    "ok" => true,
                    "released" => true,
                    "recommended_action" => "device_attach",
                    "session" => self.public(now, &self.public_ctx())
                }),
            )];
        }
        if self.state == SessionState::Flashing {
            if session_attach && self.generations.conn_epoch.is_some() {
                // Python `attach_session`：bridge 存在、非 ATTACHED → `_attach_state_result`：
                // `{"ok":false,"error_code":"FLASHING_BUSY","session"}`（無 `selector`；P7 Task 17
                // `attach_state_result_mapping`，CPython 3.12 實測鍵序 ok, error_code, session）。
                return vec![Effect::Reply(reply, Ok(self.attach_state_result(now)))];
            }
            let mut response = self.error_session("FLASHING_BUSY", now);
            response.insert("selector", PyValue::from(self.profile.com.clone()));
            return vec![Effect::Reply(reply, Ok(response))];
        }
        // RECOVERING 且 bridge 存在、無 drain（reboot recovery 等待中）：Python `device.attach` 走
        // bridge 冪等分支回 `already_attached:true`（`:3418-3421`）；`session.attach` 仍於下方以
        // `_attach_state_result` 回 SESSION_RECOVERING（P7 Task 17 `attach_state_result_mapping`）。
        let recovering_with_bridge =
            self.state == SessionState::Recovering && self.generations.conn_epoch.is_some();
        // drain／release 進行中與 release 持久化：一律 SESSION_RECOVERING（SC-04）。
        if self.drain_in_progress()
            || (self.state == SessionState::Recovering && !recovering_with_bridge)
            || self.pending_bind_commit.is_some()
            || matches!(&self.pending_commit, Some(PendingCommit::Release { .. }))
        {
            return vec![Effect::Reply(reply, Ok(self.session_recovering_reply(now)))];
        }
        // wp510 第 13 項：`session.attach` 遇未確認關閉的 by_id。Python `attach_session` 對無 bridge 的 session：裝置不在
        // → DETACHED＋DEVICE_NOT_FOUND；否則 ATTACHING、清 last_error、重置 reprobe 與帳密告警後 `_spawn_attach`，後者因
        // by_id 在 `_draining_by_ids` 早退、不開埠（`origin/main:sw_core/session_manager.py:3933-3944`、`:3999-4000`、
        // `:4113-4114`）；回 `{"ok":true,"session"}`。Python 此路徑沒有在途表分流，故置於 `attach_inflight` 之前。
        if session_attach && self.generations.conn_epoch.is_none() && self.close_unconfirmed() {
            if !self.device_present {
                self.set_last_error(Some("DEVICE_NOT_FOUND".into()), None);
                self.detached_at = Some(self.wall_iso());
                self.set_state(SessionState::Detached, now);
                return vec![Effect::Reply(
                    reply,
                    Ok(self.error_session("DEVICE_NOT_FOUND", now)),
                )];
            }
            self.set_last_error(None, None);
            self.reset_reprobe_budget();
            self.credentials_warned = false;
            self.set_state(SessionState::Attaching, now);
            return vec![Effect::Reply(reply, Ok(self.ok_session(now)))];
        }
        // bridge 尚未接上的 attach 在途（Python 在途表 `_attach_ops`／`_preopened_ports`／`_active_attach_ops`）：
        // 待開埠（clear 後等 manager 再解析）、開埠中、已開埠等 unreleased 落盤。
        let attach_inflight = self.pending_attach.is_some()
            || self.open_real_path.is_some()
            // retired drain 未收斂且沒有自身 bridge（DR-4 c；Python 作業仍在 `_active_attach_ops`，`:3428-3432`）。有自身
            // bridge 時先走下方有 bridge 的冪等判斷（Python `:3420` 先於在途表分流 `:3427-3443`；審查 P8-566d90b-2）。
            || (self.generations.conn_epoch.is_none() && !self.retired_drains.is_empty())
            || self.external_attach.is_some()
            || (self.state == SessionState::Attaching && self.generations.conn_epoch.is_none())
            || matches!(&self.pending_commit, Some(PendingCommit::Attach { .. }));
        if attach_inflight {
            // 審查 P8-140c92e-1：Python `attach_device` 先查 `by_id not in self._devices`（`:3423-3424`），才進在途表
            // 分流（`:3428`）；`update_devices`（`:4022-4030`）拔除時先換掉 `_devices`。在途期間裝置已拔除
            // （DETACHED／RELEASED 收到 `DeviceDetached` 只清 `device_present`，在途開埠仍留著）→ DEVICE_NOT_PRESENT。
            if !session_attach && !self.device_present {
                return vec![Effect::Reply(
                    reply,
                    Ok(self.device_not_present_reply(&echo)),
                )];
            }
            if session_attach {
                // Python `attach_session` 的在途表分流（`origin/main:sw_core/session_manager.py:3888-3912`、
                // `:3933-3944`）：release 在途已由上方 drain gate 回 SESSION_RECOVERING；RELEASED 由前置分支回
                // `released:true`。一般在途時裝置離線就收斂為 DETACHED＋DEVICE_NOT_FOUND；在線則只重設 session 狀態，
                // `_spawn_attach` 會以現有作業去重，不得再發 OpenBridge。
                if !self.device_present {
                    self.set_last_error(Some("DEVICE_NOT_FOUND".into()), None);
                    self.detached_at = Some(self.wall_iso());
                    self.set_state(SessionState::Detached, now);
                    return vec![Effect::Reply(
                        reply,
                        Ok(self.error_session("DEVICE_NOT_FOUND", now)),
                    )];
                }
                self.set_state(SessionState::Attaching, now);
                self.set_last_error(None, None);
                self.reset_reprobe_budget();
                if self.actor_open_path().is_none() {
                    // 0.5.3 收斂（已知未修 B，`docs/session-convergence.md` §6）：在途的只有退休 bridge 的關閉、W6 外部 attach
                    // （或沒有在途工作的 ATTACHING）時，沒有任何作業會在結束後把這次 ATTACHING 接回；記下欠重開，在途的都結算
                    // 後以目前路徑開一次（外部 attach 成功接上時由 `converge` 取消；Python `_spawn_attach` 的作業結束後重試，
                    // `:4126-4145`）。
                    self.owe_reopen(OwedReopen::Direct);
                }
                return vec![Effect::Reply(reply, Ok(self.ok_session(now)))];
            }
            // S1X-a-3（G13）：`device.attach` 遇單純 attach 進行中回 `{"ok":true,"session"}`
            // （`origin/main:sw_core/session_manager.py:3428-3443`、`:3457-3467`）。`_attach_inflight_draining_locked`
            // （`:3384-3398`）的 drain 與在途 release 已由上方分支擋下；剩下 RELEASED（含自 RELEASED 開埠後 unreleased
            // 尚未落盤，Rust state 仍為 RELEASED）與 RELEASED 持久化未完成，仍屬 release 進行中。
            if self.state != SessionState::Released && !self.release_persist_pending {
                self.reset_reprobe_budget();
                return vec![Effect::Reply(reply, Ok(self.ok_session(now)))];
            }
            return vec![Effect::Reply(reply, Ok(self.session_recovering_reply(now)))];
        }
        if self.generations.conn_epoch.is_some() {
            if session_attach {
                if self.is_passthrough() && self.state == SessionState::Attached {
                    return vec![Effect::Reply(reply, Ok(self.ok_session(now)))];
                }
                let human_lease = self.lease.as_ref().is_some_and(InteractiveLease::is_human);
                if !human_lease && self.state == SessionState::Attached {
                    return self.reprobe_existing_bridge(reply, ReprobeWaiter::Attach, now);
                }
                if self.is_passthrough() {
                    return vec![Effect::Reply(reply, Ok(self.ok_session(now)))];
                }
                return vec![Effect::Reply(reply, Ok(self.attach_state_result(now)))];
            }
            if self.state == SessionState::Attaching {
                // S1X-a-3（G13）：bridge 已開但 attach 登入未完成（Python `_attach_bridges`）。Python 此時
                // `session.bridge` 仍為 None（`session_manager.py:4996-5000` 只設 `attach_bridge`），不走 `:3421` 的
                // `already_attached`，而是在途表分支回 `{"ok":true,"session"}`（`:3436-3437`）。
                return vec![Effect::Reply(reply, Ok(self.ok_session(now)))];
            }
            return vec![Effect::Reply(
                reply,
                Ok(pydict! {
                    "ok" => true,
                    "already_attached" => true,
                    "session" => self.public(now, &self.public_ctx())
                }),
            )];
        }
        if self.release_persist_pending {
            return vec![Effect::Reply(reply, Ok(self.session_recovering_reply(now)))];
        }
        if !self.device_present && session_attach {
            // P5-T16：`attach_session` 無 bridge 且裝置不在快照 → DETACHED＋DEVICE_NOT_FOUND（Python 1:1）。
            self.set_last_error(Some("DEVICE_NOT_FOUND".into()), None);
            self.detached_at = Some(self.wall_iso());
            self.set_state(SessionState::Detached, now);
            return vec![Effect::Reply(
                reply,
                Ok(self.error_session("DEVICE_NOT_FOUND", now)),
            )];
        }
        if !self.device_present {
            return vec![Effect::Reply(
                reply,
                Ok(self.device_not_present_reply(&echo)),
            )];
        }
        self.reset_reprobe_budget();
        let real_path = self
            .known_real_path
            .clone()
            .unwrap_or_else(|| self.profile.device_by_id.clone());
        let placeholder = (self.placeholder && !session_attach).then_some(PlaceholderAttach {
            token: 0,
            phase: PlaceholderPhase::Preparing,
            force,
            os_error: None,
        });
        let is_placeholder = placeholder.is_some();
        if is_placeholder && self.handoff_frozen() {
            // T14（設計 §3.1.7）：凍結期間不啟動新工作；已入列的佔位 attach 回 `handoff_frozen`（RPC admission 對新請求回同一
            // 形狀，見 sw-daemon `service.rs`）。
            return vec![Effect::Reply(reply, Ok(Self::handoff_frozen_reply()))];
        }
        let previous_state = self.state;
        self.generations.fsm_gen = self.generations.fsm_gen.saturating_add(1);
        self.open_generation = self.generations.fsm_gen;
        self.open_real_path = Some(real_path.clone());
        self.pending_attach = Some(PendingAttach {
            generation: self.open_generation,
            by_id: self.profile.device_by_id.clone(),
            real_path: real_path.clone(),
            reply,
            previous_state,
            session_attach,
            precheck_holders: !force,
            selector,
            placeholder,
        });
        if is_placeholder {
            // D3（設計 §3.1.4 W1 第 2 步）：先準備交接 worker，回饋成功才開埠（`handoff_worker_prepared`）。
            return vec![Effect::PrepareHandoffWorker];
        }
        vec![Effect::OpenBridge {
            dev: DevicePath(real_path),
            cfg: self.serial_config(),
            precheck_holders: !force,
            password_regex: self.password_regex.clone(),
            unlock_env: self.profile.template.console_unlock_env.clone(),
        }]
    }

    /// Python `attach_device` 裝置不在快照時的回應（`session_manager.py:3423-3424`），鍵序 ok／error_code／selector／
    /// device_by_id。
    fn device_not_present_reply(&self, selector: &str) -> PyDict {
        pydict! {
            "ok" => false,
            "error_code" => "DEVICE_NOT_PRESENT",
            "selector" => selector.to_string(),
            "device_by_id" => self.profile.device_by_id.clone()
        }
    }

    /// 凍結期間已入列者的拒絕形狀（與 RPC admission 相同：`FLUSHED_BY_SHUTDOWN`＋`reason:"handoff_frozen"`）。
    fn handoff_frozen_reply() -> PyDict {
        pydict! {
            "ok" => false,
            "error_code" => "FLUSHED_BY_SHUTDOWN",
            "reason" => "handoff_frozen"
        }
    }

    /// P5-T16：`bind_session`（session 層）：同值冪等、有 bridge 先 `StopKind::Bind` drain、否則立即改綁。
    /// 改綁後一律 DETACHED＋`DEVICE_NOT_FOUND`；裝置在線時由 manager 隨後送 `DeviceAttached` 進 ATTACHING。
    fn bind_request(
        &mut self,
        by_id: String,
        reply: Reply,
        opening_token: Option<u64>,
        persist: bool,
        now: Mono,
    ) -> Vec<Effect> {
        // issue 384：改綁結束開埠取消後的取消原因等待與改指吸收窗口。
        self.clear_rebound_markers();
        if self.flash_busy() {
            // Python `bind_session` 鍵序：ok／error_code／selector／session（P8 Task 8：含 probe 窗口）。
            return vec![Effect::Reply(reply, Ok(self.flash_busy_reply(now)))];
        }
        if self.generations.conn_epoch.is_some()
            && self.profile.device_by_id == by_id
            && matches!(self.state, SessionState::Ready | SessionState::Attached)
        {
            return vec![Effect::Reply(
                reply,
                Ok(pydict! {
                    "ok" => true,
                    "already_bound" => true,
                    "session" => self.public(now, &self.public_ctx())
                }),
            )];
        }
        if self.external_attach.is_none() {
            if let Some(token) = opening_token {
                self.external_attach = Some(token);
                self.external_claimed = false;
                // 一般開埠與 ClaimCustody 共用終態處理；bind 取消後不得再進登入。
                self.custody_opening = self.open_real_path.is_some();
            }
        }
        if self.open_real_path.is_some() && self.pending_not_found_retry.is_some() {
            // i300 重試開埠在途時，bind 必須取消該世代並等其終態；遲到成功只排空舊 handle，之後才提交新綁定。
            self.pending_bind = Some(by_id);
            self.pending_bind_persist = persist;
            return self.begin_stop(StopKind::Bind, Some(reply), now).0;
        }
        if let Some(token) = self.external_attach {
            // 保管在途（出生即接管、`AcceptCustody`；設計 §3.1.4 bind「一律等到終態」）：取消本 session 的帳本紀錄並等到
            // 終態，上限 3000 ms（Python `bind_session` 取消作業後等 `done`，確認關閉才遞迴 bind，
            // `origin/main:sw_core/session_manager.py:3676-3694`、`:3727`；逾時設 RECOVERING＋stalled，`:3697-3711`）。
            let mut effects = Vec::new();
            if !self.external_claimed {
                self.external_claimed = true;
                effects.push(Effect::ClaimForStop {
                    token,
                    cancel: crate::custody::CustodyCancel::Bind,
                    release_deadline: None,
                });
            }
            effects.extend(self.push_bind_wait(by_id, reply, persist, now));
            return effects;
        }
        if self.open_real_path.is_some()
            || self.pending_attach.is_some()
            || self.pending_bind_commit.is_some()
            || matches!(&self.pending_commit, Some(PendingCommit::Attach { .. }))
        {
            return vec![Effect::Reply(reply, Ok(self.session_recovering_reply(now)))];
        }
        if !self.retired_drains.is_empty() {
            return self.bind_wait_retired_drains(by_id, reply, persist, now);
        }
        if self.generations.conn_epoch.is_some() {
            self.pending_bind = Some(by_id);
            self.pending_bind_persist = persist;
            return self.begin_stop(StopKind::Bind, Some(reply), now).0;
        }
        self.apply_bind(by_id, now, vec![reply], persist)
    }

    /// BindWait（設計 §3.1.6）：退休 bridge 的 handle 尚未確認關閉時，bind 等到其終態，上限 3000 ms。
    /// - 已有失敗回條（D1 iii，終態已知）：立即回 SESSION_RECOVERING＋stalled，不改綁。
    /// - 仍待回條：掛起並排 `BindWaitTimeout`；成功回條後重新走 bind（Python 遞迴 `:3727`），失敗回條或逾時回
    ///   SESSION_RECOVERING＋stalled（`retired_drain_receipt`、`bind_wait_timeout`）。
    fn bind_wait_retired_drains(
        &mut self,
        target: String,
        reply: Reply,
        persist: bool,
        now: Mono,
    ) -> Vec<Effect> {
        if self
            .retired_drains
            .iter()
            .any(|entry| entry.receipt == RetiredReceipt::Failed)
        {
            return vec![Effect::Reply(reply, Ok(self.bind_stalled_reply(now)))];
        }
        self.push_bind_wait(target, reply, persist, now)
    }

    /// 掛起一筆 BindWait 並排 `BindWaitTimeout`（actor 期限計時器；RPC 執行緒另依 `WaitAck::Bind` 以實時通知，
    /// SPEC-GAP 2）。
    fn push_bind_wait(
        &mut self,
        target: String,
        reply: Reply,
        persist: bool,
        now: Mono,
    ) -> Vec<Effect> {
        self.next_bind_wait_id = self.next_bind_wait_id.saturating_add(1);
        let id = self.next_bind_wait_id;
        let deadline_rt = std::time::Instant::now()
            + std::time::Duration::from_millis(crate::resources::DRAIN_TIMEOUT_MS);
        self.bind_waits.push(BindWait {
            id,
            target,
            reply,
            persist,
            deadline_rt,
            release_joined: false,
            replug: Replug::None,
        });
        vec![Effect::Schedule {
            at: now.saturating_add(crate::resources::DRAIN_TIMEOUT_MS.saturating_mul(1_000_000)),
            ev: TimerEvent::BindWaitTimeout { id },
        }]
    }

    /// Python `bind_session` 等待逾時或關閉失敗：活 session 設 RECOVERING、`drain_stalled`、`drain_timeout_epoch`，回
    /// SESSION_RECOVERING（`origin/main:sw_core/session_manager.py:3697-3711`）。
    fn bind_stalled_reply(&mut self, now: Mono) -> PyDict {
        self.set_state(SessionState::Recovering, now);
        self.drain_stalled = true;
        self.drain_timeout_epoch = Some(self.generations.bridge_generation);
        self.session_recovering_reply(now)
    }

    /// BindWait 期限到（只回該 bind waiter；已由終態回覆者不動）。
    fn bind_wait_timeout(&mut self, id: u64, now: Mono) -> Vec<Effect> {
        let Some(index) = self.bind_waits.iter().position(|wait| wait.id == id) else {
            return Vec::new();
        };
        let wait = self.bind_waits.remove(index);
        if self.bind_stall.is_none() {
            // 0.5.3 收斂（Q1）：記下這個 RECOVERING 由 bind 逾時造成，在途工作結算後要離開（`settle_bind_stall`）。關閉未確認
            // 的路徑（`fail_bind_waits`、`bind_wait_retired_drains`）不記：D1 iii 由人處理。
            self.bind_stall = Some(BindStall { timer: None });
        }
        vec![Effect::Reply(wait.reply, Ok(self.bind_stalled_reply(now)))]
    }

    /// bind 逾時後仍有在途工作（與 `resume_bind_waits` 相同的阻擋條件，加上還沒走完的 bind 與開埠失敗的落盤）。
    fn bind_stall_blocked(&self) -> bool {
        !self.retired_drains.is_empty()
            || self.open_in_flight()
            || self.custody_opening
            || self.pending_bind_commit.is_some()
            || !self.attach_failed_commit.is_empty()
            || !self.bind_waits.is_empty()
            || self.close_unconfirmed()
    }

    /// 0.5.3 收斂（Q1，`docs/session-convergence.md` §5.5）：bind 等在途工作逾時後停在 `RECOVERING`；在途工作都結算後排一次
    /// 寬限計時器，到期才離開（`bind_stall_settle`）。
    ///
    /// 不在結算當下離開：呼叫端剛收到 SESSION_RECOVERING，下一步通常是重試 bind 或 recover。立即以舊綁定重新開埠，重試的
    /// bind 又要取消並等待這次開埠，可能再次逾時。寬限沿用 bind 的等待期限（`DRAIN_TIMEOUT_MS`），不另設數值。Python
    /// `bind_session` 逾時後沒有後續、一直停在 RECOVERING（`origin/main:sw_core/session_manager.py:3697-3711`）。
    fn settle_bind_stall(&mut self, now: Mono) -> Vec<Effect> {
        let Some(stall) = self.bind_stall else {
            return Vec::new();
        };
        if self.state != SessionState::Recovering
            || self.generations.conn_epoch.is_some()
            || self.drain_in_progress()
            || self.shutdown_requested
        {
            // 已被其他操作帶離 RECOVERING，或由停止、shutdown 接手收尾。
            self.bind_stall = None;
            return Vec::new();
        }
        if stall.timer.is_some() || self.bind_stall_blocked() {
            return Vec::new();
        }
        self.next_bind_wait_id = self.next_bind_wait_id.saturating_add(1);
        let id = self.next_bind_wait_id;
        self.bind_stall = Some(BindStall { timer: Some(id) });
        vec![Effect::Schedule {
            at: now.saturating_add(crate::resources::DRAIN_TIMEOUT_MS.saturating_mul(1_000_000)),
            ev: TimerEvent::BindStallSettle { id },
        }]
    }

    /// 寬限到期：離開 bind 逾時的 `RECOVERING`。原本 `RELEASED` 者回到 `RELEASED`；其餘為 `DETACHED`，裝置在線時記為欠重開
    /// （`converge` 隨後交 manager 再解析，Q5），最後的裝置事件是改指時不自動開新路徑（Q6，issue 384）。
    fn bind_stall_settle(&mut self, id: u64, now: Mono) {
        if self.bind_stall.is_none_or(|stall| stall.timer != Some(id)) {
            return;
        }
        if self.bind_stall_blocked() {
            // 寬限期間又有新的在途工作：它結算後由 `settle_bind_stall` 重排。
            self.bind_stall = Some(BindStall { timer: None });
            return;
        }
        if self.released_hold {
            self.return_to_released(now);
            return;
        }
        self.bind_stall = None;
        self.drain_stalled = false;
        self.drain_timeout_epoch = None;
        self.set_state(SessionState::Detached, now);
        if self.last_error.as_deref() == Some("DEVICE_REBOUND_REQUIRED") {
            return;
        }
        if self.device_present {
            self.owe_reopen(OwedReopen::Reattach);
        } else if self.last_error.is_none() {
            self.record_device_removed();
        }
    }

    /// retired drain 收到失敗回條：所有 bind waiter 立即回 SESSION_RECOVERING＋stalled（bind 收到終態即回）。
    fn fail_bind_waits(&mut self, now: Mono) -> Vec<Effect> {
        let waits = std::mem::take(&mut self.bind_waits);
        waits
            .into_iter()
            .map(|wait| Effect::Reply(wait.reply, Ok(self.bind_stalled_reply(now))))
            .collect()
    }

    /// retired drain 全部成功收斂：bind waiter 重新走 bind（Python 遞迴 `:3727`）；期間有停止進行中（release 等）時回
    /// SESSION_RECOVERING＋當下的 drain 欄位（Python `release_request` 已設時，`:3716-3726`）。
    fn resume_bind_waits(&mut self, now: Mono) -> Vec<Effect> {
        // 收斂規則（設計 §3.1.3）：retired drain 與保管紀錄都已終態才重新走 bind。
        if !self.retired_drains.is_empty()
            || self.external_attach.is_some()
            || self.open_real_path.is_some()
            || self.pending_attach.is_some()
            || self.pending_bind_commit.is_some()
            || matches!(&self.pending_commit, Some(PendingCommit::Attach { .. }))
        {
            return Vec::new();
        }
        let waits = std::mem::take(&mut self.bind_waits);
        let mut effects = Vec::new();
        for wait in waits {
            if wait.release_joined || self.pending_open_stop.is_some() || self.stop.is_some() {
                effects.push(Effect::Reply(
                    wait.reply,
                    Ok(self.session_recovering_reply(now)),
                ));
            } else {
                if wait.replug == Replug::Replugged {
                    // 釋出中的拔插沒有記成欠重開；`apply_bind` 隨即據此記下插回並清除。
                    self.owe_reopen(OwedReopen::Reattach);
                }
                effects.extend(self.bind_request(wait.target, wait.reply, None, wait.persist, now));
            }
        }
        effects
    }

    /// 改綁的狀態套用（離開 RELEASED、清 released metadata、裝置視為未在線）。RPC bind 先更新 session 與 binding
    /// 記憶體狀態（Python `origin/main:sw_core/session_manager.py:3781-3791`），再於 `:3810` 呼叫 `_save_state`；
    /// `_save_state` 失敗時沿 RPC 回傳例外，不回滾已套用的記憶體狀態。內部 DETACHED-rebind 由 manager 在保管移交後提交。
    fn apply_bind(
        &mut self,
        target: String,
        now: Mono,
        waiters: Vec<Reply>,
        persist: bool,
    ) -> Vec<Effect> {
        if self.profile.device_by_id != target {
            self.clear_console_registration();
            self.human.console_endpoint = None;
        }
        self.cancel_not_found_retry();
        // 0.5.3 收斂（Q5）：bind 等待期間同一 by_id 拔除又插回（拔除標記記下了插回，或已欠一次重開：開埠在途時插回為
        // `Reattach`、舊 handle 關閉中插回為 `Direct`）。成功時由 manager 的 `DeviceOnline` 接回；落盤失敗時由
        // `state_committed` 交 manager 再解析。
        let replugged = target == self.profile.device_by_id
            && (self.owed_reopen.is_some()
                || self
                    .open_removal
                    .as_ref()
                    .is_some_and(|removal| removal.replugged));
        // BC-40：拔除標記屬於舊綁定。
        self.open_removal = None;
        self.cancel_owed(OwedReopen::Reattach);
        if self.state == SessionState::Released || self.released_hold {
            self.release_persist_pending = false;
            self.pending_release = None;
        }
        self.clear_release_record();
        self.profile.device_by_id = target;
        self.device_present = false;
        self.known_real_path = None;
        self.set_last_error(Some("DEVICE_NOT_FOUND".into()), None);
        self.set_state(SessionState::Detached, now);
        let mut closed = vec![self.publish_binding()];
        let response = self.ok_session(now);
        if !persist {
            let orphaned = waiters.is_empty();
            closed.extend(waiters.into_iter().map(|reply| Effect::Reply(reply, Ok(response.clone()))));
            if orphaned {
                closed.extend(self.reattach_after_orphaned_bind());
            }
            return closed;
        }
        let id = self.next_commit();
        self.pending_bind_commit = Some(PendingBindCommit {
            id,
            waiters,
            response,
            replugged,
        });
        closed.push(Effect::Persist {
            commit_id: id,
            delta: StateDelta::Bind {
                sid: self.sid.clone(),
                by_id: self.profile.device_by_id.clone(),
            },
        });
        closed
    }

    /// 0.5.3 收斂（Q5）：改綁在 bind 的等待者都已回覆（停止期限回 SESSION_RECOVERING）之後才完成，或 bind 等待期間曾插回
    /// 而改綁的落盤失敗時，manager 的 bind 執行緒已結束或收到例外、不會再送 `DeviceOnline`；由 actor 交 manager 再解析目標 by_id 一次（裝置
    /// 在線即 `DeviceAttached`）。`real_path` 留空：目標 by_id 的路徑由 manager 解析（actor 改綁後不知道）。
    /// Python `_complete_drain` 的 bind 分支同樣不依賴 RPC 回覆，自行 `_spawn_attach(target)`
    /// （`origin/main:sw_core/session_manager.py:2955-2988`）。
    fn reattach_after_orphaned_bind(&self) -> Vec<Effect> {
        if self.shutdown_requested || self.profile.device_by_id.is_empty() {
            return Vec::new();
        }
        vec![Effect::Reattach {
            by_id: self.profile.device_by_id.clone(),
            real_path: String::new(),
        }]
    }

    /// 綁定世代只由 actor 產生；manager 以效果同步，不依 RPC 是否收到回覆另行推算。
    fn publish_binding(&mut self) -> Effect {
        self.binding_generation = self.binding_generation.saturating_add(1);
        Effect::PublishBinding {
            by_id: self.profile.device_by_id.clone(),
            bind_gen: self.binding_generation,
        }
    }

    fn serial_config(&self) -> SerialConfig {
        let uart = &self.profile.template.uart;
        SerialConfig::from_uart_profile(
            pyint_to_u32(&uart.baud, 115_200),
            pyint_to_u8(&uart.data_bits, 8),
            &uart.parity,
            pyint_to_u8(&uart.stop_bits, 1),
            &uart.flow_control,
            uart.xonxoff,
        )
    }

    /// 裝置在線通知：DETACHED（或 clear 收尾等待再 attach）時開埠。`bind_online` 為 `session.bind` 改綁後的
    /// `DeviceOnline`（Python `bind_session` 在 RPC 內即設 ATTACHING＋last_error=None 再 `_spawn_attach`，
    /// `origin/main:sw_core/session_manager.py:3789-3812`、`:2955-2967`）。
    fn device_attached(
        &mut self,
        by_id: &str,
        real_path: &str,
        bind_online: bool,
        now: Mono,
    ) -> Vec<Effect> {
        if by_id != self.profile.device_by_id {
            return Vec::new();
        }
        if self.shutdown_requested {
            return Vec::new();
        }
        if self.open_removal.is_some() && self.removable_open_in_flight() {
            // BC-40（O1、O3）：拔除前送出的開埠還沒結算，只記下已插回；結算並關閉後才開新的（`resume_after_removal`）。
            self.note_open_replugged(real_path);
            return Vec::new();
        }
        if self.release_protected() {
            for wait in self.bind_waits.iter_mut().filter(|wait| wait.target == by_id) {
                if wait.replug == Replug::Unplugged {
                    wait.replug = Replug::Replugged;
                }
            }
            return Vec::new();
        }
        let awaiting = self.reattach_pending && self.state == SessionState::Attaching;
        if self.state != SessionState::Detached && !awaiting {
            // BC-45（0.5.3，Q5）：一般 READY／ATTACHED 拔除的排空期間（`from_open == false`）插回，同樣記下，排空完成後接回；
            // 0.5.2 與 Python 在這裡遺失通知（插著卻不接）。只限停止的最後一個裝置事件是拔除：改指照 issue 384 不接回。
            let removed_drain = self.stop.as_ref().is_some_and(|stop| {
                stop.post_kind.clone().unwrap_or(stop.kind.clone()) == StopKind::Removed
            });
            if self.pending_open_stop.is_some()
                || self.stop.as_ref().is_some_and(|s| s.from_open)
                || removed_drain
            {
                // issue 384：改指的 `DeviceAttached` 在開埠在途的停止期間到達（不開埠）；停止收斂時不再吸收下一個。
                self.attach_seen_during_open_stop = true;
            } else if self.open_real_path.as_deref() == Some(real_path) {
                self.attach_absorbed_by_open = true;
            }
            return Vec::new();
        }
        if self.state == SessionState::Detached
            && self.last_error.as_deref() == Some("ATTACH_FAILED:FileNotFoundError")
        {
            self.cancel_not_found_retry();
        }
        self.device_present = true;
        self.known_real_path = Some(real_path.to_string());
        self.open_cancel_cause_pending = false;
        if self.state == SessionState::Detached && std::mem::take(&mut self.rebound_absorb_attach) {
            // issue 384（BC-40）：改指已取消在途的 attach 並收斂為 DETACHED＋DEVICE_REBOUND_REQUIRED；同一次改指的
            // `DeviceAttached` 只更新裝置事實、不開埠（Python `_spawn_attach` 遇同 by_id 在途作業即去重，
            // `origin/main:sw_core/session_manager.py:4115-4116`）。之後由 `session.attach` 等操作或下一次裝置事件接回。
            return Vec::new();
        }
        if let Some(in_flight) = self.actor_open_path().map(str::to_string) {
            // BC-40（O1）：DETACHED 上的 attach RPC 還在等開埠結果或落盤，不另送開埠。路徑相同者由該次開埠接手；路徑已變者
            // 結算時關閉舊 handle，再以目前路徑開（O3）。
            if in_flight != real_path {
                self.open_removal = Some(OpenRemoval {
                    detached: true,
                    replugged: true,
                });
            }
            return Vec::new();
        }
        if self.close_unconfirmed() {
            // wp510 第 13 項：未確認關閉的 by_id 不開埠。Python `_spawn_attach`／`_attach_by_id` 早退、不改狀態
            // （`origin/main:sw_core/session_manager.py:4113-4114`、`:4847-4848`）；bind 已先設 ATTACHING。
            // 再解析的結果已送到（只是被未確認關閉擋下，D1 iii 由人處理），不再等它（Q4）。
            self.reattach_pending = false;
            if bind_online {
                self.set_last_error(None, None);
                self.set_state(SessionState::Attaching, now);
            }
            return Vec::new();
        }
        self.reattach_pending = false;
        self.set_last_error(None, None);
        if let Some(token) = self.external_attach {
            // 本 session 擁有的帳本紀錄（`AcceptCustody`）：以 `ClaimCustody` 認領原 handle，不另開新 handle（C1′）。
            // W6 worker 仍在開埠／PROBE（等 offer）時不認領：紀錄尚非 `Held`，由 `CustodyOffer` 開埠（設計 §3.1.4 W6）。
            if self.open_real_path.is_some() || self.external_offer_pending {
                return Vec::new();
            }
            return vec![self.custody_open_effect(token, real_path, now)];
        }
        if self.generations.conn_epoch.is_none() && !self.retired_drains.is_empty() {
            // 單次在途（設計 DR-8；規格 §5.2.4）：退休 bridge 的 handle 尚未確認關閉，同一 session 不另開第二個 handle；
            // 回條（handle_closed:true）到了才以目前路徑開（`retired_drain_receipt`）。Python 的 `_spawn_attach` 遇同
            // by_id 在途作業即去重、由該作業結束後的重試開埠（`origin/main:sw_core/session_manager.py:4114`、`:4126-4145`）。
            self.set_state(SessionState::Attaching, now);
            self.owe_reopen(OwedReopen::Direct);
            return Vec::new();
        }
        self.generations.fsm_gen = self.generations.fsm_gen.saturating_add(1);
        self.open_generation = self.generations.fsm_gen;
        if awaiting {
            if let Some(pending) = self.pending_attach.as_mut().filter(|p| p.by_id == by_id && p.real_path == real_path) {
                pending.generation = self.open_generation;
            }
        }
        self.open_real_path = Some(real_path.to_string());
        self.set_state(SessionState::Attaching, now);
        vec![Effect::OpenBridge {
            dev: DevicePath(real_path.to_string()),
            cfg: self.serial_config(),
            precheck_holders: self.pending_attach.as_ref()
                .filter(|p| p.by_id == by_id && p.real_path == real_path)
                .is_some_and(|p| p.precheck_holders),
            password_regex: self.password_regex.clone(),
            unlock_env: self.profile.template.console_unlock_env.clone(),
        }]
    }

    fn bridge_opened(
        &mut self,
        epoch_hint: u64,
        result: Result<OpenedBridge, OpenFailure>,
        now: Mono,
    ) -> Vec<Effect> {
        // 保管紀錄的開埠工作（`ClaimCustody`）回報終態：之後本 session 不再持有該紀錄（已接手、已關閉或已由取消者收尾）。
        // 只看明確記錄的開埠種類（審查 P8-7bb9935-1）：一般開埠的終態不清除保管。
        let custody_open = std::mem::take(&mut self.custody_opening);
        let attach_absorbed = std::mem::take(&mut self.attach_absorbed_by_open);
        let custody_token = match (&result, &self.custody_observation) {
            (Ok(opened), Some(crate::custody::CustodyBarrier::Pending(rec))) if matches!(rec.phase, crate::custody::CustodyPhaseSnapshot::Bridged { epoch, .. } if epoch == opened.epoch) => {
                Some(rec.token)
            }
            _ => custody_open.then_some(self.external_attach).flatten(),
        };
        let mut cancelled_custody = None;
        if result.is_ok() {
            if let Some(index) = self.retired_drains.iter().position(|entry| {
                entry.purpose == CustodyWaitPurpose::Close
                    && entry.custody_token.is_some()
                    && entry.custody_token == custody_token
            }) {
                // 同一資源從保管帳本交給 actor 排空：移除 token 等待後，於下方原子換成 epoch／stop_id 等待，
                // 不把 AdoptBridge 的 tombstone 當成關閉成功回條（C3、C5）。
                cancelled_custody = Some(self.retired_drains.remove(index).release_deadline_rt);
                // P8-22acfbb-1：替換期間仍有關閉義務，保持 fence 鏡像為 true；由 retire_opened_bridge 加入 epoch 後
                // 統一發布，避免 shutdown 在 RELEASED 快照後讀到短暫的 false 而漏列 worker。
                #[cfg(feature = "test-fakes")]
                if let Some(hook) = &self.retired_drain_replace_hook {
                    hook();
                }
            }
        }
        // Observe 項目保留原 token，不取消正常接手；AdoptBridge 確認接手後由 CustodyPoll 補收解除。
        if custody_open {
            self.external_attach = None;
            self.external_claimed = false;
        }
        let custody_cancelled = custody_open
            && matches!(
                &result,
                Err(OpenFailure::Cancelled | OpenFailure::CloseBlocked)
            );
        if custody_cancelled && self.pending_open_stop.is_none() && !self.bind_waits.is_empty() {
            // bind 取消了保管開埠（BindWait 在等）：開埠已到終態，等帳本紀錄的關閉終態後重新走 bind（`settle_retired`）。
            self.open_real_path = None;
            let mut effects = self.reply_cancelled_attach(now);
            effects.extend(self.try_converge(now));
            return effects;
        }
        let epoch = result.as_ref().ok().map(|opened| opened.epoch);
        let mut effects = if cancelled_custody.is_some() {
            // bind 在 Bridged 窗口寫入取消：只接手以退休排空，不啟動登入。release／shutdown 已加入時仍保留
            // PendingOpenStop（含首次期限與逾時狀態），由配對回條後的 try_converge → finish_pending_open_stop
            // 完成在途作業的收尾（Python `_finish_attach_op`，origin/main:sw_core/session_manager.py:4339-4364）；
            // 轉成自身 bridge 的 StopOp 會遺失已 RELEASED 作業的恢復、清 drain 與落盤語意（P8-e385ed0-1）。
            self.open_real_path = None;
            let mut effects = self.reply_cancelled_attach(now);
            effects.extend(self.retire_opened_bridge(result.expect("已確認成功的開埠")));
            effects
        } else if self.open_removal.is_some() && self.pending_open_stop.is_none() {
            self.removed_open_finished(result, now)
        } else {
            // 開埠因 by_id 被占用而沒有開、期間吸收過同路徑的通知：占用者（佔位退休的交接 handle 等）關閉後要由人推進，改記
            // 欠重開。有停止接管、關閉未確認（D1 iii）者不適用；改指已送到者有停止接管，裝置表已改指而通知未到者由重驗排除。
            let owe = attach_absorbed
                && self.pending_open_stop.is_none()
                && matches!(result, Err(OpenFailure::CloseBlocked));
            let path = self.open_real_path.clone().filter(|_| owe);
            let effects = self.bridge_opened_inner(epoch_hint, result, now);
            if let Some(path) = path {
                if self.state == SessionState::Detached
                    && self.device_present
                    && !self.close_unconfirmed()
                    && self.device_delivery_current(
                        &self.profile.device_by_id,
                        &path,
                        self.binding_generation,
                    )
                {
                    self.owe_reopen(OwedReopen::Reattach);
                }
            }
            effects
        };
        if let Some(deadline) = cancelled_custody {
            if let Some(entry) = self
                .retired_drains
                .iter_mut()
                .find(|entry| Some(entry.epoch) == epoch)
            {
                entry.release_deadline_rt = deadline;
            }
        }
        if custody_open || !self.bind_waits.is_empty() {
            effects.extend(self.try_converge(now));
        }
        effects
    }

    /// bind 取消一般開埠時，原 attach 依停止時的公開狀態回覆，不阻擋 BindWait 的後續收斂。
    fn reply_cancelled_attach(&mut self, now: Mono) -> Vec<Effect> {
        self.pending_attach
            .take()
            .map(|pending| Effect::Reply(pending.reply, Ok(self.session_recovering_reply(now))))
            .into_iter()
            .collect()
    }

    fn bridge_opened_inner(
        &mut self,
        _epoch_hint: u64,
        result: Result<OpenedBridge, OpenFailure>,
        now: Mono,
    ) -> Vec<Effect> {
        // L3：尚未交付的 handle 已確認關閉，保留 attach 等待者，以新 catalog 重新解析。
        if matches!(&result, Err(OpenFailure::Other(e)) if e.py_message == "PROFILE_CATALOG_CHANGED")
            && self.pending_open_stop.is_none() && self.stop.is_none() && !self.shutdown_requested
        {
            self.open_real_path = None;
            self.external_attach = None;
            self.external_claimed = false;
            self.reattach_pending = true;
            self.set_state(SessionState::Attaching, now);
            return if self.pending_attach.is_some() {
                vec![Effect::RetryProfileAttach { by_id: self.profile.device_by_id.clone() }]
            } else {
                vec![Effect::Reattach { by_id: self.profile.device_by_id.clone(), real_path: String::new() }]
            };
        }
        match result {
            Ok(opened) => {
                if let Some(pending) = self.pending_open_stop.take() {
                    return self.drain_opened_bridge(pending, opened, now);
                }

                let attach_matches = self.pending_attach.as_ref().is_none_or(|pending| {
                    pending.generation == self.open_generation
                        && pending.real_path == opened.real_path
                        && pending.by_id == self.profile.device_by_id
                });
                let path_matches = self
                    .open_real_path
                    .as_deref()
                    .is_some_and(|path| path == opened.real_path)
                    && self
                        .known_real_path
                        .as_deref()
                        .is_none_or(|path| path == opened.real_path);
                if !attach_matches
                    || !path_matches
                    || self.state != SessionState::Attaching && self.pending_attach.is_none()
                {
                    if self
                        .pending_not_found_retry
                        .as_ref()
                        .is_some_and(|retry| retry.generation == self.open_generation)
                    {
                        self.pending_not_found_retry = None;
                    }
                    let opened_path = opened.real_path.clone();
                    let mut effects = self.retire_opened_bridge(opened);
                    if let Some(pending) = self.pending_attach.take() {
                        self.open_real_path = None;
                        effects.push(Effect::Reply(
                            pending.reply,
                            Ok(self.session_recovering_reply(now)),
                        ));
                    } else if self.state == SessionState::Attaching
                        && !path_matches
                        && !self.shutdown_requested
                    {
                        // #50（P5-T16）：attach 收尾時仍需 attach（Python `_spawn_attach` finally 再 spawn）。單次在途
                        // （設計 DR-8 a／b；擁有者 2026-11-11 SPEC-GAP 1 裁決）：舊路徑的 bridge 已退休排空，等它的關閉回條
                        // （`handle_closed:true`）到了才以目前 known_real_path 重開（`retired_drain_receipt`）；回條前不送
                        // 新路徑的 `OpenBridge`，同一 session 任何時刻最多一個 handle。
                        self.open_real_path = None;
                        self.owe_reopen(OwedReopen::Direct);
                    } else if self.state != SessionState::Attaching
                        && self.open_real_path.as_deref() == Some(opened_path.as_str())
                    {
                        // wp510 第九次整包審查 High（P8-8463b22-1）：非 ATTACHING（release 已設 RECOVERING）時不接手，
                        // 本次開埠已到終態；清除在途標記，遲到的 release 收尾才不會等待
                        // 不再回報的開埠（Python `_finish_attach_op` 完成 RELEASED，`:4340-4363`）。
                        self.open_real_path = None;
                    }
                    return effects;
                }

                if self
                    .pending_not_found_retry
                    .as_ref()
                    .is_some_and(|retry| retry.generation == self.open_generation)
                {
                    self.pending_not_found_retry = None;
                }
                self.open_real_path = None;
                if let Some(pending) = self.pending_attach.take() {
                    let id = self.next_commit();
                    self.pending_commit = Some(PendingCommit::Attach {
                        id,
                        opened,
                        reply: pending.reply,
                        previous_state: pending.previous_state,
                        session_attach: pending.session_attach,
                    });
                    return vec![Effect::Persist {
                        commit_id: id,
                        delta: StateDelta::Unreleased {
                            sid: self.sid.clone(),
                        },
                    }];
                }
                self.adopt_opened_bridge(opened, now)
            }
            Err(failure) => {
                let close_unconfirmed = matches!(failure, OpenFailure::CloseUnconfirmed(_));
                let failure = match failure {
                    OpenFailure::CloseUnconfirmed(cause) => *cause,
                    other => other,
                };
                let retry_matches = self
                    .pending_not_found_retry
                    .as_ref()
                    .is_some_and(|retry| retry.generation == self.open_generation);
                if retry_matches
                    && self.pending_open_stop.is_none()
                    && (close_unconfirmed || matches!(failure, OpenFailure::CloseBlocked))
                {
                    let retry = self
                        .pending_not_found_retry
                        .take()
                        .expect("符合世代的 i300 重試標記仍在");
                    self.open_real_path = None;
                    self.reprobe = retry.reprobe_before;
                    self.i300_retry_budget_active = retry.retry_active_before;
                    self.set_last_error(Some(retry.last_error), None);
                    self.set_state(SessionState::Detached, now);
                    return Vec::new();
                }
                if retry_matches {
                    self.pending_not_found_retry = None;
                    if !matches!(failure, OpenFailure::NotFound) {
                        crate::reprobe::cancel_pending(&mut self.reprobe);
                    }
                }
                if close_unconfirmed && self.pending_open_stop.is_some() {
                    // wp510 第五次整包審查 High：handle 未確認關閉時不得以後續的一般開埠錯誤完成排空。
                    self.open_real_path = None;
                    return self.pending_open_close_unconfirmed(now);
                }
                if matches!(failure, OpenFailure::CloseBlocked) && self.pending_open_stop.is_none()
                {
                    self.open_real_path = None;
                    // issue 384（BC-40）：只有 ATTACHING（停在這裡就是 issue 384 的卡住起點）與 DETACHED 上等開埠結果的
                    // attach RPC 改為收斂；bind 等待逾時後的 RECOVERING、RELEASED 上的 device.attach 等其他狀態照 0.5.2
                    // （審查 P8-7bb9935-1 的 bind 逾時 RECOVERING 由 recover 接手）。
                    if self.close_unconfirmed()
                        || !matches!(self.state, SessionState::Attaching | SessionState::Detached)
                    {
                        // wp510 第 13 項：開埠 gate 於執行時發現 by_id 的關閉未確認（actor 發出 `OpenBridge` 之後才登記），
                        // 未開埠。比照 actor 端各入口的阻擋結果收尾。
                        return self.open_blocked_by_unconfirmed_close(now);
                    }
                    return self.open_cancelled_without_stop(now);
                }
                let failure_error = open_failure_last_error(&failure);
                if let Some(pending) = self.pending_open_stop.take() {
                    self.open_real_path = None;
                    if matches!(pending.kind, StopKind::Release | StopKind::Shutdown)
                        && !self.retired_drains.is_empty()
                    {
                        // 開埠已到終態，但先前退休的 bridge 仍持有 handle（收斂規則）：release／shutdown 留到其回條才完成
                        // （`retired_drain_receipt`）。其他停止（clear、拔除、改指等）沒有等待 retired drain 的收尾路徑，
                        // 照開埠終態完成，與 `begin_stop`、`worker_stopped` 的範圍一致（審查 P8-566d90b-1）。
                        self.pending_open_stop = Some(pending);
                        return Vec::new();
                    }
                    self.finish_pending_open_stop(pending, now)
                } else if let Some(pending) = self.pending_attach.take() {
                    self.open_real_path = None;
                    self.attach_open_failed(pending, failure, failure_error, now)
                } else if self.state == SessionState::Attaching {
                    self.set_last_error(Some(failure_error), None);
                    if self.device_present
                        && !self.profile.device_by_id.is_empty()
                        && self.last_error.as_deref()
                            == Some("ATTACH_FAILED:FileNotFoundError")
                    {
                        self.i300_retry_budget_active = true;
                    }
                    self.attached_real_path = None;
                    self.open_real_path = None;
                    self.set_state(SessionState::Detached, now);
                    Vec::new()
                } else {
                    // wp510 第九次整包審查 High（P8-8463b22-1）：非 ATTACHING（release 已設 RECOVERING）時開埠失敗也是
                    // 終態；清除在途標記，遲到的 release 收尾才能完成 RELEASED（`:4340-4363`）。
                    self.open_real_path = None;
                    Vec::new()
                }
            }
        }
    }

    fn drain_opened_bridge(
        &mut self,
        pending: PendingOpenStop,
        opened: OpenedBridge,
        now: Mono,
    ) -> Vec<Effect> {
        self.custody_transfers.push(opened.epoch);
        // 落盤期間才加入 release 的路徑同樣把保管 token 原子轉成自身 StopOp，不能留待 ack tombstone 結算。
        if let Some(crate::custody::CustodyBarrier::Pending(rec)) = &self.custody_observation {
            if matches!(rec.phase, crate::custody::CustodyPhaseSnapshot::Bridged { epoch, .. } if epoch == opened.epoch)
            {
                self.retired_drains
                    .retain(|entry| entry.custody_token != Some(rec.token));
            }
        }
        let id = pending.id;
        let kind = pending.kind.clone();
        let waiters = pending.waiters;
        let started = pending.started;
        let stalled = pending.stalled;
        let already_released = pending.already_released;
        let post_kind = pending.post_kind;
        // G8（#243）：開埠在途收到的 release＝Python `_finish_attach_op`（`session_manager.py:4339-4344`）的
        // `release_request` 分支，以 `_detach_session_locked`（`:2704`）同步 detach、歸零證據等待；已 RELEASED 的
        // 冪等 release 不 detach。之後的 drain 收斂（`worker_stopped`）照 `_complete_drain` 不再碰此欄。
        if kind == StopKind::Release && !already_released {
            self.quiet.boot_evidence_wait_until = 0;
        }
        let OpenedBridge {
            epoch,
            worker,
            real_path,
            sentinel,
            ..
        } = opened;
        if let Some(pty) = sentinel {
            // bridge 立即進 drain：預建的哨兵 PTY 不登記。
            self.fx_buf
                .push(Effect::ConsoleDiscard { token: pty.token });
        }
        self.generations.conn_epoch = Some(epoch);
        self.attached_real_path = None;
        self.open_real_path = None;
        self.stop = Some(StopOp {
            id,
            kind,
            epoch,
            waiters,
            started,
            stalled,
            already_released,
            aborted_op: None,
            post_kind,
            from_open: true,
        });
        self.deps.fence.with(|f| {
            f.active_epoch = None;
            f.frozen = true;
            f.owner_gen = self.generations.owner_gen;
            f.fsm_gen = self.generations.fsm_gen;
        });
        self.publish_retired_drains();
        if !already_released {
            self.set_state(SessionState::Recovering, now);
        }
        vec![
            Effect::AdoptBridge {
                epoch,
                worker,
                real_path,
            },
            Effect::BeginDrain { stop_id: id, epoch },
            Effect::Schedule {
                at: started
                    .saturating_add(crate::resources::DRAIN_TIMEOUT_MS.saturating_mul(1_000_000)),
                ev: TimerEvent::DrainTimeout { epoch, stop_id: id },
            },
        ]
    }

    /// by_id 的關閉未確認（`UnconfirmedCloses`；Python `by_id in self._draining_by_ids`）。
    fn close_unconfirmed(&self) -> bool {
        self.deps
            .unconfirmed_closes
            .contains(&self.profile.device_by_id)
    }

    /// issue 384（BC-40）：停止流程判斷「開埠在途」的明確標記，不由狀態推斷。
    ///
    /// | 標記 | 設定點 | 清除點 |
    /// |---|---|---|
    /// | `open_real_path` | 發出 `OpenBridge`／`ClaimCustody`（`device_attached`、`attach_request`、`recover_request`、`reprobe_tick`、`reopen_known_device`、`custody_open_effect`） | 該開埠的 `BridgeOpened`（成功或失敗）、`PlaceholderOpened`、佔位準備失敗 |
    /// | `pending_attach` | `attach_request`（attach RPC 等開埠結果） | 回覆該 RPC 的各收尾點（開埠終態、佔位退休、停止） |
    /// | `external_attach` | 出生即接管、`AcceptCustody`、`BeginExternalAttach` | 保管開埠的 `BridgeOpened`、`CustodyClaimed`（沒有保管開埠在途時）、W6 worker 的 `CustodyTerminal` |
    /// | `PendingCommit::Attach` | 開埠成功、落盤中 | 落盤回條 |
    ///
    /// 每個清除點之後都會收斂停止（`finish_pending_open_stop` 或 `try_converge`）與在途時的拔除（`converge`），
    /// 沒有任何標記時不建立停止。
    fn open_in_flight(&self) -> bool {
        self.actor_open_path().is_some() || self.external_attach.is_some()
    }

    /// 本 session 自己送出、尚未結算的開埠（含等落盤的 attach）所用的路徑；不含等 offer 的外部保管。
    fn actor_open_path(&self) -> Option<&str> {
        self.open_real_path
            .as_deref()
            .or_else(|| {
                self.pending_attach
                    .as_ref()
                    // L3：catalog 重試已確認舊 handle 關閉；保留的是 RPC 等待者，不是開埠作業。
                    .filter(|_| !self.reattach_pending)
                    .map(|pending| pending.real_path.as_str())
            })
            .or(match &self.pending_commit {
                Some(PendingCommit::Attach { opened, .. }) => Some(opened.real_path.as_str()),
                _ => None,
            })
    }

    // BC-40（擁有者 0.5.3「同一塊板同一時間只能有一個 handle」）：開埠在途時的拔除與重插。
    //
    // | 規則 | 位置 |
    // |---|---|
    // | O1 在途結算前不另送開埠 | `device_attached`、`attach_request`、`recover_request`、`reprobe_tick`、`begin_external_attach` |
    // | O2 在途時拔除：成功的 handle 立即關閉，收斂 DETACHED＋DEVICE_REMOVED | `open_removed` → `removed_open_finished`／`state_committed`／`custody_offer` |
    // | O3 拔除後插回：舊的結算並關閉後才開新的 | `note_open_replugged` → `resume_after_removal` |
    // | O4 DETACHED 收到拔除 | `record_device_removed` |
    // | O5 清單判定消失不直接改狀態 | `mark_missing_device` |
    //
    // 停止流程（release、shutdown、clear、改指、改綁）一旦開始就接管在途的開埠，標記由 `begin_stop`／`apply_bind` 取走。

    /// 可由拔除標記處理的開埠在途：沒有 bridge、沒有停止流程接管，也不是 OD-63 佔位（其開埠由 `RetirePlaceholder` 重驗裝置）。
    fn removable_open_in_flight(&self) -> bool {
        self.open_in_flight()
            && self.generations.conn_epoch.is_none()
            && !self.drain_in_progress()
            && self
                .pending_attach
                .as_ref()
                .is_none_or(|pending| pending.placeholder.is_none())
    }

    /// 記下開埠在途時的離線；同一次拔除依序有 `DeviceMissing` 與 `DeviceDetached`，之前的插回不再算數。
    fn note_open_removal(&mut self, detached: bool) {
        self.open_removal = Some(OpenRemoval {
            detached: detached || self.open_removal.is_some_and(|removal| removal.detached),
            replugged: false,
        });
    }

    /// 拔除標記存在而裝置已插回：更新裝置事實，不開埠。
    fn note_open_replugged(&mut self, real_path: &str) {
        self.device_present = true;
        self.known_real_path = Some(real_path.to_string());
        self.open_cancel_cause_pending = false;
        if let Some(removal) = self.open_removal.as_mut() {
            removal.replugged = true;
        }
    }

    /// O2：開埠在途時的拔除。只留標記並取消本 session 的保管紀錄；結算由 `converge` 收斂。
    fn open_removed(&mut self) -> Vec<Effect> {
        self.open_cancel_cause_pending = false;
        self.note_open_removal(true);
        // G8（#243）：拔除在沒有 bridge 時歸零非同步 reboot 的證據等待（同 `begin_stop` 的拔除）。
        self.quiet.boot_evidence_wait_until = 0;
        if self.state == SessionState::Detached {
            self.record_device_removed();
        }
        self.claim_removed_custody()
    }

    /// 對仍由本 session 持有的保管紀錄發一次 `ClaimForStop{Device}`（C5、C6）。
    fn claim_removed_custody(&mut self) -> Vec<Effect> {
        let Some(token) = self.external_attach.filter(|_| !self.external_claimed) else {
            return Vec::new();
        };
        self.external_claimed = true;
        vec![Effect::ClaimForStop {
            token,
            cancel: crate::custody::CustodyCancel::Device,
            release_deadline: None,
        }]
    }

    /// O4：寫入 `DEVICE_REMOVED`；契約標為終局的錯誤（要人處理才會清除）比「裝置不在」更具體，不覆寫。
    fn record_device_removed(&mut self) {
        let terminal = self
            .last_error
            .as_deref()
            .and_then(sw_proto::session_last_errors::SessionLastError::parse)
            .is_some_and(|error| error.is_terminal());
        if !terminal {
            self.set_last_error(Some("DEVICE_REMOVED".into()), None);
        }
    }

    /// O2：拔除後，在途的開埠回報終態。成功的 handle 立即關閉；失敗不進 issue 300 的重試、不寫 `ATTACH_FAILED`。
    fn removed_open_finished(
        &mut self,
        result: Result<OpenedBridge, OpenFailure>,
        now: Mono,
    ) -> Vec<Effect> {
        let open_path = self.open_real_path.take();
        self.cancel_not_found_retry();
        let pending = self.pending_attach.take();
        let (mut effects, failure) = match result {
            Ok(opened) => (self.retire_opened_bridge(opened), None),
            Err(failure) => (Vec::new(), Some(failure)),
        };
        self.finish_open_removal(now);
        if let Some(pending) = pending {
            let open_path = open_path.as_deref().unwrap_or(&pending.real_path);
            let response =
                self.removed_attach_reply(pending.session_attach, open_path, failure, now);
            effects.push(Effect::Reply(pending.reply, Ok(response)));
        }
        effects
    }

    /// 拔除後等待中的 attach RPC 的回覆，照 Python `attach_device`：開埠本身失敗依原因回覆
    /// （`origin/main:sw_core/session_manager.py:3510-3567`）；取得 handle 或被取消後重驗裝置，不在或路徑不同回
    /// DEVICE_NOT_PRESENT，路徑相同但作業已取消回 SESSION_RECOVERING（`:3576-3631`）。`session.attach` 在裝置不在時回
    /// DEVICE_NOT_FOUND（`attach_session`）。
    fn removed_attach_reply(
        &self,
        session_attach: bool,
        open_path: &str,
        failure: Option<OpenFailure>,
        now: Mono,
    ) -> PyDict {
        let com = &self.profile.com;
        let current = self.device_present
            && self
                .known_real_path
                .as_deref()
                .is_some_and(|path| path == open_path);
        match failure {
            Some(OpenFailure::Held(holder) | OpenFailure::AccessDenied(holder)) => {
                Self::still_held_reply(com, holder.pids)
            }
            _ if session_attach && !self.device_present => {
                self.error_session("DEVICE_NOT_FOUND", now)
            }
            _ if session_attach => self.session_recovering_reply(now),
            Some(OpenFailure::NotFound) => self.device_not_present_reply(com),
            None | Some(OpenFailure::Cancelled | OpenFailure::CloseBlocked) if !current => {
                self.device_not_present_reply(com)
            }
            _ => self.session_recovering_reply(now),
        }
    }

    /// 拔除標記的結算：在途的開埠已到終態。`RELEASED` 不變；其餘收斂為 DETACHED，期間已插回者排定重新 attach。
    fn finish_open_removal(&mut self, now: Mono) {
        let Some(removal) = self.open_removal.take() else {
            return;
        };
        if self.state == SessionState::Released || self.released_hold {
            // bind 逾時前是 RELEASED 者同樣維持 RELEASED 保護，由 `bind_stall_settle` 收尾。
            return;
        }
        self.reattach_pending = false;
        self.attached_real_path = None;
        if removal.detached {
            self.record_device_removed();
        } else if self.last_error.is_none() {
            self.set_last_error(Some("DEVICE_NOT_FOUND".into()), None);
        }
        self.set_state(SessionState::Detached, now);
        if self.detached_at.is_none() {
            self.detached_at = Some(self.wall_iso());
        }
        self.owed_reopen =
            (removal.replugged && self.device_present).then_some(OwedReopen::Reattach);
    }

    /// 0.5.3 收斂的單一結算函式（`docs/session-convergence.md` §5）：每個事件處理完都經過這裡，依「目前還有哪些在途工作、
    /// 有沒有欠重開」決定下一步，停止、clear、改指、拔除不各自另寫收尾。
    ///
    /// 1. 拔除標記：在途的開埠都結算了才收尾（O5），收尾時依是否已插回決定欠重開（O3）。
    /// 2. 已持有 bridge（且沒有停止）：欠重開與等 manager 再解析的標記都已滿足，清除（Q4）；不在 ATTACHING 時不再等 manager
    ///    再解析。RELEASED 不必另外處理：release 的停止開始時已清除欠重開，RELEASED 期間也沒有地方會再設。
    /// 3. 等在途工作的 bind：阻擋條件都清空時重新走 bind（`resume_bind_waits`）。
    /// 4. bind 等待逾時後的 `RECOVERING`：在途工作都結算後排寬限計時器離開（`settle_bind_stall`）。
    /// 5. 欠重開：`Reattach` 等舊 handle 都確認關閉後交 manager 再解析；`Direct` 等退休回條、外部 attach 與開埠都結算後
    ///    以目前路徑重開。被停止、改綁、離線或已有 bridge 取代者取消。
    ///
    /// 等待中的 RPC 由各在途工作的結算回覆（`begin_stop`、`bridge_opened`、`state_committed`、`attach_failed_committed`、
    /// 停止的期限與關閉未確認）；這裡不另外回覆。
    fn converge(&mut self, now: Mono) -> Vec<Effect> {
        if self.open_removal.is_some() && !self.open_in_flight() {
            self.finish_open_removal(now);
        }
        if self.generations.conn_epoch.is_some()
            && self.stop.is_none()
            && self.pending_open_stop.is_none()
        {
            self.owed_reopen = None;
            self.reattach_pending = false;
        }
        if self.state != SessionState::Attaching {
            // 等 manager 再解析（`reattach_pending`）只在 clear 收尾的 ATTACHING 有意義（`device_attached`／
            // `can_accept_external` 都只在 ATTACHING 讀它）：停止、改指、開埠結算等已把 session 帶離 ATTACHING 時結束（Q4）。
            self.reattach_pending = false;
        }
        let mut effects = Vec::new();
        if !self.bind_waits.is_empty() {
            // 3. 等在途工作的 bind：阻擋條件（退休回條、保管紀錄、開埠、落盤中的 attach 或前一次 bind）都清空時重新走 bind；
            //    例如前一次 bind 的落盤剛完成，不等到 BindWaitTimeout 才回 SESSION_RECOVERING（Q1、Q2）。條件不足時
            //    `resume_bind_waits` 不動。
            effects.extend(self.resume_bind_waits(now));
        }
        effects.extend(self.settle_bind_stall(now));
        effects.extend(match self.owed_reopen {
            Some(OwedReopen::Reattach) => self.resume_after_removal(now),
            Some(OwedReopen::Direct) => self.resume_direct(now),
            None => Vec::new(),
        });
        effects
    }

    /// 記下欠重開；`Direct` 優先於 `Reattach`（直接重開時不必再交 manager 再解析）。
    fn owe_reopen(&mut self, kind: OwedReopen) {
        if !(kind == OwedReopen::Reattach && self.owed_reopen == Some(OwedReopen::Direct)) {
            self.owed_reopen = Some(kind);
        }
    }

    /// 取消指定種類的欠重開（其他種類不動）。
    fn cancel_owed(&mut self, kind: OwedReopen) {
        if self.owed_reopen == Some(kind) {
            self.owed_reopen = None;
        }
    }

    /// 欠重開 `Direct` 的唯一結算處：退休回條、外部 attach、開埠與落盤都結算後，以目前路徑重開一次（單次在途 DR-8 b、
    /// recover 撞上等 offer 的 W6 外部 attach、已知未修 B）。只在真正被取代時取消；暫時不能開時保留到下一個事件出口。
    fn resume_direct(&mut self, now: Mono) -> Vec<Effect> {
        if !self.retired_drains.is_empty()
            || self.external_attach.is_some()
            || self.actor_open_path().is_some()
            || self.custody_opening
        {
            return Vec::new();
        }
        // 被取代：已離開這次 ATTACHING（停止、改綁、開埠失敗、bind 逾時等）、已有 bridge、shutdown 或離線。
        let superseded = self.state != SessionState::Attaching
            || self.stop.is_some()
            || self.pending_open_stop.is_some()
            || self.generations.conn_epoch.is_some()
            || self.shutdown_requested
            || !self.device_present;
        if superseded {
            self.cancel_owed(OwedReopen::Direct);
            return Vec::new();
        }
        // 暫時不能開：bind 等待中（由 bind 決定）、交接凍結（撤銷後重播的事件出口再結算）。
        if !self.bind_waits.is_empty()
            || !matches!(
                self.handoff_freeze_state(),
                crate::admission::HandoffFreezeState::Open
            )
        {
            return Vec::new();
        }
        self.cancel_owed(OwedReopen::Direct);
        self.reopen_known_device(SessionState::Attaching, now)
    }

    /// O3：裝置已插回，舊的開埠已結算；等舊 handle 確認關閉後交 manager 再解析、重新 attach 一次。其他操作已接手（新的開埠、
    /// 停止、release）或裝置又離線者不再接回。
    fn resume_after_removal(&mut self, now: Mono) -> Vec<Effect> {
        let superseded = self.open_in_flight()
            || self.reattach_pending
            || self.generations.conn_epoch.is_some()
            || self.drain_in_progress()
            || self.shutdown_requested
            || !self.device_present
            || !matches!(self.state, SessionState::Attaching | SessionState::Detached);
        if superseded {
            self.cancel_owed(OwedReopen::Reattach);
            return Vec::new();
        }
        if !self.retired_drains.is_empty()
            || !self.bind_waits.is_empty()
            || self.close_unconfirmed()
            || !matches!(
                self.handoff_freeze_state(),
                crate::admission::HandoffFreezeState::Open
            )
        {
            return Vec::new();
        }
        self.cancel_owed(OwedReopen::Reattach);
        self.set_last_error(None, None);
        self.request_reattach(now)
    }

    /// issue 384：結束開埠取消後的取消原因等待與改指吸收窗口（新的 attach／recover／bind／停止等生命週期事件）。
    fn clear_rebound_markers(&mut self) {
        self.open_cancel_cause_pending = false;
        self.rebound_absorb_attach = false;
    }

    /// issue 384（BC-40）：開埠被取消（`CloseBlocked`）而 by_id 沒有未確認關閉，session 為 ATTACHING 或 DETACHED（呼叫端
    /// 已排除其他狀態）。取消者（改指、拔除等）已關閉保管紀錄或正在關閉其他紀錄，本 session 沒有任何在途工作，立即收斂為
    /// DETACHED，不停在 ATTACHING。等待中的 attach RPC 照
    /// 0.5.2 回覆（`session.attach` 成功、`device.attach` SESSION_RECOVERING，與 `open_blocked_by_unconfirmed_close` 相同）；
    /// 取消原因的 `DeviceDetached` 之後到時由 `device_detached` 寫入 `last_error`。
    fn open_cancelled_without_stop(&mut self, now: Mono) -> Vec<Effect> {
        let mut effects = Vec::new();
        if let Some(pending) = self.pending_attach.take() {
            if pending.session_attach {
                self.set_last_error(None, None);
                self.reset_reprobe_budget();
                self.credentials_warned = false;
                self.set_state(SessionState::Attaching, now);
                effects.push(Effect::Reply(pending.reply, Ok(self.ok_session(now))));
            } else {
                self.set_state(pending.previous_state, now);
                effects.push(Effect::Reply(
                    pending.reply,
                    Ok(self.session_recovering_reply(now)),
                ));
            }
        }
        self.reattach_pending = false;
        self.attached_real_path = None;
        self.open_cancel_cause_pending = true;
        self.set_state(SessionState::Detached, now);
        effects
    }

    /// 開埠 gate 回 `OpenFailure::CloseBlocked`（未開埠）：`device.attach` 照 Python 開埠後重驗 drain 的分支回
    /// SESSION_RECOVERING、狀態不變（`origin/main:sw_core/session_manager.py:3576-3588`、`:3614-3631`）；
    /// `session.attach` 照 `attach_session` 停在 ATTACHING 回成功（`:3933-3944`、`:3999-4000`）；其餘（hotplug、recover、
    /// clear、bind、reprobe 的再 attach）照 `_spawn_attach` 早退，維持已寫入的 ATTACHING（`:4113-4114`）。
    fn open_blocked_by_unconfirmed_close(&mut self, now: Mono) -> Vec<Effect> {
        let Some(pending) = self.pending_attach.take() else {
            return Vec::new();
        };
        if pending.session_attach {
            self.set_last_error(None, None);
            self.reset_reprobe_budget();
            self.credentials_warned = false;
            self.set_state(SessionState::Attaching, now);
            return vec![Effect::Reply(pending.reply, Ok(self.ok_session(now)))];
        }
        self.set_state(pending.previous_state, now);
        vec![Effect::Reply(
            pending.reply,
            Ok(self.session_recovering_reply(now)),
        )]
    }

    /// 開埠在途的 stop 收到 `OpenFailure::CloseUnconfirmed`：正式 bridge 接手前的 handle 關閉回條為 `closed:false`。
    /// Python `_finish_attach_op` 關閉失敗即回 False、保留作業且不設 `done`（`origin/main:sw_core/session_manager.py:4322-4332`）。
    /// D1 + T-1: 處理失敗回條時只標記 stalled 並保留，不立即回覆 release waiter，也不改 session 的 drain 欄位；
    /// 留由既有的期限計時器（`mark_drain_timeout`）回 DRAIN_STALLED，期限已過之後的 release 才立即回。
    fn pending_open_close_unconfirmed(&mut self, now: Mono) -> Vec<Effect> {
        let mut waiters = Vec::new();
        let mut kind = None;
        if let Some(pending) = &mut self.pending_open_stop {
            pending.close_failed = true;
            if pending.kind != StopKind::Release {
                self.drain_stalled = true;
                self.drain_timeout_epoch = Some(self.generations.bridge_generation);
            }
            if matches!(pending.kind, StopKind::Clear | StopKind::Bind) {
                // 關閉未確認（D1 iii）：停止不會完成，clear、bind 的等待者立即回覆（Q2）。release 照 T-1 等首次期限（期限
                // 已過之後還在等的只有加入的 shutdown）；shutdown 自己的停止與拔除、改指等停止（等待者只會是加入的 shutdown）
                // 照舊不回覆，manager 停止序以期限判為未排空（DR-4(b)）。
                kind = Some(pending.kind.clone());
                waiters.extend(pending.waiters.drain(..));
            }
        }
        match kind {
            Some(kind) => {
                let response = self
                    .stalled_stop_reply(&kind, now)
                    .unwrap_or_else(|| self.drain_stalled_reply(now));
                waiters
                    .into_iter()
                    .map(|waiter| Effect::Reply(waiter, Ok(response.clone())))
                    .collect()
            }
            None => Vec::new(),
        }
    }

    fn finish_pending_open_stop(&mut self, pending: PendingOpenStop, now: Mono) -> Vec<Effect> {
        let attach_seen = std::mem::take(&mut self.attach_seen_during_open_stop);
        // Python clear 不等待已取消 attach worker 的 `done`；保管 token 仍由 retired_drains 等待，
        // 但開埠工作終態後 clear 可先回 ATTACHING，closed:true 才允許重試。
        let custody_clear =
            pending.kind == StopKind::Clear && pending.custody_clear_token.is_some();
        let (blocked, effects) = if custody_clear {
            (false, Vec::new())
        } else {
            self.await_observed_custody(now)
        };
        if blocked {
            self.pending_open_stop = Some(pending);
            return effects;
        }
        self.drain_stalled = false;
        if pending.kind == StopKind::Release {
            // Python `_finish_attach_op` 的 release 分支：作業收尾一併清 `drain_timeout_epoch`
            // （`origin/main:sw_core/session_manager.py:4346-4351`；P8-c4913ae-1）。
            self.drain_timeout_epoch = None;
            if pending.already_released {
                self.set_state(SessionState::Released, now);
                // WP4-1（設計 v3 §1.2）：Python `_finish_attach_op` 的 release 收尾對已 RELEASED 的 session 補
                // `released_by = released_by or source`、`released_at = released_at or now_iso()`，reason 沿用，標記
                // `_release_persist_pending` 後持久化（`origin/main:sw_core/session_manager.py:4339-4363`）；失敗時 release 回例外並
                // 留給下一次 release 重試（`:3206-3209`、`:4359-4363`）。
                let source = pending
                    .release_source
                    .clone()
                    .unwrap_or_else(|| "cli".to_string());
                if self.released_by.as_deref().is_none_or(str::is_empty) {
                    if let Some(row) = &mut self.restored_release {
                        row.released_by = PyValue::from(source.clone());
                    }
                    self.released_by = Some(source);
                }
                if self.released_at.as_deref().is_none_or(str::is_empty) {
                    let at = self.wall_iso();
                    if let Some(row) = &mut self.restored_release {
                        row.released_at = PyValue::from(at.clone());
                    }
                    self.released_at = Some(at);
                }
                // 收尾的持久化沒有 RPC 呼叫端承接例外（失敗時告警一次）；等待中的 release 於其後各自重試（Python release 見
                // `_release_persist_pending` 仍為真即再 `_persist_release_state`，`:3206-3207`）。
                self.release_persist_pending = true;
                return self.persist_release_unowned(
                    pending
                        .waiters
                        .into_iter()
                        .map(|reply| (reply, true))
                        .collect(),
                );
            }
            // G8（#243）：開埠失敗後同樣走 `_finish_attach_op` 的 release 同步 detach（`session_manager.py:4344`），
            // 歸零證據等待；clear／拔除／重綁已在 `begin_stop` 建立 pending 時歸零。
            self.quiet.boot_evidence_wait_until = 0;
            self.finish_release(now);
            return self.persist_release(
                pending
                    .waiters
                    .into_iter()
                    .map(|reply| (reply, false))
                    .collect(),
            );
        }
        if pending.kind == StopKind::Bind {
            self.open_real_path = None;
            // 0.5.3 收斂（Q5）：bind 接手在途開埠期間同一 by_id 拔除又插回，與其他停止相同記為欠重開，交 `apply_bind` 判斷
            // （成功時由 manager 的 `DeviceOnline` 接回，落盤失敗時由 actor 交 manager 再解析）。
            if attach_seen
                && pending.post_kind == Some(StopKind::Removed)
                && self.device_present
                && !self.shutdown_requested
            {
                self.owe_reopen(OwedReopen::Reattach);
            }
            let target = self
                .pending_bind
                .take()
                .expect("i300 bind 收尾需保留待提交的目標綁定");
            let persist = std::mem::take(&mut self.pending_bind_persist);
            return self.apply_bind(target, now, pending.waiters, persist);
        }
        self.attached_real_path = None;
        self.generations.conn_epoch = None;
        let kind = pending.post_kind.unwrap_or(pending.kind);
        let mut effects = Vec::new();
        // 停止期間最後一次拔除或改指之後裝置又插回。
        let replugged = attach_seen && self.device_present && !self.shutdown_requested;
        match kind {
            StopKind::Removed => {
                self.set_last_error(Some("DEVICE_REMOVED".into()), None);
                if replugged {
                    // BC-40（O3）：保留插回的裝置事實，收斂後接回。
                    self.owe_reopen(OwedReopen::Reattach);
                } else {
                    self.device_present = false;
                    self.known_real_path = None;
                }
            }
            StopKind::Rebound => {
                self.set_last_error(Some("DEVICE_REBOUND_REQUIRED".into()), None);
                // issue 384（BC-40）：改指取消了在途的 attach；同一次改指的 `DeviceAttached` 還沒到時，到了也不開埠（Python
                // `_spawn_attach` 遇同 by_id 在途作業即去重，`origin/main:sw_core/session_manager.py:4115-4116`）。
                self.rebound_absorb_attach = !attach_seen && !self.shutdown_requested;
            }
            StopKind::IoError if !self.pending_auto_login => self.set_last_error(None, None),
            StopKind::Clear => {
                self.reset_reprobe_for_lifecycle();
                if let Some(token) = pending.custody_clear_token {
                    if self.device_present && !self.shutdown_requested {
                        self.set_last_error(None, None);
                        self.set_state(SessionState::Attaching, now);
                        let close_pending = self.retired_drains.iter().any(|entry| {
                            entry.custody_token == Some(token)
                                && entry.purpose == CustodyWaitPurpose::Close
                                && entry.receipt == RetiredReceipt::Pending
                        });
                        match pending.custody_clear_closed {
                            Some(true) => effects.extend(self.request_reattach(now)),
                            Some(false) => {}
                            None if close_pending => self.custody_clear_retry_token = Some(token),
                            None => effects.extend(self.request_reattach(now)),
                        }
                    } else {
                        self.set_last_error(Some("CLEARED".into()), None);
                    }
                } else {
                    self.set_last_error(Some("CLEARED".into()), None);
                    // BC-40（O3）：clear 前後拔除又插回的裝置在收斂後接回，插回通知不會再來一次。
                    if replugged {
                        self.owe_reopen(OwedReopen::Reattach);
                    } else {
                        self.cancel_owed(OwedReopen::Reattach);
                    }
                }
            }
            _ => {}
        }
        // shutdown 不改 RELEASED（Python `shutdown_drain` 只收尾作業，不改 session 狀態，`:1181-1239`）。
        if kind == StopKind::Clear && pending.custody_clear_token.is_some() {
            if !self.device_present || self.shutdown_requested {
                self.set_state(SessionState::Detached, now);
            }
        } else if !(kind == StopKind::Shutdown && self.state == SessionState::Released) {
            self.set_state(SessionState::Detached, now);
        }
        effects.extend(
            pending
                .waiters
                .into_iter()
                .map(|waiter| Effect::Reply(waiter, Ok(self.ok_session(now)))),
        );
        if self.shutdown_requested {
            self.shutdown_complete = true;
        }
        effects
    }

    /// retired drain 的排空回條（設計 §3.1.3 收斂規則、§3.1.6 D1／T-1；原 wp510 第十次整包審查 High P8-14fe592-1）。
    ///
    /// - `handle_closed:true`：移除該項目（D1 ii）。有停止待決（release、shutdown 等）時，awaits（開埠在途、落盤
    ///   中的 attach）、retired_drains、自身 IoWorker 三者都已收斂才完成停止（Python `_finish_attach_op` 確認關閉後才
    ///   完成 release，`origin/main:sw_core/session_manager.py:4320-4363`）。
    /// - `handle_closed:false`：項目轉失敗並永久保留，登記 by_id 為未確認關閉（D1 iii；Python 關閉失敗即回 False、
    ///   保留作業且不設 `done`，`:4322-4332`）。等待中的 release 依 T-1 不提前回覆、不改 drain 欄位，由首次期限
    ///   （`mark_drain_timeout`）回 DRAIN_STALLED（設計 §3.1.6 第二處；Python release 等 `done` 至期限，`:3188-3204`）；
    ///   其他停止（shutdown）不回覆、判為未排空；bind waiter 收到終態即回 SESSION_RECOVERING＋stalled。
    /// - 全部成功收斂後，bind waiter 重新走 bind（`resume_bind_waits`）。
    /// - 不配對的回條不動。
    fn retired_drain_receipt(&mut self, receipt: &WorkerStoppedReceipt, now: Mono) -> Vec<Effect> {
        let Some(index) = self.retired_drains.iter().position(|entry| {
            entry.custody_token.is_none()
                && entry.epoch == receipt.epoch
                && entry.stop_id == receipt.stop_id
        }) else {
            return Vec::new();
        };
        let warn = receipt.close_error.as_ref().map(|error| {
            format!(
                "WARNING session {} 退休 bridge 的 UART handle 關閉失敗：{error:?}",
                self.profile.com
            )
        });
        self.settle_retired(index, receipt.handle_closed, warn, now)
    }

    /// retired drain 項目（退休 bridge 或保管紀錄）的終態結算，見 `retired_drain_receipt`。`warn` 為關閉失敗時要發的
    /// 告警（保管紀錄的關閉者已自行告警者傳 `None`）。
    fn settle_retired(
        &mut self,
        index: usize,
        closed: bool,
        warn: Option<String>,
        now: Mono,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        if !closed {
            let entry = &mut self.retired_drains[index];
            if entry.receipt == RetiredReceipt::Failed {
                // 同一 epoch／token 重複的回條只結算一次（C6）。
                return effects;
            }
            entry.receipt = RetiredReceipt::Failed;
            self.deps.unconfirmed_closes.insert(&entry.by_id);
            // 單次在途：舊 handle 關閉未確認時不重開（Python by_id 留在 `_draining_by_ids`，attach worker finally 不再
            // 重試，`origin/main:sw_core/session_manager.py:4126-4145`），session 停在 ATTACHING。
            self.cancel_owed(OwedReopen::Direct);
            if let Some(warn) = warn {
                effects.push(Effect::Warn(warn));
            }
            effects.extend(self.fail_bind_waits(now));
            if self.retired_drains[index].by_id_claim && !self.retired_drains[index].safety_observed
            {
                // S2-PAR-wp510r 第 15 項：release 認領的紀錄或作業關閉失敗（D1 iii）：項目保留為失敗，等待中的 release 依
                // T-1 於首次期限回 DRAIN_STALLED；期限已過者結束停止待決（`abandon_failed_claim_release`）。
                self.abandon_failed_claim_release();
                return effects;
            }
            // T-1（設計 §3.1.6 第二處）：release 只標記關閉失敗並保留，不提前回覆、不改 drain 欄位；首次期限由
            // `mark_drain_timeout` 回 DRAIN_STALLED，期限已過之後的 release 立即回。其他停止（shutdown 等）保留
            // stalled、不回覆（shutdown 判為未排空）。
            effects.extend(self.pending_open_close_unconfirmed(now));
            return effects;
        }
        self.retired_drains.remove(index);
        self.publish_retired_drains();
        effects.extend(self.try_converge(now));
        effects
    }

    /// 收斂規則（設計 §3.1.3）：retired drain（含保管紀錄）、開埠在途、落盤中的 attach 都已收斂時，完成停止待決或重新走
    /// bind（單次在途的重開由 `converge` 結算，DR-8 b）。
    fn try_converge(&mut self, now: Mono) -> Vec<Effect> {
        let (_, mut effects) = self.await_observed_custody(now);
        if !self.retired_drains.is_empty() {
            return effects;
        }
        effects.extend(self.resume_bind_waits(now));
        if let Some(pending) = self.pending_open_stop.as_ref() {
            let settled = !pending.close_failed
                && self.open_real_path.is_none()
                && self.external_attach.is_none()
                && !matches!(&self.pending_commit, Some(PendingCommit::Attach { .. }))
                && !self.close_unconfirmed();
            if settled {
                let pending = self
                    .pending_open_stop
                    .take()
                    .expect("剛確認的 pending stop");
                effects.extend(self.finish_pending_open_stop(pending, now));
            }
            return effects;
        }
        // 單次在途（DR-8 b）的欠重開 `Direct` 由事件出口的 `converge` → `resume_direct` 統一結算（0.5.3 收斂：不在這裡另寫
        // 一份先清除再判斷的收尾）。
        effects
    }

    /// `ControlEvent::CustodyClaimed`（`ClaimForStop` 的立即回饋）：Closing／Cancelled 時登記等待該 token 的
    /// `CustodyTerminal`（與退休 bridge 同表，收斂規則與 T-1 共用），Failed 時直接登記失敗項目（D1 iii）。紀錄已不在
    /// 本 session 手上且沒有開埠在途時，清除 `external_attach`（不再有開埠會認領它）。
    fn custody_claimed(
        &mut self,
        token: u64,
        outcome: crate::mailbox::CustodyClaimOutcome,
        now: Mono,
    ) -> Vec<Effect> {
        use crate::mailbox::CustodyClaimOutcome;
        if self.external_attach != Some(token) {
            return Vec::new();
        }
        let receipt = match outcome {
            CustodyClaimOutcome::Closing | CustodyClaimOutcome::Cancelled => {
                Some(RetiredReceipt::Pending)
            }
            CustodyClaimOutcome::Failed => Some(RetiredReceipt::Failed),
            CustodyClaimOutcome::Gone => None,
        };
        if let Some(receipt) = receipt {
            if let Some(entry) = self
                .retired_drains
                .iter_mut()
                .find(|entry| entry.custody_token == Some(token))
            {
                entry.purpose = CustodyWaitPurpose::Close;
            } else {
                // 只沿用目前 release 停止的首次期限；已結束的 release 留下的期限不得記到之後才建立的等待上（審查
                // P8-7bb9935-3）。沒有 release 在等時留空，由之後的首次 release 決定（`ensure_release_wait_rt`）。
                let release_deadline_rt = self.current_release_deadline_rt();
                self.retired_drains.push(RetiredDrain {
                    epoch: 0,
                    stop_id: StopId(0),
                    by_id: self.profile.device_by_id.clone(),
                    receipt,
                    custody_token: Some(token),
                    release_deadline_rt,
                    by_id_claim: false,
                    safety_observed: false,
                    purpose: CustodyWaitPurpose::Close,
                });
                if receipt == RetiredReceipt::Failed {
                    self.deps
                        .unconfirmed_closes
                        .insert(&self.profile.device_by_id);
                }
                self.publish_retired_drains();
            }
        }
        if !self.custody_opening {
            self.external_attach = None;
            self.external_claimed = false;
            self.external_offer_pending = false;
        }
        let mut effects = Vec::new();
        effects.extend(self.arm_custody_poll(now));
        if receipt == Some(RetiredReceipt::Failed) {
            effects.extend(self.fail_bind_waits(now));
            effects.extend(self.pending_open_close_unconfirmed(now));
            return effects;
        }
        effects.extend(self.try_converge(now));
        effects
    }

    /// `ControlEvent::CustodyTerminal`：保管紀錄的關閉終態（關閉者已告警並登記未確認關閉）。只結算目前在等的那一筆。
    fn custody_terminal(
        &mut self,
        token: u64,
        closed: bool,
        _error: Option<String>,
        now: Mono,
    ) -> Vec<Effect> {
        if matches!(&self.custody_observation,
            Some(crate::custody::CustodyBarrier::Pending(rec)) if rec.token == token
        ) {
            // 通知只是提示；帳本仍未終態時不能以通知推定關閉成功。
            return self.arm_custody_poll(now);
        }
        let Some(index) = self
            .retired_drains
            .iter()
            .position(|entry| entry.custody_token == Some(token))
        else {
            if self.external_offer_pending && self.external_attach == Some(token) {
                // W6 worker 未交出 handle 就結束（開埠失敗、中止、關閉）：外部 attach 結束，不再等 offer。閉合失敗者紀錄已轉
                // CloseFailed 並登記未確認關閉（D1 iii），之後的開埠一律被擋。
                self.external_attach = None;
                self.external_claimed = false;
                self.external_offer_pending = false;
                return self.try_converge(now);
            }
            return Vec::new();
        };
        let invalid = self
            .pending_attach
            .as_ref()
            .and_then(|pending| pending.placeholder.as_ref())
            .filter(|ph| ph.token == token)
            .and_then(|ph| match ph.phase {
                PlaceholderPhase::ClosingInvalid { device } => Some(device),
                _ => None,
            });
        if let Some(pending) = &mut self.pending_open_stop {
            if pending.custody_clear_token == Some(token) {
                pending.custody_clear_closed = Some(closed);
            }
        }
        let mut effects = self.settle_retired(index, closed, None, now);
        if self.custody_clear_retry_token == Some(token) {
            self.custody_clear_retry_token = None;
            if closed
                && self.state == SessionState::Attaching
                && self.device_present
                && !self.shutdown_requested
            {
                effects.extend(self.request_reattach(now));
            }
        }
        if let Some(device) = invalid {
            // 佔位退休驗證失敗、handle 已關閉（或關閉未確認）：A 依 Python 判定回覆（`:3611-3631`）。
            let pending = self.pending_attach.take().expect("剛確認的佔位 attach");
            let echo = pending
                .selector
                .clone()
                .unwrap_or_else(|| self.profile.com.clone());
            let response = if device {
                self.device_not_present_reply(&echo)
            } else {
                self.session_recovering_reply(now)
            };
            effects.push(Effect::DiscardHandoffWorker { token });
            effects.extend(self.attach_reply(pending.reply, Ok(response), now));
        }
        effects
    }

    /// `SessionRequest::BeginExternalAttach`（設計 §3.1.4 W6 第 1 步）：條件同 `AcceptCustody`（只在會開埠的狀態、未凍結、
    /// 無停止與其他在途）。接受後記下 token、開始等 offer 並排 `CustodyPoll`；不改 state（Python `_preopen_auto_attach_port`
    /// 開埠成功前不公開 ATTACHING，`origin/main:sw_core/session_manager.py:4152-4247`）。
    fn begin_external_attach(
        &mut self,
        token: u64,
        by_id: String,
        real_path: String,
        reply: Reply,
        now: Mono,
    ) -> Vec<Effect> {
        if !self.can_accept_external(&by_id) {
            if self.open_removal.is_some()
                && self.removable_open_in_flight()
                && self.device_delivery_current(&by_id, &real_path, self.binding_generation)
            {
                // BC-40（O3）：舊的在途開埠還沒結算，不接受新的外部 attach；記下裝置已插回，結算後再接回。
                self.note_open_replugged(&real_path);
            } else if (self.state == SessionState::Detached
                || (self.reattach_pending && self.state == SessionState::Attaching))
                && !self.open_in_flight()
                && !self.retired_drains.is_empty()
                && self.device_delivery_current(&by_id, &real_path, self.binding_generation)
            {
                // 同上，但在途的開埠已結算、舊 handle 還沒確認關閉。clear／`recover --force` 收尾後等 manager 再解析
                // （ATTACHING＋reattach_pending）時同樣記下（V053-decd40e-2）：這次再解析已被拒絕，改由欠重開在舊 handle
                // 確認關閉後重新 attach；`reattach_pending` 交給欠重開，否則 `resume_after_removal` 會把它當成已被取代。
                self.device_present = true;
                self.known_real_path = Some(real_path.clone());
                self.reattach_pending = false;
                self.owe_reopen(OwedReopen::Reattach);
            }
            let mut result = self.ok_session(now);
            result.insert("ok", PyValue::Bool(false));
            return vec![Effect::Reply(reply, Ok(result))];
        }
        self.clear_rebound_markers();
        self.external_attach = Some(token);
        self.external_claimed = false;
        self.external_offer_pending = true;
        self.device_present = true;
        self.known_real_path = Some(real_path);
        self.custody_poll_armed = true;
        vec![
            Self::custody_poll_schedule(now),
            Effect::Reply(reply, Ok(self.ok_session(now))),
        ]
    }

    /// `CustodyPoll` 的下一次排程（設計 C4：只要 external_attach 正在等 offer 就每 500 ms 補收一次）。
    fn custody_poll_schedule(now: Mono) -> Effect {
        Effect::Schedule {
            at: now.saturating_add(CUSTODY_POLL_INTERVAL_NS),
            ev: TimerEvent::CustodyPoll,
        }
    }

    /// `TimerEvent::CustodyPoll`：仍在等 offer 時發 `PollCustody`（executor 查帳本，紀錄已是本 session 的 `Held` 就以立即
    /// 回饋補送 `CustodyOffer`，已有終態就補送 `CustodyTerminal`）並排下一次。Permanent 凍結下照常查詢（offer 只關閉）。
    ///
    /// 設計 C4：所有仍待終態的保管 token 都補收，不以 ClaimForStop／ClaimByIdForRelease 的來源區分（關閉者鎖外
    /// `try_send` 的 `CustodyTerminal` 送不進去時，終態留在帳本）。
    fn custody_poll(&mut self, now: Mono) -> Vec<Effect> {
        self.custody_poll_armed = false;
        let mut tokens: Vec<u64> = self
            .external_attach
            .filter(|_| self.external_offer_pending)
            .into_iter()
            .collect();
        tokens.extend(self.pending_custody_tokens());
        sw_proto::sort::stable_sort(&mut tokens);
        tokens.dedup();
        if tokens.is_empty() {
            return Vec::new();
        }
        self.custody_poll_armed = true;
        vec![
            Effect::PollCustody { tokens },
            Self::custody_poll_schedule(now),
        ]
    }

    /// 所有仍待配對關閉終態的保管 token；by_id_claim 只決定認領來源，不決定是否補收。
    fn pending_custody_tokens(&self) -> Vec<u64> {
        self.retired_drains
            .iter()
            .filter(|entry| entry.receipt == RetiredReceipt::Pending)
            .filter_map(|entry| entry.custody_token)
            .collect()
    }

    /// 有仍待終態的保管紀錄且尚未排程時，排一次 `CustodyPoll`。
    fn arm_custody_poll(&mut self, now: Mono) -> Vec<Effect> {
        if self.custody_poll_armed || self.pending_custody_tokens().is_empty() {
            return Vec::new();
        }
        self.custody_poll_armed = true;
        vec![Self::custody_poll_schedule(now)]
    }

    /// `ControlEvent::CustodyOffer`（設計 §3.1.4 W6 第 3 步）：W6 worker 已把 handle 存回本 session 的帳本紀錄。只在
    /// `external_attach` 正在等 offer、token 相符時處理（C6：其餘忽略）。有停止待決時不開埠（停止的 `ClaimForStop` 收尾）；
    /// Permanent 凍結下只關閉（`ClaimForStop(Freeze)`，不 adopt）；否則以 `ClaimCustody` 開埠（W3）。
    fn custody_offer(&mut self, token: u64, now: Mono) -> Vec<Effect> {
        if !self.external_offer_pending || self.external_attach != Some(token) {
            return Vec::new();
        }
        if self.stop.is_some() || self.pending_open_stop.is_some() || self.shutdown_requested {
            return Vec::new();
        }
        self.external_offer_pending = false;
        if self.open_removal.is_some() {
            // BC-40（O2）：等 offer 期間裝置已拔除：不開埠，只關閉紀錄；終態後由 `converge` 收斂。
            return self.claim_removed_custody();
        }
        if !matches!(
            self.handoff_freeze_state(),
            crate::admission::HandoffFreezeState::Open
        ) {
            if self.external_claimed {
                return Vec::new();
            }
            self.external_claimed = true;
            return vec![Effect::ClaimForStop {
                token,
                cancel: crate::custody::CustodyCancel::Freeze,
                release_deadline: None,
            }];
        }
        let real_path = self
            .known_real_path
            .clone()
            .unwrap_or_else(|| self.profile.device_by_id.clone());
        self.set_last_error(None, None);
        vec![self.custody_open_effect(token, &real_path, now)]
    }

    /// 目前佔位 W1 的狀態（token 與階段相符者）。
    fn placeholder_attach(&self, token: u64, phase: PlaceholderPhase) -> bool {
        self.pending_attach
            .as_ref()
            .and_then(|pending| pending.placeholder.as_ref())
            .is_some_and(|ph| ph.token == token && ph.phase == phase)
    }

    /// `device.attach` 的 DEVICE_STILL_HELD（一般與佔位 attach 共用；Python `attach_device`：預掃 holder `holder_unknown:false`，開埠 Held 時
    /// `holder_unknown` 為 pids 是否為空，`origin/main:sw_core/session_manager.py:3444-3453`、`:3510-3518`；鍵序
    /// ok／error_code／pids／holder_unknown／selector）。預掃只在 pids 非空時回覆，兩者皆等於 `pids.is_empty()`。
    fn still_held_reply(selector: &str, pids: Vec<u32>) -> PyDict {
        let holder_unknown = pids.is_empty();
        pydict! {
            "ok" => false,
            "error_code" => "DEVICE_STILL_HELD",
            "pids" => PyValue::List(pids.into_iter().map(|pid| py_int(pid as i128)).collect()),
            "holder_unknown" => holder_unknown,
            "selector" => selector.to_string()
        }
    }

    /// 停止或凍結作用於佔位 Raw 紀錄時的取消原因與首次 release 期限。
    fn placeholder_stop_claim(
        &mut self,
    ) -> (crate::custody::CustodyCancel, Option<std::time::Instant>) {
        let kind = self
            .pending_open_stop
            .as_ref()
            .map(|pending| pending.kind.clone())
            .or_else(|| self.stop.as_ref().map(|stop| stop.kind.clone()));
        match kind {
            Some(StopKind::Release) => (
                crate::custody::CustodyCancel::Release,
                self.ensure_release_wait_rt().map(|(_, deadline)| deadline),
            ),
            Some(StopKind::Shutdown) => (crate::custody::CustodyCancel::Shutdown, None),
            Some(StopKind::Bind) => (crate::custody::CustodyCancel::Bind, None),
            Some(StopKind::Removed | StopKind::Rebound) => {
                (crate::custody::CustodyCancel::Device, None)
            }
            Some(_) => (crate::custody::CustodyCancel::Release, None),
            None if self.shutdown_requested => (crate::custody::CustodyCancel::Shutdown, None),
            None => (crate::custody::CustodyCancel::Freeze, None),
        }
    }

    /// `ControlEvent::HandoffWorkerPrepared`（設計 §3.1.4 W1 第 2 步、D3）：worker 建立失敗回 RPC 錯誤（不開埠、不改狀態）；
    /// 成功才以預配的 token 發 `OpenPlaceholderRaw`。凍結期間不啟動新工作（T14），回 `handoff_frozen` 並丟棄 worker。
    fn handoff_worker_prepared(
        &mut self,
        token: u64,
        result: Result<(), String>,
        now: Mono,
    ) -> Vec<Effect> {
        let preparing = self
            .pending_attach
            .as_ref()
            .and_then(|pending| pending.placeholder.as_ref())
            .is_some_and(|ph| ph.phase == PlaceholderPhase::Preparing);
        if !preparing {
            return match result {
                Ok(()) => vec![Effect::DiscardHandoffWorker { token }],
                Err(_) => Vec::new(),
            };
        }
        let mut pending = self.pending_attach.take().expect("剛確認的佔位 attach");
        if let Err(message) = result {
            self.open_real_path = None;
            return vec![Effect::Reply(pending.reply, Err(PyErr { message }))];
        }
        if self.handoff_frozen() || self.shutdown_requested || self.drain_in_progress() {
            self.open_real_path = None;
            let response = if self.handoff_frozen() {
                Self::handoff_frozen_reply()
            } else {
                self.session_recovering_reply(now)
            };
            return vec![
                Effect::DiscardHandoffWorker { token },
                Effect::Reply(pending.reply, Ok(response)),
            ];
        }
        let mut ph = pending.placeholder.clone().expect("佔位 attach");
        ph.token = token;
        ph.phase = PlaceholderPhase::Opening;
        let precheck_holders = !ph.force;
        pending.placeholder = Some(ph);
        let dev = DevicePath(pending.real_path.clone());
        self.pending_attach = Some(pending);
        // 開埠工作以此 token 登記本 session 擁有的帳本紀錄（C7）；之後的停止以 `ClaimForStop{token}` 作用於它（C5）。
        self.external_attach = Some(token);
        self.external_claimed = false;
        vec![Effect::OpenPlaceholderRaw {
            token,
            dev,
            cfg: self.serial_config(),
            precheck_holders,
        }]
    }

    /// `ControlEvent::PlaceholderOpened`（設計 §3.1.4 W1 第 4 步）：開埠返回。
    ///
    /// - 有停止待決（release、shutdown）或凍結：handle 以 `ClaimForStop` 關閉、不退休；A 回 SESSION_RECOVERING（Python 判
    ///   「operation」，`origin/main:sw_core/session_manager.py:3577-3582`、`:3625-3631`），停止於關閉回條後收斂。
    /// - 沒有停止：發 `RetirePlaceholder`（OSError 且未取消亦然，B-7）。
    /// - 開埠失敗依 Python 映射回覆 A（Held → DEVICE_STILL_HELD、NotFound → DEVICE_NOT_PRESENT、裝置改指的取消 →
    ///   DEVICE_NOT_PRESENT、其餘 → SESSION_RECOVERING；`:3510-3526`、`:3555`、`:3561-3567`、`:3611-3631`）。
    /// - OSError 但帳本紀錄在開埠期間已被取消（`cancel` 為開埠工作在無 handle 收尾時讀到的紀錄取消，例如裝置改指）：不退休，
    ///   回 SESSION_RECOVERING（Python 在同一鎖區段讀 `op.cancelled`，`:3529-3531`、`:3561-3567`；審查 P8-a07fdfb-1）。
    fn placeholder_opened(
        &mut self,
        token: u64,
        result: Result<(), OpenFailure>,
        cancel: Option<crate::custody::CustodyCancel>,
        now: Mono,
    ) -> Vec<Effect> {
        if !self.placeholder_attach(token, PlaceholderPhase::Opening) {
            // C6：不是目前的佔位開埠（重複或遲到）：交出的 handle 只關閉。
            return match result {
                Ok(()) => vec![Effect::ClaimForStop {
                    token,
                    cancel: crate::custody::CustodyCancel::Release,
                    release_deadline: None,
                }],
                Err(_) => Vec::new(),
            };
        }
        self.open_real_path = None;
        let waiting = self
            .retired_drains
            .iter()
            .any(|entry| entry.custody_token == Some(token));
        if self.external_attach == Some(token) {
            self.external_attach = None;
            self.external_claimed = false;
        }
        let stopping =
            self.pending_open_stop.is_some() || self.stop.is_some() || self.shutdown_requested;
        let frozen = self.handoff_frozen();
        let mut pending = self.pending_attach.take().expect("剛確認的佔位 attach");
        let echo = pending
            .selector
            .clone()
            .unwrap_or_else(|| self.profile.com.clone());
        let mut effects = Vec::new();
        match result {
            Ok(()) if !stopping && !frozen => {
                if let Some(ph) = pending.placeholder.as_mut() {
                    ph.phase = PlaceholderPhase::Retiring;
                }
                let real_path = pending.real_path.clone();
                self.pending_attach = Some(pending);
                return vec![Effect::RetirePlaceholder {
                    token,
                    kind: RetireKind::Opened,
                    real_path,
                }];
            }
            Ok(()) => {
                if !waiting {
                    // 停止的 `ClaimForStop` 尚未作用於本紀錄（Permanent 凍結等）：由此關閉並登記等待（`custody_claimed`）。
                    let (cancel, release_deadline) = self.placeholder_stop_claim();
                    self.external_attach = Some(token);
                    self.external_claimed = true;
                    effects.push(Effect::ClaimForStop {
                        token,
                        cancel,
                        release_deadline,
                    });
                }
                effects.push(Effect::DiscardHandoffWorker { token });
                effects.push(Effect::Reply(
                    pending.reply,
                    Ok(self.session_recovering_reply(now)),
                ));
            }
            Err(failure) => {
                let failure = match failure {
                    OpenFailure::CloseUnconfirmed(inner) => *inner,
                    other => other,
                };
                let response = match failure {
                    OpenFailure::Held(holder) | OpenFailure::AccessDenied(holder) => {
                        Self::still_held_reply(&echo, holder.pids)
                    }
                    OpenFailure::NotFound => self.device_not_present_reply(&echo),
                    OpenFailure::Other(error) if !stopping && !frozen && cancel.is_none() => {
                        if let Some(ph) = pending.placeholder.as_mut() {
                            ph.phase = PlaceholderPhase::Retiring;
                            ph.os_error = Some(error.py_exc_name().to_string());
                        }
                        let real_path = pending.real_path.clone();
                        self.pending_attach = Some(pending);
                        return vec![Effect::RetirePlaceholder {
                            token,
                            kind: RetireKind::OsError,
                            real_path,
                        }];
                    }
                    OpenFailure::Cancelled
                        if cancel == Some(crate::custody::CustodyCancel::Device) =>
                    {
                        self.device_not_present_reply(&echo)
                    }
                    _ => self.session_recovering_reply(now),
                };
                effects.push(Effect::DiscardHandoffWorker { token });
                effects.push(Effect::Reply(pending.reply, Ok(response)));
            }
        }
        effects.extend(self.try_converge(now));
        effects
    }

    /// `ControlEvent::RetireResult`（設計 §3.1.4 W1 第 5 步 4）：退休成功或落盤失敗（不回滾）後進入 retired 終態並結束；
    /// 驗證失敗則不退休，帳本未到終態時等它的 `CustodyTerminal` 才回覆 A。
    fn retire_result(
        &mut self,
        token: u64,
        outcome: crate::mailbox::RetireOutcome,
        now: Mono,
    ) -> Vec<Effect> {
        if !self.placeholder_attach(token, PlaceholderPhase::Retiring) {
            return Vec::new();
        }
        let mut pending = self.pending_attach.take().expect("剛確認的佔位 attach");
        let ph = pending.placeholder.clone().expect("佔位 attach");
        match outcome {
            crate::mailbox::RetireOutcome::Retired => {
                let snapshot = self.placeholder_retire_snapshot(&ph, now);
                self.retired = true;
                self.shutdown_complete = true;
                vec![Effect::Reply(
                    pending.reply,
                    Ok(pydict! { "ok" => true, "session" => PyValue::Dict(snapshot) }),
                )]
            }
            crate::mailbox::RetireOutcome::PersistFailed(error) => {
                // Python `_save_state()` 例外穿出 RPC，記憶體中的退休不回滾（`origin/main:sw_core/session_manager.py:3633`）。
                self.retired = true;
                self.shutdown_complete = true;
                vec![Effect::Reply(pending.reply, Err(error))]
            }
            crate::mailbox::RetireOutcome::Invalid { device, closing } => {
                if closing {
                    // Python 先 `_finish_attach_op` 關閉再回覆（`:3611-3631`）：登記等待該 token 的關閉終態（release、shutdown
                    // 同樣等它，收斂規則共用 retired_drains）。
                    self.retired_drains.push(RetiredDrain {
                        epoch: 0,
                        stop_id: StopId(0),
                        by_id: self.profile.device_by_id.clone(),
                        receipt: RetiredReceipt::Pending,
                        custody_token: Some(token),
                        release_deadline_rt: self.current_release_deadline_rt(),
                        by_id_claim: false,
                        safety_observed: false,
                        purpose: CustodyWaitPurpose::Close,
                    });
                    self.publish_retired_drains();
                    if let Some(ph) = pending.placeholder.as_mut() {
                        ph.phase = PlaceholderPhase::ClosingInvalid { device };
                    }
                    self.pending_attach = Some(pending);
                    // 終態通知可能因 control lane 滿載遺失；與其他保管等待相同，以計時器補收。
                    return self.arm_custody_poll(now);
                }
                let echo = pending
                    .selector
                    .clone()
                    .unwrap_or_else(|| self.profile.com.clone());
                let response = if device {
                    self.device_not_present_reply(&echo)
                } else {
                    self.session_recovering_reply(now)
                };
                vec![
                    Effect::DiscardHandoffWorker { token },
                    Effect::Reply(pending.reply, Ok(response)),
                ]
            }
        }
    }

    /// 退休回覆的 session 快照（Python 在退休的同一鎖區段內先改 session 再 `to_public_dict()`，
    /// `origin/main:sw_core/session_manager.py:3592-3604`；OSError 路徑 `:3534-3546`）：開埠成功為 ATTACHING（state setter
    /// 寫入 `last_state_change_at`）、`last_error=None`；OSError 為 DETACHED、`ATTACH_FAILED:<class>`、`detached_at`；
    /// released_* 皆清空。
    fn placeholder_retire_snapshot(&self, ph: &PlaceholderAttach, now: Mono) -> PyDict {
        let mut public = self.public(now, &self.public_ctx());
        let at = self.wall_iso();
        let (state, last_error) = match &ph.os_error {
            None => ("ATTACHING", PyValue::Null),
            Some(class) => ("DETACHED", PyValue::from(format!("ATTACH_FAILED:{class}"))),
        };
        if public.get("state").and_then(PyValue::as_str) != Some(state) {
            public.insert("last_state_change_at", PyValue::from(at.clone()));
        }
        public.insert("state", PyValue::from(state));
        if public.get("last_error") != Some(&last_error) {
            public.insert("last_error_detail", PyValue::Null);
        }
        public.insert("last_error", last_error);
        if ph.os_error.is_some() {
            public.insert("detached_at", PyValue::from(at));
        }
        public.insert("released_by", PyValue::Null);
        public.insert("released_at", PyValue::Null);
        public.insert("released_reason", PyValue::Null);
        public
    }

    /// `AcceptCustody`／`BeginExternalAttach` 的共同接受條件（審查 P8-7bb9935-1）：只在會開埠的狀態接受——DETACHED，或
    /// clear 收尾後等 manager 再解析的 ATTACHING（與 manager W6／DETACHED-rebind 送出前的條件相同）。
    fn can_accept_external(&self, by_id: &str) -> bool {
        let awaiting = self.reattach_pending && self.state == SessionState::Attaching;
        by_id == self.profile.device_by_id
            && matches!(
                self.handoff_freeze_state(),
                crate::admission::HandoffFreezeState::Open
            )
            && (self.state == SessionState::Detached || awaiting)
            && !self.shutdown_requested
            && self.stop.is_none()
            && self.pending_open_stop.is_none()
            && self.generations.conn_epoch.is_none()
            && self.open_real_path.is_none()
            && self.pending_attach.is_none()
            && self.external_attach.is_none()
            && self.retired_drains.is_empty()
            && !matches!(&self.pending_commit, Some(PendingCommit::Attach { .. }))
            && !self.close_unconfirmed()
    }

    /// S2-PAR-wp510r R3（設計 §3.1.4 W2、C7）：出生即接管。manager 在建立 session 的同一臨界區把 PROBE 用過的 handle
    /// 存為本 session 擁有的帳本紀錄（`Held{Session}`），actor 出生即 ATTACHING 並以啟動效果 `ClaimCustody` 開埠，
    /// 不依賴 `DeviceAttached` 訊息（DR-1 a；Python `_attach_by_id_dynamic` 以同一 handle 建 bridge，作業留在
    /// `_active_attach_ops`，`origin/main:sw_core/session_manager.py:5644-5647`、`:4374-4384`）。
    pub fn init_external_attach(&mut self, token: u64, real_path: &str) {
        self.device_present = true;
        self.known_real_path = Some(real_path.to_string());
        self.external_attach = Some(token);
        self.external_claimed = false;
        self.set_last_error(None, None);
        let effect = self.custody_open_effect(token, real_path, 0);
        self.push_startup_effect(effect);
    }

    /// 以帳本紀錄 `token` 開埠（與 `device_attached` 的 OpenBridge 相同的開埠在途設定）。
    fn custody_open_effect(&mut self, token: u64, real_path: &str, now: Mono) -> Effect {
        self.reattach_pending = false;
        self.custody_opening = true;
        self.generations.fsm_gen = self.generations.fsm_gen.saturating_add(1);
        self.open_generation = self.generations.fsm_gen;
        self.open_real_path = Some(real_path.to_string());
        self.set_state(SessionState::Attaching, now);
        Effect::ClaimCustody {
            token,
            dev: DevicePath(real_path.to_string()),
            cfg: self.serial_config(),
            password_regex: self.password_regex.clone(),
            unlock_env: self.profile.template.console_unlock_env.clone(),
        }
    }

    /// `SessionRequest::AcceptCustody`（設計 C7：owner＝本 session 的紀錄只在 actor 已知 token 時存在）。
    fn accept_custody(
        &mut self,
        token: u64,
        by_id: String,
        real_path: String,
        open_now: bool,
        reply: Reply,
        now: Mono,
    ) -> Vec<Effect> {
        // 只在會開埠的狀態接受（審查 P8-7bb9935-1）：DETACHED，或 clear 收尾後等 manager 再解析的 ATTACHING（與 manager
        // W6／DETACHED-rebind 送出前的條件相同）。其他狀態（例如 bind 等待逾時的 RECOVERING）接受了也不會開埠，紀錄只會
        // 停在本 session 手上；拒絕後由 manager 收尾（`close_unoffered_custody`）。
        if !self.can_accept_external(&by_id) {
            let mut result = self.ok_session(now);
            result.insert("ok", PyValue::Bool(false));
            return vec![Effect::Reply(reply, Ok(result))];
        }
        self.clear_rebound_markers();
        self.external_attach = Some(token);
        self.external_claimed = false;
        self.device_present = true;
        self.known_real_path = Some(real_path.clone());
        let mut effects = vec![Effect::ClaimOffered { token }];
        if open_now {
            self.set_last_error(None, None);
            effects.push(self.custody_open_effect(token, &real_path, now));
        }
        effects.push(Effect::Reply(reply, Ok(self.ok_session(now))));
        effects
    }

    /// 目前 release 停止的身分與首次期限（SPEC-GAP 2）：首次期限只在首次 release 決定一次並記在被等待的對象上
    /// （retired drain／保管紀錄的 `release_deadline_rt`），之後的 release 沿用。
    fn ensure_release_wait_rt(&mut self) -> Option<(StopId, std::time::Instant)> {
        let id = self.current_release_stop_id()?;
        if let Some((current, deadline)) = self.release_wait_rt {
            if current == id {
                return Some((id, deadline));
            }
        }
        let deadline = self
            .retired_drains
            .iter()
            .filter_map(|entry| entry.release_deadline_rt)
            .min()
            .or_else(|| self.release_deadline_seed.take())
            .unwrap_or_else(|| {
                std::time::Instant::now()
                    + std::time::Duration::from_millis(crate::resources::DRAIN_TIMEOUT_MS)
            });
        for entry in &mut self.retired_drains {
            entry.release_deadline_rt.get_or_insert(deadline);
        }
        self.release_wait_rt = Some((id, deadline));
        Some((id, deadline))
    }

    /// 目前 release 停止（自身 bridge 排空或開埠在途的停止待決）的身分；沒有 release 在等時為 `None`。
    fn current_release_stop_id(&self) -> Option<StopId> {
        match (&self.stop, &self.pending_open_stop) {
            (Some(stop), _) if stop.kind == StopKind::Release => Some(stop.id),
            (None, Some(pending)) if pending.kind == StopKind::Release => Some(pending.id),
            _ => None,
        }
    }

    /// 目前 release 停止的首次期限：`release_wait_rt` 只在其身分仍是目前的 release 停止時有效（審查 P8-7bb9935-3）。
    fn current_release_deadline_rt(&self) -> Option<std::time::Instant> {
        let id = self.current_release_stop_id()?;
        self.release_wait_rt
            .filter(|(current, _)| *current == id)
            .map(|(_, deadline)| deadline)
    }

    /// `ReleaseWithAck` 受理後回報 `WaitAck::Release`（只在 release 仍在等待時；已回覆者 RPC 直接取得回覆）。
    fn send_release_ack(&mut self, ack: &crossbeam_channel::Sender<crate::mailbox::WaitAck>) {
        let waiting = match (&self.stop, &self.pending_open_stop) {
            (Some(stop), _) => stop.kind == StopKind::Release && !stop.stalled,
            (None, Some(pending)) => pending.kind == StopKind::Release && !pending.stalled,
            _ => false,
        };
        if !waiting {
            return;
        }
        if let Some((stop_id, deadline)) = self.ensure_release_wait_rt() {
            let _ = ack.try_send(crate::mailbox::WaitAck::Release { stop_id, deadline });
        }
    }

    /// 把未收斂義務發布到 fence（manager 的 shutdown 不經 actor mailbox 讀取，見
    /// `FenceState::retired_drains_pending`）。
    fn publish_retired_drains(&self) {
        let pending = !self.retired_drains.is_empty()
            || self.stop.is_some()
            || self.pending_open_stop.is_some();
        self.deps.fence.with(|f| f.retired_drains_pending = pending);
    }

    fn retire_opened_bridge(&mut self, opened: OpenedBridge) -> Vec<Effect> {
        self.custody_transfers.push(opened.epoch);
        self.next_stop_id = self.next_stop_id.saturating_add(1);
        let stop_id = StopId(self.next_stop_id);
        let epoch = opened.epoch;
        self.retired_stops.push_back(RetiredStop {
            epoch,
            id: stop_id,
            aborted_op: None,
        });
        while self.retired_stops.len() > 32 {
            self.retired_stops.pop_front();
        }
        // 開埠已到終態，但 handle 仍由該 worker 持有到排空回條：登記 retired drain，供 release、shutdown、bind、attach
        // 等待（S1～S4 所有退休來源都經此處；Python 被取消的作業確認關閉前留在 `_active_attach_ops`，`:4320-4363`）。
        self.retired_drains.push(RetiredDrain {
            epoch,
            stop_id,
            by_id: self.profile.device_by_id.clone(),
            receipt: RetiredReceipt::Pending,
            custody_token: None,
            release_deadline_rt: None,
            by_id_claim: false,
            safety_observed: false,
            purpose: CustodyWaitPurpose::Close,
        });
        self.publish_retired_drains();
        let mut fx = vec![
            Effect::AdoptBridge {
                epoch,
                worker: opened.worker,
                real_path: opened.real_path,
            },
            Effect::BeginDrain { stop_id, epoch },
        ];
        if let Some(pty) = opened.sentinel {
            fx.push(Effect::ConsoleDiscard { token: pty.token });
        }
        fx
    }

    fn attach_open_failed(
        &mut self,
        pending: PendingAttach,
        failure: OpenFailure,
        failure_error: String,
        now: Mono,
    ) -> Vec<Effect> {
        match failure {
            OpenFailure::Held(holder) | OpenFailure::AccessDenied(holder) => {
                self.set_state(pending.previous_state, now);
                let response = Self::still_held_reply(&self.profile.com, holder.pids);
                vec![Effect::Reply(pending.reply, Ok(response))]
            }
            OpenFailure::NotFound => {
                self.set_state(pending.previous_state, now);
                // Python `attach_device` 的實際 open NotFound 分支不附 `session`，鍵序為
                // ok → error_code → selector → device_by_id（`origin/main:sw_core/session_manager.py:3520-3527`）。
                let response = pydict! {
                    "ok" => false,
                    "error_code" => "DEVICE_NOT_PRESENT",
                    "selector" => self.profile.com.clone(),
                    "device_by_id" => pending.by_id,
                };
                vec![Effect::Reply(pending.reply, Ok(response))]
            }
            OpenFailure::Other(_)
            | OpenFailure::CloseUnconfirmed(_)
            | OpenFailure::CloseBlocked
            | OpenFailure::Cancelled => {
                self.open_real_path = None;
                self.attached_real_path = None;
                self.set_last_error(Some(failure_error), None);
                self.set_state(SessionState::Detached, now);
                // Python `attach_device` 先在記憶體設 DETACHED 並清除 released provenance，再呼叫 `_save_state()`；落盤失敗
                // 拋出時不回滾（`origin/main:sw_core/session_manager.py:3528-3560`）。不得留到落盤回條才清：其間 session 可能
                // 已由別的事件接手（插回後重開、新的 release），那時清除會漏清或清掉別人的值。
                self.clear_release_record();
                let id = self.next_commit();
                // 前一次失敗的落盤可能還在等（其間又有 attach 開埠失敗）：各自排隊，各自回覆（Q2）。
                self.attach_failed_commit.push(PendingAttachFailed {
                    id,
                    reply: pending.reply,
                });
                vec![Effect::Persist {
                    commit_id: id,
                    delta: StateDelta::Unreleased {
                        sid: self.sid.clone(),
                    },
                }]
            }
        }
    }

    fn adopt_opened_bridge(&mut self, opened: OpenedBridge, now: Mono) -> Vec<Effect> {
        self.custody_transfers.push(opened.epoch);
        let OpenedBridge {
            epoch,
            worker,
            real_path,
            sentinel,
            console_endpoint,
            rx,
        } = opened;
        // `uart_io.py` `start()`：listener 與 bridge 同時建立（端點同一事件可見）。
        self.human.console_endpoint = console_endpoint;
        self.generations.conn_epoch = Some(epoch);
        // 新 bridge 的 RX 視窗（Python 每次 attach 新建 `UARTBridge`；審查 F51）。哨兵 primary 於下方
        // `register_sentinel` 登記進 human.consoles（P6 Task 9 步驟 5），console 數與 vtty 由 `public_ctx` 計算。
        // agent log 的 reader 端寫入者跟著現行 bridge（detach 時已停止 capture，此處只是防禦性搬移）。
        self.deps.rx.set_capture(None);
        if self.log_capture.is_some() {
            rx.set_capture(Some(self.capture_observer.clone()));
        }
        self.deps.rx = rx;
        self.attached_real_path = Some(real_path.clone());
        self.known_real_path = Some(real_path.clone());
        if self.is_passthrough() {
            // `reset_passthrough_boot_gate`（`session_manager.py:644-654`）：清前一 profile 留下的 quiet／READY gate。
            self.quiet = QuietState::default();
        }
        let quiet_active = self.quiet.quiet_active(now);
        let blocks_probe = boot_quiet_blocks_probe(&self.quiet, &self.profile, now);
        let reconfirm_pending = self.quiet.pending;
        let passthrough = self.is_passthrough();
        self.deps.fence.with(|f| {
            f.active_epoch = Some(epoch);
            f.fsm_gen = self.generations.fsm_gen;
            f.owner_gen = self.generations.owner_gen;
            f.frozen = false;
            // Python `_push_tx_gate`：新 bridge 帶回 session 的 quiet 與 reconfirm 狀態（審查 F63）。
            f.quiet_active = quiet_active;
            f.probe_quiet_exempt = quiet_active && !blocks_probe;
            f.reconfirm_pending = reconfirm_pending;
            // WP5-3 第 4 項：每次 adopt 明確覆寫 bridge 的 passthrough 屬性（Python `_push_tx_gate` 以
            // `agent_gate_active()` 發布 `_gate_quiet`，passthrough 固定 False）；profile 只在無 bridge 時可換。
            f.bridge_passthrough = passthrough;
        });
        let mut effects = vec![Effect::AdoptBridge {
            epoch,
            worker,
            real_path,
        }];
        // issue 329（BC-39 L4、L6）：release 保留的 console 依最新判定沿用或關閉，並請 hub 送輸入屏障。
        let release_reclaim = self.released_input_gate == ReleasedInputGate::Released;
        effects.extend(self.reclaim_released_consoles(now));
        // uart_io.py `start()`：沒有保留 console 時以 internal 哨兵為 primary；與 bridge adopt 同一事件登記，
        // 之後任何 ATTACHED／READY 發布與 console_attach 都看得到它（Python 同一把鎖內完成）。release 收回時保留者
        // 沒有哨兵也照常登記（審查 V053-fbf0baa-1），READY 的 session 恆有 internal 哨兵。
        if let Some(pty) = sentinel {
            effects.extend(self.register_sentinel(pty, release_reclaim, now));
        }
        if quiet_active {
            // 跨 detach 保留的 quiet：為新 epoch 排到期計時器，到期解除 fence（Python 時間式 gate；審查 92e0223_76de0cf bea2d8e-1）。
            effects.push(Effect::Schedule {
                at: self.quiet.boot_quiet_until,
                ev: TimerEvent::BootQuietExpired {
                    epoch,
                    fsm_gen: self.generations.fsm_gen,
                },
            });
        }

        if self.is_passthrough() || !self.profile.template.command_capable() {
            // issue 326（BC-37 U4）：動態偵測停在 bootloader 時，fallback 的 passthrough 記下 BOOTLOADER_STUCK；其餘 U8 不變。
            match self.detect_bootloader.take() {
                Some(matched) => self.set_last_error(
                    Some(crate::login_fsm::BOOTLOADER_STUCK.into()),
                    Some(format!("matched_prompt={matched}")),
                ),
                None => self.set_last_error(None, None),
            }
            self.adopt_bridge(now);
            self.set_state(SessionState::Attached, now);
            return effects;
        }
        if self.handoff_freeze_state() == crate::admission::HandoffFreezeState::Permanent {
            // bridge open 是凍結前已受理工作的完成；接上 worker 並回到 ATTACHED，但不啟動新的 login/readiness TX。
            self.set_last_error(None, None);
            self.adopt_bridge(now);
            self.set_state(SessionState::Attached, now);
            return effects;
        }
        let quiet_blocks = boot_quiet_blocks_probe(&self.quiet, &self.profile, now);
        let (plan, synthesized) = self.choose_plan(quiet_blocks, self.pending_auto_login);
        match plan {
            LoginPlan::None => {
                if let Some(error) = synthesized {
                    // boot quiet（#130）：掛上 bridge 純收 RX，不送 probe。
                    self.set_last_error(Some(error.to_string()), None);
                    self.adopt_bridge(now);
                    self.set_state(SessionState::Attached, now);
                    return effects;
                }
                // 防禦（P7 Task 3 退役 Slice 2.1 能力閘後不應到達：None 只來自 passthrough／非 command-capable／quiet，
                // 前兩者已於上方提早返回）：停 ATTACHED、不自動送 TX。
                self.set_last_error(None, None);
                self.adopt_bridge(now);
                self.set_state(SessionState::Attached, now);
                effects
            }
            LoginPlan::CredentialsUnresolved { reason, env_file } => {
                self.set_last_error(Some("CREDENTIALS_UNRESOLVED".into()), None);
                self.adopt_bridge(now);
                self.set_state(SessionState::Attached, now);
                effects.extend(self.credentials_warning(reason, &env_file));
                effects
            }
            plan => {
                self.login_rx_before = Some(self.deps.rx.total_bytes());
                self.begin_login_probe_guard(epoch, self.generations.fsm_gen);
                self.login_run = Some(LoginRun {
                    epoch,
                    kind: LoginRunKind::Attach,
                    fsm_gen: self.generations.fsm_gen,
                    waiters: Vec::new(),
                });
                effects.push(Effect::StartLogin {
                    epoch,
                    fsm_gen: self.generations.fsm_gen,
                    plan,
                });
                effects
            }
        }
    }

    /// 重新解析帳密並選擇登入計畫（attach／既有 bridge 再探共用）。
    ///
    /// 帳密只在 Python 會呼叫 `resolve_session_auth` 處解析（`session_manager.py:4717-4742`、`:4465-4466`）：
    /// boot quiet 或 `require_login` 為假時不解析，不讀 env_file、不寫 `env_file 不存在` WARNING。
    /// `pending_auto_login`：attach 傳 session 旗標；既有 bridge 再探傳 `false`（Python 只看 `login_regex or console_unlock_env`）。
    fn choose_plan(
        &self,
        quiet_blocks: bool,
        pending_auto_login: bool,
    ) -> (LoginPlan, Option<&'static str>) {
        let t = &self.profile.template;
        let require_login = t.platform != "passthrough"
            && (pending_auto_login
                || !t.login_regex.is_empty()
                || t.console_unlock_env
                    .as_deref()
                    .is_some_and(|v| !v.is_empty()));
        let auth = if quiet_blocks || !require_login {
            (
                crate::session_auth::SessionAuth::default(),
                crate::session_auth::AuthResolution {
                    reason: "not_configured",
                    env_file_path: None,
                },
            )
        } else {
            resolve_session_auth(
                &self.profile,
                self.deps.env.as_ref(),
                self.deps.read_env_file.as_ref(),
            )
        };
        choose_login_plan(&self.profile, pending_auto_login, auth, quiet_blocks)
    }

    /// `_emit_credentials_unresolved_warning`：`credentials_warned` 去重；WAL META＋daemon stderr。
    fn credentials_warning(&mut self, reason: &'static str, env_file: &str) -> Vec<Effect> {
        if self.credentials_warned {
            return Vec::new();
        }
        self.credentials_warned = true;
        let env_file_display = if env_file.is_empty() { "-" } else { env_file };
        let mut meta = PyDict::new();
        meta.insert("event", PyValue::from("credentials_unresolved"));
        meta.insert("reason", PyValue::from(reason));
        meta.insert("env_file", PyValue::from(env_file));
        vec![
            Effect::WalMeta { cmd_id: None, meta },
            Effect::Warn(format!(
                "session {} 帳密解析未完成（reason={reason}, env_file={env_file_display}）：不對 login prompt 送空帳密，標記 CREDENTIALS_UNRESOLVED 終態，請補齊帳密後手動 attach/recover",
                self.profile.com
            )),
        ]
    }

    /// `_refine_probe_failure`（#150 單一 choke point）：probe 真的送出且失敗時，依 run 期間 RX 計數差、session 最後
    /// RX 時刻精煉失敗碼——翻轉為 `TRANSPORT_STALL` 時 detail 帶 host 層復原提示，並做一次性 stderr WARNING＋WAL META
    /// `transport_stall_suspected`（`transport_stall_warned` 去重、RX 恢復重臂）；未翻轉時 login FSM 失敗碼帶 rx tail
    /// detail（#174）。quiet／新世代撤銷的拒絕走 `Aborted`，不經此（Python `probe_refused` 排除）。
    fn refine_login_failure(
        &mut self,
        error: String,
        now: Mono,
        effects: &mut Vec<Effect>,
        probe_failed_after_tx: bool,
    ) -> (String, Option<String>) {
        let rx_before = self.login_rx_before.take();
        let real_path = self
            .attached_real_path
            .clone()
            .or_else(|| self.open_real_path.clone())
            .or_else(|| self.known_real_path.clone());
        let refined = crate::transport_stall::refine_probe_failure_with_evidence(
            error,
            rx_before,
            Some(self.deps.rx.total_bytes()),
            (self.last_rx_mono != 0).then_some(self.last_rx_mono),
            now,
            real_path.as_deref(),
            &*self.usb,
            self.transport_stall_warned,
            &self.deps.rx.tail(4096), // Python `bridge.rx_tail()` 預設 4096（同 login_fsm `RX_TAIL_CHARS`）
            &self.profile.com,
            probe_failed_after_tx,
        );
        if let Some(warning) = refined.stall_warning {
            self.transport_stall_warned = true;
            effects.push(Effect::SessionEvent("transport_stall"));
            effects.push(Effect::Warn(warning.log_line));
            effects.push(Effect::WalMeta {
                cmd_id: None,
                meta: warning.wal_meta,
            });
        }
        (refined.err, refined.detail)
    }

    /// 只供測試（test-fakes）：替換 transport stall 提示用的 `UsbTopology`。
    #[cfg(feature = "test-fakes")]
    pub fn set_usb_topology(&mut self, usb: Arc<dyn sw_pal::traits::UsbTopology>) {
        self.usb = usb;
    }

    fn adopt_bridge(&mut self, now: Mono) {
        self.generations.bridge_generation = self.generations.bridge_generation.saturating_add(1);
        self.last_probe_at = Some(self.wall_iso());
        if self.is_passthrough() {
            self.quiet_since = Some(now);
        }
    }

    /// BC-20：限制同一 bridge 上的人類 TX，憑證綁定登入 run、epoch 與 FSM 世代。
    fn begin_login_probe_guard(&self, epoch: u64, fsm_gen: u64) {
        self.deps
            .fence
            .with(|f| f.login_probe_guard = Some((epoch, fsm_gen)));
    }

    /// 僅由相同 run 收回保護；舊完成事件不得解除較新的 run。
    fn finish_login_probe_guard(&mut self, epoch: u64, fsm_gen: u64, now: Mono) -> Vec<Effect> {
        let released = self.deps.fence.with(|f| {
            if f.login_probe_guard == Some((epoch, fsm_gen)) {
                f.login_probe_guard = None;
                true
            } else {
                false
            }
        });
        if released {
            self.route_login_probe_deferred(now)
        } else {
            Vec::new()
        }
    }

    /// C1（BC-47）：登入 run 已結束但結果不套用時，取走 run 並以現況回覆所有等待者（rulings v053 Q2：每個已受理的
    /// RPC 恰好回覆一次；`login_run` 只在真的有登入工作時存在）。自動重探的在途旗標一併放下。
    fn take_login_run_replying(&mut self, now: Mono) -> Vec<Effect> {
        let Some(run) = self.login_run.take() else {
            return Vec::new();
        };
        if run.kind == LoginRunKind::AutoReprobe {
            self.reprobe.inflight = false;
        }
        let mut effects = Vec::new();
        for (waiter, kind) in run.waiters {
            effects.extend(self.reprobe_reply(waiter, kind, now));
        }
        effects
    }

    fn login_finished(
        &mut self,
        epoch: u64,
        fsm_gen: u64,
        result: crate::login_fsm::LoginOutcome,
        now: Mono,
    ) -> Vec<Effect> {
        // 任何種類分派與例外處理之前，統一核對事件 `(epoch, fsm_gen)` 與現行 run 完全相符：SC-30 取消後
        // 新 run 可能已以新世代起跑，舊 run 的完成事件須丟棄（審查 27b5bf4_030d294 P7-030d294-1）。
        if !self
            .login_run
            .as_ref()
            .is_some_and(|run| run.epoch == epoch && run.fsm_gen == fsm_gen)
        {
            return Vec::new();
        }
        if self.handoff_freeze_state() == crate::admission::HandoffFreezeState::Permanent {
            return self.discard_handoff_login_run(now);
        }
        if self
            .login_run
            .as_ref()
            .is_some_and(|run| run.epoch == epoch && run.kind == LoginRunKind::AutoReprobe)
        {
            return self.auto_reprobe_finished(epoch, fsm_gen, result, now);
        }
        if self
            .login_run
            .as_ref()
            .is_some_and(|run| run.epoch == epoch && run.kind == LoginRunKind::RebootRecovery)
        {
            return self.reboot_login_finished(epoch, fsm_gen, result, now);
        }
        let reprobe = self
            .login_run
            .as_ref()
            .is_some_and(|run| run.epoch == epoch && run.kind == LoginRunKind::Reprobe);
        if self.generations.conn_epoch != Some(epoch) {
            // C1（BC-47）：run 已確認屬於本事件，結果不套用也要取走 run、回覆等待者。停止流程通常已先取走，這裡是防禦；
            // 舊連線的 probe 保護已隨停止重設，不經 `finish_login_probe_guard`。
            return self.take_login_run_replying(now);
        }
        if reprobe && self.state == SessionState::Attached {
            if let Some((_, message)) = login_exception(&result) {
                // `_probe_existing_bridge` 的例外穿出 manager：session 不變，attach／recover 的 RPC 回 framing EXCEPTION
                // （message＝`str(exc)`，審查 F16）。
                // 只有發起 probe 的第一個呼叫收到例外；併發的後續 attach／recover 在 Python 取得 probe 鎖後自行重新 probe
                // （審查 92e0223_76de0cf bea2d8e-2）：以新世代重派。
                let mut waiters = self
                    .login_run
                    .take()
                    .map(|run| run.waiters)
                    .unwrap_or_default()
                    .into_iter();
                let mut effects: Vec<Effect> = waiters
                    .next()
                    .map(|(reply, _)| Effect::Reply(reply, Err(PyErr::value_error(message))))
                    .into_iter()
                    .collect();
                for (reply, kind) in waiters {
                    effects.extend(self.reprobe_existing_bridge(reply, kind, now));
                }
                effects.extend(self.finish_login_probe_guard(epoch, fsm_gen, now));
                return effects;
            }
        }
        // legacy_login_outcome 會把取消／拒絕合成 PROMPT_UNAVAILABLE；先保存原 outcome，避免把未送出的
        // probe 誤述成 host 已寫入但 DUT 無回傳。此旗標只控制 never-RX detail。
        let probe_failed_after_tx = matches!(
            &result,
            crate::login_fsm::LoginOutcome::NotReady(_) | crate::login_fsm::LoginOutcome::Failed(_)
        );
        let result = legacy_login_outcome(result);
        if reprobe {
            // 既有 bridge 再探（attach_session ATTACHED 分支）：結果一律回填，quiet 撤銷造成的拒絕亦然（Python 同步 probe）。
            if self.state != SessionState::Attached {
                // C1（BC-47，FR-core-1）：session 已不是 ATTACHED（例如期間轉 FLASHING）時結果不套用，但 run 已結束：取走
                // run、以現況回覆所有等待者，`login_run` 不得殘留。
                let mut effects = self.take_login_run_replying(now);
                effects.extend(self.finish_login_probe_guard(epoch, fsm_gen, now));
                return effects;
            }
        } else if self.state != SessionState::Attaching {
            // 事件身分已於入口核對，AutoReprobe／RebootRecovery 已返回，非 reprobe 的 run 必為 Attach。
            // quiet arm 推進的 core `fsm_gen` 不使現行 run 失效（審查 F15）。
            // C1（BC-47）：函式開頭已確認事件屬於現行 run；session 已離開 ATTACHING（例如 bind 的 attach 作業逾時寫成
            // RECOVERING，#26）時結果不套用，run 仍要取走。
            let mut effects = self.take_login_run_replying(now);
            effects.extend(self.finish_login_probe_guard(epoch, fsm_gen, now));
            return effects;
        }
        let run = self.login_run.take();
        let waiters = run.map(|run| run.waiters).unwrap_or_default();
        let mut effects = Vec::new();
        // issue 326（BC-37 U7 改版 L2／L5）：鎖定中的手動確認沒有到 READY 時，`last_error` 維持 BOOTLOADER_STUCK、鎖定不變。
        let locked_reprobe = reprobe && self.bootloader_locked();
        match result {
            // 審查 F16：非 quiet／非 stale_login_gen 的 TX 失敗＝Python 例外上拋。
            crate::login_fsm::LoginOutcome::Raised { exc, .. } => {
                // reprobe 的例外已在正規化前回覆首位等待者並重派，其餘 reprobe 在非 ATTACHED 時也已返回。
                // `_attach_by_id` 外層 except：關 bridge、DETACHED、`ATTACH_FAILED:<ExcType>`。
                self.set_last_error(Some(format!("ATTACH_FAILED:{exc}")), None);
                effects.extend(self.begin_stop(StopKind::LoginFailed, None, now).0);
            }
            crate::login_fsm::LoginOutcome::Ready => {
                if !reprobe {
                    self.adopt_bridge(now);
                }
                self.last_probe_at = Some(self.wall_iso());
                self.set_last_error(None, None);
                self.set_state(SessionState::Ready, now);
                self.last_ready_at = Some(self.wall_iso());
                self.recovering = false;
                if reprobe {
                    self.pending_auto_login = false;
                }
                // `_reset_reprobe_progress_locked`（READY 轉移點）。
                self.reset_reprobe_progress();
                self.confirm_ready();
                effects.push(Effect::Notify(ManagerNote::SessionReady {
                    sid: self.sid.clone(),
                    via_attach: !reprobe,
                }));
            }
            crate::login_fsm::LoginOutcome::CredentialsUnresolved { reason, env_file } => {
                if !reprobe {
                    self.adopt_bridge(now);
                } else {
                    self.pending_auto_login = false;
                }
                self.set_last_error(Some("CREDENTIALS_UNRESOLVED".into()), None);
                self.set_state(SessionState::Attached, now);
                effects.extend(self.credentials_warning(reason, &env_file));
            }
            crate::login_fsm::LoginOutcome::NotReady(error) => {
                if !reprobe {
                    self.adopt_bridge(now);
                }
                self.last_probe_at = Some(self.wall_iso());
                let (error, detail) = self.refine_login_failure(error, now, &mut effects, probe_failed_after_tx);
                let stuck = error == crate::login_fsm::BOOTLOADER_STUCK;
                self.set_last_error(Some(error), detail);
                if reprobe {
                    self.pending_auto_login = false;
                }
                self.set_state(SessionState::Attached, now);
                if stuck {
                    self.converge_bootloader_stuck(now);
                }
            }
            crate::login_fsm::LoginOutcome::Failed(error) => {
                let (error, detail) =
                    self.refine_login_failure(error, now, &mut effects, probe_failed_after_tx);
                let retain_bridge = !reprobe
                    && crate::login_fsm::retains_bridge_after_attach_failure(&error);
                let stuck = error == crate::login_fsm::BOOTLOADER_STUCK;
                self.set_last_error(Some(error), detail);
                if reprobe {
                    self.pending_auto_login = false;
                    // `_probe_existing_bridge`：ensure_ready 失敗仍停 ATTACHED（不 drain）。
                    self.last_probe_at = Some(self.wall_iso());
                    self.set_state(SessionState::Attached, now);
                    if stuck {
                        self.converge_bootloader_stuck(now);
                    }
                } else if retain_bridge {
                    // BC-20：只保留核准的 readiness 終態；有效初次 attach run 已核對 epoch，沿用同一 bridge。
                    self.adopt_bridge(now);
                    self.set_state(SessionState::Attached, now);
                    if stuck {
                        self.converge_bootloader_stuck(now);
                    }
                } else {
                    // `_attach_by_id`：ensure_ready 失敗 → 關 bridge、DETACHED（05 T5）。
                    effects.extend(self.begin_stop(StopKind::LoginFailed, None, now).0);
                }
            }
            // 已由 `legacy_login_outcome` 收斂，不會到達（P7 Task 7 以收斂表取代）。
            crate::login_fsm::LoginOutcome::Aborted(_) => {}
        }
        if locked_reprobe
            && self.state == SessionState::Attached
            && self.last_error.as_deref() != Some(crate::login_fsm::BOOTLOADER_STUCK)
        {
            self.converge_bootloader_stuck(now);
        }
        for (waiter, kind) in waiters {
            effects.extend(self.reprobe_reply(waiter, kind, now));
        }
        effects.extend(self.finish_login_probe_guard(epoch, fsm_gen, now));
        effects
    }

    /// `_attach_state_result`（#94）：command-capable 卡在非 READY／ATTACHING 時回 ok:false＋狀態專用碼。
    fn attach_state_result(&self, now: Mono) -> PyDict {
        let session = PyValue::Dict(self.public(now, &self.public_ctx()));
        if self.profile.template.command_capable()
            && !matches!(self.state, SessionState::Ready | SessionState::Attaching)
        {
            return match self.state {
                SessionState::Flashing => pydict! {
                    "ok" => false,
                    "error_code" => "FLASHING_BUSY",
                    "session" => session
                },
                SessionState::Recovering => pydict! {
                    "ok" => false,
                    "error_code" => "SESSION_RECOVERING",
                    "session" => session
                },
                _ => pydict! {
                    "ok" => false,
                    "error_code" => "SESSION_NOT_READY",
                    "last_error" => option_string(self.last_error.as_deref()),
                    "last_error_detail" => option_string(self.last_error_detail.as_deref()),
                    "session" => session
                },
            };
        }
        pydict! { "ok" => true, "session" => session }
    }

    /// `attach_session` 的 ATTACHED 分支：`_probe_existing_bridge`（quiet 單點 gate、重新解析帳密、同步 probe）。
    fn reprobe_existing_bridge(
        &mut self,
        reply: Reply,
        kind: ReprobeWaiter,
        now: Mono,
    ) -> Vec<Effect> {
        let Some(epoch) = self.generations.conn_epoch else {
            return self.reprobe_reply(reply, kind, now);
        };
        if let Some(run) = self.login_run.as_mut() {
            if run.kind == LoginRunKind::Reprobe && run.epoch == epoch {
                run.waiters.push((reply, kind));
                return Vec::new();
            }
            // 自動重探進行中：Python 手動 attach／recover 會等 auto worker 釋放 probe 鎖後再自行 probe——
            // 先掛在 auto run 上，auto 收斂後再以新世代重跑（`auto_reprobe_finished`）。
            if run.kind == LoginRunKind::AutoReprobe && run.epoch == epoch {
                run.waiters.push((reply, kind));
                return Vec::new();
            }
        }
        if self.is_passthrough() || !self.profile.template.command_capable() {
            return self.reprobe_reply(reply, kind, now);
        }
        let locked = self.bootloader_locked();
        if locked && !self.prompt_like_tail() {
            // issue 326（BC-37 U7 改版 L5）：鎖定中而尾行不像 prompt（打到一半的命令、命令輸出、bootloader prompt）→
            // 回 BOOTLOADER_STUCK、零 TX，不開新登入世代。recover 受理時已清掉重探進度，回到同一出口（耗盡、鎖定不變）。
            self.converge_bootloader_stuck(now);
            return self.reprobe_reply(reply, kind, now);
        }
        // `_probe_existing_bridge`（`session_manager.py:4746`）：quiet 或非同步 reboot 的證據等待（G8，#243）有效時
        // 走同一零 TX 返回；不開新登入世代、不排 backoff、不加 attempts。
        if existing_bridge_probe_blocked(&self.quiet, &self.profile, now) {
            // #130 Finding 2／#162：不送 probe TX；READY 不以合成碼覆寫 last_error。鎖定中維持 BOOTLOADER_STUCK（L2）。
            if self.state != SessionState::Ready && !locked {
                self.set_last_error(Some("PROMPT_UNAVAILABLE".into()), None);
            }
            return self.reprobe_reply(reply, kind, now);
        }
        if self.foreground.is_some()
            || self.human.lane.in_flight().is_some()
            || !self.human.lane.backlog_is_empty()
            || self.human.replay_hold.as_ref().is_some_and(|hold| !hold.revoked)
        {
            // 不以 LoginProbe 與尚未結算的人類寫入／回放競爭。
            return self.reprobe_reply(reply, kind, now);
        }
        // 只有實際開始人工 probe 才算有效介入；quiet／boot-evidence 擋下時保留原重探預算。
        self.reset_reprobe_progress();
        // `_begin_login_run_locked`：新登入世代，舊 run 的 TX 由 fence FsmMismatch 撤銷。
        self.begin_login_generation(now);
        let (plan, _) = self.choose_plan(false, false);
        match plan {
            LoginPlan::CredentialsUnresolved { reason, env_file } => {
                let mut effects = self.credentials_warning(reason, &env_file);
                self.set_last_error(Some("CREDENTIALS_UNRESOLVED".into()), None);
                self.pending_auto_login = false;
                self.set_state(SessionState::Attached, now);
                effects.extend(self.reprobe_reply(reply, kind, now));
                effects
            }
            LoginPlan::None => {
                // 防禦（能力閘已退役，quiet 已於上方處理）：不自動送 TX，誠實回報現況。
                self.reprobe_reply(reply, kind, now)
            }
            plan => {
                self.login_rx_before = Some(self.deps.rx.total_bytes());
                self.begin_login_probe_guard(epoch, self.generations.fsm_gen);
                self.login_run = Some(LoginRun {
                    epoch,
                    kind: LoginRunKind::Reprobe,
                    fsm_gen: self.generations.fsm_gen,
                    waiters: vec![(reply, kind)],
                });
                vec![Effect::StartLogin {
                    epoch,
                    fsm_gen: self.generations.fsm_gen,
                    plan,
                }]
            }
        }
    }

    fn rx_chunk(
        &mut self,
        epoch: u64,
        rx_seq: u64,
        bytes: &[u8],
        wal_seq: u64,
        received_at: Mono,
        now: Mono,
    ) -> Vec<Effect> {
        self.deps.rx.observe_received_sequence(rx_seq);
        self.last_rx_dispatched = self.last_rx_dispatched.max((epoch, rx_seq));
        if self.generations.conn_epoch != Some(epoch) {
            return Vec::new();
        }
        // RX 接收序號決定終態前後；接收時間仍決定 quiet window 是否到期。
        self.finalize_background_captures(received_at, rx_seq);
        if bytes.is_empty() {
            if self.capture_finalize_pending {
                self.finalize_due_background_captures(received_at, true);
            }
            return Vec::new();
        }
        self.busy_reprobe
            .on_rx((self.last_rx_mono != 0).then_some(self.last_rx_mono), now);
        self.last_rx_mono = now;
        // RX 恢復即重臂 transport stall 一次性告警（#150，Python `_mark_session_rx`）。
        self.transport_stall_warned = false;
        let chunk = clean_text(&String::from_utf8_lossy(bytes));
        if self.is_passthrough() {
            // SC-35：passthrough 不 arm quiet，只重設安靜視窗。
            if self.state == SessionState::Attached {
                self.quiet_since = Some(now);
            }
            if !chunk.is_empty() {
                self.capture_rx(&chunk, wal_seq, received_at);
            }
            if self.capture_finalize_pending {
                self.finalize_due_background_captures(received_at, true);
            }
            return Vec::new();
        }
        if chunk.is_empty() {
            if self.capture_finalize_pending {
                self.finalize_due_background_captures(received_at, true);
            }
            // issue 326（BC-37 L4）：這塊單獨清理後是空的（例如 U-Boot 的退格回顯 `\x08 \x08`），視窗的尾行仍可能因此
            // 變回 bootloader 尾行；同樣只在 ATTACHED 判斷。
            if self.state == SessionState::Attached {
                self.bootloader_lock_on_rx(now);
            }
            return Vec::new();
        }
        // issue 325（BC-38 R6，V053-f8730cc-1）：這塊 RX 之前 session 已是開機週期外的已確認 READY。要在 quiet arm 之前判斷：
        // arm 會把再確認待決設起來，之後再看就一律落在開機週期內。
        let confirmed_ready = self.confirmed_ready_outside_boot_cycle(now);
        let transition = self
            .quiet
            .on_rx_text_with(&chunk, &self.profile, &self.patterns, now);
        if transition == QuietTransition::Armed {
            self.last_boot_banner = Some((epoch, rx_seq));
        }
        self.capture_rx(&chunk, wal_seq, received_at);
        if self.capture_finalize_pending {
            self.finalize_due_background_captures(received_at, true);
        }
        // issue 326（BC-37 U7 改版 L3／L4）：只在 ATTACHED 計算；READY 與其他狀態的每塊 RX 不多做任何正規化或比對。
        if self.state == SessionState::Attached {
            self.bootloader_lock_on_rx(now);
        }
        match transition {
            QuietTransition::Armed => {
                // 增補 #13：banner／quiet arm 為 BC-02 失效點（07 D-02）。
                let mut fx = Vec::new();
                // issue 325（BC-38 R5、R10）：作用中的救援 lease（帶 allow_attached 在開機週期或 ATTACHED 開的）是 agent
                // 正在操作 bootloader，banner、倒數行與 bootloader 自己的輸出不撤銷它，也不遞增 owner_gen（在途按鍵照送）。
                // 豁免只到開機週期結束：session 已確認 READY 之後才來的 banner 是下一次開機，照 R6 失效（V053-f8730cc-1）。
                let keep_rescue = self.rescue_lease_active() && !confirmed_ready;
                self.invalidate_self_test_evidence();
                self.invalidate_input(InvalidateReason::BootBanner, &mut fx);
                // DF-20（OD-37 範圍）：重新開機 banner 使既有 agent interactive lease 失效（Rust-only）；開機前就開著的
                // 一般 lease 照舊失效（BC-38 R6）。
                if !keep_rescue {
                    self.invalidate_agent_lease_df20();
                }
                fx.extend(self.apply_quiet_armed(now, !keep_rescue));
                fx
            }
            QuietTransition::Cleared => {
                // 只解除 TX 靜默維度；reconfirm pending 保留（#162）。
                self.deps.fence.with(|f| {
                    f.quiet_active = false;
                    f.probe_quiet_exempt = false;
                });
                Vec::new()
            }
            QuietTransition::None => Vec::new(),
        }
    }

    /// quiet 已 arm（`QuietState::arm`）後的同步：世代遞增、fence 旗標、到期 timer。`bump_owner` 為假時不遞增
    /// owner_gen（issue 325 BC-38 R5：救援 lease 作用中，其在途按鍵不得因 banner／倒數行失效）。
    fn apply_quiet_armed(&mut self, now: Mono, bump_owner: bool) -> Vec<Effect> {
        let Some(epoch) = self.generations.conn_epoch else {
            return Vec::new();
        };
        let until = self.quiet.boot_quiet_until;
        // P7 Task 4：arm 一律遞增 fsm_gen（隔離 quiet timer）；只有 `boot_quiet_blocks_probe` 為真時才推進 fence 世代
        // 撤銷在途 login run（Python `_update_boot_quiet_locked` 對 console unlock 不遞增 login_gen、probe gate quiet_until=0）。
        let blocks_probe = boot_quiet_blocks_probe(&self.quiet, &self.profile, now);
        self.generations.fsm_gen = self.generations.fsm_gen.saturating_add(1);
        if bump_owner {
            self.generations.owner_gen = self.generations.owner_gen.saturating_add(1);
        }
        let pending = self.quiet.pending;
        self.deps.fence.with(|f| {
            f.quiet_active = true;
            f.probe_quiet_exempt = !blocks_probe;
            f.reconfirm_pending = pending;
            if blocks_probe {
                f.fsm_gen = self.generations.fsm_gen;
            }
            f.owner_gen = self.generations.owner_gen;
        });
        let mut effects = vec![Effect::Schedule {
            at: until,
            ev: TimerEvent::BootQuietExpired {
                epoch,
                fsm_gen: self.generations.fsm_gen,
            },
        }];
        if blocks_probe {
            effects.extend(self.sc30_cancel_login_run(now));
        }
        effects
    }

    /// SC-30（OD-35，2026-10-28 擁有者裁決維持）：會擋 probe 的 quiet arm 當下，立即中止進行中的自動 login／probe／
    /// READY 再確認／reboot recovery run，並於同一事件內收斂——banner 之前 run 已取得但尚未套用的成功結果一律
    /// 不得推 READY、不得解除 #162 agent gate（之後抵達的 `LoginFinished` 因 run 已移除而被丟棄）：
    /// attach／既有 bridge 再探且非 READY → ATTACHED＋`PROMPT_UNAVAILABLE`（detail 為 None，同 quiet 擋 probe 的
    /// 入口；issue 326（BC-37）：尾行是 bootloader 尾行時改走 `converge_bootloader_stuck`）；READY → 不變；自動重探 → 以 quiet 拒絕收斂（記 attempt、pending 保留）；reboot recovery → 回等待迴圈。
    /// 取消經 `RxShared::cancel_login_runs`（run 端 `RunCancel` 立即轉真）；在途 TX 由 fence 世代（arm 已推進）擋下。
    /// console unlock（`blocks_probe` 為假）不呼叫本函式。Python 基線不取消（P5 F15 期望已依 OD-35 改為本行為）。
    fn sc30_cancel_login_run(&mut self, now: Mono) -> Vec<Effect> {
        use crate::login_fsm::{LoginAbort, LoginOutcome};
        let Some(epoch) = self.generations.conn_epoch else {
            return Vec::new();
        };
        let Some((kind, run_gen)) = self
            .login_run
            .as_ref()
            .filter(|run| run.epoch == epoch)
            .map(|run| (run.kind, run.fsm_gen))
        else {
            return Vec::new();
        };
        self.deps.rx.cancel_login_runs();
        let refused = LoginOutcome::Aborted(LoginAbort::Refused(FenceReject::Quiet));
        match kind {
            LoginRunKind::AutoReprobe => self.auto_reprobe_finished(epoch, run_gen, refused, now),
            LoginRunKind::RebootRecovery => {
                self.reboot_login_finished(epoch, run_gen, refused, now)
            }
            LoginRunKind::Attach | LoginRunKind::Reprobe => {
                let run = self.login_run.take().expect("已確認 login run 存在");
                if run.kind == LoginRunKind::Attach && self.state == SessionState::Attaching {
                    self.adopt_bridge(now);
                }
                if self.state != SessionState::Ready {
                    let locked = self.bootloader_locked();
                    match self.bootloader_abort_as_stuck(refused) {
                        // issue 326（BC-37 U1／U5）：被撤銷的 probe 尾行是 bootloader 尾行 → 同一出口。
                        LoginOutcome::NotReady(error) => {
                            self.set_last_error(Some(error), None);
                            self.set_state(SessionState::Attached, now);
                            self.converge_bootloader_stuck(now);
                        }
                        // U7 改版 L2：鎖定中的手動確認被撤銷 → 維持 BOOTLOADER_STUCK。
                        _ if locked => self.converge_bootloader_stuck(now),
                        _ => {
                            self.set_last_error(Some("PROMPT_UNAVAILABLE".into()), None);
                            self.set_state(SessionState::Attached, now);
                        }
                    }
                }
                let mut effects = Vec::new();
                for (waiter, waiter_kind) in run.waiters {
                    effects.extend(self.reprobe_reply(waiter, waiter_kind, now));
                }
                effects.extend(self.finish_login_probe_guard(epoch, run_gen, now));
                effects
            }
        }
    }

    /// reboot 命令 TX 結算（parity-amendments-2026-10-26 #55；`_handle_reboot_command`）：
    /// 已提交（`Completed(n≥1)`）或結果不明（`Unknown`）時才 arm quiet；`NotSubmitted` 一律不 arm、不進 RECOVERING。
    fn reboot_tx_settled(
        &mut self,
        epoch: u64,
        op_id: OpId,
        confirmed_bytes: usize,
        unknown: bool,
        now: Mono,
    ) -> Vec<Effect> {
        let is_foreground = self
            .foreground
            .as_ref()
            .is_some_and(|grant| grant.op_id == op_id && grant.epoch == epoch);
        if !self.foreground_reboot || !is_foreground {
            return Vec::new();
        }
        if confirmed_bytes == 0 && !unknown {
            return Vec::new();
        }
        self.foreground_reboot = false;
        self.quiet.arm(now);
        // Python `_handle_reboot_command` 寫入後呼叫 `arm_boot_quiet()`，其內一律 `invalidate_deferred("boot_quiet")`：
        // 這是出列前 `RebootCommand` 之外的第二個 BC-02 失效點（reboot 在途期間擷取的 human 輸入不得回放）。
        let mut fx = Vec::new();
        self.invalidate_input(InvalidateReason::QuietRearm, &mut fx);
        fx.extend(self.apply_quiet_armed(now, true));
        fx
    }

    fn timer(&mut self, event: TimerEvent, now: Mono) -> Vec<Effect> {
        match event {
            TimerEvent::BootQuietExpired { epoch, .. }
                if self.generations.conn_epoch == Some(epoch)
                    && self.quiet.boot_quiet_until != 0
                    && self.quiet.boot_quiet_until <= now =>
            {
                // 照 Python：到期只令 quiet 失效（`boot_quiet_until` 保留），fence 解除 TX 靜默。
                self.deps.fence.with(|f| {
                    f.quiet_active = false;
                    f.probe_quiet_exempt = false;
                });
                Vec::new()
            }
            TimerEvent::LeaseExpiry { lease_id, deadline }
                if self.lease.as_ref().is_some_and(|lease| {
                    lease.interactive_id == lease_id
                        && !lease.is_human()
                        && lease.deadline() == deadline
                }) && now >= deadline =>
            {
                // Python `expired()`：`now - last > timeout`（嚴格大於；審查 F36）。恰在期限仍 active，
                // 於期限後 1 ns 再檢查一次。P6：到期收回與 tick 同為「tick close」（#56 的 SESSION_INTERACTIVE_BUSY 期間）。
                if now > deadline {
                    self.close_lease_tick();
                    Vec::new()
                } else {
                    vec![Effect::Schedule {
                        at: deadline.saturating_add(1),
                        ev: TimerEvent::LeaseExpiry { lease_id, deadline },
                    }]
                }
            }
            TimerEvent::DrainTimeout { epoch, stop_id } => {
                self.mark_drain_timeout(epoch, stop_id, now)
            }
            TimerEvent::ForceRecoverPoll { id, n } => self.force_recover_poll(id, n, now),
            TimerEvent::BindWaitTimeout { id } => self.bind_wait_timeout(id, now),
            TimerEvent::BindStallSettle { id } => {
                self.bind_stall_settle(id, now);
                Vec::new()
            }
            TimerEvent::CustodyPoll => self.custody_poll(now),
            TimerEvent::HumanGateExpiry { at } => self.human_gate_timer(at),
            TimerEvent::OrphanInputExpiry { at } => self.orphan_input_timer(at),
            _ => Vec::new(),
        }
    }

    /// 交接凍結的生命週期（每個事件分派前判定）。fence 的 `handoff_frozen` 以不取鎖的鏡像讀取：背景 TX 的 OS 提交持
    /// fence 鎖期間，actor 仍須回覆查詢，`handoff_stop` 才能由有期限的 TX fence 收斂判定在途寫入（P8-1533cb5-1；
    /// Python `_handoff_frozen` 由 manager 鎖保護、不經 bridge TX fence）。
    pub(crate) fn admission_changes(&self) -> crossbeam_channel::Receiver<()> {
        self.deps.registry.admission_gate().subscribe_changes()
    }

    fn handoff_freeze_state(&self) -> crate::admission::HandoffFreezeState {
        use crate::admission::HandoffFreezeState;

        let admission = self.deps.registry.admission_gate();
        let mut state = admission.handoff_freeze_state();
        if state == HandoffFreezeState::Open && self.deps.fence.handoff_frozen_published() {
            state = admission.handoff_freeze_state();
            if state == HandoffFreezeState::Open {
                state = HandoffFreezeState::Permanent;
            }
        }
        state
    }

    fn handoff_frozen(&self) -> bool {
        self.handoff_freeze_state() != crate::admission::HandoffFreezeState::Open
    }

    fn discard_handoff_login_run(&mut self, now: Mono) -> Vec<Effect> {
        let Some(run) = self.login_run.take() else {
            return Vec::new();
        };
        self.deps.fence.with(|f| {
            if f.login_probe_guard == Some((run.epoch, run.fsm_gen)) {
                f.login_probe_guard = None;
            }
        });
        match run.kind {
            LoginRunKind::AutoReprobe => self.reprobe.inflight = false,
            LoginRunKind::RebootRecovery => {
                self.reboot_recovery = None;
                self.recovering = false;
            }
            LoginRunKind::Attach if self.state == SessionState::Attaching => {
                self.adopt_bridge(now);
                self.set_state(SessionState::Attached, now);
            }
            LoginRunKind::Attach | LoginRunKind::Reprobe => {}
        }
        let response = pydict! {
            "ok" => false,
            "error_code" => "FLUSHED_BY_SHUTDOWN",
            "reason" => "handoff_frozen",
            "session" => self.session_value(now),
        };
        run.waiters
            .into_iter()
            .map(|(reply, _kind)| Effect::Reply(reply, Ok(response.clone())))
            .collect()
    }

    /// J29：保留事件出列時尚未處理的刻度；測試暫停或分派耗時不得把它推到下一秒。
    pub(crate) fn observe_reprobe_dequeue(&mut self, now: Mono) {
        self.reprobe_dequeued_at = Some(now);
    }

    /// 首次失敗沿用 actor 啟動後的下一個原 Tick 刻度，不從失敗時刻重算一秒。
    pub(crate) fn arm_first_reprobe(&mut self, now: Mono) {
        let origin = *self.reprobe_tick_origin.get_or_insert(now);
        let candidate = (self.state == SessionState::Ready && self.quiet.pending)
            || crate::reprobe::is_reprobe_prompt_error(self.state.as_str(), self.last_error.as_deref());
        if !candidate || self.reprobe.next_reprobe_at.is_some() || self.reprobe.inflight {
            self.first_reprobe_at = None;
        } else if self.first_reprobe_at.is_none() {
            let observed = self.reprobe_dequeued_at.unwrap_or(now);
            let steps = observed.saturating_sub(origin) / 1_000_000_000 + 1;
            self.first_reprobe_at = Some(origin.saturating_add(steps.saturating_mul(1_000_000_000)));
        }
    }

    /// Tick 清冊的下一個真正期限。已逾期且受閘門阻擋者由解除閘門的事件重新評估，不空轉。
    pub(crate) fn next_tick_deadline(&self, now: Mono) -> Option<Mono> {
        let mut deadlines: Vec<Mono> = self.background.values().filter_map(|c| c.deadline()).collect();
        if !self.session_event_in_flight {
            deadlines.extend(self.session_event_retry_at);
        }
        if self.handoff_freeze_state() == crate::admission::HandoffFreezeState::Open {
            if !self.boot_lease_holds() {
                if self.quiet.pending { deadlines.push(self.quiet.deadline); }
                deadlines.push(self.quiet.boot_quiet_until);
                deadlines.push(self.quiet.boot_evidence_wait_until);
                if self.stop.is_none() && self.pending_open_stop.is_none() && self.login_run.is_none() {
                    if let Some(rr) = &self.reboot_recovery {
                        deadlines.push(rr.deadline);
                        if !self.human_tx_unsettled() {
                            let attempt = if boot_quiet_blocks_probe(&self.quiet, &self.profile, now) {
                                self.quiet.boot_quiet_until
                            } else { rr.next_attempt };
                            deadlines.push(attempt.max(self.recovery_hold_until(rr)));
                        }
                    }
                }
            }
            if self.is_passthrough() && self.state == SessionState::Attached
                && self.generations.conn_epoch.is_some() && self.stop.is_none()
            {
                deadlines.extend(self.quiet_since.map(|at| at.saturating_add(
                    (PASSTHROUGH_READY_QUIET_S * 1e9) as u64)));
            }
            let reprobe_candidate = (self.state == SessionState::Ready && self.quiet.pending)
                || crate::reprobe::is_reprobe_prompt_error(self.state.as_str(), self.last_error.as_deref());
            if reprobe_candidate && !self.reprobe.exhausted && !self.reprobe.inflight
                && self.device_present && !self.profile.device_by_id.is_empty()
                && !self.boot_lease_holds() && !self.bootloader_locked()
                && !self.shutdown_requested && self.stop.is_none() && self.pending_open_stop.is_none()
                && self.actor_open_path().is_none() && !self.ready_recover_in_flight()
                && !self.human_tx_unsettled()
            {
                let mut at = self.reprobe.next_reprobe_at.or(self.first_reprobe_at).unwrap_or(now);
                if boot_quiet_blocks_probe(&self.quiet, &self.profile, now) {
                    at = at.max(self.quiet.boot_quiet_until);
                }
                at = at.max(self.quiet.boot_evidence_wait_until);
                let rx_idle = if self.last_rx_mono == 0 { now }
                    else { self.last_rx_mono.saturating_add(3_000_000_000) };
                let console_busy = self.lease.as_ref().is_some_and(|lease| !lease.is_human() && !lease.expired(now))
                    || self.deps.rx.human_line_snapshot(now).in_flight();
                let busy = if console_busy { Mono::MAX } else {
                    self.busy_reprobe.next_deadline(&self.profile, self.state.as_str(), self.last_error.as_deref())
                        .unwrap_or(Mono::MAX)
                };
                at = at.max(rx_idle.min(busy));
                if let Some(until) = self.reprobe_hold_until() {
                    at = at.max(until.saturating_add(1));
                }
                deadlines.push(at);
            }
        }
        deadlines.into_iter().filter(|at| *at > now).min()
    }

    /// 保底只診斷已能執行、卻沒有由期限處理的工作；reader 的在途結算不算漏通知。
    pub(crate) fn idle_work_overdue(&self, now: Mono) -> bool {
        if (!self.capture_finalize_pending && self.background.values().any(|c| c.deadline().is_some_and(|at| at <= now)))
            || (!self.session_event_in_flight && self.session_event_retry_at.is_some_and(|at| at <= now))
        { return true; }
        if self.handoff_freeze_state() != crate::admission::HandoffFreezeState::Open { return false; }
        (!self.boot_lease_holds() && self.quiet.pending && self.quiet.deadline > 0
                && self.quiet.deadline <= now)
            || self.lease.as_ref().is_some_and(|lease| !lease.is_human() && lease.expired(now))
            || (!self.boot_lease_holds() && self.state == SessionState::Recovering && self.recovering
                && self.stop.is_none() && self.pending_open_stop.is_none() && self.login_run.is_none()
                && self.reboot_recovery.as_ref().is_some_and(|rr| now >= rr.deadline
                    || (!boot_quiet_blocks_probe(&self.quiet, &self.profile, now) && !self.human_tx_unsettled()
                        && now >= rr.next_attempt.max(self.recovery_hold_until(rr)))))
            || self.reprobe_due(now)
            || (self.is_passthrough() && self.state == SessionState::Attached && self.stop.is_none()
                && self.generations.conn_epoch.is_some()
                && self.deps.fence.with(|f| f.flash_mode == FlashMode::Off && !f.flash_critical)
                && self.quiet_since.is_some_and(|at| now.saturating_sub(at)
                    >= (PASSTHROUGH_READY_QUIET_S * 1e9) as u64))
    }

    /// human 輸入或回放還在寫入或排隊：探測要等它結算（`HumanTxCompleted` 之後重新評估）。
    fn human_tx_unsettled(&self) -> bool {
        self.human.lane.in_flight().is_some()
            || !self.human.lane.backlog_is_empty()
            || self.human.replay_hold.as_ref().is_some_and(|hold| !hold.revoked)
    }

    /// 使用同一個純重探決策器檢查保底是否撿到工作；不移動產品的預算或退避。
    fn reprobe_due(&self, now: Mono) -> bool {
        if self.shutdown_requested || self.stop.is_some() || self.pending_open_stop.is_some()
            || self.actor_open_path().is_some() || self.ready_recover_in_flight()
            || self.boot_lease_holds() || self.bootloader_locked()
            || self.human_tx_unsettled()
            || self.first_reprobe_at.is_some_and(|at| now < at)
            || self.foreground_reboot_aborted()
        { return false; }
        self.reprobe_ready(now)
    }

    /// 以複本執行重探決策：現在是否會送出探測（不看前景命令與登入流程是否佔用，由呼叫端判斷）。
    fn reprobe_ready(&self, now: Mono) -> bool {
        let input = crate::reprobe::ReprobeInput {
            state: self.state.as_str(), by_id: &self.profile.device_by_id,
            released: self.state == SessionState::Released, device_present: self.device_present,
            last_error: self.last_error.as_deref(),
            last_rx_mono: (self.last_rx_mono != 0).then_some(self.last_rx_mono),
            human_active: self.reprobe_human_active(now),
            has_bridge: self.generations.conn_epoch.is_some(), profile: &self.profile,
        };
        crate::reprobe::prepare_with_busy(&mut self.reprobe.clone(), &mut self.quiet.clone(), &input,
            &mut self.busy_reprobe.clone(), &|| self.deps.rx.human_line_snapshot(now).in_flight()
                || self.lease.as_ref().is_some_and(|lease| !lease.is_human() && !lease.expired(now)), now).is_some()
    }

    fn reprobe_human_active(&self, now: Mono) -> bool {
        self.reprobe_hold_until().is_some_and(|until| now <= until)
    }

    /// 重探延後到何時（含端點），取較晚者：持 lease 的 raw owner 最近一次輸入＋60 s（不論是否按過 Enter），以及 issue 483：
    /// UART 上最後一行還沒結束時，最後一次送出＋60 s（不分來源、不需要 lease）。
    fn reprobe_hold_until(&self) -> Option<Mono> {
        self.generations.conn_epoch?;
        let leased = self.lease.as_ref().is_some_and(|lease| lease.is_human()
            && lease.human_client_id().is_some_and(|cid| self.human_peer_present(cid)
                && self.human.ownership.interactive_owner.as_deref() == Some(lease.owner.as_str())));
        let typed = self.human.ownership.last_human_input_at.filter(|_| leased);
        typed.max(self.deps.rx.unfinished_line_at())
            .map(|last| last.saturating_add((HUMAN_ACTIVE_WINDOW_S * 1e9) as u64))
    }

    /// issue 483：reboot 恢復因 UART 上未結束的行延後到何時（此刻起可嘗試；沒有延後為 0）。最晚到 `cap - timeout`，
    /// 留給恢復一次完整的嘗試。
    fn recovery_hold_until(&self, rr: &RebootRecovery) -> Mono {
        self.deps.rx.unfinished_line_at().map_or(0, |last| {
            last.saturating_add((HUMAN_ACTIVE_WINDOW_S * 1e9) as u64 + 1).min(rr.cap.saturating_sub(rr.timeout_ns))
        })
    }

    fn tick(&mut self, now: Mono) -> Vec<Effect> {
        match self.handoff_freeze_state() {
            crate::admission::HandoffFreezeState::Pending => return Vec::new(),
            crate::admission::HandoffFreezeState::Permanent => return Vec::new(),
            crate::admission::HandoffFreezeState::Open => {}
        }
        let mut effects = Vec::new();
        self.expire_reconfirm(now);
        self.converge_failed_reconfirm_at_bootloader(now);
        // SC-13：期限或控制事件收回到期的 agent lease（`_expire_interactive_leases_tick`，留 tombstone）。
        if self
            .lease
            .as_ref()
            .is_some_and(|lease| !lease.is_human() && lease.expired(now))
        {
            self.close_lease_tick();
        }
        self.resume_after_boot_lease(now);
        effects.extend(self.reboot_recovery_tick(now));
        effects.extend(self.reprobe_tick(now));
        // P8 Task 8（SC-35）：probe 窗口與 manager 標記的 flash-critical 期間都不升 READY（Python `_flash_busy_locked`）。
        if self.is_passthrough()
            && self.state == SessionState::Attached
            && self.generations.conn_epoch.is_some()
            && self.stop.is_none()
            && self.quiet_since.is_some_and(|since| {
                now.saturating_sub(since) as f64 / 1_000_000_000.0 >= PASSTHROUGH_READY_QUIET_S
            })
            // 只有到期的 passthrough 轉態才讀 TX fence；一般查詢不能等 OS 提交釋鎖。
            && self.deps.fence.with(|f| f.flash_mode == FlashMode::Off && !f.flash_critical)
        {
            self.reset_reprobe_progress();
            self.set_last_error(None, None);
            self.set_state(SessionState::Ready, now);
            self.last_ready_at = Some(self.wall_iso());
            effects.push(Effect::Notify(ManagerNote::SessionReady {
                sid: self.sid.clone(),
                via_attach: false,
            }));
        }
        effects
    }

    /// `_begin_login_run_locked`＋`_push_probe_gate`：新登入世代（舊 run 的 TX 由 fence FsmMismatch 撤銷），fence 的 quiet
    /// 依現況重設——console unlock 在 quiet 中只豁免登入 probe（`_gate_probe_quiet_until=0`），救援鍵／self-test 仍擋
    /// （`_gate_self_test_quiet_until` 不變，`uart_io.py:635-649`）。
    fn begin_login_generation(&mut self, now: Mono) {
        self.generations.fsm_gen = self.generations.fsm_gen.saturating_add(1);
        let quiet_active = self.quiet.quiet_active(now);
        let blocks_probe = boot_quiet_blocks_probe(&self.quiet, &self.profile, now);
        self.deps.fence.with(|f| {
            f.fsm_gen = self.generations.fsm_gen;
            f.quiet_active = quiet_active;
            f.probe_quiet_exempt = quiet_active && !blocks_probe;
        });
    }

    /// P7 Task 5：`reconcile_readiness` 的單一 session 部分（`_prepare_reprobe_locked`＋worker 寫入前最終驗證）。
    fn reprobe_tick(&mut self, now: Mono) -> Vec<Effect> {
        // 無重探資格時不刷新 probe 的 TCP lease 閘門，避免一般查詢等待無關的 TX 提交。
        if !(self.state == SessionState::Ready && self.quiet.pending)
            && !crate::reprobe::is_reprobe_prompt_error(self.state.as_str(), self.last_error.as_deref())
        { return Vec::new(); }
        if self.first_reprobe_at.is_some_and(|at| now < at) { return Vec::new(); }
        if self.shutdown_requested
            || self.stop.is_some()
            || self.pending_open_stop.is_some()
            || self.actor_open_path().is_some()
        {
            return Vec::new();
        }
        self.sync_tcp_console_lease(now);
        if self.human_tx_unsettled() {
            // 尚有人類 TX／回放未結算時，不排入自動 probe，也不提前移動退避期限。
            return Vec::new();
        }
        if self.ready_recover_in_flight() {
            // issue 353 第 1 項（BC-41）：READY recover（side op）還在送救援鍵、等 prompt：自動重探不起跑，不送換行、
            // 不清 RX 視窗，也不移動退避期限、不計次數（`prepare_with_busy` 不執行）。recover 的 OpFinished 移除 side op
            // 之後（或停止、關機清掉 side op），下一個 tick 照原本的條件重新評估。
            return Vec::new();
        }
        if self.boot_lease_holds() {
            // issue 325（BC-38 R3、R7）：開機週期內開的 boot_interrupt lease 作用中，READY 再確認與自動重探都不起跑（不送
            // 換行、不移動退避期限、不計次數）：登入 run 的 probe guard 會擋下 lease 的按鍵，daemon 的空 Enter 也會與 agent
            // 的按鍵交錯。lease 結束後由 `resume_after_boot_lease` 先評估（結束時 op 仍在途則等它結束，V053-f8730cc-2），
            // 之後照原本的條件重新評估。
            return Vec::new();
        }
        // 手動 attach／recover（或其他 login run）持有 probe：Python `_prepare_reprobe_locked` 照常排程（前移
        // `next_reprobe_at`），worker 取不到 probe 鎖才跳過（審查 c11aa89_92e0223 L-3）。
        let probe_busy = self.login_run.is_some() || self.foreground.is_some();
        if self.bootloader_locked() {
            // issue 326（BC-37 U7 改版 L2）：鎖定期間不自動重探（含 log 不停時的重探路徑），也不移動退避期限。
            return Vec::new();
        }
        if self.foreground_reboot_aborted() || self.abort_rebooted_command(now) {
            // issue 468（BC-55）：等命令回報結束；`op_finished` 會再評估一次，排程沒動過，條件不變就立刻送探測。
            return Vec::new();
        }
        let state = self.state.as_str();
        let last_error = self.last_error.clone();
        let i300_retry_candidate = state == "DETACHED"
            && !self.profile.device_by_id.is_empty()
            && self.device_present
            && last_error.as_deref() == Some("ATTACH_FAILED:FileNotFoundError");
        if i300_retry_candidate
            && (probe_busy
                || self.external_attach.is_some()
                || self.external_offer_pending
                || self.custody_opening
                || !self.retired_drains.is_empty()
                || self.owed_reopen == Some(OwedReopen::Direct)
                || self.reattach_pending
                || self.pending_commit.is_some()
                || !self.attach_failed_commit.is_empty()
                || self.pending_bind_commit.is_some()
                || self.close_unconfirmed()
                || self.handoff_frozen()
                || self.known_real_path.is_none())
        {
            // i300 只增加資格，不得繞過任何既有開埠屏障；這些條件成立時不進 prepare，因而不消耗重試次數。
            return Vec::new();
        }
        let reprobe_before = i300_retry_candidate.then(|| self.reprobe.clone());
        let retry_active_before = self.i300_retry_budget_active;
        // Python `_human_active_locked`（`session_manager.py:2141-2156`）：bridge、human lease、外部 peer、
        // interactive owner 相符、且最近輸入在 60 s 視窗內，五項須同時成立。`lease_context` 的輸出不變。
        let human_active = self.reprobe_human_active(now);
        let input = crate::reprobe::ReprobeInput {
            state,
            by_id: &self.profile.device_by_id,
            released: self.state == SessionState::Released,
            device_present: self.device_present,
            last_error: last_error.as_deref(),
            last_rx_mono: (self.last_rx_mono != 0).then_some(self.last_rx_mono),
            human_active,
            has_bridge: self.generations.conn_epoch.is_some(),
            profile: &self.profile,
        };
        let was_failed = self.quiet.failed;
        // R361-4：log 不停的路徑另要求 console 沒有人在用——human 行或半行在途（與人機仲裁閘門同一個判斷），或 agent 的
        // interactive lease 未到期。lease 只在這裡查：run 起跑後 `interactive_open` 會拒絕，不會再出現新的 lease。
        let agent_lease = self
            .lease
            .as_ref()
            .is_some_and(|lease| !lease.is_human() && !lease.expired(now));
        let rx = &self.deps.rx;
        let action = crate::reprobe::prepare_with_busy(
            &mut self.reprobe,
            &mut self.quiet,
            &input,
            &mut self.busy_reprobe,
            &|| agent_lease || rx.human_line_snapshot(now).in_flight(),
            now,
        );
        if !was_failed && self.quiet.failed {
            self.deps.fence.with(|f| f.reconfirm_pending = false);
        }
        if probe_busy && action.is_some() {
            // 規劃後沒有真的送出：不消耗 log 不停時的重探次數（下方最終驗證不通過亦同）。
            self.busy_reprobe.cancel_planned();
            self.reprobe.inflight = false;
            return Vec::new();
        }
        match action {
            None => Vec::new(),
            Some(crate::reprobe::ReprobeAction::Attach) => {
                // DETACHED 分支：ATTACHING＋last_error=None 後走既有開埠（`_spawn_attach`）。
                // `prepare` 只在 device_present 時回 Attach；device_present 與 known_real_path 一律成對設定／清除
                // （DeviceAttached／DeviceDetached），故此處必有路徑（審查 c11aa89_92e0223 L-4）。
                debug_assert!(
                    self.known_real_path.is_some(),
                    "device_present 隱含 known_real_path"
                );
                let Some(real_path) = self.known_real_path.clone() else {
                    return Vec::new();
                };
                self.set_last_error(None, None);
                if self.external_attach.is_some() {
                    // S2-PAR-wp510r R4：外部 attach（W6 worker 開埠／PROBE 中、或已交給本 session 的帳本紀錄）在途：同單次在途，
                    // 不另開第二個 handle。Python `_prepare_reprobe_locked` 設 ATTACHING＋last_error=None 後 `_spawn_attach` 遇同
                    // by_id 在途作業即去重（`origin/main:sw_core/session_manager.py:2248-2252`、`:4115-4116`）。
                    self.set_state(SessionState::Attaching, now);
                    return Vec::new();
                }
                if self.close_unconfirmed() {
                    // wp510 第 13 項：Python `_prepare_reprobe_locked` 已設 ATTACHING＋last_error=None 並記 attempt
                    // （`origin/main:sw_core/session_manager.py:2248-2252`），`reconcile_readiness` 的 `_spawn_attach` 因
                    // by_id 在 `_draining_by_ids` 早退（`:2513-2515`、`:4113-4114`）。
                    self.set_state(SessionState::Attaching, now);
                    return Vec::new();
                }
                if !self.retired_drains.is_empty() {
                    // BC-40（O1）：前一次開埠的 handle 尚未確認關閉，同 `device_attached` 與 recover：回條到了才重開。
                    self.set_state(SessionState::Attaching, now);
                    self.owe_reopen(OwedReopen::Direct);
                    return Vec::new();
                }
                self.generations.fsm_gen = self.generations.fsm_gen.saturating_add(1);
                self.open_generation = self.generations.fsm_gen;
                if i300_retry_candidate {
                    self.i300_retry_budget_active = true;
                    self.pending_not_found_retry = Some(PendingNotFoundRetry {
                        generation: self.open_generation,
                        last_error: "ATTACH_FAILED:FileNotFoundError".into(),
                        reprobe_before: reprobe_before
                            .expect("i300 candidate 保存重試前的 reprobe 進度"),
                        retry_active_before,
                    });
                }
                self.open_real_path = Some(real_path.clone());
                self.set_state(SessionState::Attaching, now);
                vec![Effect::OpenBridge {
                    dev: DevicePath(real_path),
                    cfg: self.serial_config(),
                    precheck_holders: false,
                    password_regex: self.password_regex.clone(),
                    unlock_env: self.profile.template.console_unlock_env.clone(),
                }]
            }
            Some(crate::reprobe::ReprobeAction::Probe) => {
                let tail = self.deps.rx.tail(BOOTLOADER_RX_TAIL_CHARS);
                let valid_input = crate::reprobe::ValidInput {
                    same_bridge: true,
                    by_id: &self.profile.device_by_id,
                    released: self.state == SessionState::Released,
                    device_present: self.device_present,
                    state: self.state.as_str(),
                    last_error: last_error.as_deref(),
                    human_active,
                    rx_tail_512: &tail,
                    profile: &self.profile,
                };
                let was_failed = self.quiet.failed;
                let valid = crate::reprobe::target_still_valid(
                    &self.reprobe,
                    &mut self.quiet,
                    &valid_input,
                    now,
                );
                if !was_failed && self.quiet.failed {
                    self.deps.fence.with(|f| f.reconfirm_pending = false);
                }
                if !valid {
                    self.busy_reprobe.cancel_planned();
                    self.reprobe.inflight = false;
                    // issue 326（BC-37 U5）：READY 再確認結束時尾行是 bootloader 尾行 → 同一出口，不維持 READY、零 TX。
                    self.converge_failed_reconfirm_at_bootloader(now);
                    return Vec::new();
                }
                // issue 326（BC-37 U7 改版 L4）：送出第一個 TX 之前尾行是 bootloader 尾行 → 不送空 Enter（會執行打到一半的
                // 命令或重複上一個命令），收斂並鎖定。與每塊 RX 之後的再鎖定共用同一個 `bootloader_tail`（含剛解除者、也含
                // 從未鎖定者）。
                if self.state == SessionState::Attached && self.bootloader_evidence().is_some() {
                    self.busy_reprobe.cancel_planned();
                    self.reprobe.inflight = false;
                    self.converge_bootloader_stuck(now);
                    return Vec::new();
                }
                self.start_auto_reprobe(now)
            }
        }
    }

    /// issue 468（BC-55）：前景命令已決定中止，還沒回報結束。
    fn foreground_reboot_aborted(&self) -> bool {
        self.reboot_aborted.is_some()
            && self.reboot_aborted == self.foreground.as_ref().map(|grant| grant.op_id)
    }

    /// issue 468（BC-55）：READY 再確認現在就要送探測，只被一筆前景命令擋住，而板子已證實在它送出之後重開並開完機：
    /// 中止該命令的等待。回 true＝這次剛中止。不送任何位元組，也不動重探排程。
    ///
    /// 命令執行期間人打的字都暫存著（不論有沒有 human lease），不影響中止：探測先送，暫存的字之後才送（見 `op_finished`）。
    /// 逾時救援已開始的命令照原流程結束。
    fn abort_rebooted_command(&mut self, now: Mono) -> bool {
        let Some(op_id) = self.reboot_abortable else {
            return false;
        };
        if self.state != SessionState::Ready
            || self.login_run.is_some()
            || self.foreground.as_ref().map(|grant| grant.op_id) != Some(op_id)
            || self.recovery_ops.contains_key(&op_id)
            || !self.reprobe_ready(now)
        {
            return false;
        }
        let Some(boundary) = self.deps.rx.command_tx_boundary(op_id.0) else {
            return false;
        };
        let (sent_epoch, sent_rx_seq) = boundary.watermark;
        let rebooted = self
            .last_boot_banner
            .is_some_and(|(epoch, rx_seq)| epoch == sent_epoch && rx_seq > sent_rx_seq)
            && crate::quiet_gate::boot_finished(
                &clean_text(&self.deps.rx.text_from(boundary.rx_offset)),
                &self.patterns,
                self.deps.rx.learned_prompt().as_deref(),
            );
        if rebooted {
            self.reboot_abortable = None;
            self.reboot_aborted = Some(op_id);
            self.deps.rx.abort_command_wait(op_id.0);
        }
        rebooted
    }

    /// `_probe_existing_bridge` 的自動重探版（無 RPC 等待者）：新登入世代、重新解析帳密（既有 bridge 路徑不看 pending_auto_login）。
    fn start_auto_reprobe(&mut self, now: Mono) -> Vec<Effect> {
        let Some(epoch) = self.generations.conn_epoch else {
            self.reprobe.inflight = false;
            return Vec::new();
        };
        self.begin_login_generation(now);
        let (plan, _) = self.choose_plan(false, false);
        match plan {
            LoginPlan::CredentialsUnresolved { reason, env_file } => {
                // `_probe_existing_bridge`：帳密終態 → ATTACHED＋CREDENTIALS_UNRESOLVED；`_finish_probe_reprobe` 記一次。
                let mut effects = self.credentials_warning(reason, &env_file);
                self.recovering = false;
                self.pending_auto_login = false;
                self.set_last_error(Some("CREDENTIALS_UNRESOLVED".into()), None);
                self.set_state(SessionState::Attached, now);
                effects.extend(self.finish_auto_reprobe(false, now));
                effects
            }
            LoginPlan::None => {
                self.reprobe.inflight = false;
                Vec::new()
            }
            plan => {
                self.login_rx_before = Some(self.deps.rx.total_bytes());
                let fsm_gen = self.generations.fsm_gen;
                self.begin_login_probe_guard(epoch, fsm_gen);
                if self.busy_reprobe.planned() {
                    // R361-4：log 不停時的重探在第一個 TX 之前再查一次 human 行與半行。
                    self.deps
                        .fence
                        .with(|f| f.login_yields_to_human_line = Some((epoch, fsm_gen)));
                }
                self.login_run = Some(LoginRun {
                    epoch,
                    kind: LoginRunKind::AutoReprobe,
                    waiters: Vec::new(),
                    fsm_gen: self.generations.fsm_gen,
                });
                vec![Effect::StartLogin {
                    epoch,
                    fsm_gen: self.generations.fsm_gen,
                    plan,
                }]
            }
        }
    }

    /// 自動重探的 `LoginFinished`：`_probe_existing_bridge` 收斂（READY 被 quiet 撤銷時保留 READY；例外 → `REPROBE_FAILED:`）
    /// 後接 `_finish_probe_reprobe`。
    fn auto_reprobe_finished(
        &mut self,
        epoch: u64,
        fsm_gen: u64,
        result: crate::login_fsm::LoginOutcome,
        now: Mono,
    ) -> Vec<Effect> {
        if !self
            .login_run
            .as_ref()
            .is_some_and(|run| run.epoch == epoch && run.fsm_gen == fsm_gen)
        {
            return Vec::new();
        }
        if self.generations.conn_epoch != Some(epoch) {
            // C1（BC-47）：屬於本 run 的結果，連線已換掉時不套用，但仍取走 run、回覆等待者（停止流程通常已先取走）。
            return self.take_login_run_replying(now);
        }
        if self.handoff_freeze_state() == crate::admission::HandoffFreezeState::Permanent {
            return self.discard_handoff_login_run(now);
        }
        // 結果一律回填（不得丟棄，否則 run／inflight 永久殘留、等待者永不回覆；審查 c11aa89_92e0223 H-1）。
        // Python `_probe_existing_bridge` 只依 probe 實際結果收斂、不看 login_gen：probe 期間 banner 才 arm 仍可回 ok → READY
        // （#139）；後續 TX 被 fence 撤銷時 FSM 本就回 `Aborted(Refused|Cancelled)`（審查 92e0223_76de0cf d5b2dd6-1）。
        let probe_failed_after_tx = matches!(
            &result,
            crate::login_fsm::LoginOutcome::NotReady(_) | crate::login_fsm::LoginOutcome::Failed(_)
        );
        let deferred = self
            .login_run
            .take()
            .map(|run| run.waiters)
            .unwrap_or_default();
        let mut effects = if result
            == crate::login_fsm::LoginOutcome::Aborted(crate::login_fsm::LoginAbort::HumanLine)
        {
            // R361-4：第一個 TX 之前發現 human 行或半行而取消。零 TX，所以不是一次失敗：狀態、錯誤碼與次數都不變，
            // 也不排退避；human 行結束後的下一個 tick 照一般條件再規劃。
            self.reprobe.inflight = false;
            self.reprobe.next_reprobe_at = None;
            self.busy_reprobe.cancel_planned();
            Vec::new()
        } else {
            self.auto_reprobe_converge(result, now, probe_failed_after_tx)
        };
        // 等在 auto run 上的手動 attach／recover：仍是 ATTACHED 時以新世代重新 probe（第一個起 run，其餘加入等待）。
        // C1（BC-47，FR-core-1）：自動重探收斂後已不是 ATTACHED（READY 等）就直接回覆現況，不再起一次 probe——READY 上
        // 起的 Reprobe run 結果不會套用，等待者因此永遠收不到回覆（Python `_probe_existing_bridge` 此時回 ok＋READY）。
        for (reply, kind) in deferred {
            if self.state == SessionState::Attached {
                effects.extend(self.reprobe_existing_bridge(reply, kind, now));
            } else {
                effects.extend(self.reprobe_reply(reply, kind, now));
            }
        }
        effects.extend(self.finish_login_probe_guard(epoch, fsm_gen, now));
        effects
    }

    fn auto_reprobe_converge(
        &mut self,
        result: crate::login_fsm::LoginOutcome,
        now: Mono,
        probe_failed_after_tx: bool,
    ) -> Vec<Effect> {
        use crate::login_fsm::{LoginAbort, LoginOutcome};
        if !matches!(self.state, SessionState::Attached | SessionState::Ready) {
            self.reprobe.inflight = false;
            return Vec::new();
        }
        let mut effects = Vec::new();
        let mut stuck = false;
        if let Some((exc, _)) = login_exception(&result) {
            // `_spawn_reprobe_probe` 的 except：ATTACHED＋REPROBE_FAILED:<型別>、記一次 attempt（不經 finish）。
            self.reprobe.inflight = false;
            self.set_last_error(Some(format!("REPROBE_FAILED:{exc}")), None);
            self.set_state(SessionState::Attached, now);
            crate::reprobe::record_attempt(&mut self.reprobe, now);
            return effects;
        }
        match result {
            // login_exception_name 已於上方收斂（不會到達）。
            LoginOutcome::Raised { .. } | LoginOutcome::Aborted(LoginAbort::TxIncomplete) => {
                return effects
            }
            LoginOutcome::Aborted(_) => {
                // quiet／新世代撤銷（`_login_tx_refused`）：READY 不變；其餘 ATTACHED＋PROMPT_UNAVAILABLE。
                self.recovering = false;
                self.pending_auto_login = false;
                if self.state != SessionState::Ready {
                    self.set_last_error(Some("PROMPT_UNAVAILABLE".into()), None);
                    self.set_state(SessionState::Attached, now);
                } else {
                    self.last_error_detail = None;
                }
            }
            LoginOutcome::Ready => {
                self.recovering = false;
                self.pending_auto_login = false;
                self.last_probe_at = Some(self.wall_iso());
                self.set_last_error(None, None);
                self.set_state(SessionState::Ready, now);
                self.last_ready_at = Some(self.wall_iso());
                self.confirm_ready();
                // 自動重探不是動態 attach 本身（P5 6aafe8f：sticky 只在 attach 到 READY 時寫入）。
                effects.push(Effect::Notify(ManagerNote::SessionReady {
                    sid: self.sid.clone(),
                    via_attach: false,
                }));
            }
            LoginOutcome::CredentialsUnresolved { reason, env_file } => {
                self.recovering = false;
                self.pending_auto_login = false;
                self.set_last_error(Some("CREDENTIALS_UNRESOLVED".into()), None);
                self.set_state(SessionState::Attached, now);
                effects.extend(self.credentials_warning(reason, &env_file));
                // 缺證據是帳密終態；仍結算本次 probe，但不可讓 RX 尾行的 bootloader 分類覆寫原解析原因。
                effects.extend(self.finish_auto_reprobe_with_match(false, None, now));
                return effects;
            }
            LoginOutcome::NotReady(error) | LoginOutcome::Failed(error) => {
                self.recovering = false;
                self.pending_auto_login = false;
                self.last_probe_at = Some(self.wall_iso());
                let (error, detail) = self.refine_login_failure(error, now, &mut effects, probe_failed_after_tx);
                stuck = error == crate::login_fsm::BOOTLOADER_STUCK;
                self.set_last_error(Some(error), detail);
                self.set_state(SessionState::Attached, now);
            }
        }
        // issue 326（BC-37 U5）：自動重探的 BOOTLOADER_STUCK 通常由既有的 `_finish_probe_reprobe`（`finish_probe` 的
        // bootloader 證據分支）收斂；結果送回前尾行已變時該分支不成立，照計次之後仍走同一出口。
        let became_ready = self.state == SessionState::Ready;
        effects.extend(self.finish_auto_reprobe(became_ready, now));
        if stuck {
            self.converge_bootloader_stuck(now);
        }
        effects
    }

    /// `_finish_probe_reprobe`：計次／退避、pending 中確認失敗累加，RX 尾行為 bootloader → BOOTLOADER_STUCK 終態。
    fn finish_auto_reprobe(&mut self, became_ready: bool, now: Mono) -> Vec<Effect> {
        let matched = if became_ready {
            None
        } else {
            self.bootloader_evidence()
        };
        self.finish_auto_reprobe_with_match(became_ready, matched, now)
    }

    fn finish_auto_reprobe_with_match(
        &mut self,
        became_ready: bool,
        matched: Option<String>,
        now: Mono,
    ) -> Vec<Effect> {
        let was_failed = self.quiet.failed;
        let mut stuck = false;
        if let Some(fin) = crate::reprobe::finish_probe(
            &mut self.reprobe,
            &mut self.quiet,
            became_ready,
            matched,
            now,
        ) {
            if fin.last_error.is_some() {
                stuck = fin.last_error.as_deref() == Some(crate::login_fsm::BOOTLOADER_STUCK);
                self.set_last_error(fin.last_error, fin.last_error_detail);
            }
        }
        if !was_failed && self.quiet.failed {
            self.deps.fence.with(|f| f.reconfirm_pending = false);
        }
        if stuck {
            // issue 326（BC-37 U5／U7）：`finish_probe` 的 bootloader 證據分支也走同一出口（記下本 bridge 停在
            // bootloader，之後的重新確認在送出前再看尾行）。
            self.converge_bootloader_stuck(now);
        }
        Vec::new()
    }

    fn expire_reconfirm(&mut self, now: Mono) {
        if self.boot_lease_holds() {
            // issue 325（BC-38 R7，V053-f8730cc-3）：boot_interrupt lease 期間 READY 再確認的期限暫停，lease 結束後重新起算。
            return;
        }
        if self.quiet.expire(now, false) {
            self.deps.fence.with(|f| f.reconfirm_pending = false);
        }
    }

    fn confirm_ready(&mut self) {
        // issue 364 R3：登入／READY 再確認成功時所有在途 human 行歸零。
        self.clear_human_lines();
        self.quiet.confirm_ready();
        self.deps.fence.with(|f| {
            f.quiet_active = false;
            f.probe_quiet_exempt = false;
            f.reconfirm_pending = false;
            f.active_epoch = self.generations.conn_epoch;
            f.fsm_gen = self.generations.fsm_gen;
        });
    }

    /// `SessionRequest::ReleaseDeadlineElapsed`：release 的首次期限（實時）已到。只作用在 T-1 等待（有 retired drain，
    /// 設計 §3.1.6）：對 release 的停止套用與自身期限計時器相同的 `mark_drain_timeout`（已逾時者冪等）。沒有 retired
    /// drain 的 release（自身 bridge 排空、開埠在途）沿用自身的 `DrainTimeout`，不受此通知影響。
    fn release_deadline_elapsed(
        &mut self,
        stop_id: StopId,
        deadline: std::time::Instant,
        now: Mono,
    ) -> Vec<Effect> {
        // SPEC-GAP 2：只結算身分與首次期限都相符、仍在等待的那一筆；重複或過期的通知（含已結束的 release 留下者，審查
        // P8-7bb9935-3）不產生效果。
        if self.release_wait_rt != Some((stop_id, deadline))
            || self.current_release_stop_id() != Some(stop_id)
        {
            return Vec::new();
        }
        if self.retired_drains.is_empty() {
            return Vec::new();
        }
        if let Some(stop) = &self.stop {
            if stop.kind != StopKind::Release {
                return Vec::new();
            }
            let (epoch, id) = (stop.epoch, stop.id);
            return self.mark_drain_timeout(epoch, id, now);
        }
        match &self.pending_open_stop {
            Some(pending) if pending.kind == StopKind::Release => {
                let (generation, id) = (pending.generation, pending.id);
                self.mark_drain_timeout(generation, id, now)
            }
            _ => Vec::new(),
        }
    }

    /// S2-PAR-wp510r 第 15 項（D1 iii＋T-1）：release 的首次期限已過、回過 DRAIN_STALLED，而剩下的只有 release 以
    /// `ClaimByIdForRelease` 認領且已是失敗終態的項目（別的來源留下的 CloseFailed 紀錄、關閉未確認而保留的作業）時，結束
    /// 停止待決：session 維持 stalled（state 與 drain 欄位不動），阻擋由帳本的 CloseFailed／未確認集合承擔，之後的 release
    /// 再次認領並依期限已過立即回 DRAIN_STALLED。對應 Python release 在作業 `done` 永不設定時等到期限、設 stall 後返回，
    /// 作業留在表內（`origin/main:sw_core/session_manager.py:3188-3204`、`:4320-4332`）。
    fn abandon_failed_claim_release(&mut self) {
        let Some(pending) = self.pending_open_stop.as_ref() else {
            return;
        };
        if pending.kind != StopKind::Release
            || !pending.stalled
            || pending.close_failed
            || !pending.waiters.is_empty()
            || self.retired_drains.is_empty()
            || !self.retired_drains.iter().all(|entry| {
                entry.by_id_claim
                    && !entry.safety_observed
                    && entry.receipt == RetiredReceipt::Failed
            })
            || self.open_real_path.is_some()
            || self.external_attach.is_some()
            || self.pending_attach.is_some()
            || matches!(&self.pending_commit, Some(PendingCommit::Attach { .. }))
        {
            return;
        }
        self.pending_open_stop = None;
        self.pending_release = None;
        self.retired_drains.retain(|entry| !entry.by_id_claim);
        self.publish_retired_drains();
    }

    fn mark_drain_timeout(&mut self, epoch: u64, stop_id: StopId, now: Mono) -> Vec<Effect> {
        let stalled_epoch = self.generations.bridge_generation;
        if let Some(stop) = &mut self.stop {
            if stop.epoch == epoch && stop.id == stop_id && !stop.stalled {
                stop.stalled = true;
                self.drain_stalled = true;
                self.drain_timeout_epoch = Some(stalled_epoch);
                // 首次期限：release、clear、bind 的等待者照既有錯誤碼回覆（Q2）。shutdown 不在期限回覆：Python 停止序在
                // drain 期限後仍等到整體期限（`shutdown_drain` 的 `job.done.wait`），回條在那之前到達仍算排空。
                if matches!(
                    stop.kind,
                    StopKind::Release | StopKind::Clear | StopKind::Bind
                ) {
                    let kind = stop.kind.clone();
                    let waiters: Vec<_> = stop.waiters.drain(..).collect();
                    let Some(response) = self.stalled_stop_reply(&kind, now) else {
                        return Vec::new();
                    };
                    return waiters
                        .into_iter()
                        .map(|waiter| Effect::Reply(waiter, Ok(response.clone())))
                        .collect();
                }
            }
            return Vec::new();
        }
        if let Some(pending) = &mut self.pending_open_stop {
            if pending.generation == epoch && pending.id == stop_id {
                pending.stalled = true;
                self.drain_stalled = true;
                self.drain_timeout_epoch = Some(stalled_epoch);
                if pending.kind == StopKind::Release {
                    let waiters: Vec<_> = pending.waiters.drain(..).collect();
                    let effects: Vec<Effect> = if waiters.is_empty() {
                        Vec::new()
                    } else {
                        let response = self.drain_stalled_reply(now);
                        waiters
                            .into_iter()
                            .map(|waiter| Effect::Reply(waiter, Ok(response.clone())))
                            .collect()
                    };
                    self.abandon_failed_claim_release();
                    return effects;
                }
                if matches!(pending.kind, StopKind::Clear | StopKind::Bind) {
                    // 開埠在途的 clear／bind 到首次期限仍未結算：同停止的期限回覆（Q2）。
                    let kind = pending.kind.clone();
                    let waiters: Vec<_> = pending.waiters.drain(..).collect();
                    let Some(response) = self.stalled_stop_reply(&kind, now) else {
                        return Vec::new();
                    };
                    return waiters
                        .into_iter()
                        .map(|waiter| Effect::Reply(waiter, Ok(response.clone())))
                        .collect();
                }
            }
        }
        Vec::new()
    }

    fn worker_stopped(&mut self, receipt: WorkerStoppedReceipt, now: Mono) -> Vec<Effect> {
        let mut effects = Vec::new();
        let matching_stop = self
            .stop
            .as_ref()
            .is_some_and(|stop| stop.id == receipt.stop_id && stop.epoch == receipt.epoch);
        if !matching_stop {
            let stale = self
                .retired_stops
                .iter()
                .position(|stop| stop.id == receipt.stop_id && stop.epoch == receipt.epoch)
                .and_then(|index| self.retired_stops.remove(index));
            if let Some(stale) = stale {
                self.apply_aborted_receipt(stale.aborted_op.as_ref(), &receipt, &mut effects);
            }
            append_receipt_warnings(&receipt, &mut effects, &self.profile.com);
            effects.extend(self.retired_drain_receipt(&receipt, now));
            return effects;
        }

        if !receipt.handle_closed {
            // wp510 第 13 項：正式 bridge 的 handle 關閉未確認，by_id 登記為未確認關閉（Python session drain 未取得安全
            // 回條即留在 `_draining_by_ids`，`origin/main:sw_core/session_manager.py:2775`、`:2918-2919`），所有開埠入口據此阻擋。
            self.deps
                .unconfirmed_closes
                .insert(&self.profile.device_by_id);
            let release_t1 = !self.retired_drains.is_empty()
                && self
                    .stop
                    .as_ref()
                    .is_some_and(|stop| stop.kind == StopKind::Release);
            if release_t1 {
                // 設計 §3.1.6「不改的部分」：自身 bridge 的不安全回條立即回 STALL 只限沒有帳本紀錄與 retired drain 的
                // 情形；同時有 retired drain 時依 Python 先找作業的順序（`:3104-3107`）採 T-1：不提前回覆、不改 drain
                // 欄位，由首次期限（`mark_drain_timeout`）回 DRAIN_STALLED（`:3188-3204`）。
                append_receipt_warnings(&receipt, &mut effects, &self.profile.com);
                if let Some(error) = receipt.close_error.as_ref() {
                    effects.push(Effect::Warn(format!(
                        "WARNING session {} UART handle 關閉失敗：{error:?}",
                        self.profile.com
                    )));
                }
                return effects;
            }
            let mut reply_waiters = Vec::new();
            let mut stop_kind = None;
            if let Some(stop) = &mut self.stop {
                stop.stalled = true;
                // 關閉未確認（D1 iii）：停止不會完成，release、clear、bind 的等待者立即照既有錯誤碼回覆（Q2；Python
                // `_await_drain` 遇不安全回條回 None）。shutdown 自己的停止與拔除、改指等停止（等待者只會是加入的 shutdown）
                // 照舊不回覆：manager 停止序以期限判為未排空（DR-4(b)）。
                if matches!(
                    stop.kind,
                    StopKind::Release | StopKind::Clear | StopKind::Bind
                ) {
                    stop_kind = Some(stop.kind.clone());
                    reply_waiters.extend(stop.waiters.drain(..));
                }
            }
            self.drain_stalled = true;
            self.drain_timeout_epoch = Some(self.generations.bridge_generation);
            append_receipt_warnings(&receipt, &mut effects, &self.profile.com);
            if let Some(error) = receipt.close_error.as_ref() {
                effects.push(Effect::Warn(format!(
                    "WARNING session {} UART handle 關閉失敗：{error:?}",
                    self.profile.com
                )));
            }
            if let Some(kind) = stop_kind {
                let response = self
                    .stalled_stop_reply(&kind, now)
                    .unwrap_or_else(|| self.drain_stalled_reply(now));
                effects.extend(
                    reply_waiters
                        .into_iter()
                        .map(|waiter| Effect::Reply(waiter, Ok(response.clone()))),
                );
            }
            return effects;
        }

        let stop = self.stop.take().expect("已確認的 stop op");
        self.apply_aborted_receipt(stop.aborted_op.as_ref(), &receipt, &mut effects);
        append_receipt_warnings(&receipt, &mut effects, &self.profile.com);
        self.retired_stops.push_back(RetiredStop {
            epoch: stop.epoch,
            id: stop.id,
            aborted_op: stop.aborted_op.clone(),
        });
        while self.retired_stops.len() > 32 {
            self.retired_stops.pop_front();
        }

        self.generations.conn_epoch = None;
        self.attached_real_path = None;
        self.foreground = None;
        self.side_ops.clear();
        self.console_count = 0;
        // C2：佇列已在 begin_stop 轉 RECOVERING 時沖刷並解除註冊；這裡只換新的佇列結構。
        self.queue = SessionQueue::new();
        self.abort_parked_command();
        self.clear_interactive();
        self.detach_captures();
        // Python detach 不清 boot quiet／READY reconfirm（只有 passthrough 重掛時 `reset_passthrough_boot_gate` 清）：
        // DUT reboot 期間 re-enumerate 的重插仍受 quiet 保護（#130）。fence 隨 epoch 失效，重開時依現況同步。
        // boot quiet／reconfirm 掛在 session 而非 bridge（Python `SessionRuntime.boot_quiet_until`；`_complete_drain`
        // 只 `reset_reprobe_progress`）：drain 不清，新 bridge adopt 時再推回 fence（審查 F63）。非同步 reboot 的
        // 證據等待同理（`_complete_drain` `:2884-2960` 不清 `boot_evidence_wait_until`），重掛後登入確認才清。
        self.login_run = None;
        self.foreground_reboot = false;
        self.deps.fence.with(|f| {
            f.active_epoch = None;
            f.frozen = true;
            f.quiet_active = false;
            f.probe_quiet_exempt = false;
            f.reconfirm_pending = false;
        });
        effects.push(Effect::Notify(ManagerNote::SessionDetached {
            sid: self.sid.clone(),
            reason: self.last_error.clone(),
        }));

        self.recovering = false;
        // 開埠在途時就建立的停止（`drain_opened_bridge`）期間，最後一次拔除之後裝置又插回。
        // BC-45（0.5.3）：一般拔除的排空（`from_open == false`）期間插回也算；改指與其他停止只看開埠在途建立的停止。
        let replugged = std::mem::take(&mut self.attach_seen_during_open_stop)
            && (stop.from_open
                || stop.post_kind.clone().unwrap_or(stop.kind.clone()) == StopKind::Removed)
            && self.device_present
            && !self.shutdown_requested;
        if matches!(stop.kind, StopKind::Release | StopKind::Shutdown) {
            effects.extend(self.await_observed_custody(now).1);
        }
        if matches!(stop.kind, StopKind::Release | StopKind::Shutdown)
            && !self.retired_drains.is_empty()
        {
            // 本 bridge 已確認關閉，但先前退休的 bridge 仍持有 handle（收斂規則）：release／shutdown 改等其回條
            // （`retired_drain_receipt`），沿用同一 stop id 與已排定的期限（`mark_drain_timeout`）。retired drain 已失敗時
            // 依 T-1 不立即回覆（設計 §3.1.6 第三處），由期限計時器回 STALL。
            self.pending_open_stop = Some(PendingOpenStop {
                id: stop.id,
                generation: stop.epoch,
                kind: stop.kind.clone(),
                waiters: stop.waiters,
                started: stop.started,
                stalled: stop.stalled,
                close_failed: false,
                already_released: stop.already_released,
                post_kind: None,
                release_source: None,
                custody_clear_token: None,
                custody_clear_closed: None,
            });
            if self
                .retired_drains
                .iter()
                .any(|entry| entry.receipt == RetiredReceipt::Failed)
            {
                effects.extend(self.pending_open_close_unconfirmed(now));
            }
            // 轉移等待對象（自身停止 → retired drain）時不清除 drain_stalled 與 epoch（設計 §3.1.3 收斂規則；P8-c4913ae-1）。
            return effects;
        }
        self.drain_stalled = false;
        // bind 在自動重試開埠期間已先記錄目標；舊 binding 的 Removed／Rebound 只能作為
        // drain 後事件，不能取代 bind 收尾，否則會在未提交新 by_id 時回覆成功。
        let pending_bind = stop.kind == StopKind::Bind && self.pending_bind.is_some();
        let kind = if pending_bind {
            StopKind::Bind
        } else if stop.kind == StopKind::Release {
            StopKind::Release
        } else {
            stop.post_kind.clone().unwrap_or(stop.kind.clone())
        };
        match kind {
            StopKind::Release => {
                if stop.already_released {
                    if self.release_persist_pending || self.release_row_unsaved {
                        effects.extend(
                            self.persist_release(
                                stop.waiters
                                    .into_iter()
                                    .map(|reply| (reply, true))
                                    .collect(),
                            ),
                        );
                    } else {
                        for reply in stop.waiters {
                            effects.extend(self.release_reply(reply, true, now));
                        }
                    }
                } else {
                    self.finish_release(now);
                    effects.extend(
                        self.persist_release(
                            stop.waiters
                                .into_iter()
                                .map(|reply| (reply, false))
                                .collect(),
                        ),
                    );
                }
            }
            StopKind::Shutdown => {
                self.set_state(SessionState::Detached, now);
                for waiter in stop.waiters {
                    effects.push(Effect::Reply(waiter, Ok(self.ok_session(now))));
                }
            }
            StopKind::Removed => {
                if replugged {
                    // BC-40（O3）：保留插回的裝置事實，收斂後接回（`resume_after_removal`）。
                    self.owe_reopen(OwedReopen::Reattach);
                } else {
                    self.device_present = false;
                    self.known_real_path = None;
                }
                self.set_last_error(Some("DEVICE_REMOVED".into()), None);
                self.set_state(SessionState::Detached, now);
                for waiter in stop.waiters {
                    effects.push(Effect::Reply(waiter, Ok(self.ok_session(now))));
                }
            }
            StopKind::Rebound => {
                self.set_last_error(Some("DEVICE_REBOUND_REQUIRED".into()), None);
                self.set_state(SessionState::Detached, now);
                let mut waiters = stop.waiters;
                effects.extend(self.reopen_known_device(SessionState::Detached, now));
                for waiter in waiters.drain(..) {
                    effects.push(Effect::Reply(waiter, Ok(self.ok_session(now))));
                }
            }
            StopKind::IoError if self.pending_auto_login => {
                self.set_last_error(None, None);
                self.recovering = true;
                self.set_state(SessionState::Recovering, now);
                for waiter in stop.waiters {
                    effects.push(Effect::Reply(
                        waiter,
                        Ok(self.session_recovering_reply(now)),
                    ));
                }
            }
            StopKind::IoError | StopKind::Recover | StopKind::Clear | StopKind::LoginFailed => {
                match kind {
                    StopKind::IoError => self.set_last_error(None, None),
                    StopKind::Clear => {
                        self.set_last_error(Some("CLEARED".into()), None);
                        // S1X-a-7（G15）：`_complete_drain` clear 收尾（`session_manager.py:2936-2949`）DETACHED＋
                        // `detached_at`（下方 `set_state` 自 RECOVERING 轉入時寫入）並重置 reprobe 進度。
                        self.reset_reprobe_for_lifecycle();
                    }
                    StopKind::LoginFailed => {}
                    _ => {}
                }
                self.set_state(SessionState::Detached, now);
                let open_effects = match kind {
                    StopKind::IoError => self.reopen_known_device(SessionState::Attaching, now),
                    StopKind::Recover => self.reopen_known_device(SessionState::Detached, now),
                    StopKind::Clear => self.request_reattach(now),
                    _ => Vec::new(),
                };
                effects.extend(open_effects);
                // Clear：Python `_complete_drain`（`session_manager.py:2939-2953`，S1X-a-7）裝置在場時於回應前即
                // `ATTACHING`＋`last_error=None`，不在場維持 DETACHED＋`CLEARED`；與無 worker 的
                // `finish_stop_without_worker` 同規則（裁決 D6，取代審查 F97）。
                if kind == StopKind::Clear && self.state == SessionState::Attaching {
                    self.set_last_error(None, None);
                }
                for waiter in stop.waiters {
                    effects.push(Effect::Reply(waiter, Ok(self.ok_session(now))));
                }
            }
            StopKind::Bind => {
                self.set_last_error(Some("REBOUND".into()), None);
                self.set_state(SessionState::Detached, now);
                if let Some(target) = self.pending_bind.take() {
                    let persist = std::mem::replace(&mut self.pending_bind_persist, false);
                    effects.extend(self.apply_bind(target, now, stop.waiters, persist));
                } else {
                    for waiter in stop.waiters {
                        effects.push(Effect::Reply(waiter, Ok(self.ok_session(now))));
                    }
                }
            }
        }
        if self.shutdown_requested
            && self.pending_commit.is_none()
            && self.pending_bind_commit.is_none()
            && self.attach_failed_commit.is_empty()
        {
            self.shutdown_complete = true;
        }
        effects
    }

    fn apply_aborted_receipt(
        &self,
        aborted_op: Option<&(OpId, String)>,
        receipt: &WorkerStoppedReceipt,
        effects: &mut Vec<Effect>,
    ) {
        let Some((op_id, cmd_id)) = aborted_op else {
            return;
        };
        let Some(record) = self.deps.registry.get_meta(cmd_id) else {
            return;
        };
        let terminal = record.get("done_at").is_some_and(|value| !value.is_null())
            || matches!(
                record.get("status").and_then(PyValue::as_str),
                Some("done" | "error" | "canceled" | crate::arbiter::PENDING_HUMAN_STATUS)
            );
        if terminal {
            // issue 419：已取消的命令由 worker 收尾登記終結，照樣結算在途指標（`complete` 不改寫 canceled 紀錄，
            // 只移除指向它的指標；重複結算無副作用），否則 pending 永久多算 1。其他終態已由其完成者結算。
            if record.get("status").and_then(PyValue::as_str) == Some("canceled") {
                self.deps.registry.complete(
                    cmd_id,
                    CmdOutcome::Aborted(crate::arbiter::AbortClass::NotSubmitted),
                    &self.wall_iso(),
                );
            }
            return;
        }
        let op_ledger = receipt.ledger.ops.get(op_id);
        let confirmed_bytes = op_ledger.map_or(0, |op| op.confirmed_bytes);
        let class = if confirmed_bytes > 0 {
            crate::arbiter::AbortClass::InFlight
        } else if op_ledger.is_some_and(|op| op.unknown) {
            crate::arbiter::AbortClass::Unknown
        } else {
            crate::arbiter::AbortClass::NotSubmitted
        };
        self.deps
            .registry
            .complete(cmd_id, CmdOutcome::Aborted(class), &self.wall_iso());
        if confirmed_bytes > 0 {
            let payload_len = self.deps.registry.command_len(cmd_id).map(|len| len + 1);
            let mut meta = PyDict::new();
            meta.insert("event", PyValue::from("command_aborted_in_flight"));
            meta.insert("confirmed_tx_bytes", py_int(confirmed_bytes as i128));
            meta.insert(
                "tx_outcome",
                // Python `_map_aborted_result`：帳本 unknown 優先於 complete／partial。
                PyValue::from(if op_ledger.is_some_and(|op| op.unknown) {
                    "unknown"
                } else if payload_len == Some(confirmed_bytes) {
                    "complete"
                } else {
                    "partial"
                }),
            );
            // op runner 可能已於 `map_send_failure` 寫出同一筆（回條與 OpFinished 先後不定）：只寫一次。
            if self.deps.registry.claim_abort_meta(cmd_id) {
                effects.push(Effect::WalMeta {
                    cmd_id: Some(cmd_id.clone()),
                    meta,
                });
            }
        }
    }

    /// clear 收尾的重新 attach：裝置在線時 ATTACHING 並交 manager 再解析（`Effect::Reattach`），
    /// 不在線（或 shutdown 中）維持 DETACHED。
    fn request_reattach(&mut self, now: Mono) -> Vec<Effect> {
        let by_id = self.profile.device_by_id.clone();
        let real_path = match self.known_real_path.clone() {
            Some(path) if self.device_present && !self.shutdown_requested && !by_id.is_empty() => {
                path
            }
            _ => {
                self.set_state(SessionState::Detached, now);
                return Vec::new();
            }
        };
        self.open_real_path = None;
        self.reattach_pending = true;
        self.set_state(SessionState::Attaching, now);
        vec![Effect::Reattach { by_id, real_path }]
    }

    /// 以已知路徑重新開埠（Python `_complete_drain`／`_spawn_attach` finally 的再 attach）。`blocked_state`：by_id 的
    /// 關閉未確認時不開埠，session 停在 Python 於 `_spawn_attach` 前已寫入的狀態（`_spawn_attach` 早退，
    /// `origin/main:sw_core/session_manager.py:4113-4114`；io_error 收尾為 ATTACHING、recover 收尾維持 DETACHED，
    /// `:2936-2988`；attach worker finally 的重試不再 spawn，`:4126-4145`）。
    fn reopen_known_device(&mut self, blocked_state: SessionState, now: Mono) -> Vec<Effect> {
        if self.shutdown_requested || !self.device_present {
            self.set_state(SessionState::Detached, now);
            return Vec::new();
        }
        let Some(real_path) = self.known_real_path.clone() else {
            self.set_state(SessionState::Detached, now);
            return Vec::new();
        };
        if self.close_unconfirmed() {
            self.set_state(blocked_state, now);
            return Vec::new();
        }
        self.generations.fsm_gen = self.generations.fsm_gen.saturating_add(1);
        self.open_generation = self.generations.fsm_gen;
        self.open_real_path = Some(real_path.clone());
        self.set_state(SessionState::Attaching, now);
        vec![Effect::OpenBridge {
            dev: DevicePath(real_path),
            cfg: self.serial_config(),
            precheck_holders: false,
            password_regex: self.password_regex.clone(),
            unlock_env: self.profile.template.console_unlock_env.clone(),
        }]
    }

    fn finish_release(&mut self, now: Mono) {
        let (source, reason) = self
            .pending_release
            .as_ref()
            .map(|release| (release.source.clone(), release.reason.clone()))
            .unwrap_or_else(|| ("cli".into(), PyValue::Null));
        self.released_by = Some(source);
        self.released_at = Some(self.wall_iso());
        self.released_reason = reason;
        // 還原的釋出還沒有解除（bind 逾時停在 RECOVERING）就再次 release：釋出者照這一次，保護的 `by_id` 不變。
        if let Some(by_id) = self.restored_release.take().map(|row| row.by_id) {
            self.restored_release = Some(ReleasedRow { by_id, ..self.released_row() });
        }
        self.set_last_error(Some("RELEASED".into()), None);
        // S1X-a-7（G15）：比照 0.3.2 release 更新 `detached_at` 並重置 reprobe 進度——drain 收尾
        // `_complete_drain` `session_manager.py:2925-2927`；無 bridge／開埠在途經 `_detach_session_locked`
        // `:2705-2707`。`set_state` 只在轉入 DETACHED 時寫 `detached_at`，RELEASED 須在此收尾寫入。呼叫端皆為
        // 非 RELEASED 的首次 release；已 RELEASED 的冪等 release 不經此處，不刷新 provenance。
        self.detached_at = Some(self.wall_iso());
        self.reset_reprobe_for_lifecycle();
        self.drain_stalled = false;
        self.set_state(SessionState::Released, now);
        // issue 329（BC-39 L3）：保留的 console 顯示一行說明（已 RELEASED 的冪等 release 不經此處、不重送）。
        self.notify_released_consoles();
    }

    // -----------------------------------------------------------------------
    // P5-T14：命令執行（出列 execute-time gate、OpFinished 結算）、agent Interactive Lease、
    // recover／force recover、reboot recovery、self-test、background／agent log capture。
    // -----------------------------------------------------------------------

    /// `to_public_dict` 的 console 三欄（07 Task 10 Step 3 第 3 點）：有 bridge 時 console 數＝哨兵計數＋human
    /// console；無 bridge 時為保留的 console 數。`vtty` 取 D-20 快取，無快取且無 bridge 時取保留 console 的 primary。
    /// `console_endpoint` 只在 TCP console 後端或有端點時輸出（PTY 後端不輸出）。
    fn public_console_count(&self) -> usize {
        // Python `len(bridge.list_consoles())` 含 internal 哨兵；`console_count` 為 06 測試替身的哨兵計數。
        // issue 416：清理程序移除、仍在結算佇列的 console 不計入 console_count。
        let consoles = self.human.consoles.len() - self.hidden_console_count();
        if self.generations.conn_epoch.is_some() {
            self.console_count + consoles
        } else {
            consoles
        }
    }

    fn public_ctx(&self) -> PublicCtx {
        let vtty = self.human.vtty_cache.clone().or_else(|| {
            if self.generations.conn_epoch.is_some() {
                return None;
            }
            self.human
                .primary_client_id
                .as_ref()
                .and_then(|p| self.human.consoles.get(p))
                .map(|c| c.vtty.clone())
        });
        PublicCtx {
            console_count: self.public_console_count() as i128,
            vtty,
            // Python `if console_endpoint is not None or not _pty_available()`：TCP 後端恆輸出（無端點為 null）。
            console_endpoint: (self.human.tcp_console || self.human.console_endpoint.is_some())
                .then(|| self.human.console_endpoint.clone()),
        }
    }

    /// parity #56：記下 tick 還原 hold 期間提交的 interactive 模式命令（Python 於執行時發現 post-close 仍在而拒絕）。
    fn note_tick_close_interactive(&mut self, queued: &crate::arbiter::QueuedCommand) {
        if self.tick_close_hold.is_some() && normalized_mode(&queued.req.mode) == "interactive" {
            self.tick_close_interactive.insert(queued.cmd_id.clone());
        }
    }

    fn session_value(&self, now: Mono) -> PyValue {
        PyValue::Dict(self.session_dict(now))
    }

    fn session_dict(&self, now: Mono) -> PyDict {
        self.public(now, &self.public_ctx())
    }

    fn selector_error(&self, code: &str) -> PyDict {
        pydict! {
            "ok" => false,
            "error_code" => code,
            "selector" => self.profile.com.clone(),
        }
    }

    /// `_lease_context`：固定保留 4 個 LeaseContext 鍵（02 §6.2）；reprobe 對 peer／owner 的額外判定不改輸出形狀。
    fn lease_ctx(&self) -> Vec<(&'static str, PyValue)> {
        // P6 Task 7：`_lease_context`（human_active 依最近 raw 鍵入，#53）。
        let ctx = self.lease_context_now(self.now_cache);
        [
            "interactive_owner",
            "human_attached",
            "human_active",
            "recovery_mode",
        ]
        .into_iter()
        .map(|k| (k, ctx.get(k).cloned().unwrap_or(PyValue::Null)))
        .collect()
    }

    fn extend_pairs(out: &mut PyDict, pairs: Vec<(&'static str, PyValue)>) {
        for (key, value) in pairs {
            out.insert(key, value);
        }
    }

    // ---------------- lease ----------------

    /// 開新 lease：owner_gen 遞增（舊 LeaseOwner job 由 fence `OwnerMismatch` 撤銷）。
    fn open_lease(&mut self, owner: &str, timeout_s: f64, recovery_mode: bool, now: Mono) -> String {
        self.open_lease_with_tcp_mirror(owner, timeout_s, recovery_mode, now, None)
    }

    /// 開啟保留的 lease；TCP mirror 沿用原 client lifetime，LeaseIndex 仍在 Reply 前發布。
    fn open_lease_with_tcp_mirror(
        &mut self,
        owner: &str,
        timeout_s: f64,
        recovery_mode: bool,
        now: Mono,
        mirror_client_lifetime: Option<u64>,
    ) -> String {
        // 既有授權路徑重授仍登記的 TCP client 時清除撤權；marker 仍只取呼叫端傳入值。
        self.clear_tcp_mirror_revocation_for_human_owner(owner);
        let id = self.next_uuid();
        let mut lease = InteractiveLease::new(
            id.clone(),
            owner.to_string(),
            self.wall_iso(),
            timeout_s,
            now,
            recovery_mode,
        );
        lease.mirror_client_lifetime = mirror_client_lifetime;
        // issue 419：以新 lease 取代仍存在的舊 lease（可信 human 的 interactive 命令，B7／B8）時，一併移除舊 id
        // 的全域索引（不留 tombstone，舊 id 之後回 INTERACTIVE_NOT_FOUND）。
        if let Some(replaced) = self.lease.replace(lease) {
            self.lease_index(LeaseIndexOp::Remove {
                interactive_id: replaced.interactive_id,
            });
        }
        self.bump_owner_gen();
        // P6：`_open_interactive_locked` → `bridge.set_interactive_owner(owner)`；全域 LeaseIndex 先於 Reply（07 Task 7）。
        self.human_set_owner(Some(owner));
        let index = if mirror_client_lifetime.is_some() {
            LeaseIndexOp::InsertTcpMirror { interactive_id: id.clone() }
        } else {
            LeaseIndexOp::Insert { interactive_id: id.clone() }
        };
        self.lease_index(index);
        id
    }

    fn bump_owner_gen(&mut self) {
        self.generations.owner_gen = self.generations.owner_gen.saturating_add(1);
        self.deps
            .fence
            .with(|f| f.owner_gen = self.generations.owner_gen);
    }

    /// 關閉目前 lease；`expired` 時留 tombstone（`keep_tombstone=True`）。P6：stash 還原與 PostClose（`lease_p6.rs`）。
    fn close_lease(&mut self, expired: bool) {
        self.close_lease_p6(expired);
    }

    /// drain Phase 1：關閉 lease、丟棄 stash（不回放；ownership 由 `human_phase1` 重設）。
    fn clear_interactive(&mut self) {
        self.clear_interactive_p6();
    }

    /// `_refresh_interactive_locked`（P6：human peer grace 與 owner 檢查，`lease_p6.rs`）。
    fn refresh_lease(&mut self, now: Mono) {
        self.refresh_lease_p6(now);
    }

    fn lease_expiry_timer(&self) -> Option<Effect> {
        self.lease
            .as_ref()
            .filter(|l| !l.is_human())
            .map(|lease| Effect::Schedule {
                at: lease.deadline(),
                ev: TimerEvent::LeaseExpiry {
                    lease_id: lease.interactive_id.clone(),
                    deadline: lease.deadline(),
                },
            })
    }

    fn interactive_open(
        &mut self,
        owner: String,
        timeout_s: f64,
        command: String,
        allow_attached: bool,
        reply: Reply,
        now: Mono,
    ) -> Vec<Effect> {
        // issue 325（BC-38 R3、R4）：reboot 恢復的被動等待段（沒有 login run）帶 allow_attached 走 boot_interrupt 救援
        // 判定；其他 RECOVERING 與 human owner（R9）照舊回 SESSION_RECOVERING。
        if self.state == SessionState::Recovering
            && !(allow_attached && !owner.starts_with("human:") && self.reboot_passive_wait())
        {
            return vec![Effect::Reply(
                reply,
                Ok(self.selector_error("SESSION_RECOVERING")),
            )];
        }
        if self.state == SessionState::Flashing {
            return vec![Effect::Reply(
                reply,
                Ok(self.selector_error("FLASHING_BUSY")),
            )];
        }
        if self.generations.conn_epoch.is_none() {
            return vec![Effect::Reply(
                reply,
                Ok(self.selector_error("SESSION_NOT_READY")),
            )];
        }
        if matches!(self.state, SessionState::Attached | SessionState::Ready) && self.login_run.is_some() {
            // 救援 interactive lease 與 READY 確認途中的一般 lease（issue 485）都不能在 readiness run 中改變 owner 或排入另一條
            // UART TX。
            return vec![Effect::Reply(reply, Ok(self.busy_reply()))];
        }
        // issue 364 R7：human 行在途時不開 agent lease（零 TX）；S5：卡住時放行，照下方既有分支處理。
        if self.human_gate_refuses_interactive_open(now) {
            return vec![Effect::Reply(reply, Ok(self.human_line_busy_reply()))];
        }
        // P6 Task 7：READY／ATTACHED 分支（human lease、soft preempt stash、救援、#56）見 `lease_p6.rs`。
        let result = match self.interactive_open_branches(&owner, timeout_s, allow_attached, now) {
            Ok(result) => result,
            Err(refused) => return vec![Effect::Reply(reply, Ok(refused))],
        };
        let interactive_id = self
            .lease
            .as_ref()
            .map(|lease| lease.interactive_id.clone())
            .unwrap_or_default();
        let mut effects = vec![Effect::Notify(ManagerNote::InteractiveOpened {
            sid: self.sid.clone(),
            interactive_id,
        })];
        effects.extend(self.lease_expiry_timer());
        if command.is_empty() || self.foreground.is_some() {
            effects.push(Effect::Reply(reply, Ok(result)));
            return effects;
        }
        let grant = self.new_grant(None);
        self.pending_ops
            .insert(grant.op_id, PendingOp::InteractiveOpen { reply, result });
        self.foreground = Some(grant.clone());
        effects.push(Effect::StartOp {
            grant,
            spec: OpSpec::InteractiveOpenCmd {
                command,
                owner,
                human_tx: false,
                secret_tx: None,
            },
        });
        effects
    }

    /// issue 418：救援鍵專用的 op id（Python 救援鍵固定以 `system:recover` 送出，與命令的撤銷無關）。與命令 op
    /// 共用計數器以免撞號；不經 `new_grant`（救援鍵不是新的前景 op，不撤銷回放授權）。同一命令 op 重複詢問時沿用
    /// 已配發者；先清掉命令 op 已不在途的舊項目（drain／重連移除的 op 不會再收到 `OpFinished` 結算）。
    fn recovery_op_for(&mut self, op_id: OpId) -> OpId {
        let pending = &self.pending_ops;
        self.recovery_ops
            .retain(|parent, _| pending.contains_key(parent));
        if let Some(rescue) = self.recovery_ops.get(&op_id) {
            return *rescue;
        }
        self.next_op_id = self.next_op_id.saturating_add(1);
        let rescue = OpId(self.next_op_id);
        self.recovery_ops.insert(op_id, rescue);
        rescue
    }

    /// 命令 op 結算時一併結算其救援 op（issue 418）。
    fn push_settle(effects: &mut Vec<Effect>, epoch: u64, op_id: OpId, rescue_op: Option<OpId>) {
        effects.push(Effect::SettleTx { epoch, op_id });
        if let Some(rescue) = rescue_op {
            effects.push(Effect::SettleTx {
                epoch,
                op_id: rescue,
            });
        }
    }

    fn new_grant(&mut self, cmd_id: Option<String>) -> OpGrant {
        // 07 D-22(4)：任一前景 op 取得 ownership 前先撤銷回放授權。
        self.revoke_replay();
        self.next_op_id = self.next_op_id.saturating_add(1);
        OpGrant {
            op_id: OpId(self.next_op_id),
            epoch: self.generations.conn_epoch.unwrap_or_default(),
            owner_gen: self.generations.owner_gen,
            fsm_gen: self.generations.fsm_gen,
            cmd_id,
        }
    }

    fn lease_lookup_error(&self, interactive_id: &str) -> PyDict {
        let code = if self.tombstones.status_of(interactive_id) == Some("expired") {
            "INTERACTIVE_EXPIRED"
        } else {
            "INTERACTIVE_NOT_FOUND"
        };
        pydict! { "ok" => false, "error_code" => code, "interactive_id" => interactive_id }
    }

    fn lease_matches(&self, interactive_id: &str) -> bool {
        self.lease
            .as_ref()
            .is_some_and(|lease| lease.interactive_id == interactive_id)
    }

    fn interactive_send(
        &mut self,
        interactive_id: String,
        data: &str,
        encoding: &str,
        reply: Reply,
        now: Mono,
    ) -> Vec<Effect> {
        if !self.lease_matches(&interactive_id) {
            return vec![Effect::Reply(
                reply,
                Ok(self.lease_lookup_error(&interactive_id)),
            )];
        }
        let id = interactive_id.as_str();
        let expired = self
            .lease
            .as_ref()
            .is_some_and(|lease| !lease.is_human() && lease.expired(now));
        if expired {
            self.close_lease(true);
            return vec![Effect::Reply(
                reply,
                Ok(
                    pydict! { "ok" => false, "error_code" => "INTERACTIVE_EXPIRED", "interactive_id" => id },
                ),
            )];
        }
        let code = if self.generations.conn_epoch.is_none() {
            Some("SESSION_NOT_READY")
        } else if self.state == SessionState::Flashing {
            Some("FLASHING_BUSY")
        } else if self.fg_slot_busy() {
            // Python `foreground_busy or _foreground_operation is not None`；P6 另計 replay hold（D-22(2)）。
            Some("SESSION_BUSY")
        } else {
            None
        };
        if let Some(code) = code {
            return vec![Effect::Reply(
                reply,
                Ok(pydict! { "ok" => false, "error_code" => code, "interactive_id" => id }),
            )];
        }
        let payload = match encode_interactive_payload(data, encoding) {
            Ok(payload) => payload,
            Err(error) => return vec![Effect::Reply(reply, Err(error))],
        };
        if let Some(result) = self.flash_silent_interactive_send(id, payload.len(), now) {
            return vec![Effect::Reply(reply, Ok(result))];
        }
        let owner = self
            .lease
            .as_ref()
            .map(|lease| lease.owner.clone())
            .unwrap_or_default();
        let grant = self.new_grant(None);
        self.pending_ops.insert(
            grant.op_id,
            PendingOp::InteractiveSend {
                reply,
                interactive_id: interactive_id.clone(),
            },
        );
        self.foreground = Some(grant.clone());
        vec![Effect::StartOp {
            grant,
            spec: OpSpec::InteractiveSend { payload, owner },
        }]
    }

    fn interactive_status(
        &mut self,
        interactive_id: &str,
        screen_chars: i128,
        now: Mono,
    ) -> PyDict {
        if !self.lease_matches(interactive_id) {
            return self.lease_lookup_error(interactive_id);
        }
        if self.generations.conn_epoch.is_none() {
            return pydict! { "ok" => false, "error_code" => "SESSION_NOT_READY", "interactive_id" => interactive_id };
        }
        if self
            .lease
            .as_ref()
            .is_some_and(|lease| !lease.is_human() && lease.expired(now))
        {
            self.close_lease(true);
            return pydict! { "ok" => false, "error_code" => "INTERACTIVE_EXPIRED", "interactive_id" => interactive_id };
        }
        let lease = self.lease.as_mut().expect("已確認 lease");
        lease.touch(now);
        let (owner, status, recovery_mode) =
            (lease.owner.clone(), lease.status, lease.recovery_mode);
        // 增補 #19：Python `rx_tail(screen_chars)` 即 `text[-n:]`。
        let screen = clean_text(&self.deps.rx.tail_py(screen_chars));
        pydict! {
            "ok" => true,
            "interactive_id" => interactive_id,
            "owner" => owner,
            "status" => status,
            "recovery_mode" => recovery_mode,
            "screen" => screen,
            "session" => self.session_value(now),
        }
    }

    fn interactive_close(&mut self, interactive_id: &str) -> PyDict {
        if !self.lease_matches(interactive_id) {
            return self.lease_lookup_error(interactive_id);
        }
        if let Some(lease) = self.lease.as_ref().cloned() {
            self.mark_tcp_mirror_revoked_for_lease(&lease);
        }
        self.close_lease(false);
        pydict! { "ok" => true, "interactive_id" => interactive_id }
    }

    // ---------------- 出列與 execute-time gate ----------------

    /// 05 §5.1 execute-time 順序（completion regex → FLASHING → 非 READY → gate → recovering → lease）。
    fn execute_time_reject(&mut self, command: &QueuedCommand, now: Mono) -> Option<PyDict> {
        self.execute_time_gate_reject(command, now)
            .or_else(|| self.execute_time_lease_reject(command, now))
    }

    /// execute-time 順序前段（completion regex → FLASHING → 非 READY → gate → recovering）。
    fn execute_time_gate_reject(&mut self, command: &QueuedCommand, now: Mono) -> Option<PyDict> {
        // 與 RPC、admission 共用同一份編譯結果（計畫 C2：`--completion-regex` 每筆命令編一次）。
        if !command
            .req
            .completion_regex
            .as_ref()
            .map_or(true, |pattern| pattern.valid_completion())
        {
            return Some(pydict! { "ok" => false, "error_code" => "INVALID_COMPLETION_REGEX" });
        }
        if self.state == SessionState::Flashing {
            return Some(self.selector_error("FLASHING_BUSY"));
        }
        if self.state != SessionState::Ready || self.generations.conn_epoch.is_none() {
            return Some(pydict! { "ok" => false, "error_code" => "SESSION_NOT_READY" });
        }
        // DF-02／OD-74（rulings s2 D5）：可信 human＝RPC 依原始 source 判定的 `trusted_human` OR line editor 的
        // HumanConsole；永不看 `source` 字首（Python `session_manager.py:6549`，RPC 一律帶明確布林）。
        // quiet gate 與下方 lease 判斷共用此結果（`:6573-6588`）。
        let human = command.req.is_trusted_human();
        if !human && !self.is_passthrough() {
            // `_agent_gate_reject_locked`＋SC-03（execute 層）；expire 翻轉時同步 fence。
            let was_failed = self.quiet.failed;
            let reject = self.agent_execute_gate_reject(now);
            if !was_failed && self.quiet.failed {
                self.deps.fence.with(|f| f.reconfirm_pending = false);
            }
            if let Some(out) = reject {
                return Some(out);
            }
        }
        if self.recovering {
            return Some(pydict! { "ok" => false, "error_code" => "SESSION_RECOVERING" });
        }
        None
    }

    /// execute 層的 agent quiet gate（`_agent_gate_reject_locked`＋SC-03）。issue 325（BC-38 R7，V053-f8730cc-3）：
    /// boot_interrupt lease 期間 READY 再確認的期限暫停，只依目前狀態判定、不落有界化終態。
    fn agent_execute_gate_reject(&mut self, now: Mono) -> Option<PyDict> {
        if self.boot_lease_holds() {
            crate::quiet_gate::execute_gate_reject_without_expiry(
                &self.quiet,
                &self.profile.com,
                now,
            )
        } else {
            crate::quiet_gate::execute_gate_reject(&mut self.quiet, &self.profile.com, now)
        }
    }

    /// execute-time 順序的 lease 段（`_refresh_interactive_locked` → 非 interactive 遇 lease：agent 遇 human lease 放行）。
    fn execute_time_lease_reject(&mut self, command: &QueuedCommand, now: Mono) -> Option<PyDict> {
        let mode = command.req.execution_mode();
        // 與 `execute_time_gate_reject` 共用可信 human 判定（OD-74、rulings s2 D5；Python `session_manager.py:6573-6588`
        // 的 quiet gate 與 lease 判斷同一個 `human`）：RPC 的 `trusted_human` OR HumanConsole，永不看 `source` 字首。
        let human = command.req.is_trusted_human();
        self.refresh_lease(now);
        if let Some(lease) = self.lease.as_ref() {
            if mode != "interactive" && !(!human && lease.is_human()) && !self.is_line_awaited_by_lease_owner(&command.req) {
                let mut out = pydict! { "ok" => false, "error_code" => "SESSION_INTERACTIVE_BUSY" };
                out.insert(
                    "interactive_session_id",
                    PyValue::from(lease.interactive_id.clone()),
                );
                // issue 503（R7b）：console 打的整行以 SESSION_INTERACTIVE_BUSY 結束，板子上若還留著他先前直接送出的前半行，提醒他。
                if let SubmitOrigin::HumanConsole { client_id } = &command.req.origin {
                    let client_id = client_id.clone();
                    let mut fx = Vec::new();
                    self.notify_unsent_input(&client_id, &mut fx);
                    self.fx_buf.extend(fx);
                }
                return Some(out);
            }
        }
        None
    }

    /// 出列並啟動下一筆命令。issue 355：出列時惰性結束過期 lease 會走到回放點，孤兒整行由此提交而重入；命令啟動鎖
    /// 不可重入，內層只留在佇列，由外層同一輪（或下一次出列）處理。
    ///
    /// issue 325（BC-38 R7）：boot_interrupt lease 結束後還沒做的評估一律先於出列——板子停在 bootloader 時沖刷佇列，不把
    /// 排隊的命令送進去。所有出列入口（op 結束、READY recover 結束、新命令）都經過這裡。
    /// 已過期而還沒被 Tick 收回的 lease 先在這裡結束，否則要到出列途中才惰性到期，評估就落在命令之後。
    fn start_next(&mut self, now: Mono) -> Vec<Effect> {
        if self.boot_interrupt_lease_active()
            && self.lease.as_ref().is_some_and(|lease| lease.expired(now))
        {
            self.refresh_lease(now);
        }
        self.resume_after_boot_lease(now);
        if std::mem::replace(&mut self.start_next_active, true) {
            return Vec::new();
        }
        let effects = self.start_next_locked(now);
        self.start_next_active = false;
        effects
    }

    fn start_next_locked(&mut self, now: Mono) -> Vec<Effect> {
        let fence = self.deps.fence.clone();
        let _start_gate = fence.lock_command_start();
        let mut effects = Vec::new();
        if fence.shutdown_started_published() {
            self.flush_shutdown_queue();
            return effects;
        }
        // DF-21／OD-37：有效的 READY Recover 在途時先保留佇列，避免其他前景操作提前結算它。
        if self.ready_recover_queue_barrier_active() {
            return effects;
        }
        // P8 Task 6（審查 P8X-7af8adc-1）：file transfer 占用前景槽時照常出列並以 SESSION_BUSY 結束，不延後。
        if self.state == SessionState::Ready && self.file_transfer_in_foreground() {
            self.reject_queued_during_file_transfer(now);
            return effects;
        }
        // 增補 #26：回放保留（07 D-22）期間同樣不出列。
        if self.fg_slot_busy() || self.state != SessionState::Ready {
            return effects;
        }
        // issue 355（O10）：出列之前先丟棄已逾時的孤兒整行；到期計時還沒處理時也絕不執行過期的整行。
        self.drop_stale_orphan_lines(now, &mut effects);
        loop {
            let (mut command, was_parked) = if let Some(parked) = self.replay_parked.take() {
                if self.parked_terminal(&parked.cmd_id) {
                    // 已取消（Python `revoke_tx_op` 使其零 TX）：仍須結算 `mark_running` 登記的在途指標，
                    // 否則 canceled＋in_flight 永久占用 pending 額度（sol P6-e9b5c61-2）。
                    self.settle_parked_terminal(&parked.cmd_id);
                    continue;
                }
                // issue 364 R4／R5（審查 F02）：回放本身的 human TX 可能已開啟 human 行（R1）。停放的命令尚未有任何
                // TX，此時 human 行在途就撤回 running、以原排序鍵放回佇列，交由下一輪的閘門判定登記等待
                // （accepted、started_at=null），開閘後依 arbiter 既有排序出列。
                if !parked.req.is_trusted_human()
                    && self.human_line_in_flight(now)
                    && self.deps.registry.revert_running_to_accepted(&parked.cmd_id)
                {
                    self.queue.push(parked, &self.deps.registry);
                    continue;
                }
                (parked, true)
            } else {
                // issue 364 R4／R5：human 行在途時 agent 命令留在佇列；可信 human 輸入不受管。
                let command = if self.human_gate_blocks_start(now) {
                    self.queue.pop_first_matching(|command| command.req.is_trusted_human())
                } else {
                    self.queue.pop()
                };
                let Some(command) = command else {
                    return effects;
                };
                if matches!(
                    self.deps
                        .registry
                        .mark_running(&command.cmd_id, &self.wall_iso()),
                    RunDecision::Skip
                ) {
                    continue;
                }
                self.human_gate_dequeued(&command.cmd_id, now, &mut effects);
                (command, false)
            };
            if command.req.is_trusted_human() {
                let secret_tx = command
                    .req
                    .secret_tx
                    .get_or_insert_with(Default::default);
                if secret_tx.window_snapshot.is_none() {
                    secret_tx.window_snapshot =
                        Some(self.deps.rx.human_password_window_snapshot());
                }
            }
            if !was_parked {
                if let Some(reject) = self.execute_time_reject(&command, now) {
                    self.deps.registry.complete(
                        &command.cmd_id,
                        CmdOutcome::Result(reject),
                        &self.wall_iso(),
                    );
                    continue;
                }
                if self.fg_slot_busy() {
                    // 執行期 refresh 惰性結束過期 lease 並建立回放 hold：回放先上 UART（Python `post.execute()`），
                    // 命令於 hold 結算後送出，不讓本命令的 `command_fg_begin` 撤銷剛建立的回放。
                    self.replay_parked = Some(command);
                    return effects;
                }
            }
            let mode = command.req.execution_mode().to_string();
            // issue 419（BC-35）：interactive 命令不得搶走既有 lease。判斷放在停放與非停放合流之後（停放者跳過了
            // execute-time 判斷）、終結 background capture 與開始前景之前（被拒的命令零 TX、不動其他狀態）。tick
            // 到期還原期間提交者（#56）照舊由下方既有判斷回 busy。
            let mut opened_lease = None;
            if mode == "interactive" && !self.tick_close_interactive.contains(&command.cmd_id) {
                let timeout = command
                    .req
                    .timeout_s
                    .max(self.profile.template.hard_timeout_s);
                match self.interactive_command_lease(&command.req, timeout, now) {
                    InteractiveCommandLease::Opened(id) => opened_lease = Some(id),
                    InteractiveCommandLease::HumanOpen => {}
                    InteractiveCommandLease::Refused(refused) => {
                        self.deps.registry.complete(
                            &command.cmd_id,
                            CmdOutcome::Result(refused),
                            &self.wall_iso(),
                        );
                        continue;
                    }
                    InteractiveCommandLease::Park => {
                        self.replay_parked = Some(command);
                        return effects;
                    }
                }
            }
            if mode != "interactive" {
                self.tick_close_interactive.remove(&command.cmd_id);
            }
            let grant_cmd = Some(command.cmd_id.clone());
            if mode == "interactive" && self.tick_close_interactive.remove(&command.cmd_id) {
                // Python `_execute_command_inner`：`session_id in _interactive_post_close` → SESSION_INTERACTIVE_BUSY。
                self.deps.registry.complete(
                    &command.cmd_id,
                    CmdOutcome::Result(
                        pydict! { "ok" => false, "error_code" => "SESSION_INTERACTIVE_BUSY" },
                    ),
                    &self.wall_iso(),
                );
                continue;
            }
            // #45 D-44／issue 462：同 session 的下一筆命令（不論模式）真正開始前，終結既有擷取。放在所有開始前的
            // 拒絕之後、`create_background_capture` 與任何 TX 之前：開始前被拒者不動先前的擷取；新命令的回顯與之後
            // 的輸出不進舊擷取。每個 session 因此同時最多一份 active，全域 64 份上限才能淘汰已結束者。
            for id in self.background_cmd_ids.clone() {
                if let Some(capture) = self.background.get_mut(&id) {
                    capture.force_finalize();
                }
                self.sync_bg(&id);
            }
            // issue 355（O10）：從這裡起視為開始執行，之後照一般 human 命令處理，不再有孤兒紀錄。
            self.orphan_line_started(&command.cmd_id);
            if mode == "interactive" {
                // Python 先 `_begin_foreground_operation_locked`（關 admission）再 `_open_interactive_locked`：
                // admission 已關時 human owner 只記為 pending，不會搶走現有 raw owner。
                // WP6-1：同時保存請求的可信標記與來源快照（OD-74）。
                self.command_fg_begin_req(&command.req, true);
                let timeout = command
                    .req
                    .timeout_s
                    .max(self.profile.template.hard_timeout_s);
                // agent 的 lease 已由 `interactive_command_lease` 開好（issue 419）；可信 human 照舊在此換開。
                let lease_id = match opened_lease.take() {
                    Some(id) => id,
                    None => {
                        let id = self.open_lease(&command.req.source, timeout, false, now);
                        if let Some(lease) = self.lease.as_mut() {
                            lease.for_running_program = true;
                        }
                        id
                    }
                };
                effects.push(Effect::Notify(ManagerNote::InteractiveOpened {
                    sid: self.sid.clone(),
                    interactive_id: lease_id.clone(),
                }));
                effects.extend(self.lease_expiry_timer());
                let result = pydict! {
                    "ok" => true,
                    "execution_mode" => "interactive",
                    "interactive_session_id" => lease_id.clone(),
                    "stdout" => "",
                    "status" => "interactive",
                };
                if command.req.command.is_empty() {
                    self.deps.registry.complete(
                        &command.cmd_id,
                        CmdOutcome::Result(result),
                        &self.wall_iso(),
                    );
                    // 空命令同樣成對 begin／finish（finish 時 admission 開放與回放）。
                    self.command_fg_finish(&mut effects);
                    continue;
                }
                let grant = self.new_grant(grant_cmd);
                self.pending_ops.insert(
                    grant.op_id,
                    PendingOp::InteractiveCmd {
                        cmd_id: command.cmd_id.clone(),
                        result,
                        lease_id,
                    },
                );
                self.foreground = Some(grant.clone());
                let owner = command.req.source.clone();
                effects.push(Effect::StartOp {
                    grant,
                    spec: OpSpec::InteractiveOpenCmd {
                        command: command.req.command.clone(),
                        owner,
                        human_tx: command.req.is_trusted_human(),
                        secret_tx: command.req.secret_tx.clone(),
                    },
                });
                return effects;
            }
            // G3（Python `session_manager.py:6840-6868`）：與 `OpRunner::run_command` 相同的 reboot 判定——
            // `expect_reboot` 不看命令文字、不排除 passthrough；命令文字猜法只對非 passthrough 生效。此值一致流入
            // 送出前的 deferred 失效、`PendingOp::Command.reboot`（完成後只清 quiet）、`foreground_reboot`
            // （TX 結算 arm）與 TxWriter 的 `reboot_arm_op`（Python `_handle_reboot_command` 不分旗標或猜中）。
            let reboot = command.req.expect_reboot
                || (!self.is_passthrough() && is_reboot_command(&command.req.command));
            // Python `session_manager.py:6840-6880`：reboot 分支不建立 BackgroundCapture，也不加入 background_cmd_ids；
            // result_tail 由 command registry 的 pre-capture fallback 回應（s2.md 2026-11-12 裁決第 1 點第 4 小點）。
            if mode == "background" && !reboot {
                self.create_background_capture(&command.cmd_id, now);
                self.background_cmd_ids.push(command.cmd_id.clone());
            }
            // WP6-1：保存請求的可信標記與來源快照，結算時逾時／reboot 升格與 lease owner 依此判定（OD-74）。
            self.command_fg_begin_req(&command.req, false);
            self.fg_cmd_timeout_s = command.req.timeout_s;
            if reboot {
                // G8（#243，`origin/main:sw_core/session_manager.py:6409-6411`）：新一輪 reboot 不承接舊的非同步 reboot
                // 證據期限，於送出命令前（不延後到 TX 結算）歸零；prompt 很快回來時由 `finish_command` 自該時刻重新起算。
                self.quiet.boot_evidence_wait_until = 0;
                // 增補 #13：reboot 命令命中點為 BC-02 失效點，送出前失效（`bridge.invalidate_deferred("reboot")`）。
                self.invalidate_input(InvalidateReason::RebootCommand, &mut effects);
            }
            // issue 468（BC-55）：指定了完成條件的命令由呼叫端決定何時算完成；可信 human 的命令由人判斷。
            let abortable = !self.is_passthrough()
                && !self.fg_origin_is_human()
                && (reboot
                    || (command.req.completion_regex.is_none()
                        && matches!(mode.as_str(), "line" | "background")));
            let grant = self.new_grant(grant_cmd);
            self.pending_ops.insert(
                grant.op_id,
                PendingOp::Command {
                    cmd_id: command.cmd_id.clone(),
                    mode,
                    reboot,
                },
            );
            self.foreground = Some(grant.clone());
            self.foreground_reboot = reboot;
            self.reboot_abortable = abortable.then_some(grant.op_id);
            // 審查 F14：reboot 命令 TX 一經提交，由 TxWriter 在同一次 Fence 臨界區內 arm quiet（不等 actor）。
            self.deps.fence.with(|f| {
                f.reboot_arm_op = reboot.then_some(grant.op_id);
            });
            effects.push(Effect::StartOp {
                grant,
                spec: OpSpec::Command(command),
            });
            return effects;
        }
    }

    /// issue 353 第 1 項（BC-41）：READY recover 的 side op 已啟動、OpFinished 尚未到。只看 side op 是否存在：fence 撤銷後
    /// op 執行緒仍可能在等 prompt，要等它回報結束（OpFinished、停止或關機都會移除 side op，不會永久抑制重探）。
    fn ready_recover_in_flight(&self) -> bool {
        self.side_ops
            .keys()
            .any(|op_id| matches!(self.pending_ops.get(op_id), Some(PendingOp::Recover { .. })))
    }

    /// 有效 READY Recover 會延後 start_next，避免佇列命令搶在 Recover 結算前送出。
    fn ready_recover_queue_barrier_active(&self) -> bool {
        self.state == SessionState::Ready
            && self.pending_ops.iter().any(|(op_id, op)| {
                matches!(op, PendingOp::Recover { .. }) && self.recover_side_op_may_submit(*op_id)
            })
    }

    /// 停在 `replay_parked` 的命令已被其他路徑終結（cancel 等）時不再送出。
    fn parked_terminal(&self, cmd_id: &str) -> bool {
        self.deps.registry.get_meta(cmd_id).is_none_or(|record| {
            record.get("done_at").is_some_and(|value| !value.is_null())
                || record.get("status").and_then(PyValue::as_str) != Some("running")
        })
    }

    /// 已終結（取消）的停放命令：只結算 registry 在途指標。`complete()` 不覆寫 canceled 紀錄；紀錄已淘汰時
    /// 同樣只清指標（Python worker 收尾 `_running.pop`）。其他終態已由其完成者結算，不重複寫入。
    fn settle_parked_terminal(&mut self, cmd_id: &str) {
        let canceled_or_gone = self.deps.registry.get_meta(cmd_id).is_none_or(|record| {
            record.get("status").and_then(PyValue::as_str) == Some("canceled")
        });
        if canceled_or_gone {
            self.deps.registry.complete(
                cmd_id,
                CmdOutcome::Aborted(crate::arbiter::AbortClass::NotSubmitted),
                &self.wall_iso(),
            );
        }
    }

    /// drain／flush：停在 `replay_parked` 的命令尚未有任何 TX，以 NotSubmitted 結束（同在途前景的中止分類）；
    /// 已取消者同樣結算在途指標（sol P6-e9b5c61-2）。
    fn abort_parked_command(&mut self) {
        if let Some(parked) = self.replay_parked.take() {
            if self.parked_terminal(&parked.cmd_id) {
                self.settle_parked_terminal(&parked.cmd_id);
            } else {
                self.deps.registry.complete(
                    &parked.cmd_id,
                    CmdOutcome::Aborted(crate::arbiter::AbortClass::NotSubmitted),
                    &self.wall_iso(),
                );
            }
        }
    }

    /// 停機 gate：不終止目前前景工作，立即沖刷尚未啟動的命令，並清掉 actor 內部 queue。
    fn flush_shutdown_queue(&mut self) {
        let _ = self.queue.drain_all();
        self.abort_parked_command();
        self.deps
            .registry
            .flush_session(&self.sid, "FLUSHED_BY_SHUTDOWN", &self.wall_iso());
    }

    // ---------------- background capture ----------------

    fn create_background_capture(&mut self, cmd_id: &str, now: Mono) {
        self.background_seq = self.background_seq.saturating_add(1);
        let current = self.deps.wal.current_seq();
        let capture = BackgroundCapture::new(
            cmd_id.to_string(),
            self.sid.clone(),
            current.saturating_add(1),
            0,
            self.profile.template.quiet_window_s,
            self.wall_iso(),
            now,
            self.background_seq,
        )
        .spooled(self.deps.bg_index.spool());
        let created_at = capture.created_at.clone();
        self.background.insert(cmd_id.to_string(), capture);
        // `_evict_background_locked`：全域（manager 層）上限，依 `created_at` 淘汰最舊的已終結 capture；
        // 擁有者以 COM 標識（rematerialize 不變），本 session 者就地移除，其餘交擁有者（審查 F28）。
        let owner = self.profile.com.clone();
        for (victim_owner, id) in self.deps.bg_index.register(cmd_id, &owner, &created_at) {
            if victim_owner == owner {
                self.drop_background_capture(&id);
            } else {
                self.deps.bg_index.evict_remote(&victim_owner, &id);
            }
        }
    }

    /// 丟棄被淘汰的 capture，並同步移除 `background_cmd_ids`（#45 D-94）。
    fn drop_background_capture(&mut self, id: &str) {
        self.background.shift_remove(id);
        self.background_cmd_ids.retain(|existing| existing != id);
    }

    /// 將本地 capture 的 `status` 同步到全域索引（淘汰只考慮已終結者）。
    fn sync_bg(&self, id: &str) {
        if let Some(capture) = self.background.get(id) {
            self.deps
                .bg_index
                .set_active(id, capture.status == "active");
        }
    }

    /// actor 定期套用背景 capture 的尾端 quiet window；查詢路徑不參與狀態推進。
    fn finalize_background_captures(&mut self, now: Mono, receive_seq: u64) {
        let ids: Vec<String> = self.background.keys().cloned().collect();
        for id in ids {
            if let Some(capture) = self.background.get_mut(&id) {
                capture.finalize_before_rx(now, receive_seq);
            }
            self.sync_bg(&id);
        }
    }

    /// 封口前以非阻塞閘門收斂 reader；在途 RX 完成後由期限通知或 RX dispatch 重新判斷。
    fn finalize_due_background_captures(&mut self, now: Mono, scheduled: bool) {
        if !scheduled {
            self.capture_finalize_explicit.extend(self.background.iter()
                .filter(|(_, capture)| capture.is_due_at(now)).map(|(id, _)| id.clone()));
        }
        let capture_due = self
            .background
            .iter()
            .any(|(id, capture)| capture.is_due_at(now)
                && (self.capture_finalize_explicit.contains(id)
                    || capture.deadline().is_some_and(|at| now >= at)));
        if !capture_due && !self.capture_finalize_pending {
            return;
        }

        let rx = self.deps.rx.clone();
        let attempt = rx.try_with_reader_quiescent(|watermark| {
            let capture_due = self
                .background
                .iter()
                .any(|(id, capture)| capture.is_due_at(now)
                    && (self.capture_finalize_explicit.contains(id)
                        || capture.deadline().is_some_and(|at| now >= at)));
            if !capture_due {
                return None;
            }
            if self.last_rx_dispatched < watermark {
                return Some(false);
            }
            for (id, capture) in &mut self.background {
                // 只發布本次真正該收尾的：排定的檢查不得提早封口同時刻的零秒窗口。
                if self.capture_finalize_explicit.contains(id) || capture.deadline().is_some_and(|at| now >= at) {
                    capture.publish_due_status(now);
                }
            }
            Some(true)
        });
        self.capture_finalize_explicit.retain(|id| self.background.get(id)
            .is_some_and(|capture| capture.status == "active"));
        match attempt {
            None | Some(Some(false)) => {
                // reader 尚未靜止或水位尚未派送完：不得在重試路徑掃描全域索引。
                self.capture_finalize_pending = true;
                return;
            }
            Some(None) => {
                self.capture_finalize_pending = false;
                return;
            }
            Some(Some(true)) => self.capture_finalize_pending = false,
        }
        // 先發布這一批的全域終態，其他 session 才能在搬移期間淘汰正確的最舊結果。
        for (id, capture) in &self.background {
            if capture.compaction_pending() { self.sync_bg(id); }
        }
        // 成功封口已解除 reader 閘門；只整理本次變更的 capture。
        for capture in self.background.values_mut() { capture.compact_finalized_index(); }
    }

    /// `_set_terminal_capture_locked`：未掛載者建立並回填 chunks；設定終態。
    fn set_terminal_capture(
        &mut self,
        cmd_id: &str,
        chunk: Option<String>,
        chunk_wal_seq: Option<u64>,
        error_code: Option<&str>,
        background: bool,
        now: Mono,
    ) {
        if cmd_id.is_empty() {
            return;
        }
        if !self.background.contains_key(cmd_id) {
            self.create_background_capture(cmd_id, now);
            if let Some(capture) = self.background.get_mut(cmd_id) {
                if let Some(chunk) = chunk.filter(|c| !c.is_empty()) {
                    capture.add_chunk(&chunk, BG_CAPTURE_MAX_BYTES);
                }
                capture.last_seq = chunk_wal_seq.unwrap_or(0);
            }
        }
        let terminal = self.deps.rx.terminal_receive_snapshot();
        if let Some(capture) = self.background.get_mut(cmd_id) {
            if !capture.command_terminal {
                capture.mark_terminal(now, error_code, terminal.receive_seq);
            }
            if !background {
                capture.force_finalize();
            }
        }
        self.sync_bg(cmd_id);
    }

    /// RX 進入 background capture（`_on_bridge_rx`）；agent log 由 reader 端 `CaptureObserver` 寫入（EVT-D-L1 前景
    /// gate 由 `publish_capture_foreground` 發布）。
    fn capture_rx(&mut self, chunk: &str, wal_seq: u64, now: Mono) {
        for id in &self.background_cmd_ids {
            if let Some(capture) = self.background.get_mut(id) {
                if capture.status != "active" {
                    continue;
                }
                capture.add_chunk(chunk, BG_CAPTURE_MAX_BYTES);
                // OpFinished 可先於 reader 已接收、但尚未 dispatch 的 RX；活動時間不可倒退到終態之前。
                capture.last_activity = capture.last_activity.max(now);
                capture.last_seq = wal_seq;
            }
        }
        // agent log 改由 reader 端 `CaptureObserver` 同步寫入（P7 Task 10；Python `_on_bridge_rx` 於 reader 執行緒寫檔）。
    }

    fn result_tail(&self, cmd_id: &str, from_chunk: i128, limit: i128) -> Result<PyDict, PyErr> {
        if let Some(capture) = self.background.get(cmd_id) {
            return capture_reply(capture, from_chunk, limit);
        }
        Ok(bg_fallback_from_registry(
            &self.deps.registry,
            cmd_id,
            from_chunk,
        ))
    }

    /// session detach：停止 agent log、終結 background capture、清除 `background_cmd_ids`。
    fn detach_captures(&mut self) {
        self.stop_log_capture();
        for id in std::mem::take(&mut self.background_cmd_ids) {
            if let Some(capture) = self.background.get_mut(&id) {
                capture.force_finalize();
            }
            self.sync_bg(&id);
        }
    }

    // ---------------- agent log capture ----------------

    /// 測試／manager 注入 log 檔系統、時鐘與預設目錄。
    pub fn set_capture_env(&mut self, env: CaptureEnv) {
        self.capture_env = env;
    }

    /// self-test 的外部觀測注入（RELEASED holder 掃描、哨兵 PTY 存活）。
    pub fn set_self_test_probes(&mut self, probes: SelfTestProbes) {
        self.self_test_probes = probes;
    }

    /// 只供 test-fakes：在沒有前景槽持有者時建立一筆有效的 accepted queue 項目。
    #[cfg(feature = "test-fakes")]
    #[doc(hidden)]
    pub fn seed_accepted_command_queue_for_test(
        &mut self,
        mut req: SubmitReq,
        cmd_id: String,
    ) -> Result<(), PyDict> {
        req.session_id = self.profile.com.clone();
        let admitted = self
            .deps
            .registry
            .admit(req, true, cmd_id, &self.wall_iso())?;
        self.queue.push(admitted.queued, &self.deps.registry);
        Ok(())
    }

    fn vtty_alive(&self) -> Option<bool> {
        if let Some(probe) = self.self_test_probes.vtty_alive.as_ref() {
            return probe();
        }
        // Python `snapshot()["vtty_alive"] = bool(primary and os.path.exists(primary))`。
        let exists = self.self_test_probes.path_exists.clone();
        self.current_vtty().map(|path| match exists.as_ref() {
            Some(f) => f(path),
            None => std::path::Path::new(path).exists(),
        })
    }

    /// Python `_suggest_profile_from_rx`：`clean_text(rx_tail(512))` 依序比對非 passthrough template 的
    /// `prompt_regex`（`re.search`；不合法 regex 略過），回第一個命中的 template 名。
    fn suggest_profile_from_rx(&self) -> Option<String> {
        let templates = &self.self_test_probes.templates;
        if templates.is_empty() {
            return None;
        }
        let snapshot = clean_text(&self.deps.rx.tail(BOOTLOADER_RX_TAIL_CHARS));
        if snapshot.is_empty() {
            return None;
        }
        templates
            .iter()
            .filter(|tpl| tpl.platform != "passthrough")
            .find(|tpl| {
                TemplatePatterns::for_template(tpl)
                    .prompt
                    .search_ok(&snapshot)
                    == Some(true)
            })
            .map(|tpl| tpl.profile_name.clone())
    }

    /// 現行 bridge 的哨兵 vtty（Python `snapshot()["vtty"]`：`_create_console_client("primary")` 的 slave 路徑；
    /// P6 起哨兵登記於 human.consoles（`internal`）。無哨兵（TCP／Windows）或無 bridge 時為 `None`）。
    fn current_vtty(&self) -> Option<&str> {
        self.generations.conn_epoch?;
        self.human
            .consoles
            .values()
            .find(|c| c.internal)
            .map(|c| c.vtty.as_str())
    }

    fn resolve_log_dir(&self) -> String {
        if let Some(dir) = self
            .profile
            .template
            .log_dir
            .as_deref()
            .filter(|d| !d.is_empty())
        {
            return dir.to_string();
        }
        if let Some(dir) = self.capture_env.default_log_dir.as_deref() {
            return dir.to_string();
        }
        if let Some(dir) = self
            .deps
            .env
            .var("SERIALWRAP_LOG_DIR")
            .filter(|d| !d.is_empty())
        {
            return dir;
        }
        let home = self
            .deps
            .env
            .var("HOME")
            .or_else(|| self.deps.env.var("USERPROFILE"))
            .unwrap_or_else(|| ".".into());
        std::path::Path::new(&home)
            .join("b-log")
            .to_string_lossy()
            .into_owned()
    }

    fn log_timestamp(&self) -> String {
        let (wall_us, offset) = match &self.capture_env.clock {
            Some(clock) => (clock.wall_unix_us(), clock.local_utc_offset_s()),
            None => (
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_micros() as i64)
                    .unwrap_or(0),
                0,
            ),
        };
        strftime_local(wall_us, offset, "%y%m%d-%H%M%S")
    }

    fn log_start(&mut self, now: Mono) -> Result<PyDict, PyErr> {
        if let Some(cap) = self.log_capture.as_ref().filter(|c| c.status == "active") {
            return Ok(crate::capture::log_start_reply(
                cap,
                true,
                self.session_dict(now),
            ));
        }
        let log_dir = self.resolve_log_dir();
        // Python `os.makedirs` 在 try 之外：失敗為例外（framing EXCEPTION），不是 LOG_OPEN_FAILED。
        self.capture_env.fs.makedirs(&log_dir).map_err(|error| {
            PyErr::value_error(os_error_text(
                sw_pal::fs_ops::map_mkdir_error(error),
                &log_dir,
            ))
        })?;
        let filename = format!("{}_{}.log", self.profile.com, self.log_timestamp());
        let log_path = std::path::Path::new(&log_dir)
            .join(filename)
            .to_string_lossy()
            .into_owned();
        let rng = self.deps.rng.clone();
        let mut fill = |bytes: &mut [u8]| rng(bytes);
        let capture_id = uuid4_dashed(&mut fill);
        let file = match self.capture_env.fs.open_append(&log_path) {
            Ok(file) => file,
            Err(error) => {
                return Ok(crate::capture::log_open_failed_reply(&os_error_text(
                    sw_pal::fs_ops::map_file_error(error),
                    &log_path,
                )));
            }
        };
        let cap = AgentLogCapture {
            capture_id: capture_id.clone(),
            log_path,
            started_at: self.wall_iso(),
            line_count: 0,
            byte_count: 0,
            status: "active",
        };
        self.capture_observer.install(capture_id, file);
        self.deps
            .rx
            .set_capture(Some(self.capture_observer.clone()));
        // Python 先設 `session.active_capture` 再 `to_public_dict()`：巢狀 session.capture 即本次 capture
        // （審查 sol-backfill p7-20261028 #4）。
        self.log_capture = Some(cap.clone());
        Ok(crate::capture::log_start_reply(
            &cap,
            false,
            self.session_dict(now),
        ))
    }

    /// 停止 capture（Python `_stop_capture_locked`）；回停止前最後的 `(line_count, byte_count)`。
    fn stop_log_capture(&mut self) -> (u64, u64) {
        let counts = self
            .log_capture
            .take()
            .and_then(|cap| self.capture_observer.remove(&cap.capture_id))
            .unwrap_or((0, 0));
        self.deps.rx.set_capture(None);
        counts
    }

    fn log_stop(&mut self, now: Mono) -> PyDict {
        let Some(cap) = self.log_capture.clone() else {
            return crate::capture::no_active_capture_reply(self.session_dict(now));
        };
        let (line_count, byte_count) = self.stop_log_capture();
        crate::capture::log_stop_reply(&cap, line_count, byte_count)
    }

    fn log_status(&self, now: Mono) -> PyDict {
        let Some(cap) = self.log_capture.as_ref() else {
            return crate::capture::log_status_reply(None, self.session_dict(now));
        };
        let (line_count, byte_count) = self
            .capture_observer
            .counts(&cap.capture_id)
            .unwrap_or((0, 0));
        // 頂層與 session.capture 用同一快照（Python 兩者在同一把 manager lock 內讀取）。
        let mut session = self.session_dict(now);
        session.insert(
            "capture",
            self.capture_value(Some((line_count, byte_count))),
        );
        crate::capture::log_status_reply(Some((cap, line_count, byte_count)), session)
    }

    // ---------------- OpFinished ----------------

    fn op_finished(
        &mut self,
        op_id: OpId,
        epoch: u64,
        outcome: OpOutcome,
        now: Mono,
    ) -> Vec<Effect> {
        // issue 418：救援 op 隨命令 op 結束；提早返回與過期路徑同命令 op 一樣不結算（舊 worker 的帳本隨回條交出）。
        let rescue_op = self.recovery_ops.remove(&op_id);
        if self.stop.as_ref().is_some_and(|stop| {
            stop.epoch == epoch
                && stop
                    .aborted_op
                    .as_ref()
                    .is_some_and(|(aborted_id, _)| *aborted_id == op_id)
        }) {
            self.pending_ops.remove(&op_id);
            return Vec::new();
        }
        let pending = self.pending_ops.remove(&op_id);
        let rebooted = matches!(outcome, OpOutcome::AbortedByReboot { .. });
        // issue 419：op 執行緒 panic。各種 op 的結算照下方原路徑（明確的 `Panicked` 分支），收尾時 session 轉 ATTACHED。
        // F3（FR-io-03）：結算警告會被持久化到記錄檔，只帶 op 類別；panic 本文只在 RPC 結果（`message`）與 stderr（hook）。
        let panicked = matches!(outcome, OpOutcome::Panicked { .. })
            .then(|| PendingOp::class_label(pending.as_ref()));
        if let Some(PendingOp::SelfTest {
            epoch: start_epoch,
            owner_gen,
            fsm_gen,
            evidence_gen,
            base,
            ..
        }) = pending.as_ref()
        {
            let slot_is_current = self
                .foreground
                .as_ref()
                .is_some_and(|grant| grant.op_id == op_id && grant.epoch == epoch);
            let evidence_is_current = slot_is_current
                && *start_epoch == epoch
                && self.self_test_result_is_current(
                    op_id,
                    epoch,
                    *owner_gen,
                    *fsm_gen,
                    *evidence_gen,
                    base,
                );
            if slot_is_current {
                self.foreground = None;
                self.foreground_reboot = false;
            }
            self.clear_self_test_probe_owner(op_id);
            let suspended = PendingOp::self_test_suspend_token(pending.as_ref());
            let mut effects = self.answer_op(
                pending.expect("self-test pending 已確認"),
                outcome,
                now,
                evidence_is_current,
            );
            self.self_test_suspend_end(suspended, &mut effects);
            self.attach_after_op_panic(panicked, epoch, &mut effects, now);
            Self::push_settle(&mut effects, epoch, op_id, rescue_op);
            effects.extend(self.start_next(now));
            return effects;
        }
        if self
            .side_ops
            .get(&op_id)
            .is_some_and(|grant| grant.epoch == epoch)
        {
            // 並行 op（READY recover／self-test）：不動前景槽。
            self.side_ops.remove(&op_id);
            let suspended = PendingOp::self_test_suspend_token(pending.as_ref());
            let mut effects = match pending {
                Some(PendingOp::Recover { reply }) => self.finish_recover(reply, outcome, now),
                Some(other) => self.answer_op(other, outcome, now, true),
                None => Vec::new(),
            };
            // P6 增補 #12：self-test probe 結束時 resume 自己 suspend 的 human（回放於此建立 hold）；
            // recover 等其他 side op 與未 suspend 的 probe 為 no-op（sol P6-e9b5c61-1）。
            self.self_test_suspend_end(suspended, &mut effects);
            self.replay_after_op(&mut effects);
            self.attach_after_op_panic(panicked, epoch, &mut effects, now);
            Self::push_settle(&mut effects, epoch, op_id, rescue_op);
            effects.extend(self.start_next(now));
            return effects;
        }
        let is_current = self
            .foreground
            .as_ref()
            .is_some_and(|grant| grant.op_id == op_id && grant.epoch == epoch);
        if !is_current {
            // 前景已被 drain／重連清除：只回覆仍在等待的 RPC，不再套用 session 副作用。
            return match pending {
                Some(pending) => self.answer_stale_op(pending, outcome, now),
                None => Vec::new(),
            };
        }
        let grant = self.foreground.take().expect("已確認前景");
        self.foreground_reboot = false;
        // 結果一寫進 registry，呼叫端就查得到「完成」並可能接著產生輸出：先發布「非前景」再結算，否則 actor 在兩者之間
        // 被排程暫停時，這段 RX 會被當成命令輸出而漏記 agent log（也不觸發事件規則）。之後若建立回放 hold，事件結尾會再發布。
        self.publish_foreground_busy();
        let suspended = PendingOp::self_test_suspend_token(pending.as_ref());
        let mut effects = Vec::new();
        match pending {
            Some(PendingOp::Command {
                cmd_id,
                mode,
                reboot,
            }) => effects.extend(self.finish_command(&cmd_id, &mode, reboot, outcome, now)),
            Some(PendingOp::InteractiveCmd {
                cmd_id,
                result,
                lease_id,
            }) => {
                // G11（S1X-a-1，`origin/main:sw_core/session_manager.py:6807-6820`）：未完整送出時關閉本命令開的 lease，
                // 免得遺留 lease 讓後續命令吃 SESSION_INTERACTIVE_BUSY 到逾時；先關 lease 再結算命令（Python 於
                // `except` 內關閉後才 `raise` 交 `execute_command` 映射）。只在目前 lease 仍是本命令所開時關閉——期間
                // 被收回或換掉者不動。非 expired 關閉（無 tombstone），LeaseIndex 隨 `close_lease` 移除。
                if !matches!(outcome, OpOutcome::Sent { .. })
                    && self
                        .lease
                        .as_ref()
                        .is_some_and(|lease| lease.interactive_id == lease_id)
                {
                    self.close_lease(false);
                }
                let outcome = match outcome {
                    OpOutcome::Sent { .. } => CmdOutcome::Result(result),
                    // 未完整送出：OpRunner 已依命令帳結算（`map_send_failure`；sol-backfill p5 #1）。
                    OpOutcome::CommandResult(failure) => CmdOutcome::Result(failure),
                    OpOutcome::SendRefused(reject) => CmdOutcome::Result(pydict! {
                        "ok" => false,
                        "error_code" => lease_refused_command_code(reject),
                    }),
                    OpOutcome::Panicked { message } => {
                        CmdOutcome::Result(op_panic_command_result(&message))
                    }
                    _ => CmdOutcome::SendFailed,
                };
                self.deps
                    .registry
                    .complete(&cmd_id, outcome, &self.wall_iso());
            }
            Some(PendingOp::Recover { reply }) => {
                effects.extend(self.finish_recover(reply, outcome, now));
            }
            Some(PendingOp::FileTransfer { reply, admission }) => {
                // Python `finally`：resume human → `_finish_foreground_operation`（admission 開、回放）後才回應。
                let result = self.file_transfer_result(outcome, now);
                if self.ready_recover_queue_barrier_active() {
                    self.preserve_queued_file_transfer_rejections();
                }
                self.command_fg_finish(&mut effects);
                if self
                    .human
                    .replay_hold
                    .as_ref()
                    .is_some_and(|hold| !hold.revoked)
                {
                    // file.push／pull 的 admission busy 涵蓋 command_fg_finish 建立的非同步回放；
                    // 最後一筆 HumanTxCompleted 結算 hold 時才歸還，對齊 Python 同步回放的票據生命週期。
                    self.replay_admission = admission;
                } else {
                    drop(admission);
                }
                effects.push(Effect::Reply(reply, result));
            }
            Some(other) => effects.extend(self.answer_op(other, outcome, now, true)),
            None => {
                if let Some(cmd_id) = grant.cmd_id {
                    let result = match outcome {
                        OpOutcome::CommandResult(result) | OpOutcome::SelfTest(result) => {
                            CmdOutcome::Result(result)
                        }
                        OpOutcome::SendFailed => CmdOutcome::SendFailed,
                        OpOutcome::Panicked { message } => {
                            CmdOutcome::Result(op_panic_command_result(&message))
                        }
                        _ => CmdOutcome::Aborted(crate::arbiter::AbortClass::Unknown),
                    };
                    self.deps
                        .registry
                        .complete(&cmd_id, result, &self.wall_iso());
                }
            }
        }
        // issue 468（BC-55）：因板子重開而中止的命令，探測先起跑，命令期間暫存的按鍵留到探測結束才送出；反過來的話，探測的
        // Enter 會執行打到一半的一行。
        if rebooted {
            Self::push_settle(&mut effects, epoch, op_id, rescue_op);
            // 停機凍結期間和 `tick` 一樣不起跑探測。
            if self.handoff_freeze_state() == crate::admission::HandoffFreezeState::Open {
                effects.extend(self.reprobe_tick(now));
            }
            let probing = self.deps.fence.with(|f| f.login_probe_guard.is_some());
            let typed = self.human.consoles.keys().any(|cid| self.human.deferred_len_for(cid) > 0);
            if !probing && typed {
                // 決定中止之後又收到 RX，探測要再等一次靜默：暫存的按鍵這就送出，算作剛打過字。
                self.human.ownership.last_human_input_at = Some(now);
            }
        }
        // P6：前景命令 resume／admission 開放與 self-test resume 的回放（07 D-22 hold 建立於此）。
        self.command_fg_finish(&mut effects);
        self.self_test_suspend_end(suspended, &mut effects);
        self.replay_after_op(&mut effects);
        self.attach_after_op_panic(panicked, epoch, &mut effects, now);
        if !rebooted {
            Self::push_settle(&mut effects, epoch, op_id, rescue_op);
        }
        effects.extend(self.start_next(now));
        effects
    }

    /// C9：READY 且沒有任何工作在等 RX、改變輸入歸屬或正在收尾時，才讓 reader 合併低速 RX。
    ///
    /// 逐項列出「有」的狀態，任一成立即維持逐段處理；conn_epoch 之後的狀態都只由 actor 事件改變，而 actor 處理任何
    /// 非 RX 事件之前會先收回許可。
    fn rx_hold_allowed(&self) -> bool {
        let settled = self.state == SessionState::Ready
            && self.generations.conn_epoch.is_some()
            && !self.is_passthrough()
            && !self.recovering
            && !self.shutdown_requested
            && !self.bootloader_locked();
        // 命令、互動、self-test、recover、登入與重探。
        let no_ops = self.foreground.is_none()
            && self.side_ops.is_empty()
            && self.pending_ops.is_empty()
            && self.queue.len() == 0
            && self.replay_parked.is_none()
            && self.login_run.is_none()
            && self.reboot_recovery.is_none()
            && self.force_recover.is_empty()
            && !self.reprobe.inflight;
        // 停止、release、改綁與 flash。
        let no_stop = self.stop.is_none()
            && self.pending_open_stop.is_none()
            && self.pending_release.is_none()
            && self.pending_attach.is_none()
            && self.pending_bind.is_none()
            && self.flash_probe_id.is_none();
        // 背景擷取（含等待結算）與 agent log。
        let no_capture = !self.capture_finalize_pending
            && self.log_capture.is_none()
            && !self.background.values().any(|capture| capture.status == "active");
        // lease 與人類輸入；沒有人開著的 internal 哨兵由 hub 判斷。
        let no_human = self.lease.is_none()
            && self.stashed_human.is_none()
            && self.retained_human.is_none()
            && !self.replay_hold_active()
            && self.human.lane.in_flight().is_none()
            && self.human.lane.backlog_is_empty()
            && self.pending_console_removals.is_empty()
            && !self.human.consoles.values().any(|console| !console.internal);
        settled
            && no_ops
            && no_stop
            && no_capture
            && no_human
            && self.handoff_freeze_state() == crate::admission::HandoffFreezeState::Open
            && self.deps.rx.human_gate_idle()
    }

    /// actor 停下來等下一個事件之前呼叫；`processed` 為已處理的最後一筆 RX。
    pub(crate) fn permit_rx_hold(&self, processed: (u64, u64)) {
        if !self.deps.rx.can_hold_rx() {
            return;
        }
        let quiet = self
            .rx_hold_allowed()
            .then_some((&self.quiet, &self.patterns));
        self.deps.rx.permit_rx_hold(processed, quiet);
    }

    /// actor 處理非 RX 事件之前呼叫，見 [`crate::rx_hold`]。
    pub(crate) fn settle_held_rx(&self) -> crate::rx_hold::SettledRx {
        self.deps.rx.settle_held_rx()
    }

    /// 發布命令或有效 `replay_hold` 的忙碌狀態給 reader 端的 agent log 與 EventEngine（P7 Task 10／16-wire）。
    fn publish_foreground_busy(&mut self) {
        let busy = self.foreground_busy();
        self.capture_observer.set_foreground_busy(busy);
        if busy != self.published_foreground_busy {
            self.published_foreground_busy = busy;
            self.deps.fence.with(|f| f.foreground_busy = busy);
        }
    }

    /// issue 419：op 執行緒 panic 後（`panicked` 為 op 類別，見 `PendingOp::class_label`；F3 起不帶 panic 本文）記一筆警告並轉
    /// `ATTACHED`：結果不明，不再自動送命令（READY 時沖刷佇列，同 `transition_to_attached`）。last_error 不另設（目錄沒有
    /// 對應值）。停止流程進行中、FLASHING／RELEASED 時只記警告。`epoch` 為該 op 所屬的連線：C3（FR-core-3）op 結果只影響
    /// 產生它的那條連線，與目前連線不符（停止已完成、或已換成新連線）時只記警告，不改 session 狀態、不沖刷佇列。
    fn attach_after_op_panic(
        &mut self,
        panicked: Option<&'static str>,
        epoch: u64,
        effects: &mut Vec<Effect>,
        now: Mono,
    ) {
        let Some(class) = panicked else {
            return;
        };
        let stale = self.generations.conn_epoch != Some(epoch);
        // 停止流程、FLASHING、RELEASED 由各自的流程決定狀態，這裡不改；警告照實寫目前狀態。
        let keeps_state = stale
            || self.stop.is_some()
            || self.pending_open_stop.is_some()
            || matches!(self.state, SessionState::Flashing | SessionState::Released);
        let next = if stale {
            format!("op 屬於已結束的連線，狀態維持 {}", self.state.as_str())
        } else if keeps_state {
            format!("狀態維持 {}", self.state.as_str())
        } else {
            "session 轉 ATTACHED".to_string()
        };
        effects.push(Effect::Warn(format!(
            "WARNING session {} op 執行緒 panic（{class}）；{next}",
            self.profile.com
        )));
        if keeps_state {
            return;
        }
        // C2：READY 時的佇列沖刷與解除註冊由 `set_state` 處理。
        self.set_state(SessionState::Attached, now);
        self.recovering = false;
        self.pending_auto_login = false;
    }

    fn answer_stale_op(
        &mut self,
        pending: PendingOp,
        outcome: OpOutcome,
        now: Mono,
    ) -> Vec<Effect> {
        match pending {
            PendingOp::Command { .. } | PendingOp::InteractiveCmd { .. } => Vec::new(),
            PendingOp::Recover { reply } => {
                let result = match outcome {
                    OpOutcome::Recovered { key, stdout, .. } => Ok(pydict! {
                        "ok" => true,
                        "error_code" => "PROMPT_TIMEOUT_RECOVERED",
                        "stdout" => stdout,
                        "partial" => true,
                        "recovery_action" => key,
                    }),
                    OpOutcome::CommandResult(result) => Ok(result),
                    OpOutcome::Error(error) => Err(error),
                    OpOutcome::Panicked { message } => Err(PyErr::value_error(message)),
                    _ => Ok(prompt_timeout_none()),
                };
                vec![Effect::Reply(reply, result)]
            }
            other => self.answer_op(other, outcome, now, false),
        }
    }

    /// 回覆 self-test／interactive send／interactive open 的 op 結果。
    fn answer_op(
        &mut self,
        pending: PendingOp,
        outcome: OpOutcome,
        now: Mono,
        current: bool,
    ) -> Vec<Effect> {
        match pending {
            PendingOp::InteractiveSend {
                reply,
                interactive_id,
            } => {
                let id = interactive_id.as_str();
                let result = match outcome {
                    OpOutcome::Sent { bytes } => {
                        if let Some(lease) = self.lease.as_mut().filter(|l| l.interactive_id == id)
                        {
                            lease.touch(now);
                        }
                        Ok(
                            pydict! { "ok" => true, "interactive_id" => id, "bytes" => py_int(bytes as i128) },
                        )
                    }
                    OpOutcome::SendRefused(reject) => match lease_refused_send_code(reject) {
                        Some(code) => Ok(
                            pydict! { "ok" => false, "error_code" => code, "interactive_id" => id },
                        ),
                        None => Err(PyErr::value_error(format!(
                            "tx incomplete: not_submitted 0/0 {}",
                            reject_reason(reject)
                        ))),
                    },
                    OpOutcome::Error(error) => Err(error),
                    OpOutcome::Panicked { message } => Err(PyErr::value_error(message)),
                    _ => Err(PyErr::value_error("interactive send 未完成")),
                };
                vec![Effect::Reply(reply, result)]
            }
            PendingOp::InteractiveOpen { reply, result } => {
                let result = match outcome {
                    OpOutcome::Sent { .. } => Ok(result),
                    OpOutcome::SendRefused(FenceReject::OwnerMismatch) => {
                        Ok(pydict! { "ok" => false, "error_code" => "INTERACTIVE_EXPIRED" })
                    }
                    OpOutcome::SendRefused(reject) => Err(PyErr::value_error(format!(
                        "tx incomplete: not_submitted 0/0 {}",
                        reject_reason(reject)
                    ))),
                    OpOutcome::Error(error) => Err(error),
                    OpOutcome::Panicked { message } => Err(PyErr::value_error(message)),
                    _ => Err(PyErr::value_error("interactive open 命令未完成")),
                };
                vec![Effect::Reply(reply, result)]
            }
            PendingOp::SelfTest {
                reply,
                probe_len,
                base,
                lease_ctx,
                ..
            } => {
                let result = match outcome {
                    OpOutcome::SelfTestRefused(
                        FenceReject::Quiet | FenceReject::ReconfirmPending,
                    ) => Ok(self.finish_self_test(self.autoboot_quiet_self_test(now))),
                    OpOutcome::SelfTestRefused(reject) => Err(PyErr::value_error(format!(
                        "tx incomplete: not_submitted 0/{probe_len} {}",
                        reject_reason(reject)
                    ))),
                    OpOutcome::SelfTest(probe) => {
                        let ok = probe.get("probe_ok").and_then(PyValue::as_bool) == Some(true)
                            && self_test_evidence_complete(&probe)
                            && current;
                        if ok && current {
                            self.confirm_ready();
                        }
                        Ok(self.finish_self_test(
                            self.probe_self_test_result(ok, &probe, &base, lease_ctx, now),
                        ))
                    }
                    OpOutcome::Error(error) => Err(error),
                    OpOutcome::Panicked { message } => Err(PyErr::value_error(message)),
                    _ => Err(PyErr::value_error("self-test probe 未完成")),
                };
                vec![Effect::Reply(reply, result)]
            }
            PendingOp::Recover { reply } => vec![Effect::Reply(reply, Ok(prompt_timeout_none()))],
            // P8 Task 6：drain／重連已清掉前景（stale）時只回覆，不再套用 session 副作用（ownership 已由 Phase 1 重設）。
            PendingOp::FileTransfer { reply, admission } => {
                let result = self.file_transfer_result(outcome, now);
                drop(admission);
                vec![Effect::Reply(reply, result)]
            }
            PendingOp::Command { .. } | PendingOp::InteractiveCmd { .. } => Vec::new(),
        }
    }

    /// 命令 op 的結算（registry 終態＋session 副作用）。
    fn finish_command(
        &mut self,
        cmd_id: &str,
        mode: &str,
        reboot: bool,
        outcome: OpOutcome,
        now: Mono,
    ) -> Vec<Effect> {
        let mut effects = Vec::new();
        let result = match outcome {
            OpOutcome::CommandResult(result) => {
                if reboot && result.get_truthy("ok") {
                    // #139／#162：prompt 2 s 內回來只清 TX 靜默維度，reconfirm pending 保留。
                    self.quiet.clear_quiet();
                    self.deps.fence.with(|f| {
                        f.quiet_active = false;
                        f.probe_quiet_exempt = false;
                    });
                    // G8（#243，`session_manager.py:6463-6466`）：非同步 reboot 的 prompt 回顯不是 READY 實證，緊接
                    // `begin_boot_evidence_wait()`；確認 probe 等 boot banner 或寬限到期，不得 `confirm_ready()`。
                    self.quiet.begin_boot_evidence_wait(now);
                }
                CmdOutcome::Result(result)
            }
            OpOutcome::SendFailed => CmdOutcome::SendFailed,
            OpOutcome::Recovered {
                key,
                stdout,
                last_rx_wal_seq,
            } => {
                self.set_terminal_capture(
                    cmd_id,
                    Some(stdout.clone()),
                    last_rx_wal_seq,
                    Some("PROMPT_TIMEOUT_RECOVERED"),
                    mode == "background",
                    now,
                );
                self.human_gate_mark_recovered_flush();
                self.flush_queue();
                CmdOutcome::Result(pydict! {
                    "ok" => true,
                    "error_code" => "PROMPT_TIMEOUT_RECOVERED",
                    "stdout" => stdout,
                    "partial" => true,
                    "recovery_action" => key,
                })
            }
            // DF-02／OD-74：可信 human（line editor 的 HumanConsole，或 RPC 依原始 source 判定的 `trusted_human`）逾時走
            // `_recover_after_failure` 的 human 分支（不轉 ATTACHED、不寫 capture，`session_manager.py:6988-7012`）；
            // 明寫 `human:<x>` 的 RPC（`trusted_human=false`）比照 agent。
            OpOutcome::PromptTimeout { .. } if self.fg_origin_is_human() => {
                CmdOutcome::Result(self.human_timeout_promote(self.fg_cmd_timeout_s, now))
            }
            OpOutcome::PromptTimeout {
                stdout,
                last_rx_wal_seq,
            } => {
                self.set_terminal_capture(
                    cmd_id,
                    Some(stdout),
                    last_rx_wal_seq,
                    Some("PROMPT_TIMEOUT"),
                    mode == "background",
                    now,
                );
                if !self.is_passthrough() {
                    self.transition_to_attached("PROMPT_TIMEOUT", now);
                }
                CmdOutcome::Result(prompt_timeout_none())
            }
            OpOutcome::CompletionUncertain {
                stdout,
                last_rx_wal_seq,
            } => {
                self.set_terminal_capture(
                    cmd_id,
                    Some(stdout.clone()),
                    last_rx_wal_seq,
                    Some("PROMPT_TIMEOUT"),
                    mode == "background",
                    now,
                );
                CmdOutcome::Result(pydict! {
                    "ok" => false,
                    "error_code" => "PROMPT_TIMEOUT",
                    "stdout" => stdout,
                    "partial" => true,
                    "recovery_action" => "NONE",
                })
            }
            // issue 468（BC-55）：session 維持 READY＋再確認待辦。佇列比照命令逾時沖刷：排隊的命令是給重開前的板子的。capture
            // 立即結束，之後探測的輸出不屬於這筆命令。
            OpOutcome::AbortedByReboot {
                stdout,
                last_rx_wal_seq,
            } => {
                self.set_terminal_capture(
                    cmd_id,
                    Some(stdout),
                    last_rx_wal_seq,
                    Some("COMMAND_ABORTED_IN_FLIGHT"),
                    false,
                    now,
                );
                self.human_gate_mark_recovered_flush();
                self.flush_queue();
                CmdOutcome::Result(pydict! {
                    "ok" => false,
                    "error_code" => "COMMAND_ABORTED_IN_FLIGHT",
                    "partial" => true,
                    "recovery_action" => "NONE",
                })
            }
            // P6 Task 7（D-10）／OD-74：可信 human 的 reboot 不進自動恢復，改開 human lease（`_execute_command_inner`
            // human 分支，`session_manager.py:6476-6504`）；可信判定同上，不看 source 字首。
            OpOutcome::RebootExpected if self.fg_origin_is_human() => {
                CmdOutcome::Result(self.human_reboot_promote(now))
            }
            OpOutcome::RebootExpected => {
                self.pending_auto_login = true;
                self.recovering = true;
                // C2：佇列沖刷與解除註冊由 `set_state` 處理（同 `_on_detached`）。
                self.set_state(SessionState::Recovering, now);
                self.set_last_error(None, None);
                let timeout_ns = secs_ns(self.profile.template.hard_timeout_s);
                self.reboot_recovery = Some(RebootRecovery {
                    deadline: now.saturating_add(timeout_ns),
                    cap: now
                        .saturating_add(BOOT_QUIET_WINDOW_NS)
                        .saturating_add(timeout_ns),
                    timeout_ns,
                    next_attempt: now,
                });
                CmdOutcome::Result(pydict! {
                    "ok" => true,
                    "execution_mode" => mode,
                    "stdout" => "",
                    "partial" => true,
                    "status" => "recovering",
                    "recovery_action" => "EXPECT_REBOOT",
                })
            }
            // Python：救援路徑例外穿出 → `_map_aborted_result`：命令已確認 bytes > 0 時由 OpRunner 直接回
            // COMMAND_ABORTED_IN_FLIGHT＋META（審查 F26）；此處只剩 0 byte（未有命令 TX 帳）→ SEND_FAILED。
            OpOutcome::Error(_) => {
                CmdOutcome::Result(pydict! { "ok" => false, "error_code" => "SEND_FAILED" })
            }
            // issue 419：op 執行緒 panic → 命令 `error`／`EXCEPTION`（結果不明；session 由 `op_finished` 轉 ATTACHED）。
            OpOutcome::Panicked { message } => CmdOutcome::Result(op_panic_command_result(&message)),
            _ => CmdOutcome::SendFailed,
        };
        if mode == "background" {
            let terminal = self.deps.rx.terminal_receive_snapshot();
            if let Some(capture) = self.background.get_mut(cmd_id) {
                if !capture.command_terminal {
                    capture.mark_terminal(now, None, terminal.receive_seq);
                }
            }
            self.sync_bg(cmd_id);
        }
        self.deps
            .registry
            .complete(cmd_id, result, &self.wall_iso());
        if self.reboot_recovery.is_some() {
            effects.extend(self.reboot_recovery_tick(now));
        }
        effects
    }

    /// `_on_command_flush`／`_on_detached` 的佇列終結（FLUSHED_BY_RECOVERY）。
    fn flush_queue(&mut self) {
        self.flush_queue_as("FLUSHED_BY_RECOVERY");
    }

    /// 佇列沖刷（尚未開始的命令以 `code` 結束；停放的命令以 NotSubmitted 結束）。
    fn flush_queue_as(&mut self, code: &str) {
        let _ = self.queue.drain_all();
        self.deferred_file_transfer_rejections.clear();
        self.abort_parked_command();
        self.deps
            .registry
            .flush_session(&self.sid, code, &self.wall_iso());
    }

    /// `_transition_to_attached`：READY → ATTACHED（drain 中或 FLASHING／RELEASED 不覆寫）。
    fn transition_to_attached(&mut self, reason: &str, now: Mono) {
        if self.stop.is_some() || self.pending_open_stop.is_some() {
            return;
        }
        if matches!(self.state, SessionState::Flashing | SessionState::Released) {
            return;
        }
        // C2：READY 時的佇列沖刷與解除註冊由 `set_state` 處理。
        self.set_state(SessionState::Attached, now);
        self.set_last_error(Some(reason.to_string()), None);
        self.recovering = false;
        self.pending_auto_login = false;
    }

    // ---------------- recover ----------------

    fn recover_request(
        &mut self,
        timeout_s: f64,
        force: bool,
        reply: Reply,
        now: Mono,
    ) -> Vec<Effect> {
        use crate::recover::{plan_recover, plan_resets_progress, RecoverPlan, RecoverRequest};
        // issue 384：人工 recover 結束開埠取消後的取消原因等待與改指吸收窗口。
        self.clear_rebound_markers();
        // issue 364 R3：明示 session recover（含 force）時所有在途 human 行歸零。
        self.clear_human_lines();
        let flash_busy = self.flash_busy();
        let plan = plan_recover(
            self.state.as_str(),
            self.generations.conn_epoch.is_some(),
            self.drain_in_progress(),
            self.device_present,
            self.release_protected(),
            flash_busy,
            &self.profile.com,
            &RecoverRequest { timeout_s, force },
        );
        if plan_resets_progress(&plan) {
            // 顯式人工 recover 為重新介入：清 reprobe 上限／進度（Finding 4）、允許帳密再告警一次（#140）。
            self.reset_reprobe_progress();
            self.credentials_warned = false;
        }
        if matches!(
            &plan,
            RecoverPlan::Reattach
                | RecoverPlan::Force
                | RecoverPlan::Reprobe
                | RecoverPlan::ReadyKeys
        ) {
            self.invalidate_self_test_evidence();
        }
        // 分支只依 `plan_recover`（審查 a0cad06_4221ba2 a6b24f7-4：不另以 conn_epoch／state 重算一份）。
        match plan {
            RecoverPlan::DrainBusy => {
                vec![Effect::Reply(reply, Ok(self.session_recovering_reply(now)))]
            }
            RecoverPlan::Reply(mut out) => {
                if out.get("released").is_some() {
                    self.return_to_released(now);
                }
                out.insert("session", self.session_value(now));
                vec![Effect::Reply(reply, Ok(out))]
            }
            RecoverPlan::Reattach => {
                let reattach_reply = |core: &Self| {
                    pydict! {
                        "ok" => true,
                        "recovering" => false,
                        "action" => "REATTACH",
                        "session" => core.session_value(now),
                    }
                };
                if self.actor_open_path().is_some()
                    || self.close_unconfirmed()
                    // W6 worker 開埠／PROBE 中（等 offer）：同在途 attach（Python `_spawn_attach` 去重，`:4115-4116`）。
                    || self.external_offer_pending
                {
                    // attach 已在進行（開檔中）：Python `_spawn_attach` 對 in-flight attach 直接返回，回應仍是
                    // REATTACH；不重複發 `OpenBridge`（審查 F29）。wp510 第 13 項：未確認關閉的 by_id 同樣由
                    // `_spawn_attach` 早退（`origin/main:sw_core/session_manager.py:7970-7976`、`:4113-4114`）。
                    self.set_last_error(None, None);
                    self.set_state(SessionState::Attaching, now);
                    if !self.close_unconfirmed() {
                        // 0.5.3 收斂（Q1）：在途的開埠或 W6 外部 attach 若沒有留下 bridge（失敗、被取消），沒有人會再把 ATTACHING
                        // 推進；記下欠重開，在途結算後以目前路徑重開一次（有 bridge 時由 `converge` 取消）。
                        self.owe_reopen(OwedReopen::Direct);
                    }
                    return vec![Effect::Reply(reply, Ok(reattach_reply(self)))];
                }
                let real_path = self
                    .known_real_path
                    .clone()
                    .unwrap_or_else(|| self.profile.device_by_id.clone());
                if let Some(token) = self.external_attach {
                    // 本 session 持有尚未開埠的帳本紀錄（bind 改綁到 parked、`DeviceOnline` 之前等；審查 P8-7bb9935-1）：
                    // Python `_spawn_attach` 由同一作業的 handle 續行，不另開（`origin/main:sw_core/session_manager.py:4115-4116`、
                    // `:4852-4854`）。以 `ClaimCustody` 認領原 handle；已有取消者在收尾（`ClaimForStop` 已發）時不認領，
                    // 等其終態後才重開（同單次在途）。
                    self.set_last_error(None, None);
                    if self.external_claimed {
                        self.set_state(SessionState::Attaching, now);
                        self.owe_reopen(OwedReopen::Direct);
                        return vec![Effect::Reply(reply, Ok(reattach_reply(self)))];
                    }
                    let open = self.custody_open_effect(token, &real_path, now);
                    return vec![open, Effect::Reply(reply, Ok(reattach_reply(self)))];
                }
                if !self.retired_drains.is_empty() {
                    // 單次在途（設計 DR-8 a；審查 P8-7bb9935-2）：退休 bridge 或帳本紀錄的 handle 尚未確認關閉，recover 不另開
                    // 第二個 handle；回條（`handle_closed:true`）到了才以目前路徑重開（`try_converge`）。Python `_spawn_attach`
                    // 遇同 by_id 在途作業即去重，由該作業結束後的重試開埠（`:4115-4116`、`:4126-4145`）。
                    self.set_last_error(None, None);
                    self.set_state(SessionState::Attaching, now);
                    self.owe_reopen(OwedReopen::Direct);
                    return vec![Effect::Reply(reply, Ok(reattach_reply(self)))];
                }
                self.set_last_error(None, None);
                self.generations.fsm_gen = self.generations.fsm_gen.saturating_add(1);
                self.open_generation = self.generations.fsm_gen;
                self.open_real_path = Some(real_path.clone());
                self.set_state(SessionState::Attaching, now);
                vec![
                    Effect::OpenBridge {
                        dev: DevicePath(real_path),
                        cfg: self.serial_config(),
                        precheck_holders: false,
                        password_regex: self.password_regex.clone(),
                        unlock_env: self.profile.template.console_unlock_env.clone(),
                    },
                    Effect::Reply(reply, Ok(reattach_reply(self))),
                ]
            }
            RecoverPlan::Force => {
                // DF-20／D3：受理的 recover 先使舊 agent lease 失效，再啟動 clear 與 timer 輪詢。
                self.invalidate_agent_lease_df20();
                self.start_force_recover(reply, ForceKind::Direct, now)
            }
            RecoverPlan::Reprobe => {
                // DF-20／D3：既有 bridge 重探同樣先撤銷舊 agent lease。
                self.invalidate_agent_lease_df20();
                self.reprobe_existing_bridge(reply, ReprobeWaiter::Recover { force: false }, now)
            }
            RecoverPlan::ReadyKeys => {
                // DF-20／D3：READY 救援鍵送出前使舊 agent lease 失效。
                self.invalidate_agent_lease_df20();
                // issue 325（BC-38 R7、BC-37 U5／L5）：剛失效的若是 boot_interrupt lease，送救援鍵之前先依 R7 評估。停在
                // bootloader 即收斂為 BOOTLOADER_STUCK，這次 recover 改照 ATTACHED 的分支處理：不帶 `--force` 走重探出口
                // （鎖定中、尾行不像 prompt → BOOTLOADER_STUCK、零 TX），不把救援鍵送進 bootloader；`--force` 不變（Force）。
                self.resume_after_boot_lease(now);
                self.converge_boot_lease_end_before_rescue(now);
                if self.state != SessionState::Ready {
                    if force {
                        return self.start_force_recover(reply, ForceKind::Direct, now);
                    }
                    return self.reprobe_existing_bridge(
                        reply,
                        ReprobeWaiter::Recover { force: false },
                        now,
                    );
                }
                // Python `recover_session` READY 分支不看 `foreground_busy`：救援鍵與在途命令並行（審查 F25）。
                let grant = self.new_grant(None);
                self.pending_ops
                    .insert(grant.op_id, PendingOp::Recover { reply });
                self.side_ops.insert(grant.op_id, grant.clone());
                vec![Effect::StartOp {
                    grant,
                    spec: OpSpec::Recover { timeout_s, force },
                }]
            }
        }
    }

    /// READY recover 的 `_recover_after_failure` 結算（source `system:recover`、cmd_id 空）。
    fn finish_recover(&mut self, reply: Reply, outcome: OpOutcome, now: Mono) -> Vec<Effect> {
        match outcome {
            OpOutcome::Recovered { key, stdout, .. } => {
                self.human_gate_mark_recovered_flush();
                self.flush_queue();
                vec![Effect::Reply(
                    reply,
                    Ok(pydict! {
                        "ok" => true,
                        "error_code" => "PROMPT_TIMEOUT_RECOVERED",
                        "stdout" => stdout,
                        "partial" => true,
                        "recovery_action" => key,
                    }),
                )]
            }
            OpOutcome::PromptTimeout { .. } => {
                if self.is_passthrough() {
                    return vec![Effect::Reply(reply, Ok(prompt_timeout_none()))];
                }
                self.transition_to_attached("PROMPT_TIMEOUT", now);
                self.start_force_recover(reply, ForceKind::AfterPromptTimeout, now)
            }
            OpOutcome::CommandResult(result) => vec![Effect::Reply(reply, Ok(result))],
            OpOutcome::Error(error) => {
                if !self.ready_recover_queue_barrier_active() {
                    self.reject_deferred_file_transfer_commands(now);
                }
                vec![Effect::Reply(reply, Err(error))]
            }
            OpOutcome::Panicked { message } => {
                if !self.ready_recover_queue_barrier_active() {
                    self.reject_deferred_file_transfer_commands(now);
                }
                vec![Effect::Reply(reply, Err(PyErr::value_error(message)))]
            }
            _ => vec![Effect::Reply(reply, Ok(prompt_timeout_none()))],
        }
    }

    /// `_force_recover`：clear＋reattach，之後 `FORCE_RECOVER_POLLS` 次、每 `FORCE_RECOVER_POLL_S` 檢查一次 READY。
    /// 並發的 force 各自輪詢（Python 各 thread 獨立）；clear 遇進行中的 drain 不另起 drain（06 去重）。
    fn start_force_recover(&mut self, reply: Reply, kind: ForceKind, now: Mono) -> Vec<Effect> {
        self.next_force_id = self.next_force_id.saturating_add(1);
        let id = self.next_force_id;
        self.force_recover.push(ForceRecover { id, reply, kind });
        // Python `clear_session`：既有 drain（`_pending_drain`）或無 bridge → 立即返回；本次新建 drain →
        // `_await_drain` 等回條（≤ DRAIN_TIMEOUT_MS）。輪詢格以 clear 返回為起點。
        let existing = self.stop.is_some() || self.pending_open_stop.is_some();
        let mut effects = self.begin_stop(StopKind::Clear, None, now).0;
        if !existing && self.clear_drain_in_progress() {
            self.force_poll_after_clear.push(id);
        } else {
            effects.push(self.schedule_force_poll(id, 1, now));
        }
        effects
    }

    /// 本 session 有未結束（未 stalled）的 clear drain。stalled＝Python `_await_drain` 已以逾時返回。
    fn clear_drain_in_progress(&self) -> bool {
        self.stop
            .as_ref()
            .is_some_and(|stop| stop.kind == StopKind::Clear && !stop.stalled)
            || self
                .pending_open_stop
                .as_ref()
                .is_some_and(|pending| pending.kind == StopKind::Clear && !pending.stalled)
    }

    /// clear drain 結束（回條、逾時 stalled 或被其他 stop 取代）時，替等待中的 force 排第 1 次輪詢。
    fn release_force_polls(&mut self, now: Mono) -> Vec<Effect> {
        if self.force_poll_after_clear.is_empty() || self.clear_drain_in_progress() {
            return Vec::new();
        }
        std::mem::take(&mut self.force_poll_after_clear)
            .into_iter()
            .map(|id| self.schedule_force_poll(id, 1, now))
            .collect()
    }

    fn schedule_force_poll(&self, id: u64, n: u32, now: Mono) -> Effect {
        let step = (sw_proto::constants::FORCE_RECOVER_POLL_S * 1e9).round() as Mono;
        Effect::Schedule {
            at: now.saturating_add(step),
            ev: TimerEvent::ForceRecoverPoll { id, n },
        }
    }

    /// 第 `n` 次輪詢（`time.sleep(1.0)` 後 `get_session_state`）：READY → 恢復；第 `FORCE_RECOVER_POLLS` 次仍未 READY →
    /// 逾時；否則排下一次。等待者已不存在（過期 id）即忽略。
    fn force_recover_poll(&mut self, id: u64, n: u32, now: Mono) -> Vec<Effect> {
        let Some(pos) = self.force_recover.iter().position(|w| w.id == id) else {
            return Vec::new();
        };
        let ready = self.state == SessionState::Ready && !self.drain_in_progress();
        if ready || n >= sw_proto::constants::FORCE_RECOVER_POLLS {
            let pending = self.force_recover.remove(pos);
            return self.answer_force_recover(pending, ready, now);
        }
        vec![self.schedule_force_poll(id, n + 1, now)]
    }

    fn answer_force_recover(
        &mut self,
        pending: ForceRecover,
        recovered: bool,
        now: Mono,
    ) -> Vec<Effect> {
        let session = self.session_value(now);
        let result = match (pending.kind, recovered) {
            (ForceKind::Direct, recovered) => {
                let PyValue::Dict(session) = session else {
                    unreachable!("session_value 恆為 dict")
                };
                crate::recover::force_reply(recovered, Some(session))
            }
            (ForceKind::AfterPromptTimeout, true) => pydict! {
                "ok" => true,
                "error_code" => "PROMPT_TIMEOUT_FORCE_RECOVERED",
                "partial" => true,
                "recovery_action" => "FORCE_CLEAR_REATTACH",
                "session" => session,
            },
            (ForceKind::AfterPromptTimeout, false) => prompt_timeout_none(),
        };
        vec![Effect::Reply(pending.reply, Ok(result))]
    }

    /// 再探等待者的回應（attach：`_attach_state_result`；recover：REPROBE payload，SC-34）。
    fn reprobe_reply(&mut self, reply: Reply, kind: ReprobeWaiter, now: Mono) -> Vec<Effect> {
        match kind {
            ReprobeWaiter::Attach => vec![Effect::Reply(reply, Ok(self.attach_state_result(now)))],
            ReprobeWaiter::Recover { force } => {
                if matches!(self.state, SessionState::Flashing | SessionState::Released) {
                    if force {
                        return self.start_force_recover(reply, ForceKind::Direct, now);
                    }
                    let mut out = pydict! { "ok" => false, "error_code" => "STATE_CHANGED" };
                    out.insert("session", self.session_value(now));
                    return vec![Effect::Reply(reply, Ok(out))];
                }
                let recovered = self.state == SessionState::Ready;
                let mut payload = pydict! {
                    "ok" => true,
                    "recovering" => false,
                    "action" => "REPROBE",
                    "recovered" => recovered,
                    "session" => self.session_value(now),
                };
                if !recovered {
                    payload.insert("error_code", PyValue::from("SESSION_NOT_READY"));
                    payload.insert("last_error", option_string(self.last_error.as_deref()));
                    payload.insert(
                        "last_error_detail",
                        option_string(self.last_error_detail.as_deref()),
                    );
                    let matched = if self.is_passthrough() {
                        None
                    } else {
                        self.bootloader_evidence()
                    };
                    if matched.is_some() || self.last_error.as_deref() == Some("BOOTLOADER_STUCK") {
                        payload.insert("classification", PyValue::from("BOOTLOADER"));
                        payload.insert("recommended_action", PyValue::from("recover_interactive"));
                        if let Some(matched) = matched {
                            payload.insert("matched_prompt", PyValue::from(matched));
                        }
                    }
                    if force {
                        return self.start_force_recover(reply, ForceKind::Direct, now);
                    }
                }
                vec![Effect::Reply(reply, Ok(payload))]
            }
        }
    }

    /// issue 326（BC-37 U1／U5）：板子停在 bootloader 的唯一出口——首次 attach、`session recover`、自動重探、READY
    /// 再確認與 reboot 恢復共用。`ATTACHED`、`last_error=BOOTLOADER_STUCK`、`last_error_detail=matched_prompt=<樣式>`；
    /// 重探次數耗盡、不排下一次，READY 再確認以失敗結束。U7 改版 L1：鎖定本連線（[`BootloaderLock`]）；已鎖定時沿用
    /// 原本的判斷起點與命中的樣式（尾行已不是 bootloader 尾行時，例如手動確認失敗）。
    fn converge_bootloader_stuck(&mut self, now: Mono) {
        let held = self
            .bootloader_lock
            .take()
            .filter(|lock| Some(lock.epoch) == self.generations.conn_epoch);
        let detail = self
            .bootloader_evidence()
            .map(|matched| format!("matched_prompt={matched}"))
            .or_else(|| held.as_ref().and_then(|lock| lock.detail.clone()));
        self.recovering = false;
        self.pending_auto_login = false;
        self.reboot_recovery = None;
        self.set_last_error(
            Some(crate::login_fsm::BOOTLOADER_STUCK.into()),
            detail.clone(),
        );
        if self.state != SessionState::Attached {
            // C2：由 READY 轉來時佇列在 `set_state` 沖刷並解除註冊（不留在 `accepted`，也不在日後回 READY 時誤送）；READY
            // 再確認在走到這裡之前已先轉 ATTACHED，同樣已由那次 `set_state` 沖刷。
            self.set_state(SessionState::Attached, now);
        }
        self.reprobe.exhausted = true;
        self.reprobe.next_reprobe_at = None;
        self.busy_reprobe.cancel_planned();
        if let Some(epoch) = self.generations.conn_epoch {
            self.bootloader_lock = Some(BootloaderLock {
                epoch,
                scan_from: held
                    .map_or_else(|| self.deps.rx.last_line_start(), |lock| lock.scan_from),
                detail,
            });
        }
        if self.quiet.expire(now, true) {
            self.deps.fence.with(|f| f.reconfirm_pending = false);
        }
    }

    /// issue 326（BC-37 U7 改版 L1／L2）：本連線鎖定中——鎖定屬於目前的 bridge、session 為 `ATTACHED` 且 `last_error`
    /// 仍是 BOOTLOADER_STUCK。`recover --force` 等明確覆寫 `last_error` 的路徑即視同解除。
    fn bootloader_locked(&self) -> bool {
        self.state == SessionState::Attached
            && self.last_error.as_deref() == Some(crate::login_fsm::BOOTLOADER_STUCK)
            && self
                .bootloader_lock
                .as_ref()
                .is_some_and(|lock| Some(lock.epoch) == self.generations.conn_epoch)
    }

    /// issue 326（BC-37 U7 改版 L3／L4）：`ATTACHED` 時每塊 RX 處理完的鎖定判斷（呼叫端已限定 `ATTACHED`）。
    ///
    /// - 鎖定中：以 [`crate::quiet_gate::bootloader_exit_evidence`] 判斷自上次判斷起點以後的文字；有正面證據即解除並
    ///   重新開始確認（`PROMPT_UNAVAILABLE`、重探進度歸零），否則把起點移到目前最後一行的開頭。
    /// - 未鎖定、可自動重探的 `last_error`、沒有登入在途且沒有停止待決：尾行是 bootloader 尾行 → 立即收斂並鎖定，
    ///   不等到送出前才看、不先送空行（L4、L8）。
    fn bootloader_lock_on_rx(&mut self, now: Mono) {
        if self.bootloader_locked() {
            let Some(lock) = self.bootloader_lock.as_mut() else {
                return;
            };
            let (text, next) = self.deps.rx.text_since_last_line(lock.scan_from);
            let evidence = crate::quiet_gate::bootloader_exit_evidence(
                &text,
                &self.patterns,
                self.patterns.bootloader_or_fallback(),
            );
            if evidence.is_none() {
                lock.scan_from = next;
                return;
            }
            self.bootloader_lock = None;
            self.set_last_error(Some("PROMPT_UNAVAILABLE".into()), None);
            self.reset_reprobe_progress();
            // 不提前返回：L4「含剛解除者」——同一塊 RX 處理完尾行若是 bootloader 尾行，下面立即再鎖定。解除判斷已先排除
            // 這種尾行，這裡只在兩處讀到的視窗範圍不同時才會再鎖定。
        }
        if !self.shutdown_requested
            && self.stop.is_none()
            && self.pending_open_stop.is_none()
            && self.login_run.is_none()
            && !self.is_passthrough()
            && crate::reprobe::is_reprobe_prompt_error("ATTACHED", self.last_error.as_deref())
            && self.bootloader_evidence().is_some()
        {
            self.reprobe.inflight = false;
            self.converge_bootloader_stuck(now);
        }
    }

    /// issue 326（BC-37 U5）：READY 再確認已以失敗結束（期限、次數或強制），尾行是 bootloader 尾行 → 同一出口、零 TX。
    /// 看狀態而不看「本次翻轉」：期限可能先由 submit／execute 的 gate 判定，之後每個 tick 仍會補收斂。登入、前景命令或
    /// READY recover 在途時等它們自己結束。
    fn converge_failed_reconfirm_at_bootloader(&mut self, now: Mono) {
        // issue 325（BC-38 R7，V053-f8730cc-3）：boot_interrupt lease 期間（含結束後尚未重新評估）不收斂，lease 結束時由
        // `resume_after_boot_lease` 評估。
        if self.state == SessionState::Ready
            && !self.boot_lease_holds()
            && self.quiet.failed
            && !self.is_passthrough()
            && !self.shutdown_requested
            && self.stop.is_none()
            && self.login_run.is_none()
            && self.foreground.is_none()
            && !self.ready_recover_in_flight()
            && self.bootloader_evidence().is_some()
        {
            self.converge_bootloader_stuck(now);
        }
    }

    /// issue 326（BC-37 U1／U5）：登入 run 被 quiet 或新世代撤銷（`Aborted`，非例外），而尾行是 bootloader 尾行 → 改判
    /// `NotReady(BOOTLOADER_STUCK)`，與其他入口同一出口。U-Boot 的 `U-Boot> ` prompt 本身含開機 banner 字樣，probe 的
    /// 回應一到就 arm quiet，SC-30 隨即撤銷這次 probe；不改判時首次 attach 與 recover 記成 PROMPT_UNAVAILABLE（quiet
    /// 期滿後的自動重探會再送一個空 Enter），reboot 恢復則一直等到逾時。用於 SC-30 的撤銷與 reboot 恢復的結果；其餘結果
    /// 原樣回傳。
    fn bootloader_abort_as_stuck(
        &self,
        result: crate::login_fsm::LoginOutcome,
    ) -> crate::login_fsm::LoginOutcome {
        use crate::login_fsm::{LoginAbort, LoginOutcome};
        let revoked = matches!(
            result,
            LoginOutcome::Aborted(LoginAbort::Refused(_) | LoginAbort::Cancelled)
        ) && login_exception(&result).is_none();
        // U7 改版 L8：shutdown 或有停止待決時不改判（V053-30b717b-1）。
        let stopping =
            self.shutdown_requested || self.stop.is_some() || self.pending_open_stop.is_some();
        if revoked && !stopping && self.bootloader_evidence().is_some() {
            LoginOutcome::NotReady(crate::login_fsm::BOOTLOADER_STUCK.into())
        } else {
            result
        }
    }

    /// issue 326（BC-37 U7 改版 L5）：鎖定中的手動確認只在尾行像 prompt 時送出（[`crate::quiet_gate::prompt_like_tail`]）。
    fn prompt_like_tail(&self) -> bool {
        crate::quiet_gate::prompt_like_tail(
            &self.deps.rx.tail(BOOTLOADER_RX_TAIL_CHARS),
            &self.patterns,
            self.patterns.bootloader_or_fallback(),
        )
    }

    /// `_bootloader_evidence`：RX tail 尾行命中 bootloader prompt（缺配置時退回 `UBOOT_FALLBACK_PROMPTS`）。
    /// issue 326：判斷本身為共用函式 [`crate::quiet_gate::bootloader_tail`]。
    fn bootloader_evidence(&self) -> Option<String> {
        self.generations.conn_epoch?;
        crate::quiet_gate::bootloader_tail(
            &self.deps.rx.tail(BOOTLOADER_RX_TAIL_CHARS),
            self.patterns.bootloader_or_fallback(),
        )
    }

    // ---------------- reboot recovery ----------------

    /// `_spawn_reboot_recovery` 的 actor 驅動版：quiet 期間被動等待（延伸期限至 cap）、其後每 1 s 以
    /// `ensure_ready` 嘗試；期限到 → ATTACHED／`RECOVERY_TIMEOUT`。
    fn reboot_recovery_tick(&mut self, now: Mono) -> Vec<Effect> {
        if self.reboot_recovery.is_some()
            && self.state == SessionState::Recovering
            && self.recovering
            && self.boot_lease_holds()
        {
            // issue 325（BC-38 R3）：boot_interrupt lease 期間 reboot 恢復不送 TX、不判逾時；lease 結束後由
            // `resume_after_boot_lease` 重新評估並重設期限（結束時 op 仍在途則等它結束，V053-f8730cc-2）。
            return Vec::new();
        }
        let hold_until = self.reboot_recovery.as_ref().map_or(0, |rr| self.recovery_hold_until(rr));
        // issue 483：human 輸入還沒結算時不送探測，否則換行會緊跟在沒有結束的半行後面。期限照算。
        let human_tx_unsettled = self.human_tx_unsettled();
        let Some(rr) = self.reboot_recovery.as_mut() else {
            return Vec::new();
        };
        if self.state != SessionState::Recovering || !self.recovering {
            self.reboot_recovery = None;
            return Vec::new();
        }
        if self.stop.is_some() || self.pending_open_stop.is_some() || self.login_run.is_some() {
            return Vec::new();
        }
        // `_reboot_recovery`：quiet_active＝`_boot_quiet_blocks_probe`（console unlock 不延長、不等待）。
        let quiet_blocks = boot_quiet_blocks_probe(&self.quiet, &self.profile, now);
        if quiet_blocks {
            let extended = rr
                .deadline
                .max(self.quiet.boot_quiet_until.saturating_add(rr.timeout_ns));
            rr.deadline = extended.min(rr.cap);
        }
        if now < hold_until {
            rr.deadline = rr.deadline.max(hold_until.saturating_add(rr.timeout_ns)).min(rr.cap);
        }
        if now >= rr.deadline {
            return self.finish_reboot_recovery_timeout(now);
        }
        if quiet_blocks || human_tx_unsettled || now < rr.next_attempt.max(hold_until) {
            return Vec::new();
        }
        rr.next_attempt = now.saturating_add(1_000_000_000);
        let Some(epoch) = self.generations.conn_epoch else {
            return Vec::new();
        };
        let auth = resolve_session_auth(
            &self.profile,
            self.deps.env.as_ref(),
            self.deps.read_env_file.as_ref(),
        );
        let (recovery_plan, _) = choose_login_plan(&self.profile, true, auth.clone(), false);
        if credentials_declared_but_unresolved(&self.profile, &auth.1)
            && !matches!(&recovery_plan, LoginPlan::VerifyUnlockedConsole { .. })
        {
            let reason = auth.1.reason;
            let env_file = auth.1.env_file_path.clone().unwrap_or_default();
            let mut effects = self.credentials_warning(reason, &env_file);
            self.set_last_error(Some("CREDENTIALS_UNRESOLVED".into()), None);
            effects.extend(self.finish_reboot_recovery_timeout(now));
            return effects;
        }
        let plan = match recovery_plan {
            plan @ LoginPlan::VerifyUnlockedConsole { .. } => plan,
            // issue 325（BC-38 R12）：probe 的第一個位元組就是空 Enter，U-Boot 會重跑上一個命令；尾行已是 bootloader 尾行時
            // 不送，直接收斂。排除條件同 `login_fsm::at_bootloader`：passthrough（`=> ` 就是正常 prompt）與 console unlock
            // （另有自己的 bootloader 判斷）不變。
            _ if !self.is_passthrough()
                && !self
                    .profile
                    .template
                    .console_unlock_env
                    .as_deref()
                    .is_some_and(|name| !name.is_empty())
                && self.bootloader_evidence().is_some() =>
            {
                self.converge_bootloader_stuck(now);
                return Vec::new();
            }
            _ => LoginPlan::EnsureReady { auth: auth.0 },
        };
        self.begin_login_generation(now);
        self.login_rx_before = Some(self.deps.rx.total_bytes());
        self.begin_login_probe_guard(epoch, self.generations.fsm_gen);
        self.login_run = Some(LoginRun {
            epoch,
            kind: LoginRunKind::RebootRecovery,
            fsm_gen: self.generations.fsm_gen,
            waiters: Vec::new(),
        });
        vec![Effect::StartLogin {
            epoch,
            fsm_gen: self.generations.fsm_gen,
            plan,
        }]
    }

    fn reboot_login_finished(
        &mut self,
        epoch: u64,
        fsm_gen: u64,
        result: crate::login_fsm::LoginOutcome,
        now: Mono,
    ) -> Vec<Effect> {
        self.login_run = None;
        if self.generations.conn_epoch != Some(epoch) || self.state != SessionState::Recovering {
            return self.finish_login_probe_guard(epoch, fsm_gen, now);
        }
        // `_spawn_reboot_recovery`：TX 例外／其他例外 → RECOVERY_ERROR＋WARNING、續迴圈；quiet／新世代撤銷 → continue。
        if let Some((exc, _)) = login_exception(&result) {
            // Python `except TxIncompleteError`（含子類別 TxUnknownError／WalUnavailableError）與 `except Exception` 分開告警。
            let tx_exception = matches!(
                exc.as_str(),
                "TxIncompleteError" | "TxUnknownError" | "WalUnavailableError"
            );
            self.set_last_error(Some("RECOVERY_ERROR".into()), None);
            let mut effects = vec![Effect::Warn(if tx_exception {
                format!(
                    "reboot-recovery ensure_ready TX 例外（session={}）",
                    self.sid
                )
            } else {
                format!(
                    "reboot-recovery ensure_ready 例外（session={}），續迴圈待逾時收尾",
                    self.sid
                )
            })];
            effects.extend(self.finish_login_probe_guard(epoch, fsm_gen, now));
            return effects;
        }
        let mut effects = match self.bootloader_abort_as_stuck(result) {
            crate::login_fsm::LoginOutcome::Ready => {
                self.set_state(SessionState::Ready, now);
                self.confirm_ready();
                self.set_last_error(None, None);
                self.last_ready_at = Some(self.wall_iso());
                self.last_probe_at = Some(self.wall_iso());
                self.recovering = false;
                self.pending_auto_login = false;
                self.reboot_recovery = None;
                vec![Effect::Notify(ManagerNote::SessionReady {
                    sid: self.sid.clone(),
                    via_attach: false,
                })]
            }
            crate::login_fsm::LoginOutcome::CredentialsUnresolved { reason, env_file } => {
                self.reboot_recovery = None;
                self.recovering = false;
                self.pending_auto_login = false;
                self.set_last_error(Some("CREDENTIALS_UNRESOLVED".into()), None);
                self.set_state(SessionState::Attached, now);
                self.credentials_warning(reason, &env_file)
            }
            crate::login_fsm::LoginOutcome::NotReady(error)
            | crate::login_fsm::LoginOutcome::Failed(error) => {
                let stuck = error == crate::login_fsm::BOOTLOADER_STUCK;
                self.set_last_error(Some(error), None);
                if stuck {
                    // issue 326（BC-37 U1）：停在 bootloader 立即收斂，不再每秒送空行（U7）。
                    self.converge_bootloader_stuck(now);
                }
                Vec::new()
            }
            // quiet／新世代撤銷（`_login_tx_refused`）：continue，不記錯（例外已於上方收斂）。
            crate::login_fsm::LoginOutcome::Aborted(_)
            | crate::login_fsm::LoginOutcome::Raised { .. } => Vec::new(),
        };
        effects.extend(self.finish_login_probe_guard(epoch, fsm_gen, now));
        effects
    }

    fn finish_reboot_recovery_timeout(&mut self, now: Mono) -> Vec<Effect> {
        self.reboot_recovery = None;
        self.recovering = false;
        self.pending_auto_login = false;
        if self.generations.conn_epoch.is_none() {
            self.set_state(SessionState::Detached, now);
            self.set_last_error(Some("RECOVERY_TIMEOUT".into()), None);
        } else {
            self.set_state(SessionState::Attached, now);
            if self.last_error.is_none() {
                self.set_last_error(Some("RECOVERY_TIMEOUT".into()), None);
            }
        }
        Vec::new()
    }

    // ---------------- self-test ----------------

    fn finish_self_test(&self, mut result: PyDict) -> PyDict {
        if result.get("command_capable").is_none() {
            result.insert(
                "command_capable",
                PyValue::from(self.profile.template.command_capable()),
            );
        }
        result
    }

    fn autoboot_quiet_self_test(&self, now: Mono) -> PyDict {
        let mut out = pydict! {
            "ok" => true,
            "classification" => "AUTOBOOT_QUIET",
            "session" => self.session_value(now),
            "recommended_action" => "wait",
        };
        Self::extend_pairs(&mut out, self.lease_ctx());
        out
    }

    fn busy_self_test(&self, now: Mono) -> PyDict {
        let interactive_lease = self
            .lease
            .as_ref()
            .is_some_and(|lease| !lease.is_human() && !lease.expired(now));
        let mut out = pydict! {
            "ok" => true,
            "classification" => if interactive_lease { "SESSION_INTERACTIVE_BUSY" } else { "SESSION_BUSY" },
            "session" => self.session_value(now),
            "recommended_action" => "wait",
        };
        Self::extend_pairs(&mut out, self.lease_ctx());
        self.finish_self_test(out)
    }

    fn probe_self_test_result(
        &self,
        ok: bool,
        probe: &PyDict,
        base: &SelfTestBase,
        lease_ctx: Vec<(&'static str, PyValue)>,
        now: Mono,
    ) -> PyDict {
        let attached = option_string(base.attached_real_path.as_deref());
        let current = option_string(base.current_real_path.as_deref());
        let mut out;
        if ok {
            out = pydict! {
                "ok" => true,
                "classification" => "OK",
                "session" => self.session_value(now),
                "attached_real_path" => attached,
                "current_real_path" => current,
                "attached_vtty" => option_string(base.attached_vtty.as_deref()),
                "bridge_generation" => py_int(base.bridge_generation as i128),
                "probe_ok" => true,
                "recommended_action" => "none",
            };
        } else {
            let flood = probe
                .get("rx_bytes_last_10s")
                .cloned()
                .unwrap_or(PyValue::Null);
            let flooded = matches!(&flood, PyValue::Int(PyInt::Small(n)) if *n >= RX_FLOOD_BYTES_PER_10S as i128);
            if flooded {
                out = pydict! {
                    "ok" => true,
                    "classification" => "RX_FLOOD",
                    "session" => self.session_value(now),
                    "attached_real_path" => attached,
                    "current_real_path" => current,
                    "probe_ok" => false,
                    "rx_bytes_last_10s" => flood,
                    "recommended_action" => "wait",
                };
            } else {
                out = pydict! {
                    "ok" => true,
                    "classification" => "TARGET_UNRESPONSIVE",
                    "session" => self.session_value(now),
                    "attached_real_path" => attached,
                    "current_real_path" => current,
                    "probe_ok" => false,
                    "recommended_action" => "recover",
                };
            }
        }
        out.insert(
            "probe_evidence",
            PyValue::Dict(self_test_evidence_dict(probe)),
        );
        Self::extend_pairs(&mut out, lease_ctx);
        out
    }

    fn self_test_request(
        &mut self,
        timeout_s: f64,
        strict_human_lock: bool,
        reply: Reply,
        now: Mono,
    ) -> Vec<Effect> {
        // issue 364 R7：human 行在途時立即回被動忙碌（零 probe TX、不 suspend human、不更新 last_probe_at）。
        if self.human_line_in_flight(now) {
            return vec![Effect::Reply(reply, Ok(self.human_line_busy_self_test(now)))];
        }
        if self.state != SessionState::Released
            && !self.recovering
            && self.state != SessionState::Recovering
            && !self.self_test_busy(now)
        {
            // 忙碌 self-test 是唯讀 wait 回覆；若前景 op 已 suspend human owner，RPC refresh 會把
            // `interactive_owner=None` 誤判為 lease 遺失，撤銷正在執行的 op 授權並丟棄 deferred bytes。
            self.refresh_lease(now);
        }
        let holder = if self.state == SessionState::Released {
            match (
                &self.self_test_probes.holders,
                self.known_real_path.as_deref(),
            ) {
                (Some(probe), Some(path)) => Some(probe.probe_holders(path)),
                _ => None,
            }
        } else {
            None
        };
        let ctx = SelfTestCtx {
            device_present: self.device_present,
            holder,
            by_id_realpath: self.known_real_path.clone(),
            vtty_alive: self.vtty_alive(),
            bridge: self.generations.conn_epoch.and_then(|epoch| {
                self.self_test_probes
                    .bridge_snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot(epoch))
            }),
            strict_human_lock,
            now,
        };
        match self.self_test_pre_probe(&ctx) {
            Ok(result) => vec![Effect::Reply(reply, Ok(self.finish_self_test(result)))],
            Err(_) if self.self_test_busy(now) => {
                vec![Effect::Reply(reply, Ok(self.busy_self_test(now)))]
            }
            Err(need) => {
                // command start 與 Shutdown 共用同一 admission 邊界；probe 的 grant、pending、前景槽與 Fence owner
                // 在發出 StartOp 前一次完成。
                let fence = Arc::clone(&self.deps.fence);
                let _start_gate = fence.lock_command_start();
                if fence.shutdown_started_published() {
                    return vec![Effect::Reply(reply, Ok(flushed_by_shutdown_reply()))];
                }
                let rng = self.deps.rng.clone();
                let sequence = self.next_op_id;
                let mut fill = |bytes: &mut [u8]| {
                    rng(bytes);
                    for (index, byte) in bytes.iter_mut().take(8).enumerate() {
                        *byte ^= ((sequence >> (index * 8)) & 0xff) as u8;
                    }
                };
                let nonce: String = uuid4_hex(&mut fill).chars().take(8).collect();
                let marker_nonce = uuid4_hex(&mut fill);
                let probe = self
                    .profile
                    .template
                    .ready_probe
                    .replace("${nonce}", &nonce);
                let probe_len = self_test_probe_payload(&probe, &marker_nonce).len();
                self.last_probe_at = Some(self.wall_iso());
                // 增補 #12：有 human lease 時只 suspend、不動 admission（`session_manager.py:7430,7454`）。
                // 旗標隨本 op 保存（Python 為 `self_test` 的區域變數），完成時只結算自己的 suspend。
                let suspended = self.self_test_suspend_begin();
                let grant = self.new_grant(None);
                let evidence_gen = self.self_test_evidence_gen;
                self.pending_ops.insert(
                    grant.op_id,
                    PendingOp::SelfTest {
                        reply,
                        probe_len,
                        base: need.base,
                        lease_ctx: self.lease_ctx(),
                        suspended,
                        epoch: grant.epoch,
                        owner_gen: grant.owner_gen,
                        fsm_gen: grant.fsm_gen,
                        evidence_gen,
                    },
                );
                self.foreground = Some(grant.clone());
                self.foreground_reboot = false;
                fence.with(|state| state.self_test_probe_owner = Some(grant.op_id));
                vec![Effect::StartOp {
                    grant,
                    spec: OpSpec::SelfTestProbe {
                        timeout_s,
                        probe,
                        marker_nonce,
                    },
                }]
            }
        }
    }

    /// 05 §11 順序 0–15 的 probe 前分類（`classify_pre_probe` 的本體）。
    fn self_test_busy(&self, now: Mono) -> bool {
        if self.fg_slot_busy()
            || self
                .deps
                .fence
                .try_with(|fence| fence.self_test_probe_owner.is_some())
                .unwrap_or(true)
            || self.login_run.is_some()
            || self.pending_auto_login
            || self.replay_parked.is_some()
            || self.queue.has_accepted(&self.deps.registry)
            || self.pending_ops.iter().any(|(op_id, op)| {
                matches!(op, PendingOp::Recover { .. }) && self.recover_side_op_may_submit(*op_id)
            })
            || self.background_cmd_ids.iter().any(|id| {
                self.background
                    .get(id)
                    .is_some_and(|capture| capture.status == "active")
            })
            || self
                .lease
                .as_ref()
                .is_some_and(|lease| !lease.is_human() && !lease.expired(now))
        {
            return true;
        }
        false
    }

    /// 使目前 probe 的證據與尚未提交的 TX 授權失效，但保留其 waiter 與前景槽供 runner 收尾。
    fn invalidate_self_test_evidence(&mut self) {
        self.self_test_evidence_gen = self.self_test_evidence_gen.saturating_add(1);
    }

    /// 只撤銷指定 probe 的 Fence 授權，晚到的 op 不得清除其他 owner。
    fn clear_self_test_probe_owner(&self, op_id: OpId) {
        self.deps.fence.with(|fence| {
            if fence.self_test_probe_owner == Some(op_id) {
                fence.self_test_probe_owner = None;
            }
        });
    }

    fn self_test_result_is_current(
        &self,
        op_id: OpId,
        epoch: u64,
        owner_gen: u64,
        fsm_gen: u64,
        evidence_gen: u64,
        base: &SelfTestBase,
    ) -> bool {
        let actor_current = self.foreground.as_ref().is_some_and(|grant| {
            grant.op_id == op_id
                && grant.epoch == epoch
                && grant.owner_gen == owner_gen
                && grant.fsm_gen == fsm_gen
        }) && self.generations.conn_epoch == Some(epoch)
            && self.generations.owner_gen == owner_gen
            && self.generations.fsm_gen == fsm_gen
            && self.generations.bridge_generation == base.bridge_generation
            && self.self_test_evidence_gen == evidence_gen;
        if !actor_current || self.deps.fence.shutdown_started_published() {
            return false;
        }
        self.deps
            .fence
            .try_with(|fence| {
                fence.active_epoch == Some(epoch)
                    && fence.owner_gen == owner_gen
                    && fence.fsm_gen == fsm_gen
                    && fence.self_test_probe_owner == Some(op_id)
                    && !fence.frozen
                    && !fence.quiet_active
                    && !fence.cancelled.contains(&op_id)
            })
            .unwrap_or(false)
    }

    /// Recover 尚未撤銷且 bridge epoch 有效時維持 busy；暫時的 Fence admission 限制不代表資格已撤銷。
    /// `self_test_pre_probe` 已先確認目前 bridge snapshot 健康；此處不得等待 OS submit 持有的 Fence lock。
    fn recover_side_op_may_submit(&self, op_id: OpId) -> bool {
        let Some(grant) = self
            .side_ops
            .get(&op_id)
            .filter(|grant| grant.op_id == op_id)
        else {
            return false;
        };
        if self.generations.conn_epoch != Some(grant.epoch)
            || self.deps.fence.shutdown_started_published()
        {
            return false;
        }

        // `SystemRecoverKey` 的資格只在連線 epoch 失效、op 被撤銷或 shutdown 開始時消失。
        // quiet、WAL unhealthy、暫時凍結等 admission gate 可能在 Recover 後續鍵提交前解除，不能提前讓 probe 插隊。
        match self.deps.fence.try_with(|fence| {
            !self.deps.fence.shutdown_started_published()
                && fence.active_epoch == Some(grant.epoch)
                && !fence.cancelled.contains(&op_id)
        }) {
            Some(eligible) => eligible,
            // FenceSubmitGate 在 OS 提交期間持鎖；把未知的即時快照保守視為仍有效，避免阻塞 actor。
            None => !self.deps.fence.shutdown_started_published(),
        }
    }

    pub(crate) fn self_test_pre_probe(&self, ctx: &SelfTestCtx) -> Result<PyDict, NeedProbe> {
        let now = ctx.now;
        let session = self.session_value(now);
        let transport_stall = match &session {
            PyValue::Dict(session) => session.get("transport_health").filter(|health| {
                matches!(health, PyValue::Dict(health)
                    if health.get("status").and_then(PyValue::as_str) == Some("stall_suspected"))
            }),
            _ => None,
        }
        .cloned();
        if self.state == SessionState::Released {
            let (pids, unknown) = match &ctx.holder {
                Some(holder) => (holder.pids.clone(), holder.holder_unknown),
                None => (Vec::new(), false),
            };
            // BC-04：holder 不明不得當作安全證明。
            let reclaimable = pids.is_empty() && !unknown;
            let external = if pids.is_empty() {
                PyValue::from("none")
            } else {
                PyValue::List(pids.iter().map(|p| py_int(*p as i128)).collect())
            };
            let mut out = pydict! {
                "ok" => true,
                "classification" => "RELEASED",
                "session" => session,
                "released_by" => option_string(self.released_by.as_deref()),
                "released_at" => option_string(self.released_at.as_deref()),
                "reason" => self.released_reason.clone(),
                "external_holder" => external,
                "reclaimable" => reclaimable,
                "recommended_action" => if reclaimable { "device_attach" } else { "wait_external_flash" },
            };
            Self::extend_pairs(&mut out, Self::empty_lease_ctx());
            return Ok(out);
        }
        let lease_ctx = self.lease_ctx();
        let simple = |classification: &str, action: &str, extra: Vec<(&'static str, PyValue)>| {
            let mut out = pydict! {
                "ok" => true,
                "classification" => classification,
                "session" => session.clone(),
            };
            Self::extend_pairs(&mut out, extra);
            out.insert("recommended_action", PyValue::from(action));
            Self::extend_pairs(&mut out, lease_ctx.clone());
            out
        };
        if self.recovering || self.state == SessionState::Recovering {
            return Ok(simple("SESSION_RECOVERING", "wait", Vec::new()));
        }
        if ctx.strict_human_lock {
            if let Some(lease) = self.lease.as_ref().filter(|l| l.is_human()) {
                let mut out = pydict! {
                    "ok" => true,
                    "classification" => "HUMAN_INTERACTIVE_ACTIVE",
                    "interactive_id" => lease.interactive_id.clone(),
                    "session" => session.clone(),
                    "recommended_action" => "wait_or_detach_console",
                };
                Self::extend_pairs(&mut out, lease_ctx.clone());
                return Ok(out);
            }
        }
        if !ctx.device_present {
            return Ok(simple("DEVICE_MISSING", "check_cable_or_bind", Vec::new()));
        }
        let current = option_string(ctx.by_id_realpath.as_deref());
        if let Some(attached) = self.attached_real_path.as_deref() {
            if ctx.by_id_realpath.as_deref() != Some(attached) {
                return Ok(simple(
                    "DEVICE_REBOUND_REQUIRED",
                    "reattach",
                    vec![
                        ("attached_real_path", PyValue::from(attached)),
                        ("current_real_path", current),
                    ],
                ));
            }
        }
        if self.generations.conn_epoch.is_none() {
            return Ok(simple(
                "BRIDGE_DOWN",
                "attach",
                vec![("current_real_path", current)],
            ));
        }
        // Python：bridge 物件仍在但 `snapshot()` 的 running／serial_alive 為假 → BRIDGE_DOWN／recover，零 probe。
        if ctx
            .bridge
            .is_some_and(|snapshot| !snapshot.running || !snapshot.serial_alive)
        {
            return Ok(simple(
                "BRIDGE_DOWN",
                "recover",
                vec![("current_real_path", current)],
            ));
        }
        let attached_vtty = option_string(self.current_vtty());
        if ctx.vtty_alive == Some(false) {
            return Ok(simple(
                "VTTY_STALE",
                "console_attach",
                vec![("attached_vtty", attached_vtty)],
            ));
        }
        let attached = option_string(self.attached_real_path.as_deref());
        let bridge_generation = py_int(self.generations.bridge_generation as i128);
        let bridge_keys = || {
            vec![
                ("attached_real_path", attached.clone()),
                ("current_real_path", current.clone()),
                ("attached_vtty", attached_vtty.clone()),
                ("bridge_generation", bridge_generation.clone()),
            ]
        };
        if self.is_passthrough() && self.state == SessionState::Ready {
            return Ok(simple("PASSTHROUGH", "none", bridge_keys()));
        }
        if self.state == SessionState::Attached {
            let mut extra: Vec<(&'static str, PyValue)> = Vec::new();
            let (classification, action) = if self.is_passthrough() {
                let elapsed = self
                    .quiet_since
                    .map(|t| now.saturating_sub(t) as f64 / 1_000_000_000.0)
                    .unwrap_or(0.0);
                extra.push((
                    "passthrough_ready_in_s",
                    PyValue::from(py_round((PASSTHROUGH_READY_QUIET_S - elapsed).max(0.0), 1)),
                ));
                // #181（Python `_suggest_profile_from_rx`）：fallback 為未經量測的 catch-all——RX 命中某個非
                // passthrough template 的 prompt 時給出可執行的出口（審查 F31）。
                match (self.profile_source == "fallback")
                    .then(|| self.suggest_profile_from_rx())
                    .flatten()
                {
                    Some(suggested) => {
                        let com = self.profile.com.clone();
                        extra.push(("suggested_profile", PyValue::from(suggested.clone())));
                        extra.push((
                            "hint",
                            PyValue::from(format!(
                                "此 session 為未經量測的 fallback 分類，RX 內容匹配 {suggested}。套用：serialwrap session pin --selector {com} --profile {suggested} 之後 serialwrap session clear --selector {com}。"
                            )),
                        ));
                        ("PASSTHROUGH", "pin_profile")
                    }
                    None => ("PASSTHROUGH", "console_attach"),
                }
            } else if self.last_error.as_deref() == Some("LOGIN_REQUIRED") {
                ("LOGIN_REQUIRED", "console_attach")
            } else if self.last_error.as_deref() == Some("REBOOTING") {
                ("REBOOTING", "wait_or_console_attach")
            } else {
                let raw_tail = self.deps.rx.tail(BOOTLOADER_RX_TAIL_CHARS);
                let tail = clean_text(&raw_tail);
                // issue 326：與登入、重探同一個尾行判斷。
                let mut matched = crate::quiet_gate::bootloader_tail(
                    &raw_tail,
                    self.patterns.bootloader_or_fallback(),
                );
                if matched.is_none() && self.last_error.as_deref() == Some("BOOTLOADER_STUCK") {
                    let detail = self
                        .last_error_detail
                        .as_deref()
                        .unwrap_or("")
                        .strip_prefix("matched_prompt=")
                        .map(str::to_string)
                        .unwrap_or_else(|| self.last_error_detail.clone().unwrap_or_default());
                    matched = Some(if detail.is_empty() {
                        "BOOTLOADER_STUCK".to_string()
                    } else {
                        detail
                    });
                }
                if let Some(matched) = matched {
                    extra.push(("matched_prompt", PyValue::from(matched)));
                    extra.push(("rx_tail", PyValue::from(tail)));
                    ("BOOTLOADER", "recover_interactive")
                } else {
                    let (flood, _) = self.deps.rx.rx_stats(now);
                    if self.last_error.as_deref() == Some("RX_FLOOD")
                        || flood >= RX_FLOOD_BYTES_PER_10S
                    {
                        extra.push(("rx_bytes_last_10s", py_int(flood as i128)));
                        ("RX_FLOOD", "wait")
                    } else if let Some(health) = transport_stall.as_ref() {
                        if self.quiet.quiet_active(now)
                            || self.quiet.boot_evidence_wait_active(now)
                        {
                            ("AUTOBOOT_QUIET", "wait")
                        } else if self.self_test_busy(now) {
                            let classification = if self
                                .lease
                                .as_ref()
                                .is_some_and(|lease| !lease.is_human() && !lease.expired(now))
                            {
                                "SESSION_INTERACTIVE_BUSY"
                            } else {
                                "SESSION_BUSY"
                            };
                            (classification, "wait")
                        } else {
                            extra.push(("transport_health", health.clone()));
                            ("TRANSPORT_STALL", "check_host_transport")
                        }
                    } else {
                        ("ATTACHED_NOT_READY", "console_attach")
                    }
                }
            };
            let mut out = pydict! {
                "ok" => true,
                "classification" => classification,
                "session" => session.clone(),
            };
            Self::extend_pairs(&mut out, bridge_keys());
            let transport_first = classification == "TRANSPORT_STALL";
            if transport_first {
                Self::extend_pairs(&mut out, extra.clone());
            }
            out.insert("recommended_action", PyValue::from(action));
            if !transport_first {
                Self::extend_pairs(&mut out, extra);
            }
            Self::extend_pairs(&mut out, lease_ctx.clone());
            return Ok(out);
        }
        // `session_manager.py:7816`：`boot_quiet_active() or boot_evidence_wait_active()`——quiet 不看 console unlock
        // （self-test gate 不豁免），非同步 reboot 的證據等待（G8，#243）同樣不送 nonce probe。
        if self.quiet.quiet_active(now) || self.quiet.boot_evidence_wait_active(now) {
            return Ok(simple("AUTOBOOT_QUIET", "wait", Vec::new()));
        }
        if let Some(health) = transport_stall.filter(|_| !self.self_test_busy(now)) {
            let mut extra = bridge_keys();
            extra.push(("transport_health", health));
            return Ok(simple("TRANSPORT_STALL", "check_host_transport", extra));
        }
        Err(NeedProbe {
            probe: String::new(),
            nonce: String::new(),
            timeout_s: 0.0,
            partial: PyDict::new(),
            base: SelfTestBase {
                attached_real_path: self.attached_real_path.clone(),
                current_real_path: ctx.by_id_realpath.clone(),
                bridge_generation: self.generations.bridge_generation,
                attached_vtty: self.current_vtty().map(str::to_string),
            },
        })
    }

    fn empty_lease_ctx() -> Vec<(&'static str, PyValue)> {
        vec![
            ("interactive_owner", PyValue::Null),
            ("human_attached", PyValue::Bool(false)),
            ("human_active", PyValue::Bool(false)),
            ("recovery_mode", PyValue::Bool(false)),
        ]
    }

    fn next_uuid(&mut self) -> String {
        self.next_uuid = self.next_uuid.saturating_add(1);
        let sequence = self.next_uuid;
        let rng = self.deps.rng.clone();
        let mut fill = |bytes: &mut [u8]| {
            rng(bytes);
            for (index, byte) in bytes.iter_mut().take(6).enumerate() {
                *byte ^= ((sequence >> (index * 8)) & 0xff) as u8;
            }
        };
        uuid4_hex(&mut fill)
    }

    fn idle_ms(&self, now: Mono) -> Option<u64> {
        let last = self.last_rx_mono.max(self.last_tx_mono);
        (last != 0).then(|| now.saturating_sub(last) / 1_000_000)
    }

    fn activity_classification(&self, now: Mono) -> &'static str {
        if !matches!(self.state, SessionState::Ready | SessionState::Attached) {
            return "offline";
        }
        let Some(idle) = self.idle_ms(now) else {
            return "newly-attached";
        };
        if idle < 5_000 {
            "active"
        } else if idle < 60_000 {
            "idle-healthy"
        } else {
            "quiet-suspicious"
        }
    }
}

/// issue 419（BC-35）：`mode=interactive` 命令出列時的 lease 判斷結果（`interactive_command_lease`）。
enum InteractiveCommandLease {
    /// agent：lease 已依 `interactive_open_branches` 開好（含 soft preempt）。
    Opened(String),
    /// 可信 human：照舊換開新 lease（B1、B7、B8）。
    HumanOpen,
    /// 被拒：命令以此結果終結（`SESSION_INTERACTIVE_BUSY` 等），零 TX。
    Refused(PyDict),
    /// refresh 建立了回放 hold：命令重新停放，hold 結算後再判斷。
    Park,
}

/// 前景 op 的待辦（`pending_ops`；`OpFinished` 時依種類結算）。
enum PendingOp {
    Command {
        cmd_id: String,
        mode: String,
        reboot: bool,
    },
    /// `mode == "interactive"` 的命令：lease 已開，命令 TX 完成後以 `result` 終結紀錄。
    InteractiveCmd {
        cmd_id: String,
        result: PyDict,
        /// 本命令開啟的 lease（G11：未完整送出時只關閉仍是此 id 的 lease）。
        lease_id: String,
    },
    Recover {
        reply: Reply,
    },
    SelfTest {
        reply: Reply,
        probe_len: usize,
        base: SelfTestBase,
        lease_ctx: Vec<(&'static str, PyValue)>,
        /// 本 probe 開始時是否 suspend 了 human（`Some(世代)`）；只由本 op 完成時結算。
        suspended: Option<u64>,
        epoch: u64,
        owner_gen: u64,
        fsm_gen: u64,
        evidence_gen: u64,
    },
    InteractiveSend {
        reply: Reply,
        interactive_id: String,
    },
    InteractiveOpen {
        reply: Reply,
        result: PyDict,
    },
    /// P8 Task 6：`file.push`／`file.pull`（Python 前景 operation `kind="file"`：計入 `foreground_busy`）。
    FileTransfer {
        reply: Reply,
        admission: Option<Arc<AdmissionTicket>>,
    },
}

impl PendingOp {
    /// op 類別（寫進記錄檔的警告用；固定字串，不含任何執行期資料）。
    fn class_label(op: Option<&PendingOp>) -> &'static str {
        match op {
            Some(PendingOp::Command { .. }) => "command",
            Some(PendingOp::InteractiveCmd { .. }) => "interactive_command",
            Some(PendingOp::Recover { .. }) => "recover",
            Some(PendingOp::SelfTest { .. }) => "self_test",
            Some(PendingOp::InteractiveSend { .. }) => "interactive_send",
            Some(PendingOp::InteractiveOpen { .. }) => "interactive_open",
            Some(PendingOp::FileTransfer { .. }) => "file_transfer",
            _ => "other",
        }
    }

    /// self-test probe 的 suspend 憑證（其他 op 為 `None`）。
    fn self_test_suspend_token(op: Option<&PendingOp>) -> Option<u64> {
        match op {
            Some(PendingOp::SelfTest { suspended, .. }) => *suspended,
            _ => None,
        }
    }
}

fn self_test_evidence_dict(probe: &PyDict) -> PyDict {
    let source = match probe.get("probe_evidence") {
        Some(PyValue::Dict(evidence)) => evidence,
        _ => {
            return pydict! {
                "tx_complete" => false,
                "execution_marker" => false,
                "probe_rc_zero" => false,
                "prompt_after_marker" => false,
            }
        }
    };
    let is_true = |key: &str| source.get(key).and_then(PyValue::as_bool) == Some(true);
    pydict! {
        "tx_complete" => is_true("tx_complete"),
        "execution_marker" => is_true("execution_marker"),
        "probe_rc_zero" => is_true("probe_rc_zero"),
        "prompt_after_marker" => is_true("prompt_after_marker"),
    }
}

fn self_test_evidence_complete(probe: &PyDict) -> bool {
    let evidence = self_test_evidence_dict(probe);
    [
        "tx_complete",
        "execution_marker",
        "probe_rc_zero",
        "prompt_after_marker",
    ]
    .into_iter()
    .all(|key| evidence.get(key).and_then(PyValue::as_bool) == Some(true))
}

/// reboot 後自動恢復的期限（`_spawn_reboot_recovery`：`deadline_cap = start + 180 + timeout`）。
struct RebootRecovery {
    deadline: Mono,
    cap: Mono,
    timeout_ns: u64,
    next_attempt: Mono,
}

#[cfg(all(test, feature = "test-fakes"))]
#[path = "../tests/deadlines/core.rs"]
mod idle_deadline_tests;

/// force recover 的等待者（`_force_recover`：clear 後最多 10 次 × 1 s 等 READY）。
struct ForceRecover {
    id: u64,
    reply: Reply,
    kind: ForceKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ForceKind {
    /// `recover_session` 直接呼叫 `_force_recover`。
    Direct,
    /// `_recover_after_failure` 救援鍵失敗後的 auto-fallback（`PROMPT_TIMEOUT_FORCE_RECOVERED`）。
    AfterPromptTimeout,
}

/// `MAX_RECOVERY_LEASE_S`。
const MAX_RECOVERY_LEASE_S: f64 = 120.0;
/// `BOOTLOADER_RX_TAIL_BYTES`（`rx_tail` 以字元計）。
const BOOTLOADER_RX_TAIL_CHARS: usize = 512;
/// `RX_FLOOD_BYTES_PER_10S`。
const RX_FLOOD_BYTES_PER_10S: u64 = 20_000;
/// `BOOT_QUIET_WINDOW_S`。
const BOOT_QUIET_WINDOW_NS: Mono = 180_000_000_000;

fn normalized_mode(mode: &str) -> &str {
    match mode {
        "fg" => "line",
        "bg" => "background",
        other => other,
    }
}

fn prompt_timeout_none() -> PyDict {
    pydict! {
        "ok" => false,
        "error_code" => "PROMPT_TIMEOUT",
        "partial" => true,
        "recovery_action" => "NONE",
    }
}

fn flushed_by_shutdown_reply() -> PyDict {
    pydict! {
        "ok" => false,
        "error_code" => "FLUSHED_BY_SHUTDOWN",
    }
}

fn secs_ns(value: f64) -> u64 {
    (value.max(0.0) * 1_000_000_000.0) as u64
}

/// `interactive_send` 提交點拒絕碼（#36；`session_manager.py:7224-7233`）；`None` 表示例外穿出。
fn lease_refused_send_code(reject: FenceReject) -> Option<&'static str> {
    match reject {
        FenceReject::OwnerMismatch => Some("INTERACTIVE_EXPIRED"),
        FenceReject::Quiet | FenceReject::ReconfirmPending => Some("AUTOBOOT_QUIET"),
        FenceReject::Frozen
        | FenceReject::Cancelled
        | FenceReject::StaleEpoch
        | FenceReject::Flash => Some("SESSION_BUSY"),
        _ => None,
    }
}

/// issue 419：op 執行緒 panic 時命令紀錄的結果（`error`／`EXCEPTION`；`message` 不寫進紀錄，只隨警告記錄）。
fn op_panic_command_result(message: &str) -> PyDict {
    pydict! { "ok" => false, "error_code" => "EXCEPTION", "message" => message }
}

/// interactive 模式命令的 TX 被拒：`execute_command` 的 `_map_aborted_result` 映射。
fn lease_refused_command_code(reject: FenceReject) -> &'static str {
    match reject {
        FenceReject::Quiet | FenceReject::ReconfirmPending => "AUTOBOOT_QUIET",
        FenceReject::Cancelled | FenceReject::StaleEpoch | FenceReject::Frozen => {
            "FLUSHED_BY_RECOVERY"
        }
        _ => "SEND_FAILED",
    }
}

/// Python `text[-n:]`（n == 0 → 全部；n < 0 → 去掉前 |n| 字元）。
#[allow(dead_code)] // P6：status 改用 `RxShared::tail_py`（增補 #19）
fn py_tail(text: &str, n: i128) -> String {
    let count = text.chars().count() as i128;
    let skip = if n > 0 {
        (count - n).max(0)
    } else if n < 0 {
        (-n).min(count)
    } else {
        0
    };
    text.chars().skip(skip as usize).collect()
}

/// Python `str(OSError)`：`[Errno N] strerror: 'path'`。
fn os_error_text(error: sw_pal::traits::PalError, path: &str) -> String {
    let has_os_code = error.os_code.is_some() || error.winerror.is_some();
    sw_proto::pycompat::PyOsError {
        errno: error.os_code.map(i64::from),
        winerror: error.winerror.map(i64::from),
        strerror: Some(error.strerror),
        filename: Some(path.to_string()),
        plain: (!has_os_code).then_some(error.py_message),
    }
    .to_string()
}

fn option_string(value: Option<&str>) -> PyValue {
    value
        .map(|s| PyValue::from(s.to_string()))
        .unwrap_or(PyValue::Null)
}

fn py_int(value: i128) -> PyValue {
    PyValue::Int(PyInt::Small(value))
}

/// capture 的 `result_tail` 回覆；落地內容讀不到時回 [`crate::capture::spool_read_failure_reply`]（0.5.3 D2 P3），
/// 由 service 轉成 RPC 例外，不當成查無。
fn capture_reply(capture: &BackgroundCapture, from_chunk: i128, limit: i128) -> Result<PyDict, PyErr> {
    match capture.result_checked(from_chunk, limit) {
        Ok(result) => result,
        Err(e) => Ok(crate::capture::spool_read_failure_reply(&e)),
    }
}

/// Python `_bg_fallback_from_arbiter`：capture 尚未建立（或已不在任何 session）時以命令紀錄合成 result_tail 回應；
/// 非 background、done、已開始的 canceled 回 CMD_NOT_FOUND（審查 F76：service 於全域 capture 查無後才呼叫）。
pub fn bg_fallback_from_registry(
    registry: &CommandRegistry,
    cmd_id: &str,
    from_chunk: i128,
) -> PyDict {
    let not_found = pydict! { "ok" => false, "error_code" => "CMD_NOT_FOUND", "cmd_id" => cmd_id };
    let Some(record) = registry.get_meta(cmd_id) else {
        return not_found;
    };
    if record.get("execution_mode").and_then(PyValue::as_str) != Some("background") {
        return not_found;
    }
    let status = record.get("status").cloned().unwrap_or(PyValue::Null);
    if status.as_str() == Some("done") {
        return not_found;
    }
    if status.as_str() == Some("canceled") && record.get("started_at").is_some_and(|v| !v.is_null())
    {
        return not_found;
    }
    pydict! {
        "ok" => true,
        "cmd_id" => cmd_id,
        "status" => status,
        "error_code" => record.get("error_code").cloned().unwrap_or(PyValue::Null),
        "from_seq" => py_int(0),
        "last_seq" => py_int(0),
        "from_chunk" => py_int(from_chunk),
        "next_chunk" => py_int(from_chunk),
        "chunks" => PyValue::List(Vec::new()),
    }
}

fn age_s(last: Mono, now: Mono) -> PyValue {
    if last == 0 {
        PyValue::Null
    } else {
        PyValue::from(py_round(
            now.saturating_sub(last) as f64 / 1_000_000_000.0,
            1,
        ))
    }
}

fn pyint_to_u32(value: &PyInt, default: u32) -> u32 {
    match value {
        PyInt::Small(n) => u32::try_from(*n).unwrap_or(default),
        PyInt::Big(n) => n.parse().unwrap_or(default),
    }
}

fn pyint_to_u8(value: &PyInt, default: u8) -> u8 {
    match value {
        PyInt::Small(n) => u8::try_from(*n).unwrap_or(default),
        PyInt::Big(n) => n.parse().unwrap_or(default),
    }
}

fn open_failure_last_error(failure: &OpenFailure) -> String {
    let class = match failure {
        OpenFailure::Held(_) => "DeviceHeldError",
        OpenFailure::AccessDenied(_) => "PermissionError",
        OpenFailure::NotFound => "FileNotFoundError",
        OpenFailure::Other(error) => error.py_exc_name(),
        OpenFailure::CloseUnconfirmed(cause) => return open_failure_last_error(cause),
        OpenFailure::CloseBlocked | OpenFailure::Cancelled => "OSError",
    };
    format!("ATTACH_FAILED:{class}")
}

fn append_receipt_warnings(receipt: &WorkerStoppedReceipt, effects: &mut Vec<Effect>, com: &str) {
    for gap in &receipt.unrecorded {
        effects.push(Effect::Warn(format!(
            "WARNING session {com} drain 有未落盤證據（dir={}, len={}, op_id={:?}, error={:?}）",
            gap.dir, gap.len, gap.op_id, gap.error
        )));
    }
    if let Some(error) = receipt.wal_error.as_ref() {
        effects.push(Effect::Warn(format!(
            "WARNING session {com} drain WAL 不健康：{error:?}"
        )));
    }
}

/// P6 增補 #9（07 Task 7／10）：actor 層持有實際 `PtyPair`，core 只見資料。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PtyInfo {
    pub token: u64,
    pub slave_path: String,
    /// P6 Task 6：RPC thread 建 PTY 時一併產生的 `uuid4().hex[:12]`（Python `_create_console_client` 同時決定 PTY 與 id）。
    pub client_id: String,
}

/// P6 增補 #10（07 Task 7）：全域 LeaseIndex 的異動。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaseIndexOp {
    Insert { interactive_id: String },
    /// p279：索引仍可解析一般 RPC，但供 daemon 交接摘要辨識不應發布 Lease admission flag 的 TCP mirror。
    InsertTcpMirror { interactive_id: String },
    Remove { interactive_id: String },
}

/// P6 Task 6：`fg_begin` 的結果（`fg_finish` 依此決定是否 resume）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FgAdmission {
    pub suspended_human: bool,
}

/// login run 結果中「Python 會以例外穿出」者的（例外型別名, `str(exc)`）（`_login_tx_refused` 只認 quiet／stale_login_gen）。
/// login FSM 自 merge P5 F16 起直接回 `Raised { exc, message }`（`classify_login_tx_failure`）；下列 `Aborted`
/// 變體 login FSM 已不產生，保留為防禦性收斂（訊息無 TxResult 可取，以型別名代之）：部分寫出 → `TxIncompleteError`；
/// WAL 不健康 → `WalUnavailableError`；draining／revoked op → `TxIncompleteError`。quiet／新世代撤銷與 `Cancelled`
/// 回 `None`（撤銷語意）。
fn login_exception(result: &crate::login_fsm::LoginOutcome) -> Option<(String, String)> {
    use crate::login_fsm::{LoginAbort, LoginOutcome};
    let synthetic = |exc: &str| Some((exc.to_string(), exc.to_string()));
    match result {
        LoginOutcome::Raised { exc, message } => Some((exc.clone(), message.clone())),
        LoginOutcome::Aborted(LoginAbort::TxIncomplete) => synthetic("TxIncompleteError"),
        LoginOutcome::Aborted(LoginAbort::Refused(FenceReject::WalUnhealthy)) => {
            synthetic("WalUnavailableError")
        }
        LoginOutcome::Aborted(LoginAbort::Refused(
            FenceReject::Frozen | FenceReject::Cancelled,
        )) => synthetic("TxIncompleteError"),
        _ => None,
    }
}

/// P7 Task 3 過渡：Task 7 的 login 收斂表（`login_run.rs`）落地前，attach 路徑的新 variant 依 Python 收斂——
/// 例外（`login_exception`）一律以 `Raised { exc, message }` 交給 attach 的 `Raised` 分支（`_attach_by_id` 外層
/// except：關 bridge、DETACHED、`ATTACH_FAILED:<型別>`，`session_manager.py:4873-4909`）；
/// 其餘 `Aborted`（quiet／新世代撤銷）同 06 `refused()`（`NotReady("PROMPT_UNAVAILABLE")`）。
/// 只供 attach（與既有 bridge 再探的非例外結果）使用；reboot recovery／自動重探各自收斂。
fn legacy_login_outcome(result: crate::login_fsm::LoginOutcome) -> crate::login_fsm::LoginOutcome {
    use crate::login_fsm::LoginOutcome;
    if let Some((exc, message)) = login_exception(&result) {
        return LoginOutcome::Raised { exc, message };
    }
    match result {
        LoginOutcome::Aborted(_) => LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        other => other,
    }
}

#[cfg(all(test, feature = "test-fakes"))]
#[path = "../tests/coverage/session_core.rs"]
mod coverage_tests;
