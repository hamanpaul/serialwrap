---
type: fix
scope: share
---
- 修正兩個 PowerShell 視窗的 `TEMP` 不同時，`serialwrap share stop` 與免安裝腳本的 `-Stop` 看不到對方的分享，卻回報已停止：分享的工作目錄改放每位使用者固定的位置（設定檔目錄下的 `AppData\Local\serialwrap-share-<使用者 SID>`），不再隨環境變數改變，同一使用者的提權與一般視窗也相同（issue 414）。
- `share stop` 與 `share status` 只有確定沒有分享時才回報成功；位置讀不到時改回 `SHARE_CLEANUP_PENDING` 並指出是哪一處。舊位置（`TEMP` 下）留下的分享仍看得到、停得掉，處置完之前不能再開一場（issue 414）。
- 舊位置與固定位置其實是同一個目錄（只是名稱不同）時，不再把自己的鎖當成舊版分享而拒絕（issue 414）。
