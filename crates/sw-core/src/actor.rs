//! P5-T11：`SessionActor` 執行緒與事件錯誤隔離。
//!
//! 每個 session 一條 thread（名稱 `serialwrap-session-<COM>`），以 `Mailbox::recv_next` 取事件、
//! `catch_unwind(core.on_event(..))` 隔離 panic，效果交 `EffectExecutor` 執行；僅於工作期限或保底派送 `Tick`。
//! I/O 效果交給注入的 executor；定時事件與單調時鐘 tick 由 actor 排程。

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::Sender;
#[cfg(feature = "test-fakes")]
use crossbeam_channel::{bounded, Receiver};
#[cfg(feature = "test-fakes")]
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use sw_pal::traits::Clock;
use sw_proto::pycompat::PyErr;
use sw_proto::pyjson::PyDict;

use crate::mailbox::{ControlEvent, ControlSender, DataEvent, Mailbox, MailboxItem, TimerEvent};
use crate::session_core::{Effect, SessionCore, SessionRequest};
use crate::uart_bridge::ActorDispatchGate;

/// actor 的外部控制代碼（RPC 分派與測試共用）。
pub struct ActorHandle {
    /// BC-50：固定大小的最後已知純量；鎖內只做複製，不等待 actor 或 I/O。
    pub(crate) list_status: Arc<Mutex<crate::session_core::SessionListStatus>>,
    pub control: ControlSender,
    pub safety: ControlSender,
    pub data: crate::mailbox::DataSender,
    pub join: JoinHandle<()>,
    /// 測試用（Task 12b）：事件延遲探針（`resource_limits.event_latency.l1_bound`）。
    #[cfg(feature = "test-fakes")]
    pub probe: Arc<ActorLatencyProbe>,
    /// 測試用：觀察 mailbox data lane 積壓，不取走事件。
    #[cfg(feature = "test-fakes")]
    pub data_observer: crate::mailbox::DataReceiver,
    /// 測試用：觀察 safety lane 積壓，不取走事件。
    #[cfg(feature = "test-fakes")]
    pub safety_observer: crate::mailbox::ControlReceiver,
}

/// 測試用（Task 12b）：記錄非 data 事件「在 lane 中等待期間」actor 又處理了幾個 data item。
///
/// 方法審閱 [High]（2026-10-29）後改為逐事件計數，不再共用一個會被其他 control 事件歸零的計數：
/// - mailbox 事件（control／safety lane、`stopped` 中的 receipt）：取 `Mailbox::take_control_witness()`——事件送入
///   mailbox 後、被取出前 mailbox 回傳的 data item 數；依賴暫存事件不追蹤（記 0）。
/// - actor 內部 timer／tick：到期時刻之後才開始處理的 data item 數（以 data 開始處理的單調時刻計）。
/// - OD-64（2026-10-29）：另記 `Mailbox::take_control_pre_dependency_data()`——receipt 因同 epoch 依賴移入 `stopped`
///   時已讀入 mailbox 的同 epoch data 筆數；drain_receipt 的界限為「見證數 ≤ 此數＋1」，其餘事件此數為 0（界限 1）。
#[cfg(feature = "test-fakes")]
#[derive(Default)]
pub struct ActorLatencyProbe {
    inner: std::sync::Mutex<ProbeInner>,
    human_tx_completed_handled: AtomicU64,
    /// issue 364（唯讀觀察）：actor 計時器清單中目前排定的 `HumanGateExpiry` 筆數。
    human_gate_timers_scheduled: AtomicUsize,
    /// issue 415（唯讀觀察）：排定中最早的 `HumanGateExpiry` 時刻加 1（0＝沒有；`Default` 的初值即為沒有）。
    human_gate_timer_at: AtomicU64,
}

#[cfg(feature = "test-fakes")]
#[derive(Default)]
struct ProbeInner {
    data_items: u64,
    op_finished: u64,
    last_rx_dispatched: Option<(u64, u64)>,
    /// 最近處理的 data item 之開始時刻（單調 ns；上限 `PROBE_LOG_MAX`），timer／tick 見證數用。
    data_started: std::collections::VecDeque<u64>,
    log: std::collections::VecDeque<ProbeEntry>,
    pause: Option<ProbePause>,
    after_send_pause: Option<ProbePause>,
}

#[cfg(feature = "test-fakes")]
struct ProbePause {
    label: &'static str,
    entered: Sender<()>,
    resume: Receiver<()>,
}

/// 探針紀錄上限：超過即丟最舊（長跑的 test-fakes daemon 不無限累積；審查 F49）。
#[cfg(feature = "test-fakes")]
pub const PROBE_LOG_MAX: usize = 4096;

/// 單一非 data 事件的延遲紀錄。
#[cfg(feature = "test-fakes")]
#[derive(Clone, Debug)]
pub struct ProbeEntry {
    pub label: &'static str,
    /// 此事件等待期間 actor 處理的 data item 數。
    pub data_while_waiting: u64,
    /// 處理此事件時 data lane 的積壓筆數。
    pub data_backlog: usize,
    /// OD-64：此事件依賴等待開始前已讀入 mailbox 的同 epoch data 筆數（無依賴等待者為 0）。
    pub pre_dependency_data: u64,
}

