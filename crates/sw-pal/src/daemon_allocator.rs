//! daemon 的 glibc arena 與空頁策略；不替換配置器，也不改動任何佇列容量。

/// 在 daemon 建立平台能力包、啟動工作執行緒之前設定。
///
/// 預設 arena 數隨 CPU 數量增加；本版的常駐執行緒會把登入時用過的頁留在不同 arena。
/// 保留主 arena 與一個共享 arena，讓後續配置重用已觸及的頁。配置失敗的處理仍由原本的
/// glibc／Rust 路徑負責。釋放 arena 頂端時由 glibc 歸還完整空頁，不保留預留頁；
/// 不另加執行緒、週期性 trim 或配置容量限制。
pub(crate) fn configure() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        // glibc 的程序全域設定；必須只在 daemon 組裝點呼叫，CLI 不套用。
        let _ = libc::mallopt(libc::M_ARENA_MAX, 2);
        let _ = libc::mallopt(libc::M_TRIM_THRESHOLD, 0);
        let _ = libc::mallopt(libc::M_TOP_PAD, 0);
    }
}
