//! console 記憶體替身（P6 Task 8）：`FakeConsoleFactory`、`FakeIo`、`FakeConsoleRef`、記憶體 `ConsoleMux`。
//! 替身不得冒充原生 gate（arch §11.2、OD-08）。
//!
//! 所有替身 io／listener 以行程內唯一 id 登記於全域表；`MuxHandle::Fake(id)` 只能由替身 mux 解讀（native mux 拒絕）。
//! 狀態變化一律喚醒全域條件變數，替身 mux／`read`／`accept` 據此等待。
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use crate::console_mux::{ConsoleMux, MuxEntry, MuxEvent, MuxHandle, MuxHandleInner, MuxId};
use crate::console_pty::{
    ConsoleIo, ConsoleListener, ConsoleTransportFactory, ConsoleWriteHalf, KeepAlive, PtyPair, PtySlaveRef, Readiness, TermSpeed,
};
use crate::console_pty::scan_gate::{GateStats, HeldEvent, HeldEventSource, ScanGate};
use crate::traits::{IoWaker, PalError, PalErrorKind, PalResult, ReadOutcome};
use crate::ConsoleKind;

#[cfg(test)]
mod coverage_read_tests {
    use super::*;

    #[test]
    fn coverage_read_limit_preserves_bytes_and_default_batch_size() {
        let mut io = FakeIo::unbounded();
        let peer = io.reference();
        let payload = b"abcdefghij";
        let mut buf = [0u8; 32];
        peer.push_input(payload);
        assert_eq!(io.read(&mut buf, Some(Duration::ZERO)).unwrap(), ReadOutcome::Data(10));
        assert_eq!(&buf[..10], payload);

        peer.set_read_limit(3);
        peer.push_input(payload);
        let mut received = Vec::new();
        for expected in [3, 3, 3, 1] {
            assert_eq!(io.read(&mut buf, Some(Duration::ZERO)).unwrap(), ReadOutcome::Data(expected));
            received.extend_from_slice(&buf[..expected]);
        }
        assert_eq!(received, payload, "抽樣只改每批大小，不能遺失或重排資料");
        assert_eq!(peer.input_pending(), 0);
        peer.set_read_limit(usize::MAX);
        peer.push_input(payload);
        assert_eq!(io.read(&mut buf, Some(Duration::ZERO)).unwrap(), ReadOutcome::Data(10));
    }
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 全域通知：世代計數＋條件變數（避免遺失喚醒）。
fn notify_cell() -> &'static (Mutex<u64>, Condvar) {
    static CELL: OnceLock<(Mutex<u64>, Condvar)> = OnceLock::new();
    CELL.get_or_init(|| (Mutex::new(0), Condvar::new()))
}

/// 測試決定性（二）：與 [`notify_cell`] 的世代同步遞增（同一把鎖內），供靜止判定的停放條件使用。
fn settle_gen() -> &'static Arc<AtomicU64> {
    static GEN: OnceLock<Arc<AtomicU64>> = OnceLock::new();
    GEN.get_or_init(|| Arc::new(AtomicU64::new(0)))
}

fn bump() {
    let (m, cv) = notify_cell();
    let mut g = lock(m);
    *g += 1;
    settle_gen().store(*g, Ordering::SeqCst);
    drop(g);
    cv.notify_all();
}

fn generation() -> u64 {
    *lock(&notify_cell().0)
}

