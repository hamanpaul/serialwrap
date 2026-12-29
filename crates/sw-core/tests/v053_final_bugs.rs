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
//! | 補回這筆紀錄的存檔也失敗（G6） | 發一筆 WARNING；記憶體已補回，下一次成功的存檔寫入 |
//! | 補回成功 | 不發 WARNING |
//!
//! J1「補寫改掉釋出紀錄的 `by_id`」。啟動時由 `state.json` 還原的紀錄可能記著宣告裝置的另一個路徑，保護以紀錄的 `by_id` 為準；
//! 補寫若改記目前綁定的路徑，拔插後板子以原本的路徑出現就不再受保護：
//!
//! | 還原的 `RELEASED` 紀錄（`by_id` 是別名） | 預期 |
//! |---|---|
//! | `device.attach` 落盤失敗，補寫成功 | 整列與原本相同；拔除後以原路徑插回，不開埠 |
//! | 同上，補寫失敗，之後 `device.release` 重試存檔成功 | 同上 |
//! | `device.attach` 開埠或落盤途中收到 `device.release`（停止收尾時存檔） | 同上 |
//! | 同上，bind 逾時停在 RECOVERING，之後 `device.release` | 釋出者照這次 release；`by_id` 仍是原值 |
//! | 欄位不是字串（手動編輯過的 `state.json`） | 補寫原樣寫回 |
//! | `device.attach` 成功解除釋出，之後再 `device.release` | 新紀錄，記目前綁定的 `by_id` |
//!
//! J5「補寫失敗後重試 `device.release` 直接回成功」：
//!
//! | 補寫的結果 | 之後 | 預期 |
//! |---|---|---|
//! | 失敗 | `device.release`，存檔仍失敗 | 回存檔的錯誤；每次重試都真的存檔 |
//! | 失敗 | `device.release`，存檔成功 | `already_released:true`，`state.json` 有這筆紀錄 |
//! | 失敗，舊 handle 還在關閉 | `device.release` | 等關閉完成後存檔，回報存檔結果 |
//! | 還沒有結果 | `device.release` | 同上，不得先回成功 |
//! | 成功 | `device.release` | 照舊直接回 `already_released:true`，不再存檔 |
//! | 失敗 | `device.attach` | 照舊接得上，不因為補寫失敗而被拒 |
//!
//! F5「`file.push`／`file.pull` 的工具探測還沒有結果就回工具缺少」。純逾時（始終沒有命中 prompt）本來就回
//! `TRANSFER_TIMEOUT`；混在一起的是另一種情形：出貨的 brcm prompt 樣式會命中探測命令回顯中的 `2>`，RX 剛好停在那裡時
//! 引擎以為命令已經做完，讀不到 sentinel 就回 `TARGET_DECODER_MISSING`（Python `_probe_decoder` 同樣）。
//! 只有這筆命令自己印出的失敗標記才能證明目標確實沒有工具（規則見 `v053_final_bugs2.rs` J2～J4）：
//!
//! | 第一次命中 prompt 時的 RX | 之後 | 預期 |
//! |---|---|---|
//! | 回顯停在 `2>`（含板子在 `2>` 後以 `\n` 折行，之後每次比對都命中） | sentinel 與 prompt 到齊 | 照常傳輸 |
//! | 同上 | 回顯走完、失敗標記與 prompt | 立即回 `TARGET_DECODER_MISSING`／`TARGET_ENCODER_MISSING` |
//! | 同上 | shell 錯誤與 prompt，沒有標記 | 探測的總期限到期回 `TRANSFER_PROBE_FAILED` |
//! | 同上 | 不再有輸出、只有 prompt，或輸出不完整 | 探測的總期限到期回 `TRANSFER_TIMEOUT`；每段回顯不重新起算 |
//! | 等待因別筆命令遲到的標記而返回，讀 RX 之前又來了一部分結果 | 其餘結果與 prompt 到齊 | 照常傳輸 |
//! | 失敗標記與 prompt（含回顯被截短、不回顯的目標） | — | 立即回工具缺少 |
//! | 有沒有回顯都一樣：只有 prompt，沒有任何標記 | — | 不能證明缺少工具；探測的總期限到期回 `TRANSFER_TIMEOUT` |
//! | 回顯之後的 prompt 與 sentinel，讀 RX 之前又來了 log 蓋住 prompt | — | 照舊採用 sentinel |
//!
//! F3「ConsoleHub 不存在或已結束時 `session.console-attach`」。ConsoleHub 是轉送 console 與 UART 的執行緒；沒有它，交出去的
//! PTY 沒有人讀寫（Python 沒有這個執行緒，attach 直接掛在 bridge 上，不會有這種狀態）。沿用 `SESSION_NOT_READY`＋`selector`
//! （retryable：conditional），不新增錯誤碼：
//!
//! | ConsoleHub | 事件 | 預期 |
//! |---|---|---|
//! | 建立失敗（例如 fd 用盡），還是建不起來 | `console-attach` | `SESSION_NOT_READY`；不留 console 與 human lease，PTY 關閉 |
//! | 同上，資源恢復 | 再下 `console-attach` | 不必重新開埠就重建；新 PTY 收得到 RX、打得進 UART、拿到 raw 操作權 |
//! | 執行緒已結束 | `console-attach` | 同上兩列 |
//! | 執行緒因未攔截的 panic 結束 | — | 它持有的 console 當場視為斷線；之後與一般斷線相同，lease 等 peer 寬限期滿才關閉 |
//! | 重建之前綁到另一塊板 | 舊板的 reader 還有 RX | 不送進新板的 ConsoleHub |
//! | TCP console，建立失敗或執行緒已結束 | `console-attach` | `SESSION_NOT_READY`；下次開埠時重建並換新端點 |
//! | 沒有 ConsoleHub 期間 release，之後 attach | TCP client 連入 | 照常登記，不被當成 release 之前的連線 |
//!
//! G4「ConsoleHub 正常，但 TCP listener 沒有綁成（埠用盡、權限不足）」。沒有地址可以連，`ok:true` 加空的端點沒有用：
//!
//! | listener | 事件 | 預期 |
//! |---|---|---|
//! | 綁定失敗（指定的埠與隨機埠都失敗） | `console-attach` | `SESSION_NOT_READY`＋`selector`；session 不受影響，`vtty` 照舊為空 |
//! | 同上，之後重新開埠且綁成 | `console-attach` | 照常回新端點，連得進去 |
//!
//! G5「release 保留 console，接回之後 ConsoleHub 沒有回答輸入屏障」。接回時 session 請 hub 讀掉釋出期間打的字，收到回答（屏障）
//! 之前丟棄所有輸入（issue 329）；hub 沒有回答就結束時，之後連重建的 console 打的字也永遠被丟棄：
//!
//! | ConsoleHub | 預期 |
//! |---|---|
//! | 收到要求之後因 panic 結束 | session 收到屏障；重新 `console-attach` 的 console 打得進 UART |
//! | 收到要求之後正常結束 | 同上 |
//! | 要求送出之前就已結束（開埠途中） | 同上 |
//! | 還沒回答就改綁到另一塊板，換成新的 hub | 不再等舊 hub；新板的 console 打得進 UART |

