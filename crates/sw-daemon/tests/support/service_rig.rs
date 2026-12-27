//! P5-T18：`dispatch.rs` 的 `ServiceRig`（真 `SessionManager`＋`Service`，序列埠／WAL／state.json／行程掃描皆為替身）。
//!
//! 不起 daemon、不碰 OS：FakeSerialBackend 的 shell 假 DUT（回 `\n` → prompt、`__READY__<nonce>` → nonce＋prompt）、
//! FakeWalFs、記憶體 state.json（`RigFs`）、FakeClock、FakeProcScan。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sw_core::arbiter::CommandRegistry;
use sw_core::session_manager::{ManagerDeps, PersistObserver, SessionManager};
use sw_core::state_store::{LoadedState, StateStore};
use sw_core::wal::{WalConfig, WalWriter};
use sw_daemon::service::{Service, ServiceDeps, TestAllowlist};
use sw_pal::fakes::clock::FakeClock;
use sw_pal::fakes::env::FakeEnv;
use sw_pal::fakes::proc::FakeProcScan;
use sw_pal::fakes::serial::{FakeDevice, FakeSerialBackend};
use sw_pal::fakes::settle::SETTLE_HARD_LIMIT;
use sw_pal::fakes::wal_fs::FakeWalFs;
use sw_pal::traits::{
    ConsoleTransportFactory, DeviceInfo, FsOps, FsRead, HolderReport, HolderScanStatus, PalError,
    PalErrorKind, PalResult, SerialBackend, UartExclusive,
};
use sw_pal::ConsoleKind;
use sw_proto::config_types::{load_profiles, ProfileFs, RuntimeConfig, SerialConsoleMap};
use sw_proto::pycompat::{PyErr, PyOsError};
use sw_proto::pyjson::{self, PyDict, PyValue};
use sw_proto::pypath::PathFlavor;

/// 測試用 profile 目錄（只存在於記憶體 ProfileFs）。
const PROFILE_DIR: &str = "/fake/profiles";

/// V053-bbf36f6-3（F3 端到端）：開啟後 rig 的 warn 除了推進 `stderr_lines`，另照產品 `daemon_main` 的路由交給
/// `daemon_log::line(Level::Warning, …)`。全行程共用，只在獨立的測試執行檔（`f3_panic_log_file.rs`）開啟。
static WARN_VIA_DAEMON_LOG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 開啟 [`WARN_VIA_DAEMON_LOG`]（不可關回；呼叫的測試執行檔只放需要它的測試）。
pub fn route_warn_via_daemon_log() {
    WARN_VIA_DAEMON_LOG.store(true, std::sync::atomic::Ordering::SeqCst);
}
/// `RigPathStyle::Native` 在 Windows 主機上的記憶體 profile 目錄（`ntpath` 絕對路徑）。
const WINDOWS_PROFILE_DIR: &str = r"C:\fake\profiles";
/// state.json 路徑（只存在於 RigFs）。
pub const STATE_PATH: &str = "/fake/state/state.json";
/// WAL 目錄（只存在於 FakeWalFs）。
pub const WAL_DIR: &str = "/fake/wal";
/// 測試 daemon 的 pid（`health.status` 的 `pid`）。
pub const RIG_PID: u32 = 4242;
/// 測試 daemon 的版本（`version` 欄位）。
pub const RIG_VERSION: &str = "0.0.0-t18";
/// `started_at`。
pub const RIG_STARTED_AT: &str = "2026-10-27T00:00:00Z";
/// COM0 的 by-id 與實體路徑。
pub const BY_ID_A: &str = "/s/by-id/usb-A";
pub const REAL_A: &str = "/fake/tty-A";
pub const BY_ID_B: &str = "/s/by-id/usb-B";
pub const REAL_B: &str = "/fake/tty-B";

/// 將字串依 RPC 線上 JSON 規則編碼，讓 Windows 路徑中的反斜線保持為字串內容。
pub fn json_string(value: &str) -> String {
    pyjson::dumps(&PyValue::from(value), &pyjson::RPC_WIRE)
}

/// shell 模板 `t`（prompt `root@t:`）。
const TEMPLATES: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\n";

/// 記憶體 profile 目錄的路徑格式（只影響 `load_profiles` 解析 YAML 內路徑的 `posixpath`／`ntpath` 語意）。
///
/// - `Posix`（預設）：profile 目錄 `/fake/profiles`、`posixpath` 語意；既有測試一律沿用。
/// - `Native`：依執行主機的 `sw_pal::native().caps.path_flavor` 決定；Windows 主機改用 `ntpath` 與
///   `C:\fake\profiles`，POSIX 主機與 `Posix` 完全相同。只給把真實暫存路徑（例如 `tempfile` 的 agent
///   log 目錄）寫進 YAML 的測試使用：Windows 的 `C:\…` 在 `posixpath` 下不是絕對路徑，會被接到
///   `/fake/profiles` 之後而無法開檔。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RigPathStyle {
    #[default]
    Posix,
    Native,
}

impl RigPathStyle {
    /// `(路徑語意, 記憶體 profile 目錄)`。
    fn profile_paths(self) -> (PathFlavor, &'static str) {
        match self {
            RigPathStyle::Posix => (PathFlavor::Posix, PROFILE_DIR),
            RigPathStyle::Native => match sw_pal::native().caps.path_flavor {
                sw_pal::PalPathFlavor::Posix => (PathFlavor::Posix, PROFILE_DIR),
                sw_pal::PalPathFlavor::Windows => (PathFlavor::Windows, WINDOWS_PROFILE_DIR),
            },
        }
    }
}

/// 記憶體 ProfileFs：單一 `profiles.yaml`。
struct MemProfileFs {
    yaml: String,
    flavor: PathFlavor,
    dir: &'static str,
}

impl MemProfileFs {
    fn new(yaml: String, paths: RigPathStyle) -> MemProfileFs {
        let (flavor, dir) = paths.profile_paths();
        MemProfileFs { yaml, flavor, dir }
    }
}

impl ProfileFs for MemProfileFs {
    fn flavor(&self) -> PathFlavor {
        self.flavor
    }
    fn is_dir(&self, p: &str) -> bool {
        p == self.dir
    }
    fn list_dir(&self, _p: &str) -> Result<Vec<String>, PyOsError> {
        Ok(vec!["profiles.yaml".to_string()])
    }
    fn read_bytes(&self, _p: &str) -> Result<Vec<u8>, PyOsError> {
        Ok(self.yaml.clone().into_bytes())
    }
    fn expanduser(&self, p: &str) -> String {
        p.to_string()
    }
}

/// 記憶體 `FsOps`（state.json 讀寫）。
#[derive(Default)]
pub struct RigFs {
    files: Mutex<BTreeMap<PathBuf, Vec<u8>>>,
    writes: Mutex<usize>,
    next_write_error: Mutex<Option<PalError>>,
    /// 接續 `next_write_error` 之後的連續失敗（錯誤、剩餘次數）；模擬持續 ENOSPC。
    repeat_write_error: Mutex<Option<(PalError, usize)>>,
    before_write: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

struct ReleaseCommitReceipt {
    committed: crossbeam_channel::Sender<()>,
}

impl PersistObserver for ReleaseCommitReceipt {
    fn before_release_commit(&self) -> Result<(), PalError> {
        Ok(())
    }

    fn after_commit(&self, release: bool) {
        if release {
            let _ = self.committed.send(());
        }
    }
}

impl RigFs {
    /// 下一次落盤前在鎖外暫停，讓 RPC 可交錯在 binding 與外部 attach 之間。
    pub fn before_next_atomic_write(&self, hook: Box<dyn FnOnce() + Send>) {
        *self.before_write.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    pub fn bytes(&self, path: &str) -> Vec<u8> {
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(Path::new(path))
            .cloned()
            .unwrap_or_default()
    }

    pub fn writes(&self) -> usize {
        *self.writes.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn fail_next_atomic_write(&self, error: PalError) {
        *self
            .next_write_error
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(error);
    }

    /// 接下來連續 `n` 次 `atomic_write` 都以 `error` 失敗（持續 ENOSPC 替身）。
    pub fn fail_next_atomic_writes(&self, error: PalError, n: usize) {
        *self
            .repeat_write_error
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = (n > 0).then_some((error, n));
    }
}

impl FsRead for RigFs {
    fn read(&self, p: &Path) -> PalResult<Vec<u8>> {
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(p)
            .cloned()
            .ok_or_else(|| PalError::plain(PalErrorKind::NotFound, "No such file or directory"))
    }
    fn exists(&self, p: &Path) -> bool {
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(p)
    }
    fn is_dir(&self, _p: &Path) -> bool {
        false
    }
    fn is_file(&self, p: &Path) -> bool {
        self.exists(p)
    }
    fn list_dir(&self, _p: &Path) -> PalResult<Vec<String>> {
        Ok(Vec::new())
    }
}

impl FsOps for RigFs {
    fn atomic_write(&self, p: &Path, data: &[u8], _mode: Option<u32>) -> PalResult<()> {
        let hook = self
            .before_write
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(hook) = hook {
            hook();
        }
        if let Some(error) = self
            .next_write_error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            return Err(error);
        }
        {
            let mut repeat = self
                .repeat_write_error
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((error, remaining)) = repeat.as_mut() {
                let error = error.clone();
                *remaining -= 1;
                if *remaining == 0 {
                    *repeat = None;
                }
                return Err(error);
            }
        }
        self.files
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(p.to_path_buf(), data.to_vec());
        *self.writes.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        Ok(())
    }
}

/// 可腳本化的獨占診斷（attach 前置 holder 檢查；預設無持有者）。
#[derive(Default)]
pub struct RigExcl {
    held: Mutex<BTreeMap<String, Vec<u32>>>,
}

impl RigExcl {
    pub fn hold(&self, real_path: &str, pids: Vec<u32>) {
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(real_path.to_string(), pids);
    }
}

impl UartExclusive for RigExcl {
    fn probe_holders(&self, real_path: &str) -> HolderReport {
        let pids = self
            .held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(real_path)
            .cloned()
            .unwrap_or_default();
        HolderReport {
            pids,
            holder_unknown: false,
            status: HolderScanStatus::Ok,
        }
    }
}

struct RigConsole;

/// P6 Task 10：PTY 替身工廠（委派 `FakeConsoleFactory`，並記錄每個 `create_pty` 的 io 參照供測試推輸入、讀輸出）。
pub struct RigPtyFactory {
    pub fake: sw_pal::fakes::console::FakeConsoleFactory,
    created: Mutex<Vec<(String, sw_pal::fakes::console::FakeConsoleRef)>>,
    native_tcp: bool,
    native_com0com: bool,
    serial_console: Option<SerialConsoleMap>,
    opened_serial_consoles: Mutex<Vec<String>>,
    mux_failure: Mutex<Option<sw_pal::traits::PalError>>,
    reserved_listener: Mutex<Option<Box<dyn sw_pal::console_pty::ConsoleListener>>>,
}

impl RigPtyFactory {
    /// 下一次 new_mux 模擬資源不足，之後自動恢復。
    pub fn fail_next_mux(&self) {
        *self.mux_failure.lock().unwrap() = Some(sw_pal::traits::PalError::plain(sw_pal::traits::PalErrorKind::Io, "測試 mux 資源不足"));
    }
    /// 依建立順序的 (slave_path, io 參照)。
    pub fn created(&self) -> Vec<(String, sw_pal::fakes::console::FakeConsoleRef)> {
        self.created.lock().unwrap().clone()
    }

