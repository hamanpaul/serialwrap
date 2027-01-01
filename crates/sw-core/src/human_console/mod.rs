//! Human console（P6 Slice 2.2；07-slice22-console.md）。
//!
//! 狀態決策全部在 `SessionCore`：ownership、line editor、DeferredBuffer、human TX lane 都是 `HumanConsoleState` 的欄位；
//! I/O 由每 session 一條 `ConsoleHub` thread 負責（`hub.rs`）。Task 1 骨架：型別與簽章凍結，行為由 Task 2～10 實作。

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;

use sw_proto::constants::DEFERRED_INPUT_MAX_BYTES;

use crate::deferred::DeferredBuffer;
use crate::Mono;

pub mod hub;
pub mod human_tx;
pub mod line_editor;
pub mod line_mode;
pub mod out_ring;
pub mod ownership;

use human_tx::HumanLane;
use line_editor::LineEditor;
use ownership::OwnershipState;

/// console 的承接方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleTransportKind {
    Pty,
    TcpTelnet,
    Com0com,
}

/// 密碼提示期間開始、還沒結束的一行。
#[derive(Debug, Clone)]
pub struct PasswordLine {
    pub input_epoch: u64,
    /// 這一行目前的 byte 數（退格扣一）；歸零就不再算密碼。
    pub typed: usize,
    pub secret_tx: crate::tx_writer::SecretTx,
}

/// 一個 console 的 core 側紀錄。
#[derive(Debug, Clone)]
pub struct ConsoleRecord {
    pub client_id: String,
    pub client_lifetime: u64,
    pub label: String,
    pub vtty: String,
    pub kind: ConsoleTransportKind,
    pub internal: bool,
    pub attached_at: Mono,
    pub line: LineEditor,
    /// 行編輯器最後一次收到字時的輸入世代（issue 492：世代已變的半行不得接到新的輸入前面）。
    pub line_epoch: u64,
    /// 目前這一行有字是在密碼提示期間打的：不論之後由哪條路送出，整行照 secret 處理。
    pub line_secret: Option<crate::tx_writer::SecretTx>,
    /// 正在打的一行是在密碼提示期間開始的。
    pub password_line: Option<PasswordLine>,
}

/// 07 D-22：回放保留；`remaining`＝本 hold 尚未結算的 HumanReplay 數。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayHold {
    pub hold_id: u64,
    pub remaining: usize,
    pub revoked: bool,
}

/// `ConsoleScan` 的來源（07 D-09）。
#[derive(Debug, Clone)]
pub enum ScanSource {
    Rpc,
    Hub,
}

/// `/proc` 掃描快照（在 actor thread 之外取得，07 D-09）。
#[derive(Debug, Clone)]
pub struct ConsoleScanSnapshot {
    pub held: Option<HashSet<String>>,
    pub taken_at: Mono,
}

/// `SessionCore` 的 human console 欄位集合。
#[derive(Debug)]
pub struct HumanConsoleState {
    pub consoles: IndexMap<String, ConsoleRecord>,
    pub primary_client_id: Option<String>,
    pub ownership: OwnershipState,
    /// 私有（07 D-02）：其他 Phase 只能經 `SessionCore::invalidate_human_input` 影響。
    deferred: DeferredBuffer,
    pub lane: HumanLane,
    pub peer_present: HashMap<String, bool>,
    pub next_lifetime: u64,
    /// 07 D-20。
    pub vtty_cache: Option<String>,
    /// 07 D-22。
    pub replay_hold: Option<ReplayHold>,
    pub next_hold_id: u64,
    /// 07 D-22(4)。
    pub replay_after_revoked: bool,
    /// TCP console 後端（SC-28 tcp／Windows）：SessionPublic 恆輸出 `console_endpoint`（Python `not _pty_available()`）。
    pub tcp_console: bool,
    /// 目前 bridge 的 listener 端點（`uart_io.py` `_console_endpoint`；bridge 停止時清為 None）。
    pub console_endpoint: Option<String>,
    /// 已送出的 `Effect::ConsoleCloseAll` 次數（與 hub 的 close 世代一一對應；sol 補審 High #2）。
    pub close_gen: u64,
}

impl HumanConsoleState {
    pub fn new() -> HumanConsoleState {
        HumanConsoleState {
            consoles: IndexMap::new(),
            primary_client_id: None,
            ownership: OwnershipState::default(),
            deferred: DeferredBuffer::new(DEFERRED_INPUT_MAX_BYTES),
            lane: HumanLane::default(),
            peer_present: HashMap::new(),
            next_lifetime: 0,
            vtty_cache: None,
            replay_hold: None,
            next_hold_id: 0,
            replay_after_revoked: false,
            tcp_console: false,
            console_endpoint: None,
            close_gen: 0,
        }
    }

