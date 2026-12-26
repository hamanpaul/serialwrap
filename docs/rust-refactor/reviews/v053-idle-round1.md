# C5 第一段，第 1 輪

起點 `ebc8c1ca`，分支 `feature/v053-idle`。本輪沒有收到上一輪本段 A／B 審查報告；不將其他分支的 finding 納入本輪。擁有者／硬體項目維持 BLOCKED-OWNER。未 push、merge、rebase、執行出口證據 driver 或修改契約／驗收鎖。

## 等待點與驗證對照

| 等待點 | 改前週期 | 改後等什麼 | 由誰喚醒 | 證明 |
|---|---|---|---|---|
| `Clock::wait_until_or_cancel` | 正式期限；假時鐘既有具體型別訂閱 | 取消、時鐘變動、原期限 | 每次假時鐘前進廣播；正式時鐘永不發通知 | `v053_idle_clock` 的 I1 廣播、native never、檢查至等待空窗、I5 50 ms；core 的 wrapped／script clock 兩列確認轉送 |
| session-manager `PUMP_POLL` | 20 ms | watcher、manager note、停止；正式版另有 30 s 保底 | watcher 通道（含既有每秒 Tick）、actor note 通道、`SessionManager::drop` | `i2_i4_manager_waits_without_periodic_timeout`、`i5_manager_watcher_delta_wakes_within_50ms`、`i5_manager_note_wakes_without_synchronous_pump`、`i5_i6_manager_drop_wakes_parked_thread` |
| reaper | 50 ms | command、control event、停止／允許退出；正式版 30 s 保底 | `reaper_cmd_tx`、`reaper_event_tx`、`request_stop`、`allow_exit`、來源斷線 | `i2_i4_i5_i6_reaper_wait_command_receipt_and_stop` 分別量 command／DrainDataBarrier／WorkerStopped／stop；`i2_reaper_disconnected_command_source_waits_for_receipt` 量來源斷線 |
| deliverer `custody.rs`／`Shared::step_delivery` | 20 ms（無義務／Pending）；既有退避期限 | **未改，SG-1** | 尚需新義務、取消、gate 變動、停止、重試期限通知 | 未完成 I2～I5，不列 PASS；session 新增／移除對送達者的喚醒亦未完成 |
| event-matcher | 100 ms | 一格持久通知；正式版 30 s 保底 | `feed_line`、成功的 `replace_rules`、`stop` | `i2_i4_i5_i6_i7_matcher_empty_rules_add_feed_and_stop`、`i5_matcher_rule_update_wakes_within_50ms`、`i6_matcher_stop_budget_includes_wait_registration_stall` |
| ttyMCU 端點 | 300 ms | master 可讀／IoWaker；正式版 30 s 保底 | flasher 首次寫入、`EndpointShutdown` | `i2_i4_i5_i6_endpoint_waits_for_io_or_shutdown` 分別量首次 read／stop；只開啟不寫入的差異見 SG-4 |

| 規則 | 本輪測試入口 | 實際狀態 |
|---|---|---|
| I1 | PAL `i1_*` 三列、core wrapped／script clock 兩列 | 通知／空窗／轉送已測；deliverer 期限接線未完成 |
| I2 | 四個 worker 的 `i2_*`，含斷線來源回收 | 四處自身等待已改；manager 仍收既有 1 Hz Tick；deliverer 保留 20 ms，SG-1／SG-3 |
| I3 | PAL counter 一列、manager／reaper 故意不通知兩列 unit | 快照計數已測；嚴格漏通知判別未完成，SG-5 |
| I4 | PAL `i4_*` 與四個實際等待點的 None 觀察 | test-fakes 沒有保底，不以保底救回漏通知 |
| I5 | Clock、watcher、manager note／Drop、reaper command／barrier／receipt／斷線、規則／行、端點資料／停止的 50 ms 斷言 | 已測來源通過；deliverer／session 增減與純 open 尚未完成，SG-1／SG-4 |
| I6 | 各 worker 停止、原有 crate 期限案例、matcher 註冊停滯故障 | 保留預算；初測 file-push 停止逾時未釐清，不能隱去 |
| I7 | matcher 無規則停放、規則新增與收行、既有 matcher 18 列 | 保留既有建立／失敗處理，無規則時不週期醒來 |
| I8 | trait object 共用邏輯、Windows fake 能力一列、Windows GNU typecheck | 僅編譯／記憶體證據；原生及硬體仍 BLOCKED-OWNER |

