//! issue 414 W5：真的 supervisor 執行檔搭配假 `serialwrapd`／假隧道；只用 loopback，不開序列埠、不連外網。
//!
//! 在 Windows 執行交叉編譯的測試檔時，把 `serialwrap-share.exe`、`share_host_fakes.exe` 與測試檔放在同一個
//! Windows 本機目錄，並以 `SW_TEST_SHARE_HOST_DIR` 指定該目錄；未設定時使用 Cargo 建置的路徑。
#![cfg(feature = "test-fakes")]
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Read},
    net::{SocketAddr, TcpStream},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};
use sw_pal::share_host::ProcessMark;
use sw_share::{host::record::Home, wire::{Client, ConnectionCode}};

struct Site(tempfile::TempDir);
fn suffix() -> &'static str {
    std::env::consts::EXE_SUFFIX
}
fn built(name: &str, cargo: &str) -> PathBuf {
    std::env::var_os("SW_TEST_SHARE_HOST_DIR").map_or_else(|| cargo.into(), |dir| Path::new(&dir).join(format!("{name}{}", suffix())))
}
impl Site {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).unwrap();
        for name in ["serialwrapd", "cloudflared"] {
            fs::copy(built("share_host_fakes", env!("CARGO_BIN_EXE_share_host_fakes")), bin.join(format!("{name}{}", suffix()))).unwrap();
        }
        fs::write(bin.join("plan.json"), json!({"com":"COM5"}).to_string()).unwrap();
        let site = Self(temp);
        site.board("BOARD-A17");
        let digest: String = Sha256::digest(fs::read(bin.join(format!("cloudflared{}", suffix()))).unwrap()).iter().map(|b| format!("{b:02x}")).collect();
        site.describe(&digest);
        site
    }
    fn at(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn describe(&self, digest: &str) {
        let site = json!({"base":self.at("work"),"bin":self.at("bin"),"config":self.at("config.yaml"),"ports":self.at("ports.json"),
            "digest":digest,"public":self.at("bin/public")});
        fs::write(self.at("site.json"), site.to_string()).unwrap();
    }
    /// 之後啟動的行程在第幾個步驟之後立即結束；0 為不中斷。
    fn die_after(&self, step: u32) {
        let mut site: Value = serde_json::from_slice(&fs::read(self.at("site.json")).unwrap()).unwrap();
        site["die_after"] = step.into();
        fs::write(self.at("site.json"), site.to_string()).unwrap();
    }
    fn board(&self, serial: &str) {
        fs::write(self.at("ports.json"), json!({"COM5":serial,"COM8":"OTHER-B02"}).to_string()).unwrap();
    }
    fn command(&self, args: &[&str]) -> Command {
        self.command_of(built("serialwrap-share", env!("CARGO_BIN_EXE_serialwrap-share")), args)
    }
    fn command_of(&self, program: PathBuf, args: &[&str]) -> Command {
        let mut command = Command::new(program);
        command.arg("share").args(args).env("SERIALWRAP_TEST_SHARE_SITE", self.at("site.json"))
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    }
    /// 執行到結束；回傳（結束碼、stdout、stderr）。
    fn run(&self, args: &[&str]) -> (i32, String, String) {
        let done = self.command(args).output().unwrap();
        (done.status.code().unwrap_or(-1), String::from_utf8(done.stdout).unwrap(), String::from_utf8(done.stderr).unwrap())
    }
    fn json(&self, args: &[&str]) -> Value {
        let (code, out, err) = self.run(args);
        assert_eq!(code, 0, "{args:?} {out} {err}");
        serde_json::from_str(&out).unwrap()
    }
    fn share(&self, args: &[&str]) -> Share {
        self.start(self.command(args))
    }
    fn start(&self, mut command: Command) -> Share {
        let mut child = command.spawn().unwrap();
        let errors = child.stderr.take().unwrap();
        let log = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let sink = log.clone();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(errors).lines().map_while(Result::ok) {
                sink.lock().unwrap().push_str(&format!("{line}\n"));
            }
        });
        let out = BufReader::new(child.stdout.take().unwrap());
        Share { child, out, log, reader: Some(reader) }
    }
    fn events(&self) -> Vec<String> {
        fs::read_to_string(self.at("bin/events.txt")).unwrap_or_default().lines().map(str::to_string).collect()
    }
    /// 假隧道的公開入口；隧道從未啟動時沒有。
    fn public(&self) -> Option<SocketAddr> {
        fs::read_to_string(self.at("bin/public")).ok()?.parse().ok()
    }
    fn daemons(&self) -> Vec<SocketAddr> {
        self.events().iter().filter_map(|l| l.strip_prefix("daemon ").and_then(|a| a.parse().ok())).collect()
    }
    /// 子程序是否已結束：它們的 listener 是唯一可由外部觀察、且兩個平台相同的證據。
    fn everything_ended(&self) {
        let mut ports = self.daemons();
        ports.extend(self.public());
        for port in ports {
            eventually(&format!("{port} 已關閉"), || TcpStream::connect(port).is_err());
        }
    }
    /// 子程序看得到的 argv 與環境變數。
    fn records(&self) -> String {
        files(&self.at("bin")).into_iter().filter(|p| p.extension().is_some_and(|e| e == "json"))
            .map(|p| fs::read_to_string(p).unwrap()).collect()
    }
}
struct Share {
    child: Child,
    out: BufReader<ChildStdout>,
    log: std::sync::Arc<std::sync::Mutex<String>>,
    reader: Option<std::thread::JoinHandle<()>>,
}
impl Share {
    fn invitation(&mut self) -> Value {
        let mut line = String::new();
        self.out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("{line:?}\n{}", self.log.lock().unwrap()))
    }
    /// 等到結束；回傳（結束碼、其餘 stdout、全部 stderr）。
    fn finish(mut self) -> (Option<i32>, String, String) {
        let mut rest = String::new();
        self.out.read_to_string(&mut rest).unwrap();
        let code = self.child.wait().unwrap().code();
        self.reader.take().unwrap().join().unwrap();
        let log = self.log.lock().unwrap().clone();
        (code, rest, log)
    }
}
impl Drop for Share {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
fn eventually(what: &str, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < end, "逾時：{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        if entry.path().is_dir() { found.extend(files(&entry.path())) } else { found.push(entry.path()) }
    }
    found
}
fn code_of(invitation: &Value) -> (String, ConnectionCode) {
    let text = invitation["connect_command"].as_str().unwrap().strip_prefix("serialwrap connect '").unwrap().strip_suffix('\'').unwrap();
    (text.to_string(), ConnectionCode::decode(text).unwrap())
}
fn dial(site: &Site, code: &ConnectionCode) -> Result<Client<TcpStream>, ()> {
    let socket = TcpStream::connect(site.public().ok_or(())?).map_err(|_| ())?;
    socket.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    Client::connect(socket, &code.host, &code.server_cert_sha256)
}
fn banner(url: &Value) -> String {
    let socket = TcpStream::connect(url.as_str().unwrap().strip_prefix("telnet://").unwrap()).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut line = String::new();
    let _ = BufReader::new(socket).read_line(&mut line);
    line.trim_end().to_string()
}

