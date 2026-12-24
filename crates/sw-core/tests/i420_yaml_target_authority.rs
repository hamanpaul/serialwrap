//! issue 412、420：YAML `targets` 的裝置宣告是 COM 的權威（rulings v053「issue 412、420」表 Y1～Y11）。
//!
//! 測試台的 by-id／by-path 目錄為 `/s/by-id`、`/s/by-path`，所以 `/s/by-id/usb-*` 是真實裝置宣告；
//! `placeholder` 是佔位值。每列的情況與規則見各測試的說明。Y12（同一塊板的其他路徑）在模組 `y12`：改用暫存目錄下的真
//! symlink 與正式 POSIX 掃描器 `posix_scan`，manager 的 by-id／by-path 目錄指向該暫存目錄（POSIX-only，OD-95）。
#![cfg(feature = "test-fakes")]
mod common;
mod support;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use common::repo_path;
use support::*;
use sw_core::session_core::SessionRequest;
use sw_core::state_store::{LoadedState, ReleasedRow};
use sw_pal::device_source::windows_model::{RegistryView, SERIALCOMM_KEY};
use sw_pal::device_source::WindowsDeviceSource;
use sw_pal::fakes::clock::FakeClock;
use sw_pal::traits::{DeviceInfo, DeviceSource, PalResult};
use sw_proto::pyjson::{loads, PyDict, PyInt, PyValue};

const A: &str = "/s/by-id/usb-A";
const B: &str = "/s/by-id/usb-B";
const C: &str = "/s/by-id/usb-C";
const D: &str = "/s/by-id/usb-D";
const N: &str = "/s/by-id/usb-N";
const N2: &str = "/s/by-id/usb-N2";
const X: &str = "/s/by-id/usb-X";
const Y: &str = "/s/by-id/usb-Y";
const RPC: Duration = Duration::from_secs(5);

/// YAML target `t:COM0` 宣告 usb-A（真實裝置宣告）。
fn yaml_a() -> String {
    manager_yaml(&["{com: COM0, profile: t, act_no: 1, alias: lab, device_by_id: /s/by-id/usb-A}"])
}

/// YAML target `t:COM0` 寫佔位值。
fn yaml_placeholder() -> String {
    manager_yaml(&["{com: COM0, profile: t, act_no: 1, alias: lab, device_by_id: placeholder}"])
}

/// 登錄一個停在 shell prompt 的裝置（偵測會選中模板 `t`、登入後 READY）。另掛常駐 prompt 應答，動態偵測、
/// 重新插入與重啟後的登入都能到 READY。
fn plug_shell(m: &ManagerRig, by_id: &str, real: &str) {
    let dev = m.add_device_at(by_id, real);
    install_shell_replies(&dev);
    keep_prompt(&dev);
}

/// 讓裝置每收到一個空行都回 shell prompt（`install_shell_replies` 的 prompt 應答是一次性的；重新插入或動態偵測
/// 用掉之後，登入要靠這個常駐應答才能到 READY）。
fn keep_prompt(dev: &sw_pal::fakes::serial::FakeDevice) {
    dev.on_tx_match("^$", Box::new(|_: &[u8]| b"\r\nroot@t:/# ".to_vec()));
}

/// 只保留 `keep` 中的 by_id，送出 `update_devices`（拔除其他裝置）。
fn only(m: &ManagerRig, keep: &[&str]) {
    let snap: Vec<(String, DeviceInfo)> = m
        .snapshot()
        .into_iter()
        .filter(|(k, _)| keep.contains(&k.as_str()))
        .collect();
    m.mgr.update_devices(&snap);
}

/// 等到 `by_id` 出現在某個 session 上，回傳其 COM。
fn wait_com(m: &ManagerRig, by_id: &str) -> String {
    wait_until(&format!("{by_id} 取得 COM"), || m.com_by_id().contains_key(by_id));
    m.com_by_id()[by_id].clone()
}

/// 選定 COM 的 session（COM 名稱重複時取第一個）。
fn session_at(m: &ManagerRig, com: &str) -> PyDict {
    m.mgr
        .list_sessions()
        .into_iter()
        .find(|s| s_of(s, "com").as_deref() == Some(com))
        .unwrap_or_else(|| panic!("找不到 {com}：{:?}", sessions_view(m)))
}