新增回歸共 22 列：PAL integration 7、core integration 13、core unit 2。每次等明確事件的失敗保護均為 30 秒；50 ms 是取得事件後的延遲斷言。停止預算故障注入先等明確的「卡在註冊等待」事件，再測既有 2 秒 WARNING／返回，最後明確釋放並收完 worker，沒有遺留測試 thread。

I3：各等待點持有自己的 `MissedWakeCounter`；保底分支以待處理快照決定是否累加並記一次 WARNING，未增加 health.status 欄位；目前快照不足以區分剛到事件與真正漏通知，嚴格的「早該處理」診斷仍見 SG-5，不能宣稱 I3 完整符合。`i3_safety_counts_only_overdue_work` 驗證計數及 30 秒常數；兩列 unit 故意不送通知，分別驗證 manager closed 及 reaper 允許退出會被診斷。這是故障條件／診斷函式的動態證據，沒有宣稱曾等正式版 30 秒保底的整合故障。

I4：`test-fakes` 下保底為 `None`；各 worker 的觀察入口回報真正的等待參數，不以 sleep 推測停放。漏通知會卡到測試的 30 秒失敗保護，不會被保底救回。I7 保留既有 matcher thread，無規則時完全停放；未改成按需建立，spawn 失敗的既有 `expect` 不變。

I8：manager／reaper／matcher 使用相同跨平台通道邏輯，正式時鐘在兩平台均回永不就緒的 receiver。Windows 的 ttyMCU 能力仍為 false，不建立端點，`i8_windows_endpoint_remains_absent` 為記憶體能力測試。本段已改來源沒有 Windows 專用輪詢例外；未改的 deliverer 仍為兩平台 20 ms。沒有原生 Windows、com0com 或實體 UART 實跑證據，相關硬體驗收仍為 BLOCKED-OWNER。

## 依序檢查空窗、保底與停止

1. **檢查至等待空窗**：Clock 先訂閱再讀期限；通知可合併但會保留未讀的一格，醒來重讀現在時間。包裝假時鐘必須明確轉送，trait 不提供靜默 never 的預設實作。ScriptClock 先公布同一時刻的 RX／取消，再廣播前進，時間運算不變。manager 的 watcher／note 為保留訊息的通道，Drop 先設 closed 再送獨立通知。reaper 的停止與允許退出也有保留一格的通知，command／event 斷線後移出 select，仍收完在途回條。matcher 在 queue 檢查後以持久通知等待，不依賴一次性的 Condvar notify。ttyMCU 在啟動 thread 前已註冊 shutdown waker。
2. **保底不遮蔽**：正式版只保留 30 秒診斷；test-fakes 一律沒有這個期限。自查另外補紅燈，抓出只看 queue 會漏算 closed／allow_exit 的問題；修正未改退出條件。沒有調整 bench judge、FAIL／INSUFFICIENT、案例分母或 acceptance lock。
3. **期限與停止**：未變更 command、重試、drain、probe、holder、pump、join 的既有期限。manager 改成即時停止通知。matcher stop 不取得 queue 鎖，先發旗標／通知，再以原有 2 秒等 done；即使等待註冊故意停滯也能按預算 WARNING 並返回。ttyMCU `grace` 參數保留相容入口，idle loop 不再以它作週期；EndpointShutdown 的既有 waker／join 預算未改。deliverer 原有等待保留，不能宣稱此項已完成。

## High／Medium 與不成立主張

沒有上輪本段 High／Medium 可逐條承接，沒有不成立主張。自查發現並修正：

| 問題 | 先紅的提交／證據 | 處理 |
|---|---|---|
| 初始 20／50／100／300 ms 等待 | `01285c72`；`red-waits.log` 2 passed／4 failed | fixed `3cc5d70c`（deliverer 除外） |
| 指令來源已斷線、仍有回條時 reaper 空轉 | `b979753c4`；`red-disconnected-command.log` 0 passed／1 failed | fixed `42a3761f6` |
| 保底診斷漏計 manager closed／reaper allow_exit | `e39220d67`；`red-i3-flags.log` 0 passed／2 failed | fixed `da2fcb412` |
| 包裝與腳本假時鐘沒有變動通知 | `800fea726`；`red-wrapped-clock.log`、`red-script-clock.log` 各 0 passed／1 failed（30 秒） | fixed `b081ab232` |
| 規則更新未喚醒；matcher 取 queue 鎖會使 stop 超過原有預算 | `71abc4cbb`；`red-matcher-events.log` 1 passed／2 failed（30 秒） | fixed `febb3ef86` |

Clock 新介面最早在 `red-clock.log` 是缺方法／符號的編譯紅燈，沒有冒充執行期失敗。`8a2eebe6`／`b35dcff44` 補上收件、關閉延遲與紅燈收尾證據。最後將規則更新的等待回報收完才量 feed，避免把前一事件的回報誤當作求值完成，沒有刪除或放寬斷言。

