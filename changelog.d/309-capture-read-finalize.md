---
type: fix
scope: command
---
Rust 0.5.1（BC-15，issue 309）將 `command.result_tail` 改為純讀取：命令仍在執行時，即使 RX 靜默超過 `quiet_window_s`，capture 仍維持 active。reader 在同一發布臨界區取得 RX 接收時間與單調接收序號，並寫入對應 WAL 紀錄；actor 先讀取 WAL 序號邊界，再以原子接收序號取得終態快照，不等待 reader 的 WAL 寫入。終態前後依接收序號區分，`last_seq` 使用快照前的 WAL 邊界，或由之後納入的 RX WAL 序號推進，不在快照後另讀全域 WAL 序號。`quiet_window_s: 0` 時，序號不大於快照的 RX 收入 capture；序號大於快照的 RX 直接排除，不依接收時間判斷。非零靜默窗口仍依接收時間計算。晚 dispatch 的較早 RX 不會把終態活動時間往回改寫，無人輪詢時 capture 仍會自行收尾；快速完成輸出保留，輪詢不改變收錄內容或完成時機。
