//! P6 Task 6：`SessionCore` 的 human console 狀態機（07 D-02、D-03、D-15、D-19、D-22）。
//!
//! 與 06 `session_core.rs` 分檔以降低兩 Phase 的合併衝突；本檔是 `session_core` 的子模組，可直接操作
//! `SessionCore` 的私有欄位。所有 ownership、DeferredBuffer、human TX lane 與回放保留的決策都在這裡；
//! I/O 只以 `Effect` 輸出（`HumanTx`、`ConsoleOut`、`ConsoleClose*`、`ConsoleAdopt`、`Warn`）。

use std::sync::atomic::Ordering;

use sw_pal::traits::TxOutcome;
use sw_proto::pycompat::uuid4_hex;
use sw_proto::pydict;
use sw_proto::pyjson::{PyInt, PyValue};

use super::*;
use crate::arbiter::{SubmitOrigin, SubmitReq};
use crate::deferred::{ClassifiedReplay, DeferOutcome, OrphanDrop, OrphanMark, Replay};
use crate::human_console::human_tx::{BacklogItem, BacklogKind, HumanTxTag, InFlightJob};
use crate::human_console::line_mode::human_console_mode;
use crate::human_console::ownership::InputRoute;
use crate::human_console::{ConsoleRecord, ConsoleScanSnapshot, ConsoleTransportKind, PasswordLine, ReplayHold};
use crate::human_console::line_editor::LineEditor;
use crate::tx_writer::{HumanSecretRange, SecretTx, TxClass, TxReport};

#[cfg(feature = "test-fakes")]
static INPUT_CLASSIFICATION_PROBES: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, crossbeam_channel::Sender<usize>>>,
> = std::sync::OnceLock::new();

/// 只供 `test-fakes` 使用：等待指定 console 的下一筆輸入完成 secret 分類。
#[cfg(feature = "test-fakes")]
pub struct ConsoleInputClassificationProbe {
    client_id: String,
    receiver: crossbeam_channel::Receiver<usize>,
}

#[cfg(feature = "test-fakes")]
impl ConsoleInputClassificationProbe {
    /// 登記單一 client 的分類同步點。
    pub fn register(client_id: &str) -> Self {
        let (sender, receiver) = crossbeam_channel::bounded(1);
        let previous = INPUT_CLASSIFICATION_PROBES
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(client_id.to_string(), sender);
        assert!(previous.is_none(), "同一 console client 不可重複登記分類同步點");
        Self {
            client_id: client_id.to_string(),
            receiver,
        }
    }

    /// 等待 actor 分類完成並回傳此輸入的 secret byte 數。
    pub fn recv_timeout(
        &self,
        timeout: std::time::Duration,
    ) -> Result<usize, crossbeam_channel::RecvTimeoutError> {
        self.receiver.recv_timeout(timeout)
    }
}

#[cfg(feature = "test-fakes")]
impl Drop for ConsoleInputClassificationProbe {
    fn drop(&mut self) {
        if let Some(probes) = INPUT_CLASSIFICATION_PROBES.get() {
            probes
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&self.client_id);
        }
    }
}

#[cfg(feature = "test-fakes")]
fn notify_input_classified(client_id: &str, secret_len: usize) {
    let sender = INPUT_CLASSIFICATION_PROBES
        .get()
        .and_then(|probes| {
            probes
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(client_id)
                .cloned()
        });
    if let Some(sender) = sender {
        let _ = sender.try_send(secret_len);
    }
}

/// D-19 限速表上限（超過時整批清空；只影響 WARNING 次數）。
const DROP_WARN_KEYS_MAX: usize = 1024;

/// issue 355（O6）：孤兒輸入自離線時刻起的保留上限（常數，不可設定）。
pub(super) const ORPHAN_INPUT_MAX_AGE_NS: Mono = 30_000_000_000;

/// issue 355：line-buffer console 孤兒整行的組行狀態。`contrib` 為目前這一行各來源段的 secret 判定（保留每段原判定，
/// 不只看帶終止符的最後一段）；`bytes` 為目前這一行已收下的原始位元組數（丟棄紀錄用，不含內容）。
struct OrphanLineAssembly {
    client_id: String,
    client_lifetime: u64,
    input_epoch: u64,
    mark: OrphanMark,
    editor: LineEditor,
    contrib: Vec<Option<SecretTx>>,
    bytes: usize,
}

impl OrphanLineAssembly {
    /// 一行的 secret 判定：任一來源段在接收當下處於密碼窗口，整行照 secret 處理（line 命令以整行為遮罩單位，
    /// 不能只遮一部分）；都不是時沿用最後一段（帶終止符者）的判定，與 live line 路徑相同。
    fn line_secret(&self) -> Option<SecretTx> {
        self.contrib
            .iter()
            .flatten()
            .find(|secret| {
                secret
                    .window_snapshot
                    .and_then(|snapshot| snapshot.generation())
                    .is_some()
            })
            .cloned()
            .or_else(|| self.contrib.last().cloned().flatten())
    }

    /// 結束目前這一行：回傳其丟棄摘要並清空累計。
    fn take_drop(&mut self) -> OrphanDrop {
        self.contrib.clear();
        OrphanDrop {
            client_id: self.client_id.clone(),
            client_lifetime: self.client_lifetime,
            input_epoch: self.input_epoch,
            bytes: std::mem::take(&mut self.bytes),
        }
    }
}

/// issue 355（O10）：已交給命令佇列、尚未開始執行（StartOp）的孤兒整行；`drop` 為丟棄紀錄所需的摘要（不含內容）。
pub(super) struct QueuedOrphanLine {
    cmd_id: String,
    mark: OrphanMark,
    drop: OrphanDrop,
}

/// D-06：arbiter 拒絕時寫 WARNING 的錯誤碼集合。
const LINE_REJECT_WARN_CODES: [&str; 3] = ["CMD_TOO_LONG", "SESSION_QUEUE_FULL", "SESSION_NOT_READY"];

fn console_input_segment_end(bytes: &[u8], start: usize) -> usize {
    let Some(relative_end) = bytes[start..]
        .iter()
        .position(|byte| matches!(byte, b'\r' | b'\n'))
    else {
        return bytes.len();
    };
    let end = start + relative_end + 1;
    if matches!(
        (bytes[end - 1], bytes.get(end)),
        (b'\r', Some(&b'\n')) | (b'\n', Some(&b'\r'))
    ) {
        end + 1
    } else {
        end
    }
}

/// 這筆輸入是在密碼提示期間打的。
fn typed_in_password_window(secret_tx: &SecretTx) -> bool {
    secret_tx.window_snapshot.and_then(|snapshot| snapshot.generation()).is_some()
}

fn classify_raw_secret_range(bytes: &[u8], secret_tx: &mut SecretTx) {
    let active = secret_tx
        .window_snapshot
        .and_then(|snapshot| snapshot.generation())
        .is_some();
    let first_line_byte = bytes
        .iter()
        .position(|byte| matches!(byte, b'\r' | b'\n'));
    let line_end = first_line_byte.map(|offset| offset + 1);
    let secret_len = if !active {
        0
    } else {
        match first_line_byte {
            Some(0) => 0,
            Some(_) => console_input_segment_end(bytes, 0),
            None => bytes.len(),
        }
    };
    secret_tx.window_secret_range = Some(HumanSecretRange { secret_len, line_end });
}

impl SessionCore {
    // ---------------- 公開入口（07 Task 6 Produces） ----------------

    /// 07 Task 6：admission 關；agent 且有 human lease 時 suspend；先撤銷 `replay_auth`（D-22(4)）。
    pub fn fg_begin(&mut self, source_is_agent: bool, fx: &mut Effects) -> FgAdmission {
        let _ = fx;
        self.revoke_replay();
        self.set_human_admission(false);
        let mut suspended_human = false;
        if source_is_agent && self.lease.as_ref().is_some_and(|l| l.is_human()) {
            let before = self.human.ownership.interactive_owner.clone();
            self.human.ownership.suspend();
            self.after_owner_change(before);
            suspended_human = true;
        }
        FgAdmission { suspended_human }
    }

    /// 07 Task 6：resume（若 suspend）→ admission 開；依序回放（建立 D-22 hold）。
    pub fn fg_finish(&mut self, adm: FgAdmission, fx: &mut Effects) {
        if adm.suspended_human {
            self.resume_human();
        }
        // 輸入權與閘門都切換完才回放：回放可能讓排隊的命令起跑，之後再開閘門會把字放進那個命令。
        if self.set_human_admission(true) {
            self.replay_point(&mut fx.0);
        }
    }

    /// 07 Task 6：只 suspend（self-test、P8 file transfer）；先撤銷 `replay_auth`（D-22(4)）。
    pub fn human_suspend_begin(&mut self, fx: &mut Effects) -> bool {
        let _ = fx;
        self.revoke_replay();
        if !self.lease.as_ref().is_some_and(|l| l.is_human()) {
            return false;
        }
        let before = self.human.ownership.interactive_owner.clone();
        self.human.ownership.suspend();
        self.after_owner_change(before);
        true
    }

    /// 07 Task 6：回放時建立 D-22 hold。
    pub fn human_suspend_end(&mut self, suspended: bool, fx: &mut Effects) {
        if suspended && self.resume_human() {
            self.replay_point(&mut fx.0);
        }
    }

    /// 07 Task 6：BC-02 唯一入口（D-02）。遞增、fence 與 `input_epoch_pub` 在同一次 `Fence::with` 內完成。
    pub fn invalidate_human_input(&mut self, reason: InvalidateReason, fx: &mut Effects) {
        self.invalidate_input(reason, &mut fx.0);
    }

    /// human console 狀態（唯讀）。
    pub fn human_console(&self) -> &crate::human_console::HumanConsoleState {
        &self.human
    }

    /// 測試用：可變 human console 狀態（例如模擬 P8 的 `flash_mode`）。
    #[cfg(feature = "test-fakes")]
    pub fn human_console_mut(&mut self) -> &mut crate::human_console::HumanConsoleState {
        &mut self.human
    }

    /// `test-fakes`：建立一筆在途 human TX 與一筆同源 backlog，供完成回報交錯測試使用。
    #[cfg(feature = "test-fakes")]
    pub fn seed_human_lane_for_test(
        &mut self,
        first: Vec<u8>,
        backlog: Vec<u8>,
    ) -> Option<Vec<Effect>> {
        let client_id = self.human.primary_client_id.clone()?;
        let client_lifetime = self.human.consoles.get(&client_id)?.client_lifetime;
        let input_epoch = self.generations.input_epoch;
        let mut effects = Vec::new();
        let first_tag = HumanTxTag {
            seq: self.human.lane.next_seq(),
            client_id: client_id.clone(),
            client_lifetime,
            input_epoch,
            class: TxClass::HumanRaw,
            len: first.len(),
            secret_tx: None,
            orphan: None,
        };
        self.emit_human_tx(first_tag, None, first, &mut effects);
        let backlog_tag = HumanTxTag {
            seq: self.human.lane.next_seq(),
            client_id,
            client_lifetime,
            input_epoch,
            class: TxClass::HumanRaw,
            len: backlog.len(),
            secret_tx: None,
            orphan: None,
        };
        self.push_backlog(
            BacklogItem {
                tag: backlog_tag,
                payload: backlog,
                kind: BacklogKind::Input,
            },
            &mut effects,
        );
        Some(effects)
    }

    /// 測試用：DeferredBuffer 附加（D-02：產品路徑不得直接操作 deferred）。
    #[cfg(feature = "test-fakes")]
    pub fn seed_deferred_for_test(&mut self, client_id: &str, bytes: &[u8]) {
        let lifetime = self
            .human
            .consoles
            .get(client_id)
            .map(|c| c.client_lifetime)
            .unwrap_or_default();
        let epoch = self.generations.input_epoch;
        let _ = self
            .human
            .deferred_mut()
            .append(client_id, lifetime, epoch, epoch, bytes);
    }

    /// drain Phase 1 時記下的 human lease owner（05 §3.1 第 1 步）。
    pub fn retained_human_owner(&self) -> Option<&str> {
        self.retained_human.as_ref().map(|(owner, _, _)| owner.as_str())
    }

    /// Python `foreground_busy`：只有命令（含 mode=interactive 命令）與檔案傳輸（P8 Task 6，`kind="file"`）是前景
    /// operation；recover、self-test、interactive send 不設此旗標（審查 F27）。增補 #26：另計未撤銷的 `replay_hold`（D-22(2)）。
    pub fn foreground_busy(&self) -> bool {
        let command = self.foreground.as_ref().is_some_and(|grant| {
            matches!(
                self.pending_ops.get(&grant.op_id),
                Some(PendingOp::Command { .. } | PendingOp::InteractiveCmd { .. } | PendingOp::FileTransfer { .. })
            )
        });
        command || self.replay_hold_active()
    }

    /// 前景槽占用（任何前景 op，含 interactive send）或未撤銷的 `replay_hold`（D-22(2)）：佇列出列、
    /// open／attach 的 SESSION_BUSY 與 raw owner 判定用（P6 原 `foreground_busy` 語意）。
    pub(super) fn fg_slot_busy(&self) -> bool {
        self.foreground.is_some() || self.replay_hold_active()
    }

    pub(super) fn replay_hold_active(&self) -> bool {
        self.human.replay_hold.as_ref().is_some_and(|h| !h.revoked)
    }

    // ---------------- ownership 與 fence 同步 ----------------

    /// owner 實際改變時遞增 `owner_gen` 並在同一次 `Fence::with` 寫入（07 Task 6 Step 3 第 4 點）。
    pub(super) fn after_owner_change(&mut self, before: Option<String>) {
        if self.human.ownership.interactive_owner != before {
            self.bump_owner_gen();
        }
    }

    /// `set_interactive_owner` 的 core 入口；改為非 human owner 前先撤銷回放（D-22(4)，human 之間不撤銷 D-22(5)）。
    pub(super) fn human_set_owner(&mut self, owner: Option<&str>) {
        if owner.is_some_and(|o| !o.starts_with("human:")) {
            self.revoke_replay();
        }
        let before = self.human.ownership.interactive_owner.clone();
        self.human.ownership.set_interactive_owner(owner);
        self.after_owner_change(before);
    }

    /// admission 切換只寫 `fence.human_admission_blocked`，不動 `owner_gen`（D-02）；回 true＝此刻回放。
    fn set_human_admission(&mut self, allowed: bool) -> bool {
        let waiting = self.take_waiting_owner();
        let before = self.human.ownership.interactive_owner.clone();
        let crate::human_console::HumanConsoleState {
            consoles, ownership, ..
        } = &mut self.human;
        let replay = ownership.set_admission(allowed, &|c| consoles.contains_key(c));
        ownership.pending_owner = waiting.or(ownership.pending_owner.take());
        if let Some(lease) = self.lease.as_mut().filter(|lease| ownership.interactive_owner.as_ref() == Some(&lease.owner)) {
            lease.for_running_program = false;
        }
        self.deps
            .fence
            .with(|f| f.human_admission_blocked = !allowed);
        // pending human promote 屬 human 之間的 owner 變更（不撤銷），仍依 §5.3 遞增 owner_gen。
        self.after_owner_change(before);
        replay
    }

    /// issue 499：`owner` 是 console，而且它以行模式打的整行還在排隊。這時不給直接輸入權，否則之後打的字會比那幾行先到板子、
    /// 混成一行。lease 是為了操作執行中的程式時例外：要能立刻輸入。
    pub(super) fn queued_lines_go_first(&self, owner: &str) -> bool {
        let Some(console) = owner.strip_prefix("human:") else {
            return false;
        };
        if self.lease.as_ref().is_some_and(|lease| lease.for_running_program && lease.owner == owner) {
            return false;
        }
        self.queue.iter().chain(self.replay_parked.iter()).any(|queued| {
            matches!(&queued.req.origin, SubmitOrigin::HumanConsole { client_id } if client_id == console)
                && self.deps.registry.is_outstanding(&queued.cmd_id)
        })
    }

    /// 等輸入權的人還不能授予時先取出，授予動作做完再放回去繼續等。
    fn take_waiting_owner(&mut self) -> Option<String> {
        let owner = self.human.ownership.pending_owner.as_deref()?;
        if self.queued_lines_go_first(owner) { self.human.ownership.pending_owner.take() } else { None }
    }