    /// 07 D-02：只供 `SessionCore` 使用（crate 內）。
    pub(crate) fn deferred_mut(&mut self) -> &mut DeferredBuffer {
        &mut self.deferred
    }

    /// 取出全部可回放項目（client 存活且 lifetime 相符者；07 D-07 規則 4）。
    pub(crate) fn take_replay(
        &mut self,
        current_epoch: u64,
    ) -> Vec<crate::deferred::ClassifiedReplay> {
        let consoles = &self.consoles;
        let live = |cid: &str, life: u64| consoles.get(cid).is_some_and(|c| c.client_lifetime == life);
        self.deferred.take_classified_replay(current_epoch, &live)
    }

    /// 07 D-15(4)：只取出某 client 的可回放項目。
    pub(crate) fn take_replay_for(
        &mut self,
        client_id: &str,
        current_epoch: u64,
    ) -> Vec<crate::deferred::ClassifiedReplay> {
        let consoles = &self.consoles;
        let live = |cid: &str, life: u64| consoles.get(cid).is_some_and(|c| c.client_lifetime == life);
        self.deferred
            .take_classified_replay_for(client_id, current_epoch, &live)
    }

    /// 唯讀查詢（SessionCore 與測試的 `deferred_len`）。
    pub fn deferred_len_for(&self, client_id: &str) -> usize {
        self.deferred.len_for(client_id)
    }

    /// 這個 console（同一次連線）較早的字已轉為孤兒輸入、還沒送出：lease 過期時還連著的人會這樣。
    pub(crate) fn deferred_has_orphan_of(&self, client_id: &str, lifetime: u64) -> bool {
        self.deferred.has_orphan_of(client_id, lifetime)
    }

    pub(crate) fn deferred_is_empty(&self) -> bool {
        self.deferred.is_empty()
    }

    /// issue 355：是否有孤兒輸入。
    pub(crate) fn deferred_has_orphans(&self) -> bool {
        self.deferred.earliest_orphan_at().is_some()
    }

    /// issue 355：最早的孤兒離線時刻。
    pub(crate) fn earliest_orphan_at(&self) -> Option<crate::Mono> {
        self.deferred.earliest_orphan_at()
    }

    pub(crate) fn deferred_summary_for(&self, client_id: &str) -> Option<(u64, u64, usize)> {
        self.deferred.entry_summary_for(client_id)
    }

    /// 該 client 是否仍存在且 lifetime 相符。
    pub fn is_live(&self, client_id: &str, lifetime: u64) -> bool {
        self.consoles
            .get(client_id)
            .is_some_and(|c| c.client_lifetime == lifetime)
    }

    /// p279：目前 active／suspended／pending raw owner 中仍存活的 TCP Telnet client。
    /// PTY 與 com0com 不參與此鏡像；順序遵守 ownership 的優先層次，不另行授予 raw owner。
    pub(crate) fn live_tcp_raw_owner(&self) -> Option<(String, u64)> {
        [
            self.ownership.interactive_owner.as_deref(),
            self.ownership.suspended_owner.as_deref(),
            self.ownership.pending_owner.as_deref(),
        ]
        .into_iter()
        .flatten()
        .find_map(|owner| {
            let client_id = owner.strip_prefix("human:").filter(|id| !id.is_empty())?;
            let console = self.consoles.get(client_id)?;
            (console.kind == ConsoleTransportKind::TcpTelnet
                && self.is_live(client_id, console.client_lifetime)
                && self.peer_present.get(client_id).copied().unwrap_or(true))
                .then(|| (owner.to_string(), console.client_lifetime))
        })
    }

    /// 配下一個 `client_lifetime`（同 id 重新連入亦不同）。
    pub fn alloc_lifetime(&mut self) -> u64 {
        self.next_lifetime = self.next_lifetime.saturating_add(1);
        self.next_lifetime
    }

    /// 移除 console；primary 轉移給剩下的第一個（Python `_drop_console_client`／`detach_console`）。
    pub fn remove_console(&mut self, client_id: &str) -> Option<ConsoleRecord> {
        let rec = self.consoles.shift_remove(client_id)?;
        if self.primary_client_id.as_deref() == Some(client_id) {
            self.primary_client_id = self.consoles.keys().next().cloned();
        }
        self.peer_present.remove(client_id);
        Some(rec)
    }
}

impl Default for HumanConsoleState {
    fn default() -> Self {
        HumanConsoleState::new()
    }
}
