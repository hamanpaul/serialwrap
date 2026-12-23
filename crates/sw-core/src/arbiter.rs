//! 命令仲裁：`CommandRegistry`（admission、記錄、history）與 `SessionQueue`（優先序＋FIFO 出列）。

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use indexmap::IndexMap;
use sw_proto::constants::{CMD_HISTORY_MAX, CMD_PENDING_MAX, CMD_REJECT_BYTES, CMD_WARN_BYTES};
use sw_proto::pydict;
use sw_proto::pyjson::{PyDict, PyInt, PyValue};
use sw_proto::pyre::valid_completion_regex;

use crate::admission::{AdmissionGate, Ticket};
use crate::tx_writer::SecretTx;

/// issue 364（BC-27）S2：human 行卡住時提交之命令的終態（Rust 0.5.2 起；不執行、不排隊、零 TX）。
pub const PENDING_HUMAN_STATUS: &str = "pending_human";

/// 命令提交請求（對應 Python `CommandArbiter.submit` 的參數）。
#[derive(Clone, Debug)]
pub struct SubmitReq {
    pub session_id: String,
    pub command: String,
    pub source: String,
    pub mode: String,
    pub timeout_s: f64,
    pub priority: i128,
    pub expected_duration_s: Option<f64>,
    pub completion_regex: Option<String>,
    pub expect_reboot: bool,
    pub trusted_human: bool,
    /// line-buffer human password 的 TX WAL 遮罩指示。
    pub secret_tx: Option<SecretTx>,
    /// P6 增補 #6（07 D-10，DF-02）：只有 line editor 產生的 `HumanConsole` 會被視為 human；06 既有建構點一律 `Rpc`。
    pub origin: SubmitOrigin,
}

/// 命令來源（07 D-10）：`Rpc` 即使 `source` 以 `human:` 開頭也一律以 agent 對待（OD-14 #5）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SubmitOrigin {
    Rpc,
    HumanConsole { client_id: String },
}

impl SubmitReq {
    /// 綜合明示信任旗標與 console 入口的可信來源標記。
    pub fn is_trusted_human(&self) -> bool {
        self.trusted_human || matches!(&self.origin, SubmitOrigin::HumanConsole { .. })
    }

    pub fn execution_mode(&self) -> &str {
        let secret_at_execution = self
            .secret_tx
            .as_ref()
            .and_then(|secret| secret.window_snapshot)
            .is_some_and(|snapshot| snapshot.generation().is_some());
        if secret_at_execution {
            return "line";
        }
        match self.mode.as_str() {
            "fg" => "line",
            "bg" => "background",
            other => other,
        }
    }
}

/// 已進入佇列的命令；排序鍵為 `(priority, counter)`，數值小者先出列。
#[derive(Clone, Debug)]
pub struct QueuedCommand {
    pub sort_key: (i128, u64),
    pub cmd_id: String,
    pub req: SubmitReq,
}

/// admission 成功的結果：RPC 回應字典與待入列項目。
pub struct Admitted {
    pub response: PyDict,
    pub queued: QueuedCommand,
}

/// worker 取件時的決策：仍可執行或已被取消／終結而跳過。
pub enum RunDecision {
    Run,
    Skip,
}

/// 在途命令的中止分類（BC-03 三態映射）。
#[derive(Clone, Debug, PartialEq)]
pub enum AbortClass {
    InFlight,
    NotSubmitted,
    Unknown,
}

/// 命令完成結果。
pub enum CmdOutcome {
    Result(PyDict),
    SendFailed,
    Aborted(AbortClass),
}

#[derive(Default)]
struct RegistryInner {
    records: IndexMap<String, PyDict>,
    counter: u64,
    in_flight: HashMap<String, String>,
    /// 已寫出 `command_aborted_in_flight` META 的 cmd_id（FIFO，≤ `CMD_HISTORY_MAX`）。
    abort_meta: indexmap::IndexSet<String>,
    /// P8 Task 14：受理之 RPC 命令的 `command.submit` ticket（cmd_id → ticket；Python arbiter `_admission_tickets`）。
    /// 每次 RPC 受理前先回收已終結者，故筆數 ≤ 在途命令數＋1。
    admission_tickets: HashMap<String, Ticket>,
}

/// 命令登錄表：保留 admission 順序，並追蹤每個 session 的在途命令。
pub struct CommandRegistry {
    inner: Mutex<RegistryInner>,
    /// P8 Task 14：共同 admission 邊界（`Service` 建構時掛上；未掛上則不經 gate）。
    admission: OnceLock<Arc<AdmissionGate>>,
}

