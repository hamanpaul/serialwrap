//! issue 414 W7：分享端到端測試的隔離 daemon。與正式 `serialwrapd` 走同一個入口，只換掉 Linux 沒有的東西。
//!
//! 由真的分享 supervisor 以正式參數啟動，因此設定只能放在執行檔旁邊，不能靠環境變數（supervisor 會清掉）：
//!
//! - `../ports.json`：`{"COM5":"BOARD-A17"}`，目前在場的 COM 與 USB 序號；空字串是認不出身分。每次查詢都重讀，可熱插。
//! - `ttys.json`：`{"COM5":"/dev/pts/7"}`，COM 實際接到的 PTY。
//! - `opens.txt`：每次進入底層開埠的 COM，成功與失敗都記；「其他 COM 零開埠」以此為準。
//! - `scans.txt`：每一輪裝置列舉看到的全部 COM；證明 daemon 看過熱插的埠，仍沒有開它。
//! - `rpc.txt`：daemon 收到的每一筆 RPC；「零派送」以此為準，不由客戶端的錯誤推論。
//! - `gate`：存在時停在建立分享守衛之前，並留下 `gate.seen`；用來在選定之後、守衛看到裝置之前換板。
//! - `linger`：存在時，開始停止之後仍照常服務既有連線一秒。真 daemon 很快就自己拒收，會遮住「先停 daemon、後關閘道」的錯誤。
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use sw_daemon::daemon_main::{run_with_hooks, DaemonHooks};
use sw_pal::{traits::*, ConsoleKind, DeviceBackendKind, RegistryView};
use sw_proto::pyjson::{self, PyValue};

const ENUM_USB: &str = "HKLM\\SYSTEM\\CurrentControlSet\\Enum\\USB";
const MODEL: &str = "VID_10C4&PID_EA60";
/// `daemon.stop` 由傳輸層直接處理，不經分派掛鉤；改在收到停止要求、尚未拒收請求時寫一行，之後的行就是停止後才到的請求。
const STOPPING: &str = "(stopping)";

