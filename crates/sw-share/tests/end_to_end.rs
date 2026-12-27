#![cfg(all(test, unix))]
#![cfg(feature = "test-fakes")]
//! issue 414 W7：分享端到端。真的 supervisor、閘道、`serialwrap connect`、helper 與 daemon 主迴圈；
//! 板子是 PTY，隧道是本機替身，不連外網、不開真實序列埠。
//!
//! 證據一律取自作業層：`opens.txt` 是 daemon 進入底層開埠的每一次嘗試，`rpc.txt` 是 daemon 收到的每一筆 RPC，
//! 板子自己記下收到的每一個 byte；不以客戶端看到的錯誤推論「沒有派送」。
use serde_json::{json, Value};
use std::{
    fs,
    io::{Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};
use sw_share::wire::{Client, ConnectionCode};
#[path = "support/binaries.rs"]
mod binaries;
#[path = "support/board.rs"]
mod board;
#[path = "support/site.rs"]
mod site;
use board::Board;
use site::*;

const PROFILE: [&str; 5] = ["COM5", "--profile", "op3-template", "--json", "--discard-log"];
const DENIED: &str = "SHARE_INVITE_INVALID";
/// daemon 開始停止時在 `rpc.txt` 留下的一行。
const STOPPING: &str = "(stopping)";

fn lines(path: &Path) -> Vec<String> {
    fs::read_to_string(path).unwrap_or_default().lines().map(str::to_string).collect()
}
/// 一台有 COM5 與 COM6 的分享端電腦。
struct Bench {
    site: Site,
    five: Board,
    six: Board,
}
impl Bench {
    fn new() -> Self {
        let site = Site::with_daemon(binaries::isolated_daemon());
        let bench = Self { site, five: Board::on_pty(), six: Board::on_pty() };
        bench.plug(&[("COM5", "BOARD-A17", &bench.five), ("COM6", "OTHER-B02", &bench.six)]);
        bench
    }
    /// 目前在場的 COM、USB 序號與實際接到的板子；先換接線再換登錄。
    fn plug(&self, rows: &[(&str, &str, &Board)]) {
        let table = |f: &dyn Fn(&(&str, &str, &Board)) -> String| {
            Value::Object(rows.iter().map(|row| (row.0.to_string(), json!(f(row)))).collect()).to_string()
        };
        for (name, text) in [("bin/ttys.json", table(&|r| r.2.port.clone())), ("ports.json", table(&|r| r.1.into()))] {
            // 讀取端隨時可能重讀；整檔替換才不會看到半份。
            fs::write(self.site.at("next"), text).unwrap();
            fs::rename(self.site.at("next"), self.site.at(name)).unwrap();
        }
    }
    fn opens(&self) -> Vec<String> {
        lines(&self.site.at("bin/opens.txt"))
    }
    fn rpc(&self) -> Vec<String> {
        lines(&self.site.at("bin/rpc.txt"))
    }
    fn dispatched(&self, method: &str) -> usize {
        self.rpc().iter().filter(|m| *m == method).count()
    }
    fn flag(&self, name: &str, on: bool) {
        let path = self.site.at("bin").join(name);
        if on { fs::write(path, "").unwrap() } else { fs::remove_file(path).unwrap() }
    }
    fn only_com5_was_opened(&self) {
        let opens = self.opens();
        assert!(!opens.is_empty(), "正向對照：COM5 必須真的開過");
        assert!(opens.iter().all(|dev| dev.trim_start_matches(r"\\.\") == "COM5"), "{opens:?}");
        assert_eq!(self.six.received(), "", "其他 COM 上的板子不得收到任何 byte");
    }
}
/// 受邀者的 Linux 使用者環境；每一個指令都是正式的 `serialwrap`。
struct Guest {
    root: tempfile::TempDir,
    provider: String,
    alias: Option<String>,
}
impl Guest {
    fn new(site: &Site) -> Self {
        Self { root: tempfile::tempdir().unwrap(), provider: site.public().unwrap().to_string(), alias: None }
    }
    fn at(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }
    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command.env_clear().env("HOME", self.root.path()).env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("SERIALWRAP_CONFIG_DIR", self.at("config")).env("SERIALWRAP_STATE_DIR", self.at("state"))
            .env("SERIALWRAP_RUN_DIR", self.at("run")).env("SERIALWRAP_BENCH_STATE", self.at("state/benches.state.json"))
            .env("SERIALWRAP_TEST_SHARE_PROVIDER", &self.provider);
        command
    }
    fn run(&self, args: &[&str], input: &str) -> Value {
        let mut child = self.command(binaries::cli()).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{args:?} {e} {}", String::from_utf8_lossy(&out.stderr)))
    }
    /// 領取連線碼，並等到板子可以收命令。
    fn connect(&mut self, code: &str) -> String {
        let reply = self.run(&["connect", "--code-stdin"], &format!("{code}\n"));
        assert_eq!((&reply["ok"], &reply["com"]), (&json!(true), &json!("COM5")), "{reply}");
        let alias = reply["code"].as_str().unwrap().to_string();
        self.alias = Some(alias.clone());
        eventually("COM5 READY", || self.run(&["--bench", &alias, "session", "list"], "")["sessions"][0]["state"] == "READY");
        alias
    }
    fn submit(&self, com: &str, cmd: &str) -> Value {
        let alias = self.alias.as_ref().unwrap();
        self.run(&["--bench", alias, "cmd", "submit", "--selector", com, "--source", "agent:diag", "--cmd", cmd], "")
    }
    /// 送出一筆命令並取得板子的輸出。
    fn output(&self, cmd: &str) -> String {
        let ticket = self.submit("COM5", cmd);
        let id = ticket["cmd_id"].as_str().unwrap_or_else(|| panic!("{ticket}"));
        let mut last = Value::Null;
        eventually(&format!("{cmd} 完成"), || {
            last = self.run(&["--bench", self.alias.as_ref().unwrap(), "cmd", "status", "--cmd-id", id], "");
            last["command"]["status"] == "done"
        });
        last["command"]["stdout"].as_str().unwrap().to_string()
    }
    fn state(&self) -> Value {
        let alias = self.alias.as_deref();
        let listed = self.run(&["benches"], "");
        listed["benches"].as_array().unwrap().iter().find(|b| b["code"].as_str() == alias).unwrap_or_else(|| panic!("{listed}"))["state"].clone()
    }
}
impl Drop for Guest {
    fn drop(&mut self) {
        if let Some(alias) = self.alias.take() {
            let closed = self.run(&["connect", &alias, "--close"], "");
            assert!(closed["ok"] == true || std::thread::panicking(), "{closed}");
        }
    }
}
/// 本機 Tera Term 的替身。
struct Console(TcpStream, String);
impl Console {
    fn open(url: &Value) -> Self {
        let socket = TcpStream::connect(url.as_str().unwrap().strip_prefix("telnet://127.0.0.1:").map(|p| format!("127.0.0.1:{p}")).unwrap()).unwrap();
        socket.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        Self(socket, String::new())
    }
    fn sees(&mut self, want: &str) {
        let mut buf = [0; 1024];
        eventually(&format!("本機 console 看到 {want}"), || {
            if let Ok(n) = self.0.read(&mut buf) {
                self.1.push_str(&String::from_utf8_lossy(&buf[..n]));
            }
            self.1.contains(want)
        });
    }
}
/// 等到板子可以收命令；daemon 先接上（ATTACHED）、完成探測後才是 READY。
fn ready(client: &mut Client<TcpStream>) {
    eventually("COM5 READY", || client.call(list()).unwrap()["sessions"][0]["state"] == "READY");
}
/// 先看 daemon 收到了什麼，再看受邀端得到的回覆；閘道拒絕後可能直接關閉連線，沒有回覆也算拒絕。
fn never_dispatched(bench: &Bench, before: &[String], replies: Vec<Result<Value, ()>>, why: &str) {
    assert_eq!(bench.rpc(), before, "{why}：daemon 不得收到任何請求");
    for reply in replies.into_iter().flatten() {
        assert_eq!((&reply["ok"], &reply["error_code"]), (&json!(false), &json!(DENIED)), "{why}");
    }
}
fn attempts() -> [Value; 3] {
    [list(), submit("COM5", "sum 6 6"), json!({"method":"command.get","params":{"cmd_id":"x"}})]
}
fn claim(site: &Site, code: &ConnectionCode, resume: &str) -> (Client<TcpStream>, Value) {
    let mut client = dial(site, code).unwrap();
    let reply = client.call(json!({"method":"claim","params":{"share_id":code.share_id,"invite":code.invite,"resume_secret":resume}})).unwrap();
    (client, reply)
}
fn list() -> Value {
    json!({"method":"session.list","params":{}})
}
fn submit(com: &str, cmd: &str) -> Value {
    json!({"method":"command.submit","params":{"selector":com,"cmd":cmd,"source":"agent:x","mode":"line","priority":10,"timeout_s":10.0}})
}

/// Z2 第三項與 A6 前半：正式命令取得輸出，本機 console 同時看到同一段 RX；斷線恢復後沿用同一個代號與 URL。
#[test]
fn guest_command_and_local_console_share_the_same_rx_and_survive_a_transport_cut() {
    let bench = Bench::new();
    let mut share = bench.site.share(&PROFILE);
    let invitation = share.invitation();
    let (text, _) = code_of(&invitation);
    let mut console = Console::open(&invitation["console_url"]);
    let mut guest = Guest::new(&bench.site);
    let alias = guest.connect(&text);

    let output = guest.output("sum 17 25");
    assert!(output.contains("total=42"), "{output}");
    console.sees("total=42");
    assert_eq!(bench.five.ran("sum 17 25"), 1);

    bench.flag("cut", true);
    eventually("代理發現斷線", || guest.state() == "unreachable");
    assert_eq!(guest.submit("COM5", "sum 1 1")["ok"], false);
    bench.flag("cut", false);
    eventually("代理自行恢復", || guest.state() == "connected");
    assert!(guest.output("sum 100 23").contains("total=123"));
    console.sees("total=123");
    assert_eq!((bench.five.ran("sum 1 1"), bench.five.ran("sum 100 23")), (0, 1), "斷線期間的命令不得在恢復後補送");
    assert_eq!(guest.alias.as_ref(), Some(&alias));
    let status = bench.site.json(&["status"]);
    assert_eq!((&status["console_url"], &status["remote"]), (&invitation["console_url"], &json!(true)));

    drop(guest);
    bench.site.json(&["stop", "--discard-log"]);
    assert_eq!(share.finish().0, Some(0));
    bench.only_com5_was_opened();
}

/// Z2 第一項與 A4：占用重試、熱插、惡意方法都不會讓 daemon 對其他 COM 做任何一次開埠嘗試。
#[test]
fn other_ports_get_no_open_attempt_through_retry_hotplug_and_hostile_methods() {
    let bench = Bench::new();
    // 先由別的程式占住 COM5：開埠失敗後要重試，但只能重試 COM5。
    let config = sw_pal::traits::SerialConfig::from_uart_profile(115200, 8, "N", 1, "none", false);
    let holder = sw_pal::native().serial.open_exclusive(&sw_pal::traits::DevicePath(bench.five.port.clone()), &config)
        .unwrap_or_else(|e| panic!("{e:?}"));
    let mut share = bench.site.share(&PROFILE);
    eventually("COM5 被占用時持續重試", || bench.opens().len() >= 3);
    drop(holder);
    let (_, code) = code_of(&share.invitation());
    let (mut guest, reply) = claim(&bench.site, &code, &"c".repeat(64));
    assert_eq!(reply["ok"], true, "{reply}");
    ready(&mut guest);
    assert_eq!(guest.call(submit("COM5", "sum 2 3")).unwrap()["ok"], true, "正向對照：合法請求會到 daemon");
    let before = bench.rpc();

    // 直接點名其他 COM，或呼叫會開埠、改綁、停 daemon 的方法。
    for request in [
        submit("COM6", "sum 4 4"), submit(r"\\.\COM6", "sum 4 4"), submit("COM5/../COM6", "sum 4 4"),
        json!({"method":"session.attach","params":{"selector":"COM6"}}),
        json!({"method":"session.bind","params":{"selector":"COM5","device_by_id":"COM6"}}),
        json!({"method":"session.recover","params":{"selector":"COM6","force":true}}),
        json!({"method":"session.console_attach","params":{"selector":"COM6"}}),
        json!({"method":"device.attach","params":{"selector":"COM6"}}),
        json!({"method":"device.release","params":{"selector":"COM5"}}),
        json!({"method":"daemon.stop","params":{}}),
        json!({"method":"session.list","params":{"selector":"COM6"}}),
    ] {
        assert_eq!(guest.call(request.clone()).unwrap()["ok"], false, "{request}");
    }
    assert_eq!(bench.rpc(), before, "惡意請求一筆都不得到 daemon");

    let seven = Board::on_pty();
    bench.plug(&[("COM5", "BOARD-A17", &bench.five), ("COM6", "OTHER-B02", &bench.six), ("COM7", "NEW-C03", &seven)]);
    let scans = || lines(&bench.site.at("bin/scans.txt")).iter().filter(|l| l.contains("COM7")).count();
    eventually("daemon 看過熱插的 COM7 至少三輪", || scans() >= 3);
    let listed = guest.call(list()).unwrap();
    assert_eq!(listed["sessions"].as_array().unwrap().len(), 1, "{listed}");
    bench.site.json(&["stop", "--discard-log"]);
    assert_eq!(share.finish().0, Some(0));
    bench.only_com5_was_opened();
    assert_eq!(seven.received(), "");
    assert_eq!(bench.five.ran("sum 4 4"), 0);
}

/// Z2 第二項與 A7：沒有授權、碼已用過、逾期、停止後的連線與舊 stream，daemon 一筆請求都沒收到。
#[test]
fn rejected_connections_are_never_dispatched_to_the_daemon() {
    let bench = Bench::new();
    let mut share = bench.site.share(&PROFILE);
    let (_, code) = code_of(&share.invitation());
    let resume = "d".repeat(64);
    // 只有網址、沒有秘密；以及猜測的邀請與續連秘密。
    let before = bench.rpc();
    let guesses = [json!({"method":"claim","params":{"share_id":code.share_id,"invite":"0".repeat(64),"resume_secret":resume}}),
        json!({"method":"resume","params":{"share_id":code.share_id,"resume_secret":resume}})];
    let mut replies = Vec::new();
    for request in attempts() {
        replies.push(dial(&bench.site, &code).unwrap().call(request.clone()));
        // 猜錯之後立刻在同一條連線上再試。
        for guess in &guesses {
            let mut stranger = dial(&bench.site, &code).unwrap();
            replies.extend([stranger.call(guess.clone()), stranger.call(request.clone())]);
        }
    }
    never_dispatched(&bench, &before, replies, "未授權的連線");

    let (mut guest, reply) = claim(&bench.site, &code, &resume);
    assert_eq!(reply["ok"], true, "{reply}");
    ready(&mut guest);
    assert!(bench.rpc().len() > before.len(), "正向對照：同一種請求授權後會到 daemon");
    let before = bench.rpc();
    let mut replies = Vec::new();
    for request in attempts() {
        let (mut second, reply) = claim(&bench.site, &code, &"e".repeat(64));
        replies.extend([Ok(reply), second.call(request)]);
    }
    never_dispatched(&bench, &before, replies, "用過的連線碼");

    // 八小時上限：已授權的舊 stream 也失效，整場隨後結束。
    fs::write(bench.site.at("bin/clock"), (8 * 60 * 60).to_string()).unwrap();
    let late = guest.call(submit("COM5", "sum 6 6"));
    eventually("到了上限自行結束", || share.child.try_wait().unwrap().is_some());
    let (exit, _, log) = share.finish();
    assert_eq!((exit, log.contains("八小時")), (Some(0), true), "{log}");
    let after = bench.rpc();
    assert_eq!(after[before.len()..], [STOPPING], "逾時之後 daemon 沒有再收到任何請求，只有停止");
    assert!(late.as_ref().map_or(true, |r| r["ok"] == false), "{late:?}");
    assert!(guest.call(list()).is_err() && dial(&bench.site, &code).is_err());
    assert_eq!(bench.five.ran("sum 6 6"), 0);
}
#[test]
fn an_invite_left_unused_for_five_minutes_is_never_dispatched() {
    let bench = Bench::new();
    let mut share = bench.site.share(&PROFILE);
    let (_, code) = code_of(&share.invitation());
    let before = bench.rpc();
    fs::write(bench.site.at("bin/clock"), "300").unwrap();
    let mut replies = Vec::new();
    for request in attempts() {
        let (mut late, reply) = claim(&bench.site, &code, &"f".repeat(64));
        replies.extend([Ok(reply), late.call(request)]);
    }
    never_dispatched(&bench, &before, replies, "逾期的連線碼");
    bench.site.json(&["stop", "--discard-log"]);
    assert_eq!(share.finish().0, Some(0));
    assert_eq!(bench.five.ran("sum 6 6"), 0);
}
/// 停止時仍有請求不斷湧入：撤權之後 daemon 收到的只剩 supervisor 的停止命令。
#[test]
fn a_busy_stream_is_cut_off_before_the_daemon_is_told_to_stop() {
    let bench = Bench::new();
    let mut share = bench.site.share(&PROFILE);
    let (_, code) = code_of(&share.invitation());
    let resume = "a1".repeat(32);
    let (mut guest, _) = claim(&bench.site, &code, &resume);
    let base = bench.dispatched("session.list");
    let hammer = std::thread::spawn(move || {
        let mut accepted = 0;
        while guest.call(list()).is_ok_and(|r| r["ok"] == true) {
            accepted += 1;
        }
        // 連線已被撤銷；同一條 stream 再怎麼送都不會成功。
        assert!((0..20).all(|_| !guest.call(submit("COM5", "sum 9 9")).is_ok_and(|r| r["ok"] == true)));
        accepted
    });
    eventually("合法請求正在流動", || bench.dispatched("session.list") > base + 20);
    bench.site.json(&["stop", "--discard-log"]);
    let accepted = hammer.join().unwrap();
    assert_eq!(share.finish().0, Some(0));
    let rpc = bench.rpc();
    assert_eq!(rpc.last().map(String::as_str), Some(STOPPING), "停止之後不得再有任何請求");
    let dispatched = bench.dispatched("session.list") - base;
    assert!((accepted..=accepted + 1).contains(&dispatched), "成功 {accepted} 筆、派送 {dispatched} 筆");
    assert_eq!(bench.five.ran("sum 9 9"), 0);
    assert!(dial(&bench.site, &code).is_err(), "舊入口與續連秘密都沒有地方可用");
    bench.only_com5_was_opened();
}

/// A6 後半：隧道行程結束後 hostname 不會回來；要求重新分享，本機 console 不受影響，舊代號不會接到新的分享。
#[test]
fn losing_the_tunnel_process_asks_for_a_new_share_and_keeps_the_local_console() {
    let bench = Bench::new();
    let mut share = bench.site.share(&PROFILE);
    let invitation = share.invitation();
    let (text, first) = code_of(&invitation);
    let mut console = Console::open(&invitation["console_url"]);
    let mut guest = Guest::new(&bench.site);
    guest.connect(&text);
    assert!(guest.output("sum 20 1").contains("total=21"));

    bench.flag("tunnel-exit", true);
    eventually("遠端授權已撤銷", || bench.site.json(&["status"])["remote"] == false);
    let told = share.log.lock().unwrap().clone();
    assert!(told.contains("請停止後重新分享") && told.contains("本機 console 仍可使用"), "{told}");
    bench.flag("tunnel-exit", false);
    let before = bench.rpc();
    assert_eq!(guest.submit("COM5", "sum 20 2")["ok"], false);
    assert_eq!(bench.rpc(), before, "撤銷之後不得派送");
    console.sees("total=21");
    console.0.write_all(b"sum 20 3\r").unwrap();
    console.sees("total=23");
    assert_eq!(bench.site.json(&["status"])["console_url"], invitation["console_url"]);
    bench.site.json(&["stop", "--discard-log"]);
    assert_eq!(share.finish().0, Some(0));

    // 重新分享會得到另一個入口；舊代號只能明確失敗，不會自己接過去。
    let mut share = bench.site.share(&PROFILE);
    let (_, second) = code_of(&share.invitation());
    assert_ne!(first.host, second.host);
    guest.provider = bench.site.public().unwrap().to_string();
    let before = bench.rpc();
    assert_eq!(guest.submit("COM5", "sum 20 4")["ok"], false);
    assert_eq!(bench.rpc(), before);
    assert_eq!(bench.five.ran("sum 20 4"), 0);
    bench.site.json(&["stop", "--discard-log"]);
    assert_eq!(share.finish().0, Some(0));
}

/// 分享途中同號 COM 換成另一塊板、中間沒有空檔：新板子不會被開啟，分享結束。
#[test]
fn a_board_swapped_during_the_share_is_never_opened() {
    let bench = Bench::new();
    let mut share = bench.site.share(&PROFILE);
    let (_, code) = code_of(&share.invitation());
    let (mut guest, _) = claim(&bench.site, &code, &"b2".repeat(32));
    ready(&mut guest);
    assert_eq!(guest.call(submit("COM5", "sum 30 1")).unwrap()["ok"], true);
    let opens = bench.opens();
    let other = Board::on_pty();
    bench.plug(&[("COM5", "BOARD-B22", &other), ("COM6", "OTHER-B02", &bench.six)]);
    eventually("分享發現換板", || share.log.lock().unwrap().contains("無法證明目前插著的是同一個裝置"));
    assert_eq!(guest.call(submit("COM5", "sum 30 2")).map_or(json!(false), |r| r["ok"].clone()), false);
    bench.site.json(&["stop", "--discard-log"]);
    share.finish();
    assert_eq!(bench.opens(), opens, "換板之後不得再有任何開埠嘗試");
    assert_eq!(other.received(), "");
}

/// 受邀者自己的 daemon：同名 COM5，另一塊板子。
struct Local(Child);
impl Drop for Local {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
/// A9：已有 named tunnel、固定 bench 與同名 COM5 的本機 daemon 時，三者的檔案與計數都不變。
#[test]
fn named_tunnel_fixed_bench_and_a_local_com5_are_left_alone() {
    let bench = Bench::new();
    let local_board = Board::on_pty();
    // 分享端的家目錄與受邀者的家目錄都已有 named tunnel。
    let owner = tempfile::tempdir().unwrap();
    let mut command = bench.site.command(&PROFILE);
    let share_home = owner.path().to_path_buf();
    let mut guest_files = Vec::new();
    let mut keep = |root: &Path, name: &str, text: &str| {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        guest_files.push((path, text.to_string()));
    };
    keep(&share_home, ".cloudflared/config.yml", "tunnel: my-lab\ncredentials-file: /x/my-lab.json\n");
    keep(&share_home, ".cloudflared/my-lab.json", "{\"TunnelSecret\":\"unchanged\"}");
    let mut share = bench.site.start({ command.env("HOME", &share_home); command });
    let (text, _) = code_of(&share.invitation());

    let mut guest = Guest::new(&bench.site);
    let root = guest.root.path().to_path_buf();
    keep(&root, ".cloudflared/config.yml", "tunnel: guest\n");
    keep(&root, "config/benches.yaml", "benches:\n  lab:\n    target: u@relay\n    remote_socket: /run/remote.sock\n    local_port: 49001\n    ssh_opts: []\n    autossh: false\n");
    keep(&root, "profiles/local.yaml", "profiles:\n  p:\n    platform: shell\n    prompt_regex: '.*[$#] $'\n    ready_probe: 'echo __READY__${nonce}'\ntargets:\n  - {com: COM5, profile: p, device_by_id: COM5}\n");
    keep(&root, "ports.json", "{\"COM5\":\"LOCAL-Z99\"}");
    let bin = root.join("bin");
    fs::create_dir(&bin).unwrap();
    fs::copy(binaries::isolated_daemon(), bin.join("serialwrapd")).unwrap();
    fs::write(bin.join("ttys.json"), json!({"COM5": local_board.port}).to_string()).unwrap();
    let _local = Local(guest.command(&bin.join("serialwrapd")).args(["--profile-dir", root.join("profiles").to_str().unwrap()])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    eventually("本機 daemon 的 COM5 就緒", || guest.run(&["session", "list"], "")["sessions"][0]["state"] == "READY");
    let local = || (local_board.received(), lines(&bin.join("rpc.txt")), lines(&bin.join("opens.txt")));
    let before = local();

    let alias = guest.connect(&text);
    assert!(guest.output("sum 40 2").contains("total=42"));
    assert_eq!((bench.five.ran("sum 40 2"), local_board.ran("sum 40 2")), (1, 0));
    let listed = guest.run(&["benches"], "");
    assert!(listed["benches"].as_array().unwrap().iter().any(|b| b["code"] == "lab"), "{listed}");

    // 代理死亡後，帶著代號的命令只能失敗；同名的本機 COM5 不得代收。
    let helper = helpers(&root);
    assert_eq!(helper.len(), 1, "{helper:?}");
    assert!(Command::new("kill").args(["-KILL", &helper[0]]).status().unwrap().success());
    eventually("代理已結束", || helpers(&root).is_empty());
    let refused = guest.submit("COM5", "sum 40 3");
    assert_eq!(refused["ok"], false, "{refused}");
    assert_eq!(local_board.ran("sum 40 3"), 0);
    assert_eq!(guest.run(&["connect", &alias, "--close"], "")["ok"], true);
    guest.alias = None;

    assert_eq!(local(), before, "本機 daemon 的 TX、RPC 與開埠次數都不得改變");
    assert_eq!(guest.run(&["session", "list"], "")["sessions"][0]["state"], "READY", "本機 daemon 仍照常運作");
    bench.site.json(&["stop", "--discard-log"]);
    assert_eq!(share.finish().0, Some(0));
    for (path, text) in guest_files {
        assert_eq!(fs::read_to_string(&path).unwrap(), text, "{}", path.display());
    }
    // 隧道拿到的是空的私有設定與家目錄，看不到使用者既有的 named tunnel。
    let tunnels: Vec<Value> = files(&bench.site.at("bin")).iter().filter(|p| p.file_name().unwrap().to_string_lossy().starts_with("cloudflared."))
        .map(|p| serde_json::from_slice(&fs::read(p).unwrap()).unwrap()).collect();
    assert_eq!(tunnels.len(), 1);
    assert!(!tunnels[0].to_string().contains(share_home.to_str().unwrap()), "{}", tunnels[0]);
}
/// 這個受邀者的背景代理：以它持有的租約檔辨認，不碰其他測試的行程。
fn helpers(root: &Path) -> Vec<String> {
    let shares = root.join("run/shares");
    fs::read_dir("/proc").unwrap().flatten().filter_map(|entry| {
        let pid = entry.file_name().into_string().ok().filter(|n| n.bytes().all(|b| b.is_ascii_digit()))?;
        let exe = fs::read_link(entry.path().join("exe")).ok()?;
        let holds = fs::read_dir(entry.path().join("fd")).ok()?.flatten()
            .any(|fd| fs::read_link(fd.path()).is_ok_and(|file| file.starts_with(&shares) && file.ends_with("lease.lock")));
        (exe.file_name()? == "serialwrap-share-client" && holds).then_some(pid)
    }).collect()
}
