//! client 側 trait 與共通錯誤型別。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

// NUL 邊界讓 release bundle 可精確辨識這個 parity 環境變數名稱。
const TEST_SYSTEM_CONFIG_PATH_OVERRIDE: &std::ffi::CStr = c"SERIALWRAP_TEST_SYSTEM_CONFIG_PATH";

// 明列項目（不用 glob）：避免 proc_scan 的 `posix`／`windows` 子模組名洩漏成 `sw_pal::posix`。
pub use crate::device_source::windows_model::{
    exclude_bluetooth, read_bt_ports, RegistryView, SERIALCOMM_KEY,
};
pub use crate::fs_ops::{FileLockGuard, FsOps, LinkKind};
#[cfg(windows)]
pub use crate::proc_scan::WindowsProcScan;
pub use crate::proc_scan::{
    dedup_launcher_children, extract_socket_arg, is_serialwrapd_argv, ArgvFlavor, DaemonProc,
    HolderScanStatus, PosixProcScan, ProcIdentity, ProcScan, ScanFailure, WinProcInfo,
};
pub use crate::process_tunnel::{ProcGroupRef, ProcessTunnel, TunnelProc};
pub use crate::service_ctl::{
    encode_utf16le_bom, render_task_xml, shell_join_windows, split_windows_cmdline,
    AutostartHoldKind, AutostartHoldRecord, CmdRecord, CompositeServiceCtl, HoldState,
    ServiceAction, ServiceCtl, ServiceResult, SupervisionMode, SupervisorDefinition, SystemdCtl,
    TaskQuery, TaskXmlSpec, WindowsServiceCtl, WindowsTaskCtl,
};

// P4-T19：提權結果型別定義於 process 模組，此處再匯出供 trait 與呼叫端共用。
pub use crate::process::ElevatedOutcome;

pub type PalResult<T> = Result<T, PalError>;

/// Python `OSError` 的平台無關表示；`py_message` 為 Python `str(OSError)` 格式，不含檔名。
#[derive(Debug, Clone, PartialEq)]
pub struct PalError {
    pub kind: PalErrorKind,
    pub os_code: Option<i32>,
    pub winerror: Option<i32>,
    pub strerror: String,
    /// Python str(OSError)，不含檔名。
    pub py_message: String,
}

impl PalError {
    /// 建立已依目前平台格式化的錯誤。
    pub fn new(
        kind: PalErrorKind,
        os_code: Option<i32>,
        winerror: Option<i32>,
        strerror: impl Into<String>,
        py_message: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            os_code,
            winerror,
            strerror: strerror.into(),
            py_message: py_message.into(),
        }
    }

    /// 建立沒有作業系統錯誤碼的 PAL 錯誤。
    pub fn plain(kind: PalErrorKind, message: impl Into<String>) -> Self {
        let message = message.into();
        Self::new(kind, None, None, message.clone(), message)
    }
}

/// 將 Python `errno` 常見值映射到 PAL 的平台無關種類。
pub(crate) fn kind_from_errno(code: i32) -> PalErrorKind {
    match code {
        1 => PalErrorKind::AccessDenied,
        2 | 3 => PalErrorKind::NotFound,
        5 => PalErrorKind::Io,
        9 => PalErrorKind::Io,
        4 | 10004 => PalErrorKind::Interrupted,
        11 | 35 | 10035 => PalErrorKind::WouldBlock,
        13 | 10013 => PalErrorKind::PermissionDenied,
        16 | 170 => PalErrorKind::Busy,
        17 => PalErrorKind::Io,
        22 | 10022 => PalErrorKind::InvalidInput,
        32 | 104 | 103 | 10053 | 10054 => PalErrorKind::BrokenPipe,
        98 | 10048 => PalErrorKind::AddrInUse,
        110 | 10060 => PalErrorKind::TimedOut,
        111 | 10061 => PalErrorKind::ConnectionRefused,
        95 | 10045 => PalErrorKind::Unsupported,
        125 => PalErrorKind::Cancelled,
        _ => PalErrorKind::Io,
    }
}

#[cfg(unix)]
pub(crate) fn posix_errno(code: i32) -> PalError {
    // SAFETY: `strerror` 回傳靜態緩衝區；立即複製成 owned UTF-8 字串。
    let strerror = unsafe {
        let ptr = libc::strerror(code);
        if ptr.is_null() {
            format!("Unknown error {code}")
        } else {
            std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    };
    let kind = kind_from_errno(code);
    PalError::new(
        kind,
        Some(code),
        None,
        strerror.clone(),
        format!("[Errno {code}] {strerror}"),
    )
}

#[cfg(unix)]
pub(crate) fn posix_io_error(error: std::io::Error) -> PalError {
    match error.raw_os_error() {
        Some(code) if code == libc::ETIMEDOUT => timed_out(),
        Some(code) => posix_errno(code),
        None => PalError::plain(PalErrorKind::Io, error.to_string()),
    }
}

pub(crate) fn timed_out() -> PalError {
    PalError::new(PalErrorKind::TimedOut, None, None, "", "timed out")
}

#[cfg(windows)]
pub(crate) fn windows_crt_error(code: i32) -> PalError {
    let strerror = match code {
        1 => "Operation not permitted",
        2 => "No such file or directory",
        5 => "Input/output error",
        7 => "Argument list too long",
        8 => "Exec format error",
        9 => "Bad file descriptor",
        10 => "No child processes",
        11 => "Resource temporarily unavailable",
        12 => "Not enough space",
        13 => "Permission denied",
        17 => "File exists",
        18 => "Cross-device link",
        20 => "Not a directory",
        21 => "Is a directory",
        22 => "Invalid argument",
        24 => "Too many open files",
        28 => "No space left on device",
        32 => "Broken pipe",
        41 => "Directory not empty",
        42 => "Illegal byte sequence",
        107 => "Connection refused",
        138 => "Connection timed out",
        _ => {
            return PalError::new(
                kind_from_errno(code),
                Some(code),
                None,
                format!("Unknown error {code}"),
                format!("[Errno {code}] Unknown error {code}"),
            )
        }
    };
    PalError::new(
        windows_errno_kind(code),
        Some(code),
        None,
        strerror,
        format!("[Errno {code}] {strerror}"),
    )
}

#[cfg(windows)]
pub(crate) fn windows_win32_error(code: u32) -> PalError {
    let errno = windows_win32_errno(code);
    let strerror = windows_message(code);
    PalError::new(
        windows_errno_kind(errno),
        Some(errno),
        Some(code as i32),
        strerror.clone(),
        format!("[WinError {code}] {strerror}"),
    )
}

#[cfg(windows)]
fn windows_errno_kind(code: i32) -> PalErrorKind {
    match code {
        107 => PalErrorKind::ConnectionRefused,
        138 => PalErrorKind::TimedOut,
        _ => kind_from_errno(code),
    }
}

#[cfg(windows)]
pub(crate) fn windows_crt_errno(code: u32) -> i32 {
    match code {
        2 | 3 | 15 | 18 | 53 | 67 | 161 | 206 => 2,
        4 => 24,
        5 | 16 | 19..=36 | 65 | 82 | 83 | 108 | 132 | 158 | 167 => 13,
        6 | 114 | 130 => 9,
        7 | 8 | 9 | 1816 => 12,
        10 => 7,
        11 | 188..=202 => 8,
        12 | 13 | 87 | 131 => 22,
        17 => 18,
        80 | 183 => 17,
        89 | 164 | 215 => 11,
        109 => 32,
        112 => 28,
        128 | 129 => 10,
        145 => 41,
        1113 => 42,
        _ => 22,
    }
}

#[cfg(windows)]
fn windows_win32_errno(code: u32) -> i32 {
    let code = if code & 0xffff_0000 == 0x8007_0000 {
        code & 0x0000_ffff
    } else {
        code
    };
    if (10_000..12_000).contains(&code) {
        return match code {
            10_004 | 10_009 | 10_013 | 10_014 | 10_022 | 10_024 => code as i32 - 10_000,
            _ => code as i32,
        };
    }
    match code {
        2 | 3 | 15 | 18 | 53 | 67 | 161 | 206 => 2,
        10 => 7,
        11 | 188..=202 => 8,
        6 | 114 | 130 => 9,
        128 | 129 => 10,
        89 | 164 | 215 => 11,
        7 | 8 | 9 | 1816 => 12,
        5 | 16 | 19..=36 | 65 | 82 | 83 | 108 | 132 | 158 | 167 => 13,
        80 | 183 => 17,
        17 => 18,
        267 => 20,
        4 => 24,
        112 => 28,
        109 | 232 => 32,
        145 => 41,
        1113 => 42,
        258 => 138,
        _ => 22,
    }
}

#[cfg(windows)]
pub(crate) fn windows_wsa_error(code: i32) -> PalError {
    let strerror = windows_message(code as u32);
    PalError::new(
        kind_from_errno(code),
        Some(code),
        Some(code),
        strerror.clone(),
        format!("[WinError {code}] {strerror}"),
    )
}

#[cfg(windows)]
pub(crate) fn windows_gai_error(code: i32) -> PalError {
    let strerror = "getaddrinfo failed";
    PalError::new(
        PalErrorKind::Io,
        Some(code),
        None,
        strerror,
        format!("[Errno {code}] {strerror}"),
    )
}

#[cfg(windows)]
pub(crate) fn windows_message(code: u32) -> String {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn FormatMessageW(
            flags: u32,
            source: *const c_void,
            message_id: u32,
            language_id: u32,
            buffer: *mut u16,
            size: u32,
            arguments: *const *const i8,
        ) -> u32;
    }

    let mut buffer = [0u16; 2048];
    // SAFETY: buffer 是可寫 UTF-16 陣列；來源為系統訊息表，arguments 為 NULL。
    let length = unsafe {
        FormatMessageW(
            0x1000 | 0x0200,
            std::ptr::null(),
            code,
            0,
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            std::ptr::null(),
        )
    } as usize;
    let mut message = if length == 0 {
        format!("Unknown error {code}")
    } else {
        String::from_utf16_lossy(&buffer[..length])
    };
    while message.ends_with(char::is_whitespace) || message.ends_with('.') {
        message.pop();
    }
    message
}

