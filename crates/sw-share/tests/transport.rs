//! 固定入口、憑證 pin、provider 可見內容與 helper 程序界線。
use serde_json::{json,Value};
use std::{io::{BufRead,BufReader,Read,Write}, net::{TcpListener,TcpStream,Shutdown}, process::{Command,Stdio}, sync::{Arc,Mutex}, time::Duration};
use sw_share::{Clock,Daemon,Gateway,wire::{Client,Identity,Server,ConnectionCode}};
struct ClockZero;
impl Clock for ClockZero {fn now(&self)->Duration{Duration::ZERO}}
struct FakeDaemon(Arc<Mutex<Vec<String>>>);
impl Daemon for FakeDaemon {fn call(&mut self,method:&str,_:Value)->Result<Value,()> {self.0.lock().unwrap().push(method.into());Ok(match method {"session.list"=>json!({"ok":true,"sessions":[{"session_id":"s","com":"COM20","state":"READY","platform":"shell"}]}),"command.submit"=>json!({"ok":true,"cmd_id":"t"}),_=>json!({"ok":false})})}}
fn request(method:&str,params:Value)->Value{json!({"method":method,"params":params})}
fn connect(address:std::net::SocketAddr,pin:&str)->Result<Client<TcpStream>,()> {let s=TcpStream::connect(address).unwrap();s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();s.set_write_timeout(Some(Duration::from_secs(3))).unwrap();Client::connect(s,"demo.trycloudflare.com",pin)}
#[test]
fn public_self_probe_required_before_publish() {
    let calls=Arc::new(Mutex::new(Vec::new()));let(g,c)=Gateway::new(Box::new(FakeDaemon(calls.clone())),Arc::new(ClockZero),"COM20","s",true);
    let identity=Identity::generate().unwrap();let pin=identity.fingerprint.clone();let mut server=Server::start(g.clone(),identity).unwrap();
    assert!(connect(server.address,&"0".repeat(64)).is_err());assert!(calls.lock().unwrap().is_empty());
    let mut client=connect(server.address,&pin).unwrap();assert_eq!(client.call(request("session.list",json!({}))).unwrap()["error_code"],"SHARE_INVITE_INVALID");assert!(calls.lock().unwrap().is_empty());
    let mut probe=connect(server.address,&pin).unwrap();assert_eq!(probe.call(request("probe",json!({"share_id":c.share_id,"secret":c.probe}))).unwrap()["ok"],true);
    let code=g.publish("demo.trycloudflare.com",&pin,12345).unwrap();let decoded=ConnectionCode::decode(&code).unwrap();assert_eq!(decoded.server_cert_sha256,pin);
    let mut client=connect(server.address,&pin).unwrap();assert_eq!(client.call(request("claim",json!({"share_id":c.share_id,"invite":decoded.invite,"resume_secret":"b".repeat(64)}))).unwrap()["ok"],true);
    let mut replacement=connect(server.address,&pin).unwrap();assert_eq!(replacement.call(request("resume",json!({"share_id":c.share_id,"resume_secret":"b".repeat(64)}))).unwrap()["ok"],true);
    assert!(client.call(request("session.list",json!({}))).is_err() || !g.active(1));
    server.stop();assert!(replacement.call(request("session.list",json!({}))).is_err());
}
/// 本機假 provider 終止外層 TLS，捕捉解密後的 WS 流量；不得看見內層秘密。
#[test]
fn fake_provider_cannot_read_invite_or_commands() {
    let calls=Arc::new(Mutex::new(Vec::new()));let(g,c)=Gateway::new(Box::new(FakeDaemon(calls)),Arc::new(ClockZero),"COM20","s",true);
    let inner=Identity::generate().unwrap();let pin=inner.fingerprint.clone();let mut server=Server::start(g.clone(),inner).unwrap();
    let outer=Identity::generate().unwrap();let outer_pin=outer.fingerprint.clone();let listener=TcpListener::bind(("127.0.0.1",0)).unwrap();let address=listener.local_addr().unwrap();let origin=server.address;
    let captured=Arc::new(Mutex::new(Vec::new()));let capture=captured.clone();
    let provider=std::thread::spawn(move|| {
        let (socket,_)=listener.accept().unwrap();socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut outer=rustls::StreamOwned::new(rustls::ServerConnection::new(outer.config).unwrap(),socket);
        let mut origin=TcpStream::connect(origin).unwrap();origin.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        // HTTP upgrade 一次往返後，逐次轉送 WS 訊息；只記錄外層解密 bytes。
        let mut header=Vec::new();loop {let mut b=[0];outer.read_exact(&mut b).unwrap();header.push(b[0]);if header.ends_with(b"\r\n\r\n"){break;}}
        capture.lock().unwrap().extend_from_slice(&header);origin.write_all(&header).unwrap();
        let mut response=Vec::new();loop {let mut b=[0];origin.read_exact(&mut b).unwrap();response.push(b[0]);if response.ends_with(b"\r\n\r\n"){break;}}outer.write_all(&response).unwrap();outer.flush().unwrap();
        // TLS 握手及請求是單向交錯；以短 timeout 驅動兩個方向，不重新送任何 bytes。
        outer.sock.set_read_timeout(Some(Duration::from_millis(30))).unwrap();origin.set_read_timeout(Some(Duration::from_millis(30))).unwrap();
        let start=std::time::Instant::now();let mut buf=[0;32768];
        while start.elapsed()<Duration::from_secs(3) {
            match outer.read(&mut buf) {Ok(0)=>break,Ok(n)=>{capture.lock().unwrap().extend_from_slice(&buf[..n]);if origin.write_all(&buf[..n]).is_err(){break;}},Err(e) if matches!(e.kind(),std::io::ErrorKind::WouldBlock|std::io::ErrorKind::TimedOut)=>{},Err(_)=>break}
            match origin.read(&mut buf) {Ok(0)=>break,Ok(n)=>{capture.lock().unwrap().extend_from_slice(&buf[..n]);if outer.write_all(&buf[..n]).and_then(|_|outer.flush()).is_err(){break;}},Err(e) if matches!(e.kind(),std::io::ErrorKind::WouldBlock|std::io::ErrorKind::TimedOut)=>{},Err(_)=>break}
        }
        let _=origin.shutdown(Shutdown::Both);
    });
    let socket=TcpStream::connect(address).unwrap();socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let tls=rustls::StreamOwned::new(rustls::ClientConnection::new(sw_share::wire::pinned_config(&outer_pin).unwrap(),rustls::pki_types::ServerName::try_from("share.invalid").unwrap()).unwrap(),socket);
    let mut client=Client::connect(tls,"demo.trycloudflare.com",&pin).unwrap();
    assert_eq!(client.call(request("probe",json!({"share_id":c.share_id,"secret":c.probe}))).unwrap()["ok"],true);g.publish("demo.trycloudflare.com",&pin,0).unwrap();
    assert_eq!(client.call(request("claim",json!({"share_id":c.share_id,"invite":c.invite,"resume_secret":"b".repeat(64)}))).unwrap()["ok"],true);
    let cmd="echo hidden-marker-414";assert_eq!(client.call(request("command.submit",json!({"selector":"COM20","cmd":cmd,"source":"agent:diag"}))).unwrap()["ok"],true);
    drop(client);provider.join().unwrap();server.stop();let bytes=captured.lock().unwrap();assert!(!bytes.is_empty());for secret in [&c.invite,&c.probe,&"b".repeat(64),cmd] {assert!(!bytes.windows(secret.len()).any(|w|w==secret.as_bytes()));}
}
#[test]
fn connection_code_rejects_extra_duplicate_host_and_oversize() {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD,Engine};
    let valid=json!({"v":1,"provider":"quick","host":"demo.trycloudflare.com","share_id":"a".repeat(32),"server_cert_sha256":"b".repeat(64),"invite":"c".repeat(64),"expires_at":0});
    let code=|v:&Value|format!("sw1:{}",URL_SAFE_NO_PAD.encode(v.to_string()));assert!(ConnectionCode::decode(&code(&valid)).is_ok());
    for host in ["localhost","demo.trycloudflare.com:443","user@demo.trycloudflare.com","a.b.trycloudflare.com","demo.trycloudflare.com/a","demo.trycloudflare.com?x","-a.trycloudflare.com"] {let mut v=valid.clone();v["host"]=json!(host);assert!(ConnectionCode::decode(&code(&v)).is_err());}
    let mut extra=valid.clone();extra["argv"]=json!("secret");assert!(ConnectionCode::decode(&code(&extra)).is_err());
    let duplicate=valid.to_string().replacen('{',"{\"host\":\"evil.trycloudflare.com\",",1);assert!(ConnectionCode::decode(&format!("sw1:{}",URL_SAFE_NO_PAD.encode(duplicate))).is_err());assert!(ConnectionCode::decode(&"x".repeat(2049)).is_err());
}
#[test]
fn helper_control_uses_stdin_and_never_logs_secrets() {
    let daemon=TcpListener::bind(("127.0.0.1",0)).unwrap();let address=daemon.local_addr().unwrap();
    let fake=std::thread::spawn(move|| {let(socket,_)=daemon.accept().unwrap();socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();let mut stream=BufReader::new(socket);let mut raw=String::new();if stream.read_line(&mut raw).unwrap()>0 {let request:Value=serde_json::from_str(&raw).unwrap();assert_eq!(request["method"],"session.list");stream.get_mut().write_all(b"{\"ok\":true,\"sessions\":[{\"session_id\":\"s\",\"com\":\"COM20\",\"state\":\"READY\",\"platform\":\"shell\"}]}\n").unwrap();} });
    let mut helper=Command::new(env!("CARGO_BIN_EXE_serialwrap-share")).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    let mut control=helper.stdin.take().unwrap();writeln!(control,"{}",json!({"endpoint":format!("tcp://{address}"),"com":"COM20","session_id":"s","profile":true})).unwrap();
    let mut output=BufReader::new(helper.stdout.take().unwrap());let mut line=String::new();assert!(output.read_line(&mut line).unwrap()>0,"helper 必須回報已綁入口");let ready:Value=serde_json::from_str(&line).unwrap();
    let mut probe=connect(ready["endpoint"].as_str().unwrap().parse().unwrap(),ready["fingerprint"].as_str().unwrap()).unwrap();assert_eq!(probe.call(request("probe",json!({"share_id":ready["share_id"],"secret":ready["probe"]}))).unwrap()["ok"],true);
    writeln!(control,"{}",json!({"op":"publish","host":"demo.trycloudflare.com","expires_at":12345})).unwrap();line.clear();output.read_line(&mut line).unwrap();let published:Value=serde_json::from_str(&line).unwrap();let code=ConnectionCode::decode(published["code"].as_str().unwrap()).unwrap();
    writeln!(control,"{{\"op\":\"revoke\"}}").unwrap();drop(control);line.clear();output.read_line(&mut line).unwrap();assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["ok"],true);assert!(helper.wait().unwrap().success());let mut stderr=String::new();helper.stderr.take().unwrap().read_to_string(&mut stderr).unwrap();assert!(!stderr.contains(&code.invite));assert!(!stderr.contains(ready["probe"].as_str().unwrap()));fake.join().unwrap();
}
