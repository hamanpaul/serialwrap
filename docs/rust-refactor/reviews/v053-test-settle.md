# 測試決定性（二）：逐支結果與保留的實時睡眠

> 規則依據：`docs/rust-refactor/reviews/rulings/v053.md`（`docs/parity-amendments` 分支）「測試的決定性（二）」T1～T8。
> 變更摘要見 `changelog.d/v053-test-settle.md`。本檔不改變任何判準，只記錄注入結果與保留理由。

## 一、變慢手段

`SERIALWRAP_TEST_SETTLE_DELAY_MS="<執行緒>=<毫秒>[,…]"` 讓指定執行緒每次處理前延遲固定時間；執行緒為 `actor`、`reader`、`tx`、`matcher`、`hub`。只在 `test-fakes` 之下存在，正式產物由 `scripts/rust/check_test_hook_markers.py` 檢查。

## 二、逐支表

「轉紅」欄列出注入，以及觀察到紅燈的提交：

- `abc346f7`：只加入延遲注入點，測試台尚未改寫（舊寫法）。
- `f70c7bc7`、`cc3f658e`、`305d553f`：本項改寫途中的提交；這些案例在當時的測試台下轉紅，另外修正。它們在舊寫法下是否轉紅沒有逐支比較。

「修正後」欄為本項最後一次修改測試程式之後、同一注入的結果。

| 案例 | 檔案 | 轉紅（注入 @ 提交） | 修正後 | 成因與修正 |
|---|---|---|---|---|
| `wp56_spontaneous_reboot_has_no_evidence_wait` | `command_exec` | `reader=200`、`tx=200` @ `abc346f7` | 綠 | 每步推進只睡 3 ms，假時間跑在 RX／TX 處理之前；改為先靜止再推進 |
| `wp73_reboot_clears_rx_for_console_unlock_avoids_stale_prompt_evidence` | `command_exec` | `actor=200`、`reader=200`、`tx=200` @ `abc346f7` | 綠 | 同上 |
| `i363_deadline_unfinished_scan_late_candidate_no_rescue` | `i363_quiet_starvation` | `actor=200` @ `abc346f7`、`f70c7bc7` | 綠 | 「前一筆結算後、排隊命令寫出前」的檢查時點沒有固定；改以扣住下一次寫入固定 |
| `i363_deadline_finished_scan_late_candidate_no_rescue` | `i363_quiet_starvation` | `actor=200` @ `f70c7bc7` | 綠 | 同上 |
| `issue311_console_unlock_newline_before_secret_submit_does_not_end_echo_guard` | `issue311_secret_echo` | `actor=200`、`reader=200`、`tx=200`、`hub=200` @ `abc346f7` | 綠 | 推進早於處理 |
| 同上 | `issue311_secret_echo` | `matcher=200` @ `abc346f7`、`f70c7bc7` | 綠 | event matcher 用自己的假時鐘，不在服務端追蹤器內；兩個追蹤器相連後看得到它還在處理 |
| `issue311_login_secret_equals_prompt_without_echo_waits_for_line_boundary`、`issue311_login_prompt_prefix_overlapping_secret_does_not_timeout` 與對應的兩支 `console_unlock` 案例 | `issue311_secret_echo` | `actor=200` @ `f70c7bc7` | 綠 | 等待錯誤碼用固定 5 秒實時上限；改為自最後一次進展起算 |
| issue 351 四支：`i294_r13_actor_effect_barrier_covers_timeout_entries_and_echo_states`、`i309_prompt_timeout_keeps_first_terminal_receive_snapshot`、`i309_zero_quiet_window_keeps_rx_sequence_issued_before_wal_and_terminal_snapshot`、`i309_terminal_snapshot_waits_for_rx_publication` | `command_exec` | `actor=1000` @ `abc346f7` | 綠 | 測試台同步請求用固定 5 秒實時上限；改為自最後一次進展起算 |
| issue 352：`issue281_alias_assign_marks_yaml_owner_conflict` | `dispatch` | `actor=1000` @ `abc346f7` | 綠 | `ServiceRig` 等待用固定 10 秒實時上限；同上 |
| `pin_then_clear_on_attached_session_applies_pin` | `session_manager` | `actor=50`、`actor=200` @ `f70c7bc7` | 綠 | `ManagerRig` 的等待用固定 5 秒實時上限；同上 |
| `sticky_retarget_cancelled_before_and_after_take_never_reopens` | `session_manager` | `actor=20` @ `cc3f658e` | 綠 | 「開埠已取消」與「close receipt」兩個通知的先後沒有固定；固定前者先到 |
| `recover_attached_reprobe_bootloader_classification` | `command_exec` | 綁單一 CPU 時偶發、額外送一個喚醒 Tick 時必紅 @ `f70c7bc7` | 綠 | 假裝置只回一次提示字元，被自動重探先用掉；改為每次 Enter 都回 |
| `i294_r11_human_job_queued_before_command_submit_suppresses_rescue`、`i294_r11_fence_rejected_human_job_before_report_suppresses_rescue`、`bc22_daily_row_069` | `command_exec` | `actor=200` @ `305d553f`（單支即紅） | 綠 | human 送出執行緒只等 writer 回報 10 秒實時，到期就放掉「在途」guard，競爭窗口提前消失；改用 120 秒總上限 |
| `i309_background_capture_waits_for_queued_rx_before_finalizing` | `command_exec` | `actor=200` 整檔時 @ `f70c7bc7`（單支不紅） | 綠 | 見第三節 |

issue 351、352、383：

- **351**：200 ms 注入重現不出來；`actor=1000` 可重現 issue 原文的 `session RPC 失敗：internal timeout`，新寫法下四支全過。
- **352**：200 ms 注入重現不出來；`actor=1000` 可重現 issue 原文的「等待逾時（10s）」，新寫法下通過。
- **383**：重現不出來（`abc346f7`）。試過無注入、五個執行緒各 200 ms、全部 200 ms、`reader=500`、`reader=1000`、全部 1000 ms。

## 三、`i309` 背景擷取案例的時序

