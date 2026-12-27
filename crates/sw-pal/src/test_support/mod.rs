//! 僅供平台整合測試使用的原生 console control 輔助。

use std::io;
use std::process::{Child, Command};

#[cfg(unix)]
pub mod idle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleControlEvent {
    /// Windows CTRL_C_EVENT。
    CtrlC,
    /// Windows CTRL_BREAK_EVENT。
    CtrlBreak,
}

/// 回報目前行程是否連接互動 console。
pub fn has_interactive_console() -> bool {
    platform::has_interactive_console()
}

/// 為新 process group 重新啟用 Ctrl+C 接收。
pub fn enable_ctrl_c() -> io::Result<()> {
    platform::enable_ctrl_c()
}

/// 以獨立 console process group 啟動子行程。
pub fn spawn_console_process_group(command: Command) -> io::Result<Child> {
    platform::spawn_console_process_group(command)
}

/// 將 console control event 定向送至指定 process group。
pub fn send_console_control_event(group_id: u32, event: ConsoleControlEvent) -> io::Result<()> {
    platform::send_console_control_event(group_id, event)
}

/// CI 不需互動桌面：給測試子行程自己的 console，避免事件送到 runner。
pub fn spawn_private_console(command: Command) -> io::Result<Child> {
    platform::spawn_private_console(command)
}

/// 僅供一次性的 sender 子行程：離開自己的 console，再附加至測試建立的行程。
/// 呼叫端必須持有該子行程，且不可傳入其他行程的 PID。
pub fn attach_test_console(pid: u32) -> io::Result<()> {
    platform::attach_test_console(pid)
}

/// 僅供已由 spawn_private_console 建立的 host：要求關閉自己的私有 console 視窗。
pub fn close_test_console() -> io::Result<()> {
    platform::close_test_console()
}

/// 私有 host 僅在實際收到 CTRL_CLOSE_EVENT 時，以此專用狀態退出。
pub const CONSOLE_CLOSE_EXIT_CODE: i32 = 73;

/// 僅安裝於拋棄式 console host；讓父行程區分關窗事件、panic 與關窗 API 失敗。
pub fn install_console_close_exit_handler() -> io::Result<()> {
    platform::install_console_close_exit_handler()
}

/// 以 RST 關閉測試持有的 TCP stream，確保 server 的回應寫入失敗。
pub fn reset_tcp_stream(stream: std::net::TcpStream) -> io::Result<()> {
    platform::reset_tcp_stream(stream)
}

/// 測試安裝目錄內的繼任者：持有原生 handle，避免清理時 PID 被重用。
pub struct InstalledTestProcess(platform::InstalledTestProcess);
impl InstalledTestProcess {
    pub fn open(pid: u32, expected_image: &std::path::Path) -> io::Result<Self> {
        platform::InstalledTestProcess::open(pid, expected_image).map(Self)
    }
    pub fn exited(&self) -> bool { self.0.exited() }
}

/// 精確認領穩定入口，不接受相鄰安裝、versions 內的其他映像或不存在的路徑。
#[cfg(any(test, windows))]
fn installed_image_matches(image: &std::path::Path, expected: &std::path::Path) -> bool {
    std::fs::canonicalize(image).ok().zip(std::fs::canonicalize(expected).ok())
        .is_some_and(|(image, expected)| image == expected)
}

#[cfg(test)]
mod image_tests {
    #[test]
    fn installed_image_requires_exact_existing_stable_entry() {
        let root = tempfile::tempdir().unwrap();
        let expected = root.path().join("bin").join("serialwrapd.exe");
        std::fs::create_dir_all(expected.parent().unwrap()).unwrap();
        std::fs::write(&expected, b"test").unwrap();
        assert!(super::installed_image_matches(&expected, &expected));
        assert!(!super::installed_image_matches(root.path(), &expected));
        let other = root.path().join("serialwrapd.exe");
        std::fs::write(&other, b"test").unwrap();
        assert!(!super::installed_image_matches(&other, &expected));
        assert!(!super::installed_image_matches(&expected, &root.path().join("absent.exe")));
    }
}

#[cfg(windows)]
mod platform {
    use std::io;
    use std::os::windows::process::CommandExt;
    use std::process::{Child, Command};

