//! CLI 專用 USB 重置。sysfs、by-id 與 proc 的讀寫集中於 PAL；daemon 不持有重置入口。
use std::path::{Path, PathBuf};
#[derive(Debug)]
pub struct UsbResetError {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}
impl UsbResetError {
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            code: "USB_RESET_UNAVAILABLE",
            message: message.into(),
            exit_code: 1,
        }
    }
    pub fn failed(message: impl Into<String>) -> Self {
        Self {
            code: "USB_RESET_FAILED",
            message: message.into(),
            exit_code: 1,
        }
    }
}
pub trait UsbReset: Send {
    fn busid(&self) -> &str;
    fn ports(&self) -> &[String];
    fn reset(&mut self) -> Result<(), UsbResetError>;
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetTarget {
    pub by_id: PathBuf,
    pub tty: PathBuf,
    pub busid: String,
    pub ports: Vec<String>,
    identity: String,
}
pub struct UsbResetHost {
    sys: PathBuf,
    dev: PathBuf,
    proc_root: PathBuf,
}
impl UsbResetHost {
    /// 僅接受直接連線的本機 Unix daemon；loopback TCP 也可能是遠端 bench 的轉送。
    #[cfg(target_os = "linux")]
    pub fn verify_local_daemon(&self, rpc: &dyn crate::traits::RpcConnector,
        endpoint: &crate::traits::EndpointSpec, daemon_pid: u32) -> Result<(), UsbResetError> {
        use std::os::unix::fs::MetadataExt;
        let fail = || UsbResetError::unavailable("無法確認 RPC daemon 與 CLI 共用本機裝置空間；請在 daemon 主機使用本機 Unix socket 重試");
        if !matches!(endpoint, crate::traits::EndpointSpec::Unix(_)) { return Err(fail()); }
        let peer = rpc.connect(endpoint, crate::traits::SockTimeout::Blocking(std::time::Duration::from_secs(5)))
            .map_err(|_| fail())?;
        if peer.local_peer_pid() != Some(daemon_pid) { return Err(fail()); }
        // proc 的 exe 是核心提供的執行檔路徑，不以可由轉送程序偽造的 argv 判定。
        let exe = std::fs::read_link(self.proc_root.join(daemon_pid.to_string()).join("exe"))
            .map_err(|_| fail())?;
        let name = exe.file_name().and_then(|s| s.to_str()).ok_or_else(fail)?;
        if name.strip_suffix(" (deleted)").unwrap_or(name) != "serialwrapd" {
            return Err(fail());
        }
        // PID 必須可在同一 PID namespace 解讀，裝置掛載與 root 也必須一致。
        for ns in ["pid", "mnt", "user"] {
            let own = std::fs::read_link(self.proc_root.join("self/ns").join(ns)).map_err(|_| fail())?;
            let remote = std::fs::read_link(self.proc_root.join(daemon_pid.to_string()).join("ns").join(ns)).map_err(|_| fail())?;
            if own != remote { return Err(fail()); }
        }
        for path in ["root", "root/dev", "root/sys"] {
            let own = std::fs::metadata(self.proc_root.join("self").join(path)).map_err(|_| fail())?;
            let remote = std::fs::metadata(self.proc_root.join(daemon_pid.to_string()).join(path)).map_err(|_| fail())?;
            if (own.dev(), own.ino()) != (remote.dev(), remote.ino()) { return Err(fail()); }
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    pub fn verify_local_daemon(&self, _: &dyn crate::traits::RpcConnector,
        _: &crate::traits::EndpointSpec, _: u32) -> Result<(), UsbResetError> {
        Err(UsbResetError::unavailable("USB 重置只支援 Linux"))
    }
    /// attached tty 與當下 by-id 必須指向同一裝置；force 不能略過身分矛盾。
    #[cfg(unix)]
    pub fn verify_attached(&self, target: &ResetTarget, attached: &str) -> Result<(), UsbResetError> {
        use crate::proc_holders::posix::{same_tty, TtyStat};
        let fail = || UsbResetError::unavailable("session 的 attached tty 與 by-id 不一致或無法確認；取消重置");
        let tty = std::fs::metadata(&target.tty).map_err(|_| fail())?;
        let attached = std::fs::metadata(attached).map_err(|_| fail())?;
        if same_tty(&TtyStat::from_metadata(&tty), &TtyStat::from_metadata(&attached)) { Ok(()) }
        else { Err(fail()) }
    }
    #[cfg(not(unix))]
    pub fn verify_attached(&self, _: &ResetTarget, _: &str) -> Result<(), UsbResetError> {
        Err(UsbResetError::unavailable("USB 重置只支援 Linux"))
    }
    pub fn native() -> Self {
        Self {
            sys: "/sys".into(),
            dev: "/dev".into(),
            proc_root: "/proc".into(),
        }
    }
    /// 測試用的暫存拓樸。正式建置沒有呼叫端：只有 sw-cli 以 `test-fakes` 建置時才會由環境變數選用，
    /// 而該建置（開發用 bundle）不會同時打開本 crate 的 `test-fakes`，所以這裡不能再加功能條件。
    pub fn with_root(root: &Path) -> Self {
        Self {
            sys: root.join("sys"),
            dev: root.join("dev"),
            proc_root: root.join("proc"),
        }
    }
    #[cfg(target_os = "linux")]
    pub fn inspect(&self, by_id: &str) -> Result<ResetTarget, UsbResetError> {
        use crate::traits::UsbTopology;
        let fail = || {
            UsbResetError::unavailable("by-id 不在、不是 USB、sysfs 不可讀或拓樸不一致；不猜測裝置")
        };
        let by = Path::new(by_id);
        if by.parent() != Some(self.dev.join("serial/by-id").as_path())
            || !std::fs::symlink_metadata(by).is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err(fail());
        }
        let tty = by.canonicalize().map_err(|_| fail())?;
        if tty.parent() != Some(self.dev.as_path()) {
            return Err(fail());
        }
        let name = tty.file_name().and_then(|s| s.to_str()).ok_or_else(fail)?;
        let path = format!("/dev/{name}");
        let topology = crate::device_source::usb_posix::SysfsUsbTopology::with_root(&self.sys);
        let identity = topology.usb_identity(&path).ok_or_else(fail)?;
        let busid = topology.usb_busid(&path).ok_or_else(fail)?;
        let device = self
            .sys
            .join("bus/usb/devices")
            .join(&busid)
            .canonicalize()
            .map_err(|_| fail())?;
        let mut ports = Vec::new();
        for ent in std::fs::read_dir(self.sys.join("class/tty")).map_err(|_| fail())? {
            let ent = ent.map_err(|_| fail())?;
            if ent
                .path()
                .join("device")
                .canonicalize()
                .is_ok_and(|p| p.starts_with(&device))
            {
                ports.push(
                    self.dev
                        .join(ent.file_name())
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
        crate::ordered::stable_sort(&mut ports);
        ports.dedup();
        if !ports.contains(&tty.to_string_lossy().into_owned()) {
            return Err(fail());
        }
        Ok(ResetTarget {
            by_id: by.into(),
            tty,
            busid,
            ports,
            identity,
        })
    }
    #[cfg(not(target_os = "linux"))]
    pub fn inspect(&self, _: &str) -> Result<ResetTarget, UsbResetError> {
        Err(UsbResetError::unavailable("USB 重置只支援 Linux"))
    }
    /// 無法完整掃描時回錯，不把權限不足當作無人使用。忽略的只有本次 RPC 回報之 daemon PID。
    #[cfg(unix)]
    pub fn holders(&self, paths: &[String], daemon_pid: u32) -> Result<Vec<u32>, UsbResetError> {
        use crate::proc_holders::posix::{same_tty, TtyStat};
        let fail = || UsbResetError::unavailable("無法完整讀取 /proc holder；請確認權限後重試");
        let scan_error = |e: std::io::Error| {
            if e.kind() == std::io::ErrorKind::PermissionDenied {
                UsbResetError {
                    code: "USB_RESET_PERMISSION_DENIED",
                    message: "無法完整讀取 /proc holder；需要權限才能確認使用狀態".into(),
                    exit_code: 1,
                }
            } else { fail() }
        };
        let targets = paths.iter().map(|path| std::fs::metadata(path)
            .map(|m| TtyStat::from_metadata(&m)).map_err(|_| fail()))
            .collect::<Result<Vec<_>, _>>()?;
        let mut pids = Vec::new();
        for ent in std::fs::read_dir(&self.proc_root).map_err(scan_error)? {
            let ent = ent.map_err(scan_error)?;
            let Some(pid) = ent.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            if pid == daemon_pid {
                continue;
            }
            let fds = match std::fs::read_dir(ent.path().join("fd")) {
                Ok(v) => v,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound
                    && matches!(ent.path().try_exists(), Ok(false)) => continue,
                Err(e) => return Err(scan_error(e)),
            };
            for fd in fds {
                let fd = fd.map_err(scan_error)?;
                match std::fs::metadata(fd.path()) {
                    Ok(meta) if targets.iter().any(|t| same_tty(&TtyStat::from_metadata(&meta), t)) => {
                        pids.push(pid);
                        break;
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(scan_error(e)),
                }
            }
        }
        crate::ordered::stable_sort(&mut pids);
        pids.dedup();
        Ok(pids)
    }
    #[cfg(not(unix))]
    pub fn holders(&self, _: &[String], _: u32) -> Result<Vec<u32>, UsbResetError> {
        Err(UsbResetError::unavailable("USB 重置只支援 Linux"))
    }
    #[cfg(target_os = "linux")]
    pub fn reset(&self, target: &ResetTarget) -> Result<(), UsbResetError> {
        self.reset_attached(target, None)
    }
    #[cfg(target_os = "linux")]
    pub fn reset_attached(&self, target: &ResetTarget, attached: Option<&str>) -> Result<(), UsbResetError> {
        let check = || {
            self.inspect(&target.by_id.to_string_lossy())
                .and_then(|now| {
                    if now == *target {
                        if let Some(attached) = attached { self.verify_attached(&now, attached) }
                        else { Ok(()) }
                    } else {
                        Err(UsbResetError::unavailable(
                            "by-id → tty → busid 已改變；取消重置",
                        ))
                    }
                })
        };
        check()?;
        let topology = crate::device_source::usb_posix::SysfsUsbTopology::with_root(&self.sys);
        let name = target.tty.file_name().unwrap().to_string_lossy();
        let mut handle = topology.prepare_reset(&format!("/dev/{name}"))?;
        if handle.busid() != target.busid {
            return Err(UsbResetError::unavailable("busid 不一致"));
        }
        // 最後一步重核 by-id、tty、busid 與列舉身分；不把預檢結果交給另一程序。
        check()?;
        handle.reset()
    }
    #[cfg(not(target_os = "linux"))]
    pub fn reset(&self, _: &ResetTarget) -> Result<(), UsbResetError> {
        Err(UsbResetError::unavailable("USB 重置只支援 Linux"))
    }
    #[cfg(not(target_os = "linux"))]
    pub fn reset_attached(&self, _: &ResetTarget, _: Option<&str>) -> Result<(), UsbResetError> {
        Err(UsbResetError::unavailable("USB 重置只支援 Linux"))
    }
    /// 必須看到消失後回來，或同 by-id 的列舉身分改變；舊連結仍在不算重新列舉。
    pub fn wait_reenumerated(&self, target: &ResetTarget, clock: &dyn crate::Clock) -> bool {
        let deadline = clock.mono_ns().saturating_add(15_000_000_000);
        let mut absent = false;
        loop {
            match self.inspect(&target.by_id.to_string_lossy()) {
                Ok(now) if absent || now.identity != target.identity => return true,
                Err(_) => {
                    // 讀取失敗不是離線證據；只接受裝置路徑明確不存在。
                    absent |= [target.by_id.clone(), target.tty.clone(),
                        self.sys.join("bus/usb/devices").join(&target.busid)]
                        .iter().any(|path| matches!(path.try_exists(), Ok(false)));
                }
                _ => {}
            }
            if clock.mono_ns() >= deadline {
                return false;
            }
            clock.sleep(std::time::Duration::from_millis(50));
        }
    }
}
