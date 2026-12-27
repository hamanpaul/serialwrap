---
type: fix
scope: session
---

修正 0.5.3 候選凍結前記下的既有缺陷。只影響 Rust daemon；錯誤碼與 RPC 欄位不變。

- **改綁存檔失敗後可以馬上手動接上**：`session bind` 寫 `state.json` 失敗（例如磁碟滿）時，session 停在 DETACHED；裝置明明在線，接著下 `session attach` 卻回 `DEVICE_NOT_FOUND`、`session recover` 回 `SESSION_NOT_READY`，要拔插才接得回來。現在以裝置清單判斷是否在線，照目前路徑開一次。改綁的目標是同一塊板的另一個路徑時也一樣，`device attach` 不再回 `DEVICE_NOT_PRESENT`。裝置真的不在線時照舊回 `DEVICE_NOT_FOUND`；沒有下任何指令時照舊不自動接回。
- **`session clear` 遇到剛完成的釋出時，回應前後一致**：查詢途中 `device release` 剛好完成時，clear 會回 `released:true`，附帶的 session 卻還是釋出之前的 READY。現在附帶的是當下的欄位（RELEASED、釋出者與時間）。板子在 `state.json` 裡另有別的 session 的釋出紀錄、而這個 session 已用 `device attach` 接上時，clear 也不再回 `released:true` 而什麼都不做，會照一般 clear 斷開再接回。
- **已釋出的裝置，不會因為一次失敗的 `device attach` 就變成半釋出**：對已釋出的 session 下 `device attach`，若寫 `state.json` 失敗（例如磁碟滿），接著又遇到 `session bind` 逾時，這段期間下 `session recover`（含 `--force`）、`session clear` 或拔插裝置，session 會離開 RELEASED，釋出者與時間卻還留著，甚至自己重新開埠。現在維持釋出：recover 與 clear 回 `released:true` 並立即回到 RELEASED，拔插不改狀態。
- **釋出紀錄不會被之後的存檔弄丟**：上述寫入失敗後，畫面上仍是 RELEASED，但下一次成功的存檔（例如改 alias）會把這筆紀錄從 `state.json` 拿掉，重啟 daemon 後就會自動接管裝置。現在失敗後會補寫這筆紀錄。
- **`file push`／`file pull` 不再把「還沒有結果」說成目標缺工具**：在 `brcm-template` 這類 prompt 樣式會命中 `>` 的板子上，探測命令的回顯剛好停在 `2>` 時，會立即回 `TARGET_DECODER_MISSING`（pull 是 `TARGET_ENCODER_MISSING`），重試又正常。現在會等到回顯之後的 prompt 才下結論；一直沒有結果時在原本的期限回 `TRANSFER_TIMEOUT`。確定沒有工具時照舊立即回報。
- **`session console-attach` 不再給出打不進也看不到輸出的 console**：daemon 內負責轉送 console 的執行緒建不起來（例如 fd 用盡）或意外結束時，`console-attach` 會回成功並給一個沒有人讀寫的 PTY，minicom 開得起來卻完全沒反應，要重新開埠才好。現在會先重建，不必重新開埠就能使用；仍建不起來時回 `SESSION_NOT_READY`，稍後可以重試。這條執行緒不可用時，Windows 的 TCP console 也改回 `SESSION_NOT_READY`，不再回空的或已關閉的端點；要等下次開埠（例如 `session clear`）才恢復。該執行緒意外結束時，原本的 console 會當成斷線處理，不再留在 `console-list` 裡。
