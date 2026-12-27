//! human console 承接工廠（arch §4.7）。
//!
//! trait 預設實作回 `Unsupported`／`None`（只實作 `kind` 的替身仍可編譯）；`NativeConsoleFactory` 組裝 POSIX PTY、
//! TCP console、ConsoleMux、`/proc` 持有者掃描與（Windows）com0com console（P6 Task 8）。

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use crate::console_mux::{ConsoleMux, MuxHandle};
use crate::traits::{IoWaker, PalError, PalErrorKind, PalResult, ReadOutcome};
use crate::ConsoleKind;

#[cfg(target_os = "linux")]
pub mod inotify;
#[cfg(unix)]
pub mod posix;
pub mod scan_gate;
#[cfg(windows)]
pub mod windows;

/// PTY slave 的參照（`mirror_termios_from`、`tty_setraw`、`tcgetattr_speed` 的輸入；arch §4.2、§4.7）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PtySlaveRef {
    pub path: String,
}

/// 保持 PTY slave 開啟的 keepalive（daemon 同時持有 master 與 slave，避免閒置時 master 一直 EOF；arch §4.7）。
///
/// 計畫 C1：`_watch` 是 console 持有者事件開關的監看註冊（[`scan_gate::WatchGuard`]），宣告在 `_fd` 之前——欄位依
/// 宣告順序 drop，監看先移除、slave 才關閉（自己的關閉不產生事件）；誰丟掉 keepalive 誰就移除監看，session 釋出、
/// 停止、vtty 重建不必另外追蹤。型別抹除成 `Box<dyn Send + Sync>`：沒有掛開關的行程（CLI）連結 keepalive 的 drop
/// 時不會帶進開關的實作（CLI 體積守門，編排者 12-26 裁決）。
#[cfg(unix)]
pub struct KeepAlive {
    pub(crate) _watch: Option<Box<dyn Send + Sync>>,
    pub(crate) _fd: Option<std::os::fd::OwnedFd>,
}

#[cfg(not(unix))]
pub struct KeepAlive {
    pub(crate) _watch: Option<Box<dyn Send + Sync>>,
    _priv: (),
}

impl KeepAlive {
    /// 不持有任何 fd 的 keepalive（記憶體替身的 `PtyPair`）。
    #[cfg(feature = "test-fakes")]
    pub(crate) fn detached() -> KeepAlive {
        #[cfg(unix)]
        {
            KeepAlive { _watch: None, _fd: None }
        }
        #[cfg(not(unix))]
        {
            KeepAlive { _watch: None, _priv: () }
        }
    }
}

/// `ConsoleIo::wait_readable` 的結果（arch §4.7；只等可讀、不讀）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readiness {
    /// master 可讀（含對端 HUP；讀取會得到資料或 EOF）。
    Ready,
    TimedOut,
    /// `waker().wake()` 喚醒（與 `read` 的 `Woken` 共用同一喚醒通道）。
    Woken,
}

/// 由 `tcgetattr_speed` 取得的 termios 速率（原始 `speed_t` 代碼，不是 baud 數值；`0` 即 B0＝「未設」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermSpeed {
    pub ispeed: u32,
    pub ospeed: u32,
}

/// `ConsoleIo::clone_writer` 的寫入分身（POSIX `dup(master)`、TCP `try_clone`）。
pub trait ConsoleWriteHalf: Send {
    /// 不阻塞；EAGAIN → `Ok(0)`。
    fn try_write(&mut self, data: &[u8]) -> PalResult<usize>;
}

