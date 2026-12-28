//! 選定實體 COM 與私有 daemon 設定；只查登錄與寫私有根，不開任何序列埠。
use super::{Failure, EXCLUDED};
use std::{path::Path, sync::Arc};
use sw_pal::{
    device_source::windows_usb::{UsbExclusion, UsbIdentity},
    share_device::{canonical_com, refused, ShareDevice},
    traits::SERIALCOMM_KEY,
    RegistryView,
};
use sw_proto::{
    config_types::RuntimeConfig,
    pyjson::PyInt,
    yaml11::{emit::safe_dump, safe_load, YMap, YValue},
};

pub const NO_TARGET: &str = "DEVICE_NOT_FOUND";
/// 未指定 profile 時使用：不登入、不探測，遠端只觀看。
pub const PLAIN: &str = "others-template";
const PROFILES: &str = include_str!("../../../../sw_core/assets/profiles/default.yaml");

/// 使用者既有設定中，只取排除規則與虛擬 console 埠。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Exclusions {
    pub coms: Vec<String>,
    pub usb: Vec<UsbExclusion>,
}
/// 規則讀不出來時一律拒絕，不得當成沒有排除。
pub fn exclusions(config: Option<&str>) -> Result<Exclusions, Failure> {
    let bad = || Failure::new(EXCLUDED, "無法讀取既有設定中的 COM 排除規則，未開啟任何 COM；請先修正 config.yaml 的 windows 區段");
    let config = RuntimeConfig::from_text(config).map_err(|_| bad())?;
    match config.data.get_str("windows") {
        None => return Ok(Exclusions::default()),
        Some(YValue::Map(windows)) => {
            if let Some(value) = windows.get_str("exclude_coms") {
                let YValue::Seq(items) = value else { return Err(bad()) };
                if items.iter().any(|v| !matches!(v, YValue::Str(_))) {
                    return Err(bad());
                }
            }
        }
        Some(_) => return Err(bad()),
    }
    let (usb, warnings) = config.windows_exclude_usb();
    let refused = std::cell::Cell::new(!warnings.is_empty());
    let coms = config.windows_device_excludes(true, &|_| refused.set(true));
    if refused.get() {
        return Err(bad());
    }
    let usb = usb.into_iter().map(|r| UsbExclusion { vid_pid: r.vid_pid, serial: r.serial, location: r.location }).collect();
    Ok(Exclusions { coms, usb })
}
fn present(registry: &Arc<dyn RegistryView + Sync>) -> Result<Vec<String>, Failure> {
    let rows = registry.enum_values(SERIALCOMM_KEY)
        .map_err(|_| Failure::new(EXCLUDED, "無法讀取 Windows 序列埠清單，未開啟任何 COM"))?;
    let mut coms: Vec<String> = rows.iter().filter_map(|(_, com)| canonical_com(com)).collect();
    coms.sort_by_key(|com| com[3..].parse::<u32>().unwrap_or(u32::MAX));
    coms.dedup();
    Ok(coms)
}
/// 說明所選 COM 為什麼被拒。只認得固定的分類；其他內容可能含路徑或系統訊息，一律以概括的說明代替。
pub fn refusal(com: &str, reason: &str) -> Failure {
    let why = match reason {
        refused::RULE => "在既有 config.yaml 的排除規則內，或是虛擬 console 使用的埠；請改選其他 COM，或檢查 windows 區段",
        refused::BLUETOOTH => "是藍牙埠，不能分享；請改選其他 COM",
        refused::REGISTRY => "無法確認可以分享：讀不到 Windows 登錄中的裝置資料；請稍後再試，持續發生時請確認目前帳戶讀得到裝置登錄",
        refused::IDENTITY => "沒有 USB 身分，無法證明不在 config.yaml 的 exclude_usb 規則內；請改選其他 COM，或調整該規則",
        refused::CHANGED => "上的裝置與選定時不同、已拔除，或無法核對身分；請確認接線後重新分享",
        refused::SETTINGS => "無法確認可以分享：隔離 daemon 讀不懂 COM 排除設定；請檢查 config.yaml 的 windows 區段",
        refused::PROFILE => "無法分享：隔離 daemon 的 profile 不符合分享限制（只能指向這個 COM，紀錄與帳密檔不得在本次分享的目錄之外）",
        _ => "被隔離 daemon 拒絕；請確認接線與 config.yaml 的 windows 區段後重新分享",
    };
    Failure::new(EXCLUDED, format!("{com} {why}"))
}
/// 通過檢查的 COM，連同那一次檢查看到的裝置。使用者選定的就是這一塊，之後的核對都以它為準。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Port {
    pub com: String,
    /// 認不出身分的埠為 `None`。
    pub board: Option<UsbIdentity>,
}
/// 與隔離 daemon 啟動時使用同一套檢查，避免兩邊判斷不同；被拒時回分類。
fn allowed(com: &str, registry: &Arc<dyn RegistryView + Sync>, rules: &Exclusions) -> Result<Port, String> {
    let seen = ShareDevice::new(com, registry.clone(), rules.coms.clone(), rules.usb.clone()).map_err(|e| e.py_message)?;
    // 檢查的當下剛好拔除就沒有裝置可以核准。
    let board = seen.board().ok_or(refused::CHANGED)?;
    Ok(Port { com: com.into(), board })
}
/// 只要有能分享的埠就列出來。一個都沒有而且是登錄讀不到時，那不是「沒有可分享的 COM」，要回報原因。
pub fn candidates(registry: &Arc<dyn RegistryView + Sync>, rules: &Exclusions) -> Result<Vec<Port>, Failure> {
    let (mut ports, mut unread) = (Vec::new(), None);
    for com in present(registry)? {
        match allowed(&com, registry, rules) {
            Ok(port) => ports.push(port),
            Err(reason) if reason == refused::REGISTRY => unread = Some(refusal(&com, &reason)),
            Err(_) => {}
        }
    }
    match unread {
        Some(failure) if ports.is_empty() => Err(failure),
        _ => Ok(ports),
    }
}
/// 給使用者看的清單。
pub fn names(ports: &[Port]) -> String {
    ports.iter().map(|port| port.com.as_str()).collect::<Vec<_>>().join("、")
}
pub fn check(com: &str, registry: &Arc<dyn RegistryView + Sync>, rules: &Exclusions) -> Result<Port, Failure> {
    let com = canonical_com(com).ok_or_else(|| Failure::new("INVALID_ARGS", "COM 必須是 COM1 這類名稱"))?;
    if !present(registry)?.contains(&com) {
        let list = match candidates(registry, rules) {
            Ok(list) if list.is_empty() => "目前沒有可分享的 COM".into(),
            Ok(list) => format!("可分享：{}", names(&list)),
            Err(failure) => failure.message,
        };
        return Err(Failure::new(NO_TARGET, format!("找不到 {com}；{list}")));
    }
    allowed(&com, registry, rules).map_err(|reason| refusal(&com, &reason))
}
/// 由候選清單挑選，整列沿用；空白、EOF 與不在清單內的輸入都是取消。
pub fn pick(input: &str, candidates: &[Port]) -> Option<Port> {
    let input = input.trim();
    if !input.is_empty() && input.bytes().all(|b| b.is_ascii_digit()) {
        return candidates.get(input.parse::<usize>().ok()?.checked_sub(1)?).cloned();
    }
    let com = canonical_com(input)?;
    candidates.iter().find(|port| port.com == com).cloned()
}
/// 兩次觀察是否可證明為同一個裝置的同一條 UART；沒有序號或序號沒有辨識力時為否。
pub fn same_board(first: Option<&UsbIdentity>, now: Option<&UsbIdentity>) -> bool {
    let (Some(first), Some(now)) = (first, now) else { return false };
    let Some(serial) = first.serial.as_deref().filter(|s| distinguishing(s)) else { return false };
    first.vid_pid.eq_ignore_ascii_case(&now.vid_pid)
        && now.serial.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(serial))
        && port_of(first, serial).eq_ignore_ascii_case(port_of(now, serial))
}
/// 裝置上的哪一條 UART。同一條重新列舉後只有最後一段 PnP 節點會變；FTDI 各通道的序號相同，通道寫在裝置 ID 的結尾。
/// FTDI 的裝置 ID 就是序號時看不出通道，只有節點也相同才算同一條。
fn port_of<'a>(id: &'a UsbIdentity, serial: &str) -> &'a str {
    let device = id.instance.rsplit_once('\\').map_or("", |(device, _)| device);
    let unnamed = device.rsplit('+').next().is_some_and(|token| token.eq_ignore_ascii_case(serial));
    if unnamed { &id.instance } else { device }
}
/// 晶片常見的出廠共用序號（全零、重複字元、連續數字）不能證明是同一塊板。
fn distinguishing(serial: &str) -> bool {
    let rest = serial.trim().trim_start_matches('0');
    let bytes = rest.as_bytes();
    let run = |step: i16| bytes.windows(2).all(|w| i16::from(w[1]) - i16::from(w[0]) == step);
    bytes.len() >= 4 && !run(0) && !run(1) && !run(-1)
}

