---
type: fix
scope: uart-rx
---
未開始送出 secret 前，仍未決的回顯前綴不寫入 WAL；登入流程開始送出 secret 後，逐 byte 收到的回顯仍即時以遮罩內容記錄。
