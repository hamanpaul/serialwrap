---
type: fix
scope: session
---

修正 YAML target 改 profile 名稱後，舊 RELEASED 列因 by-id、by-path 或實體路徑不同而無法改歸目前 target（issue 435）。沿用首次啟動掃描，只有唯一確認為同板且只有一個合格宣告者時搬移，保持 RELEASED、不自動開埠或送 TX，記既有 WARNING 與 WAL META；明確 device attach 仍可用目前 YAML profile 收回。離線、掃描失敗、無法判斷或名稱歧義時保留舊列，之後上線也不自動搬移。不增加掃描、不引入相依、不改 state.json 格式；Python 0.4.x 不變。
