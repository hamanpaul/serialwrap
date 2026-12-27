//! 0.5.3 整包審查（core 份）FR-core-1～3 與「佇列只在 READY 註冊」通則（BC-47）的情況表。
//!
//! - C1：每個已受理的 `session recover`／`session attach` 恰好回覆一次；`login_run` 只在真的有登入工作時存在。登入 run
//!   結束時不論狀態為何都要取走 run 並回覆所有等待者；自動重探結束後 session 已不是 ATTACHED 就直接回覆現況，不再起
//!   一次 probe（FR-core-1）。
//!
//! 回覆通道一律自建、容量 8：重複回覆會留在通道裡，才數得出「恰好一次」（harness 的 `rpc_deferred` 容量 1，第二個
//! 回覆會被 `try_send` 丟掉）。
#![cfg(feature = "test-fakes")]
mod support;

use std::time::Duration;

use crossbeam_channel::{bounded, Receiver};
use support::*;
use sw_core::login_fsm::{LoginAbort, LoginOutcome};
use sw_core::mailbox::ControlEvent;
use sw_core::session_core::{Effect, SessionRequest, SessionState};
use sw_core::tx_writer::FenceReject;
use sw_pal::traits::Clock;
use sw_proto::pycompat::PyErr;
use sw_proto::pyjson::{PyDict, PyValue};

const PRPL_PROFILE: &str = "profiles:\n  r:\n    platform: prpl\n    prompt_regex: '(?m)^root@prplOS:.*# '\n    timeout_s: 2.0\n    bootloader_prompts: ['^=> $']\ntargets:\n  - {com: COM0, profile: r, act_no: 1, alias: r+1, device_by_id: /s/by-id/usb-A}\n";

type ReplyRx = Receiver<Result<PyDict, PyErr>>;

fn start_login(effs: &[Effect]) -> Option<(u64, u64)> {
    effs.iter().find_map(|e| match e {
        Effect::StartLogin { epoch, fsm_gen, .. } => Some((*epoch, *fsm_gen)),
        _ => None,
    })
}

/// 推進 FakeClock 並收集每秒 Tick 的效果。
fn advance_collect(h: &mut CoreHarness, secs: u64) -> Vec<Effect> {
    let mut all = Vec::new();
    for _ in 0..secs {
        all.extend(h.advance(Duration::from_secs(1)));
    }
    all
}

/// 送出 RPC；回覆通道容量 8，重複回覆會留在通道裡。
fn request(h: &mut CoreHarness, req: SessionRequest) -> (ReplyRx, Vec<Effect>) {
    let (tx, rx) = bounded(8);
    let effects = h.feed(ControlEvent::Request { req, reply: tx });
    (rx, effects)
}

fn drain(rx: &ReplyRx) -> Vec<Result<PyDict, PyErr>> {
    rx.try_iter().collect()
}

/// reader 的順序：先寫共享視窗（`RxShared`），再投遞 data lane（harness 的 `rx()` 只投遞 data lane）。
fn feed_rx(h: &mut CoreHarness, bytes: &[u8]) -> Vec<Effect> {
    let now = h.clock.mono_ns();
    let epoch = h.epoch();
    h.rx.append(bytes, now, epoch, 9_000);
    h.rx(bytes)
}

fn finish_login(h: &mut CoreHarness, run: (u64, u64), result: LoginOutcome) -> Vec<Effect> {
    h.feed(ControlEvent::LoginFinished {
        epoch: run.0,
        fsm_gen: run.1,
        result,
        after_rx_seq: None,
    })
}

fn recover() -> SessionRequest {
    SessionRequest::Recover {
        timeout_s: 5.0,
        force: false,
    }
}

