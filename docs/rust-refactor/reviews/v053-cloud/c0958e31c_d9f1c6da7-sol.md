> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-ca8b4ba-1 | High | 依裁決不處理 | 0 | E3 保留宣告名稱先出現的行為，本輪回歸通過。 |
| V053-ca8b4ba-2 | High | 已修 `87952e26b` | 0 | 不同板及任一側名稱有歧義時均保留舊 RELEASED 列。 |
| V053-ca8b4ba-3 | High | 依裁決不處理 | 0 | E4 允許明確收回目前的 YAML target。 |
| V053-ca8b4ba-4 | Medium | 已修 `87952e26b` | 0 | RELEASED SID 優先於佔位 binding，回歸通過。 |
| V053-ca8b4ba-5 | High | 已修 `87952e26b` | 0 | RPC backend 啟動失敗時，stderr 沒有提前出現 console 告警。 |
| V053-ace5503-1 | High | 依裁決不處理 | 0 | E3 的名稱先到及離線後才出現兩案均通過。 |
| V053-ace5503-2 | High | 依裁決不處理 | 0 | E4 明確收回後結束 RELEASED，回歸通過。 |
| V053-ace5503-3 | High | 已修 `7943d4002` | 0 | 宣告名稱早於 released 名稱的基線案例通過。 |
| V053-7943d40-1 | Medium | 已修 `35383d517` | 0 | watcher 等 YAML actor 完成開埠才取樣。 |
| V053-7943d40-2 | Medium | 已修 `35383d517` | 0 | watcher 拒收 manager 尚未接受的 delta。 |
| V053-4b3c7eb-1 | High | 已修 `bc1cb6d7c` | 0 | 離線手動 attach 首次開埠採用新 UART 設定。 |
| V053-4b3c7eb-2 | High | 已修 `bc1cb6d7c` | 0 | 動態預配 COM 能擋下衝突 reload。 |
| V053-4b3c7eb-3 | High | 已修 `bc1cb6d7c` | 0 | 具名 profile 序列通過啟動與 reload 入口。 |
| V053-4b3c7eb-4 | High | 依裁決不處理 | 0 | M1 規定在線新增整批拒絕，離線新增可由後續熱插接上。 |
| V053-4b3c7eb-5 | Medium | 已修 `bc1cb6d7c` | 0 | 新增單一 target 時即登記 YAML alias。 |
| V053-4b3c7eb-6 | Medium | 已修 `bc1cb6d7c` | 0 | 告警隨當前 catalog 的 target 數更新。 |
| V053-4b3c7eb-7 | Medium | 已修 `bc1cb6d7c` | 0 | fallback clear 後的 self-test 使用新 template 清單。 |
| V053-4b3c7eb-8 | Medium | 已修 `9a2ff9778`、`255f97fa4` | 0 | 並行 reload 的世代、第二份內容與 digest 回歸通過。 |
| V053-d305301-1 | High | 已修 `c053581fa` | 0 | 世代重試保留 holder 預查與 force，拒絕時沒有開埠。 |
| V053-d305301-2 | High | 已修 `c053581fa` | 0 | 初掃已在線的板會擋下 reload，回應附操作指引。 |
| V053-d305301-3 | High | 已修 `c053581fa` | 0 | 以在線板別名或實體路徑新增 target 均被拒絕。 |
| V053-d305301-4 | Medium | 依裁決不處理 | 0 | M4 接受一次新增多筆時 `alias.list` 短暫只看見部分列。 |
| V053-d305301-5 | High | 已修 `c053581fa` | 0 | 已提交的離線 alias 指派能擋下衝突 target。 |
| V053-d305301-6 | High | 已修 `c053581fa` | 0 | 同名 fallback 命中後採用新 template 並更新來源。 |
| V053-c053581-1 | High | 已修 `d7e092e3a` | 0 | reload 與 alias 指派共用操作鎖，並行回歸通過。 |
| V053-c053581-2 | High | 已修 `d7e092e3a` | 0 | 原反例的離線 owner 與自動 alias 均保留。 |
| V053-c053581-3 | High | 已修 `d7e092e3a`、`473135af6` | 0 | M9 提交前過期會重試，M8 提交窗口內拒絕 reload。 |
| V053-c053581-4 | Low | 未修 | 5 | 新 target 仍以 `model.aliases.contains_key` 判定占用，歷史停用列也會擋下新增。 |
| V053-c053581-5 | Low | 未修 | 5 | C04 的 Rust block comment 正規式仍在第一個 `*/` 結束。 |
| V053-c053581-6 | Low | 未修 | 5 | `daemon` 九種欄寬的說明測試仍只比對退出碼與 stdout。 |
| V053-d7e092e-1 | High | 已修 `473135af6` | 0 | M8 窗口內拒絕 reload，bridge 提交後才接受。 |
| V053-d7e092e-2 | High | 已修 `473135af6` | 0 | 跨世代撤回路徑已移除，原反例的 alias 回寫沒有恢復。 |
| V053-d7e092e-3 | Low | 已修 `473135af6` | 0 | 指派交握仍等待實際的 `WouldBlock`。 |
| V053-473135a-1 | Low | 未修 | 3 | 正式版與 `test-fakes` 仍分支取鎖，測試抓不到只移除正式版取鎖的變異。 |
| V053-473135a-2 | Low | 未修 | 3 | 取消測試仍在 `resume.send(())` 及 worker 收尾後才驗證 reload 可用。 |
| V053-81c071f-1 | High | 已修 `c0958e31c` | 0 | actor 先改名時，清單仍保留登記快照的 SID、alias 與排序。 |
| V053-81c071f-2 | Medium | 已修 `c0958e31c` | 0 | router 收到清單後，自動選列、等待與重接均略過 stale。 |
| V053-81c071f-3 | Medium | 已修 `c0958e31c` | 0 | 兩個 result-tail 入口略過未回應的非 owner，dispatch 回歸通過。 |
| V053-81c071f-4 | Medium | 已修 `c0958e31c` | 0 | 一般 release 後暫停 actor，三個公開欄位均保留。 |
| V053-81c071f-5 | Medium | 已修 `c0958e31c` | 0 | holder 掃描完成後才起算 actor 期限，慢掃描後的健康列回歸通過。 |
| V053-c0958e3-1 | Medium | 已修 `d9f1c6da7` | 0 | 依 L7，actor 共用期限已由五秒改為三秒。單一請求的真 CLI、明確選 COM0 與自動選 COM1 均通過。並行請求另見 B-1。 |
| V053-c0958e3-2 | Medium | 已修 `d9f1c6da7` | 0 | 已搬移 RELEASED 紀錄的六種別名方向均保留三欄，不同板及任一側名稱有歧義時三欄均為 `null`。 |
| V053-c0958e3-3 | Medium | 已修 `d9f1c6da7` | 0 | 從磁碟載入非字串值後，正常與 stale 列共用轉換，三欄逐一比對通過。 |