#[cfg(all(test, windows))]
mod windows_mapping_review_tests {
    use super::*;

    #[test]
    fn maps_win32_errors_with_python_errno_values() {
        assert_eq!(windows_win32_errno(267), 20);
        assert_eq!(windows_win32_errno(123), 22);
        assert_eq!(windows_win32_errno(53), 2);
        assert_eq!(windows_win32_errno(0x8007_0002), 2);
    }

    #[test]
    fn maps_crt_file_errors_with_ucrt_errno_values() {
        assert_eq!(windows_crt_errno(123), 22);
        assert_eq!(windows_crt_errno(53), 2);
        assert_eq!(windows_crt_errno(267), 22);
        assert_eq!(windows_crt_errno(35), 13);
        assert_eq!(windows_crt_errno(193), 8);
        assert_eq!(windows_crt_errno(9999), 22);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PalErrorKind {
    NotFound,
    PermissionDenied,
    AccessDenied,
    Busy,
    WouldBlock,
    TimedOut,
    Cancelled,
    Interrupted,
    InvalidInput,
    Unsupported,
    BrokenPipe,
    ConnectionRefused,
    AddrInUse,
    Eof,
    Io,
}

/// [`SysEnv::run`]／`run_merged` 逾時時 `CmdOutput.stderr` 的固定標記（呼叫端據此辨識逾時，非 RPC 錯誤碼）。
pub const RUN_TIMEOUT_STDERR: &str = "TIMEOUT";

pub trait SysEnv: Send + Sync {
    fn var(&self, k: &str) -> Option<String>;
    /// 以 `std::env::vars_os()` 實作再 lossy 轉換；不得用 `std::env::vars()`（遇非 UTF-8 會 panic）。
    fn vars(&self) -> Vec<(String, String)>;
    /// SC-09：POSIX `"/etc/serialwrap"`；Windows `"%ProgramData%\serialwrap"`（ProgramData 缺時 `"C:\ProgramData\serialwrap"`）。
    /// CLI 不得自行判斷平台。
    fn system_config_dir(&self) -> String;
    /// `SYSTEM_CONFIG_PATH`：明確測試覆寫原樣優先（包含空字串），否則為 `system_config_dir()/config.yaml`。
    fn system_config_path(&self) -> String {
        if let Some(path) = self.var(
            TEST_SYSTEM_CONFIG_PATH_OVERRIDE
                .to_str()
                .expect("C 字串常值必為有效 UTF-8"),
        ) {
            return path;
        }
        let mut path = PathBuf::from(self.system_config_dir());
        path.push("config.yaml");
        path.to_string_lossy().into_owned()
    }
    fn current_user_home(&self) -> Option<String>;
    fn user_home(&self, user: &str) -> Option<String>;
    fn current_exe(&self) -> PalResult<PathBuf>;
    fn realpath(&self, p: &Path) -> PalResult<PathBuf>;
    /// 查 stdout fd；不讀 `COLUMNS`。
    fn terminal_columns(&self) -> Option<u16>;
    fn stdout_is_terminal(&self) -> bool;
    /// `= Python errno.errorcode.get(code)`。
    fn errno_name(&self, code: i32) -> Option<&'static str>;
    fn pid(&self) -> u32;
    /// P7 Task 2：daemon 端 `os.path`（`posixpath`／`ntpath`）方言，供 `os.path.expanduser` 等承接選擇；
    /// 預設 POSIX，Windows 原生實作覆寫。
    fn path_flavor(&self) -> crate::PalPathFlavor {
        crate::PalPathFlavor::Posix
    }

    /// 子行程執行（等同 Python `subprocess.run(capture_output=True, text=True)`）。逾時回 `rc=-1`、`stderr="TIMEOUT"`。
    fn run(&self, argv: &[String], timeout: Option<Duration>) -> PalResult<CmdOutput>;
    /// 子行程合併 stdout／stderr。原生 POSIX／Windows 及正式假環境保留寫入順序；預設替身依 stdout、stderr 串接。
    fn run_merged(&self, argv: &[String], timeout: Option<Duration>) -> PalResult<CmdOutput> {
        let mut output = self.run(argv, timeout)?;
        output.stdout.push_str(&output.stderr);
        output.stderr.clear();
        Ok(output)
    }
    /// 暫時攔截 Ctrl+C，讓呼叫端在清理資源後以 130 結束。
    fn interrupt_scope(&self) -> PalResult<Box<dyn InterruptScope>> {
        Ok(Box::new(NoInterruptScope))
    }
    /// 原始 bytes 版本：不解碼、不做換行轉換；`env=Some(..)` 時取代子行程環境。
    fn run_raw(
        &self,
        argv: &[String],
        env: Option<&[(OsString, OsString)]>,
        timeout: Option<Duration>,
    ) -> PalResult<CmdOutputRaw>;
    /// `shutil.which` 語意；回第一個可執行的完整路徑。
    fn which(&self, name: &str) -> Option<PathBuf>;
    /// 07 §4.2 演算法：依 PATH 順序列出所有候選、去重、略過空目錄字串。
    fn which_all(&self, name: &str) -> Vec<PathBuf>;
    /// `/run/systemd/system` 為目錄；Windows 恆 false。
    fn has_systemd(&self) -> bool;
    /// `uname().release` 含 `microsoft`（小寫比對）；Windows 恆 false。
    fn is_wsl(&self) -> bool;
    /// POSIX：`getgrnam(g).gr_gid ∈ getgroups() ∪ {getegid()}`；Windows 恆 false。
    fn user_in_group(&self, g: &str) -> bool;
    /// POSIX：`$USER` 非空優先，否則 `getpwuid(geteuid()).pw_name`；Windows：Token → `"DOMAIN\\name"`。
    fn user_identity(&self) -> String;
    /// Windows：`%LOCALAPPDATA%`（非空）否則 `%USERPROFILE%\AppData\Local`；POSIX 為 `None`。
    fn local_appdata(&self) -> Option<PathBuf>;
}

pub trait InterruptScope: Send + Sync {
    fn interrupted(&self) -> bool;
}

struct NoInterruptScope;

impl InterruptScope for NoInterruptScope {
    fn interrupted(&self) -> bool {
        false
    }
}

/// `SysEnv::run` 的結果；`stdout`／`stderr` 已依 Python text mode（strict、universal newlines）解碼。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdOutput {
    pub rc: i32,
    pub stdout: String,
    pub stderr: String,
}

/// `SysEnv::run_raw` 的結果；原始 bytes。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdOutputRaw {
    pub rc: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

/// 雜湊快取的檔案身分；時間採奈秒，任一欄位改變都失效。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DigestStamp {
    pub device: u64,
    pub inode: u64,
    pub size: u64,
    pub mtime_ns: i128,
    pub ctime_ns: i128,
}

