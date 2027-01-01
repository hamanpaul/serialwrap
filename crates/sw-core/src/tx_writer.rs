//! P5-T9：TxWriter＋Fence（送出前檢查、BC-03 三態、SC-07）。
//!
//! `EvidenceGap` 為 Task 12 的型別，因 `TxOpLedger` 先需要而定義於此。

use std::cell::Cell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError};
use std::thread::JoinHandle;

use crossbeam_channel::{Receiver, Sender};
use indexmap::IndexMap;
use sw_pal::traits::Clock;
use sw_pal::{
    CancelToken, PalError, PalErrorKind, SerialWriter, SubmitGate, SubmitRevoked, SubmitStep,
    TxOutcome, TxResult,
};
use sw_proto::pyjson::{PyDict, PyInt, PyValue};

use crate::mailbox::{ControlEvent, ControlSender};
use crate::uart_bridge::{RunCancel, RxShared};
use crate::wal::{WalAppend, WalAppendReq, WalHealthSink, WalWriter};

/// 未結算 op 上限；滿時新 op 一律不提交（見 saturation）。
pub const TX_LEDGER_LIVE_MAX: usize = 256;
/// 已結算 op 遺留的 WAL 證據缺口上限；溢位合併最舊者進 gaps_overflow。
pub const TX_LEDGER_UNRESOLVED_GAPS_MAX: usize = 256;
/// 單一 op 的 wal_gaps 上限；溢位合併進該 op 的 wal_gaps_overflow。
pub const TX_OP_WAL_GAPS_MAX: usize = 16;
/// settle channel 容量。
pub const TX_SETTLE_QUEUE_MAX: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct OpId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TxClass {
    Flash,
    FlashProbe,
    LeaseOwner,
    HumanRaw,
    HumanReplay,
    LoginProbe,
    ReadyReconfirm,
    Command,
    /// 可信 human 的命令行（Python `human_line`，OD-74／DF-02）：只由 `SubmitReq::is_trusted_human()` 選用；
    /// 不受 quiet／reconfirm 擋，frozen、epoch、cancelled、flash 等共同檢查照常（`uart_io.py:621-670`）。
    HumanLine,
    FileTransfer,
    SystemRecoverKey,
    SelfTestProbe,
    InteractiveOpenCmd,
    /// Human console 透過 `mode=interactive` 開互動程式時的首筆 TX。
    HumanInteractiveOpen,
}

#[derive(Clone, Debug)]
pub struct TxPermit {
    pub op_id: OpId,
    pub epoch: u64,
    pub owner_gen: u64,
    pub fsm_gen: u64,
    pub class: TxClass,
    pub source: String,
    pub cmd_id: Option<String>,
    pub log: bool,
    /// human console 在 actor 接收當下完成的密碼判定；writer 只套用，不重新分類。
    pub secret_tx: Option<SecretTx>,
    /// P6 增補 #3（07 D-03）：只有 HumanRaw／HumanReplay 為 `Some`（擷取當下的 `input_epoch`），06 既有建構點一律 `None`。
    pub input_epoch: Option<u64>,
    /// P6 增補 #3（07 D-22）：只有 HumanReplay 為 `Some(hold_id)`，其餘一律 `None`。
    pub replay_hold: Option<u64>,
    /// P8 Task 8（09 計畫 Fence 規則表）：只有 `FlashProbe` 為 `Some(probe_id)`（認線 probe 的身分，不以 `op_id` 代替），
    /// 其餘一律 `None`；`Fence::admit` 只在 `flash_mode == Probe(probe_id)` 時放行該 probe 的 TX。
    pub probe_id: Option<u64>,
}

