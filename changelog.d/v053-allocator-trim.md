---
type: perf
scope: daemon
---
Linux glibc daemon 不再保留 arena 頂端的預留空頁，由既有 free 路徑歸還完整空頁；維持配置器、存活資料與佇列容量，不新增定時回收工作。

D5 收尾已以 0／32／64／128 KiB 各四輪交錯比較，另補零 top pad 與單 arena；正值候選未同時滿足匿名門檻，維持現行設定。逐輪原始數據、CPU 退路比較與尚未完成的 N11／N12 詳見 `docs/rust-memory-v053.md`。
