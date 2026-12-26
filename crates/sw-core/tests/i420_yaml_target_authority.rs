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
use sw_pal::fakes::serial::FakeWriteStep;
use sw_pal::traits::{
    DeviceInfo, DeviceSource, HolderReport, HolderScanStatus, OpenError, PalError, PalResult, WatcherEvent,
};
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
    timed_scan(&m, &snap);
}

/// 模擬原本一秒一次的掃描。J11 改用時間，案例斷言維持原樣。
fn timed_scan(m: &ManagerRig, snapshot: &[(String, DeviceInfo)]) {
    m.clock.advance(Duration::from_secs(1));
    m.mgr.update_devices(snapshot);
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

/// 重啟時把牆鐘固定回測試台的起始值。假時鐘在登入等待期間會自行以 10 ms 推進，幅度取決於執行緒先後；YAML alias 的
/// `updated_at` 於啟動時寫入，不固定就無法逐字比對各次啟動的 state.json。
const RESTART_WALL_US: i64 = 0;

/// 停止目前 manager 後以同一 state.json 重啟並 attach 快照中的裝置。
fn restart(m: &ManagerRig) -> ManagerRig {
    m.mgr.begin_shutdown();
    let _ = m.mgr.shutdown(Duration::from_secs(2));
    m.clock.set_wall_us(RESTART_WALL_US);
    let r = m.restart();
    r.mgr.prepare_dynamic_rank(&r.device_keys());
    timed_scan(&r, &r.snapshot());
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
    timed_scan(&m, &m.snapshot());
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
    // H1：有離線、以真實裝置宣告的 YAML target 時，未知裝置等名稱連續兩次掃描相同才處理。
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
    timed_scan(&m, &m.snapshot());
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
    timed_scan(&m, &m.snapshot());
    m.mgr.bootstrap_attach();
    // H1：有離線、以真實裝置宣告的 YAML target 時，未知裝置等名稱連續兩次掃描相同才處理。
    timed_scan(&m, &m.snapshot());
    assert_eq!(wait_com(&m, B), "COM1", "啟動時的 usb-B 不得占用 COM0：{:?}", sessions_view(&m));
    plug_shell(&m, A, "/dev/ttyA");
    timed_scan(&m, &m.snapshot());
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
    timed_scan(&m, &m.snapshot());
    // H1：有離線、以真實裝置宣告的 YAML target 時，未知裝置等名稱連續兩次掃描相同才處理。
    timed_scan(&m, &m.snapshot());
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
    timed_scan(&m, &m.snapshot());
    assert_eq!(wait_com(&m, D), "COM1");
    m.wait_state("COM1", "READY");
    only(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    m.wait_state("COM1", "DETACHED");
    plug_shell(&m, N, "/dev/ttyN");
    only(&m, &[N]);
    // H1：有離線、以真實裝置宣告的 YAML target 時，未知裝置等名稱連續兩次掃描相同才處理。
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
    timed_scan(&m, &m.snapshot());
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
    timed_scan(&m, &m.snapshot());
    // H1：有離線、以真實裝置宣告的 YAML target 時，未知裝置等名稱連續兩次掃描相同才處理。
    timed_scan(&m, &m.snapshot());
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
    timed_scan(&m, &m.snapshot());
    assert_eq!(wait_com(&m, N), "COM1", "{:?}", sessions_view(&m));
    assert_eq!(s_of(&session_at(&m, "COM0"), "device_by_id").as_deref(), Some(C));
}

/// Y6（佔位宣告、自動綁定之後）：佔位 target 自動綁到 usb-N 後拔掉，再插入 usb-N2 → 不再改綁，usb-N2 走動態偵測；
/// usb-N 插回仍是 COM0。
#[test]
fn i420_y6_auto_bound_placeholder_target_keeps_its_board() {
    let m = ManagerRig::with(&yaml_placeholder(), LoadedState::default(), None);
    plug_shell(&m, N, "/dev/ttyN");
    timed_scan(&m, &m.snapshot());
    assert_eq!(wait_com(&m, N), "COM0");
    m.wait_state("COM0", "READY");
    only(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    plug_shell(&m, N2, "/dev/ttyN2");
    only(&m, &[N2]);
    assert_eq!(wait_com(&m, N2), "COM1", "{:?}", sessions_view(&m));
    assert_eq!(s_of(&session_at(&m, "COM0"), "device_by_id").as_deref(), Some(N));
    timed_scan(&m, &m.snapshot());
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
    timed_scan(&m, &m.snapshot());
    assert_eq!(wait_com(&m, D), "COM1");
    only(&m, &[D]);
    m.wait_state("COM0", "DETACHED");
    plug_shell(&m, N, "/dev/ttyN");
    only(&m, &[D, N]);
    // H1：有離線、以真實裝置宣告的 YAML target 時，未知裝置等名稱連續兩次掃描相同才處理。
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
    timed_scan(&m, &m.snapshot());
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
    timed_scan(&m, &m.snapshot());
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
        m.clock.set_wall_us(RESTART_WALL_US);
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
        // H1：有離線、以真實裝置宣告的 YAML target 時，未知裝置等名稱連續兩次掃描相同才處理。
        timed_scan(&m, &scan);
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
            usb: None,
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
    m.clock.set_wall_us(RESTART_WALL_US);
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
    timed_scan(&m, &[board(A, &[], REAL_A)]);
    timed_scan(&m, &[board(A, &[], REAL_A)]);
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
    timed_scan(&m, &[board(A, &[], REAL_A)]);
    assert_eq!(
        m.mgr.spawned_worker_count(),
        workers,
        "存在離線的宣告 target 時，未知裝置第一次掃描不得開始 attach：{:?}",
        sessions_view(&m)
    );
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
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
    timed_scan(&m, &[board(DECL_P, &[], REAL_A)]);
    m.wait_state("COM0", "READY");
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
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
    timed_scan(&m, &[board(B, &[], REAL_B)]);
    assert_eq!(wait_com(&m, B), "COM1", "{:?}", sessions_view(&m));
    m.wait_state("COM1", "READY");
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(DECL_P));
    assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"));
}

/// H1（手動路徑）：未知裝置等待名稱穩定期間，`session bind` 把它綁給 COM0 → 不等下一次掃描即接上；之後的掃描不再
/// 開第二次、不另建動態 session。
#[test]
fn i420_h1_session_bind_to_waiting_board_attaches_without_waiting() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    shell_device(&m, REAL_B);
    start_with(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    timed_scan(&m, &[board(B, &[], REAL_B)]);
    assert_eq!(m.serial.open_attempts(REAL_B), 0, "第一次掃描仍在等待");
    let r = ok_reply(m.mgr.bind("COM0", B));
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}");
    m.wait_state("COM0", "READY");
    timed_scan(&m, &[board(B, &[], REAL_B)]);
    timed_scan(&m, &[board(B, &[], REAL_B)]);
    assert_eq!(m.state_of("COM0").as_deref(), Some("READY"), "{:?}", sessions_view(&m));
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(B));
    assert_eq!(m.serial.open_attempts(REAL_B), 1, "實體裝置只開一次");
    assert_eq!(m.mgr.counts().0, 1, "不得另建動態 session：{:?}", sessions_view(&m));
}

