//! 分享端行程層測試的替身：依檔名扮演 `serialwrapd`、`cloudflared` 或查詢占用者的 `serialwrap-share`，只使用 loopback，不碰序列埠與外網。
//!
//! 同目錄 `plan.json` 給 COM；假公開位址由隧道寫入 `public`；同目錄出現 `hold`、`daemon-exit`、`no-tunnel` 時改變行為。
//! `cut` 存在期間切斷並拒絕所有公開連線，移除後恢復；`tunnel-exit` 讓隧道行程結束。
//! `holders` 的內容原樣當作占用者查詢的回答，沒有這個檔案時回空清單；`holders-stuck` 讓查詢永遠沒有回答。
//! `busy-exit` 讓 daemon 回報 endpoint 後說一次 COM 被占用就立即結束。
//! `refuse` 讓 daemon 把檔案內容原樣寫到 stderr 就結束，不回報 endpoint。
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

struct Stage {
    dir: PathBuf,
    plan: Value,
}
impl Stage {
    fn flag(&self, name: &str) -> bool {
        self.dir.join(name).exists()
    }
    fn event(&self, line: &str) {
        let path = self.dir.join("events.txt");
        let mut file = fs::OpenOptions::new().append(true).create(true).open(path).unwrap();
        writeln!(file, "{line}").unwrap();
    }
}
fn main() {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().to_path_buf();
    let role = exe.file_stem().unwrap().to_string_lossy().into_owned();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let env: Vec<(String, String)> = std::env::vars().collect();
    let plan = serde_json::from_slice(&fs::read(dir.join("plan.json")).unwrap()).unwrap();
    let stage = Stage { dir, plan };
    let record = json!({"argv":args,"env":env});
    fs::write(stage.dir.join(format!("{role}.{}.json", std::process::id())), record.to_string()).unwrap();
    match role.as_str() {
        "serialwrapd" => daemon(&stage, &args),
        "serialwrap-share" => holders(&stage),
        _ => tunnel(&stage, &args),
    }
}
/// 查詢行程的 listener 是外部看得到它是否還在的證據。
fn holders(stage: &Stage) {
    let alive = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let mut request = String::new();
    io::stdin().lock().read_line(&mut request).unwrap();
    stage.event(&format!("lookup {} {} {}", alive.local_addr().unwrap(), std::process::id(), request.trim_end()));
    while stage.flag("holders-stuck") {
        thread::sleep(Duration::from_millis(20));
    }
    print!("{}", fs::read_to_string(stage.dir.join("holders")).unwrap_or_else(|_| "[]\n".into()));
}
fn value(args: &[String], name: &str) -> String {
    args[args.iter().position(|a| a == name).unwrap() + 1].clone()
}

