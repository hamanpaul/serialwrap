//! issue 412、420：經真 `Service::rpc` 驗證 YAML target 的帳密不會送到宣告以外的板子，以及改名 target 接手
//! released 列後 `device.attach` 用 YAML 的 passthrough profile、零 TX（rulings v053「issue 412、420」）。
#![cfg(feature = "test-fakes")]
mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use support::*;
use sw_core::state_store::{LoadedState, ReleasedRow};
use sw_pal::fakes::env::FakeEnv;
use sw_pal::fakes::serial::{FakeDevice, FakeSerialBackend};
use sw_pal::traits::DeviceInfo;
use sw_proto::pyjson::{dumps, loads, PyDict, PyValue, RPC_WIRE};

/// `t:COM0` 宣告 usb-A，帳密只設在 target 層。
const CRED_YAML: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    login_regex: 'login: ?$'\n    password_regex: 'Password: ?$'\n    timeout_s: 2.0\ntargets:\n  - {com: COM0, profile: t, alias: gw-A, device_by_id: /s/by-id/usb-A, user_env: GW_A_USER, pass_env: GW_A_PASS}\n";
const OTHER_BY_ID: &str = "/s/by-id/usb-OTHER";
const OTHER_REAL: &str = "/dev/ttyOTHER";
const USER_A: &str = "admin-of-A";
const PASS_A: &str = "secret-of-A";

fn j(d: &PyDict) -> String {
    dumps(&PyValue::Dict(d.clone()), &RPC_WIRE)
}

fn uart(dev: &FakeDevice) -> String {
    String::from_utf8_lossy(&dev.tx_since(0)).into_owned()
}

fn cred_env() -> Arc<FakeEnv> {
    let env = Arc::new(FakeEnv::default());
    {
        let mut v = env.vars.lock().unwrap();
        v.insert("GW_A_USER".into(), USER_A.into());
        v.insert("GW_A_PASS".into(), PASS_A.into());
    }
    env
}

/// 另一塊停在 `login:` 的板子；若收到 A 的帳號會回 Password 提示（讓舊行為把密碼也送出）。
fn other_board(serial: &FakeSerialBackend) -> FakeDevice {
    let other = serial.add_device(OTHER_REAL);
    other.on_tx_reply(b"\n", b"\r\nboardB login: ");
    other.on_tx_reply(b"admin-of-A\n", b"admin-of-A\r\nPassword: ");
    other.on_tx_reply(b"secret-of-A\n", b"\r\nLogin incorrect\r\n");
    other
}

fn other_info() -> (String, DeviceInfo) {
    (
        OTHER_BY_ID.to_string(),
        DeviceInfo {
            usb: None,
            by_id: OTHER_BY_ID.into(),
            real_path: OTHER_REAL.into(),
            aliases: Vec::new(),
        },
    )
}

/// session.list 中 `device_by_id == by_id` 的 session。
fn session_on(r: &ServiceRig, by_id: &str) -> Option<PyDict> {
    match r.call("session.list", "{}").get("sessions") {
        Some(PyValue::List(items)) => items.iter().find_map(|v| match v {
            PyValue::Dict(d) if d.get("device_by_id").and_then(PyValue::as_str) == Some(by_id) => {
                Some(d.clone())
            }
            _ => None,
        }),
        _ => None,
    }
}

fn text(d: &PyDict, k: &str) -> String {
    d.get(k).and_then(PyValue::as_str).unwrap_or("").to_string()
}

