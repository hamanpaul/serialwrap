---
type: fix
scope: command
---
console 一直印 log 時，`background` 命令的 prompt 若和下一行 log 黏在同一行，命令逾時且輸出停在完整行時不再送 Ctrl-C，session 維持 `READY`，可以繼續送命令。先前 session 會停在 `ATTACHED`，直到 console 安靜 3 秒或手動執行 `session recover`。
