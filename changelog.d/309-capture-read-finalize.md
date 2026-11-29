---
type: fix
scope: command
---
Rust 0.5.1（BC-15，issue 309）將 `command.result_tail` 改為純讀取：命令仍在執行時，即使 RX 靜默超過 `quiet_window_s`，capture 仍維持 active。reader 在同一發布臨界區取得並發布 RX 接收時間、接收序號與 WAL 序號；終態快照使用相同臨界區，依接收序號區分終態前後 RX，並以快照當下的 WAL 邊界設定 `last_seq`。`quiet_window_s: 0` 時，序號不大於快照的 RX 收入 capture；序號大於快照的 RX 直接排除，不依接收時間判斷。非零靜默窗口仍依接收時間計算。晚 dispatch 的較早 RX 不會把終態活動時間往回改寫，無人輪詢時 capture 仍會自行收尾；快速完成輸出保留，輪詢不改變收錄內容或完成時機。