/// session 列表的穩定投影（session_id／com／device_by_id／profile／profile_source／alias／state），已排序。
fn sessions_view(m: &ManagerRig) -> Vec<String> {
    let mut v: Vec<String> = m
        .mgr
        .list_sessions()
        .iter()
        .map(|s| {
            [
                "session_id",
                "com",
                "device_by_id",
                "profile",
                "profile_source",
                "alias",
                "state",
            ]
            .iter()
            .map(|k| s_of(s, k).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("|")
        })
        .collect();
    v.sort();
    v
}

/// 停止目前 manager 後以同一 state.json 重啟並 attach 快照中的裝置。
fn restart(m: &ManagerRig) -> ManagerRig {
    m.mgr.begin_shutdown();
    let _ = m.mgr.shutdown(Duration::from_secs(2));
    let r = m.restart();
    r.mgr.prepare_dynamic_rank(&r.device_keys());
    r.mgr.update_devices(&r.snapshot());
    r.mgr.bootstrap_attach();
    r
}

/// WAL 中 `released_row_migrated` META 的 meta 欄位。
fn migration_metas(m: &ManagerRig) -> Vec<PyDict> {
    m.wal_rows()
        .into_iter()
        .filter(|row| s_of(row, "dir").as_deref() == Some("META"))
        .filter_map(|row| match row.get("meta") {
            Some(PyValue::Dict(meta))
                if s_of(meta, "event").as_deref() == Some("released_row_migrated") =>
            {
                Some(meta.clone())
            }
            _ => None,
        })
        .collect()
}

fn released_row(by_id: &str, reason: &str) -> ReleasedRow {
    ReleasedRow {
        by_id: PyValue::Str(by_id.into()),
        released_by: PyValue::Str("agent:x".into()),
        released_at: PyValue::Str("2026-12-01T00:00:00".into()),
        reason: PyValue::Str(reason.into()),
    }
}

fn automatic_alias_row(sid: &str) -> PyDict {
    let mut row = PyDict::new();
    row.insert("session_id", PyValue::Str(sid.into()));
    row.insert("updated_at", PyValue::Str("2026-12-01T00:00:00".into()));
    row.insert("source", PyValue::Str("automatic".into()));
    row
}

fn custom_alias_row(sid: &str) -> PyDict {
    let mut row = PyDict::new();
    row.insert("session_id", PyValue::Str(sid.into()));
    row.insert("updated_at", PyValue::Str("2026-12-01T00:00:00".into()));
    row.insert("source", PyValue::Str("session".into()));
    row
}

// ───────────────────────────── Y1／Y2：不變的既有規則 ─────────────────────────────

/// Y1：插入的裝置已有 session → 回原 session（不變）。
///
/// 測試台的 shell prompt 應答是一次性的，重新插入前改掛常駐應答，使重新登入能到 READY。
#[test]
fn i420_y1_known_device_returns_to_its_session() {
    let m = ManagerRig::single_target(&yaml_a()).ready();
    let opens = m.serial.open_attempts("/dev/ttyOLD");
    only(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    keep_prompt(&m.device("/dev/ttyOLD"));
    m.mgr.update_devices(&m.snapshot());
    m.wait_state("COM0", "READY");
    assert!(m.serial.open_attempts("/dev/ttyOLD") > opens, "回原 session 要重新開埠");
    assert_eq!(s_of(&m.session("COM0"), "session_id").as_deref(), Some("t:COM0"));
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(A));
    assert_eq!(m.com_by_id().get(A).map(String::as_str), Some("COM0"));
    assert_eq!(m.mgr.counts().0, 1, "不得另建 session：{:?}", sessions_view(&m));
}

/// Y2：未知裝置，只有離線的動態 session → 繼承編號最小者（不變，issue 100）。
///
/// 動態 session 的 act_no 依建立順序配發；兩塊板依序插入，使 COM0 的 act_no 為 1、COM1 為 2（同時插入時建立順序
/// 不固定）。
#[test]
fn i420_y2_unknown_board_inherits_smallest_dynamic_slot() {
    let m = ManagerRig::templates_only();
    m.devices(&[A, B]);
    m.mgr.prepare_dynamic_rank(&m.device_keys());
    only(&m, &[A]);
    assert_eq!(wait_com(&m, A), "COM0");
    only(&m, &[A, B]);
    assert_eq!(wait_com(&m, B), "COM1");
    assert_eq!(m.session("COM0").get("act_no"), Some(&PyValue::Int(PyInt::Small(1))));
    assert_eq!(m.session("COM1").get("act_no"), Some(&PyValue::Int(PyInt::Small(2))));
    only(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    m.wait_state("COM1", "DETACHED");
    m.devices(&[N]);
    only(&m, &[N]);
    assert_eq!(wait_com(&m, N), "COM0", "動態空槽取 act_no 最小者");
}

// ───────────────────────────── Y3：只有離線的 YAML target ─────────────────────────────

/// Y3（熱插）：YAML 明列的 usb-A 拔掉後插入 usb-B，usb-B 不得占用 COM0，改走動態偵測取下一個空 COM；
/// usb-A 插回後仍是 YAML 指定的 COM0。
#[test]
fn i420_y3_hotplug_other_board_gets_next_free_com_and_original_returns() {
    let m = ManagerRig::single_target(&yaml_a()).ready();
    only(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    plug_shell(&m, B, "/dev/ttyB");
    only(&m, &[B]);
    let com_b = wait_com(&m, B);
    assert_eq!(com_b, "COM1", "usb-B 不得占用 YAML 宣告給 usb-A 的 COM0：{:?}", sessions_view(&m));
    assert_ne!(
        s_of(&session_at(&m, "COM1"), "profile_source").as_deref(),
        Some("yaml-target")
    );
    assert_eq!(s_of(&session_at(&m, "COM0"), "device_by_id").as_deref(), Some(A));
    assert!(
        !m.load_state_now().bindings.contains_key("t:COM0"),
        "不得寫入占用的 binding override：{}",
        m.state_text()
    );
    // 原板插回：仍是 COM0（測試台主裝置的 prompt 應答是一次性的，插回前改掛常駐應答）。
    keep_prompt(&m.device("/dev/ttyOLD"));
    m.mgr.update_devices(&m.snapshot());
    wait_until("usb-A 回到 COM0 READY", || {
        m.com_by_id().get(A).map(String::as_str) == Some("COM0")
            && m.state_of("COM0").as_deref() == Some("READY")
    });
    assert_eq!(m.com_by_id()[B], "COM1");
}

/// Y3（啟動時就已插著）：daemon 啟動時只有 usb-B；之後 usb-A 插入仍是 COM0；連續重啟兩次，state.json 與
/// session 列表相同。
#[test]
fn i420_y3_startup_with_only_other_board_then_restart_twice_is_stable() {
    let m = ManagerRig::with(&yaml_a(), LoadedState::default(), None);
    plug_shell(&m, B, "/dev/ttyB");
    m.mgr.prepare_dynamic_rank(&m.device_keys());
    m.mgr.update_devices(&m.snapshot());
    m.mgr.bootstrap_attach();
    assert_eq!(wait_com(&m, B), "COM1", "啟動時的 usb-B 不得占用 COM0：{:?}", sessions_view(&m));
    plug_shell(&m, A, "/dev/ttyA");
    m.mgr.update_devices(&m.snapshot());
    wait_until("usb-A 取得 COM0 READY", || {
        m.com_by_id().get(A).map(String::as_str) == Some("COM0")
            && m.state_of("COM0").as_deref() == Some("READY")
    });
    m.wait_state("COM1", "READY");

    let r1 = restart(&m);
    r1.wait_state("COM0", "READY");
    r1.wait_state("COM1", "READY");
    assert_eq!(r1.com_by_id()[A], "COM0");
    assert_eq!(r1.com_by_id()[B], "COM1");
    let (state1, view1) = (r1.state_text(), sessions_view(&r1));

    let r2 = restart(&r1);
    r2.wait_state("COM0", "READY");
    r2.wait_state("COM1", "READY");
    assert_eq!(r2.state_text(), state1, "第二次重啟的 state.json 必須與第一次相同");
    assert_eq!(sessions_view(&r2), view1, "第二次重啟的 session 列表必須與第一次相同");
}

/// Y3（by-path 宣告）：YAML 以 `/s/by-path/...` 宣告時同樣不得被占用。
#[test]
fn i420_y3_by_path_declaration_is_not_taken() {
    let yaml = manager_yaml(&[
        "{com: COM0, profile: t, act_no: 1, alias: lab, device_by_id: /s/by-path/pci-0:1.2}",
    ]);
    let m = ManagerRig::with(&yaml, LoadedState::default(), None);
    plug_shell(&m, B, "/dev/ttyB");
    m.mgr.update_devices(&m.snapshot());
    assert_eq!(wait_com(&m, B), "COM1", "{:?}", sessions_view(&m));
    assert_eq!(
        s_of(&session_at(&m, "COM0"), "device_by_id").as_deref(),
        Some("/s/by-path/pci-0:1.2")
    );
}

// ───────────────────────────── Y4：兩種離線 session 都有 ─────────────────────────────

/// Y4：未知裝置、同時有離線的 YAML target（act_no 1）與離線的動態 session（act_no 2）→ 只從動態 session 選。
#[test]
fn i420_y4_unknown_board_picks_dynamic_slot_not_yaml_target() {
    let m = ManagerRig::single_target(&yaml_a()).ready();
    plug_shell(&m, D, "/dev/ttyD");
    m.mgr.update_devices(&m.snapshot());
    assert_eq!(wait_com(&m, D), "COM1");
    m.wait_state("COM1", "READY");
    only(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    m.wait_state("COM1", "DETACHED");
    plug_shell(&m, N, "/dev/ttyN");
    only(&m, &[N]);
    assert_eq!(wait_com(&m, N), "COM1", "只能繼承動態 session 的空槽：{:?}", sessions_view(&m));
    assert_eq!(s_of(&session_at(&m, "COM0"), "device_by_id").as_deref(), Some(A));
}

// ───────────────────────────── Y5：佔位值 ─────────────────────────────

/// Y5：YAML target 寫佔位值 → 插入的裝置照舊自動綁定，並寫入 binding override。
#[test]
fn i420_y5_placeholder_target_still_auto_binds() {
    let m = ManagerRig::with(&yaml_placeholder(), LoadedState::default(), None);
    plug_shell(&m, N, "/dev/ttyN");
    m.mgr.update_devices(&m.snapshot());
    assert_eq!(wait_com(&m, N), "COM0");
    assert_eq!(
        s_of(&session_at(&m, "COM0"), "profile_source").as_deref(),
        Some("yaml-target")
    );
    wait_until("binding override 落盤", || {
        m.load_state_now().bindings.get("t:COM0").map(String::as_str) == Some(N)
    });
}

// ───────────────────────────── Y6：曾以 session bind 改綁 ─────────────────────────────

/// Y6：真實宣告的 YAML target 以 `session bind` 改綁到 usb-C（離線）→ 新插入的板子不得占用。
#[test]
fn i420_y6_session_bound_target_offline_is_not_taken() {
    let m = ManagerRig::with(&yaml_a(), LoadedState::default(), None);
    let r = m.mgr.bind("COM0", C).expect("bind 不應回 Err");
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}");
    plug_shell(&m, N, "/dev/ttyN");
    m.mgr.update_devices(&m.snapshot());
    assert_eq!(wait_com(&m, N), "COM1", "{:?}", sessions_view(&m));
    assert_eq!(s_of(&session_at(&m, "COM0"), "device_by_id").as_deref(), Some(C));
}

/// Y6（佔位宣告）：佔位 target 以 `session bind` 綁到 usb-C（離線）→ 同樣不得被占用（綁定與手動 bind 無法區分，
/// 一律視為使用者的綁定）。
#[test]
fn i420_y6_placeholder_target_bound_by_session_bind_is_not_taken() {
    let m = ManagerRig::with(&yaml_placeholder(), LoadedState::default(), None);
    let r = m.mgr.bind("COM0", C).expect("bind 不應回 Err");
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}");
    plug_shell(&m, N, "/dev/ttyN");
    m.mgr.update_devices(&m.snapshot());
    assert_eq!(wait_com(&m, N), "COM1", "{:?}", sessions_view(&m));
    assert_eq!(s_of(&session_at(&m, "COM0"), "device_by_id").as_deref(), Some(C));
}

/// Y6（佔位宣告、自動綁定之後）：佔位 target 自動綁到 usb-N 後拔掉，再插入 usb-N2 → 不再改綁，usb-N2 走動態偵測；
/// usb-N 插回仍是 COM0。
#[test]
fn i420_y6_auto_bound_placeholder_target_keeps_its_board() {
    let m = ManagerRig::with(&yaml_placeholder(), LoadedState::default(), None);
    plug_shell(&m, N, "/dev/ttyN");
    m.mgr.update_devices(&m.snapshot());
    assert_eq!(wait_com(&m, N), "COM0");
    m.wait_state("COM0", "READY");
    only(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    plug_shell(&m, N2, "/dev/ttyN2");
    only(&m, &[N2]);
    assert_eq!(wait_com(&m, N2), "COM1", "{:?}", sessions_view(&m));
    assert_eq!(s_of(&session_at(&m, "COM0"), "device_by_id").as_deref(), Some(N));
    m.mgr.update_devices(&m.snapshot());
    wait_until("usb-N 回到 COM0 READY", || {
        m.state_of("COM0").as_deref() == Some("READY")
    });
    assert_eq!(m.com_by_id()[N], "COM0");
}

// ───────────────────────────── Y7：state.json 的占用紀錄 ─────────────────────────────

/// Y7：state.json 的 binding override 與 YAML 宣告不同 → 沿用，啟動時記一筆 WARNING（COM、宣告值、現值、還原方式）。
#[test]
fn i420_y7_stale_override_is_kept_with_startup_warning() {
    let mut loaded = LoadedState::default();
    loaded.bindings.insert("t:COM0".into(), B.into());
    let m = ManagerRig::with(&yaml_a(), loaded, None);
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(B), "override 沿用");
    let hits: Vec<String> = m
        .warnings()
        .into_iter()
        .filter(|w| w.contains("--device-by-id"))
        .collect();
    assert_eq!(hits.len(), 1, "warnings={:?}", m.warnings());
    let w = &hits[0];
    for needle in ["COM0", A, B, "serialwrap session bind --selector COM0 --device-by-id /s/by-id/usb-A"] {
        assert!(w.contains(needle), "WARNING 缺少 {needle:?}：{w}");
    }
    assert_eq!(
        m.load_state_now().bindings.get("t:COM0").map(String::as_str),
        Some(B),
        "啟動不得改寫既有 override"
    );
}

/// Y7（反例）：override 與宣告相同，或 target 是佔位值時，不記 WARNING。
#[test]
fn i420_y7_no_warning_for_matching_override_or_placeholder_target() {
    let mut same = LoadedState::default();
    same.bindings.insert("t:COM0".into(), A.into());
    let m = ManagerRig::with(&yaml_a(), same, None);
    assert!(
        !m.warnings().iter().any(|w| w.contains("--device-by-id")),
        "{:?}",
        m.warnings()
    );
    let mut placeholder = LoadedState::default();
    placeholder.bindings.insert("t:COM0".into(), B.into());
    let p = ManagerRig::with(&yaml_placeholder(), placeholder, None);
    assert!(
        !p.warnings().iter().any(|w| w.contains("--device-by-id")),
        "{:?}",
        p.warnings()
    );
}

// ───────────────────────────── Y8：動態 session 已滿 ─────────────────────────────

/// Y8：session 已達 `max_sessions` → 忽略新裝置並警告（既有訊息），不得改用 YAML target 的空槽。
#[test]
fn i420_y8_max_sessions_full_ignores_board_instead_of_yaml_slot() {
    let yaml = format!("defaults:\n  max_sessions: 2\n{}", yaml_a());
    let m = ManagerRig::single_target(&yaml).ready();
    plug_shell(&m, D, "/dev/ttyD");
    m.mgr.update_devices(&m.snapshot());
    assert_eq!(wait_com(&m, D), "COM1");
    only(&m, &[D]);
    m.wait_state("COM0", "DETACHED");
    plug_shell(&m, N, "/dev/ttyN");
    only(&m, &[D, N]);
    wait_until("max_sessions WARNING", || {
        m.warnings()
            .iter()
            .any(|w| w == "已達 max_sessions=2，忽略裝置 /s/by-id/usb-N")
    });
    assert!(!m.com_by_id().contains_key(N), "{:?}", sessions_view(&m));
    assert_eq!(s_of(&session_at(&m, "COM0"), "device_by_id").as_deref(), Some(A));
}

// ───────────────────────────── Y9～Y11：released 列的搬移 ─────────────────────────────

const RENAMED_YAML: &str = "profiles:\n  pi3-jig:\n    platform: passthrough\n    prompt_regex: '.*'\n    login_regex: '$^'\n    password_regex: '$^'\n    ready_probe: ''\n  prpl-template:\n    platform: prpl\n    prompt_regex: '(?m)^root@prplOS:.*# '\n    login_regex: '(?mi)^login:\\s*$'\n    password_regex: '(?mi)^password:\\s*$'\n    timeout_s: 2.0\ntargets:\n  - {com: COM2, profile: pi3-jig, act_no: 3, alias: pi3+3, device_by_id: /s/by-id/usb-X}\n";
const OLD_SID: &str = "brcm-template:COM2";
const NEW_SID: &str = "pi3-jig:COM2";

/// issue 412 的 state.json：舊 sid 的 released 列、binding、自動 alias 與自訂 alias，以及 by-id 的 profile pin。
fn renamed_loaded() -> LoadedState {
    let mut loaded = LoadedState::default();
    loaded.profile_pins.insert(X.into(), "prpl-template".into());
    loaded.released.insert(OLD_SID.into(), released_row(X, "flash"));
    loaded.bindings.insert(OLD_SID.into(), X.into());
    loaded
        .aliases
        .insert("brcm-template+3".into(), automatic_alias_row(OLD_SID));
    loaded.aliases.insert("old-bench".into(), custom_alias_row(OLD_SID));
    loaded
}

/// 建立 manager、登錄在線的 usb-X（不安裝回應）並 attach。
fn renamed_rig(yaml: &str, loaded: LoadedState) -> ManagerRig {
    let m = ManagerRig::with(yaml, loaded, None);
    m.add_device_at(X, "/dev/ttyX");
    m.mgr.prepare_dynamic_rank(&m.device_keys());
    m.mgr.update_devices(&m.snapshot());
    m.mgr.bootstrap_attach();
    std::thread::sleep(Duration::from_millis(300));
    m
}

/// COM 名稱不重複。
fn assert_unique_coms(m: &ManagerRig) {
    let coms: Vec<String> = m
        .mgr
        .list_sessions()
        .iter()
        .filter_map(|s| s_of(s, "com"))
        .collect();
    let set: HashSet<&String> = coms.iter().collect();
    assert_eq!(set.len(), coms.len(), "COM 名稱重複：{:?}", sessions_view(m));
}

/// Y9：YAML target 改 profile 名稱（device_by_id 不變），state.json 有舊 sid 的 released 列 → 搬到現在宣告同一裝置的
/// target 名下並維持 RELEASED；不建立舊 sid；移除舊 sid 的 binding 與自動 alias，profile_pins 不動；記 WARNING 與
/// WAL META；之後 `device attach` 用 YAML 的 passthrough profile，零 TX。
#[test]
fn i420_y9_renamed_target_takes_over_released_row() {
    let m = renamed_rig(RENAMED_YAML, renamed_loaded());
    let on_x: Vec<PyDict> = m
        .mgr
        .list_sessions()
        .into_iter()
        .filter(|s| s_of(s, "device_by_id").as_deref() == Some(X))
        .collect();
    assert_eq!(on_x.len(), 1, "同一 by-id 只能有一個 session：{:?}", sessions_view(&m));
    assert_eq!(s_of(&on_x[0], "session_id").as_deref(), Some(NEW_SID));
    assert_eq!(s_of(&on_x[0], "state").as_deref(), Some("RELEASED"));
    assert_eq!(s_of(&on_x[0], "profile_source").as_deref(), Some("yaml-target"));
    assert!(m.mgr.resolve(OLD_SID).is_none(), "不得建立舊 sid 的 session");
    assert_unique_coms(&m);

    let saved = m.load_state_now();
    let row = saved.released.get(NEW_SID).expect("released 列搬到新 sid");
    assert_eq!(row, &released_row(X, "flash"), "released_by、released_at、reason 保留");
    assert!(!saved.released.contains_key(OLD_SID), "{}", m.state_text());
    assert!(!saved.bindings.contains_key(OLD_SID), "{}", m.state_text());
    assert!(!saved.aliases.contains_key("brcm-template+3"), "舊 sid 的自動 alias 移除");
    assert!(saved.aliases.contains_key("old-bench"), "自訂 alias 不在移除範圍");
    assert_eq!(
        saved.profile_pins.get(X).map(String::as_str),
        Some("prpl-template"),
        "profile_pins 不動"
    );
    let warns: Vec<String> = m
        .warnings()
        .into_iter()
        .filter(|w| w.contains(OLD_SID) && w.contains(NEW_SID))
        .collect();
    assert_eq!(warns.len(), 1, "warnings={:?}", m.warnings());
    let metas = migration_metas(&m);
    assert_eq!(metas.len(), 1, "WAL META={metas:?}");
    assert_eq!(s_of(&metas[0], "from_session_id").as_deref(), Some(OLD_SID));
    assert_eq!(s_of(&metas[0], "to_session_id").as_deref(), Some(NEW_SID));
    assert_eq!(s_of(&metas[0], "device_by_id").as_deref(), Some(X));
    assert_eq!(s_of(&metas[0], "action").as_deref(), Some("moved"));
    assert_eq!(m.serial.open_attempts("/dev/ttyX"), 0, "RELEASED 不得開埠");

    let r = m
        .mgr
        .route(NEW_SID, SessionRequest::DeviceAttach { force: false }, RPC)
        .expect("device attach 不應回 Err");
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}");
    m.wait_state(NEW_SID, "ATTACHED");
    let s = m.session(NEW_SID);
    assert_eq!(s_of(&s, "profile").as_deref(), Some("pi3-jig"), "device attach 用 YAML 的 profile");
    assert_eq!(s_of(&s, "platform").as_deref(), Some("passthrough"));
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(m.serial.device("/dev/ttyX").tx_len(), 0, "passthrough attach 零 TX");
    assert_unique_coms(&m);
}

/// Y9：搬移後連續重啟兩次，state.json 與 session 列表相同，不再重複搬移。
#[test]
fn i420_y9_restart_twice_after_migration_is_stable() {
    let m = renamed_rig(RENAMED_YAML, renamed_loaded());
    assert!(m.mgr.resolve(OLD_SID).is_none(), "{:?}", sessions_view(&m));
    let (state0, view0) = (m.state_text(), sessions_view(&m));
    let r1 = restart(&m);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(r1.state_text(), state0, "第一次重啟的 state.json 必須與搬移後相同");
    assert_eq!(sessions_view(&r1), view0);
    assert!(r1.warnings().iter().all(|w| !w.contains(OLD_SID)), "{:?}", r1.warnings());
    let r2 = restart(&r1);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(r2.state_text(), state0, "第二次重啟的 state.json 必須相同");
    assert_eq!(sessions_view(&r2), view0);
    assert_unique_coms(&r2);
    assert_eq!(migration_metas(&r2).len(), 1, "只在第一次啟動搬移一次");
    assert_eq!(r2.serial.open_attempts("/dev/ttyX"), 0);
}

/// Y9：目標 target 已有自己的 released 列 → 保留目標的、丟棄舊列。
#[test]
fn i420_y9_target_keeps_its_own_released_row() {
    let mut loaded = renamed_loaded();
    loaded.released.insert(NEW_SID.into(), released_row(X, "own"));
    let m = renamed_rig(RENAMED_YAML, loaded);
    assert!(m.mgr.resolve(OLD_SID).is_none(), "{:?}", sessions_view(&m));
    assert_eq!(m.state_of(NEW_SID).as_deref(), Some("RELEASED"));
    let saved = m.load_state_now();
    assert_eq!(saved.released.get(NEW_SID), Some(&released_row(X, "own")));
    assert!(!saved.released.contains_key(OLD_SID));
    assert!(!saved.bindings.contains_key(OLD_SID));
    let metas = migration_metas(&m);
    assert_eq!(metas.len(), 1, "{metas:?}");
    assert_eq!(s_of(&metas[0], "action").as_deref(), Some("discarded"));
    assert_unique_coms(&m);
}

/// Y9 的 WAL META（moved 與 discarded 兩種）符合 `contracts/wal_meta_events.schema.json` 的 `released_row_migrated`
/// 分支：外層紀錄（x-outer-record）、required、additionalProperties:false、event const、action enum 與各欄型別。
#[test]
fn i420_y9_migration_meta_matches_contract_schema() {
    let text = std::fs::read_to_string(repo_path("contracts/wal_meta_events.schema.json"))
        .expect("契約 wal_meta_events.schema.json 應存在");
    let PyValue::Dict(schema) = loads(&text).expect("schema 應為合法 JSON") else {
        panic!("schema 應為 object");
    };
    let Some(PyValue::List(entries)) = schema.get("oneOf") else {
        panic!("oneOf 應為陣列");
    };
    let entry = entries
        .iter()
        .filter_map(|e| match e {
            PyValue::Dict(d) => Some(d),
            _ => None,
        })
        .find(|e| e.get("title").and_then(PyValue::as_str) == Some("released_row_migrated"))
        .expect("schema 必須含 released_row_migrated 分支");
    assert_eq!(entry.get("x-behavior-change").and_then(PyValue::as_str), Some("BC-34"));
    let Some(PyValue::Dict(outer)) = entry.get("x-outer-record") else {
        panic!("分支應有 x-outer-record");
    };
    let Some(PyValue::Dict(props)) = entry.get("properties") else {
        panic!("分支應有 properties");
    };
    let Some(PyValue::List(required)) = entry.get("required") else {
        panic!("分支應有 required");
    };
    assert_eq!(entry.get("additionalProperties"), Some(&PyValue::Bool(false)));

    let mut own = renamed_loaded();
    own.released.insert(NEW_SID.into(), released_row(X, "own"));
    for (loaded, action) in [(renamed_loaded(), "moved"), (own, "discarded")] {
        let m = renamed_rig(RENAMED_YAML, loaded);
        let rows: Vec<PyDict> = m
            .wal_rows()
            .into_iter()
            .filter(|row| match row.get("meta") {
                Some(PyValue::Dict(meta)) => {
                    s_of(meta, "event").as_deref() == Some("released_row_migrated")
                }
                _ => false,
            })
            .collect();
        assert_eq!(rows.len(), 1, "{action}：{rows:?}");
        let row = &rows[0];
        for key in ["dir", "source", "payload_b64"] {
            assert_eq!(row.get(key), outer.get(key), "{action}：外層 {key}");
        }
        for key in ["cmd_id", "len", "loss_flag"] {
            assert_eq!(row.get(key), outer.get(key), "{action}：外層 {key}");
        }
        assert_eq!(s_of(row, "com").as_deref(), Some("COM2"), "{action}：外層 com 為接手 target 的 com");
        let Some(PyValue::Dict(meta)) = row.get("meta") else {
            panic!("META 紀錄應有 meta");
        };
        for key in required.iter().filter_map(PyValue::as_str) {
            assert!(meta.get(key).is_some(), "{action}：缺 required 鍵 {key}：{meta:?}");
        }
        for (key, value) in meta.0.iter() {
            let Some(PyValue::Dict(prop)) = props.get(key) else {
                panic!("{action}：額外鍵 {key} 違反 additionalProperties:false：{meta:?}");
            };
            if let Some(constant) = prop.get("const") {
                assert_eq!(value, constant, "{action}：{key} 應為 const");
            }
            if let Some(PyValue::List(allowed)) = prop.get("enum") {
                assert!(allowed.contains(value), "{action}：{key}={value:?} 不在 enum {allowed:?}");
            }
            if prop.get("type").and_then(PyValue::as_str) == Some("string") {
                let PyValue::Str(s) = value else {
                    panic!("{action}：{key}={value:?} 應為字串");
                };
                assert!(!s.is_empty(), "{action}：{key} 不得為空字串");
            }
        }
        assert_eq!(s_of(meta, "action").as_deref(), Some(action));
    }
}

/// Y9 搬移條件：target 的 override 指到別的裝置 → 不搬移，照 Y10 由舊列重建，並記 Y7 的 WARNING。
#[test]
fn i420_y9_override_elsewhere_is_not_migrated() {
    let mut loaded = renamed_loaded();
    loaded.bindings.insert(NEW_SID.into(), Y.into());
    let m = renamed_rig(RENAMED_YAML, loaded);
    assert_eq!(m.state_of(OLD_SID).as_deref(), Some("RELEASED"), "{:?}", sessions_view(&m));
    assert_eq!(s_of(&m.session(NEW_SID), "device_by_id").as_deref(), Some(Y));
    assert!(m.load_state_now().released.contains_key(OLD_SID));
    assert!(migration_metas(&m).is_empty());
    assert!(
        m.warnings().iter().any(|w| w.contains("COM2")
            && w.contains(X)
            && w.contains(Y)
            && w.contains("--device-by-id")),
        "缺少 Y7 WARNING：{:?}",
        m.warnings()
    );
}

/// Y9（原始 bindings）：target 的 override 指到 usb-Y，而 usb-Y 由另一個 YAML target 宣告（issue 186 的過期 override
/// 清理會刪掉它）→ 搬移資格仍依啟動時讀到的原始 bindings 判定：不搬移，舊 released 列保留、沒有搬移 META，並記
/// Y7 的 WARNING。
#[test]
fn i420_y9x_override_cleared_by_issue186_still_blocks_migration() {
    let yaml = RENAMED_YAML.replace(
        "targets:\n",
        "targets:\n  - {com: COM3, profile: pi3-jig, act_no: 4, alias: pi3+4, device_by_id: /s/by-id/usb-Y}\n",
    );
    let mut loaded = renamed_loaded();
    loaded.bindings.insert(NEW_SID.into(), Y.into());
    let m = renamed_rig(&yaml, loaded);
    assert_eq!(m.state_of(OLD_SID).as_deref(), Some("RELEASED"), "{:?}", sessions_view(&m));
    let saved = m.load_state_now();
    assert_eq!(
        saved.released.get(OLD_SID),
        Some(&released_row(X, "flash")),
        "舊 released 列保留：{}",
        m.state_text()
    );
    assert!(!saved.released.contains_key(NEW_SID), "{}", m.state_text());
    assert!(saved.aliases.contains_key("brcm-template+3"), "不搬移時舊 sid 的自動 alias 不動");
    assert!(migration_metas(&m).is_empty(), "不得有搬移 META：{:?}", migration_metas(&m));
    assert!(
        m.warnings().iter().any(|w| w.contains("COM2")
            && w.contains(X)
            && w.contains(Y)
            && w.contains("--device-by-id")),
        "缺少 Y7 WARNING：{:?}",
        m.warnings()
    );
}

/// Y10：沒有任何 target 宣告 released 列的裝置 → 照舊由 released 列重建（不變）。
#[test]
fn i420_y10_undeclared_released_row_is_rebuilt() {
    let yaml = RENAMED_YAML.replace("/s/by-id/usb-X", "/s/by-id/usb-Y");
    let m = renamed_rig(&yaml, renamed_loaded());
    assert_eq!(m.state_of(OLD_SID).as_deref(), Some("RELEASED"), "{:?}", sessions_view(&m));
    assert_eq!(s_of(&m.session(OLD_SID), "device_by_id").as_deref(), Some(X));
    assert_eq!(s_of(&m.session(OLD_SID), "profile_source").as_deref(), Some("pin"));
    assert!(m.load_state_now().released.contains_key(OLD_SID));
    assert!(migration_metas(&m).is_empty());
}

/// Y11：同一裝置被兩個 target 宣告 → 既有處理不變（先宣告者取得裝置，另一個留在 DETACHED）。
#[test]
fn i420_y11_device_declared_by_two_targets_is_unchanged() {
    let yaml = manager_yaml(&[
        "{com: COM0, profile: t, act_no: 1, alias: one, device_by_id: /s/by-id/usb-A}",
        "{com: COM1, profile: t, act_no: 2, alias: two, device_by_id: /s/by-id/usb-A}",
    ]);
    let m = ManagerRig::single_target(&yaml);
    m.mgr.update_devices(&m.snapshot());
    m.mgr.bootstrap_attach();
    m.wait_state("COM0", "READY");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(m.state_of("COM1").as_deref(), Some("DETACHED"));
    assert_eq!(m.mgr.counts().0, 2, "{:?}", sessions_view(&m));
}

/// Y11 × Y9：released 列的裝置被兩個 target 宣告 → 不搬移，照 Y10 由舊列重建。
#[test]
fn i420_y11_released_row_with_two_declarers_is_not_migrated() {
    let yaml = RENAMED_YAML.replace(
        "targets:\n",
        "targets:\n  - {com: COM5, profile: pi3-jig, act_no: 6, alias: pi3+6, device_by_id: /s/by-id/usb-X}\n",
    );
    let m = renamed_rig(&yaml, renamed_loaded());
    assert_eq!(m.state_of(OLD_SID).as_deref(), Some("RELEASED"), "{:?}", sessions_view(&m));
    assert!(m.load_state_now().released.contains_key(OLD_SID));
    assert!(migration_metas(&m).is_empty());
}

// ───────────────────────────── Y12：同一塊板的其他路徑 ─────────────────────────────

/// Y12：正式 POSIX 掃描器（先 by-id、再 by-path，以實體路徑去重）與暫存目錄下的真 symlink（POSIX-only，OD-95）。
#[cfg(all(test, unix))]
mod y12 {
    use super::*;
    use std::path::{Path, PathBuf};
    use sw_core::device_declaration::DeviceDirs;
    use sw_pal::device_source::posix_scan;
    use sw_pal::fakes::realfs::RealFs;
    use sw_pal::fs_ops::FsOps;

    /// 暫存目錄下的裝置掃描目錄：`by-id/`、`by-path/` 放真 symlink，`dev/` 放代替裝置節點的一般檔案。
    struct ScanDirs {
        _tmp: tempfile::TempDir,
        by_id: PathBuf,
        by_path: PathBuf,
        dev: PathBuf,
    }

    impl ScanDirs {
        fn new() -> ScanDirs {
            let tmp = tempfile::tempdir().expect("建立暫存目錄");
            let root = tmp.path().to_path_buf();
            let (by_id, by_path, dev) = (root.join("by-id"), root.join("by-path"), root.join("dev"));
            for d in [&by_id, &by_path, &dev] {
                std::fs::create_dir_all(d).expect("建立掃描目錄");
            }
            ScanDirs {
                _tmp: tmp,
                by_id,
                by_path,
                dev,
            }
        }

        /// manager 使用的 by-id／by-path 目錄（與掃描目錄相同的字串）。
        fn dirs(&self) -> DeviceDirs {
            DeviceDirs {
                by_id_dir: self.by_id.display().to_string(),
                by_path_dir: self.by_path.display().to_string(),
            }
        }

        /// 在 `dev/` 建立代替裝置節點的一般檔案。
        fn node(&self, name: &str) -> PathBuf {
            let p = self.dev.join(name);
            std::fs::write(&p, b"").expect("建立節點檔");
            p
        }

        fn link(dir: &Path, name: &str, target: &Path) -> String {
            let p = dir.join(name);
            RealFs.symlink_file(&p, target).expect("建立 symlink");
            p.display().to_string()
        }

        /// `by-id/<name>` → `target`，回傳連結路徑。
        fn by_id_link(&self, name: &str, target: &Path) -> String {
            ScanDirs::link(&self.by_id, name, target)
        }

        /// `by-path/<name>` → `target`，回傳連結路徑。
        fn by_path_link(&self, name: &str, target: &Path) -> String {
            ScanDirs::link(&self.by_path, name, target)
        }

        /// 正式 POSIX 掃描器的結果（目錄順序與 daemon 相同：先 by-id、再 by-path）。
        fn scan(&self) -> Vec<(String, DeviceInfo)> {
            posix_scan(&[self.by_id.clone(), self.by_path.clone()], None).expect("posix_scan")
        }
    }

    /// YAML target `t:COM0` 宣告 `declared`。
    fn yaml_declaring(declared: &str) -> String {
        manager_yaml(&[&format!(
            "{{com: COM0, profile: t, act_no: 1, alias: lab, device_by_id: '{declared}'}}"
        )])
    }

    /// 為掃描結果中每個實體路徑登錄停在 shell prompt 的裝置替身（已登錄者略過）。
    fn plug_scanned(m: &ManagerRig, scan: &[(String, DeviceInfo)]) {
        for (_, info) in scan {
            if m.serial.has_device(&info.real_path) {
                continue;
            }
            let dev = m.serial.add_device(&info.real_path);
            install_shell_replies(&dev);
            keep_prompt(&dev);
        }
    }

    /// daemon 的啟動順序：rank（以含別名的掃描結果，`prepare_dynamic_rank_devices`）→ `update_devices` →
    /// `bootstrap_attach`（掃描結果直接來自 `posix_scan`）。
    fn start_scanned(m: &ManagerRig, scan: &[(String, DeviceInfo)]) {
        m.mgr.prepare_dynamic_rank_devices(scan);
        m.mgr.update_devices(scan);
        m.mgr.bootstrap_attach();
    }

    /// 停止目前 manager 後以同一 state.json 重啟，並以 `scan` 走 daemon 的啟動順序。
    fn restart_scanned(m: &ManagerRig, scan: &[(String, DeviceInfo)]) -> ManagerRig {
        m.mgr.begin_shutdown();
        let _ = m.mgr.shutdown(Duration::from_secs(2));
        let r = m.restart();
        start_scanned(&r, scan);
        r
    }

    /// Y12 的期望：宣告 `declared` 的 COM0 接上同一塊板（READY，用 YAML target 的 profile），沒有新的動態 session、
    /// 沒有 binding override、沒有警告。
    fn assert_declared_board_on_com0(m: &ManagerRig, declared: &str, real: &str) {
        m.wait_state("COM0", "READY");
        let s = m.session("COM0");
        assert_eq!(s_of(&s, "session_id").as_deref(), Some("t:COM0"), "{:?}", sessions_view(m));
        assert_eq!(s_of(&s, "profile").as_deref(), Some("t"));
        assert_eq!(s_of(&s, "profile_source").as_deref(), Some("yaml-target"));
        assert_eq!(s_of(&s, "device_by_id").as_deref(), Some(declared), "照宣告值接上");
        assert!(m.serial.open_attempts(real) > 0, "COM0 要開同一塊板的實體裝置");
        assert_eq!(m.mgr.counts().0, 1, "不得另建動態 session：{:?}", sessions_view(m));
        assert!(
            !m.load_state_now().bindings.contains_key("t:COM0"),
            "不得寫入 binding override：{}",
            m.state_text()
        );
        assert!(m.warnings().is_empty(), "不得有警告：{:?}", m.warnings());
    }

    /// Y12a（啟動時已插）：COM0 宣告 by-path，正式 POSIX 掃描器同時看到同一塊板的 by-id 與 by-path 連結（以實體路徑
    /// 去重後只留下 by-id）→ COM0 接上這塊板。
    #[test]
    fn i420_y12a_by_path_declaration_same_board_at_startup() {
        let s = ScanDirs::new();
        let node = s.node("ttyUSB0");
        s.by_id_link("usb-A", &node);
        let by_path = s.by_path_link("pci-0:1.1", &node);
        let m = ManagerRig::with_dirs(&yaml_declaring(&by_path), LoadedState::default(), s.dirs());
        let scan = s.scan();
        assert_eq!(scan.len(), 1, "掃描器以實體路徑去重：{scan:?}");
        plug_scanned(&m, &scan);
        start_scanned(&m, &scan);
        assert_declared_board_on_com0(&m, &by_path, &scan[0].1.real_path);
    }

    /// Y12a（熱插）：啟動時沒有裝置，之後插入同一塊板（by-id 與 by-path 連結同時出現）→ COM0 接上。
    #[test]
    fn i420_y12a_by_path_declaration_same_board_hotplug() {
        let s = ScanDirs::new();
        let by_path = s.by_path.join("pci-0:1.1").display().to_string();
        let m = ManagerRig::with_dirs(&yaml_declaring(&by_path), LoadedState::default(), s.dirs());
        start_scanned(&m, &s.scan());
        m.wait_state("COM0", "DETACHED");
        let node = s.node("ttyUSB0");
        s.by_id_link("usb-A", &node);
        s.by_path_link("pci-0:1.1", &node);
        let scan = s.scan();
        plug_scanned(&m, &scan);
        m.mgr.update_devices(&scan);
        assert_declared_board_on_com0(&m, &by_path, &scan[0].1.real_path);
    }

    /// Y12a（同一塊板三個連結）：by-id 目錄有兩個連結（`usb-A`、`usb-A-if00`）、by-path 一個，COM0 宣告排序在後、被
    /// 掃描器略過的 `usb-A-if00` → COM0 接上。
    #[test]
    fn i420_y12a_three_links_declaring_skipped_by_id() {
        let s = ScanDirs::new();
        let node = s.node("ttyUSB0");
        s.by_id_link("usb-A", &node);
        let second = s.by_id_link("usb-A-if00", &node);
        s.by_path_link("pci-0:1.1", &node);
        let m = ManagerRig::with_dirs(&yaml_declaring(&second), LoadedState::default(), s.dirs());
        let scan = s.scan();
        assert_eq!(scan.len(), 1, "{scan:?}");
        plug_scanned(&m, &scan);
        start_scanned(&m, &scan);
        assert_declared_board_on_com0(&m, &second, &scan[0].1.real_path);
    }

    /// Y12a 別名晚出現的共同前置：COM0 宣告 by-path（`by-path/pci-0:1.1`），udev 先建 by-id、稍後才建 by-path。第一次
    /// 掃描只看到 by-id，板子先走動態偵測由 COM1 接上（READY）；之後補上 by-path 連結。回傳（rig、掃描目錄、宣告值、
    /// 實體路徑）。
    fn late_alias_on_dynamic_com1() -> (ManagerRig, ScanDirs, String, String) {
        let s = ScanDirs::new();
        let by_path = s.by_path.join("pci-0:1.1").display().to_string();
        let m = ManagerRig::with_dirs(&yaml_declaring(&by_path), LoadedState::default(), s.dirs());
        start_scanned(&m, &s.scan());
        let node = s.node("ttyUSB0");
        let by_id = s.by_id_link("usb-A", &node);
        let first = s.scan();
        plug_scanned(&m, &first);
        m.mgr.update_devices(&first);
        assert_eq!(wait_com(&m, &by_id), "COM1", "{:?}", sessions_view(&m));
        m.wait_state("COM1", "READY");
        s.by_path_link("pci-0:1.1", &node);
        let real = first[0].1.real_path.clone();
        (m, s, by_path, real)
    }

    /// 交接完成後的期望：COM0（宣告的 YAML target）以宣告值接上這塊板、READY；先前的動態 session COM1 離線；沒有
    /// binding override。同一實體裝置的開埠嘗試次數等於成功次數（fake 在已開啟時回 `Held` 但照計嘗試次數），證明交接
    /// 期間沒有第二個 reader 嘗試開埠。
    fn assert_handed_to_com0(m: &ManagerRig, by_path: &str, real: &str) {
        m.wait_state("COM0", "READY");
        m.wait_state("COM1", "DETACHED");
        let c0 = m.session("COM0");
        assert_eq!(s_of(&c0, "session_id").as_deref(), Some("t:COM0"), "{:?}", sessions_view(m));
        assert_eq!(s_of(&c0, "profile_source").as_deref(), Some("yaml-target"));
        assert_eq!(s_of(&c0, "device_by_id").as_deref(), Some(by_path));
        assert!(!m.load_state_now().bindings.contains_key("t:COM0"), "{}", m.state_text());
        let dev = m.serial.device(real);
        assert_eq!(
            dev.open_attempts(),
            dev.open_count(),
            "交接期間不得有第二個 reader 嘗試開同一實體裝置（嘗試 {}、成功 {}）",
            dev.open_attempts(),
            dev.open_count()
        );
    }

    /// Y12a（別名在之後的掃描才出現）：板子先由動態 session COM1 接上；by-path 連結出現後的掃描 → 不需拔插，板子回到
    /// 宣告它的 COM0，COM1 離線，交接期間只有一個 reader。
    #[test]
    fn i420_y12a_late_by_path_link_moves_board_to_declared_com() {
        let (m, s, by_path, real) = late_alias_on_dynamic_com1();
        m.mgr.update_devices(&s.scan());
        assert_handed_to_com0(&m, &by_path, &real);
    }

    /// Y12a 受控交接：COM1 的 bridge 關閉停在暫停點（關閉回條未到）期間，COM0 不得開埠、維持 DETACHED；關閉完成後
    /// COM0 才接上。
    #[test]
    fn i420_y12a_late_alias_handoff_waits_for_old_bridge_close() {
        let (m, s, by_path, real) = late_alias_on_dynamic_com1();
        let dev = m.serial.device(&real);
        let attempts = dev.open_attempts();
        dev.pause_next_close();
        m.mgr.update_devices(&s.scan());
        assert!(
            dev.wait_paused(Duration::from_secs(10)),
            "COM1 的 bridge 要開始關閉：{:?}",
            sessions_view(&m)
        );
        assert_eq!(dev.open_attempts(), attempts, "舊 bridge 關閉前 COM0 不得開埠");
        assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"), "{:?}", sessions_view(&m));
        dev.release_pause();
        assert_handed_to_com0(&m, &by_path, &real);
    }

    /// Y12a 受控交接撤銷：交接等待中（COM1 的關閉停在暫停點）板子被拔掉 → 交接撤銷，關閉完成後 COM0 不開埠、維持
    /// DETACHED；之後重新插入（同時看到兩個連結）COM0 照常接上，只開一次埠。
    #[test]
    fn i420_y12a_late_alias_handoff_cancelled_when_board_removed() {
        let (m, s, by_path, real) = late_alias_on_dynamic_com1();
        let dev = m.serial.device(&real);
        dev.pause_next_close();
        let both = s.scan();
        m.mgr.update_devices(&both);
        assert!(dev.wait_paused(Duration::from_secs(10)), "{:?}", sessions_view(&m));
        m.mgr.update_devices(&[]);
        let attempts = dev.open_attempts();
        dev.release_pause();
        m.wait_state("COM1", "DETACHED");
        // `update_devices` 先處理已排入的通知（含 handle 關閉通知），之後才看裝置表。
        m.mgr.update_devices(&[]);
        assert_eq!(dev.open_attempts(), attempts, "板子已拔掉，COM0 不得開埠");
        assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"), "{:?}", sessions_view(&m));
        m.mgr.update_devices(&both);
        assert_handed_to_com0(&m, &by_path, &real);
        assert_eq!(dev.open_attempts(), attempts + 1, "重新插入後 COM0 只開一次埠");
    }

    /// Y12a 受控交接（舊 bridge 關閉失敗）：COM1 的 handle 關閉回 `closed:false`（狀態不明）→ 交接維持阻擋，COM0 不開埠、
    /// 維持 DETACHED，並記一則寫明關閉失敗的告警。
    #[test]
    fn i420_y12a_late_alias_handoff_blocked_when_old_close_fails() {
        let (m, s, by_path, real) = late_alias_on_dynamic_com1();
        let dev = m.serial.device(&real);
        let attempts = dev.open_attempts();
        dev.fail_close(sw_pal::traits::PalError::io(5, "[Errno 5] Input/output error"));
        m.mgr.update_devices(&s.scan());
        wait_until("交接因舊 handle 關閉失敗而告警", || {
            m.warnings().iter().any(|w| w.contains("關閉失敗、狀態不明") && w.contains(&by_path))
        });
        // `update_devices` 先處理已排入的通知，之後才看裝置表。
        m.mgr.update_devices(&s.scan());
        assert_eq!(dev.open_attempts(), attempts, "舊 handle 狀態不明時 COM0 不得開埠");
        assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"), "{:?}", sessions_view(&m));
        assert!(!m.load_state_now().bindings.contains_key("t:COM0"), "{}", m.state_text());
    }

    /// Y12d × 別名晚出現：state.json 有 0.5.2 寫下、指向同一塊板 by-id 的 override，啟動時只看到 by-id（COM0 沿用
    /// override 接上）；by-path 連結出現後 → 不需拔插，COM0 照宣告值接上、override 清掉，交接期間只有一個 reader。
    #[test]
    fn i420_y12d_late_alias_normalizes_legacy_override_online() {
        let s = ScanDirs::new();
        let node = s.node("ttyUSB0");
        let by_id = s.by_id_link("usb-A", &node);
        let by_path = s.by_path.join("pci-0:1.1").display().to_string();
        let mut loaded = LoadedState::default();
        loaded.bindings.insert("t:COM0".into(), by_id.clone());
        let m = ManagerRig::with_dirs(&yaml_declaring(&by_path), loaded, s.dirs());
        let first = s.scan();
        let real = first[0].1.real_path.clone();
        plug_scanned(&m, &first);
        start_scanned(&m, &first);
        m.wait_state("COM0", "READY");
        assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(by_id.as_str()));
        s.by_path_link("pci-0:1.1", &node);
        let opens = m.serial.device(&real).open_count();
        m.mgr.update_devices(&s.scan());
        wait_until("COM0 照宣告值重新開埠", || m.serial.device(&real).open_count() > opens);
        m.wait_state("COM0", "READY");
        assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(by_path.as_str()));
        wait_until("override 清掉並落盤", || {
            !m.load_state_now().bindings.contains_key("t:COM0")
        });
        assert_eq!(m.mgr.counts().0, 1, "{:?}", sessions_view(&m));
        let dev = m.serial.device(&real);
        assert_eq!(dev.open_attempts(), dev.open_count(), "交接期間只有一個 reader");
    }

    /// 下一個 handle 的關閉執行緒在計數結算（`DeviceHandlesClosed` 已送出）後卡住，直到測試放行（回傳 `(已卡住, 放行,
    /// 下一次 Y12d 改綁嘗試的結果)`）。放行端被丟棄（測試失敗）時關閉執行緒自行繼續，不會卡住收尾。
    fn hold_close_and_watch_rebind(
        m: &ManagerRig,
    ) -> (
        std::sync::mpsc::Receiver<()>,
        std::sync::mpsc::Sender<()>,
        std::sync::mpsc::Receiver<bool>,
    ) {
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        m.mgr.set_after_handle_close_hook_for_test(Box::new(move || {
            let _ = reached_tx.send(());
            let _ = go_rx.recv();
        }));
        let (attempt_tx, attempt_rx) = std::sync::mpsc::channel();
        m.mgr.set_legacy_normalize_attempt_hook_for_test(Box::new(move |ok| {
            let _ = attempt_tx.send(ok);
        }));
        (reached_rx, go_tx, attempt_rx)
    }

    /// Y12d 同一 session 改名的期望：COM0 以宣告值重新開埠並 READY、override 清掉、沒有新的 session，同一實體裝置只有
    /// 一個 reader。
    fn assert_rebound_to_declared(m: &ManagerRig, by_path: &str, real: &str, opens: usize) {
        wait_until("COM0 照宣告值重新開埠", || m.serial.device(real).open_count() > opens);
        m.wait_state("COM0", "READY");
        assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(by_path));
        wait_until("override 清掉並落盤", || {
            !m.load_state_now().bindings.contains_key("t:COM0")
        });
        assert_eq!(m.mgr.counts().0, 1, "{:?}", sessions_view(m));
        let dev = m.serial.device(real);
        assert_eq!(dev.open_attempts(), dev.open_count(), "交接期間只有一個 reader");
    }

    /// Y12d × 別名晚出現（同一 session 改名，舊名稱下是 READY 的 bridge）：舊 handle 已關閉、通知已送出，但 COM0 的 actor
    /// 尚未處理關閉回條（stop 仍在收尾）時，照宣告值改綁的第一次嘗試被拒；actor 收完舊 bridge 之後必須再改綁並接上，
    /// 不需拔插。
    #[test]
    fn i420_y12d_late_alias_rebinds_after_old_bridge_stop_finishes() {
        let s = ScanDirs::new();
        let node = s.node("ttyUSB0");
        let by_id = s.by_id_link("usb-A", &node);
        let by_path = s.by_path.join("pci-0:1.1").display().to_string();
        let mut loaded = LoadedState::default();
        loaded.bindings.insert("t:COM0".into(), by_id.clone());
        let m = ManagerRig::with_dirs(&yaml_declaring(&by_path), loaded, s.dirs());
        let first = s.scan();
        let real = first[0].1.real_path.clone();
        plug_scanned(&m, &first);
        start_scanned(&m, &first);
        m.wait_state("COM0", "READY");
        let opens = m.serial.device(&real).open_count();
        let (reached, go, attempt) = hold_close_and_watch_rebind(&m);
        s.by_path_link("pci-0:1.1", &node);
        m.mgr.update_devices(&s.scan());
        reached.recv_timeout(Duration::from_secs(10)).expect("舊 bridge 的 handle 關閉");
        let first_attempt = attempt.recv_timeout(Duration::from_secs(10)).expect("照宣告值改綁的第一次嘗試");
        assert!(!first_attempt, "actor 尚未收完舊 bridge 時改綁應被拒（本案例要重現的交錯）");
        go.send(()).expect("放行關閉執行緒");
        assert_rebound_to_declared(&m, &by_path, &real, opens);
    }

    /// Y12d × 別名晚出現（同一 session 改名，舊名稱下只有開埠在途）：COM0 以 override 開埠卡在後端時 by-path 連結出現；
    /// 在途開埠放行後其 handle 關閉、通知已送出，但 actor 尚未收完開埠在途的 stop → 第一次改綁被拒；stop 收完之後必須再
    /// 改綁並接上。
    #[test]
    fn i420_y12d_late_alias_rebinds_after_inflight_open_stop_finishes() {
        let s = ScanDirs::new();
        let node = s.node("ttyUSB0");
        let by_id = s.by_id_link("usb-A", &node);
        let by_path = s.by_path.join("pci-0:1.1").display().to_string();
        let mut loaded = LoadedState::default();
        loaded.bindings.insert("t:COM0".into(), by_id.clone());
        let m = ManagerRig::with_dirs(&yaml_declaring(&by_path), loaded, s.dirs());
        let first = s.scan();
        let real = first[0].1.real_path.clone();
        plug_scanned(&m, &first);
        m.serial.block_open(&real);
        start_scanned(&m, &first);
        wait_until("COM0 以 override 的開埠卡在後端", || m.serial.open_attempts(&real) >= 1);
        let (reached, go, attempt) = hold_close_and_watch_rebind(&m);
        s.by_path_link("pci-0:1.1", &node);
        m.mgr.update_devices(&s.scan());
        m.serial.release_open(&real);
        reached.recv_timeout(Duration::from_secs(10)).expect("在途開埠的 handle 關閉");
        // 在途開埠本身已成功一次；之後的重新開埠以此為基準。
        let opens = m.serial.device(&real).open_count();
        let first_attempt = attempt.recv_timeout(Duration::from_secs(10)).expect("照宣告值改綁的第一次嘗試");
        assert!(!first_attempt, "actor 尚未收完在途開埠的 stop 時改綁應被拒（本案例要重現的交錯）");
        go.send(()).expect("放行關閉執行緒");
        assert_rebound_to_declared(&m, &by_path, &real, opens);
    }

    /// Y12d × 別名晚出現（同一 session 改名）：舊 handle 關閉失敗、狀態不明 → 照舊告警、不對宣告值開埠，override 保留。
    #[test]
    fn i420_y12d_late_alias_old_close_fails_keeps_override_and_warns() {
        let s = ScanDirs::new();
        let node = s.node("ttyUSB0");
        let by_id = s.by_id_link("usb-A", &node);
        let by_path = s.by_path.join("pci-0:1.1").display().to_string();
        let mut loaded = LoadedState::default();
        loaded.bindings.insert("t:COM0".into(), by_id.clone());
        let m = ManagerRig::with_dirs(&yaml_declaring(&by_path), loaded, s.dirs());
        let first = s.scan();
        let real = first[0].1.real_path.clone();
        plug_scanned(&m, &first);
        start_scanned(&m, &first);
        m.wait_state("COM0", "READY");
        let dev = m.serial.device(&real);
        let attempts = dev.open_attempts();
        dev.fail_close(sw_pal::traits::PalError::io(5, "[Errno 5] Input/output error"));
        s.by_path_link("pci-0:1.1", &node);
        m.mgr.update_devices(&s.scan());
        wait_until("交接因舊 handle 關閉失敗而告警", || {
            m.warnings().iter().any(|w| w.contains("關閉失敗、狀態不明") && w.contains(&by_path))
        });
        // `update_devices` 先處理已排入的通知，之後才看裝置表。
        m.mgr.update_devices(&s.scan());
        assert_eq!(dev.open_attempts(), attempts, "舊 handle 狀態不明時不得開埠");
        assert_eq!(
            m.load_state_now().bindings.get("t:COM0").map(String::as_str),
            Some(by_id.as_str()),
            "未改綁時 override 保留：{}",
            m.state_text()
        );
    }

    /// Y12a 受控交接（舊名稱的開埠在途）：第一次掃描只看到 by-id，動態偵測的開埠卡在後端；by-path 連結出現後 → COM0
    /// 不得在在途的開埠結束、handle 關閉之前開埠；放行後 COM0 接上，同一實體裝置的開埠嘗試次數等於成功次數。
    #[test]
    fn i420_y12a_late_alias_handoff_waits_for_inflight_open() {
        let s = ScanDirs::new();
        let by_path = s.by_path.join("pci-0:1.1").display().to_string();
        let m = ManagerRig::with_dirs(&yaml_declaring(&by_path), LoadedState::default(), s.dirs());
        start_scanned(&m, &s.scan());
        let node = s.node("ttyUSB0");
        s.by_id_link("usb-A", &node);
        let first = s.scan();
        let real = first[0].1.real_path.clone();
        plug_scanned(&m, &first);
        m.serial.block_open(&real);
        m.mgr.update_devices(&first);
        wait_until("動態偵測的開埠卡在後端", || m.serial.open_attempts(&real) >= 1);
        s.by_path_link("pci-0:1.1", &node);
        m.mgr.update_devices(&s.scan());
        assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"), "{:?}", sessions_view(&m));
        m.serial.release_open(&real);
        m.wait_state("COM0", "READY");
        let c0 = m.session("COM0");
        assert_eq!(s_of(&c0, "device_by_id").as_deref(), Some(by_path.as_str()));
        assert!(!m.load_state_now().bindings.contains_key("t:COM0"), "{}", m.state_text());
        let dev = m.serial.device(&real);
        assert_eq!(
            dev.open_attempts(),
            dev.open_count(),
            "在途開埠與 COM0 不得同時開同一實體裝置（嘗試 {}、成功 {}）",
            dev.open_attempts(),
            dev.open_count()
        );
    }

    /// Y12b（啟動時已插）：COM0 宣告 `/dev/…` 實體路徑，掃描器看到同一塊板的 by-id 與 by-path 連結 → COM0 接上。
    ///
    /// 暫存目錄無法在 `/dev` 下建立節點，因此連結指向 `/dev/null`（不是 tty；掃描器只做 canonicalize、不開檔，測試台的
    /// 序列埠也是替身），宣告值即其實體路徑 `/dev/null`。
    #[test]
    fn i420_y12b_dev_path_declaration_same_board_at_startup() {
        let s = ScanDirs::new();
        let node = Path::new("/dev/null");
        s.by_id_link("usb-A", node);
        s.by_path_link("pci-0:1.1", node);
        let m = ManagerRig::with_dirs(&yaml_declaring("/dev/null"), LoadedState::default(), s.dirs());
        let scan = s.scan();
        assert_eq!(scan.len(), 1, "{scan:?}");
        assert_eq!(scan[0].1.real_path, "/dev/null");
        plug_scanned(&m, &scan);
        start_scanned(&m, &scan);
        assert_declared_board_on_com0(&m, "/dev/null", "/dev/null");
    }

    /// Y12b（熱插）：同上，啟動時沒有裝置、之後插入。
    #[test]
    fn i420_y12b_dev_path_declaration_same_board_hotplug() {
        let s = ScanDirs::new();
        let m = ManagerRig::with_dirs(&yaml_declaring("/dev/null"), LoadedState::default(), s.dirs());
        start_scanned(&m, &s.scan());
        m.wait_state("COM0", "DETACHED");
        let node = Path::new("/dev/null");
        s.by_id_link("usb-A", node);
        s.by_path_link("pci-0:1.1", node);
        let scan = s.scan();
        plug_scanned(&m, &scan);
        m.mgr.update_devices(&scan);
        assert_declared_board_on_com0(&m, "/dev/null", "/dev/null");
    }

    /// Y12c（熱插）：COM0 以 by-path 宣告的板子接上後，再插入另一塊板 → 另一塊板取下一個 COM（動態偵測），COM0 不受
    /// 影響。
    #[test]
    fn i420_y12c_other_board_hotplug_gets_next_com() {
        let s = ScanDirs::new();
        let a = s.node("ttyUSB0");
        s.by_id_link("usb-A", &a);
        let by_path = s.by_path_link("pci-0:1.1", &a);
        let m = ManagerRig::with_dirs(&yaml_declaring(&by_path), LoadedState::default(), s.dirs());
        let scan = s.scan();
        plug_scanned(&m, &scan);
        start_scanned(&m, &scan);
        m.wait_state("COM0", "READY");
        let real_a = scan[0].1.real_path.clone();
        let b = s.node("ttyUSB1");
        let by_id_b = s.by_id_link("usb-B", &b);
        s.by_path_link("pci-0:1.2", &b);
        let scan = s.scan();
        plug_scanned(&m, &scan);
        m.mgr.update_devices(&scan);
        assert_eq!(wait_com(&m, &by_id_b), "COM1", "{:?}", sessions_view(&m));
        m.wait_state("COM1", "READY");
        assert_ne!(
            s_of(&session_at(&m, "COM1"), "profile_source").as_deref(),
            Some("yaml-target")
        );
        assert_eq!(m.state_of("COM0").as_deref(), Some("READY"));
        assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(by_path.as_str()));
        assert!(m.serial.open_attempts(&real_a) > 0);
        assert_eq!(m.mgr.counts().0, 2, "{:?}", sessions_view(&m));
    }

    /// Y12c（啟動時兩塊都已插）：COM0 以 by-path 宣告其中一塊 → 該板接 COM0，另一塊板取 COM1（rank 不得把宣告板的
    /// by-id 算成動態裝置而占掉 COM1）。
    #[test]
    fn i420_y12c_other_board_at_startup_gets_com1() {
        let s = ScanDirs::new();
        let a = s.node("ttyUSB0");
        s.by_id_link("usb-B-declared", &a);
        let by_path = s.by_path_link("pci-0:1.1", &a);
        let b = s.node("ttyUSB1");
        let by_id_b = s.by_id_link("usb-C-other", &b);
        s.by_path_link("pci-0:1.2", &b);
        let m = ManagerRig::with_dirs(&yaml_declaring(&by_path), LoadedState::default(), s.dirs());
        let scan = s.scan();
        assert_eq!(scan.len(), 2, "{scan:?}");
        plug_scanned(&m, &scan);
        start_scanned(&m, &scan);
        m.wait_state("COM0", "READY");
        assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(by_path.as_str()));
        assert_eq!(wait_com(&m, &by_id_b), "COM1", "{:?}", sessions_view(&m));
        assert_eq!(m.mgr.counts().0, 2, "{:?}", sessions_view(&m));
    }

    /// Y12c（集線器上不同的埠，帳密隔離）：COM0 以 by-path 宣告集線器的第 1 埠；另一塊板插在第 2 埠（by-path 不同、實體
    /// 路徑不同）→ 不是宣告的板，走動態偵測取 COM1，COM0 維持 DETACHED、不對它開埠。
    #[test]
    fn i420_y12c_board_on_other_hub_port_is_not_declared_board() {
        let s = ScanDirs::new();
        let declared = s.by_path.join("pci-0:1.1").display().to_string();
        let other = s.node("ttyUSB1");
        let by_id_other = s.by_id_link("usb-A", &other);
        s.by_path_link("pci-0:1.2", &other);
        let m = ManagerRig::with_dirs(&yaml_declaring(&declared), LoadedState::default(), s.dirs());
        let scan = s.scan();
        plug_scanned(&m, &scan);
        start_scanned(&m, &scan);
        assert_eq!(wait_com(&m, &by_id_other), "COM1", "{:?}", sessions_view(&m));
        assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"));
        assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(declared.as_str()));
        assert!(!m.load_state_now().bindings.contains_key("t:COM0"), "{}", m.state_text());
    }

    /// Y11 × Y12：兩個 YAML target 分別宣告同一塊板的 by-path（COM0）與 by-id（COM1）→ 既有的設定錯誤處理不變：只有一個
    /// target 取得這塊板（宣告值與掃描器保留的路徑相同的 COM1），另一個留在 DETACHED，不建立動態 session。
    #[test]
    fn i420_y12_two_targets_declaring_aliases_of_same_board() {
        let s = ScanDirs::new();
        let node = s.node("ttyUSB0");
        let by_id = s.by_id_link("usb-A", &node);
        let by_path = s.by_path_link("pci-0:1.1", &node);
        let yaml = manager_yaml(&[
            &format!("{{com: COM0, profile: t, act_no: 1, alias: one, device_by_id: '{by_path}'}}"),
            &format!("{{com: COM1, profile: t, act_no: 2, alias: two, device_by_id: '{by_id}'}}"),
        ]);
        let m = ManagerRig::with_dirs(&yaml, LoadedState::default(), s.dirs());
        let scan = s.scan();
        plug_scanned(&m, &scan);
        start_scanned(&m, &scan);
        m.wait_state("COM1", "READY");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"));
        assert_eq!(m.mgr.counts().0, 2, "{:?}", sessions_view(&m));
        assert!(m.load_state_now().bindings.is_empty(), "{}", m.state_text());
    }

    /// Y11 × Y12 × 別名晚出現：COM0 宣告 by-path、COM1 宣告同一塊板的 by-id；第一次掃描只看到 by-path（COM0 接上），之後
    /// by-id 連結出現 → 黏著名稱不讓位給另一個 YAML target（不在 target 之間轉手）：COM0 維持 READY、COM1 維持
    /// DETACHED，沒有重新開埠。
    #[test]
    fn i420_y12_late_alias_is_not_handed_between_yaml_targets() {
        let s = ScanDirs::new();
        let node = s.node("ttyUSB0");
        let by_path = s.by_path_link("pci-0:1.1", &node);
        let by_id = s.by_id.join("usb-A").display().to_string();
        let yaml = manager_yaml(&[
            &format!("{{com: COM0, profile: t, act_no: 1, alias: one, device_by_id: '{by_path}'}}"),
            &format!("{{com: COM1, profile: t, act_no: 2, alias: two, device_by_id: '{by_id}'}}"),
        ]);
        let m = ManagerRig::with_dirs(&yaml, LoadedState::default(), s.dirs());
        let first = s.scan();
        let real = first[0].1.real_path.clone();
        plug_scanned(&m, &first);
        start_scanned(&m, &first);
        m.wait_state("COM0", "READY");
        let opens = m.serial.device(&real).open_count();
        s.by_id_link("usb-A", &node);
        m.mgr.update_devices(&s.scan());
        // `update_devices` 先處理已排入的通知，之後才看裝置表。
        m.mgr.update_devices(&s.scan());
        assert_eq!(m.state_of("COM0").as_deref(), Some("READY"), "{:?}", sessions_view(&m));
        assert_eq!(m.state_of("COM1").as_deref(), Some("DETACHED"), "{:?}", sessions_view(&m));
        assert_eq!(m.serial.device(&real).open_count(), opens, "不得重新開埠");
        assert!(m.load_state_now().bindings.is_empty(), "{}", m.state_text());
    }

    /// Y12（`session bind` 綁到線上板的另一個路徑）：COM0 以 by-path 宣告的板子接上後，以 `session bind` 改綁到同一塊板
    /// 的 by-id 路徑 → 裝置改以新名稱出現，COM0 重新接上同一塊板，不因 manager 內部的改名而停在 DETACHED。
    #[test]
    fn i420_y12_session_bind_to_alias_of_online_board_reattaches() {
        let s = ScanDirs::new();
        let node = s.node("ttyUSB0");
        let by_id = s.by_id_link("usb-A", &node);
        let by_path = s.by_path_link("pci-0:1.1", &node);
        let m = ManagerRig::with_dirs(&yaml_declaring(&by_path), LoadedState::default(), s.dirs());
        let scan = s.scan();
        let real = scan[0].1.real_path.clone();
        plug_scanned(&m, &scan);
        start_scanned(&m, &scan);
        m.wait_state("COM0", "READY");
        let opens = m.serial.open_attempts(&real);
        let r = m.mgr.bind("COM0", &by_id).expect("bind 不應回 Err");
        assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}");
        wait_until("COM0 以新名稱重新開埠", || m.serial.open_attempts(&real) > opens);
        m.wait_state("COM0", "READY");
        assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(by_id.as_str()));
        assert_eq!(m.mgr.counts().0, 1, "{:?}", sessions_view(&m));
    }

    /// Y12：manager 內部以宣告值稱呼這塊板，`device.list`（`list_devices`）照舊列出掃描來源保留的名稱與實體路徑。
    #[test]
    fn i420_y12_device_list_keeps_scanner_name() {
        let s = ScanDirs::new();
        let node = s.node("ttyUSB0");
        let by_id = s.by_id_link("usb-A", &node);
        let by_path = s.by_path_link("pci-0:1.1", &node);
        let m = ManagerRig::with_dirs(&yaml_declaring(&by_path), LoadedState::default(), s.dirs());
        let scan = s.scan();
        plug_scanned(&m, &scan);
        start_scanned(&m, &scan);
        m.wait_state("COM0", "READY");
        let listed: Vec<(Option<String>, Option<String>)> = m
            .mgr
            .list_devices()
            .iter()
            .map(|d| (s_of(d, "by_id"), s_of(d, "real_path")))
            .collect();
        assert_eq!(listed, vec![(Some(by_id), Some(scan[0].1.real_path.clone()))]);
    }

    /// Y12d：state.json 有 0.5.2 寫下的 override，指向同一塊板的 by-id 路徑（YAML 宣告 by-path）→ 照宣告值接上，override
    /// 清掉；連續重啟兩次結果相同，且重啟時不再有 Y7 WARNING。
    #[test]
    fn i420_y12d_legacy_override_to_same_board_alias_is_cleared() {
        let s = ScanDirs::new();
        let node = s.node("ttyUSB0");
        let by_id = s.by_id_link("usb-A", &node);
        let by_path = s.by_path_link("pci-0:1.1", &node);
        let mut loaded = LoadedState::default();
        loaded.bindings.insert("t:COM0".into(), by_id.clone());
        let m = ManagerRig::with_dirs(&yaml_declaring(&by_path), loaded, s.dirs());
        let scan = s.scan();
        plug_scanned(&m, &scan);
        start_scanned(&m, &scan);
        m.wait_state("COM0", "READY");
        assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(by_path.as_str()));
        wait_until("override 清掉並落盤", || {
            !m.load_state_now().bindings.contains_key("t:COM0")
        });
        assert_eq!(m.mgr.counts().0, 1, "{:?}", sessions_view(&m));

        let r1 = restart_scanned(&m, &scan);
        r1.wait_state("COM0", "READY");
        let (state1, view1) = (r1.state_text(), sessions_view(&r1));
        assert!(!r1.load_state_now().bindings.contains_key("t:COM0"), "{state1}");
        assert_eq!(s_of(&r1.session("COM0"), "device_by_id").as_deref(), Some(by_path.as_str()));
        assert!(
            !r1.warnings().iter().any(|w| w.contains("--device-by-id")),
            "{:?}",
            r1.warnings()
        );
        let r2 = restart_scanned(&r1, &scan);
        r2.wait_state("COM0", "READY");
        assert_eq!(r2.state_text(), state1, "第二次重啟的 state.json 必須與第一次相同");
        assert_eq!(sessions_view(&r2), view1, "第二次重啟的 session 列表必須與第一次相同");
        assert!(
            !r2.warnings().iter().any(|w| w.contains("--device-by-id")),
            "{:?}",
            r2.warnings()
        );
    }

    /// Y12e：同 Y12d，但裝置不在線、無法判斷 → 沿用 override，Y7 的 WARNING 寫明「可能是同一塊板的另一個路徑」。
    #[test]
    fn i420_y12e_legacy_override_with_device_offline_is_kept_and_warned() {
        let s = ScanDirs::new();
        let by_id = s.by_id.join("usb-A").display().to_string();
        let by_path = s.by_path.join("pci-0:1.1").display().to_string();
        let mut loaded = LoadedState::default();
        loaded.bindings.insert("t:COM0".into(), by_id.clone());
        let m = ManagerRig::with_dirs(&yaml_declaring(&by_path), loaded, s.dirs());
        start_scanned(&m, &s.scan());
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(by_id.as_str()), "沿用 override");
        assert_eq!(
            m.load_state_now().bindings.get("t:COM0").map(String::as_str),
            Some(by_id.as_str()),
            "不得改寫 override：{}",
            m.state_text()
        );
        let hits: Vec<String> = m
            .warnings()
            .into_iter()
            .filter(|w| w.contains("--device-by-id"))
            .collect();
        assert_eq!(hits.len(), 1, "warnings={:?}", m.warnings());
        for needle in [
            "COM0",
            by_path.as_str(),
            by_id.as_str(),
            "可能是同一塊板的另一個路徑",
        ] {
            assert!(hits[0].contains(needle), "WARNING 缺少 {needle:?}：{}", hits[0]);
        }
    }

    /// Y7 的 WARNING（含還原命令 `--device-by-id`）。
    fn y7_hits(m: &ManagerRig) -> Vec<String> {
        m.warnings()
            .into_iter()
            .filter(|w| w.contains("--device-by-id"))
            .collect()
    }

    /// Y12d（daemon 啟動順序，審查 V053-a315d74-2）：manager 建構後緊接初次掃描與 `update_devices`
    /// （`ManagerDeps::defer_override_warnings_to_first_scan`）。state.json 的 0.5.2 override 指向同一塊板的 by-id、YAML
    /// 宣告 by-path，初次掃描兩者同在 → 從建構起就沒有 Y7 WARNING；照宣告值接上、override 清掉並另記清除通知；連續重啟
    /// 兩次結果相同。
    #[test]
    fn i420_y12d_first_boot_same_board_override_has_no_y7_warning() {
        let s = ScanDirs::new();
        let node = s.node("ttyUSB0");
        let by_id = s.by_id_link("usb-A", &node);
        let by_path = s.by_path_link("pci-0:1.1", &node);
        let mut loaded = LoadedState::default();
        loaded.bindings.insert("t:COM0".into(), by_id.clone());
        let m = ManagerRig::with_dirs_daemon_order(&yaml_declaring(&by_path), loaded, s.dirs());
        assert!(y7_hits(&m).is_empty(), "建構後、初次掃描前不得發 Y7：{:?}", m.warnings());
        let scan = s.scan();
        plug_scanned(&m, &scan);
        start_scanned(&m, &scan);
        m.wait_state("COM0", "READY");
        assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(by_path.as_str()));
        wait_until("override 清掉並落盤", || {
            !m.load_state_now().bindings.contains_key("t:COM0")
        });
        assert!(y7_hits(&m).is_empty(), "同一塊板的舊 override 不得發 Y7：{:?}", m.warnings());
        assert!(
            m.warnings()
                .iter()
                .any(|w| w.contains("已清掉 override") && w.contains(by_id.as_str())),
            "{:?}",
            m.warnings()
        );
        assert_eq!(m.mgr.counts().0, 1, "{:?}", sessions_view(&m));

        let r1 = restart_scanned(&m, &scan);
        r1.wait_state("COM0", "READY");
        let (state1, view1) = (r1.state_text(), sessions_view(&r1));
        assert!(!r1.load_state_now().bindings.contains_key("t:COM0"), "{state1}");
        assert!(y7_hits(&r1).is_empty(), "{:?}", r1.warnings());
        let r2 = restart_scanned(&r1, &scan);
        r2.wait_state("COM0", "READY");
        assert_eq!(r2.state_text(), state1, "第二次重啟的 state.json 必須與第一次相同");
        assert_eq!(sessions_view(&r2), view1, "第二次重啟的 session 列表必須與第一次相同");
        assert!(y7_hits(&r2).is_empty(), "{:?}", r2.warnings());
    }

    /// Y12e（daemon 啟動順序）：裝置不在線、初次掃描無法判斷 → 初次掃描後才發 Y7 WARNING（恰一筆，寫明「可能是同一塊板
    /// 的另一個路徑」），沿用 override；初次掃描前不發。
    #[test]
    fn i420_y12e_first_boot_offline_override_warns_after_first_scan() {
        let s = ScanDirs::new();
        let by_id = s.by_id.join("usb-A").display().to_string();
        let by_path = s.by_path.join("pci-0:1.1").display().to_string();
        let mut loaded = LoadedState::default();
        loaded.bindings.insert("t:COM0".into(), by_id.clone());
        let m = ManagerRig::with_dirs_daemon_order(&yaml_declaring(&by_path), loaded, s.dirs());
        assert!(y7_hits(&m).is_empty(), "建構後、初次掃描前不得發 Y7：{:?}", m.warnings());
        start_scanned(&m, &s.scan());
        let hits = y7_hits(&m);
        assert_eq!(hits.len(), 1, "warnings={:?}", m.warnings());
        for needle in [
            "COM0",
            "t:COM0",
            by_path.as_str(),
            by_id.as_str(),
            "可能是同一塊板的另一個路徑",
        ] {
            assert!(hits[0].contains(needle), "WARNING 缺少 {needle:?}：{}", hits[0]);
        }
        assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(by_id.as_str()), "沿用 override");
        assert_eq!(
            m.load_state_now().bindings.get("t:COM0").map(String::as_str),
            Some(by_id.as_str()),
            "不得改寫 override：{}",
            m.state_text()
        );
    }

    /// Y7（daemon 啟動順序）：override 指向在線的另一塊板（該板的名稱不含宣告值）→ 初次掃描後照發 Y7 WARNING（恰一筆，
    /// 含還原命令），沿用 override、接上該板；初次掃描前不發。
    #[test]
    fn i420_y7_first_boot_override_to_other_online_board_warns_after_first_scan() {
        let s = ScanDirs::new();
        let declared = s.by_id.join("usb-X").display().to_string();
        let node = s.node("ttyUSB1");
        let other = s.by_id_link("usb-B", &node);
        let mut loaded = LoadedState::default();
        loaded.bindings.insert("t:COM0".into(), other.clone());
        let m = ManagerRig::with_dirs_daemon_order(&yaml_declaring(&declared), loaded, s.dirs());
        assert!(y7_hits(&m).is_empty(), "建構後、初次掃描前不得發 Y7：{:?}", m.warnings());
        let scan = s.scan();
        plug_scanned(&m, &scan);
        start_scanned(&m, &scan);
        let hits = y7_hits(&m);
        assert_eq!(hits.len(), 1, "warnings={:?}", m.warnings());
        let restore = format!("serialwrap session bind --selector COM0 --device-by-id {declared}");
        for needle in ["t:COM0", declared.as_str(), other.as_str(), restore.as_str()] {
            assert!(hits[0].contains(needle), "WARNING 缺少 {needle:?}：{}", hits[0]);
        }
        m.wait_state("COM0", "READY");
        assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(other.as_str()), "沿用 override");
        assert_eq!(m.mgr.counts().0, 1, "{:?}", sessions_view(&m));
    }

    /// Y7（daemon 啟動順序）：target 有自己的 RELEASED 列（佔位 session，不做 Y12d 的改綁）→ 同一塊板在線也照發 Y7
    /// WARNING（初次掃描後、恰一筆），沿用 override、維持 RELEASED。
    #[test]
    fn i420_y7_first_boot_released_target_still_warns_after_first_scan() {
        let s = ScanDirs::new();
        let node = s.node("ttyUSB0");
        let by_id = s.by_id_link("usb-A", &node);
        let by_path = s.by_path_link("pci-0:1.1", &node);
        let mut loaded = LoadedState::default();
        loaded.bindings.insert("t:COM0".into(), by_id.clone());
        loaded.released.insert("t:COM0".into(), released_row(&by_id, "flash"));
        let m = ManagerRig::with_dirs_daemon_order(&yaml_declaring(&by_path), loaded, s.dirs());
        assert!(y7_hits(&m).is_empty(), "建構後、初次掃描前不得發 Y7：{:?}", m.warnings());
        let scan = s.scan();
        plug_scanned(&m, &scan);
        start_scanned(&m, &scan);
        let hits = y7_hits(&m);
        assert_eq!(hits.len(), 1, "warnings={:?}", m.warnings());
        assert!(hits[0].contains(by_path.as_str()) && hits[0].contains(by_id.as_str()), "{}", hits[0]);
        assert_eq!(s_of(&m.session("COM0"), "state").as_deref(), Some("RELEASED"), "{:?}", sessions_view(&m));
        assert_eq!(
            m.load_state_now().bindings.get("t:COM0").map(String::as_str),
            Some(by_id.as_str()),
            "不得改寫 override：{}",
            m.state_text()
        );
    }
}