    pub fn opened_serial_consoles(&self) -> Vec<String> {
        self.opened_serial_consoles.lock().unwrap().clone()
    }
}

impl ConsoleTransportFactory for RigPtyFactory {
    fn kind(&self) -> ConsoleKind {
        self.fake.kind()
    }
    fn create_pty(&self) -> PalResult<sw_pal::PtyPair> {
        let io = sw_pal::fakes::console::FakeIo::unbounded();
        let r = io.reference();
        let pair = self.fake.pty_pair_from(io);
        self.created
            .lock()
            .unwrap()
            .push((pair.slave_path.clone(), r));
        Ok(pair)
    }
    fn bind_tcp_console(&self) -> PalResult<Box<dyn sw_pal::console_pty::ConsoleListener>> {
        self.fake.check_tcp_bind_failure()?;
        if self.native_tcp {
            sw_pal::console_pty::NativeConsoleFactory::new(ConsoleKind::TcpTelnet)
                .bind_tcp_console()
        } else {
            self.fake.bind_tcp_console()
        }
    }
    fn bind_tcp_console_at(&self, port: u16) -> PalResult<Box<dyn sw_pal::console_pty::ConsoleListener>> {
        self.fake.check_tcp_bind_failure()?;
        assert!(self.native_tcp, "指定埠案例必須使用原生 TCP listener");
        if let Some(listener) = self.reserved_listener.lock().unwrap().take() {
            assert_eq!(listener.endpoint(), format!("127.0.0.1:{port}"), "設定的埠必須原樣傳到工廠");
            return Ok(listener);
        }
        sw_pal::console_tcp::bind_loopback_console_at(port)
    }
    fn held_slave_paths(&self) -> Option<std::collections::HashSet<String>> {
        self.fake.held_slave_paths()
    }
    fn slave_path_exists(&self, path: &str) -> bool {
        self.fake.slave_path_exists(path)
    }
    fn new_mux(&self) -> PalResult<Box<dyn sw_pal::console_mux::ConsoleMux>> {
        if let Some(error) = self.mux_failure.lock().unwrap().take() { return Err(error); }
        if self.native_tcp {
            sw_pal::console_pty::NativeConsoleFactory::new(ConsoleKind::TcpTelnet).new_mux()
        } else {
            self.fake.new_mux()
        }
    }
    fn open_com0com_console(
        &self,
        port: &str,
    ) -> PalResult<Box<dyn sw_pal::console_pty::ConsoleIo>> {
        if self.native_com0com {
            let io = sw_pal::console_pty::NativeConsoleFactory::new(ConsoleKind::TcpTelnet)
                .open_com0com_console(port)?;
            self.opened_serial_consoles
                .lock()
                .unwrap()
                .push(port.to_string());
            Ok(io)
        } else if self.native_tcp {
            // 原生 TCP 測試只探測設定是否送到 factory；POSIX 沒有 com0com 埠，故模擬平台拒絕開啟。
            self.opened_serial_consoles
                .lock()
                .unwrap()
                .push(port.to_string());
            Err(PalError::plain(
                PalErrorKind::Unsupported,
                "測試使用原生 TCP factory；POSIX 不提供 com0com",
            ))
        } else {
            let io = self.fake.open_com0com_console(port)?;
            self.opened_serial_consoles
                .lock()
                .unwrap()
                .push(port.to_string());
            Ok(io)
        }
    }
}

impl ConsoleTransportFactory for RigConsole {
    fn kind(&self) -> ConsoleKind {
        ConsoleKind::Pty
    }
}

/// shell 假 DUT：`\n` → prompt；`__READY__<nonce>` → nonce＋prompt。
pub fn install_shell_replies(dev: &FakeDevice) {
    dev.on_tx_reply(b"\n", b"root@t:/# ");
    dev.on_tx_match(
        r"__READY__[0-9a-f]+",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            let token = text
                .split("__READY__")
                .nth(1)
                .unwrap_or("")
                .chars()
                .take_while(|c| c.is_ascii_hexdigit())
                .collect::<String>();
            if let Some(marker_nonce) = text
                .split_once("&& printf '\\n__SW_ST_%s_OK__\\n' '")
                .and_then(|(_, rest)| rest.split('\'').next())
            {
                let expected = format!(
                    "( echo __READY__{token} ) && printf '\\n__SW_ST_%s_OK__\\n' '{marker_nonce}'"
                );
                if token.len() == 8 && marker_nonce.len() == 32 && text.contains(&expected) {
                    return format!(
                        "__READY__{token}\r\n__SW_ST_{marker_nonce}_OK__\r\nroot@t:/# "
                    )
                    .into_bytes();
                }
            }
            format!("__READY__{token}\r\nroot@t:/# ").into_bytes()
        }),
    );
    dev.on_tx_match(
        r"printf '__SW_ST_%s_OK__",
        Box::new(|line: &[u8]| {
            let text = String::from_utf8_lossy(line).into_owned();
            let nonce = text
                .split_once("printf '__SW_ST_%s_OK__\\n' '")
                .and_then(|(_, rest)| rest.split('\'').next())
                .expect("假 DUT 的 ready_probe 應帶 marker nonce");
            format!("__SW_ST_{nonce}_OK__\r\nroot@t:/# ").into_bytes()
        }),
    );
}

/// 等佇列長度降到 0。實時安全網自長度最後一次變動起算 [`STALL_LIMIT`]（長度只會減少，不需要總上限）：注入延遲下 actor
/// 逐筆處理積壓時每少一筆就是進展，只有完全沒有進展才算卡住；不是固定秒數。
pub fn wait_len_drained(what: &str, len: impl Fn() -> usize) {
    const STALL_LIMIT: Duration = Duration::from_secs(30);
    let mut last = len();
    let mut deadline = Instant::now() + STALL_LIMIT;
    while last != 0 {
        std::thread::sleep(Duration::from_millis(2));
        let now = len();
        if now != last {
            last = now;
            deadline = Instant::now() + STALL_LIMIT;
        }
        assert!(Instant::now() < deadline, "{what}：{STALL_LIMIT:?} 內沒有進展，剩 {now} 筆");
    }
}

/// 等產品端送來的明確事件（`rx`）。實時安全網自 `progress()` 最後一次變動起算 30 秒：actor 逐筆處理積壓（注入延遲下
/// 要很久）時，積壓長度每變動一次就是進展；完全沒有進展才算卡住。不是固定秒數。
pub fn recv_while_progress<T>(what: &str, rx: &crossbeam_channel::Receiver<T>, progress: impl Fn() -> usize) -> T {
    const STALL_LIMIT: Duration = Duration::from_secs(30);
    let mut last = progress();
    let mut deadline = Instant::now() + STALL_LIMIT;
    loop {
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(value) => return value,
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                let now = progress();
                if now != last {
                    last = now;
                    deadline = Instant::now() + STALL_LIMIT;
                }
                assert!(Instant::now() < deadline, "{what}：{STALL_LIMIT:?} 內沒有進展（進展計數 {now}）");
            }
            Err(error) => panic!("{what}：通道中斷：{error:?}"),
        }
    }
}

/// 測試決定性（二）T2：ServiceRig 的進展觀察點（WAL 序號、state 寫入次數、假裝置的 TX／RX 位元組數）。
///
/// 等待函式的實時安全網自最後一次進展起算（總計以 [`SETTLE_HARD_LIMIT`] 為限）：注入延遲（T4）或主機忙時，產品
/// 仍在逐步處理就不算卡住；沒有任何進展時仍在原上限失敗。測試台自己的查詢不改變這些計數，輪詢本身不算進展；
/// 假時鐘另計（[`FAKE_PROGRESS_BUDGET_NS`]）：只靠時間推進才會發生的事（例如期限）在到點之前沒有其他可觀察的變化，
/// 而注入延遲下每推進一小步都要等 actor 處理完；但時鐘也可能被自由推進，所以只在預算之內算進展。
pub struct RigProgress {
    clock: Arc<FakeClock>,
    wal: Arc<WalWriter>,
    fs: Arc<RigFs>,
    devices: Vec<FakeDevice>,
}

/// 一次等待中，假時鐘前進多少以內算是進展（產品最長的期限為 30 秒，取其兩倍）。
const FAKE_PROGRESS_BUDGET_NS: u64 = 60_000_000_000;

impl RigProgress {
    fn now_ns(&self) -> u64 {
        sw_pal::traits::Clock::mono_ns(&*self.clock)
    }

    fn key(&self) -> Vec<u64> {
        let mut key = vec![self.wal.current_seq() as u64, self.fs.writes() as u64];
        for dev in &self.devices {
            key.push(dev.tx_len() as u64);
            key.push(dev.rx_bytes_read() as u64);
        }
        key
    }
}

