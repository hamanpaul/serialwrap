//! 0.5.3「同一塊板同一時間只能有一個 handle」（裁決 v053 的 O1～O5，issue 384 後續）：開埠在途時的拔除與重插。
//!
//! 兩層情況表，每格各自執行、失敗不中斷其他格，結尾逐格印出 `CELL … | PASS`／`FAIL` 再一次判定：
//!
//! - actor 層（`CoreHarness`）：測試代替 manager 與開埠工作，依正式送達順序餵事件，並由效果與回條推算「開埠在途或已開啟而
//!   未確認關閉」的 handle 數。manager 的拔除固定依序送 `DeviceMissing` → `DeviceDetached{Removed}`，重插再送
//!   `DeviceAttached`；改指送 `DeviceDetached{Rebound}` → `DeviceAttached{新路徑}`。
//! - manager 層（`ManagerRig`）：真的 `SessionManager`＋可暫停開埠的假裝置，由 open／close 時序算同時開啟的 handle 數。
//!
//! 「沒有殘留的在途標記」以行為表達：結算後再送一次重插或 attach 恰好開一次，推進超過停止期限（3 s）後狀態不變。

#![cfg(feature = "test-fakes")]

mod common;
mod support;

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Duration;

use crossbeam_channel::Receiver;
use support::*;
use sw_core::mailbox::{ControlEvent, CustodyClaimOutcome, DetachReason, OpenFailure};
use sw_core::session_core::{Effect, SessionRequest};
use sw_core::state_store::LoadedState;
use sw_pal::traits::{HolderReport, HolderScanStatus, OpenError, PalError, PalErrorKind};
use sw_proto::pyjson::{PyDict, PyValue};
use sw_proto::yaml11::{safe_load, YValue};

type ReplyRx = Receiver<Result<PyDict, sw_proto::pycompat::PyErr>>;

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
                    let line = message.split_whitespace().collect::<Vec<_>>().join(" ");
                    eprintln!("CELL {} | {label} | FAIL | {line}", self.name);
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

fn text(value: &PyValue) -> String {
    match value {
        PyValue::Str(text) => text.clone(),
        PyValue::Null => "None".into(),
        other => format!("{other:?}"),
    }
}

// ---------------------------------------------------------------------------
// actor 層
// ---------------------------------------------------------------------------

/// 出生即接管／W6 外部 attach 的帳本 token。
const TOKEN: u64 = 77;
const MOVED: &str = "/fake/tty-MOVED";
const MOVED_2: &str = "/fake/tty-MOVED-2";

/// 在途開埠的來源。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// 熱插的一般 attach（ATTACHING）。
    Hotplug,
    /// `DETACHED` 上的 `device.attach`（開埠結果前維持 DETACHED）。
    AttachRpc,
    /// `device.attach` 已開埠、unreleased 落盤中。
    AttachCommit,
    /// issue 300 的 NotFound 自動重試。
    I300Retry,
    /// sticky 出生即接管（`ClaimCustody`）。
    StickyBirth,
    /// READY 改指、舊 bridge 關閉後的重開。
    StickyReopen,
    /// W6 外部 attach（worker 開埠／PROBE 中，等 offer）。
    External,
}

const SOURCES: [Source; 7] = [
    Source::Hotplug,
    Source::AttachRpc,
    Source::AttachCommit,
    Source::I300Retry,
    Source::StickyBirth,
    Source::StickyReopen,
    Source::External,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    /// 拔除。
    Unplug,
    /// 拔除後插回同路徑。
    ReplugSame,
    /// 拔除後插回新路徑。
    ReplugNew,
    /// 別名改指。
    Retarget,
    /// 清單判定消失（只有 `DeviceMissing`）。
    MissingOnly,
}

const EVENTS: [Event; 5] = [
    Event::Unplug,
    Event::ReplugSame,
    Event::ReplugNew,
    Event::Retarget,
    Event::MissingOnly,
];

/// 在途開埠的結果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    /// 成功交給 actor（拔除落在開埠工作提交之後）。
    Opened,
    /// 開埠工作看到取消、自行關閉 handle（落盤中者為落盤失敗）。
    Cancelled,
}

struct World {
    h: CoreHarness,
    source: Source,
    /// 裝置清單中的路徑（`None`＝不在線）；`Effect::Reattach` 依此送 `DeviceAttached`。
    online: Option<String>,
    /// 在途開埠的路徑。
    path: String,
    /// 開埠在途或已開啟而未確認關閉的 handle 數。
    live: usize,
    max_live: usize,
    /// 起始開埠之後送出的開埠路徑。
    opened: Vec<String>,
    /// 帳本紀錄是否仍由開埠工作／W6 worker 持有。
    token_live: bool,
    waiter: Option<ReplyRx>,
}

impl World {
    fn new(source: Source) -> World {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        let mut path = REAL_PATH.to_string();
        let mut waiter = None;
        match source {
            Source::Hotplug => h.attach_device(),
            Source::AttachRpc | Source::AttachCommit => {
                h.attach_device();
                h.feed(ControlEvent::BridgeOpened {
                    epoch_hint: 0,
                    result: Err(OpenFailure::Other(PalError::io(5, "open failed"))),
                });
                assert_eq!(text(&h.public()["state"]), "DETACHED", "前置：首次開埠失敗");
                if source == Source::AttachCommit {
                    h.defer_state_commits();
                }
                let (rx, effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
                assert_eq!(
                    open_paths(&effects),
                    vec![REAL_PATH.to_string()],
                    "前置：attach RPC 開埠"
                );
                waiter = Some(rx);
                if source == Source::AttachCommit {
                    h.bridge_ok();
                    assert_eq!(h.pending_state_commit_ids().len(), 1, "前置：落盤中");
                }
            }
            Source::I300Retry => {
                h.to_ready();
                h.fake_device.remove();
                h.feed(ControlEvent::UartIoError {
                    epoch: h.epoch(),
                    reason: "SERIAL_READ:5".into(),
                });
                let (epoch, stop) = h.pending_stop();
                h.receipt(epoch, stop).feed();
                h.feed(ControlEvent::BridgeOpened {
                    epoch_hint: 0,
                    result: Err(OpenFailure::NotFound),
                });
                assert_eq!(
                    text(&h.public()["last_error"]),
                    "ATTACH_FAILED:FileNotFoundError",
                    "前置：issue 300 候選"
                );
                h.add_serial_device(REAL_PATH);
                let effects = h.advance(Duration::from_secs(1));
                assert_eq!(
                    open_paths(&effects),
                    vec![REAL_PATH.to_string()],
                    "前置：自動重試開埠"
                );
            }
            Source::StickyBirth => {
                h.core.init_external_attach(TOKEN, REAL_PATH);
                let startup = h.core.take_startup_effects();
                assert_eq!(
                    open_paths(&startup),
                    vec![REAL_PATH.to_string()],
                    "前置：出生即接管"
                );
            }
            Source::StickyReopen => {
                h.to_ready();
                h.feed(ControlEvent::DeviceDetached {
                    by_id: DEVICE_BY_ID.into(),
                    reason: DetachReason::Rebound,
                });
                h.feed(ControlEvent::DeviceAttached {
                    by_id: DEVICE_BY_ID.into(),
                    real_path: MOVED_2.into(),
                });
                let (epoch, stop) = h.pending_stop();
                let effects = h.receipt(epoch, stop).feed();
                assert_eq!(
                    open_paths(&effects),
                    vec![MOVED_2.to_string()],
                    "前置：回條後重開"
                );
                path = MOVED_2.to_string();
            }
            Source::External => {
                let (reply, _) = h.rpc_full(SessionRequest::BeginExternalAttach {
                    token: TOKEN,
                    by_id: DEVICE_BY_ID.into(),
                    real_path: REAL_PATH.into(),
                });
                assert_eq!(
                    reply.expect("外部 attach").get("ok"),
                    Some(&PyValue::Bool(true)),
                    "前置：接受外部 attach"
                );
            }
        }
        World {
            h,
            source,
            online: Some(path.clone()),
            path,
            live: 1,
            max_live: 1,
            opened: Vec::new(),
            token_live: matches!(source, Source::StickyBirth | Source::External),
            waiter,
        }
    }

    /// 自 `RELEASED` 發起的 `device.attach` 開埠在途。
    fn released_attach() -> World {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let (_rx, _) = h.rpc_deferred(release());
        let (epoch, stop) = h.pending_stop();
        h.receipt(epoch, stop).feed();
        assert_eq!(text(&h.public()["state"]), "RELEASED", "前置：已釋放");
        let (rx, effects) = h.rpc_deferred(SessionRequest::DeviceAttach { force: false });
        assert_eq!(
            open_paths(&effects),
            vec![REAL_PATH.to_string()],
            "前置：開埠在途"
        );
        World {
            h,
            source: Source::AttachRpc,
            online: Some(REAL_PATH.into()),
            path: REAL_PATH.into(),
            live: 1,
            max_live: 1,
            opened: Vec::new(),
            token_live: false,
            waiter: Some(rx),
        }
    }

    fn state(&self) -> String {
        text(&self.h.public()["state"])
    }

    fn last_error(&self) -> String {
        text(&self.h.public()["last_error"])
    }

    /// 餵一個事件，並代替 manager／executor 處理效果到沒有後續為止：開埠計數、`Reattach` 依目前清單送 `DeviceAttached`、
    /// `ClaimForStop` 立即回饋、`BeginDrain` 的 handle 關閉回條（排在同批其他後續之後）。
    fn feed(&mut self, event: ControlEvent) {
        let effects = self.h.feed(event);
        self.follow(effects);
    }

    fn follow(&mut self, effects: Vec<Effect>) {
        let mut queue: VecDeque<Effect> = effects.into();
        let mut drains = VecDeque::new();
        loop {
            let Some(effect) = queue.pop_front() else {
                let Some((epoch, stop_id)) = drains.pop_front() else {
                    return;
                };
                self.live -= 1;
                queue.extend(self.h.receipt(epoch, stop_id).feed());
                continue;
            };
            match effect {
                Effect::OpenBridge { dev, .. } => {
                    self.live += 1;
                    self.max_live = self.max_live.max(self.live);
                    self.opened.push(dev.0);
                }
                Effect::ClaimCustody { token, dev, .. } => {
                    // 認領帳本已持有的 handle（W6 的 offer）不是另開一個。
                    if !(token == TOKEN && self.token_live) {
                        self.live += 1;
                        self.max_live = self.max_live.max(self.live);
                    }
                    self.opened.push(dev.0);
                }
                Effect::Reattach { by_id, .. } => {
                    if let Some(real_path) = self.online.clone() {
                        queue.extend(
                            self.h
                                .feed(ControlEvent::DeviceAttached { by_id, real_path }),
                        );
                    }
                }
                Effect::ClaimForStop { token, .. } => {
                    let outcome = if self.token_live {
                        CustodyClaimOutcome::Cancelled
                    } else {
                        CustodyClaimOutcome::Gone
                    };
                    queue.extend(self.h.feed(ControlEvent::CustodyClaimed { token, outcome }));
                }
                Effect::BeginDrain { stop_id, epoch } => drains.push_back((epoch, stop_id)),
                _ => {}
            }
        }
    }

    fn rpc(&mut self, request: SessionRequest) -> ReplyRx {
        let (rx, effects) = self.h.rpc_deferred(request);
        self.follow(effects);
        rx
    }

    fn missing(&mut self) {
        self.online = None;
        self.feed(ControlEvent::DeviceMissing);
    }

    fn unplug(&mut self) {
        self.missing();
        self.removed();
    }

    fn removed(&mut self) {
        self.online = None;
        self.feed(ControlEvent::DeviceDetached {
            by_id: DEVICE_BY_ID.into(),
            reason: DetachReason::Removed,
        });
    }

    fn plug(&mut self, path: &str) {
        self.online = Some(path.into());
        self.feed(ControlEvent::DeviceAttached {
            by_id: DEVICE_BY_ID.into(),
            real_path: path.into(),
        });
    }

    fn retarget(&mut self, path: &str) {
        self.online = Some(path.into());
        self.feed(ControlEvent::DeviceDetached {
            by_id: DEVICE_BY_ID.into(),
            reason: DetachReason::Rebound,
        });
        self.plug(path);
    }

    /// 起始的在途開埠結算。
    fn settle(&mut self, outcome: Outcome) {
        match (self.source, outcome) {
            (Source::AttachCommit, _) => {
                let id = self.h.pending_state_commit_ids()[0];
                let effects = if outcome == Outcome::Opened {
                    self.h.complete_state_commit(id)
                } else {
                    self.h.feed(ControlEvent::StateCommitted {
                        commit_id: id,
                        result: Err(PalError::io(28, "No space left on device")),
                    })
                };
                self.follow(effects);
            }
            (Source::External, _) => {
                if outcome == Outcome::Opened {
                    // worker 在取消前已把 handle 存回帳本並送出 offer。
                    self.feed(ControlEvent::CustodyOffer { token: TOKEN });
                }
                let claimed = !self.opened.is_empty();
                self.live -= 1;
                self.token_live = false;
                self.feed(ControlEvent::CustodyTerminal {
                    token: TOKEN,
                    closed: true,
                    error: None,
                });
                if claimed {
                    self.feed(ControlEvent::BridgeOpened {
                        epoch_hint: 0,
                        result: Err(OpenFailure::CloseBlocked),
                    });
                }
            }
            (_, Outcome::Opened) => {
                let opened = self.h.opened_bridge(&self.path.clone());
                self.token_live = false;
                self.feed(ControlEvent::BridgeOpened {
                    epoch_hint: 0,
                    result: Ok(opened),
                });
            }
            (_, Outcome::Cancelled) => self.settle_failed(OpenFailure::Cancelled),
        }
    }

    /// 起始的在途開埠以 `failure` 結束（沒有 handle 交給 actor）。
    fn settle_failed(&mut self, failure: OpenFailure) {
        self.live -= 1;
        if self.token_live {
            self.token_live = false;
            self.feed(ControlEvent::CustodyTerminal {
                token: TOKEN,
                closed: true,
                error: None,
            });
        }
        self.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(failure),
        });
    }

    fn assert_single(&self, what: &str) {
        assert!(
            self.max_live <= 1,
            "{what}：同時最多一個 handle，實際 {}：開埠 {:?}",
            self.max_live,
            self.opened
        );
    }

    fn assert_detached(&self, what: &str, last_error: &str) {
        assert_eq!(self.state(), "DETACHED", "{what}：最終狀態");
        assert_eq!(self.last_error(), last_error, "{what}：last_error");
        assert_eq!(self.live, 0, "{what}：沒有殘留 handle");
        assert_eq!(
            self.h.public()["drain_stalled"],
            PyValue::Bool(false),
            "{what}：drain_stalled"
        );
    }

    /// 結算並收斂為 DETACHED：沒有新開埠，推進超過停止期限後不變。
    fn assert_settled_detached(&mut self, what: &str, last_error: &str) {
        assert_eq!(self.opened, Vec::<String>::new(), "{what}：不得另開");
        self.assert_detached(what, last_error);
        let effects = self.h.advance(Duration::from_secs(4));
        self.follow(effects);
        assert_eq!(
            self.opened,
            Vec::<String>::new(),
            "{what}：期限過後不得另開"
        );
        self.assert_detached(what, last_error);
    }

    /// 沒有殘留在途標記：重插恰好開一次。
    fn assert_replug_opens_once(&mut self, what: &str, path: &str) {
        self.plug(path);
        assert_eq!(
            self.opened,
            vec![path.to_string()],
            "{what}：重插恰好開一次"
        );
        assert_eq!(self.state(), "ATTACHING", "{what}：重插後");
        assert_eq!(self.last_error(), "None", "{what}：重插後 last_error");
        self.assert_single(what);
    }

    /// 插回後的收斂：舊的結算後恰好以 `path` 重開一次，且不再另開。
    fn assert_reopened_once(&mut self, what: &str, path: &str) {
        self.assert_reopened_with(what, path, "None");
    }

    /// 同 [`World::assert_reopened_once`]，但指定重開期間的 `last_error`。
    fn assert_reopened_with(&mut self, what: &str, path: &str, last_error: &str) {
        assert_eq!(
            self.opened,
            vec![path.to_string()],
            "{what}：結算後恰好重開一次"
        );
        assert_eq!(self.state(), "ATTACHING", "{what}：重開中");
        assert_eq!(self.last_error(), last_error, "{what}：重開中 last_error");
        assert_eq!(self.live, 1, "{what}：只剩重開的 handle");
        let effects = self.h.advance(Duration::from_secs(4));
        self.follow(effects);
        assert_eq!(
            self.opened.len(),
            1,
            "{what}：期限過後不得再開：{:?}",
            self.opened
        );
        // 重開的那一個正常接手。
        let opened = self.h.opened_bridge(path);
        self.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Ok(opened),
        });
        assert_eq!(self.live, 1, "{what}：重開的 handle 由 session 接手");
        assert_eq!(
            text(&self.h.public()["attached_real_path"]),
            path,
            "{what}：接手的路徑"
        );
        self.assert_single(what);
    }

    /// 開埠在途時改指（issue 384 的規則照舊）。被取消的開埠收斂為 DETACHED＋DEVICE_REBOUND_REQUIRED，不自動開新路徑，之後
    /// 手動 attach 恰好開一次；取消之前就已成功交給 actor 的一般開埠先排空舊 handle，再以新路徑接回一次（0.5.2：改指的重開
    /// 期間 `last_error` 保留 DEVICE_REBOUND_REQUIRED，進 READY 才清除）。
    fn assert_retargeted(&mut self, what: &str, outcome: Outcome, path: &str) {
        let handed_over = self.source == Source::AttachCommit
            || outcome == Outcome::Opened
                && !matches!(self.source, Source::StickyBirth | Source::External);
        if self.waiter.is_some() {
            let _ = self.take_reply(what);
        }
        if handed_over {
            self.assert_reopened_with(what, path, "DEVICE_REBOUND_REQUIRED");
            return;
        }
        self.assert_settled_detached(what, "DEVICE_REBOUND_REQUIRED");
        let _rx = self.rpc(SessionRequest::SessionAttach);
        assert_eq!(
            self.opened,
            vec![path.to_string()],
            "{what}：手動 attach 開新路徑一次"
        );
        self.assert_single(what);
    }

    fn take_reply(&mut self, what: &str) -> Result<PyDict, String> {
        self.waiter
            .as_ref()
            .expect("attach RPC")
            .try_recv()
            .unwrap_or_else(|_| panic!("{what}：等待中的 attach RPC 必須收到回覆"))
            .map_err(|error| error.message)
    }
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

