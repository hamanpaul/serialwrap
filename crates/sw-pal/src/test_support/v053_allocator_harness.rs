//! 在主執行緒量小配置的頂端頁重用；只供 test-fakes，不啟動 daemon。

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn main() {
    let _platform = sw_pal::native_daemon();
    unsafe {
        // 填掉啟動空洞，保留最後一份確實伸長主 heap 的配置，避免量到中段重用。
        let mut anchors = [std::ptr::null_mut::<u8>(); 128];
        let mut anchor_count = 0;
        let mut reached_top = false;
        for anchor in &mut anchors {
            let before = libc::sbrk(0) as usize;
            *anchor = libc::malloc(8 * 1024).cast();
            assert!(!anchor.is_null());
            std::ptr::write_bytes(*anchor, 0x5a, 8 * 1024);
            anchor_count += 1;
            if libc::sbrk(0) as usize > before { reached_top = true; break; }
        }
        assert!(reached_top, "錨點須實際碰到主 heap 頂端");
        libc::malloc_trim(0);
        let before = libc::sbrk(0) as usize;
        for _ in 0..32 {
            // 每份小於 mmap 分界，合併 free 後超過 glibc 的 64 KiB 整理觸發量。
            let mut blocks = [std::ptr::null_mut::<u8>(); 16];
            for block in &mut blocks {
                *block = libc::malloc(8 * 1024).cast();
                assert!(!block.is_null());
                std::ptr::write_bytes(*block, 0xa5, 8 * 1024);
            }
            for block in blocks.iter().rev() {
                assert!(std::slice::from_raw_parts(*block, 8 * 1024).iter().all(|b| *b == 0xa5));
                libc::free((*block).cast());
            }
        }
        let retained = (libc::sbrk(0) as usize).saturating_sub(before);
        for anchor in &anchors[..anchor_count] {
            assert!(std::slice::from_raw_parts(*anchor, 8 * 1024).iter().all(|b| *b == 0x5a));
            libc::free((*anchor).cast());
        }
        eprintln!("32 輪小配置釋放後保留 {retained} bytes");
        let page = libc::sysconf(libc::_SC_PAGESIZE);
        assert!(page > 0);
        assert!(retained >= page as usize, "執行中未保留至少一頁供下一輪重用：{retained} bytes");
        assert!(retained <= 64 * 1024, "不得無界保留頂端頁：{retained} bytes");
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn main() {}
