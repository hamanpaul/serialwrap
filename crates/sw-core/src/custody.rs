//! S2-PAR-wp510r: 保管帳本基礎（Custody Ledger）與三組執行緒協同。
//!
//! 依定稿設計第 5 版 §3.1.1、§3.1.2（C1～C8）、§3.1.5、§3.1.7（T14 凍結分類）：
//! - 保管帳本：以 by-id 保管尚未被 actor 確認接手的 handle 或 IoWorker。
//! - 關閉工作者：非阻塞關閉 handle，產生終態 Terminal。
//! - 回收者：只消費 reaper_rx 與無界 reaper_cmd，不阻塞 actor lane。
//! - 送達者：try_send 加退避重試，可取消，Pending 暫停、Permanent 丟棄，總時限 30 s。
//! - 守衛：ExitReclaim 與 Reclaim<IoWorker> 的 Drop 只送無界命令，絕不取 manager 鎖。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use crossbeam_channel::{Receiver, Sender, TrySendError};

use crate::admission::{AdmissionGate, GateSnapshot, HandoffFreezeState};
use crate::drain::{StopId, WorkerStoppedReceipt};
use crate::mailbox::{ControlEvent, ControlReceiver, ControlSender};
use crate::session_core::UnconfirmedCloses;
use crate::session_manager::HandleParts;
use crate::uart_bridge::IoWorker;

/// actor 的全域唯一身分；manager 建立 actor 時配置，生命週期內不可變。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ActorId(u64);

impl ActorId {
    /// 配置不重複的 process-wide actor 身分。
    pub fn allocate() -> Self {
        static NEXT_ACTOR_ID: AtomicU64 = AtomicU64::new(1);
        let id = NEXT_ACTOR_ID
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next| next.checked_add(1))
            .expect("ActorId 空間耗盡");
        Self(id)
    }

    #[cfg(feature = "test-fakes")]
    pub const fn for_test(value: u64) -> Self {
        Self(value)
    }
}

/// 保管紀錄的持有者；session actor 一律以不可變 ActorId 識別。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustodyOwner {
    Worker(String),
    Session { actor: ActorId },
    Parked,
    Reaper,
}

/// 認領方標註。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustodyTaker {
    Worker(String),
    OpenJob { actor: ActorId },
    PlaceholderOpen { actor: ActorId },
    Retire { actor: ActorId },
}

/// 取消原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustodyCancel {
    Release,
    Bind,
    Shutdown,
    Device,
    Freeze,
}

/// 保管生命週期狀態。
pub enum CustodyPhase {
    Opening { taker: CustodyTaker },
    Held { parts: Option<HandleParts> },
    Taken { taker: CustodyTaker },
    Bridged { epoch: u64, worker: Option<ReclaimWorker> },
    BridgeDraining { epoch: u64, stop_id: StopId },
    Closing { job: String },
    CloseFailed { error: String },
}

impl CustodyPhase {
    /// D1（i）：開埠、交接或關閉尚未收到配對回條；不能把 Bridged 視為已被 actor 接手。
    /// Held 仍可由 C1′ 認領，CloseFailed 則是 D1（iii）的永久阻擋，兩者不屬於在途。
    pub fn is_in_flight(&self) -> bool {
        match self {
            Self::Opening { .. } | Self::Taken { .. } | Self::Bridged { .. }
            | Self::BridgeDraining { .. } | Self::Closing { .. } => true,
            Self::Held { .. } | Self::CloseFailed { .. } => false,
        }
    }
}

/// 測試與觀測用的快照狀態（不包含不可 Clone 的 parts 或 worker）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustodyPhaseSnapshot {
    Opening { taker: CustodyTaker },
    Held,
    Taken { taker: CustodyTaker },
    Bridged { epoch: u64, worker_in_ledger: bool },
    BridgeDraining { epoch: u64, stop_id: StopId },
    Closing { job: String },
    CloseFailed { error: String },
}

/// 保管帳本單一紀錄。
pub struct Custody {
    pub token: u64,
    pub real_path: String,
    pub owner: CustodyOwner,
    pub phase: CustodyPhase,
    pub cancel: Option<CustodyCancel>,
    pub watchers: Vec<String>,
    pub release_deadline: Option<Instant>,
}

impl Custody {
    pub fn snapshot(&self) -> CustodySnapshot {
        CustodySnapshot {
            token: self.token,
            real_path: self.real_path.clone(),
            owner: self.owner.clone(),
            phase: match &self.phase {
                CustodyPhase::Opening { taker } => CustodyPhaseSnapshot::Opening { taker: taker.clone() },
                CustodyPhase::Held { .. } => CustodyPhaseSnapshot::Held,
                CustodyPhase::Taken { taker } => CustodyPhaseSnapshot::Taken { taker: taker.clone() },
                CustodyPhase::Bridged { epoch, worker } => CustodyPhaseSnapshot::Bridged {
                    epoch: *epoch,
                    worker_in_ledger: worker.is_some(),
                },
                CustodyPhase::BridgeDraining { epoch, stop_id } => CustodyPhaseSnapshot::BridgeDraining {
                    epoch: *epoch,
                    stop_id: *stop_id,
                },
                CustodyPhase::Closing { job } => CustodyPhaseSnapshot::Closing { job: job.clone() },
                CustodyPhase::CloseFailed { error } => CustodyPhaseSnapshot::CloseFailed { error: error.clone() },
            },
            cancel: self.cancel,
            release_deadline: self.release_deadline,
            watchers: self.watchers.clone(),
        }
    }
}

/// 觀測用 Custody 快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustodySnapshot {
    pub token: u64,
    pub real_path: String,
    pub owner: CustodyOwner,
    pub phase: CustodyPhaseSnapshot,
    pub cancel: Option<CustodyCancel>,
    pub release_deadline: Option<Instant>,
    pub watchers: Vec<String>,
}

/// by-id 的安全屏障；Held 仍持有資源，失敗／未知終態則永久阻擋到重啟。
/// 查詢結果只是單次事件的輸入；所有權與終態仍只保存在帳本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustodyBarrier {
    Pending(CustodySnapshot),
    Failed { token: Option<u64>, release_deadline: Option<Instant> },
}

/// 關閉終態（handle 結果與 evidence 分開）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terminal {
    pub handle: TerminalHandle,
    pub evidence: TerminalEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalHandle {
    Closed,
    NoHandle,
    Failed { error: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvidence {
    Complete,
    Incomplete {
        gaps: Vec<String>,
        wal_error: Option<String>,
    },
}

/// 登記開埠失敗原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustodyRegisterError {
    CustodyBusy { token: u64 },
    CloseBlocked,
    /// S2-PAR-wp510r R4（設計 §3.1.4 W6 第 2 步）：預配的 token 已有 tombstone（停止者在登記前先取消：`ClaimForStop`
    /// 查無紀錄時寫入），不得登記，worker 中止、不開埠。
    Tombstoned,
}

/// 認領 parked 失敗原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustodyClaimParkedError {
    NotFound,
    NotParked,
    PathMismatch,
    NotHeld,
}

/// 結算回收者排空終態失敗原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CustodySettleError {
    TokenNotFound,
    AlreadySettled,
    InvalidPhase,
    EpochMismatch { expected: u64, actual: u64 },
    StopIdMismatch { expected: StopId, actual: StopId },
}

