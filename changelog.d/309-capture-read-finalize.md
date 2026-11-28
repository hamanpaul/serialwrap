---
type: fix
scope: command
---
Rust 0.5.1（BC-15，issue 309）將 `command.result_tail` 改為純讀取：命令仍在執行時，即使 RX 靜默超過 `quiet_window_s`，capture 仍維持 active；命令終態後，actor 從命令完成與其後最後一次 RX 的較晚時點起算 quiet window 並統一收尾，無人輪詢時也會完成。快速完成命令的 capture 保留完整輸出；輪詢不再改變收錄內容或完成時機。