#[cfg(feature = "test-fakes")]
impl ActorLatencyProbe {
    /// 測試用：暫停下一筆指定標籤事件的 dispatch，回傳進入與繼續通道。
    pub fn pause_before_next(&self, label: &'static str) -> (Receiver<()>, Sender<()>) {
        let (entered_tx, entered_rx) = bounded(1);
        let (resume_tx, resume_rx) = bounded(1);
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).pause = Some(ProbePause {
            label,
            entered: entered_tx,
            resume: resume_rx,
        });
        (entered_rx, resume_tx)
    }

    /// 測試用：暫停下一筆 request 已送入 mailbox、呼叫端開始等待回覆前的交錯點。
    pub fn pause_after_next_send(&self) -> (Receiver<()>, Sender<()>) {
        let (entered_tx, entered_rx) = bounded(1);
        let (resume_tx, resume_rx) = bounded(1);
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.after_send_pause = Some(ProbePause {
            label: "Request",
            entered: entered_tx,
            resume: resume_rx,
        });
        (entered_rx, resume_tx)
    }

    fn pause_after_send(&self) {
        let pause = self
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .after_send_pause
            .take();
        if let Some(pause) = pause {
            let _ = pause.entered.send(());
            // T3：測試刻意停住 actor；放行之前不計入靜止。
            sw_pal::fakes::settle::stall_until_ready("actor 測試暫停", &pause.resume);
            let _ = pause.resume.recv();
        }
    }

    /// 累計處理的 data item 數。
    pub fn data_items(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .data_items
    }

    /// 已完成 dispatch 的最後一筆 UART RX watermark。
    pub fn last_rx_dispatched(&self) -> Option<(u64, u64)> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last_rx_dispatched
    }

    /// actor 已完成分派的 `OpFinished` 事件數。
    pub fn op_finished_count(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .op_finished
    }

    /// 測試用：actor 完成處理的 `HumanTxCompleted` 數，包含該事件產生效果的執行。
    pub fn human_tx_completed_handled(&self) -> u64 {
        self.human_tx_completed_handled.load(Ordering::Acquire)
    }

    /// 測試用（issue 364，唯讀）：actor 計時器清單中排定的 `HumanGateExpiry` 筆數。
    ///
    /// 於 actor 迴圈每一輪開頭（取下一筆事件之前）更新；呼叫端先完成兩次同步請求，即可讀到第一次請求處理後的值。
    /// 已分派的次數見 `entries("HumanGateExpiry")`。
    pub fn human_gate_timers_scheduled(&self) -> usize {
        self.human_gate_timers_scheduled.load(Ordering::Acquire)
    }

    /// 測試用（issue 415，唯讀）：排定中最早的 `HumanGateExpiry` 時刻；更新時點同 [`Self::human_gate_timers_scheduled`]。
    pub fn human_gate_timer_at(&self) -> Option<u64> {
        self.human_gate_timer_at.load(Ordering::Acquire).checked_sub(1)
    }

    /// 指定標籤的紀錄（`Release`、`CancelQueued`、`LeaseExpiry`、`Shutdown`、`WorkerStopped`、`Request`、`Timer`、`Tick`、`Control`）。
    pub fn entries(&self, label: &str) -> Vec<ProbeEntry> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .log
            .iter()
            .filter(|e| e.label == label)
            .cloned()
            .collect()
    }

    fn after_data(&self, started_ns: u64, rx_mark: Option<(u64, u64)>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.data_items += 1;
        if let Some(rx_mark) = rx_mark {
            if g.last_rx_dispatched.is_none_or(|last| last < rx_mark) {
                g.last_rx_dispatched = Some(rx_mark);
            }
        }
        if g.data_started.len() >= PROBE_LOG_MAX {
            g.data_started.pop_front();
        }
        g.data_started.push_back(started_ns);
    }

    fn after_op_finished(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.op_finished = g.op_finished.saturating_add(1);
    }

    /// actor 內部 timer／tick：到期時刻 `due_ns` 之後才開始處理的 data item 數。
    fn data_since(&self, due_ns: u64) -> u64 {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.data_started.iter().filter(|at| **at >= due_ns).count() as u64
    }

    fn before_other(
        &self,
        label: &'static str,
        data_backlog: usize,
        data_while_waiting: u64,
        pre_dependency_data: u64,
    ) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.log.len() >= PROBE_LOG_MAX {
            g.log.pop_front();
        }
        g.log.push_back(ProbeEntry {
            label,
            data_while_waiting,
            data_backlog,
            pre_dependency_data,
        });
    }

    fn pause_before_dispatch(&self, label: &'static str) {
        let pause = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner
                .pause
                .as_ref()
                .is_some_and(|pause| pause.label == label)
            {
                inner.pause.take()
            } else {
                None
            }
        };
        if let Some(pause) = pause {
            let _ = pause.entered.send(());
            // T3：測試刻意停住 actor；放行之前不計入靜止。
            sw_pal::fakes::settle::stall_until_ready("actor 測試暫停", &pause.resume);
            let _ = pause.resume.recv();
        }
    }
}

#[cfg(all(test, feature = "test-fakes"))]
mod probe_tests {
    use super::*;

    #[test]
    fn probe_log_is_bounded_and_keeps_newest() {
        let probe = ActorLatencyProbe::default();
        for _ in 0..PROBE_LOG_MAX + 10 {
            probe.before_other("Tick", 0, 0, 0);
        }
        probe.before_other("Release", 7, 0, 0);
        assert_eq!(probe.entries("Tick").len(), PROBE_LOG_MAX - 1);
        assert_eq!(probe.entries("Release")[0].data_backlog, 7);
    }
}

#[cfg(feature = "test-fakes")]
fn probe_label(item: &MailboxItem) -> Option<&'static str> {
    match item {
        MailboxItem::Data(_) => None,
        MailboxItem::Control(ControlEvent::Request { req, .. }) => Some(match req {
            SessionRequest::Release { .. } | SessionRequest::ReleaseWithAck { .. } => "Release",
            SessionRequest::CancelQueued { .. } => "CancelQueued",
            _ => "Request",
        }),
        MailboxItem::Control(ControlEvent::Timer(ev)) => Some(timer_label(ev)),
        MailboxItem::Control(ControlEvent::Tick | ControlEvent::CheckDeadlines) => Some("Tick"),
        MailboxItem::Control(ControlEvent::AdmissionChanged) => Some("AdmissionChanged"),
        // OD-45：stop_request 的 L1 結構 gate（`at_most_one_data_item_before_control`）；drain_receipt 依 OD-64 為
        // `at_most_pre_dependency_data_plus_one`（見 `ProbeEntry::pre_dependency_data`）。
        MailboxItem::Control(ControlEvent::ShutdownGate { .. }) => Some("ShutdownGate"),
        MailboxItem::Control(ControlEvent::ShutdownFlushWaiters) => Some("ShutdownFlushWaiters"),
        MailboxItem::Control(ControlEvent::Shutdown { .. }) => Some("Shutdown"),
        MailboxItem::Control(ControlEvent::RecoveryStart { .. }) => Some("RecoveryStart"),
        MailboxItem::Control(ControlEvent::WorkerStopped(_)) => Some("WorkerStopped"),
        MailboxItem::Control(ControlEvent::OpFinished { .. }) => Some("OpFinished"),
        MailboxItem::Control(ControlEvent::HumanTxCompleted { .. }) => Some("HumanTxCompleted"),
        #[cfg(feature = "test-fakes")]
        MailboxItem::Control(ControlEvent::ArmPanic { .. }) => Some("ArmPanic"),
        MailboxItem::Control(_) => Some("Control"),
    }
}

#[cfg(feature = "test-fakes")]
fn probe_pause_label(item: &MailboxItem) -> Option<&'static str> {
    match item {
        MailboxItem::Control(ControlEvent::Request {
            req: SessionRequest::Bind { .. } | SessionRequest::BindWithAck { .. } | SessionRequest::BindWithConsoleAck { .. },
            ..
        }) => Some("Bind"),
        MailboxItem::Control(ControlEvent::LoginFinished { .. }) => Some("LoginFinished"),
        _ => probe_label(item),
    }
}

#[cfg(feature = "test-fakes")]
fn timer_label(ev: &TimerEvent) -> &'static str {
    match ev {
        TimerEvent::LeaseExpiry { .. } => "LeaseExpiry",
        TimerEvent::HumanGateExpiry { .. } => "HumanGateExpiry",
        _ => "Timer",
    }
}