/// PTY master 或 TCP console 的 I/O 端（arch §4.7）。
pub trait ConsoleIo: Send {
    fn read(&mut self, buf: &mut [u8], timeout: Option<Duration>) -> PalResult<ReadOutcome>;
    /// 不阻塞；EAGAIN → `Ok(0)`。
    fn try_write(&mut self, data: &[u8]) -> PalResult<usize>;
    fn waker(&self) -> Arc<dyn IoWaker>;
    fn has_external_peer(&self, held: Option<&HashSet<String>>) -> bool;
    fn close(self: Box<Self>);
    /// P6（07 D-04）：`ConsoleMux` 用的底層 handle（PAL 私有建構）。
    fn mux_handle(&self) -> MuxHandle;
    /// 取得寫入分身（讓寫入與讀取可由不同執行緒各持一份）。預設 `Unsupported`，既有替身仍可編譯。
    fn clone_writer(&self) -> PalResult<Box<dyn ConsoleWriteHalf>> {
        Err(unsupported_flash("clone_writer"))
    }
    /// 只等待可讀，不讀取資料；`Err` 只代表等待本身失敗。預設 `Unsupported`。
    fn wait_readable(&mut self, _timeout: Option<Duration>) -> PalResult<Readiness> {
        Err(unsupported_flash("wait_readable"))
    }
}

/// `create_pty` 的結果（arch §4.7）。
pub struct PtyPair {
    pub master: Box<dyn ConsoleIo>,
    pub slave_keepalive: KeepAlive,
    pub slave_path: String,
    pub slave_ref: PtySlaveRef,
}

/// TCP loopback console listener（arch §4.7）：`127.0.0.1:0`、SO_REUSEADDR、backlog 8、nonblocking。
pub trait ConsoleListener: Send {
    /// `"127.0.0.1:<port>"`。
    fn endpoint(&self) -> String;
    /// `peer` 為 `"ip:port"`。
    fn accept(&mut self, timeout: Duration) -> PalResult<Option<(Box<dyn ConsoleIo>, String)>>;
    /// P6（07 D-04）：`ConsoleMux` 用的底層 handle（PAL 私有建構）。
    fn mux_handle(&self) -> MuxHandle;
}

/// human console 承接工廠（arch §4.7）。
///
/// 除 `kind` 外的方法於本 Phase 提供預設實作（回 `Unsupported`／`None`），使只實作 `kind` 的既有替身仍可編譯；
/// POSIX 原生實作在 `NativeConsoleFactory::create_pty` 建立哨兵 PTY。
pub trait ConsoleTransportFactory: Send + Sync {
    fn kind(&self) -> ConsoleKind;
    /// POSIX openpty：master 設 O_NONBLOCK；slave raw（iflag=oflag=lflag=0、CREAD|CLOCAL|CS8、VMIN=1、VTIME=0）。
    fn create_pty(&self) -> PalResult<PtyPair> {
        Err(unsupported("create_pty"))
    }
    /// 2.2 承接。
    fn bind_tcp_console(&self) -> PalResult<Box<dyn ConsoleListener>> {
        Err(unsupported("bind_tcp_console"))
    }
    /// SC-40：指定 loopback TCP 埠；既有替身不需實作固定埠。
    fn bind_tcp_console_at(&self, port: u16) -> PalResult<Box<dyn ConsoleListener>> {
        if port == 0 { self.bind_tcp_console() } else { Err(unsupported("bind_tcp_console_at")) }
    }
    /// OD-01 選配；2.2 承接。
    fn open_com0com_console(&self, _port: &str) -> PalResult<Box<dyn ConsoleIo>> {
        Err(unsupported("open_com0com_console"))
    }
    /// /proc 掃描外部持有的 pts 路徑（只收 `(st_dev, st_ino)` 與本 daemon 所見同一 tty 者，#40／#64）；
    /// Windows 或不可讀時回 `None`。
    fn held_slave_paths(&self) -> Option<HashSet<String>> {
        None
    }
    /// X15：只供 RX 的快速查詢；事件監看退回時回未知，避免加快全機掃描。
    fn rx_held_slave_paths(&self) -> Option<HashSet<String>> {
        self.held_slave_paths()
    }
    /// 計畫 C1：console 持有者掃描事件開關的累計數字（診斷與測試）；沒有掛開關（CLI、Windows、替身）為 `None`。
    fn scan_gate_stats(&self) -> Option<scan_gate::GateStats> {
        None
    }
    /// P6（07 D-04，Task 8）：建立此 PAL 的 `ConsoleMux`；預設 `Unsupported`（既有只實作 `kind` 的替身仍可編譯）。
    fn new_mux(&self) -> PalResult<Box<dyn ConsoleMux>> {
        Err(unsupported("new_mux"))
    }
    /// 哨兵 PTY slave 路徑是否仍存在（Python `snapshot()["vtty_alive"]` 的 `os.path.exists(primary)`）。
    /// 替身工廠覆寫為「由本工廠發出」判定，使 in-process 測試的假路徑與 Python 實機語意一致。
    fn slave_path_exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists()
    }
    /// `/dev/ttyMCU` 端點 symlink：建立父目錄並以 symlink 取代既有同名項目（不得是目錄）。Windows `Unsupported`。
    fn link(&self, _slave_path: &str, _link: &Path) -> PalResult<()> {
        Err(unsupported_flash("link"))
    }
    /// 移除端點 symlink；不存在視為成功。Windows `Unsupported`。
    fn unlink(&self, _link: &Path) -> PalResult<()> {
        Err(unsupported_flash("unlink"))
    }
    /// 對 slave 套用 CPython `tty.setraw` 等價設定（開啟 slave 但不設 TIOCEXCL）。Windows `Unsupported`。
    fn tty_setraw(&self, _slave: &PtySlaveRef) -> PalResult<()> {
        Err(unsupported_flash("tty_setraw"))
    }
    /// 讀取 slave 目前的 ispeed／ospeed（原始 `speed_t` 代碼）。Windows `Unsupported`。
    fn tcgetattr_speed(&self, _slave: &PtySlaveRef) -> PalResult<TermSpeed> {
        Err(unsupported_flash("tcgetattr_speed"))
    }
}

