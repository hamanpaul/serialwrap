//! TCP＋Telnet console listener（P6 Task 8；arch §4.7）：只綁 loopback（SC-40）、獨占固定埠或隨機埠、backlog 8、nonblocking；
//! accept 後設 TCP_NODELAY。POSIX 本體在 `posix.rs`；Windows（Winsock）在 `windows.rs`。

use crate::console_pty::ConsoleListener;
use crate::traits::PalResult;

#[cfg(unix)]
pub mod posix;
#[cfg(windows)]
pub mod windows;

/// listen backlog（Python `CONSOLE_TCP_BACKLOG`；sw-pal 不依賴 sw-proto，故在此重述，arch §1.3）。
#[cfg(unix)]
pub(crate) const CONSOLE_TCP_BACKLOG: libc::c_int = 8;

/// 建立 loopback Telnet console listener（`ConsoleTransportFactory::bind_tcp_console` 的原生實作）。
pub fn bind_loopback_console() -> PalResult<Box<dyn ConsoleListener>> {
    bind_loopback_console_at(0)
}

/// SC-40：port=0 交由系統選擇，其餘只綁 127.0.0.1 的指定埠。
pub fn bind_loopback_console_at(port: u16) -> PalResult<Box<dyn ConsoleListener>> {
    #[cfg(unix)]
    {
        posix::bind_at(port)
    }
    #[cfg(windows)]
    {
        windows::bind_at(port)
    }
}

/// issue 414：分享端固定 console 入口用；與 daemon console 相同的獨占旗標與 loopback 限制，nonblocking。
pub(crate) fn bind_loopback_listener(port: u16) -> std::io::Result<std::net::TcpListener> {
    #[cfg(unix)]
    {
        posix::bind_raw(port).map_err(std::io::Error::from_raw_os_error)
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
        let listener = windows::bind_raw(port).map_err(|e| std::io::Error::other(e.py_message))?;
        // Winsock 建立的 socket 預設可繼承；supervisor 之後啟動的子程序不得留住這個埠。
        // SAFETY: listener 持有有效 socket，只取消繼承旗標。
        if unsafe { SetHandleInformation(listener.as_raw_socket() as _, HANDLE_FLAG_INHERIT, 0) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(listener)
    }
}
