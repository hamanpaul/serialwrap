//! 固定 WebSocket 路徑內承載 TLS 1.3；provider 只看見加密的 binary frames。
use crate::{
    gateway::{MAX_REPLY, MAX_REQUEST},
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
            match self.socket.read().map_err(ioerr)? {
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
        write_frame(&mut self.tls, request).map_err(|_| ())?;
        serde_json::from_slice(&read_frame(&mut self.tls, MAX_REPLY).map_err(|_| ())?)
            .map_err(|_| ())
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
impl Server {
    pub fn start(gateway: Arc<Gateway>, identity: Identity) -> Result<Self, ()> {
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
                        let _ = p.socket.shutdown(Shutdown::Both);
                    }
                    i += 1;
                }
                match listener.accept() {
                    Ok((socket, _)) => {
                        if peers.len() >= 16 || accepts >= 32 {
                            let _ = socket.shutdown(Shutdown::Both);
                            continue;
                        }
                        accepts += 1;
                        next += 1;
                        let id = next;
                        let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
                        let _ = socket.set_write_timeout(Some(Duration::from_secs(5)));
                        let _ = socket.set_nodelay(true);
                        let Ok(control) = socket.try_clone() else {
                            continue;
                        };
                        let g = g.clone();
                        let config = identity.config.clone();
                        let authenticated = Arc::new(AtomicBool::new(false));
                        let a = authenticated.clone();
                        let worker = thread::spawn(move || {
                            let _ = serve(socket, g, id, config, a);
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
        self.gateway.revoke();
        self.run.store(false, Ordering::SeqCst);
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
fn serve(
    socket: TcpStream,
    gateway: Arc<Gateway>,
    id: u64,
    config: Arc<rustls::ServerConfig>,
    authenticated: Arc<AtomicBool>,
) -> Result<(), ()> {
    let ws = tungstenite::accept_hdr_with_config(
        socket,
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
    loop {
        let body = read_frame(&mut tls, MAX_REQUEST).map_err(|_| ())?;
        let reply = gateway.handle(id, &body);
        if gateway.active(id) {
            // 五秒僅限制握手／認證；已認證閒置讀取由監管迴圈的撤權 shutdown 中止。
            tls.sock.socket.get_ref().set_read_timeout(None).map_err(|_| ())?;
            authenticated.store(true, Ordering::SeqCst);
        }
        write_frame(&mut tls, &serde_json::to_vec(&reply).map_err(|_| ())?).map_err(|_| ())?;
        if reply["error_code"] == "SHARE_INVITE_INVALID" {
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
