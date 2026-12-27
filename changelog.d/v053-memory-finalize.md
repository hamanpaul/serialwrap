---
type: fix
scope: memory
---
修正 capture 索引整理阻塞 reader 與 spool writer 退出漏接整理請求；記憶體探針關檔後才原子發布本次專屬樣本，逾時明確失敗。

Linux glibc daemon 採 mmap 分界 16 KiB、trim threshold 32 KiB、top pad 4 KiB，保留少量 heap 頂端頁供短命令重用，中型暫存避免卡住 arena 中段；顯式歸還仍沿用 spool writer 整理點與 capture 結案，不新增執行緒或閒置喚醒。

配置器回歸分別核對小配置來自 arena 並歸還頂端頁、中型配置在啟動空洞用完後走 mmap；提高 trim 門檻或略過 mmap 分界設定時，各自的回歸會失敗。