`i309_background_capture_waits_for_queued_rx_before_finalizing` 原本把假時鐘推過 2 秒後斷言 `active`。背景擷取的靜默窗口從 RX 的**接收時間**起算（`capture_rx` 以 `received_at` 更新最後活動時間），因此該 RX 併入後窗口早已過期，任何後續 Tick（例如 reader 結束在途讀取的喚醒）都可以依規則收尾成 `done`；Python 基線在同一條件下查詢當下就會收尾。這是產品預期行為，不是漏資料。

案例改為讓 RX 在命令終態後 0.5 秒收到、時鐘只推到 1.2 秒：不計這筆 RX 的窗口已過（Tick 會嘗試收尾），計入之後則未到期，`active` 有唯一答案。斷言未改。

以突變比較改寫前後（`cc3f658e` 的寫法與現行寫法）的偵測力，結果相同：

| 突變（`finalize_due_background_captures`） | 改寫前 | 改寫後 |
|---|---|---|
| 收尾守門整個拿掉（issue 309 修正前的行為） | queued、inflight 兩支都紅 | 同左 |
| 只拿掉「已收到但尚未派送的 RX」水位比對，保留「reader 在途讀取」檢查 | 只有 inflight 紅 | 同左 |

第二列中 queued 案例不紅，是因為 Tick 到達時 reader 已在下一次讀取中，由「在途讀取」檢查擋下；水位比對由 `i309_background_capture_waits_for_rx_inflight_before_finalizing` 涵蓋。

## 四、保留的實時睡眠

範圍為 `crates/sw-core/tests` 與 `crates/sw-daemon/tests` 的 `thread::sleep`。同一函式多處以「×N」表示。

共 373 處。

### 條件輪詢（等明確條件成立，實時上限只是安全網，不是處理完成的代理）（78）

- `crates/sw-core/tests/actor_liveness.rs`：`release_reaches_recovering_while_uart_blocked`
- `crates/sw-core/tests/command_exec.rs`：`bc22_h4_excluded_login_does_not_wait_for_q`、`i294_r13_wait_without_actor_rpc`、`command_cancel_running_revokes_tx_op`、`i294_r17_switch_manager_to_prpl`、`i294_r17_reconnect_waits_for_old_guard_then_unblocks_commands`
- `crates/sw-core/tests/drain_release_e2e.rs`：`queued_rx_receipt_round`×4、`wait_full`、`wait_flowing`、`lease_flood_round`、`receipt_entry_with_dependency_backlog`
- `crates/sw-core/tests/human_tx_lane.rs`：`human_tx_ledger_drains_after_1000_keys`
- `crates/sw-core/tests/i418_cancel_recovery_key.rs`：`assert_ledger_settled`、`i418_a3_cancel_mid_send_drops_tail`
- `crates/sw-core/tests/mailbox.rs`：`actor_probe_records_pre_dependency_data_for_drain_receipt`
- `crates/sw-core/tests/rx_observer_wiring.rs`：`observer_receives_exact_wal_seq_per_chunk`、`observer_called_after_wal_append`、`observer_panic_is_contained`
- `crates/sw-core/tests/session_manager.rs`：`wp510_review4_wait_warning`、`watcher_tick_services_deferred_wal_rotation`、`test_placeholder_attach_bridge_opened_send_failure_close_failed_retains_block`、`test_placeholder_attach_bridge_opened_send_failure_closed_settles`、`wp510r_r18_repeated_panic_claims_real_w6_held_handle`、`wp510r_r18_bind_waits_for_plain_opening_custody_terminal`、`wp510r_r17_w6_actor_exit_before_offer_adoption_reclaims_renamed_handle`、`wp510r_r4_w6_release_during_probe_freezes_probe_tx`
- `crates/sw-core/tests/shutdown_pending_waits.rs`：`wait_for_op_finished`、`shutdown_cancels_verified_self_test_waits`
- `crates/sw-core/tests/support/flash_core.rs`：`inject_rx`、`wait_command_tx_in_wal`、`wait_dut_contains`
- `crates/sw-core/tests/support/handoff.rs`：`assert_dut_silent`
- `crates/sw-core/tests/support/mod.rs`：`teardown_actor`、`teardown_hub`、`wait_for`、`wait_running`、`wait_done`、`request_until_stalled`、`wait_state`、`wait_until`
- `crates/sw-core/tests/timeout_recovery_keys.rs`：`stale_mailbox_input_after_recovery_is_not_replayed`、`stale_recovery_start_does_not_invalidate_new_connection_input`
- `crates/sw-daemon/tests/bc16_window.rs`：`submit_human_password_line`、`wait_background_done`、`wait_background_tx`
- `crates/sw-daemon/tests/dispatch.rs`：`wp510_rpc_bind_then_device_attach_replaces_placeholder`×2、`wp510_review11_rpc_release_timeout_late_close_before_bridge_open_keeps_revoke`、`wp510_review5_rpc_shutdown_before_bridge_takes_preopened_fail_close_reports_stalled`、`wp510_review6_rpc_finish_attach_op_race_keeps_unconfirmed_close_blocking`、`wp73_rpc_reboot_clears_rx_for_console_unlock_service_rig`、`gpx_rpc_clear_during_birth_takeover_reattaches_after_close`
- `crates/sw-daemon/tests/event_lifecycle.rs`：`poll`
- `crates/sw-daemon/tests/issue311_secret_echo.rs`：`wait_console_marker_count`、`issue312_wait_tx_and_command_done`、`issue312_wait_secret_event`
- `crates/sw-daemon/tests/issue311_window_regression.rs`：`wait_console_contains_from`、`wait_event_rule_completed`、`wait_event_rule_recorded`、`wait_capture_len`、`issue312_echo_registration_over_1024_masks_the_entire_rx_line`、`issue312_unfinished_wal_record_survives_abrupt_process_exit`
- `crates/sw-daemon/tests/mcu_rpc.rs`：`mcu_status_flashing_true_during_probe`、`stop_if_serving`
- `crates/sw-daemon/tests/reattach_retry_rpc.rs`：`wait_ready`、`i300_rpc_device_attach_takes_over_retry_open_inflight`
- `crates/sw-daemon/tests/rpc_console.rs`：`wait_for`
- `crates/sw-daemon/tests/self_test_safety.rs`：`wait_for`
- `crates/sw-daemon/tests/support/mod.rs`：`wait_stderr_contains`、`wait`、`wait_socket`、`wait_state_in_process`
- `crates/sw-daemon/tests/support/service_rig.rs`：`poll_until`、`wait_state`
- `crates/sw-daemon/tests/transport_health_rpc_i267.rs`：`wait_for`

