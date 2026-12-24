> 審查者：agy gemini-4-neon-xhigh（codex 額度用完期間代理，2026-12-24 編排者依額度調派）

等待背景定向測試完成。
等待背景測試（單 CPU 重複驗證與定向延遲測試）完成。
等待重型驗證批次（Windows check、release 建置與鉤子檢查、`i363_quiet_starvation` `actor=200` 整檔）完成。
> 審查者：Gemini 4 Neon（XHigh）（codex 額度用完期間代理，增量審查第 2 輪）
> 工作目錄：`~/prj_pri/serialwrap-worktrees/solrev-v053-v053-test-settle`（HEAD `fb420b7a`，工作樹乾淨、未改動任何檔案）
> 審查範圍：`f70c7bc7..fb420b7a`（共 11 個 commit，22 個檔案）

## A 前輪 finding 核對

| 編號 | 原嚴重度 | 狀態 | 累計未修輪數 | 說明 |
|---|---|---|---|---|
| V053-f70c7bc-1 | Medium | 已修 `9753b700`、`9366a86c` | 0 | 新增 `SettleTracker::link`／`FakeClock::link_settle`（[settle.rs](file://crates/sw-pal/src/fakes/settle.rs#L303-L312)、[clock.rs](file://crates/sw-pal/src/fakes/clock.rs#L139-L142)），於 [issue311_secret_echo.rs](file://crates/sw-daemon/tests/issue311_secret_echo.rs#L280-L288)、[issue311_window_regression.rs](file://crates/sw-daemon/tests/issue311_window_regression.rs#L60-L68)、[bc16_window.rs](file://crates/sw-daemon/tests/bc16_window.rs#L200-L202) 全數把 `EventEngine` 追蹤器併入服務端，並於 `wait_controlled_rx` 補上 `service.clock.settle`（[issue311_secret_echo.rs](file://crates/sw-daemon/tests/issue311_secret_echo.rs#L1182-L1192)）。實跑 `matcher=200` 單支 `issue311_console_unlock_newline_before_secret_submit_does_not_end_echo_guard` 7／7 通過、整檔 62／62 通過。 |
| V053-f70c7bc-2 | Medium | 已修 `9366a86c` | 0 | `wait_for_session_error` 改用 `support::poll_until(Duration::from_secs(5), ...)`（[issue311_secret_echo.rs](file://crates/sw-daemon/tests/issue311_secret_echo.rs#L1348-L1359)），搭配 `ProgressDeadline`（[service_rig.rs](file://crates/sw-daemon/tests/support/service_rig.rs#L459-L495)）自最後進展重算（含 60 秒假時鐘預算與 120 秒總上限）。實跑 `actor=200` 整檔 `issue311_secret_echo` 62／62 通過（原 4 支失敗全綠）。 |
| V053-f70c7bc-3 | Medium | 已修 `4ade6610` | 0 | `late_candidate_row` 以 `FakeWriteStep::PauseBeforeSubmit` 扣住下一次寫入，於 `wait_paused(SAFETY)` 確認排隊命令已派發、並完成 `r.assert_tx_only(b"printf X\n")` 後才 `release_pause()`（[i363_quiet_starvation.rs](file://crates/sw-core/tests/i363_quiet_starvation.rs#L1547-L1559)）。核對產品路徑：若誤送救援鍵，救援鍵會在結算前卡在 `PauseBeforeSubmit` 使 `times_out_at` 失敗，斷言未削弱。實跑 `actor=200` 整檔 `i363_quiet_starvation` 60／60 通過（含兩支 `late_candidate_row`）。 |
| V053-f70c7bc-4 | Medium | 已修 `40ae5300`、`fb420b7a` | 0 | 核對 Rust 產品碼（[session_core.rs](file://crates/sw-core/src/session_core.rs#L6751-L6768)、[session_core.rs](file://crates/sw-core/src/session_core.rs#L8787-L8865)、[capture.rs](file://crates/sw-core/src/capture.rs#L208-L262)）與 Python 基線（[session_manager.py](file://sw_core/session_manager.py#L357-L359)、[session_manager.py](file://sw_core/session_manager.py#L4667)、[session_manager.py](file://sw_core/session_manager.py#L8095)）：靜默窗確實自 RX 接收時間起算，Python 在 t=2.0 s 查詢當下亦直接收尾為 `done`，與 [v053-test-settle.md](file://docs/rust-refactor/reviews/v053-test-settle.md#L40-L52) 第三節結論一致，非產品缺陷。測試改為在終態後 0.5 s 接收晚到 RX、推至 1.2 s 送 Tick（[command_exec.rs](file://crates/sw-core/tests/command_exec.rs#L25379-L25403)），保留收尾守門突變偵測力且斷言未改。實跑 `actor=200` 通過。 |
| V053-f70c7bc-5 | Low | 已修 `9753b700`、`b1ab1849` | 0 | 已移除無呼叫處的 `add_token`／`token`／`TokenGuard`／`register_check`／`CheckGuard`／`busy_scope`／`BusyScope`／`advance_settled`（[settle.rs](file://crates/sw-pal/src/fakes/settle.rs)、[clock.rs](file://crates/sw-pal/src/fakes/clock.rs)）；`exclude` 保留並已於 `command_exec.rs`、`drain_release_e2e.rs`、`handoff.rs`、`dispatch.rs` 接上實際呼叫。 |
| V053-f70c7bc-6 | Low | 已修 `8cd14d9c`、`9366a86c` | 0 | `ServiceRig::settle`（[service_rig.rs](file://crates/sw-daemon/tests/support/service_rig.rs#L1655-L1658)）已註明非 threaded 自推等待與未追蹤執行緒的限制；且建置收尾於非 threaded 時鐘另以 `running_units("attach ", ...)` 等動態偵測 worker 結束（[service_rig.rs](file://crates/sw-daemon/tests/support/service_rig.rs#L1483-L1492)）。 |
| V053-f70c7bc-7 | Low | 未修 | 1 | `SettleTracker::wait_settled_from_product`（[settle.rs](file://crates/sw-pal/src/fakes/settle.rs#L474-L491)）逾時後仍只印 stderr 並設 `poisoned`，`ActorRig`／`ManagerRig`／`ServiceRig` 收尾 `Drop` 未檢查該標記。（Low，不擋放行） |
| V053-f70c7bc-8 | Low | 未修 | 1 | `ActorRig::progress_key`（[support/mod.rs](file://crates/sw-core/tests/support/mod.rs#L2577-L2591)）仍無假時鐘預算上限（不同於本輪 `ManagerProgress`／`RigProgress` 的 `FAKE_PROGRESS_BUDGET_NS`），且 `request_until_stalled`（[support/mod.rs](file://crates/sw-core/tests/support/mod.rs#L2519-L2572)）仍各自寫 lane 選擇。（Low，不擋放行） |
| V053-f70c7bc-9 | Low | 已修 `305d553f`、`fb420b7a` | 0 | 逐支表與保留實時睡眠清單已入庫至 [v053-test-settle.md](file://docs/rust-refactor/reviews/v053-test-settle.md)，並由 [v053-test-settle.md](file://changelog.d/v053-test-settle.md) 引用。實查 `crates/sw-core/tests` 與 `crates/sw-daemon/tests` 的 `thread::sleep` 共 373 處，與文件第四節各小節合計及逐項 `×N` 合計（皆為 373）完全一致。 |

## B 新發現

本輪修正 `f70c7bc7..fb420b7a` 無 High／Medium 新發現；僅有兩項無具體失敗情境的 Low 防禦性建議：

- **V053-fb420b7-1 [Low]** [reattach_retry_rpc.rs](file://crates/sw-daemon/tests/reattach_retry_rpc.rs#L40-L47)、[reattach_retry_rpc.rs](file://crates/sw-daemon/tests/reattach_retry_rpc.rs#L62-L72) — `RetryOpenGate::release` 在釋放 `self.state` 鎖之後才遞增 `self.released` 與 `notify_all()`。若未來同一個 gate 同時 `block` 兩條以上路徑並先放行其中一條，另一條在 `enter` 讀到舊 `seen` 後可能被鎖外 `fetch_add(1)` 與 `notify_all()` 超前再進入 `cond.wait`，導致 `settle` 因 `released != seen` 把仍在刻意擋住的另一條誤判為待接手而逾時。現行測試檔僅單一路徑 `REAL_A`（lines 328、364），無具體失敗情境。修法：將 `self.released.fetch_add(1, Ordering::SeqCst)` 移入 `self.state.lock()` 範圍內（或改以 `pending` 檢查 `!blocked.contains(path)`）。
- **V053-fb420b7-2 [Low]** [settle.rs](file://crates/sw-pal/src/fakes/settle.rs#L494-L502) — `SettleTracker::settle_or_panic` 僅檢查自身 `poisoned`，未檢查 `links` 內相連追蹤器的 `poisoned`。現行相連者僅為 `EventEngine`，其不呼叫 `clock.sleep` 自推（見 `crates/sw-core/src/event_engine/` 僅用 `mono_ns`／`wall_unix_us`），無具體失敗情境；若未來相連自推時鐘追蹤器則可能漏報失效。修法：在 `settle_or_panic` 開頭一併巡檢 `links` 的 `poisoned`。

### 審查清單逐點作答（含編排者補充核對）

0. **待登記項目**：列於下方「既有碼待辦」，不計入結論。另實跑 `python3 -m tools.contracts check` 通過（`findings: []`, `ok: true`）。
1. **靜止判定本身有沒有漏洞**：
   - 三個指定窗口核對無空窗：信箱取出到處理前由 `settle_wait_lanes`（[mailbox.rs](file://crates/sw-core/src/mailbox.rs#L742-L751)、[mailbox.rs](file://crates/sw-core/src/mailbox.rs#L903-L935)）先結束停放再取出；TX 完成到 Report 送回由 `wait_report` 以 `wait_ready_parked` 停放並以 `!rx.is_empty()` 作為 pending（[tx_writer.rs](file://crates/sw-core/src/tx_writer.rs#L1524-L1540)）；reader 讀到至交付以 `settle_gen` 與鎖內判定保護（[uart_bridge.rs](file://crates/sw-core/src/uart_bridge.rs#L1492-L1526)、[uart_bridge.rs](file://crates/sw-core/src/uart_bridge.rs#L3930-L3934)）。
   - 本輪新增的兩個機制核對：
     - `SettleTracker::scan` 相連追蹤器（[settle.rs](file://crates/sw-pal/src/fakes/settle.rs#L344-L360)）：以雙重掃描與兩邊合計 `activity` 不變為條件，兩邊互相交接工作（A→B 靠 B 的 `pending`，B→A 靠第二次掃描 A 的 `activity` 遞增）不留空窗；只相連一層且禁止自連，無遞迴風險。
     - `begin_general_recovery` 新增的 `wait_ready_parked("op 等 RecoveryStart 回覆", &ack, 20ms)`（[op_runner.rs](file://crates/sw-core/src/op_runner.rs#L1978-L1990)）：先在停放狀態等 `ack` 就緒、結束停放回到「忙」後才以 `Duration::ZERO` 取出，無空窗；斷線時 `Select::ready_timeout` 立即就緒返回並由 `recv_timeout(Duration::ZERO)` 回傳 `Disconnected`。
2. **競爭是否仍測得到（抽核 10 支以上競爭測試，特別針對本輪啟用的 `settle_on_advance` 與自動 `push_rx` settle）**：
   - 確認全局 `settle_on_advance()` 與 `FakeDevice::push_rx` 自動靜止未壓掉以下競爭窗口（刻意不靜止的持續灌流已顯式改用 `push_rx_now`／`advance_now`）：
     1. `i363_deadline_unfinished_scan_late_candidate_no_rescue` 與 `i363_deadline_finished_scan_late_candidate_no_rescue`（[i363_quiet_starvation.rs](file://crates/sw-core/tests/i363_quiet_starvation.rs#L1547-L1559)）：`PauseBeforeSubmit` 釘住排隊命令寫入，若送救援鍵會卡住結算失敗。
     2. `i309_background_capture_waits_for_queued_rx_before_finalizing`（[command_exec.rs](file://crates/sw-core/tests/command_exec.rs#L25363-L25420)）：`pause_before_event("Request")` 釘住 actor，使 control lane `Tick` 必在 data lane 晚到 RX 之前處理。
     3. `sticky_retarget_cancelled_before_and_after_take_never_reopens`（[session_manager.rs](file://crates/sw-core/tests/session_manager.rs#L720-L735)）：以 pre-take 與 close receipt 雙屏障釘住窗口，補上 `m.settle` 固定「開埠取消先於 close receipt」。
     4. `i294_r10_run_silence_submit_race`（[command_exec.rs](file://crates/sw-core/tests/command_exec.rs#L18155-L18268)）：以 `on_os_submit_after_write`、`timeout_hook`、`stall_recv` 與 `exclude` 釘住 3 個交錯點（實跑 7 支 `i294_r10_*` 在 `actor=200` 下全過）。
     5. `i294_r11_run_timeout_case`（[command_exec.rs](file://crates/sw-core/tests/command_exec.rs#L19164-L19275)）：延長 `HUMAN_REPORT_LIMIT` 為 `SETTLE_HARD_LIMIT`（120 s）反而防止競爭窗口在 `actor=200` 下提前消失。
     6. `lease_flood_round`（[drain_release_e2e.rs](file://crates/sw-core/tests/drain_release_e2e.rs#L462-L468)、[drain_release_e2e.rs](file://crates/sw-core/tests/drain_release_e2e.rs#L619-L624)）：改為 `push_rx_now` 與 `advance_now`，保留 data lane 滿載到期競爭。
     7. `drain_timeout_marks_stalled_and_release_reports_drain_stalled`（[drain_release_e2e.rs](file://crates/sw-core/tests/drain_release_e2e.rs#L53-L63)）與 `release_drain_stalled_then_completes`（[handoff.rs](file://crates/sw-core/tests/handoff.rs#L130-L138)）：`BlockForever` 扣住 TX 並 `exclude("drain ")`，保留 3 s drain timeout 窗口。
     8. `issue311_console_unlock_newline_before_secret_submit_does_not_end_echo_guard`（[issue311_secret_echo.rs](file://crates/sw-daemon/tests/issue311_secret_echo.rs#L2124-L2230)）：`PauseBeforeSubmit` 扣住 secret 提交、`stall_recv` 扣住回顯，且 `link_settle` 讓 `matcher` 納入靜止判定。
     9. `r2f4_bc16_reader_data_return_pause_keeps_mask`（[bc16_window.rs](file://crates/sw-core/tests/bc16_window.rs#L535-L541)）：改 `stall_recv` 後仍精確停在 read-return 與 mask 之間且逾時不再默默放行。
     10. `selftest_probe_drain_race_golden`（[lease_selftest.rs](file://crates/sw-core/tests/lease_selftest.rs#L1308-L1344)）：0–1.9 ms 抖動交錯發生在任何 `clock.advance` 之前，競爭窗口完整保留。
     11. `issue312_f7_deferred_replay_preserves_each_secret_input_at_all_sinks`（[issue311_window_regression.rs](file://crates/sw-daemon/tests/issue311_window_regression.rs#L1254-L1285)）：`BlockForever` 扣住 replay TX，窗口完整保留。
     12. `wp58_rpc_device_attach_during_clear_drain_returns_session_recovering`（[dispatch.rs](file://crates/sw-daemon/tests/dispatch.rs#L8334-L8342)）：`BlockForever` 扣住 drain 驗證 `SESSION_RECOVERING` 與零額外 TX 後，才 `exclude("op ")` 放行重掛。
3. **任何斷言、期限、案例被放寬**：
   - 無放寬、無刪案例或縮弱斷言。本輪調長上限處全屬「刻意扣住競爭窗口的屏障／guard」安全網改用 `SETTLE_HARD_LIMIT`（120 s，[settle.rs](file://crates/sw-pal/src/fakes/settle.rs#L672-L695)、[custody.rs](file://crates/sw-core/tests/custody.rs#L1998-L3005)、[command_exec.rs](file://crates/sw-core/tests/command_exec.rs#L18108-L18110)、[issue311_secret_echo.rs](file://crates/sw-daemon/tests/issue311_secret_echo.rs#L347)），且 `stall_recv` 將原本逾時無聲放行改為明確 panic，實為收緊而非放寬。
   - `ManagerRig::wait_until`（[support/mod.rs](file://crates/sw-core/tests/support/mod.rs#L2905-L2923)）與 `ServiceRig` 的 `wait_until`／`wait_state`／`RecvProgress`（[service_rig.rs](file://crates/sw-daemon/tests/support/service_rig.rs#L459-L561)）無進展時仍在原 5 s／10 s 失敗，有進展時才延至最多 120 s，並對假時鐘設 `FAKE_PROGRESS_BUDGET_NS = 60 s` 上限。
   - [test_stage0_wal_av_sim.py](file://tests/test_stage0_wal_av_sim.py#L212-L217) 本輪僅補引 T8 docstring，斷言不變。
   - `sw-pal` `fakes::settle::tests` 移除的斷言僅對應 `b1ab1849` 一併刪除的未使用 API，其餘保留介面覆蓋不減反增（新增 `linked_tracker_is_part_of_settle`、`stall_recv_is_bounded_and_fails_loudly`，共 11 支）。
4. **延遲點與觀察點不會進 release**：
   - `fakes` 模組位於 `#[cfg(feature = "test-fakes")]` 下（[crates/sw-pal/src/lib.rs](file://crates/sw-pal/src/lib.rs#L18-L19)）；本輪唯一改動的產品檔 [op_runner.rs](file://crates/sw-core/src/op_runner.rs#L1978-L1990) 以 `#[cfg(feature = "test-fakes")]`／`#[cfg(not(feature = "test-fakes"))]` 明確隔離；全部 `DelayPoint`（`actor.rs`、`uart_bridge.rs`、`tx_writer.rs`、`matcher.rs`、`hub.rs`）皆在 `test-fakes` 守衛內，各 `Cargo.toml` 皆未預設開啟 `test-fakes`。
   - 重編 release `serialwrap`／`serialwrapd` 後跑 [check_test_hook_markers.py](file://scripts/rust/check_test_hook_markers.py) 通過，且對照組 debug 測試執行檔被同一腳本以 `SERIALWRAP_TEST_SETTLE_DELAY_MS` 擋下。
5. **編排者額外核對項目**：
   - **`recover_attached_reprobe_bootloader_classification`**：[command_exec.rs](file://crates/sw-core/tests/command_exec.rs#L25141-L25148) 改以 `on_tx_match("^$", ...)` 讓假 bootloader 每次 Enter 皆回 `\r\n=> `，消除假時鐘 0 ns 下 reader 喚醒 Tick 搶先自動重探耗掉一次性回覆的競態。綁單 CPU（`taskset -c 0`）連跑 **80／80 全數通過**。
   - **插樁後會紅的三支**：
     - `wp56_rpc_async_reboot_evidence_wait`（[dispatch.rs](file://crates/sw-daemon/tests/dispatch.rs#L7230-L7238)、[dispatch.rs](file://crates/sw-daemon/tests/dispatch.rs#L7735-L7935)）：`wp56_advance_secs` 已以 `r.settle()` 取代固定 25 ms 睡眠；第 (7) 步 `wait_until` 內 `r.clock.advance(250ms)` 啟用 `settle_on_advance()` 且 `wait_until` 改自最後進展起算，不再依賴實時。實跑 `actor=200` 通過。
     - `wp56_spontaneous_reboot_has_no_evidence_wait`（[command_exec.rs](file://crates/sw-core/tests/command_exec.rs#L23621-L23650)）與 `wp73_reboot_clears_rx_for_console_unlock_avoids_stale_prompt_evidence`（[command_exec.rs](file://crates/sw-core/tests/command_exec.rs#L28369-L28416)）：皆走 `ActorRig::inject_rx`、`advance_until`（`h.settle`＋步數上限 `ADVANCE_UNTIL_MAX_STEPS=3300`）與 `RigDeadline`，不再依賴實時。實跑 `actor=200`、`matcher=200`、`reader=200,tx=200` 皆通過。
   - **實跑記錄（HEAD `fb420b7a`，`CARGO_TARGET_DIR=~/.cache/serialwrap-cargo/solrev-v053-v053-test-settle-target`）**：

| 項目 | 命令 | 最後一行／結果 |
|---|---|---|
| 前輪 -1 單支（`matcher=200`） | `light-slot env SERIALWRAP_TEST_SETTLE_DELAY_MS=matcher=200 cargo test --locked -p sw-daemon --all-features --test issue311_secret_echo issue311_console_unlock_newline_before_secret_submit_does_not_end_echo_guard -- --exact`（1 次＋連跑 6 次） | 7／7 通過；末次 `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 61 filtered out; finished in 1.56s` |
| 驗收 2，`matcher=200`，`issue311_secret_echo` | `light-slot env SERIALWRAP_TEST_SETTLE_DELAY_MS=matcher=200 cargo test --locked -p sw-daemon --all-features --test issue311_secret_echo --no-fail-fast` | `test result: ok. 62 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.81s` |
| 驗收 2，`actor=200`，`issue311_secret_echo` | `light-slot env SERIALWRAP_TEST_SETTLE_DELAY_MS=actor=200 cargo test --locked -p sw-daemon --all-features --test issue311_secret_echo --no-fail-fast` | `test result: ok. 62 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 58.14s` |
| 驗收 2，`matcher=200`／`actor=200`，`session_rpc_p7` | `light-slot env SERIALWRAP_TEST_SETTLE_DELAY_MS=<注入> cargo test --locked -p sw-daemon --all-features --test session_rpc_p7 --no-fail-fast` | `matcher=200`：`ok. 12 passed; 0 failed`（0.27s）；`actor=200`：`ok. 12 passed; 0 failed`（8.05s） |
| 驗收 2，`matcher=200`，`i363_quiet_starvation` | `light-slot env SERIALWRAP_TEST_SETTLE_DELAY_MS=matcher=200 cargo test --locked -p sw-core --features test-fakes --test i363_quiet_starvation --no-fail-fast` | `test result: ok. 60 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 4.64s` |
| 驗收 2，`actor=200`，`i363_quiet_starvation` | `heavy-slot serialwrap-v053 nice -n 10 … env SERIALWRAP_TEST_SETTLE_DELAY_MS=actor=200 cargo test --locked -p sw-core --features test-fakes --test i363_quiet_starvation --no-fail-fast` | `test result: ok. 60 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 613.15s` |
| 驗收 2，`matcher=200`，`command_exec` 整檔 | `light-slot env SERIALWRAP_TEST_SETTLE_DELAY_MS=matcher=200 cargo test --locked -p sw-core --features test-fakes --test command_exec --no-fail-fast` | `test result: ok. 564 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 11.58s` |
| 定向 `actor=200`，`command_exec`（i309、wp56、wp73、i294_r10／r11、bc22_069） | `light-slot env SERIALWRAP_TEST_SETTLE_DELAY_MS=actor=200 cargo test --locked -p sw-core --features test-fakes --test command_exec --no-fail-fast -- i309_background_capture_waits_for_queued_rx_before_finalizing i309_background_capture_waits_for_rx_inflight_before_finalizing wp56_spontaneous_reboot_has_no_evidence_wait wp73_reboot_clears_rx_for_console_unlock_avoids_stale_prompt_evidence i294_r10_ i294_r11_human_job_queued_before_command_submit_suppresses_rescue i294_r11_fence_rejected_human_job_before_report_suppresses_rescue bc22_daily_row_069 …` | `test result: ok. 14 passed; 0 failed; 0 ignored; 0 measured; 550 filtered out; finished in 134.45s` |
| 定向 `reader=200,tx=200`，`command_exec`（wp56、wp73、i294_r20） | `light-slot env SERIALWRAP_TEST_SETTLE_DELAY_MS=reader=200,tx=200 cargo test --locked -p sw-core --features test-fakes --test command_exec --no-fail-fast -- wp56_spontaneous_reboot_has_no_evidence_wait wp73_reboot_clears_rx_for_console_unlock_avoids_stale_prompt_evidence i294_r20_empty_recovery_releases_timeout_rescue_guard_and_allows_later_human_submit` | `test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 561 filtered out; finished in 3.15s` |
| 綁單 CPU 重跑 `recover_attached_reprobe_bootloader_classification` | `for i in $(seq 1 80); do taskset -c 0 .../debug/deps/command_exec-eda1a715476ca46b recover_attached_reprobe_bootloader_classification --exact --quiet; done` | `recover_attached_reprobe_bootloader_classification taskset -c 0: 80/80 PASSED` |
| 定向 `actor=200`，`dispatch`（wp56、wp58） | `light-slot env SERIALWRAP_TEST_SETTLE_DELAY_MS=actor=200 cargo test --locked -p sw-daemon --all-features --test dispatch --no-fail-fast -- wp56_rpc_async_reboot_evidence_wait wp58_rpc_device_attach_during_clear_drain_returns_session_recovering` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 241 filtered out; finished in 20.00s` |
| 定向 `actor=200`，`session_manager`（pin_then_clear、sticky_retarget） | `light-slot env SERIALWRAP_TEST_SETTLE_DELAY_MS=actor=200 cargo test --locked -p sw-core --features test-fakes --test session_manager --no-fail-fast -- pin_then_clear_on_attached_session_applies_pin sticky_retarget_cancelled_before_and_after_take_never_reopens` | `test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 150 filtered out; finished in 86.74s` |
| `sw-pal` settle 單元測試 | `light-slot cargo test --locked -p sw-pal --features test-fakes --lib settle` | `test result: ok. 11 passed; 0 failed; 0 ignored; 0 measured; 62 filtered out; finished in 0.12s` |
| 修改的 Python 測試檔 | `light-slot python3 -m pytest -q tests/test_stage0_wal_av_sim.py` | `44 passed, 2 skipped in 3.69s`（2 skipped 為 `windows_native`，本機無法執行） |
| 驗收 4，Windows 檢查 | `heavy-slot serialwrap-v053 nice -n 10 … cargo check --locked --target x86_64-pc-windows-gnu --workspace --all-features` | rc=0，`Finished dev profile [unoptimized + debuginfo] target(s) in 5.82s` |
| 驗收 4，release 建置與鉤子檢查 | `heavy-slot serialwrap-v053 nice -n 10 … cargo build --release --locked -p sw-cli -p sw-daemon` ＋ `python3 scripts/rust/check_test_hook_markers.py --binary .../release/serialwrap --binary .../release/serialwrapd`（並以 debug `issue311_secret_echo-*` 作負向對照） | `Finished release profile [optimized + debuginfo] target(s) in 50.31s`；`測試鉤子檢查通過：2 個執行檔；parity allowlist=4`；對照組確實回報 `含測試鉤子 SERIALWRAP_TEST_SETTLE_DELAY_MS` 並以非 0 退出 |
| 驗收 4，`policy_check` 與契約檢查 | `python3 -m policy_check --repo .`；`python3 -m tools.contracts check` | `policy_check` rc=0（pass: 25, fail: 0, warn: 2，末段 `R-27 — pass`）；`tools.contracts check` rc=0（`"findings":[],"ok":true`） |

## 既有碼待辦（不計入結論）

- 待登記節點（`sw-pal` `fakes::settle::tests`，本輪由 9 支增修為 11 支）：
  - `unit_is_busy_until_parked_and_due_wake_counts_as_busy`
  - `generation_and_pending_block_settle`（原 `generation_pending_and_tokens_block_settle`）
  - `progress_extends_safety_net_and_only_stuck_units_fail`
  - `nested_park_is_noop`（原 `nested_park_and_busy_scope_are_noops`）
  - `stall_is_excluded_until_released`（原 `stall_is_excluded_until_released_and_excludes_same_label_tokens`）
  - `exclude_guard_restores_on_drop`（原 `exclude_guard_and_checks`）
  - `linked_tracker_is_part_of_settle`（本輪新增）
  - `poke_is_called_for_due_waiters_and_poison_is_reported`
  - `hint_merges_into_park_and_stall_until_ready_releases_on_signal`
  - `stall_recv_is_bounded_and_fails_loudly`（本輪新增）
  - `parse_delays_reads_each_point_and_rejects_unknown`
- 承前輪未登記為靜止單位的產品執行緒（custody、event dispatcher、flash endpoint／coordinator、`tx_writer.rs:317`），與 `FakeConsole` 行程層級共用 `settle_gen`。
- `ServiceRig::build_with_code_identity_and_state_fs_and_observers`（[service_rig.rs](file://crates/sw-daemon/tests/support/service_rig.rs#L1354-L1381)）當呼叫端傳入自訂 `serial_backend` 時，`RigProgress.devices` 仍指向未使用的預設 `FakeSerialBackend` 裝置（不影響 WAL／state／clock 進展觀測）；`ServiceRig::with_flash`（[service_rig.rs](file://crates/sw-daemon/tests/support/service_rig.rs#L1936-L2067)）未呼叫 `clock.settle_on_advance()`。
- `changelog.d/v053-test-settle.md` 的 `type: chore` 依編排者補充於整合時修正。

## 對裁決的異議（不計入結論）

無。

結論：可放行
