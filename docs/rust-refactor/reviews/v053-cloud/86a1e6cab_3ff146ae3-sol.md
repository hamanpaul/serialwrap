> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

前輪三項 `V053-86a1e6c-*` 的原始失敗情境均已修正，六項既有 Low 仍未修。**本輪有三項新增 Medium 擋放行**：並行改綁可能等錯 hub、連續改綁可能過早退回隨機埠、建立新 hub 的一次性失敗可能讓該 session 持續失去 console。

已從前輪完整報告補回節錄開頭的五項，並核對表中修正 SHA 均為 `3ff146ae3` 的祖先。「已修」指原 finding 的情境，本輪實跑範圍列在 B 段。[前輪完整報告](~/b-log/rust-refactor/exec/v053/chain-feat/f-280b/sol-606a252a7_86a1e6cab.md)

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-ca8b4ba-1 | High | 依裁決不處理 | 0 | 宣告名稱先出現適用 E3。 |
| V053-ca8b4ba-2 | High | 已修 `87952e26b` | 0 | 異板或名稱有歧義時保留原 RELEASED 列，啟動案例通過。 |
| V053-ca8b4ba-3 | High | 依裁決不處理 | 0 | 明確收回目前 YAML target 適用 E4。 |
| V053-ca8b4ba-4 | Medium | 已修 `87952e26b` | 0 | RELEASED SID 優先於佔位 binding，案例通過。 |
| V053-ca8b4ba-5 | High | 已修 `87952e26b` | 0 | 單次初掃及啟動失敗時的告警順序案例通過。 |
| V053-ace5503-1 | High | 依裁決不處理 | 0 | 名稱到達順序適用 E3。 |
| V053-ace5503-2 | High | 依裁決不處理 | 0 | 明確收回適用 E4。 |
| V053-ace5503-3 | High | 已修 `7943d4002` | 0 | 宣告名稱先到的啟動案例通過。 |
| V053-7943d40-1 | Medium | 已修 `35383d517` | 0 | watcher 等到 YAML actor 完成開埠，案例通過。 |
| V053-7943d40-2 | Medium | 已修 `35383d517` | 0 | watcher 拒絕 manager 未接受的 delta，案例通過。 |
| V053-4b3c7eb-1 | High | 已修 `bc1cb6d7c` | 0 | 離線手動 attach 第一次開埠使用新 UART 設定。 |
| V053-4b3c7eb-2 | High | 已修 `bc1cb6d7c` | 0 | 預配 COM 仍會擋下 reload。 |
| V053-4b3c7eb-3 | High | 已修 `bc1cb6d7c` | 0 | 啟動與 reload 的具名 profile 序列案例通過。 |
| V053-4b3c7eb-4 | High | 依裁決不處理 | 0 | M1 要求在線新增 target 時整批拒絕。 |
| V053-4b3c7eb-5 | Medium | 已修 `bc1cb6d7c` | 0 | 新增離線 target 時有登記 YAML alias。 |
| V053-4b3c7eb-6 | Medium | 已修 `bc1cb6d7c` | 0 | status 告警採目前 catalog 的 target 數。 |
| V053-4b3c7eb-7 | Medium | 已修 `bc1cb6d7c` | 0 | fallback clear 使用新 template 清單。 |
| V053-4b3c7eb-8 | Medium | 已修 `9a2ff9778`、`255f97fa4` | 0 | 並行 reload 的世代及內容、digest 一致性案例通過。 |
| V053-d305301-1 | High | 已修 `c053581fa` | 0 | 世代重試保留 holder 預查與 force。 |
| V053-d305301-2 | High | 已修 `c053581fa` | 0 | 初掃已在線的裝置擋下 reload 新增。 |
| V053-d305301-3 | High | 已修 `c053581fa` | 0 | 別名及實體路徑均參與在線檢查。 |
| V053-d305301-4 | Medium | 依裁決不處理 | 0 | M4 核准 `alias.list` 短暫只見部分新增列。 |
| V053-d305301-5 | High | 已修 `c053581fa` | 0 | 離線持久化 alias 參與衝突檢查。 |
| V053-d305301-6 | High | 已修 `c053581fa` | 0 | fallback 同名命中後更新內容與來源。 |
| V053-c053581-1 | High | 已修 `d7e092e3a` | 0 | reload 與 alias 指派的互斥案例通過。 |
| V053-c053581-2 | High | 已修 `d7e092e3a` | 0 | 同名命中保留離線 owner 與自動 alias。 |
| V053-c053581-3 | High | 已修 `d7e092e3a`、`473135af6` | 0 | M8 暫定窗口與 M9 世代重試案例通過。 |
| V053-c053581-4 | Low | 未修 | 10 | `profile_reload_manager.rs:205` 仍以 `contains_key` 判定歷史 alias 已占用。 |
| V053-c053581-5 | Low | 未修 | 10 | `validate.py:105` 的 Rust 區塊註解比對仍停在第一個 `*/`。 |
| V053-c053581-6 | Low | 未修 | 10 | `parser_mgmt.rs:172` 的九種欄寬仍只比退出碼與 stdout。 |
| V053-d7e092e-1 | High | 已修 `473135af6` | 0 | 暫定窗口拒絕 reload，提交、失敗、取消與移除案例通過。 |
| V053-d7e092e-2 | High | 已修 `473135af6` | 0 | M9 重試案例通過，未恢復跨世代撤回與舊 alias 回寫。 |
| V053-d7e092e-3 | Low | 已修 `473135af6` | 0 | 指派交握仍由 `WouldBlock` 觸發。 |
| V053-473135a-1 | Low | 未修 | 8 | `profile_reload_manager.rs:139` 的正式版與 `test-fakes` 仍分支取鎖。 |
| V053-473135a-2 | Low | 未修 | 8 | `profile_reload.rs:1232` 的取消案仍在 worker 收尾後查 reload。 |
| V053-81c071f-1 | High | 已修 `c0958e31c` | 0 | SID、alias 與排序沿用登記快照，改名案例通過。 |
| V053-81c071f-2 | Medium | 已修 `c0958e31c` | 0 | COM0 未回應時，CLI 與 POSIX router 均取得清單。 |
| V053-81c071f-3 | Medium | 已修 `c0958e31c` | 0 | 本輪未改未回應非 owner 的 result-tail 分派。 |
| V053-81c071f-4 | Medium | 已修 `c0958e31c` | 0 | RELEASED actor 未回應時仍保留同板 release 三欄。 |
| V053-81c071f-5 | Medium | 已修 `c0958e31c` | 0 | 共用三秒期限仍從 holder 掃描完成後起算。 |
| V053-c0958e3-1 | Medium | 已修 `d9f1c6da7` | 0 | 兩個暫停 actor 共用期限，案例通過。 |
| V053-c0958e3-2 | Medium | 已修 `d9f1c6da7` | 0 | 同板保留 release 三欄，異板或名稱有歧義時清空。 |
| V053-c0958e3-3 | Medium | 已修 `d9f1c6da7` | 0 | 正常列與 stale 列的 release 欄位型別案例通過。 |
| V053-d9f1c6d-1 | Medium | 已修 `bf4ab88d5` | 0 | 等待期間釋放掛鉤表鎖，並行 CLI／router 案例通過。 |
| V053-bf4ab88-1 | Low | 未修 | 4 | `v053_list_clients.rs:63` 附近仍連續啟動兩個程序，欠缺兩個 handler 均已進入的交握。 |
| V053-f9780ae-1 | High | 已修 `02f168c0e` | 0 | 單次 A→B 完成後，A socket 結束，B 使用自己的端點。 |
| V053-f9780ae-2 | High | 已修 `02f168c0e` | 0 | 凍結測試原名 `telnet_listener_ephemeral_per_bridge` 本輪通過。 |
| V053-f9780ae-3 | High | 已修 `02f168c0e` | 0 | 原 client ID 存續及只有替代 ID 的反例均通過。 |
| V053-f9780ae-4 | Medium | 已修 `02f168c0e` | 0 | RELEASED 的操作端點與保留的診斷端點仍正確區分。 |
| V053-f9780ae-5 | Medium | 已修 `02f168c0e` | 0 | doctor 的 RPC 埠解析程式無本輪差異。 |
| V053-f9780ae-6 | Medium | 已修 `02f168c0e` | 0 | 雙 bind 失敗保留兩個原因，成功重試後重新查詢能看到新端點。 |
| V053-f9780ae-7 | Medium | 已修 `02f168c0e` | 0 | 同板 SID 改名時，原登記列仍取得 listener 告警。 |
| V053-606a252-1 | High | 已修 `86a1e6cab` | 0 | B 上線且尚無新 client 時清單為空，連上後只有新 ID。 |
| V053-606a252-2 | Medium | 已修 `86a1e6cab` | 0 | P8 的兩種名稱在單次改綁時均能找回固定埠。 |
| V053-606a252-3 | Medium | 已修 `86a1e6cab` | 0 | 查詢途中 A 改綁 B，A 列未帶出 B 的診斷。 |
| V053-606a252-4 | Medium | 已修 `86a1e6cab` | 0 | 暫停 hub 的兩列案例通過，清單取診斷時不等 hub。 |
| V053-86a1e6c-1 | High | 已修 `3ff146ae3` | 0 | 固定在舊 hub 查完 critical、尚未取 RX 的時點，B 的首批標記未出現在 A socket。 |
| V053-86a1e6c-2 | Medium | 已修 `3ff146ae3` | 0 | 單次改綁離線 B 成功後，A 埠可立即重綁；舊 hub 停滯時依 P12 逾時並告警一次。 |
| V053-86a1e6c-3 | Low | 已修 `3ff146ae3` | 0 | 同板重試在清單查詢途中成功時，保留新操作端點，省略舊診斷四欄。 |

