//! 假 `ProcScan`（feature `test-fakes`）：serialwrapd 實例清單、tty 持有者與 pid 存活皆可腳本化。
//!
//! pid 存活可綁定假 RPC 連線計數（`alive_until_connect`）：pid 在 `connect_count(ep) < n` 期間存活，
//! 與 `FakeRpcConnector::refuse_from_connect(ep, n)` 同一計數，故「ping 翻為 refused」與「pid 不存活」在同一輪詢翻轉。

use std::collections::BTreeMap;
#[cfg(unix)]
use std::io;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::rpc::FakeRpcConnector;
use crate::proc_scan::{
    DaemonProc, HolderScan, HolderScanStatus, ProcDetails, ProcIdentity, ProcScan, ScanFailure,
};
use crate::traits::{Clock, PalResult, SerialBackend, UartExclusive};
#[cfg(not(unix))]
use crate::traits::{PalError, PalErrorKind};

/// 以注入的 holder 掃描建立測試用序列埠後端；非 POSIX 平台明確回報 Unsupported。
pub fn serial_backend_with_uart_exclusive(
    excl: Arc<dyn UartExclusive>,
) -> PalResult<Arc<dyn SerialBackend>> {
    #[cfg(unix)]
    {
        Ok(Arc::new(
            crate::serial::posix::PosixSerialBackend::with_uart_exclusive(excl),
        ))
    }
    #[cfg(not(unix))]
    {
        let _ = excl;
        Err(PalError::plain(
            PalErrorKind::Unsupported,
            "POSIX serial backend is unavailable on this platform",
        ))
    }
}

/// 建立 POSIX 測試 PTY，並持有 master 對端直到此 guard 離開作用域。
pub struct PosixPtyDevice {
    pub device: crate::traits::DevicePath,
    #[cfg(unix)]
    _peer: crate::conformance::PtyPeer,
}

/// 跨平台 PTY 建構入口；非 POSIX 平台明確回報 Unsupported。
pub fn posix_pty_device() -> PalResult<PosixPtyDevice> {
    #[cfg(unix)]
    {
        let (device, peer) = crate::conformance::posix_pty_pair();
        Ok(PosixPtyDevice {
            device,
            _peer: peer,
        })
    }
    #[cfg(not(unix))]
    {
        Err(PalError::plain(
            PalErrorKind::Unsupported,
            "POSIX PTY is unavailable on this platform",
        ))
    }
}

/// 假 `/proc` 檔案系統：獨立供 POSIX holder probe 注入目錄、stat 與 UID 資訊。
#[cfg(unix)]
#[derive(Debug, Default)]
pub struct FakeHolderFs {
    dirs: BTreeMap<PathBuf, Result<Vec<String>, io::ErrorKind>>,
    stats: BTreeMap<PathBuf, Result<crate::proc_holders::posix::TtyStat, io::ErrorKind>>,
    current_uid: Option<u32>,
    process_uids: BTreeMap<u32, Option<u32>>,
}

#[cfg(unix)]
impl FakeHolderFs {
    pub fn set_dir(&mut self, path: impl Into<PathBuf>, entries: Vec<String>) {
        self.dirs.insert(path.into(), Ok(entries));
    }

    pub fn fail_dir(&mut self, path: impl Into<PathBuf>, kind: io::ErrorKind) {
        self.dirs.insert(path.into(), Err(kind));
    }

    pub fn set_stat(
        &mut self,
        path: impl Into<PathBuf>,
        stat: crate::proc_holders::posix::TtyStat,
    ) {
        self.stats.insert(path.into(), Ok(stat));
    }

    pub fn fail_stat(&mut self, path: impl Into<PathBuf>, kind: io::ErrorKind) {
        self.stats.insert(path.into(), Err(kind));
    }

    pub fn set_current_uid(&mut self, uid: Option<u32>) {
        self.current_uid = uid;
    }

    pub fn set_process_uid(&mut self, pid: u32, uid: Option<u32>) {
        self.process_uids.insert(pid, uid);
    }
}

#[cfg(unix)]
impl crate::proc_holders::posix::HolderFs for FakeHolderFs {
    fn list_dir(&self, path: &Path) -> io::Result<Vec<String>> {
        match self.dirs.get(path) {
            Some(Ok(entries)) => Ok(entries.clone()),
            Some(Err(kind)) => Err(io::Error::from(*kind)),
            None => Err(io::Error::from(io::ErrorKind::NotFound)),
        }
    }