## 驗證

<!-- FINAL-GATES -->
| 檢查 | 原始結果 |
|---|---|
| 新增回歸 | PAL 7＋core integration 13＋core unit 2＝22 passed；`focused-{clock,core,i3}.log` |
| 既有 matcher／CLI 受影響檔 | matcher 18、CLI 4 passed；CLI 僅補固定時鐘的 never 通知實作 |
| 受影響 crate 預設整包（第一次） | **4780 passed／8 failed／53 ignored，exit 101**；`crates-final.log`；兩個 handoff 先決條件例外＋下列 6 個待釐清失敗 |
| 同版本預設整包重跑 | **4786 passed／2 failed／53 ignored，exit 101**；`crates-recheck.log`；只有 brief 允許的兩個 handoff 先決條件例外；secret-window 全檔 44 passed；不覆蓋初測紅燈 |
| actor=10 整包（core＋daemon） | **4210 passed／11 failed／9 ignored，exit 101**；`actor10-final.log`；11 個 ID 全在起點同設定重現，沒有新增失敗 ID，原始 gate 仍 FAIL |
| hub=100 整包（core＋daemon） | **4206 passed／15 failed／9 ignored，exit 101**；`hub100-final.log`；15 個 ID 全在起點同設定重現，沒有新增失敗 ID，原始 gate 仍 FAIL |
| Windows GNU workspace＋tests 交叉編譯 | **exit 0**；`windows-check-current.log`，12.32 秒，含 `--features test-fakes`；另有最新 sw-core lib 焦點檢查 exit 0（2.57 秒）；未執行 Windows 程式 |
| cfg 邊界 | exit 0；`cfg-postbench.log` |
| 契約檢查 | exit 0，`ok=true`、`findings=[]`；`contracts-postbench.log` |
| 驗收鎖唯讀檢查 | exit 0，兩項 OK；`lock-postbench.log`；未變更鎖 |
| policy check | exit 0，25 pass／0 fail／2 warn（R-19 gate 解析、R-22 既有懸空引用）；`policy-postbench.log` |
| Python | 無受影響的已追蹤 Python 檔，未跑 pytest；完整 tests／blackbox／slice 皆依 brief 禁止未跑 |

預設整包額外失敗均在 `sw-daemon::issue311_window_regression`：

- `issue311_deferred_same_chunk_stops_secret_tx_after_first_line`
- `issue312_f7_queued_matcher_preserves_partial_secret_for_later_echo`
- `issue312_f7_overflow_repaint_keeps_later_secret_echo_masked`
- `issue312_f7_overflow_keeps_masking_across_registered_secret_lines`
- `issue312_window_reader_line_end_before_writer_return_masks_one_more_line`
- `issue312_f7_queued_matcher_masks_later_secret_before_earlier_echo`

部分案例的 `event.tail` 已有預期 `fire_completed`，但 counter 仍落後；目前只是診斷線索，尚未將其判為既有碼／環境問題。候選同版本、預設設定同檔連跑兩次（`current-window-repeat1.log`／`repeat2.log`）均為 44 passed／0 failed，分別 5.09／5.10 秒；不覆蓋原始整包紅燈，起點也以預設設定同檔連跑兩次（`base-window-default1.log`／`default2.log`），均為 44 passed／0 failed；因而尚未證明 6 個失敗在起點已存在。為避免覆寫當時仍在執行的候選 debug 產物，這兩次起點診斷使用同一 CARGO_TARGET_DIR 內 `v053-base-check` profile（以 `--config profile.v053-base-check.inherits="dev"` 完整繼承 dev；原 test profile 亦繼承 dev，均為 unoptimized＋debuginfo）。此 profile 僅作對照，不取代必要整包 gate。候選再以同版本重跑整個 PAL／core／daemon（`crates-recheck.log`），secret-window 為 44 passed／0 failed，整包只有兩個 handoff 先決條件失敗。這構成同範圍兩次整包的失敗集合不同；沒有失敗當下完整負載／I/O 與殘留程序證據，仍不把原因裁定為環境或已知 flaky，見 SG-6。原始 log 在本 worktree 的 `target/v053-idle/logs/`，統計按 Cargo target 最終 test summary 加總（本組沒有重複計入子行程 summary），不提交含主機資訊的原始檔。
<!-- /FINAL-GATES -->