// ─────────── H1～H8：別名晚出現時不做在線交接（rulings v053「issue 412、420（二）」）───────────
//
// 掃描結果直接以 `DeviceInfo` 組合，形狀與正式 POSIX 掃描器相同：先掃 by-id 目錄，同一塊板兩種連結都在時保留 by-id、
// by-path 放進 `aliases`；只有 by-path 時保留 by-path。直接呼叫 `update_devices` 即一次完整掃描（daemon 的初次掃描與
// watcher 每一輪的結果都經此入口）。

/// COM0 宣告的 by-path（真實裝置宣告）。
const DECL_P: &str = "/s/by-path/pci-0:1.1";
/// 宣告板（by-id `A`、by-path `DECL_P`）的實體路徑。
const REAL_A: &str = "/dev/ttyUSB0";
/// 其他板的實體路徑。
const REAL_B: &str = "/dev/ttyUSB1";
const REAL_C: &str = "/dev/ttyUSB2";
/// H5：動態 session 已持有該板之後才出現宣告名稱時，WARNING 必須寫明的句子。
const H5_PHRASE: &str = "拔插或重啟 daemon 後會回到宣告的 COM";

/// YAML target `t:COM0` 宣告 by-path `DECL_P`。
fn yaml_p() -> String {
    manager_yaml(&["{com: COM0, profile: t, act_no: 1, alias: lab, device_by_id: '/s/by-path/pci-0:1.1'}"])
}