/// 資源關閉／排空工作執行錯誤。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobExecutionError {
    MissingReaperChannel,
}

/// actor 結束時由帳本產出的資源關閉／排空工作（具所有權）。
pub enum ActorExitedJob {
    CloseHeld {
        token: u64,
        by_id: String,
        parts: Option<HandleParts>,
    },
    DrainBridge {
        token: u64,
        by_id: String,
        epoch: u64,
        stop_id: StopId,
        worker: Option<ReclaimWorker>,
    },
}

impl std::fmt::Debug for ActorExitedJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ActorExitedJob::CloseHeld { token, by_id, parts } => f
                .debug_struct("CloseHeld")
                .field("token", token)
                .field("by_id", by_id)
                .field("has_parts", &parts.is_some())
                .finish(),
            ActorExitedJob::DrainBridge { token, by_id, epoch, stop_id, worker } => f
                .debug_struct("DrainBridge")
                .field("token", token)
                .field("by_id", by_id)
                .field("epoch", epoch)
                .field("stop_id", stop_id)
                .field("has_worker", &worker.is_some())
                .finish(),
        }
    }
}

impl ActorExitedJob {
    pub fn token(&self) -> u64 {
        match self {
            ActorExitedJob::CloseHeld { token, .. } => *token,
            ActorExitedJob::DrainBridge { token, .. } => *token,
        }
    }

    pub fn by_id(&self) -> &str {
        match self {
            ActorExitedJob::CloseHeld { by_id, .. } => by_id,
            ActorExitedJob::DrainBridge { by_id, .. } => by_id,
        }
    }

    pub fn is_drain_bridge(&self) -> bool {
        matches!(self, ActorExitedJob::DrainBridge { .. })
    }

    pub fn has_worker(&self) -> bool {
        match self {
            ActorExitedJob::DrainBridge { worker, .. } => worker.is_some(),
            _ => false,
        }
    }

    /// 執行關閉或啟動排空，並於 CloseHeld 時結算進帳本回傳 terminal。
    /// 若為 DrainBridge 且缺少 reaper_tx，回傳錯誤並完整歸還原工作所有權，不得消耗 worker。
    #[allow(clippy::result_large_err)]
    #[cfg(feature = "test-fakes")]
    pub fn execute_and_settle(
        self,
        ledger: &mut CustodyLedger,
        reaper_tx: Option<&ControlSender>,
    ) -> Result<Option<Terminal>, (JobExecutionError, Self)> {
        match self {
            ActorExitedJob::CloseHeld { token, parts, .. } => {
                let receipt = parts.map(|p| p.close());
                let (handle_term, evidence_term) = match receipt {
                    Some(r) if r.closed => (TerminalHandle::Closed, TerminalEvidence::Complete),
                    Some(r) => (
                        TerminalHandle::Failed {
                            error: r
                                .error
                                .map(|e| e.py_message)
                                .unwrap_or_else(|| "handle close failed".into()),
                        },
                        TerminalEvidence::Complete,
                    ),
                    None => (TerminalHandle::Closed, TerminalEvidence::Complete),
                };
                let term = Terminal {
                    handle: handle_term,
                    evidence: evidence_term,
                };
                ledger.settle_close(token, term.clone());
                Ok(Some(term))
            }
            ActorExitedJob::DrainBridge {
                token,
                by_id,
                epoch,
                stop_id,
                worker,
            } => {
                let Some(tx) = reaper_tx else {
                    return Err((
                        JobExecutionError::MissingReaperChannel,
                        ActorExitedJob::DrainBridge {
                            token,
                            by_id,
                            epoch,
                            stop_id,
                            worker,
                        },
                    ));
                };
                if let Some(worker) = worker {
                    worker.finish_async(stop_id, tx.clone());
                }
                Ok(None)
            }
        }
    }
}

/// DeviceAttached 送達義務。
#[derive(Debug, Clone)]
pub struct DeliveryObligation {
    pub event: DeviceAttachedEvent,
    pub bind_gen: u64,
    pub actor: ActorId,
    pub created_at: Instant,
    pub frozen_at_create: Duration,
    pub next_at: Instant,
    pub backoff: Duration,
    pub attempts: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAttachedEvent {
    pub by_id: String,
    pub real_path: String,
}

/// 測試用 Mock Worker。
#[derive(Debug, Clone)]
pub struct MockWorker {
    pub epoch: u64,
}

/// 可送交回收者排空的 Worker 包裝。
pub enum ReclaimWorker {
    Real(IoWorker),
    Mock(MockWorker),
}

impl ReclaimWorker {
    pub fn epoch(&self) -> u64 {
        match self {
            ReclaimWorker::Real(w) => w.epoch(),
            ReclaimWorker::Mock(w) => w.epoch,
        }
    }

    pub fn finish_async(self, stop_id: StopId, control: ControlSender) -> bool {
        match self {
            ReclaimWorker::Real(w) => {
                w.finish_async(stop_id, control);
                true
            }
            ReclaimWorker::Mock(_) => false,
        }
    }
}

pub trait IntoReclaimWorker: Send + 'static {
    fn into_reclaim_worker(self) -> ReclaimWorker;
}

impl IntoReclaimWorker for IoWorker {
    fn into_reclaim_worker(self) -> ReclaimWorker {
        ReclaimWorker::Real(self)
    }
}

impl IntoReclaimWorker for MockWorker {
    fn into_reclaim_worker(self) -> ReclaimWorker {
        ReclaimWorker::Mock(self)
    }
}

/// 回收者命令（經無界通道送出，Drop 絕不取 manager 鎖）。
pub enum ReaperCmd {
    ActorExited { actor: ActorId },
    /// 已在 manager 鎖內認領的收尾工作；回收者只分派，實際 close 交獨立工作者。
    RunJob { job: Box<ActorExitedJob> },
    Reclaim { actor: ActorId, token: u64, epoch: u64, worker: Box<ReclaimWorker> },
}

/// 只在 actor 執行緒 closure 內建立的守衛；結束時送出 ActorExited。
pub struct ExitReclaim {
    actor: ActorId,
    cmd_tx: Option<Sender<ReaperCmd>>,
}

impl ExitReclaim {
    pub fn new(actor: ActorId, cmd_tx: Sender<ReaperCmd>) -> Self {
        Self {
            actor,
            cmd_tx: Some(cmd_tx),
        }
    }

    pub fn cancel(&mut self) {
        self.cmd_tx = None;
    }
}

impl Drop for ExitReclaim {
    fn drop(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(ReaperCmd::ActorExited { actor: self.actor });
        }
    }
}

/// 保護已從帳本取出但尚未確認接手的 Worker。
pub struct Reclaim<T: IntoReclaimWorker> {
    pub actor: ActorId,
    pub token: u64,
    pub epoch: u64,
    inner: Option<T>,
    cmd_tx: Option<Sender<ReaperCmd>>,
}

impl<T: IntoReclaimWorker> Reclaim<T> {
    pub fn new(actor: ActorId, token: u64, epoch: u64, inner: T, cmd_tx: Sender<ReaperCmd>) -> Self {
        Self {
            actor,
            token,
            epoch,
            inner: Some(inner),
            cmd_tx: Some(cmd_tx),
        }
    }