// ---------------------------------------------------------------------------
// C1：自動重探在途時加入的手動請求
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Join {
    Attach,
    Recover,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AutoEnd {
    Ready,
    NotReady,
    Failed,
    /// 例外（`Raised`）：自動重探轉 `REPROBE_FAILED:<型別>`。
    Raised,
    /// quiet／新世代撤銷（`Aborted(Refused)`）。
    Revoked,
}

const JOINS: [Join; 3] = [Join::Attach, Join::Recover, Join::Both];
const ENDS: [AutoEnd; 5] = [
    AutoEnd::Ready,
    AutoEnd::NotReady,
    AutoEnd::Failed,
    AutoEnd::Raised,
    AutoEnd::Revoked,
];

fn auto_outcome(end: AutoEnd) -> LoginOutcome {
    match end {
        AutoEnd::Ready => LoginOutcome::Ready,
        AutoEnd::NotReady => LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        AutoEnd::Failed => LoginOutcome::Failed("PROMPT_UNAVAILABLE".into()),
        AutoEnd::Raised => LoginOutcome::Raised {
            exc: "RuntimeError".into(),
            message: "probe 例外".into(),
        },
        AutoEnd::Revoked => LoginOutcome::Aborted(LoginAbort::Refused(FenceReject::FsmMismatch)),
    }
}

struct Joined {
    h: CoreHarness,
    waiters: Vec<(&'static str, ReplyRx)>,
    ctx: String,
    /// 自動重探結束時 session 已不是 ATTACHED、卻又起了 probe 的那個狀態。
    extra_probe: Option<SessionState>,
}

/// ATTACHED＋`PROMPT_UNAVAILABLE`、RX 靜默 3 秒後自動重探起跑；在途時依 `join` 加入手動請求，再以 `end` 結束自動重探。
/// 之後若起了手動 probe（session 仍是 ATTACHED），一律以 `NotReady` 結束，最多 3 輪；結束時不得還有新的登入工作。
fn joined_auto_reprobe(join: Join, end: AutoEnd) -> Joined {
    let ctx = format!("join={join:?} end={end:?}");
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    let fx = advance_collect(&mut h, 4);
    let auto = start_login(&fx).unwrap_or_else(|| panic!("{ctx}：自動重探應起跑"));
    let mut waiters = Vec::new();
    if matches!(join, Join::Attach | Join::Both) {
        let (rx, fx) = request(&mut h, SessionRequest::SessionAttach);
        assert!(
            start_login(&fx).is_none(),
            "{ctx}：自動重探在途，attach 先等待"
        );
        assert!(rx.is_empty(), "{ctx}：attach 不得在自動重探結束前回覆");
        waiters.push(("attach", rx));
    }
    if matches!(join, Join::Recover | Join::Both) {
        let (rx, fx) = request(&mut h, recover());
        assert!(
            start_login(&fx).is_none(),
            "{ctx}：自動重探在途，recover 先等待"
        );
        assert!(rx.is_empty(), "{ctx}：recover 不得在自動重探結束前回覆");
        waiters.push(("recover", rx));
    }
    let mut fx = finish_login(&mut h, auto, auto_outcome(end));
    // 自動重探結束後 session 已不是 ATTACHED 卻又起了 probe：先記下，回覆與 `login_run` 檢查完再斷言（紅燈先呈現症狀）。
    let extra_probe = (h.core.state() != SessionState::Attached && start_login(&fx).is_some())
        .then(|| h.core.state());
    for _ in 0..3 {
        let Some(run) = start_login(&fx) else {
            break;
        };
        fx = finish_login(
            &mut h,
            run,
            LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        );
    }
    assert!(
        start_login(&fx).is_none(),
        "{ctx}：手動 probe 結束後不得再起登入工作"
    );
    Joined {
        h,
        waiters,
        ctx,
        extra_probe,
    }
}

/// 逐格執行情況矩陣，收集每一格的失敗訊息後一次報告（紅燈輸出列出全部失敗格，不停在第一格）。
fn for_each_cell(name: &str, cell: impl Fn(Join, AutoEnd)) {
    let mut failed = Vec::new();
    let mut total = 0;
    for join in JOINS {
        for end in ENDS {
            total += 1;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cell(join, end)));
            if let Err(payload) = result {
                let message = payload
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_default();
                failed.push(format!("  join={join:?} end={end:?}：{message}"));
            }
        }
    }
    assert!(
        failed.is_empty(),
        "{name}：{}／{total} 格失敗\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// 每個等待者恰好回覆一次，且 `login_run` 為假。
fn assert_replied_once(joined: &Joined) {
    let ctx = &joined.ctx;
    for (name, rx) in &joined.waiters {
        let got = drain(rx);
        assert_eq!(
            got.len(),
            1,
            "{ctx}：{name} 應恰好回覆一次，實得 {} 次（state={:?}）",
            got.len(),
            joined.h.core.state()
        );
    }
    assert!(
        !joined.h.core.convergence_probe().login_run,
        "{ctx}：沒有登入工作時 login_run 必須為假（state={:?}）",
        joined.h.core.state()
    );
    assert_eq!(
        joined.extra_probe, None,
        "{ctx}：自動重探結束後 session 已不是 ATTACHED，不得再起 probe"
    );
}

#[test]
fn c1_auto_reprobe_joiners_replied_once_and_no_residual_run() {
    for_each_cell("C1 等待者恰好回覆一次", |join, end| {
        let joined = joined_auto_reprobe(join, end);
        assert_replied_once(&joined);
        // 之後不得多出任何回覆。
        for (name, rx) in &joined.waiters {
            assert!(rx.is_empty(), "{}：{name} 多出回覆", joined.ctx);
        }
    });
}

#[test]
fn c1_after_joined_auto_reprobe_self_test_is_usable() {
    for_each_cell("C1 收斂後 self-test 可用", |join, end| {
        let mut joined = joined_auto_reprobe(join, end);
        let ctx = joined.ctx.clone();
        let (rx, fx) = request(
            &mut joined.h,
            SessionRequest::SelfTest {
                timeout_s: 5.0,
                strict_human_lock: false,
            },
        );
        let got = drain(&rx);
        let busy = got.iter().any(|r| {
            r.as_ref()
                .ok()
                .and_then(|d| d.get("classification"))
                .and_then(PyValue::as_str)
                == Some("SESSION_BUSY")
        });
        assert!(
            !busy,
            "{ctx}：self-test 不得回 SESSION_BUSY（state={:?} login_run={}）",
            joined.h.core.state(),
            joined.h.core.convergence_probe().login_run
        );
        let started = fx.iter().any(|e| matches!(e, Effect::StartOp { .. }));
        assert!(
            started || !got.is_empty(),
            "{ctx}：self-test 應起 probe 或直接回覆"
        );
    });
}

/// READY 時以一筆命令逾時轉 ATTACHED＋`PROMPT_TIMEOUT`（FR-core-1 的後續順序）；ATTACHED 時不動。
fn prompt_timeout_if_ready(h: &mut CoreHarness) {
    if h.core.state() != SessionState::Ready {
        return;
    }
    let started = h.start_foreground_command("echo hi");
    let epoch = h.epoch();
    h.feed(ControlEvent::OpFinished {
        op_id: started.op_id,
        epoch,
        outcome: sw_core::op_runner::OpOutcome::PromptTimeout {
            stdout: String::new(),
            last_rx_wal_seq: None,
        },
        after_rx_seq: None,
    });
    assert_eq!(h.core.state(), SessionState::Attached);
    assert_eq!(h.public()["last_error"], PyValue::from("PROMPT_TIMEOUT"));
}

/// 收斂後（READY 者先以命令逾時轉 ATTACHED）RX 尾行變成 `=> `：BC-37 L4 立即再鎖定，`--allow-attached` 的救援 lease
/// 可開（BC-38 R10）。FR-core-1 的殘留 run 讓兩者都失效。
#[test]
fn c1_after_joined_auto_reprobe_rescue_lease_opens() {
    for_each_cell("C1 收斂後救援 lease 可開", |join, end| {
        let mut joined = joined_auto_reprobe(join, end);
        let ctx = joined.ctx.clone();
        let h = &mut joined.h;
        prompt_timeout_if_ready(h);
        feed_rx(h, b"\r\n=> ");
        assert_eq!(
            h.public()["last_error"],
            PyValue::from("BOOTLOADER_STUCK"),
            "{ctx}：尾行是 bootloader 尾行時應立即再鎖定（L4）"
        );
        let (rx, _) = request(
            h,
            SessionRequest::InteractiveOpen {
                owner: "agent:c1".into(),
                timeout_s: 30.0,
                command: String::new(),
                allow_attached: true,
            },
        );
        let got = drain(&rx);
        assert_eq!(got.len(), 1, "{ctx}：interactive_open 應同步回覆");
        let resp = got[0].as_ref().expect("interactive_open 不應是例外");
        assert_eq!(
            resp.get("ok"),
            Some(&PyValue::Bool(true)),
            "{ctx}：救援 lease 應可開（state={:?}）：{resp:?}",
            h.core.state()
        );
    });
}

/// FR-core-1 的後續：自動重探以 READY 結束後，命令逾時轉 ATTACHED＋`PROMPT_TIMEOUT`，自動重探照常起跑；這時下的 recover
/// 不會掛到已經死掉的 run 上。
#[test]
fn c1_after_ready_auto_reprobe_later_prompt_timeout_reprobes_again() {
    let mut joined = joined_auto_reprobe(Join::Both, AutoEnd::Ready);
    assert_replied_once(&joined);
    let h = &mut joined.h;
    assert_eq!(h.core.state(), SessionState::Ready);
    prompt_timeout_if_ready(h);
    let fx = advance_collect(h, 4);
    let auto = start_login(&fx).expect("ATTACHED＋PROMPT_TIMEOUT 之後自動重探應起跑");
    let (rx, _) = request(h, recover());
    let fx = finish_login(h, auto, LoginOutcome::Ready);
    assert!(start_login(&fx).is_none());
    assert_eq!(drain(&rx).len(), 1, "recover 應恰好回覆一次");
    assert!(!h.core.convergence_probe().login_run);
}

// ---------------------------------------------------------------------------
// C1：其他登入 run 的結束路徑
// ---------------------------------------------------------------------------

/// 手動重探（`Reprobe` run）在途時停止（拔除）：等待者由停止流程回覆一次，晚到的 `LoginFinished` 不再回覆。
#[test]
fn c1_manual_reprobe_in_flight_then_stop_replies_once() {
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_attached(Some("PROMPT_UNAVAILABLE"));
    let epoch = h.epoch();
    let (attach_rx, fx) = request(&mut h, SessionRequest::SessionAttach);
    let manual = start_login(&fx).expect("ATTACHED 的 session attach 起手動 probe");
    let (recover_rx, fx) = request(&mut h, recover());
    assert!(start_login(&fx).is_none(), "第二個請求加入同一個 run");
    h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: sw_core::mailbox::DetachReason::Removed,
    });
    finish_login(&mut h, manual, LoginOutcome::Ready);
    let (stop_epoch, stop_id) = h.pending_stop();
    assert_eq!(stop_epoch, epoch);
    h.receipt(stop_epoch, stop_id).feed();
    assert_eq!(drain(&attach_rx).len(), 1, "attach 恰好回覆一次");
    assert_eq!(drain(&recover_rx).len(), 1, "recover 恰好回覆一次");
    assert!(!h.core.convergence_probe().login_run);
}