初次長測期間曾同時更新原生 Cargo 產物，出現 doctest `E0460`／`E0463`（sw-pal／sw-core 版本不一致）。這是本輪驗證安排問題；保留原始 `hub100.log`，不列為產品通過或起點既有失敗。最終長測固定版本，與起點重建序列執行。

## 起點對照與既有碼待辦

起點來源由 `git archive ebc8c1ca` 展開於本 worktree 的 `target/v053-idle/baseline-src/`，沒有建立／修改其他 worktree。起點與候選使用同一指定 CARGO_TARGET_DIR；切換來源時更新來源時間戳，確認 build log 的來源路徑，避免 Cargo 沿用另一快照產物。對照保留原案例與斷言，不用 flaky 名稱放行。

<!-- BASELINE-RESULTS -->
以下是起點的失敗檔案整包重跑，不是全 crate 的基線通過宣告。`regex-lazy-dfa,regex-perf` 依 daemon 的 feature union 啟用；`--no-fail-fast` 保留所有檔案結果。原始 exit code 均為 101。

| 設定／log | passed | failed | ignored |
|---|---:|---:|---:|
| actor=10，`base-actor-core1.log`（console echo／custody／flash coordinator） | 112 | 4 | 1 |
| actor=10，`base-actor-core2.log`（human TX／lease self-test） | 64 | 2 | 0 |
| actor=10，`base-actor-daemon.log`（dispatch／handoff／RPC console） | 324 | 5 | 1 |
| hub=100，`base-hub-core.log`（console echo／hub） | 19 | 11 | 0 |
| hub=100，`base-hub-daemon.log`（handoff／i329／issue311） | 67 | 4 | 0 |

actor=10 同時重現的失敗 ID：

- `sw-core::console_echo_latency::console_input_flood_keeps_control_latency`
- `sw-core::console_echo_latency::console_keystroke_echo_p99_under_10ms`
- `sw-core::custody::test_dr1_d_release_not_enqueued_keeps_ledger_then_next_release_completes`
- `sw-core::flash_coordinator::stop_during_multi_candidate_probe`
- `sw-core::human_tx_lane::human_tx_ledger_drains_after_1000_keys`
- `sw-core::lease_selftest::selftest_probe_drain_race_golden`（238.49 秒；原有 1000 回合，單一路徑而證據不足）
- `sw-daemon::dispatch::wp510r_i23_rpc_offline_invalid_retire_terminal_full_poll_completes_attach`
- `sw-daemon::handoff_stop::default_cli_update_scope_cannot_bypass_foreign_daemon`
- `sw-daemon::handoff_stop::handoff_then_successor_never_double_held`
- `sw-daemon::rpc_console::attach_timeout_rollback_survives_full_control_and_data_lanes`
- `sw-daemon::rpc_console::attach_timeout_rollback_survives_full_control_lane`

hub=100 同時重現的失敗 ID：

- `sw-core::console_echo_latency::console_echo_sample_rejects_local_echo`
- `sw-core::console_echo_latency::console_keystroke_echo_p99_under_10ms`
- `sw-core::console_hub::control_overflow_closes_console`
- `sw-core::console_hub::full_mailbox_pauses_reading_without_blocking_hub`
- `sw-core::console_hub::slow_console_does_not_block_reader_or_other_console`
- `sw-core::console_hub::telnet_accept_paused_at_32`
- `sw-core::console_hub::hub_rx_queue_full_drops_and_counts`
- `sw-core::console_hub::critical_close_when_cmd_queue_full`
- `sw-core::console_hub::greeting_written_before_any_fanout_bytes`
- `sw-core::console_hub::full_pending_does_not_spin`
- `sw-core::console_hub::scan_does_not_grow_pending_beyond_cap`
- `sw-daemon::handoff_stop::default_cli_update_scope_cannot_bypass_foreign_daemon`
- `sw-daemon::handoff_stop::handoff_then_successor_never_double_held`
- `sw-daemon::i329_release_keeps_pty_daemon::i329_daemon_release_attach_keeps_same_pty_fd_bidirectional`
- `sw-daemon::issue311_window_regression::issue312_unfinished_wal_record_survives_abrupt_process_exit`

兩個缺特製 CLI 的 handoff 案例另有無延遲設定的起點逐例紅燈（`base-handoff-cli.log`／`base-handoff-successor.log`，各 0 passed／1 failed），符合 brief 明列例外；仍保留 FAIL。CLI 聚焦測試後 profile 目錄已出現 feature CLI；候選最終兩支分別停在缺 `SW_TEST_SERIALWRAP_NO_FAKES`（`handoff_cli.rs:51`）與缺 feature release manifest（`:101`），而非最初缺 feature 檔案（`:60`）。仍是相同兩支先決條件未滿足的 FAIL，不把它們列為通過。其餘上述失敗屬既有碼待辦，沒有改斷言或產品程式來取得全綠。

