//! issue 322（SC-41）：windows.exclude_usb 寬容讀取，但逐筆拒絕不完整或錯誤格式。
use crate::config_types::RuntimeConfig;
use crate::yaml11::YValue;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowsUsbExclusion {
    pub vid_pid: Option<String>,
    pub serial: Option<String>,
    pub location: Option<String>,
}

impl RuntimeConfig {
    /// 回傳合法條件與 WARNING 文字；單筆錯誤不影響其他條件或既有設定鍵。
    pub fn windows_exclude_usb(&self) -> (Vec<WindowsUsbExclusion>, Vec<String>) {
        let Some(YValue::Map(windows)) = self.data.get_str("windows") else { return (vec![], vec![]); };
        let Some(value) = windows.get_str("exclude_usb") else { return (vec![], vec![]); };
        let YValue::Seq(items) = value else {
            return (vec![], vec!["windows.exclude_usb 必須為清單；本項設定不採用".into()]);
        };
        let mut rules = Vec::new();
        let mut warnings = Vec::new();
        for (i, item) in items.iter().enumerate() {
            match parse_rule(item) {
                Some(rule) => rules.push(rule),
                None => warnings.push(format!("windows.exclude_usb[{}] 格式錯誤，整筆不採用；只接受非空字串 vid_pid（VVVV:PPPP）、serial、location", i + 1)),
            }
        }
        (rules, warnings)
    }
}

fn parse_rule(item: &YValue) -> Option<WindowsUsbExclusion> {
    let YValue::Map(fields) = item else { return None; };
    let mut rule = WindowsUsbExclusion::default();
    for (key, value) in &fields.0 {
        let (YValue::Str(key), YValue::Str(value)) = (key, value) else { return None; };
        if value.trim().is_empty() { return None; }
        match key.as_str() {
            "vid_pid" => {
                let bytes = value.as_bytes();
                if bytes.len() != 9 || bytes[4] != b':'
                    || !bytes.iter().enumerate().all(|(i, b)| i == 4 || b.is_ascii_hexdigit()) { return None; }
                rule.vid_pid = Some(value.clone());
            }
            "serial" => rule.serial = Some(value.clone()),
            "location" => rule.location = Some(value.clone()),
            _ => return None,
        }
    }
    (rule.vid_pid.is_some() || rule.serial.is_some() || rule.location.is_some()).then_some(rule)
}
