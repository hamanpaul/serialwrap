> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-ca8b4ba-1 | High | 依裁決不處理 | 0 | E3 保留宣告名稱先出現的行為，對應測試通過。 |
| V053-ca8b4ba-2 | High | 已修 `87952e26b` | 0 | 不同板、舊名稱有歧義、新名稱有歧義均保留舊 RELEASED 列。 |
| V053-ca8b4ba-3 | High | 依裁決不處理 | 0 | E4 允許明確收回目前的 YAML target。 |
| V053-ca8b4ba-4 | Medium | 已修 `87952e26b` | 0 | RELEASED SID 優先於佔位 binding，回歸通過。 |
| V053-ca8b4ba-5 | High | 已修 `87952e26b` | 0 | RPC backend 啟動失敗時沒有提前發出 console 告警，回歸通過。 |
| V053-ace5503-1 | High | 依裁決不處理 | 0 | E3 的宣告名稱先到、離線後名稱才出現兩案均通過。 |
| V053-ace5503-2 | High | 依裁決不處理 | 0 | E4 明確收回後結束 RELEASED，回歸通過。 |
| V053-ace5503-3 | High | 已修 `7943d4002` | 0 | 宣告名稱早於 released 名稱時維持基線行為。 |
| V053-7943d40-1 | Medium | 已修 `35383d517` | 0 | watcher 等 YAML actor 完成開埠才取樣。 |
| V053-7943d40-2 | Medium | 已修 `35383d517` | 0 | watcher 拒收 manager 尚未接受的 delta。 |
| V053-4b3c7eb-1 | High | 已修 `bc1cb6d7c` | 0 | 離線手動 attach 首次開埠採用新 UART 設定。 |
| V053-4b3c7eb-2 | High | 已修 `bc1cb6d7c` | 0 | 動態預配 COM 能擋下衝突 reload。 |
| V053-4b3c7eb-3 | High | 已修 `bc1cb6d7c` | 0 | 啟動與 reload 均接受具名 profile 序列。 |
| V053-4b3c7eb-4 | High | 依裁決不處理 | 0 | M1 規定在線新增整批拒絕，離線新增由後續熱插接上。 |
| V053-4b3c7eb-5 | Medium | 已修 `bc1cb6d7c` | 0 | 新增單一 target 時即登記 YAML alias。 |
| V053-4b3c7eb-6 | Medium | 已修 `bc1cb6d7c` | 0 | 告警隨當前 catalog 的 target 數更新。 |
| V053-4b3c7eb-7 | Medium | 已修 `bc1cb6d7c` | 0 | fallback clear 後的 self-test 使用新 template 清單。 |
| V053-4b3c7eb-8 | Medium | 已修 `9a2ff9778`、`255f97fa4` | 0 | 並行 reload 的世代、第二份內容與 digest 回歸通過。 |
| V053-d305301-1 | High | 已修 `c053581fa` | 0 | 世代重試保留 holder 預查與 force，拒絕時沒有開埠。 |
| V053-d305301-2 | High | 已修 `c053581fa` | 0 | 初掃已在線的板會擋下 reload，衝突回應附操作指引。 |
| V053-d305301-3 | High | 已修 `c053581fa` | 0 | 以在線板的別名或實體路徑新增 target 均被拒絕。 |
| V053-d305301-4 | Medium | 依裁決不處理 | 0 | M4 接受一次新增多筆時 `alias.list` 短暫只見部分列。 |
| V053-d305301-5 | High | 已修 `c053581fa` | 0 | 已提交的離線 alias 指派能擋下衝突 target。 |
| V053-d305301-6 | High | 已修 `c053581fa` | 0 | 同名 fallback 命中後採用新 template 並更新來源。 |
| V053-c053581-1 | High | 已修 `d7e092e3a` | 0 | reload 與 alias 指派共用操作鎖，並行回歸通過。 |
| V053-c053581-2 | High | 已修 `d7e092e3a` | 0 | 原反例的離線 owner 與自動 alias 均保留。 |
| V053-c053581-3 | High | 已修 `d7e092e3a`、`473135af6` | 0 | M9 在提交前發現世代過期會重試，M8 在暫定窗口內拒絕 reload。 |
| V053-c053581-4 | Low | 未修 | 6 | `model.aliases.contains_key` 仍會把歷史停用列算作占用。[占用判定](crates/sw-core/src/profile_reload_manager.rs:205) |
| V053-c053581-5 | Low | 未修 | 6 | C04 的 Rust block comment 正規式仍在第一個 `*/` 結束。[C04](tools/contracts/validate.py:105) |
| V053-c053581-6 | Low | 未修 | 6 | `daemon` 九種欄寬仍只比對退出碼與 stdout，未斷言 stderr。[說明文字測試](crates/sw-cli/tests/parser_mgmt.rs:161) |
| V053-d7e092e-1 | High | 已修 `473135af6` | 0 | M8 窗口內拒絕 reload，bridge 提交後才接受。 |
| V053-d7e092e-2 | High | 已修 `473135af6` | 0 | 跨世代撤回路徑已移除，原反例的 alias 回寫未恢復。 |
| V053-d7e092e-3 | Low | 已修 `473135af6` | 0 | 指派交握仍等待實際的 `WouldBlock`。 |
| V053-473135a-1 | Low | 未修 | 4 | 正式版與 `test-fakes` 仍分支取鎖，只移除正式版取鎖時測試無法察覺。[取鎖分支](crates/sw-core/src/profile_reload_manager.rs:142) |
| V053-473135a-2 | Low | 未修 | 4 | 取消測試仍在 `resume.send(())` 與 worker 收尾後才檢查 reload。[取消測試](crates/sw-daemon/tests/profile_reload.rs:1232) |
| V053-81c071f-1 | High | 已修 `c0958e31c` | 0 | actor 先改名時，清單仍保留登記快照的 SID、alias 與排序。 |
| V053-81c071f-2 | Medium | 已修 `c0958e31c` | 0 | router 自動選列、等待與重接均略過 stale。 |
| V053-81c071f-3 | Medium | 已修 `c0958e31c` | 0 | result-tail 略過未回應的非 owner，dispatch 回歸通過。 |
| V053-81c071f-4 | Medium | 已修 `c0958e31c` | 0 | 一般 release 後暫停 actor，三個公開欄位均保留。 |
| V053-81c071f-5 | Medium | 已修 `c0958e31c` | 0 | holder 掃描完成後才起算 actor 期限，慢掃描後健康列正常。 |
| V053-c0958e3-1 | Medium | 已修 `d9f1c6da7` | 0 | 假時鐘測得兩個暫停 actor 合計等待三秒。CLI 與 router 的結果見 B；doctor 的期限見裁決異議。 |
| V053-c0958e3-2 | Medium | 已修 `d9f1c6da7` | 0 | 六種同板別名方向均保留三欄；不同板或任一側名稱有歧義時三欄均為 `null`。 |
| V053-c0958e3-3 | Medium | 已修 `d9f1c6da7` | 0 | 從 `state.json` 載入非字串值後，正常列與 stale 列的三欄逐一相同。 |
| V053-d9f1c6d-1 | Medium | 已修 `bf4ab88d5` | 0 | 掛鉤表的鎖在計算剩餘時間前釋放。沒有掛鉤時，兩種組態共用同一個 `select_timeout`。原並行 CLI 反例本輪實跑通過。[修正位置](crates/sw-core/src/session_manager.rs:9733) |

