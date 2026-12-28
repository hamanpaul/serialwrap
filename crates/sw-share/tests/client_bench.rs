#![cfg(all(test, unix))]
//! W4：實際 CLI＋helper＋本機 provider＋假 daemon，全程不開 UART。
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use sw_share::{
    wire::{Client, Identity, Server},
    Daemon, DaemonError, Gateway, MonotonicClock,
};
#[path = "support/binaries.rs"]
mod binaries;

struct FakeDaemon {
    calls: Arc<Mutex<Vec<String>>>,
    fail_submit: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
    silent: Arc<AtomicBool>,
    console: TcpStream,
}
impl Daemon for FakeDaemon {
    fn call(&mut self, method: &str, _: Value) -> Result<Value, DaemonError> {
        self.calls.lock().unwrap().push(method.into());
        if self.exited.load(Ordering::SeqCst) {
            return Err(DaemonError::ConfirmedExit);
        }
        if self.silent.load(Ordering::SeqCst) {
            return Err(DaemonError::Unavailable);
        }
        if method == "command.submit" && self.fail_submit.load(Ordering::SeqCst) {
            return Err(DaemonError::Unavailable);
        }
        Ok(match method {
            "session.list" => {
                json!({"ok":true,"sessions":[{"session_id":"s","com":"COM20","state":"READY","platform":"shell"}]})
            }
            "command.submit" => {
                self.console.write_all(b"w4-marker\r\n").unwrap();
                json!({"ok":true,"cmd_id":"ticket"})
            }
            "command.get" => {
                json!({"ok":true,"command":{"cmd_id":"ticket","status":"done","stdout":"w4-marker"}})
            }
            _ => panic!("不應派送 {method}"),
        })
    }
}
/// 單一 fixture 的步驟紀錄；事件由動作本身寫入，搬動呼叫位置時紀錄一定跟著變。
#[derive(Default)]
struct Steps(Vec<&'static str>);
impl Steps {
    fn build_pair(&mut self) {
        let _ = binaries::cli();
        self.0.push("pair_built");
    }
    fn publish(&mut self, gateway: &Gateway, pin: &str) -> String {
        self.0.push("publish_begins");
        gateway.publish("demo.trycloudflare.com", pin, 0).unwrap()
    }
}
struct Fixture {
    steps: Steps,
    root: tempfile::TempDir,
    gateway: Arc<Gateway>,
    server: Server,
    code: String,
    calls: Arc<Mutex<Vec<String>>>,
    provider: String,
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
    alias: Option<String>,
    links: Arc<Mutex<Vec<TcpStream>>>,
    fail_submit: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
    silent: Arc<AtomicBool>,
    console: TcpStream,
}
impl Fixture {
    fn new() -> Self {
        Self::with_server(Server::start)
    }
    fn with_server(start: impl FnOnce(Arc<Gateway>, Identity) -> Result<Server, ()>) -> Self {
        // 冷建置必須早於啟動邀請時鐘與 publish。
        let mut steps = Steps::default();
        steps.build_pair();
        let root = tempfile::tempdir().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let fail_submit = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));
        let silent = Arc::new(AtomicBool::new(false));
        let console_listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let console_tx = TcpStream::connect(console_listener.local_addr().unwrap()).unwrap();
        let (console, _) = console_listener.accept().unwrap();
        console
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let (gateway, creds) = Gateway::new(
            Box::new(FakeDaemon {
                calls: calls.clone(),
                fail_submit: fail_submit.clone(),
                exited: exited.clone(),
                silent: silent.clone(),
                console: console_tx,
            }),
            Arc::new(MonotonicClock::default()),
            "COM20",
            "s",
            true,
        );
        let identity = Identity::generate().unwrap();
        let pin = identity.fingerprint.clone();
        let server = start(gateway.clone(), identity).unwrap();
        let mut client = Client::connect(
            TcpStream::connect(server.address).unwrap(),
            "demo.trycloudflare.com",
            &pin,
        )
        .unwrap();
        assert_eq!(client.call(json!({"method":"probe","params":{"share_id":creds.share_id,"secret":creds.probe}})).unwrap()["ok"], true);
        let code = steps.publish(&gateway, &pin);
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let provider = listener.local_addr().unwrap().to_string();
        let address = server.address;
        let stop = Arc::new(AtomicBool::new(false));
        let quit = stop.clone();
        let links = Arc::new(Mutex::new(Vec::new()));
        let controls = links.clone();
        let worker = std::thread::spawn(move || {
            let mut peers = Vec::new();
            while !quit.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut downstream, _)) => {
                        let Ok(mut upstream) = TcpStream::connect(address) else {
                            let _ = downstream.shutdown(Shutdown::Both);
                            continue;
                        };
                        let mut d = downstream.try_clone().unwrap();
                        let mut u = upstream.try_clone().unwrap();
                        let ctrl = downstream.try_clone().unwrap();
                        controls.lock().unwrap().push(ctrl.try_clone().unwrap());
                        let first = std::thread::spawn(move || {
                            let _ = std::io::copy(&mut downstream, &mut upstream);
                            let _ = upstream.shutdown(Shutdown::Both);
                        });
                        let second = std::thread::spawn(move || {
                            let _ = std::io::copy(&mut u, &mut d);
                            let _ = d.shutdown(Shutdown::Both);
                        });
                        peers.push((ctrl, first, second));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(10))
                    }
                    Err(e) => panic!("{e}"),
                }
            }
            for (ctrl, first, second) in peers {
                let _ = ctrl.shutdown(Shutdown::Both);
                first.join().unwrap();
                second.join().unwrap();
            }
        });
        Self {
            steps,
            root,
            gateway,
            server,
            code,
            calls,
            provider,
            stop,
            worker: Some(worker),
            alias: None,
            links,
            fail_submit,
            exited,
            silent,
            console,
        }
    }
    fn cli(&self, args: &[&str], input: &[u8]) -> std::process::Output {
        let cli = binaries::cli();
        let mut child = Command::new(cli)
            .args(args)
            .env_clear()
            .env("HOME", self.root.path())
            .env("SERIALWRAP_CONFIG_DIR", self.root.path().join("config"))
            .env("SERIALWRAP_STATE_DIR", self.root.path().join("state"))
            .env("SERIALWRAP_RUN_DIR", self.root.path().join("run"))
            .env("SERIALWRAP_BENCH_STATE", self.state_path())
            .env("SERIALWRAP_TEST_SHARE_PROVIDER", &self.provider)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input).unwrap();
        // 只等 CLI；helper 是此測試透過 close 明確回收的背景代理。
        child.wait_with_output().unwrap()
    }
    fn value(&self, args: &[&str]) -> Value {
        let out = self.cli(args, b"");
        serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
            panic!(
                "{args:?} {e} stderr={}",
                String::from_utf8_lossy(&out.stderr)
            )
        })
    }
    fn connect(&mut self) -> String {
        let out = self.cli(
            &["connect", "--code-stdin"],
            format!("{}\n", self.code).as_bytes(),
        );
        let reply: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(out.status.success(), "{reply}");
        assert_eq!(reply["com"], "COM20");
        let alias = reply["code"].as_str().unwrap().to_string();
        self.alias = Some(alias.clone());
        alias
    }
    fn state_path(&self) -> PathBuf {
        self.root.path().join("state/benches.state.json")
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Some(alias) = &self.alias {
            let result = self.value(&["connect", alias, "--close"]);
            assert_eq!(
                result["ok"],
                true,
                "{result}；殘留路徑 {:?}",
                self.root.path().join("run/shares").join(alias)
            );
        }
        self.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            worker.join().unwrap();
        }
        self.server.stop();
    }
}
fn all_files(path: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(path).unwrap() {
        let entry = entry.unwrap();
        let meta = entry.metadata().unwrap();
        if meta.is_dir() {
            all_files(&entry.path(), found);
        } else if meta.is_file() {
            found.push(entry.path());
        }
    }
}
#[test]
#[cfg(feature = "test-fakes")]
fn bench_submit_and_local_telnet_observe_same_marker_cli_helper_provider() {
    let mut f = Fixture::new();
    let alias = f.connect();
    assert_eq!(
        f.value(&["--bench", &alias, "session", "list"])["sessions"][0]["com"],
        "COM20"
    );
    let submit = f.value(&[
        "--bench",
        &alias,
        "cmd",
        "submit",
        "--selector",
        "COM20",
        "--source",
        "agent:diag",
        "--cmd",
        "w4-marker",
    ]);
    assert_eq!(submit["cmd_id"], "ticket", "{submit}");
    let status = f.value(&["--bench", &alias, "cmd", "status", "--cmd-id", "ticket"]);
    assert_eq!(status["command"]["stdout"], "w4-marker", "{status}");
    let mut visible = [0; 11];
    f.console.read_exact(&mut visible).unwrap();
    assert_eq!(&visible, b"w4-marker\r\n");
    assert_eq!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|m| *m == "command.submit")
            .count(),
        1
    );
    let benches = f.value(&["benches"]);
    assert_eq!(benches["benches"][0]["temporary"], true, "{benches}");
    let repeated = f.value(&["connect", &f.code]);
    assert_eq!(repeated["code"], alias);
    assert_eq!(repeated["already_running"], true);
    let mut paths = Vec::new();
    all_files(f.root.path(), &mut paths);
    let decoded = sw_share::wire::ConnectionCode::decode(&f.code).unwrap();
    for path in paths {
        let bytes = std::fs::read(path).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains(&f.code));
        assert!(!text.contains(&decoded.invite));
        assert!(!text.contains("resume_secret"));
    }
    let closed = f.value(&["connect", &alias, "--close"]);
    assert_eq!(closed["ok"], true, "{closed}");
    f.alias = None;
    assert!(!f.value(&["--bench", &alias, "session", "list"])["ok"]
        .as_bool()
        .unwrap());
    assert!(f.value(&["benches"])["benches"]
        .as_array()
        .unwrap()
        .is_empty());
}
#[test]
#[cfg(feature = "test-fakes")]
fn disconnect_diagnosis_requires_authenticated_evidence_revocation_is_not_ended() {
    let mut f = Fixture::new();
    let alias = f.connect();
    f.gateway.revoke();
    let start = Instant::now();
    let state = loop {
        let v = f.value(&["benches"]);
        let state = v["benches"][0]["state"].as_str().unwrap().to_string();
        if state == "revoked" {
            break state;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{v}");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(state, "revoked");
    let before = f.calls.lock().unwrap().len();
    assert_eq!(
        f.value(&["--bench", &alias, "session", "list"])["error_code"],
        "SHARE_INVITE_INVALID"
    );
    assert_eq!(f.calls.lock().unwrap().len(), before);
}

#[test]
#[cfg(feature = "test-fakes")]
fn disconnect_diagnosis_requires_authenticated_evidence_confirmed_daemon_exit() {
    let mut f = Fixture::new();
    let alias = f.connect();
    f.exited.store(true, Ordering::SeqCst);
    assert_eq!(
        f.value(&["--bench", &alias, "session", "list"])["error_code"],
        "SHARE_DAEMON_DOWN"
    );
    assert_eq!(f.value(&["benches"])["benches"][0]["state"], "daemon_down");
    let before = f.calls.lock().unwrap().len();
    assert_eq!(
        f.value(&["--bench", &alias, "session", "list"])["error_code"],
        "SHARE_DAEMON_DOWN"
    );
    assert_eq!(f.calls.lock().unwrap().len(), before);
}

/// 情況表〈daemon 沒有回應時的答覆〉：受邀者經 CLI 與代理看到可重試的錯誤，命令沒有送出，同一個代號稍後照常可用。
#[test]
#[cfg(feature = "test-fakes")]
fn a_silent_daemon_is_retryable_through_the_proxy_and_the_command_is_not_sent() {
    let mut f = Fixture::new();
    let alias = f.connect();
    let submit = ["--bench", &alias, "cmd", "submit", "--selector", "COM20", "--source", "agent:diag", "--cmd", "w4-marker"];
    let sent = |f: &Fixture| f.calls.lock().unwrap().iter().filter(|m| *m == "command.submit").count();
    f.silent.store(true, Ordering::SeqCst);
    for args in [&["--bench", &alias, "session", "list"][..], &submit] {
        let reply = f.value(args);
        assert_eq!((&reply["ok"], &reply["error_code"]), (&json!(false), &json!("SESSION_RECOVERING")), "{reply}");
    }
    assert_eq!(sent(&f), 0);
    assert_eq!(f.value(&["benches"])["benches"][0]["state"], "connected", "daemon 沒有回應不是斷線，也不是撤權");
    f.silent.store(false, Ordering::SeqCst);
    let reply = f.value(&submit);
    assert_eq!((&reply["cmd_id"], sent(&f)), (&json!("ticket"), 1), "{reply}");
}
#[test]
#[cfg(feature = "test-fakes")]
fn disconnect_diagnosis_requires_authenticated_evidence_provider_unreachable() {
    let mut f = Fixture::new();
    let alias = f.connect();
    f.stop.store(true, Ordering::SeqCst);
    f.worker.take().unwrap().join().unwrap();
    let before = f.calls.lock().unwrap().len();
    let reply = f.value(&["--bench", &alias, "session", "list"]);
    assert_eq!(reply["error_code"], "SHARE_TUNNEL_UNREACHABLE", "{reply}");
    let benches = f.value(&["benches"]);
    assert_eq!(benches["benches"][0]["state"], "unreachable", "{benches}");
    assert_eq!(f.calls.lock().unwrap().len(), before);
}

#[test]
#[cfg(feature = "test-fakes")]
fn network_recovers_with_same_alias_and_console_url_proxy_resume() {
    let mut f = Fixture::new();
    let alias = f.connect();
    for socket in f.links.lock().unwrap().drain(..) {
        socket.shutdown(Shutdown::Both).unwrap();
    }
    // 第一筆唯讀操作允許失敗；等待相同代理自行恢復，不重建代理或重用 invite。
    let start = Instant::now();
    let _ = f.value(&["--bench", &alias, "session", "list"]);
    loop {
        let v = f.value(&["--bench", &alias, "session", "list"]);
        if v["ok"] == true {
            assert_eq!(v["sessions"][0]["com"], "COM20");
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(12), "{v}");
        std::thread::sleep(Duration::from_millis(150));
    }
    assert_eq!(f.value(&["benches"])["benches"][0]["code"], alias);
}

#[test]
#[cfg(feature = "test-fakes")]
fn lost_submit_reply_never_replays_tx_proxy() {
    let mut f = Fixture::new();
    let alias = f.connect();
    f.fail_submit.store(true, Ordering::SeqCst);
    let reply = f.value(&[
        "--bench",
        &alias,
        "cmd",
        "submit",
        "--selector",
        "COM20",
        "--cmd",
        "w4-marker",
    ]);
    assert_eq!(reply["error_code"], "SHARE_OUTCOME_UNKNOWN", "{reply}");
    f.fail_submit.store(false, Ordering::SeqCst);
    assert_eq!(f.value(&["--bench", &alias, "session", "list"])["ok"], true);
    assert_eq!(
        f.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|m| *m == "command.submit")
            .count(),
        1
    );
}

#[test]
#[cfg(feature = "test-fakes")]
fn stale_share_alias_cannot_fall_back_to_local_com_crash_and_owned_reap() {
    let f = Fixture::new();
    let mut child = Command::new(env!("CARGO_BIN_EXE_serialwrap-share-client"))
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let setup = json!({"op":"connect","code":f.code,"run_dir":f.root.path().join("run"),"state_path":f.state_path(),"benches_path":f.root.path().join("config/benches.yaml"),"test_provider":f.provider});
    writeln!(child.stdin.take().unwrap(), "{setup}").unwrap();
    let mut line = String::new();
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(child.stdout.take().unwrap()),
        &mut line,
    )
    .unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["ok"], true, "{reply}");
    let alias = reply["code"].as_str().unwrap();
    let decoded = sw_share::wire::ConnectionCode::decode(&f.code).unwrap();
    for filename in ["cmdline", "environ"] {
        let bytes = std::fs::read(format!("/proc/{}/{filename}", child.id())).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(!text.contains(&f.code));
        assert!(!text.contains(&decoded.invite));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    let before = f.calls.lock().unwrap().len();
    let result = f.value(&["--bench", alias, "session", "list"]);
    assert_eq!(result["ok"], false, "{result}");
    assert_eq!(f.calls.lock().unwrap().len(), before);
    assert_eq!(f.value(&["benches"])["benches"][0]["state"], "unreachable");
    assert_eq!(f.value(&["connect", alias, "--close"])["ok"], true);
    assert!(!f.root.path().join("run/shares").join(alias).exists());
}

