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
    /// OD-63 佔位退休落盤失敗留下的未消費預開（parked）handle，session 已綁到這塊板。
    Parked,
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
            RigSource::Parked => unreachable!("由 `RigWorld::parked` 建立"),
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
    /// `session.attach`（只用在未消費預開的格子；其他來源由 actor 層涵蓋）。
    SessionAttach,
    /// `device.attach`（同上）。
    DeviceAttach,
    /// 改綁到離線的別塊板（同上；只當 parked handle 的關閉者）。
    BindAway,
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

/// 長度 1～[`mgr_depth`] 的事件序列，依長度逐層產生：相鄰事件不重複、release 只能在最後、新路徑（插回新路徑或改指）最多
/// 出現一次。
fn event_sequences(events: &[MEv]) -> Vec<Vec<MEv>> {
    let mut all: Vec<Vec<MEv>> = Vec::new();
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
            for ev in events {
                if seq.last() == Some(ev) || has_new && matches!(ev, MEv::ReplugNew | MEv::Retarget)
                {
                    continue;
                }
                let mut longer = seq.clone();
                longer.push(*ev);
                next.push(longer);
            }
        }
        all.extend(next.iter().cloned());
        layer = next;
    }
    all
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
    let pres = event_sequences(&MEVENTS);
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
    /// 消失又出現或 clear 之後（Q5）：當時這塊板已開埠的次數，用來判斷之後是否恰好重開一次。
    owe: Option<usize>,
    /// 事件到達前已發出、還沒嘗試開啟裝置的開埠（停在登記前、或前一個事件引發而還在途）：之後仍會開一次再依 O2 關閉，不算
    /// 這個事件之後的重開。
    issued: usize,
    /// 改指之後、沒有新的使用者操作（Q6）。
    guard: bool,
    released: bool,
    rpcs: Vec<(&'static str, AttachThread)>,
    /// 最後一段連續的使用者操作（RPC 序號；受理時的 Q5 義務，`None` 表示不改變），以及這段操作之前的（義務、保護）。
    /// 被拒絕的操作不改變義務與保護，回覆取回後依結果還原。
    user_ops: Vec<(usize, Option<Option<usize>>)>,
    before_user_ops: (Option<usize>, bool),
}

impl MBook {
    fn new(online: Option<String>) -> MBook {
        MBook {
            online,
            owe: None,
            issued: 0,
            guard: false,
            released: false,
            rpcs: Vec::new(),
            user_ops: Vec::new(),
            before_user_ops: (None, false),
        }
    }

    /// 記下剛送出的使用者操作；`owe` 為受理時的 Q5 義務。
    fn user_op(&mut self, owe: Option<Option<usize>>) {
        if self.user_ops.is_empty() {
            self.before_user_ops = (self.owe, self.guard);
        }
        self.user_ops.push((self.rpcs.len() - 1, owe));
        self.owe = owe.unwrap_or(self.owe);
        self.guard = false;
    }
}

impl RigWorld {
    /// 送出 RPC 並等它已進入 actor 的佇列、且排在它之後的查詢也已回覆（actor 依序處理，請求本身已執行）。
    fn route_enqueued(&self, label: &'static str, req: SessionRequest, book: &mut MBook) {
        let (sent, resume_sent) = self
            .m
            .mgr
            .pause_after_next_request_send_for_test("COM0")
            .expect("COM0");
        book.rpcs.push((label, self.route_async(req)));
        sent.recv_timeout(RPC).expect("RPC 入列");
        resume_sent.send(()).expect("放行 RPC");
        self.barrier_soft();
    }

    fn route_async(&self, req: SessionRequest) -> AttachThread {
        let mgr = self.m.mgr.clone();
        let sid = mgr.resolve("COM0").expect("COM0");
        std::thread::spawn(move || mgr.route(&sid, req, EXPLORE_RPC))
    }

    /// 這塊板至今的開埠次數（含失敗）。
    fn board_opens(&self) -> usize {
        self.m.serial.open_attempts(&self.path) + self.m.serial.open_attempts(RIG_NEW)
    }