/// 初次 attach 的登入 run 結束時 session 已不是 ATTACHING（bind 的 attach 作業逾時把 session 寫成 RECOVERING，#26）：
/// run 仍要取走，`login_run` 不得殘留。
#[test]
fn c1_attach_run_finished_after_state_left_attaching_is_taken() {
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.attach_device();
    let fx = h.bridge_ok();
    let run = start_login(&fx).expect("開埠後起 attach 登入");
    assert_eq!(h.core.state(), SessionState::Attaching);
    let bridge_generation = h.core.generations().bridge_generation;
    let (rx, _) = request(
        &mut h,
        SessionRequest::MarkAttachStalled {
            epoch: Some(bridge_generation),
        },
    );
    assert_eq!(drain(&rx).len(), 1);
    assert_eq!(h.core.state(), SessionState::Recovering);
    finish_login(&mut h, run, LoginOutcome::Ready);
    assert!(
        !h.core.convergence_probe().login_run,
        "登入 run 已結束，login_run 不得殘留"
    );
}

/// reboot 恢復的登入 run 不收等待者；以各種結果結束後 `login_run` 都為假（既有行為的護欄）。
#[test]
fn c1_reboot_recovery_run_never_residual() {
    for result in [
        LoginOutcome::Ready,
        LoginOutcome::NotReady("PROMPT_UNAVAILABLE".into()),
        LoginOutcome::Aborted(LoginAbort::Refused(FenceReject::Quiet)),
    ] {
        let mut h = CoreHarness::new(PRPL_PROFILE);
        h.to_ready();
        let started = h.start_foreground_command("reboot");
        let epoch = h.epoch();
        h.feed(ControlEvent::UartTxCompleted {
            epoch,
            op_id: started.op_id,
            confirmed_bytes: 7,
            unknown: false,
        });
        let mut fx = h.feed(ControlEvent::OpFinished {
            op_id: started.op_id,
            epoch,
            outcome: sw_core::op_runner::OpOutcome::RebootExpected,
            after_rx_seq: None,
        });
        assert_eq!(h.core.state(), SessionState::Recovering);
        fx.extend(h.rx(b"\r\nroot@prplOS:/# "));
        let mut run = start_login(&fx);
        for _ in 0..30 {
            if run.is_some() { break; }
            let fx = h.advance(Duration::from_secs(1));
            if let Some(found) = start_login(&fx) {
                run = Some(found);
                break;
            }
        }
        let run = run.expect("reboot 恢復應起登入 run");
        finish_login(&mut h, run, result.clone());
        assert!(
            !h.core.convergence_probe().login_run,
            "reboot 恢復的 run 結束後不得殘留（result={result:?}）"
        );
    }
}

// ---------------------------------------------------------------------------
// C2：佇列註冊等同於 READY（FR-core-2）
// ---------------------------------------------------------------------------

const LOGIN_CREDENTIALS_PROFILE: &str = "profiles:\n  c:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    login_regex: '(?m)login: $'\n    password_regex: '$^'\n    ready_probe: 'echo __READY__${nonce}'\n    user_env: SW_T_USER\n    pass_env: SW_T_PASS\n    env_file: /nonexistent/i268.env\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: c, act_no: 1, alias: c+1, device_by_id: /s/by-id/usb-A}\n";

const STALE_LINE: &str = "echo stale";

fn session_id(h: &CoreHarness) -> String {
    h.public()["session_id"]
        .as_str()
        .expect("session_id")
        .to_string()
}

fn cmd_id_of(resp: &PyDict) -> String {
    resp.get("cmd_id")
        .and_then(PyValue::as_str)
        .expect("回應含 cmd_id")
        .to_string()
}

fn record_field(h: &CoreHarness, cmd_id: &str, key: &str) -> Option<String> {
    h.reg
        .get(cmd_id)
        .and_then(|rec| rec.get(key).and_then(PyValue::as_str).map(str::to_string))
}

/// 已受理、還在佇列裡（前景槽被占用）的 agent 命令。
fn submit_queued(h: &mut CoreHarness, cmd: &str) -> String {
    let resp = h
        .rpc(SessionRequest::Submit(agent_submit(cmd)))
        .expect("submit 不應是例外");
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    let cmd_id = cmd_id_of(&resp);
    assert_eq!(
        record_field(h, &cmd_id, "status").as_deref(),
        Some("accepted")
    );
    cmd_id
}

fn queue_len(h: &mut CoreHarness) -> i64 {
    h.rpc(SessionRequest::QueueLensForTest).expect("佇列長度")["len"]
        .as_i64()
        .expect("len")
}

/// `StartOp` 帶的 cmd_id（命令 op）；沒有 cmd_id 的 op（self-test、recover）記為空字串。
fn started_cmds(fx: &[Effect]) -> Vec<String> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::StartOp { grant, .. } => Some(grant.cmd_id.clone().unwrap_or_default()),
            _ => None,
        })
        .collect()
}

/// c1、c2 兩個 TCP console：c1 取得 raw ownership，c2 走整行路徑。
fn connect_consoles(h: &mut CoreHarness) {
    use sw_core::human_console::ConsoleTransportKind;
    h.connect_stream_console("c1", ConsoleTransportKind::TcpTelnet);
    h.connect_stream_console("c2", ConsoleTransportKind::TcpTelnet);
}