thread_local! {
    /// 本測試執行緒建立、仍存活的 rig（[`wait_until`] 沒有 rig 參數，由此取得進展觀察點；平行測試互不影響）。
    static RIG_PROGRESS: std::cell::RefCell<Vec<std::sync::Weak<RigProgress>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// 自最後一次進展起算的實時安全網。
struct ProgressDeadline {
    limit: Duration,
    hard: Instant,
    deadline: Instant,
    last: Vec<Vec<u64>>,
    /// 各 rig 開始等待時的假時間與最後一次看到的假時間。
    clocks: (Vec<u64>, Vec<u64>),
}

impl ProgressDeadline {
    fn new(limit: Duration) -> ProgressDeadline {
        let now = Instant::now();
        let clocks = rig_progress(RigProgress::now_ns);
        ProgressDeadline {
            limit,
            hard: now + SETTLE_HARD_LIMIT.max(limit),
            deadline: now + limit,
            last: rig_progress(RigProgress::key),
            clocks: (clocks.clone(), clocks),
        }
    }

    fn expired(&mut self) -> bool {
        let now = Instant::now();
        let progress = rig_progress(RigProgress::key);
        let clocks = rig_progress(RigProgress::now_ns);
        let (start, last) = &self.clocks;
        let clock_moved = clocks != *last
            && clocks.iter().zip(start).all(|(now, start)| now.saturating_sub(*start) <= FAKE_PROGRESS_BUDGET_NS);
        if progress != self.last || clock_moved {
            self.last = progress;
            self.clocks.1 = clocks;
            self.deadline = (now + self.limit).min(self.hard);
        }
        now >= self.deadline
    }
}

fn rig_progress<T>(read: impl Fn(&RigProgress) -> T) -> Vec<T> {
    RIG_PROGRESS.with(|rigs| {
        let mut rigs = rigs.borrow_mut();
        rigs.retain(|rig| rig.strong_count() > 0);
        rigs.iter().filter_map(std::sync::Weak::upgrade).map(|rig| read(&rig)).collect()
    })
}

/// 登記本執行緒建立的 rig；回傳值由 rig 持有，rig 結束即不再列入。
fn track_progress(
    clock: &Arc<FakeClock>,
    wal: &Arc<WalWriter>,
    fs: &Arc<RigFs>,
    devices: &BTreeMap<String, FakeDevice>,
) -> Arc<RigProgress> {
    let progress = Arc::new(RigProgress {
        clock: clock.clone(),
        wal: wal.clone(),
        fs: fs.clone(),
        devices: devices.values().cloned().collect(),
    });
    RIG_PROGRESS.with(|rigs| rigs.borrow_mut().push(Arc::downgrade(&progress)));
    progress
}

/// 反覆檢查直到條件成立（真實時間；逾時 panic）。共用上限 10 秒，自最後一次進展起算（見 [`RigProgress`]）。
pub fn wait_until(what: &str, cond: impl FnMut() -> bool) {
    wait_until_within(what, Duration::from_secs(10), cond);
}

/// 同 [`wait_until`]，由呼叫端指定真實時間上限；RX 發布依 issue 383 使用 30 秒安全網。
/// 等待逾時先查「測試推時鐘的節奏是否把產品的假時間預算吃掉」，
/// 不要因單次失敗就放寬上限（PR #278 十輪審查：10→60 秒曾一次套用到全部呼叫者）。
pub fn wait_until_within(what: &str, limit: Duration, cond: impl FnMut() -> bool) {
    assert!(poll_until(limit, cond), "等待逾時（{limit:?} 內沒有進展）：{what}");
}

/// 同 [`wait_until_within`]，但逾時回傳 `false`，由呼叫端附上自己的診斷。
pub fn poll_until(limit: Duration, mut cond: impl FnMut() -> bool) -> bool {
    let mut deadline = ProgressDeadline::new(limit);
    while !cond() {
        if deadline.expired() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    true
}

/// 等產品端送來的明確事件；安全網與 [`wait_until_within`] 相同，自最後一次進展起算。
pub trait RecvProgress<T> {
    fn recv_progress(&self, limit: Duration) -> Result<T, crossbeam_channel::RecvTimeoutError>;
}

impl<T> RecvProgress<T> for crossbeam_channel::Receiver<T> {
    fn recv_progress(&self, limit: Duration) -> Result<T, crossbeam_channel::RecvTimeoutError> {
        let mut deadline = ProgressDeadline::new(limit);
        loop {
            match self.recv_timeout(Duration::from_millis(20)) {
                Err(crossbeam_channel::RecvTimeoutError::Timeout) if !deadline.expired() => {}
                result => return result,
            }
        }
    }
}

/// 自由推進假時鐘的驅動器走一步（T1：推進之前先等靜止）。
///
/// 靜止之後停留 2 ms 再推進：這是步速上限，也讓同時在等靜止的測試執行緒看得到這個靜止窗口（注入延遲下，推進之後
/// 幾乎一直有工作在途）；停留期間測試可能送入新的刺激，所以推進之前再等一次。
pub fn drive_clock_step(what: &str, clock: &FakeClock, manager: &SessionManager) {
    clock.settle(what);
    std::thread::sleep(Duration::from_millis(2));
    clock.settle(what);
    clock.advance(Duration::from_millis(10));
    manager.on_tick();
}

/// 等整段 RX 發布的安全網（不是判定依據）。
pub const RX_PUBLISH_SAFETY: Duration = Duration::from_secs(30);

/// 命令送出前 RX 的發布基準（reader 沒有在途發布時的已計數位元組與視窗字元數）。
pub struct RxBaseline {
    pub total_bytes: u64,
    pub window_end: u64,
}

/// 取發布基準。reader 對一筆 RX 分兩步：先累計 `total_bytes` 並登記在途發布（`record_rx_activity`），
/// 再把文字追加進視窗並結清（`append_with_time`）；先等沒有在途發布，兩個數字才指的是同一個狀態。
pub fn rx_baseline(rx: &sw_core::uart_bridge::RxShared) -> RxBaseline {
    wait_until_within("RX 沒有在途發布", RX_PUBLISH_SAFETY, || rx.raw_publication_pending_for_test() == 0);
    RxBaseline { total_bytes: rx.total_bytes(), window_end: rx.snapshot_len() }
}

/// 等「`bytes` 這整段 RX 已發布」：reader 已累計收齊、且文字已追加進視窗（視窗結尾到達預期）。
///
/// 產品會對同一筆 raw 兩度推進 line 活動世代：讀到時（anchor＝讀到時刻）與發布進視窗時（anchor＝發布時刻，
/// 並以此重新武裝靜置，見 `uart_bridge.rs` 的「發布狀態」段）。前者就足以讓等待者發出 `Armed`，
/// 此時回覆尚未發布；若測試在這之後推進時鐘，reader 才發布時 anchor 會落在推進後的時刻，
/// 等到的就是第二個 `Armed`（高負載下的排程；rc2fix-1）。因此任何要推進時鐘的測試，
/// 都要先等整段回覆發布。等的是產品狀態（計數＋視窗），不是實時延遲；`RX_PUBLISH_SAFETY` 只是安全網。
pub fn wait_reply_published(rx: &sw_core::uart_bridge::RxShared, base: &RxBaseline, bytes: &[u8], what: &str) {
    let expected_total = base.total_bytes + bytes.len() as u64;
    // 這些 fixture 的 RX 全是 ASCII、沒有 secret 遮罩：視窗多出的字元數就是 lossy 解碼後的字元數。
    let expected_end = base.window_end + String::from_utf8_lossy(bytes).chars().count() as u64;
    assert!(
        rx.wait_for_reader_snapshot_for_test(expected_total, expected_end, RX_PUBLISH_SAFETY),
        "{what}：reader 未完成位元組計數與視窗追加：total={expected_total}（目前 {}）、end={expected_end}（目前 {}）",
        rx.total_bytes(),
        rx.snapshot_len(),
    );
}

/// ServiceRig 組裝選項。
pub struct RigSpec {
    /// profiles.yaml 全文。
    pub yaml: String,
    /// 裝置快照（by_id, 實體路徑；依列舉順序）；每個裝置安裝 shell 回應。
    pub devices: Vec<(String, String)>,
    pub explicit_target_count: usize,
    pub allowlist: Option<TestAllowlist>,
    /// 等待這些 COM 進入 READY。
    pub wait_ready: Vec<String>,
}

/// `Service` 測試驅動（plan 06 Task 18 Step 1）。
pub struct ServiceRig {
    pub svc: Arc<Service>,
    pub mgr: Arc<SessionManager>,
    pub wal: Arc<WalWriter>,
    pub wfs: Arc<FakeWalFs>,
    pub fs: Arc<RigFs>,
    pub clock: Arc<FakeClock>,
    pub procs: Arc<FakeProcScan>,
    pub excl: Arc<RigExcl>,
    pub registry: Arc<CommandRegistry>,
    pub devices: BTreeMap<String, FakeDevice>,
    pub version: String,
    pub env: Arc<FakeEnv>,
    /// daemon stderr 的輸出行（`ManagerDeps::warn`；`with_flash` 不收集）。
    pub stderr_lines: Arc<Mutex<Vec<String>>>,
    /// P6 Task 10：`with_console_backend` 的 console 替身工廠（其餘建構子為 `None`）。
    pub console: Option<Arc<RigPtyFactory>>,
    /// P8 Task 10：`with_flash` 的 flash 端點組件（其餘建構子為 `None`）。
    pub flash: Option<FlashParts>,
    /// 測試決定性（二）T2：等待安全網的進展觀察點；持有即代表本 rig 仍列入。
    _progress: Arc<RigProgress>,
}

/// h4t：`ServiceRig` 收尾的總等待上限（安全網，不是判定依據）。產品停止序加補送 `Shutdown` 共用這一個期限：
/// 正常收尾只要數毫秒到數十毫秒；刻意卡住的情境（關閉失敗、在途開埠不回）只會吃滿這一次，不會每個階段各吃一次。
const RIG_TEARDOWN_WAIT: Duration = Duration::from_secs(1);
/// h4t：呼叫端（測試 thread 的 Drop）最多等 helper thread 收尾多久。正常收尾只要數毫秒到數十毫秒；
/// 刻意卡住的情境（關閉失敗、在途開埠不回）不讓測試多等一整個 [`RIG_TEARDOWN_WAIT`]：呼叫端先放手，
/// helper 在背景用自己的期限收完（至多再多活 [`RIG_TEARDOWN_WAIT`]）。
const RIG_TEARDOWN_CALLER_WAIT: Duration = Duration::from_millis(300);
/// h4t：對單一 actor 送出 `Shutdown` 的上限。
const RIG_TEARDOWN_SEND: Duration = Duration::from_millis(200);

impl Drop for ServiceRig {
    /// h4t：測試結束時收尾（見 [`teardown_manager`]）；否則每個 session 的 actor、rx reader、op lane、human-tx、
    /// console hub 與 manager 自己的背景 thread 都累積到 test binary 結束。
    /// 測試本身已先停止 manager 時，再呼叫一次的結果只是「已無 actor 可停」，不影響收尾。
    fn drop(&mut self) {
        teardown_manager(&self.mgr);
    }
}

/// h4t：目前測試的名稱（診斷訊息用；libtest 以測試名稱命名測試 thread）。
fn rig_test_name() -> String {
    std::thread::current().name().unwrap_or("?").to_string()
}

/// h4t：收尾 `SessionManager`，等待有硬上限、panic 不外逸。
///
/// 實際工作在 helper thread 執行（`teardown_manager_inner`），呼叫端只用 `recv_timeout` 等它：
/// - 收尾會呼叫產品的 `SessionManager::shutdown`，路徑上有產品的鎖，以及測試以 `*_for_test` 安裝的鉤子；鉤子 panic、
///   或正在 unwind 的測試 thread 仍握著鉤子等待的東西時，直接在原 thread 執行會讓 Drop 無限等待或 panic
///   （unwind 中 panic 會 abort 整個 test binary、丟失其他測試的結果）。
/// - 呼叫端只等 [`RIG_TEARDOWN_CALLER_WAIT`]；helper thread 之後仍在背景用 [`RIG_TEARDOWN_WAIT`] 期限收完
///   （收不完就多留一條 thread，並印出報告），不拖慢測試。
///
/// 建立 helper thread 失敗時略過收尾（只印報告），不得 panic。
pub fn teardown_manager(mgr: &Arc<SessionManager>) {
    let test = rig_test_name();
    let helper_mgr = Arc::clone(mgr);
    let helper_test = test.clone();
    let (done_tx, done_rx) = crossbeam_channel::bounded::<()>(1);
    let spawned = std::thread::Builder::new()
        .name("serialwrap-rig-teardown".into())
        .spawn(move || {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                teardown_manager_inner(&helper_mgr, &helper_test);
            }));
            let _ = done_tx.send(());
        });
    if spawned.is_err() {
        eprintln!("h4t: [{test}] 無法建立收尾 thread，略過 SessionManager 收尾");
        return;
    }
    if done_rx.recv_timeout(RIG_TEARDOWN_CALLER_WAIT).is_err() {
        eprintln!("h4t: [{test}] SessionManager 收尾超過 {RIG_TEARDOWN_CALLER_WAIT:?} 仍未結束，交給背景 thread 收完");
    }
}

/// h4t：`teardown_manager` 的實際內容。
///
/// 1. 產品停止序 `SessionManager::shutdown`（對每個需 drain 的 session actor 送 Shutdown、等回條、停 reaper／deliverer）。
/// 2. 產品停止序刻意只對 DETACHED／RELEASED 的 session 送 `ShutdownFlushWaiters`、不結束其 actor（行程結束時一併消失）；
///    測試行程要常駐到所有測試跑完，這些 actor 連同它們持有的 job queue、StateStore、`Shared` 會累積，
///    因此補送一次 `Shutdown` 並以回條為屏障。
///
/// 兩步共用同一個期限 [`RIG_TEARDOWN_WAIT`]。
fn teardown_manager_inner(mgr: &SessionManager, test: &str) {
    let deadline = Instant::now() + RIG_TEARDOWN_WAIT;
    let stalled: Vec<String> = mgr
        .shutdown(RIG_TEARDOWN_WAIT)
        .into_iter()
        .filter(|(_, ok)| !ok)
        .map(|(name, _)| name)
        .collect();
    if !stalled.is_empty() {
        eprintln!("h4t: [{test}] SessionManager 停止序回報未收斂：{stalled:?}");
    }
    let mut waits = Vec::new();
    for sid in mgr.session_ids() {
        let Some(control) = mgr.actor_control_for_test(&sid) else {
            continue;
        };
        let (reply, rx) = crossbeam_channel::bounded(1);
        if control
            .send_timeout(
                sw_core::mailbox::ControlEvent::Shutdown { reply },
                RIG_TEARDOWN_SEND,
            )
            .is_ok()
        {
            waits.push((sid, rx));
        }
    }
    for (sid, rx) in waits {
        let left = deadline.saturating_duration_since(Instant::now());
        if let Err(crossbeam_channel::RecvTimeoutError::Timeout) = rx.recv_timeout(left) {
            eprintln!("h4t: [{test}] session {sid} 的 actor 未在期限內回覆 Shutdown");
        }
    }
}

/// manager 的 line 靜置測試選擇。
#[derive(Clone, Copy)]
enum RigLineQuiet {
    /// 固定覆寫：既有測試台一律 `Fixed(0)`（只消除時間資格）。
    Fixed(u64),
    /// 每個 session 以自己的 UART 設定注入公式 Q，用於驗證 Q 機制本身（0.5.2 起與產品值相同）。
    Formula,
}

struct ServiceRigBuildOptions {
    console: Option<Arc<RigPtyFactory>>,
    code_fingerprint: Option<String>,
    code_path: Option<String>,
    serial_backend: Option<Arc<dyn SerialBackend>>,
    loaded: LoadedState,
    env: Option<Arc<FakeEnv>>,
    paths: RigPathStyle,
    clock: Option<Arc<FakeClock>>,
    /// manager 的 line 靜置測試選擇；既有測試台為 `Fixed(0)`。
    line_quiet_override: RigLineQuiet,
    /// `true`＝時鐘只由測試推進（threaded FakeClock）；`false`＝既有的非 threaded 時鐘（`sleep` 自行推進）。
    controlled_clock: bool,
    console_ports: sw_proto::config_types::ConsolePorts,
    initial_devices: Option<Vec<(String, DeviceInfo)>>,
}