    pub fn defuse(mut self) -> T {
        self.inner.take().expect("Reclaim defused")
    }
}

impl<T: IntoReclaimWorker> Drop for Reclaim<T> {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            if let Some(tx) = self.cmd_tx.take() {
                send_reclaim_or_finish(&tx, self.actor, self.token, self.epoch, inner.into_reclaim_worker(), None);
            }
        }
    }
}

/// 把未被接手的 worker 送交回收者排空（不阻塞、不取 manager 鎖）。回收者已停止、命令通道斷線時（審查 P8-6a679fb-4：
/// `shutdown` 第二階段停掉回收者之後）不得直接丟棄 worker——IoWorker 沒有 Drop 收尾，丟棄即留下開著的 handle 與讀寫
/// 執行緒——退回就地 `finish_async`：handle 由 worker 自身的收尾關閉一次，回條送往 `control`（未提供時送往立即丟棄的
/// 通道；此時已沒有帳本結算者）。回傳是否已送交回收者。
pub fn send_reclaim_or_finish(
    cmd_tx: &Sender<ReaperCmd>,
    actor: ActorId,
    token: u64,
    epoch: u64,
    worker: ReclaimWorker,
    control: Option<&ControlSender>,
) -> bool {
    match cmd_tx.send(ReaperCmd::Reclaim {
        actor,
        token,
        epoch,
        worker: Box::new(worker),
    }) {
        Ok(()) => true,
        Err(crossbeam_channel::SendError(ReaperCmd::Reclaim { worker, .. })) => {
            let control = control
                .cloned()
                .unwrap_or_else(|| crate::mailbox::control_channel_unbounded().0);
            worker.finish_async(StopId(0), control);
            false
        }
        Err(_) => false,
    }
}

/// 保管帳本狀態機核心。
pub struct CustodyLedger {
    pub custody: HashMap<String, Custody>,
    pub terminals: HashMap<u64, Terminal>,
    pub tombstones: HashSet<u64>,
    pub unconfirmed: Arc<UnconfirmedCloses>,
    next_token: AtomicU64,
}

impl Default for CustodyLedger {
    fn default() -> Self {
        Self::new(UnconfirmedCloses::new())
    }
}

impl CustodyLedger {
    pub fn new(unconfirmed: Arc<UnconfirmedCloses>) -> Self {
        Self {
            custody: HashMap::new(),
            terminals: HashMap::new(),
            tombstones: HashSet::new(),
            unconfirmed,
            next_token: AtomicU64::new(1),
        }
    }

    /// 第 24 項：所有交還、attach 收尾與重開判定共用這個查詢，不以 parts 或 owner 推定安全。
    pub fn pending_for(&self, by_id: &str) -> Option<CustodyBarrier> {
        let rec = self.custody.get(by_id);
        if self.unconfirmed.contains(by_id)
            || rec.is_some_and(|rec| matches!(rec.phase, CustodyPhase::CloseFailed { .. }))
        {
            return Some(CustodyBarrier::Failed {
                token: rec.map(|rec| rec.token),
                release_deadline: rec.and_then(|rec| rec.release_deadline),
            });
        }
        rec.map(|rec| CustodyBarrier::Pending(rec.snapshot()))
    }

    /// C1 新 token 閘門。
    pub fn register(
        &mut self,
        by_id: &str,
        real_path: &str,
        owner: CustodyOwner,
        taker: CustodyTaker,
    ) -> Result<u64, CustodyRegisterError> {
        match self.pending_for(by_id) {
            Some(CustodyBarrier::Failed { .. }) => return Err(CustodyRegisterError::CloseBlocked),
            Some(CustodyBarrier::Pending(rec)) => return Err(CustodyRegisterError::CustodyBusy { token: rec.token }),
            None => {}
        }
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        let custody = Custody {
            token,
            real_path: real_path.to_string(),
            owner,
            phase: CustodyPhase::Opening { taker },
            cancel: None,
            watchers: Vec::new(),
            release_deadline: None,
        };
        self.custody.insert(by_id.to_string(), custody);
        Ok(token)
    }

    /// S2-PAR-wp510r R4（設計 §3.1.4 W6 第 1 步）：預配 token。W6 worker 先以此 token 送 `BeginExternalAttach`，actor 接受
    /// 後才以 [`CustodyLedger::register_with_token`] 登記（C7：owner＝Session 的紀錄只在 actor 已知 token 時存在）。
    pub fn alloc_token(&self) -> u64 {
        self.next_token.fetch_add(1, Ordering::Relaxed)
    }

    /// S2-PAR-wp510r R4（設計 §3.1.4 W6 第 2 步）：以預配的 `token` 登記（C1 閘門同 [`CustodyLedger::register`]）。token 已有
    /// tombstone（先取消、後登記）時回 `Tombstoned`，紀錄不建立。
    pub fn register_with_token(
        &mut self,
        by_id: &str,
        token: u64,
        real_path: &str,
        owner: CustodyOwner,
        taker: CustodyTaker,
    ) -> Result<(), CustodyRegisterError> {
        if self.tombstones.contains(&token) {
            return Err(CustodyRegisterError::Tombstoned);
        }
        match self.pending_for(by_id) {
            Some(CustodyBarrier::Failed { .. }) => return Err(CustodyRegisterError::CloseBlocked),
            Some(CustodyBarrier::Pending(rec)) => return Err(CustodyRegisterError::CustodyBusy { token: rec.token }),
            None => {}
        }
        self.custody.insert(
            by_id.to_string(),
            Custody {
                token,
                real_path: real_path.to_string(),
                owner,
                phase: CustodyPhase::Opening { taker },
                cancel: None,
                watchers: Vec::new(),
                release_deadline: None,
            },
        );
        Ok(())
    }

    /// C1' 同 token 認領（只用於 Held{owner: Parked} 且 real_path 相同）。
    pub fn claim_parked(
        &mut self,
        by_id: &str,
        real_path: &str,
        taker: CustodyTaker,
    ) -> Result<(u64, Option<HandleParts>), CustodyClaimParkedError> {
        let new_owner = match &taker {
            CustodyTaker::OpenJob { actor } => CustodyOwner::Session { actor: *actor },
            CustodyTaker::PlaceholderOpen { actor } => CustodyOwner::Session { actor: *actor },
            CustodyTaker::Worker(op) => CustodyOwner::Worker(op.clone()),
            CustodyTaker::Retire { actor } => CustodyOwner::Session { actor: *actor },
        };

        let rec = self.custody.get_mut(by_id).ok_or(CustodyClaimParkedError::NotFound)?;
        if rec.owner != CustodyOwner::Parked {
            return Err(CustodyClaimParkedError::NotParked);
        }
        if rec.real_path != real_path {
            return Err(CustodyClaimParkedError::PathMismatch);
        }
        match std::mem::replace(&mut rec.phase, CustodyPhase::Taken { taker }) {
            CustodyPhase::Held { parts } => {
                let token = rec.token;
                rec.owner = new_owner;
                Ok((token, parts))
            }
            other => {
                rec.phase = other;
                Err(CustodyClaimParkedError::NotHeld)
            }
        }
    }