fn bundled() -> Vec<(YValue, YValue)> {
    match safe_load(PROFILES) {
        Ok(YValue::Map(map)) => match map.get_str("profiles") {
            Some(YValue::Map(profiles)) => profiles.0.clone(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}
pub fn profile_names() -> Vec<String> {
    bundled().into_iter().filter_map(|(k, _)| if let YValue::Str(name) = k { Some(name) } else { None }).collect()
}
fn text(value: &str) -> YValue {
    YValue::Str(value.into())
}
fn map(rows: Vec<(&str, YValue)>) -> YValue {
    YValue::Map(YMap(rows.into_iter().map(|(k, v)| (text(k), v)).collect()))
}
fn put(map: &mut YMap, key: &str, value: YValue) {
    map.0.retain(|(k, _)| !matches!(k, YValue::Str(s) if s == key));
    map.0.push((text(key), value));
}
/// 在既有的空私有根建立 daemon 需要的設定；不複製使用者的 targets、bindings、hooks。
/// `has` 回答某個環境變數是否有值；隔離 daemon 會繼承同一份環境。
pub fn write_root(
    root: &Path, com: &str, profile: Option<&str>, baud: Option<u32>, rules: &Exclusions, has: &dyn Fn(&str) -> bool,
) -> Result<(), Failure> {
    let name = profile.unwrap_or(PLAIN);
    let template = bundled().into_iter().find(|(k, _)| matches!(k, YValue::Str(s) if s == name)).map(|(_, v)| v);
    let Some(YValue::Map(mut template)) = template else {
        return Err(Failure::new("INVALID_ARGS", format!("沒有 profile {name}；可用：{}", profile_names().join("、"))));
    };
    let log = text(&root.join("log").to_string_lossy());
    // 帳密檔位於一般設定目錄；分享端只用目前環境變數，不把路徑帶進私有根。
    template.0.retain(|(k, _)| !matches!(k, YValue::Str(s) if s == "env_file"));
    // 帳密不齊就不宣告：保留宣告會讓 daemon 停在帳密未解析、不做探測，連已登入的板子都不會 READY。
    let declared = ["user_env", "pass_env"];
    if !declared.iter().all(|key| matches!(template.get_str(key), Some(YValue::Str(name)) if has(name))) {
        template.0.retain(|(k, _)| !matches!(k, YValue::Str(s) if declared.contains(&s.as_str())));
    }
    put(&mut template, "log_dir", log.clone());
    if let Some(baud) = baud {
        let mut uart = match template.get_str("uart") {
            Some(YValue::Map(uart)) => uart.clone(),
            _ => YMap::default(),
        };
        put(&mut uart, "baud", YValue::Int(PyInt::Small(i128::from(baud))));
        put(&mut template, "uart", YValue::Map(uart));
    }
    let profiles = map(vec![
        ("defaults", map(vec![("log_dir", log)])),
        ("profiles", YValue::Map(YMap(vec![(text(name), YValue::Map(template))]))),
        ("targets", YValue::Seq(vec![map(vec![
            ("act_no", YValue::Int(PyInt::Small(1))), ("com", text(com)), ("profile", text(name)), ("device_by_id", text(com)),
        ])])),
    ]);
    let usb = rules.usb.iter().map(|rule| {
        let fields = [("vid_pid", &rule.vid_pid), ("serial", &rule.serial), ("location", &rule.location)];
        map(fields.into_iter().filter_map(|(k, v)| v.as_deref().map(|v| (k, text(v)))).collect())
    }).collect();
    let config = map(vec![("windows", map(vec![
        ("exclude_coms", YValue::Seq(rules.coms.iter().map(|c| text(c)).collect())), ("exclude_usb", YValue::Seq(usb)),
    ]))]);
    let write = || -> std::io::Result<()> {
        for (dir, file, value) in [("profiles", "share.yaml", &profiles), ("config", "config.yaml", &config)] {
            std::fs::create_dir(root.join(dir))?;
            std::fs::write(root.join(dir).join(file), safe_dump(value, true, false))?;
        }
        Ok(())
    };
    write().map_err(|_| Failure::new(super::CLEANUP_PENDING, "無法建立本次分享的私有設定"))
}
