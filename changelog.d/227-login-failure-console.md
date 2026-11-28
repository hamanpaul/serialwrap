---
type: fix
scope: session
---

Rust 0.5.1（BC-20）於核准的初次登入／readiness 錯誤後保留有效 UART bridge 並停在 `ATTACHED`，讓 human console 可經 broker 手動處理；agent 命令維持 `SESSION_NOT_READY` 零 TX，只有原 bridge 上的 nonce 與 prompt 重新驗證成功才進入 `READY`。未知失敗、TX／開埠／UART I/O 故障與拔除仍沿既有停止流程。Python 基線維持不變。
