# issue 435 第 1 輪交付

範圍：`feature/v053-feat`，起點 `848a2a93`。只修正 Rust 啟動時 RELEASED 列改歸 YAML target 對同板別名的辨認；Python 0.4.x 與 CLI／RPC／錯誤碼／設定鍵不變，沒有新增相依。

## 提交

- `cd9aaf6c` test(session): 先鎖定已釋出列別名搬移規則（issue 435）
- `133d655d` test(session): 固定重啟時鐘並驗證明確收回（issue 435）
- `b3bb9570` fix(session): 以首次掃描辨認已釋出列的同板別名（issue 435）
- `a6356010d` docs(session): 同步已釋出列別名搬移規格與驗證（issue 435）
- 本報告所屬後續文件提交：驗證環境以可分享路徑記錄（R-21），實際執行位置未變。

## High／Medium 處理

本輪為第 1 輪，brief 未附上一輪 A／B finding 清單；沒有可宣告 fixed／already fixed 的既有 finding ID。

issue 435：fixed `b3bb9570`。沿用初次掃描並在 RELEASED 實體化之前提供給搬移程序。不同名稱必須各自唯一對應同一個非空實體路徑；同板的所有別名宣告者一起計算，不能因其中一個字串剛好相等便忽略第二個 target。原始 binding override 指向別板仍阻擋搬移。舊列的欄位不變，WARNING／WAL META 不變。執行期同時保護原路徑及接手 target 的名稱，裝置表以實體化的 RELEASED 擁有者稱呼該板；明確 device.attach 可由目前 YAML profile 收回。

依指定審查順序核對：

1. D1／D2 的自動開埠與 TX 均為零，離線或首掃失敗後上線也不重試搬移。
2. D3 不以名稱交集的傳遞閉包認板；不同板及任一端名稱對應多板均不搬移。
3. Y9／Y11 仍要求唯一宣告者；成功搬移移除舊 session，保留 RELEASED；多個 target 宣告同板時舊列保留。

## 不成立主張

none。沒有略過任何已提供的 High／Medium。

## 驗證

