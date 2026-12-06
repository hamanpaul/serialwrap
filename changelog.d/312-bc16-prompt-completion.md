---
type: fix
scope: console
---
- BC-16 的密碼 echo 與 prompt 先於 writer 回報時，讓符合 profile 的 prompt 進入內部完成判定窗口；一般輸出行仍遮罩，後續行繼續檢查 prompt，regex 接受的尾隨水平空白也保留於內部窗口。密碼與 echo 在外部輸出仍維持遮罩。
