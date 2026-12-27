---
type: fix
scope: session
---

修正 0.5.3 候選凍結前記下的既有缺陷。只影響 Rust daemon；錯誤碼與 RPC 欄位不變。

- **改綁存檔失敗後可以馬上手動接上**：`session bind` 寫 `state.json` 失敗（例如磁碟滿）時，session 停在 DETACHED；裝置明明在線，接著下 `session attach` 卻回 `DEVICE_NOT_FOUND`、`session recover` 回 `SESSION_NOT_READY`，要拔插才接得回來。現在以裝置清單判斷是否在線，照目前路徑開一次。改綁的目標是同一塊板的另一個路徑時也一樣，`device attach` 不再回 `DEVICE_NOT_PRESENT`。裝置真的不在線時照舊回 `DEVICE_NOT_FOUND`；沒有下任何指令時照舊不自動接回。