/// 一塊板的掃描結果：掃描來源保留的名稱 `by_id`、去重時略過的連結 `aliases`、實體路徑 `real`。
fn board(by_id: &str, aliases: &[&str], real: &str) -> (String, DeviceInfo) {
    (
        by_id.to_string(),
        DeviceInfo {
            by_id: by_id.to_string(),
            real_path: real.to_string(),
            aliases: aliases.iter().map(|a| a.to_string()).collect(),
        },
    )
}

/// 登錄停在 shell prompt 的實體裝置替身（掃描結果由測試自行組合，不放進 rig 的快照）。
fn shell_device(m: &ManagerRig, real: &str) -> sw_pal::fakes::serial::FakeDevice {
    let dev = m.serial.add_device(real);
    install_shell_replies(&dev);
    keep_prompt(&dev);
    dev
}

/// daemon 的啟動順序：rank（含別名）→ 初次掃描（`update_devices`）→ `bootstrap_attach`。
fn start_with(m: &ManagerRig, scan: &[(String, DeviceInfo)]) {
    m.mgr.prepare_dynamic_rank_devices(scan);
    m.mgr.update_devices(scan);
    m.mgr.bootstrap_attach();
}

/// 停止目前 manager 後以同一 state.json 重啟，並以 `scan` 走 daemon 的啟動順序。
fn restart_with(m: &ManagerRig, scan: &[(String, DeviceInfo)]) -> ManagerRig {
    m.mgr.begin_shutdown();
    let _ = m.mgr.shutdown(Duration::from_secs(2));
    let r = m.restart();
    start_with(&r, scan);
    r
}