/// H2（離線判定）：宣告的 target 以舊 override（同一塊板的 by-id）在線、宣告名稱也在同一次掃描中 → target 不算離線，
/// daemon 啟動時同時插著的另一塊板在初次掃描就開始 attach（`bootstrap_attach` 為兩塊板各起一個 worker）。
#[test]
fn i420_h2_target_online_by_legacy_override_does_not_delay_other_board() {
    let mut loaded = LoadedState::default();
    loaded.bindings.insert("t:COM0".into(), A.into());
    let m = ManagerRig::with(&yaml_p(), loaded, None);
    shell_device(&m, REAL_A);
    shell_device(&m, REAL_B);
    let workers = m.mgr.spawned_worker_count();
    start_with(&m, &[board(A, &[DECL_P], REAL_A), board(B, &[], REAL_B)]);
    assert!(
        m.mgr.spawned_worker_count() >= workers + 2,
        "另一塊板在初次掃描就要開始 attach：{:?}",
        sessions_view(&m)
    );
    assert_eq!(wait_com(&m, B), "COM1", "{:?}", sessions_view(&m));
    m.wait_state("COM0", "READY");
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
    timed_scan(&m, &[board(B, &[], REAL_B)]);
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
    timed_scan(&m, &[board(A, &[], REAL_A), board(B, &[], REAL_B)]);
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
    timed_scan(&m, &[board(B, &[], REAL_B)]);
    timed_scan(&m, &[]);
    timed_scan(&m, &[]);
    assert_eq!(m.mgr.spawned_worker_count(), workers, "{:?}", sessions_view(&m));
    assert_eq!(m.mgr.counts().0, 1, "不得建立 session：{:?}", sessions_view(&m));
    assert_eq!(m.serial.open_attempts(REAL_B), 0, "不得開埠");
    timed_scan(&m, &[board(B, &[], REAL_B)]);
    assert_eq!(
        m.mgr.spawned_worker_count(),
        workers,
        "再出現時重新計算：第一次掃描仍要等待：{:?}",
        sessions_view(&m)
    );
    timed_scan(&m, &[board(B, &[], REAL_B)]);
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
    timed_scan(&m, &[board(B, &[], REAL_B)]);
    timed_scan(&m, &[board(B, &[], REAL_B), board(C, &[], REAL_C)]);
    assert_eq!(wait_com(&m, B), "COM1", "{:?}", sessions_view(&m));
    m.wait_state("COM1", "READY");
    assert_eq!(m.serial.open_attempts(REAL_C), 0, "第二塊板第一次出現，仍在等待");
    assert!(!m.com_by_id().contains_key(C), "{:?}", sessions_view(&m));
    timed_scan(&m, &[board(B, &[], REAL_B), board(C, &[], REAL_C)]);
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
        timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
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

    timed_scan(&m, &[]);
    m.wait_state("COM1", "DETACHED");
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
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
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    assert_eq!(h5_hits(&m).len(), 1, "{:?}", m.warnings());
    timed_scan(&m, &[]);
    m.wait_state("COM1", "DETACHED");
    let attempts = dev.open_attempts();
    timed_scan(&m, &[board(A, &[], REAL_A)]);
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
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
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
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

/// attach worker 改綁後送出 `DeviceAttached` 就收尾，此時 session 可能已替同一裝置登記自己的開埠。收尾只能結算 worker
/// 自己的保管紀錄：session 的紀錄若被一併移除，開埠成功後無從接手，會把埠關掉並停在 DETACHED（ATTACH_FAILED:OSError），
/// 之後不再重試。以開埠閘門固定這個交錯，兩條改綁路徑各一次：舊同板 override 改用宣告值（Y12d／H6）、未知板接手
/// DETACHED 動態 session 的空槽。
#[test]
fn i420_worker_finish_keeps_open_registered_by_session() {
    for (what, legacy, key, real) in [
        ("舊 override 改用宣告值", true, DECL_P, REAL_A),
        ("接手動態 session 的空槽", false, B, REAL_B),
    ] {
        let mut loaded = LoadedState::default();
        let yaml = if legacy {
            loaded.bindings.insert("t:COM0".into(), A.into());
            yaml_p()
        } else {
            manager_yaml(&[])
        };
        let m = ManagerRig::with(&yaml, loaded, None);
        let dev = shell_device(&m, real);
        if !legacy {
            shell_device(&m, REAL_A);
            timed_scan(&m, &[board(A, &[], REAL_A)]);
            m.wait_state("COM0", "READY");
            timed_scan(&m, &[]);
            m.wait_state("COM0", "DETACHED");
        }

        m.serial.block_open(real);
        let (finish_tx, finish_rx) = crossbeam_channel::bounded(1);
        let (go_tx, go_rx) = crossbeam_channel::bounded::<()>(1);
        m.mgr.set_finish_attach_op_pre_lock_hook_for_test(
            key,
            Box::new(move || {
                let _ = finish_tx.send(());
                let _ = go_rx.recv_timeout(Duration::from_secs(10));
            }),
        );
        let scan = if legacy { board(A, &[DECL_P], REAL_A) } else { board(B, &[], REAL_B) };
        timed_scan(&m, &[scan]);
        finish_rx
            .recv_timeout(Duration::from_secs(5))
            .unwrap_or_else(|_| panic!("{what}：attach worker 應停在收尾之前"));
        wait_until(&format!("{what}：session 的開埠停在閘門"), || {
            m.serial.open_attempts(real) == 1
        });
        let opening = m.mgr.custody_for_test(key).map(|rec| rec.token);
        assert!(opening.is_some(), "{what}：session 應已登記開埠");
        go_tx.send(()).expect("放行 worker 收尾");
        assert!(
            m.mgr.wait_attach_idle_for_test(key, Duration::from_secs(5)),
            "{what}：worker 應完成收尾"
        );
        assert_eq!(
            m.mgr.custody_for_test(key).map(|rec| rec.token),
            opening,
            "{what}：worker 收尾不得移除 session 的開埠紀錄"
        );

        m.serial.release_open(real);
        m.wait_state("COM0", "READY");
        let com0 = m.session("COM0");
        assert_eq!(s_of(&com0, "device_by_id").as_deref(), Some(key), "{what}");
        assert_eq!(com0.get("last_error"), Some(&PyValue::Null), "{what}");
        assert_eq!((dev.open_count(), dev.close_count()), (1, 0), "{what}：只開一次、不得關閉");
    }
}

/// H6（下次 attach）：同上，之後拔除時舊 bridge 的關閉停在暫停點（session 仍在收尾），期間板子帶著宣告名稱插回 →
/// 照宣告值改綁可能被拒，但板子不得停在未接上：關閉完成後的掃描（watcher 約每秒一輪）照宣告值接上同一塊板、清掉
/// override，只有一個 reader；重啟後照宣告值接上、沒有 override。
#[test]
fn i420_h6_replug_while_old_bridge_closes_still_attaches() {
    let mut loaded = LoadedState::default();
    loaded.bindings.insert("t:COM0".into(), A.into());
    let m = ManagerRig::with(&yaml_p(), loaded, None);
    let dev = shell_device(&m, REAL_A);
    start_with(&m, &[board(A, &[], REAL_A)]);
    m.wait_state("COM0", "READY");
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    dev.pause_next_close();
    timed_scan(&m, &[]);
    assert!(dev.wait_paused(Duration::from_secs(10)), "{:?}", sessions_view(&m));
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    dev.release_pause();
    // 之後的 watcher 掃描（裝置集合不變）。
    wait_until("COM0 照宣告值接上", || {
        std::thread::sleep(Duration::from_millis(50));
        timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
        m.state_of("COM0").as_deref() == Some("READY")
    });
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(DECL_P));
    wait_until("override 清掉並落盤", || {
        !m.load_state_now().bindings.contains_key("t:COM0")
    });
    assert_eq!(m.mgr.counts().0, 1, "{:?}", sessions_view(&m));
    assert_eq!(dev.open_attempts(), dev.open_count(), "同一實體裝置只有一個 reader");

    let r = restart_with(&m, &[board(A, &[DECL_P], REAL_A)]);
    r.wait_state("COM0", "READY");
    assert_eq!(s_of(&r.session("COM0"), "device_by_id").as_deref(), Some(DECL_P));
    wait_until("重啟後 override 清掉並落盤", || {
        !r.load_state_now().bindings.contains_key("t:COM0")
    });
}

