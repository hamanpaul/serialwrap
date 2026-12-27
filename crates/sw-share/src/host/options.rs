//! `share` 的參數（骨架）。
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogChoice {
    Keep(PathBuf),
    Discard,
    /// 使用者沒有指定；有終端就詢問，否則保留待選。
    Ask,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Start {
    pub com: Option<String>,
    pub profile: Option<String>,
    pub baud: Option<u32>,
    pub json: bool,
    pub log: LogChoice,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Start(Start),
    Stop(LogChoice),
    Status,
    Help,
}
pub fn parse(_args: &[String]) -> Result<Command, String> {
    Err("尚未實作".into())
}