/// human console 密碼輸入的單次判定、稽核與回顯遮罩指示。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecretTx {
    /// TX WAL 從此 byte 起記錄；UART 寫入仍使用完整 payload。
    pub log_skip_prefix: usize,
    /// 非空時寫入一筆 `secret_tx` 長度 META。
    pub meta_len: Option<usize>,
    /// 開始新的人類 secret echo matcher。
    pub echo_start: bool,
    /// 本 job 前 matcher 已收到的 secret 長度，供部分 TX 回滾期望內容。
    pub echo_prior_len: usize,
    /// 開始 matcher 時，前一個已確認 TX job 的同一輸入行內容。
    pub echo_seed: Vec<u8>,
    /// 本行已結束，停止擴充 matcher。
    pub echo_finish: bool,
    /// actor 接收當下的密碼窗口判定；後續 backlog、lease 與 writer 不得改寫。
    pub(crate) window_snapshot: Option<HumanTxWindowSnapshot>,
    /// raw actor 輸入當下分類出的 secret WAL 範圍與首個行終止符位置。
    pub(crate) window_secret_range: Option<HumanSecretRange>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct HumanSecretRange {
    /// 從 payload 開始要省略 TX WAL 並寫入 secret 長度 META 的 byte 數。
    pub(crate) secret_len: usize,
    /// 首個行終止符（含終止符）的結束 offset；無終止符時為 None。
    pub(crate) line_end: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HumanTxWindowSnapshot {
    generation: Option<u64>,
}

impl HumanTxWindowSnapshot {
    pub(crate) fn new(generation: Option<u64>) -> Self {
        Self { generation }
    }

    pub(crate) fn generation(self) -> Option<u64> {
        self.generation
    }
}

impl SecretTx {
    pub(crate) fn from_human_window(snapshot: HumanTxWindowSnapshot) -> Self {
        Self {
            window_snapshot: Some(snapshot),
            ..Self::default()
        }
    }

    /// `test-fakes`：接收當下是否處於 human 密碼窗口（line 命令據此整行遮罩）。
    #[cfg(feature = "test-fakes")]
    pub fn window_active_for_test(&self) -> bool {
        self.window_snapshot
            .and_then(|snapshot| snapshot.generation())
            .is_some()
    }

    /// `test-fakes`：從開頭算起不寫進 TX WAL 的 byte 數。
    #[cfg(feature = "test-fakes")]
    pub fn masked_len_for_test(&self) -> usize {
        self.window_secret_range.map_or(0, |range| range.secret_len)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlashMode {
    Off,
    Probe(u64),
    Flashing,
}

#[derive(Debug)]
pub struct InFlight {
    pub op_id: OpId,
    /// 已知交給 OS 的 byte 數；`Pending` 未提供長度時以 0 表示未知。
    pub len: usize,
}

#[derive(Debug)]
pub struct FenceState {
    pub active_epoch: Option<u64>,
    pub owner_gen: u64,
    pub fsm_gen: u64,
    pub frozen: bool,
    pub quiet_active: bool,
    /// P7 Task 4／7（08 §0.6）：quiet arm 不擋自動登入 probe（console unlock profile：Python `_boot_quiet_blocks_probe`
    /// 為假）。計畫的 `auto_probe_blocked == quiet_active && !probe_quiet_exempt`；只影響 LoginProbe／ReadyReconfirm。
    pub probe_quiet_exempt: bool,
    pub reconfirm_pending: bool,
    pub flash_mode: FlashMode,
    pub wal_unhealthy: bool,
    pub cancelled: CancelledOps,
    pub in_flight: Option<InFlight>,
    /// P6 增補 #4（07 D-03）：human admission 關閉（前景操作期間）；HumanRaw 被擋為 `HumanAdmissionClosed`。
    pub human_admission_blocked: bool,
    /// P6 增補 #4（07 D-02）：與 `Generations.input_epoch` 同一次 `Fence::with` 內更新。
    pub input_epoch: u64,
    /// P6 增補 #4（07 D-22）：目前有效的回放授權（`ReplayHold.hold_id`）。
    pub replay_auth: Option<u64>,
    /// P7 Task 16-wire：SessionCore 發布的 `foreground_busy`（`BridgeQueries::active_cmd_id_for` 不經 actor mailbox 讀取）。
    pub foreground_busy: bool,
    /// Self-test 的獨立提交授權；只有持有該 op 身分與世代的 probe 可通過 Fence。
    pub self_test_probe_owner: Option<OpId>,
    /// 前景 reboot 命令的 op（#55）：其 Command TX 已提交（confirmed>0）或結果不明時，TxWriter 在記錄結果的同一次
    /// `Fence::with` 內設 `quiet_active`／`reconfirm_pending` 並清除本欄——對齊 Python `_handle_reboot_command` 在
    /// `_write_lock` 內 arm，下一個 TX job 的出列檢查前 quiet 已生效（審查 F14）。actor 之後只同步 `QuietState`／世代。
    pub reboot_arm_op: Option<OpId>,
    /// P8 Task 8：manager 的 flash-critical 標記（`collect_flash_candidates_and_mark`，#83 RACE-2 final）。不影響
    /// `admit`；actor 據此在 probe 前的臨界窗口也擋 destructive 操作、不讓 passthrough 安靜升 READY（Python
    /// `_flash_busy_locked`）。只由 manager 在其 `Inner` 鎖內寫入。
    pub flash_critical: bool,
    /// 目前 bridge 的 profile 是否為 passthrough（WP5-3 第 4 項；SC-35、裁決 s2 D2）：`adopt_opened_bridge` 每次
    /// adopt 明確覆寫，預設 false。Python `agent_gate_active()`（`session_manager.py:814-826`）對 passthrough 固定回
    /// False，`_push_tx_gate()`（`:778-785`）以此發布 bridge 的 `_gate_quiet`——故只豁免 `Command` 的
    /// quiet／reconfirm；`quiet_active`／`reconfirm_pending` 與 reboot arming 照記，其他類別與共同拒絕不受影響。
    pub bridge_passthrough: bool,
    /// P8 Task 14：SC-11 交接停止的 TX 凍結（Python `UARTBridge.freeze_tx`）。與 drain 的 `frozen` 分開記錄：交接
    /// 未成立（TX fence 逾時）時只撤銷本旗標，不動 shutdown／drain 建立的 `frozen`。
    pub handoff_frozen: bool,
    /// S2-PAR-wp510r R3：SessionCore 發布的「retired drain 未收斂」（`SessionCore::retired_drains` 非空，含失敗而永久保留
    /// 者）。manager 的 shutdown 據此不略過 DETACHED／RELEASED 但仍有退休 bridge 未確認關閉的 session（DR-4 b）。不影響
    /// `admit`。
    pub retired_drains_pending: bool,
    /// issue 282：正在送一行 echo-paced 命令本文的檔案傳輸 op。
    pub transfer_line: Option<OpId>,
    /// issue 282：停機凍結等待持有中的傳輸行收尾。
    pub shutdown_freeze_pending: bool,
    /// BC-20：目前登入／readiness probe 的身分；與 bridge epoch、FSM 世代綁定。
    pub login_probe_guard: Option<(u64, u64)>,
    /// issue 361（R361-4）：log 不停時的重探所屬的 `(epoch, fsm_gen)`；這個 run 在第一個 TX 之前要再查一次 human 行與
    /// 半行。不影響 `admit`。
    pub login_yields_to_human_line: Option<(u64, u64)>,
}

/// P8 Task 14：[`Fence::freeze_for_handoff`] 的結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffFreeze {
    /// 旗標已設、無在途寫入段：此 fence 之後零 TX。
    Converged,
    /// 旗標已設，但已經 gate 提交的寫入段未在期限內結束（須撤銷旗標）。
    InFlight,
    /// OS 提交持 fence 鎖直到期限，旗標未設（不需撤銷）。
    Locked,
}

/// issue 282：停機凍結是否需等待目前持有中的傳輸行。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShutdownFreeze {
    Frozen,
    PendingLine,
}

/// 撤銷 op 的 tombstone 上限（Python `uart_io._TX_ACCOUNT_MAX`；parity-amendments-2026-10-26 #38）。
pub const CANCELLED_OPS_MAX: usize = 512;

/// 已撤銷的 op（Python `UARTBridge._revoked_ops` 的 `OrderedDict`）：上限 [`CANCELLED_OPS_MAX`]、FIFO 淘汰最舊；
/// 重複撤銷既有 id 時移到最新（`pop` 後重新插入）。
#[derive(Debug, Default)]
pub struct CancelledOps(indexmap::IndexSet<OpId>);

impl CancelledOps {
    /// 登記撤銷（Python `_revoke_ops_locked` 的單一 id 步驟）。
    pub fn insert(&mut self, op: OpId) {
        self.0.shift_remove(&op);
        self.0.insert(op);
        while self.0.len() > CANCELLED_OPS_MAX {
            self.0.shift_remove_index(0);
        }
    }

    pub fn contains(&self, op: &OpId) -> bool {
        self.0.contains(op)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FenceReject {
    StaleEpoch,
    Frozen,
    Quiet,
    ReconfirmPending,
    WalUnhealthy,
    Flash,
    OwnerMismatch,
    FsmMismatch,
    Cancelled,
    /// P6 增補 #4（07 D-03）：HumanRaw 遇 `human_admission_blocked`。
    HumanAdmissionClosed,
    /// P6 增補 #4（07 D-03）：HumanRaw／HumanReplay 的 `input_epoch` 不等於現值。
    InputStale,
    /// P6 增補 #4（07 D-22）：HumanReplay 的 `replay_hold` 不等於 `replay_auth`（已被撤銷）。
    ReplayRevoked,
    /// BC-20：human TX 與同一 bridge 上的自動登入／readiness probe 互斥。
    LoginProbeActive,
}

impl FenceState {
    /// 撤銷 tombstone 數（測試觀察上限用）。
    pub fn cancelled_len(&self) -> usize {
        self.cancelled.len()
    }
}

/// TX fence：`0` 為 fence 狀態（OS 提交在其鎖內進行，見 [`FenceSubmitGate`]）；`1` 為 `handoff_frozen` 的不取鎖鏡像
/// （每次 [`Fence::with`]／[`Fence::try_with`] 結束前於鎖內發布，見 [`Fence::handoff_frozen_published`]）；`4` 是 issue 282
/// 待凍結時用來喚醒傳輸行持有者的軟旗標。
pub struct Fence(
    Mutex<FenceState>,
    AtomicBool,
    AtomicBool,
    Mutex<()>,
    Mutex<Option<RunCancel>>,
);

#[cfg(test)]
mod shutdown_publication_tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn settling_shutdown_publishes_only_after_acquiring_fence_state_lock() {
        let fence = Fence::new();
        let rx = crate::uart_bridge::RxShared::new(1024, 0);
        assert!(fence.open_transfer_line(OpId(11), RunCancel::new(&rx)));

        // 模擬傳送閘門持有 fence 狀態鎖時停機到達；停機旗標必須等到同一把鎖，
        // 才能與 pending/frozen 狀態一起發布。
        let state_guard = fence.0.lock().unwrap();
        let (started_tx, started_rx) = crossbeam_channel::bounded(1);
        let stop_fence = fence.clone();
        let stop = std::thread::spawn(move || {
            started_tx.send(()).unwrap();
            stop_fence.freeze_for_shutdown_settling()
        });
        started_rx.recv_timeout(Duration::from_secs(1)).unwrap();

        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            assert!(
                Instant::now() < deadline,
                "停機執行緒未進入 fence 狀態鎖的等待"
            );
            assert!(
                !fence.shutdown_started_published(),
                "取得 fence 狀態鎖前不得先發布停機旗標"
            );
            match fence.3.try_lock() {
                Ok(start_guard) => drop(start_guard),
                Err(TryLockError::Poisoned(poisoned)) => drop(poisoned.into_inner()),
                Err(TryLockError::WouldBlock) => break,
            }
            std::thread::yield_now();
        }

        // 舊順序會在持有 fence 狀態鎖時先發布原子旗標；讓執行緒越過該步後
        // 再確認旗標仍未發布，避免只觀察到剛啟動的瞬間。
        std::thread::sleep(Duration::from_millis(5));
        assert!(
            !fence.shutdown_started_published(),
            "停機旗標不得早於待凍結／凍結狀態發布"
        );
        drop(state_guard);
        assert_eq!(stop.join().unwrap(), ShutdownFreeze::PendingLine);
    }
}

#[cfg(test)]
mod observed_tx_submit_tests {
    use super::*;
    use crate::uart_bridge::RxShared;

    fn permit(op_id: u64, class: TxClass) -> TxPermit {
        TxPermit {
            op_id: OpId(op_id),
            epoch: 7,
            owner_gen: 0,
            fsm_gen: 0,
            class,
            source: "test".into(),
            cmd_id: Some("cmd".into()),
            log: false,
            secret_tx: None,
            input_epoch: None,
            replay_hold: None,
            probe_id: None,
        }
    }

    #[test]
    fn command_boundary_retries_after_would_block() {
        let fence = Fence::new();
        fence.with(|state| state.active_epoch = Some(7));
        let permit = permit(3, TxClass::Command);
        let inner = FenceSubmitGate {
            fence: &fence,
            permit: &permit,
            last_reject: Cell::new(None),
        };
        let rx = RxShared::new(1024, 0);
        let clock = sw_pal::fakes::clock::FakeClock::new();
        let gate = ObservedTxSubmitGate {
            inner: &inner,
            rx: &rx,
            clock: &*clock,
            human_payload: None,
            human_raw_input: false,
            command_op_id: Some(3),
            command_boundary_recorded: Cell::new(false),
            accepted_human_bytes: Cell::new(0),
            human_observation_unknown: Cell::new(false),
            human_line: None,
        };

        assert!(matches!(
            gate.submit(&mut || SubmitStep::WouldBlock),
            Ok(SubmitStep::WouldBlock)
        ));
        rx.append(b"stale prompt", 1, 7, 1);
        let expected_offset = rx.snapshot_len();
        assert!(matches!(
            gate.submit(&mut || SubmitStep::Accepted(1)),
            Ok(SubmitStep::Accepted(1))
        ));

        assert_eq!(
            rx.command_tx_boundary(3).map(|boundary| boundary.rx_offset),
            Some(expected_offset),
            "command RX 起點應取實際接受寫入前的 watermark"
        );
    }

    #[test]
    fn human_tx_observation_tracks_only_accepted_segments() {
        let fence = Fence::new();
        fence.with(|state| state.active_epoch = Some(7));
        let permit = permit(4, TxClass::HumanLine);
        let inner = FenceSubmitGate {
            fence: &fence,
            permit: &permit,
            last_reject: Cell::new(None),
        };
        let rx = RxShared::new(1024, 0);
        let clock = sw_pal::fakes::clock::FakeClock::new();
        let deadline = clock.mono_ns().saturating_add(500);
        rx.begin_command_completion_observation(88);
        rx.set_command_completion_deadline(88, deadline);
        let gate = ObservedTxSubmitGate {
            inner: &inner,
            rx: &rx,
            clock: &*clock,
            human_payload: Some(b"abc\n"),
            human_raw_input: true,
            command_op_id: None,
            command_boundary_recorded: Cell::new(false),
            accepted_human_bytes: Cell::new(0),
            human_observation_unknown: Cell::new(false),
            human_line: None,
        };

        assert!(matches!(
            gate.submit(&mut || {
                clock.advance(std::time::Duration::from_nanos(501));
                SubmitStep::WouldBlock
            }),
            Ok(SubmitStep::WouldBlock)
        ));
        assert_eq!(rx.human_tx_state(), crate::uart_bridge::HumanTxState::default());
        assert!(!rx.tx_submit_pending(), "WouldBlock 結束後不得保留在途旗標");
        let timed_out = rx.wait_for_snapshot_until_from(
            0,
            deadline,
            crate::uart_bridge::HumanTxState::default(),
            rx.watermark(),
            &*clock,
            |_| None::<()>,
        );
        let crate::uart_bridge::SnapshotWaitResult::TimedOut {
            last_snapshot: Some(snapshot),
            observation: _,
        } = timed_out
        else {
            panic!("WouldBlock 對照應取得 deadline snapshot");
        };
        assert!(!snapshot.tx_submit_pending, "WouldBlock 不得進入 human timeout 證據");

        assert!(matches!(
            gate.submit(&mut || SubmitStep::Accepted(3)),
            Ok(SubmitStep::Accepted(3))
        ));
        let partial = rx.human_tx_state();
        assert_eq!(partial.generation, 1);
        assert!(partial.raw_line_open, "尚未接受換行時 raw line 仍在途");

        assert!(matches!(
            gate.submit(&mut || SubmitStep::Accepted(1)),
            Ok(SubmitStep::Accepted(1))
        ));
        let complete = rx.human_tx_state();
        assert_eq!(complete.generation, 2);
        assert!(!complete.raw_line_open, "接受換行後 raw line 才結束");
    }

    #[test]
    fn i294_r8_os_accepted_before_deadline_is_pending_until_observer_registration() {
        use crate::uart_bridge::SnapshotWaitResult;
        use std::time::Duration;

        let fence = Fence::new();
        fence.with(|state| state.active_epoch = Some(7));
        let permit = permit(5, TxClass::HumanLine);
        let inner = FenceSubmitGate {
            fence: &fence,
            permit: &permit,
            last_reject: Cell::new(None),
        };
        let rx = RxShared::new(1024, 0);
        let clock = sw_pal::fakes::clock::FakeClock::new();
        let deadline = clock.mono_ns().saturating_add(500);
        rx.begin_command_completion_observation(99);
        rx.set_command_completion_deadline(99, deadline);
        let gate = ObservedTxSubmitGate {
            inner: &inner,
            rx: &rx,
            clock: &*clock,
            human_payload: Some(b"human\n"),
            human_raw_input: true,
            command_op_id: None,
            command_boundary_recorded: Cell::new(false),
            accepted_human_bytes: Cell::new(0),
            human_observation_unknown: Cell::new(false),
            human_line: None,
        };
        let before_human = rx.human_tx_state();
        let before_watermark = rx.watermark();
        let result = gate.submit(&mut || {
            let os_accepted_at = clock.mono_ns();
            assert!(os_accepted_at < deadline, "fake OS 接受時間在 deadline 前");
            clock.advance(Duration::from_nanos(501));
            SubmitStep::Accepted(1)
        });
        assert!(matches!(result, Ok(SubmitStep::Accepted(1))));
        assert!(clock.mono_ns() > deadline, "observer 登錄時 FakeClock 已越過 deadline");
        assert!(
            rx.human_tx_state().generation > before_human.generation,
            "TX observer 在 FakeClock deadline 後才登錄"
        );
        assert!(!rx.tx_submit_pending(), "submit 返回後須清除在途旗標");
        let settled = rx.wait_for_snapshot_until_from(
            0,
            deadline,
            before_human,
            before_watermark,
            &*clock,
            |_| None::<()>,
        );
        let SnapshotWaitResult::TimedOut {
            last_snapshot: Some(snapshot),
            observation: _,
        } = settled
        else {
            panic!("deadline 必須以 timeout snapshot 結算");
        };
        assert!(
            snapshot.tx_submit_pending,
            "OS 在期限前接受、observer 在期限後登錄的 submit window 須留在 deadline snapshot"
        );
    }

    #[test]
    fn i294_r8_submit_started_after_timeout_is_not_in_deadline_snapshot() {
        use crate::uart_bridge::SnapshotWaitResult;
        use std::time::Duration;

        let rx = RxShared::new(1024, 0);
        let clock = sw_pal::fakes::clock::FakeClock::new();
        let deadline = clock.mono_ns().saturating_add(500);
        rx.begin_command_completion_observation(100);
        rx.set_command_completion_deadline(100, deadline);
        clock.advance(Duration::from_nanos(501));
        let timed_out = rx.wait_for_snapshot_until_from(
            0,
            deadline,
            rx.human_tx_state(),
            rx.watermark(),
            &*clock,
            |_| None::<()>,
        );
        let SnapshotWaitResult::TimedOut {
            last_snapshot: Some(snapshot),
            observation: _,
        } = timed_out
        else {
            panic!("deadline 後應立即結算 timeout");
        };
        assert!(!snapshot.tx_submit_pending, "submit 尚未開始，不應進入 timeout snapshot");

        let fence = Fence::new();
        fence.with(|state| state.active_epoch = Some(7));
        let permit = permit(6, TxClass::HumanLine);
        let inner = FenceSubmitGate {
            fence: &fence,
            permit: &permit,
            last_reject: Cell::new(None),
        };
        let gate = ObservedTxSubmitGate {
            inner: &inner,
            rx: &rx,
            clock: &*clock,
            human_payload: Some(b"late human\n"),
            human_raw_input: true,
            command_op_id: None,
            command_boundary_recorded: Cell::new(false),
            accepted_human_bytes: Cell::new(0),
            human_observation_unknown: Cell::new(false),
            human_line: None,
        };
        assert!(clock.mono_ns() > deadline, "control submit 在 deadline 後才開始");
        assert!(matches!(
            gate.submit(&mut || SubmitStep::Accepted(1)),
            Ok(SubmitStep::Accepted(1))
        ));
        assert!(rx.human_tx_state().generation > 0, "deadline 後 submit 仍正常登錄");
        assert!(!snapshot.tx_submit_pending, "已結算的 timeout snapshot 不被事後改寫");
        let after_late_submit = rx.wait_for_snapshot_until_from(
            0,
            deadline,
            crate::uart_bridge::HumanTxState::default(),
            rx.watermark(),
            &*clock,
            |_| None::<()>,
        );
        let SnapshotWaitResult::TimedOut {
            last_snapshot: Some(snapshot),
            observation: _,
        } = after_late_submit
        else {
            panic!("期限後 submit 對照仍須取得 deadline snapshot");
        };
        assert!(!snapshot.tx_submit_pending, "期限後才開始的 submit 不得回填 deadline snapshot");
    }
}

impl Fence {
    pub fn new() -> Arc<Fence> {
        Arc::new(Fence(
            Mutex::new(FenceState {
                active_epoch: None,
                owner_gen: 0,
                fsm_gen: 0,
                frozen: false,
                quiet_active: false,
                probe_quiet_exempt: false,
                reconfirm_pending: false,
                flash_mode: FlashMode::Off,
                wal_unhealthy: false,
                cancelled: CancelledOps::default(),
                in_flight: None,
                human_admission_blocked: false,
                input_epoch: 0,
                replay_auth: None,
                foreground_busy: false,
                self_test_probe_owner: None,
                reboot_arm_op: None,
                flash_critical: false,
                bridge_passthrough: false,
                handoff_frozen: false,
                retired_drains_pending: false,
                transfer_line: None,
                shutdown_freeze_pending: false,
                login_probe_guard: None,
                login_yields_to_human_line: None,
            }),
            AtomicBool::new(false),
            AtomicBool::new(false),
            Mutex::new(()),
            Mutex::new(None),
        ))
    }

    /// SessionCore 命令出列與停機旗標發布共用的序列化鎖。
    pub fn lock_command_start(&self) -> MutexGuard<'_, ()> {
        self.3
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 停機 gate：先發布跨執行緒旗標，再等 fence 鎖收斂目前 OS 提交；返回後不再允許新 TX。
    pub fn freeze_for_shutdown(&self) {
        {
            let _start = self.lock_command_start();
            self.2.store(true, Ordering::SeqCst);
        }
        self.with(|state| state.frozen = true);
    }

    /// issue 282：有傳輸行持有時先發布待凍結並軟喚醒持有者；否則立即凍結。
    pub fn freeze_for_shutdown_settling(&self) -> ShutdownFreeze {
        let start = self.lock_command_start();
        let (result, settle) = self.with(|state| {
            // 與 FenceSubmitGate 共用同一把狀態鎖發布旗標和 pending/frozen，
            // 避免持有者在旗標已設、待凍結狀態尚未可見的窗口被誤拒。
            self.2.store(true, Ordering::SeqCst);
            if state.transfer_line.is_some() && !state.frozen && !state.handoff_frozen {
                let settle = self
                    .4
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .clone();
                if let Some(settle) = settle {
                    state.shutdown_freeze_pending = true;
                    return (ShutdownFreeze::PendingLine, Some(settle));
                }
            }
            state.shutdown_freeze_pending = false;
            state.frozen = true;
            (ShutdownFreeze::Frozen, None)
        });
        drop(start);

        if let Some(settle) = settle {
            settle.trigger();
        }
        result
    }

    /// issue 282：等待期限到時，清除 pending 並強制凍結。
    pub fn force_shutdown_freeze(&self) {
        {
            let _start = self.lock_command_start();
            self.2.store(true, Ordering::SeqCst);
        }
        self.with(|state| {
            state.shutdown_freeze_pending = false;
            state.frozen = true;
        });
    }

    /// 登記目前由 `op` 持有的 echo-paced 傳輸行。凍結或已有人持有時拒絕登記。
    pub fn open_transfer_line(&self, op: OpId, settle: RunCancel) -> bool {
        self.with(|state| {
            if self.2.load(Ordering::SeqCst)
                || state.frozen
                || state.handoff_frozen
                || state.shutdown_freeze_pending
                || state.transfer_line.is_some()
            {
                return false;
            }
            state.transfer_line = Some(op);
            *self
                .4
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(settle);
            true
        })
    }

    /// 解除 `op` 的行持有；若停機正在等待，於同一 fence 臨界區內完成凍結。
    pub fn close_transfer_line(&self, op: OpId) {
        self.with(|state| {
            if state.transfer_line != Some(op) {
                return;
            }
            state.transfer_line = None;
            *self
                .4
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            if state.shutdown_freeze_pending {
                state.shutdown_freeze_pending = false;
                state.frozen = true;
            }
        });
    }

    /// 不取 fence 鎖讀取停機 gate，供 SessionCore 在 `start_next` 同步阻止新命令出列。
    pub fn shutdown_started_published(&self) -> bool {
        self.2.load(Ordering::SeqCst)
    }

    /// P8-1533cb5-1：不取 fence 鎖讀取 `handoff_frozen`（OS 提交持鎖期間也立即回傳）。
    ///
    /// 鏡像在每次 [`Fence::with`]／[`Fence::try_with`] 結束前、仍持鎖時發布，故等於最近一次釋放鎖時的欄位值；
    /// [`FenceSubmitGate`] 持鎖期間不改此欄位。只供 actor 的交接生命週期判定（對齊 Python `_handoff_frozen` 由 manager
    /// 鎖保護、不經 bridge TX fence）；TX 放行一律以鎖內的 [`Fence::admit`] 為準。
    pub fn handoff_frozen_published(&self) -> bool {
        self.1.load(Ordering::SeqCst)
    }

    fn publish_handoff_frozen(&self, state: &FenceState) {
        self.1.store(state.handoff_frozen, Ordering::SeqCst);
    }

    /// P8 Task 14：交接凍結（Python `UARTBridge.freeze_tx`）：取得 fence 鎖時設 `handoff_frozen`（此後任何來源的新 TX
    /// 一律 `Frozen`），再等已經 gate 提交、仍在途的寫入段（`in_flight`）結束。不啟動 drain、不動 `frozen`。
    ///
    /// 回 [`HandoffFreeze::Converged`] 才可回報交接成立；`InFlight`（旗標已設、在途段未在 `deadline` 前結束）須由
    /// [`Fence::thaw_handoff`] 撤銷；`Locked`（OS 提交持 fence 鎖直到 `deadline`，旗標未設）不需撤銷。
    pub fn freeze_for_handoff(&self, deadline: std::time::Instant) -> HandoffFreeze {
        let pause = std::time::Duration::from_millis(1);
        loop {
            // OS 提交在 fence 鎖內（`FenceSubmitGate`）：取得鎖即表示沒有進行中的提交，之後的提交重驗時被拒。
            if self.try_with(|st| st.handoff_frozen = true).is_some() {
                break;
            }
            if std::time::Instant::now() >= deadline {
                return HandoffFreeze::Locked;
            }
            std::thread::sleep(pause);
        }
        loop {
            // 已設旗標：之後的提交重驗即被拒、只短暫持鎖，此處 `try_with` 不會長時間等待。
            if self.try_with(|st| st.in_flight.is_none()) == Some(true) {
                return HandoffFreeze::Converged;
            }
            if std::time::Instant::now() >= deadline {
                return HandoffFreeze::InFlight;
            }
            std::thread::sleep(pause);
        }
    }

    /// P8 Task 14：撤銷尚未成立的交接凍結（只清 `handoff_frozen`；drain／shutdown 的 `frozen` 保留，Python `thaw_tx`）。
    pub fn thaw_handoff(&self) {
        self.with(|st| st.handoff_frozen = false);
    }

    /// 撤銷 op（Python `UARTBridge.revoke_ops`）：之後以這些 op 提交的 TX 一律 `Cancelled`、零 TX；
    /// 已在 gate 外等待的寫入，下一次 `gate.submit` 重驗即拒絕尾段（#52）。
    pub fn revoke_ops(&self, ops: &[OpId]) {
        self.with(|state| {
            for op in ops {
                state.cancelled.insert(*op);
            }
        });
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut FenceState) -> R) -> R {
        let mut state = self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let out = f(&mut state);
        self.publish_handoff_frozen(&state);
        out
    }

    /// BC-22 h4c9：op 的授權是否已**永久**失效（只認「這筆命令已被中止」的不可逆訊號）：連線世代已不是
    /// active epoch（detach／release／stop 的排空、重連都會清除或更換 `active_epoch`）、op 已被撤銷
    /// （`command.cancel` 的 `revoke_ops`）。
    ///
    /// **不含 `frozen`**：`frozen` 只表示「不再接受新 TX」，不等於前景命令已中止。daemon 停止序步驟 1a 的
    /// `begin_shutdown`（`freeze_for_shutdown_settling`）只凍結 fence、沖刷尚未啟動的命令，目前前景工作仍可
    /// 正常收尾；真正中止前景命令的是之後的 phase1／drain，它們在設 `frozen` 的同一個 fence 臨界區把
    /// `active_epoch` 設為 `None`（`session_core.rs` 各 drain 路徑），所以仍由 epoch 判定涵蓋。把 `frozen`
    /// 併進來會讓停止序前段（凍結之後、排空之前）正常完成的命令漏寫判定記號、漏學 evidence。
    /// 也不含 quiet／reconfirm／flash／`handoff_frozen` 這類可撤銷的暫時條件——那些不是命令中止。
    pub fn op_revoked(st: &FenceState, op: OpId, epoch: u64) -> bool {
        st.active_epoch != Some(epoch) || st.cancelled.contains(&op)
    }

    pub fn admit(st: &FenceState, p: &TxPermit) -> Result<(), FenceReject> {
        if st.frozen || st.handoff_frozen {
            return Err(FenceReject::Frozen);
        }
        if st.shutdown_freeze_pending
            && !(p.class == TxClass::FileTransfer && st.transfer_line == Some(p.op_id))
        {
            return Err(FenceReject::Frozen);
        }
        if st.active_epoch != Some(p.epoch) {
            return Err(FenceReject::StaleEpoch);
        }
        if st.cancelled.contains(&p.op_id) {
            return Err(FenceReject::Cancelled);
        }

        let interactive_lease_tx = matches!(p.class, TxClass::LeaseOwner | TxClass::InteractiveOpenCmd);
        let human_console_tx = p.source.starts_with("human:")
            && matches!(
                p.class,
                TxClass::HumanRaw | TxClass::HumanReplay | TxClass::HumanLine
            );
        if st.login_probe_guard.is_some_and(|(epoch, _)| epoch == p.epoch)
            && (interactive_lease_tx || human_console_tx)
        {
            return Err(FenceReject::LoginProbeActive);
        }
        if matches!(p.class, TxClass::LoginProbe | TxClass::ReadyReconfirm)
            && st.login_probe_guard.is_some_and(|key| key != (p.epoch, p.fsm_gen))
        {
            return Err(FenceReject::FsmMismatch);
        }

        // P8 Task 8（09 計畫 Fence 規則表）：FlashProbe 只在同一 probe（`permit.probe_id == Some(id)`）的 `Probe(id)`
        // 放行，probe 身分不以 op_id 代替；Flash 只在 Flashing 放行；其他 class 只在 Off 放行。
        match (p.class, st.flash_mode) {
            (TxClass::FlashProbe, FlashMode::Probe(id)) if p.probe_id == Some(id) => {}
            (TxClass::Flash, FlashMode::Flashing) => {}
            (TxClass::Flash | TxClass::FlashProbe, _) => return Err(FenceReject::Flash),
            (_, FlashMode::Off) => {}
            (_, FlashMode::Probe(_) | FlashMode::Flashing) => return Err(FenceReject::Flash),
        }

        match p.class {
            // SC-35／裁決 s2 D2：passthrough 的 agent 命令不受 quiet／reconfirm 擋（Python `_gate_quiet` 發布 False）；
            // 上方 frozen／epoch／cancelled／flash 與下方共同檢查照舊。`FileTransfer` 不取得此豁免。
            TxClass::Command if st.bridge_passthrough => {}
            TxClass::Command | TxClass::FileTransfer => {
                if st.quiet_active {
                    return Err(FenceReject::Quiet);
                }
                if st.reconfirm_pending {
                    return Err(FenceReject::ReconfirmPending);
                }
            }
            // Python `_tx_reject_reason`（`uart_io.py:640`）的 quiet 只擋 `agent`；`human_line` 僅受上方共同檢查。
            TxClass::HumanLine => {}
            TxClass::LoginProbe | TxClass::ReadyReconfirm => {
                // P7 Task 4／7：auto_probe_blocked（console unlock 的 quiet 不擋自身登入 run）。
                if st.quiet_active && !st.probe_quiet_exempt {
                    return Err(FenceReject::Quiet);
                }
                if st.wal_unhealthy {
                    return Err(FenceReject::WalUnhealthy);
                }
            }
            TxClass::SystemRecoverKey => {
                // R5-F2：救援鍵一律以 quiet_active 擋（console unlock 的 arm 也擋）。
                if st.quiet_active {
                    return Err(FenceReject::Quiet);
                }
                if st.wal_unhealthy {
                    return Err(FenceReject::WalUnhealthy);
                }
            }
            TxClass::SelfTestProbe => {
                if st.quiet_active {
                    return Err(FenceReject::Quiet);
                }
                if st.wal_unhealthy {
                    return Err(FenceReject::WalUnhealthy);
                }
                if st.self_test_probe_owner != Some(p.op_id) || p.owner_gen != st.owner_gen {
                    return Err(FenceReject::OwnerMismatch);
                }
                if p.fsm_gen != st.fsm_gen {
                    return Err(FenceReject::FsmMismatch);
                }
            }
            _ => {}
        }

        match p.class {
            // 07 D-03：HumanRaw 依序 input_epoch → owner_gen → admission。
            TxClass::HumanRaw => {
                if p.input_epoch != Some(st.input_epoch) {
                    return Err(FenceReject::InputStale);
                }
                if p.owner_gen != st.owner_gen {
                    return Err(FenceReject::OwnerMismatch);
                }
                if st.human_admission_blocked {
                    return Err(FenceReject::HumanAdmissionClosed);
                }
            }
            // 07 D-03／D-22：HumanReplay 只比對 input_epoch 與專屬回放授權，不比對 owner_gen／admission。
            TxClass::HumanReplay => {
                if p.input_epoch != Some(st.input_epoch) {
                    return Err(FenceReject::InputStale);
                }
                if p.replay_hold.is_none() || p.replay_hold != st.replay_auth {
                    return Err(FenceReject::ReplayRevoked);
                }
            }
            TxClass::LeaseOwner
            | TxClass::InteractiveOpenCmd
            | TxClass::HumanInteractiveOpen
                if p.owner_gen != st.owner_gen =>
            {
                return Err(FenceReject::OwnerMismatch);
            }
            TxClass::LoginProbe | TxClass::ReadyReconfirm if p.fsm_gen != st.fsm_gen => {
                return Err(FenceReject::FsmMismatch);
            }
            _ => {}
        }

        Ok(())
    }

    /// try_lock；鎖被持有時回 `None`（鎖持有斷言用）。
    pub fn try_with<R>(&self, f: impl FnOnce(&mut FenceState) -> R) -> Option<R> {
        let mut state = match self.0.try_lock() {
            Ok(state) => state,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        let out = f(&mut state);
        self.publish_handoff_frozen(&state);
        Some(out)
    }
}

impl WalHealthSink for Fence {
    fn set_wal_unhealthy(&self, unhealthy: bool) {
        self.with(|state| state.wal_unhealthy = unhealthy);
    }
}

/// OS 提交的唯一序列化點（arch §4.2／§5.4 第 3 點，R0-F1）。
pub struct FenceSubmitGate<'a> {
    pub fence: &'a Fence,
    pub permit: &'a TxPermit,
    pub last_reject: Cell<Option<FenceReject>>,
}