/// H6（審查 V053-3d126be-1）：override 指向另一塊板（Y7）時沒有「改綁尚未完成」可補。宣告的 A 板在線但偵測不到任何模板
/// （不回應，或停在 bootloader）→ 只在出現時開埠並探測一次；之後名稱集合不變的掃描不得再開埠、不得再送任何 TX
/// （U-Boot 的空 Enter 會重複上一個命令）。
#[test]
fn i420_h6_override_to_other_board_does_not_reprobe_undetected_board() {
    let yaml = "profiles:\n  prpl-template:\n    platform: prpl\n    prompt_regex: '(?m)^root@prpl:.*# '\n    timeout_s: 2.0\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: t, act_no: 1, alias: lab, device_by_id: /s/by-id/usb-A}\n";
    let mut loaded = LoadedState::default();
    loaded.bindings.insert("t:COM0".into(), B.into());
    let m = ManagerRig::with(yaml, loaded, None);
    let dev = m.add_device_at(A, "/dev/ttyA");
    timed_scan(&m, &m.snapshot());
    wait_until("第一次偵測結束", || dev.open_count() >= 1 && dev.close_count() >= 1);
    assert!(m.mgr.wait_attach_idle_for_test(A, Duration::from_secs(10)), "第一次偵測的 worker 應收尾");
    let (first, workers) = ((dev.open_count(), dev.write_calls()), m.mgr.spawned_worker_count());
    for n in 0..5 {
        unchanged_scan(&m);
        assert!(m.mgr.wait_attach_idle_for_test(A, Duration::from_secs(10)), "第 {n} 次掃描");
    }
    assert_eq!((dev.open_count(), dev.write_calls()), first, "名稱集合不變的掃描不得重新開埠或送探測");
    assert_eq!(m.mgr.spawned_worker_count(), workers, "不得重排 attach");
}

/// H6（同上）的另一個形態：session 已達上限時，「已達 max_sessions」只在板子出現時警告一次（Y8），不隨掃描重複。
#[test]
fn i420_h6_override_to_other_board_warns_max_sessions_once() {
    let yaml = format!("defaults:\n  max_sessions: 1\n{}", yaml_a());
    let mut loaded = LoadedState::default();
    loaded.bindings.insert("t:COM0".into(), B.into());
    let m = ManagerRig::with(&yaml, loaded, None);
    plug_shell(&m, A, "/dev/ttyA");
    timed_scan(&m, &m.snapshot());
    let hits = || {
        m.warnings()
            .iter()
            .filter(|w| w.as_str() == "已達 max_sessions=1，忽略裝置 /s/by-id/usb-A")
            .count()
    };
    wait_until("max_sessions WARNING", || hits() >= 1);
    assert!(m.mgr.wait_attach_idle_for_test(A, Duration::from_secs(10)), "第一次的 worker 應收尾");
    let (first, workers) = (hits(), m.mgr.spawned_worker_count());
    for n in 0..5 {
        unchanged_scan(&m);
        assert!(m.mgr.wait_attach_idle_for_test(A, Duration::from_secs(10)), "第 {n} 次掃描");
    }
    assert_eq!((hits(), m.mgr.spawned_worker_count()), (first, workers), "{:?}", m.warnings());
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
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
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
    timed_scan(&m, &[with_alias.clone()]);
    timed_scan(&m, &[with_alias.clone(), board(B, &[], REAL_B)]);
    timed_scan(&m, &[with_alias.clone(), board(B, &[], REAL_B)]);
    assert_eq!(wait_com(&m, B), "COM2", "{:?}", sessions_view(&m));
    timed_scan(&m, &[with_alias.clone()]);
    let r = ok_reply(m.mgr.bind("COM0", DECL_P));
    assert_eq!(s_of(&r, "error_code").as_deref(), Some("DEVICE_ALREADY_BOUND"), "{r:?}");
    timed_scan(&m, &[with_alias.clone()]);
    timed_scan(&m, &[with_alias]);
    // 經 actor 請求通道查詢，之前送出的事件都已處理。
    assert_eq!(m.state_of("COM1").as_deref(), Some("READY"), "{:?}", sessions_view(&m));
    assert_eq!(s_of(&m.session("COM1"), "device_by_id").as_deref(), Some(A));
    assert_eq!((dev.open_count(), dev.close_count()), (opens, closes), "COM1 不得被中斷");
    assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"));
    assert_eq!(h5_hits(&m).len(), 1, "{:?}", m.warnings());
}

// ───────────────────────────── 等待名稱穩定與手動接上、偵測在途的交錯 ─────────────────────────────

/// 送出 watcher 的 `Tick`（掃描內容沒有變更的一輪；正式 watcher 此時不送 `Delta`）並處理完。
fn unchanged_scan(m: &ManagerRig) {
    m.clock.advance(Duration::from_secs(1));
    m.mgr
        .watcher_sender()
        .send(WatcherEvent::Tick)
        .expect("watcher tick 應排入");
    m.mgr.on_tick();
}

/// 動態 COM1 接上宣告板之後拔除，再以 by-id 先出現的一次掃描插回：COM1 為 DETACHED、板子正在等待名稱穩定（H1）。
fn com1_board_waiting_after_replug(m: &ManagerRig) -> sw_pal::fakes::serial::FakeDevice {
    let dev = dynamic_com1_on_declared_board(m);
    timed_scan(&m, &[]);
    m.wait_state("COM1", "DETACHED");
    let attempts = m.serial.open_attempts(REAL_A);
    timed_scan(&m, &[board(A, &[], REAL_A)]);
    assert_eq!(m.state_of("COM1").as_deref(), Some("DETACHED"), "第一次掃描仍在等待");
    assert_eq!(m.serial.open_attempts(REAL_A), attempts, "等待期間不得自動開埠");
    dev
}