初測 `actor10.log` 的 `handoff_file_push_after_last_probe` 曾在 13.918 秒觸發停止有界斷言；起點本次同檔通過，尚不能歸為既有問題。起點另以隔離的 dev 繼承 profile、actor=10 重跑同檔（`base-actor-handoff-repeat.log`）為 22 passed／2 failed，file-push 再次通過；初測停止時間失敗仍未在起點重現。候選最終 actor=10 的 file-push 也通過；不能據此宣稱初測根因已定位，原始失敗仍保留。
<!-- /BASELINE-RESULTS -->

本輪不修 `graceful_stop.rs`、其他 S1 分支或硬體驗收。若起點同範圍未重現某失敗，該項仍待查，不推定為環境問題。

## 交錯量測

<!-- BENCH-RESULTS -->
受測執行檔已完成 release 建置（1 分 24 秒），兩側複本皆已剝符號；候選複本經 `file` 確認為 stripped ELF，起點 SHA-256 再核對未變。入口為本 worktree 的 `target/v053-idle/base/` 與 `target/v053-idle/candidate/`。

| 版本／執行檔 | SHA-256 | bytes |
|---|---|---:|
| 起點 serialwrapd | `a9cb95a2f4379ab6f93250b23b5f7385aaf1afdc55a4165f35e30f4dfd08a259` | 6180408 |
| 起點 serialwrap | `af7780894aacbed9375ac95d2afab0881a5a39bdd2fc81d16d514a0390f8d66e` | 3966264 |
| 候選 serialwrapd | `738acb44231c5f280a0bfbfdf31422b7b8bb9016a695c48647285160fa805832` | 6190256 |
| 候選 serialwrap | `62761880ba4f219945b00c533d497271df00b8e28f6fa16d5518917c1b1715ab` | 3966744 |

量測入口為 [本輪附件](v053-idle-round1-bench.py)，內部仍呼叫原版 `bench_v053 idle` 的場景、取樣、清理與判定。實測為 Linux／WSL2 host、PTY 假板的 0／1 session；沒有真實 UART／com0com 或 Windows 執行證據。固定參數：`--rounds 5 --only idle_s0,idle_s1 --pidns host --wait-quiet 0`，未使用 quick、long、負載上限覆寫、最少輪數覆寫或替換指標表。每窗 nominal 60 秒，原版另有 15 秒暖機加 2 秒穩定等待；每場景兩側各一次整窗暖機資料保留但不併入正式五輪。

工具只接受內建基準 label，使用 `0.5.2`（起點 VERSION），並以 `--base-sha256` 明確覆寫兩支預期雜湊為本輪 `ebc8c1ca` 建置物；實際基準不是已發布的 0.5.2 bundle。候選為 `e85948db1e7921239ee0ab30fc33f7f069186277`；原版記錄的開始／結束 commit 相同，兩次 dirty 均 false，`commit_changed=false`、`void_reason=null`、`metrics_canonical=true`、`limits_overridden=false`。兩側執行檔在結束時重新核對沒有變更。

20 個正式樣本與 4 個暖機樣本均完整、worker errors 與 cleanup errors 皆空；324 筆執行緒紀錄全為兩次 snapshot 都存在，沒有新建／消失 TID。0 session 每窗 10 threads，1 session 每窗 17 threads。五輪依原版順序 AB／BA／AB／BA／AB，因依 brief 用奇數五輪，先後不是完全平衡（`order_balanced=false`）。

**原版結果：已量測四列全部 INVALID；其餘六個未量測列維持證據不足。工具 exit 0 只表示收集完成，不能當作效能 PASS。** 0 session 最大 load 32.88、1 session 最大 load 14.40，均超過固定上限 4；1 session 基準 CPU 輪間差距 25.2%，超過固定上限 10%。未降低上限或剔除任何輪次，也不報倍率。 原版 `judge.py:302–303` 另要求閒置要有一次連續 25 分鐘的 long 資料；依 brief 執行的 60 秒資料僅作診斷，不自行延長或放寬此判定。

以下是原始觀測中位數（每側五輪），僅供診斷；不據此宣稱達標：

| session | 起點 CPU ms／60 s | 候選 CPU ms／60 s | 起點喚醒／s | 候選喚醒／s | 目標 CPU／喚醒 | 原版判定 |
|---:|---:|---:|---:|---:|---|---|
| 0 | 243.256 | 99.891 | 154.264 | 72.115 | ≤4.3 ms／≤1.5 次 | INVALID |
| 1 | 309.384 | 174.781 | 184.579 | 102.414 | ≤14.4 ms／≤1.8 次 | INVALID |

