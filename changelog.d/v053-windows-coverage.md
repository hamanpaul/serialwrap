---
type: change
scope: coverage
---

補測 Windows 平台層不需要開序列埠的部分：環境查詢、子行程、唯讀登錄、行程掃描、WAL 與歸檔碰撞、TCP console、序列 I/O 的狀態轉換與取消、等待時間換算與字碼頁解碼。需要 POSIX 終端的測試在 Windows 上自動略過。Unicode 窮舉只在量測覆蓋率時改為抽樣，一般執行照舊全部跑。產品行為沒有變更。
