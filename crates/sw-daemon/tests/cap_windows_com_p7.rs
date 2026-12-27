//! P7 Task 19（08-slice23-login-events.md）：原生 Windows COM handle 下的登入、quiet 與事件（B-06；OD-08、OD-11、OD-15）。
//!
//! - daemon 以 throwaway 隔離實例啟動（`support::isolated_env` 的獨立 state／run／wal 目錄），
//!   `SERIALWRAP_TEST_DEVICE_ALLOWLIST` 只列 COMa（OD-11）；peer 端 COMb 由測試以 `support/com_peer.rs` 開啟並扮演 DUT。
//! - 擁有者 host：`SW_TEST_COM_PAIR=COM20:COM21`（com0com `CNCA0`／`CNCB0`）。缺此變數時三案保持 ignored，
//!   gate 對應列為 BLOCKED-OWNER（arch §9.4）。
//! - byte 證據：peer 收到的全部 bytes 與 daemon WAL 的 TX 記錄逐筆比對（相同順序、相同內容）；secret 只出現在 peer 端、
//!   不在 WAL（Python `send_secret(..., log=False)`）。
//! - RPC 走 TCP loopback（Windows daemon 預設 endpoint 型態），埠號由測試挑選後經 `SERIALWRAP_ENDPOINT` 指定。
//! - 平台限制：本檔不得用平台 cfg（`scripts/rust/check_cfg_boundary.py`）；Windows 判定以路徑分隔字元
//!   （同 `event_lifecycle.rs` 的 `on_windows`）。
//!
//! 原生執行：`SW_TEST_COM_PAIR=COM20:COM21 scripts/rust/win-test.sh --caps windows_com --package sw-daemon --test cap_windows_com_p7`
//! （LOCAL-WINDOWS-TODO；Linux 只做建置與 `cargo check --target x86_64-pc-windows-gnu`）。
#![cfg(feature = "test-fakes")]
#![allow(non_snake_case)]
#[path = "support/com_peer.rs"]
mod com_peer;
mod support;
#[path = "support/handoff_cli.rs"]
mod handoff_cli;
#[path = "support/windows_native.rs"]
mod windows_native;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use com_peer::{ComPeer, On, Reaction};
use support::*;
use sw_pal::traits::{EndpointSpec, SockTimeout};
use sw_proto::pyjson::{self, PyValue};

const PROMPT: &str = "root@prplOS:/# ";
const SECRET: &str = "pw";
const BANNER: &[u8] = b"\r\nU-Boot 2024.01\r\nHit any key to stop autoboot:  3 \r\n";

/// 三案共用同一 COM pair（peer 端以 share_mode 0 獨占開啟）：整個測試生命週期持有此鎖，避免 cargo 測試平行
/// 執行時互搶 COMb（審查 P7-cd7acf0-6）。
static COM_PAIR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// COM pair（cap 案例只在明確要求 ignored 測試時執行；缺變數即失敗而非 PASS）＋整案持有的互斥鎖。
fn pair() -> (std::sync::MutexGuard<'static, ()>, String, String) {
    let guard = COM_PAIR_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (a, b) = com_peer::com_pair()
        .expect("cap:windows_com 需設定 SW_TEST_COM_PAIR=COMa:COMb（擁有者 host 為 COM20:COM21）");
    (guard, a, b)
}

fn on_windows() -> bool {
    std::path::MAIN_SEPARATOR == '\\'
}

/// prpl 登入腳本（同 `bb_faketarget` 的登入流程）：空行 → login prompt；帳號 → Password；secret → prompt；
/// `echo X` → `X` 與 prompt（ready probe 的 `__READY__<nonce>` 由 `{rest}` 回放）。
fn prpl_reactions() -> Vec<Reaction> {
    vec![
        Reaction::new(On::Eq(String::new()), "\r\nprplOS login: "),
        Reaction::new(On::Eq("root".into()), "\r\nPassword: "),
        Reaction::new(On::Secret(SECRET.into()), &format!("\r\n{PROMPT}")),
        Reaction::new(
            On::Prefix("echo ".into()),
            &format!("\r\n{{rest}}\r\n{PROMPT}"),
        ),
        Reaction::new(On::Any, &format!("\r\n{PROMPT}")),
    ]
}

