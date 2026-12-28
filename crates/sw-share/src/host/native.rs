//! 分享端的原生接線：同目錄的 `serialwrapd` 與 `cloudflared`、控制通道、終端與命令流程。
//!
//! 連線碼只經 [`Terminal::invite`] 交給使用者；不寫檔、不進 argv、環境變數、狀態查詢或錯誤訊息。
use super::{
    options::{parse, Command, LogChoice, Start, USAGE},
    record::{step, Children, Home, Journal, HOW},
    run,
    target::{self, Exclusions, Port},
    DaemonChild, DaemonState, Daemons, Device, End, Failure, Holder, Holders, Invitation, Parts, Plan, ProbeState, ProviderChild,
    ProviderState, Providers, Public, Screen, Snapshot, Status, Stop, Timer, CLEANUP_PENDING, DAEMON_DOWN, EXCLUDED,
    INTEGRITY_FAILED, PROVIDER_UNAVAILABLE,
};
use crate::{
    link::{outer, read_line, TcpDaemon},
    wire::Client,
    Clock, Daemon, DaemonError,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    process::{Child, Command as Process, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, MutexGuard,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use sw_pal::{
    device_source::windows_usb::{read_usb_identities_noting, Unread, UsbIdentity},
    share_device::{canonical_com, CHOSEN_FILE, WAITING_LINE},
    share_host::{self, ControlListener, ControlStream, ReportPipe},
    traits::SERIALCOMM_KEY,
    PalErrorKind, RegistryView,
};
use sw_proto::{
    pypath::{HomeLookup, PathFlavor},
    runtime_paths::{resolve_config_path, EnvSnapshot, NativeTraits, RuntimePaths},
};
use zeroize::Zeroizing;

const UNSUPPORTED: &str = "SHARE_UNSUPPORTED";
/// 隨附的隧道程式版本與摘要；不符就不啟動，也不改抓其他來源。
pub const PROVIDER_VERSION: &str = "2026.12.2";
pub const PROVIDER_SHA256: &str = "6957105acaf646bd45a85f651057bde93738a7124dc41d6324f8abfe530a7264";
/// 只拿到 hostname、還沒看到連線登記時，多等這段時間才視為就緒。
const HOST_SETTLE: Duration = Duration::from_secs(10);
const MAX_LINE: u64 = 8192;

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn generation() -> Result<String, Failure> {
    let mut raw = [0; 16];
    getrandom::fill(&mut raw).map_err(|_| Failure::new(DAEMON_DOWN, "無法取得系統亂數"))?;
    Ok(hex(&raw))
}
/// 持續讀到 EOF；過長或非 UTF-8 的行不會擋住後續內容，子程序也不會因 pipe 塞滿而停住。
fn each_line(source: impl Read, mut f: impl FnMut(&str)) {
    let mut source = BufReader::new(source);
    let mut raw = Vec::new();
    while source.by_ref().take(MAX_LINE).read_until(b'\n', &mut raw).is_ok_and(|n| n > 0) {
        f(String::from_utf8_lossy(&raw).trim_end());
        raw.clear();
    }
}
/// 等到子程序確實結束；逾時回 `false`。
fn reaped(child: &Mutex<Child>, limit: Duration) -> bool {
    let end = Instant::now() + limit;
    loop {
        if matches!(held(child).try_wait(), Ok(Some(_))) {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}
/// 記下剛啟動的子程序；記不下來就結束它，不留下日後無法證明身分的行程。
fn recorded(children: &Children, role: &str, child: &mut Child) -> io::Result<()> {
    step();
    children.add(role, child).inspect_err(|_| {
        let _ = child.kill();
        let _ = child.wait();
    })
}
fn killed(child: &Mutex<Child>) -> bool {
    let _ = held(child).kill();
    reaped(child, Duration::from_secs(5))
}

/// 本機元件與既有設定的位置。
struct Site {
    /// 本使用者固定的分享工作目錄；新的分享只放這裡。
    base: PathBuf,
    /// 舊版的工作目錄，隨視窗的 `TEMP` 而變；只看有沒有那時留下的分享。
    old: Option<PathBuf>,
    bin: PathBuf,
    config: Option<PathBuf>,
    registry: Arc<dyn RegistryView + Sync>,
    digest: String,
    /// 只有 test-fakes 建置會有值：假隧道寫入 loopback 位址的檔案，代替公開入口。
    fake: Option<PathBuf>,
}
impl Site {
    fn native() -> Result<Self, Failure> {
        #[cfg(feature = "test-fakes")]
        if let Some(path) = std::env::var_os("SERIALWRAP_TEST_SHARE_SITE") {
            return Self::fake(Path::new(&path)).ok_or_else(|| Failure::new(UNSUPPORTED, "測試位置無法讀取"));
        }
        let base = share_host::base_dir().map_err(|_| Failure::new(UNSUPPORTED, "share 只能在 Windows 執行"))?;
        let old = share_host::old_base_dir().ok();
        let bin = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf))
            .ok_or_else(|| Failure::new(UNSUPPORTED, "找不到安裝目錄"))?;
        let platform = sw_pal::native_client();
        let config = user_config(&platform)?;
        Ok(Self { base, old, bin, config: Some(config), registry: platform.registry, digest: PROVIDER_SHA256.into(), fake: None })
    }
    #[cfg(feature = "test-fakes")]
    fn fake(path: &Path) -> Option<Self> {
        let site: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        let at = |key: &str| site[key].as_str().map(PathBuf::from);
        super::record::DIE_AFTER.store(site["die_after"].as_u64().unwrap_or(0) as u32, Ordering::SeqCst);
        Some(Self {
            base: at("base")?, old: at("old"), bin: at("bin")?, config: at("config"), registry: Arc::new(TestPorts(at("ports")?)),
            digest: site["digest"].as_str()?.into(), fake: Some(at("public")?),
        })
    }
    /// 已經存在的工作目錄。只有確定不存在才略過；看不到或不是只屬於目前使用者時失敗，不得當成沒有分享。
    /// 兩個位置可能是同一個目錄的不同名稱（`..`、短檔名、連結），依檔案系統識別只列一次，否則會把自己的鎖當成另一場。
    fn homes(&self) -> Result<Vec<Home>, Failure> {
        let (mut homes, mut known) = (Vec::new(), Vec::new());
        for base in std::iter::once(&self.base).chain(&self.old) {
            let unsure = |e: io::Error| Failure::new(CLEANUP_PENDING, format!(
                "無法確認 {} 是否還有分享（{}）；沒有停止或刪除任何東西，請確認可以讀取這個位置後再執行一次", base.display(), e.kind()));
            match fs::symlink_metadata(base) {
                Ok(_) => {
                    let home = Home::open(base)?;
                    let id = share_host::identity(base).map_err(unsure)?;
                    if !known.contains(&id) {
                        known.push(id);
                        homes.push(home);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(unsure(e)),
            }
        }
        Ok(homes)
    }
    fn program(&self, name: &str) -> PathBuf {
        self.bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
    }
    /// 隧道程式可放在程式目錄，或本使用者專屬的分享工作目錄（安裝版的程式目錄有完整性清單，不能放額外檔案）。
    /// 兩處都要通過同一個摘要核對才會執行。
    fn provider(&self) -> [PathBuf; 2] {
        let beside = self.program("cloudflared");
        let placed = self.base.join(beside.file_name().unwrap_or_default());
        [beside, placed]
    }
    fn exclusions(&self) -> Result<Exclusions, Failure> {
        let text = match self.config.as_ref().map(fs::read_to_string) {
            None => None,
            Some(Ok(text)) => Some(text),
            Some(Err(e)) if e.kind() == io::ErrorKind::NotFound => None,
            Some(Err(_)) => return Err(Failure::new(EXCLUDED, "無法讀取既有 config.yaml 的 COM 排除規則，未開啟任何 COM")),
        };
        target::exclusions(text.as_deref())
    }
}
struct SysHome<'a>(&'a dyn sw_pal::SysEnv);
impl HomeLookup for SysHome<'_> {
    fn current_user_home(&self) -> Option<String> {
        self.0.current_user_home()
    }
    fn user_home(&self, user: &str) -> Option<String> {
        self.0.user_home(user)
    }
}
/// 與 CLI 相同的設定檔尋找順序；只用來讀取排除規則。
fn user_config(platform: &sw_pal::ClientPlatform) -> Result<PathBuf, Failure> {
    let pairs = platform.env.vars();
    let (env, flavor) = match platform.caps.path_flavor {
        sw_pal::PalPathFlavor::Windows => (EnvSnapshot::from_pairs_fold_upper(pairs), PathFlavor::Windows),
        sw_pal::PalPathFlavor::Posix => (EnvSnapshot::from_pairs(pairs), PathFlavor::Posix),
    };
    let home = SysHome(platform.env.as_ref());
    let native = NativeTraits { default_endpoint_is_tcp: flavor == PathFlavor::Windows, path_flavor: flavor };
    let paths = RuntimePaths::resolve(&env, native, &home)
        .map_err(|_| Failure::new(EXCLUDED, "SERIALWRAP_TCP_PORT 不合法，無法確認既有設定位置，未開啟任何 COM"))?;
    let path = resolve_config_path(&env, &paths, &paths.system_config_path, flavor, &home, &|p| Path::new(p).exists());
    Ok(path.into())
}
#[cfg(feature = "test-fakes")]
/// 每次查詢都重讀 `{"COM5":"BOARD-A17"}`，測試可在執行中換板或拔除；序號為空字串時沒有 USB 身分。
/// 同目錄有 `ports.next.json` 時，在列舉序列埠的前一刻換上它的內容，只換一次。
/// 同目錄有 `ports.unreadable` 時，`list` 讀不到序列埠清單，`devices` 讀不到在場的裝置。
struct TestPorts(PathBuf);
#[cfg(feature = "test-fakes")]
impl TestPorts {
    fn rows(&self) -> Vec<(String, String)> {
        let map: Value = fs::read(&self.0).ok().and_then(|raw| serde_json::from_slice(&raw).ok()).unwrap_or_default();
        map.as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("").to_string())).collect()
    }
    fn readable(&self, what: &str) -> sw_pal::PalResult<()> {
        match fs::read_to_string(self.0.with_file_name("ports.unreadable")) {
            Ok(broken) if broken == what => Err(sw_pal::PalError::plain(PalErrorKind::PermissionDenied, "測試：登錄讀不到")),
            _ => Ok(()),
        }
    }
}
#[cfg(feature = "test-fakes")]
impl RegistryView for TestPorts {
    fn enum_values(&self, key: &str) -> sw_pal::PalResult<Vec<(String, String)>> {
        if key != SERIALCOMM_KEY {
            return Ok(Vec::new());
        }
        self.readable("list")?;
        let _ = fs::rename(self.0.with_file_name("ports.next.json"), &self.0);
        Ok(self.rows().into_iter().map(|(com, _)| (format!("\\Device\\{com}"), com)).collect())
    }
    fn enum_subkeys(&self, key: &str) -> sw_pal::PalResult<Vec<String>> {
        Ok(match key.rsplit_once('\\') {
            Some((_, "USB")) => vec!["VID_10C4&PID_EA60".into()],
            Some((_, "VID_10C4&PID_EA60")) => self.rows().into_iter().map(|(_, s)| s).filter(|s| !s.is_empty()).collect(),
            _ => Vec::new(),
        })
    }
    fn query_string(&self, key: &str, name: &str) -> sw_pal::PalResult<Option<String>> {
        Ok(self.rows().into_iter().find(|(_, s)| !s.is_empty() && name == "PortName" && key.contains(&format!("\\{s}\\"))).map(|(com, _)| com))
    }
    fn present_instances(&self) -> sw_pal::PalResult<Vec<String>> {
        self.readable("devices")?;
        Ok(self.rows().into_iter().map(|(_, s)| format!("USB\\VID_10C4&PID_EA60\\{s}")).collect())
    }
}

