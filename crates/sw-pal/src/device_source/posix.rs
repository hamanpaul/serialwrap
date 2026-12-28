//! POSIX 裝置掃描（arch §4.3，P5-T5）。
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use crate::traits::{DeviceInfo, DeviceSource, PalError, PalResult};

/// 依 `dirs` 順序掃描 by-id／by-path 目錄，回傳 `(by_id 路徑, DeviceInfo)`。同一個實體路徑只保留第一個連結，之後
/// 解析到同一實體路徑的連結記在保留項的 `aliases`（rulings v053 Y12）；保留項被 allowlist 濾掉時，別名一起捨棄。
pub fn posix_scan(
    dirs: &[PathBuf],
    allowlist: Option<&[String]>,
) -> PalResult<Vec<(String, DeviceInfo)>> {
    let mut devices: Vec<(String, DeviceInfo)> = Vec::new();
    // 實體路徑 → 保留項在 `devices` 的位置（被 allowlist 濾掉者為 `None`）。
    let mut seen_real: HashMap<String, Option<usize>> = HashMap::new();

    for dir in dirs {
        if !dir.is_dir() {
            continue;
        }

        let entries = fs::read_dir(dir).map_err(map_io_error)?;
        let mut paths = entries
            .map(|entry| entry.map(|entry| entry.path()).map_err(map_io_error))
            .collect::<PalResult<Vec<_>>>()?;
        crate::ordered::stable_sort(&mut paths);

        for path in paths {
            let by_id = path.display().to_string();
            // 對應 Python `os.path.exists` 後的 `os.path.realpath`；斷鏈或掃描期間消失的項目略過。
            let Ok(real_path) = fs::canonicalize(&path) else {
                continue;
            };
            let real_path = real_path.display().to_string();
            if let Some(kept) = seen_real.get(&real_path) {
                if let Some(idx) = *kept {
                    devices[idx].1.aliases.push(by_id);
                }
                continue;
            }
            if allowlist.is_some_and(|allowed| !allowed.iter().any(|item| item == &by_id)) {
                seen_real.insert(real_path, None);
                continue;
            }

            seen_real.insert(real_path.clone(), Some(devices.len()));
            devices.push((by_id.clone(), DeviceInfo::new(by_id, real_path)));
        }
    }

    Ok(devices)
}

/// 持有掃描目錄設定的 POSIX 裝置來源。
pub(crate) struct PosixDeviceSource {
    dirs: Vec<PathBuf>,
    allowlist: Option<Vec<String>>,
}

impl PosixDeviceSource {
    pub(crate) fn new(dirs: Vec<PathBuf>, allowlist: Option<Vec<String>>) -> Self {
        Self { dirs, allowlist }
    }
}

impl DeviceSource for PosixDeviceSource {
    #[cfg(target_os = "linux")]
    fn watch_dirs(&self) -> Option<Vec<PathBuf>> { Some(self.dirs.clone()) }

    fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> {
        posix_scan(&self.dirs, self.allowlist.as_deref())
    }
}

fn map_io_error(error: std::io::Error) -> PalError {
    #[cfg(unix)]
    {
        crate::traits::posix_io_error(error)
    }
    #[cfg(not(unix))]
    {
        PalError::plain(crate::traits::PalErrorKind::Io, error.to_string())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::traits::PalErrorKind;

    #[test]
    fn map_io_error_and_unreadable_scan_dir_return_pal_error() {
        let mapped = map_io_error(std::io::Error::from_raw_os_error(libc::ENOENT));
        assert_eq!(mapped.kind, PalErrorKind::NotFound);
        assert_eq!(mapped.os_code, Some(libc::ENOENT));

        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let locked = dir.path().join("noaccess");
            fs::create_dir_all(&locked).unwrap();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
            let err = posix_scan(&[locked.clone()], None).unwrap_err();
            fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
            assert_eq!(err.kind, PalErrorKind::PermissionDenied);
        }
    }
}