### 負向等待：觀察對象含未追蹤執行緒（custody／交接或測試自建的 RPC 執行緒），靜止判定看不到（65）

- `crates/sw-core/tests/capture_p7.rs`：`stop_waits_for_inflight_write`×2
- `crates/sw-core/tests/drain_release.rs`：`wp510r_r3_spec_gap2_first_release_deadline_shared_by_second_release`、`wp510r_custody_after_completed_release`
- `crates/sw-core/tests/handoff.rs`：`release_dedupe_concurrent`
- `crates/sw-core/tests/session_manager.rs`：`wp510r_r18_reaper_stays_live_through_phase1`、`shutdown_includes_inflight_attach`、`product_executor_blocked_open_keeps_actor_responsive_and_release_drain_stalled`、`test_placeholder_attach_bridge_opened_send_failure_close_failed_retains_block`、`test_placeholder_attach_bridge_opened_send_failure_closed_settles`、`wp510r_r3_wp5_1_shutdown_pre_take_close_failure_warns`、`wp510r_r18_reaper_shutdown_finishes_accepted_reclaims_and_receipts`、`wp510r_r4_p8_e25b69c_2_redetect_release_stall_ledger_opening_then_released`、`wp510r_r4_w6_release_before_register_tombstone_aborts_open`、`wp510r_r4_w6_shutdown_during_open_closes_and_reports_drained`、`wp510r_r4_w6_release_close_failure_keeps_blocked_and_stalled`、`wp510r_r5_g1_concurrent_releases_of_inflight_attach_share_identical_reply`、`wp510r_r5_assert_cancelled_oserror_kept`、`wp510r_r6_dr1_h_placeholder_raw_open_undelivered_closes_via_ledger`、`wp510r_r6_dr5_b_placeholder_raw_opened_after_freeze`、`wp510r_r6_dr5_a_w6_open_returns_after_handoff_commit_closes_only`
- `crates/sw-daemon/tests/dispatch.rs`：`wp510_rpc_release_cancels_inflight_placeholder_attach`、`wp510_rpc_placeholder_retirement_enospc_stops_handoff`、`wp510_review7_rpc_oserror_handoff_retirement_enospc_does_not_roll_back`、`wp510_review8_rpc_bind_retry_parked_close_unconfirmed_keeps_block`×2、`wp510_review9_rpc_release_before_bind_device_online_closes_adopted_handle`、`wp510_review9_rpc_release_before_bind_device_online_close_unconfirmed_drain_stalled`、`wp510_review9_rpc_shutdown_before_bind_device_online_closes_adopted_handle`、`wp510_review9_rpc_rebind_before_bind_device_online_closes_adopted_handle`、`wp510_review9_rpc_release_with_parked_handle_of_bound_session_closes_it`、`wp510_review9_rpc_release_before_bridge_takes_dynamic_handoff_closes_without_reopen`、`wp510_review10_rpc_second_release_waits_handoff_close_in_progress`、`wp510_review10_rpc_releases_drain_stalled_while_handoff_close_blocked`×2、`wp510_review10_rpc_release_after_revoked_bridge_open_reported_completes`、`wp510_review11_rpc_release_timeout_keeps_revoke_until_bridge_open_reports`×2、`wp510_review11_rpc_release_timeout_late_close_before_bridge_open_keeps_revoke`×2、`wp510_review12_rpc_release_waits_retired_bridge_close_after_bind_stall`、`wp510_review7_assert_no_reopen`、`wp510r_r3_rpc_release_retired_failure_waits_first_deadline`、`wp510r_r3_rpc_p8_8463b22`×3、`wp510r_r3_rpc_wp5_1_shutdown_pre_take_close_failure_not_drained`、`wp510r_r3_rpc_p8_fdc1413_configure_close_failure_release_t1`、`wp510r_r3_rpc_p8_14fe592_commit_cancel_release_close_failure_t1`、`wp510r_r4_rpc_p8_e25b69c_2_redetect_release_stall_ledger_then_released`、`wp510r_r5_rpc_p8_a07fdfb_1_device_cancel_then_oserror_keeps_placeholder`、`wp510r_r5_rpc_p8_a07fdfb_1_retarget_and_back_before_oserror_retire_keeps_placeholder`、`wp510r_r6_rpc_dr5_c_release_rejected_under_handoff_freeze_parked_closed_by_shutdown`、`wp510r_r6_rpc_p8_add3ca0_1_release_stalled_on_parked_unplug_close_completes_late`、`wp510r_r6_rpc_p8_add3ca0_1_release_late_close_retries_when_safety_lane_full`、`wp510r_r6_rpc_late_release_snapshot_is_invalidated_by_bind`×2、`wp510r_r6_rpc_snapshot_query_timeout_preserves_late_release_completion`、`wp510r_i15_rpc_p8_990a04b_1_releases_queued_during_actor_pause_after_parked_close`×3、`wp510r_i15_rpc_release_triggered_parked_close_failure_waits_first_deadline`
- `crates/sw-daemon/tests/event_lifecycle.rs`：`shutdown_closes_event_intake_before_drain_behavior`
- `crates/sw-daemon/tests/event_rpc.rs`：`event_rpc_does_not_block_other_sessions`
- `crates/sw-daemon/tests/session_rpc_p7.rs`：`drive_clock`

### custody／reaper／deliverer 執行緒不在靜止追蹤範圍（36）

