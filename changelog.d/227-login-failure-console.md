---
type: fix
scope: session
---

Rust 0.5.1（BC-20）於核准的初次登入／readiness 錯誤後保留有效 UART bridge 並停在 `ATTACHED`，讓 human console 可經 broker 手動處理；agent 命令維持 `SESSION_NOT_READY` 零 TX，只有原 bridge 上的 nonce 與 prompt 重新驗證成功才進入 `READY`。未知失敗、TX／開埠／UART I/O 故障與拔除仍沿既有停止流程。Python 基線維持不變。

出貨的 `minicom_router.sh` 現在會在 attach 等待失敗後重新查詢 session，以最新狀態輸出 selector、錯誤與重試診斷，並以非零狀態結束；若 session 已是 `ATTACHED`，仍透過 broker 開啟人工 console。

若啟用 `MINICOM_WAIT_READY=1`，attach 等待失敗後會直接以已選 selector 在既有上限內輪詢 READY；短暫缺少 session row 或查詢失敗不會中止輪詢，逾時仍以非零狀態附診斷結束。
