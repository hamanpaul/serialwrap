---
type: fix
scope: uart-rx
---
未開始送出 secret 前，保留含未決回顯前綴的遮罩 RX read；失配、完整命中或登入結束時依原接收序號與順序發布安全資料及遮罩前綴。reader 停止時依序發布所有已結算資料至 WAL、RX event、RX 視窗、console 與 capture，分別結算 WAL 與 RX 視窗以完整保留已安全釋出的內容，只省略未決前綴並回報 evidence gap；RX event 無法交付時記錄有界缺口並保留未決前綴容量，飽和時記錄溢位警告後繼續其他出口。登入流程開始送出 secret 後，逐 byte 收到的回顯仍即時以遮罩內容記錄。
