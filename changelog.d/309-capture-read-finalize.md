---
type: fix
scope: command
---
Rust 0.5.1（BC-15，issue 309）將 `command.result_tail` 改為純讀取：命令仍在執行時，即使 RX 靜默超過 `quiet_window_s`，capture 仍維持 active；命令終態後，actor 依 reader 記錄的 RX 單調接收時間計算 quiet window，且不讓晚 dispatch 的較早 RX 把終態時間往回改寫。`quiet_window_s: 0` 時，終態前已接收的延遲 RX 仍先收入 capture；單調時間值相同時，依終態 WAL 序號區分終態前與終態後資料。截止後才收到的排隊資料不會收入 capture，無人輪詢時也會自行收尾。快速完成命令的 capture 保留完整輸出；輪詢不再改變收錄內容或完成時機。
