---
type: perf
scope: daemon
---
Linux glibc daemon 不再保留 arena 頂端的預留空頁，由既有 free 路徑歸還完整空頁；維持配置器、存活資料與佇列容量，不新增定時回收工作。