/// 等另一塊板取得 session，並再觀察一段時間確定 UART 沒有收到 A 的帳號或密碼。
fn assert_other_board_isolated(r: &ServiceRig, other: &FakeDevice) {
    let deadline = Instant::now() + Duration::from_secs(8);
    while session_on(r, OTHER_BY_ID).is_none() && Instant::now() < deadline {
        if uart(other).contains(PASS_A) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let settle = Instant::now() + Duration::from_secs(1);
    while Instant::now() < settle && !uart(other).contains(PASS_A) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let tx = uart(other);
    let list = j(&r.call("session.list", "{}"));
    assert!(!tx.contains(USER_A), "A 的帳號被送到另一塊板：{tx:?}\nsession.list={list}");
    assert!(!tx.contains(PASS_A), "A 的密碼被送到另一塊板：{tx:?}\nsession.list={list}");
    let s = session_on(r, OTHER_BY_ID).unwrap_or_else(|| panic!("另一塊板沒有 session：{list}"));
    assert_eq!(text(&s, "com"), "COM1", "另一塊板取下一個空 COM：{list}");
    assert_ne!(text(&s, "profile_source"), "yaml-target", "{list}");
    let com0 = r.session("COM0").expect("COM0");
    assert_eq!(text(&com0, "device_by_id"), BY_ID_A, "COM0 仍宣告 usb-A：{list}");
    let state = String::from_utf8_lossy(&r.fs.bytes(STATE_PATH)).into_owned();
    let bound = match loads(&state) {
        Ok(PyValue::Dict(d)) => match d.get("bindings") {
            Some(PyValue::Dict(b)) => b.get("t:COM0").cloned(),
            _ => None,
        },
        _ => None,
    };
    assert_eq!(bound, None, "不得寫入占用的 binding：{state}");
}

/// 熱插：COM0（usb-A）READY 後拔掉，插入停在 `login:` 的另一塊板 → 另一塊板收不到 A 的帳密，取 COM1。
#[test]
fn i420_rpc_hotplugged_other_board_gets_no_target_credentials() {
    let serial = FakeSerialBackend::new();
    let dev_a = serial.add_device(REAL_A);
    install_shell_replies(&dev_a);
    let other = other_board(&serial);
    let r = ServiceRig::build_with_env_serial_console_observers(
        RigSpec {
            yaml: CRED_YAML.to_string(),
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: 1,
            allowlist: None,
            wait_ready: vec!["COM0".into()],
        },
        cred_env(),
        serial.clone(),
        Vec::new(),
    );
    r.mgr.update_devices(&[]);
    r.wait_state("COM0", "DETACHED");
    r.mgr.update_devices(&[other_info()]);
    // BC-34 H1、J11：以原本一秒間隔的第二次掃描確認名稱穩定。
    r.clock.advance(Duration::from_secs(1));
    r.mgr.update_devices(&[other_info()]);
    assert_other_board_isolated(&r, &other);
}

/// 啟動時就已插著：daemon 啟動時 usb-A 不在、只有另一塊板 → 另一塊板收不到 A 的帳密，取 COM1；usb-A 之後插入仍是 COM0。
#[test]
fn i420_rpc_startup_other_board_gets_no_target_credentials() {
    let serial = FakeSerialBackend::new();
    let dev_a = serial.add_device(REAL_A);
    install_shell_replies(&dev_a);
    let other = other_board(&serial);
    let r = ServiceRig::build_with_env_serial_console_observers(
        RigSpec {
            yaml: CRED_YAML.to_string(),
            devices: vec![(OTHER_BY_ID.into(), OTHER_REAL.into())],
            explicit_target_count: 1,
            allowlist: None,
            wait_ready: Vec::new(),
        },
        cred_env(),
        serial.clone(),
        Vec::new(),
    );
    // BC-34 H1、J11：啟動時的初次掃描之後，推進原本一秒間隔再確認名稱穩定。
    r.clock.advance(Duration::from_secs(1));
    r.mgr.update_devices(&[other_info()]);
    assert_other_board_isolated(&r, &other);
    r.mgr.update_devices(&[
        other_info(),
        (
            BY_ID_A.to_string(),
            DeviceInfo {
                usb: None,
                by_id: BY_ID_A.into(),
                real_path: REAL_A.into(),
                aliases: Vec::new(),
            },
        ),
    ]);
    wait_until("usb-A 回到 COM0", || {
        r.session("COM0")
            .is_some_and(|s| text(&s, "device_by_id") == BY_ID_A && text(&s, "state") != "DETACHED")
    });
    assert_eq!(text(&session_on(&r, OTHER_BY_ID).expect("另一塊板"), "com"), "COM1");
}

const RENAMED_YAML: &str = "profiles:\n  pi3-jig:\n    platform: passthrough\n    prompt_regex: '.*'\n    login_regex: '$^'\n    password_regex: '$^'\n    ready_probe: ''\n  prpl-template:\n    platform: prpl\n    prompt_regex: '(?m)^root@prplOS:.*# '\n    login_regex: '(?mi)^login:\\s*$'\n    password_regex: '(?mi)^password:\\s*$'\n    timeout_s: 2.0\ntargets:\n  - {com: COM2, profile: pi3-jig, act_no: 3, alias: pi3+3, device_by_id: /s/by-id/usb-X}\n";

/// issue 412：YAML target 改名後啟動，session.list 對 by-id 只有 YAML 宣告的 session（RELEASED）、COM 不重複；
/// `device.attach COM2` 用 YAML 的 passthrough profile，UART 零 TX。
#[test]
fn i420_rpc_renamed_target_released_row_attach_uses_yaml_profile() {
    const X: &str = "/s/by-id/usb-X";
    const X_REAL: &str = "/fake/tty-X";
    let mut loaded = LoadedState::default();
    loaded.profile_pins.insert(X.into(), "prpl-template".into());
    loaded.released.insert(
        "brcm-template:COM2".into(),
        ReleasedRow {
            by_id: PyValue::Str(X.into()),
            released_by: PyValue::Str("agent:x".into()),
            released_at: PyValue::Str("2026-12-01T00:00:00".into()),
            reason: PyValue::Str("flash".into()),
        },
    );
    let r = ServiceRig::build_with_loaded_state(
        RigSpec {
            yaml: RENAMED_YAML.to_string(),
            devices: vec![(X.into(), X_REAL.into())],
            explicit_target_count: 1,
            allowlist: None,
            wait_ready: Vec::new(),
        },
        loaded,
    );
    std::thread::sleep(Duration::from_millis(300));
    let list = r.call("session.list", "{}");
    let sessions: Vec<PyDict> = match list.get("sessions") {
        Some(PyValue::List(items)) => items
            .iter()
            .filter_map(|v| match v {
                PyValue::Dict(d) => Some(d.clone()),
                _ => None,
            })
            .collect(),
        other => panic!("session.list：{other:?}"),
    };
    let on_x: Vec<&PyDict> = sessions.iter().filter(|s| text(s, "device_by_id") == X).collect();
    assert_eq!(on_x.len(), 1, "同一 by-id 只能有一個 session：{}", j(&list));
    assert_eq!(text(on_x[0], "session_id"), "pi3-jig:COM2", "{}", j(&list));
    assert_eq!(text(on_x[0], "state"), "RELEASED");
    let com2 = sessions.iter().filter(|s| text(s, "com") == "COM2").count();
    assert_eq!(com2, 1, "COM2 名稱不得重複：{}", j(&list));

    let attached = r.call("device.attach", r#"{"selector":"COM2"}"#);
    assert_eq!(attached.get("ok"), Some(&PyValue::Bool(true)), "{}", j(&attached));
    r.wait_state("COM2", "ATTACHED");
    let s = r.session("COM2").expect("COM2");
    assert_eq!(text(&s, "profile"), "pi3-jig", "device.attach 用 YAML 的 profile");
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(r.device(X_REAL).tx_since(0).len(), 0, "passthrough attach 零 TX");
}

/// BC-34 Y12d（daemon 接線，審查 V053-a315d74-2）：經 daemon 的真實啟動順序（`run_with_hooks`：建 manager → 初次掃描 →
/// rank → `update_devices` → bootstrap attach）。state.json 的 0.5.2 override 指向同一塊板的 by-id、YAML 宣告 by-path，
/// 初次掃描兩者同在（裝置來源以 `DeviceInfo.aliases` 帶出 by-path）→ COM0 照宣告值 READY；daemon 的 stderr 沒有 Y7
/// WARNING（含還原命令 `--device-by-id` 的那則），只有清掉 override 的通知。
#[cfg(all(test, unix))]
#[test]
fn i420_rpc_daemon_startup_same_board_legacy_override_has_no_y7_warning() {
    const MODE: &str = "i420-y12d-startup";
    if std::env::var("S21_CHILD").as_deref() == Ok(MODE) {
        let vars = process_vars();
        let by_id = format!("{}/usb-A", vars["SERIALWRAP_BY_ID_DIR"]);
        let by_path = format!("{}/pci-0:1.1", vars["SERIALWRAP_BY_PATH_DIR"]);
        let info = DeviceInfo {
            usb: None,
            by_id: by_id.clone(),
            real_path: "/fake/serialwrap-i420-y12d".into(),
            aliases: vec![by_path.clone()],
        };
        let platform = in_process_platform(&vars, vec![(by_id.clone(), info)], Fixture::ReadyShell);
        // `in_process_platform` 的 target 宣告第一個裝置的鍵（by-id）；改寫成宣告同一塊板的 by-path。
        let profile = std::path::Path::new(&vars["SERIALWRAP_CONFIG_DIR"]).join("profiles").join("inproc.yaml");
        std::fs::write(
            &profile,
            format!(
                "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\ntargets:\n  - {{com: COM0, profile: t, device_by_id: '{by_path}'}}\n"
            ),
        )
        .expect("改寫 in-process profile");
        let mut loaded = LoadedState::default();
        loaded.bindings.insert("t:COM0".into(), by_id.clone());
        std::fs::write(
            std::path::Path::new(&vars["SERIALWRAP_STATE_DIR"]).join("state.json"),
            sw_core::state_store::serialize_state(&loaded),
        )
        .expect("寫入 0.5.2 的 state.json");
        let endpoint = endpoint_from_vars(&vars);
        let client = spawn_stop_guarded_client(endpoint.clone(), move || {
            let deadline = Instant::now() + LONG;
            loop {
                let s = get_state(&endpoint, "COM0");
                if s["state"] == "READY" {
                    assert!(s["device_by_id"] == by_path.as_str(), "COM0 應照宣告值接上：{s:?}");
                    break;
                }
                assert!(Instant::now() < deadline, "COM0 未在時限內 READY：{s:?}");
                std::thread::sleep(Duration::from_millis(50));
            }
            rpc_once(&endpoint, STOP);
        });
        let code = run_with_hooks(vec!["serialwrapd".to_string()], platform, DaemonHooks::default());
        let client_ok = client.join().is_ok();
        std::process::exit(if client_ok { code } else { 101 });
    }
    let env = isolated_env();
    let out = run_child_test(
        "i420_rpc_daemon_startup_same_board_legacy_override_has_no_y7_warning",
        MODE,
        &env,
    );
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    assert!(
        !out.stderr.contains("--device-by-id"),
        "daemon 啟動時同一塊板的舊 override 不得發 Y7：{}",
        out.stderr
    );
    assert!(out.stderr.contains("已清掉 override、照宣告值接上"), "{}", out.stderr);
}