#[derive(Clone)]
struct Bench(PathBuf);
impl Bench {
    fn table(&self, name: &str) -> Vec<(String, String)> {
        let raw = fs::read_to_string(self.0.join(name)).unwrap_or_default();
        let Ok(PyValue::Dict(rows)) = pyjson::loads(&raw) else { return Vec::new() };
        rows.0.iter().filter_map(|(com, v)| Some((com.clone(), v.as_str()?.to_string()))).collect()
    }
    fn ports(&self) -> Vec<(String, String)> {
        self.table("../ports.json")
    }
    /// COM5 與 `\\.\COM5` 是同一個埠。
    fn tty(&self, dev: &str) -> Option<String> {
        let com = dev.strip_prefix(r"\\.\").unwrap_or(dev);
        self.table("ttys.json").into_iter().find(|(name, _)| name == com).map(|(_, tty)| tty)
    }
}
/// 一行一筆；同一個檔案由多條執行緒寫入。
struct Log(Mutex<fs::File>);
impl Log {
    fn new(path: &Path) -> Arc<Self> {
        Arc::new(Self(Mutex::new(fs::OpenOptions::new().append(true).create(true).open(path).unwrap())))
    }
    fn line(&self, text: &str) {
        writeln!(self.0.lock().unwrap_or_else(|e| e.into_inner()), "{text}").unwrap();
    }
}

struct Ports(Bench);
impl RegistryView for Ports {
    fn enum_values(&self, key: &str) -> PalResult<Vec<(String, String)>> {
        let rows = if key == SERIALCOMM_KEY { self.0.ports() } else { Vec::new() };
        Ok(rows.into_iter().map(|(com, _)| (format!("\\Device\\{com}"), com)).collect())
    }
    fn enum_subkeys(&self, key: &str) -> PalResult<Vec<String>> {
        Ok(if key == ENUM_USB {
            vec![MODEL.into()]
        } else if key == format!("{ENUM_USB}\\{MODEL}") {
            self.0.ports().into_iter().map(|(_, serial)| serial).filter(|s| !s.is_empty()).collect()
        } else {
            Vec::new()
        })
    }
    fn query_string(&self, key: &str, name: &str) -> PalResult<Option<String>> {
        let found = self.0.ports().into_iter()
            .find(|(_, serial)| key == format!("{ENUM_USB}\\{MODEL}\\{serial}\\Device Parameters"));
        Ok(found.filter(|_| name == "PortName").map(|(com, _)| com))
    }
    fn present_instances(&self) -> PalResult<Vec<String>> {
        Ok(self.0.ports().into_iter().filter(|(_, s)| !s.is_empty()).map(|(_, s)| format!("USB\\{MODEL}\\{s}")).collect())
    }
}
/// 與 Windows 的來源相同：列出所有在場的 COM，由分享守衛決定哪一個能用。
struct Source(Bench, Arc<Log>);
impl DeviceSource for Source {
    fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> {
        let ports = self.0.ports();
        self.1.line(&ports.iter().map(|(com, _)| com.as_str()).collect::<Vec<_>>().join(" "));
        Ok(ports.into_iter().map(|(com, _)| (com.clone(), DeviceInfo::new(com.clone(), format!(r"\\.\{com}")))).collect())
    }
}
struct Wires {
    bench: Bench,
    opens: Arc<Log>,
    native: Arc<dyn SerialBackend>,
}
impl SerialBackend for Wires {
    fn open_exclusive(&self, dev: &DevicePath, cfg: &SerialConfig) -> Result<Box<dyn SerialHandle>, OpenError> {
        self.opens.line(&dev.0);
        let tty = self.bench.tty(&dev.0).ok_or_else(|| OpenError::NotFound(PalError::plain(PalErrorKind::NotFound, "沒有接線")))?;
        self.native.open_exclusive(&DevicePath(tty), cfg)
    }
}
struct Holders {
    bench: Bench,
    native: Arc<dyn UartExclusive>,
}
impl UartExclusive for Holders {
    fn probe_holders(&self, real_path: &str) -> HolderReport {
        self.native.probe_holders(&self.bench.tty(real_path).unwrap_or_else(|| real_path.into()))
    }
}

fn main() {
    let exe = std::env::current_exe().unwrap();
    let dir = exe.parent().unwrap().to_path_buf();
    let bench = Bench(dir.clone());
    let gate = dir.join("gate");
    if gate.exists() {
        fs::write(dir.join("gate.seen"), "").unwrap();
        while gate.exists() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    let mut p = sw_pal::native();
    p.caps.native_device = DeviceBackendKind::Win;
    p.caps.console_kind = ConsoleKind::TcpTelnet;
    p.console = Arc::new(sw_pal::console_pty::NativeConsoleFactory::new(ConsoleKind::TcpTelnet));
    p.registry = Arc::new(Ports(bench.clone()));
    let (source, scans) = (bench.clone(), Log::new(&dir.join("scans.txt")));
    p.devices = Box::new(move |_| Box::new(Source(source.clone(), scans.clone())));
    p.serial = Arc::new(Wires { bench: bench.clone(), opens: Log::new(&dir.join("opens.txt")), native: p.serial });
    p.uart_excl = Arc::new(Holders { bench, native: p.uart_excl });
    let rpc = Log::new(&dir.join("rpc.txt"));
    let stopped = rpc.clone();
    let linger = dir.join("linger");
    let hooks = DaemonHooks {
        rpc_call: Some(Box::new(move |method| rpc.line(method))),
        before_server_stop_accept: Some(Box::new(move || {
            stopped.line(STOPPING);
            if linger.exists() {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
        })),
        ..Default::default()
    };
    std::process::exit(run_with_hooks(std::env::args().collect(), p, hooks));
}
