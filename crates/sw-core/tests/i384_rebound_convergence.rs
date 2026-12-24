//! issue 384：開埠交接被取消（`OpenFailure::CloseBlocked`）之後的收斂（裁決 v053「測試的決定性」第 4 點；契約
//! `contracts/session_last_errors.yaml` 的 `DEVICE_REBOUND_REQUIRED`：只出現在 `DETACHED`）。
//!
//! 情況表（每格斷言最終狀態、`last_error`、沒有殘留的在途標記）：
//!
//! - 事件順序：`CbFirst`（先 CloseBlocked 後改指）、`RetargetFirst`（先改指後 CloseBlocked）；反例 `CbBetween`
//!   （CloseBlocked 落在改指的 `DeviceDetached` 與 `DeviceAttached` 之間）。manager 的改指固定依序送
//!   `CustodyTerminal`（保管開埠才有）→ `DeviceDetached{Rebound}` →（`ClaimForStop` 的立即回饋）→ `DeviceAttached{新路徑}`；
//!   開埠工作的 `BridgeOpened(CloseBlocked)` 來自另一條執行緒，可落在其中任何位置。
//! - 等待中的 attach RPC：無（出生即接管的保管開埠，sticky 改指的實際路徑）、`session.attach`、`device.attach`（一般開埠）。
//! - 之後：裝置停在新路徑、消失、原路徑回來。
//!
//! 「沒有殘留的在途標記」以行為表達：收斂後再推進超過停止期限（3 s）狀態不變、`drain_stalled=false`；之後的 attach
//! 只開一次、開在當時的路徑；之後的 release 同步完成。
//!
//! 每格各自執行、失敗不中斷其他格，結尾印出逐格結果再一次判定。

#![cfg(feature = "test-fakes")]

mod support;

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Duration;

use crossbeam_channel::Receiver;
use support::*;
use sw_core::mailbox::{ControlEvent, CustodyClaimOutcome, DetachReason, OpenFailure};
use sw_core::session_core::{Effect, SessionRequest};
use sw_pal::traits::PalError;
use sw_proto::pyjson::{PyDict, PyValue};

/// 出生即接管的帳本 token（CoreHarness 不經 manager；保管事件由測試代 executor 送入）。
const TOKEN: u64 = 77;
const NEW_PATH: &str = "/fake/tty-MOVED";
const NEWER_PATH: &str = "/fake/tty-MOVED-2";

type ReplyRx = Receiver<Result<PyDict, sw_proto::pycompat::PyErr>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waiter {
    None,
    SessionAttach,
    DeviceAttach,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Order {
    CbFirst,
    RetargetFirst,
    CbBetween,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum After {
    NewPath,
    Gone,
    OldBack,
}

struct Rig {
    h: CoreHarness,
    /// 起始開埠之後所有開埠效果（`OpenBridge`／`ClaimCustody`）的路徑（不含前置的舊路徑開埠）。
    opened: Vec<String>,
    waiter: Option<ReplyRx>,
    custody: bool,
}

fn opens(effects: &[Effect], path: &str) -> usize {
    effects
        .iter()
        .filter(|effect| match effect {
            Effect::OpenBridge { dev, .. } | Effect::ClaimCustody { dev, .. } => dev.0 == path,
            _ => false,
        })
        .count()
}

fn open_paths(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::OpenBridge { dev, .. } | Effect::ClaimCustody { dev, .. } => {
                Some(dev.0.clone())
            }
            _ => None,
        })
        .collect()
}

fn claims_for_stop(effects: &[Effect], token: u64) -> usize {
    effects
        .iter()
        .filter(|effect| matches!(effect, Effect::ClaimForStop { token: t, .. } if *t == token))
        .count()
}

fn release() -> SessionRequest {
    SessionRequest::Release {
        source: "cli".into(),
        reason: PyValue::Null,
    }
}

fn s(value: &PyValue) -> String {
    match value {
        PyValue::Str(text) => text.clone(),
        PyValue::Null => "None".into(),
        other => format!("{other:?}"),
    }
}

