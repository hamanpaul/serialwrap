---
type: fix
scope: uart-rx
---
未開始送出 secret 前，保留含未決回顯前綴的遮罩 RX read；失配、完整命中或登入結束時依原接收序號與順序發布安全資料及遮罩前綴。reader 停止時仍省略未決前綴並回報 evidence gap；登入流程開始送出 secret 後，逐 byte 收到的回顯仍即時以遮罩內容記錄。