struct Rig {
    env: IsolatedEnv,
    port: u16,
    daemon: Option<DaemonProc>,
}

impl Rig {
    fn start(com_a: &str, extra: &[(&str, String)]) -> Rig {
        let env = isolated_env();
        let profile = format!(
            r#"profiles:
  prpl-com:
    platform: prpl
    prompt_regex: "root@prplOS"
    login_regex: "(?mi)login:\\s*$"
    password_regex: "(?mi)password:\\s*$"
    user_env: "SW_TEST_USER"
    pass_env: "SW_TEST_PASS"
    ready_probe: "echo __READY__${{nonce}}"
    timeout_s: 15
targets:
  - com: COM0
    profile: prpl-com
    device_by_id: "{com_a}"
"#
        );
        std::fs::write(env.profile_dir.join("target.yaml"), profile).expect("寫入 profile");
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .map(|a| a.port())
            .expect("挑選 RPC 埠");
        let mut vars: BTreeMap<String, String> = env.vars.clone();
        vars.insert(
            "SERIALWRAP_ENDPOINT".into(),
            format!("tcp://127.0.0.1:{port}"),
        );
        vars.insert("SERIALWRAP_TEST_DEVICE_ALLOWLIST".into(), com_a.to_string());
        vars.insert("SW_TEST_PASS".into(), SECRET.into());
        for (k, v) in extra {
            vars.insert((*k).to_string(), v.clone());
        }
        let endpoint = format!("tcp://127.0.0.1:{port}");
        // 正式 Windows process scan 從 argv 認領 endpoint，不依賴 POSIX 測試範圍 hook。
        let daemon = DaemonProc::spawn_with(&env, &vars, &["--socket", &endpoint]);
        let rig = Rig {
            env,
            port,
            daemon: Some(daemon),
        };
        rig.wait(Duration::from_secs(30), "daemon 回應 health.ping", |r| {
            r.call("health.ping", "{}")["ok"] == true
        });
        rig
    }

    fn call(&self, method: &str, params: &str) -> PyValue {
        let ep = EndpointSpec::Tcp {
            host: "127.0.0.1".into(),
            port: self.port,
        };
        let Ok(mut s) = sw_pal::native()
            .rpc
            .connect(&ep, SockTimeout::Blocking(Duration::from_secs(20)))
        else {
            return PyValue::Null;
        };
        let line = format!("{{\"id\":1,\"method\":\"{method}\",\"params\":{params}}}\n");
        if s.send_all(line.as_bytes()).is_err() {
            return PyValue::Null;
        }
        let (mut out, mut buf) = (Vec::new(), [0u8; 4096]);
        while !out.contains(&b'\n') {
            match s.recv(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
            }
        }
        let text = String::from_utf8_lossy(&out);
        pyjson::loads(text.lines().next().unwrap_or("")).unwrap_or(PyValue::Null)
    }

