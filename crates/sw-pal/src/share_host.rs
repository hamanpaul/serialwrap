//! issue 414 W5：分享 supervisor 的平台邊界——私有目錄、子程序壽命、回報 pipe、控制通道與固定 console listener。
//!
//! 正式分享端只在 Windows 執行；POSIX 實作供 Linux 以假後端跑完整流程，不是產品支援的平台。
use std::{
    io::{self, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

#[cfg(unix)]
mod posix;
#[cfg(unix)]
use posix as native;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as native;

/// 本使用者專用的分享工作目錄位置；只回路徑，不建立。非 Windows 沒有正式位置。
pub fn base_dir() -> io::Result<PathBuf> {
    native::base_dir()
}
/// 建立或驗證只有目前使用者可用的目錄；拒絕連結與其他擁有者預先建立的目錄。
pub fn owner_dir(path: &Path) -> io::Result<()> {
    native::owner_dir(path)
}
/// 檔案系統中的唯一識別（磁碟、索引）；同一個目錄不論以哪個名稱或網路路徑開啟都相同。
pub fn identity(path: &Path) -> io::Result<(u64, u64)> {
    native::identity(path)
}
/// 讓之後啟動的子孫行程與本行程同生共死；Windows 為 kill-on-close Job Object。
/// 必須在啟動任何子程序之前呼叫：子程序出生即在 Job 內，沒有事後指派的空窗。
pub fn bind_lifetime() -> io::Result<()> {
    native::bind_lifetime()
}
/// 子程序不得直接收到使用者的 Ctrl+C，否則 daemon 會搶在撤權之前釋放 COM。
pub fn isolate(command: &mut Command) {
    native::isolate(command)
}
/// 只綁 `127.0.0.1`；Windows 使用獨占旗標，不讓其他程序共用同一個埠。
pub fn bind_loopback(port: u16) -> io::Result<TcpListener> {
    crate::console_tcp::bind_loopback_listener(port)
}

/// 開啟即將執行的檔案並在持有期間阻止改寫或替換（Windows 共用模式）；POSIX 只是一般讀取。
pub fn open_pinned(path: &Path) -> io::Result<std::fs::File> {
    native::open_pinned(path)
}
/// 收到 Ctrl+C（Windows 另含 Ctrl+Break 與關閉視窗）時呼叫；Windows 每次都通知，POSIX 只通知第一次。
pub fn on_stop_signal(notify: impl Fn() + Send + 'static) -> io::Result<()> {
    use crate::traits::SignalWait;
    crate::signal::NativeSignalWait.install().map_err(|e| io::Error::other(e.py_message))?;
    std::thread::spawn(move || loop {
        crate::signal::NativeSignalWait.wait_stop(crossbeam_channel::never());
        notify();
    });
    Ok(())
}

/// daemon 回報 endpoint 的匿名 pipe；寫端可繼承，啟動子程序後立即關閉本行程的複本。
pub struct ReportPipe {
    pub reader: std::fs::File,
    writer: std::fs::File,
}
impl ReportPipe {
    pub fn new() -> io::Result<Self> {
        let (reader, writer) = native::report_pipe()?;
        Ok(Self { reader, writer })
    }
    /// 交給子程序 argv 的 handle 數值；不是秘密。
    pub fn raw(&self) -> u64 {
        native::raw(&self.writer)
    }
    pub fn into_reader(self) -> std::fs::File {
        self.reader
    }
}

/// `share stop`／`share status` 的控制通道，只有同一使用者能連線。名稱由本次隨機世代決定。
pub struct ControlListener(native::Listener);
pub struct ControlStream(native::Stream);
impl ControlListener {
    /// `dir` 為本次分享專用目錄；Windows 只用世代產生 pipe 名稱。
    pub fn bind(dir: &Path, generation: &str) -> io::Result<Self> {
        native::Listener::bind(dir, generation).map(Self)
    }
    /// 阻塞到有人連入。
    pub fn accept(&mut self) -> io::Result<ControlStream> {
        self.0.accept().map(ControlStream)
    }
}
impl ControlStream {
    pub fn connect(dir: &Path, generation: &str, limit: Duration) -> io::Result<Self> {
        native::connect(dir, generation, limit).map(Self)
    }
}
impl Read for ControlStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}
impl Write for ControlStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        native::flush(&mut self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loopback_listener_is_exclusive_and_reusable_after_close() {
        let first = bind_loopback(0).unwrap();
        let address = first.local_addr().unwrap();
        assert!(address.ip().is_loopback() && address.port() != 0);
        assert!(bind_loopback(address.port()).is_err());
        drop(first);
        assert_eq!(bind_loopback(address.port()).unwrap().local_addr().unwrap(), address);
    }
    #[test]
    fn control_channel_round_trip_and_private_directory() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("share");
        owner_dir(&base).unwrap();
        owner_dir(&base).unwrap();
        let file = base.join("plain");
        std::fs::write(&file, "x").unwrap();
        assert!(owner_dir(&file).is_err(), "一般檔案不得當成工作目錄");
        let generation = "ab".repeat(16);
        let mut listener = ControlListener::bind(&base, &generation).unwrap();
        assert!(ControlListener::bind(&base, &generation).is_err(), "同一世代只能有一個控制端");
        let server = std::thread::spawn(move || {
            // 兩次連線都要成功：接受之後仍持續受理。
            for _ in 0..2 {
                let mut stream = listener.accept().unwrap();
                let mut request = [0; 4];
                stream.read_exact(&mut request).unwrap();
                assert_eq!(&request, b"ping");
                stream.write_all(b"pong").unwrap();
                stream.flush().unwrap();
            }
        });
        for _ in 0..2 {
            let mut client = ControlStream::connect(&base, &generation, Duration::from_secs(5)).unwrap();
            client.write_all(b"ping").unwrap();
            client.flush().unwrap();
            let mut reply = [0; 4];
            client.read_exact(&mut reply).unwrap();
            assert_eq!(&reply, b"pong");
        }
        server.join().unwrap();
    }
    #[test]
    fn identity_follows_the_directory_not_its_name() {
        let root = tempfile::tempdir().unwrap();
        let (a, b) = (root.path().join("a"), root.path().join("b"));
        owner_dir(&a).unwrap();
        owner_dir(&b).unwrap();
        assert_eq!(identity(&a).unwrap(), identity(&b.join("..").join("a")).unwrap());
        assert_ne!(identity(&a).unwrap(), identity(&b).unwrap());
        assert!(identity(&root.path().join("missing")).is_err());
    }
    #[test]
    fn report_pipe_reaches_eof_when_writer_is_released() {
        let pipe = ReportPipe::new().unwrap();
        assert!(crate::share_pipe::SharePipe::inherited(pipe.raw()).map(std::mem::forget).is_ok(), "daemon 端必須能辨識這個寫端");
        let mut text = String::new();
        pipe.into_reader().read_to_string(&mut text).unwrap();
        assert!(text.is_empty());
    }
}
