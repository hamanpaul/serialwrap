//! 0.5.3 候選凍結前的既有缺陷（final-bugs）：每一項先列情況表，再逐列測試。
//!
//! 等待一律以事件或狀態為準（`wait_until`／`settle`／`recv_timeout` 的上限只是防呆），不以實際經過的時間判定。
//!
//! F4「改綁落盤失敗後立刻手動接上」（裝置在線與否以 manager 的裝置表為準；Python `attach_session` 直接查 `self._devices`，
//! `origin/main:sw_core/session_manager.py:3933-3944`）：
//!
//! | 改綁落盤失敗時的目標 | 之後的操作 | 預期 |
//! |---|---|---|
//! | 在線（同一塊板，之前開埠失敗停在 DETACHED） | `session.attach`、`session.recover` | 以目前路徑開一次、進 READY |
//! | 在線（另一塊沒有 session 的板） | 同上 | 同上，開的是新目標 |
//! | 在線裝置的另一個路徑（別名） | 同上，加上 `device.attach` | 同上 |
//! | 不在線 | `session.attach` | 照舊 `DEVICE_NOT_FOUND`，不開埠 |
//! | 在線，但受另一個 session 的 RELEASED 紀錄保護 | `session.attach`、`session.recover` | 照舊拒絕，不開埠 |
//! | 在線，但沒有任何操作 | — | 照舊停在 DETACHED，不自動接回（`docs/session-convergence.md` §8） |
//!
//! F2「`session.clear` 遇到 RELEASED 保護而提早返回」（Python `clear_session` 在同一把鎖內判定並取快照，
//! `origin/main:sw_core/session_manager.py:3045`）。`released:true` 與附帶的 session 欄位必須是同一時點的事實：
//!
//! | 查詢開始時的 session | 查詢途中 | 預期 |
//! |---|---|---|
//! | READY | release 完成 | `released:true`，session 為當下的 RELEASED 與釋出者；不重新開埠 |
//! | READY | release 完成、又 `device.attach` 接回 READY | 照一般 clear 執行，不回 `released:true` |
//! | DETACHED，板子受另一個 session 的 RELEASED 紀錄保護 | — | 照舊 `released:true`，不開埠 |
//! | READY（已用 `device.attach` 接上受別的紀錄保護的板子） | — | 照一般 clear 執行並接回，不回 `released:true` |
//!
//! F1「RELEASED 上的 `device.attach` 開埠成功但落盤失敗，之後 bind 逾時」。落盤失敗時釋出沒有解除（`docs/session-convergence.md`
//! §5.5：寬限到期回到 RELEASED），所以期間的 `RECOVERING` 只是暫時狀態；其他操作不得把它當成一般的 `RECOVERING`。Python 的
//! `recover_session`、`clear_session` 遇到仍在 `_released_by_ids` 的 by_id 一律只回 `released:true`（`:3045`、`:7953`）：
//!
//! | 停在 RECOVERING 的時點 | 事件 | 預期 |
//! |---|---|---|
//! | 舊 handle 還在關閉、寬限中、舊 handle 關閉失敗 | `session.recover`（帶不帶 `--force`）、`session.clear` | `released:true`，立即回到 RELEASED；釋出者、時間、理由、`last_error` 不變；不開埠 |
//! | 舊 handle 還在關閉、寬限中 | 拔除、清單判定消失、改指 | 同 RELEASED：不改狀態，寬限到期回到 RELEASED |
//! | 同上 | 重試 `session.bind` | 照舊改綁；釋出欄位一起清掉 |
//! | RELEASED 或同上，bind 還在等舊 handle 關閉 | 同一塊板拔除又插回，之後改綁落盤失敗 | 插回只通知一次，由 actor 交 manager 再解析；最後是改指或沒有拔插時照舊停在 DETACHED（§5.1） |
//!
//! 落盤失敗之後的 `state.json`（失敗的那次寫入沒有發生，釋出紀錄必須留著）：
//!
//! | 落盤失敗後 | 預期 |
//! |---|---|
//! | 任何一次成功的存檔（例如 `alias.set`） | `state.json` 仍有這筆釋出紀錄，重啟後仍是 RELEASED |
//! | 落盤途中收到 `device.release` 或 shutdown | 同上 |

#![cfg(feature = "test-fakes")]

mod support;

use std::time::Duration;

