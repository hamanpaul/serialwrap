---
type: fix
scope: session
---

Rust `session list` 在 actor 未回應時保留所有已登記的列並標示 `stale`／`actor_unresponsive`，全部查詢共用五秒期限。未回應列不再被當作可燒錄或安全更新的狀態，健康摘要仍計入該 session；正常回覆及 Python 基線不變。
