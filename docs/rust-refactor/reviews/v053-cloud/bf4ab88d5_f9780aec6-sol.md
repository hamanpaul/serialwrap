> 審查者：gpt-6.2-astra（pi API，擁有者 2026-12-25 指定）

（pi API 額度用完，本次實際由 codex 訂閱的 gpt-6.2-astra 執行）

## A 前輪 finding 核對

前輪有 **6 項 Low 未修，沒有未修的 High／Medium**。已核對下表修正提交均為 `f9780aec6` 的祖先，並重跑 RELEASED、profile reload、session list 與並行 CLI 的定向回歸。其餘項目依原修正、裁決與本輪差異靜態核對。

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---:|---|
| V053-ca8b4ba-1 | High | 依裁決不處理 | 0 | E3 保留宣告名稱先出現的行為。 |
| V053-ca8b4ba-2 | High | 已修 `87952e26b` | 0 | 異板及任一側名稱有歧義時保留舊 RELEASED 列。 |
| V053-ca8b4ba-3 | High | 依裁決不處理 | 0 | E4 允許明確收回目前的 YAML target。 |
| V053-ca8b4ba-4 | Medium | 已修 `87952e26b` | 0 | RELEASED SID 優先於佔位 binding。 |
| V053-ca8b4ba-5 | High | 已修 `87952e26b` | 0 | 核對 daemon 啟動順序，本輪新增的固定埠告警未移至 RPC backend 啟動前。 |
| V053-ace5503-1 | High | 依裁決不處理 | 0 | E3 的宣告名稱先到與離線後才出現兩案仍有回歸。 |
| V053-ace5503-2 | High | 依裁決不處理 | 0 | E4 明確收回後結束 RELEASED。 |
| V053-ace5503-3 | High | 已修 `7943d4002` | 0 | 宣告名稱先到時維持啟動基線行為。 |
| V053-7943d40-1 | Medium | 已修 `35383d517` | 0 | watcher 取樣等待 YAML actor 完成開埠。 |
| V053-7943d40-2 | Medium | 已修 `35383d517` | 0 | watcher 回歸仍拒收 manager 尚未接受的 delta。 |
| V053-4b3c7eb-1 | High | 已修 `bc1cb6d7c` | 0 | 離線手動 attach 的第一次開埠使用新 UART 設定。 |
| V053-4b3c7eb-2 | High | 已修 `bc1cb6d7c` | 0 | 動態預配 COM 仍可擋下衝突 reload。 |
| V053-4b3c7eb-3 | High | 已修 `bc1cb6d7c` | 0 | 啟動與 reload 均接受具名 profile 序列。 |
| V053-4b3c7eb-4 | High | 依裁決不處理 | 0 | M1 要求在線新增整批拒絕，離線新增由後續熱插接上。 |
| V053-4b3c7eb-5 | Medium | 已修 `bc1cb6d7c` | 0 | 新增單一 target 時登記 YAML alias。 |
| V053-4b3c7eb-6 | Medium | 已修 `bc1cb6d7c` | 0 | 告警使用目前 catalog 的 target 數。 |
| V053-4b3c7eb-7 | Medium | 已修 `bc1cb6d7c` | 0 | fallback clear 後的 self-test 使用新 template 清單。 |
| V053-4b3c7eb-8 | Medium | 已修 `9a2ff9778`、`255f97fa4` | 0 | 並行 reload 的世代、第二份內容及 digest 回歸通過。 |
| V053-d305301-1 | High | 已修 `c053581fa` | 0 | 世代重試保留 holder 預查與 force，拒絕時不開埠。 |
| V053-d305301-2 | High | 已修 `c053581fa` | 0 | 初掃在線裝置擋下新 target，回應保留操作指引。 |
| V053-d305301-3 | High | 已修 `c053581fa` | 0 | 以在線板的別名或實體路徑新增 target 均被拒絕。 |
| V053-d305301-4 | Medium | 依裁決不處理 | 0 | M4 接受一次新增多筆時 `alias.list` 短暫只見部分列。 |
| V053-d305301-5 | High | 已修 `c053581fa` | 0 | 離線持久化 alias 指派仍擋下衝突 target。 |
| V053-d305301-6 | High | 已修 `c053581fa` | 0 | 同名 fallback 命中後使用新 template 並更新來源。 |
| V053-c053581-1 | High | 已修 `d7e092e3a` | 0 | reload 與 alias 指派共用操作鎖。 |
| V053-c053581-2 | High | 已修 `d7e092e3a` | 0 | 同名命中後保留離線 owner 與自動 alias。 |
| V053-c053581-3 | High | 已修 `d7e092e3a`、`473135af6` | 0 | M9 在重物化前重試；M8 在暫定窗口內拒絕 reload。 |
| V053-c053581-4 | Low | 未修 | 7 | `profile_reload_manager.rs:205` 仍以 `contains_key` 把歷史停用 alias 算作占用。 |
| V053-c053581-5 | Low | 未修 | 7 | `tools/contracts/validate.py:105` 的 Rust block comment 比對仍在第一個 `*/` 結束。 |
| V053-c053581-6 | Low | 未修 | 7 | `parser_mgmt.rs:161` 的九種欄寬仍只驗退出碼及 stdout。 |
| V053-d7e092e-1 | High | 已修 `473135af6` | 0 | 暫定窗口內拒絕 reload，bridge 提交後才接受。 |
| V053-d7e092e-2 | High | 已修 `473135af6` | 0 | 跨世代撤回與舊 alias 回寫路徑未恢復。 |
| V053-d7e092e-3 | Low | 已修 `473135af6` | 0 | 指派交握等待實際的 `WouldBlock`。 |
| V053-473135a-1 | Low | 未修 | 5 | `profile_reload_manager.rs:139` 起，正式與 `test-fakes` 仍分支取鎖。 |
| V053-473135a-2 | Low | 未修 | 5 | `profile_reload.rs:1232` 的取消案仍在放行 worker 並等待收尾後才檢查 reload。 |
| V053-81c071f-1 | High | 已修 `c0958e31c` | 0 | 原案的 SID、alias 與排序仍使用登記快照。新增的固定埠欄位另見 B。 |
| V053-81c071f-2 | Medium | 已修 `c0958e31c` | 0 | router 自動選列、等待與重接仍略過 stale。 |
| V053-81c071f-3 | Medium | 已修 `c0958e31c` | 0 | 未回應的非 owner 不阻斷 result-tail；本輪未改其 dispatch。 |
| V053-81c071f-4 | Medium | 已修 `c0958e31c` | 0 | 一般 release 後暫停 actor，原有三個 release 欄位仍保留。 |
| V053-81c071f-5 | Medium | 已修 `c0958e31c` | 0 | actor 期限仍從 holder 掃描完成後起算。 |
| V053-c0958e3-1 | Medium | 已修 `d9f1c6da7` | 0 | 兩個暫停 actor 共用三秒預算的假時鐘回歸通過。 |
| V053-c0958e3-2 | Medium | 已修 `d9f1c6da7` | 0 | 同板別名保留 release 三欄；異板與歧義案清空三欄。 |
| V053-c0958e3-3 | Medium | 已修 `d9f1c6da7` | 0 | 磁碟非字串 release 值在正常列與 stale 列的轉換一致。 |
| V053-d9f1c6d-1 | Medium | 已修 `bf4ab88d5` | 0 | 掛鉤表取鎖已離開等待區段，本輪並行 CLI／router 回歸通過。 |
| V053-bf4ab88-1 | Low | 未修 | 1 | `v053_list_clients.rs:63` 附近仍連續 `spawn`，沒有兩個 handler 均已進入的交握。 |

