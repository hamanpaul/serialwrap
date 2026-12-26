---
type: perf
scope: daemon
---

閒置常駐工作者第一段：`Clock` 提供時鐘變動廣播，假時鐘每次前進都通知等待者；session-manager、reaper、event-matcher 與 ttyMCU 端點改等事件。正式版保留 30 秒診斷保底，測試版完全停用保底；保底發現待處理工作時累計漏喚醒並記 WARNING，不新增 health.status 欄位。matcher 停止條件與等待共用鎖，manager 關閉使用獨立通知。

本段尚未完成 deliverer：其 Pending 解除需要 admission 閘門的事件通知，待編排者核准檔案範圍後承接。hub、UART reader、mailbox、裝置監看及 RPC 仍維持既有等待策略。Windows 共用上述邏輯；ttyMCU 仍依能力旗標不建立端點。
