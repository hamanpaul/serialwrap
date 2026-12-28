//! 固定入口、憑證 pin、provider 可見內容與 helper 程序界線。
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::Duration,
};
use sw_share::{
    wire::{Client, ConnectionCode, Identity, Server},
    Clock, Daemon, DaemonError, Gateway,
};
struct ClockZero;
impl Clock for ClockZero {
    fn now(&self) -> Duration {
        Duration::ZERO
    }
}
struct FakeDaemon(Arc<Mutex<Vec<String>>>);
impl Daemon for FakeDaemon {
    fn call(&mut self, method: &str, _: Value) -> Result<Value, DaemonError> {
        self.0.lock().unwrap().push(method.into());
        Ok(match method {
            "session.list" => {
                json!({"ok":true,"sessions":[{"session_id":"s","com":"COM20","state":"READY","platform":"shell"}]})
            }
            "command.submit" => json!({"ok":true,"cmd_id":"t"}),
            _ => json!({"ok":false}),
        })
    }
}
fn request(method: &str, params: Value) -> Value {
    json!({"method":method,"params":params})
}
fn connect(address: std::net::SocketAddr, pin: &str) -> Result<Client<TcpStream>, ()> {
    let s = TcpStream::connect(address).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s.set_write_timeout(Some(Duration::from_secs(3))).unwrap();
    Client::connect(s, "demo.trycloudflare.com", pin)
}
/// 入口是公開的：連上後不說話、或只做完 WebSocket 交握就停住的陌生連線，都不能延後停止。
/// Windows 上關閉 socket 叫不醒另一個執行緒正在等的讀取，停止不可以依賴它。
#[test]
fn silent_strangers_do_not_delay_the_stop() {
    let (g, _) = Gateway::new(Box::new(FakeDaemon(Default::default())), Arc::new(ClockZero), "COM20", "s", true);
    let mut server = Server::start(g, Identity::generate().unwrap()).unwrap();
    let _silent = TcpStream::connect(server.address).unwrap();
    let mut greeted = TcpStream::connect(server.address).unwrap();
    greeted.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    // 分兩段送、中間停頓超過一次輪詢：交握要接得起來。
    let (first, rest) = "GET /v1/share HTTP/1.1\r\nHost: demo.trycloudflare.com\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n".split_at(40);
    greeted.write_all(first.as_bytes()).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    greeted.write_all(rest.as_bytes()).unwrap();
    let mut answer = String::new();
    BufReader::new(greeted.try_clone().unwrap()).read_line(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 101"), "{answer}");
    let start = std::time::Instant::now();
    server.stop();
    assert!(start.elapsed() < Duration::from_secs(1), "停止花了 {:?}", start.elapsed());
}
#[test]
fn public_self_probe_required_before_publish() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (g, c) = Gateway::new(
        Box::new(FakeDaemon(calls.clone())),
        Arc::new(ClockZero),
        "COM20",
        "s",
        true,
    );
    let identity = Identity::generate().unwrap();
    let pin = identity.fingerprint.clone();
    let mut server = Server::start(g.clone(), identity).unwrap();
    assert!(connect(server.address, &"0".repeat(64)).is_err());
    assert!(calls.lock().unwrap().is_empty());
    let mut client = connect(server.address, &pin).unwrap();
    assert_eq!(
        client.call(request("session.list", json!({}))).unwrap()["error_code"],
        "SHARE_INVITE_INVALID"
    );
    assert!(calls.lock().unwrap().is_empty());
    let mut probe = connect(server.address, &pin).unwrap();
    assert_eq!(
        probe
            .call(request(
                "probe",
                json!({"share_id":c.share_id,"secret":c.probe})
            ))
            .unwrap()["ok"],
        true
    );
    let code = g.publish("demo.trycloudflare.com", &pin, 12345).unwrap();
    let decoded = ConnectionCode::decode(&code).unwrap();
    assert_eq!(decoded.server_cert_sha256, pin);
    let mut client = connect(server.address, &pin).unwrap();
    assert_eq!(client.call(request("claim",json!({"share_id":c.share_id,"invite":decoded.invite,"resume_secret":"b".repeat(64)}))).unwrap()["ok"],true);
    let mut replacement = connect(server.address, &pin).unwrap();
    assert_eq!(
        replacement
            .call(request(
                "resume",
                json!({"share_id":c.share_id,"resume_secret":"b".repeat(64)})
            ))
            .unwrap()["ok"],
        true
    );
    let n = calls.lock().unwrap().len();
    if let Ok(reply) = client.call(request("session.list", json!({}))) {
        assert_eq!(reply["error_code"], "SHARE_INVITE_INVALID");
    }
    assert_eq!(calls.lock().unwrap().len(), n);
    server.stop();
    assert_ended(replacement.call(request("session.list", json!({}))));
    assert_eq!(calls.lock().unwrap().len(), n);
}
#[cfg(all(test, windows))]
const RESET_DROPS_UNREAD: bool = true;
#[cfg(all(test, unix))]
const RESET_DROPS_UNREAD: bool = false;
/// 停止後才送出的請求要收到已認證的停止通知。受邀端只支援 WSL／Linux；Windows 收到連線重設時會丟棄尚未讀取的資料，
/// 所以在 Windows 上也接受「沒有回覆」，但不得是其他回覆。
fn assert_ended(reply: Result<Value, ()>) {
    match reply {
        Ok(reply) => assert_eq!(reply["error_code"], "SHARE_ENDED"),
        Err(()) => assert!(RESET_DROPS_UNREAD, "沒有收到已認證的停止通知"),
    }
}
/// provider 可觀察的明文邊界，負向對照必須證明可捕捉 URI 與 headers。
fn accept_provider<S: Read + Write>(socket: S, capture: &Arc<Mutex<Vec<u8>>>) -> tungstenite::WebSocket<S> {
    tungstenite::accept_hdr(socket, |req: &tungstenite::handshake::server::Request,
        response: tungstenite::handshake::server::Response| {
        let mut bytes = capture.lock().unwrap();
        bytes.extend_from_slice(req.uri().to_string().as_bytes());
        for (name, value) in req.headers() {
            bytes.extend_from_slice(name.as_str().as_bytes());
            bytes.extend_from_slice(value.as_bytes());
        }
        Ok(response)
    }).map_err(|_| ()).unwrap()
}

