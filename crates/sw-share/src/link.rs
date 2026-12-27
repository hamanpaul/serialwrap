//! 分享閘道兩端的連線：對內是指定的本機 daemon，對外是公開 hostname 的 WSS。
use crate::{Daemon, DaemonError};
use serde_json::{json, Value};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    sync::Arc,
    time::Duration,
};

/// 只保留 supervisor 指定的既有連線；失敗不重連，防止埠重用串到其他 daemon。
pub struct TcpDaemon {
    pub stream: Option<BufReader<TcpStream>>,
}
impl TcpDaemon {
    pub fn connect(address: SocketAddr) -> Result<Self, DaemonError> {
        let stream = TcpStream::connect_timeout(&address, Duration::from_secs(3)).map_err(|_| ())?;
        stream.set_read_timeout(Some(Duration::from_secs(5))).map_err(|_| ())?;
        stream.set_write_timeout(Some(Duration::from_secs(5))).map_err(|_| ())?;
        Ok(Self { stream: Some(BufReader::new(stream)) })
    }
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
pub const MAX_DAEMON_REPLY: usize = 1024 * 1024;
pub fn read_daemon_reply(stream: &mut impl BufRead) -> Result<Value, DaemonError> {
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
pub fn read_line(input: &mut impl BufRead, limit: usize) -> Result<Option<Vec<u8>>, ()> {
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
/// 外層 WSS 採公開信任根；內層仍精確 pin 本次證書。只有 test-fakes 可改成 loopback。
pub enum Outer {
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
    #[cfg(feature = "test-fakes")]
    Fake(TcpStream),
}
impl Read for Outer {
    fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Tls(s) => s.read(b),
            #[cfg(feature = "test-fakes")]
            Self::Fake(s) => s.read(b),
        }
    }
}
impl Write for Outer {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self {
            Self::Tls(s) => s.write(b),
            #[cfg(feature = "test-fakes")]
            Self::Fake(s) => s.write(b),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Tls(s) => s.flush(),
            #[cfg(feature = "test-fakes")]
            Self::Fake(s) => s.flush(),
        }
    }
}
/// `fake` 只在 test-fakes 建置有作用，且必須是 loopback；正式版一律走公開信任根的 443。
pub fn outer(host: &str, fake: Option<&str>) -> Result<Outer, ()> {
    #[cfg(feature = "test-fakes")]
    if let Some(fake) = fake {
        let addr: SocketAddr = fake.parse().map_err(|_| ())?;
        if !addr.ip().is_loopback() {
            return Err(());
        }
        let s = TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|_| ())?;
        s.set_read_timeout(Some(Duration::from_secs(2))).map_err(|_| ())?;
        s.set_write_timeout(Some(Duration::from_secs(2))).map_err(|_| ())?;
        return Ok(Outer::Fake(s));
    }
    let _ = fake;
    let addresses = (host, 443).to_socket_addrs().map_err(|_| ())?;
    let socket = addresses.take(8)
        .find_map(|addr| TcpStream::connect_timeout(&addr, Duration::from_secs(3)).ok()).ok_or(())?;
    socket.set_read_timeout(Some(Duration::from_secs(5))).map_err(|_| ())?;
    socket.set_write_timeout(Some(Duration::from_secs(5))).map_err(|_| ())?;
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| ())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|_| ())?;
    let conn = rustls::ClientConnection::new(Arc::new(config), name).map_err(|_| ())?;
    Ok(Outer::Tls(Box::new(rustls::StreamOwned::new(conn, socket))))
}