    /// 測試輔助：存入 mock parts 轉為 Held。
    pub fn save_held_mock(&mut self, token: u64) -> Result<(), &'static str> {
        for rec in self.custody.values_mut() {
            if rec.token == token {
                rec.phase = CustodyPhase::Held { parts: None };
                return Ok(());
            }
        }
        Err("token not found")
    }

    /// W3': adopt 提交時將 IoWorker 放入帳本。
    pub fn adopt_bridged(&mut self, token: u64, epoch: u64, worker: IoWorker) -> Result<(), &'static str> {
        for rec in self.custody.values_mut() {
            if rec.token == token {
                rec.phase = CustodyPhase::Bridged {
                    epoch,
                    worker: Some(ReclaimWorker::Real(worker)),
                };
                return Ok(());
            }
        }
        Err("token not found")
    }

    /// 測試輔助：以 MockWorker 轉為 Bridged。
    #[cfg(feature = "test-fakes")]
    pub fn adopt_bridged_mock(&mut self, token: u64, epoch: u64, mock: MockWorker) -> Result<(), &'static str> {
        for rec in self.custody.values_mut() {
            if rec.token == token {
                rec.phase = CustodyPhase::Bridged {
                    epoch,
                    worker: Some(ReclaimWorker::Mock(mock)),
                };
                return Ok(());
            }
        }
        Err("token not found")
    }

    /// W3': AdoptBridge 在 actor 執行緒上自帳本取出 IoWorker。
    pub fn claim_bridged_worker(&mut self, token: u64, epoch: u64) -> Result<IoWorker, &'static str> {
        for rec in self.custody.values_mut() {
            if rec.token == token {
                match &mut rec.phase {
                    CustodyPhase::Bridged { epoch: ep, worker } if *ep == epoch => {
                        let w = worker.take().ok_or("worker already claimed")?;
                        match w {
                            ReclaimWorker::Real(real) => return Ok(real),
                            ReclaimWorker::Mock(_) => return Err("mock worker cannot be converted to IoWorker"),
                        }
                    }
                    _ => return Err("invalid phase or epoch mismatch"),
                }
            }
        }
        Err("token not found")
    }

    /// W3': 放入 actor 的 workers 後自帳本移除紀錄。
    pub fn remove_bridged(&mut self, token: u64) {
        let by_id_found = self.custody.iter().find_map(|(k, v)| (v.token == token).then(|| k.clone()));
        if let Some(by_id) = by_id_found {
            self.custody.remove(&by_id);
            self.tombstones.insert(token);
        }
    }

    /// D4 / DR-7: release 認領未消費的 parked 紀錄並轉 Closing 由關閉工作者關閉。
    /// 先檢查 token 與 phase，全部成立才改寫 owner、cancel 與 phase；回錯誤時紀錄原樣保留。
    pub fn claim_for_release(&mut self, by_id: &str, token: u64) -> Result<Option<HandleParts>, &'static str> {
        let rec = self.custody.get_mut(by_id).ok_or("not found")?;
        if rec.token != token {
            return Err("token mismatch");
        }
        if !matches!(rec.phase, CustodyPhase::Held { .. }) {
            return Err("not held");
        }
        let CustodyPhase::Held { parts } =
            std::mem::replace(&mut rec.phase, CustodyPhase::Closing { job: "release".into() })
        else {
            unreachable!("上方已確認 phase 為 Held");
        };
        rec.owner = CustodyOwner::Reaper;
        rec.cancel = Some(CustodyCancel::Release);
        Ok(parts)
    }

    /// C1′ 同 token 認領的資源已關閉（成功接手以外的收尾）：紀錄仍是該 token、且資源已離開帳本（`Taken` 或
    /// `Closing`）時依回條結算（closed:true 移除並記終態，closed:false 轉 CloseFailed 並登記未確認）；資源仍在帳本
    /// （`Held`、`Bridged`）或已被其他流程結算者不動。回傳是否結算。
    pub fn settle_claimed_close(&mut self, by_id: &str, token: u64, terminal: Terminal) -> bool {
        let claimed = self.custody.get(by_id).is_some_and(|rec| {
            rec.token == token
                && matches!(rec.phase, CustodyPhase::Taken { .. } | CustodyPhase::Closing { .. })
        });
        if claimed {
            self.settle_close(token, terminal);
        }
        claimed
    }

    /// 同 [`CustodyLedger::settle_claimed_close`]，但只結算 `Taken`：認領方（開埠工作、attach 作業）自己持有並關閉的
    /// handle。`Closing` 由轉入 Closing 的關閉者結算，不受其他持有者的關閉影響。
    pub fn settle_taken_close(&mut self, by_id: &str, token: u64, terminal: Terminal) -> bool {
        let taken = self
            .custody
            .get(by_id)
            .is_some_and(|rec| rec.token == token && matches!(rec.phase, CustodyPhase::Taken { .. }));
        if taken {
            self.settle_close(token, terminal);
        }
        taken
    }

    /// C8 / DR-9: actor 建構失敗時清理並產出關閉工作。
    pub fn handle_spawn_failure(&mut self, actor: ActorId) -> Vec<ActorExitedJob> {
        self.handle_actor_exited(actor)
    }

    /// session 停止機制（ClaimForStop / begin_stop）收尾帳本紀錄。
    pub fn claim_for_stop(&mut self, actor: ActorId, cancel: CustodyCancel) -> Vec<ActorExitedJob> {
        let mut jobs = Vec::new();
        for (by_id, rec) in self.custody.iter_mut() {
            if let CustodyOwner::Session { actor: owner } = &rec.owner {
                if *owner == actor {
                    rec.cancel = Some(cancel);
                    match &mut rec.phase {
                        CustodyPhase::Held { parts } => {
                            let parts_taken = parts.take();
                            rec.phase = CustodyPhase::Closing { job: "stop".into() };
                            rec.owner = CustodyOwner::Reaper;
                            jobs.push(ActorExitedJob::CloseHeld {
                                token: rec.token,
                                by_id: by_id.clone(),
                                parts: parts_taken,
                            });
                        }
                        CustodyPhase::Bridged { epoch, worker } => {
                            if let Some(w) = worker.take() {
                                let ep = *epoch;
                                let stop_id = StopId(0);
                                rec.phase = CustodyPhase::BridgeDraining { epoch: ep, stop_id };
                                rec.owner = CustodyOwner::Reaper;
                                jobs.push(ActorExitedJob::DrainBridge {
                                    token: rec.token,
                                    by_id: by_id.clone(),
                                    epoch: ep,
                                    stop_id,
                                    worker: Some(w),
                                });
                            }
                            // 若 worker 為 None，表示已由 AdoptBridge 取出，在 Reclaim 守衛保護下，留給 Reclaim 命令處理（C8）
                        }
                        _ => {}
                    }
                }
            }
        }
        jobs
    }

    /// 取得或設定首次 release 期限（now + 3000 ms）。
    pub fn get_or_set_release_deadline(&mut self, by_id: &str, now: Instant) -> Instant {
        if let Some(rec) = self.custody.get_mut(by_id) {
            if let Some(dl) = rec.release_deadline {
                dl
            } else {
                let dl = now + Duration::from_millis(3000);
                rec.release_deadline = Some(dl);
                dl
            }
        } else {
            now + Duration::from_millis(3000)
        }
    }

    /// C1 by-id 閘門檢查。
    pub fn is_open_blocked(&self, by_id: &str) -> bool {
        match self.pending_for(by_id) {
            // Held 可由 C1′ 認領原 handle；這不是另開埠的授權，register 仍拒絕既有紀錄。
            Some(CustodyBarrier::Pending(rec)) => !matches!(rec.phase, CustodyPhaseSnapshot::Held),
            Some(CustodyBarrier::Failed { .. }) => true,
            None => false,
        }
    }

    pub fn get_custody(&self, by_id: &str) -> Option<&Custody> {
        self.custody.get(by_id)
    }

    pub fn get_custody_by_token(&self, token: u64) -> Option<&Custody> {
        self.custody.values().find(|c| c.token == token)
    }

    pub fn mark_bridge_draining(
        &mut self,
        actor: ActorId,
        token: u64,
        epoch: u64,
        stop_id: StopId,
    ) -> Result<Option<ReclaimWorker>, &'static str> {
        for rec in self.custody.values_mut() {
            if rec.token == token {
                let actor_owns_record = match &rec.owner {
                    CustodyOwner::Session { actor: owner } => *owner == actor,
                    _ => false,
                };
                if !actor_owns_record {
                    return Err("actor owner mismatch");
                }
                let worker = match &mut rec.phase {
                    CustodyPhase::Bridged { worker, .. } => worker.take(),
                    _ => None,
                };
                rec.phase = CustodyPhase::BridgeDraining { epoch, stop_id };
                return Ok(worker);
            }
        }
        Err("token not found")
    }

    /// 結算關閉終態（由關閉工作者回報）。
    pub fn settle_close(&mut self, token: u64, terminal: Terminal) {
        self.terminals.insert(token, terminal.clone());
        let by_id_found = self.custody.iter().find_map(|(k, v)| (v.token == token).then(|| k.clone()));
        if let Some(by_id) = by_id_found {
            match &terminal.handle {
                TerminalHandle::Closed | TerminalHandle::NoHandle => {
                    self.custody.remove(&by_id);
                    self.tombstones.insert(token);
                }
                TerminalHandle::Failed { error } => {
                    if let Some(rec) = self.custody.get_mut(&by_id) {
                        rec.phase = CustodyPhase::CloseFailed { error: error.clone() };
                    }
                    self.unconfirmed.insert(&by_id);
                }
            }
        }
    }

    /// 結算回收者排空終態（分開 handle 關閉與證據完整度；完整核對 token、epoch、stop_id 身分配對）。
    /// 注意：Held 的關閉只能由 settle_close 結算，不接受 WorkerStopped（InvalidPhase）。
    pub fn settle_worker_stopped(
        &mut self,
        token: u64,
        receipt: WorkerStoppedReceipt,
    ) -> Result<Terminal, CustodySettleError> {
        if self.terminals.contains_key(&token) || self.tombstones.contains(&token) {
            return Err(CustodySettleError::AlreadySettled);
        }

        let (_by_id, expected_epoch, expected_stop_id) = match self.custody.iter().find(|(_, v)| v.token == token) {
            Some((k, v)) => match &v.phase {
                CustodyPhase::BridgeDraining { epoch, stop_id } => (k.clone(), *epoch, *stop_id),
                _ => return Err(CustodySettleError::InvalidPhase),
            },
            None => return Err(CustodySettleError::TokenNotFound),
        };

        if expected_epoch != receipt.epoch {
            return Err(CustodySettleError::EpochMismatch {
                expected: expected_epoch,
                actual: receipt.epoch,
            });
        }

        if expected_stop_id != receipt.stop_id {
            return Err(CustodySettleError::StopIdMismatch {
                expected: expected_stop_id,
                actual: receipt.stop_id,
            });
        }

        let handle_term = if receipt.handle_closed {
            TerminalHandle::Closed
        } else {
            TerminalHandle::Failed {
                error: receipt
                    .close_error
                    .map(|e| e.py_message)
                    .unwrap_or_else(|| "handle_closed: false".into()),
            }
        };

        let evidence_term = if receipt.unrecorded.is_empty() && receipt.wal_error.is_none() {
            TerminalEvidence::Complete
        } else {
            TerminalEvidence::Incomplete {
                gaps: receipt.unrecorded.into_iter().map(|g| format!("{}: {:?}", g.dir, g.error)).collect(),
                wal_error: receipt.wal_error.map(|e| e.py_message),
            }
        };

        let terminal = Terminal {
            handle: handle_term,
            evidence: evidence_term,
        };

        self.settle_close(token, terminal.clone());

        Ok(terminal)
    }

    /// panic 守衛結算終態。
    pub fn settle_panic(&mut self, token: u64) -> Terminal {
        let terminal = Terminal {
            handle: TerminalHandle::Failed { error: "unknown".into() },
            evidence: TerminalEvidence::Complete,
        };
        self.settle_close(token, terminal.clone());
        terminal
    }

    /// 處理指定 ActorId 的 ActorExited，鎖內取出受保管資源並產生具所有權的關閉／排空工作；其他 actor 的通知不予理會。
    pub fn handle_actor_exited(&mut self, actor: ActorId) -> Vec<ActorExitedJob> {
        let mut jobs = Vec::new();
        for (by_id, rec) in self.custody.iter_mut() {
            if let CustodyOwner::Session { actor: owner } = &rec.owner {
                if *owner == actor {
                    match &mut rec.phase {
                        CustodyPhase::Held { parts } => {
                            let parts_taken = parts.take();
                            rec.phase = CustodyPhase::Closing { job: "actor_exited".into() };
                            rec.owner = CustodyOwner::Reaper;
                            jobs.push(ActorExitedJob::CloseHeld {
                                token: rec.token,
                                by_id: by_id.clone(),
                                parts: parts_taken,
                            });
                        }
                        CustodyPhase::Bridged { epoch, worker } => {
                            if let Some(w) = worker.take() {
                                let ep = *epoch;
                                let stop_id = StopId(0);
                                rec.phase = CustodyPhase::BridgeDraining { epoch: ep, stop_id };
                                rec.owner = CustodyOwner::Reaper;
                                jobs.push(ActorExitedJob::DrainBridge {
                                    token: rec.token,
                                    by_id: by_id.clone(),
                                    epoch: ep,
                                    stop_id,
                                    worker: Some(w),
                                });
                            }
                            // 若 worker 為 None，表示已由 AdoptBridge 取出，在 Reclaim 守衛保護下，留給 Reclaim 命令處理（C8）
                        }
                        _ => {}
                    }
                }
            }
        }
        jobs
    }
}