/// 可以把 DETACHED 的 session 接回來的手動請求。
fn manual_attach_requests() -> [(&'static str, SessionRequest); 3] {
    [
        ("device.attach", SessionRequest::DeviceAttach { force: false }),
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

/// COM1 持有宣告板時的共同斷言：COM1 維持 READY、沒有多開或關閉、COM0 未接上、H5 的 WARNING 只有一筆。
fn assert_com1_keeps_board(
    m: &ManagerRig,
    dev: &sw_pal::fakes::serial::FakeDevice,
    counts: (usize, usize),
    what: &str,
) {
    // 經 actor 請求通道查詢，之前送出的事件都已處理。
    assert_eq!(m.state_of("COM1").as_deref(), Some("READY"), "{what}：{:?}", sessions_view(m));
    assert_eq!((dev.open_count(), dev.close_count()), counts, "{what}：COM1 不得被中斷");
    assert_eq!(s_of(&m.session("COM1"), "device_by_id").as_deref(), Some(A), "{what}");
    assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"), "{what}：{:?}", sessions_view(m));
    assert_eq!(h5_hits(m).len(), 1, "{what}：{:?}", m.warnings());
}

/// H1／H8：板子等待名稱穩定期間，使用者以 `device.attach`／`session.attach`／`session.recover` 把原本持有它的動態 COM1
/// 接回並 READY → 等待到此結束；之後才出現宣告名稱時依 H5 不換手，COM1 不得被停止。
#[test]
fn i420_h8_manual_attach_while_waiting_is_not_taken_by_late_alias() {
    for (what, req) in manual_attach_requests() {
        let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
        let dev = com1_board_waiting_after_replug(&m);
        let sid1 = m.mgr.resolve("COM1").expect("COM1");
        let r = ok_reply(m.mgr.route(&sid1, req, RPC));
        assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{what}：板子在線，應可接上：{r:?}");
        m.wait_state("COM1", "READY");
        let counts = (dev.open_count(), dev.close_count());
        timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
        timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
        assert_com1_keeps_board(&m, &dev, counts, what);
    }
}

/// H1／H8：同上，但宣告名稱在手動接上仍開埠進行中（後端尚未返回）時就出現 → 仍由 COM1 接上，實體裝置沒有第二次開埠。
#[test]
fn i420_h8_manual_attach_in_progress_is_not_taken_by_late_alias() {
    for (what, req) in manual_attach_requests() {
        let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
        let dev = com1_board_waiting_after_replug(&m);
        let sid1 = m.mgr.resolve("COM1").expect("COM1");
        let attempts = m.serial.open_attempts(REAL_A);
        m.serial.block_open(REAL_A);
        let mgr = m.mgr.clone();
        let rpc = std::thread::spawn(move || mgr.route(&sid1, req, RPC));
        wait_until(&format!("{what}：COM1 的開埠卡在後端"), || {
            m.serial.open_attempts(REAL_A) > attempts
        });
        timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
        assert_eq!(
            m.serial.open_attempts(REAL_A),
            attempts + 1,
            "{what}：開埠在途時不得由別的 session 再開同一實體裝置"
        );
        m.serial.release_open(REAL_A);
        let r = ok_reply(rpc.join().expect("RPC 執行緒"));
        assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{what}：{r:?}");
        m.wait_state("COM1", "READY");
        let counts = (dev.open_count(), dev.close_count());
        timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
        assert_eq!(m.serial.open_attempts(REAL_A), attempts + 1, "{what}：實體裝置只再開一次");
        assert_com1_keeps_board(&m, &dev, counts, what);
    }
}

/// H1：等待中的板子被外部程式占用時，`device.attach` 仍由該請求自己開埠並如實回 `DEVICE_STILL_HELD`（不因結束等待而
/// 改成先回成功）。沒有持有者就恢復等待：宣告名稱之後出現時照樣回 COM0。
#[test]
fn i420_h1_device_attach_while_waiting_still_reports_holder() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    com1_board_waiting_after_replug(&m);
    let sid1 = m.mgr.resolve("COM1").expect("COM1");
    let attempts = m.serial.open_attempts(REAL_A);
    let report = |pids: Vec<u32>| HolderReport {
        pids,
        holder_unknown: false,
        status: HolderScanStatus::Ok,
    };
    m.serial.set_probe_holders(REAL_A, report(vec![4242]));
    let r = ok_reply(m.mgr.route(&sid1, SessionRequest::DeviceAttach { force: false }, RPC));
    assert_eq!(s_of(&r, "error_code").as_deref(), Some("DEVICE_STILL_HELD"), "{r:?}");
    assert_eq!(m.serial.open_attempts(REAL_A), attempts, "占用中不得開埠");
    m.serial.set_probe_holders(REAL_A, report(Vec::new()));
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    m.wait_state("COM0", "READY");
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(DECL_P));
    assert_eq!(m.state_of("COM1").as_deref(), Some("DETACHED"));
}

/// H1／H8：等待中對原本持有它的動態 COM1 下 `session clear` → 重新接上 COM1、等待到此結束；之後才出現宣告名稱時依 H5
/// 不換手。
#[test]
fn i420_h8_session_clear_while_waiting_is_not_taken_by_late_alias() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    let dev = com1_board_waiting_after_replug(&m);
    let sid1 = m.mgr.resolve("COM1").expect("COM1");
    let r = ok_reply(m.mgr.route(&sid1, SessionRequest::Clear, RPC));
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}");
    m.wait_state("COM1", "READY");
    let counts = (dev.open_count(), dev.close_count());
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    assert_com1_keeps_board(&m, &dev, counts, "session clear");
}

/// H1：等待中手動接上的開埠還沒返回時宣告名稱出現，之後開埠失敗（COM1 沒有持有板子）、掃描內容不再變更（watcher 只送
/// Tick）→ 板子不得停在未接上：重新判斷歸屬，回宣告它的 COM0。
#[test]
fn i420_h1_failed_manual_open_while_waiting_returns_board_to_declared_com() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    com1_board_waiting_after_replug(&m);
    let sid1 = m.mgr.resolve("COM1").expect("COM1");
    let attempts = m.serial.open_attempts(REAL_A);
    m.serial.fail_next_open(
        REAL_A,
        OpenError::Other(PalError::io(5, "[Errno 5] Input/output error")),
    );
    m.serial.block_open(REAL_A);
    let mgr = m.mgr.clone();
    let rpc = std::thread::spawn(move || {
        mgr.route(&sid1, SessionRequest::DeviceAttach { force: false }, RPC)
    });
    wait_until("COM1 的開埠卡在後端", || m.serial.open_attempts(REAL_A) > attempts);
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    assert_eq!(m.serial.open_attempts(REAL_A), attempts + 1, "開埠在途時不得另開");
    m.serial.release_open(REAL_A);
    let r = ok_reply(rpc.join().expect("RPC 執行緒"));
    let Some(PyValue::Dict(reported)) = r.get("session") else {
        panic!("回應應附 session：{r:?}");
    };
    assert_eq!(s_of(reported, "state").as_deref(), Some("DETACHED"), "{r:?}");
    assert_eq!(
        s_of(reported, "last_error").as_deref(),
        Some("ATTACH_FAILED:OSError"),
        "開埠失敗要如實回報：{r:?}"
    );
    unchanged_scan(&m);
    m.wait_state("COM0", "READY");
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(DECL_P));
    assert_eq!(m.state_of("COM1").as_deref(), Some("DETACHED"));
}

/// 令第一個動態偵測（PROBE）停在送出前；回傳（已進入、放行）兩個通道。
fn pause_first_probe(
    m: &ManagerRig,
) -> (crossbeam_channel::Receiver<()>, crossbeam_channel::Sender<()>) {
    let (entered_tx, entered_rx) = crossbeam_channel::bounded(1);
    let (go_tx, go_rx) = crossbeam_channel::bounded::<()>(1);
    let first = std::sync::atomic::AtomicBool::new(true);
    m.mgr.set_probe_pre_submit_hook_for_test(Box::new(move || {
        if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let _ = entered_tx.send(());
            let _ = sw_pal::fakes::settle::stall_recv("i420 測試鉤子停住", &go_rx);
        }
    }));
    (entered_rx, go_tx)
}

/// H1／H5：名稱穩定後動態偵測已持有 handle、session 尚未建立時才出現宣告名稱 → 不撤銷偵測、不由 COM0 另開同一實體裝置；
/// 偵測完成後由動態 COM1 持有。別名那次掃描之後裝置集合不再變更（watcher 只送 Tick），仍要記一筆 H5 的 WARNING。
#[test]
fn i420_h5_late_alias_during_detection_keeps_single_handle_and_warns() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    let dev = shell_device(&m, REAL_A);
    start_with(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    let (entered, go) = pause_first_probe(&m);
    timed_scan(&m, &[board(A, &[], REAL_A)]);
    timed_scan(&m, &[board(A, &[], REAL_A)]);
    entered
        .recv_timeout(Duration::from_secs(10))
        .expect("動態偵測應停在 PROBE 送出前");
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"), "{:?}", sessions_view(&m));
    assert_eq!(m.serial.open_attempts(REAL_A), 1, "偵測持有 handle 時不得另開");
    go.send(()).expect("放行偵測");
    m.wait_state("COM1", "READY");
    wait_until("偵測作業收尾", || !m.mgr.has_inflight_attach_for_test(A));
    let counts = (dev.open_count(), dev.close_count());
    unchanged_scan(&m);
    unchanged_scan(&m);
    assert_eq!(m.serial.open_attempts(REAL_A), 1, "實體裝置只開一次");
    assert_com1_keeps_board(&m, &dev, counts, "偵測在途時別名晚出現");
}