## B 新發現

1. **P4，重新 attach 空窗。** 同一實體裝置執行 `clear` 時，POSIX 實跑確認舊連線保留、空窗中新連線收到 Telnet greeting、第二個 listener 無法搶埠，恢復後共有三條連線。換 template 與同板 release／attach 也沿用原埠。**同一 session 改綁另一塊板時會沿用前一塊板的固定埠**，見第 1 項。
2. **P3，退回隨機埠的可見性。** 在線且 fallback 成功時，實跑確認一次 WARNING、`session list` 的旗標與原因，以及 doctor 的原因與實際端點。進入 `RELEASED`、兩次 bind 都失敗、清單查詢途中 SID 改名時，診斷各有缺口，見第 4、6、7 項。
3. **Loopback。** 固定埠與隨機埠共用同一個原生 bind 入口。POSIX 與 Winsock 都直接填入 IPv4 `127.0.0.1`，設定只能提供埠號。POSIX 實跑通過；Windows 帶與不帶 `test-fakes` 均交叉編譯通過，原生獨占、reset 及立即重綁仍為 **BLOCKED-OWNER**。[POSIX 位址](crates/sw-pal/src/console_tcp/posix.rs:37) · [Winsock 位址](crates/sw-pal/src/console_tcp/windows.rs:62)

