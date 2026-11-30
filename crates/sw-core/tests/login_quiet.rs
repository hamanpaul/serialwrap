//! Slice 2.1 Task 13：最小登入、帳密未解析終態、boot quiet gate、Ready Reconfirm 與 Profile 能力閘的紅燈測試
//! （plan 06 Task 13，§5.3、§8.2、SC-03、SC-34、SC-35、DF-02、Review Focus 3）。
//!
//! 紅燈階段：行為尚未實作，失敗應為 `not implemented: slice21 T<n> …`（執行期 panic），而非編譯錯誤。
//! - 純函式列（QuietState、session_auth、login_fsm 的 probe／ensure）以 `LoginRig`（FakeClock＋RxShared＋模擬裝置）驅動；
//! - sans-IO 列以 `CoreHarness`（不起 thread）驅動；
//! - 需要真 actor thread 的列以 `ActorRig` 驅動。

#![cfg(feature = "test-fakes")]

mod support;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use support::*;
use sw_core::login_fsm::{
    choose_login_plan, ensure_ready, probe_ready, prompt_timeout_error, LoginIo, LoginOutcome,
    LoginPlan, FLOOD_MASKABLE_ERRORS, LOGIN_FSM_DETAIL_ERRORS,
};
use sw_core::quiet_gate::{
    detect_boot_banner, is_reboot_command, matches_any_bootloader_prompt, valid_completion_regex,
    QuietState, QuietTransition, BOOT_BANNER_PATTERNS,
};
use sw_core::session_auth::{
    credentials_declared_but_unresolved, parse_env_file, resolve_session_auth, AuthResolution,
    SessionAuth,
};
use sw_core::mailbox::ControlEvent;
use sw_core::session_core::{Effect, SessionRequest, SessionState};
use sw_core::tx_writer::{OpId, TxClass, TxReport};
use sw_core::Mono;
use sw_pal::fakes::clock::FakeClock;
use sw_pal::fakes::env::FakeEnv;
use sw_pal::traits::{Clock, PalError, TxOutcome, TxResult};
use sw_pal::SysEnv;
use sw_proto::pyjson::{PyDict, PyValue};

// ---------------------------------------------------------------------------
// 共用輔助
// ---------------------------------------------------------------------------

const BANNER: &str = "\r\nU-Boot 2024.01 (Jan 01)\r\n";
const NONCE: &str = "ab12cd34";
const LOGIN_PROFILE: &str = "profiles:\n  l:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    login_regex: 'login: ?$'\n    password_regex: 'Password: ?$'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: l, act_no: 1, alias: l+1, device_by_id: /s/by-id/usb-A}\n";
const LOGIN_ENV_PROFILE: &str = "profiles:\n  e:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    login_regex: 'login: ?$'\n    password_regex: 'Password: ?$'\n    user_env: SW_T_U\n    pass_env: SW_T_P\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: e, act_no: 1, alias: e+1, device_by_id: /s/by-id/usb-A}\n";
const BOOTLOADER_PROFILE: &str = "profiles:\n  b:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    bootloader_prompts: ['(?m)^=> $']\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: b, act_no: 1, alias: b+1, device_by_id: /s/by-id/usb-A}\n";
const BRCM_POST_LOGIN_ENV_PROFILE: &str = "profiles:\n  brcm-template:\n    platform: bcm\n    prompt_regex: '(?m)^(CM> |root@t:.*# )'\n    login_regex: 'login: ?$'\n    password_regex: 'Password: ?$'\n    user_env: SW_T_U\n    pass_env: SW_T_P\n    post_login_cmd: sh\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: brcm-template, act_no: 1, alias: b+1, device_by_id: /s/by-id/usb-A}\n";

/// prompt 以 `$` 錨定視窗尾端：nonce 回顯後若無新 prompt，整窗比對即不命中（READY_PROMPT_TIMEOUT 可達）。
/// Python `wait_for_regex` 比對整個 RX 視窗（SES-16.6-05 KEEP），`(?m)^root@t:.*# ` 這類 prompt 會被 probe 早已收到的
/// prompt 滿足，READY_PROMPT_TIMEOUT 不可達（Python 實測 `probe_ready` 回 `(True, None)`）。
const ANCHORED_PROMPT_PROFILE: &str = "profiles:\n  a:\n    platform: shell\n    prompt_regex: 'root@t:/# $'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: a, act_no: 1, alias: a+1, device_by_id: /s/by-id/usb-A}\n";

/// #93：`bootloader_prompts` 含不合法 regex（`[invalid(`）與合法樣式。
const INVALID_BOOTLOADER_PROFILE: &str = "profiles:\n  b:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    bootloader_prompts: ['[invalid(', '(?m)^=> $']\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: b, act_no: 1, alias: b+1, device_by_id: /s/by-id/usb-A}\n";

fn secs(s: u64) -> Mono {
    s * 1_000_000_000
}

fn pget(d: &PyDict, k: &str) -> PyValue {
    d.get(k).cloned().unwrap_or(PyValue::Null)
}

fn tx_ok(n: usize) -> TxReport {
    TxReport {
        op_id: OpId(0),
        epoch: 0,
        result: TxResult {
            outcome: TxOutcome::Completed(n),
            error: None,
        },
        wal: None,
        reject: None,
    }
}

/// `probe_ready`／`ensure_ready` 的模擬裝置行為（Shell＝正常 root shell；Login＝login/Password 流程）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Dev {
    /// LF→prompt；nonce 探針→回顯＋prompt。
    Shell,
    /// 完全不回應。
    Silent,
    /// LF→`login:`。
    LoginPrompt,
    /// LF→prompt；nonce 探針無回應。
    NonceSilent,
    /// LF→prompt；nonce 探針只回顯、無 prompt。
    PromptNoNonce,
    /// LF→`login:`；user→`Password:`；secret→prompt；nonce→回顯＋prompt。
    Login,
}

/// 一筆 TX 紀錄（`LoginIo.tx` 的參數）。
#[derive(Clone, Debug)]
struct Sent {
    bytes: Vec<u8>,
    class: TxClass,
    source: String,
    log: bool,
}

fn device_reply(dev: Dev, bytes: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(bytes).into_owned();
    const PROMPT: &str = "\r\nroot@t:/# ";
    let out: &str = if text.contains("__READY__") {
        match dev {
            Dev::Shell | Dev::Login => "__READY__ab12cd34\r\nroot@t:/# ",
            Dev::PromptNoNonce => "__READY__ab12cd34\r\n",
            Dev::Silent | Dev::LoginPrompt | Dev::NonceSilent => "",
        }
    } else if text.contains("s3cret") {
        match dev {
            Dev::Login => PROMPT,
            _ => "",
        }
    } else if text.contains("root") && dev == Dev::Login {
        "\r\nPassword: "
    } else {
        match dev {
            Dev::Shell | Dev::NonceSilent | Dev::PromptNoNonce => PROMPT,
            // 依 `Dev::Login` 文件：LF→`login:`（原列於 PROMPT 分支，與文件矛盾）。
            Dev::LoginPrompt | Dev::Login => "\r\nlogin: ",
            Dev::Silent => "",
        }
    };
    out.as_bytes().to_vec()
}

/// `probe_ready`／`ensure_ready` 的單元驅動：RX 視窗、FakeClock、TX 紀錄與模擬裝置。
struct LoginRig {
    rx: Arc<sw_core::uart_bridge::RxShared>,
    clock: Arc<FakeClock>,
    written: Arc<Mutex<Vec<Sent>>>,
}

impl LoginRig {
    fn new() -> LoginRig {
        let clock = FakeClock::new();
        let rx = sw_core::uart_bridge::RxShared::new(131_072, clock.mono_ns());
        LoginRig {
            rx,
            clock,
            written: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// 注入 `n` bytes 的 RX（rate window 內，供 RX_FLOOD 判定）。
    fn flood(&self, n: usize) {
        let now = self.clock.mono_ns();
        self.rx.append(&vec![b'x'; n], now, 1, 1);
    }

    fn sent(&self) -> Vec<Sent> {
        self.written
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// 以模擬裝置 `dev` 建立 `LoginIo` 後執行 `f`。
    fn run<R>(&self, dev: Dev, f: impl FnOnce(&LoginIo) -> R) -> R {
        let rx = Arc::clone(&self.rx);
        let clock = Arc::clone(&self.clock);
        let written = Arc::clone(&self.written);
        let seq = Arc::new(AtomicU64::new(100));
        let tx = move |
            b: &[u8],
            class: TxClass,
            source: &str,
            log: bool,
        | -> TxReport {
            written
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(Sent {
                    bytes: b.to_vec(),
                    class,
                    source: source.to_string(),
                    log,
                });
            let reply = device_reply(dev, b);
            if !reply.is_empty() {
                let now = clock.mono_ns();
                let s = seq.fetch_add(1, Ordering::SeqCst);
                rx.append(&reply, now, 1, s);
            }
            // P7 Task 3／P5 F16：LoginIo.tx 回 06 T9 TxReport（只改 helper 型別，不改斷言）。
            tx_ok(b.len())
        };
        let nonce = || NONCE.to_string();
        let audit_secret_tx = |_secret_len: usize| true;
        let cancel = sw_core::uart_bridge::RunCancel::new(&self.rx);
        let io = LoginIo {
            rx: &self.rx,
            tx: &tx,
            clock: &*self.clock,
            nonce: &nonce,
            audit_secret_tx: &audit_secret_tx,
            cancel: &cancel,
            class: TxClass::LoginProbe,
        };
        f(&io)
    }
}

/// 模擬裝置對 nonce 探針的正常回應（回顯 nonce＋prompt）。
fn answer_nonce(dev: &sw_pal::fakes::serial::FakeDevice) {
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            let token = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .trim()
                .to_string();
            format!("__READY__{token}\r\nroot@t:/# ").into_bytes()
        }),
    );
}