#![cfg(feature = "test-fakes")]

mod support;

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use support::fake_shell::{FakeShell, FixedIds, MemFiles, RxScript, ShellCaps};
use support::file_transfer_session::{push_req, XferRig, XFER_WAIT};
use support::*;
use sw_core::file_transfer::{pull_file, push_file, templates, PullParams, PushParams};
use sw_core::human_console::hub::HubCmd;
use sw_core::mailbox::{ControlEvent, DetachReason};
use sw_core::session_core::{Effect, SessionRequest};
use sw_core::session_manager::SessionManager;
use sw_core::state_store::{LoadedState, ReleasedRow, StateDelta};
use sw_pal::console_mux::ConsoleMux;
use sw_pal::console_pty::{ConsoleListener, ConsoleTransportFactory, PtyPair};
use sw_pal::fakes::console::{FakeConsoleFactory, FakeConsoleRef, FakeIo};
use sw_pal::fakes::serial::FakeDevice;
use sw_pal::traits::DeviceInfo;
use sw_pal::traits::{OpenError, PalError, PalErrorKind, PalResult};
use sw_pal::ConsoleKind;
use sw_proto::constants::HUMAN_PEER_GRACE_S;
use sw_proto::pyjson::{PyDict, PyValue};
use sw_proto::pypath::PathFlavor;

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
    if kind != Rebind::Same {
        // `Same` 只要一次失敗的開埠，由 `update_devices` 觸發；若它先失敗完才呼叫 `bootstrap_attach`，會再開一次並成功。
        m.mgr.bootstrap_attach();
    }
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

/// G6：補回釋出紀錄沒有等待者，失敗時只有告警看得到；成功時不告警。
#[test]
fn g6_failed_release_row_restore_warns() {
    for failures in [1, 2] {
        let m = ready_rig();
        let sid = m.mgr.resolve(COM).expect("COM0");
        assert!(is_ok(&release(&m.mgr, &sid)));
        let before = released_fields(&m.session(COM));
        m.fs.fail_next_atomic_writes(no_space(), failures);
        let attach = SessionRequest::DeviceAttach { force: true };
        assert!(m.mgr.route(&sid, attach, RPC).is_err(), "前置：落盤失敗");
        m.settle("補回紀錄之後");
        let warned = m.warnings().into_iter().filter(|line| line.contains("釋出紀錄")).collect::<Vec<_>>();
        assert_eq!(warned.len(), failures - 1, "失敗 {failures} 次：{warned:?}");
        for line in &warned {
            assert!(line.contains(&sid) && line.contains("No space left"), "{line}");
        }
        assert!(is_ok(&m.mgr.alias_set(&sid, "renamed").expect("alias")));
        assert_release_persisted(&m, &sid, &before, "之後的存檔");
    }
}

// ───────────────────────────── J1、J5 ─────────────────────────────

/// 啟動時由 `state.json` 還原的釋出紀錄：`by_id` 記的是宣告裝置的另一個路徑。
fn alias_row(reason: PyValue) -> ReleasedRow {
    ReleasedRow {
        by_id: PyValue::from(A_ALIAS),
        released_by: PyValue::from("operator"),
        released_at: PyValue::from("2026-12-01T06:30:00"),
        reason,
    }
}

/// COM0 以 `row` 還原為 RELEASED，板子在線（宣告路徑與別名都在）。
fn restored_release(row: &ReleasedRow) -> (ManagerRig, String) {
    let mut loaded = LoadedState::default();
    loaded.released.insert("t:COM0".into(), row.clone());
    let m = ManagerRig::with(&manager_yaml(&[SHELL]), loaded, None);
    persistent_shell(&m.add_device_at(A, A_REAL));
    m.mgr.update_devices(&board_paths(&m, A, &[A_ALIAS]));
    m.mgr.bootstrap_attach();
    m.settle("啟動");
    let sid = m.mgr.resolve(COM).expect("COM0");
    assert_eq!(m.state_of(COM).as_deref(), Some("RELEASED"), "前置");
    assert_eq!(m.load_state_now().released[&sid], *row, "前置：紀錄原樣載入");
    (m, sid)
}

/// 同一塊板以 `by_id` 為主要路徑、`aliases` 為其他路徑的掃描結果。
fn board_paths(m: &ManagerRig, by_id: &str, aliases: &[&str]) -> Vec<(String, DeviceInfo)> {
    let mut snap = m.snapshot();
    snap[0].0 = by_id.to_string();
    snap[0].1.by_id = by_id.to_string();
    snap[0].1.aliases = aliases.iter().map(ToString::to_string).collect();
    snap
}

/// 拔除後只以紀錄裡的路徑插回：釋出仍有效，任何 session 都不得開埠。
fn assert_replug_stays_closed(m: &ManagerRig, what: &str) {
    let opens = m.serial.open_attempts(A_REAL);
    m.mgr.update_devices(&[]);
    m.settle("拔除");
    let back = board_paths(m, A_ALIAS, &[]);
    // 有離線的宣告 target 時，未知名稱要連續幾次掃描都相同才會動態偵測。
    for _ in 0..3 {
        m.mgr.update_devices(&back);
        m.advance(Duration::from_secs(4));
    }
    m.settle("以原路徑插回");
    assert_eq!(m.serial.open_attempts(A_REAL), opens, "{what}：受保護的板子不得開埠");
}

fn failed_attach(m: &ManagerRig, sid: &str, failures: usize) {
    m.fs.fail_next_atomic_writes(no_space(), failures);
    let attach = SessionRequest::DeviceAttach { force: true };
    assert!(m.mgr.route(sid, attach, RPC).is_err(), "前置：落盤失敗");
    m.settle("補寫之後");
}

#[test]
fn j1_restored_row_keeps_original_by_id_after_rewrite() {
    let row = alias_row(PyValue::from("manual"));
    for release_retry in [false, true] {
        let what = format!("release 重試存檔 {release_retry}");
        let (m, sid) = restored_release(&row);
        failed_attach(&m, &sid, if release_retry { 2 } else { 1 });
        if release_retry {
            assert!(is_ok(&release(&m.mgr, &sid)), "{what}");
        } else {
            assert!(is_ok(&m.mgr.alias_set(&sid, "renamed").expect("alias")));
        }
        assert_eq!(m.load_state_now().released[&sid], row, "{what}");
        assert_replug_stays_closed(&m, &what);
        assert_eq!(m.load_state_now().released[&sid], row, "{what}：拔插之後");
    }
}