/// 含 H5 句子的 WARNING。
fn h5_hits(m: &ManagerRig) -> Vec<String> {
    m.warnings().into_iter().filter(|w| w.contains(H5_PHRASE)).collect()
}

/// RPC 回應（`Err` 時 panic）。
fn ok_reply(r: Result<PyDict, sw_proto::pycompat::PyErr>) -> PyDict {
    r.unwrap_or_else(|e| panic!("RPC 不應回 Err：{e:?}"))
}

/// 動態 COM1 以 by-id `A` 接上宣告板並 READY（宣告名稱 `DECL_P` 尚未出現）。未知裝置在有離線宣告 target 時要等
/// 名稱連續兩次掃描相同（H1），所以掃兩次。回傳板子的實體裝置替身。
fn dynamic_com1_on_declared_board(m: &ManagerRig) -> sw_pal::fakes::serial::FakeDevice {
    let dev = shell_device(m, REAL_A);
    start_with(m, &[]);
    m.wait_state("COM0", "DETACHED");
    m.mgr.update_devices(&[board(A, &[], REAL_A)]);
    m.mgr.update_devices(&[board(A, &[], REAL_A)]);
    assert_eq!(wait_com(m, A), "COM1", "{:?}", sessions_view(m));
    m.wait_state("COM1", "READY");
    dev
}

