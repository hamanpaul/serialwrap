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
        h.feed(ControlEvent::OpFinished {
            op_id: started.op_id,
            epoch,
            outcome: sw_core::op_runner::OpOutcome::RebootExpected,
            after_rx_seq: None,
        });
        assert_eq!(h.core.state(), SessionState::Recovering);
        h.rx(b"\r\nroot@prplOS:/# ");
        let mut run = None;
        for _ in 0..30 {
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