    /// issue 499：`req` 是這個 lease 的主人自己先打的整行，他還在等它跑完才取得直接輸入權：照排隊順序執行。
    pub(super) fn is_line_awaited_by_lease_owner(&self, req: &SubmitReq) -> bool {
        let owner = self.human.ownership.pending_owner.as_deref();
        matches!(&req.origin, SubmitOrigin::HumanConsole { client_id } if owner == Some(format!("human:{client_id}").as_str()))
            && self.lease.as_ref().is_some_and(|lease| !lease.for_running_program && Some(lease.owner.as_str()) == owner)
    }

    /// 排隊的整行被取消或清掉、沒有命令會再結束時，在定期掃描補授。
    pub(super) fn grant_waiting_owner(&mut self) {
        let o = &self.human.ownership;
        if o.pending_owner.is_some() && !o.flash_mode && self.deferred_replay_context_open() && self.set_human_admission(true) {
            let mut fx = Vec::new();
            self.replay_point(&mut fx);
            self.fx_buf.extend(fx);
        }
    }

    /// resume；回 true＝最外層，呼叫端把其餘狀態切換完之後要回放。
    pub(super) fn resume_human(&mut self) -> bool {
        let waiting = self.take_waiting_owner();
        let before = self.human.ownership.interactive_owner.clone();
        let crate::human_console::HumanConsoleState {
            consoles, ownership, ..
        } = &mut self.human;
        let outer = ownership.resume(&|c| consoles.contains_key(c));
        ownership.pending_owner = waiting.or(ownership.pending_owner.take());
        self.after_owner_change(before);
        outer
    }

    // ---------------- BC-02 失效（D-02） ----------------

    fn record_console_input_rejection(
        &mut self,
        client_id: &str,
        lifetime: u64,
        reason: InvalidateReason,
        input_epoch: u64,
        bytes: usize,
        items: usize,
        fx: &mut Vec<Effect>,
    ) {
        self.warn_drop(client_id, reason.as_str(), input_epoch, bytes, fx);
        fx.push(Self::console_input_rejected_meta(
            client_id,
            lifetime,
            reason.as_str(),
            input_epoch,
            bytes,
            items,
        ));
    }

    /// issue 355（O5）：孤兒輸入每次被丟棄恰寫一筆 WARNING 與一筆 WAL META（不受 D-19 限速，不含輸入內容）；
    /// bytes 為 0 時不記錄。
    fn record_orphan_drop(&mut self, drop: &OrphanDrop, reason: &'static str, fx: &mut Vec<Effect>) {
        if drop.bytes == 0 {
            return;
        }
        fx.push(Effect::Warn(format!(
            "console 輸入因上下文失效丟棄（com={} client_id={} reason={reason} bytes={}）",
            self.profile.com, drop.client_id, drop.bytes
        )));
        fx.push(Self::console_input_rejected_meta(
            &drop.client_id,
            drop.client_lifetime,
            reason,
            drop.input_epoch,
            drop.bytes,
            1,
        ));
    }

    /// 把 lane 中被丟棄的孤兒回放項目併入同一 client（同一 lifetime、同一 input_epoch）的丟棄摘要。
    fn merge_orphan_drop(drops: &mut Vec<OrphanDrop>, tag: &HumanTxTag, bytes: usize) {
        match drops.iter_mut().find(|drop| {
            drop.client_id == tag.client_id
                && drop.client_lifetime == tag.client_lifetime
                && drop.input_epoch == tag.input_epoch
        }) {
            Some(drop) => drop.bytes = drop.bytes.saturating_add(bytes),
            None => drops.push(OrphanDrop {
                client_id: tag.client_id.clone(),
                client_lifetime: tag.client_lifetime,
                input_epoch: tag.input_epoch,
                bytes,
            }),
        }
    }

    fn console_input_rejected_meta(
        client_id: &str,
        lifetime: u64,
        reason: &str,
        input_epoch: u64,
        bytes: usize,
        items: usize,
    ) -> Effect {
        let mut meta = PyDict::new();
        meta.insert("event", PyValue::from("console_input_rejected"));
        meta.insert("reason", PyValue::from(reason));
        meta.insert("client_id", PyValue::from(client_id));
        meta.insert("client_lifetime", PyValue::Int(PyInt::Small(lifetime as i128)));
        meta.insert("input_epoch", PyValue::Int(PyInt::Small(input_epoch as i128)));
        meta.insert("bytes", PyValue::Int(PyInt::Small(bytes as i128)));
        meta.insert("items", PyValue::Int(PyInt::Small(items as i128)));
        Effect::WalMeta { cmd_id: None, meta }
    }

    // ---------------- issue 355：孤兒輸入（BC-28） ----------------

    /// console 離線（斷線、detach、reap、prune、lease 失效的 stash client、延後移除完成）：該 client 的 deferred 依 O2
    /// 切開，完整行保留為孤兒輸入等原 replay 點送出，殘片立即丟棄並記錄（`client_gone_fragment`）。須在 ownership
    /// 變更之前呼叫（line-buffer console 由當下的路由判定）；`line_console` 為 `Some` 時以呼叫端判定為準。回傳丟棄的殘片長度。
    pub(super) fn orphan_client_input(
        &mut self,
        client_id: &str,
        line_console: Option<bool>,
        fx: &mut Vec<Effect>,
    ) -> usize {
        // lease 失效的 stash client 不一定已離線：行編輯器的半行只在暫存裡有後半段時才一起結算，否則留著。
        let leaving = line_console.is_none();
        let line_console = line_console.unwrap_or_else(|| {
            matches!(self.human.ownership.peek_route(client_id), InputRoute::Line)
        });
        let lifetime = self.human.consoles.get(client_id).map(|c| c.client_lifetime);
        // 延後移除完成時再次呼叫：保留期限與連線世代都自實際離線當下起算。
        let mark = OrphanMark {
            line_console,
            ..lifetime
                .and_then(|lifetime| self.offline_marks.get(&(client_id.to_string(), lifetime)).copied())
                .unwrap_or(OrphanMark {
                    at: self.now_cache,
                    conn_epoch: self.generations.conn_epoch,
                    line_console,
                })
        };
        if let Some(lifetime) = lifetime.filter(|lifetime| self.human.lane.has_any_for(client_id, *lifetime)) {
            // 該 client 仍有 lane 項目時記住實際離線時刻：延後移除完成時再次呼叫不覆寫；回放撤銷放回前端時據此
            // 計算保留期限。
            self.offline_marks
                .entry((client_id.to_string(), lifetime))
                .or_insert(OrphanMark {
                    line_console: false,
                    ..mark
                });
        }
        // V5：排隊中還有它的字時先不切，結算完（`finish_pending_console_removals`）再把行編輯器、暫存與排隊的字合起來切一次；
        // 先切會把前半行當殘片丟掉、後半行照樣送出。
        if lifetime.is_some_and(|lifetime| self.human.lane.has_backlogged_for(client_id, lifetime)) {
            return 0;
        }
        if leaving || self.human.deferred_len_for(client_id) > 0 {
            self.settle_line_leftover_on_leave(client_id, fx);
        }
        let Some(split) = self.human.deferred_mut().orphan_client(client_id, mark) else {
            return 0;
        };
        if split.fragment > 0 {
            let drop = OrphanDrop {
                client_id: client_id.to_string(),
                client_lifetime: split.client_lifetime,
                input_epoch: split.input_epoch,
                bytes: split.fragment,
            };
            self.record_orphan_drop(&drop, "client_gone_fragment", fx);
        }
        if split.overflow > 0 {
            let drop = OrphanDrop {
                client_id: client_id.to_string(),
                client_lifetime: split.client_lifetime,
                input_epoch: split.input_epoch,
                bytes: split.overflow,
            };
            self.record_orphan_drop(&drop, "deferred_overflow", fx);
        }
        split.fragment
    }

    /// 放回暫存最前面；放不回去的（超過上限、輸入已作廢）逐筆記錄，不得無聲消失。
    fn put_back(&mut self, items: Vec<(ClassifiedReplay, u64)>, fx: &mut Vec<Effect>) {
        let epoch = self.generations.input_epoch;
        // 合併後的最後一個 byte：已在暫存裡的排在放回的後面。
        let mut last_bytes = std::collections::BTreeMap::new();
        for (item, _) in &items {
            let stored = self.human.deferred_mut().bytes_for(&item.replay.client_id).last().copied();
            if let Some(last) = stored.or(item.replay.bytes.last().copied()) {
                last_bytes.insert(item.replay.client_id.clone(), last);
            }
        }
        for (drop, reason) in self.human.deferred_mut().restore_classified_front(items, epoch) {
            self.record_orphan_drop(&drop, reason, fx);
            let live = self.human.is_live(&drop.client_id, drop.client_lifetime);
            if reason == "deferred_overflow" && live {
                let last = last_bytes.get(&drop.client_id).copied();
                self.drop_overflowed_line(&drop.client_id, last, fx);
            }
        }
    }

    /// issue 498：暫存超過上限整段清掉時，行編輯器裡同一行的前半段一起丟。最後一行還沒打完，之後打的（或已在寫入排隊的）
    /// 是它的後半段，也屬於這一行；已經打完就到此為止，先前留下的丟棄狀態也跟著結束。
    fn drop_overflowed_line(&mut self, client_id: &str, last_byte: Option<u8>, fx: &mut Vec<Effect>) {
        self.drop_line_front(client_id, "deferred_overflow", fx);
        let ended = matches!(last_byte, Some(b'\r' | b'\n' | 0x03 | 0x15));
        if let Some(console) = self.human.consoles.get_mut(client_id) {
            console.line.front_dropped_elsewhere(ended);
        }
        // issue 503（R7a）：暫存整段清掉、字沒有送出；板子上若還留著他自己先前直接送出的前半行，提醒他。
        self.notify_unsent_input(client_id, fx);
    }

    /// issue 493：離線時行編輯器裡的半行。暫存裡還有它的後半段就接回最前面，一起依最後一個行終止符切割；沒有就是殘片，丟棄並記錄。
    fn settle_line_leftover_on_leave(&mut self, client_id: &str, fx: &mut Vec<Effect>) {
        let Some(lifetime) = self.human.consoles.get(client_id).map(|console| console.client_lifetime) else {
            return;
        };
        // issue 498：超長行還在丟棄，暫存裡到行終止符為止仍屬於那一行。沒有行終止符就整段是殘片，由後面的切割處理。
        let stored = self.human.deferred_mut().bytes_for(client_id).to_vec();
        if stored.iter().any(|byte| matches!(byte, b'\r' | b'\n')) {
            let tail = self.skip_discarded(client_id, &stored, false, fx);
            self.human.deferred_mut().drop_front(client_id, tail);
        }
        let Some((line, secret_tx)) = self.take_line_leftover(client_id, fx) else {
            return;
        };
        let input_epoch = self.generations.input_epoch;
        if self.human.deferred_len_for(client_id) == 0 {
            let drop = OrphanDrop { client_id: client_id.to_string(), client_lifetime: lifetime, input_epoch, bytes: line.len() };
            self.record_orphan_drop(&drop, "client_gone_fragment", fx);
            return;
        }
        let replay = Replay {
            source: format!("human:{client_id}"),
            client_id: client_id.to_string(),
            client_lifetime: lifetime,
            bytes: line,
        };
        self.put_back(vec![(ClassifiedReplay { replay, secret_tx, orphan: None }, input_epoch)], fx);
    }

    /// issue 498：`bytes` 開頭屬於超長、丟棄中的那一行的長度，並記錄丟棄（每行一筆）。
    fn skip_discarded(&mut self, client_id: &str, bytes: &[u8], raw: bool, fx: &mut Vec<Effect>) -> usize {
        let Some(console) = self.human.consoles.get_mut(client_id) else {
            return 0;
        };
        let (len, record) = console.line.skip_discarded(bytes, raw);
        if record {
            let drop = OrphanDrop {
                client_id: client_id.to_string(),
                client_lifetime: console.client_lifetime,
                input_epoch: self.generations.input_epoch,
                bytes: len,
            };
            self.record_orphan_drop(&drop, "line_overflow", fx);
        }
        len
    }

    /// O6／O7：丟棄超過保留上限（`client_gone_expired`）或連線世代已改變（`connection_changed`）的孤兒輸入。
    fn drop_stale_orphans(&mut self, now: Mono, fx: &mut Vec<Effect>) {
        let conn_epoch = self.generations.conn_epoch;
        let mut changed = Vec::new();
        let expired = self.human.deferred_mut().drain_orphans(|mark| {
            if mark.conn_epoch != conn_epoch {
                return false;
            }
            now.saturating_sub(mark.at) >= ORPHAN_INPUT_MAX_AGE_NS
        });
        changed.extend(
            self.human
                .deferred_mut()
                .drain_orphans(|mark| mark.conn_epoch != conn_epoch),
        );
        for drop in &changed {
            self.record_orphan_drop(drop, "connection_changed", fx);
        }
        for drop in &expired {
            self.record_orphan_drop(drop, "client_gone_expired", fx);
        }
    }

    /// 每個事件結尾：先處理逾時與世代改變，再依最早的孤兒離線時刻更新到期計時（O9：沒有孤兒輸入時不排計時器）。
    pub(super) fn orphan_input_after_event(&mut self, now: Mono) -> Vec<Effect> {
        let mut fx = std::mem::take(&mut self.orphan_pending_fx);
        if self.human.deferred_has_orphans() {
            self.drop_stale_orphans(now, &mut fx);
        }
        self.settle_orphan_lines(&mut fx);
        self.drop_stale_orphan_lines(now, &mut fx);
        if !self.offline_marks.is_empty() {
            let lane = &self.human.lane;
            let pending = &self.pending_console_removals;
            self.offline_marks.retain(|(client_id, lifetime), _| {
                lane.has_any_for(client_id, *lifetime)
                    || pending.contains_key(&(client_id.clone(), *lifetime))
            });
        }
        if !self.orphan_inflight_reasons.is_empty() {
            // 在途那筆（或 drain 後的 Phase 1 帳本）已結算者的 reason 不再需要。
            let in_flight = self.human.lane.in_flight().map(|tag| tag.seq);
            let phase1 = self.human.lane.phase1_orphan_seq();
            self.orphan_inflight_reasons
                .retain(|seq, _| Some(*seq) == in_flight || Some(*seq) == phase1);
        }
        // O10：交給命令佇列但還沒開始的孤兒整行與 deferred 中的共用同一筆計時。
        let at = self
            .human
            .earliest_orphan_at()
            .into_iter()
            .chain(self.orphan_lines.iter().map(|line| line.mark.at))
            .min()
            .map(|at| at.saturating_add(ORPHAN_INPUT_MAX_AGE_NS));
        if self.orphan_timer_at != at {
            self.orphan_timer_at = at;
            self.orphan_timer_dirty = true;
        }
        fx
    }

    /// O10：排隊中的孤兒整行開始執行（StartOp）；之後照一般 human 命令處理。
    pub(super) fn orphan_line_started(&mut self, cmd_id: &str) {
        self.orphan_lines.retain(|line| line.cmd_id != cmd_id);
    }

    /// O10：丟棄一筆尚未開始的孤兒整行：移出佇列（或停放位置），以 `error_code` 結束仍未結束的命令紀錄，並照
    /// `reason` 恰記錄一次。
    fn discard_orphan_line(
        &mut self,
        line: QueuedOrphanLine,
        reason: &'static str,
        error_code: &str,
        ended_iso: &str,
        fx: &mut Vec<Effect>,
    ) {
        self.queue.remove(&line.cmd_id);
        if self.replay_parked.as_ref().is_some_and(|parked| parked.cmd_id == line.cmd_id) {
            self.replay_parked = None;
        }
        self.tick_close_interactive.remove(&line.cmd_id);
        self.deps
            .registry
            .finish_unstarted(&line.cmd_id, error_code, ended_iso);
        self.record_orphan_drop(&line.drop, reason, fx);
    }

    /// O10：上下文失效（BC-02 失效點、drain Phase 1）：丟棄全部排隊中的孤兒整行。
    fn discard_orphan_lines(&mut self, reason: &'static str, error_code: &str, fx: &mut Vec<Effect>) {
        for line in std::mem::take(&mut self.orphan_lines) {
            let ended_iso = self.wall_iso();
            self.discard_orphan_line(line, reason, error_code, &ended_iso, fx);
        }
    }