impl ServiceRigBuildOptions {
    /// 既有測試台的預設：靜置覆寫 0、既有時鐘。
    fn legacy(
        console: Option<Arc<RigPtyFactory>>,
        code_fingerprint: Option<String>,
        code_path: Option<String>,
        serial_backend: Option<Arc<dyn SerialBackend>>,
        loaded: LoadedState,
        env: Option<Arc<FakeEnv>>,
    ) -> ServiceRigBuildOptions {
        ServiceRigBuildOptions {
            console,
            code_fingerprint,
            code_path,
            serial_backend,
            loaded,
            env,
            paths: RigPathStyle::Posix,
            clock: None,
            line_quiet_override: RigLineQuiet::Fixed(0),
            controlled_clock: false,
            console_ports: Default::default(),
            initial_devices: None,
        }
    }
}

/// `targets:` 一列。
fn target_line(com: &str, by_id: &str) -> String {
    format!("  - {{com: {com}, profile: t, device_by_id: {by_id}}}\n")
}

impl ServiceRig {
    pub fn build(spec: RigSpec) -> ServiceRig {
        ServiceRig::build_with_console(spec, None)
    }

    /// 同 [`ServiceRig::build`]，改用呼叫端的時鐘；供起點不能是 0 的測試使用。
    pub fn build_with_clock(spec: RigSpec, clock: Arc<FakeClock>) -> ServiceRig {
        Self::build_with_code_identity_and_observers_and_clock(
            spec,
            None,
            None,
            Some("/fake/bundle".to_string()),
            None,
            LoadedState::default(),
            None,
            Vec::new(),
            Some(clock),
            RigPathStyle::Posix,
        )
    }

    pub fn build_with_pty_console(spec: RigSpec) -> ServiceRig {
        let console = Arc::new(RigPtyFactory {
            fake: sw_pal::fakes::console::FakeConsoleFactory::new(ConsoleKind::Pty),
            created: Mutex::new(Vec::new()),
            native_tcp: false,
            native_com0com: false,
            serial_console: None,
            opened_serial_consoles: Mutex::new(Vec::new()),
            mux_failure: Mutex::new(None),
            reserved_listener: Mutex::new(None),
        });
        ServiceRig::build_with_console(spec, Some(console))
    }

    /// 以指定環境變數建構 rig，供憑證與 console unlock 測試使用。
    pub fn build_with_env(spec: RigSpec, env: Arc<FakeEnv>) -> ServiceRig {
        ServiceRig::build_with_code_identity(
            spec,
            None,
            None,
            Some("/fake/bundle".to_string()),
            None,
            LoadedState::default(),
            Some(env),
        )
    }

    /// 以指定環境與 console 替身建構 rig，供登入失敗後從真實 RPC 接入人工 console 的測試使用。
    pub fn build_with_env_console_backend(
        spec: RigSpec,
        env: Arc<FakeEnv>,
        kind: &str,
    ) -> ServiceRig {
        let kind = match kind {
            "pty" => ConsoleKind::Pty,
            "tcp" => ConsoleKind::TcpTelnet,
            other => panic!("未知 console 後端 {other}"),
        };
        let factory = Arc::new(RigPtyFactory {
            fake: sw_pal::fakes::console::FakeConsoleFactory::new(kind),
            created: Mutex::new(Vec::new()),
            native_tcp: false,
            native_com0com: false,
            serial_console: None,
            opened_serial_consoles: Mutex::new(Vec::new()),
            mux_failure: Mutex::new(None),
            reserved_listener: Mutex::new(None),
        });
        ServiceRig::build_with_code_identity(
            spec,
            Some(factory),
            None,
            Some("/fake/bundle".to_string()),
            None,
            LoadedState::default(),
            Some(env),
        )
    }

    /// 以自訂 UART、環境、PTY console 與 RX observer 建構 rig；observer 會在 bootstrap attach 前註冊。
    pub fn build_with_env_serial_console_observers(
        spec: RigSpec,
        env: Arc<FakeEnv>,
        serial_backend: Arc<dyn SerialBackend>,
        observers: Vec<Arc<dyn sw_core::uart_bridge::RxObserver>>,
    ) -> ServiceRig {
        ServiceRig::build_with_env_serial_console_observers_and_paths(
            spec,
            env,
            serial_backend,
            observers,
            RigPathStyle::Posix,
        )
    }

    /// 同 `build_with_env_serial_console_observers`，另指定記憶體 profile 目錄的路徑格式；
    /// YAML 含真實暫存路徑（例如 `defaults.log_dir`）的測試傳 `RigPathStyle::Native`。
    pub fn build_with_env_serial_console_observers_and_paths(
        spec: RigSpec,
        env: Arc<FakeEnv>,
        serial_backend: Arc<dyn SerialBackend>,
        observers: Vec<Arc<dyn sw_core::uart_bridge::RxObserver>>,
        paths: RigPathStyle,
    ) -> ServiceRig {
        let console = Arc::new(RigPtyFactory {
            fake: sw_pal::fakes::console::FakeConsoleFactory::new(ConsoleKind::Pty),
            created: Mutex::new(Vec::new()),
            native_tcp: false,
            native_com0com: false,
            serial_console: None,
            opened_serial_consoles: Mutex::new(Vec::new()),
            mux_failure: Mutex::new(None),
            reserved_listener: Mutex::new(None),
        });
        ServiceRig::build_with_code_identity_and_observers(
            spec,
            Some(console),
            None,
            Some("/fake/bundle".to_string()),
            Some(serial_backend),
            LoadedState::default(),
            Some(env),
            observers,
            paths,
        )
    }

    /// 以受控時鐘、自訂 UART、環境、PTY console 與 RX observer 建構 rig。
    pub fn build_with_env_serial_console_observers_and_clock(
        spec: RigSpec,
        env: Arc<FakeEnv>,
        serial_backend: Arc<dyn SerialBackend>,
        observers: Vec<Arc<dyn sw_core::uart_bridge::RxObserver>>,
        clock: Arc<FakeClock>,
    ) -> ServiceRig {
        ServiceRig::build_with_env_serial_console_observers_clock_and_paths(
            spec,
            env,
            serial_backend,
            observers,
            clock,
            RigPathStyle::Posix,
        )
    }

    /// 同 `build_with_env_serial_console_observers_and_clock`，另指定記憶體 profile 目錄的路徑格式；
    /// YAML 含真實暫存路徑（例如 `defaults.log_dir`）的測試傳 `RigPathStyle::Native`。
    pub fn build_with_env_serial_console_observers_clock_and_paths(
        spec: RigSpec,
        env: Arc<FakeEnv>,
        serial_backend: Arc<dyn SerialBackend>,
        observers: Vec<Arc<dyn sw_core::uart_bridge::RxObserver>>,
        clock: Arc<FakeClock>,
        paths: RigPathStyle,
    ) -> ServiceRig {
        let console = Arc::new(RigPtyFactory {
            fake: sw_pal::fakes::console::FakeConsoleFactory::new(ConsoleKind::Pty),
            created: Mutex::new(Vec::new()),
            native_tcp: false,
            native_com0com: false,
            serial_console: None,
            opened_serial_consoles: Mutex::new(Vec::new()),
            mux_failure: Mutex::new(None),
            reserved_listener: Mutex::new(None),
        });
        Self::build_with_code_identity_and_observers_and_clock(
            spec,
            Some(console),
            None,
            Some("/fake/bundle".to_string()),
            Some(serial_backend),
            LoadedState::default(),
            Some(env),
            observers,
            Some(clock),
            paths,
        )
    }

    /// 以指定的載入狀態建構 rig；不需在 `RigSpec` 增加跨既有測試的必填欄位。
    pub fn build_with_loaded_state(spec: RigSpec, loaded: LoadedState) -> ServiceRig {
        ServiceRig::build_with_code_identity(
            spec,
            None,
            None,
            Some("/fake/bundle".to_string()),
            None,
            loaded,
            None,
        )
    }

    /// 以載入狀態與自訂 serial 替身建構 rig，供 dispatch 測試注入開埠錯誤。
    pub fn build_with_loaded_state_and_serial_backend(
        spec: RigSpec,
        loaded: LoadedState,
        serial_backend: Arc<dyn SerialBackend>,
    ) -> ServiceRig {
        ServiceRig::build_with_code_identity(
            spec,
            None,
            None,
            Some("/fake/bundle".to_string()),
            Some(serial_backend),
            loaded,
            None,
        )
    }

    /// P6 Task 10：單一 shell target（COM0）已 READY，console 後端為 `kind`（`"pty"`｜`"tcp"`）的替身工廠。
    pub fn with_console_backend(kind: &str) -> ServiceRig {
        let kind = match kind {
            "pty" => ConsoleKind::Pty,
            "tcp" => ConsoleKind::TcpTelnet,
            other => panic!("未知 console 後端 {other}"),
        };
        let factory = Arc::new(RigPtyFactory {
            fake: sw_pal::fakes::console::FakeConsoleFactory::new(kind),
            created: Mutex::new(Vec::new()),
            native_tcp: false,
            native_com0com: false,
            serial_console: None,
            opened_serial_consoles: Mutex::new(Vec::new()),
            mux_failure: Mutex::new(None),
            reserved_listener: Mutex::new(None),
        });
        ServiceRig::build_with_console(
            RigSpec {
                yaml: format!("{TEMPLATES}targets:\n{}", target_line("COM0", BY_ID_A)),
                devices: vec![(BY_ID_A.into(), REAL_A.into())],
                explicit_target_count: 1,
                allowlist: None,
                wait_ready: vec!["COM0".into()],
            },
            Some(factory),
        )
    }

    /// 計畫 C1（Q7）：同 `with_console_backend("pty")`，但 console 持有者掃描經事件開關（以本 rig 的假時鐘計時）；
    /// `fake.set_held` 對被監看的 vtty 送開關事件，`fake.set_held_silently` 模擬漏掉的事件。
    pub fn with_gated_pty_console_backend() -> ServiceRig {
        let clock = FakeClock::new();
        let fake = sw_pal::fakes::console::FakeConsoleFactory::new(ConsoleKind::Pty);
        let gate_clock = clock.clone();
        fake.enable_scan_gate(Box::new(move || sw_pal::traits::Clock::mono_ns(&*gate_clock)));
        let factory = Arc::new(RigPtyFactory {
            fake,
            created: Mutex::new(Vec::new()),
            native_tcp: false,
            native_com0com: false,
            serial_console: None,
            opened_serial_consoles: Mutex::new(Vec::new()),
            mux_failure: Mutex::new(None),
            reserved_listener: Mutex::new(None),
        });
        Self::build_with_code_identity_and_observers_and_clock(
            RigSpec {
                yaml: format!("{TEMPLATES}targets:\n{}", target_line("COM0", BY_ID_A)),
                devices: vec![(BY_ID_A.into(), REAL_A.into())],
                explicit_target_count: 1,
                allowlist: None,
                wait_ready: vec!["COM0".into()],
            },
            Some(factory),
            None,
            Some("/fake/bundle".to_string()),
            None,
            LoadedState::default(),
            None,
            Vec::new(),
            Some(clock),
            RigPathStyle::Posix,
        )
    }

    /// 原生 loopback TCP listener 與 ConsoleMux，UART 仍使用 FakeSerialBackend。
    pub fn with_native_tcp_console() -> ServiceRig {
        Self::with_native_tcp_console_config(None, false)
    }

    /// SC-40：固定 TCP port；只用 FakeSerialBackend 與原生 loopback。
    pub fn with_console_ports(port: u16) -> ServiceRig {
        Self::with_console_port_map(&[(BY_ID_A, port)], false)
    }

    /// J33：持續持有已綁定的原生 listener，移交 hub 前不釋放埠給其他測試。
    pub fn with_reserved_console_port(listener: Box<dyn sw_pal::console_pty::ConsoleListener>) -> ServiceRig {
        let port = listener.endpoint().rsplit(':').next().unwrap().parse().unwrap();
        Self::with_console_port_boot_rx_reserved(&[(BY_ID_A, port)], false, BY_ID_A,
            vec![(BY_ID_A.into(), sw_pal::traits::DeviceInfo {
                by_id: BY_ID_A.into(), real_path: REAL_A.into(), aliases: vec![], usb: None,
            })], b"", Some(listener)).0
    }

    /// SC-40：兩塊假板及可控 bind 失敗，不開啟真實序列埠。
    pub fn with_console_port_map(ports: &[(&str, u16)], fail: bool) -> ServiceRig {
        Self::with_console_port_devices(ports, fail, BY_ID_A, vec![(BY_ID_A.into(), sw_pal::traits::DeviceInfo {
            by_id: BY_ID_A.into(), real_path: REAL_A.into(), aliases: vec![], usb: None,
        })])
    }