use support::*;
use sw_core::mailbox::{ControlEvent, DetachReason};
use sw_core::session_core::{Effect, SessionRequest};
use sw_core::session_manager::SessionManager;
use sw_core::state_store::{LoadedState, ReleasedRow, StateDelta};
use sw_pal::fakes::serial::FakeDevice;
use sw_pal::traits::DeviceInfo;
use sw_pal::traits::{OpenError, PalError, PalErrorKind};
use sw_proto::pyjson::{PyDict, PyValue};

const RPC: Duration = Duration::from_secs(10);
const COM: &str = "COM0";
/// [`ManagerRig::single_target`] 的宣告裝置與實體路徑。
const A: &str = "/s/by-id/usb-A";
const A_REAL: &str = "/dev/ttyOLD";
const A_ALIAS: &str = "/s/by-path/port-A";
const B: &str = "/s/by-id/usb-B";
const B_REAL: &str = "/dev/ttyB";

const SHELL: &str = "{com: COM0, profile: t, act_no: 1, alias: lab, device_by_id: /s/by-id/usb-A}";

fn no_space() -> PalError {
    PalError::io(28, "[Errno 28] No space left on device")
}

/// 每一次重新接上都回應的 shell（`on_tx_reply` 只回一次）。
fn persistent_shell(dev: &FakeDevice) {
    install_shell_replies(dev);
    dev.on_tx_match("^$", Box::new(|_| b"root@t:/# ".to_vec()));
}

fn is_ok(reply: &PyDict) -> bool {
    reply.get("ok") == Some(&PyValue::Bool(true))
}

fn code(reply: &PyDict) -> Option<String> {
    s_of(reply, "error_code")
}

// ───────────────────────────── F4 ─────────────────────────────

/// 改綁的目標與裝置在線情形。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rebind {
    /// 同一塊板：之前開埠失敗，session 停在 DETACHED。
    Same,
    /// 另一塊在線、沒有 session 的板。
    Other,
    /// 自己這塊板的另一個路徑。
    Alias,
    /// 不在線的裝置。
    Offline,
}

/// 建立 COM0 並讓 `session.bind` 的落盤失敗；回傳 rig 與目標板的實體路徑。
fn rebind_commit_fails(kind: Rebind) -> (ManagerRig, &'static str) {
    let m = ManagerRig::single_target(&manager_yaml(&[SHELL]));
    persistent_shell(&m.dev);
    let mut online = m.snapshot();
    if kind == Rebind::Alias {
        online[0].1.aliases = vec![A_ALIAS.to_string()];
    }
    if kind == Rebind::Same {
        m.serial.fail_next_open(
            A_REAL,
            OpenError::Other(PalError::plain(PalErrorKind::Io, "開埠失敗")),
        );
    }
    m.mgr.update_devices(&online);
    m.mgr.bootstrap_attach();
    let (target, real) = match kind {
        Rebind::Same => {
            wait_until("開埠失敗停在 DETACHED", || {
                m.serial.open_attempts(A_REAL) == 1
                    && m.state_of(COM).as_deref() == Some("DETACHED")
            });
            (A, A_REAL)
        }
        Rebind::Other => {
            m.wait_state(COM, "READY");
            let dev = m.serial.add_device(B_REAL);
            persistent_shell(&dev);
            online.push((
                B.to_string(),
                DeviceInfo {
                    usb: None,
                    by_id: B.to_string(),
                    real_path: B_REAL.to_string(),
                    aliases: Vec::new(),
                },
            ));
            m.mgr.update_devices(&online);
            m.wait_state("COM1", "READY");
            // 動態 session 改綁到不在線的裝置：B 在線，但沒有自己的 session。
            let moved = m.mgr.bind("COM1", "/s/by-id/usb-gone").expect("COM1 改綁");
            assert!(is_ok(&moved), "前置：{moved:?}");
            wait_until("B 的舊 handle 關閉", || !dev.is_open());
            (B, B_REAL)
        }
        Rebind::Alias => {
            m.wait_state(COM, "READY");
            (A_ALIAS, A_REAL)
        }
        Rebind::Offline => {
            m.wait_state(COM, "READY");
            (B, B_REAL)
        }
    };
    m.settle("改綁之前");
    m.fs.fail_next_atomic_write(no_space());
    assert!(m.mgr.bind(COM, target).is_err(), "前置：改綁落盤失敗");
    m.settle("改綁落盤失敗之後");
    let session = m.session(COM);
    assert_eq!(s_of(&session, "state").as_deref(), Some("DETACHED"));
    assert_eq!(s_of(&session, "device_by_id").as_deref(), Some(target));
    (m, real)
}