- `crates/sw-core/tests/custody.rs`：`handle_worker_stopped`×3、`test_actor_repeated_panic_stops_and_settles_custody`、`test_dr7_bind_device_online_full_queues_deliverer_and_retries`、`test_dr7_deliverer_pauses_on_formal_handoff_freeze_without_counting_deadline`×2、`test_dr7_deliverer_drops_obligation_on_formal_handoff_commit`、`test_parked_continuation_bind_claims_same_token_and_settles_on_release_close`、`test_parked_continuation_bind_rebind_away_settles_claimed_close`、`test_birth_takeover_handoff_from_ledger_unplug_settles_claimed_close`、`test_dr1_f1_to_f5_real_ioworker_reaper_drain`×2、`test_reclaim_after_reaper_stopped_falls_back_to_finish_async`、`test_dr1_f5_formal_adopt_bridge_unwind_after_claim_reaper_drains`、`test_dr1_a_w2_handoff_new_actor_lane_full_keeps_handle_and_adopts`、`test_dr1_d_release_not_enqueued_keeps_ledger_then_next_release_completes`、`dr1_e_after_reply_timeout`、`test_dr1_e1_release_reply_timeout_keeps_cancel_and_late_close_releases`、`test_dr1_e2_release_enqueued_then_actor_resumes_same_as_e1`、`wp510r_r2_delayed_target_actor_exit_does_not_reclaim_rekeyed_actor`×3、`test_dr2_a_replug_during_parked_close_waits_receipt_then_attaches_once`×2、`test_dr2_c_parked_close_failure_blocks_replug`、`test_dr2_b_release_bound_session_waits_parked_unplug_close`、`test_p8_add3ca0_1_late_parked_close_after_release_stall_completes_release`、`test_p8_add3ca0_1_late_parked_close_with_replug_completes_release_without_reopen`×2、`test_dr5_g1_pending_while_delivering_reaper_settles_then_single_delivery`×2、`test_dr5_f_g2_permanent_drops_obligation_parked_closed_by_shutdown`×2、`wp510r_i20_held_close_pause_does_not_block_other_com_receipts_or_shutdown`、`i20_reaper_close_failure_warn_once`

### 真 socket 分框與逾時（實時）（22）

- `crates/sw-daemon/tests/framing.rs`：`call`×4、`over_limit_partial_line_closes_before_newline`、`client_disconnect_does_not_cancel_handler`、`idle_connection_does_not_block_stop`、`half_line_and_unread_response_do_not_block_stop`×2、`read`、`write`、`slow_reader_large_response_is_not_truncated`、`stop_bounds_total_write_time_with_trickle_reader`×3、`stop_waits_for_in_handler_connection`、`accept`、`connection_cap_128_pauses_accept`×3、`wait_entered`、`stop_accept_does_not_wait_for_handlers`

### 檔案傳輸 DUT 對端執行緒不在靜止追蹤範圍（18）

- `crates/sw-core/tests/file_transfer_session.rs`：`quiet_before_start_zero_tx`、`quiet_midway_returns_autoboot_quiet_no_cleanup`、`drain_midway_with_written_bytes_returns_aborted_in_flight_and_meta`、`foreground_busy_returns_session_busy`、`command_submitted_during_transfer_fails_session_busy_not_deferred`、`agent_lease_returns_interactive_busy_zero_tx`、`non_ready_states_rejected_with_session_zero_tx`、`attached_not_command_capable_rejected_with_hint_zero_tx`、`human_keys_during_push_replayed_after_transfer_not_interleaved`、`release_during_push_discards_deferred_human_bytes`×2、`shutdown_settle_midline_stall_kills_line_and_aborts`、`shutdown_settle_midline_never_leaves_half_line`
- `crates/sw-core/tests/support/transfer_port.rs`：`wait_bytes`、`wait_contains`、`join_within`、`spawn_dut`、`pump_clock_until`

### event dispatcher 執行緒不在靜止追蹤範圍（17）

- `crates/sw-core/tests/event_dispatcher.rs`：`wait_for`、`wait_for_counter`、`create_truncate`、`spawn_value_error_emits_nothing_and_releases_rule`×2、`handler_panic_releases_slot_and_worker_survives`×2、`huge_timeout_native_handler_then_normal_rule_completes`、`counter_load_error_skips_fire_and_releases_rule`、`stop_deadline_aborts_running_handlers`、`close_intake_rejects_new_dispatch`×2、`stop_reports_unreaped_when_run_ignores_abort`、`timeout_kills_process_group`、`stop_aborts_handler_registered_after_deadline`
- `crates/sw-daemon/tests/event_lifecycle.rs`：`shutdown_closes_event_intake_before_drain_behavior`×2

### 真 daemon 交接與停止（實時）（14）

- `crates/sw-daemon/tests/handoff_stop.rs`：`wait_for`、`wait_finalize_reply`、`handoff_file_push_ticket_survives_human_replay`、`handoff_tx_fence_timeout_thaws_without_stop`、`auto_reprobe_ready_result_survives_failed_handoff_tx_fence`、`handoff_rollback_preserves_shutdown_freeze`、`assert_probe_refused`、`handoff_file_push_after_last_probe`、`handoff_ok_then_sc11_stop_order`、`shutdown_during_force_recover_poll_finishes_handler_and_exits_zero`×2、`start`、`handoff_drain_window_background_triggers_zero_tx`×2

### 真 daemon 行程（實時）（13）

- `crates/sw-daemon/tests/daemon_process.rs`：`wait_until`、`start`、`stop`、`startup_order_scan_rank_watch`、`sigterm_graceful_exit_0_and_flushes_queue`×2、`real_sigterm_to_started_daemon_exits_0_after_flush`×2、`daemon_stop_during_force_recover_with_client_gone`×2、`release_pause_hook_env_isolated_only`、`windows_ctrl_parent`×2

### 真 daemon 行程停止順序（實時）（10）

- `crates/sw-daemon/tests/shutdown_order.rs`：`wait_state`、`poll`、`child_main`×3、`stopping_gate_before_watcher_stop`×2、`second_sigterm_real_signal_exits_0`、`hotplug_child`、`shutdown_inflight_attach_drained_before_wal_close`

### 自由推進時鐘的步速上限（每步之前已等到靜止；RPC 或驅動由未追蹤執行緒送入）（8）

