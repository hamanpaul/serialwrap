---
type: fix
scope: session
---

修正 0.5.3 候選凍結前同類的殘留缺陷。只影響 Rust daemon；錯誤碼與 RPC 欄位不變。

- **`file push`／`file pull` 每一步都等到命令真的做完**：在 `brcm-template` 這類 prompt 樣式會命中 `>`、`#` 的板子上，命令的回顯剛好停在這些字元，或前一筆命令的 prompt 晚到時，傳資料、驗證 md5、改名各步可能提早送下一筆，或把還沒做完說成失敗。現在一律以這筆命令自己的結果、或回顯之後的 prompt 判定。1 MB 推送的送出次數與往返次數不變。成功時速度不變；看不到完整回顯開頭（板子不回顯，或回顯開頭被 log 打斷）而且命令失敗時，會多等最多 1 秒才回報，因為只收到一個 prompt 時無法分辨是遲到的還是這筆的。
- **Windows 的 TCP console 沒有開成時，`session console-attach` 不再回成功**：指定的 port 與退而使用的隨機 port 都綁不到時（例如 port 用盡），原本回 `ok:true` 加空的 `endpoint`。現在回 `SESSION_NOT_READY`；排除原因後重新開埠（例如 `session clear`）即可使用。只有指定的 port 被占用時照舊改用隨機 port，不受影響。
- **`device attach` 收回之後，console 不會一直打不進字**：`device release` 時開著的 minicom 會保留，收回時先丟棄釋出期間打的字才恢復輸入。若負責轉送 console 的執行緒剛好在這時意外結束，或還沒恢復就改綁到另一塊板，之後連新接的 console 打的字也一直被丟棄。現在會照常恢復輸入。
- **釋出紀錄補寫失敗時會告警**：已釋出的裝置 `device attach` 時若寫 `state.json` 失敗，會再補寫一次釋出紀錄。補寫也失敗時原本沒有任何訊息，現在記一筆 WARNING，附 session 與原因。