fn release() -> SessionRequest {
    SessionRequest::Release {
        source: "cli".into(),
        reason: PyValue::Null,
    }
}

fn error_code(reply: &PyDict) -> String {
    text(reply.get("error_code").unwrap_or(&PyValue::Null))
}

/// 主表：在途開埠的來源 × 期間的裝置事件 × 開埠結果。
#[test]
fn v053_single_handle_open_in_flight_matrix() {
    let mut table = Table::new("matrix");
    for source in SOURCES {
        for event in EVENTS {
            for outcome in [Outcome::Opened, Outcome::Cancelled] {
                let label = format!("{source:?} × {event:?} × {outcome:?}");
                table.cell(label.clone(), || {
                    let mut w = World::new(source);
                    let before = w.state();
                    let prior = w.last_error();
                    match event {
                        Event::Unplug => w.unplug(),
                        Event::ReplugSame => {
                            w.unplug();
                            let path = w.path.clone();
                            w.plug(&path);
                        }
                        Event::ReplugNew => {
                            w.unplug();
                            w.plug(MOVED);
                        }
                        Event::Retarget => w.retarget(MOVED),
                        Event::MissingOnly => {
                            w.missing();
                            // O5：清單判定消失不得直接改狀態，等在途結算。
                            assert_eq!(w.state(), before, "{label}：結算前狀態不變");
                        }
                    }
                    // O1／O3：在途開埠結算前不得另開。
                    assert_eq!(w.opened, Vec::<String>::new(), "{label}：結算前不得另開");
                    w.settle(outcome);
                    w.assert_single(&label);
                    match event {
                        Event::Unplug => {
                            w.assert_settled_detached(&label, "DEVICE_REMOVED");
                            if w.waiter.is_some() && outcome == Outcome::Opened {
                                let reply = w.take_reply(&label).expect("attach 回覆");
                                assert_eq!(error_code(&reply), "DEVICE_NOT_PRESENT", "{label}");
                            } else if w.waiter.is_some() {
                                let _ = w.take_reply(&label);
                            }
                            let path = w.path.clone();
                            w.assert_replug_opens_once(&label, &path);
                        }
                        Event::ReplugSame | Event::ReplugNew => {
                            if w.waiter.is_some() {
                                let _ = w.take_reply(&label);
                            }
                            let path = w.online.clone().expect("在線");
                            w.assert_reopened_once(&label, &path);
                        }
                        Event::Retarget => {
                            w.assert_retargeted(&label, outcome, MOVED);
                        }
                        Event::MissingOnly => {
                            // 落盤成功即 attach 生效、清除原本的錯誤（同正常路徑），之後沒有原本的錯誤可保留。
                            let accepted =
                                source == Source::AttachCommit && outcome == Outcome::Opened;
                            let expected = if prior == "None" || accepted {
                                "DEVICE_NOT_FOUND".to_string()
                            } else {
                                prior.clone()
                            };
                            w.assert_settled_detached(&label, &expected);
                            // 之後才到的 `DeviceDetached`：O4。
                            w.removed();
                            w.assert_detached(&label, "DEVICE_REMOVED");
                            let path = w.path.clone();
                            w.assert_replug_opens_once(&label, &path);
                        }
                    }
                });
            }
        }
    }
    table.finish();
}

