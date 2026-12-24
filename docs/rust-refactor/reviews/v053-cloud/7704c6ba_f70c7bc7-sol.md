> 審查者：claude-fable-5-2（codex 額度用完期間代理，2026-12-24 編排者依額度調派）

## A 前輪 finding 核對

無（本次無前輪報告）。

## B 新發現

工作單驗收第 2 項（T4：四個測試檔在五種注入下各跑一次全過）未達。我實跑 `matcher=200` 與 `actor=200` 兩種注入，四個檔案中三個轉紅，共四個獨立機制。這些測試本體多為既有碼，但都在驗收第 2 項指名的檔案內，所以列入 B。

- **V053-f70c7bc-1 [Medium]** `crates/sw-daemon/tests/issue311_secret_echo.rs:281`（連同 `:2125-2132` 等四處時鐘驅動器、`crates/sw-core/src/event_engine/mod.rs:168-169`）— 靜止判定看不到 matcher，測試執行緒的等待也不計入靜止。
  - 失敗情境：`SERIALWRAP_TEST_SETTLE_DELAY_MS=matcher=200` 單獨執行 `issue311_console_unlock_newline_before_secret_submit_does_not_end_echo_guard`，6／6 次 FAILED，panic 於 `:1214`「真正 prompt 後未送出 ready probe」，`last_error=CONSOLE_UNLOCK_PROMPT_TIMEOUT`。
  - 無注入、`matcher=50／100／150` 都通過；同一注入整檔平行跑 2／2 通過，結果隨負載改變。
  - 原因：`event_rig()` 用獨立的 `FakeClock::new()`，matcher 單位登記在 event engine 自己的追蹤器；驅動器只等 service clock 的追蹤器就繼續推進，2 秒假時間逾時先到。
  - 修法：EventRig 改用 `service.clock`，或驅動器同時等兩個追蹤器；測試執行緒在「放行回顯→注入 prompt」之間持有 `token`／`busy_scope`，或改由測試自己 `settle`＋`advance`，不用自由推進的驅動器。
- **V053-f70c7bc-2 [Medium]** `crates/sw-daemon/tests/issue311_secret_echo.rs:1340-1350` — `wait_for_session_error` 以實時 5 秒等一個假時間事件，違反 T1／T2。
  - 失敗情境：`actor=200` 整檔 `test result: FAILED. 58 passed; 4 failed; … finished in 36.10s`。
  - 四支都 panic 於 `:1350`「未取得預期錯誤碼」：`issue311_login_secret_equals_prompt_without_echo_waits_for_line_boundary`、`issue311_login_prompt_prefix_overlapping_secret_does_not_timeout`，以及對應的兩支 `console_unlock_*`。
  - 原因：驅動器每步等 actor 靜止，假時間變慢，5 秒實時內走不到逾時點。
  - 修法：改成有進展就重算的期限（比照 `RigDeadline`，以 `clock.mono_ns()` 與寫入計數判斷進展），或由測試執行緒自己推進到期限再斷言。
- **V053-f70c7bc-3 [Medium]** `crates/sw-core/tests/i363_quiet_starvation.rs:1552`（`late_candidate_row`）— 斷言取樣點與排隊命令出列競爭。
  - 失敗情境：`actor=200` 下 `i363_deadline_finished_scan_late_candidate_no_rescue` 與 `i363_deadline_unfinished_scan_late_candidate_no_rescue` 都 FAILED（整檔 `FAILED. 58 passed; 2 failed; … finished in 613.21s`；單支重跑也紅；無注入 3／3 通過）。
  - 預期 TX 為 `printf X\n`，實際為 `printf X\nprintf Y\n`。多出的是排隊中的下一筆命令，不是救援鍵；`:1551` 的 `recovery_action=NONE`、`READY` 都通過，產品行為沒變。
  - 原因：`:1552` 讀 WAL 時，actor 已把 `queue_other_agent` 排的 `printf Y` 送出。
  - 修法：以 cmd_id 過濾後斷言只有 X 的 TX；或在 `times_out_at` 之前用已宣告 stall 的寫入閘門扣住下一筆，斷言後放行。不得改成刪除這條斷言。
- **V053-f70c7bc-4 [Medium]** `crates/sw-core/tests/command_exec.rs:25443`（`i309_background_capture_waits_for_queued_rx_before_finalizing`）— 狀態斷言隨負載改變。
  - 失敗情境：`actor=200` 整檔 `test result: FAILED. 563 passed; 1 failed; … finished in 832.17s`，`left: Str("done") right: Str("active")`。
  - 前一條斷言（capture 含 `LATE-QUEUED-RX`）通過；同一注入單支 3／3 通過、無注入 3／3 通過。
  - 推定機制（未追到產品碼逐行）：延遲下 `ResultTail` 排在已到期的 Tick 之後才被處理，capture 已收尾。
  - 修法：取 `ResultTail` 之前用 `pause_before_event` 把 actor 停在下一個事件並宣告 stall；實作者須先確認「併入晚到 RX 後同一假時刻收尾」是否為預期行為。
