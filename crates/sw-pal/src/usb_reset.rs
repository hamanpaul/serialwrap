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
    pub fn native() -> Self {
        Self {
            sys: "/sys".into(),
            dev: "/dev".into(),
            proc_root: "/proc".into(),
        }
    }
    /// 僅供 test-fakes 的暫存拓樸；不以正式環境變數覆寫系統根目錄。
    #[cfg(feature = "test-fakes")]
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
        ports.sort();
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
    pub fn holders(&self, paths: &[String], daemon_pid: u32) -> Result<Vec<u32>, UsbResetError> {
        let fail = || UsbResetError::unavailable("無法完整讀取 /proc holder；請確認權限後重試");
        let mut pids = Vec::new();
        for ent in std::fs::read_dir(&self.proc_root).map_err(|_| fail())? {
            let ent = ent.map_err(|_| fail())?;
            let Some(pid) = ent.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            if pid == daemon_pid {
                continue;
            }
            let fds = match std::fs::read_dir(ent.path().join("fd")) {
                Ok(v) => v,
                Err(_) if !ent.path().exists() => continue,
                Err(_) => return Err(fail()),
            };
            for fd in fds {
                let fd = fd.map_err(|_| fail())?;
                match std::fs::read_link(fd.path()) {
                    Ok(link) if paths.iter().any(|p| Path::new(p) == link) => {
                        pids.push(pid);
                        break;
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(_) => return Err(fail()),
                }
            }
        }
        pids.sort();
        pids.dedup();
        Ok(pids)
    }
    #[cfg(target_os = "linux")]
    pub fn reset(&self, target: &ResetTarget) -> Result<(), UsbResetError> {
        let check = || {
            self.inspect(&target.by_id.to_string_lossy())
                .and_then(|now| {
                    if now == *target {
                        Ok(())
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
    /// 必須看到消失後回來，或同 by-id 的列舉身分改變；舊連結仍在不算重新列舉。
    pub fn wait_reenumerated(&self, target: &ResetTarget, clock: &dyn crate::Clock) -> bool {
        let deadline = clock.mono_ns().saturating_add(15_000_000_000);
        let mut absent = false;
        loop {
            match self.inspect(&target.by_id.to_string_lossy()) {
                Ok(now) if absent || now.identity != target.identity => return true,
                Err(_) => absent = true,
                _ => {}
            }
            if clock.mono_ns() >= deadline {
                return false;
            }
            clock.sleep(std::time::Duration::from_millis(50));
        }
    }
}