/// 拔除後在途開埠以各種失敗結束：結果相同（O2），不進 issue 300 的重試、不寫 `ATTACH_FAILED`。
#[test]
fn v053_single_handle_removed_open_failures_converge() {
    type Failure = (&'static str, fn() -> OpenFailure);
    // 等待中的 `device.attach` 回覆（未插回／插回同路徑）見 `replies`，照 Python `attach_device`
    // （`origin/main:sw_core/session_manager.py:3510-3567`、`:3576-3631`）：取得 handle 後重驗裝置，不在或路徑不同為
    // DEVICE_NOT_PRESENT，路徑相同但作業已取消為 SESSION_RECOVERING；開埠本身失敗照其原因回覆。
    let failures: [Failure; 5] = [
        ("Cancelled", || OpenFailure::Cancelled),
        ("CloseBlocked", || OpenFailure::CloseBlocked),
        ("NotFound", || OpenFailure::NotFound),
        ("Held", || {
            OpenFailure::Held(HolderReport {
                pids: vec![4242],
                holder_unknown: false,
                status: HolderScanStatus::Ok,
            })
        }),
        ("Other", || {
            OpenFailure::Other(PalError::io(5, "open failed"))
        }),
    ];
    let replies = |name: &str| match name {
        "NotFound" => ("DEVICE_NOT_PRESENT", "DEVICE_NOT_PRESENT"),
        "Held" => ("DEVICE_STILL_HELD", "DEVICE_STILL_HELD"),
        "Other" => ("SESSION_RECOVERING", "SESSION_RECOVERING"),
        _ => ("DEVICE_NOT_PRESENT", "SESSION_RECOVERING"),
    };
    let mut table = Table::new("failures");
    for source in [
        Source::Hotplug,
        Source::AttachRpc,
        Source::I300Retry,
        Source::StickyReopen,
    ] {
        for (name, failure) in failures {
            for replug in [false, true] {
                let label = format!("{source:?} × {name} × 插回={replug}");
                table.cell(label.clone(), || {
                    let mut w = World::new(source);
                    let path = w.path.clone();
                    w.unplug();
                    if replug {
                        w.plug(&path);
                    }
                    w.settle_failed(failure());
                    if w.waiter.is_some() {
                        let reply = w.take_reply(&label).expect("attach 回覆");
                        let (absent, same_path) = replies(name);
                        let expected = if replug { same_path } else { absent };
                        assert_eq!(error_code(&reply), expected, "{label}：{reply:?}");
                    }
                    if replug {
                        w.assert_reopened_once(&label, &path);
                    } else {
                        w.assert_settled_detached(&label, "DEVICE_REMOVED");
                        w.assert_replug_opens_once(&label, &path);
                    }
                });
            }
        }
    }
    table.finish();
}

/// 較長的事件順序，以及與 release、shutdown、clear、其他 attach 入口的交錯。
#[test]
fn v053_single_handle_event_sequences() {
    let mut table = Table::new("sequences");
    for source in SOURCES {
        for outcome in [Outcome::Opened, Outcome::Cancelled] {
            table.cell(
                format!("{source:?} × 拔→插→拔 × {outcome:?}"),
                || {
                    let mut w = World::new(source);
                    let path = w.path.clone();
                    w.unplug();
                    w.plug(&path);
                    w.unplug();
                    w.settle(outcome);
                    w.assert_single("拔→插→拔");
                    w.assert_settled_detached("拔→插→拔", "DEVICE_REMOVED");
                    w.assert_replug_opens_once("拔→插→拔", &path);
                },
            );
            table.cell(
                format!("{source:?} × 拔→插→改指 × {outcome:?}"),
                || {
                    let mut w = World::new(source);
                    let path = w.path.clone();
                    w.unplug();
                    w.plug(&path);
                    w.retarget(MOVED);
                    w.settle(outcome);
                    if source == Source::External {
                        // 拔除時 actor 已停止這次外部 attach，改指到達時只剩等舊 handle 關閉的重插：以最後的路徑接回一次。
                        w.assert_reopened_once("拔→插→改指", MOVED);
                    } else {
                        w.assert_retargeted("拔→插→改指", outcome, MOVED);
                    }
                },
            );
            table.cell(
                format!("{source:?} × 改指→拔→插 × {outcome:?}"),
                || {
                    let mut w = World::new(source);
                    w.retarget(MOVED);
                    w.unplug();
                    w.plug(MOVED);
                    assert_eq!(w.opened, Vec::<String>::new(), "結算前不得另開");
                    w.settle(outcome);
                    w.assert_reopened_once("改指→拔→插", MOVED);
                },
            );
            for replug in [false, true] {
                table.cell(
                    format!("{source:?} × 拔（插回={replug}）→release × {outcome:?}"),
                    || {
                        let mut w = World::new(source);
                        let path = w.path.clone();
                        w.unplug();
                        if replug {
                            w.plug(&path);
                        }
                        let rx = w.rpc(release());
                        w.settle(outcome);
                        if let Some(id) = w.h.pending_state_commit_ids().last().copied() {
                            let effects = w.h.complete_state_commit(id);
                            w.follow(effects);
                        }
                        let reply = rx
                            .try_recv()
                            .expect("在途結算後 release 必須回覆")
                            .expect("release 回覆");
                        assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{reply:?}");
                        assert_eq!(w.state(), "RELEASED");
                        assert_eq!(w.opened, Vec::<String>::new(), "release 後不得另開");
                        assert_eq!(w.live, 0, "release 後沒有殘留 handle");
                        w.assert_single("release");
                    },
                );
                table.cell(
                    format!("{source:?} × 拔（插回={replug}）→shutdown × {outcome:?}"),
                    || {
                        let mut w = World::new(source);
                        let path = w.path.clone();
                        w.unplug();
                        if replug {
                            w.plug(&path);
                        }
                        let (tx, rx) = crossbeam_channel::bounded(1);
                        w.feed(ControlEvent::Shutdown { reply: tx });
                        w.settle(outcome);
                        assert!(rx.try_recv().is_ok(), "在途結算後 shutdown 必須回覆");
                        assert_eq!(w.opened, Vec::<String>::new(), "shutdown 後不得另開");
                        assert_eq!(w.live, 0, "shutdown 後沒有殘留 handle");
                        w.assert_single("shutdown");
                    },
                );
            }
        }
    }
    // clear 在途時拔除再插回：停止結算後以重插接回一次（O3），不得丟掉插回。
    for source in [Source::Hotplug, Source::I300Retry, Source::StickyReopen] {
        for outcome in [Outcome::Opened, Outcome::Cancelled] {
            table.cell(
                format!("{source:?} × clear→拔→插 × {outcome:?}"),
                || {
                    let mut w = World::new(source);
                    let path = w.path.clone();
                    let rx = w.rpc(SessionRequest::Clear);
                    w.unplug();
                    w.plug(&path);
                    w.settle(outcome);
                    assert!(rx.try_recv().is_ok(), "clear 必須回覆");
                    w.assert_reopened_once("clear→拔→插", &path);
                },
            );
            table.cell(
                format!("{source:?} × 只有 DeviceDetached→插 × {outcome:?}"),
                || {
                    let mut w = World::new(source);
                    let path = w.path.clone();
                    w.removed();
                    w.plug(&path);
                    assert_eq!(w.opened, Vec::<String>::new(), "結算前不得另開");
                    w.settle(outcome);
                    w.assert_reopened_once("只有 DeviceDetached→插", &path);
                },
            );
        }
    }
    // 拔除又插回後，其他開埠入口在結算前都不得另開。
    for source in SOURCES {
        for (name, request) in [
            ("session.attach", SessionRequest::SessionAttach),
            (
                "device.attach",
                SessionRequest::DeviceAttach { force: true },
            ),
            (
                "session.recover",
                SessionRequest::Recover {
                    timeout_s: 1.0,
                    force: false,
                },
            ),
        ] {
            table.cell(format!("{source:?} × 拔→插→{name}"), || {
                let mut w = World::new(source);
                let path = w.path.clone();
                w.unplug();
                w.plug(&path);
                let _rx = w.rpc(request);
                assert_eq!(w.opened, Vec::<String>::new(), "{name}：結算前不得另開");
                w.settle(Outcome::Opened);
                w.assert_reopened_once(name, &path);
            });
        }
    }
    // 沒有拔除、只有重複的在線通知：不得在途中另開，原本的開埠照常接手。
    for source in [Source::Hotplug, Source::AttachRpc, Source::StickyBirth] {
        table.cell(format!("{source:?} × 重複 DeviceAttached"), || {
            let mut w = World::new(source);
            let path = w.path.clone();
            w.plug(&path);
            w.plug(&path);
            assert_eq!(w.opened, Vec::<String>::new(), "在途時不得另開");
            w.settle(Outcome::Opened);
            assert_eq!(w.opened, Vec::<String>::new(), "不得另開");
            assert_eq!(w.state(), "ATTACHING", "原本的開埠照常接手");
            assert_eq!(w.live, 1);
            w.assert_single("重複 DeviceAttached");
        });
    }
    table.finish();
}

/// `RELEASED` 上發起的 `device.attach`：在途時拔除、改指都不接手（Python `attach_device` 的 `invalid_reason="device"`），
/// 維持 RELEASED、不自動接回。
#[test]
fn v053_single_handle_released_attach_in_flight() {
    let mut table = Table::new("released");
    for (name, event) in [
        ("拔除", Event::Unplug),
        ("拔除後插回同路徑", Event::ReplugSame),
        ("拔除後插回新路徑", Event::ReplugNew),
        ("改指", Event::Retarget),
        ("只有清單判定消失", Event::MissingOnly),
    ] {
        table.cell(name.into(), || {
            let mut w = World::released_attach();
            match event {
                Event::Unplug => w.unplug(),
                Event::ReplugSame => {
                    w.unplug();
                    w.plug(REAL_PATH);
                }
                Event::ReplugNew => {
                    w.unplug();
                    w.plug(MOVED);
                }
                Event::Retarget => w.retarget(MOVED),
                Event::MissingOnly => w.missing(),
            }
            assert_eq!(w.state(), "RELEASED", "{name}：結算前");
            assert_eq!(w.opened, Vec::<String>::new(), "{name}：結算前不得另開");
            w.settle(Outcome::Opened);
            let reply = w.take_reply(name).expect("attach 回覆");
            assert_eq!(
                reply.get("ok"),
                Some(&PyValue::Bool(false)),
                "{name}：{reply:?}"
            );
            assert_eq!(w.state(), "RELEASED", "{name}：最終狀態");
            assert_eq!(w.last_error(), "RELEASED", "{name}：last_error");
            assert_eq!(w.live, 0, "{name}：handle 已關閉");
            assert_eq!(w.opened, Vec::<String>::new(), "{name}：不自動接回");
            w.assert_single(name);
        });
    }
    // 已開埠、unreleased 落盤中拔除：落盤成功即離開 RELEASED，handle 只關閉；落盤失敗維持 RELEASED。
    for (name, replug, saved) in [
        ("落盤中拔除、落盤成功", false, true),
        ("落盤中拔除又插回、落盤成功", true, true),
        ("落盤中拔除、落盤失敗", false, false),
    ] {
        table.cell(name.into(), || {
            let mut w = World::released_attach();
            w.source = Source::AttachCommit;
            w.h.defer_state_commits();
            w.h.bridge_ok();
            w.unplug();
            if replug {
                w.plug(REAL_PATH);
            }
            assert_eq!(w.state(), "RELEASED", "{name}：結算前");
            assert_eq!(w.opened, Vec::<String>::new(), "{name}：結算前不得另開");
            w.settle(if saved {
                Outcome::Opened
            } else {
                Outcome::Cancelled
            });
            let reply = w.take_reply(name);
            assert_eq!(reply.is_ok(), saved, "{name}：{reply:?}");
            if replug {
                w.assert_reopened_once(name, REAL_PATH);
            } else if saved {
                w.assert_settled_detached(name, "DEVICE_REMOVED");
            } else {
                assert_eq!(w.state(), "RELEASED", "{name}：最終狀態");
                assert_eq!(w.last_error(), "RELEASED", "{name}：last_error");
                assert_eq!(w.live, 0, "{name}：handle 已關閉");
            }
            w.assert_single(name);
        });
    }
    // 改指的 `DeviceDetached` 已到、`DeviceAttached` 未到時開埠成功：舊路徑的 handle 不得接手。
    table.cell("改指兩個事件之間開埠成功".into(), || {
        let mut w = World::released_attach();
        w.feed(ControlEvent::DeviceDetached {
            by_id: DEVICE_BY_ID.into(),
            reason: DetachReason::Rebound,
        });
        w.settle(Outcome::Opened);
        w.plug(MOVED);
        assert_eq!(w.state(), "RELEASED");
        assert_eq!(w.live, 0, "舊路徑的 handle 已關閉");
        assert_eq!(w.opened, Vec::<String>::new());
    });
    table.finish();
}

/// O4：`DETACHED`（沒有開埠在途）收到拔除寫 `DEVICE_REMOVED`；契約標為終局的錯誤不覆寫。逐一走過契約中允許出現在
/// `DETACHED` 的每一個值，判準直接取自 `contracts/session_last_errors.yaml` 的 `terminal`，不另列清單。同一組值另走
/// `DETACHED` 上開埠在途時的拔除（O2 與 O4 重疊）。
#[test]
fn v053_detached_removal_records_device_removed_unless_terminal() {
    let contract = common::repo_path("contracts/session_last_errors.yaml");
    let contract = safe_load(&std::fs::read_to_string(contract).expect("契約檔")).expect("契約");
    let field = |value: &YValue, key: &str| match value {
        YValue::Map(map) => map.get_str(key).cloned(),
        _ => None,
    };
    let Some(YValue::Seq(values)) = field(&contract, "values") else {
        panic!("契約缺少 values");
    };
    let mut table = Table::new("detached");
    let mut seen = [0usize; 2];
    for value in &values {
        let Some(YValue::Str(name)) = field(value, "value") else {
            panic!("契約值缺少 value");
        };
        let Some(YValue::Seq(states)) = field(value, "states") else {
            panic!("{name} 缺少 states");
        };
        if !states
            .iter()
            .any(|state| matches!(state, YValue::Str(state) if state == "DETACHED"))
        {
            continue;
        }
        let Some(YValue::Bool(terminal)) = field(value, "terminal") else {
            panic!("{name} 缺少 terminal");
        };
        seen[usize::from(terminal)] += 1;
        let error = name.replace(":*", ":OSError");
        table.cell(format!("{error}（terminal={terminal}）"), || {
            let mut h = CoreHarness::new(SHELL_PROFILE);
            h.attach_device();
            h.feed(ControlEvent::BridgeOpened {
                epoch_hint: 0,
                result: Err(OpenFailure::Other(PalError::io(5, "open failed"))),
            });
            h.core.set_last_error_for_test(Some(&error), None);
            h.feed(ControlEvent::DeviceMissing);
            h.feed(ControlEvent::DeviceDetached {
                by_id: DEVICE_BY_ID.into(),
                reason: DetachReason::Removed,
            });
            assert_eq!(text(&h.public()["state"]), "DETACHED");
            let expected = if terminal { &error } else { "DEVICE_REMOVED" };
            assert_eq!(text(&h.public()["last_error"]), expected);
        });
        // 開埠在途時拔除（O2 與 O4 重疊之處）：只有拔除當下仍是 DETACHED 的來源才可能帶著終局錯誤（進入 ATTACHING／
        // RECOVERING 的路徑都先清除 last_error）。這次 attach 沒有生效者照 O4 保留；`device.attach` 已開埠、落盤成功者
        // attach 已生效（正常路徑同時清除 last_error，Python `attach_device` 也在 `:3599` 清除後才落盤），沒有原本的錯誤
        // 可保留，照 O2 寫 `DEVICE_REMOVED`。
        for source in [Source::AttachRpc, Source::AttachCommit, Source::External] {
            for outcome in [Outcome::Opened, Outcome::Cancelled] {
                table.cell(
                    format!("{error}（terminal={terminal}）× {source:?} 在途 × {outcome:?}"),
                    || {
                        let mut w = World::new(source);
                        assert_eq!(w.state(), "DETACHED", "前置：開埠在途時仍為 DETACHED");
                        w.h.core.set_last_error_for_test(Some(&error), None);
                        w.unplug();
                        w.settle(outcome);
                        w.assert_single("在途拔除");
                        let accepted = source == Source::AttachCommit && outcome == Outcome::Opened;
                        let expected = if terminal && !accepted {
                            error.as_str()
                        } else {
                            "DEVICE_REMOVED"
                        };
                        w.assert_settled_detached("在途拔除", expected);
                    },
                );
            }
        }
    }
    assert!(seen[0] > 0 && seen[1] > 0, "兩類都要涵蓋：{seen:?}");
    table.cell("開埠失敗 ATTACH_FAILED".into(), || {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.attach_device();
        h.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(OpenFailure::NotFound),
        });
        h.feed(ControlEvent::DeviceMissing);
        h.feed(ControlEvent::DeviceDetached {
            by_id: DEVICE_BY_ID.into(),
            reason: DetachReason::Removed,
        });
        assert_eq!(text(&h.public()["last_error"]), "DEVICE_REMOVED");
        let effects = h.advance(Duration::from_secs(20));
        assert_eq!(
            open_paths(&effects),
            Vec::<String>::new(),
            "已拔除不再自動重試"
        );
    });
    table.cell("別的 by_id 的拔除不影響本 session".into(), || {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.attach_device();
        h.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(OpenFailure::Other(PalError::io(5, "open failed"))),
        });
        let before = text(&h.public()["last_error"]);
        h.feed(ControlEvent::DeviceDetached {
            by_id: "/fake/other".into(),
            reason: DetachReason::Removed,
        });
        assert_eq!(text(&h.public()["last_error"]), before);
    });
    table.finish();
}

