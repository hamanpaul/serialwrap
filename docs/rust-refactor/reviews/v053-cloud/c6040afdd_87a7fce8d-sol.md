> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 Claude Opus（訂閱，獨立審查 session） 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-ef44eb0-1 | Medium | 已修 `b0830a7fb` | 0 | 本輪在 `spool.rs` 只改函式名與註解，沒有動到斷言或收縮門檻。 |
| V053-ef44eb0-2 | Medium | 已修 `abc2f5fd5` | 0 | 本輪沒有改到讀回釋放路徑（`crates/sw-daemon/src` 零變動）。 |
| V053-ef44eb0-3 | Medium | 已修 `b7d10c8f9` | 0 | 本輪新增的計數檔沿用同樣做法，四組標籤各有 revision 與 SHA-256（`docs/rust-rpc-v053-d7-counts.json`）。 |
| V053-ef44eb0-4 | Low | 依裁決不處理 | 0 | 本輪只改 `docs/rust-memory-v053.md` 第 224 行起的段落，沒有動到這項的原文。 |
| V053-c6040af-1 | Low | 已修 `b9c110cf8` | 0 | 原函式名已恢復。以舊名定向重跑得 `1 passed`，不再是執行零項。 |
| V053-c6040af-2 | Low | 已修 `0cf191816` | 0 | 兩個差值已分句陳述，並標明「索引對匿名頁差額的貢獻未分離量測」（`docs/rust-memory-v053.md:224`）。 |

## B 新發現

### 審查清單逐點作答

**1. P4：沒有發現漏喚醒、忙等、寫入遺失或逾時變長。**
- **讀取：** `ServerStream::read_with_wake` 仍以 `poll` 同時等 socket 與停止通知，再以 `MSG_DONTWAIT` 讀取。停止或到期回 `Interrupted`，由 framing 重查停止旗標（`crates/sw-pal/src/rpc_transport/listener_posix.rs:199`、`posix.rs:54`、`crates/sw-daemon/src/framing.rs:443`）。
- **期限快取：** 新接受的 socket 沒有讀取期限，初值 `None` 正確。之後只在 `set_read_timeout` 成功時才更新（`listener_posix.rs:209`）。
- **trait 轉送：** `RpcServerStream` 唯一有預設實作的方法是 `read_with_wake`，已覆寫，不會退回 100 ms 相容路徑（`crates/sw-pal/src/traits.rs:1141`）。
- **接受連線：** listener 都是非阻塞，拿掉第二次 `poll` 後不會卡住。TCP 多位址時仍依序取第一個有連線者（`listener_posix.rs:253`、`:288`）。
- **寫入：** 寫入迴圈與 100 ms 寫入期限都沒有改變（`framing.rs:205`）。
- **中途做法：** `dcfbe6d93` 的阻塞 `recv` 已由 `bcfb66196` 撤回，`wake.rs`、`test_hooks.rs` 與 Windows 傳輸檔淨差為零。

**2. P2、P3：計數有原始資料支持，但 P2 的 `poll` 次數未達成，待編排者裁決。**

我由 JSON 重算了問答中位數、16 KB 命令合計與背景擷取分布，都與文件相符。

- **`getsockopt` 確實消除，沒有移到別處。** echo 命令每次的連線執行緒，起點為 `recv`、`getsockopt`、`poll`、`send` 各 8 次。本輪只少了 `getsockopt`，其他種類與次數不變，喚醒維持 9.0 次。
- **`poll` 未達「不高於 0.5.2」。**
  - echo 命令的連線執行緒：0.5.2 為 0 次，本輪 8 次。
  - 16 KB 命令的整個行程：0.5.2 為 10.1 次，起點 54.0 次，本輪 53.4 次。
  - 這不是本輪造成的，文件也明寫未達成（`docs/bench-v053.md:215`）。改用阻塞 `recv` 時，每筆多一次切換，往返由 126 µs 變成 142 µs，與 P5 衝突，所以不列為缺陷。
- **P3：** `mixed_main` 單次參考值為起點 157.2 與 165.6、本輪 160.1 ms/min，低於 190。文件沒有把差距說成改善。