    /// O10：丟棄離線滿 30 秒（`client_gone_expired`）或連線世代已改變（`connection_changed`）而仍未開始的孤兒整行。
    /// 逾時的命令紀錄以 `SESSION_BUSY` 結束，與 issue 364 R6「在佇列等到期限仍輪不到、零 TX」同一個終態；結束時刻為
    /// 到期時刻。
    pub(super) fn drop_stale_orphan_lines(&mut self, now: Mono, fx: &mut Vec<Effect>) {
        if self.orphan_lines.is_empty() {
            return;
        }
        let conn_epoch = self.generations.conn_epoch;
        for line in std::mem::take(&mut self.orphan_lines) {
            let deadline = line.mark.at.saturating_add(ORPHAN_INPUT_MAX_AGE_NS);
            if line.mark.conn_epoch != conn_epoch {
                let ended_iso = self.wall_iso();
                self.discard_orphan_line(line, "connection_changed", "FLUSHED_BY_RECOVERY", &ended_iso, fx);
            } else if now >= deadline {
                let ended_iso = self.deps.wal.wall_iso_at_mono(deadline);
                self.discard_orphan_line(line, "client_gone_expired", "SESSION_BUSY", &ended_iso, fx);
            } else {
                self.orphan_lines.push(line);
            }
        }
    }

    /// O10：沒有開始就離開佇列的孤兒整行恰記錄一次：佇列沖刷記 `recovery`；取消或出列時被 execute-time 檢查拒絕
    /// 記 `line_rejected`。命令紀錄已由該路徑結束，不改寫。
    fn settle_orphan_lines(&mut self, fx: &mut Vec<Effect>) {
        if self.orphan_lines.is_empty() {
            return;
        }
        for line in std::mem::take(&mut self.orphan_lines) {
            if self.queue.contains(&line.cmd_id)
                || self.replay_parked.as_ref().is_some_and(|parked| parked.cmd_id == line.cmd_id)
            {
                self.orphan_lines.push(line);
                continue;
            }
            // 只看狀態欄：用 `get_meta`，不在 actor 上讀落地的 stdout（D2）。
            let flushed = self.deps.registry.get_meta(&line.cmd_id).is_some_and(|record| {
                record
                    .get("error_code")
                    .and_then(PyValue::as_str)
                    .is_some_and(|code| code.starts_with("FLUSHED_BY_"))
            });
            let reason = if line.mark.conn_epoch != self.generations.conn_epoch {
                "connection_changed"
            } else if flushed {
                InvalidateReason::Recovery.as_str()
            } else {
                "line_rejected"
            };
            self.record_orphan_drop(&line.drop, reason, fx);
        }
    }

    /// 驅動端（actor）於每次事件後取用：`Some(at)` 表示以 `at` 取代計時器清單中既有的 `OrphanInputExpiry`
    /// （`Some(None)`＝撤銷）；`None` 表示自上次取用後沒有改變。
    pub fn take_orphan_input_timer_update(&mut self) -> Option<Option<Mono>> {
        std::mem::take(&mut self.orphan_timer_dirty).then_some(self.orphan_timer_at)
    }

    /// `TimerEvent::OrphanInputExpiry`：actor 已把這筆計時移除；實際丟棄在事件結尾的 [`Self::orphan_input_after_event`]。
    pub(super) fn orphan_input_timer(&mut self, at: Mono) -> Vec<Effect> {
        if self.orphan_timer_at == Some(at) {
            self.orphan_timer_at = None;
            self.orphan_timer_dirty = true;
        }
        Vec::new()
    }

    /// O4：line-buffer console 的孤兒整行經 line editor 規則逐行提交（同 `route_console_input` 的 Line 路徑；
    /// 離線時已切到最後一個終止符為止）。`items` 為同一 client（同一 lifetime）的連續分段，`input_epoch` 為取出當下的值。
    fn submit_orphan_lines(
        &mut self,
        items: Vec<ClassifiedReplay>,
        input_epoch: u64,
        now: Mono,
        fx: &mut Vec<Effect>,
    ) {
        let Some((first, mark)) = items.first().and_then(|first| Some((first, first.orphan?))) else {
            return;
        };
        let mut asm = OrphanLineAssembly {
            client_id: first.replay.client_id.clone(),
            client_lifetime: first.replay.client_lifetime,
            input_epoch,
            mark,
            editor: LineEditor::new(),
            contrib: Vec::new(),
            bytes: 0,
        };
        for item in items {
            let bytes = item.replay.bytes;
            let mut start = 0;
            while start < bytes.len() {
                let end = console_input_segment_end(&bytes, start);
                // 同 live line 路徑（`console_line_input`）：一筆輸入的 secret 判定只套用在它的第一段。
                let secret = (start == 0).then(|| item.secret_tx.clone()).flatten();
                self.orphan_line_segment(&mut asm, &bytes[start..end], Some(secret), now, fx);
                start = end;
            }
        }
    }

    /// 孤兒整行的一段：照 line editor 規則組行；完成的行照一般 human 行提交，line editor 或 arbiter 不收的行
    /// 照 O5 記錄（不含內容）。`secret` 為 `None` 表示補上的終止符（不計 bytes、不參與 secret 判定）。
    fn orphan_line_segment(
        &mut self,
        asm: &mut OrphanLineAssembly,
        segment: &[u8],
        secret: Option<Option<SecretTx>>,
        now: Mono,
        fx: &mut Vec<Effect>,
    ) {
        if let Some(secret) = secret {
            asm.contrib.push(secret);
            asm.bytes = asm.bytes.saturating_add(segment.len());
        }
        let out = asm.editor.consume(segment);
        for _ in 0..out.overflowed_lines {
            let drop = asm.take_drop();
            self.record_orphan_drop(&drop, "line_overflow", fx);
        }
        for line in out.lines {
            let secret = Self::orphan_line_secret(&asm.line_secret(), &line);
            let drop = asm.take_drop();
            if asm.input_epoch != self.generations.input_epoch {
                // O10：同一批較早的整行剛啟動 reboot 命令（`start_next` 內唯一的 BC-02 失效點），本行隨之失效。
                self.record_orphan_drop(&drop, InvalidateReason::RebootCommand.as_str(), fx);
                continue;
            }
            let orphan = Some((asm.mark, drop.clone()));
            if self
                .admit_console_line(&asm.client_id, line, secret, orphan, now, fx)
                .is_err()
            {
                self.record_orphan_drop(&drop, "line_rejected", fx);
            }
        }
    }

    fn orphan_line_secret(secret_tx: &Option<SecretTx>, line: &str) -> Option<SecretTx> {
        let mut secret_tx = secret_tx.clone();
        if let Some(secret) = secret_tx.as_mut() {
            if secret
                .window_snapshot
                .and_then(|snapshot| snapshot.generation())
                .is_some()
            {
                let secret_len = line.len();
                secret.window_secret_range = Some(HumanSecretRange {
                    secret_len,
                    line_end: Some(secret_len.saturating_add(1)),
                });
            }
        }
        secret_tx
    }

    /// 依序把孤兒輸入中 line-buffer console 的整行改走 line 提交，其餘照既有 raw 回放（建立／併入 D-22 hold）。
    /// `epoch` 為取出這批項目當下的 `input_epoch`。
    /// 直送的部分要等前景空閒、沒有別人的 lease（確認探測途中可信命令可以起跑，agent 也可能早已持有 lease）；此刻不行就放回
    /// 暫存，等下一個回放點或 30 秒期限。
    fn dispatch_orphans(&mut self, items: Vec<ClassifiedReplay>, epoch: u64, fx: &mut Vec<Effect>) {
        let mut raw: Vec<ClassifiedReplay> = Vec::new();
        let mut lines: Vec<ClassifiedReplay> = Vec::new();
        for item in items {
            let is_line = item.orphan.is_some_and(|mark| mark.line_console);
            if !is_line {
                if !lines.is_empty() {
                    self.dispatch_orphan_lines(std::mem::take(&mut lines), epoch, fx);
                }
                raw.push(item);
                continue;
            }
            if !raw.is_empty() {
                self.submit_raw_orphans(std::mem::take(&mut raw), epoch, fx);
            }
            let same = lines.first().is_some_and(|first| {
                first.replay.client_id == item.replay.client_id
                    && first.replay.client_lifetime == item.replay.client_lifetime
            });
            if !same && !lines.is_empty() {
                self.dispatch_orphan_lines(std::mem::take(&mut lines), epoch, fx);
            }
            lines.push(item);
        }
        if !lines.is_empty() {
            self.dispatch_orphan_lines(lines, epoch, fx);
        }
        self.submit_raw_orphans(raw, epoch, fx);
    }

    /// 同一個離線者的整行。他的前一段還在寫入時先放回，等它寫完再提交（同 `drain_deferred`）。
    fn dispatch_orphan_lines(&mut self, items: Vec<ClassifiedReplay>, epoch: u64, fx: &mut Vec<Effect>) {
        if items.first().is_some_and(|item| self.human.lane.is_busy_for(&item.replay.client_id)) {
            self.put_back(items.into_iter().map(|item| (item, epoch)).collect(), fx);
        } else {
            self.submit_orphan_lines(items, epoch, self.now_cache, fx);
        }
    }

    fn submit_raw_orphans(&mut self, items: Vec<ClassifiedReplay>, epoch: u64, fx: &mut Vec<Effect>) {
        if epoch != self.generations.input_epoch {
            // O10：同一批較早的整行剛啟動 reboot 命令，其餘隨之失效。
            let mut drops: Vec<OrphanDrop> = Vec::new();
            for item in &items {
                let replay = &item.replay;
                let drop = OrphanDrop {
                    client_id: replay.client_id.clone(),
                    client_lifetime: replay.client_lifetime,
                    input_epoch: epoch,
                    bytes: replay.bytes.len(),
                };
                match drops.last_mut().filter(|last| last.client_id == drop.client_id && last.client_lifetime == drop.client_lifetime) {
                    Some(last) => last.bytes += drop.bytes,
                    None => drops.push(drop),
                }
            }
            for drop in &drops {
                self.record_orphan_drop(drop, InvalidateReason::RebootCommand.as_str(), fx);
            }
        } else if self.deferred_replay_context_open() {
            self.submit_replays(items, fx);
        } else {
            let items = items.into_iter().map(|item| (item, epoch)).collect();
            self.put_back(items, fx);
        }
    }

    fn report_pending_input_rejections(
        &mut self,
        reason: InvalidateReason,
        fx: &mut Vec<Effect>,
    ) {
        // issue 484（R4(b)）：待移除的 console 與所有在線 console；同一個 (client, lifetime) 只處理一次。
        let pending: std::collections::BTreeSet<(String, u64)> = self
            .pending_console_removals
            .keys()
            .cloned()
            .chain(
                self.human
                    .consoles
                    .iter()
                    .map(|(client_id, console)| (client_id.clone(), console.client_lifetime)),
            )
            .collect();
        for (client_id, lifetime) in pending {
            let removing = self.pending_console_removals.contains_key(&(client_id.clone(), lifetime));
            let in_flight = self
                .human
                .lane
                .in_flight_job()
                .filter(|job| {
                    // issue 355：在途的孤兒輸入回放另由 `orphan_inflight_reasons` 記錄。
                    job.tag.orphan.is_none()
                        && job.tag.client_id == client_id
                        && job.tag.client_lifetime == lifetime
                })
                .map(|job| PendingConsoleInputRejection {
                    seq: job.tag.seq,
                    client_id: job.tag.client_id.clone(),
                    client_lifetime: job.tag.client_lifetime,
                    input_epoch: job.tag.input_epoch,
                    bytes: job.payload.len(),
                    reason,
                    warn: removing,
                });
            if let Some(in_flight) = in_flight {
                self.pending_console_input_rejections
                    .entry(in_flight.seq)
                    .or_insert(in_flight);
            }
            let (lane_bytes, lane_items, lane_epoch) =
                self.human.lane.pending_input_summary(&client_id, lifetime);
            let deferred = self
                .human
                .deferred_summary_for(&client_id)
                .filter(|(entry_lifetime, _, _)| *entry_lifetime == lifetime);
            let (deferred_bytes, deferred_epoch) = deferred
                .map(|(_, epoch, bytes)| (bytes, Some(epoch)))
                .unwrap_or_default();
            let bytes = lane_bytes.saturating_add(deferred_bytes);
            let items = lane_items.saturating_add(usize::from(deferred_bytes > 0));
            if bytes == 0 {
                continue;
            }
            let input_epoch = lane_epoch
                .or(deferred_epoch)
                .unwrap_or(self.generations.input_epoch);
            if removing {
                self.record_console_input_rejection(
                    &client_id,
                    lifetime,
                    reason,
                    input_epoch,
                    bytes,
                    items,
                    fx,
                );
            } else {
                // issue 484：在線 console 只補 META（既有的「deferred input 清空」WARNING 不變）。
                fx.push(Self::console_input_rejected_meta(&client_id, lifetime, reason.as_str(), input_epoch, bytes, items));
            }
        }
    }

    /// 在途輸入結算為「沒有送出」時記錄拒絕。`stale_warn` 為真時，在線 console 沿用原本的 `stale_epoch` WARNING。
    fn settle_pending_rejection(
        &mut self,
        rejection: PendingConsoleInputRejection,
        stale_warn: bool,
        fx: &mut Vec<Effect>,
    ) {
        if rejection.warn {
            self.record_console_input_rejection(
                &rejection.client_id,
                rejection.client_lifetime,
                rejection.reason,
                rejection.input_epoch,
                rejection.bytes,
                1,
                fx,
            );
            return;
        }
        if stale_warn {
            self.warn_drop(&rejection.client_id, "stale_epoch", rejection.input_epoch, rejection.bytes, fx);
        }
        fx.push(Self::console_input_rejected_meta(
            &rejection.client_id,
            rejection.client_lifetime,
            rejection.reason.as_str(),
            rejection.input_epoch,
            rejection.bytes,
            1,
        ));
    }

    /// 註記 close/detach；只在該 lifetime 尚有已受理輸入時延後實際移除。
    pub(super) fn start_pending_console_removal(
        &mut self,
        client_id: &str,
        lifetime: u64,
        mode: PendingConsoleRemoval,
    ) -> bool {
        let key = (client_id.to_string(), lifetime);
        let already_pending = self.pending_console_removals.contains_key(&key);
        if !already_pending && !self.human.lane.has_backlogged_for(client_id, lifetime) {
            return false;
        }
        self.pending_console_removals
            .entry(key)
            .and_modify(|existing| {
                if mode == PendingConsoleRemoval::Detach {
                    *existing = PendingConsoleRemoval::Detach;
                }
            })
            .or_insert(mode);
        true
    }

    pub(super) fn is_console_removal_pending(&self, client_id: &str) -> bool {
        self.pending_console_removals
            .keys()
            .any(|(pending_id, _)| pending_id == client_id)
    }

    /// 已離線、等排隊中的字結算完才移除的那一次連線（同一 `client_id` 重新連上後是另一個 lifetime）。
    fn is_console_leaving(&self, client_id: &str, lifetime: u64) -> bool {
        self.pending_console_removals.contains_key(&(client_id.to_string(), lifetime))
    }

    /// issue 416：由清理程序移除、仍在結算佇列的 console（對外視為已移除）。
    pub(super) fn is_console_hidden(&self, client_id: &str) -> bool {
        self.pending_console_removals.iter().any(|((pending_id, _), mode)| {
            pending_id == client_id && *mode == PendingConsoleRemoval::Cleanup
        })
    }

    /// issue 416：`console_count` 要扣除的隱藏 console 數（只計仍在 console 紀錄中的同一 lifetime）。
    pub(super) fn hidden_console_count(&self) -> usize {
        self.pending_console_removals
            .iter()
            .filter(|((client_id, lifetime), mode)| {
                **mode == PendingConsoleRemoval::Cleanup && self.human.is_live(client_id, *lifetime)
            })
            .count()
    }

    /// console 離線（斷線、`console_list` 的 prune、hub 掃描的 reap）的共用前段（issue 355 O2、O3；issue 416）：先切割
    /// 孤兒輸入；lane 仍有該 lifetime 已受理的佇列項目時註記延後移除並回 true，console 紀錄與 ownership 留到佇列結算
    /// （`finish_pending_console_removals`）；否則回 false，由呼叫端照各自原本的方式立即移除。
    /// 清理程序（`Cleanup`）延後時當下即送 `ConsoleClose`，hub 端不留 fd。
    pub(super) fn begin_offline_removal(
        &mut self,
        client_id: &str,
        lifetime: u64,
        mode: PendingConsoleRemoval,
        fx: &mut Vec<Effect>,
    ) -> bool {
        self.orphan_client_input(client_id, None, fx);
        if !self.start_pending_console_removal(client_id, lifetime, mode) {
            return false;
        }
        self.human.peer_present.insert(client_id.to_string(), false);
        self.forget_tcp_console_mirror_for_client(client_id, lifetime);
        if mode == PendingConsoleRemoval::Cleanup {
            self.prune_tcp_mirror_revocations();
            fx.push(Effect::ConsoleClose {
                client_id: client_id.to_string(),
            });
        }
        self.sync_tcp_console_lease(self.now_cache);
        true
    }