impl ActorHandle {
    /// 送出請求並等待回覆；逾時回 `PyErr("internal timeout")`；actor 已停止回 `PyErr("session actor stopped")`。
    pub fn request(&self, req: SessionRequest, timeout: Duration) -> Result<PyDict, PyErr> {
        let deadline = Instant::now() + timeout;
        let (reply, rx) = crossbeam_channel::bounded(1);
        let sender = if matches!(
            &req,
            SessionRequest::Release { .. } | SessionRequest::ReleaseWithAck { .. }
        ) {
            &self.safety
        } else {
            &self.control
        };
        match sender.send_timeout(ControlEvent::Request { req, reply }, timeout) {
            Ok(()) => {}
            Err(crossbeam_channel::SendTimeoutError::Timeout(_)) => {
                return Err(PyErr::value_error("internal timeout"));
            }
            Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => {
                return Err(PyErr::value_error("session actor stopped"));
            }
        }
        #[cfg(feature = "test-fakes")]
        self.probe.pause_after_send();
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(result) => result,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                Err(PyErr::value_error("internal timeout"))
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                Err(self.disconnected_error())
            }
        }
    }
}

impl ActorHandle {
    /// 同 [`ActorHandle::request`]，另附期限確認通道（編排者 2026-11-11 SPEC-GAP 2 裁決）：actor 受理 release／bind
    /// 等待時以 `WaitAck` 告知被等待對象的身分與首次期限（實時）；期限到仍未回覆時，於 safety lane 補送一次帶同一身分的
    /// 通知（`ReleaseDeadlineElapsed`／`BindDeadlineElapsed`；不等其回覆、lane 滿則略過，actor 自己的期限計時器仍在），
    /// 之後繼續等待原請求的回覆直到 `timeout`。Python 的 release／bind 由 RPC 執行緒以實時等待期限
    /// （`origin/main:sw_core/session_manager.py:3117-3124`、`:3192-3204`、`:3695-3710`）。
    pub fn request_with_ack_notice(
        &self,
        build: impl FnOnce(Sender<crate::mailbox::WaitAck>) -> SessionRequest,
        timeout: Duration,
    ) -> Result<PyDict, PyErr> {
        let deadline = Instant::now() + timeout;
        let (ack_tx, ack_rx) = crossbeam_channel::bounded(1);
        let req = build(ack_tx);
        let (reply, rx) = crossbeam_channel::bounded(1);
        let sender = if matches!(
            &req,
            SessionRequest::Release { .. } | SessionRequest::ReleaseWithAck { .. }
        ) {
            &self.safety
        } else {
            &self.control
        };
        match sender.send_timeout(ControlEvent::Request { req, reply }, timeout) {
            Ok(()) => {}
            Err(crossbeam_channel::SendTimeoutError::Timeout(_)) => {
                return Err(PyErr::value_error("internal timeout"));
            }
            Err(crossbeam_channel::SendTimeoutError::Disconnected(_)) => {
                return Err(PyErr::value_error("session actor stopped"));
            }
        }
        #[cfg(feature = "test-fakes")]
        self.probe.pause_after_send();
        // 先等回覆或期限確認（actor 未建立等待即不送確認、處理完請求時丟棄通道）。
        let mut ack = None;
        let mut ack_open = true;
        while ack_open {
            let remaining = deadline.saturating_duration_since(Instant::now());
            crossbeam_channel::select! {
                recv(rx) -> result => {
                    return match result {
                        Ok(result) => result,
                        Err(_) => Err(self.disconnected_error()),
                    };
                }
                recv(ack_rx) -> received => {
                    ack = received.ok();
                    ack_open = false;
                }
                default(remaining) => return Err(PyErr::value_error("internal timeout")),
            }
        }
        if let Some(ack) = ack {
            let (notice_at, notice) = match ack {
                crate::mailbox::WaitAck::Release { stop_id, deadline } => (
                    deadline,
                    SessionRequest::ReleaseDeadlineElapsed { stop_id, deadline },
                ),
                crate::mailbox::WaitAck::Bind { id, deadline } => {
                    (deadline, SessionRequest::BindDeadlineElapsed { id })
                }
            };
            if notice_at < deadline {
                match rx.recv_timeout(notice_at.saturating_duration_since(Instant::now())) {
                    Ok(result) => return result,
                    Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                        return Err(self.disconnected_error());
                    }
                    Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                        let (notice_reply, _notice_rx) = crossbeam_channel::bounded(1);
                        let _ = self.safety.try_send(ControlEvent::Request {
                            req: notice,
                            reply: notice_reply,
                        });
                    }
                }
            }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok(result) => result,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                Err(PyErr::value_error("internal timeout"))
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                Err(self.disconnected_error())
            }
        }
    }

    fn disconnected_error(&self) -> PyErr {
        // 回覆通道斷線而 actor 執行緒正在結束（例如 OD-63 佔位退休後結束，mailbox 內未處理的請求隨之丟棄）：短暫等它結束再
        // 判定，避免把「actor 已停止」誤報為逾時（S2-PAR-wp510r R5，P8-19df186-1）。
        let deadline = Instant::now() + Duration::from_millis(500);
        while !self.join.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        if self.join.is_finished() {
            PyErr::value_error("session actor stopped")
        } else {
            PyErr::value_error("internal timeout")
        }
    }
}

/// 效果執行器（executor 在 actor thread 外的 IO worker 側實作；測試以替身實作）。
pub trait EffectExecutor: Send {
    /// 單次事件的帳本輸入；無帳本的 sans-IO executor 以空帳本回覆。
    fn pending_custody(&self) -> Option<crate::custody::CustodyBarrier> {
        None
    }
    /// actor transition 與實際 HumanTx guard 登記共用的排他線性化 gate。
    fn dispatch_gate(&self) -> Option<Arc<ActorDispatchGate>> {
        None
    }
    /// transition 完成後、任何 effect 執行前，依實際輸出為每個 HumanTx 建立在途 guard。
    fn prepare_effects(&mut self, _effects: &[Effect]) {}
    /// 釋放沒有轉交給 effect 的暫存 guard（例如 event 未產生 HumanTx 或 transition panic）。
    fn finish_event(&mut self) {}
    fn execute(&mut self, e: Effect, tx: &ControlSender, safety: &ControlSender);
    /// S2-PAR-wp510r R1: 效果立即回饋佇列（executor 推回的事件先於下一次 mailbox 收取被處理）。
    ///
    /// 預設實作：沒有保管帳本的 executor 對 `ClaimByIdForRelease`（S2-PAR-wp510r 第 15 項）回空認領（by_id 上沒有其他
    /// 紀錄或在途作業），其餘照 `execute`。manager 的 `ManagerExec` 覆寫並在 manager 鎖內處理帳本。
    fn execute_with_feedback(
        &mut self,
        e: Effect,
        tx: &ControlSender,
        safety: &ControlSender,
        feedback: &mut std::collections::VecDeque<ControlEvent>,
    ) {
        if let Effect::ClaimByIdForRelease { by_id, .. } = e {
            feedback.push_back(ControlEvent::ReleaseClaimed {
                by_id,
                claims: Vec::new(),
            });
            return;
        }
        self.execute(e, tx, safety);
    }
}