    /// P8：同次掃描提供名稱證據；所有 UART 仍由 FakeSerialBackend 處理。
    pub fn with_console_port_devices(ports: &[(&str, u16)], fail: bool, target: &str, devices: Vec<(String, sw_pal::traits::DeviceInfo)>) -> ServiceRig {
        Self::with_console_port_boot_rx(ports, fail, target, devices, b"").0
    }

    /// P11：B 的首批 RX 在開埠前就已排入；回傳真正的 B 替身供確認 reader 已讀取。
    pub fn with_console_port_boot_rx(ports: &[(&str, u16)], fail: bool, target: &str,
        devices: Vec<(String, sw_pal::traits::DeviceInfo)>, boot_rx: &[u8]) -> (ServiceRig, FakeDevice) {
        Self::with_console_port_boot_rx_reserved(ports, fail, target, devices, boot_rx, None)
    }

    fn with_console_port_boot_rx_reserved(ports: &[(&str, u16)], fail: bool, target: &str,
        devices: Vec<(String, sw_pal::traits::DeviceInfo)>, boot_rx: &[u8],
        reserved: Option<Box<dyn sw_pal::console_pty::ConsoleListener>>) -> (ServiceRig, FakeDevice) {
        let factory = Arc::new(RigPtyFactory {
            fake: sw_pal::fakes::console::FakeConsoleFactory::new(ConsoleKind::TcpTelnet),
            created: Mutex::new(Vec::new()), native_tcp: true, native_com0com: false,
            serial_console: None, opened_serial_consoles: Mutex::new(Vec::new()),
            mux_failure: Mutex::new(None),
            reserved_listener: Mutex::new(reserved),
        });
        let mut options = ServiceRigBuildOptions::legacy(Some(factory), None, None, None, LoadedState::default(), None);
        for (by_id, port) in ports { options.console_ports.ports.insert((*by_id).into(), *port); }
        if fail { options.console.as_ref().unwrap().fake.fail_next_tcp_binds(2); }
        let serial = FakeSerialBackend::new();
        let mut board_b = None;
        for path in [REAL_A, REAL_B] {
            let device = serial.add_device(path);
            if path == REAL_B {
                device.push_rx_now(boot_rx);
                board_b = Some(device.clone());
            }
            install_shell_replies(&device);
            // P7／P8 反覆重連時，假 DUT 每次空行都回 prompt。
            device.on_tx_match("^$", Box::new(|_| b"root@t:/# ".to_vec()));
        }
        options.serial_backend = Some(serial);
        options.initial_devices = Some(devices.clone());
        let r = Self::build_with_code_identity_and_state_fs_and_observers(
            RigSpec { yaml: format!("{TEMPLATES}targets:\n{}", target_line("COM0", target)),
                devices: devices.iter().map(|(key, info)| (key.clone(), info.real_path.clone())).collect(), explicit_target_count: 1,
                allowlist: None, wait_ready: vec!["COM0".into()] },
            options, Arc::new(RigFs::default()), Vec::new());
        r.mgr.update_devices(&devices);
        (r, board_b.unwrap())
    }

    /// 原生 TCP listener 加 `windows.serial_console` map；測試可選擇 fake 或實際 com0com console 埠。
    pub fn with_native_tcp_console_and_serial_console(
        console_port: &str,
        peer_port: &str,
        native_com0com: bool,
    ) -> ServiceRig {
        let yaml = format!(
            "windows:\n  serial_console:\n    {BY_ID_A}: {{console_port: {console_port}, peer_port: {peer_port}}}\n"
        );
        let map = RuntimeConfig::from_text(Some(&yaml))
            .expect("測試 windows.serial_console YAML")
            .windows_serial_console()
            .expect("map 存在")
            .expect("測試 windows.serial_console 結構正確");
        Self::with_native_tcp_console_config(Some(map), native_com0com)
    }

    /// Fake TCP hub 與 fake com0com console；供不依賴實體 COM pair 的生命週期測試使用。
    pub fn with_fake_tcp_console_and_serial_console(
        console_port: &str,
        peer_port: &str,
    ) -> ServiceRig {
        let yaml = format!(
            "windows:\n  serial_console:\n    {BY_ID_A}: {{console_port: {console_port}, peer_port: {peer_port}}}\n"
        );
        let map = RuntimeConfig::from_text(Some(&yaml))
            .expect("測試 windows.serial_console YAML")
            .windows_serial_console()
            .expect("map 存在")
            .expect("測試 windows.serial_console 結構正確");
        let factory = Arc::new(RigPtyFactory {
            fake: sw_pal::fakes::console::FakeConsoleFactory::new(ConsoleKind::TcpTelnet),
            created: Mutex::new(Vec::new()),
            native_tcp: false,
            native_com0com: false,
            serial_console: Some(map),
            opened_serial_consoles: Mutex::new(Vec::new()),
            mux_failure: Mutex::new(None),
            reserved_listener: Mutex::new(None),
        });
        ServiceRig::build_with_console(
            RigSpec {
                yaml: format!(
                    "profiles:\n  t:\n    platform: passthrough\n    timeout_s: 2.0\nwindows:\n  serial_console:\n    {BY_ID_A}: {{console_port: {console_port}, peer_port: {peer_port}}}\ntargets:\n{}",
                    target_line("COM0", BY_ID_A)
                ),
                devices: vec![(BY_ID_A.into(), REAL_A.into())],
                explicit_target_count: 1,
                allowlist: None,
                wait_ready: Vec::new(),
            },
            Some(factory),
        )
    }

    /// issue 393：同次掃描的別名與初次拒絕開埠；所有 UART／console 都是記憶體替身。
    pub fn with_i393_serial_devices(target: &str, pairs: &[(&str, &str, &str)],
        devices: Vec<(String, DeviceInfo)>, fail_first: bool) -> ServiceRig {
        let map = sw_proto::config_types::SerialConsoleMap(pairs.iter().map(|(name, console, peer)| {
            ((*name).into(), sw_proto::config_types::SerialConsolePair {
                console_port: (*console).into(), peer_port: (*peer).into(),
            })
        }).collect());
        let factory = Arc::new(RigPtyFactory {
            fake: sw_pal::fakes::console::FakeConsoleFactory::new(ConsoleKind::TcpTelnet),
            created: Mutex::new(Vec::new()), native_tcp: false, native_com0com: false,
            serial_console: Some(map), opened_serial_consoles: Mutex::new(Vec::new()),
            mux_failure: Mutex::new(None),
            reserved_listener: Mutex::new(None),
        });
        if fail_first { factory.fake.fail_next_com0com(); }
        let mut options = ServiceRigBuildOptions::legacy(Some(factory), None,
            Some("/fake/bundle".into()), None, LoadedState::default(), None);
        let serial = FakeSerialBackend::new();
        let board_a = serial.add_device(REAL_A);
        let board_b = serial.add_device(REAL_B);
        options.serial_backend = Some(serial);
        options.initial_devices = Some(devices.clone());
        let mut rig = Self::build_with_code_identity_and_state_fs_and_observers(RigSpec {
            yaml: format!("profiles:\n  t:\n    platform: passthrough\ntargets:\n{}", target_line("COM0", target)),
            devices: devices.iter().map(|(name, info)| (name.clone(), info.real_path.clone())).collect(),
            explicit_target_count: 1, allowlist: None, wait_ready: Vec::new(),
        }, options, Arc::new(RigFs::default()), Vec::new());
        rig.devices.insert(REAL_A.into(), board_a);
        rig.devices.insert(REAL_B.into(), board_b);
        rig
    }

    /// Fake TCP hub 與 fake com0com，shell 假 DUT 可完成 force recover 的 reattach／READY 流程。
    pub fn with_fake_tcp_console_and_serial_console_shell(
        console_port: &str,
        peer_port: &str,
    ) -> ServiceRig {
        let yaml = format!(
            "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    ready_probe: \"echo __READY__${{nonce}}\"\n    timeout_s: 2.0\nwindows:\n  serial_console:\n    {BY_ID_A}: {{console_port: {console_port}, peer_port: {peer_port}}}\ntargets:\n{}",
            target_line("COM0", BY_ID_A)
        );
        let map = RuntimeConfig::from_text(Some(&yaml))
            .expect("測試 windows.serial_console YAML")
            .windows_serial_console()
            .expect("map 存在")
            .expect("測試 windows.serial_console 結構正確");
        let factory = Arc::new(RigPtyFactory {
            fake: sw_pal::fakes::console::FakeConsoleFactory::new(ConsoleKind::TcpTelnet),
            created: Mutex::new(Vec::new()),
            native_tcp: false,
            native_com0com: false,
            serial_console: Some(map),
            opened_serial_consoles: Mutex::new(Vec::new()),
            mux_failure: Mutex::new(None),
            reserved_listener: Mutex::new(None),
        });
        ServiceRig::build_with_console(
            RigSpec {
                yaml,
                devices: vec![(BY_ID_A.into(), REAL_A.into())],
                explicit_target_count: 1,
                allowlist: None,
                wait_ready: vec!["COM0".into()],
            },
            Some(factory),
        )
    }

    fn with_native_tcp_console_config(
        serial_console: Option<SerialConsoleMap>,
        native_com0com: bool,
    ) -> ServiceRig {
        let factory = Arc::new(RigPtyFactory {
            fake: sw_pal::fakes::console::FakeConsoleFactory::new(ConsoleKind::TcpTelnet),
            created: Mutex::new(Vec::new()),
            native_tcp: true,
            native_com0com,
            serial_console,
            opened_serial_consoles: Mutex::new(Vec::new()),
            mux_failure: Mutex::new(None),
            reserved_listener: Mutex::new(None),
        });
        ServiceRig::build_with_console(
            RigSpec {
                yaml: format!("{TEMPLATES}targets:\n{}", target_line("COM0", BY_ID_A)),
                devices: vec![(BY_ID_A.into(), REAL_A.into())],
                explicit_target_count: 1,
                allowlist: None,
                wait_ready: vec!["COM0".into()],
            },
            Some(factory),
        )
    }

    /// 公式 Q 測試台（BC-22 h4c6c）：既有測試台預設為 0，本測試台以 manager 的
    /// `set_line_quiet_formula_for_test` 明確注入各 session 的 `UartProfile` 公式值驗證 Q 機制（0.5.2 起與產品值相同）；
    /// 時鐘只由測試推進（threaded FakeClock，起點 0）。供「等待中的控制事件」與
    /// §5.3 Service／RPC 接線測試使用；既有測試台不受影響。
    pub fn build_formula_line_quiet(spec: RigSpec) -> ServiceRig {
        Self::build_formula_line_quiet_with_console(spec, None)
    }

    /// 同 [`ServiceRig::build_formula_line_quiet`]，另掛 PTY console 替身（human 輸入入口）。
    pub fn build_formula_line_quiet_with_pty_console(spec: RigSpec) -> ServiceRig {
        let console = Arc::new(RigPtyFactory {
            fake: sw_pal::fakes::console::FakeConsoleFactory::new(ConsoleKind::Pty),
            created: Mutex::new(Vec::new()),
            native_tcp: false,
            native_com0com: false,
            serial_console: None,
            opened_serial_consoles: Mutex::new(Vec::new()),
            mux_failure: Mutex::new(None),
            reserved_listener: Mutex::new(None),
        });
        Self::build_formula_line_quiet_with_console(spec, Some(console))
    }

    /// 時鐘只由測試推進（threaded FakeClock，起點 0），靜置覆寫維持既有測試台的 0。
    /// 供「產品期限不得被實時排程吃掉」的測試使用：等待者不會自行推進假時間，期限只隨測試的 `clock.advance` 到期
    ///（非 threaded 時鐘的等待者每約 5 ms 實時自行推進 10 ms，主機忙時期限會在證據到齊前耗盡，issue 358）。
    pub fn build_controlled_clock(spec: RigSpec) -> ServiceRig {
        let mut options = ServiceRigBuildOptions::legacy(
            None,
            None,
            Some("/fake/bundle".to_string()),
            None,
            LoadedState::default(),
            None,
        );
        options.controlled_clock = true;
        Self::build_with_code_identity_and_state_fs(spec, options, Arc::new(RigFs::default()))
    }

