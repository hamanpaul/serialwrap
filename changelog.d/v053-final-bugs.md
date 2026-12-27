---
type: fix
scope: session
---

修正 0.5.3 候選凍結前記下的既有缺陷。只影響 Rust daemon；錯誤碼與 RPC 欄位不變。

- **改綁存檔失敗後可以馬上手動接上**：`session bind` 寫 `state.json` 失敗（例如磁碟滿）時，session 停在 DETACHED；裝置明明在線，接著下 `session attach` 卻回 `DEVICE_NOT_FOUND`、`session recover` 回 `SESSION_NOT_READY`，要拔插才接得回來。現在以裝置清單判斷是否在線，照目前路徑開一次。改綁的目標是同一塊板的另一個路徑時也一樣，`device attach` 不再回 `DEVICE_NOT_PRESENT`。裝置真的不在線時照舊回 `DEVICE_NOT_FOUND`；沒有下任何指令時照舊不自動接回。
- **`session clear` 遇到剛完成的釋出時，回應前後一致**：查詢途中 `device release` 剛好完成時，clear 會回 `released:true`，附帶的 session 卻還是釋出之前的 READY。現在附帶的是當下的欄位（RELEASED、釋出者與時間）。板子在 `state.json` 裡另有別的 session 的釋出紀錄、而這個 session 已用 `device attach` 接上時，clear 也不再回 `released:true` 而什麼都不做，會照一般 clear 斷開再接回。
