---
type: fix
scope: session
---
console 一直印 log 時的自動重探，若在送出前一刻才出現 bootloader 提示（例如 `=> `），不再送出 Enter，session 直接回報 `BOOTLOADER_STUCK`。先前這個 Enter 可能讓 bootloader 重複執行上一個命令。
