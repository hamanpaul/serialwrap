---
type: change
scope: command
---

Rust daemon 新增人機仲裁閘門（BC-27（登記中），issue 364，0.5.2 起；Python 0.4.x 不變）：raw owner console 或其回放的 human 行被 UART 接受後、尚未出現批 0 分類器的 prompt 候選前，所有 agent 命令留在佇列（`accepted`、零 TX），human 輸入照常即時送出，human 行結束後依既有排序執行、期限自命令 TX 完成起算；BC-22 的 pending_human 改以同一分類器結清；prompt 後還有未完成尾行的中間候選要等尾行補完才算，DeferredBuffer 回放開啟 human 行時，停在回放之後的命令同樣等待。到 `min(最後一次 human TX + 10 秒, 第一次被擋 + 60 秒)` 仍在途時，命令以 `SESSION_BUSY` 結束並附 `detail={"reason":"human_line_in_flight"}`（`done_at` 為到期時刻），self-test、file.push、file.pull 與 interactive_open 則立即回同樣的忙碌；`contracts/rpc_schema.json` 的 CommandRecord 新增選填 `detail`，並新增 WAL META `command_human_arbitration`（`wal_meta_events.schema.json` catalog revision 12）。已知限制：human 輸出中途的 prompt 樣式行會讓閘門提早打開；分次 type-ahead 在第一個 prompt 候選就打開閘門。
