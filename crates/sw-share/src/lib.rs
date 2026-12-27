//! issue 414 分享閘道；僅供獨立 helper 使用。
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
pub trait Clock: Send + Sync { fn now(&self) -> Duration; }
pub trait Daemon: Send { fn call(&mut self, method: &str, params: Value) -> Result<Value, ()>; }
pub struct Credentials { pub share_id: String, pub invite: String, pub probe: String }
pub struct Gateway;
impl Gateway {
    pub fn new(_daemon: Box<dyn Daemon>, _clock: Arc<dyn Clock>, _com: &str, _session: &str, _profile: bool) -> (Arc<Self>, Credentials) { todo!("W3 尚未實作") }
    pub fn handle(&self, _peer: u64, _raw: &[u8]) -> Value { todo!() }
    pub fn publish(&self, _host: &str, _fingerprint: &str, _expires_at: u64) -> Result<String, ()> { todo!() }
    pub fn revoke(&self) { todo!() }
}