// ---------------------------------------------------------------------------
// manager 層：真的 SessionManager＋可暫停開埠的假裝置
// ---------------------------------------------------------------------------

const RPC: Duration = Duration::from_secs(5);
const RIG_BY_ID: &str = "/s/by-id/usb-A";
const RIG_OLD: &str = "/dev/ttyOLD";
const RIG_REOPENED: &str = "/dev/ttyREOPENED";
const RIG_NEW: &str = "/dev/ttyMOVED";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RigSource {
    /// YAML target 的熱插 attach。
    Hotplug,
    /// `device.attach` RPC。
    AttachRpc,
    /// issue 300 的 NotFound 自動重試。
    I300Retry,
    /// sticky 出生即接管。
    StickyBirth,
    /// sticky session 改指後的重開。
    StickyReopen,
    /// fallback session 重插時的再偵測（W6 外部 attach）。
    External,
}

/// 開埠停在哪裡。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Window {
    /// 已登記帳本、停在開啟裝置。
    Opening,
    /// 開埠效果已發出、尚未登記帳本或取用 handle。
    PreTake,
}

/// 可放行的暫停點；測試失敗（unwind）時也會放行，避免開埠執行緒留住。
struct Pause {
    serial: std::sync::Arc<RigSerial>,
    gate: Option<String>,
    resume: Option<crossbeam_channel::Sender<()>>,
}

impl Pause {
    fn resume(&mut self) {
        if let Some(path) = self.gate.take() {
            self.serial.release_open(&path);
        }
        if let Some(tx) = self.resume.take() {
            let _ = tx.try_send(());
        }
    }
}

impl Drop for Pause {
    fn drop(&mut self) {
        self.resume();
    }
}

/// 已掛上過一次、裝置已拔除的 fallback session：下一次插回走 W6 再偵測。
fn detached_fallback() -> ManagerRig {
    // 模板的登入等待縮短（非 threaded 假時鐘的等待每 10 ms 虛擬時間耗 5 ms 實際時間；收斂邏輯不依賴等待長度）。
    let yaml = manager_yaml(&[])
        .replace("timeout_s: 2.0", "timeout_s: 0.2")
        .replace(
            "    ready_probe: ''\n",
            "    ready_probe: ''\n    timeout_s: 0.2\n",
        );
    assert!(!yaml.contains("timeout_s: 2.0"), "模板改為短等待：{yaml}");
    let m = ManagerRig::with(&yaml, LoadedState::default(), None);
    m.add_device_at(RIG_BY_ID, RIG_OLD);
    m.mgr.update_devices(&m.snapshot());
    assert_eq!(m.wait_profile_source("COM0"), "fallback");
    m.wait_state("COM0", "ATTACHED");
    m.mgr.update_devices(&[]);
    m.wait_state("COM0", "DETACHED");
    m
}

/// 一次性暫停點：測試鉤子、已抵達的通知、放行端（放行端隨測試失敗一起釋放，鉤子不會留住）。
fn gate() -> (
    Box<dyn FnOnce() + Send>,
    Receiver<()>,
    crossbeam_channel::Sender<()>,
) {
    let (enter_tx, enter_rx) = crossbeam_channel::bounded(1);
    let (resume_tx, resume_rx) = crossbeam_channel::bounded::<()>(1);
    let hook = Box::new(move || {
        let _ = enter_tx.send(());
        let _ = resume_rx.recv();
    });
    (hook, enter_rx, resume_tx)
}

/// 測試失敗（unwind）時放行停在關閉點的假裝置。
struct ReleaseClose(sw_pal::fakes::serial::FakeDevice);

impl Drop for ReleaseClose {
    fn drop(&mut self) {
        self.0.release_pause();
    }
}

type AttachThread = std::thread::JoinHandle<Result<PyDict, sw_proto::pycompat::PyErr>>;

struct RigWorld {
    source: RigSource,
    m: ManagerRig,
    pause: Pause,
    by_id: String,
    /// 在途開埠的路徑。
    path: String,
    /// 起始在途開埠之前的 open／close 事件數。
    base: usize,
    attach: Option<AttachThread>,
}

impl RigWorld {
    /// 安裝暫停點、以 `start` 觸發開埠並等它停住。
    fn pause_at(
        m: &ManagerRig,
        window: Window,
        source: RigSource,
        by_id: &str,
        path: &str,
        start: impl FnOnce(),
    ) -> Pause {
        match window {
            Window::Opening => {
                m.serial.block_open(path);
                let pause = Pause {
                    serial: m.serial.clone(),
                    gate: Some(path.into()),
                    resume: None,
                };
                let before = m.serial.open_attempts(path);
                start();
                wait_until("開埠停在閘門", || {
                    m.serial.open_attempts(path) == before + 1
                });
                pause
            }
            Window::PreTake => {
                let (enter_tx, enter_rx) = crossbeam_channel::bounded(1);
                let (resume_tx, resume_rx) = crossbeam_channel::bounded(1);
                let hook = Box::new(move || {
                    let _ = enter_tx.send(());
                    let _ = resume_rx.recv();
                });
                if source == RigSource::External {
                    m.mgr
                        .set_external_attach_pre_register_hook_for_test(by_id, hook);
                } else {
                    m.mgr.set_open_bridge_pre_take_hook_for_test(hook);
                }
                let pause = Pause {
                    serial: m.serial.clone(),
                    gate: None,
                    resume: Some(resume_tx),
                };
                start();
                enter_rx.recv_timeout(RPC).expect("開埠停在登記前");
                pause
            }
        }
    }

    fn new(source: RigSource, window: Window) -> RigWorld {
        let sticky = || {
            let mut loaded = LoadedState::default();
            loaded
                .profile_detected
                .insert(RIG_BY_ID.to_string(), "t".to_string());
            let m = ManagerRig::with(&manager_yaml(&[]), loaded, None);
            let device = m.add_device_at(RIG_BY_ID, RIG_OLD);
            install_shell_replies(&device);
            m
        };
        let mut path = RIG_OLD.to_string();
        let mut attach = None;
        let mut base = 0;
        let (m, pause) = match source {
            RigSource::Hotplug => {
                let m = ManagerRig::single_target(SHELL_PROFILE);
                let pause = Self::pause_at(&m, window, source, RIG_BY_ID, &path, || {
                    m.mgr.update_devices(&m.snapshot());
                });
                (m, pause)
            }
            RigSource::AttachRpc => {
                let m = ManagerRig::single_target(SHELL_PROFILE);
                m.serial.fail_next_open(
                    RIG_OLD,
                    OpenError::Other(PalError::plain(PalErrorKind::Io, "open failed")),
                );
                m.mgr.update_devices(&m.snapshot());
                m.wait_state("COM0", "DETACHED");
                let sid = m.mgr.resolve("COM0").expect("COM0");
                let pause = Self::pause_at(&m, window, source, RIG_BY_ID, &path, || {
                    let mgr = m.mgr.clone();
                    attach = Some(std::thread::spawn(move || {
                        mgr.route(&sid, SessionRequest::DeviceAttach { force: true }, RPC)
                    }));
                });
                (m, pause)
            }
            RigSource::I300Retry => {
                let m = ManagerRig::single_target(SHELL_PROFILE).ready();
                m.serial.fail_next_open(
                    RIG_OLD,
                    OpenError::NotFound(PalError::plain(PalErrorKind::NotFound, "No such device")),
                );
                m.device(RIG_OLD).remove();
                wait_until("I/O 錯誤後重開得到 NotFound", || {
                    m.session_last_error("COM0").as_deref()
                        == Some("ATTACH_FAILED:FileNotFoundError")
                });
                // 同一個假裝置重新出現：`install_shell_replies` 的 prompt 回應只送一次、已在第一次登入用掉，改為常駐回應。
                let device = m.serial.add_device(RIG_OLD);
                device.on_tx_match("^$", Box::new(|_| b"root@t:/# ".to_vec()));
                base = m.events().len();
                let pause = Self::pause_at(&m, window, source, RIG_BY_ID, &path, || {
                    m.clock.advance(Duration::from_secs(1));
                });
                (m, pause)
            }
            RigSource::StickyBirth => {
                assert_eq!(window, Window::PreTake, "出生即接管的 handle 已由帳本持有");
                let m = sticky();
                let pause = Self::pause_at(&m, window, source, RIG_BY_ID, &path, || {
                    m.mgr.update_devices(&m.snapshot());
                });
                (m, pause)
            }
            RigSource::StickyReopen => {
                let m = sticky();
                m.mgr.update_devices(&m.snapshot());
                m.wait_state("COM0", "READY");
                path = RIG_REOPENED.to_string();
                let pause = Self::pause_at(&m, window, source, RIG_BY_ID, &path, || {
                    m.retarget_by_id_no_wait(RIG_BY_ID, RIG_REOPENED);
                });
                (m, pause)
            }
            RigSource::External => {
                let m = detached_fallback();
                base = m.events().len();
                let pause = Self::pause_at(&m, window, source, RIG_BY_ID, &path, || {
                    m.mgr.update_devices(&m.snapshot());
                });
                (m, pause)
            }
        };
        RigWorld {
            source,
            m,
            pause,
            by_id: RIG_BY_ID.into(),
            path,
            base,
            attach,
        }
    }

