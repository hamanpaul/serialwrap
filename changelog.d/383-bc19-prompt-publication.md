---
type: fix
scope: tests
---
以固定的 reader 計數／發布順序重現 issue 383 的 bc19 attach／recover 失敗，保留未發布時的失敗回應與零 TX 負對照，並驗證等完整 prompt 發布後能進入 READY 且完成命令。RX 發布等待的保護時間改為 30 秒；同時補齊箭頭輸出、忙碌重探、capture、reader panic 與命令 RX helper 的發布等待。新增的同步掛鉤只在 test-fakes 下存在，產品登入行為不變。
