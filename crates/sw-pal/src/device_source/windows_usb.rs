//! issue 322（SC-41）：USB 識別、條件比對與 Windows 裝置篩選；僅讀 RegistryView，不開埠。
use std::collections::{HashMap, HashSet};
use super::windows_model::{exclude_bluetooth, RegistryView};
use crate::traits::{DeviceInfo, PalResult};

const ENUM: &str = "HKLM\\SYSTEM\\CurrentControlSet\\Enum";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbIdentity {
    pub vid_pid: String,
    pub instance: String,
    pub serial: Option<String>,
    pub location: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsbExclusion {
    pub vid_pid: Option<String>,
    pub serial: Option<String>,
    pub location: Option<String>,
}

impl UsbExclusion {
    /// 一筆內為 AND，多筆由呼叫端取 OR；空條件絕不匹配。
    pub fn matches(&self, id: &UsbIdentity) -> bool { self.fits(id, false) }
    /// 讀取有失敗時，缺少的欄位可能正好是規則要的值；這樣假設仍會命中，就無法斷定這塊板不在規則內。
    /// USB 節點的序號取自 instance 名稱，不會因讀不到而缺；只有 FTDIBUS 的序號來自父節點。
    pub fn undecided(&self, id: &UsbIdentity) -> bool { self.fits(id, true) }
    fn fits(&self, id: &UsbIdentity, unread: bool) -> bool {
        fn equal(want: &Option<String>, actual: Option<&str>, absent: bool) -> bool {
            want.as_ref().is_none_or(|w| actual.map_or(absent, |a| w.to_lowercase() == a.to_lowercase()))
        }
        (self.vid_pid.is_some() || self.serial.is_some() || self.location.is_some())
            && equal(&self.vid_pid, Some(&id.vid_pid), false)
            && equal(&self.serial, id.serial.as_deref(), unread && id.instance.starts_with("FTDIBUS"))
            && equal(&self.location, id.location.as_deref(), unread)
    }
}

fn vid_pid(id: &str) -> Option<String> {
    let upper = id.to_ascii_uppercase();
    let part = |prefix: &str| {
        let start = upper.find(prefix)? + prefix.len();
        let digits = upper.get(start..start + 4)?;
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
        if upper.as_bytes().get(start + 4).is_some_and(|b| *b != b'&' && *b != b'+') { return None; }
        Some(digits.to_ascii_lowercase())
    };
    Some(format!("{}:{}", part("VID_")?, part("PID_")?))
}

/// 以 Enum\USB／Enum\FTDIBUS 的 Device Parameters\PortName 反查 COM。
/// 登錄讀取失敗、無 USB 識別或同 COM 對到不同 instance 時不猜測；呼叫端依 U4 維持接管。
pub fn read_usb_identities(view: &dyn RegistryView) -> HashMap<String, UsbIdentity> {
    read_usb_identities_noting(view, &mut false)
}
/// 同 [`read_usb_identities`]，另外在任何一處讀不到時把 `unread` 設為真：這時缺少的 COM 或欄位不代表真的沒有。
pub fn read_usb_identities_noting(view: &dyn RegistryView, unread: &mut bool) -> HashMap<String, UsbIdentity> {
    let Ok(present) = view.present_instances() else { *unread = true; return HashMap::new(); };
    let present: HashSet<_> = present.into_iter().map(|id| id.to_ascii_uppercase()).collect();
    read_usb_identities_present(view, &present, unread)
}

// 掃描器將本輪的 PnP 快照傳入，避免讀樹時再次查詢、混用兩輪身分。
fn read_usb_identities_present(view: &dyn RegistryView, present: &HashSet<String>, unread: &mut bool) -> HashMap<String, UsbIdentity> {
    fn noted<T: Default>(read: PalResult<T>, unread: &mut bool) -> T {
        *unread |= read.is_err();
        read.unwrap_or_default()
    }
    let mut nodes = Vec::new();
    for bus in ["USB", "FTDIBUS"] {
        let root = format!("{ENUM}\\{bus}");
        for id in noted(view.enum_subkeys(&root), unread) {
            let Some(vp) = vid_pid(&id) else { continue; };
            for instance in noted(view.enum_subkeys(&format!("{root}\\{id}")), unread) {
                // PortName 會留在離線裝置的登錄列；必須先核對目前在場的 PnP instance。
                if !present.contains(&format!("{bus}\\{id}\\{instance}").to_ascii_uppercase()) { continue; }
                let path = format!("{root}\\{id}\\{instance}");
                let location = noted(view.query_string(&path, "LocationInformation"), unread);
                let port = noted(view.query_string(&format!("{path}\\Device Parameters"), "PortName"), unread);
                nodes.push((bus, id.clone(), instance, vp.clone(), location, port));
            }
        }
    }
    let mut found = HashMap::new();
    let mut ambiguous = HashSet::new();
    for (bus, id, instance, vp, location, port) in &nodes {
        let Some(port) = port.as_ref().filter(|p| !p.is_empty()) else { continue; };
        let port = port.to_ascii_uppercase();
        // USB 印表機等裝置也可能有 PortName；U2 的反查只接受 COM 加數字。
        if port.strip_prefix("COM").is_none_or(|n| n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit())) {
            continue;
        }
        if ambiguous.contains(&port) { continue; }
        let mut serial = None;
        let mut location = location.clone();
        if *bus == "USB" {
            // 含 & 的 instance 為 Windows 產生的位置識別，不能當作硬體序號。
            if !instance.contains('&') { serial = Some(instance.clone()); }
        } else {
            // FTDI 的通道後綴不能直接當作序號的一部分或無條件裁掉；以 USB 父節點核對。
            let token = id.rsplit('+').next().unwrap_or("");
            let parents: Vec<_> = nodes.iter().filter(|(b, _, inst, v, _, _)| {
                *b == "USB" && v == vp && !inst.contains('&')
                    && (token.eq_ignore_ascii_case(inst) || ["A", "B", "C", "D"].iter()
                        .any(|ch| token.eq_ignore_ascii_case(&format!("{inst}{ch}"))))
            }).collect();
            if parents.len() == 1 {
                serial = Some(parents[0].2.clone());
                if location.is_none() { location = parents[0].4.clone(); }
            }
        }
        let identity = UsbIdentity {
            vid_pid: vp.clone(), instance: format!("{bus}\\{id}\\{instance}"), serial, location,
        };
        if found.get(&port).is_some_and(|old| old != &identity) {
            found.remove(&port);
            ambiguous.insert(port);
        } else {
            found.insert(port, identity);
        }
    }
    found
}