/// H1：by-id 先出現、下一次掃描才有 by-path（COM0 宣告 by-path）→ 第一次掃描不走動態偵測（不起 attach worker），
/// 第二次掃描看到宣告名稱即回 COM0；整個過程沒有動態 session 出現過，實體裝置只開一次。
#[test]
fn i420_h1_by_id_first_then_late_by_path_goes_straight_to_declared_com() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    shell_device(&m, REAL_A);
    start_with(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    let workers = m.mgr.spawned_worker_count();
    m.mgr.update_devices(&[board(A, &[], REAL_A)]);
    assert_eq!(
        m.mgr.spawned_worker_count(),
        workers,
        "存在離線的宣告 target 時，未知裝置第一次掃描不得開始 attach：{:?}",
        sessions_view(&m)
    );
    m.mgr.update_devices(&[board(A, &[DECL_P], REAL_A)]);
    m.wait_state("COM0", "READY");
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(DECL_P));
    assert_eq!(m.mgr.counts().0, 1, "不得出現動態 session：{:?}", sessions_view(&m));
    assert_eq!(m.serial.open_attempts(REAL_A), 1, "實體裝置只開一次");
    assert!(!m.load_state_now().bindings.contains_key("t:COM0"), "{}", m.state_text());
    assert!(m.warnings().is_empty(), "{:?}", m.warnings());
}