/// `device.attach` 開埠途中收到 `device.release`：停止收尾會再存一次釋出紀錄。
#[test]
fn j1_release_during_attach_open_keeps_original_by_id() {
    let row = alias_row(PyValue::from("manual"));
    let (m, sid) = restored_release(&row);
    let writes = m.state_writes();
    m.serial.block_open(A_REAL);
    std::thread::scope(|scope| {
        let attach = SessionRequest::DeviceAttach { force: true };
        let attached = scope.spawn(|| m.mgr.route(&sid, attach, RPC));
        m.serial.wait_open_attempts(A_REAL, 1, RPC);
        let released = scope.spawn(|| release(&m.mgr, &sid));
        wait_until("release 在開埠途中被受理", || {
            m.mgr.custody_for_test(A).is_some_and(|custody| custody.cancel.is_some())
        });
        m.serial.release_open(A_REAL);
        let reply = attached.join().unwrap().expect("attach 應回覆");
        assert_eq!(code(&reply).as_deref(), Some("SESSION_RECOVERING"), "前置：{reply:?}");
        assert!(is_ok(&released.join().unwrap()));
    });
    m.settle("release 之後");
    assert!(m.state_writes() > writes, "前置：收尾有存檔");
    assert_eq!(m.load_state_now().released[&sid], row);
    assert_replug_stays_closed(&m, "開埠途中的 release");
}

#[test]
fn j1_release_after_bind_timeout_keeps_original_by_id() {
    let (m, sid) = restored_release(&alias_row(PyValue::from("manual")));
    let dev = m.serial.device(A_REAL);
    dev.pause_next_close();
    m.fs.fail_next_atomic_write(no_space());
    let attach = SessionRequest::DeviceAttach { force: true };
    assert!(m.mgr.route(&sid, attach, RPC).is_err(), "前置：落盤失敗");
    assert!(dev.wait_paused(RPC), "前置：舊 handle 停在關閉途中");
    let bind = m.mgr.bind(&sid, "/s/by-id/j1-target").expect("bind 應回覆");
    assert_eq!(code(&bind).as_deref(), Some("SESSION_RECOVERING"), "前置：{bind:?}");
    assert_eq!(m.state_of(COM).as_deref(), Some("RECOVERING"), "前置");
    dev.release_pause();
    m.settle("舊 handle 關閉");
    assert!(is_ok(&release(&m.mgr, &sid)));
    m.settle("release 之後");
    assert_eq!(m.state_of(COM).as_deref(), Some("RELEASED"));
    assert_eq!(m.load_state_now().released[&sid].by_id, PyValue::from(A_ALIAS));
    assert_replug_stays_closed(&m, "bind 逾時之後的 release");
}

/// 手動編輯過的 `state.json`：欄位不是字串時公開欄位是文字，補寫的仍是原值。
#[test]
fn j1_rewrite_keeps_non_string_fields() {
    let row = ReleasedRow {
        by_id: PyValue::from(A_ALIAS),
        released_by: PyValue::from(7),
        released_at: PyValue::from(1_796_000_000_i64),
        reason: PyValue::from(3),
    };
    let (m, sid) = restored_release(&row);
    failed_attach(&m, &sid, 1);
    assert!(is_ok(&m.mgr.alias_set(&sid, "renamed").expect("alias")));
    assert_eq!(m.load_state_now().released[&sid], row);
}

/// 對照：`device.attach` 解除釋出之後，再次 release 是新紀錄，記目前綁定的裝置。
#[test]
fn j1_new_release_after_attach_records_current_binding() {
    let (m, sid) = restored_release(&alias_row(PyValue::from("manual")));
    let attach = SessionRequest::DeviceAttach { force: true };
    assert!(is_ok(&m.mgr.route(&sid, attach, RPC).expect("attach")));
    m.wait_state(COM, "READY");
    assert!(is_ok(&release(&m.mgr, &sid)));
    let saved = m.load_state_now().released[&sid].clone();
    assert_eq!(saved.by_id, PyValue::from(A));
    assert_eq!(saved.released_by, PyValue::from("agent:f2"));
    assert_eq!(saved.reason, PyValue::from("handoff"));
}

#[test]
fn j5_release_after_failed_rewrite_really_saves() {
    let m = ready_rig();
    let sid = m.mgr.resolve(COM).expect("COM0");
    assert!(is_ok(&release(&m.mgr, &sid)));
    let before = released_fields(&m.session(COM));
    let row = m.load_state_now().released[&sid].clone();
    failed_attach(&m, &sid, 2);
    assert!(
        m.warnings().iter().any(|line| line.contains("釋出紀錄補寫失敗")),
        "前置：補寫失敗"
    );
    let retry = || {
        let request = SessionRequest::Release {
            source: "agent:j5".to_string(),
            reason: PyValue::Null,
        };
        m.mgr.route(&sid, request, RPC)
    };
    for attempt in 1..=2 {
        m.fs.fail_next_atomic_write(no_space());
        let reply = retry();
        assert!(reply.is_err(), "第 {attempt} 次：沒有存檔就不得回成功 {reply:?}");
        assert_eq!(released_fields(&m.session(COM)), before, "第 {attempt} 次");
    }
    let writes = m.state_writes();
    let reply = retry().expect("存檔成功");
    assert_eq!(reply.get("already_released"), Some(&PyValue::Bool(true)), "{reply:?}");
    assert_eq!(m.state_writes(), writes + 1, "重試真的存檔");
    assert_eq!(m.load_state_now().released[&sid], row);
    assert_eq!(released_fields(&m.session(COM)), before);
}

/// 補寫還沒有結果，或舊 handle 還在關閉時的 release：回報的是自己這次存檔的結果。
#[test]
fn j5_release_reports_its_own_save_result() {
    for (what, rewrite_done, handle_closed) in [
        ("補寫還沒有結果", false, true),
        ("補寫失敗、舊 handle 還在關閉", true, false),
        ("兩者都還沒有結果", false, false),
    ] {
        for saved in [true, false] {
            let what = format!("{what}，存檔成功 {saved}");
            let mut h = CoreHarness::new(SHELL_PROFILE);
            h.to_ready();
            let (first, _) = h.rpc_deferred(SessionRequest::Release {
                source: "agent:first".into(),
                reason: PyValue::Null,
            });
            let (epoch, stop) = h.pending_stop();
            h.receipt(epoch, stop).feed();
            assert!(is_ok(&first.try_recv().expect("release 收尾").unwrap()));
            h.defer_state_commits();
            let (_attach, _) = h.rpc_deferred(SessionRequest::DeviceAttach { force: true });
            let opened = h.opened_bridge(REAL_PATH);
            h.feed(ControlEvent::BridgeOpened { epoch_hint: 0, result: Ok(opened) });
            let unrelease = h.pending_state_commit_ids()[0];
            h.fail_state_commit(unrelease, no_space());
            let rewrite = h.pending_state_commit_ids();
            assert_eq!(rewrite.len(), 1, "{what}：前置");
            let (epoch, stop) = h.pending_stop();
            if rewrite_done {
                h.fail_state_commit(rewrite[0], no_space());
            }
            if handle_closed {
                h.receipt(epoch, stop).handle_closed(true).feed();
            }
            let (released, _) = h.rpc_deferred(SessionRequest::Release {
                source: "agent:j5".into(),
                reason: PyValue::Null,
            });
            assert!(released.try_recv().is_err(), "{what}：還沒有存檔結果，不得先回覆");
            if !handle_closed {
                h.receipt(epoch, stop).handle_closed(true).feed();
                assert!(released.try_recv().is_err(), "{what}：還沒有存檔結果");
            }
            if !rewrite_done {
                h.fail_state_commit(rewrite[0], no_space());
            }
            let own = h.pending_state_commit_ids();
            assert_eq!(own.len(), 1, "{what}：release 自己的存檔");
            if saved {
                h.complete_state_commit(own[0]);
            } else {
                // 停止收尾的存檔沒有等待者，失敗後由 release 自己再存一次。
                while let Some(commit) = h.pending_state_commit_ids().first().copied() {
                    h.fail_state_commit(commit, no_space());
                }
            }
            let reply = released.try_recv().unwrap_or_else(|_| panic!("{what}：應回覆"));
            assert_eq!(reply.is_ok(), saved, "{what}：{reply:?}");
        }
    }
}