/// 驗證原始 `expect_reboot` RPC 值，並拒絕 interactive lease 模式。
///
/// 缺省、null 與 bool 合法；其他型別不做 truthy 轉換。`fg`／`bg` 先正規化，
/// 但呼叫端仍保留原始 mode 供命令紀錄使用。
pub fn expect_reboot_rejection(value: Option<&PyValue>, mode: &str) -> Option<PyDict> {
    if !matches!(value, None | Some(PyValue::Null | PyValue::Bool(_))) {
        return Some(pydict! {
            "ok" => false,
            "error_code" => "INVALID_EXPECT_REBOOT",
        });
    }

    let normalized_mode = match mode {
        "fg" => "line",
        "bg" => "background",
        other => other,
    };
    if matches!(value, Some(PyValue::Bool(true))) && normalized_mode == "interactive" {
        return Some(pydict! {
            "ok" => false,
            "error_code" => "EXPECT_REBOOT_MODE_UNSUPPORTED",
            "hint" => "--expect-reboot 只適用 line／background 模式；interactive 是 lease 按鍵通道，不走 reboot 路徑。",
        });
    }

    None
}

impl CommandRegistry {
    /// 建立空登錄表。
    pub fn new() -> Arc<CommandRegistry> {
        Arc::new(CommandRegistry {
            inner: Mutex::new(RegistryInner::default()),
            admission: OnceLock::new(),
        })
    }

    /// BC-03：`command_aborted_in_flight` META 每個 cmd_id 只寫一次（Python 只由 worker 的 `_map_aborted_result` 寫）。
    /// op runner 與 drain 回條（`apply_aborted_receipt`）先後不定，寫入前須先取得此權；回 false 表示已由另一方寫出。
    pub fn claim_abort_meta(&self, cmd_id: &str) -> bool {
        let mut inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
        if !inner.abort_meta.insert(cmd_id.to_string()) {
            return false;
        }
        while inner.abort_meta.len() > crate::resources::CMD_HISTORY_MAX {
            inner.abort_meta.shift_remove_index(0);
        }
        true
    }

    /// 依 Python 基線的檢查順序執行 admission，建立命令紀錄與佇列項目（不套 console 單行上限）。
    pub fn admit(
        &self,
        req: SubmitReq,
        queue_registered: bool,
        cmd_id: String,
        now_iso: &str,
    ) -> Result<Admitted, PyDict> {
        self.admit_with_line_limit(req, None, queue_registered, cmd_id, now_iso)
    }

