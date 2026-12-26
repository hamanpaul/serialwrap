# issue 435 第 2 輪交付

範圍：`feature/v053-feat`，起點 `ca8b4bada`。僅處理第 1 輪五項 High／Medium；Python 0.4.x、RPC／CLI 介面、錯誤碼、設定鍵與 state.json 格式不變，沒有新增相依。

## 提交

- `3d72bcf60` test(session): 鎖定已釋出列別名審查反例（issue 435）。先提交五項在未修產品碼上轉紅的回歸。
- `87952e26b` fix(session): 補齊已釋出列別名與收回保護（issue 435）。含 changelog fragment。
- `cf842e910`docs(session): 補齊別名歧義與收回限制（issue 435）。README 中英文、serialwrap-spec 及兩份發布 SKILL。
- 本報告另以交付文件提交記錄最終驗證。

## High／Medium 處理

| finding | 處理 | 證據與行為 |
|---|---|---|
| V053-ca8b4ba-1 High | fixed `87952e26b` | 舊 RELEASED 列仍以非 YAML sid 存在時，同 COM 新 target 自動開埠前必須有同次掃描唯一證明是不同板。單獨先看到 target 名稱不是證據；舊名晚到也不自動搬移。`d2_old_released_name_arriving_last_never_auto_opens` 涵蓋離線及首掃失敗，每輪等 attach 作業結算後都斷言開埠數為零。 |
| V053-ca8b4ba-2 High | fixed `87952e26b` | 區分沒有足夠證據與已知多板共名；後者連同字串也拒絕搬移。`d3_equal_but_ambiguous_name_keeps_old_row` 保留舊列、零開埠、沒有搬移 META。沒有任何 WAL 記錄時檔案可以尚未建立，測試僅將 NotFound 視為空記錄，其他讀檔錯誤仍失敗。 |
| V053-ca8b4ba-3 High | fixed `87952e26b` | 明確 device attach 以最新原始掃描核對列內名稱與 target 的有效名稱。無法確認同板或已分屬不同板時，不提供可開埠的實體，沿用 DEVICE_NOT_PRESENT、保留 RELEASED。`d3_migrated_names_split_between_boards_reject_reclaim` 先成功搬移，再換插槽成兩板，以同一份 state.json 連續重啟三次，每次明確收回均拒絕且 A／B 都零開埠。 |
| V053-ca8b4ba-4 Medium | fixed `87952e26b` | 裝置表依持久化 released 列的 sid 尋找實體化擁有者，不以其他 session 的第一個同名 binding 冒充。`d1_released_sid_wins_over_placeholder_binding` 驗證 COM0 由目前 YAML profile 成功收回、唯一一次開埠，COM1 在收回前後均 DETACHED。 |
| V053-ca8b4ba-5 High | fixed `87952e26b` | 提前計算 console 排除清單時只收集診斷，在原本成功啟動進入掃描的階段才輸出。`d5_rpc_backend_failure_has_no_early_console_warning` 以有效 profile、serial_console 空 mapping 與 bogus RPC backend 核對 exit 1 及完整 stderr，僅保留原有 backend 錯誤一行。 |

依指定順序確認：先阻擋已釋出板的自動開埠，再拒絕歧義／換插槽認錯板，最後確認單板的 released sid 不受其他 binding 取代。原有 D1 六向別名、D2、D3、D4 三次真檔重啟及 D5 一次掃描回歸均保留。

## 不成立主張

none。五項都以起點產品碼實跑轉紅，沒有自行略過或降級。

## 驗證

