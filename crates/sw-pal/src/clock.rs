//! `Clock` 的平台實作放在 `posix`／`windows` 子模組，依目標平台擇一編譯。
#[cfg(unix)]
pub mod posix;
#[cfg(windows)]
pub mod windows;

/// C5：正式版用 30 秒保底診斷漏喚醒；測試版完全停用，漏通知不能被保底救回。
pub const IDLE_SAFETY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);

pub fn idle_safety_interval() -> Option<std::time::Duration> {
    if cfg!(feature = "test-fakes") { None } else { Some(IDLE_SAFETY_INTERVAL) }
}

/// 每個等待點自己的漏喚醒計數；只供 WARNING 使用，不變更 health.status。
#[derive(Default)]
pub struct MissedWakeCounter(std::sync::atomic::AtomicU64);

impl MissedWakeCounter {
    /// 保底醒來且發現已待處理的工作時記一筆；呼叫端依回傳值記一次 WARNING。
    pub fn record(&self, overdue: bool) -> Option<u64> {
        overdue.then(|| self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1)
    }
}