    /// 接回後的狀態：fallback session 的裝置沒有 prompt 回應時停在 ATTACHED，其他來源登入成 READY。
    fn reconnected(&self) -> &'static str {
        if self.source == RigSource::External {
            "ATTACHED"
        } else {
            "READY"
        }
    }

    /// 以新路徑插回。fallback session 的裝置在新路徑同樣沒有 prompt 回應；其他來源的可登入。
    fn replug_new(&self) {
        if self.source != RigSource::External {
            self.m.retarget_by_id_no_wait(&self.by_id, RIG_NEW);
            return;
        }
        self.m.serial.add_device(RIG_NEW);
        let mut online = self.m.snapshot();
        for (by_id, info) in &mut online {
            if *by_id == self.by_id {
                info.real_path = RIG_NEW.to_string();
            }
        }
        self.m.mgr.update_devices(&online);
    }

    /// actor 已處理完先前送出的所有控制事件。
    fn barrier(&self) {
        let sid = self.m.mgr.resolve("COM0").expect("COM0");
        self.m
            .mgr
            .route(&sid, SessionRequest::GetState, RPC)
            .expect("actor 屏障");
    }

    fn state(&self) -> String {
        self.m.state_of("COM0").unwrap_or_default()
    }

    fn last_error(&self) -> String {
        self.m
            .session_last_error("COM0")
            .unwrap_or_else(|| "None".into())
    }

    /// 起始在途開埠之後，時序中同時開啟的最大 handle 數與結尾仍開啟的數目。
    fn handles(&self) -> (usize, usize) {
        let events = self.m.events();
        let (mut live, mut max) = (0usize, 0usize);
        for (index, event) in events.iter().enumerate() {
            if event.starts_with("open:") {
                live += 1;
                if index >= self.base {
                    max = max.max(live);
                }
            } else if event.starts_with("close:") {
                live = live.saturating_sub(1);
            }
        }
        (max, live)
    }

    /// 等到 `state`／`last_error`、結尾 handle 數與沒有在途作業同時成立。
    fn wait_final(&self, what: &str, state: &str, last_error: &str, live: usize) {
        let settled = || {
            self.state() == state
                && self.last_error() == last_error
                && self.handles().1 == live
                && self.m.mgr.custody_for_test(&self.by_id).is_none()
                && !self.m.mgr.has_inflight_attach_for_test(&self.by_id)
        };
        let deadline = std::time::Instant::now() + RPC;
        while !settled() {
            assert!(
                std::time::Instant::now() < deadline,
                "{what}：等不到 {state}/{last_error}/handle={live}：實際 {}/{}/handle={:?}，時序 {:?}",
                self.state(),
                self.last_error(),
                self.handles(),
                self.m.events()
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        self.barrier();
        assert_eq!(self.state(), state, "{what}：屏障後狀態");
        assert!(
            self.handles().0 <= 1,
            "{what}：同時最多一個 handle：{:?}",
            self.m.events()
        );
    }
}

/// manager 層主表：開埠來源 × 停住的位置 × 期間的裝置事件。
#[test]
fn v053_single_handle_manager_matrix() {
    let mut table = Table::new("manager");
    for (source, window) in [
        (RigSource::Hotplug, Window::Opening),
        (RigSource::Hotplug, Window::PreTake),
        (RigSource::AttachRpc, Window::Opening),
        (RigSource::AttachRpc, Window::PreTake),
        (RigSource::I300Retry, Window::Opening),
        (RigSource::I300Retry, Window::PreTake),
        (RigSource::StickyBirth, Window::PreTake),
        (RigSource::StickyReopen, Window::Opening),
        (RigSource::StickyReopen, Window::PreTake),
        (RigSource::External, Window::Opening),
        (RigSource::External, Window::PreTake),
    ] {
        for event in [
            Event::Unplug,
            Event::ReplugSame,
            Event::ReplugNew,
            Event::Retarget,
        ] {
            let label = format!("{source:?} × {window:?} × {event:?}");
            table.cell(label.clone(), || {
                let mut w = RigWorld::new(source, window);
                let before = w.state();
                let path = w.path.clone();
                let online = w.m.snapshot();
                match event {
                    Event::Unplug => w.m.mgr.update_devices(&[]),
                    Event::ReplugSame => {
                        w.m.mgr.update_devices(&[]);
                        w.m.mgr.update_devices(&online);
                    }
                    Event::ReplugNew => {
                        w.m.mgr.update_devices(&[]);
                        w.replug_new();
                    }
                    Event::Retarget => w.m.retarget_by_id_no_wait(&w.by_id, RIG_NEW),
                    Event::MissingOnly => unreachable!("manager 必定接著送 DeviceDetached"),
                }
                w.barrier();
                if event != Event::Retarget {
                    // O5：在途開埠結算前，清單判定消失不改狀態（出生即接管的 handle 由熱插同步關閉者除外：已結算）。
                    if source != RigSource::StickyBirth {
                        assert_eq!(w.state(), before, "{label}：結算前狀態");
                    }
                }
                assert_eq!(
                    w.m.serial.open_attempts(RIG_NEW),
                    0,
                    "{label}：結算前不得開新路徑"
                );
                w.pause.resume();
                match event {
                    Event::Unplug => w.wait_final(&label, "DETACHED", "DEVICE_REMOVED", 0),
                    Event::ReplugSame | Event::ReplugNew => {
                        w.wait_final(&label, w.reconnected(), "None", 1);
                    }
                    Event::Retarget => {
                        w.wait_final(&label, "DETACHED", "DEVICE_REBOUND_REQUIRED", 0);
                        assert_eq!(
                            w.m.serial.open_attempts(RIG_NEW),
                            0,
                            "{label}：改指不自動開新路徑"
                        );
                    }
                    Event::MissingOnly => unreachable!(),
                }
                if let Some(attach) = w.attach.take() {
                    let reply = attach.join().expect("attach 執行緒").expect("attach 回覆");
                    assert_eq!(
                        reply.get("ok"),
                        Some(&PyValue::Bool(false)),
                        "{label}：{reply:?}"
                    );
                }
                if event == Event::Unplug {
                    // 沒有殘留：重插接回一次。
                    let opens =
                        w.m.events()
                            .iter()
                            .filter(|e| e.starts_with("open:"))
                            .count();
                    w.m.mgr.update_devices(&online);
                    w.wait_final(&label, w.reconnected(), "None", 1);
                    let after =
                        w.m.events()
                            .iter()
                            .filter(|e| e.starts_with("open:"))
                            .count();
                    assert_eq!(after, opens + 1, "{label}：重插只開一次 {path}");
                }
            });
        }
    }
    table.finish();
}

/// 插回時起的再偵測作業還在收尾，舊的開埠才結算：actor 結算後要求的重新 attach 撞上這個收尾中的作業，不得遺失（O3）。
#[test]
fn v053_single_handle_replug_during_worker_finish() {
    let mut table = Table::new("finish");
    for declined in [true, false] {
        let label = if declined {
            "舊 handle 排空中，再偵測被 actor 拒絕"
        } else {
            "舊開埠已關閉、終態未到 actor，插回只通知 actor"
        };
        table.cell(label.into(), || {
            let m = detached_fallback();
            let device = m.device(RIG_OLD);
            let base = m.events().len();
            let online = m.snapshot();
            let w = RigWorld {
                source: RigSource::External,
                pause: Pause {
                    serial: m.serial.clone(),
                    gate: None,
                    resume: None,
                },
                m,
                by_id: RIG_BY_ID.into(),
                path: RIG_OLD.into(),
                base,
                attach: None,
            };
            let mgr = &w.m.mgr;
            let sid = mgr.resolve("COM0").expect("COM0");
            // 正式開埠停在已取得 handle 之後；再偵測作業本身已收尾。
            let (opening, opened, resume_open) = gate();
            if declined {
                mgr.set_open_job_post_commit_hook_for_test(&sid, opening);
            } else {
                mgr.set_open_bridge_post_take_hook_for_test(opening);
            }
            mgr.update_devices(&online);
            opened.recv_timeout(RPC).expect("開埠停在取得 handle 之後");
            wait_until("再偵測作業收尾", || {
                !mgr.has_inflight_attach_for_test(RIG_BY_ID)
            });
            mgr.update_devices(&[]);
            // 舊 handle 停在關閉中（排空回條未到），或已關閉、終態尚未通知 actor。
            let (notify, closed, resume_notify) = gate();
            let _release_close = ReleaseClose(device.clone());
            if declined {
                device.pause_next_close();
            } else {
                mgr.set_custody_close_pre_notify_hook_for_test(RIG_BY_ID, notify);
            }
            resume_open.send(()).expect("放行開埠");
            if declined {
                assert!(device.wait_paused(RPC), "舊 handle 停在關閉中");
                w.m.wait_state("COM0", "DETACHED");
            } else {
                closed.recv_timeout(RPC).expect("舊 handle 已關閉");
            }
            // 插回：新的再偵測作業停在收尾、尚未移出在途表。
            let (finish, finishing, resume_finish) = gate();
            mgr.set_finish_attach_op_pre_lock_hook_for_test(RIG_BY_ID, finish);
            mgr.update_devices(&online);
            finishing.recv_timeout(RPC).expect("插回的作業停在收尾");
            // 舊開埠結算：等 actor 執行下一個效果（重新 attach）之後才放行收尾。
            let (seen_tx, seen_rx) = crossbeam_channel::bounded(1);
            mgr.set_executor_unwind_hook_for_test(
                &sid,
                Box::new(move || {
                    let _ = seen_tx.send(());
                }),
            );
            if declined {
                device.release_pause();
            } else {
                resume_notify.send(()).expect("放行終態通知");
            }
            seen_rx.recv_timeout(RPC).expect("actor 要求重新 attach");
            w.barrier();
            resume_finish.send(()).expect("放行收尾");
            w.wait_final(label, "ATTACHED", "None", 1);
        });
    }
    table.finish();
}

/// 拔除又插回後，release／shutdown 先於在途開埠的結算到達：停止為準，結算後不得再接回。
#[test]
fn v053_single_handle_replug_yields_to_stop() {
    let mut table = Table::new("stop");
    for source in [RigSource::Hotplug, RigSource::External] {
        for window in [Window::Opening, Window::PreTake] {
            for shutdown in [false, true] {
                let label = format!("{source:?} × {window:?} × shutdown={shutdown}");
                table.cell(label.clone(), || {
                    let mut w = RigWorld::new(source, window);
                    let online = w.m.snapshot();
                    w.m.mgr.update_devices(&[]);
                    w.m.mgr.update_devices(&online);
                    w.barrier();
                    let attempts = w.m.serial.open_attempts(RIG_OLD);
                    if shutdown {
                        let deadline = std::time::Instant::now() + RPC;
                        let drain = w.m.mgr.shutdown_phase1(deadline);
                        w.pause.resume();
                        let drained = w.m.mgr.shutdown_phase2(drain);
                        assert!(
                            drained.iter().all(|(_, drained)| *drained),
                            "{label}：期限內排空：{drained:?}"
                        );
                        wait_until("在途作業結束、handle 全部關閉", || {
                            w.handles().1 == 0 && !w.m.mgr.has_inflight_attach_for_test(RIG_BY_ID)
                        });
                        assert!(w.handles().0 <= 1, "{label}：{:?}", w.m.events());
                    } else {
                        let mgr = w.m.mgr.clone();
                        let sid = mgr.resolve("COM0").expect("COM0");
                        let reply = std::thread::spawn(move || mgr.route(&sid, release(), RPC));
                        wait_until("release 已由 actor 受理", || {
                            matches!(w.state().as_str(), "RECOVERING" | "RELEASED")
                        });
                        w.pause.resume();
                        let reply = reply.join().expect("release 執行緒").expect("release");
                        assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{reply:?}");
                        w.wait_final(&label, "RELEASED", "RELEASED", 0);
                    }
                    // 一般開埠停在登記之前者，放行後仍會開一次再關閉；W6 作業見取消即不開。
                    let pending =
                        usize::from(window == Window::PreTake && source == RigSource::Hotplug);
                    assert!(
                        w.m.serial.open_attempts(RIG_OLD) <= attempts + pending,
                        "{label}：停止後不得再接回：{:?}",
                        w.m.events()
                    );
                });
            }
        }
    }
    table.finish();
}

// ---------------------------------------------------------------------------
// 上一輪審查的四個缺陷（V053-decd40e-1～4）各一支具名回歸；兩支窮舉同樣找得到，這裡固定成最短的事件順序。
// ---------------------------------------------------------------------------

/// V053-decd40e-1：`DETACHED` 上的 `device.attach` 開埠在途時收到 clear／shutdown。停止流程接手在途開埠時，等待中的 attach
/// 一律回 SESSION_RECOVERING（同 `state_committed` 的 AttachCommit 與 Python `attach_device`），不殘留在途標記；clear
/// 結算後依 O3 以在線路徑重開一次，shutdown 不得讓 attach 只拿到「actor 已結束」。
#[test]
fn v053_decd40e_1_attach_rpc_answered_when_stop_takes_over_open() {
    let mut table = Table::new("decd40e-1");
    for outcome in [Outcome::Opened, Outcome::Cancelled] {
        for clear_first in [true, false] {
            let order = if clear_first {
                "clear→拔→插"
            } else {
                "拔→插→clear"
            };
            table.cell(format!("AttachRpc × {order} × {outcome:?}"), || {
                let mut w = World::new(Source::AttachRpc);
                let path = w.path.clone();
                let clear = if clear_first {
                    let rx = w.rpc(SessionRequest::Clear);
                    w.unplug();
                    w.plug(&path);
                    rx
                } else {
                    w.unplug();
                    w.plug(&path);
                    w.rpc(SessionRequest::Clear)
                };
                w.settle(outcome);
                let reply = w.take_reply(order).expect("attach 的回覆");
                assert_eq!(
                    error_code(&reply),
                    "SESSION_RECOVERING",
                    "{order}：{reply:?}"
                );
                assert!(clear.try_recv().is_ok(), "{order}：clear 必須回覆");
                w.assert_reopened_once(order, &path);
            });
        }
        for replug in [false, true] {
            let what = format!("AttachRpc × 拔（插回={replug}）→shutdown × {outcome:?}");
            table.cell(what.clone(), || {
                let mut w = World::new(Source::AttachRpc);
                let path = w.path.clone();
                w.unplug();
                if replug {
                    w.plug(&path);
                }
                let (tx, rx) = crossbeam_channel::bounded(1);
                w.feed(ControlEvent::Shutdown { reply: tx });
                w.settle(outcome);
                let reply = w
                    .take_reply(&what)
                    .expect("attach 收到結構化錯誤，不是 actor 結束");
                assert_eq!(error_code(&reply), "SESSION_RECOVERING", "{reply:?}");
                assert!(rx.try_recv().is_ok(), "shutdown 必須回覆");
                assert_eq!(w.opened, Vec::<String>::new(), "shutdown 後不得另開");
                assert_eq!(w.live, 0, "shutdown 後沒有殘留 handle");
            });
        }
    }
    table.finish();
}

/// 以既有 fallback session 組一個不暫停任何開埠的 `RigWorld`（具名回歸自行安裝暫停點）。
fn fallback_world() -> RigWorld {
    let m = detached_fallback();
    let base = m.events().len();
    RigWorld {
        source: RigSource::External,
        pause: Pause {
            serial: m.serial.clone(),
            gate: None,
            resume: None,
        },
        m,
        by_id: RIG_BY_ID.into(),
        path: RIG_OLD.into(),
        base,
        attach: None,
    }
}

/// V053-decd40e-2：fallback session 的開埠在途時拔除，成功的開埠依 O2 立即關閉（舊 handle 排空中），插回的再偵測被拒絕、
/// 記下欠重開；回條到達前收到 clear（或 `recover --force`）。clear 的重新 attach 同樣因排空中被拒絕，這時 session 已是
/// `ATTACHING`（`reattach_pending`），仍要記下欠重開，回條到達後接回（Q1、Q5），不得停在 0 handle 的 ATTACHING。
#[test]
fn v053_decd40e_2_clear_during_retired_drain_reattaches_after_close() {
    let mut table = Table::new("decd40e-2");
    for (name, request) in [
        ("clear", SessionRequest::Clear),
        (
            "recover --force",
            SessionRequest::Recover {
                timeout_s: 1.0,
                force: true,
            },
        ),
    ] {
        table.cell(name.into(), || {
            let w = fallback_world();
            let mgr = w.m.mgr.clone();
            let sid = mgr.resolve("COM0").expect("COM0");
            let device = w.m.device(RIG_OLD);
            let online = w.m.snapshot();
            // 正式開埠停在取得 handle 之後。
            let (opening, opened, resume_open) = gate();
            mgr.set_open_job_post_commit_hook_for_test(&sid, opening);
            mgr.update_devices(&online);
            opened.recv_timeout(RPC).expect("開埠停在取得 handle 之後");
            wait_until("再偵測作業收尾", || {
                !mgr.has_inflight_attach_for_test(RIG_BY_ID)
            });
            // 拔除：成功交回的 handle 依 O2 立即關閉，停在關閉中（排空回條未到）。
            mgr.update_devices(&[]);
            let _release_close = ReleaseClose(device.clone());
            device.pause_next_close();
            resume_open.send(()).expect("放行開埠");
            assert!(device.wait_paused(RPC), "舊 handle 停在關閉中");
            w.m.wait_state("COM0", "DETACHED");
            assert_eq!(
                mgr.retired_drains_for_test(&sid).len(),
                1,
                "前置：舊 handle 在排空"
            );
            // 插回：再偵測被拒絕（排空中），作業收尾。
            mgr.update_devices(&online);
            wait_until("插回的再偵測作業收尾", || {
                !mgr.has_inflight_attach_for_test(RIG_BY_ID)
            });
            w.barrier();
            // 回條到達前收到 clear：它要求的重新 attach 由 executor 在屏障前起好作業，作業同樣被拒絕後收尾。
            let mgr_rpc = mgr.clone();
            let sid_rpc = sid.clone();
            let rpc = std::thread::spawn(move || mgr_rpc.route(&sid_rpc, request, RPC));
            wait_until("clear 已由 actor 受理", || w.state() == "ATTACHING");
            w.barrier();
            wait_until("clear 的再偵測作業收尾", || {
                !mgr.has_inflight_attach_for_test(RIG_BY_ID)
            });
            w.barrier();
            assert_eq!(
                mgr.retired_drains_for_test(&sid).len(),
                1,
                "{name}：舊 handle 仍在排空"
            );
            device.release_pause();
            w.wait_final(name, "ATTACHED", "None", 1);
            let reply = rpc.join().expect("RPC 執行緒").expect("RPC 回覆");
            assert_eq!(
                reply.get("ok"),
                Some(&PyValue::Bool(true)),
                "{name}：{reply:?}"
            );
        });
    }
    table.finish();
}

/// V053-decd40e-3：fallback session 的 W6 再偵測停在開啟舊路徑時裝置改指，舊節點的開啟接著回 NotFound（改指使舊節點消失的
/// 正常結果）。已被改指取消的作業不得再補送 `DeviceAttached`：收斂在 DETACHED＋DEVICE_REBOUND_REQUIRED、不開新路徑
/// （issue 384／BC-40 第 4 點，Q6）。拔除後插回新路徑時則由作業收尾統一接回，新路徑恰好開一次（Q5）。
#[test]
fn v053_decd40e_3_cancelled_external_attach_does_not_reannounce() {
    let mut table = Table::new("decd40e-3");
    for replug in [false, true] {
        let label = if replug {
            "拔→插回新路徑"
        } else {
            "改指"
        };
        table.cell(label.into(), || {
            let mut w = RigWorld::new(RigSource::External, Window::Opening);
            if replug {
                w.m.mgr.update_devices(&[]);
                w.replug_new();
            } else {
                w.m.retarget_by_id_no_wait(&w.by_id, RIG_NEW);
            }
            w.barrier();
            assert_eq!(
                w.m.serial.open_attempts(RIG_NEW),
                0,
                "{label}：結算前不得開新路徑"
            );
            w.m.serial.fail_next_open(
                RIG_OLD,
                OpenError::NotFound(PalError::plain(PalErrorKind::NotFound, "No such device")),
            );
            w.pause.resume();
            if replug {
                w.wait_final(label, "ATTACHED", "None", 1);
                assert_eq!(
                    w.m.serial.open_attempts(RIG_NEW),
                    1,
                    "{label}：新路徑恰好開一次：{:?}",
                    w.m.events()
                );
            } else {
                w.wait_final(label, "DETACHED", "DEVICE_REBOUND_REQUIRED", 0);
                assert_eq!(
                    w.m.serial.open_attempts(RIG_NEW),
                    0,
                    "{label}：改指不自動開新路徑：{:?}",
                    w.m.events()
                );
            }
        });
    }
    table.finish();
}

/// V053-decd40e-4：W6 再偵測被受理、停在開啟舊路徑時裝置改指，作業被取消並結算帳本，停在移出在途表之前；這時操作者 clear。
/// clear 的重新 attach 撞上這個收尾中的作業，記在它上面；之前受理過的外部 attach 不得吞掉這個要求，作業收尾後以目前的
/// 路徑接回一次（Q5；clear 是新的使用者操作，Q6 的保護解除）。
#[test]
fn v053_decd40e_4_clear_during_cancelled_external_finish_reattaches() {
    let mut w = RigWorld::new(RigSource::External, Window::Opening);
    let mgr = w.m.mgr.clone();
    let sid = mgr.resolve("COM0").expect("COM0");
    w.m.retarget_by_id_no_wait(&w.by_id, RIG_NEW);
    w.barrier();
    assert!(
        mgr.has_inflight_attach_for_test(RIG_BY_ID),
        "前置：作業在途"
    );
    let (hook, entered, resume) = gate();
    mgr.set_finish_attach_op_pre_lock_hook_for_test(RIG_BY_ID, hook);
    w.pause.resume();
    entered
        .recv_timeout(RPC)
        .expect("被取消的作業走到收尾、尚未移出在途表");
    wait_until("改指後收斂", || {
        w.state() == "DETACHED" && w.last_error() == "DEVICE_REBOUND_REQUIRED"
    });
    assert_eq!(
        w.m.serial.open_attempts(RIG_NEW),
        0,
        "前置：改指不自動開新路徑"
    );
    let reply = mgr.route(&sid, SessionRequest::Clear, RPC).expect("clear");
    assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{reply:?}");
    // 屏障：clear 與它要求的重新 attach（executor 執行的效果）都已處理。
    w.barrier();
    resume.send(()).expect("放行收尾");
    // clear 後的重新 attach 以既有 profile 探測 prompt；新路徑的假裝置沒有 prompt 回應，接上後停在 ATTACHED＋PROMPT_UNAVAILABLE。
    w.wait_final("clear 後接回", "ATTACHED", "PROMPT_UNAVAILABLE", 1);
    assert_eq!(
        w.m.serial.open_attempts(RIG_NEW),
        1,
        "clear 後以目前路徑接回一次：{:?}",
        w.m.events()
    );
}

/// manager 窮舉加深一層（停住期間 3 個事件）才找到的順序：W6 再偵測停在開啟舊路徑時拔除又插回、接著改指，作業已被取消、
/// 帳本紀錄還在結算；這時操作者 clear。clear 的再解析撞上還在結算的紀錄（`is_open_blocked`），要和在途去重一樣記在作業上，
/// 作業收尾後以目前路徑接回一次（Q1、Q5），不得停在 0 handle 的 ATTACHING。
#[test]
fn v053_clear_while_cancelled_external_record_settles_reattaches() {
    let mut w = RigWorld::new(RigSource::External, Window::Opening);
    let mgr = w.m.mgr.clone();
    let sid = mgr.resolve("COM0").expect("COM0");
    let online = w.m.snapshot();
    mgr.update_devices(&[]);
    mgr.update_devices(&online);
    w.m.retarget_by_id_no_wait(&w.by_id, RIG_NEW);
    w.barrier();
    assert!(
        mgr.has_inflight_attach_for_test(RIG_BY_ID),
        "前置：被取消的作業仍停在開啟"
    );
    let reply = mgr.route(&sid, SessionRequest::Clear, RPC).expect("clear");
    assert_eq!(reply.get("ok"), Some(&PyValue::Bool(true)), "{reply:?}");
    // 屏障：clear 與它要求的再解析（executor 執行的效果）都已處理。
    w.barrier();
    w.pause.resume();
    // 同 decd40e-4：clear 後的重新 attach 探測 prompt，新路徑的假裝置沒有 prompt 回應。
    w.wait_final("clear 後接回", "ATTACHED", "PROMPT_UNAVAILABLE", 1);
    assert_eq!(
        w.m.serial.open_attempts(RIG_NEW),
        1,
        "clear 後以目前路徑接回一次：{:?}",
        w.m.events()
    );
}

// ---------------------------------------------------------------------------
// manager 層有界窮舉（docs/session-convergence.md 第 7.2 節；rulings v053「收斂規則」Q1～Q7）
// ---------------------------------------------------------------------------

/// 窮舉的 RPC 期限：比 actor 的停止期限（3 s）長，遺失的回覆以 `internal timeout` 現形。
const EXPLORE_RPC: Duration = Duration::from_secs(4);

/// 開埠停住期間（或 worker 收尾停住期間）送達的事件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MEv {
    Unplug,
    ReplugSame,
    ReplugNew,
    Retarget,
    Clear,
    Release,
}