    /// 同 [`CommandRegistry::admit`]，另依 session profile 的 `max_console_line_chars`（console 單行上限）檢查命令長度。
    /// 依 OD-111，這是 Rust-only 行為：RPC `command.submit` 會帶入 profile 的值；human console 的整行輸入不套用。
    /// `None`＝profile 未設，不檢查。
    pub fn admit_with_line_limit(
        &self,
        req: SubmitReq,
        max_console_line_chars: Option<&PyInt>,
        queue_registered: bool,
        cmd_id: String,
        now_iso: &str,
    ) -> Result<Admitted, PyDict> {
        let completion_value = req
            .completion_regex
            .as_ref()
            .map(|pattern| PyValue::from(pattern.clone()));
        if !valid_completion_regex(completion_value.as_ref()) {
            return Err(pydict! {
                "ok" => false,
                "error_code" => "INVALID_COMPLETION_REGEX",
            });
        }

        let expect_reboot_value = PyValue::Bool(req.expect_reboot);
        if let Some(rejection) = expect_reboot_rejection(Some(&expect_reboot_value), &req.mode) {
            return Err(rejection);
        }

        let cmd_len = req.command.len();
        if cmd_len > CMD_REJECT_BYTES as usize {
            return Err(pydict! {
                "ok" => false,
                "error_code" => "CMD_TOO_LONG",
                "cmd_length" => PyValue::from(cmd_len as i64),
                "limit" => PyValue::from(CMD_REJECT_BYTES),
                "hint" => "Command exceeds 16 KB hard limit. Use file-based injection or split into smaller commands.",
            });
        }

        // Python `arbiter.py`：profile 量測過的 console 單行上限，超過的命令送出後會被 target 截斷、等不到 prompt，
        // 逾時又會送救援鍵，改在提交時拒絕（零 TX、不入列）。位置在 16 KB 檢查之後、換行檢查之前（rpc_schema 的錯誤
        // 順序）；沿用 CMD_TOO_LONG（Stage 1B 凍結錯誤碼集合），`limit` 帶 profile 的值。計法與 file transfer 的單行預算
        // 相同：完整命令的 UTF-8 bytes，不含結尾換行。
        if let Some(limit) = max_console_line_chars {
            let exceeded = match limit {
                PyInt::Small(n) => (cmd_len as i128) > *n,
                // 超出 i128 的正整數（config 已拒絕非正數）：命令長度不可能超過。
                PyInt::Big(_) => false,
            };
            if exceeded {
                return Err(pydict! {
                    "ok" => false,
                    "error_code" => "CMD_TOO_LONG",
                    "cmd_length" => PyValue::from(cmd_len as i64),
                    "limit" => PyValue::Int(limit.clone()),
                    "hint" => "Command exceeds this console's line limit (profile max_console_line_chars) and would be truncated by the target. Shorten it, or push a script with file push and run that instead.",
                });
            }
        }

        let warning = (cmd_len > CMD_WARN_BYTES as usize).then(|| {
            pydict! {
                "code" => "CMD_LENGTH_WARNING",
                "cmd_length" => PyValue::from(cmd_len as i64),
                "soft_limit" => PyValue::from(CMD_WARN_BYTES),
                "hint" => "Command exceeds 4 KB soft limit. Long commands may cause UART buffer overflow or prompt timeout.",
            }
        });

        if req.command.contains('\n') {
            return Err(pydict! {
                "ok" => false,
                "error_code" => "CMD_CONTAINS_NEWLINE",
                "hint" => "Command must not contain embedded newline characters. Split into multiple independent submissions.",
            });
        }

        // P8 Task 14（審查 P8X-ee2b64c-1）：Python `arbiter.py:230-233`——命令驗證之後、入列檢查之前取 ticket；
        // human console 行為 `admission_exempt=True`。COM 取 session_id 尾段（Python `session_id.rsplit(":", 1)[-1]`）。
        let ticket = match self.admission.get() {
            Some(gate) if !matches!(req.origin, SubmitOrigin::HumanConsole { .. }) => {
                self.reconcile_admission();
                let com = req.session_id.rsplit(':').next().unwrap_or_default();
                match gate.admit("command.submit", Some(com)) {
                    Some(ticket) => Some(ticket),
                    None => {
                        return Err(pydict! {
                            "ok" => false,
                            "error_code" => "FLUSHED_BY_SHUTDOWN",
                            "reason" => "handoff_frozen",
                        });
                    }
                }
            }
            _ => None,
        };
        // 入列失敗即歸還 ticket（Python `self._admission.done(ticket)`）；gate 為葉鎖，可於登錄表鎖內呼叫。
        let release = |ticket: Option<Ticket>| {
            if let (Some(ticket), Some(gate)) = (ticket, self.admission.get()) {
                gate.done(ticket);
            }
        };

        let mut inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
        if !queue_registered {
            release(ticket);
            return Err(pydict! {
                "ok" => false,
                "error_code" => "SESSION_NOT_READY",
                "session_id" => req.session_id.clone(),
            });
        }

        let pending = pending_locked(&inner, &req.session_id);
        if pending >= CMD_PENDING_MAX {
            release(ticket);
            return Err(pydict! {
                "ok" => false,
                "error_code" => "SESSION_QUEUE_FULL",
                "session_id" => req.session_id.clone(),
                "pending" => PyValue::from(pending as i64),
                "limit" => PyValue::from(CMD_PENDING_MAX as i64),
                "hint" => "Per-session pending command queue is full (backpressure). Wait for in-flight commands to drain before submitting more.",
            });
        }

        inner.counter += 1;
        let counter = inner.counter;
        let mode = req.mode.as_str();
        let execution_mode = match mode {
            "fg" => "line",
            "bg" => "background",
            other => other,
        };
        let expected_duration = req
            .expected_duration_s
            .map(PyValue::from)
            .unwrap_or(PyValue::Null);
        let completion_regex = req
            .completion_regex
            .as_ref()
            .map(|pattern| PyValue::from(pattern.clone()))
            .unwrap_or(PyValue::Null);

        let mut record = PyDict::new();
        record.insert("cmd_id", PyValue::from(cmd_id.clone()));
        record.insert("session_id", PyValue::from(req.session_id.clone()));
        record.insert("command", PyValue::from(req.command.clone()));
        record.insert("source", PyValue::from(req.source.clone()));
        record.insert("mode", PyValue::from(req.mode.clone()));
        record.insert("execution_mode", PyValue::from(execution_mode));
        record.insert("timeout_s", PyValue::from(req.timeout_s));
        record.insert("expected_duration_s", expected_duration);
        record.insert("completion_regex", completion_regex);
        record.insert("expect_reboot", PyValue::from(req.expect_reboot));
        record.insert("priority", PyValue::from(PyInt::Small(req.priority)));
        record.insert("status", PyValue::from("accepted"));
        record.insert("created_at", PyValue::from(now_iso));
        record.insert("accepted_at", PyValue::from(now_iso));
        record.insert("started_at", PyValue::Null);
        record.insert("done_at", PyValue::Null);
        record.insert("error_code", PyValue::Null);
        record.insert("stdout", PyValue::from(""));
        record.insert("partial", PyValue::from(false));
        record.insert("background_capture_id", PyValue::Null);
        record.insert("interactive_session_id", PyValue::Null);
        record.insert("recovery_action", PyValue::Null);
        inner.records.insert(cmd_id.clone(), record);
        if let Some(ticket) = ticket {
            if let Some(old) = inner.admission_tickets.insert(cmd_id.clone(), ticket) {
                release(Some(old));
            }
        }
        evict_history_locked(&mut inner);
        drop(inner);

        let mut response = pydict! {
            "ok" => true,
            "cmd_id" => cmd_id.clone(),
            "status" => "accepted",
            "session_id" => req.session_id.clone(),
        };
        if req.expect_reboot {
            response.insert("expect_reboot", PyValue::from(true));
        }
        if let Some(warning) = warning {
            response.insert("warning", PyValue::Dict(warning));
        }

        Ok(Admitted {
            response,
            queued: QueuedCommand {
                sort_key: (req.priority, counter),
                cmd_id,
                req,
            },
        })
    }