/// 等到世代變更或期限到（`None` 無限等待）；回 false 表示已逾時。
fn wait_change(seen: u64, deadline: Option<Instant>) -> bool {
    let (m, cv) = notify_cell();
    let mut g = lock(m);
    // 停放：世代在呼叫端讀取 `seen` 之後前進即待喚醒（全域世代；其他替身的變更只會讓等待者多醒一次）。
    let _park = crate::fakes::settle::park(
        crate::fakes::settle::ParkSpec::new("FakeConsole 等變更").gen(settle_gen(), seen),
    );
    while *g == seen {
        match deadline {
            None => {
                g = cv
                    .wait(g)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            }
            Some(d) => {
                let now = Instant::now();
                if now >= d {
                    return false;
                }
                g = cv
                    .wait_timeout(g, d - now)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
        }
    }
    true
}

enum Registered {
    Io(Weak<IoShared>),
    Listener(Weak<FactoryShared>),
}

fn registry() -> &'static Mutex<HashMap<u64, Registered>> {
    static REG: OnceLock<Mutex<HashMap<u64, Registered>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(HashMap::new()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Unbounded,
    Stalled,
    AcceptN(usize),
    FailingRead,
}

struct IoState {
    mode: Mode,
    read_limit: usize,
    write_error: Option<PalErrorKind>,
    write_attempts: usize,
    written: Vec<u8>,
    input: VecDeque<u8>,
    eof: bool,
    closed: bool,
    woken: bool,
    client_id: Option<String>,
    /// PTY 替身的 slave 路徑（`has_external_peer` 依 held 判定）；TCP／com0com 為 `None`。
    pty_path: Option<String>,
}

struct IoShared {
    written_changed: Condvar,
    written_waiters: std::sync::atomic::AtomicUsize,
    id: u64,
    st: Mutex<IoState>,
}

impl IoShared {
    fn writable(&self) -> bool {
        let st = lock(&self.st);
        !st.closed
            && match st.mode {
                Mode::Stalled => false,
                Mode::AcceptN(n) => st.written.len() < n,
                Mode::Unbounded | Mode::FailingRead => true,
            }
    }

    fn readable(&self) -> bool {
        let st = lock(&self.st);
        st.mode == Mode::FailingRead || !st.input.is_empty() || st.eof
    }

    /// 非阻塞讀取；`None` 表示目前沒有資料。
    fn read_now(&self, buf: &mut [u8]) -> Option<PalResult<ReadOutcome>> {
        let mut st = lock(&self.st);
        if st.mode == Mode::FailingRead {
            return Some(Err(PalError::plain(
                PalErrorKind::Io,
                "[Errno 5] Input/output error",
            )));
        }
        if !st.input.is_empty() {
            let n = buf.len().min(st.input.len()).min(st.read_limit);
            for (dst, src) in buf.iter_mut().zip(st.input.drain(..n)) {
                *dst = src;
            }
            return Some(Ok(ReadOutcome::Data(n)));
        }
        if st.eof {
            return Some(Ok(ReadOutcome::Eof));
        }
        None
    }

    fn write_now(&self, data: &[u8]) -> PalResult<usize> {
        let mut st = lock(&self.st);
        st.write_attempts += 1;
        if let Some(kind) = st.write_error {
            return Err(PalError::plain(kind, "測試注入的 console 寫入錯誤"));
        }
        if st.closed {
            return Err(PalError::plain(
                PalErrorKind::BrokenPipe,
                "[Errno 32] Broken pipe",
            ));
        }
        let n = match st.mode {
            Mode::Stalled => 0,
            Mode::AcceptN(cap) => data.len().min(cap.saturating_sub(st.written.len())),
            Mode::Unbounded | Mode::FailingRead => data.len(),
        };
        st.written.extend_from_slice(&data[..n]);
        drop(st);
        if self.written_waiters.load(Ordering::SeqCst) > 0 { self.written_changed.notify_all(); }
        Ok(n)
    }
}

/// 可注入行為的假 console I/O（停滯、無上限、只收 n bytes、讀取失敗）。drop 視同關閉。
pub struct FakeIo {
    shared: Arc<IoShared>,
}

/// 測試端握有的 console 參照（讀寫出／注入輸入／觀察關閉）。
#[derive(Clone)]
pub struct FakeConsoleRef {
    shared: Arc<IoShared>,
}

impl FakeIo {
    fn with_mode(mode: Mode) -> FakeIo {
        let shared = Arc::new(IoShared {
            written_changed: Condvar::new(),
            written_waiters: std::sync::atomic::AtomicUsize::new(0),
            id: next_id(),
            st: Mutex::new(IoState {
                mode,
                read_limit: usize::MAX,
                write_error: None,
                write_attempts: 0,
                written: Vec::new(),
                input: VecDeque::new(),
                eof: false,
                closed: false,
                woken: false,
                client_id: None,
                pty_path: None,
            }),
        });
        lock(registry()).insert(shared.id, Registered::Io(Arc::downgrade(&shared)));
        FakeIo { shared }
    }

    /// `try_write` 永遠回 `Ok(0)`（慢速 console）。
    pub fn stalled() -> FakeIo {
        FakeIo::with_mode(Mode::Stalled)
    }

    /// `try_write` 全收。
    pub fn unbounded() -> FakeIo {
        FakeIo::with_mode(Mode::Unbounded)
    }

    /// 總共只收 `n` bytes，之後回 `Ok(0)`。
    pub fn accept_n(n: usize) -> FakeIo {
        FakeIo::with_mode(Mode::AcceptN(n))
    }

    /// `read` 回錯誤（G-01：handler 例外時 console 續行）。
    pub fn failing_read() -> FakeIo {
        FakeIo::with_mode(Mode::FailingRead)
    }

    /// 測試端參照（與此 io 共用狀態）。
    pub fn reference(&self) -> FakeConsoleRef {
        FakeConsoleRef {
            shared: Arc::clone(&self.shared),
        }
    }

    fn set_pty_path(&self, path: &str) {
        lock(&self.shared.st).pty_path = Some(path.to_string());
    }
}

impl Drop for FakeIo {
    fn drop(&mut self) {
        lock(&self.shared.st).closed = true;
        lock(registry()).remove(&self.shared.id);
        bump();
    }
}

impl FakeConsoleRef {
    /// 控制替身每次 read 的最大批次；預設不限，縮小批次不改 hub／mailbox 的事件容量。
    pub fn set_read_limit(&self, bytes: usize) {
        assert!(bytes > 0, "read 批次必須非零");
        lock(&self.shared.st).read_limit = bytes;
        bump();
    }

    /// 切換受阻端的可寫容量，驗證 peer scan 清空後的線上輸出。
    pub fn set_tx_capacity(&self, cap: usize) {
        lock(&self.shared.st).mode = Mode::AcceptN(cap);
        bump();
    }

    /// hub 指派的 client_id（測試以 `set_client_id` 或 hub 的 `ConsoleConnected` 事件回填）。
    pub fn client_id(&self) -> String {
        lock(&self.shared.st)
            .client_id
            .clone()
            .expect("FakeConsoleRef：client_id 尚未指派")
    }

    pub fn set_client_id(&self, cid: &str) {
        lock(&self.shared.st).client_id = Some(cid.to_string());
    }

    /// issue 393：注入已完成但逾時／真正失敗的寫入，與尚在排隊的 Ok(0) 區分。
    pub fn set_write_error(&self, kind: Option<PalErrorKind>) {
        lock(&self.shared.st).write_error = kind;
        bump();
    }

    pub fn write_attempts(&self) -> usize {
        lock(&self.shared.st).write_attempts
    }

    pub fn written(&self) -> Vec<u8> {
        lock(&self.shared.st).written.clone()
    }

    pub fn written_len(&self) -> usize {
        lock(&self.shared.st).written.len()
    }

    /// C6：等實際輸出事件；timeout 只作失敗保護，不以輪詢或睡眠推測已回顯。
    pub fn wait_written_len(&self, minimum: usize, timeout: Duration) -> bool {
        let state = lock(&self.shared.st);
        self.shared.written_waiters.fetch_add(1, Ordering::SeqCst);
        let (state, _) = self.shared.written_changed.wait_timeout_while(
            state, timeout, |state| state.written.len() < minimum,
        ).unwrap_or_else(|e| e.into_inner());
        self.shared.written_waiters.fetch_sub(1, Ordering::SeqCst);
        state.written.len() >= minimum
    }

    /// console hub 尚未讀取的輸入 byte 數，供受控事件順序測試同步使用。
    pub fn input_pending(&self) -> usize {
        lock(&self.shared.st).input.len()
    }

    pub fn closed(&self) -> bool {
        lock(&self.shared.st).closed
    }

    /// 對端送入資料（io 端 `read` 可讀）。
    pub fn push_input(&self, b: &[u8]) {
        lock(&self.shared.st).input.extend(b.iter().copied());
        bump();
    }

    /// 對端關閉：輸入讀完後 `read` 回 `Eof`。
    pub fn hangup(&self) {
        lock(&self.shared.st).eof = true;
        bump();
    }
}

struct FakeIoWaker {
    shared: Weak<IoShared>,
}

impl IoWaker for FakeIoWaker {
    fn wake(&self) {
        if let Some(s) = self.shared.upgrade() {
            lock(&s.st).woken = true;
        }
        bump();
    }
}

impl ConsoleIo for FakeIo {
    fn read(&mut self, buf: &mut [u8], timeout: Option<Duration>) -> PalResult<ReadOutcome> {
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            let seen = generation();
            {
                let mut st = lock(&self.shared.st);
                if st.woken {
                    st.woken = false;
                    return Ok(ReadOutcome::Woken);
                }
            }
            if let Some(r) = self.shared.read_now(buf) {
                return r;
            }
            if !wait_change(seen, deadline) {
                return Ok(ReadOutcome::TimedOut);
            }
        }
    }

    fn try_write(&mut self, data: &[u8]) -> PalResult<usize> {
        self.shared.write_now(data)
    }

    fn waker(&self) -> Arc<dyn IoWaker> {
        Arc::new(FakeIoWaker {
            shared: Arc::downgrade(&self.shared),
        })
    }

    fn has_external_peer(&self, held: Option<&HashSet<String>>) -> bool {
        match &lock(&self.shared.st).pty_path {
            Some(p) => held.is_none_or(|h| h.contains(p)),
            None => true,
        }
    }

    fn close(self: Box<Self>) {}

    fn mux_handle(&self) -> MuxHandle {
        MuxHandle(MuxHandleInner::Fake(self.shared.id))
    }
}