    fn build_formula_line_quiet_with_console(
        spec: RigSpec,
        console: Option<Arc<RigPtyFactory>>,
    ) -> ServiceRig {
        let mut options = ServiceRigBuildOptions::legacy(
            console,
            None,
            Some("/fake/bundle".to_string()),
            None,
            LoadedState::default(),
            None,
        );
        options.line_quiet_override = RigLineQuiet::Formula;
        options.controlled_clock = true;
        Self::build_with_code_identity_and_state_fs(spec, options, Arc::new(RigFs::default()))
    }

    fn build_with_console(spec: RigSpec, console: Option<Arc<RigPtyFactory>>) -> ServiceRig {
        ServiceRig::build_with_code_identity(
            spec,
            console,
            None,
            Some("/fake/bundle".to_string()),
            None,
            LoadedState::default(),
            None,
        )
    }

    /// 以指定序列埠後端建構 rig；`None` 沿用預設 FakeSerialBackend。
    pub fn build_with_serial_backend(
        spec: RigSpec,
        serial_backend: Option<Arc<dyn SerialBackend>>,
    ) -> ServiceRig {
        ServiceRig::build_with_code_identity(
            spec,
            None,
            None,
            Some("/fake/bundle".to_string()),
            serial_backend,
            LoadedState::default(),
            None,
        )
    }

    /// 以真正的作業系統序列埠後端建構 rig（真 PTY）。reader 閒置時停在 OS 的 poll 裡，靜止判定看不出它在等待，
    /// 所以整個 rig 期間不列入；要確認收到的資料時改等明確事件。
    pub fn build_with_native_serial_backend(
        spec: RigSpec,
        serial_backend: Arc<dyn SerialBackend>,
    ) -> ServiceRig {
        let clock = FakeClock::new();
        // 守衛隨時鐘存活：rig 沒有「不再使用真後端」的時點。
        std::mem::forget(clock.settle_tracker().exclude("reader "));
        Self::build_with_code_identity_and_observers_and_clock(
            spec,
            None,
            None,
            Some("/fake/bundle".to_string()),
            Some(serial_backend),
            LoadedState::default(),
            None,
            Vec::new(),
            Some(clock),
            RigPathStyle::Posix,
        )
    }

    /// 以原生 loopback TCP console、指定 FakeSerialBackend 與測試環境建構 rig。
    pub fn build_with_native_tcp_console_and_serial_backend(
        spec: RigSpec,
        env: Arc<FakeEnv>,
        serial_backend: Arc<dyn SerialBackend>,
    ) -> ServiceRig {
        let factory = Arc::new(RigPtyFactory {
            fake: sw_pal::fakes::console::FakeConsoleFactory::new(ConsoleKind::TcpTelnet),
            created: Mutex::new(Vec::new()),
            native_tcp: true,
            native_com0com: false,
            serial_console: None,
            opened_serial_consoles: Mutex::new(Vec::new()),
            mux_failure: Mutex::new(None),
            reserved_listener: Mutex::new(None),
        });
        ServiceRig::build_with_code_identity(
            spec,
            Some(factory),
            None,
            Some("/fake/bundle".to_string()),
            Some(serial_backend),
            LoadedState::default(),
            Some(env),
        )
    }

    fn build_with_code_identity(
        spec: RigSpec,
        console: Option<Arc<RigPtyFactory>>,
        code_fingerprint: Option<String>,
        code_path: Option<String>,
        serial_backend: Option<Arc<dyn SerialBackend>>,
        loaded: LoadedState,
        env: Option<Arc<FakeEnv>>,
    ) -> ServiceRig {
        Self::build_with_code_identity_and_state_fs(
            spec,
            ServiceRigBuildOptions::legacy(
                console,
                code_fingerprint,
                code_path,
                serial_backend,
                loaded,
                env,
            ),
            Arc::new(RigFs::default()),
        )
    }

    /// 以既有的 state filesystem 重建 service，模擬同一 state.json 下的 daemon 重啟。
    pub fn build_with_state_fs(spec: RigSpec, fs: Arc<RigFs>) -> ServiceRig {
        let (loaded, _) = sw_core::state_store::load_state(Path::new(STATE_PATH), fs.as_ref())
            .expect("同一 state filesystem 內的 state.json 應可重載");
        Self::build_with_code_identity_and_state_fs(
            spec,
            ServiceRigBuildOptions::legacy(
                None,
                None,
                Some("/fake/bundle".to_string()),
                None,
                loaded,
                None,
            ),
            fs,
        )
    }

    fn build_with_code_identity_and_state_fs(
        spec: RigSpec,
        options: ServiceRigBuildOptions,
        fs: Arc<RigFs>,
    ) -> ServiceRig {
        Self::build_with_code_identity_and_state_fs_and_observers(
            spec,
            options,
            fs,
            Vec::new(),
        )
    }

    fn build_with_code_identity_and_observers(
        spec: RigSpec,
        console: Option<Arc<RigPtyFactory>>,
        code_fingerprint: Option<String>,
        code_path: Option<String>,
        serial_backend: Option<Arc<dyn SerialBackend>>,
        loaded: LoadedState,
        env: Option<Arc<FakeEnv>>,
        observers: Vec<Arc<dyn sw_core::uart_bridge::RxObserver>>,
        paths: RigPathStyle,
    ) -> ServiceRig {
        Self::build_with_code_identity_and_state_fs_and_observers(
            spec,
            ServiceRigBuildOptions {
                paths,
                ..ServiceRigBuildOptions::legacy(
                    console,
                    code_fingerprint,
                    code_path,
                    serial_backend,
                    loaded,
                    env,
                )
            },
            Arc::new(RigFs::default()),
            observers,
        )
    }

    fn build_with_code_identity_and_observers_and_clock(
        spec: RigSpec,
        console: Option<Arc<RigPtyFactory>>,
        code_fingerprint: Option<String>,
        code_path: Option<String>,
        serial_backend: Option<Arc<dyn SerialBackend>>,
        loaded: LoadedState,
        env: Option<Arc<FakeEnv>>,
        observers: Vec<Arc<dyn sw_core::uart_bridge::RxObserver>>,
        clock: Option<Arc<FakeClock>>,
        paths: RigPathStyle,
    ) -> ServiceRig {
        Self::build_with_code_identity_and_state_fs_and_observers(
            spec,
            ServiceRigBuildOptions {
                clock,
                paths,
                ..ServiceRigBuildOptions::legacy(
                    console,
                    code_fingerprint,
                    code_path,
                    serial_backend,
                    loaded,
                    env,
                )
            },
            Arc::new(RigFs::default()),
            observers,
        )
    }

    fn build_with_code_identity_and_state_fs_and_observers(
        spec: RigSpec,
        options: ServiceRigBuildOptions,
        fs: Arc<RigFs>,
        observers: Vec<Arc<dyn sw_core::uart_bridge::RxObserver>>,
    ) -> ServiceRig {
        let ServiceRigBuildOptions {
            console,
            code_fingerprint,
            code_path,
            serial_backend,
            loaded,
            env,
            paths,
            clock,
            line_quiet_override,
            controlled_clock,
            console_ports,
            initial_devices,
        } = options;
        let env = env.unwrap_or_else(|| Arc::new(FakeEnv::default()));
        let serial = FakeSerialBackend::new();
        let mut devices = BTreeMap::new();
        let mut snapshot = Vec::new();
        for (by_id, real) in &spec.devices {
            let dev = serial.add_device(real);
            install_shell_replies(&dev);
            devices.insert(real.clone(), dev);
            snapshot.push((
                by_id.clone(),
                DeviceInfo {
                    usb: None,
                    by_id: by_id.clone(),
                    real_path: real.clone(),
                    aliases: Vec::new(),
                },
            ));
        }
        if let Some(initial) = initial_devices { snapshot = initial; }
        let profile_fs = MemProfileFs::new(spec.yaml, paths);
        let load = load_profiles(profile_fs.dir, &profile_fs).expect("測試 YAML 應可載入");
        let wfs = FakeWalFs::new();
        let clock = clock.unwrap_or_else(|| {
            if controlled_clock {
                FakeClock::at(0, 0)
            } else {
                FakeClock::new()
            }
        });
        // T1：測試執行緒每次推進假時鐘之前都先等到靜止；刻意不等者用 `advance_now` 並註明窗口由什麼保證。
        clock.settle_on_advance();
        let wal = Arc::new(WalWriter::open(
            WalConfig {
                dir: PathBuf::from(WAL_DIR),
                rotate_bytes: 67_108_864,
            },
            wfs.clone(),
            clock.clone(),
        ));
        let registry = CommandRegistry::new();
        let excl = Arc::new(RigExcl::default());
        let manager_serial: Arc<dyn SerialBackend> =
            serial_backend.unwrap_or_else(|| serial.clone());
        let mut caps = sw_pal::fakes::posix_caps();
        caps.com0com_console = console
            .as_ref()
            .is_some_and(|factory| factory.serial_console.is_some());
        let stderr_lines = Arc::new(Mutex::new(Vec::new()));
        let mgr = SessionManager::new(ManagerDeps {
            serial: manager_serial,
            uart_excl: excl.clone(),
            console: match &console {
                Some(f) => f.clone() as Arc<dyn ConsoleTransportFactory>,
                None => Arc::new(RigConsole),
            },
            console_ports,
            windows_serial_console: console
                .as_ref()
                .and_then(|factory| factory.serial_console.clone()),
            caps,
            wal: wal.clone(),
            registry: registry.clone(),
            state: StateStore::spawn_settled(PathBuf::from(STATE_PATH), fs.clone(), clock.settle_tracker()),
            loaded,
            load,
            clock: clock.clone(),
            env: env.clone(),
            fs: fs.clone(),
            warn: {
                let lines = stderr_lines.clone();
                Arc::new(move |line: String| {
                    if WARN_VIA_DAEMON_LOG.load(std::sync::atomic::Ordering::SeqCst) {
                        // 同產品 `daemon_main` 的 warn 路由：寫進已安裝的記錄檔 sink 與 stderr 寫入端。
                        sw_core::daemon_log::line(sw_core::daemon_log::Level::Warning, &line);
                    }
                    lines.lock().unwrap_or_else(|e| e.into_inner()).push(line)
                })
            },
            device_dirs: sw_core::device_declaration::DeviceDirs {
                by_id_dir: "/s/by-id".to_string(),
                by_path_dir: "/s/by-path".to_string(),
            },
            defer_override_warnings_to_first_scan: false,
        });
        let procs = FakeProcScan::new(Vec::new());
        for observer in observers {
            mgr.add_rx_observer(observer);
        }
        // 既有測試台使用可控時鐘；只消除靜置時間資格，保留候選判定語意。
        // 公式 Q 測試台（`RigLineQuiet::Formula`）須在建立 bridge 前設定。
        match line_quiet_override {
            RigLineQuiet::Fixed(value) => mgr.set_line_quiet_override_for_test(Some(value)),
            RigLineQuiet::Formula => mgr.set_line_quiet_formula_for_test(),
        }
        mgr.update_devices(&snapshot);
        mgr.bootstrap_attach();
        let svc = Arc::new(Service::new(ServiceDeps {
            manager: mgr.clone(),
            wal: wal.clone(),
            registry: registry.clone(),
            procs: procs.clone(),
            version: RIG_VERSION.to_string(),
            code_fingerprint,
            code_path: code_path.or_else(|| Some("/fake/bundle".to_string())),
            started_at: RIG_STARTED_AT.to_string(),
            explicit_target_count: spec.explicit_target_count,
            test_device_allowlist: spec.allowlist,
            pid: RIG_PID,
        }));
        let progress = track_progress(&clock, &wal, &fs, &devices);
        let rig = ServiceRig {
            svc,
            mgr,
            wal,
            wfs,
            fs,
            clock,
            procs,
            excl,
            registry,
            devices,
            version: RIG_VERSION.to_string(),
            env,
            stderr_lines,
            console,
            flash: None,
            _progress: progress,
        };
        for com in &spec.wait_ready {
            rig.wait_state(com, "READY");
        }
        if !rig.clock.is_threaded() {
            // 動態偵測的 attach worker 在探測等待中自行推進假時鐘，停在等待點時算閒：靜止不代表偵測已完成。
            // 這種時鐘下 worker 一定會自行走完，先等它們結束（刻意停住的開埠除外），測試才從固定的狀態開始。
            wait_until("建置期間的 attach worker 結束", || {
                rig.clock
                    .settle_tracker()
                    .running_units("attach ", sw_pal::traits::Clock::mono_ns(&*rig.clock))
                    .is_empty()
            });
        }
        rig.settle();
        rig
    }

