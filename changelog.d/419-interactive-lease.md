---
type: fix
scope: lease
---

`command.submit` 的 `mode=interactive` 命令不再搶走既有的 interactive lease（issue 419，BC-35，只適用 Rust）。修正前（Python 0.4.x 與 Rust 0.5.2 相同）命令出列時直接以新 lease 取代既有 lease：agent 會把正在打字的 human 或另一個 agent 的 lease 換掉，被換掉的 human 不會還原，Rust 端舊 lease 的索引也留著。Python 基線維持原行為。

- 出列時改與 `session.interactive_open` 共用同一套判斷：既有 agent lease（含同一 owner）或 60 秒內有鍵入的 human lease，命令以 `error`／`SESSION_INTERACTIVE_BUSY` 結束，附 `interactive_session_id`，不送任何 bytes，human 之後打的字照常送到 UART；閒置的 human lease 走 soft preempt，命令結束後還原 human 並回放延後的鍵入；human 行在途時命令留在佇列。可信 human 遇 agent lease 也回 `SESSION_INTERACTIVE_BUSY`，與 line mode 一致。
- 以新 lease 取代舊 lease 時（例如可信 human 換新 id），一併移除舊 id 的索引。
- 併修：命令被取消後，不論以 clear、detach、release、daemon 停止或正常結束收尾，命令登錄表的在途指標都會結算；修正前 `pending` 會多算，最終讓下一批命令提早撞到佇列上限。
- 併修：op 執行緒 panic 時，前景槽釋放、命令以 `error`／`EXCEPTION` 結束（interactive 命令一併關閉自己的 lease）、session 轉 `ATTACHED`，daemon 與其他 session 不受影響；修正前前景槽卡住，之後的命令全部排隊不動。
- op 執行緒 panic 時的警告照實寫結果：停止流程進行中、`FLASHING`、`RELEASED` 時寫「狀態維持」，其他情況才寫轉 `ATTACHED`。