impl Rig {
    /// 起始：舊路徑（`REAL_PATH`）開埠在途。沒有 attach RPC 時為出生即接管的保管開埠（ATTACHING）；有 attach RPC 時為
    /// DETACHED 上的 attach RPC 在等開埠結果（0.5.2 的 attach RPC 在開埠結果前維持 DETACHED）。
    fn new(waiter: Waiter) -> Rig {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        let mut rx = None;
        let custody = waiter == Waiter::None;
        if custody {
            h.core.init_external_attach(TOKEN, REAL_PATH);
            let startup = h.core.take_startup_effects();
            assert!(
                startup.iter().any(|effect| matches!(
                    effect,
                    Effect::ClaimCustody { token, dev, .. } if *token == TOKEN && dev.0 == REAL_PATH
                )),
                "前置：出生即接管以 ClaimCustody 開舊路徑：開埠 {:?}",
                open_paths(&startup)
            );
        } else {
            h.attach_device();
            h.feed(ControlEvent::BridgeOpened {
                epoch_hint: 0,
                result: Err(OpenFailure::Other(PalError::io(5, "open failed"))),
            });
            assert_eq!(s(&h.public()["state"]), "DETACHED", "前置：首次開埠失敗");
            let request = if waiter == Waiter::SessionAttach {
                SessionRequest::SessionAttach
            } else {
                SessionRequest::DeviceAttach { force: false }
            };
            let (reply, effects) = h.rpc_deferred(request);
            assert_eq!(
                opens(&effects, REAL_PATH),
                1,
                "前置：attach RPC 以舊路徑開埠：開埠 {:?}",
                open_paths(&effects)
            );
            assert!(reply.try_recv().is_err(), "前置：attach RPC 等開埠結果");
            rx = Some(reply);
        }
        let expected = if custody { "ATTACHING" } else { "DETACHED" };
        assert_eq!(s(&h.public()["state"]), expected, "前置：開埠在途");
        Rig {
            h,
            opened: Vec::new(),
            waiter: rx,
            custody,
        }
    }

    fn feed(&mut self, event: ControlEvent) -> Vec<Effect> {
        let effects = self.h.feed(event);
        self.opened.extend(open_paths(&effects));
        effects
    }

    fn rpc(&mut self, request: SessionRequest) -> (ReplyRx, Vec<Effect>) {
        let (rx, effects) = self.h.rpc_deferred(request);
        self.opened.extend(open_paths(&effects));
        (rx, effects)
    }

    fn advance(&mut self, d: Duration) -> Vec<Effect> {
        let effects = self.h.advance(d);
        self.opened.extend(open_paths(&effects));
        effects
    }

