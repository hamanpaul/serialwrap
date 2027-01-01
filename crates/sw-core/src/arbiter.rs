//! 命令仲裁：`CommandRegistry`（admission、記錄、history）與 `SessionQueue`（優先序＋FIFO 出列）。

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use indexmap::IndexMap;
use sw_proto::constants::{CMD_HISTORY_MAX, CMD_PENDING_MAX, CMD_REJECT_BYTES, CMD_WARN_BYTES};
use sw_proto::pydict;
use sw_proto::pyjson::{PyDict, PyInt, PyValue};
use sw_proto::pyre::SharedRegex;

use crate::admission::{AdmissionGate, Ticket};
use crate::spool::{OutputBlob, Spool, SpoolReadError};
use crate::tx_writer::SecretTx;

/// issue 364（BC-27）S2：human 行卡住時提交之命令的終態（Rust 0.5.2 起；不執行、不排隊、零 TX）。
pub const PENDING_HUMAN_STATUS: &str = "pending_human";

/// 密碼提示期間打的一行，在命令紀錄 `command` 欄的顯示內容。
pub const SECRET_COMMAND: &str = "<redacted>";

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
    /// `--completion-regex`：RPC 驗證時編一次，admission、執行期驗證與等待共用同一份（計畫 C2）。
    pub completion_regex: Option<SharedRegex>,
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

    /// 這一行是在密碼提示期間打的。
    fn is_secret(&self) -> bool {
        self.secret_tx
            .as_ref()
            .and_then(|secret| secret.window_snapshot)
            .is_some_and(|snapshot| snapshot.generation().is_some())
    }

    pub fn execution_mode(&self) -> &str {
        if self.is_secret() {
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

/// 命令紀錄的 `status`（紀錄只會出現這幾個值）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Accepted,
    Running,
    Done,
    Error,
    Canceled,
    Interactive,
    PendingHuman,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Status::Accepted => "accepted",
            Status::Running => "running",
            Status::Done => "done",
            Status::Error => "error",
            Status::Canceled => "canceled",
            Status::Interactive => "interactive",
            Status::PendingHuman => PENDING_HUMAN_STATUS,
        }
    }

    /// 已到終態：`done`／`error`／`canceled`／`pending_human`（interactive 不算）。
    fn is_terminal(self) -> bool {
        matches!(
            self,
            Status::Done | Status::Error | Status::Canceled | Status::PendingHuman
        )
    }
}

/// 紀錄欄位值的精簡表示（v053 M3）：常見的 null／布林／字串直接存，其餘型別原樣裝箱。每格 24 bytes，
/// `PyValue` 則是 80 bytes；組回字典時得到與原值相同的 `PyValue`。
#[derive(Clone, Debug)]
enum Val {
    Null,
    Bool(bool),
    Static(&'static str),
    Str(Box<str>),
    Other(Box<PyValue>),
    /// 0.5.3 D2 P6：超過門檻的 stdout，內容在落地檔（寫出前仍在記憶體）。
    Spooled(Arc<OutputBlob>),
}

impl Val {
    fn from_value(value: &PyValue) -> Val {
        match value {
            PyValue::Null => Val::Null,
            PyValue::Bool(b) => Val::Bool(*b),
            PyValue::Str(text) => Val::Str(text.as_str().into()),
            other => Val::Other(Box::new(other.clone())),
        }
    }

    fn to_value(&self) -> PyValue {
        match self {
            Val::Null => PyValue::Null,
            Val::Bool(b) => PyValue::Bool(*b),
            Val::Static(text) => PyValue::from(*text),
            Val::Str(text) => PyValue::from(&**text),
            Val::Other(value) => (**value).clone(),
            // 落地內容由 `CommandRegistry::get*` 在放掉登錄表鎖之後讀取並填回；這裡只佔住鍵的位置。
            Val::Spooled(_) => PyValue::Null,
        }
    }

