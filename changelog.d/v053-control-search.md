---
type: perf
scope: proto
---
文字清理共用標準庫字元搜尋，連續純文字直接略過；保留 CR 正規化順序、Unicode 退格、不完整 ANSI 序列及所有輸出位元組，不增加 CLI 相依或放寬 cfg 邊界。
