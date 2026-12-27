//! 0.5.3：daemon 的 glibc arena 不隨常駐執行緒數量成長。
//! 每次在全新的子行程量配置器，避免其他測試已建立的 arena 干擾上限。

#![cfg(all(target_os = "linux", target_env = "gnu"))]

use std::process::Command;
use std::sync::{Arc, Barrier};

fn arena_count() -> usize {
    unsafe {
        let mut data = std::ptr::null_mut();
        let mut len = 0;
        let stream = libc::open_memstream(&mut data, &mut len);
        assert!(!stream.is_null(), "建立配置器統計 stream");
        let rc = libc::malloc_info(0, stream);
        assert_eq!(libc::fclose(stream), 0, "關閉配置器統計 stream");
        assert_eq!(rc, 0, "讀取 glibc arena 統計");
        let text = String::from_utf8_lossy(std::slice::from_raw_parts(data.cast::<u8>(), len));
        let count = text.matches("<heap nr=").count();
        libc::free(data.cast());
        count
    }
}

#[test]
fn daemon_parallel_allocations_keep_at_most_two_arenas() {
    const CHILD: &str = "SW_V053_ARENA_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "daemon_parallel_allocations_keep_at_most_two_arenas", "--nocapture"])
            .env(CHILD, "1")
            .env_remove("MALLOC_ARENA_MAX")
            .env_remove("MALLOC_ARENA_TEST")
            .env_remove("GLIBC_TUNABLES")
            .output()
            .unwrap();
        assert!(output.status.success(), "隔離 arena 測試失敗：\n{}\n{}",
            String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        return;
    }

    // 只建立平台能力包，不啟動 daemon、不開啟任何序列埠或設定／狀態檔。
    let _platform = sw_pal::native_daemon();
    let gate = Arc::new(Barrier::new(17));
    let mut threads = Vec::new();
    for thread in 0..16 {
        let gate = gate.clone();
        threads.push(std::thread::spawn(move || {
            gate.wait();
            let mut blocks = Vec::new();
            for i in 0..1024 {
                blocks.push(vec![thread as u8; 1024 + i % 1024]);
            }
            gate.wait();
            gate.wait();
            // 所有配置在統計完成前仍存活，不能靠提前釋放或少做工作通過。
            for block in blocks {
                assert!(block.iter().all(|b| *b == thread as u8));
            }
        }));
    }
    gate.wait();
    gate.wait();
    let arenas = arena_count();
    gate.wait();
    for thread in threads { thread.join().unwrap(); }
    assert!((1..=2).contains(&arenas), "16 條 daemon 執行緒配置後有 {arenas} 個 arena，應不超過 2");
}