[逐 TID 原始數據](v053-idle-round1-threads.csv) 有 324 列，包含正式樣本與標為暖機的樣本，每列保留場景、版本、輪次、TID、名稱、實際取樣秒數、自願切換數與 CPU 毫秒；不是只有群組加總。喚醒依原量測台定義以自願 context switch 差值計。下表為各名稱群組五輪中位數，CPU 已正規化為 60 秒；行程 CPU 使用原版 process CPU clock，不把各列中位數相加冒充行程 CPU。Linux comm 只有 15 字元：1 session 的 `serialwrap-sess` 含 manager 與 actor 兩個 TID，`serialwrap-open` 也有兩個 TID，因此表列合計；CSV 可逐 TID 分開核對，不能把 `serialwrap-sess` 合計冒稱為單一 manager。

**0 session；下列亦僅為 INVALID 環境的診斷觀測。**

| Linux comm | TID 數／窗 | 起點喚醒／s | 候選喚醒／s | 起點 CPU ms／60 s | 候選 CPU ms／60 s |
|---|---:|---:|---:|---:|---:|
| `event-matcher` | 1 | 9.99983 | 0.03333 | 10.828 | 0.050 |
| `rpc-acceptor` | 1 | 20.28299 | 20.28301 | 30.011 | 32.046 |
| `serialwrap-deli` | 1 | 49.73249 | 49.71594 | 56.079 | 59.333 |
| `serialwrap-devi` | 1 | 0.99998 | 0.99998 | 6.095 | 6.601 |
| `serialwrap-reap` | 1 | 19.94966 | 0.03333 | 35.284 | 0.079 |
| `serialwrap-sess` | 1 | 49.99894 | 0.99998 | 99.713 | 2.189 |
| `serialwrap-sigw` | 1 | 0.00000 | 0.00000 | 0.000 | 0.000 |
| `serialwrap-stat` | 1 | 0.00000 | 0.00000 | 0.000 | 0.000 |
| `serialwrap-ttyM` | 1 | 3.31661 | 0.03333 | 5.000 | 0.050 |
| `serialwrapd` | 1 | 0.00000 | 0.00000 | 0.000 | 0.000 |

**1 session；下列亦僅為 INVALID 環境的診斷觀測。**

| Linux comm | TID 數／窗 | 起點喚醒／s | 候選喚醒／s | 起點 CPU ms／60 s | 候選 CPU ms／60 s |
|---|---:|---:|---:|---:|---:|
| `daemon-log` | 1 | 0.00000 | 0.00000 | 0.000 | 0.000 |
| `daemon-stderr` | 1 | 0.00000 | 0.00000 | 0.000 | 0.000 |
| `event-matcher` | 1 | 9.98313 | 0.03333 | 11.643 | 0.044 |
| `rpc-acceptor` | 1 | 20.28288 | 20.28286 | 30.796 | 34.313 |
| `serialwrap-cons` | 1 | 4.99989 | 4.99988 | 11.659 | 11.931 |
| `serialwrap-deli` | 1 | 49.71562 | 49.71566 | 56.293 | 63.787 |
| `serialwrap-devi` | 1 | 0.99998 | 0.99998 | 7.771 | 7.613 |
| `serialwrap-open` | 2 | 0.00000 | 0.00000 | 0.000 | 0.000 |
| `serialwrap-reap` | 1 | 19.94958 | 0.03333 | 34.396 | 0.068 |
| `serialwrap-rx-C` | 1 | 4.98322 | 4.98322 | 9.899 | 10.471 |
| `serialwrap-sess` | 2 | 70.33178 | 21.33284 | 142.514 | 44.783 |
| `serialwrap-sigw` | 1 | 0.00000 | 0.00000 | 0.000 | 0.000 |
| `serialwrap-stat` | 1 | 0.00000 | 0.00000 | 0.000 | 0.000 |
| `serialwrap-ttyM` | 1 | 3.31659 | 0.03333 | 5.131 | 0.054 |
| `serialwrapd` | 1 | 0.00000 | 0.00000 | 0.000 | 0.000 |