/// daemon 與 doctor 共用的篩選器；U8 以本輪在場 PnP 集合使 USB 身分快取失效。
#[derive(Default)]
pub struct WindowsUsbFilter {
    pub rules: Vec<UsbExclusion>,
    pub identities: HashMap<String, Option<UsbIdentity>>,
    pub excluded: Vec<String>,
    present: Option<HashSet<String>>,
}

impl WindowsUsbFilter {
    pub fn scan(
        &mut self, view: &dyn RegistryView, serialcomm: &[(String, String)],
        bt: &HashSet<String>, manual: &HashSet<String>, allowlist: Option<&[String]>,
    ) -> Vec<(String, DeviceInfo)> {
        let current: HashSet<_> = serialcomm.iter().map(|(_, com)| com.to_ascii_uppercase()).collect();
        self.identities.retain(|com, _| current.contains(com));
        let kept = exclude_bluetooth(serialcomm, bt, manual);
        let candidates: Vec<_> = kept.into_iter().filter(|com| allowlist.is_none_or(|a| a.contains(com))).collect();
        if self.rules.is_empty() {
            // U6：未設定排除時不增加 PnP 或 USB 查詢。
            self.identities.clear();
            self.present = None;
        } else {
            match view.present_instances() {
                Ok(present) => {
                    let present: HashSet<_> = present.into_iter().map(|id| id.to_ascii_uppercase()).collect();
                    if self.present.as_ref() != Some(&present) {
                        self.identities.clear();
                    }
                    if candidates.iter().any(|com| !self.identities.contains_key(&com.to_ascii_uppercase())) {
                        let mut ids = read_usb_identities_present(view, &present, &mut false);
                        for com in &candidates {
                            let key = com.to_ascii_uppercase();
                            if !self.identities.contains_key(&key) { self.identities.insert(key.clone(), ids.remove(&key)); }
                        }
                    }
                    self.present = Some(present);
                }
                Err(_) => {
                    // U4：本輪無法證明身分時不可沿用舊板，也不能快取失敗快照。
                    self.identities.clear();
                    self.present = None;
                }
            }
        }
        self.excluded.clear();
        candidates.into_iter().filter_map(|com| {
            let usb = self.identities.get(&com.to_ascii_uppercase()).cloned().flatten();
            if usb.as_ref().is_some_and(|id| self.rules.iter().any(|r| r.matches(id))) {
                self.excluded.push(com);
                return None;
            }
            let mut info = DeviceInfo::new(com.clone(), format!(r"\\.\{com}"));
            info.usb = usb;
            Some((com, info))
        }).collect()
    }
}