    /// 開埠工作發現帳本紀錄已不在（改指已關閉舊 handle）：`CloseBlocked`。
    fn close_blocked(&mut self) {
        self.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(OpenFailure::CloseBlocked),
        });
    }

    /// 開埠工作在提交點看到取消、自行關閉 handle：`Cancelled`。
    fn open_cancelled(&mut self) {
        self.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(OpenFailure::Cancelled),
        });
    }

    /// manager 的改指前半：關閉舊路徑的保管紀錄（`CustodyTerminal`）後送 `DeviceDetached{Rebound}`；actor 發出的
    /// `ClaimForStop` 以 `outcome` 立即回饋（紀錄已結算為 `Gone`；開埠工作持有中為 `Cancelled`）。
    fn retarget_detach_with(&mut self, outcome: CustodyClaimOutcome) {
        if self.custody {
            self.feed(ControlEvent::CustodyTerminal {
                token: TOKEN,
                closed: true,
                error: None,
            });
        }
        let effects = self.feed(ControlEvent::DeviceDetached {
            by_id: DEVICE_BY_ID.into(),
            reason: DetachReason::Rebound,
        });
        if claims_for_stop(&effects, TOKEN) > 0 {
            self.feed(ControlEvent::CustodyClaimed {
                token: TOKEN,
                outcome,
            });
        }
    }

    fn retarget_detach(&mut self) {
        self.retarget_detach_with(CustodyClaimOutcome::Gone);
    }

    fn device_at(&mut self, path: &str) -> Vec<Effect> {
        self.feed(ControlEvent::DeviceAttached {
            by_id: DEVICE_BY_ID.into(),
            real_path: path.into(),
        })
    }

    fn device_gone(&mut self) {
        self.feed(ControlEvent::DeviceMissing);
        self.feed(ControlEvent::DeviceDetached {
            by_id: DEVICE_BY_ID.into(),
            reason: DetachReason::Removed,
        });
    }

    fn state(&self) -> String {
        s(&self.h.public()["state"])
    }

    fn last_error(&self) -> String {
        s(&self.h.public()["last_error"])
    }

    fn drain_stalled(&self) -> PyValue {
        self.h.public()["drain_stalled"].clone()
    }

    fn opened_to(&self, path: &str) -> usize {
        self.opened
            .iter()
            .filter(|opened| opened.as_str() == path)
            .count()
    }

    fn take_waiter_reply(&mut self) -> Option<PyDict> {
        self.waiter
            .as_ref()
            .and_then(|rx| rx.try_recv().ok())
            .map(|reply| reply.expect("attach RPC 回覆不應是例外"))
    }

    /// 收斂判準：DETACHED＋DEVICE_REBOUND_REQUIRED、沒有開新路徑、`drain_stalled=false`；推進超過停止期限後不變。
    fn assert_rebound_converged(&mut self, what: &str) {
        assert_eq!(self.state(), "DETACHED", "{what}：最終狀態");
        assert_eq!(
            self.last_error(),
            "DEVICE_REBOUND_REQUIRED",
            "{what}：last_error"
        );
        assert_eq!(
            self.opened_to(NEW_PATH),
            0,
            "{what}：已取消的 attach 不開新路徑：{:?}",
            self.opened
        );
        assert_eq!(
            self.drain_stalled(),
            PyValue::Bool(false),
            "{what}：drain_stalled"
        );
        self.advance(Duration::from_secs(4));
        assert_eq!(
            self.state(),
            "DETACHED",
            "{what}：停止期限過後仍收斂（沒有殘留的停止）"
        );
        assert_eq!(
            self.drain_stalled(),
            PyValue::Bool(false),
            "{what}：期限過後 drain_stalled"
        );
        assert_eq!(self.opened_to(NEW_PATH), 0, "{what}：期限過後仍不開新路徑");
    }

    /// 沒有殘留的在途標記：release 同步完成為 RELEASED。
    fn assert_release_completes(&mut self, what: &str) {
        let (rx, _) = self.rpc(release());
        let reply = rx
            .try_recv()
            .unwrap_or_else(|_| panic!("{what}：release 應同步完成（沒有殘留的停止或在途開埠）"))
            .expect("release 回覆");
        assert_eq!(
            reply.get("ok"),
            Some(&PyValue::Bool(true)),
            "{what}：release：{reply:?}"
        );
        assert_eq!(self.state(), "RELEASED", "{what}：release 後狀態");
    }
}

/// 逐格執行、收集結果，最後一次判定（失敗時列出所有失敗格）。
struct Table {
    name: &'static str,
    rows: Vec<(String, Result<(), String>)>,
}

impl Table {
    fn new(name: &'static str) -> Table {
        Table {
            name,
            rows: Vec::new(),
        }
    }

    fn cell(&mut self, label: String, body: impl FnOnce()) {
        let result = catch_unwind(AssertUnwindSafe(body)).map_err(|panic| {
            panic
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "panic".into())
        });
        self.rows.push((label, result));
    }

    fn finish(self) {
        let mut failed = Vec::new();
        for (label, result) in &self.rows {
            match result {
                Ok(()) => eprintln!("CELL {} | {label} | PASS", self.name),
                Err(message) => {
                    let first = message.lines().next().unwrap_or_default();
                    eprintln!("CELL {} | {label} | FAIL | {first}", self.name);
                    failed.push(format!("{label}: {message}"));
                }
            }
        }
        assert!(
            failed.is_empty(),
            "{}：{} / {} 格失敗：\n{}",
            self.name,
            failed.len(),
            self.rows.len(),
            failed.join("\n")
        );
    }
}