- `crates/sw-core/tests/human_tx_lane.rs`：`human_tx_ledger_drains_after_1000_keys`
- `crates/sw-core/tests/session_manager.rs`：`wp510r_r4_dr1_b_w6_offer_lane_full_custody_poll_claims_same_handle`
- `crates/sw-daemon/tests/dispatch.rs`：`p290_rpc_timeout_uses_effective_profile_keys_for_uart_and_wal`、`p290_rpc_unpinned_dynamic_command_and_recover_use_template_keys_for_uart_and_wal`、`p290_rpc_pinned_dynamic_recover_uses_pin_keys_for_uart_and_wal`
- `crates/sw-daemon/tests/rpc_console.rs`：`df20_send_with_pre_recover_or_reboot_id_not_found_zero_tx`
- `crates/sw-daemon/tests/self_test_safety.rs`：`advance_clock_until`
- `crates/sw-daemon/tests/support/service_rig.rs`：`drive_clock_step`

### 等執行緒或行程結束（drop 之後的釋放、真子行程、真 listener）（8）

- `crates/sw-core/tests/session_manager.rs`：`test_empty_manager_shutdown_drop_releases_dependencies`
- `crates/sw-daemon/tests/issue311_window_regression.rs`：`issue312_unfinished_wal_record_survives_abrupt_process_exit`×2
- `crates/sw-daemon/tests/rpc_console.rs`：`tcp_release_stops_listener_accepting`
- `crates/sw-daemon/tests/support/mod.rs`：`drop`、`spawn_stop_guarded_client`、`wait_ready`、`in_process_platform_with_handles`

### hub 測試台的 socket 客戶端（實時）（6）

- `crates/sw-core/tests/support/hub.rs`：`pump`、`settle`×2、`block_mailbox`、`stall`、`join_within`

### 量測實時回顯延遲（p99）（5）

- `crates/sw-core/tests/console_echo_latency.rs`：`console_keystroke_echo_p99_under_10ms`×2、`console_echo_sample_rejects_local_echo`、`console_input_flood_keeps_control_latency`×2

### console hub 單元測試（實時 socket／poll）（5）

- `crates/sw-core/tests/console_hub.rs`：`full_mailbox_pauses_reading_without_blocking_hub`、`loop_quota_bounds_drain`、`fill_pending`×2、`full_pending_does_not_spin`

### 等待執行緒卡在 fence 鎖或 echo 步速（非受追蹤等待點）（5）

- `crates/sw-core/tests/echo_paced.rs`：`wait_cancelled_by_drain_returns_promptly`、`quiet_arm_midway_maps_to_quiet_reason_zero_confirmed`、`selftest_probe_between_paced_slices_never_splits_slice`、`shutdown_publication_race_never_leaves_half_line`
- `crates/sw-core/tests/lease_selftest.rs`：`selftest_quiet_armed_during_submit_counts_committed`

### event engine 單元測試（直接驅動，未經測試台）（5）

- `crates/sw-core/tests/event_engine.rs`：`wait_type`、`completion_log_write_failure_skips_counter_and_cooldown`×2、`close_intake_stops_feed_and_stop_reports`×2

### 量測實時：斷言本身是實時經過時間（共用首次期限、喚醒耗時、推進後 200 ms 內處理）（5）

- `crates/sw-core/tests/mailbox.rs`：`fake_clock_advance_wakes_timer_promptly`、`fake_clock_advance_observes_drain_timeout_in_session`
- `crates/sw-core/tests/session_core_login.rs`：`rx_cancel_login_runs_wakes_waiter_and_spares_later_runs`
- `crates/sw-core/tests/session_manager.rs`：`wp510_lifecycle_concurrent_releases_share_first_attach_deadline`、`wp510r_r5_wp2_2_releases_share_first_absolute_deadline`

### flash 測試台（RigClock，非 FakeClock 追蹤）（5）

- `crates/sw-core/tests/support/flash_rig.rs`：`wait_real`、`start_now`、`settle`、`drive_until`、`stop_endpoint_on_next_run_registered`

### TxWriter 單元測試（直接驅動，量測停止與阻塞）（5）

- `crates/sw-core/tests/tx_writer.rs`：`wait_gauge`、`wait_in_flight`、`job_queue_bounded_64`、`ledger_saturation_never_evicts_live_ops`×2

### event matcher 單元測試（直接驅動，未經測試台）（4）

- `crates/sw-core/tests/event_matcher.rs`：`selector_filter_com_name_only`、`gate_order_and_debug_skipped`×2、`replace_rules_failure_keeps_old_compiled`

### reader 單元測試（直接驅動）（4）

- `crates/sw-core/tests/rx_reader.rs`：`reader_stop_with_secret_echo_prefix_records_an_evidence_gap`、`push_and_wait`、`wait_for_regex_from_wakes_on_append`、`wait_for_regex_from_recomputes_rel_after_trim`

### 真子行程啟動器（實時）（4）

- `crates/sw-daemon/tests/launcher.rs`：`retry_busy`、`cap_windows_native__launcher_parent_kill_kills_child`×2
- `crates/sw-daemon/tests/launcher_retired.rs`：`retry_busy`

### 真 CLI 子行程（實時）（4）

- `crates/sw-daemon/tests/support/handoff_cli.rs`：`run_audited_cli`、`try_run_cli`、`stop_owned`×2

### Windows 原生 COM／telnet 客戶端（本機無法驗證）（4）

- `crates/sw-daemon/tests/windows_console_native.rs`：`wait_for`、`recover_queued_com0com_open_is_discarded_after_release`×2、`telnet_slow_client_bounded`

### 替身的延遲模擬（不是等處理完成）（3）

- `crates/sw-core/tests/capture_p7.rs`：`append_flush`
- `crates/sw-daemon/tests/event_lifecycle.rs`：`open_append`
- `crates/sw-daemon/tests/event_rpc.rs`：`read`

### IoWorker 單元測試（直接驅動）（3）

- `crates/sw-core/tests/io_worker.rs`：`wait_until`、`begin_stop_not_blocked_by_inflight_completion_wait`×2

### 檔案傳輸 DUT 對端模擬執行緒輪詢（3）

- `crates/sw-core/tests/support/file_transfer_session.rs`：`start`、`wait_quiet_armed`、`wait_real`

### 真 TCP console 連線（實時）（3）

- `crates/sw-daemon/tests/tcp_console_lease.rs`：`wait_for`、`p279_tcp_socket_foreground_refresh_and_replay`、`p279_tcp_rpc_source_policy`

