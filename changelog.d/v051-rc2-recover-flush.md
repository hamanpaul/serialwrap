---
type: fix
scope: session
---
READY 階段的 `session recover` 完成前暫停佇列派送；Recover 成功時先以 `FLUSHED_BY_RECOVERY` 結束所有已受理的排隊命令，避免競態送出 q0，並保留錯誤、過期及停機路徑原有的收斂行為。
