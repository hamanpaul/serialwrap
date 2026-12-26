> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-5741574-1 | Low | 依裁決不處理 | 3 | J13 結案，沿用舊期限可能多醒一次的裁決。 |
| V053-5741574-2 | Low | 依裁決不處理 | 3 | J13 結案，保留空表的保底 DEBUG 記錄。 |
| V053-5741574-3 | Low | 依裁決不處理 | 3 | J13 結案，取代與取消案例沿用原判準。 |
| V053-5741574-4 | Low | 依裁決不處理 | 3 | J13 結案，保留原案例的 50 ms 起算點。 |
| V053-43a1987-1 | Medium | 已修 `c695b6f1e` | 0 | 先等 listener 可讀，再配置連線通知。資源耗盡與 backlog 保留案例通過。 |
| V053-43a1987-2 | Medium | 已修 `c695b6f1e` | 0 | 已 bind 的 listener 在通知建立失敗時關閉。本輪差異未碰啟動收尾。 |
| V053-43a1987-3 | Medium | 已修 `c695b6f1e` | 0 | 裸 Windows stream 的有界讀取守衛通過。 |
| V053-43a1987-4 | Medium | 已修 `d1650ce0d` | 0 | 原生 accept 與 read 的期限守衛通過。 |
| V053-43a1987-5 | Medium | 已修 `69af693b5` | 0 | 正式有限時等待分支的停止退避案例通過。 |
| V053-43a1987-6 | Low | 依裁決不處理 | 2 | J13 結案，保留包含收尾的 50 ms 判準。 |
| V053-99651e4-1 | Medium | 已修 `10b4a47e5` | 0 | 空 backlog 保留最後一個 fd 的隔離子程序案例通過。 |
| V053-99651e4-2 | Medium | 已修 `10b4a47e5` | 0 | 正式入口維持先 bind endpoint、再建停止通知的順序。 |
| V053-99651e4-3 | Low | 已修 `10b4a47e5` | 0 | TCP 測試沿用 OS 配埠時建立的 listener，RPC 測試檔通過。 |
| V053-bab90d6-1 | Medium | 已修 `69af693b5` | 0 | 本輪改由掛載後重算集合覆蓋原空窗。父目錄掛載前子目錄已建立的受控案例通過。 |
| V053-bab90d6-2 | Medium | 已修 `69af693b5` | 0 | 固定斷鏈的目標單獨建立與移除，均收到 Delta。 |
| V053-bab90d6-3 | Medium | 已修 `69af693b5` | 0 | 手動開埠失敗後恢復名稱期限並通知 watcher 的案例通過。 |
| V053-bab90d6-4 | Medium | 已修 `69af693b5` | 0 | panic 送出 `ScanFailed`，已過期的維護期限不會造成連續重掃。 |
| V053-bab90d6-5 | Medium | 已修 `69af693b5` | 0 | manager 忙碌時，stop 能中斷 watcher 的期限查詢。 |
| V053-bab90d6-6 | Medium | 已修 `69af693b5` | 0 | 隊首屏障到期能喚醒已停放的信箱，兩支 J9 整合案例通過。 |
| V053-0aad23e-1 | Medium | 已修 `50ba4b6e4` | 0 | 監看用的相對父目錄經 `canonicalize` 解析。相對目錄新增裝置案例通過。 |
| V053-0aad23e-2 | Medium | 已修 `50ba4b6e4` | 0 | 目錄連結後接 `..` 由核心依序解析。只在實際目標目錄建立節點的案例通過。 |
| V053-0aad23e-3 | Medium | 已修 `50ba4b6e4` | 0 | 事件已取消名稱過濾。同目錄別名存在時，新增無關裝置名仍能喚醒 watcher。 |
| V053-0aad23e-4 | Medium | 已修 `50ba4b6e4` | 0 | 原反例實跑通過。2.8 秒掃描失敗後選取剩餘 200 ms，3.0 秒再失敗時退避一秒。另有檔案事件插入的順序見 B-2。 |
| V053-0aad23e-5 | Medium | 已修 `50ba4b6e4` | 0 | 正式等待與 settle 等待共用 `head_drain_expiry()`。第二個屏障先到期時仍可靜止，第一個到期後按 FIFO 取出。 |