/// 情況表主體：事件順序 × 等待中的 attach RPC × 之後的裝置狀態。
#[test]
fn i384_close_blocked_retarget_matrix_converges() {
    let mut table = Table::new("matrix");
    for order in [Order::CbFirst, Order::RetargetFirst, Order::CbBetween] {
        for waiter in [Waiter::None, Waiter::SessionAttach, Waiter::DeviceAttach] {
            for after in [After::NewPath, After::Gone, After::OldBack] {
                let label = format!("{order:?} × {waiter:?} × {after:?}");
                table.cell(label.clone(), || {
                    let mut r = Rig::new(waiter);
                    match order {
                        Order::CbFirst => {
                            r.close_blocked();
                            r.retarget_detach();
                            r.device_at(NEW_PATH);
                        }
                        Order::RetargetFirst => {
                            r.retarget_detach();
                            r.device_at(NEW_PATH);
                            r.close_blocked();
                        }
                        Order::CbBetween => {
                            r.retarget_detach();
                            r.close_blocked();
                            r.device_at(NEW_PATH);
                        }
                    }
                    match waiter {
                        Waiter::None => {}
                        Waiter::SessionAttach | Waiter::DeviceAttach => {
                            let reply = r.take_waiter_reply();
                            assert!(reply.is_some(), "{label}：等待中的 attach RPC 必須收到回覆");
                            if order == Order::CbFirst {
                                // 開埠被取消時仍照 0.5.2 的回覆（session.attach 成功、device.attach SESSION_RECOVERING）。
                                let reply = reply.unwrap();
                                if waiter == Waiter::SessionAttach {
                                    assert_eq!(
                                        reply.get("ok"),
                                        Some(&PyValue::Bool(true)),
                                        "{label}：{reply:?}"
                                    );
                                } else {
                                    assert_eq!(
                                        reply.get("error_code"),
                                        Some(&PyValue::from("SESSION_RECOVERING")),
                                        "{label}：{reply:?}"
                                    );
                                }
                            }
                        }
                    }
                    r.assert_rebound_converged(&label);
                    match after {
                        After::NewPath => {
                            // 停在新路徑：手動 session.attach 開新路徑一次，等開埠結果。
                            let (rx, effects) = r.rpc(SessionRequest::SessionAttach);
                            assert_eq!(
                                opens(&effects, NEW_PATH),
                                1,
                                "{label}：手動 attach 開新路徑一次：開埠 {:?}",
                                open_paths(&effects)
                            );
                            assert_eq!(opens(&effects, REAL_PATH), 0, "{label}：不開舊路徑");
                            assert!(
                                rx.try_recv().is_err(),
                                "{label}：手動 attach 等新路徑的開埠結果"
                            );
                        }
                        After::Gone => {
                            r.device_gone();
                            assert_eq!(r.state(), "DETACHED", "{label}：拔除後");
                            // DETACHED 收到拔除照既有規則不改 last_error（Python 改為 DEVICE_REMOVED，列既有碼待辦）。
                            assert_eq!(
                                r.last_error(),
                                "DEVICE_REBOUND_REQUIRED",
                                "{label}：拔除後 last_error"
                            );
                            r.advance(Duration::from_secs(4));
                            assert_eq!(r.state(), "DETACHED", "{label}：拔除後期限過後");
                            let effects = r.device_at(NEW_PATH);
                            assert_eq!(
                                opens(&effects, NEW_PATH),
                                1,
                                "{label}：重插後接回一次：開埠 {:?}",
                                open_paths(&effects)
                            );
                            assert_eq!(r.state(), "ATTACHING", "{label}：重插後");
                            assert_eq!(
                                r.last_error(),
                                "None",
                                "{label}：重插的 attach 開頭清除 last_error"
                            );
                        }
                        After::OldBack => {
                            r.retarget_detach();
                            let effects = r.device_at(REAL_PATH);
                            assert_eq!(
                                opens(&effects, REAL_PATH),
                                1,
                                "{label}：原路徑回來接回一次：開埠 {:?}",
                                open_paths(&effects)
                            );
                            assert_eq!(r.opened_to(NEW_PATH), 0, "{label}：不開新路徑");
                            assert_eq!(r.state(), "ATTACHING", "{label}：原路徑回來後");
                            assert_eq!(
                                r.last_error(),
                                "None",
                                "{label}：裝置事件的 attach 開頭清除 last_error"
                            );
                        }
                    }
                });
            }
        }
    }
    table.finish();
}

/// 只有第一步：`CloseBlocked` 之後沒有改指，session 不得停在 ATTACHING（沒有開埠在途）。
#[test]
fn i384_close_blocked_alone_never_parks_attaching() {
    let mut table = Table::new("cb-only");
    for waiter in [Waiter::None, Waiter::SessionAttach, Waiter::DeviceAttach] {
        let label = format!("{waiter:?}");
        table.cell(label.clone(), || {
            let mut r = Rig::new(waiter);
            let before = r.last_error();
            r.close_blocked();
            if waiter != Waiter::None {
                assert!(
                    r.take_waiter_reply().is_some(),
                    "{label}：attach RPC 收到回覆"
                );
            }
            assert_eq!(
                r.state(),
                "DETACHED",
                "{label}：CloseBlocked 後沒有在途工作即 DETACHED"
            );
            let expected = if waiter == Waiter::SessionAttach {
                "None".to_string()
            } else {
                before
            };
            assert_eq!(r.last_error(), expected, "{label}：last_error");
            r.advance(Duration::from_secs(10));
            assert_eq!(r.state(), "DETACHED", "{label}：之後的 tick 不改狀態");
            assert_eq!(r.opened_to(REAL_PATH), 0, "{label}：沒有自動重開");
            let (_, effects) = r.rpc(SessionRequest::SessionAttach);
            assert_eq!(
                opens(&effects, REAL_PATH),
                1,
                "{label}：手動 attach 只開一次：開埠 {:?}",
                open_paths(&effects)
            );
        });
    }
    table.finish();
}

