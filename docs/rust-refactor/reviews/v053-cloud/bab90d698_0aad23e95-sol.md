> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-5741574-1 | Low | 依裁決不處理 | 3 | J13 結案。移除最後一筆義務後，送達者可能在舊期限醒一次。 |
| V053-5741574-2 | Low | 依裁決不處理 | 3 | J13 結案。空表的保底 DEBUG 記錄沿用原裁決。 |
| V053-5741574-3 | Low | 依裁決不處理 | 3 | J13 結案。取代、取消案例沿用原判準。 |
| V053-5741574-4 | Low | 依裁決不處理 | 3 | J13 結案。原案例的 50 ms 起算點沿用原裁決。 |
| V053-43a1987-1 | Medium | 已修 `c695b6f1e` | 0 | 原生 listener 可讀後才配置連線通知，配置失敗時尚未取走 backlog。 |
| V053-43a1987-2 | Medium | 已修 `c695b6f1e` | 0 | 通知建立失敗會關閉已 bind 的 listener。Linux 啟動失敗與 UDS 清理案例通過。 |
| V053-43a1987-3 | Medium | 已修 `c695b6f1e` | 0 | 裸 Windows `TcpStream` 的有界讀取原始碼守衛通過。 |
| V053-43a1987-4 | Medium | 已修 `d1650ce0d` | 0 | Linux 原生 UDS、TCP 的 accept 與 read 仍核對實際 poll 期限，定向測試通過。 |
| V053-43a1987-5 | Medium | 已修 `69af693b5` | 0 | 測試保留正式 `Some` 分支，把 OS 期限延至一小時，再送真正的 stop。候選通過。實作者只破壞 `wait_timeout_while` 謂詞的突變在停止 guard 轉紅。[測試](crates/sw-daemon/tests/v053_rpc_waits.rs:342)、[突變結果](/tmp/sw.r3tGOC/mutation-stop-timed.log:37) |
| V053-43a1987-6 | Low | 依裁決不處理 | 2 | J13 結案。原生停止案例沿用包含收尾的 50 ms 判準。 |
| V053-99651e4-1 | Medium | 已修 `10b4a47e5` | 0 | 剩一個 fd 時既有連線可讀 WAL，剩零個 fd 時仍可回覆。兩個隔離子程序均通過。 |
| V053-99651e4-2 | Medium | 已修 `10b4a47e5` | 0 | 正式 endpoint 先 bind，再建立停止通知。共用啟動順序與 Linux 失敗收尾均已核對。 |
| V053-99651e4-3 | Low | 已修 `10b4a47e5` | 0 | TCP 案例直接沿用 OS 配埠時建立的 listener，測試通過。 |
| V053-bab90d6-1 | Medium | 已修 `69af693b5` | 0 | 對前輪的絕對路徑案例，現在先掛父目錄才查子目錄。受控競態案例及前輪曾紅的建立、改指、重建綜合案例均通過。 |
| V053-bab90d6-2 | Medium | 已修 `69af693b5` | 0 | 固定連結直接指向缺少的 `nodes/dut` 時，只建立、刪除目標就能收到兩次 Delta。含 `..` 的另一條解析路徑見 B-2。 |
| V053-bab90d6-3 | Medium | 已修 `69af693b5` | 0 | 手動開埠失敗後，先恢復原名稱等待，再送 watcher 通知。跨過期限才讓開埠失敗的測試通過。 |
| V053-bab90d6-4 | Medium | 已修 `69af693b5` | 0 | panic 會送 `ScanFailed`。固定假時鐘下，已過期限不再觸發連續重掃。修法對未到期限的影響見 B-4。 |
| V053-bab90d6-5 | Medium | 已修 `69af693b5` | 0 | watcher 送出期限查詢與等待回覆時都能接受 stop。定向案例確認 watcher 已進入回覆等待，持有 `pump_lock` 期間仍可停止。 |
| V053-bab90d6-6 | Medium | 已修 `69af693b5` | 0 | 隊首屏障到期會直接通知信箱。兩支 J9 屏障案例通過。實作者移除通知後，確認已停放的案例轉紅。[突變結果](/tmp/sw.r3tGOC/mutation-drain-expiry-final.log:35) |

## B 新發現

