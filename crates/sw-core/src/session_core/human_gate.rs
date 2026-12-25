//! issue 364（BC-27）：人機仲裁閘門（`session_core` 子模組，可直接操作私有欄位）。
//!
//! raw owner console（或其 DeferredBuffer 回放）的 human TX 被 UART 接受時開啟 human 行；邊界之後每個批 0
//! prompt 候選依序關閉一條（行數與 RX 邊界由 `uart_bridge` 的 session gate 於 TX 接受與 RX 發布時點維護）。
//! 有 human 行在途時：
//! - agent 命令留在佇列等待（accepted、`started_at` 為 null、零 TX），開閘後依 arbiter 既有排序出列；
//! - 等待期限為 `min(最後一次 human TX + W, 第一次被擋 + Cmax)`，到期仍在途 → `SESSION_BUSY`＋`detail`；
//! - self-test／file.push／file.pull／interactive_open 立即回 `SESSION_BUSY`（R7；interactive_open 在卡住時放行，S5）。
//!
//! 零成本路徑：沒有在途 human 行、也沒有等待中的命令時不排計時器、不做額外工作。
//!
//! 半行（issue 264，BC-27，OD-126）：raw owner console 或回放送出、沒有以行終止符結束的 human 位元組開啟半行
//! （`uart_bridge` 的 `human_raw_line_open`，與 BC-22 完成判定共用）。半行在途視同 human 行在途，以上規則全部沿用；
//! 唯一例外是 H3(d) 的 200 ms 判定期間（程式執行中按的鍵在 human 行結案後等待判定）：閘門維持關閉，但不算卡住、
//! 不判到期，原期限落在這段期間的命令延到判定後再處理；有命令等待時計時器排在判定時刻。
//!
//! 結案觀察（issue 415，BC-27 擴充）：最後一條 human 行的候選出現後不立即結案；自最近一批 RX 起靜置滿 Q，或自首個
//! 足夠的候選起滿飢餓上限 C 才結案（Q、C 取自 `line_quiet.rs`，與一般 line 命令的 BC-30 同一套時機）。觀察期間閘門
//! 維持關閉、不算卡住、不判到期（與 200 ms 判定期間相同），有命令等待時計時器排在觀察的到期時刻；觀察期間的新 RX
//! 重算靜置並重新分類，候選不足時回到一般的關閉狀態，原期限落在觀察期內者延到重新分類的時刻。最後一條以外的行
//! 仍在候選當下關閉。
//!
//! 卡住（issue 364 第二張，OD-122 第 3 點，S1～S4）：human 行在途、最後一次 human TX 已知、且
//! `現在 − 最後一次 human TX ≥ W` 時，新送到的受管命令在 admission 之後立即結束為 `pending_human`
//! （不入列、零 TX、不寫完成 META，寫一筆 `outcome=pending` 的稽核 META）；已在等待的命令不受影響，照 R6 到期。
//!
//! 到期計時（R9）：core 只維護「目前應排定的到期時刻」（[`HumanGateState::timer_at`]），由 actor 在每次
//! dispatch 後以 [`SessionCore::take_human_gate_timer_update`] 取用並取代其計時器清單中的 `HumanGateExpiry`；
//! 期限延後時取代舊的計時，最後一筆等待結束時撤銷，清單中至多一筆。

use super::*;

/// R6：最後一次 human TX 起算的等待上限 W。
pub const HUMAN_GATE_IDLE_WAIT_NS: Mono = 10_000_000_000;
/// R6：命令第一次被擋起算的總上限 Cmax。
pub const HUMAN_GATE_TOTAL_CAP_NS: Mono = 60_000_000_000;
/// R6／R7 的 `detail.reason`。
pub(crate) const HUMAN_LINE_IN_FLIGHT: &str = "human_line_in_flight";
/// S2：卡住時 `pending_human` 的 `detail.reason`。
const HUMAN_LINE_STUCK: &str = "human_line_stuck";
/// S2：卡住時 `pending_human` 的 `detail.recommended_action`。
const RESOLVE_HUMAN_LINE: &str = "resolve_human_line";
/// R9 的 WAL META 事件名稱。
const HUMAN_ARBITRATION_EVENT: &str = "command_human_arbitration";

