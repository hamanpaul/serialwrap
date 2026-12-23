//! issue 171：session 狀態與閘門的記錄視圖（只讀，不改動 core 狀態）。
//!
//! actor 在 INFO 啟用時於每次分派前後各取一次視圖，差異交給 `daemon_log` 轉成 `session_state`／`session_gate`／
//! `reprobe_scheduled` 記錄；未啟用時完全不取（L7）。

use super::SessionCore;
use crate::daemon_log::{self, SessionLogView};
use crate::Mono;

impl SessionCore {
    /// 目前可記錄的狀態（`now` 用於 quiet／開機證據等待是否仍有效）。
    pub(crate) fn log_view(&self, now: Mono) -> SessionLogView {
        SessionLogView {
            state: self.state.as_str(),
            quiet: self.quiet.quiet_active(now),
            boot_evidence: self.quiet.boot_evidence_wait_active(now),
            reconfirm: self.quiet.pending,
            bootloader: self.last_error.as_deref() == Some("BOOTLOADER_STUCK"),
            reprobe_at: self.reprobe.next_reprobe_at,
            reprobe_attempts: self.reprobe.attempts,
        }
    }

    /// 寫出 `before`→`after` 的差異記錄（`event` 為觸發的 mailbox 事件名稱；原因只取 last_error 代碼）。
    pub(crate) fn log_view_changes(
        &self,
        before: &SessionLogView,
        after: &SessionLogView,
        event: &str,
        now: Mono,
    ) {
        daemon_log::log_session_changes(
            &self.profile.com,
            &self.sid,
            before,
            after,
            event,
            self.last_error.as_deref(),
            now,
        );
    }
}
