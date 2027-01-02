---
type: fix
scope: setup
---
監管模式是 systemd-system 時，`serialwrap setup --with-sudo` 現在會把 `--with-sudo` 帶進中斷升級的復原流程，撤銷暫停設定、停止與啟動服務不再因為沒有 root 而永遠卡在 `install_recover`（issue 510）。復原失敗且原因是重跑即可時，若安裝日誌牽涉 systemd-system 或 windows-service 而這次沒加 `--with-sudo`，`hint` 會多一句請加上 `--with-sudo` 重跑；`serialwrap doctor` 的 `install_journal` 也會建議執行 `serialwrap setup --with-sudo`。沒加 `--with-sudo` 時行為不變。