pub(crate) fn unsupported_flash(name: &str) -> PalError {
    PalError::plain(PalErrorKind::Unsupported, format!("{name} 於此平台不支援（flash 端點）"))
}

fn unsupported(name: &str) -> PalError {
    PalError::plain(
        PalErrorKind::Unsupported,
        format!("{name} 於 Slice 2.1 未支援"),
    )
}

/// 原生 console 工廠：`kind` 由 `native()` 依 SC-28（`select_console_kind`）決定。持有者查詢每次都掃（CLI 與一般用途）；
/// daemon 另以 [`GatedConsoleFactory`] 包上事件開關（計畫 C1）。
pub struct NativeConsoleFactory {
    kind: ConsoleKind,
}

impl NativeConsoleFactory {
    pub fn new(kind: ConsoleKind) -> NativeConsoleFactory {
        NativeConsoleFactory { kind }
    }
}

/// 計畫 C1：原生 console 工廠包上 console 持有者掃描的事件開關（[`scan_gate::ScanGate`]，全 daemon 共用一個）。
///
/// 只有 daemon 的組裝點 [`crate::native_daemon`] 建立：CLI 不建立這個型別，連結器就不會帶進開關與 inotify 的程式，
/// [`NativeConsoleFactory`] 也和未掛開關前相同（CLI 體積守門，編排者 12-26 裁決）。只改兩個方法：`create_pty` 對新的
/// vtty 註冊監看（註冊放進 [`KeepAlive`]），`held_slave_paths` 經開關；其餘方法逐一委派給內層工廠——trait 方法多半有
/// 預設實作，漏掉委派會靜默落到預設的 `Unsupported`，由 `console_scan_gate` 的委派測試逐一比對。
#[cfg(unix)]
pub struct GatedConsoleFactory {
    inner: NativeConsoleFactory,
    gate: Arc<scan_gate::ScanGate>,
}

#[cfg(unix)]
impl GatedConsoleFactory {
    pub fn new(inner: NativeConsoleFactory) -> GatedConsoleFactory {
        GatedConsoleFactory {
            inner,
            gate: scan_gate::ScanGate::new(
                scan_gate::native_source_factory(),
                Box::new(|| crate::traits::Clock::mono_ns(&crate::clock::posix::NativeClock)),
                Box::new(crate::diag::warn_line),
            ),
        }
    }
}

#[cfg(unix)]
impl ConsoleTransportFactory for GatedConsoleFactory {
    fn kind(&self) -> ConsoleKind {
        self.inner.kind()
    }

