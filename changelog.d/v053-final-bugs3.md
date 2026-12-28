---
type: fix
scope: session
---

修正 0.5.3 候選凍結前補審找到的缺陷。只影響 Rust daemon；不新增錯誤碼，RPC 欄位不變。

- **同一個 console 打的字不會前後顛倒**：板子大量輸出、daemon 正在合併處理 RX 時，先打的一段字可能排到後打的那一段之後才送到板子。現在照打字的順序送出；開關 console 與輸入的先後也不會對調。
- **大量輸出時，查詢看得到剛收到的內容**：daemon 忙不過來時，板子剛印出的重開機訊息可能還沒處理，`session list` 等查詢就先用舊狀態回覆。現在查詢之前收到的內容會先處理。`last_rx_at` 也改為最後一段 RX 實際到達的時間，不再是處理它的時間，與 `last_rx_age_s` 一致。
- **`file push`／`file pull` 已經做完就不會再回失敗**：檔案已搬到目的路徑，但 prompt 剛好被 kernel log 蓋住，`file push` 會等到期限回 `MOVE_TIMEOUT`；`file pull` 內容收齊也可能回 `TRANSFER_TIMEOUT`；不回顯而且回應較慢的板子會被說成 `TARGET_DECODER_MISSING`。現在每一步的命令不論成敗都會印出自己的結果，daemon 只看這個結果，不再從 prompt 或回顯猜測；板子的 shell 開了 `set -e` 也不會因為傳檔命令失敗而退出。`max_console_line_chars` 的門檻與往返次數不變。
- **正確的檔案不會因為 log 而驗證失敗**：板子印出的 checksum 接在一段沒換行的 kernel log 後面時，原本回 `CHECKSUM_VERIFY_FAILED`，現在讀得到。
- **傳檔命令沒有印出結果時，改為等到期限才回報**：命令被板子截短、shell 不支援該語法，或執行途中被 Ctrl-C 中斷時，原本看到 prompt 就回失敗碼，現在等到該步驟的期限，回 `TRANSFER_TIMEOUT` 或 `MOVE_TIMEOUT`（工具探測看得到 shell 錯誤時仍是 `TRANSFER_PROBE_FAILED`）。`file pull` 收到一半被 `session recover` 中斷時照舊立即回 `PULL_PARSE_FAILED`；`file push` 與驗證 md5 途中被中斷時，則等到該步驟的期限，這段期間這個 session 仍是忙碌。
- **已釋出的板子，重啟並拔插之後仍然受保護**：重啟 daemon 後，已釋出的 session 下 `device attach` 時若寫 `state.json` 失敗，補寫的釋出紀錄會換成另一個裝置路徑；接著把板子拔插，daemon 就可能自己打開還在燒錄中的板子。現在補寫的是原本那筆紀錄。
- **釋出紀錄沒寫成功時，再下一次 `device release` 會真的重寫**：原本直接回成功，`state.json` 裡卻沒有這筆紀錄，重啟後 daemon 會自動接管裝置。現在會重新存檔，仍寫不進去時回報錯誤。
- **資源不足之後，console 輸入會自己恢復**：板子大量輸出、系統又剛好建不起執行緒時，console 之後打的字會一直被丟棄，要重新開埠才好。現在會自動再試。