const MEVENTS: [MEv; 6] = [
    MEv::Unplug,
    MEv::ReplugSame,
    MEv::ReplugNew,
    MEv::Retarget,
    MEv::Clear,
    MEv::Release,
];

/// 放行後的開埠結果（只有停在 `Opening` 的開埠可以注入失敗）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MOpen {
    Ok,
    NotFound,
}

/// 一格：來源 × 停住位置 × 停住期間的事件 × 放行後的開埠結果 × 作業收尾停住期間的事件。
#[derive(Clone, Debug)]
struct MCell {
    source: RigSource,
    window: Window,
    pre: Vec<MEv>,
    open: MOpen,
    post: Option<MEv>,
}

/// 停住期間的事件數上限（預設 2）；`SW_V053_MGR_DEPTH` 可覆寫，用於確認「再加一層不再出現新的違反類別」。
fn mgr_depth() -> usize {
    std::env::var("SW_V053_MGR_DEPTH")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(2)
}

/// 窮舉的格子：停住期間 1～[`mgr_depth`] 個事件；`Opening` 另枚舉 NotFound；W6 外部 attach 另枚舉「作業收尾停住時送
/// clear」。
fn manager_cells() -> Vec<MCell> {
    let bases = [
        (RigSource::Hotplug, Window::Opening),
        (RigSource::Hotplug, Window::PreTake),
        (RigSource::AttachRpc, Window::Opening),
        (RigSource::AttachRpc, Window::PreTake),
        (RigSource::I300Retry, Window::Opening),
        (RigSource::I300Retry, Window::PreTake),
        (RigSource::StickyBirth, Window::PreTake),
        (RigSource::StickyReopen, Window::Opening),
        (RigSource::StickyReopen, Window::PreTake),
        (RigSource::External, Window::Opening),
        (RigSource::External, Window::PreTake),
    ];
    // 依長度逐層產生：相鄰事件不重複、release 只能在最後、新路徑（插回新路徑或改指）最多出現一次。
    let mut pres: Vec<Vec<MEv>> = Vec::new();
    let mut layer: Vec<Vec<MEv>> = vec![Vec::new()];
    for _ in 0..mgr_depth() {
        let mut next = Vec::new();
        for seq in &layer {
            if seq.last() == Some(&MEv::Release) {
                continue;
            }
            let has_new = seq
                .iter()
                .any(|ev| matches!(ev, MEv::ReplugNew | MEv::Retarget));
            for ev in MEVENTS {
                if seq.last() == Some(&ev)
                    || has_new && matches!(ev, MEv::ReplugNew | MEv::Retarget)
                {
                    continue;
                }
                let mut longer = seq.clone();
                longer.push(ev);
                next.push(longer);
            }
        }
        pres.extend(next.iter().cloned());
        layer = next;
    }
    let mut cells = Vec::new();
    for (source, window) in bases {
        let opens: &[MOpen] = if window == Window::Opening {
            &[MOpen::Ok, MOpen::NotFound]
        } else {
            &[MOpen::Ok]
        };
        let posts: &[Option<MEv>] = if source == RigSource::External {
            &[None, Some(MEv::Clear)]
        } else {
            &[None]
        };
        for pre in &pres {
            for open in opens {
                for post in posts {
                    cells.push(MCell {
                        source,
                        window,
                        pre: pre.clone(),
                        open: *open,
                        post: *post,
                    });
                }
            }
        }
    }
    cells
}

/// 檢查器的簿記：目前在線的路徑、Q5 的義務、Q6 的保護。
struct MBook {
    online: Option<String>,
    /// 消失又出現或 clear 之後（Q5）。
    owe: bool,
    /// 改指之後、沒有新的使用者操作（Q6）。
    guard: bool,
    released: bool,
    rpcs: Vec<(&'static str, AttachThread)>,
    /// 最後一段連續的 clear（RPC 序號、受理時的 Q5 義務），以及這段 clear 之前的（義務、保護）。
    clears: Vec<(usize, bool)>,
    before_clears: (bool, bool),
}

impl RigWorld {
    fn route_async(&self, req: SessionRequest) -> AttachThread {
        let mgr = self.m.mgr.clone();
        let sid = mgr.resolve("COM0").expect("COM0");
        std::thread::spawn(move || mgr.route(&sid, req, EXPLORE_RPC))
    }