    /// 每個 PTY（hub console、哨兵 primary、ttyMCU 端點）都監看；ttyMCU 只在燒錄時有開關，多出的掃描有上限（受查詢
    /// 頻率限制），不監看則可能漏掉會被消費的 vtty。
    fn create_pty(&self) -> PalResult<PtyPair> {
        let mut pair = self.inner.create_pty()?;
        pair.slave_keepalive._watch = Some(Box::new(self.gate.watch(&pair.slave_path)));
        Ok(pair)
    }

    fn bind_tcp_console(&self) -> PalResult<Box<dyn ConsoleListener>> {
        self.inner.bind_tcp_console()
    }

    fn bind_tcp_console_at(&self, port: u16) -> PalResult<Box<dyn ConsoleListener>> {
        self.inner.bind_tcp_console_at(port)
    }

    fn open_com0com_console(&self, port: &str) -> PalResult<Box<dyn ConsoleIo>> {
        self.inner.open_com0com_console(port)
    }

    /// 經事件開關：上次掃描後被監看的 vtty 沒有開關事件時沿用上次結果，否則（或事件不可靠時）照舊全機掃描
    /// （內層的 `held_slave_paths`）。
    fn held_slave_paths(&self) -> Option<HashSet<String>> {
        self.gate.held_with(&|| self.inner.held_slave_paths())
    }

    fn rx_held_slave_paths(&self) -> Option<HashSet<String>> {
        self.gate.held_for_rx(&|| self.inner.held_slave_paths())
    }

    fn scan_gate_stats(&self) -> Option<scan_gate::GateStats> {
        Some(self.gate.stats())
    }

    fn new_mux(&self) -> PalResult<Box<dyn ConsoleMux>> {
        self.inner.new_mux()
    }

    fn slave_path_exists(&self, path: &str) -> bool {
        self.inner.slave_path_exists(path)
    }

    fn link(&self, slave_path: &str, link: &Path) -> PalResult<()> {
        self.inner.link(slave_path, link)
    }

    fn unlink(&self, link: &Path) -> PalResult<()> {
        self.inner.unlink(link)
    }

    fn tty_setraw(&self, slave: &PtySlaveRef) -> PalResult<()> {
        self.inner.tty_setraw(slave)
    }

    fn tcgetattr_speed(&self, slave: &PtySlaveRef) -> PalResult<TermSpeed> {
        self.inner.tcgetattr_speed(slave)
    }
}

/// 此平台是否能建立 PTY（SC-28 的 `has_pty`）。
pub fn native_has_pty() -> bool {
    cfg!(unix)
}

impl ConsoleTransportFactory for NativeConsoleFactory {
    fn kind(&self) -> ConsoleKind {
        self.kind
    }

    fn create_pty(&self) -> PalResult<PtyPair> {
        #[cfg(unix)]
        {
            posix::create_pty()
        }
        #[cfg(windows)]
        {
            windows::create_pty()
        }
    }

    fn bind_tcp_console(&self) -> PalResult<Box<dyn ConsoleListener>> {
        crate::console_tcp::bind_loopback_console()
    }

    fn bind_tcp_console_at(&self, port: u16) -> PalResult<Box<dyn ConsoleListener>> {
        crate::console_tcp::bind_loopback_console_at(port)
    }

    fn open_com0com_console(&self, port: &str) -> PalResult<Box<dyn ConsoleIo>> {
        crate::console_com0com::open_console_port(port)
    }

    /// `/proc/<pid>/fd/*` 中與本 daemon 所見為同一 tty 的 readlink 目標（排除自身 pid；`tty_identity::same_tty`，
    /// 他 mount namespace 同名 `/dev/pts/N` 不計入，#40／#64）；`/proc` 不可讀或 Windows 回 `None`
    /// （uart_io.py `_enumerate_all_held_paths` #R2 版）。
    fn held_slave_paths(&self) -> Option<HashSet<String>> {
        #[cfg(unix)]
        {
            crate::proc_scan::PosixProcScan::new().held_fd_targets()
        }
        #[cfg(windows)]
        {
            None
        }
    }

