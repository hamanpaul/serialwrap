//! 分享端狀態機（骨架）。
use super::{Failure, End, Parts, Plan, DAEMON_DOWN};

pub fn run(_plan: &Plan, _parts: Parts) -> Result<End, Failure> {
    Err(Failure::new(DAEMON_DOWN, "尚未實作"))
}
