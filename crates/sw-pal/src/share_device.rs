//! issue 414 S1～S5：分享限制只能在建構時選定，所有實體 open 共用此守衛。
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use crate::traits::*;
use crate::device_source::windows_usb::{read_usb_identities, UsbExclusion, UsbIdentity};

/// daemon stderr 的占用提示；分享 supervisor 據此告訴使用者正在等候。
pub const WAITING_LINE: &str = "分享 COM 尚無法獨占，持有者未知；正在等候";

/// 私有根內的檔案，內容是 supervisor 核准的裝置：USB instance；認不出身分的埠為空字串。
pub const CHOSEN_FILE: &str = "chosen-device";
/// 讀取 [`CHOSEN_FILE`]：沒有這個檔案為 `None`；有檔案卻讀不到內容時拒絕，不能當成沒有限制。
pub fn chosen_in(root: &Path) -> PalResult<Option<String>> {
    match std::fs::read_to_string(root.join(CHOSEN_FILE)) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(denied()),
    }
}

pub fn canonical_com(raw: &str) -> Option<String> {
    let upper = raw.to_ascii_uppercase();
    let digits = upper.strip_prefix("COM")?;
    if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let n = digits.parse::<u16>().ok()?;
    (n > 0).then(|| format!("COM{n}"))
}
/// Windows 裝置名稱與設定別名共用實體 COM 鍵；啟動 CLI 仍只接受裸 COM。
fn physical_com(raw: &str) -> Option<String> { canonical_com(raw.strip_prefix(r"\\.\").unwrap_or(raw)) }
fn denied() -> PalError { PalError::plain(PalErrorKind::InvalidInput, "SHARE_DEVICE_EXCLUDED") }

pub struct ShareDevice {
    com: String,
    registry: Arc<dyn RegistryView + Sync>,
    excluded: HashSet<String>,
    usb: Vec<UsbExclusion>,
    /// 呼叫端已核准的裝置（USB instance，認不出為空字串）；`None` 時由第一次看到的那一塊決定。
    chosen: Option<String>,
    /// 第一次見到板子的那份快照決定身分：外層 `None` 是還沒見過，`Some(None)` 是見過但當下認不出。
    /// 認不出之後才出現的身分可能屬於另一塊同號的板，一律不採信。
    identity: Mutex<Option<Option<UsbIdentity>>>,
    attempted: AtomicBool,
    revoked: AtomicBool,
    stop: Mutex<Option<crossbeam_channel::Sender<()>>>,
}
impl ShareDevice {
    pub fn new(com: &str, registry: Arc<dyn RegistryView + Sync>, excluded: Vec<String>, usb: Vec<UsbExclusion>) -> PalResult<Arc<Self>> {
        Self::expecting(com, registry, excluded, usb, None)
    }
    /// `chosen` 是呼叫端已核准的裝置，格式同 [`CHOSEN_FILE`]：建立守衛的當下就要在場而且是同一個，否則拒絕。
    /// `None` 時由第一次看到的那一塊決定身分。
    pub fn expecting(com: &str, registry: Arc<dyn RegistryView + Sync>, excluded: Vec<String>, usb: Vec<UsbExclusion>, chosen: Option<String>) -> PalResult<Arc<Self>> {
        let guard = Arc::new(Self { com: canonical_com(com).ok_or_else(denied)?, registry, chosen,
            excluded: excluded.into_iter().filter_map(|s| physical_com(&s)).collect(), usb,
            identity: Mutex::new(None), attempted: AtomicBool::new(false), revoked: AtomicBool::new(false), stop: Mutex::new(None) });
        guard.check()?;
        Ok(guard)
    }
    pub fn matches(&self, dev: &str) -> bool { physical_com(dev).as_deref() == Some(self.com.as_str()) }
    /// 排除規則每次重新查核；沒有 USB 身分時不猜測。已辨識的板被替換後不再開埠。
    pub fn check(&self) -> PalResult<()> { self.check_with(None) }
    /// `source` 是剛完成的來源列舉：外層 `None` 表示這次沒有列舉結果，內層 `None` 表示列舉裡沒有所選 COM。
    fn check_with(&self, source: Option<Option<&DeviceInfo>>) -> PalResult<()> {
        if self.revoked.load(Ordering::SeqCst) { return Err(denied()); }
        // 鎖住身分才讀登錄，兩條執行緒的觀察不會前後顛倒。
        let result = self.check_current(&mut self.pinned(), source);
        if result.is_err() {
            self.revoke();
        }
        result
    }
    fn pinned(&self) -> MutexGuard<'_, Option<Option<UsbIdentity>>> { self.identity.lock().unwrap_or_else(|e| e.into_inner()) }
    fn revoke(&self) {
        self.revoked.store(true, Ordering::SeqCst);
        if let Some(stop) = &*self.stop.lock().unwrap_or_else(|e| e.into_inner()) { let _ = stop.try_send(()); }
    }
    fn before_open(&self) -> PalResult<()> {
        self.check()?;
        // 已嘗試過開埠而無可核對的身分，不能把重試或重連授予同號替換板。
        let unknown = self.pinned().get_or_insert(None).is_none();
        if self.attempted.swap(true, Ordering::SeqCst) && unknown {
            self.revoke();
            return Err(denied());
        }
        Ok(())
    }
    pub fn stop_on_invalidation(&self, stop: crossbeam_channel::Sender<()>) {
        let mut slot = self.stop.lock().unwrap_or_else(|e| e.into_inner());
        if self.revoked.load(Ordering::SeqCst) { let _ = stop.try_send(()); }
        *slot = Some(stop);
    }
    fn check_current(&self, pinned: &mut Option<Option<UsbIdentity>>, source: Option<Option<&DeviceInfo>>) -> PalResult<()> {
        let (mut present, mut refused) = (false, self.excluded.contains(&self.com));
        for (key, com) in self.registry.enum_values(SERIALCOMM_KEY)? {
            if self.matches(&com) {
                present = true;
                refused |= key.to_ascii_lowercase().contains("bthmodem");
            }
        }
        // 來源與登錄並非同一次列舉；任一邊曾見過板子，後續任一邊的空快照都必須撤銷。
        if pinned.is_some() && (!present || matches!(source, Some(None))) { return Err(denied()); }
        let ids = read_usb_identities(&*self.registry);
        let id = ids.get(&self.com);
        if refused || bluetooth_ports(&*self.registry)?.contains(&self.com)
            || (!self.usb.is_empty() && id.is_none()) || id.is_some_and(|id| self.usb.iter().any(|r| r.matches(id))) { return Err(denied()); }
        let sighted = source.flatten();
        let carried = sighted.and_then(|d| d.usb.as_ref());
        // 呼叫端已核准裝置時，第一次核對就要在場而且相同；通過後由下一行記住，之後與自己看到的板同樣處理。
        if pinned.is_none() && self.chosen.as_ref().is_some_and(|chosen| !present || id.map_or("", |id| &id.instance) != chosen) { return Err(denied()); }
        if pinned.is_none() && (present || sighted.is_some()) { *pinned = Some(carried.or(id).cloned()); }
        // 登錄還沒有這個 COM 時只有來源的說法；其餘情況兩邊都要與記住的板相同。
        if pinned.as_ref().is_some_and(|old| (present && old.as_ref() != id)
            || carried.is_some_and(|c| old.as_ref().is_none_or(|old| old.instance != c.instance))) { return Err(denied()); }
        Ok(())
    }
}

pub struct ShareSource { pub inner: Box<dyn DeviceSource>, pub guard: Arc<ShareDevice> }
impl DeviceSource for ShareSource {
    fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> {
        let mut found = self.inner.scan();
        if let Ok(rows) = &mut found { rows.retain(|(_, d)| self.guard.matches(&d.real_path)); }
        let selected = found.as_ref().ok().map(|rows| rows.first().map(|(_, d)| d));
        // 限制失效後送出移除快照並要求 daemon 停止，不能沿用最後一次在線快照。
        if self.guard.check_with(selected).is_err() { return Ok(Vec::new()); }
        found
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
        self.open_exclusive_cancellable(dev, cfg, &|| false)
    }
    fn open_exclusive_cancellable(&self, dev: &DevicePath, cfg: &SerialConfig, cancelled: &dyn Fn() -> bool) -> Result<Box<dyn SerialHandle>, OpenError> {
        if !self.guard.matches(&dev.0) { return Err(OpenError::Other(denied())); }
        let mut delay = Duration::from_millis(100);
        loop {
            if cancelled() || !matches!(self.cancel.try_recv(), Err(crossbeam_channel::TryRecvError::Empty)) { return Err(OpenError::Other(PalError::cancelled())); }
            self.guard.before_open().map_err(OpenError::Other)?;
            // 登錄查詢可能耗時；查核期間已取消時也不得進入底層 open。
            if cancelled() { return Err(OpenError::Other(PalError::cancelled())); }
            match self.inner.open_exclusive(dev, cfg) {
                Err(OpenError::Held(_)) | Err(OpenError::AccessDenied { .. }) => {
                    // 名稱沒有可證的 COM 對應，絕不從程序清單推測。
                    crate::diag::warn_line(WAITING_LINE);
                    let deadline = self.clock.mono_ns().saturating_add(delay.as_nanos() as u64);
                    // 作業取消是既有 AtomicBool／帳本狀態；以短等待觀察，不增加底層 open 次數。
                    while self.clock.mono_ns() < deadline {
                        if cancelled() { return Err(OpenError::Other(PalError::cancelled())); }
                        let next = deadline.min(self.clock.mono_ns().saturating_add(20_000_000));
                        if !self.clock.wait_until_or_cancel(next, &self.cancel) { return Err(OpenError::Other(PalError::cancelled())); }
                    }
                    delay = (delay * 2).min(Duration::from_secs(2));
                }
                // 查核到開埠完成之間仍可能換板；持有 handle 後身分還相同，才是核對過的那一塊。
                Ok(handle) => return self.guard.check().map(|()| handle).map_err(OpenError::Other),
                failed => return failed,
            }
        }
    }
}

fn bluetooth_ports(view: &dyn RegistryView) -> PalResult<HashSet<String>> {
    let mut ports = HashSet::new();
    let mut pending = vec!["HKLM\\SYSTEM\\CurrentControlSet\\Enum\\BTHENUM".to_string()];
    while let Some(key) = pending.pop() {
        if let Some(port) = view.query_string(&format!("{key}\\Device Parameters"), "PortName")? { if let Some(port) = physical_com(&port) { ports.insert(port); } }
        for child in view.enum_subkeys(&key)? { pending.push(format!("{key}\\{child}")); }
    }
    Ok(ports)
}
