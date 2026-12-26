//! issue 329（BC-39）端到端：真 `serialwrapd` 行程＋PTY 假 DUT＋兩個真的開著 console slave 的「minicom」替身。
//!
//! 替身（下方 `FAKE_MINICOM_PY`）以 `python3` 開啟 console 的 slave 路徑（`O_RDWR|O_NOCTTY`、raw），在整個測試期間
//! 持有同一個 fd：A 開 `session list` 顯示的 vtty（`minicom -D <vtty>`），B 開 `session.console_attach` 回的 vtty
//! （`serialwrap-minicom` 的路徑，第一個 console、取得 human raw 操作權）。
//!
//! 驗證（issue 329 驗收 a、b）：`device release` → `device attach` 之後，同一個 fd 仍可雙向收發——UART 輸出送到兩個
//! 原本的 fd、B 打的字送到 UART；release 期間兩個 fd 都不斷線，只收到一行說明，期間打的字收回後不會送進板子；
//! `session list` 的 vtty 與 release 前相同。L8：`RELEASED` 期間停止 daemon，行程照常結束（exit 0），保留的 console
//! 隨行程關閉（替身讀到 hangup），沒有殘留。
//!
//! 判定只看明確事件：RPC 回應、session 狀態、替身與假 DUT 收到的位元組；實時上限只當安全網。替身需要 POSIX 主機
//! （與 `i325_boot_interrupt_pty_daemon` 相同）；測試碼不寫平台 cfg（`scripts/rust/check_cfg_boundary.py`）。
#![cfg(feature = "test-fakes")]

mod support;

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use support::*;
use sw_proto::pyjson::PyValue;

/// minicom 替身。協定：stdin 一行一指令，stdout 一行一回應。
/// `RX`（回 `RX <hex>`，自開啟至今收到的全部位元組）、`TX <hex>`（寫入 slave，回 `OK`／`ERR`）、
/// `HUP`（回 `HUP 1`：讀到 EIO／EOF，對端已關閉）、`EXIT`。
const FAKE_MINICOM_PY: &str = r#"
import os, sys, tty, threading, select
fd = os.open(sys.argv[1], os.O_RDWR | os.O_NOCTTY)
tty.setraw(fd)
lock = threading.Lock()
st = {"rx": bytearray(), "hup": False}
stop = threading.Event()

def reader():
    while not stop.is_set():
        try:
            r, _, _ = select.select([fd], [], [], 0.05)
        except (OSError, ValueError):
            break
        if fd not in r:
            continue
        try:
            chunk = os.read(fd, 4096)
        except OSError:
            chunk = b""
        if not chunk:
            with lock:
                st["hup"] = True
            break
        with lock:
            st["rx"].extend(chunk)

threading.Thread(target=reader, daemon=True).start()
print("READY", flush=True)
for raw in sys.stdin:
    cmd = raw.strip()
    if cmd == "RX":
        with lock:
            print("RX " + bytes(st["rx"]).hex(), flush=True)
    elif cmd == "HUP":
        with lock:
            print("HUP " + ("1" if st["hup"] else "0"), flush=True)
    elif cmd.startswith("TX "):
        try:
            os.write(fd, bytes.fromhex(cmd[3:]))
            print("OK", flush=True)
        except OSError as e:
            print("ERR " + str(e), flush=True)
    elif cmd == "EXIT":
        break
stop.set()
"#;

struct FakeMinicom {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl FakeMinicom {
    fn open(slave: &Path) -> FakeMinicom {
        let mut child = Command::new("python3")
            .arg("-I")
            .arg("-c")
            .arg(FAKE_MINICOM_PY)
            .arg(slave)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("啟動 minicom 替身（python3）");
        let stdin = child.stdin.take().expect("替身 stdin");
        let mut stdout = BufReader::new(child.stdout.take().expect("替身 stdout"));
        let mut line = String::new();
        stdout.read_line(&mut line).expect("讀取替身就緒行");
        assert_eq!(line.trim_end(), "READY", "minicom 替身未開啟 {}", slave.display());
        FakeMinicom {
            child,
            stdin,
            stdout,
        }
    }

    fn send(&mut self, cmd: &str) -> String {
        writeln!(self.stdin, "{cmd}").expect("送出替身指令");
        self.stdin.flush().ok();
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("讀取替身回應");
        line.trim_end().to_string()
    }

    fn rx(&mut self) -> Vec<u8> {
        let reply = self.send("RX");
        hex_decode(reply.strip_prefix("RX ").unwrap_or(""))
    }