    /// 回 true＝這次真的結算了某個離線的 console。
    fn finish_pending_console_removals(&mut self, fx: &mut Vec<Effect>) -> bool {
        let mut settled = false;
        let ready: Vec<((String, u64), PendingConsoleRemoval)> = self
            .pending_console_removals
            .iter()
            .filter(|((client_id, lifetime), _)| {
                !self.human.lane.has_outstanding_for(client_id, *lifetime)
            })
            .map(|(key, mode)| (key.clone(), *mode))
            .collect();
        for ((client_id, lifetime), mode) in ready {
            self.pending_console_removals
                .remove(&(client_id.clone(), lifetime));
            if !self.human.is_live(&client_id, lifetime) {
                continue;
            }
            settled = true;
            // issue 355（O8）：與其他離線路徑同一套處理（O2、O5）。
            self.orphan_client_input(&client_id, None, fx);
            let before = self.human.ownership.interactive_owner.clone();
            match mode {
                PendingConsoleRemoval::Drop | PendingConsoleRemoval::Cleanup => {
                    self.human.ownership.on_drop(&client_id)
                }
                PendingConsoleRemoval::Detach => self.human.ownership.on_detach(&client_id),
            }
            self.after_owner_change(before);
            self.forget_tcp_console_mirror_for_client(&client_id, lifetime);
            let removed = self.human.lane.remove_client(&client_id);
            self.settle_removed_replays(&removed);
            self.human.remove_console(&client_id);
            if mode == PendingConsoleRemoval::Detach
                && self
                    .lease
                    .as_ref()
                    .is_some_and(|lease| lease.owner == format!("human:{client_id}"))
            {
                self.close_lease_p6(false);
            }
            self.human.vtty_cache = self
                .human
                .primary_client_id
                .as_ref()
                .and_then(|primary| self.human.consoles.get(primary))
                .map(|console| console.vtty.clone());
            self.prune_tcp_mirror_revocations();
            self.sync_tcp_console_lease(self.now_cache);
        }
        settled
    }

    /// 一行的後半段（暫存或排隊中）即將隨輸入作廢清掉：行編輯器裡的前半段一起作廢，否則之後按 Enter 會執行缺了後半的一行。
    fn drop_torn_lines(&mut self, reason: InvalidateReason, fx: &mut Vec<Effect>) {
        let torn: Vec<String> = self
            .human
            .consoles
            .values()
            .filter(|console| console.line.buffered_len() > 0)
            .map(|console| console.client_id.clone())
            .filter(|cid| self.human.deferred_len_for(cid) > 0 || self.human.lane.has_input_backlog_for(cid))
            .collect();
        for client_id in torn {
            self.drop_line_front(&client_id, reason.as_str(), fx);
        }
    }

    /// 還沒送出的字被丟掉時，行編輯器裡同一行的前半段一起丟，否則之後按 Enter 會執行缺了後半的一行。行編輯器裡的字一定比等候中的
    /// 早打，所以丟的是前半段，不會是後來打的。
    fn drop_line_front(&mut self, client_id: &str, reason: &'static str, fx: &mut Vec<Effect>) {
        let Some(console) = self.human.consoles.get_mut(client_id) else {
            return;
        };
        console.line_secret = None;
        let drop = OrphanDrop {
            client_id: client_id.to_string(),
            client_lifetime: console.client_lifetime,
            input_epoch: console.line_epoch,
            bytes: console.line.take_unfinished().len(),
        };
        self.record_orphan_drop(&drop, reason, fx);
    }

    /// 在線 console 剛送到的一段不能受理：丟掉並警告，同一行的前半段也丟。輸入世代已變的每一段各留一筆紀錄（issue 484 R4(a)，
    /// 不含內容）；已離線者另有紀錄。
    fn drop_typed(&mut self, client_id: &str, lifetime: u64, reason: &'static str, epoch: u64, bytes: usize, fx: &mut Vec<Effect>) {
        self.warn_drop(client_id, reason, epoch, bytes, fx);
        if self.human.is_live(client_id, lifetime) {
            self.drop_line_front(client_id, reason, fx);
            if reason == "stale_epoch" {
                fx.push(Self::console_input_rejected_meta(client_id, lifetime, reason, epoch, bytes, 1));
            }
        }
    }

    pub(super) fn invalidate_input(&mut self, reason: InvalidateReason, fx: &mut Vec<Effect>) {
        // issue 364 R3：與 BC-02 DeferredBuffer 失效同一事件，所有在途 human 行歸零。
        self.clear_human_lines();
        self.report_pending_input_rejections(reason, fx);
        self.drop_torn_lines(reason, fx);
        self.generations.input_epoch = self.generations.input_epoch.saturating_add(1);
        let epoch = self.generations.input_epoch;
        let publish = self.deps.input_epoch_pub.clone();
        self.deps.fence.with(|f| {
            f.input_epoch = epoch;
            publish.store(epoch, Ordering::Release);
        });
        // issue 484（R1）：先發布、後喚醒；hub 停在舊快照時，之後打的字才不會被當成舊輸入。
        fx.push(Effect::WakeConsoleHub);
        // issue 355（O7）：孤兒輸入照該 reason 各記一筆；仍在線 client 的 deferred 處理方式不變。
        let orphans = self.human.deferred_mut().drain_orphans(|_| true);
        for drop in &orphans {
            self.record_orphan_drop(drop, reason.as_str(), fx);
        }
        // issue 355（O10）：已交給命令佇列、尚未開始的孤兒整行同樣失效。
        self.discard_orphan_lines(reason.as_str(), "FLUSHED_BY_RECOVERY", fx);
        // issue 355（O8）：在途的孤兒回放若因此未送出，結算時照該 reason 記錄一次。
        if let Some(seq) = self
            .human
            .lane
            .in_flight_job()
            .filter(|job| self.replay_tag_is_orphan(&job.tag) && job.tag.input_epoch != epoch)
            .map(|job| job.tag.seq)
        {
            // 含「回放先出列、client 才離線」者（tag 未帶孤兒標記，但 client 已離線）。
            self.orphan_inflight_reasons.insert(seq, reason.as_str());
        }
        let mut dropped = self.human.deferred_mut().invalidate_all();
        let stale = self.human.lane.drop_stale(epoch);
        let mut replays_dropped = 0usize;
        let mut lane_orphans: Vec<OrphanDrop> = Vec::new();
        for item in &stale {
            if matches!(item.kind, BacklogKind::Replay { .. }) {
                replays_dropped += 1;
            }
            if item.tag.orphan.is_some() {
                // issue 355（O7、O8）：lane 中尚未送出的孤兒回放照該 reason 記錄（同一 client 合併為一筆）。
                Self::merge_orphan_drop(&mut lane_orphans, &item.tag, item.payload.len());
                continue;
            }
            dropped += item.payload.len();
        }
        for drop in &lane_orphans {
            self.record_orphan_drop(drop, reason.as_str(), fx);
        }
        if replays_dropped > 0 {
            self.hold_settled(replays_dropped);
        }
        if dropped > 0 {
            fx.push(Effect::Warn(format!(
                "deferred input 因上下文失效清空（com={} reason={} dropped={dropped}）",
                self.profile.com,
                reason.as_str()
            )));
        }
        self.finish_pending_console_removals(fx);
    }

    // ---------------- 回放保留（D-22） ----------------

    /// 回放點（命令結束、lease 關閉、撤銷的回放結算）：取出全部可回放的暫存輸入。
    pub(super) fn replay_point(&mut self, fx: &mut Vec<Effect>) {
        self.drain_deferred(None, self.now_cache, false, fx);
    }

    /// 一個 op 結束：關閉 lease 當下還不能補送的暫存輸入（前景還沒空出來、recover 的救援鍵還沒決定要不要送）這時補送。
    pub(super) fn replay_after_op(&mut self, fx: &mut Vec<Effect>) {
        if !self.human.deferred_is_empty() && self.deferred_replay_context_open() {
            self.replay_point(fx);
        }
    }

    /// 暫存輸入的唯一出口（`only` 為 `Some` 時只取該 client）：依原順序逐項照 client 當下的身分處理——可直接輸入者建立／併入
    /// D-22 hold 後送出，其餘進它的行編輯器，daemon 不替沒有輸入權的人直接寫 UART；孤兒輸入照 BC-28。
    /// 兩種情況先不取出，之後一定會再來一次：確認 READY 的探測在途（探測結束時取出）、回放授權撤銷中（D-22(4)，那一筆結算後取出）。
    /// `typed_now` 為真時算作剛打過字（確認探測期間打的字）。
    fn drain_deferred(&mut self, only: Option<&str>, now: Mono, typed_now: bool, fx: &mut Vec<Effect>) {
        if self.login_probe_captures_input() {
            return;
        }
        if self.human.replay_hold.as_ref().is_some_and(|h| h.revoked) {
            self.human.replay_after_revoked = true;
            return;
        }
        let epoch = self.generations.input_epoch;
        let items = match only {
            Some(client_id) => self.human.take_replay_for(client_id, epoch),
            None => {
                self.human.replay_after_revoked = false;
                if self.human.deferred_has_orphans() {
                    self.drop_stale_orphans(now, fx);
                }
                self.human.take_replay(epoch)
            }
        };
        let mut orphans: Vec<ClassifiedReplay> = Vec::new();
        let mut back: Vec<(ClassifiedReplay, u64)> = Vec::new();
        for item in items {
            let Replay { client_id, client_lifetime, .. } = &item.replay;
            // 還有更晚的字在寫入排隊：輪到那些字時接在後面一起取出，否則後一段會排到它們後面。lease 過期、人還連著的孤兒輸入也一樣。
            let later_queued =
                self.human.is_live(client_id, *client_lifetime) && self.human.lane.has_input_backlog_for(client_id);
            if item.orphan.is_some() && !later_queued {
                orphans.push(item);
                continue;
            }
            // 離線者結算完切割後照孤兒處理（V5）。燒錄（含探測）中：不寫 UART，留到結束；探測結束（released）是回放點，
            // 確認燒錄則於 Matched 作廢（issue 501）。
            let stays = later_queued
                || self.human.ownership.flash_mode
                || self.is_console_leaving(client_id, *client_lifetime);
            if !stays {
                // issue 355（O4）：相鄰的孤兒輸入成批處理，與在線 client 的項目維持原插入順序。
                self.dispatch_orphans(std::mem::take(&mut orphans), epoch, fx);
            }
            // 同一批較早的一行剛重開板子：其餘隨之作廢並記錄，連同還在行編輯器裡的前半段。
            let stale = epoch != self.generations.input_epoch;
            if stale {
                self.drop_line_front(&item.replay.client_id, "stale_epoch", fx);
            }
            if stays || stale {
                back.push((item, epoch));
                continue;
            }
            let ClassifiedReplay { mut replay, mut secret_tx, .. } = item;
            let route = if typed_now {
                self.human.ownership.route_input(&replay.client_id, now)
            } else {
                self.human.ownership.peek_route(&replay.client_id)
            };
            if matches!(route, InputRoute::Raw { .. }) {
                self.prepend_line_leftover(&replay.client_id, &mut replay.bytes, &mut secret_tx, fx);
                if replay.bytes.is_empty() {
                    continue;
                }
                // raw replay 取得 D-22 hold，確保 READY 後 agent 命令不會超車尚未送出的人工輸入。
                self.submit_replays(vec![ClassifiedReplay { replay, secret_tx, orphan: None }], fx);
            } else if self.human.lane.is_busy_for(&replay.client_id) {
                // 他的前一段還在寫入，可能被擋下放回：等它寫完再輪到這一段（`human_tx_completed`），否則這一行會先執行。
                back.push((ClassifiedReplay { replay, secret_tx, orphan: None }, epoch));
            } else {
                let Replay { client_id, client_lifetime, bytes, .. } = replay;
                self.route_console_input(&client_id, client_lifetime, epoch, secret_tx, bytes, now, fx);
            }
        }
        // 先放回，孤兒輸入若也要放回才會排在同一個人後打的字前面。
        self.put_back(back, fx);
        self.dispatch_orphans(orphans, epoch, fx);
    }

    /// 該 client 的暫存輸入此刻可以取出：行模式隨時可以（進它的行編輯器，不碰 UART）；可直接輸入者要前景空閒（07 D-15(4)）。
    fn drain_client_if_allowed(&mut self, client_id: &str, fx: &mut Vec<Effect>) {
        let allowed = match self.human.ownership.peek_route(client_id) {
            InputRoute::Raw { .. } => self.foreground.is_none(),
            InputRoute::Line => true,
            InputRoute::Defer | InputRoute::DropFlash => false,
        };
        if !allowed || self.human.deferred_len_for(client_id) == 0 {
            return;
        }
        let lifetime = self.human.consoles.get(client_id).map_or(0, |console| console.client_lifetime);
        if !self.human.deferred_has_orphan_of(client_id, lifetime) {
            self.drain_deferred(Some(client_id), self.now_cache, false, fx);
        } else if self.deferred_replay_context_open() {
            // 他較早的字已轉為孤兒輸入：一起照順序取出。
            self.replay_point(fx);
        }
    }

    fn submit_replays(&mut self, items: Vec<ClassifiedReplay>, fx: &mut Vec<Effect>) {
        if items.is_empty() {
            return;
        }
        let hold_id = match self.human.replay_hold.as_mut() {
            Some(hold) if !hold.revoked => {
                hold.remaining += items.len();
                hold.hold_id
            }
            _ => {
                self.human.next_hold_id = self.human.next_hold_id.saturating_add(1);
                let id = self.human.next_hold_id;
                self.human.replay_hold = Some(ReplayHold {
                    hold_id: id,
                    remaining: items.len(),
                    revoked: false,
                });
                self.deps.fence.with(|f| f.replay_auth = Some(id));
                id
            }
        };
        let epoch = self.generations.input_epoch;
        for item in items {
            let ClassifiedReplay {
                replay,
                secret_tx,
                orphan,
            } = item;
            // issue 355（O8）：孤兒身分隨 lane 項目保留到結算。
            self.lane_submit(
                &replay.client_id,
                replay.client_lifetime,
                epoch,
                TxClass::HumanReplay,
                Some(hold_id),
                secret_tx,
                orphan,
                replay.bytes,
                fx,
            );
        }
    }

    /// D-22(4)：撤銷回放授權（同一次 `Fence::with`）；backlog 中屬該 hold 的回放立即 `restore_front`。
    pub(super) fn revoke_replay(&mut self) {
        let Some(hold_id) = self
            .human
            .replay_hold
            .as_ref()
            .filter(|h| !h.revoked)
            .map(|h| h.hold_id)
        else {
            return;
        };
        self.deps.fence.with(|f| f.replay_auth = None);
        if let Some(hold) = self.human.replay_hold.as_mut() {
            hold.revoked = true;
        }
        // 在途那一筆結算後再取出，不必等下一次按鍵。
        self.human.replay_after_revoked = true;
        let pending = self.human.lane.take_replays_of(hold_id);
        let n = pending.len();
        self.restore_front(pending.into_iter().map(|b| (b.tag, b.payload)).collect());
        self.hold_settled(n);
    }

    /// hold 結算 `n` 筆；降到 0 時清 `replay_auth`（未撤銷者）與 hold（D-22(3)）。回 true＝hold 已釋放。
    fn hold_settled(&mut self, n: usize) -> bool {
        let Some(hold) = self.human.replay_hold.as_mut() else {
            return false;
        };
        hold.remaining = hold.remaining.saturating_sub(n);
        if hold.remaining > 0 {
            return false;
        }
        let (id, revoked) = (hold.hold_id, hold.revoked);
        self.human.replay_hold = None;
        self.replay_admission = None;
        if self.tick_close_hold == Some(id) {
            self.tick_close_hold = None;
        }
        self.deps.fence.with(|f| {
            if !revoked && f.replay_auth == Some(id) {
                f.replay_auth = None;
            }
        });
        true
    }