/// 有任何子程序無法確認結束時設定；這時不處置 RX 紀錄，避免匯出仍在寫入的檔案。
type Stuck = Arc<AtomicBool>;

#[derive(Default)]
struct Notes {
    busy: bool,
    waited: bool,
    /// daemon 拒絕啟動時給的分類。
    refused: Option<String>,
    last: String,
    /// stderr 已讀到結尾，之後不會再有新內容。
    ended: bool,
}
struct NativeDaemon {
    com: String,
    child: Mutex<Child>,
    endpoint: Arc<Mutex<Option<SocketAddr>>>,
    notes: Arc<Mutex<Notes>>,
    stuck: Stuck,
}
impl DaemonChild for NativeDaemon {
    fn pid(&self) -> u32 {
        held(&self.child).id()
    }
    fn state(&self) -> DaemonState {
        match held(&self.child).try_wait() {
            Ok(Some(_)) => DaemonState::Exited,
            _ if held(&self.endpoint).is_some() => DaemonState::Up,
            _ => DaemonState::Starting,
        }
    }
    fn connect(&self) -> Result<Box<dyn Daemon>, DaemonError> {
        let address = (*held(&self.endpoint)).ok_or(DaemonError::Unavailable)?;
        // 子程序結束後，其他程式可能接手同一個埠；前後都存活才證明對方就是它。
        if self.state() != DaemonState::Up {
            return Err(DaemonError::Unavailable);
        }
        let rpc = TcpDaemon::connect(address)?;
        if self.state() != DaemonState::Up {
            return Err(DaemonError::Unavailable);
        }
        Ok(Box::new(rpc))
    }
    fn busy(&self) -> bool {
        std::mem::take(&mut held(&self.notes).busy)
    }
    fn settled(&self) -> bool {
        held(&self.notes).ended
    }
    fn reason(&self) -> Option<Failure> {
        let notes = held(&self.notes);
        if let Some(reason) = &notes.refused {
            return Some(target::refusal(&self.com, reason));
        }
        let last = if notes.last.is_empty() { String::new() } else { format!("：{}", notes.last) };
        if notes.waited {
            // 沒有 USB 身分的埠不能證明等候前後是同一個裝置，daemon 會拒絕接手。
            return Some(Failure::new(DAEMON_DOWN, format!("等候被占用的 COM 時隔離 daemon 已結束；請先關閉占用的程式再重新分享{last}")));
        }
        (!last.is_empty()).then(|| Failure::new(DAEMON_DOWN, format!("隔離 daemon 已結束{last}")))
    }
    fn stop(&self) -> bool {
        // 有序停止會先關閉序列埠再退出；沒有回報 endpoint 或逾時才強制終止。
        let asked = self.connect().and_then(|mut rpc| rpc.call("daemon.stop", json!({}))).is_ok();
        let done = (asked && reaped(&self.child, Duration::from_secs(10))) || killed(&self.child);
        if !done {
            self.stuck.store(true, Ordering::SeqCst);
        }
        done
    }
}
struct NativeDaemons {
    program: PathBuf,
    root: PathBuf,
    com: String,
    registry: Arc<dyn RegistryView + Sync>,
    /// 最近一次核准的裝置；認不出身分的埠為 `None`。
    approved: Option<UsbIdentity>,
    children: Children,
    stuck: Stuck,
}
impl NativeDaemons {
    /// 目前插在所選 COM 上的裝置；與核准的那一個比對不上時，`unread` 說明是不是因為有內容讀不到。
    fn now(&self) -> (Option<UsbIdentity>, bool) {
        let mut unread = Unread::of(&self.com);
        let now = read_usb_identities_noting(&*self.registry, &mut unread).remove(&self.com);
        let unread = if now.is_some() { unread.serial } else { unread.identity };
        (now, unread)
    }
}
impl Daemons for NativeDaemons {
    fn start(&mut self) -> Result<Arc<dyn DaemonChild>, Failure> {
        let failed = |_: io::Error| Failure::new(DAEMON_DOWN, "無法啟動同目錄的 serialwrapd");
        // 核准之後仍可能換板：告訴 daemon 核准的是哪一塊，由它在開埠前拒絕其他板子。
        fs::write(self.root.join(CHOSEN_FILE), self.approved.as_ref().map_or("", |id| &id.instance))
            .map_err(|_| Failure::new(DAEMON_DOWN, "無法記下所選的裝置，沒有啟動 serialwrapd"))?;
        let generation = generation()?;
        let pipe = ReportPipe::new().map_err(failed)?;
        let mut command = Process::new(&self.program);
        command.arg("--share-device").arg(&self.com).arg("--share-root").arg(&self.root)
            .arg("--share-report-pipe").arg(pipe.raw().to_string()).arg("--share-generation").arg(&generation)
            .current_dir(&self.root).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        share_host::isolate(&mut command);
        let mut child = command.spawn().map_err(failed)?;
        recorded(&self.children, "serialwrapd", &mut child).map_err(failed)?;
        // 立即放掉本行程的寫端：後續啟動的子程序不會繼承，daemon 退出時讀端也能看到 EOF。
        let reader = pipe.into_reader();
        let errors = child.stderr.take();
        let (endpoint, notes) = (Arc::new(Mutex::new(None)), Arc::new(Mutex::new(Notes::default())));
        let slot = endpoint.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            if let Ok(Some(raw)) = read_line(&mut reader, 4096) {
                *held(&slot) = reported(&raw, &generation);
            }
        });
        let seen = notes.clone();
        thread::spawn(move || {
            if let Some(errors) = errors {
                each_line(errors, |line| note(&mut held(&seen), line));
            }
            held(&seen).ended = true;
        });
        Ok(Arc::new(NativeDaemon { com: self.com.clone(), child: Mutex::new(child), endpoint, notes, stuck: self.stuck.clone() }))
    }
    fn chosen(&mut self) -> Device {
        let (now, unread) = self.now();
        // 選定時就讀不到序號而沒有規則需要它的裝置，仍是同一個節點就算相同；兩次都認不出身分時，則不能有內容讀不到。
        let unchanged = now == self.approved && (now.is_some() || !unread);
        if unchanged || target::same_board(self.approved.as_ref(), now.as_ref()) {
            self.approved = now;
            return Device::Same;
        }
        if unread { Device::Unreadable } else { Device::Unproven }
    }
    fn device(&mut self) -> Device {
        let Ok(rows) = self.registry.enum_values(SERIALCOMM_KEY) else { return Device::Unlisted };
        if !rows.iter().any(|(_, com)| canonical_com(com).as_deref() == Some(self.com.as_str())) {
            return Device::Missing;
        }
        let (now, unread) = self.now();
        if !target::same_board(self.approved.as_ref(), now.as_ref()) {
            return if unread { Device::Unreadable } else { Device::Unproven };
        }
        // 同一塊板重新列舉後，PnP 節點可能不同；之後以新的為準。
        self.approved = now;
        Device::Same
    }
}
/// 只接受本次世代回報的 loopback endpoint。
fn reported(raw: &[u8], generation: &str) -> Option<SocketAddr> {
    let value: Value = serde_json::from_slice(raw).ok()?;
    let address: SocketAddr = value["endpoint"].as_str()?.strip_prefix("tcp://")?.parse().ok()?;
    (value["generation"] == generation && address.ip() == Ipv4Addr::LOCALHOST && address.port() != 0).then_some(address)
}
fn note(notes: &mut Notes, line: &str) {
    if line.contains(WAITING_LINE) {
        notes.busy = true;
        notes.waited = true;
    } else if let Some(reason) = line.strip_prefix("serialwrapd: ").filter(|reason| reason.starts_with(EXCLUDED)) {
        // 只認啟動被拒的那一種格式；執行中的診斷也可能提到同一個錯誤碼，不得蓋掉真正結束的原因。
        notes.refused = Some(reason.into());
    } else if !line.trim().is_empty() {
        notes.last = line.chars().filter(|c| !c.is_control()).take(200).collect();
    }
}