/// 單一等待中的 agent 命令。
#[derive(Debug, Clone)]
pub(super) struct HumanGateWait {
    first_blocked: Mono,
    human_client_id: Option<String>,
}

/// 閘門的 actor 端狀態。
#[derive(Debug, Default)]
pub(super) struct HumanGateState {
    /// 等待中的命令（cmd_id → 等待資訊）；BTreeMap 讓 META 寫出順序穩定。
    waits: std::collections::BTreeMap<String, HumanGateWait>,
    /// `start_next` 因閘門而未出列；開閘後須再試一次。
    deferred: bool,
    /// 目前應排定於 actor 計時器清單的到期時刻（`None`＝不應有任何 `HumanGateExpiry`）。
    timer_at: Option<Mono>,
    /// `timer_at` 自上次被 actor 取用後是否改變。
    timer_dirty: bool,
    /// 本事件內佇列沖刷的 R9 outcome（recover 成功時為 `recovered`）。
    flush_outcome: Option<&'static str>,
}

/// `detail` 物件（R6／R7／R10）。
pub(super) fn human_line_busy_detail() -> PyDict {
    pydict! { "reason" => HUMAN_LINE_IN_FLIGHT }
}

/// S2：卡住時 `pending_human` 的 `detail`（`idle_s` 以 `py_round` 取到小數第 3 位）。
fn human_line_stuck_detail(idle_ns: Mono) -> PyDict {
    pydict! {
        "reason" => HUMAN_LINE_STUCK,
        "idle_s" => PyValue::Float(py_round(idle_ns as f64 / 1_000_000_000.0, 3)),
        "recommended_action" => RESOLVE_HUMAN_LINE,
    }
}

impl SessionCore {
    /// 閘門是否因 human 行或半行在途而關閉（passthrough 不設閘門，R4；issue 264 H2）。
    pub(super) fn human_line_in_flight(&self, now: Mono) -> bool {
        !self.is_passthrough() && Self::gate_closed(&self.deps.rx.human_line_snapshot(now))
    }

    /// H2：human 行在途或半行在途任一成立，閘門就關閉。
    fn gate_closed(snapshot: &crate::uart_bridge::HumanLineSnapshot) -> bool {
        snapshot.in_flight()
    }

    /// S1：human 行是否卡住（非 passthrough、human 行在途、最後一次 human TX 已知且距今 `≥ W`）。卡住時回傳
    /// （距最後一次 human TX 的 ns，開啟目前在途行的 console client id）；最後一次 human TX 不明時不算卡住。
    pub(super) fn human_line_stuck(&self, now: Mono) -> Option<(Mono, Option<String>)> {
        if self.is_passthrough() {
            return None;
        }
        let snapshot = self.deps.rx.human_line_snapshot(now);
        // issue 264 H3(d)：200 ms 判定期間不算卡住；issue 415（G6）：結案觀察期間同樣不算卡住。
        if !Self::gate_closed(&snapshot) || snapshot.settle_due.is_some() || snapshot.observing {
            return None;
        }
        let idle = now.saturating_sub(snapshot.last_human_tx_mono?);
        (idle >= HUMAN_GATE_IDLE_WAIT_NS).then_some((idle, snapshot.client_id))
    }

    /// R7／S5：interactive_open 是否被閘門拒絕。human 行在途但未卡住時拒絕；卡住時放行，交給既有的
    /// `interactive_open_branches`（lease 形狀與 ownership 不變；卡住時 #53 soft preempt 不以 human 活躍視窗阻擋，
    /// 編排者更正第 7 點）。
    pub(super) fn human_gate_refuses_interactive_open(&self, now: Mono) -> bool {
        self.human_line_in_flight(now) && self.human_line_stuck(now).is_none()
    }

