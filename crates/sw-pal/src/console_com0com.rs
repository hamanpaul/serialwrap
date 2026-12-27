//! OD-01 選配 com0com Serial console（P6 Task 8；07 D-12、SC-29）：console-side 埠以 share mode 0 開啟，
//! 虛擬端 DTR／RTS／baud 變更不轉送 DUT。非 Windows 平台回 `Unsupported`。Task 1 骨架。
//! （與 P4 的 `com0com.rs`（setupc 安裝／移除 helper）不同。）

use crate::console_pty::ConsoleIo;
use crate::traits::{PalResult, PalError, PalErrorKind};

/// 已完成的 OS 寫入結果；不能用於 `try_write` 的佇列滿載回傳值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteDisposition { Progress(usize), DropDisplay, Remove }

/// SC-29／issue 393：沒有前進只是 peer 尚未開啟，真正 I/O 錯誤才撤除 handle。
pub fn classify_write(result: &PalResult<usize>) -> WriteDisposition {
    match result {
        Ok(0) => WriteDisposition::DropDisplay,
        Ok(n) => WriteDisposition::Progress(*n),
        // Win32 的 ERROR_SEM_TIMEOUT／ERROR_TIMEOUT 在通用 errno 對照中不是 TimedOut。
        Err(e) if e.kind == PalErrorKind::TimedOut || matches!(e.winerror, Some(121 | 1460)) => WriteDisposition::DropDisplay,
        Err(_) => WriteDisposition::Remove,
    }
}

/// ERROR_OPERATION_ABORTED 只有因本次逾時而主動取消時才當作 peer 不在。
pub fn write_completion_error(mut error: PalError, cancelled_for_timeout: bool) -> PalError {
    if cancelled_for_timeout && error.winerror == Some(995) {
        error.kind = PalErrorKind::TimedOut;
    }
    error
}

#[cfg(unix)]
pub mod posix;
#[cfg(windows)]
pub mod windows;

/// 開啟 com0com console-side 埠（`ConsoleTransportFactory::open_com0com_console` 的原生實作）。
pub fn open_console_port(port: &str) -> PalResult<Box<dyn ConsoleIo>> {
    #[cfg(unix)]
    {
        posix::open(port)
    }
    #[cfg(windows)]
    {
        windows::open(port)
    }
}