/// 建立 session actor 失敗錯誤（DR-9：持鎖建立失敗回傳 Result，取代 expect panic 導致鎖中毒）。
#[derive(Debug)]
pub struct SpawnError(pub std::io::Error);

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "建立 session actor thread 失敗：{}", self.0)
    }
}

impl std::error::Error for SpawnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

#[cfg(feature = "test-fakes")]
static INJECT_ACTOR_SPAWN_FAIL_COUNT: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(feature = "test-fakes")]
static INJECT_ACTOR_SPAWN_FAIL_TARGET: std::sync::Mutex<Option<String>> =
    std::sync::Mutex::new(None);

#[cfg(feature = "test-fakes")]
pub fn inject_actor_spawn_fail(n: usize) {
    INJECT_ACTOR_SPAWN_FAIL_COUNT.store(n, std::sync::atomic::Ordering::SeqCst);
}

#[cfg(feature = "test-fakes")]
pub fn inject_actor_spawn_fail_for(sid: &str) {
    *INJECT_ACTOR_SPAWN_FAIL_TARGET.lock().unwrap() = Some(sid.to_string());
}

#[cfg(feature = "test-fakes")]
pub fn inject_actor_spawn_fail_clear() {
    *INJECT_ACTOR_SPAWN_FAIL_TARGET.lock().unwrap() = None;
    INJECT_ACTOR_SPAWN_FAIL_COUNT.store(0, std::sync::atomic::Ordering::SeqCst);
}

/// 嘗試啟動 actor thread（回傳 Result，呼叫端在 R2 全面切換）。
pub fn try_spawn_actor(
    core: SessionCore,
    mailbox: Mailbox,
    exec: Box<dyn EffectExecutor>,
    clock: Arc<dyn Clock>,
) -> Result<ActorHandle, SpawnError> {
    try_spawn_actor_with_reaper(
        core,
        mailbox,
        exec,
        clock,
        crate::custody::ActorId::allocate(),
        None,
    )
}