/// 送達者單步執行結果。
#[derive(Debug, PartialEq, Eq)]
pub enum DeliveryStepResult {
    Delivered,
    Backoff,
    PausedPending,
    TimedOut,
    Cancelled,
    NoObligation,
}

/// 送達者（Deliverer）：負責 DeviceAttached 投遞義務。
pub struct Deliverer {
    pub obligations: HashMap<String, DeliveryObligation>,
    pub gate: Arc<AdmissionGate>,
    /// 只供測試（test-fakes）：各 sid 實際送達（`try_send` 成功）的累計次數（驗證容量恢復後只送達一次）。正式路徑
    /// 不記帳，避免 session 移除後殘留（審查 P8-03333f7-3）。
    #[cfg(feature = "test-fakes")]
    delivered: HashMap<String, usize>,
}

impl Default for Deliverer {
    fn default() -> Self {
        Self::new(Arc::new(AdmissionGate::new()))
    }
}

impl Deliverer {
    pub fn new(gate: Arc<AdmissionGate>) -> Self {
        Self {
            obligations: HashMap::new(),
            gate,
            #[cfg(feature = "test-fakes")]
            delivered: HashMap::new(),
        }
    }

    /// 只供測試（test-fakes）：sid 累計實際送達次數。
    #[cfg(feature = "test-fakes")]
    pub fn delivered_count(&self, sid: &str) -> usize {
        self.delivered.get(sid).copied().unwrap_or(0)
    }