#[test]
fn fake_provider_cannot_read_invite_or_commands_header_observation_control() {
    use tungstenite::client::IntoClientRequest;
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let captured = Arc::new(Mutex::new(Vec::new()));
    let capture = captured.clone();
    let provider = std::thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        let mut ws = accept_provider(socket, &capture);
        assert!(matches!(ws.read().unwrap(), tungstenite::Message::Binary(_)));
    });
    let mut req = "ws://demo.trycloudflare.com/v1/share?leak=uri-sentinel".into_client_request().unwrap();
    req.headers_mut().insert("x-negative-control", "header-sentinel".parse().unwrap());
    let (mut ws, _) = tungstenite::client::client(req, TcpStream::connect(address).unwrap()).unwrap();
    ws.send(tungstenite::Message::Binary(vec![1].into())).unwrap();
    provider.join().unwrap();
    let text = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    assert!(text.contains("uri-sentinel"));
    assert!(text.contains("header-sentinel"));
}

#[test]
fn network_recovers_with_same_alias_and_console_url_authenticated_idle() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (g, c) = Gateway::new(Box::new(FakeDaemon(calls.clone())), Arc::new(ClockZero), "COM20", "s", true);
    let identity = Identity::generate().unwrap();
    let pin = identity.fingerprint.clone();
    let mut server = Server::start(g.clone(), identity).unwrap();
    let mut probe = connect(server.address, &pin).unwrap();
    assert_eq!(probe.call(request("probe", json!({"share_id":c.share_id,"secret":c.probe}))).unwrap()["ok"], true);
    g.publish("demo.trycloudflare.com", &pin, 0).unwrap();
    let mut client = connect(server.address, &pin).unwrap();
    assert_eq!(client.call(request("claim", json!({"share_id":c.share_id,"invite":c.invite,"resume_secret":"b".repeat(64)}))).unwrap()["ok"], true);
    // 這裡量的是 OS socket idle timeout，不是授權期限，必須跨過真實五秒。
    std::thread::sleep(Duration::from_secs(6));
    let n = calls.lock().unwrap().len();
    assert_eq!(client.call(request("session.list", json!({}))).unwrap()["ok"], true);
    assert_eq!(calls.lock().unwrap().len(), n + 1);
    server.stop();
    assert_ended(client.call(request("session.list", json!({}))));
}