fn attach_requests(kind: Rebind) -> Vec<(&'static str, SessionRequest)> {
    let mut requests = vec![
        ("session.attach", SessionRequest::SessionAttach),
        (
            "session.recover",
            SessionRequest::Recover {
                timeout_s: 2.0,
                force: false,
            },
        ),
    ];
    if kind == Rebind::Alias {
        // 其餘情形 `device.attach` 自帶裝置快照，本來就接得上。
        requests.push((
            "device.attach",
            SessionRequest::DeviceAttach { force: false },
        ));
    }
    requests
}

fn assert_manual_attach_opens(kind: Rebind) {
    for (name, req) in attach_requests(kind) {
        let (m, real) = rebind_commit_fails(kind);
        let before = m.serial.open_attempts(real);
        let sid = m.mgr.resolve(COM).expect("COM0");
        let reply = m.mgr.route(&sid, req, RPC).expect("RPC 應回覆");
        assert!(is_ok(&reply), "{kind:?} {name}：裝置在線卻被拒 {reply:?}");
        m.wait_state(COM, "READY");
        assert_eq!(
            m.serial.open_attempts(real) - before,
            1,
            "{kind:?} {name}：恰好開一次"
        );
        assert_eq!(m.session_last_error(COM), None, "{kind:?} {name}");
    }
}

#[test]
fn f4_manual_attach_after_failed_rebind_to_same_online_board() {
    assert_manual_attach_opens(Rebind::Same);
}

#[test]
fn f4_manual_attach_after_failed_rebind_to_other_online_board() {
    assert_manual_attach_opens(Rebind::Other);
}

#[test]
fn f4_manual_attach_after_failed_rebind_to_alias_of_online_board() {
    assert_manual_attach_opens(Rebind::Alias);
}

/// 對照：目標真的不在線時照舊 `DEVICE_NOT_FOUND`；在線而沒有任何操作時照舊停在 DETACHED。
#[test]
fn f4_offline_target_and_idle_session_keep_existing_behavior() {
    let (m, _) = rebind_commit_fails(Rebind::Offline);
    let opens = m.events().len();
    let sid = m.mgr.resolve(COM).expect("COM0");
    let reply = m
        .mgr
        .route(&sid, SessionRequest::SessionAttach, RPC)
        .expect("RPC 應回覆");
    assert_eq!(
        code(&reply).as_deref(),
        Some("DEVICE_NOT_FOUND"),
        "{reply:?}"
    );
    m.settle("離線目標被拒之後");
    assert_eq!(m.events().len(), opens, "不開埠");

    let (m, real) = rebind_commit_fails(Rebind::Same);
    let before = m.serial.open_attempts(real);
    m.advance(Duration::from_secs(10));
    assert_eq!(m.state_of(COM).as_deref(), Some("DETACHED"));
    assert_eq!(m.serial.open_attempts(real), before, "沒有操作時不自動接回");
}

/// COM0 綁定的板子 `B` 在線，但由另一個 session（COM3）的 RELEASED 紀錄保護：重啟後讀回的 `state.json`。
fn board_released_by_other_session() -> (ManagerRig, FakeDevice) {
    let mut loaded = LoadedState::default();
    loaded.bindings.insert("t:COM0".into(), B.into());
    loaded.released.insert(
        "t:COM3".to_string(),
        ReleasedRow {
            by_id: PyValue::from(B),
            released_by: PyValue::from("agent"),
            released_at: PyValue::from("2026-10-21T00:00:00"),
            reason: PyValue::from("manual"),
        },
    );
    let m = ManagerRig::with(&manager_yaml(&[SHELL]), loaded, None);
    let dev = m.add_device_at(B, B_REAL);
    persistent_shell(&dev);
    m.mgr.update_devices(&m.snapshot());
    m.mgr.bootstrap_attach();
    m.settle("啟動");
    assert_eq!(m.state_of(COM).as_deref(), Some("DETACHED"));
    assert_eq!(m.state_of("COM3").as_deref(), Some("RELEASED"));
    (m, dev)
}