### flash 協調器與 PTY pump 執行緒不在靜止追蹤範圍（2）

- `crates/sw-core/tests/flash_coordinator.rs`：`rx_observer_non_blocking`、`rx_observer_only_active_com`

### Windows 原生 COM（本機無法驗證）（2）

- `crates/sw-daemon/tests/cap_windows_com_p7.rs`：`wait`、`cap_windows_com__p7_quiet_banner_zero_tx`

### 模擬 DUT 分段輸出步速（2）

- `crates/sw-daemon/tests/file_transfer_rpc.rs`：`file_rpc_rejected_during_boot_quiet_returns_autoboot_quiet_zero_tx`、`file_pull_over_rx_window_succeeds_od80_df26`

### com0com 對端（實時）（2）

- `crates/sw-daemon/tests/support/com_peer.rs`：`open`、`wait_contains`

### 刻意保留的競爭窗口（T7）：讓 op lane 的實時輪詢在 actor 屏障期間跑過數輪；靜止判定會把窗口壓掉（1）

- `crates/sw-core/tests/i418_cancel_recovery_key.rs`：`cancel_racing_recovery_start`

### 刻意保留的競爭窗口（T7）：以 0～19 µs 抖動撒播 release 與 probe 的交錯點（1）

- `crates/sw-core/tests/lease_selftest.rs`：`selftest_probe_drain_race_golden`

### state store 單元測試（真檔案系統替身，實時）（1）

- `crates/sw-core/tests/state_store.rs`：`startup_always_rewrites_state_json`

## 五、整包放慢掃描的後續處理

整套測試以 `SERIALWRAP_TEST_SETTLE_DELAY_MS`（`actor=30`、`hub=100`、`reader=100`、`tx=100`、`matcher=100`）各掃一次，約 3,860 支中 39 支（加上 `shutdown_aborts_long_handler_within_budget` 的單獨回報）在放慢下失敗。本節逐支記錄類別、成因與處理；「修正前」為第一輪起點（`3117e84b`）在同一注入下單獨重跑的結果（掃描當時的紀錄與起點不完全相同，差異見備註）。第一輪已修案例的原注入五次與無注入一次紀錄見 `b-log` 的 `integ/slow2/verify5.log`；甲類不適用與第二輪新修改不可直接套用該紀錄。

### 規則

1. **甲**：測試本來就在量延遲或吞吐，放慢後必然失敗。**不改、不放寬門檻**，改為在測試開頭以 `sw_pal::fakes::settle::not_applicable_under_injection(&[來源…], 理由)` 登記「對這幾個注入來源不適用」。函式只比對呼叫端明列的來源：注入落在其中且非零時印一行 `settle: 略過 <測試>：不適用此來源的注入（…）：<理由>` 並回 `true`（測試隨即 `return`）；沒有注入、或注入其他來源時回 `false`，測試完整執行。沒有全域清單、不使用 `#[ignore]`，未登記的測試與已登記測試的其他來源都不受影響。
2. **乙**：等待上限固定、或檢查時點太早。改等明確事件，或以「自最後一次進展起算」的安全網（`HubHarness::settle`、`wait_len_drained`、`recv_while_progress` 等）；斷言與門檻不變。
3. **丙**：放慢後產品給出錯的結果。逐支查證，結論見第六節；產品不在本項修。

### 逐支表