## B 新發現

1. **L7．並行 CLI 與 POSIX router 通過。** 同一隔離服務上暫停 COM0、保持 COM1 健康，兩筆預設期限 CLI 均收到兩列。router 明確選 COM0 時以退出碼 2 說明「未回應」，自動模式只對 COM1 發出 `console_attach`。假時鐘測試另確認兩個暫停 actor 共用一次三秒等待。`705b6bcea` 先加入回歸，修正前留存的結果為 `daemon_reachable:true`、`TIMEOUT`；本輪在 `bf4ab88d5` 重跑轉綠。「所有用戶端」仍受下節列出的正式入口期限限制。[CLI 與 router 斷言](crates/sw-daemon/tests/v053_list_clients.rs:91) · [假時鐘斷言](crates/sw-core/tests/v053_session_list.rs:275) · [修正前紅燈紀錄](/tmp/sw.x1aLWP/red-clients.log:240)
2. **L9．通過。** manager 在同一份登記快照中以 SID 取得 release 紀錄，再以該次 `raw_devices` 判斷是否同板。六個搬移方向均保留正確欄位；改成不同板、舊名稱有歧義、新名稱有歧義時，三欄均為 `null`。[快照](crates/sw-core/src/session_manager.rs:9705) · [異板與歧義測試](crates/sw-daemon/tests/i435_released_alias_startup.rs:684)
3. **L8．通過。** 正常列與 stale 列共用 `release_public_fields`。從磁碟載入整數、布林、空值與結構化 reason 後，`released_by`、`released_at` 均為字串或 `null`，`released_reason` 保留原型別，三欄逐一相等。[共用轉換](crates/sw-core/src/session_manager.rs:1735) · [磁碟輸入與斷言](crates/sw-daemon/tests/i435_released_alias_startup.rs:660)

已依 `git log --stat d9f1c6da7..bf4ab88d5` 逐筆 `git show` 核對兩個提交。區間無 merge，變動限於一個 Rust 測試檔、`session_manager.rs` 與 changelog fragment，沒有增修 Python 測試。`git diff --check` 通過。

