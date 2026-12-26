# 閒置常駐等待第 2 輪

本輪起點 `50d868221`，分支 `feature/v053-idle`。只改兩個本段 Rust 回歸測試檔、此報告及 changelog fragment，未改產品碼、契約或凍結鎖。通知移除實驗只暫時修改本 worktree 的檔案，每次均以原始位元組還原後才繼續。未 push、merge、rebase 或跑出口證據 driver；未操作正式 daemon、正式設定／狀態、真實序列埠、Windows 程式或 Docker。

## High／Medium 處理

A 段沒有前輪 finding。B 段三項如下，沒有 Low 修改。

| Finding | 狀態 | 本輪證據 |
|---|---|---|
| V053-50d8682-1，Medium：保底選中後新工作造成誤報 | **未修，BLOCKED-OWNER；SG-5** | 成立，沒有接受誤報的裁決。完整修正需要事件時間／通知世代及「早該處理」的定義；manager 與 ttyMCU 的來源跨出本段邊界，見下方 SPEC-GAPS。沒有把它列為不成立或已知限制。 |
| V053-50d8682-2，Medium：Clock 空窗案例未經預設等待 | **fixed `77d802511`** | 新增 `i1_i5_i6_default_wait_retains_advance_after_old_time_read`，測試時鐘不覆寫 `wait_until_or_cancel`；在第一次讀到舊時間後阻塞，以交握推進假時鐘至 300 秒期限，再放行進入 select。必須回 `true`，50 ms 內返回，且假時間沒有額外前進。 |
| V053-50d8682-3，Medium：reaper stop 兩次通知互相掩蓋 | **fixed `5468b7801`** | 新增 `i5_i6_reaper_request_stop_and_allow_exit_wake_independently`，保持 command sender 存活；僅 `request_stop` 後以 callback 確認 `stopping=true` 且尚未退出，等再次停放才 `allow_exit`；以 callback Drop 確認退出。兩階段各量 50 ms，最後才呼叫 `stop()` 收尾。 |

後兩項為測試覆蓋缺口：起點產品實作已有正確通知。因此新增案例在起點產品實作為綠燈；本輪以分別移除對應通知的變異檢查確認新斷言能攔住回歸。沒有移除舊案例或放寬斷言。兩支測試的失敗保護皆為 30 秒，事件由通道／假時鐘控制，不靠 sleep 推測狀態；紅燈路徑先取消／喚醒及 join，才斷言。

## 不成立主張

無。三項 Medium 均成立；第一項依範圍／裁決缺口停下，不冒稱修正。

## 紅燈與通知還原

| 暫時移除的通知 | 結果 | 原始 log（本 worktree `target/v053-idle/round2/`） |
|---|---|---|
| `Clock` 預設等待的 `recv(changed)` | exit 101，0 passed／1 failed，30.00 s | `red-clock.log` |
| reaper `request_stop()` 的 `wake.try_send` | exit 101，0 passed／1 failed，30.00 s | `red-request-stop.log` |
| reaper `allow_exit()` 的 `wake.try_send` | exit 101，0 passed／1 failed，30.00 s | `red-allow-exit.log` |

還原後初次聚焦：PAL `v053_idle_clock` 8 passed；core `v053_idle_waits` 14 passed。通知移除實驗的三個 FAIL 保留，沒有當成 gate PASS。產品碼與起點完全相同，沒有需要另作產品實作的變更。

## 等待點與規則證據

本輪不改等待策略；與首輪相同的等待點及尚未完成處仍逐列保留。

