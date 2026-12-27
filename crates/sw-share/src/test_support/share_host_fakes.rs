//! 分享端行程層測試的替身：依檔名扮演 `serialwrapd` 或 `cloudflared`，只使用 loopback，不碰序列埠與外網。
//!
//! 同目錄 `plan.json` 給 COM；假公開位址由隧道寫入 `public`；同目錄出現 `hold`、`daemon-exit`、`no-tunnel` 時改變行為。
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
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
    if role == "serialwrapd" { daemon(&stage, &args) } else { tunnel(&stage, &args) }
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
    let rpc = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let console = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = rpc.local_addr().unwrap();
    stage.event(&format!("daemon {endpoint}"));
    let mut pipe = sw_pal::share_pipe::SharePipe::inherited(value(args, "--share-report-pipe").parse().unwrap()).unwrap();
    pipe.report(&format!("tcp://{endpoint}"), &value(args, "--share-generation")).unwrap();
    record_rx(&root, &com);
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
    eprintln!("INF |  https://calm-river-demo.trycloudflare.com  |");
    eprintln!("INF Registered tunnel connection connIndex=0");
    for socket in listener.incoming().flatten() {
        stage.event("public connection");
        let Ok(inner) = TcpStream::connect(&origin) else { continue };
        let (a, b) = (socket.try_clone().unwrap(), inner.try_clone().unwrap());
        thread::spawn(move || copy(socket, inner));
        thread::spawn(move || copy(b, a));
    }
}
fn copy(mut from: TcpStream, mut to: TcpStream) {
    let _ = io::copy(&mut from, &mut to);
    let _ = to.shutdown(std::net::Shutdown::Both);
}