/// 私有參數：supervisor 以它重新執行同目錄的 `serialwrap-share`，查詢誰占用了 COM。
const LOOKUP: &str = "port-holders";
#[derive(serde::Deserialize)]
struct Lookup {
    com: String,
    ours: Vec<u32>,
}
#[derive(serde::Deserialize)]
struct Found {
    pid: u32,
    name: String,
}
/// 查詢行程本身：stdin 收一行要求，stdout 回一行清單；任何失敗都是空清單。卡住的執行緒隨行程結束。
fn lookup() -> i32 {
    let asked = read_line(&mut io::stdin().lock(), 4096).ok().flatten().and_then(|raw| serde_json::from_slice::<Lookup>(&raw).ok());
    let found = asked.and_then(|a| share_host::port_holders(&canonical_com(&a.com)?, &a.ours).ok()).unwrap_or_default();
    print(&found.iter().map(|h| json!({"pid":h.pid,"name":h.name})).collect())
}
/// 每次查詢都在一個用完即丟的行程進行：名稱查詢可能永遠不返回，只有結束行程才收得回來。
struct NativeHolders {
    program: PathBuf,
    com: String,
    children: Children,
    running: Option<(Mutex<Child>, mpsc::Receiver<Vec<Holder>>)>,
    /// 曾有查詢行程無法確認結束；之後不再啟動新的，避免越積越多。
    lost: bool,
}
impl NativeHolders {
    fn launch(&self, daemon: u32) -> io::Result<(Mutex<Child>, mpsc::Receiver<Vec<Holder>>)> {
        let mut command = Process::new(&self.program);
        command.arg(LOOKUP).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        share_host::isolate(&mut command);
        let mut child = command.spawn()?;
        // 收到要求之前它不會結束，因此一定記得到身分。
        recorded(&self.children, "serialwrap-share", &mut child)?;
        let (ask, answer) = (child.stdin.take(), child.stdout.take());
        if let Some(mut ask) = ask {
            let _ = writeln!(ask, "{}", json!({"com":self.com,"ours":[std::process::id(), daemon]}));
        }
        let (send, receive) = mpsc::channel();
        thread::spawn(move || {
            let raw = answer.and_then(|answer| read_line(&mut BufReader::new(answer), 65536).ok().flatten());
            let rows = raw.and_then(|raw| serde_json::from_slice::<Vec<Found>>(&raw).ok()).unwrap_or_default();
            let _ = send.send(rows.into_iter().filter(|r| !r.name.is_empty()).map(|r| Holder { pid: r.pid, name: r.name }).collect());
        });
        Ok((Mutex::new(child), receive))
    }
}
impl Holders for NativeHolders {
    fn start(&mut self, daemon: u32) {
        self.stop();
        self.running = if self.lost { None } else { self.launch(daemon).ok() };
    }
    fn poll(&mut self) -> Option<Vec<Holder>> {
        match self.running.as_ref().map(|(_, answer)| answer.try_recv()) {
            Some(Err(mpsc::TryRecvError::Empty)) => None,
            Some(Ok(found)) => Some(found),
            _ => Some(Vec::new()),
        }
    }
    fn stop(&mut self) {
        if let Some((child, _)) = self.running.take() {
            let _ = held(&child).kill();
            self.lost |= !reaped(&child, Duration::from_secs(1));
        }
    }
}

