---
type: fix
scope: session
---
板子輸入列上還有沒按 Enter 的字時，daemon 為確認 READY 送出的 Enter 會等到最後一次送出後 60 秒（issue 483）。以前只保護持有 human lease 的 console，在 com0com、失去 lease 的 console 或用 `interactive-send` 打到一半停下來，約 3 秒就會被執行。板子重開後的恢復流程也一樣處理，並等還在寫入的字先送完，所以輸入列上留著字時，session 最多晚 60 秒才可用；按 Enter、Ctrl-U 或 Ctrl-C 可立刻解除。超過 60 秒仍會送出。