    /// S2～S4：受管命令在 admission（紀錄建立、輸入驗證全數通過）之後，若此刻卡住，就不入列，直接把紀錄結束為
    /// `pending_human`；回傳（稽核 META，RPC 回應）。回傳 `None` 表示未卡住（或可信 human），呼叫端照常入列。
    ///
    /// 不出列、不做 fg_begin、零 TX、不寫完成 META；寫一筆 `command_human_arbitration`（`outcome=pending`，等待的
    /// 開始與結束都是提交當下）。回應保留 admission 的其他欄位（`expect_reboot`、`warning` 等），`status` 改為
    /// `pending_human` 並在 `session_id` 之後加上與紀錄相同的 `detail`。
    pub(super) fn human_gate_pending_submit(
        &mut self,
        admitted: &crate::arbiter::Admitted,
        now: Mono,
    ) -> Option<(Effect, PyDict)> {
        if admitted.queued.req.is_trusted_human() {
            return None;
        }
        let (idle, human_client_id) = self.human_line_stuck(now)?;
        let cmd_id = admitted.queued.cmd_id.as_str();
        let detail = human_line_stuck_detail(idle);
        if !self
            .deps
            .registry
            .finish_pending_human(cmd_id, detail.clone(), &self.wall_iso())
        {
            return None;
        }
        let wait = HumanGateWait {
            first_blocked: now,
            human_client_id,
        };
        let meta = self.human_arbitration_meta(cmd_id, &wait, "pending", now);
        let mut response = PyDict::new();
        for (key, value) in admitted.response.0.iter() {
            if key.as_str() == "status" {
                response.insert(
                    "status",
                    PyValue::from(crate::arbiter::PENDING_HUMAN_STATUS),
                );
            } else {
                response.insert(key.as_str(), value.clone());
            }
            if key.as_str() == "session_id" {
                response.insert("detail", PyValue::Dict(detail.clone()));
            }
        }
        if response.get("detail").is_none() {
            response.insert("detail", PyValue::Dict(detail));
        }
        Some((meta, response))
    }

    /// `start_next` 的閘門判定：回傳 `true` 表示 agent 命令此刻不得出列。關閉時把佇列中受管的命令登記為等待。
    pub(super) fn human_gate_blocks_start(&mut self, now: Mono) -> bool {
        if self.is_passthrough() {
            return false;
        }
        // R1：human 行在 TX 被 UART 接受（或結果不明）時才開啟；尚未被接受的 human TX 不擋 agent 命令。
        let snapshot = self.deps.rx.human_line_snapshot(now);
        if !Self::gate_closed(&snapshot) {
            return false;
        }
        for command in self.queue.iter() {
            if command.req.is_trusted_human() {
                continue;
            }
            let accepted = self
                .deps
                .registry
                .get(&command.cmd_id)
                .is_some_and(|record| {
                    record.get("status").and_then(PyValue::as_str) == Some("accepted")
                });
            if !accepted {
                continue;
            }
            let wait = self
                .human_gate
                .waits
                .entry(command.cmd_id.clone())
                .or_insert_with(|| HumanGateWait {
                    first_blocked: now,
                    human_client_id: snapshot.client_id.clone(),
                });
            if wait.human_client_id.is_none() {
                wait.human_client_id = snapshot.client_id.clone();
            }
        }
        self.human_gate.deferred = true;
        true
    }

    /// 出列的命令若曾等待：寫出 `opened` 並結束等待（R9）。
    pub(super) fn human_gate_dequeued(&mut self, cmd_id: &str, now: Mono, effects: &mut Vec<Effect>) {
        if let Some(wait) = self.human_gate.waits.remove(cmd_id) {
            effects.push(self.human_arbitration_meta(cmd_id, &wait, "opened", now));
        }
    }

    /// 本事件內的佇列沖刷屬 recover 成功（R9 `recovered`）。
    pub(super) fn human_gate_mark_recovered_flush(&mut self) {
        if !self.human_gate.waits.is_empty() {
            self.human_gate.flush_outcome = Some("recovered");
        }
    }

    /// R3：所有在途 human 行歸零，半行同時結束（issue 264 H3(e)；等待中的命令於本事件結尾重新判定）。
    pub(super) fn clear_human_lines(&mut self) {
        self.deps.rx.clear_human_lines();
    }