struct FactoryShared {
    pending: Mutex<VecDeque<FakeIo>>,
}

/// 計畫 C1：替身事件來源的共用狀態（同一路徑監看期間回同一 wd；自己 `rm_watch` 後仍送 IN_IGNORED，同核心）。
#[derive(Default)]
struct FakeGateEvents {
    next_wd: i32,
    live: HashMap<String, i32>,
    queue: Vec<HeldEvent>,
    fail_drain: bool,
}

struct FakeGateSource(Arc<Mutex<FakeGateEvents>>);

impl HeldEventSource for FakeGateSource {
    fn add_watch(&mut self, path: &str) -> Result<i32, String> {
        let mut ev = lock(&self.0);
        if let Some(wd) = ev.live.get(path) {
            return Ok(*wd);
        }
        ev.next_wd += 1;
        let wd = ev.next_wd;
        ev.live.insert(path.to_string(), wd);
        Ok(wd)
    }

    fn rm_watch(&mut self, wd: i32) {
        let mut ev = lock(&self.0);
        let before = ev.live.len();
        ev.live.retain(|_, w| *w != wd);
        if ev.live.len() != before {
            ev.queue.push(HeldEvent::Removed(wd));
        }
    }

    fn drain(&mut self, out: &mut Vec<HeldEvent>) -> Result<(), String> {
        let mut ev = lock(&self.0);
        if ev.fail_drain { return Err("X15 測試事件來源故障".to_string()); }
        out.append(&mut ev.queue);
        Ok(())
    }
}