struct NativeProvider {
    child: Mutex<Child>,
    seen: Arc<Mutex<Tunnel>>,
    stuck: Stuck,
}
#[derive(Default)]
struct Tunnel {
    host: Option<(String, Instant)>,
    registered: bool,
}
impl Tunnel {
    fn read(&mut self, line: &str) {
        if self.host.is_none() {
            self.host = public_host(line).map(|host| (host, Instant::now()));
        }
        self.registered |= line.contains("Registered tunnel connection");
    }
}
/// 由 provider 輸出取出本次公開 hostname；API 主機與其他網址不算。
fn public_host(line: &str) -> Option<String> {
    line.split("https://").skip(1).find_map(|rest| {
        let host: String = rest.chars().take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '.')).collect();
        let label = host.strip_suffix(".trycloudflare.com")?;
        (!label.is_empty() && !label.contains('.') && label != "api").then(|| host.clone())
    })
}
impl ProviderChild for NativeProvider {
    fn state(&mut self) -> ProviderState {
        if matches!(held(&self.child).try_wait(), Ok(Some(_))) {
            return ProviderState::Exited;
        }
        let seen = held(&self.seen);
        match &seen.host {
            Some((host, at)) if seen.registered || at.elapsed() >= HOST_SETTLE => ProviderState::Ready(host.clone()),
            _ => ProviderState::Starting,
        }
    }
    fn stop(&mut self) -> bool {
        let done = killed(&self.child);
        if !done {
            self.stuck.store(true, Ordering::SeqCst);
        }
        done
    }
}
struct NativeProviders {
    /// 依序尋找的位置；核對通過後只剩實際使用的那一個。
    places: Vec<PathBuf>,
    dir: PathBuf,
    digest: String,
    /// 核對後保持開啟；Windows 上其他程序在分享期間不能改寫或替換這個檔案。
    pinned: Option<File>,
    children: Children,
    stuck: Stuck,
}
impl Providers for NativeProviders {
    fn verify(&mut self) -> Result<(), Failure> {
        let places = self.places.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(" 或 ");
        let missing = |_: io::Error| Failure::new(PROVIDER_UNAVAILABLE, format!("找不到或無法讀取 cloudflared {PROVIDER_VERSION}，請放在 {places}；未開啟任何 COM"));
        let program = self.places.iter().find(|p| p.exists()).or(self.places.first()).cloned().unwrap_or_default();
        let mut file = share_host::open_pinned(&program).map_err(missing)?;
        let mut hash = Sha256::new();
        io::copy(&mut file, &mut hash).map_err(missing)?;
        if hex(&hash.finalize()) != self.digest {
            return Err(Failure::new(INTEGRITY_FAILED, format!("{} 的 SHA-256 與 cloudflared {PROVIDER_VERSION} 不符，未執行也未開啟任何 COM", program.display())));
        }
        self.places = vec![program];
        self.pinned = Some(file);
        Ok(())
    }
    fn start(&mut self, origin: SocketAddr) -> Result<Box<dyn ProviderChild>, Failure> {
        let failed = |_: io::Error| Failure::new(PROVIDER_UNAVAILABLE, "無法啟動隧道程式");
        // 明確給私有設定檔，避免採用使用者既有的 tunnel 設定或憑證。
        let config = self.dir.join("config.yml");
        fs::write(&config, "no-autoupdate: true\n").map_err(failed)?;
        let Some(program) = self.pinned.as_ref().and(self.places.first()) else { return Err(failed(io::ErrorKind::NotFound.into())) };
        let mut command = Process::new(program);
        command.args(["tunnel", "--config"]).arg(&config).args(["--no-autoupdate", "--url"]).arg(format!("http://{origin}"))
            .env_clear().current_dir(&self.dir).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        for key in ["SystemRoot", "SystemDrive", "windir"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        for key in ["TEMP", "TMP", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
            command.env(key, &self.dir);
        }
        share_host::isolate(&mut command);
        let mut child = command.spawn().map_err(failed)?;
        recorded(&self.children, "cloudflared", &mut child).map_err(failed)?;
        let seen = Arc::new(Mutex::new(Tunnel::default()));
        let (errors, lines) = (child.stderr.take(), seen.clone());
        thread::spawn(move || {
            if let Some(errors) = errors {
                each_line(errors, |line| held(&lines).read(line));
            }
        });
        Ok(Box::new(NativeProvider { child: Mutex::new(child), seen, stuck: self.stuck.clone() }))
    }
}

/// 每次驗證在獨立執行緒撥號，狀態機仍能即時處理停止；放棄等待時該執行緒自行逾時結束。
struct Dial {
    fake: Option<PathBuf>,
    reply: Option<mpsc::Receiver<ProbeState>>,
}
impl Public for Dial {
    fn start(&mut self, host: &str, pin: &str, request: Value) {
        let (send, receive) = mpsc::channel();
        let (host, pin, fake) = (host.to_string(), pin.to_string(), self.fake.as_ref().map(|p| fs::read_to_string(p).unwrap_or_default()));
        self.reply = Some(receive);
        thread::spawn(move || {
            let state = match outer(&host, fake.as_deref()).and_then(|s| Client::connect(s, &host, &pin)) {
                Err(()) => ProbeState::NotSent,
                Ok(mut client) => client.call(request).map_or(ProbeState::Lost, ProbeState::Reply),
            };
            let _ = send.send(state);
        });
    }
    fn poll(&mut self) -> ProbeState {
        match self.reply.as_ref().map(mpsc::Receiver::try_recv) {
            Some(Err(mpsc::TryRecvError::Empty)) => ProbeState::Pending,
            Some(Ok(state)) => state,
            _ => ProbeState::Lost,
        }
    }
}
struct WallTimer {
    begun: Instant,
    stop: Stop,
    /// 測試把要快轉的秒數寫進這個檔案，不必真的等五分鐘或八小時。
    #[cfg(feature = "test-fakes")]
    ahead: Option<PathBuf>,
}
impl Clock for WallTimer {
    fn now(&self) -> Duration {
        #[cfg(feature = "test-fakes")]
        if let Some(seconds) = self.ahead.as_ref().and_then(|p| fs::read_to_string(p).ok()?.trim().parse().ok()) {
            return self.begun.elapsed() + Duration::from_secs(seconds);
        }
        self.begun.elapsed()
    }
}
impl Timer for WallTimer {
    fn unix_seconds(&self) -> u64 {
        SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
    }
    fn wait(&self, d: Duration) {
        self.stop.wait_beyond(0, d);
    }
}

/// 使用者看到的文字；進度一律走 stderr，stdout 只有分享內容或錯誤 JSON。
struct Terminal {
    json: bool,
    stop_command: String,
    invited: Arc<AtomicBool>,
    stop: Stop,
}
fn say(line: &str) {
    let _ = writeln!(io::stderr().lock(), "{line}");
}
/// 內含連線碼；只用於 stdout，輸出後清零。
fn invitation_text(i: &Invitation, stop_command: &str, json: bool) -> Zeroizing<String> {
    let port = i.console_url.rsplit(':').next().unwrap_or("");
    let connect = Zeroizing::new(format!("serialwrap connect '{}'", i.code));
    // 不把連線碼放進 argv 的用法：執行後才貼上碼。
    let stdin = "serialwrap connect --code-stdin";
    if json {
        let mut value = json!({"ok":true,"com":i.com,"state":i.state,"capabilities":{"command":i.command},"console_url":i.console_url,
            "connect_command":*connect,"connect_stdin_command":stdin,"connection_code":*i.code,"expires_at":i.expires_at,"stop_command":stop_command});
        let text = Zeroizing::new(format!("{value}\n"));
        for key in ["connect_command", "connection_code"] {
            if let Value::String(code) = &mut value[key] {
                zeroize::Zeroize::zeroize(code);
            }
        }
        return text;
    }
    let power = if i.command { "可以執行命令與觀看" } else { "只能觀看（未指定 --profile，或裝置尚未 READY）" };
    Zeroizing::new(format!(
        "\n已分享 {com}（{state}）\n\
         本機 console：{url}\n\
         Tera Term：ttermpro.exe 127.0.0.1:{port} /nossh /T=1\n\
         遠端權限：{power}\n\
         請對方在 5 分鐘內執行（只能使用一次）：\n\n  {connect}\n\n\
         對方的主機有其他使用者時，請改執行 {stdin}，再貼上單引號內的連線碼\n\
         停止：按 Ctrl+C，或在另一個 PowerShell 執行 {stop_command}\n",
        com = i.com, state = i.state, url = i.console_url, connect = *connect,
    ))
}
impl Screen for Terminal {
    fn progress(&mut self, line: &str) {
        say(line);
    }
    fn invite(&mut self, invitation: &Invitation) {
        let text = invitation_text(invitation, &self.stop_command, self.json);
        let mut out = io::stdout().lock();
        self.invited.store(true, Ordering::SeqCst);
        // 使用者拿不到連線碼時，這場分享沒有意義；直接停止並釋放 COM。
        if out.write_all(text.as_bytes()).and_then(|()| out.flush()).is_err() {
            self.stop.request();
        }
    }
}

fn snapshot(s: &Snapshot) -> Value {
    json!({"ok":true,"active":true,"com":s.com,"phase":s.phase,"remote":s.remote,"console_url":s.console_url,"expires_at":s.expires_at})
}
/// 由另一個終端的 `share stop` 提出的要求。
#[derive(Default)]
struct Asked {
    stop: AtomicBool,
    /// 對方明確指定了 RX 紀錄去留；以較晚的這個選擇為準，本行程不處置。
    settles: AtomicBool,
}
/// 控制通道只有兩個動作；`stop` 只提出要求，實際收尾仍由狀態機的唯一路徑完成。
fn serve_control(mut listener: ControlListener, status: Status, stop: Stop, asked: Arc<Asked>) {
    thread::spawn(move || loop {
        let Ok(stream) = listener.accept() else {
            thread::sleep(Duration::from_millis(100));
            continue;
        };
        let (status, stop, asked) = (status.clone(), stop.clone(), asked.clone());
        thread::spawn(move || {
            let mut stream = BufReader::new(stream);
            let Ok(Some(raw)) = read_line(&mut stream, 256) else { return };
            let request: Value = serde_json::from_slice(&raw).unwrap_or_default();
            let reply = match request["op"].as_str() {
                Some("status") => snapshot(&status.get()),
                Some("stop") => {
                    // 先記下再喚醒；狀態機醒來時就能看到由誰處置 RX 紀錄。
                    asked.settles.fetch_or(request["log"] == true, Ordering::SeqCst);
                    asked.stop.store(true, Ordering::SeqCst);
                    stop.request();
                    json!({"ok":true,"com":status.get().com})
                }
                _ => json!({"ok":false}),
            };
            let _ = writeln!(stream.get_mut(), "{reply}").and_then(|()| stream.get_mut().flush());
        });
    });
}
/// 在獨立執行緒詢問：named pipe 的同步讀取沒有逾時，對方卡住時呼叫端仍要能回報。
fn ask_running(home: &Home, journal: &Journal, request: Value) -> Option<Value> {
    let (dir, generation) = (home.work(journal), journal.generation.clone());
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let ask = || -> Option<Value> {
            let stream = ControlStream::connect(&dir, &generation, Duration::from_secs(3)).ok()?;
            let mut stream = BufReader::new(stream);
            writeln!(stream.get_mut(), "{request}").ok()?;
            serde_json::from_slice(&read_line(&mut stream, 8192).ok()??).ok()
        };
        let _ = send.send(ask());
    });
    receive.recv_timeout(Duration::from_secs(5)).ok()?
}
#[cfg(test)]
thread_local! {
    /// 測試的同步點：這個執行緒取鎖第一次遇到有人持有時執行一次，完成之後才繼續。
    static CONTENDED: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}