    fn restore_front(&mut self, items: Vec<(HumanTxTag, Vec<u8>)>) {
        if items.is_empty() {
            return;
        }
        // issue 355（O8）：已是孤兒的項目沿用原標記；屬於已離線 client 的項目照孤兒輸入放回，離線時刻取實際離線當下（查無時
        // 以放回當下計），不得無聲消失。延後移除中的 client 還有字在排隊，照在線處理，結算完再切割（V5）。
        let now_mark = OrphanMark {
            at: self.now_cache,
            conn_epoch: self.generations.conn_epoch,
            line_console: false,
        };
        let restored: Vec<(ClassifiedReplay, u64)> = items
            .into_iter()
            .map(|(tag, bytes)| {
                let key = (tag.client_id.clone(), tag.client_lifetime);
                let gone = !self.human.is_live(&tag.client_id, tag.client_lifetime);
                let orphan = tag.orphan.or_else(|| {
                    gone.then(|| self.offline_marks.get(&key).copied().unwrap_or(now_mark))
                });
                (
                    ClassifiedReplay {
                        replay: Replay {
                            source: format!("human:{}", tag.client_id),
                            client_id: tag.client_id,
                            client_lifetime: tag.client_lifetime,
                            bytes,
                        },
                        secret_tx: tag.secret_tx,
                        orphan,
                    },
                    tag.input_epoch,
                )
            })
            .collect();
        let mut orphan_keys: Vec<(String, u64)> = Vec::new();
        for (item, _) in &restored {
            let key = (item.replay.client_id.clone(), item.replay.client_lifetime);
            if item.orphan.is_some() && !orphan_keys.contains(&key) {
                orphan_keys.push(key);
            }
        }
        // issue 355（O2、O5）：放回的孤兒輸入依同一 lifetime 合併後的內容重新切割；殘片照 O5 記錄後丟棄。紀錄於
        // 本事件結尾（`orphan_input_after_event`）送出，因部分呼叫端（撤銷回放授權）沒有 effect 出口。
        let mut fx = std::mem::take(&mut self.orphan_pending_fx);
        self.put_back(restored, &mut fx);
        for (client_id, lifetime) in orphan_keys {
            if let Some(drop) = self.human.deferred_mut().resplit_orphan(&client_id, lifetime) {
                self.record_orphan_drop(&drop, "client_gone_fragment", &mut fx);
            }
        }
        self.orphan_pending_fx = fx;
    }

    /// issue 355（O8）：lane 的回放項目是否屬於孤兒輸入——已帶孤兒標記，或是回放（`HumanReplay`）而其 client
    /// （同一 lifetime）已離線。延後移除中的 client 仍視為在線，其輸入由 `pending_console_input_rejections` 記錄。
    fn replay_tag_is_orphan(&self, tag: &HumanTxTag) -> bool {
        tag.orphan.is_some()
            || (tag.class == TxClass::HumanReplay && !self.human.is_live(&tag.client_id, tag.client_lifetime))
    }

    // ---------------- human TX lane（D-15） ----------------

    /// 送出或排入 backlog（同時最多一筆在途）。
    #[allow(clippy::too_many_arguments)]
    fn lane_submit(
        &mut self,
        client_id: &str,
        lifetime: u64,
        input_epoch: u64,
        class: TxClass,
        hold: Option<u64>,
        secret_tx: Option<SecretTx>,
        orphan: Option<OrphanMark>,
        payload: Vec<u8>,
        fx: &mut Vec<Effect>,
    ) {
        let seq = self.human.lane.next_seq();
        let tag = HumanTxTag {
            seq,
            client_id: client_id.to_string(),
            client_lifetime: lifetime,
            input_epoch,
            class,
            len: payload.len(),
            secret_tx,
            orphan,
        };
        if self.human.lane.in_flight().is_some() {
            let kind = match hold {
                Some(hold) => BacklogKind::Replay { hold },
                None => BacklogKind::Input,
            };
            self.push_backlog(BacklogItem { tag, payload, kind }, fx);
            return;
        }
        self.emit_human_tx(tag, hold, payload, fx);
    }

    fn push_backlog(&mut self, item: BacklogItem, fx: &mut Vec<Effect>) {
        let cid = item.tag.client_id.clone();
        if let Err(removed) = self.human.lane.push_backlog(item) {
            // issue 355（O8）：被清掉的孤兒回放（只可能是本筆）照 O5 另行記錄，不併入一般 WARNING。
            let mut orphans: Vec<OrphanDrop> = Vec::new();
            let mut dropped = 0usize;
            for b in &removed {
                if b.tag.orphan.is_some() {
                    Self::merge_orphan_drop(&mut orphans, &b.tag, b.payload.len());
                } else {
                    dropped += b.payload.len();
                }
            }
            if dropped > 0 || orphans.is_empty() {
                fx.push(Effect::Warn(format!(
                    "human TX backlog 超過 262144 bytes，整段清空（com={} client_id={cid} dropped={dropped}）",
                    self.profile.com
                )));
            }
            for drop in &orphans {
                self.record_orphan_drop(drop, "backlog_overflow", fx);
            }
            self.settle_removed_replays(&removed);
        }
    }

    fn emit_human_tx(&mut self, tag: HumanTxTag, hold: Option<u64>, payload: Vec<u8>, fx: &mut Vec<Effect>) {
        self.next_op_id = self.next_op_id.saturating_add(1);
        let permit = TxPermit {
            op_id: OpId(self.next_op_id),
            epoch: self.generations.conn_epoch.unwrap_or_default(),
            owner_gen: self.generations.owner_gen,
            fsm_gen: self.generations.fsm_gen,
            class: tag.class,
            source: format!("human:{}", tag.client_id),
            cmd_id: None,
            log: true,
            secret_tx: tag.secret_tx.clone(),
            input_epoch: Some(tag.input_epoch),
            replay_hold: hold,
            probe_id: None,
        };
        self.human.lane.set_in_flight(InFlightJob {
            tag: tag.clone(),
            payload: payload.clone(),
            hold,
            ledger: (permit.op_id, permit.epoch),
        });
        fx.push(Effect::HumanTx { tag, permit, payload });
    }

    /// backlog 依序取出，直到有在途者或 backlog 清空：Input 重新路由；Replay 送出，但排隊期間已失去輸入權者改照當下身分處理。
    /// 回 true＝因此釋放了 D-22 hold（呼叫端要接著起跑排隊的命令）。
    fn pump_lane(&mut self, now: Mono, fx: &mut Vec<Effect>) -> bool {
        let mut released = false;
        while self.human.lane.in_flight().is_none() {
            let Some(BacklogItem { tag, payload, kind }) = self.human.lane.pop_front() else {
                break;
            };
            let live = self.human.is_live(&tag.client_id, tag.client_lifetime);
            if let BacklogKind::Replay { hold } = kind {
                let lost_input = live
                    && tag.orphan.is_none()
                    && matches!(self.human.ownership.peek_route(&tag.client_id), InputRoute::Line);
                if !lost_input {
                    self.emit_human_tx(tag, Some(hold), payload, fx);
                    continue;
                }
                released |= self.hold_settled(1);
            } else if tag.input_epoch != self.generations.input_epoch {
                self.warn_drop(&tag.client_id, "stale_epoch", tag.input_epoch, payload.len(), fx);
                if live {
                    fx.push(Self::console_input_rejected_meta(
                        &tag.client_id,
                        tag.client_lifetime,
                        "stale_epoch",
                        tag.input_epoch,
                        payload.len(),
                        1,
                    ));
                }
                continue;
            } else if !live {
                continue;
            }
            self.route_console_input(&tag.client_id, tag.client_lifetime, tag.input_epoch, tag.secret_tx, payload, now, fx);
        }
        released
    }

    /// 延後回放（D-22(4)）與孤兒直送可兌現的 context：前景空閒、admission 開、未 suspend，也沒有 agent lease（console detach 會把
    /// suspend 簿記歸零，所以要另看 lease）。
    pub(super) fn deferred_replay_context_open(&self) -> bool {
        let o = &self.human.ownership;
        self.foreground.is_none() && !o.admission_blocked && o.suspend_depth == 0 && o.suspended_owner.is_none()
            && self.lease.as_ref().is_none_or(|lease| lease.is_human())
    }

    /// 確認 READY（或登入）的探測在途：console 輸入一律先暫存。
    fn login_probe_captures_input(&self) -> bool {
        self.deps.fence.with(|f| {
            f.login_probe_guard
                .is_some_and(|(epoch, _)| f.active_epoch == Some(epoch))
        })
    }

    /// `ControlEvent::HumanTxCompleted`：依 D-15(3) 結算、D-15(6) 結算帳本、D-22(3) 釋放 hold。
    pub(super) fn human_tx_completed(&mut self, tag: HumanTxTag, report: TxReport, now: Mono) -> Vec<Effect> {
        let mut fx = Vec::new();
        let Some(job) = self.human.lane.take_in_flight(tag.seq) else {
            // drain Phase 1 前在途者：只結算帳本（conn_epoch 仍相符時），不重新路由（D-15(6)）。
            if let Some((op_id, epoch)) = self.human.lane.take_orphan(tag.seq) {
                let report_matches = report.op_id == op_id && report.epoch == epoch;
                if self.generations.conn_epoch == Some(epoch) && report_matches {
                    fx.push(Effect::SettleTx { epoch, op_id });
                }
                let orphan_reason = self.orphan_inflight_reasons.remove(&tag.seq);
                let orphan_unrecorded = tag.orphan.is_some()
                    || (self.replay_tag_is_orphan(&tag)
                        && !self.pending_console_input_rejections.contains_key(&tag.seq));
                if report_matches && report.result.outcome == TxOutcome::NotSubmitted && orphan_unrecorded {
                    // issue 355（O8）：drain 前在途的孤兒回放未送出：照失效 reason 記錄一次。
                    let drop = OrphanDrop {
                        client_id: tag.client_id.clone(),
                        client_lifetime: tag.client_lifetime,
                        input_epoch: tag.input_epoch,
                        bytes: tag.len,
                    };
                    self.record_orphan_drop(&drop, orphan_reason.unwrap_or("connection_changed"), &mut fx);
                } else if report_matches && report.result.outcome == TxOutcome::NotSubmitted {
                    if let Some(rejection) = self.pending_console_input_rejections.remove(&tag.seq) {
                        self.settle_pending_rejection(rejection, false, &mut fx);
                    }
                } else {
                    self.pending_console_input_rejections.remove(&tag.seq);
                }
            }
            self.finish_pending_console_removals(&mut fx);
            return fx;
        };
        let pending_rejection = self.pending_console_input_rejections.remove(&tag.seq);
        let orphan_reason = self.orphan_inflight_reasons.remove(&tag.seq);
        if self.generations.conn_epoch == Some(report.epoch) {
            fx.push(Effect::SettleTx {
                epoch: report.epoch,
                op_id: report.op_id,
            });
        }
        let cid = job.tag.client_id.clone();
        let len = job.tag.len;
        let mut new_orphans = false;
        match report.result.outcome {
            TxOutcome::Completed(n) if n >= len => {}
            TxOutcome::Completed(n) => fx.push(self.tx_incomplete_warn(&cid, "partial", n, len)),
            TxOutcome::Unknown { confirmed } => fx.push(self.tx_incomplete_warn(&cid, "unknown", confirmed, len)),
            TxOutcome::NotSubmitted => {
                let stale = job.tag.input_epoch != self.generations.input_epoch;
                if stale && pending_rejection.is_none() && self.replay_tag_is_orphan(&job.tag) {
                    // issue 355（O8）：在途孤兒回放（含回放出列後 client 才離線者）因 BC-02 失效未送出：照實際失效
                    // reason 記錄一次。延後移除中的 client 已由 pending rejection 記錄，不重複。
                    let drop = OrphanDrop {
                        client_id: cid.clone(),
                        client_lifetime: job.tag.client_lifetime,
                        input_epoch: job.tag.input_epoch,
                        bytes: len,
                    };
                    self.record_orphan_drop(&drop, orphan_reason.unwrap_or("connection_changed"), &mut fx);
                } else if stale {
                    if let Some(rejection) = pending_rejection {
                        self.settle_pending_rejection(rejection, true, &mut fx);
                    } else {
                        self.warn_drop(&cid, "stale_epoch", job.tag.input_epoch, len, &mut fx);
                    }
                } else if job.tag.class == TxClass::HumanReplay {
                    // D-15(3)／D-22(4)：回放（含 ReplayRevoked）放回前端；同一 hold 尚未送出的也一併放回。
                    let mut items = vec![(job.tag.clone(), job.payload.clone())];
                    if let Some(hold) = job.hold {
                        let rest = self.human.lane.take_replays_of(hold);
                        let n = rest.len();
                        items.extend(rest.into_iter().map(|b| (b.tag, b.payload)));
                        self.hold_settled(n);
                    }
                    self.restore_front(items);
                } else {
                    // 一個 byte 都沒送出（Python send_bytes 第三個 defer 點）：放回暫存最前面，再照當下的身分取出。已離線者照
                    // 孤兒輸入處理（BC-28），不得無聲消失。
                    self.restore_front(vec![(job.tag.clone(), job.payload.clone())]);
                    new_orphans = !self.human.is_live(&cid, job.tag.client_lifetime);
                    self.drain_client_if_allowed(&cid, &mut fx);
                }
            }
        }
        let mut released = job.hold.is_some() && self.hold_settled(1);
        released |= self.pump_lane(now, &mut fx);
        new_orphans |= self.finish_pending_console_removals(&mut fx);
        // 同一個人等這一段寫完才輪到的字接著取出。沒寫出去的不在這裡重來：擋下的原因還在時會不斷重送。
        if report.result.outcome != TxOutcome::NotSubmitted
            && (self.human.deferred_len_for(&cid) > 0 || self.human.deferred_has_orphan_of(&cid, job.tag.client_lifetime))
            && !self.human.lane.is_busy_for(&cid)
            && self.deferred_replay_context_open()
        {
            self.replay_point(&mut fx);
        }
        // 只有這次剛切割出來的整行才在這裡送出（V5）；被寫入端暫時擋下（凍結、燒錄）而放回的孤兒回放留給下一個回放點，
        // 在這裡再送會立刻又被擋下，不斷重送。
        if (self.human.replay_after_revoked || (new_orphans && self.human.deferred_has_orphans()))
            && !self.human.replay_hold.as_ref().is_some_and(|h| h.revoked)
            && self.deferred_replay_context_open()
        {
            // 延後的回放點只在前景空閒、admission 開且未 suspend 時兌現；否則留給下一個回放點
            // （該前景的 fg_finish／resume）處理，被撤銷者已 restore_front 不會遺失（D-22(4)）。
            self.replay_point(&mut fx);
        }
        if released && !self.fg_slot_busy() {
            fx.extend(self.start_next(now));
        }
        fx
    }

    fn tx_incomplete_warn(&self, cid: &str, outcome: &str, written: usize, len: usize) -> Effect {
        Effect::Warn(format!(
            "human TX 未完整確認，不重送（com={} client_id={cid} outcome={outcome} written={written} len={len}）",
            self.profile.com
        ))
    }

    fn defer_outcome_warn(&self, cid: &str, outcome: DeferOutcome, fx: &mut Vec<Effect>) {
        if let DeferOutcome::Overflowed { dropped } = outcome {
            fx.push(Effect::Warn(format!(
                "deferred input 超過 262144 bytes，整段清空（com={} client_id={cid} dropped={dropped}）",
                self.profile.com
            )));
        }
    }

    /// D-19：每 `(client_id, reason, input_epoch)` 至多一筆。
    fn warn_drop(&mut self, cid: &str, reason: &'static str, epoch: u64, bytes: usize, fx: &mut Vec<Effect>) {
        if self.input_drop_warned.len() >= DROP_WARN_KEYS_MAX {
            self.input_drop_warned.clear();
        }
        if !self.input_drop_warned.insert((cid.to_string(), reason, epoch)) {
            return;
        }
        fx.push(Effect::Warn(format!(
            "console 輸入因上下文失效丟棄（com={} client_id={cid} reason={reason} bytes={bytes}）",
            self.profile.com
        )));
    }

    // ---------------- console 事件 ----------------