    /// FakeSerial 單一 shell target（COM0，`t:COM0`）已 READY。
    pub fn ready_shell() -> ServiceRig {
        ServiceRig::build(RigSpec {
            yaml: format!("{TEMPLATES}targets:\n{}", target_line("COM0", BY_ID_A)),
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: 1,
            allowlist: None,
            wait_ready: vec!["COM0".into()],
        })
    }

    /// 指定 daemon 啟動快照的指紋與 bundle root，供健康狀態與一般 RPC 對齊測試使用。
    pub fn ready_shell_with_code_identity(
        code_fingerprint: Option<&str>,
        code_path: Option<&str>,
    ) -> ServiceRig {
        ServiceRig::build_with_code_identity(
            RigSpec {
                yaml: format!("{TEMPLATES}targets:\n{}", target_line("COM0", BY_ID_A)),
                devices: vec![(BY_ID_A.into(), REAL_A.into())],
                explicit_target_count: 1,
                allowlist: None,
                wait_ready: vec!["COM0".into()],
            },
            None,
            code_fingerprint.map(str::to_string),
            code_path.map(str::to_string),
            None,
            LoadedState::default(),
            None,
        )
    }

    /// 兩個 shell target（COM0＝usb-A、COM1＝usb-B），裝置快照刻意以 usb-B 先列舉。
    pub fn two_shells() -> ServiceRig {
        ServiceRig::build(RigSpec {
            yaml: format!(
                "{TEMPLATES}targets:\n{}{}",
                target_line("COM1", BY_ID_B),
                target_line("COM0", BY_ID_A)
            ),
            devices: vec![
                (BY_ID_B.into(), REAL_B.into()),
                (BY_ID_A.into(), REAL_A.into()),
            ],
            explicit_target_count: 2,
            allowlist: None,
            wait_ready: vec!["COM0".into(), "COM1".into()],
        })
    }

    /// `ready_shell` 加上已啟用的 OD-11 allowlist（`source: env`）。
    pub fn with_allowlist(coms: &[&str]) -> ServiceRig {
        ServiceRig::build(RigSpec {
            yaml: format!("{TEMPLATES}targets:\n{}", target_line("COM0", BY_ID_A)),
            devices: vec![(BY_ID_A.into(), REAL_A.into())],
            explicit_target_count: 1,
            allowlist: Some(TestAllowlist {
                enabled: true,
                coms: coms.iter().map(|c| c.to_string()).collect(),
                source: "env",
                rejected_reason: None,
            }),
            wait_ready: vec!["COM0".into()],
        })
    }

    /// 只有模板（無 explicit target）；`devices` 為動態裝置快照（可為空）。
    pub fn templates_only(devices: &[(&str, &str)]) -> ServiceRig {
        ServiceRig::build(RigSpec {
            yaml: TEMPLATES.to_string(),
            devices: devices
                .iter()
                .map(|(b, r)| (b.to_string(), r.to_string()))
                .collect(),
            explicit_target_count: 0,
            allowlist: None,
            wait_ready: Vec::new(),
        })
    }