    /// 每個事件處理後：結算已離開佇列的等待、處理到期、開閘後出列，並維護到期計時器。
    pub(super) fn human_gate_after_event(&mut self, now: Mono) -> Vec<Effect> {
        if self.human_gate.waits.is_empty() && !self.human_gate.deferred {
            self.human_gate.flush_outcome = None;
            self.set_human_gate_timer(None);
            // issue 415（G4）：沒有等待命令時，已到期的結案觀察在事件結尾補判（沒有觀察時只讀一個旗標）。
            self.deps.rx.settle_due_human_quiet(now);
            return Vec::new();
        }
        let mut effects = Vec::new();
        self.reconcile_human_gate_waits(now, &mut effects);
        self.human_gate.flush_outcome = None;

        let snapshot = self.deps.rx.human_line_snapshot(now);
        let closed = !self.is_passthrough() && Self::gate_closed(&snapshot);
        if closed {
            // issue 264 H3(d)：判定期間不判到期，原期限落在這段期間的命令延到判定後再處理；issue 415（G6）：結案觀察
            // 期間同樣不判到期，延到結案或重新分類之後。
            if snapshot.settle_due.is_none() && !snapshot.observing {
                self.expire_human_gate_waits(&snapshot, now, &mut effects);
            }
        } else if self.human_gate.deferred
            && self.handoff_freeze_state() == crate::admission::HandoffFreezeState::Open
        {
            self.human_gate.deferred = false;
            effects.extend(self.start_next(now));
            self.reconcile_human_gate_waits(now, &mut effects);
        }
        // R9：到期計時只在閘門關閉且有命令等待時存在；每次重算以最早的期限取代舊的計時。半行的 200 ms 判定期間
        // 排在判定時刻（issue 264 H3(d)）；結案觀察期間排在觀察的到期時刻（issue 415 G7）。觀察已到期、只因尚未發布的
        // RX 而延後時不排：那批 RX 發布後的事件會重新判定。
        let desired = if closed && self.human_gate.waits.is_empty() {
            None
        } else if let Some(due) = snapshot.settle_due.filter(|_| closed) {
            Some(due)
        } else if closed && snapshot.observing {
            None
        } else if closed {
            self.next_human_gate_deadline(&snapshot)
                .filter(|at| *at > now)
        } else {
            None
        };
        self.set_human_gate_timer(desired);
        effects
    }

    /// 更新應排定的到期時刻；與目前不同時標記待 actor 取用。
    fn set_human_gate_timer(&mut self, at: Option<Mono>) {
        if self.human_gate.timer_at != at {
            self.human_gate.timer_at = at;
            self.human_gate.timer_dirty = true;
        }
    }

    /// 驅動端（actor；測試替身 CoreHarness 比照）於每次 `on_event` 後取用（審查 F03）：`Some(at)` 表示須以 `at`
    /// 取代計時器清單中既有的 `HumanGateExpiry`（`Some(None)`＝撤銷）；`None` 表示自上次取用後沒有改變。
    pub fn take_human_gate_timer_update(&mut self) -> Option<Option<Mono>> {
        std::mem::take(&mut self.human_gate.timer_dirty).then_some(self.human_gate.timer_at)
    }

    /// 已不在佇列的等待命令：依登錄表終態寫出 R9 outcome。
    fn reconcile_human_gate_waits(&mut self, now: Mono, effects: &mut Vec<Effect>) {
        let ended: Vec<String> = self
            .human_gate
            .waits
            .keys()
            .filter(|cmd_id| !self.queue.contains(cmd_id))
            .cloned()
            .collect();
        for cmd_id in ended {
            let Some(wait) = self.human_gate.waits.remove(&cmd_id) else {
                continue;
            };
            let record = self.deps.registry.get_meta(&cmd_id);
            let status = record
                .as_ref()
                .and_then(|record| record.get("status").and_then(PyValue::as_str).map(str::to_string));
            let error_code = record.as_ref().and_then(|record| {
                record
                    .get("error_code")
                    .and_then(PyValue::as_str)
                    .map(str::to_string)
            });
            let outcome = match (status.as_deref(), error_code.as_deref()) {
                (Some("canceled"), _) => "canceled",
                (_, Some("FLUSHED_BY_SHUTDOWN")) => "shutdown",
                (Some("accepted" | "running"), _) => "opened",
                _ => self.human_gate.flush_outcome.unwrap_or("epoch_changed"),
            };
            effects.push(self.human_arbitration_meta(&cmd_id, &wait, outcome, now));
        }
    }

