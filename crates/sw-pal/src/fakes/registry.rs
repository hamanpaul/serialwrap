//! 假 `RegistryView`（feature `test-fakes`）：`SERIALCOMM` 與 BTHENUM 藍牙埠登錄值可注入。

use std::sync::{Arc, Mutex};
use std::collections::BTreeMap;

use crate::device_source::windows_model::{RegistryView, UserPathValue, SERIALCOMM_KEY};
use crate::traits::{PalError, PalErrorKind, PalResult};

/// BTHENUM 根鍵（與 `windows_model::read_bt_ports` 的遞迴路徑一致）。
const BTHENUM_ROOT: &str = "HKLM\\SYSTEM\\CurrentControlSet\\Enum\\BTHENUM";

pub struct FakeRegistry {
    serialcomm: Vec<(String, String)>,
    bt_ports: Vec<String>,
    com0com_ports: Mutex<BTreeMap<String, String>>,
    failing: Mutex<bool>,
    hklm_failing: Mutex<bool>,
    user_path: Mutex<Option<UserPathValue>>,
    user_path_writes: Mutex<Vec<Option<UserPathValue>>>,
    environment_broadcasts: Mutex<usize>,
    broadcast_failures: Mutex<usize>,
    user_path_write_failures: Mutex<usize>,
    on_user_path_write: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl FakeRegistry {
    pub fn new(serialcomm: Vec<(&str, &str)>, bt: &[&str]) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            serialcomm: serialcomm
                .into_iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            bt_ports: bt.iter().map(|s| s.to_string()).collect(),
            com0com_ports: Mutex::new(BTreeMap::new()),
            failing: Mutex::new(false),
            hklm_failing: Mutex::new(false),
            user_path: Mutex::new(None),
            user_path_writes: Mutex::new(Vec::new()),
            environment_broadcasts: Mutex::new(0),
            broadcast_failures: Mutex::new(0),
            user_path_write_failures: Mutex::new(0),
            on_user_path_write: Mutex::new(None),
        })
    }

    /// 注入 com0com 參數登錄列舉結果；僅供隔離測試驗證唯讀安裝狀態探測。
    pub fn set_com0com_pairs(&self, pairs: &[(&str, &str)]) {
        let mut ports = self
            .com0com_ports
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        ports.clear();
        for (index, (a, b)) in pairs.iter().enumerate() {
            ports.insert(format!("CNCA{index}"), (*a).to_string());
            ports.insert(format!("CNCB{index}"), (*b).to_string());
        }
    }

    /// 之後所有查詢回 `Err`（模擬登錄不可讀）。
    pub fn fail(&self) {
        *self.failing.lock().unwrap_or_else(|e| e.into_inner()) = true;
    }

    /// 只讓 HKLM 硬體與服務登錄查詢失敗，不影響 HKCU 使用者環境值。
    pub fn fail_hklm_queries(&self) {
        *self
            .hklm_failing
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = true;
    }

    /// 設定隔離測試中的既有 HKCU\\Environment\\Path 值。
    pub fn seed_user_path(&self, value: Option<UserPathValue>) {
        *self.user_path.lock().unwrap_or_else(|error| error.into_inner()) = value;
    }

    /// 讀取假登錄目前的使用者 PATH。
    pub fn current_user_path(&self) -> Option<UserPathValue> {
        self.user_path
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// 假登錄累計收到的 PATH 寫入。
    pub fn user_path_writes(&self) -> Vec<Option<UserPathValue>> {
        self.user_path_writes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// 假登錄累計收到的環境變更廣播。
    pub fn environment_broadcast_count(&self) -> usize {
        *self
            .environment_broadcasts
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    /// 下一次環境變更廣播回錯，供回歸測試驗證重試。
    pub fn fail_next_environment_broadcast(&self) {
        *self
            .broadcast_failures
            .lock()
            .unwrap_or_else(|error| error.into_inner()) += 1;
    }

    /// 下一次 User PATH 寫入回錯，供安裝重試測試使用。
    pub fn fail_next_user_path_write(&self) {
        *self
            .user_path_write_failures
            .lock()
            .unwrap_or_else(|error| error.into_inner()) += 1;
    }

    /// 在使用者 PATH 寫入後執行受控探針。
    pub fn on_user_path_write(&self, callback: Arc<dyn Fn() + Send + Sync>) {
        *self
            .on_user_path_write
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(callback);
    }

    fn check(&self) -> PalResult<()> {
        if *self.failing.lock().unwrap_or_else(|e| e.into_inner()) {
            Err(PalError::plain(PalErrorKind::Io, "fake registry failure"))
        } else {
            Ok(())
        }
    }

    fn check_hklm(&self) -> PalResult<()> {
        self.check()?;
        if *self
            .hklm_failing
            .lock()
            .unwrap_or_else(|error| error.into_inner())
        {
            Err(PalError::plain(PalErrorKind::Io, "fake HKLM registry failure"))
        } else {
            Ok(())
        }
    }
}

impl RegistryView for FakeRegistry {
    fn enum_values(&self, key: &str) -> PalResult<Vec<(String, String)>> {
        self.check_hklm()?;
        if key == SERIALCOMM_KEY {
            Ok(self.serialcomm.clone())
        } else {
            Ok(Vec::new())
        }
    }

    fn enum_subkeys(&self, key: &str) -> PalResult<Vec<String>> {
        self.check_hklm()?;
        if key == BTHENUM_ROOT {
            Ok((0..self.bt_ports.len())
                .map(|i| format!("DEV{i}"))
                .collect())
        } else if key.strip_prefix(BTHENUM_ROOT).is_some_and(|rest| rest.starts_with("\\DEV") && !rest[1..].contains('\\')) {
            // 與真實登錄相同，埠名在「裝置＼實例＼Device Parameters」；其他 HKLM 路徑沒有子機碼。
            Ok(vec!["NODE".into()])
        } else if key == "HKLM\\SYSTEM\\CurrentControlSet\\Services\\com0com\\Parameters" {
            Ok(self
                .com0com_ports
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .keys()
                .cloned()
                .collect())
        } else {
            Ok(Vec::new())
        }
    }

    fn query_string(&self, key: &str, name: &str) -> PalResult<Option<String>> {
        self.check_hklm()?;
        if name == "PortName" {
            let prefix = "HKLM\\SYSTEM\\CurrentControlSet\\Services\\com0com\\Parameters\\";
            if let Some(endpoint) = key.strip_prefix(prefix) {
                return Ok(self
                    .com0com_ports
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .get(endpoint)
                    .cloned());
            }
        }
        let prefix = format!("{BTHENUM_ROOT}\\DEV");
        let Some(rest) = key.strip_prefix(&prefix) else {
            return Ok(None);
        };
        let index: usize = match rest.split('\\').next().and_then(|s| s.parse().ok()) {
            Some(i) => i,
            None => return Ok(None),
        };
        if name == "PortName" {
            Ok(self.bt_ports.get(index).cloned())
        } else {
            Ok(None)
        }
    }

    /// 這個替身的埠都沒有 USB 裝置；列舉得到空清單，與讀不到不同。
    fn present_instances(&self) -> PalResult<Vec<String>> {
        self.check_hklm()?;
        Ok(Vec::new())
    }

    fn user_path(&self) -> PalResult<Option<UserPathValue>> {
        self.check()?;
        Ok(self.current_user_path())
    }

    fn set_user_path(&self, value: Option<&UserPathValue>) -> PalResult<()> {
        self.check()?;
        let mut failures = self
            .user_path_write_failures
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if *failures > 0 {
            *failures -= 1;
            return Err(PalError::plain(
                PalErrorKind::Io,
                "fake User PATH write failure",
            ));
        }
        drop(failures);
        let value = value.cloned();
        *self.user_path.lock().unwrap_or_else(|error| error.into_inner()) = value.clone();
        self.user_path_writes
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .push(value);
        let callback = self
            .on_user_path_write
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if let Some(callback) = callback {
            callback();
        }
        Ok(())
    }

    fn broadcast_environment_change(&self) -> PalResult<()> {
        self.check()?;
        let mut failures = self
            .broadcast_failures
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if *failures > 0 {
            *failures -= 1;
            return Err(PalError::plain(
                PalErrorKind::Io,
                "fake environment broadcast failure",
            ));
        }
        drop(failures);
        let mut count = self
            .environment_broadcasts
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *count += 1;
        Ok(())
    }
}