/// 對照：補寫成功後照舊直接回 `already_released`；補寫失敗不擋 `device.attach`。
#[test]
fn j5_successful_rewrite_and_later_attach_keep_existing_behavior() {
    let m = ready_rig();
    let sid = m.mgr.resolve(COM).expect("COM0");
    assert!(is_ok(&release(&m.mgr, &sid)));
    failed_attach(&m, &sid, 1);
    let writes = m.state_writes();
    let reply = release(&m.mgr, &sid);
    assert_eq!(reply.get("already_released"), Some(&PyValue::Bool(true)), "{reply:?}");
    assert_eq!(m.state_writes(), writes, "補寫已成功，不再存檔");

    let m = ready_rig();
    let sid = m.mgr.resolve(COM).expect("COM0");
    assert!(is_ok(&release(&m.mgr, &sid)));
    failed_attach(&m, &sid, 2);
    let attach = SessionRequest::DeviceAttach { force: true };
    let reply = m.mgr.route(&sid, attach, RPC).expect("attach 應回覆");
    assert!(is_ok(&reply), "{reply:?}");
    m.wait_state(COM, "READY");
}

// ───────────────────────────── F5 ─────────────────────────────

/// 出貨 `brcm-template` 的 prompt 樣式（`sw_core/assets/profiles/default.yaml`）。
const BRCM_PROMPT: &str = r"(?m)^(?:[ \t]*|.*[^>#\s])[>#][ \t]*$";
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// 傳輸方向：push 探測 decoder、pull 探測 encoder。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Xfer {
    Push,
    Pull,
}

impl Xfer {
    const BOTH: [Xfer; 2] = [Xfer::Push, Xfer::Pull];

    /// 探測命令的回顯，在每個 `2>` 之後切開：`(第一段, 第二段, 其餘)`。
    fn echo(self) -> (String, String, String) {
        let cmd = templates::with_status(&match self {
            Xfer::Push => templates::decoder_probe_command(),
            Xfer::Pull => templates::encoder_probe_command(),
        });
        let mut cuts = cmd.match_indices("2>").map(|(at, hit)| at + hit.len());
        let (first, second) = (cuts.next().expect("2>"), cuts.next().expect("2>"));
        (
            cmd[..first].into(),
            cmd[first..second].into(),
            cmd[second..].into(),
        )
    }

    fn sentinel(self) -> &'static str {
        match self {
            Xfer::Push => templates::DECODER_B64_SENTINEL,
            Xfer::Pull => templates::ENCODER_B64_SENTINEL,
        }
    }

    /// 兩種工具都沒有時印出的標記。
    fn failure_mark(self) -> &'static str {
        match self {
            Xfer::Push => "SW_XFER_DECODER_OPENSSL_43",
            Xfer::Pull => "SW_XFER_ENCODER_OPENSSL_43",
        }
    }

    fn missing(self) -> &'static str {
        match self {
            Xfer::Push => "TARGET_DECODER_MISSING",
            Xfer::Pull => "TARGET_ENCODER_MISSING",
        }
    }

    /// 以 `script` 為探測命令的 RX 跑一次傳輸；其餘命令由替身正常執行。
    fn run(self, prompt: &str, script: RxScript) -> (Result<(), String>, FakeShell) {
        let mut caps = ShellCaps::busybox_base64();
        caps.rx_script = Some(("-probe", script));
        let mut sh = FakeShell::new(caps);
        let data = b"final-bugs".as_slice();
        let reply = match self {
            Xfer::Push => push_file(
                &mut sh,
                &MemFiles::with("/host/a.bin", data),
                &mut FixedIds::new(&["0123456789ab", "bbbbbbbb"]),
                &PushParams {
                    local_path: "/host/a.bin".into(),
                    remote_path: "/tmp/dst.bin".into(),
                    chunk_size: 512,
                    timeout: PROBE_TIMEOUT,
                    prompt_regex: prompt.into(),
                    source: "agent".into(),
                    ack_mode: "auto".into(),
                    echo_slice_size: 64,
                    echo_timeout: Duration::from_secs(5),
                    max_console_line_chars: None,
                },
            ),
            Xfer::Pull => {
                sh.put_file("/etc/blob.bin", data);
                pull_file(
                    &mut sh,
                    &MemFiles::empty(),
                    &mut FixedIds::new(&["eeeeeeee"]),
                    &PullParams {
                        remote_path: "/etc/blob.bin".into(),
                        local_path: None,
                        timeout: PROBE_TIMEOUT,
                        prompt_regex: prompt.into(),
                        source: "agent".into(),
                        max_console_line_chars: None,
                        path_flavor: PathFlavor::Posix,
                    },
                )
            }
        };
        let reply = reply.expect("傳輸不應中止");
        let outcome = if is_ok(&reply) {
            Ok(())
        } else {
            Err(code(&reply).unwrap_or_default())
        };
        (outcome, sh)
    }
}

/// 探測的下場必須是 `expect`；沒有工具可用時不得再送任何命令。
fn assert_probe(way: Xfer, what: &str, script: RxScript, expect: Result<(), &str>) -> FakeShell {
    let (got, sh) = way.run(BRCM_PROMPT, script);
    assert_eq!(got, expect.map_err(str::to_string), "{way:?}：{what}");
    if expect.is_err() {
        assert_eq!(sh.send_attempts(), 1, "{way:?}：{what}：只送出探測命令");
    }
    sh
}

#[test]
fn f5_echo_paused_at_redirect_still_finds_the_tool() {
    for way in Xfer::BOTH {
        let (first, second, rest) = way.echo();
        let sentinel = way.sentinel();
        let (head, tail) = sentinel.split_at(9);
        let result = format!("{rest}\r\n{sentinel}\r\n# ");
        let ok = |what: &str, segments: &[&str]| {
            assert_probe(way, what, RxScript::of(segments), Ok(()));
        };
        ok("停在第一個 `2>`", &[&first, &format!("{second}{result}")]);
        ok("兩個 `2>` 都停住", &[&first, &second, &result]);
        // 以 `\n` 折行後 `2>` 一直留在行尾，之後每次比對都會命中；結果拆成兩段抵達時也不得提早下結論。
        ok(
            "`2>` 後折行，sentinel 只到一半",
            &[
                &format!("{first}\n"),
                &format!("{second}{rest}\r\n{head}"),
                &format!("{tail}\r\n# "),
            ],
        );
        ok(
            "`2>` 後折行，prompt 比 sentinel 晚到",
            &[&format!("{first}\n{second}{rest}\r\n{sentinel}\r\n"), "# "],
        );
    }
}