/// 支援帶不可變 ActorId 與回收者命令通道的 actor 啟動。
pub fn try_spawn_actor_with_reaper(
    mut core: SessionCore,
    mut mailbox: Mailbox,
    mut exec: Box<dyn EffectExecutor>,
    clock: Arc<dyn Clock>,
    actor: crate::custody::ActorId,
    reaper_cmd: Option<Sender<crate::custody::ReaperCmd>>,
) -> Result<ActorHandle, SpawnError> {
    #[cfg(feature = "test-fakes")]
    {
        let target = INJECT_ACTOR_SPAWN_FAIL_TARGET.lock().unwrap().clone();
        if let Some(target_sid) = target {
            if core.session_id() == target_sid {
                *INJECT_ACTOR_SPAWN_FAIL_TARGET.lock().unwrap() = None;
                return Err(SpawnError(std::io::Error::other(
                    "injected H-actor-spawn-fail",
                )));
            }
        } else {
            let count = INJECT_ACTOR_SPAWN_FAIL_COUNT.load(std::sync::atomic::Ordering::SeqCst);
            if count > 0 {
                INJECT_ACTOR_SPAWN_FAIL_COUNT.store(count - 1, std::sync::atomic::Ordering::SeqCst);
                return Err(SpawnError(std::io::Error::other(
                    "injected H-actor-spawn-fail",
                )));
            }
        }
    }

    let control = mailbox.control_sender();
    let safety = mailbox.safety_sender();
    let data = mailbox.data_sender();
    #[cfg(feature = "test-fakes")]
    let data_observer = mailbox.data_receiver_for_test();
    #[cfg(feature = "test-fakes")]
    let safety_observer = mailbox.safety_receiver_for_test();
    let thread_control = control.clone();
    let thread_safety = safety.clone();
    #[cfg(feature = "test-fakes")]
    let probe = Arc::new(ActorLatencyProbe::default());
    #[cfg(feature = "test-fakes")]
    let thread_probe = probe.clone();
    let com = core
        .session_id()
        .rsplit_once(':')
        .map(|(_, com)| com.to_string())
        .unwrap_or_else(|| core.session_id().to_string());
    mailbox.set_state_changes(core.admission_changes());
    let startup_effects = core.take_startup_effects();
    let list_status = Arc::new(Mutex::new(core.list_status(clock.mono_ns())));
    let thread_list_status = list_status.clone();
    // 測試決定性（二）：actor 是靜止判定的單位；在交出端登記，執行緒啟動之前即算忙。只有停在 mailbox 的阻塞
    // 等待（期限＝最近的 timer／tick）才算閒。
    #[cfg(feature = "test-fakes")]
    let settle_unit = clock
        .settle_tracker()
        .map(|tracker| tracker.unit(format!("actor {com}")));
    let join = std::thread::Builder::new()
        .name(format!("serialwrap-session-{com}"))
        .spawn(move || {
            #[cfg(feature = "test-fakes")]
            let _settle_bound = settle_unit.as_ref().map(sw_pal::fakes::settle::Unit::bind);
            // S2-PAR-wp510r: ExitReclaim 守衛只在 actor 執行緒 closure 內建立
            let _exit_reclaim = reaper_cmd.map(|tx| crate::custody::ExitReclaim::new(actor, tx));

            let mut core = core;
            let mut timers: Vec<(u64, TimerEvent)> = Vec::new();
            let mut immediate_feedback: std::collections::VecDeque<ControlEvent> =
                std::collections::VecDeque::new();
            let mut processed = (0u64, 0u64);
            // C9：已取出、但要等先到的 RX 處理完才分派的事件。data lane 的事件仍是該 lane 的隊首，見 `take_settled_rx`。
            let mut carried: Option<MailboxItem> = None;
            core.arm_first_reprobe(clock.mono_ns());
            let mut next_tick = core.next_tick_deadline(clock.mono_ns());
            let safety_ns = sw_pal::clock::idle_safety_interval().map(|d| d.as_nanos() as u64);
            let mut safety_at = safety_ns.map(|d| clock.mono_ns().saturating_add(d));
            let mut panic_type: Option<&'static str> = None;
            let mut panic_count = 0u8;
            // issue 171（L7）：等級只在 actor 啟動時讀一次，RX／Tick 等每筆事件不再讀。啟用時保存上次已記錄的視圖。
            let mut log_last = crate::daemon_log::enabled(crate::daemon_log::Level::Info)
                .then(|| core.log_view(clock.mono_ns()));

            // 啟動效果在進入 loop 前執行
            for effect in startup_effects {
                exec.execute_with_feedback(
                    effect,
                    &thread_control,
                    &thread_safety,
                    &mut immediate_feedback,
                );
            }

            loop {
                let now = clock.mono_ns();
                core.observe_reprobe_dequeue(now);
                let status = core.list_status(now);
                *thread_list_status.lock().unwrap_or_else(|e| e.into_inner()) = status;
                #[cfg(feature = "test-fakes")]
                thread_probe.human_gate_timers_scheduled.store(
                    timers
                        .iter()
                        .filter(|(_, ev)| matches!(ev, TimerEvent::HumanGateExpiry { .. }))
                        .count(),
                    Ordering::Release,
                );
                #[cfg(feature = "test-fakes")]
                thread_probe.human_gate_timer_at.store(
                    timers
                        .iter()
                        .filter(|(_, ev)| matches!(ev, TimerEvent::HumanGateExpiry { .. }))
                        .map(|(at, _)| *at)
                        .min()
                        .map_or(0, |at| at.saturating_add(1)),
                    Ordering::Release,
                );

                // C9：處理任何非 RX 事件（含到期的 timer、tick）之前，先處理在它之前到達而仍保留的 RX。
                let due = carried.is_some()
                    || !immediate_feedback.is_empty()
                    || timers.iter().any(|(at, _)| *at <= now)
                    || next_tick.is_some_and(|at| now >= at)
                    || safety_at.is_some_and(|at| now >= at);
                let held = if due { take_settled_rx(&core, &mut mailbox, &mut carried, processed) } else { None };

                // 立即回饋佇列最高優先級處理
                if held.is_some() {
                    // 直接到下方以 RX 分派。
                } else if let Some(event) = immediate_feedback.pop_front() {
                    if dispatch(
                        &mut core,
                        MailboxItem::Control(event),
                        now,
                        &thread_control,
                        &thread_safety,
                        &clock,
                        &mut exec,
                        &mut timers,
                        &mut processed,
                        &mut panic_type,
                        &mut panic_count,
                        &mut immediate_feedback,
                        &mut log_last,
                    ) {
                        break;
                    }
                    next_tick = core.next_tick_deadline(now);
                    continue;
                }

                if let Some(index) = timers.iter().position(|(at, _)| *at <= now).filter(|_| held.is_none()) {
                    let (_due, event) = timers.remove(index);
                    // 測試決定性（二）步驟 1：延遲注入點（test-fakes；未設定 `SERIALWRAP_TEST_SETTLE_DELAY_MS` 時為空操作）。
                    #[cfg(feature = "test-fakes")]
                    sw_pal::fakes::settle::delay(sw_pal::fakes::settle::DelayPoint::Actor);
                    #[cfg(feature = "test-fakes")]
                    thread_probe.before_other(
                        timer_label(&event),
                        mailbox.data_backlog(),
                        thread_probe.data_since(_due),
                        0,
                    );
                    if dispatch(
                        &mut core,
                        MailboxItem::Control(ControlEvent::Timer(event)),
                        now,
                        &thread_control,
                        &thread_safety,
                        &clock,
                        &mut exec,
                        &mut timers,
                        &mut processed,
                        &mut panic_type,
                        &mut panic_count,
                        &mut immediate_feedback,
                        &mut log_last,
                    ) {
                        break;
                    }
                    next_tick = core.next_tick_deadline(now);
                    continue;
                }
                if held.is_none()
                    && (next_tick.is_some_and(|at| now >= at) || safety_at.is_some_and(|at| now >= at))
                {
                    #[cfg(feature = "test-fakes")]
                    sw_pal::fakes::settle::delay(sw_pal::fakes::settle::DelayPoint::Actor);
                    #[cfg(feature = "test-fakes")]
                    let tick_due = next_tick.or(safety_at).unwrap_or(now);
                    if safety_at.is_some_and(|at| now >= at) {
                        // 同時到期的正常期限先處理，不把真正期限誤報成保底救援。
                        check_idle_safety(&core, now, next_tick.is_some_and(|at| now >= at));
                        safety_at = safety_ns.map(|d| now.saturating_add(d));
                    }
                    #[cfg(feature = "test-fakes")]
                    thread_probe.before_other(
                        "Tick",
                        mailbox.data_backlog(),
                        thread_probe.data_since(tick_due),
                        0,
                    );
                    if dispatch(
                        &mut core,
                        MailboxItem::Control(ControlEvent::CheckDeadlines),
                        now,
                        &thread_control,
                        &thread_safety,
                        &clock,
                        &mut exec,
                        &mut timers,
                        &mut processed,
                        &mut panic_type,
                        &mut panic_count,
                        &mut immediate_feedback,
                        &mut log_last,
                    ) {
                        break;
                    }
                    next_tick = core.next_tick_deadline(now);
                    continue;
                }

                let item = if let Some(item) = held.or_else(|| carried.take()) {
                    item
                } else {
                    let deadline = timers.iter().map(|(at, _)| *at)
                        .chain(next_tick).chain(safety_at).min();
                    // 前面的事件與效果都已完成；停下來等待期間才可合併 RX。
                    core.permit_rx_hold(processed);
                    let Some(item) =
                        mailbox.recv_next(processed, core.generations().conn_epoch, deadline, &*clock)
                    else {
                        continue;
                    };
                    match item {
                        MailboxItem::Data(DataEvent::UartRxChunk { .. } | DataEvent::UartRxMerged { .. }) => item,
                        item => {
                            carried = Some(item);
                            let first = take_settled_rx(&core, &mut mailbox, &mut carried, processed);
                            let Some(item) = first.or_else(|| carried.take()) else { continue };
                            item
                        }
                    }
                };
                core.observe_reprobe_dequeue(clock.mono_ns());
                #[cfg(feature = "test-fakes")]
                if let MailboxItem::Control(ControlEvent::TestHumanLaneSnapshot { reply }) = &item {
                    let lane = core.human_tx_lane_snapshot_for_test();
                    let snapshot = crate::mailbox::HumanLaneSnapshot {
                        mailbox_empty: !mailbox.has_pending_for_test(),
                        backlog_empty: lane.0,
                        lane_in_flight_empty: lane.1,
                    };
                    let _ = reply.try_send(snapshot);
                    continue;
                }
                #[cfg(feature = "test-fakes")]
                if let MailboxItem::Control(ControlEvent::TestHumanLaneSeed {
                    first,
                    backlog,
                    reply,
                }) = &item
                {
                    let seeded = core.seed_human_lane_for_test(first.clone(), backlog.clone());
                    if let Some(effects) = seeded {
                        exec.prepare_effects(&effects);
                        for effect in effects {
                            exec.execute_with_feedback(
                                effect,
                                &thread_control,
                                &thread_safety,
                                &mut immediate_feedback,
                            );
                        }
                        let _ = reply.try_send(true);
                    } else {
                        let _ = reply.try_send(false);
                    }
                    continue;
                }
                #[cfg(feature = "test-fakes")]
                if let MailboxItem::Control(ControlEvent::ArmPanic { count }) = &item {
                    core.arm_panic_on_next_events(*count);
                    continue;
                }
                #[cfg(feature = "test-fakes")]
                let label = probe_label(&item);
                #[cfg(feature = "test-fakes")]
                let is_op_finished =
                    matches!(&item, MailboxItem::Control(ControlEvent::OpFinished { .. }));
                #[cfg(feature = "test-fakes")]
                let is_human_tx_completed =
                    matches!(&item, MailboxItem::Control(ControlEvent::HumanTxCompleted { .. }));
                #[cfg(feature = "test-fakes")]
                let pause_label = probe_pause_label(&item);
                #[cfg(feature = "test-fakes")]
                let data_started = clock.mono_ns();
                #[cfg(feature = "test-fakes")]
                if let Some(label) = label {
                    let witness = mailbox.take_control_witness().unwrap_or(0);
                    let pre = mailbox.take_control_pre_dependency_data().unwrap_or(0);
                    thread_probe.before_other(label, mailbox.data_backlog(), witness, pre);
                }
                #[cfg(feature = "test-fakes")]
                if let Some(label) = pause_label {
                    if label == "Bind" {
                        thread_probe.pause_before_dispatch("Request");
                    }
                    thread_probe.pause_before_dispatch(label);
                }
                #[cfg(feature = "test-fakes")]
                sw_pal::fakes::settle::delay(sw_pal::fakes::settle::DelayPoint::Actor);
                let data_mark = match &item {
                    MailboxItem::Data(
                        DataEvent::UartRxChunk { epoch, rx_seq, .. }
                        | DataEvent::UartRxMerged { epoch, rx_seq, .. },
                    ) => Some((*epoch, *rx_seq)),
                    _ => None,
                };
                let done = dispatch(
                    &mut core,
                    item,
                    clock.mono_ns(),
                    &thread_control,
                    &thread_safety,
                    &clock,
                    &mut exec,
                    &mut timers,
                    &mut processed,
                    &mut panic_type,
                    &mut panic_count,
                    &mut immediate_feedback,
                    &mut log_last,
                );
                next_tick = core.next_tick_deadline(now);
                #[cfg(feature = "test-fakes")]
                if is_op_finished {
                    thread_probe.after_op_finished();
                }
                #[cfg(feature = "test-fakes")]
                if is_human_tx_completed {
                    thread_probe
                        .human_tx_completed_handled
                        .fetch_add(1, Ordering::AcqRel);
                }
                if let Some(mark) = data_mark {
                    // 依賴事件只會在 current epoch 時判定；保留舊 epoch 的 dispatch watermark，
                    // 讓 OD-69 drain barrier 在 release 已清除 conn_epoch 後仍能確認 reader RX 已處理。
                    processed = processed.max(mark);
                }
                #[cfg(feature = "test-fakes")]
                if label.is_none() {
                    thread_probe.after_data(data_started, data_mark);
                }
                if done {
                    break;
                }
            }
            *thread_list_status.lock().unwrap_or_else(|e| e.into_inner()) = core.list_status(clock.mono_ns());
            if core.retired() {
                // S2-PAR-wp510r R5（設計 §3.1.3 `retired`）：退休的佔位 actor 結束前回覆已排入的請求（SESSION_NOT_FOUND）。
                for event in mailbox.drain_control_for_exit() {
                    let _ = dispatch(
                        &mut core,
                        MailboxItem::Control(event),
                        clock.mono_ns(),
                        &thread_control,
                        &thread_safety,
                        &clock,
                        &mut exec,
                        &mut timers,
                        &mut processed,
                        &mut panic_type,
                        &mut panic_count,
                        &mut immediate_feedback,
                        &mut log_last,
                    );
                }
            }
        })
        .map_err(SpawnError)?;

    Ok(ActorHandle {
        list_status,
        control,
        safety,
        data,
        join,
        #[cfg(feature = "test-fakes")]
        probe,
        #[cfg(feature = "test-fakes")]
        data_observer,
        #[cfg(feature = "test-fakes")]
        safety_observer,
    })
}