/// 計畫 C1：替身工廠上啟用的掃描事件開關。
#[derive(Clone)]
struct FakeGate {
    gate: Arc<ScanGate>,
    events: Arc<Mutex<FakeGateEvents>>,
    warnings: Arc<Mutex<Vec<String>>>,
}

/// 記憶體 console 工廠（`ConsoleTransportFactory` 替身）。
/// `Clone` 共用全部狀態（P6 Task 9：hub harness 與 `Platform.console` 持有同一個替身）。
#[derive(Clone)]
pub struct FakeConsoleFactory {
    kind: ConsoleKind,
    flash: bool,
    links: Arc<Mutex<HashMap<PathBuf, String>>>,
    raw: Arc<Mutex<Vec<String>>>,
    speeds: Arc<Mutex<HashMap<String, TermSpeed>>>,
    shared: Arc<FactoryShared>,
    next_port: Arc<AtomicU64>,
    next_pty: Arc<AtomicU64>,
    held: Arc<Mutex<Option<HashSet<String>>>>,
    /// 計畫 C1（Q6）：實際掃描的次數（每次即原生版的一次 `/proc` 全機掃描；啟用事件開關時只計開關放行的掃描）。
    held_calls: Arc<AtomicU64>,
    /// 計畫 C1（Q7）：啟用時 `held_slave_paths` 經事件開關，`set_held` 對被監看路徑的變化送事件。
    gate: Arc<Mutex<Option<FakeGate>>>,
    fail_tcp_binds: Arc<std::sync::atomic::AtomicUsize>,
    fail_com0com: Arc<AtomicBool>,
    com0com: Arc<Mutex<Vec<(String, FakeConsoleRef)>>>,
    /// P6 Task 9（#37）：之後幾次 `ConsoleMux::wait` 回錯誤。
    mux_wait_failures: Arc<std::sync::atomic::AtomicUsize>,
}

impl FakeConsoleFactory {
    /// 指定 `kind` 的替身工廠。
    pub fn new(kind: ConsoleKind) -> FakeConsoleFactory {
        Self::with_flash(kind, kind == ConsoleKind::Pty)
    }

