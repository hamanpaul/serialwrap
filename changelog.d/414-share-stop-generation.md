---
type: fix
scope: share
---
- 修正 `serialwrap share stop` 等待上一場分享結束時，可能把之後才開始的另一場當成要停的那一場：丟棄會刪掉下一場的 RX 紀錄，`--keep-log` 會把它當成這一場匯出。停止命令現在只處置它一開始看到的那一場；等到鎖時已經換了一場，就不動新的那一場並說明（issue 414）。
- 分享剛啟動、還認不出是哪一場時執行 `share stop`，不再採認之後才出現的分享：不停止、不處置任何紀錄，回可重試的 `SHARE_CLEANUP_PENDING`。等待期間換成另一場而且它仍在執行時，也不再回報成功（issue 414）。
- 另一個視窗的 `share stop` 正在問 RX 紀錄去留時，`share status` 不再說成正在啟動的分享：能證明那一場已經結束就回 `log_pending` 與 COM，並說明另一個命令正在處置；證明不了是誰在處理時回 `SHARE_CLEANUP_PENDING`，不猜測；查詢期間那個命令已經放開時，改以當下的記錄回答（issue 414）。