/// 啟動 actor thread。
/// 正式保底照常推進；測試把同一項漏喚醒診斷視為失敗。
pub(crate) fn check_idle_safety(core: &SessionCore, now: u64, deadline_due: bool) {
    if !deadline_due && core.idle_work_overdue(now) {
        crate::daemon_log::line(crate::daemon_log::Level::Debug,
            "閒置保底發現逾期工作（J25）：期限喚醒遺漏");
        #[cfg(feature = "test-fakes")]
        panic!("J25：保底不得補救遺漏的工作");
    }
}

pub fn spawn_actor(
    core: SessionCore,
    mailbox: Mailbox,
    exec: Box<dyn EffectExecutor>,
    clock: Arc<dyn Clock>,
) -> ActorHandle {
    try_spawn_actor(core, mailbox, exec, clock).expect("建立 session actor thread")
}

/// C9：收回合併許可，取出要在 `carried` 之前分派的下一個事件；沒有就回 `None`。
///
/// 同一條 data lane 的事件一律照進入的順序分派（final-bugs3 P1）：
/// - 還沒進 lane 的 RX（保留中，或 lane 已滿而在等空位）直接先分派。這種 RX 只在先前的 RX 都已處理時才會有
///   （`HoldState::permits`），RX 之間不會顛倒。
/// - 合併 RX 已在 lane 時，照 lane 的順序逐筆分派到它為止。`carried` 若是已取出的 data 事件，它就是隊首。
/// - `carried` 是 console 連上、隊首是同一個 console 的事件時，連上先分派，隊首改為留置。
fn take_settled_rx(
    core: &SessionCore,
    mailbox: &mut Mailbox,
    carried: &mut Option<MailboxItem>,
    processed: (u64, u64),
) -> Option<MailboxItem> {
    let settled = core.settle_held_rx();
    if let Some(event) = settled.event {
        return Some(MailboxItem::Data(event));
    }
    // 只看目前這次連線送進 data lane 的；前一次連線的序號不得讓其他 data 提前處理。
    let behind = core.generations().conn_epoch == Some(settled.lane.0) && processed < settled.lane;
    if !behind {
        return None;
    }
    if matches!(carried, Some(MailboxItem::Data(_))) {
        return carried.take();
    }
    let next = mailbox.try_take_data()?;
    let own_input = match (&*carried, &next) {
        (
            Some(MailboxItem::Control(ControlEvent::ConsoleConnected { client_id: opened, .. })),
            MailboxItem::Data(
                DataEvent::ConsoleInputBytes { client_id, .. } | DataEvent::ConsoleDisconnected { client_id, .. },
            ),
        ) => client_id == opened,
        _ => false,
    };
    if own_input {
        return carried.replace(next);
    }
    Some(next)
}

