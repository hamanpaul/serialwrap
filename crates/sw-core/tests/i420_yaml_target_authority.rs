//! issue 412、420：YAML `targets` 的裝置宣告是 COM 的權威（rulings v053「issue 412、420」表 Y1～Y11）。
//!
//! 測試台的 by-id／by-path 目錄為 `/s/by-id`、`/s/by-path`，所以 `/s/by-id/usb-*` 是真實裝置宣告；
//! `placeholder` 是佔位值。每列的情況與規則見各測試的說明。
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