/// 裝置在線但仍受 RELEASED 保護（紀錄屬於另一個 session）：手動接上不得因為裝置在線就打開它，要用 `device.attach` 解除。
#[test]
fn f4_manual_attach_does_not_open_board_released_by_other_session() {
    for (name, req) in attach_requests(Rebind::Other) {
        let (m, dev) = board_released_by_other_session();
        let sid = m.mgr.resolve(COM).expect("COM0");
        let reply = m.mgr.route(&sid, req, RPC).expect("RPC 應回覆");
        m.settle("手動接上之後");
        assert!(!is_ok(&reply), "{name}：{reply:?}");
        assert_eq!(dev.open_count(), 0, "{name}：受保護的板子不得開埠");
        assert_eq!(m.state_of("COM3").as_deref(), Some("RELEASED"), "{name}");
    }
}

// ───────────────────────────── F2 ─────────────────────────────

fn ready_rig() -> ManagerRig {
    let m = ManagerRig::single_target(&manager_yaml(&[SHELL]));
    persistent_shell(&m.dev);
    m.ready()
}

fn release(mgr: &SessionManager, sid: &str) -> PyDict {
    let request = SessionRequest::Release {
        source: "agent:f2".to_string(),
        reason: PyValue::from("handoff"),
    };
    mgr.route(sid, request, RPC).expect("release 應回覆")
}

fn session_of(reply: &PyDict) -> PyDict {
    match reply.get("session") {
        Some(PyValue::Dict(session)) => session.clone(),
        other => panic!("回應沒有 session：{other:?}"),
    }
}

#[test]
fn f2_clear_overtaken_by_release_returns_current_released_session() {
    let m = ready_rig();
    let sid = m.mgr.resolve(COM).expect("COM0");
    let (mgr, target) = (m.mgr.clone(), sid.clone());
    m.mgr.set_clear_snapshot_hook_for_test(Box::new(move || {
        assert!(is_ok(&release(&mgr, &target)));
    }));
    let opens = m.serial.open_attempts(A_REAL);
    let reply = m
        .mgr
        .route(&sid, SessionRequest::Clear, RPC)
        .expect("clear 應回覆");
    assert_eq!(
        reply.get("released"),
        Some(&PyValue::Bool(true)),
        "{reply:?}"
    );
    let session = session_of(&reply);
    let live = m.session(COM);
    for key in [
        "state",
        "released_by",
        "released_at",
        "released_reason",
        "last_error",
        "alias",
    ] {
        assert_eq!(
            session.get(key),
            live.get(key),
            "{key}：回覆與當下不同 {reply:?}"
        );
    }
    assert_eq!(
        s_of(&session, "state").as_deref(),
        Some("RELEASED"),
        "{reply:?}"
    );
    assert_eq!(s_of(&session, "released_by").as_deref(), Some("agent:f2"));
    m.settle("clear 之後");
    assert_eq!(
        m.state_of(COM).as_deref(),
        Some("RELEASED"),
        "clear 不解除釋出"
    );
    assert_eq!(m.serial.open_attempts(A_REAL), opens, "不重新開埠");
    assert!(
        m.load_state_now().released.contains_key(&sid),
        "{}",
        m.state_text()
    );
}

#[test]
fn f2_clear_overtaken_by_release_and_attach_clears_live_session() {
    let m = ready_rig();
    let sid = m.mgr.resolve(COM).expect("COM0");
    let (mgr, target) = (m.mgr.clone(), sid.clone());
    m.mgr.set_clear_snapshot_hook_for_test(Box::new(move || {
        assert!(is_ok(&release(&mgr, &target)));
        let attach = SessionRequest::DeviceAttach { force: false };
        assert!(is_ok(
            &mgr.route(&target, attach, RPC).expect("attach 應回覆")
        ));
        wait_until("device.attach 接回 READY", || {
            mgr.list_sessions()
                .iter()
                .any(|s| s_of(s, "state").as_deref() == Some("READY"))
        });
    }));
    let opens = m.serial.open_attempts(A_REAL);
    let reply = m
        .mgr
        .route(&sid, SessionRequest::Clear, RPC)
        .expect("clear 應回覆");
    assert!(is_ok(&reply), "{reply:?}");
    assert_eq!(reply.get("released"), None, "{reply:?}");
    wait_until("clear 之後重新開埠", || {
        m.serial.open_attempts(A_REAL) == opens + 2
    });
    m.wait_state(COM, "READY");
}

