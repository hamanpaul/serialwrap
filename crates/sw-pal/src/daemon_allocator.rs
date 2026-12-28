//! daemon 啟動時的行程設定：glibc arena 與空頁策略、核心 fd 表預留。不替換配置器，也不改動任何佇列容量。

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

/// 趁行程還是單執行緒，先讓核心把 fd 表撐到 256 格。
///
/// 64 位元 Linux 的 fd 表初始為 64 格。多執行緒行程要更多格時，核心須等一段 RCU 寬限期才換表，這段期間
/// 需要新格的執行緒都得等；實測 8 個 session 開機時會撞上，約 30 ms。表只會變大，所以取得高編號 fd 後
/// 立即關閉即可。fd 上限低於 256 等情況會失敗，行為與未預留相同，因此不回報。
/// 交給 Python daemon 的 launcher 路徑也會經過這裡；較大的表隨 `execve` 保留，只多用約 2 KiB 核心記憶體。
pub(crate) fn reserve_fd_table() {
    #[cfg(target_os = "linux")]
    unsafe {
        let fd = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
        if fd < 0 {
            return;
        }
        let high = libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 255);
        if high >= 0 {
            libc::close(high);
        }
        libc::close(fd);
    }
}
