---
type: fix
scope: command
---
Rust 0.5.1（BC-15，issue 309）將 `command.result_tail` 改為純讀取：命令仍在執行時，即使 RX 靜默超過 `quiet_window_s`，capture 仍維持 active；命令終態後，actor 以 reader 在 WAL append 前發出的單調接收序號快照，區分終態前已接收的 RX 與終態後 RX，並依接收時間計算 quiet window。`quiet_window_s: 0` 時，快照涵蓋的 RX 先收入 capture；快照後的 RX 依 quiet window 到期規則處理。晚 dispatch 的較早 RX 不會把終態時間往回改寫，無人輪詢時 capture 仍會自行收尾。快速完成命令的 capture 保留完整輸出；輪詢不再改變收錄內容或完成時機。