    /// `DataEvent::ConsoleInputBytes`（07 Task 6 Step 3 第 2 點的檢查順序）。
    pub(super) fn console_input(
        &mut self,
        client_id: &str,
        lifetime: u64,
        input_epoch: u64,
        bytes: Vec<u8>,
        now: Mono,
    ) -> Vec<Effect> {
        let mut fx = Vec::new();
        if bytes.is_empty() {
            return fx;
        }
        if input_epoch != self.generations.input_epoch {
            self.drop_typed(client_id, lifetime, "stale_epoch", input_epoch, bytes.len(), &mut fx);
            return fx;
        }
        if !self.human.is_live(client_id, lifetime) {
            self.warn_drop(client_id, "unknown_client", input_epoch, bytes.len(), &mut fx);
            return fx;
        }
        if self.released_input_gate != ReleasedInputGate::Off {
            // issue 329（BC-39 L3）：RELEASED 期間（含收回後、hub 屏障之前）的輸入一律丟棄，每段各記一筆（BC-28），
            // 不進 deferred、line editor 或 lane，收回後不補送。
            self.record_released_input_drop(client_id, lifetime, input_epoch, bytes.len(), &mut fx);
            return fx;
        }
        if self.deps.fence.with(|f| f.active_epoch.is_none()) {
            // SC-31(a)
            self.drop_typed(client_id, lifetime, "no_active_epoch", input_epoch, bytes.len(), &mut fx);
            return fx;
        }
        let mut secret_tx = SecretTx::from_human_window(
            self.deps.rx.human_password_window_snapshot(),
        );
        self.carry_password_line(client_id, input_epoch, &bytes, &mut secret_tx);
        classify_raw_secret_range(&bytes, &mut secret_tx);
        #[cfg(feature = "test-fakes")]
        notify_input_classified(
            client_id,
            secret_tx
                .window_secret_range
                .unwrap_or_default()
                .secret_len,
        );
        let secret_tx = Some(secret_tx);
        if self.human.lane.is_busy_for(client_id) {
            // D-15(2)：同源順序（確認探測在途時也排在後面，不越過還沒寫完的字）
            let seq = self.human.lane.next_seq();
            let tag = HumanTxTag {
                seq,
                client_id: client_id.to_string(),
                client_lifetime: lifetime,
                input_epoch,
                class: TxClass::HumanRaw,
                len: bytes.len(),
                secret_tx,
                orphan: None,
            };
            self.push_backlog(
                BacklogItem {
                    tag,
                    payload: bytes,
                    kind: BacklogKind::Input,
                },
                &mut fx,
            );
            return fx;
        }
        self.route_console_input(
            client_id,
            lifetime,
            input_epoch,
            secret_tx,
            bytes,
            now,
            &mut fx,
        );
        fx
    }

    /// 密碼提示期間開始打的一行，到這一行結束（或退格刪光）為止都照密碼處理，提示已經關閉也一樣：逐鍵輸入時，提示可能在打到
    /// 一半時關閉。判定跟著打字當下的每一段走，之後由哪條路送出都不必再判。輸入作廢過就重新判定。
    fn carry_password_line(&mut self, client_id: &str, input_epoch: u64, bytes: &[u8], secret_tx: &mut SecretTx) {
        let Some(console) = self.human.consoles.get_mut(client_id) else {
            return;
        };
        let mut in_window = typed_in_password_window(secret_tx);
        let carried = console.password_line.take().filter(|line| line.input_epoch == input_epoch);
        if let Some(line) = carried.as_ref().filter(|_| !in_window) {
            *secret_tx = line.secret_tx.clone();
        }
        let mut typed = carried.as_ref().map_or(0, |line| line.typed);
        let mut open = carried.is_some();
        for byte in bytes {
            match byte {
                // Ctrl-C、Ctrl-D、Ctrl-U 也結束這一行。
                b'\r' | b'\n' | 0x03 | 0x04 | 0x15 => {
                    // 一次貼上多行時，密碼提示只屬於第一行。
                    typed = 0;
                    in_window = false;
                }
                0x08 | 0x7f => typed = typed.saturating_sub(1),
                // UTF-8 後續位元組：一個字元只算一次，退格一次刪一個字元。
                0x80..=0xbf => {}
                _ => {
                    typed += 1;
                    open |= in_window;
                }
            }
            open &= typed > 0;
        }
        if open {
            console.password_line = Some(PasswordLine { input_epoch, typed, secret_tx: secret_tx.clone() });
        }
    }

    /// 測試用（`test-fakes`）：不跑登入流程，直接走確認探測結束時的取出。
    #[cfg(feature = "test-fakes")]
    pub fn route_login_probe_deferred_for_test(&mut self, now: Mono) -> Effects {
        Effects(self.route_login_probe_deferred(now))
    }

    /// BC-20：probe 收尾後把 probe 期間擷取的輸入交回既有 raw／line 路由。
    pub(super) fn route_login_probe_deferred(&mut self, now: Mono) -> Vec<Effect> {
        let mut fx = Vec::new();
        self.drain_deferred(None, now, true, &mut fx);
        fx
    }

    /// issue 492（BC-61）：`client_id` 的字要直接送出時，把行編輯器裡還沒按 Enter 的半行接在前面，板子收到使用者打的整行。
    /// 只在使用者繼續打字時才送，所以不會插進別的命令。半行只在這一刻（或離線時）離開行編輯器：暫存時就搬走會丟掉行的狀態
    /// （超長行丟棄中、已回顯、打字當時的輸入世代），而取出時 console 可能仍是行模式。
    fn prepend_line_leftover(
        &mut self,
        client_id: &str,
        bytes: &mut Vec<u8>,
        secret_tx: &mut Option<SecretTx>,
        fx: &mut Vec<Effect>,
    ) {
        let tail = self.skip_discarded(client_id, bytes, true, fx);
        if tail > 0 {
            bytes.drain(..tail);
            if let Some(secret_tx) = secret_tx.as_mut() {
                classify_raw_secret_range(bytes, secret_tx);
            }
        }
        let Some((mut line, line_secret)) = self.take_line_leftover(client_id, fx) else {
            return;
        };
        line.append(bytes);
        *bytes = line;
        if line_secret.is_some() {
            *secret_tx = line_secret;
        }
        if let Some(secret_tx) = secret_tx.as_mut() {
            classify_raw_secret_range(bytes, secret_tx);
        }
    }

    /// 取出行編輯器裡的半行與它的 secret 判定。打完之後板子重開或 recovery 過（輸入世代已變）的半行與暫存輸入一樣作廢：丟棄、
    /// 記錄並回 `None`。
    fn take_line_leftover(&mut self, client_id: &str, fx: &mut Vec<Effect>) -> Option<(Vec<u8>, Option<SecretTx>)> {
        let console = self.human.consoles.get_mut(client_id)?;
        let (line, mut line_secret) = (console.line.take_unfinished(), console.line_secret.take());
        if line.is_empty() {
            return None;
        }
        let (lifetime, line_epoch) = (console.client_lifetime, console.line_epoch);
        if line_epoch != self.generations.input_epoch {
            self.warn_drop(client_id, "stale_epoch", line_epoch, line.len(), fx);
            fx.push(Self::console_input_rejected_meta(client_id, lifetime, "stale_epoch", line_epoch, line.len(), 1));
            return None;
        }
        // 判定是打第一個字時做的，遮蔽範圍要涵蓋後來打的整段。
        if let Some(secret_tx) = line_secret.as_mut() {
            classify_raw_secret_range(&line, secret_tx);
        }
        Some((line, line_secret))
    }

    #[allow(clippy::too_many_arguments)]
    fn route_console_input(
        &mut self,
        client_id: &str,
        lifetime: u64,
        input_epoch: u64,
        mut secret_tx: Option<SecretTx>,
        mut bytes: Vec<u8>,
        now: Mono,
        fx: &mut Vec<Effect>,
    ) {
        // 字離開任何等候處時都由這裡決定去向：確認探測在途一律暫存；這個 console 還有更早的字暫存著就排在它後面。
        let route = if self.login_probe_captures_input() {
            InputRoute::Defer
        } else {
            self.human.ownership.route_input(client_id, now)
        };
        // 離線結算中的行模式 console：先放回暫存，結算完與行編輯器合起來切一次，保留期限自離線當下起算（V5）。
        let route = match route {
            InputRoute::Line if self.is_console_leaving(client_id, lifetime) => InputRoute::Defer,
            route => route,
        };
        let queued_behind =
            self.human.deferred_len_for(client_id) > 0 || self.human.deferred_has_orphan_of(client_id, lifetime);
        match route {
            InputRoute::DropFlash => self.drop_typed(client_id, lifetime, "flash", input_epoch, bytes.len(), fx),
            InputRoute::Raw { .. } if !queued_behind => {
                self.prepend_line_leftover(client_id, &mut bytes, &mut secret_tx, fx);
                if bytes.is_empty() {
                    return;
                }
                self.lane_submit(client_id, lifetime, input_epoch, TxClass::HumanRaw, None, secret_tx, None, bytes, fx);
            }
            InputRoute::Raw { .. } | InputRoute::Line if queued_behind => {
                self.defer_input(client_id, lifetime, input_epoch, &bytes, secret_tx, fx);
                self.drain_client_if_allowed(client_id, fx);
            }
            // issue 501：探測窗口內而寫入端還有在途或排隊的字：排在它們後面，輪到時再依當下狀態暫存，否則後打的字會排到前面。
            InputRoute::Defer if self.human.ownership.flash_probe && self.human.lane.in_flight().is_some() => {
                self.lane_submit(client_id, lifetime, input_epoch, TxClass::HumanRaw, None, secret_tx, None, bytes, fx);
            }
            InputRoute::Raw { .. } | InputRoute::Defer => {
                self.defer_input(client_id, lifetime, input_epoch, &bytes, secret_tx, fx);
            }
            InputRoute::Line => {
                self.console_line_input(client_id, lifetime, &bytes, secret_tx, now, fx)
            }
        }
    }

    fn defer_input(
        &mut self,
        client_id: &str,
        lifetime: u64,
        input_epoch: u64,
        bytes: &[u8],
        secret_tx: Option<SecretTx>,
        fx: &mut Vec<Effect>,
    ) {
        let epoch = self.generations.input_epoch;
        let outcome = self
            .human
            .deferred_mut()
            .append_with_secret(client_id, lifetime, input_epoch, epoch, bytes, secret_tx);
        let overflowed = matches!(outcome, DeferOutcome::Overflowed { .. });
        self.defer_outcome_warn(client_id, outcome, fx);
        if overflowed {
            self.drop_overflowed_line(client_id, bytes.last().copied(), fx);
        }
    }

    /// line editor：echo 先於提交；每行以 `SubmitOrigin::HumanConsole` 進 arbiter（`_on_console_line`）。
    fn console_line_input(
        &mut self,
        client_id: &str,
        lifetime: u64,
        bytes: &[u8],
        secret_tx: Option<SecretTx>,
        now: Mono,
        fx: &mut Vec<Effect>,
    ) {
        let typed_epoch = self.generations.input_epoch;
        // 這個 console 還有更晚打的字在等：處理到一半輸入作廢時，那些字會先被清掉。
        let more_waiting = self.human.deferred_len_for(client_id) > 0 || self.human.lane.has_input_backlog_for(client_id);
        let mut start = 0;
        let mut hide_local_echo = self.deps.rx.human_password_window_active()
            || secret_tx.as_ref().is_some_and(typed_in_password_window);
        while start < bytes.len() {
            let end = console_input_segment_end(bytes, start);
            let submitted = self.console_line_input_segment(
                client_id,
                lifetime,
                &bytes[start..end],
                now,
                fx,
                hide_local_echo,
                (start == 0).then(|| secret_tx.clone()).flatten(),
            );
            if submitted {
                hide_local_echo = false;
            }
            start = end;
        }
        // 其中一行重開了板子：最後沒打完的那一行，後半段已隨輸入作廢清掉。
        if more_waiting && typed_epoch != self.generations.input_epoch {
            self.drop_line_front(client_id, "stale_epoch", fx);
        }
    }

    fn console_line_input_segment(
        &mut self,
        client_id: &str,
        _lifetime: u64,
        bytes: &[u8],
        now: Mono,
        fx: &mut Vec<Effect>,
        hide_local_echo: bool,
        secret_tx: Option<SecretTx>,
    ) -> bool {
        let input_epoch = self.generations.input_epoch;
        let Some(rec) = self.human.consoles.get_mut(client_id) else {
            return false;
        };
        rec.line_epoch = input_epoch;
        if rec.line_secret.is_none() {
            rec.line_secret = secret_tx.clone().filter(typed_in_password_window);
        }
        let out = rec.line.consume(bytes);
        // 一段最多一個行終止符；這一行結束（或刪到沒有內容）就不再沿用判定。
        let line_secret = if rec.line.buffered_len() == 0 { rec.line_secret.take() } else { None };
        let secret_tx = line_secret.or(secret_tx);
        let overflow = rec.line.take_overflow_started();
        for _ in 0..overflow {
            fx.push(Effect::Warn(format!(
                "console line 超過 16385 bytes，整行丟棄（com={} client_id={client_id}）",
                self.profile.com
            )));
        }
        let echo = if hide_local_echo {
            out.echo.into_iter().filter(|byte| *byte == b'\r').collect()
        } else {
            out.echo
        };
        if !echo.is_empty() {
            fx.push(Effect::ConsoleOut {
                client_id: client_id.to_string(),
                item: OutItem::Display {
                    bytes: echo,
                    iac_escaped: false,
                },
            });
        }
        let mut submitted = false;
        for line in out.lines {
            let mut line_secret_tx = secret_tx.clone();
            if let Some(secret_tx) = line_secret_tx.as_mut() {
                if secret_tx
                    .window_snapshot
                    .and_then(|snapshot| snapshot.generation())
                    .is_some()
                {
                    let secret_len = line.len();
                    secret_tx.window_secret_range = Some(HumanSecretRange {
                        secret_len,
                        line_end: Some(secret_len.saturating_add(1)),
                    });
                }
            }
            submitted |= self.submit_console_line(client_id, line, line_secret_tx, now, fx);
        }
        submitted
    }

    fn submit_console_line(
        &mut self,
        client_id: &str,
        line: String,
        secret_tx: Option<SecretTx>,
        now: Mono,
        fx: &mut Vec<Effect>,
    ) -> bool {
        let bytes = line.len();
        match self.admit_console_line(client_id, line, secret_tx, None, now, fx) {
            Ok(()) => true,
            Err(code) => {
                if LINE_REJECT_WARN_CODES.contains(&code.as_str()) {
                    fx.push(Effect::Warn(format!(
                        "console line 被拒（com={} client_id={client_id} error_code={code} bytes={bytes}）",
                        self.profile.com
                    )));
                }
                false
            }
        }
    }

    /// 一行 human console 命令進 arbiter；被拒時回 error_code（WARNING 由呼叫端決定）。`orphan` 為孤兒整行的離線標記與
    /// 丟棄摘要：入列後保留到開始執行為止（issue 355 O10）。
    fn admit_console_line(
        &mut self,
        client_id: &str,
        line: String,
        secret_tx: Option<SecretTx>,
        orphan: Option<(OrphanMark, OrphanDrop)>,
        now: Mono,
        fx: &mut Vec<Effect>,
    ) -> Result<(), String> {
        let mode = human_console_mode(&line, self.path_flavor)
            .as_str()
            .to_string();
        let req = SubmitReq {
            session_id: self.sid.clone(),
            command: line,
            source: format!("human:{client_id}"),
            mode,
            timeout_s: 30.0,
            priority: 100,
            expected_duration_s: None,
            completion_regex: None,
            expect_reboot: false,
            trusted_human: true,
            secret_tx,
            origin: SubmitOrigin::HumanConsole {
                client_id: client_id.to_string(),
            },
        };
        let cmd_id = self.next_uuid();
        match self
            .deps
            .registry
            .admit(req, self.queue_registered, cmd_id, &self.wall_iso())
        {
            Ok(admitted) => {
                if let Some((mark, drop)) = orphan {
                    self.orphan_lines.push(QueuedOrphanLine {
                        cmd_id: admitted.queued.cmd_id.clone(),
                        mark,
                        drop,
                    });
                }
                self.note_tick_close_interactive(&admitted.queued);
                self.queue.push(admitted.queued, &self.deps.registry);
                fx.extend(self.start_next(now));
                Ok(())
            }
            Err(result) => Err(result
                .get("error_code")
                .and_then(PyValue::as_str)
                .unwrap_or("")
                .to_string()),
        }
    }

