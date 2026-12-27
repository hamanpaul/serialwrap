---
type: fix
scope: memory
---
修正 capture 索引整理阻塞 reader 與 spool writer 退出漏接整理請求；記憶體探針關檔後才原子發布本次專屬樣本，逾時明確失敗。

Linux glibc daemon 採 mmap 分界 16 KiB、trim threshold 32 KiB、top pad 4 KiB，保留少量 heap 頂端頁供短命令重用，中型暫存避免卡住 arena 中段；顯式歸還仍沿用 spool writer 整理點與 capture 結案，不新增執行緒或閒置喚醒。