fn outcome_code(o: &LoginOutcome) -> String {
    match o {
        LoginOutcome::NotReady(c) | LoginOutcome::Failed(c) => c.clone(),
        LoginOutcome::Ready => panic!("預期失敗碼，實際 Ready"),
        other => panic!("預期失敗碼，實際 {other:?}"),
    }
}

fn auth(user: Option<&str>, pass: Option<&str>) -> SessionAuth {
    SessionAuth {
        username: user.map(str::to_string),
        password: pass.map(str::to_string),
        console_unlock: None,
    }
}

fn resolution(reason: &'static str) -> AuthResolution {
    AuthResolution {
        reason,
        env_file_path: None,
    }
}

// ---------------------------------------------------------------------------
// 程式碼案例（Step 1 逐字）
// ---------------------------------------------------------------------------

#[test]
fn credentials_unresolved_is_terminal_attached_and_sends_no_credentials() {
    let h = ActorRig::new(CRED_PROFILE).attach(); // env_file 不存在、env 無 SW_T_U/SW_T_P
    h.wait_state("ATTACHED");
    let s = h.get_state();
    assert_eq!(
        pget(&s, "last_error"),
        PyValue::from("CREDENTIALS_UNRESOLVED")
    );
    assert_eq!(h.dev.write_calls(), 0, "no probe, no empty username");
    let metas = h.wal_meta_events();
    let credentials: Vec<&PyDict> = metas
        .iter()
        .filter(|m| pget(m, "event") == PyValue::from("credentials_unresolved"))
        .collect();
    assert_eq!(credentials.len(), 1);
    assert_eq!(
        pget(credentials[0], "reason"),
        PyValue::from("env_file_missing")
    );
    assert_eq!(
        h.stderr_lines()
            .iter()
            .filter(|l| l.contains("帳密解析未完成"))
            .count(),
        1
    );
    h.advance(Duration::from_secs(60));
    assert_eq!(h.dev.write_calls(), 0, "no automatic reprobe");
}

#[test]
fn banner_split_across_chunks_arms_quiet_and_blocks_agent_with_retry_after() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.rx(b"\r\nU-Bo");
    h.rx(b"ot 2024.01 (Jan 01)\r\n");
    let r = h.rpc(SessionRequest::Submit(agent_submit("ls"))).unwrap();
    assert_eq!(r.get("error_code"), Some(&PyValue::from("AUTOBOOT_QUIET")));
    assert_eq!(r.get("retry_after_s"), Some(&PyValue::Float(180.0)));
    h.rx(b"root@t:/# "); // prompt 命中 → 只清 quiet、保留 pending
    let r2 = h.rpc(SessionRequest::Submit(agent_submit("ls"))).unwrap();
    assert_eq!(r2.get("retry_after_s"), Some(&PyValue::Float(5.0)));
    assert_eq!(h.public()["ready_reconfirm_pending"], PyValue::Bool(true));
}

#[test]
fn human_prefixed_rpc_source_is_gated_like_agent_df02() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.rx(b"Hit any key to stop autoboot: 3\r\n");
    let mut req = agent_submit("ls");
    req.source = "human:spoof".into();
    assert_eq!(
        h.rpc(SessionRequest::Submit(req))
            .unwrap()
            .get("error_code"),
        Some(&PyValue::from("AUTOBOOT_QUIET"))
    );
}

// ---------------------------------------------------------------------------
// Step 1 表列（依表列順序）
// ---------------------------------------------------------------------------

#[test]
fn rearm_does_not_extend_reconfirm_deadline() {
    let mut q = QuietState::default();
    q.arm(secs(0));
    q.arm(secs(100));
    assert_eq!(q.reconfirm_remaining_s(secs(100)), Some(200.0));
    assert_eq!(q.remaining_s(secs(100)), Some(180.0));
}

#[test]
fn bootloader_prompt_tail_prevents_clear() {
    let p = profile_of(BOOTLOADER_PROFILE);
    let mut q = QuietState::default();
    let now = secs(10);
    q.arm(now);
    // 尾行 `=> ` 命中 bootloader_prompts（不用 fallback）→ 不清。
    assert_eq!(q.on_rx_text("=> ", &p, now), QuietTransition::None);
    assert!(q.quiet_active(now), "bootloader 提示不得清除 quiet");
    // prompt_regex 命中 → 清。
    assert_eq!(
        q.on_rx_text("\r\nroot@t:/# ", &p, now),
        QuietTransition::Cleared
    );
    assert!(!q.quiet_active(now));
}

#[test]
fn invalid_bootloader_regex_skipped() {
    // parity-amendments-2026-10-26 #93（B-43 部分）：不合法 regex 照 `_matches_any_bootloader_prompt`
    // 靜默略過（Python 只 `continue`、不 log），其餘樣式照常比對。
    let p = profile_of(INVALID_BOOTLOADER_PROFILE);
    assert_eq!(
        matches_any_bootloader_prompt("U-Boot\r\n=> ", &p.template.bootloader_prompts),
        Some("(?m)^=> $".to_string())
    );
    assert_eq!(
        matches_any_bootloader_prompt("=> ", &["[invalid(".to_string()]),
        None,
        "全部不合法 → 視為未命中"
    );

    // QuietState：合法樣式仍擋下解除；prompt_regex 照常解除。
    let mut q = QuietState::default();
    let now = secs(10);
    q.arm(now);
    assert_eq!(q.on_rx_text("=> ", &p, now), QuietTransition::None);
    assert!(q.quiet_active(now));
    assert_eq!(
        q.on_rx_text("\r\nroot@t:/# ", &p, now),
        QuietTransition::Cleared
    );

    // SessionCore：RX 路徑不 panic、不產生告警效果，quiet 維持啟用。
    let mut h = CoreHarness::new(INVALID_BOOTLOADER_PROFILE);
    h.to_ready();
    h.rx(BANNER.as_bytes());
    let effects = h.rx(b"=> ");
    assert!(
        !effects.iter().any(|e| matches!(e, sw_core::session_core::Effect::Warn(_))),
        "Python 不記錄 invalid bootloader regex"
    );
    assert!(h.fence.with(|f| f.quiet_active));
    assert_eq!(
        pget(&h.public(), "boot_quiet_remaining_s"),
        PyValue::Float(180.0)
    );
}

#[test]
fn reconfirm_exhausts_after_300s_ready_unconfirmed() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    h.rx(BANNER.as_bytes()); // 武裝 quiet 與 Ready Reconfirm
    h.advance(Duration::from_secs(300)); // 未經 nonce probe 再確認
    let r = h.rpc(SessionRequest::Submit(agent_submit("ls"))).unwrap();
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(false)));
    assert_eq!(
        r.get("error_code"),
        Some(&PyValue::from("READY_UNCONFIRMED"))
    );
    assert_eq!(
        r.get("hint"),
        Some(&PyValue::from(
            "READY 已逾 300s／5 次未能經 nonce probe 再確認（可能卡在 bootloader）；請 session self-test 取分類後 interactive-open 處理"
        ))
    );
    assert_eq!(
        r.get("recommended_action"),
        Some(&PyValue::from("self_test"))
    );
    assert!(r.get("session").is_some(), "回應應含 session");
    assert!(
        r.get("retry_after_s").is_none(),
        "耗盡後不得再回 retry_after_s"
    );
}

#[test]
fn reconfirm_exhausts_after_5_attempts() {
    let mut q = QuietState::default();
    q.arm(secs(0));
    q.attempts = 5; // self-test probe 失敗 5 次
    let _ = q.expire(secs(1), false);
    assert!(q.failed, "attempts=5 必須標 failed");
}

#[test]
fn execute_time_gate_has_retry_after_sc03() {
    // 命令已排隊（hold 命令佔住 worker）後 banner 到達：出列時應被 quiet 閘擋下。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    let hold = h.submit_with("sleep 60", |r| r.timeout_s = 120.0);
    h.wait_running(&hold);
    let queued = h.submit_ok("ls");
    h.inject_rx(BANNER.as_bytes());
    // Python 基線：hold 若逾時，`_recover_after_failure`（quiet 中不送救援鍵）→ `_transition_to_attached`
    // → `_on_detached` 以 FLUSHED_BY_RECOVERY 終結佇列，ls 永遠走不到 execute-time gate。故改以 prompt 回來
    // 讓 hold 正常完成：prompt 只清 TX 靜默維度、reconfirm pending 保留（#162），ls 出列時仍被 gate 擋下。
    h.inject_rx(b"root@t:/# ");
    let _ = h.wait_done(&hold);
    let done = h.wait_done(&queued);
    assert_eq!(
        done.get("error_code"),
        Some(&PyValue::from("AUTOBOOT_QUIET"))
    );
    let tx = String::from_utf8_lossy(&h.dev.take_tx()).into_owned();
    assert!(
        !tx.lines().any(|l| l.trim() == "ls"),
        "OpRunner 不得為被擋下的命令寫出 TX：{tx:?}"
    );
    // command.get 不含 retry（REC）；直接 execute 回應含 retry_after_s（SC-03）。
    assert!(h.command_get(&queued).get("retry_after_s").is_none());
    let direct = h.request(SessionRequest::Submit(agent_submit("ls")));
    assert_eq!(pget(&direct, "error_code"), PyValue::from("AUTOBOOT_QUIET"));
    assert!(matches!(pget(&direct, "retry_after_s"), PyValue::Float(_)));
}

