---
type: fix
scope: recovery
issue: 458
---
console 一直印 log 時，agent 命令逾時、Ctrl-C 救援又沒有取得新 prompt，session 不再永遠停在 `ATTACHED`：滿 `max(30 秒, timeout_s)` 就自動重探，同一段最多 3 次。原本要等 console 安靜 3 秒，或手動執行 `session recover`。