/// 離開 READY 之後 console 整行的去向。`Rejected`：line 路徑進 arbiter，未註冊而以 `SESSION_NOT_READY` 被拒並記
/// WARNING（C2）。`Dropped`：在進 line 路徑之前就依既有規則丟棄並記 WARNING（停止排空的 SC-31(a) `no_active_epoch`、
/// flash 的 `flash`）。`Deferred`：reboot 恢復的登入 guard 期間由 BC-20 暫存、probe 收尾後才回放（既有規則）。
#[derive(Clone, Copy, Debug)]
enum LineCheck {
    Rejected(&'static str),
    Dropped(&'static str),
    Deferred,
}

/// C2 的共同檢查（離開 READY 之後）：佇列中的命令（若有）恰好結算一次、結束碼為 `code`，佇列清空；console 打的整行
/// 依 `line` 的規則處理，不留下 accepted 紀錄，也不起 op。
fn assert_left_ready(
    h: &mut CoreHarness,
    queued: Option<&str>,
    code: &str,
    line: LineCheck,
    ctx: &str,
) {
    assert_ne!(h.core.state(), SessionState::Ready, "{ctx}：應已離開 READY");
    if let Some(cmd_id) = queued {
        assert_eq!(
            record_field(h, cmd_id, "status").as_deref(),
            Some("error"),
            "{ctx}：佇列中的命令應已結算"
        );
        assert_eq!(
            record_field(h, cmd_id, "error_code").as_deref(),
            Some(code),
            "{ctx}：結束碼"
        );
    }
    assert_eq!(queue_len(h), 0, "{ctx}：佇列應清空");
    let client = match line {
        LineCheck::Rejected(client) => client,
        LineCheck::Dropped(_) | LineCheck::Deferred => "c2",
    };
    let warns_before = h.warns().len();
    let deferred_before = h.core.human_console().deferred_len_for(client);
    let fx = h.input(client, format!("{STALE_LINE}\r").as_bytes());
    assert!(
        started_cmds(&fx).is_empty(),
        "{ctx}：非 READY 的 console 整行不得起 op"
    );
    let accepted: Vec<PyDict> = h
        .reg
        .records_for_test()
        .into_iter()
        .filter(|r| {
            r.get("command").and_then(PyValue::as_str) == Some(STALE_LINE)
                && r.get("status").and_then(PyValue::as_str) == Some("accepted")
        })
        .collect();
    assert!(
        accepted.is_empty(),
        "{ctx}：非 READY 的 console 整行不得被收下：{accepted:?}（state={:?}）",
        h.core.state()
    );
    let new_warns = h.warns()[warns_before..].to_vec();
    match line {
        LineCheck::Rejected(client) => assert!(
            new_warns.iter().any(|w| {
                w.contains("console line 被拒")
                    && w.contains(&format!("client_id={client}"))
                    && w.contains("error_code=SESSION_NOT_READY")
            }),
            "{ctx}：被拒的整行應記 WARNING：{new_warns:?}"
        ),
        LineCheck::Dropped(reason) => assert!(
            new_warns.iter().any(|w| {
                w.contains("console 輸入因上下文失效丟棄")
                    && w.contains("client_id=c2")
                    && w.contains(&format!("reason={reason}"))
            }),
            "{ctx}：丟棄的輸入應記 WARNING：{new_warns:?}"
        ),
        LineCheck::Deferred => assert!(
            h.core.human_console().deferred_len_for(client) > deferred_before,
            "{ctx}：登入 guard 期間的輸入應暫存（BC-20）：{new_warns:?}"
        ),
    }
}

/// 回到 READY 之後：沒有任何舊命令被送出（`fx` 為回到 READY 那一刻的效果）；新命令照常出列；pending 歸零。
fn assert_back_ready_clean(h: &mut CoreHarness, fx: &[Effect], ctx: &str) {
    assert_eq!(h.core.state(), SessionState::Ready, "{ctx}：應回到 READY");
    assert!(
        started_cmds(fx).is_empty(),
        "{ctx}：回到 READY 時不得送出舊命令：{:?}",
        started_cmds(fx)
    );
    assert_eq!(queue_len(h), 0, "{ctx}：回到 READY 時佇列應為空");
    let (resp, fx) = h.rpc_full(SessionRequest::Submit(agent_submit("echo new")));
    let new_id = cmd_id_of(&resp.expect("submit"));
    assert_eq!(
        started_cmds(&fx),
        vec![new_id.clone()],
        "{ctx}：回到 READY 後新命令照常出列"
    );
    let epoch = h.epoch();
    let op_id = fx
        .iter()
        .find_map(|e| match e {
            Effect::StartOp { grant, .. } => Some(grant.op_id),
            _ => None,
        })
        .expect("StartOp");
    h.feed(ControlEvent::OpFinished {
        op_id,
        epoch,
        outcome: sw_core::op_runner::OpOutcome::CommandResult(
            sw_proto::pydict! { "ok" => true, "stdout" => "" },
        ),
        after_rx_seq: None,
    });
    let sid = session_id(h);
    assert_eq!(h.reg.pending(&sid), 0, "{ctx}：pending 應歸零");
}

/// 以 `CommandResult` 結束目前連線上的前景 op。
fn finish_fg(h: &mut CoreHarness, op_id: sw_core::tx_writer::OpId) -> Vec<Effect> {
    let epoch = h.epoch();
    h.feed(ControlEvent::OpFinished {
        op_id,
        epoch,
        outcome: sw_core::op_runner::OpOutcome::CommandResult(
            sw_proto::pydict! { "ok" => true, "stdout" => "" },
        ),
        after_rx_seq: None,
    })
}

fn assert_pending_zero(h: &CoreHarness, ctx: &str) {
    let sid = session_id(h);
    assert_eq!(h.reg.pending(&sid), 0, "{ctx}：pending 應歸零");
}

/// 連線已結束之後回到 READY：沒有開埠在途時由 manager 送 `DeviceAttached`（拔除後插回，或 clear 的 `Reattach` 由 manager
/// 重新解析），開埠成功、登入 READY；回傳回到 READY 那一刻的效果。
fn reattach_to_ready(h: &mut CoreHarness, ctx: &str) -> Vec<Effect> {
    if !h.core.convergence_probe().open_in_flight {
        h.attach_device();
    }
    assert!(
        h.core.convergence_probe().open_in_flight,
        "{ctx}：應有開埠在途（state={:?}）",
        h.core.state()
    );
    h.bridge_ok();
    assert_eq!(h.core.state(), SessionState::Attaching, "{ctx}：開埠後登入");
    let (epoch, fsm_gen) = (h.epoch(), h.core.generations().fsm_gen);
    h.feed(ControlEvent::LoginFinished {
        epoch,
        fsm_gen,
        result: LoginOutcome::Ready,
        after_rx_seq: None,
    })
}

/// `session clear` → 排空回條 → 重新開埠登入 READY；回傳回到 READY 那一刻的效果。
fn clear_and_reattach_to_ready(h: &mut CoreHarness, ctx: &str) -> Vec<Effect> {
    let (rx, _) = request(h, SessionRequest::Clear);
    let (epoch, stop_id) = h.pending_stop();
    h.receipt(epoch, stop_id).feed();
    assert_eq!(drain(&rx).len(), 1, "{ctx}：clear 恰好回覆一次");
    reattach_to_ready(h, ctx)
}

/// ATTACHED 之後以 `session recover`（不帶 `--force`）重探回 READY；回傳回到 READY 那一刻的效果。
fn recover_to_ready(h: &mut CoreHarness, ctx: &str) -> Vec<Effect> {
    let (rx, fx) = request(h, recover());
    let run = start_login(&fx).unwrap_or_else(|| panic!("{ctx}：recover 應起 probe"));
    let fx = finish_login(h, run, LoginOutcome::Ready);
    assert_eq!(drain(&rx).len(), 1, "{ctx}：recover 恰好回覆一次");
    fx
}

/// READY＋c1／c2，開機 banner 後出現 prompt：READY 再確認待決，4 秒後起確認 probe（自動重探 run）。
fn ready_reconfirm_probe(h: &mut CoreHarness, prompt: &[u8]) -> (u64, u64) {
    connect_consoles(h);
    h.rx(b"\r\nU-Boot 2024.04\r\n");
    h.rx(prompt);
    assert_eq!(h.public()["ready_reconfirm_pending"], PyValue::Bool(true));
    let fx = advance_collect(h, 4);
    start_login(&fx).expect("READY＋再確認待決 → 確認 probe")
}

#[derive(Clone, Copy, Debug)]
enum ReconfirmEnd {
    NotReady,
    Failed,
    Raised,
    CredentialsUnresolved,
}

/// FR-core-2：READY 再確認以非 bootloader 的失敗結束（`auto_reprobe_converge` 由 READY 轉 ATTACHED 的四個分支）：之後
/// console 的整行立即被拒，回到 READY 也不會送出。
#[test]
fn c2_ready_reconfirm_failure_unregisters_queue() {
    for end in [
        ReconfirmEnd::NotReady,
        ReconfirmEnd::Failed,
        ReconfirmEnd::Raised,
        ReconfirmEnd::CredentialsUnresolved,
    ] {
        let ctx = format!("再確認 {end:?}");
        let mut h = CoreHarness::new(PRPL_PROFILE);
        h.to_ready();
        let run = ready_reconfirm_probe(&mut h, b"root@prplOS:~# ");
        let result = match end {
            ReconfirmEnd::NotReady => LoginOutcome::NotReady("PRPL_PROMPT_TIMEOUT".into()),
            ReconfirmEnd::Failed => LoginOutcome::Failed("PRPL_PROMPT_TIMEOUT".into()),
            ReconfirmEnd::Raised => LoginOutcome::Raised {
                exc: "RuntimeError".into(),
                message: "probe 例外".into(),
            },
            ReconfirmEnd::CredentialsUnresolved => LoginOutcome::CredentialsUnresolved {
                reason: "missing".into(),
                env_file: String::new(),
            },
        };
        finish_login(&mut h, run, result);
        assert_eq!(h.core.state(), SessionState::Attached, "{ctx}");
        assert_left_ready(
            &mut h,
            None,
            "FLUSHED_BY_RECOVERY",
            LineCheck::Rejected("c2"),
            &ctx,
        );
        let fx = recover_to_ready(&mut h, &ctx);
        assert_back_ready_clean(&mut h, &fx, &ctx);
    }
}

/// READY 再確認起跑時帳密已解析不到（`start_auto_reprobe` 的 CredentialsUnresolved 分支，由 READY 轉 ATTACHED）。
#[test]
fn c2_ready_reconfirm_credentials_unresolved_at_start_unregisters_queue() {
    let ctx = "再確認起跑時帳密失效";
    let mut h = CoreHarness::new(LOGIN_CREDENTIALS_PROFILE);
    h.set_env("SW_T_USER", "root");
    h.set_env("SW_T_PASS", "pw");
    h.to_ready();
    connect_consoles(&mut h);
    h.env.vars.lock().unwrap_or_else(|e| e.into_inner()).clear();
    h.rx(b"\r\nU-Boot 2024.04\r\n");
    h.rx(b"root@t:~# ");
    assert_eq!(h.public()["ready_reconfirm_pending"], PyValue::Bool(true));
    let fx = advance_collect(&mut h, 4);
    assert!(start_login(&fx).is_none(), "{ctx}：帳密失效不起 probe");
    assert_eq!(
        h.public()["last_error"],
        PyValue::from("CREDENTIALS_UNRESOLVED")
    );
    assert_left_ready(
        &mut h,
        None,
        "FLUSHED_BY_RECOVERY",
        LineCheck::Rejected("c2"),
        ctx,
    );
}

/// 原本就會沖刷的路徑：前景命令逾時轉 ATTACHED（`transition_to_attached`）、op 執行緒 panic（issue 419）、reboot 命令
/// 轉 RECOVERING、human reboot 轉 ATTACHED 開 human lease。佇列中的命令照舊以 `FLUSHED_BY_RECOVERY` 結束。
#[test]
fn c2_command_outcomes_leaving_ready_flush_once() {
    use sw_core::op_runner::OpOutcome;
    for (name, outcome) in [
        (
            "PromptTimeout",
            OpOutcome::PromptTimeout {
                stdout: String::new(),
                last_rx_wal_seq: None,
            },
        ),
        (
            "Panicked",
            OpOutcome::Panicked {
                message: "boom".into(),
            },
        ),
        ("RebootExpected", OpOutcome::RebootExpected),
    ] {
        let ctx = format!("前景命令 {name}");
        let mut h = CoreHarness::new(PRPL_PROFILE);
        h.to_ready();
        connect_consoles(&mut h);
        let fg = h.start_foreground_command("sleep 9");
        let queued = submit_queued(&mut h, "echo queued");
        let epoch = h.epoch();
        if matches!(outcome, OpOutcome::RebootExpected) {
            h.feed(ControlEvent::UartTxCompleted {
                epoch,
                op_id: fg.op_id,
                confirmed_bytes: 7,
                unknown: false,
            });
        }
        let fx = h.feed(ControlEvent::OpFinished {
            op_id: fg.op_id,
            epoch,
            outcome,
            after_rx_seq: None,
        });
        assert!(started_cmds(&fx).is_empty(), "{ctx}：佇列中的命令不得出列");
        assert_eq!(
            h.reg
                .get(&queued)
                .and_then(|r| r
                    .get("status")
                    .and_then(PyValue::as_str)
                    .map(str::to_string))
                .as_deref(),
            Some("error"),
            "{ctx}"
        );
        let line = if name == "RebootExpected" {
            LineCheck::Deferred
        } else {
            LineCheck::Rejected("c2")
        };
        assert_left_ready(&mut h, Some(&queued), "FLUSHED_BY_RECOVERY", line, &ctx);
        assert_pending_zero(&h, &ctx);
        // RebootExpected 停在 reboot 恢復（RECOVERING）：期間的 console 輸入依 BC-20 暫存、probe 收尾後回放（既有規則），
        // 回到 READY 時回放的整行本來就會送出，不在「舊命令」之列；回 READY 的檢查由 ATTACHED 的兩格負責。
        if h.core.state() == SessionState::Attached {
            let fx = recover_to_ready(&mut h, &ctx);
            assert_back_ready_clean(&mut h, &fx, &ctx);
        }
    }
}

/// human（可信 console）的 reboot 轉 ATTACHED 並開 human lease（`human_reboot_promote`）：佇列照舊沖刷。
#[test]
fn c2_human_reboot_promote_flushes_queue() {
    use sw_core::op_runner::OpOutcome;
    let ctx = "human reboot";
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_ready();
    connect_consoles(&mut h);
    h.connect_stream_console(
        "c3",
        sw_core::human_console::ConsoleTransportKind::TcpTelnet,
    );
    // 比照 session_core_lease.rs `human_reboot_opens_lease`：先關掉 c1 的 TCP raw mirror lease，c2 的整行才會出列。
    let interactive_id = h
        .core
        .active_lease()
        .expect("TCP raw owner mirror lease")
        .interactive_id
        .clone();
    let resp = h
        .rpc(SessionRequest::InteractiveClose { interactive_id })
        .expect("interactive-close RPC");
    assert_eq!(resp.get("ok"), Some(&PyValue::Bool(true)), "{resp:?}");
    let fx = h.input("c2", b"reboot\r");
    let (op_id, human_cmd) = fx
        .iter()
        .find_map(|e| match e {
            Effect::StartOp { grant, .. } => Some((grant.op_id, grant.cmd_id.clone())),
            _ => None,
        })
        .expect("c2 的 reboot 整行起 op");
    assert!(human_cmd.is_some());
    let queued = submit_queued(&mut h, "echo queued");
    let epoch = h.epoch();
    h.feed(ControlEvent::UartTxCompleted {
        epoch,
        op_id,
        confirmed_bytes: 7,
        unknown: false,
    });
    h.feed(ControlEvent::OpFinished {
        op_id,
        epoch,
        outcome: OpOutcome::RebootExpected,
        after_rx_seq: None,
    });
    assert_eq!(h.public()["last_error"], PyValue::from("REBOOTING"));
    assert_eq!(h.core.state(), SessionState::Attached, "{ctx}");
    // c2 持有 human lease（raw 路徑），以另一個 line console（c3）驗整行被拒。
    assert_left_ready(
        &mut h,
        Some(&queued),
        "FLUSHED_BY_RECOVERY",
        LineCheck::Rejected("c3"),
        ctx,
    );
    // human lease 由 c2 持有（PROMOTE_HUMAN_INTERACTIVE），回 READY 要等人關 lease，不在本案範圍。
    assert_pending_zero(&h, ctx);
}

/// 停止流程（drain Phase 1）：拔除、clear 以 `FLUSHED_BY_RECOVERY`、shutdown 以 `FLUSHED_BY_SHUTDOWN` 沖刷（結束碼不變，
/// 恰好一次）；排空期間 console 輸入依 SC-31(a) 丟棄並記 WARNING；收據到達後不得留下 accepted、pending 歸零。
#[test]
fn c2_stop_from_ready_flushes_once_and_rejects_lines_during_drain() {
    for (name, code) in [
        ("拔除", "FLUSHED_BY_RECOVERY"),
        ("clear", "FLUSHED_BY_RECOVERY"),
        ("shutdown", "FLUSHED_BY_SHUTDOWN"),
    ] {
        let ctx = format!("停止 {name}");
        let mut h = CoreHarness::new(PRPL_PROFILE);
        h.to_ready();
        connect_consoles(&mut h);
        let _fg = h.start_foreground_command("sleep 9");
        let queued = submit_queued(&mut h, "echo queued");
        match name {
            "拔除" => {
                h.feed(ControlEvent::DeviceDetached {
                    by_id: DEVICE_BY_ID.into(),
                    reason: sw_core::mailbox::DetachReason::Removed,
                });
            }
            "clear" => {
                let _ = request(&mut h, SessionRequest::Clear);
            }
            _ => {
                let (tx, _rx) = bounded(8);
                let _ = h.feed(ControlEvent::Shutdown { reply: tx });
            }
        }
        assert_eq!(h.core.state(), SessionState::Recovering, "{ctx}");
        assert_left_ready(
            &mut h,
            Some(&queued),
            code,
            LineCheck::Dropped("no_active_epoch"),
            &ctx,
        );
        let (epoch, stop_id) = h.pending_stop();
        h.receipt(epoch, stop_id).feed();
        let sid = session_id(&h);
        let leaked: Vec<PyDict> = h
            .reg
            .records_for_test()
            .into_iter()
            .filter(|r| r.get("status").and_then(PyValue::as_str) == Some("accepted"))
            .collect();
        assert!(
            leaked.is_empty(),
            "{ctx}：排空後不得留下 accepted：{leaked:?}"
        );
        assert_eq!(h.reg.pending(&sid), 0, "{ctx}：排空後 pending 應歸零");
        if name != "shutdown" {
            let fx = reattach_to_ready(&mut h, &ctx);
            assert_back_ready_clean(&mut h, &fx, &ctx);
        }
    }
}

/// bind 的 attach 作業逾時把 READY session 寫成 RECOVERING（#26，`MarkAttachStalled`）：佇列沖刷、前景命令不受影響。
#[test]
fn c2_mark_attach_stalled_from_ready_flushes_queue_keeps_running_command() {
    let ctx = "MarkAttachStalled";
    let mut h = CoreHarness::new(PRPL_PROFILE);
    h.to_ready();
    connect_consoles(&mut h);
    let fg = h.start_foreground_command("sleep 9");
    let queued = submit_queued(&mut h, "echo queued");
    let generation = h.core.generations().bridge_generation;
    let (rx, _) = request(
        &mut h,
        SessionRequest::MarkAttachStalled {
            epoch: Some(generation),
        },
    );
    assert_eq!(drain(&rx).len(), 1);
    assert_eq!(h.core.state(), SessionState::Recovering);
    assert_eq!(
        record_field(&h, &fg.cmd_id, "status").as_deref(),
        Some("running"),
        "{ctx}：正在執行的命令不得被沖刷"
    );
    assert_left_ready(
        &mut h,
        Some(&queued),
        "FLUSHED_BY_RECOVERY",
        LineCheck::Rejected("c2"),
        ctx,
    );
    finish_fg(&mut h, fg.op_id);
    assert_pending_zero(&h, ctx);
    let fx = clear_and_reattach_to_ready(&mut h, ctx);
    assert_back_ready_clean(&mut h, &fx, ctx);
}

/// READY → FLASHING（`flash_sync_matched`）：離開 READY 解除註冊；flash 結束還原 READY 後重新註冊、照常出列。
#[test]
fn c2_flashing_unregisters_and_ready_restore_reregisters() {
    use support::flash_core::kit;
    let ctx = "FLASHING";
    // flash 只授權給非 command-capable 的 profile，且前景忙碌時拒絕 probe（`flash_probe_verdict`），故進 FLASHING 時
    // 佇列必為空；FLASHING 期間 agent 提交回 `FLASHING_BUSY`、console 輸入依 `flash` 丟棄（皆為既有規則）。
    let mut h = kit::ready_passthrough();
    connect_consoles(&mut h);
    kit::probe_start(&mut h, 1).expect("probe");
    kit::matched(&mut h, 1).expect("matched");
    assert_eq!(h.core.state(), SessionState::Flashing);
    assert_left_ready(&mut h, None, "", LineCheck::Dropped("flash"), ctx);
    let fx = kit::holder_gone(&mut h, 1);
    assert_back_ready_clean(&mut h, &fx, ctx);
}

/// bind 遇到退休 bridge 的回條逾時或關閉失敗（`bind_stalled_reply`）：READY session 寫成 RECOVERING＋stalled，佇列沖刷、
/// 前景命令不受影響（前置比照 drain_release.rs `wp510r_r3_p8_566d90b_ready_with_retired_bridge_attach_stays_idempotent`）。
#[test]
fn c2_bind_stall_from_ready_flushes_queue_keeps_running_command() {
    for close_failed in [false, true] {
        let ctx = format!("bind stall（close_failed={close_failed}）");
        let mut h = CoreHarness::new(PRPL_PROFILE);
        h.to_ready();
        connect_consoles(&mut h);
        let stale = h.opened_bridge("/fake/tty-stale");
        h.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Ok(stale),
        });
        let (r_epoch, r_stop) = h.pending_stop();
        assert_eq!(h.core.state(), SessionState::Ready, "{ctx}：前置");
        let fg = h.start_foreground_command("sleep 9");
        let queued = submit_queued(&mut h, "echo queued");
        let (rx, _) = request(
            &mut h,
            SessionRequest::Bind {
                by_id: "/s/by-id/usb-bind-target".into(),
            },
        );
        assert!(drain(&rx).is_empty(), "{ctx}：回條前 bind 不回覆");
        if close_failed {
            h.receipt(r_epoch, r_stop).handle_closed(false).feed();
        } else {
            h.advance(Duration::from_millis(3100));
        }
        assert_eq!(drain(&rx).len(), 1, "{ctx}：bind 恰好回覆一次");
        assert_eq!(h.core.state(), SessionState::Recovering, "{ctx}");
        assert_eq!(
            record_field(&h, &fg.cmd_id, "status").as_deref(),
            Some("running"),
            "{ctx}：正在執行的命令不得被沖刷"
        );
        assert_left_ready(
            &mut h,
            Some(&queued),
            "FLUSHED_BY_RECOVERY",
            LineCheck::Rejected("c2"),
            &ctx,
        );
        finish_fg(&mut h, fg.op_id);
        assert_pending_zero(&h, &ctx);
        // 關閉失敗（handle_closed:false）的舊 bridge 未確認關閉，依 D1 iii 由人處理、不自動重新開埠，不測回 READY；逾時那格
        // 補上遲到的成功回條後以 clear 重新開埠回 READY。
        if !close_failed {
            h.receipt(r_epoch, r_stop).handle_closed(true).feed();
            let fx = clear_and_reattach_to_ready(&mut h, &ctx);
            assert_back_ready_clean(&mut h, &fx, &ctx);
        }
    }
}