#[test]
fn f2_clear_of_session_whose_board_is_released_by_other_session() {
    let (m, dev) = board_released_by_other_session();
    let sid = m.mgr.resolve(COM).expect("COM0");
    let reply = m
        .mgr
        .route(&sid, SessionRequest::Clear, RPC)
        .expect("clear 應回覆");
    assert_eq!(
        reply.get("released"),
        Some(&PyValue::Bool(true)),
        "{reply:?}"
    );
    assert_eq!(
        s_of(&session_of(&reply), "state").as_deref(),
        Some("DETACHED")
    );
    m.settle("clear 之後");
    assert_eq!(dev.open_count(), 0, "受保護的板子不得開埠");

    let attach = SessionRequest::DeviceAttach { force: false };
    assert!(is_ok(
        &m.mgr.route(&sid, attach, RPC).expect("attach 應回覆")
    ));
    m.wait_state(COM, "READY");
    let reply = m
        .mgr
        .route(&sid, SessionRequest::Clear, RPC)
        .expect("clear 應回覆");
    assert!(is_ok(&reply), "{reply:?}");
    assert_eq!(reply.get("released"), None, "COM0 正持有這塊板：{reply:?}");
    wait_until("clear 之後重新開埠", || dev.open_count() == 2);
    m.wait_state(COM, "READY");
}

// ───────────────────────────── F1 ─────────────────────────────

/// bind 等待期限與逾時後的寬限（`resources::DRAIN_TIMEOUT_MS`）再多 100 ms。
const PAST_DRAIN: Duration = Duration::from_millis(sw_core::resources::DRAIN_TIMEOUT_MS + 100);

/// 原本 RELEASED 的 session 因 bind 停在 RECOVERING 的時點。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stalled {
    /// bind 已逾時，退休 bridge 的舊 handle 還在關閉。
    Closing,
    /// 舊 handle 已確認關閉，寬限計時中。
    Grace,
    /// 舊 handle 關閉失敗（未確認關閉），bind 立即回覆。
    CloseFailed,
}

fn released_fields(session: &PyDict) -> Vec<Option<PyValue>> {
    [
        "state",
        "released_by",
        "released_at",
        "released_reason",
        "last_error",
        "device_by_id",
    ]
    .iter()
    .map(|key| session.get(key).cloned())
    .collect()
}

/// RELEASED 上的 `device.attach` 開埠成功、落盤失敗：狀態還原為 RELEASED，退休 bridge 的舊 handle 還在關閉。
fn released_attach_commit_fails(h: &mut CoreHarness) -> (u64, sw_core::drain::StopId) {
    h.to_ready();
    let (released, _) = h.rpc_deferred(SessionRequest::Release {
        source: "agent:f1".into(),
        reason: PyValue::from("handoff"),
    });
    let (epoch, stop) = h.pending_stop();
    h.receipt(epoch, stop).feed();
    assert!(is_ok(&released.try_recv().expect("release 收尾").unwrap()));
    h.state_store.fail_next_commit(no_space());
    let (attach, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
    let opened = h.opened_bridge(REAL_PATH);
    h.feed(ControlEvent::BridgeOpened {
        epoch_hint: 0,
        result: Ok(opened),
    });
    assert!(attach.try_recv().expect("落盤失敗應回覆").is_err());
    assert_eq!(h.public()["state"], PyValue::from("RELEASED"), "前置");
    h.pending_stop()
}

/// 前置走完後停在 RECOVERING；回傳 RELEASED 時的公開欄位與（還在關閉時的）回條身分。
fn stall_from_released(
    h: &mut CoreHarness,
    phase: Stalled,
) -> (Vec<Option<PyValue>>, Option<(u64, sw_core::drain::StopId)>) {
    let (epoch, stop) = released_attach_commit_fails(h);
    let before = released_fields(&h.public());
    let (bind, _) = h.rpc_deferred(SessionRequest::Bind { by_id: B.into() });
    if phase == Stalled::CloseFailed {
        h.receipt(epoch, stop).handle_closed(false).feed();
    } else {
        h.advance(PAST_DRAIN);
    }
    let reply = bind.try_recv().expect("bind 應回覆").unwrap();
    assert_eq!(
        code(&reply).as_deref(),
        Some("SESSION_RECOVERING"),
        "{reply:?}"
    );
    if phase == Stalled::Grace {
        h.receipt(epoch, stop).handle_closed(true).feed();
    }
    assert_eq!(h.public()["state"], PyValue::from("RECOVERING"), "前置");
    (before, (phase == Stalled::Closing).then_some((epoch, stop)))
}

fn opens(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|effect| matches!(effect, Effect::OpenBridge { .. } | Effect::Reattach { .. }))
        .count()
}