**3. P5、P6：沒有發現本輪引入的退步，但擷取記憶體門檻並非每次通過，同樣待裁決。**
- **P5：** 沒有新增執行緒、定時工作或喚醒。命令額外延遲 0.635→0.678 ms，console 回顯 0.573→0.638 ms，各只有一次取樣，無法判定是否變慢。本輪沒有動到 console 路徑，需由正式量測確認。
- **P6 輸出：** `sw-core`、`sw-daemon/src`、WAL 與 mirror 都沒有改動。
- **P6 記憶體：** 0／1／4／8 個 READY session 都通過。背景擷取超過 2,970 KiB 的次數，起點是 11 次中 3 次，本輪是 11 次中 6 次，詳見「既有碼待辦」。

### 實跑紀錄

以下都經 `light-slot` 執行。

| 命令 | 最後一行結果 |
|---|---|
| `cargo test -p sw-pal --features test-fakes --test v053_rpc_syscalls` | `test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s` |
| `cargo test -p sw-daemon --features test-fakes --test v053_rpc_waits` | `test result: ok. 13 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.11s` |
| `cargo test -p sw-pal --lib finished_ten_megabyte_capture_returns_its_unused_index` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 138 filtered out; finished in 0.00s` |
| 紅燈驗證：同一支 `v053_rpc_syscalls`，在工作樹外的匯出副本把 `listener_posix.rs`、`posix.rs` 換回 `c6040afdd` | `test result: FAILED. 3 passed; 2 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.04s` |

- 轉紅的正是兩支 P2 測試：`getsockopt` 為 10 次而非 0，已就緒的接受多出 2 次 `poll`。
- `scripts/rust/check_cfg_boundary.py` 回傳 0。
- 範圍內沒有 merge commit，也沒有新增或修改的 Python 測試檔。
- 起點產品碼 `abc2f5fd5` 與 `c6040afdd` 在 `crates/` 下沒有差異。0.5.2 daemon 的 SHA-256 重算相符；起點、撤回版與交付版的執行檔沒有重算。
- 沒有實跑：三個 crate 的整包測試、Windows 交叉編譯與 Windows 原生測試、正式 bundle 的大小檢查。
- 審查後工作樹乾淨。

### Finding

**V053-87a7fce-1 [Low]** `crates/sw-daemon/tests/v053_rpc_waits.rs:578` — 新測試的 50 ms 判定混入觀測者的排程延遲。
- **情境：** `elapsed` 是主執行緒收到完成事件後才取的。主機忙碌時，連線執行緒準時結束，但主執行緒晚 50 ms 以上才被排到，測試就會誤紅。這與 J4「以被測執行緒自己記下的時刻為準」不符。
- **修法：** 讓 `serve` 的執行緒在 `serve_connection` 返回後立刻取 `Instant::now()`，經 `finished` 通道送回，再與停止時刻相減。50 ms 門檻不變。

**V053-87a7fce-2 [Low]** `docs/bench-v053.md:200` — 等待方式的比較少了 P2 字面寫的做法。
- **問題：** P2 寫「資料已備妥時直接讀寫，只有會阻塞時才等待」。文件比較了 `poll`＋`recv`、阻塞 `recv` 與 `epoll_wait`，沒有「先非阻塞讀，讀不到才 `poll`」。一問一答時它多半省不了 `poll`，還會多一次 `recv`，但裁決者看不出這個做法沒有量過。
- **修法：** 補一句說明這個做法未量測，以及不採用的理由。

## 既有碼待辦（不計入結論）

- **背景擷取的匿名頁門檻 2,970 KiB 在起點就不是每次通過。**
  - **分布：** 起點 11 次有 3 次超過，本輪 11 次有 6 次超過。前輪引用的 2,680 KiB 屬於較低的一群。
  - **同條件比較：** UART 寫入執行緒落在第二個 arena 時，起點為 3,028、3,056 KiB，本輪為 2,968～2,992 KiB。落在主 heap 時，起點為 2,640～2,680 KiB（另有一次 2,912），本輪為 2,620 KiB。相同條件下本輪沒有更高。
  - **判斷：** 各重啟 60 次的分配比例是 34 對 35，也沒有看到本輪改變機率的跡象。本輪樣本偏多仍未完全解釋。
  - **需要處理：** 正式量測可能落在超標的一群，須由編排者裁決做法或門檻。
- **P2 的 `poll` 次數條文需要裁決。** 可選擇接受每次等待一次 `poll` 並修訂條文，或採用阻塞 `recv` 並接受較高的延遲與 CPU。以現有量測，我建議前者。

## 對裁決的異議（不計入結論）

無。

「可放行」只代表沒有未修或新增的 High／Medium；P2 的 `poll` 次數與 P6 的擷取門檻仍未達成，等待裁決。

結論：可放行