#[test]
fn quiet_blocks_login_probe_zero_tx() {
    // Python `attach_session`：READY 不 probe（`_attach_state_result` → ok:true），ATTACHED 才經
    // `_probe_existing_bridge` 的 quiet 單點 gate（#130 Finding 2）合成 PROMPT_UNAVAILABLE。兩態皆零 TX。
    fn wait_quiet(h: &ActorRig) {
        wait_until("banner 已 arm quiet", || {
            pget(&h.get_state(), "boot_quiet_remaining_s") != PyValue::Null
        });
    }

    // READY：不 probe、不以合成碼覆寫 READY 的 last_error（#162）。
    let h = ActorRig::new(SHELL_PROFILE).ready();
    h.inject_rx(BANNER.as_bytes());
    wait_quiet(&h);
    let before = h.dev.write_calls();
    let resp = h.request(SessionRequest::SessionAttach);
    assert_eq!(pget(&resp, "ok"), PyValue::Bool(true));
    assert_eq!(pget(&h.get_state(), "last_error"), PyValue::Null);
    assert_eq!(h.dev.write_calls(), before, "quiet 中不得送出任何 TX");

    // ATTACHED（nonce 未回 → READY_NONCE_TIMEOUT）：quiet 中觸發 attach → LoginPlan 不啟動、PROMPT_UNAVAILABLE。
    let h = ActorRig::new(SHELL_PROFILE);
    h.dev.on_tx_reply(b"\n", b"\r\nroot@t:/# ");
    let h = h.attach();
    h.wait_state("ATTACHED");
    h.inject_rx(BANNER.as_bytes());
    wait_quiet(&h);
    let before = h.dev.write_calls();
    let resp = h.request(SessionRequest::SessionAttach); // quiet 中觸發 attach
    assert_eq!(
        pget(&resp, "error_code"),
        PyValue::from("SESSION_NOT_READY")
    );
    assert_eq!(
        pget(&resp, "last_error"),
        PyValue::from("PROMPT_UNAVAILABLE")
    );
    assert_eq!(
        h.dev.write_calls(),
        before,
        "quiet 中 login probe 不得送出任何 TX"
    );
}

/// reboot 命令 TX 的結算結果（TxWriter 每個 job 都送出 `UartTxCompleted`，與 `TxReport` 同一結算點）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RebootTx {
    /// `Completed(n≥1)`。
    Completed,
    /// `Unknown`（結果不明）。
    Unknown,
    /// `NotSubmitted`（Frozen／StaleEpoch／Cancelled／Quiet 拒絕：confirmed 0、非 unknown）。
    NotSubmitted,
}

const REBOOT_COMMANDS: [&str; 5] = [
    "reboot",
    "echo b > /proc/sysrq-trigger",
    "systemctl reboot",
    "shutdown -r now",
    "/sbin/reboot",
];

/// sans-IO（parity-amendments-2026-10-26 #55）：reboot 命令出列（`StartOp`）後，先斷言 TX 結算前未 arm，
/// 再以 `UartTxCompleted` 結算該命令的 TX。命令執行路徑（OpRunner）屬 Task 14，故於 SessionCore 層驗證。
fn reboot_case(cmd: &str, tx: RebootTx) -> CoreHarness {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let started = h.start_foreground_command(cmd);
    assert!(
        !h.fence.with(|f| f.quiet_active),
        "{cmd}：出列後、TxReport 前不得 arm quiet"
    );
    assert_eq!(
        pget(&h.public(), "boot_quiet_remaining_s"),
        PyValue::Null,
        "{cmd}"
    );
    let (confirmed_bytes, unknown) = match tx {
        RebootTx::Completed => (cmd.len() + 1, false),
        RebootTx::Unknown => (0, true),
        RebootTx::NotSubmitted => (0, false),
    };
    let epoch = h.epoch();
    h.feed(ControlEvent::UartTxCompleted {
        epoch,
        op_id: started.op_id,
        confirmed_bytes,
        unknown,
    });
    h
}

fn assert_reboot_armed(h: &mut CoreHarness, cmd: &str, tx: RebootTx) {
    assert!(
        h.fence.with(|f| f.quiet_active),
        "{cmd}／{tx:?}：TX 結算後 fence quiet_active 應為 true"
    );
    assert_eq!(
        pget(&h.public(), "boot_quiet_remaining_s"),
        PyValue::Float(180.0),
        "{cmd}／{tx:?}"
    );
    assert_eq!(
        pget(&h.public(), "ready_reconfirm_pending"),
        PyValue::Bool(true),
        "{cmd}／{tx:?}"
    );
    let r = h.rpc(SessionRequest::Submit(agent_submit("ls"))).unwrap();
    assert_eq!(
        r.get("error_code"),
        Some(&PyValue::from("AUTOBOOT_QUIET")),
        "{cmd}／{tx:?}"
    );
    assert_eq!(
        r.get("retry_after_s"),
        Some(&PyValue::Float(180.0)),
        "{cmd}／{tx:?}"
    );
}

#[test]
fn reboot_command_arms_quiet_at_dequeue() {
    // 舊名保留（L1 鎖）；語意依 parity-amendments-2026-10-26 #55 修正：出列時不 arm，TX 已提交後才 arm。
    for cmd in REBOOT_COMMANDS {
        let mut h = reboot_case(cmd, RebootTx::Completed);
        assert_reboot_armed(&mut h, cmd, RebootTx::Completed);
    }
}

#[test]
fn reboot_command_arms_quiet_after_tx_submitted() {
    for cmd in REBOOT_COMMANDS {
        for tx in [RebootTx::Completed, RebootTx::Unknown] {
            let mut h = reboot_case(cmd, tx);
            assert_reboot_armed(&mut h, cmd, tx);
        }
    }
    // 非 reboot 命令的 TX 結算不 arm。
    for cmd in ["rebootx", "echo b", "shutdown -h now"] {
        let h = reboot_case(cmd, RebootTx::Completed);
        assert!(!h.fence.with(|f| f.quiet_active), "{cmd}");
        assert_eq!(
            pget(&h.public(), "boot_quiet_remaining_s"),
            PyValue::Null,
            "{cmd}"
        );
    }
}

#[test]
fn reboot_not_submitted_does_not_arm_quiet() {
    for cmd in REBOOT_COMMANDS {
        let mut h = reboot_case(cmd, RebootTx::NotSubmitted);
        assert!(!h.fence.with(|f| f.quiet_active), "{cmd}");
        let s = h.public();
        assert_eq!(pget(&s, "boot_quiet_remaining_s"), PyValue::Null, "{cmd}");
        assert_eq!(pget(&s, "ready_reconfirm_pending"), PyValue::Bool(false), "{cmd}");
        assert_eq!(pget(&s, "state"), PyValue::from("READY"), "{cmd}：不得進 RECOVERING");
        let r = h.rpc(SessionRequest::Submit(agent_submit("ls"))).unwrap();
        assert_ne!(
            r.get("error_code"),
            Some(&PyValue::from("AUTOBOOT_QUIET")),
            "{cmd}"
        );
        assert!(r.get("retry_after_s").is_none(), "{cmd}");
    }
}

#[test]
fn is_reboot_command_negative() {
    assert!(!is_reboot_command("rebootx"));
    assert!(!is_reboot_command("echo b"));
    assert!(!is_reboot_command("shutdown -h now"));
    assert!(is_reboot_command("reboot"));
    assert!(is_reboot_command("systemctl reboot"));
}

#[test]
fn probe_ready_sends_lf_and_matches_whole_window() {
    let p = profile_of(SHELL_PROFILE);
    let rig = LoginRig::new();
    // 過期的 prompt 位於 clear 之前，不得讓 probe 誤判成功。
    let now = rig.clock.mono_ns();
    rig.rx.append(b"stale\r\nroot@t:/# ", now, 1, 0);
    let out = rig.run(Dev::Shell, |io| probe_ready(io, &p));
    assert_eq!(out, LoginOutcome::Ready);
    let sent = rig.sent();
    assert_eq!(sent[0].bytes, b"\n".to_vec());
    assert_eq!(sent[0].class, TxClass::LoginProbe);
    assert_eq!(sent[0].source, "system");
    assert!(sent.iter().any(|s| {
        s.class == TxClass::LoginProbe
            && String::from_utf8_lossy(&s.bytes).contains("echo __READY__ab12cd34")
    }));
}