1. **J10、J11 需修正。** 既有七支 watcher 案例與受控父子目錄競態均通過，但新掛載邏輯仍有三種輸入會把裝置變更拖到 30 秒保底。掃描失敗時也可能錯過 H3 的三秒上限。詳見 B-1～B-4。
2. **J9 的正式隊首屏障已修。** 登入、靜置、lease、停止預算、Tick、無期限等待與兩支屏障案例全數通過。綁定 settle tracker 的測試路徑仍可因第二個屏障先到期而忙迴圈，見 B-5。
3. **J7、J8 通過本輪核對。** 空 backlog 不配置連線通知。資源耗盡時保留請求並退避，stop 可中斷退避。正式 endpoint 先 bind，通知失敗回傳 1 並移除 UDS。Windows 原生時間依 J13 留給編排者。[接受迴圈](crates/sw-daemon/src/framing.rs:535)、[啟動失敗收尾](crates/sw-daemon/src/daemon_main.rs:1725)

已逐筆 `git show` 核對 `c00121b85`、`69af693b5`、`0aad23e95`。區間無 merge，未修改 Python 測試、契約、L1 凍結鎖或效能判準。結束時為 detached `0aad23e95`，工作樹乾淨。以下是 Codex 的唯讀審查與 Linux 實跑結果。指定的 OpenAI 與 Anthropic pi API 本輪分別回覆無剩餘額度與餘額不足，未取得指定 API 簽核。

下表 `L` 代表 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，`C` 代表 `cargo test --locked --features test-fakes`。Cargo 使用指定的 `CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-idle-target`。各命令依序執行。

| 實際命令 | 最後結果行 |
|---|---|
| `timeout 580 L C -p sw-pal --lib device_watcher::idle_tests` | `test result: ok. 7 passed; 0 failed; 0 ignored; 0 measured; 93 filtered out; finished in 0.04s` |
| `L C -p sw-core --test i420_yaml_target_authority j11_` | `test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 78 filtered out; finished in 0.03s` |
| `L C -p sw-core --lib --test v053_idle_waits j9_` | lib：`test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 148 filtered out; finished in 0.00s`。整合測試：`test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 20 filtered out; finished in 0.10s` |
| `L C -p sw-daemon --test v053_rpc_waits` | `test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s` |
| `L C -p sw-daemon --test daemon_process r2_r5_rpc_wake_startup_failure_leaves_no_listener` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 56 filtered out; finished in 0.02s` |
| `L C -p sw-pal --lib j10_child_created_before_parent_watch_is_armed` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 99 filtered out; finished in 0.02s` |
| `L C -p sw-pal --lib rpc_transport` | `test result: ok. 15 passed; 0 failed; 0 ignored; 0 measured; 85 filtered out; finished in 0.00s` |
| `PYTHONDONTWRITEBYTECODE=1 L python3 -m pytest -q -p no:cacheprovider tests/test_changelog_fragments.py` | `1 passed in 0.26s` |

以下五項均為 `69af693b5` 新增路徑的**靜態反例**，本輪沒有取得這五組輸入的執行記錄。

**V053-0aad23e-1 [Medium] `inotify.rs:96` — 相對監看目錄會成功啟動，卻沒有掛上 watch。** 設 `SERIALWRAP_BY_ID_DIR=lab/by-id`，目錄已存在且為空。正式入口保留相對路徑，`posix_scan` 可以讀取它。新迴圈把祖先反轉後，第一項是空路徑，`is_dir()` 為假便 `break`。舊版會逐項保留存在的 `lab` 和 `lab/by-id`。候選初掃後建立 `lab/by-id/dut`，若無其他事件，直到保底才回報。修法是在 watcher 入口以工作目錄為基準，將**監看用**路徑轉為絕對路徑，對外裝置鍵保留原值。回歸案例應從空的相對目錄啟動，在假時鐘不動時驗證新增 Delta。[設定解析](crates/sw-proto/src/runtime_paths.rs:533)、[掛載迴圈](crates/sw-pal/src/device_watcher/inotify.rs:96)

**V053-0aad23e-2 [Medium] `inotify.rs:128` — 先消去 `..` 會監看錯的連結目標。** 例如 `by-id/dut → /lab/hop/../ttyA`，其中 `/lab/hop → /boards/sub`，兩個目錄都已存在。核心解析與 `posix_scan` 會得到 `/boards/ttyA`，候選卻把監看目標化簡為 `/lab/ttyA`。初掃時板子不存在，之後只建立 `/boards/ttyA`，就沒有相關事件喚醒 watcher。修法是按核心順序逐段展開符號連結，展開後才處理其後的 `..`，並保留斷鏈位置的父目錄監看。測試應保持兩個連結固定，只建立、刪除 `/boards/ttyA`。[監看目標化簡](crates/sw-pal/src/device_watcher/inotify.rs:120)、[正式掃描](crates/sw-pal/src/device_source/posix.rs:31)

