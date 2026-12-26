//! issue 325（BC-38）整合測試：真 `serialwrapd` 行程＋PTY 假板，從 Linux shell 的 `reboot` 跑到 U-Boot 的 `=> `。
//!
//! 假板（下方 `FAKE_UBOOT_PY`，本檔自帶、不依賴也不修改 Python 測試檔）：開機後是 shell（prompt `root@prplOS:/# `，
//! `echo` 真的執行）。收到 `reboot` 時，非同步模式立刻回 prompt（prplOS／OpenWrt 的非同步 reboot），同步模式不回；之後
//! 由測試以指令送出 U-Boot banner 與 autoboot 倒數行。倒數期間收到任意一個位元組就停住、印出 `=> `；倒數不會自己到期
//! （不以時間判定）。
//!
//! 流程（rulings v053 issue 325）：reboot → banner → 帶 `allow_attached` 開 lease（R1：非同步、READY；R3：同步、
//! RECOVERING 的被動等待段）→ 倒數行（R5：不撤銷 lease、不使在途按鍵失效）→ agent 送一個空白鍵 → 假板停在 `=> ` →
//! 關閉 lease → R7：依 U1／U5 收斂為 `ATTACHED`＋`BOOTLOADER_STUCK`。reboot 之後假板只收到 agent 的那一個按鍵（daemon 零 TX）。
//!
//! 判定只看明確事件：RPC 回應、session 狀態、假板的狀態與收到的位元組、daemon 視窗（`interactive_status` 的 screen）；
//! 實時上限只當安全網。假板以 `python3` 的 `pty.openpty` 建立，需要 POSIX 主機（與 `i326_uboot_pty_daemon` 相同）；
//! 測試碼不寫平台 cfg（`scripts/rust/check_cfg_boundary.py`）。
#![cfg(feature = "test-fakes")]

mod support;

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use support::*;
use sw_proto::pyjson::PyValue;

const PROFILE: &str = r#"profiles:
  p:
    platform: shell
    prompt_regex: '(?m)^root@prplOS:.*# '
    ready_probe: "echo __READY__${nonce}"
    bootloader_prompts: ['^=> $', '^U-Boot> $', '^CFE> $']
    timeout_s: 5
targets:
  - com: COM0
    profile: p
    device_by_id: "{device}"
"#;

/// PTY 假板（shell → reboot → U-Boot 倒數 → 收到任意鍵停在 `=> `）。協定：stdin 一行一指令，stdout 一行一回應。
/// 指令：`RX`（回 `RX <hex>`，收到的全部位元組）、`STATE`（回 `STATE <名稱>`）、`BANNER`、`COUNTDOWN`、`EXIT`。
const FAKE_UBOOT_PY: &str = r#"
import os, sys, pty, termios, threading, select, time
by_id, name, mode = sys.argv[1], sys.argv[2], sys.argv[3]
PROMPT = b"\r\nroot@prplOS:/# "
master, slave = pty.openpty()
attrs = termios.tcgetattr(slave)
attrs[0] = 0; attrs[1] = 0; attrs[2] = termios.CREAD | termios.CLOCAL | termios.CS8; attrs[3] = 0
attrs[6][termios.VMIN] = 1; attrs[6][termios.VTIME] = 0
termios.tcsetattr(slave, termios.TCSANOW, attrs)
slave_path = os.ttyname(slave)
link = os.path.join(by_id, name)
os.symlink(slave_path, link)
os.close(slave)
lock = threading.Lock()
st = {"state": "SHELL", "rx": bytearray(), "line": bytearray(), "cr": False}
stop = threading.Event()

def write(data):
    view = memoryview(data)
    while view:
        try:
            n = os.write(master, view)
            view = view[n:]
        except BlockingIOError:
            select.select([], [master], [], 0.05)
        except OSError:
            return

def on_line(line):
    text = line.decode("utf-8", "replace")
    if st["state"] == "SHELL":
        out = line + b"\r\n"
        if text == "reboot":
            st["state"] = "REBOOTING"
            if mode == "async":
                out += PROMPT
            write(out)
            return
        if text.startswith("echo "):
            out += line[5:] + b"\r\n"
        write(out + PROMPT)
    elif st["state"] == "UBOOT":
        if text:
            write(line + b"\r\nUnknown command '" + line + b"' - try 'help'\r\n=> ")
        else:
            write(b"\r\n=> ")

def reader():
    while not stop.is_set():
        r, _, _ = select.select([master], [], [], 0.05)
        if master not in r:
            continue
        try:
            chunk = os.read(master, 4096)
        except OSError:
            # daemon 尚未開啟或已關閉 slave：等它重開。
            time.sleep(0.02)
            continue
        if not chunk:
            time.sleep(0.02)
            continue
        with lock:
            st["rx"].extend(chunk)
            for b in chunk:
                byte = bytes([b])
                if st["state"] == "COUNTDOWN":
                    # 倒數期間任意一個位元組就停住。
                    st["state"] = "UBOOT"
                    write(b"\x08\x08\x08 0 \r\n=> ")
                    continue
                if st["state"] in ("REBOOTING",):
                    continue
                if byte == b"\n" and st["cr"]:
                    st["cr"] = False
                    continue
                st["cr"] = byte == b"\r"
                if byte in (b"\r", b"\n"):
                    line = bytes(st["line"])
                    st["line"].clear()
                    on_line(line)
                else:
                    st["line"].append(b)