/// 0.5.2 的實際卡住路徑（CloseBlocked → 改指 → 停止期限）之後，四個操作各一格都能收斂。修正後此路徑不再產生停止，
/// 這四格驗證同一事件序列下操作的結果。
#[test]
fn i384_stalled_without_inflight_operations_converge() {
    let mut table = Table::new("stalled");
    for op in [
        "session.clear",
        "recover --force",
        "session.attach",
        "device.release",
    ] {
        table.cell(op.to_string(), || {
            let mut r = Rig::new(Waiter::None);
            r.close_blocked();
            r.retarget_detach();
            r.device_at(NEW_PATH);
            r.advance(Duration::from_secs(4));
            let request = match op {
                "session.clear" => SessionRequest::Clear,
                "recover --force" => SessionRequest::Recover {
                    timeout_s: 2.0,
                    force: true,
                },
                "session.attach" => SessionRequest::SessionAttach,
                _ => release(),
            };
            let (rx, effects) = r.rpc(request);
            assert_ne!(r.state(), "RECOVERING", "{op}：不得停在 RECOVERING");
            assert_eq!(
                r.drain_stalled(),
                PyValue::Bool(false),
                "{op}：drain_stalled"
            );
            match op {
                "session.attach" => {
                    assert_eq!(
                        opens(&effects, NEW_PATH),
                        1,
                        "{op}：開新路徑一次：開埠 {:?}",
                        open_paths(&effects)
                    );
                    assert!(rx.try_recv().is_err(), "{op}：等新路徑的開埠結果");
                }
                _ => {
                    let reply = rx
                        .try_recv()
                        .unwrap_or_else(|_| panic!("{op}：應同步回覆"))
                        .expect("回覆");
                    assert_eq!(
                        reply.get("ok"),
                        Some(&PyValue::Bool(true)),
                        "{op}：{reply:?}"
                    );
                    match op {
                        "device.release" => assert_eq!(r.state(), "RELEASED", "{op}"),
                        "recover --force" => {
                            assert_eq!(
                                opens(&effects, NEW_PATH),
                                1,
                                "{op}：以新路徑接回：開埠 {:?}",
                                open_paths(&effects)
                            );
                            assert_eq!(r.state(), "ATTACHING", "{op}");
                        }
                        _ => {
                            assert_eq!(r.state(), "ATTACHING", "{op}：clear 收尾交 manager 再解析")
                        }
                    }
                }
            }
        });
    }
    table.finish();
}