#[test]
#[cfg(feature = "test-fakes")]
fn stale_share_alias_cannot_fall_back_to_local_com_remember_failure_rolls_back() {
    let f = Fixture::new();
    std::fs::create_dir_all(f.state_path().parent().unwrap()).unwrap();
    let original = b"{\"benches\": {\"B1\": \"tcp://127.0.0.1:49001\"}, \"other\": 42}";
    std::fs::write(f.state_path(), original).unwrap();
    // 只有 lock 的建立失敗；原 state 仍可讀，領取後才遇到寫入障礙。
    std::fs::create_dir(f.root.path().join("state/benches.state.json.lock")).unwrap();
    let out = f.cli(
        &["connect", "--code-stdin"],
        format!("{}\n", f.code).as_bytes(),
    );
    assert!(!out.status.success());
    assert_eq!(std::fs::read(f.state_path()).unwrap(), original);
    let remaining: Vec<_> = std::fs::read_dir(f.root.path().join("run/shares"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .filter(|n| n.to_string_lossy().starts_with("share-"))
        .collect();
    assert!(remaining.is_empty(), "{remaining:?}");
}

/// bench 記憶更新不了時，辨識這個代號所需的目錄與記錄都要留著；排除障礙後，同一個命令就能補清。
#[test]
#[cfg(feature = "test-fakes")]
fn a_close_that_cannot_update_the_bench_memory_can_be_retried() {
    // 鎖檔的位置是目錄時，任何使用者都更新不了；目錄不可寫的情況 root 不受限制，只有一般使用者能模擬。
    for read_only in [false, true] {
        let mut f = Fixture::new();
        let alias = f.connect();
        let (work, state) = (f.root.path().join("run/shares").join(&alias), f.root.path().join("state"));
        let (memory, lock) = (f.state_path(), state.join("benches.state.json.lock"));
        let block = |on: bool| {
            if read_only {
                assert!(Command::new("chmod").arg(if on { "500" } else { "700" }).arg(&state).status().unwrap().success());
            } else if on {
                std::fs::remove_file(&lock).unwrap();
                std::fs::create_dir(&lock).unwrap();
            } else {
                std::fs::remove_dir(&lock).unwrap();
            }
        };
        let remembered = || {
            let state: Value = serde_json::from_slice(&std::fs::read(&memory).unwrap()).unwrap();
            state.get("benches").unwrap_or(&state).get(&alias).is_some()
        };
        block(true);
        if read_only && std::fs::File::create(state.join("probe")).is_ok() {
            block(false);
            return;
        }
        f.alias = None;
        // 第二次時代理早已結束，由命令自己補清；結果必須相同。
        for _ in 0..2 {
            let begun = std::time::Instant::now();
            let reply = f.value(&["connect", &alias, "--close"]);
            let kept = work.join("record.json").exists();
            let listed = f.value(&["benches"]);
            if reply["ok"] == true || !kept {
                block(false);
            }
            assert!(kept, "補清所需的記錄已經不在：{reply}");
            assert_eq!((&reply["ok"], &reply["error_code"]), (&json!(false), &json!("SHARE_CLEANUP_PENDING")), "{reply}");
            let message = reply["message"].as_str().unwrap();
            assert!(message.contains(&format!("connect {alias} --close")) && message.contains("benches.state.json"), "{message}");
            assert!(begun.elapsed() < std::time::Duration::from_secs(20), "已知失敗就不必等到期限");
            assert_eq!((&listed["benches"][0]["code"], &listed["benches"][0]["alive"]), (&json!(alias), &json!(false)), "{listed}");
            assert!(remembered());
        }
        block(false);
        assert_eq!(f.value(&["connect", &alias, "--close"])["ok"], true);
        assert!(!work.exists() && !remembered());
    }
}
/// 清到一半就中斷的代號：沒有記錄檔、也沒有代理，仍要能用同一個命令清掉。
#[test]
#[cfg(feature = "test-fakes")]
fn a_half_removed_share_alias_can_still_be_closed() {
    let f = Fixture::new();
    let alias = "share-0123456789abcdef";
    let shares = f.root.path().join("run/shares");
    std::fs::create_dir_all(shares.parent().unwrap()).unwrap();
    for dir in [&shares, &shares.join(alias)] {
        sw_pal::share_client::private_dir(dir).unwrap();
    }
    let endpoint = shares.join(alias).join("rpc.sock");
    std::fs::write(&endpoint, "").unwrap();
    std::fs::create_dir_all(f.state_path().parent().unwrap()).unwrap();
    std::fs::write(f.state_path(), json!({"benches":{alias:endpoint,"B1":"tcp://127.0.0.1:49001"}}).to_string()).unwrap();
    let reply = f.value(&["connect", alias, "--close"]);
    assert_eq!(reply["ok"], true, "{reply}");
    assert!(!shares.join(alias).exists());
    let state: Value = serde_json::from_slice(&std::fs::read(f.state_path()).unwrap()).unwrap();
    assert_eq!(state, json!({"benches":{"B1":"tcp://127.0.0.1:49001"}}), "只清自己的列");
}
/// 目錄裡的記錄讀不到，或寫的是別的代號：不能證明是這個代號的資源，就不要求停止、不改 bench 記憶、不刪任何檔案。
/// 記錄修正後，同一個命令就能清完。
#[test]
#[cfg(feature = "test-fakes")]
fn closing_an_alias_never_removes_a_record_it_cannot_prove() {
    let f = Fixture::new();
    let shares = f.root.path().join("run/shares");
    std::fs::create_dir_all(shares.parent().unwrap()).unwrap();
    std::fs::create_dir_all(f.state_path().parent().unwrap()).unwrap();
    sw_pal::share_client::private_dir(&shares).unwrap();
    let (other, elsewhere) = ("share-fedcba9876543210", shares.join("share-fedcba9876543210/rpc.sock"));
    let mut wrong = Vec::new();
    for (row, place) in ["代號與 endpoint 都是別人的", "只有代號不同", "只有 endpoint 不同", "內容不完整", "連結指向不存在的位置"].iter().enumerate() {
        let alias = format!("share-{row:016x}");
        let work = shares.join(&alias);
        sw_pal::share_client::private_dir(&work).unwrap();
        let (endpoint, path) = (work.join("rpc.sock"), work.join("record.json"));
        let record = |alias: &str, endpoint: &Path| json!({"alias":alias,"endpoint":endpoint,"share_id":"s","host":"h","pin":"p"}).to_string();
        let own = record(&alias, &endpoint);
        let text = match row {
            0 => record(other, &elsewhere),
            1 => record(other, &endpoint),
            2 => record(&alias, &elsewhere),
            _ => own[..own.len() / 2].to_string(),
        };
        if row == 4 {
            assert!(Command::new("ln").arg("-s").arg(shares.join("missing")).arg(&path).status().unwrap().success());
        } else {
            std::fs::write(&path, &text).unwrap();
        }
        let state = json!({"benches":{&alias:endpoint,"B1":"tcp://127.0.0.1:49001"}}).to_string();
        std::fs::write(f.state_path(), &state).unwrap();
        let listener = sw_pal::share_client::LocalListener::bind(&endpoint).unwrap();

        let reply = f.value(&["connect", &alias, "--close"]);
        let asked = !matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock);
        let kept = path.is_symlink() || std::fs::read_to_string(&path).is_ok_and(|now| now == text);
        let remembered = std::fs::read_to_string(f.state_path()).unwrap() == state;
        let told = reply["error_code"] == "SHARE_CLEANUP_PENDING" && reply["message"].as_str().is_some_and(|m| m.contains(path.to_str().unwrap()));
        if reply["ok"] != false || !told || asked || !kept || !remembered {
            wrong.push(format!("{place}：要求了停止 {asked}、記錄還在 {kept}、記憶不變 {remembered}：{reply}"));
            continue;
        }
        drop(listener);
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, &own).unwrap();
        assert_eq!(f.value(&["connect", &alias, "--close"])["ok"], true, "{place}：修正後要能清完");
        assert!(!work.exists());
        let state: Value = serde_json::from_slice(&std::fs::read(f.state_path()).unwrap()).unwrap();
        assert_eq!(state, json!({"benches":{"B1":"tcp://127.0.0.1:49001"}}));
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
/// 重貼同一個連線碼時，原本的代理剛好結束：不得回報一個已經不能用的代號，也不得留下指向它的記憶。
#[test]
#[cfg(feature = "test-fakes")]
fn an_agent_that_ends_while_being_reused_is_not_reported_as_running() {
    let mut f = Fixture::new();
    let old = "share-0123456789abcdef";
    let shares = f.root.path().join("run/shares");
    std::fs::create_dir_all(shares.parent().unwrap()).unwrap();
    for dir in [&shares, &shares.join(old)] {
        sw_pal::share_client::private_dir(dir).unwrap();
    }
    let endpoint = shares.join(old).join("rpc.sock");
    let code = sw_share::wire::ConnectionCode::decode(&f.code).unwrap();
    let record = json!({"alias":old,"endpoint":endpoint,"share_id":code.share_id,"host":code.host,"pin":code.server_cert_sha256});
    std::fs::write(shares.join(old).join("record.json"), record.to_string()).unwrap();
    let listener = sw_pal::share_client::LocalListener::bind(&endpoint).unwrap();
    let agent = std::thread::spawn(move || {
        let mut stream = loop {
            match listener.accept() {
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(10)),
                stream => break stream.unwrap(),
            }
        };
        stream.timeout(Duration::from_secs(10)).unwrap();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(&mut stream), &mut String::new()).unwrap();
        // 回答之後就不再受理：下一次連線會失敗。
        drop(listener);
        writeln!(stream, "{}", json!({"ok":true,"state":"connected","com":"COM20"})).unwrap();
    });
    let alias = f.connect();
    agent.join().unwrap();
    assert_ne!(alias, old, "已結束的代理不能重用");
    let state: Value = serde_json::from_slice(&std::fs::read(f.state_path()).unwrap()).unwrap();
    let rows: Vec<_> = state.get("benches").unwrap_or(&state).as_object().unwrap().keys().cloned().collect();
    assert_eq!(rows, [alias.clone()]);
    assert_eq!(f.value(&["connect", old, "--close"])["ok"], true);
}

