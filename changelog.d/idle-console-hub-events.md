---
type: perf
scope: console
---
console hub 無待送事件時移除 200 ms 閒置輪詢，保留每 3 秒 peer 掃描、RX 前緣立即交付與尾端 50 ms 合併期限。