    /// worker 取件：只有仍為 accepted 且尚未終結的命令可轉為 running。
    pub fn mark_running(&self, cmd_id: &str, now_iso: &str) -> RunDecision {
        let mut inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
        let session_id = {
            let Some(record) = inner.records.get_mut(cmd_id) else {
                return RunDecision::Skip;
            };
            if record.get("status").and_then(PyValue::as_str) != Some("accepted")
                || record.get_truthy("done_at")
            {
                return RunDecision::Skip;
            }
            let Some(session_id) = record
                .get("session_id")
                .and_then(PyValue::as_str)
                .map(str::to_owned)
            else {
                return RunDecision::Skip;
            };
            record.insert("status", PyValue::from("running"));
            record.insert("started_at", PyValue::from(now_iso));
            session_id
        };
        // 與 running 轉移共用鎖，避免 cancel/history 觀察到尚未登記的在途命令；保留該 session 既有指標。
        inner
            .in_flight
            .entry(session_id)
            .or_insert_with(|| cmd_id.to_string());
        RunDecision::Run
    }

    /// 設定或清除某 session 的在途命令指標。
    pub fn set_in_flight(&self, session_id: &str, cmd_id: Option<&str>) {
        let mut inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
        if let Some(cmd_id) = cmd_id {
            inner
                .in_flight
                .insert(session_id.to_string(), cmd_id.to_string());
        } else {
            inner.in_flight.remove(session_id);
        }
    }

    /// 命令終結；取消中的 worker 收尾只清除在途指標，不覆寫 canceled 紀錄。
    pub fn complete(&self, cmd_id: &str, outcome: CmdOutcome, now_iso: &str) {
        let mut inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
        if let Some(record) = inner.records.get_mut(cmd_id) {
            if record.get("status").and_then(PyValue::as_str) != Some("canceled") {
                match outcome {
                    CmdOutcome::Result(result) => {
                        for key in [
                            "stdout",
                            "partial",
                            "background_capture_id",
                            "interactive_session_id",
                            "recovery_action",
                            "execution_mode",
                        ] {
                            if let Some(value) = result.get(key) {
                                record.insert(key, value.clone());
                            }
                        }

                        let failed = result.get("ok").is_some() && !result.get_truthy("ok");
                        if failed {
                            let error_code = result
                                .get("error_code")
                                .filter(|_| result.get_truthy("error_code"))
                                .cloned()
                                .unwrap_or_else(|| PyValue::from("COMMAND_FAILED"));
                            record.insert("status", PyValue::from("error"));
                            record.insert("error_code", error_code);
                        } else if result.get("status").and_then(PyValue::as_str)
                            == Some("interactive")
                        {
                            record.insert("status", PyValue::from("interactive"));
                        } else {
                            record.insert("status", PyValue::from("done"));
                        }
                    }
                    CmdOutcome::SendFailed => {
                        record.insert("status", PyValue::from("error"));
                        record.insert("error_code", PyValue::from("SEND_FAILED"));
                    }
                    CmdOutcome::Aborted(class) => {
                        let error_code = match class {
                            AbortClass::InFlight => "COMMAND_ABORTED_IN_FLIGHT",
                            AbortClass::NotSubmitted => "FLUSHED_BY_RECOVERY",
                            AbortClass::Unknown => "SEND_FAILED",
                        };
                        record.insert("status", PyValue::from("error"));
                        record.insert("error_code", PyValue::from(error_code));
                    }
                }
                record.insert("done_at", PyValue::from(now_iso));
            }
        }

        inner
            .in_flight
            .retain(|_, active_cmd_id| active_cmd_id != cmd_id);
        evict_history_locked(&mut inner);
    }