| 等待點 | 改前週期 | 現在等什麼／由誰喚醒 | 測試與限制 |
|---|---|---|---|
| `Clock::wait_until_or_cancel`（I1／I5／I6／I8） | 真實剩餘時間，替身另有實作 | 假時鐘廣播、取消或原期限；正式時鐘 never 通知 | 新增預設等待空窗案例；`i1_clock_trait_broadcasts_each_advance`；同一 trait 路徑跨平台 |
| session-manager（I2／I4／I5／I6） | `PUMP_POLL` 20 ms | watcher／note 通道、Drop；正式版 30 s 保底 | `i2_i4_manager_waits_without_periodic_timeout`、`i5_manager_watcher_delta_wakes_within_50ms`、`i5_manager_note_wakes_without_synchronous_pump`、`i5_i6_manager_drop_wakes_parked_thread`；仍收範圍外 watcher 的 1 Hz Tick |
| deliverer（I2～I6） | 無義務／Pending 20 ms；退避期限 | **未改**，仍為原週期 | SG-1：gate 變動通知介面待核准，session 增減等逐來源 I5 未完成 |
| reaper（I2／I4／I5／I6） | 50 ms | command／receipt／停止與允許退出持久通知；正式版 30 s 保底 | `i2_i4_i5_i6_reaper_wait_command_receipt_and_stop`、`i2_reaper_disconnected_command_source_waits_for_receipt`、本輪 `i5_i6_reaper_request_stop_and_allow_exit_wake_independently`；分別移除兩階段通知均紅燈 |
| event-matcher（I2／I4／I5／I6／I7） | 100 ms | feed／規則新增／stop 的容量 1 通知；正式版 30 s 保底 | `i2_i4_i5_i6_i7_matcher_empty_rules_add_feed_and_stop`、`i5_matcher_rule_update_wakes_within_50ms`、`i6_matcher_stop_budget_includes_wait_registration_stall`；無規則仍有停放執行緒，未改為按需建立，建立失敗的處理未變 |
| ttyMCU（I2／I4／I5／I6／I8） | 300 ms | master 可讀或 shutdown IoWaker；正式版 30 s 保底 | `i2_i4_i5_i6_endpoint_waits_for_io_or_shutdown`；首次 bytes 與停止有證據，純 open 未完成；Windows 能力不建立端點 |
| I3／I4 共用 | 正式保底 30 s | `test-fakes` 完全停用保底 | `i4_test_build_disables_safety_wakeup` 與兩列快照 unit；快照只證明 pending 計數，**不能證明嚴格漏通知，SG-5 尚未完成** |

檢查至等待空窗未新增：Clock 先訂閱、再讀時間；reaper 將通知保留在通道，即使事件在 callback 與 select 之間到達也不丟失。新測試直接覆蓋這兩條產品路徑。關閉與期限實作未改，matcher／ttyMCU 的 2 秒預算未改。

## 驗證

| 檢查 | 本輪原始結果 |
|---|---|
| 預設受影響整包（PAL／core／daemon） | **4788 passed／2 failed／53 ignored，exit 101**；`crates-default.log`；失敗僅 brief 明列的兩個 handoff 特製 CLI 先決條件例外。相較首輪最終整包多兩個本輪新增案例。 |
| actor=10 core／daemon | **4203 passed／19 failed／9 ignored，exit 101**；`actor10.log`；原始 FAIL 保留，逐 ID 起點對照見下。 |
| hub=100 core／daemon | **4207 passed／15 failed／9 ignored，exit 101**；`hub100.log`；原始 FAIL 保留，逐 ID 起點對照見下。 |
| Windows GNU workspace＋tests，預設 features | **exit 0**；`windows-default.log`；`cargo check --locked --workspace --tests --target x86_64-pc-windows-gnu`，未執行 Windows 程式 |
| Windows GNU workspace＋tests，test-fakes | **exit 0**；`windows-tests.log`；`cargo check --locked --workspace --tests --features test-fakes --target x86_64-pc-windows-gnu`，未執行 Windows 程式 |
| cfg 邊界 | exit 0，`cfg.log` |
| 契約 | exit 0，`ok=true`、`findings=[]`，`contracts.log` |
| 驗收鎖唯讀檢查 | exit 0，兩項 OK，`lock.log`；未變更任何鎖 |
| policy | exit 0，25 pass／0 fail／2 warn；新增文件暫存後再次執行結果相同，`policy-final.log` |
| 觸及的 Python 測試 | 本輪未改 Python，無對應測試；未跑全套 pytest／blackbox／slice gate |

兩個 policy WARN 是 R-19 偵測部分 test gate 可能被繞過或未能可靠解析，以及 R-22 的 3434 個既有懸空引用提示；本輪未以豁免 label 或放寬規則處理。整包命令為 `cargo test --locked --no-fail-fast -p sw-pal -p sw-core -p sw-daemon --features test-fakes`；actor／hub 各只選 core 與 daemon，分別設定 `SERIALWRAP_TEST_SETTLE_DELAY_MS=actor=10`／`hub=100`。整包與 Windows check 均由指定的 `heavy-slot serialwrap-v053 nice -n 10` 前景執行；聚焦回歸與通知移除檢查由 `light-slot` 執行。使用指定 CARGO_TARGET_DIR、去除 `/mnt/*` 的 PATH，TMPDIR 均為已記錄的私有 `/tmp/sw.*` 目錄；初次用 Python `mkdtemp` 建立，發現與指定命令不同後，後續已改用 `mktemp -d /tmp/sw.XXXXXX`，未刪除未記錄的路徑。命令返回但子程序未結束時，持續等待同一個執行直到結束，未使用背景測試取代完成證據。