    fn apply(&self, ev: MEv, book: &mut MBook) {
        if ev != MEv::Clear {
            // 之後的裝置事件或 release 重設義務與保護，之前的 clear 不再影響判定。
            book.clears.clear();
        }
        match ev {
            MEv::Unplug => {
                self.m.mgr.update_devices(&[]);
                book.online = None;
                book.owe = false;
                book.guard = false;
            }
            MEv::ReplugSame => {
                let path = book.online.clone().unwrap_or_else(|| self.path.clone());
                let mut online = self.m.snapshot();
                self.m.mgr.update_devices(&[]);
                for (by_id, info) in &mut online {
                    if *by_id == self.by_id {
                        info.real_path = path.clone();
                    }
                }
                self.m.mgr.update_devices(&online);
                book.online = Some(path);
                book.owe = true;
                book.guard = false;
            }
            MEv::ReplugNew => {
                self.m.mgr.update_devices(&[]);
                self.replug_new();
                book.online = Some(RIG_NEW.into());
                book.owe = true;
                book.guard = false;
            }
            MEv::Retarget => {
                // 裝置離線時出現在新路徑是插回（Q5），在線時才是改指（Q6）。
                let replug = book.online.is_none();
                self.m.retarget_by_id_no_wait(&self.by_id, RIG_NEW);
                book.online = Some(RIG_NEW.into());
                book.owe = replug;
                book.guard = !replug;
            }
            MEv::Clear => {
                // manager 的 clear 先查一次 GetState 再送 Clear：兩次都在入列後停住，確認 Clear 已入列後才放行，再以排在它
                // 之後的查詢當屏障（actor 依序處理，Clear 與它發出的效果都已執行），之後的事件順序才確定。
                let mgr = &self.m.mgr;
                let (queried, resume_query) = mgr
                    .pause_after_next_request_send_for_test("COM0")
                    .expect("COM0");
                book.rpcs
                    .push(("clear", self.route_async(SessionRequest::Clear)));
                queried.recv_timeout(RPC).expect("clear 的 GetState 入列");
                let (sent, resume_sent) = mgr
                    .pause_after_next_request_send_for_test("COM0")
                    .expect("COM0");
                resume_query.send(()).expect("放行 GetState");
                // 已 RELEASED 等早退分支不會送出 Clear：等到 Clear 入列或 clear 已結束（兩者必有其一），不以期限判定。
                let deadline = std::time::Instant::now() + EXPLORE_RPC;
                loop {
                    if sent.try_recv().is_ok() {
                        resume_sent.send(()).expect("放行 Clear");
                        break;
                    }
                    if book.rpcs.last().is_some_and(|(_, rpc)| rpc.is_finished())
                        || std::time::Instant::now() >= deadline
                    {
                        drop(resume_sent);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
                self.barrier_soft();
                if !book.released {
                    // 被拒絕的 clear（例如改指的停止待決時回 SESSION_RECOVERING，Python `clear_session` 遇待決 drain 同樣
                    // 拒絕）不是已生效的使用者操作：先照受理記下，回覆取回後再依結果還原（與 actor 層窮舉相同的判定；回覆
                    // 何時到達不影響結果）。
                    if book.clears.is_empty() {
                        book.before_clears = (book.owe, book.guard);
                    }
                    book.clears
                        .push((book.rpcs.len() - 1, book.online.is_some()));
                    book.owe = book.online.is_some();
                    book.guard = false;
                }
            }
            MEv::Release => {
                book.rpcs.push(("release", self.route_async(release())));
                // release 被受理（RECOVERING／RELEASED）或已回覆才繼續。
                let deadline = std::time::Instant::now() + RPC;
                while !matches!(self.state().as_str(), "RECOVERING" | "RELEASED")
                    && !book.rpcs.last().is_some_and(|(_, rpc)| rpc.is_finished())
                    && std::time::Instant::now() < deadline
                {
                    std::thread::sleep(Duration::from_millis(2));
                }
                book.released = true;
                book.owe = false;
                book.guard = false;
            }
        }
    }

    /// 不 panic 的屏障：actor 停住（例如等開埠結算的 release）時查詢可能逾時，略過即可。
    fn barrier_soft(&self) {
        let sid = self.m.mgr.resolve("COM0").expect("COM0");
        let _ = self
            .m
            .mgr
            .route(&sid, SessionRequest::GetState, Duration::from_millis(300));
    }

    /// 靜止：沒有 attach 作業、帳本沒有紀錄、狀態不在 ATTACHING／RECOVERING。回傳是否在期限內靜止。
    fn settle_quiet(&self) -> bool {
        let quiet = || {
            // 背景工作（開埠工作者、attach worker）送出最後一個事件之前不算靜止：例如開埠工作已結算帳本紀錄、`BridgeOpened`
            // 還沒送出的窗口。
            self.m.mgr.background_idle_for_test()
                && !self.m.mgr.has_inflight_attach_for_test(&self.by_id)
                && self.m.mgr.custody_for_test(&self.by_id).is_none()
                && !matches!(self.state().as_str(), "ATTACHING" | "RECOVERING")
        };
        let deadline = std::time::Instant::now() + EXPLORE_RPC;
        loop {
            if quiet() {
                self.barrier_soft();
                if quiet() {
                    return true;
                }
            }
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// 執行一格，回傳違反（類別、細節）。
fn run_manager_cell(cell: &MCell) -> Vec<(String, String)> {
    let mut w = RigWorld::new(cell.source, cell.window);
    let mut book = MBook {
        online: Some(w.path.clone()),
        owe: false,
        guard: false,
        released: false,
        rpcs: Vec::new(),
        clears: Vec::new(),
        before_clears: (false, false),
    };
    if let Some(attach) = w.attach.take() {
        book.rpcs.push(("device_attach", attach));
    }
    let trace = std::env::var_os("SW_V053_MGR_ONLY").is_some();
    let traced = std::time::Instant::now();
    let show = |w: &RigWorld, what: &str| {
        if trace {
            w.barrier_soft();
            eprintln!(
                "MTRACE {:?} mono={:?} {what}: state={} last_error={} inflight={} custody={:?} events={:?}",
                traced.elapsed(),
                Duration::from_nanos(sw_pal::traits::Clock::mono_ns(&*w.m.clock)),
                w.state(),
                w.last_error(),
                w.m.mgr.has_inflight_attach_for_test(&w.by_id),
                w.m.mgr.custody_for_test(&w.by_id),
                w.m.events()
            );
        }
    };
    show(&w, "start");
    for ev in &cell.pre {
        w.apply(*ev, &mut book);
        show(&w, &format!("{ev:?}"));
    }
    if cell.open == MOpen::NotFound {
        w.m.serial.fail_next_open(
            &w.path,
            OpenError::NotFound(PalError::plain(PalErrorKind::NotFound, "No such device")),
        );
    }
    let finish = cell.post.map(|_| {
        // 收尾停住的格子只用在作業本身就是開埠者的來源（W6 外部 attach）：作業在途、停在開埠閘門或登記前。熱插等來源的
        // attach worker 只送通知、在停住點之前就已收尾，收尾鉤子會改由之後才起的作業觸發而失去決定性，故不產生這種格子。
        assert!(
            w.m.mgr.has_inflight_attach_for_test(&w.by_id),
            "收尾停住的格子需要在途的 attach 作業"
        );
        let (hook, entered, resume) = gate();
        w.m.mgr
            .set_finish_attach_op_pre_lock_hook_for_test(&w.by_id, hook);
        (entered, resume)
    });
    let new_attempts_at_guard = w.m.serial.open_attempts(RIG_NEW);
    w.pause.resume();
    if let (Some((entered, resume)), Some(post)) = (finish, cell.post) {
        // 作業收尾停住時送達事件。安裝鉤子時作業必在途（見上方斷言），停在閘門或登記前，放行後必走到收尾。
        entered
            .recv_timeout(EXPLORE_RPC)
            .expect("在途的 attach 作業走到收尾");
        w.apply(post, &mut book);
        let _ = resume.try_send(());
    }
    let quiet = w.settle_quiet();
    show(&w, "settled");
    if trace {
        eprintln!("MTRACE warnings={:?}", w.m.warnings());
        let sleeps = w.m.clock.sleeps_s();
        let slices = sleeps.iter().filter(|s| (**s - 0.01).abs() < 1e-9).count();
        let others: Vec<_> = sleeps
            .iter()
            .filter(|s| (**s - 0.01).abs() >= 1e-9)
            .collect();
        eprintln!("MTRACE sleeps: 10ms 片 {slices} 個、其他 {others:?}");
    }
    let mut violations = Vec::new();
    let detail = |w: &RigWorld| {
        format!(
            "state={} last_error={} inflight={} custody={:?} events={:?}",
            w.state(),
            w.last_error(),
            w.m.mgr.has_inflight_attach_for_test(&w.by_id),
            w.m.mgr.custody_for_test(&w.by_id),
            w.m.events()
        )
    };
    if !quiet {
        let state = w.state();
        if matches!(state.as_str(), "ATTACHING" | "RECOVERING") {
            violations.push((format!("Q1:停在 {state}"), detail(&w)));
        }
        if w.m.mgr.has_inflight_attach_for_test(&w.by_id) {
            violations.push(("Q4:殘留 attach 作業".into(), detail(&w)));
        }
        if !w.m.mgr.background_idle_for_test() {
            violations.push(("Q4:背景工作沒有結束".into(), detail(&w)));
        }
        if w.m.mgr.custody_for_test(&w.by_id).is_some() {
            violations.push(("Q4:殘留帳本紀錄".into(), detail(&w)));
        }
    }
    let mut accepted = Vec::new();
    for (label, rpc) in book.rpcs.drain(..) {
        let joined = rpc.join();
        if std::env::var_os("SW_V053_MGR_ONLY").is_some() {
            eprintln!("MREPLY {label}: {joined:?}");
        }
        accepted.push(
            matches!(&joined, Ok(Ok(reply)) if reply.get("ok") == Some(&PyValue::Bool(true))),
        );
        match joined {
            Ok(Ok(_)) => {}
            // 例外也是回覆（Python 的 ValueError）；只有期限到仍沒有回覆才算遺失。
            Ok(Err(error)) if error.message == "internal timeout" => {
                violations.push((format!("Q2:{label} 沒有回覆"), detail(&w)))
            }
            Ok(Err(_)) => {}
            Err(_) => violations.push((format!("Q2:{label} 執行緒 panic"), detail(&w))),
        }
    }
    if !book.clears.is_empty() {
        // 最後一段連續的 clear 依回覆重算：被拒絕者不改變義務與保護。
        (book.owe, book.guard) = book.before_clears;
        for (index, owe) in std::mem::take(&mut book.clears) {
            if accepted[index] {
                book.owe = owe;
                book.guard = false;
            }
        }
    }
    let (max_live, live) = w.handles();
    if max_live > 1 {
        violations.push(("Q3:同時兩個 handle".into(), detail(&w)));
    }
    if book.guard && w.m.serial.open_attempts(RIG_NEW) > new_attempts_at_guard {
        violations.push(("Q6:改指後自動開新路徑".into(), detail(&w)));
    }
    if book.owe && !book.guard && !book.released && book.online.is_some() && live == 0 && quiet {
        violations.push(("Q5:插著卻不接".into(), detail(&w)));
    }
    violations
}

/// manager 層：來源 × 停住位置（登記後開啟中、登記前、作業收尾）× 停住期間的事件 × 開埠結果，放行後推進到靜止再檢查。
///
/// 靜止以明確事件判定（背景工作計數歸零、作業表空、帳本空、狀態離開 ATTACHING／RECOVERING，接著 actor 屏障後再確認一次）；
/// 期限只用來結束停住的格子並記為違反，不以經過的時間判定通過。背景工作計數（`background_idle_for_test`）涵蓋開埠工作者與
/// attach worker：開埠工作已結算帳本紀錄、`BridgeOpened` 還沒送出的窗口不算靜止。
///
/// 檢查：Q1（停在 ATTACHING／RECOVERING）、Q2（RPC 沒有回覆或執行緒 panic）、Q3（時序中同時兩個 handle）、Q4（殘留作業、
/// 帳本紀錄或背景工作）、Q5（消失又出現或 clear 受理後、裝置在線卻 0 handle）、Q6（改指後沒有新的使用者操作卻開了新路徑）。
/// 被拒絕的 clear（回覆 `ok:false`）不改變 Q5／Q6 的判定，與 actor 層相同。Q7（移除前比對 token）在這一層只能由結果
/// 間接觀察（錯移別人的紀錄會表現為 Q3／Q4），沒有直接的格子。
///
/// 深度：停住期間預設最多 2 個事件；`SW_V053_MGR_DEPTH=3` 再加一層（見 `docs/session-convergence.md` 第 7.2 節的數字）。
/// 收尾停住的格子只產生在 W6 外部 attach：熱插等來源的 attach worker 只送通知、在開埠停住點之前就已收尾，收尾鉤子會改由
/// 之後才起的作業觸發而失去決定性（實測這些格子的收尾事件全部沒有送達）。fallback session 的模板登入等待縮短為 0.2 秒
/// （[`detached_fallback`]），收斂邏輯不依賴等待長度。
///
/// 沒有涵蓋：關閉失敗、落盤失敗、bind、OD-63 parked 作業、recover、`session.attach`（actor 層涵蓋）。
#[test]
fn v053_convergence_manager_exhaustive() {
    let begun = std::time::Instant::now();
    let cells = manager_cells();
    let mut found: std::collections::BTreeMap<String, (usize, String, String)> = Default::default();
    let mut all = Vec::new();
    let mut timings = Vec::new();
    // 除錯用：只跑標籤含此字串的格子（例如重現某個最短順序）。
    let only = std::env::var("SW_V053_MGR_ONLY").ok();
    for cell in &cells {
        let label = format!(
            "{:?} × {:?} × {:?} × {:?} × post={:?}",
            cell.source, cell.window, cell.pre, cell.open, cell.post
        );
        if only.as_deref().is_some_and(|only| !label.contains(only)) {
            continue;
        }
        let cell_begun = std::time::Instant::now();
        let result = catch_unwind(AssertUnwindSafe(|| run_manager_cell(cell)));
        timings.push((cell_begun.elapsed(), label.clone()));
        let violations = match result {
            Ok(violations) => violations,
            Err(panic) => {
                let message = panic
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                    .unwrap_or_else(|| "panic".into());
                vec![("PANIC".into(), message)]
            }
        };
        // 每類保留事件最少的一格（停住期間的事件數＋收尾事件）。
        let length = cell.pre.len() + usize::from(cell.post.is_some());
        for (class, detail) in violations {
            all.push((class.clone(), label.clone()));
            let shorter = found
                .get(&class)
                .is_none_or(|(known, _, _)| length < *known);
            if shorter {
                found.insert(class, (length, label.clone(), detail));
            }
        }
    }
    eprintln!(
        "manager 窮舉：停住期間最多 {} 個事件、{} 格、耗時 {:?}",
        mgr_depth(),
        cells.len(),
        begun.elapsed()
    );
    timings.sort();
    for (spent, label) in timings.iter().rev().take(5) {
        eprintln!("MSLOW {spent:?} | {label}");
    }
    for (class, label) in &all {
        eprintln!("MVIOLATION {class} | {label}");
    }
    for (class, (_, label, detail)) in &found {
        eprintln!("MCLASS {class} | 最短 {label} | {detail}");
    }
    assert!(
        found.is_empty(),
        "manager 窮舉：{} 類違反、{} 格（見上方 MVIOLATION／MCLASS 行）",
        found.len(),
        all.len()
    );
}

// ---------------------------------------------------------------------------
// bind 等在途工作逾時之後（Q1、Q5、Q6；docs/session-convergence.md §5.5）
// ---------------------------------------------------------------------------

const BIND_TARGET: &str = "/s/by-id/usb-v053-bind-target";
/// bind 等待期限與逾時後的寬限（`resources::DRAIN_TIMEOUT_MS`）再多 100 ms。
const PAST_DRAIN: Duration = Duration::from_millis(sw_core::resources::DRAIN_TIMEOUT_MS + 100);

fn bind_target() -> SessionRequest {
    SessionRequest::Bind {
        by_id: BIND_TARGET.into(),
    }
}

fn plug(h: &mut CoreHarness, path: &str) -> Vec<Effect> {
    h.feed(ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: path.into(),
    })
}

fn detach(h: &mut CoreHarness, reason: DetachReason) -> Vec<Effect> {
    h.feed(ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason,
    })
}

fn reattaches(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|effect| matches!(effect, Effect::Reattach { .. }))
        .count()
}

/// 開埠途中路徑改變、舊路徑開埠成功而退休：ATTACHING、舊 handle 仍在關閉、裝置在線（目前路徑 `MOVED`）。
fn retired_handle_closing(h: &mut CoreHarness) -> (u64, sw_core::drain::StopId) {
    plug(h, REAL_PATH);
    plug(h, MOVED);
    let opened = h.opened_bridge(REAL_PATH);
    let effects = h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert_eq!(open_paths(&effects), Vec::<String>::new(), "前置：舊 handle 關閉前不另開");
    assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
    h.pending_stop()
}

/// `device.attach` 開埠成功而落盤失敗：回例外、狀態還原，退休 bridge 的舊 handle 仍在關閉。
fn attach_commit_fails(h: &mut CoreHarness) -> (u64, sw_core::drain::StopId) {
    h.state_store
        .fail_next_commit(PalError::io(28, "[Errno 28] No space left on device"));
    let (attach, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    let opened = h.opened_bridge(REAL_PATH);
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(attach.try_recv().expect("落盤失敗應回覆").is_err());
    h.pending_stop()
}

/// bind 等到期限：回 SESSION_RECOVERING＋`drain_stalled`，session 停在 `RECOVERING`（Python `bind_session`）。
fn bind_times_out(h: &mut CoreHarness, during: impl FnOnce(&mut CoreHarness)) {
    let (rx, _) = h.rpc_deferred(bind_target());
    assert!(rx.try_recv().is_err(), "前置：bind 等舊 handle 關閉");
    during(h);
    h.advance(PAST_DRAIN);
    let reply = rx.try_recv().expect("期限到應回覆").unwrap();
    assert_eq!(error_code(&reply), "SESSION_RECOVERING", "{reply:?}");
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(true));
}

/// 舊 handle 確認關閉：寬限內留在 `RECOVERING`、不開埠；寬限到期的效果由呼叫端檢查。
fn settle_then_grace(h: &mut CoreHarness, epoch: u64, stop: sw_core::drain::StopId) -> Vec<Effect> {
    let mut effects = h.receipt(epoch, stop).handle_closed(true).feed();
    effects.extend(h.advance(Duration::from_millis(sw_core::resources::DRAIN_TIMEOUT_MS - 100)));
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"), "寬限內不離開");
    assert_eq!(open_paths(&effects), Vec::<String>::new(), "寬限內不開埠");
    assert_eq!(reattaches(&effects), 0, "寬限內不要求再解析");
    h.advance(Duration::from_millis(200))
}

/// bind 等待逾時、在途工作之後才結算：寬限到期即離開 `RECOVERING`，裝置在線時以最新路徑接回恰好一次（Q1、Q5）。
#[test]
fn v053_bind_timeout_reattaches_old_binding_after_settle() {
    // (a) 裝置一直在線；(b) bind 等待期間拔除又插回；(c) bind 逾時之後才插回。
    for case in ["在線", "等待期間拔插", "逾時後插回"] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        let (epoch, stop) = retired_handle_closing(&mut h);
        match case {
            "在線" => bind_times_out(&mut h, |_| {}),
            "等待期間拔插" => bind_times_out(&mut h, |h| {
                detach(h, DetachReason::Removed);
                plug(h, MOVED_2);
            }),
            _ => {
                bind_times_out(&mut h, |h| {
                    detach(h, DetachReason::Removed);
                });
                let effects = plug(&mut h, MOVED_2);
                assert_eq!(open_paths(&effects), Vec::<String>::new(), "{case}：舊 handle 關閉前不開");
            }
        }
        let path = if case == "在線" { MOVED } else { MOVED_2 };
        let effects = settle_then_grace(&mut h, epoch, stop);
        assert_eq!(reattaches(&effects), 1, "{case}：交 manager 再解析恰好一次");
        assert_eq!(h.public()["state"], PyValue::from("ATTACHING"), "{case}");
        assert_eq!(h.public()["drain_stalled"], PyValue::Bool(false), "{case}");
        assert_eq!(h.public()["device_by_id"], PyValue::from(DEVICE_BY_ID), "{case}：不改綁");
        assert_eq!(open_paths(&plug(&mut h, path)), vec![path.to_string()], "{case}");
        let later = h.advance(PAST_DRAIN);
        assert_eq!(open_paths(&later).len() + reattaches(&later), 0, "{case}：只接回一次");
    }
}

/// bind 等待期間裝置已拔除：寬限到期收斂為 `DETACHED`＋DEVICE_REMOVED，不開埠；之後插回正常開一次。
#[test]
fn v053_bind_timeout_offline_device_settles_detached() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (epoch, stop) = retired_handle_closing(&mut h);
    bind_times_out(&mut h, |h| {
        detach(h, DetachReason::Removed);
    });
    let effects = settle_then_grace(&mut h, epoch, stop);
    assert_eq!(open_paths(&effects).len() + reattaches(&effects), 0, "離線不開埠");
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(h.public()["last_error"], PyValue::from("DEVICE_REMOVED"));
    assert_eq!(open_paths(&plug(&mut h, MOVED_2)), vec![MOVED_2.to_string()]);
}

/// bind 等待期間最後的裝置事件是改指：收斂為 `DETACHED`＋DEVICE_REBOUND_REQUIRED，不自動開新路徑（Q6，issue 384）。
/// 前置是 DETACHED 上的 `device.attach` 落盤失敗、退休 bridge 仍在關閉（沒有已交接的 bridge，改指不會自動接回）。
#[test]
fn v053_bind_timeout_after_retarget_does_not_open_new_path() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    plug(&mut h, REAL_PATH);
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Other(PalError::io(5, "[Errno 5] Input/output error"))),
    });
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"), "前置");
    let (epoch, stop) = attach_commit_fails(&mut h);
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"), "前置");
    bind_times_out(&mut h, |h| {
        detach(h, DetachReason::Rebound);
        plug(h, MOVED_2);
    });
    let mut effects = settle_then_grace(&mut h, epoch, stop);
    effects.extend(h.advance(PAST_DRAIN));
    assert_eq!(open_paths(&effects).len() + reattaches(&effects), 0, "改指後不自動開埠");
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(h.public()["last_error"], PyValue::from("DEVICE_REBOUND_REQUIRED"));
}

