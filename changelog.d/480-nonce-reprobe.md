---
type: fix
scope: session
---
READY 探測送出後連回顯都沒有（板子還在開機、shell 尚未可用）時，session 會停在 `ATTACHED` 並回報 `READY_NONCE_TIMEOUT`，以前即使板子之後開完機也不會自動恢復，要手動 `session attach` 或 `recover`（issue 480）。現在這種情況跟「有回顯、沒有執行結果」一樣，RX 靜默滿 3 秒後自動重探，退避 2～15 秒、最多 10 次，用完後照舊停手。代價：沒有 shell 的裝置最多會多收到 10 次探測。`DETACHED` 的 `READY_NONCE_TIMEOUT` 不變，Python 0.4.x 不變。