    fn new_mux(&self) -> PalResult<Box<dyn ConsoleMux>> {
        #[cfg(unix)]
        {
            crate::console_mux::posix::PosixConsoleMux::create()
        }
        #[cfg(windows)]
        {
            crate::console_mux::windows::WinConsoleMux::create()
        }
    }

    fn link(&self, slave_path: &str, link: &Path) -> PalResult<()> {
        #[cfg(unix)]
        {
            posix::link(slave_path, link)
        }
        #[cfg(not(unix))]
        {
            let _ = (slave_path, link);
            Err(unsupported_flash("link"))
        }
    }

    fn unlink(&self, link: &Path) -> PalResult<()> {
        #[cfg(unix)]
        {
            posix::unlink(link)
        }
        #[cfg(not(unix))]
        {
            let _ = link;
            Err(unsupported_flash("unlink"))
        }
    }

    fn tty_setraw(&self, slave: &PtySlaveRef) -> PalResult<()> {
        #[cfg(unix)]
        {
            posix::tty_setraw(slave)
        }
        #[cfg(not(unix))]
        {
            let _ = slave;
            Err(unsupported_flash("tty_setraw"))
        }
    }

    fn tcgetattr_speed(&self, slave: &PtySlaveRef) -> PalResult<TermSpeed> {
        #[cfg(unix)]
        {
            posix::tcgetattr_speed(slave)
        }
        #[cfg(not(unix))]
        {
            let _ = slave;
            Err(unsupported_flash("tcgetattr_speed"))
        }
    }
}

#[cfg(test)]
mod trait_default_tests {
    use super::*;
    use crate::console_mux::MuxHandle;

    struct BareIo;
    struct BareWaker;
    impl IoWaker for BareWaker {
        fn wake(&self) {}
    }
    impl ConsoleIo for BareIo {
        fn read(&mut self, _: &mut [u8], _: Option<Duration>) -> PalResult<ReadOutcome> {
            Ok(ReadOutcome::TimedOut)
        }
        fn try_write(&mut self, _: &[u8]) -> PalResult<usize> { Ok(0) }
        fn waker(&self) -> Arc<dyn IoWaker> { Arc::new(BareWaker) }
        fn has_external_peer(&self, _: Option<&HashSet<String>>) -> bool { false }
        fn close(self: Box<Self>) {}
        fn mux_handle(&self) -> MuxHandle { unreachable!() }
    }

    struct BareFactory;
    impl ConsoleTransportFactory for BareFactory {
        fn kind(&self) -> ConsoleKind { ConsoleKind::Pty }
    }

    #[test]
    fn default_trait_methods_return_unsupported() {
        let mut io = BareIo;
        assert_eq!(io.clone_writer().err().unwrap().kind, PalErrorKind::Unsupported);
        assert_eq!(io.wait_readable(None).unwrap_err().kind, PalErrorKind::Unsupported);

        let f = BareFactory;
        assert_eq!(f.create_pty().err().unwrap().kind, PalErrorKind::Unsupported);
        assert_eq!(f.bind_tcp_console().err().unwrap().kind, PalErrorKind::Unsupported);
        assert_eq!(f.open_com0com_console("COM22").err().unwrap().kind, PalErrorKind::Unsupported);
        assert_eq!(f.new_mux().err().unwrap().kind, PalErrorKind::Unsupported);
        assert_eq!(f.link("/dev/pts/1", Path::new("/tmp/l")).unwrap_err().kind, PalErrorKind::Unsupported);
        assert_eq!(f.unlink(Path::new("/tmp/l")).unwrap_err().kind, PalErrorKind::Unsupported);
        let sref = PtySlaveRef { path: "/dev/pts/1".into() };
        assert_eq!(f.tty_setraw(&sref).unwrap_err().kind, PalErrorKind::Unsupported);
        assert_eq!(f.tcgetattr_speed(&sref).unwrap_err().kind, PalErrorKind::Unsupported);
        assert!(f.held_slave_paths().is_none());
        assert!(f.scan_gate_stats().is_none());
    }
}
