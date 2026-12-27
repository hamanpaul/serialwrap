//! issue 269：原生 Windows 測試的目錄、ACL、行程與 TCP 測試台；不列舉或開啟 COM。
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use sw_proto::pyjson::{self, PyValue};

pub const LIMIT: Duration = Duration::from_secs(60);
static SEQ: AtomicUsize = AtomicUsize::new(0);

pub fn wait(what: &str, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + LIMIT;
    while !ready() {
        assert!(Instant::now() < end, "等待逾時：{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 只有私有 host 的關窗 handler 能回此狀態；一般成功、panic、逾時皆不算關窗證據。
pub fn require_console_close_code(code: Option<i32>) -> Result<(), String> {
    if code == Some(sw_pal::test_support::CONSOLE_CLOSE_EXIT_CODE) { return Ok(()); }
    Err(format!("私有 console 未確認 CTRL_CLOSE_EVENT，host 退出碼 {code:?}"))
}

#[cfg(test)]
mod close_tests {
    #[test]
    fn only_confirmed_close_event_is_accepted() {
        use super::require_console_close_code;
        assert!(require_console_close_code(Some(sw_pal::test_support::CONSOLE_CLOSE_EXIT_CODE)).is_ok());
        for code in [None, Some(0), Some(1), Some(101), Some(124), Some(-1073741510)] {
            assert!(require_console_close_code(code).is_err(), "不可將 {code:?} 視為關窗成功");
        }
    }
}

/// 先關閉同目錄暫存檔，再以 rename 一次發布完整 PID。
pub fn publish_console_pid(root: &Path, pid: u32) {
    assert!(pid != 0, "console 子行程 PID 不可為零");
    let pending = root.join("console-child-pid.tmp");
    {
        let mut file = File::create(&pending).unwrap();
        writeln!(file, "{pid}").unwrap();
    }
    fs::rename(pending, root.join("console-child-pid")).unwrap();
}

fn read_console_pid_for(path: &Path, limit: Duration) -> std::io::Result<u32> {
    let end = Instant::now() + limit;
    loop {
        let last = fs::read_to_string(path);
        if let Ok(text) = &last {
            if let Some(line) = text.strip_suffix('\n') {
                if let Ok(pid) = line.parse::<u32>() {
                    if pid != 0 { return Ok(pid); }
                }
            }
        }
        if Instant::now() >= end {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut,
                format!("等待完整非零 PID {path:?} 逾時，最後 {last:?}")));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 正式入口與 fake 控制事件共用有界讀取；不存在、零值與部分內容皆不能當成成品。
pub fn read_console_pid(path: &Path) -> u32 {
    read_console_pid_for(path, LIMIT).expect("host 發布完整 PID")
}

#[cfg(test)]
mod pid_tests {
    use super::*;

    #[test]
    fn missing_partial_zero_and_malformed_pid_are_rejected() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("console-child-pid");
        assert!(read_console_pid_for(&path, Duration::ZERO).is_err());
        for text in ["", "123", "0\n", "oops\n", "12\n34\n", "4294967296\n"] {
            fs::write(&path, text).unwrap();
            assert!(read_console_pid_for(&path, Duration::ZERO).is_err(), "{text:?}");
        }
        publish_console_pid(root.path(), 123);
        assert_eq!(read_console_pid(&path), 123);
        assert!(!root.path().join("console-child-pid.tmp").exists());
    }

    #[test]
    fn reader_waits_for_atomic_publication() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("console-child-pid");
        let (tx, rx) = crossbeam_channel::bounded(1);
        let reader = std::thread::spawn(move || tx.send(read_console_pid(&path)).unwrap());
        // 未發布時讀取不能提早返回；短 timeout 只用於此負面斷言，完整等待仍為 LIMIT。
        assert!(matches!(rx.recv_timeout(Duration::from_millis(50)), Err(crossbeam_channel::RecvTimeoutError::Timeout)));
        publish_console_pid(root.path(), 456);
        assert_eq!(rx.recv_timeout(LIMIT).unwrap(), 456);
        reader.join().unwrap();
    }
}

/// 檔案建立不等於寫完；等待精確內容，保留最後讀值供忙碌 runner 診斷。
pub fn wait_text(path: &Path, expected: &str) {
    let end = Instant::now() + LIMIT;
    loop {
        let last = fs::read_to_string(path);
        if last.as_deref().ok() == Some(expected) { return; }
        assert!(Instant::now() < end, "等待完整標記 {path:?} 逾時；預期 {expected:?}，最後 {last:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub fn json(text: &str) -> String {
    pyjson::dumps(&PyValue::from(text), &pyjson::RPC_WIRE)
}

pub struct Sandbox {
    pub vars: BTreeMap<String, String>,
    pub endpoint: String,
    root: tempfile::TempDir,
}

impl Sandbox {
    pub fn new() -> Self {
        let root = tempfile::tempdir().expect("建立測試專用目錄");
        let mut vars = BTreeMap::new();
        for (key, dir) in [
            ("SERIALWRAP_STATE_DIR", "state"), ("SERIALWRAP_RUN_DIR", "run"),
            ("SERIALWRAP_WAL_DIR", "wal"), ("SERIALWRAP_CONFIG_DIR", "config"),
            ("SERIALWRAP_LOG_DIR", "log"), ("SERIALWRAP_EVENTS_DIR", "events"),
            ("SERIALWRAP_EVENTS_RUNTIME_DIR", "events-rt"),
            ("SERIALWRAP_BY_ID_DIR", "by-id"), ("SERIALWRAP_BY_PATH_DIR", "by-path"),
            ("HOME", "home"), ("USERPROFILE", "home"), ("APPDATA", "appdata"),
            ("LOCALAPPDATA", "localappdata"), ("XDG_CONFIG_HOME", "xdg-config"),
            ("XDG_STATE_HOME", "xdg-state"), ("XDG_DATA_HOME", "xdg-data"),
        ] {
            let path = root.path().join(dir);
            fs::create_dir_all(&path).unwrap();
            vars.insert(key.into(), path.to_string_lossy().into_owned());
        }
        fs::create_dir_all(root.path().join("config/profiles")).unwrap();
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let endpoint = format!("tcp://127.0.0.1:{port}");
        vars.insert("SERIALWRAP_ENDPOINT".into(), endpoint.clone());
        vars.insert("SERIALWRAP_TEST_SYSTEM_CONFIG_PATH".into(), root.path().join("absent-system.yaml").to_string_lossy().into_owned());
        // 無裝置測試絕不呼叫原生裝置來源；fixture 以 FakeDeviceSource 取代，COM250 只是記憶體識別碼。
        vars.insert("SERIALWRAP_TEST_DEVICE_ALLOWLIST".into(), "COM250".into());
        Self { vars, endpoint, root }
    }

    pub fn path(&self, relative: &str) -> PathBuf { self.root.path().join(relative) }

    pub fn command(&self, exe: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(exe);
        // 清掉繼承的高優先設定、故障注入與測試 hook，避免碰到使用者的實例。
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("SERIALWRAP_") || key.to_string_lossy().starts_with("SW_269_") {
                command.env_remove(key);
            }
        }
        command.envs(&self.vars).current_dir(self.root.path()).stdin(Stdio::null()).stdout(Stdio::null());
        command
    }

    pub fn daemon(&self) -> Process {
        let binary = std::env::var_os("SW_TEST_SERIALWRAPD")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_serialwrapd").into());
        Process::spawn(self, self.command(binary), false)
    }

    pub fn fixture(&self, node: &str, mode: &str, private_console: bool) -> Process {
        let mut cmd = self.command(std::env::current_exe().unwrap());
        cmd.args(["--exact", node, "--include-ignored", "--nocapture", "--test-threads=1"])
            .env("SW_269_MODE", if private_console { "console-host" } else { mode })
            .env("SW_269_CHILD_MODE", mode).env("SW_269_NODE", node).env("SW_269_ROOT", self.root.path());
        Process::spawn(self, cmd, private_console)
    }

    pub fn call(&self, method: &str, params: &str) -> PyValue { call(&self.endpoint, method, params) }
    pub fn wait_call(&self, what: &str, method: &str, params: &str, test: impl Fn(&PyValue) -> bool) {
        let end = Instant::now() + LIMIT;
        loop {
            let value = self.call(method, params);
            if test(&value) { return; }
            assert!(Instant::now() < end, "等待逾時：{what}；最後回覆 {value:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    pub fn ready(&self) {
        self.wait_call("COM0 READY", "session.get_state", r#"{"selector":"COM0"}"#, |v| v["session"]["state"] == "READY");
    }
}

pub fn stream(endpoint: &str) -> std::io::Result<TcpStream> {
    let addr = endpoint.strip_prefix("tcp://").expect("僅允許 TCP loopback");
    assert!(addr.starts_with("127.0.0.1:"));
    let s = TcpStream::connect_timeout(&addr.parse().unwrap(), Duration::from_secs(30))?;
    s.set_read_timeout(Some(Duration::from_secs(30)))?;
    s.set_write_timeout(Some(Duration::from_secs(30)))?;
    Ok(s)
}

pub fn call(endpoint: &str, method: &str, params: &str) -> PyValue {
    let Ok(mut s) = stream(endpoint) else { return PyValue::Null; };
    let request = format!("{{\"id\":1,\"method\":{},\"params\":{params}}}\n", json(method));
    if s.write_all(request.as_bytes()).is_err() { return PyValue::Null; }
    let mut bytes = Vec::new();
    let mut byte = [0];
    while let Ok(1) = s.read(&mut byte) {
        if byte[0] == b'\n' { break; }
        bytes.push(byte[0]);
    }
    pyjson::loads(&String::from_utf8_lossy(&bytes)).unwrap_or(PyValue::Null)
}

pub struct Process { pub child: Child, stderr: PathBuf, console_stop: Option<PathBuf> }

/// console host 持有的 daemon；host 的任何 panic 路徑也必須 kill＋wait。
pub struct ChildGuard(pub Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) { let _ = self.0.kill(); }
        let _ = self.0.wait();
    }
}
impl Process {
    pub fn spawn(env: &Sandbox, mut command: Command, private_console: bool) -> Self {
        let stderr = env.path(&format!("child-{}.stderr", SEQ.fetch_add(1, Ordering::Relaxed)));
        command.stderr(Stdio::from(File::create(&stderr).unwrap()));
        let child = if private_console {
            sw_pal::test_support::spawn_private_console(command).expect("建立測試專用 console")
        } else { command.spawn().expect("啟動測試子行程") };
        Self { child, stderr, console_stop: private_console.then(|| env.path("host-stop")) }
    }
    pub fn stderr(&self) -> String { fs::read_to_string(&self.stderr).unwrap_or_default() }
    pub fn exited(&mut self) -> ExitStatus {
        let mut status = None;
        wait("測試子行程退出", || { status = self.child.try_wait().unwrap(); status.is_some() });
        status.unwrap()
    }
    pub fn kill(&mut self) { self.child.kill().unwrap(); self.child.wait().unwrap(); }
}
impl Drop for Process {
    fn drop(&mut self) {
        if std::thread::panicking() { eprintln!("測試子行程 stderr：{}", self.stderr()); }
        if let Some(stop) = &self.console_stop {
            let _ = fs::write(stop, b"");
            let end = Instant::now() + LIMIT;
            while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if matches!(self.child.try_wait(), Ok(None)) { let _ = self.child.kill(); }
        let _ = self.child.wait();
    }
}

/// 只修改新建的測試目錄。備份整份 DACL；正常結束與 panic 都先還原再清理。
pub struct DenyWrite { path: PathBuf, backup: PathBuf, restored: bool }
fn acl_command(command: &mut Command) -> std::io::Result<ExitStatus> {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = ChildGuard(command.spawn()?);
    let end = Instant::now() + LIMIT;
    loop {
        if let Some(status) = child.0.try_wait()? { return Ok(status); }
        if Instant::now() >= end {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "ACL 工具退出逾時"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
impl DenyWrite {
    pub fn new(path: &Path) -> Self {
        let backup = path.parent().unwrap().join(format!("acl-{}.txt", SEQ.fetch_add(1, Ordering::Relaxed)));
        let status = acl_command(Command::new("icacls.exe").current_dir(path.parent().unwrap())
            .arg(path.file_name().unwrap()).arg("/save").arg(&backup).arg("/q")).expect("備份 ACL 工具完成");
        assert!(status.success(), "備份測試目錄 ACL 失敗：{status:?}");
        // 備份成功後才啟用 guard；之後任何失敗皆可還原已知的 ACL。
        let mut guard = Self { path: path.into(), backup, restored: false };
        let status = acl_command(Command::new("icacls.exe").arg(path).args(["/deny", "*S-1-1-0:(WD,AD,DC)", "/q"]))
            .expect("設定 ACL 工具完成");
        if !status.success() { guard.restore(); panic!("設定測試 ACL 失敗：{status:?}"); }
        let probe = path.join("acl-denied-probe");
        let err = fs::write(&probe, "拒絕寫入").expect_err("ACL 必須實際拒絕寫入（含管理員）");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        guard
    }
    pub fn restore(&mut self) {
        self.try_restore().expect("還原測試目錄 ACL");
        fs::write(self.path.join("acl-restored-probe"), "已還原").expect("還原後可建立檔案");
        fs::remove_file(self.path.join("acl-restored-probe")).unwrap();
    }
    fn try_restore(&mut self) -> std::io::Result<()> {
        if self.restored { return Ok(()); }
        let status = acl_command(Command::new("icacls.exe").arg(self.path.parent().unwrap())
            .arg("/restore").arg(&self.backup).arg("/q"))?;
        if !status.success() {
            return Err(std::io::Error::other(format!("還原測試目錄 ACL 失敗：{status:?}")));
        }
        self.restored = true;
        Ok(())
    }
}
impl Drop for DenyWrite {
    fn drop(&mut self) {
        // 正常路徑須明確 restore；unwind 路徑記錄錯誤，絕不二次 panic。
        let result = self.try_restore();
        if let Err(error) = &result { eprintln!("ACL 清理失敗：{error}"); }
        if !std::thread::panicking() { result.expect("還原測試目錄 ACL"); }
    }
}

/// 正式 update 啟動的繼任者；只認領本測試安裝目錄的 serialwrapd.exe。
pub struct InstalledSuccessor {
    endpoint: String,
    expected_image: PathBuf,
    process: Option<sw_pal::test_support::InstalledTestProcess>,
}
impl InstalledSuccessor {
    pub fn new(endpoint: String, install: &Path) -> Self {
        Self { endpoint, expected_image: install.join("bin").join("serialwrapd.exe"), process: None }
    }
    pub fn acquire(&mut self, pid: u32) {
        self.process = Some(sw_pal::test_support::InstalledTestProcess::open(pid, &self.expected_image)
            .expect("繼任者映像必須位於本測試安裝目錄"));
    }
    pub fn stop(&self) {
        assert_eq!(call(&self.endpoint, "daemon.stop", "{}")["ok"], true);
        wait("產品繼任者退出並釋放 handle", || self.process.as_ref().unwrap().exited());
    }
}
impl Drop for InstalledSuccessor {
    fn drop(&mut self) {
        if self.process.is_none() {
            // setup 中途失敗也要回收已啟動但還沒 READY 的繼任者。OpenProcess 再核對映像路徑，
            // 絕不對掃描到的其他實例送控制事件或終止要求。
            if let Ok(instances) = sw_pal::native().procs.serialwrapd_instances() {
                for instance in instances {
                    if instance.socket.as_deref() == Some(&self.endpoint) {
                        if let Ok(process) = sw_pal::test_support::InstalledTestProcess::open(instance.pid, &self.expected_image) {
                            self.process = Some(process);
                            break;
                        }
                    }
                }
            }
        }
        // 原生 handle 的 Drop 是 kill＋wait 保底；成功路徑已先由 RPC 有序停止。
    }
}