## B 新發現

1. **L7，部分通過。** 兩個暫停的 actor 在單一請求內共用三秒。單獨執行隔離 socket 測試時，預設 CLI 收到兩列，router 明確指定 COM0 會報未回應，自動模式選到 COM1。對同一個測試 daemon 加入並行清單請求後，預設 CLI 和 router 都實際收不到清單，見 B-1。正式 doctor 與慢掃描的期限另見「對裁決的異議」。
2. **L9，通過。** manager 在同一個 `inner` 鎖內取得 session 身分及 `raw_devices`，以同 SID 的已提交紀錄呼叫既有 `same_scanned_device`。六方向搬移、不同板、舊名稱有歧義、新名稱有歧義均實跑通過。[建列快照](crates/sw-core/src/session_manager.rs:9705) · [同板判定](crates/sw-core/src/session_manager.rs:1473)
3. **L8，通過。** `released_by`、`released_at` 沿用正常 actor 的字串或 `null` 轉換，`released_reason` 保留原 JSON 型別。測試從 `state.json` 啟動，涵蓋整數、布林、空值及結構化 reason。[共用轉換](crates/sw-core/src/session_manager.rs:1735) · [持久化輸入測試](crates/sw-daemon/tests/i435_released_alias_startup.rs:661)

**V053-d9f1c6d-1 [Medium] `crates/sw-core/src/session_manager.rs:9734` — `test-fakes` 的等待掛鉤把不同清單請求串行化，並行用戶端會逾時。**

`e6bac22f3` 加入的 `if let` 直接從 `list_wait_hook` 的 mutex guard 借用掛鉤。在本專案使用的 Rust 2021 edition，即使沒有安裝掛鉤，guard 仍持有到 `else` 的 `select_timeout(remaining)` 結束。另一個請求因而必須等前一個請求釋鎖，而且自己的 `remaining` 已在取鎖前算好。未啟用 `test-fakes` 的分支沒有這把鎖。[取鎖與阻塞等待](crates/sw-core/src/session_manager.rs:9732) · [專案 edition](Cargo.toml:12)

我用原測試建立的隔離 socket，維持 COM0 暫停、COM1 健康，在第一個請求進行中再送兩筆 `session list`。預設 CLI **5.01 秒後以退出碼 2 回 `TIMEOUT`**；帶 `--timeout 15` 的 CLI **8.54 秒後**才收到 COM0 stale、COM1 正常。原測試內的 router 也從預期的「COM0 未回應」變成 `broker not ready, no READY/ATTACHED session`。同一測試單獨執行通過。這個反例使用的前置延遲只有原測試的 350 ms。[隔離服務](crates/sw-daemon/tests/v053_list_clients.rs:29) · [轉紅斷言](crates/sw-daemon/tests/v053_list_clients.rs:96)

**修法**是在短臨界區內取得可複製的可選掛鉤，釋放掛鉤表的鎖，再執行 `try_select` 或 `select_timeout`。沒有掛鉤時與正式版走同一段等待程式，從該請求的 deadline 即時計算剩餘時間。回歸沿用同一隔離服務，同時發出兩筆預設期限的查詢，斷言兩者皆收到 COM0 stale 與健康 COM1。

