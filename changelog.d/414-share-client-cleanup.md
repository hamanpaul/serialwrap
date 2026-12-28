---
type: fix
scope: share
---
- 修正 `serialwrap connect <代號> --close` 在 bench 記憶（`benches.state.json`）寫不進去時，已先刪掉辨識代號的目錄，之後無法補清：現在先確認記憶已清除才刪除；失敗時立即回 `SHARE_CLEANUP_PENDING` 並說明哪裡寫不進去，恢復後再執行同一個命令即可。清到一半的代號也能用同一個命令清完（issue 414）。
- 重貼同一個連線碼而原本的代理剛好結束時，不再回報那個已不能用的代號，也不留下指向它的 bench 記憶（issue 414）。
- `serialwrap connect <代號> --close` 遇到目錄內的記錄讀不到，或寫的是別的代號時，不停止也不刪除任何東西，回 `SHARE_CLEANUP_PENDING` 並指出是哪個檔案（issue 414）。