    /// `ControlEvent::ConsoleConnected`（TCP／com0com accept；ownership 依 `on_stream_accept`）。
    pub(super) fn console_connected(
        &mut self,
        client_id: String,
        lifetime: u64,
        label: String,
        vtty: String,
        kind: ConsoleTransportKind,
        close_gen: u64,
        now: Mono,
    ) -> Vec<Effect> {
        if close_gen < self.human.close_gen {
            // hub 於 close-all 之前 accept、事件晚於 release Phase 1 到達：Python accept 與 begin_drain 同鎖，release
            // 必關閉此 client；不登記、不授 owner，並要求 hub 關閉（hub 處理 close-all 時多半已關，重送為 no-op）。
            return vec![Effect::ConsoleClose { client_id }];
        }
        self.clear_tcp_mirror_revocations_for_client(&client_id);
        self.human.next_lifetime = self.human.next_lifetime.max(lifetime);
        self.human.consoles.insert(
            client_id.clone(),
            ConsoleRecord {
                client_id: client_id.clone(),
                client_lifetime: lifetime,
                label,
                vtty,
                kind,
                internal: false,
                attached_at: now,
                line: LineEditor::new(),
                line_epoch: 0,
                password_line: None,
                line_secret: None,
            },
        );
        if self.human.primary_client_id.is_none() {
            self.human.primary_client_id = Some(client_id.clone());
        }
        self.human.peer_present.insert(client_id.clone(), true);
        let before = self.human.ownership.interactive_owner.clone();
        self.human.ownership.on_stream_accept(&client_id);
        self.after_owner_change(before);
        self.sync_tcp_console_lease(now);
        Vec::new()
    }

    /// `DataEvent::ConsoleDisconnected`（`_drop_console_client`，#136；與同 client 輸入同一條 data lane）。
    pub(super) fn console_disconnected(&mut self, client_id: &str, lifetime: u64) -> Vec<Effect> {
        let mut fx = Vec::new();
        self.clear_tcp_mirror_revocation_for_client_lifetime(client_id, lifetime);
        if !self.human.is_live(client_id, lifetime) {
            return Vec::new();
        }
        // issue 355（O2、O3）：離線當下就切割——完整行留作孤兒輸入、殘片記錄後丟棄（含 lane 仍有 backlog 而延後移除
        // console 紀錄的情況，離線時刻從此刻起算）；console 照現況立即移除，只有既有的 lane backlog 延後移除維持現狀。
        if self.begin_offline_removal(client_id, lifetime, PendingConsoleRemoval::Drop, &mut fx) {
            return fx;
        }
        let before = self.human.ownership.interactive_owner.clone();
        self.human.ownership.on_drop(client_id);
        self.after_owner_change(before);
        self.forget_tcp_console_mirror_for_client(client_id, lifetime);
        let removed = self.human.lane.remove_client(client_id);
        self.settle_removed_replays(&removed);
        self.human.remove_console(client_id);
        self.prune_tcp_mirror_revocations();
        self.sync_tcp_console_lease(self.now_cache);
        if self.released_input_gate != ReleasedInputGate::Off {
            // issue 329（BC-39 L6）：沒有 bridge 時 vtty 跟著保留的 primary。
            self.recompute_vtty_cache();
        }
        fx
    }

    /// lane 刪除（斷線／溢位／prune）的項目中屬於現行 hold 的回放一併結算，避免 hold 永不釋放（D-22(3)）。
    /// hold 因此釋放時，事件結尾由 `kick_after_hold_release` 讓佇列繼續出列。
    pub(super) fn settle_removed_replays(&mut self, removed: &[BacklogItem]) {
        let Some(current) = self.human.replay_hold.as_ref().map(|h| h.hold_id) else {
            return;
        };
        let n = removed
            .iter()
            .filter(|b| b.kind == (BacklogKind::Replay { hold: current }))
            .count();
        if n > 0 && self.hold_settled(n) {
            self.hold_release_kick = true;
        }
    }

    /// `ControlEvent::ConsoleScan`：更新 peer 判定（D-09）；hub 掃描另做 peer grace 與 self-heal（Task 7）。
    pub(super) fn console_scan(&mut self, scan: ConsoleScanSnapshot, source: crate::human_console::ScanSource, now: Mono) -> Vec<Effect> {
        let crate::human_console::HumanConsoleState {
            consoles, peer_present, ..
        } = &mut self.human;
        for (cid, rec) in consoles.iter() {
            let present = match (&scan.held, rec.kind) {
                (_, ConsoleTransportKind::TcpTelnet | ConsoleTransportKind::Com0com) => true,
                (None, _) => true,
                (Some(held), ConsoleTransportKind::Pty) => held.contains(&rec.vtty),
            };
            peer_present.insert(cid.clone(), present);
        }
        let mut fx = Vec::new();
        if matches!(source, crate::human_console::ScanSource::Hub) {
            // 07 Task 9 Step 3.4：先 reap（Python `reap_stale_consoles`，#76），再做 Task 7 的 peer grace 與 self-heal。
            if let Some(held) = scan.held.as_ref() {
                self.reap_stale_consoles(held, now, &mut fx);
            }
            if self.released_input_gate != ReleasedInputGate::Off {
                // issue 329（BC-39 L6）：RELEASED 期間回收後 vtty 跟著剩下的保留者。
                self.recompute_vtty_cache();
            }
            self.after_console_scan(now);
        }
        fx
    }

    /// `uart_io.py:1458-1507`：回收非 internal、PTY、非 owner／suspended owner、已滿 `STALE_CONSOLE_GRACE_S`、
    /// 不在 held 的 console；primary 被回收時轉給剩下的第一個（`remove_console`）。`held=None`（掃描失敗）不回收。
    fn reap_stale_consoles(&mut self, held: &std::collections::HashSet<String>, now: Mono, fx: &mut Vec<Effect>) {
        let human_cid = |o: &Option<String>| o.as_deref().and_then(|o| o.strip_prefix("human:")).map(str::to_string);
        let protected = [
            human_cid(&self.human.ownership.interactive_owner),
            human_cid(&self.human.ownership.suspended_owner),
        ];
        let grace = super::lease_p6::secs_to_ns(sw_proto::constants::STALE_CONSOLE_GRACE_S);
        let stale: Vec<String> = self
            .human
            .consoles
            .values()
            .filter(|c| !c.internal && c.kind == ConsoleTransportKind::Pty)
            .filter(|c| !protected.iter().any(|p| p.as_deref() == Some(c.client_id.as_str())))
            .filter(|c| !self.is_console_removal_pending(&c.client_id))
            .filter(|c| now.saturating_sub(c.attached_at) >= grace)
            .filter(|c| !held.contains(&c.vtty))
            .map(|c| c.client_id.clone())
            .collect();
        for cid in stale {
            // issue 416：lane 仍有佇列項目時比照斷線先結算再移除；沒有則照原本立即移除。
            let lifetime = self
                .human
                .consoles
                .get(&cid)
                .map(|console| console.client_lifetime)
                .unwrap_or_default();
            if self.begin_offline_removal(&cid, lifetime, PendingConsoleRemoval::Cleanup, fx) {
                continue;
            }
            let removed = self.human.lane.remove_client(&cid);
            self.settle_removed_replays(&removed);
            self.human.remove_console(&cid);
            self.prune_tcp_mirror_revocations();
            self.human.peer_present.remove(&cid);
            fx.push(Effect::ConsoleClose { client_id: cid });
        }
    }

    /// TCP console 後端的 `attach_console`（`session_manager.py:6744-6756`、`uart_io.py:2578-2590`）：human 直接連端點，
    /// client 於 accept 時建立、raw ownership 由 `on_stream_accept` 授予；此處只回端點、不開 lease。
    fn console_attach_tcp(&mut self, label: Option<String>, now: Mono) -> PyDict {
        if !self.human.tcp_console
            || self.generations.conn_epoch.is_none()
            || !matches!(self.state, SessionState::Ready | SessionState::Attached)
        {
            return self.selector_error("SESSION_NOT_READY");
        }
        if self.tick_close_hold.is_some() {
            return self.selector_error("SESSION_INTERACTIVE_BUSY");
        }
        // listener 沒開成（指定的 port 與隨機 port 都綁不到）：沒有可連的端點，不得回成功；重新開埠時再試。
        let Some(endpoint) = self.human.console_endpoint.clone() else {
            return self.selector_error("SESSION_NOT_READY");
        };
        if self.human.vtty_cache.is_none() {
            self.human.vtty_cache = Some(endpoint.clone());
        }
        let mut payload = pydict! {
            "ok" => true,
            "client_id" => PyValue::Null,
            "label" => label.map(PyValue::from).unwrap_or(PyValue::Null),
            "vtty" => endpoint.clone(),
            "endpoint" => endpoint,
            "transport" => "tcp",
            "protocol" => "telnet",
        };
        payload.insert("session", self.session_value(now));
        payload
    }