threading.Thread(target=reader, daemon=True).start()
print("READY " + slave_path, flush=True)
for raw in sys.stdin:
    cmd = raw.strip()
    if cmd == "RX":
        with lock:
            data = bytes(st["rx"])
        print("RX " + data.hex(), flush=True)
    elif cmd == "STATE":
        with lock:
            print("STATE " + st["state"], flush=True)
    elif cmd == "BANNER":
        with lock:
            write(b"\r\n\r\nU-Boot 2024.04 (Nov 19 2026 - 10:00:00 +0800)\r\n\r\nDRAM:  512 MiB\r\n")
        print("OK", flush=True)
    elif cmd == "COUNTDOWN":
        with lock:
            st["state"] = "COUNTDOWN"
            write(b"Hit any key to stop autoboot:  3 ")
        print("OK", flush=True)
    elif cmd == "EXIT":
        break
stop.set()
try:
    os.unlink(link)
except OSError:
    pass
"#;

struct FakeUboot {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl FakeUboot {
    fn start(by_id_dir: &Path, name: &str, mode: &str) -> (FakeUboot, PathBuf) {
        let mut child = Command::new("python3")
            .arg("-I")
            .arg("-c")
            .arg(FAKE_UBOOT_PY)
            .arg(by_id_dir)
            .arg(name)
            .arg(mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("啟動 PTY 假板（python3）");
        let stdin = child.stdin.take().expect("假板 stdin");
        let mut stdout = BufReader::new(child.stdout.take().expect("假板 stdout"));
        let mut line = String::new();
        stdout.read_line(&mut line).expect("讀取假板就緒行");
        let slave = line
            .strip_prefix("READY ")
            .unwrap_or_else(|| panic!("假板未就緒：{line:?}"))
            .trim()
            .to_string();
        (
            FakeUboot {
                child,
                stdin,
                stdout,
            },
            PathBuf::from(slave),
        )
    }

    fn send(&mut self, cmd: &str) -> String {
        writeln!(self.stdin, "{cmd}").expect("送出假板指令");
        self.stdin.flush().ok();
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("讀取假板回應");
        line.trim_end().to_string()
    }

    fn rx(&mut self) -> Vec<u8> {
        let reply = self.send("RX");
        let hex = reply.strip_prefix("RX ").unwrap_or("");
        (0..hex.len() / 2)
            .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("hex"))
            .collect()
    }

    fn state(&mut self) -> String {
        self.send("STATE")
            .strip_prefix("STATE ")
            .unwrap_or("")
            .to_string()
    }