/// 舊 handle 之後才確認關閉、所有期限都過去：仍是 RELEASED，欄位不變，沒有自動開埠。
fn assert_stays_released(
    h: &mut CoreHarness,
    before: &[Option<PyValue>],
    closing: Option<(u64, sw_core::drain::StopId)>,
    what: &str,
) {
    let mut effects = Vec::new();
    if let Some((epoch, stop)) = closing {
        effects.extend(h.receipt(epoch, stop).handle_closed(true).feed());
    }
    effects.extend(h.advance(PAST_DRAIN));
    effects.extend(h.advance(PAST_DRAIN));
    assert_eq!(released_fields(&h.public()), before, "{what}：最後");
    assert_eq!(opens(&effects), 0, "{what}：不自動開埠");
}

#[test]
fn f1_recover_and_clear_while_bind_stalled_return_to_released() {
    let recover = |force| SessionRequest::Recover {
        timeout_s: 2.0,
        force,
    };
    for phase in [Stalled::Closing, Stalled::Grace, Stalled::CloseFailed] {
        for (name, req) in [
            ("recover", recover(false)),
            ("recover --force", recover(true)),
            ("clear", SessionRequest::Clear),
        ] {
            let what = format!("{phase:?} {name}");
            let mut h = CoreHarness::new(SHELL_PROFILE);
            let (before, closing) = stall_from_released(&mut h, phase);
            let (rx, effects) = h.rpc_deferred(req);
            let reply = rx.try_recv().expect("應立即回覆").unwrap();
            assert!(is_ok(&reply), "{what}：{reply:?}");
            assert_eq!(
                reply.get("released"),
                Some(&PyValue::Bool(true)),
                "{what}：{reply:?}"
            );
            assert_eq!(
                released_fields(&session_of(&reply)),
                before,
                "{what}：回覆的 session"
            );
            assert_eq!(released_fields(&h.public()), before, "{what}：公開欄位");
            assert_eq!(opens(&effects), 0, "{what}：不開埠");
            // 關閉失敗要由人處理：回到 RELEASED 不得抹掉這項證據。
            assert_eq!(
                h.public()["drain_stalled"],
                PyValue::Bool(phase == Stalled::CloseFailed),
                "{what}：drain_stalled"
            );
            assert_stays_released(&mut h, &before, closing, &what);
        }
    }
}

#[test]
fn f1_device_events_while_bind_stalled_keep_release() {
    let detached = |reason| ControlEvent::DeviceDetached {
        by_id: DEVICE_BY_ID.into(),
        reason,
    };
    let attached = |path: &str| ControlEvent::DeviceAttached {
        by_id: DEVICE_BY_ID.into(),
        real_path: path.into(),
    };
    for phase in [Stalled::Closing, Stalled::Grace] {
        for case in ["拔除", "清單判定消失", "拔除又插回", "改指"] {
            let what = format!("{phase:?} {case}");
            let mut h = CoreHarness::new(SHELL_PROFILE);
            let (before, closing) = stall_from_released(&mut h, phase);
            let events = match case {
                "拔除" => vec![detached(DetachReason::Removed)],
                "清單判定消失" => {
                    vec![ControlEvent::DeviceMissing, detached(DetachReason::Removed)]
                }
                "拔除又插回" => vec![detached(DetachReason::Removed), attached(REAL_PATH)],
                _ => vec![detached(DetachReason::Rebound), attached("/fake/tty-moved")],
            };
            for event in events {
                let effects = h.feed(event);
                assert_eq!(opens(&effects), 0, "{what}：不開埠");
            }
            assert_stays_released(&mut h, &before, closing, &what);
        }
    }
}