/// H1：同上，但偵測結束時 session 數已滿、沒有建立 session → 板子不得停在未接上：之後的掃描（內容不變，watcher 只送
/// Tick）依目前的名稱重新判斷歸屬，回宣告它的 COM0；偵測的 handle 先關閉，才由 COM0 開埠。
#[test]
fn i420_h1_late_alias_during_detection_without_session_returns_to_declared_com() {
    let yaml = format!("defaults:\n  max_sessions: 2\n{}", yaml_p());
    let m = ManagerRig::with(&yaml, LoadedState::default(), None);
    let dev = shell_device(&m, REAL_A);
    shell_device(&m, REAL_B);
    start_with(&m, &[]);
    m.wait_state("COM0", "DETACHED");
    let (entered, go) = pause_first_probe(&m);
    timed_scan(&m, &[board(A, &[], REAL_A)]);
    timed_scan(&m, &[board(A, &[], REAL_A)]);
    entered
        .recv_timeout(Duration::from_secs(10))
        .expect("動態偵測應停在 PROBE 送出前");
    let both = [board(A, &[DECL_P], REAL_A), board(B, &[], REAL_B)];
    timed_scan(&m, &both);
    timed_scan(&m, &both);
    assert_eq!(wait_com(&m, B), "COM1", "{:?}", sessions_view(&m));
    m.wait_state("COM1", "READY");
    assert_eq!(m.serial.open_attempts(REAL_A), 1, "偵測持有 handle 時不得另開");
    go.send(()).expect("放行偵測");
    wait_until("偵測作業收尾", || !m.mgr.has_inflight_attach_for_test(A));
    unchanged_scan(&m);
    m.wait_state("COM0", "READY");
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(DECL_P));
    assert_eq!(m.mgr.counts().0, 2, "{:?}", sessions_view(&m));
    assert_eq!(dev.open_attempts(), dev.open_count(), "同一實體裝置只有一個 reader");
    assert_eq!(dev.open_count(), 2, "偵測與 COM0 各開一次");
}

/// H1：宣告板在線（COM0 以 by-path READY）時於一個掃描間隔內重新列舉、沿用同一個 tty 名稱，下一次掃描只看到 by-id →
/// 宣告的 COM0 已離線、by-id 是未知裝置，照樣先等名稱穩定；再下一次掃描出現 by-path 即回 COM0，沒有動態 session。
#[test]
fn i420_h1_reenumeration_on_same_tty_still_waits_for_declared_name() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    shell_device(&m, REAL_A);
    start_with(&m, &[board(A, &[DECL_P], REAL_A)]);
    m.wait_state("COM0", "READY");
    let workers = m.mgr.spawned_worker_count();
    timed_scan(&m, &[board(A, &[], REAL_A)]);
    m.wait_state("COM0", "DETACHED");
    assert_eq!(
        m.mgr.spawned_worker_count(),
        workers,
        "宣告的 target 已離線，未知名稱的第一次掃描不得開始 attach：{:?}",
        sessions_view(&m)
    );
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    m.wait_state("COM0", "READY");
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(DECL_P));
    assert_eq!(m.mgr.counts().0, 1, "不得出現動態 session：{:?}", sessions_view(&m));
}

/// COM0 以舊 override（同一塊板的 by-id `A`）在線、宣告名稱 `DECL_P` 已在掃描中（H6：在線期間不重新開埠）。
fn com0_online_by_legacy_override() -> (ManagerRig, sw_pal::fakes::serial::FakeDevice) {
    let mut loaded = LoadedState::default();
    loaded.bindings.insert("t:COM0".into(), A.into());
    let m = ManagerRig::with(&yaml_p(), loaded, None);
    let dev = shell_device(&m, REAL_A);
    start_with(&m, &[board(A, &[], REAL_A)]);
    m.wait_state("COM0", "READY");
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    assert_eq!(m.state_of("COM0").as_deref(), Some("READY"), "{:?}", sessions_view(&m));
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(A));
    (m, dev)
}

/// H6 重新 attach 之後的共同斷言：COM0 照宣告值 READY、override 清掉並落盤、只有一個 reader、沒有別的 session。
fn assert_h6_normalized(m: &ManagerRig, dev: &sw_pal::fakes::serial::FakeDevice, what: &str) {
    wait_until(&format!("{what}：COM0 照宣告值 READY"), || {
        let s = m.session("COM0");
        s_of(&s, "state").as_deref() == Some("READY")
            && s_of(&s, "device_by_id").as_deref() == Some(DECL_P)
    });
    wait_until(&format!("{what}：override 清掉並落盤"), || {
        !m.load_state_now().bindings.contains_key("t:COM0")
    });
    assert_eq!(m.mgr.counts().0, 1, "{what}：{:?}", sessions_view(m));
    assert_eq!(dev.open_attempts(), dev.open_count(), "{what}：同一實體裝置只有一個 reader");
}

/// H6（下次 attach，不拔插）：`session clear` 關閉舊 bridge 後重新 attach → 照宣告值接上並清掉 override。
#[test]
fn i420_h6_clear_reattach_uses_declared_name() {
    let (m, dev) = com0_online_by_legacy_override();
    let sid = m.mgr.resolve("COM0").expect("COM0");
    let r = ok_reply(m.mgr.route(&sid, SessionRequest::Clear, RPC));
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}");
    unchanged_scan(&m);
    assert_h6_normalized(&m, &dev, "session clear");
}

/// H6（RELEASED 優先於別名整理）：`device release` 後的 `device attach` 不先改綁宣告值。外部仍占用時回
/// `DEVICE_STILL_HELD` 且維持 RELEASED（released 列不動）；占用解除後照原 override 接上，override 留到下一次一般 attach
/// （此處為 `session clear`）才清掉。
#[test]
fn i420_h6_attach_after_release_keeps_released_protection() {
    let (m, dev) = com0_online_by_legacy_override();
    let sid = m.mgr.resolve("COM0").expect("COM0");
    let r = ok_reply(m.mgr.route(
        &sid,
        SessionRequest::Release {
            source: "agent".to_string(),
            reason: PyValue::Null,
        },
        RPC,
    ));
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}");
    m.wait_state("COM0", "RELEASED");
    let report = |pids: Vec<u32>| HolderReport {
        pids,
        holder_unknown: false,
        status: HolderScanStatus::Ok,
    };
    m.serial.set_probe_holders(REAL_A, report(vec![4242]));
    let r = ok_reply(m.mgr.route(&sid, SessionRequest::DeviceAttach { force: false }, RPC));
    assert_eq!(s_of(&r, "error_code").as_deref(), Some("DEVICE_STILL_HELD"), "{r:?}");
    assert_eq!(m.state_of("COM0").as_deref(), Some("RELEASED"), "{:?}", sessions_view(&m));
    let state = m.load_state_now();
    assert_eq!(state.released.get(&sid).and_then(|row| row.by_id_str()), Some(A), "{}", m.state_text());
    assert_eq!(state.bindings.get(&sid).map(String::as_str), Some(A), "{}", m.state_text());

    m.serial.set_probe_holders(REAL_A, report(Vec::new()));
    let r = ok_reply(m.mgr.route(&sid, SessionRequest::DeviceAttach { force: false }, RPC));
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}");
    m.wait_state("COM0", "READY");
    assert_eq!(s_of(&m.session("COM0"), "device_by_id").as_deref(), Some(A));
    assert_eq!(m.load_state_now().bindings.get(&sid).map(String::as_str), Some(A));

    let r = ok_reply(m.mgr.route(&sid, SessionRequest::Clear, RPC));
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}");
    assert_h6_normalized(&m, &dev, "release → attach 之後的 session clear");
}

