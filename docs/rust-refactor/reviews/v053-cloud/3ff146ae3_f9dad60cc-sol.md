> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

三個新增回歸在 `f9dad60cc` 均通過，分別驗到並行改綁等待實際退役的 hub、同一 session 綁回 A 時取回固定埠，以及一次 mux 建立失敗後恢復 listener。**本輪仍有一項 Medium 擋放行**：同名裝置改由另一個 session 接手時，新的固定埠等待機制看不到前一個 session 的關閉回條。

下表從前輪完整報告補回節錄開頭缺少的列。已核對所列修正 SHA 均為 HEAD 的祖先。「已修」依原失敗情境判定，實跑範圍列於 B 段。[前輪完整報告](~/b-log/rust-refactor/exec/v053/chain-feat/f-280c/sol-86a1e6cab_3ff146ae3.md)

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-ca8b4ba-1 | High | 依裁決不處理 | 0 | 宣告名稱先出現適用 E3。 |
| V053-ca8b4ba-2 | High | 已修 `87952e26b` | 0 | 異板或名稱有歧義時保留 RELEASED 列。 |
| V053-ca8b4ba-3 | High | 依裁決不處理 | 0 | 明確收回目前 YAML target 適用 E4。 |
| V053-ca8b4ba-4 | Medium | 已修 `87952e26b` | 0 | 啟動時 RELEASED SID 優先於佔位 binding。 |
| V053-ca8b4ba-5 | High | 已修 `87952e26b` | 0 | 單次初掃與啟動失敗告警案例通過。 |
| V053-ace5503-1 | High | 依裁決不處理 | 0 | 名稱到達順序適用 E3。 |
| V053-ace5503-2 | High | 依裁決不處理 | 0 | 明確收回適用 E4。 |
| V053-ace5503-3 | High | 已修 `7943d4002` | 0 | 宣告名稱先到的啟動案例通過。 |
| V053-7943d40-1 | Medium | 已修 `35383d517` | 0 | watcher 等到 YAML actor 完成開埠。 |
| V053-7943d40-2 | Medium | 已修 `35383d517` | 0 | watcher 拒絕 manager 未接受的 delta。 |
| V053-4b3c7eb-1 | High | 已修 `bc1cb6d7c` | 0 | 離線手動 attach 首次開埠使用新 UART 設定。 |
| V053-4b3c7eb-2 | High | 已修 `bc1cb6d7c` | 0 | 已預配的 COM 擋下 reload 新增。 |
| V053-4b3c7eb-3 | High | 已修 `bc1cb6d7c` | 0 | 具名 profile 序列在啟動與 reload 的案例通過。 |
| V053-4b3c7eb-4 | High | 依裁決不處理 | 0 | M1 要求拒絕新增已在線的 target。 |
| V053-4b3c7eb-5 | Medium | 已修 `bc1cb6d7c` | 0 | 離線新增 target 時登記 YAML alias。 |
| V053-4b3c7eb-6 | Medium | 已修 `bc1cb6d7c` | 0 | status 告警採目前 catalog 的 target 數。 |
| V053-4b3c7eb-7 | Medium | 已修 `bc1cb6d7c` | 0 | fallback clear 使用新 template 清單。 |
| V053-4b3c7eb-8 | Medium | 已修 `9a2ff9778`、`255f97fa4` | 0 | 並行 reload 保留後一次內容與 digest。 |
| V053-d305301-1 | High | 已修 `c053581fa` | 0 | 世代重試保留 holder 預查與 force。 |
| V053-d305301-2 | High | 已修 `c053581fa` | 0 | 初掃已在線的裝置擋下新增 target。 |
| V053-d305301-3 | High | 已修 `c053581fa` | 0 | 在線檢查涵蓋別名及實體路徑。 |
| V053-d305301-4 | Medium | 依裁決不處理 | 0 | M4 接受 `alias.list` 短暫只見部分新增列。 |
| V053-d305301-5 | High | 已修 `c053581fa` | 0 | 離線持久化 alias 參與衝突檢查。 |
| V053-d305301-6 | High | 已修 `c053581fa` | 0 | 同名 fallback 命中後依新 template 重建。 |
| V053-c053581-1 | High | 已修 `d7e092e3a` | 0 | reload 與 alias 指派互斥案例通過。 |
| V053-c053581-2 | High | 已修 `d7e092e3a` | 0 | 同名命中保留離線 owner 與自動 alias。 |
| V053-c053581-3 | High | 已修 `d7e092e3a`、`473135af6` | 0 | M8 暫定窗口與 M9 世代重試案例通過。 |
| V053-c053581-4 | Low | 未修 | 11 | 歷史 alias 仍以 `contains_key` 判為占用。 |
| V053-c053581-5 | Low | 未修 | 11 | Rust 區塊註解比對仍停在首個 `*/`。 |
| V053-c053581-6 | Low | 未修 | 11 | 九種欄寬的 help 案仍只比退出碼與 stdout。 |
| V053-d7e092e-1 | High | 已修 `473135af6` | 0 | 暫定窗口在提交、失敗、取消與移除時結束。 |
| V053-d7e092e-2 | High | 已修 `473135af6` | 0 | M9 重試在重物化前處理世代變更。 |
| V053-d7e092e-3 | Low | 已修 `473135af6` | 0 | 指派交握仍由 `WouldBlock` 觸發。 |
| V053-473135a-1 | Low | 未修 | 9 | 正式版與 `test-fakes` 仍分支取得 reload 鎖。 |
| V053-473135a-2 | Low | 未修 | 9 | 取消案仍在 worker 收尾後查 reload。 |
| V053-81c071f-1 | High | 已修 `c0958e31c` | 0 | 改名期間的列仍採登記時的 SID、alias 與順序。 |
| V053-81c071f-2 | Medium | 已修 `c0958e31c` | 0 | COM0 未回應時，CLI 與 POSIX router 均取得清單。 |
| V053-81c071f-3 | Medium | 已修 `c0958e31c` | 0 | 本區間未改 result-tail 的非 owner 分派。 |
| V053-81c071f-4 | Medium | 已修 `c0958e31c` | 0 | stale RELEASED 列保留同板 release 資料。 |
| V053-81c071f-5 | Medium | 已修 `c0958e31c` | 0 | 共用期限仍在 holder 掃描後起算。 |
| V053-c0958e3-1 | Medium | 已修 `d9f1c6da7` | 0 | 兩個暫停 actor 共用期限。 |
| V053-c0958e3-2 | Medium | 已修 `d9f1c6da7` | 0 | 異板或有歧義的名稱不採用 release 資料。 |
| V053-c0958e3-3 | Medium | 已修 `d9f1c6da7` | 0 | 正常與 stale 列的 release 欄位型別一致。 |
| V053-d9f1c6d-1 | Medium | 已修 `bf4ab88d5` | 0 | 並行 CLI／router 案例通過。 |
| V053-bf4ab88-1 | Low | 未修 | 5 | 該案例仍缺兩個 handler 都已進入的交握。 |
| V053-f9780ae-1 | High | 已修 `02f168c0e` | 0 | A→B 後，A socket 結束，B 使用自己的端點。 |
| V053-f9780ae-2 | High | 已修 `02f168c0e` | 0 | 原名 `telnet_listener_ephemeral_per_bridge` 實跑通過。 |
| V053-f9780ae-3 | High | 已修 `02f168c0e` | 0 | 原 client ID 存續與替代 ID 反例均通過。 |
| V053-f9780ae-4 | Medium | 已修 `02f168c0e` | 0 | RELEASED 操作端點與診斷端點各自符合原案例。 |
| V053-f9780ae-5 | Medium | 已修 `02f168c0e` | 0 | doctor 的 RPC 埠解析無本輪差異。 |
| V053-f9780ae-6 | Medium | 已修 `02f168c0e` | 0 | 雙 bind 失敗保留兩個原因，重試後可查到新端點。 |
| V053-f9780ae-7 | Medium | 已修 `02f168c0e` | 0 | 同板 SID 改名期間保留 listener 告警。 |
| V053-606a252-1 | High | 已修 `86a1e6cab` | 0 | B 上線後清單只登記 B 的新 client。 |
| V053-606a252-2 | Medium | 已修 `86a1e6cab` | 0 | P8 的兩種 COM 名稱均找到固定埠。 |
| V053-606a252-3 | Medium | 已修 `86a1e6cab` | 0 | 查詢途中換板時，A 列未混入 B 診斷。 |
| V053-606a252-4 | Medium | 已修 `86a1e6cab` | 0 | 暫停 hub 的兩列清單案例通過。 |
| V053-86a1e6c-1 | High | 已修 `3ff146ae3` | 0 | 舊 hub 已查 critical、尚未讀 RX 時，A socket 仍收不到 B 首批輸出。 |
| V053-86a1e6c-2 | Medium | 已修 `3ff146ae3` | 0 | 單次改綁至離線 B 後可立即重綁 A 埠，停滯案有逾時告警。 |
| V053-86a1e6c-3 | Low | 已修 `3ff146ae3` | 0 | 同板端點換版時清單省略舊診斷。 |
| V053-3ff146a-1 | Medium | 已修 `31ffdf4ca` | 0 | C 請求事前看見 A、實際退役 B 的案例通過，回覆後可重綁 B 埠。 |
| V053-3ff146a-2 | Medium | 已修 `31ffdf4ca` | 0 | 同一 COM 的 A→B→A 在舊 A 期限內關閉後取得原固定埠。跨 session 見 B-1。 |
| V053-3ff146a-3 | Medium | 已修 `31ffdf4ca`、`f9dad60cc` | 0 | 原案例恢復固定端點；thread spawn 失敗會回傳錯誤。缺 hub 期間又改綁的不同情境見 B-2。 |
| V053-3ff146a-4 | Low | 未修 | 1 | DETACHED 操作端點為空時，未換版的 fallback 診斷仍會被省略。 |
| V053-3ff146a-5 | Low | 未修 | 1 | 原 P12 逾時案例仍可能在 bind 已逾時後才取得清單；新增案例補到提前關閉路徑。 |

