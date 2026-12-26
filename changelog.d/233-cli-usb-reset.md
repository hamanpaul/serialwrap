---
type: fix
scope: usb
---

issue 233（SC-43）：daemon 僅通知，移除 USB 重置 RPC 與 actor 預約，重置改由 CLI 在同一次執行內檢查 by-id、拓樸與持有者後寫入；權限不足提示帶相同 endpoint 的 sudo CLI 重試，最多等 15 秒並如實回報 session 是否恢復。通知回條改走立即回饋佇列，重試沿用首次啟停決定，時間欄位 schema 接受既有數字字串。device／event help 改用 Rust-only oracle。實體 USB 與 sudo 尚未驗證（BLOCKED-OWNER），最後核對至寫入間毫秒級換板為已知限制。