#[test]
#[cfg(feature = "test-fakes")]
fn stale_share_alias_cannot_fall_back_to_local_com_fixed_bench_forget_coexistence() {
    let mut f = Fixture::new();
    std::fs::create_dir_all(f.root.path().join("config")).unwrap();
    std::fs::write(f.root.path().join("config/benches.yaml"), "benches:\n  B1:\n    target: u@relay\n    remote_socket: /run/remote.sock\n    local_port: 49001\n    ssh_opts: []\n    autossh: false\n").unwrap();
    std::fs::create_dir_all(f.state_path().parent().unwrap()).unwrap();
    std::fs::write(
        f.state_path(),
        r#"{"benches":{"B1":"tcp://127.0.0.1:49001"},"other":42}"#,
    )
    .unwrap();
    let alias = f.connect();
    assert_eq!(
        f.value(&["benches"])["benches"].as_array().unwrap().len(),
        2
    );
    // 模擬既有 forget API 完成後的持久化結果；恢復連線只能補自己的列。
    let mut state: Value = serde_json::from_slice(&std::fs::read(f.state_path()).unwrap()).unwrap();
    state["benches"].as_object_mut().unwrap().remove(&alias);
    std::fs::write(f.state_path(), serde_json::to_vec(&state).unwrap()).unwrap();
    assert_eq!(
        f.value(&["--bench", &alias, "session", "list"])["error_code"],
        "BENCH_ENDPOINT_NOT_REMEMBERED"
    );
    assert_eq!(f.value(&["connect", &f.code])["code"], alias);
    assert_eq!(f.value(&["--bench", &alias, "session", "list"])["ok"], true);
    assert_eq!(f.value(&["connect", &alias, "--close"])["ok"], true);
    f.alias = None;
    let remaining: Value = serde_json::from_slice(&std::fs::read(f.state_path()).unwrap()).unwrap();
    assert_eq!(remaining, state);
    assert_eq!(f.value(&["benches"])["benches"][0]["code"], "B1");
}