/// 等待返回之後、讀 RX 之前才抵達的半個標記：不是結論，也不能漏看。讓等待返回的是上一次傳輸的清理遲到的標記。
#[test]
fn f5_result_arriving_right_after_the_hit_is_not_a_verdict() {
    for way in Xfer::BOTH {
        let (first, second, rest) = way.echo();
        let (head, tail) = way.sentinel().split_at(9);
        let late = format!("SW_XFER_CLEANUP_42\r\n# {first}{second}{rest}\r\n");
        let mut script = RxScript::of(&[&late, &format!("{tail}\r\n# ")]);
        script.after_first_hit = Some(head.into());
        assert_probe(way, "命中之後又來了一部分結果", script, Ok(()));
    }
}

#[test]
fn f5_echo_paused_at_redirect_without_result_times_out() {
    let s = Duration::from_secs;
    for way in Xfer::BOTH {
        let (first, second, rest) = way.echo();
        let head = &way.sentinel()[..9];
        let timeout = Err("TRANSFER_TIMEOUT");
        for (what, segments) in [
            ("停在 `2>` 之後沒有輸出", vec![(s(0), first.clone())]),
            (
                "回顯走完但沒有結果",
                vec![(s(0), first.clone()), (s(1), format!("{second}{rest}\r\n"))],
            ),
            (
                "`2>` 後折行，結果只到一半",
                vec![
                    (s(0), format!("{first}\n")),
                    (s(1), format!("{second}{rest}\r\n{head}")),
                ],
            ),
            (
                "每段回顯不重新起算期限",
                vec![
                    (s(0), first.clone()),
                    (s(6), second.clone()),
                    (s(6), format!("{rest}\r\n{}\r\n# ", way.sentinel())),
                ],
            ),
        ] {
            let script = RxScript {
                segments,
                after_first_hit: None,
            };
            let sh = assert_probe(way, what, script, timeout);
            assert_eq!(
                sh.now_ns,
                PROBE_TIMEOUT.as_nanos() as u64,
                "{way:?}：{what}：探測的總期限"
            );
        }
    }
}

/// 對照：探測做完、兩種工具都沒有時立即回覆，不論回顯與 prompt 的樣子；證據是失敗標記。同樣的輸出少了標記，就只剩 prompt，
/// 那可能是前一筆命令遲到的（`v053_final_bugs2.rs` G2），不得回工具缺少。
#[test]
fn f5_prompt_after_the_echo_still_means_tool_missing() {
    for way in Xfer::BOTH {
        let (first, second, rest) = way.echo();
        let echo = format!("{first}{second}{rest}");
        let cut = &echo[..100];
        for (what, segments) in [
            ("完整回顯", vec![format!("{echo}\r\n"), "# ".into()]),
            ("回顯停在 `2>` 再走完", vec![first.clone(), second.clone(), format!("{rest}\r\n"), "# ".into()]),
            ("`2>` 後折行", vec![format!("{first}\n{second}{rest}\r\n"), "> ".into()]),
            ("不回顯，prompt 是 `>`", vec![String::new(), "> ".into()]),
            ("不回顯，prompt 有前綴", vec![String::new(), "root@host:/# ".into()]),
            ("回顯被截短", vec![format!("{cut}\r\n"), "# ".into()]),
            (
                "回顯帶 ANSI 與折行",
                vec![format!("{first}\x1b[K \r{second}\r\n{rest}\r\n\x1b[0m"), "> ".into()],
            ),
        ] {
            let (prompt, output) = segments.split_last().expect("prompt");
            for (what, mark, expect, elapsed) in [
                (what.to_string(), format!("{}\r\n", way.failure_mark()), way.missing(), Duration::ZERO),
                (format!("{what}，沒有標記"), String::new(), "TRANSFER_TIMEOUT", PROBE_TIMEOUT),
            ] {
                let last = format!("{mark}{prompt}");
                let mut all: Vec<&str> = output.iter().map(String::as_str).collect();
                all.push(&last);
                let sh = assert_probe(way, &what, RxScript::of(&all), Err(expect));
                assert_eq!(sh.now_ns, elapsed.as_nanos() as u64, "{way:?}：{what}：花費的時間");
            }
        }
    }
}

#[test]
fn f5_shell_error_after_echo_paused_at_redirect_is_probe_failed() {
    for way in Xfer::BOTH {
        let (first, second, rest) = way.echo();
        let error = "sh: syntax error: unexpected \"then\"";
        assert_probe(
            way,
            "回顯停在 `2>` 之後是 shell 錯誤",
            RxScript::of(&[&first, &format!("{second}{rest}\r\n{error}\r\n# ")]),
            Err("TRANSFER_PROBE_FAILED"),
        );
    }
}

/// 對照：prompt 樣式只看整段結尾時，命中之後才來的 log 會蓋住 prompt；已經讀到的 sentinel 照舊採用。
#[test]
fn f5_log_hiding_the_prompt_after_the_hit_keeps_the_sentinel() {
    for way in Xfer::BOTH {
        let (first, second, rest) = way.echo();
        let result = format!(
            "{first}{second}{rest}\r\n{}\r\nroot@host:/# ",
            way.sentinel()
        );
        let mut script = RxScript::of(&[&result]);
        script.after_first_hit = Some("[   12.345678] usb 1-1: new device\r\n".into());
        let (got, _) = way.run(r".*[$#] $", script);
        assert_eq!(got, Ok(()), "{way:?}");
    }
}

/// 真實的 actor、OpRunner 與 `RxShared`：板子的回顯停在 `2>`，引擎處理完那一段之後才送出其餘輸出。
#[test]
fn f5_push_over_uart_survives_echo_paused_at_redirect() {
    let profile = SHELL_PROFILE.replace(r"(?m)^root@t:.*# ", BRCM_PROMPT);
    assert_ne!(profile, SHELL_PROFILE, "前置：已換成 brcm 的 prompt 樣式");
    let x = XferRig::ready_with_controlled_clock(&profile, ShellCaps::busybox_base64());
    let data = b"final-bugs over uart";
    let local = x.tmp.write("input.bin", data);
    let (first, _, _) = Xfer::Push.echo();
    x.peer.hold_after(first.len());

    let reply = x.transfer_async(push_req(&local, "/tmp/f5.bin"));
    wait_until("回顯停在 `2>`", || x.peer.holding_with_input());
    x.rig.clock.settle("引擎處理完停在 `2>` 的回顯");
    assert!(reply.try_recv().is_err(), "還沒有探測結果，不得先回覆");
    assert_eq!(
        x.peer.tx_len(),
        templates::with_status(&templates::decoder_probe_command()).len() + 1,
        "只送出探測命令"
    );

    x.peer.release_hold();
    let reply = reply
        .recv_timeout(XFER_WAIT)
        .expect("傳輸應回覆")
        .expect("傳輸不應中止");
    assert!(is_ok(&reply), "{reply:?}");
    assert_eq!(x.peer.file("/tmp/f5.bin").as_deref(), Some(&data[..]));
}

