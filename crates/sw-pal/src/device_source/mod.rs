//! 裝置來源（arch §4.3，P5-T5）。
//!
//! `posix_scan`（POSIX by-id／by-path 掃描）與 `WindowsDeviceSource`（SERIALCOMM＋藍牙排除＋OD-11 allowlist）為 P5-T5 的實作面；
//! `windows_model` 為 P4 05 已實作的平台無關模型，`windows_registry` 只在 Windows 編譯。
pub mod posix;
#[cfg(unix)]
pub mod usb_posix;
pub mod windows;
pub mod windows_model;
#[cfg(windows)]
pub mod windows_registry;

pub use posix::posix_scan;
pub(crate) use posix::PosixDeviceSource;
pub use windows::WindowsDeviceSource;

/// `/dev/serial/by-id` 實體路徑 → USB busid（`resolve_usb_busid`；P7 Task 0 凍結、Task 6 實作）。
pub trait UsbTopology: Send + Sync {
    fn usb_busid(&self, real_path: &str) -> Option<String>;
    /// PAL 核對的 USB 列舉身分；無法證明時拒絕重置，不以 tty 名稱代替。
    fn usb_identity(&self, _real_path: &str) -> Option<String> { None }
    /// 明確命令才可呼叫；預檢只取得已驗證的 authorized handle，不寫入。
    fn prepare_reset(&self, _real_path: &str) -> Result<Box<dyn UsbReset>, UsbResetError> {
        Err(UsbResetError::unavailable("此平台不支援 USB 重置，或裝置不是可解析的 USB 序列埠"))
    }
}

/// 由 PAL 保存已核對的拓樸與寫入 handle；上層不能提供 sysfs 路徑。
pub trait UsbReset: Send {
    fn busid(&self) -> &str;
    /// 同一 USB 裝置下的序列埠，包含尚未建立 session 的埠。
    fn ports(&self) -> &[String] { &[] }
    fn reset(&mut self) -> Result<(), UsbResetError>;
}
#[derive(Debug)]
pub struct UsbResetError {
    pub code: &'static str,
    pub message: String,
    pub exit_code: i32,
}
impl UsbResetError {
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self { code: "USB_RESET_UNAVAILABLE", message: message.into(), exit_code: 1 }
    }
    pub fn failed(message: impl Into<String>) -> Self {
        Self { code: "USB_RESET_FAILED", message: message.into(), exit_code: 1 }
    }
}

/// 原生 `UsbTopology`（POSIX 讀 sysfs；Windows 回 `None`；Task 6 實作）。
pub struct NativeUsbTopology;

impl UsbTopology for NativeUsbTopology {
    #[cfg(target_os = "linux")]
    fn usb_identity(&self, real_path: &str) -> Option<String> {
        usb_posix::SysfsUsbTopology::default().usb_identity(real_path)
    }
    #[cfg(target_os = "linux")]
    fn prepare_reset(&self, real_path: &str) -> Result<Box<dyn UsbReset>, UsbResetError> {
        usb_posix::SysfsUsbTopology::default().prepare_reset(real_path)
    }

    #[cfg(unix)]
    fn usb_busid(&self, real_path: &str) -> Option<String> {
        usb_posix::SysfsUsbTopology::default().usb_busid(real_path)
    }

    /// Windows：`resolve_usb_busid` 對非 POSIX 恆回 None。
    #[cfg(not(unix))]
    fn usb_busid(&self, _real_path: &str) -> Option<String> {
        None
    }
}