/// H6（下次 attach，不拔插）：`session recover --force` 排空舊 bridge 後重新 attach → 照宣告值接上並清掉 override；
/// RPC 仍回報恢復成功（輪詢由假時鐘推進）。
#[test]
fn i420_h6_force_recover_reattach_uses_declared_name() {
    let (m, dev) = com0_online_by_legacy_override();
    // READY 的 recover 先送救援鍵 Ctrl-C，重新接上後的探測換行因此接在 `\x03` 之後；真實 shell 此時會重印 prompt。
    // 不回應的話，第一次探測必定失敗，要等假時鐘推進後的自動重探才會 READY。
    dev.on_tx_match("^\u{3}$", Box::new(|_: &[u8]| b"\r\nroot@t:/# ".to_vec()));
    let sid = m.mgr.resolve("COM0").expect("COM0");
    let closes = dev.close_count();
    let mgr = m.mgr.clone();
    let rpc = std::thread::spawn(move || {
        mgr.route(
            &sid,
            SessionRequest::Recover {
                timeout_s: 2.0,
                force: true,
            },
            Duration::from_secs(20),
        )
    });
    wait_until("舊 bridge 已關閉", || dev.close_count() > closes);
    assert_h6_normalized(&m, &dev, "session recover --force");
    wait_until("force recover 回覆", || {
        m.clock.advance(Duration::from_secs(1));
        rpc.is_finished()
    });
    let r = ok_reply(rpc.join().expect("RPC 執行緒"));
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}");
}

/// H6（下次 attach，不拔插）：COM0 照舊 override 開埠失敗而停在 DETACHED，之後宣告名稱出現；使用者手動接上
/// （`device.attach`／`session.attach`／`session.recover`）→ 照宣告值接上並清掉 override。
#[test]
fn i420_h6_manual_attach_of_detached_target_uses_declared_name() {
    for (what, req) in manual_attach_requests() {
        let mut loaded = LoadedState::default();
        loaded.bindings.insert("t:COM0".into(), A.into());
        let m = ManagerRig::with(&yaml_p(), loaded, None);
        let dev = shell_device(&m, REAL_A);
        m.serial.fail_next_open(
            REAL_A,
            OpenError::Other(PalError::io(5, "[Errno 5] Input/output error")),
        );
        // 只送一次 attach：`start_with` 另有 `bootstrap_attach` 再送一次，若在第一次失敗之後才到會直接接上。
        timed_scan(&m, &[board(A, &[], REAL_A)]);
        wait_until(&format!("{what}：第一次開埠失敗"), || {
            m.serial.open_attempts(REAL_A) >= 1 && m.state_of("COM0").as_deref() == Some("DETACHED")
        });
        timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
        assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"), "{what}：{:?}", sessions_view(&m));
        let sid = m.mgr.resolve("COM0").expect("COM0");
        let r = ok_reply(m.mgr.route(&sid, req, RPC));
        assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{what}：{r:?}");
        assert_h6_normalized(&m, &dev, what);
    }
}

/// 讓 `REAL_A` 的下一次開埠以 OSError 失敗。
fn fail_next_open_a(m: &ManagerRig) {
    m.serial.fail_next_open(
        REAL_A,
        OpenError::Other(PalError::io(5, "[Errno 5] Input/output error")),
    );
}

/// 拔插後 by-id 先出現、名稱穩定，動態 COM1 自動重接但開埠失敗：COM1 仍認領 `A`、停在 DETACHED，沒有人持有 handle。
fn com1_failed_to_reattach(m: &ManagerRig) -> sw_pal::fakes::serial::FakeDevice {
    let dev = com1_board_waiting_after_replug(m);
    let attempts = m.serial.open_attempts(REAL_A);
    fail_next_open_a(m);
    unchanged_scan(m);
    wait_until("COM1 自動重接的開埠失敗", || {
        m.serial.open_attempts(REAL_A) == attempts + 1
            && s_of(&m.session("COM1"), "last_error").as_deref() == Some("ATTACH_FAILED:OSError")
    });
    dev
}

/// H9 的共同斷言：COM0 照宣告值 READY、只由它再開一次；COM1 留在 DETACHED，板子改歸 COM0 後對 COM1 是裝置離開，依 O4 寫
/// `DEVICE_REMOVED`（0.5.3 收斂，編排者核准改寫此預期）；沒有 H5 的 WARNING。
fn assert_h9_returned(m: &ManagerRig, attempts: usize, com1_error: &str, what: &str) {
    wait_until(&format!("{what}：COM0 照宣告值 READY"), || {
        let s = m.session("COM0");
        s_of(&s, "state").as_deref() == Some("READY")
            && s_of(&s, "device_by_id").as_deref() == Some(DECL_P)
    });
    assert_eq!(m.serial.open_attempts(REAL_A), attempts + 1, "{what}：只由 COM0 開埠一次");
    let com1 = m.session("COM1");
    assert_eq!(s_of(&com1, "state").as_deref(), Some("DETACHED"), "{what}");
    assert_eq!(s_of(&com1, "last_error").as_deref(), Some(com1_error), "{what}");
    assert!(h5_hits(m).is_empty(), "{what}：COM1 沒有持有板子，不得記 H5：{:?}", m.warnings());
}

/// H9：動態 COM1 認領了板子但開埠失敗（沒有 session 持有 handle、沒有開埠在途）。名稱集合不變時照舊不自動重試（BC-12）；
/// 宣告名稱出現 → 回宣告的 COM0。
#[test]
fn i420_h9_board_not_held_by_dynamic_session_returns_to_declared_com() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    com1_failed_to_reattach(&m);
    let attempts = m.serial.open_attempts(REAL_A);
    for _ in 0..3 {
        timed_scan(&m, &[board(A, &[], REAL_A)]);
    }
    assert_eq!(m.state_of("COM1").as_deref(), Some("DETACHED"), "{:?}", sessions_view(&m));
    assert_eq!(m.serial.open_attempts(REAL_A), attempts, "名稱集合不變時不自動重試");
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    assert_h9_returned(&m, attempts, "DEVICE_REMOVED", "開埠失敗");
}

/// H9：COM1 開埠成功、登入寫入失敗而關閉 bridge（DETACHED）→ 同樣沒有持有者，宣告名稱出現即回 COM0。
#[test]
fn i420_h9_board_released_by_failed_login_returns_to_declared_com() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    let dev = com1_board_waiting_after_replug(&m);
    let closes = dev.close_count();
    dev.script_write(vec![FakeWriteStep::Error(PalError::io(5, "[Errno 5] Input/output error"))]);
    unchanged_scan(&m);
    wait_until("COM1 登入失敗並關閉 bridge", || {
        dev.close_count() > closes && m.state_of("COM1").as_deref() == Some("DETACHED")
    });
    s_of(&m.session("COM1"), "last_error").expect("登入失敗要有 last_error");
    let attempts = m.serial.open_attempts(REAL_A);
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    assert_h9_returned(&m, attempts, "DEVICE_REMOVED", "登入失敗");
}

/// H9 × H5：COM1 自動重接的開埠仍在途時宣告名稱出現 → 不搶、也還不記 H5；等開埠結算，成功照 H5，失敗照 H9。別名那次
/// 掃描之後裝置集合不再變更（watcher 只送 Tick）。
#[test]
fn i420_h9_alias_during_open_is_decided_after_the_open_settles() {
    for fails in [false, true] {
        let what = if fails { "開埠失敗" } else { "開埠成功" };
        let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
        let dev = com1_board_waiting_after_replug(&m);
        let attempts = m.serial.open_attempts(REAL_A);
        if fails {
            fail_next_open_a(&m);
        }
        m.serial.block_open(REAL_A);
        unchanged_scan(&m);
        wait_until(&format!("{what}：COM1 的開埠卡在後端"), || {
            m.serial.open_attempts(REAL_A) > attempts
        });
        timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
        unchanged_scan(&m);
        assert_eq!(m.serial.open_attempts(REAL_A), attempts + 1, "{what}：開埠在途時不得另開");
        assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"), "{what}");
        assert!(h5_hits(&m).is_empty(), "{what}：尚未持有，不得先記 H5：{:?}", m.warnings());
        m.serial.release_open(REAL_A);
        if fails {
            m.wait_state("COM1", "DETACHED");
            unchanged_scan(&m);
            assert_h9_returned(&m, attempts + 1, "DEVICE_REMOVED", what);
        } else {
            m.wait_state("COM1", "READY");
            let counts = (dev.open_count(), dev.close_count());
            unchanged_scan(&m);
            unchanged_scan(&m);
            assert_com1_keeps_board(&m, &dev, counts, what);
        }
    }
}

