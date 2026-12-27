//! daemon 的 glibc arena 與空頁策略；不替換配置器，也不改動任何佇列容量。

/// 在 daemon 建立平台能力包、啟動工作執行緒之前設定。
///
/// 預設 arena 數隨 CPU 數量增加；本版的常駐執行緒會把登入時用過的頁留在不同 arena。
/// 保留主 arena 與一個共享 arena，讓後續配置重用已觸及的頁。配置失敗的處理仍由原本的
/// glibc／Rust 路徑負責。mmap 分界設為 16 KiB，減少中型暫存留下的 arena 中段空洞；
/// heap 的頂端歸還門檻為 32 KiB，保留 4 KiB pad 供短命令重用。
/// 顯式歸還沿用 spool writer 整理點與 capture 結案，不新增執行緒或週期性喚醒。
pub(crate) fn configure() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        // glibc 的程序全域設定；必須只在 daemon 組裝點呼叫，CLI 不套用。
        let _ = libc::mallopt(libc::M_ARENA_MAX, 2);
        let _ = libc::mallopt(libc::M_MMAP_THRESHOLD, 16 * 1024);
        let _ = libc::mallopt(libc::M_TRIM_THRESHOLD, 32 * 1024);
        let _ = libc::mallopt(libc::M_TOP_PAD, 4 * 1024);
    }
}