/// 原本是 `RELEASED`（`device.attach` 落盤失敗、退休 bridge 仍在關閉）：bind 逾時後回到 `RELEASED`，不自動接回。
#[test]
fn v053_bind_timeout_from_released_returns_to_released() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    h.to_ready();
    let (released, _) = h.rpc_deferred(release());
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert!(released.try_recv().expect("release 收尾").is_ok());
    let (epoch, stop) = attach_commit_fails(&mut h);
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"), "前置");
    let released_by = h.public()["released_by"].clone();
    bind_times_out(&mut h, |_| {});
    let mut effects = settle_then_grace(&mut h, epoch, stop);
    effects.extend(h.advance(PAST_DRAIN));
    assert_eq!(open_paths(&effects).len() + reattaches(&effects), 0, "RELEASED 不自動接回");
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"));
    assert_eq!(h.public()["released_by"], released_by, "release 資訊不變");
    assert_eq!(h.public()["drain_stalled"], PyValue::Bool(false));
}

/// 寬限內使用者的下一步照常生效，遲到的寬限計時器不再動作：重試 bind 立即改綁；recover 立即以目前路徑開一次。
#[test]
fn v053_bind_timeout_grace_yields_to_next_request() {
    for recover in [false, true] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        let (epoch, stop) = retired_handle_closing(&mut h);
        bind_times_out(&mut h, |_| {});
        h.receipt(epoch, stop).handle_closed(true).feed();
        if recover {
            let (reply, effects) = h.rpc_full(SessionRequest::Recover {
                timeout_s: 5.0,
                force: false,
            });
            assert_eq!(reply.unwrap().get("action"), Some(&PyValue::from("REATTACH")));
            assert_eq!(open_paths(&effects), vec![MOVED.to_string()]);
            let later = h.advance(PAST_DRAIN);
            assert_eq!(open_paths(&later).len() + reattaches(&later), 0, "只開一次");
            assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
        } else {
            let bound = h.rpc(bind_target()).unwrap();
            assert_eq!(bound.get("ok"), Some(&PyValue::Bool(true)), "{bound:?}");
            let later = h.advance(PAST_DRAIN);
            assert_eq!(open_paths(&later).len() + reattaches(&later), 0, "計時器不再動作");
            assert_eq!(h.public()["device_by_id"], PyValue::from(BIND_TARGET));
            assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
        }
    }
}

/// 舊 handle 關閉未確認（D1 iii）：需要人處理，寬限不會讓 session 離開 `RECOVERING`，也不開埠。
#[test]
fn v053_bind_timeout_unconfirmed_close_stays_recovering() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    let (epoch, stop) = retired_handle_closing(&mut h);
    bind_times_out(&mut h, |_| {});
    let mut effects = h.receipt(epoch, stop).handle_closed(false).feed();
    effects.extend(h.advance(PAST_DRAIN));
    effects.extend(h.advance(PAST_DRAIN));
    assert_eq!(open_paths(&effects).len() + reattaches(&effects), 0);
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"));
}

/// bind 等舊 handle 關閉期間拔除又插回，之後改綁的落盤失敗：bind 回例外、不回滾改綁，這次插回仍要交 manager 再解析一次
/// （Q5）。舊 handle 關閉中的插回記為欠重開 `Direct`，與開埠在途時的 `Reattach` 相同處理。沒有插回時照 0.5.2 停在
/// `DETACHED`、不再解析（OD-63 parked 的既有前置）。
#[test]
fn v053_bind_commit_failure_after_replug_reattaches() {
    for replugged in [true, false] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        let (epoch, stop) = retired_handle_closing(&mut h);
        // 正式的 `session.bind`（會落盤）；`SessionRequest::Bind` 是 manager 內部改綁，不落盤。
        let (ack, _ack_rx) = crossbeam_channel::bounded(4);
        let (rx, _) = h.rpc_deferred(SessionRequest::BindWithAck {
            by_id: DEVICE_BY_ID.into(),
            ack,
            opening_token: None,
        });
        detach(&mut h, DetachReason::Removed);
        if replugged {
            plug(&mut h, MOVED_2);
        }
        h.state_store
            .fail_next_commit(PalError::io(28, "[Errno 28] No space left on device"));
        let effects = h.receipt(epoch, stop).handle_closed(true).feed();
        assert!(rx.try_recv().expect("落盤失敗應回覆").is_err(), "bind 回例外");
        assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
        assert_eq!(
            reattaches(&effects),
            usize::from(replugged),
            "插回={replugged}：再解析次數"
        );
        assert_eq!(open_paths(&effects), Vec::<String>::new());
    }
}