impl SubmitGate for FenceSubmitGate<'_> {
    fn submit(
        &self,
        os_submit: &mut dyn FnMut() -> SubmitStep,
    ) -> Result<SubmitStep, SubmitRevoked> {
        let mut state = self
            .fence
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let pending_line_holder = state.shutdown_freeze_pending
            && self.permit.class == TxClass::FileTransfer
            && state.transfer_line == Some(self.permit.op_id);
        if self.fence.shutdown_started_published() && !pending_line_holder {
            self.last_reject.set(Some(FenceReject::Frozen));
            return Err(SubmitRevoked);
        }
        if let Err(reason) = Fence::admit(&state, self.permit) {
            self.last_reject.set(Some(reason));
            return Err(SubmitRevoked);
        }

        let step = os_submit();
        let in_flight_len = match &step {
            SubmitStep::Accepted(len) if *len > 0 => Some(*len),
            // PAL 的 Pending 表示 OS 已接手；提交 API 不回報其長度。
            SubmitStep::Pending => Some(0),
            _ => None,
        };
        if let Some(len) = in_flight_len {
            state.in_flight = Some(InFlight {
                op_id: self.permit.op_id,
                len,
            });
        }
        Ok(step)
    }
}

/// 同步刷新受保護 TX 的 WAL 健康狀態後，仍交由原 fence 在 OS 提交點重驗。
struct WalCheckedSubmitGate<'a> {
    inner: FenceSubmitGate<'a>,
    wal: &'a WalWriter,
}
impl WalCheckedSubmitGate<'_> {
    fn refresh_health(&self) {
        if matches!(self.inner.permit.class, TxClass::LoginProbe | TxClass::ReadyReconfirm
            | TxClass::SystemRecoverKey | TxClass::SelfTestProbe) {
            self.wal.refresh_tx_health();
        }
    }
}
impl SubmitGate for WalCheckedSubmitGate<'_> {
    fn submit(&self, os_submit: &mut dyn FnMut() -> SubmitStep) -> Result<SubmitStep, SubmitRevoked> {
        self.refresh_health();
        self.inner.submit(os_submit)
    }
}

