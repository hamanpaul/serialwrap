---
type: feat
scope: stage3
---
Stage 3 測試工具新增 `python3 -m tools.stage3 bench-dut reset|fingerprint`：重開實機測試板並以板端 boot ID（或 uptime）證明已重開，以及讀取板子的核心與發行版本，供 A/B 比對使用。每塊板都必須指定板號，重開前先向板子核對，不符就一塊都不重開；拒絕正式 daemon 的 socket，每塊板最多送一次重開。不影響產品程式。