    fn state(&self) -> PyValue {
        self.call("session.get_state", r#"{"selector":"COM0"}"#)["session"].clone()
    }

    fn wait(&self, limit: Duration, what: &str, mut f: impl FnMut(&Rig) -> bool) {
        let end = Instant::now() + limit;
        while !f(self) {
            assert!(
                Instant::now() < end,
                "等待逾時：{what}；COM0 狀態 {:?}",
                self.state()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn wait_ready(&self) {
        self.wait(Duration::from_secs(60), "COM0 READY", |r| {
            r.state()["state"] == "READY"
        });
    }

    /// WAL 中 COM0 的 TX payload（依 seq 順序串接）。
    fn wal_tx(&self) -> Vec<u8> {
        let path = self.env.wal_dir.join("raw.wal.ndjson");
        let mut rows: Vec<(i64, Vec<u8>)> = std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| pyjson::loads(l).ok())
            .filter(|r| r["dir"] == "TX" && r["com"] == "COM0")
            .map(|r| {
                let seq = r["seq"].as_i64().unwrap_or(0);
                let b64 = r["payload_b64"].as_str().unwrap_or("").to_string();
                (seq, b64_decode(&b64))
            })
            .collect();
        rows.sort_by_key(|(s, _)| *s);
        rows.into_iter().flat_map(|(_, b)| b).collect()
    }

    fn events_log(&self) -> PathBuf {
        PathBuf::from(&self.env.vars["SERIALWRAP_EVENTS_RUNTIME_DIR"]).join("events.ndjson")
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = self.call("daemon.stop", "{}");
        if let Some(mut d) = self.daemon.take() {
            let _ = d.wait(Duration::from_secs(30));
        }
    }
}

/// issue 269：只使用本輪授權的 DUT pair；核心行為不以 /proc 的 holder 清單判斷。
fn issue269_pair() -> (std::sync::MutexGuard<'static, ()>, String, String) {
    assert!(on_windows(), "cap:windows_com 必須在 Windows 原生執行");
    let pair = pair();
    assert_eq!((&pair.1[..], &pair.2[..]), ("COM20", "COM21"), "本案只授權 COM20:COM21");
    pair
}

fn assert_com_available(port: &str, available: bool) {
    use sw_pal::traits::{DevicePath, OpenError, SerialConfig};
    let cfg = SerialConfig::from_uart_profile(115200, 8, "N", 1, "none", false);
    match sw_pal::native().serial.open_exclusive(&DevicePath(port.into()), &cfg) {
        Ok(handle) => {
            let (reader, writer, _, close) = handle.split();
            let receipt = close.close(reader, writer);
            assert!(receipt.closed && receipt.error.is_none(), "探測 handle 必須回收");
            assert!(available, "daemon 持有 COM 時第二次開啟不得成功");
        }
        Err(OpenError::AccessDenied { .. } | OpenError::Held(_)) => {
            assert!(!available, "daemon 退出後 COM 必須可重新獨占開啟");
        }
        Err(error) => panic!("COM 可用性探測發生非占用錯誤：{error:?}"),
    }
}

#[test]
#[ignore = "cap:windows_com"]
fn cap_windows_com__shutdown_releases_uart_before_exit() {
    let (_guard, a, b) = issue269_pair();
    let _peer = ComPeer::open(&b, prpl_reactions());
    let mut rig = Rig::start(&a, &[]);
    rig.wait_ready();
    assert_com_available(&a, false);
    assert_eq!(rig.call("daemon.stop", "{}")["ok"], true);
    let mut old = rig.daemon.take().unwrap();
    assert_eq!(old.wait(Duration::from_secs(60)).code(), Some(0), "{}", old.stderr());
    assert_com_available(&a, true);
}

#[test]
#[ignore = "cap:windows_com"]
fn cap_windows_com__handoff_then_successor_exclusive_uart() {
    let (_guard, a, b) = issue269_pair();
    let _peer = ComPeer::open(&b, prpl_reactions());
    let mut rig = Rig::start(&a, &[]);
    rig.wait_ready();
    assert_com_available(&a, false);
    let vars = {
        let mut vars = rig.env.vars.clone();
        vars.insert("SERIALWRAP_ENDPOINT".into(), format!("tcp://127.0.0.1:{}", rig.port));
        vars.insert("SERIALWRAP_TEST_DEVICE_ALLOWLIST".into(), a.clone());
        vars.insert("SW_TEST_PASS".into(), SECRET.into());
        vars
    };
    let mut contender = DaemonProc::spawn_with(&rig.env, &vars, &[]);
    assert!(!contender.wait(Duration::from_secs(60)).success());
    assert!(contender.stderr().contains("DAEMON_ALREADY_RUNNING"), "{}", contender.stderr());
    assert_com_available(&a, false);
    let cli = handoff_cli::feature_cli_path();
    let (_, manifest) = handoff_cli::feature_bundle(&cli);
    let install = rig.env.root.join("install");
    handoff_cli::seed_install_from_old_bundle(&handoff_cli::old_bundle_dir(), &install);
    let endpoint = format!("tcp://127.0.0.1:{}", rig.port);
    std::fs::write(rig.env.config_dir.join("config.yaml"), format!(
        "supervision_mode: on-demand\nsocket_path: {}\n", windows_native::json(&endpoint))).unwrap();
    let mut cli_vars = handoff_cli::isolated_cli_env(&rig.env, &endpoint, &manifest, &install);
    // Windows 走正式掃描；其他實例的拒絕保護由產品保留。
    cli_vars.remove("SERIALWRAP_TEST_UPDATE_SOCKET");
    cli_vars.insert("SERIALWRAP_TEST_DEVICE_ALLOWLIST".into(), a.clone());
    // env_clear 後補回 Windows OS 及本案的隔離目錄；不讀正式監管項或使用者設定。
    for key in ["SystemRoot", "WINDIR", "TEMP", "TMP"] {
        if let Some(value) = std::env::var_os(key) { cli_vars.insert(key.into(), value.to_string_lossy().into_owned()); }
    }
    for key in ["USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
        let path = rig.env.root.join(key);
        std::fs::create_dir_all(&path).unwrap();
        cli_vars.insert(key.into(), path.to_string_lossy().into_owned());
    }
    let old_pid = rig.daemon.as_ref().unwrap().pid();
    let mut cleanup = windows_native::InstalledSuccessor::new(endpoint.clone(), &install);
    let update = handoff_cli::run_cli(&cli, &cli_vars,
        &["--socket", &endpoint, "setup", "--on-demand"], Duration::from_secs(180));
    let report = handoff_cli::update_report(&update);
    let chain = handoff_cli::handoff_chain(&report);
    assert_eq!(chain.len(), 1, "產品必須回報恰一筆交接鏈：{chain:?}");
    assert_eq!(chain[0].get("pid").and_then(PyValue::as_i64), Some(i64::from(old_pid)));
    assert_eq!(chain[0].get("relaunched"), Some(&PyValue::Bool(false)));
    let token = chain[0].get("token").and_then(PyValue::as_str).unwrap();
    assert!(token.len() == 32 && token.bytes().all(|b| b.is_ascii_hexdigit()));
    assert!(update.status.success() && report.get("ok") == Some(&PyValue::Bool(true)),
        "正式 update 必須成功：{update:?}");
    let start = handoff_cli::update_step(&report, "start_and_verify");
    let Some(PyValue::Dict(detail)) = start.get("detail") else { panic!("start_and_verify 缺 detail：{start:?}"); };
    assert_eq!(detail.get("started"), Some(&PyValue::Bool(true)), "繼任者必須由產品啟動");
    let mut old = rig.daemon.take().unwrap();
    assert_eq!(old.wait(Duration::from_secs(60)).code(), Some(0), "{}", old.stderr());
    let status = handoff_cli::run_cli(&cli, &cli_vars,
        &["--socket", &endpoint, "daemon", "status"], Duration::from_secs(60));
    let new_pid = handoff_cli::daemon_pid(&status).expect("產品回報繼任 PID");
    assert_ne!(new_pid, old_pid);
    cleanup.acquire(new_pid);
    rig.wait_ready();
    // Windows CreateFileW share_mode=0 是核心層互斥：舊行程已退出、新行程 READY，任何重疊開啟都會失敗。
    assert_com_available(&a, false);
    cleanup.stop();
    assert_com_available(&a, true);
}

fn b64_decode(s: &str) -> Vec<u8> {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0u32);
    for c in s.bytes().filter(|&c| c != b'=') {
        let Some(v) = T.iter().position(|&t| t == c) else {
            continue;
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    out
}

/// peer 收到的 bytes 去掉 secret 一行後，須與 WAL TX 串接逐位元組相同；secret 恰出現在 peer 一次、不在 WAL。
fn assert_peer_matches_wal(peer: &[u8], wal: &[u8]) {
    let secret_line = format!("{SECRET}\n").into_bytes();
    let hits: Vec<usize> = peer
        .windows(secret_line.len())
        .enumerate()
        .filter(|(_, w)| *w == &secret_line[..])
        .map(|(i, _)| i)
        .collect();
    assert_eq!(
        hits.len(),
        1,
        "secret 須恰送出一次：{:?}",
        String::from_utf8_lossy(peer)
    );
    assert!(
        !wal.windows(SECRET.len() + 1).any(|w| w == &secret_line[..]),
        "secret 不得寫入 WAL"
    );
    let mut expect = peer[..hits[0]].to_vec();
    expect.extend_from_slice(&peer[hits[0] + secret_line.len()..]);
    // 逐位元組比對；lossy 字串只用於失敗訊息（審查 P7-cd7acf0-2：`\xff` 與 `\xfe` 經 lossy 皆為 U+FFFD）。
    assert!(
        expect == wal,
        "peer bytes 與 WAL TX 不一致：peer {:?} / wal {:?}",
        String::from_utf8_lossy(&expect),
        String::from_utf8_lossy(wal)
    );
}

/// quiet 零 TX 視窗：自 **送出 banner 之前** 的取樣點起，peer 不得收到任何 byte（審查 P7-cd7acf0-3：起點若取在 quiet
/// 狀態可見之後，會漏掉「收到 banner 後、發布 quiet 前」送出的 byte）。
fn assert_zero_tx_since_banner(received: &[u8], mark_before_banner: usize) {
    let after = &received[mark_before_banner.min(received.len())..];
    assert!(
        after.is_empty(),
        "banner 之後 peer 必須收到 0 byte，實際 {:?}",
        String::from_utf8_lossy(after)
    );
}

#[test]
fn peer_wal_oracle_compares_raw_bytes() {
    assert_peer_matches_wal(b"root\npw\nls\n", b"root\nls\n");
    let mismatch = std::panic::catch_unwind(|| assert_peer_matches_wal(b"pw\n\xff", b"\xfe"));
    assert!(mismatch.is_err(), "不同的原始 bytes（\\xff≠\\xfe）不得通過");
}

#[test]
fn zero_tx_window_starts_before_banner() {
    let before: &[u8] = b"root\npw\necho __READY__1\n";
    // 正確實作：banner 前的登入與 probe bytes 不計入。
    assert_zero_tx_since_banner(before, before.len());
    // 錯誤實作：收到 banner 後、發布 quiet 狀態前送出一個 `\n`——以 banner 前的取樣點必須攔下。
    let leaked = [before, b"\n"].concat();
    let caught = std::panic::catch_unwind(|| assert_zero_tx_since_banner(&leaked, before.len()));
    assert!(caught.is_err(), "banner 與 quiet 可見之間的 TX 必須被計入");
}

#[test]
#[ignore = "cap:windows_com"]
fn cap_windows_com__p7_login_ready() {
    let (_com, a, b) = pair();
    let peer = ComPeer::open(&b, prpl_reactions());
    let rig = Rig::start(&a, &[]);
    rig.wait_ready();
    let sub = rig.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"echo P7_COM_OK","source":"agent:cap"}"#,
    );
    assert_eq!(sub["ok"], true, "{sub:?}");
    let cmd_id = sub["cmd_id"].as_str().unwrap_or("").to_string();
    rig.wait(Duration::from_secs(20), "命令完成", |r| {
        r.call("command.get", &format!(r#"{{"cmd_id":"{cmd_id}"}}"#))["command"]["status"] == "done"
    });
    assert!(peer.wait_contains(b"echo P7_COM_OK\n", Duration::from_secs(5)));
    assert_peer_matches_wal(&peer.received(), &rig.wal_tx());
}

#[test]
#[ignore = "cap:windows_com"]
fn cap_windows_com__p7_quiet_banner_zero_tx() {
    let (_com, a, b) = pair();
    let peer = ComPeer::open(&b, prpl_reactions());
    let rig = Rig::start(&a, &[]);
    rig.wait_ready();
    let mark = peer.mark();
    peer.emit(BANNER);
    rig.wait(Duration::from_secs(10), "boot quiet 生效", |r| {
        !r.state()["boot_quiet_remaining_s"].is_null()
    });
    let sub = rig.call(
        "command.submit",
        r#"{"selector":"COM0","cmd":"echo X","source":"agent:cap"}"#,
    );
    assert_eq!(sub["ok"], false, "{sub:?}");
    assert_eq!(sub["error_code"], "AUTOBOOT_QUIET", "{sub:?}");
    std::thread::sleep(Duration::from_secs(3));
    assert_zero_tx_since_banner(&peer.received(), mark);
    assert_peer_matches_wal(&peer.received(), &rig.wal_tx());
}

#[test]
#[ignore = "cap:windows_com"]
fn cap_windows_com__p7_event_fire() {
    let (_com, a, b) = pair();
    let peer = ComPeer::open(&b, prpl_reactions());
    let rig = Rig::start(&a, &[]);
    let marker = rig.env.root.join("ev-fired");
    let tag = format!("swp7com{}", std::process::id());
    let handler = if on_windows() {
        // SC-26：shell handler 走 `cmd.exe /d /s /c`；`rem <tag>` 讓行程樹可辨識。
        format!(
            r#"{{"shell": "echo fired> \"{}\" & rem {tag}"}}"#,
            marker.display().to_string().replace('\\', "\\\\")
        )
    } else {
        format!(
            r#"{{"exec": ["/bin/sh", "-c", "touch '{}'; : {tag}"]}}"#,
            marker.display()
        )
    };
    std::fs::write(
        PathBuf::from(&rig.env.vars["SERIALWRAP_EVENTS_DIR"]).join("o.comfire.json"),
        format!(
            r#"{{"schema_version": 1, "owner": "o", "name": "comfire", "kind": "tool", "selectors": ["COM0"],
                "pattern": {{"kind": "contains", "value": "P7_EVENT_HIT"}}, "handler": {handler}}}"#
        ),
    )
    .expect("寫入事件規則");
    let reload = rig.call("event.reload", "{}");
    assert_eq!(reload["ok"], true, "{reload:?}");
    rig.wait_ready();
    peer.emit(b"\r\nP7_EVENT_HIT\r\n");
    rig.wait(Duration::from_secs(20), "fire_completed", |r| {
        std::fs::read_to_string(r.events_log())
            .unwrap_or_default()
            .lines()
            .any(|l| l.contains("\"fire_completed\""))
    });
    assert!(marker.exists(), "handler 未執行（缺 {}）", marker.display());
    let completed: Vec<PyValue> = std::fs::read_to_string(rig.events_log())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| pyjson::loads(l).ok())
        .filter(|e| e["type"] == "fire_completed")
        .collect();
    assert_eq!(completed.len(), 1, "{completed:?}");
    assert_eq!(completed[0]["exit_code"].as_i64(), Some(0), "{completed:?}");
    // Job 結束後無殘留行程：命令列含 tag 的行程不得存在（Windows 以 PowerShell 查 Win32_Process）。
    if on_windows() {
        let query = format!(
            "@(Get-CimInstance Win32_Process | Where-Object {{ $_.CommandLine -like '*{tag}*' -and $_.Name -ne 'powershell.exe' }}).Count"
        );
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &query])
            .output();
        let n = out.ok().and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse::<u32>()
                .ok()
        });
        assert_eq!(n, Some(0), "handler Job 結束後仍有殘留行程");
    }
    assert_peer_matches_wal(&peer.received(), &rig.wal_tx());
}