- 未改產品碼（ca8b4bada）先紅：8 passed／5 failed。失敗 ID：`d1_released_sid_wins_over_placeholder_binding`、`d2_old_released_name_arriving_last_never_auto_opens`、`d3_equal_but_ambiguous_name_keeps_old_row`、`d3_migrated_names_split_between_boards_reject_reclaim`、`d5_rpc_backend_failure_has_no_early_console_warning`。測試先提交為 3d72bcf60，再開始修產品碼。
- 最終 focused：`cargo test --locked -p sw-daemon --features test-fakes --test i435_released_alias_startup`，13 passed／0 failed。所有新增等待均等明確事件或作業結算，30 秒僅為失敗保護；沒有用固定睡眠判定成功。
- 既有相容性：`cargo test --locked -p sw-core --features test-fakes --test i420_yaml_target_authority`，78 passed／0 failed。
- 受影響 crate 整包：`cargo test --locked -p sw-core -p sw-daemon --features test-fakes --no-fail-fast`，包含 doc-tests，4,216 passed／3 failed／9 ignored，exit 101。sw-core 3,403 passed／0 failed／1 ignored；sw-daemon 813 passed／3 failed／8 ignored。數字不累加 focused 或後續診斷重跑。
- 失敗 ID：`handoff_stop::default_cli_update_scope_cannot_bypass_foreign_daemon`、`handoff_stop::handoff_then_successor_never_double_held`、`event_lifecycle::shutdown_aborts_long_handler_within_budget`。前兩支在 ca8b4bada 各自精確重跑，均為 0 passed／1 failed／23 filtered out，同樣在 support/handoff_cli.rs:60 找不到帶 test-fakes 的 debug CLI；保持 FAIL，屬 brief 明列例外，沒有拿 release CLI 假冒特製 CLI。
- 額外 event lifecycle 失敗保留原判：shutdown incomplete、event handlers not reaped: o.long，intake→exit 8,277 ms、stop→exit 8,327 ms。起點 event_lifecycle 檔案兩次各 4 passed，候選同檔一次 4 passed；另在 light-slot 上限內分兩波、每波最多四個前景工作執行起點同檔，八次亦各 4 passed，沒有變更時限或斷言；這些重跑不覆蓋整包 FAIL。起點 daemon 整包對照為 809 passed／7 failed／8 ignored：兩支相同 CLI 缺件，加上五支新增回歸的預期紅燈；event lifecycle 在該次整包為通過。仍沒有在起點重現同一 unreaped 失敗，未證明是起點問題，列為 SPEC-GAP 3。
- `cargo check --locked --workspace --tests --target x86_64-pc-windows-gnu`：exit 0，未執行 Windows 程式。
- 暫以起點發布輸入量測／重跑後，以 finally 精確還原本輪的四個檔案；量測後 issue 435 focused 再次 13 passed；所有起點對照還原後再跑交付 focused 亦為 13 passed，並核對四個檔案與已提交候選完全一致。
- `python3 scripts/rust/check_cfg_boundary.py`：exit 0。
- `python3 -m tools.contracts check`：ok=true、findings=[]；動態統計 BC 49／DF 27／SC 36，error_code 100、session_last_error 34。未硬編碼進任何檢查器。
- `python3 scripts/rust/gen_error_codes.py --check`：OK。
- `python3 tests/acceptance/regen_lock.py --check`：案例鎖與 L1 必要集合鎖兩項 OK；未寫入任何凍結檔。
- `python3 -m policy_check --repo .`：25 pass／0 fail／2 warn，無豁免；既有 R-19 CI 偵測提示及 R-22 懸空引用 advisory。
- 回歸歸屬：五項均可由 Rust 的記憶體裝置、正式啟動流程及隔離子行程覆蓋，不需要真板或另加 TestPilot 實機 case。
- 沒有修改 Python 程式或 Python 測試，故沒有觸及的 Python 測試需跑；依 brief 不跑全套 pytest，其一般 conftest 也會探測本輪禁止接觸的 production live 路徑。SKILL 受管區段由 contracts checker 核對。
- 全部測試以前景執行並等待結束，使用指定 light-slot／heavy-slot；PATH 移除 /mnt/*，TMPDIR=/tmp/sw.qDBIDr，CARGO_TARGET_DIR 使用 brief 指定的 v053-feat 快取。

命令原始輸出保留在 `/tmp/sw.qDBIDr`（本輪暫存證據，非版控成品）：red.log、green-final.log、i420.log、crates.log、windows-check.log、cfg.log、contracts.json、lock.log、error-codes.log、policy-final.log、heavy-results.json、release-cli-before.log、release-daemon-before.log、release-cli-after.log、release-daemon-after.log、sizes.json、green-restored.log、green-delivery.log、baseline-event-1.log、baseline-event-2.log、candidate-event.log、event-baseline-results.json、baseline-daemon-complete.log、baseline-daemon-result.json、baseline-event-parallel-results.json 及八份 baseline-event-parallel-N.log。

## SPEC-GAPS

1. brief 同時明列禁止 `cargo test --workspace`，末段又要求執行。本輪遵守明確環境禁令，以 sw-core、sw-daemon 的完整 crate 測試取代，不宣稱 workspace tests 通過。可行做法：(a) 由 driver 在整合環境執行；(b) 擁有者明確解除禁令後另輪執行。未跑 slice gate、Docker、Windows 程式、整個 pytest 或出口證據 driver。
2. behavior_changes、acceptance 與 coverage_map 按 brief 留給整合。本輪不改它們，建議擴充 BC-34 如下；可行做法：(a) 編排者於整合時一次登記並循既有凍結鎖程序補入必要案例；(b) 擁有者另授權專門的契約登記工作項目。本輪不以未登記冒充整合驗收。

3. 額外整包失敗尚未歸因：`crates/sw-daemon/tests/event_lifecycle.rs:197` 因 exit 1 失敗，對應 `crates/sw-daemon/src/daemon_main.rs:1860` 的非空 unreaped 回報。起點同檔兩次、八次受限並行與起點 daemon 整包都未重現，候選同檔也通過，因此不能主張 already fixed、起點既有或環境問題，原整包 FAIL 保持不變。停機 handler 的診斷／回收超出本輪五項別名搬移 finding；依「只做本 brief，範圍外停下該項」不修改相關實作、測試或時限。可行做法：(a) 編排者另開停機回收診斷項目，先補能定位未回收 handler 的事件證據，再以起點與候選對照；(b) 另行授權對此命名測試及其停止路徑建立決定性紅燈並修復，維持原退出碼、時間及行程樹斷言。本輪不使用重跑通過結果覆蓋原 FAIL。

## behavior_changes 建議條目

擴充既有 **BC-34**，不另配編號：

- 標題：已釋出列的同板別名搬移與收回保護（issue 435）。
- 影響：僅 Rust。沿用首次啟動掃描辨認 by-id、by-path、實體路徑任意組合及反向，唯一宣告者及原始 binding 條件不變。已知多板歧義時同字串也不得搬移。未解決歸屬的舊 RELEASED 列阻擋同 COM 改名 target 的自動開埠，直到同次快照唯一證明為不同板。裝置表以 released sid 辨認擁有者。明確收回前以最新快照確認列內名稱與 target 仍是同板，否則維持釋出並回既有 DEVICE_NOT_PRESENT。保護名稱不等於授權收回該名稱當下指向的其他板。初掃的 console 診斷不改既有啟動錯誤 stderr。
- 已知限制：離線、掃描失敗或缺資訊時不猜板，保留舊列且不重試搬移；舊名尚未出現時，同 COM 新 target 維持自動開埠閘。明確收回遇到原名缺失或名稱分歧需先由操作者核對路徑與 binding。完全同字串且沒有多板反證時沿用既有離線規則；沒有可辨識的穩定名稱時無法追蹤硬體身分。Windows 一般 COM 名稱仍無 aliases，不猜對應。state.json 與 Python 0.4.x 不變。
- 測試：`crates/sw-daemon/tests/i435_released_alias_startup.rs` 原有八支及本輪新增五支；`crates/sw-core/tests/i420_yaml_target_authority.rs` 的既有 Y9～Y12／H 系列。凍結集合由整合者登記，本輪未改案例分母、judge 或凍結鎖。

## 既有碼待辦

none。未處理其他分支或 S1 A／B 的範圍外 finding。

## 體積

同一工具鏈、release profile 與指定 target directory；在同一 worktree 暫用 ca8b4bada 的兩個 Rust 產品檔及兩份發布 SKILL，再精確還原本輪內容。CLI 與 daemon 依 v053 R3 **分開建置**，各自保留應有的 regex 特徵，再對複本執行 `strip --strip-all`。第一輪報告的 CLI 絕對大小與本次數字不同，不推斷差異原因；以下只比較本次同命令、同方法的起點／候選。

| 執行檔 | 起點 ca8b4bada bytes | 本輪 bytes | 本輪增量 bytes |
|---|---:|---:|---:|
| release CLI | 3,625,440 | 3,626,304 | +864 |
| release daemon | 6,189,272 | 6,184,384 | -4,888 |

Linux CLI 的裁決上限 3,610,910 bytes 仍未達標，候選超出 15,394 bytes；未放寬上限或宣稱體積 gate PASS。變更含內嵌 SKILL 資產，Cargo.toml、Cargo.lock 及所有 crate manifest 均未改，沒有新增相依。

## 交付狀態

五項 High／Medium 的實作、回歸及文件均已提交，交付提交後核對工作樹乾淨。整包仍保留一支未歸因的額外 FAIL，不宣稱本輪驗證條件全部完成。沒有 push、merge、部署或執行出口 driver。production daemon、其設定／狀態、真實 UART、其他 worktree、主 checkout 與 Docker 均不在本輪操作範圍；硬體及擁有者項目維持 BLOCKED-OWNER。

REMAINING: event_lifecycle::shutdown_aborts_long_handler_within_budget 的整包失敗尚未歸因，亦未在起點重現；除 brief 允許的兩支 CLI 缺件外，仍有此一額外 FAIL 阻擋整包驗證完成（SPEC-GAP 3）。