    fn stat(&self, path: &Path) -> io::Result<crate::proc_holders::posix::TtyStat> {
        match self.stats.get(path) {
            Some(Ok(stat)) => Ok(*stat),
            Some(Err(kind)) => Err(io::Error::from(*kind)),
            None => Err(io::Error::from(io::ErrorKind::NotFound)),
        }
    }

    fn current_uid(&self) -> Option<u32> {
        self.current_uid
    }

    fn process_uid(&self, _proc_root: &Path, pid: u32) -> Option<u32> {
        self.process_uids.get(&pid).copied().flatten()
    }
}

#[derive(Debug, Clone)]
enum GateKind {
    /// 連線次數 `< n` 時存活（`refuse_from_connect(ep, n)` 同輪翻轉）。
    BelowConnects(usize),
    /// `stop_after_send` 觸發後才不存活。
    UntilStopped,
}

#[derive(Debug, Clone)]
struct ConnectGate {
    conn: Arc<FakeRpcConnector>,
    ep: String,
    kind: GateKind,
}

/// 以閉包判定存活的閘門（OD-48：0.3.x daemon 在 stop 後延遲結束、被重拉等情境）。
#[derive(Clone)]
pub struct AliveFn(pub Arc<dyn Fn() -> bool + Send + Sync>);

impl std::fmt::Debug for AliveFn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AliveFn")
    }
}

#[derive(Debug, Default)]
pub struct FakeProcScan {
    base: Mutex<Vec<DaemonProc>>,
    script: Mutex<Vec<Vec<DaemonProc>>>,
    failing: Mutex<bool>,
    failing_while: Mutex<Option<AliveFn>>,
    alive: Mutex<BTreeMap<u32, Vec<bool>>>,
    gates: Mutex<BTreeMap<u32, ConnectGate>>,
    holders: Mutex<(Vec<u32>, Option<HolderScanStatus>)>,
    holders_script: Mutex<Vec<(Vec<u32>, HolderScanStatus)>>,
    /// `multi_open_tty_holders` 的獨立結果（未設定時沿用 `serialwrapd_tty_holders`，與 trait 預設相同）。
    multi_open_holders: Mutex<Option<(Vec<u32>, HolderScanStatus)>>,
    replacement: Mutex<Option<(Arc<super::clock::FakeClock>, u64, u32, DaemonProc)>>,
    rpc_relaunch: Mutex<Option<(Arc<super::rpc::FakeRpcConnector>, String)>>,
    details: Mutex<BTreeMap<u32, ProcDetails>>,
    alive_fns: Mutex<BTreeMap<u32, AliveFn>>,
    current_uid: Mutex<Option<u32>>,
    uart_holders: Mutex<Option<Vec<HolderScan>>>,
    cgroups: Mutex<BTreeMap<u32, String>>,
    /// 計畫 C1（Q6）：`serialwrapd_instances` 被呼叫的次數（原生版每次列舉整個 `/proc`）。
    instances_calls: std::sync::atomic::AtomicU64,
    /// 計畫 C1（Q6）：`multi_open_tty_holders` 被呼叫的次數（原生版每次先重新列舉 serialwrapd，即一次 `/proc` 掃描）。
    multi_open_calls: std::sync::atomic::AtomicU64,
    /// C8：已列舉 daemon 後的 fd 掃描次數，不與全機行程列舉混算。
    multi_open_fd_scans: std::sync::atomic::AtomicU64,
}

