---
type: change
scope: console
---

Rust daemon 不再無聲刪除離線 console 已收下的 deferred 輸入（BC-28，issue 355，0.5.2 起；Python 0.4.x 不變，照舊無聲刪除）：agent 命令執行期間進入 DeferredBuffer 的 human 輸入，若 console 在 replay 前因斷線、`session.console_detach`、reap 或 prune 離線，到最後一個 CR 或 LF 為止的完整行（line-buffer console 在登入 probe 窗口內的整行亦同）保留至原本的 replay 點，以 `human:<原 client_id>` 送出、保留原 secret 遮罩並照一般 human 回放進入人機仲裁閘門；console 紀錄與 ownership 仍在離線當下移除。結尾殘片（`client_gone_fragment`）、離線 30 秒內未送出（`client_gone_expired`）、BC-02 失效點（沿用其 reason）與連線世代改變（`connection_changed`）一律丟棄（lane 已收下但尚未送出的孤兒回放遇失效點同樣記錄；line-buffer console 的孤兒整行被 line 上限或 arbiter 拒收時記 `line_overflow`／`line_rejected`，human TX backlog 溢位清掉孤兒回放時記 `backlog_overflow`），每次恰寫一筆 WARNING 與一筆不含輸入內容的 `console_input_rejected` WAL META（`items=1`）；lane backlog 延後移除 console 紀錄時仍在實際離線當下切割並起算 30 秒，與回放撤銷放回前端的情形下每段輸入只送出一次或記錄丟棄一次（回放出列後 client 才離線者，失效時照實際 reason 記錄，放回前端時照 O2 切割殘片）；line-buffer 孤兒整行任一來源分段在密碼窗口內收到即整行以 secret 處理；整行交給命令佇列但還沒開始執行時仍算未送出，同樣受 30 秒與失效規則約束（逾時不執行，命令以 `SESSION_BUSY` 結束；失效、沖刷、取消或出列被拒各恰記錄一次）。lease 失效（stash）清除 deferred 時原本只記 WARNING，改照同一規則切割與記錄。沒有孤兒輸入時不排計時器、行為與輸出不變。
