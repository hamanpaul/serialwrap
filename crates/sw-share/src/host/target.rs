//! 選定實體 COM 與私有 daemon 設定（骨架）。
use super::{Failure, EXCLUDED};
use std::path::Path;
use sw_pal::{device_source::windows_usb::{UsbExclusion, UsbIdentity}, RegistryView};
use std::sync::Arc;

pub const NO_TARGET: &str = "DEVICE_NOT_FOUND";
/// 使用者既有設定中，只取排除規則與虛擬 console 埠。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Exclusions {
    pub coms: Vec<String>,
    pub usb: Vec<UsbExclusion>,
}
fn todo() -> Failure {
    Failure::new(EXCLUDED, "尚未實作")
}
pub fn exclusions(_config: Option<&str>) -> Result<Exclusions, Failure> {
    Err(todo())
}
pub fn candidates(_registry: &Arc<dyn RegistryView + Sync>, _rules: &Exclusions) -> Result<Vec<String>, Failure> {
    Err(todo())
}
pub fn check(_com: &str, _registry: &Arc<dyn RegistryView + Sync>, _rules: &Exclusions) -> Result<String, Failure> {
    Err(todo())
}
/// 由候選清單挑選；空白、EOF 與不在清單內的輸入都是取消。
pub fn pick(_input: &str, _candidates: &[String]) -> Option<String> {
    None
}
/// 兩次觀察是否可證明為同一個裝置；沒有序號或序號沒有辨識力時為否。
pub fn same_board(_first: Option<&UsbIdentity>, _now: Option<&UsbIdentity>) -> bool {
    false
}
pub fn profile_names() -> Vec<String> {
    Vec::new()
}
/// 在既有的空私有根建立 daemon 需要的設定；不複製使用者的 targets、bindings、hooks。
pub fn write_root(_root: &Path, _com: &str, _profile: Option<&str>, _baud: Option<u32>, _rules: &Exclusions) -> Result<(), Failure> {
    Err(todo())
}