- **V053-f70c7bc-5 [Low]** `crates/sw-pal/src/fakes/settle.rs:306,317,329,353,693`、`crates/sw-pal/src/fakes/clock.rs:125` — `add_token`／`token`／`register_check`／`exclude`／`busy_scope`／`advance_settled` 除單元測試外沒有呼叫處。全在 `test-fakes` 之下，T1 三個條件已由停放、pending、hint 涵蓋，不構成判定缺口。修法：第 1 項修正時接上，否則移除。
- **V053-f70c7bc-6 [Low]** `crates/sw-daemon/tests/support/service_rig.rs:1498-1515` — `ServiceRig::settle` 改用追蹤器後，非 threaded 時鐘上自推等待的執行緒被視為閒置，168 個既有呼叫處的保證變弱（三支 issue281 因此已改等明確事件）。沒有找到具體失敗的測試。修法：在函式註解寫明這個限制。
- **V053-f70c7bc-7 [Low]** `crates/sw-pal/src/fakes/settle.rs:512-528` — 產品端自推前等靜止逾時只印 stderr、把追蹤器標成失效後繼續跑。本次所有失敗 log 沒有出現該訊息，沒有具體情境。修法：測試台收尾時檢查失效標記並失敗。
- **V053-f70c7bc-8 [Low]** `crates/sw-core/tests/support/mod.rs:2566`（`progress_key` 含時鐘讀數，有背景驅動器時真的卡住要 120 秒才失敗）、`:2510`（`request_until_stalled` 重寫了產品 `ActorHandle::request` 的 lane 選擇，日後可能分歧）。
- **V053-f70c7bc-9 [Low]** 保留睡眠清單與逐支表只存在工作目錄外的執行紀錄，repo 內追溯不到（T5 要求逐支列理由）。修法：放進 `docs/rust-refactor/reviews/` 或 changelog fragment。

### 審查清單逐點作答

0. 待登記項目列在下方「既有碼待辦」，不計入結論。
1. **靜止判定的漏洞**：指定的三個窗口都沒有空窗。
   - 信箱取出到處理：`mailbox.rs` 的 `settle_wait_lanes` 在取出前就結束停放。
   - TX 完成到 Report：`tx_writer.rs` 的 `wait_report` 以停放加 pending 等待，通道非空即視為忙。
   - reader 讀到未交付：`uart_bridge.rs` 的 `settle_gen` 與停放轉換在同一把鎖。
   - 實際漏洞在追蹤範圍之外：多個 `FakeClock` 各有追蹤器（第 1 項）、測試執行緒的實時等待不計入（第 1、2 項）、非 threaded 自推等待者（第 6 項）、未登記的執行緒（custody、event dispatcher、flash；見既有碼待辦）。
2. **競爭是否仍測得到**：抽 11 支，窗口都仍由閘門或暫停點釘住。
   - `command_cancel_running_revokes_tx_op`（`command_exec.rs:26710`）
   - i418 A7 `step_until_first_key`（`i418_cancel_recovery_key.rs:88`）
   - `i363_deadline_unfinished_scan_late_candidate_no_rescue`（窗口仍在，但見第 3 項）
   - `wp56_stop_while_attaching`
   - `fake_clock_advance_wakes_timer_promptly`（`mailbox.rs:422`）
   - `release_partial_in_flight_command_writes_single_aborted_meta`（`session_manager.rs:1573`）
   - `begin_shutdown_blocks_hotplug_open`（`session_manager.rs:1644`）
   - `release_during_push_aborted_cmd_true`（`handoff.rs:33`）
   - `attach_interactive_owner_false_during_replay_hold`（`rpc_console.rs:894`）
   - `issue312_f7_deferred_replay_preserves_each_secret_input_at_all_sinks`（`issue311_window_regression.rs:1229`）
   - `probe_window_console_bytes_dropped`（`flash_session_core.rs:571`）
   - 例外：`issue311_console_unlock_newline_…` 的窗口沒有被釘住（第 1 項）。
3. **放寬**：沒有測試被刪、ignore 或改名。
   - 被移除的 assert 都是實時安全網，改為步數上限（`command_exec.rs` 的 `ADVANCE_UNTIL_MAX_STEPS=3300` 等）。
   - `RIG_WAIT`（`support/mod.rs:1763`）由固定 5 秒改為自最後進展起算、總計 120 秒；沒有測試以該逾時為斷言。
   - `tests/test_stage0_wal_av_sim.py` 移除 p99 ≤ 50 ms：依 T8（`origin/docs/parity-amendments` 的 rulings）不處理，T8 條件已核對（見下表）。
4. **不進 release**：`settle.rs` 整個在 `fakes` 之下（`crates/sw-pal/src/lib.rs:18-19`），產品碼的延遲點與單位登記都在 `test-fakes` 守衛內，其餘是等價改寫（`for x in rx` 改 `loop { recv }`）。release 產物的鉤子檢查通過；對照組 debug `serialwrapd` 被同一檢查器擋下，檢查器有效。
5. **實跑**（HEAD `f70c7bc7`，工作樹乾淨）：

