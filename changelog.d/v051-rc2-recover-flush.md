---
type: fix
scope: session
---
READY 階段的 `session recover` 完成前暫停佇列派送；Recover 成功時先以 `FLUSHED_BY_RECOVERY` 結束所有已受理的排隊命令，避免競態送出 q0。若 Recover 失敗且 file.push 已先結束，傳輸期間已排隊的命令仍以 `SESSION_BUSY`、零 TX 結算，傳輸結束後才提交的命令則恢復派送。
