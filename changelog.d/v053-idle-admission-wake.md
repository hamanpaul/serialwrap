---
type: fix
scope: idle
---
SessionActor 在讀取 admission 狀態前訂閱變動，交接撤銷時立即重算被凍結閘門移除的期限，並處理已到期工作。