    fn human_gate_deadline(wait: &HumanGateWait, snapshot: &crate::uart_bridge::HumanLineSnapshot) -> Mono {
        let last_tx = snapshot
            .last_human_tx_mono
            .unwrap_or(wait.first_blocked);
        let deadline = last_tx
            .saturating_add(HUMAN_GATE_IDLE_WAIT_NS)
            .min(wait.first_blocked.saturating_add(HUMAN_GATE_TOTAL_CAP_NS));
        // issue 264 H3(d)：原期限落在 200 ms 判定期間者，延到判定時刻（判定後半行仍在途則立即到期）。
        match snapshot.settled_at {
            Some(settled) if settled >= wait.first_blocked => deadline.max(settled),
            _ => deadline,
        }
    }

    fn next_human_gate_deadline(&self, snapshot: &crate::uart_bridge::HumanLineSnapshot) -> Option<Mono> {
        self.human_gate
            .waits
            .values()
            .map(|wait| Self::human_gate_deadline(wait, snapshot))
            .min()
    }

    /// R6：到期且 human 行仍在途的等待命令 → `SESSION_BUSY`＋`detail`（零 TX、不寫完成 META）。
    fn expire_human_gate_waits(
        &mut self,
        snapshot: &crate::uart_bridge::HumanLineSnapshot,
        now: Mono,
        effects: &mut Vec<Effect>,
    ) {
        let expired: Vec<String> = self
            .human_gate
            .waits
            .iter()
            .filter(|(_, wait)| now >= Self::human_gate_deadline(wait, snapshot))
            .map(|(cmd_id, _)| cmd_id.clone())
            .collect();
        for cmd_id in expired {
            let Some(wait) = self.human_gate.waits.remove(&cmd_id) else {
                continue;
            };
            // R6（審查 F04）：結束時刻是該命令的到期時刻，不是事件實際處理的當下（計時器或 Tick 可能晚到）。
            let deadline = Self::human_gate_deadline(&wait, snapshot).min(now);
            self.queue.remove(&cmd_id);
            let wall = self.deps.wal.wall_iso_at_mono(deadline);
            if self
                .deps
                .registry
                .expire_human_gate(&cmd_id, human_line_busy_detail(), &wall)
            {
                effects.push(self.human_arbitration_meta(&cmd_id, &wait, "expired", deadline));
            } else {
                // 登錄表已由其他路徑結束（例如取消）：照其終態記錄。
                self.human_gate.waits.insert(cmd_id, wait);
                self.reconcile_human_gate_waits(now, effects);
            }
        }
    }

    /// `TimerEvent::HumanGateExpiry`：actor 已把這筆計時從清單移除；實際判定在事件結尾的
    /// [`Self::human_gate_after_event`]（仍有等待時依新的期限重新排定）。
    pub(super) fn human_gate_timer(&mut self, at: Mono) -> Vec<Effect> {
        if self.human_gate.timer_at == Some(at) {
            self.human_gate.timer_at = None;
        }
        Vec::new()
    }

    fn human_arbitration_meta(
        &self,
        cmd_id: &str,
        wait: &HumanGateWait,
        outcome: &str,
        now: Mono,
    ) -> Effect {
        let started = wait.first_blocked;
        let ended = now.max(started);
        Effect::WalMeta {
            cmd_id: Some(cmd_id.to_string()),
            meta: pydict! {
                "event" => HUMAN_ARBITRATION_EVENT,
                "cmd_id" => cmd_id,
                "outcome" => outcome,
                "wait_started_mono_ns" => py_int(started as i128),
                "wait_ended_mono_ns" => py_int(ended as i128),
                "human_client_id" => option_string(wait.human_client_id.as_deref()),
            },
        }
    }

    /// R7：human 行在途時 self-test 的被動忙碌回覆（BC-13 形狀：`recommended_action=wait`、零 probe TX）。
    pub(super) fn human_line_busy_self_test(&self, now: Mono) -> PyDict {
        let mut out = self.busy_self_test(now);
        out.insert("ok", PyValue::Bool(false));
        out.insert("classification", PyValue::from("SESSION_BUSY"));
        out.insert("error_code", PyValue::from("SESSION_BUSY"));
        out.insert("recommended_action", PyValue::from("wait"));
        out.insert("detail", PyValue::Dict(human_line_busy_detail()));
        out
    }

    /// R7：interactive_open／file.push／file.pull 的 `SESSION_BUSY` 回覆。
    pub(super) fn human_line_busy_reply(&self) -> PyDict {
        let mut out = self.selector_error("SESSION_BUSY");
        out.insert("detail", PyValue::Dict(human_line_busy_detail()));
        out
    }
}