    /// 取消命令；取消只更新紀錄，不中止正在執行的 worker。
    pub fn cancel(&self, cmd_id: &str, now_iso: &str) -> PyDict {
        let mut inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
        let Some(record) = inner.records.get_mut(cmd_id) else {
            return pydict! {
                "ok" => false,
                "error_code" => "CMD_NOT_FOUND",
                "cmd_id" => cmd_id,
            };
        };

        let status = record.get("status").and_then(PyValue::as_str);
        // issue 364（BC-27）S2：`pending_human` 是終態，與 done／error 同樣不可取消、不改寫紀錄。
        if matches!(status, Some("done" | "error" | PENDING_HUMAN_STATUS)) {
            return pydict! {
                "ok" => false,
                "error_code" => "CMD_NOT_CANCELABLE",
                "cmd_id" => cmd_id,
            };
        }

        record.insert("status", PyValue::from("canceled"));
        record.insert("done_at", PyValue::from(now_iso));
        evict_history_locked(&mut inner);
        pydict! {
            "ok" => true,
            "cmd_id" => cmd_id,
            "status" => "canceled",
        }
    }

    /// 將該 session 尚未啟動的 accepted 命令終結，不在 flush 時淘汰 history。
    pub fn flush_session(&self, session_id: &str, code: &str, now_iso: &str) -> Vec<String> {
        let mut inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
        let mut flushed = Vec::new();
        for (cmd_id, record) in inner.records.iter_mut() {
            let belongs_to_session =
                record.get("session_id").and_then(PyValue::as_str) == Some(session_id);
            let has_done_at = record
                .get("done_at")
                .is_some_and(|value| !matches!(value, PyValue::Null));
            if belongs_to_session
                && !has_done_at
                && record.get("status").and_then(PyValue::as_str) == Some("accepted")
            {
                record.insert("status", PyValue::from("error"));
                record.insert("error_code", PyValue::from(code));
                record.insert("done_at", PyValue::from(now_iso));
                flushed.push(cmd_id.clone());
            }
        }
        flushed
    }

    /// issue 364（BC-27）R6：human 行在途的等待到期。仍為 accepted（未開始、未結束）的命令改為
    /// `error`／`SESSION_BUSY` 並附 `detail`；`started_at` 維持 null。回傳是否實際改寫。
    pub fn expire_human_gate(&self, cmd_id: &str, detail: PyDict, now_iso: &str) -> bool {
        let mut inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
        let Some(record) = inner.records.get_mut(cmd_id) else {
            return false;
        };
        let has_done_at = record
            .get("done_at")
            .is_some_and(|value| !matches!(value, PyValue::Null));
        if has_done_at || record.get("status").and_then(PyValue::as_str) != Some("accepted") {
            return false;
        }
        record.insert("status", PyValue::from("error"));
        record.insert("error_code", PyValue::from("SESSION_BUSY"));
        record.insert("detail", PyValue::Dict(detail));
        record.insert("done_at", PyValue::from(now_iso));
        inner
            .in_flight
            .retain(|_, active_cmd_id| active_cmd_id != cmd_id);
        evict_history_locked(&mut inner);
        true
    }

    /// issue 364（BC-27）S2：human 行卡住時提交的命令直接結束為 `pending_human`（不入列、不執行、零 TX）。
    /// 只改寫仍為 accepted 且尚未結束的紀錄：`status=pending_human`、`detail`、`done_at`＝提交當下；`started_at`、
    /// `error_code` 維持 null，`stdout`／`partial` 維持 admission 的初值。admission ticket 與 `expire_human_gate`
    /// 相同，於下一次受理前依 `done_at` 歸還。回傳是否實際改寫。
    pub fn finish_pending_human(&self, cmd_id: &str, detail: PyDict, now_iso: &str) -> bool {
        let mut inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
        let Some(record) = inner.records.get_mut(cmd_id) else {
            return false;
        };
        let has_done_at = record
            .get("done_at")
            .is_some_and(|value| !matches!(value, PyValue::Null));
        if has_done_at || record.get("status").and_then(PyValue::as_str) != Some("accepted") {
            return false;
        }
        record.insert("status", PyValue::from(PENDING_HUMAN_STATUS));
        record.insert("detail", PyValue::Dict(detail));
        record.insert("done_at", PyValue::from(now_iso));
        inner
            .in_flight
            .retain(|_, active_cmd_id| active_cmd_id != cmd_id);
        evict_history_locked(&mut inner);
        true
    }

