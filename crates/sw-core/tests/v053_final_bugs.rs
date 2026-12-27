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
//! | 在線裝置的另一個路徑（別名） | 同上 | 同上 |
//! | 不在線 | `session.attach` | 照舊 `DEVICE_NOT_FOUND`，不開埠 |
//! | 在線，但沒有任何操作 | — | 照舊停在 DETACHED，不自動接回（`docs/session-convergence.md` §8） |

#![cfg(feature = "test-fakes")]

mod support;

use std::time::Duration;

use support::*;
use sw_pal::fakes::serial::FakeDevice;
use sw_pal::traits::DeviceInfo;
use sw_core::session_core::SessionRequest;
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

fn attach_requests() -> [(&'static str, SessionRequest); 2] {
    [
        ("session.attach", SessionRequest::SessionAttach),
        (
            "session.recover",
            SessionRequest::Recover {
                timeout_s: 2.0,
                force: false,
            },
        ),
    ]
}

fn assert_manual_attach_opens(kind: Rebind) {
    for (name, req) in attach_requests() {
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