    /// 字串值（`PyValue::as_str` 語意：非字串為 `None`）。
    fn as_str(&self) -> Option<&str> {
        match self {
            Val::Static(text) => Some(text),
            Val::Str(text) => Some(text),
            _ => None,
        }
    }
}

/// 命令紀錄（v053 M3：固定欄位，`command.get` 等回應時才組成字典）。欄位與 Python `arbiter.py` rec 的 22 個鍵
/// 一一對應（`cmd_id` 為登錄表的鍵；`accepted_at` 恆等於 `created_at`），`detail` 只在 human gate 到期與
/// `pending_human` 時出現、接在最後。
#[derive(Clone, Debug)]
struct CommandRecord {
    session_id: Box<str>,
    command: Box<str>,
    /// 受理的命令長度：`command` 可能已遮蔽，不能拿來算送出的 bytes。
    command_len: usize,
    source: Box<str>,
    mode: Box<str>,
    execution_mode: Val,
    timeout_s: f64,
    expected_duration_s: Option<f64>,
    completion_regex: Option<Box<str>>,
    expect_reboot: bool,
    priority: i128,
    status: Status,
    created_at: Box<str>,
    started_at: Option<Box<str>>,
    done_at: Option<Box<str>>,
    error_code: Val,
    stdout: Val,
    partial: Val,
    background_capture_id: Val,
    interactive_session_id: Val,
    recovery_action: Val,
    detail: Option<Box<PyDict>>,
}

impl CommandRecord {
    /// `bool(rec["done_at"])`（空字串為假）。
    fn done_truthy(&self) -> bool {
        self.done_at.as_deref().is_some_and(|at| !at.is_empty())
    }

    /// `rec["done_at"] is not None`。
    fn done_set(&self) -> bool {
        self.done_at.is_some()
    }