// ───────────────────────────── F3 ─────────────────────────────

/// 可以切換成「建不起 ConsoleHub」的 console 工廠，並保留每個 PTY 的使用者端。
struct HubConsole {
    inner: FakeConsoleFactory,
    no_hub: AtomicBool,
    ptys: Mutex<Vec<FakeConsoleRef>>,
}

impl HubConsole {
    fn new(kind: ConsoleKind, no_hub: bool) -> Arc<HubConsole> {
        Arc::new(HubConsole {
            inner: FakeConsoleFactory::new(kind),
            no_hub: AtomicBool::new(no_hub),
            ptys: Mutex::new(Vec::new()),
        })
    }

    fn allow_hub(&self, allow: bool) {
        self.no_hub.store(!allow, Ordering::SeqCst);
    }

    fn last_pty(&self) -> FakeConsoleRef {
        self.ptys
            .lock()
            .unwrap()
            .last()
            .expect("已建立 PTY")
            .clone()
    }
}

impl ConsoleTransportFactory for HubConsole {
    fn kind(&self) -> ConsoleKind {
        self.inner.kind()
    }
    fn create_pty(&self) -> PalResult<PtyPair> {
        let io = FakeIo::unbounded();
        self.ptys.lock().unwrap().push(io.reference());
        Ok(self.inner.pty_pair_from(io))
    }
    fn bind_tcp_console(&self) -> PalResult<Box<dyn ConsoleListener>> {
        self.inner.check_tcp_bind_failure()?;
        self.inner.bind_tcp_console()
    }
    fn held_slave_paths(&self) -> Option<HashSet<String>> {
        self.inner.held_slave_paths()
    }
    fn new_mux(&self) -> PalResult<Box<dyn ConsoleMux>> {
        if self.no_hub.load(Ordering::SeqCst) {
            return Err(PalError::io(24, "[Errno 24] Too many open files"));
        }
        self.inner.new_mux()
    }
    fn slave_path_exists(&self, path: &str) -> bool {
        self.inner.slave_path_exists(path)
    }
}

/// COM0 READY；`console` 決定 ConsoleHub 能不能建立。
fn hub_rig(console: &Arc<HubConsole>) -> ManagerRig {
    let m = ManagerRig::with_console(
        &manager_yaml(&[SHELL]),
        LoadedState::default(),
        Some((A, A_REAL)),
        console.clone(),
    );
    persistent_shell(&m.dev);
    let m = m.ready();
    m.settle("READY 之後");
    m
}

fn attach(m: &ManagerRig) -> PyDict {
    m.mgr
        .console_attach(COM, None, RPC)
        .expect("console_attach 應回覆")
}

/// 讓目前的 ConsoleHub 執行緒結束；`panic` 為未攔截的 panic，否則為正常結束。
fn end_hub(m: &ManagerRig, panic: bool) {
    let hub = m
        .mgr
        .console_hub_for_test(COM)
        .expect("前置：有 ConsoleHub");
    if panic {
        let cmd = HubCmd::TestRun(Box::new(|| panic!("測試注入：ConsoleHub 未攔截的 panic")));
        assert!(hub.cmd.try_send(cmd).is_ok());
        hub.waker.wake();
    } else {
        hub.shutdown();
    }
    assert_eq!(
        hub.closed.recv_timeout(RPC),
        Err(crossbeam_channel::RecvTimeoutError::Disconnected),
        "前置：ConsoleHub 執行緒結束"
    );
}

/// 拒絕的回應：沿用 `SESSION_NOT_READY`，不留下 console 與 human lease，也不留下沒人讀寫的 PTY。
fn assert_attach_refused(m: &ManagerRig, console: &HubConsole, consoles_before: i64, what: &str) {
    let reply = attach(m);
    assert_eq!(
        code(&reply).as_deref(),
        Some("SESSION_NOT_READY"),
        "{what}：{reply:?}"
    );
    assert_eq!(
        s_of(&reply, "selector").as_deref(),
        Some(COM),
        "{what}：{reply:?}"
    );
    assert_eq!(reply.get("vtty"), None, "{what}：{reply:?}");
    m.settle("拒絕之後的清理");
    assert!(console.last_pty().closed(), "{what}：PTY 應關閉");
    let row = row(m);
    assert_eq!(
        row.get("console_count"),
        Some(&PyValue::from(consoles_before)),
        "{what}：{row:?}"
    );
    assert_eq!(
        row.get("interactive_session_id"),
        Some(&PyValue::Null),
        "{what}：{row:?}"
    );
}

/// COM0 目前公開的 session 欄位。
fn row(m: &ManagerRig) -> PyDict {
    let sid = m.mgr.resolve(COM).expect("COM0");
    let mut sessions = m.mgr.list_sessions().into_iter();
    sessions
        .find(|s| s_of(s, "session_id") == Some(sid.clone()))
        .expect("COM0")
}

/// 成功的回應必須真的能用：拿到 raw 操作權，RX 送到新 PTY、輸入送到 UART，而且沒有重新開埠。
fn assert_attach_usable(m: &ManagerRig, console: &HubConsole, what: &str) {
    let opens = m.serial.open_attempts(A_REAL);
    let reply = attach(m);
    assert!(is_ok(&reply), "{what}：{reply:?}");
    assert!(
        matches!(reply.get("interactive_session_id"), Some(PyValue::Str(_))),
        "{what}：應拿到 raw 操作權：{reply:?}"
    );
    let user = console.last_pty();
    m.settle("console 交給 ConsoleHub");
    assert!(!user.closed(), "{what}：PTY 應保持開啟");
    let line = format!("rx-{what}\r\n");
    m.dev.push_rx(line.as_bytes());
    wait_until("RX 送到新的 PTY", || {
        String::from_utf8_lossy(&user.written()).contains(&line)
    });
    let sent = m.dev.tx_len();
    user.push_input(b"typed-by-human\r");
    wait_until("輸入送到 UART", || {
        m.dev
            .tx_since(sent)
            .windows(14)
            .any(|w| w == b"typed-by-human")
    });
    assert_eq!(
        m.serial.open_attempts(A_REAL),
        opens,
        "{what}：不必重新開埠"
    );
}

#[test]
fn f3_attach_without_hub_is_refused_then_rebuilds() {
    let console = HubConsole::new(ConsoleKind::Pty, true);
    let m = hub_rig(&console);
    assert!(
        m.mgr.console_hub_for_test(COM).is_none(),
        "前置：沒有 ConsoleHub"
    );
    // 只有明示的 attach 會建立 PTY（沒有 hub 時不建哨兵）。
    assert_attach_refused(&m, &console, 0, "建不起來");
    assert_attach_refused(&m, &console, 0, "再試仍建不起來");
    console.allow_hub(true);
    assert_attach_usable(&m, &console, "資源恢復");
}