// ---------------------------------------------------------------------------
// C3：op 結果只影響產生它的那條連線（FR-core-3）
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum PanicOp {
    SelfTest,
    Command,
    InteractiveSend,
}

const PANIC_OPS: [PanicOp; 3] = [
    PanicOp::SelfTest,
    PanicOp::Command,
    PanicOp::InteractiveSend,
];

/// 逐一跑三種 op，收集各格失敗後一次報告（不在第一格就停）。
fn for_each_panic_op(name: &str, cell: impl Fn(PanicOp)) {
    let mut failed = Vec::new();
    for kind in PANIC_OPS {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cell(kind)));
        if let Err(payload) = result {
            let message = payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            failed.push(format!("  {kind:?}：{message}"));
        }
    }
    assert!(
        failed.is_empty(),
        "{name}：{}／{} 格失敗\n{}",
        failed.len(),
        PANIC_OPS.len(),
        failed.join("\n")
    );
}

/// READY 上起一個 `kind` 的 op；回傳 (op_id, 該 op 的連線 epoch, RPC 回覆通道)。前景命令沒有延後回覆的 RPC。
fn start_panic_op(
    h: &mut CoreHarness,
    kind: PanicOp,
) -> (sw_core::tx_writer::OpId, u64, Option<ReplyRx>) {
    let epoch = h.epoch();
    let grant_of = |fx: &[Effect]| {
        fx.iter()
            .find_map(|e| match e {
                Effect::StartOp { grant, .. } => Some(grant.op_id),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{kind:?} 應起 op"))
    };
    match kind {
        PanicOp::SelfTest => {
            let (rx, fx) = request(
                h,
                SessionRequest::SelfTest {
                    timeout_s: 2.0,
                    strict_human_lock: false,
                },
            );
            (grant_of(&fx), epoch, Some(rx))
        }
        PanicOp::Command => (h.start_foreground_command("sleep 9").op_id, epoch, None),
        PanicOp::InteractiveSend => {
            let opened = h
                .rpc(open_req("agent", 60.0, "", false))
                .expect("interactive_open");
            let id = opened
                .get("interactive_id")
                .and_then(PyValue::as_str)
                .expect("interactive_id")
                .to_string();
            let (rx, fx) = request(h, send_req(&id, "ab", "plain"));
            (grant_of(&fx), epoch, Some(rx))
        }
    }
}

/// 舊連線的 op 回報 panic。
fn stale_panic(h: &mut CoreHarness, op_id: sw_core::tx_writer::OpId, epoch: u64) -> Vec<Effect> {
    h.feed(ControlEvent::OpFinished {
        op_id,
        epoch,
        outcome: sw_core::op_runner::OpOutcome::Panicked {
            message: "boom".into(),
        },
        after_rx_seq: None,
    })
}

fn panic_warnings(fx: &[Effect]) -> Vec<String> {
    fx.iter()
        .filter_map(|e| match e {
            Effect::Warn(m) if m.contains("op 執行緒 panic") => Some(m.clone()),
            _ => None,
        })
        .collect()
}

/// 拔除＋排空回條：連線結束、DETACHED＋DEVICE_REMOVED。
fn remove_and_settle(h: &mut CoreHarness, ctx: &str) {
    h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason: sw_core::mailbox::DetachReason::Removed,
    });
    let (epoch, stop_id) = h.pending_stop();
    h.receipt(epoch, stop_id).feed();
    assert_eq!(h.core.state(), SessionState::Detached, "{ctx}：前置");
}

