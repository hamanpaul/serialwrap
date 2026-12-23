---
type: fix
scope: command
---

取消執行中的命令後，命令期限到時照常送逾時救援鍵（issue 418）。0.5.0～0.5.2 的 Rust daemon 在 `command.cancel` 已送出、仍在執行的命令後，期限到不送 Ctrl-C、session 留在 `READY`，佇列中的下一筆命令會被直接送進板子上還在跑的程式（例如寫進 `cat > /etc/x` 的檔案）。Python 0.4.x 沒有這個問題。

- 救援鍵改用自己的 TX 授權，不再沿用已被取消撤銷的命令授權。取消後的結果與沒有取消時相同：救回則留 `READY` 並沖刷佇列，救不回則轉 `ATTACHED`，之後的命令回 `SESSION_NOT_READY`；第一個救援鍵之後才取消，後續的鍵照送；開機靜默窗期間到期仍不送鍵、轉 `ATTACHED`。
- 命令本身尚未送出的部分照舊不送，命令紀錄維持 `canceled`。救援鍵照舊受連線世代、凍結、交接、開機靜默與 WAL 健康狀態的檢查。
- 修正前，取消與救援開始的時間點若交錯，`timeout_recovery_keys: []` 的命令也可能留在 `READY` 並送出下一筆；一併修正。
- `docs/command-completion.md` 新增「取消執行中的命令」一節，列出各取消時點的效果。
