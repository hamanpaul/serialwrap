//! 固定 WebSocket 路徑內承載 TLS 1.3；provider 只看見加密的 binary frames。
use crate::{
    gateway::{ENDED, MAX_REPLY, MAX_REQUEST},
    Gateway,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use rustls::{
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime},
    DigitallySignedStruct, SignatureScheme,
};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read, Write},
    net::{Shutdown, SocketAddr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tungstenite::{protocol::WebSocketConfig, Message, WebSocket};

fn ioerr(_: impl std::fmt::Debug) -> io::Error {
    io::Error::other("分享傳輸失敗")
}
fn ws_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(32768))
        .max_frame_size(Some(32768))
        .write_buffer_size(0)
        .max_write_buffer_size(65536)
}
pub struct WsIo<S> {
    socket: WebSocket<S>,
    pending: std::io::Cursor<Vec<u8>>,
}
impl<S: Read + Write> WsIo<S> {
    pub fn new(socket: WebSocket<S>) -> Self {
        Self {
            socket,
            pending: std::io::Cursor::new(Vec::new()),
        }
    }
}
impl<S: Read + Write> Read for WsIo<S> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            let n = self.pending.read(out)?;
            if n > 0 {
                return Ok(n);
            }
            match self.socket.read().map_err(|e| match e {
                tungstenite::Error::Io(e) => e,
                other => ioerr(other),
            })? {
                Message::Binary(data) => self.pending = std::io::Cursor::new(data.to_vec()),
                Message::Ping(_) | Message::Pong(_) => self.socket.flush().map_err(ioerr)?,
                Message::Close(_) => return Ok(0),
                _ => return Err(ioerr(())),
            }
        }
    }
}
impl<S: Read + Write> Write for WsIo<S> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = buf.len().min(16384);
        self.socket
            .send(Message::Binary(buf[..n].to_vec().into()))
            .map_err(ioerr)?;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush().map_err(ioerr)
    }
}
fn read_frame(reader: &mut impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    let n = u32::from_be_bytes(header) as usize;
    if n == 0 || n > limit {
        return Err(ioerr(()));
    }
    let mut body = vec![0; n];
    reader.read_exact(&mut body)?;
    Ok(body)
}
fn write_frame(writer: &mut impl Write, raw: &[u8]) -> io::Result<()> {
    writer.write_all(&(raw.len() as u32).to_be_bytes())?;
    writer.write_all(raw)?;
    writer.flush()
}
fn fingerprint(der: &[u8]) -> String {
    Sha256::digest(der)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub struct Identity {
    pub config: Arc<rustls::ServerConfig>,
    pub fingerprint: String,
}
impl Identity {
    pub fn generate() -> Result<Self, ()> {
        let key =
            rcgen::generate_simple_self_signed(vec!["share.invalid".into()]).map_err(|_| ())?;
        let fp = fingerprint(key.cert.der());
        let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| ())?
        .with_no_client_auth()
        .with_single_cert(
            vec![key.cert.der().clone()],
            PrivatePkcs8KeyDer::from(key.signing_key.serialize_der()).into(),
        )
        .map_err(|_| ())?;
        config.max_early_data_size = 0;
        config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
        config.send_tls13_tickets = 0;
        Ok(Self {
            config: Arc::new(config),
            fingerprint: fp,
        })
    }
}
#[derive(Debug)]
struct Pin(String);
impl ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        end: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        if fingerprint(end.as_ref()) != self.0 {
            return Err(rustls::Error::General("分享憑證不符".into()));
        }
        Ok(ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("只接受 TLS 1.3".into()))
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            msg,
            cert,
            sig,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}
