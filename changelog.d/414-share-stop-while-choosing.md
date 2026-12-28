---
type: fix
scope: share
---
- `serialwrap share` 不指定 COM 而停在清單等待選擇時，另一個視窗的 `serialwrap share stop` 現在會立即取消它；之前會空等 60 秒後失敗。`share status` 以 `phase` 為 `choosing`、`com` 為 `null` 表示這個階段（issue 414）。
- 在清單按 Ctrl+C 與直接按 Enter 相同：不開啟任何 COM，以結束碼 130 結束（issue 414）。
- 停止舊版啟動的分享時，不再把已開啟的 COM 說成還在等候選擇（issue 414）。
