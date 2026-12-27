---
type: fix
scope: sw-core
---
reader 的控制喚醒不再當成讀空，密碼遮罩窗口仍由有效空讀或期限結算；移除 reader 內部狀態推進對自身的重複喚醒，避免干擾排空回條。BC-16 既有窗口與 drain 案例保持原斷言。
