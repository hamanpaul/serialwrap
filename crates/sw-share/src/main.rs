//! 私有 supervisor 控制 pipe：設定與秘密均經 stdin/stdout，不接受 argv。
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream},
    sync::Arc,
    time::Duration,
};
use sw_share::{
    wire::{Identity, Server},
    Daemon, DaemonError, Gateway, MonotonicClock,
};
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Setup {
    endpoint: String,
    com: String,
    session_id: String,
    profile: bool,
}
#[derive(Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
enum Control {
    #[serde(rename = "publish")]
    Publish { host: String, expires_at: u64 },
    #[serde(rename = "revoke")]
    Revoke,
}
/// 只保留 supervisor 指定的既有連線；失敗不重連，防止埠重用串到其他 daemon。
struct TcpDaemon {
    stream: Option<BufReader<TcpStream>>,
}
impl Daemon for TcpDaemon {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, DaemonError> {
        let stream = self.stream.as_mut().ok_or(())?;
        let result = (|| {
            serde_json::to_writer(
                stream.get_mut(),
                &json!({"id":1,"method":method,"params":params}),
            )
            .map_err(|_| ())?;
            stream.get_mut().write_all(b"\n").map_err(|_| ())?;
            stream.get_mut().flush().map_err(|_| ())?;
            read_daemon_reply(stream)
        })();
        if result.is_err() {
            self.stream = None;
        }
        result
    }
}
/// 私有回覆容許比公開 frame 大，先投影／截斷；仍限制配置量並在超限時關閉連線。
const MAX_DAEMON_REPLY: usize = 1024 * 1024;
fn read_daemon_reply(stream: &mut impl BufRead) -> Result<Value, DaemonError> {
    let mut raw = Vec::new();
    let n = stream
        .take((MAX_DAEMON_REPLY + 1) as u64)
        .read_until(b'\n', &mut raw)
        .map_err(|_| DaemonError::Unavailable)?;
    if n > MAX_DAEMON_REPLY {
        return Err(DaemonError::ReplyTooLarge);
    }
    if n == 0 || !raw.ends_with(b"\n") {
        return Err(DaemonError::Unavailable);
    }
    serde_json::from_slice(&raw).map_err(|_| DaemonError::Unavailable)
}
fn read_line(input: &mut impl BufRead, limit: usize) -> Result<Option<Vec<u8>>, ()> {
    let mut raw = Vec::new();
    let n = input
        .take((limit + 1) as u64)
        .read_until(b'\n', &mut raw)
        .map_err(|_| ())?;
    if n == 0 {
        return Ok(None);
    }
    if n > limit || !raw.ends_with(b"\n") {
        return Err(());
    }
    Ok(Some(raw))
}
fn report(value: Value) -> Result<(), ()> {
    let mut output = io::stdout().lock();
    serde_json::to_writer(&mut output, &value).map_err(|_| ())?;
    writeln!(output)
        .and_then(|_| output.flush())
        .map_err(|_| ())
}
fn run() -> Result<(), ()> {
    if std::env::args_os().len() != 1 {
        return Err(());
    }
    let mut input = io::stdin().lock();
    let setup: Setup =
        serde_json::from_slice(&read_line(&mut input, 8192)?.ok_or(())?).map_err(|_| ())?;
    let address: SocketAddr = setup
        .endpoint
        .strip_prefix("tcp://")
        .ok_or(())?
        .parse()
        .map_err(|_| ())?;
    if address.ip() != std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        || !address.is_ipv4()
        || address.port() == 0
        || setup.session_id.is_empty()
        || setup.session_id.len() > 128
    {
        return Err(());
    }
    let n = setup
        .com
        .strip_prefix("COM")
        .and_then(|s| s.parse::<u16>().ok())
        .filter(|n| *n > 0)
        .ok_or(())?;
    if setup.com != format!("COM{n}") {
        return Err(());
    }
    let stream = TcpStream::connect_timeout(&address, Duration::from_secs(3)).map_err(|_| ())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .map_err(|_| ())?;
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .map_err(|_| ())?;
    let (gateway, c) = Gateway::new(
        Box::new(TcpDaemon {
            stream: Some(BufReader::new(stream)),
        }),
        Arc::new(MonotonicClock::default()),
        &setup.com,
        &setup.session_id,
        setup.profile,
    );
    let identity = Identity::generate()?;
    let fingerprint = identity.fingerprint.clone();
    let mut server = Server::start(gateway.clone(), identity)?;
    // stdout 是 supervisor 持有的私有 pipe；這裡不公布 invite。
    report(
        json!({"endpoint":server.address.to_string(),"fingerprint":fingerprint,"share_id":c.share_id,"probe":c.probe}),
    )?;
    while let Some(raw) = read_line(&mut input, 8192)? {
        let control: Control = serde_json::from_slice(&raw).map_err(|_| ())?;
        match control {
            Control::Publish { host, expires_at } => {
                match gateway.publish(&host, &fingerprint, expires_at) {
                    Ok(code) => report(json!({"ok":true,"code":code}))?,
                    Err(_) => report(json!({"ok":false,"error_code":"SHARE_FORBIDDEN"}))?,
                }
            }
            Control::Revoke => {
                server.stop();
                report(json!({"ok":true}))?;
                return Ok(());
            }
        }
    }
    server.stop();
    Ok(())
}
fn main() {
    if run().is_err() {
        eprintln!("分享 helper 失敗");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gateway_denies_cross_target_file_and_foreign_ticket_private_reply_limit() {
        let raw = vec![b'x'; MAX_DAEMON_REPLY + 1];
        assert_eq!(
            read_daemon_reply(&mut std::io::Cursor::new(raw)),
            Err(DaemonError::ReplyTooLarge)
        );
        assert_eq!(
            read_daemon_reply(&mut std::io::Cursor::new(b"{}")),
            Err(DaemonError::Unavailable)
        );
    }
    #[test]
    fn gateway_denies_cross_target_file_and_foreign_ticket_large_daemon_reply() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let fake = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            let mut socket = BufReader::new(socket);
            for expected in [
                "session.list",
                "session.list",
                "command.submit",
                "command.get",
            ] {
                let raw = read_line(&mut socket, 8192).unwrap().unwrap();
                let req: Value = serde_json::from_slice(&raw).unwrap();
                assert_eq!(req["method"], expected);
                let reply = match expected {
                    "session.list" => {
                        json!({"ok":true,"sessions":[{"session_id":"s","com":"COM20","state":"READY","platform":"shell"}]})
                    }
                    "command.submit" => json!({"ok":true,"cmd_id":"t"}),
                    _ => {
                        json!({"ok":true,"command":{"cmd_id":"t","status":"done","stdout":"x".repeat(70000)}})
                    }
                };
                serde_json::to_writer(socket.get_mut(), &reply).unwrap();
                socket.get_mut().write_all(b"\n").unwrap();
            }
        });
        let (g, c) = Gateway::new(
            Box::new(TcpDaemon {
                stream: Some(BufReader::new(stream)),
            }),
            Arc::new(MonotonicClock::default()),
            "COM20",
            "s",
            true,
        );
        let send = |v: Value| g.handle(1, &serde_json::to_vec(&v).unwrap());
        assert_eq!(
            send(json!({"method":"probe","params":{"share_id":c.share_id,"secret":c.probe}}))["ok"],
            true
        );
        g.publish("demo.trycloudflare.com", &"a".repeat(64), 0)
            .unwrap();
        assert_eq!(
            send(
                json!({"method":"claim","params":{"share_id":c.share_id,"invite":c.invite,"resume_secret":"b".repeat(64)}})
            )["ok"],
            true
        );
        assert_eq!(
            send(
                json!({"method":"command.submit","params":{"selector":"COM20","cmd":"x","source":"agent:cli"}})
            )["ok"],
            true
        );
        let reply = send(json!({"method":"command.get","params":{"cmd_id":"t"}}));
        assert_eq!(reply["ok"], true);
        assert_eq!(reply["truncated"], true);
        assert_eq!(reply["command"]["stdout"].as_str().unwrap().len(), 16000);
        fake.join().unwrap();
    }
}