/// 本機假 provider 終止外層 TLS，捕捉解密後的 WS 流量；不得看見內層秘密。
#[test]
fn fake_provider_cannot_read_invite_or_commands() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let (g, c) = Gateway::new(
        Box::new(FakeDaemon(calls)),
        Arc::new(ClockZero),
        "COM20",
        "s",
        true,
    );
    let inner = Identity::generate().unwrap();
    let pin = inner.fingerprint.clone();
    let mut server = Server::start(g.clone(), inner).unwrap();
    let outer = Identity::generate().unwrap();
    let outer_pin = outer.fingerprint.clone();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let origin = server.address;
    let captured = Arc::new(Mutex::new(Vec::new()));
    let capture = captured.clone();
    let provider = std::thread::spawn(move || {
        let (socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let outer =
            rustls::StreamOwned::new(rustls::ServerConnection::new(outer.config).unwrap(), socket);
        // 假 provider 同時終止外層 TLS 與 WS，捕捉解除 masking 後的 payload。
        // 若少了內層 TLS，這裡會直接看見 JSON，不能靠 WS masking 取得假陰性。
        let mut front = accept_provider(outer, &capture);
        let origin = TcpStream::connect(origin).unwrap();
        origin
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let (mut back, _) =
            tungstenite::client::client("ws://demo.trycloudflare.com/v1/share", origin).unwrap();
        front
            .get_mut()
            .sock
            .set_read_timeout(Some(Duration::from_millis(30)))
            .unwrap();
        back.get_mut()
            .set_read_timeout(Some(Duration::from_millis(30)))
            .unwrap();
        let mut binary_frames = 0;
        let start = std::time::Instant::now();
        while start.elapsed() < Duration::from_secs(3) {
            match front.read() {
                Ok(message) => {
                    if let tungstenite::Message::Binary(data) = &message {
                        capture.lock().unwrap().extend_from_slice(data);
                        binary_frames += 1;
                    }
                    if back.send(message).is_err() {
                        break;
                    }
                }
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break,
            }
            match back.read() {
                Ok(message) => {
                    if let tungstenite::Message::Binary(data) = &message {
                        capture.lock().unwrap().extend_from_slice(data);
                        binary_frames += 1;
                    }
                    if front.send(message).is_err() {
                        break;
                    }
                }
                Err(tungstenite::Error::Io(e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                Err(_) => break,
            }
        }
        let _ = back.get_mut().shutdown(Shutdown::Both);
        binary_frames
    });
    let socket = TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let tls = rustls::StreamOwned::new(
        rustls::ClientConnection::new(
            sw_share::wire::pinned_config(&outer_pin).unwrap(),
            rustls::pki_types::ServerName::try_from("share.invalid").unwrap(),
        )
        .unwrap(),
        socket,
    );
    let mut client = Client::connect(tls, "demo.trycloudflare.com", &pin).unwrap();
    assert_eq!(
        client
            .call(request(
                "probe",
                json!({"share_id":c.share_id,"secret":c.probe})
            ))
            .unwrap()["ok"],
        true
    );
    g.publish("demo.trycloudflare.com", &pin, 0).unwrap();
    assert_eq!(
        client
            .call(request(
                "claim",
                json!({"share_id":c.share_id,"invite":c.invite,"resume_secret":"b".repeat(64)})
            ))
            .unwrap()["ok"],
        true
    );
    let cmd = "echo hidden-marker-414";
    assert_eq!(
        client
            .call(request(
                "command.submit",
                json!({"selector":"COM20","cmd":cmd,"source":"agent:diag"})
            ))
            .unwrap()["ok"],
        true
    );
    drop(client);
    assert!(provider.join().unwrap() > 0, "必須捕捉解除 masking 後的 binary payload");
    server.stop();
    let bytes = captured.lock().unwrap();
    assert!(!bytes.is_empty());
    assert!(String::from_utf8_lossy(&bytes).contains("/v1/share"));
    for secret in [&c.invite, &c.probe, &"b".repeat(64), cmd] {
        assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()));
    }
}