#[test]
fn secret_never_in_argv_env_logs_state_or_diagnostics_and_stop_leaves_nothing() {
    let site = Site::new();
    let mut share = site.share(&["COM5", "--profile", "op3-template", "--json"]);
    let invitation = share.invitation();
    assert_eq!((&invitation["ok"], &invitation["com"], &invitation["state"]), (&json!(true), &json!("COM5"), &json!("READY")));
    assert_eq!(invitation["capabilities"]["command"], true);
    assert!(invitation["stop_command"].as_str().unwrap().ends_with("share stop"));
    assert!(site.events().iter().any(|e| e == "public connection"), "公布之前必須已從公開入口回環驗證");
    assert!(banner(&invitation["console_url"]).starts_with("board "));

    let (text, code) = code_of(&invitation);
    let mut remote = dial(&site, &code).unwrap();
    let resume = "b".repeat(64);
    let claim = json!({"method":"claim","params":{"share_id":code.share_id,"invite":code.invite,"resume_secret":resume}});
    assert_eq!(remote.call(claim).unwrap()["ok"], true);
    let listed = remote.call(json!({"method":"session.list","params":{}})).unwrap();
    assert_eq!(listed["sessions"][0]["com"], "COM5");

    let status = site.json(&["status"]);
    assert_eq!((&status["active"], &status["com"], &status["phase"], &status["remote"]), (&json!(true), &json!("COM5"), &json!("sharing"), &json!(true)));
    // 第二場分享在碰到任何 COM 之前就被拒絕。
    let (refused, out, _) = site.run(&["COM8"]);
    assert_eq!(refused, 1);
    assert!(out.contains("SHARE_CLEANUP_PENDING"), "{out}");
    assert_eq!(site.daemons().len(), 1);
    let on_disk: String = files(&site.at("work")).iter().map(|p| String::from_utf8_lossy(&fs::read(p).unwrap_or_default()).into_owned()).collect();

    let kept = site.at("rx.log");
    let done = site.json(&["stop", "--keep-log", kept.to_str().unwrap()]);
    assert_eq!(done["log"], kept.to_str().unwrap());
    assert_eq!(fs::read(&kept).unwrap(), b"boot log\n");
    let (exit, rest, log) = share.finish();
    assert_eq!(exit, Some(0), "{log}");
    assert_eq!(rest, "", "stdout 只有一份 JSON");
    site.everything_ended();
    assert!(dial(&site, &code).is_err());
    assert_eq!(site.events().last().map(String::as_str), Some("release gateway_open=false"), "先撤權，才要求 daemon 釋放 COM");
    let left: Vec<_> = files(&site.at("work")).into_iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(left, ["lock"], "只留下跨行程鎖檔");

    for (place, content) in [("argv／環境變數", site.records()), ("工作目錄", on_disk), ("診斷", log), ("狀態", status.to_string()), ("停止結果", done.to_string())] {
        for secret in [text.as_str(), &code.invite, &code.share_id, &resume, &code.host] {
            assert!(!content.contains(secret), "{place} 不得含連線碼或其內容");
        }
    }
    assert_eq!(site.json(&["stop"])["ok"], true, "重複停止是成功的無動作");
    assert_eq!(site.json(&["status"])["active"], false);
}
#[test]
fn killed_supervisor_leaves_no_process_and_log_can_be_settled_later() {
    let site = Site::new();
    let mut share = site.share(&["COM5", "--json"]);
    let invitation = share.invitation();
    assert_eq!(invitation["capabilities"]["command"], false, "未指定 profile 時遠端只能觀看");
    let (_, code) = code_of(&invitation);
    share.child.kill().unwrap();
    share.child.wait().unwrap();
    site.everything_ended();
    assert!(dial(&site, &code).is_err());
    let status = site.json(&["status"]);
    assert_eq!((&status["active"], &status["log_pending"], &status["com"]), (&json!(false), &json!(true), &json!("COM5")));
    let (refused, out, _) = site.run(&["COM5"]);
    assert_eq!((refused, out.contains("SHARE_CLEANUP_PENDING")), (1, true), "{out}");
    let (undecided, out, _) = site.run(&["stop"]);
    assert_eq!((undecided, out.contains("--keep-log")), (1, true), "沒有終端時要說明怎麼選：{out}");
    assert_eq!(site.json(&["stop", "--discard-log"])["ok"], true);
    assert_eq!(site.daemons().len(), 1);
    assert_eq!(site.json(&["status"])["log_pending"], false);
}
#[test]
fn board_swapped_before_the_daemon_is_ready_is_never_published() {
    // 使用者選定的板、隔離 daemon 接上時的板；空字串是認不出 USB 身分。
    for (chosen, attached) in [("BOARD-A17", "BOARD-B22"), ("BOARD-A17", ""), ("", "BOARD-B22")] {
        let site = Site::new();
        site.board(chosen);
        fs::write(site.at("bin/hold"), "").unwrap();
        let mut share = site.share(&["COM5", "--profile", "op3-template", "--json", "--discard-log"]);
        eventually("隔離 daemon 已啟動", || site.daemons().len() == 1);
        site.board(attached);
        fs::remove_file(site.at("bin/hold")).unwrap();
        let answer = share.invitation();
        assert_eq!(answer["error_code"], "SHARE_DEVICE_EXCLUDED", "{chosen:?}→{attached:?}：{answer}");
        assert_eq!(share.finish().0, Some(1));
        assert!(site.public().is_none(), "核對身分之前不得啟動隧道");
        site.everything_ended();
    }
}
#[test]
fn stop_log_disposition_is_retryable_latest_explicit_choice_wins() {
    let site = Site::new();
    let kept = site.at("late.log");
    let mut share = site.share(&["COM5", "--json", "--discard-log"]);
    share.invitation();
    let done = site.json(&["stop", "--keep-log", kept.to_str().unwrap()]);
    assert_eq!(done["log"], kept.to_str().unwrap(), "停止時明確要求保留，不得依啟動時的選項丟棄：{done}");
    assert_eq!(fs::read(&kept).unwrap(), b"boot log\n");
    let (exit, _, log) = share.finish();
    assert_eq!(exit, Some(0), "{log}");
    // 停止時沒有指定，仍依啟動時的選項處置。
    let mut share = site.share(&["COM5", "--json", "--discard-log"]);
    share.invitation();
    assert_eq!(site.json(&["stop"])["ok"], true);
    assert_eq!(share.finish().0, Some(0));
    assert_eq!(site.json(&["status"])["log_pending"], false);
    site.everything_ended();
}
#[test]
fn stop_log_disposition_is_retryable_reported_log_exists_after_the_command_returns() {
    let site = Site::new();
    let mut share = site.share(&["COM5", "--json"]);
    share.invitation();
    let journal: Value = serde_json::from_str(&fs::read_to_string(site.at("work/journal.json")).unwrap()).unwrap();
    let own = site.at("work").join(journal["generation"].as_str().unwrap());
    let inside = own.join("saved.log");
    let (code, out, _) = site.run(&["stop", "--keep-log", inside.to_str().unwrap()]);
    let answer: Value = serde_json::from_str(&out).unwrap();
    assert_eq!((code, &answer["ok"], &answer["error_code"]), (1, &json!(false), &json!("SHARE_CLEANUP_PENDING")), "{out}");
    assert!(!inside.exists());
    assert!(own.join("daemon/wal/raw.wal.ndjson").exists(), "拒絕匯出時來源必須保留");
    // 停止本身照常完成，只剩紀錄待處置。
    assert_eq!(share.finish().0, Some(0));
    site.everything_ended();
    assert_eq!(site.json(&["status"])["log_pending"], true);
    let kept = site.at("comb.log");
    let done = site.json(&["stop", "--keep-log", kept.to_str().unwrap()]);
    assert_eq!(done["log"], kept.to_str().unwrap());
    assert_eq!(fs::read(&kept).unwrap(), b"boot log\n");
    assert!(!own.exists());
}
/// 一場已結束、紀錄待處置的分享；只有 `share stop` 會用到，不需要假 daemon 與假隧道。
struct Ended(tempfile::TempDir);
const RX: &[u8] = b"boot\nlogin: \xff\nready\n";
/// 模擬中途被終止時的結束碼。
const DIED: i32 = 86;
impl Ended {
    fn new() -> Self {
        use base64::{engine::general_purpose::STANDARD, Engine};
        let ended = Self(tempfile::tempdir().unwrap());
        let home = Home::open(&ended.base()).unwrap();
        fs::write(ended.base().join("journal.json"), json!({"generation":"a".repeat(32),"com":"COM5","exported":null}).to_string()).unwrap();
        let root = home.create(&home.journal().unwrap().unwrap()).unwrap();
        for dir in ["wal", "config", "profiles"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        fs::write(root.join("config/config.yaml"), "x: 1\n").unwrap();
        fs::write(root.join("profiles/share.yaml"), "x: 1\n").unwrap();
        let line = |payload: &[u8]| format!("{}\n", json!({"seq":1,"com":"COM5","dir":"RX","payload_b64":STANDARD.encode(payload)}));
        fs::write(root.join("wal/raw.wal.ndjson.20270101T000000Z"), line(&RX[..5])).unwrap();
        fs::write(root.join("wal/raw.wal.ndjson"), line(&RX[5..])).unwrap();
        ended
    }
    fn at(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn base(&self) -> PathBuf {
        self.at("work")
    }
    /// 執行 `share stop`；`die` 為在第幾個步驟之後立即結束行程，0 為不中斷。
    fn stop(&self, die: u32, args: &[&str]) -> (i32, Value) {
        let done = self.stop_output(die, args);
        (done.status.code().unwrap_or(-1), serde_json::from_slice(&done.stdout).unwrap_or_default())
    }
    fn stop_output(&self, die: u32, args: &[&str]) -> std::process::Output {
        let site = json!({"base":self.base(),"bin":self.at("bin"),"config":self.at("config.yaml"),"ports":self.at("ports.json"),
            "digest":"","public":self.at("public"),"die_after":die});
        fs::write(self.at("site.json"), site.to_string()).unwrap();
        Command::new(built("serialwrap-share", env!("CARGO_BIN_EXE_serialwrap-share"))).args(["share", "stop"]).args(args)
            .env("SERIALWRAP_TEST_SHARE_SITE", self.at("site.json")).stdin(Stdio::null()).output().unwrap()
    }
    /// 來源仍完整：兩個 WAL 檔都在。刪除只會整檔移除，不會改寫內容。
    fn source(&self) -> bool {
        ["raw.wal.ndjson.20270101T000000Z", "raw.wal.ndjson"].iter()
            .all(|name| self.base().join("a".repeat(32)).join("daemon/wal").join(name).is_file())
    }
    fn saved(&self, name: &str) -> bool {
        fs::read(self.at(name)).is_ok_and(|raw| raw == RX)
    }
    /// 除了跨行程鎖檔，不留下任何東西。
    fn clean(&self) -> bool {
        fs::read_dir(self.base()).unwrap().all(|e| e.unwrap().file_name() == "lock")
    }
}
#[test]
fn stop_log_disposition_is_retryable_when_the_record_points_inside_the_share() {
    let ended = Ended::new();
    let inside = ended.base().join("a".repeat(32)).join("saved.log");
    fs::write(&inside, RX).unwrap();
    let journal = json!({"generation":"a".repeat(32),"com":"COM5","exported":inside});
    fs::write(ended.base().join("journal.json"), journal.to_string()).unwrap();
    let (code, answer) = ended.stop(0, &[]);
    assert_eq!((code, &answer["error_code"]), (1, &json!("SHARE_CLEANUP_PENDING")), "{answer}");
    assert!(ended.source() && fs::read(&inside).unwrap() == RX);
    let out = ended.at("comb.log");
    let (code, answer) = ended.stop(0, &["--keep-log", out.to_str().unwrap()]);
    assert_eq!((code, &answer["log"]), (0, &json!(out)), "{answer}");
    assert!(ended.saved("comb.log"), "命令返回後，回報的檔案必須存在且內容完整");
    assert!(ended.clean());
}
/// 已有確認過的匯出檔時不會再存一份；沒說出來，使用者會到新指定的位置找檔案。
#[test]
fn stop_says_where_the_log_already_is_when_another_place_is_requested() {
    let note = "沒有另存到";
    for (asked, said) in [("b.log", true), ("sub/../a.log", false)] {
        let ended = Ended::new();
        fs::create_dir(ended.at("sub")).unwrap();
        let (kept, asked) = (ended.at("a.log"), ended.at(asked));
        fs::write(&kept, RX).unwrap();
        let sha256: String = Sha256::digest(RX).iter().map(|b| format!("{b:02x}")).collect();
        let journal = json!({"generation":"a".repeat(32),"com":"COM5","exported":kept,"sha256":sha256});
        fs::write(ended.base().join("journal.json"), journal.to_string()).unwrap();
        let done = ended.stop_output(0, &["--keep-log", asked.to_str().unwrap()]);
        let (answer, text) = (String::from_utf8(done.stdout).unwrap(), String::from_utf8(done.stderr).unwrap());
        assert_eq!(done.status.code(), Some(0), "{answer} {text}");
        let answer: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(answer["log"], json!(kept));
        assert!(ended.saved("a.log") && !ended.at("b.log").exists() && ended.clean());
        assert_eq!(text.contains(note), said, "{text}");
        assert!(!said || (text.contains(kept.to_str().unwrap()) && text.contains(asked.to_str().unwrap())), "{text}");
    }
}
/// 在每一個步驟之後中止，再以每一種選項重試。步驟數由程式自己決定，之後新增步驟也會自動納入。
#[test]
fn stop_log_disposition_is_retryable_after_being_killed_at_any_step() {
    let mut steps = 0;
    for again in ["same", "other", "ask", "discard"] {
        for die in 1.. {
            let ended = Ended::new();
            let (first, other) = (ended.at("rx.log"), ended.at("other.log"));
            let (first, other) = (first.to_str().unwrap(), other.to_str().unwrap());
            let (code, answer) = ended.stop(die, &["--keep-log", first]);
            if code != DIED {
                assert_eq!((code, &answer["log"]), (0, &json!(first)), "{answer}");
                assert!(ended.saved("rx.log") && ended.clean());
                break;
            }
            steps = steps.max(die);
            let place = format!("第 {die} 步後中止，再以 {again} 重試");
            assert!(ended.source() || ended.saved("rx.log"), "{place}：兩份都不完整");
            let args = match again { "same" => vec!["--keep-log", first], "other" => vec!["--keep-log", other], "ask" => vec![], _ => vec!["--discard-log"] };
            let (code, answer) = ended.stop(0, &args);
            if let Some(log) = answer["log"].as_str() {
                assert_eq!(fs::read(log).unwrap(), RX, "{place}：{answer}");
            }
            if code == 0 {
                assert!(ended.clean(), "{place}");
                assert!(again == "discard" || !answer["log"].is_null() || ended.saved("rx.log"), "{place}：{answer}");
                continue;
            }
            // 只有「還沒選擇」與「上次留下半份同名檔」需要使用者再指定一次；來源必須完整。
            assert!(["same", "ask"].contains(&again), "{place}：{answer}");
            assert_eq!(answer["error_code"], "SHARE_CLEANUP_PENDING", "{place}");
            assert!(ended.source(), "{place}：回錯時必須保留來源");
            let (code, answer) = ended.stop(0, &["--keep-log", other]);
            assert_eq!((code, &answer["log"]), (0, &json!(other)), "{place}：{answer}");
            assert!(ended.saved("other.log") && ended.clean(), "{place}");
        }
    }
    assert!(steps >= 12, "匯出、記錄與逐檔刪除都要能在中間中止；目前只有 {steps} 步");
}
#[test]
fn stop_log_disposition_is_retryable_after_a_discard_was_killed_at_any_step() {
    let mut steps = 0;
    for again in ["keep", "ask", "discard"] {
        for die in 1.. {
            let ended = Ended::new();
            let (code, answer) = ended.stop(die, &["--discard-log"]);
            if code != DIED {
                assert!(code == 0 && answer["log"].is_null() && ended.clean(), "{answer}");
                break;
            }
            steps = steps.max(die);
            let whole = ended.source();
            let out = ended.at("rx.log");
            let args = match again { "keep" => vec!["--keep-log", out.to_str().unwrap()], "ask" => vec![], _ => vec!["--discard-log"] };
            let (code, answer) = ended.stop(0, &args);
            let place = format!("丟棄到第 {die} 步後中止，再以 {again} 重試：{answer}");
            if !answer["log"].is_null() {
                assert!(ended.saved("rx.log"), "{place}：不得把剩下的部分當成完整紀錄");
            }
            // 一旦開始刪除來源，丟棄就會做完；還沒開始時沒有指定就再問一次。
            // 已記下開始丟棄之後才改要保留時，無法證明來源完整：不匯出，也不再刪除任何東西。
            assert!(code == 0 || (whole && again == "ask") || again == "keep", "{place}");
            assert!(code == 0 || ended.source() == whole, "{place}：回錯時不得再刪除來源");
            assert_eq!(code == 0, ended.clean(), "{place}");
            if code != 0 {
                assert_eq!(ended.stop(0, &["--discard-log"]).0, 0, "{place}");
                assert!(ended.clean(), "{place}");
            }
        }
    }
    assert!(steps >= 8, "目前只有 {steps} 步");
}
/// 每次都在很前面就被終止，最後仍會做完，而且途中隨時至少有一份完整紀錄。
#[test]
fn stop_log_disposition_is_retryable_under_repeated_kills() {
    let ended = Ended::new();
    let out = ended.at("rx.log");
    let mut rounds = 0;
    loop {
        // 半份同名檔不會被覆寫，由使用者移走後再試。
        if out.exists() && !ended.saved("rx.log") {
            fs::remove_file(&out).unwrap();
        }
        let (code, answer) = ended.stop(4 + rounds % 3, &["--keep-log", out.to_str().unwrap()]);
        assert!(ended.source() || ended.saved("rx.log"), "第 {rounds} 次");
        if code != DIED {
            assert_eq!(code, 0, "{answer}");
            break;
        }
        rounds += 1;
        assert!(rounds < 200, "沒有進展");
    }
    assert!(rounds > 1 && ended.saved("rx.log") && ended.clean());
}
/// 只由補清測試以子程序執行，代表上一場分享留下、仍在執行的子程序；直接跑整套時立即返回。
#[test]
fn leftover_child_process() {
    if std::env::var_os("SW_TEST_SHARE_LEFTOVER").is_some() {
        std::thread::sleep(Duration::from_secs(120));
    }
}
struct Leftover(Child);
impl Leftover {
    fn new() -> (Self, ProcessMark) {
        let child = Command::new(std::env::current_exe().unwrap()).args(["--exact", "leftover_child_process", "--nocapture"])
            .env("SW_TEST_SHARE_LEFTOVER", "1").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let mark = ProcessMark::of(&child).unwrap();
        (Self(child), mark)
    }
    fn alive(&mut self) -> bool {
        self.0.try_wait().unwrap().is_none()
    }
}
impl Drop for Leftover {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Ended {
    fn children(&self, text: &str) {
        fs::write(self.base().join("a".repeat(32)).join("processes.ndjson"), text).unwrap();
    }
}
fn child(mark: &ProcessMark) -> String {
    format!("{}\n", json!({"role":"serialwrapd","pid":mark.pid,"created":mark.created,"image":mark.image}))
}
/// 只終止建立時間與映像路徑都相同的行程；證明不了就全部保留並說明。
#[test]
fn stop_after_a_crash_ends_only_processes_proven_to_belong_to_the_share() {
    // 仍在執行的同一個行程：結束它，再依選擇處置紀錄。
    let ended = Ended::new();
    let (mut left, mark) = Leftover::new();
    ended.children(&child(&mark));
    let out = ended.at("rx.log");
    let (code, answer) = ended.stop(0, &["--keep-log", out.to_str().unwrap()]);
    assert_eq!((code, &answer["log"]), (0, &json!(out)), "{answer}");
    assert!(!left.alive() && ended.saved("rx.log") && ended.clean());
    // 重開機或 pid 被重用：原本的行程已不在，現在使用這個 pid 的行程不能動。
    let ended = Ended::new();
    let (mut other, mark) = Leftover::new();
    ended.children(&child(&ProcessMark { created: mark.created + 1, ..mark.clone() }));
    assert_eq!(ended.stop(0, &["--discard-log"]).0, 0);
    assert!(other.alive() && ended.clean());
    // 無法證明：不終止、不刪除，連明確指定丟棄也一樣。
    let ended = Ended::new();
    ended.children(&child(&ProcessMark { image: format!("{}x", mark.image), ..mark.clone() }));
    for args in [&["--discard-log"][..], &["--keep-log", out.to_str().unwrap()], &[]] {
        let (code, answer) = ended.stop(0, args);
        assert_eq!((code, &answer["error_code"]), (1, &json!("SHARE_CLEANUP_PENDING")), "{answer}");
        assert!(answer["message"].as_str().unwrap().contains(&mark.pid.to_string()), "要指出是哪個行程：{answer}");
        assert!(other.alive() && ended.source());
    }
    // 使用者自行結束那個行程之後，同一個命令就能做完。
    drop(other);
    assert_eq!(ended.stop(0, &["--discard-log"]).0, 0);
    assert!(ended.clean());
}
/// 重開機後同一個 pid 可能屬於系統服務，目前使用者無權查看；原本的行程不可能還在，補清不得一直被擋住。
/// 一般使用者無權查看的固定行程：Linux 為 pid 1，Windows 為 pid 4；在另一個平台不存在也同樣算已結束。
#[test]
fn stop_after_a_reboot_is_not_blocked_by_a_system_process_reusing_the_pid() {
    let rows: String = [1, 4].map(|pid| child(&ProcessMark { pid, created: u64::MAX, image: "serialwrapd".into() })).concat();
    for keep in [true, false] {
        let ended = Ended::new();
        ended.children(&rows);
        let out = ended.at("rx.log");
        let args = if keep { vec!["--keep-log", out.to_str().unwrap()] } else { vec!["--discard-log"] };
        let (code, answer) = ended.stop(0, &args);
        assert_eq!(code, 0, "{answer}");
        assert!(ended.clean() && ended.saved("rx.log") == keep);
    }
}
#[test]
fn stop_after_a_crash_keeps_everything_when_the_process_record_is_unreadable() {
    let ended = Ended::new();
    let (mut other, mark) = Leftover::new();
    for bad in ["{}\n", "x\n", "{\"role\":\"serialwrapd\",\"pid\":0,\"created\":1,\"image\":\"x\"}\n"] {
        ended.children(&format!("{}{bad}", child(&mark)));
        assert_eq!(ended.stop(0, &["--discard-log"]).0, 1, "{bad}");
        assert!(ended.source() && other.alive(), "{bad}：先看完整份記錄才決定要不要動手");
    }
    // 寫到一半的最後一列代表那個行程從未開始受管理，由作業系統隨 supervisor 一起結束。
    ended.children("{\"role\":\"serialwrapd\",\"pi");
    assert_eq!(ended.stop(0, &["--discard-log"]).0, 0);
    assert!(ended.clean());
}
/// 讓檔案刪不掉，直到回傳值被釋放：Windows 由另一個 handle 占住；Linux 沒有這種鎖，以不可寫的目錄代替。
#[cfg(all(test, windows))]
fn occupy(path: &Path) -> Option<fs::File> {
    Some(sw_pal::share_host::open_pinned(path).unwrap())
}
#[cfg(all(test, unix))]
fn occupy(path: &Path) -> Option<Writable> {
    let dir = path.parent().unwrap().to_path_buf();
    let mut mode = fs::metadata(&dir).unwrap().permissions();
    let before = mode.clone();
    mode.set_readonly(true);
    fs::set_permissions(&dir, mode).unwrap();
    let held = Writable(dir.clone(), before);
    // root 不受目錄權限限制，無法模擬。
    fs::File::create(dir.join("probe")).is_err().then_some(held)
}
#[cfg(all(test, unix))]
struct Writable(PathBuf, fs::Permissions);
#[cfg(all(test, unix))]
impl Drop for Writable {
    fn drop(&mut self) {
        fs::set_permissions(&self.0, self.1.clone()).unwrap();
        let _ = fs::remove_file(self.0.join("probe"));
    }
}
#[test]
fn stop_after_a_crash_resumes_once_an_occupied_file_is_released() {
    for (name, keep) in [("wal/raw.wal.ndjson", true), ("wal/raw.wal.ndjson", false), ("config/config.yaml", true), ("config/config.yaml", false)] {
        let ended = Ended::new();
        let out = ended.at("rx.log");
        let args = if keep { vec!["--keep-log", out.to_str().unwrap()] } else { vec!["--discard-log"] };
        let Some(held) = occupy(&ended.base().join("a".repeat(32)).join("daemon").join(name)) else { return };
        for _ in 0..2 {
            let (code, answer) = ended.stop(0, &args);
            assert_eq!((code, &answer["error_code"]), (1, &json!("SHARE_CLEANUP_PENDING")), "{name} {answer}");
            let file = Path::new(name).file_name().unwrap().to_str().unwrap();
            assert!(answer["message"].as_str().unwrap().contains(file), "要指出被占住的檔案：{answer}");
            assert!(!keep || ended.saved("rx.log"), "{answer}");
        }
        drop(held);
        let (code, answer) = ended.stop(0, &args);
        assert_eq!((code, answer["log"].is_null()), (0, !keep), "{answer}");
        assert!(ended.clean() && ended.saved("rx.log") == keep);
    }
}
/// 上一場沒有清完，直接再開一場：留下的行程要先結束，才會碰 COM。
#[test]
fn share_after_a_crash_first_ends_leftovers_of_the_previous_share() {
    let site = Site::new();
    let mut share = site.share(&["COM5", "--json"]);
    share.invitation();
    share.child.kill().unwrap();
    share.child.wait().unwrap();
    site.everything_ended();
    let journal: Value = serde_json::from_slice(&fs::read(site.at("work/journal.json")).unwrap()).unwrap();
    let work = site.at("work").join(journal["generation"].as_str().unwrap());
    // 正常啟動時就要記下兩個子程序。
    let record = fs::read_to_string(work.join("processes.ndjson")).unwrap();
    let roles: Vec<_> = record.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()["role"].as_str().unwrap().to_string()).collect();
    assert_eq!(roles, ["serialwrapd", "cloudflared"]);
    let (mut left, mark) = Leftover::new();
    fs::write(work.join("processes.ndjson"), format!("{record}{}", child(&mark))).unwrap();
    let (code, out, _) = site.run(&["COM5", "--json"]);
    assert_eq!((code, out.contains("SHARE_CLEANUP_PENDING")), (1, true), "RX 尚未處置：{out}");
    assert!(!left.alive());
    assert_eq!(site.json(&["stop", "--discard-log"])["ok"], true);
}
/// 分享在啟動、執行與收尾的每一個步驟之後被終止：子程序都要跟著結束，再執行一次 stop 就能清乾淨。
#[test]
fn share_killed_at_any_step_leaves_no_process_and_is_cleaned_by_the_next_stop() {
    let site = Site::new();
    let (mut before, mut after) = (0, 0);
    for step in 1.. {
        site.die_after(step);
        let mut share = site.share(&["COM5", "--json", "--discard-log"]);
        let mut line = String::new();
        share.out.read_line(&mut line).unwrap();
        site.die_after(0);
        if line.is_empty() { before += 1 } else { after += 1 }
        let stopped = site.json(&["stop", "--discard-log"]);
        let (code, _, log) = share.finish();
        assert_eq!(stopped["ok"], true, "第 {step} 步：{log}");
        site.everything_ended();
        let left: Vec<_> = files(&site.at("work")).into_iter().filter(|p| p.file_name().unwrap() != "lock").collect();
        assert!(left.is_empty(), "第 {step} 步之後留下 {left:?}");
        if code != Some(DIED) {
            assert!(!line.is_empty() && code == Some(0), "{log}");
            break;
        }
    }
    assert!(before >= 7, "建立記錄、目錄、啟動與記下子程序都要能在中間中止；目前只有 {before} 步");
    assert!(after >= 1);
}
#[test]
fn share_refuses_a_log_destination_inside_its_own_work_directory_before_opening_any_port() {
    let site = Site::new();
    // 先跑過一次失敗的分享，讓工作目錄存在。
    assert!(site.run(&["COM9"]).1.contains("DEVICE_NOT_FOUND"));
    let inside = site.at("work/saved.log");
    let mut share = site.share(&["COM5", "--json", "--keep-log", inside.to_str().unwrap()]);
    let answer = share.invitation();
    assert_eq!((&answer["ok"], &answer["error_code"]), (&json!(false), &json!("INVALID_ARGS")));
    assert_eq!(share.finish().0, Some(2));
    assert!(site.daemons().is_empty(), "不得啟動 daemon，也就不會開 COM");
    assert!(!inside.exists());
}
#[test]
fn failures_before_publishing_release_everything_and_are_distinguishable() {
    let site = Site::new();
    fs::write(site.at("bin/no-tunnel"), "").unwrap();
    let (code, out, log) = site.run(&["COM5", "--json", "--discard-log"]);
    assert_eq!(code, 1);
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["error_code"], "SHARE_PROVIDER_UNAVAILABLE", "{log}");
    assert!(!out.contains("sw1:") && !log.contains("sw1:"));
    site.everything_ended();
    assert_eq!(site.daemons().len(), 1);

    site.describe(&"0".repeat(64));
    let (code, out, _) = site.run(&["COM5", "--json"]);
    assert_eq!((code, out.contains("SHARE_INTEGRITY_FAILED")), (1, true), "{out}");
    fs::remove_file(site.at("bin").join(format!("cloudflared{}", suffix()))).unwrap();
    let (code, out, _) = site.run(&["COM5", "--json"]);
    assert_eq!((code, out.contains("SHARE_PROVIDER_UNAVAILABLE")), (1, true), "{out}");
    fs::write(site.at("config.yaml"), "windows:\n  exclude_coms: [COM5]\n").unwrap();
    let (code, out, _) = site.run(&["COM5", "--json"]);
    assert_eq!((code, out.contains("SHARE_DEVICE_EXCLUDED")), (1, true), "{out}");
    for (args, wanted) in [(&["COM9"][..], "DEVICE_NOT_FOUND"), (&["COM8", "--profile", "shell"], "INVALID_ARGS"), (&[], "INVALID_ARGS")] {
        let (_, out, _) = site.run(args);
        assert!(out.contains(wanted), "{args:?} {out}");
    }
    assert_eq!(site.daemons().len(), 1, "以上失敗都不得啟動 daemon，也就不會開 COM");
    assert_eq!(site.json(&["status"])["log_pending"], false, "沒有 RX 的失敗不留下待處置紀錄");
}
/// 安裝版的程式目錄有完整性清單，不能放額外的檔案；核對過的隧道程式改放分享工作目錄。
#[test]
fn provider_may_be_placed_in_the_private_work_directory_instead_of_the_program_directory() {
    let site = Site::new();
    let name = format!("cloudflared{}", suffix());
    let (beside, placed) = (site.at("bin").join(&name), site.at("work").join(&name));
    sw_pal::share_host::owner_dir(&site.at("work")).unwrap();
    fs::copy(&beside, &placed).unwrap();
    fs::remove_file(&beside).unwrap();
    fs::write(site.at("work").join("plan.json"), json!({"com":"COM5"}).to_string()).unwrap();
    let mut described: Value = serde_json::from_slice(&fs::read(site.at("site.json")).unwrap()).unwrap();
    described["public"] = json!(site.at("work/public"));
    fs::write(site.at("site.json"), described.to_string()).unwrap();
    let mut share = site.share(&["COM5", "--json"]);
    assert_eq!(share.invitation()["ok"], true);
    site.json(&["stop", "--discard-log"]);
    assert_eq!(share.finish().0, Some(0));
    assert!(placed.exists(), "使用者放置的檔案不隨清理移除");
    // 內容不符時一樣不執行、也不開 COM；兩處都沒有時說明可以放在哪裡。
    fs::write(&placed, b"other").unwrap();
    let (code, out, _) = site.run(&["COM5", "--json"]);
    assert!(code == 1 && out.contains("SHARE_INTEGRITY_FAILED"), "{out}");
    fs::remove_file(&placed).unwrap();
    let (code, out, _) = site.run(&["COM5", "--json"]);
    assert!(code == 1 && out.contains("SHARE_PROVIDER_UNAVAILABLE"), "{out}");
    let message = serde_json::from_str::<Value>(&out).unwrap()["message"].as_str().unwrap().to_string();
    assert!(message.contains(beside.to_str().unwrap()) && message.contains(placed.to_str().unwrap()), "{message}");
    assert_eq!(site.daemons().len(), 1, "失敗的兩次都沒有啟動 daemon");
}
#[test]
fn busy_com_waits_then_shares_and_same_board_keeps_console_url() {
    let site = Site::new();
    fs::write(site.at("bin/hold"), "").unwrap();
    let mut share = site.share(&["COM5", "--profile", "op3-template", "--json", "--discard-log"]);
    let log = share.log.clone();
    eventually("顯示正在等候", || log.lock().unwrap().contains("COM5 尚無法獨占"));
    assert_eq!(site.json(&["status"])["phase"], "waiting");
    assert!(!site.events().iter().any(|e| e.starts_with("tunnel ")), "取得 COM 之前不得建立公開入口");
    fs::remove_file(site.at("bin/hold")).unwrap();
    let invitation = share.invitation();
    let first = banner(&invitation["console_url"]);
    fs::write(site.at("bin/daemon-exit"), "").unwrap();
    eventually("同一塊板重新接上", || site.daemons().len() == 2 && site.json(&["status"])["phase"] == "sharing");
    let second = banner(&invitation["console_url"]);
    assert!(second.starts_with("board ") && second != first, "固定入口接到新的 daemon：{first} {second}");
    let (_, code) = code_of(&invitation);
    let mut remote = dial(&site, &code).unwrap();
    let claim = json!({"method":"claim","params":{"share_id":code.share_id,"invite":code.invite,"resume_secret":"c".repeat(64)}});
    assert_eq!(remote.call(claim).unwrap()["ok"], true, "同一場授權沿用");
    // 換成另一塊板：不重新開 COM，也不沿用授權。
    site.board("BOARD-B02");
    fs::write(site.at("bin/daemon-exit"), "").unwrap();
    eventually("回報 daemon 已退出", || site.json(&["status"])["phase"] == "daemon_down");
    assert_eq!(remote.call(json!({"method":"session.list","params":{}})).unwrap()["error_code"], "SHARE_DAEMON_DOWN");
    assert_eq!(site.daemons().len(), 2);
    assert_eq!(site.json(&["stop", "--discard-log"])["ok"], true);
    let (exit, _, log) = share.finish();
    assert_eq!(exit, Some(1), "{log}");
    site.everything_ended();
}
#[test]
fn stop_never_sends_anything_to_whoever_took_over_the_old_daemon_port() {
    let site = Site::new();
    let mut share = site.share(&["COM5", "--json", "--discard-log"]);
    share.invitation();
    site.board("BOARD-B02");
    fs::write(site.at("bin/daemon-exit"), "").unwrap();
    eventually("回報 daemon 已退出", || site.json(&["status"])["phase"] == "daemon_down");
    // 另一個程式接手了已結束 daemon 的埠，例如使用者的正式 daemon。
    let other = std::net::TcpListener::bind(site.daemons()[0]).unwrap();
    other.set_nonblocking(true).unwrap();
    assert_eq!(site.json(&["stop", "--discard-log"])["ok"], true);
    share.finish();
    while let Ok((socket, _)) = other.accept() {
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut line = String::new();
        let _ = BufReader::new(socket).read_line(&mut line);
        assert_eq!(line, "", "停止時不得送出任何內容給接手舊埠的其他程式");
    }
}

#[cfg(all(test, unix))]
mod signals {
    use super::*;
    fn interrupt(share: &Share) {
        assert!(Command::new("kill").args(["-INT", &share.child.id().to_string()]).status().unwrap().success());
    }
    #[test]
    fn ctrl_c_revokes_then_releases_and_reports_the_kept_log() {
        let site = Site::new();
        let kept = site.at("rx.log");
        let mut share = site.share(&["COM5", "--keep-log", kept.to_str().unwrap()]);
        let mut text = String::new();
        while !text.contains("停止：") {
            assert_ne!(share.out.read_line(&mut text).unwrap(), 0, "{text}");
        }
        for part in ["telnet://127.0.0.1:", "ttermpro.exe 127.0.0.1:", "serialwrap connect 'sw1:", "只能觀看"] {
            assert!(text.contains(part), "{part}\n{text}");
        }
        interrupt(&share);
        let (exit, _, log) = share.finish();
        assert_eq!(exit, Some(0), "{log}");
        assert!(log.contains("rx.log"), "{log}");
        assert_eq!(fs::read(&kept).unwrap(), b"boot log\n");
        assert_eq!(site.events().last().map(String::as_str), Some("release gateway_open=false"));
        site.everything_ended();
    }
    #[test]
    fn ctrl_c_while_waiting_cancels_without_opening_the_tunnel() {
        let site = Site::new();
        fs::write(site.at("bin/hold"), "").unwrap();
        let share = site.share(&["COM5", "--json", "--discard-log"]);
        let log = share.log.clone();
        eventually("顯示正在等候", || log.lock().unwrap().contains("尚無法獨占"));
        interrupt(&share);
        let (exit, out, log) = share.finish();
        assert_eq!((exit, out.as_str()), (Some(130), ""), "{log}");
        assert!(!site.events().iter().any(|e| e.starts_with("tunnel ")));
        site.everything_ended();
    }
}

/// 只在原生 Windows 執行，不連外網。
///
/// ```text
/// $env:SW_TEST_SHARE_HOST_DIR = '<放三個 exe 的目錄>'
/// $env:SW_TEST_SERIALWRAPD = '<serialwrapd.exe>'; $env:SW_TEST_SERIALWRAP = '<serialwrap.exe>'
/// $env:SW_TEST_COM_PAIR = 'COM20:COM21'; $env:SW_TEST_CONSOLE_PAIR = 'COM22:COM23'
/// .\host_process.exe --ignored --test-threads=1 --nocapture cap_
/// ```
#[cfg(all(test, windows))]
mod native {
    use super::*;
    use std::io::Write;
    fn port(com: &str) -> fs::File {
        fs::OpenOptions::new().read(true).write(true).open(format!(r"\\.\{com}")).unwrap_or_else(|e| panic!("{com}：{e}"))
    }
    #[test]
    #[ignore = "cap:windows_com"]
    #[allow(non_snake_case)]
    fn cap_windows_com__real_daemon_opens_only_the_selected_port_and_releases_it() {
        assert_eq!(std::env::var("SW_TEST_COM_PAIR").unwrap(), "COM20:COM21", "本案只授權這一對");
        assert_eq!(std::env::var("SW_TEST_CONSOLE_PAIR").unwrap(), "COM22:COM23", "本案只授權這一對");
        let site = Site::new();
        fs::copy(std::env::var_os("SW_TEST_SERIALWRAPD").unwrap(), site.at("bin/serialwrapd.exe")).unwrap();
        fs::write(site.at("ports.json"), json!({"COM20":""}).to_string()).unwrap();
        let mut board = port("COM21");
        let mut share = site.share(&["COM20", "--json", "--discard-log"]);
        let invitation = share.invitation();
        assert_eq!((&invitation["com"], &invitation["capabilities"]["command"]), (&json!("COM20"), &json!(false)));
        // 其他埠仍可由別人獨占開啟，證明隔離 daemon 沒有持有它們；選定的埠則否。
        drop(["COM22", "COM23"].map(port));
        assert!(fs::OpenOptions::new().read(true).write(true).open(r"\\.\COM20").is_err());
        let mut console = TcpStream::connect(invitation["console_url"].as_str().unwrap().strip_prefix("telnet://").unwrap()).unwrap();
        console.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
        let mut seen = Vec::new();
        let mut buf = [0; 256];
        std::thread::sleep(Duration::from_millis(500));
        board.write_all(b"hello from board\r\n").unwrap();
        while !String::from_utf8_lossy(&seen).contains("hello from board") {
            let n = console.read(&mut buf).unwrap();
            assert_ne!(n, 0);
            seen.extend_from_slice(&buf[..n]);
        }
        assert_eq!(site.json(&["stop", "--discard-log"])["ok"], true);
        assert_eq!(share.finish().0, Some(0));
        drop(port("COM20"));
    }
    /// 使用者執行的是 `serialwrap.exe`：它要原樣轉回結果與結束碼，被強制結束時整場分享也必須結束。
    /// 使用假 daemon 與假隧道，不開 COM；另需 `SW_TEST_SERIALWRAP`（`serialwrap.exe`）。
    #[test]
    #[ignore = "cap:interactive_desktop"]
    #[allow(non_snake_case)]
    fn cap_interactive_desktop__killing_the_main_cli_ends_the_whole_share() {
        let site = Site::new();
        let cli = site.at("bin/serialwrap.exe");
        fs::copy(std::env::var_os("SW_TEST_SERIALWRAP").unwrap(), &cli).unwrap();
        fs::copy(built("serialwrap-share", env!("CARGO_BIN_EXE_serialwrap-share")), site.at("bin/serialwrap-share.exe")).unwrap();
        let refused = site.command_of(cli.clone(), &["COM9"]).output().unwrap();
        assert_eq!(refused.status.code(), Some(1));
        assert!(String::from_utf8_lossy(&refused.stdout).contains("DEVICE_NOT_FOUND"));
        let mut share = site.start(site.command_of(cli.clone(), &["COM5", "--json"]));
        let (_, code) = code_of(&share.invitation());
        share.child.kill().unwrap();
        share.child.wait().unwrap();
        site.everything_ended();
        assert!(dial(&site, &code).is_err());
        assert_eq!(site.json(&["status"])["active"], false, "supervisor 不得在主 CLI 結束後繼續分享");
        assert!(site.command_of(cli, &["stop", "--discard-log"]).status().unwrap().success());
    }
}