- 新回歸在未修產品碼（848a2a93）上確認紅燈並先提交：3 passed／4 failed。失敗 ID：`d1_all_six_alias_directions_keep_released_without_open`、`d3_two_yaml_declarers_do_not_take_over_old_row`、`d4_real_state_file_survives_three_restarts_unchanged`、`d5_migration_uses_exactly_one_startup_scan`。
- 補強的明確收回測試於部分實作上先紅：`d1_explicit_reclaim_uses_current_yaml_target` 回 `DEVICE_NOT_PRESENT`，修正裝置表的 RELEASED 擁有者名稱後通過。固定測試牆鐘是為了讓既有 YAML alias 的 updated_at 可逐位元組比較，未放寬原始斷言。
- 最終 focused：8 passed／0 failed；D1 六向組合、D2 四種不可判斷情境、D3 兩端歧義與雙 target 均含在案例矩陣中。D4 使用真 state.json，首次搬移後連續三次完整啟動，檔案位元組、歸屬與 RELEASED 保護相同。D2 的晚到裝置也預先登錄可觀察的 FakeDevice，避免零開埠斷言空泛成立。
- sw-core 整包（test-fakes）：3,399 passed／0 failed／1 ignored，另補齊 core doc-tests 4 passed／0 failed（共 3,403 passed）。既有 ignored：`cap_posix_pty__endpoint_slave_never_exclusive`，未改判。
- sw-daemon 整包（test-fakes、--no-fail-fast）：809 passed／2 failed／8 ignored，exit 101。兩個受影響 crate 合計 4,212 passed／2 failed／9 ignored，不累加 focused 或首次未跑完的 daemon 重複數字。第一輪整包在 handoff_stop 的兩支 brief 已列例外停止，故補跑不提早終止的 daemon 整包，已執行所有後續測試及 daemon doc-tests。整包後僅新測試的停機 RPC 保護期限補齊至少 30 秒，再以 focused 8 支驗證；產品碼未再改動。
- 兩支例外維持 FAIL：`handoff_stop::default_cli_update_scope_cannot_bypass_foreign_daemon`、`handoff_stop::handoff_then_successor_never_double_held`。均在 support/handoff_cli.rs:60 因找不到帶 test-fakes 的 debug/serialwrap 而中止；沒有以 release CLI 假冒特製 CLI。該支援碼的起點／本輪 SHA-256 都是 b87d24a076547d851450ee56e92db3842cd0e8c817bfe4f718d599228bbcaa2a。已在同一 worktree 暫用 848a2a93 的兩個 Rust 產品檔精確重跑兩支：0 passed／2 failed／22 filtered out，失敗 ID 與缺件訊息相同；finally 精確還原本輪檔案並核對 SHA-256，還原後新回歸再跑為 8 passed／0 failed。
- daemon 既有 ignored（不計 PASS）：cap_windows_com__p7_event_fire、cap_windows_com__p7_login_ready、cap_windows_com__p7_quiet_banner_zero_tx、cap_interactive_desktop__windows_console_ctrl_triggers_orderly_stop、cap_posix_pty__wp59_attach_health_shape、cap_windows_native__launcher_gui_subsystem、cap_windows_native__launcher_parent_kill_kills_child、cap_windows_com__serial_console_end_to_end。
- `cargo check --workspace --tests --target x86_64-pc-windows-gnu`：exit 0（未執行 Windows 程式）。
- `python3 scripts/rust/check_cfg_boundary.py`：exit 0。
- `python3 -m tools.contracts check`：ok=true、findings=[]。動態統計：BC 49／DF 27／SC 36；error_code 100、session_last_error 34；這些為工具輸出，未硬編碼入驗證器。
- `python3 scripts/rust/gen_error_codes.py --check`：OK。
- `python3 tests/acceptance/regen_lock.py --check`：案例鎖及 L1 鎖兩項皆 OK；未寫入 acceptance、behavior_changes 或 coverage_map。
- `python3 -m policy_check --repo .`：25 pass／0 fail／2 warn（既有 R-19 CI 偵測提示及 R-22 懸空引用 advisory）；無豁免。
- 沒有修改 Python 程式或 Python 測試。未跑 pytest：一般 conftest 會主動探測 production daemon 與 live 路徑，本輪硬性禁止；SKILL 受管區段由契約檢查器驗證。
- 測試均經指定 light-slot／heavy-slot、PATH 移除 /mnt/*、TMPDIR=/tmp/sw.dWuXIS、CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/v053-feat，在前景等待完成；未跑 workspace tests、pytest 全套、slice gate、黑箱 suite、Docker、Windows 程式或出口 driver。

原始命令記錄保留於 `/tmp/sw.dWuXIS`（本輪暫存證據，非版控成品）：red.log、red-reclaim.log、green-final.log、crates.log、daemon-complete.log、windows-check.log、cfg.log、contracts.log、error-codes.log、lock.log、policy-final.log、release-before.log、release-after.log、sizes.json、baseline-known-failures.log、green-restored.log、core-doc-tests.log。

## SPEC-GAPS

- brief 同時明列「不跑 cargo test --workspace」及末段「然後 cargo test --workspace」。本輪遵守環境硬性禁令，以受影響的 sw-core、sw-daemon 整包測試驗證，不宣稱全 workspace 測試通過。可行做法：由 driver 在整合環境跑 workspace；或由擁有者在後輪明確解除本輪禁令後再跑。
- `contracts/behavior_changes.yaml` 與 acceptance／coverage 登記依 brief 留給整合，不在本輪修改；建議條目如下。

## behavior_changes 建議條目

建議擴充既有 **BC-34**，不自行配新編號：

- 標題：YAML target 改名後，已釋出列辨認同次啟動掃描的同板別名（issue 435）。
- 影響：只適用 Rust。Y9 的字串相等擴充為同次掃描唯一確認的 by-id／by-path／實體路徑任意組合與反向；所有別名宣告者及原始 bindings 一起判斷。成功時維持 RELEASED，移除舊 sid 的 released／binding／自動 alias，記既有 WARNING 與 WAL META；不自動 attach。rank、update 與 watcher baseline 共用原本的那一次掃描。state.json 欄位及舊列內容不變，沒有新的 RPC／CLI／錯誤碼／設定鍵。
- 已知限制：離線、初掃失敗、缺別名／實體路徑、名稱歧義時保留舊列，不猜測，之後上線亦不重試搬移；兩個 target 宣告同板不同路徑時不挑選其一。完全相同的字串仍沿用既有離線規則。Windows 一般 COM 名稱沒有 DeviceInfo.aliases，沿用字串相等規則。Python 0.4.x 不變。
- 測試：`crates/sw-daemon/tests/i435_released_alias_startup.rs` 的八支 d1～d5 回歸（六向別名、明確收回、離線／失敗／缺資訊、不同板、兩端歧義、三次真檔重啟、一次掃描、雙 target），以及既有 `crates/sw-core/tests/i420_yaml_target_authority.rs` 的 Y9～Y12／H1～H9。

## 既有碼待辦

none（本輪未擴張到其他分支的 finding）。

## 體積

相同工具鏈、release profile 與 target directory，對 `strip --strip-all` 的複本比較起點 `848a2a93` 與本輪產品碼加文件資產：

| 執行檔 | 起點 bytes | 本輪 bytes | 增量 bytes |
|---|---:|---:|---:|
| release CLI | 3,966,264 | 3,967,416 | +1,152 |
| release daemon | 6,180,408 | 6,189,272 | +8,864 |

CLI 已超限約 13 KB 是 brief 指定的既有背景，本輪沒有放寬上限或宣稱體積 gate PASS；新增的 SKILL 說明也是內嵌發布資產，量測包含它。Cargo.toml、Cargo.lock 及所有 crate manifest 均未改動，沒有新增相依。

## 交付狀態

實作、測試、commit 與文件由本輪完成，提交後已核對工作樹乾淨；不 push、不 merge、不部署，不跑出口證據 driver。不接觸 production daemon、設定／狀態、真實 UART、Windows 程式、Docker 或其他 checkout。硬體及擁有者項目維持 BLOCKED-OWNER。

REMAINING: none
