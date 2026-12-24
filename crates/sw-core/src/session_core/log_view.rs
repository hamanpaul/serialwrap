//! issue 171：session 狀態與閘門的記錄視圖（只讀，不改動 core 狀態）。
//!
//! actor 在 INFO 啟用時保存上次已記錄的視圖，於每次分派前後各比對一次，差異交給 `daemon_log` 轉成
//! `session_state`／`session_gate`／`reprobe_scheduled` 記錄；未啟用時完全不取（L7）。quiet 與開機證據等待只隨
//! 時間到期、沒有自己的事件，因此由下一個事件（最遲為 1 s 的 Tick）在分派前比對時記錄退出。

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

    /// 寫出 `last` 到目前視圖的差異記錄，並把 `last` 更新為目前視圖（`event` 為觸發的 mailbox 事件名稱；
    /// 原因只取 last_error 代碼）。
    pub(crate) fn log_view_changes(&self, last: &mut SessionLogView, event: &str, now: Mono) {
        let after = self.log_view(now);
        daemon_log::log_session_changes(
            &self.profile.com,
            &self.sid,
            last,
            &after,
            event,
            self.last_error.as_deref(),
            now,
        );
        *last = after;
    }
}
