---
type: fix
scope: console
---
在 console 打的字還在等候送出時，不會再因為別人接手而無聲消失或順序顛倒（issue 485、494）。daemon 確認 READY 的幾秒內打的字、或前一段還在寫入時接著打的字，若這時有新的 console 連上或 human lease 被關閉，以前會卡住沒有人送出，或把後打的字先送出；現在輪到送出時照該 console 當下的身分處理，按 Enter 或取回輸入權後繼續打字就整行送出一次，不會插進別人的命令或 agent lease；已離線的人按過 Enter 的字也一樣，等命令或 agent lease 結束才送，結束後不必再等。確認 READY 進行中，`session interactive-open` 一律回可重試的 `SESSION_INTERACTIVE_BUSY`，不再開出會打斷確認的 lease。