    fn ok(&mut self, cmd: &str) {
        assert_eq!(self.send(cmd), "OK", "假板 {cmd} 失敗");
    }
}

impl Drop for FakeUboot {
    fn drop(&mut self) {
        let _ = writeln!(self.stdin, "EXIT");
        let _ = self.stdin.flush();
        let _ = self.child.wait();
    }
}

fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    let deadline = Instant::now() + LONG;
    while !cond() {
        assert!(Instant::now() < deadline, "{what}：逾時");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn screen(env: &IsolatedEnv, id: &str) -> String {
    let st = rpc_value(
        &env.socket,
        "session.interactive_status",
        &format!(r#"{{"interactive_id":"{id}","screen_chars":256}}"#),
    );
    st["screen"].as_str().unwrap_or("").to_string()
}

/// `mode`：`async`（prompt 立刻回來，READY）或 `sync`（prompt 不回，RECOVERING）。
fn reboot_to_uboot(mode: &str) {
    let mut env = isolated_env();
    let device = env.by_id_dir.join(TARGET_BY_ID);
    std::fs::write(
        env.profile_dir.join("target.yaml"),
        PROFILE.replace("{device}", &device.display().to_string()),
    )
    .expect("寫入 profiles/target.yaml");
    let (mut board, slave) = FakeUboot::start(&env.by_id_dir, TARGET_BY_ID, mode);
    env.pty_slave = slave;
    let mut daemon = DaemonProc::spawn(&env, &[]);
    wait_socket(&env.socket, LONG);
    wait_ready(&env, "COM0");

    let mark = board.rx().len();
    let reply = submit(&env.socket, "COM0", "reboot");
    assert_eq!(reply["ok"], true, "{mode}：{reply:?}");
    if mode == "async" {
        // 非同步 reboot：READY 維持、開機證據等待中（#162、G8）。
        wait_until("非同步 reboot 後的開機證據等待", || {
            let s = get_state(&env.socket, "COM0");
            s["state"] == "READY"
                && s["ready_reconfirm_pending"] == true
                && !s["boot_evidence_wait_remaining_s"].is_null()
        });
    } else {
        wait_until("同步 reboot 後 RECOVERING", || {
            get_state(&env.socket, "COM0")["state"] == "RECOVERING"
        });
    }
    assert_eq!(board.state(), "REBOOTING", "{mode}：假板已在重開機");
    board.ok("BANNER");
    if mode == "async" {
        wait_until("banner 使 quiet armed", || {
            !get_state(&env.socket, "COM0")["boot_quiet_remaining_s"].is_null()
        });
    }

    // R1／R3：帶 allow_attached 開 lease → 救援 lease、boot_interrupt。
    let open = rpc_value(
        &env.socket,
        "session.interactive_open",
        r#"{"selector":"COM0","owner":"agent","timeout_s":60,"allow_attached":true}"#,
    );
    assert_eq!(
        open["ok"],
        true,
        "{mode}：{open:?}；stderr={}",
        daemon.stderr()
    );
    assert_eq!(open["recovery_mode"], true, "{mode}：{open:?}");
    assert_eq!(open["boot_interrupt"], true, "{mode}：{open:?}");
    let id = open["interactive_id"]
        .as_str()
        .expect("interactive_id")
        .to_string();

    // R5：倒數行不撤銷 lease。
    board.ok("COUNTDOWN");
    wait_until("daemon 視窗已見倒數行", || {
        screen(&env, &id).contains("Hit any key to stop autoboot")
    });
    let send = rpc_value(
        &env.socket,
        "session.interactive_send",
        &format!(r#"{{"interactive_id":"{id}","data":" "}}"#),
    );
    assert_eq!(
        send["ok"], true,
        "{mode}：倒數期間 lease 仍可送鍵：{send:?}"
    );
    wait_until("假板收到按鍵、停在 U-Boot", || {
        board.state() == "UBOOT"
    });
    wait_until("daemon 視窗已見 `=> `", || {
        screen(&env, &id).ends_with("=> ")
    });

    // R7：關閉 lease → 停在 bootloader 依 U1／U5 收斂為 BOOTLOADER_STUCK。
    let close = rpc_value(
        &env.socket,
        "session.interactive_close",
        &format!(r#"{{"interactive_id":"{id}"}}"#),
    );
    assert_eq!(close["ok"], true, "{mode}：{close:?}");
    wait_until("lease 結束後收斂為 BOOTLOADER_STUCK", || {
        get_state(&env.socket, "COM0")["last_error"] == "BOOTLOADER_STUCK"
    });
    let s = get_state(&env.socket, "COM0");
    assert_eq!(s["state"], "ATTACHED", "{mode}：{s:?}");
    assert_eq!(s["last_error"], "BOOTLOADER_STUCK", "{mode}：{s:?}");

    let rx = board.rx();
    let after: Vec<u8> = rx[mark..].to_vec();
    assert_eq!(
        String::from_utf8_lossy(&after),
        "reboot\n ",
        "{mode}：reboot 之後假板只收到 agent 的按鍵（daemon 零 TX）"
    );
    assert_eq!(board.state(), "UBOOT", "{mode}：板子停在 `=> `");
    // 再次確認 daemon 不再送出任何位元組（鎖定中）：狀態查詢之後假板收到的仍不變。
    let s = get_state(&env.socket, "COM0");
    assert_eq!(s["last_error"], PyValue::from("BOOTLOADER_STUCK"), "{s:?}");
    assert_eq!(board.rx().len(), rx.len(), "{mode}：鎖定中零 TX");

    rpc_once(&env.socket, STOP);
    assert_eq!(daemon.wait(LONG).code(), Some(0), "{}", daemon.stderr());
}

/// 非同步 reboot（R1、R5、R7）。改壞 `interactive_open_branches` 的 READY 開機週期分支即紅（回 `recovery_mode:false`）；改壞
/// rx_chunk 的 `Armed` 分支（一律 DF-20）或 `resume_after_boot_lease` 的 bootloader 收斂也紅（兩條皆實測）。
#[test]
fn i325_daemon_async_reboot_to_uboot_prompt() {
    if !require_posix_pty("i325_daemon_async_reboot_to_uboot_prompt") { return; }
    reboot_to_uboot("async");
}

/// 同步 reboot（R3、R5、R7）。改壞 `interactive_open` 的 RECOVERING 判斷即紅（回 SESSION_RECOVERING）；改壞 rx_chunk 的
/// `Armed` 分支或 `resume_after_boot_lease` 的 bootloader 收斂也紅。
#[test]
fn i325_daemon_sync_reboot_to_uboot_prompt() {
    if !require_posix_pty("i325_daemon_sync_reboot_to_uboot_prompt") { return; }
    reboot_to_uboot("sync");
}
