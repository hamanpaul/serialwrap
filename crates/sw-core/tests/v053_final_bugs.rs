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

#![cfg(feature = "test-fakes")]

mod support;

use std::time::Duration;

use support::*;
use sw_core::session_core::SessionRequest;
use sw_core::session_manager::SessionManager;
use sw_core::state_store::{LoadedState, ReleasedRow};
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
