---
type: perf
scope: console
---

判斷 console 有沒有外部程式（minicom 等）開著，改成有事件才掃描（0.5.3 效率計畫 C1）。0.5.0～0.5.2 的 Rust daemon 每次判斷都走訪全機 `/proc/*/fd`（約 600 個行程時一次約 30 ms）：閒置時每個 session 每 3 秒一次，`session.list` 與 `health.status` 又對每個 session 各掃一次。

- **判定不變**：誰持有、有幾個，仍由原本的掃描決定。Linux 以 inotify 監看 daemon 自己建立的 vtty，事件只回答「上次掃描之後有沒有人開過或關過」。沒有事件就沿用上次結果；有事件就當下掃一次，100 ms 後再掃一次才算穩定。掃描期間不持鎖，建立 PTY、移除監看與其他查詢不必等這次掃描。
- **事件不可靠時退回每次都掃**：inotify 建立失敗、佇列溢位、監看被非預期移除、讀取失敗，以及沒有 inotify 的平台。退回與恢復各記一行 WARNING。沒有事件時仍每 600 秒保底掃一次，結果與事件推得的狀態不同時記 WARNING。
- **一次請求只掃一次**：`session.list`、`health.status`（`daemon status`）每次請求的 console 持有者掃描最多一次，所有 session 共用同一份結果；serialwrapd 行程列舉也只做一次（0.5.2 每個 tty 各列舉一次）。
- 錯誤碼、JSON 欄位、WAL 不變。Windows（TCP console、com0com）不受影響。剝符號的 release daemon 比 main dded13da 多 14,520 bytes。

**量測**（2026-12-25 23:01～23:51；release、剝符號；本分支 022e3dc0、main dded13da、0.5.2 三方交錯，逐輪對調先後；依編排者裁決，load ≤ 10 的輪次採計，量測期間 load 5～10、行程數 588～619。倍數為逐輪配對比值的中位數）：

| 項目 | 有效輪 | 本分支 | main dded13da | 0.5.2 | 本分支／main |
|---|---|---|---|---|---|
| 閒置 1 session：CPU（ms／60 s） | 3 | 426 | 1,076 | 1,064 | 0.394 |
| 閒置 1 session：user-space 指令數（／60 s） | 3 | 2,891 萬 | 4.72 億 | 4.21 億 | 0.061 |
| 閒置 8 session：CPU（ms／60 s） | 2 | 856 | 7,445 | 6,169 | 0.115 |
| 閒置 8 session：user-space 指令數（／60 s） | 2 | 6,919 萬 | 37.4 億 | 33.6 億 | 0.019 |
| 閒置喚醒（次／s，1／8 session） | 3／2 | 184.6／396.8 | 184.6／399.6 | 184.6／397.1 | 1.000／0.993 |
| `session.list` p50（ms，1 session） | 4 | 0.256 | 29.9 | 30.3 | 0.009 |
| `session.list` p50／p99（ms，8 session） | 1 | 1.32／1.84 | 249／322 | 238／263 | 0.005／0.006 |
| `session.list` 每次指令數（8 session） | 1 | 191 萬 | 1.86 億 | 1.66 億 | 0.010 |
| 開關 vtty 後第一筆 `session.list`（ms，8 session） | 1 | 31.5 | 244 | 232 | 0.129 |
| `daemon status` p50（ms，1／8 session） | 4／1 | 8.6／10.8 | 48.2／305 | 47.3／323 | 0.180／0.035 |
| 8 session 到 READY（ms） | 4 | 119 | 505 | 497 | 0.237 |
| 守門：1 session 到 READY（ms） | 5 | 80.2 | 84.1 | 76.9 | 0.933（0.874～1.104） |
| 守門：RPC ping p50（µs） | 4 | 134.0 | 134.9 | 132.7 | 0.999（0.944～1.055） |
| 守門：console 回顯 p50（ms） | 4 | 0.656 | 0.653 | 0.672 | 0.998（0.953～1.097） |

- 4 session 的 `session.list` 是在前一版 bdf4a17c 量的（2 輪；穩態查詢路徑與 022e3dc0 相同）：p50／p99 為 0.769／0.977 ms，main 為 123／135 ms，0.5.2 為 119／131 ms。
- 閒置 0、4 session 與 8 session 的 `health.status` p50 本次沒有量。時間類數字在負載下分散，正式數字待發布前的安靜時段重量。
- 量測期間各方 daemon.err 都沒有出現事件開關退回或保底不一致的 WARNING。