/// 守門：開埠仍在途時（開埠工作持有紀錄，改指只寫入取消），停止流程與四個操作照 0.5.2（等開埠終態、期限到即 stalled、
/// 操作回 SESSION_RECOVERING）；開埠終態到了才收斂到 DETACHED＋DEVICE_REBOUND_REQUIRED。
#[test]
fn i384_inflight_open_guard_matches_052() {
    let mut table = Table::new("guard");
    for op in [
        "session.clear",
        "recover --force",
        "session.attach",
        "device.release",
    ] {
        table.cell(op.to_string(), || {
            let mut r = Rig::new(Waiter::None);
            // 開埠工作已取走紀錄（post-take）：改指的 ClaimForStop 回 Cancelled、沒有保管終態。
            let effects = r.feed(ControlEvent::DeviceDetached {
                by_id: DEVICE_BY_ID.into(),
                reason: DetachReason::Rebound,
            });
            assert_eq!(
                claims_for_stop(&effects, TOKEN),
                1,
                "{op}：前置：改指取消保管紀錄"
            );
            r.feed(ControlEvent::CustodyClaimed {
                token: TOKEN,
                outcome: CustodyClaimOutcome::Cancelled,
            });
            r.device_at(NEW_PATH);
            assert_eq!(r.state(), "RECOVERING", "{op}：開埠在途時等其終態");
            r.advance(Duration::from_secs(4));
            assert_eq!(
                r.drain_stalled(),
                PyValue::Bool(true),
                "{op}：期限到即 stalled（0.5.2）"
            );
            let request = match op {
                "session.clear" => SessionRequest::Clear,
                "recover --force" => SessionRequest::Recover {
                    timeout_s: 2.0,
                    force: true,
                },
                "session.attach" => SessionRequest::SessionAttach,
                _ => release(),
            };
            let (rx, effects) = r.rpc(request);
            let reply = rx
                .try_recv()
                .unwrap_or_else(|_| panic!("{op}：應同步回覆"))
                .expect("回覆");
            assert_eq!(
                reply.get("error_code"),
                Some(&PyValue::from("SESSION_RECOVERING")),
                "{op}：開埠在途時照 0.5.2：{reply:?}"
            );
            assert_eq!(
                opens(&effects, NEW_PATH) + opens(&effects, REAL_PATH),
                0,
                "{op}：不另開"
            );
            assert_eq!(r.state(), "RECOVERING", "{op}");
            // 開埠工作在提交點關閉 handle 並回報終態。
            r.open_cancelled();
            r.feed(ControlEvent::CustodyTerminal {
                token: TOKEN,
                closed: true,
                error: None,
            });
            assert_eq!(r.state(), "DETACHED", "{op}：開埠終態後收斂");
            assert_eq!(r.last_error(), "DEVICE_REBOUND_REQUIRED", "{op}");
            assert_eq!(r.opened_to(NEW_PATH), 0, "{op}：已取消的 attach 不開新路徑");
            r.assert_release_completes(op);
        });
    }
    table.finish();
}

