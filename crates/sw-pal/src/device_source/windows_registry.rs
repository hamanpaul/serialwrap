//! Windows 原生登錄讀取。

use crate::device_source::windows_model::{RegistryView, UserPathValue};
use crate::traits::{windows_win32_error, PalError, PalErrorKind, PalResult};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegEnumKeyExW, RegEnumValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE, REG_SZ,
};
use windows_sys::Win32::Foundation::{FreeLibrary, GetLastError, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    HWND_BROADCAST, SEND_MESSAGE_TIMEOUT_FLAGS, SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_SETTINGCHANGE,
};

/// `SendMessageTimeoutW` 的函式型別（user32.dll）。
///
/// 只在廣播環境變更時從 System32 動態載入，避免產品 exe 的匯入表新增 `user32.dll`
/// （`scripts/rust/check_win_imports.py` 的 allowlist，plan 04 Task 17）；
/// 做法同 `process/windows.rs` 動態載入 `ShellExecuteExW`。
type SendMessageTimeoutWFn = unsafe extern "system" fn(
    HWND,
    u32,
    WPARAM,
    LPARAM,
    SEND_MESSAGE_TIMEOUT_FLAGS,
    u32,
    *mut usize,
) -> LRESULT;

const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_PATH_NOT_FOUND: u32 = 3;
const ERROR_NO_MORE_ITEMS: u32 = 259;
const ERROR_MORE_DATA: u32 = 234;
const ERROR_INVALID_PARAMETER: u32 = 87;
const MAX_VALUE_NAME: usize = 16_384;

/// `RegOpenKeyExW`、`RegEnumValueW` 與 `RegQueryValueExW` 的原生實作。
#[derive(Debug, Clone, Copy, Default)]
pub struct WinRegistryView;