起點對照在同一 worktree 暫時將兩個測試檔還原為 `git show 50d868221:<path>` 的原始位元組；執行前確認 `git diff 50d868221 -- Cargo.toml Cargo.lock .cargo crates` 為空，完成後還原本輪兩個已提交的測試檔。未切換分支或建立其他 worktree。重跑 core 時顯式使用 `test-fakes,regex-lazy-dfa,regex-perf`，與整包由 daemon 合併啟用的特徵相同；daemon 仍用 `test-fakes`。

| 起點選取的失敗 targets／log | passed | failed | ignored |
|---|---:|---:|---:|
| 預設 daemon handoff，`base-crates-default-sw-daemon.log` | 22 | 2 | 0 |
| actor=10 core 五 targets，`base-actor10-sw-core.log` | 176 | 6 | 1 |
| actor=10 daemon 四 targets，`base-actor10-sw-daemon.log` | 368 | 5 | 1 |
| hub=100 core 兩 targets，`base-hub100-sw-core.log` | 19 | 11 | 0 |
| hub=100 daemon 三 targets，`base-hub100-sw-daemon.log` | 67 | 4 | 0 |

上述選取重跑均 exit 101：預設 2 個與 hub=100 全部 15 個 ID 均在起點重現；actor=10 重現 11 個。另補的起點 actor=10 同範圍整包（`base-actor10-full.log`）為 **4210 passed／11 failed／9 ignored，exit 101**，失敗集合就是上述 11 個，沒有額外 ID。候選 actor=10 為 4203／19／9，多兩個新測試、少八個通過而多八個失敗，總數與起點相差恰為本輪新增的兩個案例。

候選額外 8 個 secret-window ID 在起點選取與整包均未重現；起點該檔皆 44 passed／0 failed，候選 actor=10 則為 36 passed／8 failed。兩者使用同一個 Cargo target 路徑 `debug/deps/issue311_window_regression-c7b1d674d2e701e0`；起點測試前的 crate／Cargo 原始碼比對為空，本輪差異也只有另外兩個測試 executable。這些是歸因線索，不能取代起點重現證據或證明環境因素；**無新增失敗的門檻尚未完成，8 個 FAIL 不放行**，見 SG-7。沒有以單檔或整包轉綠覆蓋候選原始 FAIL。

完整原始 log 留在 `target/v053-idle/round2/`，不提交含主機資訊的原始資料。

<!-- FAILURE-IDS -->
### 本輪失敗 ID