/// FR-core-3：op 在停止完成後才回報 panic：只回覆 RPC 與記警告，session 維持 DETACHED（不變成沒有 bridge 的
/// ATTACHED），插回照常開埠。
#[test]
fn c3_stale_op_panic_after_stop_keeps_detached() {
    for_each_panic_op("c3_stale_op_panic_after_stop_keeps_detached", |kind| {
        let ctx = format!("{kind:?} 停止完成後 panic");
        let mut h = CoreHarness::new(PRPL_PROFILE);
        h.to_ready();
        let (op_id, epoch, rx) = start_panic_op(&mut h, kind);
        remove_and_settle(&mut h, &ctx);
        let fx = stale_panic(&mut h, op_id, epoch);
        let probe = h.core.convergence_probe();
        assert_eq!(h.core.state(), SessionState::Detached, "{ctx}：狀態不變");
        assert!(!probe.bridge, "{ctx}");
        assert_eq!(
            h.public()["last_error"],
            PyValue::from("DEVICE_REMOVED"),
            "{ctx}"
        );
        if let Some(rx) = rx {
            assert_eq!(drain(&rx).len(), 1, "{ctx}：RPC 恰好回覆一次");
        }
        let warns = panic_warnings(&fx);
        assert!(
            warns.iter().all(|w| !w.contains("session 轉 ATTACHED")),
            "{ctx}：警告不得寫轉 ATTACHED：{warns:?}"
        );
        h.attach_device();
        h.bridge_ok();
        assert_eq!(
            h.core.state(),
            SessionState::Attaching,
            "{ctx}：插回照常開埠、進入登入"
        );
    });
}