/// fence 已准許後、OS submit 前記錄可信 human TX 或 agent command RX 邊界。
struct ObservedTxSubmitGate<'a, 'b> {
    inner: &'b FenceSubmitGate<'a>,
    rx: &'b crate::uart_bridge::RxShared,
    clock: &'b dyn Clock,
    human_payload: Option<&'b [u8]>,
    human_raw_input: bool,
    command_op_id: Option<u64>,
    command_boundary_recorded: Cell<bool>,
    accepted_human_bytes: Cell<usize>,
    human_observation_unknown: Cell<bool>,
    /// issue 364：human TX 的開行身分。
    human_line: Option<crate::uart_bridge::HumanLineTx<'b>>,
}

impl SubmitGate for ObservedTxSubmitGate<'_, '_> {
    fn submit(
        &self,
        os_submit: &mut dyn FnMut() -> SubmitStep,
    ) -> Result<SubmitStep, SubmitRevoked> {
        self.inner.submit(&mut || {
            let human_payload = (!self.human_observation_unknown.get())
                .then(|| {
                    self.human_payload.map(|payload| {
                        (
                            payload,
                            self.human_raw_input,
                            self.accepted_human_bytes.get(),
                        )
                    })
                })
                .flatten();
            let (step, command_boundary_recorded) = self.rx.observe_tx_submit(
                self.command_op_id,
                self.command_boundary_recorded.get(),
                self.inner.permit.epoch,
                human_payload,
                self.human_line.filter(|_| human_payload.is_some()),
                self.clock,
                os_submit,
            );
            self.command_boundary_recorded
                .set(command_boundary_recorded);
            match &step {
                SubmitStep::Accepted(count) if *count > 0 && human_payload.is_some() => {
                    let accepted = self
                        .accepted_human_bytes
                        .get()
                        .saturating_add(*count)
                        .min(self.human_payload.map_or(0, <[u8]>::len));
                    self.accepted_human_bytes.set(accepted);
                }
                SubmitStep::Pending if human_payload.is_some() => {
                    self.human_observation_unknown.set(true);
                }
                _ => {}
            }
            step
        })
    }
}

/// 同一時間可未結的聚合緩衝上限（P8 Task 5）。每個 epoch 只有一個前景傳輸，超過即為程式錯誤，
/// 新開的 `Append` 一律不提交（零 TX）。
pub const TX_AGGREGATE_OPEN_MAX: usize = 8;

/// echo-ACK 節流的 TX 證據聚合鍵（P8 Task 5）：同一行命令的各 slice 以同一個鍵累加。
///
/// `max_bytes` 是該行命令完整送出時的 byte 數（本文＋換行）；TxWriter 拒絕會讓緩衝超過它的 `Append`
/// （程式錯誤，零 TX），使緩衝有界。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct AggregateKey {
    pub op_id: OpId,
    pub source: String,
    pub cmd_id: Option<String>,
    pub max_bytes: usize,
}

/// `TxJob` 的聚合指示（P8 Task 5；Python `send_command_echo_paced` 的「一命令一筆 TX」）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AggregateOp {
    /// 照常經 Fence 提交；OS 確認的 bytes 累加到該鍵的緩衝，不單獨落 TX WAL（結果不明仍照 SC-07 寫 META）。
    Append(AggregateKey),
    /// 不提交任何 bytes（`payload` 必須為空）；把緩衝以一筆 TX（source／cmd_id 取自鍵）寫入 WAL 後清除，
    /// `TxReport.wal` 回該筆結果。緩衝為空時不寫。
    Finish(AggregateKey),
}

pub struct TxJob {
    pub permit: TxPermit,
    pub payload: Vec<u8>,
    pub reply: crossbeam_channel::Sender<TxReport>,
    /// P8 Task 5：只有 `OpTransferPort` 的 echo-ACK 節流為 `Some`；其餘建構點一律 `None`。
    pub aggregate: Option<AggregateOp>,
}

pub(crate) enum QueueEnqueueError<T> {
    Full(Box<T>),
    Disconnected,
}

#[cfg(feature = "test-fakes")]
type TxQueueEnqueueHook = Arc<dyn Fn(TxClass, OpId) + Send + Sync>;

struct TxQueueCapacityState {
    generation: u64,
    closed: bool,
}