0 session 的 manager 約 1 Hz 有明確來源：`daemon_main.rs:93` 保留 watcher 每秒掃描，`sw-pal/src/device_watcher.rs:176` 每輪送 `WatcherEvent::Tick`；`session_manager.rs` 的 Tick handler 服務 WAL 延後輪替與名稱穩定計數。它已無自己的 PUMP_POLL，但仍被範圍外的固定 Tick 喚醒。不可為了數字好看直接濾掉 Tick 而改變既有 WAL／名稱等待期限；後段需連同 producer 與下一期限契約處理。reaper、matcher 與 ttyMCU 的約 0.03333 次／s 對應正式版 30 秒保底；deliverer 與 RPC 仍約 50／20 次／s，1 session 還有未改的 actor／hub／RX 來源，整體目標尚未完成驗收。

[原版 daemon stop 的診斷附件](v053-idle-round1-stops.csv) 有 24 列。20 個正式樣本及 4 個暖機的 daemon 都以 0 結束，沒有強制 kill；以下正式五輪只列耗時觀測。它包括 Python 原版 `Popen.wait` 的輪詢粒度，不是各個 Rust 停止步驟的精密時間，也不能解釋初測 file-push 失敗：

| session／版本 | 正式筆數 | 停止中位數 ms | 最大 ms | 結束碼 |
|---|---:|---:|---:|---|
| 0／起點 | 5 | 31.695 | 63.917 | 全部 0 |
| 0／候選 | 5 | 31.680 | 64.239 | 全部 0 |
| 1／起點 | 5 | 63.963 | 114.098 | 全部 0 |
| 1／候選 | 5 | 63.949 | 114.104 | 全部 0 |

原版完整 JSON／Markdown 留在 `/tmp/sw.YmoWbG/v053-idle-bench-r1/v053-idle-round1.{json,md}`；未提交包含主機資訊的原始報告。完整 argv／雜湊在本機 `target/v053-idle/bench-command.json`，逐輪附件在 `target/v053-idle/per-thread.jsonl`，stdout 在 `target/v053-idle/logs/bench.log`。兩份 CSV 是從實際附件逐列匯出，沒有使用測試數字或省略失敗輪次。
<!-- /BENCH-RESULTS -->

## SPEC-GAPS

- **SG-1，BLOCKED-OWNER：deliverer 事件來源的檔案邊界**。`session_manager.rs::Shared::step_delivery` 的無義務／Pending 回 20 ms；`AdmissionGate::thaw`、`commit_handoff`、`freeze` 只通知自身 `handoff_settled` Condvar（`admission.rs:252–343`），沒有供 deliverer 同等等待的廣播。直接刪週期會漏掉 Pending 解除，也不能同時處理新義務與停止。做法 A：核准修改 `admission.rs`，在同一 gate 鎖下提供變動訂閱，再接義務／關閉通知與既有重試時鐘。做法 B：由 admission owner 先交付相同介面，本線承接接線。保留現況，不以 30 秒保底遮住；I2～I5 及新增／移除、取消、gate 凍結／解除的逐來源測試未完成。
- **SG-2：workspace 測試互斥指令**。brief 禁止 `cargo test --workspace`，末段又要求執行；未有進一步裁決，維持禁止，執行受影響 crate。做法 A：維持本輪範圍，交由整合 driver 全測。做法 B：明確授權本輪 workspace 全測。沒有跑 slice gate、全套 pytest、blackbox、Docker 或 Windows 程式。
- **SG-3：總效率門檻仍需後段整合**。本段排除 hub／UART reader／mailbox／watcher／RPC，加上 SG-1，不能宣稱整個 daemon 已達 0／1／4／8 session 的總喚醒門檻。做法 A：保留本輪逐 thread 診斷，後段整合後重測。做法 B：編排者另開後段承接，仍維持原門檻；不放寬 60 秒量測的 judge。
- **SG-4，BLOCKED-OWNER：flash 端點「被開啟」的可觀測事件**。既有 `on_flash_open` 實際由 master 第一次成功 read 觸發；keepalive 開著時，外部只 open slave 而不寫 bytes 不會使 master 可讀。本輪只證明首次寫入在 50 ms 喚醒，未將它冒稱為 open 事件。做法 A：裁決 I5 沿用既有首次資料語意。做法 B：另授權 PAL 的跨平台 open 通知 seam 與實機驗證；不得用週期探查假裝事件。