impl RegistryView for WinRegistryView {
    fn present_instances(&self) -> PalResult<Vec<String>> {
        // 延遲載入系統 DLL，沿用既有匯入邊界；只讀目前 PnP 清單，不開啟任何 COM。
        type DeviceList = unsafe extern "system" fn(*const u16, *mut u16, u32, u32) -> u32;
        let name = wide_null("cfgmgr32.dll");
        // SAFETY: DLL 名稱以 NUL 結尾，僅搜尋 System32。
        let module = unsafe { LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() { return Err(windows_win32_error(unsafe { GetLastError() })); }
        let result = (|| {
            // SAFETY: 匯出名稱以 NUL 結尾，module 在呼叫結束前保持載入。
            let address = unsafe { GetProcAddress(module, c"CM_Get_Device_ID_ListW".as_ptr().cast()) }
                .ok_or_else(|| PalError::plain(PalErrorKind::Unsupported, "缺少 PnP 裝置列舉能力"))?;
            // SAFETY: 此匯出的 ABI 與 cfgmgr32 CM_Get_Device_ID_ListW 相同。
            let list: DeviceList = unsafe { std::mem::transmute(address) };
            // U8：直接使用既有容量上限，一輪只呼叫一次清單 API，不另查大小或重試。
            // 清單超過上限仍回傳失敗，讓呼叫端依 U4 將身分視為未知。
            let mut buffer = vec![0u16; 4_194_304];
            // SAFETY: buffer 可寫且長度正確；0x100 = CM_GETIDLIST_FILTER_PRESENT。
            let status = unsafe { list(std::ptr::null(), buffer.as_mut_ptr(), buffer.len() as u32, 0x100) };
            if status != 0 {
                return Err(PalError::plain(PalErrorKind::Io, format!("PnP 裝置列舉失敗：CONFIGRET={status}")));
            }
            Ok(buffer.split(|c| *c == 0).take_while(|s| !s.is_empty())
                .map(String::from_utf16_lossy).collect())
        })();
        // SAFETY: 此呼叫釋放本函式取得的唯一載入參考，函式指標不再使用。
        unsafe { FreeLibrary(module); }
        result
    }

    fn enum_values(&self, key: &str) -> PalResult<Vec<(String, String)>> {
        let handle = match open_key(key) {
            Ok(handle) => handle,
            Err(code) if is_missing(code) => return Ok(Vec::new()),
            Err(code) => return Err(windows_win32_error(code)),
        };
        let mut rows = Vec::new();
        let mut index = 0u32;
        loop {
            match enum_value(handle.0, index)? {
                Some((name, REG_SZ, data)) => {
                    if let Some(value) = decode_registry_string(&data) {
                        rows.push((name, value));
                    }
                    index = index.saturating_add(1);
                }
                Some(_) => index = index.saturating_add(1),
                None => break,
            }
        }
        Ok(rows)
    }

    fn enum_subkeys(&self, key: &str) -> PalResult<Vec<String>> {
        let handle = match open_key(key) {
            Ok(handle) => handle,
            Err(code) if is_missing(code) => return Ok(Vec::new()),
            Err(code) => return Err(windows_win32_error(code)),
        };
        let mut names = Vec::new();
        let mut index = 0u32;
        loop {
            let mut name = vec![0u16; MAX_VALUE_NAME];
            let mut name_len = name.len() as u32;
            // SAFETY: handle 已開啟；名稱緩衝區與長度都是有效的可寫儲存空間。
            let result = unsafe {
                RegEnumKeyExW(
                    handle.0,
                    index,
                    name.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            match result {
                ERROR_NO_MORE_ITEMS => break,
                ERROR_MORE_DATA => return Err(windows_win32_error(result)),
                0 => {
                    name.truncate(name_len as usize);
                    names.push(String::from_utf16_lossy(&name));
                    index = index.saturating_add(1);
                }
                code => return Err(windows_win32_error(code)),
            }
        }
        Ok(names)
    }

    fn query_string(&self, key: &str, name: &str) -> PalResult<Option<String>> {
        let handle = match open_key(key) {
            Ok(handle) => handle,
            Err(code) if is_missing(code) => return Ok(None),
            Err(code) => return Err(windows_win32_error(code)),
        };
        let name_wide = wide_null(name);
        let mut value_type = 0u32;
        let mut byte_len = 0u32;
        // SAFETY: 值名稱以 NUL 結尾；data 為 null 時只查詢所需位元組數。
        let result = unsafe {
            RegQueryValueExW(
                handle.0,
                name_wide.as_ptr(),
                std::ptr::null_mut(),
                &mut value_type,
                std::ptr::null_mut(),
                &mut byte_len,
            )
        };
        if is_missing(result) {
            return Ok(None);
        }
        if result != 0 {
            return Err(windows_win32_error(result));
        }
        if value_type != REG_SZ {
            return Ok(None);
        }
        let mut data = vec![0u8; byte_len as usize];
        if byte_len > 0 {
            // SAFETY: data 的大小符合探測呼叫回報的需求。
            let result = unsafe {
                RegQueryValueExW(
                    handle.0,
                    name_wide.as_ptr(),
                    std::ptr::null_mut(),
                    &mut value_type,
                    data.as_mut_ptr(),
                    &mut byte_len,
                )
            };
            if is_missing(result) {
                return Ok(None);
            }
            if result != 0 {
                return Err(windows_win32_error(result));
            }
        }
        Ok(decode_registry_string(&data))
    }

    fn user_path(&self) -> PalResult<Option<UserPathValue>> {
        let handle = match open_user_environment(false) {
            Ok(handle) => handle,
            Err(code) if is_missing(code) => return Ok(None),
            Err(code) => return Err(windows_win32_error(code)),
        };
        let Some((value_type, data)) = query_value(handle.0, "Path")? else {
            return Ok(None);
        };
        if value_type != REG_SZ && value_type != REG_EXPAND_SZ {
            return Err(PalError::plain(
                PalErrorKind::InvalidInput,
                "HKCU\\Environment\\Path 不是 REG_SZ 或 REG_EXPAND_SZ",
            ));
        }
        let Some(value) = decode_registry_string(&data) else {
            return Err(PalError::plain(
                PalErrorKind::InvalidInput,
                "無法解碼 HKCU\\Environment\\Path",
            ));
        };
        Ok(Some(UserPathValue {
            value,
            expandable: value_type == REG_EXPAND_SZ,
        }))
    }

    fn set_user_path(&self, value: Option<&UserPathValue>) -> PalResult<()> {
        let handle = match open_user_environment(true) {
            Ok(handle) => handle,
            Err(code) if is_missing(code) && value.is_none() => return Ok(()),
            Err(code) => return Err(windows_win32_error(code)),
        };
        let name = wide_null("Path");
        let Some(value) = value else {
            // SAFETY: handle 為 HKCU\\Environment 的 KEY_SET_VALUE 控制代碼。
            let result = unsafe { RegDeleteValueW(handle.0, name.as_ptr()) };
            return if is_missing(result) {
                Ok(())
            } else if result == 0 {
                Ok(())
            } else {
                Err(windows_win32_error(result))
            };
        };
        let value_type = if value.expandable { REG_EXPAND_SZ } else { REG_SZ };
        let mut data: Vec<u16> = OsStr::new(&value.value).encode_wide().collect();
        data.push(0);
        // SAFETY: 名稱與 UTF-16 資料都有 NUL 結尾；控制代碼具 KEY_SET_VALUE 權限。
        let result = unsafe {
            RegSetValueExW(
                handle.0,
                name.as_ptr(),
                0,
                value_type,
                data.as_ptr().cast(),
                (data.len() * std::mem::size_of::<u16>()) as u32,
            )
        };
        if result == 0 {
            Ok(())
        } else {
            Err(windows_win32_error(result))
        }
    }

    fn broadcast_environment_change(&self) -> PalResult<()> {
        let environment = wide_null("Environment");
        let user32 = wide_null("user32.dll");
        // SAFETY: 名稱以 NUL 結尾；LOAD_LIBRARY_SEARCH_SYSTEM32 只從 System32 載入。
        let module =
            unsafe { LoadLibraryExW(user32.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            return Err(windows_win32_error(unsafe { GetLastError() }));
        }
        // SAFETY: module 為上面成功載入的 user32；程序名稱以 NUL 結尾。
        let procedure = unsafe { GetProcAddress(module, c"SendMessageTimeoutW".as_ptr().cast()) };
        let Some(procedure) = procedure else {
            let code = unsafe { GetLastError() };
            unsafe { FreeLibrary(module) };
            return Err(windows_win32_error(code));
        };
        // SAFETY: SendMessageTimeoutW 的 ABI 與 SendMessageTimeoutWFn 相同（windows-sys 0.61.2 的宣告）。
        let send_message_timeout: SendMessageTimeoutWFn = unsafe { std::mem::transmute(procedure) };
        let mut result = 0usize;
        // SAFETY: HWND_BROADCAST 不解參考目標；字串在呼叫期間有效且以 NUL 結尾。
        let sent = unsafe {
            send_message_timeout(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0,
                environment.as_ptr() as isize,
                SMTO_ABORTIFHUNG | SMTO_BLOCK,
                5_000,
                &mut result,
            )
        };
        // 失敗時先取錯誤碼，再釋放模組，避免 FreeLibrary 覆寫 last error。
        let code = if sent != 0 { 0 } else { unsafe { GetLastError() } };
        // SAFETY: module 由本函式載入，呼叫已完成，之後不再使用函式指標。
        unsafe { FreeLibrary(module) };
        if sent != 0 {
            Ok(())
        } else {
            Err(if code == 0 {
                PalError::plain(
                    PalErrorKind::TimedOut,
                    "WM_SETTINGCHANGE Environment 廣播逾時",
                )
            } else {
                windows_win32_error(code)
            })
        }
    }
}

struct RegistryHandle(HKEY);

impl Drop for RegistryHandle {
    fn drop(&mut self) {
        // SAFETY: 此包裝器擁有 RegOpenKeyExW 回傳的控制代碼。
        unsafe { RegCloseKey(self.0) };
    }
}

fn open_key(key: &str) -> Result<RegistryHandle, u32> {
    let Some(relative) = strip_hklm(key) else {
        return Err(ERROR_INVALID_PARAMETER);
    };
    let relative = wide_null(relative);
    let mut handle = std::ptr::null_mut();
    // SAFETY: 路徑以 NUL 結尾，handle 是有效的輸出位置。
    let result = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            relative.as_ptr(),
            0,
            KEY_READ,
            &mut handle,
        )
    };
    if result == 0 {
        Ok(RegistryHandle(handle))
    } else {
        Err(result)
    }
}

fn open_user_environment(write: bool) -> Result<RegistryHandle, u32> {
    let relative = wide_null("Environment");
    // 測試只把本執行緒的使用者環境路徑導向拋棄式 HKCU 子鍵，正式版不編入。
    #[cfg(test)]
    let relative = coverage_hkcu::ENVIRONMENT.with(|path| {
        path.borrow().as_deref().map(wide_null).unwrap_or(relative)
    });
    let mut handle = std::ptr::null_mut();
    if write {
        let mut disposition = 0u32;
        // SAFETY: 路徑以 NUL 結尾，輸出控制代碼與 disposition 皆有效。
        let result = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                relative.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                std::ptr::null(),
                &mut handle,
                &mut disposition,
            )
        };
        if result == 0 {
            Ok(RegistryHandle(handle))
        } else {
            Err(result)
        }
    } else {
        // SAFETY: 路徑以 NUL 結尾，handle 是有效的輸出位置。
        let result = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                relative.as_ptr(),
                0,
                KEY_READ,
                &mut handle,
            )
        };
        if result == 0 {
            Ok(RegistryHandle(handle))
        } else {
            Err(result)
        }
    }
}

