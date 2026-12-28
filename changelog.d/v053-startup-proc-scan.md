---
type: perf
scope: pal
---

主機行程多時，daemon 啟動到 `session.list` 看見全部 session 為 READY 的時間縮短：約 130 個行程時，4 個 session 由 39.4 降為 24.5 ms（0.5.2 為 38.4），8 個由 88.1 降為 59.3 ms（0.5.2 為 91.6），1 個由 24.1 降為 20.7 ms（0.5.2 為 20.3）。

- 原因：0.5.3 為了省記憶體，把 daemon 的 glibc mmap 分界降為 16 KiB。每次開埠後要掃描 `/proc` 確認沒有別的程式持有同一個 UART，而 `opendir` 每列一個行程的 fd 目錄都要 32 KiB 緩衝，於是每個行程都做一次映射、缺頁與解除；多條開埠執行緒同時掃描時互相等待。行程與 session 越多越明顯；約 130 個行程的主機上，daemon 讓全部 session 進入 READY 的時間，4 個 session 多約 11 ms，1 個 session 多約 3 ms。
- 修正：Linux 的掃描改用 stack 上的固定緩衝列目錄，不再為每個行程映射記憶體。記憶體設定不變；持有者的判定規則、掃描次數與時機、錯誤處理都不變，也沒有縮短任何等待。
- console 持有者掃描（`session.list` 與 console 監看）用同一個方法，一併受惠。
- 量測台：`startup` 在每次計時前先落盤，而且在量測端的檔案都建好之後才做。先前剛建沙箱、刪除上一輪目錄的寫回，會讓 daemon 第一個 fsync 多等約 10 ms，而且取決於上一輪留下多少檔案。