    /// SC-40 P3：按呼叫次數注入失敗，後續 bind 自動恢復。
    pub fn fail_next_tcp_binds(&self, count: usize) {
        self.fail_tcp_binds.store(count, Ordering::SeqCst);
    }
    pub fn check_tcp_bind_failure(&self) -> PalResult<()> {
        if self.fail_tcp_binds.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
            Err(PalError::plain(PalErrorKind::Io, "測試注入：socket 資源不足"))
        } else { Ok(()) }
    }

    /// 明確指定 flash 能力，保留 P6 單參數建構入口與 P8 平台能力替身。
    pub fn with_flash(kind: ConsoleKind, flash: bool) -> FakeConsoleFactory {
        FakeConsoleFactory {
            kind,
            flash,
            links: Arc::new(Mutex::new(HashMap::new())),
            raw: Arc::new(Mutex::new(Vec::new())),
            speeds: Arc::new(Mutex::new(HashMap::new())),
            shared: Arc::new(FactoryShared {
                pending: Mutex::new(VecDeque::new()),
            }),
            next_port: Arc::new(AtomicU64::new(40000)),
            next_pty: Arc::new(AtomicU64::new(0)),
            held: Arc::new(Mutex::new(None)),
            held_calls: Arc::new(AtomicU64::new(0)),
            gate: Arc::new(Mutex::new(None)),
            fail_tcp_binds: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            fail_com0com: Arc::new(AtomicBool::new(false)),
            com0com: Arc::new(Mutex::new(Vec::new())),
            mux_wait_failures: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }

    fn check(&self, name: &str) -> PalResult<()> {
        if self.flash {
            Ok(())
        } else {
            Err(crate::console_pty::unsupported_flash(name))
        }
    }

    pub fn set_speed(&self, path: &str, speed: TermSpeed) {
        self.speeds.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_string(), speed);
    }

    /// 目前的 symlink 表（link 路徑 → slave 路徑）。
    pub fn links(&self) -> HashMap<PathBuf, String> {
        self.links.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 已呼叫 `tty_setraw` 的 slave 路徑（依序）。
    pub fn raw_calls(&self) -> Vec<String> {
        self.raw.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// 模擬一個 TCP client 連入 listener（下一次 `accept` 取得；全收寫入）。
    pub fn connect(&self) -> FakeConsoleRef {
        self.connect_with(FakeIo::unbounded())
    }

    /// 以指定行為的 io 模擬 TCP client 連入。
    pub fn connect_with(&self, io: FakeIo) -> FakeConsoleRef {
        let r = io.reference();
        lock(&self.shared.pending).push_back(io);
        bump();
        r
    }

    /// 以指定行為的 io 組成 PTY 替身（hub 測試的 `AdoptPty`）。
    pub fn pty_pair_from(&self, io: FakeIo) -> PtyPair {
        let n = self.next_pty.fetch_add(1, Ordering::Relaxed);
        let path = format!("/fake/pts/{n}");
        io.set_pty_path(&path);
        let mut slave_keepalive = KeepAlive::detached();
        if let Some(gate) = self.fake_gate() {
            slave_keepalive._watch = Some(Box::new(gate.gate.watch(&path)));
        }
        PtyPair {
            master: Box::new(io),
            slave_keepalive,
            slave_ref: PtySlaveRef { path: path.clone() },
            slave_path: path,
        }
    }

    /// 計畫 C1（Q7）：之後 `held_slave_paths` 經掃描事件開關（以 `now` 計時）；之後建立的 PTY 都註冊監看，`set_held`
    /// 對被監看路徑的持有變化送出開關事件（模擬核心的 IN_OPEN／IN_CLOSE）。須在建立任何 PTY 之前呼叫。
    pub fn enable_scan_gate(&self, now: Box<dyn Fn() -> u64 + Send + Sync>) {
        let events = Arc::new(Mutex::new(FakeGateEvents::default()));
        let warnings = Arc::new(Mutex::new(Vec::new()));
        let source_events = Arc::clone(&events);
        let sink = Arc::clone(&warnings);
        let gate = ScanGate::new(
            Some(Box::new(move || {
                Ok(Box::new(FakeGateSource(Arc::clone(&source_events))) as Box<dyn HeldEventSource>)
            })),
            now,
            Box::new(move |line: &str| lock(&sink).push(line.to_string())),
        );
        *lock(&self.gate) = Some(FakeGate {
            gate,
            events,
            warnings,
        });
    }

    /// X15：讓已啟用的事件來源持續失敗，驗證 fallback 的掃描成本。
    pub fn fail_scan_gate_source(&self) {
        lock(&self.fake_gate().expect("先啟用事件開關").events).fail_drain = true;
    }

    fn fake_gate(&self) -> Option<FakeGate> {
        lock(&self.gate).clone()
    }

    /// 計畫 C1：事件開關的累計數字（未啟用為 `None`）。
    pub fn scan_gate_stats(&self) -> Option<GateStats> {
        self.fake_gate().map(|g| g.gate.stats())
    }

    /// 計畫 C1：事件開關記下的 WARNING 行。
    pub fn scan_gate_warnings(&self) -> Vec<String> {
        self.fake_gate().map(|g| lock(&g.warnings).clone()).unwrap_or_default()
    }

    /// 計畫 C1（Q5）：只改變掃描結果、不送任何事件（漏掉的事件）。
    pub fn set_held_silently(&self, held: Option<HashSet<String>>) {
        *lock(&self.held) = held;
    }

    fn scan_held(&self) -> Option<HashSet<String>> {
        self.held_calls.fetch_add(1, Ordering::SeqCst);
        lock(&self.held).clone()
    }

    /// 下一次 `open_com0com_console` 失敗。
    pub fn fail_next_com0com(&self) {
        self.fail_com0com.store(true, Ordering::SeqCst);
    }

    /// 已開啟的 com0com 替身（port, 參照）。
    pub fn com0com_opened(&self) -> Vec<(String, FakeConsoleRef)> {
        lock(&self.com0com).clone()
    }

    /// P6 Task 9：之後 `n` 次 `ConsoleMux::wait` 回錯誤（#37）。
    pub fn fail_next_mux_waits(&self, n: usize) {
        self.mux_wait_failures.store(n, Ordering::SeqCst);
        bump();
    }

    /// `held_slave_paths` 的回傳值。
    ///
    /// 啟用事件開關時，被監看路徑的持有狀態有變化者各送一筆開關事件（`None`＝掃描失敗，與任何集合互換時全部送）。
    pub fn set_held(&self, held: Option<HashSet<String>>) {
        let old = std::mem::replace(&mut *lock(&self.held), held.clone());
        let Some(gate) = self.fake_gate() else {
            return;
        };
        let member = |set: &Option<HashSet<String>>, path: &str| set.as_ref().map(|s| s.contains(path));
        let mut ev = lock(&gate.events);
        let changed: Vec<i32> = ev
            .live
            .iter()
            .filter(|(path, _)| member(&old, path) != member(&held, path))
            .map(|(_, wd)| *wd)
            .collect();
        ev.queue.extend(changed.into_iter().map(HeldEvent::Activity));
    }

    /// 計畫 C1（Q6）：`held_slave_paths` 累計被呼叫的次數（替身上每次呼叫對應原生版的一次 `/proc` 掃描）。
    pub fn held_calls(&self) -> u64 {
        self.held_calls.load(Ordering::SeqCst)
    }
}

impl ConsoleTransportFactory for FakeConsoleFactory {
    fn kind(&self) -> ConsoleKind {
        self.kind
    }

    fn create_pty(&self) -> PalResult<PtyPair> {
        Ok(self.pty_pair_from(FakeIo::unbounded()))
    }

    /// `pty_pair_from` 發出的 `/fake/pts/<n>` 視為存在（替身不模擬 slave 消失）。
    fn slave_path_exists(&self, path: &str) -> bool {
        path.strip_prefix("/fake/pts/")
            .and_then(|n| n.parse::<u64>().ok())
            .is_some_and(|n| n < self.next_pty.load(Ordering::Relaxed))
    }

    fn bind_tcp_console(&self) -> PalResult<Box<dyn ConsoleListener>> {
        let id = next_id();
        lock(registry()).insert(id, Registered::Listener(Arc::downgrade(&self.shared)));
        Ok(Box::new(FakeListener {
            id,
            shared: Arc::clone(&self.shared),
            endpoint: format!("127.0.0.1:{}", self.next_port.fetch_add(1, Ordering::Relaxed)),
        }))
    }

    fn open_com0com_console(&self, port: &str) -> PalResult<Box<dyn ConsoleIo>> {
        if self.fail_com0com.swap(false, Ordering::SeqCst) {
            return Err(PalError::plain(
                PalErrorKind::AccessDenied,
                "[WinError 5] Access is denied.",
            ));
        }
        let io = FakeIo::unbounded();
        lock(&self.com0com).push((port.to_string(), io.reference()));
        Ok(Box::new(io))
    }

    fn held_slave_paths(&self) -> Option<HashSet<String>> {
        match self.fake_gate() {
            Some(gate) => gate.gate.held_with(&|| self.scan_held()),
            None => self.scan_held(),
        }
    }

    fn rx_held_slave_paths(&self) -> Option<HashSet<String>> {
        match self.fake_gate() {
            Some(gate) => gate.gate.held_for_rx(&|| self.scan_held()),
            None => self.scan_held(),
        }
    }

    fn new_mux(&self) -> PalResult<Box<dyn ConsoleMux>> {
        Ok(Box::new(FakeConsoleMux {
            entries: BTreeMap::new(),
            waker: Arc::new(FakeMuxWaker {
                flag: AtomicBool::new(false),
            }),
            wait_failures: Arc::clone(&self.mux_wait_failures),
        }))
    }

    fn link(&self, slave_path: &str, link: &Path) -> PalResult<()> {
        self.check("link")?;
        self.links.lock().unwrap_or_else(|e| e.into_inner()).insert(link.to_path_buf(), slave_path.to_string());
        Ok(())
    }

    fn unlink(&self, link: &Path) -> PalResult<()> {
        self.check("unlink")?;
        self.links.lock().unwrap_or_else(|e| e.into_inner()).remove(link);
        Ok(())
    }

    fn tty_setraw(&self, slave: &PtySlaveRef) -> PalResult<()> {
        self.check("tty_setraw")?;
        self.raw.lock().unwrap_or_else(|e| e.into_inner()).push(slave.path.clone());
        Ok(())
    }

    fn tcgetattr_speed(&self, slave: &PtySlaveRef) -> PalResult<TermSpeed> {
        self.check("tcgetattr_speed")?;
        self.speeds
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&slave.path)
            .copied()
            .ok_or_else(|| PalError::plain(PalErrorKind::Io, "tcgetattr failed"))
    }
}

