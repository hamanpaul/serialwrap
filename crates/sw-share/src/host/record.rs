//! 工作目錄、分享記錄與 RX 紀錄處置（骨架）。
use super::{options::LogChoice, Failure, CLEANUP_PENDING};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// 沒有秘密的本次分享記錄；supervisor 結束後仍能續做紀錄處置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    pub generation: String,
    pub com: String,
    pub control: String,
    /// 已成功匯出的位置；再次 stop 不重複匯出。
    pub exported: Option<PathBuf>,
}
pub struct Home(PathBuf);
impl Home {
    pub fn open(base: &Path) -> Result<Self, Failure> {
        Ok(Self(base.into()))
    }
    pub fn path(&self) -> &Path {
        &self.0
    }
    pub fn journal(&self) -> Result<Option<Journal>, Failure> {
        Err(Failure::new(CLEANUP_PENDING, "尚未實作"))
    }
    pub fn save(&self, _journal: &Journal) -> Result<(), Failure> {
        Err(Failure::new(CLEANUP_PENDING, "尚未實作"))
    }
    /// 建立本次專用目錄；回傳 daemon 私有根。
    pub fn create(&self, _journal: &Journal) -> Result<PathBuf, Failure> {
        Err(Failure::new(CLEANUP_PENDING, "尚未實作"))
    }
    /// 依選擇處置本次 RX 紀錄並移除工作目錄；失敗時保留來源與記錄，可再執行一次。
    pub fn finish(&self, _choice: &LogChoice) -> Result<Value, Failure> {
        Err(Failure::new(CLEANUP_PENDING, "尚未實作"))
    }
}
