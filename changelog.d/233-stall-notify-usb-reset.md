---
type: feat
scope: recovery
---

序列埠卡死（`TRANSPORT_STALL`）時可以主動通知，並新增明確的 USB 重置命令（issue 233）。

- **通知**：Event Engine 多一種規則 `session_event`，可在 `transport_stall`、`transport_recovered` 時執行 handler。同一次卡死只通知一次，重探或重啟 daemon 不會重複，板子恢復送資料後才會再次通知。輸出量很大、規則比對來不及時，會丟棄較舊的輸出行，但不會丟掉這類通知。`serialwrap event test` 可以先預覽規則會不會命中，不會真的執行。
- **重置**：`serialwrap device usb-reset --selector <COM> [--force]`（只支援 Linux）由 CLI 在同一次執行內核對裝置、寫入並等待重新出現，再分別回報裝置與 session 是否恢復。daemon 不會自行重置 USB。
- **保護**：session 忙碌、有人正在使用、同一個 USB 裝置上還有其他序列埠，或另有程式開著該埠時，需要明確加 `--force`。無法確認裝置身分，或回應的不是本機的 `serialwrapd`（例如經隧道連到別台主機）時一律拒絕，`--force` 也不能略過。
- **權限**：沒有寫入權限時不會嘗試提權，會印出完整的 `sudo` 命令供你執行。

已知限制：最後一次核對到寫入之間（毫秒級）換板無法偵測。真實 USB 裝置的重新列舉尚未在實機驗證。
