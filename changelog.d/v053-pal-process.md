---
type: change
scope: sw-pal
---
補上 Windows 啟動失敗分類與自行建立的暫停子行程終止測試，核對退出碼及 process、thread、job handle 關閉。
關閉驗證保留原物件的 handle 副本，避免並行測試重用數值造成誤判；失敗路徑也會回收自建 Job 與所有副本。