/// W3 的假 daemon 同時提供命令結果與本機 console RX；真實 Telnet 整合留在 W5。
#[test]
fn bench_submit_and_local_telnet_observe_same_marker() {
    struct ConsoleDaemon(TcpStream);
    impl Daemon for ConsoleDaemon {
        fn call(&mut self, method: &str, params: Value) -> Result<Value, DaemonError> {
            Ok(match method {
                "session.list" => {
                    json!({"ok":true,"sessions":[{"session_id":"s","com":"COM20","state":"READY","platform":"shell"}]})
                }
                "command.submit" => {
                    assert_eq!(
                        params,
                        json!({"selector":"s","cmd":"echo w3-marker","source":"agent:diag","mode":"line","priority":10,"timeout_s":10.0})
                    );
                    self.0.write_all(b"w3-marker\n").map_err(|_| ())?;
                    json!({"ok":true,"cmd_id":"t"})
                }
                "command.get" => {
                    assert_eq!(params, json!({"cmd_id":"t"}));
                    json!({"ok":true,"command":{"cmd_id":"t","status":"done","stdout":"w3-marker\n"}})
                }
                _ => panic!("不得派送不明方法"),
            })
        }
    }
    let local = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let socket = TcpStream::connect(local.local_addr().unwrap()).unwrap();
    let (console, _) = local.accept().unwrap();
    console
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let (g, c) = Gateway::new(
        Box::new(ConsoleDaemon(socket)),
        Arc::new(ClockZero),
        "COM20",
        "s",
        true,
    );
    let identity = Identity::generate().unwrap();
    let pin = identity.fingerprint.clone();
    let mut server = Server::start(g.clone(), identity).unwrap();
    let mut client = connect(server.address, &pin).unwrap();
    assert_eq!(
        client
            .call(request(
                "probe",
                json!({"share_id":c.share_id,"secret":c.probe})
            ))
            .unwrap()["ok"],
        true
    );
    g.publish("demo.trycloudflare.com", &pin, 0).unwrap();
    assert_eq!(
        client
            .call(request(
                "claim",
                json!({"share_id":c.share_id,"invite":c.invite,"resume_secret":"b".repeat(64)})
            ))
            .unwrap()["ok"],
        true
    );
    assert_eq!(
        client
            .call(request(
                "command.submit",
                json!({"selector":"COM20","cmd":"echo w3-marker","source":"agent:diag"})
            ))
            .unwrap()["ok"],
        true
    );
    let result = client
        .call(request("command.get", json!({"cmd_id":"t"})))
        .unwrap();
    let mut marker = String::new();
    BufReader::new(console).read_line(&mut marker).unwrap();
    assert_eq!(result["command"]["stdout"], marker);
    assert_eq!(marker, "w3-marker\n");
    server.stop();
}
#[test]
fn connection_code_rejects_extra_duplicate_host_and_oversize() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    let valid = json!({"v":1,"provider":"quick","host":"demo.trycloudflare.com","share_id":"a".repeat(32),"server_cert_sha256":"b".repeat(64),"invite":"c".repeat(64),"expires_at":0});
    let code = |v: &Value| format!("sw1:{}", URL_SAFE_NO_PAD.encode(v.to_string()));
    assert!(ConnectionCode::decode(&code(&valid)).is_ok());
    for host in [
        "localhost",
        "demo.trycloudflare.com:443",
        "user@demo.trycloudflare.com",
        "a.b.trycloudflare.com",
        "demo.trycloudflare.com/a",
        "demo.trycloudflare.com?x",
        "-a.trycloudflare.com",
    ] {
        let mut v = valid.clone();
        v["host"] = json!(host);
        assert!(ConnectionCode::decode(&code(&v)).is_err());
    }
    let mut extra = valid.clone();
    extra["argv"] = json!("secret");
    assert!(ConnectionCode::decode(&code(&extra)).is_err());
    let duplicate = valid
        .to_string()
        .replacen('{', "{\"host\":\"evil.trycloudflare.com\",", 1);
    assert!(ConnectionCode::decode(&format!("sw1:{}", URL_SAFE_NO_PAD.encode(duplicate))).is_err());
    assert!(ConnectionCode::decode(&"x".repeat(2049)).is_err());
}
#[test]
fn helper_control_uses_stdin_and_never_logs_secrets() {
    helper_stop_evidence(false);
}
#[test]
fn disconnect_diagnosis_requires_authenticated_evidence_killed_helper_is_not_ended() {
    helper_stop_evidence(true);
}
fn helper_stop_evidence(killed: bool) {
    let private = tempfile::tempdir().unwrap();
    let daemon = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = daemon.local_addr().unwrap();
    let fake = std::thread::spawn(move || {
        let (socket, _) = daemon.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut stream = BufReader::new(socket);
        let mut raw = String::new();
        if stream.read_line(&mut raw).unwrap() > 0 {
            let request: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(request["method"], "session.list");
            stream.get_mut().write_all(b"{\"ok\":true,\"sessions\":[{\"session_id\":\"s\",\"com\":\"COM20\",\"state\":\"READY\",\"platform\":\"shell\"}]}\n").unwrap();
        }
    });
    let mut helper = Command::new(env!("CARGO_BIN_EXE_serialwrap-share"))
        .current_dir(private.path())
        .env("HOME", private.path())
        .env("XDG_CONFIG_HOME", private.path())
        .env("XDG_STATE_HOME", private.path())
        .env("XDG_RUNTIME_DIR", private.path())
        .env("SERIALWRAP_CONFIG_DIR", private.path())
        .env("SERIALWRAP_STATE_DIR", private.path())
        .env("SERIALWRAP_WAL_DIR", private.path())
        .env("SERIALWRAP_RUN_DIR", private.path())
        .env("SSLKEYLOGFILE", private.path().join("tls-keys"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut control = helper.stdin.take().unwrap();
    writeln!(
        control,
        "{}",
        json!({"endpoint":format!("tcp://{address}"),"com":"COM20","session_id":"s","profile":true})
    )
    .unwrap();
    let mut output = BufReader::new(helper.stdout.take().unwrap());
    let mut line = String::new();
    assert!(
        output.read_line(&mut line).unwrap() > 0,
        "helper 必須回報已綁入口"
    );
    let ready: Value = serde_json::from_str(&line).unwrap();
    let mut probe = connect(
        ready["endpoint"].as_str().unwrap().parse().unwrap(),
        ready["fingerprint"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(
        probe
            .call(request(
                "probe",
                json!({"share_id":ready["share_id"],"secret":ready["probe"]})
            ))
            .unwrap()["ok"],
        true
    );
    writeln!(
        control,
        "{}",
        json!({"op":"publish","host":"demo.trycloudflare.com","expires_at":12345})
    )
    .unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    let published: Value = serde_json::from_str(&line).unwrap();
    let code = ConnectionCode::decode(published["code"].as_str().unwrap()).unwrap();
    let mut peer = connect(ready["endpoint"].as_str().unwrap().parse().unwrap(), ready["fingerprint"].as_str().unwrap()).unwrap();
    assert_eq!(peer.call(request("claim", json!({"share_id":code.share_id,"invite":code.invite,"resume_secret":"b".repeat(64)}))).unwrap()["ok"], true);
    if killed {
        helper.kill().unwrap();
        assert!(!helper.wait().unwrap().success());
        assert!(peer.call(request("session.list", json!({}))).is_err(), "行程被殺沒有已認證停止證據");
    } else {
        // 另留未完成握手的 peer，不能延後撤權或停止。
        let _silent = TcpStream::connect(ready["endpoint"].as_str().unwrap()).unwrap();
        let start = std::time::Instant::now();
        writeln!(control, "{{\"op\":\"revoke\"}}").unwrap();
        drop(control);
        line.clear();
        output.read_line(&mut line).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["ok"], true);
        assert!(helper.wait().unwrap().success());
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_ended(peer.call(request("session.list", json!({}))));
        assert!(peer.call(request("session.list", json!({}))).is_err(), "停止後不能派送工作");
        assert!(probe.call(request("session.list", json!({}))).is_err(), "未認證的 probe 不得收到 ended");
    }
    let mut stderr = String::new();
    helper
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert!(!stderr.contains(&code.invite));
    assert!(!stderr.contains(ready["probe"].as_str().unwrap()));
    assert_eq!(
        std::fs::read_dir(private.path()).unwrap().count(),
        0,
        "helper 不得產生日誌、WAL、狀態檔或 TLS key log"
    );
    fake.join().unwrap();
}
