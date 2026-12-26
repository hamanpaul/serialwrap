//! `Clock` 的平台實作放在 `posix`／`windows` 子模組，依目標平台擇一編譯。
#[cfg(unix)]
pub mod posix;
#[cfg(windows)]
pub mod windows;

/// C5：正式版保留 30 秒保底重查；測試版完全停用，漏通知不能被保底救回。
pub const IDLE_SAFETY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

pub fn idle_safety_interval() -> Option<std::time::Duration> {
    if cfg!(feature = "test-fakes") { None } else { Some(IDLE_SAFETY_INTERVAL) }
}

/// 時鐘變動訂閱的接收端，讓介面實作者不必另外引用通道 crate。
pub type ClockChanges = crossbeam_channel::Receiver<()>;

/// 正式或固定時鐘沒有離散前進事件，回永不就緒、也不會斷線的通知來源。
pub fn never_changes() -> ClockChanges {
    crossbeam_channel::never()
}