## B 新發現

1. **J14～J16：有一個測試沙箱會漏掃的目錄替換情境。** 既有插拔、斷鏈、父子掛載競態、快速事件與五次連掃上限均通過。B-1 的沙箱只使用一般目錄，更高層祖先換名後，watcher 可以一直監看舊目錄樹。未發現持續變動造成無等待的忙迴圈。
2. **J17：原反例已修，事件合併仍會延後既有期限。J18：通過。** B-2 可將剩餘 10 ms 的維護等待換成完整 50 ms。J18 的正式與測試路徑都只取隊首，兩種模式的案例均通過。[信箱等待入口](crates/sw-core/src/mailbox.rs:827)、[共用隊首判斷](crates/sw-core/src/mailbox.rs:1015)

逐筆 `git show` 核對 `3411c6c08`、`50ba4b6e4`，區間無 merge。第一筆加入七支回歸，第二筆修改實作、測試與 changelog。區間沒有修改 Python 測試、契約、L1 鎖或效能門檻。結束時為 detached `50ba4b6e4`，工作樹乾淨。以下為 Codex 的唯讀審查；指定的 OpenAI、Anthropic pi API 分別回覆額度用盡與餘額不足，本輪未取得指定 API 簽核。

下表 `L` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，`C` 為 `cargo test --locked --features test-fakes`。Cargo 使用指定的 `CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-idle-target`。

| 實際定向測試命令 | 最後結果行 |
|---|---|
| `L C -p sw-pal --lib device_watcher::idle_tests` | `test result: ok. 13 passed; 0 failed; 0 ignored; 0 measured; 93 filtered out; finished in 0.12s` |
| `L C -p sw-core --lib mailbox::idle_deadline_tests` | `test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 148 filtered out; finished in 0.20s` |
| `L C -p sw-pal --lib j10_child_created_before_parent_watch_is_armed` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 105 filtered out; finished in 0.00s` |
| `L env PYTHONDONTWRITEBYTECODE=1 python3 -m pytest -q -p no:cacheprovider tests/test_changelog_fragments.py` | `1 passed in 0.22s` |
| `L C -p sw-core --test i420_yaml_target_authority j11_` | `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 78 filtered out; finished in 0.03s` |
| `L C -p sw-core --test v053_idle_waits j9_` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 20 filtered out; finished in 0.10s` |
| `L C -p sw-daemon --test v053_rpc_waits` | `test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s` |

**B-1、B-2 是靜態反例。** 另備的兩支候選測試以 stdin 提供，`light-slot python3 -B -` 回 `125`，要求改走 heavy-slot。改用 `timeout 180 heavy-slot serialwrap-v053 nice -n 10 python3 -B -` 後排隊逾時，回 `124`，未進入編譯或執行。上表的通過數只包含實際執行的既有測試。

**V053-50ba4b6-1 [Medium] `inotify.rs:103` — 沙箱整層換名後，新樹內的裝置可等到 30 秒保底才出現。** 令掃描根為 `sandbox/dev/serial/by-id`，初始存在且為空。候選掛上 `serial` 和 `by-id`。初掃停放後，把 `dev` 改名為 `dev.old`，在原位置重建 `dev/serial/by-id/dut`。被搬的是兩個 watch 的祖先，兩個受監看的目錄自身都沒換名；新建事件則全部發生在新樹。此時直接掃描會列出 `dut`，watcher 卻沒有事件可觸發 `refresh()`。起點會逐層掛上存在的祖先，現有換名案例只搬直接受監看的 `serial`。修法是把掃描根能被替換的祖先也加入去重後的目錄集合，保留 J14 的全名稱事件及 J16 的有界重掃。回歸應在 watcher 已停放後搬動 `dev`，固定假時鐘並要求收到新增 Delta。[目錄集合](crates/sw-pal/src/device_watcher/inotify.rs:64)、[只取最近祖先](crates/sw-pal/src/device_watcher/inotify.rs:103)、[既有換名案例](crates/sw-pal/src/device_watcher/idle_tests.rs:153)