/// 對照：寬限中重試 bind 照舊改綁，釋出欄位一起清掉。
#[test]
fn f1_rebind_while_bind_stalled_clears_release() {
    let mut h = CoreHarness::new(SHELL_PROFILE);
    stall_from_released(&mut h, Stalled::Grace);
    let reply = h.rpc(SessionRequest::Bind { by_id: B.into() }).unwrap();
    assert!(is_ok(&reply), "{reply:?}");
    let session = h.public();
    assert_eq!(session["state"], PyValue::from("DETACHED"));
    assert_eq!(session["device_by_id"], PyValue::from(B));
    for key in ["released_by", "released_at", "released_reason"] {
        assert_eq!(session[key], PyValue::Null, "{key}");
    }
}

/// 釋出中的 session 不處理拔插；bind 等待期間的插回仍要記住，改綁落盤失敗時才接得回來。
#[test]
fn f1_replug_while_bind_waits_is_not_lost_when_rebind_commit_fails() {
    for stalled in [false, true] {
        for (case, reattach) in [("拔除又插回", 1), ("改指", 0), ("沒有拔插", 0)] {
            let what = format!("先前已有 bind 逾時={stalled} {case}");
            let mut h = CoreHarness::new(SHELL_PROFILE);
            let (epoch, stop) = if stalled {
                let (_, closing) = stall_from_released(&mut h, Stalled::Closing);
                closing.expect("舊 handle 還在關閉")
            } else {
                released_attach_commit_fails(&mut h)
            };
            let (ack, _ack_rx) = crossbeam_channel::bounded(1);
            let (bind, _) = h.rpc_deferred(SessionRequest::BindWithAck {
                by_id: DEVICE_BY_ID.into(),
                ack,
                opening_token: None,
            });
            let reason = match case {
                "拔除又插回" => Some(DetachReason::Removed),
                "改指" => Some(DetachReason::Rebound),
                _ => None,
            };
            if let Some(reason) = reason {
                h.feed(ControlEvent::DeviceDetached {
                    by_id: DEVICE_BY_ID.into(),
                    reason,
                });
                h.feed(ControlEvent::DeviceAttached {
                    by_id: DEVICE_BY_ID.into(),
                    real_path: "/fake/tty-moved".into(),
                });
            }
            assert!(bind.try_recv().is_err(), "{what}：前置：bind 還在等");
            h.state_store.fail_next_commit(no_space());
            let effects = h.receipt(epoch, stop).handle_closed(true).feed();
            assert!(
                bind.try_recv().expect("改綁落盤失敗應回覆").is_err(),
                "{what}"
            );
            assert_eq!(opens(&effects), reattach, "{what}：再解析次數");
            assert_eq!(h.public()["state"], PyValue::from("DETACHED"), "{what}");
            assert_eq!(h.public()["released_by"], PyValue::Null, "{what}");
        }
    }
}