已逐筆 `git show` 核對 `e6bac22f3`、`d9f1c6da7`，區間無 merge，無 Python 測試檔增修。下表 `S` 代表 `~/b-log/rust-refactor/exec/v053/bin/light-slot`。Cargo 使用指定的 `~/.cache/serialwrap-cargo/solrev-v053-v053-feat-target`；pytest 載入專案 conftest。

| 實際測試命令 | 最後一行 |
|---|---|
| `PYTHONDONTWRITEBYTECODE=1 $S python3 -m pytest -p no:cacheprovider -q tests/test_minicom_router_login_failure.py tests/test_minicom_router_reconnect.py` | `22 passed in 9.70s` |
| `$S cargo test --locked -p sw-core --features test-fakes --test v053_session_list` | `test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.02s` |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test v053_list_clients --test i435_released_alias_startup --test profile_reload` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 11.21s`。同次執行的 RELEASED 為 18/18，profile reload 為 38/38。 |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test dispatch bc50_` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 251 filtered out; finished in 0.23s` |
| `PYTHONDONTWRITEBYTECODE=1 $S python3 -m pytest -p no:cacheprovider -q tests/test_changelog_fragments.py` | `1 passed in 0.19s` |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test v053_list_clients`，單獨重跑 | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 10.43s` |
| 同一命令，加兩個真 CLI 對該次測試專屬 socket 並行查詢 | `test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 13.64s` |

最終 detached HEAD 與本機 `feature/v053-feat` 均為 `d9f1c6da7`，工作樹乾淨。本輪未執行完整 pytest、Docker、bundle 或原生 Windows。編排器紀錄顯示 Fable 未產出結論，pi API 額度用完後轉由 Codex 訂閱執行，本報告沒有 pi API 簽核。[本輪執行紀錄](~/b-log/rust-refactor/exec/v053/chain-feat/f-list2/sol-c0958e31c_d9f1c6da7.log:1)

## 既有碼待辦（不計入結論）

- 實作者整包紀錄的三個失敗已核對。兩個 `handoff_stop` 案例缺專用 CLI 或 release manifest。`issue312_parallel_attach_uses_actor_accepted_password_profile` 在起點亦有同一案例失敗的紀錄，候選版其後兩次同檔重跑均為 44/44。這些是既有執行紀錄，本輪未重跑整包。[整包紀錄](/tmp/sw.HF4cZ1/crates.log:6219) · [起點失敗](/tmp/sw.HF4cZ1/baseline-issue311-7.log) · [第一次重跑](/tmp/sw.HF4cZ1/current-issue311-1.log:80) · [第二次重跑](/tmp/sw.HF4cZ1/current-issue311-2.log:78)
- 前輪四個 `test_contracts_rpc_schema.py` 失敗仍有基準紀錄。本輪未修改該測試或 RPC schema，也未重跑該檔，現況待整合基線確認。[基準失敗清單](/tmp/sw.tY4DD3/baseline-python.log:389)

## 對裁決的異議（不計入結論）

- **L7 對 doctor 的五秒前提與正式入口不符。** doctor 呼叫 `health.status` 使用固定 **0.5 秒**，Python 基線亦為 0.5 秒。daemon 組裝 health 時先同步呼叫 `list_sessions()`。因此即使 holder 掃描立即完成，只要 COM0 持續未回應，doctor 就會先逾時。具體影響是 daemon 即使有一筆 `wal.healthy=false` 要回報，`wal_writable` 仍會走「未取得 WAL 回報」並輸出 `ok:true`。這是正式路徑的靜態反例。更新／回滾的 `session.list` 安全預查也明定一秒，該處逾時會拒絕操作。建議裁決分別載明這兩種入口的預期結果。[doctor 期限](crates/sw-cli/src/doctor_cmd.rs:89) · [health 組裝](crates/sw-daemon/src/health.rs:93) · [WAL 診斷分支](crates/sw-cli/src/doctor_cmd.rs:1382) · [Python 基線](sw_core/doctor_cmd.py:382) · [更新安全預查](crates/sw-cli/src/rollback.rs:745)
- **掃描後起算三秒，只能在前置成本小於剩餘兩秒時保住預設五秒期限。** 正式 holder 掃描走訪 `/proc/<pid>/fd`，這段沒有兩秒上限。我用隔離 loopback socket 即時回覆 ping，將同一份清單延後 5.25 秒送出，模擬前置 2.25 秒加 actor 等待 3 秒。真 CLI 執行 `--timeout 10 session list` 於 5.25 秒收到兩列、退出碼 0；預設 `session list` 於 5.01 秒回 `TIMEOUT`、退出碼 2，並確認 `daemon_reachable:true`。這驗證了用戶端邊界；2.25 秒是注入值，未量測正式主機的掃描耗時。建議文件把五秒的保證範圍寫清楚。[掃描與期限起點](crates/sw-core/src/session_manager.rs:9715) · [逐 fd 掃描](crates/sw-pal/src/proc_scan/posix.rs:79) · [目前文件](README.md:380)

結論：需修正