#[test]
fn ensure_ready_login_sequence() {
    let p = profile_of(LOGIN_PROFILE);
    let rig = LoginRig::new();
    let a = auth(Some("root"), Some("s3cret"));
    let env = FakeEnv::default();
    let out = rig.run(Dev::Login, |io| ensure_ready(io, &p, &a, &env));
    assert_eq!(out, LoginOutcome::Ready);
    let sent = rig.sent();
    // WAL 可見的 TX 只有 `\n`、user、nonce 命令；secret 以 log=false 送出。
    let logged: Vec<String> = sent
        .iter()
        .filter(|s| s.log)
        .map(|s| String::from_utf8_lossy(&s.bytes).into_owned())
        .collect();
    assert_eq!(
        logged.len(),
        3,
        "WAL TX 應只含 LF、user、nonce 命令：{logged:?}"
    );
    assert_eq!(logged[0], "\n");
    assert_eq!(logged[1].trim(), "root");
    assert!(logged[2].contains("__READY__ab12cd34"));
    let secret = sent
        .iter()
        .find(|s| String::from_utf8_lossy(&s.bytes).contains("s3cret"))
        .expect("應送出 secret");
    assert!(!secret.log, "secret 不得寫入 WAL");
    assert!(!logged.iter().any(|l| l.contains("s3cret")));
}

#[test]
fn prompt_timeout_codes_by_platform() {
    assert_eq!(prompt_timeout_error("shell"), "SHELL_PROMPT_TIMEOUT");
    assert_eq!(prompt_timeout_error("prpl"), "PRPL_PROMPT_TIMEOUT");
    assert_eq!(prompt_timeout_error("passthrough"), "PRPL_PROMPT_TIMEOUT");
    assert_eq!(prompt_timeout_error("bcm"), "BCM_PROMPT_TIMEOUT");
}

#[test]
fn rx_flood_reclassifies() {
    let p = profile_of(SHELL_PROFILE);
    let rig = LoginRig::new();
    rig.flood(20_000);
    let now = rig.clock.mono_ns();
    assert!(
        rig.rx.rx_stats(now).0 >= 20_000,
        "前置條件：10 s 內 RX ≥ 20000 B"
    );
    // 靜默裝置 → PROMPT_UNAVAILABLE，且 RX 洪水 → 改判 RX_FLOOD。
    let out = rig.run(Dev::Silent, |io| probe_ready(io, &p));
    assert_eq!(out, LoginOutcome::NotReady("RX_FLOOD".to_string()));
}

#[test]
fn flood_masking_exact_set() {
    // 五碼（login_fsm.py `_FLOOD_MASKABLE_ERRORS` 逐字）；POST_LOGIN_CMD_TIMEOUT 於 2.1 不會產生，只驗集合。
    assert_eq!(
        FLOOD_MASKABLE_ERRORS,
        [
            "PROMPT_UNAVAILABLE",
            "READY_NONCE_TIMEOUT",
            "READY_PROMPT_TIMEOUT",
            "POST_LOGIN_CMD_TIMEOUT",
            "LOGIN_PROMPT_TIMEOUT",
        ]
    );
    let shell_p = profile_of(SHELL_PROFILE);
    let anchored_p = profile_of(ANCHORED_PROMPT_PROFILE);
    let login_p = profile_of(LOGIN_PROFILE);
    let env_login = profile_of(LOGIN_ENV_PROFILE);
    let env_missing = FakeEnv::default();
    let a = auth(Some("root"), Some("s3cret"));

    // 可遮蔽碼：在 RX 洪水（10 s 內 ≥ 20000 B）下一律改判 RX_FLOOD。
    let flooded = |build: &dyn Fn(&LoginRig) -> LoginOutcome| {
        let rig = LoginRig::new();
        rig.flood(20_000);
        build(&rig)
    };
    assert_eq!(
        flooded(&|rig| rig.run(Dev::Silent, |io| probe_ready(io, &shell_p))),
        LoginOutcome::NotReady("RX_FLOOD".to_string()),
        "PROMPT_UNAVAILABLE"
    );
    assert_eq!(
        flooded(&|rig| rig.run(Dev::NonceSilent, |io| probe_ready(io, &shell_p))),
        LoginOutcome::NotReady("RX_FLOOD".to_string()),
        "READY_NONCE_TIMEOUT"
    );
    assert_eq!(
        flooded(&|rig| rig.run(Dev::PromptNoNonce, |io| probe_ready(io, &anchored_p))),
        LoginOutcome::NotReady("RX_FLOOD".to_string()),
        "READY_PROMPT_TIMEOUT"
    );
    assert_eq!(
        outcome_code(&flooded(&|rig| {
            rig.run(Dev::Silent, |io| {
                ensure_ready(io, &env_login, &a, &env_missing)
            })
        })),
        "RX_FLOOD",
        "LOGIN_PROMPT_TIMEOUT"
    );

    // 不可遮蔽碼：同樣的洪水條件下仍維持原碼。
    assert_eq!(
        outcome_code(&flooded(
            &|rig| rig.run(Dev::LoginPrompt, |io| probe_ready(io, &login_p))
        )),
        "LOGIN_REQUIRED"
    );
    // X3：USER_ENV_MISSING 對外不可達（`_maybe_login` 的 err 被後續等待覆寫）；user 缺＋pass_env 宣告時
    // Python 等到 login prompt 後回 LOGIN_USER_REQUIRED（不可遮蔽碼）。
    assert_eq!(
        outcome_code(&flooded(&|rig| {
            rig.run(Dev::LoginPrompt, |io| {
                ensure_ready(io, &env_login, &auth(None, None), &env_missing)
            })
        })),
        "LOGIN_USER_REQUIRED"
    );
    for code in ["LOGIN_REQUIRED", "USER_ENV_MISSING", "SHELL_PROMPT_TIMEOUT"] {
        assert!(
            !FLOOD_MASKABLE_ERRORS.contains(&code),
            "{code} 不得列入可遮蔽集合"
        );
    }
    assert_eq!(prompt_timeout_error("shell"), "SHELL_PROMPT_TIMEOUT");
}

