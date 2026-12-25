---
type: fix
scope: console
---

`device release`／`device attach` 之後，人開著的 minicom 不再失效（issue 329，BC-39，只適用 Rust 的 POSIX PTY console）。以前 release 會關掉所有 console 的 PTY，收回後拿到新的編號；minicom 還開著，但連的路徑已經消失。Python 0.4.x 不變。

- **release 保留開著的 console**：外部程式仍開著的 PTY console 保留，fd、路徑、client id、label、順序都不變，primary 有保留時也不變；剛 attach、仍在 2 秒 grace 內的，或持有者掃描失敗、不知道有沒有人開著的，都視為有人開著。沒人開著的照舊關閉。UART fd 的釋放順序、期限與 `released` 的時點不變，console 讀寫塞住也不會延後交出 UART。Windows 的 TCP console 照舊關閉。
- **回應**：有保留時多一個選填欄位 `retained_consoles`（保留數），`closed_consoles` 只算真的關掉的；沒有保留時不出現該欄位，release 與 attach 的回應與修正前逐位元組相同。
- **RELEASED 期間**：保留的 console 顯示一行說明（誰、原因、收回前輸入不會送出；source 與 reason 清掉控制字元、各以 64 字元為上限）。人打的字（半行、整行、連打，包括 release 前 line editor 裡的半行）一律丟棄，每段記一筆 WARNING 與 `console_input_rejected`（reason=release，BC-28），收回後不補送。
- **收回**：`device attach` 沿用保留的 PTY、不為它們另建 console；release 前 `session list` 的 vtty 有人開著時與 release 前相同。vtty 沒人開著（例如只有 `serialwrap-minicom` 自己 attach 的 console 開著）時，release 照樣把它當成沒人開的關閉，`RELEASED` 期間 `session list` 顯示保留 console 的路徑；收回時另建新的 primary console 並改顯示它，保留的 console 自己的路徑不變，之後不論怎麼離開，READY 的 session 都有可用的 vtty。收回時依最新持有者判定關閉已沒人開著的。hub 先讀完收回前還在 PTY 內的輸入（同樣丟棄並記錄）才開放輸入，並顯示一行已收回。release 前的 `interactive_id` 失效（DF-20 不變），收回後以新 id 把 human 的 raw 操作權交還原本的 console。attach 失敗（外部仍占用、裝置不在）期間仍是 `RELEASED`，console 照樣保留。
- **其他路徑不變**：`RELEASED` 期間人離開 minicom 照一般規則回收，全部離開後再 attach 與以前相同（新建 primary console）；`clear`、`recover`、拔除、停止 daemon、`FLASHING` 的 console 處理不變，`RELEASED` 期間的 `session clear`、拔插不動保留的 console，停止 daemon 時隨行程關閉。
- **`serialwrap-minicom`**：daemon 重啟後 PTY 必然換號。router 發現自己開的 vtty 消失時，只結束自己啟動的 minicom、印出原因，session 可用時自動接上新的 vtty 並印出新路徑；`SERIALWRAP_MINICOM_RECONNECT_TIMEOUT_S`（預設 60 秒）內等不到即以 3 結束並說明。正常退出 minicom、Ctrl-C 與一開始就不存在的路徑不重接，別人的 minicom 不受影響。
- 契約：`contracts/rpc_schema.json` 的 `device.release` 回應新增選填欄位 `retained_consoles`。