| 測試（檔案） | 注入 | 修正前（起點） | 類別 | 成因與處理 |
|---|---|---|---|---|
| `console_keystroke_echo_p99_under_10ms`（`console_echo_latency`） | actor／hub／reader／tx | 紅（p99 100～300 ms） | 甲 | 量按鍵到回顯 p99（10 ms）；登記 actor、reader、tx、hub（matcher 不在路徑上，仍執行） |
| `console_input_flood_keeps_control_latency`（同檔） | actor | 紅（p99 81 ms） | 甲 | 量洪流下 get_state p99（20 ms）；登記 actor |
| `console_input_flood_uninstrumented_enforces_ms_threshold`（同檔，整檔 hub=100 掃描才現形） | hub | 紅（`enqueued_bytes=0`） | 甲 | 真實洪流、取樣窗口約 0.1 秒，hub 每筆 100 ms 時洪流來不及過 hub；登記 hub |
| `console_echo_sample_rejects_local_echo`（同檔） | hub | 紅 | 乙 | 負對照的本地回顯由 hub 寫出，晚於 300 ms 取樣期限才到；改以 `echo_sample_until` 在**同一次取樣**中確實觀察到本地回顯 `z`（`console_seen=true`）並經 actor 屏障確認 UART 無 `z`（`uart_seen=false`）後才拒絕，不以「尚未到達」逾時代替拒絕結果。修正後的突變驗證尚待獨立審查 |
| `blocked_uart_does_not_freeze_actor`（`actor_liveness`） | actor | 紅（61 ms） | 甲 | 量 UART 卡住時 get_state ≤ 50 ms；登記 actor |
| `actor_answers_get_state_while_drain_pending`（`drain_release_e2e`） | actor | 紅（61 ms） | 甲 | 量 drain 中 get_state ≤ 50 ms；登記 actor |
| `release_handled_within_one_data_item_under_flood`、`shutdown_and_drain_receipt_handled_within_one_data_item_under_flood`（同檔） | actor | 前者於 10 分鐘短測逾時、後者 195 秒（掃描時紅，起點已不紅：`04c1effd` 修過收尾洩漏） | 乙（保留，不略過） | 判準為 control／receipt 被 data 超越的**筆數**（OD-45／OD-64），非吞吐；不登記略過，保留 `wait_full`、`wait_flowing(200)` 與重複次數，補齊 `release_flood_round` 顯式關機。第二輪 `actor=30` 逐支各 5/5，無注入整檔 15 passed；注入整檔超過快速道 10 分鐘限制，未以逐支結果代算 |
| `reader_hub_full_does_not_block`（`rx_reader`） | reader | 紅（100 ms > 10 ms） | 甲 | 量 hub 滿時 reader 10 ms 內送進 data lane；登記 reader |
| `event_rpc_does_not_block_other_sessions`（`event_rpc`） | actor | 紅（61 ms） | 甲 | 量慢 event RPC 期間另一 session get_state ≤ 50 ms；登記 actor |
| `selftest_probe_drain_race_golden`（`lease_selftest`） | actor／tx | 原掃描 actor 為 `1000/0`、tx 為 `0/1000` | 乙（T7 交握，不略過） | 依 T7 新增兩條決定性交握，確認提交前拒絕與零提交、提交後的分類與提交次數；無 actor／tx 注入時保留原 1000 輪高頻競態迴圈。另以 `rpc_self_test_drain_before_submit_matches_golden` 經 daemon framing 比對 golden 錯誤碼與訊息。兩種注入各 5/5，無注入與注入整檔通過 |
| `slow_console_does_not_block_reader_or_other_console`、`full_mailbox_pauses_reading_without_blocking_hub`（`console_hub`） | hub | 紅（前者 `HubHarness::settle` 逾時；後者缺「session mailbox 已滿」警告） | 乙（保留原毫秒門檻，不略過） | 前者 200 ms 只量 reader 384 次 `try_send`，計時後依實際遞送進展等 `hub.rx` 排空再 settle，保留 200 ms 與全部斷言（`hub=100` 約 26.55 秒 5/5 綠）；後者計時前改以 `fill_pending` 建立真實 64 筆滿載再量 critical 關閉 500 ms 門檻，保留 500 ms、關閉、上限與警告斷言（`hub=100` 5/5 綠） |
| `control_overflow_closes_console`、`critical_close_when_cmd_queue_full`、`greeting_written_before_any_fanout_bytes`、`hub_rx_queue_full_drops_and_counts`、`telnet_accept_paused_at_32`（同檔） | hub | 紅（`HubHarness::settle` 固定 2 秒逾時，或 settle 早於 hub 清完 mux 內輸入） | 乙 | `HubHarness::settle` 改以假時鐘靜止追蹤器判定（hub 是其中的單位），安全網自最後一次進展起算，不再每毫秒戳醒 hub（注入延遲下每次戳醒都多一筆要處理的喚醒事件） |
| `full_pending_does_not_spin`、`scan_does_not_grow_pending_beyond_cap`（同檔） | hub | 紅（pending 2 秒湊不滿 64） | 乙 | 連續推入的位元組被 hub 同一次讀取合併成一筆事件；改為每次推一個位元組並等 pending 多一筆（`wait_pending_at_least`），滿了之後再多推的位元組留在 fd |
| `human_tx_ledger_drains_after_1000_keys`（`human_tx_lane`） | actor／tx | 紅（固定 10 秒＋2 秒） | 乙 | 前段 1001 筆 `HumanTxCompleted` 改以完成進展重算安全網；測試替身記錄最後完成事件與對應帳本歸零時間，以不可重設的 2 秒門檻核對，並核對 1000 筆 WAL TX。延遲觀察者的判準反例先紅後綠；兩種注入各 5/5，無注入及兩種注入整檔通過 |
| `stop_during_multi_candidate_probe`（`flash_coordinator`） | actor | 紅（`Probe(1)`） | 乙（已查：非產品錯誤） | `stop()` 返回後先立即斷言全部候選 `!flash_critical`，再以獨立迴圈等各 actor 非同步清完 `flash_mode == Off`（保留原 2 秒返回門檻）。前輪審查以延後 unmark 的突變指出即時斷言有必要；修正後的突變驗證尚待獨立審查 |
| `test_dr1_d_release_not_enqueued_keeps_ledger_then_next_release_completes`（`custody`） | actor | 紅（「actor 已排空滿載事件」） | 乙 | 屏障用的 `session_queue_lens` 內建 5 秒逾時，排在 256 筆積壓之後；先等兩條 lane 自己排空（`wait_lanes_drained`）再用它作屏障 |
| `test_dr1_a_…`、`test_dr5_g1_…`、`test_dr7_bind_…`、`test_dr7_deliverer_pauses_…`（同檔） | actor | 掃描時紅；起點單跑與連跑 5 次皆綠 | 已修（先前提交） | 起點已由 `RigDeadline`／`wait_until` 的進展式安全網涵蓋；本輪僅驗證 5/5 |
| `wp510r_r18_repeated_panic_claims_real_w6_held_handle`（`session_manager`） | actor | 紅（找不到 session） | 乙 | actor 仍在處理灌滿的 control lane 時，manager 的公開快照查詢逾時而查無 session；輪詢改用 `try_session`（查不到視為尚未收斂） |
| `wp510r_i21_…`、`wp510r_i23_…`（`dispatch`） | actor | 紅（等待清單為空；暫停點 5 秒） | 乙 | `custody_awaits_for_test` 是排在積壓之後的 actor 查詢（5 秒逾時即回空清單），先等 control lane 排空再讀；i23 的 actor 暫停點改 `recv_while_progress` |
| `attach_timeout_rollback_survives_full_control_lane`、`…_and_data_lanes`（`rpc_console`） | actor | 紅（data lane 排空屏障 10 秒） | 乙 | 1023～1024 筆 data × 30 ms，屏障固定逾時；先 `wait_len_drained` 兩條 lane |
| `bc20_dynamic_…`、`bc20_explicit_login_timeout_console_rx_and_manual_recovery`（`login_retention_rpc`） | tx | 紅（recover 回 `recovered:false`，之後等 READY 逾時） | 乙 | 人工輸入的 writer 結算回報（TX ledger）尚未回到 actor 就 recover；先等 human TX lane 靜止 |
| `rpc_any_line_prompt_after_marker_confirms_ready`（`self_test_safety`） | reader | 紅（`TARGET_UNRESPONSIVE`） | 乙（已查：非產品錯誤） | DUT 假回覆缺 probe 指令 `printf '\n__SW_ST_…'` 先輸出的換行，只在「probe 起點後第一個位元組就是 marker」時成立；reader 被延遲時起點後先收進前一輪遺留位元組，marker 落在行中，`(?m)^` 比對不到。回覆改在 TX 寫出當下由 DUT 觸發，並補上真實輸出的換行；marker 與 any-line prompt 仍在同一 chunk |
| `issue312_f7_overflow_protection_survives_prompt_generation_change`（`issue311_window_regression`） | reader | 紅（META 等 3 秒） | 乙 | `wait_controlled_rx` 只保證 reader「讀到」，新 password generation 尚未發布給 actor 就放行舊 TX；改等 reader 無在途讀取且 actor 處理完 data lane |
| `issue312_unfinished_wal_record_survives_abrupt_process_exit`（同檔） | hub | 紅（子行程 5 秒內沒收到提示字元，console 被 peer 寬限收掉） | 乙 | 登入期間累積的 RX 要逐筆經 hub（每筆 100 ms）才輪到提示字元；子行程改在 attach 前先等 ConsoleHub 佇列清空並多跑完兩輪；父行程的 5 秒固定等待改為子行程輸出／WAL 大小有變動即重算 |
| `file_pull_over_rx_window_succeeds_od80_df26`（`file_transfer_rpc`） | reader | 掃描時紅（`PULL_PARSE_FAILED`）；起點 5/5 綠 | 丙，已由產品修正 | file pull 的接收時限原為固定時間，reader 落後時資料還沒收完就判定解析失敗；`c15b1a9c`／`bd5a87f7`（issue 441）改為距上次有效進展多久。非本輪修改 |
| `p287_rx_then_success_clears_never_rx_detail`（`login_quiet`） | tx | 掃描時紅（internal timeout）；起點 5/5 綠 | 已修（先前提交） | 同 `RigDeadline` 進展式安全網；本輪僅驗證 5/5 |
| `begin_stop_not_blocked_by_inflight_completion_wait`（`io_worker`，掃描時只在整包 matcher=100 紅） | matcher | 起點單跑與連跑 5 次皆綠 | 已修（先前提交） | `bf21c7c1`「io_worker Fence 競態」 |