## B 新發現

1. **P11：TCP client 與 UART RX 隔離通過。** 每次成功建立新 hub 都會新建 RX channel 與 client 表。開埠工作捕捉當次 hub，reader 只取得該 hub 的 tap。定向測試確認 A 收不到 B 的首批輸出，B 的新連線可收到後續輸出。建立新 hub 失敗時的可用性問題見第 3 項。[新建通道](crates/sw-core/src/human_console/hub.rs:398) · [開埠工作取得 hub](crates/sw-core/src/session_manager.rs:7737) · [reader 取得 tap](crates/sw-core/src/session_manager.rs:7409)
2. **P12：單次改綁通過，並行改綁未通過。** 正常路徑在舊 hub 關閉 clients、移除 listener 並退出後收到關閉通知。單次等待有兩秒上限，清單可持續回應。第 1、2 項分別指出等待錯誤的 hub，以及固定埠仍由更早一代 hub 持有的情境。[hub 收尾](crates/sw-core/src/human_console/hub.rs:654) · [關閉通知](crates/sw-core/src/human_console/hub.rs:452) · [RPC 等待](crates/sw-core/src/session_manager.rs:10215)

**實跑命令與最後一行。** 下表 `$S` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，`$W` 為 `x86_64-pc-windows-gnu`。Cargo 均使用指定的 `CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-feat-target`，各命令依序執行。區間無新增或修改的 Python 測試檔，另以專案 `conftest.py` 驗證本輪 changelog fragment。

