//! issue 414 W5：分享 supervisor 的平台邊界——私有目錄、子程序壽命、回報 pipe、控制通道與固定 console listener。
//!
//! 正式分享端只在 Windows 執行；POSIX 實作供 Linux 以假後端跑完整流程，不是產品支援的平台。
use crate::traits::IoWaker;
use std::{
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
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
#[cfg(any(windows, test))]
mod holders;
#[cfg(any(windows, test))]
mod listed;

/// 本使用者專用的分享工作目錄位置；只回路徑，不建立。非 Windows 沒有正式位置。
/// 由作業系統依使用者帳戶決定，不看環境變數：同一個使用者的每個視窗（含提權的）都得到同一個位置。
pub fn base_dir() -> io::Result<PathBuf> {
    native::base_dir()
}
/// 舊版的工作目錄位置，隨這個行程的 `TEMP` 而變；只用來找出並停止那時留下的分享，不建立。
pub fn old_base_dir() -> io::Result<PathBuf> {
    native::old_base_dir()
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

/// [`SocketWaiter::wait`] 的對象，以及目前想對它做的動作；兩者皆否就不等它。
pub struct Interest<'a> {
    pub socket: &'a TcpStream,
    pub read: bool,
    pub write: bool,
}
/// 一條執行緒同時等多個非阻塞 socket，並可由別的執行緒喚醒。
///
/// Windows 上 `shutdown` 不會喚醒另一個執行緒中正在等待的讀取；讀取逾時之後連線狀態不確定，依官方文件應該關閉，
/// 不能當作輪詢繼續讀。要能隨時停止又不遺失資料，就等到可讀、可寫或被喚醒才動作。
pub struct SocketWaiter(Arc<native::Wake>);
impl SocketWaiter {
    pub fn new() -> io::Result<Self> {
        native::wake().map(Self)
    }
    pub fn waker(&self) -> Arc<dyn IoWaker> {
        self.0.clone()
    }
    /// 有 socket 就緒回 `true`，包括對方關閉與出錯；逾時或被喚醒回 `false`。`limit` 為 `None` 時不設期限，期間不會醒來。
    pub fn wait(&self, sockets: &[Interest<'_>], limit: Option<Duration>) -> io::Result<bool> {
        native::wait(&self.0, sockets.iter().filter(|s| s.read || s.write), limit)
    }
}

/// 開啟即將執行的檔案並在持有期間阻止改寫或替換（Windows 共用模式）；POSIX 只是一般讀取。
pub fn open_pinned(path: &Path) -> io::Result<std::fs::File> {
    native::open_pinned(path)
}
/// 本次分享啟動的子程序。pid 會被重用，只有連同建立時間與映像路徑都相同才算同一個行程。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcessMark {
    pub pid: u32,
    /// 平台原生的建立時間；只用來比對相等。
    pub created: u64,
    /// 由作業系統回報的執行檔完整路徑，不是啟動時傳入的字串。
    pub image: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ending {
    /// 已經結束，或 pid 已由另一個行程使用；沒有終止任何行程。
    Gone,
    /// 確認是同一個行程，已終止並等到它結束。
    Ended,
    /// 仍在執行但無法證明就是它，或無法終止；呼叫端必須保留資源並說明。
    /// 沒有權限查看的行程，只要建立時間不同就是 [`Ending::Gone`]，不會落到這裡。
    Unproven,
}
impl ProcessMark {
    /// 剛啟動、尚未回收的子程序；此時 pid 不可能被重用。
    pub fn of(child: &std::process::Child) -> io::Result<Self> {
        native::mark(child)
    }
    /// 終止同一個行程並等它結束。核對與終止使用同一個 handle，中間不會換成別的行程；不影響它的父子行程。
    pub fn end(&self, limit: Duration) -> Ending {
        native::end(self, limit)
    }
}
/// 開著所選 COM 的行程。只有作業系統證明得了的才會列出：從它複製出來的 handle 與這個 COM 是同一個裝置物件，
/// 而且它與本行程屬於同一個使用者、以同一種方式登入；系統服務一律不列出。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PortHolder {
    pub pid: u32,
    /// 執行檔名稱，不含路徑。
    pub name: String,
}
/// 查出誰開著 `com`；`ours` 是分享自己的行程，不算占用者。空清單表示無法證明，不代表沒有人占用。
///
/// 只用目前使用者的權限，不終止也不注入任何行程。詢問 handle 名稱可能永遠不返回，卡住的執行緒與它手上的
/// handle 複本要到行程結束才收回，因此只能在用完就結束、呼叫端隨時可以終止的行程裡呼叫。
pub fn port_holders(com: &str, ours: &[u32]) -> io::Result<Vec<PortHolder>> {
    native::port_holders(com, ours)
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
    fn a_waiter_reports_readiness_wakes_on_demand_and_otherwise_stays_asleep() {
        let listener = bind_loopback(0).unwrap();
        let mut far = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        listener.set_nonblocking(false).unwrap();
        let near = listener.accept().unwrap().0;
        near.set_nonblocking(true).unwrap();
        let waiter = SocketWaiter::new().unwrap();
        let (short, long) = (Duration::from_millis(50), Duration::from_secs(20));
        let wait = |read, write, limit| waiter.wait(&[Interest { socket: &near, read, write }], limit).unwrap();

        let begun = std::time::Instant::now();
        assert!(!wait(true, false, Some(short)), "沒有資料");
        assert!(!wait(false, false, Some(short)), "不想動作的 socket 不列入");
        assert!(begun.elapsed() >= short * 2);
        assert!(wait(false, true, Some(long)), "緩衝有空間就可寫");
        far.write_all(b"x").unwrap();
        assert!(wait(true, false, Some(long)), "有資料");
        (&near).read_exact(&mut [0]).unwrap();

        // 沒有期限的等待只能由喚醒結束；同一次喚醒不會殘留到下一次等待。
        let waker = waiter.waker();
        let helper = std::thread::spawn(move || {
            std::thread::sleep(short);
            waker.wake();
            waker.wake();
        });
        assert!(!wait(true, false, None));
        helper.join().unwrap();
        wait(true, false, Some(Duration::ZERO));
        let begun = std::time::Instant::now();
        assert!(!wait(true, false, Some(short)));
        assert!(begun.elapsed() >= short);

        drop(far);
        assert!(wait(true, false, Some(long)), "對方關閉也要通知");
        assert_eq!((&near).read(&mut [0]).unwrap(), 0);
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
    /// 只由下方測試以子程序執行；直接跑整套時立即返回。
    #[test]
    fn marked_child_process() {
        if std::env::var_os("SW_TEST_SHARE_MARKED").is_some() {
            std::thread::sleep(Duration::from_secs(120));
        }
    }
    #[test]
    fn only_the_same_process_is_ended() {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", "share_host::tests::marked_child_process", "--nocapture"]).env("SW_TEST_SHARE_MARKED", "1")
            .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        let mut child = command.spawn().unwrap();
        let mark = ProcessMark::of(&child).unwrap();
        assert_eq!(mark.pid, child.id());
        assert_eq!(Path::new(&mark.image).file_name(), std::env::current_exe().unwrap().file_name());
        let limit = Duration::from_secs(10);
        let reused = ProcessMark { created: mark.created + 1, ..mark.clone() };
        assert_eq!(reused.end(limit), Ending::Gone, "pid 已由別的行程使用，原本的行程就已經結束");
        let other = ProcessMark { image: format!("{}x", mark.image), ..mark.clone() };
        assert_eq!(other.end(limit), Ending::Unproven);
        assert!(child.try_wait().unwrap().is_none(), "身分不符時不得終止");
        assert_eq!(mark.end(limit), Ending::Ended);
        assert!(child.try_wait().unwrap().is_some());
        assert_eq!(mark.end(limit), Ending::Gone);
    }
    /// 重開機後 pid 可能由系統行程使用，目前使用者無權查看它；建立時間不同就足以證明原本的行程已經結束。
    #[test]
    fn a_pid_reused_by_a_system_process_counts_as_ended() {
        let pid = if cfg!(windows) { 4 } else { 1 };
        let mark = ProcessMark { pid, created: u64::MAX, image: "serialwrapd".into() };
        assert_eq!(mark.end(Duration::from_secs(1)), Ending::Gone);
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
