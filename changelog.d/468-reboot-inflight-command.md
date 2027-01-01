---
type: fix
scope: command
---
命令執行中板子自己重開時，不再等到命令逾時才恢復（issue 468）。看到開機 banner、之後又看到登入提示或開機完成訊息，就以 `COMMAND_ABORTED_IN_FLIGHT` 結束該命令並立刻再確認 READY；帶 `--expect-reboot` 的命令也不必等滿期限。