**本輪實跑。** 下表 `$S` 為 `~/b-log/rust-refactor/exec/v053/bin/light-slot`，`$W` 為 `x86_64-pc-windows-gnu`。各命令依序執行，Cargo 使用指定的 `solrev-v053-v053-feat-target`，pytest 載入專案 `conftest.py`。

| 實際命令 | 最後一行結果 |
|---|---|
| `$S python3 -m pytest -p no:cacheprovider -q tests/test_changelog_fragments.py` | `1 passed in 0.33s` |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test console_ports` | `test result: ok. 6 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 5.03s` |
| `$S cargo test --locked -p sw-pal --features test-fakes --test console_ports` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s` |
| `$S cargo test --locked -p sw-proto --features test-fakes --test console_ports` | `test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s` |
| `$S cargo test --locked -p sw-cli --features test-fakes --test console_ports` | `test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s` |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test windows_console_native telnet_listener` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 6 filtered out; finished in 0.07s` |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test windows_console_native telnet_listener_ephemeral_per_bridge -- --exact` | `test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 7 filtered out; finished in 0.00s` |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test rpc_console tcp_release` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 53 filtered out; finished in 0.32s` |
| `$S python3 -m pytest -q -p no:cacheprovider tests/test_contracts_rpc_schema.py` | `4 failed, 45 passed in 2.05s`，四個失敗 node ID 與前輪基準相同。 |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test i435_released_alias_startup` | `test result: ok. 18 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.45s` |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test profile_reload` | `test result: ok. 38 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.41s` |
| `$S cargo test --locked -p sw-daemon --features test-fakes --test v053_list_clients` | `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 10.40s` |
| `$S cargo test --locked -p sw-core --features test-fakes --test v053_session_list` | `test result: ok. 10 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.04s` |
| `$S cargo check --locked --tests --target $W -p sw-cli -p sw-daemon` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 24.03s`` |
| `$S cargo check --locked --tests --target $W -p sw-pal -p sw-proto -p sw-core` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 12.29s`` |
| `$S cargo check --locked --tests --target $W -p sw-cli -p sw-daemon --features test-fakes` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 22.75s`` |
| `$S cargo check --locked --tests --target $W -p sw-pal -p sw-proto -p sw-core --features test-fakes` | ``Finished `dev` profile [unoptimized + debuginfo] target(s) in 29.03s`` |

已依 `git log --stat bf4ab88d5..f9780aec6` 逐筆核對 `f7adb9756`、`4da81afe4`、`f173812ab`、`f9780aec6`。區間沒有 merge，也沒有增修 Python 測試檔。`git diff --check` 通過，最終 detached HEAD 與本機 `feature/v053-feat` 同為 `f9780aec6`，工作樹乾淨。審查未執行完整 pytest、Docker、bundle 或原生 Windows 程式。編排紀錄顯示 Fable 未產出結論、pi 額度耗盡，本輪由 Codex 訂閱的 `gpt-6.2-astra` 執行，沒有 pi API 簽核。[本輪執行紀錄](~/b-log/rust-refactor/exec/v053/chain-feat/f-280/sol-bf4ab88d5_f9780aec6.log:1)

**V053-f9780ae-1 [High] `crates/sw-core/src/session_manager.rs:6687` — 改綁後，舊裝置的固定埠會接到新裝置。** 設實體 `COM20 → 5020`、`COM21 → 5021`。先讓 broker session `COM0` 接上 `COM20`，再將同一 session 綁到 `COM21` 並接上。正式 `PublishBinding` 更新 `device_by_id`，但開埠函式在讀取新 by-id 前就回傳快取端點。結果 `COM21` 仍由 `5020` 接受新連線，清單還可顯示 `configured=5020, fallback=false`。使用者開啟為 `COM20` 儲存的 Tera Term 連線就會連到另一塊板。這是正式呼叫路徑的靜態反例，同板 `clear` 的綠燈無法涵蓋。修法是在 binding 記錄裝置身分，只在同板重接時沿用 listener；異板改綁提交時，先結束舊裝置的 console 歸屬，再依新裝置設定建立 listener。回歸須用兩個不同固定埠，核對舊埠無法抵達新板。[快取早退](crates/sw-core/src/session_manager.rs:6686) · [改綁提交](crates/sw-core/src/session_manager.rs:8521)

**V053-f9780ae-2 [High] `crates/sw-daemon/tests/windows_console_native.rs:451` — 凍結驗收要求的案例已收集不到。** `f173812ab` 把 `telnet_listener_ephemeral_per_bridge` 改名。凍結鎖仍有七個集合／平台項目要求原 node ID，包含 Linux 的 `s22_gate:cargo_workspace` 與 Windows 的 `s22_gate:win_test`。用原名 `--exact` 實跑是 **0 tests**，用新名則執行一案。L1 judge 依原 ID 判 `missing`，新名的 PASS 補不上。修法是恢復原測試函式名稱，在函式內保留 P4 的新預期，更新註解；無須更動凍結鎖。[被改名的案例](crates/sw-daemon/tests/windows_console_native.rs:451) · [凍結項目](tests/acceptance/l1_required.lock.json:54247) · [缺項判定](tests/acceptance/l1_judge.py:284)

**V053-f9780ae-3 [High] `crates/sw-daemon/tests/windows_console_native.rs:499` — 原生案例失去「舊 client 仍存活」的斷言。** 過去新舊端點不同，分別查到兩個 `vtty` 能區別兩條連線。現在測試先斷言兩個端點相等，接著用相同值做兩次 `any`。若 `clear` 關閉舊 client，之後只登記新 client，一列便能滿足兩次斷言，案例仍綠。另一支新增的三連線測試有額外覆蓋，但這支凍結案例本身的判準確實被削弱。修法是 `clear` 前記下舊 `client_id`，新連線後等待兩個不同 ID 同時存在，並核對舊 ID 仍在；兩者共用相同端點可另行斷言。[新連線判定](crates/sw-daemon/tests/windows_console_native.rs:499) · [舊連線判定](crates/sw-daemon/tests/windows_console_native.rs:512)

**V053-f9780ae-4 [Medium] `crates/sw-cli/src/doctor_cmd.rs:2193` — fallback 後 release，doctor 顯示「目前端點 None」。** 例如指定 `5020` 被占用，session 改用 `127.0.0.1:53000`，隨後執行 `device.release`。本輪兩支 `tcp_release` 測試分別確認，RELEASED 清單的 `console_endpoint` 為 `null`，同一 listener 仍接受連線並送 greeting。fallback 原因由 session 保留，doctor 卻從已清空的 bridge 欄位取地址。操作者看得到失敗原因，找不到仍在監聽的隨機埠。修法是讓固定埠診斷從 `ConsoleBinding.endpoint` 提供實際監聽地址；可用獨立的條件欄位保留 RELEASED 原有的 `console_endpoint: null` 語意，並補「占用 → fallback → release → doctor」回歸。[端點清空](crates/sw-core/src/session_core/console.rs:2425) · [診斷組列](crates/sw-core/src/session_manager.rs:12934) · [doctor 顯示](crates/sw-cli/src/doctor_cmd.rs:2193)

**V053-f9780ae-5 [Medium] `crates/sw-cli/src/doctor_cmd.rs:2216` — doctor 與 daemon 對同一合法 RPC 位址得出不同的衝突判定。** 設 `socket_path: TCP://127.0.0.1:48700`、`COM20: 48700`，且 daemon 可達。正式 endpoint parser 將 scheme 轉小寫，daemon 會拒用與 RPC 相同的埠；doctor 的 `strip_prefix("tcp://")` 卻取不到埠號。取得正常 session 清單後，沒有 fallback 欄位可補回這項設定錯誤，doctor 便回 `console_ports.ok=true`。修法是直接使用共用 `parse_endpoint` 的 `Endpoint::Tcp { port, .. }`，用相同輸入核對 daemon 與 doctor。[共用解析器](crates/sw-proto/src/endpoint.rs:214) · [daemon 用已解析的埠](crates/sw-daemon/src/daemon_main.rs:1609) · [doctor 自行拆字串](crates/sw-cli/src/doctor_cmd.rs:2216)