## B 新發現

1. **P11 資料隔離通過。** 新 hub 各自建立 RX channel、client 表與 listener。開埠工作捕捉當次 hub，UART reader 只取得該 hub 的 tap。定向測試通過舊 A socket 收不到 B 首批標記、B 新連線能收到後續輸出的斷言。B-2 影響新 client 能否留下，未發現新舊板資料互流。[hub 建立](crates/sw-core/src/human_console/hub.rs:398) · [開埠工作](crates/sw-core/src/session_manager.rs:7795) · [reader 的 tap](crates/sw-core/src/session_manager.rs:7453)
2. **P12 同一 session 的關閉等待通過，跨 session 的固定埠接手有缺口。** 已實跑單次離線改綁、舊 hub 停滯逾時、並行 bind 等實際舊 hub，以及同一 COM 的 A→B→A。退役回條保存絕對截止時間，從不同執行緒等待同一回條不會重新起算兩秒。B-1 說明另一個 session 為何會提前退回隨機埠。[回條等待](crates/sw-core/src/session_manager.rs:320) · [建立期限](crates/sw-core/src/session_manager.rs:8606) · [RPC 等待](crates/sw-core/src/session_manager.rs:10304)

**實跑命令與最後一行。** 下表 `$S` 是 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，`$W` 是 `x86_64-pc-windows-gnu`。Cargo 全部使用指定的 `CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-feat-target`，各命令依序執行。區間無新增或修改的 Python 測試檔。