struct FakeListener {
    id: u64,
    shared: Arc<FactoryShared>,
    endpoint: String,
}

impl Drop for FakeListener {
    fn drop(&mut self) {
        lock(registry()).remove(&self.id);
    }
}

static NEXT_PEER_PORT: AtomicU64 = AtomicU64::new(50000);

impl ConsoleListener for FakeListener {
    fn endpoint(&self) -> String {
        self.endpoint.clone()
    }

    fn accept(&mut self, timeout: Duration) -> PalResult<Option<(Box<dyn ConsoleIo>, String)>> {
        let deadline = Instant::now() + timeout;
        loop {
            let seen = generation();
            if let Some(io) = lock(&self.shared.pending).pop_front() {
                let peer = format!("127.0.0.1:{}", NEXT_PEER_PORT.fetch_add(1, Ordering::Relaxed));
                return Ok(Some((Box::new(io), peer)));
            }
            if !wait_change(seen, Some(deadline)) {
                return Ok(None);
            }
        }
    }

    fn mux_handle(&self) -> MuxHandle {
        MuxHandle(MuxHandleInner::Fake(self.id))
    }
}

struct FakeMuxWaker {
    flag: AtomicBool,
}

impl IoWaker for FakeMuxWaker {
    fn wake(&self) {
        self.flag.store(true, Ordering::SeqCst);
        bump();
    }
}