    fn apply(&self, ev: MEv, book: &mut MBook) {
        let opens = self.board_opens() + book.issued;
        if !matches!(ev, MEv::Clear | MEv::SessionAttach | MEv::DeviceAttach) {
            // 之後的裝置事件或 release 重設義務與保護，之前的使用者操作不再影響判定。
            book.user_ops.clear();
        }
        match ev {
            MEv::Unplug => {
                self.m.mgr.update_devices(&[]);
                book.online = None;
                book.owe = None;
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
                book.owe = Some(opens);
                book.guard = false;
            }
            MEv::ReplugNew => {
                self.m.mgr.update_devices(&[]);
                self.replug_new();
                book.online = Some(RIG_NEW.into());
                book.owe = Some(opens);
                book.guard = false;
            }
            MEv::Retarget => {
                // 裝置離線時出現在新路徑是插回（Q5），在線時才是改指（Q6）。
                let replug = book.online.is_none();
                self.m.retarget_by_id_no_wait(&self.by_id, RIG_NEW);
                book.online = Some(RIG_NEW.into());
                book.owe = replug.then_some(opens);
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
                    book.user_op(Some(book.online.is_some().then_some(opens)));
                }
            }
            MEv::SessionAttach | MEv::DeviceAttach => {
                let (label, req) = if ev == MEv::SessionAttach {
                    ("session_attach", SessionRequest::SessionAttach)
                } else {
                    (
                        "device_attach",
                        SessionRequest::DeviceAttach { force: true },
                    )
                };
                // 使用者明確要求連線：受理後不再受改指保護，Q5 義務不變。
                self.route_enqueued(label, req, book);
                if !book.released {
                    book.user_op(None);
                }
            }
            MEv::BindAway => unreachable!("只當 parked handle 的關閉者"),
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
                book.owe = None;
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

    /// 現在是否靜止：沒有背景工作、attach 作業、帳本紀錄與關閉中的舊 handle，狀態不在 ATTACHING／RECOVERING。
    ///
    /// 退休的舊 handle 由 I/O 執行緒關閉，不在背景工作的計數內；期間狀態是 `DETACHED`，回條到達後才重開，必須另外查。
    fn is_quiet(&self) -> bool {
        let sid = self.m.mgr.resolve("COM0").expect("COM0");
        self.m.mgr.background_idle_for_test()
            && !self.m.mgr.has_inflight_attach_for_test(&self.by_id)
            && self.m.mgr.custody_for_test(&self.by_id).is_none()
            && self.m.mgr.retired_drains_for_test(&sid).is_empty()
            && !matches!(self.state().as_str(), "" | "ATTACHING" | "RECOVERING")
    }

    /// 同 [`RigWorld::settle_quiet`]，但所有執行緒都停在等待點之後仍未靜止時立刻回 `false`：之後只有計時器能推進，由呼叫端
    /// 推進假時鐘，不耗用 RPC 的實際時間期限。
    fn settle_quiet_or_idle(&self) -> bool {
        self.m.settle("manager 窮舉：靜止判定");
        self.is_quiet()
    }

    /// 靜止：受追蹤的執行緒（actor、I/O、開埠、attach worker）都停在等待點，且 [`RigWorld::is_quiet`]。回傳是否在期限內靜止。
    fn settle_quiet(&self) -> bool {
        let deadline = std::time::Instant::now() + EXPLORE_RPC;
        loop {
            if self.settle_quiet_or_idle() {
                return true;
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
    let mut book = MBook::new(Some(w.path.clone()));
    if let Some(attach) = w.attach.take() {
        book.rpcs.push(("device_attach", attach));
    }
    // W6 作業見取消即不開、出生即接管的 handle 已開好，都不算。
    book.issued = usize::from(
        cell.window == Window::PreTake
            && !matches!(cell.source, RigSource::External | RigSource::StickyBirth),
    );
    let trace = std::env::var_os("SW_V053_MGR_TRACE").is_some();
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
    let mut violations = Vec::new();
    // 停在開啟裝置的開埠：放行之前沒有人可以移除它登記的 `Opening`（Q7）。
    let mut opening = w.opening_token(None);
    assert_eq!(
        opening.is_some(),
        cell.window == Window::Opening,
        "停在閘門的開埠必有 `Opening` 紀錄"
    );
    for ev in &cell.pre {
        w.apply(*ev, &mut book);
        w.check_opening(&mut opening, None, &format!("{ev:?}"), &mut violations);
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
    let failures = usize::from(cell.open == MOpen::NotFound);
    judge_manager_cell(&w, book, quiet, new_attempts_at_guard, failures, violations)
}

/// 靜止之後的判定（Q1～Q6）；Q7 在開埠停住期間逐事件檢查（[`RigWorld::check_opening`]）。
fn judge_manager_cell(
    w: &RigWorld,
    mut book: MBook,
    quiet: bool,
    new_attempts_at_guard: usize,
    open_failures: usize,
    mut violations: Vec<(String, String)>,
) -> Vec<(String, String)> {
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
    // 送出 RPC 的執行緒不在受追蹤之列：`session clear` 釋放之後的重開由它發起，它還沒排到執行時各項計數都是 0、狀態是
    // `DETACHED`，看起來像靜止。先等每個 RPC 回覆，再確認一次靜止，才開始判定。
    let mut accepted = Vec::new();
    for (label, rpc) in book.rpcs.drain(..) {
        let joined = rpc.join();
        if std::env::var_os("SW_V053_MGR_TRACE").is_some() {
            eprintln!("MREPLY {label}: {joined:?}");
        }
        accepted.push(
            matches!(&joined, Ok(Ok(reply)) if reply.get("ok") == Some(&PyValue::Bool(true))),
        );
        match joined {
            Ok(Ok(_)) => {}
            // 例外也是回覆（Python 的 ValueError）；只有期限到仍沒有回覆才算遺失。
            Ok(Err(error)) if error.message == "internal timeout" => {
                violations.push((format!("Q2:{label} 沒有回覆"), detail(w)))
            }
            Ok(Err(_)) => {}
            Err(_) => violations.push((format!("Q2:{label} 執行緒 panic"), detail(w))),
        }
    }
    let quiet = quiet && w.settle_quiet();
    if !quiet {
        let state = w.state();
        if matches!(state.as_str(), "ATTACHING" | "RECOVERING") {
            violations.push((format!("Q1:停在 {state}"), detail(w)));
        }
        if w.m.mgr.has_inflight_attach_for_test(&w.by_id) {
            violations.push(("Q4:殘留 attach 作業".into(), detail(w)));
        }
        if !w.m.mgr.background_idle_for_test() {
            violations.push(("Q4:背景工作沒有結束".into(), detail(w)));
        }
        if w.m.mgr.custody_for_test(&w.by_id).is_some() {
            violations.push(("Q4:殘留帳本紀錄".into(), detail(w)));
        }
    }
    if !book.user_ops.is_empty() {
        // 最後一段連續的使用者操作依回覆重算：被拒絕者不改變義務與保護。
        (book.owe, book.guard) = book.before_user_ops;
        for (index, owe) in std::mem::take(&mut book.user_ops) {
            if accepted[index] {
                book.owe = owe.unwrap_or(book.owe);
                book.guard = false;
            }
        }
    }
    let (max_live, live) = w.handles();
    if max_live > 1 {
        violations.push(("Q3:同時兩個 handle".into(), detail(w)));
    }
    if book.guard && w.m.serial.open_attempts(RIG_NEW) > new_attempts_at_guard {
        violations.push(("Q6:改指後自動開新路徑".into(), detail(w)));
    }
    // 改綁成功之後 session 已不綁這塊板，之前的義務不再適用（Q5「只要 session 仍綁著它」）。
    let bound = s_of(&w.m.session("COM0"), "device_by_id").as_deref() == Some(w.by_id.as_str());
    // Q5「以最新路徑」：不論有沒有重開的義務，靜止時存活的 handle 必須開在裝置目前的路徑。
    if quiet && bound && live > 0 {
        let last =
            w.m.events()
                .iter()
                .rev()
                .find_map(|e| e.strip_prefix("open:").map(str::to_owned));
        if last != book.online {
            violations.push(("Q5:handle 不在最新路徑".into(), detail(w)));
        }
    }
    if let Some(before) = book.owe {
        if bound && !book.guard && !book.released && book.online.is_some() && live == 0 && quiet {
            violations.push(("Q5:插著卻不接".into(), detail(w)));
        }
        // 恰好一次：放行後失敗的開埠可以再補一次。改綁離開之後板子由別的 session 接手，不在此列。
        if bound && w.board_opens().saturating_sub(before) > 1 + open_failures {
            violations.push(("Q5:重開不只一次".into(), detail(w)));
        }
    }
    violations
}

// ---- 未消費預開（OD-63 parked）----------------------------------------------

/// parked handle 的關閉者停在哪裡。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PWindow {
    /// 關閉 handle 途中（帳本紀錄為 `Closing`）。
    Closing,
    /// handle 已關閉、帳本紀錄已結算，關閉者還沒回到 manager 鎖內收尾作業表。
    Settled,
}

/// 起始狀態；兩者 COM0 都已綁到這塊板、handle 由佔位的 `device.attach` 開著。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PStart {
    /// 退休與改綁都落盤失敗：未消費預開（parked）。
    Parked,
    /// 退休的落盤已有結果（`saved`：成功或失敗）、交接作業還在途（非 parked）；期間 COM0 改綁成功。事件都送達後才放行。
    Retiring { saved: bool },
}

/// 一格：起始狀態 × 關閉 parked handle 的事件與停住位置 × 停住期間的事件。`closer` 為 `None` 時事件直接作用在 handle 上
/// （接手或自行關閉）。
#[derive(Clone, Debug)]
struct PCell {
    start: PStart,
    closer: Option<(MEv, PWindow)>,
    during: Vec<MEv>,
}

const PCLOSERS: [MEv; 4] = [MEv::BindAway, MEv::Unplug, MEv::Retarget, MEv::Release];
const PEVENTS: [MEv; 7] = [
    MEv::SessionAttach,
    MEv::DeviceAttach,
    MEv::Clear,
    MEv::Release,
    MEv::Unplug,
    MEv::ReplugSame,
    MEv::Retarget,
];

/// parked 的格子：關閉者 × 停住位置 × 停住期間 1～[`mgr_depth`] 個事件（相鄰不重複、release 只能在最後、新路徑最多一次），
/// 加上沒有關閉者、事件直接作用的格子。
///
/// 關閉者是裝置事件（拔除、改指）時，停住期間只送 RPC：產品的 `update_devices` 除了開放 RPC 之前的初次掃描，都在
/// `SessionManager::pump_lock` 內執行（watcher 的 Delta／Tick、bind 的別名改名），上一次還沒關完 parked handle，下一次裝置
/// 事件不會開始；已越過 `pump()` 的 RPC 與 actor 的效果不受這把鎖限制，可以與它交錯。
fn parked_cells() -> Vec<PCell> {
    let mut closers = vec![None];
    for closer in PCLOSERS {
        for window in [PWindow::Closing, PWindow::Settled] {
            closers.push(Some((closer, window)));
        }
    }
    let mut cells = Vec::new();
    for closer in closers {
        let events: Vec<MEv> = PEVENTS
            .into_iter()
            .filter(|ev| {
                !matches!(closer, Some((MEv::Unplug | MEv::Retarget, _)))
                    || !matches!(ev, MEv::Unplug | MEv::ReplugSame | MEv::Retarget)
            })
            .collect();
        for during in event_sequences(&events) {
            cells.push(PCell {
                start: PStart::Parked,
                closer,
                during,
            });
        }
    }
    for saved in [true, false] {
        for during in std::iter::once(Vec::new()).chain(event_sequences(&PEVENTS)) {
            cells.push(PCell {
                start: PStart::Retiring { saved },
                closer: None,
                during,
            });
        }
    }
    cells
}

fn no_space() -> PalError {
    PalError::io(28, "[Errno 28] No space left on device")
}

/// COM0 的 YAML target 寫佔位值、沒有裝置；`RIG_BY_ID` 這塊板在線，有 OD-63 的 RELEASED 佔位。回傳 rig、裝置、佔位的 sid。
fn placeholder_rig() -> (ManagerRig, sw_pal::fakes::serial::FakeDevice, String) {
    const PLACEHOLDER: &str = "gone-template:COM3";
    let mut loaded = LoadedState::default();
    loaded.released.insert(
        PLACEHOLDER.to_string(),
        sw_core::state_store::ReleasedRow {
            by_id: PyValue::from(RIG_BY_ID),
            released_by: PyValue::from("agent"),
            released_at: PyValue::from("2026-10-21T00:00:00"),
            reason: PyValue::from("manual"),
        },
    );
    // 登入等待縮短的理由同 [`detached_fallback`]。
    let yaml = manager_yaml(&[
        "{com: COM0, profile: t, act_no: 1, alias: t+1, device_by_id: placeholder}",
    ])
    .replace("timeout_s: 2.0", "timeout_s: 0.2");
    let m = ManagerRig::with(&yaml, loaded, None);
    let device = m.add_device_at(RIG_BY_ID, RIG_OLD);
    device.on_tx_match("^$", Box::new(|_| b"root@t:/# ".to_vec()));
    m.mgr.update_devices(&m.snapshot());
    m.mgr.bootstrap_attach();
    m.wait_state("COM0", "DETACHED");
    let placeholder = m.mgr.resolve(PLACEHOLDER).expect("RELEASED 佔位");
    (m, device, placeholder)
}

/// 停住的關閉者：裝置事件在自己的執行緒執行，RPC 記在簿記裡。
struct Closer {
    thread: Option<std::thread::JoinHandle<()>>,
    hook: Option<(Receiver<()>, crossbeam_channel::Sender<()>)>,
}

impl RigWorld {
    /// [`placeholder_rig`] 上 `device.attach` 佔位開埠後退休落盤失敗，留下 parked handle；接著 `session.bind` COM0 到這塊板
    /// 同樣落盤失敗：記憶體已改綁、parked 沒有被取走（`custody.rs` 的 DR-2(b)、DR-7 前置）。
    fn parked() -> RigWorld {
        let (m, device, placeholder) = placeholder_rig();
        m.fs.fail_next_atomic_write(no_space());
        assert!(
            m.mgr
                .attach_released_placeholder(&placeholder, false)
                .is_err(),
            "前置：佔位退休落盤失敗"
        );
        let sid = m.mgr.resolve("COM0").expect("COM0");
        m.fs.fail_next_atomic_write(no_space());
        assert!(m.mgr.bind(&sid, RIG_BY_ID).is_err(), "前置：改綁落盤失敗");
        assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"));
        assert_eq!(
            m.mgr.custody_for_test(RIG_BY_ID).map(|rec| rec.owner),
            Some(sw_core::custody::CustodyOwner::Parked),
            "前置：parked 沒有被取走"
        );
        Self::placeholder_world(m, device, None)
    }

    /// [`placeholder_rig`] 上 `device.attach` 佔位開埠、退休落盤已有結果但交接作業停在收尾之前；期間 COM0 改綁成功。
    fn retiring(saved: bool) -> RigWorld {
        let (m, device, placeholder) = placeholder_rig();
        let (hook, entered, resume) = gate();
        m.mgr
            .set_placeholder_retire_post_persist_hook_for_test(RIG_BY_ID, hook);
        if !saved {
            m.fs.fail_next_atomic_write(no_space());
        }
        let mgr = m.mgr.clone();
        let attach =
            std::thread::spawn(move || mgr.attach_released_placeholder(&placeholder, false));
        entered.recv_timeout(RPC).expect("退休的落盤已有結果");
        let sid = m.mgr.resolve("COM0").expect("COM0");
        let bound = m.mgr.bind(&sid, RIG_BY_ID).expect("改綁");
        assert_eq!(bound.get("ok"), Some(&PyValue::Bool(true)), "{bound:?}");
        // COM0 自己的開埠因 by_id 被占用而結束，只剩停住的交接 worker。
        wait_until("COM0 自己的開埠結束", || {
            m.mgr.background_jobs_for_test() == 1
                && m.state_of("COM0").as_deref() == Some("DETACHED")
        });
        let mut w = Self::placeholder_world(m, device, Some(resume));
        w.attach = Some(attach);
        w
    }

    fn placeholder_world(
        m: ManagerRig,
        device: sw_pal::fakes::serial::FakeDevice,
        resume: Option<crossbeam_channel::Sender<()>>,
    ) -> RigWorld {
        assert_eq!(
            s_of(&m.session("COM0"), "device_by_id").as_deref(),
            Some(RIG_BY_ID)
        );
        assert!(device.is_open(), "前置：佔位開的 handle 還開著");
        // 之後的每一次開埠都停在閘門。
        m.serial.block_open(RIG_OLD);
        let pause = Pause {
            serial: m.serial.clone(),
            gate: Some(RIG_OLD.into()),
            resume,
        };
        RigWorld {
            source: RigSource::Parked,
            m,
            pause,
            by_id: RIG_BY_ID.into(),
            path: RIG_OLD.into(),
            base: 0,
            attach: None,
        }
    }

    /// 帳本中這塊板登記為開啟中的紀錄 token（`parked` 為 parked 紀錄自己的 token，不算）。
    fn opening_token(&self, parked: Option<u64>) -> Option<u64> {
        self.m
            .mgr
            .custody_for_test(&self.by_id)
            .filter(|rec| {
                matches!(
                    rec.phase,
                    sw_core::custody::CustodyPhaseSnapshot::Opening { .. }
                ) && Some(rec.token) != parked
            })
            .map(|rec| rec.token)
    }

    /// Q7：開埠停在開啟裝置時，它登記的 `Opening` 只能由它自己結算；任何事件之後都必須仍在。
    fn check_opening(
        &self,
        known: &mut Option<u64>,
        parked: Option<u64>,
        what: &str,
        violations: &mut Vec<(String, String)>,
    ) {
        let now = self.opening_token(parked);
        if known.is_some() && now != *known {
            violations.push((
                "Q7:移除了別人登記的 Opening".into(),
                format!(
                    "{what} 之後 Opening token {known:?} → {now:?}，custody={:?} events={:?}",
                    self.m.mgr.custody_for_test(&self.by_id),
                    self.m.events()
                ),
            ));
        }
        *known = now;
    }

    /// 背景工作都結束（只剩起始時就停住的 `held` 個），或有一個開埠已停在閘門（`attempts` 為停住之前兩個路徑的開啟次數）。
    fn quiesce(&self, attempts: usize, held: usize) {
        wait_until("背景工作結束或開埠停在閘門", || {
            self.m.mgr.background_jobs_for_test() <= held || self.attempts() > attempts
        });
        self.barrier_soft();
    }

    fn attempts(&self) -> usize {
        self.m.serial.open_attempts(RIG_OLD) + self.m.serial.open_attempts(RIG_NEW)
    }

    /// 有沒有已發出、還沒嘗試開啟裝置的開埠，或正在結算、結束後可能再開的工作（[`MBook::issued`]）。停在閘門的開埠已計入
    /// 嘗試次數。呼叫端先問這裡、再讀開埠次數：期間才嘗試的開埠只會讓上限多一次，不會誤判。
    fn open_pending(&self, held: usize) -> bool {
        self.barrier_soft();
        let events = self.m.events();
        let count = |prefix: &str| events.iter().filter(|e| e.starts_with(prefix)).count();
        if self.m.serial.open_attempts(RIG_NEW) > count(&format!("open:{RIG_NEW}")) {
            return false;
        }
        let state = self.state();
        state == "RECOVERING"
            || (state == "ATTACHING" && count("open:") == count("close:"))
            || self.opening_token(None).is_some()
            || self.m.mgr.background_jobs_for_test() > held
    }

    /// 啟動關閉者並等它停在指定位置。
    fn start_closer(&self, ev: MEv, window: PWindow, book: &mut MBook) -> Closer {
        let device = self.m.device(RIG_OLD);
        let hook = match window {
            PWindow::Closing => {
                device.pause_next_close();
                None
            }
            PWindow::Settled => {
                let (hook, entered, resume) = gate();
                self.m
                    .mgr
                    .set_custody_close_pre_notify_hook_for_test(&self.by_id, hook);
                Some((entered, resume))
            }
        };
        let mgr = self.m.mgr.clone();
        let thread = match ev {
            MEv::Unplug => {
                book.online = None;
                Some(std::thread::spawn(move || mgr.update_devices(&[])))
            }
            MEv::Retarget => {
                let moved = self.m.serial.add_device(RIG_NEW);
                install_shell_replies(&moved);
                let mut online = self.m.snapshot();
                for (_, info) in &mut online {
                    info.real_path = RIG_NEW.to_string();
                }
                book.online = Some(RIG_NEW.into());
                Some(std::thread::spawn(move || mgr.update_devices(&online)))
            }
            MEv::BindAway => {
                book.rpcs.push((
                    "bind",
                    self.route_async(SessionRequest::Bind {
                        by_id: BIND_TARGET.into(),
                    }),
                ));
                None
            }
            MEv::Release => {
                book.rpcs.push(("release", self.route_async(release())));
                book.released = true;
                None
            }
            other => unreachable!("{other:?} 不是關閉者"),
        };
        match &hook {
            Some((entered, _)) => entered.recv_timeout(RPC).expect("關閉者停在結算之後"),
            None => assert!(device.wait_paused(RPC), "關閉者停在關閉途中"),
        }
        Closer { thread, hook }
    }
}

/// 執行一格 parked，回傳違反（類別、細節）。
fn run_parked_cell(cell: &PCell) -> Vec<(String, String)> {
    let mut w = match cell.start {
        PStart::Parked => RigWorld::parked(),
        PStart::Retiring { saved } => RigWorld::retiring(saved),
    };
    let device = w.m.device(RIG_OLD);
    let _release_close = ReleaseClose(device.clone());
    w.m.serial.block_open(RIG_NEW);
    let mut new_gate = Pause {
        serial: w.m.serial.clone(),
        gate: Some(RIG_NEW.into()),
        resume: None,
    };
    let parked = Some(
        w.m.mgr
            .custody_for_test(&w.by_id)
            .expect("parked 紀錄")
            .token,
    );
    let mut book = MBook::new(Some(w.path.clone()));
    if let Some(attach) = w.attach.take() {
        // 改綁成功而裝置在線：交接作業收尾後 COM0 必須接上（bind 的 `DeviceOnline` 遇到在途作業，由作業負責）。
        book.rpcs.push(("placeholder_attach", attach));
        book.owe = Some(w.board_opens());
    }
    let trace = std::env::var_os("SW_V053_MGR_TRACE").is_some();
    let show = |w: &RigWorld, what: &str| {
        if trace {
            eprintln!(
                "PTRACE {what}: state={} last_error={} inflight={} custody={:?} events={:?}",
                w.state(),
                w.last_error(),
                w.m.mgr.has_inflight_attach_for_test(&w.by_id),
                w.m.mgr.custody_for_test(&w.by_id),
                w.m.events()
            );
        }
    };
    show(&w, "start");
    let mut violations = Vec::new();
    let mut new_attempts_at_guard = 0;
    let attempts = w.attempts();
    // 交接作業停在收尾之前時，已備妥、尚未放行的 worker 也計在背景工作內。
    let held = w.m.mgr.background_jobs_for_test();
    let closer = cell
        .closer
        .map(|(ev, window)| w.start_closer(ev, window, &mut book));
    show(&w, "closer paused");
    let mut opening = None;
    for ev in &cell.during {
        let opening_before = opening.is_some();
        book.issued = usize::from(w.open_pending(held));
        w.apply(*ev, &mut book);
        w.quiesce(attempts, held);
        w.check_opening(&mut opening, parked, &format!("{ev:?}"), &mut violations);
        if *ev == MEv::Retarget {
            // Q6 保護的是開埠在途時的改指（BC-40）；沒有開埠在途時，改指後以新路徑接回是既有行為（DR-2(a)）。
            book.guard &= opening_before;
            new_attempts_at_guard = w.m.serial.open_attempts(RIG_NEW);
        }
        show(&w, &format!("{ev:?}"));
    }
    if let Some(closer) = closer {
        match closer.hook {
            Some((_, resume)) => {
                let _ = resume.try_send(());
            }
            None => device.release_pause(),
        }
        match closer.thread {
            Some(thread) => {
                wait_until("裝置事件的關閉者結束", || thread.is_finished());
                if thread.join().is_err() {
                    violations.push(("PANIC".into(), "關閉者執行緒".into()));
                }
            }
            // RPC 的關閉者：parked 紀錄已結算，且那個作業已移出作業表（之後它可能還在等停住的開埠，或為期間的插回重起新的
            // 作業，不等它回覆）。
            None => wait_until("RPC 的關閉者收尾 parked 作業", || {
                parked.is_some_and(|token| w.m.mgr.terminal_for_test(token).is_some())
                    && w.m.mgr.inflight_attach_token_for_test(&w.by_id) != parked
            }),
        }
        w.check_opening(&mut opening, parked, "關閉者收尾", &mut violations);
        show(&w, "closer finished");
    }
    w.pause.resume();
    new_gate.resume();
    let mut quiet = w.settle_quiet_or_idle();
    show(&w, "settled");
    // 假時鐘不會自己走：還沒靜止或還有 RPC 沒回覆，而背景工作都已結束時，只剩計時器能推進（遇到別人的開埠在途時，
    // `device.attach` 的回覆與之後的重開由 `CustodyPoll` 補收）。共推進 4 秒，涵蓋 3 秒的停止、bind 等待與寬限期限；之後再
    // 判定一次靜止。
    for _ in 0..40 {
        if quiet && book.rpcs.iter().all(|(_, rpc)| rpc.is_finished()) {
            break;
        }
        w.m.clock.advance(Duration::from_millis(100));
        w.barrier_soft();
        quiet = w.settle_quiet_or_idle();
    }
    show(&w, "timers");
    judge_manager_cell(&w, book, quiet, new_attempts_at_guard, 0, violations)
}

/// 0.5.3 收斂（Q1、Q2、Q4；manager 窮舉找到）：`session.bind` 改綁離開時由 `close_parked_for_bind` 關閉 parked handle，
/// 期間到達的 release 把等待登記在該作業上。作業移出在途表時必須一併結算這筆等待，否則 release 只能等到期限回
/// DRAIN_STALLED，session 永久停在 RECOVERING。
#[test]
fn v053_release_during_parked_close_for_bind_converges() {
    for window in [PWindow::Closing, PWindow::Settled] {
        let violations = run_parked_cell(&PCell {
            start: PStart::Parked,
            closer: Some((MEv::BindAway, window)),
            during: vec![MEv::Release],
        });
        assert!(violations.is_empty(), "{window:?}：{violations:?}");
    }
}

/// 0.5.3 收斂（Q1、Q2，與 [`v053_release_during_parked_close_for_bind_converges`] 同型）：佔位退休落盤失敗、還沒把 handle 存回
/// parked 之前，COM0 已改綁到這塊板並收到 release；release 把等待登記在仍在途的交接作業上。作業必須走一般的取消收尾：關閉
/// handle、移出在途表並結算這筆等待。
///
/// 改綁引發的 COM0 自己的開埠，可能先於、也可能晚於交接 handle 的關閉才登記，兩種先後各固定一次：先登記者因 by_id 還被占用
/// 而不開（只有交接那一次開關）；晚登記者真的開一次，再因 release 取消而關閉，兩個 handle 不重疊。
#[test]
fn v053_release_during_placeholder_retire_failure_converges() {
    for own_open_late in [false, true] {
        let (m, device, placeholder) = placeholder_rig();
        let (hook, entered, resume) = gate();
        m.mgr
            .set_placeholder_retire_post_persist_hook_for_test(RIG_BY_ID, hook);
        m.fs.fail_next_atomic_write(no_space());
        let mgr = m.mgr.clone();
        let attach =
            std::thread::spawn(move || mgr.attach_released_placeholder(&placeholder, false));
        entered.recv_timeout(RPC).expect("退休落盤已失敗");
        let own_open = own_open_late.then(|| {
            let (hook, entered, resume) = gate();
            m.mgr.set_open_bridge_pre_take_hook_for_test(hook);
            (entered, resume)
        });
        let sid = m.mgr.resolve("COM0").expect("COM0");
        let bound = m.mgr.bind(&sid, RIG_BY_ID).expect("改綁");
        assert_eq!(bound.get("ok"), Some(&PyValue::Bool(true)), "{bound:?}");
        match &own_open {
            Some((entered, _)) => entered.recv_timeout(RPC).expect("COM0 的開埠停在登記之前"),
            None => wait_until("COM0 自己的開埠結束", || {
                m.mgr.background_jobs_for_test() == 1
                    && m.state_of("COM0").as_deref() == Some("DETACHED")
            }),
        }
        let release = {
            let (mgr, sid) = (m.mgr.clone(), sid.clone());
            std::thread::spawn(move || mgr.route(&sid, release(), RPC))
        };
        wait_until("release 受理並等交接作業", || {
            m.state_of("COM0").as_deref() == Some("RECOVERING")
        });
        assert!(device.is_open(), "前置：handle 還在交接作業手上");
        resume.send(()).expect("放行退休的收尾");
        let attached = attach.join().expect("佔位 attach 執行緒");
        assert!(attached.is_err(), "落盤失敗照舊回例外：{attached:?}");
        if let Some((_, resume)) = own_open {
            wait_until("交接的 handle 關閉並結算", || {
                device.close_count() == 1 && m.mgr.custody_for_test(RIG_BY_ID).is_none()
            });
            resume.send(()).expect("放行 COM0 的開埠");
        }
        let released = release
            .join()
            .expect("release 執行緒")
            .expect("release 回覆");
        assert_eq!(
            released.get("ok"),
            Some(&PyValue::Bool(true)),
            "{released:?}"
        );
        m.wait_state("COM0", "RELEASED");
        wait_until("交接作業收尾", || {
            m.mgr.background_idle_for_test()
                && !m.mgr.has_inflight_attach_for_test(RIG_BY_ID)
                && m.mgr.custody_for_test(RIG_BY_ID).is_none()
        });
        assert!(!device.is_open(), "release 回覆時 handle 已關閉");
        // 晚登記的那次開埠從 0 個 handle 開始（上面已確認交接 handle 關閉並結算才放行）。
        let expected = if own_open_late { (2, 2) } else { (1, 1) };
        assert_eq!(
            (device.open_count(), device.close_count()),
            expected,
            "own_open_late={own_open_late}"
        );
    }
}

/// 0.5.3 收斂（Q4、Q5；manager 窮舉找到）：佔位退休的落盤期間（成功或失敗）COM0 改綁到這塊板，交接作業必須把手上的同一個
/// handle 交給 COM0；否則 handle 與帳本紀錄永久殘留，之後的開埠一律 CloseBlocked。
#[test]
fn v053_placeholder_handoff_goes_to_session_bound_meanwhile() {
    for saved in [true, false] {
        let (m, device, placeholder) = placeholder_rig();
        let (hook, entered, resume) = gate();
        m.mgr
            .set_placeholder_retire_post_persist_hook_for_test(RIG_BY_ID, hook);
        if !saved {
            m.fs.fail_next_atomic_write(no_space());
        }
        let mgr = m.mgr.clone();
        let attach =
            std::thread::spawn(move || mgr.attach_released_placeholder(&placeholder, false));
        entered.recv_timeout(RPC).expect("退休的落盤已有結果");
        let sid = m.mgr.resolve("COM0").expect("COM0");
        let bound = m.mgr.bind(&sid, RIG_BY_ID).expect("改綁");
        assert_eq!(bound.get("ok"), Some(&PyValue::Bool(true)), "{bound:?}");
        // COM0 自己的開埠因 by_id 還被交接 handle 占用而沒有開；它結束後才放行（還在途時放行則關閉後重開，由窮舉涵蓋）。
        wait_until("COM0 自己的開埠結束", || {
            m.mgr.background_jobs_for_test() == 1
                && m.state_of("COM0").as_deref() == Some("DETACHED")
        });
        resume.send(()).expect("放行退休的收尾");
        let attached = attach.join().expect("佔位 attach 執行緒");
        assert_eq!(attached.is_ok(), saved, "落盤失敗照舊回例外：{attached:?}");
        wait_until("COM0 接手 handle、交接作業收尾", || {
            m.mgr.background_idle_for_test()
                && !m.mgr.has_inflight_attach_for_test(RIG_BY_ID)
                && m.mgr.custody_for_test(RIG_BY_ID).is_none()
                && matches!(m.state_of("COM0").as_deref(), Some("ATTACHED" | "READY"))
        });
        assert!(device.is_open());
        assert_eq!(
            (device.open_count(), device.close_count()),
            (1, 0),
            "saved={saved}：沿用同一個 handle"
        );
    }
}

/// 0.5.3 收斂（Q5，與 [`v053_placeholder_handoff_goes_to_session_bound_meanwhile`] 同型）：佔位退休落盤失敗的收尾之前，裝置
/// 拔除又插回（沒有改綁）。插回的要求登記在這個仍在途的作業上，作業收尾時必須重新起一個，裝置才會接上。
#[test]
fn v053_replug_during_placeholder_retire_failure_attaches() {
    let (m, device, placeholder) = placeholder_rig();
    let (hook, entered, resume) = gate();
    m.mgr
        .set_placeholder_retire_post_persist_hook_for_test(RIG_BY_ID, hook);
    m.fs.fail_next_atomic_write(no_space());
    let mgr = m.mgr.clone();
    let attach = std::thread::spawn(move || mgr.attach_released_placeholder(&placeholder, false));
    entered.recv_timeout(RPC).expect("退休落盤已失敗");
    let online = m.snapshot();
    m.mgr.update_devices(&[]);
    m.mgr.update_devices(&online);
    resume.send(()).expect("放行退休的收尾");
    let attached = attach.join().expect("佔位 attach 執行緒");
    assert!(attached.is_err(), "落盤失敗照舊回例外：{attached:?}");
    wait_until("插回的裝置接上", || {
        m.mgr.background_idle_for_test()
            && !m.mgr.has_inflight_attach_for_test(RIG_BY_ID)
            && m.mgr.custody_for_test(RIG_BY_ID).is_none()
            && device.is_open()
    });
    assert_eq!(
        (device.open_count(), device.close_count()),
        (2, 1),
        "拔除前的 handle 已關閉，插回後重開一次"
    );
}

/// 0.5.3 收斂（Q5；manager 窮舉找到）：改指已寫入裝置表、舊路徑的 parked handle 還在關閉時收到 clear，session 以目前路徑
/// 開埠；熱插處理接著才送出的改指通知說的是舊路徑，不得取消這次開埠。
#[test]
fn v053_clear_during_retarget_close_keeps_current_path_open() {
    let violations = run_parked_cell(&PCell {
        start: PStart::Parked,
        closer: Some((MEv::Retarget, PWindow::Settled)),
        during: vec![MEv::Clear],
    });
    assert!(violations.is_empty(), "{violations:?}");
}

/// 0.5.3 收斂（Q5「恰好一次」；manager 窮舉找到）：熱插處理正在關閉 parked handle 時收到 clear（或再加 `device.attach`），
/// 關閉後以新路徑只開一次；同一次更新的改指通知不得把剛發出的開埠取消再重開。
#[test]
fn v053_clear_during_retarget_close_opens_new_path_once() {
    for during in [vec![MEv::Clear], vec![MEv::Clear, MEv::DeviceAttach]] {
        let violations = run_parked_cell(&PCell {
            start: PStart::Parked,
            closer: Some((MEv::Retarget, PWindow::Closing)),
            during: during.clone(),
        });
        assert!(violations.is_empty(), "{during:?}：{violations:?}");
    }
}

/// `reattach_existing` 先向 actor 取狀態快照，再歸零作業上的再解析要求（`AttachOp::reattach_waiting`）。兩者之間才到的要求會被
/// 歸零，但不得遺失：歸零之後的每一條路徑都會再通知 actor（`DeviceAttached` 或外部 attach），由這次作業一併回應。
///
/// 固定空窗：attach worker 的狀態查詢已由 actor 回覆、還沒取回時，讓 clear 的再解析要求到達。
/// - 快照是 `DETACHED`（熱插的 fallback session）：之後走外部 attach。
/// - 快照是 `RECOVERING`（排空期間插回，期間排空結束）：之後只送 `DeviceAttached`。
#[test]
fn v053_reattach_request_between_snapshot_and_consume_is_answered() {
    // actor 還不知道裝置在線：clear 回 `DETACHED`，manager 把再解析要求記在在途的作業上。
    let request_by_clear = |m: &ManagerRig| {
        let sid = m.mgr.resolve("COM0").expect("COM0");
        let cleared = m
            .mgr
            .route(&sid, SessionRequest::Clear, RPC)
            .expect("clear 回覆");
        assert_eq!(cleared.get("ok"), Some(&PyValue::Bool(true)), "{cleared:?}");
        assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"));
        assert!(m.mgr.has_inflight_attach_for_test(RIG_BY_ID));
    };
    // 快照 DETACHED，期間 clear。
    let m = detached_fallback();
    let dev = m.device(RIG_OLD);
    let opened = dev.open_count();
    let (queried, resume) = m
        .mgr
        .pause_after_next_request_send_for_test("COM0")
        .expect("COM0");
    let mut online = m.snapshot();
    online.retain(|(by_id, _)| by_id == RIG_BY_ID);
    m.mgr.update_devices(&online);
    queried.recv_timeout(RPC).expect("attach worker 的狀態查詢");
    // 入列不等於已處理：關閉回條與 release 走優先通道，會超車還在排隊的查詢。等查詢處理完，快照才固定。
    assert!(m.mgr.wait_data_lane_barrier_for_test("COM0", RPC));
    assert!(m.mgr.has_inflight_attach_for_test(RIG_BY_ID));
    request_by_clear(&m);
    assert!(!dev.is_open(), "前置：clear 之後還沒開埠");
    resume.send(()).expect("放行 worker");
    wait_until("clear 之後接上並靜止", || {
        m.mgr.background_idle_for_test()
            && !m.mgr.has_inflight_attach_for_test(RIG_BY_ID)
            && m.mgr.custody_for_test(RIG_BY_ID).is_none()
            && matches!(m.state_of("COM0").as_deref(), Some("ATTACHED" | "READY"))
    });
    assert!(dev.is_open());
    assert_eq!(dev.open_count(), opened + 1, "只開一次");

    // 快照 RECOVERING，期間排空結束，再 clear。
    let _release_close = ReleaseClose(dev.clone());
    let opened = dev.open_count();
    dev.pause_next_close();
    m.mgr.update_devices(&[]);
    assert!(dev.wait_paused(RPC), "舊 handle 停在關閉途中");
    m.wait_state("COM0", "RECOVERING");
    let (queried, resume) = m
        .mgr
        .pause_after_next_request_send_for_test("COM0")
        .expect("COM0");
    m.mgr.update_devices(&online);
    queried.recv_timeout(RPC).expect("attach worker 的狀態查詢");
    // 入列不等於已處理：關閉回條與 release 走優先通道，會超車還在排隊的查詢。等查詢處理完，快照才固定。
    assert!(m.mgr.wait_data_lane_barrier_for_test("COM0", RPC));
    dev.release_pause();
    // 插回要由這個 worker 通知 actor，排空結束時 actor 還不知道裝置回來。
    m.wait_state("COM0", "DETACHED");
    request_by_clear(&m);
    assert_eq!(dev.open_count(), opened, "前置：還沒重開");
    resume.send(()).expect("放行 worker");
    wait_until("插回後接上並靜止", || {
        m.mgr.background_idle_for_test()
            && !m.mgr.has_inflight_attach_for_test(RIG_BY_ID)
            && m.mgr.custody_for_test(RIG_BY_ID).is_none()
            && matches!(m.state_of("COM0").as_deref(), Some("ATTACHED" | "READY"))
    });
    assert!(dev.is_open());
    assert_eq!(dev.open_count(), opened + 1, "插回後只重開一次");
}

/// `session.clear` 先由 manager 查一次狀態、再送進 actor；其間另一個用戶端的 `device.release` 已完成時，clear 不得把剛釋出的
/// 裝置重新打開（釋出者可能正要燒錄，會變成兩個讀者）。照 Python `clear_session` 在同一把鎖內的檢查：維持 RELEASED，回
/// `released:true`（`origin/main:sw_core/session_manager.py` 的 `clear_session`）。
#[test]
fn v053_clear_racing_release_does_not_reopen_released_device() {
    let m = ManagerRig::single_target(SHELL_PROFILE).ready();
    let sid = m.mgr.resolve("COM0").expect("COM0");
    let (queried, resume_query) = m
        .mgr
        .pause_after_next_request_send_for_test("COM0")
        .expect("COM0");
    let clear = {
        let (mgr, sid) = (m.mgr.clone(), sid.clone());
        std::thread::spawn(move || mgr.route(&sid, SessionRequest::Clear, RPC))
    };
    queried.recv_timeout(RPC).expect("clear 的狀態查詢入列");
    // 查詢已由 actor 處理（READY），回覆還沒被 clear 取走；release 在它之後完成。release 走優先通道，要先確認查詢已處理。
    assert!(m.mgr.wait_data_lane_barrier_for_test("COM0", RPC));
    let released = m.mgr.route(&sid, release(), RPC).expect("release 回覆");
    assert_eq!(released.get("ok"), Some(&PyValue::Bool(true)), "{released:?}");
    m.wait_state("COM0", "RELEASED");
    let opened = m.dev.open_count();
    resume_query.send(()).expect("放行 clear");
    let cleared = clear.join().expect("clear 執行緒").expect("clear 回覆");
    wait_until("背景工作結束", || m.mgr.background_idle_for_test());
    assert_eq!(cleared.get("ok"), Some(&PyValue::Bool(true)), "{cleared:?}");
    assert_eq!(
        cleared.get("released"),
        Some(&PyValue::Bool(true)),
        "{cleared:?}"
    );
    assert_eq!(m.state_of("COM0").as_deref(), Some("RELEASED"));
    assert!(!m.dev.is_open(), "已釋出的裝置不得被重新打開");
    assert_eq!(m.dev.open_count(), opened);
}

/// 與 [`v053_clear_racing_release_does_not_reopen_released_device`] 同一條規則，release 更晚一步：clear 已通過 manager 的檢查並
/// 排進 actor，但 release 走優先通道、先被處理（沒有 bridge 要關，立即 RELEASED）。actor 處理 clear 時必須自己再檢查一次，否則
/// 會解除釋出，裝置一插回就自動開啟。
#[test]
fn v053_clear_queued_behind_release_keeps_device_released() {
    let m = ManagerRig::single_target(SHELL_PROFILE).ready();
    let sid = m.mgr.resolve("COM0").expect("COM0");
    let online = m.snapshot();
    m.mgr.update_devices(&[]);
    m.wait_state("COM0", "DETACHED");
    wait_until("拔除的收尾", || m.mgr.background_idle_for_test());
    let opened = m.dev.open_count();
    let route = |req: SessionRequest| {
        let (mgr, sid) = (m.mgr.clone(), sid.clone());
        std::thread::spawn(move || mgr.route(&sid, req, RPC))
    };
    let pause_send = || {
        m.mgr
            .pause_after_next_request_send_for_test("COM0")
            .expect("COM0")
    };
    // clear 的狀態查詢已由 actor 回覆（DETACHED），clear 停在取用回覆之前。
    let (queried, resume_query) = pause_send();
    let clear = route(SessionRequest::Clear);
    queried.recv_timeout(RPC).expect("clear 的狀態查詢入列");
    assert!(m.mgr.wait_data_lane_barrier_for_test("COM0", RPC));
    // actor 停在下一筆請求之前：之後的 clear 與 release 都只是排隊。
    let (held, resume_actor) = m
        .mgr
        .pause_next_request_for_test("COM0")
        .expect("COM0");
    let probe = {
        let mgr = m.mgr.clone();
        std::thread::spawn(move || mgr.list_sessions())
    };
    held.recv_timeout(RPC).expect("actor 停在查詢之前");
    let (clear_sent, resume_clear) = pause_send();
    resume_query.send(()).expect("放行 clear 的檢查");
    clear_sent.recv_timeout(RPC).expect("clear 已通過檢查並入列");
    resume_clear.send(()).expect("放行 clear 等回覆");
    let (release_sent, resume_release) = pause_send();
    let released = route(release());
    release_sent.recv_timeout(RPC).expect("release 入列");
    resume_release.send(()).expect("放行 release 等回覆");
    resume_actor.send(()).expect("放行 actor");
    probe.join().expect("查詢執行緒");
    let released = released.join().expect("release 執行緒").expect("release 回覆");
    assert_eq!(released.get("ok"), Some(&PyValue::Bool(true)), "{released:?}");
    let cleared = clear.join().expect("clear 執行緒").expect("clear 回覆");
    assert_eq!(cleared.get("ok"), Some(&PyValue::Bool(true)), "{cleared:?}");
    assert_eq!(
        cleared.get("released"),
        Some(&PyValue::Bool(true)),
        "{cleared:?}"
    );
    m.mgr.update_devices(&online);
    wait_until("插回的處理結束", || m.mgr.background_idle_for_test());
    assert_eq!(m.state_of("COM0").as_deref(), Some("RELEASED"));
    assert!(!m.dev.is_open(), "已釋出的裝置插回後不得自動開啟");
    assert_eq!(m.dev.open_count(), opened);
}

/// 0.5.3 收斂（Q5；V053-31e90ff-3，兩塊板）：同一次更新裡，A 板消失、它的 parked handle 還在關閉時，B 板已改指寫入裝置表；
/// 期間 B 的 clear 以目前路徑開埠。熱插處理接著才輪到 B 的改指通知，它說的是舊路徑，不得取消這次開埠再重開。
#[test]
fn v053_clear_on_other_board_during_parked_close_keeps_its_open() {
    const BY_ID_B: &str = "/s/by-id/usb-B";
    const B_OLD: &str = "/dev/ttyB-OLD";
    const B_NEW: &str = "/dev/ttyB-NEW";
    let w = RigWorld::parked();
    let m = &w.m;
    let old = m.add_device_at(BY_ID_B, B_OLD);
    install_shell_replies(&old);
    m.mgr.update_devices(&m.snapshot());
    let com = || {
        m.mgr.list_sessions().into_iter().find_map(|session| {
            (s_of(&session, "device_by_id").as_deref() == Some(BY_ID_B))
                .then(|| s_of(&session, "com"))
                .flatten()
        })
    };
    wait_until("B 板接上", || {
        com().is_some_and(|com| {
            matches!(m.state_of(&com).as_deref(), Some("ATTACHED" | "READY"))
        })
    });
    let com = com().expect("B 板的 session");
    wait_until("B 板的背景工作結束", || m.mgr.background_idle_for_test());

    let new = m.serial.add_device(B_NEW);
    install_shell_replies(&new);
    m.serial.block_open(B_NEW);
    let gate_new = Pause {
        serial: m.serial.clone(),
        gate: Some(B_NEW.into()),
        resume: None,
    };
    let device_a = m.device(RIG_OLD);
    let _release_close = ReleaseClose(device_a.clone());
    device_a.pause_next_close();
    let online: Vec<_> = m
        .snapshot()
        .into_iter()
        .filter(|(by_id, _)| by_id == BY_ID_B)
        .map(|(by_id, mut info)| {
            info.real_path = B_NEW.to_string();
            (by_id, info)
        })
        .collect();
    assert_eq!(online.len(), 1, "快照只剩改指後的 B 板");
    let mgr = m.mgr.clone();
    let update = std::thread::spawn(move || mgr.update_devices(&online));
    assert!(device_a.wait_paused(RPC), "A 板的 parked handle 停在關閉途中");
    let clear = {
        let (mgr, sid) = (m.mgr.clone(), m.mgr.resolve(&com).expect("B 板的 sid"));
        std::thread::spawn(move || mgr.route(&sid, SessionRequest::Clear, RPC))
    };
    wait_until("B 板的 clear 以新路徑開埠", || {
        m.mgr
            .custody_for_test(BY_ID_B)
            .is_some_and(|rec| rec.real_path == B_NEW)
            && m.serial.open_attempts(B_NEW) == 1
    });
    device_a.release_pause();
    update.join().expect("裝置更新執行緒");
    let mut gate_new = gate_new;
    gate_new.resume();
    let cleared = clear.join().expect("clear 執行緒").expect("clear 回覆");
    assert_eq!(cleared.get("ok"), Some(&PyValue::Bool(true)), "{cleared:?}");
    wait_until("B 板在新路徑接上並靜止", || {
        m.mgr.background_idle_for_test()
            && m.mgr.custody_for_test(BY_ID_B).is_none()
            && !m.mgr.has_inflight_attach_for_test(BY_ID_B)
            && matches!(m.state_of(&com).as_deref(), Some("ATTACHED" | "READY"))
    });
    assert!(new.is_open());
    assert_eq!(
        (m.serial.open_attempts(B_NEW), new.open_count(), new.close_count()),
        (1, 1, 0),
        "只以新路徑開一次，沒有取消再重開"
    );
}

/// 0.5.3 收斂（Q4；manager 窮舉找到）：改綁落盤失敗留下的 parked handle，由使用者的下一次 `session.attach` 接手。actor 改綁
/// 後不知道裝置在線，不得以 DEVICE_NOT_FOUND 拒絕（`device.attach` 帶裝置快照，沒有這個問題）。
#[test]
fn v053_session_attach_takes_over_parked_handle_after_bind_failure() {
    let violations = run_parked_cell(&PCell {
        start: PStart::Parked,
        closer: None,
        during: vec![MEv::SessionAttach],
    });
    assert!(violations.is_empty(), "{violations:?}");
}

/// 0.5.3 收斂（Q5；manager 窮舉加深一層找到）：`session.bind` 改綁離開、正在關閉 parked handle 時，`device.attach` 途中改指、
/// 接著拔除又插回。插回的要求登記在這個仍在途的作業上，作業移出時不得遺失。
#[test]
fn v053_replug_during_parked_close_for_bind_is_not_lost() {
    let violations = run_parked_cell(&PCell {
        start: PStart::Parked,
        closer: Some((MEv::BindAway, PWindow::Settled)),
        during: vec![MEv::DeviceAttach, MEv::Retarget, MEv::ReplugSame],
    });
    assert!(violations.is_empty(), "{violations:?}");
}

/// 0.5.3 收斂（Q6，與 V053-decd40e-3 同型；manager 窮舉加深一層找到）：佔位退休的交接作業已因改指取消，收尾時不得再代為
/// 通知 session，否則改指後自動開新路徑（issue 384、BC-40）。
#[test]
fn v053_cancelled_handoff_does_not_reannounce_after_retarget() {
    for saved in [true, false] {
        let violations = run_parked_cell(&PCell {
            start: PStart::Retiring { saved },
            closer: None,
            during: vec![MEv::ReplugSame, MEv::DeviceAttach, MEv::Retarget],
        });
        assert!(violations.is_empty(), "saved={saved}：{violations:?}");
    }
}

/// 已知項目 C（Q7）：`close_parked_for_bind` 已關閉並結算 parked handle、還沒回到 manager 鎖內時，`device.attach` 登記了
/// 自己的 `Opening`；收尾只能移除自己的作業表項目，不得移除別人剛登記的開埠。
#[test]
fn v053_parked_close_for_bind_keeps_foreign_opening() {
    let violations = run_parked_cell(&PCell {
        start: PStart::Parked,
        closer: Some((MEv::BindAway, PWindow::Settled)),
        during: vec![MEv::DeviceAttach],
    });
    assert!(violations.is_empty(), "{violations:?}");
}

/// 0.5.3 收斂（Q6；忙碌主機上的 manager 窮舉找到）：外部 attach 開埠在途時拔除又插回、接著改指。actor 處理得慢，輪到它時被
/// 取消的開埠已經收尾，看不出改指時還有開埠在途；結果不得因此不同：不自動開新路徑，由使用者操作接回。
///
/// 固定順序：actor 停在一筆查詢之前，裝置事件都只排隊；作業收尾並移出在途表之後才放行 actor。
#[test]
fn v053_retarget_interrupting_open_is_not_reopened_by_late_actor() {
    let mut w = RigWorld::new(RigSource::External, Window::Opening);
    let sid = w.m.mgr.resolve("COM0").expect("COM0");
    let (held, resume_actor) = w
        .m
        .mgr
        .pause_next_request_for_test("COM0")
        .expect("COM0");
    let probe = {
        let mgr = w.m.mgr.clone();
        std::thread::spawn(move || mgr.list_sessions())
    };
    held.recv_timeout(RPC).expect("actor 停在查詢之前");
    let mut online = w.m.snapshot();
    w.m.mgr.update_devices(&[]);
    w.m.mgr.update_devices(&online);
    let moved = w.m.serial.add_device(RIG_NEW);
    install_shell_replies(&moved);
    for (by_id, info) in &mut online {
        if *by_id == w.by_id {
            info.real_path = RIG_NEW.to_string();
        }
    }
    w.m.mgr.update_devices(&online);
    w.pause.resume();
    wait_until("被取消的作業收尾並移出在途表", || {
        !w.m.mgr.has_inflight_attach_for_test(&w.by_id)
            && w.m.mgr.custody_for_test(&w.by_id).is_none()
    });
    resume_actor.send(()).expect("放行 actor");
    probe.join().expect("查詢執行緒");
    assert!(w.settle_quiet(), "靜止");
    assert_eq!(w.state(), "DETACHED");
    assert_eq!(w.last_error(), "DEVICE_REBOUND_REQUIRED");
    assert_eq!(w.m.serial.open_attempts(RIG_NEW), 0, "改指後不自動開新路徑");
    // 使用者操作接回，只開一次。
    let attached = w
        .m
        .mgr
        .route(&sid, SessionRequest::SessionAttach, RPC)
        .expect("session.attach 回覆");
    assert_eq!(
        attached.get("ok"),
        Some(&PyValue::Bool(true)),
        "{attached:?}"
    );
    assert!(w.settle_quiet(), "接回後靜止");
    assert!(moved.is_open());
    assert_eq!(w.m.serial.open_attempts(RIG_NEW), 1);
}

/// 測試台自己的回歸：退休的舊 handle 還在關閉時不算靜止。那段期間狀態是 `DETACHED`、沒有背景工作（關閉在 I/O 執行緒，不在
/// `background_idle_for_test` 的計數內），關閉回條到達後才重開；誤判為靜止時，窮舉會把「正要重開」報成「插著卻不接」。
#[test]
fn v053_rig_is_not_quiet_while_retired_handle_is_closing() {
    let mut w = RigWorld::new(RigSource::Hotplug, Window::PreTake);
    let mut book = MBook::new(Some(w.path.clone()));
    // 停在登記前的那次開埠已發出（同 `run_manager_cell`）。
    book.issued = 1;
    let device = w.m.device(RIG_OLD);
    let _release_close = ReleaseClose(device.clone());
    device.pause_next_close();
    w.apply(MEv::Unplug, &mut book);
    w.apply(MEv::ReplugSame, &mut book);
    w.pause.resume();
    assert!(device.wait_paused(RPC), "拔除前的 handle 停在關閉途中");
    wait_until("背景工作結束，只剩關閉中的舊 handle", || {
        w.m.mgr.background_idle_for_test() && w.state() == "DETACHED"
    });
    assert!(!w.is_quiet(), "關閉中的舊 handle 不算靜止");
    device.release_pause();
    assert!(w.settle_quiet(), "關閉後重開並靜止");
    let violations = judge_manager_cell(&w, book, true, 0, 0, Vec::new());
    assert!(violations.is_empty(), "{violations:?}");
}

/// manager 層的兩個乘積，放行後都推進到靜止再檢查：
/// - 在途開埠：來源 × 停住位置（登記後開啟中、登記前、作業收尾）× 停住期間的事件 × 開埠結果。
/// - 未消費預開（OD-63，[`parked_cells`]）：parked handle 的關閉者（改綁離開、clear、release、拔除、改指）× 停住位置（關閉中、
///   已結算未收尾）× 停住期間的事件，以及佔位退休的落盤已有結果、交接作業收尾之前 × 期間的事件。
///
/// 靜止以明確事件判定（[`RigWorld::settle_quiet`]）：先等受追蹤的執行緒（actor、I/O、開埠、attach worker）都停在等待點，再查背景
/// 工作計數歸零、作業表空、帳本空、沒有關閉中的舊 handle、狀態離開 ATTACHING／RECOVERING。期限只用來結束停住的格子並記為
/// 違反，不以經過的時間判定通過。
///
/// 檢查：Q1（停在 ATTACHING／RECOVERING）、Q2（RPC 沒有回覆或執行緒 panic）、Q3（時序中同時兩個 handle）、Q4（殘留作業、
/// 帳本紀錄或背景工作）、Q5（消失又出現或 clear 受理後、裝置在線卻 0 handle）、Q6（改指後沒有新的使用者操作卻開了新路徑）。
/// 被拒絕的 clear（回覆 `ok:false`）不改變 Q5／Q6 的判定，與 actor 層相同。Q7（移除前比對 token）直接檢查：停住期間登記的
/// `Opening` 在沒有終態的情況下從帳本消失或換 token 即為違反（`RigWorld::check_opening`）。
///
/// 深度：停住期間預設最多 2 個事件；`SW_V053_MGR_DEPTH=3` 再加一層（見 `docs/session-convergence.md` 第 7.2 節的數字）。
/// 收尾停住的格子只產生在 W6 外部 attach：熱插等來源的 attach worker 只送通知、在開埠停住點之前就已收尾，收尾鉤子會改由
/// 之後才起的作業觸發而失去決定性（實測這些格子的收尾事件全部沒有送達）。fallback session 的模板登入等待縮短為 0.2 秒
/// （[`detached_fallback`]），收斂邏輯不依賴等待長度。
///
/// 沒有涵蓋：關閉失敗、recover（actor 層涵蓋）；兩個裝置快照同時處理（產品以 `pump_lock` 序列化，見設計文件第 7.3 節）。
#[test]
fn v053_convergence_manager_exhaustive() {
    let begun = std::time::Instant::now();
    // 每格：標籤、事件數、執行。
    type Run = Box<dyn Fn() -> Vec<(String, String)>>;
    let mut cells: Vec<(String, usize, Run)> = Vec::new();
    for cell in manager_cells() {
        cells.push((
            format!(
                "{:?} × {:?} × {:?} × {:?} × post={:?}",
                cell.source, cell.window, cell.pre, cell.open, cell.post
            ),
            cell.pre.len() + usize::from(cell.post.is_some()),
            Box::new(move || run_manager_cell(&cell)),
        ));
    }
    for cell in parked_cells() {
        cells.push((
            format!(
                "{:?} × closer={:?} × {:?}",
                cell.start, cell.closer, cell.during
            ),
            cell.during.len() + usize::from(cell.closer.is_some()),
            Box::new(move || run_parked_cell(&cell)),
        ));
    }
    let mut found: std::collections::BTreeMap<String, (usize, String, String)> = Default::default();
    let mut all = Vec::new();
    let mut timings = Vec::new();
    // 除錯用：只跑標籤含此字串的格子（例如重現某個最短順序）。`SW_V053_MGR_TRACE=1` 另外印出每一步的狀態，但每一步多一次 actor
    // 屏障，會改變時序：與 actor 快慢有關的違反要不加它重現。
    let only = std::env::var("SW_V053_MGR_ONLY").ok();
    for (label, length, run) in &cells {
        let (label, length) = (label.clone(), *length);
        if only.as_deref().is_some_and(|only| !label.contains(only)) {
            continue;
        }
        let cell_begun = std::time::Instant::now();
        let result = catch_unwind(AssertUnwindSafe(run));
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
        // 每類保留事件最少的一格（停住期間的事件數＋收尾事件或關閉者）。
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
    assert_eq!(
        open_paths(&effects),
        Vec::<String>::new(),
        "前置：舊 handle 關閉前不另開"
    );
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
    effects.extend(h.advance(Duration::from_millis(
        sw_core::resources::DRAIN_TIMEOUT_MS - 100,
    )));
    assert_eq!(
        h.public()["state"],
        PyValue::from("RECOVERING"),
        "寬限內不離開"
    );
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
                assert_eq!(
                    open_paths(&effects),
                    Vec::<String>::new(),
                    "{case}：舊 handle 關閉前不開"
                );
            }
        }
        let path = if case == "在線" { MOVED } else { MOVED_2 };
        let effects = settle_then_grace(&mut h, epoch, stop);
        assert_eq!(reattaches(&effects), 1, "{case}：交 manager 再解析恰好一次");
        assert_eq!(h.public()["state"], PyValue::from("ATTACHING"), "{case}");
        assert_eq!(h.public()["drain_stalled"], PyValue::Bool(false), "{case}");
        assert_eq!(
            h.public()["device_by_id"],
            PyValue::from(DEVICE_BY_ID),
            "{case}：不改綁"
        );
        assert_eq!(
            open_paths(&plug(&mut h, path)),
            vec![path.to_string()],
            "{case}"
        );
        let later = h.advance(PAST_DRAIN);
        assert_eq!(
            open_paths(&later).len() + reattaches(&later),
            0,
            "{case}：只接回一次"
        );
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
    assert_eq!(
        open_paths(&effects).len() + reattaches(&effects),
        0,
        "離線不開埠"
    );
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(h.public()["last_error"], PyValue::from("DEVICE_REMOVED"));
    assert_eq!(
        open_paths(&plug(&mut h, MOVED_2)),
        vec![MOVED_2.to_string()]
    );
}

/// bind 等待期間最後的裝置事件是改指：收斂為 `DETACHED`＋DEVICE_REBOUND_REQUIRED，不自動開新路徑（Q6，issue 384）。
/// 前置是 DETACHED 上的 `device.attach` 落盤失敗、退休 bridge 仍在關閉（沒有已交接的 bridge，改指不會自動接回）。
#[test]
fn v053_bind_timeout_after_retarget_does_not_open_new_path() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    plug(&mut h, REAL_PATH);
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Err(OpenFailure::Other(PalError::io(
            5,
            "[Errno 5] Input/output error",
        ))),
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
    assert_eq!(
        open_paths(&effects).len() + reattaches(&effects),
        0,
        "改指後不自動開埠"
    );
    assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
    assert_eq!(
        h.public()["last_error"],
        PyValue::from("DEVICE_REBOUND_REQUIRED")
    );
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
    assert_eq!(
        open_paths(&effects).len() + reattaches(&effects),
        0,
        "RELEASED 不自動接回"
    );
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
            assert_eq!(
                reply.unwrap().get("action"),
                Some(&PyValue::from("REATTACH"))
            );
            assert_eq!(open_paths(&effects), vec![MOVED.to_string()]);
            let later = h.advance(PAST_DRAIN);
            assert_eq!(open_paths(&later).len() + reattaches(&later), 0, "只開一次");
            assert_eq!(h.public()["state"], PyValue::from("ATTACHING"));
        } else {
            let bound = h.rpc(bind_target()).unwrap();
            assert_eq!(bound.get("ok"), Some(&PyValue::Bool(true)), "{bound:?}");
            let later = h.advance(PAST_DRAIN);
            assert_eq!(
                open_paths(&later).len() + reattaches(&later),
                0,
                "計時器不再動作"
            );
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
        assert!(
            rx.try_recv().expect("落盤失敗應回覆").is_err(),
            "bind 回例外"
        );
        assert_eq!(h.public()["state"], PyValue::from("DETACHED"));
        assert_eq!(
            reattaches(&effects),
            usize::from(replugged),
            "插回={replugged}：再解析次數"
        );
        assert_eq!(open_paths(&effects), Vec::<String>::new());
    }
}