/// 落盤途中又收到 `device.release` 或 shutdown，之後落盤失敗：釋出紀錄同樣要補回 `state.json`。
#[test]
fn f1_attach_commit_failure_under_stop_writes_release_row_back() {
    for case in ["release", "shutdown"] {
        let mut h = CoreHarness::new(SHELL_PROFILE);
        h.to_ready();
        let (released, _) = h.rpc_deferred(SessionRequest::Release {
            source: "agent:f1".into(),
            reason: PyValue::from("handoff"),
        });
        let (epoch, stop) = h.pending_stop();
        h.receipt(epoch, stop).feed();
        assert!(is_ok(&released.try_recv().expect("release 收尾").unwrap()));
        let row = h.state_store.last_released();
        assert_eq!(row.len(), 1, "前置");

        h.defer_state_commits();
        let (_attach, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
        let opened = h.opened_bridge(REAL_PATH);
        h.feed(ControlEvent::BridgeOpened {
            epoch_hint: 0,
            result: Ok(opened),
        });
        let unrelease = h.pending_state_commit_ids();
        assert_eq!(unrelease.len(), 1, "{case}：前置");
        let (release_tx, release_rx) = crossbeam_channel::bounded(1);
        if case == "release" {
            h.feed(ControlEvent::Request {
                req: SessionRequest::Release {
                    source: "agent:other".into(),
                    reason: PyValue::Null,
                },
                reply: release_tx,
            });
        } else {
            h.feed(ControlEvent::Shutdown { reply: release_tx });
        }
        // manager 送出落盤時已把紀錄從記憶體 model 拿掉；失敗後要再寫一次才補得回來。
        h.state_store
            .apply(StateDelta::Unreleased {
                sid: row.keys().next().expect("一筆紀錄").clone(),
            })
            .unwrap();
        h.fail_state_commit(unrelease[0], no_space());
        let (epoch, stop) = h.pending_stop();
        h.receipt(epoch, stop).handle_closed(true).feed();
        for commit in h.pending_state_commit_ids() {
            h.complete_state_commit(commit);
        }
        assert_eq!(h.state_store.last_released(), row, "{case}：釋出紀錄");
        assert!(
            is_ok(&release_rx.try_recv().expect("停止應回覆").unwrap()),
            "{case}"
        );
    }
}

fn assert_release_persisted(m: &ManagerRig, sid: &str, before: &[Option<PyValue>], what: &str) {
    m.settle(what);
    assert_eq!(released_fields(&m.session(COM)), before, "{what}：公開欄位");
    let row = m
        .load_state_now()
        .released
        .get(sid)
        .cloned()
        .unwrap_or_else(|| panic!("{what}：state.json 遺失釋出紀錄 {}", m.state_text()));
    assert_eq!(row.by_id, PyValue::from(A), "{what}");
    assert_eq!(Some(row.released_by), before[1], "{what}");
    assert_eq!(Some(row.released_at), before[2], "{what}");
    assert_eq!(Some(row.reason), before[3], "{what}");
}

/// `device.attach` 的落盤失敗後，之後任何一次成功的存檔都不得把釋出紀錄從 `state.json` 拿掉。
#[test]
fn f1_failed_attach_commit_keeps_release_row_in_later_saves() {
    let m = ready_rig();
    let sid = m.mgr.resolve(COM).expect("COM0");
    assert!(is_ok(&release(&m.mgr, &sid)));
    let before = released_fields(&m.session(COM));
    m.fs.fail_next_atomic_write(no_space());
    let attach = SessionRequest::DeviceAttach { force: true };
    assert!(m.mgr.route(&sid, attach, RPC).is_err(), "前置：落盤失敗");
    assert_release_persisted(&m, &sid, &before, "落盤失敗後");
    assert!(is_ok(&m.mgr.alias_set(&sid, "renamed").expect("alias")));
    assert_release_persisted(&m, &sid, &before, "之後的存檔");
}

/// F1 的完整順序：落盤失敗 → bind 逾時進 RECOVERING → `session.recover --force`。
#[test]
fn f1_recover_force_after_bind_timeout_keeps_release_everywhere() {
    let m = ready_rig();
    let sid = m.mgr.resolve(COM).expect("COM0");
    assert!(is_ok(&release(&m.mgr, &sid)));
    let before = released_fields(&m.session(COM));
    m.dev.pause_next_close();
    m.fs.fail_next_atomic_write(no_space());
    let attach = SessionRequest::DeviceAttach { force: true };
    assert!(m.mgr.route(&sid, attach, RPC).is_err(), "前置：落盤失敗");
    assert!(m.dev.wait_paused(RPC), "前置：舊 handle 停在關閉途中");
    let bind = m.mgr.bind(&sid, "/s/by-id/f1-target").expect("bind 應回覆");
    assert_eq!(
        code(&bind).as_deref(),
        Some("SESSION_RECOVERING"),
        "前置：{bind:?}"
    );
    assert_eq!(m.state_of(COM).as_deref(), Some("RECOVERING"), "前置");
    m.dev.release_pause();
    m.settle("舊 handle 關閉");
    let opens = m.serial.open_attempts(A_REAL);

    let recover = SessionRequest::Recover {
        timeout_s: 2.0,
        force: true,
    };
    let reply = m.mgr.route(&sid, recover, RPC).expect("recover 應回覆");
    assert_eq!(
        reply.get("released"),
        Some(&PyValue::Bool(true)),
        "{reply:?}"
    );
    assert!(is_ok(&m.mgr.alias_set(&sid, "renamed").expect("alias")));
    assert_release_persisted(&m, &sid, &before, "recover 之後");
    m.advance(PAST_DRAIN);
    assert_release_persisted(&m, &sid, &before, "期限都過去之後");
    assert_eq!(m.serial.open_attempts(A_REAL), opens, "不得開埠");
}