- **SG-5，BLOCKED-OWNER：I3「早該處理」的定義與通知競態**。現在 `manager_wait_overdue`／`reaper_wait_overdue` 及 matcher 保底只看 queue／停止旗標；沒有入列時間或世代。當事件與 30 秒計時器同時就緒，select 可以選到計時器；新事件剛入列也會被記成漏喚醒，快照無法證明它已等超過 I5 的 50 ms。ttyMCU 在 timeout 後的零逾時可讀檢查，也無法分辨「原本漏醒」與「timeout 後才來的 bytes」（`flash_endpoint.rs:178–190`）。此為可構造的靜態競態，未以正式 30 秒故障注入動態重現；不能把目前 counter 單元測試當成嚴格正確的漏通知證據。做法 A：裁決逾時定義後，授權事件入列時間／通知世代（watcher、通道與 PAL readiness 的來源需共同提供），只在符合逾時且沒有可消費通知時記錄。做法 B：擁有者明確接受將此診斷定義為「保底選中時仍有 pending」並調整訊息／規則，不將它宣稱為已證明漏通知。現行程式只有 pending 快照啟發式；做法 B 尚未取得核准，因此 I3 保持未完成，不能把現狀判為嚴格漏通知診斷。未擴改被排除的 watcher／PAL readiness 來源。

- **SG-6：初測失敗根因尚未釐清**。預設整包最初的 6 個 secret-window 失敗，候選／起點各兩次同檔重跑均通過；候選再跑整包也通過該檔。初測 actor=10 的 `handoff_file_push_after_last_probe` 停止有界失敗，起點同檔兩次與候選最終預設、actor=10、hub=100 設定亦未重現。它們尚未被定位修復，也未證明在起點存在；不能以 flaky 名稱放行。做法 A：由整合環境保留失敗當下程序／負載／I/O 與事件時間線，在相同工作量下重現後歸因。做法 B：授權在事件 counter／dispatcher 與停止路徑增加只供診斷的時間線，以同一命名案例先紅再修；本輪不擴改那些範圍外檔案，也不放寬原斷言。

## 公開行為建議登錄（未改契約）

未改 RPC／CLI JSON、命令結果與 health.status。漏喚醒 WARNING 為新增可觀察診斷，建議整合時登錄：

| 欄位 | 建議 |
|---|---|
| id／kind／status | 編排者配號／BC／PROPOSED |
| title | daemon 閒置等待改為事件通知與下一期限，保留 30 秒漏喚醒診斷 |
| scope | rust_only |
| compatibility_impact | 正常 UART、RPC、期限與停止預算不變；保底發現漏喚醒新增含累計次數的 WARNING，health.status 不增欄位 |
| contract_tests | `v053_idle_clock` 7 列、`v053_idle_waits` 13 列、兩列 I3 unit；整合時以實際節點 add-only 登錄 |
| 限制 | deliverer、I3 嚴格漏通知診斷與純 open 證據未完成，整體不可先標 IMPLEMENTED／VERIFIED；核准資料由編排者填寫 |

## 提交

<!-- COMMITS -->
- `01285c723` test(idle): 先固定時鐘通知與常駐等待的紅燈案例
- `3cc5d70cb` perf(idle): 以事件取代四個常駐工作者的短週期等待
- `8a2eebe65` test(idle): 補上關閉與收件的事件喚醒證據
- `b979753c4` test(idle): 先重現回收者等待已斷線指令來源的空轉
- `42a3761f6` fix(idle): 等待回條時移除已斷線的指令來源
- `b35dcff44` test(idle): 確認指令來源關閉的喚醒延遲與收尾保護
- `e39220d67` test(idle): 先重現保底遺漏關閉與退出旗標的診斷
- `da2fcb412` fix(idle): 將關閉與允許退出納入漏喚醒診斷
- `800fea726` test(idle): 先重現包裝與腳本時鐘遺失變動通知
- `b081ab232` fix(clock): 明確宣告通知來源並轉送假時鐘變動
- `71abc4cbb` test(idle): 先重現規則喚醒與 matcher 停止預算缺口
- `febb3ef86` fix(idle): 以持久通知維持 matcher 喚醒與停止預算
- `760437f92` test(idle): 分開確認規則更新與資料喚醒
- `e85948db1` docs(idle): 記錄首輪等待點與驗證缺口

最後的量測結果／CSV 提交另見本報告所在提交。
<!-- /COMMITS -->

## REMAINING:

- SG-1 的 deliverer 接線及逐來源 I5 測試，等待範圍授權。
- SG-2 的 workspace 測試互斥要求尚待裁決；本輪維持禁止，由整合 driver 承接或另行明確授權。
- SG-4 的純 open 事件裁決／驗證，及 SG-5 的 I3 診斷定義／事件來源資料；硬體與擁有者項目仍 BLOCKED-OWNER。
- SG-6 的 6 個初測 secret-window 失敗與一次 file-push 停止時間失敗仍未定位；原始 FAIL 不覆蓋。
- 本輪四個效能指標為 INVALID；低負載及原版所需長視窗的有效效能驗收、整體 0／1／4／8 session 目標仍待整合，不以本輪觀測數字宣稱達標。