    /// `SessionRequest::ConsoleAttach`（PTY；`attach_console`，`session_manager.py:6740-6773`）。
    pub(super) fn console_attach(&mut self, label: Option<String>, pty: Option<PtyInfo>, reply: Reply, now: Mono) -> Vec<Effect> {
        let mut fx = Vec::new();
        let Some(pty) = pty else {
            fx.push(Effect::Reply(reply, Ok(self.console_attach_tcp(label, now))));
            return fx;
        };
        if self.generations.conn_epoch.is_none()
            || !matches!(self.state, SessionState::Ready | SessionState::Attached)
        {
            fx.push(Effect::ConsoleDiscard { token: pty.token });
            fx.push(Effect::Reply(reply, Ok(self.selector_error("SESSION_NOT_READY"))));
            return fx;
        }
        if self.tick_close_hold.is_some() {
            // #56：tick 到期還原結算前（`_interactive_post_close`）。
            fx.push(Effect::ConsoleDiscard { token: pty.token });
            fx.push(Effect::Reply(reply, Ok(self.selector_error("SESSION_INTERACTIVE_BUSY"))));
            return fx;
        }
        let client_id = pty.client_id.clone();
        let label = label
            .as_deref()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| client_id.clone());
        let lifetime = self.human.alloc_lifetime();
        self.human.consoles.insert(
            client_id.clone(),
            ConsoleRecord {
                client_id: client_id.clone(),
                client_lifetime: lifetime,
                label: label.clone(),
                vtty: pty.slave_path.clone(),
                kind: ConsoleTransportKind::Pty,
                internal: false,
                attached_at: now,
                line: LineEditor::new(),
                line_epoch: 0,
                password_line: None,
                line_secret: None,
            },
        );
        if self.human.primary_client_id.is_none() {
            self.human.primary_client_id = Some(client_id.clone());
        }
        if self.human.vtty_cache.is_none() {
            self.human.vtty_cache = Some(pty.slave_path.clone());
        }
        let mut payload = pydict! {
            "ok" => true,
            "client_id" => client_id.clone(),
            "label" => label.clone(),
            "vtty" => pty.slave_path,
        };
        self.refresh_lease(now);
        if self.lease.is_none() {
            let timeout = self
                .profile
                .template
                .hard_timeout_s
                .max(sw_proto::constants::ATTACHED_CONSOLE_LEASE_TIMEOUT_S);
            let id = self.open_lease(&format!("human:{client_id}"), timeout, false, now);
            payload.insert("interactive_session_id", PyValue::from(id));
            payload.insert("interactive_owner", PyValue::Bool(!self.fg_slot_busy()));
        }
        payload.insert("session", self.session_value(now));
        fx.push(Effect::ConsoleAdopt {
            token: pty.token,
            client_id: client_id.clone(),
            client_lifetime: lifetime,
            label: label.clone(),
            response: Some(payload.clone()),
        });
        fx.push(Effect::Reply(reply, Ok(payload)));
        fx
    }

    /// P6 Task 9 步驟 5：登記哨兵 primary（`label="primary"`、`internal=true`），`session.vtty_path = bridge.vtty_path`；
    /// 已有保留 console 時（Python 沿用 preserved）丟棄預建 PTY。
    ///
    /// issue 329（審查 V053-fbf0baa-1）：`release_reclaim` 為 release 收回（`reclaim_released_consoles` 之後仍有保留者）。
    /// 丟棄的前提是保留者裡有 internal 哨兵（哨兵跟著任一保留者一起保留）；哨兵在 release 之前已被 `console-detach` 移除時不成立，
    /// 此時新哨兵照常登記為 internal，排在保留者之後並接手 primary 與 vtty，與 release 前的組成相同（哨兵 primary、保留者
    /// 不是）：primary 不會被當成過期 console 清掉，保留者不論怎麼離開 vtty 都有效（審查 V053-145f59a-1、-2）。
    /// clear／recover 的路徑不變。
    pub(super) fn register_sentinel(&mut self, pty: PtyInfo, release_reclaim: bool, now: Mono) -> Vec<Effect> {
        let keeps_internal = self.human.consoles.values().any(|c| c.internal);
        if !self.human.consoles.is_empty() && (!release_reclaim || keeps_internal) {
            return vec![Effect::ConsoleDiscard { token: pty.token }];
        }
        let lifetime = self.human.alloc_lifetime();
        let label = "primary".to_string();
        let client_id = pty.client_id.clone();
        self.human.consoles.insert(
            client_id.clone(),
            ConsoleRecord {
                client_id: client_id.clone(),
                client_lifetime: lifetime,
                label: label.clone(),
                vtty: pty.slave_path.clone(),
                kind: ConsoleTransportKind::Pty,
                internal: true,
                attached_at: now,
                line: LineEditor::new(),
                line_epoch: 0,
                password_line: None,
                line_secret: None,
            },
        );
        self.human.primary_client_id = Some(client_id.clone());
        self.human.vtty_cache = Some(pty.slave_path);
        vec![Effect::ConsoleAdopt {
            token: pty.token,
            client_id,
            client_lifetime: lifetime,
            label,
            response: None,
        }]
    }

    /// issue 329（BC-39 L1）：release 時保留的 console。只限 PTY（TCP、com0com 照舊關閉）；外部有人開著（`peer_present`，
    /// 最近一次掃描；從未掃描或掃描失敗視為有人），或非 internal 且仍在 `STALE_CONSOLE_GRACE_S` 內（剛 attach、掃描還
    /// 看不到 holder）。只要有任何一個這樣的 console，沒人開著的 internal 哨兵也一起保留：`serialwrap-minicom` 開的是自己
    /// attach 的 console，哨兵才是 `session list` 的 vtty，一起保留 vtty 才會與 release 前相同（審查 V053-145f59a-1、-2）。
    /// 都沒有人開著時全部關閉，與今天相同。已在延後移除中的不保留。回傳順序與 `consoles` 相同。
    pub(super) fn release_retain_set(&self, now: Mono) -> Vec<String> {
        let grace = super::lease_p6::secs_to_ns(sw_proto::constants::STALE_CONSOLE_GRACE_S);
        let candidates: Vec<&ConsoleRecord> = self
            .human
            .consoles
            .values()
            .filter(|c| c.kind == ConsoleTransportKind::Pty)
            .filter(|c| !self.is_console_removal_pending(&c.client_id))
            .collect();
        let in_use = |c: &ConsoleRecord| {
            self.human.peer_present.get(&c.client_id).copied().unwrap_or(true)
                || (!c.internal && now.saturating_sub(c.attached_at) < grace)
        };
        if !candidates.iter().any(|c| in_use(c)) {
            return Vec::new();
        }
        candidates
            .into_iter()
            .filter(|c| c.internal || in_use(c))
            .map(|c| c.client_id.clone())
            .collect()
    }

    /// issue 329（BC-39 L3）：RELEASED 期間（含收回後、屏障之前）丟棄的一段 console 輸入：一筆 WARNING 與一筆
    /// `console_input_rejected`（reason=release，`items=1`，不含內容；不受 D-19 限速）。
    fn record_released_input_drop(
        &mut self,
        client_id: &str,
        lifetime: u64,
        input_epoch: u64,
        bytes: usize,
        fx: &mut Vec<Effect>,
    ) {
        let drop = OrphanDrop {
            client_id: client_id.to_string(),
            client_lifetime: lifetime,
            input_epoch,
            bytes,
        };
        self.record_orphan_drop(&drop, InvalidateReason::Release.as_str(), fx);
    }

    /// issue 329（BC-39 L3）：進入 RELEASED 時對保留的 console 各送一行說明（誰、原因、收回前輸入不會送出）。
    pub(super) fn notify_released_consoles(&mut self) {
        if self.released_input_gate != ReleasedInputGate::Released {
            return;
        }
        let source = notice_field(self.released_by.as_deref().unwrap_or("-"));
        let reason = match &self.released_reason {
            PyValue::Null => "-".to_string(),
            PyValue::Str(s) => notice_field(s),
            other => notice_field(&sw_proto::pyjson::dumps(other, &sw_proto::pyjson::RPC_WIRE)),
        };
        let line = format!(
            "\r\n[serialwrap] {} 已由 {source} 釋出（原因：{reason}）。收回前在此輸入的內容不會送出。\r\n",
            self.profile.com
        );
        self.push_console_notice(&line);
    }

    /// issue 498：lease 期間暫存的半行已逾時丟棄（SC-31(b)）。前半行可能還在板子的輸入列上，只提醒打字的那個 console；daemon 不寫 UART。
    pub(super) fn notify_stored_input_expired(&mut self, client_id: &str, fx: &mut Vec<Effect>) {
        if !self.human.consoles.contains_key(client_id) || self.is_console_hidden(client_id) {
            return;
        }
        let line = format!(
            "\r\n[serialwrap] {} 等候期間打的字已逾時丟棄。板子上可能還留著前半行，按 Enter 前請先確認，或按 Ctrl-U 清除。\r\n",
            self.profile.com
        );
        fx.push(Effect::ConsoleOut {
            client_id: client_id.to_string(),
            item: OutItem::Display { bytes: line.into_bytes(), iac_escaped: false },
        });
    }

    /// issue 503（R7）：`client_id` 的字沒有送出（暫存超過上限整段清掉，或整行以 `SESSION_INTERACTIVE_BUSY` 結束），而板子上還
    /// 留著他自己先前直接送出、還沒結束的前半行時，只對他顯示一行說明。是否留著前半行只看 uart_bridge 的半行狀態
    /// （`human_line_snapshot` 的 `half_line` 與 `client_id`）；半行已被 Enter、Ctrl-U、Ctrl-C 結束時不說明。daemon 不寫 UART、
    /// 不加 WAL 事件，說明裡不帶出任何輸入內容。
    pub(super) fn notify_unsent_input(&mut self, client_id: &str, fx: &mut Vec<Effect>) {
        if !self.human.consoles.contains_key(client_id) || self.is_console_hidden(client_id) {
            return;
        }
        let snapshot = self.deps.rx.human_line_snapshot(self.now_cache);
        if !snapshot.half_line || snapshot.client_id.as_deref() != Some(client_id) {
            return;
        }
        let line = format!(
            "\r\n[serialwrap] {} 剛才打的字沒有送出。板子上可能還留著前半行，按 Enter 前請先確認，或按 Ctrl-U 清除。\r\n",
            self.profile.com
        );
        fx.push(Effect::ConsoleOut {
            client_id: client_id.to_string(),
            item: OutItem::Display { bytes: line.into_bytes(), iac_escaped: false },
        });
    }

    /// 每個 console 一份 Display（塞住的 console 照 ring 規則丟最舊，不阻塞、不關閉 console）。
    fn push_console_notice(&mut self, line: &str) {
        let cids: Vec<String> = self.human.consoles.keys().cloned().collect();
        for client_id in cids {
            self.fx_buf.push(Effect::ConsoleOut {
                client_id,
                item: OutItem::Display {
                    bytes: line.as_bytes().to_vec(),
                    iac_escaped: false,
                },
            });
        }
    }

    /// issue 329（BC-39 L4、L6）：新 bridge 接上時處理 release 保留的 console。依最新持有者判定（`release_retain_set`）
    /// 關閉已沒人開著的；全部關閉時行為與沒有保留時相同（新哨兵照常登記）。仍有保留時請 hub 讀完收回前的輸入並送回屏障，
    /// 屏障到達前輸入照樣丟棄。保留者含 internal 哨兵時沿用它的 primary 與 vtty，新哨兵由 `register_sentinel` 丟棄；
    /// 不含時（release 前已被 `console-detach` 移除）新哨兵照常登記並接手 primary 與 vtty（審查 V053-fbf0baa-1、V053-145f59a-1、-2）。
    pub(super) fn reclaim_released_consoles(&mut self, now: Mono) -> Vec<Effect> {
        let mut fx = Vec::new();
        if self.released_input_gate != ReleasedInputGate::Released {
            return fx;
        }
        let keep = self.release_retain_set(now);
        let closed: Vec<String> = self
            .human
            .consoles
            .keys()
            .filter(|cid| !keep.contains(cid))
            .cloned()
            .collect();
        for client_id in closed {
            let removed = self.human.lane.remove_client(&client_id);
            self.settle_removed_replays(&removed);
            self.human.remove_console(&client_id);
            fx.push(Effect::ConsoleClose { client_id });
        }
        if self.retained_human.as_ref().is_some_and(|(owner, ..)| {
            !owner
                .strip_prefix("human:")
                .is_some_and(|cid| self.human.consoles.contains_key(cid))
        }) {
            self.retained_human = None;
        }
        if self.human.consoles.is_empty() {
            self.released_input_gate = ReleasedInputGate::Off;
            self.human.vtty_cache = None;
            return fx;
        }
        self.last_input_barrier = self.last_input_barrier.saturating_add(1);
        let token = self.last_input_barrier;
        self.released_input_gate = ReleasedInputGate::AwaitBarrier(token);
        self.recompute_vtty_cache();
        fx.push(Effect::ConsoleInputBarrier { token });
        fx
    }

    /// issue 329（BC-39 L3）：`DataEvent::ConsoleInputBarrier`。hub 讀到的收回前輸入各記一筆；token 為目前等待者時解除閘門，
    /// 並對 console 顯示一行已收回。
    pub(super) fn console_input_barrier(
        &mut self,
        token: u64,
        dropped: Vec<crate::mailbox::BarrierDrop>,
    ) -> Vec<Effect> {
        let mut fx = Vec::new();
        for d in dropped {
            self.record_released_input_drop(&d.client_id, d.client_lifetime, d.input_epoch, d.bytes, &mut fx);
        }
        if self.released_input_gate == ReleasedInputGate::AwaitBarrier(token) {
            self.released_input_gate = ReleasedInputGate::Off;
            let line = format!(
                "\r\n[serialwrap] {} 已收回，此 console 恢復輸入。\r\n",
                self.profile.com
            );
            self.push_console_notice(&line);
        }
        fx
    }

    /// drain Phase 1 差量（增補 #11）：回放撤銷、BC-02 失效、ownership 重設、retained human、Release 關閉 console
    /// （issue 329：外部仍開著的 PTY console 保留，見 [`Self::release_retain_set`]）。
    pub(super) fn human_phase1(&mut self, kind: &StopKind, now: Mono, fx: &mut Vec<Effect>) {
        self.deps.fence.with(|f| f.login_probe_guard = None);
        self.revoke_replay();
        self.deps.fence.with(|f| f.replay_auth = None);
        self.human.replay_hold = None;
        // drain 已終止所有回放；不讓尚未完成的 handoff ticket 阻塞後續停止收尾。
        self.replay_admission = None;
        self.human.replay_after_revoked = false;
        self.tick_close_hold = None;
        self.tick_close_interactive.clear();
        self.fg_adm = None;
        self.fg_origin = None;
        // WP6-1：drain 結束在途前景命令，可信標記與來源快照一併清除，不讓下一筆命令承接。
        self.fg_trusted_human = false;
        self.fg_source = None;
        // ownership 於下方 reset_for_stop 歸零；在途 probe 的 suspend 旗標隨世代失效，完成時不再 resume。
        self.self_test_suspend_gen = self.self_test_suspend_gen.wrapping_add(1);
        let reason = if *kind == StopKind::Release {
            InvalidateReason::Release
        } else {
            InvalidateReason::Recovery
        };
        // issue 355（O10）：排隊中的孤兒整行照本次 reason 記錄；命令紀錄的錯誤碼與隨後的佇列沖刷一致。
        let code = if *kind == StopKind::Shutdown {
            "FLUSHED_BY_SHUTDOWN"
        } else {
            "FLUSHED_BY_RECOVERY"
        };
        self.discard_orphan_lines(reason.as_str(), code, fx);
        self.invalidate_input(reason, fx);
        self.human.lane.reset();
        // `uart_io.py:1113-1115`：bridge 停止時關閉 listener、端點清為 None（executor 於 BeginDrain 停 hub listener）。
        self.human.console_endpoint = None;
        if let Some(lease) = self.lease.as_ref().filter(|l| l.is_human()) {
            self.retained_human = Some((lease.owner.clone(), lease.timeout_s, lease.mirror_client_lifetime));
        }
        let before = self.human.ownership.interactive_owner.clone();
        self.human.ownership.reset_for_stop();
        self.after_owner_change(before);
        if *kind == StopKind::Removed {
            fx.push(Effect::ConsoleStopSerial);
        }
        if *kind == StopKind::Release {
            // 行編輯器裡的半行收回後不得送出，不論 console 保留或關閉都丟棄並記錄（issue 493）。
            let epoch = self.generations.input_epoch;
            let mut halves = Vec::new();
            for rec in self.human.consoles.values_mut() {
                let len = rec.line.buffered_len();
                if len > 0 {
                    rec.line = LineEditor::new();
                    rec.line_secret = None;
                    halves.push((rec.client_id.clone(), rec.client_lifetime, len));
                }
            }
            for (cid, lifetime, len) in halves {
                self.record_released_input_drop(&cid, lifetime, epoch, len, fx);
            }
            // issue 329：保留判定在 release 受理時算一次（回覆的 closed／retained 與此處一致）；已 RELEASED 再 release
            // 等沒有預先判定的路徑於此判定。
            let keep = self
                .release_keep
                .take()
                .unwrap_or_else(|| self.release_retain_set(now));
            if keep.is_empty() {
                // 一律送出（含 core 尚無 console 時）：hub 可能已 accept、事件仍在途（sol 補審 High #2）。
                fx.push(Effect::ConsoleCloseAll);
                self.clear_console_registration();
            } else {
                // 其餘 console 與已 accept、尚未登記的連線照樣撤銷（close 世代照常遞增）；保留者的 fd、路徑、client id、
                // label、順序不變，primary 不在保留之列時轉給第一個保留者（`remove_console`）。
                self.released_input_gate = ReleasedInputGate::Released;
                fx.push(Effect::ConsoleCloseAllExcept { keep: keep.clone() });
                self.human.close_gen += 1;
                let closed: Vec<String> = self
                    .human
                    .consoles
                    .keys()
                    .filter(|cid| !keep.contains(cid))
                    .cloned()
                    .collect();
                for cid in closed {
                    self.human.remove_console(&cid);
                }
                self.pending_console_removals.clear();
                self.prune_tcp_mirror_revocations();
                self.human.peer_present.retain(|cid, _| keep.contains(cid));
                // DF-20：舊 lease 已於上方失效；owner 的 console 有保留時，收回後以新 id 重建（`restore_retained_human`）。
                let owner_kept = self.retained_human.as_ref().is_some_and(|(owner, _, tcp)| {
                    tcp.is_none()
                        && owner
                            .strip_prefix("human:")
                            .is_some_and(|cid| keep.iter().any(|k| k == cid))
                });
                if !owner_kept {
                    self.retained_human = None;
                }
            }
        }
        // Python drain：`session.vtty_path = preserved.primary_vtty()`；release 時 console 全關 → None。
        self.human.vtty_cache = self
            .human
            .primary_client_id
            .as_ref()
            .and_then(|p| self.human.consoles.get(p))
            .map(|c| c.vtty.clone());
    }

    /// P7：沿用全部關閉的 actor 清理，拒絕關閉前仍在途的連線事件。
    pub(super) fn clear_console_registration(&mut self) {
        self.human.close_gen += 1;
        self.human.consoles.clear();
        self.pending_console_removals.clear();
        self.prune_tcp_mirror_revocations();
        self.human.peer_present.clear();
        self.human.primary_client_id = None;
        self.retained_human = None;
        self.human.vtty_cache = None;
        // 保留的 console 都沒了，閘門沒有要保護的對象；換板時舊 hub 也不會再送回屏障。
        self.released_input_gate = ReleasedInputGate::Off;
    }

    /// 06 命令出列時的前景 hook（D-10：只有 `SubmitOrigin::HumanConsole` 不 suspend）。
    ///
    /// 可信標記與來源快照一律先歸零：非命令前景（P8 file transfer）不承接上一筆命令的資格；
    /// 命令請求改經 [`Self::command_fg_begin_req`] 於此之後寫入快照。
    pub(super) fn command_fg_begin(&mut self, origin: &SubmitOrigin, interactive_mode: bool) {
        self.fg_origin = Some(origin.clone());
        self.fg_trusted_human = false;
        self.fg_source = None;
        let source_is_agent = !matches!(origin, SubmitOrigin::HumanConsole { .. }) && !interactive_mode;
        let mut fx = Effects(Vec::new());
        let adm = self.fg_begin(source_is_agent, &mut fx);
        self.fg_adm = Some(adm);
    }

    /// 命令請求出列時的前景 hook（WP6-1，OD-74）：沿用 [`Self::command_fg_begin`] 的 admission／suspend，
    /// 另保存請求的 `trusted_human` 與正規化 `source`，供結算時的逾時／reboot 升格判定與 lease owner 使用
    /// （Python `session_manager.py:6476-6504`、`:6988-7012`：`human` 取自 `trusted_human`、`owner=source`）。
    pub(super) fn command_fg_begin_req(&mut self, req: &SubmitReq, interactive_mode: bool) {
        self.command_fg_begin(&req.origin, interactive_mode);
        self.fg_trusted_human = req.trusted_human;
        self.fg_source = Some(req.source.clone());
    }

    /// 06 命令結算時的前景 hook。
    pub(super) fn command_fg_finish(&mut self, fx: &mut Vec<Effect>) {
        self.fg_origin = None;
        self.fg_trusted_human = false;
        self.fg_source = None;
        if let Some(adm) = self.fg_adm.take() {
            let mut out = Effects(Vec::new());
            self.fg_finish(adm, &mut out);
            fx.extend(out.0);
        }
    }

    /// self-test probe 的 suspend 與回放（增補 #12）：回傳本 probe 的 suspend 憑證（未 suspend 為 `None`），
    /// 由呼叫端存入該 op 的 `PendingOp::SelfTest`（sol P6-e9b5c61-1：並行 probe 不得共用旗標）。
    pub(super) fn self_test_suspend_begin(&mut self) -> Option<u64> {
        let mut fx = Effects(Vec::new());
        self.human_suspend_begin(&mut fx).then_some(self.self_test_suspend_gen)
    }

    /// 結算單一 probe 的 suspend：只有同世代（期間未經 drain Phase 1 重設 ownership）者 resume。
    pub(super) fn self_test_suspend_end(&mut self, token: Option<u64>, fx: &mut Vec<Effect>) {
        if token.is_some_and(|gen| gen == self.self_test_suspend_gen) {
            let mut out = Effects(Vec::new());
            self.human_suspend_end(true, &mut out);
            fx.extend(out.0);
        }
    }

    /// 測試與 RPC 共用：產生 12-hex client id（`uuid.uuid4().hex[:12]`）。
    pub fn new_console_client_id(rng: &dyn Fn(&mut [u8])) -> String {
        let mut fill = |b: &mut [u8]| rng(b);
        uuid4_hex(&mut fill).chars().take(12).collect()
    }
}

/// issue 329（BC-39 L3）：說明行的 source／reason：去掉 C0、DEL 與 C1 控制字元，超過 `NOTICE_FIELD_MAX_CHARS` 個字元截斷並
/// 以「…」結尾；清完為空時顯示「-」。
const NOTICE_FIELD_MAX_CHARS: usize = 64;

pub(crate) fn notice_field(raw: &str) -> String {
    let clean: Vec<char> = raw
        .chars()
        .filter(|c| {
            let u = *c as u32;
            !(u < 0x20 || u == 0x7f || (0x80..=0x9f).contains(&u))
        })
        .collect();
    if clean.is_empty() {
        return "-".to_string();
    }
    if clean.len() > NOTICE_FIELD_MAX_CHARS {
        let mut out: String = clean[..NOTICE_FIELD_MAX_CHARS - 1].iter().collect();
        out.push('…');
        return out;
    }
    clean.into_iter().collect()
}
