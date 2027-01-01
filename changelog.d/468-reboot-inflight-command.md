---
type: fix
scope: command
---
命令執行中板子自己重開時，不再等到命令逾時才恢復（issue 468）。確定板子已重開並開完機，就以 `COMMAND_ABORTED_IN_FLIGHT` 結束該命令並再確認 READY；`--expect-reboot` 的命令也不必等滿期限。指定 `--completion-regex` 的命令不受影響。排隊中的命令和命令逾時一樣以 `FLUSHED_BY_RECOVERY` 結束，要自行重送。人在命令執行期間打的字改為等確認結束才送出，避免確認用的 Enter 執行打到一半的一行。