#[test]
fn f3_attach_after_hub_ended_is_refused_or_rebuilt() {
    let console = HubConsole::new(ConsoleKind::Pty, false);
    let m = hub_rig(&console);
    end_hub(&m, false);
    console.allow_hub(false);
    // 正常結束不通知 session：哨兵的登記（1 個）照舊留著。
    assert_attach_refused(&m, &console, 1, "已結束又建不起來");
    console.allow_hub(true);
    assert_attach_usable(&m, &console, "已結束後重建");
    // 重建的 hub 再結束一次：reader 仍拿著最早的入口，也要接得上。
    assert_eq!(detach_all_users(&m), 1);
    end_hub(&m, false);
    assert_attach_usable(&m, &console, "第二次重建");
}

/// 卸下所有非哨兵的 console；回傳卸下的數量。
fn detach_all_users(m: &ManagerRig) -> usize {
    let list = m
        .mgr
        .console_request(COM, SessionRequest::ConsoleList, RPC)
        .expect("console_list");
    let Some(PyValue::List(rows)) = list.get("consoles") else {
        panic!("缺 consoles：{list:?}");
    };
    let users: Vec<String> = rows
        .iter()
        .filter_map(|row| match row {
            PyValue::Dict(row) if s_of(row, "label").as_deref() != Some("primary") => {
                s_of(row, "client_id")
            }
            _ => None,
        })
        .collect();
    for client_id in &users {
        let req = SessionRequest::ConsoleDetach {
            client_id: client_id.clone(),
        };
        assert!(is_ok(
            &m.mgr
                .console_request(COM, req, RPC)
                .expect("console_detach")
        ));
    }
    users.len()
}

#[test]
fn f3_hub_panic_releases_its_consoles_and_attach_rebuilds() {
    let console = HubConsole::new(ConsoleKind::Pty, false);
    let m = hub_rig(&console);
    assert_attach_usable(&m, &console, "panic 之前");
    let old = console.last_pty();
    assert!(
        s_of(&row(&m), "interactive_session_id").is_some(),
        "前置：持有 human lease"
    );
    end_hub(&m, true);
    wait_until("持有的 console 視為斷線", || {
        row(&m).get("console_count") == Some(&PyValue::from(0_i64))
    });
    assert!(old.closed(), "舊 PTY 已關閉");

    // 與一般斷線相同：lease 檢查發現 peer 不在才起算寬限，期滿後的下一次檢查關閉（`_refresh_interactive_locked`）。
    let check_lease = || {
        // 只借用 console-detach 開頭的 lease 檢查：不建立 console，也不會重建 ConsoleHub。
        let req = SessionRequest::ConsoleDetach {
            client_id: "none".into(),
        };
        let reply = m
            .mgr
            .console_request(COM, req, RPC)
            .expect("console_detach");
        assert_eq!(code(&reply).as_deref(), Some("CONSOLE_NOT_FOUND"));
    };
    check_lease();
    m.advance(Duration::from_secs_f64(HUMAN_PEER_GRACE_S + 1.0));
    check_lease();
    assert_eq!(
        row(&m).get("interactive_session_id"),
        Some(&PyValue::Null),
        "寬限期滿後不得留下已關閉的 console 的 lease"
    );
    assert_attach_usable(&m, &console, "panic 之後");
}

/// 沒有 ConsoleHub 就沒有 listener：不得回成功加上空的端點。
#[test]
fn f3_tcp_attach_without_hub_is_refused() {
    let console = HubConsole::new(ConsoleKind::TcpTelnet, true);
    let m = hub_rig(&console);
    let reply = attach(&m);
    assert_eq!(
        code(&reply).as_deref(),
        Some("SESSION_NOT_READY"),
        "{reply:?}"
    );
    assert_eq!(s_of(&reply, "selector").as_deref(), Some(COM), "{reply:?}");
}

#[test]
fn f3_tcp_attach_with_ended_hub_is_refused_until_reopened() {
    let console = HubConsole::new(ConsoleKind::TcpTelnet, false);
    let m = hub_rig(&console);
    let before = attach(&m);
    let endpoint = s_of(&before, "endpoint").expect("前置：有端點");
    end_hub(&m, false);
    let reply = attach(&m);
    assert_eq!(
        code(&reply).as_deref(),
        Some("SESSION_NOT_READY"),
        "{reply:?}"
    );
    assert_eq!(s_of(&reply, "selector").as_deref(), Some(COM), "{reply:?}");

    let sid = m.mgr.resolve(COM).expect("COM0");
    let clear = m
        .mgr
        .route(&sid, SessionRequest::Clear, RPC)
        .expect("clear");
    assert!(is_ok(&clear), "{clear:?}");
    m.wait_state(COM, "READY");
    m.settle("重新開埠");
    let after = attach(&m);
    assert!(is_ok(&after), "{after:?}");
    assert_ne!(
        s_of(&after, "endpoint"),
        Some(endpoint),
        "端點隨新的 ConsoleHub 更換"
    );
    assert_tcp_client_registers(&m, &console);
}

/// 沒有 hub 期間的 release 同樣讓 console 世代前進；之後重建的 hub 必須跟上，否則新連線會被當成 release 之前的連線。
#[test]
fn f3_hub_rebuilt_after_release_accepts_tcp_clients() {
    let console = HubConsole::new(ConsoleKind::TcpTelnet, true);
    let m = hub_rig(&console);
    let sid = m.mgr.resolve(COM).expect("COM0");
    let release = SessionRequest::Release {
        source: "tester".into(),
        reason: PyValue::Null,
    };
    let release = m.mgr.route(&sid, release, RPC).expect("release");
    assert!(is_ok(&release), "{release:?}");
    m.wait_state(COM, "RELEASED");
    console.allow_hub(true);
    let attached = m
        .mgr
        .route(&sid, SessionRequest::DeviceAttach { force: false }, RPC)
        .expect("device_attach");
    assert!(is_ok(&attached), "{attached:?}");
    m.wait_state(COM, "READY");
    m.settle("重新開埠");
    assert_tcp_client_registers(&m, &console);
}

fn assert_tcp_client_registers(m: &ManagerRig, console: &HubConsole) {
    let user = console.inner.connect();
    wait_until("TCP client 登記", || {
        row(m).get("console_count") == Some(&PyValue::from(1_i64))
    });
    m.dev.push_rx(b"tcp-rx\r\n");
    wait_until("RX 送到 TCP client", || {
        user.written().windows(6).any(|w| w == b"tcp-rx")
    });
}

// ───────────────────────────── G4 ─────────────────────────────

/// ConsoleHub 正常但 listener 綁不成：沒有地址可以連，不得回成功加上空的端點；下次開埠重新綁定。
#[test]
fn g4_tcp_attach_without_listener_is_refused_until_reopened() {
    let console = HubConsole::new(ConsoleKind::TcpTelnet, false);
    console.inner.fail_next_tcp_binds(1);
    let m = hub_rig(&console);
    assert!(m.mgr.console_hub_for_test(COM).is_some(), "前置：有 ConsoleHub");
    for _ in 0..2 {
        let reply = attach(&m);
        assert_eq!(code(&reply).as_deref(), Some("SESSION_NOT_READY"), "{reply:?}");
        assert_eq!(s_of(&reply, "selector").as_deref(), Some(COM), "{reply:?}");
        assert_eq!(m.state_of(COM).as_deref(), Some("READY"), "session 不受影響");
        assert_eq!(row(&m).get("vtty"), Some(&PyValue::Null));
    }

    let sid = m.mgr.resolve(COM).expect("COM0");
    let clear = m.mgr.route(&sid, SessionRequest::Clear, RPC).expect("clear");
    assert!(is_ok(&clear), "{clear:?}");
    m.wait_state(COM, "READY");
    m.settle("重新開埠");
    let reply = attach(&m);
    assert!(is_ok(&reply), "{reply:?}");
    assert!(s_of(&reply, "endpoint").is_some(), "{reply:?}");
    assert_tcp_client_registers(&m, &console);
}

