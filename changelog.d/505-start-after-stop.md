---
type: fix
scope: cli
---
on-demand 模式下執行 `serialwrap daemon stop` 之後立刻 `serialwrap daemon start`，不再因為舊的 daemon 還沒完全結束（尚未釋放單一執行個體鎖）而啟動失敗、讓 daemon 停著沒有回來（issue 505）。現在 `daemon start` 會先等同一個 socket 的舊 daemon 結束再啟動，POSIX 最多等 3 秒、Windows 最多等 5 秒；等到上限舊 daemon 仍在就照舊啟動，若新的 daemon 因此自行結束，會多提示一行說明。`daemon stop` 與 daemon 本身沒有改動。