/// 整場分享與紀錄處置共用的跨行程鎖；持有者結束時由作業系統釋放。
fn lock(home: &Home, limit: Duration) -> Result<Option<sw_pal::fs_ops::FileLockGuard>, Failure> {
    let platform = sw_pal::native_client();
    let end = Instant::now() + limit;
    loop {
        match platform.fs.file_lock_exclusive(&home.path().join("lock"), false) {
            Ok(guard) => return Ok(Some(guard)),
            Err(e) if e.kind != PalErrorKind::WouldBlock => return Err(Failure::new(CLEANUP_PENDING, "無法鎖定分享工作目錄")),
            Err(_) => {}
        }
        #[cfg(test)]
        if let Some(meanwhile) = CONTENDED.take() {
            meanwhile();
        }
        if Instant::now() >= end {
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// `serialwrap share …` 的入口；第一個參數固定是主 CLI 轉交時保留的 `share`。
pub fn main(args: &[OsString]) -> i32 {
    if matches!(args, [only] if only == LOOKUP) {
        return lookup();
    }
    let args: Option<Vec<String>> = args.iter().map(|a| a.to_str().map(str::to_string)).collect();
    let parsed = match args.as_deref() {
        Some([first, rest @ ..]) if first == "share" => parse(rest),
        _ => Err("請使用 serialwrap share".into()),
    };
    let invited = Arc::new(AtomicBool::new(false));
    let result = match parsed {
        Err(message) => Err(Failure::new("INVALID_ARGS", message)),
        Ok(Command::Help) => {
            let _ = writeln!(io::stdout().lock(), "{USAGE}");
            return 0;
        }
        Ok(command) => Site::native().and_then(|site| match command {
            Command::Start(options) => start(&site, options, &invited),
            Command::Stop(choice) => stop(&site, &choice).map(|v| print(&v)),
            _ => status(&site).map(|v| print(&v)),
        }),
    };
    result.unwrap_or_else(|failure| {
        // 已公布後 stdout 已有一份成功內容，錯誤只寫 stderr，避免呼叫端讀到兩個結果。
        if !invited.load(Ordering::SeqCst) {
            print(&json!({"ok":false,"error_code":failure.code,"message":failure.message}));
        }
        say(&format!("serialwrap: share failed: {}: {}", failure.code, failure.message));
        if failure.code == "INVALID_ARGS" { 2 } else { 1 }
    })
}
fn print(value: &Value) -> i32 {
    i32::from(writeln!(io::stdout().lock(), "{value}").is_err())
}

/// 可以讓使用者選擇的候選清單；沒有終端時不猜測。
fn listed(site: &Site, rules: &Exclusions) -> Result<Vec<Port>, Failure> {
    let ports = target::candidates(&site.registry, rules)?;
    if ports.is_empty() {
        return Err(Failure::new(target::NO_TARGET, "目前沒有可分享的 COM"));
    }
    if !io::stdin().is_terminal() {
        return Err(Failure::new("INVALID_ARGS", format!("請指定要分享的 COM；可分享：{}", target::names(&ports))));
    }
    Ok(ports)
}
/// 讀使用者輸入的一行；停止要求的次數超過 `seen` 時不再等待，回 `None`。EOF 與讀取失敗都是空字串。
fn typed(stop: &Stop, seen: u32) -> Option<String> {
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut line = String::new();
        let _ = io::stdin().lock().read_line(&mut line);
        let _ = send.send(line);
    });
    loop {
        if let Ok(line) = receive.try_recv() {
            return Some(line);
        }
        if stop.wait_beyond(seen, Duration::from_millis(100)) {
            return None;
        }
    }
}
/// 由清單選擇；取消、Ctrl+C 與另一個視窗的 `share stop` 都回 `None`。
fn choose(ports: &[Port], stop: &Stop) -> Option<Port> {
    say("可分享的 COM：");
    for (i, port) in ports.iter().enumerate() {
        say(&format!("  {}. {}", i + 1, port.com));
    }
    say("輸入編號或 COM 名稱（直接按 Enter 取消）：");
    target::pick(&typed(stop, 0)?, ports)
}
/// 收尾時詢問 RX 紀錄去留；再按一次 Ctrl+C、EOF 或空白都是稍後再決定。
fn ask_log(stop: &Stop) -> LogChoice {
    say("要保留這次的 RX 紀錄嗎？輸入檔案路徑保留，輸入 discard 丟棄，直接按 Enter 稍後再決定：");
    match typed(stop, stop.count()).unwrap_or_default().trim() {
        "" => LogChoice::Ask,
        "discard" => LogChoice::Discard,
        path => super::options::log_path(path).map_or_else(|e| { say(&e); LogChoice::Ask }, LogChoice::Keep),
    }
}
fn dispose(home: &Home, choice: &LogChoice, stop: &Stop) -> Result<Value, Failure> {
    match home.finish(choice) {
        // 只有使用者選擇就能續做的失敗才詢問；其他失敗換個選項也不會不同。
        Err(f) if *choice == LogChoice::Ask && f.message.contains(HOW) && io::stdin().is_terminal() => home.finish(&ask_log(stop)),
        result => result,
    }
}

fn start(site: &Site, options: Start, invited: &Arc<AtomicBool>) -> Result<i32, Failure> {
    let profile = options.profile.clone().unwrap_or_else(|| target::PLAIN.into());
    if !target::profile_names().contains(&profile) {
        return Err(Failure::new("INVALID_ARGS", format!("沒有 profile {profile}；可用：{}", target::profile_names().join("、"))));
    }
    if let LogChoice::Keep(path) = &options.log {
        if path.exists() || !path.parent().is_some_and(Path::is_dir) {
            return Err(Failure::new("INVALID_ARGS", "--keep-log 的目的檔不可已存在，而且所在目錄必須存在"));
        }
    }
    let home = Home::open(&site.base)?;
    let homes = site.homes()?;
    if let LogChoice::Keep(path) = &options.log {
        if let Some(inside) = homes.iter().find(|home| home.holds(path).unwrap_or(true)) {
            return Err(Failure::new("INVALID_ARGS", format!("--keep-log 的目的檔必須在分享的工作目錄 {} 之外", inside.path().display())));
        }
    }
    let Some(_lock) = lock(&home, Duration::from_secs(2))? else {
        return Err(Failure::new(CLEANUP_PENDING, "已有一場分享正在執行，未開啟任何 COM；請先執行 serialwrap share stop"));
    };
    for old in homes.iter().filter(|other| other.path() != home.path()) {
        if target(old).map_err(|f| Failure::new(f.code, format!("未開啟任何 COM。{}", f.message)))?.is_some() {
            return Err(Failure::new(CLEANUP_PENDING, format!("{} 還有舊版留下的分享，未開啟任何 COM；請先執行 serialwrap share stop", old.path().display())));
        }
    }
    // 前一場沒有留下 RX 時直接清掉；有內容就必須先由使用者決定。
    home.finish(&LogChoice::Ask).map_err(|f| Failure::new(f.code, format!("前一場分享尚未處置，未開啟任何 COM。{}", f.message)))?;
    share_host::bind_lifetime().map_err(|_| Failure::new(DAEMON_DOWN, "無法綁定子程序壽命，未開啟任何 COM"))?;
    let rules = site.exclusions()?;
    // 選定的裝置就是列出或核對這個 COM 時看到的那一塊；之後的每一步都以它為準，考慮期間換板會被發現。
    let (mut port, ports) = match &options.com {
        Some(com) => (Some(target::check(com, &site.registry, &rules)?), Vec::new()),
        None => (None, listed(site, &rules)?),
    };
    let stop = Stop::default();
    let signalled = stop.clone();
    share_host::on_stop_signal(move || signalled.request()).map_err(|_| Failure::new(DAEMON_DOWN, "無法接管 Ctrl+C，未開啟任何 COM"))?;

    let com = port.as_ref().map_or(String::new(), |port| port.com.clone());
    let mut journal = Journal { generation: generation()?, com, ..Journal::default() };
    home.save(&journal)?;
    let stuck = Stuck::default();
    let asked = Arc::new(Asked::default());
    let mut share = || -> Result<End, Failure> {
        let root = home.create(&journal)?;
        let work = home.work(&journal);
        let status = Status::default();
        status.update(|s| {
            s.phase = if port.is_some() { "starting" } else { "choosing" };
            s.com = port.as_ref().map(|port| port.com.clone());
        });
        // 等待選擇之前就要能停止：使用者可能一直不回答，另一個視窗不該空等。
        let listener = ControlListener::bind(&work, &journal.generation)
            .map_err(|_| Failure::new(CLEANUP_PENDING, "無法建立停止通道，未開啟任何 COM"))?;
        serve_control(listener, status.clone(), stop.clone(), asked.clone());
        if port.is_none() {
            port = choose(&ports, &stop);
            let Some(port) = &port else { return Ok(End::Cancelled) };
            journal.com = port.com.clone();
            home.save(&journal)?;
            status.update(|s| s.com = Some(port.com.clone()));
        }
        let Some(Port { com, board: approved }) = port.take() else { return Ok(End::Cancelled) };
        target::write_root(&root, &com, Some(&profile), options.baud, &rules, &|name| std::env::var(name).is_ok_and(|v| !v.is_empty()))?;
        let dir = work.join("provider");
        share_host::owner_dir(&dir).map_err(|_| Failure::new(CLEANUP_PENDING, "無法建立本次分享的私有目錄"))?;
        let stop_command = format!("& '{}' share stop", site.program("serialwrap").display().to_string().replace('\'', "''"));
        let parts = Parts {
            daemons: Box::new(NativeDaemons { program: site.program("serialwrapd"), root, com: com.clone(), registry: site.registry.clone(), approved, children: home.children(&journal), stuck: stuck.clone() }),
            holders: Box::new(NativeHolders { program: site.program("serialwrap-share"), com: com.clone(), children: home.children(&journal), running: None, lost: false }),
            providers: Box::new(NativeProviders { places: site.provider().into(), dir, digest: site.digest.clone(), pinned: None, children: home.children(&journal), stuck: stuck.clone() }),
            public: Box::new(Dial { fake: site.fake.clone(), reply: None }),
            timer: Arc::new(WallTimer {
                begun: Instant::now(), stop: stop.clone(),
                #[cfg(feature = "test-fakes")]
                ahead: site.fake.as_ref().map(|public| public.with_file_name("clock")),
            }),
            screen: Box::new(Terminal { json: options.json, stop_command, invited: invited.clone(), stop: stop.clone() }),
            stop: stop.clone(), status,
        };
        // 使用者明確給了 profile 才開放遠端命令；預設 profile 只觀看。
        run(&Plan { com: com.clone(), commands: options.profile.is_some(), profile: profile.clone() }, parts)
    };
    let result = share();
    let com = journal.com.clone();
    if com.is_empty() {
        // 還沒選定就結束：沒有啟動過子程序，也沒有 RX 要處置。
        let cleaned = home.finish(&LogChoice::Ask);
        result?;
        cleaned?;
        say("已取消，未開啟任何 COM。");
        return Ok(130);
    }
    if matches!(result, Ok(End::Expired)) {
        say("已達單次分享的八小時上限。");
    }
    // 走到這裡時已撤權，子程序也都結束；接下來只剩本機檔案。
    let stuck = stuck.load(Ordering::SeqCst);
    let released = if stuck { format!("已撤銷授權，但無法確認 {com} 已釋放") } else { format!("已撤銷授權並釋放 {com}") };
    let settles = asked.settles.load(Ordering::SeqCst);
    let choice = if settles { &LogChoice::Ask } else { &options.log };
    let log = if stuck {
        Err(Failure::new(CLEANUP_PENDING, "RX 紀錄先保留，請稍後再執行 serialwrap share stop"))
    } else if asked.stop.load(Ordering::SeqCst) && *choice == LogChoice::Ask {
        // 由另一個終端的 share stop 接手選擇，這裡不重複詢問；它需要先拿到鎖。
        home.finish(choice)
    } else {
        dispose(&home, choice, &stop)
    };
    match &log {
        Ok(done) => match done["log"].as_str() {
            Some(path) => say(&format!("{released}；RX 紀錄存放於 {path}")),
            None => say(&format!("{released}，沒有保留 RX 紀錄。")),
        },
        Err(_) if settles && !stuck => say(&format!("{released}；RX 紀錄由 share stop 依指定的選項處置。")),
        Err(failure) => say(&format!("{released}。{}", failure.message)),
    }
    match (result?, log) {
        (End::Cancelled, _) => Ok(130),
        // 使用者要求的處置沒有完成才算失敗；沒有選擇時保留待選是正常結果。
        (_, Err(failure)) if *choice != LogChoice::Ask || stuck => Err(failure),
        _ => Ok(0),
    }
}

/// 停止命令開始時看到的分享，之後只處置這一場。`None` 表示確定沒有分享，也沒有待處置的記錄。
/// 只有第一次就讀到的記錄算數：之後才出現的可能是同一場稍後寫下的，也可能已經換了一場，無從證明就不停止也不處置。
fn target(home: &Home) -> Result<Option<String>, Failure> {
    if let Ok(Some(journal)) = home.journal() {
        return Ok(Some(journal.generation));
    }
    // 查看狀態、另一個停止命令與正在結束的行程只會短暫持有鎖；放開後仍沒有記錄才是沒有分享。
    let free = lock(home, Duration::from_secs(2))?;
    if home.journal()?.is_none() && free.is_some() {
        // 可能有寫到一半的草稿，順便清掉。
        return home.finish(&LogChoice::Ask).map(|_| None);
    }
    Err(Failure::new(CLEANUP_PENDING, format!(
        "{} 有一場分享正在啟動，或剛剛換了一場，無法確認是不是要停止的那一場；沒有停止它，也沒有處置 RX 紀錄。請再執行一次 serialwrap share stop", home.path().display())))
}
/// 一個命令只處置一場分享；另一個位置還有時回錯誤，不說全部停止。
fn stop(site: &Site, choice: &LogChoice) -> Result<Value, Failure> {
    let mut homes = site.homes()?;
    // 有人持有鎖的先處理：使用者要停的是仍在線的那一場，`choice` 也是給它的，不能先拿去處置另一處留下的紀錄。
    homes.sort_by_cached_key(|home| !matches!(lock(home, Duration::ZERO), Ok(None)));
    let mut done: Option<Value> = None;
    for home in &homes {
        let found = target(home);
        if let Some(done) = &done {
            let rest = match found {
                Ok(None) => continue,
                Ok(Some(_)) => format!("{} 還有另一場，請再執行一次 serialwrap share stop", home.path().display()),
                Err(failure) => failure.message,
            };
            let kept = done["log"].as_str().map_or(String::new(), |path| format!("，RX 紀錄存放於 {path}"));
            return Err(Failure::new(CLEANUP_PENDING, format!("已停止一場分享{kept}；{rest}")));
        }
        let Some(target) = found? else { continue };
        if let LogChoice::Keep(path) = choice {
            // 匯出時會核對它自己的工作目錄；這裡補上另一個，那裡的內容之後也會被清理。
            if let Some(other) = homes.iter().find(|other| other.path() != home.path() && other.holds(path).is_ok_and(|inside| inside)) {
                return Err(Failure::new(CLEANUP_PENDING, format!("RX 紀錄不能放在分享的工作目錄 {} 內；沒有停止或刪除任何東西，請換一個位置再執行一次", other.path().display())));
            }
        }
        done = Some(settle(home, target, choice)?);
    }
    Ok(done.unwrap_or_else(|| json!({"ok":true})))
}
/// 停止並處置 `target` 那一場；之後才開始的分享不動。成功返回時持有過鎖，所以這個位置當下沒有分享在執行。
fn settle(home: &Home, target: String, choice: &LogChoice) -> Result<Value, Failure> {
    let end = Instant::now() + Duration::from_secs(60);
    let mut asked = false;
    let _lock = loop {
        if let Some(lock) = lock(home, Duration::from_millis(300))? {
            break lock;
        }
        if let Ok(Some(journal)) = home.journal() {
            if journal.generation != target {
                return Err(Failure::new(CLEANUP_PENDING, "要停止的那一場分享已經結束，但現在有另一場正在執行；沒有停止它，也沒有處置它的 RX 紀錄。要停止它請再執行一次 serialwrap share stop"));
            }
            if !asked {
                if let Some(answer) = ask_running(home, &journal, json!({"op":"stop","log":*choice != LogChoice::Ask})) {
                    // 舊版的回覆沒有 `com`；只有明確說還沒選定才算。
                    let choosing = answer.get("com").is_some_and(Value::is_null);
                    say(if choosing { "已要求停止；那個視窗還在等候選擇 COM，沒有開啟任何 COM。" } else { "已要求停止，正在撤銷授權並釋放 COM……" });
                    asked = true;
                }
            }
        }
        if Instant::now() >= end {
            return Err(Failure::new(CLEANUP_PENDING, "分享尚未在期限內停止；請回到分享的視窗按 Ctrl+C，或關閉該視窗後再執行一次 share stop"));
        }
    };
    // 等鎖的時候可能已經換了一場。從這裡到處置完成都持有鎖，記錄不會再換。
    if home.journal()?.is_some_and(|now| now.generation != target) {
        say("要停止的那一場分享已經結束；之後的另一場沒有停止，它的 RX 紀錄也沒有處置。需要時請再執行一次 share stop。");
        return Ok(json!({"ok":true}));
    }
    let done = dispose(home, choice, &Stop::default());
    if let (LogChoice::Keep(wanted), Ok(done)) = (choice, &done) {
        // 之前已匯出並確認過的那一份仍在時，不會再依這次的位置另存。
        let same = |kept: &str| matches!((share_host::identity(Path::new(kept)), share_host::identity(wanted)), (Ok(a), Ok(b)) if a == b);
        match done["log"].as_str() {
            None => say("沒有可匯出的 RX 紀錄。"),
            Some(kept) if !same(kept) => say(&format!("RX 紀錄先前已保留在 {kept}，沒有另存到 {}。", wanted.display())),
            Some(_) => {}
        }
    }
    done.map_err(|f| if f.message.contains(HOW) { Failure::new(f.code, format!("分享已停止，但{}", f.message)) } else { f })
}
/// 一個位置現在的狀態；`None` 表示沒有分享，也沒有待處置的紀錄。
fn look(home: &Home) -> Result<Option<Value>, Failure> {
    let journal = home.journal()?;
    if lock(home, Duration::ZERO)?.is_some() {
        // 沒選定 COM 就中斷的那一場沒有紀錄要處置，下一次分享或停止時會自動清掉。
        return Ok(journal.filter(|j| !j.com.is_empty()).map(|j| json!({"ok":true,"active":false,"log_pending":true,"com":j.com})));
    }
    let answer = journal.as_ref().and_then(|j| ask_running(home, j, json!({"op":"status"})));
    Ok(Some(answer.unwrap_or_else(|| json!({"ok":true,"active":true,"phase":"starting","com":journal.map(|j| j.com).filter(|com| !com.is_empty())}))))
}
/// 看完每一處才回答：仍在執行的優先回報，另一處的情況另外說明；兩處都確定沒有在執行，才說沒有。
fn status(site: &Site) -> Result<Value, Failure> {
    let (mut found, mut unsure) = (Vec::new(), None);
    for home in site.homes()? {
        match look(&home) {
            Ok(Some(state)) => found.push((home, state)),
            Ok(None) => {}
            Err(failure) => unsure = Some(failure),
        }
    }
    found.sort_by_key(|(_, state)| state["active"] != true);
    let mut found = found.into_iter();
    let first = found.next().map(|(_, state)| state);
    if let Some(failure) = unsure {
        if first.as_ref().is_none_or(|state| state["active"] != true) {
            return Err(failure);
        }
        say(&failure.message);
    }
    let mut answer = first.unwrap_or_else(|| json!({"ok":true,"active":false,"log_pending":false}));
    for (home, other) in found {
        let com = other["com"].as_str().unwrap_or("尚未選定的 COM");
        if other["active"] == true {
            say(&format!("{} 另有一場分享（{com}）正在執行。", home.path().display()));
        } else {
            answer["log_pending"] = json!(true);
            say(&format!("{} 另有 {com} 的 RX 紀錄待處置。", home.path().display()));
        }
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sw_pal::device_source::windows_usb::read_usb_identities;
    /// COM5 上的 FTDI 轉接器：（序號、PnP 節點）。同一塊板重新列舉後節點可能不同，序號不變。
    struct Ftdi(Mutex<(&'static str, &'static str)>);
    impl RegistryView for Ftdi {
        fn enum_values(&self, _: &str) -> sw_pal::PalResult<Vec<(String, String)>> {
            Ok(vec![(r"\Device\VCP0".into(), "COM5".into())])
        }
        fn enum_subkeys(&self, key: &str) -> sw_pal::PalResult<Vec<String>> {
            let (serial, node) = *held(&self.0);
            Ok(match key.rsplit('\\').next().unwrap() {
                "USB" => vec!["VID_0403&PID_6001".into()],
                "VID_0403&PID_6001" => vec![serial.into()],
                "FTDIBUS" => vec![format!("VID_0403+PID_6001+{serial}A")],
                _ => vec![node.into()],
            })
        }
        fn query_string(&self, key: &str, name: &str) -> sw_pal::PalResult<Option<String>> {
            Ok((key.contains("FTDIBUS") && name == "PortName").then(|| "COM5".into()))
        }
        fn present_instances(&self) -> sw_pal::PalResult<Vec<String>> {
            let (serial, node) = *held(&self.0);
            Ok(vec![format!(r"USB\VID_0403&PID_6001\{serial}"), format!(r"FTDIBUS\VID_0403+PID_6001+{serial}A\{node}")])
        }
    }
    /// 隔離 daemon 只能開啟 supervisor 剛核准的那一塊；記不下來就不啟動。
    #[test]
    fn the_daemon_is_told_exactly_which_board_was_approved() {
        let temp = tempfile::tempdir().unwrap();
        let home = Home::open(&temp.path().join("work")).unwrap();
        let journal = Journal { generation: "a".repeat(32), com: "COM5".into(), ..Journal::default() };
        let root = home.create(&journal).unwrap();
        let board = Arc::new(Ftdi(Mutex::new(("A17X4K2P", "0000"))));
        let mut daemons = NativeDaemons {
            program: temp.path().join("missing"), root: root.clone(), com: "COM5".into(), registry: board.clone(),
            approved: read_usb_identities(&*board).remove("COM5"), children: home.children(&journal), stuck: Stuck::default(),
        };
        let told = |daemons: &mut NativeDaemons| {
            assert!(daemons.start().is_err(), "對照：沒有這個程式");
            fs::read_to_string(root.join(CHOSEN_FILE)).unwrap_or_else(|e| e.to_string())
        };
        let node = |serial: &str, node: &str| format!(r"FTDIBUS\VID_0403+PID_6001+{serial}A\{node}");
        assert_eq!(daemons.chosen(), Device::Same);
        assert_eq!(told(&mut daemons), node("A17X4K2P", "0000"));
        // 核對之後才換板：告訴 daemon 的仍是核准的那一塊，由 daemon 拒絕。
        *held(&board.0) = ("B22Q9M3R", "0000");
        assert_eq!(told(&mut daemons), node("A17X4K2P", "0000"));
        assert_eq!(daemons.device(), Device::Unproven);
        assert_eq!(daemons.chosen(), Device::Unproven);
        // 同一塊板以新節點回來：重新核准後要告訴 daemon 新的節點，重建才不會被誤擋。
        *held(&board.0) = ("A17X4K2P", "0001");
        assert_eq!(daemons.device(), Device::Same);
        assert_eq!(told(&mut daemons), node("A17X4K2P", "0001"));
        *held(&board.0) = ("A17X4K2P", "0002");
        assert_eq!(daemons.chosen(), Device::Same);
        assert_eq!(told(&mut daemons), node("A17X4K2P", "0002"));
        // 認不出身分的埠也要明確告知，不能與「沒有限制」混在一起。
        daemons.approved = None;
        assert_eq!(told(&mut daemons), "");

        fs::remove_file(root.join(CHOSEN_FILE)).unwrap();
        fs::create_dir(root.join(CHOSEN_FILE)).unwrap();
        daemons.program = std::env::current_exe().unwrap();
        assert!(daemons.start().is_err());
        assert!(!home.work(&journal).join("processes.ndjson").exists(), "記不下核准的裝置時不得啟動 daemon");
    }
    /// 序號要由 USB 父節點核對；父節點列不出來時沒有序號，但裝置節點仍看得到。
    struct ParentUnreadable(Ftdi);
    impl RegistryView for ParentUnreadable {
        fn enum_values(&self, key: &str) -> sw_pal::PalResult<Vec<(String, String)>> {
            self.0.enum_values(key)
        }
        fn enum_subkeys(&self, key: &str) -> sw_pal::PalResult<Vec<String>> {
            if key.ends_with("VID_0403&PID_6001") {
                return Err(sw_pal::PalError::plain(PalErrorKind::PermissionDenied, "x"));
            }
            self.0.enum_subkeys(key)
        }
        fn query_string(&self, key: &str, name: &str) -> sw_pal::PalResult<Option<String>> {
            self.0.query_string(key, name)
        }
        fn present_instances(&self) -> sw_pal::PalResult<Vec<String>> {
            self.0.present_instances()
        }
    }
    /// 沒有規則需要序號時，序號讀不到不妨礙第一次分享；重建則一定要有序號才能證明是同一塊。
    #[test]
    fn an_unreadable_serial_blocks_only_the_rebuild() {
        let temp = tempfile::tempdir().unwrap();
        let home = Home::open(&temp.path().join("work")).unwrap();
        let journal = Journal { generation: "a".repeat(32), com: "COM5".into(), ..Journal::default() };
        let adapter = Arc::new(ParentUnreadable(Ftdi(Mutex::new(("A17X4K2P", "0000")))));
        let approved = read_usb_identities(&*adapter).remove("COM5");
        assert!(approved.as_ref().is_some_and(|id| id.serial.is_none()), "{approved:?}");
        let mut daemons = NativeDaemons {
            program: temp.path().join("missing"), root: home.create(&journal).unwrap(), com: "COM5".into(), registry: adapter.clone(),
            approved, children: home.children(&journal), stuck: Stuck::default(),
        };
        assert_eq!(daemons.chosen(), Device::Same);
        assert_eq!(daemons.device(), Device::Unreadable);
        *held(&adapter.0 .0) = ("B22Q9M3R", "0000");
        assert_eq!(daemons.chosen(), Device::Unreadable, "換了節點而讀不到序號，無從判斷");
    }
    /// 雙通道 FTDI：A 通道原本是 COM5，重新列舉後 COM5 變成 B 通道，另一塊板接在那裡。
    struct TwoChannels(Mutex<[(&'static str, &'static str); 2]>);
    impl RegistryView for TwoChannels {
        fn enum_values(&self, _: &str) -> sw_pal::PalResult<Vec<(String, String)>> {
            Ok(held(&self.0).iter().map(|(channel, com)| (format!(r"\Device\VCP{channel}"), com.to_string())).collect())
        }
        fn enum_subkeys(&self, key: &str) -> sw_pal::PalResult<Vec<String>> {
            Ok(match key.rsplit('\\').next().unwrap() {
                "USB" => vec!["VID_0403&PID_6010".into()],
                "VID_0403&PID_6010" => vec!["FT9XYZ".into()],
                "FTDIBUS" => ["A", "B"].map(|c| format!("VID_0403+PID_6010+FT9XYZ{c}")).to_vec(),
                _ => vec!["0000".into()],
            })
        }
        fn query_string(&self, key: &str, name: &str) -> sw_pal::PalResult<Option<String>> {
            Ok(held(&self.0).iter().find(|(c, _)| name == "PortName" && key.contains(&format!("FT9XYZ{c}\\"))).map(|(_, com)| com.to_string()))
        }
        fn present_instances(&self) -> sw_pal::PalResult<Vec<String>> {
            let channels = ["A", "B"].map(|c| format!(r"FTDIBUS\VID_0403+PID_6010+FT9XYZ{c}\0000"));
            Ok([vec![r"USB\VID_0403&PID_6010\FT9XYZ".to_string()], channels.to_vec()].concat())
        }
    }
    /// 同一個 COM 名稱換到另一個通道，就是另一條 UART：啟動前與重建時都不得沿用授權。
    #[test]
    fn the_same_com_on_another_ftdi_channel_is_not_the_approved_board() {
        let temp = tempfile::tempdir().unwrap();
        let home = Home::open(&temp.path().join("work")).unwrap();
        let journal = Journal { generation: "a".repeat(32), com: "COM5".into(), ..Journal::default() };
        let adapter = Arc::new(TwoChannels(Mutex::new([("A", "COM5"), ("B", "COM6")])));
        let mut daemons = NativeDaemons {
            program: temp.path().join("missing"), root: home.create(&journal).unwrap(), com: "COM5".into(), registry: adapter.clone(),
            approved: read_usb_identities(&*adapter).remove("COM5"), children: home.children(&journal), stuck: Stuck::default(),
        };
        assert_eq!(daemons.chosen(), Device::Same);
        assert_eq!(daemons.device(), Device::Same, "對照：仍是原本的通道");
        *held(&adapter.0) = [("A", "COM6"), ("B", "COM5")];
        assert_eq!(daemons.device(), Device::Unproven);
        assert_eq!(daemons.chosen(), Device::Unproven);
        *held(&adapter.0) = [("A", "COM5"), ("B", "COM6")];
        assert_eq!(daemons.device(), Device::Same, "拒絕之後，核准的仍是原本那一條");
    }
    /// 停止命令只認它一開始看到的那一場；確定沒有分享時不等待，也清掉只寫了草稿的殘留。
    #[test]
    fn a_stop_settles_only_the_share_it_first_saw() {
        let temp = tempfile::tempdir().unwrap();
        let home = Home::open(&temp.path().join("work")).unwrap();
        let journal = |digit: &str| Journal { generation: digit.repeat(32), com: "COM5".into(), ..Journal::default() };
        fs::write(home.path().join("journal.new"), "{").unwrap();
        assert_eq!(target(&home).unwrap(), None);
        assert!(!home.path().join("journal.new").exists());
        let running = lock(&home, Duration::ZERO).unwrap().unwrap();
        assert_eq!(target(&home).unwrap_err().code, CLEANUP_PENDING, "正在啟動，記錄還沒寫好：無法證明是哪一場");
        home.save(&journal("a")).unwrap();
        assert_eq!(target(&home).unwrap(), Some("a".repeat(32)));
        drop(running);
        assert_eq!(target(&home).unwrap(), Some("a".repeat(32)), "上一場異常結束，等待處置");
        fs::write(home.path().join("journal.json"), "{").unwrap();
        assert_eq!(target(&home).unwrap_err().code, CLEANUP_PENDING, "讀不懂的記錄不能當成沒有分享");
    }
    /// 只有工作目錄是真的；停止與查詢都不用其他元件。
    fn site(home: &Home) -> Site {
        let ports = Arc::new(Ftdi(Mutex::new(("A17X4K2P", "0000"))));
        Site { base: home.path().into(), old: None, bin: home.path().into(), config: None, registry: ports, digest: String::new(), fake: None }
    }
    /// 停止命令第一次看時還讀不到持有者的記錄（`first` 是當時的內容），等鎖的期間記錄才出現。
    /// `changed`：中間換了持有者。`exits`：寫下記錄後就結束；否則持續執行，收到停止要求才結束。
    /// 後來出現的可能是同一場稍後寫下的，也可能是下一場。兩者分不出來，所以都不停止、不刪除也不匯出，並請使用者再執行一次。
    fn never_saw_which_share_it_was(first: Option<&str>, changed: bool, exits: bool, keep: bool) {
        let temp = tempfile::tempdir().unwrap();
        let home = Home::open(&temp.path().join("work")).unwrap();
        let mut running = lock(&home, Duration::ZERO).unwrap();
        if let Some(text) = first {
            fs::write(home.path().join("journal.json"), text).unwrap();
        }
        let journal = Journal { generation: "b".repeat(32), com: "COM8".into(), ..Journal::default() };
        let wal = home.work(&journal).join("daemon").join("wal");
        let heard = Arc::new(AtomicBool::new(false));
        let (later, written, source, asked) = (Home::open(home.path()).unwrap(), journal.clone(), wal.clone(), heard.clone());
        // 執行到這裡時，停止命令已經看過一次記錄，也確定有人持有鎖。
        CONTENDED.set(Some(Box::new(move || {
            if changed {
                drop(running.take());
                running = lock(&later, Duration::ZERO).unwrap();
            }
            later.create(&written).unwrap();
            fs::create_dir(&source).unwrap();
            fs::write(source.join("raw.wal.ndjson"), "{\"com\":\"COM8\",\"dir\":\"RX\",\"payload_b64\":\"TkVYVA==\"}\n").unwrap();
            let mut control = ControlListener::bind(&later.work(&written), &written.generation).unwrap();
            later.save(&written).unwrap();
            if !exits {
                thread::spawn(move || {
                    let mut stream = BufReader::new(control.accept().unwrap());
                    let _ = read_line(&mut stream, 256);
                    asked.store(true, Ordering::SeqCst);
                    let _ = writeln!(stream.get_mut(), "{}", json!({"ok":true,"com":"COM8"}));
                    drop(running);
                });
            }
        })));

        let out = temp.path().join("rx.log");
        let answer = stop(&site(&home), &if keep { LogChoice::Keep(out.clone()) } else { LogChoice::Discard });
        assert!(CONTENDED.take().is_none(), "停止命令沒有遇到有人持有鎖，這個案例什麼都沒測到");
        assert!(!heard.load(Ordering::SeqCst), "要求了不能證明的那一場停止：{answer:?}；匯出 {:?}；來源還在 {}",
            fs::read_to_string(&out).ok(), wal.join("raw.wal.ndjson").exists());
        assert!(wal.join("raw.wal.ndjson").exists() && !out.exists(), "{answer:?}");
        assert_eq!(home.journal().unwrap(), Some(journal));
        assert_eq!(answer.map_err(|f| f.code), Err(CLEANUP_PENDING));
    }
    #[test]
    fn a_stop_during_start_up_never_adopts_a_record_written_later() {
        never_saw_which_share_it_was(None, false, false, true);
    }
    #[test]
    fn a_stop_during_start_up_never_reports_success_when_the_same_share_writes_its_record_and_ends() {
        never_saw_which_share_it_was(None, false, true, true);
    }
    #[test]
    fn a_stop_during_start_up_never_exports_the_next_share() {
        never_saw_which_share_it_was(None, true, false, true);
    }
    #[test]
    fn a_stop_during_start_up_never_discards_the_next_share() {
        never_saw_which_share_it_was(None, true, false, false);
    }
    #[test]
    fn a_stop_that_first_read_a_broken_record_never_adopts_a_later_one() {
        never_saw_which_share_it_was(Some("{"), true, false, false);
    }
    /// 查看狀態或另一個停止命令只會短暫持有鎖；放開之後沒有記錄，就是確定沒有分享。
    #[test]
    fn a_stop_waits_out_a_brief_holder_before_deciding() {
        let temp = tempfile::tempdir().unwrap();
        let home = Home::open(&temp.path().join("work")).unwrap();
        let brief = lock(&home, Duration::ZERO).unwrap().unwrap();
        // 確實遇到有人持有鎖之後，持有者才放開。
        CONTENDED.set(Some(Box::new(move || drop(brief))));
        let answer = stop(&site(&home), &LogChoice::Ask);
        assert!(CONTENDED.take().is_none(), "停止命令沒有遇到有人持有鎖");
        assert_eq!(answer.map_err(|f| f.message), Ok(json!({"ok":true})));
    }
    #[test]
    fn public_host_accepts_only_this_quick_tunnel() {
        let banner = "2026-12-28T00:00:00Z INF |  https://calm-river-demo.trycloudflare.com                 |";
        assert_eq!(public_host(banner).as_deref(), Some("calm-river-demo.trycloudflare.com"));
        for other in [
            "Requesting new quick Tunnel on trycloudflare.com...", "POST https://api.trycloudflare.com/tunnel",
            "https://developers.cloudflare.com/x", "https://a.b.trycloudflare.com", "https://.trycloudflare.com",
            "https://evil.example/?u=x.trycloudflare.com", "http://plain.trycloudflare.com", "https://x.trycloudflare.com.evil.example",
        ] {
            assert_eq!(public_host(other), None, "{other}");
        }
        let mut tunnel = Tunnel::default();
        for line in ["https://first-one.trycloudflare.com", "https://second-one.trycloudflare.com"] {
            tunnel.read(line);
        }
        assert_eq!(tunnel.host.as_ref().unwrap().0, "first-one.trycloudflare.com", "同一場分享的 hostname 不變");
        assert!(!tunnel.registered);
        tunnel.read("INF Registered tunnel connection connIndex=0");
        assert!(tunnel.registered);
    }
    #[test]
    fn daemon_report_must_match_generation_and_loopback() {
        let g = "c".repeat(32);
        let line = |endpoint: &str, g: &str| json!({"endpoint":endpoint,"generation":g}).to_string();
        assert_eq!(reported(line("tcp://127.0.0.1:5000", &g).as_bytes(), &g), Some("127.0.0.1:5000".parse().unwrap()));
        for (endpoint, other) in [("tcp://127.0.0.1:5000", "d"), ("tcp://192.0.2.1:5000", &*g), ("tcp://127.0.0.1:0", &*g), ("/run/x.sock", &*g)] {
            assert_eq!(reported(line(endpoint, other).as_bytes(), &g), None, "{endpoint}");
        }
        assert_eq!(reported(b"{", &g), None);
    }
    #[test]
    fn invitation_formats_carry_every_operator_field_once() {
        let invitation = Invitation {
            com: "COM5".into(), state: "READY".into(), command: true, console_url: "telnet://127.0.0.1:47005".into(),
            code: "sw1:abc".into(), expires_at: 1_798_416_300,
        };
        let text = invitation_text(&invitation, "& 'C:\\x\\serialwrap.exe' share stop", false);
        for part in ["telnet://127.0.0.1:47005", "ttermpro.exe 127.0.0.1:47005 /nossh /T=1", "serialwrap connect 'sw1:abc'", "'C:\\x\\serialwrap.exe' share stop",
            "serialwrap connect --code-stdin", "sw1:"] {
            assert_eq!(text.matches(part).count(), 1, "{part}\n{}", *text);
        }
        let line = invitation_text(&invitation, "x", true);
        assert_eq!(line.lines().count(), 1);
        let value: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["capabilities"]["command"], true);
        assert_eq!(value["connect_command"], "serialwrap connect 'sw1:abc'");
        // 不含連線碼的指令與連線碼分開給，工具不必自己拆字串。
        assert_eq!((&value["connect_stdin_command"], &value["connection_code"]), (&json!("serialwrap connect --code-stdin"), &json!("sw1:abc")));
        assert_eq!(value["expires_at"], 1_798_416_300);
    }
}
