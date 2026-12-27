---
type: fix
scope: tests
---
補齊先前只在 Linux 執行的 17 項 daemon 生命週期測試（issue 269）：

- 14 項改寫成一般 Windows 測試，由 CI 的 Windows 機器每次實跑，涵蓋目錄不可寫、停止事件、行程終止與重啟、recover 中斷、交接期間不得送出資料等情況。
- 2 項需要真實序列埠，寫成 com0com 能力測試，由 Windows 實機驗證。
- 1 項測的是 Linux 專有的權限機制，在 Windows 不適用；另驗證 Windows 明確回報「不支援」。

另外新增一項：關閉啟動用的終端後，背景 daemon 必須繼續服務（需要真正的桌面視窗，由 Windows 實機驗證）。產品行為不變。