/// H1（反向）：by-path 先出現（掃描來源保留 by-path）、下一次掃描 by-id 也出現（保留 by-id、by-path 進別名）→ 第一次
/// 掃描就回 COM0，之後不換手、不重新開埠。
#[test]
fn i420_h1_by_path_first_then_by_id_stays_on_declared_com() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    shell_device(&m, REAL_A);
    start_with(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    m.mgr.update_devices(&[board(DECL_P, &[], REAL_A)]);
    m.wait_state("COM0", "READY");
    m.mgr.update_devices(&[board(A, &[DECL_P], REAL_A)]);
    m.mgr.update_devices(&[board(A, &[DECL_P], REAL_A)]);
    assert_eq!(m.state_of("COM0").as_deref(), Some("READY"), "{:?}", sessions_view(&m));
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(DECL_P));
    assert_eq!(m.mgr.counts().0, 1, "{:?}", sessions_view(&m));
    assert_eq!(m.serial.open_attempts(REAL_A), 1, "實體裝置只開一次");
    assert!(m.warnings().is_empty(), "{:?}", m.warnings());
}

/// H1（daemon 啟動）：板子已插著、連結已齊全 → 初次掃描就回 COM0，不需要再等任何一次掃描。
#[test]
fn i420_h1_startup_with_complete_links_attaches_on_first_scan() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    shell_device(&m, REAL_A);
    start_with(&m, &[board(A, &[DECL_P], REAL_A)]);
    m.wait_state("COM0", "READY");
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(DECL_P));
    assert_eq!(m.mgr.counts().0, 1, "{:?}", sessions_view(&m));
    assert_eq!(m.serial.open_attempts(REAL_A), 1);
}

/// H1（daemon 啟動）：啟動時插著的是另一塊板、COM0 的宣告板不在 → 初次掃描後先不 attach（`bootstrap_attach` 也不起
/// worker），下一次掃描（watcher 第一輪）名稱相同即走動態偵測取 COM1：最多比現在多等一次掃描。
#[test]
fn i420_h1_startup_unknown_board_waits_exactly_one_more_scan() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    shell_device(&m, REAL_B);
    let workers = m.mgr.spawned_worker_count();
    start_with(&m, &[board(B, &[], REAL_B)]);
    assert_eq!(
        m.mgr.spawned_worker_count(),
        workers,
        "初次掃描後不得開始 attach：{:?}",
        sessions_view(&m)
    );
    m.mgr.update_devices(&[board(B, &[], REAL_B)]);
    assert_eq!(wait_com(&m, B), "COM1", "{:?}", sessions_view(&m));
    m.wait_state("COM1", "READY");
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(DECL_P));
    assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"));
}

/// H2：沒有離線的真實宣告 target（只有模板，或 YAML target 已在線）→ 未知裝置第一次掃描就開始 attach（以掃描次數
/// 斷言：只掃一次），不增加延遲。
#[test]
fn i420_h2_no_offline_declared_target_attaches_on_first_scan() {
    // 只有模板。
    let m = ManagerRig::templates_only();
    shell_device(&m, REAL_B);
    start_with(&m, &[]);
    let workers = m.mgr.spawned_worker_count();
    m.mgr.update_devices(&[board(B, &[], REAL_B)]);
    assert!(
        m.mgr.spawned_worker_count() > workers,
        "第一次掃描就要開始 attach：{:?}",
        sessions_view(&m)
    );
    assert_eq!(wait_com(&m, B), "COM0", "{:?}", sessions_view(&m));

    // YAML target 已在線（宣告 usb-A 的 COM0 READY）時插入另一塊板。
    let m = ManagerRig::with(&yaml_a(), LoadedState::default(), None);
    shell_device(&m, REAL_A);
    shell_device(&m, REAL_B);
    start_with(&m, &[board(A, &[], REAL_A)]);
    m.wait_state("COM0", "READY");
    let workers = m.mgr.spawned_worker_count();
    m.mgr.update_devices(&[board(A, &[], REAL_A), board(B, &[], REAL_B)]);
    assert!(
        m.mgr.spawned_worker_count() > workers,
        "第一次掃描就要開始 attach：{:?}",
        sessions_view(&m)
    );
    assert_eq!(wait_com(&m, B), "COM1", "{:?}", sessions_view(&m));
}

/// H3：等待期間名稱集合每次掃描都改變 → 自第一次看到起最多等 3 秒（假時鐘），之後以當時的名稱集合處理（走動態偵測）。
#[test]
fn i420_h3_names_changing_every_scan_are_processed_after_three_seconds() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    shell_device(&m, REAL_B);
    start_with(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    let workers = m.mgr.spawned_worker_count();
    let names: [&[&str]; 4] = [
        &[],
        &["/s/by-path/pci-0:2.1"],
        &["/s/by-id/usb-B-if01", "/s/by-path/pci-0:2.1"],
        &["/s/by-id/usb-B-if01", "/s/by-id/usb-B-if02", "/s/by-path/pci-0:2.1"],
    ];
    for (second, aliases) in names.iter().take(3).enumerate() {
        m.mgr.update_devices(&[board(B, aliases, REAL_B)]);
        assert_eq!(
            m.mgr.spawned_worker_count(),
            workers,
            "第一次看到後第 {second} 秒，名稱仍在變，不得開始 attach：{:?}",
            sessions_view(&m)
        );
        m.clock.advance(Duration::from_secs(1));
    }
    m.mgr.update_devices(&[board(B, names[3], REAL_B)]);
    assert!(
        m.mgr.spawned_worker_count() > workers,
        "第一次看到後滿 3 秒，要以當時的名稱集合處理：{:?}",
        sessions_view(&m)
    );
    assert_eq!(wait_com(&m, B), "COM1", "{:?}", sessions_view(&m));
    assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"));
}

/// H4：等待期間裝置消失 → 丟棄等待，不建立 session、不開埠、不留紀錄；再出現時重新計算（重新出現的第一次掃描仍等待）。
#[test]
fn i420_h4_board_removed_while_waiting_is_forgotten() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    shell_device(&m, REAL_B);
    start_with(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    let workers = m.mgr.spawned_worker_count();
    m.mgr.update_devices(&[board(B, &[], REAL_B)]);
    m.mgr.update_devices(&[]);
    m.mgr.update_devices(&[]);
    assert_eq!(m.mgr.spawned_worker_count(), workers, "{:?}", sessions_view(&m));
    assert_eq!(m.mgr.counts().0, 1, "不得建立 session：{:?}", sessions_view(&m));
    assert_eq!(m.serial.open_attempts(REAL_B), 0, "不得開埠");
    m.mgr.update_devices(&[board(B, &[], REAL_B)]);
    assert_eq!(
        m.mgr.spawned_worker_count(),
        workers,
        "再出現時重新計算：第一次掃描仍要等待：{:?}",
        sessions_view(&m)
    );
    m.mgr.update_devices(&[board(B, &[], REAL_B)]);
    assert_eq!(wait_com(&m, B), "COM1", "{:?}", sessions_view(&m));
}

/// H4：等待期間插入第二塊板 → 兩塊各自計算：第一塊的名稱連續兩次掃描相同即處理，第二塊從自己第一次出現起重新計算。
#[test]
fn i420_h4_second_board_while_waiting_is_counted_separately() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    shell_device(&m, REAL_B);
    shell_device(&m, REAL_C);
    start_with(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    m.mgr.update_devices(&[board(B, &[], REAL_B)]);
    m.mgr.update_devices(&[board(B, &[], REAL_B), board(C, &[], REAL_C)]);
    assert_eq!(wait_com(&m, B), "COM1", "{:?}", sessions_view(&m));
    m.wait_state("COM1", "READY");
    assert_eq!(m.serial.open_attempts(REAL_C), 0, "第二塊板第一次出現，仍在等待");
    assert!(!m.com_by_id().contains_key(C), "{:?}", sessions_view(&m));
    m.mgr.update_devices(&[board(B, &[], REAL_B), board(C, &[], REAL_C)]);
    assert_eq!(wait_com(&m, C), "COM2", "{:?}", sessions_view(&m));
}