| ID | 候選失敗設定 | 起點對照 |
|---|---|---|
| `sw-core::console_echo_latency::console_echo_sample_rejects_local_echo` | hub100 | 同設定重現 |
| `sw-core::console_echo_latency::console_input_flood_keeps_control_latency` | actor10 | 同設定重現 |
| `sw-core::console_echo_latency::console_keystroke_echo_p99_under_10ms` | actor10、hub100 | 同設定重現 |
| `sw-core::console_hub::control_overflow_closes_console` | hub100 | 同設定重現 |
| `sw-core::console_hub::critical_close_when_cmd_queue_full` | hub100 | 同設定重現 |
| `sw-core::console_hub::full_mailbox_pauses_reading_without_blocking_hub` | hub100 | 同設定重現 |
| `sw-core::console_hub::full_pending_does_not_spin` | hub100 | 同設定重現 |
| `sw-core::console_hub::greeting_written_before_any_fanout_bytes` | hub100 | 同設定重現 |
| `sw-core::console_hub::hub_rx_queue_full_drops_and_counts` | hub100 | 同設定重現 |
| `sw-core::console_hub::scan_does_not_grow_pending_beyond_cap` | hub100 | 同設定重現 |
| `sw-core::console_hub::slow_console_does_not_block_reader_or_other_console` | hub100 | 同設定重現 |
| `sw-core::console_hub::telnet_accept_paused_at_32` | hub100 | 同設定重現 |
| `sw-core::custody::test_dr1_d_release_not_enqueued_keeps_ledger_then_next_release_completes` | actor10 | 同設定重現 |
| `sw-core::flash_coordinator::stop_during_multi_candidate_probe` | actor10 | 同設定重現 |
| `sw-core::human_tx_lane::human_tx_ledger_drains_after_1000_keys` | actor10 | 同設定重現 |
| `sw-core::lease_selftest::selftest_probe_drain_race_golden` | actor10 | 同設定重現 |
| `sw-daemon::dispatch::wp510r_i23_rpc_offline_invalid_retire_terminal_full_poll_completes_attach` | actor10 | 同設定重現 |
| `sw-daemon::handoff_stop::default_cli_update_scope_cannot_bypass_foreign_daemon` | crates-default、actor10、hub100 | 同設定重現 |
| `sw-daemon::handoff_stop::handoff_then_successor_never_double_held` | crates-default、actor10、hub100 | 同設定重現 |
| `sw-daemon::i329_release_keeps_pty_daemon::i329_daemon_release_attach_keeps_same_pty_fd_bidirectional` | hub100 | 同設定重現 |
| `sw-daemon::issue311_window_regression::issue311_deferred_same_chunk_stops_secret_tx_after_first_line` | actor10 | **未重現，SG-7** |
| `sw-daemon::issue311_window_regression::issue312_f7_overflow_keeps_masking_across_registered_secret_lines` | actor10 | **未重現，SG-7** |
| `sw-daemon::issue311_window_regression::issue312_f7_overflow_repaint_keeps_later_secret_echo_masked` | actor10 | **未重現，SG-7** |
| `sw-daemon::issue311_window_regression::issue312_f7_partial_echo_line_end_masks_prefix_in_rx_order` | actor10 | **未重現，SG-7** |
| `sw-daemon::issue311_window_regression::issue312_f7_queued_matcher_preserves_partial_secret_for_later_echo` | actor10 | **未重現，SG-7** |
| `sw-daemon::issue311_window_regression::issue312_manual_window_expires_five_seconds_after_input_newline` | actor10 | **未重現，SG-7** |
| `sw-daemon::issue311_window_regression::issue312_manual_window_masks_bytewise_echo_and_async_output` | actor10 | **未重現，SG-7** |
| `sw-daemon::issue311_window_regression::issue312_unfinished_wal_record_survives_abrupt_process_exit` | hub100 | 同設定重現 |
| `sw-daemon::issue311_window_regression::issue312_window_reader_line_end_before_writer_return_masks_one_more_line` | actor10 | **未重現，SG-7** |
| `sw-daemon::rpc_console::attach_timeout_rollback_survives_full_control_and_data_lanes` | actor10 | 同設定重現 |
| `sw-daemon::rpc_console::attach_timeout_rollback_survives_full_control_lane` | actor10 | 同設定重現 |


<!-- /FAILURE-IDS -->

## SPEC-GAPS

- **SG-5／V053-50d8682-1，BLOCKED-OWNER：嚴格漏通知診斷**。`event_engine/matcher.rs:303` 在 select 已選 safety 後才取 queue 鎖；其間 `feed_line` 可先 push 並送有效通知，queue 非空仍被當作漏通知。`session_manager.rs:8963`／`:12380` 與 `custody.rs:1406`／`:1248` 同樣只看當下通道／旗標，無法知道事件是否在 timeout 後才到；`flash_endpoint.rs:184` 的 timeout 後零逾時可讀重查也無事件時間。這不是測試命名問題，亦未有接受誤報的裁決。做法 A：擁有者定義逾時門檻，授權 watcher／mailbox／PAL readiness 來源攜帶入列時間／通知世代，補兩種交握回歸（保底選中才入列＝0；早已到達且通知遺失＝1）後修。做法 B：由各來源 owner 先交付同等時間／通知介面，本線只承接消費端及兩種回歸。兩種都保留嚴格 I3，不自行接受 pending 啟發式或改訊息掩蓋誤報。本項依本輪「遇契約缺口或需範圍外檔案停下」要求未再實作，亦未新增一支無法修綠的凍結失敗案例。
- **SG-1，BLOCKED-OWNER：deliverer**。`Shared::step_delivery` 仍在無義務／Pending 回 20 ms；`AdmissionGate::freeze`／`thaw`／`commit_handoff` 只有自身 `handoff_settled` Condvar，沒有可供 deliverer 同等 select 的廣播。做法 A：核准改 `admission.rs` 提供 gate 訂閱，再接新義務／取消／關閉／既有重試期限。做法 B：admission owner 先交付介面，本線接線。不得直接移除輪詢或靠保底遮住缺通知。
- **SG-4，BLOCKED-OWNER：純 open**。keepalive 持有 slave，僅 open 而不寫不會使 master 可讀；既有 `on_flash_open` 由首次成功 read 觸發，Python 基線 `sw_core/flash_endpoint.py:170`～`:195` 亦由 `select` 可讀後讀取資料才呼叫 callback。做法 A：擁有者明確裁決 I5 採既有首次資料語意。做法 B：另授權跨平台 open seam 與硬體驗證。不得將首次 bytes 測試改稱純 open 已驗證。
- **SG-2：workspace 指令互斥**。本 brief 明定「不跑 cargo test --workspace」，步驟 3 同時要求它，且要求規則衝突不得自行放寬；現有裁決沒有解除此衝突。本輪維持禁止，只跑受影響 crate。做法 A：由整合 driver 全 workspace 測試。做法 B：編排者明確撤銷禁止後本線補跑。Windows workspace **check** 仍照驗收執行。
- **SG-3：效能**。本輪只有測試／文件變更，沿用首輪 5 輪交錯量測的原始證據與全部四項 **INVALID** 判定，未重新量測，也未當作 PASS。0／1／4／8 session 整體目標仍受本段未完成的 deliverer 及排除的 hub／UART reader／mailbox／watcher／RPC 影響。做法 A：後段整合完成後按原 judge 重測。做法 B：獨立低負載環境依相同起點／候選與 5 輪交錯規範重測本段，再另做整體驗收。
- **SG-6：首輪未定位失敗**。原始 6 個 secret-window 失敗與一次 `handoff_file_push_after_last_probe` 停止逾時仍未定位；首輪報告及 FAIL 保留。本輪未改它們的產品路徑；不因本輪重跑通過就宣稱首輪根因已修。做法 A：整合環境保留失敗當下事件／程序／負載／I/O 時間線。做法 B：授權對應 owner 在範圍內加診斷，先重現再修。