#[allow(clippy::too_many_arguments)]
fn dispatch(
    core: &mut SessionCore,
    item: MailboxItem,
    now: u64,
    control: &ControlSender,
    safety: &ControlSender,
    clock: &Arc<dyn Clock>,
    exec: &mut Box<dyn EffectExecutor>,
    timers: &mut Vec<(u64, TimerEvent)>,
    _processed: &mut (u64, u64),
    panic_type: &mut Option<&'static str>,
    panic_count: &mut u8,
    feedback: &mut std::collections::VecDeque<ControlEvent>,
    log_last: &mut Option<crate::daemon_log::SessionLogView>,
) -> bool {
    #[cfg(feature = "test-fakes")]
    let data_barrier_reply = match &item {
        MailboxItem::Data(DataEvent::TestBarrier { reply }) => Some(reply.clone()),
        _ => None,
    };
    let (reply, event_name) = match &item {
        MailboxItem::Control(ControlEvent::Request { reply, .. })
        | MailboxItem::Control(ControlEvent::ShutdownGate { reply })
        | MailboxItem::Control(ControlEvent::Shutdown { reply }) => {
            (Some(reply.clone()), "Request")
        }
        MailboxItem::Control(ControlEvent::ShutdownFlushWaiters) => {
            (None, "ShutdownFlushWaiters")
        }
        MailboxItem::Control(ControlEvent::RecoveryStart { .. }) => (None, "RecoveryStart"),
        MailboxItem::Control(ControlEvent::ConsoleConnected { .. }) => (None, "ConsoleConnected"),
        MailboxItem::Control(ControlEvent::ConsoleScan { .. }) => (None, "ConsoleScan"),
        MailboxItem::Control(ControlEvent::HumanTxCompleted { .. }) => (None, "HumanTxCompleted"),
        #[cfg(feature = "test-fakes")]
        MailboxItem::Control(ControlEvent::TestHumanLaneSnapshot { .. }) => {
            (None, "TestHumanLaneSnapshot")
        }
        #[cfg(feature = "test-fakes")]
        MailboxItem::Control(ControlEvent::TestHumanLaneSeed { .. }) => {
            (None, "TestHumanLaneSeed")
        }
        MailboxItem::Control(ControlEvent::DeviceAttached { .. }) => (None, "DeviceAttached"),
        MailboxItem::Control(ControlEvent::DevicePresent { .. }) => (None, "DevicePresent"),
        MailboxItem::Control(ControlEvent::DeviceAttachedRetry { .. }) => {
            (None, "DeviceAttachedRetry")
        }
        MailboxItem::Control(ControlEvent::DeviceDetached { .. }) => (None, "DeviceDetached"),
        MailboxItem::Control(ControlEvent::DeviceMissing) => (None, "DeviceMissing"),
        MailboxItem::Control(ControlEvent::EvictCapture { .. }) => (None, "EvictCapture"),
        MailboxItem::Control(ControlEvent::ConsoleCountChanged { .. }) => {
            (None, "ConsoleCountChanged")
        }
        MailboxItem::Control(ControlEvent::BridgeOpened { .. }) => (None, "BridgeOpened"),
        MailboxItem::Control(ControlEvent::UartIoError { .. }) => (None, "UartIoError"),
        MailboxItem::Control(ControlEvent::UartTxCompleted { .. }) => (None, "UartTxCompleted"),
        MailboxItem::Control(ControlEvent::DrainDataBarrier { .. }) => (None, "DrainDataBarrier"),
        MailboxItem::Control(ControlEvent::WorkerStopped(_)) => (None, "WorkerStopped"),
        MailboxItem::Control(ControlEvent::WorkerDrainTimeout { .. }) => {
            (None, "WorkerDrainTimeout")
        }
        MailboxItem::Control(ControlEvent::OpFinished { .. }) => (None, "OpFinished"),
        MailboxItem::Control(ControlEvent::LoginFinished { .. }) => (None, "LoginFinished"),
        MailboxItem::Control(ControlEvent::Timer(_)) => (None, "Timer"),
        MailboxItem::Control(ControlEvent::StateCommitted { .. }) => (None, "StateCommitted"),
        MailboxItem::Control(ControlEvent::SessionEventDelivered { .. }) => (None, "SessionEventDelivered"),
        MailboxItem::Control(ControlEvent::Tick | ControlEvent::CheckDeadlines) => (None, "Tick"),
        MailboxItem::Control(ControlEvent::AdmissionChanged) => (None, "AdmissionChanged"),
        // P8 Task 8：flash 事件的 `FlashReply` 隨事件移入 core；panic 時被丟棄，呼叫端以通道斷線收斂。
        MailboxItem::Control(ControlEvent::FlashSyncProbeStart { .. }) => {
            (None, "FlashSyncProbeStart")
        }
        MailboxItem::Control(ControlEvent::FlashProbeReleased { .. }) => {
            (None, "FlashProbeReleased")
        }
        MailboxItem::Control(ControlEvent::FlashSyncMatched { .. }) => (None, "FlashSyncMatched"),
        MailboxItem::Control(ControlEvent::FlashHolderGone { .. }) => (None, "FlashHolderGone"),
        MailboxItem::Control(ControlEvent::CustodyClaimed { .. }) => (None, "CustodyClaimed"),
        MailboxItem::Control(ControlEvent::ReleaseClaimed { .. }) => (None, "ReleaseClaimed"),
        MailboxItem::Control(ControlEvent::CustodyTerminal { .. }) => (None, "CustodyTerminal"),
        MailboxItem::Control(ControlEvent::CustodyOffer { .. }) => (None, "CustodyOffer"),
        MailboxItem::Control(ControlEvent::PlaceholderOpened { .. }) => (None, "PlaceholderOpened"),
        MailboxItem::Control(ControlEvent::HandoffWorkerPrepared { .. }) => {
            (None, "HandoffWorkerPrepared")
        }
        MailboxItem::Control(ControlEvent::RetireResult { .. }) => (None, "RetireResult"),
        #[cfg(feature = "test-fakes")]
        MailboxItem::Control(ControlEvent::ArmPanic { .. }) => (None, "ArmPanic"),
        MailboxItem::Data(_) => (None, "Data"),
    };

    // issue 171（L4）：INFO 啟用時先比對上次已記錄的視圖（抓到兩次事件之間自然到期的閘門），分派後再比對一次；
    // 未啟用不取視圖。
    if let Some(last) = log_last {
        core.log_view_changes(last, event_name, now);
    }
    let dispatch_gate = exec.dispatch_gate();
    let dispatch_guard = dispatch_gate.map(|gate| gate.enter_actor_dispatch());
    let result = catch_unwind(AssertUnwindSafe(|| {
        // 只在可能開埠、交還或結算資源的事件讀帳本；RX／Tick 不可因查詢 manager 鎖而堵住唯讀 RPC。
        let observes_custody = match &item {
            MailboxItem::Control(ControlEvent::Request {
                req: SessionRequest::GetState | SessionRequest::Activity,
                ..
            }) => false,
            #[cfg(feature = "test-fakes")]
            MailboxItem::Control(ControlEvent::Request {
                req: SessionRequest::RetiredDrainsForTest,
                ..
            }) => false,
            MailboxItem::Control(
                ControlEvent::Request { .. }
                | ControlEvent::DeviceAttached { .. }
                | ControlEvent::DeviceAttachedRetry { .. }
                | ControlEvent::DeviceDetached { .. }
                | ControlEvent::DeviceMissing
                | ControlEvent::BridgeOpened { .. }
                | ControlEvent::UartIoError { .. }
                | ControlEvent::WorkerStopped(_)
                | ControlEvent::WorkerDrainTimeout { .. }
                | ControlEvent::StateCommitted { .. }
                | ControlEvent::Shutdown { .. }
                | ControlEvent::CustodyClaimed { .. }
                | ControlEvent::ReleaseClaimed { .. }
                | ControlEvent::CustodyTerminal { .. }
                | ControlEvent::CustodyOffer { .. }
                | ControlEvent::PlaceholderOpened { .. }
                | ControlEvent::HandoffWorkerPrepared { .. }
                | ControlEvent::RetireResult { .. },
            ) => true,
            MailboxItem::Control(ControlEvent::Timer(
                TimerEvent::CustodyPoll
                | TimerEvent::DrainTimeout { .. }
                | TimerEvent::BindWaitTimeout { .. }
                | TimerEvent::BindStallSettle { .. },
            )) => true,
            #[cfg(feature = "test-fakes")]
            MailboxItem::Data(DataEvent::TestBarrier { .. }) => false,
            MailboxItem::Data(
                DataEvent::UartRxChunk { .. }
                | DataEvent::UartRxMerged { .. }
                | DataEvent::ConsoleInputBytes { .. }
                | DataEvent::ConsoleDisconnected { .. }
                | DataEvent::ConsoleInputBarrier { .. },
            )
            | MailboxItem::Control(
                ControlEvent::EvictCapture { .. }
                | ControlEvent::DevicePresent { .. }
                | ControlEvent::ConsoleCountChanged { .. }
                | ControlEvent::UartTxCompleted { .. }
                | ControlEvent::DrainDataBarrier { .. }
                | ControlEvent::OpFinished { .. }
                | ControlEvent::LoginFinished { .. }
                | ControlEvent::SessionEventDelivered { .. }
                | ControlEvent::Tick
                | ControlEvent::CheckDeadlines
                | ControlEvent::AdmissionChanged
                | ControlEvent::ShutdownGate { .. }
                | ControlEvent::ShutdownFlushWaiters
                | ControlEvent::RecoveryStart { .. }
                | ControlEvent::ConsoleConnected { .. }
                | ControlEvent::ConsoleScan { .. }
                | ControlEvent::HumanTxCompleted { .. }
                | ControlEvent::FlashSyncProbeStart { .. }
                | ControlEvent::FlashProbeReleased { .. }
                | ControlEvent::FlashSyncMatched { .. }
                | ControlEvent::FlashHolderGone { .. }
                | ControlEvent::Timer(
                    TimerEvent::BootQuietExpired { .. }
                    | TimerEvent::LeaseExpiry { .. }
                    | TimerEvent::ForceRecoverPoll { .. }
                    | TimerEvent::HumanGateExpiry { .. }
                    | TimerEvent::OrphanInputExpiry { .. },
                ),
            ) => false,
            #[cfg(feature = "test-fakes")]
            MailboxItem::Control(
                ControlEvent::TestHumanLaneSnapshot { .. }
                | ControlEvent::TestHumanLaneSeed { .. },
            ) => false,
            #[cfg(feature = "test-fakes")]
            MailboxItem::Control(ControlEvent::ArmPanic { .. }) => false,
        };
        let observation = observes_custody.then(|| exec.pending_custody()).flatten();
        core.on_event_with_custody(item, now, observation)
    }));
    let mut dispatch_effects = Vec::new();
    let mut panic_reply = None;
    match result {
        Ok(effects) => {
            *panic_type = None;
            *panic_count = 0;
            dispatch_effects = effects.0;
        }
        Err(payload) => {
            let message = payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| {
                    payload
                        .downcast_ref::<&'static str>()
                        .map(|s| (*s).to_string())
                })
                .unwrap_or_else(|| "unknown panic".to_string());
            if *panic_type == Some(event_name) {
                *panic_count = panic_count.saturating_add(1);
            } else {
                *panic_type = Some(event_name);
                *panic_count = 1;
            }
            if let Some(reply) = reply {
                panic_reply = Some((reply, message.clone()));
            }
            let com = core
                .session_id()
                .rsplit_once(':')
                .map(|(_, com)| com)
                .unwrap_or(core.session_id());
            dispatch_effects.push(Effect::Warn(format!(
                "session actor 事件處理例外（com={com}），略過此事件"
            )));
            if *panic_count >= 3 {
                let effects =
                    core.begin_stop(crate::drain::StopKind::IoError, None, clock.mono_ns());
                dispatch_effects.extend(effects.0);
                *panic_count = 0;
                *panic_type = None;
            }
        }
    }
    if let Some(last) = log_last {
        core.log_view_changes(last, event_name, now);
    }
    // 守衛的登記只取自已完成的狀態轉移輸出；`dispatch_guard` 仍佔住這一步，
    // 逾時判定因此觀察不到 dispatch 做到一半的狀態。
    exec.prepare_effects(&dispatch_effects);
    drop(dispatch_guard);
    if let Some((reply, message)) = panic_reply {
        let _ = reply.try_send(Err(PyErr::value_error(format!("internal error: {message}"))));
    }
    for effect in dispatch_effects {
        if let Effect::Schedule { at, ev } = effect {
            timers.push((at, ev));
        } else {
            exec.execute_with_feedback(effect, control, safety, feedback);
        }
    }
    // issue 364 R9（審查 F03）：人機仲裁閘門的到期計時以 core 目前應排定的時刻取代清單中既有的
    // `HumanGateExpiry`；期限延後不累積舊計時，最後一筆等待結束（取消、開閘、到期、世代改變、recover、停機）時撤銷。
    if let Some(desired) = core.take_human_gate_timer_update() {
        timers.retain(|(_, ev)| !matches!(ev, TimerEvent::HumanGateExpiry { .. }));
        if let Some(at) = desired {
            timers.push((at, TimerEvent::HumanGateExpiry { at }));
        }
    }
    // issue 355（O6、O9）：孤兒輸入的到期計時同樣以取代方式維護；沒有孤兒輸入時清單中不會有 `OrphanInputExpiry`。
    if let Some(desired) = core.take_orphan_input_timer_update() {
        timers.retain(|(_, ev)| !matches!(ev, TimerEvent::OrphanInputExpiry { .. }));
        if let Some(at) = desired {
            timers.push((at, TimerEvent::OrphanInputExpiry { at }));
        }
    }
    #[cfg(feature = "test-fakes")]
    if let Some(reply) = data_barrier_reply {
        let _ = reply.try_send(());
    }
    exec.finish_event();
    core.shutdown_complete()
}