pub fn pinned_config(pin: &str) -> Result<Arc<rustls::ClientConfig>, ()> {
    if pin.len() != 64
        || !pin
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(());
    }
    let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])
    .map_err(|_| ())?
    .dangerous()
    .with_custom_certificate_verifier(Arc::new(Pin(pin.into())))
    .with_no_client_auth();
    config.enable_early_data = false;
    config.resumption = rustls::client::Resumption::disabled();
    Ok(Arc::new(config))
}
/// W4 的 WSS 傳輸由呼叫端供應；必先完成內層握手，才能交付秘密。
pub struct Client<S: Read + Write> {
    tls: rustls::StreamOwned<rustls::ClientConnection, WsIo<S>>,
}
impl<S: Read + Write> Client<S> {
    pub fn connect(stream: S, host: &str, pin: &str) -> Result<Self, ()> {
        let request = format!("ws://{host}/v1/share");
        let (ws, _) = tungstenite::client::client_with_config(request, stream, Some(ws_config()))
            .map_err(|_| ())?;
        let mut tls = rustls::StreamOwned::new(
            rustls::ClientConnection::new(
                pinned_config(pin)?,
                ServerName::try_from("share.invalid").map_err(|_| ())?,
            )
            .map_err(|_| ())?,
            WsIo::new(ws),
        );
        while tls.conn.is_handshaking() {
            tls.conn.complete_io(&mut tls.sock).map_err(|_| ())?;
        }
        Ok(Self { tls })
    }
    pub fn call(&mut self, request: Value) -> Result<Value, ()> {
        self.raw(&serde_json::to_vec(&request).map_err(|_| ())?)
    }
    pub fn raw(&mut self, request: &[u8]) -> Result<Value, ()> {
        if request.len() > MAX_REQUEST {
            return Err(());
        }
        // 本方法永不重送；遺失 submit 回覆由上層呈現 outcome unknown。
        if write_frame(&mut self.tls, request).is_err() {
            // 閘道可已送出 ended 後關閉；寫入失敗仍可讀取已抵達的認證通知。
            // 直接驅動 TLS 讀端，不能讓待寫資料再次阻止讀取，更不可重送請求。
            let mut incoming = ReceiveOnly { conn: &mut self.tls.conn, socket: &mut self.tls.sock };
            let reply: Value = serde_json::from_slice(&read_frame(&mut incoming, MAX_REPLY).map_err(|_| ())?).map_err(|_| ())?;
            return if reply["error_code"] == ENDED { Ok(reply) } else { Err(()) };
        }
        serde_json::from_slice(&read_frame(&mut self.tls, MAX_REPLY).map_err(|_| ())?)
            .map_err(|_| ())
    }
}
/// 僅在送出失敗後讀取停止證據；不 flush 或重送任何待寫請求。
struct ReceiveOnly<'a, S> {
    conn: &'a mut rustls::ClientConnection,
    socket: &'a mut WsIo<S>,
}
impl<S: Read + Write> Read for ReceiveOnly<'_, S> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.conn.reader().read(out) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if self.conn.read_tls(self.socket)? == 0 { return Ok(0); }
                    self.conn.process_new_packets().map_err(ioerr)?;
                }
                result => return result,
            }
        }
    }
}
/// 讀取最久等多久就回來檢查停止。
const POLL: Duration = Duration::from_millis(50);
/// 接受的連線。讀取一律每 [`POLL`] 回來一次：Windows 上從別的執行緒關閉 socket 叫不醒正在等的讀取。
/// WebSocket 交握不能從逾時接續，所以交握期間在這裡重試，直到要求停止或連線被關閉。
struct Accepted {
    socket: TcpStream,
    run: Arc<AtomicBool>,
    greeting: bool,
}
impl Read for Accepted {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.socket.read(out) {
                Err(e) if self.greeting && matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                    if !self.run.load(Ordering::SeqCst) { return Err(ioerr(())); }
                }
                result => return result,
            }
        }
    }
}
impl Write for Accepted {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.socket.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}
struct Peer {
    id: u64,
    socket: TcpStream,
    born: Instant,
    authenticated: Arc<AtomicBool>,
    worker: JoinHandle<()>,
}
pub struct Server {
    pub address: SocketAddr,
    run: Arc<AtomicBool>,
    gateway: Arc<Gateway>,
    worker: Option<JoinHandle<()>>,
}
#[cfg(feature = "test-fakes")]
type ReplyHook = Arc<dyn Fn(&[u8], &mut Value) + Send + Sync>;
#[cfg(feature = "test-fakes")]
type RequestHook = Arc<dyn Fn(u64, &[u8]) + Send + Sync>;
#[cfg(feature = "test-fakes")]
#[derive(Clone, Default)]
struct Hooks {
    request: Option<RequestHook>,
    reply: Option<ReplyHook>,
}
impl Server {
    pub fn start(gateway: Arc<Gateway>, identity: Identity) -> Result<Self, ()> {
        Self::start_inner(gateway, identity, #[cfg(feature = "test-fakes")] Hooks::default())
    }
    /// 測試同步點：frame 已讀完、尚未取得派送鎖；參數是連線編號與 frame。
    #[cfg(feature = "test-fakes")]
    pub fn start_with_request_hook(gateway: Arc<Gateway>, identity: Identity, hook: RequestHook) -> Result<Self, ()> {
        Self::start_inner(gateway, identity, Hooks { request: Some(hook), reply: None })
    }
    /// 測試同步點：派送鎖已釋放、逐請求回覆尚未寫出，不改變正式版路徑。
    #[cfg(feature = "test-fakes")]
    pub fn start_with_reply_hook(gateway: Arc<Gateway>, identity: Identity, hook: ReplyHook) -> Result<Self, ()> {
        Self::start_inner(gateway, identity, Hooks { request: None, reply: Some(hook) })
    }
    fn start_inner(gateway: Arc<Gateway>, identity: Identity,
        #[cfg(feature = "test-fakes")] hooks: Hooks,
    ) -> Result<Self, ()> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|_| ())?;
        listener.set_nonblocking(true).map_err(|_| ())?;
        let address = listener.local_addr().map_err(|_| ())?;
        let run = Arc::new(AtomicBool::new(true));
        let r = run.clone();
        let g = gateway.clone();
        let worker = thread::spawn(move || {
            let mut peers: Vec<Peer> = Vec::new();
            let mut next = 0;
            let mut window = Instant::now();
            let mut accepts = 0;
            while r.load(Ordering::SeqCst) {
                if window.elapsed() >= Duration::from_secs(1) {
                    window = Instant::now();
                    accepts = 0;
                }
                let mut i = 0;
                while i < peers.len() {
                    let p = &peers[i];
                    if p.worker.is_finished() {
                        let p = peers.swap_remove(i);
                        let _ = p.worker.join();
                        continue;
                    }
                    if (p.authenticated.load(Ordering::SeqCst) && !g.active(p.id))
                        || (!p.authenticated.load(Ordering::SeqCst)
                            && p.born.elapsed() >= Duration::from_secs(5))
                    {
                        if r.load(Ordering::SeqCst) {
                            let _ = p.socket.shutdown(Shutdown::Both);
                        }
                    }
                    i += 1;
                }
                match listener.accept() {
                    Ok((socket, _)) => {
                        if peers.len() >= 16 || accepts >= 32 {
                            let _ = socket.shutdown(Shutdown::Both);
                            continue;
                        }
                        // Windows 接受的連線會繼承 listener 的非阻塞模式：交握會直接失敗，讀取輪詢會變成忙迴圈。
                        if socket.set_nonblocking(false).is_err() { continue; }
                        accepts += 1;
                        next += 1;
                        let id = next;
                        if socket.set_read_timeout(Some(POLL)).is_err() { continue; }
                        let _ = socket.set_write_timeout(Some(Duration::from_secs(5)));
                        let _ = socket.set_nodelay(true);
                        let Ok(control) = socket.try_clone() else {
                            continue;
                        };
                        let g = g.clone();
                        let config = identity.config.clone();
                        let authenticated = Arc::new(AtomicBool::new(false));
                        let a = authenticated.clone();
                        let running = r.clone();
                        #[cfg(feature = "test-fakes")]
                        let hooks = hooks.clone();
                        let worker = thread::spawn(move || {
                            let _ = serve(socket, g, id, config, a, running, #[cfg(feature = "test-fakes")] hooks);
                        });
                        peers.push(Peer {
                            id,
                            socket: control,
                            born: Instant::now(),
                            authenticated,
                            worker,
                        });
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10))
                    }
                    Err(_) => break,
                }
            }
            // 已撤權；讓已認證 worker 有短暫機會送出 TLS 內的 ended。
            // 慢速／不讀取的 peer 不能拖住關閉或恢復派送。
            let deadline = Instant::now() + Duration::from_millis(300);
            while peers.iter().any(|p| !p.worker.is_finished()) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            for p in peers {
                let _ = p.socket.shutdown(Shutdown::Both);
                let _ = p.worker.join();
            }
        });
        Ok(Self {
            address,
            run,
            gateway,
            worker: Some(worker),
        })
    }
    pub fn stop(&mut self) {
        if self.worker.is_none() { return; }
        // 選定連線與停止輪詢在同一把鎖內生效，worker 不會看到只完成一半的停止。
        self.gateway.revoke_peer(|_| self.run.store(false, Ordering::SeqCst));
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}
/// 逾時只用來檢查停止：保留 header／body 進度，不截斷分批抵達的 frame，閒置也不撤銷認證。
fn read_interruptible_frame(reader: &mut impl Read, run: &AtomicBool) -> io::Result<Option<Vec<u8>>> {
    let mut raw = vec![0; 4];
    let mut used = 0;
    let mut body = false;
    loop {
        if !run.load(Ordering::SeqCst) { return Ok(None); }
        match reader.read(&mut raw[used..]) {
            Ok(0) => return Err(ioerr(())),
            Ok(n) => used += n,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => continue,
            Err(e) => return Err(e),
        }
        if used == raw.len() {
            if body { return Ok(Some(raw)); }
            let n = u32::from_be_bytes(raw.try_into().map_err(ioerr)?) as usize;
            if n == 0 || n > MAX_REQUEST { return Err(ioerr(())); }
            raw = vec![0; n];
            used = 0;
            body = true;
        }
    }
}
fn serve(
    socket: TcpStream,
    gateway: Arc<Gateway>,
    id: u64,
    config: Arc<rustls::ServerConfig>,
    authenticated: Arc<AtomicBool>,
    run: Arc<AtomicBool>,
    #[cfg(feature = "test-fakes")] hooks: Hooks,
) -> Result<(), ()> {
    let ws = tungstenite::accept_hdr_with_config(
        Accepted { socket, run: run.clone(), greeting: true },
        |req: &tungstenite::handshake::server::Request,
         response: tungstenite::handshake::server::Response| {
            if req.uri().path() != "/v1/share" || req.uri().query().is_some() {
                return Err(tungstenite::http::Response::builder()
                    .status(404)
                    .body(None)
                    .unwrap());
            }
            Ok(response)
        },
        Some(ws_config()),
    )
    .map_err(|_| ())?;
    let mut tls = rustls::StreamOwned::new(
        rustls::ServerConnection::new(config).map_err(|_| ())?,
        WsIo::new(ws),
    );
    tls.sock.socket.get_mut().greeting = false;
    loop {
        let Some(body) = read_interruptible_frame(&mut tls, &run).map_err(|_| ())? else {
            // 選定連線由閘道在撤權鎖內記錄，亦涵蓋 claim 回覆與停止交錯。
            if gateway.ended(id) {
                let notice = serde_json::json!({"ok":false,"error_code":ENDED});
                write_frame(&mut tls, &serde_json::to_vec(&notice).map_err(|_| ())?).map_err(|_| ())?;
            }
            return Ok(());
        };
        #[cfg(feature = "test-fakes")]
        if let Some(hook) = &hooks.request { hook(id, &body); }
        #[allow(unused_mut)]
        let mut reply = gateway.handle(id, &body);
        #[cfg(feature = "test-fakes")]
        if let Some(hook) = &hooks.reply { hook(&body, &mut reply); }
        // 停止前已完成的結果照常回覆，下一輪另送 ended；停止先取鎖時 reply 本身就是 ended。
        if gateway.active(id) {
            authenticated.store(true, Ordering::SeqCst);
        }
        write_frame(&mut tls, &serde_json::to_vec(&reply).map_err(|_| ())?).map_err(|_| ())?;
        if reply["error_code"] == "SHARE_INVITE_INVALID" || reply["error_code"] == ENDED {
            return Ok(());
        }
    }
}
/// release 連線碼不接受任意 host、路徑、埠、重複鍵或額外欄位。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionCode {
    pub v: u8,
    pub provider: String,
    pub host: String,
    pub share_id: String,
    pub server_cert_sha256: String,
    pub invite: String,
    pub expires_at: u64,
}
impl ConnectionCode {
    pub fn decode(text: &str) -> Result<Self, ()> {
        if text.len() > 2048 {
            return Err(());
        }
        let raw = URL_SAFE_NO_PAD
            .decode(text.strip_prefix("sw1:").ok_or(())?)
            .map_err(|_| ())?;
        let c: Self = serde_json::from_slice(&raw).map_err(|_| ())?;
        let label = c.host.strip_suffix(".trycloudflare.com").ok_or(())?;
        if c.v != 1
            || c.provider != "quick"
            || label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return Err(());
        }
        for (text, len) in [
            (&c.share_id, 32),
            (&c.invite, 64),
            (&c.server_cert_sha256, 64),
        ] {
            if text.len() != len
                || !text
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            {
                return Err(());
            }
        }
        Ok(c)
    }
}

impl Drop for ConnectionCode {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.invite.zeroize();
    }
}

#[cfg(test)]
mod stop_tests {
    use super::*;

    #[test]
    fn stop_revokes_live_and_resuming_peers_partial_frame_survives_poll_timeout() {
        struct Fragmented {
            data: std::io::Cursor<Vec<u8>>,
            timeout: bool,
        }
        impl Read for Fragmented {
            fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
                self.timeout = !self.timeout;
                if self.timeout { return Err(io::ErrorKind::TimedOut.into()); }
                self.data.read(&mut out[..1])
            }
        }
        let payload = b"authenticated request";
        let mut wire = (payload.len() as u32).to_be_bytes().to_vec();
        wire.extend_from_slice(payload);
        let mut reader = Fragmented { data: std::io::Cursor::new(wire), timeout: false };
        let run = AtomicBool::new(true);
        assert_eq!(read_interruptible_frame(&mut reader, &run).unwrap().unwrap(), payload);
        run.store(false, Ordering::SeqCst);
        assert!(read_interruptible_frame(&mut reader, &run).unwrap().is_none());
    }
}
