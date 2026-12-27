---
type: perf
scope: memory
---
背景 capture 結案後，請現有落地檔執行緒於工作清空時歸還 glibc 碎片空頁，沿用每秒至多一次的整理間隔，不新增執行緒或資料工作。