#[test]
fn login_failure_code_table() {
    // (a) SessionAttach 可見的列：ActorRig 實機路徑。
    // Python `attach_session` 在 ATTACHED 分支會經 `_probe_existing_bridge` 重新 probe，故 FakeDevice 的一次性
    // 回應（`on_tx_reply`）於 SessionAttach 前重新佈署（`rearm`）；持續性比對（`on_tx_match`）只佈署一次（`setup`）。
    // P7 Task 5 起 ATTACHED＋prompt 類失敗會由 1 s tick 自動重探（Python `reconcile_readiness`），自動 probe 可能先吃掉
    // 一次性回應；故對 "\n" 的回應改為持續性比對（每次 probe 皆回同一內容），結果不受自動／手動 probe 交錯影響。
    // LOGIN_PROMPT_TIMEOUT 列：Python 的 attach 路徑 `ensure_ready` 失敗會關 bridge 回 DETACHED，故改為先以
    // 未解析帳密停 ATTACHED（CREDENTIALS_UNRESOLVED），補 env 後由 SessionAttach 的既有 bridge 再探觸發
    // `ensure_ready` → LOGIN_PROMPT_TIMEOUT（停 ATTACHED）。
    struct Row {
        code: &'static str,
        yaml: &'static str,
        setup: fn(&ActorRig),
        rearm: fn(&ActorRig),
        env_after_attach: bool,
    }
    fn nothing(_: &ActorRig) {}
    let rows = [
        Row {
            code: "LOGIN_REQUIRED",
            yaml: LOGIN_PROFILE,
            setup: |rig: &ActorRig| {
                rig.dev
                    .on_tx_match("^$", Box::new(|_: &[u8]| b"\r\nlogin: ".to_vec()))
            },
            rearm: nothing,
            env_after_attach: false,
        },
        Row {
            code: "READY_NONCE_TIMEOUT",
            yaml: SHELL_PROFILE,
            setup: |rig: &ActorRig| {
                rig.dev
                    .on_tx_match("^$", Box::new(|_: &[u8]| b"\r\nroot@t:/# ".to_vec()))
            },
            rearm: nothing,
            env_after_attach: false,
        },
        Row {
            code: "READY_PROMPT_TIMEOUT",
            yaml: ANCHORED_PROMPT_PROFILE,
            setup: |rig: &ActorRig| {
                rig.dev.on_tx_match(
                    r"__READY__[0-9a-f]+",
                    Box::new(|line: &[u8]| {
                        let text = String::from_utf8_lossy(line).into_owned();
                        let token = text
                            .split("__READY__")
                            .nth(1)
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        format!("__READY__{token}\r\n").into_bytes()
                    }),
                );
                rig.dev
                    .on_tx_match("^$", Box::new(|_: &[u8]| b"\r\nroot@t:/# ".to_vec()));
            },
            rearm: nothing,
            env_after_attach: false,
        },
        Row {
            code: "LOGIN_PROMPT_TIMEOUT",
            yaml: LOGIN_ENV_PROFILE,
            setup: nothing,
            rearm: nothing,
            env_after_attach: true,
        },
    ];
    for row in rows {
        let code = row.code;
        let rig = ActorRig::new(row.yaml);
        (row.setup)(&rig);
        (row.rearm)(&rig);
        let rig = rig.attach();
        rig.wait_state("ATTACHED");
        if row.env_after_attach {
            rig.set_env("SW_T_U", "root");
            rig.set_env("SW_T_P", "s3cret");
        }
        let _ = rig.dev.take_tx();
        (row.rearm)(&rig);
        let resp = rig.request(SessionRequest::SessionAttach);
        assert_eq!(
            pget(&resp, "error_code"),
            PyValue::from("SESSION_NOT_READY"),
            "{code}"
        );
        assert_eq!(pget(&resp, "last_error"), PyValue::from(code), "{code}");
        assert_eq!(
            pget(&resp, "last_error_detail"),
            pget(&rig.get_state(), "last_error_detail"),
            "{code}：last_error_detail 應與 session 內同名欄位一致"
        );
        assert_eq!(pget(&rig.get_state(), "state"), PyValue::from("ATTACHED"), "{code}");
    }

    // (b) 只能於 env／帳密層判定的列：ensure_ready 的失敗碼（函式層；斷言值為 Python 基線實測）。
    // - X3：USER_ENV_MISSING 對外不可達——user_env 缺＋pass_env 宣告時，等到 login prompt 後回 LOGIN_USER_REQUIRED。
    // - user 缺且未宣告 pass_env：`needs_login` 為假，Python 回 `<PLATFORM>_PROMPT_TIMEOUT`（shell → SHELL_PROMPT_TIMEOUT）。
    // - PASS_ENV_REQUIRED／PASS_ENV_MISSING 需裝置先出現 password prompt（`Dev::Login`）。
    let env_missing = FakeEnv::default();
    let env_pass_only = FakeEnv::default();
    env_pass_only
        .vars
        .lock()
        .unwrap()
        .insert("SW_T_P".into(), "pw".into());
    let fn_rows: [(&str, &str, SessionAuth, &dyn SysEnv, Dev); 4] = [
        (
            "LOGIN_USER_REQUIRED",
            LOGIN_ENV_PROFILE,
            auth(None, None),
            &env_pass_only,
            Dev::LoginPrompt,
        ),
        (
            "PASS_ENV_REQUIRED",
            LOGIN_PROFILE,
            auth(Some("root"), None),
            &env_missing,
            Dev::Login,
        ),
        (
            "PASS_ENV_MISSING",
            LOGIN_ENV_PROFILE,
            auth(Some("root"), None),
            &env_missing,
            Dev::Login,
        ),
        (
            "SHELL_PROMPT_TIMEOUT",
            LOGIN_PROFILE,
            auth(None, Some("pw")),
            &env_missing,
            Dev::LoginPrompt,
        ),
    ];
    for (code, yaml, a, env, dev) in fn_rows {
        let p = profile_of(yaml);
        let rig = LoginRig::new();
        let out = rig.run(dev, |io| ensure_ready(io, &p, &a, env));
        assert_eq!(outcome_code(&out), code);
        assert_ne!(outcome_code(&out), "USER_ENV_MISSING", "X3：不可達");
    }

    // (c) probe／ensure 的裝置端失敗碼（函式層，與 (a) 相同的分類規則）。
    let login_p = profile_of(LOGIN_PROFILE);
    let shell_p = profile_of(SHELL_PROFILE);
    let anchored_p = profile_of(ANCHORED_PROMPT_PROFILE);
    let rig = LoginRig::new();
    let out = rig.run(Dev::LoginPrompt, |io| probe_ready(io, &login_p));
    assert_eq!(outcome_code(&out), "LOGIN_REQUIRED");
    let rig = LoginRig::new();
    let out = rig.run(Dev::NonceSilent, |io| probe_ready(io, &shell_p));
    assert_eq!(outcome_code(&out), "READY_NONCE_TIMEOUT");
    let rig = LoginRig::new();
    let out = rig.run(Dev::PromptNoNonce, |io| probe_ready(io, &anchored_p));
    assert_eq!(outcome_code(&out), "READY_PROMPT_TIMEOUT");
    // 整窗比對（SES-16.6-05 KEEP）：非錨定 prompt 會被 probe 先前收到的 prompt 滿足 → Ready（Python 實測）。
    let rig = LoginRig::new();
    let out = rig.run(Dev::PromptNoNonce, |io| probe_ready(io, &shell_p));
    assert_eq!(out, LoginOutcome::Ready);
    let env_login = profile_of(LOGIN_ENV_PROFILE);
    let rig = LoginRig::new();
    let a = auth(Some("root"), Some("s3cret"));
    let out = rig.run(Dev::Silent, |io| {
        ensure_ready(io, &env_login, &a, &env_pass_only)
    });
    assert_eq!(outcome_code(&out), "LOGIN_PROMPT_TIMEOUT");
}

#[test]
fn login_error_detail_carries_rx_tail() {
    // 命中 LOGIN_FSM_DETAIL_ERRORS（READY_NONCE_TIMEOUT）：detail 為失敗當下 RX tail（ANSI 去除）。
    let rig = ActorRig::new(SHELL_PROFILE);
    rig.dev
        .on_tx_reply(b"\n", b"\x1b[31mBOOT-NOISE\x1b[0m\r\nroot@t:/# ");
    let rig = rig.attach();
    rig.wait_state("ATTACHED");
    let s = rig.get_state();
    let code = pget(&s, "last_error");
    let code = code.as_str().unwrap_or("").to_string();
    assert!(
        LOGIN_FSM_DETAIL_ERRORS.contains(&code.as_str()),
        "前置：{code}"
    );
    let detail = pget(&s, "last_error_detail");
    let detail = detail.as_str().expect("detail 應為字串").to_string();
    assert!(detail.contains("BOOT-NOISE"));
    assert!(!detail.contains('\u{1b}'), "detail 不得含 ANSI 控制碼");

    // 非表列碼（PROMPT_UNAVAILABLE）且自 attach 起零 RX：detail 為分收發方向的提示（Python `never_rx_hint`），
    // last_error 不變。
    let silent = ActorRig::new(SHELL_PROFILE).attach();
    silent.wait_state("ATTACHED");
    let s2 = silent.get_state();
    assert_eq!(pget(&s2, "last_error"), PyValue::from("PROMPT_UNAVAILABLE"));
    assert_eq!(
        pget(&s2, "last_error_detail"),
        PyValue::from(sw_core::transport_stall::never_rx_hint(Some(REAL_PATH)))
    );

    // probe 期間有 RX（但沒有 prompt）：不是「從未收到 RX」，detail 維持 null。
    let noisy = ActorRig::new(SHELL_PROFILE);
    noisy.dev.on_tx_reply(b"\n", b"\r\n");
    let noisy = noisy.attach();
    noisy.wait_state("ATTACHED");
    let s3 = noisy.get_state();
    assert_eq!(pget(&s3, "last_error"), PyValue::from("PROMPT_UNAVAILABLE"));
    assert_eq!(pget(&s3, "last_error_detail"), PyValue::Null);
}

#[test]
fn p287_refused_probe_does_not_add_never_rx_detail() {
    use sw_core::login_fsm::LoginAbort;

    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.attach_device();
    let effects = h.bridge_ok();
    let (epoch, fsm_gen) = effects
        .iter()
        .find_map(|effect| match effect {
            Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
            _ => None,
        })
        .expect("attach 應已建立 login run");

    // Aborted 表示 probe TX 在寫入前遭取消或拒絕；TX 與 raw RX 都必須為零。
    assert_eq!(h.fake_device.write_calls(), 0);
    assert_eq!(h.fake_device.tx_len(), 0);
    assert_eq!(h.rx.total_bytes(), 0);
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Aborted(LoginAbort::Cancelled),
        after_rx_seq: None,
    });

    let state = h.public();
    assert_eq!(pget(&state, "state"), PyValue::from("ATTACHED"));
    assert_eq!(pget(&state, "last_error"), PyValue::from("PROMPT_UNAVAILABLE"));
    assert_eq!(pget(&state, "last_error_detail"), PyValue::Null);
    assert_eq!(h.fake_device.write_calls(), 0);
    assert_eq!(h.fake_device.tx_len(), 0);
}

#[test]
fn p287_rx_then_success_clears_never_rx_detail() {
    let rig = ActorRig::new(SHELL_PROFILE).attach();
    rig.wait_state("ATTACHED");
    let failed = rig.get_state();
    assert_eq!(pget(&failed, "last_error"), PyValue::from("PROMPT_UNAVAILABLE"));
    assert!(pget(&failed, "last_error_detail").as_str().is_some());

    // 清除先前 probe 的 TX 緩衝，避免替身把舊換行當成新 probe；之後以真 actor 再探回 READY。
    let _ = rig.dev.take_tx();
    install_shell_replies(&rig.dev);
    let _ = rig.request(SessionRequest::SessionAttach);
    rig.wait_state("READY");

    let recovered = rig.get_state();
    assert_eq!(pget(&recovered, "last_error"), PyValue::Null);
    assert_eq!(pget(&recovered, "last_error_detail"), PyValue::Null);
}