enum FakeSlot {
    Io(Box<dyn ConsoleIo>, Arc<IoShared>),
    Listener(Box<dyn ConsoleListener>, Arc<FactoryShared>),
}

struct FakeEntry {
    write_interest: bool,
    slot: FakeSlot,
}

/// 記憶體 `ConsoleMux`：以全域條件變數等待替身狀態變化。
struct FakeConsoleMux {
    entries: BTreeMap<MuxId, FakeEntry>,
    waker: Arc<FakeMuxWaker>,
    wait_failures: Arc<std::sync::atomic::AtomicUsize>,
}

fn foreign() -> PalError {
    PalError::plain(PalErrorKind::Unsupported, "ConsoleMux：handle 不屬於此 PAL")
}

fn resolve(handle: MuxHandle) -> PalResult<Registered> {
    let MuxHandleInner::Fake(id) = handle.0 else {
        return Err(foreign());
    };
    match lock(registry()).get(&id) {
        Some(Registered::Io(w)) => Ok(Registered::Io(w.clone())),
        Some(Registered::Listener(w)) => Ok(Registered::Listener(w.clone())),
        None => Err(foreign()),
    }
}

impl FakeConsoleMux {
    fn io_shared(&self, id: MuxId) -> PalResult<Arc<IoShared>> {
        match self.entries.get(&id) {
            Some(FakeEntry {
                slot: FakeSlot::Io(_, s),
                ..
            }) => Ok(Arc::clone(s)),
            _ => Err(PalError::plain(
                PalErrorKind::NotFound,
                format!("ConsoleMux：未登記的 io id {id}"),
            )),
        }
    }

    fn insert(&mut self, id: MuxId, slot: FakeSlot) -> PalResult<()> {
        if self.entries.contains_key(&id) {
            return Err(PalError::plain(
                PalErrorKind::InvalidInput,
                format!("ConsoleMux：id {id} 已登記"),
            ));
        }
        self.entries.insert(
            id,
            FakeEntry {
                write_interest: false,
                slot,
            },
        );
        Ok(())
    }

    fn ready(&self) -> Vec<MuxEvent> {
        let mut out = Vec::new();
        if self.waker.flag.swap(false, Ordering::SeqCst) {
            out.push(MuxEvent::Woken);
        }
        for (id, e) in &self.entries {
            match &e.slot {
                FakeSlot::Io(_, s) => {
                    if s.readable() {
                        out.push(MuxEvent::Readable(*id));
                    }
                    if e.write_interest && s.writable() {
                        out.push(MuxEvent::Writable(*id));
                    }
                }
                FakeSlot::Listener(_, f) => {
                    if !lock(&f.pending).is_empty() {
                        out.push(MuxEvent::Acceptable(*id));
                    }
                }
            }
        }
        out
    }
}

impl ConsoleMux for FakeConsoleMux {
    fn add_io(&mut self, id: MuxId, io: Box<dyn ConsoleIo>) -> PalResult<()> {
        let Registered::Io(w) = resolve(io.mux_handle())? else {
            return Err(foreign());
        };
        let shared = w.upgrade().ok_or_else(foreign)?;
        self.insert(id, FakeSlot::Io(io, shared))
    }

    fn add_listener(&mut self, id: MuxId, l: Box<dyn ConsoleListener>) -> PalResult<()> {
        let Registered::Listener(w) = resolve(l.mux_handle())? else {
            return Err(foreign());
        };
        let shared = w.upgrade().ok_or_else(foreign)?;
        self.insert(id, FakeSlot::Listener(l, shared))
    }

    fn remove(&mut self, id: MuxId) -> Option<MuxEntry> {
        self.entries.remove(&id).map(|e| match e.slot {
            FakeSlot::Io(io, _) => MuxEntry::Io(io),
            FakeSlot::Listener(l, _) => MuxEntry::Listener(l),
        })
    }

    fn set_write_interest(&mut self, id: MuxId, on: bool) {
        if let Some(e) = self.entries.get_mut(&id) {
            e.write_interest = on;
        }
    }