fn query_value(handle: HKEY, name: &str) -> PalResult<Option<(u32, Vec<u8>)>> {
    let name_wide = wide_null(name);
    let mut value_type = 0u32;
    let mut byte_len = 0u32;
    // SAFETY: 值名稱以 NUL 結尾；data 為 null 時只查詢所需位元組數。
    let result = unsafe {
        RegQueryValueExW(
            handle,
            name_wide.as_ptr(),
            std::ptr::null_mut(),
            &mut value_type,
            std::ptr::null_mut(),
            &mut byte_len,
        )
    };
    if is_missing(result) {
        return Ok(None);
    }
    if result != 0 {
        return Err(windows_win32_error(result));
    }
    let mut data = vec![0u8; byte_len as usize];
    if byte_len > 0 {
        // SAFETY: data 的大小符合探測呼叫回報的需求。
        let result = unsafe {
            RegQueryValueExW(
                handle,
                name_wide.as_ptr(),
                std::ptr::null_mut(),
                &mut value_type,
                data.as_mut_ptr(),
                &mut byte_len,
            )
        };
        if is_missing(result) {
            return Ok(None);
        }
        if result != 0 {
            return Err(windows_win32_error(result));
        }
    }
    data.truncate(byte_len as usize);
    Ok(Some((value_type, data)))
}