fn daemon(stage: &Stage, args: &[String]) {
    let com = value(args, "--share-device");
    let root = PathBuf::from(value(args, "--share-root"));
    assert_eq!(com, stage.plan["com"].as_str().unwrap());
    // 大量診斷不得讓 supervisor 或本行程停住。
    for _ in 0..2000 {
        eprintln!("診斷輸出 {}", "x".repeat(80));
    }
    if let Ok(lines) = fs::read_to_string(stage.dir.join("refuse")) {
        eprint!("{lines}");
        std::process::exit(2);
    }
    let rpc = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let console = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = rpc.local_addr().unwrap();
    stage.event(&format!("daemon {endpoint}"));
    let mut pipe = sw_pal::share_pipe::SharePipe::inherited(value(args, "--share-report-pipe").parse().unwrap()).unwrap();
    pipe.report(&format!("tcp://{endpoint}"), &value(args, "--share-generation")).unwrap();
    record_rx(&root, &com);
    if stage.flag("busy-exit") {
        eprintln!("{}", sw_pal::share_device::WAITING_LINE);
        std::process::exit(3);
    }
    let console_endpoint = console.local_addr().unwrap().to_string();
    thread::spawn(move || {
        while let Ok((mut socket, _)) = console.accept() {
            let _ = socket.write_all(format!("board {endpoint}\r\n").as_bytes());
            thread::spawn(move || echo(socket));
        }
    });
    rpc.set_nonblocking(true).unwrap();
    loop {
        if stage.flag("daemon-exit") {
            let _ = fs::remove_file(stage.dir.join("daemon-exit"));
            std::process::exit(3);
        }
        if stage.flag("hold") {
            eprintln!("{}", sw_pal::share_device::WAITING_LINE);
        }
        if let Ok((socket, _)) = rpc.accept() {
            socket.set_nonblocking(false).unwrap();
            let stage = Stage { dir: stage.dir.clone(), plan: stage.plan.clone() };
            let (com, console) = (com.clone(), console_endpoint.clone());
            thread::spawn(move || serve(&stage, socket, &com, &console));
        }
        thread::sleep(Duration::from_millis(20));
    }
}
fn record_rx(root: &Path, com: &str) {
    use base64::{engine::general_purpose::STANDARD, Engine};
    fs::create_dir_all(root.join("wal")).unwrap();
    let row = json!({"seq":1,"com":com,"dir":"RX","payload_b64":STANDARD.encode(b"boot log\n")});
    let mut file = fs::OpenOptions::new().append(true).create(true).open(root.join("wal/raw.wal.ndjson")).unwrap();
    writeln!(file, "{row}").unwrap();
}
fn echo(mut socket: TcpStream) {
    let mut buf = [0; 512];
    while let Ok(n) = socket.read(&mut buf) {
        if n == 0 || socket.write_all(&buf[..n]).is_err() {
            break;
        }
    }
}
fn serve(stage: &Stage, socket: TcpStream, com: &str, console: &str) {
    let mut socket = BufReader::new(socket);
    let mut line = String::new();
    while socket.read_line(&mut line).is_ok_and(|n| n > 0) {
        let request: Value = serde_json::from_str(&line).unwrap();
        line.clear();
        let method = request["method"].as_str().unwrap_or("");
        let reply = match method {
            "session.list" => {
                let state = if stage.flag("hold") { "ATTACHING" } else { "READY" };
                json!({"ok":true,"sessions":[{"session_id":"s-1","com":com,"state":state,"platform":"shell","console_endpoint":console,"stale":false}]})
            }
            "daemon.stop" => json!({"ok":true,"stopping":true}),
            _ => json!({"ok":false,"error_code":"METHOD_NOT_FOUND"}),
        };
        if method == "daemon.stop" {
            // 收到釋放 COM 的要求時，分享閘道必須已經關閉。
            let origin = fs::read_to_string(stage.dir.join("origin")).ok().and_then(|o| o.parse::<SocketAddr>().ok());
            let open = origin.is_some_and(|a| TcpStream::connect_timeout(&a, Duration::from_secs(1)).is_ok());
            stage.event(&format!("release gateway_open={open}"));
        }
        let _ = writeln!(socket.get_mut(), "{reply}");
        if method == "daemon.stop" {
            std::process::exit(0);
        }
    }
}

fn tunnel(stage: &Stage, args: &[String]) {
    let origin = value(args, "--url").strip_prefix("http://").unwrap().to_string();
    fs::write(stage.dir.join("origin"), &origin).unwrap();
    assert!(!fs::read_to_string(value(args, "--config")).unwrap().trim().is_empty());
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let public = listener.local_addr().unwrap();
    fs::write(stage.dir.join("public"), public.to_string()).unwrap();
    stage.event(&format!("tunnel {public}"));
    if stage.flag("no-tunnel") {
        eprintln!("failed to request quick Tunnel: https://api.trycloudflare.com/tunnel");
        std::process::exit(1);
    }
    // 與真的 Quick Tunnel 相同：每個行程的 hostname 都不同，重新啟動後舊入口就沒有了。
    eprintln!("INF |  https://calm-river-{}.trycloudflare.com  |", std::process::id());
    eprintln!("INF Registered tunnel connection connIndex=0");
    let links = Arc::new(Mutex::new(Vec::<TcpStream>::new()));
    let (dir, open) = (stage.dir.clone(), links.clone());
    thread::spawn(move || loop {
        if dir.join("tunnel-exit").exists() {
            std::process::exit(1);
        }
        if dir.join("cut").exists() {
            for link in open.lock().unwrap().drain(..) {
                let _ = link.shutdown(Shutdown::Both);
            }
        }
        thread::sleep(Duration::from_millis(20));
    });
    for socket in listener.incoming().flatten() {
        if stage.flag("cut") {
            let _ = socket.shutdown(Shutdown::Both);
            continue;
        }
        stage.event("public connection");
        let Ok(inner) = TcpStream::connect(&origin) else { continue };
        let (a, b) = (socket.try_clone().unwrap(), inner.try_clone().unwrap());
        links.lock().unwrap().push(socket.try_clone().unwrap());
        thread::spawn(move || copy(socket, inner));
        thread::spawn(move || copy(b, a));
    }
}
fn copy(mut from: TcpStream, mut to: TcpStream) {
    let _ = io::copy(&mut from, &mut to);
    let _ = to.shutdown(Shutdown::Both);
}
