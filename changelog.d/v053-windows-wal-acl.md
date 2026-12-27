---
type: fix
scope: wal
---
Windows：WAL 目錄因權限（ACL）無法寫入時，daemon 啟動時就會發現，`health.status` 立即顯示不健康，登入探測不再先送出一個位元組。先前要等第一筆記錄寫入失敗才知道。Linux 行為不變。