#[test]
#[cfg(feature = "test-fakes")]
fn stale_share_alias_cannot_fall_back_to_local_com_benches_does_not_hide_helper_failure() {
    let f = Fixture::new();
    let shares = f.root.path().join("run/shares");
    std::fs::create_dir_all(shares.parent().unwrap()).unwrap();
    sw_pal::share_client::private_dir(&shares).unwrap();
    let broken = shares.join("share-0123456789abcdef");
    sw_pal::share_client::private_dir(&broken).unwrap();
    std::fs::write(broken.join("record.json"), "broken").unwrap();
    let reply = f.value(&["benches"]);
    assert_eq!(reply["ok"], false, "{reply}");
    assert_eq!(reply["error_code"], "SHARE_TUNNEL_UNREACHABLE");
}

#[test]
#[cfg(feature = "test-fakes")]
fn disconnect_diagnosis_requires_authenticated_evidence_formal_stop_is_ended() {
    let mut f = Fixture::new();
    let alias = f.connect();
    // 明確插入撤權前的合法派送，等同健康輪詢剛好在取樣與 stop 間完成。
    assert_eq!(f.value(&["--bench", &alias, "session", "list"])["ok"], true);
    f.server.stop();
    // stop 返回後才是撤權後派送量的取樣起點。
    let before = f.calls.lock().unwrap().len();
    let start = Instant::now();
    loop {
        let v = f.value(&["benches"]);
        if v["benches"][0]["state"] == "ended" { break; }
        assert!(start.elapsed() < Duration::from_secs(5), "{v}");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(f.value(&["--bench", &alias, "session", "list"])["error_code"], "SHARE_ENDED");
    assert_eq!(f.calls.lock().unwrap().len(), before);
}

// 固定已派送、尚未寫回的交錯，不能靠 sleep 碰到撤權時機。
#[test]
#[cfg(feature = "test-fakes")]
fn lost_submit_reply_never_replays_tx_formal_stop_preserves_result() {
    for outcome in ["ticket", "unknown", "notice"] {
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let mut f = Fixture::with_server(|g, i| Server::start_with_reply_hook(g, i, Arc::new(move |body, reply| {
            let req: Value = serde_json::from_slice(body).unwrap();
            if req["method"] == "command.submit" {
                if outcome == "notice" { *reply = json!({"ok":false,"error_code":"SHARE_ENDED"}); }
                reached_tx.send(()).unwrap();
                release_rx.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
            }
        })));
        f.fail_submit.store(outcome == "unknown", Ordering::SeqCst);
        let alias = f.connect();
        std::thread::scope(|scope| {
            let root = f.root.path().to_path_buf();
            let code = &alias;
            let submit = scope.spawn(move || {
                let output = Command::new(binaries::cli()).args(["--bench", code, "--retries", "3", "cmd", "submit", "--selector", "COM20", "--source", "agent:test", "--cmd", "echo w4-marker"])
                    .env_clear().env("HOME", &root).env("SERIALWRAP_CONFIG_DIR", root.join("config"))
                    .env("SERIALWRAP_STATE_DIR", root.join("state")).env("SERIALWRAP_RUN_DIR", root.join("run"))
                    .env("SERIALWRAP_BENCH_STATE", root.join("state/benches.state.json")).output().unwrap();
                serde_json::from_slice::<Value>(&output.stdout).unwrap()
            });
            reached_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let gateway = f.gateway.clone();
            assert!(gateway.active(2), "第二條連線已 claim，必須等到 stop 真正撤權");
            // hook 已離開派送鎖；stop 可先撤權，再等待 worker 有界寫回。
            let stop = scope.spawn(|| f.server.stop());
            let deadline = Instant::now() + Duration::from_secs(2);
            while gateway.active(2) {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            release_tx.send(()).unwrap();
            let reply = submit.join().unwrap();
            stop.join().unwrap();
            if outcome != "ticket" { assert_eq!(reply["error_code"], "SHARE_OUTCOME_UNKNOWN", "{reply}"); }
            else { assert_eq!(reply["cmd_id"], "ticket", "{reply}"); }
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while f.value(&["benches"])["benches"][0]["state"] != "ended" {
            assert!(Instant::now() < deadline, "停止通知必須更新 bench 狀態");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(f.value(&["--bench", &alias, "session", "list"])["error_code"], "SHARE_ENDED");
        assert_eq!(f.calls.lock().unwrap().iter().filter(|m| *m == "command.submit").count(), 1);
    }
}

// 固定「已讀完 frame、尚未取鎖」時正式停止先關閉受理；此筆從未派送，bench 必須是 ended。
#[test]
#[cfg(feature = "test-fakes")]
fn stop_revokes_live_and_resuming_peers_request_read_before_stop_is_ended() {
    for method in ["session.list", "command.submit"] {
        let armed = Arc::new(AtomicBool::new(false));
        let (reached_tx, reached_rx) = std::sync::mpsc::channel();
        let arm = armed.clone();
        let mut f = Fixture::with_server(|g, i| {
            let gateway = g.clone();
            Server::start_with_request_hook(g, i, Arc::new(move |peer, body| {
                let req: Value = serde_json::from_slice(body).unwrap();
                if req["method"] != method || !arm.swap(false, Ordering::SeqCst) { return; }
                reached_tx.send(peer).unwrap();
                // 就地等到撤權完成才續行，不經測試執行緒放行，避免耗掉停止的 300 ms 寫回時間。
                let deadline = Instant::now() + Duration::from_secs(5);
                while gateway.active(peer) {
                    assert!(Instant::now() < deadline, "停止沒有撤權");
                    std::thread::yield_now();
                }
            }))
        });
        let alias = f.connect();
        // 領取完成後才啟用；session.list 由代理的健康輪詢自然觸發，submit 由 CLI 觸發。
        armed.store(true, Ordering::SeqCst);
        std::thread::scope(|scope| {
            let root = f.root.path().to_path_buf();
            let code = &alias;
            let submit = (method == "command.submit").then(|| scope.spawn(move || {
                let output = Command::new(binaries::cli()).args(["--bench", code, "--retries", "3", "cmd", "submit", "--selector", "COM20", "--source", "agent:test", "--cmd", "echo w4-marker"])
                    .env_clear().env("HOME", &root).env("SERIALWRAP_CONFIG_DIR", root.join("config"))
                    .env("SERIALWRAP_STATE_DIR", root.join("state")).env("SERIALWRAP_RUN_DIR", root.join("run"))
                    .env("SERIALWRAP_BENCH_STATE", root.join("state/benches.state.json")).output().unwrap();
                serde_json::from_slice::<Value>(&output.stdout).unwrap()
            }));
            let peer = reached_rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(f.gateway.active(peer), "停止前必須是已認證的連線");
            // 唯一的已認證連線停在同步點，此刻起到停止返回都不得再有派送。
            let before = f.calls.lock().unwrap().len();
            f.server.stop();
            assert_eq!(f.calls.lock().unwrap().len(), before, "停止已先關閉受理，{method} 不得派送");
            if let Some(submit) = submit {
                let reply = submit.join().unwrap();
                assert_eq!(reply["error_code"], "SHARE_OUTCOME_UNKNOWN", "{reply}");
            }
        });
        let before = f.calls.lock().unwrap().len();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let v = f.value(&["benches"]);
            let state = v["benches"][0]["state"].as_str().unwrap();
            if state == "ended" { break; }
            assert_eq!(state, "connected", "正式停止不得報成其他狀態：{v}");
            assert!(Instant::now() < deadline, "{v}");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(f.value(&["--bench", &alias, "session", "list"])["error_code"], "SHARE_ENDED");
        assert_eq!(f.calls.lock().unwrap().len(), before);
        assert!(!f.calls.lock().unwrap().iter().any(|m| m == "command.submit"));
    }
}

#[test]
#[cfg(feature = "test-fakes")]
fn invite_deadline_is_exclusive_fixture_prepares_pair_before_publish() {
    let f = Fixture::new();
    // 逐項相等：順序調換、漏掉準備或繞過紀錄都會轉紅，不受其他案例先填入的快取影響。
    assert_eq!(f.steps.0, ["pair_built", "publish_begins"], "不能讓冷建置消耗邀請的五分鐘期限");
}
