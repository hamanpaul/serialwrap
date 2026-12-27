---
type: perf
scope: daemon
---
`health.status` 與 CLI `daemon status` 在同一請求內只掃描一次已列舉 daemon 的 fd，保留逐裝置持有者、身分比對、錯誤狀態與每次請求重新掃描的行為。