fn strip_hklm(key: &str) -> Option<&str> {
    let (hive, relative) = key.split_once('\\')?;
    (hive.eq_ignore_ascii_case("HKLM") || hive.eq_ignore_ascii_case("HKEY_LOCAL_MACHINE"))
        .then_some(relative)
}

fn enum_value(handle: HKEY, index: u32) -> PalResult<Option<(String, u32, Vec<u8>)>> {
    let mut name = vec![0u16; MAX_VALUE_NAME];
    let mut byte_len = 0u32;
    let mut value_type = 0u32;
    let mut name_len = name.len() as u32;
    // SAFETY: data 為 null 時只查詢所需大小；名稱緩衝區與長度可寫入。
    let result = unsafe {
        RegEnumValueW(
            handle,
            index,
            name.as_mut_ptr(),
            &mut name_len,
            std::ptr::null_mut(),
            &mut value_type,
            std::ptr::null_mut(),
            &mut byte_len,
        )
    };
    if result == ERROR_NO_MORE_ITEMS {
        return Ok(None);
    }
    if result != 0 && result != ERROR_MORE_DATA {
        return Err(windows_win32_error(result));
    }

    let mut data = vec![0u8; byte_len as usize];
    loop {
        name_len = name.len() as u32;
        let mut capacity = data.len() as u32;
        // SAFETY: 名稱與資料緩衝區大小符合提供的容量。
        let result = unsafe {
            RegEnumValueW(
                handle,
                index,
                name.as_mut_ptr(),
                &mut name_len,
                std::ptr::null_mut(),
                &mut value_type,
                data.as_mut_ptr(),
                &mut capacity,
            )
        };
        if result == ERROR_MORE_DATA {
            let next = capacity.max((data.len() as u32).saturating_mul(2)).max(2);
            data.resize(next as usize, 0);
            continue;
        }
        if result == ERROR_NO_MORE_ITEMS {
            return Ok(None);
        }
        if result != 0 {
            return Err(windows_win32_error(result));
        }
        name.truncate(name_len as usize);
        data.truncate(capacity as usize);
        return Ok(Some((String::from_utf16_lossy(&name), value_type, data)));
    }
}