/// 反例：連續兩次改指、停止期限與開埠結果同時到、release 與改指交錯、關機、clear 等 manager 再解析時改指。
#[test]
fn i384_counterexamples_converge() {
    let mut table = Table::new("counter");

    // 連續兩次改指，CloseBlocked 先到：第一次改指的 attach 已取消；第二次改指照一般 DETACHED 改指以最新路徑接回。
    table.cell("two-retargets × CbFirst".into(), || {
        let mut r = Rig::new(Waiter::None);
        r.close_blocked();
        r.retarget_detach();
        r.device_at(NEW_PATH);
        r.retarget_detach();
        let effects = r.device_at(NEWER_PATH);
        assert_eq!(
            opens(&effects, NEWER_PATH),
            1,
            "以最新路徑接回一次：開埠 {:?}",
            open_paths(&effects)
        );
        assert_eq!(r.opened_to(NEW_PATH), 0, "不開中間路徑");
        assert_eq!(r.state(), "ATTACHING");
        assert_eq!(r.last_error(), "None");
    });

    // 連續兩次改指，都在開埠終態前：同一個已取消的 attach，兩次 DeviceAttached 都不開埠。
    table.cell("two-retargets × RetargetFirst".into(), || {
        let mut r = Rig::new(Waiter::None);
        r.retarget_detach();
        r.device_at(NEW_PATH);
        r.feed(ControlEvent::DeviceDetached {
            by_id: DEVICE_BY_ID.into(),
            reason: DetachReason::Rebound,
        });
        r.device_at(NEWER_PATH);
        r.close_blocked();
        assert_eq!(r.opened_to(NEWER_PATH), 0, "已取消的 attach 不開最新路徑");
        r.assert_rebound_converged("two-retargets × RetargetFirst");
        let (_, effects) = r.rpc(SessionRequest::SessionAttach);
        assert_eq!(
            opens(&effects, NEWER_PATH),
            1,
            "手動 attach 開最新路徑：開埠 {:?}",
            open_paths(&effects)
        );
    });

    // 停止期限先到（stalled），開埠結果之後才到：收斂並清 drain_stalled。
    table.cell("deadline-then-open-result".into(), || {
        let mut r = Rig::new(Waiter::None);
        let effects = r.feed(ControlEvent::DeviceDetached {
            by_id: DEVICE_BY_ID.into(),
            reason: DetachReason::Rebound,
        });
        assert_eq!(claims_for_stop(&effects, TOKEN), 1);
        r.feed(ControlEvent::CustodyClaimed {
            token: TOKEN,
            outcome: CustodyClaimOutcome::Gone,
        });
        r.device_at(NEW_PATH);
        r.advance(Duration::from_secs(3));
        assert_eq!(r.drain_stalled(), PyValue::Bool(true), "前置：期限到");
        r.close_blocked();
        r.assert_rebound_converged("deadline-then-open-result");
        r.assert_release_completes("deadline-then-open-result");
    });

    // 開埠結果先到（收斂），停止期限的計時器之後才到：舊計時器不得改變已收斂的狀態。
    table.cell("open-result-then-deadline".into(), || {
        let mut r = Rig::new(Waiter::None);
        r.retarget_detach();
        r.device_at(NEW_PATH);
        r.close_blocked();
        r.advance(Duration::from_secs(3));
        r.assert_rebound_converged("open-result-then-deadline");
        r.assert_release_completes("open-result-then-deadline");
    });

    // release 與改指交錯（release 先、改指後、開埠結果最後）：完成 RELEASED、不開新路徑。
    table.cell("release-then-retarget".into(), || {
        let mut r = Rig::new(Waiter::None);
        let (rx, effects) = r.rpc(release());
        assert_eq!(
            claims_for_stop(&effects, TOKEN),
            1,
            "前置：release 取消保管紀錄"
        );
        r.feed(ControlEvent::CustodyClaimed {
            token: TOKEN,
            outcome: CustodyClaimOutcome::Closing,
        });
        r.feed(ControlEvent::CustodyTerminal {
            token: TOKEN,
            closed: true,
            error: None,
        });
        r.feed(ControlEvent::DeviceDetached {
            by_id: DEVICE_BY_ID.into(),
            reason: DetachReason::Rebound,
        });
        r.device_at(NEW_PATH);
        r.close_blocked();
        let reply = rx
            .try_recv()
            .expect("release 於開埠終態後完成")
            .expect("回覆");
        assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{reply:?}");
        assert_eq!(r.state(), "RELEASED");
        assert_eq!(r.opened_to(NEW_PATH), 0);
    });

    // CloseBlocked 先到、release 接著到、改指最後：release 同步完成，之後的改指不影響 RELEASED。
    table.cell("close-blocked-then-release-then-retarget".into(), || {
        let mut r = Rig::new(Waiter::None);
        r.close_blocked();
        r.assert_release_completes("close-blocked-then-release");
        r.retarget_detach();
        r.device_at(NEW_PATH);
        assert_eq!(r.state(), "RELEASED");
        assert_eq!(r.opened_to(NEW_PATH), 0);
    });

    // CloseBlocked 之後關機：沒有在途工作，關機同步完成。
    table.cell("close-blocked-then-shutdown".into(), || {
        let mut r = Rig::new(Waiter::None);
        r.close_blocked();
        let (tx, rx) = crossbeam_channel::bounded(1);
        r.feed(ControlEvent::Shutdown { reply: tx });
        let reply = rx.try_recv().expect("關機應同步完成（沒有在途工作）");
        assert_eq!(reply.unwrap().get("ok"), Some(&PyValue::Bool(true)));
    });

    // clear 收尾等 manager 再解析（ATTACHING、沒有開埠在途）時改指：不得卡在 RECOVERING；之後以新路徑接回。
    table.cell("clear-reattach-then-retarget".into(), || {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.attach_device();
        h.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(OpenFailure::Other(PalError::io(5, "open failed"))),
        });
        let (rx, effects) = h.rpc_deferred(SessionRequest::Clear);
        assert!(rx.try_recv().is_ok(), "前置：clear 同步回覆");
        assert!(
            effects
                .iter()
                .any(|effect| matches!(effect, Effect::Reattach { .. })),
            "前置：clear 交 manager 再解析"
        );
        assert_eq!(s(&h.public()["state"]), "ATTACHING");
        let mut r = Rig {
            h,
            opened: Vec::new(),
            waiter: None,
            custody: false,
        };
        r.retarget_detach();
        assert_eq!(r.state(), "DETACHED", "沒有開埠在途的改指立即收斂");
        assert_eq!(r.last_error(), "DEVICE_REBOUND_REQUIRED");
        r.advance(Duration::from_secs(4));
        assert_eq!(r.state(), "DETACHED");
        assert_eq!(r.drain_stalled(), PyValue::Bool(false));
        let effects = r.device_at(NEW_PATH);
        assert_eq!(
            opens(&effects, NEW_PATH),
            1,
            "以新路徑接回一次：開埠 {:?}",
            open_paths(&effects)
        );
    });

    table.finish();
}