pub trait FsRead: Send + Sync {
    /// profile catalog 的載入來源時間戳；記憶體替身預設為固定零值。
    fn modified_ns(&self, _p: &Path) -> PalResult<i128> { Ok(0) }
    /// 不具備完整身分的替身或檔案系統回 None，安全地重新讀取，不能以缺欄位快取。
    fn digest_stamp(&self, _p: &Path) -> Option<DigestStamp> { None }

    /// 內容與讀前、讀後身分來自同一 handle；無此保證的實作不得回傳可快取身分。
    fn read_stamped(&self, p: &Path, stamp: &mut Option<DigestStamp>) -> PalResult<Vec<u8>> {
        *stamp = None;
        self.read(p)
    }

    /// open()+read；Windows 錯誤以 CRT errno 風格（_dosmaperr＋CRT strerror）。
    fn read(&self, p: &Path) -> PalResult<Vec<u8>>;
    /// `os.path.exists`。
    fn exists(&self, p: &Path) -> bool;
    /// `os.path.isdir`。
    fn is_dir(&self, p: &Path) -> bool;
    /// 判斷路徑本身是否為一般檔案，不跟隨 symlink。
    fn is_file(&self, p: &Path) -> bool;
    /// `os.listdir`；Windows 錯誤為 WinError 風格。
    fn list_dir(&self, p: &Path) -> PalResult<Vec<String>>;
}

