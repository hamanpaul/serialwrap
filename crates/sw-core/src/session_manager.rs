//! P5-T16：`SessionManager`（裝置、rank #100、動態 session、selector、管理操作）。
//!
//! Python 對照：`sw_core/session_manager.py`（`SessionManager.__init__`、`prepare_dynamic_rank`、`_session_from_template`、
//! `update_devices`、`_spawn_attach`、`_attach_by_id`、`_attach_by_id_dynamic`、`_reresolve_profile_on_reattach`、
//! `_rematerialize_profile_locked`、`bind_session`／`pin_session`／`clear_session`、alias 管理、`shutdown_drain`）。
//!
//! 架構（plan 06 Task 16 Step 3）：
//! - 每個 session 一條 `SessionActor`（`SessionCore` sans-IO 狀態機），效果由本模組的 `ManagerExec` 執行
//!   （開埠、IoWorker、登入 FSM、state.json 寫入、WAL META、通知）。
//! - manager 本身的可變狀態（session 鏡像、裝置快照、rank 預配、inflight attach、stopping gate、interactive 索引）
//!   集中在 `Inner`，以單一 `Mutex` 保護；**持 `Inner` 鎖時不等待任何 actor 回覆**（executor 的開埠 gate 也取此鎖）。
//! - 全域 thread `serialwrap-session-manager` 依序處理 `WatcherEvent`（Delta → `update_devices`、Tick → `on_tick`）與
//!   actor 的 `ManagerNote`（READY 後 sticky 持久化、drain 後移除 interactive 索引）。
//! - 動態裝置（尚無 session）與需要再解析 profile 的既有 session（#181）由 per-by_id attach worker
//!   （`serialwrap-attach-<by_id>`）處理：**先獨占開埠一次**，PROBE 偵測直接在該 handle 上做，命中後把同一 handle
//!   原樣交給正式 bridge（Python P1 T10 凍結「PROBE 與正式 bridge 共用同一預開 port」，parity #51）。

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, Hasher};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use indexmap::IndexMap;
use sw_pal::traits::{
    CancelToken, Clock, CloseReceipt, CloseToken, ConsoleTransportFactory, DeviceInfo, DevicePath,
    FsOps, IoWaker, OpenError, PalError, PalErrorKind, PalResult, ReadOutcome, SerialBackend,
    SerialConfig, SerialHandle, SerialReader, SerialWriter, SubmitGate, SysEnv, TxOutcome,
    TxResult, UartExclusive, WatcherEvent,
};
use sw_pal::Capabilities;
use sw_proto::config_types::{
    LoadResult, ProfileTemplate, SerialConsoleMap, SerialConsolePair, SessionProfile, UartProfile,
    DEFAULT_TIMEOUT_RECOVERY_KEYS,
};
use sw_proto::pycompat::{clean_text, iso_utc_now, PyErr};
use sw_proto::pydict;
use sw_proto::pyjson::{PyDict, PyInt, PyValue};

use crate::actor::{try_spawn_actor_with_reaper, ActorHandle, EffectExecutor};
use crate::alias_registry::{
    has_conflict, is_automatic_alias_name, is_automatic_session_alias, is_by_id_row, AliasKind,
    is_reserved_selector_name, AliasRegistry,
};
use crate::arbiter::CommandRegistry;
use crate::device_declaration::{is_com_name, is_real_device_declaration, DeviceDirs};
use crate::generations::EpochAllocator;
use crate::mailbox::{
    ControlEvent, ControlSender, DataEvent, DetachReason, Mailbox, OpenFailure, OpenedBridge,
};
use crate::op_runner::{OpCtx, OpOutcome, OpRunner, OpSpec};
use crate::resources::{
    DRAIN_TIMEOUT_MS, MAILBOX_CONTROL_CAP, MAILBOX_DATA_CHUNKS_CAP, RX_WINDOW_MAX_CHARS,
};
use crate::self_test::SelfTestProbes;
#[cfg(feature = "test-fakes")]
use crate::session_core::SessionState;
use crate::session_core::{
    CoreDeps, Effect, ManagerNote, OpGrant, SessionCore, SessionRequest, UnconfirmedCloses,
};
use crate::state_store::{
    lone_surrogate_encode_error, serialize_state, LoadedState, ReleasedRow, StateDelta, StateModel,
    StateStore,
};
use crate::template_patterns::{shared_or_never, TemplatePatterns};
use crate::tx_writer::{
    spawn_tx_writer, Fence, HandoffFreeze, OpId, TxClass, TxJob, TxPermit, TxWriterContext,
    TxWriterHandle,
};
use crate::uart_bridge::{IoWorker, IoWorkerArgs, RxShared};
use crate::wal::{WalAppendReq, WalHealthFanout, WalWriter};

/// P8 Task 6：`file.push`／`file.pull` 的回覆等待上限（arch §6.3 的 600 s）。shutdown 時 drain Phase 1 取消傳輸等待，
/// 引擎盡快返回，不以此上限阻塞停止序。
/// 秒數與 CLI 的 `file pull` 預設等待（BC-46）共用 `sw_proto::constants::FILE_TRANSFER_REPLY_TIMEOUT_S`。
const FILE_TRANSFER_REPLY_TIMEOUT: Duration =
    Duration::from_secs(sw_proto::constants::FILE_TRANSFER_REPLY_TIMEOUT_S);

#[cfg(not(feature = "test-fakes"))]
static MISSING_DISPATCH_HUMAN_GUARD_WARNED: AtomicBool = AtomicBool::new(false);

/// P8 Task 9：`SessionManager::send_control` 對 control lane 的送出等待上限（lane 有界；滿時不無限阻塞 flash 路徑）。
const FLASH_CONTROL_SEND_WAIT: Duration = Duration::from_secs(2);

/// P8 Task 8：flash 偵測候選（`collect_flash_candidates_and_mark` 的輸出；Task 9 `detect_mcu_line` 消費）。
/// 欄位對照 Python 候選 dict `{com, by_id, real_path, command_capable}`；`real_path` 查無裝置時為 `None`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlashCandidate {
    pub com: String,
    pub by_id: Option<String>,
    pub real_path: Option<String>,
    pub command_capable: bool,
}

/// P8 Task 12：drain Phase 1 已送出、等待回條的集合（[`SessionManager::shutdown_phase1`] 的結果，交給
/// [`SessionManager::shutdown_phase2`]）；`deadline` 為步驟 3～5 共用的期限。
pub struct ShutdownDrain {
    deadline: Instant,
    waits: Vec<(String, Option<Receiver<Result<PyDict, PyErr>>>)>,
    inflight: Vec<String>,
    actor_exits: Vec<(String, Arc<ActorHandle>)>,
}

/// `SessionManager::new` 的注入依賴（plan 06 Task 16 Produces）。
pub struct ManagerDeps {
    pub serial: Arc<dyn SerialBackend>,
    pub uart_excl: Arc<dyn UartExclusive>,
    pub console: Arc<dyn ConsoleTransportFactory>,
    /// SC-40：依實體裝置 by_id 驗證過的固定 TCP console 埠。
    pub console_ports: sw_proto::config_types::ConsolePorts,
    /// Windows `windows.serial_console` 的 by-id → com0com pair 對照；其他平台為 `None`。
    pub windows_serial_console: Option<SerialConsoleMap>,
    pub caps: Capabilities,
    pub wal: Arc<WalWriter>,
    pub registry: Arc<CommandRegistry>,
    pub state: StateStore,
    pub loaded: LoadedState,
    pub load: LoadResult,
    pub clock: Arc<dyn Clock>,
    pub env: Arc<dyn SysEnv>,
    pub fs: Arc<dyn FsOps>,
    pub warn: Arc<dyn Fn(String) + Send + Sync>,
    /// 裝置來源掃描的 by-id／by-path 目錄；BC-34 以此判斷 YAML target 是否為真實裝置宣告（daemon 傳入與裝置來源
    /// 相同的 `SERIALWRAP_BY_ID_DIR`／`SERIALWRAP_BY_PATH_DIR` 解析結果）。
    pub device_dirs: DeviceDirs,
    /// BC-34 Y7／Y12d：建構後緊接著以初次裝置掃描呼叫 `update_devices`（daemon 的啟動順序）時設 `true`：啟動沿用的
    /// binding override 的 Y7 WARNING 延到第一次 `update_devices`，依該次掃描分類（override 與宣告值是同一塊板的
    /// 路徑 → 不發 Y7、照宣告值接上並清掉 override；其餘照發）。`false`：建構時立即發（沒有掃描資訊，Y12e）。
    pub defer_override_warnings_to_first_scan: bool,
}

/// 動態 COM 排序鍵（#100）：`(by_id, by_path 或空字串)`。`DeviceInfo` 無 by_path，故第二欄恆空（與 Python 同）。
pub fn device_sort_key(by_id: &str, by_path: Option<&str>) -> (String, String) {
    (by_id.to_string(), by_path.unwrap_or("").to_string())
}

/// actor 請求的一般等待上限（manager 內部查詢）。
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
/// BC-50 L7：清單留兩秒給預設五秒用戶端的掃描與回覆成本。
const LIST_QUERY_TIMEOUT: Duration = Duration::from_secs(3);
/// issue 282：停機最多等待 echo-paced 命令列收尾的共用期限。
const SHUTDOWN_LINE_SETTLE_BUDGET: Duration = Duration::from_millis(1250);
/// `SessionManager::attach_released_placeholder` 的回覆上限（佔位開埠可能阻塞；同 sw-daemon 的 RPC 路由上限）。
const PLACEHOLDER_ATTACH_TIMEOUT: Duration = Duration::from_secs(60);
/// 動態偵測的 probe 等待（`detect_template(probe_timeout_s=3.0)`）。
const DETECT_PROBE: Duration = Duration::from_secs(3);
/// 既有 attach op 取消後的等待上限（Python `bind_session` 的 `DRAIN_TIMEOUT_MS / 1000`，#26）。
const ATTACH_OP_WAIT: Duration = Duration::from_millis(DRAIN_TIMEOUT_MS);
/// 偵測 PROBE 的 WAL com。
const PROBE_COM: &str = "PROBE";

/// 預開（PROBE 用過、尚未交給正式 bridge）的 UART handle。
struct Preopened {
    real_path: String,
    parts: HandleParts,
    /// S2-PAR-wp510r（C1′）：handle 自保管帳本認領出來時的紀錄 token（`Taken`／`Closing`，資源已離開帳本）；
    /// 收尾關閉時依此結算該紀錄（`Shared::close_before_bridge`、`finish_custody_close`、`finish_attach_op`）。
    /// 不是自帳本取出的 handle（新開、PROBE 自開）為 `None`。
    custody: Option<u64>,
}

impl Preopened {
    /// 不屬於保管帳本紀錄的 handle。
    fn new(real_path: String, parts: HandleParts) -> Preopened {
        Preopened {
            real_path,
            parts,
            custody: None,
        }
    }

    /// 自保管帳本紀錄 `token` 認領出來的 handle。
    fn claimed(real_path: String, parts: HandleParts, token: u64) -> Preopened {
        Preopened {
            real_path,
            parts,
            custody: Some(token),
        }
    }
}

/// `SerialHandle::split` 的四件組；可原樣重組成 `SerialHandle` 交給 `IoWorker::start`（同一 OS handle）。
pub struct HandleParts {
    pub reader: Box<dyn SerialReader>,
    pub writer: Box<dyn SerialWriter>,
    pub waker: Arc<dyn IoWaker>,
    pub close: CloseToken,
}

impl HandleParts {
    pub fn split(handle: Box<dyn SerialHandle>) -> HandleParts {
        let (reader, writer, waker, close) = handle.split();
        HandleParts {
            reader,
            writer,
            waker,
            close,
        }
    }

    /// 關閉（未交給正式 bridge 時；回條供呼叫端判斷）。
    pub fn close(self) -> CloseReceipt {
        self.close.close(self.reader, self.writer)
    }
}

/// `CloseReceipt` 失敗時的錯誤文字（Python `_finish_attach_op` 告警中的 `exc`，`session_manager.py:4326-4331`）。
fn close_error_text(receipt: &CloseReceipt) -> String {
    receipt
        .error
        .as_ref()
        .map(|error| error.py_message.clone())
        .unwrap_or_else(|| "close 回條為 closed:false 且未附錯誤".to_string())
}

/// 保管帳本紀錄的成功關閉終態（handle 已確認關閉、無排空證據）。
fn closed_terminal() -> crate::custody::Terminal {
    crate::custody::Terminal {
        handle: crate::custody::TerminalHandle::Closed,
        evidence: crate::custody::TerminalEvidence::Complete,
    }
}

/// Python `_finish_attach_op` 的預開 handle 關閉失敗告警（`session_manager.py:4326-4331`）。
fn preopened_close_warning(by_id: &str, error: &str) -> String {
    format!("預開 UART handle 關閉失敗（by_id={by_id}）：{error}")
}

/// 重組的 handle：`split()` 直接交回原四件組（PROBE 與正式 bridge 共用同一預開 port，#51）。
struct ReassembledHandle(HandleParts);

impl SerialHandle for ReassembledHandle {
    fn split(
        self: Box<Self>,
    ) -> (
        Box<dyn SerialReader>,
        Box<dyn SerialWriter>,
        Arc<dyn IoWaker>,
        CloseToken,
    ) {
        let parts = self.0;
        (parts.reader, parts.writer, parts.waker, parts.close)
    }

    fn set_baud(&self, _baud: u32) -> PalResult<()> {
        Ok(())
    }

    fn is_alive(&self) -> bool {
        self.0.close.is_alive()
    }
}

/// RPC attach 與 executor 共同使用的 PTY 所有權及結果狀態。
struct PendingPty {
    state: Mutex<PendingPtyState>,
}

struct PendingPtyState {
    outcome: PendingPtyOutcome,
    pair: Option<sw_pal::PtyPair>,
}

enum PendingPtyOutcome {
    Pending,
    Adopted(Option<PyDict>),
    Cancelled,
    Failed,
}

impl PendingPty {
    fn new(pair: sw_pal::PtyPair) -> PendingPty {
        PendingPty {
            state: Mutex::new(PendingPtyState {
                outcome: PendingPtyOutcome::Pending,
                pair: Some(pair),
            }),
        }
    }

    /// timeout 與 ConsoleHub handoff 以此鎖線性化；回傳 Some 僅代表 handoff 勝出。
    fn timeout_or_cancel(&self) -> Option<PyDict> {
        let mut state = lock(&self.state);
        match &state.outcome {
            PendingPtyOutcome::Adopted(Some(response)) => return Some(response.clone()),
            PendingPtyOutcome::Pending => {
                state.outcome = PendingPtyOutcome::Cancelled;
                drop(state.pair.take());
            }
            PendingPtyOutcome::Adopted(None)
            | PendingPtyOutcome::Cancelled
            | PendingPtyOutcome::Failed => {}
        }
        None
    }

    fn discard(&self) {
        let mut state = lock(&self.state);
        if matches!(state.outcome, PendingPtyOutcome::Pending) {
            state.outcome = PendingPtyOutcome::Cancelled;
            drop(state.pair.take());
        }
    }
}

/// 一次實際退役的 hub 與它的原始期限；關閉後可供多個 RPC／開埠工作觀察。
/// 不保留 client 或 RX 通道，新裝置只能使用新 hub。
pub struct ConsoleRetirement {
    closed: Receiver<()>,
    port: Option<u16>,
    deadline: Instant,
}

impl ConsoleRetirement {
    fn wait(&self) -> bool {
        #[cfg(feature = "test-fakes")]
        let _settle = sw_pal::fakes::settle::park(
            sw_pal::fakes::settle::ParkSpec::new("P12 等待實際退役 hub").stall(),
        );
        self.closed.recv_timeout(self.deadline.saturating_duration_since(Instant::now()))
            != Err(crossbeam_channel::RecvTimeoutError::Timeout)
    }
}

struct ConsoleBindWatch {
    reply: crate::mailbox::Reply,
    sender: Sender<Option<Arc<ConsoleRetirement>>>,
    retired: Option<Arc<ConsoleRetirement>>,
}

/// actor executor 與 manager 共享的 per-session I/O 狀態。
struct SessionIo {
    sid: Mutex<String>,
    profile: Mutex<SessionProfile>,
    profile_generation: AtomicU64,
    /// M8：fallback 已重物化但 bridge 尚未提交；reload 在 ownership 鎖內拒絕這個窗口。
    pending_detection: AtomicBool,
    /// 穩定的 actor gate；每個 bridge epoch 的 RxShared 都共用此 instance。
    actor_dispatch_gate: Arc<crate::uart_bridge::ActorDispatchGate>,
    #[cfg(feature = "test-fakes")]
    current_rx: Mutex<Arc<RxShared>>,
    preopened: Mutex<Option<Preopened>>,
    /// P6 Task 10：RPC thread 預建、等待 core `ConsoleAdopt`／`ConsoleDiscard` 的 PTY（token → 狀態門）。
    pending_pty: Mutex<HashMap<u64, Arc<PendingPty>>>,
    next_pty_token: AtomicU64,
    /// SC-40：listener 與診斷跟隨 session，跨 bridge epoch 保留。
    console_binding: Mutex<Option<Arc<ConsoleBinding>>>,
    /// P11：僅管理端取目前 hub；reader 只持有開埠時取得的獨立 tap。
    hub: Mutex<Option<Arc<crate::human_console::hub::HubHandle>>>,
}

/// manager 的 session 鏡像（selector 解析、rank、管理操作用；狀態本身以 actor 為準）。
struct Entry {
    sid: String,
    actor_id: crate::custody::ActorId,
    profile: SessionProfile,
    profile_source: String,
    /// YAML target 原始配置的 alias；執行期 alias.set 不得改變此來源判斷。
    configured_yaml_alias: Option<String>,
    /// 與 actor 同步的綁定世代；保管 release 等待者以此使改綁前的送達快照失效。
    binding_generation: u64,
    /// OD-63：原 template 已不存在的 RELEASED session 佔位；不對外公開、不寫入 state.json。
    #[cfg_attr(not(feature = "test-fakes"), allow(dead_code))]
    released_placeholder: bool,
    actor: Arc<ActorHandle>,
    /// 與 actor 共用的 Fence（P8 Task 8：manager 於 `Inner` 鎖內寫入 `flash_critical`）。
    fence: Arc<Fence>,
    io: Arc<SessionIo>,
    /// 與 executor 共用的各 epoch IoWorker（P8 Task 9：`tx_for`／`line_control_for` 以 Fence 的 `active_epoch` 取值）。
    workers: Arc<Mutex<HashMap<u64, IoWorker>>>,
    /// 只供 test-fakes 等待讀取與 actor RX dispatch 收斂。
    #[cfg(feature = "test-fakes")]
    rx: Arc<RxShared>,
    #[cfg(feature = "test-fakes")]
    history: Arc<Mutex<Vec<String>>>,
}

impl Entry {
    /// BC-50：按需組列，身分取既有鏡像，非空純量取 actor 最後發布值，其餘未知值明確為 null。
    fn stale_public(&self, released: Option<&ReleasedRow>, devices: &[(String, DeviceInfo)]) -> PyDict {
        let status = *lock(&self.actor.list_status);
        // 只沿用同一 SID、同一裝置且最後狀態仍為 RELEASED 的已提交紀錄。
        let released = released.filter(|row| status.state.as_str() == "RELEASED"
            && row.by_id_str().is_some_and(|name| same_scanned_device(devices, name, &self.profile.device_by_id)));
        let (released_by, released_at, released_reason) = released
            .map(ReleasedRow::public_fields).unwrap_or((None, None, PyValue::Null));
        pydict! {
            "session_id" => self.sid.clone(),
            "profile" => self.profile.template.profile_name.clone(),
            "com" => self.profile.com.clone(),
            "alias" => self.profile.alias.clone(),
            "act_no" => self.profile.act_no.clone(),
            "device_by_id" => self.profile.device_by_id.clone(),
            "platform" => self.profile.template.platform.clone(),
            "profile_source" => self.profile_source.clone(),
            "command_capable" => self.profile.template.command_capable(),
            "state" => status.state.as_str(),
            "last_error" => PyValue::Null,
            "last_error_detail" => PyValue::Null,
            "detached_at" => PyValue::Null,
            "last_ready_at" => PyValue::Null,
            "vtty" => PyValue::Null,
            "attached_real_path" => PyValue::Null,
            "bridge_generation" => PyValue::Int(PyInt::Small(status.bridge_generation as i128)),
            "recovering" => status.recovering,
            "interactive_session_id" => PyValue::Null,
            "foreground_busy" => status.foreground_busy,
            "fg_cmd_expected_duration_s" => PyValue::Null,
            "console_count" => PyValue::Int(PyInt::Small(status.console_count as i128)),
            "last_state_change_at" => PyValue::Null,
            "last_rx_at" => PyValue::Null,
            "last_tx_at" => PyValue::Null,
            "last_probe_at" => PyValue::Null,
            "reprobe_attempts" => PyValue::Int(PyInt::Small(status.reprobe_attempts as i128)),
            "next_reprobe_at" => PyValue::Null,
            "reprobe_exhausted" => status.reprobe_exhausted,
            "boot_quiet_remaining_s" => PyValue::Null,
            "ready_reconfirm_pending" => status.ready_reconfirm_pending,
            "ready_reconfirm_failed" => status.ready_reconfirm_failed,
            "ready_reconfirm_remaining_s" => PyValue::Null,
            "boot_evidence_wait_remaining_s" => PyValue::Null,
            "idle_for_ms" => PyValue::Null,
            "last_rx_age_s" => PyValue::Null,
            "last_tx_age_s" => PyValue::Null,
            "rx_bytes_last_10s" => PyValue::Null,
            "rx_rate_bps" => PyValue::Null,
            "outstanding_commands" => PyValue::Int(PyInt::Small(status.outstanding_commands as i128)),
            "activity_classification" => status.activity_classification,
            "released_by" => released_by,
            "released_at" => released_at,
            "released_reason" => released_reason,
            "capture" => PyValue::Null,
            "drain_stalled" => status.drain_stalled,
            "drain_timeout_epoch" => PyValue::Null,
            "console_endpoint" => PyValue::Null,
            "stale" => true,
            "stale_reason" => "actor_unresponsive"
        }
    }
}

/// BC-50：只接受與登記身分同版的 actor 回覆；同一 handle 在重物化途中也可能已換 profile。
fn merge_list_response(registered: &mut PyDict, mut response: PyDict) {
    for key in ["session_id", "profile", "com", "act_no", "device_by_id", "platform", "profile_source", "command_capable"] {
        if registered.get(key) != response.get(key) { return; }
    }
    // alias 的權威在 manager，且必須與本次登記取樣同版，不能在等待後重新讀取。
    response.insert("alias", registered.get("alias").cloned().unwrap_or(PyValue::Null));
    *registered = response;
}

static NEXT_ATTACH_OP_TOKEN: AtomicU64 = AtomicU64::new(1);

/// Python `sw_core/session_manager.py:412-429` 的 `_AttachOp` 對照：
///
/// | `token/session_id/by_id/bridge_generation/real_path`；建立 `:3495-3503` | `token` 在此；by_id 是 `Inner::inflight` 的鍵，session／generation／real path 由呼叫端與快照持有。OD-63 佔位 W1 自 S2-PAR-wp510r R5 起不登錄作業：佔位 actor 以帳本紀錄 `Opening{PlaceholderOpen}` 開埠（`OpenCtx::open_placeholder_raw`）。 | `wp510_b_concurrent_placeholder_attach_returns_session_recovering` |
/// | `port/port_lock`；開埠與存入 op `:3504-3509` | `preopened` mutex／`HandleParts` 保存同步開埠的 handle；佔位 W1 的 handle 存回帳本 `Held{Session}`，入口為佔位 actor 的 `PlaceholderOpened` → `RetirePlaceholder`（`ManagerExec::retire_placeholder` → `retire_released_placeholder_locked`）→ 交接 worker 的 `attach_dynamic`。 | `wp510_rpc_bind_then_device_attach_replaces_placeholder` |
/// | 開埠完成與 `port_transferred`；有效性檢查 `:3572-3615`、正式交接 `:4374-4383` | 開埠回來後重驗 stopping、取消、by_id 與 real path；有效則把 handle 移交動態 session，之後由正式 bridge 擁有。 | `wp510_rpc_bind_then_device_attach_replaces_placeholder` |
/// | 晚到開埠；開埠返回後失效及 `_finish_attach_op` `:3572-3615`、`:4320-4333` | 取消／裝置改指／shutdown 後才返回的 handle 不送 TX，嘗試 close；成功才清 op，`closed:false` 留住 inflight。 | `wp510_b_handoff_invalidated_during_open_closes_handle`; `wp510_lifecycle_shutdown_cancel_fail_close_keeps_placeholder_blocked`; `wp510_lifecycle_device_path_change_cancel_fail_close_keeps_placeholder_blocked` |
/// | `cancelled`；裝置改指 `:4031-4043`、bind `:3683-3691`、shutdown `:1175-1190`、release `:3117-3125` | 共用原子取消旗標；各取消者都阻止晚到 handle 交接，並由同一 close 回條決定是否可清除 op。 | `wp510_b_handoff_invalidated_during_open_closes_handle`; `shutdown_includes_inflight_attach`; `wp510_review_release_cancels_placeholder_attach_before_retirement`; `bind_with_inflight_attach_op_cancels_waits_3000ms` |
/// | `done`；交接完成 `:4374-4383`、作業收尾 `:4320-4365`，release 等待 `:3192-3204` | 沒有獨立 done 欄位；`inflight` 項目存活代表未完成，條件變數喚醒等待者。close 成功後移除 op，close 失敗不會誤報完成。 | `wp510_review_late_placeholder_attach_completion_clears_drain_stall`; `wp510_rpc_failed_close_keeps_placeholder_drain_stalled` |
/// | `probe_bridge`；註冊 `:4367-4372`，取消排空：shutdown `:1186-1193`、release `:3126-3131`、bind `:3686-3691`、裝置改指 `:4039-4043` | 不另建 PROBE bridge；`attach_dynamic`／`reattach_existing` 以同一預開 handle 偵測。PROBE 的 TX gate 是作業持有的 `probe_fence`／`probe_cancel`：所有取消者經 `AttachOp::cancel()` 在 fence 鎖內凍結並取消（`uart_io.py:908-918`），已越過 `still_valid()` 的 PROBE 於提交點重驗即拒絕（`:623-627`）、零 TX。 | `wp510_rpc_bind_then_device_attach_replaces_placeholder`; `wp510_tx_shutdown_after_still_valid_before_placeholder_probe_submit_sends_zero_tx`; `wp510_tx_device_path_change_before_hotplug_probe_submit_sends_zero_tx`; `wp510_rpc_shutdown_before_placeholder_probe_submit_sends_zero_tx` |
/// | `release_request/release_deadline`；開始計時 `:3084-3086`、第一次設定及重用 `:3117-3125`，等待與逾期處理 `:3192-3204` | S2-PAR-wp510r 第 15 項起 release 由 actor 主導：首次 release 的 `(source, reason)` 記在 actor 的停止待決（`PendingRelease`）；manager 在 RPC 進入時建立 3 秒絕對期限並傳給 actor，期限經 `ClaimByIdForRelease` 寫入被等待對象（作業的 `release_deadline`、帳本紀錄的 `release_deadline`）；重複／並行 release 重用首次期限，逾期即回 stalled。 | `wp510_review_release_cancels_placeholder_attach_before_retirement`; `wp510_lifecycle_repeated_release_uses_expired_attach_deadline`; `wp510_lifecycle_concurrent_releases_share_first_attach_deadline`; `wp510_review4_release_cancel_fills_null_release_metadata_and_persists` |
/// | `bind_requested`；設定與等待 `:3683-3697` | 無獨立欄位；一般 bind 以取消旗標和共用 inflight 排空。OD-63 佔位 bind 依裁決早退，不能取消或改動作業。 | `bind_with_inflight_attach_op_cancels_waits_3000ms`; `wp510_b_bind_placeholder_precedes_inflight_cancellation` |
/// | close 成功／失敗；`_finish_attach_op` `:4320-4365` | close 成功才移除 inflight；任一取消原因的 `closed:false` 都保留阻擋並以 by_id 與 `CloseReceipt.error` 告警（`:4322-4332`），release 後續維持 `DRAIN_STALLED`。佔位 W1 的 release 收尾由佔位 actor 的停止收斂補齊 `released_by`／`released_at` 並持久化（`finish_pending_open_stop`，`:4341-4363`），失敗告警後由 release 重試（`:3206-3209`）。 | `wp510_review_late_placeholder_attach_completion_clears_drain_stall`; `wp510_rpc_failed_close_keeps_placeholder_drain_stalled`; `wp510_lifecycle_shutdown_cancel_fail_close_keeps_placeholder_blocked`; `wp510_lifecycle_device_path_change_cancel_fail_close_keeps_placeholder_blocked`; `wp510_review4_failed_preopened_close_warns_with_by_id_and_error`; `wp510_review4_release_cancel_persist_enospc_fails_release_then_retries` |
/// | shutdown 取消及排空 `:1175-1239` | shutdown 取消作業並等待 `Inner::inflight` 清除；仍有 close:false 的作業回報未 drained。末段比照 `:1231-1239` 重新收集排空期間才保留的作業。 | `shutdown_includes_inflight_attach`; `wp510_lifecycle_shutdown_cancel_fail_close_keeps_placeholder_blocked`; `wp510_review5_shutdown_before_bridge_takes_preopened_fail_close_reports_stalled` |
/// | 執行緒建立；`_spawn_attach` `:4147-4150`，佔位交接同步呼叫 `:3633-3638` | `prepare_attach_worker` 先建立、放行前不碰作業；佔位交接在開埠與退休前取得 worker，`Builder::spawn()` 失敗即告警並回 RPC 錯誤（`can't start new thread`），佔位與持久化阻擋不變。自動 attach 無 RPC，告警後收尾作業。 | `wp510_review5_handoff_worker_spawn_failure_returns_error_and_keeps_placeholder`; `wp510_review5_oserror_handoff_worker_spawn_failure_returns_error_and_keeps_placeholder` |
///
/// 生命週期：建立 → 開埠完成並交接，或取消後晚到並關閉；關閉成功才移除作業，`closed:false` 一律保留作業。release 找到同一作業後取消並等待首次 deadline；期限到期回 `DRAIN_STALLED`。shutdown 取消並排空同一 inflight 集合。
/// S2-PAR-wp510r 第 15 項（擁有者 2026-11-11「wp510r release 等待改為 actor 主導」）：attach worker 作業與 close_failed 作業的 release 等待由 actor 主導——`ClaimByIdForRelease` 取消作業並登記等待（`AttachOp::release_watch`），作業收尾（`finish_worker_op`）以 `CustodyTerminal` 通知；manager 在 RPC 進入時傳入首次絕對期限，actor 將期限記在被等待對象上，並由停止待決負責 DRAIN_STALLED 與遲到的 RELEASED 收尾（T-1）。manager 不保存快照或完成義務。對應 Python 在 manager lock 下設定 `drain_stalled` 與 `drain_timeout_epoch`。
///
/// TX 來源盤點（wp510 第三次整包審查 High）：佔位交接期間與交接後、進入正式 bridge 前，可能送出 TX 的來源與其取消權：
///
/// | TX 來源 | Fence／CancelToken 來源 | shutdown／release／bind／裝置改指時是否撤銷 |
/// |---|---|---|
/// | 動態偵測 PROBE 的 `\n`（`attach_dynamic` → `detect_template` → `probe_send`） | 作業的 `probe_fence`、`probe_cancel`（`AttachOp::new` 配置，`probe_send` 登錄 token） | 是：四個取消者皆呼叫 `AttachOp::cancel()`，凍結 fence 並取消 token；提交點以 `Frozen` 拒絕。 |
/// | fallback 再解析 PROBE 的 `\n`（`reattach_existing` → `detect_template`） | 同上（同一 attach 作業） | 是（同上）。 |
/// | ready probe／login／`post_login_cmd`（正式 bridge 的 `start_login`） | session `Entry.fence`（`create_session_locked`），TxWriter 的 cancel 屬 `IoWorker` | 正式 bridge 才有；`open_bridge` 在取預開 handle 前後各檢查 stopping，stopping 時關閉 handle、零 TX；開埠後由 actor 的 `Shutdown`／`DeviceDetached`／`Release` drain 凍結 session fence。不屬交接窗口。 |
/// | human console 回放與按鍵（`human_tx`） | session `Entry.fence`；需該 epoch 的 IoWorker（`active_epoch`） | 正式 bridge 前沒有 worker，`human_tx` 回 `NotSubmitted`；之後同 session drain。 |
/// | 事件引擎 | 不送 UART TX（`event_engine` 無 `TxJob` 提交點） | 不適用。 |
/// | DETACHED-rebind（`rebind_detached` → `DeviceAttached`） | 經 actor 正式 bridge（session fence） | 佔位交接為 `dynamic_only`，不走此路徑。 |
///
/// UART handle 關閉回條盤點（wp510 第五次整包審查 High）：佔位 attach、交接到正式 bridge 接手之間，所有可能持有
/// handle 的位置與 `closed:false` 的處理。原則比照 Python：作業仍在表內時 `_finish_attach_op` 關閉失敗即保留作業、
/// 不設 `done`（`origin/main:sw_core/session_manager.py:4322-4332`），shutdown 列為 stalled（`:1231-1239`），release
/// 等待 `done` 逾期回 DRAIN_STALLED（`:3192-3204`）；後續一般開埠錯誤不得清除 stall 而回成功。
///
/// | 持有位置 | `closed:false` 的處理 | shutdown 排空判定 | release 排空判定 |
/// |---|---|---|---|
/// | ① 佔位 `device.attach` 開埠在途（作業已登錄 `inflight`，`open_exclusive` 尚未返回） | 返回後失效：`AttachOp::close_parts` 記 `close_failed`，`finish_attach_op` 保留作業 | `attach:<by_id>` 為 false | 佔位 release 等同一作業至期限回 DRAIN_STALLED |
/// | ② 退休後、worker 接手前（`AttachOp::preopened`） | worker 收尾經 `close_preopened_with_receipt` → `finish_attach_op` 保留；退休落盤失敗時作業以 `parked` 留著、不關閉（Python `_preopened_ports`），shutdown 收尾關閉並依回條保留 | 同上 | 舊佔位已退休、正式 session 尚未建立；作業留在 `inflight`，parked 者由之後的 attach／bind 接手（於同一臨界區移入交接表）或拔除時關閉；已於記憶體改綁到該 by_id 的 session 經 release 取出並關閉（Python `:3108-3111`）；以該 by_id 為舊綁定的 bind 重試時由 `close_parked_for_bind` 關閉。這三處 Python 都先取出作業：關閉未確認只告警、不保留、不登記阻擋（wp510 第 14 項） |
/// | ③ attach worker 偵測中（`attach_dynamic`／`reattach_existing` 的區域 `HandleParts`） | 一律經 `AttachOp::close_parts`，worker 結束時 `finish_attach_op` 保留 | 同上 | 一般 session 的 release 遇 `close_failed` 作業回 DRAIN_STALLED |
/// | ④ 交給 session、正式 bridge 接手前（S2-PAR-wp510r R3 起為 session 擁有的帳本紀錄：出生即接管或 `AcceptCustody`；C1′ 認領者 handle 在 `SessionIo::preopened`），`open_bridge_custody` 於 stopping、configure 失敗、路徑不符、adopt 提交點看到取消時關閉；取消者（release、bind、shutdown、裝置改指）以 `ClaimForStop`／`close_session_custody_for` 把 `Held` 轉 Closing 交關閉工作者 | `close_before_bridge`／`finish_custody_close` 告警並 `retain_unconfirmed_close`（close_failed 作業留在 `inflight`，紀錄 CloseFailed）；`open_bridge_custody` 回 `OpenFailure::CloseUnconfirmed`，actor 的 retired drain（保管紀錄）轉失敗 | 末段重收 `attach:<by_id>` 為 false；session 的 shutdown 等待者不回覆亦為 false | actor 的 release 依 T-1 於首次期限回 DRAIN_STALLED（期限記在帳本紀錄上），之後的 release 經 close_failed 作業沿用該期限 |
/// | ⑤ `open_bridge` 開埠返回時已 stopping（重組的預開或新開 handle） | 同 ④ | 同 ④ | 同 ④ |
/// | ⑥ 正式 bridge 接手後（`IoWorker` 擁有） | `WorkerStoppedReceipt.handle_closed:false` → stop 標 stalled（`worker_stopped`） | session 為 false | DRAIN_STALLED |
/// | ⑥' 開埠成功但 actor 不接手而退休的 bridge（`retire_opened_bridge`；例如 bind 等待已取走的交接列逾時設 RECOVERING 之後開埠才成功） | 退休 bridge 的回條 `handle_closed:false` → 關閉中作業保留（`close_failed`）並登記未確認關閉（`retired_open_close_receipt`） | 不列入（同 ⑥ 以外的退休 epoch） | release 等配對且 `handle_closed:true` 的回條才完成 RELEASED；`false` 回 DRAIN_STALLED，之後的 release 至期限回 DRAIN_STALLED |
/// | ⑦ parked 作業被拔除／改指（`update_devices`）、bind 收尾後的殘留 `SessionIo::preopened` | `close_session_preopened` 只告警：Python 先自 `_preopened_ports` 取出作業再關閉（`:4045-4063`、`:3776-3800`），失敗不保留 | 不列入（同 Python） | 不列入（同 Python） |
/// | ⑧ PROBE bridge | Rust 不另建 PROBE bridge，PROBE 直接用 ③ 的同一 handle | 見 ③ | 見 ③ |
///
/// 回歸：`wp510_review5_shutdown_before_bridge_takes_preopened_fail_close_reports_stalled`（④ shutdown）、
/// `wp510_review5_release_waiting_bridge_open_fail_close_reports_drain_stalled`（④⑤ release）、
/// `wp510_review5_configure_failure_fail_close_keeps_handle_in_drain`（④ configure 失敗，無 stop 在途）、
/// `wp510_review6_finish_attach_op_rereads_close_failed_under_lock`（④ 與 attach worker 收尾交錯：`finish_attach_op`
/// 於 manager 鎖內重讀 `close_failed`，不以取鎖前的快照移除已被 `retain_unconfirmed_close` 標記的作業）、
/// `wp510_review12_rpc_release_waits_retired_bridge_close_after_bind_stall`、
/// `wp510_review12_rpc_release_retired_bridge_close_failure_reports_drain_stalled`（⑥'，sw-daemon；sw-core 另有
/// `wp510_review12_*` 六案涵蓋關閉回條先到、裝置改指後新開埠失敗／成功、RELEASED 上 device.attach 落盤失敗）。
///
/// 未確認關閉的全域阻擋（wp510 第 13 項）：上表各位置的 `closed:false` 一律登記到 `UnconfirmedCloses`（Python
/// `_draining_by_ids`，`origin/main:sw_core/session_manager.py:1286-1348`；安全回條才移除 `:1346-1368`，Rust 無遲到回條，
/// 登記後持續到 daemon 結束）。登記來源：
///
/// | 來源 | Rust 登記點 | Python 對應 |
/// |---|---|---|
/// | ①②③ attach 作業關閉未確認 | `AttachOp::mark_close_failed`（`close_parts`、`finish_attach_op` 帶入的回條） | `_finish_attach_op` 關閉失敗保留作業 `:4320-4332` |
/// | ④⑤ 正式 bridge 接手前關閉未確認（含取消者以關閉工作者關閉帳本紀錄的 handle） | `close_before_bridge`／`finish_custody_close` → `retain_unconfirmed_close` | `bridge.start()` 失敗經 `_track_attach_bridge_stop` 納入 `_draining_by_ids` `:5185-5207`、`:1286-1324`；`_attach_by_id` 中止時 `_finish_attach_op` 關閉失敗，作業留在 `_active_attach_ops` `:4322-4332` |
/// | ⑥ 正式 bridge 回條 `handle_closed:false` | actor `worker_stopped` | session drain 留在 `_draining_by_ids` `:2774-2775`、`:2918-2919` |
/// | ⑥' 退休 bridge 回條 `handle_closed:false` | actor `retired_open_close_receipt` | 被取消的作業 `_finish_attach_op` 關閉失敗，留在 `_active_attach_ops` `:4322-4332` |
/// | ⑦ 不登記：Python 已先自表取出的作業（parked 作業的 release／bind／拔除，bind 收尾殘留） | `close_session_preopened` 只告警 | 先移出表再關閉 `:3108-3111`、`:3680-3681`、`:3776-3800`、`:4045-4063`；`_finish_attach_op` 只告警 `:4322-4332` |
///
/// 會開啟 UART 的入口與阻擋結果（皆為零開埠嘗試、零 TX）：
///
/// | 入口 | Rust 路徑與檢查點 | Python 對應 | 阻擋結果 | 回歸 |
/// |---|---|---|---|---|
/// | `device.attach`（一般 session） | `Service::rpc` → `route_with_selector` → actor `attach_request`（stopping 之後第一個分支） | `attach_device` `:3410-3417` | SESSION_RECOVERING＋`drain_stalled`／`drain_timeout_epoch`＋session | `wp510_review7_rpc_device_attach_after_unconfirmed_close_returns_session_recovering` |
/// | `device.attach`（OD-63 佔位） | `route_inner` → 佔位 actor 的 `attach_request`（開埠在途或集合） | 同上 | SESSION_RECOVERING | `wp510_b_concurrent_placeholder_attach_returns_session_recovering` |
/// | `session.attach` | actor `attach_request`（無 bridge 時，在途表分流之前） | `attach_session` `:3933-3944`、`:3999-4000` → `_spawn_attach` `:4113-4114` | `{"ok":true}`＋ATTACHING、last_error=None | `wp510_review7_rpc_session_attach_after_unconfirmed_close_does_not_reopen` |
/// | `session.recover`（無 bridge） | actor `recover_request` 的 Reattach 計畫 | `recover_session` `:7970-7976` | REATTACH＋ATTACHING | `wp510_review7_rpc_session_recover_after_unconfirmed_close_does_not_reopen` |
/// | `session.clear`（無 bridge） | actor `request_reattach` → `Effect::Reattach` → `spawn_attach_with` | `clear_session` `:3058-3082` | `{"ok":true}`＋ATTACHING | `wp510_review7_rpc_session_clear_after_unconfirmed_close_does_not_reopen` |
/// | `session.bind`（改綁到該 by_id） | manager `bind` → `DeviceOnline` → actor `device_attached(bind_online)` | `bind_session` `:3789-3812`、`_complete_drain` `:2955-2988` | `{"ok":true}`＋ATTACHING、last_error=None | `wp510_review7_rpc_bind_to_unconfirmed_close_by_id_does_not_reopen` |
/// | hotplug／watcher（added／changed）、bootstrap | `update_devices`／`bootstrap_attach` → `spawn_attach_with` | `update_devices` `:4081-4082`、`bootstrap_attach` → `_spawn_attach` `:4113-4114` | 早退、不改狀態 | `wp510_review7_hotplug_after_unconfirmed_close_does_not_reopen` |
/// | `DeviceAttached`（watcher 對既有 session、`rebind_detached`、`reattach_existing` 的 `send_attached`） | actor `device_attached` | `_attach_by_id` `:4847-4848` | 早退、不改狀態 | `wp510_review7_device_attached_blocked_by_unconfirmed_close` |
/// | attach worker 的 PROBE 開埠（`attach_dynamic`／`reattach_existing`） | `gated_open` 與開埠後的 `still_valid` | `_preopen_dynamic_attach_port` `:4258`、`:4299`；`_attach_by_id_dynamic` `:5523` | 不開埠；開埠後才登記者關閉 handle、不建 session | `wp510_review7_rpc_bind_to_unconfirmed_close_by_id_does_not_reopen`（交接 PROBE 被拔除後的保留） |
/// | reprobe 自動 attach（DETACHED 逾時類） | actor `reprobe_tick` 的 Attach | `_prepare_reprobe_locked` `:2248-2252` → `reconcile_readiness` `:2513-2515` | ATTACHING＋last_error=None（已記 attempt） | `wp510_review7_detached_reprobe_attach_blocked_by_unconfirmed_close` |
/// | drain 收尾再 attach（io_error、裝置改指、開埠中改指） | actor `reopen_known_device` | `_complete_drain` `:2936-2988`、`_spawn_attach` finally `:4126-4145` | io_error→ATTACHING；改指→DETACHED＋DEVICE_REBOUND_REQUIRED | `wp510_review7_io_error_reopen_blocked_by_unconfirmed_close`; `wp510_review7_rebound_reopen_blocked_by_unconfirmed_close` |
/// | 開埠執行（actor 發出 `OpenBridge` 之後才登記） | `OpenCtx::open_bridge`：取預開 handle 前與開埠返回後各檢查一次 | `_attach_by_id` `:4933-4944`；`attach_device` 開埠後重驗 `:3576-3588`、`:3614-3631` | `OpenFailure::CloseBlocked`：device.attach→SESSION_RECOVERING、session.attach→ATTACHING、其餘維持已寫入狀態 | `wp510_review7_open_bridge_gate_rejects_late_unconfirmed_close`; `wp510_review7_open_gate_close_blocked_maps_per_entry` |
///
/// ## 四張表對照（wp510 第 14 項；`origin/main:sw_core/session_manager.py`）
///
/// Python 以四張表追蹤每個預開 handle 從開啟、交接，到正式 bridge 接手或確認關閉的整段生命週期；Rust 以在途表
/// `Inner::inflight`（含 `parked`）、保管帳本（S2-PAR-wp510r R3 起取代交接表：session 擁有、尚未由正式 bridge 接手的
/// 紀錄）與 `UnconfirmedCloses` 對應。下表「交接表」各列自 R3 起讀作「session 擁有的帳本紀錄」，release／bind／shutdown／
/// 裝置改指改由 actor 的 `ClaimForStop`（manager 端為 `close_session_custody_for`）收尾，撤銷標記與
/// `ReleaseAttachPending`／`ClearRevokedHandoff` 已移除。handle 離開一張表時一定在
/// 同一個 manager 臨界區內進入下一張表（或已確認關閉），release／shutdown／bind 在任何時點都查得到。
///
/// | Python 表 | 進入 | 移出 | 讀者 | Rust 對應 |
/// |---|---|---|---|---|
/// | `_attach_ops`（開埠在途） | `attach_device` `:3502`；`_preopen_auto_attach_port` `:4191`；`_preopen_dynamic_attach_port` `:4277` | OSError `:3532-3533`；轉 `_preopened_ports` `:3592-3593`；失效 `:3611-3612`；`:4202-4203`、`:4238-4239`、`:4244-4245`；`:4287-4288`、`:4306-4307`、`:4309-4310`；bind 無 bridge `:3777`；`_finish_attach_op` `:4336-4338` | freeze `:1156`；shutdown `:1181-1185`、`:1219-1239`；`_attach_inflight_draining_locked` `:3394`；`attach_device` `:3428-3432`、`:3459`；release `:3104-3107`；bind `:3676-3678`；`attach_session` `:3888-3891`、`:3959-3962`；`update_devices` `:4031-4034`；`:4168-4176`、`:4260-4263`；passthrough 升級 `:4510-4513` | `inflight` 的作業（`attach_released_placeholder` 登錄後開埠；worker 的 `gated_open`） |
/// | `_preopened_ports`（已開埠、沒有 worker） | `attach_device` 成功 `:3592`（佔位交接 `:3608`）；存檔失敗時留著 `:3633-3637` | release `:3110`；bind `:3681`、`:3778`；`update_devices` `:4052`；`_attach_by_id` 轉 active `:4852-4854`；`_finish_attach_op` `:4336-4338` | shutdown 未消費者直接收尾 `:1219-1227`；`attach_device` `:3430`、`:3459`；`attach_session` `:3891`、`:3962`；`_attach_by_id` `:4913`；`:4168`、`:4260`；`:4513`、`:5535`、`:5674` | `inflight` 中 `parked` 的作業（佔位退休落盤失敗）；交給 worker 前的 `AttachOp::preopened` |
/// | `_active_attach_ops`（attach 執行緒持有：偵測、建 bridge） | `_attach_by_id` `:4852-4854`；`:4238`；`:4306` | `_handoff_attach_op_locked` `:4381-4382`；`_finish_attach_op` `:4336-4338`（關閉失敗不移除 `:4322-4332`） | shutdown `:1181-1185`、`:1219-1239`；`:3394`；`attach_device` `:3431`；release `:3104-3107`（取消並等待 `:3117-3131`、`:3188-3204`）；bind `:3676-3697`；`attach_session` `:3889`、`:3960`；`update_devices` 取消 `:4035-4043`、`:4050`；`_register_probe_bridge` `:4369`；`:4511`、`:5433`、`:5535`、`:5674` | worker 持有期間：`inflight` 的作業；worker 把 handle 交給 session 後：交接表 `handoff`（`HandoffEntry`，actor 的 `OpenBridge` 是持有者；`open_bridge` 取走時 `taken`、收尾 `settle_handoff`）；取消者認領未取走的交接列後：`inflight` 的關閉中作業（`claim_handoff_for_close_locked` 於同一臨界區移入，`close_claimed_handoff` 確認關閉才移出，對應 Python 作業留在 `_active_attach_ops` 至 `_finish_attach_op` 完成） |
/// | `_draining_by_ids`（bridge 排空未取得安全回條） | `_begin_attach_bridge_stop_locked` `:1324`；`_begin_drain_locked` `:2774-2775` | `_complete_attach_bridge_stop` `:1350`、`:1368`；`_complete_drain` `:2918-2919` | shutdown `:1195`、`:1260-1263`；`:3284`、`:3320`；`:3390`；`attach_device` `:3410`、`:3469`；`_spawn_attach` `:4113`、`:4137`；`:4174`、`:4258`、`:4299`；`:4416`、`:4505`；`_attach_by_id` `:4847`、`:4938`、`:4991`、`:5014` | `UnconfirmedCloses`：正式 bridge 回條 `handle_closed:false`（actor `worker_stopped`）與正式 bridge 接手前關閉未確認（`close_before_bridge`）；另含 Python 作業因關閉失敗而留在表內的情形（`mark_close_failed`；Rust actor 不讀 manager 表，以同一集合阻擋開埠入口） |
///
/// 消費者在各時點的行為：
///
/// | 時點（handle 在哪） | release | shutdown | bind（舊 by_id） | 裝置拔除／改指 |
/// |---|---|---|---|---|
/// | 開埠在途／worker 持有（`inflight`，非 parked） | 取消並等待作業收尾，期限到回 DRAIN_STALLED（第 15 項起由 actor 的 `ClaimByIdForRelease` 取消並等待，`claim_by_id_for_release_locked`）；S2-PAR-wp510r R4 起本 session 的 W6 再解析作業（`AttachOp::external`）不在此等待，改由 actor 的 `ClaimForStop` 寫入帳本紀錄的取消並依 T-1 等其終態 | 取消並等待，未收尾列 stalled | 取消並等待，逾時 SESSION_RECOVERING；W6 作業同 release 改由 actor 的 BindWait 等到終態 | 取消；worker 收尾關閉 |
/// | parked（`inflight`，`parked`） | 第 15 項起由 actor 的 `ClaimByIdForRelease` 取出、紀錄轉 Closing 交關閉者，等配對終態；未確認轉 CloseFailed，依 T-1 於首次期限回 DRAIN_STALLED（已知差異 N-14） | 不取出直接關閉；未確認保留並列 stalled | 取出並關閉（`close_parked_for_bind`）；未確認只告警，照常改綁 | 取出並關閉；未確認只告警 |
/// | 交給 session、actor 尚未接手（`handoff`，未 `taken`） | 認領並留撤銷標記（排入的 `open_bridge` 回 `CloseBlocked`、不另開新 handle；標記交 actor，無開埠在途即移除、開埠在途則於其 `BridgeOpened` 終態移除，不隨 release 返回或逾時移除），handle 移入關閉中作業並寫入第一個 release 的請求與期限；鎖內排入 `ReleaseAttachPending`（Python 設 RECOVERING `:3133-3139`）；專用執行緒關閉，release 照在途作業等待：確認關閉後交 actor 完成 RELEASED，期限到回 DRAIN_STALLED、遲到的關閉由 `PlaceholderAttachSettled` 完成 RELEASED；未確認保留 | session 排空後認領並關閉；未確認保留並列 stalled | 認領並關閉後重試；未確認保留，逾時 SESSION_RECOVERING | 認領並關閉；未確認保留 |
/// | 交接列的關閉中作業（`inflight`，取消者正在關閉） | 取得同一作業、沿用首次期限等待（`:3104-3107`、`:3117-3125`），確認關閉前不回成功 | 等待，未收尾列 stalled | 等待，逾時 SESSION_RECOVERING | 已取消，由關閉者收尾 |
/// | `open_bridge` 已取走（`handoff`，`taken`） | 交 actor（開埠在途的 pending stop） | 等待 `settle_handoff` | 等待 `settle_handoff`，逾時 SESSION_RECOVERING | 交 actor 的 `DeviceDetached` |
///
/// 回歸：`wp510_review9_rpc_release_before_bind_device_online_closes_adopted_handle`（第七次審查 High）、
/// `wp510_review9_rpc_release_before_bind_device_online_close_unconfirmed_drain_stalled`、
/// `wp510_review9_rpc_shutdown_before_bind_device_online_closes_adopted_handle`、
/// `wp510_review9_rpc_shutdown_before_bind_device_online_close_unconfirmed_reports_stalled`、
/// `wp510_review9_rpc_rebind_before_bind_device_online_closes_adopted_handle`、
/// `wp510_review9_rpc_release_with_parked_handle_of_bound_session_closes_it`、
/// `wp510_review9_rpc_release_before_bridge_takes_dynamic_handoff_closes_without_reopen`、
/// `wp510_review8_rpc_bind_retry_parked_close_unconfirmed_keeps_block`（第七次審查 Medium）、
/// `wp510_review9_release_during_existing_session_redetect_cancels_and_waits`（sw-core）、
/// `wp510_review10_rpc_second_release_waits_handoff_close_in_progress`、
/// `wp510_review10_rpc_releases_drain_stalled_while_handoff_close_blocked`（第八次審查 High P8-e25b69c-1）、
/// `wp510_review10_rpc_release_after_revoked_bridge_open_reported_completes`（撤銷標記先於 `Release` 回報）、
/// `wp510_review10_rpc_release_timeout_then_late_redetect_finish_completes_release`、
/// `wp510_review10_late_redetect_finish_after_release_timeout_completes_release`（sw-core；第八次審查 High P8-e25b69c-2）、
/// `wp510_review11_rpc_release_timeout_keeps_revoke_until_bridge_open_reports`、
/// `wp510_review11_open_failure_after_release_stalled_lets_late_settle_release`、
/// `wp510_review11_open_success_after_release_stalled_lets_late_settle_release`（sw-core；第九次審查 High P8-8463b22-1）。
/// 作業收尾時要送出的等待通知：(等待 token, 是否確認關閉, 關閉錯誤, 等待者 control sender)。
type ReleaseWatchNotice = (u64, bool, Option<String>, Vec<ControlSender>);

/// `AttachOp::release_watch` 的內容：等待作業收尾的 release（S2-PAR-wp510r 第 15 項）。
#[derive(Clone, Debug, Default)]
struct ReleaseWatch {
    /// 等待身分（帳本 token 空間，`CustodyLedger::alloc_token`；不與帳本紀錄 token 混用）。
    token: u64,
    /// 等待者 session id（收尾時以 sid 找 actor 送 `CustodyTerminal`）。
    sids: Vec<String>,
}

#[derive(Clone)]
struct AttachOp {
    catalog_retry: Arc<AtomicBool>,
    catalog: Arc<Mutex<Option<Arc<crate::profile_catalog::ProfileCatalog>>>>,
    token: u64,
    /// 作業所屬 by_id；`close_parts` 關閉未確認時據此登記 `unconfirmed`。
    by_id: String,
    /// 全 daemon 共用的未確認關閉集合（`Shared::unconfirmed_closes`）。
    unconfirmed: Arc<UnconfirmedCloses>,
    cancelled: Arc<AtomicBool>,
    /// 同一 op 的重複／並行 release 共用首次排空期限（Python `_AttachOp.release_deadline`）。
    release_deadline: Arc<Mutex<Option<Instant>>>,
    /// S2-PAR-wp510r 第 15 項（設計 §3.1.4 release）：release 的 actor 以 `ClaimByIdForRelease` 取消本作業並等它收尾時
    /// 登記的等待身分（帳本 token 空間的新 token）與等待者 sid。作業收尾（`finish_worker_op`）以該 token 記終態並通知
    /// 等待者（`CustodyTerminal`；送不進去時由 actor 的 `CustodyPoll` 補收）。Python release 取得作業後等其 `done`、
    /// 逾時後作業才收尾時 `_finish_attach_op` 仍完成 release（`origin/main:sw_core/session_manager.py:3104-3131`、
    /// `:3188-3204`、`:4340-4363`），Rust 由 actor 保留停止待決並在收到終態時完成。
    release_watch: Arc<Mutex<Option<ReleaseWatch>>>,
    /// `close()` 的失敗回條必須跨 worker 收尾保留，不能因取消原因不同而移除 inflight。
    close_failed: Arc<AtomicBool>,
    /// 尚未告警的關閉錯誤（`CloseReceipt.error`）；`finish_attach_op` 以 by_id 告警後清除（Python
    /// `_finish_attach_op` `session_manager.py:4322-4332`）。
    close_error: Arc<Mutex<Option<String>>>,
    /// clear 收尾的再 attach（`Effect::Reattach`）：session 已是 ATTACHING 但未開埠，仍須再解析（審查 F62）。
    /// 在途 op 與 clear 重疊時由 `spawn_attach_with` OR 進來，避免該次再解析遺失（審查 F98）。
    after_clear: Arc<AtomicBool>,
    /// OD-63：佔位交接略過 DETACHED-rebind，只走 template 動態偵測。
    dynamic_only: bool,
    /// PROBE／device.attach 已獨占開啟的 handle；交給偵測後再由正式 bridge 接手。
    preopened: Arc<Mutex<Option<Preopened>>>,
    /// 未消費的預開作業（Python 留在 `_preopened_ports`、沒有 worker）：佔位退休落盤失敗後 `_spawn_attach` 未執行
    /// （`origin/main:sw_core/session_manager.py:3633-3637`）。之後由 `spawn_attach_with`／bind 取走 handle 接手
    /// （`_attach_by_id` `:4852-4854`），裝置拔除或改指時關閉（`update_devices` `:4045-4063`），shutdown 收尾關閉
    /// （`shutdown_drain` `:1218-1227`）；以該 by_id 為舊綁定的 bind 先關閉再重試（`bind_session` `:3680-3694`）。
    /// 取用者以 `swap(false)` 認領，只會有一個。
    parked: Arc<AtomicBool>,
    /// PROBE 的提交 Fence（Python `_AttachOp.probe_bridge` 的 TX gate，`session_manager.py:4367-4372`）：作業建立即配置，
    /// 取消者於 fence 鎖內凍結；已越過 `still_valid()` 的 PROBE 於提交點重驗即拒絕（`uart_io.py:623-627`）。
    probe_fence: Arc<Fence>,
    /// PROBE TxWriter 的 CancelToken（Python `begin_drain` 的 `_tx_cancel.set()`，`uart_io.py:908-918`）；
    /// `probe_send` 登錄，取消者一併撤銷進行中的寫入。
    probe_cancel: Arc<Mutex<Option<CancelToken>>>,
    /// S2-PAR-wp510r（C1′）：作業持有、自保管帳本認領出來的 handle 所屬紀錄 token（0＝無）。佔位開埠於登記時設定，
    /// parked 續行與交接列的關閉中作業隨 `Preopened::custody` 帶入，`attach_dynamic` 自帳本取 handle 時設定。
    custody_token: Arc<AtomicU64>,
    /// 作業曾以 `close_parts` 確認關閉 handle（`closed:true`）；`finish_attach_op` 據此結算仍為 `Taken` 的帳本紀錄
    /// （handle 交給 session 或出生即接管者不設定，紀錄由接手方結算）。
    handle_closed: Arc<AtomicBool>,
    /// S2-PAR-wp510r R4（設計 §3.1.4 W6）：既有 session 的 #181 再解析作業（W6）。其 handle 走外部 attach 協定
    /// （`BeginExternalAttach` → 帳本紀錄 owner＝該 session → `CustodyOffer`），停止由 actor 的 `ClaimForStop` 收尾：
    /// manager 的 release 與 bind 不再取消或等待此作業（取代原本的一般 session release 等待與 #26 等待迴圈）。
    external: Arc<AtomicBool>,
    /// BC-40（O3）：作業因裝置離線而取消。之後裝置插回時不能與它並行另開，改記 `respawn`、由它收尾後重新起一個；改指而
    /// 取消者不在此列（issue 384：不自動接回）。
    device_gone: Arc<AtomicBool>,
    /// BC-40（O3）：`device_gone` 之後裝置已插回，作業收尾時重新 `spawn_attach_with`。
    respawn: Arc<AtomicBool>,
    /// BC-40（O3）：在途期間又收到 `Effect::Reattach`、尚未由本作業取用。`reattach_existing` 判斷 session 狀態時取用；到收尾
    /// 仍在者表示要求晚於該判斷，actor 正停在 ATTACHING 等再解析，須重新起一個作業。
    reattach_waiting: Arc<AtomicBool>,
}

impl AttachOp {
    fn new(
        by_id: &str,
        unconfirmed: &Arc<UnconfirmedCloses>,
        after_clear: bool,
        dynamic_only: bool,
        preopened: Option<Preopened>,
    ) -> AttachOp {
        let preopened_custody = preopened.as_ref().and_then(|pre| pre.custody);
        AttachOp {
            catalog_retry: Arc::new(AtomicBool::new(false)),
            catalog: Arc::new(Mutex::new(None)),
            token: NEXT_ATTACH_OP_TOKEN.fetch_add(1, Ordering::Relaxed),
            by_id: by_id.to_string(),
            unconfirmed: Arc::clone(unconfirmed),
            cancelled: Arc::new(AtomicBool::new(false)),
            release_deadline: Arc::new(Mutex::new(None)),
            release_watch: Arc::new(Mutex::new(None)),
            close_failed: Arc::new(AtomicBool::new(false)),
            close_error: Arc::new(Mutex::new(None)),
            after_clear: Arc::new(AtomicBool::new(after_clear)),
            dynamic_only,
            preopened: Arc::new(Mutex::new(preopened)),
            parked: Arc::new(AtomicBool::new(false)),
            probe_fence: Fence::new(),
            probe_cancel: Arc::new(Mutex::new(None)),
            custody_token: Arc::new(AtomicU64::new(preopened_custody.unwrap_or(0))),
            handle_closed: Arc::new(AtomicBool::new(false)),
            external: Arc::new(AtomicBool::new(false)),
            device_gone: Arc::new(AtomicBool::new(false)),
            respawn: Arc::new(AtomicBool::new(false)),
            reattach_waiting: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 記錄作業持有之 handle 的保管帳本 token（C1′ 認領或佔位登記）。
    fn set_custody_token(&self, token: u64) {
        self.custody_token.store(token, Ordering::SeqCst);
    }

    fn custody_token(&self) -> Option<u64> {
        match self.custody_token.load(Ordering::SeqCst) {
            0 => None,
            token => Some(token),
        }
    }

    /// 帳本紀錄 `token` 是否由本作業登記（未消費的預開以作業 token 登記、W6 以預配的保管 token 登記）。移除 `Opening`
    /// 紀錄前一律比對（Q7）。
    fn owns_record(&self, token: u64) -> bool {
        token == self.token || self.custody_token() == Some(token)
    }

    /// 是否有人等這個作業收尾（release 的等待、裝置插回或再 attach 的要求）：作業只能走 `finish_worker_op` 結束。
    fn has_waiters(&self) -> bool {
        lock(&self.release_watch).is_some() || self.wants_respawn()
    }

    /// 作業移出在途表之後是否要重新起一個：離線取消後裝置已插回，或在途期間收到還沒取用的再解析要求。
    fn wants_respawn(&self) -> bool {
        self.respawn.load(Ordering::SeqCst) || self.reattach_waiting.load(Ordering::SeqCst)
    }

    /// 撤銷作業（裝置改指、bind、shutdown、release 共用）：先發布取消旗標，再於 PROBE Fence 鎖內凍結、
    /// 取消已登錄的 PROBE 寫入（Python 各取消者 `op.cancelled.set()` 後對 `op.probe_bridge.begin_drain()`）。
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.probe_fence.with(|f| f.frozen = true);
        if let Some(token) = lock(&self.probe_cancel).as_ref() {
            token.cancel();
        }
    }

    fn take_preopened(&self) -> Option<Preopened> {
        lock(&self.preopened).take()
    }

    fn close_preopened_with_receipt(&self) -> Option<CloseReceipt> {
        self.take_preopened().map(|pre| self.close_parts(pre.parts))
    }

    fn close_parts(&self, parts: HandleParts) -> CloseReceipt {
        let receipt = parts.close();
        if receipt.closed {
            self.handle_closed.store(true, Ordering::SeqCst);
        } else {
            self.mark_close_failed(close_error_text(&receipt));
        }
        receipt
    }

    /// 關閉未確認：保留作業（`finish_attach_op`）並登記 by_id 的未確認關閉阻擋（Python `_finish_attach_op` 關閉失敗即回
    /// False、作業留在表內，`origin/main:sw_core/session_manager.py:4320-4332`）。
    fn mark_close_failed(&self, error: String) {
        lock(&self.close_error).get_or_insert(error);
        self.close_failed.store(true, Ordering::SeqCst);
        self.unconfirmed.insert(&self.by_id);
    }
}

/// 只供測試（test-fakes）：綁定 by_id 的一次性暫停點。
#[cfg(feature = "test-fakes")]
type ByIdTestHook = (String, Box<dyn FnOnce() + Send>);

/// 只供測試（test-fakes）：綁定 session_id 的一次性鉤子。
#[cfg(feature = "test-fakes")]
type SidTestHook = (String, Box<dyn FnOnce() + Send>);

/// 佔位 W1 預先準備的交接 worker（`Inner::prepared`）：dynamic_only 作業與尚未放行的執行緒。
///
/// 同一 token 的紀錄從準備（開埠之前）存活到 `RetirePlaceholder` 在 manager 鎖內消費（或 `DiscardHandoffWorker` 丟棄），
/// 因此也承載本次佔位開埠作業的裝置取消：`open_placeholder_raw` 在登記帳本紀錄的鎖區段設定 `watch_path`，此後
/// `update_devices` 見同一 by_id 不再指向它（改指或離線）就設 `device_cancelled`，之後路徑恢復也不清除。對應 Python
/// `update_devices` 對 `_attach_ops` 作業 `op.cancelled.set()`（`origin/main:sw_core/session_manager.py:4031-4034`），
/// 作業從登記（`:3494-3501`）存活到 OSError 收尾的鎖區段（`:3527-3533`）；帳本紀錄在無 handle 收尾時已結算，
/// 不能再承載取消（審查 P8-a07fdfb-1）。
pub struct PreparedHandoff {
    op: AttachOp,
    worker: PreparedAttachWorker,
    /// 本次佔位開埠的原路徑；`None` 表示尚未登記開埠（裝置更新不影響）。
    watch_path: Option<String>,
    /// 登記開埠後同一 by_id 曾不指向 `watch_path`（不可撤銷）。
    device_cancelled: bool,
}

/// 已建立、尚未放行的 attach worker 執行緒（`Shared::prepare_attach_worker`）。
struct PreparedAttachWorker {
    go: Sender<()>,
}

impl PreparedAttachWorker {
    /// 放行 worker 執行 attach 本體並於結束時收尾作業。
    fn start(self) {
        let _ = self.go.send(());
    }
}

/// Python `threading.Thread.start()` 無法建立執行緒時的 `RuntimeError` 訊息（RPC 邊界的 `str(exc)`）。
const THREAD_START_FAILED: &str = "can't start new thread";

#[derive(Default)]
struct Inner {
    /// session_id → 鏡像（插入順序＝建立順序，selector 的 tiebreak 與 DETACHED-rebind 候選都依此）。
    sessions: IndexMap<String, Entry>,
    /// 裝置表：鍵為 manager 稱呼該裝置的名稱（BC-34 Y12，見 `Shared::device_key_locked`；同一塊板的其他路徑對回宣告
    /// 它的 target），值為掃描來源的原始資訊（`by_id` 為掃描來源保留的名稱）。
    devices: BTreeMap<String, DeviceInfo>,
    /// 最近一次 `update_devices` 收到的掃描結果（未改名）；`session bind` 綁到線上裝置的別名時據此重新命名（Y12）。
    raw_devices: Vec<(String, DeviceInfo)>,
    /// startup 預配 COM（#100）：by_id → COM。
    pending_com: HashMap<String, String>,
    /// by_id → 進行中的 attach 作業（Python `_attach_ops`／`_preopened_ports`（`parked`）／`_active_attach_ops`）。
    inflight: HashMap<String, AttachOp>,
    /// SC-11 stopping gate。
    stopping: bool,
    /// interactive_id → session_id。
    interactive: HashMap<String, String>,
    /// p279：目前 active lease 中的 TCP owner mirror ID（不出現在 RPC/state）。
    tcp_mirror_leases: HashSet<String>,
    /// 動態偵測當時的 real_path（sticky 的 TOCTOU 比對；#95 HIGH#2）。
    probe_paths: HashMap<String, String>,
    /// 換 profile 改名留下的舊編號 → 現行編號；只供已解析、送達途中的請求使用，`resolve` 不查。每個 COM 至多一個 profile 一筆。
    renamed_sids: HashMap<String, String>,
    /// P8 Task 8：flash-critical 的 COM（Python `_flash_critical_coms`；#83 RACE-2 final）。
    flash_critical: HashSet<String>,
    /// P8 Task 14：SC-11 交接凍結成立中（Python `_handoff_frozen`）：新建 session 的 fence 承接交接凍結。
    handoff_frozen: bool,
    /// P8 Task 14：`begin_shutdown` 已呼叫（交接回滾只還原自己設的 stopping gate，不撤銷 shutdown 的）。
    shutdown_started: bool,
    /// S2-PAR-wp510r：by_id 保管帳本（尚未被 actor 確認接手的 handle 或 IoWorker；設計 §3.1.2）。
    custody: crate::custody::CustodyLedger,
    /// S2-PAR-wp510r R5（設計 §3.1.4 W1 第 2 步、D3）：佔位 attach 預先準備的交接 worker（帳本 token → 作業與執行緒），
    /// `RetirePlaceholder` 退休成功時放行，其他結束路徑丟棄（`Effect::DiscardHandoffWorker`）。
    prepared: HashMap<u64, PreparedHandoff>,
    /// S2-PAR-wp510r：DeviceAttached 送達義務（設計 §3.1.2 C4；由送達者執行緒執行）。
    deliverer: crate::custody::Deliverer,
    /// BC-34 H1～H4：等待名稱穩定、尚未處理的裝置（鍵：`device_identity`）。只在掃描處理中加入；自動 attach 路徑
    /// （`spawn_attach`）略過其中的裝置。裝置有了持有者就結束等待，之後的掃描才不會把它當成尚未接上而改歸別的 session：
    /// 開始 attach 作業（`spawn_attach_with`）、`session bind`（`bind`），以及 session actor 自行開埠的唯一登記點
    /// （`register_plain_open`，涵蓋 `device.attach`、`session.attach`、`session.recover`；開埠失敗即恢復等待）。
    settling: HashMap<String, Settling>,
    /// BC-34：上一次掃描處理時因開埠或停止尚未結算而沿用原名稱的裝置（`DeviceClaim::Attaching` 的鍵）。結算後由
    /// `scan_completed` 以同一份掃描重新判斷歸屬（watcher 在內容不變時只送 Tick，不會再送 Delta）。
    recheck_names: HashSet<String>,
    /// 最近一輪是否有有效快照；失敗時穩定期限不得造成立即重掃。
    last_scan_succeeded: bool,
    /// BC-34 H5：已記過「別名晚出現、不在線上換手」WARNING 的（裝置、宣告它的 target sid）；裝置離線即移除。
    late_alias_warned: HashSet<(String, String)>,
}

/// BC-34 H3：名稱集合一直改變時，自第一次看到起最多等待的時間。
const NAME_SETTLE_MAX_NS: u64 = 3_000_000_000;

/// BC-34 H1：名稱集合維持相同的時間（原每秒掃描的兩個相鄰快照）。
const NAME_SETTLE_STABLE_NS: u64 = 1_000_000_000;

/// BC-34 H1～H4：一個等待名稱穩定的裝置。
#[derive(Debug)]
struct Settling {
    /// 裝置目前在 `Inner::devices` 的鍵。
    key: String,
    /// 最近一次掃描看到的名稱集合（`device_names`，已排序）。
    names: Vec<String>,
    /// 第一次看到的時間（manager 時鐘 `mono_ns`）。
    first_seen_ns: u64,
    /// 名稱集合最近一次變動的時刻。
    stable_since_ns: u64,
}

/// BC-34：`Shared::device_key_locked` 判定的裝置歸屬。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeviceClaim {
    /// 沒有 session 認領（未知裝置）。
    Unknown,
    /// 有 released 列。
    Released,
    /// 黏著：裝置表（上一份快照）已用這塊板的某個名稱、且該名稱已有 session 認領。
    Sticky,
    /// 裝置表已用這塊板的某個名稱，該名稱的 attach 作業（動態偵測、改綁）、開埠或停止流程在途：可能已持有 handle，沿用
    /// 原名稱，不撤銷、不由別的 session 另開同一實體裝置；結算後再判斷（`Inner::recheck_names`）。
    Attaching,
    /// YAML target 認領。
    Yaml,
    /// YAML target 以外的 session 認領。
    Session,
}

/// BC-34 H5、H9：認領某名稱的 session 是否持有該裝置的 handle。以保管帳本、attach 作業與 bridge 登記判斷，不由 session
/// 狀態推斷（手動 attach 開埠在途時狀態仍是 DETACHED）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Holding {
    /// bridge 在線。
    Held,
    /// 開埠、交接或停止流程尚未結算。
    Pending,
    /// 沒有 handle，也沒有在途工作（例如開埠失敗或登入失敗後停在 DETACHED）。
    Idle,
}

/// BC-34 H1～H5：同一塊板跨掃描的識別（實體路徑；掃描來源未提供時用掃描來源保留的名稱）。
fn device_identity(info: &DeviceInfo) -> &str {
    if info.real_path.is_empty() {
        &info.by_id
    } else {
        &info.real_path
    }
}

/// P8 Task 14：偵測 PROBE 的 fence（每次 `probe_send` 新建）與交接凍結旗標，同一把鎖內登記與讀取：
/// probe 要嘛在凍結前登記（由 `freeze_for_handoff` 凍結並等收斂），要嘛在凍結後建立即帶凍結。上限＝同時在途的
/// attach worker 數（每個 worker 一次只送一筆 PROBE）。
#[derive(Default)]
struct HandoffProbes {
    frozen: bool,
    live: Vec<Arc<Fence>>,
}

impl Inner {
    fn delivery_is_current(
        &self,
        actor: crate::custody::ActorId,
        by_id: &str,
        real_path: &str,
        bind_gen: u64,
    ) -> bool {
        !self.stopping
            && self.device_path(by_id) == Some(real_path)
            && self.sessions.values().any(|entry| {
                entry.actor_id == actor
                    && entry.profile.device_by_id == by_id
                    && entry.binding_generation == bind_gen
            })
    }

    fn new(
        unconfirmed: Arc<UnconfirmedCloses>,
        admission: Arc<crate::admission::AdmissionGate>,
    ) -> Self {
        Self {
            sessions: IndexMap::new(),
            devices: BTreeMap::new(),
            raw_devices: Vec::new(),
            pending_com: HashMap::new(),
            inflight: HashMap::new(),
            stopping: false,
            interactive: HashMap::new(),
            tcp_mirror_leases: HashSet::new(),
            probe_paths: HashMap::new(),
            renamed_sids: HashMap::new(),
            flash_critical: HashSet::new(),
            handoff_frozen: false,
            shutdown_started: false,
            custody: crate::custody::CustodyLedger::new(unconfirmed),
            prepared: HashMap::new(),
            deliverer: crate::custody::Deliverer::new(admission),
            settling: HashMap::new(),
            recheck_names: HashSet::new(),
            last_scan_succeeded: true,
            late_alias_warned: HashSet::new(),
        }
    }

    /// BC-34 H1：`by_id` 有了持有者 → 結束等待名稱穩定，回傳原本的等待（沒有在等待時 `None`）。
    fn end_name_wait(&mut self, by_id: &str) -> Option<Settling> {
        let id = self
            .settling
            .iter()
            .find(|(_, s)| s.key == by_id)
            .map(|(id, _)| id.clone())?;
        self.settling.remove(&id)
    }

    /// BC-34 H1：結束等待後開埠失敗、仍沒有持有者 → 恢復等待。期間的掃描把裝置當成黏著，因此同時排入重新判斷歸屬
    /// （`recheck_names`）；裝置已離線或改指時丟棄（H4）。
    fn resume_name_wait(&mut self, wait: Settling) {
        let Some(id) = self
            .devices
            .get(&wait.key)
            .map(|d| device_identity(d).to_string())
        else {
            return;
        };
        if wait.names.contains(&id) {
            self.recheck_names.insert(wait.key.clone());
            self.settling.entry(id).or_insert(wait);
        }
    }

    /// `by_id` 有開埠、交接或關閉尚未結算：attach 作業在途，或保管帳本仍有紀錄（登記開埠起，到 actor 接手 bridge 或確認
    /// 關閉為止；關閉未確認者一直保留）。
    fn handle_in_transit(&self, by_id: &str) -> bool {
        self.attach_in_flight(by_id) || self.custody.get_custody(by_id).is_some()
    }

    /// `by_id` 有一次以 `real_path` 進行、沒有被取消的開埠（登記開埠起，到 actor 接手 bridge 為止）。
    fn opening_at(&self, by_id: &str, real_path: &str) -> bool {
        self.custody.get_custody(by_id).is_some_and(|rec| {
            rec.real_path == real_path
                && rec.cancel.is_none()
                && matches!(
                    rec.phase,
                    crate::custody::CustodyPhase::Opening { .. }
                        | crate::custody::CustodyPhase::Taken { .. }
                )
        })
    }

    /// `by_id` 的 attach 作業在途（有 worker；不含未消費的預開作業 `parked`，其 handle 於改名時由 `update_devices` 關閉）。
    fn attach_in_flight(&self, by_id: &str) -> bool {
        self.inflight
            .get(by_id)
            .is_some_and(|op| !op.parked.load(Ordering::SeqCst))
    }

    fn session_by_id(&self, by_id: &str) -> Option<&Entry> {
        self.sessions
            .values()
            .find(|e| e.profile.device_by_id == by_id)
    }

    fn actor_id(&self, sid: &str) -> Option<crate::custody::ActorId> {
        self.sessions.get(sid).map(|entry| entry.actor_id)
    }

    fn resolve(&self, selector: &str) -> Option<&Entry> {
        if let Some(e) = self.sessions.get(selector) {
            return Some(e);
        }
        self.sessions
            .values()
            .find(|e| e.profile.com == selector || e.profile.alias == selector)
    }

    /// 解析後才改名的請求以現行編號送達；仍存在的編號一律以自己為準。
    fn current_sid<'a>(&'a self, sid: &'a str) -> &'a str {
        if self.sessions.contains_key(sid) { return sid; }
        self.renamed_sids.get(sid).map_or(sid, String::as_str)
    }

    fn device_path(&self, by_id: &str) -> Option<&str> {
        self.devices.get(by_id).map(|d| d.real_path.as_str())
    }

    /// `_next_dynamic_com`：既有 session 與預配號以外的最小空號。
    fn next_dynamic_com(&self) -> String {
        let mut used: HashSet<&str> = self
            .sessions
            .values()
            .map(|e| e.profile.com.as_str())
            .collect();
        used.extend(self.pending_com.values().map(String::as_str));
        let mut i = 0usize;
        while used.contains(format!("COM{i}").as_str()) {
            i += 1;
        }
        format!("COM{i}")
    }
}

/// 測試台的 line 靜置選擇（產品與 daemon 建構一律為 `Product`）。
#[cfg(feature = "test-fakes")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LineQuietTestMode {
    /// 不覆寫：Q 取自產品碼（0.5.2 起為公式值，BC-30）。
    Product,
    /// 固定覆寫（`Some(0)` 為既有測試台預設）。
    Fixed(u64),
    /// 每個 session 以自己的 UART 設定套用公式 Q（`line_quiet::quiet_ns_for_uart`），用於驗證 Q 機制本身。
    Formula,
}

#[cfg(feature = "test-fakes")]
impl LineQuietTestMode {
    fn resolve(self, uart: &UartProfile) -> Option<u64> {
        match self {
            LineQuietTestMode::Product => None,
            LineQuietTestMode::Fixed(value) => Some(value),
            LineQuietTestMode::Formula => Some(crate::line_quiet::quiet_ns_for_uart(uart)),
        }
    }
}

/// manager 與各 executor／worker 共用的依賴與狀態。
struct Shared {
    /// SC-40：已退役、可能還占著固定埠的 console hub。整個 daemon 共用一份：同一塊板可能改由另一個 session 接手，
    /// 開同一個埠前要等得到原持有者的關閉回條。關閉完成的項目在下次登記時清掉。
    console_retirements: Mutex<Vec<Arc<ConsoleRetirement>>>,
    #[cfg(feature = "test-fakes")]
    ready_notifications: Mutex<Vec<Sender<String>>>,
    watcher_changed: (Sender<()>, Receiver<()>),
    /// 單元測試專用：不耗盡主機資源即可注入關閉工作者建立失敗。
    #[cfg(all(test, feature = "test-fakes"))]
    reject_custody_closer: AtomicBool,
    /// 單元測試專用：固定在 open 已認領、adopt 尚未提交的交錯點。
    #[cfg(all(test, feature = "test-fakes"))]
    open_before_commit: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 在途的背景工作數：開埠／持久化工作者已受理、尚未執行完的工作，以及已建立、尚未結束的 attach worker 執行緒。工作
    /// 送出最後一個事件（`BridgeOpened`、`StateCommitted`、收尾後的重新 attach）之後才減一；測試台以它判定靜止。
    background_jobs: Arc<AtomicUsize>,
    /// 測試台專用的每個 manager 覆寫；產品與 daemon 建構預設為 None。
    #[cfg(feature = "test-fakes")]
    line_quiet_override_ns: Mutex<LineQuietTestMode>,
    serial: Arc<dyn SerialBackend>,
    uart_excl: Arc<dyn UartExclusive>,
    /// console 後端：哨兵 PTY 工廠（審查 F43）與 P6 Task 9／10 的 PTY 建立、ConsoleHub 的 mux。
    console: Arc<dyn ConsoleTransportFactory>,
    console_ports: sw_proto::config_types::ConsolePorts,
    windows_serial_console: Option<SerialConsoleMap>,
    wal: Arc<WalWriter>,
    registry: Arc<CommandRegistry>,
    clock: Arc<dyn Clock>,
    env: Arc<dyn SysEnv>,
    fs: Arc<dyn FsOps>,
    warn: Arc<dyn Fn(String) + Send + Sync>,
    store: StateStore,
    model: Mutex<StateModel>,
    fanout: Arc<WalHealthFanout>,
    epochs: Arc<EpochAllocator>,
    /// L1～L8：只有 manager 持有 catalog 與重讀來源；交換使用 inner → catalog 鎖序。
    catalog: Mutex<Arc<crate::profile_catalog::ProfileCatalog>>,
    profile_source: Mutex<Option<Arc<dyn crate::profile_catalog::ProfileSource>>>,
    reload_queue: Mutex<(u64, u64)>,
    reload_cv: Condvar,
    /// BC-34：真實裝置宣告的判斷目錄。
    device_dirs: DeviceDirs,
    /// BC-34 Y12d：啟動時沿用、與真實宣告不同的 binding override（Y7）的 YAML target sid。之後某次掃描顯示 override
    /// 與宣告值是同一塊板的路徑時，照宣告值接上、清掉 override 並移出。
    legacy_overrides: Mutex<HashSet<String>>,
    /// BC-34 Y7／Y12d：`ManagerDeps::defer_override_warnings_to_first_scan` 時，待第一次 `update_devices` 依掃描結果分類
    /// 的 Y7 WARNING；`None` 表示建構時已直接發出（未延後）或已分類。葉鎖：持有期間不取其他鎖（bootstrap 在 `inner`
    /// 鎖內取用，`update_devices` 先取出再鎖 `inner`）。
    pending_override_warnings: Mutex<Option<Vec<PendingOverrideWarning>>>,
    inner: Mutex<Inner>,
    cv: Condvar,
    note_tx: Sender<ManagerNote>,
    /// 全 daemon 共用的 background capture 索引（審查 F28）。
    bg_index: Arc<crate::capture::BackgroundIndex>,
    /// 未確認關閉的 by_id 集合（Python `_draining_by_ids` 對照；manager 與各 actor 共用，見 `UnconfirmedCloses`）。
    unconfirmed_closes: Arc<UnconfirmedCloses>,
    closed: AtomicBool,
    /// state.json 持久化觀察者（P5-T19 #3／#4／#68 的 Stage 0 測試鉤子；未設定時不動作）。
    persist_observer: Mutex<Option<Arc<dyn PersistObserver>>>,
    /// 只供測試（test-fakes）：偵測 PROBE 的 Fence 以 frozen 建立（驗證 PROBE TX 經 Fence 時零 TX）。
    probe_tx_frozen: AtomicBool,
    /// P8 Task 14：在途 PROBE fence 與交接凍結旗標（見 [`HandoffProbes`]）。
    handoff_probes: Mutex<HandoffProbes>,
    /// issue 282：`begin_shutdown` 等待傳輸行收尾所耗時間，供 daemon 從 drain 預算扣除。
    shutdown_line_settle_spent: Mutex<Duration>,
    /// P7 Task 16-wire：RX 觀察者（Python `add_rx_observer`）；每個 session bridge 的 reader 建立時取快照。
    rx_observers: Mutex<Vec<Arc<dyn crate::uart_bridge::RxObserver>>>,
    /// P6（sol 補審 #2）：human line mode basename 的路徑風格（`caps.path_flavor`）。
    path_flavor: sw_pal::PalPathFlavor,
    /// alias.set／assign／unassign 的持久化與 actor 鏡像序列化鎖。
    alias_operation_lock: Mutex<()>,
    /// 只供測試（test-fakes）：偵測 PROBE 的 Fence 建立後、交給 TxWriter 提交前呼叫（重現「健康快照之後才發布
    /// WAL unhealthy」的競態；sol-backfill p5 #6）。
    /// 鉤子先複製出鎖外再呼叫：暫停中的鉤子不得卡住其他 by_id 的 PROBE（審查 P8-7e34afb-1）。
    #[cfg(feature = "test-fakes")]
    probe_pre_submit_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// 只供測試（test-fakes）：console timeout 後、handler 尚未處理暫存 PTY 的交錯點。
    #[cfg(feature = "test-fakes")]
    console_attach_timeout_before_cleanup_hook: Mutex<Option<SidTestHook>>,
    /// 只供測試（test-fakes）：PTY 已送進 ConsoleHub、actor 尚未執行 Reply 的交錯點。
    #[cfg(feature = "test-fakes")]
    console_adopt_after_handoff_hook: Mutex<Option<SidTestHook>>,
    /// 只供測試（test-fakes）：release 的 `ClaimForStop` 已在 actor 執行緒上寫入取消之後呼叫（S2-PAR-wp510r R5：佔位 W1
    /// 改由 actor 之後，「release 已取得並取消在途佔位開埠」的等價確認點）。
    #[cfg(feature = "test-fakes")]
    placeholder_release_cancel_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// 只供測試：在 actor 真正發出 Reply 前觀察回覆，避免 RPC 轉送執行緒的排程影響順序證據。
    #[cfg(feature = "test-fakes")]
    reply_observer: Mutex<Option<(String, Arc<dyn Fn(&PyDict) + Send + Sync>)>>,
    /// 只供測試（test-fakes）：設計 §0.4 H-release-wait-created——指定 session 首次帶 release 期限的 `ClaimForStop`（首次
    /// ReleaseWait 建立）執行前呼叫一次，不暫停。
    #[cfg(feature = "test-fakes")]
    release_wait_created_hook: Mutex<Option<SidTestHook>>,
    /// 只供測試（test-fakes）：設計 §0.4 H-claim-pre-exec——指定 session 下一次在 actor 執行緒上執行 `ClaimForStop` 之前呼叫
    /// 一次（可暫停）。
    #[cfg(feature = "test-fakes")]
    claim_pre_exec_hook: Mutex<Option<SidTestHook>>,
    /// 只供測試（test-fakes）：設計 §0.4 H-retire-pre-commit——指定佔位 actor 執行 `RetirePlaceholder`、取 manager 鎖之前呼叫
    /// 一次（可暫停）。
    #[cfg(feature = "test-fakes")]
    placeholder_retire_pre_commit_hook: Mutex<Option<SidTestHook>>,
    /// 佔位退休落盤已有結果、還沒重新取 manager 鎖（by_id 為鍵，一次性）。
    #[cfg(feature = "test-fakes")]
    placeholder_retire_post_persist_hook: Mutex<Option<ByIdTestHook>>,
    /// 只供測試（test-fakes）：alias.set 進入序列化操作鎖前的受控交錯點。
    #[cfg(feature = "test-fakes")]
    alias_pre_lock_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    #[cfg(feature = "test-fakes")]
    reload_alias_blocked_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 只供測試（test-fakes）：計畫 C1（Q6）——RPC 路徑送給各 actor 的 `ConsoleScan{source: Rpc}`（sid, taken_at）紀錄。
    #[cfg(feature = "test-fakes")]
    rpc_console_scans: Mutex<Vec<(String, crate::Mono)>>,
    /// 只供測試（test-fakes）：`alias.set` 已更新 actor、尚未持久化前的競態暫停點（佔位退休交錯）。
    #[cfg(feature = "test-fakes")]
    alias_pre_commit_hook: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// 只供測試（test-fakes）：`alias.set` 已持久化、操作鎖已釋放但尚未返回的暫停點。
    #[cfg(feature = "test-fakes")]
    alias_post_commit_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 只供測試（test-fakes）：`alias.set` 鎖內重驗已判定他人持有名稱時的暫停點。
    #[cfg(feature = "test-fakes")]
    alias_locked_conflict_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 只供測試（test-fakes）：`alias.unassign` actor 已更新、manager 尚未重驗前的交錯點。
    #[cfg(feature = "test-fakes")]
    alias_unassign_pre_commit_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 只供測試（test-fakes）：`open_bridge` 取 session 預開 handle 之前的一次性暫停點（重現預開 handle 交給
    /// session 後、正式 bridge 接手前的 shutdown 交錯）。
    #[cfg(feature = "test-fakes")]
    open_bridge_pre_take_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 只供測試（test-fakes）：`open_bridge` 已取走 session 預開 handle（交接列 `taken`）、開埠尚未返回時的一次性暫停點
    /// （重現 bind 等待已取走的交接列逾時、之後開埠才成功的交錯；wp510 第十次整包審查 High P8-14fe592-1）。
    #[cfg(feature = "test-fakes")]
    open_bridge_post_take_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 只供測試（test-fakes）：指定 by_id 的下一次 `finish_attach_op` 取得 manager 鎖之前的一次性暫停點（重現 attach
    /// worker 收尾與 `open_bridge` 的 `retain_unconfirmed_close` 交錯；wp510 P8-fdc1413-1）。
    #[cfg(feature = "test-fakes")]
    finish_attach_op_pre_lock_hook: Mutex<Option<ByIdTestHook>>,
    /// S2-PAR-wp510r R3（test-fakes）：帳本紀錄的關閉者確認關閉並結算後、通知 actor（`CustodyTerminal`）前的暫停點。
    #[cfg(feature = "test-fakes")]
    custody_close_pre_notify_hook: Mutex<Option<ByIdTestHook>>,
    /// 只供測試：實際終態通知因 control lane 滿載而遺失的 token。
    #[cfg(feature = "test-fakes")]
    custody_terminal_dropped: Mutex<HashSet<u64>>,
    /// 只供測試：IoWorker 已存入 Bridged 帳本、BridgeOpened 尚未送出的窗口。
    #[cfg(feature = "test-fakes")]
    open_job_post_commit_hook: Mutex<Option<SidTestHook>>,
    /// 只供測試：指定 actor 移除保管 token、尚未加入退休 epoch 的一次性暫停點。
    #[cfg(feature = "test-fakes")]
    retired_drain_replace_hook: Mutex<Option<SidTestHook>>,
    /// 只供測試：shutdown 已取得狀態快照、尚未讀取退休排空鏡像的暫停點。
    #[cfg(feature = "test-fakes")]
    shutdown_pre_retired_check_hook: Mutex<Option<SidTestHook>>,
    /// S2-PAR-wp510r R4（test-fakes）：W6 worker 的 `BeginExternalAttach` 已被接受、以該 token 登記帳本紀錄之前的一次性
    /// 暫停點（重現「先取消、後登記」：停止者在登記前送達，`ClaimForStop` 寫入 tombstone）。
    #[cfg(feature = "test-fakes")]
    external_attach_pre_register_hook: Mutex<Option<ByIdTestHook>>,
    /// 只供單元測試：再偵測完成、交回 actor 前的交錯點。
    #[cfg(all(test, feature = "test-fakes"))]
    reattach_pre_offer_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 只供單元測試：模擬 bind 持久化執行緒無法建立。
    #[cfg(all(test, feature = "test-fakes"))]
    reject_bind_persist_spawn: AtomicBool,
    /// 只供單元測試：bind 的等待時鐘與釋放條件變數鎖前的通知點。
    #[cfg(all(test, feature = "test-fakes"))]
    bind_wait_clock: Mutex<Option<Arc<dyn Fn() -> Instant + Send + Sync>>>,
    #[cfg(all(test, feature = "test-fakes"))]
    bind_pre_wait_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 只供測試（test-fakes）：W6 rematerialize 的 SetProfile 已由 actor 接受、manager 改名之前的一次性暫停點。
    #[cfg(feature = "test-fakes")]
    rematerialize_after_set_profile_hook: Mutex<Option<SidTestHook>>,
    /// 只供測試（test-fakes）：下一次建立 attach worker 執行緒時模擬 `Builder::spawn()` 失敗（執行緒資源耗盡）。
    #[cfg(feature = "test-fakes")]
    fail_next_attach_spawn: AtomicBool,
    /// 只供測試（test-fakes）：`session.bind` 已把改綁目標的未消費預開 handle 交給 session、送出 `DeviceOnline` 之前的
    /// 一次性暫停點（重現 actor 處理 `DeviceOnline` 前插入的 release／shutdown／bind；wp510 第七次整包審查 High）。
    #[cfg(feature = "test-fakes")]
    bind_pre_device_online_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(feature = "test-fakes")]
    bind_pre_request_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(feature = "test-fakes")]
    bind_console_wait_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 只供測試：DeviceOnline 逾時後、登記送達義務前的交錯窗口。
    #[cfg(feature = "test-fakes")]
    bind_delivery_pre_register_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 只供測試（test-fakes）：累計啟動過的 session actor 與 attach worker thread 數（`spawned_worker_count`）。
    #[cfg(feature = "test-fakes")]
    spawned_workers: std::sync::atomic::AtomicUsize,
    /// 只供測試（test-fakes）：覆寫 session 公開查詢期限，以可控期限重現 handoff 的 actor timeout。
    #[cfg(feature = "test-fakes")]
    query_timeout_override: Mutex<Option<Duration>>,
    /// 只供測試：在無就緒通道時以假時鐘推進清單等待。
    #[cfg(feature = "test-fakes")]
    list_wait_hook: Mutex<Option<Arc<Mutex<Box<dyn FnMut(Duration) + Send>>>>>,
    /// 只供測試：第一個登記快照之後的單次交握。
    #[cfg(feature = "test-fakes")]
    list_snapshot_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 只供測試：`session.clear` 取得第一份快照之後、查 RELEASED 保護之前的單次交握。
    #[cfg(feature = "test-fakes")]
    clear_snapshot_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 只供測試（test-fakes）：覆寫傳檔 RPC 等待期限，驗證 actor timeout 後仍由操作持有 admission。
    #[cfg(feature = "test-fakes")]
    file_transfer_timeout_override: Mutex<Option<Duration>>,
    /// 只供測試（test-fakes）：指定 session 的 executor 執行下一個效果時的一次性注入 unwind 鉤子（重現 actor 在
    /// catch_unwind 之外崩潰）；只對 sid 相符的 session 生效。
    #[cfg(feature = "test-fakes")]
    executor_unwind_hook: Mutex<Option<SidTestHook>>,
    /// 只供測試（test-fakes）：回收者處理第一筆命令前的一次性暫停點。
    #[cfg(feature = "test-fakes")]
    reaper_cmd_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// 只供測試（test-fakes）：H-actor-panic-after-claim（設計 §0.4）——指定 session 的 `AdoptBridge` 已自帳本取出
    /// IoWorker、放入 workers 之前呼叫一次（重現 DR-1 f5 的 unwind）；只對 sid 相符的 session 生效。
    #[cfg(feature = "test-fakes")]
    adopt_after_claim_hook: Mutex<Option<SidTestHook>>,
    /// 載入的 state.json 含孤立 surrogate（`LoadedState::lone_surrogates`；啟動存檔前檢查）。
    lone_surrogates: bool,
    /// 啟動存檔重現的 Python 未捕捉例外末行（`_save_state` 的 `UnicodeEncodeError`）；daemon 據此 exit 1。
    startup_error: Mutex<Option<String>>,
    /// S2-PAR-wp510r R1：回收者命令通道（無界；`ExitReclaim`／`Reclaim` 守衛與開埠工作只送命令、不取 manager 鎖）。
    reaper_cmd_tx: Sender<crate::custody::ReaperCmd>,
    /// 無法建立關閉工作者時仍保留所有權；未知失敗永久阻擋到重啟，不在共用執行緒退回同步 close。
    failed_closes: Mutex<Vec<HandleParts>>,
}

/// PROBE 的 writer 交給 TxWriter thread 期間留在 `HandleParts` 的占位（任何提交一律 NotSubmitted）。
struct DetachedWriter;

impl SerialWriter for DetachedWriter {
    fn write_gated(
        &mut self,
        _data: &[u8],
        _cancel: &CancelToken,
        _gate: &dyn SubmitGate,
    ) -> TxResult {
        TxResult {
            outcome: TxOutcome::NotSubmitted,
            error: None,
        }
    }
}

/// state.json 持久化觀察者（P5-T19，parity #3／#4／#68）。
///
/// 對應 Python `_save_state()` 尾端的 `_test_kill_after_save_hook(False)` 與 release 持久化專用入口
/// `_save_release_state()`（commit 前暫停點 → 落盤 → 落盤後 kill 鉤子）。是否生效（僅隔離實例）由實作者
/// （daemon 組裝點）決定，sw-core 只提供呼叫點。
pub trait PersistObserver: Send + Sync {
    /// release 持久化 commit 之前（Python `_test_release_persist_point()`）；`Err` 時不 commit、release 持久化失敗
    /// （Python 暫停點的 `os.makedirs`／寫檔例外會穿出 `_save_release_state`，審查 F85）。
    fn before_release_commit(&self) -> Result<(), PalError>;
    /// 任一 state.json commit 成功之後；`release` 為 true 表示本次為 release 持久化
    /// （Python 先以 `False` 呼叫一次 kill 鉤子，release 持久化再以 `True` 呼叫一次）。
    fn after_commit(&self, release: bool);
}

/// 全域 session 管理者（plan 06 Task 16）。
pub struct SessionManager {
    shared: Arc<Shared>,
    watcher_tx: Sender<WatcherEvent>,
    watcher_rx: Receiver<WatcherEvent>,
    note_rx: Receiver<ManagerNote>,
    pump_lock: Arc<Mutex<()>>,
    pump_stop: Sender<()>,
    maintenance_query: Sender<Sender<Option<u64>>>,
    /// S2-PAR-wp510r：回收者與送達者背景執行緒（`shutdown` 第二階段停止並 join）。
    reaper: Mutex<Option<crate::custody::ReaperThread>>,
    deliverer: Mutex<Option<crate::custody::DelivererThread>>,
    _console: Arc<dyn ConsoleTransportFactory>,
    _caps: Capabilities,
}

#[cfg(feature = "test-fakes")]
pub type ActorSnapshotForTest = (
    Arc<RxShared>,
    crate::mailbox::DataSender,
    Arc<crate::actor::ActorLatencyProbe>,
    Option<u64>,
);

/// console／interactive_open 查無 session（Python `{"ok":False,"error_code":"SESSION_NOT_READY","selector":selector}`）。
fn console_not_ready(selector: &str) -> PyDict {
    pydict! { "ok" => false, "error_code" => "SESSION_NOT_READY", "selector" => selector.to_string() }
}

/// core 的 `SESSION_NOT_READY` 帶 session 的 COM；Python 回原樣的 RPC selector。
fn with_raw_selector(mut result: PyDict, selector: &str) -> PyDict {
    if result.get("error_code").and_then(PyValue::as_str) == Some("SESSION_NOT_READY")
        && result.get("selector").is_some()
    {
        result.insert("selector", PyValue::from(selector.to_string()));
    }
    result
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn pyint_u32(value: &PyInt, default: u32) -> u32 {
    match value {
        PyInt::Small(n) => u32::try_from(*n).unwrap_or(default),
        PyInt::Big(n) => n.parse().unwrap_or(default),
    }
}

fn pyint_u8(value: &PyInt, default: u8) -> u8 {
    match value {
        PyInt::Small(n) => u8::try_from(*n).unwrap_or(default),
        PyInt::Big(n) => n.parse().unwrap_or(default),
    }
}

fn pyint_i128(value: &PyInt) -> i128 {
    match value {
        PyInt::Small(n) => *n,
        PyInt::Big(n) => n.parse().unwrap_or(i128::MAX),
    }
}

fn serial_config(uart: &UartProfile) -> SerialConfig {
    SerialConfig::from_uart_profile(
        pyint_u32(&uart.baud, 115_200),
        pyint_u8(&uart.data_bits, 8),
        &uart.parity,
        pyint_u8(&uart.stop_bits, 1),
        &uart.flow_control,
        uart.xonxoff,
    )
}

/// 隨機位元組（process 隨機種子的 SipHash＋遞增計數；uuid4／nonce 用，不涉及平台 API）。
fn fill_random(buf: &mut [u8]) {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    for chunk in buf.chunks_mut(8) {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
        let bytes = h.finish().to_le_bytes();
        chunk.copy_from_slice(&bytes[..chunk.len()]);
    }
}

/// `uuid4().hex[:8]`（ready_probe nonce）。
fn nonce_hex8() -> String {
    let mut b = [0u8; 4];
    fill_random(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// 開埠失敗的 Python 例外類名（`ATTACH_FAILED:<class>`）。
fn open_error_class(e: &OpenError) -> &'static str {
    match e {
        OpenError::Held(_) => "DeviceHeldError",
        OpenError::AccessDenied { .. } => "PermissionError",
        OpenError::NotFound(_) => "FileNotFoundError",
        OpenError::Other(err) => err.py_exc_name(),
    }
}

fn open_failure(e: OpenError) -> OpenFailure {
    match e {
        OpenError::Held(holder) => OpenFailure::Held(holder),
        OpenError::AccessDenied { holder, .. } => OpenFailure::AccessDenied(holder),
        OpenError::NotFound(_) => OpenFailure::NotFound,
        OpenError::Other(err) => OpenFailure::Other(err),
    }
}

/// SC-11：stopping 後 RPC 路徑的重開（Python `RuntimeError("daemon stopping")`，framing 轉 `EXCEPTION`）。
fn stopping_error() -> PyErr {
    PyErr::value_error("daemon stopping")
}

fn commit_error(e: &PalError) -> PyErr {
    PyErr::value_error(e.py_message.clone())
}

/// 由 template 物化 session profile（`_session_from_template` 的 `SessionProfile(...)`）。
fn profile_from_template(
    tpl: &ProfileTemplate,
    com: &str,
    act_no: i128,
    alias: &str,
    by_id: &str,
) -> SessionProfile {
    SessionProfile {
        com: com.to_string(),
        act_no: PyInt::Small(act_no),
        alias: alias.to_string(),
        device_by_id: by_id.to_string(),
        template: tpl.clone(),
    }
}

/// Python `ProfileTemplate(profile_name=..., platform="passthrough", ready_probe="")`（其餘為 dataclass 預設值）。
fn minimal_passthrough_template(name: &str) -> ProfileTemplate {
    ProfileTemplate {
        profile_name: name.to_string(),
        platform: "passthrough".to_string(),
        prompt_regex: r"(?m)^root@prplOS:.*# ".to_string(),
        login_regex: r"(?mi)^login:\\s*$".to_string(),
        password_regex: r"(?mi)^password:\\s*$".to_string(),
        post_login_cmd: String::new(),
        ready_probe: String::new(),
        username: None,
        user_env: None,
        pass_env: None,
        env_file: None,
        console_unlock_env: None,
        console_unlock_idle_s: 5.0,
        timeout_s: 10.0,
        quiet_window_s: 2.0,
        hard_timeout_s: 60.0,
        log_dir: None,
        uart: UartProfile::default(),
        bootloader_prompts: Vec::new(),
        boot_done_regex: String::new(),
        max_console_line_chars: None,
        timeout_recovery_keys: DEFAULT_TIMEOUT_RECOVERY_KEYS.to_vec(),
    }
}

/// YAML target 的 session id（`{profile}:{COM}`）。
fn target_sid(p: &SessionProfile) -> String {
    format!("{}:{}", p.template.profile_name, p.com)
}

/// BC-34 Y12：同一次掃描中這個裝置的所有名稱——掃描來源保留的 `by_id`、去重時略過的連結（`aliases`）與實體路徑——
/// 依序去重，空字串不算。只有這些名稱彼此視為同一塊板；manager 不另外解析檔案系統。
fn device_names(info: &DeviceInfo) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();
    for name in std::iter::once(info.by_id.as_str())
        .chain(info.aliases.iter().map(String::as_str))
        .chain(std::iter::once(info.real_path.as_str()))
    {
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// 掃描項目的名稱集合，以掃描來源的鍵 `by_id` 為首。
fn scan_names<'a>(by_id: &'a str, info: &'a DeviceInfo) -> Vec<&'a str> {
    let mut names = device_names(info);
    if names.first() != Some(&by_id) {
        names.retain(|n| *n != by_id);
        names.insert(0, by_id);
    }
    names
}

/// issue 435：同一次掃描中的名稱證據。Err 表示已知多板共名；Ok(None) 表示離線或資訊不足。
/// 不做名稱集合的傳遞合併，也不額外解析檔案系統。
fn scan_identity<'a>(snapshot: &'a [(String, DeviceInfo)], name: &str) -> Result<Option<&'a str>, ()> {
    let mut real = None;
    let mut incomplete = false;
    for (key, info) in snapshot {
        if !scan_names(key, info).contains(&name) { continue; }
        if info.real_path.is_empty() {
            incomplete = true;
        } else if real.is_some_and(|r| r != info.real_path.as_str()) {
            return Err(());
        } else {
            real = Some(info.real_path.as_str());
        }
    }
    Ok(if incomplete { None } else { real })
}

fn same_scanned_device(snapshot: &[(String, DeviceInfo)], a: &str, b: &str) -> bool {
    match (scan_identity(snapshot, a), scan_identity(snapshot, b)) {
        (Ok(left), Ok(right)) => a == b || left.is_some() && left == right,
        _ => false,
    }
}

/// BC-34 Y7 的啟動 WARNING：COM、session id、宣告值、現值與還原命令。宣告不是 COM 名稱時另寫明 override 也可能是
/// 同一塊板的另一個路徑（Y12e）：`scanned` 為 `false` 時尚未掃描裝置；`true` 時初次掃描無法確認兩者是同一塊板。
fn stale_override_warning(
    com: &str,
    sid: &str,
    declared: &str,
    current: &str,
    scanned: bool,
) -> String {
    let alias_note = match (is_com_name(declared), scanned) {
        (true, _) => "",
        (false, false) => "；也可能是同一塊板的另一個路徑（啟動時尚未掃描裝置，無法判斷；裝置上線後若確認是同一塊板，會照宣告值接上並清掉 override）",
        (false, true) => "；也可能是同一塊板的另一個路徑（初次裝置掃描無法確認兩者是同一塊板，例如裝置不在線；之後的掃描若確認是同一塊板，會照宣告值接上並清掉 override）",
    };
    format!(
        "YAML target {com}（session={sid}）宣告 {declared}，state.json 的 binding override 是 {current}：可能是 0.5.2 以前別的裝置占用了這個 COM，也可能是手動 session bind，兩者無法區分，沿用 override{alias_note}；要改回 YAML 宣告，執行 serialwrap session bind --selector {com} --device-by-id {declared}"
    )
}

/// BC-34 Y7：延到初次掃描分類的啟動 WARNING（`Shared::pending_override_warnings` 的元素）。
struct PendingOverrideWarning {
    sid: String,
    com: String,
    /// YAML 原始宣告值。
    declared: String,
    /// state.json 沿用的 binding override。
    current: String,
}

/// BC-34 Y9 的 released 列搬移結果（`Shared::migrate_released_rows`）。
#[derive(Default)]
struct ReleasedMigration {
    /// 目標 YAML target sid → 搬來的 released 列（目標已有自己的列時不在此）。
    adopted: HashMap<String, ReleasedRow>,
    /// 已搬移或丟棄的舊 sid；第二段迴圈不再由它們建立 session。
    retired: HashSet<String>,
    /// 因 target 的原始 override 指到別的裝置而不搬移：目標 YAML target sid → 舊 sid（Y9 的「原始 bindings」）。
    blocked: HashMap<String, String>,
}

/// `AliasRegistry.set_for_session` 產生的自動 alias 列。
fn alias_row(sid: &str, alias: &str, now_iso: &str) -> PyDict {
    let mut reg = AliasRegistry::default();
    reg.set_automatic_for_session(sid, alias, now_iso);
    reg.dump().shift_remove(alias).unwrap_or_default()
}

fn yaml_alias_row(sid: &str, alias: &str, now_iso: &str) -> PyDict {
    let mut reg = AliasRegistry::default();
    reg.set_for_yaml_session(sid, alias, now_iso);
    reg.dump().shift_remove(alias).unwrap_or_default()
}

fn changed_alias_rows(
    before: &AliasRegistry,
    after: &AliasRegistry,
) -> Vec<(String, PyDict)> {
    let previous = before.dump();
    after
        .dump()
        .into_iter()
        .filter_map(|(alias, row)| {
            (previous.get(&alias) != Some(&row)).then_some((alias, row))
        })
        .collect()
}

fn selector_name_taken(inner: &Inner, alias: &str, except_sid: Option<&str>) -> bool {
    inner
        .sessions
        .values()
        .any(|entry| {
            Some(entry.sid.as_str()) != except_sid
                && (entry.sid == alias || entry.profile.com == alias)
        })
}

fn alias_taken(inner: &Inner, alias: &str, except_sid: Option<&str>) -> bool {
    selector_name_taken(inner, alias, except_sid)
        || inner
            .sessions
            .values()
            .any(|entry| Some(entry.sid.as_str()) != except_sid && entry.profile.alias == alias)
}

fn alias_claimed_by_other(
    inner: &Inner,
    registry: &AliasRegistry,
    alias: &str,
    sid: &str,
    source: &str,
    by_id: &str,
) -> bool {
    let requesting_yaml_target = source == "yaml-target";
    let selector_conflict = selector_name_taken(inner, alias, Some(sid));
    let live_alias_conflict = inner.sessions.values().any(|entry| {
        entry.sid != sid
            && entry.profile.alias == alias
            && (requesting_yaml_target || entry.profile_source != "yaml-target")
    });
    let yaml_alias_owner = inner.sessions.values().any(|entry| {
        entry.sid != sid
            && entry.profile_source == "yaml-target"
            && entry.configured_yaml_alias.as_deref() == Some(alias)
            && registry.has_active_session_claim(alias, &entry.sid)
    });
    selector_conflict
        || live_alias_conflict
        || (registry.conflicts_with_claim(alias, sid, by_id)
            && (!yaml_alias_owner || requesting_yaml_target))
}

fn alias_conflict_response() -> PyDict {
    pydict! {
        "ok" => false,
        "error_code" => "INVALID_ARGS"
    }
}

fn unique_automatic_alias(
    inner: &Inner,
    registry: &AliasRegistry,
    template: &str,
    act_no: i128,
    except_sid: Option<&str>,
) -> String {
    unique_automatic_alias_excluding(inner, registry, template, act_no, except_sid, None)
}

fn unique_automatic_alias_excluding(
    inner: &Inner,
    registry: &AliasRegistry,
    template: &str,
    act_no: i128,
    except_sid: Option<&str>,
    excluded_alias: Option<&str>,
) -> String {
    let mut n = act_no;
    loop {
        let alias = format!("{template}+{n}");
        let registry_owner_is_current_automatic = except_sid.is_some_and(|sid| {
            registry.row(&alias).is_some_and(|row| {
                row.get("session_id").and_then(PyValue::as_str) == Some(sid)
                    && is_automatic_session_alias(&alias, row)
            })
        });
        if excluded_alias != Some(alias.as_str())
            && !alias_taken(inner, &alias, except_sid)
            && (registry.row(&alias).is_none() || registry_owner_is_current_automatic)
        {
            return alias;
        }
        n += 1;
    }
}

struct AliasSetInput<'a> {
    sid: &'a str,
    by_id: &'a str,
    source: &'a str,
    profile: &'a SessionProfile,
    requested_alias: &'a str,
    now_iso: &'a str,
}

fn alias_set_plan(
    inner: &Inner,
    mut registry: AliasRegistry,
    input: AliasSetInput<'_>,
) -> (String, Vec<(String, PyDict)>) {
    let AliasSetInput {
        sid,
        by_id,
        source,
        profile,
        requested_alias,
        now_iso,
    } = input;
    let original_registry = registry.clone();
    if source == "yaml-target" {
        return (
            requested_alias.to_string(),
            vec![(
                requested_alias.to_string(),
                alias_row(sid, requested_alias, now_iso),
            )],
        );
    }

    let selector_conflict = selector_name_taken(inner, requested_alias, Some(sid));
    let same_by_id_assignment = registry.is_by_id_assignment(requested_alias)
        && registry
            .row(requested_alias)
            .is_some_and(|row| is_by_id_row(row, by_id));
    if selector_conflict {
        if registry.row(requested_alias).is_some() {
            registry.record_conflicting_session(requested_alias, sid, by_id);
        }
    } else if same_by_id_assignment {
        // by-id 為最高優先序；同名 alias.set 不得改寫或降級這筆設定。
    } else if registry.conflicts_with_claim(requested_alias, sid, by_id) {
        registry.record_conflicting_session(requested_alias, sid, by_id);
    } else {
        registry.set_custom_for_session(sid, requested_alias, Some(by_id), now_iso);
    }

    let automatic = format!(
        "{}+{}",
        profile.template.profile_name,
        pyint_i128(&profile.act_no)
    );
    let mut active_alias = registry.resolve_for_session(sid, by_id, &automatic).alias;
    if alias_taken(inner, &active_alias, Some(sid)) {
        if active_alias == requested_alias && registry.row(requested_alias).is_some() {
            registry.record_conflicting_session(requested_alias, sid, by_id);
        }
        active_alias = unique_automatic_alias(
            inner,
            &registry,
            &profile.template.profile_name,
            pyint_i128(&profile.act_no),
            Some(sid),
        );
        registry.set_automatic_for_session(sid, &active_alias, now_iso);
    }
    (active_alias, changed_alias_rows(&original_registry, &registry))
}

/// `{"ok":false,"error_code":"FLASHING_BUSY","selector":<com>,"session":…}`（Python clear／bind 的鍵序）。
fn flashing_busy(public: PyDict) -> PyDict {
    let com = public.get("com").cloned().unwrap_or(PyValue::Null);
    pydict! {
        "ok" => false,
        "error_code" => "FLASHING_BUSY",
        "selector" => com,
        "session" => public
    }
}

fn session_of(d: &PyDict) -> Option<PyDict> {
    match d.get("session") {
        Some(PyValue::Dict(s)) => Some(s.clone()),
        _ => None,
    }
}

fn str_of(d: &PyDict, key: &str) -> Option<String> {
    d.get(key).and_then(|v| v.as_str()).map(str::to_string)
}

fn is_ok(d: &PyDict) -> bool {
    d.get("ok") == Some(&PyValue::Bool(true))
}

impl Shared {
    fn list_query_timeout(&self) -> Duration {
        #[cfg(feature = "test-fakes")]
        if let Some(timeout) = *lock(&self.query_timeout_override) { return timeout; }
        LIST_QUERY_TIMEOUT
    }

    fn query_timeout(&self) -> Duration {
        #[cfg(feature = "test-fakes")]
        if let Some(timeout) = *lock(&self.query_timeout_override) {
            return timeout;
        }
        QUERY_TIMEOUT
    }

    fn file_transfer_reply_timeout(&self) -> Duration {
        #[cfg(feature = "test-fakes")]
        if let Some(timeout) = *lock(&self.file_transfer_timeout_override) {
            return timeout;
        }
        FILE_TRANSFER_REPLY_TIMEOUT
    }

    fn now_iso(&self) -> String {
        iso_utc_now(self.clock.wall_unix_us())
    }

    fn warn(&self, msg: String) {
        (self.warn)(msg);
    }

    /// 關閉 Python 已先自表中取出的未消費預開 handle（release `:3108-3111`、bind `:3680-3681`／`:3776-3778`、裝置改指
    /// `:4045-4063`），回傳是否確認關閉；`closed:false` 時依 D1(iii) 登記永久阻擋。
    ///
    /// S2-PAR-wp510r 第 15 項（設計 §3.1.4 release、C4）：等待這筆紀錄的 release（actor 以 `ClaimByIdForRelease` 登記為
    /// watcher）在結算後以 `CustodyTerminal` 通知（鎖外 `try_send`，送不進去時由 actor 的 `CustodyPoll` 自帳本終態補收）；
    /// 首次期限、DRAIN_STALLED 回覆與遲到的 release 完成都由 actor 自己的停止待決承擔，manager 不保存等待狀態。
    fn close_session_preopened(&self, by_id: &str, pre: Preopened) -> bool {
        let token = pre.custody.or_else(|| {
            lock(&self.inner)
                .custody
                .get_custody(by_id)
                .map(|rec| rec.token)
        });
        let receipt = pre.parts.close();
        let closed = receipt.closed;
        if let Some(token) = token {
            self.finish_custody_close(by_id, token, receipt, None);
        } else if !closed {
            self.warn(preopened_close_warning(by_id, &close_error_text(&receipt)));
            self.retain_unconfirmed_close(by_id);
        }
        closed
    }

    /// 取出 by_id 上帳本紀錄 `token`（`None`＝不論 token）的 watcher（等待其終態的 release actor），轉成各 actor 的
    /// control sender。紀錄的 watcher 清單同時清空（終態只通知一次；之後的查詢走 `PollCustody`）。
    fn take_custody_watchers_locked(
        inner: &mut Inner,
        by_id: &str,
        token: Option<u64>,
    ) -> Vec<ControlSender> {
        let sids = match inner.custody.custody.get_mut(by_id) {
            Some(rec) if token.is_none_or(|token| rec.token == token) => {
                std::mem::take(&mut rec.watchers)
            }
            _ => Vec::new(),
        };
        sids.iter()
            .filter_map(|sid| {
                inner
                    .sessions
                    .get(sid)
                    .map(|entry| entry.actor.control.clone())
            })
            .collect()
    }

    /// 以 `CustodyTerminal` 通知等待者（鎖外、`try_send`；Full 或 actor 已結束時略過，終態已留在帳本，actor 的
    /// `CustodyPoll` 補收，設計 C4）。
    fn notify_custody_watchers(
        watchers: &[ControlSender],
        token: u64,
        closed: bool,
        error: Option<String>,
    ) {
        for tx in watchers {
            let _ = tx.try_send(ControlEvent::CustodyTerminal {
                token,
                closed,
                error: error.clone(),
            });
        }
    }

    /// S2-PAR-wp510r R3（設計 §3.1.4 W2、C7）：出生即接管的帳本登記。PROBE 用過的 handle 存為新 session 擁有的紀錄
    /// （`Held{Session{actor}}`，parts 在帳本）；handle 自帳本認領而來（`Preopened::custody`）者沿用同一 token，否則
    /// 登記新 token（C1 閘門）。回傳 token；by_id 已有其他紀錄或關閉未確認時交還 handle 由呼叫端關閉。與移出在途作業、
    /// 建立 session 在同一臨界區（Python `_attach_by_id_dynamic` 改寫作業 `session_id` 後仍留在 `_active_attach_ops`，
    /// `origin/main:sw_core/session_manager.py:5644-5647`）。
    fn place_session_custody_locked(
        inner: &mut Inner,
        by_id: &str,
        actor: crate::custody::ActorId,
        pre: Preopened,
    ) -> Result<u64, Preopened> {
        let owner = crate::custody::CustodyOwner::Session { actor };
        if let Some(token) = pre.custody {
            if let Some(rec) = inner
                .custody
                .custody
                .get_mut(by_id)
                .filter(|rec| rec.token == token)
            {
                // `Taken`：handle 自帳本認領而來（佔位開埠成功、parked 續行）；`Opening`：同一作業登記的紀錄尚無 handle
                // （佔位開埠 OSError 後由 dynamic worker 自行開埠，Python `_spawn_attach(dynamic_only=True)`）。
                if matches!(
                    rec.phase,
                    crate::custody::CustodyPhase::Taken { .. }
                        | crate::custody::CustodyPhase::Opening { .. }
                ) && rec.cancel.is_none()
                {
                    rec.phase = crate::custody::CustodyPhase::Held {
                        parts: Some(pre.parts),
                    };
                    rec.owner = owner;
                    rec.real_path = pre.real_path;
                    rec.cancel = None;
                    return Ok(token);
                }
            }
            return Err(pre);
        }
        match inner.custody.register(
            by_id,
            &pre.real_path,
            owner,
            crate::custody::CustodyTaker::OpenJob { actor },
        ) {
            Ok(token) => {
                if let Some(rec) = inner.custody.custody.get_mut(by_id) {
                    rec.phase = crate::custody::CustodyPhase::Held {
                        parts: Some(pre.parts),
                    };
                }
                Ok(token)
            }
            Err(_) => Err(pre),
        }
    }

    /// DETACHED-rebind 帶著的預開 handle 先存入帳本（`Held{Worker}`），再經外部 attach 協定（`BeginExternalAttach` 接受後
    /// 改 owner 並送 `CustodyOffer`，S2-PAR-wp510r R4）交給既有 session。回傳 token；by_id 已有其他紀錄時交還 handle。
    fn place_worker_custody_locked(
        inner: &mut Inner,
        by_id: &str,
        op: &AttachOp,
        pre: Preopened,
    ) -> Result<u64, Preopened> {
        let owner = crate::custody::CustodyOwner::Worker(format!("attach-{}", op.token));
        if let Some(token) = pre.custody {
            if let Some(rec) = inner
                .custody
                .custody
                .get_mut(by_id)
                .filter(|rec| rec.token == token)
            {
                rec.phase = crate::custody::CustodyPhase::Held {
                    parts: Some(pre.parts),
                };
                rec.owner = owner;
                rec.real_path = pre.real_path;
                rec.cancel = None;
                return Ok(token);
            }
            return Err(pre);
        }
        match inner.custody.register(
            by_id,
            &pre.real_path,
            owner.clone(),
            crate::custody::CustodyTaker::Worker(format!("attach-{}", op.token)),
        ) {
            Ok(token) => {
                if let Some(rec) = inner.custody.custody.get_mut(by_id) {
                    rec.phase = crate::custody::CustodyPhase::Held {
                        parts: Some(pre.parts),
                    };
                }
                Ok(token)
            }
            Err(_) => Err(pre),
        }
    }

    /// 把帳本紀錄 `token` 交給既有 session（設計 C7：actor 先同步接受、記下 token，紀錄才轉為該 session 所有）。只剩
    /// `session.bind` 改綁到 parked 的路徑使用（`open_now:false`，之後經 `DeviceOnline` 開埠）；W6 與 parked 續行改走
    /// `BeginExternalAttach`（S2-PAR-wp510r R4）。回傳是否接受；未接受時紀錄不動，由呼叫端收尾。
    fn offer_custody(
        &self,
        sid: &str,
        by_id: &str,
        token: u64,
        real_path: &str,
        open_now: bool,
    ) -> bool {
        self.request(
            sid,
            SessionRequest::AcceptCustody {
                token,
                by_id: by_id.to_string(),
                real_path: real_path.to_string(),
                open_now,
            },
            QUERY_TIMEOUT,
        )
        .is_ok_and(|reply| is_ok(&reply))
    }

    /// 未被 session 接受的 Held 在同一鎖內轉 Closing 並把關閉責任交給 Reaper；獨立 closer 依真實回條結算。
    /// attach 作業仍須等同 token 終態，不能因交出 handle 就完成 release watch（P8-849e605-1）。
    fn close_unoffered_custody(self: &Arc<Self>, by_id: &str, token: u64) {
        let parts = {
            let mut inner = lock(&self.inner);
            let rec = inner
                .custody
                .custody
                .get_mut(by_id)
                .filter(|rec| rec.token == token);
            match rec {
                Some(rec) => match std::mem::replace(
                    &mut rec.phase,
                    crate::custody::CustodyPhase::Closing {
                        job: "unoffered".into(),
                    },
                ) {
                    crate::custody::CustodyPhase::Held { parts } => {
                        rec.owner = crate::custody::CustodyOwner::Reaper;
                        parts
                    }
                    other => {
                        rec.phase = other;
                        None
                    }
                },
                None => None,
            }
        };
        if let Some(parts) = parts {
            self.spawn_custody_closer(by_id.to_string(), token, parts, None);
        }
    }

    /// 帳本紀錄的關閉終態：closed:true 結算移除（C3），closed:false 告警並依 D1(iii) 轉 CloseFailed、登記未確認關閉，
    /// 並以 close_failed 作業留在在途表（shutdown 列 stalled、之後的 release 沿用紀錄上的首次期限回 DRAIN_STALLED，
    /// Python `_finish_attach_op` 關閉失敗保留作業，`origin/main:sw_core/session_manager.py:4322-4332`）。`notify` 為
    /// 擁有該紀錄的 actor control sender：送 `CustodyTerminal`（鎖外、阻塞送；actor 已結束則略過）。
    fn finish_custody_close(
        &self,
        by_id: &str,
        token: u64,
        receipt: CloseReceipt,
        notify: Option<ControlSender>,
    ) {
        let terminal = crate::custody::Terminal {
            handle: if receipt.closed {
                crate::custody::TerminalHandle::Closed
            } else {
                crate::custody::TerminalHandle::Failed {
                    error: close_error_text(&receipt),
                }
            },
            evidence: crate::custody::TerminalEvidence::Complete,
        };
        let error = (!receipt.closed).then(|| close_error_text(&receipt));
        let (watchers, release_deadline) = {
            let mut inner = lock(&self.inner);
            if inner.custody.terminals.contains_key(&token) {
                return;
            }
            let deadline = inner
                .custody
                .get_custody(by_id)
                .filter(|rec| rec.token == token)
                .and_then(|rec| rec.release_deadline);
            let watchers = Self::take_custody_watchers_locked(&mut inner, by_id, Some(token));
            inner.custody.settle_close(token, terminal.clone());
            (watchers, deadline)
        };
        if error.is_some() {
            self.retain_unconfirmed_close(by_id);
            if let Some(deadline) = release_deadline {
                if let Some(op) = lock(&self.inner).inflight.get(by_id) {
                    lock(&op.release_deadline).get_or_insert(deadline);
                }
            }
        }
        self.report_custody_terminal(by_id, token, &terminal);
        self.cv.notify_all();
        Self::notify_custody_watchers(&watchers, token, receipt.closed, error.clone());
        #[cfg(feature = "test-fakes")]
        {
            let hook = {
                let mut slot = lock(&self.custody_close_pre_notify_hook);
                match slot.as_ref() {
                    Some((key, _)) if key == by_id => slot.take().map(|(_, hook)| hook),
                    _ => None,
                }
            };
            if let Some(hook) = hook {
                hook();
            }
        }
        let owner = notify.or_else(|| {
            let inner = lock(&self.inner);
            inner
                .session_by_id(by_id)
                .map(|entry| entry.actor.control.clone())
        });
        if let Some(control) = owner {
            let sent = control.try_send(ControlEvent::CustodyTerminal {
                token,
                closed: receipt.closed,
                error,
            });
            #[cfg(feature = "test-fakes")]
            if matches!(sent, Err(crossbeam_channel::TrySendError::Full(_))) {
                lock(&self.custody_terminal_dropped).insert(token);
            }
            #[cfg(not(feature = "test-fakes"))]
            let _ = sent;
        }
    }

    /// 只有新接受的配對終態呼叫一次；handle 失敗與證據缺口分開回報。
    fn report_custody_terminal(
        &self,
        by_id: &str,
        token: u64,
        terminal: &crate::custody::Terminal,
    ) {
        if let crate::custody::TerminalHandle::Failed { error } = &terminal.handle {
            self.warn(preopened_close_warning(by_id, error));
        }
        if let crate::custody::TerminalEvidence::Incomplete { gaps, wal_error } = &terminal.evidence
        {
            let mut details = gaps.clone();
            if let Some(error) = wal_error {
                details.push(format!("wal_error: {error}"));
            }
            self.warn(format!(
                "worker 排空證據不完整（by_id={by_id} token={token}）：{}",
                details.join(", ")
            ));
        }
    }

    /// 停止（`Effect::ClaimForStop`；manager 的 shutdown、拔除）在鎖內處理 session 擁有的帳本紀錄（設計 C5、C6）：
    /// `Held` 轉 Closing 並交出 parts；`Taken{OpenJob}` 而 handle 仍在 session 的 `io.preopened`（C1′ 認領後、開埠工作
    /// 取走前）者取出 handle 一併轉 Closing；開埠工作持有中者寫入取消；`Closing`／`CloseFailed`／`Bridged` 照現況回報。
    /// `release_deadline` 寫入紀錄（首次 release 的絕對期限，之後的 release 沿用）。
    fn claim_custody_for_stop_locked(
        inner: &mut Inner,
        io: Option<&Arc<SessionIo>>,
        token: u64,
        cancel: crate::custody::CustodyCancel,
        release_deadline: Option<Instant>,
    ) -> (
        crate::mailbox::CustodyClaimOutcome,
        Option<(String, HandleParts)>,
    ) {
        use crate::mailbox::CustodyClaimOutcome;
        // 停止者接手後本次 attach 只能取消，不會再提交 bridge。
        if let Some(io) = io { io.pending_detection.store(false, Ordering::SeqCst); }
        let Some((by_id, rec)) = inner
            .custody
            .custody
            .iter_mut()
            .find(|(_, rec)| rec.token == token)
            .map(|(by_id, rec)| (by_id.clone(), rec))
        else {
            // 先取消、後登記（設計 §3.1.4 W6 第 2 步）：已接受 `BeginExternalAttach` 的 W6 worker 尚未登記，寫入 tombstone，
            // worker 之後的 `register_with_token` 即中止、不開埠。已結算移除的 token 本就在 tombstones 內（重複寫入無害）。
            inner.custody.tombstones.insert(token);
            return (CustodyClaimOutcome::Gone, None);
        };
        if let Some(deadline) = release_deadline {
            rec.release_deadline.get_or_insert(deadline);
        }
        if rec.phase.is_in_flight() {
            // 紀錄上的 PROBE fence 由 cancel 凍結（設計 §3.1.8 WP3-1、§3.1.9 零 TX）：持有該紀錄的 attach 作業（W6 再解析）
            // 一併取消，進行中的 PROBE 寫入撤銷、已越過檢查點的提交於 fence 重驗即拒絕（Python release／bind／改指對作業
            // `probe_bridge.begin_drain`，`origin/main:sw_core/session_manager.py:3125-3131`、`:3686-3691`、`:4039-4043`）。
            if let Some(op) = inner
                .inflight
                .get(&by_id)
                .filter(|op| op.custody_token() == Some(token))
            {
                op.cancel();
            }
        }
        let Some(rec) = inner.custody.custody.get_mut(&by_id) else {
            return (CustodyClaimOutcome::Gone, None);
        };
        match &mut rec.phase {
            crate::custody::CustodyPhase::Held { parts } => {
                let parts = parts.take();
                rec.phase = crate::custody::CustodyPhase::Closing { job: "stop".into() };
                rec.cancel = Some(cancel);
                (
                    CustodyClaimOutcome::Closing,
                    parts.map(|parts| (by_id, parts)),
                )
            }
            crate::custody::CustodyPhase::Taken { .. } => {
                let pre = io.and_then(|io| {
                    let mut slot = lock(&io.preopened);
                    if slot.as_ref().is_some_and(|pre| pre.custody == Some(token)) {
                        slot.take()
                    } else {
                        None
                    }
                });
                rec.cancel = Some(cancel);
                match pre {
                    Some(pre) => {
                        rec.phase = crate::custody::CustodyPhase::Closing { job: "stop".into() };
                        (CustodyClaimOutcome::Closing, Some((by_id, pre.parts)))
                    }
                    None => (CustodyClaimOutcome::Cancelled, None),
                }
            }
            crate::custody::CustodyPhase::Opening { .. } => {
                rec.cancel = Some(cancel);
                (CustodyClaimOutcome::Cancelled, None)
            }
            crate::custody::CustodyPhase::Closing { .. } => (CustodyClaimOutcome::Closing, None),
            crate::custody::CustodyPhase::CloseFailed { .. } => (CustodyClaimOutcome::Failed, None),
            crate::custody::CustodyPhase::Bridged { .. } => {
                rec.cancel = Some(cancel);
                // actor 尚未接手：仍須等 BridgeOpened，再把保管等待轉為 worker 的配對排空等待。
                (CustodyClaimOutcome::Cancelled, None)
            }
            crate::custody::CustodyPhase::BridgeDraining { .. } => {
                rec.cancel = Some(cancel);
                (CustodyClaimOutcome::Closing, None)
            }
        }
    }

    /// 關閉不得退回 manager、actor 或回收者執行緒；失敗保留所有權並回報未知終態。
    fn spawn_custody_closer(
        self: &Arc<Self>,
        by_id: String,
        token: u64,
        parts: HandleParts,
        notify: Option<ControlSender>,
    ) {
        let shared = Arc::clone(self);
        let key = by_id.clone();
        let slot = Arc::new(Mutex::new(Some((parts, notify))));
        let thread_slot = Arc::clone(&slot);
        let spawn = || std::thread::Builder::new()
            .name(format!("serialwrap-custody-close-{by_id}"))
            .spawn(move || {
                // 建構者可能仍在持鎖撤銷預留：越過這個屏障後才碰 UART。
                drop(lock(&shared.inner));
                let work = lock(&thread_slot).take();
                if let Some((parts, notify)) = work {
                    shared.finish_custody_close(&key, token, parts.close(), notify);
                }
            });
        #[cfg(all(test, feature = "test-fakes"))]
        let spawned = if self.reject_custody_closer.swap(false, Ordering::SeqCst) {
            Err(std::io::Error::other("測試拒絕建立關閉工作者"))
        } else {
            spawn()
        };
        #[cfg(not(all(test, feature = "test-fakes")))]
        let spawned = spawn();
        if let Err(error) = spawned {
            let work = lock(&slot).take();
            if let Some((parts, notify)) = work {
                lock(&self.failed_closes).push(parts);
                self.finish_custody_close(
                    &by_id,
                    token,
                    CloseReceipt {
                        closed: false,
                        excl_cleared: false,
                        error: Some(PalError::plain(
                            PalErrorKind::Io,
                            format!("關閉工作者建立失敗，handle 未知終態：{error}"),
                        )),
                    },
                    notify,
                );
            }
        }
    }

    /// 呼叫者可持 manager 鎖；只移交已認領工作的所有權，不在這裡執行 I/O 或結算。
    fn enqueue_custody_job(self: &Arc<Self>, job: crate::custody::ActorExitedJob) {
        if let Err(crossbeam_channel::SendError(crate::custody::ReaperCmd::RunJob { job })) = self
            .reaper_cmd_tx
            .send(crate::custody::ReaperCmd::RunJob { job: Box::new(job) })
        {
            let shared = self.clone();
            std::thread::spawn(move || {
                drop(lock(&shared.inner));
                shared.dispatch_custody_job(*job, &crate::mailbox::control_channel_unbounded().0);
            });
        }
    }

    fn dispatch_custody_job(
        self: &Arc<Self>,
        job: crate::custody::ActorExitedJob,
        event_tx: &ControlSender,
    ) -> usize {
        match job {
            crate::custody::ActorExitedJob::CloseHeld {
                token,
                by_id,
                parts,
            } => {
                if let Some(parts) = parts {
                    self.spawn_custody_closer(by_id, token, parts, None);
                } else {
                    self.finish_custody_close(
                        &by_id,
                        token,
                        CloseReceipt {
                            closed: true,
                            excl_cleared: true,
                            error: None,
                        },
                        None,
                    );
                }
                0
            }
            crate::custody::ActorExitedJob::DrainBridge {
                worker, stop_id, ..
            } => worker.map_or(0, |worker| {
                usize::from(worker.finish_async(stop_id, event_tx.clone()))
            }),
        }
    }

    /// S2-PAR-wp510r 第 15 項（設計 §3.1.4 release「`ClaimForStop{by_id, Release}`」、§3.1.6；擁有者 2026-11-11「wp510r
    /// release 等待改為 actor 主導」）：release 的 actor 在自己的執行緒上、manager 鎖內處理 by_id 上（包括自身 owner）
    /// 的在途作業與帳本紀錄，回傳 actor 要等待終態的 token 與首次期限，以及要交關閉者的 handle：
    /// - 未消費的 parked（`AttachOp::parked`、`Held{Parked}`）：移出在途表，紀錄轉 Closing（owner Reaper、cancel Release）並
    ///   登記 watcher，handle 交關閉者（D4；Python 自 `_preopened_ports` 取出後關閉，`origin/main:sw_core/session_manager.py:3108-3111`）。
    /// - 關閉未確認而保留的作業、或已是 CloseFailed 的紀錄：回 Failed（D1 iii，actor 依 T-1 於首次期限回 DRAIN_STALLED）。
    /// - 其他在途作業（attach worker 持有）：寫入取消並以新 token 登記等待（Python 取消作業並等 `done`，`:3104-3107`、
    ///   `:3117-3131`；作業收尾見 `finish_worker_op`）。
    /// - 別的關閉者正在關閉（Closing、回收者排空中）：只加入 watcher（DR-2 b）。
    ///
    /// 首次期限記在被等待的對象上（紀錄與作業的 `release_deadline`，首次 release 寫入、之後的 release 沿用，`:3117-3124`）。
    /// 自身紀錄同樣回報等待；已知 token 的 `ClaimForStop` 與 by-id 認領可重複到達，依帳本冪等收尾。
    fn claim_by_id_for_release_locked(
        inner: &mut Inner,
        sid: &str,
        by_id: &str,
        candidate: Instant,
    ) -> (Vec<crate::mailbox::ReleaseClaim>, Option<Preopened>) {
        use crate::mailbox::{CustodyClaimOutcome, ReleaseClaim};
        if by_id.is_empty() {
            return (Vec::new(), None);
        }
        let barrier = inner.custody.pending_for(by_id);
        fn watch_record(
            rec: &mut crate::custody::Custody,
            sid: &str,
            candidate: Instant,
        ) -> Instant {
            if !rec.watchers.iter().any(|watcher| watcher == sid) {
                rec.watchers.push(sid.to_string());
            }
            *rec.release_deadline.get_or_insert(candidate)
        }
        if let Some(op) = inner
            .inflight
            .get(by_id)
            .filter(|op| !op.external.load(Ordering::SeqCst))
            .cloned()
        {
            if op.parked.swap(false, Ordering::SeqCst) {
                inner.inflight.remove(by_id);
                let real_path = inner.device_path(by_id).unwrap_or("").to_string();
                let claimed = inner.custody.claim_for_release(by_id, op.token);
                let owns_close = claimed.is_ok();
                let pre = claimed
                    .ok()
                    .flatten()
                    .map(|parts| Preopened::claimed(real_path, parts, op.token))
                    .or_else(|| op.take_preopened());
                let deadline = inner
                    .custody
                    .custody
                    .get_mut(by_id)
                    .filter(|rec| rec.token == op.token)
                    .map(|rec| watch_record(rec, sid, candidate));
                return match (pre, deadline) {
                    (Some(pre), Some(deadline)) => (
                        vec![ReleaseClaim {
                            token: op.token,
                            outcome: CustodyClaimOutcome::Closing,
                            deadline,
                        }],
                        Some(pre),
                    ),
                    // 沒有帳本紀錄可等（作業自帶的 handle）：關閉後即完成，不登記等待。
                    (Some(pre), None) => (Vec::new(), Some(pre)),
                    (None, Some(deadline)) if !owns_close => (
                        vec![ReleaseClaim {
                            token: op.token,
                            outcome: CustodyClaimOutcome::Closing,
                            deadline,
                        }],
                        None,
                    ),
                    (None, Some(_)) => {
                        // 成功認領明確的空 Held（記憶體替身）；其他 phase 不能由拿不到 parts 推定 NoHandle。
                        inner.custody.settle_close(
                            op.token,
                            crate::custody::Terminal {
                                handle: crate::custody::TerminalHandle::NoHandle,
                                evidence: crate::custody::TerminalEvidence::Complete,
                            },
                        );
                        (Vec::new(), None)
                    }
                    (None, None) => (Vec::new(), None),
                };
            }
            if op.close_failed.load(Ordering::SeqCst) {
                let record = inner
                    .custody
                    .custody
                    .get_mut(by_id)
                    .map(|rec| (rec.token, rec.release_deadline));
                let deadline = *lock(&op.release_deadline).get_or_insert(
                    record
                        .and_then(|(_, deadline)| deadline)
                        .unwrap_or(candidate),
                );
                let token = match record {
                    Some((token, _)) => {
                        if let Some(rec) = inner.custody.custody.get_mut(by_id) {
                            rec.release_deadline.get_or_insert(deadline);
                        }
                        token
                    }
                    None => inner.custody.alloc_token(),
                };
                return (
                    vec![ReleaseClaim {
                        token,
                        outcome: CustodyClaimOutcome::Failed,
                        deadline,
                    }],
                    None,
                );
            }
            op.cancel();
            let deadline = *lock(&op.release_deadline).get_or_insert(candidate);
            let token = {
                let mut slot = lock(&op.release_watch);
                let watch = slot.get_or_insert_with(|| ReleaseWatch {
                    token: inner.custody.alloc_token(),
                    sids: Vec::new(),
                });
                if !watch.sids.iter().any(|watcher| watcher == sid) {
                    watch.sids.push(sid.to_string());
                }
                watch.token
            };
            if let Some(custody_token) = op.custody_token() {
                if let Some(rec) = inner
                    .custody
                    .custody
                    .get_mut(by_id)
                    .filter(|rec| rec.token == custody_token)
                {
                    if rec.phase.is_in_flight() {
                        rec.cancel
                            .get_or_insert(crate::custody::CustodyCancel::Release);
                    }
                    rec.release_deadline.get_or_insert(deadline);
                }
            }
            return (
                vec![ReleaseClaim {
                    token,
                    outcome: CustodyClaimOutcome::Cancelled,
                    deadline,
                }],
                None,
            );
        }
        enum Kind {
            Parked,
            Closing,
            Failed,
            Other,
        }
        let actor_id = inner.actor_id(sid);
        let own_record = actor_id.is_some_and(|actor| {
            inner
                .custody
                .get_custody(by_id)
                .is_some_and(|rec| rec.owner == crate::custody::CustodyOwner::Session { actor })
        });
        let Some((token, real_path, kind)) = inner.custody.custody.get(by_id).map(|rec| {
            let own = actor_id
                .is_some_and(|actor| rec.owner == crate::custody::CustodyOwner::Session { actor });
            let kind = match &rec.phase {
                crate::custody::CustodyPhase::Held { .. } if own => Kind::Parked,
                crate::custody::CustodyPhase::Held { .. }
                    if rec.owner == crate::custody::CustodyOwner::Parked =>
                {
                    Kind::Parked
                }
                crate::custody::CustodyPhase::Closing { .. }
                | crate::custody::CustodyPhase::BridgeDraining { .. } => Kind::Closing,
                crate::custody::CustodyPhase::CloseFailed { .. } => Kind::Failed,
                _ if barrier.is_some() => Kind::Closing,
                _ => Kind::Other,
            };
            (rec.token, rec.real_path.clone(), kind)
        }) else {
            return (Vec::new(), None);
        };
        let claim = |outcome, deadline| {
            vec![ReleaseClaim {
                token,
                outcome,
                deadline,
            }]
        };
        match kind {
            Kind::Parked => {
                let parts = inner.custody.claim_for_release(by_id, token).ok().flatten();
                let deadline = inner
                    .custody
                    .custody
                    .get_mut(by_id)
                    .map(|rec| {
                        if own_record {
                            *rec.release_deadline.get_or_insert(candidate)
                        } else {
                            watch_record(rec, sid, candidate)
                        }
                    })
                    .unwrap_or(candidate);
                match parts {
                    Some(parts) => (
                        claim(CustodyClaimOutcome::Closing, deadline),
                        Some(Preopened::claimed(real_path, parts, token)),
                    ),
                    None => {
                        inner.custody.settle_close(
                            token,
                            crate::custody::Terminal {
                                handle: crate::custody::TerminalHandle::NoHandle,
                                evidence: crate::custody::TerminalEvidence::Complete,
                            },
                        );
                        (Vec::new(), None)
                    }
                }
            }
            Kind::Closing => {
                // 自身在途同樣要取消並等待；owner 相同並不代表 actor 已記得該 token。
                let own_io = actor_id.and_then(|actor| {
                    inner
                        .sessions
                        .get(sid)
                        .filter(|entry| entry.actor_id == actor)
                        .map(|entry| entry.io.clone())
                });
                let own = actor_id.is_some_and(|actor| {
                    inner.custody.get_custody(by_id).is_some_and(|rec| {
                        rec.owner == crate::custody::CustodyOwner::Session { actor }
                    })
                });
                let (outcome, parts) = if own {
                    Shared::claim_custody_for_stop_locked(
                        inner,
                        own_io.as_ref(),
                        token,
                        crate::custody::CustodyCancel::Release,
                        Some(candidate),
                    )
                } else {
                    (CustodyClaimOutcome::Closing, None)
                };
                let deadline = inner
                    .custody
                    .custody
                    .get_mut(by_id)
                    .map(|rec| {
                        if own_record {
                            *rec.release_deadline.get_or_insert(candidate)
                        } else {
                            watch_record(rec, sid, candidate)
                        }
                    })
                    .unwrap_or(candidate);
                (
                    claim(outcome, deadline),
                    parts.map(|(_, parts)| Preopened::claimed(real_path, parts, token)),
                )
            }
            Kind::Failed => {
                let deadline = inner
                    .custody
                    .custody
                    .get_mut(by_id)
                    .map(|rec| *rec.release_deadline.get_or_insert(candidate))
                    .unwrap_or(candidate);
                (claim(CustodyClaimOutcome::Failed, deadline), None)
            }
            Kind::Other => (Vec::new(), None),
        }
    }

    /// release 認領的 parked handle 走共用 closer；失敗也不退回 RPC／actor 執行緒同步關閉。
    fn spawn_release_claim_closer(self: &Arc<Self>, by_id: String, pre: Preopened) {
        let token = pre
            .custody
            .unwrap_or_else(|| lock(&self.inner).custody.alloc_token());
        self.spawn_custody_closer(by_id, token, pre.parts, None);
    }

    /// manager 端的停止者（shutdown、拔除）處理 by_id 上 session 擁有的帳本紀錄：可交出的 handle 同步關閉並結算，
    /// 開埠工作持有者寫入取消（由開埠工作在提交點關閉）。回傳仍待終態的 token。
    fn close_session_custody_for(
        self: &Arc<Self>,
        by_id: &str,
        cancel: crate::custody::CustodyCancel,
    ) -> Option<u64> {
        let shutdown = matches!(cancel, crate::custody::CustodyCancel::Shutdown);
        let (token, claimed) = {
            let mut inner = lock(&self.inner);
            let rec = inner.custody.get_custody(by_id)?;
            let owner = rec.owner.clone();
            let token = rec.token;
            let io = match owner {
                crate::custody::CustodyOwner::Session { actor } => inner
                    .sessions
                    .values()
                    .find(|entry| entry.actor_id == actor)
                    .map(|entry| entry.io.clone()),
                _ => None,
            };
            let (outcome, parts) =
                Self::claim_custody_for_stop_locked(&mut inner, io.as_ref(), token, cancel, None);
            match outcome {
                crate::mailbox::CustodyClaimOutcome::Failed
                | crate::mailbox::CustodyClaimOutcome::Gone => {
                    return None;
                }
                _ => (token, parts),
            }
        };
        if let Some((by_id, parts)) = claimed {
            if shutdown {
                self.spawn_custody_closer(by_id, token, parts, None);
            } else {
                // 熱插通知沿用 Python 的鎖外同步收尾順序（凍結節點依賴通知返回時已關閉）。
                self.finish_custody_close(&by_id, token, parts.close(), None);
                return None;
            }
        }
        Some(token)
    }

    /// `open_bridge` 在正式 bridge 接手前關閉 handle（預開或剛開啟者）；回傳是否確認關閉。對應 Python `_attach_by_id`
    /// 的中止路徑：預開作業已移入 `_active_attach_ops`（`:4852-4854`），`_finish_attach_op` 關閉失敗即回 False 並保留
    /// 作業（`:4322-4332`）。`closed:false` 時告警並經 `retain_unconfirmed_close` 讓該 by_id 持續參與排空判定與阻擋。
    ///
    /// `custody` 為新開或從保管帳本認領的 handle 對應 token：確認關閉即結算仍為 `Taken` 的該紀錄（C3；審查
    /// P8-6a679fb-1，不留到下一次成功開埠才被覆寫）。
    fn close_before_bridge(&self, by_id: &str, parts: HandleParts, custody: Option<u64>) -> bool {
        let receipt = parts.close();
        let closed = receipt.closed;
        if let Some(token) = custody {
            self.finish_custody_close(by_id, token, receipt, None);
        } else if !closed {
            self.warn(preopened_close_warning(by_id, &close_error_text(&receipt)));
            self.retain_unconfirmed_close(by_id);
        }
        closed
    }

    /// 未確認關閉的 handle 以 `close_failed` 作業留在 `inflight`（Python 作業留在 `_active_attach_ops`、不設 `done`）：
    /// shutdown 末段列為 `attach:<by_id>` stalled（`:1231-1239`）、release 回 DRAIN_STALLED（`:3192-3204`），
    /// 自動 attach、佔位交接與 bind 皆被同一 inflight 項目擋住。同一 by_id 已有作業時改標記該作業，令其收尾時保留。
    /// Rust 的 handle 只關閉一次，阻擋持續到 daemon 結束。
    fn retain_unconfirmed_close(&self, by_id: &str) {
        let mut inner = lock(&self.inner);
        self.unconfirmed_closes.insert(by_id);
        if let Some(rec) = inner.custody.custody.get_mut(by_id) {
            if !matches!(rec.phase, crate::custody::CustodyPhase::CloseFailed { .. }) {
                rec.phase = crate::custody::CustodyPhase::CloseFailed {
                    error: "close unconfirmed".into(),
                };
            }
        }
        match inner.inflight.get(by_id) {
            Some(op) => op.close_failed.store(true, Ordering::SeqCst),
            None => {
                let op = AttachOp::new(by_id, &self.unconfirmed_closes, false, false, None);
                op.cancel();
                op.close_failed.store(true, Ordering::SeqCst);
                inner.inflight.insert(by_id.to_string(), op);
            }
        }
        drop(inner);
        self.cv.notify_all();
    }

    fn catalog(&self) -> Arc<crate::profile_catalog::ProfileCatalog> { lock(&self.catalog).clone() }

    fn attach_catalog(&self, op: &AttachOp) -> Arc<crate::profile_catalog::ProfileCatalog> {
        lock(&op.catalog).get_or_insert_with(|| self.catalog()).clone()
    }
    fn catalog_current(&self, op: &AttachOp) -> bool {
        let valid = self.attach_catalog(op).generation == self.catalog().generation;
        if !valid { op.respawn.store(true, Ordering::SeqCst); }
        valid
    }
    fn template_by_name(&self, name: &str) -> Option<ProfileTemplate> {
        self.catalog().load.templates
            .iter()
            .find(|t| t.profile_name == name)
            .cloned()
    }

    /// `_default_passthrough_template`：優先非 command-capable 的 passthrough。
    fn default_passthrough_template(&self) -> Option<ProfileTemplate> {
        let catalog = self.catalog();
        catalog.load.templates
            .iter()
            .find(|t| t.platform == "passthrough" && !t.command_capable())
            .or_else(|| catalog.load.templates.iter().find(|t| t.platform == "passthrough"))
            .cloned()
    }

    /// state.json 同步寫入（`StateModel::apply` → `StateStore` 單一寫入者）；失敗回 `Err`。
    /// 快照於 model 鎖內建立並排入 store（last-writer-wins 依提交順序）。
    fn commit_sync(&self, f: impl FnOnce(&mut StateModel)) -> Result<(), PalError> {
        self.commit_sync_kind(f, false)
    }

    /// 同 `commit_sync`；`release` 為 true 時為 release 持久化（觀察者的暫停點與 kill 鉤子，P5-T19 #3／#4）。
    fn commit_sync_kind(
        &self,
        f: impl FnOnce(&mut StateModel),
        release: bool,
    ) -> Result<(), PalError> {
        let observer = lock(&self.persist_observer).clone();
        if release {
            if let Some(o) = &observer {
                o.before_release_commit()?;
            }
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        {
            let mut model = lock(&self.model);
            f(&mut model);
            self.store.commit(model.snapshot(), tx);
        }
        let result = rx.recv().unwrap_or_else(|_| {
            Err(PalError::plain(
                PalErrorKind::BrokenPipe,
                "state store 已停止",
            ))
        });
        if result.is_ok() {
            if let Some(o) = &observer {
                o.after_commit(false);
                if release {
                    o.after_commit(true);
                }
            }
        }
        result
    }

    /// 只改記憶體 model（下一次寫入才落盤；Python 只改 `self._aliases` 等而不 `_save_state` 的路徑）。
    fn model_apply(&self, delta: StateDelta) {
        lock(&self.model).apply(delta);
    }

    fn released_by_ids(&self) -> HashSet<String> {
        let model = lock(&self.model);
        let mut names = model.released_by_ids();
        // issue 435：磁碟列保留原始 by_id，但已改歸 YAML target 的列也保護 target 目前使用的名稱。
        // 不需要保存別名表；沿用 bootstrap 的 binding > 宣告值優先序，讓重啟後的保護相同。
        let snap = model.snapshot();
        for sid in snap.released.keys() {
            let catalog = self.catalog();
            if let Some(declared) = catalog.yaml_declared.get(sid) {
                names.insert(snap.bindings.get(sid).unwrap_or(declared).clone());
            }
        }
        names
    }

    fn model_snapshot(&self) -> LoadedState {
        lock(&self.model).snapshot()
    }

    fn actor_of(&self, sid: &str) -> Option<Arc<ActorHandle>> {
        let inner = lock(&self.inner);
        inner.sessions.get(inner.current_sid(sid)).map(|e| e.actor.clone())
    }

    fn request(&self, sid: &str, req: SessionRequest, timeout: Duration) -> Result<PyDict, PyErr> {
        match self.actor_of(sid) {
            Some(actor) => actor.request(req, timeout),
            None => Ok(pydict! {
                "ok" => false,
                "error_code" => "SESSION_NOT_FOUND",
                "selector" => sid.to_string()
            }),
        }
    }

    /// 07 D-09：RPC handler thread 取 `/proc` 持有者快照，經同一條 control sender 先於 request 送
    /// `ConsoleScan{source: Rpc}`（FIFO 保證 core 處理 request 前已更新 peer 判定）。lane 滿時略過。
    fn send_console_scan(&self, sid: &str) {
        if self.actor_of(sid).is_none() {
            return;
        }
        let scan = self.console_snapshot();
        self.send_console_scan_with(sid, &scan);
    }

    /// 計畫 C1（Q6；07 D-09「先取一次快照」）：一次 `/proc` 持有者快照，供同一個請求內的所有 session 共用。
    fn console_snapshot(&self) -> crate::human_console::ConsoleScanSnapshot {
        crate::human_console::ConsoleScanSnapshot {
            held: self.console.held_slave_paths(),
            taken_at: self.clock.mono_ns(),
        }
    }

    /// 把既有快照以 `ConsoleScan{source: Rpc}` 送給 `sid` 的 actor（同 [`Self::send_console_scan`]，但不重掃）。
    fn send_console_scan_with(&self, sid: &str, scan: &crate::human_console::ConsoleScanSnapshot) {
        let Some(actor) = self.actor_of(sid) else {
            return;
        };
        #[cfg(feature = "test-fakes")]
        lock(&self.rpc_console_scans).push((sid.to_string(), scan.taken_at));
        let _ = actor.control.try_send(ControlEvent::ConsoleScan {
            scan: scan.clone(),
            source: crate::human_console::ScanSource::Rpc,
        });
    }

    /// issue 329（BC-39 L1）：release 前的 console 持有者判定。release 走 safety lane（優先於 control lane），快照必須同樣
    /// 經 safety lane 送出才會排在 release 之前；送不出去（lane 滿）時沿用既有判定（從未掃描視為有人開著，保留）。
    fn send_console_scan_before_release(&self, sid: &str) {
        let Some(actor) = self.actor_of(sid) else {
            return;
        };
        let scan = self.console_snapshot();
        #[cfg(feature = "test-fakes")]
        lock(&self.rpc_console_scans).push((sid.to_string(), scan.taken_at));
        let _ = actor.safety.try_send(ControlEvent::ConsoleScan {
            scan,
            source: crate::human_console::ScanSource::Rpc,
        });
    }

    /// 計畫 C1（Q6）：同一份快照先送給全部 `sids`，之後才逐一查狀態。邊送邊查會讓後面的 session 收到更早取的快照，
    /// 並可能覆蓋 hub 在這段期間送進去、較新的掃描結果。沒有 session 時不掃描。
    fn send_console_scan_all(&self, sids: &[String]) {
        // 與 0.5.2 的 `send_console_scan` 相同：沒有 actor 的 session 不需要快照；全部都沒有（沒有 session、開機中）就不掃。
        if !sids.iter().any(|sid| self.actor_of(sid).is_some()) {
            return;
        }
        let scan = self.console_snapshot();
        for sid in sids {
            self.send_console_scan_with(sid, &scan);
        }
    }

    /// SC-29：開埠與清單共用同一次掃描的同板名稱證據；只採用唯一 pair。
    fn serial_console_for(&self, by_id: &str) -> Result<Option<SerialConsolePair>, &'static str> {
        let Some(map) = self.windows_serial_console.as_ref() else { return Ok(None); };
        let snapshot = lock(&self.inner).raw_devices.clone();
        let mut selected = None;
        for (name, pair) in &map.0 {
            let related = name == by_id || same_scanned_device(&snapshot, by_id, name)
                || snapshot.iter().any(|(key, info)| {
                    let names = scan_names(key, info);
                    names.contains(&by_id) && names.contains(&name.as_str())
                });
            if !related { continue; }
            if scan_identity(&snapshot, by_id).is_err() || scan_identity(&snapshot, name).is_err() {
                return Err("掃描名稱有歧義");
            }
            if name == by_id || same_scanned_device(&snapshot, by_id, name) {
                if selected.as_ref().is_some_and(|old| old != pair) {
                    return Err("同板名稱設定有歧義");
                }
                selected = Some(pair.clone());
            }
        }
        Ok(selected)
    }

    /// SC-29：清單中的設定與執行結果來自目前 hub，不混入退休 hub 的診斷。
    fn annotate_serial_console(&self, io: &SessionIo, row: &mut PyDict) {
        let by_id = lock(&io.profile).device_by_id.clone();
        if row.get("device_by_id").and_then(PyValue::as_str).is_some_and(|id| id != by_id) { return; }
        let Ok(Some(pair)) = self.serial_console_for(&by_id) else { return; };
        let status = lock(&io.hub).as_ref().and_then(|hub| lock(&hub.status.serial_console).clone())
            .filter(|status| status.port == pair.console_port);
        let serial = pydict! {
            "transport" => "com0com", "console_port" => pair.console_port.clone(),
            "peer_port" => pair.peer_port.clone(),
            "connected" => status.as_ref().is_some_and(|status| status.connected),
            "error" => status.as_ref().map(|status| status.error.clone()).unwrap_or_else(|| Some("console 尚未開啟".into()))
        };
        row.insert("serial_console", PyValue::Dict(serial.clone()));
        if let Some(PyValue::List(consoles)) = row.0.get_mut("consoles") {
            for console in consoles {
                if let PyValue::Dict(console) = console {
                    if console.get("vtty").and_then(PyValue::as_str) == Some(pair.console_port.as_str()) {
                        console.insert("transport", PyValue::from("com0com"));
                        console.insert("peer_port", PyValue::from(pair.peer_port.clone()));
                    }
                }
            }
        }
        if let Some(PyValue::Dict(session)) = row.0.get_mut("session") {
            session.insert("serial_console", PyValue::Dict(serial));
        }
    }

    /// actor 的 `session` 公開欄位（GetState）。
    fn session_public(&self, sid: &str) -> Option<PyDict> {
        self.send_console_scan(sid);
        self.session_public_scanned(sid)
    }

    /// 同 [`Self::session_public`]，但呼叫端已先送過本次請求的 `ConsoleScan`（Q6）。
    fn session_public_scanned(&self, sid: &str) -> Option<PyDict> {
        let actor = self.actor_of(sid)?;
        let r = actor
            .request(SessionRequest::GetState, self.query_timeout())
            .ok()?;
        let mut s = session_of(&r)?;
        self.annotate_public(sid, &mut s);
        Some(s)
    }

    /// 補上只有 manager 知道的公開欄位。alias 以 manager 鏡像為準（`alias.set` 只改 manager 側 profile；重啟後由
    /// YAML／template 重算）。
    fn annotate_public(&self, sid: &str, s: &mut PyDict) {
        let entry = lock(&self.inner).sessions.get(sid).map(|e| (e.profile.alias.clone(), e.io.clone()));
        if let Some((alias, io)) = entry {
            s.insert("alias", PyValue::from(alias));
            annotate_console_port(s, lock(&io.console_binding).clone());
            self.annotate_serial_console(&io, s);
        }
    }

    /// 同 [`Self::session_public_scanned`]，查詢失敗回錯誤（交接專用）。呼叫端已先送過本次請求的 `ConsoleScan`（Q6）。
    fn session_public_checked_scanned(&self, sid: &str) -> Result<PyDict, PyErr> {
        let actor = self
            .actor_of(sid)
            .ok_or_else(|| PyErr::value_error(format!("session actor unavailable: {sid}")))?;
        let r = actor.request(SessionRequest::GetState, self.query_timeout())?;
        let mut s = session_of(&r)
            .ok_or_else(|| PyErr::value_error(format!("session state unavailable: {sid}")))?;
        self.annotate_public(sid, &mut s);
        Ok(s)
    }

    fn session_state(&self, sid: &str) -> Option<String> {
        self.session_public(sid).and_then(|s| str_of(&s, "state"))
    }

    fn send_control(&self, sid: &str, ev: ControlEvent) {
        if let Some(actor) = self.actor_of(sid) {
            let _ = actor.control.send(ev);
        }
    }

    /// 建立 session（actor＋executor）並登錄到鏡像；須持 `Inner` 鎖呼叫（`inner` 即該鎖內容）。
    #[allow(clippy::too_many_arguments)]
    fn create_session_locked(
        self: &Arc<Self>,
        inner: &mut Inner,
        profile: SessionProfile,
        profile_source: &str,
        released_placeholder: bool,
        released: Option<&ReleasedRow>,
        detached_error: Option<String>,
        preopened: Option<Preopened>,
        sid_override: Option<&str>,
        detect_bootloader: Option<String>,
    ) -> Option<String> {
        let sid = sid_override
            .map(str::to_string)
            .unwrap_or_else(|| format!("{}:{}", profile.template.profile_name, profile.com));
        let fence = Fence::new();
        // P8 Task 8：重建的 session 承接該 COM 既有的 flash-critical 標記。
        let flash_critical = inner.flash_critical.contains(&profile.com);
        // P8 Task 14：交接凍結期間新建的 session（在途 attach 越過 gate 後才建立）同樣零 TX。
        let handoff_frozen = inner.handoff_frozen;
        fence.with(|f| {
            f.flash_critical = flash_critical;
            f.handoff_frozen = handoff_frozen;
        });
        self.fanout.register(fence.clone());
        // 計畫 C2：target 覆寫過樣式的 template 不在 `template_patterns` 內，登記表只有弱參照。這一份要持有到
        // `SessionCore::new` 接手之後才放掉，否則同一組樣式會在下面再編一次。
        let patterns = TemplatePatterns::for_template(&profile.template);
        let actor_dispatch_gate = crate::uart_bridge::ActorDispatchGate::new_for_session_shared(
            shared_or_never(&patterns.prompt),
        );
        let rx = RxShared::new_with_actor_dispatch_gate(
            RX_WINDOW_MAX_CHARS,
            self.clock.mono_ns(),
            actor_dispatch_gate.clone(),
        );
        #[cfg(feature = "test-fakes")]
        rx.set_line_quiet_override_for_test(
            lock(&self.line_quiet_override_ns).resolve(&profile.template.uart),
        );
        let clock = self.clock.clone();
        let fs = self.fs.clone();
        let input_epoch_pub = Arc::new(AtomicU64::new(0));
        let deps = CoreDeps {
            fence: fence.clone(),
            registry: self.registry.clone(),
            wal: self.wal.clone(),
            rx: rx.clone(),
            epochs: self.epochs.clone(),
            wall_iso: Arc::new(move || iso_utc_now(clock.wall_unix_us())),
            rng: Arc::new(fill_random),
            env: self.env.clone(),
            read_env_file: Arc::new(move |p: &str| -> Option<std::io::Result<String>> {
                match fs.read(Path::new(p)) {
                    Ok(bytes) => Some(Ok(String::from_utf8_lossy(&bytes).into_owned())),
                    Err(e) if e.kind == PalErrorKind::NotFound => None,
                    Err(e) => Some(Err(std::io::Error::other(format!("{e:?}")))),
                }
            }),
            // P6（07 D-02）：human console 擷取時讀的 input_epoch（與 ConsoleHub 共用）。
            input_epoch_pub: input_epoch_pub.clone(),
            bg_index: self.bg_index.clone(),
            unconfirmed_closes: self.unconfirmed_closes.clone(),
        };
        let mut core = SessionCore::new(profile.clone(), profile_source, deps);
        drop(patterns);
        core.set_path_flavor(self.path_flavor);
        core.set_tcp_console(self.console.kind() == sw_pal::ConsoleKind::TcpTelnet);
        if core.session_id() != sid {
            core.init_session_id(sid.clone());
        }
        if let Some(row) = released {
            core.init_released_row(row.clone());
        }
        if released_placeholder {
            // S2-PAR-wp510r R5：佔位的 `device.attach` 由佔位 actor 走 W1（設計 §3.1.4 W1）。
            core.init_placeholder();
        }
        if let Some(err) = detached_error {
            core.init_detached_error(err, self.now_iso());
        }
        if let Some(matched) = detect_bootloader {
            core.init_detect_bootloader(matched);
        }
        #[cfg(feature = "test-fakes")]
        let history = {
            let history = Arc::new(Mutex::new(Vec::new()));
            let sink = history.clone();
            core.set_last_error_observer(Box::new(move |v: &str| lock(&sink).push(v.to_string())));
            let shared = Arc::downgrade(self);
            let target_sid = sid.clone();
            core.set_retired_drain_replace_hook_for_test(Box::new(move || {
                let Some(shared) = shared.upgrade() else {
                    return;
                };
                let hook = {
                    let mut slot = lock(&shared.retired_drain_replace_hook);
                    match slot.as_ref() {
                        Some((target, _)) if *target == target_sid => {
                            slot.take().map(|(_, hook)| hook)
                        }
                        _ => None,
                    }
                };
                if let Some(hook) = hook {
                    hook();
                }
            }));
            history
        };
        let actor_id = crate::custody::ActorId::allocate();
        let shared = Arc::downgrade(self);
        core.set_device_delivery_validator(Arc::new(move |by_id, path, bind_gen| {
            shared.upgrade().is_some_and(|shared| {
                lock(&shared.inner).delivery_is_current(actor_id, by_id, path, bind_gen)
            })
        }));
        // S2-PAR-wp510r R3 出生即接管（設計 §3.1.4 W2、C7）：PROBE 用過的 handle 存為新 session 擁有的帳本紀錄，新 actor
        // 出生即帶 `external_attach{token}`、ATTACHING，並以啟動效果 `ClaimCustody` 開埠（不送 `DeviceAttached`）。
        let mut displaced = None;
        if let Some(pre) = preopened {
            let real_path = pre.real_path.clone();
            match Self::place_session_custody_locked(inner, &profile.device_by_id, actor_id, pre) {
                Ok(token) => core.init_external_attach(token, &real_path),
                Err(pre) => displaced = Some(pre),
            }
        }
        let io = Arc::new(SessionIo {
            sid: Mutex::new(sid.clone()),
            profile: Mutex::new(profile.clone()),
            profile_generation: AtomicU64::new(self.catalog().generation),
            pending_detection: AtomicBool::new(false),
            actor_dispatch_gate,
            #[cfg(feature = "test-fakes")]
            current_rx: Mutex::new(rx.clone()),
            preopened: Mutex::new(None),
            pending_pty: Mutex::new(HashMap::new()),
            next_pty_token: AtomicU64::new(0),
            console_binding: Mutex::new(None),
            hub: Mutex::new(None),
        });
        let mailbox = Mailbox::new(MAILBOX_CONTROL_CAP, MAILBOX_DATA_CHUNKS_CAP);
        // P6 Task 9：每 session 一個 ConsoleHub；只有 PAL 無法建立 mux 時略過（Windows 使用 WinConsoleMux）。
        let hub = crate::human_console::hub::spawn_hub_with(
            profile.com.clone(),
            self.console.clone(),
            mailbox.control_sender(),
            mailbox.data_sender(),
            self.clock.clone(),
            input_epoch_pub.clone(),
        )
        .ok()
        .map(Arc::new);
        *lock(&io.hub) = hub.clone();
        let configured_yaml_alias =
            (profile_source == "yaml-target").then(|| profile.alias.clone());
        // agent log 檔名以平台 Clock 的本地時間組成（Python `time.strftime` 本地時間；審查 F34）。
        core.set_capture_env(crate::capture::CaptureEnv {
            clock: Some(self.clock.clone()),
            ..Default::default()
        });
        let workers: Arc<Mutex<HashMap<u64, IoWorker>>> = Arc::new(Mutex::new(HashMap::new()));
        #[cfg(feature = "test-fakes")]
        let rx_for_entry = rx.clone();
        {
            // self-test 的外部觀測（Python `bridge.snapshot()` 與 RELEASED 的 `/proc` holder 掃描）。
            let snapshot_workers = workers.clone();
            core.set_self_test_probes(SelfTestProbes {
                holders: Some(self.uart_excl.clone()),
                vtty_alive: None,
                path_exists: Some({
                    let console = self.console.clone();
                    Arc::new(move |path: &str| console.slave_path_exists(path))
                }),
                bridge_snapshot: Some(Arc::new(move |epoch: u64| {
                    lock(&snapshot_workers).get(&epoch).map(IoWorker::snapshot)
                })),
                templates: Arc::new(self.catalog().load.templates.clone()),
            });
        }
        let exec = ManagerExec {
            shared: self.clone(),
            io: io.clone(),
            rx,
            fence: fence.clone(),
            data: mailbox.data_sender(),
            workers: workers.clone(),
            runners: HashMap::new(),
            hub,
            hub_input_epoch: input_epoch_pub,
            hub_generation: 0,
            hub_waiting: None,
            unanswered_barrier: None,
            #[cfg(feature = "test-fakes")]
            fail_barrier_thread: false,
            bind_console_watches: Vec::new(),
            pumps: HashMap::new(),
            open_jobs: JobQueue::new("open", &self.clock, self.background_jobs.clone()),
            persist_jobs: JobQueue::new("persist", &self.clock, self.background_jobs.clone()),
            opened_rx: Arc::new(Mutex::new(HashMap::new())),
            actor_id,
            prepared_human_guards: VecDeque::new(),
        };
        let actor = match try_spawn_actor_with_reaper(
            core,
            mailbox,
            Box::new(exec),
            self.clock.clone(),
            actor_id,
            Some(self.reaper_cmd_tx.clone()),
        ) {
            Ok(actor) => actor,
            Err(e) => {
                self.warn(format!("actor 建立失敗（sid={sid}）：{e}"));
                let jobs = inner.custody.handle_spawn_failure(actor_id);
                for job in jobs {
                    self.enqueue_custody_job(job);
                }
                inner.pending_com.remove(&profile.device_by_id);
                return None;
            }
        };
        if let Some(pre) = displaced {
            // 被拒的 handle 同樣移交，不能在建構者持鎖時直接關閉。
            self.enqueue_custody_job(crate::custody::ActorExitedJob::CloseHeld {
                token: pre.custody.unwrap_or_else(|| inner.custody.alloc_token()),
                by_id: profile.device_by_id.clone(),
                parts: Some(pre.parts),
            });
        }
        #[cfg(feature = "test-fakes")]
        self.spawned_workers.fetch_add(1, Ordering::SeqCst);
        inner.sessions.insert(
            sid.clone(),
            Entry {
                sid: sid.clone(),
                actor_id,
                profile,
                profile_source: profile_source.to_string(),
                configured_yaml_alias,
                binding_generation: 0,
                released_placeholder,
                actor: Arc::new(actor),
                fence,
                io,
                workers,
                #[cfg(feature = "test-fakes")]
                rx: rx_for_entry,
                #[cfg(feature = "test-fakes")]
                history,
            },
        );
        Some(sid)
    }

    /// `_session_from_template`：預配 COM（#100）優先，否則最小空號；act_no＝目前 session 數＋1。
    fn session_from_template_locked(
        self: &Arc<Self>,
        inner: &mut Inner,
        tpl: &ProfileTemplate,
        by_id: &str,
        source: &str,
        detached_error: Option<String>,
        preopened: Option<Preopened>,
        detect_bootloader: Option<String>,
    ) -> Option<String> {
        let com = inner
            .pending_com
            .remove(by_id)
            .unwrap_or_else(|| inner.next_dynamic_com());
        let act_no = inner.sessions.len() as i128 + 1;
        let automatic_alias = format!("{}+{act_no}", tpl.profile_name);
        let expected_sid = format!("{}:{com}", tpl.profile_name);
        let mut registry = AliasRegistry::load(self.model_snapshot().aliases);
        let original_registry = registry.clone();
        let choice = registry.resolve_for_session(&expected_sid, by_id, &automatic_alias);
        let mut alias = choice.alias.clone();
        let mut alias_kind = choice.kind;
        if registry.conflicts_with_claim(&alias, &expected_sid, by_id) {
            registry.record_conflicting_session(&alias, &expected_sid, by_id);
            alias = unique_automatic_alias(inner, &registry, &tpl.profile_name, act_no, None);
            alias_kind = AliasKind::Automatic;
        } else if alias_taken(inner, &alias, None) {
            alias = unique_automatic_alias(inner, &registry, &tpl.profile_name, act_no, None);
            alias_kind = AliasKind::Automatic;
        }
        let profile = profile_from_template(tpl, &com, act_no, &alias, by_id);
        let sid = self.create_session_locked(
            inner,
            profile,
            source,
            false,
            None,
            detached_error,
            preopened,
            None,
            detect_bootloader,
        )?;
        if alias_kind == AliasKind::Session && alias == choice.alias {
            registry.associate_custom_session_with_device(&alias, &sid, by_id, &self.now_iso());
        } else if alias_kind == AliasKind::Automatic && registry.row(&alias).is_none() {
            registry.set_automatic_for_session(&sid, &alias, &self.now_iso());
        }
        for (name, row) in changed_alias_rows(&original_registry, &registry) {
            self.model_apply(StateDelta::AliasSet {
                alias: name,
                row: Some(row),
            });
        }
        Some(sid)
    }

    // -----------------------------------------------------------------------
    // 裝置變更與 attach
    // -----------------------------------------------------------------------

    fn handle_watcher(self: &Arc<Self>, ev: WatcherEvent) {
        match ev {
            WatcherEvent::Delta { snapshot, ack, .. } => {
                let accepted =
                    catch_unwind(AssertUnwindSafe(|| self.update_devices(&snapshot))).is_ok();
                if !accepted {
                    self.warn(
                        "watcher Delta consumer panic; retaining change for retry".to_string(),
                    );
                }
                if let Some(ack) = ack {
                    let _ = ack.send(accepted);
                }
            }
            // Python `Service._on_watcher_tick`：每輪先非阻塞服務 WAL 延後輪替（OD-19；無新流量時 append 不會發生）。
            // readiness reconcile 屬後續 Slice，不在 2.1 範圍。
            // BC-34 H1：watcher 每一輪掃描最後送 Tick（有變更時接在 Delta 之後），一次 Tick＝完成一次掃描。
            WatcherEvent::Tick => {
                self.wal.tick();
                self.scan_completed(true);
            }
            WatcherEvent::ScanFailed(e) => {
                self.warn(format!("裝置掃描失敗：{e:?}"));
                // 掃描失敗不算名稱相同的一次掃描，只套用 H3 的等待上限。
                self.scan_completed(false);
            }
        }
    }

    /// BC-34 H1、H3：一次掃描完成。等待中的裝置名稱集合已維持 `NAME_SETTLE_STABLE_NS` 相同，或自第一次看到起已滿
    /// `NAME_SETTLE_MAX_NS` → 以目前的名稱處理（照 Y2～Y4、Y8）。`counted` 為 `false`（掃描失敗）時只看等待上限。
    ///
    /// 上一次掃描因開埠或停止在途而沿用原名稱的裝置（`recheck_names`），結算後先以同一份掃描重新判斷歸屬：有 session 持有
    /// → 黏著（必要時記 H5 的 WARNING）；沒有持有者 → 依目前名稱改歸宣告它的 target（H9）。
    fn scan_completed(self: &Arc<Self>, counted: bool) {
        let recheck = {
            let mut inner = lock(&self.inner);
            inner.last_scan_succeeded = counted;
            (!inner.stopping
                && inner
                    .recheck_names
                    .iter()
                    .any(|name| !inner.handle_in_transit(name)))
            .then(|| inner.raw_devices.clone())
        };
        if let Some(raw) = recheck {
            self.update_devices(&raw);
        }
        let now = self.clock.mono_ns();
        let ready: Vec<String> = {
            let mut inner = lock(&self.inner);
            if inner.stopping {
                inner.settling.clear();
                return;
            }
            let mut ready = Vec::new();
            inner.settling.retain(|_, s| {
                let done = (counted && now.saturating_sub(s.stable_since_ns) >= NAME_SETTLE_STABLE_NS)
                    || now.saturating_sub(s.first_seen_ns) >= NAME_SETTLE_MAX_NS;
                if done {
                    ready.push(s.key.clone());
                }
                !done
            });
            // BC-34 H6：沿用同板 override 的 target，照宣告值改綁尚未完成（target 當時未 DETACHED 或改綁未被受理）：
            // 裝置表仍以宣告值為鍵、沒有 session 持有 → 每次掃描後再排一次（同 by_id 的作業去重）。override 指向另一塊板
            // （Y7）時沒有改綁可補：不得重排，否則會對沒有 session 的宣告板每次掃描都開埠並送探測（BC-12）。
            let legacy = lock(&self.legacy_overrides);
            for e in inner.sessions.values() {
                let catalog = self.catalog();
                let Some(declared) = catalog.yaml_declared.get(&e.sid) else {
                    continue;
                };
                if legacy.contains(&e.sid)
                    && !e.released_placeholder
                    && e.profile.device_by_id != *declared
                    && inner.devices.get(declared).is_some_and(|info| {
                        device_names(info).contains(&e.profile.device_by_id.as_str())
                    })
                    && inner.session_by_id(declared).is_none()
                    && !ready.contains(declared)
                {
                    ready.push(declared.clone());
                }
            }
            drop(legacy);
            ready
        };
        for key in ready {
            if lock(&self.inner).devices.contains_key(&key) {
                self.spawn_attach(&key);
            }
        }
    }

    fn update_devices(self: &Arc<Self>, snapshot: &[(String, DeviceInfo)]) {
        let pending = lock(&self.pending_override_warnings).take();
        if let Some(pending) = pending {
            self.classify_override_warnings(pending, snapshot);
        }
        let released = self.released_by_ids();
        let idle = self.idle_claimants(snapshot, &released);
        let mut unconsumed: Vec<(String, AttachOp, Option<Preopened>)> = Vec::new();
        let (prev, settled_now, late_alias_warnings, logged_devices, interrupted) = {
            let mut inner = lock(&self.inner);
            // BC-34 Y12：裝置表的鍵改用 manager 稱呼該裝置的名稱（同一塊板的其他路徑對回宣告它的 target），與 session 的
            // `device_by_id` 在同一臨界區比對，之後所有以 by_id 字串相等判斷的路徑照常成立。
            let classified = self.classify_devices_locked(&inner, snapshot, &released, &idle);
            let new: BTreeMap<String, DeviceInfo> = sw_proto::sort::collect_btree_map(classified
                .iter()
                .map(|(key, _, info)| (key.clone(), info.clone())));
            inner.raw_devices = snapshot.to_vec();
            if inner.stopping {
                // SC-11：stopping 後熱插不 open、不建 session（自動路徑只記 log）。
                inner.settling.clear();
                let added: Vec<String> = new
                    .keys()
                    .filter(|k| !inner.devices.contains_key(*k))
                    .cloned()
                    .collect();
                drop(inner);
                for by_id in added {
                    self.warn(format!("shutdown 中，略過 attach {by_id}"));
                }
                return;
            }
            inner.recheck_names = classified
                .iter()
                .filter(|(_, claim, _)| *claim == DeviceClaim::Attaching)
                .map(|(key, _, _)| key.clone())
                .collect();
            let settled_now = self.track_settling_locked(&mut inner, &classified);
            let late_alias_warnings = self.late_alias_warnings_locked(&mut inner, &classified);
            let prev = std::mem::replace(&mut inner.devices, new);
            // 裝置離線／改指時，同一臨界區撤銷舊路徑的送達義務；逾時後才登記者另於登記點重驗。
            let Inner {
                deliverer, devices, ..
            } = &mut *inner;
            deliverer.obligations.retain(|_, obligation| {
                devices
                    .get(&obligation.event.by_id)
                    .is_some_and(|device| device.real_path == obligation.event.real_path)
            });
            // 佔位開埠作業（已登記 `watch_path`）的 by_id 不再指向原路徑：在預先準備的交接紀錄寫入不可撤銷的取消，之後
            // 改回原路徑也不清除；OSError 收尾已結算帳本紀錄時，退休提交仍據此判定已取消（Python `update_devices` 對
            // `_attach_ops` 作業 `op.cancelled.set()`，`origin/main:sw_core/session_manager.py:4031-4034`；審查 P8-a07fdfb-1）。
            {
                let Inner {
                    prepared, devices, ..
                } = &mut *inner;
                for handoff in prepared.values_mut() {
                    if let Some(path) = handoff.watch_path.as_deref() {
                        if devices.get(&handoff.op.by_id).map(|d| d.real_path.as_str())
                            != Some(path)
                        {
                            handoff.device_cancelled = true;
                        }
                    }
                }
            }
            // 裝置離線／改指：使進行中的 attach op 失效（#27）。
            let invalid_ops: Vec<(String, AttachOp)> = inner
                .inflight
                .iter()
                .filter(
                    |(by_id, _)| match (inner.devices.get(*by_id), prev.get(*by_id)) {
                        (Some(cur), Some(old)) => cur.real_path != old.real_path,
                        (None, _) => true,
                        (Some(_), None) => false,
                    },
                )
                .map(|(b, op)| (b.clone(), op.clone()))
                .collect();
            // 改指（裝置還在）取消了在途的作業：通知 actor 時說明，結果才不會隨它處理得快慢而不同（Q6）。
            let interrupted: HashSet<String> = invalid_ops
                .iter()
                .filter(|(by_id, _)| inner.devices.contains_key(by_id))
                .map(|(by_id, _)| by_id.clone())
                .collect();
            for (by_id, op) in invalid_ops {
                op.cancel();
                op.device_gone
                    .store(!inner.devices.contains_key(&by_id), Ordering::SeqCst);
                op.respawn.store(false, Ordering::SeqCst);
                // 0.5.3 收斂（Q6 優先於 Q5）：之前 clear 留下的再解析要求由這次裝置事件取代；改指後不因它自動開新路徑，拔除後
                // 插回由 `respawn` 接回（`respawn_after_gone_op`）。
                op.reattach_waiting.store(false, Ordering::SeqCst);
                if op.parked.swap(false, Ordering::SeqCst) {
                    let pre = inner
                        .custody
                        .claim_for_release(&by_id, op.token)
                        .ok()
                        .flatten()
                        .map(|parts| {
                            let real_path = inner.device_path(&by_id).unwrap_or("").to_string();
                            Preopened::claimed(real_path, parts, op.token)
                        })
                        .or_else(|| op.take_preopened());
                    unconsumed.push((by_id, op, pre));
                }
            }
            // Python `update_devices` 先把未消費的 `_preopened_ports` 作業移出表、再關閉（關閉失敗只告警，不保留阻擋；
            // `origin/main:sw_core/session_manager.py:4045-4063`）。
            // 0.5.3 收斂（Q7）：只移除本作業的表項與它自己登記的 `Opening` 紀錄（比對作業身分與 token）。
            for (by_id, op, _) in &unconsumed {
                if inner
                    .inflight
                    .get(by_id)
                    .is_some_and(|current| Arc::ptr_eq(&current.cancelled, &op.cancelled))
                {
                    inner.inflight.remove(by_id);
                }
                if let Some(rec) = inner.custody.custody.get(by_id) {
                    if matches!(rec.phase, crate::custody::CustodyPhase::Opening { .. })
                        && op.owns_record(rec.token)
                    {
                        inner.custody.custody.remove(by_id);
                    }
                }
            }
            // #100 M2/3a：離線裝置的預配 COM 釋出（#28）。
            let online: HashSet<String> = inner.devices.keys().cloned().collect();
            inner.pending_com.retain(|b, _| online.contains(b));
            // issue 171（L4、L7）：未啟用 INFO 時只讀一次等級，不複製裝置表。
            let logged_devices = crate::daemon_log::enabled(crate::daemon_log::Level::Info)
                .then(|| inner.devices.clone());
            (
                prev,
                settled_now,
                late_alias_warnings,
                logged_devices,
                interrupted,
            )
        };
        for warn in late_alias_warnings {
            self.warn(warn);
        }
        // issue 171（L4）：裝置出現／消失／改指，鎖外寫出。
        if let Some(new) = logged_devices {
            crate::daemon_log::log_device_changes(&prev, &new);
        }
        let mut closed_ok = Vec::new();
        if !unconsumed.is_empty() {
            for (by_id, _op, pre) in unconsumed {
                if let Some(pre) = pre {
                    if self.close_session_preopened(&by_id, pre) {
                        closed_ok.push(by_id);
                    }
                }
            }
            self.cv.notify_all();
            // DR-2(a)：關閉期間到達的重插被 `spawn_attach_with` 擋下；closed:true 之後 by_id 仍在線者補排一次 attach。
            // 已補送逾時 release 的 by_id（審查 P8-add3ca0-1）：補送的 release 在 safety lane、補排的 `DeviceAttached` 在
            // control lane，actor 先完成 RELEASED，之後的 `DeviceAttached` 不開埠。
            for by_id in &closed_ok {
                if lock(&self.inner).devices.contains_key(by_id) {
                    self.spawn_attach(by_id);
                }
            }
        }
        // 關閉 parked handle 期間 watcher 可能已提交較新的快照；後續事件依目前裝置表計算，避免舊快照覆蓋重插。
        let current = lock(&self.inner).devices.clone();
        // Python `_mark_missing_devices_locked`（審查 F60）：與 Python 同在 detach／attach 之前標記。
        let missing: Vec<String> = {
            let inner = lock(&self.inner);
            inner
                .sessions
                .values()
                .filter(|e| {
                    !e.profile.device_by_id.is_empty()
                        && !current.contains_key(&e.profile.device_by_id)
                })
                .map(|e| e.sid.clone())
                .collect()
        };
        for sid in &missing {
            self.send_control(sid, ControlEvent::DeviceMissing);
        }
        // 0.5.3 收斂（Q5）：裝置表寫入之後、這裡之前（關閉 parked handle 可能很久），clear 或 attach 可能已經以目前路徑開埠。
        // 改指說的是舊路徑，那次開埠不是它的對象：不取消、也不重複通知。剛由本次更新關閉的未消費預開（`closed_ok`）同理：它的
        // 紀錄還在時 session 不會有舊路徑的 handle 或開埠在途，沒有東西要停止，上方已以新路徑通知一次；再送改指只會取消剛
        // 發出的開埠（可能還在等預開關閉、尚未登記到帳本）。
        let changed: Vec<String> = {
            let inner = lock(&self.inner);
            prev.iter()
                .filter(|(k, v)| {
                    current.get(*k).is_some_and(|n| {
                        n.real_path != v.real_path
                            && !closed_ok.contains(k)
                            && !inner.opening_at(k, &n.real_path)
                    })
                })
                .map(|(k, _)| k.clone())
                .collect()
        };
        let removed: Vec<String> = prev
            .keys()
            .filter(|k| !current.contains_key(*k))
            .cloned()
            .collect();
        let added: Vec<String> = current
            .keys()
            .filter(|k| !prev.contains_key(*k))
            .cloned()
            .collect();
        for by_id in &removed {
            self.detach_by_id(by_id, DetachReason::Removed);
        }
        for by_id in &changed {
            let reason = if interrupted.contains(by_id) {
                DetachReason::ReboundInterrupted
            } else {
                DetachReason::Rebound
            };
            self.detach_by_id(by_id, reason);
        }
        // 等待名稱穩定的裝置由 `spawn_attach` 略過；本次掃描結束等待、鍵未改變的裝置（`settled_now`）在此補排。
        let mut spawned: HashSet<&String> = HashSet::new();
        for by_id in added.iter().chain(changed.iter()).chain(settled_now.iter()) {
            if spawned.insert(by_id) && current.contains_key(by_id) {
                self.spawn_attach(by_id);
            }
        }
    }

    /// BC-34 Y12：掃描結果依 `device_key_locked` 改名後的裝置表（同名者以掃描順序第一個為準）。
    fn named_devices_locked(
        &self,
        inner: &Inner,
        snapshot: &[(String, DeviceInfo)],
        released: &HashSet<String>,
    ) -> BTreeMap<String, DeviceInfo> {
        sw_proto::sort::collect_btree_map(self.classify_devices_locked(inner, snapshot, released, &HashSet::new())
            .into_iter()
            .map(|(key, _, info)| (key, info)))
    }

    /// `named_devices_locked` 加上每個裝置的歸屬（`DeviceClaim`），依鍵排序；同名者以掃描順序第一個為準。`idle` 見
    /// `idle_claimants`。
    fn classify_devices_locked(
        &self,
        inner: &Inner,
        snapshot: &[(String, DeviceInfo)],
        released: &HashSet<String>,
        idle: &HashSet<String>,
    ) -> Vec<(String, DeviceClaim, DeviceInfo)> {
        let mut out: BTreeMap<String, (DeviceClaim, DeviceInfo)> = BTreeMap::new();
        for (by_id, info) in snapshot {
            let (key, claim) = self.device_key_locked(inner, by_id, info, released, idle);
            out.entry(key).or_insert_with(|| (claim, info.clone()));
        }
        out.into_iter()
            .map(|(key, (claim, info))| (key, claim, info))
            .collect()
    }

    /// BC-34 H1：是否存在離線、以真實裝置宣告的 YAML target：本次掃描沒有任何裝置的名稱（`device_names`）等於它目前的
    /// `device_by_id` 或 YAML 宣告值。
    fn offline_declared_target_locked(
        &self,
        inner: &Inner,
        classified: &[(String, DeviceClaim, DeviceInfo)],
    ) -> bool {
        let scanned: HashSet<&str> = classified
            .iter()
            .flat_map(|(_, _, info)| device_names(info))
            .collect();
        inner.sessions.values().any(|e| {
            e.profile_source == "yaml-target"
                && self.catalog().yaml_declared.get(&e.sid).is_some_and(|d| {
                    is_real_device_declaration(d, &self.device_dirs)
                        && !scanned.contains(d.as_str())
                        && !scanned.contains(e.profile.device_by_id.as_str())
                })
        })
    }

    /// BC-34 H1～H4：依本次掃描更新等待名稱穩定的裝置（呼叫端持 manager 鎖，`inner.devices` 仍是上一份裝置表）。
    /// - 沒有 YAML target 以外的歸屬可等（YAML target、released、黏著、attach 作業在途）的裝置不等待；已在等待者立即結束
    ///   等待。
    /// - 新出現（上一份裝置表沒有同鍵、同實體路徑的項目）的未知裝置、或只由 YAML target 以外的 session 認領的裝置，在有
    ///   離線、以真實裝置宣告的 YAML target（`offline_declared_target_locked`）時開始等待（H1）；沒有這種 target 時不
    ///   等待、已在等待者立即結束（H2）。只由其他 session 認領的裝置也等待，拔插後 by-id 先出現時才不會先回原 session、
    ///   錯過宣告的名稱。只比實體路徑不足以判定「已處理過」：宣告板於一個掃描間隔內重新列舉、沿用同一個 tty 時，新名稱
    ///   仍是未知裝置。
    /// - 名稱集合改變即重新計算連續相同次數，第一次看到的時間不變（H3）；裝置消失即丟棄（H4）。
    ///
    /// 回傳本次結束等待的裝置鍵（由呼叫端補排 attach）。
    fn track_settling_locked(
        &self,
        inner: &mut Inner,
        classified: &[(String, DeviceClaim, DeviceInfo)],
    ) -> Vec<String> {
        let wait_allowed = self.offline_declared_target_locked(inner, classified);
        let now = self.clock.mono_ns();
        let mut old = std::mem::take(&mut inner.settling);
        let mut still: HashMap<String, Settling> = HashMap::new();
        let mut settled = Vec::new();
        for (key, claim, info) in classified {
            let id = device_identity(info);
            let waitable =
                wait_allowed && matches!(claim, DeviceClaim::Unknown | DeviceClaim::Session);
            let mut names: Vec<String> =
                device_names(info).into_iter().map(str::to_string).collect();
            sw_proto::sort::stable_sort(&mut names);
            match old.remove(id) {
                Some(mut s) if waitable => {
                    if s.names != names {
                        s.names = names;
                        s.stable_since_ns = now;
                    }
                    s.key = key.clone();
                    still.insert(id.to_string(), s);
                }
                Some(_) => settled.push(key.clone()),
                None if waitable
                    && inner
                        .devices
                        .get(key)
                        .is_none_or(|prev| device_identity(prev) != id) =>
                {
                    still.insert(
                        id.to_string(),
                        Settling {
                            key: key.clone(),
                            names,
                            first_seen_ns: now,
                            stable_since_ns: now,
                        },
                    );
                }
                None => {}
            }
        }
        inner.settling = still;
        settled
    }

    /// BC-34 H5：YAML target 以外的 session 已持有這塊板（黏著）之後才出現某個 YAML target 宣告的名稱 → 不在線上換手，
    /// 同一組（板、target）只記一筆 WARNING；裝置離線即可再記。回傳要記的 WARNING。
    fn late_alias_warnings_locked(
        &self,
        inner: &mut Inner,
        classified: &[(String, DeviceClaim, DeviceInfo)],
    ) -> Vec<String> {
        let mut warns = Vec::new();
        let mut seen: Vec<(String, String)> = Vec::new();
        for (key, claim, info) in classified {
            if *claim != DeviceClaim::Sticky {
                continue;
            }
            let names = device_names(info);
            let Some(holder) = inner.session_by_id(key) else {
                continue;
            };
            if self.catalog().yaml_declared.contains_key(&holder.sid) {
                continue;
            }
            let Some(declarer) = inner.sessions.values().find(|e| {
                e.sid != holder.sid
                    && self.catalog().yaml_declared.contains_key(&e.sid)
                    && !e.released_placeholder
                    && e.profile.device_by_id != *key
                    && names.contains(&e.profile.device_by_id.as_str())
            }) else {
                continue;
            };
            let pair = (device_identity(info).to_string(), declarer.sid.clone());
            if !inner.late_alias_warned.contains(&pair) {
                warns.push(format!(
                    "裝置 {key}（實體路徑 {real}）由 {hcom}（session={hsid}）持有，它也是 YAML target {dcom}（session={dsid}）宣告的 {declared}（同一次裝置掃描解析到同一個實體裝置；宣告的名稱在 {hcom} 接上之後才出現）。為了不中斷使用中的 session，不在線上換手：{hcom} 照常使用；拔插或重啟 daemon 後會回到宣告的 COM（{dcom}）",
                    real = info.real_path,
                    hcom = holder.profile.com,
                    hsid = holder.sid,
                    dcom = declarer.profile.com,
                    dsid = declarer.sid,
                    declared = declarer.profile.device_by_id,
                ));
            }
            seen.push(pair);
        }
        let online: HashSet<&str> = classified
            .iter()
            .map(|(_, _, info)| device_identity(info))
            .collect();
        inner
            .late_alias_warned
            .retain(|(id, _)| online.contains(id.as_str()));
        inner.late_alias_warned.extend(seen);
        warns
    }

    /// 黏著的認領者：裝置表已用 `names` 之一登錄這塊板、不在等待名稱穩定、該名稱已有 session 認領且沒有 released 列。第二個
    /// 值表示這塊板另有歸屬可去：另一個名稱有 released 列，或認領者是動態 session 而另有 YAML target 以別的名稱認領
    /// （YAML target 之間不轉手）。
    fn sticky_claimant_locked<'a>(
        &self,
        inner: &'a Inner,
        names: &[&str],
        released: &HashSet<String>,
    ) -> Option<(&'a Entry, bool)> {
        let e = names
            .iter()
            .filter(|n| {
                !released.contains(**n)
                    && inner
                        .devices
                        .get(**n)
                        .is_some_and(|d| !inner.settling.contains_key(device_identity(d)))
            })
            .find_map(|n| inner.session_by_id(n))?;
        let contested = names.iter().any(|n| released.contains(*n))
            || !self.catalog().yaml_declared.contains_key(&e.sid)
                && inner.sessions.values().any(|o| {
                    self.catalog().yaml_declared.contains_key(&o.sid)
                        && names.contains(&o.profile.device_by_id.as_str())
                });
        Some((e, contested))
    }

    /// `Holding`：先看登記（bridge、保管帳本、attach 作業、未確認的關閉），都沒有時才看 `idle`（actor 已確認沒有停止流程或
    /// 等待再 attach 的 session，見 `idle_claimants`）；不在其中者視為尚未結算。
    fn holding_locked(&self, inner: &Inner, e: &Entry, idle: &HashSet<String>) -> Holding {
        let name = &e.profile.device_by_id;
        if !lock(&e.workers).is_empty() {
            Holding::Held
        } else if inner.handle_in_transit(name)
            || self.unconfirmed_closes.contains(name)
            || !idle.contains(&e.sid)
        {
            Holding::Pending
        } else {
            Holding::Idle
        }
    }

    /// BC-34 H9：本次掃描中另有歸屬可去、登記上沒有 handle 的認領者，向 actor 確認為 DETACHED（停止流程與等待再 attach 都已
    /// 結束）的 sid。排空中的 bridge 不在登記內，因此要問 actor；查詢在 manager 鎖外進行，之後於鎖內再核對登記。
    fn idle_claimants(
        &self,
        snapshot: &[(String, DeviceInfo)],
        released: &HashSet<String>,
    ) -> HashSet<String> {
        let suspects: Vec<String> = {
            let inner = lock(&self.inner);
            snapshot
                .iter()
                .filter_map(|(by_id, info)| {
                    self.sticky_claimant_locked(&inner, &scan_names(by_id, info), released)
                })
                .filter(|(e, contested)| {
                    *contested
                        && lock(&e.workers).is_empty()
                        && !inner.handle_in_transit(&e.profile.device_by_id)
                })
                .map(|(e, _)| e.sid.clone())
                .collect()
        };
        suspects
            .into_iter()
            .filter(|sid| self.session_state(sid).as_deref() == Some("DETACHED"))
            .collect()
    }

    /// BC-34 Y12（rulings v053）：manager 稱呼這個裝置的名稱（`Inner::devices` 的鍵）與歸屬（`DeviceClaim`）。只比對
    /// 同一次掃描中解析到同一個實體裝置的名稱（`device_names`），字串相等，不做前綴或檔名推斷；別塊板的路徑永遠不會被
    /// 當成宣告的板。依序：
    /// 1. 有 released 列的名稱（掃描來源保留的名稱優先）：裝置維持 released，不經別名被其他 session 開埠。例外：另一個
    ///    session 已以別的名稱持有這塊板時照第 2 點沿用，不因別名晚出現而停止它（H8）。
    /// 2. 黏著：裝置表（上一份快照）已用這塊板的某個名稱、且該名稱已有 session 認領時沿用。裝置在線期間不改名、不在線上
    ///    把板子轉給別的 session（H5、H8：換手須先關閉原 session 的 bridge，兩個 session 以不同名稱同時開同一實體裝置會
    ///    互搶；與 `session bind` 對已綁裝置回 DEVICE_ALREADY_BOUND 的既有政策一致）。拔插或重啟後依下列規則重新命名。
    ///    等待名稱穩定（H1）的裝置還沒有持有者，不算黏著。有別的歸屬可去（另有 released 名稱，或動態 session 認領而另有
    ///    YAML target 宣告）時看是否真的持有（`holding_locked`）：沒有持有者 → 不沿用，照下列規則（H9）；開埠或停止在途 →
    ///    先沿用、結算後再判斷（`DeviceClaim::Attaching`、`scan_completed`）。尚無 session 認領、但該名稱的 attach 作業
    ///    在途者同樣先沿用。
    /// 3. YAML target（建立順序＝YAML 順序）：目前 `device_by_id` 等於掃描來源保留的名稱者優先，其次是等於其他名稱者；
    ///    其 override 是啟動時沿用的 Y7 override、且宣告值也是這塊板的名稱時，改用宣告值，由 attach 照宣告值接上並
    ///    清掉 override（Y12d）。兩個 target 分別宣告同一塊板的不同路徑時只有一個取得（Y11）。
    /// 4. 其他 session：等於掃描來源保留的名稱者優先，其次等於其他名稱者（建立順序）。
    /// 5. 都沒有：掃描來源保留的名稱（未知裝置，照 Y2～Y8 處理）。
    fn device_key_locked(
        &self,
        inner: &Inner,
        by_id: &str,
        info: &DeviceInfo,
        released: &HashSet<String>,
        idle: &HashSet<String>,
    ) -> (String, DeviceClaim) {
        let names = scan_names(by_id, info);
        let sticky = self.sticky_claimant_locked(inner, &names, released);
        let owner_claim = |e: &Entry| {
            if self.catalog().yaml_declared.contains_key(&e.sid) {
                DeviceClaim::Yaml
            } else {
                DeviceClaim::Session
            }
        };
        if names.len() == 1 {
            let claim = if released.contains(by_id) {
                DeviceClaim::Released
            } else if sticky.is_some() {
                DeviceClaim::Sticky
            } else {
                inner
                    .session_by_id(by_id)
                    .map_or(DeviceClaim::Unknown, owner_claim)
            };
            return (by_id.to_string(), claim);
        }
        if let Some((e, contested)) = sticky {
            let holding = if contested {
                self.holding_locked(inner, e, idle)
            } else {
                Holding::Held
            };
            let name = e.profile.device_by_id.clone();
            match holding {
                Holding::Held => return (name, DeviceClaim::Sticky),
                Holding::Pending => return (name, DeviceClaim::Attaching),
                Holding::Idle => {}
            }
        }
        if let Some(name) = names.iter().find(|n| released.contains(**n)) {
            // issue 435：搬移後列內的舊名稱與 target 的名稱不同。優先以已實體化的 RELEASED 擁有者稱呼裝置，
            // 既不自動 attach，也讓操作者的 device.attach 能在裝置表找到目前 target。
            let snap = self.model_snapshot();
            if let Some(owner) = snap.released.iter()
                .filter(|(_, row)| row.by_id_str().is_some_and(|n| names.contains(&n)))
                .filter_map(|(sid, _)| inner.sessions.get(sid))
                .find(|e| names.contains(&e.profile.device_by_id.as_str()))
            {
                return (owner.profile.device_by_id.clone(), DeviceClaim::Released);
            }
            return (name.to_string(), DeviceClaim::Released);
        }
        if let Some(name) = names.iter().find(|n| {
            inner.attach_in_flight(n)
                && inner
                    .devices
                    .get(**n)
                    .is_some_and(|d| device_identity(d) == device_identity(info))
        }) {
            return (name.to_string(), DeviceClaim::Attaching);
        }
        // 同一群（YAML target 或其他 session）內，等於掃描來源保留的名稱者優先，其次是等於其他名稱者（建立順序）。
        let pick = |yaml: bool| -> Option<&Entry> {
            let group = || {
                inner
                    .sessions
                    .values()
                    .filter(move |e| self.catalog().yaml_declared.contains_key(&e.sid) == yaml)
            };
            group()
                .find(|e| e.profile.device_by_id == by_id)
                .or_else(|| group().find(|e| names.contains(&e.profile.device_by_id.as_str())))
        };
        if let Some(e) = pick(true) {
            let catalog = self.catalog();
            if let Some(declared) = catalog.yaml_declared.get(&e.sid) {
                if *declared != e.profile.device_by_id
                    && names.contains(&declared.as_str())
                    && !e.released_placeholder
                    && lock(&self.legacy_overrides).contains(&e.sid)
                {
                    return (declared.clone(), DeviceClaim::Yaml);
                }
            }
            return (e.profile.device_by_id.clone(), DeviceClaim::Yaml);
        }
        if let Some(e) = pick(false) {
            return (e.profile.device_by_id.clone(), DeviceClaim::Session);
        }
        (by_id.to_string(), DeviceClaim::Unknown)
    }

    /// BC-34 Y12d：線上裝置 `by_id`（已改名為宣告值）是某個 YAML target 的宣告，而該 target 目前用的是啟動時沿用的
    /// Y7 override、且 override 也是這塊板的名稱 → 回傳該 target 的 sid。
    fn legacy_alias_target(&self, by_id: &str) -> Option<String> {
        let inner = lock(&self.inner);
        let names = device_names(inner.devices.get(by_id)?);
        let legacy = lock(&self.legacy_overrides);
        inner
            .sessions
            .values()
            .find(|e| {
                legacy.contains(&e.sid)
                    && !e.released_placeholder
                    && self.catalog().yaml_declared.get(&e.sid).map(String::as_str) == Some(by_id)
                    && e.profile.device_by_id != by_id
                    && names.contains(&e.profile.device_by_id.as_str())
            })
            .map(|e| e.sid.clone())
    }

    /// BC-34 Y12d：0.5.2 留下的 override 與宣告值是同一塊板的路徑 → 照宣告值改綁、清掉 override，然後 attach。
    /// 只改綁 DETACHED 的 target（H6：在線者不重新開埠）；尚未 DETACHED（例如舊 bridge 仍在關閉）或改綁未被受理時
    /// 不做任何事，override 與裝置表的宣告值鍵保留，由下一次裝置掃描（`scan_completed`）再排一次。
    fn normalize_legacy_override(self: &Arc<Self>, sid: &str, by_id: &str, op: &AttachOp) {
        let (com, old) = match lock(&self.inner).sessions.get(sid) {
            Some(e) => (e.profile.com.clone(), e.profile.device_by_id.clone()),
            None => return,
        };
        if self.session_state(sid).as_deref() != Some("DETACHED") {
            return;
        }
        if self.rebind_detached_with(sid, by_id, op, None) {
            self.legacy_override_cleared(sid, &com, &old, by_id);
        }
    }

    fn legacy_override_cleared(&self, sid: &str, com: &str, old: &str, declared: &str) {
        lock(&self.legacy_overrides).remove(sid);
        self.warn(format!(
            "YAML target {com}（session={sid}）的 binding override {old} 與宣告 {declared} 是同一塊板的另一個路徑（同一次裝置掃描解析到同一個實體裝置），已清掉 override、照宣告值接上"
        ));
    }

    /// BC-34 H6：YAML target `e` 沿用啟動時的舊 override，裝置表以該 override 登錄的板子同時帶有它的宣告值，且宣告值沒有
    /// 別的 session 使用 → 回傳宣告值。
    fn declared_alias_locked(&self, inner: &Inner, e: &Entry) -> Option<String> {
        let catalog = self.catalog();
        let declared = catalog.yaml_declared.get(&e.sid)?;
        let current = &e.profile.device_by_id;
        (!e.released_placeholder
            && current != declared
            && lock(&self.legacy_overrides).contains(&e.sid)
            && inner
                .devices
                .get(current)
                .is_some_and(|info| device_names(info).contains(&declared.as_str()))
            && inner.session_by_id(declared).is_none())
        .then(|| declared.clone())
    }

    /// BC-34 H6：不拔插的重新 attach 在開埠之前把 target 由舊 override 改用宣告值：actor 改綁 → 裝置表同一項改名 → 清掉
    /// override。呼叫端確認 session 沒有 bridge（DETACHED，或 clear 收尾等待再 attach）；未確認關閉的裝置不改名，否則會
    /// 繞過以 by_id 登記的開埠阻擋。回傳宣告值；沒有舊 override 或 actor 未受理時 `None`，照目前名稱接上。
    fn switch_to_declared(&self, sid: &str) -> Option<String> {
        let (com, old, declared) = {
            let inner = lock(&self.inner);
            let e = inner.sessions.get(sid)?;
            let old = e.profile.device_by_id.clone();
            if self.unconfirmed_closes.contains(&old) || inner.custody.is_open_blocked(&old) {
                return None;
            }
            (e.profile.com.clone(), old, self.declared_alias_locked(&inner, e)?)
        };
        let bound = self.request(
            sid,
            SessionRequest::Bind {
                by_id: declared.clone(),
            },
            QUERY_TIMEOUT,
        );
        if !bound.as_ref().is_ok_and(is_ok) {
            return None;
        }
        {
            let mut inner = lock(&self.inner);
            inner.deliverer.cancel_obligation(sid, None);
            // 改綁受理後的掃描可能已自行改名；仍是同一塊板時才搬移。
            if let Some((key, info)) = inner.devices.remove_entry(&old) {
                let key = if device_names(&info).contains(&declared.as_str()) {
                    declared.clone()
                } else {
                    key
                };
                inner.devices.entry(key).or_insert(info);
            }
        }
        if let Err(e) = self.commit_sync(|m| {
            m.apply(StateDelta::Binding {
                sid: sid.to_string(),
                by_id: None,
            })
        }) {
            self.warn(format!("state.json 寫入失敗（binding {sid}）：{e:?}"));
        }
        self.legacy_override_cleared(sid, &com, &old, &declared);
        Some(declared)
    }

    /// 手動接上（`device.attach`、`session.attach`、`session.recover`）送進 actor 之前（BC-34）：
    /// - H6：DETACHED 的 target 仍沿用舊同板 override → 先改用宣告值。
    /// - 裝置表有這個綁定的裝置（在線）時，`notify` 者先送 `DevicePresent`（與請求同一條 control lane、先進先出），由請求
    ///   自行開埠，回應不受開埠快慢影響：是否在線以裝置表為準（Python `attach_session`／`recover_session` 直接查
    ///   `_devices`，`origin/main:sw_core/session_manager.py:3933`）。actor 記的是上一次通知，兩種情況會落後而以
    ///   DEVICE_NOT_FOUND 拒絕在線的裝置：改綁落盤失敗之後（bind 回例外，不送 `DeviceOnline`；含留下未消費預開 handle 的
    ///   OD-63 parked），與等待名稱穩定期間（H1）。等待由開埠的登記點結束（`register_plain_open`）。`device.attach` 自帶
    ///   裝置快照，不送。仍受 RELEASED 保護的裝置（含紀錄屬於別的 session）不送，否則會不經 `device.attach` 就打開它。
    /// - 改綁到在線裝置的別名而落盤失敗時，裝置表還是舊名稱 → 先改用綁定的名稱（`name_device_as_bound`）。
    fn before_manual_attach(&self, sid: &str, notify: bool) {
        let legacy = {
            let inner = lock(&self.inner);
            !inner.stopping
                && inner.sessions.get(sid).is_some_and(|e| {
                    !inner.attach_in_flight(&e.profile.device_by_id)
                        && self.declared_alias_locked(&inner, e).is_some()
                })
        };
        if legacy && self.session_state(sid).as_deref() == Some("DETACHED") {
            let _ = self.switch_to_declared(sid);
        }
        let released = self.released_by_ids();
        self.name_device_as_bound(sid, &released);
        if !notify {
            return;
        }
        let present = {
            let inner = lock(&self.inner);
            inner.sessions.get(sid).and_then(|e| {
                let by_id = &e.profile.device_by_id;
                inner
                    .device_path(by_id)
                    .filter(|_| !released.contains(by_id))
                    .map(|real| (by_id.clone(), real.to_string()))
            })
        };
        if let Some((by_id, real_path)) = present {
            self.send_control(sid, ControlEvent::DevicePresent { by_id, real_path });
        }
    }

    /// 綁定的名稱不在裝置表、卻是表中某個裝置的其他路徑時，把該項改用綁定的名稱（改綁成功時由 `rename_for_bound_alias`
    /// 處理；改綁落盤失敗時不自動接回，留到手動接上才改名）。下一次掃描依同一個綁定命名，結果相同。由另一個 session 持有、
    /// 仍受 RELEASED 保護或關閉未確認的裝置不改名，否則會繞過以 by_id 登記的保護（同 `switch_to_declared`）。
    fn name_device_as_bound(&self, sid: &str, released: &HashSet<String>) {
        let mut inner = lock(&self.inner);
        let Some(bound) = inner.sessions.get(sid).map(|e| e.profile.device_by_id.clone()) else {
            return;
        };
        if inner.stopping || bound.is_empty() || inner.devices.contains_key(&bound) {
            return;
        }
        let Some(key) = inner
            .devices
            .iter()
            .find(|(_, info)| device_names(info).contains(&bound.as_str()))
            .map(|(key, _)| key.clone())
        else {
            return;
        };
        if released.contains(&key)
            || inner.session_by_id(&key).is_some()
            || inner.inflight.contains_key(&key)
            || self.unconfirmed_closes.contains(&key)
            || inner.custody.is_open_blocked(&key)
        {
            return;
        }
        inner.end_name_wait(&key);
        if let Some(info) = inner.devices.remove(&key) {
            inner.devices.insert(bound, info);
        }
    }

    /// BC-34 Y7／Y12d：以初次掃描分類延後的 Y7 WARNING。依與 `update_devices` 相同的裝置命名（`named_devices_locked`）：
    /// 這塊板以宣告值命名、override 也是它的名稱，且 target 仍沿用該 override、不是 OD-63 佔位（之後由
    /// `legacy_alias_target`／`normalize_legacy_override` 照宣告值接上並清掉 override）→ 不發；其餘（裝置不在線、override
    /// 指向另一塊板、target 有自己的 RELEASED 列而沿用 released 名稱）照發 Y7（Y12e）。
    fn classify_override_warnings(
        &self,
        pending: Vec<PendingOverrideWarning>,
        snapshot: &[(String, DeviceInfo)],
    ) {
        let released = self.released_by_ids();
        let mut warns = Vec::new();
        {
            let inner = lock(&self.inner);
            let named = self.named_devices_locked(&inner, snapshot, &released);
            for w in pending {
                let normalizes = named
                    .get(&w.declared)
                    .is_some_and(|info| device_names(info).contains(&w.current.as_str()))
                    && inner.sessions.get(&w.sid).is_some_and(|e| {
                        !e.released_placeholder && e.profile.device_by_id == w.current
                    });
                if !normalizes {
                    warns.push(stale_override_warning(
                        &w.com,
                        &w.sid,
                        &w.declared,
                        &w.current,
                        true,
                    ));
                }
            }
        }
        for warn in warns {
            self.warn(warn);
        }
    }

    /// BC-34 Y12：`session bind` 綁到的 `by_id` 不在裝置表、卻是線上裝置的其他路徑時，以最近一次掃描結果重新命名裝置表
    /// （裝置改以此 session 的新名稱出現並 attach）。
    fn rename_for_bound_alias(self: &Arc<Self>, by_id: &str) {
        let raw = {
            let inner = lock(&self.inner);
            if inner.stopping || inner.devices.contains_key(by_id) {
                return;
            }
            if !inner
                .raw_devices
                .iter()
                .any(|(_, info)| device_names(info).contains(&by_id))
            {
                return;
            }
            inner.raw_devices.clone()
        };
        self.update_devices(&raw);
    }

    /// `_detach_by_id`：未交給正式 bridge 的預開 handle 立即關閉（#27），並通知 actor drain。交接表的 handle 在 Python
    /// 屬 `_active_attach_ops` 的作業：`update_devices` 取消（`origin/main:sw_core/session_manager.py:4035-4043`），由持有
    /// 作業的 attach 中止並 `_finish_attach_op`，關閉未確認即保留（`:4322-4332`）；未取走者由此代為關閉，已取走者由開埠
    /// 路徑與 actor 的 `DeviceDetached` 收尾。
    fn detach_by_id(self: &Arc<Self>, by_id: &str, reason: DetachReason) {
        // session 擁有、尚未由正式 bridge 接手的帳本紀錄（出生即接管、`AcceptCustody`）：可交出的 handle 由此同步關閉
        // 並結算，開埠工作持有中者寫入取消（Python `update_devices` 取消作業，由持有作業的 attach 中止並
        // `_finish_attach_op`，`origin/main:sw_core/session_manager.py:4035-4043`、`:4322-4332`）。
        let _ = self.close_session_custody_for(by_id, crate::custody::CustodyCancel::Device);
        let target = lock(&self.inner)
            .session_by_id(by_id)
            .map(|e| e.sid.clone());
        let Some(sid) = target else {
            return;
        };
        self.send_control(
            &sid,
            ControlEvent::DeviceDetached {
                by_id: by_id.to_string(),
                reason,
            },
        );
    }

    /// `_spawn_attach`：stopping gate、released／inflight 去重；需要再解析或尚無 session 時起 attach worker。自動路徑
    /// （掃描、bootstrap、關閉後補排）用；等待名稱穩定（BC-34 H1）的裝置略過，由 `scan_completed` 結束等待時再排。
    fn spawn_attach(self: &Arc<Self>, by_id: &str) {
        if lock(&self.inner).settling.values().any(|s| s.key == by_id) {
            return;
        }
        self.spawn_attach_with(by_id, false, false, None);
    }

    /// `spawn_attach` 本體；`after_clear` 見 `AttachOp::after_clear`。手動路徑（`session clear` 經 actor 的再 attach）直接
    /// 呼叫：裝置若在等待名稱穩定即結束等待、照目前名稱處理（BC-34 H1）。
    fn spawn_attach_with(
        self: &Arc<Self>,
        by_id: &str,
        after_clear: bool,
        dynamic_only: bool,
        preopened: Option<Preopened>,
    ) {
        self.spawn_attach_mode(by_id, after_clear, dynamic_only, preopened, false);
    }

    fn spawn_attach_mode(
        self: &Arc<Self>,
        by_id: &str,
        after_clear: bool,
        dynamic_only: bool,
        mut preopened: Option<Preopened>,
        catalog_retry: bool,
    ) {
        let released = self.released_by_ids();
        let pins = self.model_snapshot().profile_pins;
        let mut inner = lock(&self.inner);
        inner.end_name_wait(by_id);
        let unused_handle_token = inner.custody.alloc_token();
        if inner.stopping {
            let reason = "shutdown";
            drop(inner);
            if let Some(pre) = preopened {
                self.enqueue_custody_job(crate::custody::ActorExitedJob::CloseHeld {
                    token: pre.custody.unwrap_or(unused_handle_token),
                    by_id: by_id.to_string(),
                    parts: Some(pre.parts),
                });
            }
            self.warn(format!("{reason} 中，略過 attach {by_id}"));
            return;
        }
        // wp510 第 13 項：未確認關閉的 by_id 不再 attach（Python `_spawn_attach` 見 `_draining_by_ids` 即早退，
        // `origin/main:sw_core/session_manager.py:4113-4114`）。
        if self.unconfirmed_closes.contains(by_id) {
            drop(inner);
            if let Some(pre) = preopened {
                self.enqueue_custody_job(crate::custody::ActorExitedJob::CloseHeld {
                    token: pre.custody.unwrap_or(unused_handle_token),
                    by_id: by_id.to_string(),
                    parts: Some(pre.parts),
                });
            }
            return;
        }
        // S2-PAR-wp510r R6（設計 DR-2 a、D1 i；規格 §5.2.4「收到並驗證回條前不得另開同一受管端點」）：by_id 上的帳本
        // 紀錄仍在關閉或排空（熱插拔除、release、shutdown 正在關閉的 parked 或未接手 handle）時不另開；回條 closed:true
        // 之後由關閉者補排一次 attach（`update_devices`）。Python 重插可立即開（`origin/main:sw_core/session_manager.py:4052-4063`），
        // 屬設計核准的差異。
        if inner.custody.is_open_blocked(by_id) {
            // BC-40（O3）：插回通知不能在此遺失。離線而取消的作業還沒收尾 → 收尾後重新起一個；紀錄屬於該 by_id 的 session
            // （開埠或關閉在途）→ 通知 actor 裝置已插回，由它等在途結算後接回，不在這裡另開。
            let mut notify = None;
            let respawn = Self::respawn_after_gone_op(&inner, by_id, after_clear);
            if !respawn && after_clear {
                // 0.5.3 收斂（Q5）：clear 收尾的再解析撞上還在收尾的作業（例如被改指取消、正在結算自己的紀錄）時，與下方
                // 在途去重相同記在該作業上，收尾後重起；不在這裡遺失（Python `_spawn_attach` 的 worker 收尾後重試，
                // `origin/main:sw_core/session_manager.py:4126-4145`）。
                if let Some(op) = inner.inflight.get(by_id) {
                    op.after_clear.store(true, Ordering::SeqCst);
                    op.reattach_waiting.store(true, Ordering::SeqCst);
                }
            }
            if !respawn && !after_clear && !dynamic_only && !released.contains(by_id) {
                notify = Self::custody_owner_attached_locked(&inner, by_id);
            }
            drop(inner);
            if let Some((control, event)) = notify {
                let _ = control.send(event);
            }
            if let Some(pre) = preopened {
                self.enqueue_custody_job(crate::custody::ActorExitedJob::CloseHeld {
                    token: pre.custody.unwrap_or(unused_handle_token),
                    by_id: by_id.to_string(),
                    parts: Some(pre.parts),
                });
            }
            return;
        }
        // OD-63：佔位標記是自動 attach 的權威防線；即使 state.json 的 RELEASED 列已遺失也不可重掛。
        if inner
            .session_by_id(by_id)
            .is_some_and(|e| e.released_placeholder)
        {
            drop(inner);
            if let Some(pre) = preopened {
                self.enqueue_custody_job(crate::custody::ActorExitedJob::CloseHeld {
                    token: pre.custody.unwrap_or(unused_handle_token),
                    by_id: by_id.to_string(),
                    parts: Some(pre.parts),
                });
            }
            return;
        }
        if released.contains(by_id) && !catalog_retry {
            drop(inner);
            if let Some(pre) = preopened {
                self.enqueue_custody_job(crate::custody::ActorExitedJob::CloseHeld {
                    token: pre.custody.unwrap_or(unused_handle_token),
                    by_id: by_id.to_string(),
                    parts: Some(pre.parts),
                });
            }
            return;
        }
        let parked_token = inner
            .inflight
            .get(by_id)
            .filter(|op| op.parked.load(Ordering::SeqCst))
            .map(|op| op.token);
        if let (Some(token), Some(sid)) = (
            parked_token,
            inner.session_by_id(by_id).map(|e| e.sid.clone()),
        ) {
            // 未消費的預開作業、已有綁定的 session（設計 §3.1.4 W6 第 4 步、C7）：以 parked 紀錄的既有 token 送
            // `BeginExternalAttach`，被接受後才 `claim_parked`（同 token 存回 `Held{Session}`）並送 `CustodyOffer`，actor 以
            // `ClaimCustody` 開埠；未接受時 parked 維持原狀（Python `_attach_by_id` 自 `_preopened_ports` 取走作業以同一
            // handle 續行，`origin/main:sw_core/session_manager.py:4852-4854`）。
            let rec_path = inner
                .custody
                .get_custody(by_id)
                .filter(|rec| {
                    rec.token == token && rec.owner == crate::custody::CustodyOwner::Parked
                })
                .map(|rec| rec.real_path.clone());
            let real = inner.device_path(by_id).map(str::to_string);
            drop(inner);
            if let Some(pre) = preopened {
                self.enqueue_custody_job(crate::custody::ActorExitedJob::CloseHeld {
                    token: pre.custody.unwrap_or(unused_handle_token),
                    by_id: by_id.to_string(),
                    parts: Some(pre.parts),
                });
            }
            if let (Some(rec_path), Some(real)) = (rec_path, real) {
                if rec_path == real {
                    self.offer_parked_to_session(&sid, by_id, token, &real);
                }
            }
            return;
        }
        if inner
            .inflight
            .get(by_id)
            .is_some_and(|op| op.parked.swap(false, Ordering::SeqCst))
        {
            // 未消費的預開作業（佔位退休落盤失敗留下）：Python `_attach_by_id` 先自 `_preopened_ports` 取走作業，以同一
            // handle 續行 attach（`origin/main:sw_core/session_manager.py:4852-4854`）。handle 在本臨界區內交給新作業或
            // session 的交接列，不離開 manager 的追蹤。帳本紀錄以 C1′ 同 token 認領（`Taken`，handle 仍在使用，不轉
            // Closing；審查 P8-6a679fb-1）：已有綁定的 session 時由其開埠工作接手（交接列），否則由 spawn worker。
            let parked_op = inner.inflight.remove(by_id);
            if let Some(pre) = preopened.take() {
                self.enqueue_custody_job(crate::custody::ActorExitedJob::CloseHeld {
                    token: pre.custody.unwrap_or(unused_handle_token),
                    by_id: by_id.to_string(),
                    parts: Some(pre.parts),
                });
            }
            if let Some(op) = parked_op {
                let taker = match inner.session_by_id(by_id) {
                    Some(e) => crate::custody::CustodyTaker::OpenJob { actor: e.actor_id },
                    None => crate::custody::CustodyTaker::Worker("spawn_attach".into()),
                };
                preopened = Self::claim_parked_locked(&mut inner, by_id, &op, taker);
            }
        }
        if let Some(op) = inner.inflight.get(by_id) {
            if after_clear {
                op.after_clear.store(true, Ordering::SeqCst);
                op.reattach_waiting.store(true, Ordering::SeqCst);
            }
            Self::respawn_after_gone_op(&inner, by_id, after_clear);
            drop(inner);
            if let Some(pre) = preopened {
                self.enqueue_custody_job(crate::custody::ActorExitedJob::CloseHeld {
                    token: pre.custody.unwrap_or(unused_handle_token),
                    by_id: by_id.to_string(),
                    parts: Some(pre.parts),
                });
            }
            return;
        }
        let Some(real) = inner.device_path(by_id).map(str::to_string) else {
            drop(inner);
            if let Some(pre) = preopened {
                self.enqueue_custody_job(crate::custody::ActorExitedJob::CloseHeld {
                    token: pre.custody.unwrap_or(unused_handle_token),
                    by_id: by_id.to_string(),
                    parts: Some(pre.parts),
                });
            }
            return;
        };
        let mut legacy_target = false;
        if let Some(e) = inner.session_by_id(by_id) {
            let pin_differs = pins
                .get(by_id)
                .and_then(|p| self.template_by_name(p))
                .is_some_and(|t| t.profile_name != e.profile.template.profile_name);
            let needs_reresolve = e.io.profile_generation.load(Ordering::SeqCst) != self.catalog().generation || e.profile_source != "yaml-target"
                && (pin_differs || (e.profile_source == "fallback" && !self.catalog().load.templates.is_empty()));
            // BC-34 H6：沿用舊同板 override 的 YAML target，開埠前由 worker 改用宣告值（`reattach_existing`）。
            legacy_target = self.declared_alias_locked(&inner, e).is_some();
            if !(needs_reresolve || legacy_target) || preopened.is_some() {
                let actor = e.actor.clone();
                drop(inner);
                if let Some(pre) = preopened {
                    // 已有 session 時 parked 續行改由上方 `AcceptCustody` 交給它，不會帶 handle 走到這裡。
                    self.close_session_preopened(by_id, pre);
                }
                self.cv.notify_all();
                let _ = actor.control.send(ControlEvent::DeviceAttached {
                    by_id: by_id.to_string(),
                    real_path: real,
                });
                return;
            }
        }
        // 只有 parked 續行會帶 handle 進來（呼叫端皆傳 `None`）：路徑沿用 handle 開啟時的路徑，與目前路徑不符者由
        // `attach_dynamic` 關閉；帳本 token 隨 handle 帶入作業（`Preopened::custody` → `AttachOp::custody_token`）。
        let existing_session = inner.session_by_id(by_id).is_some();
        let op = AttachOp::new(
            by_id,
            &self.unconfirmed_closes,
            after_clear,
            dynamic_only,
            preopened,
        );
        if existing_session && !legacy_target {
            // 既有 session 的 #181 再解析（W6）：外部 attach 協定，停止由該 session 的 actor 收尾（設計 §3.1.4 W6）。
            op.external.store(true, Ordering::SeqCst);
        }
        op.catalog_retry.store(catalog_retry, Ordering::SeqCst);
        *lock(&op.catalog) = Some(self.catalog());
        inner.inflight.insert(by_id.to_string(), op.clone());
        drop(inner);
        self.spawn_attach_worker(by_id, op);
    }

    /// by_id 上有因裝置離線而取消、尚未收尾的作業時，記下要在它收尾後重新起一個（BC-40 的 O3）；回傳是否已記下。
    fn respawn_after_gone_op(inner: &Inner, by_id: &str, after_clear: bool) -> bool {
        let Some(op) = inner
            .inflight
            .get(by_id)
            .filter(|op| op.device_gone.load(Ordering::SeqCst))
        else {
            return false;
        };
        if after_clear {
            op.after_clear.store(true, Ordering::SeqCst);
        }
        op.respawn.store(true, Ordering::SeqCst);
        true
    }

    /// by_id 的帳本紀錄屬於以它為綁定的 session 時，要送給該 session 的 `DeviceAttached`。
    fn custody_owner_attached_locked(
        inner: &Inner,
        by_id: &str,
    ) -> Option<(ControlSender, ControlEvent)> {
        let crate::custody::CustodyOwner::Session { actor } =
            &inner.custody.get_custody(by_id)?.owner
        else {
            return None;
        };
        let entry = inner
            .session_by_id(by_id)
            .filter(|entry| entry.actor_id == *actor && !entry.released_placeholder)?;
        Some((
            entry.actor.control.clone(),
            ControlEvent::DeviceAttached {
                by_id: by_id.to_string(),
                real_path: inner.device_path(by_id)?.to_string(),
            },
        ))
    }

    /// C1′：取走 parked 作業（`swap(false)` 並移出 `inflight`）的續行者，在同一臨界區以同 token 認領其帳本紀錄
    /// （`Held{owner: Parked}` → `Taken{taker}`，不轉 Closing、不登記新紀錄），回傳帶該 token 的 handle。路徑沿用紀錄
    /// （handle 開啟時的路徑），與目前路徑是否相符由呼叫端判定（不符者關閉，見 `spawn_attach_with`、`bind`）。
    /// 紀錄不是該作業的 parked 紀錄（token 不符、已非 `Held`）時不動帳本，只取作業自身的 handle。
    fn claim_parked_locked(
        inner: &mut Inner,
        by_id: &str,
        op: &AttachOp,
        taker: crate::custody::CustodyTaker,
    ) -> Option<Preopened> {
        // 只認領帳本確實持有 handle 的 parked 紀錄（`Held{parts: Some}`，正式流程一律如此）；`parts: None` 時不動帳本，
        // 避免紀錄被改成 `Taken` 而手上的 handle 不帶 token、關閉時無從結算（審查 P8-03333f7-2）。
        let rec_path = inner
            .custody
            .get_custody(by_id)
            .filter(|rec| {
                rec.token == op.token
                    && rec.owner == crate::custody::CustodyOwner::Parked
                    && matches!(
                        rec.phase,
                        crate::custody::CustodyPhase::Held { parts: Some(_) }
                    )
            })
            .map(|rec| rec.real_path.clone());
        if let Some(rec_path) = rec_path {
            if let Ok((token, Some(parts))) = inner.custody.claim_parked(by_id, &rec_path, taker) {
                return Some(Preopened::claimed(rec_path, parts, token));
            }
        }
        op.take_preopened()
    }

    /// 啟動已登錄於 `inflight` 的 attach op（自動 attach 路徑）。執行緒建立失敗沒有 RPC 可回報：告警留下診斷後
    /// 關閉預開 handle 並收尾作業（關閉失敗仍保留阻擋）。
    fn spawn_attach_worker(self: &Arc<Self>, by_id: &str, op: AttachOp) {
        match self.prepare_attach_worker(by_id, &op) {
            Ok(worker) => worker.start(),
            Err(_) => {
                let close_receipt = op.close_preopened_with_receipt();
                self.finish_worker_op_and_respawn(by_id, &op, close_receipt);
            }
        }
    }

    /// 先建立 attach worker 執行緒、放行（`PreparedAttachWorker::start`）前不執行 attach 本體也不碰作業；drop 未放行的
    /// worker 即令執行緒直接結束。Python `_spawn_attach` 的 `worker.start()` 例外會穿出呼叫端（`device.attach` 經
    /// `origin/main:sw_core/session_manager.py:3633-3638` 同步呼叫，例外見 `:4147-4150`），因此建立失敗以 by_id 與
    /// OS 錯誤告警並回傳錯誤，由呼叫端決定 RPC 回應與還原。
    fn prepare_attach_worker(
        self: &Arc<Self>,
        by_id: &str,
        op: &AttachOp,
    ) -> std::io::Result<PreparedAttachWorker> {
        let (go, go_rx) = crossbeam_channel::bounded::<()>(1);
        let me = self.clone();
        let key = by_id.to_string();
        let worker_op = op.clone();
        #[cfg(feature = "test-fakes")]
        let injected = self.fail_next_attach_spawn.swap(false, Ordering::SeqCst);
        #[cfg(not(feature = "test-fakes"))]
        let injected = false;
        // 測試決定性（二）：attach worker 是靜止判定的單位；等放行時停放（放行訊號送入即待處理），結束時才移除。
        #[cfg(feature = "test-fakes")]
        let settle_unit = self
            .clock
            .settle_tracker()
            .map(|tracker| tracker.unit(format!("attach {by_id}")));
        let jobs = self.background_jobs.clone();
        jobs.fetch_add(1, Ordering::SeqCst);
        let spawned = if injected {
            Err(std::io::Error::from(std::io::ErrorKind::WouldBlock))
        } else {
            let jobs = jobs.clone();
            std::thread::Builder::new()
                .name(format!("serialwrap-attach-{by_id}"))
                .spawn(move || {
                    #[cfg(feature = "test-fakes")]
                    let _settle_bound = settle_unit.as_ref().map(sw_pal::fakes::settle::Unit::bind);
                    #[cfg(feature = "test-fakes")]
                    sw_pal::fakes::settle::wait_ready_parked_blocking("attach worker 等放行", &go_rx);
                    if go_rx.recv().is_err() {
                        jobs.fetch_sub(1, Ordering::SeqCst);
                        return;
                    }
                    let _ = catch_unwind(AssertUnwindSafe(|| me.attach_worker(&key, &worker_op)));
                    me.close_unclaimed_handoff(&key, &worker_op);
                    let close_receipt = worker_op.close_preopened_with_receipt();
                    me.finish_worker_op_and_respawn(&key, &worker_op, close_receipt);
                    jobs.fetch_sub(1, Ordering::SeqCst);
                })
        };
        if spawned.is_err() {
            jobs.fetch_sub(1, Ordering::SeqCst);
        }
        match spawned {
            Ok(_) => {
                // 只計實際建立的 attach worker 執行緒；建立失敗不計（審查 P8X-8b5cbe4-2）。
                #[cfg(feature = "test-fakes")]
                self.spawned_workers.fetch_add(1, Ordering::SeqCst);
                Ok(PreparedAttachWorker { go })
            }
            Err(error) => {
                self.warn(format!("attach worker 建立失敗（by_id={by_id}）：{error}"));
                Err(error)
            }
        }
    }

    /// attach worker 本體（`_attach_by_id`）：既有 session → #181 再解析；否則 DETACHED-rebind 或動態偵測。
    fn attach_worker(self: &Arc<Self>, by_id: &str, op: &AttachOp) {
        let _catalog = self.attach_catalog(op);
        let existing = {
            let inner = lock(&self.inner);
            match inner.session_by_id(by_id) {
                Some(e) if e.released_placeholder => return,
                Some(e) => Some(e.sid.clone()),
                None => None,
            }
        };
        if let Some(sid) = existing {
            // 佔位退休的落盤期間，這塊板已改綁給既有 session：同一個 handle 交給它（Python `_attach_by_id` 沿用
            // `preopened_op`，`origin/main:sw_core/session_manager.py:4852-4866`、`:4982`）。
            if let Some((token, real)) = self.handoff_custody(by_id, op) {
                if self.still_valid(by_id, &real, op) {
                    // 未受理者由 `close_unclaimed_handoff` 收尾。
                    self.offer_worker_custody(&sid, by_id, token, &real, op);
                }
                return;
            }
            self.reattach_existing(&sid, by_id, op);
            return;
        }
        if let Some(sid) = self.legacy_alias_target(by_id) {
            // BC-34 Y12d：照宣告值接上並清掉 0.5.2 留下、指向同一塊板其他路徑的 override。
            if !op.cancelled.load(Ordering::SeqCst) {
                self.normalize_legacy_override(&sid, by_id, op);
            }
            return;
        }
        if !op.dynamic_only {
            // DETACHED-rebind fallback：DETACHED 且其 by_id 離線的 session，取 act_no 最小者；受 YAML 宣告保護的
            // target 不在候選內（BC-34，見 `yaml_target_reserved`）。
            let candidates: Vec<(String, i128)> = {
                let inner = lock(&self.inner);
                inner
                    .sessions
                    .values()
                    .filter(|e| {
                        !e.released_placeholder
                            && !inner.devices.contains_key(&e.profile.device_by_id)
                            && !self.yaml_target_reserved(e)
                    })
                    .map(|e| (e.sid.clone(), pyint_i128(&e.profile.act_no)))
                    .collect()
            };
            let mut detached: Vec<(String, i128)> = candidates
                .into_iter()
                .filter(|(sid, _)| self.session_state(sid).as_deref() == Some("DETACHED"))
                .collect();
            sw_proto::sort::stable_sort_by_key(&mut detached, |(_, act)| *act);
            if let Some((sid, _)) = detached.into_iter().next() {
                if !op.cancelled.load(Ordering::SeqCst) {
                    self.rebind_detached(&sid, by_id, op);
                }
                return;
            }
        }
        if self.catalog().load.templates.is_empty() {
            let _ = op.close_preopened_with_receipt();
            return;
        }
        if lock(&self.inner).sessions.len() >= self.catalog().max_sessions {
            self.warn(format!(
                "已達 max_sessions={}，忽略裝置 {by_id}",
                self.catalog().max_sessions
            ));
            let _ = op.close_preopened_with_receipt();
            return;
        }
        self.attach_dynamic(by_id, op);
    }

    /// BC-34（rulings v053 Y3～Y6）：DETACHED 改綁候選是否排除此 session。YAML target 的原始宣告是真實裝置宣告，
    /// 或目前的 `device_by_id` 已與原始宣告值不同（有 binding override；自動綁定與 `session bind` 寫入的 override
    /// 無法區分，一律視為使用者的綁定）時不得被未知裝置占用。動態 session 與從未綁定過的佔位 target 照舊是候選。
    fn yaml_target_reserved(&self, e: &Entry) -> bool {
        if e.profile_source != "yaml-target" {
            return false;
        }
        match self.catalog().yaml_declared.get(&e.sid) {
            Some(declared) => {
                is_real_device_declaration(declared, &self.device_dirs)
                    || e.profile.device_by_id != *declared
            }
            None => true,
        }
    }

    /// DETACHED-rebind：改綁 session 到新 by_id，寫 binding override，然後 attach。作業帶有預開 handle（接手的未消費
    /// 預開作業）時經外部 attach 協定（`BeginExternalAttach` → `Held{Session}` → `CustodyOffer`）交給該 session 的正式
    /// bridge（Python `_attach_by_id` 改綁後沿用 `preopened_op`，`origin/main:sw_core/session_manager.py:4857-4866`、`:4982`）。
    fn rebind_detached(self: &Arc<Self>, sid: &str, by_id: &str, op: &AttachOp) {
        self.rebind_detached_with(sid, by_id, op, Some(by_id));
    }

    /// `rebind_detached` 本體；`binding` 為改綁後寫入 state.json 的 binding override（`None`＝移除，BC-34 Y12d 照宣告值
    /// 改綁時使用）。回傳 actor 是否接受改綁。
    fn rebind_detached_with(
        self: &Arc<Self>,
        sid: &str,
        by_id: &str,
        op: &AttachOp,
        binding: Option<&str>,
    ) -> bool {
        let r = self.request(
            sid,
            SessionRequest::Bind {
                by_id: by_id.to_string(),
            },
            QUERY_TIMEOUT,
        );
        if !r.as_ref().is_ok_and(is_ok) {
            return false;
        }
        // 作業帶著預開 handle（接手的未消費預開作業）時，先存入帳本（`Held{Worker}`），改綁落盤後以 `AcceptCustody` 交給
        // 該 session（設計 C7）；已取消者留在作業內由 worker 收尾關閉（Python `_attach_by_id` 見 `cancelled` 中止並
        // `_finish_attach_op`，`:4933-4944`）。
        let (offered, displaced) = {
            let mut inner = lock(&self.inner);
            let known = inner.sessions.get(sid).map(|_| ());
            inner.deliverer.cancel_obligation(sid, None);
            match known {
                Some(()) if !op.cancelled.load(Ordering::SeqCst) => match op.take_preopened() {
                    Some(pre) => {
                        let real_path = pre.real_path.clone();
                        match Self::place_worker_custody_locked(&mut inner, by_id, op, pre) {
                            Ok(token) => (Some((token, real_path)), None),
                            Err(pre) => (None, Some(pre)),
                        }
                    }
                    None => (None, None),
                },
                _ => (None, None),
            }
        };
        if let Some(pre) = displaced {
            self.close_session_preopened(by_id, pre);
        }
        if let Err(e) = self.commit_sync(|m| {
            m.apply(StateDelta::Binding {
                sid: sid.to_string(),
                by_id: binding.map(str::to_string),
            })
        }) {
            self.warn(format!("state.json 寫入失敗（binding {sid}）：{e:?}"));
        }
        if let Some((token, real_path)) = offered {
            if self.offer_worker_custody(sid, by_id, token, &real_path, op) {
                return true;
            }
            self.close_unoffered_custody(by_id, token);
        }
        self.send_attached(by_id);
        true
    }

    /// 把 worker 存在帳本的 handle（`Held{Worker}`）交給既有 session（改綁的預開 handle、佔位退休的交接）。外部 attach 協定
    /// （設計 §3.1.4 W6、C7）：先 `BeginExternalAttach`，actor 記下 token 後紀錄才轉為該 session 所有（`Held{Session}`）並送
    /// `CustodyOffer`。回傳 actor 是否受理；受理後才取消或送不出去者由此關閉並結算，未受理者紀錄不動、由呼叫端收尾。
    fn offer_worker_custody(
        self: &Arc<Self>,
        sid: &str,
        by_id: &str,
        token: u64,
        real_path: &str,
        op: &AttachOp,
    ) -> bool {
        if !self.begin_external_attach(sid, by_id, token, real_path) {
            return false;
        }
        // 與 `reattach_existing` 相同：受理前到達的再 attach 要求由這次消耗，handle 交出之後才到的仍留著（收尾時重起作業）。
        op.reattach_waiting.store(false, Ordering::SeqCst);
        let offered = {
            let mut inner = lock(&self.inner);
            let actor_id = inner.actor_id(sid);
            let actor = inner.sessions.get(sid).map(|e| e.actor.control.clone());
            let cancelled = op.cancelled.load(Ordering::SeqCst);
            match (inner.custody.custody.get_mut(by_id), actor_id, actor) {
                (Some(rec), Some(actor_id), Some(actor))
                    if rec.token == token
                        && rec.cancel.is_none()
                        && !cancelled
                        && matches!(
                            rec.phase,
                            crate::custody::CustodyPhase::Held { parts: Some(_) }
                        ) =>
                {
                    rec.owner = crate::custody::CustodyOwner::Session { actor: actor_id };
                    Some(actor.try_send(ControlEvent::CustodyOffer { token }))
                }
                _ => None,
            }
        };
        match offered {
            Some(Ok(())) | Some(Err(crossbeam_channel::TrySendError::Full(_))) => {}
            Some(Err(crossbeam_channel::TrySendError::Disconnected(_))) => {
                self.close_unoffered_custody(by_id, token);
            }
            None => {
                // 已取消或紀錄已變：仍是 `Held` 者由此關閉並結算（`finish_custody_close` 依 by_id 通知本 session）；
                // 已在他人關閉中者等關閉者通知；紀錄已不在者通知 actor 結束外部 attach。
                let phase_closing = lock(&self.inner)
                    .custody
                    .get_custody(by_id)
                    .and_then(|rec| {
                        (rec.token == token).then_some(matches!(
                            rec.phase,
                            crate::custody::CustodyPhase::Closing { .. }
                                | crate::custody::CustodyPhase::CloseFailed { .. }
                        ))
                    });
                match phase_closing {
                    Some(true) => {}
                    Some(false) => self.close_unoffered_custody(by_id, token),
                    None => self.notify_external_terminal(sid, token, true, None),
                }
            }
        }
        true
    }

    /// 佔位退休交給本作業、還在帳本等它認領的 handle（`Held{Worker}`，紀錄 token＝作業 token，見 `prepare_handoff_worker`）；
    /// 記下 token，讓作業收尾等它的終態。
    fn handoff_custody(&self, by_id: &str, op: &AttachOp) -> Option<(u64, String)> {
        let inner = lock(&self.inner);
        let rec = inner.custody.get_custody(by_id).filter(|rec| {
            rec.token == op.token
                && matches!(rec.owner, crate::custody::CustodyOwner::Worker(_))
                && matches!(
                    rec.phase,
                    crate::custody::CustodyPhase::Held { parts: Some(_) }
                )
        })?;
        op.set_custody_token(rec.token);
        Some((rec.token, rec.real_path.clone()))
    }

    /// 交接作業結束時，佔位退休交來的 handle 沒有人認領（作業已取消、既有 session 未受理）：關閉它，`finish_worker_op` 等到
    /// 終態才移出作業並結算 release 等待；裝置仍在原路徑者再起一次作業，由目前的綁定決定下一步。
    fn close_unclaimed_handoff(self: &Arc<Self>, by_id: &str, op: &AttachOp) {
        let Some((token, real)) = self.handoff_custody(by_id, op) else {
            return;
        };
        if self.still_valid(by_id, &real, op) {
            op.respawn.store(true, Ordering::SeqCst);
        }
        self.close_unoffered_custody(by_id, token);
    }

    /// 對 by_id 的 session 送 `DeviceAttached`（裝置在線且未 stopping 時）。
    fn mark_profile_generation(&self, sid: &str, generation: u64) {
        if let Some(e) = lock(&self.inner).sessions.get(sid) {
            e.io.profile_generation.store(generation, Ordering::SeqCst);
        }
    }
    fn send_attached(&self, by_id: &str) {
        let target = {
            let inner = lock(&self.inner);
            if inner.stopping
                || inner
                    .session_by_id(by_id)
                    .is_some_and(|e| e.released_placeholder)
            {
                None
            } else {
                match (inner.session_by_id(by_id), inner.device_path(by_id)) {
                    (Some(e), Some(real)) => Some((e.actor.clone(), real.to_string())),
                    _ => None,
                }
            }
        };
        if let Some((actor, real)) = target {
            let _ = actor.control.send(ControlEvent::DeviceAttached {
                by_id: by_id.to_string(),
                real_path: real,
            });
        }
    }

    /// issue 414：分享退避沿用該次開埠的帳本取消，release 不必等整個 daemon 停止。
    fn open_cancelled(&self, by_id: &str, token: Option<u64>) -> bool {
        let inner = lock(&self.inner);
        inner.stopping || token.is_some_and(|token| inner.custody.get_custody(by_id)
            .is_none_or(|rec| rec.token != token || rec.cancel.is_some()))
    }

    /// 開埠 gate（R1-F2）：持 manager 鎖檢查 stopping／取消／裝置路徑，通過後才 `open_exclusive`
    /// （PROBE 以 `UartProfile` 預設值開啟）。`None`＝gate 拒絕（未呼叫 open）。
    fn gated_open(
        &self,
        by_id: &str,
        real: &str,
        op: &AttachOp,
    ) -> Option<Result<Box<dyn SerialHandle>, OpenError>> {
        if !self.still_valid(by_id, real, op) {
            return None;
        }
        Some(self.serial.open_exclusive_cancellable(
            &DevicePath(real.to_string()),
            &serial_config(&UartProfile::default()),
            &|| !self.still_valid(by_id, real, op),
        ))
    }

    /// gate 條件：未 stopping、op 未取消、by_id 無未確認關閉、裝置仍在線且 real_path 未變（Python
    /// `_preopen_dynamic_attach_port`／`_attach_by_id_dynamic` 的 `_draining_by_ids` 檢查，
    /// `origin/main:sw_core/session_manager.py:4258`、`:4299`、`:5523`）。
    fn still_valid(&self, by_id: &str, real: &str, op: &AttachOp) -> bool {
        let inner = lock(&self.inner);
        self.catalog_current(op) && !inner.stopping
            && !op.cancelled.load(Ordering::SeqCst)
            && !self.unconfirmed_closes.contains(by_id)
            && inner.device_path(by_id) == Some(real)
    }

    /// 結束 attach worker（W2 動態偵測、W6 再解析）的作業；不會移除同一 by_id 後續登錄的新 op。S2-PAR-wp510r R5 起
    /// 佔位 W1 不再有 manager 作業（改由佔位 actor 的開埠工作與 `RetirePlaceholder` 收尾）。
    /// S2-PAR-wp510r 第 15 項：作業收尾時結算 `AttachOp::release_watch`：以等待 token 記帳本終態（`PollCustody` 補收用），
    /// 回傳要通知的 (token, 終態, 等待者 control sender)。沒有 release 在等時回 `None`。
    fn settle_release_watch_locked(
        inner: &mut Inner,
        op: &AttachOp,
        closed: bool,
        error: Option<String>,
    ) -> Option<ReleaseWatchNotice> {
        let watch = lock(&op.release_watch).take()?;
        let handle = if closed {
            crate::custody::TerminalHandle::Closed
        } else {
            crate::custody::TerminalHandle::Failed {
                error: error.clone().unwrap_or_else(|| "close unconfirmed".into()),
            }
        };
        inner.custody.settle_close(
            watch.token,
            crate::custody::Terminal {
                handle,
                evidence: crate::custody::TerminalEvidence::Complete,
            },
        );
        let senders = watch
            .sids
            .iter()
            .filter_map(|sid| {
                inner
                    .sessions
                    .get(sid)
                    .map(|entry| entry.actor.control.clone())
            })
            .collect();
        Some((watch.token, closed, error, senders))
    }

    fn notify_release_watch(watch: Option<ReleaseWatchNotice>) {
        if let Some((token, closed, error, senders)) = watch {
            Self::notify_custody_watchers(&senders, token, closed, error);
        }
    }

    /// 作業收尾；期間裝置離線又插回者（`AttachOp::respawn`），或 actor 要求重新 attach 而本作業已來不及處理者
    /// （`AttachOp::reattach_waiting`），於移出在途表之後重新 attach（BC-40 的 O3；Python `_spawn_attach` 的 worker finally
    /// 同樣在收尾後再 spawn，`origin/main:sw_core/session_manager.py:4126-4145`）。
    fn finish_worker_op_and_respawn(
        self: &Arc<Self>,
        by_id: &str,
        op: &AttachOp,
        close_receipt: Option<CloseReceipt>,
    ) {
        if self.finish_worker_op(by_id, op, close_receipt) {
            self.spawn_attach_mode(
                by_id,
                op.after_clear.load(Ordering::SeqCst),
                op.dynamic_only,
                None,
                op.catalog_retry.load(Ordering::SeqCst),
            );
        }
    }

    /// 回傳是否要重新 attach：只在本作業確認關閉並由這裡移出在途表時為真。
    fn finish_worker_op(
        &self,
        by_id: &str,
        op: &AttachOp,
        close_receipt: Option<CloseReceipt>,
    ) -> bool {
        // actor 建構失敗或未接受的交接已把 handle 交獨立 closer：attach 工作者等配對終態後才完成自己的作業。
        // Condvar 釋放 manager 鎖；查詢、release 與 shutdown 的期限不受此等待影響。
        {
            let mut inner = lock(&self.inner);
            while inner.custody.get_custody(by_id).is_some_and(|rec| {
                op.custody_token() == Some(rec.token)
                    && rec.owner == crate::custody::CustodyOwner::Reaper
                    && matches!(rec.phase, crate::custody::CustodyPhase::Closing { .. })
            }) {
                inner = self.cv.wait(inner).unwrap_or_else(|e| e.into_inner());
            }
            // 終態才是關閉結果；closer 在解鎖後才發布 close_failed 旗標，不能在該窗口把失敗結算成成功。
            // 原錯誤與一次告警已由帳本結算負責，不再經 mark_close_failed 登記待告警錯誤。
            if op.custody_token().is_some_and(|token| {
                matches!(
                    inner
                        .custody
                        .terminals
                        .get(&token)
                        .map(|terminal| &terminal.handle),
                    Some(crate::custody::TerminalHandle::Failed { .. })
                )
            }) {
                op.close_failed.store(true, Ordering::SeqCst);
            }
        }
        if let Some(receipt) = close_receipt.as_ref().filter(|receipt| !receipt.closed) {
            // 呼叫端直接帶入的失敗回條（未經 `close_parts`）同樣留下錯誤內容並登記未確認關閉。
            op.mark_close_failed(close_error_text(receipt));
        }
        // Python `_finish_attach_op`（`session_manager.py:4322-4332`）：關閉失敗先以 by_id 與例外告警，
        // 再保留阻擋；每次失敗的關閉只告警一次（Rust 的 handle 只關閉一次）。`close_error` 只隨 `close_failed`
        // 一起寫入，告警與否不影響下方的保留判定。
        let close_error = lock(&op.close_error).take();
        #[cfg(feature = "test-fakes")]
        {
            let hook = {
                let mut slot = lock(&self.finish_attach_op_pre_lock_hook);
                match slot.as_ref() {
                    Some((key, _)) if key == by_id => slot.take().map(|(_, hook)| hook),
                    _ => None,
                }
            };
            if let Some(hook) = hook {
                hook();
            }
        }
        let mut inner = lock(&self.inner);
        if op.close_failed.load(Ordering::SeqCst) {
            self.unconfirmed_closes.insert(by_id);
            let err = close_error
                .clone()
                .or_else(|| {
                    inner.custody.get_custody(by_id).and_then(|rec| {
                        if let crate::custody::CustodyPhase::CloseFailed { error } = &rec.phase {
                            Some(error.clone())
                        } else {
                            None
                        }
                    })
                })
                .unwrap_or_else(|| "close unconfirmed".into());
            let terminal = crate::custody::Terminal {
                handle: crate::custody::TerminalHandle::Failed { error: err.clone() },
                evidence: crate::custody::TerminalEvidence::Complete,
            };
            if let Some(token) = op.custody_token() {
                if !inner.custody.terminals.contains_key(&token) {
                    inner.custody.settle_close(token, terminal.clone());
                }
            }
            // Reaper 已持有本 token 的失敗終態，阻擋由帳本承擔；結束已完成的 attach 作業。
            let reaper_settled = inner.custody.get_custody(by_id).is_some_and(|rec| {
                op.custody_token() == Some(rec.token)
                    && rec.owner == crate::custody::CustodyOwner::Reaper
                    && matches!(rec.phase, crate::custody::CustodyPhase::CloseFailed { .. })
            });
            if reaper_settled
                && inner
                    .inflight
                    .get(by_id)
                    .is_some_and(|current| Arc::ptr_eq(&current.cancelled, &op.cancelled))
            {
                inner.inflight.remove(by_id);
            }
            let watch = Self::settle_release_watch_locked(&mut inner, op, false, Some(err));
            drop(inner);
            if close_error.is_some() {
                self.report_custody_terminal(
                    by_id,
                    op.custody_token().unwrap_or(op.token),
                    &terminal,
                );
            }
            self.cv.notify_all();
            Self::notify_release_watch(watch);
            return false;
        }
        // 作業自帳本認領（C1′ 續行、佔位開埠）的 handle 已由作業自己確認關閉（`close_parts` closed:true）：結算仍為
        // `Taken` 的該紀錄（C3；審查 P8-6a679fb-1）。handle 已交給 session（交接列、出生即接管）者紀錄不是本作業的
        // `Taken`，由接手方結算。
        if let Some(token) = op.custody_token() {
            if op.handle_closed.load(Ordering::SeqCst) {
                inner
                    .custody
                    .settle_taken_close(by_id, token, closed_terminal());
            }
        }
        if inner
            .inflight
            .get(by_id)
            .is_some_and(|current| Arc::ptr_eq(&current.cancelled, &op.cancelled))
        {
            inner.inflight.remove(by_id);
            let respawn = op.wants_respawn();
            let mut external_abort = None;
            if let Some(rec) = inner
                .custody
                .custody
                .get(by_id)
                .filter(|rec| op.custody_token() == Some(rec.token))
            {
                // W6 的紀錄（owner＝session、taker＝worker）在 worker 異常結束時仍是 Opening：以 NoHandle 結算並通知
                // 該 session 結束外部 attach（停止在等它的終態時亦一併收斂；設計 C2 持有者須回報終態）。
                // 其他 Opening 都由 session 自己的開埠工作登記（worker 送出 `DeviceAttached` 之後、收尾之前就可能登記），
                // 由登記者結算；在此移除會讓開埠成功後無從接手，埠被關閉、session 停在 DETACHED。
                if let (
                    crate::custody::CustodyOwner::Session { actor },
                    crate::custody::CustodyPhase::Opening {
                        taker: crate::custody::CustodyTaker::Worker(_),
                    },
                ) = (&rec.owner, &rec.phase)
                {
                    external_abort = inner
                        .sessions
                        .values()
                        .find(|entry| entry.actor_id == *actor)
                        .map(|entry| (entry.sid.clone(), rec.token));
                    let token = rec.token;
                    inner.custody.settle_close(
                        token,
                        crate::custody::Terminal {
                            handle: crate::custody::TerminalHandle::NoHandle,
                            evidence: crate::custody::TerminalEvidence::Complete,
                        },
                    );
                }
            }
            let watch = Self::settle_release_watch_locked(&mut inner, op, true, None);
            drop(inner);
            self.cv.notify_all();
            Self::notify_release_watch(watch);
            if let Some((sid, token)) = external_abort {
                self.notify_external_terminal(&sid, token, true, None);
            }
            return respawn;
        }
        // 作業已不在在途表（被其他流程移出）：handle 已由本作業關閉或交出，等待者照成功結算。
        let watch = Self::settle_release_watch_locked(&mut inner, op, true, None);
        drop(inner);
        self.cv.notify_all();
        Self::notify_release_watch(watch);
        false
    }

    /// 鎖內退休佔位（呼叫端已驗證，見 `ManagerExec::retire_placeholder`）；回傳已移出索引的佔位 entry。
    /// Python `_retire_released_placeholder_locked`（`origin/main:sw_core/session_manager.py:3640-3653`）與
    /// `_pending_com[by_id] = com`（`:3606`、`:3548`）：之後的存檔失敗不回滾（`:3633`、`:3556`）。
    fn retire_released_placeholder_locked(
        inner: &mut Inner,
        sid: &str,
        by_id: &str,
    ) -> Option<Entry> {
        let valid = inner
            .sessions
            .get(sid)
            .is_some_and(|entry| entry.released_placeholder && entry.profile.device_by_id == by_id);
        if !valid {
            return None;
        }
        let entry = inner.sessions.shift_remove(sid).expect("已驗證佔位 entry");
        inner
            .pending_com
            .insert(by_id.to_string(), entry.profile.com.clone());
        inner.probe_paths.remove(sid);
        inner.interactive.retain(|_, owner| owner != sid);
        Some(entry)
    }

    /// 持久化移除舊佔位的 released、binding 與 aliases，保留 pin／detected。記憶體 model 先套用再存檔；存檔失敗
    /// 不還原（Python `_retire_released_placeholder_locked` 已改記憶體，`_save_state()` 例外不回滾，
    /// `origin/main:sw_core/session_manager.py:3640-3653`、`:1445-1471`），下一次成功存檔即寫入退休結果。
    fn persist_placeholder_retirement(&self, sid: &str) -> Result<(), PyErr> {
        let old_sid = sid.to_string();
        let (tx, rx) = crossbeam_channel::bounded(1);
        let mut model = lock(&self.model);
        {
            model.apply(StateDelta::Unreleased {
                sid: old_sid.clone(),
            });
            model.apply(StateDelta::Binding {
                sid: old_sid.clone(),
                by_id: None,
            });
            let old_aliases: Vec<String> = model
                .snapshot()
                .aliases
                .into_iter()
                .filter(|(_, row)| {
                    row.get("session_id").and_then(PyValue::as_str) == Some(old_sid.as_str())
                })
                .map(|(alias, _)| alias)
                .collect();
            for alias in old_aliases {
                model.apply(StateDelta::AliasSet { alias, row: None });
            }
        }
        self.store.commit(model.snapshot(), tx);
        let result = rx.recv().unwrap_or_else(|_| {
            Err(PalError::plain(
                PalErrorKind::BrokenPipe,
                "state store 已停止",
            ))
        });
        result.map_err(|error| commit_error(&error))
    }

    /// `_attach_by_id_dynamic`：pin > sticky > detect > fallback；PROBE 與正式 bridge 共用同一預開 handle。
    fn attach_dynamic(self: &Arc<Self>, by_id: &str, op: &AttachOp) {
        let catalog = self.attach_catalog(op);
        let Some(real) = lock(&self.inner).device_path(by_id).map(str::to_string) else {
            return;
        };
        let snap = self.model_snapshot();
        let mut tpl: Option<ProfileTemplate> = None;
        let mut source = "";
        if let Some(t) = snap
            .profile_pins
            .get(by_id)
            .and_then(|p| catalog.load.templates.iter().find(|t| &t.profile_name == p).cloned())
        {
            tpl = Some(t);
            source = "pin";
        }
        if tpl.is_none() {
            if let Some(t) = snap
                .profile_detected
                .get(by_id)
                .and_then(|p| catalog.load.templates.iter().find(|t| &t.profile_name == p).cloned())
            {
                tpl = Some(t);
                source = "sticky";
            }
        }
        let from_ledger = {
            let mut inner = lock(&self.inner);
            inner
                .custody
                .custody
                .get_mut(by_id)
                .and_then(|rec| match &mut rec.phase {
                    crate::custody::CustodyPhase::Held { parts } => {
                        parts.take().map(|p| {
                            rec.phase = crate::custody::CustodyPhase::Taken {
                                taker: crate::custody::CustodyTaker::Worker(
                                    "attach_dynamic".into(),
                                ),
                            };
                            // 作業之後自行關閉時（`close_parts`）由 `finish_attach_op` 結算此 token（C3）。
                            op.set_custody_token(rec.token);
                            p
                        })
                    }
                    _ => None,
                })
        };
        let mut parts = match from_ledger {
            Some(p) => p,
            None => match op.take_preopened() {
                Some(pre) if pre.real_path == real => pre.parts,
                Some(pre) => {
                    let _ = op.close_parts(pre.parts);
                    return;
                }
                None => {
                    let handle = match self.gated_open(by_id, &real, op) {
                        None => return,
                        Some(Ok(h)) => h,
                        Some(Err(e)) => {
                            self.record_dynamic_open_failure(
                                by_id,
                                &real,
                                &e,
                                tpl.as_ref(),
                                source,
                                op,
                            );
                            return;
                        }
                    };
                    HandleParts::split(handle)
                }
            },
        };
        if !self.still_valid(by_id, &real, op) {
            // 已越過 gate、open 返回時已 stopping／取消：立即關閉（零 TX）。
            let _ = op.close_parts(parts);
            return;
        }
        let mut detect_bootloader = None;
        if tpl.is_none() {
            let (detected, bootloader) = self.detect_template(op, &mut parts);
            if let Some(t) = detected {
                tpl = Some(t);
                source = "detected";
            }
            detect_bootloader = bootloader;
        }
        if tpl.is_none() {
            tpl = catalog.load.templates.iter().find(|t| t.platform == "passthrough" && !t.command_capable()).or_else(|| catalog.load.templates.iter().find(|t| t.platform == "passthrough")).cloned();
            source = "fallback";
        }
        let Some(tpl) = tpl else {
            // 無任何可用模板：未交接的 PROBE handle 關閉（`_discard_preopened_port`）。
            let _ = op.close_parts(parts);
            return;
        };
        let mut parts = Some(parts);
        let actor = {
            let mut inner = lock(&self.inner);
            let valid = self.catalog_current(op) && !inner.stopping
                && !op.cancelled.load(Ordering::SeqCst)
                && inner.device_path(by_id) == Some(real.as_str())
                && inner.sessions.len() < self.catalog().max_sessions
                && inner.session_by_id(by_id).is_none();
            if valid {
                // handle 自帳本認領而來（佔位開埠、parked 續行）者帶原 token，出生即接管時沿用同一紀錄（C1′）。
                let custody = op.custody_token().filter(|token| {
                    inner
                        .custody
                        .get_custody(by_id)
                        .is_some_and(|rec| rec.token == *token)
                });
                let preopened = parts.take().map(|parts| match custody {
                    Some(token) => Preopened::claimed(real.clone(), parts, token),
                    None => Preopened::new(real.clone(), parts),
                });
                let sid = self.session_from_template_locked(
                    &mut inner,
                    &tpl,
                    by_id,
                    source,
                    None,
                    preopened,
                    detect_bootloader.take(),
                );
                if let Some(sid) = sid {
                    inner.probe_paths.insert(sid.clone(), real.clone());
                    let born = inner.sessions.get(&sid).is_some_and(|entry| {
                        inner.custody.get_custody(by_id).is_some_and(|rec| {
                            rec.owner
                                == crate::custody::CustodyOwner::Session {
                                    actor: entry.actor_id,
                                }
                        })
                    });
                    inner.sessions.get(&sid).map(|e| (e.actor.clone(), born))
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(parts) = parts {
            let _ = op.close_parts(parts);
        }
        // 出生即接管的 session 以啟動效果 `ClaimCustody` 開埠；未能登記帳本（理論上不會發生）者照舊送 `DeviceAttached`。
        if let Some((actor, false)) = actor {
            let _ = actor.control.send(ControlEvent::DeviceAttached {
                by_id: by_id.to_string(),
                real_path: real,
            });
        }
    }

    /// `_record_dynamic_open_failure`：動態開埠失敗保留可診斷的 DETACHED session。
    fn record_dynamic_open_failure(
        self: &Arc<Self>,
        by_id: &str,
        real: &str,
        err: &OpenError,
        tpl: Option<&ProfileTemplate>,
        source: &str,
        op: &AttachOp,
    ) {
        if self.released_by_ids().contains(by_id) {
            return;
        }
        let mut inner = lock(&self.inner);
        if !self.catalog_current(op) || inner.stopping
            || inner.device_path(by_id) != Some(real)
            || inner.session_by_id(by_id).is_some()
            || inner.sessions.len() >= self.catalog().max_sessions
        {
            return;
        }
        let (selected, src) = match tpl {
            Some(t) => (Some(t.clone()), source),
            None => (self.default_passthrough_template(), "fallback"),
        };
        let Some(selected) = selected else {
            return;
        };
        self.session_from_template_locked(
            &mut inner,
            &selected,
            by_id,
            src,
            Some(format!("ATTACH_FAILED:{}", open_error_class(err))),
            None,
            None,
        );
    }

    /// PROBE bridge 的 `send`：經 TxWriter／Fence（單一寫入者、OS 提交於 Fence 鎖內重驗），TX WAL 由 TxWriter 以
    /// `com=PROBE` 寫入（Python PROBE bridge 的 send 同樣走 TX gate 與 WAL）。writer 於送出後原樣交回 `parts`，
    /// 維持 #51「PROBE 與正式 bridge 共用同一預開 handle」。自動 TX（`LoginProbe` 類）：WAL 不健康時由 Fence 拒絕、零 TX。
    /// 回傳是否完整送出（Python `send_command` 未拋例外；被拒或未完整時 `detect_template` 的呼叫端視為偵測失敗）。
    ///
    /// Fence 與 CancelToken 屬於所在 attach 作業（`AttachOp::probe_fence`／`probe_cancel`），shutdown、release、bind
    /// 與裝置改指經 `AttachOp::cancel()` 撤銷；凍結只會由取消者設定，這裡不得解凍（wp510 第三次整包審查 High）。
    fn probe_send(&self, op: &AttachOp, parts: &mut HandleParts, payload: &[u8]) -> bool {
        let fence = op.probe_fence.clone();
        let frozen = self.probe_tx_frozen.load(Ordering::SeqCst);
        let wal_unhealthy = self.fanout.current();
        fence.with(|f| {
            f.active_epoch = Some(0);
            // Python `_register_probe_bridge` 拒絕已取消作業：取消旗標在 fence 鎖內再讀一次。
            f.frozen = f.frozen || frozen || op.cancelled.load(Ordering::SeqCst);
            f.wal_unhealthy = wal_unhealthy;
        });
        // P8 Task 14：登記與讀取交接凍結在同一把鎖內（見 `HandoffProbes`）。
        {
            let mut probes = lock(&self.handoff_probes);
            probes.live.push(fence.clone());
            if self.probe_tx_frozen.load(Ordering::SeqCst) {
                fence.with(|f| f.frozen = true);
            }
            if probes.frozen {
                fence.with(|f| f.handoff_frozen = true);
            }
        }
        let registered = fence.clone();
        // sol-backfill p5 #6：比照 session fence 向全域 fanout 註冊——快照讀取之後才發布的 unhealthy 也會送達；
        // 註冊協定與通知串行化，取得的必為最新狀態（Python 於送出時才讀共用 WAL unhealthy）。
        self.fanout.register(fence.clone());
        #[cfg(feature = "test-fakes")]
        {
            let hook = lock(&self.probe_pre_submit_hook).clone();
            if let Some(hook) = hook {
                hook();
            }
        }
        let writer = std::mem::replace(&mut parts.writer, Box::new(DetachedWriter));
        let (control_tx, _control_rx) = crate::mailbox::control_channel_unbounded();
        let cancel = CancelToken::new(parts.waker.clone());
        {
            // 先登錄再重讀旗標：取消者若早於登錄，這裡自行取消；晚於登錄則由 `AttachOp::cancel()` 取消。
            let mut slot = lock(&op.probe_cancel);
            *slot = Some(cancel.clone());
            if op.cancelled.load(Ordering::SeqCst) {
                cancel.cancel();
            }
        }
        let (handle, stop, join) = spawn_tx_writer(
            PROBE_COM.to_string(),
            writer,
            cancel,
            fence,
            self.wal.clone(),
            TxWriterContext {
                rx: crate::uart_bridge::RxShared::new(1, 0),
                epoch: 0,
                control: control_tx,
                clock: self.clock.clone(),
            },
        );
        let (reply_tx, reply_rx) = crossbeam_channel::bounded(1);
        let job = TxJob {
            permit: TxPermit {
                op_id: OpId(1),
                epoch: 0,
                owner_gen: 0,
                fsm_gen: 0,
                class: TxClass::LoginProbe,
                source: "system".to_string(),
                cmd_id: None,
                log: true,
                secret_tx: None,
                input_epoch: None,
                replay_hold: None,
                probe_id: None,
            },
            payload: payload.to_vec(),
            reply: reply_tx,
            aggregate: None,
        };
        let sent = handle.jobs.send(job).is_ok()
            && handle.wait_report(&reply_rx).is_some_and(|report| {
                matches!(report.result.outcome, TxOutcome::Completed(n) if n >= payload.len())
            });
        stop.send();
        if let Ok((writer, _ledger)) = join.join() {
            parts.writer = writer;
        }
        *lock(&op.probe_cancel) = None;
        lock(&self.handoff_probes)
            .live
            .retain(|f| !Arc::ptr_eq(f, &registered));
        sent
    }

    /// `detect_template`：送 `\n`、等待 3.0 s（Clock）、以 RX 快照依序比對候選模板的 prompt（再以 login regex 備選）。
    /// 候選排除 passthrough 與 `console_unlock_env`（Python `detect_template`）。RX／TX 以 `com=PROBE` 寫 WAL。
    ///
    /// issue 326（BC-37 U4）：尾行是任一候選 template 的 bootloader 尾行時不選任何 template，第二個值回傳命中的樣式。
    fn detect_template(
        &self,
        op: &AttachOp,
        parts: &mut HandleParts,
    ) -> (Option<ProfileTemplate>, Option<String>) {
        let mut buf = vec![0u8; 8192];
        // `clear_rx_buffer`：丟棄開埠後已到的舊資料（仍寫 WAL）。
        let _ = self.probe_drain(parts, &mut buf);
        if !self.probe_send(op, parts, b"\n") {
            // Python：`send_command("")` 拋例外 → 呼叫端 `except: detected = None`，不睡、不比對（審查 F71）。
            return (None, None);
        }
        self.clock.sleep(DETECT_PROBE);
        let bytes = self.probe_drain(parts, &mut buf);
        let raw = String::from_utf8_lossy(&bytes);
        // `login_fsm.detect_template`：只略過 passthrough 與 console_unlock_env（P7 Task 3 退役 Slice 2.1 能力閘，
        // post_login_cmd 模板恢復為候選）。
        let catalog = self.attach_catalog(op);
        let candidates = || {
            catalog.load.templates
                .iter()
                .zip(&catalog.patterns)
                .filter(|(tpl, _)| {
                    tpl.platform != "passthrough"
                        && !tpl
                            .console_unlock_env
                            .as_deref()
                            .is_some_and(|v| !v.is_empty())
                })
        };
        if let Some(matched) = candidates().find_map(|(_, patterns)| {
            crate::quiet_gate::bootloader_tail(&raw, patterns.bootloader_or_fallback())
        }) {
            return (None, Some(matched));
        }
        let snapshot = clean_text(&raw);
        let mut login_candidate: Option<ProfileTemplate> = None;
        for (tpl, patterns) in candidates() {
            match patterns.prompt.search_ok(&snapshot) {
                Some(true) => return (Some(tpl.clone()), None),
                Some(false) => {}
                None => continue,
            }
            if login_candidate.is_none() && patterns.login.search_ok(&snapshot) == Some(true) {
                login_candidate = Some(tpl.clone());
            }
        }
        (login_candidate, None)
    }

    /// 讀完目前可讀的 PROBE RX（零等待），逐塊寫 WAL（com=PROBE），回傳讀到的位元組。
    fn probe_drain(&self, parts: &mut HandleParts, buf: &mut [u8]) -> Vec<u8> {
        let mut out = Vec::new();
        while let Ok(ReadOutcome::Data(n)) = parts.reader.read(buf, Some(Duration::ZERO)) {
            if n == 0 {
                break;
            }
            let data = &buf[..n.min(buf.len())];
            let _ = self.wal.append(WalAppendReq {
                com: PROBE_COM,
                dir: "RX",
                source: "device",
                payload: data,
                cmd_id: None,
                loss_flag: false,
                meta: None,
            });
            out.extend_from_slice(data);
        }
        out
    }

    /// 既有 session 重新 attach 前的 profile 再解析（#181 `_reresolve_profile_on_reattach`）。
    fn reattach_existing(self: &Arc<Self>, sid: &str, by_id: &str, op: &AttachOp) {
        let catalog = self.attach_catalog(op);
        // 0.5.3 收斂（Q6 優先於 Q5，與 V053-decd40e-3 同型）：作業已被取消就不再代為通知。改指不得自動開新路徑；拔除後的插回
        // 與之後的再解析要求由收尾重起的作業處理；release、改綁、shutdown 由各自的停止收尾。
        if op.cancelled.load(Ordering::SeqCst) {
            return;
        }
        if lock(&self.inner)
            .sessions
            .get(sid)
            .is_some_and(|e| e.released_placeholder)
        {
            return;
        }
        let Some(public) = self.session_public(sid) else {
            return;
        };
        let state = str_of(&public, "state").unwrap_or_default();
        if state == "RELEASED" || (!op.catalog_retry.load(Ordering::SeqCst) && self.released_by_ids().contains(by_id)) {
            return;
        }
        // 先取用再讀 `after_clear`（`spawn_attach_with` 以相反順序寫入）：同時到達的要求至少由其中一方處理。
        op.reattach_waiting.store(false, Ordering::SeqCst);
        if state != "DETACHED" && !(op.after_clear.load(Ordering::SeqCst) && state == "ATTACHING") {
            // 已有 bridge（或 attach／drain 進行中）：不再解析（再開 PROBE 會 two-reader），交給 actor 判斷。
            // clear 收尾的 ATTACHING 尚未開埠（bridge 已關），與 Python `_attach_by_id` 同樣先再解析。
            self.send_attached(by_id);
            return;
        }
        // 只有這次離線套用更新 self-test 的建議快照；reload 不觸碰現有連線。
        let updated = self.request(sid, SessionRequest::SetSuggestionTemplates {
            templates: Arc::new(catalog.load.templates.clone()),
        }, QUERY_TIMEOUT);
        if !updated.as_ref().is_ok_and(is_ok) { return; }
        let (source, cur_name) = {
            let inner = lock(&self.inner);
            match inner.sessions.get(sid) {
                Some(e) => (
                    e.profile_source.clone(),
                    e.profile.template.profile_name.clone(),
                ),
                None => return,
            }
        };
        if source == "yaml-target" {
            if let Some(target) = catalog.load.profiles.iter().find(|p| {
                let inner = lock(&self.inner);
                inner.sessions.get(sid).is_some_and(|e| p.com == e.profile.com
                    && (p.device_by_id == e.profile.device_by_id || inner.devices.values().any(|info| {
                        let names = device_names(info);
                        names.contains(&p.device_by_id.as_str()) && names.contains(&e.profile.device_by_id.as_str())
                    })))
            }) {
                if !self.catalog_current(op) { return; }
                if self.rematerialize(sid, &target.template, "yaml-target", catalog.generation, Some(target)).is_none() { self.catalog_current(op); return; }
            }
            self.mark_profile_generation(sid, catalog.generation);
            // BC-34 H6：開埠前改用宣告值；未受理時照目前名稱接上，override 留到下一次。
            let switched = (!op.cancelled.load(Ordering::SeqCst) && !op.catalog_retry.load(Ordering::SeqCst))
                .then(|| self.switch_to_declared(sid))
                .flatten();
            self.send_attached(switched.as_deref().unwrap_or(by_id));
            return;
        }
        let pins = self.model_snapshot().profile_pins;
        if let Some(pinned) = pins.get(by_id).and_then(|p| catalog.load.templates.iter().find(|t| &t.profile_name == p).cloned()) {
            // 可解析的 pin 為最高優先：改用它並繞過偵測（契約即「繞過偵測」）。
            if pinned.profile_name != cur_name || lock(&self.inner).sessions.get(sid).is_some_and(|e| e.io.profile_generation.load(Ordering::SeqCst) != catalog.generation) {
                if self.rematerialize(sid, &pinned, "pin", catalog.generation, None).is_none() { self.catalog_current(op); return; }
            }
            self.mark_profile_generation(sid, catalog.generation);
            self.send_attached(by_id);
            return;
        }
        // 無法解析的 pin 視同無 pin；只有 fallback 再給一次偵測機會（boot quiet 中不偵測，#130）。
        let quiet = !matches!(
            public.get("boot_quiet_remaining_s"),
            Some(PyValue::Null) | None
        );
        if source != "fallback" || catalog.load.templates.is_empty() || quiet {
            self.mark_profile_generation(sid, catalog.generation);
            self.send_attached(by_id);
            return;
        }
        let Some(real) = lock(&self.inner).device_path(by_id).map(str::to_string) else {
            return;
        };
        // W6 外部 attach（設計 §3.1.4 W6）：先以預配 token 同步送 `BeginExternalAttach`，actor 記下 token 後才登記帳本紀錄
        // （C7）與開埠；被拒（RELEASED、有停止、凍結、狀態不會開埠）就結束、不開埠（Python `_preopen_auto_attach_port`
        // 回 None，`origin/main:sw_core/session_manager.py:4159-4176`）。
        let token = lock(&self.inner).custody.alloc_token();
        if !self.begin_external_attach(sid, by_id, token, &real) {
            return;
        }
        // 0.5.3 收斂（V053-decd40e-4）：受理前到達的再解析要求由這次外部 attach 消耗；受理之後才到的要求仍留著，收尾時
        // 重起作業（`finish_worker_op`）。不再以單調的「已受理」旗標壓掉之後的要求。
        op.reattach_waiting.store(false, Ordering::SeqCst);
        #[cfg(feature = "test-fakes")]
        {
            let hook = {
                let mut slot = lock(&self.external_attach_pre_register_hook);
                match slot.as_ref() {
                    Some((key, _)) if key == by_id => slot.take().map(|(_, hook)| hook),
                    _ => None,
                }
            };
            if let Some(hook) = hook {
                hook();
            }
        }
        // 第 2 步：登記 `Opening{Worker}`、owner＝本 session（Python 作業登記於 `_attach_ops`、`session_id` 為該 session，
        // `:4185-4191`）；有 tombstone（停止者先到）就中止。
        let registered = {
            let mut inner = lock(&self.inner);
            let actor = inner.actor_id(sid);
            if op.cancelled.load(Ordering::SeqCst) {
                Err(crate::custody::CustodyRegisterError::Tombstoned)
            } else if let Some(actor) = actor {
                inner
                    .custody
                    .register_with_token(
                        by_id,
                        token,
                        &real,
                        crate::custody::CustodyOwner::Session { actor },
                        crate::custody::CustodyTaker::Worker(format!("attach-{}", op.token)),
                    )
                    .map(|()| actor)
            } else {
                Err(crate::custody::CustodyRegisterError::Tombstoned)
            }
        };
        let Ok(actor_id) = registered else {
            self.abort_external_attach(sid, by_id, token, None);
            return;
        };
        op.set_custody_token(token);
        if !self.external_still_valid(by_id, &real, op, token) {
            self.abort_external_attach(sid, by_id, token, None);
            return;
        }
        let opened = self.serial.open_exclusive_cancellable(
            &DevicePath(real.clone()),
            &serial_config(&UartProfile::default()),
            &|| !self.external_still_valid(by_id, &real, op, token),
        );
        let handle = match opened {
            Ok(h) => h,
            Err(_) => {
                // 開埠失敗：紀錄以 NoHandle 結算、actor 結束外部 attach，再交 actor 的正式 attach 路徑回報（ATTACH_FAILED:*）。
                // 0.5.3 收斂（V053-decd40e-3；issue 384、BC-40）：作業已被改指、拔除、release 或 shutdown 取消（舊節點因改指
                // 消失時開埠正常會失敗）就不補送 `DeviceAttached`：改指不得自動開新路徑，拔除後插回由 `op.respawn` 在
                // `finish_worker_op_and_respawn` 統一接回。
                self.abort_external_attach(sid, by_id, token, None);
                if self.still_valid(by_id, &real, op) {
                    self.send_attached(by_id);
                }
                return;
            }
        };
        let mut parts = HandleParts::split(handle);
        // 開埠返回後的檢查點：release／bind／shutdown／拔除已寫入取消就關閉而不 PROBE（Python 開埠返回見 `cancelled` 即
        // `_finish_attach_op`，`:4216-4245`；設計 C5：`Opening` 由持有者在下一個檢查點關閉）。
        if !self.external_still_valid(by_id, &real, op, token) {
            self.abort_external_attach(sid, by_id, token, Some(parts));
            return;
        }
        // issue 326：再偵測看到 bootloader 尾行時同樣不選 template（維持 fallback）。
        let (detected, _) = self.detect_template(op, &mut parts);
        if !self.external_still_valid(by_id, &real, op, token) {
            self.abort_external_attach(sid, by_id, token, Some(parts));
            return;
        }
        let mut detection_window = PendingDetectionGuard(
            lock(&self.inner).sessions.get(sid).map(|e| e.io.clone()),
        );
        let mut sid_now = sid.to_string();
        if let Some(t) = detected {
            // M3：命中看來源、內容及世代；同名 fallback 命中也必須完成重物化。
            let needs_materialize = lock(&self.inner).sessions.get(sid).is_some_and(|e| {
                e.profile_source != "detected" || e.profile.template != t
                    || e.io.profile_generation.load(Ordering::SeqCst) != catalog.generation
            });
            if needs_materialize {
                match self.rematerialize(sid, &t, "detected", catalog.generation, None) {
                    Some(new_sid) => sid_now = new_sid,
                    None => {
                        self.catalog_current(op);
                        self.abort_external_attach(sid, by_id, token, Some(parts));
                        return;
                    }
                }
            }
            self.mark_profile_generation(&sid_now, catalog.generation);
        } else {
            // 未命中才保留 fallback；與命中但重物化失敗的路徑分開。
            self.mark_profile_generation(sid, catalog.generation);
        }
        // 第 3 步：鎖內存回 `Held{Session}`，以不變的 ActorId 寫入 owner，再 `try_send CustodyOffer`；送不出去（Full）
        // 由 actor 的 `CustodyPoll` 補收，actor 已結束（Disconnected）就由此關閉並結算（設計 §3.1.5）。Python 再偵測不寫
        // sticky（`_maybe_persist_sticky` 只在動態 attach；審查 F65）。
        #[cfg(all(test, feature = "test-fakes"))]
        {
            let hook = lock(&self.reattach_pre_offer_hook).take();
            if let Some(hook) = hook {
                hook();
            }
        }
        let offered = {
            let mut inner = lock(&self.inner);
            let actor = inner
                .sessions
                .get(&sid_now)
                .map(|entry| (entry.actor_id, entry.actor.control.clone()));
            let cancelled = op.cancelled.load(Ordering::SeqCst);
            match (inner.custody.custody.get_mut(by_id), actor) {
                (Some(rec), Some((target_actor, actor)))
                    if target_actor == actor_id
                        && rec.token == token
                        && rec.cancel.is_none()
                        && !cancelled
                        && matches!(rec.phase, crate::custody::CustodyPhase::Opening { .. }) =>
                {
                    rec.phase = crate::custody::CustodyPhase::Held { parts: Some(parts) };
                    rec.owner = crate::custody::CustodyOwner::Session { actor: actor_id };
                    Ok(actor.try_send(ControlEvent::CustodyOffer { token }))
                }
                _ => Err(parts),
            }
        };
        match offered {
            Ok(Ok(())) | Ok(Err(crossbeam_channel::TrySendError::Full(_))) => {
                // actor 已接受（或將由 PollCustody 補收）；關閉責任交給開埠工作／停止／actor 結束。
                detection_window.0.take();
            }
            Ok(Err(crossbeam_channel::TrySendError::Disconnected(_))) => {
                self.close_unoffered_custody(by_id, token);
            }
            Err(parts) => self.abort_external_attach(&sid_now, by_id, token, Some(parts)),
        }
    }

    /// W6 第 1 步（設計 §3.1.4）：在鎖外同步送 `BeginExternalAttach`，回傳 actor 是否接受。請求失敗（逾時、actor 已結束）
    /// 時寫入 tombstone 並通知 actor 結束外部 attach：逾時的請求仍可能被 actor 處理而接受，tombstone 讓之後的 `CustodyPoll`
    /// 以 NoHandle 收尾，不會一直等 offer。
    fn begin_external_attach(&self, sid: &str, by_id: &str, token: u64, real_path: &str) -> bool {
        let reply = self.request(
            sid,
            SessionRequest::BeginExternalAttach {
                token,
                by_id: by_id.to_string(),
                real_path: real_path.to_string(),
            },
            QUERY_TIMEOUT,
        );
        match reply {
            Ok(reply) => is_ok(&reply),
            Err(_) => {
                lock(&self.inner).custody.tombstones.insert(token);
                self.notify_external_terminal(sid, token, true, None);
                false
            }
        }
    }

    /// W6 檢查點：未 stopping、作業未取消、by_id 無未確認關閉、裝置路徑未變，且帳本紀錄仍是本 token、未被停止者寫入取消
    /// （release、bind、shutdown、改指的 `ClaimForStop`；設計 C5）。
    fn external_still_valid(&self, by_id: &str, real: &str, op: &AttachOp, token: u64) -> bool {
        self.still_valid(by_id, real, op)
            && lock(&self.inner)
                .custody
                .get_custody(by_id)
                .is_some_and(|rec| rec.token == token && rec.cancel.is_none())
    }

    /// W6 中止（未交出 handle）：持有 handle 者關閉並依回條結算（closed:false 依 D1 iii 轉 CloseFailed、登記未確認關閉）；
    /// 沒有 handle 者以 NoHandle 結算（紀錄未登記時寫入 tombstone）。兩者都以 `CustodyTerminal` 通知 actor：停止在等的是
    /// 該紀錄的終態（release、bind 的等待），或外部 attach 仍在等 offer（就此結束）。
    fn abort_external_attach(
        &self,
        sid: &str,
        by_id: &str,
        token: u64,
        parts: Option<HandleParts>,
    ) {
        let notify = self.actor_of(sid).map(|actor| actor.control.clone());
        if let Some(parts) = parts {
            let receipt = parts.close();
            match notify {
                Some(notify) => self.finish_custody_close(by_id, token, receipt, Some(notify)),
                None => self.finish_custody_close(by_id, token, receipt, None),
            }
            return;
        }
        {
            let mut inner = lock(&self.inner);
            if inner.custody.get_custody(by_id).is_some_and(|rec| {
                rec.token == token
                    && matches!(rec.phase, crate::custody::CustodyPhase::Opening { .. })
            }) {
                inner.custody.settle_close(
                    token,
                    crate::custody::Terminal {
                        handle: crate::custody::TerminalHandle::NoHandle,
                        evidence: crate::custody::TerminalEvidence::Complete,
                    },
                );
            } else {
                inner.custody.tombstones.insert(token);
            }
        }
        self.cv.notify_all();
        self.notify_external_terminal(sid, token, true, None);
    }

    /// 以 `CustodyTerminal` 通知 session 的 actor（鎖外、阻塞送；actor 已結束則略過）。
    fn notify_external_terminal(&self, sid: &str, token: u64, closed: bool, error: Option<String>) {
        if let Some(actor) = self.actor_of(sid) {
            let _ = actor.control.send(ControlEvent::CustodyTerminal {
                token,
                closed,
                error,
            });
        }
    }

    /// 設計 §3.1.4 W6 第 4 步：既有 session 接手 parked。以 parked 紀錄的既有 token 送 `BeginExternalAttach`，被接受後才
    /// `claim_parked`（同 token，owner 改為該 session，handle 存回 `Held{Session}`，parked 作業移出在途表），再
    /// `try_send CustodyOffer`（送不出去時由 actor 的 `CustodyPoll` 補收）。請求未被接受時不認領，紀錄維持 Parked
    /// （Python `_attach_by_id` 自 `_preopened_ports` 取走作業以同一 handle 續行，`origin/main:sw_core/session_manager.py:4852-4854`）。
    fn offer_parked_to_session(self: &Arc<Self>, sid: &str, by_id: &str, token: u64, real: &str) {
        if !self.begin_external_attach(sid, by_id, token, real) {
            return;
        }
        enum Outcome {
            /// 已存回 `Held{Session}` 並 `try_send CustodyOffer`；`disconnected`＝actor 已結束（Full 由 `CustodyPoll` 補收）。
            Offered { disconnected: bool },
            /// 紀錄已在他人關閉中：關閉者確認後通知（`finish_custody_close` 依 by_id 找到本 session）。
            Closing,
            /// 紀錄已不可認領（已結算、CloseFailed 或已非 parked）：通知 actor 結束外部 attach。
            Abort { closed: bool, error: Option<String> },
        }
        let outcome = {
            let mut inner = lock(&self.inner);
            let parked_op = inner
                .inflight
                .get(by_id)
                .is_some_and(|op| op.token == token && op.parked.load(Ordering::SeqCst));
            let actor = inner.sessions.get(sid).map(|e| e.actor.control.clone());
            let actor_id = inner.actor_id(sid);
            let claimable = parked_op
                && actor.is_some()
                && actor_id.is_some()
                && inner.custody.get_custody(by_id).is_some_and(|rec| {
                    rec.token == token
                        && rec.owner == crate::custody::CustodyOwner::Parked
                        && rec.real_path == real
                        && matches!(
                            rec.phase,
                            crate::custody::CustodyPhase::Held { parts: Some(_) }
                        )
                });
            if claimable {
                if let Some(op) = inner.inflight.remove(by_id) {
                    op.parked.store(false, Ordering::SeqCst);
                }
                match inner.custody.claim_parked(
                    by_id,
                    real,
                    crate::custody::CustodyTaker::Worker(format!("w6-parked-{token}")),
                ) {
                    Ok((_, parts)) => {
                        if let Some(rec) = inner.custody.custody.get_mut(by_id) {
                            rec.phase = crate::custody::CustodyPhase::Held { parts };
                            rec.owner = crate::custody::CustodyOwner::Session {
                                actor: actor_id.expect("claimable 已確認 actor id"),
                            };
                        }
                        let actor = actor.expect("claimable 已確認 actor");
                        Outcome::Offered {
                            disconnected: matches!(
                                actor.try_send(ControlEvent::CustodyOffer { token }),
                                Err(crossbeam_channel::TrySendError::Disconnected(_))
                            ),
                        }
                    }
                    Err(_) => Outcome::Abort {
                        closed: true,
                        error: None,
                    },
                }
            } else {
                match inner
                    .custody
                    .get_custody(by_id)
                    .filter(|rec| rec.token == token)
                {
                    Some(rec) => match &rec.phase {
                        crate::custody::CustodyPhase::Closing { .. } => Outcome::Closing,
                        crate::custody::CustodyPhase::CloseFailed { error } => Outcome::Abort {
                            closed: false,
                            error: Some(error.clone()),
                        },
                        _ => Outcome::Abort {
                            closed: true,
                            error: None,
                        },
                    },
                    None => match inner
                        .custody
                        .terminals
                        .get(&token)
                        .map(|t| t.handle.clone())
                    {
                        Some(crate::custody::TerminalHandle::Failed { error }) => Outcome::Abort {
                            closed: false,
                            error: Some(error),
                        },
                        _ => Outcome::Abort {
                            closed: true,
                            error: None,
                        },
                    },
                }
            }
        };
        self.cv.notify_all();
        match outcome {
            Outcome::Offered {
                disconnected: false,
            } => {}
            Outcome::Offered { disconnected: true } => self.close_unoffered_custody(by_id, token),
            Outcome::Closing => {}
            Outcome::Abort { closed, error } => {
                self.notify_external_terminal(sid, token, closed, error)
            }
        }
    }

    /// `_rematerialize_profile_locked`（#31）：換 template、重算 session_id 與生效 alias，搬移以 sid 為 key 的結構；
    /// 新 sid 已被佔用時不動作。回傳新 sid（未變更回 `None`）。
    fn rematerialize(
        self: &Arc<Self>,
        sid: &str,
        tpl: &ProfileTemplate,
        source: &str,
        generation: u64,
        yaml_target: Option<&SessionProfile>,
    ) -> Option<String> {
        let (old_profile, old_source, new_sid, alias, alias_kind, stale_automatic_alias, stale_yaml_alias) = {
            let inner = lock(&self.inner);
            let e = inner.sessions.get(sid)?;
            // M9：尚未改動 actor／alias 前已過期，直接由呼叫端按 L3 重偵測。
            if self.catalog().generation != generation { return None; }
            let old = e.profile.clone();
            let new_sid = format!("{}:{}", tpl.profile_name, old.com);
            if new_sid != sid && inner.sessions.contains_key(&new_sid) {
                return None;
            }
            let act = pyint_i128(&old.act_no);
            let automatic_alias = format!("{}+{act}", tpl.profile_name);
            let registry = AliasRegistry::load(self.model_snapshot().aliases);
            let choice = registry.resolve_for_session(sid, &old.device_by_id, &automatic_alias);
            let (mut alias, mut kind) = match choice.kind {
                AliasKind::Automatic if old.template.profile_name != tpl.profile_name => (automatic_alias, AliasKind::Automatic),
                _ => (choice.alias, choice.kind),
            };
            // YAML 管理的 alias 隨新宣告更新；使用者另設的持久化 alias 仍優先。
            let managed_yaml = yaml_target.is_some()
                && e.configured_yaml_alias.as_deref() == Some(old.alias.as_str());
            if managed_yaml {
                alias = yaml_target.expect("已確認 YAML revision").alias.clone();
                kind = AliasKind::Session;
            }
            if registry.conflicts_with_claim(&alias, sid, &old.device_by_id)
                || alias_taken(&inner, &alias, Some(sid)) {
                alias = unique_automatic_alias(
                    &inner,
                    &registry,
                    &tpl.profile_name,
                    act,
                    Some(sid),
                );
                kind = AliasKind::Automatic;
            }
            let stale_automatic_alias = (alias != old.alias
                && kind == AliasKind::Automatic
                && registry.is_explicit_automatic_session_alias(&old.alias))
            .then(|| old.alias.clone());
            let stale_yaml_alias = (managed_yaml && old.alias != alias).then(|| old.alias.clone());
            (old, e.profile_source.clone(), new_sid, alias, kind, stale_automatic_alias, stale_yaml_alias)
        };
        let mut profile = old_profile.clone();
        profile.template = tpl.clone();
        profile.alias = alias.clone();
        if let Some(target) = yaml_target { profile.act_no = target.act_no.clone(); }
        let yaml_alias = yaml_target.filter(|p| p.alias == alias).map(|p| p.alias.clone());
        let r = self.request(
            sid,
            SessionRequest::SetProfile {
                profile: profile.clone(),
                profile_source: source.to_string(),
            },
            QUERY_TIMEOUT,
        );
        if !r.as_ref().is_ok_and(is_ok) {
            return None;
        }
        #[cfg(feature = "test-fakes")]
        {
            let hook = {
                let mut slot = lock(&self.rematerialize_after_set_profile_hook);
                match slot.as_ref() {
                    Some((target, _)) if target == sid => slot.take().map(|(_, hook)| hook),
                    _ => None,
                }
            };
            if let Some(hook) = hook {
                hook();
            }
        }
        // SetProfile 不開埠；只有世代仍有效才提交 registry 與 manager 鏡像。
        let mut inner = lock(&self.inner);
        if self.catalog().generation != generation {
            drop(inner);
            let _ = self.request(sid, SessionRequest::SetProfile {
                profile: old_profile, profile_source: old_source,
            }, QUERY_TIMEOUT);
            return None;
        }
        // state.json 先落盤（alias 列搬移、binding key 搬移），再於鏡像改名：外部觀察到新 sid 時檔案已一致。
        let now = self.now_iso();
        let old_sid = sid.to_string();
        let target_sid = new_sid.clone();
        let by_id = old_profile.device_by_id.clone();
        if let Err(e) = self.commit_sync(move |m| {
            if let Some(stale_alias) = stale_yaml_alias {
                m.apply(StateDelta::AliasSet { alias: stale_alias, row: None });
            }
            if let Some(stale_alias) = stale_automatic_alias {
                m.apply(StateDelta::AliasSet {
                    alias: stale_alias,
                    row: None,
                });
            }
            if target_sid != old_sid {
                if let Some(b) = m.snapshot().bindings.get(&old_sid).cloned() {
                    m.apply(StateDelta::Binding {
                        sid: old_sid.clone(),
                        by_id: None,
                    });
                    m.apply(StateDelta::Binding {
                        sid: target_sid.clone(),
                        by_id: Some(b),
                    });
                }
            }
            if let Some(yaml_alias) = yaml_alias {
                m.apply(StateDelta::AliasSet {
                    alias: yaml_alias.clone(), row: Some(yaml_alias_row(&target_sid, &yaml_alias, &now)),
                });
            } else { match alias_kind {
                AliasKind::ById => {}
                AliasKind::Session => {
                    let mut registry = AliasRegistry::load(m.snapshot().aliases.clone());
                    if registry.rekey_custom_session(&alias, &old_sid, &target_sid, &by_id, &now) {
                        m.apply(StateDelta::AliasSet {
                            alias: alias.clone(),
                            row: registry.row(&alias).cloned(),
                        });
                    }
                }
                AliasKind::Automatic => {
                    m.apply(StateDelta::AliasSet {
                        alias: alias.clone(),
                        row: Some(alias_row(&target_sid, &alias, &now)),
                    });
                }
            }
            }
        }) {
            self.warn(format!("state.json 寫入失敗（rematerialize {sid}）：{e:?}"));
        }
        let rekeyed = {
            let actor_id = inner.actor_id(sid);
            let mut rekeyed = new_sid == sid;
            let entries = std::mem::take(&mut inner.sessions);
            for (k, mut e) in entries {
                if k == sid {
                    rekeyed = true;
                    e.sid = new_sid.clone();
                    if e.profile.device_by_id != profile.device_by_id {
                        inner.deliverer.cancel_obligation(sid, None);
                    }
                    if source == "detected" && e.profile_source == "fallback" {
                        // 與 reload 的檢查／交換持有同一把 ownership 鎖。
                        e.io.pending_detection.store(true, Ordering::SeqCst);
                    }
                    e.profile = profile.clone();
                    e.profile_source = source.to_string();
                    if let Some(target) = yaml_target { e.configured_yaml_alias = Some(target.alias.clone()); }
                    e.io.profile_generation.store(generation, Ordering::SeqCst);
                    *lock(&e.io.sid) = new_sid.clone();
                    *lock(&e.io.profile) = profile.clone();
                    inner.sessions.insert(new_sid.clone(), e);
                } else {
                    inner.sessions.insert(k, e);
                }
            }
            if let Some(actor_id) = actor_id {
                inner
                    .deliverer
                    .rematerialize_obligation(sid, &new_sid, actor_id);
            }
            if let Some(p) = inner.probe_paths.remove(sid) {
                inner.probe_paths.insert(new_sid.clone(), p);
            }
            if new_sid != sid {
                inner.renamed_sids.remove(&new_sid);
                for target in inner.renamed_sids.values_mut() {
                    if target == sid { target.clone_from(&new_sid); }
                }
                inner.renamed_sids.insert(sid.to_string(), new_sid.clone());
            }
            for v in inner.interactive.values_mut() {
                if v == sid {
                    *v = new_sid.clone();
                }
            }
            rekeyed
        };
        if !rekeyed {
            self.warn(format!(
                "W6 actor 保管身分改名失敗（old_sid={sid}、new_sid={new_sid}）"
            ));
        }
        Some(new_sid)
    }

    // -----------------------------------------------------------------------
    // 通知
    // -----------------------------------------------------------------------

    fn handle_note(&self, note: ManagerNote) {
        match note {
            ManagerNote::SessionReady { sid, via_attach } => {
                #[cfg(feature = "test-fakes")]
                lock(&self.ready_notifications).retain(|tx| tx.send(sid.clone()).is_ok());
                if via_attach {
                    self.maybe_persist_sticky(&sid);
                }
            }
            ManagerNote::SessionDetached { sid, .. } => {
                let mut inner = lock(&self.inner);
                inner.interactive.retain(|_, v| *v != sid);
                // 動態 attach 的偵測紀錄只屬該次 attach（審查 F65）：bridge 結束即失效。
                inner.probe_paths.remove(&sid);
            }
            ManagerNote::InteractiveOpened {
                sid,
                interactive_id,
            } => {
                lock(&self.inner).interactive.insert(interactive_id, sid);
            }
            ManagerNote::EvictCapture { com, cmd_id } => {
                // 內部 owner 身分：以 `profile.com` 精確比對，不走使用者 selector 規則（alias 可能與他人 COM 同名；
                // sol-backfill p5 #7）。
                let actor = lock(&self.inner)
                    .sessions
                    .values()
                    .find(|e| e.profile.com == com)
                    .map(|e| e.actor.clone());
                if let Some(actor) = actor {
                    let _ = actor.control.send(ControlEvent::EvictCapture { cmd_id });
                }
            }
            ManagerNote::InteractiveClosed { interactive_id } => {
                lock(&self.inner).interactive.remove(&interactive_id);
            }
            ManagerNote::StickyCandidate { .. } => {}
            // merge P7：P7 Task 0 宣告、Task 9（recover）才發出；接線隨 Task 9。
            ManagerNote::RequestAttach { .. } => {}
        }
    }

    /// `_maybe_persist_sticky`：只有動態 attach 本身到 READY 的正向偵測（`detected`）且 real_path 與偵測當時相同
    /// 才寫入；偵測紀錄只消費一次（Python 只在 `_attach_by_id_dynamic` 呼叫，審查 F65）。
    fn maybe_persist_sticky(&self, sid: &str) {
        let (by_id, name) = {
            let mut inner = lock(&self.inner);
            let Some(probe) = inner.probe_paths.remove(sid) else {
                return;
            };
            let Some(e) = inner.sessions.get(sid) else {
                return;
            };
            if e.profile_source != "detected" {
                return;
            }
            if inner.device_path(&e.profile.device_by_id) != Some(probe.as_str()) {
                return;
            }
            (
                e.profile.device_by_id.clone(),
                e.profile.template.profile_name.clone(),
            )
        };
        if self.model_snapshot().profile_detected.get(&by_id) == Some(&name) {
            return;
        }
        if let Err(e) = self.commit_sync(|m| {
            m.apply(StateDelta::Detected {
                by_id: by_id.clone(),
                profile: name.clone(),
            })
        }) {
            self.warn(format!(
                "state.json 寫入失敗（profile_detected {by_id}）：{e:?}"
            ));
        }
    }

    /// BC-34（rulings v053 Y9～Y11）：未實體化的 released 列，其 by_id 恰由一個 sid 不同的 YAML target 以真實宣告值
    /// 宣告（比對 YAML 原始宣告值或初次掃描確認的同板別名），且該 target 沒有 override 或 override 也屬於該裝置時，改歸該 target：目標沒有
    /// 自己的列時搬移（保留 released_by／released_at／reason），已有時保留目標的、丟棄舊列。兩者都移除舊 sid 的
    /// released、bindings 與自動 alias（自訂 alias 與 profile_pins 不動），並記一筆 WARNING 與一筆 WAL META
    /// `released_row_migrated`。沒有宣告者、宣告者不只一個或 override 指到別的裝置時不動（照舊由舊列重建）。
    ///
    /// override 依啟動時讀到的**原始** `raw_bindings` 判定（rulings v053 Y9 的「原始 bindings」），不用 #186 清理後的
    /// 值：override 被 #186 清掉時仍不搬移，記在 `blocked`，由 `bootstrap_sessions` 照記 Y7 的 WARNING。
    fn migrate_released_rows(
        &self,
        profiles: &[SessionProfile],
        unmaterialized: &IndexMap<String, ReleasedRow>,
        raw_bindings: &IndexMap<String, String>,
        initial_devices: &[(String, DeviceInfo)],
    ) -> ReleasedMigration {
        // E1：同字串沿用離線規則，但不能略過已知的多板歧義。
        let same_device = |a: &str, b: &str| same_scanned_device(initial_devices, a, b);
        let target_sids: HashSet<String> = profiles.iter().map(target_sid).collect();
        let mut out = ReleasedMigration::default();
        for (old_sid, row) in unmaterialized {
            if target_sids.contains(old_sid) {
                continue;
            }
            let Some(by_id) = row.by_id_str() else {
                continue;
            };
            let mut declarers: Vec<(String, &SessionProfile)> = Vec::new();
            for p in profiles {
                let sid = target_sid(p);
                if same_device(&p.device_by_id, by_id)
                    && is_real_device_declaration(&p.device_by_id, &self.device_dirs)
                    && !declarers.iter().any(|(s, _)| *s == sid)
                {
                    declarers.push((sid, p));
                }
            }
            let [(to_sid, target)] = declarers.as_slice() else {
                continue;
            };
            if raw_bindings.get(to_sid).is_some_and(|o| !same_device(o, by_id)) {
                out.blocked
                    .entry(to_sid.clone())
                    .or_insert_with(|| old_sid.clone());
                continue;
            }
            let action = if unmaterialized.contains_key(to_sid) || out.adopted.contains_key(to_sid) {
                "discarded"
            } else {
                out.adopted.insert(to_sid.clone(), row.clone());
                "moved"
            };
            out.retired.insert(old_sid.clone());
            self.model_apply(StateDelta::Unreleased {
                sid: old_sid.clone(),
            });
            self.model_apply(StateDelta::Binding {
                sid: old_sid.clone(),
                by_id: None,
            });
            let old_aliases: Vec<String> = self
                .model_snapshot()
                .aliases
                .into_iter()
                .filter(|(alias, alias_row)| {
                    alias_row.get("session_id").and_then(PyValue::as_str) == Some(old_sid.as_str())
                        && is_automatic_session_alias(alias, alias_row)
                })
                .map(|(alias, _)| alias)
                .collect();
            for alias in old_aliases {
                self.model_apply(StateDelta::AliasSet { alias, row: None });
            }
            self.warn(if action == "moved" {
                format!(
                    "released 列改歸 YAML target：session {old_sid} 的 RELEASED 列（by_id={by_id}）由宣告同一裝置的 {to_sid} 接手並維持 RELEASED，已移除 {old_sid} 的 binding 與自動 alias"
                )
            } else {
                format!(
                    "released 列改歸 YAML target：{to_sid} 已有自己的 RELEASED 列，丟棄 session {old_sid} 的舊列（by_id={by_id}），已移除 {old_sid} 的 binding 與自動 alias"
                )
            });
            let mut meta = PyDict::new();
            meta.insert("event", PyValue::from("released_row_migrated"));
            meta.insert("action", PyValue::from(action));
            meta.insert("from_session_id", PyValue::from(old_sid.clone()));
            meta.insert("to_session_id", PyValue::from(to_sid.clone()));
            meta.insert("device_by_id", PyValue::from(by_id.to_string()));
            let _ = self.wal.append(WalAppendReq {
                com: &target.com,
                dir: "META",
                source: "system",
                payload: &[],
                cmd_id: None,
                loss_flag: false,
                meta: Some(meta),
            });
        }
        out
    }

    /// `SessionManager.__init__`：YAML targets（#186 override 清理、BC-34 的占用紀錄 WARNING）、BC-34 的 released 列
    /// 搬移、RELEASED 實體化（含動態 session）、啟動存檔。
    fn bootstrap_sessions(
        self: &Arc<Self>,
        profiles: &[SessionProfile],
        initial_devices: &[(String, DeviceInfo)],
    ) {
        let snap = self.model_snapshot();
        let unmaterialized: IndexMap<String, ReleasedRow> =
            lock(&self.model).unmaterialized_released().clone();
        let declared: HashSet<&str> = profiles
            .iter()
            .map(|p| p.device_by_id.as_str())
            .filter(|b| !b.is_empty())
            .collect();
        let migration = self.migrate_released_rows(profiles, &unmaterialized, &snap.bindings, initial_devices);
        let now = self.now_iso();
        let mut inner = lock(&self.inner);
        for p in profiles {
            let sid = target_sid(p);
            let raw_override = snap.bindings.get(&sid).cloned();
            let mut override_by = raw_override.clone();
            if let Some(o) = &override_by {
                // #186：override 指向另一 target 宣告的 by_id → 過期，刪除並改用自己的宣告值。
                if *o != p.device_by_id && declared.contains(o.as_str()) {
                    self.model_apply(StateDelta::Binding {
                        sid: sid.clone(),
                        by_id: None,
                    });
                    override_by = None;
                }
            }
            if let Some(o) = raw_override
                .as_ref()
                .filter(|o| **o != p.device_by_id)
                .filter(|_| is_real_device_declaration(&p.device_by_id, &self.device_dirs))
            {
                if override_by.is_some() {
                    // BC-34 Y7：override 與真實宣告不同時無法區分 0.5.2 以前的占用與手動 session bind，沿用並提示還原
                    // 方式；之後的掃描若顯示兩者是同一塊板的路徑，照宣告值接上並清掉 override（Y12d）。daemon 啟動
                    // 順序（建構後緊接初次掃描）下，WARNING 延到初次掃描分類：同一塊板者不發（Y12d）。
                    let mut pending = lock(&self.pending_override_warnings);
                    match pending.as_mut() {
                        Some(list) => list.push(PendingOverrideWarning {
                            sid: sid.clone(),
                            com: p.com.clone(),
                            declared: p.device_by_id.clone(),
                            current: o.clone(),
                        }),
                        None => self.warn(stale_override_warning(
                            &p.com,
                            &sid,
                            &p.device_by_id,
                            o,
                            false,
                        )),
                    }
                    drop(pending);
                    lock(&self.legacy_overrides).insert(sid.clone());
                } else if let Some(old_sid) = migration.blocked.get(&sid) {
                    // Y9 的「原始 bindings」：override 已由 #186 清掉、改用宣告值，但原本的 override 擋下了 released 列
                    // 的搬移，照記 Y7 的 WARNING。
                    self.warn(format!(
                        "YAML target {com}（session={sid}）宣告 {declared}，state.json 的 binding override 是 {o}：可能是 0.5.2 以前別的裝置占用了這個 COM，也可能是手動 session bind，兩者無法區分；{o} 由另一個 YAML target 宣告，依 issue 186 清掉這筆 override、改用宣告值，但 session {old_sid} 的 RELEASED 列不改歸 {sid}，照舊重建；要改回 YAML 宣告，執行 serialwrap session bind --selector {com} --device-by-id {declared}",
                        com = p.com,
                        declared = p.device_by_id,
                    ));
                }
            }
            let by_id = override_by.unwrap_or_else(|| p.device_by_id.clone());
            if by_id.is_empty() {
                continue;
            }
            let mut profile = p.clone();
            profile.device_by_id = by_id;
            if !inner.sessions.contains_key(&sid) {
                let released = unmaterialized
                    .get(&sid)
                    .or_else(|| migration.adopted.get(&sid));
                self.create_session_locked(
                    &mut inner,
                    profile.clone(),
                    "yaml-target",
                    false,
                    released,
                    None,
                    None,
                    None,
                    None,
                );
                if let Some(row) = released {
                    self.model_apply(StateDelta::Released {
                        sid: sid.clone(),
                        row: row.clone(),
                    });
                }
            }
            self.model_apply(StateDelta::AliasSet {
                alias: profile.alias.clone(),
                row: Some(yaml_alias_row(&sid, &profile.alias, &now)),
            });
        }
        for (sid, row) in &unmaterialized {
            if inner.sessions.contains_key(sid) || migration.retired.contains(sid) {
                continue;
            }
            let Some(by_id) = row.by_id_str().map(str::to_string) else {
                self.warn(format!(
                    "released session 無法還原（session={sid}、缺少 by_id），保留持久化阻擋"
                ));
                continue;
            };
            let (sid_profile, sid_com) = match sid.rsplit_once(':') {
                Some((p, c)) => (p.to_string(), c.to_string()),
                None => (String::new(), sid.clone()),
            };
            let pinned = snap.profile_pins.get(&by_id).cloned();
            let detected = snap.profile_detected.get(&by_id).cloned();
            let template_name = pinned
                .clone()
                .or_else(|| detected.clone())
                .unwrap_or_else(|| sid_profile.clone());
            let tpl = self
                .template_by_name(&template_name)
                .or_else(|| self.template_by_name(&sid_profile));
            let released_placeholder =
                tpl.is_none() && sid_profile != "passthrough" && sid_profile != "others-template";
            let tpl = match tpl {
                Some(tpl) => tpl,
                None => {
                    // 舊 state.json 不保存 template 內容；通用名稱沿用最小 passthrough，其他缺失 template
                    // 以 RELEASED 佔位保存持久化阻擋，供後續 device.attach 解除（OD-63）。
                    if released_placeholder {
                        self.warn(format!(
                            "released session 的 template 不存在（session={sid}、profile={template_name}），保留持久化阻擋"
                        ));
                    }
                    minimal_passthrough_template(&sid_profile)
                }
            };
            if sid_com.is_empty() {
                self.warn(format!(
                    "released session 無法還原（session={sid}、缺少 COM），保留持久化阻擋"
                ));
                continue;
            }
            let default_act_no = {
                let upper = sid_com.to_ascii_uppercase();
                match upper
                    .strip_prefix("COM")
                    .filter(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
                {
                    Some(d) => d.parse::<i128>().map(|n| n + 1).unwrap_or(1),
                    None => inner.sessions.len() as i128 + 1,
                }
            };
            let mut aliases = AliasRegistry::load(self.model_snapshot().aliases);
            let original_aliases = aliases.clone();
            let default_alias = format!("{}+{default_act_no}", tpl.profile_name);
            let choice = aliases.resolve_for_session(sid, &by_id, &default_alias);
            let act_no = if choice.kind == AliasKind::Automatic
                && is_automatic_alias_name(&choice.alias)
            {
                choice
                    .alias
                    .rsplit_once('+')
                    .and_then(|(_, suffix)| suffix.parse::<i128>().ok())
                    .unwrap_or(default_act_no)
            } else {
                default_act_no
            };
            let automatic_alias = format!("{}+{act_no}", tpl.profile_name);
            let mut alias = if choice.kind == AliasKind::Automatic {
                automatic_alias.clone()
            } else {
                choice.alias.clone()
            };
            let mut alias_kind = choice.kind;
            if aliases.conflicts_with_claim(&alias, sid, &by_id) {
                aliases.record_conflicting_session(&alias, sid, &by_id);
                alias = unique_automatic_alias(&inner, &aliases, &tpl.profile_name, act_no, None);
                alias_kind = AliasKind::Automatic;
            } else if alias_taken(&inner, &alias, None) {
                alias = unique_automatic_alias(&inner, &aliases, &tpl.profile_name, act_no, None);
                alias_kind = AliasKind::Automatic;
            }
            let source = if pinned.is_some() {
                "pin"
            } else if detected.is_some() {
                "detected"
            } else {
                "fallback"
            };
            let profile = profile_from_template(&tpl, &sid_com, act_no, &alias, &by_id);
            self.create_session_locked(
                &mut inner,
                profile,
                source,
                released_placeholder,
                Some(row),
                None,
                None,
                Some(sid),
                None,
            );
            if alias_kind == AliasKind::Automatic && aliases.row(&alias).is_none() {
                aliases.set_automatic_for_session(sid, &alias, &now);
            }
            for (name, alias_row) in changed_alias_rows(&original_aliases, &aliases) {
                self.model_apply(StateDelta::AliasSet {
                    alias: name,
                    row: Some(alias_row),
                });
            }
            self.model_apply(StateDelta::Released {
                sid: sid.clone(),
                row: row.clone(),
            });
        }
        drop(inner);
        if self.lone_surrogates {
            // Python `__init__` 尾端 `_save_state`：payload 含孤立 surrogate 時 UTF-8 文字模式寫入拋
            // `UnicodeEncodeError`（未捕捉 → daemon rc 1）；temp 檔清除、原 state.json 不動（審查 47c7b25 #1）。
            let payload =
                String::from_utf8_lossy(&serialize_state(&self.model_snapshot())).into_owned();
            if let Some(msg) = lone_surrogate_encode_error(&payload) {
                *lock(&self.startup_error) = Some(msg);
                return;
            }
        }
        if let Err(e) = self.commit_sync(|_| {}) {
            // Python 建構子尾端 `_save_state()` 的 OSError（EACCES／ENOSPC 等）未捕捉 → daemon traceback、rc 1，
            // 尚未掃描／attach（sol-backfill p5 #4）；daemon 以 `startup_error()` 判定並以此末行結束。
            *lock(&self.startup_error) = Some(format!("{}: {}", e.py_exc_name(), e.py_message));
        }
    }
}

// ---------------------------------------------------------------------------
// actor executor
// ---------------------------------------------------------------------------

/// 產品 executor：把 `SessionCore` 的效果落到 PAL（開埠、IoWorker、登入、state.json、WAL）。
struct ManagerExec {
    shared: Arc<Shared>,
    io: Arc<SessionIo>,
    rx: Arc<RxShared>,
    fence: Arc<Fence>,
    data: crate::mailbox::DataSender,
    /// 各 epoch 的 IoWorker；與 self-test 的 bridge 快照探針共用（審查 F32：`snapshot()` 的 running／serial_alive）。
    workers: Arc<Mutex<HashMap<u64, IoWorker>>>,
    runners: HashMap<u64, OpRunner>,
    /// P6 Task 9：該 session 的 ConsoleHub（RX 分流、console I/O）。
    hub: Option<Arc<crate::human_console::hub::HubHandle>>,
    /// hub 建立失敗時仍保留 actor 的輸入屏障與登記世代，供下次 attach 重建。
    hub_input_epoch: Arc<AtomicU64>,
    hub_generation: u64,
    /// ConsoleHub 建立失敗、等待重建時，reader 手上空入口的狀態；重建的 hub 由此接手。只在 `hub` 為 `None` 時有值，換綁到
    /// 另一塊板時清掉，舊板的 RX 不會送進新板的 hub。
    hub_waiting: Option<Arc<crate::human_console::hub::HubStatus>>,
    /// data lane 滿而且等空位的執行緒建不起來時，還沒送出的輸入屏障；每筆事件處理完再試一次（[`Self::answer_input_barrier`]）。
    unanswered_barrier: Option<u64>,
    #[cfg(feature = "test-fakes")]
    fail_barrier_thread: bool,
    bind_console_watches: Vec<ConsoleBindWatch>,
    /// P6 Task 6（07 D-15(5)）：每個 epoch 一條 human TX pump。
    pumps: HashMap<u64, crate::human_console::human_tx::HumanTxPump>,
    /// 開埠工作者：`OpenBridge` 的同步開埠在 actor 外執行，完成以 `BridgeOpened` 回報（sol-backfill p5 #2）。
    open_jobs: JobQueue,
    /// 持久化工作者：`Persist` 的 commit 等待在 actor 外執行，完成以 `StateCommitted` 回報（同上）。
    persist_jobs: JobQueue,
    /// 開埠工作者建立、尚待 `AdoptBridge` 接手的 RX 視窗（epoch → 視窗；接手時成為本 executor 的 `rx`）。
    opened_rx: Arc<Mutex<HashMap<u64, Arc<RxShared>>>>,
    /// actor 的不可變身分。
    actor_id: crate::custody::ActorId,
    /// transition 實際輸出的 HumanTx effect 對應 guard，依 effect 順序交給 pump。
    prepared_human_guards: VecDeque<crate::uart_bridge::HumanInFlightGuard>,
}

/// M8：未交付的偵測／開埠工作在任何 return 或 unwind 都關閉窗口；成功 offer 才移交責任。
struct PendingDetectionGuard(Option<Arc<SessionIo>>);
impl Drop for PendingDetectionGuard {
    fn drop(&mut self) {
        if let Some(io) = &self.0 { io.pending_detection.store(false, Ordering::SeqCst); }
    }
}

/// actor 外的單執行緒 FIFO 工作者（有界佇列；延遲建立，executor 卸除即結束）。
/// 佇列滿時 `submit` 回 `false`，呼叫端須立即以失敗結果回報，不得阻塞 actor。
struct JobQueue {
    name: &'static str,
    tx: Option<Sender<Box<dyn FnOnce() + Send>>>,
    /// 測試決定性（二）：工作者 thread 登記為靜止判定單位用。
    #[cfg(feature = "test-fakes")]
    settle: Option<Arc<sw_pal::fakes::settle::SettleTracker>>,
    /// 已受理、尚未執行完的工作數（與 manager 共用，見 `Shared::background_jobs`）。
    pending: Arc<AtomicUsize>,
}

/// 每個 session 的開埠／持久化工作者佇列上限（actor 同時只會有一個 pending open；commit 依序完成）。
const JOB_QUEUE_CAP: usize = 16;

impl JobQueue {
    fn new(name: &'static str, clock: &Arc<dyn Clock>, pending: Arc<AtomicUsize>) -> JobQueue {
        #[cfg(not(feature = "test-fakes"))]
        let _ = clock;
        JobQueue {
            name,
            tx: None,
            #[cfg(feature = "test-fakes")]
            settle: clock.settle_tracker(),
            pending,
        }
    }

    fn submit(&mut self, job: Box<dyn FnOnce() + Send>) -> bool {
        if self.tx.is_none() {
            let (tx, rx) = crossbeam_channel::bounded::<Box<dyn FnOnce() + Send>>(JOB_QUEUE_CAP);
            // 測試決定性（二）：工作者是靜止判定的單位；等工作時停放（工作送入即待處理）。
            #[cfg(feature = "test-fakes")]
            let settle_unit = self
                .settle
                .as_ref()
                .map(|tracker| tracker.unit(format!("job {}", self.name)));
            let pending = self.pending.clone();
            let spawned = std::thread::Builder::new()
                .name(format!("serialwrap-{}", self.name))
                .spawn(move || {
                    #[cfg(feature = "test-fakes")]
                    let _settle_bound = settle_unit.as_ref().map(sw_pal::fakes::settle::Unit::bind);
                    loop {
                        #[cfg(feature = "test-fakes")]
                        sw_pal::fakes::settle::wait_ready_parked_blocking("job queue 等工作", &rx);
                        let Ok(job) = rx.recv() else {
                            break;
                        };
                        let _ = catch_unwind(AssertUnwindSafe(job));
                        pending.fetch_sub(1, Ordering::SeqCst);
                    }
                });
            if spawned.is_err() {
                return false;
            }
            self.tx = Some(tx);
        }
        self.pending.fetch_add(1, Ordering::SeqCst);
        let accepted = self.tx.as_ref().is_some_and(|tx| tx.try_send(job).is_ok());
        if !accepted {
            self.pending.fetch_sub(1, Ordering::SeqCst);
        }
        accepted
    }
}

/// 開埠所需、可移出 actor 的狀態。
struct OpenCtx {
    profile_generation: u64,
    shared: Arc<Shared>,
    io: Arc<SessionIo>,
    fence: Arc<Fence>,
    data: crate::mailbox::DataSender,
    com: String,
    /// P6 Task 9：該 session 的 ConsoleHub（哨兵／TCP listener 交給 hub）。
    hub: Option<Arc<crate::human_console::hub::HubHandle>>,
    /// reader 送 RX 給 ConsoleHub 的入口；hub 建立失敗時為待接手的空入口（[`ManagerExec::reader_tap`]）。
    hub_tap: Option<crate::human_console::hub::HubTap>,
    /// actor 的不可變身分（開埠登記、認領與停止均以此比對）。
    actor_id: crate::custody::ActorId,
}

impl OpenCtx {
    /// P6 Task 9 步驟 5：PTY 後端且有 hub 時預建哨兵 PTY（隨 `OpenedBridge` 交給 core 同一事件登記；TCP／無 hub 不建，06 §7.2）。
    fn make_sentinel(&self) -> Option<crate::session_core::PtyInfo> {
        if self.hub.is_none() || self.shared.console.kind() != sw_pal::ConsoleKind::Pty {
            return None;
        }
        let pair = match self.shared.console.create_pty() {
            Ok(pair) => pair,
            Err(e) => {
                self.shared.warn(format!(
                    "哨兵 primary console 建立失敗（com={}）：{}",
                    self.com, e.py_message
                ));
                return None;
            }
        };
        let token = self.io.next_pty_token.fetch_add(1, Ordering::Relaxed) + 1;
        let slave_path = pair.slave_path.clone();
        lock(&self.io.pending_pty).insert(token, Arc::new(PendingPty::new(pair)));
        Some(crate::session_core::PtyInfo {
            token,
            slave_path,
            client_id: SessionCore::new_console_client_id(&fill_random),
        })
    }

    /// P4／P9：同名裝置沿用 listener；只有發布快照時短暫取鎖，綁定在 hub 依序執行。
    fn bind_console_listener(&self, _epoch: u64) -> Option<String> {
        let hub = self.hub.as_ref()?;
        if self.shared.console.kind() != sw_pal::ConsoleKind::TcpTelnet { return None; }
        let by_id = lock(&self.io.profile).device_by_id.clone();
        if let Some(bound) = lock(&self.io.console_binding).clone() {
            if bound.by_id == by_id && bound.endpoint.is_some() { return bound.endpoint.clone(); }
        }
        let requested = self.console_port_for(&by_id);
        // A→B→A：所有尚未釋放的同埠 hub 共用各自原始截止時間，不另起兩秒。
        let retiring = lock(&self.shared.console_retirements).clone();
        // listener 尚在建立、端點未發布時，也可能占住所需固定埠。
        for old in retiring.iter().filter(|old| requested.is_some() && (old.port.is_none() || old.port == requested)) {
            old.wait();
        }
        let (done, reply) = crossbeam_channel::bounded(1);
        let (shared, io, com) = (self.shared.clone(), self.io.clone(), self.com.clone());
        hub.cmd.send(crate::human_console::hub::HubCmd::BindListener { bind: Box::new(move || {
            let mut reason = None;
            let attempt = requested.map_or_else(|| shared.console.bind_tcp_console(), |port| {
                shared.console.bind_tcp_console_at(port).or_else(|error| {
                    let message = format!("{}（os_code={:?}）", error.py_message, error.os_code);
                    shared.warn(format!("設定的 port 沒綁到（com={com} by_id={by_id} port={port}）：{message}；退回隨機 port"));
                    reason = Some(message);
                    shared.console.bind_tcp_console()
                })
            });
            let listener = attempt.map_err(|error| {
                shared.warn(format!("console listener 建立失敗（com={com}）：{}", error.py_message));
                let detail = format!("{}（os_code={:?}）", error.py_message, error.os_code);
                reason = Some(reason.take().map(|first| format!("指定 port：{first}；隨機 port：{detail}")).unwrap_or(detail));
            }).ok();
            let endpoint = listener.as_ref().map(|listener| listener.endpoint());
            *lock(&io.console_binding) = Some(Arc::new(ConsoleBinding { by_id, requested, reason, endpoint: endpoint.clone() }));
            let _ = done.send(endpoint);
            listener
        }) }).ok()?;
        hub.waker.wake();
        #[cfg(feature = "test-fakes")]
        sw_pal::fakes::settle::stall_until_ready("SC-40 listener 綁定完成", &reply);
        reply.recv().ok().flatten()
    }

    /// P8：只用同一次掃描的名稱證據；任一名稱有歧義或同板設定互相衝突時均不採用。
    fn console_port_for(&self, by_id: &str) -> Option<u16> {
        let snapshot = lock(&self.shared.inner).raw_devices.clone();
        let mut requested = None;
        for (name, port) in &self.shared.console_ports.ports {
            if name != by_id && !snapshot.iter().any(|(key, info)| scan_names(key, info).contains(&by_id) && scan_names(key, info).contains(&name.as_str())) { continue; }
            if scan_identity(&snapshot, by_id).is_err() || scan_identity(&snapshot, name).is_err() {
                self.shared.warn(format!("console port 未採用（by_id={by_id} 設定={name}）：掃描名稱有歧義"));
                return None;
            }
            if name == by_id || same_scanned_device(&snapshot, by_id, name) {
                if requested.is_some_and(|old| old != *port) {
                    self.shared.warn(format!("console port 未採用（by_id={by_id}）：同板名稱設定有歧義"));
                    return None;
                }
                requested = Some(*port);
            }
        }
        requested
    }

    /// 一般 `OpenBridge` 也走共用 by-id 保管閘門：新開埠先登記 `Opening`；同路徑的 parked handle 以原 token 接手。
    /// 登記成功即有持有者，於同一臨界區結束裝置的名稱等待（BC-34 H1），原本的等待一併回傳，供開埠失敗時恢復。
    fn register_plain_open(
        &self,
        dev: &DevicePath,
    ) -> Result<(u64, Option<Preopened>, Option<Settling>), OpenFailure> {
        let by_id = lock(&self.io.profile).device_by_id.clone();
        let mut inner = lock(&self.shared.inner);
        if inner.stopping {
            return Err(OpenFailure::Other(PalError::plain(
                PalErrorKind::Io,
                "daemon stopping",
            )));
        }
        if inner.device_path(&by_id) != Some(dev.0.as_str()) {
            return Err(OpenFailure::NotFound);
        }
        if matches!(
            inner.custody.pending_for(&by_id),
            Some(crate::custody::CustodyBarrier::Failed { .. })
        ) {
            return Err(OpenFailure::CloseBlocked);
        }
        if let Some(rec) = inner.custody.get_custody(&by_id) {
            let parked = rec.owner == crate::custody::CustodyOwner::Parked
                && rec.real_path == dev.0
                && rec.cancel.is_none()
                && matches!(
                    rec.phase,
                    crate::custody::CustodyPhase::Held { parts: Some(_) }
                );
            if !parked {
                return Err(OpenFailure::CloseBlocked);
            }
            let token = rec.token;
            if inner
                .inflight
                .get(&by_id)
                .is_some_and(|op| op.token == token && !op.parked.load(Ordering::SeqCst))
            {
                return Err(OpenFailure::CloseBlocked);
            }
            let taker = crate::custody::CustodyTaker::OpenJob {
                actor: self.actor_id,
            };
            let (claimed_token, parts) = inner
                .custody
                .claim_parked(&by_id, &dev.0, taker)
                .map_err(|_| OpenFailure::CloseBlocked)?;
            let Some(parts) = parts else {
                return Err(OpenFailure::CloseBlocked);
            };
            if let Some(op) = inner.inflight.get(&by_id).filter(|op| op.token == token) {
                op.parked.store(false, Ordering::SeqCst);
            }
            if inner
                .inflight
                .get(&by_id)
                .is_some_and(|op| op.token == token)
            {
                inner.inflight.remove(&by_id);
            }
            return Ok((
                claimed_token,
                Some(Preopened::claimed(dev.0.clone(), parts, claimed_token)),
                inner.end_name_wait(&by_id),
            ));
        }
        let token = inner
            .custody
            .register(
                &by_id,
                &dev.0,
                crate::custody::CustodyOwner::Session {
                    actor: self.actor_id,
                },
                crate::custody::CustodyTaker::OpenJob {
                    actor: self.actor_id,
                },
            )
            .map_err(|_| OpenFailure::CloseBlocked)?;
        Ok((token, None, inner.end_name_wait(&by_id)))
    }

    /// 開埠工作尚未取得 handle 就結束時結算 `Opening`；等待中的 release 會收到配對的 NoHandle 終態。
    fn settle_open_no_handle(&self, by_id: &str, token: u64, control: &ControlSender) {
        let watchers = {
            let mut inner = lock(&self.shared.inner);
            if !inner
                .custody
                .get_custody(by_id)
                .is_some_and(|rec| rec.token == token)
            {
                return;
            }
            let watchers = Shared::take_custody_watchers_locked(&mut inner, by_id, Some(token));
            inner.custody.settle_close(
                token,
                crate::custody::Terminal {
                    handle: crate::custody::TerminalHandle::NoHandle,
                    evidence: crate::custody::TerminalEvidence::Complete,
                },
            );
            watchers
        };
        self.shared.cv.notify_all();
        Shared::notify_custody_watchers(&watchers, token, true, None);
        let _ = control.send(ControlEvent::CustodyTerminal {
            token,
            closed: true,
            error: None,
        });
    }

    /// 成功開埠後把 `Opening` 轉為 `Taken`；取消先到時呼叫者關閉 handle 並配對結算。
    fn mark_open_job_taken(&self, by_id: &str, real_path: &str, token: u64) -> bool {
        let mut inner = lock(&self.shared.inner);
        let stopping = inner.stopping;
        let path_matches = inner.device_path(by_id) == Some(real_path);
        let Some(rec) = inner
            .custody
            .custody
            .get_mut(by_id)
            .filter(|rec| rec.token == token)
        else {
            return false;
        };
        if rec.cancel.is_some() || stopping || !path_matches {
            rec.phase = crate::custody::CustodyPhase::Closing {
                job: "open-cancelled".into(),
            };
            return false;
        }
        match rec.phase {
            crate::custody::CustodyPhase::Opening { .. } => {
                rec.phase = crate::custody::CustodyPhase::Taken {
                    taker: crate::custody::CustodyTaker::OpenJob {
                        actor: self.actor_id,
                    },
                };
                true
            }
            crate::custody::CustodyPhase::Taken { .. } => true,
            _ => false,
        }
    }

    /// `OpenBridge`：一般開埠先登記共用帳本；parked 來源以同 token 接手，之後由 `open_bridge_with` 建立 bridge。
    fn open_bridge(
        &self,
        dev: DevicePath,
        cfg: SerialConfig,
        precheck_holders: bool,
        password_regex: Option<Arc<sw_proto::pyre::PyRegex>>,
        unlock_env: Option<String>,
        control: &ControlSender,
    ) -> Result<OpenedBridge, OpenFailure> {
        #[cfg(feature = "test-fakes")]
        if let Some(hook) = lock(&self.shared.open_bridge_pre_take_hook).take() {
            hook();
        }
        #[cfg(feature = "test-fakes")]
        {
            // 先取出再執行，暫停期間不持有 hook 的鎖。
            let hook = lock(&self.shared.open_bridge_post_take_hook).take();
            if let Some(hook) = hook {
                hook();
            }
        }
        let (token, pre, waited) = self.register_plain_open(&dev)?;
        let opened = self.open_bridge_with(
            dev,
            cfg,
            precheck_holders,
            password_regex,
            unlock_env,
            control,
            pre,
            Some(token),
        );
        if let (Err(failure), Some(wait)) = (&opened, waited) {
            if !matches!(failure, OpenFailure::CloseUnconfirmed(_)) {
                lock(&self.shared.inner).resume_name_wait(wait);
                let _ = self.shared.watcher_changed.0.try_send(());
            }
        }
        opened
    }

    /// `ClaimCustody`（設計 §3.1.4 W3 → W3′）：開埠工作以 `token` 認領本 session 擁有的帳本紀錄（`Held` → `Taken{OpenJob}`；
    /// C1′ 認領後 handle 已在 `io.preopened` 者直接取用），之後同 `open_bridge_with`，並在 adopt 提交點檢查取消。紀錄已轉
    /// Closing（取消者正在關閉）、已有取消或不存在時不開埠（`CloseBlocked`，Python attach 見 `cancelled` 中止，
    /// `origin/main:sw_core/session_manager.py:4986-4996`）。
    fn open_bridge_custody(
        &self,
        token: u64,
        dev: DevicePath,
        cfg: SerialConfig,
        password_regex: Option<Arc<sw_proto::pyre::PyRegex>>,
        unlock_env: Option<String>,
        control: &ControlSender,
    ) -> Result<OpenedBridge, OpenFailure> {
        #[cfg(feature = "test-fakes")]
        if let Some(hook) = lock(&self.shared.open_bridge_pre_take_hook).take() {
            hook();
        }
        let by_id = lock(&self.io.profile).device_by_id.clone();
        let mut mismatched = None;
        let pre = {
            let mut inner = lock(&self.shared.inner);
            match inner.custody.custody.get_mut(&by_id).filter(|rec| {
                rec.token == token
                    && rec.cancel.is_none()
                    && rec.owner
                        == crate::custody::CustodyOwner::Session {
                            actor: self.actor_id,
                        }
            }) {
                Some(rec) => match &mut rec.phase {
                    crate::custody::CustodyPhase::Held { parts } if parts.is_some() => {
                        let parts = parts.take().expect("剛確認的 parts");
                        if rec.real_path == dev.0 {
                            rec.phase = crate::custody::CustodyPhase::Taken {
                                taker: crate::custody::CustodyTaker::OpenJob {
                                    actor: self.actor_id,
                                },
                            };
                            Some(Preopened::claimed(rec.real_path.clone(), parts, token))
                        } else {
                            // 裝置路徑已改變：舊路徑的 handle 不接手，轉 Closing 由本開埠工作關閉。
                            rec.phase = crate::custody::CustodyPhase::Closing {
                                job: "path-changed".into(),
                            };
                            mismatched = Some(parts);
                            None
                        }
                    }
                    crate::custody::CustodyPhase::Taken {
                        taker: crate::custody::CustodyTaker::OpenJob { .. },
                    } => {
                        let mut slot = lock(&self.io.preopened);
                        if slot.as_ref().is_some_and(|pre| pre.custody == Some(token)) {
                            slot.take()
                        } else {
                            None
                        }
                    }
                    _ => None,
                },
                None => None,
            }
        };
        if let Some(parts) = mismatched {
            let receipt = parts.close();
            let closed = receipt.closed;
            self.shared
                .finish_custody_close(&by_id, token, receipt, Some(control.clone()));
            return Err(if closed {
                OpenFailure::Cancelled
            } else {
                OpenFailure::CloseUnconfirmed(Box::new(OpenFailure::Cancelled))
            });
        }
        let Some(pre) = pre else {
            return Err(OpenFailure::CloseBlocked);
        };
        if pre.real_path != dev.0 {
            // C1′ 認領的 handle 路徑已改變：不接手，關閉並結算。
            let receipt = pre.parts.close();
            let closed = receipt.closed;
            self.shared
                .finish_custody_close(&by_id, token, receipt, Some(control.clone()));
            return Err(if closed {
                OpenFailure::Cancelled
            } else {
                OpenFailure::CloseUnconfirmed(Box::new(OpenFailure::Cancelled))
            });
        }
        #[cfg(feature = "test-fakes")]
        {
            // 先取出再執行，暫停期間不持有 hook 的鎖。
            let hook = lock(&self.shared.open_bridge_post_take_hook).take();
            if let Some(hook) = hook {
                hook();
            }
        }
        self.open_bridge_with(
            dev,
            cfg,
            false,
            password_regex,
            unlock_env,
            control,
            Some(pre),
            Some(token),
        )
    }

    /// `Effect::OpenPlaceholderRaw`（設計 §3.1.4 W1 第 3 步）：以預配的 `token` 登記本 session 擁有的 `Opening{PlaceholderOpen}`
    /// （C1 閘門；先取消者寫入的 tombstone 令登記中止）→ 預掃 holder → `open_exclusive` → 提交點（manager 鎖內）有取消、
    /// stopping 或裝置路徑改變就轉 Closing 並關閉（終態另送 `CustodyTerminal`），否則存回 `Held{Session}`（parts 在帳本）。
    /// 沒有交出 handle 的結束（預掃、開埠失敗、登記被拒）以 NoHandle 結算紀錄並送 `CustodyTerminal`（停止可能正在等它）；
    /// 結算前在同一鎖區段讀出紀錄已寫入的取消一併回報，佔位 actor 據此判斷 OSError 是否已取消（Python 的 OSError 分支在
    /// 鎖內讀 `op.cancelled`，`origin/main:sw_core/session_manager.py:3529-3531`；審查 P8-a07fdfb-1）。
    /// Python `attach_device` 的第二段鎖內重驗與開埠（`origin/main:sw_core/session_manager.py:3455-3612`）。
    fn open_placeholder_raw(
        &self,
        token: u64,
        dev: DevicePath,
        cfg: SerialConfig,
        precheck_holders: bool,
        control: &ControlSender,
    ) -> (
        Result<(), OpenFailure>,
        Option<crate::custody::CustodyCancel>,
    ) {
        let by_id = lock(&self.io.profile).device_by_id.clone();
        let no_handle = |failure: OpenFailure| {
            let cancel = {
                let mut inner = lock(&self.shared.inner);
                let cancel = inner
                    .custody
                    .get_custody(&by_id)
                    .filter(|rec| rec.token == token)
                    .map(|rec| rec.cancel);
                if cancel.is_some() {
                    inner.custody.settle_close(
                        token,
                        crate::custody::Terminal {
                            handle: crate::custody::TerminalHandle::NoHandle,
                            evidence: crate::custody::TerminalEvidence::Complete,
                        },
                    );
                }
                cancel.flatten()
            };
            self.shared.cv.notify_all();
            let _ = control.send(ControlEvent::CustodyTerminal {
                token,
                closed: true,
                error: None,
            });
            (Err(failure), cancel)
        };
        {
            let mut inner = lock(&self.shared.inner);
            if inner.stopping {
                drop(inner);
                return no_handle(OpenFailure::Cancelled);
            }
            if inner.device_path(&by_id) != Some(dev.0.as_str()) {
                return (Err(OpenFailure::NotFound), None);
            }
            match inner.custody.register_with_token(
                &by_id,
                token,
                &dev.0,
                crate::custody::CustodyOwner::Session {
                    actor: self.actor_id,
                },
                crate::custody::CustodyTaker::PlaceholderOpen {
                    actor: self.actor_id,
                },
            ) {
                Ok(()) => {
                    // 與裝置路徑核對同一鎖區段起監看本次開埠的原路徑：之後的改指／離線在預先準備的交接紀錄留下不可撤銷
                    // 的取消，存活到退休提交（Python 作業登記與 `update_devices` 取消，`:3486-3501`、`:4031-4034`）。
                    if let Some(prepared) = inner.prepared.get_mut(&token) {
                        prepared.watch_path = Some(dev.0.clone());
                    }
                }
                Err(crate::custody::CustodyRegisterError::Tombstoned) => {
                    drop(inner);
                    return no_handle(OpenFailure::Cancelled);
                }
                Err(_) => return (Err(OpenFailure::CloseBlocked), None),
            }
        }
        if precheck_holders {
            let report = self.shared.uart_excl.probe_holders(&dev.0);
            if !report.pids.is_empty() {
                return no_handle(OpenFailure::Held(report));
            }
        }
        let handle = match self.shared.serial.open_exclusive_cancellable(&dev, &cfg, &|| self.shared.open_cancelled(&by_id, Some(token))) {
            Ok(handle) => handle,
            Err(error) => return no_handle(open_failure(error)),
        };
        let parts = HandleParts::split(handle);
        let (cancel, parts) = {
            let mut inner = lock(&self.shared.inner);
            let device_changed = inner.device_path(&by_id) != Some(dev.0.as_str());
            let stopping = inner.stopping;
            match inner
                .custody
                .custody
                .get_mut(&by_id)
                .filter(|rec| rec.token == token)
            {
                Some(rec) => {
                    let cancel = rec
                        .cancel
                        .or(stopping.then_some(crate::custody::CustodyCancel::Shutdown))
                        .or(device_changed.then_some(crate::custody::CustodyCancel::Device));
                    if cancel.is_some() {
                        rec.phase = crate::custody::CustodyPhase::Closing {
                            job: "placeholder-cancel".into(),
                        };
                        (cancel, Some(parts))
                    } else {
                        rec.phase = crate::custody::CustodyPhase::Held { parts: Some(parts) };
                        (None, None)
                    }
                }
                // 紀錄已不在（理論上不會發生）：不交出，直接關閉。
                None => (Some(crate::custody::CustodyCancel::Release), Some(parts)),
            }
        };
        self.shared.cv.notify_all();
        if let Some(parts) = parts {
            let receipt = parts.close();
            let closed = receipt.closed;
            self.shared
                .finish_custody_close(&by_id, token, receipt, Some(control.clone()));
            return (
                Err(if closed {
                    OpenFailure::Cancelled
                } else {
                    OpenFailure::CloseUnconfirmed(Box::new(OpenFailure::Cancelled))
                }),
                cancel,
            );
        }
        (Ok(()), None)
    }

    fn open_bridge_with(
        &self,
        dev: DevicePath,
        cfg: SerialConfig,
        precheck_holders: bool,
        password_regex: Option<Arc<sw_proto::pyre::PyRegex>>,
        unlock_env: Option<String>,
        control: &ControlSender,
        pre: Option<Preopened>,
        custody_token: Option<u64>,
    ) -> Result<OpenedBridge, OpenFailure> {
        let stopped = || OpenFailure::Other(PalError::plain(PalErrorKind::Io, "daemon stopping"));
        let by_id = lock(&self.io.profile).device_by_id.clone();
        // 接手前關閉 handle（見 `AttachOp` 的未確認關閉盤點）：`closed:false` 以 `CloseUnconfirmed` 包住原失敗交給 actor，
        // manager 端由 `close_before_bridge` 保留阻擋作業。`custody` 為 handle 自帳本認領時的 token（新開者 `None`），
        // 確認關閉即結算該紀錄。
        let close_or_fail = |parts: HandleParts, custody: Option<u64>, failure: OpenFailure| {
            let closed = self.shared.close_before_bridge(&by_id, parts, custody);
            if let Some(token) = custody {
                // 帳本紀錄的關閉終態另交 actor（停止待決時等的是它，`CustodyTerminal`）。
                let _ = control.send(ControlEvent::CustodyTerminal {
                    token,
                    closed,
                    error: None,
                });
            }
            if closed {
                failure
            } else {
                OpenFailure::CloseUnconfirmed(Box::new(failure))
            }
        };
        if lock(&self.shared.inner).stopping {
            if let Some(pre) = pre {
                return Err(close_or_fail(pre.parts, pre.custody, stopped()));
            }
            if let Some(token) = custody_token {
                self.settle_open_no_handle(&by_id, token, control);
            }
            return Err(stopped());
        }
        // wp510 第 13 項：actor 發出 `OpenBridge` 之後 by_id 才登記為未確認關閉（各入口的 actor 端檢查之後）：不開埠，
        // 未交接的預開 handle 一併關閉（Python `_attach_by_id` 開 bridge 前重驗 `_draining_by_ids` 即中止並經
        // `_finish_attach_op` 關閉，`origin/main:sw_core/session_manager.py:4933-4944`）。
        if self.shared.unconfirmed_closes.contains(&by_id) {
            if let Some(pre) = pre {
                return Err(close_or_fail(
                    pre.parts,
                    pre.custody,
                    OpenFailure::CloseBlocked,
                ));
            }
            if let Some(token) = custody_token {
                self.settle_open_no_handle(&by_id, token, control);
            }
            return Err(OpenFailure::CloseBlocked);
        }
        // L3／L4：手動離線 attach 也必須先以目前 catalog 解析，不能先用舊 UART 嘗試開埠。
        if self.profile_generation != self.shared.catalog().generation {
            let changed = OpenFailure::Other(PalError::plain(PalErrorKind::Io, "PROFILE_CATALOG_CHANGED"));
            if let Some(pre) = pre {
                return Err(close_or_fail(pre.parts, pre.custody, changed));
            }
            if let Some(token) = custody_token {
                self.settle_open_no_handle(&by_id, token, control);
            }
            return Err(changed);
        }
        // 新開埠與帳本認領都保留 token：之後 bridge 關閉時結算同一紀錄。
        let fresh_open = pre.is_none();
        let handle_custody = custody_token.or_else(|| pre.as_ref().and_then(|pre| pre.custody));
        let handle: Box<dyn SerialHandle> = match pre {
            Some(pre) if pre.real_path == dev.0 => {
                // Python bridge 啟動時對預開 port 呼叫 `port.configure(self.profile)`：PROBE 以預設設定開啟，
                // 正式 bridge 前套用解析出的 template UART 設定（審查 F59）。後端未支援時沿用開啟時設定。
                match pre.parts.close.configure(&cfg) {
                    Ok(()) => {}
                    Err(error) if error.kind == PalErrorKind::Unsupported => {}
                    Err(error) => {
                        return Err(close_or_fail(
                            pre.parts,
                            pre.custody,
                            OpenFailure::Other(error),
                        ));
                    }
                }
                Box::new(ReassembledHandle(pre.parts))
            }
            other => {
                if let Some(pre) = other {
                    // 舊 handle 未確認關閉時不另開新 handle（Python 作業取消即中止 attach 並經 `_finish_attach_op` 收尾，`:4939-4969`）。
                    let failure = OpenFailure::Other(PalError::plain(
                        PalErrorKind::Io,
                        "預開 UART handle 未確認關閉",
                    ));
                    if let failure @ OpenFailure::CloseUnconfirmed(_) =
                        close_or_fail(pre.parts, pre.custody, failure)
                    {
                        return Err(failure);
                    }
                }
                if precheck_holders {
                    let report = self.shared.uart_excl.probe_holders(&dev.0);
                    if !report.pids.is_empty() {
                        if fresh_open {
                            if let Some(token) = custody_token {
                                self.settle_open_no_handle(&by_id, token, control);
                            }
                        }
                        return Err(OpenFailure::Held(report));
                    }
                }
                match self.shared.serial.open_exclusive_cancellable(&dev, &cfg, &|| self.shared.open_cancelled(&by_id, custody_token)) {
                    Ok(handle) => handle,
                    Err(error) => {
                        if fresh_open {
                            if let Some(token) = custody_token {
                                self.settle_open_no_handle(&by_id, token, control);
                            }
                        }
                        return Err(open_failure(error));
                    }
                }
            }
        };
        if let Some(token) = handle_custody {
            if !self.mark_open_job_taken(&by_id, &dev.0, token) {
                let receipt = HandleParts::split(handle).close();
                let closed = receipt.closed;
                self.shared
                    .finish_custody_close(&by_id, token, receipt, Some(control.clone()));
                return Err(if closed {
                    OpenFailure::Cancelled
                } else {
                    OpenFailure::CloseUnconfirmed(Box::new(OpenFailure::Cancelled))
                });
            }
        }
        if lock(&self.shared.inner).stopping {
            // open 返回時已進 stopping：不交給 actor（零 TX），立即關閉；未確認關閉同樣保留阻擋。
            return Err(close_or_fail(
                HandleParts::split(handle),
                handle_custody,
                stopped(),
            ));
        }
        if self.shared.unconfirmed_closes.contains(&by_id) {
            // 開埠期間 by_id 才登記為未確認關閉：Python `attach_device` 開埠後重驗 `_draining_by_ids`，以 `_finish_attach_op`
            // 關閉剛開的 handle（`origin/main:sw_core/session_manager.py:3576-3588`、`:3614-3631`）；不交給 actor（零 TX）。
            return Err(close_or_fail(
                HandleParts::split(handle),
                handle_custody,
                OpenFailure::CloseBlocked,
            ));
        }
        #[cfg(all(test, feature = "test-fakes"))]
        {
            let hook = lock(&self.shared.open_before_commit).take();
            if let Some(hook) = hook {
                hook();
            }
        }
        // L3：catalog 的提交與 bridge 的提交使用同一 ownership 鎖。
        let mut catalog_commit = lock(&self.shared.inner);
        if self.profile_generation != self.shared.catalog().generation {
            drop(catalog_commit);
            return Err(close_or_fail(HandleParts::split(handle), handle_custody,
                OpenFailure::Other(PalError::plain(PalErrorKind::Io, "PROFILE_CATALOG_CHANGED"))));
        }
        let epoch = self.shared.epochs.next();
        if let Some(token) = handle_custody {
            // adopt 提交點（manager 鎖內，設計 §3.1.4 W3 → W3′）：紀錄已有取消（release、bind、shutdown、改指）就轉 Closing、
            // 關閉而不接手（不啟動 IoWorker、零 TX），關閉終態另以 `CustodyTerminal` 回報；否則提交（`Bridged`），之後的
            // 停止由確認接手的 actor 排空（Python 交接點見 `cancelled` 即中止，`origin/main:sw_core/session_manager.py:5701-5712`）。
            let cancelled = {
                let inner = &mut *catalog_commit;
                match inner
                    .custody
                    .custody
                    .get_mut(&by_id)
                    .filter(|rec| rec.token == token)
                {
                    Some(rec) if rec.cancel.is_none() => {
                        rec.phase = crate::custody::CustodyPhase::Bridged {
                            epoch,
                            worker: None,
                        };
                        false
                    }
                    Some(rec) => {
                        rec.phase = crate::custody::CustodyPhase::Closing {
                            job: "commit-cancel".into(),
                        };
                        true
                    }
                    None => true,
                }
            };
            if cancelled {
                drop(catalog_commit);
                let receipt = HandleParts::split(handle).close();
                let closed = receipt.closed;
                self.shared
                    .finish_custody_close(&by_id, token, receipt, Some(control.clone()));
                return Err(if closed {
                    OpenFailure::Cancelled
                } else {
                    OpenFailure::CloseUnconfirmed(Box::new(OpenFailure::Cancelled))
                });
            }
        }
        // M8：bridge 已在 ownership 鎖內提交，才允許下一次 reload。
        self.io.pending_detection.store(false, Ordering::SeqCst);
        drop(catalog_commit);
        let observers = lock(&self.shared.rx_observers).clone();
        // Python 每次 attach 新建 `UARTBridge`：RX 視窗、速率、總量、最後 RX 時刻一律歸零（審查 F51）。
        let rx = RxShared::new_with_actor_dispatch_gate(
            RX_WINDOW_MAX_CHARS,
            self.shared.clock.mono_ns(),
            self.io.actor_dispatch_gate.clone(),
        );
        #[cfg(feature = "test-fakes")]
        {
            let quiet_mode = *lock(&self.shared.line_quiet_override_ns);
            rx.set_line_quiet_override_for_test(
                quiet_mode.resolve(&lock(&self.io.profile).template.uart),
            );
        }
        // reader 啟動前先裝上此 bridge 的 profile matcher：UART 緩衝區可能已含密碼提示，reader
        // 必須在第一個 RX byte 發布前就能辨識並遞增 prompt generation。
        rx.set_password_prompt_matcher(password_regex, unlock_env);
        let worker = IoWorker::start_observed(
            handle,
            IoWorkerArgs {
                com: self.com.clone(),
                epoch,
                wal: self.shared.wal.clone(),
                rx: rx.clone(),
                fence: self.fence.clone(),
                // P6：哨兵 primary 由 `make_sentinel` 預建並經 hub 登記（取代 2.1 的 reader 哨兵；審查 F43／F30 的
                // console_count／vtty 由 core 的 human.consoles 計算）。
                sentinel: None,
                sentinel_keepalive: None,
                hub: self.hub_tap.as_ref().map(crate::human_console::hub::HubTap::share),
                data: self.data.clone(),
                control: control.clone(),
                clock: self.shared.clock.clone(),
            },
            observers,
        );
        let sentinel = self.make_sentinel();
        let console_endpoint = self.bind_console_listener(epoch);
        let worker_for_opened = if let Some(token) = handle_custody {
            let mut inner = lock(&self.shared.inner);
            let _ = inner.custody.adopt_bridged(token, epoch, worker);
            IoWorker::dummy(epoch, self.shared.wal.clone(), self.fence.clone())
        } else {
            worker
        };
        Ok(OpenedBridge {
            epoch,
            worker: worker_for_opened,
            real_path: dev.0,
            sentinel,
            console_endpoint,
            rx,
        })
    }
}

impl ManagerExec {
    /// H-actor-panic-after-claim（test-fakes）：先在鎖內取出（只取 sid 相符者）再於鎖外呼叫。
    #[cfg(feature = "test-fakes")]
    fn run_adopt_after_claim_hook(&self) {
        let sid = lock(&self.io.sid).clone();
        let hook = {
            let mut slot = lock(&self.shared.adopt_after_claim_hook);
            match slot.as_ref() {
                Some((target, _)) if *target == sid => slot.take().map(|(_, hook)| hook),
                _ => None,
            }
        };
        if let Some(hook) = hook {
            hook();
        }
    }

    fn com(&self) -> String {
        lock(&self.io.profile).com.clone()
    }

    /// 只供測試（test-fakes）：`ClaimForStop` 前後的鉤子（H-release-wait-created、H-claim-pre-exec 於執行前；release 取消確認點
    /// 於執行後）。一次性鉤子先在鎖內取出（只取 sid 相符者）再於鎖外呼叫。
    #[cfg(feature = "test-fakes")]
    fn run_claim_hooks(
        &self,
        cancel: crate::custody::CustodyCancel,
        release_wait: bool,
        pre: bool,
    ) {
        let sid = lock(&self.io.sid).clone();
        let take = |slot: &Mutex<Option<SidTestHook>>| {
            let mut guard = lock(slot);
            match guard.as_ref() {
                Some((target, _)) if *target == sid => guard.take().map(|(_, hook)| hook),
                _ => None,
            }
        };
        if pre {
            if release_wait {
                if let Some(hook) = take(&self.shared.release_wait_created_hook) {
                    hook();
                }
            }
            if let Some(hook) = take(&self.shared.claim_pre_exec_hook) {
                hook();
            }
        } else if cancel == crate::custody::CustodyCancel::Release {
            let hook = lock(&self.shared.placeholder_release_cancel_hook).clone();
            if let Some(hook) = hook {
                hook();
            }
        }
    }

    fn human_tx(
        &mut self,
        tag: crate::human_console::human_tx::HumanTxTag,
        permit: TxPermit,
        payload: Vec<u8>,
        control: &ControlSender,
    ) {
        #[cfg(feature = "test-fakes")]
        if let Some(hub) = &self.hub {
            hub.status
                .human_tx_effects_issued
                .fetch_add(1, Ordering::AcqRel);
        }
        #[cfg(feature = "test-fakes")]
        self.rx.human_tx_before_effect_hook_for_test();
        #[cfg(feature = "test-fakes")]
        let in_flight = self
            .prepared_human_guards
            .pop_front()
            .expect("Effect::HumanTx 缺少 dispatch 實際輸出建立的 in-flight guard");
        #[cfg(not(feature = "test-fakes"))]
        let in_flight = match self.prepared_human_guards.pop_front() {
            Some(guard) => guard,
            None => {
                if !MISSING_DISPATCH_HUMAN_GUARD_WARNED.swap(true, Ordering::AcqRel) {
                    self.shared.warn(format!(
                        "Effect::HumanTx 缺少 dispatch 建立的 guard，使用後備 submit guard（com={}）",
                        self.com()
                    ));
                }
                self.rx.begin_human_submit()
            }
        };
        let epoch = permit.epoch;
        if !self.pumps.contains_key(&epoch) {
            if let Some(worker) = lock(&self.workers).get(&epoch) {
                let pump = crate::human_console::human_tx::HumanTxPump::spawn_with_progress(
                    &self.com(),
                    worker.tx().clone(),
                    Arc::clone(&self.rx),
                    control.clone(),
                    self.hub.as_ref().map(|hub| hub.status.clone()),
                );
                self.pumps.insert(epoch, pump);
            }
        }
        let refused = match self.pumps.get(&epoch) {
            Some(pump) => pump
                .try_submit(tag.clone(), permit.clone(), payload, in_flight)
                .is_err(),
            None => {
                drop(in_flight);
                true
            }
        };
        #[cfg(feature = "test-fakes")]
        if !refused {
            if let Some(hub) = &self.hub {
                hub.status
                    .human_tx_pump_submitted
                    .fetch_add(1, Ordering::AcqRel);
            }
        }
        if refused {
            if self.pumps.contains_key(&epoch) {
                // core 保證同時最多一筆在途；PumpFull 屬不變式違反（07 Task 6 Step 3 第 9 點）。
                self.shared.warn(format!(
                    "human TX pump 已滿（不變式違反），以 NotSubmitted 回報（com={}）",
                    self.com()
                ));
            }
            let report = crate::tx_writer::TxReport {
                op_id: permit.op_id,
                epoch,
                result: TxResult {
                    outcome: TxOutcome::NotSubmitted,
                    error: None,
                },
                wal: None,
                reject: None,
            };
            let _ = control.try_send(ControlEvent::HumanTxCompleted { tag, report });
        }
    }

    /// `StartOp`：交給該 epoch 的 `OpRunner`（Task 14）；無法啟動時以 `SendFailed` 結束 op，避免 actor 永久等待。
    fn start_op(&mut self, grant: OpGrant, spec: OpSpec, control: &ControlSender) {
        let epoch = grant.epoch;
        let op_id = grant.op_id;
        let ran = catch_unwind(AssertUnwindSafe(|| {
            if !self.runners.contains_key(&epoch) {
                let tx = lock(&self.workers).get(&epoch)?.tx().clone();
                let profile = lock(&self.io.profile).clone();
                let ctx = OpCtx {
                    com: self.com(),
                    sid: lock(&self.io.sid).clone(),
                    patterns: TemplatePatterns::for_template(&profile.template),
                    profile,
                    rx: self.rx.clone(),
                    tx,
                    wal: self.shared.wal.clone(),
                    clock: self.shared.clock.clone(),
                    control: control.clone(),
                    rng: Arc::new(fill_random),
                    registry: self.shared.registry.clone(),
                };
                self.runners.insert(epoch, OpRunner::spawn(ctx));
            }
            self.runners.get(&epoch)?.run(grant, spec);
            Some(())
        }));
        if !matches!(ran, Ok(Some(()))) {
            self.shared.warn(format!(
                "session {} 前景 op 無法啟動（op_id={op_id:?}），以 SEND_FAILED 結束",
                self.com()
            ));
            let _ = control.send(ControlEvent::OpFinished {
                op_id,
                epoch,
                outcome: OpOutcome::SendFailed,
                after_rx_seq: None,
            });
        }
    }

    fn start_login(
        &mut self,
        epoch: u64,
        fsm_gen: u64,
        plan: crate::login_fsm::LoginPlan,
        control: &ControlSender,
    ) {
        if matches!(
            plan,
            crate::login_fsm::LoginPlan::None
                | crate::login_fsm::LoginPlan::CredentialsUnresolved { .. }
        ) {
            return;
        }
        let Some(handle) = lock(&self.workers)
            .get(&epoch)
            .map(|worker| worker.tx().clone())
        else {
            return;
        };
        let rx = self.rx.clone();
        let clock = self.shared.clock.clone();
        let profile = lock(&self.io.profile).clone();
        let env = self.shared.env.clone();
        let wal = self.shared.wal.clone();
        let warn = self.shared.warn.clone();
        let yields_to_human_line = self
            .fence
            .with(|f| f.login_yields_to_human_line == Some((epoch, fsm_gen)));
        let control = control.clone();
        // 測試決定性（二）：login thread 是靜止判定的單位；在交出端登記，送出 `LoginFinished` 之後才結束。
        #[cfg(feature = "test-fakes")]
        let settle_unit = clock
            .settle_tracker()
            .map(|tracker| tracker.unit(format!("login {}", profile.com)));
        let _ = std::thread::Builder::new()
            .name(format!("serialwrap-login-{}", profile.com))
            .spawn(move || {
                #[cfg(feature = "test-fakes")]
                let _settle_bound = settle_unit.as_ref().map(sw_pal::fakes::settle::Unit::bind);
                let send = crate::login_fsm::login_tx_sender(
                    handle,
                    epoch,
                    0,
                    fsm_gen,
                );
                let nonce = nonce_hex8;
                let com = profile.com.clone();
                let audit_secret_tx = move |secret_len: usize| {
                    let mut meta = PyDict::new();
                    meta.insert("event", PyValue::from("secret_tx"));
                    meta.insert("secret_len", PyValue::Int(PyInt::Small(secret_len as i128)));
                    let append = wal.append(WalAppendReq {
                        com: &com,
                        dir: "META",
                        source: "system:secret",
                        payload: b"",
                        cmd_id: None,
                        loss_flag: false,
                        meta: Some(meta),
                    });
                    append.ok && !append.loss_flag
                };
                // merge P7（Task 3）：LoginIo 增 cancel／class（Task 7 起由 OpRunner 依 run 種類決定 class）。
                let cancel = crate::uart_bridge::RunCancel::new(&rx);
                let io = crate::login_fsm::LoginIo {
                    rx: &rx,
                    tx: &send,
                    clock: &*clock,
                    nonce: &nonce,
                    audit_secret_tx: &audit_secret_tx,
                    cancel: &cancel,
                    class: crate::tx_writer::TxClass::LoginProbe,
                };
                let run = if yields_to_human_line {
                    crate::login_fsm::run_login_plan_unless_human_line
                } else {
                    crate::login_fsm::run_login_plan
                };
                let result = run(&io, &profile, &plan, &*env);
                // issue 361（OD-121 D7 b）：命中來源只在 debug 等級輸出，只有步驟與規則名稱。
                let matches = rx.take_login_matches();
                if crate::login_wait::login_debug_enabled(env.var("SERIALWRAP_LOG_LEVEL").as_deref()) {
                    for item in matches {
                        warn(item.debug_line(&profile.com));
                    }
                }
                let Some(result) = result else {
                    return;
                };
                let (wm_epoch, wm_seq) = rx.watermark();
                let _ = control.send(ControlEvent::LoginFinished {
                    epoch,
                    fsm_gen,
                    result,
                    after_rx_seq: (wm_epoch == epoch).then_some(wm_seq),
                });
            });
    }
}

/// 開埠工作的種類（`Effect::OpenBridge` 或 `Effect::ClaimCustody`）。
enum OpenJobKind {
    Plain {
        dev: DevicePath,
        cfg: SerialConfig,
        precheck_holders: bool,
        password_regex: Option<Arc<sw_proto::pyre::PyRegex>>,
        unlock_env: Option<String>,
    },
    Custody {
        token: u64,
        dev: DevicePath,
        cfg: SerialConfig,
        password_regex: Option<Arc<sw_proto::pyre::PyRegex>>,
        unlock_env: Option<String>,
    },
}

impl ManagerExec {
    /// 沒有可用的 ConsoleHub（先前建立失敗，或執行緒已結束）時建立一個；建不起來就維持沒有，下次開埠或 `console-attach`
    /// 再試。目前的 bridge 不重開：它的 reader 仍拿著舊入口，RX 由新 hub 接手。
    fn ensure_console_hub(&mut self, tx: &ControlSender) {
        let waiting = match self.hub.take() {
            Some(hub) if !hub.has_ended() => {
                self.hub = Some(hub);
                return;
            }
            Some(ended) => {
                self.hub_generation = ended.close_generation();
                // listener 隨舊 hub 關閉，舊端點不得沿用。
                *lock(&self.io.console_binding) = None;
                Some(ended.status.clone())
            }
            None => self.hub_waiting.take(),
        };
        match crate::human_console::hub::spawn_hub_with_generation(
            self.com(), self.shared.console.clone(), tx.clone(), self.data.clone(),
            self.shared.clock.clone(), self.hub_input_epoch.clone(), self.hub_generation,
        ) {
            Ok(hub) => {
                if let Some(waiting) = waiting { waiting.succeed(hub.tap()); }
                self.hub = Some(Arc::new(hub));
            }
            // 未提供 console 的 PAL 以 Unsupported 表示能力缺席，沿用初建時的靜默行為。
            Err(error) if error.kind == PalErrorKind::Unsupported => {}
            Err(error) => {
                self.shared.warn(format!("console hub 建立失敗：{error:?}；下次 attach 重試"));
                self.hub_waiting = Some(waiting.unwrap_or_default());
            }
        }
        *lock(&self.io.hub) = self.hub.clone();
    }

    /// 代替 hub 送回輸入屏障。data lane 滿時由另一條執行緒等空位：本執行緒就是 data lane 的消費者，不能在這裡等；
    /// 不送則 console 的輸入會一直被丟棄。執行緒也建不起來時留下 token，由 [`Self::retry_input_barrier`] 再送：lane 是滿的，
    /// 本執行緒必定還會處理下一筆事件。
    fn answer_input_barrier(&mut self, token: u64) {
        self.unanswered_barrier = None;
        let answer = DataEvent::ConsoleInputBarrier { token, dropped: Vec::new() };
        let Err(crossbeam_channel::TrySendError::Full(answer)) = self.data.try_send(answer) else { return };
        let data = self.data.clone();
        let spawn = || {
            #[cfg(feature = "test-fakes")]
            if self.fail_barrier_thread {
                return Err(std::io::Error::from(std::io::ErrorKind::WouldBlock));
            }
            std::thread::Builder::new()
                .name(format!("serialwrap-barrier-{}", self.com()))
                .spawn(move || { let _ = data.send(answer); })
        };
        if let Err(error) = spawn() {
            self.unanswered_barrier = Some(token);
            self.shared.warn(format!("console 輸入屏障的執行緒建立失敗（com={}）：{error}；有空位時再送", self.com()));
        }
    }

    /// 補送 [`Self::answer_input_barrier`] 沒送出的屏障；還是滿的就等下一筆事件。
    fn retry_input_barrier(&mut self) {
        let Some(token) = self.unanswered_barrier else { return };
        let answer = DataEvent::ConsoleInputBarrier { token, dropped: Vec::new() };
        if !matches!(self.data.try_send(answer), Err(crossbeam_channel::TrySendError::Full(_))) {
            self.unanswered_barrier = None;
        }
    }

    /// 新 bridge 的 reader 要用的 ConsoleHub 入口。
    fn reader_tap(&self) -> Option<crate::human_console::hub::HubTap> {
        use crate::human_console::hub::HubTap;
        match (&self.hub, &self.hub_waiting) {
            (Some(hub), _) => Some(hub.tap()),
            (None, waiting) => waiting.clone().map(HubTap::vacant),
        }
    }

    /// 把開埠工作交給本 session 的開埠工作者；結果以 `BridgeOpened` 回送（actor 已結束時交回收者排空）。
    fn submit_open_job(&mut self, tx: &ControlSender, kind: OpenJobKind) {
        self.ensure_console_hub(tx);
        let ctx = OpenCtx {
            profile_generation: self.io.profile_generation.load(Ordering::SeqCst),
            shared: self.shared.clone(),
            io: self.io.clone(),
            fence: self.fence.clone(),
            data: self.data.clone(),
            com: self.com(),
            hub: self.hub.clone(),
            hub_tap: self.reader_tap(),
            actor_id: self.actor_id,
        };
        let control = tx.clone();
        let opened_rx = self.opened_rx.clone();
        let detection_window = PendingDetectionGuard(Some(self.io.clone()));
        let submitted = self.open_jobs.submit(Box::new(move || {
            let result = match kind {
                OpenJobKind::Plain {
                    dev,
                    cfg,
                    precheck_holders,
                    password_regex,
                    unlock_env,
                } => ctx.open_bridge(
                    dev,
                    cfg,
                    precheck_holders,
                    password_regex,
                    unlock_env,
                    &control,
                ),
                OpenJobKind::Custody {
                    token,
                    dev,
                    cfg,
                    password_regex,
                    unlock_env,
                } => {
                    ctx.open_bridge_custody(token, dev, cfg, password_regex, unlock_env, &control)
                }
            };
            if let Ok(opened) = &result {
                lock(&opened_rx).insert(opened.epoch, opened.rx.clone());
                #[cfg(feature = "test-fakes")]
                {
                    let sid = lock(&ctx.io.sid).clone();
                    let hook = {
                        let mut slot = lock(&ctx.shared.open_job_post_commit_hook);
                        match slot.as_ref() {
                            Some((target, _)) if *target == sid => {
                                slot.take().map(|(_, hook)| hook)
                            }
                            _ => None,
                        }
                    };
                    if let Some(hook) = hook {
                        hook();
                    }
                }
            }
            // 結果已確定；必須在 actor 接收結果並開始下一次 attach 之前關閉舊窗口。
            drop(detection_window);
            let sent = control.send(ControlEvent::BridgeOpened {
                epoch_hint: 0,
                result,
            });
            // actor 已結束（開埠期間 session 被移除）：沒有人會 adopt／drain，送交回收者排空並依回條結算終態。
            if let Err(crossbeam_channel::SendError(ControlEvent::BridgeOpened {
                result: Ok(opened),
                ..
            })) = sent
            {
                lock(&opened_rx).remove(&opened.epoch);
                let by_id = lock(&ctx.io.profile).device_by_id.clone();
                let mut inner = lock(&ctx.shared.inner);
                let token_and_worker =
                    inner
                        .custody
                        .custody
                        .get(&by_id)
                        .map(|r| r.token)
                        .and_then(|token| {
                            let w = inner.custody.claim_bridged_worker(token, opened.epoch).ok();
                            w.map(|worker| (token, worker))
                        });
                drop(inner);
                if let Some((token, worker)) = token_and_worker {
                    // 回收者已停止時退回就地收尾（審查 P8-6a679fb-4）。
                    crate::custody::send_reclaim_or_finish(
                        &ctx.shared.reaper_cmd_tx,
                        ctx.actor_id,
                        token,
                        opened.epoch,
                        crate::custody::ReclaimWorker::Real(worker),
                        Some(&control),
                    );
                } else {
                    opened
                        .worker
                        .finish_async(crate::drain::StopId(0), control.clone());
                }
            }
        }));
        if !submitted {
            let _ = tx.send(ControlEvent::BridgeOpened {
                epoch_hint: 0,
                result: Err(OpenFailure::Other(PalError::plain(
                    PalErrorKind::Io,
                    "開埠工作者無法受理",
                ))),
            });
        }
    }

    /// `Effect::OpenPlaceholderRaw`：交給本 session 的開埠工作者；結果以 `PlaceholderOpened` 回送。actor 已結束（送不出去）
    /// 時，存回帳本的 handle 由開埠工作自行轉 Closing 並關閉（設計 §3.1.5 W1 Raw、DR-1 h）。
    fn submit_placeholder_open_job(
        &mut self,
        tx: &ControlSender,
        token: u64,
        dev: DevicePath,
        cfg: SerialConfig,
        precheck_holders: bool,
    ) {
        let ctx = OpenCtx {
            profile_generation: self.io.profile_generation.load(Ordering::SeqCst),
            shared: self.shared.clone(),
            io: self.io.clone(),
            fence: self.fence.clone(),
            data: self.data.clone(),
            com: self.com(),
            hub: self.hub.clone(),
            hub_tap: self.reader_tap(),
            actor_id: self.actor_id,
        };
        let control = tx.clone();
        let submitted = self.open_jobs.submit(Box::new(move || {
            let (result, cancel) =
                ctx.open_placeholder_raw(token, dev, cfg, precheck_holders, &control);
            let handed = result.is_ok();
            let sent = control.send(ControlEvent::PlaceholderOpened {
                token,
                result,
                cancel,
            });
            if sent.is_err() && handed {
                let by_id = lock(&ctx.io.profile).device_by_id.clone();
                let parts = {
                    let mut inner = lock(&ctx.shared.inner);
                    match inner
                        .custody
                        .custody
                        .get_mut(&by_id)
                        .filter(|rec| rec.token == token)
                    {
                        Some(rec) => match std::mem::replace(
                            &mut rec.phase,
                            crate::custody::CustodyPhase::Closing {
                                job: "placeholder-undelivered".into(),
                            },
                        ) {
                            crate::custody::CustodyPhase::Held { parts } => {
                                rec.owner = crate::custody::CustodyOwner::Reaper;
                                parts
                            }
                            other => {
                                rec.phase = other;
                                None
                            }
                        },
                        None => None,
                    }
                };
                if let Some(parts) = parts {
                    ctx.shared.spawn_custody_closer(by_id, token, parts, None);
                }
            }
        }));
        if !submitted {
            let _ = tx.send(ControlEvent::PlaceholderOpened {
                token,
                result: Err(OpenFailure::CloseBlocked),
                cancel: None,
            });
        }
    }

    /// `Effect::PrepareHandoffWorker`（設計 §3.1.4 W1 第 2 步、D3）：預配帳本 token、建立 dynamic_only 交接作業與尚未放行的
    /// worker 執行緒；建立失敗告警（含 by_id）並回報 `can't start new thread`（Python `worker.start()` 的 RuntimeError，
    /// `origin/main:sw_core/session_manager.py:3633-3637`、`:4147-4150`）。
    fn prepare_handoff_worker(&mut self, feedback: &mut std::collections::VecDeque<ControlEvent>) {
        let by_id = lock(&self.io.profile).device_by_id.clone();
        let token = lock(&self.shared.inner).custody.alloc_token();
        // 作業 token 與帳本 token 相同：退休落盤失敗留下的 parked 作業以此配對帳本紀錄（bind、熱插、release 的 parked 續行）。
        let mut op = AttachOp::new(&by_id, &self.shared.unconfirmed_closes, false, true, None);
        op.token = token;
        let result = match self.shared.prepare_attach_worker(&by_id, &op) {
            Ok(worker) => {
                lock(&self.shared.inner).prepared.insert(
                    token,
                    PreparedHandoff {
                        op,
                        worker,
                        watch_path: None,
                        device_cancelled: false,
                    },
                );
                Ok(())
            }
            Err(_) => Err(THREAD_START_FAILED.to_string()),
        };
        feedback.push_back(ControlEvent::HandoffWorkerPrepared { token, result });
    }

    /// `Effect::RetirePlaceholder`（設計 §3.1.4 W1 第 5 步）：在佔位 actor 執行緒上、manager 鎖內驗證並退休（Python 退休與
    /// 驗證在同一鎖區段，`origin/main:sw_core/session_manager.py:3573-3612`；OSError 路徑 `:3527-3553`）；鎖外落盤，成功才放行
    /// 交接 worker（handle 留在帳本由 worker 認領），失敗回 EXC、不回滾，handle 依 D2 存回 `Held{Parked}`（有取消時關閉）。
    fn retire_placeholder(
        &mut self,
        token: u64,
        kind: crate::session_core::RetireKind,
        real_path: &str,
        tx: &ControlSender,
        feedback: &mut std::collections::VecDeque<ControlEvent>,
    ) {
        use crate::mailbox::RetireOutcome;
        let sid = lock(&self.io.sid).clone();
        let by_id = lock(&self.io.profile).device_by_id.clone();
        #[cfg(feature = "test-fakes")]
        {
            let hook = {
                let mut slot = lock(&self.shared.placeholder_retire_pre_commit_hook);
                match slot.as_ref() {
                    Some((key, _)) if *key == sid => slot.take().map(|(_, hook)| hook),
                    _ => None,
                }
            };
            if let Some(hook) = hook {
                hook();
            }
        }
        let opened = kind == crate::session_core::RetireKind::Opened;
        let frozen = self.shared.registry.admission_gate().handoff_freeze_state()
            != crate::admission::HandoffFreezeState::Open;
        let mut inner = lock(&self.shared.inner);
        let prepared = inner.prepared.remove(&token);
        let entry_ok = inner.sessions.get(&sid).is_some_and(|entry| {
            Arc::ptr_eq(&entry.io, &self.io)
                && entry.released_placeholder
                && entry.profile.device_by_id == by_id
        });
        let (record_ok, record_device_ok, record_cancel) = match inner.custody.pending_for(&by_id) {
            Some(crate::custody::CustodyBarrier::Pending(rec)) if rec.token == token => (
                matches!(rec.phase, crate::custody::CustodyPhaseSnapshot::Held)
                    && rec.cancel.is_none()
                    && rec.owner
                        == crate::custody::CustodyOwner::Session {
                            actor: self.actor_id,
                        }
                    && inner.custody.get_custody(&by_id).is_some_and(|held| {
                        matches!(
                            held.phase,
                            crate::custody::CustodyPhase::Held { parts: Some(_) }
                        )
                    }),
                inner.device_path(&by_id) == Some(rec.real_path.as_str()),
                rec.cancel,
            ),
            _ => (false, inner.device_path(&by_id).is_some(), None),
        };
        // 本次作業的裝置取消在此與退休同一鎖區段消費（`prepared` 已自表移出）：登記開埠後曾改指或離線即不退休，即使退休
        // 當下已改回原路徑（Python 取消不可撤銷，OSError 收尾在同一鎖區段讀 `op.cancelled` 決定是否退休，
        // `origin/main:sw_core/session_manager.py:3527-3533`、`:4031-4034`；審查 P8-a07fdfb-1）。
        let device_cancelled = prepared
            .as_ref()
            .is_some_and(|handoff| handoff.device_cancelled);
        // 無 handle（OSError）的退休沒有帳本紀錄可對照（開埠工作已以 NoHandle 結算）：另在鎖內核對裝置仍指向本次開埠的原路徑。
        let device_ok = if opened {
            record_device_ok
        } else {
            inner.device_path(&by_id) == Some(real_path)
        };
        let valid = !inner.stopping
            && !frozen
            && entry_ok
            && device_ok
            && !device_cancelled
            && prepared.is_some()
            && (!opened || record_ok);
        if !valid {
            // Python 只在開埠成功後判「device」（`origin/main:sw_core/session_manager.py:3573-3577`）；OSError 路徑被取消一律回
            // SESSION_RECOVERING（`:3529-3531`、`:3561-3567`）。
            let device = opened
                && (!device_ok || record_cancel == Some(crate::custody::CustodyCancel::Device));
            let parts = if opened {
                inner
                    .custody
                    .custody
                    .get_mut(&by_id)
                    .filter(|rec| rec.token == token)
                    .and_then(|rec| {
                        match std::mem::replace(
                            &mut rec.phase,
                            crate::custody::CustodyPhase::Closing {
                                job: "retire-invalid".into(),
                            },
                        ) {
                            crate::custody::CustodyPhase::Held { parts: Some(parts) } => {
                                Some(parts)
                            }
                            other => {
                                rec.phase = other;
                                None
                            }
                        }
                    })
            } else {
                None
            };
            // watcher 可能已取走 parts 並正在 close；等待依帳本決定，與所有權位置無關。
            let closing = matches!(
                inner.custody.pending_for(&by_id),
                Some(crate::custody::CustodyBarrier::Pending(_))
            );
            drop(inner);
            if let Some(parts) = parts {
                self.shared
                    .spawn_custody_closer(by_id, token, parts, Some(tx.clone()));
            }
            feedback.push_back(ControlEvent::RetireResult {
                token,
                outcome: RetireOutcome::Invalid { device, closing },
            });
            return;
        }
        let PreparedHandoff { op, worker, .. } = prepared.expect("已驗證 prepared worker");
        if opened {
            // 紀錄改歸交接 worker（ext 為 None，C6：退休後的佔位不會碰到它）；handle 留在帳本由 worker 以 `Held` 認領（C1′
            // 同 token 一路交給正式 session，B-6）。
            if let Some(rec) = inner.custody.custody.get_mut(&by_id) {
                rec.owner =
                    crate::custody::CustodyOwner::Worker(format!("placeholder-handoff:{token}"));
            }
        }
        inner.inflight.insert(by_id.clone(), op.clone());
        let retired = Shared::retire_released_placeholder_locked(&mut inner, &sid, &by_id);
        drop(inner);
        self.shared.cv.notify_all();
        let persisted = self.shared.persist_placeholder_retirement(&sid);
        drop(retired);
        #[cfg(feature = "test-fakes")]
        {
            let hook = {
                let mut slot = lock(&self.shared.placeholder_retire_post_persist_hook);
                match slot.as_ref() {
                    Some((key, _)) if *key == by_id => slot.take().map(|(_, hook)| hook),
                    _ => None,
                }
            };
            if let Some(hook) = hook {
                hook();
            }
        }
        match persisted {
            Ok(()) => {
                worker.start();
                feedback.push_back(ControlEvent::RetireResult {
                    token,
                    outcome: RetireOutcome::Retired,
                });
            }
            Err(error) => {
                // Python `_save_state()` 例外穿出 RPC，退休不回滾、不放行 worker（`:3633-3637`）。handle 依 D2 存回 parked；
                // 已 stopping、已取消或裝置已改變時照 Python 的收尾直接關閉（`shutdown_drain` `:1218-1227`、`update_devices`
                // `:4045-4063`）。OSError 路徑沒有 handle，作業移出在途表（COM 保留在 `pending_com`，`:3548`、`:3556`）。
                // 0.5.3 收斂（Q1、Q2、Q5）：落盤期間這塊板已改綁給既有 session，或有 release、插回、再 attach 的要求登記在這個仍
                // 在途的作業上：放行已備妥的交接 worker 走一般流程（交給該 session，或關閉後結算等待、重新起作業），不在這裡
                // 另寫一套，否則那些要求沒有人推進。
                let mut run_worker = false;
                let close = {
                    let mut inner = lock(&self.shared.inner);
                    let same_op = inner
                        .inflight
                        .get(&by_id)
                        .is_some_and(|current| Arc::ptr_eq(&current.cancelled, &op.cancelled));
                    run_worker |= same_op
                        && (op.has_waiters()
                            || inner
                                .session_by_id(&by_id)
                                .is_some_and(|entry| !entry.released_placeholder));
                    let park = opened
                        && same_op
                        && !inner.stopping
                        && !op.cancelled.load(Ordering::SeqCst)
                        && inner.custody.get_custody(&by_id).is_some_and(|rec| {
                            rec.token == token
                                && rec.cancel.is_none()
                                && matches!(
                                    rec.phase,
                                    crate::custody::CustodyPhase::Held { parts: Some(_) }
                                )
                                && inner.device_path(&by_id) == Some(rec.real_path.as_str())
                        });
                    if run_worker {
                        None
                    } else if park {
                        op.set_custody_token(token);
                        op.parked.store(true, Ordering::SeqCst);
                        if let Some(rec) = inner.custody.custody.get_mut(&by_id) {
                            rec.owner = crate::custody::CustodyOwner::Parked;
                        }
                        None
                    } else {
                        if same_op {
                            inner.inflight.remove(&by_id);
                        }
                        inner
                            .custody
                            .custody
                            .get_mut(&by_id)
                            .filter(|rec| rec.token == token)
                            .and_then(|rec| {
                                match std::mem::replace(
                                    &mut rec.phase,
                                    crate::custody::CustodyPhase::Closing {
                                        job: "retire-persist-failed".into(),
                                    },
                                ) {
                                    crate::custody::CustodyPhase::Held { parts: Some(parts) } => {
                                        rec.owner = crate::custody::CustodyOwner::Reaper;
                                        Some(parts)
                                    }
                                    other => {
                                        rec.phase = other;
                                        None
                                    }
                                }
                            })
                    }
                };
                self.shared.cv.notify_all();
                if let Some(parts) = close {
                    self.shared
                        .spawn_custody_closer(by_id.clone(), token, parts, None);
                }
                if run_worker {
                    worker.start();
                } else {
                    drop(worker);
                }
                feedback.push_back(ControlEvent::RetireResult {
                    token,
                    outcome: RetireOutcome::PersistFailed(error),
                });
            }
        }
    }

    /// `Effect::ClaimOffered`（`AcceptCustody` 已接受）：在 manager 鎖內把 `token` 的帳本紀錄轉為本 session 所有。parked
    /// 以 C1′ 同 token 認領給本 session 的開埠工作（`Taken{OpenJob}`，handle 放入 `io.preopened`，自在途表移出 parked
    /// 作業）；worker 存入的紀錄（`Held{Worker}`）改 owner。紀錄已不可認領時不動（開埠工作回 `CloseBlocked`）。
    fn claim_offered(&mut self, token: u64) {
        let by_id = lock(&self.io.profile).device_by_id.clone();
        let mut inner = lock(&self.shared.inner);
        if !inner
            .sessions
            .values()
            .any(|entry| entry.actor_id == self.actor_id && Arc::ptr_eq(&entry.io, &self.io))
        {
            return;
        }
        let Some(rec) = inner
            .custody
            .get_custody(&by_id)
            .filter(|rec| rec.token == token)
        else {
            return;
        };
        let held = matches!(rec.phase, crate::custody::CustodyPhase::Held { .. });
        // parked 只在帳本確實持有 handle（`Held{parts: Some}`）時認領（審查 P8-03333f7-2；理由同 `claim_parked_locked`）。
        let parked_with_parts = matches!(
            rec.phase,
            crate::custody::CustodyPhase::Held { parts: Some(_) }
        );
        let rec_path = rec.real_path.clone();
        match rec.owner.clone() {
            crate::custody::CustodyOwner::Parked if parked_with_parts => {
                let parked_op = inner
                    .inflight
                    .get(&by_id)
                    .is_some_and(|op| op.token == token && op.parked.swap(false, Ordering::SeqCst));
                if !parked_op {
                    return;
                }
                inner.inflight.remove(&by_id);
                let taker = crate::custody::CustodyTaker::OpenJob {
                    actor: self.actor_id,
                };
                if let Ok((token, Some(parts))) =
                    inner.custody.claim_parked(&by_id, &rec_path, taker)
                {
                    *lock(&self.io.preopened) = Some(Preopened::claimed(rec_path, parts, token));
                }
                drop(inner);
                self.shared.cv.notify_all();
            }
            crate::custody::CustodyOwner::Worker(_) if held => {
                if let Some(rec) = inner.custody.custody.get_mut(&by_id) {
                    rec.owner = crate::custody::CustodyOwner::Session {
                        actor: self.actor_id,
                    };
                }
            }
            crate::custody::CustodyOwner::Session { actor } if actor == self.actor_id => {}
            _ => {}
        }
    }

    fn adopt_console(
        &mut self,
        token: u64,
        client_id: String,
        client_lifetime: u64,
        label: String,
        response: Option<PyDict>,
        tx: &ControlSender,
        feedback: &mut VecDeque<ControlEvent>,
    ) {
        let pending = lock(&self.io.pending_pty).remove(&token);
        if pending.is_some() {
            self.ensure_console_hub(tx);
        }
        let adopted = match (self.hub.as_ref(), pending) {
            (Some(hub), Some(pending)) => {
                let mut pending_state = lock(&pending.state);
                if !matches!(pending_state.outcome, PendingPtyOutcome::Pending) {
                    false
                } else if let Some(pair) = pending_state.pair.take() {
                    let sent = hub.adopt_pty(client_id.clone(), client_lifetime, label, pair);
                    pending_state.outcome =
                        if sent { PendingPtyOutcome::Adopted(response) } else { PendingPtyOutcome::Failed };
                    sent
                } else {
                    pending_state.outcome = PendingPtyOutcome::Failed;
                    false
                }
            }
            (None, Some(pending)) => {
                let mut pending_state = lock(&pending.state);
                pending_state.outcome = PendingPtyOutcome::Failed;
                drop(pending_state.pair.take());
                false
            }
            (_, None) => false,
        };
        if !adopted {
            // 未交給 hub 的 client 只能用 detach 結算，才能一併清除 raw owner 與 human lease。
            self.shared.warn(format!(
                "console 註冊失敗（com={} client_id={client_id}）：PTY 不存在或 hub 已結束",
                self.com()
            ));
            let (reply, _ignored) = crossbeam_channel::bounded(1);
            let detach = ControlEvent::Request {
                req: SessionRequest::ConsoleDetach {
                    client_id: client_id.clone(),
                },
                reply,
            };
            // 立即回饋先於 actor 下一筆 mailbox 事件處理，不會被有界 control/data lane 滿載丟棄。
            feedback.push_back(detach);
        }
        #[cfg(feature = "test-fakes")]
        if adopted {
            let sid = lock(&self.io.sid).clone();
            let hook = {
                let mut slot = lock(&self.shared.console_adopt_after_handoff_hook);
                match slot.as_ref() {
                    Some((target, _)) if target == &sid => {
                        slot.take().map(|(_, hook)| hook)
                    }
                    _ => None,
                }
            };
            if let Some(hook) = hook {
                hook();
            }
        }
    }
}

// SC-40 P6：session 移除／daemon 停止必須等 listener 真正關閉，才算 actor 已退出。
impl Drop for ManagerExec {
    fn drop(&mut self) {
        if let Some(hub) = self.hub.take() {
            hub.shutdown();
            if let Some(join) = lock(&hub.join).take() { let _ = join.join(); }
        }
    }
}

impl EffectExecutor for ManagerExec {
    fn pending_custody(&self) -> Option<crate::custody::CustodyBarrier> {
        let by_id = lock(&self.io.profile).device_by_id.clone();
        lock(&self.shared.inner).custody.pending_for(&by_id)
    }
    fn dispatch_gate(&self) -> Option<Arc<crate::uart_bridge::ActorDispatchGate>> {
        Some(self.rx.actor_dispatch_gate())
    }
    fn prepare_effects(&mut self, effects: &[Effect]) {
        debug_assert!(self.prepared_human_guards.is_empty());
        #[cfg(feature = "test-fakes")]
        self.rx.dispatch_before_guard_registration_hook_for_test();
        let mut effect_rx = self.rx.clone();
        for effect in effects {
            match effect {
                Effect::AdoptBridge { epoch, .. } => {
                    if let Some(next_rx) = lock(&self.opened_rx).get(epoch).cloned() {
                        next_rx.activate_epoch(*epoch);
                        effect_rx = next_rx;
                    }
                }
                Effect::HumanTx { .. } => {
                    self.prepared_human_guards
                        .push_back(effect_rx.begin_human_tx_effect());
                }
                _ => {}
            }
        }
    }
    fn finish_event(&mut self) {
        self.prepared_human_guards.clear();
        self.retry_input_barrier();
    }
    /// `Effect::ClaimForStop` 在 actor 執行緒上、manager 鎖內處理本 session 的帳本紀錄，結果以立即回饋
    /// `CustodyClaimed` 先於下一個 mailbox 事件交回 actor（設計 §3.1.2 C4、C5）；交出的 handle 交關閉工作者。
    fn execute_with_feedback(
        &mut self,
        e: Effect,
        tx: &ControlSender,
        safety: &ControlSender,
        feedback: &mut std::collections::VecDeque<ControlEvent>,
    ) {
        match e {
            Effect::PrepareSessionEvent(event) => {
                let com = self.com();
                for observer in lock(&self.shared.rx_observers).iter() {
                    observer.prepare_session_event(&com, event);
                }
            }
            Effect::SessionEvent(event) => {
                let com = self.com();
                let mut delivered = true;
                for observer in lock(&self.shared.rx_observers).iter() {
                    delivered &= observer.on_session_event(&com, event);
                }
                feedback.push_back(ControlEvent::SessionEventDelivered { name: event, delivered });
            }

            Effect::ConsoleAdopt {
                token,
                client_id,
                client_lifetime,
                label,
                response,
            } => self.adopt_console(
                token,
                client_id,
                client_lifetime,
                label,
                response,
                tx,
                feedback,
            ),
            Effect::PrepareHandoffWorker => self.prepare_handoff_worker(feedback),
            Effect::RetirePlaceholder {
                token,
                kind,
                real_path,
            } => self.retire_placeholder(token, kind, &real_path, tx, feedback),
            Effect::ClaimForStop {
                token,
                cancel,
                release_deadline,
            } => {
                #[cfg(feature = "test-fakes")]
                self.run_claim_hooks(cancel, release_deadline.is_some(), true);
                let (outcome, parts) = {
                    let mut inner = lock(&self.shared.inner);
                    Shared::claim_custody_for_stop_locked(
                        &mut inner,
                        Some(&self.io),
                        token,
                        cancel,
                        release_deadline,
                    )
                };
                feedback.push_back(ControlEvent::CustodyClaimed { token, outcome });
                if let Some((by_id, parts)) = parts {
                    self.shared
                        .spawn_custody_closer(by_id, token, parts, Some(tx.clone()));
                }
                self.shared.cv.notify_all();
                #[cfg(feature = "test-fakes")]
                self.run_claim_hooks(cancel, release_deadline.is_some(), false);
            }
            Effect::ClaimByIdForRelease {
                by_id,
                release_deadline,
            } => {
                let sid = lock(&self.io.sid).clone();
                let (claims, close) = {
                    let mut inner = lock(&self.shared.inner);
                    Shared::claim_by_id_for_release_locked(
                        &mut inner,
                        &sid,
                        &by_id,
                        release_deadline,
                    )
                };
                feedback.push_back(ControlEvent::ReleaseClaimed {
                    by_id: by_id.clone(),
                    claims,
                });
                if let Some(pre) = close {
                    self.shared.spawn_release_claim_closer(by_id, pre);
                }
                self.shared.cv.notify_all();
            }
            Effect::PollCustody { tokens } => {
                // 設計 C4 的補收（`TimerEvent::CustodyPoll`）：W6 的 offer 或終態通知送不出去時，由 actor 自己查帳本。紀錄已是
                // 本 session 的 `Held`（未取消）→ 補送 `CustodyOffer`；紀錄已轉 CloseFailed，或已移除且有終態／tombstone →
                // 補送 `CustodyTerminal`。資源收尾類效果：只查詢，不改帳本。
                let inner = lock(&self.shared.inner);
                for token in tokens {
                    match inner.custody.get_custody_by_token(token) {
                        Some(rec) => match &rec.phase {
                            crate::custody::CustodyPhase::Held { parts: Some(_) }
                                if rec.cancel.is_none()
                                    && rec.owner
                                        == crate::custody::CustodyOwner::Session {
                                            actor: self.actor_id,
                                        } =>
                            {
                                feedback.push_back(ControlEvent::CustodyOffer { token });
                            }
                            crate::custody::CustodyPhase::CloseFailed { error } => {
                                feedback.push_back(ControlEvent::CustodyTerminal {
                                    token,
                                    closed: false,
                                    error: Some(error.clone()),
                                });
                            }
                            _ => {}
                        },
                        None => {
                            let terminal =
                                inner
                                    .custody
                                    .terminals
                                    .get(&token)
                                    .map(|terminal| match &terminal.handle {
                                        crate::custody::TerminalHandle::Failed { error } => {
                                            (false, Some(error.clone()))
                                        }
                                        _ => (true, None),
                                    });
                            let terminal = terminal.or_else(|| {
                                inner
                                    .custody
                                    .tombstones
                                    .contains(&token)
                                    .then_some((true, None))
                            });
                            if let Some((closed, error)) = terminal {
                                feedback.push_back(ControlEvent::CustodyTerminal {
                                    token,
                                    closed,
                                    error,
                                });
                            }
                        }
                    }
                }
            }
            other => self.execute(other, tx, safety),
        }
    }

    fn execute(&mut self, e: Effect, tx: &ControlSender, safety: &ControlSender) {
        #[cfg(feature = "test-fakes")]
        {
            // 先在鎖內取出（只取 sid 相符者）再於鎖外呼叫：鉤子 panic 時不持有 guard，也不影響其他 session。
            let sid = lock(&self.io.sid).clone();
            let hook = {
                let mut slot = lock(&self.shared.executor_unwind_hook);
                match slot.as_ref() {
                    Some((target, _)) if *target == sid => slot.take().map(|(_, hook)| hook),
                    _ => None,
                }
            };
            if let Some(hook) = hook {
                hook();
            }
        }
        match e {
            Effect::WatchBindConsole { reply, receipt } => {
                self.bind_console_watches.push(ConsoleBindWatch { reply, sender: receipt, retired: None });
            }
            Effect::Reply(reply, result) => {
                #[cfg(feature = "test-fakes")]
                if let Ok(response) = &result {
                    let observer = lock(&self.shared.reply_observer).clone();
                    if let Some((sid, observe)) = observer {
                        if sid == *lock(&self.io.sid) {
                            observe(response);
                        }
                    }
                }
                if let Some(index) = self.bind_console_watches.iter().position(|watch| watch.reply.same_channel(&reply)) {
                    let watch = self.bind_console_watches.remove(index);
                    let _ = watch.sender.try_send(watch.retired);
                }
                let _ = reply.try_send(result);
            }
            Effect::PublishBinding { by_id, bind_gen } => {
                if lock(&self.io.profile).device_by_id != by_id {
                    // P11：全新 hub 與通道；actor 只登記回條，RPC／開埠工作在 actor 外等待。
                    if let Some(old) = self.hub.take() {
                        self.hub_generation = old.close_generation() + 1;
                        let retired = Arc::new(ConsoleRetirement {
                            closed: old.closed.clone(),
                            port: lock(&self.io.console_binding).as_ref()
                                .and_then(|binding| binding.endpoint.as_ref())
                                .and_then(|endpoint| endpoint.rsplit(':').next()?.parse().ok()),
                            deadline: Instant::now() + Duration::from_secs(2),
                        });
                        let mut retiring = lock(&self.shared.console_retirements);
                        retiring.retain(|item| item.closed.try_recv() != Err(crossbeam_channel::TryRecvError::Disconnected));
                        retiring.push(retired.clone());
                        for watch in &mut self.bind_console_watches {
                            if watch.retired.is_none() { watch.retired = Some(retired.clone()); }
                        }
                        old.shutdown();
                    } else {
                        // 沒有舊 hub（先前建立失敗）時 actor 照樣前進一代；不跟著前進，之後重建的 hub 送出的連線都會被當成過期。
                        self.hub_generation += 1;
                        self.hub_waiting = None;
                    }
                    self.ensure_console_hub(tx);
                    *lock(&self.io.console_binding) = None;
                }
                let mut inner = lock(&self.shared.inner);
                // 只接受本世代 actor 的事實；舊 actor 不得覆寫同 sid 的後繼。
                if let Some(entry) = inner
                    .sessions
                    .values_mut()
                    .find(|e| e.actor_id == self.actor_id)
                {
                    entry.binding_generation = bind_gen;
                    entry.profile.device_by_id = by_id.clone();
                    lock(&entry.io.profile).device_by_id = by_id;
                    inner.deliverer.cancel_obligations_for_actor(self.actor_id);
                }
            }
            Effect::OpenBridge {
                dev,
                cfg,
                precheck_holders,
                password_regex,
                unlock_env,
            } => self.submit_open_job(
                tx,
                OpenJobKind::Plain {
                    dev,
                    cfg,
                    precheck_holders,
                    password_regex,
                    unlock_env,
                },
            ),
            Effect::ClaimCustody {
                token,
                dev,
                cfg,
                password_regex,
                unlock_env,
            } => {
                self.submit_open_job(
                    tx,
                    OpenJobKind::Custody {
                        token,
                        dev,
                        cfg,
                        password_regex,
                        unlock_env,
                    },
                )
            }
            Effect::OpenPlaceholderRaw {
                token,
                dev,
                cfg,
                precheck_holders,
            } => self.submit_placeholder_open_job(tx, token, dev, cfg, precheck_holders),
            Effect::DiscardHandoffWorker { token } => {
                lock(&self.shared.inner).prepared.remove(&token);
            }
            Effect::PrepareHandoffWorker | Effect::RetirePlaceholder { .. } => {
                // 只經 `execute_with_feedback`（立即回饋）執行；此處不會收到。
            }
            Effect::ClaimForStop { .. } | Effect::ClaimByIdForRelease { .. } => {
                // 只經 `execute_with_feedback`（立即回饋）執行；此處不會收到。
            }
            Effect::ClaimOffered { token } => self.claim_offered(token),
            Effect::AdoptBridge { epoch, worker, .. } => {
                if let Some(rx) = lock(&self.opened_rx).remove(&epoch) {
                    self.rx = rx;
                    #[cfg(feature = "test-fakes")]
                    {
                        *lock(&self.io.current_rx) = self.rx.clone();
                    }
                }
                // 依當前裝置查設定；異板改綁後的新 hub 不能沿用舊板的 console 埠。
                let by_id = lock(&self.io.profile).device_by_id.clone();
                let serial_port = match self.shared.serial_console_for(&by_id) {
                    Ok(pair) => pair.map(|pair| pair.console_port),
                    Err(reason) => {
                        self.shared.warn(format!("serial console 未採用（by_id={by_id}）：{reason}"));
                        None
                    }
                };
                if let Some(port) = serial_port.as_ref() {
                    let refused = match self.hub.as_ref() {
                        Some(hub) if hub.open_serial(port) => None,
                        Some(_) => Some("開啟命令送不進 hub"),
                        None => Some("沒有可用的 ConsoleHub"),
                    };
                    if let Some(reason) = refused {
                        self.shared.warn(format!("serial console {reason}（com={} port={port}）", self.com()));
                    }
                }
                // W3′（設計 §3.1.4 第 3 步、C2、C3）：① 鎖內自帳本取出 IoWorker（`Bridged{Some}` → `Bridged{None}`）；
                // ② 鎖外以 `Reclaim` 守衛保護、放入 workers 後解除守衛；③ 鎖內移除紀錄。①～③ 之間 unwind 時守衛的 Drop
                // 只送 `ReaperCmd::Reclaim`（不取鎖），由回收者把紀錄轉 `BridgeDraining` 並排空（DR-1 f5）。取不到者（非
                // 保管開埠、或回收者已取走）不動帳本，沿用效果自帶的 worker。
                let by_id = lock(&self.io.profile).device_by_id.clone();
                let claimed = {
                    let mut inner = lock(&self.shared.inner);
                    let token = inner.custody.custody.get(&by_id).map(|r| r.token);
                    token.and_then(|token| {
                        inner
                            .custody
                            .claim_bridged_worker(token, epoch)
                            .ok()
                            .map(|real| (token, real))
                    })
                };
                match claimed {
                    Some((token, real)) => {
                        let guard = crate::custody::Reclaim::new(
                            self.actor_id,
                            token,
                            epoch,
                            real,
                            self.shared.reaper_cmd_tx.clone(),
                        );
                        #[cfg(feature = "test-fakes")]
                        self.run_adopt_after_claim_hook();
                        lock(&self.workers).insert(epoch, guard.defuse());
                        lock(&self.shared.inner).custody.remove_bridged(token);
                    }
                    None => {
                        lock(&self.workers).insert(epoch, worker);
                    }
                }
            }
            Effect::BeginDrain { stop_id, epoch } => {
                lock(&self.opened_rx).remove(&epoch);
                self.runners.remove(&epoch);
                if let Some(pump) = self.pumps.remove(&epoch) {
                    pump.stop();
                }
                let worker = lock(&self.workers).remove(&epoch);
                if let Some(worker) = worker {
                    worker.finish_async(stop_id, safety.clone());
                }
                let jobs = lock(&self.shared.inner)
                    .custody
                    .claim_for_stop(self.actor_id, crate::custody::CustodyCancel::Release);
                for job in jobs {
                    self.shared.enqueue_custody_job(job);
                }
                // SC-40 P4：bridge 排空不關 listener，console clients 仍依原有 effect 處理。
            }
            Effect::StartLogin {
                epoch,
                fsm_gen,
                plan,
            } => self.start_login(epoch, fsm_gen, plan, tx),
            Effect::StartOp { grant, spec } => self.start_op(grant, spec, tx),
            Effect::Schedule { .. } => {
                // actor 迴圈自行排程（dispatch 不會把 Schedule 交給 executor）。
            }
            Effect::SessionEvent(_) | Effect::PrepareSessionEvent(_) => unreachable!("SessionEvent 必須經立即回饋佇列處理"),
            Effect::WalMeta { cmd_id, meta } => {
                let com = self.com();
                let _ = self.shared.wal.append(WalAppendReq {
                    com: &com,
                    dir: "META",
                    source: "system",
                    payload: &[],
                    cmd_id: cmd_id.as_deref(),
                    loss_flag: false,
                    meta: Some(meta),
                });
            }
            Effect::Persist { commit_id, delta } => {
                let release = matches!(delta, StateDelta::Released { .. });
                let bind = matches!(delta, StateDelta::Bind { .. });
                // sol P5-5cc4623-1：delta 依 actor 順序同步套入 model；工作者只跑 release 暫停鉤子並提交「當下」快照。
                // 若延到工作者才套 delta，release 暫停期間完成的 bind（Unreleased＋新 binding）會被舊 Released 覆寫
                // （Python `_save_release_state` 暫停後重建當前快照，不回放已失效的 delta）。
                self.shared.model_apply(delta);
                let shared = self.shared.clone();
                let control = tx.clone();
                if bind {
                    // bind 與已暫停的 release 提交並行：release hook 在取得 StateStore 寫入槽前等待，bind 必須能先
                    // 提交目前 model 並回覆，之後 release 再讀取同一最新快照（Python `origin/main:sw_core/session_manager.py:3810`）。
                    let failed = tx.clone();
                    // 測試決定性（二）：bind 持久化 thread 是靜止判定的單位，送出 `StateCommitted` 後才結束。
                    #[cfg(feature = "test-fakes")]
                    let settle_unit = shared
                        .clock
                        .settle_tracker()
                        .map(|tracker| tracker.unit("bind-persist"));
                    let spawn = move || {
                        std::thread::Builder::new()
                            .name("serialwrap-bind-persist".into())
                            .spawn(move || {
                                #[cfg(feature = "test-fakes")]
                                let _settle_bound =
                                    settle_unit.as_ref().map(sw_pal::fakes::settle::Unit::bind);
                                let result = shared.commit_sync_kind(|_| {}, false);
                                let _ =
                                    control.send(ControlEvent::StateCommitted { commit_id, result });
                            })
                    };
                    #[cfg(all(test, feature = "test-fakes"))]
                    let submitted = if self
                        .shared
                        .reject_bind_persist_spawn
                        .swap(false, Ordering::SeqCst)
                    {
                        Err(std::io::Error::other("測試注入 bind 持久化執行緒建立失敗"))
                    } else {
                        spawn()
                    };
                    #[cfg(not(all(test, feature = "test-fakes")))]
                    let submitted = spawn();
                    if submitted.is_err() {
                        let _ = failed.send(ControlEvent::StateCommitted {
                            commit_id,
                            result: Err(PalError::plain(
                                PalErrorKind::Io,
                                "bind 持久化工作者無法啟動",
                            )),
                        });
                    }
                    return;
                }
                let submitted = self.persist_jobs.submit(Box::new(move || {
                    let result = shared.commit_sync_kind(|_| {}, release);
                    let _ = control.send(ControlEvent::StateCommitted { commit_id, result });
                }));
                if !submitted {
                    let _ = tx.send(ControlEvent::StateCommitted {
                        commit_id,
                        result: Err(PalError::plain(PalErrorKind::Io, "持久化工作者無法受理")),
                    });
                }
            }
            Effect::Notify(note) => {
                let _ = self.shared.note_tx.send(note);
            }
            Effect::Warn(msg) => self.shared.warn(msg),
            Effect::RetryProfileAttach { by_id } => {
                self.shared.spawn_attach_mode(&by_id, true, false, None, true)
            }
            Effect::Reattach { by_id, .. } => {
                self.shared.spawn_attach_with(&by_id, true, false, None)
            }
            Effect::SettleTx { epoch, op_id } => {
                if let Some(worker) = lock(&self.workers).get(&epoch) {
                    let _ = worker.tx().settle(op_id);
                }
            }
            // P6 Task 10：全域 LeaseIndex（含 human lease、tombstone）；在 Reply 之前同步更新（core 保證排序）。
            Effect::LeaseIndex(op) => {
                let sid = lock(&self.io.sid).clone();
                let mut inner = lock(&self.shared.inner);
                match op {
                    crate::session_core::LeaseIndexOp::Insert { interactive_id } => {
                        inner.tcp_mirror_leases.remove(&interactive_id);
                        inner.interactive.insert(interactive_id, sid);
                    }
                    crate::session_core::LeaseIndexOp::InsertTcpMirror { interactive_id } => {
                        inner.interactive.insert(interactive_id.clone(), sid);
                        inner.tcp_mirror_leases.insert(interactive_id);
                    }
                    crate::session_core::LeaseIndexOp::Remove { interactive_id } => {
                        if inner.interactive.get(&interactive_id) == Some(&sid) {
                            inner.interactive.remove(&interactive_id);
                            inner.tcp_mirror_leases.remove(&interactive_id);
                        }
                    }
                }
            }
            // P6 Task 9：console I/O 交給 hub（未建 hub 的平台忽略）。
            Effect::ConsoleOut { client_id, item } => {
                if let Some(hub) = self.hub.as_ref() {
                    hub.out(client_id, item);
                }
            }
            // issue 484：世代已發布，喚醒 hub 重取快照；沒有 hub 的平台或組態忽略。
            Effect::WakeConsoleHub => {
                if let Some(hub) = self.hub.as_ref() {
                    hub.waker.wake();
                }
            }
            Effect::ConsoleClose { client_id } => {
                if let Some(hub) = self.hub.as_ref() {
                    hub.close(&client_id);
                }
            }
            Effect::ConsoleStopSerial => {
                if let Some(hub) = self.hub.as_ref() { hub.stop_serial(); }
            }
            // 沒有 hub 時 actor 照樣前進一代，重建的 hub 必須跟上（同 `PublishBinding`）。
            Effect::ConsoleCloseAll => match self.hub.as_ref() {
                Some(hub) => hub.close_all(),
                None => self.hub_generation += 1,
            },
            Effect::ConsoleCloseAllExcept { keep } => match self.hub.as_ref() {
                Some(hub) => hub.close_all_except(&keep),
                None => self.hub_generation += 1,
            },
            Effect::ConsoleInputBarrier { token } => {
                // 沒有 hub 或它已離開，就沒有未讀的 console 輸入：直接在 data lane 尾端送回屏障。
                if !self.hub.as_ref().is_some_and(|hub| hub.input_barrier(token)) {
                    self.answer_input_barrier(token);
                }
            }
            Effect::ConsoleAdopt {
                ..
            } => unreachable!("ConsoleAdopt 必須經 execute_with_feedback 處理"),
            Effect::ConsoleDiscard { token } => {
                if let Some(pending) = lock(&self.io.pending_pty).remove(&token) {
                    pending.discard();
                }
            }
            // P6 Task 6（07 D-15(5)）：交給 per-epoch pump（try_send，actor 永不阻塞）；送不出去以 NotSubmitted 回報。
            Effect::HumanTx {
                tag,
                permit,
                payload,
            } => self.human_tx(tag, permit, payload, tx),
            // S2-PAR-wp510r R1: 輪詢保管帳本終態與 offer
            Effect::PollCustody { .. } => {
                // 只經 `execute_with_feedback`（立即回饋）執行；此處不會收到。
            }
        }
    }
}

impl Shared {
    fn handle_cmd(
        self: &Arc<Self>,
        cmd: crate::custody::ReaperCmd,
        event_tx: &crate::mailbox::ControlSender,
    ) -> usize {
        #[cfg(feature = "test-fakes")]
        if let Some(hook) = lock(&self.reaper_cmd_hook).take() {
            hook();
        }
        let mut pending_receipts = 0usize;
        match cmd {
            crate::custody::ReaperCmd::ActorExited { actor } => {
                let jobs = {
                    let mut inner = lock(&self.inner);
                    inner.deliverer.cancel_obligations_for_actor(actor);
                    for entry in inner.sessions.values().filter(|entry| entry.actor_id == actor) {
                        entry.io.pending_detection.store(false, Ordering::SeqCst);
                    }
                    inner.custody.handle_actor_exited(actor)
                };
                for job in jobs {
                    pending_receipts += self.dispatch_custody_job(job, event_tx);
                }
            }
            crate::custody::ReaperCmd::RunJob { job } => {
                // 建構者已在鎖內完成認領；先跨過鎖屏障才啟動關閉。
                drop(lock(&self.inner));
                pending_receipts += self.dispatch_custody_job(*job, event_tx);
            }
            crate::custody::ReaperCmd::Reclaim {
                actor,
                token,
                epoch,
                worker,
            } => {
                let mut inner = lock(&self.inner);
                let _ = inner.custody.mark_bridge_draining(
                    actor,
                    token,
                    epoch,
                    crate::drain::StopId(0),
                );
                drop(inner);
                pending_receipts +=
                    usize::from(worker.finish_async(crate::drain::StopId(0), event_tx.clone()));
            }
        }
        pending_receipts
    }

    fn handle_worker_stopped(&self, receipt: crate::drain::WorkerStoppedReceipt) {
        let mut inner = lock(&self.inner);
        let token_opt = inner.custody.custody.values().find_map(|v| match &v.phase {
            crate::custody::CustodyPhase::BridgeDraining { epoch, stop_id }
                if *epoch == receipt.epoch && *stop_id == receipt.stop_id =>
            {
                Some(v.token)
            }
            _ => None,
        });
        if let Some(token) = token_opt {
            // S2-PAR-wp510r 第 15 項：等待此回收者排空紀錄的 release（`ClaimByIdForRelease` 的 watcher）於結算後通知。
            let by_id = inner
                .custody
                .custody
                .iter()
                .find_map(|(by_id, rec)| (rec.token == token).then(|| by_id.clone()));
            let watchers = by_id
                .as_ref()
                .map(|by_id| Self::take_custody_watchers_locked(&mut inner, by_id, Some(token)))
                .unwrap_or_default();
            let res = inner.custody.settle_worker_stopped(token, receipt);
            if let Ok(terminal) = res {
                drop(inner);
                if let Some(by_id) = by_id {
                    self.report_custody_terminal(&by_id, token, &terminal);
                }
                self.cv.notify_all();
                let (closed, error) = match &terminal.handle {
                    crate::custody::TerminalHandle::Failed { error } => {
                        (false, Some(error.clone()))
                    }
                    _ => (true, None),
                };
                Self::notify_custody_watchers(&watchers, token, closed, error);
            }
        }
    }
}

impl crate::custody::DelivererCallback for Shared {
    fn subscribe_changes(&self) -> Receiver<()> { lock(&self.inner).deliverer.subscribe_changes() }
    fn step_delivery(&self) -> Option<Instant> {
        let mut inner = lock(&self.inner);
        let snap = inner.deliverer.gate.snapshot();
        let retry_now = Instant::now();
        let sids: Vec<String> = inner.deliverer.obligations.keys().cloned().collect();
        for sid in sids {
            let current = inner.deliverer.obligations.get(&sid).is_some_and(|ob| {
                inner.delivery_is_current(
                    ob.actor,
                    &ob.event.by_id,
                    &ob.event.real_path,
                    ob.bind_gen,
                )
            });
            if !current {
                inner.deliverer.cancel_obligation(&sid, None);
                continue;
            }
            if let Some(entry) = inner.sessions.get(&sid) {
                let control = entry.actor.control.clone();
                let actor_id = entry.actor_id;
                inner
                    .deliverer
                    .step_delivery_with_retry_clock(&sid, actor_id, &control, snap, retry_now);
            } else {
                inner.deliverer.cancel_obligation(&sid, None);
            }
        }
        if snap.freeze_state != crate::admission::HandoffFreezeState::Open {
            return None;
        }
        inner.deliverer.obligations.values()
            .map(|ob| ob.next_at)
            .min()
    }
}

struct WeakSharedReaper(std::sync::Weak<Shared>);

impl crate::custody::ReaperCallback for WeakSharedReaper {
    fn handle_cmd(
        &self,
        cmd: crate::custody::ReaperCmd,
        event_tx: &crate::mailbox::ControlSender,
    ) -> usize {
        if let Some(shared) = self.0.upgrade() {
            shared.handle_cmd(cmd, event_tx)
        } else {
            match cmd {
                crate::custody::ReaperCmd::ActorExited { .. } => 0,
                crate::custody::ReaperCmd::RunJob { job } => {
                    let event_tx = event_tx.clone();
                    std::thread::spawn(move || match *job {
                        crate::custody::ActorExitedJob::CloseHeld { parts, .. } => {
                            if let Some(parts) = parts {
                                let _ = parts.close();
                            }
                        }
                        crate::custody::ActorExitedJob::DrainBridge {
                            worker, stop_id, ..
                        } => {
                            if let Some(worker) = worker {
                                worker.finish_async(stop_id, event_tx);
                            }
                        }
                    });
                    0
                }
                crate::custody::ReaperCmd::Reclaim { worker, .. } => {
                    usize::from((*worker).finish_async(crate::drain::StopId(0), event_tx.clone()))
                }
            }
        }
    }

    fn handle_worker_stopped(&self, receipt: crate::drain::WorkerStoppedReceipt) {
        if let Some(shared) = self.0.upgrade() {
            shared.handle_worker_stopped(receipt);
        }
    }
}

struct WeakSharedDeliverer(std::sync::Weak<Shared>);

impl crate::custody::DelivererCallback for WeakSharedDeliverer {
    fn subscribe_changes(&self) -> Receiver<()> {
        self.0.upgrade().map_or_else(crossbeam_channel::never, |shared| shared.subscribe_changes())
    }
    fn step_delivery(&self) -> Option<Instant> {
        if let Some(shared) = self.0.upgrade() {
            shared.step_delivery()
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// SessionManager 公開介面
// ---------------------------------------------------------------------------

impl SessionManager {
    /// 測試只等待實際 READY 事件，逾時由呼叫端作失敗保護。
    #[cfg(feature = "test-fakes")]
    pub fn ready_notifications_for_test(&self) -> Receiver<String> {
        let (tx, rx) = crossbeam_channel::unbounded();
        lock(&self.shared.ready_notifications).push(tx);
        rx
    }
    pub fn new(deps: ManagerDeps) -> Arc<SessionManager> {
        Self::new_with_initial_devices(deps, &[])
    }

    /// issue 435：建構 RELEASED session 前使用既有初次掃描辨認同板別名；不掃描、不 attach，也不保存別名到 state.json。
    pub fn new_with_initial_devices(
        deps: ManagerDeps,
        initial_devices: &[(String, DeviceInfo)],
    ) -> Arc<SessionManager> {
        let ManagerDeps {
            serial,
            uart_excl,
            console,
            console_ports,
            windows_serial_console,
            caps,
            wal,
            registry,
            state,
            loaded,
            load,
            clock,
            env,
            fs,
            warn,
            device_dirs,
            defer_override_warnings_to_first_scan,
        } = deps;
        let mut loaded = loaded;
        let mut aliases = AliasRegistry::load(std::mem::take(&mut loaded.aliases));
        let ignored_reserved = aliases.deactivate_reserved_selector_aliases();
        loaded.aliases = aliases.dump();
        for alias in ignored_reserved {
            (warn)(format!(
                "state.json 忽略保留 selector alias {alias}：COM 與 session ID 形狀不得作為自訂 alias"
            ));
        }
        let fanout = WalHealthFanout::new();
        wal.set_health_sink(fanout.clone());
        let (note_tx, note_rx) = crossbeam_channel::unbounded();
        let (watcher_tx, watcher_rx) = crossbeam_channel::unbounded();
        let (reaper_cmd_tx, reaper_cmd_rx) = crossbeam_channel::unbounded();
        let (reaper_event_tx, reaper_event_rx) = crate::mailbox::control_channel_unbounded();
        let catalog_loaded_at = iso_utc_now(clock.wall_unix_us());
        let unconfirmed_closes = UnconfirmedCloses::new();
        // 送達者的凍結狀態取自正式的交接 admission 邊界（命令登錄表的 gate；`Service::handoff_stop` 與 session actor 的
        // 交接延後共用同一物件），正式交接凍結即暫停送達、凍結區間不計入 30 s 總時限（設計 §3.1.7、C4）。
        let admission = registry.admission_gate();
        let wal_maintenance = wal.subscribe_maintenance();
        let shared = Arc::new(Shared {
            #[cfg(feature = "test-fakes")]
            ready_notifications: Mutex::new(Vec::new()),
            watcher_changed: crossbeam_channel::bounded(1),
            console_retirements: Mutex::new(Vec::new()),
            background_jobs: Arc::new(AtomicUsize::new(0)),
            #[cfg(feature = "test-fakes")]
            line_quiet_override_ns: Mutex::new(LineQuietTestMode::Product),
            serial,
            uart_excl,
            console: console.clone(),
            console_ports,
            windows_serial_console,
            wal,
            registry,
            clock,
            env,
            fs,
            warn,
            store: state,
            lone_surrogates: loaded.lone_surrogates,
            startup_error: Mutex::new(None),
            model: Mutex::new(StateModel::new(loaded)),
            fanout,
            epochs: EpochAllocator::new(),
            catalog: Mutex::new(Arc::new(crate::profile_catalog::ProfileCatalog::new(
                crate::profile_catalog::ProfileCandidate { load: load.clone(), refs: Vec::new() },
                1, catalog_loaded_at,
            ))),
            profile_source: Mutex::new(None),
            reload_queue: Mutex::new((0, 0)),
            reload_cv: Condvar::new(),
            device_dirs,
            legacy_overrides: Mutex::new(HashSet::new()),
            pending_override_warnings: Mutex::new(
                defer_override_warnings_to_first_scan.then(Vec::new),
            ),
            inner: Mutex::new(Inner::new(unconfirmed_closes.clone(), admission)),
            cv: Condvar::new(),
            note_tx: note_tx.clone(),
            bg_index: {
                let index = crate::capture::BackgroundIndex::new();
                // 淘汰決定在 actor thread 內做出：只經通知通道交給 manager pump，不在 actor thread 取 manager 鎖。
                let tx = note_tx;
                index.set_remote_evictor(Arc::new(move |com: &str, cmd_id: &str| {
                    let _ = tx.send(ManagerNote::EvictCapture {
                        com: com.to_string(),
                        cmd_id: cmd_id.to_string(),
                    });
                }));
                index
            },
            unconfirmed_closes,
            closed: AtomicBool::new(false),
            persist_observer: Mutex::new(None),
            probe_tx_frozen: AtomicBool::new(false),
            handoff_probes: Mutex::new(HandoffProbes::default()),
            shutdown_line_settle_spent: Mutex::new(Duration::ZERO),
            rx_observers: Mutex::new(Vec::new()),
            path_flavor: caps.path_flavor,
            alias_operation_lock: Mutex::new(()),
            #[cfg(feature = "test-fakes")]
            probe_pre_submit_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            console_attach_timeout_before_cleanup_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            console_adopt_after_handoff_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            placeholder_release_cancel_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            reply_observer: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            release_wait_created_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            claim_pre_exec_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            placeholder_retire_pre_commit_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            placeholder_retire_post_persist_hook: Mutex::new(None),
            #[cfg(all(test, feature = "test-fakes"))]
            reject_custody_closer: AtomicBool::new(false),
            #[cfg(all(test, feature = "test-fakes"))]
            open_before_commit: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            alias_pre_lock_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            reload_alias_blocked_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            rpc_console_scans: Mutex::new(Vec::new()),
            #[cfg(feature = "test-fakes")]
            alias_pre_commit_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            alias_post_commit_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            alias_locked_conflict_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            alias_unassign_pre_commit_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            open_bridge_pre_take_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            open_bridge_post_take_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            finish_attach_op_pre_lock_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            custody_close_pre_notify_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            custody_terminal_dropped: Mutex::new(HashSet::new()),
            #[cfg(feature = "test-fakes")]
            open_job_post_commit_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            retired_drain_replace_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            shutdown_pre_retired_check_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            external_attach_pre_register_hook: Mutex::new(None),
            #[cfg(all(test, feature = "test-fakes"))]
            reattach_pre_offer_hook: Mutex::new(None),
            #[cfg(all(test, feature = "test-fakes"))]
            reject_bind_persist_spawn: AtomicBool::new(false),
            #[cfg(all(test, feature = "test-fakes"))]
            bind_wait_clock: Mutex::new(None),
            #[cfg(all(test, feature = "test-fakes"))]
            bind_pre_wait_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            rematerialize_after_set_profile_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            fail_next_attach_spawn: AtomicBool::new(false),
            #[cfg(feature = "test-fakes")]
            bind_pre_device_online_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            bind_pre_request_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            bind_console_wait_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            bind_delivery_pre_register_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            spawned_workers: std::sync::atomic::AtomicUsize::new(0),
            #[cfg(feature = "test-fakes")]
            query_timeout_override: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            list_wait_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            list_snapshot_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            clear_snapshot_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            file_transfer_timeout_override: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            executor_unwind_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            reaper_cmd_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            adopt_after_claim_hook: Mutex::new(None),
            reaper_cmd_tx,
            failed_closes: Mutex::new(Vec::new()),
        });
        let reaper_thread = crate::custody::ReaperThread::start(
            reaper_cmd_rx,
            reaper_event_rx,
            reaper_event_tx,
            Arc::new(WeakSharedReaper(Arc::downgrade(&shared))),
        );

        let deliverer_thread = crate::custody::DelivererThread::start(Arc::new(
            WeakSharedDeliverer(Arc::downgrade(&shared)),
        ));
        shared.bootstrap_sessions(&load.profiles, initial_devices);
        let (pump_stop, pump_stopped) = crossbeam_channel::bounded(1);
        let (maintenance_query, maintenance_requests) = crossbeam_channel::bounded::<Sender<Option<u64>>>(1);
        let mgr = Arc::new(SessionManager {
            shared: shared.clone(),
            watcher_tx,
            watcher_rx: watcher_rx.clone(),
            note_rx: note_rx.clone(),
            pump_lock: Arc::new(Mutex::new(())),
            pump_stop,
            maintenance_query,
            reaper: Mutex::new(Some(reaper_thread)),
            deliverer: Mutex::new(Some(deliverer_thread)),
            _console: console,
            _caps: caps,
        });
        let pump_lock = mgr.pump_lock.clone();
        // 測試決定性（二）：manager thread 是靜止判定的單位；等事件時停放（事件排入即待處理）。
        #[cfg(feature = "test-fakes")]
        let settle_unit = shared
            .clock
            .settle_tracker()
            .map(|tracker| tracker.unit("session-manager"));
        let _ = std::thread::Builder::new()
            .name("serialwrap-session-manager".to_string())
            .spawn(move || {
                #[cfg(feature = "test-fakes")]
                let _settle_bound = settle_unit.as_ref().map(sw_pal::fakes::settle::Unit::bind);
                while !shared.closed.load(Ordering::SeqCst) {
                    // 只等「有事件可讀」，不在等待期間持鎖（std Mutex 非公平，持鎖等待會餓死同步呼叫端的 pump）。
                    let mut sel = crossbeam_channel::Select::new();
                    sel.recv(&watcher_rx);
                    sel.recv(&note_rx);
                    sel.recv(&pump_stopped);
                    let query_index = sel.recv(&maintenance_requests);
                    let wal_index = sel.recv(&wal_maintenance);
                    #[cfg(feature = "test-fakes")]
                    let settle_park = {
                        let (watcher, note, stopped, query, wal) = (watcher_rx.clone(), note_rx.clone(), pump_stopped.clone(), maintenance_requests.clone(), wal_maintenance.clone());
                        sw_pal::fakes::settle::park(
                            sw_pal::fakes::settle::ParkSpec::new("session-manager 等事件")
                                .pending(move || !watcher.is_empty() || !note.is_empty() || !stopped.is_empty() || !query.is_empty() || !wal.is_empty()),
                        )
                    };
                    #[cfg(feature = "test-fakes")]
                    shared.clock.observe_idle_wait("session-manager", sw_pal::clock::idle_safety_interval());
                    let ready = match sw_pal::clock::idle_safety_interval() {
                        Some(interval) => sel.ready_timeout(interval).ok(),
                        None => Some(sel.ready()),
                    };
                    #[cfg(feature = "test-fakes")]
                    drop(settle_park);
                    if ready.is_none() {
                        if manager_wait_overdue(&watcher_rx, &note_rx, &shared.closed) {
                            crate::daemon_log::line(crate::daemon_log::Level::Debug, "session-manager 保底醒來，有工作待處理");
                        }
                    }
                    if shared.closed.load(Ordering::SeqCst) { break; }
                    let query = if ready == Some(query_index) { maintenance_requests.try_recv().ok() } else { None };
                    if ready == Some(wal_index) {
                        let _ = wal_maintenance.try_recv();
                        let _ = shared.watcher_changed.0.try_send(());
                    }
                    {
                        let _guard = lock(&pump_lock);
                        drain_events(&shared, &watcher_rx, &note_rx);
                        if let Some(reply) = query { let _ = reply.try_send(shared.watcher_deadline()); }
                    };
                }
                #[cfg(feature = "test-fakes")]
                shared.clock.observe_idle_wait("session-manager-stopped", None);
            });
        mgr
    }

    /// 依序處理已排入的 watcher 事件與通知（manager thread 之外的同步呼叫點；與 manager thread 互斥、保序）。
    fn pump(&self) {
        let _guard = lock(&self.pump_lock);
        drain_events(&self.shared, &self.watcher_rx, &self.note_rx);
    }

    /// 僅測試：模擬 manager 被另一個已受理的工作占住。
    #[cfg(feature = "test-fakes")]
    pub fn hold_pump_for_test(&self, entered: Sender<()>, release: Receiver<()>) {
        let _guard = lock(&self.pump_lock);
        entered.send(()).unwrap();
        release.recv().unwrap();
    }

    /// DF-14：於 lock 內依 `device_sort_key` 預先排定動態 COM（在 watcher 啟動前呼叫）。
    /// explicit YAML target／binding override／RELEASED／已有 session 的 by_id 不參與；已用 COM 跳過。
    /// 只有名稱、沒有別名資訊；daemon 改用 [`SessionManager::prepare_dynamic_rank_devices`]。
    pub fn prepare_dynamic_rank(&self, by_ids: &[String]) {
        let released = self.shared.released_by_ids();
        let snap = self.shared.model_snapshot();
        let mut inner = lock(&self.shared.inner);
        Self::rank_dynamic_locked(&mut inner, by_ids, &released, &snap);
    }

    /// DF-14＋BC-34 Y12：以掃描結果排定動態 COM。先依 `update_devices` 的同一規則改名（同一塊板的其他路徑對回宣告它
    /// 的 target），已有 session 認領的裝置（含 YAML target 經別名宣告的板）不參與排序，其餘同
    /// [`SessionManager::prepare_dynamic_rank`]。
    pub fn prepare_dynamic_rank_devices(&self, snapshot: &[(String, DeviceInfo)]) {
        let released = self.shared.released_by_ids();
        let snap = self.shared.model_snapshot();
        let mut inner = lock(&self.shared.inner);
        let mut keys: Vec<String> = Vec::new();
        for (by_id, info) in snapshot {
            let (key, claim) = self
                .shared
                .device_key_locked(&inner, by_id, info, &released, &HashSet::new());
            if claim == DeviceClaim::Unknown && !keys.contains(&key) {
                keys.push(key);
            }
        }
        Self::rank_dynamic_locked(&mut inner, &keys, &released, &snap);
    }

    /// `prepare_dynamic_rank` 本體（呼叫端持 manager 鎖）。
    fn rank_dynamic_locked(
        inner: &mut Inner,
        by_ids: &[String],
        released: &HashSet<String>,
        snap: &LoadedState,
    ) {
        let mut used: HashSet<String> = inner
            .sessions
            .values()
            .map(|e| e.profile.com.clone())
            .collect();
        used.extend(inner.pending_com.values().cloned());
        let bound: HashSet<&String> = snap.bindings.values().collect();
        let mut ordered: Vec<&String> = by_ids
            .iter()
            .filter(|b| {
                !b.is_empty()
                    && !released.contains(*b)
                    && !bound.contains(b)
                    && !inner
                        .sessions
                        .values()
                        .any(|e| &e.profile.device_by_id == *b)
            })
            .collect();
        sw_proto::sort::stable_sort_by_key(&mut ordered, |b| device_sort_key(b, None));
        let mut idx = 0usize;
        for b in ordered {
            if inner.pending_com.contains_key(b) {
                continue;
            }
            while used.contains(&format!("COM{idx}")) {
                idx += 1;
            }
            let com = format!("COM{idx}");
            inner.pending_com.insert(b.clone(), com.clone());
            used.insert(com);
            idx += 1;
        }
    }

    /// `com_for_by_id`（#20）：既有 session 優先，否則 startup 預配（pending）COM。
    pub fn com_for_by_id(&self, by_id: &str) -> Option<String> {
        let inner = lock(&self.shared.inner);
        if let Some(e) = inner.session_by_id(by_id) {
            return Some(e.profile.com.clone());
        }
        inner.pending_com.get(by_id).cloned()
    }

    /// 一次完整的裝置掃描（daemon 的初次掃描；測試以此代替 watcher 的一輪）：裝置快照變更（added／removed／changed）
    /// → actor 事件與動態 session 建立，之後算完成一次掃描（BC-34 H1，同 watcher 的 Delta＋Tick）。
    pub fn update_devices(&self, snapshot: &[(String, DeviceInfo)]) {
        self.pump();
        self.shared.update_devices(snapshot);
        self.shared.scan_completed(true);
    }

    /// 啟動時對快照中所有裝置 attach（stopping 後不動作）；等待名稱穩定（BC-34 H1）的裝置略過，下一次掃描再處理。
    pub fn bootstrap_attach(&self) {
        self.pump();
        let keys: Vec<String> = {
            let inner = lock(&self.shared.inner);
            if inner.stopping {
                return;
            }
            inner.devices.keys().cloned().collect()
        };
        for by_id in keys {
            self.shared.spawn_attach(&by_id);
        }
    }

    /// selector → session_id（session_id 精確優先；否則依建立順序取第一個 `com == sel || alias == sel`）。
    pub fn resolve(&self, selector: &str) -> Option<String> {
        lock(&self.shared.inner)
            .resolve(selector)
            .map(|e| e.sid.clone())
    }

    /// OD-63：以 manager device snapshot 重新開啟缺失 template 的 RELEASED 佔位，交給 dynamic template 偵測。
    /// manager 層直接回歸入口；正式 RPC 透過 `route_with_selector` 保留呼叫者輸入。
    ///
    /// S2-PAR-wp510r R5（設計 v3 §4 R5）：保留此公開入口，改為經佔位 actor 的 `device.attach`（W1：先準備交接 worker、
    /// PlaceholderRaw 開埠、佔位 actor 執行緒上退休）；不是佔位者回 SESSION_NOT_FOUND（selector＝sid）。
    pub fn attach_released_placeholder(&self, sid: &str, force: bool) -> Result<PyDict, PyErr> {
        let placeholder = lock(&self.shared.inner)
            .sessions
            .get(sid)
            .is_some_and(|entry| entry.released_placeholder);
        if !placeholder {
            return Ok(pydict! {
                "ok" => false,
                "error_code" => "SESSION_NOT_FOUND",
                "selector" => sid.to_string()
            });
        }
        self.route_inner(
            sid,
            SessionRequest::DeviceAttach { force },
            PLACEHOLDER_ATTACH_TIMEOUT,
            None,
        )
    }

    /// P8 Task 6：`file.push`／`file.pull` 的 session 路由（Python `_resolve_session_id(file_transfer=True)` 之後的
    /// `file_push`／`file_pull`）。查無 → `SESSION_NOT_FOUND`＋原 selector；其餘閘門在 actor 內原子判定。
    pub fn file_transfer(
        &self,
        req: crate::file_transfer::FileTransferRequest,
    ) -> Result<PyDict, PyErr> {
        match self.resolve(&req.selector) {
            Some(sid) => self.route(
                &sid,
                SessionRequest::FileTransfer(req),
                self.shared.file_transfer_reply_timeout(),
            ),
            None => Ok(pydict! {
                "ok" => false,
                "error_code" => "SESSION_NOT_FOUND",
                "selector" => req.selector,
            }),
        }
    }

    /// 傳檔 RPC 路由；ticket 由 pending op 持有至傳輸實際終態，actor reply timeout 不會提早解除交接 admission。
    pub fn file_transfer_with_admission(
        &self,
        req: crate::file_transfer::FileTransferRequest,
        admission: Option<Arc<crate::admission::AdmissionTicket>>,
    ) -> Result<PyDict, PyErr> {
        match self.resolve(&req.selector) {
            Some(sid) => {
                let request = match admission {
                    Some(admission) => SessionRequest::FileTransferAdmitted { req, admission },
                    None => SessionRequest::FileTransfer(req),
                };
                self.route(&sid, request, self.shared.file_transfer_reply_timeout())
            }
            None => Ok(pydict! {
                "ok" => false,
                "error_code" => "SESSION_NOT_FOUND",
                "selector" => req.selector,
            }),
        }
    }

    /// 將 session 請求路由到對應 actor 並等待回覆。
    pub fn route(
        &self,
        sid: &str,
        req: SessionRequest,
        timeout: Duration,
    ) -> Result<PyDict, PyErr> {
        self.route_inner(sid, req, timeout, None)
    }

    /// 保留 RPC 原始 selector 供需要回顯 selector 的專用路徑使用；actor 仍以 sid 路由。
    pub fn route_with_selector(
        &self,
        sid: &str,
        req: SessionRequest,
        timeout: Duration,
        selector: &str,
    ) -> Result<PyDict, PyErr> {
        self.route_inner(sid, req, timeout, Some(selector))
    }

    fn route_inner(
        &self,
        sid: &str,
        req: SessionRequest,
        timeout: Duration,
        request_selector: Option<&str>,
    ) -> Result<PyDict, PyErr> {
        let release_deadline = matches!(&req, SessionRequest::Release { .. })
            .then(|| Instant::now() + Duration::from_millis(crate::resources::DRAIN_TIMEOUT_MS));
        self.pump();
        // 解析 selector 之後可能剛換 profile 改名：後面各步都以現行編號處理，請求只送一次。
        let current = lock(&self.shared.inner).current_sid(sid).to_string();
        let sid = current.as_str();
        match &req {
            SessionRequest::DeviceAttach { .. } => self.shared.before_manual_attach(sid, false),
            SessionRequest::SessionAttach | SessionRequest::Recover { .. } => {
                self.shared.before_manual_attach(sid, true)
            }
            _ => {}
        }
        let req = match req {
            SessionRequest::DeviceAttach { force } => {
                // S2-PAR-wp510r R5（G-8、P8-3786805-1）：帶 manager 在鎖內取得的裝置快照與呼叫者原 selector；OD-63 佔位的 W1
                // 也經 actor（設計 §3.1.4 W1 第 1 步），不再有 manager 專用的交接路徑。
                let device = {
                    let inner = lock(&self.shared.inner);
                    inner
                        .sessions
                        .get(sid)
                        .map(|entry| entry.profile.device_by_id.clone())
                        .and_then(|by_id| inner.device_path(&by_id).map(str::to_string))
                };
                SessionRequest::DeviceAttachRouted {
                    force,
                    selector: request_selector.map(str::to_string),
                    device,
                }
            }
            other => other,
        };
        let result = self.route_dispatch(sid, req, timeout, release_deadline);
        let gone = match &result {
            Err(error) => error.message == "session actor stopped",
            Ok(reply) => str_of(reply, "error_code").as_deref() == Some("SESSION_NOT_FOUND"),
        };
        if gone && self.shared.actor_of(sid).is_none() {
            // S2-PAR-wp510r R5（P8-19df186-1）：請求排入時 session 仍在、處理前已退休（OD-63 佔位，退休的 actor 回覆已排入的
            // 請求後結束）或已移除：照 Python 以呼叫者的 selector 解析查無回 SESSION_NOT_FOUND
            // （`origin/main:sw_core/session_manager.py:3095-3099`）。
            return Ok(pydict! {
                "ok" => false,
                "error_code" => "SESSION_NOT_FOUND",
                "selector" => request_selector.unwrap_or(sid).to_string()
            });
        }
        result
    }

    /// release 一律交給 session 的 actor（S2-PAR-wp510r 第 15 項，設計 §3.1.4 release、§3.1.6）：actor 在自己的執行緒以
    /// `ClaimByIdForRelease` 請 executor 在 manager 鎖內處理 by_id 上的在途作業與帳本紀錄（parked 轉 Closing、在途作業寫入
    /// 取消、別人的 Closing 只加入 watcher），回饋的 token 由 actor 等到終態；首次期限、DRAIN_STALLED 與遲到的收斂都由
    /// actor 的停止待決承擔。manager 不保存期限、快照或完成義務。Python `release_device` 在 RPC 執行緒同步處理
    /// （`origin/main:sw_core/session_manager.py:3095-3219`），Rust 由 actor 串行化同一段流程。
    fn route_dispatch(
        &self,
        sid: &str,
        req: SessionRequest,
        timeout: Duration,
        release_deadline: Option<Instant>,
    ) -> Result<PyDict, PyErr> {
        let is_release = matches!(req, SessionRequest::Release { .. });
        let result = self.route_after_release_settle(sid, req, timeout, release_deadline);
        if is_release && result.as_ref().is_ok_and(is_ok) {
            // DR-7(k)：release 受理後取消該 session 尚未送達的 DeviceAttached 義務（帳本紀錄由 actor 的停止收尾結算）。
            lock(&self.shared.inner)
                .deliverer
                .cancel_obligation(sid, None);
        }
        result
    }

    fn route_after_release_settle(
        &self,
        sid: &str,
        req: SessionRequest,
        timeout: Duration,
        release_deadline: Option<Instant>,
    ) -> Result<PyDict, PyErr> {
        let stopping = lock(&self.shared.inner).stopping;
        match &req {
            SessionRequest::Bind { by_id } => return self.bind(sid, by_id),
            SessionRequest::Clear => return self.clear(sid, timeout),
            SessionRequest::Recover { .. } if stopping && self.shared.actor_of(sid).is_some() => {
                // Python `recover_session`：RELEASED 判定（released 回應）先於 stopping 例外（審查 F68）。
                let released = self.shared.session_public(sid).is_some_and(|s| {
                    str_of(&s, "state").as_deref() == Some("RELEASED")
                        || self
                            .shared
                            .released_by_ids()
                            .contains(&str_of(&s, "device_by_id").unwrap_or_default())
                });
                if !released {
                    return Err(stopping_error());
                }
            }
            SessionRequest::DeviceAttach { .. } | SessionRequest::DeviceAttachRouted { .. }
                if stopping && self.shared.actor_of(sid).is_some() =>
            {
                return Err(stopping_error());
            }
            _ => {}
        }
        let is_open = matches!(req, SessionRequest::InteractiveOpen { .. });
        let is_release = matches!(req, SessionRequest::Release { .. });
        if matches!(
            req,
            SessionRequest::GetState
                | SessionRequest::Activity
                | SessionRequest::InteractiveOpen { .. }
                | SessionRequest::FileTransfer(_)
                | SessionRequest::FileTransferAdmitted { .. }
                | SessionRequest::DeviceAttachRouted { .. }
        ) {
            // 07 D-09：session 摘要與 interactive_open（Python `_refresh_interactive_locked` 即時掃 peer）前先更新 console peer 判定。
            // P8 Task 6：file.* 的 manager 層同樣先 `_refresh_interactive_locked`（human lease 的 peer 判定）。
            // issue 329（BC-39 L4、L6）：device.attach 收回時依最新判定處理 release 保留的 console。
            self.shared.send_console_scan(sid);
        }
        if is_release {
            self.shared.send_console_scan_before_release(sid);
        }
        let result = if is_release {
            // T-1：RPC 進入時先算絕對期限，隨 request 傳入 actor，再記在被等待的對象上；actor 受理較晚不會重設期限。
            // `WaitAck::Release` 告知 RPC 執行緒同一期限，逾時時送 `ReleaseDeadlineElapsed`；Python 在取得 lock 前起算並保存
            // 首次期限（`origin/main:sw_core/session_manager.py:3084-3086`、`:3122-3124`）。
            let (source, reason) = match req {
                SessionRequest::Release { source, reason } => (source, reason),
                _ => unreachable!("is_release 已確認"),
            };
            match self.shared.actor_of(sid) {
                Some(actor) => actor.request_with_ack_notice(
                    |ack| SessionRequest::ReleaseWithAck {
                        source: source.clone(),
                        reason: reason.clone(),
                        ack,
                        deadline: release_deadline,
                    },
                    timeout,
                )?,
                None => {
                    self.shared
                        .request(sid, SessionRequest::Release { source, reason }, timeout)?
                }
            }
        } else {
            self.shared.request(sid, req, timeout)?
        };
        if is_open && is_ok(&result) {
            if let Some(iid) = str_of(&result, "interactive_id") {
                lock(&self.shared.inner)
                    .interactive
                    .insert(iid, sid.to_string());
            }
        }
        if is_release && is_ok(&result) {
            lock(&self.shared.inner).interactive.retain(|_, v| v != sid);
        }
        Ok(result)
    }

    /// `clear_session`：RELEASED 早退；stopping → `Err("daemon stopping")`；否則 drain(CLEARED) 後重新 attach。
    fn clear(&self, sid: &str, timeout: Duration) -> Result<PyDict, PyErr> {
        let Some(public) = self.shared.session_public(sid) else {
            return self.shared.request(sid, SessionRequest::Clear, timeout);
        };
        #[cfg(feature = "test-fakes")]
        {
            let hook = lock(&self.shared.clear_snapshot_hook).take();
            if let Some(hook) = hook { hook(); }
        }
        let by_id = str_of(&public, "device_by_id").unwrap_or_default();
        if str_of(&public, "state").as_deref() == Some("FLASHING") || self.flash_critical_sid(sid) {
            // FLASHING 或 flash probe 臨界區不得 detach bridge（#69 r5；#83 RACE-2 final）；Python 鍵序 ok／error_code／selector／session。
            return Ok(flashing_busy(public));
        }
        let released_reply = |public: PyDict| pydict! { "ok" => true, "released" => true, "session" => public };
        if str_of(&public, "state").as_deref() == Some("RELEASED") {
            return Ok(released_reply(public));
        }
        // 快照之後 release 可能剛完成：`released:true` 與附帶的 session 必須是同一時點的事實（Python `clear_session` 在同一把
        // 鎖內判定並取快照，`origin/main:sw_core/session_manager.py:3045`），不得沿用查詢之前的快照。
        let own_row = lock(&self.shared.model).materialized_release(sid).is_some();
        let mut foreign_row = false;
        if !own_row && self.shared.released_by_ids().contains(&by_id) {
            // 保護來自別的 session 的紀錄：本 session 沒有持有裝置才照舊回 released。已用 `device.attach` 接上者照一般 clear。
            match self.shared.session_public(sid) {
                Some(public) if public.get("attached_real_path").is_none_or(|path| *path == PyValue::Null) => {
                    return Ok(released_reply(public));
                }
                _ => foreign_row = true,
            }
        }
        if lock(&self.shared.inner).stopping {
            // RELEASED 判定先於 stopping 例外；停止中不把 clear 交給 actor。
            return match self.shared.session_public(sid) {
                Some(public) if own_row && str_of(&public, "state").as_deref() == Some("RELEASED") => {
                    Ok(released_reply(public))
                }
                _ => Err(stopping_error()),
            };
        }
        // 自己的紀錄由 actor 判定：仍為 RELEASED 即只回覆當下欄位，已由 `device.attach` 接回則照一般 clear。
        let mut result = self.shared.request(sid, SessionRequest::Clear, timeout)?;
        if result.get("released") == Some(&PyValue::Bool(true)) {
            if let Some(PyValue::Dict(session)) = result.0.get_mut("session") {
                self.shared.annotate_public(sid, session);
            }
            return Ok(result);
        }
        if foreign_row && is_ok(&result) {
            // 自動再解析會被別的紀錄擋下；`device.attach` 已明示接上這塊板，clear 之後照同一路徑接回。
            let real_path = lock(&self.shared.inner).device_path(&by_id).map(str::to_string);
            if let Some(real_path) = real_path {
                self.shared.send_control(sid, ControlEvent::DeviceAttached { by_id: by_id.clone(), real_path });
            }
        }
        let settled = session_of(&result);
        let detached =
            settled.as_ref().and_then(|s| str_of(s, "state")).as_deref() == Some("DETACHED");
        // issue 384（BC-40，Q6 優先於 Q5）：clear 等待在途開埠期間裝置改指，core 收斂為 DEVICE_REBOUND_REQUIRED；這不是「core
        // 判定裝置不在線」，不再解析、不自動開新路徑，由使用者再次操作接回。
        let rebound = settled
            .as_ref()
            .and_then(|s| str_of(s, "last_error"))
            .as_deref()
            == Some("DEVICE_REBOUND_REQUIRED");
        if is_ok(&result) && detached && !rebound && !by_id.is_empty() {
            // core 判定裝置不在線而 manager 鏡像有裝置（兩者不一致時）：仍經 `_spawn_attach` 再解析，不直接以舊
            // profile 開埠（審查 F98）。裝置確實不在線時為 no-op。手動路徑：裝置在等待名稱穩定時也照目前名稱處理。
            // 0.5.3 收斂（Q5）：同一 by_id 仍有作業在途（例如改指取消、尚未收尾的 W6）時 `spawn_attach_with` 只去重，
            // 這次再解析會遺失；記在該作業上，收尾後重起（Python `_spawn_attach` 的 worker 收尾後重試，
            // `origin/main:sw_core/session_manager.py:4126-4145`）。作業之後才受理外部 attach 時由它消耗（decd40e-4）。
            if let Some(op) = lock(&self.shared.inner).inflight.get(&by_id) {
                op.reattach_waiting.store(true, Ordering::SeqCst);
            }
            self.shared.spawn_attach_with(&by_id, false, false, None);
        }
        Ok(result)
    }

    /// 依 session_id 排序；actor 失聯保留已登記的列，全部送出與回覆共用一個期限。
    pub fn list_sessions(&self) -> Vec<PyDict> {
        // 同一個登記快照同時保留列與 actor；查詢途中退休或移除也不得無聲少列。
        let mut entries: Vec<_> = {
            let inner = lock(&self.shared.inner);
            let model = lock(&self.shared.model);
            inner.sessions.values().map(|entry| (
                entry.sid.clone(), entry.actor.clone(),
                entry.stale_public(model.materialized_release(&entry.sid), &inner.raw_devices), (lock(&entry.io.console_binding).clone(), entry.io.clone()),
            )).collect()
        };
        #[cfg(feature = "test-fakes")]
        {
            let hook = lock(&self.shared.list_snapshot_hook).take();
            if let Some(hook) = hook { hook(); }
        }
        sw_proto::sort::stable_sort_by(&mut entries, |a, b| a.0.cmp(&b.0));
        let sids: Vec<_> = entries.iter().map(|(sid, _, _, _)| sid.clone()).collect();
        // 計畫 C1（Q6）：一次請求只掃一次 `/proc`，全部 session 共用同一份快照。
        self.shared.send_console_scan_all(&sids);
        // holder 掃描仍先於 GetState；actor 的共用預算由可開始送出請求時起算。
        let deadline = self.shared.clock.mono_ns().saturating_add(self.shared.list_query_timeout().as_nanos() as u64);
        let channels: Vec<_> = entries.iter().map(|_| crossbeam_channel::bounded(1)).collect();
        // 0＝待送，1＝待回覆，2＝完成。滿載 mailbox 也參與 Select，不阻擋其他 actor。
        let mut states = vec![0; entries.len()];
        while states.iter().any(|state| *state != 2) && self.shared.clock.mono_ns() < deadline {
            let completed = {
                let mut select = crossbeam_channel::Select::new();
                let mut operations = Vec::new();
                for (i, (_, actor, _, _)) in entries.iter().enumerate() {
                    match states[i] {
                        0 => { select.send(actor.control.raw()); operations.push((i, true)); }
                        1 => { select.recv(&channels[i].1); operations.push((i, false)); }
                        _ => {}
                    }
                }
                #[cfg(feature = "test-fakes")]
                let wait_hook = lock(&self.shared.list_wait_hook).clone();
                let remaining = Duration::from_nanos(deadline.saturating_sub(self.shared.clock.mono_ns()));
                // 掛鉤表的鎖只保護複製，不得跨越阻塞等待而串行化不同清單請求。
                #[cfg(feature = "test-fakes")]
                let injected_wait = if let Some(wait) = wait_hook {
                    match select.try_select() {
                        Ok(operation) => Some(Some(operation)),
                        Err(_) => { lock(&wait)(remaining); Some(None) }
                    }
                } else { None };
                #[cfg(not(feature = "test-fakes"))]
                let injected_wait = None;
                // 沒有安裝掛鉤時與正式版共用同一條等待路徑。
                let operation = injected_wait.unwrap_or_else(|| select.select_timeout(remaining).ok());
                match operation {
                    Some(operation) => {
                        let (i, send) = operations[operation.index()];
                        if send {
                            let event = ControlEvent::Request { req: SessionRequest::GetState, reply: channels[i].0.clone() };
                            let sent = operation.send(entries[i].1.control.raw(), Box::new(event)).is_ok();
                            Some((i, if sent { 1 } else { 2 }, None))
                        } else {
                            let row = operation.recv(&channels[i].1).ok().and_then(Result::ok).and_then(|reply| session_of(&reply));
                            Some((i, 2, row))
                        }
                    }
                    None => None,
                }
            };
            let Some((i, state, row)) = completed else { break; };
            states[i] = state;
            if let Some(row) = row { merge_list_response(&mut entries[i].2, row); }
        }
        // 期限到時仍收下已排入回覆通道的正常列，不再等未回應的 actor。
        for (i, (_, _, row, _)) in entries.iter_mut().enumerate() {
            if states[i] == 1 {
                if let Some(response) = channels[i].1.try_recv().ok().and_then(Result::ok).and_then(|reply| session_of(&reply)) {
                    merge_list_response(row, response);
                }
            }
        }
        entries.into_iter().map(|(_, _, mut row, binding)| {
            let by_id = str_of(&row, "device_by_id");
            // 只在取識別時持有 ownership 鎖，不與下面的診斷快照鎖巢狀。
            let usb = by_id.as_ref().and_then(|id| lock(&self.shared.inner).raw_devices.iter()
                .find(|(key, _)| key == id).and_then(|(_, info)| info.usb.clone()));
            if let Some(usb) = usb {
                row.0.insert("usb".into(), pydict! {
                    "vid_pid" => usb.vid_pid.clone(), "instance" => usb.instance.clone(),
                    "serial" => usb.serial.clone(), "location" => usb.location.clone()
                }.into());
            }
            let (snapshot, io) = binding;
            let current = lock(&io.console_binding).clone();
            // P9：端點回覆期間若整份資料已換版，省略該次診斷，避免混入重試前的原因。
            if snapshot.as_ref().zip(current.as_ref()).is_some_and(|(a, b)| Arc::ptr_eq(a, b)
                && (row.get("stale") == Some(&PyValue::Bool(true))
                    || row.get("state").and_then(PyValue::as_str) == Some("RELEASED")
                    || row.get("console_endpoint").and_then(PyValue::as_str) == a.endpoint.as_deref())) {
                annotate_console_port(&mut row, snapshot);
            }
            self.shared.annotate_serial_console(&io, &mut row);
            row
        }).collect()
    }

    /// 交接專用完整 session 快照；任何 actor 查詢失敗都回傳該 session 的 COM，呼叫端必須 fail closed。
    pub fn list_sessions_checked(&self) -> Result<Vec<PyDict>, String> {
        let mut sessions: Vec<(String, String)> = lock(&self.shared.inner)
            .sessions
            .values()
            .map(|entry| (entry.sid.clone(), entry.profile.com.clone()))
            .collect();
        sw_proto::sort::stable_sort_by(&mut sessions, |a, b| a.0.cmp(&b.0));
        // 計畫 C1（Q6）：同 `list_sessions`，一次快照共用。
        let sids: Vec<String> = sessions.iter().map(|(sid, _)| sid.clone()).collect();
        self.shared.send_console_scan_all(&sids);
        sessions
            .into_iter()
            .map(|(sid, com)| self.shared.session_public_checked_scanned(&sid).map_err(|_| com))
            .collect()
    }

    /// Python `add_rx_observer`：之後建立的 session bridge reader 依序通知（daemon 於 bootstrap attach 前註冊）。
    pub fn add_rx_observer(&self, observer: Arc<dyn crate::uart_bridge::RxObserver>) {
        lock(&self.shared.rx_observers).push(observer);
    }

    /// `test-fakes`：回傳指定 session 各 socket/console ring 的排隊與丟棄診斷。
    #[cfg(feature = "test-fakes")]
    pub fn console_hub_diagnostics(&self, selector: &str) -> Vec<(String, usize, u64)> {
        let inner = lock(&self.shared.inner);
        let Some(entry) = inner.resolve(selector) else {
            return Vec::new();
        };
        let current_hub = lock(&entry.io.hub).clone();
        let Some(hub) = current_hub.as_ref() else {
            return Vec::new();
        };
        let display = lock(&hub.status.ring_display);
        let dropped = lock(&hub.status.ring_dropped);
        display
            .iter()
            .map(|(client_id, bytes)| {
                (
                    client_id.clone(),
                    *bytes,
                    dropped.get(client_id).copied().unwrap_or_default(),
                )
            })
            .collect()
    }

    /// `test-fakes`：取得指定 session 的 ConsoleHub，供 release／recover 交錯測試控制 hub queue。
    #[cfg(feature = "test-fakes")]
    pub fn console_hub_for_test(
        &self,
        selector: &str,
    ) -> Option<Arc<crate::human_console::hub::HubHandle>> {
        let inner = lock(&self.shared.inner);
        let entry = inner.resolve(selector)?;
        let hub = lock(&entry.io.hub).clone();
        hub
    }

    /// `test-fakes`：暫停下一個 human TX 完成事件進入 core 前，供交錯測試控制回報時序。
    #[cfg(feature = "test-fakes")]
    pub fn pause_next_human_tx_completed_for_test(
        &self,
        selector: &str,
    ) -> Option<(crossbeam_channel::Receiver<()>, Sender<()>)> {
        let inner = lock(&self.shared.inner);
        let entry = inner.resolve(selector)?;
        Some(entry.actor.probe.pause_before_next("HumanTxCompleted"))
    }

    /// `test-fakes`：透過 session actor 建立一筆在途 human TX 及一筆 backlog。
    #[cfg(feature = "test-fakes")]
    pub fn seed_human_tx_lane_for_test(
        &self,
        selector: &str,
        first: Vec<u8>,
        backlog: Vec<u8>,
        timeout: Duration,
    ) -> bool {
        let control = {
            let inner = lock(&self.shared.inner);
            let Some(entry) = inner.resolve(selector) else {
                return false;
            };
            entry.actor.control.clone()
        };
        let deadline = Instant::now() + timeout;
        let (reply, response) = crossbeam_channel::bounded(1);
        if control
            .send_timeout(
                ControlEvent::TestHumanLaneSeed {
                    first,
                    backlog,
                    reply,
                },
                deadline.saturating_duration_since(Instant::now()),
            )
            .is_err()
        {
            return false;
        }
        response
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or(false)
    }

    /// `test-fakes`：等待 actor mailbox、human backlog、pump 與 writer 的 human TX 工作全部結算。
    /// 有限期限內未能確認完整靜止時回傳 `false`。
    #[cfg(feature = "test-fakes")]
    pub fn wait_human_tx_lane_quiescent_for_test(&self, selector: &str, timeout: Duration) -> bool {
        let (control, probe, status) = {
            let inner = lock(&self.shared.inner);
            let Some(entry) = inner.resolve(selector) else {
                return false;
            };
            let current_hub = lock(&entry.io.hub).clone();
            let Some(hub) = &current_hub else {
                return false;
            };
            (
                entry.actor.control.clone(),
                entry.actor.probe.clone(),
                hub.status.clone(),
            )
        };
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (reply, response) = crossbeam_channel::bounded(1);
            if control
                .send_timeout(
                    ControlEvent::TestHumanLaneSnapshot { reply },
                    remaining,
                )
                .is_err()
            {
                return false;
            }
            let Ok(snapshot) = response.recv_timeout(deadline.saturating_duration_since(Instant::now())) else {
                return false;
            };
            let effects = status.human_tx_effects_issued.load(Ordering::Acquire);
            let handled = probe.human_tx_completed_handled();
            let pump_submitted = status.human_tx_pump_submitted.load(Ordering::Acquire);
            let pump_completed = status.human_tx_pump_completed.load(Ordering::Acquire);
            let pump_in_flight = status.human_tx_pump_in_flight.load(Ordering::Acquire);
            let writer_in_flight = status.human_tx_writer_in_flight.load(Ordering::Acquire);
            if snapshot.mailbox_empty
                && snapshot.backlog_empty
                && snapshot.lane_in_flight_empty
                && effects == handled
                && pump_submitted == pump_completed
                && pump_in_flight == 0
                && writer_in_flight == 0
            {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// `test-fakes`：在 data lane 尾端放入屏障，等 actor 處理此前的資料與同步 effects。
    #[cfg(feature = "test-fakes")]
    pub fn wait_data_lane_barrier_for_test(&self, selector: &str, timeout: Duration) -> bool {
        let actor = {
            let inner = lock(&self.shared.inner);
            let Some(entry) = inner.resolve(selector) else {
                return false;
            };
            entry.actor.clone()
        };
        let (reply, ack) = crossbeam_channel::bounded(1);
        let deadline = Instant::now() + timeout;
        if actor
            .data
            .send_timeout(
                DataEvent::TestBarrier { reply },
                deadline.saturating_duration_since(Instant::now()),
            )
            .is_err()
        {
            return false;
        }
        ack.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_ok()
    }

    /// `{by_id, real_path}` 依 by_id 排序；保留掃描來源名稱。
    pub fn list_devices(&self) -> Vec<PyDict> {
        let mut devices: Vec<(String, String)> = lock(&self.shared.inner)
            .devices
            .values()
            .map(|d| (d.by_id.clone(), d.real_path.clone()))
            .collect();
        sw_proto::sort::stable_sort(&mut devices);
        devices
            .into_iter()
            .map(|(by_id, real_path)| pydict! { "by_id" => by_id, "real_path" => real_path })
            .collect()
    }

    /// `bind_session`：`state.json` 寫入失敗 → `Err`（framing 轉 EXCEPTION）。
    pub fn bind(&self, selector: &str, by_id: &str) -> Result<PyDict, PyErr> {
        let mut requested = None;
        let result = self.bind_with(selector, by_id, &mut requested);
        // 0.5.3 收斂（Q5）：關閉舊綁定的預開 handle 期間登記在該作業上的插回或再解析要求，改綁有結果之後才補排：改綁成功時
        // 這塊板已不屬於本 session，照新裝置處理；改綁沒有成立時由本 session 接回。
        if let Some((old_by_id, after_clear)) = requested {
            self.shared
                .spawn_attach_with(&old_by_id, after_clear, false, None);
        }
        result
    }

    /// [`Self::bind`] 本體；`requested` 帶回 `close_parked_for_bind` 收尾的作業上尚未處理的重新 attach 要求。
    fn bind_with(
        &self,
        selector: &str,
        by_id: &str,
        requested: &mut Option<(String, bool)>,
    ) -> Result<PyDict, PyErr> {
        let by_id = by_id.trim().to_string();
        if by_id.is_empty() {
            return Ok(pydict! { "ok" => false, "error_code" => "INVALID_ARGS" });
        }

        // OD-63：佔位在任何 pump、FLASHING／在途 op／stopping／衝突檢查與持久化前早退。
        let (sid, released_placeholder) = {
            let inner = lock(&self.shared.inner);
            let Some(e) = inner.resolve(selector) else {
                return Ok(pydict! {
                    "ok" => false,
                    "error_code" => "SESSION_NOT_FOUND",
                    "selector" => selector.to_string()
                });
            };
            (e.sid.clone(), e.released_placeholder)
        };
        if released_placeholder {
            let Some(public) = self.shared.session_public(&sid) else {
                return Ok(pydict! {
                    "ok" => false,
                    "error_code" => "SESSION_NOT_FOUND",
                    "selector" => selector.to_string()
                });
            };
            return Ok(pydict! {
                "ok" => true,
                "released" => true,
                "recommended_action" => "device_attach",
                "session" => public
            });
        }

        self.pump();
        let wait_now = || {
            #[cfg(all(test, feature = "test-fakes"))]
            if let Some(clock) = lock(&self.shared.bind_wait_clock).clone() {
                return clock();
            }
            Instant::now()
        };
        let deadline = wait_now() + ATTACH_OP_WAIT;
        if let Some(sid) = self.resolve(selector) {
            if !lock(&self.shared.inner).stopping {
                if let Some(public) = self.shared.session_public(&sid) {
                    if str_of(&public, "state").as_deref() == Some("FLASHING")
                        || self.flash_critical_sid(&sid)
                    {
                        // FLASHING 或 flash probe 臨界區不得 rebind（Python 於 DEVICE_ALREADY_BOUND 之前判定；#83 RACE-2 final）。
                        return Ok(flashing_busy(public));
                    }
                }
            }
        }
        let (sid, io, opening_token) = loop {
            let mut inner = lock(&self.shared.inner);
            let Some(e) = inner.resolve(selector) else {
                return Ok(pydict! {
                    "ok" => false,
                    "error_code" => "SESSION_NOT_FOUND",
                    "selector" => selector.to_string()
                });
            };
            let sid = e.sid.clone();
            let old_by_id = e.profile.device_by_id.clone();
            let io = e.io.clone();
            // actor 尚未確認接手的所有在途階段都交同一停止路徑；逾時後仍接續等待原 token。
            let opening_token = match inner.custody.pending_for(&old_by_id) {
                Some(crate::custody::CustodyBarrier::Pending(rec))
                    if rec.owner == crate::custody::CustodyOwner::Session { actor: e.actor_id }
                        && !matches!(rec.phase, crate::custody::CustodyPhaseSnapshot::Held) =>
                {
                    Some(rec.token)
                }
                _ => None,
            };
            // #26：舊 by_id 的 attach op 進行中 → 取消並等待（上限 3000 ms）後重試；逾時 → SESSION_RECOVERING。本 session 的
            // W6 再解析作業（`external`）改由 actor 的 bind 以 `ClaimForStop` 取消並等到終態（BindWait 3000 ms，設計 §3.1.4
            // bind；S2-PAR-wp510r R4 移除再解析的 manager 等待迴圈）。
            if let Some(op) = inner
                .inflight
                .get(&old_by_id)
                .filter(|op| !op.external.load(Ordering::SeqCst))
                .cloned()
            {
                op.cancel();
                if op.parked.swap(false, Ordering::SeqCst) {
                    // 未消費的預開作業沒有 worker，不可等待（審查 P8-503c341-1）：Python 自 `_preopened_ports` 取出後直接
                    // `_finish_attach_op` 關閉 handle，再遞迴重試 bind（`origin/main:sw_core/session_manager.py:3680-3694`、
                    // `:3727`）。鎖內認領、作業留在 `inflight` 直到關閉回條，期間其他入口視同在途作業而不開埠。
                    drop(inner);
                    if self.close_parked_for_bind(&old_by_id, &op) {
                        *requested = Some((old_by_id, op.after_clear.load(Ordering::SeqCst)));
                    }
                    continue;
                }
                #[cfg(all(test, feature = "test-fakes"))]
                {
                    let hook = lock(&self.shared.bind_pre_wait_hook).take();
                    if let Some(hook) = hook {
                        hook();
                    }
                }
                let now = wait_now();
                if now >= deadline {
                    drop(inner);
                    return Ok(self.attach_op_stalled_reply(&sid));
                }
                drop(
                    self.shared
                        .cv
                        .wait_timeout(inner, deadline - now)
                        .unwrap_or_else(|e| e.into_inner()),
                );
                continue;
            }
            // 舊 by_id 的 handle 已交給本 session、等待正式 bridge 接手（本 session 擁有的帳本紀錄）：由 actor 的 bind 取消並
            // 等到終態（設計 §3.1.4 bind；`SessionCore::bind_request` 的保管在途分支）。
            if inner.stopping {
                return Err(stopping_error());
            }
            if let Some(other) = inner
                .sessions
                .values()
                .find(|o| o.sid != sid && o.profile.device_by_id == by_id)
            {
                return Ok(pydict! {
                    "ok" => false,
                    "error_code" => "DEVICE_ALREADY_BOUND",
                    "device_by_id" => by_id.clone(),
                    "session_id" => other.sid.clone()
                });
            }
            // BC-34 H7：指定的名稱是線上裝置的別名（同一次掃描解析到同一個實體裝置），而裝置表以另一個 session 的
            // `device_by_id` 登錄這塊板 → 與指定正式名稱相同，回 DEVICE_ALREADY_BOUND，不做任何改綁。本 session 改用
            // 自己所持板子的別名照常允許（下方 `rename_for_bound_alias`）。
            if let Some(other) = inner
                .devices
                .iter()
                .filter(|(_, info)| device_names(info).contains(&by_id.as_str()))
                .find_map(|(key, _)| {
                    inner
                        .sessions
                        .values()
                        .find(|o| o.sid != sid && o.profile.device_by_id == *key)
                })
            {
                return Ok(pydict! {
                    "ok" => false,
                    "error_code" => "DEVICE_ALREADY_BOUND",
                    "device_by_id" => by_id.clone(),
                    "session_id" => other.sid.clone()
                });
            }
            // 改綁受理時即撤銷舊義務；成功改綁後也會以新世代使晚到的登記失效。
            inner.deliverer.cancel_obligation(&sid, None);
            break (sid, io, opening_token);
        };
        // SPEC-GAP 2（編排者 2026-11-11）：BindWait 期限以實時起算，actor 受理等待時以 `WaitAck::Bind` 告知，期限到仍未
        // 回覆即送 `BindDeadlineElapsed`（Python `bind_session` 以實時等待作業 `done`，`:3695-3710`）。
        let old_by_id = lock(&io.profile).device_by_id.clone();
        let (receipt_tx, receipt_rx) = crossbeam_channel::bounded(1);
        #[cfg(feature = "test-fakes")]
        {
            let hook = lock(&self.shared.bind_pre_request_hook).take();
            if let Some(hook) = hook { hook(); }
        }
        let mut result = match self.shared.actor_of(&sid) {
            Some(actor) => actor.request_with_ack_notice(
                |ack| SessionRequest::BindWithConsoleAck {
                    receipt: receipt_tx,
                    by_id: by_id.clone(),
                    ack,
                    opening_token,
                },
                QUERY_TIMEOUT + ATTACH_OP_WAIT,
            )?,
            None => self.shared.request(
                &sid,
                SessionRequest::Bind {
                    by_id: by_id.clone(),
                },
                QUERY_TIMEOUT + ATTACH_OP_WAIT,
            )?,
        };
        if !is_ok(&result) || result.get("already_bound") == Some(&PyValue::Bool(true)) {
            return Ok(result);
        }
        #[cfg(feature = "test-fakes")]
        {
            let hook = lock(&self.shared.bind_console_wait_hook).take();
            if let Some(hook) = hook { hook(); }
        }
        // P12：回條由實際執行 PublishBinding 的 actor 配對，不受並行 RPC 的事前取樣影響。
        if let Ok(Some(retired)) = receipt_rx.try_recv() {
            if !retired.wait() {
                self.shared.warn(format!("console hub 關閉超過 2 秒（session={sid}）；改綁已成功，舊 hub 繼續收尾"));
            }
        }
        // BC-34 H1：改綁到等待名稱穩定的裝置（指定正式名稱或別名）→ 結束等待，照改綁結果處理（手動路徑優先）。
        {
            let mut inner = lock(&self.shared.inner);
            let Inner {
                settling, devices, ..
            } = &mut *inner;
            settling.retain(|_, s| {
                devices
                    .get(&s.key)
                    .is_none_or(|info| !device_names(info).contains(&by_id.as_str()))
            });
        }
        // 未交給正式 bridge 的預開 handle（舊 by_id）關閉：Python 自 `_preopened_ports` 取出後關閉、例外忽略
        // （`origin/main:sw_core/session_manager.py:3776-3778`、`:3796-3800`）。
        if let Some(pre) = lock(&io.preopened).take() {
            self.shared.close_session_preopened(&old_by_id, pre);
        }
        let (has_device, bind_gen, actor_id) = {
            let inner = lock(&self.shared.inner);
            let Some(e) = inner
                .sessions
                .get(&sid)
                .filter(|e| e.profile.device_by_id == by_id)
            else {
                return Ok(result);
            };
            // actor 已先發布實際套用的世代；逾時後完成也同步，RPC 不再各自遞增。
            let (bind_gen, actor_id) = (e.binding_generation, e.actor_id);
            (inner.devices.contains_key(&by_id), bind_gen, actor_id)
        };
        if has_device {
            // 改綁目標若有未消費的預開作業（佔位退休落盤失敗留下）：Python `bind_session` 收尾 `_spawn_attach`，
            // `_attach_by_id` 取走 `_preopened_ports` 的作業並以同一 handle 建 bridge（`origin/main:sw_core/session_manager.py:4852-4854`、
            // `:4982`），因此把 handle 交給本 session 的正式 bridge，不重新開埠。
            // 移出在途表與寫入交接表在同一臨界區（Python `:4852-4854`），release／shutdown／bind 在任何時點都查得到。
            // 帳本紀錄以 C1′ 同 token 認領給本 session 的開埠工作（`Taken{OpenJob}`，handle 仍在使用；審查 P8-6a679fb-1），
            // 正式 bridge 接手（adopt）或關閉時結算。
            // 帳本紀錄以 C1′ 同 token 交給本 session（設計 C7：actor 先以 `AcceptCustody` 接受，在自己的執行緒認領為
            // `Taken{OpenJob}`，handle 放入 session 的 `io.preopened`，審查 P8-6a679fb-1）；`DeviceOnline` 之後以
            // `ClaimCustody` 由正式 bridge 接手，之前的 release／改綁／shutdown 由 actor 的停止收尾。
            let parked = {
                let inner = lock(&self.shared.inner);
                inner
                    .inflight
                    .get(&by_id)
                    .filter(|op| op.parked.load(Ordering::SeqCst))
                    .map(|op| op.token)
                    .and_then(|token| {
                        let current = inner.device_path(&by_id).map(str::to_string);
                        inner
                            .custody
                            .get_custody(&by_id)
                            .filter(|rec| {
                                rec.token == token
                                    && rec.owner == crate::custody::CustodyOwner::Parked
                                    && current.as_deref() == Some(rec.real_path.as_str())
                            })
                            .map(|rec| (token, rec.real_path.clone()))
                    })
            };
            if let Some((token, real_path)) = parked {
                self.shared
                    .offer_custody(&sid, &by_id, token, &real_path, false);
                self.shared.cv.notify_all();
            }
            #[cfg(feature = "test-fakes")]
            {
                // 先放開鎖再執行：暫停期間其他 bind 仍須能讀取（一次性）暫停點。
                let hook = lock(&self.shared.bind_pre_device_online_hook).take();
                if let Some(hook) = hook {
                    hook();
                }
            }
            // Python：裝置在線 → 回覆前活 session 即 ATTACHING、last_error None，再 spawn attach。
            // 經請求通道的 DeviceOnline 套用並回覆活 session（審查 F70：不得只改回應副本）。
            let real = lock(&self.shared.inner)
                .device_path(&by_id)
                .map(str::to_string);
            if let Some(real_path) = real.filter(|_| !lock(&self.shared.inner).stopping) {
                let applied = self.shared.request(
                    &sid,
                    SessionRequest::DeviceOnline {
                        by_id: by_id.clone(),
                        real_path: real_path.clone(),
                        bind_gen,
                    },
                    QUERY_TIMEOUT,
                );
                if applied.is_err() {
                    #[cfg(feature = "test-fakes")]
                    {
                        let hook = lock(&self.shared.bind_delivery_pre_register_hook).take();
                        if let Some(hook) = hook {
                            hook();
                        }
                    }
                    let mut inner = lock(&self.shared.inner);
                    if inner.delivery_is_current(actor_id, &by_id, &real_path, bind_gen) {
                        inner
                            .deliverer
                            .add_obligation(&sid, &by_id, &real_path, bind_gen, actor_id);
                        if let Some(obligation) = inner.deliverer.obligations.get_mut(&sid) {
                            obligation.next_at = Instant::now();
                        }
                    }
                } else {
                    let mut inner = lock(&self.shared.inner);
                    if inner
                        .deliverer
                        .obligations
                        .get(&sid)
                        .is_some_and(|ob| ob.actor == actor_id && ob.bind_gen == bind_gen)
                    {
                        inner.deliverer.cancel_obligation(&sid, Some(bind_gen));
                    }
                }
                if let Some(PyValue::Dict(mut live)) =
                    applied.ok().and_then(|r| r.get("session").cloned())
                {
                    // alias 以 manager 鏡像為準（同 `session_public`）。
                    if let Some(e) = lock(&self.shared.inner).sessions.get(&sid) {
                        live.insert("alias", PyValue::from(e.profile.alias.clone()));
                    }
                    result.insert("session", PyValue::Dict(live));
                }
            }
        } else {
            // BC-34 Y12：綁到線上裝置的其他路徑（同一次掃描解析到同一實體裝置）時，以最近一次掃描重新命名裝置表，使裝置
            // 以新名稱出現並 attach；與 watcher 的 Delta 同樣在 pump 鎖內處理，避免以較舊的掃描覆寫。
            let _guard = lock(&self.pump_lock);
            self.shared.rename_for_bound_alias(&by_id);
        }
        Ok(result)
    }

    /// bind 重試前收尾舊 by_id 已認領的未消費預開作業（Python `bind_session` 的 `pending_attach_unconsumed` 分支，
    /// `origin/main:sw_core/session_manager.py:3680-3694`）：Python 已先把作業自 `_preopened_ports` 取出（`:3681`），
    /// `_finish_attach_op` 關閉失敗只告警並回 False（`:4322-4332`），不放回任何表、也不寫 `_draining_by_ids`（該表只由
    /// bridge 排空寫入 `:1324`、`:2774-2775`）。作業的 `session_id` 為 `dynamic:<by_id>`（`:3608`）查無 session，不回
    /// RECOVERING（`:3697-3700`）而遞迴重試（`:3727`），改綁照常 `_spawn_attach`（`:3810-3812`）。
    ///
    /// 作業在關閉期間留在 `inflight`（其他入口視同在途而不開埠），回條到後不論結果一律移除；關閉失敗只告警。
    ///
    /// 回傳關閉期間是否有插回或再解析的要求登記在這個作業上（與 `finish_worker_op` 的「重起」同一條件），由 `bind` 補排。
    fn close_parked_for_bind(&self, by_id: &str, op: &AttachOp) -> bool {
        let pre = {
            let mut inner = lock(&self.shared.inner);
            inner
                .custody
                .claim_for_release(by_id, op.token)
                .ok()
                .flatten()
                .map(|parts| {
                    let real_path = inner.device_path(by_id).unwrap_or("").to_string();
                    Preopened::claimed(real_path, parts, op.token)
                })
                .or_else(|| op.take_preopened())
        };
        let closed = pre.is_none_or(|pre| self.shared.close_session_preopened(by_id, pre));
        let mut inner = lock(&self.shared.inner);
        let mut release_watch = None;
        let mut requested = false;
        if inner
            .inflight
            .get(by_id)
            .is_some_and(|current| Arc::ptr_eq(&current.cancelled, &op.cancelled))
        {
            inner.inflight.remove(by_id);
            // 0.5.3 收斂（Q7）：只移除本作業登記的 `Opening` 紀錄。
            if let Some(rec) = inner.custody.custody.get(by_id) {
                if matches!(rec.phase, crate::custody::CustodyPhase::Opening { .. })
                    && op.owns_record(rec.token)
                {
                    inner.custody.custody.remove(by_id);
                }
            }
            // 0.5.3 收斂（Q1、Q2）：關閉期間作業以在途（非 parked）留在表中，此時到達的 release 把等待登記在作業上
            // （`claim_by_id_for_release_locked`）；作業移出時一併結算，否則 release 等不到終態、session 停在 RECOVERING。
            release_watch = Shared::settle_release_watch_locked(&mut inner, op, closed, None);
            requested = op.wants_respawn();
        }
        drop(inner);
        self.shared.cv.notify_all();
        Shared::notify_release_watch(release_watch);
        requested
    }

    /// #26：attach op 取消後 3000 ms 內未收斂（Python 設 RECOVERING＋drain_stalled 並回 SESSION_RECOVERING）。
    /// #26 逾時：Python `bind_session` 直接寫活 session（state RECOVERING、drain_stalled、drain_timeout_epoch＝
    /// attach op 的 bridge_generation），回應取自寫入後的 session（審查 F64：不得只改回應副本）。
    fn attach_op_stalled_reply(&self, sid: &str) -> PyDict {
        let epoch = self
            .shared
            .session_public(sid)
            .and_then(|s| s.get("bridge_generation").and_then(PyValue::as_i64))
            .unwrap_or(0)
            .max(0) as u64;
        match self.shared.request(
            sid,
            SessionRequest::MarkAttachStalled { epoch: Some(epoch) },
            QUERY_TIMEOUT,
        ) {
            Ok(reply) => reply,
            Err(_) => pydict! {
                "ok" => false,
                "error_code" => "SESSION_RECOVERING",
                "drain_stalled" => true,
                "drain_timeout_epoch" => PyValue::from(epoch as i64),
            },
        }
    }

    /// `_resolve_device_key`：selector → (device_key, 是否為 yaml-target)。
    fn resolve_device_key(&self, selector: &str) -> Option<(String, bool)> {
        let inner = lock(&self.shared.inner);
        for e in inner.sessions.values() {
            if selector == e.sid || selector == e.profile.com || selector == e.profile.alias {
                return Some((
                    e.profile.device_by_id.clone(),
                    e.profile_source == "yaml-target",
                ));
            }
        }
        for e in inner.sessions.values() {
            if e.profile.device_by_id == selector {
                return Some((selector.to_string(), e.profile_source == "yaml-target"));
            }
        }
        if inner.devices.contains_key(selector)
            || selector.starts_with("/dev/serial/by-id/")
            || selector.starts_with("/dev/serial/by-path/")
        {
            return Some((selector.to_string(), false));
        }
        None
    }

    /// `pin_session`：不 reattach（下次 attach 由 #181 再解析套用）。
    pub fn pin(&self, selector: &str, profile: &str) -> Result<PyDict, PyErr> {
        if self.shared.template_by_name(profile).is_none() {
            return Ok(pydict! { "ok" => false, "error_code" => "UNKNOWN_PROFILE" });
        }
        let Some((key, explicit)) = self
            .resolve_device_key(selector)
            .filter(|(k, _)| !k.is_empty())
        else {
            return Ok(pydict! { "ok" => false, "error_code" => "DEVICE_NOT_FOUND" });
        };
        if explicit {
            return Ok(pydict! { "ok" => false, "error_code" => "PROFILE_IS_EXPLICIT" });
        }
        let alias_update = {
            let inner = lock(&self.shared.inner);
            inner
                .session_by_id(&key)
                .filter(|entry| entry.profile_source != "yaml-target")
                .and_then(|entry| {
                    let sid = entry.sid.as_str();
                    let by_id = entry.profile.device_by_id.as_str();
                    let automatic = format!(
                        "{}+{}",
                        entry.profile.template.profile_name,
                        pyint_i128(&entry.profile.act_no)
                    );
                    let mut registry =
                        AliasRegistry::load(self.shared.model_snapshot().aliases);
                    let choice = registry.resolve_for_session(sid, by_id, &automatic);
                    (choice.kind == AliasKind::Session
                        && registry.associate_custom_session_with_device(
                            &choice.alias,
                            sid,
                            by_id,
                            &self.shared.now_iso(),
                        ))
                    .then(|| {
                        (
                            choice.alias.clone(),
                            registry.row(&choice.alias).cloned().unwrap_or_default(),
                        )
                    })
                })
        };
        let device_key = key.clone();
        let name = profile.to_string();
        self.shared
            .commit_sync(move |m| {
                m.apply(StateDelta::Pin {
                    device_key,
                    profile: Some(name),
                });
                if let Some((alias, row)) = alias_update {
                    m.apply(StateDelta::AliasSet {
                        alias,
                        row: Some(row),
                    });
                }
            })
            .map_err(|e| commit_error(&e))?;
        Ok(pydict! { "ok" => true, "device_key" => key, "profile" => profile.to_string() })
    }

    pub fn unpin(&self, selector: &str) -> Result<PyDict, PyErr> {
        let Some((key, explicit)) = self
            .resolve_device_key(selector)
            .filter(|(k, _)| !k.is_empty())
        else {
            return Ok(pydict! { "ok" => false, "error_code" => "DEVICE_NOT_FOUND" });
        };
        if explicit {
            return Ok(pydict! { "ok" => false, "error_code" => "PROFILE_IS_EXPLICIT" });
        }
        let device_key = key.clone();
        self.shared
            .commit_sync(move |m| {
                m.apply(StateDelta::Pin {
                    device_key,
                    profile: None,
                })
            })
            .map_err(|e| commit_error(&e))?;
        Ok(pydict! { "ok" => true, "device_key" => key })
    }

    /// `alias.list`：`{"ok":true,"aliases":[...]}`（依 alias 字典序）。
    pub fn alias_list(&self) -> PyDict {
        let reg = AliasRegistry::load(self.shared.model_snapshot().aliases);
        let inner = lock(&self.shared.inner);
        let rows: Vec<PyValue> = reg
            .list_alias()
            .into_iter()
            .map(|mut row| {
                let name = row
                    .get("alias")
                    .and_then(PyValue::as_str)
                    .unwrap_or_default();
                let registry_row = reg.row(name);
                let active = reg.is_active_alias(name);
                let live_alias_users = inner
                    .sessions
                    .values()
                    .filter(|entry| entry.profile.alias == name)
                    .count();
                let alias_user_sids: HashSet<&str> = inner
                    .sessions
                    .values()
                    .filter(|entry| entry.profile.alias == name)
                    .map(|entry| entry.sid.as_str())
                    .collect();
                let selector_conflict = inner.sessions.values().any(|entry| {
                    (entry.sid == name || entry.profile.com == name)
                        && !alias_user_sids.contains(entry.sid.as_str())
                });
                let reserved_selector =
                    !reg.is_yaml_alias(name) && is_reserved_selector_name(name);
                let targets_live_session = live_alias_users > 0;
                row.insert(
                    "effective",
                    PyValue::Bool(
                        active && targets_live_session && !selector_conflict && !reserved_selector,
                    ),
                );
                row.insert(
                    "conflict",
                    PyValue::Bool(
                        registry_row.is_some_and(has_conflict)
                            || live_alias_users > 1
                            || selector_conflict
                            || reserved_selector,
                    ),
                );
                PyValue::Dict(row)
            })
            .collect();
        pydict! { "ok" => true, "aliases" => PyValue::List(rows) }
    }

    /// `alias.set`：立即更新 actor 與鏡像，dynamic session 以 registry 來源保存自訂 alias。
    ///
    /// Python `session_manager.py:2612-2620` 的存在檢查、更新與 `_save_state()` 全在 manager lock 內；OD-63 佔位退休
    /// （`retire_released_placeholder_locked`，Python `:3640-3652`）同樣持 manager 鎖移除 entry。Rust 等 actor 確認時
    /// 不能持鎖，故提交前於 manager 鎖內重驗同一 entry（同一 actor）仍在，並持鎖完成持久化；退休後到的 alias
    /// 回 `SESSION_NOT_FOUND`，不寫回已退休 sid（wp510 第三次整包審查 Medium）。鎖序 inner → model，與
    /// `session_from_template_locked` 相同。
    pub fn alias_set(&self, sid: &str, alias: &str) -> Result<PyDict, PyErr> {
        if is_reserved_selector_name(alias) {
            return Ok(alias_conflict_response());
        }
        let not_found = || {
            pydict! {
                "ok" => false,
                "error_code" => "SESSION_NOT_FOUND",
                "session_id" => sid.to_string()
            }
        };
        // 兩個請求都能在此之前到達；衝突 owner 只在操作鎖內判定。
        #[cfg(feature = "test-fakes")]
        {
            let hook = lock(&self.shared.alias_pre_lock_hook).clone();
            if let Some(hook) = hook {
                hook();
            }
        }
        let _operation = lock(&self.shared.alias_operation_lock);
        let (actor, old_alias, active_alias) = {
            let inner = lock(&self.shared.inner);
            let Some(entry) = inner.sessions.get(sid) else {
                return Ok(not_found());
            };
            let registry = AliasRegistry::load(self.shared.model_snapshot().aliases);
            let locked_conflict = alias_claimed_by_other(
                &inner,
                &registry,
                alias,
                sid,
                &entry.profile_source,
                &entry.profile.device_by_id,
            );
            if locked_conflict {
                drop(inner);
                #[cfg(feature = "test-fakes")]
                if let Some(hook) = lock(&self.shared.alias_locked_conflict_hook).take() {
                    hook();
                }
                return Ok(alias_conflict_response());
            }
            let active_alias = alias_set_plan(
                &inner,
                registry,
                AliasSetInput {
                    sid,
                    by_id: &entry.profile.device_by_id,
                    source: &entry.profile_source,
                    profile: &entry.profile,
                    requested_alias: alias,
                    now_iso: &self.shared.now_iso(),
                },
            )
            .0;
            (entry.actor.clone(), entry.profile.alias.clone(), active_alias)
        };
        let still_same_session = |inner: &Inner| {
            inner
                .sessions
                .get(sid)
                .is_some_and(|e| Arc::ptr_eq(&e.actor, &actor))
        };
        // actor 持有的 profile 一併更新並等確認（GetState／submit 等回應中的 `session.alias`；sol-backfill p5 #3）。
        let applied = match actor.request(
            SessionRequest::SetAlias {
                alias: active_alias.clone(),
            },
            QUERY_TIMEOUT,
        ) {
            Ok(applied) => applied,
            // 確認前 session 已退休（actor 隨之停止）：Python 持鎖時只會看到 session 不存在。
            Err(_) if !still_same_session(&lock(&self.shared.inner)) => return Ok(not_found()),
            Err(error) => return Err(error),
        };
        if !is_ok(&applied) {
            return Ok(applied);
        }
        #[cfg(feature = "test-fakes")]
        if let Some(hook) = lock(&self.shared.alias_pre_commit_hook).as_ref() {
            hook();
        }
        let mut inner = lock(&self.shared.inner);
        if !still_same_session(&inner) {
            return Ok(not_found());
        }
        let entry = inner.sessions.get(sid).expect("identity checked");
        let latest_registry = AliasRegistry::load(self.shared.model_snapshot().aliases);
        let conflicts_now = alias_claimed_by_other(
            &inner,
            &latest_registry,
            alias,
            sid,
            &entry.profile_source,
            &entry.profile.device_by_id,
        );
        let (latest_alias, row_updates) = if conflicts_now {
            drop(inner);
            let _ = actor.request(
                SessionRequest::SetAlias {
                    alias: old_alias.clone(),
                },
                QUERY_TIMEOUT,
            );
            return Ok(alias_conflict_response());
        } else {
            alias_set_plan(
                &inner,
                latest_registry,
                AliasSetInput {
                    sid,
                    by_id: &entry.profile.device_by_id,
                    source: &entry.profile_source,
                    profile: &entry.profile,
                    requested_alias: alias,
                    now_iso: &self.shared.now_iso(),
                },
            )
        };
        if latest_alias != active_alias {
            drop(inner);
            let _ = actor.request(
                SessionRequest::SetAlias {
                    alias: old_alias,
                },
                QUERY_TIMEOUT,
            );
            return Ok(alias_conflict_response());
        }
        if let Some(entry) = inner.sessions.get_mut(sid) {
            let mut entry_profile = entry.profile.clone();
            entry_profile.alias = active_alias.clone();
            *lock(&entry.io.profile) = entry_profile.clone();
            entry.profile = entry_profile;
        }
        let committed = if row_updates.is_empty() {
            Ok(())
        } else {
            self.shared
                .commit_sync(move |m| {
                    for (name, row) in row_updates {
                        m.apply(StateDelta::AliasSet {
                            alias: name,
                            row: Some(row),
                        });
                    }
                })
        };
        drop(inner);
        committed.map_err(|e| commit_error(&e))?;
        drop(_operation);
        #[cfg(feature = "test-fakes")]
        if let Some(hook) = lock(&self.shared.alias_post_commit_hook).take() {
            hook();
        }
        Ok(pydict! { "ok" => true, "session_id" => sid.to_string(), "alias" => alias.to_string() })
    }

    pub fn alias_assign(
        &self,
        by_id: &str,
        alias: &str,
        profile: Option<&str>,
    ) -> Result<PyDict, PyErr> {
        if is_reserved_selector_name(alias) {
            return Ok(alias_conflict_response());
        }
        let _operation = lock(&self.shared.alias_operation_lock);
        let by_id = by_id.to_string();
        let requested_alias = alias.to_string();
        let (mut registry, original_registry, live) = {
            let inner = lock(&self.shared.inner);
            let live = inner.session_by_id(&by_id).and_then(|entry| {
                (entry.profile_source != "yaml-target").then(|| {
                    (
                        entry.sid.clone(),
                        entry.actor.clone(),
                        entry.profile.clone(),
                        entry.profile_source.clone(),
                    )
                })
            });
            let target_sid = live.as_ref().map(|(sid, _, _, _)| sid.as_str());
            if selector_name_taken(&inner, &requested_alias, target_sid) {
                return Ok(alias_conflict_response());
            }
            let mut registry = AliasRegistry::load(self.shared.model_snapshot().aliases);
            let original_registry = registry.clone();
            registry.assign_by_id(&by_id, &requested_alias, profile, &self.shared.now_iso());
            (registry, original_registry, live)
        };
        let mut active_alias = requested_alias.clone();
        if let Some((sid, _, profile, _)) = live.as_ref() {
            let automatic = format!(
                "{}+{}",
                profile.template.profile_name,
                pyint_i128(&profile.act_no)
            );
            let inner = lock(&self.shared.inner);
            if alias_taken(&inner, &requested_alias, Some(sid)) {
                active_alias = unique_automatic_alias(
                    &inner,
                    &registry,
                    &profile.template.profile_name,
                    pyint_i128(&profile.act_no),
                    Some(sid),
                );
                registry.set_automatic_for_session(sid, &active_alias, &self.shared.now_iso());
            } else {
                active_alias = registry.resolve_for_session(sid, &by_id, &automatic).alias;
            }
        }
        let row_updates = changed_alias_rows(&original_registry, &registry);
        #[cfg(feature = "test-fakes")]
        if let Some(hook) = lock(&self.shared.alias_pre_commit_hook).as_ref() {
            hook();
        }
        let inner = lock(&self.shared.inner);
        let target_sid = live.as_ref().map(|(sid, _, _, _)| sid.as_str());
        if selector_name_taken(&inner, &requested_alias, target_sid) {
            return Ok(alias_conflict_response());
        }
        self.shared
            .commit_sync(move |m| {
                for (alias, row) in row_updates {
                    m.apply(StateDelta::AliasSet {
                        alias,
                        row: Some(row),
                    });
                }
            })
            .map_err(|e| commit_error(&e))?;
        drop(inner);
        if let Some((sid, actor, _, _)) = live {
            let applied = actor.request(
                SessionRequest::SetAlias {
                    alias: active_alias.clone(),
                },
                QUERY_TIMEOUT,
            )?;
            if !is_ok(&applied) {
                return Ok(applied);
            }
            let mut inner = lock(&self.shared.inner);
            if let Some(entry) = inner
                .sessions
                .get_mut(&sid)
                .filter(|entry| Arc::ptr_eq(&entry.actor, &actor))
            {
                entry.profile.alias = active_alias.clone();
                *lock(&entry.io.profile) = entry.profile.clone();
            }
        }
        Ok(pydict! { "ok" => true, "alias" => requested_alias, "device_by_id" => by_id })
    }

    /// `unassign_alias`：先寫 state.json（不論是否存在），再回報結果。
    pub fn alias_unassign(&self, alias: &str) -> Result<PyDict, PyErr> {
        let _operation = lock(&self.shared.alias_operation_lock);
        let (existed, live, replacement, row_updates) = {
            let inner = lock(&self.shared.inner);
            let registry = AliasRegistry::load(self.shared.model_snapshot().aliases);
            let existed = registry.row(alias).is_some();
            let live = if existed {
                inner
                    .sessions
                    .values()
                    .find(|entry| {
                        entry.profile.alias == alias && entry.profile_source != "yaml-target"
                    })
                    .map(|entry| {
                        (
                            entry.sid.clone(),
                            entry.actor.clone(),
                            entry.profile.clone(),
                        )
                    })
            } else {
                None
            };
            if let Some((sid, _, profile)) = live.as_ref().filter(|_| existed) {
                let mut updated = registry.clone();
                updated.unassign(alias);
                let automatic = format!(
                    "{}+{}",
                    profile.template.profile_name,
                    pyint_i128(&profile.act_no)
                );
                let choice = updated.resolve_for_session(sid, &profile.device_by_id, &automatic);
                let mut replacement = choice.alias;
                if replacement == alias
                    || alias_taken(&inner, &replacement, Some(sid))
                    || updated.conflicts_with_claim(&replacement, sid, &profile.device_by_id)
                {
                    replacement = unique_automatic_alias_excluding(
                        &inner,
                        &updated,
                        &profile.template.profile_name,
                        pyint_i128(&profile.act_no),
                        Some(sid),
                        Some(alias),
                    );
                    updated.set_automatic_for_session(sid, &replacement, &self.shared.now_iso());
                } else if choice.kind == AliasKind::Automatic
                    && !updated.is_active_alias(&replacement)
                {
                    updated.set_automatic_for_session(sid, &replacement, &self.shared.now_iso());
                }
                (
                    existed,
                    live,
                    Some(replacement),
                    changed_alias_rows(&registry, &updated),
                )
            } else {
                (existed, live, None, Vec::new())
            }
        };

        let old_alias = alias.to_string();
        if let (Some((sid, actor, _)), Some(replacement)) = (live.as_ref(), replacement.as_ref()) {
            let applied = actor.request(
                SessionRequest::SetAlias {
                    alias: replacement.clone(),
                },
                QUERY_TIMEOUT,
            )?;
            if !is_ok(&applied) {
                return Ok(applied);
            }
            #[cfg(feature = "test-fakes")]
            if let Some(hook) = lock(&self.shared.alias_unassign_pre_commit_hook).take() {
                hook();
            }
            let mut inner = lock(&self.shared.inner);
            let Some(entry) = inner
                .sessions
                .get(sid)
                .filter(|entry| Arc::ptr_eq(&entry.actor, actor))
            else {
                drop(inner);
                let _ = actor.request(
                    SessionRequest::SetAlias { alias: old_alias },
                    QUERY_TIMEOUT,
                );
                return Ok(pydict! {
                    "ok" => false,
                    "error_code" => "SESSION_NOT_FOUND",
                    "session_id" => sid.clone()
                });
            };
            if alias_taken(&inner, replacement, Some(sid)) {
                drop(inner);
                let _ = actor.request(
                    SessionRequest::SetAlias { alias: old_alias },
                    QUERY_TIMEOUT,
                );
                return Ok(alias_conflict_response());
            }
            let mut profile = entry.profile.clone();
            profile.alias = replacement.clone();
            let remove_name = alias.to_string();
            let commit = self.shared.commit_sync(move |m| {
                m.apply(StateDelta::AliasSet {
                    alias: remove_name,
                    row: None,
                });
                for (name, row) in row_updates {
                    m.apply(StateDelta::AliasSet {
                        alias: name,
                        row: Some(row),
                    });
                }
            });
            if let Err(error) = commit {
                drop(inner);
                let _ = actor.request(
                    SessionRequest::SetAlias { alias: old_alias },
                    QUERY_TIMEOUT,
                );
                return Err(commit_error(&error));
            }
            if let Some(entry) = inner.sessions.get_mut(sid) {
                *lock(&entry.io.profile) = profile.clone();
                entry.profile = profile;
            }
            drop(inner);
        } else {
            let name = alias.to_string();
            self.shared
                .commit_sync(move |m| {
                    m.apply(StateDelta::AliasSet {
                        alias: name,
                        row: None,
                    })
                })
                .map_err(|e| commit_error(&e))?;
        }
        if !existed {
            return Ok(pydict! {
                "ok" => false,
                "error_code" => "ALIAS_NOT_FOUND",
                "alias" => alias.to_string()
            });
        }
        Ok(pydict! { "ok" => true, "alias" => alias.to_string() })
    }

    /// P6 Task 10：RPC thread 預建、尚未被 core `ConsoleAdopt`／`ConsoleDiscard` 結算的 PTY 數（全部 session）。
    pub fn pending_pty_count(&self) -> usize {
        lock(&self.shared.inner)
            .sessions
            .values()
            .map(|e| lock(&e.io.pending_pty).len())
            .sum()
    }

    /// `attach_console`（`session_manager.py:6740-6773`）：PTY 後端先在 RPC thread 建 PTY（`create_pty`），
    /// 以 token 暫存後送 `ConsoleAttach{pty: Some(PtyInfo)}`；core 回 `ConsoleAdopt` 時交給 hub、`ConsoleDiscard`
    /// 時丟棄。timeout 與 hub handoff 在同一個 per-token mutex 下競爭；handoff 勝出時回傳已備妥的成功結果。
    pub fn console_attach(
        &self,
        selector: &str,
        label: Option<String>,
        timeout: Duration,
    ) -> Result<PyDict, PyErr> {
        self.pump();
        let found = {
            let inner = lock(&self.shared.inner);
            inner
                .resolve(selector)
                .map(|e| (e.sid.clone(), e.io.clone()))
        };
        let Some((sid, io)) = found else {
            return Ok(console_not_ready(selector));
        };
        let mut token = None;
        let mut pending_pty = None;
        let pty = if self.shared.console.kind() == sw_pal::ConsoleKind::Pty {
            let pair = self
                .shared
                .console
                .create_pty()
                .map_err(|e| PyErr::value_error(e.py_message.clone()))?;
            let t = io.next_pty_token.fetch_add(1, Ordering::Relaxed) + 1;
            let info = crate::session_core::PtyInfo {
                token: t,
                slave_path: pair.slave_path.clone(),
                client_id: SessionCore::new_console_client_id(&fill_random),
            };
            let pending = Arc::new(PendingPty::new(pair));
            lock(&io.pending_pty).insert(t, Arc::clone(&pending));
            pending_pty = Some(pending);
            token = Some(t);
            Some(info)
        } else {
            None
        };
        self.shared.send_console_scan(&sid);
        let mut result =
            self.shared
                .request(&sid, SessionRequest::ConsoleAttach { label, pty }, timeout);
        #[cfg(feature = "test-fakes")]
        if result.is_err() {
            let hook = {
                let mut slot = lock(&self.shared.console_attach_timeout_before_cleanup_hook);
                match slot.as_ref() {
                    Some((target, _)) if target == &sid => {
                        slot.take().map(|(_, hook)| hook)
                    }
                    _ => None,
                }
            };
            if let Some(hook) = hook {
                hook();
            }
        }
        if let Some(t) = token {
            if result.is_err() {
                if let Some(response) = pending_pty
                    .as_ref()
                    .and_then(|pending| pending.timeout_or_cancel())
                {
                    result = Ok(response);
                }
            }
            lock(&io.pending_pty).remove(&t);
        }
        let response = result?;
        // session 可用，但 console 沒有人讀寫：PTY 沒有交給 ConsoleHub，或 TCP 沒有 ConsoleHub 可監聽。不得回成功；
        // ConsoleHub 於下次 console-attach（PTY）或下次開埠（TCP）重建，呼叫端可以重試。
        let unusable = match &pending_pty {
            Some(pending) => matches!(lock(&pending.state).outcome, PendingPtyOutcome::Failed),
            None => lock(&io.hub).as_ref().is_none_or(|hub| hub.has_ended()),
        };
        if unusable && response.get("ok") == Some(&PyValue::Bool(true)) {
            return Ok(console_not_ready(selector));
        }
        Ok(with_raw_selector(response, selector))
    }

    /// `detach_console`／`list_consoles`：查無 session 一律 `SESSION_NOT_READY{selector}`（Python `get_session` 為 None）。
    pub fn console_request(
        &self,
        selector: &str,
        req: SessionRequest,
        timeout: Duration,
    ) -> Result<PyDict, PyErr> {
        self.pump();
        let Some(sid) = self.resolve(selector) else {
            return Ok(console_not_ready(selector));
        };
        self.shared.send_console_scan(&sid);
        let is_list = matches!(req, SessionRequest::ConsoleList);
        let mut response = self.shared.request(&sid, req, timeout)?;
        if is_list {
            let io = lock(&self.shared.inner).sessions.get(&sid).map(|e| e.io.clone());
            if let Some(io) = io {
                self.shared.annotate_serial_console(&io, &mut response);
            }
        }
        Ok(with_raw_selector(response, selector))
    }

    /// interactive_send／status／close 只帶 interactive_id，以 manager 的索引路由；查無 → `INTERACTIVE_NOT_FOUND`。
    pub fn route_interactive(
        &self,
        interactive_id: &str,
        req: SessionRequest,
        timeout: Duration,
    ) -> Result<PyDict, PyErr> {
        self.pump();
        let not_found = || {
            pydict! {
                "ok" => false,
                "error_code" => "INTERACTIVE_NOT_FOUND",
                "interactive_id" => interactive_id.to_string()
            }
        };
        let Some(sid) = lock(&self.shared.inner)
            .interactive
            .get(interactive_id)
            .cloned()
        else {
            return Ok(not_found());
        };
        let is_close = matches!(req, SessionRequest::InteractiveClose { .. });
        // 07 D-09：Python `_refresh_interactive_locked`／close 的 `console_has_external_peer` 皆即時掃描。
        self.shared.send_console_scan(&sid);
        let result = self.shared.request(&sid, req, timeout)?;
        if str_of(&result, "error_code").as_deref() == Some("INTERACTIVE_NOT_FOUND") {
            lock(&self.shared.inner).interactive.remove(interactive_id);
            return Ok(not_found());
        }
        if is_close && is_ok(&result) {
            lock(&self.shared.inner).interactive.remove(interactive_id);
        }
        Ok(result)
    }

    /// `new()` 時建立並 `wal.set_health_sink` 一次；每個 session fence 建立時 register。
    pub fn wal_health_fanout(&self) -> Arc<WalHealthFanout> {
        self.shared.fanout.clone()
    }

    /// DeviceWatcher Tick：Slice 2.1 無 readiness 自動重探（Phase 08），只依序處理已排入的事件。
    pub fn on_tick(&self) {
        self.pump();
    }

    /// 只供測試（test-fakes）：讀取 capture 是否仍 active，不經 result-tail 查詢。
    #[cfg(feature = "test-fakes")]
    pub fn background_capture_active_for_test(&self, cmd_id: &str) -> Option<bool> {
        self.shared.bg_index.active_for_test(cmd_id)
    }

    /// 只供測試（test-fakes）：暫停下一次 reader read，等待目前 RX watermark 已完成 actor dispatch。
    #[cfg(feature = "test-fakes")]
    pub fn wait_for_rx_dispatch_for_test(&self, selector: &str, timeout: Duration) -> bool {
        let Some(sid) = self.resolve(selector) else {
            return false;
        };
        let (rx, probe) = {
            let inner = lock(&self.shared.inner);
            let Some(entry) = inner.sessions.get(&sid) else {
                return false;
            };
            (entry.rx.clone(), entry.actor.probe.clone())
        };
        let deadline = Instant::now() + timeout;
        loop {
            if Instant::now() >= deadline {
                return false;
            }
            let settled = rx.with_reader_quiescent_for_test(
                deadline.saturating_duration_since(Instant::now()), |watermark| {
                if watermark.1 == 0 {
                    return true;
                }
                while Instant::now() < deadline {
                    if probe
                        .last_rx_dispatched()
                        .is_some_and(|dispatched| dispatched >= watermark)
                    {
                        return true;
                    }
                    std::thread::yield_now();
                }
                false
            });
            match settled {
                Some(result) => return result,
                None => std::thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    /// 以注入的 `Clock` 產生 ISO 時間字串（service 層 `command.cancel` 的 `done_at`；Python `now_iso()`）。
    pub fn now_iso(&self) -> String {
        self.shared.now_iso()
    }

    /// `(sessions, devices)`。
    pub fn counts(&self) -> (usize, usize) {
        let inner = lock(&self.shared.inner);
        (inner.sessions.len(), inner.devices.len())
    }

    pub fn attached_real_paths(&self) -> Vec<String> {
        self.list_sessions()
            .iter()
            .filter_map(|s| str_of(s, "attached_real_path"))
            .collect()
    }

    /// `mcu.status` 用（02 §7.2；service `_flash_candidates`）。
    pub fn flash_candidates(&self) -> Vec<PyDict> {
        let devices: HashMap<String, String> = lock(&self.shared.inner)
            .devices
            .iter()
            .map(|(k, d)| (k.clone(), d.real_path.clone()))
            .collect();
        self.list_sessions()
            .into_iter()
            .filter(|s| s.get("stale") != Some(&PyValue::Bool(true)))
            .filter(|s| s.get("command_capable") != Some(&PyValue::Bool(true)))
            .filter(|s| matches!(str_of(s, "state").as_deref(), Some("READY" | "ATTACHED")))
            .map(|s| {
                let by_id = s.get("device_by_id").cloned().unwrap_or(PyValue::Null);
                let real = by_id
                    .as_str()
                    .and_then(|b| devices.get(b).cloned())
                    .map(PyValue::from)
                    .unwrap_or(PyValue::Null);
                pydict! {
                    "com" => s.get("com").cloned().unwrap_or(PyValue::Null),
                    "by_id" => by_id,
                    "real_path" => real,
                    "command_capable" => false
                }
            })
            .collect()
    }

    /// P8 Task 8：**原子**收集 flash 偵測候選並標記 flash-critical（Python `collect_flash_candidates_and_mark`，
    /// `session_manager.py:3265`；#83 RACE-2 final）。候選＝非 command_capable、state ∈ {READY, ATTACHED}、無前景操作。
    ///
    /// session 狀態由各自的 actor 持有，manager 無法與 Python 一樣在一把鎖內同時讀快照與標記；改為**先標記、後取
    /// 快照**：每個非 command_capable 的 session 先在 `Inner` 鎖內標 flash-critical（同步寫入該 session 的 Fence），
    /// 之後到達的 clear／release／bind／recover 一律 `FLASHING_BUSY`；再向 actor 取快照，不符候選條件者撤回本次新增
    /// 的標記（既有標記屬其他偵測者，不動）。actor 的 `FlashSyncProbeStart` 仍會重驗全部條件（最終授權）。
    pub fn collect_flash_candidates_and_mark(&self) -> Vec<FlashCandidate> {
        self.pump();
        let entries: Vec<(String, String)> = lock(&self.shared.inner)
            .sessions
            .values()
            .filter(|e| !e.profile.template.command_capable())
            .map(|e| (e.sid.clone(), e.profile.com.clone()))
            .collect();
        let mut out = Vec::new();
        for (sid, com) in entries {
            let newly = self.mark_flash_critical(&com);
            let candidate = self.shared.session_public(&sid).filter(|s| {
                s.get("command_capable") != Some(&PyValue::Bool(true))
                    && matches!(str_of(s, "state").as_deref(), Some("READY" | "ATTACHED"))
                    && s.get("foreground_busy") != Some(&PyValue::Bool(true))
                    && s.get("drain_stalled") != Some(&PyValue::Bool(true))
                    // S2-PAR-wp510r R6（G-6）：by_id 在未確認關閉集合者不列為候選（Python 略過 `_draining_by_ids`，
                    // `origin/main:sw_core/session_manager.py:3282-3288`）；退休 bridge 排空中由 actor 的
                    // `FlashSyncProbeStart` 授權判定拒絕。
                    && !str_of(s, "device_by_id")
                        .is_some_and(|by_id| !by_id.is_empty() && self.shared.unconfirmed_closes.contains(&by_id))
            });
            match candidate {
                Some(public) => {
                    let by_id = str_of(&public, "device_by_id").filter(|b| !b.is_empty());
                    let real_path = by_id.as_ref().and_then(|b| {
                        lock(&self.shared.inner)
                            .devices
                            .get(b)
                            .map(|d| d.real_path.clone())
                    });
                    out.push(FlashCandidate {
                        com,
                        by_id,
                        real_path,
                        command_capable: false,
                    });
                }
                None if newly => self.unmark_flash_critical(&com),
                None => {}
            }
        }
        out
    }

    /// 標記 COM 為 flash-critical（Python `mark_flash_critical`）；回 true 表示本次新增。
    fn mark_flash_critical(&self, com: &str) -> bool {
        let mut inner = lock(&self.shared.inner);
        let newly = inner.flash_critical.insert(com.to_string());
        for e in inner.sessions.values().filter(|e| e.profile.com == com) {
            e.fence.with(|f| f.flash_critical = true);
        }
        newly
    }

    /// P8 Task 8：解除 COM 的 flash-critical 標記（Python `unmark_flash_critical`）。
    pub fn unmark_flash_critical(&self, com: &str) {
        let mut inner = lock(&self.shared.inner);
        inner.flash_critical.remove(com);
        for e in inner.sessions.values().filter(|e| e.profile.com == com) {
            e.fence.with(|f| f.flash_critical = false);
        }
    }

    /// P8 Task 8：COM 是否在 flash-critical 臨界區（probe 窗口）。
    pub fn flash_critical(&self, com: &str) -> bool {
        lock(&self.shared.inner).flash_critical.contains(com)
    }

    /// P8 Task 9：COM 目前 bridge（Fence 的 `active_epoch`＝actor 的 `conn_epoch`）的 TxWriter；無 active epoch 或該
    /// epoch 的 worker 已收尾 → `None`。FlashCoordinator 以此送 `FlashProbe`／`Flash` TX（permit 仍由 Fence 驗 epoch）。
    pub fn tx_for(&self, com: &str) -> Option<TxWriterHandle> {
        let (epoch, workers) = self.active_workers(com)?;
        let w = lock(&workers);
        w.get(&epoch).map(|worker| worker.tx().clone())
    }

    /// P8 Task 9：COM 目前 bridge 的序列線控制（`/dev/ttyMCU` baud 鏡射）；取值規則同 [`SessionManager::tx_for`]。
    pub fn line_control_for(
        &self,
        com: &str,
    ) -> Option<Arc<dyn sw_pal::traits::SerialLineControl>> {
        let (epoch, workers) = self.active_workers(com)?;
        let w = lock(&workers);
        w.get(&epoch).map(IoWorker::line_control)
    }

    /// P8 Task 9：把 control 事件送進 COM 的 actor（flash 事件）；查無 session 或送出失敗（含 control lane 滿到
    /// `FLASH_CONTROL_SEND_WAIT` 仍送不進）回 false。不檢查 epoch：結束事件（Released／HolderGone）在 bridge 失效後仍須
    /// 送達以清 flash 狀態，epoch／probe_id 由 actor 驗證。
    pub fn send_control(&self, com: &str, ev: ControlEvent) -> bool {
        let actor = lock(&self.shared.inner)
            .sessions
            .values()
            .find(|e| e.profile.com == com)
            .map(|e| e.actor.clone());
        match actor {
            Some(actor) => actor
                .control
                .send_timeout(ev, FLASH_CONTROL_SEND_WAIT)
                .is_ok(),
            None => false,
        }
    }

    /// COM 的 Fence `active_epoch`（＝actor 的 `conn_epoch`）與 worker 表；無 active epoch 回 `None`。
    fn active_workers(&self, com: &str) -> Option<(u64, Arc<Mutex<HashMap<u64, IoWorker>>>)> {
        let inner = lock(&self.shared.inner);
        let e = inner.sessions.values().find(|e| e.profile.com == com)?;
        let epoch = e.fence.with(|f| f.active_epoch)?;
        Some((epoch, e.workers.clone()))
    }

    /// P8 Task 9：經 manager 的 WARNING 出口寫一行（FlashCoordinator／FlashEndpoint 用）。
    pub fn warn(&self, msg: String) {
        self.shared.warn(msg);
    }

    /// 只供測試：COM 的 Fence（斷言 `flash_mode`、注入 freeze）。
    #[cfg(feature = "test-fakes")]
    pub fn fence_for_test(&self, com: &str) -> Option<Arc<Fence>> {
        lock(&self.shared.inner)
            .sessions
            .values()
            .find(|e| e.profile.com == com)
            .map(|e| e.fence.clone())
    }

    /// session_id 對應的 COM 是否 flash-critical。
    fn flash_critical_sid(&self, sid: &str) -> bool {
        let inner = lock(&self.shared.inner);
        inner
            .sessions
            .get(sid)
            .is_some_and(|e| inner.flash_critical.contains(&e.profile.com))
    }

    /// DeviceWatcher → manager 的事件送端（Delta 轉 `update_devices`、Tick 轉 `on_tick`）。
    /// J11：只有真正有名稱等待／重判、同板 override 重試或 WAL 延後輪替時才保留期限。
    pub fn watcher_maintenance(self: &Arc<Self>) -> sw_pal::device_watcher::Maintenance {
        let changed = self.shared.watcher_changed.1.clone();
        let requests = self.maintenance_query.clone();
        let clock = self.shared.clock.clone();
        let clock_changed = clock.subscribe_changes();
        let maintenance_changed = changed.clone();
        (changed, Box::new(move |stop, until| {
            let no_changes = crossbeam_channel::never();
            let clock_events = if until.is_some() { &clock_changed } else { &no_changes };
            let maintenance_events = if until.is_some() { &maintenance_changed } else { &no_changes };
            let (reply, response) = crossbeam_channel::bounded(1);
            // 只送出查詢；manager 在原有 pump 工作之後回覆。停止不等待 pump_lock 或滿載 actor。
            let mut reply = reply;
            loop {
                if !stop.is_empty() || until.is_some_and(|at| std::time::Instant::now() >= at) { return None; }
                match requests.try_send(reply) {
                    Ok(()) => break,
                    Err(crossbeam_channel::TrySendError::Disconnected(_)) => return None,
                    Err(crossbeam_channel::TrySendError::Full(value)) => reply = value,
                }
                let mut select = crossbeam_channel::Select::new_biased();
                let stopped = select.recv(stop);
                let clock_woke = select.recv(clock_events);
                let maintenance_woke = select.recv(maintenance_events);
                select.send(&requests);
                let ready = match until {
                    Some(at) => select.ready_deadline(at).ok(),
                    None => Some(select.ready()),
                };
                if ready == Some(clock_woke) { let _ = clock_changed.try_recv(); return None; }
                if ready.is_none() || ready == Some(stopped) || ready == Some(maintenance_woke) { return None; }
            }
            loop {
                if !stop.is_empty() || until.is_some_and(|at| std::time::Instant::now() >= at) { return None; }
                match response.try_recv() {
                    Ok(deadline) => return deadline,
                    Err(crossbeam_channel::TryRecvError::Disconnected) => return None,
                    Err(crossbeam_channel::TryRecvError::Empty) => {},
                }
                let mut select = crossbeam_channel::Select::new_biased();
                let stopped = select.recv(stop);
                let clock_woke = select.recv(clock_events);
                let maintenance_woke = select.recv(maintenance_events);
                select.recv(&response);
                #[cfg(feature = "test-fakes")]
                clock.observe_idle_wait("watcher-maintenance-response", until.map(|at| at.saturating_duration_since(std::time::Instant::now())));
                // manager 回覆、停止、時鐘與維護通知共用同一個有界等待。
                // 維護通知留給 watcher 消費，讓它立即重查期限。
                let ready = match until {
                    Some(at) => select.ready_deadline(at).ok(),
                    None => Some(select.ready()),
                };
                if ready == Some(clock_woke) { let _ = clock_changed.try_recv(); return None; }
                if ready.is_none() || ready == Some(stopped) || ready == Some(maintenance_woke) { return None; }
            }
        }))
    }

    pub fn watcher_sender(&self) -> Sender<WatcherEvent> {
        self.watcher_tx.clone()
    }

    /// C5：直接測 manager note 的事件喚醒，不經同步 pump 代為處理。
    #[cfg(feature = "test-fakes")]
    pub fn note_sender_for_test(&self) -> Sender<ManagerNote> {
        self.shared.note_tx.clone()
    }


    /// 只供測試（test-fakes）：之後的偵測 PROBE 以凍結的 Fence 送出（驗證 PROBE TX 經 Fence：零 TX）。
    #[cfg(feature = "test-fakes")]
    pub fn freeze_probe_tx_for_test(&self, frozen: bool) {
        self.shared.probe_tx_frozen.store(frozen, Ordering::SeqCst);
    }

    /// 只供測試（test-fakes）：偵測 PROBE 的 Fence 建立後、提交前執行 `hook`（見 `probe_pre_submit_hook`）。
    #[cfg(feature = "test-fakes")]
    pub fn set_probe_pre_submit_hook_for_test(&self, hook: Box<dyn Fn() + Send + Sync>) {
        *lock(&self.shared.probe_pre_submit_hook) = Some(Arc::from(hook));
    }

    /// 只供測試（test-fakes）：設定「release 已在帳本紀錄寫入取消」的確認點（每次 release 的 `ClaimForStop` 執行後呼叫）。
    #[cfg(feature = "test-fakes")]
    pub fn set_placeholder_release_cancel_hook_for_test(&self, hook: Box<dyn Fn() + Send + Sync>) {
        *lock(&self.shared.placeholder_release_cancel_hook) = Some(Arc::from(hook));
    }

    /// 只供測試：指定 session 的回覆產生處探針；回呼不可阻塞 actor。
    #[cfg(feature = "test-fakes")]
    pub fn set_reply_observer_for_test(&self, sid: &str, hook: Box<dyn Fn(&PyDict) + Send + Sync>) {
        *lock(&self.shared.reply_observer) = Some((sid.to_string(), Arc::from(hook)));
    }

    /// 只供測試（test-fakes）：H-release-wait-created（設計 §0.4）。
    #[cfg(feature = "test-fakes")]
    pub fn set_release_wait_created_hook_for_test(
        &self,
        sid: &str,
        hook: Box<dyn FnOnce() + Send>,
    ) {
        *lock(&self.shared.release_wait_created_hook) = Some((sid.to_string(), hook));
    }

    /// 只供測試（test-fakes）：H-claim-pre-exec（設計 §0.4）。
    #[cfg(feature = "test-fakes")]
    pub fn set_claim_pre_exec_hook_for_test(&self, sid: &str, hook: Box<dyn FnOnce() + Send>) {
        *lock(&self.shared.claim_pre_exec_hook) = Some((sid.to_string(), hook));
    }

    /// 只供測試（test-fakes）：H-retire-pre-commit（設計 §0.4）。
    #[cfg(feature = "test-fakes")]
    pub fn set_placeholder_retire_pre_commit_hook_for_test(
        &self,
        sid: &str,
        hook: Box<dyn FnOnce() + Send>,
    ) {
        *lock(&self.shared.placeholder_retire_pre_commit_hook) = Some((sid.to_string(), hook));
    }

    /// 只供測試（test-fakes）：佔位退休落盤已有結果、還沒重新取 manager 鎖時暫停（綁定 by_id，一次性）。
    #[cfg(feature = "test-fakes")]
    pub fn set_placeholder_retire_post_persist_hook_for_test(
        &self,
        by_id: &str,
        hook: Box<dyn FnOnce() + Send>,
    ) {
        *lock(&self.shared.placeholder_retire_post_persist_hook) = Some((by_id.to_string(), hook));
    }

    /// 只供測試（test-fakes）：佔位 W1 預先準備、尚未放行或丟棄的交接 worker 數（WP5-2）。
    #[cfg(feature = "test-fakes")]
    pub fn prepared_len_for_test(&self) -> usize {
        lock(&self.shared.inner).prepared.len()
    }

    /// 只供測試（test-fakes）：設定 `open_bridge` 取 session 預開 handle 前的一次性暫停點。
    #[cfg(feature = "test-fakes")]
    pub fn set_open_bridge_pre_take_hook_for_test(&self, hook: Box<dyn FnOnce() + Send>) {
        *lock(&self.shared.open_bridge_pre_take_hook) = Some(hook);
    }

    /// 只供測試（test-fakes）：設定 `open_bridge` 已取走 session 預開 handle、開埠返回前的一次性暫停點。
    #[cfg(feature = "test-fakes")]
    pub fn set_open_bridge_post_take_hook_for_test(&self, hook: Box<dyn FnOnce() + Send>) {
        *lock(&self.shared.open_bridge_post_take_hook) = Some(hook);
    }

    /// 只供測試（test-fakes）：查詢 by_id 的保管帳本紀錄快照。
    #[cfg(feature = "test-fakes")]
    pub fn custody_for_test(&self, by_id: &str) -> Option<crate::custody::CustodySnapshot> {
        lock(&self.shared.inner)
            .custody
            .get_custody(by_id)
            .map(|c| c.snapshot())
    }

    /// 只供測試（test-fakes）：查詢 token 的終態。
    #[cfg(feature = "test-fakes")]
    pub fn terminal_for_test(&self, token: u64) -> Option<crate::custody::Terminal> {
        lock(&self.shared.inner)
            .custody
            .terminals
            .get(&token)
            .cloned()
    }

    /// 只供測試（test-fakes）：查詢 sid 是否有尚未送達的 DeviceAttached 義務。
    #[cfg(feature = "test-fakes")]
    pub fn delivery_obligation_for_test(&self, sid: &str) -> bool {
        lock(&self.shared.inner)
            .deliverer
            .obligations
            .contains_key(sid)
    }

    /// 只供測試（test-fakes）：查詢送達者對 sid 的嘗試次數。
    #[cfg(feature = "test-fakes")]
    pub fn delivery_attempts_for_test(&self, sid: &str) -> usize {
        lock(&self.shared.inner).deliverer.attempts(sid)
    }

    /// 只供測試（test-fakes）：送達者對 sid 實際送達 DeviceAttached 的累計次數。
    #[cfg(feature = "test-fakes")]
    pub fn delivery_delivered_for_test(&self, sid: &str) -> usize {
        lock(&self.shared.inner).deliverer.delivered_count(sid)
    }

    /// 只供測試（test-fakes）：取得 deliverer 的 admission gate。
    #[cfg(feature = "test-fakes")]
    pub fn deliverer_gate_for_test(&self) -> Arc<crate::admission::AdmissionGate> {
        lock(&self.shared.inner).deliverer.gate.clone()
    }

    /// 只供測試（test-fakes）：取得 session actor 的 control sender。
    #[cfg(feature = "test-fakes")]
    pub fn actor_control_for_test(
        &self,
        sid: &str,
    ) -> Option<crate::mailbox::ControlSender> {
        let inner = lock(&self.shared.inner);
        inner.sessions.get(sid).map(|e| e.actor.control.clone())
    }

    /// 只供測試（test-fakes）：取得同一 actor 的現行 RX、data lane、dispatch probe 與 active epoch。
    #[cfg(feature = "test-fakes")]
    pub fn actor_snapshot_for_test(
        &self,
        sid: &str,
    ) -> Option<ActorSnapshotForTest> {
        let (io, actor, fence) = {
            let inner = lock(&self.shared.inner);
            let entry = inner.sessions.get(sid)?;
            (Arc::clone(&entry.io), Arc::clone(&entry.actor), Arc::clone(&entry.fence))
        };
        let rx = lock(&io.current_rx).clone();
        let epoch = fence.with(|state| state.active_epoch);
        Some((rx, actor.data.clone(), Arc::clone(&actor.probe), epoch))
    }

    /// 設定此 manager 之後建立的 bridge 所使用的測試靜置覆寫。
    #[cfg(feature = "test-fakes")]
    pub fn set_line_quiet_override_for_test(&self, value: Option<u64>) {
        *lock(&self.shared.line_quiet_override_ns) =
            value.map_or(LineQuietTestMode::Product, LineQuietTestMode::Fixed);
    }

    /// 只供測試：此 manager 之後建立的 bridge 各自以該 session 的 UART 設定套用公式 Q
    /// （0.5.2 起與產品值相同；既有測試台預設為 0，用本設定驗證 Q 機制）。
    #[cfg(feature = "test-fakes")]
    pub fn set_line_quiet_formula_for_test(&self) {
        *lock(&self.shared.line_quiet_override_ns) = LineQuietTestMode::Formula;
    }

    /// 只供測試：取得 release 真正使用的 safety lane，以確定性重現「請求未入列」。
    #[cfg(feature = "test-fakes")]
    pub fn actor_safety_for_test(
        &self,
        sid: &str,
    ) -> Option<crate::mailbox::ControlSender> {
        let inner = lock(&self.shared.inner);
        inner.sessions.get(sid).map(|e| e.actor.safety.clone())
    }

    /// 只供測試（test-fakes）：在帳本登記一筆以指定 session 為 owner 的 Held 紀錄。
    #[cfg(feature = "test-fakes")]
    pub fn custody_register_held_session_for_test(
        &self,
        sid: &str,
        by_id: &str,
        real_path: &str,
    ) -> u64 {
        let mut inner = lock(&self.shared.inner);
        let actor = inner
            .actor_id(sid)
            .unwrap_or_else(crate::custody::ActorId::allocate);
        let token = inner
            .custody
            .register(
                by_id,
                real_path,
                crate::custody::CustodyOwner::Session { actor },
                crate::custody::CustodyTaker::OpenJob { actor },
            )
            .expect("register ok");
        inner
            .custody
            .save_held_mock(token)
            .expect("save_held_mock ok");
        token
    }

    /// 只供測試：以實際記憶體 handle 重現 actor 尚未接手的 Held 窗口。
    #[cfg(feature = "test-fakes")]
    pub fn custody_register_held_parts_for_test(
        &self,
        by_id: &str,
        real_path: &str,
        parts: HandleParts,
    ) -> (crate::custody::ActorId, u64) {
        let actor = crate::custody::ActorId::allocate();
        let mut inner = lock(&self.shared.inner);
        let token = inner
            .custody
            .register(
                by_id,
                real_path,
                crate::custody::CustodyOwner::Session { actor },
                crate::custody::CustodyTaker::OpenJob { actor },
            )
            .expect("測試 Held 登記");
        inner.custody.custody.get_mut(by_id).unwrap().phase =
            crate::custody::CustodyPhase::Held { parts: Some(parts) };
        (actor, token)
    }

    /// 只供測試（test-fakes）：取得回收者命令通道。
    #[cfg(feature = "test-fakes")]
    pub fn reaper_cmd_sender_for_test(
        &self,
    ) -> crossbeam_channel::Sender<crate::custody::ReaperCmd> {
        self.shared.reaper_cmd_tx.clone()
    }

    /// 只供測試（test-fakes）：確認 shutdown Phase 1 後回收者仍活著，接收 actor drain 產生的工作。
    #[cfg(feature = "test-fakes")]
    pub fn reaper_finished_for_test(&self) -> Option<bool> {
        lock(&self.reaper)
            .as_ref()
            .map(crate::custody::ReaperThread::is_finished_for_test)
    }

    /// 只供測試（test-fakes）：讓下一筆回收者命令停在 callback 入口。
    #[cfg(feature = "test-fakes")]
    pub fn set_reaper_cmd_hook_for_test(&self, hook: Box<dyn FnOnce() + Send>) {
        *lock(&self.shared.reaper_cmd_hook) = Some(hook);
    }

    /// 只供測試（test-fakes）：查詢 manager 是否已進入停止序。
    #[cfg(feature = "test-fakes")]
    pub fn stopping_for_test(&self) -> bool {
        lock(&self.shared.inner).stopping
    }

    /// 只供測試（test-fakes）：以真實 IoWorker 登錄帳本為 Bridged。
    #[cfg(feature = "test-fakes")]
    pub fn custody_register_bridged_worker_for_test(
        &self,
        _sid: &str,
        by_id: &str,
        real_path: &str,
        epoch: u64,
        worker: crate::uart_bridge::IoWorker,
    ) -> u64 {
        let mut inner = lock(&self.shared.inner);
        let actor = crate::custody::ActorId::allocate();
        let token = inner
            .custody
            .register(
                by_id,
                real_path,
                crate::custody::CustodyOwner::Session { actor },
                crate::custody::CustodyTaker::OpenJob { actor },
            )
            .expect("register ok");
        inner
            .custody
            .adopt_bridged(token, epoch, worker)
            .expect("adopt_bridged ok");
        token
    }

    /// 只供測試（test-fakes）：從 Bridged 帳本取出真實 IoWorker，以重現 actor 接手前的窗口。
    #[cfg(feature = "test-fakes")]
    pub fn custody_take_bridged_worker_for_test(
        &self,
        by_id: &str,
    ) -> Option<(
        crate::custody::ActorId,
        u64,
        u64,
        crate::uart_bridge::IoWorker,
    )> {
        let mut inner = lock(&self.shared.inner);
        let (actor, token, epoch) = {
            let rec = inner.custody.get_custody(by_id)?;
            let crate::custody::CustodyOwner::Session { actor } = &rec.owner else {
                return None;
            };
            let crate::custody::CustodyPhase::Bridged { epoch, .. } = &rec.phase else {
                return None;
            };
            (*actor, rec.token, *epoch)
        };
        let worker = inner.custody.claim_bridged_worker(token, epoch).ok()?;
        Some((actor, token, epoch, worker))
    }

    /// 只供測試（test-fakes）：取得 manager 登錄之 session 的穩定 ActorId。
    #[cfg(feature = "test-fakes")]
    pub fn actor_id_for_test(&self, sid: &str) -> Option<crate::custody::ActorId> {
        lock(&self.shared.inner).actor_id(sid)
    }

    /// 只供測試（test-fakes）：由帳本 owner 查詢 ActorId。
    #[cfg(feature = "test-fakes")]
    pub fn custody_actor_for_test(&self, by_id: &str) -> Option<crate::custody::ActorId> {
        let inner = lock(&self.shared.inner);
        match &inner.custody.get_custody(by_id)?.owner {
            crate::custody::CustodyOwner::Session { actor } => Some(*actor),
            _ => None,
        }
    }

    /// 只供測試（test-fakes）：由穩定 ActorId 查詢目前 manager sid。
    #[cfg(feature = "test-fakes")]
    pub fn sid_for_actor_for_test(&self, actor: crate::custody::ActorId) -> Option<String> {
        lock(&self.shared.inner)
            .sessions
            .iter()
            .find_map(|(sid, entry)| (entry.actor_id == actor).then(|| sid.clone()))
    }

    /// 只供測試（test-fakes）：查詢 session 已退休的 epoch 集合。
    #[cfg(feature = "test-fakes")]
    pub fn retired_drains_for_test(&self, sid: &str) -> Vec<u64> {
        // 查詢前先解鎖；排在查詢前面的生命週期事件也可能需要讀帳本。
        let actor = lock(&self.shared.inner)
            .sessions
            .get(sid)
            .map(|entry| entry.actor.clone());
        if let Some(actor) = actor {
            if let Ok(res) = actor.request(
                crate::session_core::SessionRequest::RetiredDrainsForTest,
                Duration::from_millis(500),
            ) {
                if let Some(PyValue::List(items)) = res.get("epochs") {
                    return items
                        .iter()
                        .filter_map(|v| match v {
                            PyValue::Int(PyInt::Small(n)) => Some(*n as u64),
                            _ => None,
                        })
                        .collect();
                }
            }
        }
        Vec::new()
    }

    /// 只供測試（test-fakes）：session actor 目前等待關閉終態的帳本 token（`ClaimForStop` 回報 Closing／Cancelled 後、
    /// `CustodyTerminal` 之前；不持 manager 鎖查詢）。
    #[cfg(feature = "test-fakes")]
    pub fn custody_awaits_for_test(&self, sid: &str) -> Vec<u64> {
        let Some(actor) = self.shared.actor_of(sid) else {
            return Vec::new();
        };
        match actor.request(
            SessionRequest::RetiredDrainsForTest,
            Duration::from_millis(500),
        ) {
            Ok(res) => match res.get("custody") {
                Some(PyValue::List(items)) => items
                    .iter()
                    .filter_map(|v| match v {
                        PyValue::Int(PyInt::Small(n)) => Some(*n as u64),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            },
            Err(_) => Vec::new(),
        }
    }

    /// 只供測試（test-fakes）：attach 已進入安全網、只等帳本終態的回覆 token；不持 manager 鎖等待 actor。
    #[cfg(feature = "test-fakes")]
    pub fn custody_attach_observers_for_test(&self, sid: &str) -> Vec<u64> {
        let Some(actor) = self.shared.actor_of(sid) else {
            return Vec::new();
        };
        match actor.request(
            SessionRequest::RetiredDrainsForTest,
            Duration::from_millis(500),
        ) {
            Ok(res) => match res.get("observers") {
                Some(PyValue::List(items)) => items
                    .iter()
                    .filter_map(|v| match v {
                        PyValue::Int(PyInt::Small(n)) => Some(*n as u64),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            },
            Err(_) => Vec::new(),
        }
    }

    /// 只供測試（test-fakes）：帳本紀錄的關閉者確認關閉並結算後、通知 actor 前暫停（綁定 by_id，一次性）。
    #[cfg(feature = "test-fakes")]
    pub fn set_custody_close_pre_notify_hook_for_test(
        &self,
        by_id: &str,
        hook: Box<dyn FnOnce() + Send>,
    ) {
        *lock(&self.shared.custody_close_pre_notify_hook) = Some((by_id.to_string(), hook));
    }

    /// 只供測試：確認關閉者的真實 try_send 因 Full 遺失終態通知。
    #[cfg(feature = "test-fakes")]
    pub fn custody_terminal_dropped_for_test(&self, token: u64) -> bool {
        lock(&self.shared.custody_terminal_dropped).contains(&token)
    }

    /// 只供測試：在帳本持有 IoWorker 後、送出 BridgeOpened 前暫停指定 session。
    #[cfg(feature = "test-fakes")]
    pub fn set_open_job_post_commit_hook_for_test(
        &self,
        sid: &str,
        hook: Box<dyn FnOnce() + Send>,
    ) {
        *lock(&self.shared.open_job_post_commit_hook) = Some((sid.to_string(), hook));
    }

    /// 只供測試：token 換成 epoch 時，在兩者之間暫停 actor（鎖外執行）。
    #[cfg(feature = "test-fakes")]
    pub fn set_retired_drain_replace_hook_for_test(
        &self,
        sid: &str,
        hook: Box<dyn FnOnce() + Send>,
    ) {
        *lock(&self.shared.retired_drain_replace_hook) = Some((sid.to_string(), hook));
    }

    /// 只供測試：shutdown 取得 GetState 後、讀取退休排空鏡像前暫停（鎖外執行）。
    #[cfg(feature = "test-fakes")]
    pub fn set_shutdown_pre_retired_check_hook_for_test(
        &self,
        sid: &str,
        hook: Box<dyn FnOnce() + Send>,
    ) {
        *lock(&self.shared.shutdown_pre_retired_check_hook) = Some((sid.to_string(), hook));
    }

    /// 只供測試（test-fakes）：W6 worker 的 `BeginExternalAttach` 被接受後、登記帳本紀錄前暫停（綁定 by_id，一次性）。
    #[cfg(feature = "test-fakes")]
    pub fn set_external_attach_pre_register_hook_for_test(
        &self,
        by_id: &str,
        hook: Box<dyn FnOnce() + Send>,
    ) {
        *lock(&self.shared.external_attach_pre_register_hook) = Some((by_id.to_string(), hook));
    }

    /// 只供測試（test-fakes）：沒有在途的背景工作（開埠／持久化工作者、attach worker 執行緒，見 `Shared::background_jobs`）。
    #[cfg(feature = "test-fakes")]
    pub fn background_idle_for_test(&self) -> bool {
        self.shared.background_jobs.load(Ordering::SeqCst) == 0
    }

    /// 只供測試（test-fakes）：by_id 在途 attach 作業的 token（未消費的預開作業與其保管紀錄同 token）。
    #[cfg(feature = "test-fakes")]
    pub fn inflight_attach_token_for_test(&self, by_id: &str) -> Option<u64> {
        lock(&self.shared.inner)
            .inflight
            .get(by_id)
            .map(|op| op.token)
    }

    /// 只供測試（test-fakes）：目前的背景工作數（含已建立、尚未放行的 attach worker）。
    #[cfg(feature = "test-fakes")]
    pub fn background_jobs_for_test(&self) -> usize {
        self.shared.background_jobs.load(Ordering::SeqCst) as usize
    }

    /// 只供測試（test-fakes）：rematerialize 的 SetProfile 已完成、manager 改名之前暫停指定 actor。
    #[cfg(feature = "test-fakes")]
    pub fn set_rematerialize_after_set_profile_hook_for_test(
        &self,
        sid: &str,
        hook: Box<dyn FnOnce() + Send>,
    ) {
        *lock(&self.shared.rematerialize_after_set_profile_hook) = Some((sid.to_string(), hook));
    }

    /// 只供測試（test-fakes）：設定 `by_id` 下一次 attach worker 作業收尾（`finish_worker_op`，原 `finish_attach_op`）
    /// 取得 manager 鎖之前的一次性暫停點。
    #[cfg(feature = "test-fakes")]
    pub fn set_finish_attach_op_pre_lock_hook_for_test(
        &self,
        by_id: &str,
        hook: Box<dyn FnOnce() + Send>,
    ) {
        *lock(&self.shared.finish_attach_op_pre_lock_hook) = Some((by_id.to_string(), hook));
    }

    /// 暫停 RPC 送 actor 前或成功後等待關閉前，供並行改綁交握。
    #[cfg(feature = "test-fakes")]
    pub fn set_bind_console_hooks_for_test(&self, before: Option<Box<dyn FnOnce() + Send>>, waiting: Option<Box<dyn FnOnce() + Send>>) {
        *lock(&self.shared.bind_pre_request_hook) = before;
        *lock(&self.shared.bind_console_wait_hook) = waiting;
    }

    /// 只供測試（test-fakes）：設定 `session.bind` 送出 `DeviceOnline` 之前的一次性暫停點（見 `bind_pre_device_online_hook`）。
    #[cfg(feature = "test-fakes")]
    pub fn set_bind_pre_device_online_hook_for_test(&self, hook: Box<dyn FnOnce() + Send>) {
        *lock(&self.shared.bind_pre_device_online_hook) = Some(hook);
    }

    /// 只供測試：設定 DeviceOnline 逾時後、登記義務前的一次性暫停點。
    #[cfg(feature = "test-fakes")]
    pub fn set_bind_delivery_pre_register_hook_for_test(&self, hook: Box<dyn FnOnce() + Send>) {
        *lock(&self.shared.bind_delivery_pre_register_hook) = Some(hook);
    }

    /// 只供測試（test-fakes）：下一次建立 attach worker 執行緒時模擬 `Builder::spawn()` 回錯。
    #[cfg(feature = "test-fakes")]
    pub fn fail_next_attach_spawn_for_test(&self) {
        self.shared
            .fail_next_attach_spawn
            .store(true, Ordering::SeqCst);
    }

    /// 只供測試（test-fakes）：設定 `alias.set` 持久化前暫停點（見 `alias_pre_commit_hook`）。
    #[cfg(feature = "test-fakes")]
    pub fn set_alias_pre_commit_hook_for_test(&self, hook: Box<dyn Fn() + Send + Sync>) {
        *lock(&self.shared.alias_pre_commit_hook) = Some(hook);
    }

    /// 只供測試（test-fakes）：設定 `alias.set` 持久化後、操作鎖釋放但返回前的一次性暫停點。
    #[cfg(feature = "test-fakes")]
    pub fn set_alias_post_commit_hook_for_test(&self, hook: Box<dyn FnOnce() + Send>) {
        *lock(&self.shared.alias_post_commit_hook) = Some(hook);
    }

    /// 只供測試（test-fakes）：設定 `alias.set` 鎖內判定 owner 衝突後的一次性暫停點。
    #[cfg(feature = "test-fakes")]
    pub fn set_alias_locked_conflict_hook_for_test(&self, hook: Box<dyn FnOnce() + Send>) {
        *lock(&self.shared.alias_locked_conflict_hook) = Some(hook);
    }

    /// 只供測試（test-fakes）：設定 `alias.unassign` actor 更新後、manager 重驗前的一次性交錯點。
    #[cfg(feature = "test-fakes")]
    pub fn set_alias_unassign_pre_commit_hook_for_test(&self, hook: Box<dyn FnOnce() + Send>) {
        *lock(&self.shared.alias_unassign_pre_commit_hook) = Some(hook);
    }

    /// 只供測試（test-fakes）：受控改動另一 session 的 live alias，建立 alias.unassign 交錯衝突。
    #[cfg(feature = "test-fakes")]
    pub fn set_live_alias_for_test(&self, sid: &str, alias: &str) {
        let actor = lock(&self.shared.inner)
            .sessions
            .get(sid)
            .unwrap_or_else(|| panic!("測試 session 不存在：{sid}"))
            .actor
            .clone();
        let applied = actor
            .request(
                SessionRequest::SetAlias {
                    alias: alias.to_string(),
                },
                QUERY_TIMEOUT,
            )
            .expect("測試 actor 更新 alias");
        assert!(is_ok(&applied), "測試 actor 拒絕 alias 更新：{applied:?}");
        let mut inner = lock(&self.shared.inner);
        let entry = inner
            .sessions
            .get_mut(sid)
            .expect("測試 session 更新期間不應消失");
        entry.profile.alias = alias.to_string();
        *lock(&entry.io.profile) = entry.profile.clone();
    }

    /// 只供測試（test-fakes）：計畫 C1（Q6）——取出並清空 RPC 路徑送出的 `ConsoleScan`（sid, taken_at）紀錄。
    #[cfg(feature = "test-fakes")]
    pub fn take_rpc_console_scans_for_test(&self) -> Vec<(String, crate::Mono)> {
        std::mem::take(&mut *lock(&self.shared.rpc_console_scans))
    }

    /// 只供測試（test-fakes）：設定 alias.set 進入操作鎖前的受控交錯點。
    #[cfg(feature = "test-fakes")]
    pub fn set_alias_pre_lock_hook_for_test(&self, hook: Box<dyn Fn() + Send + Sync>) {
        *lock(&self.shared.alias_pre_lock_hook) = Some(Arc::from(hook));
    }

    /// 0.5.3 D2：設定 background capture 的落地檔目錄（daemon 組裝點於 `new()` 之後、任何 attach 之前呼叫；只生效一次）。
    pub fn set_capture_spool(&self, spool: Arc<crate::spool::Spool>) {
        self.shared.bg_index.set_spool(spool);
    }

    /// 設定 state.json 持久化觀察者（P5-T19 #3／#4／#68；daemon 組裝點於 `new()` 之後、任何 attach 之前呼叫）。
    pub fn set_persist_observer(&self, observer: Arc<dyn PersistObserver>) {
        *lock(&self.shared.persist_observer) = Some(observer);
    }

    /// 只供測試（test-fakes）：讀取命令登錄表的副本，驗證 daemon 停機時的命令終態。
    #[cfg(feature = "test-fakes")]
    pub fn command_record_for_test(&self, cmd_id: &str) -> Option<PyDict> {
        self.shared.registry.get(cmd_id)
    }

    /// SC-11 stopping gate：冪等設定 `stopping=true`；之後任何自動或 RPC 路徑的 attach 都不開啟裝置。
    /// 建構子尾端啟動存檔重現的 Python 未捕捉例外末行（有值時 daemon 應印 traceback 並 exit 1）。
    pub fn startup_error(&self) -> Option<String> {
        lock(&self.shared.startup_error).clone()
    }

    pub fn begin_shutdown(&self) {
        let entries = {
            let mut inner = lock(&self.shared.inner);
            inner.stopping = true;
            if inner.shutdown_started {
                return;
            }
            inner.shutdown_started = true;
            inner
                .sessions
                .values()
                .map(|entry| (entry.sid.clone(), entry.actor.clone(), entry.fence.clone()))
                .collect::<Vec<_>>()
        };

        // 發布 PROBE 停機旗標後再收集 live fences；probe_send 也會在登記臨界區重讀此旗標，
        // 因此在這次快照前後建立的 probe 都會被凍結。
        self.shared.probe_tx_frozen.store(true, Ordering::SeqCst);
        let probes = {
            let mut probes = lock(&self.shared.handoff_probes);
            probes.frozen = true;
            probes.live.clone()
        };
        let mut pending = Vec::new();
        for (_, _, fence) in &entries {
            if fence.freeze_for_shutdown_settling() == crate::tx_writer::ShutdownFreeze::PendingLine {
                pending.push(fence.clone());
            }
        }
        for fence in &probes {
            if fence.freeze_for_shutdown_settling() == crate::tx_writer::ShutdownFreeze::PendingLine {
                pending.push(fence.clone());
            }
        }
        let settle_spent = wait_shutdown_line_settle(pending, SHUTDOWN_LINE_SETTLE_BUDGET);
        *lock(&self.shared.shutdown_line_settle_spent) = settle_spent;

        // safety lane 讓停機沖刷越過一般控制佇列；回條確認 queue 已清，且目前前景工作仍可正常收尾。
        let deadline = Instant::now() + QUERY_TIMEOUT;
        let mut waits = Vec::with_capacity(entries.len());
        for (_, actor, _) in entries {
            let (reply, rx) = crossbeam_channel::bounded(1);
            let remaining = deadline.saturating_duration_since(Instant::now());
            if actor
                .safety
                .send_timeout(ControlEvent::ShutdownGate { reply }, remaining)
                .is_ok()
            {
                waits.push(rx);
            }
        }
        for rx in waits {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let _ = rx.recv_timeout(remaining);
        }
    }

    /// issue 282：`begin_shutdown` 等待待凍結傳輸行的耗時，daemon 以此扣除 Phase 1～2 的 drain 預算。
    pub fn shutdown_line_settle_spent(&self) -> Duration {
        *lock(&self.shared.shutdown_line_settle_spent)
    }

    /// P8 Task 14：交接停止成立前凍結背景來源與既有 bridge 的新 TX（Python `SessionManager.freeze_for_handoff`）。
    ///
    /// 1. stopping gate：熱插、re-attach、bootstrap 不再開 UART、不建 worker（`stopping`）；交接凍結期間新建的
    ///    session fence 承接凍結（`handoff_frozen`）。
    /// 2. 所有 session fence 與在途 PROBE fence 設 `handoff_frozen`：之後任何來源（重探、login、human raw、console 行、
    ///    flash）的新 TX 一律被拒（零 TX）；已經 gate 提交的寫入段須在 `per_fence` 內收斂。
    ///
    /// 回傳未收斂的 COM（空＝凍結成立）。未收斂且本次為新凍結時，撤銷本次建立的凍結（fence 的 `handoff_frozen`、
    /// stopping gate 還原為 shutdown 是否已開始）；shutdown／drain 的 `frozen` 不動。已凍結者保持凍結（冪等）。
    /// reader 與埠保持開啟；實際排空仍由停止序的 drain 完成。
    pub fn freeze_for_handoff(&self, per_fence: Duration) -> Vec<String> {
        let (was_frozen, fences) = {
            let mut inner = lock(&self.shared.inner);
            let was = inner.handoff_frozen;
            inner.handoff_frozen = true;
            inner.stopping = true;
            let fences: Vec<(String, Arc<Fence>)> = inner
                .sessions
                .values()
                .map(|e| (e.profile.com.clone(), e.fence.clone()))
                .collect();
            (was, fences)
        };
        let probes: Vec<Arc<Fence>> = {
            let mut probes = lock(&self.shared.handoff_probes);
            probes.frozen = true;
            probes.live.clone()
        };
        let mut unconverged: Vec<String> = Vec::new();
        // 旗標已設者（撤銷時須清除）；`Locked` 者旗標未設，撤銷時不取其 fence 鎖（OS 提交仍持鎖，避免交接回覆被拖住）。
        let mut flagged: Vec<&Arc<Fence>> = Vec::new();
        let mut locked: Vec<&Arc<Fence>> = Vec::new();
        let targets = fences
            .iter()
            .map(|(com, fence)| (com.as_str(), fence))
            .chain(probes.iter().map(|fence| (PROBE_COM, fence)));
        for (com, fence) in targets {
            match fence.freeze_for_handoff(Instant::now() + per_fence) {
                HandoffFreeze::Converged => flagged.push(fence),
                HandoffFreeze::InFlight => {
                    flagged.push(fence);
                    unconverged.push(com.to_string());
                }
                HandoffFreeze::Locked => {
                    locked.push(fence);
                    unconverged.push(com.to_string());
                }
            }
        }
        if was_frozen {
            // 已凍結者保持凍結：先前交接已成立，持鎖中的提交結束後也必須帶上旗標（等待以 OS 提交本身為界）。
            for fence in locked {
                fence.with(|st| st.handoff_frozen = true);
            }
        } else if !unconverged.is_empty() {
            // 交接未成立：撤銷本次新建立的凍結（SC-11：忙碌不凍結、不停止）。
            {
                let mut inner = lock(&self.shared.inner);
                inner.handoff_frozen = false;
                inner.stopping = inner.shutdown_started;
            }
            lock(&self.shared.handoff_probes).frozen = false;
            for fence in flagged {
                fence.thaw_handoff();
            }
        }
        sw_proto::sort::stable_sort(&mut unconverged);
        unconverged.dedup();
        unconverged
    }

    /// P8 Task 14：selector（session_id／COM／alias）對應的 COM（admission ticket 的 COM 歸屬）。
    pub fn com_of(&self, selector: &str) -> Option<String> {
        lock(&self.shared.inner)
            .resolve(selector)
            .map(|e| e.profile.com.clone())
    }

    /// P8 Task 14：interactive_id 對應 session 的 COM（admission ticket 的 COM 歸屬；查無回 `None`）。
    pub fn interactive_com(&self, interactive_id: &str) -> Option<String> {
        let inner = lock(&self.shared.inner);
        let sid = inner.interactive.get(interactive_id)?;
        inner.sessions.get(sid).map(|e| e.profile.com.clone())
    }

    /// p279：供 daemon handoff 摘要辨識 TCP mirror；此內部標記不透出 RPC/state。
    pub fn interactive_is_tcp_mirror(&self, interactive_id: &str) -> bool {
        lock(&self.shared.inner).tcp_mirror_leases.contains(interactive_id)
    }

    /// 先隱含呼叫 `begin_shutdown`；回傳每個 drain 目標是否在 `budget` 內收斂。
    /// drain 集合＝有 bridge（或 attach／drain 進行中）的 session ∪ inflight attach worker（`attach:<by_id>`）。
    /// 等同 [`SessionManager::shutdown_phase1`] 後立即 [`SessionManager::shutdown_phase2`]（daemon 停止序在兩者之間
    /// join RPC handler，P8 Task 12）。
    pub fn shutdown(&self, budget: Duration) -> Vec<(String, bool)> {
        let drain = self.shutdown_phase1(Instant::now() + budget);
        self.shutdown_phase2(drain)
    }

    /// 停止序步驟 3（P8 Task 12，arch §6.1）：隱含 `begin_shutdown`、取消 inflight attach，對每個需 drain 的 session
    /// 送出 Shutdown（actor 內同步執行 Phase 1：fence 凍結、取消進行中的檔案傳輸、排隊命令 `FLUSHED_BY_SHUTDOWN`），
    /// 再以同一 control lane 的查詢作屏障，返回時 Phase 1 已在每個仍存活的 actor 執行過。等待回條屬 Phase 2。
    pub fn shutdown_phase1(&self, deadline: Instant) -> ShutdownDrain {
        self.begin_shutdown();
        self.request_background_stop();
        type ShutdownEntry = (String, Arc<ActorHandle>, Arc<Fence>, bool);
        type ShutdownTargets = (
            Vec<ShutdownEntry>,
            Vec<String>,
            Vec<(String, AttachOp, Option<Preopened>)>,
        );
        let (entries, inflight, unconsumed): ShutdownTargets = {
            let mut inner = lock(&self.shared.inner);
            for op in inner.inflight.values() {
                op.cancel();
            }
            let inflight_targets = inner.inflight.keys().cloned().collect();
            let to_claim: Vec<(String, u64, AttachOp)> = inner
                .inflight
                .iter()
                .filter(|(_, op)| op.parked.swap(false, Ordering::SeqCst))
                .map(|(by_id, op)| (by_id.clone(), op.token, op.clone()))
                .collect();
            let unconsumed_list = to_claim
                .into_iter()
                .map(|(by_id, token, op)| {
                    let pre = inner
                        .custody
                        .claim_for_release(&by_id, token)
                        .ok()
                        .flatten()
                        .map(|parts| {
                            let real_path = inner.device_path(&by_id).unwrap_or("").to_string();
                            Preopened::claimed(real_path, parts, token)
                        })
                        .or_else(|| op.take_preopened());
                    inner.inflight.remove(&by_id);
                    (by_id, op, pre)
                })
                .collect();
            (
                inner
                    .sessions
                    .values()
                    .map(|e| (e.sid.clone(), e.actor.clone(), e.fence.clone(), lock(&e.io.console_binding).is_some()))
                    .collect(),
                inflight_targets,
                unconsumed_list,
            )
        };
        // Python `shutdown_drain` 對未消費的 `_preopened_ports` 作業直接 `_finish_attach_op`（關閉 handle；關閉失敗保留作業、
        // 列為 stalled，`origin/main:sw_core/session_manager.py:1218-1227`、`:1231-1239`）。
        for (by_id, op, pre) in unconsumed {
            if let Some(pre) = pre.or_else(|| op.take_preopened()) {
                self.shared.spawn_release_claim_closer(by_id, pre);
            }
        }

        let mut waits: Vec<(String, Option<Receiver<Result<PyDict, PyErr>>>)> = Vec::new();
        let mut barriers: Vec<Arc<ActorHandle>> = Vec::new();
        let mut actor_exits: Vec<(String, Arc<ActorHandle>)> = Vec::new();
        for (sid, actor, fence, has_listener) in entries {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let state = actor
                .request(SessionRequest::GetState, remaining.min(QUERY_TIMEOUT))
                .ok()
                .and_then(|r| session_of(&r))
                .and_then(|s| str_of(&s, "state"));
            // S2-PAR-wp510r R3（DR-4 b）：DETACHED／RELEASED 但仍有退休 bridge 未確認關閉者照樣送 Shutdown 並等待其回條
            // （Python shutdown 收集仍在表內的作業並等待 `done`，`origin/main:sw_core/session_manager.py:1181-1185`、
            // `:1228-1239`）。
            #[cfg(feature = "test-fakes")]
            {
                let hook = {
                    let mut slot = lock(&self.shared.shutdown_pre_retired_check_hook);
                    match slot.as_ref() {
                        Some((target, _)) if *target == sid => slot.take().map(|(_, hook)| hook),
                        _ => None,
                    }
                };
                if let Some(hook) = hook {
                    hook();
                }
            }
            let retired_pending = fence.with(|f| f.retired_drains_pending);
            // SC-40 P6：已釋放 UART 的 session 仍可能持有 TCP listener，必須等待其 actor 收尾。
            if matches!(state.as_deref(), Some("DETACHED" | "RELEASED")) && !retired_pending && !has_listener {
                // 這些 actor 不加入 drain／exit 結果；只沖刷仍存活的 Phase 1 waiter。
                // 後續 GetState 走相同 control lane，作為此控制事件已處理的屏障。
                let sent = actor
                    .control
                    .send_timeout(ControlEvent::ShutdownFlushWaiters, remaining)
                    .is_ok();
                if sent {
                    barriers.push(actor.clone());
                }
                continue;
            }
            let (reply, rx) = crossbeam_channel::bounded(1);
            let sent = actor
                .control
                .send_timeout(ControlEvent::Shutdown { reply }, remaining)
                .is_ok();
            if sent {
                barriers.push(actor.clone());
                actor_exits.push((sid.clone(), actor.clone()));
            }
            waits.push((sid, sent.then_some(rx)));
        }
        // Phase 1 屏障：Shutdown 與查詢同走 control lane（FIFO），查詢有回應（或 actor 已結束）即表示 Phase 1 已執行。
        for actor in barriers {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let _ = actor.request(SessionRequest::GetState, remaining.min(QUERY_TIMEOUT));
        }
        ShutdownDrain {
            deadline,
            waits,
            inflight,
            actor_exits,
        }
    }

    /// 停止序步驟 5（P8 Task 12）：在 Phase 1 的同一期限內等待每個 drain 目標的回條；回傳是否收斂。
    pub fn shutdown_phase2(&self, drain: ShutdownDrain) -> Vec<(String, bool)> {
        let ShutdownDrain {
            deadline,
            waits,
            inflight,
            actor_exits,
        } = drain;
        let mut out = Vec::new();
        for (sid, rx) in waits {
            // 只有 `ok:true` 的收斂回覆算排空；同一 stop 的 DRAIN_STALLED 回覆（release 併入的等待者）不算。
            let drained = rx.is_some_and(|rx| {
                rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .is_ok_and(|r| r.is_ok_and(|reply| is_ok(&reply)))
            });
            out.push((sid, drained));
        }
        let mut actors_exited = true;
        for (sid, actor) in actor_exits {
            while !actor.join.is_finished() {
                let now = Instant::now();
                if now >= deadline {
                    actors_exited = false;
                    if let Some((_, drained)) = out.iter_mut().find(|(name, _)| name == &sid) {
                        *drained = false;
                    }
                    break;
                }
                std::thread::sleep(Duration::from_millis(1).min(deadline - now));
            }
        }
        let wait_attach = |by_id: &str| -> bool {
            let mut inner = lock(&self.shared.inner);
            // parked 已移交 closer，仍須以原本的目標回報；作業移出不等於配對關閉回條已到。
            while inner.inflight.contains_key(by_id) || inner.custody.get_custody(by_id).is_some() {
                if inner.custody.get_custody(by_id).is_some_and(|rec| {
                    matches!(rec.phase, crate::custody::CustodyPhase::CloseFailed { .. })
                }) {
                    return false;
                }
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                inner = self
                    .shared
                    .cv
                    .wait_timeout(inner, deadline - now)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
            !inner.inflight.contains_key(by_id) && inner.custody.get_custody(by_id).is_none()
        };
        let mut reported: HashSet<String> = HashSet::new();
        let mut inflight_settled = true;
        for by_id in inflight {
            let settled = wait_attach(&by_id);
            inflight_settled &= settled;
            out.push((format!("attach:{by_id}"), settled));
            reported.insert(by_id);
        }
        // 全帳本排空（不依 owner 篩選）：session 的 Shutdown 已讓 actor 收尾；parked、Reaper Closing 與其他未接手紀錄
        // 由此關閉或等待配對終態。CloseFailed 永久阻擋並列為未排空（Python shutdown 收集作業並檢查 `done`，
        // `origin/main:sw_core/session_manager.py:1181-1185`、`:1228-1239`、`_finish_attach_op` `:4322-4332`）。
        let mut custody: Vec<(String, u64)> = lock(&self.shared.inner)
            .custody
            .custody
            .iter()
            .map(|(by_id, rec)| (by_id.clone(), rec.token))
            .collect();
        sw_proto::sort::stable_sort(&mut custody);
        for (by_id, token) in custody {
            if reported.contains(&by_id) {
                continue;
            }
            let _ = self
                .shared
                .close_session_custody_for(&by_id, crate::custody::CustodyCancel::Shutdown);
            let settled = {
                let mut inner = lock(&self.shared.inner);
                loop {
                    let current = inner
                        .custody
                        .get_custody(&by_id)
                        .filter(|rec| rec.token == token);
                    match current.map(|rec| &rec.phase) {
                        None => break true,
                        Some(crate::custody::CustodyPhase::CloseFailed { .. }) => break false,
                        Some(_) => {}
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        break false;
                    }
                    inner = self
                        .shared
                        .cv
                        .wait_timeout(inner, deadline - now)
                        .unwrap_or_else(|e| e.into_inner())
                        .0;
                }
            };
            // 關閉未確認而保留作業（在途表的 close_failed 作業）者交由下方末段重收。
            if !settled {
                out.push((format!("attach:{by_id}"), false));
                reported.insert(by_id);
            }
        }
        // Python `shutdown_drain` 末段（`origin/main:sw_core/session_manager.py:1231-1239`）重新收集仍未完成的作業：
        // session 排空期間才登記者（正式 bridge 接手前關閉 handle 失敗而保留的作業，見 `close_before_bridge`）同樣列入。
        let mut late: Vec<String> = lock(&self.shared.inner)
            .inflight
            .keys()
            .filter(|by_id| !reported.contains(*by_id))
            .cloned()
            .collect();
        sw_proto::sort::stable_sort(&mut late);
        let mut late_inflight_settled = true;
        for by_id in late {
            let settled = wait_attach(&by_id);
            late_inflight_settled &= settled;
            out.push((format!("attach:{by_id}"), settled));
        }
        // 所有已送出 Shutdown 的 actor 都已退出、初始與遲到的開埠工作均已終態後，才允許回收者退出。
        let reaper_can_exit = actors_exited && inflight_settled && late_inflight_settled;
        if reaper_can_exit {
            self.allow_reaper_exit();
        }
        out.extend(self.stop_background_threads_until(deadline, reaper_can_exit));
        out
    }

    /// 目前全部 session 的 id（排序；不查詢 actor，停機收尾時 actor 可能已結束）。
    pub fn session_ids(&self) -> Vec<String> {
        let mut sids: Vec<String> = lock(&self.shared.inner).sessions.keys().cloned().collect();
        sw_proto::sort::stable_sort(&mut sids);
        sids
    }

    /// 只供測試（test-fakes）：manager 累計啟動過的 session actor 與 attach worker thread 數（P8 Task 12：
    /// stopping gate 之後不得再增加，Phase 1 之後的熱插或延後 reconcile 不得新增未納入 drain 的 worker）。
    #[cfg(feature = "test-fakes")]
    pub fn spawned_worker_count(&self) -> usize {
        self.shared.spawned_workers.load(Ordering::SeqCst)
    }

    /// 只供測試（test-fakes）：session 的 fence `wal_unhealthy`（`None`＝查無 session）。
    #[cfg(feature = "test-fakes")]
    pub fn session_fence_wal_unhealthy(&self, selector: &str) -> Option<bool> {
        let inner = lock(&self.shared.inner);
        let e = inner.resolve(selector)?;
        Some(e.fence.with(|f| f.wal_unhealthy))
    }

    /// 只供測試（test-fakes）：讀取 OD-63 RELEASED 佔位標記，不經 RPC 或持久化欄位公開。
    #[cfg(feature = "test-fakes")]
    pub fn released_placeholder(&self, selector: &str) -> Option<bool> {
        lock(&self.shared.inner)
            .resolve(selector)
            .map(|e| e.released_placeholder)
    }

    /// 只供測試（test-fakes）：直接登記 by_id 的未確認關閉（重現 actor 已發出 `OpenBridge` 之後才登記的交錯）。
    #[cfg(feature = "test-fakes")]
    pub fn mark_unconfirmed_close_for_test(&self, by_id: &str) {
        self.shared.unconfirmed_closes.insert(by_id);
    }

    /// 只供測試（test-fakes）：by_id 是否登記為未確認關閉。
    #[cfg(feature = "test-fakes")]
    pub fn unconfirmed_close_for_test(&self, by_id: &str) -> bool {
        self.shared.unconfirmed_closes.contains(by_id)
    }

    /// 只供測試（test-fakes）：reload 實際被 alias 操作鎖阻擋後的一次性事件。
    #[cfg(feature = "test-fakes")]
    pub fn set_reload_alias_blocked_hook_for_test(&self, hook: Box<dyn FnOnce() + Send>) {
        *lock(&self.shared.reload_alias_blocked_hook) = Some(hook);
    }

    /// 只供測試（test-fakes）：模擬 manager 移除 session，並讓既有 actor 走正常停止收尾。
    #[cfg(feature = "test-fakes")]
    pub fn remove_session_for_test(&self, sid: &str) -> bool {
        let entry = lock(&self.shared.inner).sessions.shift_remove(sid);
        if let Some(entry) = entry {
            let (reply, _) = crossbeam_channel::bounded(1);
            let _ = entry.actor.control.send(ControlEvent::Shutdown { reply });
            true
        } else { false }
    }

    /// 只供測試（test-fakes）：對指定 session 的 actor 注入 panic 次數。
    #[cfg(feature = "test-fakes")]
    pub fn arm_actor_panic_for_test(&self, selector: &str, count: u8) -> bool {
        let inner = lock(&self.shared.inner);
        if let Some(entry) = inner.resolve(selector) {
            entry
                .actor
                .control
                .send(ControlEvent::ArmPanic { count })
                .is_ok()
        } else {
            false
        }
    }

    /// 只供測試（test-fakes）：注入可觀察的在途 attach 標記，驗證早退不取消也不等待。
    #[cfg(feature = "test-fakes")]
    pub fn insert_inflight_attach_for_test(&self, by_id: &str) -> Arc<AtomicBool> {
        let op = AttachOp::new(by_id, &self.shared.unconfirmed_closes, false, false, None);
        let cancelled = Arc::clone(&op.cancelled);
        lock(&self.shared.inner)
            .inflight
            .insert(by_id.to_string(), op);
        cancelled
    }

    /// 只供測試（test-fakes）：移除測試注入的在途 attach 標記並喚醒等待者。
    #[cfg(feature = "test-fakes")]
    pub fn remove_inflight_attach_for_test(&self, by_id: &str) {
        lock(&self.shared.inner).inflight.remove(by_id);
        self.shared.cv.notify_all();
    }

    /// 只供測試（test-fakes）：指定 by_id 是否有交給 session、尚未由正式 bridge 接手的預開 handle（`HandoffEntry`）。
    #[cfg(feature = "test-fakes")]
    pub fn has_handoff_for_test(&self, by_id: &str) -> bool {
        // S2-PAR-wp510r R3：交接表由帳本取代——session 擁有、尚未由正式 bridge 接手的紀錄（`Held`、或 C1′ 認領給
        // session 開埠工作的 `Taken{OpenJob}`）即「交接列」。
        lock(&self.shared.inner)
            .custody
            .get_custody(by_id)
            .is_some_and(|rec| {
                matches!(rec.owner, crate::custody::CustodyOwner::Session { .. })
                    && matches!(
                        rec.phase,
                        crate::custody::CustodyPhase::Held { .. }
                            | crate::custody::CustodyPhase::Taken {
                                taker: crate::custody::CustodyTaker::OpenJob { .. }
                            }
                    )
            })
    }

    /// 只供測試（test-fakes）：檢查指定 by_id 的在途 attach 標記仍存在。
    #[cfg(feature = "test-fakes")]
    pub fn has_inflight_attach_for_test(&self, by_id: &str) -> bool {
        lock(&self.shared.inner).inflight.contains_key(by_id)
    }

    /// 只供測試（test-fakes）：移除 selector 對應的持久化 RELEASED 阻擋，保留佔位標記。
    #[cfg(feature = "test-fakes")]
    pub fn clear_released_block_for_test(&self, selector: &str) -> bool {
        let Some(sid) = self.resolve(selector) else {
            return false;
        };
        self.shared
            .commit_sync(move |m| m.apply(StateDelta::Unreleased { sid }))
            .is_ok()
    }

    /// 只供測試（test-fakes）：等待指定 by_id 的 attach worker 結束。
    #[cfg(feature = "test-fakes")]
    pub fn wait_attach_idle_for_test(&self, by_id: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut inner = lock(&self.shared.inner);
        while inner.inflight.contains_key(by_id) {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            inner = self
                .shared
                .cv
                .wait_timeout(inner, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        true
    }

    /// 只供測試（test-fakes）：session 的 `last_error` 變更歷史（依發生順序）。
    #[cfg(feature = "test-fakes")]
    pub fn last_error_history(&self, com: &str) -> Vec<String> {
        let inner = lock(&self.shared.inner);
        inner
            .resolve(com)
            .map(|e| lock(&e.history).clone())
            .unwrap_or_default()
    }

    /// 只供測試（test-fakes）：session 佇列的 `(len, physical_len)`（`None`＝查無 session）。
    #[cfg(feature = "test-fakes")]
    pub fn session_queue_lens(&self, selector: &str) -> Option<(i64, i64)> {
        let sid = self.resolve(selector)?;
        let d = self
            .shared
            .request(&sid, SessionRequest::QueueLensForTest, QUERY_TIMEOUT)
            .ok()?;
        Some((d.get("len")?.as_i64()?, d.get("physical_len")?.as_i64()?))
    }

    /// 只供測試（test-fakes）：直接設定 session 狀態（FLASHING／RECOVERING 等無法由 RPC 到達的狀態）。
    #[cfg(feature = "test-fakes")]
    pub fn force_session_state(&self, selector: &str, state: SessionState) {
        if let Some(sid) = self.resolve(selector) {
            let _ = self.shared.request(
                &sid,
                SessionRequest::ForceStateForTest(state),
                QUERY_TIMEOUT,
            );
        }
    }

    /// 只供測試（test-fakes）：覆寫指定 session 的 USB busid 解析結果。
    #[cfg(feature = "test-fakes")]
    pub fn set_usb_busid_for_test(&self, selector: &str, busid: Option<&str>) {
        if let Some(sid) = self.resolve(selector) {
            let _ = self.shared.request(
                &sid,
                SessionRequest::SetUsbBusidForTest(busid.map(str::to_string)),
                QUERY_TIMEOUT,
            );
        }
    }

    /// 只供測試（test-fakes）：同步查詢 passive transport witness 與 writer 結算計數。
    #[cfg(feature = "test-fakes")]
    pub fn passive_transport_snapshot_for_test(&self, selector: &str) -> Option<PyDict> {
        let sid = self.resolve(selector)?;
        self.shared
            .request(
                &sid,
                SessionRequest::PassiveTransportSnapshotForTest,
                QUERY_TIMEOUT,
            )
            .ok()
    }

    /// 只供測試（test-fakes）：覆寫 actor 公開查詢期限。
    #[cfg(feature = "test-fakes")]
    pub fn set_query_timeout_for_test(&self, timeout: Duration) {
        *lock(&self.shared.query_timeout_override) = Some(timeout);
    }

    /// 只供測試：替代清單的空通道等待；就緒的送出與回覆仍由正式 Select 處理。
    #[cfg(feature = "test-fakes")]
    pub fn set_list_wait_for_test(&self, hook: Box<dyn FnMut(Duration) + Send>) {
        *lock(&self.shared.list_wait_hook) = Some(Arc::new(Mutex::new(hook)));
    }

    /// 只供測試：在清單第一份快照後執行一次操作。
    #[cfg(feature = "test-fakes")]
    pub fn set_list_snapshot_hook_for_test(&self, hook: Box<dyn FnOnce() + Send>) {
        *lock(&self.shared.list_snapshot_hook) = Some(hook);
    }

    /// 只供測試：`session.clear` 取得第一份快照之後執行一次操作（固定「查詢途中 release 完成」的順序）。
    #[cfg(feature = "test-fakes")]
    pub fn set_clear_snapshot_hook_for_test(&self, hook: Box<dyn FnOnce() + Send>) {
        *lock(&self.shared.clear_snapshot_hook) = Some(hook);
    }

    /// 只供測試：經正式重物化流程改變 SID，保留同一個 actor 與 SessionIo。
    #[cfg(feature = "test-fakes")]
    pub fn rematerialize_for_test(&self, selector: &str, template: &ProfileTemplate) -> Option<String> {
        let sid = self.resolve(selector)?;
        self.shared.rematerialize(&sid, template, "detected", self.shared.catalog().generation, None)
    }

    /// 只供測試（test-fakes）：暫停下一筆 actor request，用來確定性重現 session 查詢逾時。
    #[cfg(feature = "test-fakes")]
    pub fn pause_next_request_for_test(
        &self,
        selector: &str,
    ) -> Option<(
        crossbeam_channel::Receiver<()>,
        crossbeam_channel::Sender<()>,
    )> {
        let sid = self.resolve(selector)?;
        let actor = self.shared.actor_of(&sid)?;
        Some(actor.probe.pause_before_next("Request"))
    }

    /// 只供測試（test-fakes）：request 入列後、呼叫端開始等待回覆前暫停。
    #[cfg(feature = "test-fakes")]
    pub fn pause_after_next_request_send_for_test(
        &self,
        selector: &str,
    ) -> Option<(
        crossbeam_channel::Receiver<()>,
        crossbeam_channel::Sender<()>,
    )> {
        let sid = self.resolve(selector)?;
        let actor = self.shared.actor_of(&sid)?;
        Some(actor.probe.pause_after_next_send())
    }

    /// 只供測試（test-fakes）：PTY 已送進 ConsoleHub、RPC Reply 尚未執行時暫停 actor。
    #[cfg(feature = "test-fakes")]
    pub fn pause_after_console_adopt_for_test(
        &self,
        selector: &str,
    ) -> Option<(
        crossbeam_channel::Receiver<()>,
        crossbeam_channel::Sender<()>,
    )> {
        let sid = self.resolve(selector)?;
        let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
        let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
        *lock(&self.shared.console_adopt_after_handoff_hook) = Some((
            sid,
            Box::new(move || {
                let _ = entered_tx.send(());
                let _ = resume_rx.recv();
            }),
        ));
        Some((entered_rx, resume_tx))
    }

    /// 只供測試（test-fakes）：handler timeout 後、處理暫存 PTY 前暫停。
    #[cfg(feature = "test-fakes")]
    pub fn pause_after_console_attach_timeout_for_test(
        &self,
        selector: &str,
    ) -> Option<(
        crossbeam_channel::Receiver<()>,
        crossbeam_channel::Sender<()>,
    )> {
        let sid = self.resolve(selector)?;
        let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
        let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
        *lock(&self.shared.console_attach_timeout_before_cleanup_hook) = Some((
            sid,
            Box::new(move || {
                let _ = entered_tx.send(());
                let _ = resume_rx.recv();
            }),
        ));
        Some((entered_rx, resume_tx))
    }

    /// 只供測試：bind 已入列、套用之前暫停，保留正式 RPC 的查詢與 8 秒等待期限。
    #[cfg(feature = "test-fakes")]
    pub fn pause_next_bind_for_test(
        &self,
        selector: &str,
    ) -> Option<(
        crossbeam_channel::Receiver<()>,
        crossbeam_channel::Sender<()>,
    )> {
        let sid = self.resolve(selector)?;
        let actor = self.shared.actor_of(&sid)?;
        Some(actor.probe.pause_before_next("Bind"))
    }

    /// 只供測試（test-fakes）：觀察 session safety lane 的積壓，安排有界 mailbox 滿載交錯。
    #[cfg(feature = "test-fakes")]
    pub fn safety_receiver_for_test(
        &self,
        selector: &str,
    ) -> Option<crate::mailbox::ControlReceiver> {
        let sid = self.resolve(selector)?;
        let actor = self.shared.actor_of(&sid)?;
        Some(actor.safety_observer.clone())
    }

    /// 只供測試（test-fakes）：暫停下一個自動登入結果 dispatch，確定性安排交接凍結與結果回填的交錯。
    #[cfg(feature = "test-fakes")]
    pub fn pause_next_login_finished_for_test(
        &self,
        selector: &str,
    ) -> Option<(
        crossbeam_channel::Receiver<()>,
        crossbeam_channel::Sender<()>,
    )> {
        let sid = self.resolve(selector)?;
        let actor = self.shared.actor_of(&sid)?;
        Some(actor.probe.pause_before_next("LoginFinished"))
    }

    /// 只供測試（test-fakes）：覆寫 file.push／file.pull actor 回覆期限。
    #[cfg(feature = "test-fakes")]
    pub fn set_file_transfer_timeout_for_test(&self, timeout: Duration) {
        *lock(&self.shared.file_transfer_timeout_override) = Some(timeout);
    }

    /// 停止回收者與送達者背景執行緒（在不持有 manager 鎖的情況下停止並 join）。之後才送交的回收命令退回就地收尾
    /// （`custody::send_reclaim_or_finish`）。
    fn stop_background_threads(&self) {
        let reaper = lock(&self.reaper).take();
        if let Some(mut r) = reaper {
            r.stop();
        }
        let deliverer = lock(&self.deliverer).take();
        if let Some(mut d) = deliverer {
            d.stop();
        }
    }

    /// 關機步驟共用期限內停止背景執行緒；未完成者回報未收斂，執行緒仍保有其回呼與收尾資源。
    fn stop_background_threads_until(
        &self,
        deadline: Instant,
        reaper_can_exit: bool,
    ) -> Vec<(String, bool)> {
        let mut out = Vec::new();
        let reaper = lock(&self.reaper).take();
        if let Some(mut reaper) = reaper {
            if reaper_can_exit && !reaper.stop_until(deadline) {
                out.push(("reaper".to_string(), false));
            } else if !reaper_can_exit {
                reaper.detach_for_cleanup();
            }
        }
        let deliverer = lock(&self.deliverer).take();
        if let Some(mut deliverer) = deliverer {
            if !deliverer.stop_until(deadline) {
                out.push(("deliverer".to_string(), false));
            }
        }
        out
    }

    /// Phase 1 通知背景執行緒停止；回收者只進入 drain 模式，保持接收直到允許退出。
    fn request_background_stop(&self) {
        if let Some(reaper) = lock(&self.reaper).as_ref() {
            reaper.request_stop();
        }
        if let Some(deliverer) = lock(&self.deliverer).as_ref() {
            deliverer.request_stop();
        }
    }

    /// 初始 actor／開埠工作完成後才允許回收者退出，讓它在剩餘共用期限內排空已受理命令與回條。
    fn allow_reaper_exit(&self) {
        if let Some(reaper) = lock(&self.reaper).as_ref() {
            reaper.allow_exit();
        }
    }

    /// 只供測試（test-fakes）：設定 `sid` 的 executor 一次性 unwind 鉤子（重現 actor 在 catch_unwind 之外崩潰）；
    /// 只有該 session 的下一個效果會觸發。
    #[cfg(feature = "test-fakes")]
    pub fn set_executor_unwind_hook_for_test(&self, sid: &str, hook: Box<dyn FnOnce() + Send>) {
        *lock(&self.shared.executor_unwind_hook) = Some((sid.to_string(), hook));
    }

    /// 只供測試（test-fakes）：H-actor-panic-after-claim——`sid` 的下一次 `AdoptBridge` 自帳本取出 IoWorker 後、放入
    /// workers 之前執行 `hook`（設計 §0.4、DR-1 f5）。
    #[cfg(feature = "test-fakes")]
    pub fn set_adopt_after_claim_hook_for_test(&self, sid: &str, hook: Box<dyn FnOnce() + Send>) {
        *lock(&self.shared.adopt_after_claim_hook) = Some((sid.to_string(), hook));
    }
}

/// J2：保底醒來時的工作判斷；此函式不發通知，也不改變任何關閉預算。
fn manager_wait_overdue(
    watcher: &Receiver<WatcherEvent>,
    notes: &Receiver<ManagerNote>,
    closed: &AtomicBool,
) -> bool {
    !watcher.is_empty() || !notes.is_empty() || closed.load(Ordering::SeqCst)
}

#[cfg(test)]
mod idle_wait_tests {
    use super::*;

    #[test]
    fn j2_closed_manager_safety_detects_work_without_counter() {
        let (_watcher_tx, watcher) = crossbeam_channel::unbounded();
        let (_note_tx, notes) = crossbeam_channel::unbounded();
        let closed = AtomicBool::new(false);
        assert_eq!(manager_wait_overdue(&watcher, &notes, &closed), false);
        // 模擬漏發停止通知：只有旗標變動，兩個工作佇列仍為空。
        closed.store(true, Ordering::SeqCst);
        assert_eq!(manager_wait_overdue(&watcher, &notes, &closed), true);
    }
}

/// 依序處理已排入的 watcher 事件與通知（呼叫端須持 `pump_lock`）；回傳是否處理過任何事件。
fn drain_events(
    shared: &Arc<Shared>,
    watcher_rx: &Receiver<WatcherEvent>,
    note_rx: &Receiver<ManagerNote>,
) -> bool {
    let mut any = false;
    loop {
        if let Ok(ev) = watcher_rx.try_recv() {
            shared.handle_watcher(ev);
            any = true;
            continue;
        }
        if let Ok(note) = note_rx.try_recv() {
            shared.handle_note(note);
            any = true;
            continue;
        }
        return any;
    }
}

impl Drop for SessionManager {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::SeqCst);
        let _ = self.pump_stop.try_send(());
        self.stop_background_threads();
    }
}

/// 等待所有待凍結 fence 共用同一個期限；逾時者在返回前強制凍結。
fn wait_shutdown_line_settle(mut pending: Vec<Arc<Fence>>, budget: Duration) -> Duration {
    if pending.is_empty() {
        return Duration::ZERO;
    }

    let started = Instant::now();
    let deadline = started + budget;
    loop {
        pending.retain(|fence| fence.try_with(|state| state.frozen) != Some(true));
        if pending.is_empty() || Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }

    for fence in &pending {
        fence.force_shutdown_freeze();
    }
    started.elapsed()
}



/// Event Engine 查詢（`session_manager.py:1499-1519`）：讀 manager 鏡像與 actor 發布到 fence 的 `foreground_busy`，
/// 不經 actor mailbox。`active_cmd_id_for` 只回字面 `"foreground"`（EVT-D-E3 KEEP）。
impl crate::event_engine::BridgeQueries for SessionManager {
    fn active_cmd_id_for(&self, com: &str) -> Option<String> {
        let inner = lock(&self.shared.inner);
        let e = inner.sessions.values().find(|e| e.profile.com == com)?;
        e.fence
            .with(|f| f.foreground_busy)
            .then(|| "foreground".to_string())
    }

    fn profile_for(&self, com: &str) -> Option<String> {
        let inner = lock(&self.shared.inner);
        inner
            .sessions
            .values()
            .find(|e| e.profile.com == com)
            .map(|e| e.profile.template.profile_name.clone())
    }

    fn known_coms(&self) -> Vec<String> {
        let mut coms: Vec<String> = lock(&self.shared.inner)
            .sessions
            .values()
            .map(|e| e.profile.com.clone())
            .collect();
        sw_proto::sort::stable_sort(&mut coms);
        coms
    }
}

#[cfg(test)]
mod shutdown_line_settle_tests {
    use super::*;
    use crate::uart_bridge::{RunCancel, RxShared};
    use crate::tx_writer::{OpId, ShutdownFreeze};

    fn pending_fence(op: u64) -> Arc<Fence> {
        let fence = Fence::new();
        let rx = RxShared::new(1024, 0);
        assert!(fence.open_transfer_line(OpId(op), RunCancel::new(&rx)));
        assert_eq!(fence.freeze_for_shutdown_settling(), ShutdownFreeze::PendingLine);
        fence
    }

    #[test]
    fn line_settle_wait_returns_when_line_closes() {
        let fence = pending_fence(1);
        let close_fence = fence.clone();
        let close = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            close_fence.close_transfer_line(OpId(1));
        });

        let started = Instant::now();
        let spent = wait_shutdown_line_settle(vec![fence.clone()], SHUTDOWN_LINE_SETTLE_BUDGET);
        close.join().unwrap();

        assert!(spent < Duration::from_millis(1_000), "等待應在期限前返回：{spent:?}");
        assert!(started.elapsed() < Duration::from_millis(1_000));
        fence.with(|state| {
            assert!(state.frozen);
            assert!(!state.shutdown_freeze_pending);
        });
    }

    #[test]
    fn line_settle_wait_forces_freeze_after_budget() {
        let fence = pending_fence(2);
        let spent = wait_shutdown_line_settle(vec![fence.clone()], SHUTDOWN_LINE_SETTLE_BUDGET);

        assert!(
            (SHUTDOWN_LINE_SETTLE_BUDGET..=Duration::from_millis(2_500)).contains(&spent),
            "等待應在 1250 ms 到 2.5 s 間結束：{spent:?}"
        );
        fence.with(|state| {
            assert!(state.frozen);
            assert!(!state.shutdown_freeze_pending);
        });
    }

    #[test]
    fn line_settle_wait_shares_one_deadline() {
        let first = pending_fence(3);
        let second = pending_fence(4);
        let spent = wait_shutdown_line_settle(vec![first.clone(), second.clone()], SHUTDOWN_LINE_SETTLE_BUDGET);

        assert!(
            (SHUTDOWN_LINE_SETTLE_BUDGET..=Duration::from_millis(2_500)).contains(&spent),
            "兩個 fence 必須共用 1250 ms deadline：{spent:?}"
        );
        for fence in [first, second] {
            fence.with(|state| {
                assert!(state.frozen);
                assert!(!state.shutdown_freeze_pending);
            });
        }
    }
}

#[path = "profile_reload_manager.rs"]
mod profile_reload_manager;

/// 固定埠未綁到時仍保留原始原因，重新 attach 不重試或重複警告。
struct ConsoleBinding { by_id: String, endpoint: Option<String>, requested: Option<u16>, reason: Option<String> }

/// P9：一次短暫取用後只讀不可變資料；不跨裝置補入診斷。
fn annotate_console_port(row: &mut PyDict, binding: Option<Arc<ConsoleBinding>>) {
    if let Some(binding) = binding.filter(|binding| row.get("device_by_id").and_then(PyValue::as_str) == Some(binding.by_id.as_str())) {
        if let Some(port) = binding.requested {
            row.insert("console_port_endpoint", binding.endpoint.clone().map(PyValue::from).unwrap_or(PyValue::Null));
            row.insert("console_port_configured", PyValue::from(i64::from(port)));
            row.insert("console_port_fallback", PyValue::Bool(binding.reason.is_some()));
            row.insert("console_port_error", binding.reason.clone().map(PyValue::from).unwrap_or(PyValue::Null));
        }
    }
}

impl Shared {
    fn watcher_deadline(&self) -> Option<u64> {
        let now = self.clock.mono_ns();
        let inner = lock(&self.inner);
        let names = inner.settling.values().map(|s| {
            let max = s.first_seen_ns.saturating_add(NAME_SETTLE_MAX_NS);
            if inner.last_scan_succeeded {
                s.stable_since_ns.saturating_add(NAME_SETTLE_STABLE_NS).min(max)
            } else { max }
        }).min();
        let legacy = lock(&self.legacy_overrides);
        let catalog = self.catalog();
        let retry = !inner.recheck_names.is_empty() || inner.sessions.values().any(|e| {
            catalog.yaml_declared.get(&e.sid).is_some_and(|declared| {
                legacy.contains(&e.sid) && !e.released_placeholder && e.profile.device_by_id != *declared
                && inner.devices.get(declared).is_some_and(|info| device_names(info).contains(&e.profile.device_by_id.as_str()))
                && inner.session_by_id(declared).is_none()
            })
        }) || self.wal.has_maintenance();
        let retry_at = retry.then(|| now.saturating_add(1_000_000_000));
        names.into_iter().chain(retry_at).min()
    }
}

#[cfg(all(test, feature = "test-fakes"))]
#[path = "../tests/coverage/session_manager.rs"]
mod coverage_tests;