/// H9 不適用於 RELEASED：使用者已把 COM1 的板子交出（`device release`）時宣告名稱出現 → COM1 維持 RELEASED、沒有人開埠、
/// 不記 H5。
#[test]
fn i420_h9_does_not_apply_to_released_dynamic_session() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    dynamic_com1_on_declared_board(&m);
    let sid1 = m.mgr.resolve("COM1").expect("COM1");
    let r = ok_reply(m.mgr.route(
        &sid1,
        SessionRequest::Release {
            source: "agent".to_string(),
            reason: PyValue::Null,
        },
        RPC,
    ));
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}");
    m.wait_state("COM1", "RELEASED");
    let attempts = m.serial.open_attempts(REAL_A);
    for _ in 0..3 {
        timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    }
    assert_eq!(m.state_of("COM1").as_deref(), Some("RELEASED"), "{:?}", sessions_view(&m));
    assert_eq!(m.state_of("COM0").as_deref(), Some("DETACHED"), "{:?}", sessions_view(&m));
    assert_eq!(m.serial.open_attempts(REAL_A), attempts, "已交出的板子不得自動開埠");
    assert!(h5_hits(&m).is_empty(), "{:?}", m.warnings());
}

/// H9：沒有持有者的板子，使用者手動接上 COM1 與宣告名稱出現同時發生 → 先登記開埠者得，實體裝置只有一個 handle。
#[test]
fn i420_h9_manual_attach_racing_late_alias_keeps_single_handle() {
    // COM1 已登記開埠（卡在後端）時宣告名稱出現 → COM1 得，之後照 H5。
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    let dev = com1_failed_to_reattach(&m);
    let sid1 = m.mgr.resolve("COM1").expect("COM1");
    let attempts = m.serial.open_attempts(REAL_A);
    m.serial.block_open(REAL_A);
    let mgr = m.mgr.clone();
    let rpc = std::thread::spawn(move || {
        mgr.route(&sid1, SessionRequest::DeviceAttach { force: false }, RPC)
    });
    wait_until("COM1 的開埠卡在後端", || m.serial.open_attempts(REAL_A) > attempts);
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    unchanged_scan(&m);
    assert_eq!(m.serial.open_attempts(REAL_A), attempts + 1, "開埠在途時不得另開");
    m.serial.release_open(REAL_A);
    let r = ok_reply(rpc.join().expect("RPC 執行緒"));
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}");
    m.wait_state("COM1", "READY");
    let counts = (dev.open_count(), dev.close_count());
    unchanged_scan(&m);
    assert_eq!(m.serial.open_attempts(REAL_A), attempts + 1, "只有一次開埠");
    assert_com1_keeps_board(&m, &dev, counts, "COM1 先登記");

    // COM1 的開埠工作已開始但尚未登記時宣告名稱出現 → COM0 先登記而得；COM1 的請求如實失敗、不開埠。
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    let dev = com1_failed_to_reattach(&m);
    let sid1 = m.mgr.resolve("COM1").expect("COM1");
    let attempts = m.serial.open_attempts(REAL_A);
    let (entered_tx, entered) = crossbeam_channel::bounded(1);
    let (go, go_rx) = crossbeam_channel::bounded::<()>(1);
    m.mgr.set_open_bridge_post_take_hook_for_test(Box::new(move || {
        let _ = entered_tx.send(());
        let _ = sw_pal::fakes::settle::stall_recv("i420 測試鉤子停住", &go_rx);
    }));
    let mgr = m.mgr.clone();
    let sid = sid1.clone();
    let rpc = std::thread::spawn(move || {
        mgr.route(&sid, SessionRequest::DeviceAttach { force: false }, RPC)
    });
    entered
        .recv_timeout(Duration::from_secs(10))
        .expect("COM1 的開埠工作應已開始");
    timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    m.wait_state("COM0", "READY");
    go.send(()).expect("放行開埠");
    let r = ok_reply(rpc.join().expect("RPC 執行緒"));
    assert_eq!(s_of(&r, "error_code").as_deref(), Some("DEVICE_NOT_PRESENT"), "{r:?}");
    assert_eq!(m.serial.open_attempts(REAL_A), attempts + 1, "只由 COM0 開埠一次");

    // COM0 已接上之後的手動 attach 同樣不得再開同一實體裝置。
    let counts = (dev.open_count(), dev.close_count());
    let r = ok_reply(m.mgr.route(&sid1, SessionRequest::DeviceAttach { force: false }, RPC));
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(false)), "板子已由 COM0 接上：{r:?}");
    assert_eq!((dev.open_count(), dev.close_count()), counts, "不得再開同一實體裝置");
    assert_eq!(m.state_of("COM0").as_deref(), Some("READY"), "{:?}", sessions_view(&m));
    assert!(h5_hits(&m).is_empty(), "{:?}", m.warnings());
}

/// H8：宣告的 COM0 已由使用者交出（RELEASED，released 列記的是宣告名稱），板子拔插後只以 by-id 出現而由動態 COM1 接上；
/// 之後宣告名稱晚出現 → 在線的 COM1 不得被停止，COM0 維持 RELEASED。
#[test]
fn i420_h8_late_alias_of_released_target_does_not_stop_online_session() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    let dev = shell_device(&m, REAL_A);
    start_with(&m, &[board(A, &[DECL_P], REAL_A)]);
    m.wait_state("COM0", "READY");
    let sid0 = m.mgr.resolve("COM0").expect("COM0");
    let r = ok_reply(m.mgr.route(
        &sid0,
        SessionRequest::Release {
            source: "agent".to_string(),
            reason: PyValue::Null,
        },
        RPC,
    ));
    assert_eq!(r.get("ok"), Some(&PyValue::Bool(true)), "{r:?}");
    m.wait_state("COM0", "RELEASED");
    timed_scan(&m, &[]);
    timed_scan(&m, &[board(A, &[], REAL_A)]);
    timed_scan(&m, &[board(A, &[], REAL_A)]);
    let com = wait_com(&m, A);
    m.wait_state(&com, "READY");
    let counts = (dev.open_count(), dev.close_count());
    for _ in 0..2 {
        timed_scan(&m, &[board(A, &[DECL_P], REAL_A)]);
    }
    assert_eq!(m.state_of(&com).as_deref(), Some("READY"), "{:?}", sessions_view(&m));
    assert_eq!((dev.open_count(), dev.close_count()), counts, "在線的 {com} 不得被中斷");
    assert_eq!(m.state_of("COM0").as_deref(), Some("RELEASED"), "{:?}", sessions_view(&m));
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
    timed_scan(&m, &scan(&["COM5"]));
    // H1：有離線、以真實裝置宣告的 YAML target 時，未知裝置等名稱連續兩次掃描相同才處理。
    timed_scan(&m, &scan(&["COM5"]));
    assert_eq!(wait_com(&m, "COM5"), "COM1", "{:?}", sessions_view(&m));
    assert_eq!(s_of(&session_at(&m, "COM0"), "device_by_id").as_deref(), Some("COM3"));
    for (by_id, info) in scan(&["COM3"]) {
        plug_shell(&m, &by_id, &info.real_path);
    }
    timed_scan(&m, &scan(&["COM3", "COM5"]));
    wait_until("COM3 回到 COM0 READY", || {
        m.com_by_id().get("COM3").map(String::as_str) == Some("COM0")
            && m.state_of("COM0").as_deref() == Some("READY")
    });
}