impl FakeProcScan {
    /// 計畫 C1（Q6）：`serialwrapd_instances` 累計呼叫次數。
    pub fn instances_calls(&self) -> u64 {
        self.instances_calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// 計畫 C1（Q6）：`multi_open_tty_holders` 累計呼叫次數。
    pub fn multi_open_calls(&self) -> u64 {
        self.multi_open_calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// C8：單次請求的 fd 掃描計數，包含空 tty 集合的狀態探測。
    pub fn multi_open_fd_scans(&self) -> u64 {
        self.multi_open_fd_scans.load(std::sync::atomic::Ordering::SeqCst)
    }

    pub fn new(v: Vec<DaemonProc>) -> Arc<Self> {
        Arc::new(Self {
            base: Mutex::new(v),
            ..Self::default()
        })
    }

    /// 之後的 `serialwrapd_instances` 依序回傳這些清單；用盡後回到基底清單。
    pub fn script(&self, seq: Vec<Vec<DaemonProc>>) {
        *self.script.lock().unwrap_or_else(|e| e.into_inner()) = seq;
    }

    /// 在基底清單加入一個 serialwrapd 實例（OD-48：其他同 uid／他 uid daemon）。
    pub fn add_instance(&self, daemon: DaemonProc) {
        self.base.lock().unwrap_or_else(|e| e.into_inner()).push(daemon);
    }

    /// 之後的 `serialwrapd_instances` 一律失敗。
    pub fn fail(&self) {
        *self.failing.lock().unwrap_or_else(|e| e.into_inner()) = true;
    }

    /// `failing` 成立期間 `serialwrapd_instances` 失敗（例如只在舊 daemon 停止後失敗）。
    pub fn fail_instances_while(&self, failing: Arc<dyn Fn() -> bool + Send + Sync>) {
        *self.failing_while.lock().unwrap_or_else(|e| e.into_inner()) = Some(AliveFn(failing));
    }

    /// 將 RPC 監管模型新拉起的 PID 納入 process scan 快照。
    pub fn follow_rpc_relaunch(&self, rpc: Arc<super::rpc::FakeRpcConnector>, endpoint: &str) {
        *self.rpc_relaunch.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((rpc, endpoint.to_string()));
    }

    /// 指定 pid 的存活序列（依序；用盡後保持最後一筆）。
    pub fn alive_script(&self, pid: u32, seq: Vec<bool>) {
        self.alive
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(pid, seq);
    }

    /// `pid` 在 `conn` 對 `ep` 的連線次數達 `n` 之前存活，達到後不存活（與 `refuse_from_connect(ep, n)` 同輪翻轉）。
    pub fn alive_until_connect(&self, pid: u32, conn: Arc<FakeRpcConnector>, ep: &str, n: usize) {
        self.gates.lock().unwrap_or_else(|e| e.into_inner()).insert(
            pid,
            ConnectGate {
                conn,
                ep: ep.to_string(),
                kind: GateKind::BelowConnects(n),
            },
        );
    }

    /// `pid` 在 `conn` 對 `ep` 進入 `stop_after_send` 停止狀態之前存活（之後不存活）。
    pub fn alive_until_stopped(&self, pid: u32, conn: Arc<FakeRpcConnector>, ep: &str) {
        self.gates.lock().unwrap_or_else(|e| e.into_inner()).insert(
            pid,
            ConnectGate {
                conn,
                ep: ep.to_string(),
                kind: GateKind::UntilStopped,
            },
        );
    }

    fn gate_alive(gate: &ConnectGate) -> bool {
        match gate.kind {
            GateKind::BelowConnects(n) => gate.conn.connect_count(&gate.ep) < n,
            GateKind::UntilStopped => !gate.conn.is_stopped(&gate.ep),
        }
    }

    /// 非消耗性查詢：`pid` 是否已由連線閘門判定為不存活（不推進任何腳本序列）。
    fn gate_says_gone(&self, pid: u32) -> bool {
        if let Some(alive) = self.alive_fn(pid) {
            return !alive;
        }
        match self
            .gates
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&pid)
        {
            Some(g) => !Self::gate_alive(g),
            None => false,
        }
    }

    /// OD-48：`pid` 的存活改由 `alive` 判定（優先於其他閘門與存活腳本；不在基底清單者亦適用）。
    pub fn alive_while(&self, pid: u32, alive: Arc<dyn Fn() -> bool + Send + Sync>) {
        self.alive_fns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(pid, AliveFn(alive));
    }

    fn alive_fn(&self, pid: u32) -> Option<bool> {
        let gate = self
            .alive_fns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&pid)
            .cloned()?;
        Some((gate.0)())
    }

    /// OD-48：登記 `proc_details(pid)` 的回應（行程仍存活時才回傳，見 `proc_details`）。
    pub fn set_details(&self, details: ProcDetails) {
        self.details
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(details.pid, details);
    }

    /// OD-48：`current_uid` 的回應（未設定 → `None`）。
    pub fn set_current_uid(&self, uid: Option<u32>) {
        *self.current_uid.lock().unwrap_or_else(|e| e.into_inner()) = uid;
    }

    /// OD-48 OWNER-BATCH #3：指定 pid 的 `/proc/<pid>/cgroup` 內容（未設定 → `None`）。
    pub fn set_cgroup(&self, pid: u32, content: &str) {
        self.cgroups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(pid, content.to_string());
    }