    /// 依 Python rec 的插入序組成字典（與修正前存放的 `PyDict` 逐鍵相同）。
    fn to_dict(&self, cmd_id: &str) -> PyDict {
        let opt_str = |value: &Option<Box<str>>| value.as_deref().map_or(PyValue::Null, PyValue::from);
        let mut map = IndexMap::with_capacity(22 + usize::from(self.detail.is_some()));
        map.insert("cmd_id".to_string(), PyValue::from(cmd_id));
        map.insert("session_id".to_string(), PyValue::from(&*self.session_id));
        map.insert("command".to_string(), PyValue::from(&*self.command));
        map.insert("source".to_string(), PyValue::from(&*self.source));
        map.insert("mode".to_string(), PyValue::from(&*self.mode));
        map.insert("execution_mode".to_string(), self.execution_mode.to_value());
        map.insert("timeout_s".to_string(), PyValue::from(self.timeout_s));
        map.insert(
            "expected_duration_s".to_string(),
            self.expected_duration_s.map_or(PyValue::Null, PyValue::from),
        );
        map.insert("completion_regex".to_string(), opt_str(&self.completion_regex));
        map.insert("expect_reboot".to_string(), PyValue::from(self.expect_reboot));
        map.insert("priority".to_string(), PyValue::from(PyInt::Small(self.priority)));
        map.insert("status".to_string(), PyValue::from(self.status.as_str()));
        map.insert("created_at".to_string(), PyValue::from(&*self.created_at));
        map.insert("accepted_at".to_string(), PyValue::from(&*self.created_at));
        map.insert("started_at".to_string(), opt_str(&self.started_at));
        map.insert("done_at".to_string(), opt_str(&self.done_at));
        map.insert("error_code".to_string(), self.error_code.to_value());
        map.insert("stdout".to_string(), self.stdout.to_value());
        map.insert("partial".to_string(), self.partial.to_value());
        map.insert(
            "background_capture_id".to_string(),
            self.background_capture_id.to_value(),
        );
        map.insert(
            "interactive_session_id".to_string(),
            self.interactive_session_id.to_value(),
        );
        map.insert("recovery_action".to_string(), self.recovery_action.to_value());
        if let Some(detail) = &self.detail {
            map.insert("detail".to_string(), PyValue::Dict((**detail).clone()));
        }
        PyDict(map)
    }
}

#[derive(Default)]
struct RegistryInner {
    /// cmd_id → 紀錄（admission 順序）；紀錄裝箱，使 IndexMap 成長後的空位只佔指標大小。
    records: IndexMap<String, Box<CommandRecord>>,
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
    /// 0.5.3 D2 P6：完成命令的大量輸出落地檔目錄（未掛上＝全部留記憶體，同修正前）。
    spool: OnceLock<Arc<Spool>>,
    /// 測試替身：`complete` 寫入結果並放鎖之後（呼叫端已查得到終態）呼叫，用來在這一刻注入 RX。
    #[cfg(feature = "test-fakes")]
    completed_hook: OnceLock<Box<dyn Fn(&str) + Send + Sync>>,
    /// 測試替身：受理命令的原文（cmd_id → 命令）。命令紀錄會遮蔽密碼（issue 497），測試由此核對實際內容。
    #[cfg(feature = "test-fakes")]
    submitted: Mutex<HashMap<String, String>>,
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
            spool: OnceLock::new(),
            #[cfg(feature = "test-fakes")]
            completed_hook: OnceLock::new(),
            #[cfg(feature = "test-fakes")]
            submitted: Mutex::default(),
        })
    }

    /// 測試替身：設定命令終結後的回呼（只可一次）。
    #[cfg(feature = "test-fakes")]
    pub fn set_completed_hook_for_test(&self, hook: Box<dyn Fn(&str) + Send + Sync>) {
        assert!(self.completed_hook.set(hook).is_ok(), "completed hook 只可設定一次");
    }

    /// 落地檔目錄（未掛上為 `None`）；background capture 用的是同一個。
    pub fn spool(&self) -> Option<&Arc<Spool>> {
        self.spool.get()
    }

    /// 0.5.3 D2 P6：掛上落地檔目錄（只可一次；之後完成的命令才落地）。
    pub fn set_spool(&self, spool: Arc<Spool>) -> bool {
        self.spool.set(spool).is_ok()
    }

    /// stdout 的存放值：字串超過門檻且有落地檔目錄者落地（寫入由寫入執行緒做，這裡只排工作）。
    fn stdout_val(&self, value: &PyValue) -> Val {
        if let (Some(spool), PyValue::Str(text)) = (self.spool.get(), value) {
            if text.len() > spool.output_min_bytes() {
                return Val::Spooled(OutputBlob::new(spool, text));
            }
        }
        Val::from_value(value)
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
        if !req
            .completion_regex
            .as_ref()
            .map_or(true, SharedRegex::valid_completion)
        {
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
        let execution_mode = match execution_mode {
            "line" => Val::Static("line"),
            "background" => Val::Static("background"),
            "interactive" => Val::Static("interactive"),
            other => Val::Str(other.into()),
        };

        let record = CommandRecord {
            session_id: req.session_id.as_str().into(),
            // issue 497：命令紀錄查得到，不留密碼原文；送到板子的內容在 `QueuedCommand.req`，不受影響。
            command: if req.is_secret() { SECRET_COMMAND } else { req.command.as_str() }.into(),
            command_len: req.command.len(),
            source: req.source.as_str().into(),
            mode: req.mode.as_str().into(),
            execution_mode,
            timeout_s: req.timeout_s,
            expected_duration_s: req.expected_duration_s,
            completion_regex: req
                .completion_regex
                .as_ref()
                .map(|pattern| pattern.pattern().into()),
            expect_reboot: req.expect_reboot,
            priority: req.priority,
            status: Status::Accepted,
            created_at: now_iso.into(),
            started_at: None,
            done_at: None,
            error_code: Val::Null,
            stdout: Val::Static(""),
            partial: Val::Bool(false),
            background_capture_id: Val::Null,
            interactive_session_id: Val::Null,
            recovery_action: Val::Null,
            detail: None,
        };
        #[cfg(feature = "test-fakes")]
        self.submitted.lock().expect("受理命令鎖 poisoned").insert(cmd_id.clone(), req.command.clone());
        inner.records.insert(cmd_id.clone(), Box::new(record));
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
            if record.status != Status::Accepted || record.done_truthy() {
                return RunDecision::Skip;
            }
            record.status = Status::Running;
            record.started_at = Some(now_iso.into());
            record.session_id.to_string()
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
            if record.status != Status::Canceled {
                match outcome {
                    CmdOutcome::Result(result) => {
                        if let Some(value) = result.get("stdout") {
                            record.stdout = self.stdout_val(value);
                        }
                        for (key, slot) in [
                            ("partial", &mut record.partial),
                            ("background_capture_id", &mut record.background_capture_id),
                            ("interactive_session_id", &mut record.interactive_session_id),
                            ("recovery_action", &mut record.recovery_action),
                            ("execution_mode", &mut record.execution_mode),
                        ] {
                            if let Some(value) = result.get(key) {
                                *slot = Val::from_value(value);
                            }
                        }

                        let failed = result.get("ok").is_some() && !result.get_truthy("ok");
                        if failed {
                            record.error_code = match result.get("error_code") {
                                Some(value) if result.get_truthy("error_code") => {
                                    Val::from_value(value)
                                }
                                _ => Val::Static("COMMAND_FAILED"),
                            };
                            record.status = Status::Error;
                        } else if result.get("status").and_then(PyValue::as_str)
                            == Some("interactive")
                        {
                            record.status = Status::Interactive;
                        } else {
                            record.status = Status::Done;
                        }
                    }
                    CmdOutcome::SendFailed => {
                        record.status = Status::Error;
                        record.error_code = Val::Static("SEND_FAILED");
                    }
                    CmdOutcome::Aborted(class) => {
                        let error_code = match class {
                            AbortClass::InFlight => "COMMAND_ABORTED_IN_FLIGHT",
                            AbortClass::NotSubmitted => "FLUSHED_BY_RECOVERY",
                            AbortClass::Unknown => "SEND_FAILED",
                        };
                        record.status = Status::Error;
                        record.error_code = Val::Static(error_code);
                    }
                }
                record.done_at = Some(now_iso.into());
            }
        }

        inner
            .in_flight
            .retain(|_, active_cmd_id| active_cmd_id != cmd_id);
        evict_history_locked(&mut inner);
        #[cfg(feature = "test-fakes")]
        {
            drop(inner);
            if let Some(hook) = self.completed_hook.get() {
                hook(cmd_id);
            }
        }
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

        // issue 364（BC-27）S2：`pending_human` 是終態，與 done／error 同樣不可取消、不改寫紀錄。
        if matches!(
            record.status,
            Status::Done | Status::Error | Status::PendingHuman
        ) {
            return pydict! {
                "ok" => false,
                "error_code" => "CMD_NOT_CANCELABLE",
                "cmd_id" => cmd_id,
            };
        }

        record.status = Status::Canceled;
        record.done_at = Some(now_iso.into());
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
            if &*record.session_id == session_id
                && !record.done_set()
                && record.status == Status::Accepted
            {
                record.status = Status::Error;
                record.error_code = Val::Str(code.into());
                record.done_at = Some(now_iso.into());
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
        if record.done_set() || record.status != Status::Accepted {
            return false;
        }
        record.status = Status::Error;
        record.error_code = Val::Static("SESSION_BUSY");
        record.detail = Some(Box::new(detail));
        record.done_at = Some(now_iso.into());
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
        if record.done_set() || record.status != Status::Accepted {
            return false;
        }
        record.status = Status::PendingHuman;
        record.detail = Some(Box::new(detail));
        record.done_at = Some(now_iso.into());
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
            if !record.done_set() {
                record.status = Status::Error;
                record.error_code = Val::Str(error_code.into());
                record.started_at = None;
                record.done_at = Some(now_iso.into());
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
        if record.done_set() || record.status != Status::Running {
            return false;
        }
        record.status = Status::Accepted;
        record.started_at = None;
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
            record.session_id = session_id.into();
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
            .is_some_and(|record| record.status.is_terminal())
    }

    /// 取得命令紀錄副本（依 Python rec 的鍵序組成字典）。落地的 stdout 在放掉登錄表鎖之後讀取；讀不到時
    /// stdout 為 null 並記 WARNING（只看狀態欄的內部呼叫端不受影響；`command.get` 用 [`CommandRegistry::get_checked`]）。
    pub fn get(&self, cmd_id: &str) -> Option<PyDict> {
        let (mut dict, blob) = self.get_parts(cmd_id)?;
        if let Some(blob) = blob {
            match blob.read() {
                Ok(text) => {
                    dict.insert("stdout", PyValue::from(text));
                }
                Err(e) => crate::daemon_log::line(crate::daemon_log::Level::Warning, &e.message),
            }
        }
        Some(dict)
    }

    /// 同 [`CommandRegistry::get`]，但落地的 stdout 讀不到時回錯誤（0.5.3 D2 P3：不得回空內容當成功）。
    pub fn get_checked(&self, cmd_id: &str) -> Result<Option<PyDict>, SpoolReadError> {
        let Some((mut dict, blob)) = self.get_parts(cmd_id) else {
            return Ok(None);
        };
        if let Some(blob) = blob {
            dict.insert("stdout", PyValue::from(blob.read()?));
        }
        Ok(Some(dict))
    }

    /// 只讀狀態欄的副本：不讀落地的 stdout（該欄為 null）。供 session_id、status、done_at 等內部判斷使用，
    /// 不得作為 RPC 回應。
    pub fn get_meta(&self, cmd_id: &str) -> Option<PyDict> {
        self.get_parts(cmd_id).map(|(dict, _)| dict)
    }

    /// 受理的命令長度（不含換行）。
    pub(crate) fn command_len(&self, cmd_id: &str) -> Option<usize> {
        self.inner.lock().expect("命令登錄表鎖 poisoned").records.get(cmd_id).map(|record| record.command_len)
    }

    /// 鎖內只組字典並複製落地 stdout 的參考（鎖內不做 I/O）。
    fn get_parts(&self, cmd_id: &str) -> Option<(PyDict, Option<Arc<OutputBlob>>)> {
        let inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
        let record = inner.records.get(cmd_id)?;
        let blob = match &record.stdout {
            Val::Spooled(blob) => Some(blob.clone()),
            _ => None,
        };
        Some((record.to_dict(cmd_id), blob))
    }

    /// 只供測試（test-fakes）：stdout 的落地狀態（`None`＝未落地；`Some(None)`＝已排寫入、尚未寫出；`Some(Some(檔名))`＝已寫出）。
    #[cfg(feature = "test-fakes")]
    pub fn stdout_spool_state(&self, cmd_id: &str) -> Option<Option<String>> {
        let inner = self.inner.lock().expect("命令登錄表鎖 poisoned");
        match &inner.records.get(cmd_id)?.stdout {
            Val::Spooled(blob) => Some(blob.file_name()),
            _ => None,
        }
    }

    /// 紀錄是否仍為 accepted（不組字典；佇列判斷 busy 與 compact 用）。
    fn is_accepted(&self, cmd_id: &str) -> bool {
        self.inner
            .lock()
            .expect("命令登錄表鎖 poisoned")
            .records
            .get(cmd_id)
            .is_some_and(|record| record.status == Status::Accepted)
    }

    /// 測試用：受理時的命令原文。
    #[cfg(feature = "test-fakes")]
    pub fn submitted_command_for_test(&self, cmd_id: &str) -> Option<String> {
        self.submitted.lock().expect("受理命令鎖 poisoned").get(cmd_id).cloned()
    }

    /// 測試用：依建立順序的全部命令紀錄（P6 harness 查 human console 命令）。
    #[cfg(feature = "test-fakes")]
    pub fn records_for_test(&self) -> Vec<PyDict> {
        let ids: Vec<String> = self
            .inner
            .lock()
            .expect("命令登錄表鎖 poisoned")
            .records
            .keys()
            .cloned()
            .collect();
        ids.iter().filter_map(|cmd_id| self.get(cmd_id)).collect()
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
                    record.error_code.as_str().map(str::to_string),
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
        Some(record) => !record.done_truthy() || inner.in_flight.values().any(|active| active == cmd_id),
    }
}

fn pending_locked(inner: &RegistryInner, session_id: &str) -> usize {
    let mut pending = inner
        .records
        .values()
        .filter(|record| &*record.session_id == session_id && !record.done_truthy())
        .count();

    if let Some(cmd_id) = inner.in_flight.get(session_id) {
        if inner.records.get(cmd_id).is_some_and(|record| {
            &*record.session_id == session_id && record.status == Status::Canceled
        }) {
            pending += 1;
        }
    }
    pending
}

fn evict_history_locked(inner: &mut RegistryInner) {
    let excess = inner.records.len().saturating_sub(CMD_HISTORY_MAX);
    if excess == 0 {
        return;
    }

    let in_flight: HashSet<String> = inner.in_flight.values().cloned().collect();
    // 歷史已滿時每次受理或收尾只多出一筆：單次走訪取最早完成者，同時間取先提交者（`min_by` 平手時回傳第一個），
    // 與下方穩定排序取第一筆相同。超出兩筆以上時，候選只會是剛結束的命令，或 `flush_session` 整批終結（當下不淘汰、
    // 每次沖刷同一時間）留到這次才處理的紀錄。
    if excess == 1 {
        let oldest = inner
            .records
            .iter()
            .filter(|(cmd_id, record)| record.done_truthy() && !in_flight.contains(*cmd_id))
            .min_by(|(_, left), (_, right)| left.done_at.as_deref().cmp(&right.done_at.as_deref()))
            .map(|(cmd_id, _)| cmd_id.clone());
        if let Some(cmd_id) = oldest {
            inner.records.shift_remove(&cmd_id);
        }
        return;
    }

    let mut completed = Vec::new();
    for (cmd_id, record) in &inner.records {
        if record.done_truthy() && !in_flight.contains(cmd_id) {
            let done_at = record.done_at.as_deref().unwrap_or_default().to_string();
            completed.push((done_at, cmd_id.clone()));
        }
    }
    sw_proto::sort::stable_sort_by(&mut completed, |left, right| left.0.cmp(&right.0));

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
        self.queued
            .values()
            .any(|command| registry.is_accepted(&command.cmd_id))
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
        self.queued.retain(|cmd_id, _| registry.is_accepted(cmd_id));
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