| 項目 | 命令 | 最後一行／結果 |
|---|---|---|
| 驗收 2，`matcher=200`，sw-core | `heavy-slot serialwrap-v053 nice -n 10 …` 內 `env SERIALWRAP_TEST_SETTLE_DELAY_MS=matcher=200 cargo test --locked -p sw-core --features test-fakes --test command_exec --test i363_quiet_starvation --no-fail-fast` | `ok. 564 passed; 0 failed`（15.73s）；`ok. 60 passed; 0 failed`（5.32s） |
| 驗收 2，`actor=200`，sw-core | 同上，改注入 | `FAILED. 563 passed; 1 failed`（832.17s）；`FAILED. 58 passed; 2 failed`（613.21s） |
| 驗收 2，`matcher=200`，sw-daemon | `light-slot env …=matcher=200 cargo test --locked -p sw-daemon --all-features --test <檔> --no-fail-fast` | `issue311_secret_echo`：`ok. 62 passed`（3.75s，但單支 6／6 紅）；`session_rpc_p7`：`ok. 12 passed`（0.28s） |
| 驗收 2，`actor=200`，sw-daemon | 同上，改注入 | `issue311_secret_echo`：`FAILED. 58 passed; 4 failed`（36.10s）；`session_rpc_p7`：`ok. 12 passed`（8.05s） |
| 驗收 4，Windows 檢查 | `cargo check --locked --target x86_64-pc-windows-gnu --workspace --all-features` | rc=0，`Finished dev profile … in 0.05s`（同一 HEAD 先前已編過，沒有重編任何 crate） |
| 驗收 4，policy | `python3 -m policy_check --repo .` | rc=0，末段 `R-27 — pass` |
| 驗收 4，鉤子 | `cargo build --release --locked -p sw-cli -p sw-daemon`，再跑 `check_test_hook_markers.py --binary …/release/serialwrap --binary …/release/serialwrapd` | 建置 rc=0（產物已是最新，12:03 建於同一 HEAD）；`測試鉤子檢查通過：2 個執行檔；parity allowlist=4` |
| 修改的 Python 測試 | `light-slot python3 -m pytest -q tests/test_stage0_wal_av_sim.py` | `44 passed, 2 skipped in 3.64s` |
| T8 突變 | `python3 -B …/settle/avsim_mutation.py "$PWD"`（行程內突變，不改檔） | 四種突變都轉紅，`mutation summary: all as expected` |
| sw-pal 單元測試 | `light-slot cargo test -p sw-pal --features test-fakes --lib settle` | `ok. 9 passed; 0 failed` |

- 被跳過的兩支 av_sim 是 `windows_native` 案例，其中 `test_native_av_sim_helper_holds_wal_and_writer_completes` 正是本輪加上 go／ack 交握（T7）的那支；這段修改在本環境沒有執行到。
- 快速道第一次跑 i363 `actor=200` 在 10 分鐘上限被砍（rc=124），之後在 heavy-slot 內跑完，結果如上表。
- heavy-slot 12:45 排隊、13:15 取得格位、13:41 結束，占用 26 分鐘，在清單 5 的 60 分鐘上限內，但超過一般 15 分鐘的定向測試指引。
- `reader`／`tx`／`hub` 三種注入只跑過第 1 項那一支（都通過），沒有跑整檔。
- 驗收第 1、3 項沒有跑。
- log 與 `meta.txt`、`light-meta.txt` 在 `~/.cache/serialwrap-cargo/solrev-v053-v053-test-settle-target/review-logs/`。

## 既有碼待辦（不計入結論）

- 待登記節點：sw-pal `fakes::settle::tests` 9 支。
  - `unit_is_busy_until_parked_and_due_wake_counts_as_busy`
  - `generation_pending_and_tokens_block_settle`
  - `progress_extends_safety_net_and_only_stuck_units_fail`
  - `nested_park_and_busy_scope_are_noops`
  - `stall_is_excluded_until_released_and_excludes_same_label_tokens`
  - `exclude_guard_and_checks`
  - `poke_is_called_for_due_waiters_and_poison_is_reported`
  - `hint_merges_into_park_and_stall_until_ready_releases_on_signal`
  - `parse_delays_reads_each_point_and_rejects_unknown`
- 未登記為靜止單位的產品執行緒：custody（`custody.rs:1282,1475`）、event dispatcher（`dispatcher.rs:370`）、flash endpoint／coordinator、`tx_writer.rs:317`。`dispatch.rs` 因此保留 200 ms 睡眠。
- `FakeConsole` 的 `settle_gen` 是行程層級共用，同一測試執行檔內的測試會互相喚醒，只影響效率。
- 實作者回報的既有紅燈（`handoff_stop` 兩支、`default_cli_update_scope_cannot_bypass_foreign_daemon`）我沒有驗證。

## 對裁決的異議（不計入結論）

無。

結論：需修正
