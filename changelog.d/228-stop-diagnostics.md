---
type: fix
scope: stop
---

daemon 停不下來時會說明原因（issue 228）：`daemon stop`、`service stop` 等不到行程結束時，附上行程狀態、卡在核心的哪裡，以及復原步驟。卡在核心等待（狀態 D）時會明講再送 SIGKILL 沒有用。`doctor` 也把這種殘留和「開了多個 daemon」分開說明。

停止的步驟、等待時間與結束碼都不變。這類卡死多半來自 WSL2 的 USB/IP 異常，使用者空間無法根治；文件寫明 `usbipd` 重新連接與 `wsl --shutdown` 的影響，以及哪些還沒有實測。
