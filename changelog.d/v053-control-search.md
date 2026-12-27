---
type: perf
scope: proto
---
文字清理改以共用 memchr 搜尋控制位元組，連續純文字直接略過；保留 CR 正規化順序、Unicode 退格、不完整 ANSI 序列及所有輸出位元組。