    /// J1：閘門與義務的變動訂閱。
    pub fn subscribe_changes(&self) -> Receiver<()> { self.gate.subscribe_changes() }

    pub fn obligation_count(&self) -> usize {
        self.obligations.len()
    }

    pub fn attempts(&self, sid: &str) -> usize {
        self.obligations.get(sid).map_or(0, |o| o.attempts)
    }

    pub fn add_obligation(&mut self, sid: &str, by_id: &str, real_path: &str, bind_gen: u64, actor: ActorId) {
        let snap = self.gate.snapshot();
        self.add_obligation_with_snapshot(sid, by_id, real_path, bind_gen, actor, snap);
    }

    pub fn add_obligation_at(
        &mut self,
        sid: &str,
        by_id: &str,
        real_path: &str,
        bind_gen: u64,
        actor: ActorId,
        now: Instant,
    ) {
        let snap = self.gate.snapshot_at(now);
        self.add_obligation_with_snapshot(sid, by_id, real_path, bind_gen, actor, snap);
    }

    /// 使用給定之閘門快照建立送達義務（保證時刻、凍結狀態與累積凍結時間一致）。
    pub fn add_obligation_with_snapshot(
        &mut self,
        sid: &str,
        by_id: &str,
        real_path: &str,
        bind_gen: u64,
        actor: ActorId,
        snap: GateSnapshot,
    ) {
        self.obligations.insert(sid.to_string(), DeliveryObligation {
            event: DeviceAttachedEvent {
                by_id: by_id.to_string(),
                real_path: real_path.to_string(),
            },
            bind_gen,
            actor,
            created_at: snap.now,
            frozen_at_create: snap.frozen_total,
            next_at: snap.now,
            backoff: Duration::from_millis(10),
            attempts: 0,
        });
        self.gate.notify_delivery_change();
    }

    pub fn cancel_obligation(&mut self, sid: &str, bind_gen: Option<u64>) {
        let before = self.obligations.len();
        if let Some(gen) = bind_gen {
            if let Some(ob) = self.obligations.get(sid) {
                if ob.bind_gen == gen {
                    self.obligations.remove(sid);
                }
            }
        } else {
            self.obligations.remove(sid);
        }
        if self.obligations.len() != before { self.gate.notify_delivery_change(); }
    }

    pub fn cancel_obligations_for_actor(&mut self, actor: ActorId) {
        let before = self.obligations.len();
        self.obligations.retain(|_, obligation| obligation.actor != actor);
        if self.obligations.len() != before { self.gate.notify_delivery_change(); }
    }

    pub fn rematerialize_obligation(&mut self, old_sid: &str, new_sid: &str, actor: ActorId) {
        if old_sid == new_sid {
            return;
        }
        if let Some(obligation) = self.obligations.remove(old_sid) {
            if obligation.actor == actor {
                self.obligations.insert(new_sid.to_string(), obligation);
                self.gate.notify_delivery_change();
            } else {
                self.obligations.insert(old_sid.to_string(), obligation);
            }
        }
    }

    /// 單步送達執行（以指定時間取樣快照）。
    pub fn step_delivery(
        &mut self,
        sid: &str,
        actor: ActorId,
        actor_tx: &ControlSender,
        now: Instant,
    ) -> DeliveryStepResult {
        let snap = self.gate.snapshot_at(now);
        self.step_delivery_with_snapshot(sid, actor, actor_tx, snap)
    }

    /// 單步送達執行（使用給定之一致快照，避免取樣時間差導致誤扣除未來凍結）。
    pub fn step_delivery_with_snapshot(
        &mut self,
        sid: &str,
        actor: ActorId,
        actor_tx: &ControlSender,
        snap: GateSnapshot,
    ) -> DeliveryStepResult {
        self.step_delivery_with_retry_clock(sid, actor, actor_tx, snap, snap.now)
    }

    /// 閘門時鐘決定有效 Open 預算；重試時鐘決定實際排程。manager 的退避使用實時，不受測試閘門暫停時鐘影響。
    pub fn step_delivery_with_retry_clock(
        &mut self,
        sid: &str,
        actor: ActorId,
        actor_tx: &ControlSender,
        snap: GateSnapshot,
        retry_now: Instant,
    ) -> DeliveryStepResult {
        if self.obligations.get(sid).is_some_and(|obligation| obligation.actor != actor) {
            self.obligations.remove(sid);
            return DeliveryStepResult::Cancelled;
        }
        let ob = match self.obligations.get_mut(sid) {
            Some(o) => o,
            None => return DeliveryStepResult::NoObligation,
        };

        // 依 T14 檢查凍結狀態
        match snap.freeze_state {
            HandoffFreezeState::Pending => {
                // Pending 時暫停嘗試、保留義務、不計總時限、attempts 不增
                return DeliveryStepResult::PausedPending;
            }
            HandoffFreezeState::Permanent => {
                // Permanent 丟棄
                self.obligations.remove(sid);
                return DeliveryStepResult::Cancelled;
            }
            HandoffFreezeState::Open => {}
        }

        // 檢查 30 秒總時限（扣除截至取樣時刻之凍結區間）
        let total_elapsed = snap.now.saturating_duration_since(ob.created_at);
        let frozen_elapsed = snap.frozen_total.saturating_sub(ob.frozen_at_create);
        let effective_open = total_elapsed.saturating_sub(frozen_elapsed);

        if effective_open >= Duration::from_secs(30) {
            crate::daemon_log::line(
                crate::daemon_log::Level::Warning,
                &format!("[serialwrap:WARNING] 送達義務超逾 30s 總時限，丟棄：sid={}, by_id={}", sid, ob.event.by_id),
            );
            self.obligations.remove(sid);
            return DeliveryStepResult::TimedOut;
        }

        if retry_now < ob.next_at {
            return DeliveryStepResult::Backoff;
        }

        // 嘗試投遞
        match actor_tx.try_send(ControlEvent::DeviceAttachedRetry {
            by_id: ob.event.by_id.clone(),
            real_path: ob.event.real_path.clone(),
            bind_gen: ob.bind_gen,
        }) {
            Ok(()) => {
                self.obligations.remove(sid);
                #[cfg(feature = "test-fakes")]
                {
                    *self.delivered.entry(sid.to_string()).or_insert(0) += 1;
                }
                DeliveryStepResult::Delivered
            }
            Err(TrySendError::Full(_)) => {
                ob.attempts += 1;
                ob.next_at = retry_now + ob.backoff;
                ob.backoff = (ob.backoff * 2).min(Duration::from_millis(500));
                DeliveryStepResult::Backoff
            }
            Err(TrySendError::Disconnected(_)) => {
                self.obligations.remove(sid);
                DeliveryStepResult::Cancelled
            }
        }
    }
}

