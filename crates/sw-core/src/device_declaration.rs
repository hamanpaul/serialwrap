//! YAML `targets` 的「真實裝置宣告」判斷（rulings v053「issue 412、420」，BC-34）。
//!
//! 真實裝置宣告＝`device_by_id`（Windows 為 COM 名稱）是裝置路徑或埠名：位於 by-id／by-path 目錄之下、以 `/dev/`
//! 開頭，或形如 `COM<數字>`。其他值（例如 `placeholder`、空字串）是佔位值。呼叫端一律傳 YAML 原始宣告值，不傳套過
//! state.json binding override 的值。

/// 裝置來源掃描的 by-id／by-path 目錄。daemon 依 `SERIALWRAP_BY_ID_DIR`／`SERIALWRAP_BY_PATH_DIR` 解析（預設
/// `/dev/serial/by-id`、`/dev/serial/by-path`），與裝置來源使用同一組值。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceDirs {
    pub by_id_dir: String,
    pub by_path_dir: String,
}

impl Default for DeviceDirs {
    fn default() -> Self {
        DeviceDirs {
            by_id_dir: "/dev/serial/by-id".to_string(),
            by_path_dir: "/dev/serial/by-path".to_string(),
        }
    }
}

/// `value` 是否為真實裝置宣告（見模組說明）。目錄以路徑元件比對：`<dir>/` 之後須還有名稱，`<dir>` 本身或
/// `<dir>-x/...` 不算；Windows 目錄同時接受 `/` 與 `\` 分隔。`COM` 不分大小寫。
pub fn is_real_device_declaration(value: &str, dirs: &DeviceDirs) -> bool {
    if value.is_empty() {
        return false;
    }
    if is_com_name(value) {
        return true;
    }
    if value
        .strip_prefix("/dev/")
        .is_some_and(|rest| !rest.is_empty())
    {
        return true;
    }
    [dirs.by_id_dir.as_str(), dirs.by_path_dir.as_str()]
        .iter()
        .any(|dir| is_under_dir(value, dir))
}

/// `COM<數字>`（至少一位數字，不分大小寫）。
pub fn is_com_name(value: &str) -> bool {
    match (value.get(..3), value.get(3..)) {
        (Some(prefix), Some(digits)) => {
            prefix.eq_ignore_ascii_case("COM")
                && !digits.is_empty()
                && digits.chars().all(|c| c.is_ascii_digit())
        }
        _ => false,
    }
}

fn is_under_dir(value: &str, dir: &str) -> bool {
    let base = dir.trim_end_matches(['/', '\\']);
    if base.is_empty() {
        return false;
    }
    value
        .strip_prefix(base)
        .and_then(|rest| rest.strip_prefix(['/', '\\']))
        .is_some_and(|name| !name.trim_start_matches(['/', '\\']).is_empty())
}

impl From<&sw_proto::runtime_paths::DaemonDirs> for DeviceDirs {
    /// daemon 解析出的目錄（`SERIALWRAP_BY_ID_DIR`／`SERIALWRAP_BY_PATH_DIR`）；裝置來源使用同一組值。
    fn from(dirs: &sw_proto::runtime_paths::DaemonDirs) -> Self {
        DeviceDirs {
            by_id_dir: dirs.by_id_dir.clone(),
            by_path_dir: dirs.by_path_dir.clone(),
        }
    }
}
