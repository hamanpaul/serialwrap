//! 控制通道放得下的測試暫存目錄；整合測試與 `src/host/native.rs` 的單元測試共用。
/// 測試用的暫存目錄。Linux 的控制通道是 `<此目錄>/work/<32 位世代>/control.sock`，Unix socket 路徑最長 107 bytes；
/// `TMPDIR` 太長而放不下時（例如 Thala gate 的 46 bytes）改建在 `/tmp`。
pub fn scratch() -> tempfile::TempDir {
    let temp = tempfile::tempdir().unwrap();
    let socket = temp.path().join("work").join("a".repeat(32)).join("control.sock");
    if sw_pal::native().caps.native_backend == sw_pal::BackendKind::Win || socket.as_os_str().len() < 108 {
        return temp;
    }
    tempfile::tempdir_in("/tmp").unwrap()
}