/// 0.5.3 收斂（Q5）：開埠在途時收到同路徑的 `DeviceAttached`，由那次開埠代表。那次開埠因 by_id 還被別人占用（佔位退休交接中
/// 的 handle）而根本沒有開（`CloseBlocked`）時，這個通知不得遺失：收斂後重新 attach 一次；期間已改指者照 BC-40 不接回。
#[test]
fn v053_attach_notice_absorbed_by_blocked_open_is_not_lost() {
    for (label, absorbed, retargeted, reattach) in [
        ("期間沒有通知", false, false, 0),
        ("期間有同路徑通知", true, false, 1),
        ("期間有通知、之後改指", true, true, 0),
    ] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        let mut effects = plug(&mut h, REAL_PATH);
        assert_eq!(open_paths(&effects), [REAL_PATH], "{label}：前置開埠");
        effects = Vec::new();
        if absorbed {
            effects.extend(plug(&mut h, REAL_PATH));
        }
        if retargeted {
            effects.extend(detach(&mut h, DetachReason::Rebound));
            effects.extend(plug(&mut h, MOVED));
        }
        effects.extend(h.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Err(OpenFailure::CloseBlocked),
        }));
        assert_eq!(reattaches(&effects), reattach, "{label}：再解析次數");
        assert_eq!(open_paths(&effects), Vec::<String>::new(), "{label}");
        let state = if reattach == 1 {
            "ATTACHING"
        } else {
            "DETACHED"
        };
        assert_eq!(h.public()["state"], PyValue::from(state), "{label}");
    }
}
