---
type: change
scope: coverage
---

補測 Windows 平台的環境查詢、子行程、唯讀登錄、WAL、行程掃描、TCP console 與不開埠的串列 I/O 狀態轉換。將等待毫秒換算抽成可提供經過時間的純函式，保持原有取整與上限。POSIX PTY 專用測試依既有能力判斷列為不適用；Unicode 窮舉僅在覆蓋率插樁模式採固定種子與邊界抽樣，一般執行維持窮舉。