| 命令 | 最後一行結果 |
|---|---|
| `$S cargo test --locked -p sw-daemon --features test-fakes --test console_ports --test windows_console_native` | `console_ports` 為 `20 passed; 0 failed; 1 ignored`。命令最後一行為 `test result: ok. 7 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 1.26s` |
| `PYTHONDONTWRITEBYTECODE=1 $S python3 -m pytest -p no:cacheprovider -q tests/test_changelog_fragments.py` | `1 passed in 0.21s` |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test profile_reload --test i435_released_alias_startup` | `i435_released_alias_startup` 為 `18 passed; 0 failed`。命令最後一行為 `test result: ok. 38 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.16s` |
| `$S cargo test --locked -p sw-core --features test-fakes --test v053_session_list` | `test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.02s` |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test v053_list_clients` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 10.39s` |
| `$S cargo check --locked --tests --target $W -p sw-core -p sw-daemon` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 3.51s`` |
| `$S cargo check --locked --tests --target $W -p sw-core -p sw-daemon --features test-fakes` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 15.67s`` |

以下新增 finding 均為 `3ff146ae3` 的**靜態反例**。本輪實跑重驗了前輪情境，沒有實跑下列並行順序或資源失敗注入。

**V053-3ff146a-1 [Medium] `crates/sw-core/src/session_manager.rs:10194` — 並行 `session.bind` 可以等到已結束的 A hub，提前回報 B 的埠已可重用。**

讓 COM0 起初綁 A。第一個 RPC 要改綁離線 C，在讀取 `old_hub=A` 後、送出 actor 請求前暫停。第二個 RPC 完成 A→B，B 上線並持有固定埠 5021。此時恢復第一個 RPC，actor 實際執行的是 B→C。只要 B hub 尚未處理 shutdown，第一個 RPC 就會因 A 的 `closed` 早已斷線而立即回成功，沒有逾時 WARNING；此刻重綁 5021 仍可得到 `AddrInUse`。兩筆 RPC 的 admission ticket 可以並存，actor 依序處理請求也無法更新第一筆已取走的快照。[RPC 事前取樣](crates/sw-core/src/session_manager.rs:10193) · [actor 取走實際舊 hub](crates/sw-core/src/session_manager.rs:8539) · [RPC 等待事前取樣的 hub](crates/sw-core/src/session_manager.rs:10217)

**修法：** 在 `PublishBinding` 取走舊 hub 時產生該次改綁專屬的關閉回條，經內部回覆交給原 RPC，在 actor 外等待。回歸應固定上述兩筆 RPC 的交錯，在 B hub 暫停時確認 C 的成功回覆受 B 的回條或兩秒期限控制。

**V053-3ff146a-2 [Medium] `crates/sw-core/src/session_manager.rs:10222` — 短時間 A→B→A 可以讓同名 A 永久沿用隨機埠，即使 5020 在兩秒內就釋放。**

A 在線、固定埠為 5020，B 離線。第一筆 A→B 已落盤，在 RPC thread 等 A hub 關閉時，第二筆 B→A 可以受理。B 的空 hub 很快結束，因此第二筆繼續接上 A。此時最早的 A hub 仍持有 5020，新 A 第一次 bind 便退回隨機埠。即使舊 A 隨即在兩秒內關閉，後續同名 reattach、clear 仍直接沿用這個隨機端點。整個情境只需要一筆固定埠設定，沒有重複配置或外部程序占埠。[落盤後解除 actor 的 pending bind](crates/sw-core/src/session_core.rs:3418) · [等待後對在線裝置送 DeviceOnline](crates/sw-core/src/session_manager.rs:10305) · [固定埠失敗及既有端點沿用](crates/sw-core/src/session_manager.rs:6685)

**修法：** 將尚未釋放的實際埠與關閉回條登記在 session。任何後續開埠工作要綁同一個固定埠時，共用該回條與原兩秒截止時間；若期限內已關閉，就重試固定埠。回歸應暫停最早的 A hub，讓 B→A 開始，再於期限內放行，驗證最終端點仍為 5020。

**V053-3ff146a-3 [Medium] `crates/sw-core/src/session_manager.rs:8541` — 建立替代 hub 只要失敗一次，之後即使資源恢復，該 session 的 console 也無法靠 clear、attach 或再次改綁恢復。**

例如 Windows 建立 mux 的 loopback wake socket 時暫時無法配置 socket。程式已向舊 hub 送 shutdown，再把 `new_mux()` 的錯誤記錄後轉為 `self.hub=None`。後續 UART 可接上，但 `bind_console_listener` 在入口直接返回，設定的固定埠沒有 listener；再改綁也因 `if let Some(old)` 不成立而不會重建。另一路徑若是 OS 拒絕建立 hub thread，現有 `expect` 會在執行改綁效果的 actor thread 上 panic。[替代 hub 的失敗分支](crates/sw-core/src/session_manager.rs:8539) · [無 hub 時跳過 listener](crates/sw-core/src/session_manager.rs:6682) · [Windows wake socket](crates/sw-pal/src/console_mux/windows.rs:35) · [thread 建立](crates/sw-core/src/human_console/hub.rs:447)

**修法：** 將 mux 與 thread 建立失敗都回傳為可處理的錯誤。保存建立新 hub 所需的 actor 狀態，讓下次 attach 能重建缺少的 hub；若選擇拒絕本次改綁，須在提交新 binding 前完成資源準備。回歸應注入一次建立失敗，恢復資源後以同一 session 取得固定端點，並確認 actor 仍可回覆。

**V053-3ff146a-4 [Low] `crates/sw-core/src/session_manager.rs:9810` — 裝置拔除後，未換版的 fallback 診斷也會從清單消失。**

讓 A 因 5020 被占用而取得隨機埠，再拔除 A，保留 YAML session。正常回覆的 `DETACHED` 列會清掉操作用 `console_endpoint`，但同一份 `ConsoleBinding` 仍保有 listener 端點與原因。新比較式因兩個端點不同而省略全部診斷。若無其他問題，doctor 因看不到 `console_port_fallback` 而回報這項檢查正常。修法是以裝置與診斷版本判斷一致性，對操作端點依法為空的狀態保留同版診斷。回歸應核對拔除後正常 `DETACHED` 列的四個診斷欄位。[清除操作端點](crates/sw-core/src/session_core/console.rs:2425) · [拔除後進入 DETACHED](crates/sw-core/src/session_core.rs:9284) · [doctor 判定](crates/sw-cli/src/doctor_cmd.rs:2192)

**V053-3ff146a-5 [Low] `crates/sw-daemon/tests/console_ports.rs:507` — P12 測試沒有證明清單在 bind 仍等待時就已回覆。**

如果清單也被卡住，直到 bind 在兩秒時逾時才返回 B 列，測試仍可從 `result` 讀到已完成的成功回覆、數到一次 WARNING，並通過兩至三秒的總耗時斷言。反過來，正確實作若遇觀察測試的執行緒延遲一秒，也可能被三秒上限判紅。修法是在 bind 確認已進入等待後，以事件確認清單返回時關閉回條及 bind 回覆均尚未完成，再單獨驗證逾時與 WARNING。既有 P9 兩列測試仍有執行並通過。[P12 斷言順序](crates/sw-daemon/tests/console_ports.rs:507)

已依序檢查 `d19e22743`、`feaec08a2`、`96dadaffc`、`3ff146ae3`，區間無 merge。前三筆新增回歸並固定 RX 入列與 hub 輪詢時點，最後一筆修改產品與文件。修正前紀錄分別命中 A 收到 B 標記、P12 過早回覆或缺少逾時告警，以及 P9 混入舊診斷。原有同裝置測試斷言與凍結檔無差異，`git diff --check` 通過。最終 detached HEAD 與本機功能分支均為 `3ff146ae3`，工作樹乾淨。Windows 原生與實板驗證依 P10 留給編排者。[P11 紅燈](</tmp/sw.3cL2c0/red-p11.log:55>) · [P12 紅燈](</tmp/sw.3cL2c0/red-p12.log:54>) · [P9 紅燈](</tmp/sw.3cL2c0/red-p9.log:53>)

**審查入口限制。** 本輪編排紀錄顯示 `claude-fable-5-2` 未產出結論，pi API 額度耗盡，隨後改由 Codex 訂閱入口的 `gpt-6.2-astra` 執行。本報告未取得指定 pi API 的簽核。[本輪編排紀錄](~/b-log/rust-refactor/exec/v053/chain-feat/f-280c/sol-86a1e6cab_3ff146ae3.log:1)

## 既有碼待辦（不計入結論）

- `windows.serial_console` 的 com0com 埠在 session 建立時依當時的 `device_by_id` 選一次，每次 `AdoptBridge` 再沿用。若 A、B 配不同虛擬 COM pair，同一 session 改綁 B 後仍會嘗試開 A 的 console 埠。已核對兩處行為在 `86a1e6cab` 即存在。這是選配 serial console 的靜態觀察，原生行為未實跑。[選取映射](crates/sw-core/src/session_manager.rs:3040) · [bridge 採用映射](crates/sw-core/src/session_manager.rs:8622)
- 起點紀錄中的兩個 `handoff_stop` 失敗仍分別指向缺少 `SW_TEST_SERIALWRAP_NO_FAKES` 與 `release-manifest.json`。本輪未重跑整包。前輪登記的四個 RPC schema 失敗及特定 crate 組合的 Windows 匯入失敗亦未重驗。[handoff 起點紀錄](</tmp/sw.3cL2c0/baseline-handoff.log:64>) · [前輪既有項目](~/b-log/rust-refactor/exec/v053/chain-feat/f-280b/sol-606a252a7_86a1e6cab.md:99)

## 對裁決的異議（不計入結論）

沿用 L7 的用戶端期限異議。doctor 的 `health.status` 固定只等 0.5 秒；一般 CLI 即使等 5 秒，若 holder 掃描花 2.25 秒、actor 再用滿 3 秒，清單仍晚於用戶端期限。本輪變更未調整這兩個時點。[doctor 期限](crates/sw-cli/src/doctor_cmd.rs:88) · [清單期限起算點](crates/sw-core/src/session_manager.rs:9747)

結論：需修正