    /// issue 355（BC-28，O10）：孤兒整行的命令在開始之前被丟棄（仍在佇列，或已出列但停放在回放 hold 之後、零 TX）。
    /// 尚未結束的紀錄改為 `error`／`error_code`，`started_at` 維持（或回到）null；已由沖刷或取消結束的紀錄不改寫。
    /// 一併移除指向它的在途指標（停放者）。
    pub fn finish_unstarted(&self, cmd_id: &str, error_code: &str, now_iso: &str) {
        let mut inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
        if let Some(record) = inner.records.get_mut(cmd_id) {
            let has_done_at = record
                .get("done_at")
                .is_some_and(|value| !matches!(value, PyValue::Null));
            if !has_done_at {
                record.insert("status", PyValue::from("error"));
                record.insert("error_code", PyValue::from(error_code));
                record.insert("started_at", PyValue::Null);
                record.insert("done_at", PyValue::from(now_iso));
            }
        }
        inner
            .in_flight
            .retain(|_, active_cmd_id| active_cmd_id != cmd_id);
        evict_history_locked(&mut inner);
    }

    /// issue 364（BC-27）R5：停放在回放 hold 之後、尚未有任何 TX 的命令重新受閘門管理時，撤回 `mark_running`：
    /// status 回到 `accepted`、`started_at` 回到 null，並移除指向它的在途指標。只改寫仍為 running 且尚未結束的
    /// 紀錄；回傳是否實際改寫。
    pub fn revert_running_to_accepted(&self, cmd_id: &str) -> bool {
        let mut inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
        let Some(record) = inner.records.get_mut(cmd_id) else {
            return false;
        };
        let has_done_at = record
            .get("done_at")
            .is_some_and(|value| !matches!(value, PyValue::Null));
        if has_done_at || record.get("status").and_then(PyValue::as_str) != Some("running") {
            return false;
        }
        record.insert("status", PyValue::from("accepted"));
        record.insert("started_at", PyValue::Null);
        inner
            .in_flight
            .retain(|_, active_cmd_id| active_cmd_id != cmd_id);
        true
    }

    /// 只供測試（test-fakes）：改寫命令紀錄的 `session_id`（模擬 rematerialize 後的舊 session_id；審查 F76）。
    #[cfg(feature = "test-fakes")]
    pub fn set_session_id_for_test(&self, cmd_id: &str, session_id: &str) {
        if let Some(record) = self
            .inner
            .lock()
            .expect("命令登錄表鎖 poisoned")
            .records
            .get_mut(cmd_id)
        {
            record.insert("session_id", PyValue::from(session_id));
        }
    }

    /// BC-22 h4c9：命令紀錄是否已到終態（`done`／`error`／`canceled`／`pending_human`）。執行中的命令其等待者仍在進行，
    /// 紀錄只會被 actor 在等待者結案後完成；等待者還在時紀錄已是終態，代表命令已被中止
    /// （`command.cancel` 先改紀錄、detach／release／stop 的中止結案），其判定須視為過期。
    /// 紀錄已被淘汰或不存在回 `false`。只取登錄表鎖（葉節點鎖，內部不碰 RX／gate／fence）。
    pub fn is_terminal(&self, cmd_id: &str) -> bool {
        self.inner
            .lock()
            .expect("命令登錄表鎖 poisoned")
            .records
            .get(cmd_id)
            .and_then(|record| record.get("status").and_then(PyValue::as_str))
            .is_some_and(|status| {
                matches!(status, "done" | "error" | "canceled" | PENDING_HUMAN_STATUS)
            })
    }

    /// 取得命令紀錄副本。
    pub fn get(&self, cmd_id: &str) -> Option<PyDict> {
        self.inner
            .lock()
            .expect("命令登錄表鎖 poisoned")
            .records
            .get(cmd_id)
            .cloned()
    }

