//! issue 393，O1、O2、O4：只由編排者在原生 Windows 開啟核准的 console pair。
#![cfg(feature = "test-fakes")]

use std::time::{Duration, Instant};
use sw_pal::{DevicePath, ReadOutcome, SerialConfig};

#[test]
#[ignore = "cap:windows_com"]
#[allow(non_snake_case)]
fn cap_windows_com__peer_absent_ten_seconds_then_output_recovers() {
    assert_eq!(std::env::var("SW_TEST_CONSOLE_PAIR").unwrap(), "COM22:COM23");
    let mut console = sw_pal::console_com0com::open_console_port("COM22").unwrap();
    let start = Instant::now();
    let deadline = start + Duration::from_secs(30);
    // 兩次 driver 的五秒寫入完成事件證明對端持續未開；逾時只保護測試失敗。
    while sw_pal::testutil::com0com_absent_completions(&*console) < 2 {
        console.try_write(b"discard-with-no-peer").unwrap();
        assert!(Instant::now() < deadline, "等不到兩次無 peer 完成事件");
        std::thread::yield_now();
    }
    assert!(start.elapsed() >= Duration::from_secs(10));
    let config = SerialConfig::from_uart_profile(115200, 8, "N", 1, "none", false);
    let peer = sw_pal::native().serial.open_exclusive(&DevicePath("COM23".into()), &config).unwrap();
    let (mut reader, writer, waker, close) = peer.split();
    let marker = b"peer-connected-after-ten-seconds";
    let mut received = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        console.try_write(marker).unwrap();
        let mut bytes = [0u8; 4096];
        if let ReadOutcome::Data(n) = reader.read(&mut bytes, Some(Duration::from_millis(200))).unwrap() {
            received.extend_from_slice(&bytes[..n]);
        }
        if received.windows(marker.len()).any(|bytes| bytes == marker) { break; }
        assert!(Instant::now() < deadline, "peer 開啟後未恢復顯示");
    }
    console.close();
    drop((reader, writer, waker, close));
    // O4：獨占 handle 必須真正釋放，才能再開同一個 console 埠。
    sw_pal::console_com0com::open_console_port("COM22").unwrap().close();
}