    /// OD-48 D5：`uart_holders_same_uid` 的腳本（依序；用盡後保持最後一筆）。未設定時沿用 serialwrapd holder 替身。
    pub fn uart_holders_script(&self, seq: Vec<(Vec<u32>, HolderScanStatus)>) {
        self.uart_holder_scan_script(seq.into_iter().map(HolderScan::from_pair).collect());
    }

    /// OD-48 D5.2：同 `uart_holders_script`，但可帶 `Partial` 與無法檢查的行程清單。
    pub fn uart_holder_scan_script(&self, seq: Vec<HolderScan>) {
        *self.uart_holders.lock().unwrap_or_else(|e| e.into_inner()) = Some(seq);
    }

    pub fn holders(&self, v: Vec<u32>, st: HolderScanStatus) {
        *self.holders.lock().unwrap_or_else(|e| e.into_inner()) = (v, Some(st));
    }

    /// 依序回傳序列埠 holder 掃描結果；用盡後回到固定結果。
    pub fn holders_script(&self, seq: Vec<(Vec<u32>, HolderScanStatus)>) {
        *self
            .holders_script
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = seq;
    }

    pub fn set_serialwrapd_tty_holders(&self, v: &[u32]) {
        self.holders(v.to_vec(), HolderScanStatus::Ok);
    }

    /// 讓 `multi_open_tty_holders`（Python `detect_multi_open` 語意）與 fail-closed 的
    /// `serialwrapd_tty_holders` 回不同結果，用以區分兩條正式呼叫路徑（rulings/p7.md P7-71fe017-4）。
    pub fn set_multi_open_holders(&self, v: Vec<u32>, st: HolderScanStatus) {
        *self
            .multi_open_holders
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((v, st));
    }

    /// 在 FakeClock 指定時間以新的 PID 與 start_ticks 取代目前 daemon identity。
    pub fn replace_identity_after(
        &self,
        clock: Arc<super::clock::FakeClock>,
        after: std::time::Duration,
        from_pid: u32,
        to_pid: u32,
    ) {
        let socket = self
            .base
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|daemon| daemon.pid == from_pid)
            .and_then(|daemon| daemon.socket.clone());
        let replacement = DaemonProc {
            pid: to_pid,
            socket,
            tree: vec![ProcIdentity {
                pid: to_pid,
                start_ticks: Some(u64::from(to_pid)),
            }],
        };
        let at = clock
            .mono_ns()
            .saturating_add(after.as_nanos().min(u64::MAX as u128) as u64);
        *self.replacement.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((clock, at, from_pid, replacement));
    }

    fn apply_replacement(&self) {
        let mut scheduled = self.replacement.lock().unwrap_or_else(|e| e.into_inner());
        let Some((clock, at, from_pid, replacement)) = scheduled.as_ref() else {
            return;
        };
        if clock.mono_ns() < *at {
            return;
        }
        let from_pid = *from_pid;
        let replacement = replacement.clone();
        let mut base = self.base.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = base.iter_mut().find(|daemon| daemon.pid == from_pid) {
            *slot = replacement;
        } else {
            base.push(replacement);
        }
        *scheduled = None;
    }
}

impl FakeProcScan {
    /// `multi_open_tty_holders` 的結果：已設定 `multi_open_holders` 時用它，否則沿用 `serialwrapd_tty_holders`。
    fn multi_open_result(&self, paths: &[PathBuf]) -> (Vec<u32>, HolderScanStatus) {
        let preset = self
            .multi_open_holders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        match preset {
            Some(v) => v,
            None => self.serialwrapd_tty_holders(paths),
        }
    }
}