備註：掃描後到本輪起點之間，`04c1effd`、`bf21c7c1`、`c15b1a9c`／`bd5a87f7` 等提交已修掉其中數支，因此「修正前（起點）」欄對這幾支是綠，不能把它們算成本輪修正。

### 沒有注入時偶發紅過的三支與 `shutdown_aborts_long_handler_within_budget`

四支都先以注入（actor／reader／tx／hub 各數種毫秒、全部同時）、單核綁定（`taskset`，整檔連跑）與連跑重現；結果如下。

- `idle_probe_reserves_slot_before_tx`（`self_test_safety`）：前輪回報 7 種注入、整檔連跑皆綠，**未重現，原失敗訊息已不在**。`wait_paused` 在 actor=200 ms 的該次實跑通過，不能據此排除所有排程延遲；未修改。
- `i326_u5_recover_with_credentials_bootloader_stuck`（`i326_bootloader_session`）：8 種注入皆綠，**未重現**。診斷行顯示該測試使用受控時鐘（`new_with_controlled_clock`），`h.request(Recover)` 之間不推進假時間，`op_finished=0`、`fake_sleeps=7` 表示 reprobe 停在需要假時間前進的等待點，且此前最後一筆 RX 的時間戳可能晚於前置推進迴圈的最後一步（reader 晚發布）；這是推測，沒有重現證據，未修改。
- `both_keys_fail_prompt_timeout_to_attached`（`command_exec`）：6 種注入、整檔連跑 3 次、單核綁定整檔 2 次、單核加 `tx=5,actor=3,reader=3` 整檔 1 次皆綠，**未重現**。CI 紀錄的徵狀是「tx COM0#1 單位 10 秒內一直在『執行中』、上次停在 TxWriter 等 job」；`TxWriter::settle_wait_ready` 的 `Select::ready()` 文件允許虛假就緒，若發生後解除停放並在下一個選取阻塞，與此診斷相容。該次是否如此仍無重現證據，不能下結論。未修改。
- `shutdown_aborts_long_handler_within_budget`（`event_lifecycle`）：**已重現**：不注入連跑 8 次中 2 次紅（`event handlers not reaped: o.long`，`intake_to_exit_ms` 5612／7677），主機另有其他工作在跑時發生；主機安靜時連跑 10 次皆綠（約 5.02 秒）。成因：`Dispatcher::stop` 在 5 秒期限後觸發 abort，之後只再等 `ABORT_GRACE`（100 ms，`event_engine/dispatcher.rs`）；真實 `sh -c 'sleep 60'` 行程樹被 kill 後的回收在負載下超過 100 ms 就列為 unreaped，daemon 以 1 結束。這是 SC-11 規定的 100 ms 寬限與真行程回收時間的衝突，不是測試等待太短；測試量的就是該期限，不放寬。列入第六節。

## 六、查出的產品面觀察（不在本項修）

1. **`Dispatcher::stop` 的 100 ms 回收寬限在負載下不足**：見上。最小重現（不靠時間）：`FakeHandlerSpawner` 的 handler 在 abort 觸發後延遲回收超過 100 ms，`stop()` 回報 `unreaped=[rule]`、daemon 退出碼 1（既有 `stop_reports_unreaped_when_run_ignores_abort` 涵蓋同一語意）。影響：SIGTERM 關機時 handler 實際已被終止，但 daemon 回非零退出碼（systemd 會記為失敗）。取捨（加長寬限、改等回收、或維持）屬產品決定。
2. **`SessionManager::list_sessions` 在 actor 查詢逾時時靜默略過該 session**：`session_public_scanned` 以 `QUERY_TIMEOUT`（5 秒）對 actor 送 `GetState`，失敗回 `None` 被 `filter_map` 丟掉，列表因此少一列而不是回錯誤（`wp510r_r18_…` 的「找不到 session」即此）。最小重現（固定順序）：`pause_next_request_for_test` 扣住 actor 後呼叫 `list_sessions`。影響：actor 因積壓或卡住而 5 秒不回應時，`session list` 無聲少列。Python 基線（`sw_core/session_manager.py:1640`）在鎖內回傳完整快照，無逾時略過行為。
3. **`session.recover` 在人工輸入的 writer 結算尚未回到 actor 時回 `ok:true, recovered:false, error_code:SESSION_NOT_READY`**（`bc20_*` 在 tx=100 下的現象，reprobe 沒有送出任何 TX）。這是保守拒絕而不是錯誤的成功結果，尚未查證機制與 Python 基線，僅記錄。