/// writer queue 容量通知。Human producer 在 session enqueue reservation 外等待世代變化，
/// 因此有界 queue 滿載時不會持有救援 gate。
pub(crate) struct TxQueueCapacity {
    state: Mutex<TxQueueCapacityState>,
    changed: Condvar,
    #[cfg(feature = "test-fakes")]
    wait_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    #[cfg(feature = "test-fakes")]
    enqueue_hook: Mutex<Option<TxQueueEnqueueHook>>,
    #[cfg(feature = "test-fakes")]
    panic_on_dequeue_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl TxQueueCapacity {
    fn new() -> Arc<TxQueueCapacity> {
        Arc::new(TxQueueCapacity {
            state: Mutex::new(TxQueueCapacityState { generation: 0, closed: false }),
            changed: Condvar::new(),
            #[cfg(feature = "test-fakes")]
            wait_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            enqueue_hook: Mutex::new(None),
            #[cfg(feature = "test-fakes")]
            panic_on_dequeue_hook: Mutex::new(None),
        })
    }

    fn notify_capacity(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.generation = state.generation.saturating_add(1);
        drop(state);
        self.changed.notify_all();
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.closed = true;
        state.generation = state.generation.saturating_add(1);
        drop(state);
        self.changed.notify_all();
    }

    fn try_enqueue(
        &self,
        jobs: &TxJobSender,
        job: TxJob,
    ) -> Result<(), QueueEnqueueError<TxJob>> {
        let state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        if state.closed {
            return Err(QueueEnqueueError::Disconnected);
        }
        let class = job.permit.class;
        let op_id = job.permit.op_id;
        match jobs.try_send(job) {
            Ok(()) => {
                self.record_enqueue(class, op_id);
                Ok(())
            }
            Err(crossbeam_channel::TrySendError::Full(job)) => {
                Err(QueueEnqueueError::Full(Box::new(job)))
            }
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => Err(QueueEnqueueError::Disconnected),
        }
    }

    fn generation(&self) -> u64 {
        self.state.lock().unwrap_or_else(|error| error.into_inner()).generation
    }

    fn wait_for_change(&self, observed: u64) {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        #[cfg(feature = "test-fakes")]
        if state.generation == observed && !state.closed {
            let hook = self.wait_hook.lock().unwrap_or_else(|error| error.into_inner()).take();
            if let Some(hook) = hook {
                drop(state);
                hook();
                state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            }
        }
        while state.generation == observed && !state.closed {
            state = self.changed.wait(state).unwrap_or_else(|error| error.into_inner());
        }
    }

    #[cfg(feature = "test-fakes")]
    fn set_wait_hook(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.wait_hook.lock().unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    fn set_enqueue_hook(&self, hook: Option<TxQueueEnqueueHook>) {
        *self.enqueue_hook.lock().unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    fn panic_before_capacity_notify_for_test(&self) {
        let hook = self
            .panic_on_dequeue_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(hook) = hook {
            hook();
            panic!("test-fakes injected TxWriter panic after dequeue");
        }
    }

    #[cfg(feature = "test-fakes")]
    fn set_panic_on_dequeue_hook(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .panic_on_dequeue_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = hook;
    }

    #[cfg(feature = "test-fakes")]
    fn record_enqueue(&self, class: TxClass, op_id: OpId) {
        if let Some(hook) = self
            .enqueue_hook
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
        {
            hook(class, op_id);
        }
    }

    #[cfg(not(feature = "test-fakes"))]
    fn record_enqueue(&self, _class: TxClass, _op_id: OpId) {}
}

#[derive(Debug, Clone)]
pub struct TxReport {
    pub op_id: OpId,
    pub epoch: u64,
    pub result: TxResult,
    /// TX WAL 寫入結果（seq／ok／loss_flag）。
    pub wal: Option<WalAppend>,
    pub reject: Option<FenceReject>,
}

/// 證據缺口（Task 12 的 Produces；T9 的帳本先行使用）。
#[derive(Debug, Clone)]
pub struct EvidenceGap {
    pub op_id: Option<OpId>,
    pub dir: &'static str,
    pub len: usize,
    pub error: PalError,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GapOverflow {
    pub gaps: u64,
    pub bytes: u64,
    pub first_op: Option<OpId>,
    pub last_op: Option<OpId>,
}

#[derive(Debug, Clone, Default)]
pub struct TxOpLedger {
    pub confirmed_bytes: usize,
    pub unknown: bool,
    pub last_error: Option<PalError>,
    pub wal_ok: bool,
    /// 已寫出但 TX WAL 失敗；≤ TX_OP_WAL_GAPS_MAX。
    pub wal_gaps: Vec<EvidenceGap>,
    pub wal_gaps_overflow: GapOverflow,
    pub reply_lost: bool,
    pub not_submitted: usize,
}

/// epoch 範圍的 TX 帳本（R1-F8：只保留未結算 op）。
#[derive(Debug, Clone, Default)]
pub struct TxLedger {
    pub epoch: u64,
    /// 只含未結算 op，≤ TX_LEDGER_LIVE_MAX。
    pub ops: IndexMap<OpId, TxOpLedger>,
    /// 已結算 op 的 wal_gaps 移入此處，≤ TX_LEDGER_UNRESOLVED_GAPS_MAX，FIFO 合併。
    pub unresolved_gaps: VecDeque<EvidenceGap>,
    /// 被合併的缺口計數與 bytes 總和（證據不靜默丟棄，規格 §5.4）。
    pub gaps_overflow: GapOverflow,
    pub settled_total: u64,
    pub saturated: bool,
}

/// writer thread 每次變更帳本後發布；供測試與 daemon status 診斷讀取（不經 writer thread）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TxLedgerGauge {
    pub live_ops: usize,
    pub unresolved_gaps: usize,
    pub gaps_overflow: u64,
    pub settled_total: u64,
    pub settle_dropped: u64,
    pub saturated: bool,
}

#[derive(Default)]
pub(crate) struct LedgerGaugeCells {
    live_ops: AtomicUsize,
    unresolved_gaps: AtomicUsize,
    gaps_overflow: AtomicU64,
    settled_total: AtomicU64,
    settle_dropped: AtomicU64,
    saturated: AtomicBool,
    /// P5-T14：writer thread 已結束收尾（之後送入的 job 不會再被回覆；crossbeam array channel 在仍有 Sender 時不丟棄緩衝訊息）。
    closed: AtomicBool,
}

impl LedgerGaugeCells {
    fn load(&self) -> TxLedgerGauge {
        TxLedgerGauge {
            live_ops: self.live_ops.load(Ordering::Acquire),
            unresolved_gaps: self.unresolved_gaps.load(Ordering::Acquire),
            gaps_overflow: self.gaps_overflow.load(Ordering::Acquire),
            settled_total: self.settled_total.load(Ordering::Acquire),
            settle_dropped: self.settle_dropped.load(Ordering::Acquire),
            saturated: self.saturated.load(Ordering::Acquire),
        }
    }

    fn publish(&self, ledger: &TxLedger) {
        self.live_ops.store(ledger.ops.len(), Ordering::Release);
        self.unresolved_gaps
            .store(ledger.unresolved_gaps.len(), Ordering::Release);
        self.gaps_overflow
            .store(ledger.gaps_overflow.gaps, Ordering::Release);
        self.settled_total
            .store(ledger.settled_total, Ordering::Release);
        self.saturated.store(ledger.saturated, Ordering::Release);
    }
}

/// TX 工作佇列的送出端（0.5.3 D1 M1：每格只放 `Box<TxJob>`；容量 64、FIFO 與滿載行為同
/// `crossbeam_channel::bounded(64)`，錯誤帶回原 job）。
pub type TxJobSender = crate::lane::BoxSender<TxJob>;

#[derive(Clone)]
pub struct TxWriterHandle {
    /// bounded(64)；可由 OpCtx 複製持有，writer 結束後送出會因接收端關閉而失敗。
    pub jobs: TxJobSender,
    settle: Sender<OpId>,
    gauge: Arc<LedgerGaugeCells>,
    capacity: Arc<TxQueueCapacity>,
    /// P8 Task 5：本 writer 的 Fence（只供 [`TxWriterHandle::fence_verdict`] 分類拒絕原因，不作授權）。
    fence: Arc<Fence>,
    /// 測試決定性（二）：本 writer 所屬時鐘的靜止判定（human TX pump 等 TX 的提交端登記單位用）。
    #[cfg(feature = "test-fakes")]
    settle_tracker: Option<Arc<sw_pal::fakes::settle::SettleTracker>>,
}

impl TxWriterHandle {
    pub(crate) fn new(
        jobs: TxJobSender,
        settle: Sender<OpId>,
        gauge: Arc<LedgerGaugeCells>,
        fence: Arc<Fence>,
    ) -> Self {
        Self {
            jobs,
            settle,
            gauge,
            capacity: TxQueueCapacity::new(),
            fence,
            #[cfg(feature = "test-fakes")]
            settle_tracker: None,
        }
    }

    /// 測試決定性（二）：本 writer 所屬時鐘的靜止判定追蹤器。
    #[cfg(feature = "test-fakes")]
    pub(crate) fn settle_tracker_for_test(&self) -> Option<Arc<sw_pal::fakes::settle::SettleTracker>> {
        self.settle_tracker.clone()
    }

    pub(crate) fn try_enqueue_job(
        &self,
        job: TxJob,
    ) -> Result<(), QueueEnqueueError<TxJob>> {
        self.capacity.try_enqueue(&self.jobs, job)
    }

    pub(crate) fn enqueue_job_blocking(
        &self,
        job: TxJob,
    ) -> Result<(), ()> {
        let class = job.permit.class;
        let op_id = job.permit.op_id;
        match self.jobs.send(job) {
            Ok(()) => {
                self.capacity.record_enqueue(class, op_id);
                Ok(())
            }
            Err(_) => Err(()),
        }
    }

    pub(crate) fn capacity_generation(&self) -> u64 {
        self.capacity.generation()
    }

    pub(crate) fn wait_for_capacity(&self, generation: u64) {
        self.capacity.wait_for_change(generation);
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_capacity_wait_hook_for_test(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        self.capacity.set_wait_hook(hook);
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_enqueue_hook_for_test(
        &self,
        hook: Option<Arc<dyn Fn(TxClass, OpId) + Send + Sync>>,
    ) {
        self.capacity.set_enqueue_hook(hook);
    }

    #[cfg(feature = "test-fakes")]
    pub fn set_panic_on_dequeue_hook_for_test(
        &self,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        self.capacity.set_panic_on_dequeue_hook(hook);
    }

    #[cfg(feature = "test-fakes")]
    pub fn close_capacity_for_test(&self) {
        self.capacity.close();
    }
    /// P8 Task 5（brief 不符 #2）：以本 writer 的 Fence 做一次零 TX 的 `Fence::admit` 判定。等待被取消後用來
    /// 分類「此刻送出會被拒的原因」；不是授權——真正的授權仍在每次 OS 提交的 gate 內重驗。
    pub fn fence_verdict(&self, permit: &TxPermit) -> Result<(), FenceReject> {
        self.fence.with(|state| Fence::admit(state, permit))
    }

    /// BC-22 h4c9：op 的授權是否已永久失效（見 [`Fence::op_revoked`]）。可能等待 fence 鎖，
    /// 因此只能在未持有 RX／gate 鎖時呼叫（鎖序：fence 先於 gate／RX；TX 提交持 fence 鎖再取 RX 鎖）。
    pub fn op_revoked(&self, op: OpId, epoch: u64) -> bool {
        self.fence.with(|state| Fence::op_revoked(state, op, epoch))
    }

    /// 同 [`TxWriterHandle::op_revoked`] 的非阻塞版：fence 鎖被持有時回 `None`，供已持有 RX／gate 鎖的
    /// 採用重驗使用（不得在 RX 鎖內等 fence 鎖，否則與 TX 提交形成反序）。
    pub fn try_op_revoked(&self, op: OpId, epoch: u64) -> Option<bool> {
        self.fence
            .try_with(|state| Fence::op_revoked(state, op, epoch))
    }

    /// issue 282：將目前 echo-paced 行的取消／軟喚醒旗標登記到 Fence。
    pub fn open_transfer_line(&self, op: OpId, settle: RunCancel) -> bool {
        self.fence.open_transfer_line(op, settle)
    }

    /// issue 282：解除目前 echo-paced 行在 Fence 上的持有。
    pub fn close_transfer_line(&self, op: OpId) {
        self.fence.close_transfer_line(op);
    }

    /// 非阻塞（actor executor 呼叫）：try_send；Full 時回 false 並 settle_dropped+=1。
    pub fn settle(&self, op_id: OpId) -> bool {
        match self.settle.try_send(op_id) {
            Ok(()) => true,
            Err(crossbeam_channel::TrySendError::Full(_)) => {
                self.gauge.settle_dropped.fetch_add(1, Ordering::AcqRel);
                false
            }
            Err(crossbeam_channel::TrySendError::Disconnected(_)) => false,
        }
    }

    pub fn ledger_gauge(&self) -> TxLedgerGauge {
        self.gauge.load()
    }

    /// P5-T14：等待某筆 job 的 `TxReport`；writer 已結束（stop 後才排入、未被回覆）時回 `None`，不會永久阻塞。
    pub fn wait_report(&self, report: &crossbeam_channel::Receiver<TxReport>) -> Option<TxReport> {
        loop {
            // 測試決定性（二）：以停放狀態等 report 就緒（同樣 20 ms 一片），就緒後回到忙才取出。
            #[cfg(feature = "test-fakes")]
            let poll = {
                let _ = sw_pal::fakes::settle::wait_ready_parked(
                    "等 TX report",
                    report,
                    std::time::Duration::from_millis(20),
                );
                std::time::Duration::ZERO
            };
            #[cfg(not(feature = "test-fakes"))]
            let poll = std::time::Duration::from_millis(20);
            match report.recv_timeout(poll) {
                Ok(report) => return Some(report),
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => return None,
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                    if self.gauge.closed.load(Ordering::Acquire) {
                        return report.try_recv().ok();
                    }
                }
            }
        }
    }
}

/// 確保 writer 無論正常 return 或 unwind，都會發布 closed 並喚醒容量等待者。
struct TxWriterCloseGuard {
    gauge: Arc<LedgerGaugeCells>,
    capacity: Arc<TxQueueCapacity>,
    closed: bool,
}

impl TxWriterCloseGuard {
    fn new(gauge: Arc<LedgerGaugeCells>, capacity: Arc<TxQueueCapacity>) -> Self {
        Self {
            gauge,
            capacity,
            closed: false,
        }
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.gauge.closed.store(true, Ordering::Release);
        self.capacity.close();
        self.closed = true;
    }
}

impl Drop for TxWriterCloseGuard {
    fn drop(&mut self) {
        self.close();
    }
}

/// 只有 IoWorker 持有；send 後 writer 不再接新 job。
pub struct TxWriterStop(pub(crate) crossbeam_channel::Sender<()>);

impl TxWriterStop {
    pub fn send(&self) {
        let _ = self.0.try_send(());
    }
}

struct TxWriter {
    com: String,
    writer: Box<dyn SerialWriter>,
    cancel: CancelToken,
    fence: Arc<Fence>,
    wal: Arc<WalWriter>,
    epoch: u64,
    control: ControlSender,
    passive_rx: Option<Arc<RxShared>>,
    jobs: crate::lane::BoxReceiver<TxJob>,
    settle: Receiver<OpId>,
    stop: Receiver<()>,
    gauge: Arc<LedgerGaugeCells>,
    capacity: Arc<TxQueueCapacity>,
    rx: Arc<crate::uart_bridge::RxShared>,
    clock: Arc<dyn Clock>,
    /// P8 Task 5：echo-ACK 節流的未結聚合緩衝（插入序；≤ [`TX_AGGREGATE_OPEN_MAX`] 個鍵、每鍵 ≤ `max_bytes`）。
    aggregates: IndexMap<AggregateKey, Vec<u8>>,
}

/// TxWriter 出列檢查的結果（P8 Task 5 加入聚合上限）。
enum Precheck {
    /// `Append` 會讓聚合緩衝超出界線（程式錯誤）：不提交、零 TX。
    AggregateOverflow(PalError),
    Refused(FenceReject),
    Admitted,
}

/// 0 byte 即中止的寫入（`Completed(0)`、無 fence 拒絕原因，PAL 於提交前檢查到 cancel）重驗授權後的收斂：
/// fence 已拒絕（drain 先凍結再 cancel）→ `NotSubmitted`＋該原因，對齊 Python 提交點的 `_tx_frozen` 檢查
/// （`TxIncompleteError("not_submitted", 0, N, "draining")`）；否則原樣保留（審查 F92：self-test 與 release 競態下
/// 曾回 `tx incomplete: completed 0/23 [Errno 125] Operation canceled`，與 golden `not_submitted … draining` 不符）。
pub fn reclassify_unsubmitted(
    result: TxResult,
    reject: Option<FenceReject>,
    recheck: Result<(), FenceReject>,
) -> (TxResult, Option<FenceReject>) {
    match (&result.outcome, reject, recheck) {
        (TxOutcome::Completed(0), None, Err(reason)) => (
            TxResult {
                outcome: TxOutcome::NotSubmitted,
                error: None,
            },
            Some(reason),
        ),
        _ => (result, reject),
    }
}

impl TxWriter {
    fn publish_gauge(&self, ledger: &TxLedger) {
        self.gauge.publish(ledger);
    }

    fn wal_append_error(&self, append: &WalAppend) -> Option<PalError> {
        append.loss_flag.then(|| {
            let message = self
                .wal
                .health()
                .last_write_error
                .unwrap_or_else(|| format!("WAL append {} failed", append.seq));
            PalError::plain(PalErrorKind::Io, message)
        })
    }

    /// `Append` 會讓緩衝超出界線時回錯誤（程式錯誤，零 TX）：超過該行命令長度，或新開鍵時已達未結上限。
    fn aggregate_overflow(&self, key: &AggregateKey, len: usize) -> Option<PalError> {
        let buffered = self.aggregates.get(key).map(Vec::len);
        let over_line = buffered.unwrap_or(0).saturating_add(len) > key.max_bytes;
        let over_open = buffered.is_none() && self.aggregates.len() >= TX_AGGREGATE_OPEN_MAX;
        (over_line || over_open).then(|| {
            PalError::plain(
                PalErrorKind::InvalidInput,
                format!(
                    "TX aggregate overflow（op={} buffered={} add={len} max={} open={}）",
                    key.op_id.0,
                    buffered.unwrap_or(0),
                    key.max_bytes,
                    self.aggregates.len()
                ),
            )
        })
    }

    /// 把 `key` 的緩衝以一筆 TX 寫入 WAL 並清除；緩衝為空或不存在時不寫。寫入失敗記進該 op 的 `wal_gaps`
    /// （op 已結算則進 `unresolved_gaps`），由 `IoWorker::finish_async` 併入回條的 `unrecorded`。
    fn write_aggregate(&mut self, key: &AggregateKey, ledger: &mut TxLedger) -> Option<WalAppend> {
        let buffer = self.aggregates.shift_remove(key)?;
        if buffer.is_empty() {
            return None;
        }
        let append = self.wal.append(WalAppendReq {
            com: &self.com,
            dir: "TX",
            source: &key.source,
            payload: &buffer,
            cmd_id: key.cmd_id.as_deref(),
            loss_flag: false,
            meta: None,
        });
        let error = self.wal_append_error(&append);
        match ledger.ops.get_mut(&key.op_id) {
            Some(op) => op.record_wal_append(key.op_id, "TX", buffer.len(), &append, error),
            None if append.loss_flag => ledger.push_unresolved(EvidenceGap {
                op_id: Some(key.op_id),
                dir: "TX",
                len: buffer.len(),
                error: error
                    .unwrap_or_else(|| PalError::plain(PalErrorKind::Io, "WAL append failed")),
            }),
            None => {}
        }
        Some(append)
    }

    /// `AggregateOp::Finish`：不提交任何 bytes、不經 Fence（凍結後仍須能落已確認 slice 的證據）。
    fn finish_aggregate(&mut self, job: TxJob, ledger: &mut TxLedger) {
        let Some(AggregateOp::Finish(key)) = job.aggregate.as_ref() else {
            return;
        };
        let error = (!job.payload.is_empty()).then(|| {
            PalError::plain(
                PalErrorKind::InvalidInput,
                "TX aggregate Finish 不得帶 payload（未提交）",
            )
        });
        let wal = self.write_aggregate(key, ledger);
        let outcome = if error.is_some() {
            TxOutcome::NotSubmitted
        } else {
            TxOutcome::Completed(0)
        };
        let report = TxReport {
            op_id: job.permit.op_id,
            epoch: self.epoch,
            result: TxResult { outcome, error },
            wal,
            reject: None,
        };
        if job.reply.send(report).is_err() {
            if let Some(op) = ledger.ops.get_mut(&job.permit.op_id) {
                op.reply_lost = true;
            }
        }
    }

    /// P8 Task 5：writer 收尾（交回 `SerialWriter`、進而組 `WorkerStoppedReceipt`）之前，把每個未結緩衝寫成一筆
    /// TX（§5.2.4／SC-07：回條必晚於已確認 TX 的證據；shutdown 時同理先於 WAL 關閉）。寫入失敗依
    /// [`TxWriter::write_aggregate`] 記入帳本，成為回條的 `unrecorded`。
    fn flush_open_aggregates(&mut self, ledger: &mut TxLedger) {
        let keys: Vec<AggregateKey> = self.aggregates.keys().cloned().collect();
        for key in keys {
            let _ = self.write_aggregate(&key, ledger);
        }
    }

    /// 測試決定性（二）：以停放狀態等三個 channel 任一就緒（不取出），就緒後回到忙再由 `select_biased!` 取出，
    /// 沒有「已取出、仍記為停放」的空窗。停放述詞為任一 channel 非空。
    #[cfg(feature = "test-fakes")]
    fn settle_wait_ready(&self) {
        use sw_pal::fakes::settle::{bound, park, wait_until_pending, ParkSpec};
        if !bound() {
            return;
        }
        let pending = || !self.jobs.is_empty() || !self.settle.is_empty() || !self.stop.is_empty();
        wait_until_pending(pending, || {
            let (jobs, settle, stop) = (self.jobs.clone(), self.settle.clone(), self.stop.clone());
            let _park = park(ParkSpec::new("TxWriter 等 job").pending(move || {
                !jobs.is_empty() || !settle.is_empty() || !stop.is_empty()
            }));
            let mut select = crossbeam_channel::Select::new();
            select.recv(&self.stop);
            select.recv(&self.settle);
            select.recv(self.jobs.raw());
            select.ready();
            true
        });
    }

    fn run(mut self) -> (Box<dyn SerialWriter>, TxLedger) {
        let mut close_guard = TxWriterCloseGuard::new(
            Arc::clone(&self.gauge),
            Arc::clone(&self.capacity),
        );
        let mut ledger = TxLedger {
            epoch: self.epoch,
            ..TxLedger::default()
        };
        loop {
            #[cfg(feature = "test-fakes")]
            self.settle_wait_ready();
            let job = crossbeam_channel::select_biased! {
                recv(self.stop) -> _ => break,
                recv(self.settle) -> settled => match settled {
                    Ok(op_id) => {
                        ledger.settle(op_id);
                        self.publish_gauge(&ledger);
                        continue;
                    }
                    Err(_) => break,
                },
                recv(self.jobs.raw()) -> queued => match queued {
                    Ok(job) => {
                        #[cfg(feature = "test-fakes")]
                        self.capacity.panic_before_capacity_notify_for_test();
                        self.capacity.notify_capacity();
                        *job
                    }
                    Err(_) => break,
                },
            };
            // 測試決定性（二）步驟 1：延遲注入點（test-fakes）：取出 job 之後、寫入之前。
            #[cfg(feature = "test-fakes")]
            sw_pal::fakes::settle::delay(sw_pal::fakes::settle::DelayPoint::Tx);
            if matches!(job.aggregate, Some(AggregateOp::Finish(_))) {
                self.finish_aggregate(job, &mut ledger);
                self.publish_gauge(&ledger);
                continue;
            }

            if !ledger.ops.contains_key(&job.permit.op_id) && ledger.ops.len() >= TX_LEDGER_LIVE_MAX
            {
                if !ledger.saturated {
                    ledger.saturated = true;
                    let _ = self.control.send(ControlEvent::UartIoError {
                        epoch: self.epoch,
                        reason: "TX_LEDGER_SATURATED".into(),
                    });
                }
                let _ = job.reply.send(TxReport {
                    op_id: job.permit.op_id,
                    epoch: self.epoch,
                    result: TxResult {
                        outcome: TxOutcome::NotSubmitted,
                        error: None,
                    },
                    wal: None,
                    reject: Some(FenceReject::Frozen),
                });
                self.publish_gauge(&ledger);
                continue;
            }

            let append_key = match job.aggregate.as_ref() {
                Some(AggregateOp::Append(key)) => Some(key.clone()),
                _ => None,
            };
            let overflow = append_key
                .as_ref()
                .and_then(|key| self.aggregate_overflow(key, job.payload.len()));
            // RX 允許延後通知；TX 出列前須刷新，且每次 OS 提交仍重驗。
            let gate = WalCheckedSubmitGate {
                inner: FenceSubmitGate { fence: &self.fence, permit: &job.permit, last_reject: Cell::new(None) },
                wal: &self.wal,
            };
            gate.refresh_health();
            // 出列檢查用來快速拒絕；真正授權仍由每次 OS 提交的 gate 在 Fence 鎖內重驗。
            let precheck = match overflow {
                Some(error) => Precheck::AggregateOverflow(error),
                None => match self.fence.with(|state| Fence::admit(state, &job.permit)) {
                    Err(reason) => Precheck::Refused(reason),
                    Ok(()) => Precheck::Admitted,
                },
            };
            let (result, reject, human_secret_len) = match precheck {
                Precheck::AggregateOverflow(error) => (
                    TxResult {
                        outcome: TxOutcome::NotSubmitted,
                        error: Some(error),
                    },
                    None,
                    0,
                ),
                Precheck::Refused(reason) => (
                    TxResult {
                        outcome: TxOutcome::NotSubmitted,
                        error: None,
                    },
                    Some(reason),
                    0,
                ),
                Precheck::Admitted => {
                    let passive_tx_start = self
                        .passive_rx
                        .as_ref()
                        .and_then(|rx| rx.begin_passive_tx(self.epoch));
                    let human_tx = !job.payload.is_empty()
                        && is_trusted_human_tx(job.permit.class);
                    let command_tx = !job.payload.is_empty()
                        && job.permit.class == TxClass::Command;
                    // issue 264 H4：interactive_send 對半行的作用以送出當下的狀態與 RX 邊界為準。
                    let lease_tx = !job.payload.is_empty()
                        && job.permit.class == TxClass::LeaseOwner;
                    let lease_submit = lease_tx
                        .then(|| self.rx.lease_tx_submit(job.permit.epoch))
                        .flatten();
                    let mut write = || {
                        let result = if human_tx || command_tx {
                            let observed_gate = ObservedTxSubmitGate {
                                inner: &gate.inner,
                                rx: &self.rx,
                                clock: &*self.clock,
                                human_payload: human_tx.then_some(job.payload.as_slice()),
                                human_raw_input: is_raw_human_input(job.permit.class),
                                command_op_id: command_tx.then_some(job.permit.op_id.0),
                                command_boundary_recorded: Cell::new(false),
                                accepted_human_bytes: Cell::new(0),
                                human_observation_unknown: Cell::new(false),
                                human_line: human_tx.then(|| human_line_tx(&job.permit)),
                            };
                            self.writer
                                .write_gated(&job.payload, &self.cancel, &observed_gate)
                        } else {
                            self.writer.write_gated(&job.payload, &self.cancel, &gate)
                        };
                        let confirmed = confirmed_bytes(&result.outcome);
                        let unknown = matches!(&result.outcome, TxOutcome::Unknown { .. });
                        (result, confirmed, unknown)
                    };
                    let (result, human_secret_len, _) = if human_tx {
                        if let Some(snapshot) = job
                            .permit
                            .secret_tx
                            .as_ref()
                            .and_then(|secret| secret.window_snapshot)
                        {
                            self.rx.with_human_tx_window_snapshot(
                                &job.payload,
                                self.epoch,
                                &*self.clock,
                                snapshot,
                                job.permit
                                    .secret_tx
                                    .as_ref()
                                    .and_then(|secret| secret.window_secret_range),
                                |_| write(),
                            )
                        } else {
                            let (result, confirmed, _) = write();
                            (result, 0, confirmed)
                        }
                    } else {
                        let (result, confirmed, _) = write();
                        (result, 0, confirmed)
                    };
                    let confirmed = confirmed_bytes(&result.outcome);
                    let unknown = matches!(&result.outcome, TxOutcome::Unknown { .. });
                    // issue 264 規則 E：回報帶著送出當下的連線世代（Fence 核對過的 permit），舊連線的回報不改新連線的
                    // 閘門狀態。
                    if !job.payload.is_empty() {
                        self.rx.note_line_tx(
                            job.permit.epoch,
                            &job.payload,
                            confirmed,
                            unknown,
                            is_raw_human_input(job.permit.class),
                            self.clock.mono_ns(),
                        );
                    }
                    if human_tx && is_raw_human_input(job.permit.class) {
                        self.rx.finish_human_raw_tx(
                            job.permit.epoch,
                            &job.payload,
                            confirmed,
                            unknown,
                            Some(human_line_tx(&job.permit)),
                        );
                    }
                    if command_tx {
                        self.rx
                            .finish_command_tx(job.permit.epoch, &job.payload, confirmed);
                    }
                    if lease_tx {
                        // issue 264 H4：只採用確認被接受的位元組（結果不明的尾段不清行，保守維持半行）。
                        let accepted = confirmed.min(job.payload.len());
                        self.rx
                            .finish_lease_tx(&job.payload[..accepted], lease_submit);
                    }
                    // 0 byte 即被 cancel（drain 先凍結 fence 再 cancel）時，重驗授權並以 fence 原因收斂。
                    let recheck = self.fence.with(|state| Fence::admit(state, &job.permit));
                    let (result, reject) =
                        reclassify_unsubmitted(result, gate.inner.last_reject.get(), recheck);
                    gate.inner.last_reject.set(reject);
                    if let (Some(rx), Some(started)) =
                        (self.passive_rx.as_ref(), passive_tx_start)
                    {
                        rx.finish_passive_tx(
                            started,
                            confirmed_bytes(&result.outcome),
                            matches!(result.outcome, TxOutcome::Unknown { .. }),
                            reject.is_some(),
                            self.clock.mono_ns(),
                        );
                    }
                    let submitted = confirmed_bytes(&result.outcome) > 0
                        || matches!(result.outcome, TxOutcome::Unknown { .. });
                    self.fence.with(|state| {
                        if state.in_flight.as_ref().map(|flight| flight.op_id)
                            == Some(job.permit.op_id)
                        {
                            state.in_flight = None;
                        }
                        // Python `_handle_reboot_command` 的 arm 不分 `human_line`／`agent`（session_manager.py:6430-6446）。
                        if submitted
                            && matches!(job.permit.class, TxClass::Command | TxClass::HumanLine)
                            && state.reboot_arm_op == Some(job.permit.op_id)
                        {
                            state.reboot_arm_op = None;
                            state.quiet_active = true;
                            state.reconfirm_pending = true;
                        }
                    });
                    (result, gate.inner.last_reject.get(), human_secret_len)
                }
            };

            let confirmed = confirmed_bytes(&result.outcome);
            let runtime_secret_meta_len = human_secret_len.min(confirmed).min(job.payload.len());
            let secret_meta_len = (runtime_secret_meta_len > 0)
                .then_some(runtime_secret_meta_len)
                .or_else(|| {
                    job.permit
                        .secret_tx
                        .as_ref()
                        .and_then(|secret| secret.meta_len)
                });
            let secret_meta_wal = if let Some(len) = secret_meta_len {
                let mut meta = PyDict::new();
                meta.insert("event", PyValue::from("secret_tx"));
                meta.insert("secret_len", PyValue::Int(PyInt::Small(len as i128)));
                Some(self.wal.append(WalAppendReq {
                    com: &self.com,
                    dir: "META",
                    source: &job.permit.source,
                    payload: b"",
                    cmd_id: job.permit.cmd_id.as_deref(),
                    loss_flag: false,
                    meta: Some(meta),
                }))
            } else {
                None
            };
            // P8 Task 5：`Append` 的確認 bytes 進聚合緩衝（`Finish`／收尾 flush 時一筆落 WAL），不單獨寫 TX。
            if let Some(key) = append_key.as_ref() {
                if confirmed > 0 {
                    let confirmed_payload_len = confirmed.min(job.payload.len());
                    self.aggregates
                        .entry(key.clone())
                        .or_default()
                        .extend_from_slice(&job.payload[..confirmed_payload_len]);
                }
            }
            let tx_wal = if job.permit.log
                && append_key.is_none()
                && confirmed > 0
            {
                let confirmed_payload_len = confirmed.min(job.payload.len());
                let explicit_log_start = job
                    .permit
                    .secret_tx
                    .as_ref()
                    .map(|secret| secret.log_skip_prefix.min(confirmed_payload_len))
                    .unwrap_or_default();
                let log_start = explicit_log_start
                    .max(human_secret_len.min(confirmed_payload_len));
                (confirmed_payload_len > log_start).then(|| {
                    self.wal.append(WalAppendReq {
                        com: &self.com,
                        dir: "TX",
                        source: &job.permit.source,
                        payload: &job.payload[log_start..confirmed_payload_len],
                        cmd_id: job.permit.cmd_id.as_deref(),
                        loss_flag: false,
                        meta: None,
                    })
                })
            } else {
                None
            };
            // 結果不明的 META 照 SC-07 寫（`Append` 亦然：Python 節流在例外分支先寫 META、finally 再記 TX）。
            let unknown_meta_wal =
                if job.permit.log || append_key.is_some() || job.permit.class == TxClass::HumanRaw {
                if let TxOutcome::Unknown { confirmed } = &result.outcome {
                    let requested = job.payload.len();
                    let confirmed = (*confirmed).min(requested);
                    let error = result
                        .error
                        .as_ref()
                        .map(|error| error.py_message.as_str())
                        .filter(|error| !error.is_empty())
                        .unwrap_or("unknown");
                    let mut meta = PyDict::new();
                    meta.insert("event", PyValue::from("tx_outcome_unknown"));
                    meta.insert(
                        "requested_bytes",
                        PyValue::Int(PyInt::Small(requested as i128)),
                    );
                    meta.insert(
                        "confirmed_bytes",
                        PyValue::Int(PyInt::Small(confirmed as i128)),
                    );
                    meta.insert(
                        "unknown_range",
                        PyValue::from(vec![
                            PyValue::Int(PyInt::Small(confirmed as i128)),
                            PyValue::Int(PyInt::Small(requested as i128)),
                        ]),
                    );
                    meta.insert("error", PyValue::from(error));
                    Some(self.wal.append(WalAppendReq {
                        com: &self.com,
                        dir: "META",
                        source: &job.permit.source,
                        payload: b"",
                        cmd_id: job.permit.cmd_id.as_deref(),
                        loss_flag: false,
                        meta: Some(meta),
                    }))
                } else {
                    None
                }
            } else {
                None
            };

            let op_id = job.permit.op_id;
            let op_ledger = ledger.ops.entry(op_id).or_default();
            op_ledger.record(&result);
            if let Some(append) = tx_wal.as_ref() {
                op_ledger.record_wal_append(
                    op_id,
                    "TX",
                    confirmed.min(job.payload.len()),
                    append,
                    self.wal_append_error(append),
                );
            }
            if let Some(append) = secret_meta_wal.as_ref() {
                op_ledger.record_wal_append(
                    op_id,
                    "META",
                    0,
                    append,
                    self.wal_append_error(append),
                );
            }
            if let Some(append) = unknown_meta_wal.as_ref() {
                op_ledger.record_wal_append(
                    op_id,
                    "META",
                    0,
                    append,
                    self.wal_append_error(append),
                );
            }

            let _ = self.control.send(ControlEvent::UartTxCompleted {
                epoch: self.epoch,
                op_id,
                confirmed_bytes: confirmed,
                unknown: matches!(result.outcome, TxOutcome::Unknown { .. }),
            });
            let report = TxReport {
                op_id,
                epoch: self.epoch,
                result,
                wal: tx_wal,
                reject,
            };
            #[cfg(feature = "test-fakes")]
            if is_trusted_human_tx(job.permit.class) {
                self.rx.human_tx_report_hook_for_test();
            }
            // 測試決定性（二）步驟 1：延遲注入點（test-fakes）：寫完之後、送 report 之前。
            #[cfg(feature = "test-fakes")]
            sw_pal::fakes::settle::delay(sw_pal::fakes::settle::DelayPoint::Tx);
            if job.reply.send(report).is_err() {
                op_ledger.reply_lost = true;
            }
            self.publish_gauge(&ledger);
        }

        // stop 前已抵達的結算先套用，再把尚在佇列的 job 以 Frozen 收斂。
        for op_id in self.settle.try_iter() {
            ledger.settle(op_id);
        }
        // P5-T14：先標記 closed，再收斂佇列；之後才送入的 job 由 `wait_report` 依 closed 旗標收尾。
        close_guard.close();
        let queued: Vec<TxJob> = self.jobs.try_iter().collect();
        for job in queued {
            // P8 Task 5：佇列中的 Finish 照常落 WAL（它不提交 bytes）；Append 與其他 job 一樣以 Frozen 收斂。
            if matches!(job.aggregate, Some(AggregateOp::Finish(_))) {
                self.finish_aggregate(job, &mut ledger);
                continue;
            }
            let op_id = job.permit.op_id;
            let known = ledger.ops.contains_key(&op_id);
            if known || ledger.ops.len() < TX_LEDGER_LIVE_MAX {
                ledger.ops.entry(op_id).or_default().not_submitted += 1;
            }
            if job
                .reply
                .send(TxReport {
                    op_id,
                    epoch: self.epoch,
                    result: TxResult {
                        outcome: TxOutcome::NotSubmitted,
                        error: None,
                    },
                    wal: None,
                    reject: Some(FenceReject::Frozen),
                })
                .is_err()
            {
                if let Some(op_ledger) = ledger.ops.get_mut(&op_id) {
                    op_ledger.reply_lost = true;
                }
            }
        }
        self.flush_open_aggregates(&mut ledger);
        self.publish_gauge(&ledger);
        (self.writer, ledger)
    }
}

impl TxOpLedger {
    fn record(&mut self, result: &TxResult) {
        match &result.outcome {
            TxOutcome::NotSubmitted => self.not_submitted = self.not_submitted.saturating_add(1),
            TxOutcome::Completed(bytes) => {
                self.confirmed_bytes = self.confirmed_bytes.saturating_add(*bytes);
            }
            TxOutcome::Unknown { confirmed } => {
                self.confirmed_bytes = self.confirmed_bytes.saturating_add(*confirmed);
                self.unknown = true;
            }
        }
        if let Some(error) = &result.error {
            self.last_error = Some(error.clone());
        }
    }

    fn record_wal_append(
        &mut self,
        op_id: OpId,
        dir: &'static str,
        len: usize,
        append: &WalAppend,
        error: Option<PalError>,
    ) {
        self.wal_ok = (self.wal_ok || !append.loss_flag)
            && self.wal_gaps.is_empty()
            && self.wal_gaps_overflow.gaps == 0;
        if append.loss_flag {
            let gap = EvidenceGap {
                op_id: Some(op_id),
                dir,
                len,
                error: error
                    .unwrap_or_else(|| PalError::plain(PalErrorKind::Io, "WAL append failed")),
            };
            if self.wal_gaps.len() < TX_OP_WAL_GAPS_MAX {
                self.wal_gaps.push(gap);
            } else {
                self.wal_gaps_overflow.absorb_gap(&gap);
            }
            self.wal_ok = false;
        }
    }
}

impl TxLedger {
    /// 結算後移轉缺口，保留最新項目並將淘汰證據彙總。
    fn settle(&mut self, op_id: OpId) {
        let Some(op) = self.ops.shift_remove(&op_id) else {
            return;
        };
        self.settled_total = self.settled_total.saturating_add(1);
        self.gaps_overflow.absorb(&op.wal_gaps_overflow);
        for gap in op.wal_gaps {
            self.push_unresolved(gap);
        }
    }

    /// 已結算 op 的證據缺口（FIFO，滿時最舊者合併進 `gaps_overflow`）。
    fn push_unresolved(&mut self, gap: EvidenceGap) {
        if self.unresolved_gaps.len() == TX_LEDGER_UNRESOLVED_GAPS_MAX {
            if let Some(removed) = self.unresolved_gaps.pop_front() {
                self.gaps_overflow.absorb_gap(&removed);
            }
        }
        self.unresolved_gaps.push_back(gap);
    }
}

impl GapOverflow {
    fn absorb_gap(&mut self, gap: &EvidenceGap) {
        self.gaps = self.gaps.saturating_add(1);
        self.bytes = self.bytes.saturating_add(gap.len as u64);
        if self.first_op.is_none() {
            self.first_op = gap.op_id;
        }
        if gap.op_id.is_some() {
            self.last_op = gap.op_id;
        }
    }

    fn absorb(&mut self, other: &GapOverflow) {
        if other.gaps == 0 {
            return;
        }
        self.gaps = self.gaps.saturating_add(other.gaps);
        self.bytes = self.bytes.saturating_add(other.bytes);
        if self.first_op.is_none() {
            self.first_op = other.first_op;
        }
        if other.last_op.is_some() {
            self.last_op = other.last_op;
        }
    }
}

fn confirmed_bytes(outcome: &TxOutcome) -> usize {
    match outcome {
        TxOutcome::NotSubmitted => 0,
        TxOutcome::Completed(bytes) => *bytes,
        TxOutcome::Unknown { confirmed } => *confirmed,
    }
}

fn is_trusted_human_tx(class: TxClass) -> bool {
    matches!(
        class,
        TxClass::HumanRaw
            | TxClass::HumanReplay
            | TxClass::HumanLine
            | TxClass::HumanInteractiveOpen
    )
}

/// issue 364 R1：human TX 的開行身分；只有 raw owner console 與回放會開啟 human 行。
fn human_line_tx(permit: &TxPermit) -> crate::uart_bridge::HumanLineTx<'_> {
    crate::uart_bridge::HumanLineTx {
        op_id: permit.op_id.0,
        client_id: permit.source.strip_prefix("human:"),
        opens_lines: matches!(permit.class, TxClass::HumanRaw | TxClass::HumanReplay),
    }
}

fn is_raw_human_input(class: TxClass) -> bool {
    matches!(class, TxClass::HumanRaw | TxClass::HumanReplay | TxClass::LeaseOwner)
}

/// 啟動 TX writer thread（唯一呼叫 `SerialWriter::write_gated` 的地方）。
pub struct TxWriterContext {
    pub rx: Arc<crate::uart_bridge::RxShared>,
    pub epoch: u64,
    pub control: ControlSender,
    pub clock: Arc<dyn Clock>,
}

pub fn spawn_tx_writer(
    com: String,
    writer: Box<dyn SerialWriter>,
    cancel: CancelToken,
    fence: Arc<Fence>,
    wal: Arc<WalWriter>,
    context: TxWriterContext,
) -> (
    TxWriterHandle,
    TxWriterStop,
    JoinHandle<(Box<dyn SerialWriter>, TxLedger)>,
) {
    spawn_tx_writer_inner(com, writer, cancel, fence, wal, context, None)
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn spawn_tx_writer_observed(
    com: String,
    writer: Box<dyn SerialWriter>,
    cancel: CancelToken,
    fence: Arc<Fence>,
    wal: Arc<WalWriter>,
    epoch: u64,
    control: ControlSender,
    passive_rx: Arc<RxShared>,
    clock: Arc<dyn Clock>,
) -> (
    TxWriterHandle,
    TxWriterStop,
    JoinHandle<(Box<dyn SerialWriter>, TxLedger)>,
) {
    let context = TxWriterContext {
        rx: Arc::clone(&passive_rx),
        epoch,
        control,
        clock,
    };
    spawn_tx_writer_inner(
        com,
        writer,
        cancel,
        fence,
        wal,
        context,
        Some(passive_rx),
    )
}

#[allow(clippy::too_many_arguments)]
fn spawn_tx_writer_inner(
    com: String,
    writer: Box<dyn SerialWriter>,
    cancel: CancelToken,
    fence: Arc<Fence>,
    wal: Arc<WalWriter>,
    context: TxWriterContext,
    passive_rx: Option<Arc<RxShared>>,
) -> (
    TxWriterHandle,
    TxWriterStop,
    JoinHandle<(Box<dyn SerialWriter>, TxLedger)>,
) {
    let (job_tx, job_rx) = crate::lane::box_bounded(64);
    let (settle_tx, settle_rx) = crossbeam_channel::bounded(TX_SETTLE_QUEUE_MAX);
    let (stop_tx, stop_rx) = crossbeam_channel::bounded(1);
    let gauge = Arc::new(LedgerGaugeCells::default());
    let capacity = TxQueueCapacity::new();
    let TxWriterContext {
        rx,
        epoch,
        control,
        clock,
    } = context;
    let handle = TxWriterHandle {
        jobs: job_tx,
        settle: settle_tx,
        gauge: gauge.clone(),
        capacity: capacity.clone(),
        fence: fence.clone(),
        #[cfg(feature = "test-fakes")]
        settle_tracker: clock.settle_tracker(),
    };
    let stop = TxWriterStop(stop_tx);
    let worker = TxWriter {
        com,
        writer,
        cancel,
        fence,
        wal,
        epoch,
        control,
        passive_rx,
        jobs: job_rx,
        settle: settle_rx,
        stop: stop_rx,
        gauge,
        capacity,
        rx,
        clock,
        aggregates: IndexMap::new(),
    };
    // 測試決定性（二）：TxWriter 是靜止判定的單位；在交出端登記，執行緒啟動之前即算忙。
    #[cfg(feature = "test-fakes")]
    let settle_unit = worker
        .clock
        .settle_tracker()
        .map(|tracker| tracker.unit(format!("tx {}#{}", worker.com, worker.epoch)));
    let join = std::thread::spawn(move || {
        #[cfg(feature = "test-fakes")]
        let _settle_bound = settle_unit.as_ref().map(sw_pal::fakes::settle::Unit::bind);
        worker.run()
    });
    (handle, stop, join)
}
