//! Windows 裝置來源（arch §4.3，P5-T5）。
//!
//! 平台無關：登錄存取經 `RegistryView`、時間經 `Clock`，故 Linux 上也能以替身單元測試。
use std::collections::HashSet;
use std::sync::Arc;

use crate::device_source::windows_model::{
    exclude_bluetooth, read_bt_ports, RegistryView, SERIALCOMM_KEY,
};
use crate::traits::{Clock, DeviceInfo, DeviceSource, PalErrorKind, PalResult};

const BT_CACHE_TTL_NS: u64 = 5_000_000_000;

/// SERIALCOMM＋藍牙雙重排除的裝置來源。
pub struct WindowsDeviceSource {
    view: Box<dyn RegistryView>,
    clock: Arc<dyn Clock>,
    exclude: HashSet<String>,
    allowlist: Option<Vec<String>>,
    /// BTHENUM 藍牙埠快取（時間戳 mono_ns、埠集合），TTL 5 s。
    bt_cache: Option<(u64, HashSet<String>)>,
}

impl WindowsDeviceSource {
    pub fn new(
        view: Box<dyn RegistryView>,
        clock: Arc<dyn Clock>,
        exclude: HashSet<String>,
        allowlist: Option<Vec<String>>,
    ) -> Self {
        Self {
            view,
            clock,
            exclude,
            allowlist,
            bt_cache: None,
        }
    }
}

impl DeviceSource for WindowsDeviceSource {
    fn scan(&mut self) -> PalResult<Vec<(String, DeviceInfo)>> {
        let serialcomm = match self.view.enum_values(SERIALCOMM_KEY) {
            Ok(values) => values,
            Err(error) if error.kind == PalErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };

        let now = self.clock.mono_ns();
        let refresh = self
            .bt_cache
            .as_ref()
            .is_none_or(|(cached_at, _)| now.saturating_sub(*cached_at) >= BT_CACHE_TTL_NS);
        if refresh {
            self.bt_cache = Some((now, read_bt_ports(self.view.as_ref())));
        }

        let bt_ports = &self
            .bt_cache
            .as_ref()
            .expect("BTHENUM cache is initialized before use")
            .1;
        let kept = exclude_bluetooth(&serialcomm, bt_ports, &self.exclude);
        let mut devices = Vec::with_capacity(kept.len());
        for com in kept {
            if self
                .allowlist
                .as_ref()
                .is_some_and(|allowed| !allowed.iter().any(|item| item == &com))
            {
                continue;
            }

            // Windows 沒有別名（rulings v053 Y12）：aliases 恆為空清單。
            devices.push((
                com.clone(),
                DeviceInfo::new(com.clone(), format!(r"\\.\{com}")),
            ));
        }
        Ok(devices)
    }
}

#[cfg(all(test, feature = "test-fakes"))]
mod tests {
    use super::*;
    use crate::traits::{PalError, PalResult};

    struct DeniedRegistry;
    impl RegistryView for DeniedRegistry {
        fn enum_values(&self, _key: &str) -> PalResult<Vec<(String, String)>> {
            Err(PalError::plain(PalErrorKind::PermissionDenied, "denied"))
        }
        fn enum_subkeys(&self, _key: &str) -> PalResult<Vec<String>> {
            Ok(Vec::new())
        }
        fn query_string(&self, _key: &str, _name: &str) -> PalResult<Option<String>> {
            Ok(None)
        }
    }

    #[test]
    fn scan_propagates_non_not_found_registry_error() {
        let clock = crate::fakes::clock::FakeClock::new();
        let mut src = WindowsDeviceSource::new(
            Box::new(DeniedRegistry),
            clock,
            HashSet::new(),
            None,
        );
        let err = src.scan().unwrap_err();
        assert_eq!(err.kind, PalErrorKind::PermissionDenied);
    }
}