/// 回收者命令與事件回呼介面。
pub trait ReaperCallback: Send + Sync + 'static {
    /// C5：只觀察等待參數，不改變等待條件。
    #[cfg(feature = "test-fakes")]
    fn observe_idle_wait(&self, _timeout: Option<Duration>) {}
    /// C5：觀察真正註冊到 select 的指令來源，測試不得靠 sleep 推測是否空轉。
    #[cfg(feature = "test-fakes")]
    fn observe_command_wait(&self, _stopping: bool, _commands: &Receiver<ReaperCmd>) {}

    /// 執行命令並回報本次啟動、預期送回的 `WorkerStopped` 數量。
    fn handle_cmd(&self, cmd: ReaperCmd, event_tx: &ControlSender) -> usize;
    fn handle_worker_stopped(&self, receipt: WorkerStoppedReceipt);
}

/// J2：保底只判斷是否有可處理工作，不推定通知遺失。
fn reaper_wait_overdue(
    commands: &Receiver<ReaperCmd>,
    events: &ControlReceiver,
    stopped: &AtomicBool,
    allow_exit: &AtomicBool,
    stopping: bool,
    pending_receipts: usize,
) -> bool {
    !commands.is_empty() || !events.is_empty()
        || stopped.load(Ordering::Acquire) && !stopping
        || stopping && pending_receipts == 0 && allow_exit.load(Ordering::Acquire)
}

#[cfg(test)]
mod idle_wait_tests {
    use super::*;

    #[test]
    fn j2_reaper_safety_detects_work_without_claiming_missed_wake() {
        let (_command_tx, commands) = crossbeam_channel::unbounded();
        let (_event_tx, events) = crate::mailbox::control_channel_unbounded();
        let stopped = AtomicBool::new(true);
        let allow_exit = AtomicBool::new(false);
        assert_eq!(reaper_wait_overdue(&commands, &events, &stopped, &allow_exit, true, 0), false);
        // 模擬已停放在 drain 模式、允許退出的通知遺失；沒有回條欠帳時已可退出。
        allow_exit.store(true, Ordering::Release);
        assert_eq!(reaper_wait_overdue(&commands, &events, &stopped, &allow_exit, true, 1), false);
        assert_eq!(reaper_wait_overdue(&commands, &events, &stopped, &allow_exit, true, 0), true);
    }
}

/// 回收者執行緒：專職消費 DrainDataBarrier 與 WorkerStopped。
pub struct ReaperThread {
    stopped: Arc<AtomicBool>,
    allow_exit: Arc<AtomicBool>,
    wake: Sender<()>,
    command_rx: Receiver<ReaperCmd>,
    event_rx: ControlReceiver,
    pending_receipts: Arc<std::sync::atomic::AtomicUsize>,
    active: Arc<AtomicBool>,
    #[cfg(feature = "test-fakes")]
    loop_iterations: Arc<AtomicU64>,
    #[cfg(feature = "test-fakes")]
    thread_finished: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    detached: bool,
}

impl ReaperThread {
    pub fn start(
        reaper_cmd_rx: Receiver<ReaperCmd>,
        reaper_event_rx: ControlReceiver,
        reaper_event_tx: ControlSender,
        callback: Arc<dyn ReaperCallback>,
    ) -> Self {
        let stopped = Arc::new(AtomicBool::new(false));
        let thread_stopped = stopped.clone();
        let allow_exit = Arc::new(AtomicBool::new(false));
        let thread_allow_exit = allow_exit.clone();
        let (wake, wake_rx) = crossbeam_channel::bounded(1);
        let thread_wake = wake.clone();
        let command_state_rx = reaper_cmd_rx.clone();
        let event_state_rx = reaper_event_rx.clone();
        let pending_receipts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let thread_pending_receipts = pending_receipts.clone();
        let active = Arc::new(AtomicBool::new(false));
        let thread_active = active.clone();
        #[cfg(feature = "test-fakes")]
        let loop_iterations = Arc::new(AtomicU64::new(0));
        #[cfg(feature = "test-fakes")]
        let thread_loop_iterations = loop_iterations.clone();
        #[cfg(feature = "test-fakes")]
        let thread_finished = Arc::new(AtomicBool::new(false));
        #[cfg(feature = "test-fakes")]
        let mark_thread_finished = thread_finished.clone();

        let handle = std::thread::Builder::new()
            .name("serialwrap-reaper".into())
            .spawn(move || {
                // stop_until 逾時後外層會 detach；由執行緒保管 sender，避免 receiver 斷線後 select 空轉。
                let _wake_guard = thread_wake;
                let mut pending_receipts = 0usize;
                let mut stopping = false;
                let mut events_connected = true;
                let mut commands_connected = true;
                let no_commands = crossbeam_channel::never();
                let no_events = crossbeam_channel::never();
                loop {
                    #[cfg(feature = "test-fakes")]
                    thread_loop_iterations.fetch_add(1, Ordering::Relaxed);
                    stopping |= thread_stopped.load(Ordering::Acquire);
                    if stopping {
                        match reaper_cmd_rx.try_recv() {
                            Ok(cmd) => {
                                thread_active.store(true, Ordering::Release);
                                pending_receipts = pending_receipts
                                    .saturating_add(callback.handle_cmd(cmd, &reaper_event_tx));
                                thread_pending_receipts.store(pending_receipts, Ordering::Release);
                                thread_active.store(false, Ordering::Release);
                                continue;
                            }
                            Err(crossbeam_channel::TryRecvError::Empty)
                                if pending_receipts == 0
                                    && thread_allow_exit.load(Ordering::Acquire) =>
                            {
                                break;
                            }
                            Err(crossbeam_channel::TryRecvError::Disconnected)
                                if pending_receipts == 0 =>
                            {
                                break;
                            }
                            Err(_) => {}
                        }
                    }
                    #[cfg(feature = "test-fakes")]
                    callback.observe_idle_wait(sw_pal::clock::idle_safety_interval());
                    // 斷線只處理一次；仍有回條在途時，不能反覆選到已消失的指令來源。
                    let commands = if commands_connected { &reaper_cmd_rx } else { &no_commands };
                    #[cfg(feature = "test-fakes")]
                    callback.observe_command_wait(stopping, commands);
                    let safety = sw_pal::clock::idle_safety_interval()
                        .map(crossbeam_channel::after).unwrap_or_else(crossbeam_channel::never);
                    crossbeam_channel::select! {
                        recv(wake_rx) -> _ => {}
                        recv(commands) -> msg => {
                            match msg {
                                Ok(cmd) => {
                                    thread_active.store(true, Ordering::Release);
                                    pending_receipts = pending_receipts
                                        .saturating_add(callback.handle_cmd(cmd, &reaper_event_tx));
                                    thread_pending_receipts.store(pending_receipts, Ordering::Release);
                                    thread_active.store(false, Ordering::Release);
                                }
                                Err(_) => { stopping = true; commands_connected = false; }
                            }
                        }
                        recv(if events_connected { reaper_event_rx.raw() } else { &no_events }) -> msg => {
                            match msg.map(|ev| *ev) {
                                Ok(ControlEvent::DrainDataBarrier { expired, reply, .. }) => {
                                    // 不確認：設 expired=true 並立即丟棄 reply
                                    expired.store(true, Ordering::Release);
                                    drop(reply);
                                }
                                Ok(ControlEvent::WorkerStopped(receipt)) => {
                                    thread_active.store(true, Ordering::Release);
                                    callback.handle_worker_stopped(receipt);
                                    pending_receipts = pending_receipts.saturating_sub(1);
                                    thread_pending_receipts.store(pending_receipts, Ordering::Release);
                                    thread_active.store(false, Ordering::Release);
                                }
                                Ok(_) => {}
                                Err(_) => { stopping = true; events_connected = false; }
                            }
                        }
                        recv(safety) -> _ => {
                            if reaper_wait_overdue(
                                &reaper_cmd_rx, &reaper_event_rx, &thread_stopped, &thread_allow_exit,
                                stopping, pending_receipts,
                            )
                            {
                                crate::daemon_log::line(crate::daemon_log::Level::Debug,
                                    "reaper 保底醒來，有工作待處理");
                            }
                        }
                    }
                }
                #[cfg(feature = "test-fakes")]
                mark_thread_finished.store(true, Ordering::Release);
            })
            .expect("建立 reaper thread");

        Self {
            stopped,
            allow_exit,
            wake,
            command_rx: command_state_rx,
            event_rx: event_state_rx,
            pending_receipts,
            active,
            #[cfg(feature = "test-fakes")]
            loop_iterations,
            #[cfg(feature = "test-fakes")]
            thread_finished,
            handle: Some(handle),
            detached: false,
        }
    }