    /// 設定環境變數（憑證與 console unlock 測試使用）。
    pub fn set_env(&self, key: &str, value: &str) {
        self.env
            .vars
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string(), value.to_string());
    }

    /// 呼叫 `Service::rpc`（`params_json` 為 JSON 物件文字）；`Err` 時 panic。
    pub fn call(&self, method: &str, params_json: &str) -> PyDict {
        match self.call_raw(method, params_json) {
            Ok(d) => d,
            Err(e) => panic!("{method} 應回字典，實際 Err({})", e.message),
        }
    }

    /// 呼叫 `Service::rpc` 並預期 `Err(PyErr)`（framing 轉 `EXCEPTION`）。
    pub fn call_err(&self, method: &str, params_json: &str) -> PyErr {
        match self.call_raw(method, params_json) {
            Ok(d) => panic!(
                "{method} 應回 Err，實際 {}",
                pyjson::dumps(&PyValue::Dict(d), &pyjson::RPC_WIRE)
            ),
            Err(e) => e,
        }
    }

    pub fn call_raw(&self, method: &str, params_json: &str) -> Result<PyDict, PyErr> {
        let params = match pyjson::loads(params_json).expect("params 應為合法 JSON") {
            PyValue::Dict(d) => d,
            other => panic!("params 應為 object：{other:?}"),
        };
        self.svc.rpc(method, &params)
    }

    /// 副作用指紋：(WAL seq, state.json 內容, UART 寫入次數總和)。
    pub fn side_effect_fingerprint(&self) -> (u64, Vec<u8>, usize) {
        (
            self.wal.current_seq(),
            self.fs.bytes(STATE_PATH),
            self.devices.values().map(FakeDevice::write_calls).sum(),
        )
    }

    pub fn release_commit_receipt(&self) -> crossbeam_channel::Receiver<()> {
        let (committed, receipt) = crossbeam_channel::unbounded();
        self.mgr
            .set_persist_observer(Arc::new(ReleaseCommitReceipt { committed }));
        receipt
    }

    pub fn wal_row_count_since(
        &self,
        after_seq: u64,
        com: &str,
        dir: &str,
        source: &str,
        payload_b64: &str,
    ) -> usize {
        self.wal
            .tail_raw_with_meta(Some(i128::from(after_seq)), Some(com), 10_000)
            .expect("讀 WAL")
            .0
            .iter()
            .filter(|row| {
                row.get("dir").and_then(PyValue::as_str) == Some(dir)
                    && row.get("source").and_then(PyValue::as_str) == Some(source)
                    && row.get("payload_b64").and_then(PyValue::as_str) == Some(payload_b64)
            })
            .count()
    }

    /// 等待背景寫入（state.json sticky 持久化、WAL META）穩定。
    ///
    /// 測試決定性（二）T1／T5：以靜止判定（actor、reader、TX、op lane、login、開埠與持久化工作者、state store 都停在
    /// 等待點）取代「150 ms 內沒有新寫入」的固定睡眠；靜止前後的寫入計數相同才返回（安全網見 T2）。
    ///
    /// 限制：靜止只代表「目前假時刻沒有待處理的工作」。非 threaded 時鐘下，停在自推等待裡的執行緒（例如動態偵測、
    /// 登入探測）算閒，返回時它的流程可能還沒走完；custody、event dispatcher、MCU probe 與測試自建的執行緒也不在
    /// 追蹤範圍。要等某個流程的結果，請用 [`wait_until`] 等該結果本身。
    pub fn settle(&self) {
        // T2：寫入計數又變了代表仍有進展，重等一次靜止；卡住由內層的靜止等待判定（列出尚未處理完的項目）。
        // 這裡只以總上限攔「每次靜止之後又有新寫入」的活鎖。
        let deadline = Instant::now() + SETTLE_HARD_LIMIT;
        loop {
            let before = (self.fs.writes(), self.wal.current_seq());
            self.clock.settle("ServiceRig::settle");
            let after = (self.fs.writes(), self.wal.current_seq());
            if after == before {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "ServiceRig::settle：{SETTLE_HARD_LIMIT:?} 內寫入計數持續變動（state 寫入, WAL seq）{before:?} → {after:?}"
            );
        }
    }

    /// selector 的 session 公開欄位（`session.get_state`）；查無回 None。
    pub fn session(&self, sel: &str) -> Option<PyDict> {
        let r = self
            .svc
            .rpc(
                "session.get_state",
                &sw_proto::pydict! { "selector" => sel },
            )
            .ok()?;
        match r.get("session") {
            Some(PyValue::Dict(s)) => Some(s.clone()),
            _ => None,
        }
    }

    pub fn wait_state(&self, sel: &str, state: &str) {
        // 上限與 `wait_until` 相同（10 s 實時安全網，自最後一次進展起算）；逾時時附上 session 列（state、last_error、重探欄位）、
        // 假時鐘與 daemon stderr 尾段，供定位「卡在哪個狀態、假時間是否已耗盡登入期限」（issue 352）。
        let limit = Duration::from_secs(10);
        let mut deadline = ProgressDeadline::new(limit);
        loop {
            let row = self.session(sel);
            if row
                .as_ref()
                .and_then(|s| s.get("state").and_then(PyValue::as_str))
                == Some(state)
            {
                return;
            }
            if deadline.expired() {
                let row = row.map(|s| sw_proto::pyjson::dumps_dict(&s, &sw_proto::pyjson::RPC_WIRE));
                let stderr_tail = {
                    let lines = self.stderr_lines.lock().unwrap_or_else(|e| e.into_inner());
                    lines[lines.len().saturating_sub(10)..].to_vec()
                };
                panic!(
                    "等待逾時（{limit:?} 內沒有進展）：{sel} state={state}；clock_ns={}；session={row:?}；stderr 尾段={stderr_tail:?}",
                    sw_pal::traits::Clock::mono_ns(&*self.clock),
                );
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn device(&self, real_path: &str) -> &FakeDevice {
        self.devices.get(real_path).expect("未登錄的裝置")
    }

    /// ConsoleHub 各 socket ring 的排隊 bytes 與累計丟棄 bytes。
    pub fn console_hub_diagnostics(&self, selector: &str) -> Vec<(String, usize, u64)> {
        self.mgr.console_hub_diagnostics(selector)
    }
}

/// 自 `tests/acceptance/slice21_scope.yaml` 取出 `deferred_methods` 的 method 名稱（依檔案順序）。
pub fn deferred_methods(yaml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in yaml.lines() {
        if line.starts_with("deferred_methods:") {
            inside = true;
            continue;
        }
        if !inside {
            continue;
        }
        let Some(rest) = line.trim_start().strip_prefix("- {method:") else {
            if !line.starts_with(' ') && !line.trim().is_empty() {
                break;
            }
            continue;
        };
        let name = rest.split(',').next().unwrap_or("").trim().to_string();
        out.push(name);
    }
    out
}

// ---------------------------------------------------------------------------
// P8 Task 10：flash 端點 rig（`mcu_rpc.rs`；計畫 09 Task 10 的 `ServiceRig`＋fake 平台）
// ---------------------------------------------------------------------------

/// TI SBL 的 auto-baud sync 與 ACK（`tests/contract_blackbox/fakemcu.py`）。
pub const MCU_SYNC: &[u8] = b"\x55\x55";
pub const MCU_ACK: &[u8] = b"\x00\xcc";
/// flash rig 的端點 symlink（記憶體替身；對應 `RUN_DIR/dev/ttyMCU`）。
pub const FLASH_LINK: &str = "/fake/run/dev/ttyMCU";
/// 不在裝置快照中的 by-id（該 target 停 DETACHED）。
pub const BY_ID_C: &str = "/s/by-id/usb-C";

/// shell 模板 `t`＋passthrough 模板 `m`（`m` 非 command_capable，為 flash 偵測候選）。
pub const FLASH_TEMPLATES: &str = "profiles:\n  t:\n    platform: shell\n    prompt_regex: '(?m)^root@t:.*# '\n    timeout_s: 2.0\n  m:\n    platform: passthrough\n    prompt_regex: '(?m)^MCU> '\n    ready_probe: ''\n";

/// flash rig 裝置的假 DUT 行為。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DevKind {
    /// shell 假 DUT（`install_shell_replies`）。
    Shell,
    /// MCU 線：已確認 TX 出現 [`MCU_SYNC`] 時回一次 [`MCU_ACK`]。
    Mcu,
    /// 不回任何 bytes。
    Silent,
}

/// `ServiceRig::with_flash` 的組裝選項。
pub struct FlashSetup {
    /// profiles.yaml 全文（通常為 [`FLASH_TEMPLATES`]＋`targets:`）。
    pub yaml: String,
    /// 裝置快照（by_id, 實體路徑, 行為；依列舉順序）。
    pub devices: Vec<(String, String, DevKind)>,
    /// `Platform.caps.flash_endpoint`（false＝Windows／無端點：`FlashEndpoint::start` 回 `Ok(None)`）。
    pub caps_flash: bool,
    /// coordinator 的 Clock（manager 仍用 rig 的 FakeClock）。
    pub coord_clock: Arc<dyn sw_pal::traits::Clock>,
    /// 等待 (COM, state) 成立後才回傳。
    pub wait_states: Vec<(String, String)>,
}

/// `FlashSetup.yaml` 的 `targets:` 一列。
pub fn flash_target_line(com: &str, profile: &str, by_id: &str) -> String {
    format!("  - {{com: {com}, profile: {profile}, device_by_id: {by_id}}}\n")
}

/// 端點 PTY 的 console 工廠替身：`create_pty` 的 master 為 `FakeConsoleIo`（測試端以 `FakeConsoleHandle` 扮演
/// flasher：`push_rx`＝flasher 寫入、`take_tx`＝寫給 flasher 的 bytes），slave 路徑沿用 `FakeConsoleFactory` 的
/// `/fake/pts/<n>`；`link`／`unlink` 記錄於記憶體表（`fail_link` 時 `link` 回錯）。其餘方法委派 `FakeConsoleFactory`。
pub struct RigFlashConsole {
    fake: sw_pal::fakes::console::FakeConsoleFactory,
    masters: Mutex<Vec<sw_pal::fakes::console::FakeConsoleHandle>>,
    links: Mutex<BTreeMap<PathBuf, String>>,
    fail_link: std::sync::atomic::AtomicBool,
    /// 每次 `link` 呼叫時的回呼（daemon 測試記錄啟動序用）。
    on_link: Mutex<Option<Box<dyn Fn(&Path) + Send + Sync>>>,
}

impl RigFlashConsole {
    pub fn new() -> Arc<RigFlashConsole> {
        Arc::new(RigFlashConsole {
            fake: sw_pal::fakes::console::FakeConsoleFactory::new(ConsoleKind::Pty),
            masters: Mutex::new(Vec::new()),
            links: Mutex::new(BTreeMap::new()),
            fail_link: std::sync::atomic::AtomicBool::new(false),
            on_link: Mutex::new(None),
        })
    }

    /// 之後的 `link` 一律回 `[Errno 20] Not a directory`（模擬端點目錄不可建立）。
    pub fn fail_link(&self) {
        self.fail_link
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    pub fn set_on_link(&self, f: Box<dyn Fn(&Path) + Send + Sync>) {
        *self.on_link.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    }

    /// 目前的 symlink 表（link 路徑 → slave 路徑）。
    pub fn links(&self) -> BTreeMap<PathBuf, String> {
        self.links.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// `create_pty` 次數。
    pub fn pty_count(&self) -> usize {
        self.masters.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// 最近一次 `create_pty` 的 master 對端（flasher 視角）。
    pub fn flasher(&self) -> sw_pal::fakes::console::FakeConsoleHandle {
        self.masters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .last()
            .cloned()
            .expect("端點 PTY 尚未建立")
    }
}

impl ConsoleTransportFactory for RigFlashConsole {
    fn kind(&self) -> ConsoleKind {
        ConsoleKind::Pty
    }
    fn create_pty(&self) -> PalResult<sw_pal::PtyPair> {
        let mut pair = self
            .fake
            .pty_pair_from(sw_pal::fakes::console::FakeIo::unbounded());
        let (master, handle) = sw_pal::fakes::console::FakeConsoleIo::new();
        pair.master = Box::new(master);
        self.masters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(handle);
        Ok(pair)
    }
    fn bind_tcp_console(&self) -> PalResult<Box<dyn sw_pal::console_pty::ConsoleListener>> {
        self.fake.bind_tcp_console()
    }
    fn held_slave_paths(&self) -> Option<std::collections::HashSet<String>> {
        self.fake.held_slave_paths()
    }
    fn slave_path_exists(&self, path: &str) -> bool {
        self.fake.slave_path_exists(path)
    }
    fn new_mux(&self) -> PalResult<Box<dyn sw_pal::console_mux::ConsoleMux>> {
        self.fake.new_mux()
    }
    fn link(&self, slave_path: &str, link: &Path) -> PalResult<()> {
        if self.fail_link.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(PalError::from_errno(20));
        }
        self.links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(link.to_path_buf(), slave_path.to_string());
        if let Some(f) = self
            .on_link
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            f(link);
        }
        Ok(())
    }
    fn unlink(&self, link: &Path) -> PalResult<()> {
        self.links
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(link);
        Ok(())
    }
    fn tty_setraw(&self, _slave: &sw_pal::console_pty::PtySlaveRef) -> PalResult<()> {
        Ok(())
    }
    fn tcgetattr_speed(
        &self,
        _slave: &sw_pal::console_pty::PtySlaveRef,
    ) -> PalResult<sw_pal::console_pty::TermSpeed> {
        Err(PalError::plain(PalErrorKind::Io, "tcgetattr failed"))
    }
}

/// `with_flash` 的 flash 端點組件。
pub struct FlashParts {
    pub state: Arc<sw_daemon::service::FlashState>,
    pub coord: Arc<sw_core::flash_endpoint::FlashCoordinator>,
    pub console: Arc<RigFlashConsole>,
}

/// 不做任何事的喚醒器（`EndpointShutdown` 的初始 waker；端點 master 的 waker 由 `FlashEndpoint::start` 另登記）。
struct NoWake;

impl sw_pal::traits::IoWaker for NoWake {
    fn wake(&self) {}
}

impl ServiceRig {
    /// P8 Task 10：真 `SessionManager`＋真 `FlashCoordinator`＋真 `FlashEndpoint`（記憶體 PTY），以
    /// `Service::attach_flash` 掛上（與 daemon_main 同序：coordinator 先於 bootstrap attach 建立——RX observer 於 bridge
    /// 建立時取快照；端點於 bootstrap attach 之後才 start）。
    pub fn with_flash(setup: FlashSetup) -> ServiceRig {
        use sw_core::flash_endpoint::{
            EndpointShutdown, FlashCoordinator, FlashEndpoint, ENDPOINT_GRACE,
        };
        use sw_core::mcu_patterns::McuPatternRegistry;

        let serial = FakeSerialBackend::new();
        let mut devices = BTreeMap::new();
        let mut snapshot = Vec::new();
        for (by_id, real, kind) in &setup.devices {
            let dev = serial.add_device(real);
            match kind {
                DevKind::Shell => install_shell_replies(&dev),
                DevKind::Mcu => dev.on_tx_reply(MCU_SYNC, MCU_ACK),
                DevKind::Silent => {}
            }
            devices.insert(real.clone(), dev);
            snapshot.push((
                by_id.clone(),
                DeviceInfo {
                    usb: None,
                    by_id: by_id.clone(),
                    real_path: real.clone(),
                    aliases: Vec::new(),
                },
            ));
        }
        let load = load_profiles(PROFILE_DIR, &MemProfileFs::new(setup.yaml, RigPathStyle::Posix))
            .expect("測試 YAML 應可載入");
        let explicit_target_count = load.profiles.len();
        let fs = Arc::new(RigFs::default());
        let wfs = FakeWalFs::new();
        let clock = FakeClock::new();
        let wal = Arc::new(WalWriter::open(
            WalConfig {
                dir: PathBuf::from(WAL_DIR),
                rotate_bytes: 67_108_864,
            },
            wfs.clone(),
            clock.clone(),
        ));
        let registry = CommandRegistry::new();
        let excl = Arc::new(RigExcl::default());
        let mgr = SessionManager::new(ManagerDeps {
            serial: serial.clone(),
            uart_excl: excl.clone(),
            console: Arc::new(RigConsole),
            caps: sw_pal::fakes::posix_caps(),
            console_ports: Default::default(),
            windows_serial_console: None,
            wal: wal.clone(),
            registry: registry.clone(),
            state: StateStore::spawn_settled(PathBuf::from(STATE_PATH), fs.clone(), clock.settle_tracker()),
            loaded: LoadedState::default(),
            load,
            clock: clock.clone(),
            env: Arc::new(FakeEnv::default()),
            fs: fs.clone(),
            warn: Arc::new(|_msg: String| {}),
            device_dirs: sw_core::device_declaration::DeviceDirs {
                by_id_dir: "/s/by-id".to_string(),
                by_path_dir: "/s/by-path".to_string(),
            },
            defer_override_warnings_to_first_scan: false,
        });
        let console = RigFlashConsole::new();
        let coord = FlashCoordinator::new(
            mgr.clone(),
            Arc::new(McuPatternRegistry::default_registry()),
            setup.coord_clock.clone(),
            excl.clone(),
            console.clone(),
            EndpointShutdown::new(Arc::new(NoWake)),
        );
        let procs = FakeProcScan::new(Vec::new());
        // 此 flash 測試台同樣使用可控時鐘，必須在建立 bridge 前設定。
        mgr.set_line_quiet_override_for_test(Some(0));
        mgr.update_devices(&snapshot);
        mgr.bootstrap_attach();
        for (com, state) in &setup.wait_states {
            let m = mgr.clone();
            wait_until(&format!("{com} state={state}"), || {
                m.list_sessions().iter().any(|s| {
                    s.get("com").and_then(PyValue::as_str) == Some(com.as_str())
                        && s.get("state").and_then(PyValue::as_str) == Some(state.as_str())
                })
            });
        }
        let mut caps = sw_pal::fakes::posix_caps();
        caps.flash_endpoint = setup.caps_flash;
        let pal = sw_pal::fakes::platform()
            .console(console.clone())
            .caps(caps)
            .build();
        let endpoint =
            FlashEndpoint::start(&pal, Path::new(FLASH_LINK), coord.clone(), ENDPOINT_GRACE)
                .expect("FlashEndpoint::start");
        let svc = Arc::new(Service::new(ServiceDeps {
            manager: mgr.clone(),
            wal: wal.clone(),
            registry: registry.clone(),
            procs: procs.clone(),
            version: RIG_VERSION.to_string(),
            // 與 `ServiceRig::build` 同一預設程式碼身分（無指紋、bundle root＝`/fake/bundle`）。
            code_fingerprint: None,
            code_path: Some("/fake/bundle".to_string()),
            started_at: RIG_STARTED_AT.to_string(),
            explicit_target_count,
            test_device_allowlist: None,
            pid: RIG_PID,
        }));
        let state = sw_daemon::service::FlashState::new(coord.clone(), endpoint);
        assert!(svc.attach_flash(state.clone()), "attach_flash 第一次應成功");
        // P8 Task 14：flash sync-probe 與 RPC 分派共用 Service 的 admission 邊界（同 daemon_main 組裝）。
        assert!(
            coord.set_admission(svc.admission().clone()),
            "set_admission 第一次應成功"
        );
        let progress = track_progress(&clock, &wal, &fs, &devices);
        let rig = ServiceRig {
            svc,
            mgr,
            wal,
            wfs,
            fs,
            clock,
            procs,
            excl,
            registry,
            devices,
            version: RIG_VERSION.to_string(),
            env: Arc::new(FakeEnv::default()),
            stderr_lines: Arc::default(),
            console: None,
            flash: Some(FlashParts {
                state,
                coord,
                console,
            }),
            _progress: progress,
        };
        rig.settle();
        rig
    }

    fn flash_parts(&self) -> &FlashParts {
        self.flash.as_ref().expect("此 rig 未以 with_flash 建立")
    }

    /// flasher 對 `/dev/ttyMCU` 寫入（端點 master 變可讀）。
    pub fn flasher_write(&self, bytes: &[u8]) {
        self.flash_parts().console.flasher().push_rx(bytes);
    }

    /// 端點寫給 flasher 的 bytes（讀走）。
    pub fn flasher_take(&self) -> Vec<u8> {
        self.flash_parts().console.flasher().take_tx()
    }

    /// coordinator 送出的 flash 事件種類（依序，`"FlashSyncProbeStart"` 等）與 COM。
    pub fn flash_events(&self) -> Vec<(String, &'static str)> {
        self.flash_parts()
            .coord
            .flash_events_for_test()
            .into_iter()
            .map(|e| (e.com, e.kind))
            .collect()
    }

    /// 取出端點並 `stop`（join＋unlink）；無端點回 `None`。
    pub fn stop_flash_endpoint(&self) -> Option<sw_core::flash_endpoint::EndpointStopReceipt> {
        self.flash_parts().state.take_endpoint().map(|e| e.stop())
    }

    /// `rpc(method, {})` 的 RPC_WIRE 位元組（去 `version`；Python `json.dumps(…, separators=(",", ":"))` 插入序）。
    pub fn wire_without_version(&self, method: &str) -> String {
        let mut d = self.call(method, "{}");
        d.0.shift_remove("version");
        pyjson::dumps(&PyValue::Dict(d), &pyjson::RPC_WIRE)
    }
}
