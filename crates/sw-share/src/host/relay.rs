//! 固定本機 Telnet 入口（骨架）。
use std::{io, net::SocketAddr, sync::Arc};

/// 每次有人連入時才解析目前的 daemon console；沒有可用端點回 `None`。
pub type Upstream = Arc<dyn Fn() -> Option<SocketAddr> + Send + Sync>;
pub struct Relay(SocketAddr);
impl Relay {
    pub fn start(_preferred: Option<u16>, _upstream: Upstream) -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }
    pub fn address(&self) -> SocketAddr {
        self.0
    }
    pub fn stop(&mut self) {}
}