| 命令 | 最後一行結果 |
|---|---|
| `$S cargo test --locked -p sw-daemon --features test-fakes --test console_ports --test windows_console_native` | `test result: ok. 7 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 1.32s`。同命令的 `console_ports` 為 `23 passed; 0 failed; 1 ignored`。 |
| `PYTHONDONTWRITEBYTECODE=1 $S python3 -m pytest -p no:cacheprovider -q tests/test_changelog_fragments.py` | `1 passed in 0.21s` |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test profile_reload --test i435_released_alias_startup` | `test result: ok. 38 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.16s`。同命令的 `i435_released_alias_startup` 為 `18 passed; 0 failed`。 |
| `$S cargo test --locked -p sw-core --features test-fakes --test v053_session_list` | `test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.04s` |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test v053_list_clients` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 10.41s` |
| `$S cargo check --locked --tests --target $W -p sw-core -p sw-daemon` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 6.29s`` |
| `$S cargo check --locked --tests --target $W -p sw-core -p sw-daemon --features test-fakes` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 34.39s`` |

**V053-f9dad60-1 [Medium] `crates/sw-core/src/session_manager.rs:6728` — 同名裝置改由另一個 session 接手，仍會永久沿用隨機埠。**

只設定 `A → 5020`。COM0 正連著 A，COM1 綁著離線的 C。讓 COM0 改綁離線 B，停在已發布新 binding、舊 A hub 尚持有 5020 的時點。此時讓 COM1 改綁仍在線的 A。manager 的衝突檢查已看見 COM0 屬於 B，因此可以接手 A。COM1 開 listener 時只查自己的 `console_retirements`；A 的回條在 COM0，於是 COM1 立即遇到 `AddrInUse` 並發布隨機端點。即使 COM0 在原兩秒內釋放 5020，COM1 之後對同名 A 做 clear 仍會直接沿用隨機端點。依本輪修訂的 P12，預期 COM1 等到舊 listener 釋放後取得 5020。這是靜態反例；現有 A→B→A 測試只用 COM0。[每個 session 各建一份回條表](crates/sw-core/src/session_manager.rs:3054) · [發布新裝置身分](crates/sw-core/src/session_manager.rs:8632) · [跨 session 衝突檢查](crates/sw-core/src/session_manager.rs:10231) · [端點沿用及退回隨機](crates/sw-core/src/session_manager.rs:6723) · [本輪規格](docs/serialwrap-spec.md:1280)

**修法。** RPC 繼續等待自己實際退役的 hub。另將待釋放埠與回條登記在 daemon 共用的資料結構，讓任一 session 在開同一固定埠前都能取出回條，在鎖外等原截止時間。新增雙 session 回歸：確認 COM1 已開始接手才放行 COM0 的舊 hub，斷言 COM1 最終端點為 5020，且未產生 fallback 告警。

**V053-f9dad60-2 [Low] `crates/sw-core/src/session_manager.rs:8604` — 缺少 hub 期間再次改綁，重建的 listener 會拒絕每個新 client。**

A→離線 B 時讓替代 mux 建立失敗一次。資源恢復後，在 B 首次 attach 前改綁 C。actor 在兩次換板時都遞增 `human.close_gen`；executor 只有取到舊 hub 時才更新 `hub_generation`。第二次改綁沒有舊 hub，新 C hub 因而少一代。C 上線後可取得正確固定埠，TCP 甚至可先收到 greeting，但 `ConsoleConnected` 到達 actor 就被判為過期，actor 隨即要求 hub 關線。再次連入仍然如此。現有回歸在 B 上直接恢復，且最後只讀 greeting。此為靜態反例，依 P10 的嚴重度範圍列 Low。[換板遞增 actor 世代](crates/sw-core/src/session_core.rs:5402) · [世代遞增處](crates/sw-core/src/session_core/console.rs:2497) · [重建使用保存值](crates/sw-core/src/session_manager.rs:7779) · [拒收舊世代](crates/sw-core/src/session_core/console.rs:1959) · [greeting 早於通知 actor](crates/sw-core/src/human_console/hub.rs:1131)

**修法。** 由 actor 將實際 `close_gen` 隨換板或全部關閉的效果交給 executor，即使沒有 hub 也更新保存值。重建時用這個值初始化 hub。回歸應在上述兩次換板後確認新 client ID 已列入 C 的清單，並從同一 socket 讀到後續 UART 標記。

**V053-f9dad60-3 [Low] `crates/sw-daemon/tests/console_ports.rs:582` — 新的並行回歸仍可能因 RPC thread 的排程而假綠。**

`at_wait` 在 RPC 選取或等待回條之前送出。如果錯誤實作仍選 A 的已關閉回條，而 RPC thread 送出 `at_wait` 後超過 150 毫秒才再次獲排程，測試會判定 `early.is_none()`、放行 B，最終重綁 B 埠也成功。修正前紀錄確實曾轉紅，但這個交錯仍能錯放。修法是在等待函式回報已選回條的身分，讓測試在 B 尚暫停時核對它正是 B 的回條，再放行 B 並驗證成功回覆與埠重綁；逾時只作失敗保護。[交握與斷言](crates/sw-daemon/tests/console_ports.rs:575) · [RPC 掛鉤與實際等待的順序](crates/sw-core/src/session_manager.rs:10300)

已依序檢查 `7c1f2e836`、`31ffdf4ca`、`f9dad60cc`，區間無 merge。第一筆加入測試與注入點，第二筆修改產品，第三筆讓 `Unsupported` 維持靜默。已核對修正前紀錄分別命中等錯 hub、固定埠改變、缺 hub 無法恢復三個斷言。區間未動凍結鎖，`git diff --check` 通過，最後工作樹乾淨。Windows 原生與實板驗證依 P10 由編排者執行。[並行案紅燈](</tmp/sw.RNx1rI/red-concurrent.log:55>) · [mux 案紅燈](</tmp/sw.RNx1rI/red-mux.log:53>)

**審查入口限制。** 本輪編排紀錄顯示 Fable 未產出結論，pi API 額度耗盡後改由 Codex 訂閱入口執行。本報告未取得指定 pi API 的簽核。[本輪編排紀錄](~/b-log/rust-refactor/exec/v053/chain-feat/f-280c/sol-3ff146ae3_f9dad60cc.log:1)

## 既有碼待辦（不計入結論）

- 起點紀錄可見兩個 `handoff_stop` 失敗，分別缺 `SW_TEST_SERIALWRAP_NO_FAKES` 與 `release-manifest.json`。另有 `issue312_parallel_attach_uses_actor_accepted_password_profile` 在起點第 11 次單跑收到 `SESSION_NOT_FOUND`。本輪核對了失敗紀錄，未重跑整包。[handoff 起點紀錄](</tmp/sw.RNx1rI/baseline-handoff.log:65>) · [issue 312 起點紀錄](</tmp/sw.RNx1rI/baseline-issue312-single-11.log:39>)
- 前輪登記的 com0com 跨裝置映射、四個 RPC schema 失敗與特定 crate 組合的 Windows 匯入失敗，本輪未重驗。上表兩項 Windows 交叉檢查只涵蓋所列 crate 組合。[前輪待辦](~/b-log/rust-refactor/exec/v053/chain-feat/f-280c/sol-86a1e6cab_3ff146ae3.md:122)

## 對裁決的異議（不計入結論）

沿用 L7 的用戶端期限異議。doctor 的 `health.status` 只等 0.5 秒；一般 CLI 即使等 5 秒，若 holder 掃描花 2.25 秒、actor 再用滿後續 3 秒，回覆仍會晚於用戶端期限。[doctor 期限](crates/sw-cli/src/doctor_cmd.rs:88) · [清單期限起算點](crates/sw-core/src/session_manager.rs:9826)

結論：需修正