/// op 在新連線已 READY 之後才回報 panic：不把健康的 READY 打成 ATTACHED、不沖刷佇列、不動前景命令。
#[test]
fn c3_stale_op_panic_after_new_connection_ready_keeps_ready_and_queue() {
    for_each_panic_op(
        "c3_stale_op_panic_after_new_connection_ready_keeps_ready_and_queue",
        |kind| {
            let ctx = format!("{kind:?} 新連線 READY 後 panic");
            let mut h = CoreHarness::new(PRPL_PROFILE);
            h.to_ready();
            let (op_id, epoch, rx) = start_panic_op(&mut h, kind);
            remove_and_settle(&mut h, &ctx);
            h.to_ready();
            assert_ne!(h.epoch(), epoch, "{ctx}：前置（新連線）");
            let fg = h.start_foreground_command("sleep 9");
            let queued = submit_queued(&mut h, "echo queued");
            let fx = stale_panic(&mut h, op_id, epoch);
            assert_eq!(h.core.state(), SessionState::Ready, "{ctx}：狀態不變");
            assert_eq!(
                record_field(&h, &fg.cmd_id, "status").as_deref(),
                Some("running"),
                "{ctx}：新連線的前景命令不受影響"
            );
            assert_eq!(
                record_field(&h, &queued, "status").as_deref(),
                Some("accepted"),
                "{ctx}：佇列不沖刷"
            );
            assert_eq!(queue_len(&mut h), 1, "{ctx}");
            assert!(started_cmds(&fx).is_empty(), "{ctx}：不得出列新命令");
            if let Some(rx) = rx {
                assert_eq!(drain(&rx).len(), 1, "{ctx}：RPC 恰好回覆一次");
            }
            let warns = panic_warnings(&fx);
            assert!(
                warns.iter().all(|w| !w.contains("session 轉 ATTACHED")),
                "{ctx}：警告不得寫轉 ATTACHED：{warns:?}"
            );
        },
    );
}