    fn wait(&mut self, timeout: Duration) -> PalResult<Vec<MuxEvent>> {
        if self
            .wait_failures
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(PalError::plain(
                PalErrorKind::Io,
                "[Errno 9] Bad file descriptor",
            ));
        }
        let deadline = Instant::now() + timeout;
        loop {
            let seen = generation();
            let evs = self.ready();
            if !evs.is_empty() {
                return Ok(evs);
            }
            if !wait_change(seen, Some(deadline)) {
                return Ok(Vec::new());
            }
        }
    }

    fn read(&mut self, id: MuxId, buf: &mut [u8]) -> PalResult<ReadOutcome> {
        let s = self.io_shared(id)?;
        let r = s.read_now(buf);
        r.unwrap_or(Ok(ReadOutcome::TimedOut))
    }

    fn try_write(&mut self, id: MuxId, data: &[u8]) -> PalResult<usize> {
        self.io_shared(id)?.write_now(data)
    }

    fn accept(&mut self, id: MuxId) -> PalResult<Option<(Box<dyn ConsoleIo>, String)>> {
        match self.entries.get_mut(&id) {
            Some(FakeEntry {
                slot: FakeSlot::Listener(l, _),
                ..
            }) => l.accept(Duration::ZERO),
            _ => Err(PalError::plain(
                PalErrorKind::NotFound,
                format!("ConsoleMux：未登記的 listener id {id}"),
            )),
        }
    }

    fn waker(&self) -> Arc<dyn IoWaker> {
        Arc::clone(&self.waker) as Arc<dyn IoWaker>
    }
}


/// P8 flash 測試的記憶體 I/O；底層沿用 P6 替身的 mux 登記與喚醒機制。
pub struct FakeConsoleIo {
    io: FakeIo,
}

/// P8 測試端操作面（注入 RX、讀出 TX、限制總寫入容量）。
#[derive(Clone)]
pub struct FakeConsoleHandle {
    shared: Arc<IoShared>,
}

impl FakeConsoleIo {
    pub fn new() -> (FakeConsoleIo, FakeConsoleHandle) {
        let io = FakeIo::unbounded();
        let handle = FakeConsoleHandle { shared: Arc::clone(&io.shared) };
        (FakeConsoleIo { io }, handle)
    }

    /// 只等待可讀，不消耗 RX；喚醒優先於資料。
    fn wait(&self, timeout: Option<Duration>) -> Readiness {
        let deadline = timeout.map(|t| Instant::now() + t);
        loop {
            let seen = generation();
            {
                let mut st = lock(&self.io.shared.st);
                if st.woken {
                    st.woken = false;
                    return Readiness::Woken;
                }
                if !st.input.is_empty() || st.eof {
                    return Readiness::Ready;
                }
            }
            if !wait_change(seen, deadline) {
                return Readiness::TimedOut;
            }
        }
    }
}

impl FakeConsoleHandle {
    pub fn push_rx(&self, bytes: &[u8]) {
        lock(&self.shared.st).input.extend(bytes);
        bump();
    }

    pub fn take_tx(&self) -> Vec<u8> {
        let bytes = std::mem::take(&mut lock(&self.shared.st).written);
        bump();
        bytes
    }

    /// 總容量耗盡時回 `Ok(0)`，模擬 EAGAIN。
    pub fn set_tx_capacity(&self, cap: usize) {
        lock(&self.shared.st).mode = Mode::AcceptN(cap);
        bump();
    }
}

struct FakeFlashWriter {
    shared: Arc<IoShared>,
}

impl ConsoleWriteHalf for FakeFlashWriter {
    fn try_write(&mut self, data: &[u8]) -> PalResult<usize> {
        // 寫入分身持有自己的狀態參照，原 io drop 後仍可寫入（對齊 dup master）。
        let mut st = lock(&self.shared.st);
        let n = match st.mode {
            Mode::Stalled => 0,
            Mode::AcceptN(cap) => cap.saturating_sub(st.written.len()).min(data.len()),
            Mode::Unbounded | Mode::FailingRead => data.len(),
        };
        st.written.extend_from_slice(&data[..n]);
        Ok(n)
    }
}

impl ConsoleIo for FakeConsoleIo {
    fn read(&mut self, buf: &mut [u8], timeout: Option<Duration>) -> PalResult<ReadOutcome> {
        self.io.read(buf, timeout)
    }
    fn try_write(&mut self, data: &[u8]) -> PalResult<usize> {
        self.io.try_write(data)
    }
    fn waker(&self) -> Arc<dyn IoWaker> {
        self.io.waker()
    }
    fn has_external_peer(&self, _held: Option<&HashSet<String>>) -> bool {
        false
    }
    fn close(self: Box<Self>) {}
    fn mux_handle(&self) -> MuxHandle {
        self.io.mux_handle()
    }
    fn clone_writer(&self) -> PalResult<Box<dyn ConsoleWriteHalf>> {
        Ok(Box::new(FakeFlashWriter { shared: Arc::clone(&self.io.shared) }))
    }
    fn wait_readable(&mut self, timeout: Option<Duration>) -> PalResult<Readiness> {
        Ok(self.wait(timeout))
    }
}
