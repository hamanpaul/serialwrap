---
type: fix
scope: memory
---
修正 capture 索引整理阻塞 reader 與 spool writer 退出漏接整理請求；記憶體探針關檔後才原子發布本次專屬樣本，逾時明確失敗。