#[test]
fn disk_full_blocks_login_probe_but_not_agent_cmd() {
    // Review Focus 3：WAL 寫入持續失敗 → 登入 probe 被 fence（WalUnhealthy）拒絕，agent 命令仍照常寫出。
    // Python `attach_session` 只在 ATTACHED 分支 probe（READY 回 `_attach_state_result`、不 probe），
    // 故 probe 案例以 ATTACHED（nonce 未回）session 驗證；agent 命令案例以 READY session 驗證。
    fn make_unhealthy(h: &ActorRig) {
        h.fail_wal_writes(PalError::io(28, "No space left on device"));
        h.inject_rx(b"noise\r\n"); // RX WAL 寫入失敗 → WAL unhealthy
        wait_until("WAL 寫入失敗", || h.wal_write_failures() > 0);
    }
    let a = ActorRig::new(SHELL_PROFILE);
    a.dev.on_tx_reply(b"\n", b"\r\nroot@t:/# ");
    let a = a.attach();
    a.wait_state("ATTACHED");
    make_unhealthy(&a);
    let before = a.dev.write_calls();
    let last_error_before = pget(&a.get_state(), "last_error");
    // 審查 F16（Python 基線）：系統 TX 在 WAL 不健康時於寫前拋 `WalUnavailableError`，`_login_tx_refused` 為假
    // → 例外穿出 attach_session：RPC `EXCEPTION`（message＝`str(exc)`），state 與 last_error 不變。
    // （舊斷言 `last_error == PROMPT_UNAVAILABLE` 與 Python 衝突。）
    let resp = a
        .request_async(SessionRequest::SessionAttach)
        .recv_timeout(Duration::from_secs(10))
        .expect("SessionAttach 回覆");
    assert_eq!(
        a.dev.write_calls(),
        before,
        "unhealthy WAL 下 probe 不得寫出"
    );
    let err = resp.expect_err("WAL 不健康時再探應以例外回覆");
    assert_eq!(err.message, "tx incomplete: not_submitted 0/1 WAL_UNHEALTHY");
    let state = a.get_state();
    assert_eq!(pget(&state, "state"), PyValue::from("ATTACHED"));
    assert_eq!(pget(&state, "last_error"), last_error_before);

    let h = ActorRig::new(SHELL_PROFILE).ready();
    make_unhealthy(&h);
    h.dev.on_tx_reply(b"echo x", b"x\r\nroot@t:/# ");
    let id = h.submit_ok("echo x");
    h.wait_done(&id);
    let tx = String::from_utf8_lossy(&h.dev.take_tx()).into_owned();
    assert!(tx.contains("echo x"), "agent 命令仍應寫出：{tx:?}");
}

#[test]
fn passthrough_no_ready_probe_no_tx() {
    let p = profile_of(OTHERS_PASSTHROUGH_PROFILE);
    // 函式層：passthrough 不進登入 FSM。
    let (plan, last_error) = choose_login_plan(
        &p,
        false,
        (SessionAuth::default(), resolution("not_configured")),
        false,
    );
    assert!(matches!(plan, LoginPlan::None));
    assert_eq!(last_error, None);
    // 實機路徑：attach → ATTACHED、無 last_error、零 TX。
    let h = ActorRig::new(OTHERS_PASSTHROUGH_PROFILE).attach();
    h.wait_state("ATTACHED");
    let s = h.get_state();
    assert_eq!(pget(&s, "last_error"), PyValue::Null);
    assert_eq!(h.dev.write_calls(), 0);
}

#[test]
fn uboot_template_no_probe_quiet_ready() {
    let h = ActorRig::new(UBOOT_PASSTHROUGH_PROFILE).attach();
    h.wait_state("ATTACHED");
    assert_eq!(
        h.dev.write_calls(),
        0,
        "passthrough 不送 LF、不送 nonce 探針"
    );
    h.advance(Duration::from_secs(30)); // 無 RX 推進 30 s
    h.wait_state("READY");
    assert_eq!(h.dev.write_calls(), 0, "升 READY 全程零 TX");
}

#[test]
fn passthrough_banner_does_not_arm_quiet() {
    let h = ActorRig::new(PASSTHROUGH_PROFILE).attach();
    h.wait_state("ATTACHED");
    h.inject_rx(BANNER.as_bytes());
    let s = h.get_state();
    assert_eq!(
        pget(&s, "boot_quiet_remaining_s"),
        PyValue::Null,
        "passthrough 不得 arm quiet"
    );
    assert_eq!(pget(&s, "ready_reconfirm_pending"), PyValue::Bool(false));
    // 同一 RX 只重設 passthrough 安靜視窗（30 s 自最後一次 RX 起算）。
    h.advance(Duration::from_secs(20));
    h.inject_rx(b"x");
    h.advance(Duration::from_secs(20));
    assert_eq!(pget(&h.get_state(), "state"), PyValue::from("ATTACHED"));
    h.advance(Duration::from_secs(11));
    h.wait_state("READY");
}

/// P7 Task 3 退役 Slice 2.1 能力閘（08 §0.6 退役清單；取代 06 T13 `unsupported_profile_no_auto_tx`）：
/// `post_login_cmd: sh` 的 brcm-template 走完整 bcm 登入到 READY，不再寫 `slice-2.1 不支援` 告警。
#[test]
fn post_login_cmd_profile_logs_in() {
    let h = ActorRig::new(BRCM_POST_LOGIN_ENV_PROFILE);
    h.set_env("SW_T_U", "admin");
    h.set_env("SW_T_P", "pw");
    h.dev.on_tx_reply(b"\n", b"\r\nlogin: ");
    h.dev.on_tx_reply(b"admin", b"\r\nPassword: ");
    h.dev.on_tx_reply(b"pw", b"\r\nCM> ");
    h.dev.on_tx_reply(b"sh", b"\r\nroot@t:/# ");
    answer_nonce(&h.dev);
    let h = h.attach();
    h.wait_state("READY");
    assert!(h.dev.write_calls() > 0);
    assert!(
        h.stderr_lines()
            .iter()
            .all(|l| !l.contains("slice-2.1 不支援")),
        "{:?}",
        h.stderr_lines()
    );
    // 審查 fa847c7（Opus #7）：完整 bcm 登入的 TX 依序為 "\n"、帳號、secret、post_login_cmd、nonce probe。
    let tx = String::from_utf8_lossy(&h.dev.take_tx()).into_owned();
    let mut at = 0;
    for piece in ["\n", "admin\n", "pw\n", "sh\n", "echo __READY__"] {
        let found = tx[at..]
            .find(piece)
            .unwrap_or_else(|| panic!("TX 缺 {piece:?}（之後）：{tx:?}"));
        at += found + piece.len();
    }
    let wal = h.wal_tx_payloads();
    assert!(wal.iter().all(|p| p != b"pw\n"), "secret 不得進 WAL");
    assert!(wal.iter().any(|p| p == b"sh\n"), "post_login_cmd 記 WAL");
}

#[test]
fn post_login_cmd_without_shell_prompt_does_not_reach_ready() {
    // 對照：不回應 `sh` 時 Python `_finalize_ready` → POST_LOGIN_CMD_TIMEOUT（ensure_ready 失敗 → 關 bridge、DETACHED）。
    let h = ActorRig::new(BRCM_POST_LOGIN_ENV_PROFILE);
    h.set_env("SW_T_U", "admin");
    h.set_env("SW_T_P", "pw");
    h.dev.on_tx_reply(b"\n", b"\r\nlogin: ");
    h.dev.on_tx_reply(b"admin", b"\r\nPassword: ");
    h.dev.on_tx_reply(b"pw", b"\r\nCM> ");
    let h = h.attach();
    h.wait_state("ATTACHED");
    let tx_before_state_check = h.dev.tx_len();
    let state = h.get_state();
    assert_eq!(pget(&state, "last_error"), PyValue::from("POST_LOGIN_CMD_TIMEOUT"));
    assert_eq!(pget(&state, "bridge_generation"), PyValue::from(1));
    assert_eq!(pget(&state, "reprobe_attempts"), PyValue::from(0));
    assert_eq!(pget(&state, "next_reprobe_at"), PyValue::Null);
    assert_eq!(h.dev.open_count(), 1, "readiness timeout 保留原開啟 handle");
    assert_eq!(h.dev.close_count(), 0, "readiness timeout 不排空 bridge");
    assert_eq!(h.dev.tx_len(), tx_before_state_check, "讀取失敗狀態不得觸發額外 UART TX");
}

#[test]
fn parse_env_file_rules() {
    let m = parse_env_file("export A='x'\n# c\nB = \"y\"\n=z\nC\n");
    assert_eq!(m.len(), 2, "{m:?}");
    assert_eq!(m["A"], "x");
    assert_eq!(m["B"], "y");
}

#[test]
fn auth_reasons() {
    let env = FakeEnv::default();
    let shell = profile_of(SHELL_PROFILE);
    let cred = profile_of(CRED_PROFILE);
    let login_env = profile_of(LOGIN_ENV_PROFILE);

    // 未宣告 → not_configured。
    let none_read = |_: &str| -> Option<std::io::Result<String>> { None };
    let (_, r) = resolve_session_auth(&shell, &env, &none_read);
    assert_eq!(r.reason, "not_configured");
    assert_eq!(r.env_file_path, None);

    // env_file 缺 → env_file_missing。
    let (_, r) = resolve_session_auth(&cred, &env, &none_read);
    assert_eq!(r.reason, "env_file_missing");

    // 不可讀 → env_file_unreadable。
    let unreadable = |_: &str| -> Option<std::io::Result<String>> {
        Some(Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "denied",
        )))
    };
    let (_, r) = resolve_session_auth(&cred, &env, &unreadable);
    assert_eq!(r.reason, "env_file_unreadable");

    // 檔在但缺 key → key_absent。
    let other_only =
        |_: &str| -> Option<std::io::Result<String>> { Some(Ok("OTHER=1\n".to_string())) };
    let (_, r) = resolve_session_auth(&cred, &env, &other_only);
    assert_eq!(r.reason, "key_absent");

    // env 有值 → ok。
    let env_ok = FakeEnv::default();
    env_ok
        .vars
        .lock()
        .unwrap()
        .insert("SW_T_U".into(), "root".into());
    env_ok
        .vars
        .lock()
        .unwrap()
        .insert("SW_T_P".into(), "pw".into());
    let (a, r) = resolve_session_auth(&login_env, &env_ok, &none_read);
    assert_eq!(r.reason, "ok");
    assert_eq!(a.username.as_deref(), Some("root"));
    assert!(!credentials_declared_but_unresolved(&login_env, &r));
}