// ───────────────────────────── G5 ─────────────────────────────

/// 讓 ConsoleHub 停在一個命令裡，放行後執行 `then`；回傳放行用的送端。
fn block_hub(m: &ManagerRig, then: impl FnOnce() + Send + 'static) -> crossbeam_channel::Sender<()> {
    let hub = m.mgr.console_hub_for_test(COM).expect("前置：有 ConsoleHub");
    let (entered, wait_entered) = crossbeam_channel::bounded(1);
    let (release, released) = crossbeam_channel::bounded(1);
    let run = move || {
        entered.send(()).expect("測試在等");
        sw_pal::fakes::settle::stall_recv("G5 停住 ConsoleHub", &released).expect("放行");
        then();
    };
    assert!(hub.cmd.try_send(HubCmd::TestRun(Box::new(run))).is_ok());
    hub.waker.wake();
    wait_entered.recv_timeout(RPC).expect("ConsoleHub 已停住");
    release
}

/// COM0 有一個開著的 console 並已釋出：console 保留到接回。一併回傳它的 client id。
fn released_with_console(console: &Arc<HubConsole>) -> (ManagerRig, String) {
    let m = hub_rig(console);
    let reply = attach(&m);
    assert!(is_ok(&reply), "{reply:?}");
    let client_id = s_of(&reply, "client_id").expect("client_id");
    m.settle("console 交給 ConsoleHub");
    let sid = m.mgr.resolve(COM).expect("COM0");
    assert!(is_ok(&release(&m.mgr, &sid)));
    m.wait_state(COM, "RELEASED");
    m.settle("釋出之後");
    assert!(!console.last_pty().closed(), "前置：console 保留");
    (m, client_id)
}

fn device_attach(m: &ManagerRig) {
    let sid = m.mgr.resolve(COM).expect("COM0");
    let reply = m.mgr.route(&sid, SessionRequest::DeviceAttach { force: false }, RPC);
    assert!(is_ok(&reply.expect("device_attach")));
}

/// 讓釋出前的 console 放掉操作權，新的 console 才拿得到。已斷線者要等寬限期滿；檢查在 console-detach 開頭進行。
fn retire_old_console(m: &ManagerRig, client_id: &str) {
    let detach = || {
        let client_id = client_id.to_string();
        let req = SessionRequest::ConsoleDetach { client_id };
        m.mgr.console_request(COM, req, RPC).expect("console_detach");
    };
    detach();
    m.advance(Duration::from_secs_f64(HUMAN_PEER_GRACE_S + 1.0));
    detach();
    assert_eq!(
        row(m).get("interactive_session_id"),
        Some(&PyValue::Null),
        "前置：操作權已放掉"
    );
}

fn wait_hub_closed(closed: &crossbeam_channel::Receiver<()>) {
    assert_eq!(
        closed.recv_timeout(RPC),
        Err(crossbeam_channel::RecvTimeoutError::Disconnected),
        "前置：ConsoleHub 執行緒結束"
    );
}

#[test]
fn g5_hub_ending_after_the_barrier_request_does_not_block_input() {
    for panic in [true, false] {
        let console = HubConsole::new(ConsoleKind::Pty, false);
        let (m, old) = released_with_console(&console);
        let hub = m.mgr.console_hub_for_test(COM).expect("前置：有 ConsoleHub");
        let release = block_hub(&m, move || assert!(!panic, "測試注入：ConsoleHub 未攔截的 panic"));
        device_attach(&m);
        m.wait_state(COM, "READY");
        m.settle("接回之後，屏障還沒有回答");
        if !panic {
            hub.shutdown();
        }
        release.send(()).expect("ConsoleHub 在等");
        wait_hub_closed(&hub.closed);
        m.settle("ConsoleHub 結束");
        retire_old_console(&m, &old);
        assert_attach_usable(&m, &console, "ConsoleHub 沒有回答就結束");
    }
}

#[test]
fn g5_hub_ended_before_the_barrier_request_does_not_block_input() {
    let console = HubConsole::new(ConsoleKind::Pty, false);
    let (m, old) = released_with_console(&console);
    let opens = m.serial.open_attempts(A_REAL);
    m.serial.block_open(A_REAL);
    let sid = m.mgr.resolve(COM).expect("COM0");
    std::thread::scope(|scope| {
        let attach = SessionRequest::DeviceAttach { force: false };
        let reply = scope.spawn(|| m.mgr.route(&sid, attach, RPC));
        m.serial.wait_open_attempts(A_REAL, opens + 1, RPC);
        end_hub(&m, false);
        m.serial.release_open(A_REAL);
        assert!(is_ok(&reply.join().unwrap().expect("device_attach")));
    });
    m.wait_state(COM, "READY");
    m.settle("接回之後");
    retire_old_console(&m, &old);
    assert_attach_usable(&m, &console, "ConsoleHub 在開埠途中結束");
}

#[test]
fn g5_rebind_before_the_barrier_answer_does_not_block_input() {
    let console = HubConsole::new(ConsoleKind::Pty, false);
    let (m, _) = released_with_console(&console);
    let hub = m.mgr.console_hub_for_test(COM).expect("前置：有 ConsoleHub");
    let release = block_hub(&m, || ());
    device_attach(&m);
    m.wait_state(COM, "READY");
    m.settle("接回之後，屏障還沒有回答");

    // 另一塊板在線但沒有 session（動態 session 已移走），COM0 改綁過去。
    let other = m.add_device_at(B, B_REAL);
    persistent_shell(&other);
    m.mgr.update_devices(&m.snapshot());
    m.wait_state("COM1", "READY");
    assert!(is_ok(&m.mgr.bind("COM1", "/s/by-id/usb-gone").expect("COM1 改綁")));
    wait_until("B 的舊 handle 關閉", || !other.is_open());
    assert!(is_ok(&m.mgr.bind(COM, B).expect("COM0 改綁")));
    release.send(()).expect("舊 ConsoleHub 在等");
    wait_hub_closed(&hub.closed);
    m.wait_state(COM, "READY");
    m.settle("改綁之後");
    let reply = attach(&m);
    assert!(is_ok(&reply), "{reply:?}");
    m.settle("console 交給新的 ConsoleHub");
    let sent = other.tx_len();
    console.last_pty().push_input(b"typed-by-human\r");
    wait_until("輸入送到新板的 UART", || {
        other.tx_since(sent).windows(14).any(|w| w == b"typed-by-human")
    });
}