/// 對照（issue 419）：同一連線內 op 真的 panic 時照舊轉 ATTACHED，並記「session 轉 ATTACHED」。
#[test]
fn c3_same_connection_op_panic_still_attaches() {
    for_each_panic_op("c3_same_connection_op_panic_still_attaches", |kind| {
        let ctx = format!("{kind:?} 同連線 panic");
        let mut h = CoreHarness::new(PRPL_PROFILE);
        h.to_ready();
        let (op_id, epoch, rx) = start_panic_op(&mut h, kind);
        let fx = stale_panic(&mut h, op_id, epoch);
        assert_eq!(h.core.state(), SessionState::Attached, "{ctx}");
        assert!(h.core.convergence_probe().bridge, "{ctx}");
        if let Some(rx) = rx {
            assert_eq!(drain(&rx).len(), 1, "{ctx}：RPC 恰好回覆一次");
        }
        let warns = panic_warnings(&fx);
        assert_eq!(warns.len(), 1, "{ctx}：{warns:?}");
        assert!(warns[0].contains("session 轉 ATTACHED"), "{ctx}：{warns:?}");
    });
}

/// READY → FLASHING 時佇列有命令（flash probe 授權後、Matched 之前仍是 READY：第一筆 agent 命令立即執行，第二筆排隊）：
/// 佇列中的命令以 `FLASHING_BUSY` 結束（Python `execute_command` 在 FLASHING 時出列即回 `FLASHING_BUSY`，
/// `enter_flashing` 不解除註冊），不跨 flash 保留；執行中的命令不受影響；flash 結束回 READY 後不送出舊命令。
#[test]
fn c2_flashing_flushes_probe_window_queue_as_flashing_busy() {
    use support::flash_core::kit;
    let ctx = "FLASHING probe 窗口";
    let mut h = kit::ready_passthrough();
    connect_consoles(&mut h);
    kit::probe_start(&mut h, 1).expect("probe");
    assert_eq!(h.core.state(), SessionState::Ready, "{ctx}：前置");
    let running = h.start_foreground_command("echo running");
    let queued = submit_queued(&mut h, "echo second");
    kit::matched(&mut h, 1).expect("matched");
    assert_eq!(h.core.state(), SessionState::Flashing, "{ctx}");
    assert_eq!(
        record_field(&h, &running.cmd_id, "status").as_deref(),
        Some("running"),
        "{ctx}：正在執行的命令不得被沖刷"
    );
    assert_left_ready(
        &mut h,
        Some(&queued),
        "FLASHING_BUSY",
        LineCheck::Dropped("flash"),
        ctx,
    );
    let fx = kit::holder_gone(&mut h, 1);
    assert_eq!(
        h.core.state(),
        SessionState::Ready,
        "{ctx}：flash 結束還原 READY"
    );
    assert!(started_cmds(&fx).is_empty(), "{ctx}：還原時不得送出舊命令");
    let fx = finish_fg(&mut h, running.op_id);
    assert_back_ready_clean(&mut h, &fx, ctx);
}