- **SG-7：本輪 actor=10 額外 8 個失敗尚未歸因**。ID 及未重現狀態已逐列列於上表。五個在 `issue311_window_regression.rs:557` 的完成事件／counter 等待保護失敗，三個在 `:838` 的 match-recorded 等待保護失敗；它們不是本輪 30 秒回歸保護的失敗。對應完成／counter 路徑涉及 `event_engine/dispatcher.rs:351`～`:390`，不屬本段 matcher 常駐等待的改動；目前沒有證據能把根因限定在某個產品路徑。做法 A：由對應 owner 在原命名案例保留事件、counter、排程與 I/O 時間線，取得可重現根因後依授權修正。做法 B：整合環境先完成相同工作量的起點／候選失敗捕捉與逐 ID 歸因，再授權需要修改的來源。兩者皆保持原始斷言、期限與 FAIL，不以重跑或相同 binary 路徑認定 PASS。本輪無法修復或證明這 8 個 ID 在本輪起點實跑已存在，故明列為未完成門檻。

## 既有碼待辦

上表列出本輪全部 31 個不同失敗 ID。選取的起點測試已重現其中 23 個：包含兩個 brief 明列的 handoff 先決條件例外，以及 console 延遲／hub、custody、flash-coordinator、human TX、selftest、daemon dispatch、console rollback、PTY release 與 unfinished-WAL 的失敗。它們保留 FAIL，沒有因起點也失敗而轉為 PASS；本輪未修改這些產品路徑，亦未刪除案例或調整 judge。actor=10 的另 8 個 secret-window ID 在同範圍起點整包仍未重現，列為 SG-7 的未完成項目，沒有歸為既有失敗或環境因素。

其他分支的 finding 不處理；尤其 graceful_stop.rs 的 S1 A/B 工作不在本項。既有問題與首輪 SG-6 的根因仍須由對應 owner 追查。

## 公開行為與回歸歸屬

本輪沒有公開行為變更，沒有新增契約條目建議。首輪漏喚醒 WARNING 的建議條目仍見首輪報告，維持未完成狀態；不可先標 IMPLEMENTED／VERIFIED。兩項修正均為 Rust 記憶體測試可覆蓋的通知斷言，不需新增實機 regression case，硬體項目保持 BLOCKED-OWNER。

## Commit

- `77d802511` test(clock): 直接驗證預設等待保留空窗內的時鐘通知
- `5468b7801` test(idle): 分別驗證回收者停止與允許退出的喚醒
- 本報告及 changelog 的提交以 Git 紀錄為準。

## REMAINING:

- V053-50d8682-1／SG-5：I3 嚴格診斷與跨來源介面，BLOCKED-OWNER。
- SG-1 deliverer、SG-4 純 open／硬體項目，BLOCKED-OWNER。
- SG-2 workspace 指令衝突待明確裁決。
- SG-3 有效效能證據與整體效率目標，仍未完成。
- SG-6 首輪 secret-window／file-push 停止根因，仍未定位。
- SG-7 本輪 actor=10 額外 8 個 secret-window FAIL 未在本輪起點重現，無新增失敗門檻未完成。