#[test]
fn attach_and_recover_reset_credentials_warned() {
    let h = ActorRig::new(CRED_PROFILE).attach();
    h.wait_state("ATTACHED");
    let warned = |h: &ActorRig| {
        h.stderr_lines()
            .iter()
            .filter(|l| l.contains("帳密解析未完成"))
            .count()
    };
    assert_eq!(warned(&h), 1);
    // 仍未補齊：再次 attach 失敗時再告警一次。
    let _ = h.request(SessionRequest::SessionAttach);
    assert_eq!(warned(&h), 2);
    // 補上 env 與 env 檔後 attach → 重新解析並登入成功。
    h.set_env("SW_T_U", "root");
    h.set_env("SW_T_P", "pw");
    h.set_env_file("/nonexistent/s21.env", "SW_T_U=root\nSW_T_P=pw\n");
    h.dev.on_tx_reply(b"\n", b"\r\nlogin: ");
    h.dev.on_tx_reply(b"root", b"\r\nPassword: ");
    h.dev.on_tx_reply(b"pw", b"\r\nroot@t:/# ");
    answer_nonce(&h.dev);
    let _ = h.request(SessionRequest::SessionAttach);
    h.wait_state("READY");
}

#[test]
fn valid_completion_regex_rules() {
    assert!(valid_completion_regex(None));
    assert!(!valid_completion_regex(Some(&PyValue::from(""))));
    let long = "a".repeat(1025);
    assert!(!valid_completion_regex(Some(&PyValue::from(long.as_str()))));
    assert!(!valid_completion_regex(Some(&PyValue::from("(?"))));
    assert!(!valid_completion_regex(Some(&PyValue::from("x*"))));
    assert!(valid_completion_regex(Some(&PyValue::from("END$"))));
}

// ---------------------------------------------------------------------------
// 補充：常數與介面形狀（Produces 凍結）
// ---------------------------------------------------------------------------

#[test]
fn produced_constants_are_frozen() {
    assert_eq!(
        BOOT_BANNER_PATTERNS,
        ["U-Boot", "Hit any key to stop autoboot", "CFE version "]
    );
    assert_eq!(
        FLOOD_MASKABLE_ERRORS,
        [
            "PROMPT_UNAVAILABLE",
            "READY_NONCE_TIMEOUT",
            "READY_PROMPT_TIMEOUT",
            "POST_LOGIN_CMD_TIMEOUT",
            "LOGIN_PROMPT_TIMEOUT",
        ]
    );
    assert_eq!(LOGIN_FSM_DETAIL_ERRORS.len(), 12);
    assert!(detect_boot_banner("xx U-Boot 2024"));
}

// ---------------------------------------------------------------------------
// P7 擴充（08 Task 4，parity-amendments-2026-10-26 #49，B:B-33）——紅燈先行：
// 行為由 P7 Task 4／Task 7 實作；在此之前失敗應為 `not implemented: …`（執行期 panic）。
// ---------------------------------------------------------------------------

const CONSOLE_UNLOCK_PROFILE: &str = "profiles:\n  c:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    console_unlock_env: SW_T_UNLOCK\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: c, act_no: 1, alias: c+1, device_by_id: /s/by-id/usb-A}\n";

/// console unlock profile 的 quiet arm 不使在途 unlock run 失效：Python `_update_boot_quiet_locked`
/// 不遞增 `login_gen`（`session_manager.py:597-598`），run 結束仍套用結果。Rust 端 arm 會遞增 core 的
/// `fsm_gen`（08 Task 4 Step 3），故 `active_login` 必須以 run 自身的 `(epoch, fsm_gen)` 比對。
#[test]
fn console_unlock_arm_mid_login_finish_applied() {
    let mut h = CoreHarness::new(CONSOLE_UNLOCK_PROFILE);
    // 審查 9e6895d（Opus #3）：未設 unlock env 時 Python 回 CREDENTIALS_UNRESOLVED、不起登入
    // （`session_manager.py:1727`），紅燈須落在 Task 4／7 行為而非 setup。
    h.set_env("SW_T_UNLOCK", "k");
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    let effs = h.bridge_ok();
    let (epoch, run_gen) = effs
        .iter()
        .find_map(|e| match e {
            Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
            _ => None,
        })
        .expect("console unlock profile 開 bridge 後應啟動 login run");

    // 在途 unlock run 期間收到 boot banner → quiet arm（console unlock 只遞增 fsm_gen、不推 floor、不擋 probe）。
    h.rx(b"\r\nU-Boot 2024.01 (Jan 01)\r\n");
    assert_eq!(h.public()["boot_quiet_remaining_s"], PyValue::Float(180.0));
    assert!(h.core.generations().fsm_gen > run_gen, "arm 應遞增 core fsm_gen（run 的世代已非現值）");

    // run 以自身世代回報 Ready → 必須套用（與 Python 不遞增 login_gen 同結果）。
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: run_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert_eq!(h.core.state(), SessionState::Ready, "在途 unlock run 的 LoginFinished 不得因 quiet arm 被丟棄");
}

// ---------------------------------------------------------------------------
// 審查 60b3dd5／P7 承接：帳密只在 Python 會解析處解析（`session_manager.py:4717-4742`、`:4465-4466`）
// ——boot quiet 時不讀 env_file，因而不多寫 `env_file 不存在` WARNING。（!require_login 經 YAML 不可達：
// `config.py:171` 的 `login_regex or 預設` 使非 passthrough 恆 require_login。）
// ---------------------------------------------------------------------------

struct OneYamlFs(String);

impl sw_proto::config_types::ProfileFs for OneYamlFs {
    fn flavor(&self) -> sw_proto::pypath::PathFlavor {
        sw_proto::pypath::PathFlavor::Posix
    }
    fn is_dir(&self, p: &str) -> bool {
        p == "/fake/profiles"
    }
    fn list_dir(&self, _p: &str) -> Result<Vec<String>, sw_proto::pycompat::PyOsError> {
        Ok(vec!["profiles.yaml".to_string()])
    }
    fn read_bytes(&self, _p: &str) -> Result<Vec<u8>, sw_proto::pycompat::PyOsError> {
        Ok(self.0.clone().into_bytes())
    }
    fn expanduser(&self, p: &str) -> String {
        p.to_string()
    }
}

/// `CoreHarness` 換上計數 env_file 讀取的 core（其餘 deps 沿用 harness 的同一組）。
fn harness_counting_env_reads(yaml: &str) -> (CoreHarness, Arc<AtomicU64>) {
    let mut h = CoreHarness::new(yaml);
    let profile =
        sw_proto::config_types::load_profiles("/fake/profiles", &OneYamlFs(yaml.to_string()))
            .expect("profile")
            .profiles
            .remove(0);
    let reads = Arc::new(AtomicU64::new(0));
    let counter = Arc::clone(&reads);
    let deps = sw_core::session_core::CoreDeps {
        fence: h.fence.clone(),
        registry: h.reg.clone(),
        wal: h.wal.clone(),
        rx: h.rx.clone(),
        epochs: h.epochs.clone(),
        wall_iso: Arc::new(|| "wall-rig".to_string()),
        rng: Arc::new(|buf: &mut [u8]| buf.iter_mut().for_each(|b| *b = 0)),
        env: h.env.clone(),
        read_env_file: Arc::new(move |_p: &str| -> Option<std::io::Result<String>> {
            counter.fetch_add(1, Ordering::SeqCst);
            None
        }),
        input_epoch_pub: Arc::new(AtomicU64::new(0)),
        bg_index: sw_core::capture::BackgroundIndex::new(),
        unconfirmed_closes: h.unconfirmed.clone(),
    };
    h.core = sw_core::session_core::SessionCore::new(profile, "yaml-target", deps);
    (h, reads)
}

const LOGIN_ENV_FILE_PROFILE: &str = "profiles:\n  c:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    login_regex: '(?m)login: $'\n    user_env: SW_T_U\n    pass_env: SW_T_P\n    env_file: /nonexistent/s21.env\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: c, act_no: 1, alias: c+1, device_by_id: /s/by-id/usb-A}\n";

/// 第一個 `StartLogin` 的計畫種類（`LoginPlan` 不 derive `Debug`／`PartialEq`）。
fn start_login_plan(effs: &[Effect]) -> Option<&'static str> {
    effs.iter().find_map(|e| match e {
        Effect::StartLogin { plan, .. } => Some(match plan {
            LoginPlan::Probe => "Probe",
            LoginPlan::EnsureReady { .. } => "EnsureReady",
            LoginPlan::VerifyUnlockedConsole { .. } => "VerifyUnlockedConsole",
            LoginPlan::None => "None",
            LoginPlan::CredentialsUnresolved { .. } => "CredentialsUnresolved",
        }),
        _ => None,
    })
}

