---
type: fix
scope: session
---

`serialwrap session list` 不再無聲少列：某個 session 的執行緒卡住時，仍會列出它並標示 `stale: true`，不再像是板子不見了。等待沒回應的 session 合計最多 3 秒（之前是逐一累加 5 秒），所以 CLI 與 minicom 連線腳本在預設期限內都收得到清單。沒回應的 session 不會被當成可以送命令、可燒錄或可安全更新。