pub trait Clock: Send + Sync {
    /// C5 測試觀察等待參數；正式版不含此入口。
    #[cfg(feature = "test-fakes")]
    fn observe_idle_wait(&self, _name: &'static str, _timeout: Option<Duration>) {}

    /// 時鐘離散前進的廣播通知；先訂閱、再檢查期限，避免檢查與等待之間漏喚醒。
    /// 正式與固定時鐘回永不就緒的 receiver；可前進的替身每次 advance 都通知所有訂閱者（可合併未消費通知）。
    /// 不提供預設值，避免包裝假時鐘遺漏轉送而靜默變成不會通知的時鐘。
    fn subscribe_changes(&self) -> crate::clock::ClockChanges;
    fn mono_ns(&self) -> u64;
    fn sleep(&self, d: Duration);
    /// 等到單調時鐘期限或取消；回 `true` 表示期限已到，`false` 表示取消。
    /// 預設實作使用真實經過時間，需支援可控時間的替身應覆寫此方法。
    fn wait_until_or_cancel(
        &self,
        deadline_ns: u64,
        cancel: &crossbeam_channel::Receiver<()>,
    ) -> bool {
        let changed = self.subscribe_changes();
        loop {
            let now = self.mono_ns();
            if now >= deadline_ns {
                return true;
            }

            let remaining = Duration::from_nanos(deadline_ns - now);
            crossbeam_channel::select! {
                recv(cancel) -> _ => return false,
                recv(changed) -> _ => {},
                recv(crossbeam_channel::after(remaining)) -> _ => {}
            }
        }
    }
    /// 測試決定性（二）：此時鐘範圍內的靜止判定追蹤器（只在 test-fakes 存在；正式時鐘與未覆寫者為 `None`）。
    #[cfg(feature = "test-fakes")]
    fn settle_tracker(&self) -> Option<std::sync::Arc<crate::fakes::settle::SettleTracker>> {
        None
    }
    /// Unix wall clock（微秒，Task 0c）。無預設實作：每個 `impl Clock` 必須明確覆寫，漏實作即編譯失敗（P5 Task 0 雙審修正）。
    fn wall_unix_us(&self) -> i64;
    /// 本地 UTC offset（秒，Task 0c）；呼叫端應與 `wall_unix_us()` 在同一時刻取值。
    /// 無預設實作，漏實作即編譯失敗。
    fn local_utc_offset_s(&self) -> i32;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndpointSpec {
    Unix(OsString),
    Tcp { host: String, port: u16 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SockTimeout {
    /// 整體上限（Python `settimeout(d)`）。
    Blocking(Duration),
    /// Python `settimeout(0)` 非阻塞語意（Q-10）。
    NonBlocking,
}

pub trait RpcConnector: Send + Sync {
    fn af_unix_available(&self) -> bool;
    fn connect(&self, ep: &EndpointSpec, t: SockTimeout) -> PalResult<Box<dyn RpcStream>>;
    /// 只做 getaddrinfo（Q-10：TCP 位址解析早於 timeout 驗證）；失敗的 PalError 與 connect 內的 gaierror 相同。
    fn resolve_tcp(&self, host: &str, port: u16) -> PalResult<()>;
}

pub trait RpcStream: Send {
    /// 核心提供的本機 Unix 對端 PID；TCP、無法驗證或替身預設皆不宣稱本機身分。
    fn local_peer_pid(&self) -> Option<u32> { None }
    /// sendall；`Blocking(d)` 為整體上限。
    fn send_all(&mut self, data: &[u8]) -> PalResult<()>;
    /// 每次呼叫各自套 timeout；0 = EOF。
    fn recv(&mut self, buf: &mut [u8]) -> PalResult<usize>;
}

/// 子行程控制句柄（P4-T4）。
#[derive(Debug, Clone)]
pub struct ChildHandle {
    pub pid: u32,
    pub(crate) exit_code: std::sync::Arc<std::sync::Mutex<Option<i64>>>,
    #[cfg(windows)]
    pub(crate) native: Option<std::sync::Arc<std::os::windows::io::OwnedHandle>>,
}

impl ChildHandle {
    /// 建立跨平台子行程句柄；實際 spawn 由 `ProcessCtl` 負責。
    pub fn new(pid: u32) -> Self {
        Self {
            pid,
            exit_code: std::sync::Arc::new(std::sync::Mutex::new(None)),
            #[cfg(windows)]
            native: None,
        }
    }
}

pub trait ProcessCtl: Send + Sync {
    /// 成功時不返回：POSIX execve 取代行程；Windows 等子行程結束後 `std::process::exit(child_code)`。只在失敗時返回錯誤。
    fn exec_or_wait(&self, argv: &[OsString], env_add: &[(String, String)]) -> PalError;

    /// 以指定平台選項執行前景程序；POSIX 預設忽略選項並沿用 execve。
    fn exec_or_wait_opts(
        &self,
        argv: &[OsString],
        env_add: &[(String, String)],
        _opts: crate::process::ExecOpts,
    ) -> PalError {
        self.exec_or_wait(argv, env_add)
    }

    // ── P4-T4：ProcessCtl（spawn／poll／foreground）──

    /// 同 [`ProcessCtl::spawn_daemon_in`]，工作目錄沿用呼叫端。
    fn spawn_daemon(
        &self,
        argv: &[String],
        env: &[(OsString, OsString)],
        detached: bool,
    ) -> PalResult<ChildHandle> {
        self.spawn_daemon_in(argv, env, detached, None)
    }

    /// 啟動常駐 daemon（POSIX setsid；Windows DETACHED_PROCESS）。
    ///
    /// `detached` 時三個標準串流都接到空裝置，且不把呼叫端的其他 fd／handle 傳給 daemon；
    /// `cwd` 為 daemon 的工作目錄，`None` 沿用呼叫端。
    fn spawn_daemon_in(
        &self,
        _argv: &[String],
        _env: &[(OsString, OsString)],
        _detached: bool,
        _cwd: Option<&std::path::Path>,
    ) -> PalResult<ChildHandle> {
        Err(PalError::plain(
            PalErrorKind::Unsupported,
            "不支援啟動子行程",
        ))
    }

    /// 輪詢子行程狀態（非阻塞）。
    fn poll(&self, _c: &ChildHandle) -> Option<i64> {
        None
    }

    /// 前景同步呼叫子行程（等同 Python subprocess.call）。
    fn call_foreground(&self, _argv: &[String], _env: &[(OsString, OsString)]) -> PalResult<i64> {
        Err(PalError::plain(
            PalErrorKind::Unsupported,
            "不支援前景子行程呼叫",
        ))
    }

    // ── P4-T19：提權啟動（SC-36）──

    /// Windows：`ShellExecuteExW(lpVerb="runas", SEE_MASK_NOCLOSEPROCESS)` 啟動 `exe` 並等待結束；
    /// 使用者拒絕 UAC 回 `ElevatedOutcome::Declined`。POSIX：`Err(kind=Unsupported)`。
    fn spawn_elevated(&self, _exe: &Path, _args: &[String]) -> PalResult<ElevatedOutcome> {
        Err(PalError::plain(PalErrorKind::Unsupported, "不支援提權啟動"))
    }

}

// ---- P5-T5 裝置來源型別（arch §4.3；計畫 Task 0 介面骨架的 TDD 紅燈 stub）----

/// 單一裝置的識別資訊（arch §4.3）：`by_id` 為掃描到的路徑（Windows 為 `COMx`），`real_path` 為解析後實體路徑。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// SC-41：僅 Windows 列舉能解析時提供；非 USB 與非 Windows 為 None。
    pub usb: Option<crate::device_source::windows_usb::UsbIdentity>,
    pub by_id: String,
    pub real_path: String,
    /// 同一次掃描中解析到同一個實體路徑、因去重而略過的其他連結（掃描順序；rulings v053 Y12，BC-34）。POSIX 掃描器
    /// 先掃 by-id 再掃 by-path，保留第一個、其餘列在這裡；Windows 沒有別名，恆為空清單。
    pub aliases: Vec<String>,
}

impl DeviceInfo {
    /// 沒有別名的裝置資訊。
    pub fn new(by_id: impl Into<String>, real_path: impl Into<String>) -> DeviceInfo {
        DeviceInfo {
            by_id: by_id.into(),
            real_path: real_path.into(),
            aliases: Vec::new(),
            usb: None,
        }
    }
}

/// 裝置選擇條件（arch §4.3）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSelection {
    pub by_id_dir: PathBuf,
    pub by_path_dir: PathBuf,
    pub exclude_coms: Vec<String>,
    pub exclude_usb: Vec<crate::device_source::windows_usb::UsbExclusion>,
    /// SC-19（OD-11）：存在時只保留清單內的 by_id。
    pub test_allowlist: Option<Vec<String>>,
}

/// 裝置來源（arch §4.3）：保留列舉順序。
pub trait DeviceSource: Send {
    /// J10：只有原生 Linux 目錄來源提供監看路徑；Windows 與替身沿用輪詢。
    fn watch_dirs(&self) -> Option<Vec<std::path::PathBuf>> { None }

    fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>>;
}

/// DeviceWatcher 送出的事件（arch §4.3）。
#[derive(Debug)]
pub enum WatcherEvent {
    Delta {
        added: Vec<DeviceInfo>,
        removed: Vec<DeviceInfo>,
        snapshot: Vec<(String, DeviceInfo)>,
        /// `Some` 時 watcher 只有在 consumer 確認後才提交快照；`false`／丟棄代表下輪重送。
        ack: Option<crossbeam_channel::Sender<bool>>,
    },
    Tick,
    ScanFailed(PalError),
}

// ---------------------------------------------------------------------------
// Slice 2.1 骨架（P5 Task 1 測試替身所需；arch §4.2、§4.5）。
// 僅宣告型別與簽章；SerialBackend／WalFs 的真實實作與 OS 語意由 Task 2／6 交付。
// ---------------------------------------------------------------------------

impl PalError {
    /// 由 POSIX errno 與 Python `str(OSError)` 建立錯誤（替身與 PAL 實作共用）。
    pub fn io(code: i32, py_message: &str) -> PalError {
        PalError::new(kind_from_errno(code), Some(code), None, py_message, py_message)
    }
}

/// 序列埠裝置路徑（POSIX：realpath；Windows：`\\.\COMn`）。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DevicePath(pub String);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Parity {
    None,
    Even,
    Odd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowControl {
    None,
    RtsCts,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SerialConfig {
    pub baud: u32,
    pub data_bits: u8,
    pub parity: Parity,
    pub stop_bits: u8,
    pub flow: FlowControl,
    /// POSIX backend 忽略（UIO-12.1-e）。
    pub xonxoff: bool,
}

impl SerialConfig {
    /// 由 UartProfile 欄位建立。骨架對應表（parity `N`／`E`／`O`，flow `rtscts`）待 Task 2 依 config 語意確認。
    pub fn from_uart_profile(
        baud: u32,
        data_bits: u8,
        parity: &str,
        stop_bits: u8,
        flow_control: &str,
        xonxoff: bool,
    ) -> SerialConfig {
        let parity = match parity.to_ascii_uppercase().as_str() {
            "E" => Parity::Even,
            "O" => Parity::Odd,
            _ => Parity::None,
        };
        let flow = if flow_control.eq_ignore_ascii_case("rtscts") {
            FlowControl::RtsCts
        } else {
            FlowControl::None
        };
        SerialConfig {
            baud,
            data_bits,
            parity,
            stop_bits,
            flow,
            xonxoff,
        }
    }
}

/// 獨占開啟失敗時的持有者診斷（arch §4.2）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HolderReport {
    pub pids: Vec<u32>,
    pub holder_unknown: bool,
    pub status: HolderScanStatus,
}

#[derive(Debug)]
pub enum OpenError {
    /// POSIX EWOULDBLOCK(flock)、open EBUSY(TIOCEXCL)，或鎖後重掃識別到外部 holder。
    Held(HolderReport),
    /// Windows ERROR_ACCESS_DENIED：不推斷 holder，holder_unknown=true。
    AccessDenied {
        os: PalError,
        holder: HolderReport,
    },
    NotFound(PalError),
    Other(PalError),
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReadOutcome {
    Data(usize),
    Eof,
    Woken,
    TimedOut,
}

/// 序列埠讀取失敗階段；等待失敗與真正讀取失敗對外映射為不同 reason。
#[derive(Debug, Clone, PartialEq)]
pub enum ReadError {
    Wait(PalError),
    Read(PalError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TxOutcome {
    NotSubmitted,
    Completed(usize),
    /// `confirmed` 為結果不明前 OS 已確認的前綴；未知尾段長度為 requested - confirmed。
    Unknown {
        confirmed: usize,
    },
}

/// `Completed(n<len)` 加 `error` 表示部分完成後失敗。
#[derive(Debug, Clone)]
pub struct TxResult {
    pub outcome: TxOutcome,
    pub error: Option<PalError>,
}

pub trait IoWaker: Send + Sync {
    fn wake(&self);
}

/// 取消旗標與喚醒器的組合（arch §4.2）。`cancel` 設旗標並喚醒阻塞中的 I/O。
#[derive(Clone)]
pub struct CancelToken {
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
    waker: std::sync::Arc<dyn IoWaker>,
}

impl CancelToken {
    pub fn new(waker: std::sync::Arc<dyn IoWaker>) -> CancelToken {
        CancelToken {
            flag: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            waker,
        }
    }

    pub fn cancel(&self) {
        self.flag.store(true, std::sync::atomic::Ordering::SeqCst);
        self.waker.wake();
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// `close` 的實作端（各後端與替身各自實作）。
pub trait CloseImpl: Send {
    /// 回報底層 serial handle 是否仍有效；不以 EOF 或讀取錯誤推斷 handle 已關閉。
    fn is_alive(&self) -> bool;
    /// 對仍開啟的 handle 重新套用 UART 設定（Python bridge 啟動時對預開 port 的 `port.configure(profile)`；
    /// 動態 session 的 PROBE 與正式 bridge 共用同一預開 handle，#51）。未支援的後端回 `Unsupported`。
    fn configure(&self, _cfg: &SerialConfig) -> PalResult<()> {
        Err(PalError::plain(
            PalErrorKind::Unsupported,
            "configure 於此後端未支援",
        ))
    }
    fn close(self: Box<Self>) -> CloseReceipt;
}

/// 只能在 reader 與 writer 都交回後呼叫（型別保證不雙重關閉、不在 I/O 未收斂時關閉）。
pub struct CloseToken {
    inner: Box<dyn CloseImpl>,
}

impl CloseToken {
    pub fn new(inner: Box<dyn CloseImpl>) -> CloseToken {
        CloseToken { inner }
    }

    pub fn is_alive(&self) -> bool {
        self.inner.is_alive()
    }

    /// 見 [`CloseImpl::configure`]。
    pub fn configure(&self, cfg: &SerialConfig) -> PalResult<()> {
        self.inner.configure(cfg)
    }

    pub fn close(self, r: Box<dyn SerialReader>, w: Box<dyn SerialWriter>) -> CloseReceipt {
        drop(r);
        drop(w);
        self.inner.close()
    }
}

/// `excl_cleared`：POSIX 關 fd 前 TIOCNXCL 是否成功（arch §4.2，R0-F3）；Windows／fake 恆等於 `closed`。
#[derive(Debug, Clone)]
pub struct CloseReceipt {
    pub closed: bool,
    pub excl_cleared: bool,
    pub error: Option<PalError>,
}

pub trait SerialBackend: Send + Sync {
    /// 以獨占方式開啟並完成設定（arch §4.2）。
    fn open_exclusive(
        &self,
        dev: &DevicePath,
        cfg: &SerialConfig,
    ) -> Result<Box<dyn SerialHandle>, OpenError>;
    /// 分享退避可觀察作業取消；一般後端仍沿用單次 open 的既有語意。
    fn open_exclusive_cancellable(
        &self, dev: &DevicePath, cfg: &SerialConfig, _cancelled: &dyn Fn() -> bool,
    ) -> Result<Box<dyn SerialHandle>, OpenError> {
        self.open_exclusive(dev, cfg)
    }

}

pub trait SerialHandle: Send {
    fn split(
        self: Box<Self>,
    ) -> (
        Box<dyn SerialReader>,
        Box<dyn SerialWriter>,
        std::sync::Arc<dyn IoWaker>,
        CloseToken,
    );
    fn set_baud(&self, baud: u32) -> PalResult<()>;
    /// arch §4.2：`/dev/ttyMCU`（2.4）專用；委派 `line_control()`。
    fn mirror_termios_from(
        &self,
        pty: &crate::console_pty::PtySlaveRef,
        fallback_baud: Option<u32>,
    ) -> PalResult<()> {
        self.line_control().mirror_termios_from(pty, fallback_baud)
    }
    /// 序列線控制（split 前取得；split 後仍可持有並調整速率）。預設為全部 `Unsupported` 的實作。
    fn line_control(&self) -> std::sync::Arc<dyn SerialLineControl> {
        std::sync::Arc::new(UnsupportedLineControl)
    }
    fn is_alive(&self) -> bool;
}

/// 序列線控制（arch §4.2；`/dev/ttyMCU` 的 baud 鏡射）。可在 `split` 之後繼續持有。
pub trait SerialLineControl: Send + Sync {
    /// 未列於 POSIX_BAUD_MAP 的 baud → `Ok(())` no-op。
    fn set_baud(&self, baud: u32) -> PalResult<()>;
    /// 把 PTY slave 的速率鏡射到實體 UART：任一方向讀到 B0 視為「未設」→ 走 `fallback_baud`；
    /// **絕不把 B0 寫到實體 UART**（B0 會拉低 DTR，可能重置 MCU）。
    fn mirror_termios_from(&self, pty: &PtySlaveRef, fallback_baud: Option<u32>) -> PalResult<()>;
}

/// `SerialHandle::line_control` 的預設實作：全部 `Unsupported`。
pub struct UnsupportedLineControl;

impl SerialLineControl for UnsupportedLineControl {
    fn set_baud(&self, _baud: u32) -> PalResult<()> {
        Err(PalError::plain(PalErrorKind::Unsupported, "set_baud 於此後端不支援（line_control）"))
    }
    fn mirror_termios_from(&self, _pty: &PtySlaveRef, _fallback_baud: Option<u32>) -> PalResult<()> {
        Err(PalError::plain(PalErrorKind::Unsupported, "mirror_termios_from 於此後端不支援（line_control）"))
    }
}

/// `mirror_termios_from` 的決策結果（純函式，POSIX 與替身共用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MirrorPlan {
    /// 把這兩個（皆非 B0 的）速率代碼寫入實體 UART。
    SetSpeeds { ispeed: u32, ospeed: u32 },
    /// 走 fallback：`set_baud(baud)`，失敗忽略。
    FallbackBaud(u32),
    /// 什麼都不做。
    Ignore,
}

/// 依 slave 速率讀取結果與 fallback 決定動作：任一方向 B0、或讀取失敗 → fallback（無 fallback 則忽略）。
pub fn plan_mirror(slave: &PalResult<TermSpeed>, fallback_baud: Option<u32>) -> MirrorPlan {
    match slave {
        Ok(s) if s.ispeed != 0 && s.ospeed != 0 => MirrorPlan::SetSpeeds { ispeed: s.ispeed, ospeed: s.ospeed },
        _ => match fallback_baud {
            Some(b) => MirrorPlan::FallbackBaud(b),
            None => MirrorPlan::Ignore,
        },
    }
}

/// 獨占診斷（arch §4.2）：只供診斷、不是鎖。POSIX 掃 `/proc/*/fd`；Windows 回 `holder_unknown:true`、`status:Unsupported`。
pub trait UartExclusive: Send + Sync {
    fn probe_holders(&self, real_path: &str) -> HolderReport;
}

pub trait SerialReader: Send {
    /// 逾時以 `None` 表示無限等待；被 waker 喚醒回 `Woken`。
    /// Windows COM 無資料時先以 WaitCommEvent 等待可讀或取消，再沿既有 COMMTIMEOUTS 讀取資料。
    fn read(
        &mut self,
        buf: &mut [u8],
        timeout: Option<Duration>,
    ) -> Result<ReadOutcome, ReadError>;

    /// 有限期限的 `read` 逾時時是否不取消任何在途 I/O，可以每十幾毫秒使用一次（C9 低速接收合併）。
    /// 預設否：Windows 的逾時要取消重疊讀取，維持原本逐段處理。
    fn supports_short_wait(&self) -> bool {
        false
    }
}

/// OS 提交的序列化點（arch §4.2，R0-F1）。`submit` 被撤銷時不得呼叫 `os_submit`。
pub trait SubmitGate {
    fn submit(
        &self,
        os_submit: &mut dyn FnMut() -> SubmitStep,
    ) -> Result<SubmitStep, SubmitRevoked>;
}

#[derive(Debug, Clone)]
pub enum SubmitStep {
    /// POSIX write(2)=n>0 或 Windows 同步完成。
    Accepted(usize),
    /// Windows ERROR_IO_PENDING：已交 OS。
    Pending,
    /// EAGAIN：未交 OS。
    WouldBlock,
    /// 0 byte 交 OS。
    Failed(PalError),
}

/// 原因由 gate 實作自行保存（PAL 不依賴 sw-core 的 FenceReject）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubmitRevoked;

/// 直接呼叫 `os_submit`；只供 PAL conformance 與 PAL 單元測試。
pub struct AlwaysOpen;

impl SubmitGate for AlwaysOpen {
    fn submit(
        &self,
        os_submit: &mut dyn FnMut() -> SubmitStep,
    ) -> Result<SubmitStep, SubmitRevoked> {
        Ok(os_submit())
    }
}

pub trait SerialWriter: Send {
    /// 回傳值必須能區分「從未提交 OS」「OS 確認 n bytes」「結果不明」（BC-03）。
    fn write_gated(&mut self, data: &[u8], cancel: &CancelToken, gate: &dyn SubmitGate) -> TxResult;

    /// = `write_gated(data, cancel, &AlwaysOpen)`。
    fn write(&mut self, data: &[u8], cancel: &CancelToken) -> TxResult {
        self.write_gated(data, cancel, &AlwaysOpen)
    }
}

/// WAL 檔案系統（arch §4.5）。
pub trait WalFs: Send + Sync {
    /// 開啟常駐寫入 handle。POSIX：`O_WRONLY|O_APPEND|O_CREAT|O_NOFOLLOW|O_CLOEXEC`；Windows：share-delete 常駐 handle。
    /// 新建檔在建立當下即為 POSIX `0600`／Windows 受保護的擁有者限定 DACL；既有檔於開檔時就地收緊；
    /// 本方法吞掉收緊失敗的原因，需要原因時用 [`WalFs::open_append_private`]（issue 444，BC-49）。
    fn open_append(&self, path: &Path) -> PalResult<Box<dyn WalFile>>;
    /// 同 [`WalFs::open_append`]，另回報「收緊權限失敗」的原因（`WalOpened::tighten_error`）：收緊失敗不得停止
    /// 記錄，由呼叫端決定如何告警。預設實作委派 `open_append`、不回報收緊失敗（供不具備權限概念的替身使用）。
    fn open_append_private(&self, path: &Path) -> PalResult<WalOpened> {
        Ok(WalOpened {
            file: self.open_append(path)?,
            tighten_error: None,
        })
    }
    /// `None` = 路徑不存在；Windows classic DeletePending 的 `ERROR_ACCESS_DENIED` 以 `(0, 0)` identity 哨兵回報。
    fn path_identity(&self, path: &Path) -> PalResult<Option<FileIdentity>>;
    fn size(&self, path: &Path) -> PalResult<Option<u64>>;
    fn tail_needs_termination(&self, path: &Path) -> PalResult<bool>;
    /// 讀取整檔（Task 0 修訂 arch §4.5；Task 7 讀取 API 使用）。`None` = 路徑不存在。
    fn read_all(&self, path: &Path) -> PalResult<Option<Vec<u8>>>;
    /// 以唯讀 handle 開檔，供帶位移的分塊讀取（issue 272）。`None` = 路徑不存在；其餘開檔錯誤與
    /// [`WalFs::read_all`] 相同。POSIX：`O_RDONLY|O_CLOEXEC`，目錄回 `EISDIR`；Windows：`GENERIC_READ` 並分享
    /// 讀、寫、刪除，不妨礙常駐寫入 handle、輪替改名與外部刪檔。
    fn open_read(&self, path: &Path) -> PalResult<Option<Box<dyn WalReadFile>>>;
    /// DF-03：優先原子 no-replace；不支援時降級；同名加 `.1` `.2` …。
    fn rename_noreplace_or_suffix(&self, from: &Path, base_to: &Path) -> PalResult<PathBuf>;
    fn sync_dir(&self, dir: &Path) -> PalResult<()>;
    fn ensure_dir(&self, dir: &Path) -> PalResult<()>;
    /// `os.access(W_OK|X_OK)` 等價。
    fn dir_writable(&self, dir: &Path) -> bool;
}

/// [`WalFs::open_append_private`] 的結果：可寫 handle，加上收緊權限失敗的原因（成功為 `None`）。
pub struct WalOpened {
    pub file: Box<dyn WalFile>,
    pub tighten_error: Option<PalError>,
}

pub trait WalFile: Send {
    /// 失敗時必須回報失敗前 OS 已確認寫出的長度 `sent`（R2-F3）。
    fn write_all_flush(&mut self, bytes: &[u8]) -> Result<(), WalWriteError>;
    fn sync(&mut self) -> PalResult<()>;
    fn identity(&self) -> PalResult<FileIdentity>;
    /// POSIX `st_nlink==0`；Windows `DeletePending`。
    fn unlinked(&self) -> PalResult<bool>;
    fn close(self: Box<Self>) -> PalResult<()>;
}

/// WAL 唯讀 handle（issue 272）。一次查詢只開一次檔：長度、身分與內容都取自同一個檔案，
/// 查詢途中即使輪替或被外部替換，也不會把兩個檔案接在一起讀。
pub trait WalReadFile: Send {
    /// 與 [`WalFile::identity`] 同一套身分（POSIX `(st_dev, st_ino)`；Windows FileIdInfo）。
    fn identity(&self) -> PalResult<FileIdentity>;
    /// 呼叫當下的檔案長度。
    fn len(&self) -> PalResult<u64>;
    /// 由 `offset` 讀入 `buf`，回傳讀到的 bytes；`0` = 已到檔尾。不移動其他 handle 的位置。
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> PalResult<usize>;
}

#[derive(PartialEq, Eq, Clone, Debug)]
pub struct FileIdentity(pub u128, pub u128);

/// WAL／mirror 寫入錯誤：`sent` 為失敗前已交 OS 且確認的 bytes。
#[derive(Debug, Clone)]
pub struct WalWriteError {
    pub sent: usize,
    pub error: PalError,
}

// ---------------------------------------------------------------------------
// ConsoleTransportFactory（arch §4.7）：完整宣告位於 `crate::console_pty`，此處再匯出以保留既有路徑。
// ---------------------------------------------------------------------------

pub use crate::console_pty::{
    ConsoleIo, ConsoleListener, ConsoleTransportFactory, ConsoleWriteHalf, KeepAlive, PtyPair, PtySlaveRef, Readiness,
    TermSpeed,
};
// P7 Task 0（08）：event handler 產生器、USB busid 解析與 append 檔案，此處再匯出。
pub use crate::device_source::UsbTopology;
pub use crate::fs_ops::AppendFile;
pub use crate::process::{HandlerAbort, HandlerOutcome, HandlerSpawner, HandlerSpec};
// 實例鎖型別（arch §4.4）：實際定義於 `crate::lock`，此處再匯出，使 `use sw_pal::*` 可直接取得（Task 4 測試與 Task 19 使用）。
pub use crate::lock::{InstanceLockError, InstanceLockFactory, InstanceLockGuard};

// ---------------------------------------------------------------------------
// Slice 2.1 介面（arch §4.4、§4.6、§4.9；Task 0 Produces）。實作由 Task 2／4／17 交付。
// ---------------------------------------------------------------------------

/// daemon 停止訊號等待（arch §4.9）。`install` 必須在 main 第一個動作、建立任何 thread 之前呼叫；重複呼叫回 `Ok(())`。
pub trait SignalWait: Send + Sync {
    fn install(&self) -> PalResult<()>;
    /// 等待 OS 停止訊號或 `extra` 通知；`extra` sender 全數 drop 也視為停止。
    /// Windows `CTRL_CLOSE_EVENT` handler 只排入通知並立即返回，console 關閉時的有序清理盡力完成。
    fn wait_stop(&self, extra: crossbeam_channel::Receiver<()>);
}

/// RPC 伺服端連線（arch §4.6；P3 `RpcStream` 維持 client 專用）。
pub trait RpcServerStream: std::io::Read + std::io::Write + Send {
    /// C5：原生後端等可讀或通知；未實作此能力的自訂串流沿用 100 ms 輪詢。
    fn read_with_wake(&mut self, buf: &mut [u8], _wake: &crate::rpc_transport::RpcWake) -> std::io::Result<usize> {
        self.set_read_timeout(Some(Duration::from_millis(100)))
            .map_err(|e| std::io::Error::other(e.py_message))?;
        self.read(buf)
    }
    fn shutdown_read(&mut self) -> PalResult<()>;
    fn set_read_timeout(&mut self, d: Option<Duration>) -> PalResult<()>;
}

/// RPC listener 建立參數（arch §4.6）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListenOptions {
    pub mode: u32,
    pub group: Option<String>,
    pub ensure_dir_mode: Option<u32>,
}

/// RPC listener 工廠（arch §4.6）。
pub trait RpcListenerFactory: Send + Sync {
    fn bind(&self, ep: &EndpointSpec, opts: &ListenOptions) -> PalResult<Box<dyn RpcListener>>;
}

/// RPC listener（arch §4.6）。
pub trait RpcListener: Send {
    /// 已持有的 TCP listener 實際端點；不探測空 port。
    fn bound_endpoint(&self) -> Option<EndpointSpec> { None }
    /// J7：只等可讀或停止；自訂記憶體 listener 預設已有可取項目。
    fn wait_ready(&mut self, _wake: &crate::rpc_transport::RpcWake) -> PalResult<bool> { Ok(true) }
    /// J7：原生後端覆寫成非阻塞 accept；舊替身維持原有接點。
    fn accept_ready(&mut self, wake: &crate::rpc_transport::RpcWake) -> PalResult<Option<Box<dyn RpcServerStream>>> {
        self.accept_with_wake(wake)
    }

    /// C5：原生後端同等等待 listener 與通知；舊自訂 listener 沿用有界等待。
    fn accept_with_wake(&mut self, _wake: &crate::rpc_transport::RpcWake) -> PalResult<Option<Box<dyn RpcServerStream>>> {
        self.accept(Duration::from_millis(50))
    }
    /// 有界等待，供 stop 檢查。
    fn accept(&mut self, timeout: Duration) -> PalResult<Option<Box<dyn RpcServerStream>>>;
    /// Unix：移除 socket 檔。
    fn close(self: Box<Self>);
}

impl PalError {
    /// 由 errno 建立錯誤（P5 Task 0 交付純建構子）：沿用同檔 `posix_errno`／`windows_crt_error` 的 strerror 與 kind 對映，
    /// `py_message` 為 `[Errno N] <strerror>`。Task 1 的替身與 Task 7 的 `py_exc_name` 依賴此實作，不得再為 stub。
    pub fn from_errno(e: i32) -> PalError {
        #[cfg(unix)]
        {
            posix_errno(e)
        }
        #[cfg(windows)]
        {
            windows_crt_error(e)
        }
    }
    /// 使用者取消（`CancelToken` 觸發的 OS 操作中止）：kind `Cancelled`，os_code 125（ECANCELED）。
    pub fn cancelled() -> PalError {
        PalError::new(
            PalErrorKind::Cancelled,
            Some(125),
            None,
            "Operation canceled",
            "[Errno 125] Operation canceled",
        )
    }
    /// 找不到目標：kind `NotFound`，os_code 2（ENOENT）；`py_message` 原樣保留（Python `str(OSError)` 格式由呼叫端給定）。
    pub fn not_found(py_message: &str) -> PalError {
        PalError::new(
            PalErrorKind::NotFound,
            Some(2),
            None,
            "No such file or directory",
            py_message,
        )
    }
    /// 參數不合法：kind `InvalidInput`，os_code 22（EINVAL）。
    pub fn invalid(msg: &str) -> PalError {
        PalError::new(PalErrorKind::InvalidInput, Some(22), None, "Invalid argument", msg)
    }
    /// Python 例外類別名（計畫 06 Task 0 對照表）：ENOENT→FileNotFoundError、EACCES/EPERM→PermissionError、
    /// EEXIST→FileExistsError、ETIMEDOUT→TimeoutError、其他→OSError。
    /// `os_code` 缺席時依 kind 補判（NotFound→FileNotFoundError、PermissionDenied／AccessDenied→PermissionError、TimedOut→TimeoutError）。
    pub fn py_exc_name(&self) -> &'static str {
        match self.os_code {
            Some(2) => "FileNotFoundError",
            Some(1) | Some(13) => "PermissionError",
            Some(17) => "FileExistsError",
            Some(110) => "TimeoutError",
            Some(_) => "OSError",
            None => match self.kind {
                PalErrorKind::NotFound => "FileNotFoundError",
                PalErrorKind::PermissionDenied | PalErrorKind::AccessDenied => "PermissionError",
                PalErrorKind::TimedOut => "TimeoutError",
                _ => "OSError",
            },
        }
    }
}

#[cfg(test)]
mod pal_error_ctor_tests {
    use super::*;

    #[test]
    fn cancelled_uses_cancelled_kind_and_ecanceled_code() {
        let e = PalError::cancelled();
        assert_eq!(e.kind, PalErrorKind::Cancelled);
        assert_eq!(e.os_code, Some(125));
        assert_eq!(e.py_exc_name(), "OSError");
    }

    #[test]
    fn not_found_keeps_py_message_and_maps_to_file_not_found() {
        let e = PalError::not_found("[Errno 2] No such file or directory");
        assert_eq!(e.kind, PalErrorKind::NotFound);
        assert_eq!(e.os_code, Some(2));
        assert_eq!(e.py_message, "[Errno 2] No such file or directory");
        assert_eq!(e.py_exc_name(), "FileNotFoundError");
    }

    #[test]
    fn invalid_uses_invalid_input_kind_and_einval_code() {
        let e = PalError::invalid("path contains NUL");
        assert_eq!(e.kind, PalErrorKind::InvalidInput);
        assert_eq!(e.os_code, Some(22));
        assert_eq!(e.py_message, "path contains NUL");
        assert_eq!(e.py_exc_name(), "OSError");
    }

    #[test]
    fn from_errno_keeps_code_and_maps_python_exception_names() {
        for (code, name) in [
            (2, "FileNotFoundError"),
            (1, "PermissionError"),
            (13, "PermissionError"),
            (17, "FileExistsError"),
            (110, "TimeoutError"),
            (5, "OSError"),
        ] {
            let e = PalError::from_errno(code);
            assert_eq!(e.os_code, Some(code), "errno {code}");
            assert!(e.py_message.starts_with(&format!("[Errno {code}] ")), "errno {code}: {}", e.py_message);
            assert_eq!(e.py_exc_name(), name, "errno {code}");
        }
    }

    #[test]
    fn timed_out_without_code_maps_to_timeout_error() {
        assert_eq!(timed_out().py_exc_name(), "TimeoutError");
    }

    #[test]
    fn trait_defaults_kind_from_errno_and_py_exc_name_fallbacks_work() {
        // 1. kind_from_errno 覆蓋所有錯誤種類分支。
        let cases = [
            (1, PalErrorKind::AccessDenied),
            (2, PalErrorKind::NotFound),
            (3, PalErrorKind::NotFound),
            (4, PalErrorKind::Interrupted),
            (5, PalErrorKind::Io),
            (9, PalErrorKind::Io),
            (11, PalErrorKind::WouldBlock),
            (13, PalErrorKind::PermissionDenied),
            (16, PalErrorKind::Busy),
            (17, PalErrorKind::Io),
            (22, PalErrorKind::InvalidInput),
            (32, PalErrorKind::BrokenPipe),
            (95, PalErrorKind::Unsupported),
            (98, PalErrorKind::AddrInUse),
            (110, PalErrorKind::TimedOut),
            (111, PalErrorKind::ConnectionRefused),
            (125, PalErrorKind::Cancelled),
            (9999, PalErrorKind::Io),
        ];
        for (code, expected) in cases {
            assert_eq!(kind_from_errno(code), expected, "errno {code}");
        }

        // 2. PalError::py_exc_name 在 os_code=None 時依 kind 補判。
        assert_eq!(
            PalError::plain(PalErrorKind::NotFound, "x").py_exc_name(),
            "FileNotFoundError"
        );
        assert_eq!(
            PalError::plain(PalErrorKind::PermissionDenied, "x").py_exc_name(),
            "PermissionError"
        );
        assert_eq!(
            PalError::plain(PalErrorKind::AccessDenied, "x").py_exc_name(),
            "PermissionError"
        );
        assert_eq!(
            PalError::plain(PalErrorKind::Io, "x").py_exc_name(),
            "OSError"
        );

        #[cfg(unix)]
        {
            let e_to = posix_io_error(std::io::Error::from_raw_os_error(libc::ETIMEDOUT));
            assert_eq!(e_to.kind, PalErrorKind::TimedOut);
            assert_eq!(e_to.py_message, "timed out");
            let e_plain = posix_io_error(std::io::Error::other("plain"));
            assert_eq!(e_plain.kind, PalErrorKind::Io);
            assert_eq!(e_plain.os_code, None);
            assert_eq!(e_plain.py_message, "plain");
        }

        // 3. SysEnv 預設方法：run_merged 與 interrupt_scope（NoInterruptScope）。
        struct MinimalEnv;
        impl SysEnv for MinimalEnv {
            fn var(&self, _key: &str) -> Option<String> { None }
            fn vars(&self) -> Vec<(String, String)> { Vec::new() }
            fn system_config_dir(&self) -> String { "/etc/serialwrap".into() }
            fn current_user_home(&self) -> Option<String> { None }
            fn user_home(&self, _user: &str) -> Option<String> { None }
            fn current_exe(&self) -> PalResult<PathBuf> { Ok(PathBuf::from("/bin/sw")) }
            fn realpath(&self, p: &Path) -> PalResult<PathBuf> { Ok(p.to_path_buf()) }
            fn terminal_columns(&self) -> Option<u16> { None }
            fn stdout_is_terminal(&self) -> bool { false }
            fn errno_name(&self, _code: i32) -> Option<&'static str> { None }
            fn pid(&self) -> u32 { 1 }
            fn run(&self, _argv: &[String], _timeout: Option<Duration>) -> PalResult<CmdOutput> {
                Ok(CmdOutput {
                    rc: 7,
                    stdout: "out-".into(),
                    stderr: "err".into(),
                })
            }
            fn run_raw(
                &self,
                _argv: &[String],
                _env: Option<&[(OsString, OsString)]>,
                _timeout: Option<Duration>,
            ) -> PalResult<CmdOutputRaw> {
                Ok(CmdOutputRaw { rc: 0, stdout: Vec::new(), stderr: Vec::new() })
            }
            fn which(&self, _name: &str) -> Option<PathBuf> { None }
            fn which_all(&self, _name: &str) -> Vec<PathBuf> { Vec::new() }
            fn has_systemd(&self) -> bool { false }
            fn is_wsl(&self) -> bool { false }
            fn user_in_group(&self, _g: &str) -> bool { false }
            fn user_identity(&self) -> String { String::new() }
            fn local_appdata(&self) -> Option<PathBuf> { None }
        }
        let merged = MinimalEnv.run_merged(&["cmd".into()], None).unwrap();
        assert_eq!(merged.rc, 7);
        assert_eq!(merged.stdout, "out-err");
        assert!(merged.stderr.is_empty());
        let scope = MinimalEnv.interrupt_scope().unwrap();
        assert!(!scope.interrupted());

        // 4. ProcessCtl 預設方法全部回 Unsupported／None。
        struct MinimalProc;
        impl ProcessCtl for MinimalProc {
            fn exec_or_wait(&self, _argv: &[OsString], _env_add: &[(String, String)]) -> PalError {
                PalError::plain(PalErrorKind::Unsupported, "stub")
            }
        }
        let handle = ChildHandle::new(42);
        assert_eq!(
            MinimalProc.spawn_daemon(&[], &[], true).unwrap_err().kind,
            PalErrorKind::Unsupported
        );
        assert_eq!(MinimalProc.poll(&handle), None);
        assert_eq!(
            MinimalProc.call_foreground(&[], &[]).unwrap_err().kind,
            PalErrorKind::Unsupported
        );
        assert_eq!(
            MinimalProc
                .spawn_elevated(Path::new("/bin/true"), &[])
                .unwrap_err()
                .kind,
            PalErrorKind::Unsupported
        );

        // 5. CloseImpl::configure 與 UnsupportedLineControl 預設回 Unsupported。
        struct MinimalClose;
        impl CloseImpl for MinimalClose {
            fn is_alive(&self) -> bool { true }
            fn close(self: Box<Self>) -> CloseReceipt {
                CloseReceipt { closed: true, excl_cleared: true, error: None }
            }
        }
        let cfg = SerialConfig::from_uart_profile(115200, 8, "N", 1, "none", false);
        assert_eq!(
            MinimalClose.configure(&cfg).unwrap_err().kind,
            PalErrorKind::Unsupported
        );
        assert_eq!(
            UnsupportedLineControl.set_baud(115200).unwrap_err().kind,
            PalErrorKind::Unsupported
        );
        let pty_ref = PtySlaveRef {
            path: "/dev/pts/0".into(),
        };
        assert_eq!(
            UnsupportedLineControl
                .mirror_termios_from(&pty_ref, Some(115200))
                .unwrap_err()
                .kind,
            PalErrorKind::Unsupported
        );
    }
}