    /// 測試用：依建立順序的全部命令紀錄（P6 harness 查 human console 命令）。
    #[cfg(feature = "test-fakes")]
    pub fn records_for_test(&self) -> Vec<PyDict> {
        self.inner
            .lock()
            .expect("命令登錄表鎖 poisoned")
            .records
            .values()
            .cloned()
            .collect()
    }

    /// 全部命令的 `(cmd_id, error_code)`（依 admission 順序；無 error_code 為 `None`）。
    /// daemon 停機診斷用（P5-T19：停機前後比對 `FLUSHED_BY_SHUTDOWN` 的命令）。
    pub fn error_codes(&self) -> Vec<(String, Option<String>)> {
        self.inner
            .lock()
            .expect("命令登錄表鎖 poisoned")
            .records
            .iter()
            .map(|(cmd_id, record)| {
                (
                    cmd_id.clone(),
                    record
                        .get("error_code")
                        .and_then(PyValue::as_str)
                        .map(str::to_string),
                )
            })
            .collect()
    }

    /// 目前紀錄總數，包含在途命令。
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .expect("命令登錄表鎖 poisoned")
            .records
            .len()
    }

    /// P8 Task 14（審查 P8X-ee2b64c-1）：掛上共同 admission 邊界（只可一次；回 `false` 表示已掛上）。掛上後 RPC 來源的
    /// `admit` 於命令驗證之後、入列之前取得 `command.submit` ticket（Python `CommandArbiter.submit`）。
    pub fn set_admission(&self, gate: Arc<AdmissionGate>) -> bool {
        self.admission.set(gate).is_ok()
    }

    /// P8 Task 14：登錄表的 admission gate；尚未掛上則建立並掛上（`Service` 建構時取用，使 RPC 分派與命令受理共用）。
    pub fn admission_gate(&self) -> Arc<AdmissionGate> {
        self.admission.get_or_init(|| Arc::new(AdmissionGate::new())).clone()
    }

    /// P8 Task 14：歸還已到終態之命令的 `command.submit` ticket（Python `_finish_admission_locked`；紀錄已淘汰視為終結）。
    /// 每次 RPC 受理前與交接判定前呼叫。
    pub fn reconcile_admission(&self) {
        let Some(gate) = self.admission.get() else {
            return;
        };
        let finished: Vec<Ticket> = {
            let mut inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
            let done: Vec<String> = inner
                .admission_tickets
                .keys()
                .filter(|cmd_id| !outstanding_locked(&inner, cmd_id))
                .cloned()
                .collect();
            done.into_iter().filter_map(|cmd_id| inner.admission_tickets.remove(&cmd_id)).collect()
        };
        for ticket in finished {
            gate.done(ticket);
        }
    }

    /// P8 Task 14：命令是否仍未到終態（未結束，或已取消但 worker 尚在執行）。紀錄已淘汰視為已終結。
    /// admission ticket 持有到此為 false（Python `CommandArbiter._finish_admission_locked` 的時點）。
    pub fn is_outstanding(&self, cmd_id: &str) -> bool {
        let inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
        outstanding_locked(&inner, cmd_id)
    }

    /// 該 session 的 pending 數，包含已取消但 worker 尚未收尾的命令。
    pub fn pending(&self, session_id: &str) -> usize {
        let inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
        pending_locked(&inner, session_id)
    }
}

/// 命令是否仍未到終態（未結束，或已取消但 worker 尚在執行）；紀錄已淘汰視為已終結。
fn outstanding_locked(inner: &RegistryInner, cmd_id: &str) -> bool {
    match inner.records.get(cmd_id) {
        None => false,
        Some(record) => !record.get_truthy("done_at") || inner.in_flight.values().any(|active| active == cmd_id),
    }
}

fn pending_locked(inner: &RegistryInner, session_id: &str) -> usize {
    let mut pending = inner
        .records
        .values()
        .filter(|record| {
            record.get("session_id").and_then(PyValue::as_str) == Some(session_id)
                && !record.get_truthy("done_at")
        })
        .count();

    if let Some(cmd_id) = inner.in_flight.get(session_id) {
        if inner.records.get(cmd_id).is_some_and(|record| {
            record.get("session_id").and_then(PyValue::as_str) == Some(session_id)
                && record.get("status").and_then(PyValue::as_str) == Some("canceled")
        }) {
            pending += 1;
        }
    }
    pending
}

