---
type: fix
scope: stop
---

停止失敗時附加行程狀態、核心等待位置與 SIGKILL 證據；doctor 區分 D state 且有 pending SIGKILL 的殘留與一般多開。讀取失敗明確降級，殭屍或途中消失視為已停止；既有停止步驟、逾時與結束碼不變。補上 RX STALL、停止卡住與 WSL USB/IP 復原界線及未實測限制，不宣稱 userspace 能根治核心等待（issue 228）。