    fn rx_text(&mut self) -> String {
        String::from_utf8_lossy(&self.rx()).into_owned()
    }

    fn tx(&mut self, data: &[u8]) {
        let hex: String = data.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(self.send(&format!("TX {hex}")), "OK", "替身寫入 slave 失敗");
    }

    fn hup(&mut self) -> bool {
        self.send("HUP") == "HUP 1"
    }
}

impl Drop for FakeMinicom {
    fn drop(&mut self) {
        let _ = writeln!(self.stdin, "EXIT");
        let _ = self.stdin.flush();
        let _ = self.child.wait();
    }
}

fn hex_decode(hex: &str) -> Vec<u8> {
    (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("hex"))
        .collect()
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + LONG;
    while !cond() {
        assert!(Instant::now() < deadline, "{what}：逾時");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// 等 A、B 兩個替身都收到 `needle`；逾時時附上兩邊收到內容的結尾，方便判斷是沒送到還是送到別處。
fn wait_both(what: &str, a: &mut FakeMinicom, b: &mut FakeMinicom, needle: &str) {
    let deadline = Instant::now() + LONG;
    loop {
        let (ra, rb) = (a.rx_text(), b.rx_text());
        if ra.contains(needle) && rb.contains(needle) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "{what}：逾時；A 收到結尾 {:?}；B 收到結尾 {:?}",
            tail(&ra),
            tail(&rb)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn tail(s: &str) -> String {
    let n = s.chars().count();
    s.chars().skip(n.saturating_sub(300)).collect()
}

fn session_vtty(env: &IsolatedEnv) -> PyValue {
    get_state(&env.socket, "COM0")["vtty"].clone()
}

/// 回應本體的鍵（依序；去掉 RPC 外框的 `id` 與 `version`）。
fn keys(v: &PyValue) -> Vec<String> {
    match v {
        PyValue::Dict(d) => d.0.keys().filter(|k| !matches!(k.as_str(), "id" | "version")).cloned().collect(),
        _ => Vec::new(),
    }
}

#[test]
fn i329_daemon_release_attach_keeps_same_pty_fd_bidirectional() {
    if !require_posix_pty("i329_daemon_release_attach_keeps_same_pty_fd_bidirectional") { return; }
    let mut env = isolated_env_with_pty_target();
    let mut daemon = DaemonProc::spawn(&env, &[]);
    wait_socket(&env.socket, LONG);
    wait_ready(&env, "COM0");

    // L7（真 `/proc` 掃描）：沒有人開著 console 時，release 照舊關閉 primary（回覆前 devpts 節點已消失），回應不出現
    // retained_consoles；attach 照舊建新的 primary，回應形狀不變。
    let first_primary = session_vtty(&env).as_str().expect("primary vtty").to_string();
    let count = get_state(&env.socket, "COM0")["console_count"].clone();
    let started = Instant::now();
    let released = rpc_value(
        &env.socket,
        "device.release",
        r#"{"selector":"COM0","source":"agent:i329","reason":"l7"}"#,
    );
    eprintln!("i329：沒有 console 時 release 耗時 {:?}", started.elapsed());
    assert_eq!(released["ok"], true, "{released:?}；stderr={}", daemon.stderr());
    assert_eq!(keys(&released), ["ok", "session", "closed_consoles", "aborted_cmd"], "{released:?}");
    assert_eq!(released["closed_consoles"], count, "{released:?}");
    // release 的回覆不等 hub 處理 critical close（修正前後相同；L2 不得延後交出 UART），hub 被拖慢時
    // （`SERIALWRAP_TEST_SETTLE_DELAY_MS=hub=…`）節點會在回覆後才消失，故在期限內等它消失。
    wait_until("沒人開著的 primary 在 release 後關閉", || !Path::new(&first_primary).exists());
    let attached = rpc_value(&env.socket, "device.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attached["ok"], true, "{attached:?}");
    assert_eq!(keys(&attached), ["ok", "session"], "{attached:?}");
    wait_ready(&env, "COM0");

    // A：`minicom -D <session list 的 vtty>`；B：`serialwrap-minicom`（console_attach 回的 vtty）。
    let list_vtty = session_vtty(&env);
    let list_path = list_vtty.as_str().expect("POSIX bridge 有 primary vtty").to_string();
    let attach = rpc_value(&env.socket, "session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attach["ok"], true, "{attach:?}");
    let b_path = attach["vtty"].as_str().expect("console vtty").to_string();
    let mut a = FakeMinicom::open(Path::new(&list_path));
    let mut b = FakeMinicom::open(Path::new(&b_path));

    let before = submit(&env.socket, "COM0", "echo before329");
    assert_eq!(before["ok"], true, "{before:?}");
    wait_both("release 前 UART 輸出送到兩個 console", &mut a, &mut b, "before329");

    // release：兩個 console 都有人開著 → 保留；回應只多 retained_consoles。
    let started = Instant::now();
    let released = rpc_value(
        &env.socket,
        "device.release",
        r#"{"selector":"COM0","source":"agent:i329","reason":"flash"}"#,
    );
    eprintln!("i329：保留兩個 console 時 release 耗時 {:?}", started.elapsed());
    assert_eq!(released["ok"], true, "{released:?}；stderr={}", daemon.stderr());
    assert_eq!(
        keys(&released),
        ["ok", "session", "closed_consoles", "retained_consoles", "aborted_cmd"],
        "{released:?}"
    );
    assert_eq!(released["retained_consoles"], 2, "{released:?}");
    assert_eq!(released["closed_consoles"], 0, "{released:?}");
    wait_both("兩個 console 收到釋出說明", &mut a, &mut b, "已由 agent:i329 釋出");
    assert_eq!(session_vtty(&env), list_vtty, "RELEASED 期間 vtty 不變");
    let mark = env.target_rx().len();
    b.tx(b"typed-while-released\r");
    a.tx(b"also-typed\r");
    b.tx(b"half");
    assert!(!a.hup() && !b.hup(), "release 期間 minicom 不斷線");

    // attach：沿用保留的 PTY；vtty 與 release 前相同。
    let attached = rpc_value(&env.socket, "device.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attached["ok"], true, "{attached:?}；stderr={}", daemon.stderr());
    wait_ready(&env, "COM0");
    assert_eq!(session_vtty(&env), list_vtty, "收回後 session list 的 vtty 與 release 前相同");
    wait_both("console 顯示已收回", &mut a, &mut b, "已收回");

    // 同一個 fd 雙向：UART 輸出到原本的 fd；B（raw 操作權）打的字送到 UART。
    let after = submit(&env.socket, "COM0", "echo after329");
    assert_eq!(after["ok"], true, "{after:?}");
    wait_both("收回後 UART 輸出送到原本的 fd", &mut a, &mut b, "after329");
    b.tx(b"zz-after-reclaim");
    wait_until("收回後 B 打的字送到 UART", || {
        contains(&env.target_rx()[mark..], b"zz-after-reclaim")
    });
    let tx = env.target_rx()[mark..].to_vec();
    for needle in [&b"typed-while-released"[..], b"also-typed", b"half"] {
        assert!(
            !contains(&tx, needle),
            "RELEASED 期間打的字送進板子：{:?}",
            String::from_utf8_lossy(&tx)
        );
    }

    // L8：RELEASED 期間停止 daemon：行程照常結束，保留的 console 隨行程關閉，不殘留。
    let released = rpc_value(
        &env.socket,
        "device.release",
        r#"{"selector":"COM0","source":"agent:i329","reason":"stop"}"#,
    );
    assert_eq!(released["ok"], true, "{released:?}");
    assert_eq!(released["retained_consoles"], 2, "{released:?}");
    rpc_once(&env.socket, STOP);
    assert_eq!(daemon.wait(LONG).code(), Some(0), "{}", daemon.stderr());
    wait_until("daemon 結束後保留的 console 關閉", || a.hup() && b.hup());
    // L10 的前提：PTY master 關閉後，即使 slave 仍被 minicom 開著，devpts 節點也立即消失（router 據此發現換號）。
    assert!(!Path::new(&b_path).exists(), "master 關閉後 {b_path} 應已消失");
    assert!(!Path::new(&list_path).exists(), "master 關閉後 {list_path} 應已消失");
}

/// `session.console_list` 的 (label, vtty) 列（依回應順序）。
fn console_list_rows(env: &IsolatedEnv) -> Vec<(String, String)> {
    let list = rpc_value(&env.socket, "session.console_list", r#"{"selector":"COM0"}"#);
    assert_eq!(list["ok"], true, "{list:?}");
    let PyValue::List(rows) = &list["consoles"] else {
        panic!("console_list 應含 consoles：{list:?}")
    };
    rows.iter()
        .map(|row| {
            (
                row["label"].as_str().unwrap_or_default().to_string(),
                row["vtty"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// 審查 V053-fbf0baa-1（真 daemon、真 `/proc` 掃描）：`serialwrap-minicom` 的預設流程——只有 console_attach 開的 B 有人開著，
/// `session list` 的哨兵沒人開。哨兵跟著 B 一起保留：release、RELEASED 期間與收回後 vtty 都不變。過了 2 秒 grace 的
/// `console_list` 不得清掉它；B 正常離開（console-detach）後 session 仍 READY、vtty 有效。
#[test]
fn i329_daemon_unheld_sentinel_kept_with_router_console_vtty_unchanged() {
    if !require_posix_pty("i329_daemon_unheld_sentinel_kept_with_router_console_vtty_unchanged") { return; }
    unheld_sentinel_flow(true);
}

/// 審查 V053-145f59a-2：同一流程，但 B 不呼叫 `console-detach` 就消失（minicom 被關掉），由掃描回收；vtty 仍指向存在的
/// PTY，不會停在 B 已消失的路徑。
#[test]
fn i329_daemon_retained_console_killed_after_reclaim_leaves_live_vtty() {
    if !require_posix_pty("i329_daemon_retained_console_killed_after_reclaim_leaves_live_vtty") { return; }
    unheld_sentinel_flow(false);
}

fn unheld_sentinel_flow(detach: bool) {
    let env = isolated_env_with_pty_target();
    let mut daemon = DaemonProc::spawn(&env, &[]);
    wait_socket(&env.socket, LONG);
    wait_ready(&env, "COM0");

    let sentinel_path = session_vtty(&env).as_str().expect("POSIX bridge 有 primary vtty").to_string();
    let attach = rpc_value(&env.socket, "session.console_attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attach["ok"], true, "{attach:?}");
    let b_cid = attach["client_id"].as_str().expect("console client_id").to_string();
    let b_path = attach["vtty"].as_str().expect("console vtty").to_string();
    let mut b = FakeMinicom::open(Path::new(&b_path));

    let released = rpc_value(
        &env.socket,
        "device.release",
        r#"{"selector":"COM0","source":"agent:i329","reason":"router"}"#,
    );
    assert_eq!(released["ok"], true, "{released:?}；stderr={}", daemon.stderr());
    assert_eq!(released["closed_consoles"], 0, "{released:?}");
    assert_eq!(released["retained_consoles"], 2, "哨兵一起保留：{released:?}");
    assert_eq!(session_vtty(&env), PyValue::from(sentinel_path.as_str()), "RELEASED 期間 vtty 不變");
    assert!(Path::new(&sentinel_path).exists());

    let attached = rpc_value(&env.socket, "device.attach", r#"{"selector":"COM0"}"#);
    assert_eq!(attached["ok"], true, "{attached:?}；stderr={}", daemon.stderr());
    wait_ready(&env, "COM0");
    // 等過 STALE_CONSOLE_GRACE_S（2 秒）：`console_list` 會清掉過期且沒人開的非 primary console。
    std::thread::sleep(Duration::from_millis(2_500));
    let rows = console_list_rows(&env);
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.contains(&("primary".to_string(), sentinel_path.clone())), "哨兵不得被清掉：{rows:?}");
    assert!(Path::new(&sentinel_path).exists());
    assert_eq!(session_vtty(&env), PyValue::from(sentinel_path.as_str()), "收回後 vtty 與 release 前相同");
    assert!(Path::new(&b_path).exists(), "保留的 console 路徑不變");
    wait_until("B 顯示已收回", || b.rx_text().contains("已收回"));

    // B 離開：READY 的 session 不會沒有 vtty。
    if detach {
        let detached = rpc_value(
            &env.socket,
            "session.console_detach",
            &format!(r#"{{"selector":"COM0","client_id":"{b_cid}"}}"#),
        );
        assert_eq!(detached["ok"], true, "{detached:?}");
        wait_until("B 的 console 關閉", || b.hup());
    } else {
        drop(b);
        wait_until("沒人開著的 B 被回收", || !Path::new(&b_path).exists());
    }
    let state = get_state(&env.socket, "COM0");
    assert_eq!(state["state"], "READY", "{state:?}");
    assert_eq!(state["vtty"], PyValue::from(sentinel_path.as_str()), "{state:?}");
    assert_eq!(console_list_rows(&env), vec![("primary".to_string(), sentinel_path.clone())]);

    rpc_once(&env.socket, STOP);
    assert_eq!(daemon.wait(LONG).code(), Some(0), "{}", daemon.stderr());
}