**V053-50ba4b6-2 [Medium] `device_watcher.rs:79` — 檔案事件可把已知的 H3 期限延後。** 假設 2.8 秒掃描失敗，manager 回報 3.0 秒期限。到 2.990 秒，監看目錄出現一筆無關名稱的 `IN_ATTRIB`。事件分支離開原本剩 10 ms 的等待，下一輪重新睡滿 50 ms，期間只接受 stop。因此即使執行緒準時獲得排程，也要到約 3.040 秒才會掃描及結算 H3。現有 J17 測試從失敗直接推進到期限，沒有插入檔案事件。修法是保留絕對維護期限，事件合併等待取該期限與合併截止時間的較早者，並讓時鐘與維護通知可中斷等待、重算期限。回歸應驗證剩餘 10 ms 時收到檔案事件，3.0 秒仍可結算。[合併等待](crates/sw-pal/src/device_watcher.rs:75)、[事件分支](crates/sw-pal/src/device_watcher.rs:142)、[H3 判定](crates/sw-core/src/session_manager.rs:3148)

**V053-50ba4b6-3 [Low] `inotify.rs:101` — 恰好 40 個連結時，最後目標的父目錄未加入集合。** 例如 `by-id/dut` 經掃描根外的一串固定連結，第 40 個指向既有 `nodes/` 下尚未建立的 `tty`。第 40 次迴圈讀得 `nodes/tty` 後立即結束；若 `nodes` 沒有其他監看來源，日後只建立 `tty` 便要等保底。這需要刻意構造連結鏈，依 J19 列 Low。修法是以 40 限制 `read_link` 的次數，最後一次展開後仍登記所得目標的最近既存父目錄。[連結走訪上限](crates/sw-pal/src/device_watcher/inotify.rs:101)

**V053-50ba4b6-4 [Low] `06-slice21-daemon-core.md:5150` — 分支計畫仍記載祖先事件依名稱過濾。** 照該段文字判讀，受監看父目錄內無關檔案的屬性變動應被忽略；候選的 J14 測試明確要求收到通知，且已通過。將該段更新為「依目錄收取全部指定事件，掃描後重算集合，最多連掃五次」，並記載合併間隔。[分支計畫](docs/rust-refactor/plans/06-slice21-daemon-core.md:5150)、[對應測試](crates/sw-pal/src/device_watcher/idle_tests.rs:339)

喚醒數已核對實作者的 10 秒原始紀錄。0 session 只有量測執行緒醒 1 次，合計 **0.100 次／秒**。1 session 加 4 條閒置連線時，量測執行緒 1 次、console 50 次、session 13 次、RX reader 50 次，其餘各 0 次，合計 **11.400 次／秒**。兩種情境的 watcher 與 inotify 都是 0 次。本輪未重新量測。[逐執行緒原始紀錄](/tmp/sw.9w481m/idle.log:34)

## 既有碼待辦（不計入結論）

- `m4_stop_with_running_handler_aborts_and_worker_exits` 歸屬待裁決。候選曾回報 `aborted: 2, unreaped: ["o.a", "o.b"]`，重新編譯後同一案例通過。起點完整紀錄未重現這個失敗，不能據此認定為既有缺陷。[候選失敗](/tmp/sw.9w481m/crates-final.log:4025)、[候選重跑](/tmp/sw.9w481m/candidate-refresh.log:199)
- 起點已出現 `idle_probe_reserves_slot_before_tx`、`m4_worker_spawn_failure_emits_fire_failed_and_releases_slot`、`m4_nine_simultaneous_events_cap_at_eight_workers` 三個失敗。後兩支在起點與候選的 `unreaped` 內容也有差異，紀錄只能證明同名案例在起點已紅。[起點 idle probe](/tmp/sw.9w481m/core-baseline-full.log:3072)、[起點 M4](/tmp/sw.9w481m/core-baseline-full.log:3994)、[候選 M4](/tmp/sw.9w481m/crates-final.log:4031)

## 對裁決的異議（不計入結論）

無。

結論：需修正