impl ProcScan for FakeProcScan {
    fn serialwrapd_instances(&self) -> Result<Vec<DaemonProc>, ScanFailure> {
        self.instances_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.apply_replacement();
        if *self.failing.lock().unwrap_or_else(|e| e.into_inner()) {
            return Err(ScanFailure);
        }
        let failing_while = self.failing_while.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if failing_while.is_some_and(|failing| (failing.0)()) {
            return Err(ScanFailure);
        }
        let mut script = self.script.lock().unwrap_or_else(|e| e.into_inner());
        if !script.is_empty() {
            return Ok(script.remove(0));
        }
        let mut base = self.base.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some((rpc, endpoint)) = self
            .rpc_relaunch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            if let Some(pid) = rpc.relaunched_pid(endpoint) {
                if !base.iter().any(|daemon| daemon.pid == pid) {
                    let socket = endpoint.strip_prefix("unix://").unwrap_or(endpoint);
                    base.push(DaemonProc {
                        pid,
                        socket: Some(socket.to_string()),
                        tree: vec![ProcIdentity {
                            pid,
                            start_ticks: None,
                        }],
                    });
                }
            }
        }
        Ok(base
            .into_iter()
            .filter(|d| !self.gate_says_gone(d.pid))
            .collect())
    }

    fn serialwrapd_tty_holders(&self, _paths: &[PathBuf]) -> (Vec<u32>, HolderScanStatus) {
        let mut script = self
            .holders_script
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if !script.is_empty() {
            return script.remove(0);
        }
        let guard = self.holders.lock().unwrap_or_else(|e| e.into_inner());
        (guard.0.clone(), guard.1.unwrap_or(HolderScanStatus::Ok))
    }

    fn multi_open_tty_holders(&self, paths: &[PathBuf]) -> (Vec<u32>, HolderScanStatus) {
        self.multi_open_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.multi_open_result(paths)
    }

    /// 結果與 `multi_open_tty_holders` 相同，但不計入 `multi_open_calls`（原生版不重新列舉 `/proc`）。
    fn multi_open_tty_holders_among(&self, _daemon_pids: &[u32], paths: &[PathBuf]) -> (Vec<u32>, HolderScanStatus) {
        self.multi_open_fd_scans.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.multi_open_result(paths)
    }

    fn visit_multi_open_holders(&self, _daemon_pids: &[u32], paths: &[PathBuf], found: &mut dyn FnMut(usize, u32)) -> HolderScanStatus {
        self.multi_open_fd_scans.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if paths.is_empty() { return self.multi_open_result(&[]).1; }
        let rank = |s| match s {
            HolderScanStatus::Ok => 0,
            HolderScanStatus::Unknown => 1,
            HolderScanStatus::Unsupported => 2,
            HolderScanStatus::Permission | HolderScanStatus::Partial | HolderScanStatus::PartialOtherUid => 3,
        };
        let mut status = HolderScanStatus::Ok;
        // 原腳本逐 tty 消耗一筆；批次掃描仍須保留各 tty 不同的 holder 與錯誤狀態。
        for (index, path) in paths.iter().enumerate() {
            let (pids, next) = self.multi_open_result(std::slice::from_ref(path));
            if rank(next) > rank(status) { status = next; }
            for pid in pids { found(index, pid); }
        }
        status
    }

    fn pid_alive(&self, pid: u32) -> bool {
        self.apply_replacement();
        if let Some(alive) = self.alive_fn(pid) {
            return alive;
        }
        if let Some(gate) = self
            .gates
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&pid)
            .cloned()
        {
            return Self::gate_alive(&gate);
        }
        {
            let mut alive = self.alive.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(seq) = alive.get_mut(&pid) {
                return if seq.len() > 1 {
                    seq.remove(0)
                } else {
                    seq.first().copied().unwrap_or(false)
                };
            }
        }
        self.base
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|d| d.pid == pid)
    }

    fn proc_details(&self, pid: u32) -> Option<ProcDetails> {
        let details = self
            .details
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&pid)
            .cloned()?;
        // 與 `pid_alive` 同一存活判定：已結束的行程查不到辨識資訊（不消耗存活腳本）。
        if self.gate_says_gone(pid) {
            return None;
        }
        Some(details)
    }

    fn current_uid(&self) -> Option<u32> {
        *self.current_uid.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn proc_cgroup(&self, pid: u32) -> Option<String> {
        self.cgroups
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&pid)
            .cloned()
    }

    fn uart_holders_same_uid(&self, paths: &[PathBuf]) -> HolderScan {
        let mut guard = self.uart_holders.lock().unwrap_or_else(|e| e.into_inner());
        match guard.as_mut() {
            Some(seq) if seq.len() > 1 => seq.remove(0),
            Some(seq) if !seq.is_empty() => seq[0].clone(),
            _ => {
                drop(guard);
                HolderScan::from_pair(self.serialwrapd_tty_holders(paths))
            }
        }
    }

    fn identity_alive(&self, id: &ProcIdentity) -> bool {
        self.apply_replacement();
        if !self.pid_alive(id.pid) {
            return false;
        }
        // PID 重用：記錄於清單的 start_ticks 與呼叫端持有者不符即視為不相符（同 pid 不同 identity）。
        let recorded = self
            .base
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .flat_map(|d| d.tree.iter())
            .find(|p| p.pid == id.pid)
            .and_then(|p| p.start_ticks);
        match (recorded, id.start_ticks) {
            (Some(r), Some(s)) => r == s,
            _ => true,
        }
    }
}