**V053-f9780ae-6 [Medium] `crates/sw-core/src/session_manager.rs:6700` — 固定埠與隨機埠都綁不到時，錯誤只留在日誌，doctor 可回成功。** 例如固定埠已被占用，隨機 bind 又因暫時沒有可用 socket 資源而失敗。第二個錯誤使函式在寫入 `ConsoleBinding` 前返回。資源恢復後查詢 `session list`，該列沒有設定埠或失敗原因；doctor 收到清單後也找不到 `console_port_fallback=true`，會顯示設定有效。修法是獨立保存「已嘗試的設定埠、兩次 bind 結果、可選的實際端點」，讓沒有 listener 的失敗仍可查詢，後續 attach 成功再更新診斷。用兩次 bind 均回錯的替身即可驗證。[失敗早退](crates/sw-core/src/session_manager.rs:6700) · [成功後才保存](crates/sw-core/src/session_manager.rs:6720) · [doctor 成功條件](crates/sw-cli/src/doctor_cmd.rs:2202)

**V053-f9780ae-7 [Medium] `crates/sw-core/src/session_manager.rs:9709` — 兩次 session 快照之間改名，單次清單會漏掉固定埠告警。** 第一個快照保存 SID、actor、列，第二個快照才依 SID 收集 `SessionIo`。若已有 fallback listener 的 session 在兩次取鎖間重物化並更換 SID，第一份仍含舊 SID，第二份只有新 SID。最後按舊 SID 查不到 `io`，該列的三個診斷欄位全被省略；使用這次清單的 doctor 可以漏報。修法是在第一個快照的同一 tuple 保存 `entry.io.clone()`，最後直接用該 handle 組列，移除第二次列舉。可在取樣後安排一次 SID 重命名，斷言原登記列仍帶同一個 listener 的診斷。[兩次取樣](crates/sw-core/src/session_manager.rs:9699) · [正式改名路徑](crates/sw-core/src/session_manager.rs:6069) · [按 SID 補欄位](crates/sw-core/src/session_manager.rs:9772)