/// J11：事件密集時不得用掃描次數消耗一秒穩定期；到期即處理，不等保底。
#[test]
fn j11_names_need_one_second_not_two_rapid_scans() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    shell_device(&m, REAL_B);
    start_with(&m, &[]);
    let workers = m.mgr.spawned_worker_count();
    for _ in 0..10 { m.mgr.update_devices(&[board(B, &[], REAL_B)]); }
    assert_eq!(m.mgr.spawned_worker_count(), workers);
    m.clock.advance(Duration::from_millis(999));
    m.mgr.update_devices(&[board(B, &[], REAL_B)]);
    assert_eq!(m.mgr.spawned_worker_count(), workers);
    m.clock.advance(Duration::from_millis(1));
    m.mgr.update_devices(&[board(B, &[], REAL_B)]);
    assert!(m.mgr.spawned_worker_count() > workers);
    assert_eq!(wait_com(&m, B), "COM1");
}

/// 掃描失敗不算穩定快照；過期的穩定期限不可讓 watcher 忙迴圈，三秒上限仍須保留。
#[test]
fn j11_failed_scan_uses_max_wait_instead_of_expired_stability_deadline() {
    use sw_pal::traits::Clock;
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    start_with(&m, &[]);
    m.mgr.update_devices(&[board(B, &[], REAL_B)]);
    let first = m.clock.mono_ns();
    let (_, next) = m.mgr.watcher_maintenance();
    m.clock.advance(Duration::from_secs(1));
    m.mgr.watcher_sender().send(WatcherEvent::ScanFailed(PalError::from_errno(5))).unwrap();
    assert_eq!(next(&crossbeam_channel::never(), None), Some(first + 3_000_000_000));
    m.clock.advance(Duration::from_secs(2));
    m.mgr.watcher_sender().send(WatcherEvent::ScanFailed(PalError::from_errno(5))).unwrap();
    assert_eq!(next(&crossbeam_channel::never(), None), None);
}

/// V053-bab90d6-3：開埠跨過期限，恢復名稱等待必須叫醒已停放的監看者。
#[test]
fn j11_failed_manual_open_notifies_restored_name_deadline() {
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    com1_board_waiting_after_replug(&m);
    let (changed, next) = m.mgr.watcher_maintenance();
    while changed.try_recv().is_ok() {}
    let sid = m.mgr.resolve("COM1").unwrap();
    let attempts = m.serial.open_attempts(REAL_A);
    m.serial.fail_next_open(REAL_A, OpenError::Other(PalError::from_errno(5)));
    m.serial.block_open(REAL_A);
    let mgr = m.mgr.clone();
    let rpc = std::thread::spawn(move || mgr.route(&sid, SessionRequest::DeviceAttach { force: false }, RPC));
    wait_until("開埠取走名稱等待", || m.serial.open_attempts(REAL_A) > attempts);
    m.clock.advance(Duration::from_secs(2));
    assert_eq!(next(&crossbeam_channel::never(), None), None, "開埠在途且無其他維護工作時停放至保底");
    while changed.try_recv().is_ok() {}
    m.serial.release_open(REAL_A);
    let _ = rpc.join().unwrap();
    changed.recv_timeout(Duration::from_secs(2)).expect("恢復過期名稱等待必須通知 watcher");
    assert!(next(&crossbeam_channel::never(), None).is_some());
}

/// V053-bab90d6-5：期限查詢等 manager 時，stop 必須中斷等待。
#[cfg(all(test, unix))]
#[test]
fn j11_watcher_stop_interrupts_maintenance_query_behind_busy_manager() {
    struct Empty;
    impl DeviceSource for Empty {
        fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> { Ok(vec![]) }
        fn watch_dirs(&self) -> Option<Vec<std::path::PathBuf>> { Some(vec![]) }
    }
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    let maintenance = m.mgr.watcher_maintenance();
    let waits = m.clock.subscribe_idle_waits();
    let (entered_tx, entered) = crossbeam_channel::bounded(1);
    let (release, go) = crossbeam_channel::bounded(1);
    let mgr = m.mgr.clone();
    let held = std::thread::spawn(move || mgr.hold_pump_for_test(entered_tx, go));
    entered.recv().unwrap();
    let (tx, rx) = crossbeam_channel::bounded(8);
    let watcher = sw_pal::device_watcher::DeviceWatcher::start_with_maintenance(Box::new(Empty), Duration::from_secs(1), tx, m.clock.clone(), vec![], Some(maintenance));
    assert!(matches!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), WatcherEvent::Tick));
    while waits.recv_timeout(Duration::from_secs(2)).unwrap().0 != "watcher-maintenance-response" {}
    let started = std::time::Instant::now();
    watcher.stop();
    let elapsed = started.elapsed();
    release.send(()).unwrap();
    held.join().unwrap();
    assert!(elapsed < Duration::from_secs(1), "停止不可等 manager 工作：{elapsed:?}");
}

/// J20：manager 忙碌不能阻止事件合併期限到達後的掃描；時鐘維持不動。
#[cfg(all(test, unix))]
#[test]
fn j20_coalesce_scans_at_deadline_while_manager_pump_is_held() {
    struct Observed {
        root: std::path::PathBuf,
        scanned: crossbeam_channel::Sender<()>,
    }
    impl DeviceSource for Observed {
        fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> {
            self.scanned.send(()).unwrap();
            Ok(vec![])
        }
        fn watch_dirs(&self) -> Option<Vec<std::path::PathBuf>> { Some(vec![self.root.clone()]) }
    }
    let m = ManagerRig::with(&yaml_p(), LoadedState::default(), None);
    let root = tempfile::tempdir().unwrap();
    let waits = m.clock.subscribe_idle_waits();
    let (scanned, scans) = crossbeam_channel::unbounded();
    let (tx, _rx) = crossbeam_channel::unbounded();
    let watcher = sw_pal::device_watcher::DeviceWatcher::start_with_maintenance(
        Box::new(Observed { root: root.path().into(), scanned }), Duration::from_secs(1),
        tx, m.clock.clone(), vec![], Some(m.mgr.watcher_maintenance()),
    );
    scans.recv_timeout(Duration::from_secs(30)).unwrap();
    loop {
        let wait = waits.recv_timeout(Duration::from_secs(30)).unwrap();
        if wait == ("device-watcher", Some(Duration::from_secs(30))) { break; }
    }
    let (entered_tx, entered) = crossbeam_channel::bounded(1);
    let (release, go) = crossbeam_channel::bounded(1);
    let mgr = m.mgr.clone();
    let held = std::thread::spawn(move || mgr.hold_pump_for_test(entered_tx, go));
    entered.recv_timeout(Duration::from_secs(30)).unwrap();
    while scans.try_recv().is_ok() {}
    std::fs::write(root.path().join("event"), "a").unwrap();
    // 先確認已開始等 manager，再驗證不釋放 pump 仍有下一次掃描。等待額度取自固定截止，不得超過 50 ms 的合併窗口。
    let budget = loop {
        if let ("watcher-maintenance-response", Some(left)) = waits.recv_timeout(Duration::from_secs(30)).unwrap() { break left; }
    };
    assert!(budget <= Duration::from_millis(50), "J20：等 manager 的額度須在 50 ms 合併窗口內：{budget:?}");
    let result = scans.recv_timeout(Duration::from_secs(1));
    watcher.stop();
    release.send(()).unwrap();
    held.join().unwrap();
    assert!(result.is_ok(), "J20：50 ms 到期必須直接掃描，不等 manager 回覆");
}