**V053-0aad23e-3 [Medium] `inotify.rs:110` — 同一目錄的別名會覆寫原本接受全部子項目的監看規則。** 令 `/lab/alias → /lab/by-id`，既有斷鏈 `/lab/by-id/dut → /lab/alias/fixed`。掛載 `/lab/by-id` 與稍後的 `/lab/alias` 會取得同一個 watch descriptor，第二次 `next.insert` 把路徑改成 `/lab/alias`。此時新建 `/lab/by-id/other`，事件名稱 `other` 不符合 `/lab/alias/fixed` 的下一段 `fixed`，原本 by-id 接受所有子項目的規則也已無法命中。預期立即收到新增 Delta，候選可等到保底。修法是按 descriptor 合併所有監看規則，只要其中一條是掃描根目錄，就接受該目錄的所有子項目。回歸應在上述配置新增與 `fixed` 無關的裝置名。[descriptor 登記](crates/sw-pal/src/device_watcher/inotify.rs:110)、[事件過濾](crates/sw-pal/src/device_watcher/inotify.rs:70)

**V053-0aad23e-4 [Medium] `device_watcher.rs:115` — 掃描失敗後，仍在未來的 H3 期限也被忽略。** 例如未知板在 `t=0` 出現，名稱持續變動而未滿一秒穩定期，`t=2.8s` 的事件掃描失敗。manager 處理 `ScanFailed` 後回報 `t=3.0s` 上限，watcher 因 `retry=true` 捨棄它，無後續事件時要等到 `t=3.8s` 才處理。現有測試分別驗到 manager 給出三秒，以及 watcher 遇到已過期值會退避，兩者組合仍會晚 0.8 秒。修法是只抑制失敗當下已過期且未消費的期限，保留未來期限與重試期限的較早者。以假時鐘在 `2.8s` 注入失敗，驗證 `3.0s` 結算且同一時刻不連續重掃。[期限選擇](crates/sw-pal/src/device_watcher.rs:109)、[H3 結算](crates/sw-core/src/session_manager.rs:3148)、[既有 manager 測試](crates/sw-core/tests/i420_yaml_target_authority.rs:2723)

**V053-0aad23e-5 [Medium] `mailbox.rs:1072` — 綁定 settle tracker 時，非隊首屏障的到期通知可造成忙迴圈。** 排入兩個 watermark 均未達的屏障，保持第一個未到期，只讓第二個到期，且沒有其他 lane 訊息。`settle_wait_lanes` 訂閱兩個通知，看到第二個就回傳零等待；外層只檢查及接收第一個。第二個通知始終可讀，下一輪又立即返回，直到第一個屏障或其他事件改變狀態。正式 FIFO 路徑在這個輸入下應停放。修法是讓 settle 的 pending 謂詞、等待通道與外層共用同一個隊首屏障。測試綁定 tracker、固定假時鐘，驗證第二個先到期後仍可靜止，第一個到期後再依序取出兩個。[隊首判斷](crates/sw-core/src/mailbox.rs:730)、[外層訂閱](crates/sw-core/src/mailbox.rs:837)、[測試路徑等待集合](crates/sw-core/src/mailbox.rs:1048)

## 既有碼待辦（不計入結論）

已核對實作者的起點重跑記錄。`bab90d698` 的 `default_cli_update_scope_cannot_bypass_foreign_daemon` 缺少 `SW_TEST_SERIALWRAP_NO_FAKES`，`handoff_then_successor_never_double_held` 缺少 feature CLI 對應的 `release-manifest.json`。兩案都在相關 daemon 啟動前失敗，本輪未重跑整包。[正式 CLI 缺項](/tmp/sw.r3tGOC/baseline-default_cli_update_scope_cannot_bypass_foreign_daemon.log:38)、[manifest 缺項](/tmp/sw.r3tGOC/baseline-handoff_then_successor_never_double_held.log:35)

## 對裁決的異議（不計入結論）

無。

結論：需修正