fn decode_registry_string(data: &[u8]) -> Option<String> {
    let units: Vec<u16> = data
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .take_while(|unit| *unit != 0)
        .collect();
    Some(String::from_utf16_lossy(&units))
}

fn wide_null(value: &str) -> Vec<u16> {
    OsStr::new(value).encode_wide().chain(Some(0)).collect()
}

fn is_missing(code: u32) -> bool {
    code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND
}

#[cfg(test)]
mod coverage_v053 {
    use super::*;

    #[test]
    fn registry_readonly_missing_hive_validation_and_utf16() {
        assert_eq!(strip_hklm(r"HKLM\SOFTWARE"), Some("SOFTWARE"));
        assert_eq!(strip_hklm(r"hkey_local_machine\SOFTWARE"), Some("SOFTWARE"));
        assert_eq!(strip_hklm(r"HKCU\Environment"), None);
        assert_eq!(strip_hklm("HKLM"), None);
        let registry = WinRegistryView;
        assert_eq!(
            registry.enum_values(r"HKCU\Environment").unwrap_err().kind,
            PalErrorKind::InvalidInput
        );
        let absent = format!(
            r"HKLM\SOFTWARE\serialwrap-test-{}-absent",
            std::process::id()
        );
        assert!(registry.enum_values(&absent).unwrap().is_empty());
        assert!(registry.enum_subkeys(&absent).unwrap().is_empty());
        assert_eq!(registry.query_string(&absent, "none").unwrap(), None);
        assert_eq!(
            decode_registry_string(&[65, 0, 0, 0, 66, 0]),
            Some("A".into())
        );
        assert_eq!(decode_registry_string(&[0, 0xd8]), Some("�".into()));
        assert_eq!(decode_registry_string(&[65]), Some("".into()));
        assert_eq!(wide_null("中"), vec![0x4e2d, 0]);
        for code in [2, 3] {
            assert!(is_missing(code));
        }
        for code in [0, 5, 87] {
            assert!(!is_missing(code));
        }
    }

    #[test]
    fn readonly_system_root_values_subkeys_and_missing_value() {
        let registry = WinRegistryView;
        let key = r"HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        let expected = std::env::var("SYSTEMROOT").unwrap();
        let root = registry.query_string(key, "SystemRoot").unwrap().unwrap();
        assert!(root.eq_ignore_ascii_case(&expected), "SystemRoot={root:?}");
        let rows = registry.enum_values(key).unwrap();
        assert_eq!(
            rows.iter()
                .find(|(name, _)| name == "SystemRoot")
                .map(|(_, value)| value),
            Some(&root)
        );
        let names = registry
            .enum_subkeys(r"HKLM\SOFTWARE\Microsoft\Windows NT")
            .unwrap();
        assert!(names.iter().any(|name| name == "CurrentVersion"));
        assert_eq!(
            registry
                .query_string(key, "serialwrap-test-absent-value")
                .unwrap(),
            None
        );
        let handle = open_key(key).unwrap();
        let (kind, bytes) = query_value(handle.0, "SystemRoot").unwrap().unwrap();
        assert_eq!(kind, REG_SZ);
        assert_eq!(decode_registry_string(&bytes), Some(root));
        assert_eq!(
            query_value(handle.0, "serialwrap-test-absent-value").unwrap(),
            None
        );
        // 無效控制代碼只進行唯讀查詢，驗證錯誤不會被當成缺值。
        assert_eq!(
            query_value(std::ptr::null_mut(), "x").unwrap_err().winerror,
            Some(6)
        );
        assert_eq!(
            enum_value(std::ptr::null_mut(), 0).unwrap_err().winerror,
            Some(6)
        );
    }
}

#[cfg(test)]
#[path = "windows_registry_coverage_tests.rs"]
mod coverage_hkcu;
