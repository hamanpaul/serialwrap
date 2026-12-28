//! issue 414 分享閘道；TLS／WebSocket 僅由獨立 helper 連結。
mod gateway;
pub mod host;
pub mod link;
pub mod wire;
pub use gateway::{Clock, Credentials, Daemon, DaemonError, Gateway, MonotonicClock};
