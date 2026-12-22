---
type: fix
scope: stage3
---

T6-2 前置修正：

- **測試用假 DUT 把 CR 當 Enter**：`uart_stdio_bridge` 的 DUT 模型（bridge 情境與 func-test 的 FakeTarget 共用）改為 CR 或 LF 都結束一行，同一次輸入中相鄰的 CR LF 只算一次，與真實板子的 tty 一致。先前只認 LF，human 以 CR 送出的行在假 DUT 上從未執行。
