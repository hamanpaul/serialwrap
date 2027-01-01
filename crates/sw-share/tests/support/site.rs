//! 分享行程測試的共用骨架：真的 supervisor 執行檔、一個用完即丟的位置，以及取用連線碼與本機 console 的方法。
#![allow(dead_code)]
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
use sw_share::wire::{Client, ConnectionCode};

pub struct Site(pub tempfile::TempDir);
/// 測試用的暫存目錄。Linux 的控制通道是 `<此目錄>/work/<32 位世代>/control.sock`，Unix socket 路徑最長 107 bytes；
/// `TMPDIR` 太長而放不下時（例如 Thala gate 的 46 bytes）改建在 `/tmp`。
pub fn scratch() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let socket = temp.path().join("work").join("a".repeat(32)).join("control.sock");
    if sw_pal::native().caps.native_backend == sw_pal::BackendKind::Win || socket.as_os_str().len() < 108 {
        return temp;
    }
    tempfile::tempdir_in("/tmp").unwrap()
}
pub fn suffix() -> &'static str {
    std::env::consts::EXE_SUFFIX
}
pub fn built(name: &str, cargo: &str) -> PathBuf {
    std::env::var_os("SW_TEST_SHARE_HOST_DIR").map_or_else(|| cargo.into(), |dir| Path::new(&dir).join(format!("{name}{}", suffix())))
}
/// 真 daemon 的偵錯版超過 100 MB，多份測試同時各複製一份會塞住磁碟，daemon 呼叫因此變慢並間歇失敗；
/// 同一個檔案系統就用硬連結。只用在之後不會被覆寫的位置：寫入連結會改到建置產物。
pub fn place(program: &Path, to: &Path) {
    if fs::hard_link(program, to).is_err() {
        fs::copy(program, to).unwrap();
    }
}
impl Site {
    /// 隔離 daemon 與隧道都是本機替身。
    pub fn new() -> Self {
        let temp = scratch();
        let bin = temp.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let fake = built("share_host_fakes", env!("CARGO_BIN_EXE_share_host_fakes"));
        for name in ["serialwrapd", "cloudflared", "serialwrap-share"] {
            fs::copy(&fake, bin.join(format!("{name}{}", suffix()))).unwrap();
        }
        fs::write(bin.join("plan.json"), json!({"com":"COM5"}).to_string()).unwrap();
        let site = Self(temp);
        site.board("BOARD-A17");
        let digest: String = Sha256::digest(fs::read(bin.join(format!("cloudflared{}", suffix()))).unwrap()).iter().map(|b| format!("{b:02x}")).collect();
        site.describe(&digest);
        site
    }
    /// 以 `daemon` 擔任隔離 daemon；隧道仍是本機替身。
    pub fn with_daemon(daemon: &Path) -> Self {
        let site = Self::new();
        let to = site.at("bin").join(format!("serialwrapd{}", suffix()));
        fs::remove_file(&to).unwrap();
        place(daemon, &to);
        site
    }
    pub fn at(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    pub fn describe(&self, digest: &str) {
        let site = json!({"base":self.at("work"),"bin":self.at("bin"),"config":self.at("config.yaml"),"ports":self.at("ports.json"),
            "digest":digest,"public":self.at("bin/public")});
        fs::write(self.at("site.json"), site.to_string()).unwrap();
    }
    /// 之後啟動的行程在第幾個步驟之後立即結束；0 為不中斷。
    pub fn die_after(&self, step: u32) {
        self.set("die_after", step.into());
    }
    /// 改變之後啟動的行程看到的位置；已在執行的不受影響。
    pub fn set(&self, key: &str, value: Value) {
        let mut site: Value = serde_json::from_slice(&fs::read(self.at("site.json")).unwrap()).unwrap();
        site[key] = value;
        fs::write(self.at("site.json"), site.to_string()).unwrap();
    }
    pub fn board(&self, serial: &str) {
        fs::write(self.at("ports.json"), json!({"COM5":serial,"COM8":"OTHER-B02"}).to_string()).unwrap();
    }
    /// 讓登錄的一部分讀不到：`list` 是序列埠清單，`devices` 是在場的裝置，空字串恢復正常。
    pub fn unreadable(&self, what: &str) {
        fs::write(self.at("ports.unreadable"), what).unwrap();
    }
    /// 還沒有 COM5；下一次列舉序列埠的前一刻才插上。
    pub fn board_arrives_with_the_next_port_list(&self, serial: &str) {
        self.board(serial);
        fs::rename(self.at("ports.json"), self.at("ports.next.json")).unwrap();
        fs::write(self.at("ports.json"), json!({"COM8":"OTHER-B02"}).to_string()).unwrap();
    }
    pub fn command(&self, args: &[&str]) -> Command {
        self.command_of(built("serialwrap-share", env!("CARGO_BIN_EXE_serialwrap-share")), args)
    }
    pub fn command_of(&self, program: PathBuf, args: &[&str]) -> Command {
        let mut command = Command::new(program);
        command.arg("share").args(args).env("SERIALWRAP_TEST_SHARE_SITE", self.at("site.json"))
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        command
    }
    /// 執行到結束；回傳（結束碼、stdout、stderr）。
    pub fn run(&self, args: &[&str]) -> (i32, String, String) {
        let done = self.command(args).output().unwrap();
        (done.status.code().unwrap_or(-1), String::from_utf8(done.stdout).unwrap(), String::from_utf8(done.stderr).unwrap())
    }
    pub fn json(&self, args: &[&str]) -> Value {
        let (code, out, err) = self.run(args);
        assert_eq!(code, 0, "{args:?} {out} {err}");
        serde_json::from_str(&out).unwrap()
    }
    pub fn share(&self, args: &[&str]) -> Share {
        self.start(self.command(args))
    }
    pub fn start(&self, mut command: Command) -> Share {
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
    pub fn events(&self) -> Vec<String> {
        fs::read_to_string(self.at("bin/events.txt")).unwrap_or_default().lines().map(str::to_string).collect()
    }
    /// 假隧道的公開入口；隧道從未啟動時沒有。
    pub fn public(&self) -> Option<SocketAddr> {
        fs::read_to_string(self.at("bin/public")).ok()?.parse().ok()
    }
    pub fn daemons(&self) -> Vec<SocketAddr> {
        self.events().iter().filter_map(|l| l.strip_prefix("daemon ").and_then(|a| a.parse().ok())).collect()
    }
    /// 每次占用者查詢：查詢行程的 listener、pid 與收到的要求。
    pub fn lookups(&self) -> Vec<(SocketAddr, u32, Value)> {
        self.events().iter().filter_map(|l| {
            let mut parts = l.strip_prefix("lookup ")?.splitn(3, ' ');
            Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, serde_json::from_str(parts.next()?).ok()?))
        }).collect()
    }
    /// 子程序是否已結束：它們的 listener 是唯一可由外部觀察、且兩個平台相同的證據。
    pub fn everything_ended(&self) {
        let mut ports = self.daemons();
        ports.extend(self.lookups().into_iter().map(|(port, ..)| port));
        ports.extend(self.public());
        for port in ports {
            eventually(&format!("{port} 已關閉"), || TcpStream::connect(port).is_err());
        }
    }
    /// 子程序看得到的 argv 與環境變數。
    pub fn records(&self) -> String {
        files(&self.at("bin")).into_iter().filter(|p| p.extension().is_some_and(|e| e == "json"))
            .map(|p| fs::read_to_string(p).unwrap()).collect()
    }
}
pub struct Share {
    pub child: Child,
    pub out: BufReader<ChildStdout>,
    pub log: std::sync::Arc<std::sync::Mutex<String>>,
    reader: Option<std::thread::JoinHandle<()>>,
}
impl Share {
    pub fn invitation(&mut self) -> Value {
        let mut line = String::new();
        self.out.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap_or_else(|_| panic!("{line:?}\n{}", self.log.lock().unwrap()))
    }
    /// 等到結束；回傳（結束碼、其餘 stdout、全部 stderr）。
    pub fn finish(mut self) -> (Option<i32>, String, String) {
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
/// 讓 `dir/site.json` 之後啟動的命令在遇到有人持有鎖、也讀過記錄之後停住一次，直到測試放行。
pub struct Pause(PathBuf);
impl Pause {
    pub fn new(dir: &Path) -> Self {
        let (file, mark) = (dir.join("site.json"), dir.join("paused"));
        let mut site: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        site["pause"] = json!(mark);
        fs::write(file, site.to_string()).unwrap();
        Self(mark)
    }
    /// 等到命令停住；沒有等持鎖者就結束的命令不會停在這裡。
    pub fn reached(&self, command: &mut Child) {
        eventually("命令遇到有人持有鎖", || {
            assert!(command.try_wait().unwrap().is_none(), "命令沒有等持鎖者就結束了");
            self.0.exists()
        });
    }
    pub fn resume(self) {
        fs::remove_file(self.0).unwrap();
    }
}
pub fn eventually(what: &str, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < end, "逾時：{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}
pub fn files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        if entry.path().is_dir() { found.extend(files(&entry.path())) } else { found.push(entry.path()) }
    }
    found
}
pub fn code_of(invitation: &Value) -> (String, ConnectionCode) {
    let text = invitation["connect_command"].as_str().unwrap().strip_prefix("serialwrap connect '").unwrap().strip_suffix('\'').unwrap();
    (text.to_string(), ConnectionCode::decode(text).unwrap())
}
pub fn dial(site: &Site, code: &ConnectionCode) -> Result<Client<TcpStream>, ()> {
    let socket = TcpStream::connect(site.public().ok_or(())?).map_err(|_| ())?;
    socket.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    Client::connect(socket, &code.host, &code.server_cert_sha256)
}
pub fn banner(url: &Value) -> String {
    let socket = TcpStream::connect(url.as_str().unwrap().strip_prefix("telnet://").unwrap()).unwrap();
    socket.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    let mut line = String::new();
    let _ = BufReader::new(socket).read_line(&mut line);
    line.trim_end().to_string()
}
/// 本機 Tera Term 的替身。
pub struct Console(pub TcpStream, String);
impl Console {
    pub fn open(url: &Value) -> Self {
        let socket = TcpStream::connect(url.as_str().unwrap().strip_prefix("telnet://127.0.0.1:").map(|p| format!("127.0.0.1:{p}")).unwrap()).unwrap();
        socket.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
        Self(socket, String::new())
    }
    pub fn sees(&mut self, want: &str) {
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
pub fn ready(client: &mut Client<TcpStream>) {
    eventually("板子 READY", || client.call(list()).unwrap()["sessions"][0]["state"] == "READY");
}
pub fn claim(site: &Site, code: &ConnectionCode, resume: &str) -> (Client<TcpStream>, Value) {
    let mut client = dial(site, code).unwrap();
    let reply = client.call(json!({"method":"claim","params":{"share_id":code.share_id,"invite":code.invite,"resume_secret":resume}})).unwrap();
    (client, reply)
}
pub fn list() -> Value {
    json!({"method":"session.list","params":{}})
}
pub fn submit(com: &str, cmd: &str) -> Value {
    json!({"method":"command.submit","params":{"selector":com,"cmd":cmd,"source":"agent:x","mode":"line","priority":10,"timeout_s":10.0}})
}