fn evict_history_locked(inner: &mut RegistryInner) {
    if inner.records.len() <= CMD_HISTORY_MAX {
        return;
    }

    let in_flight: HashSet<String> = inner.in_flight.values().cloned().collect();
    let mut completed = Vec::new();
    for (cmd_id, record) in &inner.records {
        if record.get_truthy("done_at") && !in_flight.contains(cmd_id) {
            let done_at = record
                .get("done_at")
                .and_then(PyValue::as_str)
                .unwrap_or_default()
                .to_string();
            completed.push((done_at, cmd_id.clone()));
        }
    }
    completed.sort_by(|left, right| left.0.cmp(&right.0));

    let excess = inner.records.len().saturating_sub(CMD_HISTORY_MAX);
    for (_, cmd_id) in completed.into_iter().take(excess) {
        inner.records.shift_remove(&cmd_id);
    }
}

/// 單一 session 的待執行佇列，以 priority 小者優先、相同 priority 依 admission FIFO 出列。
pub struct SessionQueue {
    heap: BinaryHeap<Reverse<(i128, u64, String)>>,
    queued: HashMap<String, QueuedCommand>,
}

impl SessionQueue {
    /// 建立空佇列。
    pub fn new() -> SessionQueue {
        SessionQueue {
            heap: BinaryHeap::new(),
            queued: HashMap::new(),
        }
    }

    /// 入列；物理長度達 pending 上限時，先移除登錄表中已非 accepted 的項目。
    pub fn push(&mut self, command: QueuedCommand, registry: &CommandRegistry) {
        if self.heap.len() >= CMD_PENDING_MAX {
            self.compact(registry);
        }
        let (priority, counter) = command.sort_key;
        let cmd_id = command.cmd_id.clone();
        self.heap.push(Reverse((priority, counter, cmd_id.clone())));
        self.queued.insert(cmd_id, command);
    }

    /// 出列排序最前的命令，並略過已移除的 heap 項目。
    pub fn pop(&mut self) -> Option<QueuedCommand> {
        while let Some(Reverse((_, _, cmd_id))) = self.heap.pop() {
            if let Some(command) = self.queued.remove(&cmd_id) {
                return Some(command);
            }
        }
        None
    }

    /// 移除指定命令，並同步從 heap 移除其實體項目。
    pub fn remove(&mut self, cmd_id: &str) -> bool {
        if self.queued.remove(cmd_id).is_none() {
            return false;
        }
        self.heap
            .retain(|Reverse((_, _, queued_id))| queued_id != cmd_id);
        true
    }

    /// 指定命令是否仍在佇列中。
    pub fn contains(&self, cmd_id: &str) -> bool {
        self.queued.contains_key(cmd_id)
    }

    /// 佇列中的命令（不保證順序）。
    pub fn iter(&self) -> impl Iterator<Item = &QueuedCommand> {
        self.queued.values()
    }

    /// 依出列排序取出第一個符合條件的命令；其餘命令保持原排序。
    pub fn pop_first_matching(
        &mut self,
        mut matches: impl FnMut(&QueuedCommand) -> bool,
    ) -> Option<QueuedCommand> {
        let cmd_id = self
            .queued
            .values()
            .filter(|command| matches(command))
            .min_by_key(|command| (command.sort_key.0, command.sort_key.1))
            .map(|command| command.cmd_id.clone())?;
        let command = self.queued.get(&cmd_id).cloned();
        self.remove(&cmd_id);
        command
    }

    /// 尚未被移除的佇列項目數。
    pub fn len(&self) -> usize {
        self.queued.len()
    }

    /// 佇列內仍為 accepted 的有效命令（不依物理長度判斷，避免 stale heap 非同步造成假 busy）。
    pub fn has_accepted(&self, registry: &CommandRegistry) -> bool {
        self.queued.values().any(|command| {
            registry
                .get(&command.cmd_id)
                .is_some_and(|record| record.get("status").and_then(PyValue::as_str) == Some("accepted"))
        })
    }

    /// heap 的實體項目數，包含尚未 compact 的惰性項目。
    pub fn physical_len(&self) -> usize {
        self.heap.len()
    }

    /// 依排序順序取出全部尚未移除的命令。
    pub fn drain_all(&mut self) -> Vec<QueuedCommand> {
        std::iter::from_fn(|| self.pop()).collect()
    }

    fn compact(&mut self, registry: &CommandRegistry) {
        self.queued.retain(|cmd_id, _| {
            registry.get(cmd_id).is_some_and(|record| {
                record.get("status").and_then(PyValue::as_str) == Some("accepted")
            })
        });
        self.heap = self
            .queued
            .values()
            .map(|command| {
                Reverse((
                    command.sort_key.0,
                    command.sort_key.1,
                    command.cmd_id.clone(),
                ))
            })
            .collect();
    }
}
