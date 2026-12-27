//! issue 414 S1～S5：分享限制只能在建構時選定，所有實體 open 共用此守衛。
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use crate::traits::*;
use crate::device_source::windows_usb::{read_usb_identities, UsbExclusion, UsbIdentity};

pub fn canonical_com(raw: &str) -> Option<String> {
    let upper = raw.to_ascii_uppercase();
    let digits = upper.strip_prefix("COM")?;
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let n = digits.parse::<u16>().ok()?;
    (n > 0).then(|| format!("COM{n}"))
}
fn denied() -> PalError { PalError::plain(PalErrorKind::InvalidInput, "SHARE_DEVICE_EXCLUDED") }

pub struct ShareDevice {
    com: String,
    registry: Arc<dyn RegistryView + Sync>,
    excluded: HashSet<String>,
    usb: Vec<UsbExclusion>,
    identity: Mutex<Option<UsbIdentity>>,
    seen: AtomicBool,
    revoked: AtomicBool,
    stop: Mutex<Option<crossbeam_channel::Sender<()>>>,
}
impl ShareDevice {
    pub fn new(com: &str, registry: Arc<dyn RegistryView + Sync>, excluded: Vec<String>, usb: Vec<UsbExclusion>) -> PalResult<Arc<Self>> {
        let guard = Arc::new(Self { com: canonical_com(com).ok_or_else(denied)?, registry,
            excluded: excluded.into_iter().map(|s| s.to_ascii_uppercase()).collect(), usb,
            identity: Mutex::new(None), seen: AtomicBool::new(false), revoked: AtomicBool::new(false), stop: Mutex::new(None) });
        guard.check()?;
        Ok(guard)
    }
    pub fn matches(&self, dev: &str) -> bool { canonical_com(dev.strip_prefix(r"\\.\").unwrap_or(dev)).as_deref() == Some(self.com.as_str()) }
    /// 排除規則每次重新查核；沒有 USB 身分時不猜測。已辨識的板被替換後不再開埠。
    pub fn check(&self) -> PalResult<()> {
        if self.revoked.load(Ordering::SeqCst) { return Err(denied()); }
        let result = self.check_current();
        if result.is_err() {
            self.revoked.store(true, Ordering::SeqCst);
            if let Some(stop) = &*self.stop.lock().unwrap_or_else(|e| e.into_inner()) { let _ = stop.try_send(()); }
        }
        result
    }
    pub fn stop_on_invalidation(&self, stop: crossbeam_channel::Sender<()>) {
        let mut slot = self.stop.lock().unwrap_or_else(|e| e.into_inner());
        if self.revoked.load(Ordering::SeqCst) { let _ = stop.try_send(()); }
        *slot = Some(stop);
    }
    fn check_current(&self) -> PalResult<()> {
        let serial = self.registry.enum_values(SERIALCOMM_KEY)?;
        let present = serial.iter().any(|(_, com)| com.eq_ignore_ascii_case(&self.com));
        if !present && self.seen.load(Ordering::SeqCst) { return Err(denied()); }
        if present { self.seen.store(true, Ordering::SeqCst); }
        let bt = bluetooth_ports(&*self.registry)?;
        if self.excluded.contains(&self.com) || bt.contains(&self.com)
            || serial.iter().any(|(key, com)| com.eq_ignore_ascii_case(&self.com) && key.to_ascii_lowercase().contains("bthmodem")) {
            return Err(denied());
        }
        let ids = read_usb_identities(&*self.registry);
        let id = ids.get(&self.com);
        if (!self.usb.is_empty() && id.is_none()) || id.is_some_and(|id| self.usb.iter().any(|r| r.matches(id))) { return Err(denied()); }
        let mut pinned = self.identity.lock().unwrap_or_else(|e| e.into_inner());
        if pinned.as_ref().is_some_and(|old| Some(old) != id) { return Err(denied()); }
        if pinned.is_none() { *pinned = id.cloned(); }
        Ok(())
    }
}

pub struct ShareSource { pub inner: Box<dyn DeviceSource>, pub guard: Arc<ShareDevice> }
impl DeviceSource for ShareSource {
    fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> {
        // 限制失效後送出移除快照並要求 daemon 停止，不能沿用最後一次在線快照。
        if self.guard.check().is_err() { return Ok(Vec::new()); }
        Ok(self.inner.scan()?.into_iter().filter(|(_, d)| self.guard.matches(&d.real_path)).collect())
    }
}

pub struct ShareSerial {
    inner: Arc<dyn SerialBackend>, guard: Arc<ShareDevice>, clock: Arc<dyn Clock>,
    cancel: crossbeam_channel::Receiver<()>,
}
impl ShareSerial {
    pub fn new(inner: Arc<dyn SerialBackend>, guard: Arc<ShareDevice>, clock: Arc<dyn Clock>, cancel: crossbeam_channel::Receiver<()>) -> Self {
        Self { inner, guard, clock, cancel }
    }
}
impl SerialBackend for ShareSerial {
    fn open_exclusive(&self, dev: &DevicePath, cfg: &SerialConfig) -> Result<Box<dyn SerialHandle>, OpenError> {
        if !self.guard.matches(&dev.0) { return Err(OpenError::Other(denied())); }
        let mut delay = Duration::from_millis(100);
        loop {
            if !matches!(self.cancel.try_recv(), Err(crossbeam_channel::TryRecvError::Empty)) { return Err(OpenError::Other(PalError::cancelled())); }
            self.guard.check().map_err(OpenError::Other)?;
            match self.inner.open_exclusive(dev, cfg) {
                Err(OpenError::Held(_)) | Err(OpenError::AccessDenied { .. }) => {
                    // 名稱沒有可證的 COM 對應，絕不從程序清單推測。
                    crate::diag::warn_line("分享 COM 尚無法獨占，持有者未知；正在等候");
                    let deadline = self.clock.mono_ns().saturating_add(delay.as_nanos() as u64);
                    if !self.clock.wait_until_or_cancel(deadline, &self.cancel) { return Err(OpenError::Other(PalError::cancelled())); }
                    delay = (delay * 2).min(Duration::from_secs(2));
                }
                result => return result,
            }
        }
    }
}

fn bluetooth_ports(view: &dyn RegistryView) -> PalResult<HashSet<String>> {
    let mut ports = HashSet::new();
    let mut pending = vec!["HKLM\\SYSTEM\\CurrentControlSet\\Enum\\BTHENUM".to_string()];
    while let Some(key) = pending.pop() {
        if let Some(port) = view.query_string(&format!("{key}\\Device Parameters"), "PortName")? { ports.insert(port.to_ascii_uppercase()); }
        for child in view.enum_subkeys(&key)? { pending.push(format!("{key}\\{child}")); }
    }
    Ok(ports)
}