    use windows_sys::Win32::System::Console::{
        AttachConsole, FreeConsole, GenerateConsoleCtrlEvent, GetConsoleProcessList, SetConsoleCtrlHandler, CTRL_BREAK_EVENT,
        CTRL_C_EVENT,
    };

    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    pub struct InstalledTestProcess(windows_sys::Win32::Foundation::HANDLE);
    impl InstalledTestProcess {
        pub fn open(pid: u32, expected_image: &std::path::Path) -> io::Result<Self> {
            use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW,
                PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, PROCESS_SYNCHRONIZE};
            let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid) };
            if handle.is_null() { return Err(io::Error::last_os_error()); }
            let mut path = [0u16; 32768];
            let mut len = path.len() as u32;
            let queried = unsafe { QueryFullProcessImageNameW(handle, 0, path.as_mut_ptr(), &mut len) };
            let image = std::path::PathBuf::from(String::from_utf16_lossy(&path[..len as usize]));
            let owned = queried != 0 && super::installed_image_matches(&image, expected_image);
            if !owned {
                unsafe { windows_sys::Win32::Foundation::CloseHandle(handle); }
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "繼任者不是本測試的穩定入口映像"));
            }
            Ok(Self(handle))
        }
        pub fn exited(&self) -> bool {
            unsafe { windows_sys::Win32::System::Threading::WaitForSingleObject(self.0, 0)
                == windows_sys::Win32::Foundation::WAIT_OBJECT_0 }
        }
    }
    impl Drop for InstalledTestProcess {
        fn drop(&mut self) {
            use windows_sys::Win32::System::Threading::{TerminateProcess, WaitForSingleObject};
            if !self.exited() {
                // handle 已核對本測試的安裝路徑；只終止這個物件，不以 PID 重新選取行程。
                unsafe { TerminateProcess(self.0, 1); WaitForSingleObject(self.0, 60_000); }
            }
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0); }
        }
    }

    pub fn has_interactive_console() -> bool {
        let mut process_ids = [0u32; 64];
        unsafe { GetConsoleProcessList(process_ids.as_mut_ptr(), process_ids.len() as u32) > 0 }
    }

    pub fn enable_ctrl_c() -> io::Result<()> {
        if unsafe { SetConsoleCtrlHandler(None, 0) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn spawn_console_process_group(mut command: Command) -> io::Result<Child> {
        command.creation_flags(CREATE_NEW_PROCESS_GROUP);
        command.spawn()
    }

    pub fn spawn_private_console(mut command: Command) -> io::Result<Child> {
        // host 先取得私有 console，再由呼叫端以 NEW_PROCESS_GROUP 啟動真正受測的子行程。
        command.creation_flags(0x0000_0010);
        command.spawn()
    }

    pub fn attach_test_console(pid: u32) -> io::Result<()> {
        if pid == 0 || pid == u32::MAX {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "測試 console PID 不可為廣播值"));
        }
        // 安全性：只改一次性 sender 自己的 console 關聯，目標由測試持有的 Child 提供。
        unsafe { FreeConsole(); }
        if unsafe { AttachConsole(pid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn install_console_close_exit_handler() -> io::Result<()> {
        use windows_sys::Win32::System::Console::CTRL_CLOSE_EVENT;
        use windows_sys::Win32::System::Threading::ExitProcess;
        unsafe extern "system" fn close_handler(event: u32) -> i32 {
            if event == CTRL_CLOSE_EVENT {
                // 不使用檔案或鎖；專用退出碼就是事件已送達的確認。
                unsafe { ExitProcess(super::CONSOLE_CLOSE_EXIT_CODE as u32); }
            }
            0
        }
        if unsafe { SetConsoleCtrlHandler(Some(close_handler), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn close_test_console() -> io::Result<()> {
        use windows_sys::Win32::System::Console::GetConsoleWindow;
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
        // 安全性：此函式只由測試的私有 host 呼叫，不尋找或關閉其他視窗。
        let window = unsafe { GetConsoleWindow() };
        if window.is_null() || unsafe { PostMessageW(window, WM_CLOSE, 0, 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn reset_tcp_stream(stream: std::net::TcpStream) -> io::Result<()> {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{setsockopt, WSAGetLastError, LINGER, SOL_SOCKET, SO_LINGER};
        let linger = LINGER { l_onoff: 1, l_linger: 0 };
        let rc = unsafe { setsockopt(stream.as_raw_socket() as _, SOL_SOCKET, SO_LINGER,
            &linger as *const _ as *const u8, std::mem::size_of::<LINGER>() as i32) };
        if rc != 0 { return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() })); }
        drop(stream);
        Ok(())
    }

    pub fn send_console_control_event(
        group_id: u32,
        event: super::ConsoleControlEvent,
    ) -> io::Result<()> {
        let control_type = match event {
            super::ConsoleControlEvent::CtrlC => CTRL_C_EVENT,
            super::ConsoleControlEvent::CtrlBreak => CTRL_BREAK_EVENT,
        };
        if unsafe { GenerateConsoleCtrlEvent(control_type, group_id) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn installed_process_rejects_unowned_image_and_broadcast_pid() {
        let root = tempfile::tempdir().unwrap();
        assert!(super::InstalledTestProcess::open(std::process::id(), root.path()).is_err());
        assert!(super::attach_test_console(0).is_err());
        assert!(super::attach_test_console(u32::MAX).is_err());
    }
}

#[cfg(not(windows))]
mod platform {
    use std::io;
    use std::process::{Child, Command};

    pub struct InstalledTestProcess;
    impl InstalledTestProcess {
        pub fn open(_pid: u32, _expected_image: &std::path::Path) -> io::Result<Self> { Err(unsupported()) }
        pub fn exited(&self) -> bool { false }
    }

    pub fn has_interactive_console() -> bool {
        false
    }

    pub fn enable_ctrl_c() -> io::Result<()> {
        Err(unsupported())
    }

    pub fn spawn_console_process_group(_command: Command) -> io::Result<Child> {
        Err(unsupported())
    }

    pub fn spawn_private_console(_command: Command) -> io::Result<Child> {
        Err(unsupported())
    }

    pub fn attach_test_console(_pid: u32) -> io::Result<()> {
        Err(unsupported())
    }

    pub fn install_console_close_exit_handler() -> io::Result<()> { Err(unsupported()) }

    pub fn close_test_console() -> io::Result<()> { Err(unsupported()) }

    #[cfg(unix)]
    pub fn reset_tcp_stream(stream: std::net::TcpStream) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let linger = libc::linger { l_onoff: 1, l_linger: 0 };
        let rc = unsafe { libc::setsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_LINGER,
            &linger as *const _ as *const libc::c_void, std::mem::size_of_val(&linger) as _) };
        if rc != 0 { return Err(io::Error::last_os_error()); }
        drop(stream);
        Ok(())
    }

    #[cfg(not(unix))]
    pub fn reset_tcp_stream(_stream: std::net::TcpStream) -> io::Result<()> {
        Err(unsupported())
    }

    pub fn send_console_control_event(
        _group_id: u32,
        _event: super::ConsoleControlEvent,
    ) -> io::Result<()> {
        Err(unsupported())
    }

    fn unsupported() -> io::Error {
        io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows console control event 僅支援 Windows",
        )
    }
}