下表 `$S` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`。命令依序執行，Cargo 使用指定的 `CARGO_TARGET_DIR`，pytest 載入專案 `conftest.py` 並設 `PYTHONDONTWRITEBYTECODE=1`。

| 實際命令 | 最後一行結果 |
|---|---|
| `$S cargo test --locked -p sw-daemon --features test-fakes --test v053_list_clients` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 11.23s` |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test i435_released_alias_startup` | `test result: ok. 18 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.52s` |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test profile_reload` | `test result: ok. 38 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.42s` |
| `$S cargo test --locked -p sw-core --features test-fakes --test v053_session_list` | `test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.02s` |
| `$S python3 -m pytest -p no:cacheprovider -q tests/test_minicom_router_login_failure.py tests/test_minicom_router_reconnect.py` | `22 passed in 7.70s` |
| `$S python3 -m pytest -p no:cacheprovider -q tests/test_changelog_fragments.py` | `1 passed in 0.20s` |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test dispatch bc50_` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 251 filtered out; finished in 0.23s` |
| `$S cargo check --locked -p sw-core` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 6.38s``，另有 4 個編譯警告。 |

**V053-bf4ab88-1 [Low] `crates/sw-daemon/tests/v053_list_clients.rs:63` — 並行回歸沒有確認兩筆請求都已進入 handler。** 測試連續 `spawn` 兩個 CLI，但第二個子程序何時開始 RPC 由排程決定。具體情境是 Windows 只執行 CLI 配對，若第二個 CLI 在第一筆查詢完成後才開始執行，舊版也能讓兩筆各自在五秒內收到清單，全部斷言會通過。這是測試可漏判的排程情境；本次 Linux 實跑及修正前紅燈均有紀錄。修法是在測試 handler 加入有期限的雙請求交握，兩筆 `session.list` 都抵達後才一起呼叫 manager，未湊齊就讓測試明確失敗。[啟動兩個 CLI](crates/sw-daemon/tests/v053_list_clients.rs:63) · [POSIX 專屬 router 分支](crates/sw-daemon/tests/v053_list_clients.rs:68)

## 既有碼待辦（不計入結論）

- 實作者 workspace 紀錄的兩個 `handoff_stop` 失敗，分別缺少 `SW_TEST_SERIALWRAP_NO_FAKES` 與 `release-manifest.json`。起點也有對應失敗紀錄，符合 brief 的具名例外。本輪未重跑整包。[候選版紀錄](/tmp/sw.x1aLWP/workspace.log:6350) · [起點 CLI 案例](/tmp/sw.x1aLWP/baseline-default_cli_update_scope_cannot_bypass_foreign_daemon.log:41) · [起點 manifest 案例](/tmp/sw.x1aLWP/baseline-handoff_then_successor_never_double_held.log:39)
- 前輪所列四個 `test_contracts_rpc_schema.py` 失敗仍有基準紀錄。本輪未改該測試或 RPC schema，現況待整合基線確認。[基準失敗清單](/tmp/sw.tY4DD3/baseline-python.log:389)

## 對裁決的異議（不計入結論）

- **L7 對 doctor 的五秒前提與正式入口不符。** Rust doctor 與 Python 基線都以 0.5 秒查詢 `health.status`；daemon 組裝回覆時同步呼叫 `list_sessions()`。一個 actor 用完三秒預算時，doctor 已逾時。若 daemon 原應回報 `wal.healthy=false`，`wal_writable` 會走「未取得 WAL 回報」分支並輸出 `ok:true`。更新／回滾的 `session.list` 預查則只有一秒，逾時會拒絕操作。這兩項是正式程式路徑的靜態核對。[doctor 期限](crates/sw-cli/src/doctor_cmd.rs:89) · [Python 基線](sw_core/doctor_cmd.py:382) · [health 組裝](crates/sw-daemon/src/health.rs:93) · [WAL 判定](crates/sw-cli/src/doctor_cmd.rs:1382) · [更新／回滾預查](crates/sw-cli/src/rollback.rs:745)
- **三秒從 holder 掃描完成後起算。** 若前置掃描與分派合計 2.25 秒，未回應 actor 再用完三秒，回覆最早在 5.25 秒送出，超過 CLI 預設期限。本輪隔離測試的前置延遲是 350 ms；2.25 秒是說明保證範圍的條件值，本輪未量測正式主機。[期限起點](crates/sw-core/src/session_manager.rs:9715) · [測試延遲](crates/sw-daemon/tests/v053_list_clients.rs:29)

最終 detached HEAD 與本機 `feature/v053-feat` 均為 `bf4ab88d5`，工作樹乾淨。本輪未執行完整 pytest、Docker、bundle 或原生 Windows。編排器紀錄顯示 Fable 未產出結論，pi 額度用完後改由 Codex 訂閱執行；本報告沒有 pi API 簽核。[本輪執行紀錄](~/b-log/rust-refactor/exec/v053/chain-feat/f-list2/sol-d9f1c6da7_bf4ab88d5.log:1)

結論：可放行