#[test]
fn attach_during_boot_quiet_does_not_resolve_credentials() {
    // Python：boot_quiet 時直接合成 PROMPT_UNAVAILABLE，`resolve_session_auth` 不被呼叫。
    let (mut h, reads) = harness_counting_env_reads(LOGIN_ENV_FILE_PROFILE);
    let far: Mono = h.clock.mono_ns() + 100_000_000_000;
    h.core.set_boot_quiet_until_for_test(far);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    let effs = h.bridge_ok();
    assert_eq!(start_login_plan(&effs), None);
    assert_eq!(
        h.public()["last_error"],
        PyValue::from("PROMPT_UNAVAILABLE")
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0, "boot quiet 時不得解析帳密");
}

/// 審查 60b3dd5：login run 部分寫出／結果不明（`Aborted(TxIncomplete)`）不是 quiet 撤銷。Python 的
/// `TxIncompleteError` 非 `_login_tx_refused` 時穿出 `_attach_by_id` 的 `except Exception`（`session_manager.py:4873-4909`）：
/// 關 bridge、`DETACHED`、`last_error="ATTACH_FAILED:TxIncompleteError"`；不得標成 `PROMPT_UNAVAILABLE` 保橋。
#[test]
fn attach_login_tx_incomplete_detaches_attach_failed() {
    use sw_core::login_fsm::LoginAbort;
    let mut h = CoreHarness::new(LOGIN_ENV_PROFILE);
    h.set_env("SW_T_U", "root");
    h.set_env("SW_T_P", "pw");
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    h.bridge_ok();
    let epoch = h.epoch();
    let fsm_gen = h.core.generations().fsm_gen;
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Aborted(LoginAbort::TxIncomplete),
        after_rx_seq: None,
    });
    let (stop_epoch, stop) = h.pending_stop();
    h.receipt(stop_epoch, stop).feed();
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(
        h.public()["last_error"],
        PyValue::from("ATTACH_FAILED:TxIncompleteError")
    );
}

// ---------------------------------------------------------------------------
// 審查 F16（0a187c1）：登入 TX 失敗依 Python `_login_tx_refused` 分流——只有 quiet 與 stale_login_gen 收斂為
// `PROMPT_UNAVAILABLE`；其餘照 Python 例外上拋（attach → DETACHED＋`ATTACH_FAILED:<ExcType>`）。
// ---------------------------------------------------------------------------

fn report_of(outcome: TxOutcome, reject: Option<sw_core::tx_writer::FenceReject>) -> TxReport {
    TxReport {
        op_id: OpId(0),
        epoch: 0,
        result: TxResult {
            outcome,
            error: None,
        },
        wal: None,
        reject,
    }
}

#[test]
fn attach_settles_attached_after_quiet_revokes_probe() {
    // P5-T20 黑箱揭露（審查 F15 同一缺陷）：開機 banner 在 attach probe 進行中抵達 → quiet arm 遞增 core fsm_gen，
    // probe 後續 TX 由 fence 以 FsmMismatch（stale_login_gen）撤銷。該 run 自己的結果照 Python `_attach_by_id` 套用：
    // 撤銷 → `PROMPT_UNAVAILABLE`、立即落定 ATTACHED（quiet 計時中）；probe 在 banner 前已完整取得 nonce → READY
    // （`confirm_ready` 清 quiet）。合併時依 Python 更正：原版本以下一個 Tick 收尾、舊世代 Ready 也停 ATTACHED。
    use sw_core::session_core::{Effect, SessionState};
    for stale in [
        LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        LoginOutcome::Ready,
    ] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.feed(ControlEvent::DeviceAttached {
            by_id: DEVICE_BY_ID.into(),
            real_path: REAL_PATH.into(),
        });
        let effects = h.bridge_ok();
        let probe_gen = effects
            .iter()
            .find_map(|e| match e {
                Effect::StartLogin {
                    fsm_gen,
                    plan: LoginPlan::Probe,
                    ..
                } => Some(*fsm_gen),
                _ => None,
            })
            .expect("attach 應啟動 probe 登入");
        assert_eq!(h.core.state(), SessionState::Attaching);
        h.rx(BANNER.as_bytes()); // quiet arm（fsm_gen 遞增）
        assert_ne!(h.core.generations().fsm_gen, probe_gen);
        let epoch = h.epoch();
        h.feed(ControlEvent::LoginFinished {
            epoch,
            fsm_gen: probe_gen,
            result: stale.clone(),
            after_rx_seq: None,
        });
        // OD-35（2026-10-28）：P5 F15 的 Ready 子案期望「READY＋confirm_ready 清 quiet」被已核准 SC-30 取代（非削弱）——
        // 會擋 probe 的 quiet arm 當下即取消 run 並收斂 ATTACHED＋PROMPT_UNAVAILABLE；banner 之前已取得、但
        // 尚未套用的 Ready 不得推 READY、不得解除 #162 gate。兩個子案現皆落 ATTACHED、quiet 計時中。
        let s = h.public();
        assert_eq!(pget(&s, "state"), PyValue::from("ATTACHED"), "{stale:?}");
        assert_eq!(pget(&s, "last_error"), PyValue::from("PROMPT_UNAVAILABLE"));
        assert_eq!(pget(&s, "last_error_detail"), PyValue::Null);
        assert!(pget(&s, "boot_quiet_remaining_s") != PyValue::Null);
        assert_eq!(pget(&s, "ready_reconfirm_pending"), PyValue::Bool(true), "{stale:?}");
    }
}

#[test]
fn login_tx_failure_classified_like_login_tx_refused() {
    use sw_core::login_fsm::{classify_login_tx_failure, TxFail};
    use sw_core::tx_writer::FenceReject;
    for reject in [FenceReject::Quiet, FenceReject::ReconfirmPending, FenceReject::FsmMismatch] {
        assert_eq!(
            classify_login_tx_failure(&report_of(TxOutcome::NotSubmitted, Some(reject)), 1),
            TxFail::Refused,
            "{reject:?}"
        );
    }
    let raised = |r: TxReport, n: usize| match classify_login_tx_failure(&r, n) {
        TxFail::Raised { exc, message } => (exc, message),
        other => panic!("應上拋，實際 {other:?}"),
    };
    assert_eq!(
        raised(report_of(TxOutcome::NotSubmitted, Some(FenceReject::WalUnhealthy)), 1),
        ("WalUnavailableError", "tx incomplete: not_submitted 0/1 WAL_UNHEALTHY".to_string())
    );
    assert_eq!(
        raised(report_of(TxOutcome::NotSubmitted, Some(FenceReject::Frozen)), 1),
        ("TxIncompleteError", "tx incomplete: not_submitted 0/1 draining".to_string())
    );
    assert_eq!(
        raised(report_of(TxOutcome::NotSubmitted, Some(FenceReject::StaleEpoch)), 1),
        ("TxIncompleteError", "tx incomplete: not_submitted 0/1 stale_generation".to_string())
    );
    assert_eq!(raised(report_of(TxOutcome::Unknown { confirmed: 0 }, None), 1).0, "TxUnknownError");
    // 部分寫出：Python outcome 字面值為 `completed`（不是 `partial`）。
    assert_eq!(
        raised(report_of(TxOutcome::Completed(2), None), 8),
        ("TxIncompleteError", "tx incomplete: completed 2/8 None".to_string())
    );
}

#[test]
fn attach_login_tx_unknown_detaches_attach_failed() {
    // Python：attach thread 的 probe TX 結果不明（TxUnknownError）→ 外層 except：DETACHED、`ATTACH_FAILED:TxUnknownError`、關 bridge。
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    let effs = h.bridge_ok();
    let fsm_gen = effs
        .iter()
        .find_map(|e| match e {
            sw_core::session_core::Effect::StartLogin { fsm_gen, .. } => Some(*fsm_gen),
            _ => None,
        })
        .expect("StartLogin");
    let effs = h.feed(ControlEvent::LoginFinished {
        epoch: h.epoch(),
        fsm_gen,
        result: LoginOutcome::Raised {
            exc: "TxUnknownError".into(),
            message: "tx incomplete: unknown 0/1 None".into(),
        },
        after_rx_seq: None,
    });
    let (ep, stop) = effs
        .iter()
        .find_map(|e| match e {
            sw_core::session_core::Effect::BeginDrain { epoch, stop_id, .. } => Some((*epoch, *stop_id)),
            _ => None,
        })
        .expect("應 drain 關 bridge");
    h.feed(ControlEvent::WorkerStopped(receipt(ep, stop.0)));
    assert_eq!(h.core.state(), sw_core::session_core::SessionState::Detached);
    assert_eq!(pget(&h.public(), "last_error"), PyValue::from("ATTACH_FAILED:TxUnknownError"));
}

#[test]
fn attach_stale_result_not_from_quiet_still_ignored() {
    // 對照：不屬現行 attach run 的世代（run 已被取代）仍丟棄，維持 T11 語意。
    use sw_core::session_core::SessionState;
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: REAL_PATH.into(),
    });
    h.bridge_ok();
    let epoch = h.epoch();
    let gen = h.core.generations().fsm_gen;
    let fx = h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen: gen.wrapping_sub(1),
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    });
    assert!(fx.is_empty());
    h.advance(Duration::from_secs(2));
    assert_eq!(h.core.state(), SessionState::Attaching);
}