/// H5：動態 COM1 已 READY、命令執行中，之後才出現宣告名稱 → 不交接、不中斷：COM1 維持 READY、不重新開埠、命令照常
/// 完成，COM0 維持 DETACHED；只記一筆 WARNING（寫明 COM1、COM0 與拔插或重啟後會回到宣告的 COM）。之後拔插（兩種連結
/// 同時出現）回 COM0。
#[test]
fn i420_h5_late_alias_keeps_ready_dynamic_session_and_warns_once() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    let dev = dynamic_com1_on_declared_board(&m);
    let (opens, closes) = (dev.open_count(), dev.close_count());
    let sid1 = m.mgr.resolve("COM1").expect("COM1");
    let tx_before = dev.tx_len();
    let submitted = ok_reply(m.mgr.route(
        &sid1,
        SessionRequest::Submit(agent_submit("h5-hold")),
        RPC,
    ));
    let cmd_id = s_of(&submitted, "cmd_id").unwrap_or_else(|| panic!("{submitted:?}"));
    wait_until("命令已送出", || {
        String::from_utf8_lossy(&dev.tx_since(tx_before)).contains("h5-hold")
    });

    for _ in 0..3 {
        m.mgr.update_devices(&[board(A, &[DECL_P], REAL_A)]);
    }
    let hits = h5_hits(&m);
    assert_eq!(hits.len(), 1, "同一組（板、target）只記一筆：{:?}", m.warnings());
    for needle in ["COM1", "COM0", DECL_P] {
        assert!(hits[0].contains(needle), "WARNING 缺少 {needle:?}：{}", hits[0]);
    }
    // 經 actor 請求通道查詢（與 detach 同一條 control lane），之前送出的事件都已處理。
    assert_eq!(m.state_of("COM1").as_deref(), Some("READY"), "{:?}", sessions_view(&m));
    assert_eq!((dev.open_count(), dev.close_count()), (opens, closes), "不得重新開埠或關閉");
    assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"));

    dev.push_rx(b"h5-hold\r\nout\r\nroot@t:/# ");
    wait_until("命令照常完成", || {
        m.reg.get(&cmd_id).and_then(|c| s_of(&c, "status")).as_deref() == Some("done")
    });

    m.mgr.update_devices(&[]);
    m.wait_state("COM1", "DETACHED");
    m.mgr.update_devices(&[board(A, &[DECL_P], REAL_A)]);
    m.wait_state("COM0", "READY");
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(DECL_P));
    assert_eq!(m.state_of("COM1").as_deref(), Some("DETACHED"));
    assert!(!m.load_state_now().bindings.contains_key("t:COM0"), "{}", m.state_text());
}

/// H5：拔插後 by-id 又先出現（動態 COM1 綁著的名稱）、下一次掃描才有 by-path → 板子不先回 COM1，直接回宣告的 COM0
/// （拔插後回到宣告的 COM 不因連結順序失效），實體裝置只再開一次。
#[test]
fn i420_h5_replug_with_by_id_first_still_returns_to_declared_com() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    let dev = dynamic_com1_on_declared_board(&m);
    m.mgr.update_devices(&[board(A, &[DECL_P], REAL_A)]);
    assert_eq!(h5_hits(&m).len(), 1, "{:?}", m.warnings());
    m.mgr.update_devices(&[]);
    m.wait_state("COM1", "DETACHED");
    let attempts = dev.open_attempts();
    m.mgr.update_devices(&[board(A, &[], REAL_A)]);
    m.mgr.update_devices(&[board(A, &[DECL_P], REAL_A)]);
    m.wait_state("COM0", "READY");
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(DECL_P));
    assert_eq!(m.state_of("COM1").as_deref(), Some("DETACHED"));
    assert_eq!(dev.open_attempts(), attempts + 1, "拔插後只由 COM0 開一次");
}

/// H6：宣告的 target 本身以舊 override（同一塊板的 by-id）在線，宣告名稱（by-path）晚出現 → 不重新開埠、override
/// 保留；重啟後照宣告值接上並清掉 override。
#[test]
fn i420_h6_late_declared_name_on_legacy_override_does_not_reopen() {
    let mut loaded = LoadedState::default();
    loaded.bindings.insert("t:COM0".into(), A.into());
    let m = ManagerRig::with(&yaml_p(), loaded, None);
    let dev = shell_device(&m, REAL_A);
    start_with(&m, &[board(A, &[], REAL_A)]);
    m.wait_state("COM0", "READY");
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(A));
    let (opens, closes) = (dev.open_count(), dev.close_count());
    m.mgr.update_devices(&[board(A, &[DECL_P], REAL_A)]);
    m.mgr.update_devices(&[board(A, &[DECL_P], REAL_A)]);
    // 經 actor 請求通道查詢，之前送出的事件都已處理。
    assert_eq!(m.state_of("COM0").as_deref(), Some("READY"), "{:?}", sessions_view(&m));
    assert_eq!((dev.open_count(), dev.close_count()), (opens, closes), "不得重新開埠");
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(A));
    assert_eq!(
        m.load_state_now().bindings.get("t:COM0").map(String::as_str),
        Some(A),
        "在線期間 override 保留：{}",
        m.state_text()
    );

    let r = restart_with(&m, &[board(A, &[DECL_P], REAL_A)]);
    r.wait_state("COM0", "READY");
    assert_eq!(s_of(&r.session("COM0"), "device_by_id").as_deref(), Some(DECL_P));
    wait_until("重啟後 override 清掉並落盤", || {
        !r.load_state_now().bindings.contains_key("t:COM0")
    });
    assert_eq!(r.mgr.counts().0, 1, "{:?}", sessions_view(&r));
}

/// H6（下次 attach）：同上，之後拔除時舊 bridge 的關閉停在暫停點（session 仍在收尾），期間板子帶著宣告名稱插回 →
/// 照宣告值改綁可能被拒，但板子不得停在未接上：關閉完成後 COM0 仍接上同一塊板、只有一個 reader；重啟後照宣告值接上、
/// override 清掉。
#[test]
fn i420_h6_replug_while_old_bridge_closes_still_attaches() {
    let mut loaded = LoadedState::default();
    loaded.bindings.insert("t:COM0".into(), A.into());
    let m = ManagerRig::with(&yaml_p(), loaded, None);
    let dev = shell_device(&m, REAL_A);
    start_with(&m, &[board(A, &[], REAL_A)]);
    m.wait_state("COM0", "READY");
    m.mgr.update_devices(&[board(A, &[DECL_P], REAL_A)]);
    dev.pause_next_close();
    m.mgr.update_devices(&[]);
    assert!(dev.wait_paused(Duration::from_secs(10)), "{:?}", sessions_view(&m));
    m.mgr.update_devices(&[board(A, &[DECL_P], REAL_A)]);
    dev.release_pause();
    m.wait_state("COM0", "READY");
    assert_eq!(m.mgr.counts().0, 1, "{:?}", sessions_view(&m));
    assert_eq!(dev.open_attempts(), dev.open_count(), "同一實體裝置只有一個 reader");

    let r = restart_with(&m, &[board(A, &[DECL_P], REAL_A)]);
    r.wait_state("COM0", "READY");
    assert_eq!(s_of(&r.session("COM0"), "device_by_id").as_deref(), Some(DECL_P));
    wait_until("重啟後 override 清掉並落盤", || {
        !r.load_state_now().bindings.contains_key("t:COM0")
    });
}

/// H7（審查 V053-f25ba68-2 的原情境）：COM0 宣告 `/dev/absent`；板子同時有 by-id `A` 與 by-path `DECL_P`，由動態 COM1
/// 持有且 READY。`session bind COM0` 指定正式名稱或別名都回 `DEVICE_ALREADY_BOUND`，沒有任何副作用：COM1 維持 READY、
/// 不重新開埠，COM0 的綁定與 state.json 不變。
#[test]
fn i420_h7_alias_bind_to_board_held_by_other_session_is_already_bound() {
    let yaml = manager_yaml(&["{com: COM0, profile: t, act_no: 1, alias: lab, device_by_id: /dev/absent}"]);
    let m = ManagerRig::with(&yaml, LoadedState::default(), None);
    let dev = shell_device(&m, REAL_A);
    start_with(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    m.mgr.update_devices(&[board(A, &[DECL_P], REAL_A)]);
    m.mgr.update_devices(&[board(A, &[DECL_P], REAL_A)]);
    assert_eq!(wait_com(&m, A), "COM1", "{:?}", sessions_view(&m));
    m.wait_state("COM1", "READY");
    let sid1 = m.mgr.resolve("COM1").expect("COM1");
    let (opens, closes) = (dev.open_count(), dev.close_count());
    let bindings_before = m.load_state_now().bindings;

    for name in [A, DECL_P] {
        let r = ok_reply(m.mgr.bind("COM0", name));
        assert_eq!(r.get("ok"), Some(&PyValue::Bool(false)), "bind {name}：{r:?}");
        assert_eq!(s_of(&r, "error_code").as_deref(), Some("DEVICE_ALREADY_BOUND"), "bind {name}：{r:?}");
        assert_eq!(s_of(&r, "session_id").as_deref(), Some(sid1.as_str()), "bind {name}：{r:?}");
    }
    // 經 actor 請求通道查詢，之前送出的事件都已處理。
    assert_eq!(m.state_of("COM1").as_deref(), Some("READY"), "{:?}", sessions_view(&m));
    assert_eq!((dev.open_count(), dev.close_count()), (opens, closes), "COM1 不得被中斷");
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some("/dev/absent"));
    assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"));
    assert_eq!(m.load_state_now().bindings, bindings_before, "binding 不得改變：{}", m.state_text());
    assert!(!m.load_state_now().bindings.contains_key("t:COM0"), "{}", m.state_text());
}

/// H8：動態 COM1 持有宣告板之後，宣告名稱出現、另一塊板插入又拔除、COM0 嘗試以別名改綁（被拒）、再掃描數次 → 任何
/// 自動流程都不得停止、撤銷或改綁在線的 COM1：COM1 一直 READY，該板沒有關閉或重新開埠。
#[test]
fn i420_h8_no_automatic_path_stops_online_session() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    let dev = dynamic_com1_on_declared_board(&m);
    shell_device(&m, REAL_B);
    let (opens, closes) = (dev.open_count(), dev.close_count());
    let with_alias = board(A, &[DECL_P], REAL_A);
    m.mgr.update_devices(&[with_alias.clone()]);
    m.mgr.update_devices(&[with_alias.clone(), board(B, &[], REAL_B)]);
    m.mgr.update_devices(&[with_alias.clone(), board(B, &[], REAL_B)]);
    assert_eq!(wait_com(&m, B), "COM2", "{:?}", sessions_view(&m));
    m.mgr.update_devices(&[with_alias.clone()]);
    let r = ok_reply(m.mgr.bind("COM0", DECL_P));
    assert_eq!(s_of(&r, "error_code").as_deref(), Some("DEVICE_ALREADY_BOUND"), "{r:?}");
    m.mgr.update_devices(&[with_alias.clone()]);
    m.mgr.update_devices(&[with_alias]);
    // 經 actor 請求通道查詢，之前送出的事件都已處理。
    assert_eq!(m.state_of("COM1").as_deref(), Some("READY"), "{:?}", sessions_view(&m));
    assert_eq!(s_of(&m.session("COM1"), "device_by_id").as_deref(), Some(A));
    assert_eq!((dev.open_count(), dev.close_count()), (opens, closes), "COM1 不得被中斷");
    assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"));
    assert_eq!(h5_hits(&m).len(), 1, "{:?}", m.warnings());
}

// ───────────────────────────── Windows：COM 名稱宣告 ─────────────────────────────

/// SERIALCOMM 登錄替身：只回傳固定的 `(值名稱, COM 名稱)`。
struct SerialCommView(Vec<(String, String)>);

impl RegistryView for SerialCommView {
    fn enum_values(&self, key: &str) -> PalResult<Vec<(String, String)>> {
        Ok(if key == SERIALCOMM_KEY { self.0.clone() } else { Vec::new() })
    }
    fn enum_subkeys(&self, _key: &str) -> PalResult<Vec<String>> {
        Ok(Vec::new())
    }
    fn query_string(&self, _key: &str, _name: &str) -> PalResult<Option<String>> {
        Ok(None)
    }
}

/// Windows：YAML target 以 `device_by_id: COM3` 宣告（Windows 裝置來源的 by-id 是 COM 名稱）；COM3 不在、只插 COM5
/// → COM5 不得占用 COM0，取下一個空 COM；COM3 插回仍是 COM0。
#[test]
fn i420_windows_com_declaration_is_not_taken() {
    let yaml = manager_yaml(&["{com: COM0, profile: t, act_no: 1, alias: lab, device_by_id: COM3}"]);
    let m = ManagerRig::with(&yaml, LoadedState::default(), None);
    let scan = |ports: &[&str]| -> Vec<(String, DeviceInfo)> {
        let view = SerialCommView(
            ports
                .iter()
                .enumerate()
                .map(|(i, p)| (format!(r"\Device\Serial{i}"), p.to_string()))
                .collect(),
        );
        let clock: Arc<dyn sw_pal::traits::Clock> = FakeClock::new();
        WindowsDeviceSource::new(Box::new(view), clock, HashSet::new(), None)
            .scan()
            .expect("SERIALCOMM 掃描")
    };
    for (by_id, info) in scan(&["COM5"]) {
        plug_shell(&m, &by_id, &info.real_path);
    }
    m.mgr.update_devices(&scan(&["COM5"]));
    assert_eq!(wait_com(&m, "COM5"), "COM1", "{:?}", sessions_view(&m));
    assert_eq!(s_of(&session_at(&m, "COM0"), "device_by_id").as_deref(), Some("COM3"));
    for (by_id, info) in scan(&["COM3"]) {
        plug_shell(&m, &by_id, &info.real_path);
    }
    m.mgr.update_devices(&scan(&["COM3", "COM5"]));
    wait_until("COM3 回到 COM0 READY", || {
        m.com_by_id().get("COM3").map(String::as_str) == Some("COM0")
            && m.state_of("COM0").as_deref() == Some("READY")
    });
}

