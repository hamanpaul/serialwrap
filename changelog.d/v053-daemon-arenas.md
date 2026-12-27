---
type: perf
scope: daemon
---

Linux glibc daemon 在建立工作執行緒前將 arena 上限設為兩個，讓工作執行緒共用 arena。維持 glibc、執行緒 stack 大小及所有佇列容量；配置器數量回歸測試已通過，匿名記憶體節省量與 CPU 守門仍待正式量測確認。
