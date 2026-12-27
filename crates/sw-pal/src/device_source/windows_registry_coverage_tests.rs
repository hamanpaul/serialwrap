//! HKCU 拋棄式子鍵測試，不改使用者的 Environment、不廣播系統訊息。
use super::*;
use std::cell::RefCell;
use windows_sys::Win32::System::Registry::{RegDeleteTreeW, REG_BINARY};

thread_local! {
    pub(super) static ENVIRONMENT: RefCell<Option<String>> = const { RefCell::new(None) };
}

struct Sandbox {
    root: String,
}

impl Sandbox {
    fn new() -> Self {
        let seed = tempfile::Builder::new()
            .prefix(&format!("serialwrap-test-{}-", std::process::id()))
            .tempdir()
            .unwrap();
        let root = format!(
            r"Software\{}",
            seed.path().file_name().unwrap().to_str().unwrap()
        );
        let name = wide_null(&root);
        let mut handle = std::ptr::null_mut();
        let mut disposition = 0;
        assert_eq!(
            unsafe {
                RegCreateKeyExW(
                    HKEY_CURRENT_USER,
                    name.as_ptr(),
                    0,
                    std::ptr::null(),
                    REG_OPTION_NON_VOLATILE,
                    KEY_READ | KEY_SET_VALUE,
                    std::ptr::null(),
                    &mut handle,
                    &mut disposition,
                )
            },
            0
        );
        let _owned = RegistryHandle(handle);
        assert_eq!(disposition, 1, "測試根必須是新鍵");
        ENVIRONMENT.with(|path| {
            assert!(path.borrow().is_none());
            *path.borrow_mut() = Some(format!(r"{root}\Environment"));
        });
        Self { root }
    }

    fn set_raw(&self, kind: u32, data: &[u8]) {
        let handle = open_user_environment(true).unwrap();
        let name = wide_null("Path");
        // 安全性：只有本執行緒的拋棄式 HKCU 子鍵；data 的容量與傳入長度相同。
        assert_eq!(
            unsafe {
                RegSetValueExW(
                    handle.0,
                    name.as_ptr(),
                    0,
                    kind,
                    data.as_ptr(),
                    data.len() as u32,
                )
            },
            0
        );
    }

    fn cleanup(&mut self) {
        if self.root.is_empty() {
            return;
        }
        let name = wide_null(&self.root);
        let result = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, name.as_ptr()) };
        assert_eq!(result, 0, "拋棄式登錄樹必須刪除");
        // 再開啟確認消失，不能只相信 cleanup 呼叫成功。
        let mut raw = std::ptr::null_mut();
        assert_eq!(
            unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, name.as_ptr(), 0, KEY_READ, &mut raw) },
            ERROR_FILE_NOT_FOUND
        );
        self.root.clear();
        ENVIRONMENT.with(|path| *path.borrow_mut() = None);
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[test]
fn user_path_roundtrip_types_delete_and_empty_values_use_disposable_hkcu() {
    let mut sandbox = Sandbox::new();
    let registry = WinRegistryView;
    assert_eq!(registry.user_path().unwrap(), None);
    // 缺鍵時的 delete 為 no-op，但仍只在拋棄式根下建立環境子鍵。
    registry.set_user_path(None).unwrap();
    assert_eq!(registry.user_path().unwrap(), None);
    for expandable in [false, true] {
        for value in ["", r"C:\測試 路徑;%TEMP%\bin"] {
            let expected = UserPathValue {
                value: value.into(),
                expandable,
            };
            registry.set_user_path(Some(&expected)).unwrap();
            assert_eq!(registry.user_path().unwrap(), Some(expected));
            let handle = open_user_environment(false).unwrap();
            let (kind, bytes) = query_value(handle.0, "Path").unwrap().unwrap();
            assert_eq!(kind, if expandable { REG_EXPAND_SZ } else { REG_SZ });
            assert_eq!(decode_registry_string(&bytes), Some(value.into()));
            assert_eq!(&bytes[bytes.len() - 2..], &[0, 0]);
        }
    }
    registry.set_user_path(None).unwrap();
    registry.set_user_path(None).unwrap();
    assert_eq!(registry.user_path().unwrap(), None);
    sandbox.cleanup();
}

#[test]
fn raw_registry_values_preserve_bytes_and_reject_wrong_path_type() {
    let mut sandbox = Sandbox::new();
    let registry = WinRegistryView;
    sandbox.set_raw(REG_BINARY, &[1, 2, 0, 255]);
    let handle = open_user_environment(false).unwrap();
    assert_eq!(
        query_value(handle.0, "Path").unwrap(),
        Some((REG_BINARY, vec![1, 2, 0, 255]))
    );
    assert_eq!(query_value(handle.0, "absent").unwrap(), None);
    let row = enum_value(handle.0, 0).unwrap().unwrap();
    assert_eq!(row, ("Path".into(), REG_BINARY, vec![1, 2, 0, 255]));
    assert_eq!(enum_value(handle.0, 1).unwrap(), None);
    let error = registry.user_path().unwrap_err();
    assert_eq!(error.kind, PalErrorKind::InvalidInput);
    assert_eq!(
        error.py_message,
        "HKCU\\Environment\\Path 不是 REG_SZ 或 REG_EXPAND_SZ"
    );
    drop(handle);
    sandbox.set_raw(REG_SZ, &[]);
    assert_eq!(
        registry.user_path().unwrap(),
        Some(UserPathValue {
            value: "".into(),
            expandable: false
        })
    );
    // UTF-16 解碼採替代字元；本測試保留並驗證既有語意。
    sandbox.set_raw(REG_SZ, &[0, 0xd8, 0, 0]);
    assert_eq!(registry.user_path().unwrap().unwrap().value, "�");
    sandbox.cleanup();
}