    pub fn stop(&mut self) {
        self.request_stop();
        self.allow_exit();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }

    /// 開始停止並排空已受理命令；可先於共用期限的 join 等待發出。
    pub fn request_stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.wake.try_send(());
    }

    /// 允許回收者在命令與回條排空後退出；關機 Phase 1 前不得開啟此門。
    pub fn allow_exit(&self) {
        self.allow_exit.store(true, Ordering::Release);
        let _ = self.wake.try_send(());
    }

    /// 有其他生產者仍可能送交 ActorExited 時，放下 join 所有權並讓背景執行緒繼續收尾。
    pub fn detach_for_cleanup(&mut self) {
        self.request_stop();
        self.detached = true;
        self.handle.take();
    }

    #[cfg(feature = "test-fakes")]
    pub fn is_finished_for_test(&self) -> bool {
        self.handle
            .as_ref()
            .is_some_and(std::thread::JoinHandle::is_finished)
    }

    /// 只供測試：取得回收者主迴圈計數器，驗證逾時 detach 後仍會等待而不空轉。
    #[cfg(feature = "test-fakes")]
    pub fn loop_iterations_for_test(&self) -> Arc<AtomicU64> {
        self.loop_iterations.clone()
    }

    /// 只供測試：觀察已 detach 的回收者是否完成收尾並退出。
    #[cfg(feature = "test-fakes")]
    pub fn thread_finished_for_test(&self) -> Arc<AtomicBool> {
        self.thread_finished.clone()
    }

    /// 回收者已無工作待做；供共用關機期限剛到但執行緒只差排程退出時判定。
    pub fn is_quiescent(&self) -> bool {
        self.command_rx.is_empty()
            && self.event_rx.is_empty()
            && self.pending_receipts.load(Ordering::Acquire) == 0
            && !self.active.load(Ordering::Acquire)
    }

    /// 在共用關機期限內等待回收者；逾時後 detach JoinHandle，讓回收執行緒繼續持有並完成收尾工作。
    pub fn stop_until(&mut self, deadline: Instant) -> bool {
        self.request_stop();
        self.allow_exit();
        let Some(handle) = self.handle.as_ref() else {
            return true;
        };
        while !handle.is_finished() {
            let now = Instant::now();
            if now >= deadline {
                self.handle.take();
                return self.is_quiescent();
            }
            std::thread::sleep(Duration::from_millis(1).min(deadline - now));
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        true
    }
}

impl Drop for ReaperThread {
    fn drop(&mut self) {
        if !self.detached {
            self.stop();
        }
    }
}

/// 送達者回呼介面。
pub trait DelivererCallback: Send + Sync + 'static {
    /// 回傳最早重試的時刻；無義務或 Pending 凍結時回 None。
    fn step_delivery(&self) -> Option<Instant>;
    fn subscribe_changes(&self) -> Receiver<()> { crossbeam_channel::never() }
    #[cfg(feature = "test-fakes")]
    fn observe_delivery_wait(&self, _wait: Option<Instant>) {}
}

/// 送達者背景執行緒：等變動通知或原退避期限，執行 DeviceAttached 送達義務。
pub struct DelivererThread {
    stopped: Arc<AtomicBool>,
    wake: Sender<()>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl DelivererThread {
    pub fn start(callback: Arc<dyn DelivererCallback>) -> Self {
        let stopped = Arc::new(AtomicBool::new(false));
        let thread_stopped = stopped.clone();

        // 訂閱在第一次讀取義務前完成；跨越讀取與 select 的通知保留在一格通道。
        let changed = callback.subscribe_changes();
        let (wake, wake_rx) = crossbeam_channel::bounded(1);
        let thread_wake = wake.clone();
        let handle = std::thread::Builder::new()
            .name("serialwrap-deliverer".into())
            .spawn(move || {
                let _wake_guard = thread_wake;
                while !thread_stopped.load(Ordering::Acquire) {
                    let wait = callback.step_delivery();
                    #[cfg(feature = "test-fakes")]
                    callback.observe_delivery_wait(wait);
                    let deadline = wait.map(|at| crossbeam_channel::after(at.saturating_duration_since(Instant::now()))).unwrap_or_else(crossbeam_channel::never);
                    let safety = sw_pal::clock::idle_safety_interval()
                        .map(crossbeam_channel::after).unwrap_or_else(crossbeam_channel::never);
                    crossbeam_channel::select! {
                        recv(wake_rx) -> _ => {}
                        recv(changed) -> msg => { if msg.is_err() { break; } }
                        recv(deadline) -> _ => {}
                        recv(safety) -> _ => {
                            crate::daemon_log::line(crate::daemon_log::Level::Debug, "deliverer 保底醒來，重新檢查義務");
                        }
                    }
                }
            })
            .expect("建立 deliverer thread");

        Self {
            stopped,
            wake,
            handle: Some(handle),
        }
    }

    pub fn stop(&mut self) {
        self.request_stop();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }

    /// 通知送達者停止；提供關機 Phase 1 與 session drain 並行收斂的入口。
    pub fn request_stop(&self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.wake.try_send(());
    }

    /// 在共用關機期限內等待送達者；逾時後 detach JoinHandle，保留執行緒中的回呼所有權。
    pub fn stop_until(&mut self, deadline: Instant) -> bool {
        self.request_stop();
        let Some(handle) = self.handle.as_ref() else {
            return true;
        };
        while !handle.is_finished() {
            let now = Instant::now();
            if now >= deadline {
                self.handle.take();
                return false;
            }
            std::thread::sleep(Duration::from_millis(1).min(deadline - now));
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        true
    }
}

impl Drop for DelivererThread {
    fn drop(&mut self) {
        self.stop();
    }
}