## 既有碼待辦（不計入結論）

- `test_contracts_rpc_schema.py` 本輪實跑為 4 failed、45 passed。失敗的四個 node ID 均已出現在基準紀錄，分別涉及方法集合、blocking flags、錯誤順序與 UART TX 副作用。[基準失敗清單](/tmp/sw.tY4DD3/baseline-python.log:389)
- 已核對兩支 `handoff_stop` 的起點紀錄，分別缺 `SW_TEST_SERIALWRAP_NO_FAKES` 與 feature CLI 的 `release-manifest.json`。`issue312_parallel_attach_uses_actor_accepted_password_profile` 的起點第九次重跑亦記錄了 `SESSION_NOT_FOUND`。本輪未重跑上述整包。[handoff 基準一](/tmp/sw.kOekni/baseline-handoff-1.log) · [handoff 基準二](/tmp/sw.kOekni/baseline-handoff-2.log) · [issue 312 基準](/tmp/sw.kOekni/baseline-issue312-repeat-9.log:40)

## 對裁決的異議（不計入結論）

沿用前輪對 L7 適用範圍的異議。doctor 的 `health.status` 仍只等 0.5 秒，一個失聯 actor 即可用完三秒清單預算；預設五秒的 CLI 也需把 holder 掃描時間算入端到端期限。若前置作業耗時 2.25 秒，再等 actor 三秒，回覆最早為 5.25 秒。本輪新增的 `console_ports` 查詢使用 30 秒，但沒有改動既有 health 查詢的期限。這是正式路徑的靜態核對，2.25 秒為條件值。[health 期限](crates/sw-cli/src/doctor_cmd.rs:89) · [清單期限起點](crates/sw-core/src/session_manager.rs:9715)

結論：需修正